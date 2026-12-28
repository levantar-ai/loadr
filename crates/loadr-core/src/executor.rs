//! The seven executors. Closed models drive iterations from VU loops; open
//! models drive a precise arrival clock that starts iterations on schedule.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use loadr_config::ExecutorSpec;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::error::Cause;
use crate::flow::{FlowRunner, IterationOutcome};
use crate::metrics::{BuiltinMetrics, MetricsBus};
use crate::script::ScriptEngine;
use crate::vu::{RunContext, VuContext};

/// Scenario-level run parameters.
#[derive(Clone)]
pub struct ScenarioRunSpec {
    pub name: Arc<str>,
    pub spec: ExecutorSpec,
    pub graceful_stop: Duration,
    pub graceful_ramp_down: Duration,
}

/// Shared executor environment for one scenario.
#[derive(Clone)]
pub struct ExecEnv {
    pub runner: Arc<FlowRunner>,
    pub run_ctx: Arc<RunContext>,
    pub metrics: MetricsBus,
    pub builtins: Arc<BuiltinMetrics>,
    pub script: Option<Arc<dyn ScriptEngine>>,
    /// Run-level: stop starting new iterations.
    pub soft_stop: CancellationToken,
    /// Run-level: cancel everything now.
    pub hard_stop: CancellationToken,
    pub pause: watch::Receiver<bool>,
    /// Global VU id allocator.
    pub vu_ids: Arc<AtomicU64>,
    /// Active VU count for this scenario (drives the `vus` gauge).
    pub active_vus: Arc<AtomicU64>,
    /// Report an `abort_test` condition.
    pub abort_tx: mpsc::UnboundedSender<(Cause, String)>,
    /// Dropped by [`ExecEnv::begin`]; the clock starts when none is left.
    pub loading: Option<mpsc::Sender<()>>,
    /// When the clock started.
    pub start: watch::Receiver<Option<Instant>>,
    /// Target VUs for `externally-controlled` scenarios.
    pub external_target: Option<watch::Receiver<u64>>,
}

/// Start a VU; the receiver ends with it. A VU whose iterations are one script
/// call blocks for most of its life, so it gets a thread: as a task it would
/// hand its worker over to another thread for every call.
fn spawn_vu(
    env: &ExecEnv,
    vu: impl std::future::Future<Output = ()> + Send + 'static,
) -> oneshot::Receiver<()> {
    let (done, ended) = oneshot::channel();
    let vu = async move {
        vu.await;
        drop(done);
    };
    let program = &env.runner.program;
    if env.script.is_none() || program.exec.is_none() || !program.steps.is_empty() {
        tokio::spawn(vu);
        return ended;
    }
    let runtime = tokio::runtime::Handle::current();
    if let Err(e) = crate::stack::spawn(move || runtime.block_on(vu)) {
        tracing::error!(error = %e, "failed to start a VU: the system is out of threads");
    }
    ended
}

struct VuWorker {
    ctx: VuContext,
    script: Option<Box<dyn crate::script::VuScript>>,
    /// Runner kept so the per-VU `on_stop` hook can fire when the worker drops.
    runner: Arc<FlowRunner>,
}

impl Drop for VuWorker {
    fn drop(&mut self) {
        // Fire the Locust-style `on_stop` hook once, when the VU retires.
        if self.runner.program.on_stop.is_none() || self.ctx.iteration == 0 {
            return;
        }
        if tokio::runtime::Handle::try_current().is_ok() {
            self.runner.run_on_stop(&mut self.ctx, &mut self.script);
        }
    }
}

impl ExecEnv {
    /// Report that this scenario or VU has loaded, and wait for the scenario's
    /// turn. Returns when it began, `None` if the test stopped before that.
    async fn begin(&mut self) -> Option<Instant> {
        self.loading = None;
        let wait = async {
            let start = *self.start.wait_for(Option::is_some).await.ok()?;
            let began = start? + self.runner.program.start_time;
            tokio::time::sleep_until(began.into()).await;
            Some(began)
        };
        tokio::select! {
            biased;
            _ = self.soft_stop.cancelled() => None,
            _ = self.hard_stop.cancelled() => None,
            began = wait => began,
        }
    }

    fn new_worker(&self, stop: &CancellationToken) -> VuWorker {
        let vu_id = self.vu_ids.fetch_add(1, Ordering::Relaxed) + 1;
        let mut ctx = VuContext::new(
            vu_id,
            self.runner.program.name.clone(),
            self.runner.program.tags.clone(),
            self.metrics.clone(),
            self.run_ctx.clone(),
            self.runner.program.cookies_auto,
        );
        ctx.stop = stop.clone();
        ctx.env = self.runner.program.env.clone();
        let script = match &self.script {
            // Ctrl-C while many VUs are still loading.
            Some(_) if self.soft_stop.is_cancelled() => None,
            Some(engine) => match tokio::task::block_in_place(|| engine.instantiate()) {
                Ok(s) => Some(s),
                Err(e) => {
                    tracing::error!(error = %e, "failed to instantiate VU script runtime");
                    None
                }
            },
            None => None,
        };
        let initialized = &self.run_ctx.counts.initialized;
        initialized.fetch_add(1, Ordering::Relaxed);
        VuWorker {
            ctx,
            script,
            runner: self.runner.clone(),
        }
    }

    /// Wait while paused; returns false when stopped.
    async fn wait_unpaused(&self, cancel: &CancellationToken) -> bool {
        let mut pause = self.pause.clone();
        loop {
            if cancel.is_cancelled() || self.soft_stop.is_cancelled() {
                return false;
            }
            if !*pause.borrow() {
                return true;
            }
            tokio::select! {
                _ = cancel.cancelled() => return false,
                _ = self.soft_stop.cancelled() => return false,
                r = pause.changed() => {
                    if r.is_err() {
                        return true;
                    }
                }
            }
        }
    }

    /// Run one iteration, handling outcome plumbing. Returns false when the VU
    /// should stop iterating.
    async fn run_one(&self, worker: &mut VuWorker, scenario_cancel: &CancellationToken) -> bool {
        let outcome = tokio::select! {
            biased;
            _ = scenario_cancel.cancelled() => return false,
            o = self.runner.run_iteration(&mut worker.ctx, &mut worker.script) => o,
        };
        match outcome {
            IterationOutcome::Completed => true,
            IterationOutcome::StopVu => false,
            IterationOutcome::AbortScenario => {
                scenario_cancel.cancel();
                false
            }
            IterationOutcome::AbortTest(reason) => {
                let _ = self.abort_tx.send((Cause::Aborted, reason));
                false
            }
        }
    }
}

/// Drive one scenario to completion (including graceful stop).
pub async fn run_scenario(spec: ScenarioRunSpec, mut env: ExecEnv) {
    // Scenario-local cancellation: triggered by run-level stops, scenario
    // aborts, and the graceful-stop deadline.
    let scenario_cancel = CancellationToken::new();
    {
        let sc = scenario_cancel.clone();
        let hard = env.hard_stop.clone();
        tokio::spawn(async move {
            hard.cancelled().await;
            sc.cancel();
        });
    }

    // VUs load their script now; each executor starts them with `begin_scenario`.
    let env = &mut env;
    match spec.spec.clone() {
        ExecutorSpec::ConstantVus { vus, duration } => {
            run_constant_vus(&spec, env, &scenario_cancel, vus, duration).await;
        }
        ExecutorSpec::RampingVus { start_vus, stages } => {
            run_ramping_vus(&spec, env, &scenario_cancel, start_vus, stages).await;
        }
        ExecutorSpec::PerVuIterations {
            vus,
            iterations,
            max_duration,
        } => {
            run_iterations(
                &spec,
                env,
                &scenario_cancel,
                vus,
                IterationBudget::PerVu(iterations),
                max_duration,
            )
            .await;
        }
        ExecutorSpec::SharedIterations {
            vus,
            iterations,
            max_duration,
        } => {
            run_iterations(
                &spec,
                env,
                &scenario_cancel,
                vus,
                IterationBudget::Shared(Arc::new(AtomicU64::new(iterations))),
                max_duration,
            )
            .await;
        }
        ExecutorSpec::ConstantArrivalRate {
            rate,
            duration,
            pre_allocated_vus,
            max_vus,
        } => {
            run_arrival_rate(
                &spec,
                env,
                &scenario_cancel,
                RateSchedule::Constant { rate, duration },
                pre_allocated_vus,
                max_vus,
            )
            .await;
        }
        ExecutorSpec::RampingArrivalRate {
            start_rate,
            stages,
            pre_allocated_vus,
            max_vus,
        } => {
            run_arrival_rate(
                &spec,
                env,
                &scenario_cancel,
                RateSchedule::Ramping { start_rate, stages },
                pre_allocated_vus,
                max_vus,
            )
            .await;
        }
        ExecutorSpec::ExternallyControlled { max_vus, duration } => {
            run_externally_controlled(&spec, env, &scenario_cancel, max_vus, duration).await;
        }
    }
    tracing::info!(scenario = %spec.name, "scenario finished");
}

/// Wait for the scenario's turn, then stop it `duration` later. Returns that time.
async fn begin_scenario(
    spec: &ScenarioRunSpec,
    env: &mut ExecEnv,
    scenario_cancel: &CancellationToken,
    duration: Option<Duration>,
) -> Option<Instant> {
    let began = env.begin().await?;
    tracing::info!(scenario = %spec.name, executor = ?executor_name(&spec.spec), "scenario starting");
    let soft_deadline = duration.map(|duration| began + duration);
    arm_graceful_stop(
        scenario_cancel,
        &env.soft_stop,
        soft_deadline,
        spec.graceful_stop,
    );
    Some(began)
}

fn executor_name(spec: &ExecutorSpec) -> &'static str {
    match spec {
        ExecutorSpec::ConstantVus { .. } => "constant-vus",
        ExecutorSpec::RampingVus { .. } => "ramping-vus",
        ExecutorSpec::ConstantArrivalRate { .. } => "constant-arrival-rate",
        ExecutorSpec::RampingArrivalRate { .. } => "ramping-arrival-rate",
        ExecutorSpec::PerVuIterations { .. } => "per-vu-iterations",
        ExecutorSpec::SharedIterations { .. } => "shared-iterations",
        ExecutorSpec::ExternallyControlled { .. } => "externally-controlled",
    }
}

/// Arm the graceful-stop timer once the soft deadline passes: in-flight
/// iterations get `graceful` to finish, then the scenario is cancelled.
fn arm_graceful_stop(
    scenario_cancel: &CancellationToken,
    soft_stop: &CancellationToken,
    soft_deadline: Option<Instant>,
    graceful: Duration,
) {
    let sc = scenario_cancel.clone();
    let soft = soft_stop.clone();
    tokio::spawn(async move {
        match soft_deadline {
            Some(deadline) => {
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline.into()) => {}
                    _ = soft.cancelled() => {}
                    _ = sc.cancelled() => return,
                }
            }
            None => {
                tokio::select! {
                    _ = soft.cancelled() => {}
                    _ = sc.cancelled() => return,
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(graceful) => sc.cancel(),
            _ = sc.cancelled() => {}
        }
    });
}

async fn run_constant_vus(
    spec: &ScenarioRunSpec,
    env: &mut ExecEnv,
    scenario_cancel: &CancellationToken,
    vus: u64,
    duration: Duration,
) {
    let mut handles = Vec::with_capacity(vus as usize);
    for _ in 0..vus {
        let mut env = env.clone();
        let cancel = scenario_cancel.clone();
        handles.push(spawn_vu(&env.clone(), async move {
            let mut worker = env.new_worker(&cancel);
            let Some(began) = env.begin().await else {
                return;
            };
            let soft_deadline = began + duration;
            env.active_vus.fetch_add(1, Ordering::Relaxed);
            while Instant::now() < soft_deadline
                && !cancel.is_cancelled()
                && !env.soft_stop.is_cancelled()
            {
                if !env.wait_unpaused(&cancel).await {
                    break;
                }
                if !env.run_one(&mut worker, &cancel).await {
                    break;
                }
            }
            env.active_vus.fetch_sub(1, Ordering::Relaxed);
        }));
    }
    begin_scenario(spec, env, scenario_cancel, Some(duration)).await;
    for h in handles {
        let _ = h.await;
    }
    scenario_cancel.cancel();
}

async fn run_ramping_vus(
    spec: &ScenarioRunSpec,
    env: &mut ExecEnv,
    scenario_cancel: &CancellationToken,
    start_vus: u64,
    stages: Vec<(Duration, u64)>,
) {
    let total: Duration = stages.iter().map(|(d, _)| *d).sum();
    let peak = stages
        .iter()
        .map(|(_, t)| *t)
        .chain(std::iter::once(start_vus))
        .max()
        .unwrap_or(0);
    let (allowed_tx, allowed_rx) = watch::channel(start_vus);
    let pool = spawn_pool(
        env,
        scenario_cancel,
        peak,
        peak,
        allowed_rx,
        Some(total),
        spec.graceful_ramp_down,
    );

    // Ramp controller: piecewise-linear interpolation, 100 ms resolution.
    if let Some(started) = begin_scenario(spec, env, scenario_cancel, Some(total)).await {
        let cancel = scenario_cancel.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(100));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = ticker.tick() => {}
                }
                let t = started.elapsed();
                let target = vus_at(start_vus, &stages, t);
                let _ = allowed_tx.send(target);
                if t >= total {
                    return;
                }
            }
        });
    }

    for vu in pool {
        let _ = vu.await;
    }
    scenario_cancel.cancel();
}

/// Linear interpolation of the VU target across stages at time `t`.
fn vus_at(start_vus: u64, stages: &[(Duration, u64)], t: Duration) -> u64 {
    let mut from = start_vus as f64;
    let mut offset = Duration::ZERO;
    for (len, target) in stages {
        let to = *target as f64;
        if t < offset + *len {
            let progress = (t - offset).as_secs_f64() / len.as_secs_f64().max(1e-9);
            return (from + (to - from) * progress).round() as u64;
        }
        from = to;
        offset += *len;
    }
    stages.last().map(|(_, t)| *t).unwrap_or(start_vus)
}

/// A pool of `peak` parked VU tasks where VU *i* runs while `allowed > i`. The
/// first `preload` load their script before the test starts, others when they
/// first run. Used by ramping-vus and externally-controlled.
fn spawn_pool(
    env: &ExecEnv,
    scenario_cancel: &CancellationToken,
    peak: u64,
    preload: u64,
    allowed_rx: watch::Receiver<u64>,
    duration: Option<Duration>,
    ramp_down_grace: Duration,
) -> Vec<oneshot::Receiver<()>> {
    let mut handles = Vec::with_capacity(peak as usize);
    for i in 0..peak {
        let mut env = env.clone();
        let cancel = scenario_cancel.clone();
        let mut allowed = allowed_rx.clone();
        handles.push(spawn_vu(&env.clone(), async move {
            let mut worker = (i < preload).then(|| env.new_worker(&cancel));
            let Some(began) = env.begin().await else {
                return;
            };
            let soft_deadline = duration.map(|duration| began + duration);
            let mut active = false;
            loop {
                if cancel.is_cancelled() || env.soft_stop.is_cancelled() {
                    break;
                }
                if let Some(deadline) = soft_deadline {
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                if *allowed.borrow() <= i {
                    if active {
                        env.active_vus.fetch_sub(1, Ordering::Relaxed);
                        active = false;
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        r = allowed.changed() => { if r.is_err() { break; } }
                    }
                    continue;
                }
                if !env.wait_unpaused(&cancel).await {
                    break;
                }
                if !active {
                    env.active_vus.fetch_add(1, Ordering::Relaxed);
                    active = true;
                }
                let w = worker.get_or_insert_with(|| env.new_worker(&cancel));
                // Race the iteration against deallocation + ramp-down grace.
                let dealloc = {
                    let mut rx = allowed.clone();
                    async move {
                        loop {
                            if *rx.borrow() <= i {
                                tokio::time::sleep(ramp_down_grace).await;
                                if *rx.borrow() <= i {
                                    return;
                                }
                            }
                            if rx.changed().await.is_err() {
                                std::future::pending::<()>().await;
                            }
                        }
                    }
                };
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    keep_going = env.run_one(w, &cancel) => {
                        if !keep_going { break; }
                    }
                    _ = dealloc => { /* iteration interrupted by ramp-down */ }
                }
            }
            if active {
                env.active_vus.fetch_sub(1, Ordering::Relaxed);
            }
        }));
    }
    handles
}

enum IterationBudget {
    PerVu(u64),
    Shared(Arc<AtomicU64>),
}

async fn run_iterations(
    spec: &ScenarioRunSpec,
    env: &mut ExecEnv,
    scenario_cancel: &CancellationToken,
    vus: u64,
    budget: IterationBudget,
    max_duration: Duration,
) {
    let shared = match &budget {
        IterationBudget::Shared(c) => Some(c.clone()),
        IterationBudget::PerVu(_) => None,
    };
    let per_vu = match &budget {
        IterationBudget::PerVu(n) => *n,
        IterationBudget::Shared(_) => 0,
    };
    let mut handles = Vec::with_capacity(vus as usize);
    for _ in 0..vus {
        let mut env = env.clone();
        let cancel = scenario_cancel.clone();
        let shared = shared.clone();
        handles.push(spawn_vu(&env.clone(), async move {
            let mut worker = env.new_worker(&cancel);
            let Some(began) = env.begin().await else {
                return;
            };
            let soft_deadline = began + max_duration;
            env.active_vus.fetch_add(1, Ordering::Relaxed);
            let mut done = 0u64;
            loop {
                if cancel.is_cancelled()
                    || env.soft_stop.is_cancelled()
                    || Instant::now() >= soft_deadline
                {
                    break;
                }
                match &shared {
                    Some(counter) => {
                        // Claim one shared iteration.
                        let mut remaining = counter.load(Ordering::Relaxed);
                        loop {
                            if remaining == 0 {
                                break;
                            }
                            match counter.compare_exchange_weak(
                                remaining,
                                remaining - 1,
                                Ordering::Relaxed,
                                Ordering::Relaxed,
                            ) {
                                Ok(_) => break,
                                Err(actual) => remaining = actual,
                            }
                        }
                        if remaining == 0 {
                            break;
                        }
                    }
                    None => {
                        if done >= per_vu {
                            break;
                        }
                    }
                }
                if !env.wait_unpaused(&cancel).await {
                    break;
                }
                let keep_going = env.run_one(&mut worker, &cancel).await;
                done += 1;
                if !keep_going {
                    break;
                }
            }
            env.active_vus.fetch_sub(1, Ordering::Relaxed);
        }));
    }
    begin_scenario(spec, env, scenario_cancel, Some(max_duration)).await;
    for h in handles {
        let _ = h.await;
    }
    scenario_cancel.cancel();
}

enum RateSchedule {
    Constant {
        rate: f64,
        duration: Duration,
    },
    Ramping {
        start_rate: f64,
        stages: Vec<(Duration, f64)>,
    },
}

impl RateSchedule {
    fn total_duration(&self) -> Duration {
        match self {
            RateSchedule::Constant { duration, .. } => *duration,
            RateSchedule::Ramping { stages, .. } => stages.iter().map(|(d, _)| *d).sum(),
        }
    }

    /// Rate (iterations/second) at elapsed time `t`.
    fn rate_at(&self, t: Duration) -> f64 {
        match self {
            RateSchedule::Constant { rate, .. } => *rate,
            RateSchedule::Ramping { start_rate, stages } => {
                let mut from = *start_rate;
                let mut offset = Duration::ZERO;
                for (len, target) in stages {
                    if t < offset + *len {
                        let progress = (t - offset).as_secs_f64() / len.as_secs_f64().max(1e-9);
                        return from + (target - from) * progress;
                    }
                    from = *target;
                    offset += *len;
                }
                stages.last().map(|(_, r)| *r).unwrap_or(*start_rate)
            }
        }
    }
}

/// Open-model executors: a dispatcher starts iterations on schedule via a pool
/// of workers, growing the pool to `max_vus` and recording dropped iterations
/// when starved.
async fn run_arrival_rate(
    spec: &ScenarioRunSpec,
    env: &mut ExecEnv,
    scenario_cancel: &CancellationToken,
    schedule: RateSchedule,
    pre_allocated: u64,
    max_vus: u64,
) {
    let total = schedule.total_duration();

    // Idle workers park a oneshot here; the dispatcher fires it to start an iteration.
    let (idle_tx, mut idle_rx) = mpsc::unbounded_channel::<oneshot::Sender<()>>();
    let mut worker_handles = Vec::new();
    let spawn_worker =
        |run_first: bool,
         mut env: ExecEnv,
         cancel: CancellationToken,
         idle_tx: mpsc::UnboundedSender<oneshot::Sender<()>>| {
            spawn_vu(&env.clone(), async move {
                let mut worker = env.new_worker(&cancel);
                if env.begin().await.is_none() {
                    return;
                }
                env.active_vus.fetch_add(1, Ordering::Relaxed);
                let mut first = run_first;
                loop {
                    if !first {
                        let (tx, rx) = oneshot::channel();
                        if idle_tx.send(tx).is_err() {
                            break;
                        }
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            r = rx => { if r.is_err() { break; } }
                        }
                    }
                    first = false;
                    if cancel.is_cancelled() {
                        break;
                    }
                    if !env.run_one(&mut worker, &cancel).await {
                        break;
                    }
                }
                env.active_vus.fetch_sub(1, Ordering::Relaxed);
            })
        };

    for _ in 0..pre_allocated {
        worker_handles.push(spawn_worker(
            false,
            env.clone(),
            scenario_cancel.clone(),
            idle_tx.clone(),
        ));
    }
    let mut allocated = pre_allocated;

    let dropped_metric = env.builtins.dropped_iterations.clone();
    let scenario_tags = env.runner.program.tags.clone();
    let started = begin_scenario(spec, env, scenario_cancel, Some(total)).await;
    let mut emitted: f64 = 0.0; // fractional iterations owed
    let mut ticker = tokio::time::interval(Duration::from_millis(5));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
    let mut last = Instant::now();

    while let Some(started) = started {
        tokio::select! {
            _ = scenario_cancel.cancelled() => break,
            _ = env.soft_stop.cancelled() => break,
            _ = ticker.tick() => {}
        }
        let now = Instant::now();
        if now >= started + total {
            break;
        }
        if *env.pause.borrow() {
            last = now;
            continue;
        }
        let dt = (now - last).as_secs_f64();
        last = now;
        emitted += schedule.rate_at(started.elapsed()) * dt;
        while emitted >= 1.0 {
            emitted -= 1.0;
            match idle_rx.try_recv() {
                Ok(tx) => {
                    let _ = tx.send(());
                }
                Err(_) => {
                    if allocated < max_vus {
                        allocated += 1;
                        worker_handles.push(spawn_worker(
                            true,
                            env.clone(),
                            scenario_cancel.clone(),
                            idle_tx.clone(),
                        ));
                    } else {
                        env.metrics.counter(&dropped_metric, 1.0, &scenario_tags);
                    }
                }
            }
        }
    }
    drop(idle_tx);
    // Idle workers wait for a start signal in here, and end without it.
    drop(idle_rx);
    // Allow in-flight iterations their graceful stop, then cancel.
    for h in worker_handles {
        let _ = h.await;
    }
    scenario_cancel.cancel();
}

async fn run_externally_controlled(
    spec: &ScenarioRunSpec,
    env: &mut ExecEnv,
    scenario_cancel: &CancellationToken,
    max_vus: u64,
    duration: Option<Duration>,
) {
    let allowed_rx = match &env.external_target {
        Some(rx) => rx.clone(),
        None => {
            // No external control connected: run at 0 VUs until stopped.
            let (_tx, rx) = watch::channel(0u64);
            rx
        }
    };
    let preload = max_vus.min(*allowed_rx.borrow());
    let pool = spawn_pool(
        env,
        scenario_cancel,
        max_vus,
        preload,
        allowed_rx,
        duration,
        spec.graceful_ramp_down,
    );
    begin_scenario(spec, env, scenario_cancel, duration).await;
    for vu in pool {
        let _ = vu.await;
    }
    scenario_cancel.cancel();
}

/// The part of a test's load that this process runs: the shares from `from` up
/// to `to`, of `of`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Partition {
    from: u64,
    to: u64,
    of: u64,
}

impl Partition {
    /// One of `of` equal shares, counted from 0.
    pub fn one(index: u64, of: u64) -> Self {
        assert!(index < of, "invalid partition");
        Partition {
            from: index,
            to: index + 1,
            of,
        }
    }

    /// `1/4:1/2`, `1/4` (up to there), `25%:50%` or `0.25:0.5`. Parts of different
    /// sizes only add up if each knows the `sequence` of all, such as `0,1/4,1`.
    pub fn parse(text: &str, sequence: Option<&str>) -> Option<Self> {
        fn divisor(a: u64, b: u64) -> u64 {
            if b == 0 {
                a
            } else {
                divisor(b, a % b)
            }
        }
        let fraction = |text: &str| -> Option<(u64, u64)> {
            let text = text.trim();
            let (above, below) = if let Some((above, below)) = text.split_once('/') {
                (above.trim().parse().ok()?, below.trim().parse().ok()?)
            } else {
                let (text, unit) = match text.strip_suffix('%') {
                    Some(percent) => (percent, 100),
                    None => (text, 1),
                };
                let (whole, digits) = text.split_once('.').unwrap_or((text, ""));
                let below = 10u64.checked_pow(digits.len().try_into().ok()?)?;
                let above: u64 = format!("{whole}{digits}").parse().ok()?;
                (above, below.checked_mul(unit)?)
            };
            let common = divisor(above, below);
            (below > 0).then(|| (above / common, below / common))
        };
        let (from, to) = text.split_once(':').unwrap_or(("0", text));
        let (from, to) = (fraction(from)?, fraction(to)?);
        let mut cuts = vec![from, to];
        for cut in sequence.into_iter().flat_map(|all| all.split(',')) {
            cuts.push(fraction(cut)?);
        }
        if sequence.is_some() && !(cuts[2..].contains(&from) && cuts[2..].contains(&to)) {
            return None;
        }
        let of = cuts.iter().try_fold(1u64, |of, (_, below)| {
            (of / divisor(of, *below)).checked_mul(*below)
        })?;
        let share = |(above, below): (u64, u64)| above.checked_mul(of / below);
        let (from, to) = (share(from)?, share(to)?);
        (from < to && to <= of).then_some(Partition { from, to, of })
    }

    /// How much of `n` indivisible things falls to this part.
    fn share(self, n: u64) -> u64 {
        let left = (n % self.of).clamp(self.from, self.to) - self.from;
        (self.to - self.from) * (n / self.of) + left
    }

    pub fn fraction(self) -> f64 {
        (self.to - self.from) as f64 / self.of as f64
    }

    /// The number in the whole test of what is the `n`th here, both from 0.
    pub fn in_test(self, n: u64) -> u64 {
        let width = self.to - self.from;
        n / width * self.of + self.from + n % width
    }
}

/// Split an executor spec across `count` instances for distributed execution.
/// VU counts and shared iteration budgets split with remainder going to the
/// lowest indices; rates split fractionally so the global rate is exact.
pub fn partition_spec(spec: &ExecutorSpec, part: Partition) -> ExecutorSpec {
    let split = |n: u64| part.share(n);
    let split_min1 = |n: u64| -> u64 { split(n).max(u64::from(n > 0)) };
    let frac = |r: f64| -> f64 { r * part.fraction() };
    match spec {
        ExecutorSpec::ConstantVus { vus, duration } => ExecutorSpec::ConstantVus {
            vus: split(*vus),
            duration: *duration,
        },
        ExecutorSpec::RampingVus { start_vus, stages } => ExecutorSpec::RampingVus {
            start_vus: split(*start_vus),
            stages: stages.iter().map(|(d, t)| (*d, split(*t))).collect(),
        },
        ExecutorSpec::ConstantArrivalRate {
            rate,
            duration,
            pre_allocated_vus,
            max_vus,
        } => ExecutorSpec::ConstantArrivalRate {
            rate: frac(*rate),
            duration: *duration,
            pre_allocated_vus: split_min1(*pre_allocated_vus),
            max_vus: split_min1(*max_vus),
        },
        ExecutorSpec::RampingArrivalRate {
            start_rate,
            stages,
            pre_allocated_vus,
            max_vus,
        } => ExecutorSpec::RampingArrivalRate {
            start_rate: frac(*start_rate),
            stages: stages.iter().map(|(d, r)| (*d, frac(*r))).collect(),
            pre_allocated_vus: split_min1(*pre_allocated_vus),
            max_vus: split_min1(*max_vus),
        },
        ExecutorSpec::PerVuIterations {
            vus,
            iterations,
            max_duration,
        } => ExecutorSpec::PerVuIterations {
            vus: split(*vus),
            iterations: *iterations,
            max_duration: *max_duration,
        },
        ExecutorSpec::SharedIterations {
            vus,
            iterations,
            max_duration,
        } => ExecutorSpec::SharedIterations {
            vus: split_min1(*vus),
            iterations: split(*iterations),
            max_duration: *max_duration,
        },
        ExecutorSpec::ExternallyControlled { max_vus, duration } => {
            ExecutorSpec::ExternallyControlled {
                max_vus: split_min1(*max_vus),
                duration: *duration,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vus_interpolation() {
        let stages = vec![
            (Duration::from_secs(10), 10u64),
            (Duration::from_secs(10), 10u64),
            (Duration::from_secs(10), 0u64),
        ];
        assert_eq!(vus_at(0, &stages, Duration::ZERO), 0);
        assert_eq!(vus_at(0, &stages, Duration::from_secs(5)), 5);
        assert_eq!(vus_at(0, &stages, Duration::from_secs(10)), 10);
        assert_eq!(vus_at(0, &stages, Duration::from_secs(15)), 10);
        assert_eq!(vus_at(0, &stages, Duration::from_secs(25)), 5);
        assert_eq!(vus_at(0, &stages, Duration::from_secs(40)), 0);
    }

    #[test]
    fn rate_interpolation() {
        let schedule = RateSchedule::Ramping {
            start_rate: 0.0,
            stages: vec![
                (Duration::from_secs(10), 100.0),
                (Duration::from_secs(10), 100.0),
            ],
        };
        assert!((schedule.rate_at(Duration::from_secs(5)) - 50.0).abs() < 1e-9);
        assert!((schedule.rate_at(Duration::from_secs(15)) - 100.0).abs() < 1e-9);
        assert!((schedule.rate_at(Duration::from_secs(30)) - 100.0).abs() < 1e-9);
    }

    #[test]
    fn partition_splits_vus_with_remainder() {
        let spec = ExecutorSpec::ConstantVus {
            vus: 10,
            duration: Duration::from_secs(60),
        };
        let parts: Vec<u64> = (0..3)
            .map(|i| match partition_spec(&spec, Partition::one(i, 3)) {
                ExecutorSpec::ConstantVus { vus, .. } => vus,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(parts, vec![4, 3, 3]);
        assert_eq!(parts.iter().sum::<u64>(), 10);
    }

    #[test]
    fn partition_splits_rate_exactly() {
        let spec = ExecutorSpec::ConstantArrivalRate {
            rate: 100.0,
            duration: Duration::from_secs(60),
            pre_allocated_vus: 10,
            max_vus: 20,
        };
        let total: f64 = (0..4)
            .map(|i| match partition_spec(&spec, Partition::one(i, 4)) {
                ExecutorSpec::ConstantArrivalRate { rate, .. } => rate,
                _ => unreachable!(),
            })
            .sum();
        assert!((total - 100.0).abs() < 1e-9);
    }

    #[test]
    fn segments() {
        let part = |text: &str| Partition::parse(text, None).expect(text);
        assert_eq!(part("1/4:1/2"), Partition::one(1, 4));
        assert_eq!(part("25%:50%"), Partition::one(1, 4));
        assert_eq!(part("0.75:1"), Partition::one(3, 4));
        assert_eq!(part("1/2"), Partition::one(0, 2));
        assert_eq!(part("1"), Partition::one(0, 1));
        for wrong in ["", "1/0", "1/2:1/4", "3/2", "a:b", "1/2:1/2", "-1:1"] {
            assert_eq!(Partition::parse(wrong, None), None, "{wrong}");
        }
        // Uneven parts add up, and never number two things alike.
        let cuts = Some("0,1/4,5/6,1");
        assert_eq!(Partition::parse("1/4:1/2", cuts), None);
        let parts = ["0:1/4", "1/4:5/6", "5/6:1"].map(|text| Partition::parse(text, cuts));
        let parts = parts.map(Option::unwrap);
        for n in 0..40 {
            assert_eq!(parts.iter().map(|part| part.share(n)).sum::<u64>(), n);
            let numbers = parts
                .iter()
                .flat_map(|part| (0..part.share(n)).map(|i| part.in_test(i)));
            let mut numbers: Vec<_> = numbers.collect();
            numbers.sort_unstable();
            assert_eq!(numbers, (0..n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn partition_shared_iterations_sum() {
        let spec = ExecutorSpec::SharedIterations {
            vus: 5,
            iterations: 101,
            max_duration: Duration::from_secs(600),
        };
        let total: u64 = (0..4)
            .map(|i| match partition_spec(&spec, Partition::one(i, 4)) {
                ExecutorSpec::SharedIterations { iterations, .. } => iterations,
                _ => unreachable!(),
            })
            .sum();
        assert_eq!(total, 101);
    }

    #[test]
    fn partition_never_zeroes_arrival_workers() {
        let spec = ExecutorSpec::ConstantArrivalRate {
            rate: 10.0,
            duration: Duration::from_secs(10),
            pre_allocated_vus: 2,
            max_vus: 2,
        };
        for i in 0..5 {
            match partition_spec(&spec, Partition::one(i, 5)) {
                ExecutorSpec::ConstantArrivalRate {
                    pre_allocated_vus,
                    max_vus,
                    ..
                } => {
                    assert!(pre_allocated_vus >= 1);
                    assert!(max_vus >= 1);
                }
                _ => unreachable!(),
            }
        }
    }
}
