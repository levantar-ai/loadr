//! The run orchestrator: wires config, scenarios, metrics, thresholds,
//! outputs and the script engine into one run with live control.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use loadr_config::{Template, TestPlan};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::aggregate::{Aggregator, Snapshot};
use crate::error::{Cause, EngineError, ScriptError};
use crate::executor::{partition_spec, run_scenario, ExecEnv, Partition, ScenarioRunSpec};
use crate::flow::{FlowRunner, Goal, ScenarioProgram, Throttle};
use crate::metrics::{BuiltinMetrics, Emission, MetricRegistry, MetricsBus, Sample, Tags};
use crate::output::Output;
use crate::protocol::ProtocolRegistry;
use crate::script::ScriptEngine;
use crate::summary::{Summary, TimelinePoint, MARKED_FAILED};
use crate::thresholds::{
    compile_thresholds, evaluate_all, evaluate_final, CompiledThreshold, ThresholdStatus,
};
use crate::vu::{RunContext, SystemTags, VuContext};

/// Run status for live consumers.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RunStatus {
    Pending,
    Running,
    Stopping,
    Finished { passed: bool },
}

/// Options for constructing an [`Engine`].
pub struct EngineOptions {
    pub run_id: Option<String>,
    pub protocols: ProtocolRegistry,
    pub script: Option<Arc<dyn ScriptEngine>>,
    pub outputs: Vec<Box<dyn Output>>,
    /// The part of the load to run. None = the whole load.
    pub partition: Option<Partition>,
    /// Leave out the script's `setup()` or `teardown()`.
    pub no_setup: bool,
    pub no_teardown: bool,
    /// Wait for [`RunHandle::pause`]`(false)` before starting the load.
    pub paused: bool,
    /// Add the figures of each group and scenario to the summary.
    pub summary_sections: bool,
    /// Extra tags on every sample (e.g. `instance` in distributed mode).
    pub extra_tags: Tags,
    pub snapshot_interval: Duration,
    /// Where to report every iteration that ends.
    pub spans: Option<mpsc::Sender<crate::output::IterationSpan>>,
    /// Told to `handleSummary()`.
    pub no_color: bool,
    /// Services to ask for secrets that the plan does not have, by their source's name.
    pub secret_services: Vec<(String, crate::vu::SecretLookup)>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        EngineOptions {
            run_id: None,
            protocols: ProtocolRegistry::new(),
            script: None,
            outputs: Vec::new(),
            partition: None,
            no_setup: false,
            no_teardown: false,
            paused: false,
            summary_sections: false,
            extra_tags: Tags::new(),
            snapshot_interval: Duration::from_secs(1),
            spans: None,
            no_color: false,
            secret_services: Vec::new(),
        }
    }
}

/// The result of a completed run.
#[derive(Debug)]
pub struct RunResult {
    pub summary: Summary,
    /// All thresholds passed.
    pub passed: bool,
    pub aborted: Option<String>,
    /// Text returned by the JS `handleSummary(data)` hook, if exported.
    pub custom_summary: Option<String>,
    /// Files returned by `handleSummary()`: (path, content).
    pub summary_files: Vec<(String, String)>,
}

/// Cloneable live handle: snapshots, status, stop/pause/scale.
#[derive(Clone)]
pub struct RunHandle {
    pub run_id: Arc<str>,
    snapshots: watch::Receiver<Arc<Snapshot>>,
    thresholds: watch::Receiver<Arc<Vec<ThresholdStatus>>>,
    status: watch::Receiver<RunStatus>,
    soft_stop: CancellationToken,
    hard_stop: CancellationToken,
    pause: Arc<watch::Sender<bool>>,
    stop_reason: Arc<parking_lot::Mutex<Option<(Cause, String)>>>,
    scale: Arc<parking_lot::Mutex<HashMap<String, watch::Sender<u64>>>>,
}

impl RunHandle {
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snapshots.borrow().clone()
    }

    pub fn watch_snapshots(&self) -> watch::Receiver<Arc<Snapshot>> {
        self.snapshots.clone()
    }

    pub fn threshold_statuses(&self) -> Arc<Vec<ThresholdStatus>> {
        self.thresholds.borrow().clone()
    }

    pub fn status(&self) -> RunStatus {
        self.status.borrow().clone()
    }

    pub fn watch_status(&self) -> watch::Receiver<RunStatus> {
        self.status.clone()
    }

    /// Graceful stop: no new iterations; in-flight ones get their grace period.
    pub fn stop(&self, reason: impl Into<String>) {
        *self.stop_reason.lock() = Some((Cause::Stopped, reason.into()));
        self.soft_stop.cancel();
    }

    /// Immediate abort.
    pub fn kill(&self, reason: impl Into<String>) {
        *self.stop_reason.lock() = Some((Cause::Stopped, reason.into()));
        self.soft_stop.cancel();
        self.hard_stop.cancel();
    }

    pub fn pause(&self, paused: bool) {
        // `send` would drop it while nothing listens, before the test runs.
        self.pause.send_replace(paused);
    }

    pub fn is_paused(&self) -> bool {
        *self.pause.borrow()
    }

    /// Scale an `externally-controlled` scenario to `vus`.
    pub fn scale(&self, scenario: &str, vus: u64) -> Result<(), String> {
        let map = self.scale.lock();
        match map.get(scenario) {
            Some(tx) => {
                let _ = tx.send(vus);
                Ok(())
            }
            None => Err(format!(
                "scenario `{scenario}` is not externally controlled (available: {})",
                map.keys().cloned().collect::<Vec<_>>().join(", ")
            )),
        }
    }

    pub fn externally_controlled_scenarios(&self) -> Vec<String> {
        self.scale.lock().keys().cloned().collect()
    }
}

struct PreparedScenario {
    run_spec: ScenarioRunSpec,
    program: Arc<ScenarioProgram>,
}

/// The engine for one test run.
pub struct Engine {
    plan_name: Option<String>,
    run_id: Arc<str>,
    scenarios: Vec<PreparedScenario>,
    thresholds: Vec<CompiledThreshold>,
    run_ctx: Arc<RunContext>,
    protocols: Arc<ProtocolRegistry>,
    script: Option<Arc<dyn ScriptEngine>>,
    outputs: Vec<Box<dyn Output>>,
    builtins: Arc<BuiltinMetrics>,
    snapshot_interval: Duration,
    http_defaults: Arc<loadr_config::HttpDefaults>,
    standalone: bool,
    summary_trend_stats: Vec<String>,
    summary_time_unit: Option<loadr_config::TimeUnit>,
    summary_sections: bool,
    no_setup: bool,
    no_teardown: bool,
    // Handle plumbing.
    handle: RunHandle,
    snapshots_tx: watch::Sender<Arc<Snapshot>>,
    thresholds_tx: watch::Sender<Arc<Vec<ThresholdStatus>>>,
    /// Trends that are no times.
    numbers: std::collections::BTreeSet<String>,
    no_color: bool,
    status_tx: watch::Sender<RunStatus>,
    external_targets: HashMap<String, watch::Receiver<u64>>,
}

impl Engine {
    pub fn new(
        plan: TestPlan,
        base_dir: PathBuf,
        opts: EngineOptions,
    ) -> Result<Engine, EngineError> {
        let mut plan = plan;
        // Extra tags become defaults so every program embeds them.
        for (k, v) in &opts.extra_tags {
            plan.defaults.tags.insert(k.clone(), v.clone());
        }

        let env = crate::script::env();

        // Static interpolation of variables (env-only references).
        let mut variables = serde_json::Map::new();
        for (name, value) in &plan.variables {
            let resolved = resolve_static_value(value, &env)
                .map_err(|e| EngineError::Config(format!("variable `{name}`: {e}")))?;
            variables.insert(name.clone(), resolved);
        }

        // Secrets.
        let mut secrets = HashMap::new();
        for (name, source) in &plan.secrets {
            let value = if let Some(value) = &source.value {
                value.clone()
            } else if let Some(var) = &source.env {
                env.get(var).cloned().ok_or_else(|| {
                    EngineError::Config(format!(
                        "secret `{name}`: environment variable `{var}` is not set"
                    ))
                })?
            } else if let Some(file) = &source.file {
                let resolved = if file.is_absolute() {
                    file.clone()
                } else {
                    base_dir.join(file)
                };
                std::fs::read_to_string(&resolved)
                    .map_err(|e| EngineError::Io {
                        path: resolved.display().to_string(),
                        source: e,
                    })?
                    .trim()
                    .to_string()
            } else {
                return Err(EngineError::Config(format!(
                    "secret `{name}` has no `env` or `file` source"
                )));
            };
            secrets.insert(name.clone(), value);
        }

        // Metrics registry: builtins + YAML custom metrics.
        let registry = Arc::new(MetricRegistry::with_builtins());
        for (name, def) in &plan.metrics {
            registry
                .register(name, def.kind.into(), def.time, def.description.clone())
                .map_err(EngineError::Config)?;
        }
        let builtins = Arc::new(BuiltinMetrics::resolve(&registry));

        // Data feeds.
        let data = crate::data::DataFeeds::load(&plan.data, &base_dir)?;

        let run_ctx = Arc::new(RunContext {
            variables,
            secrets,
            env,
            data,
            registry,
            base_dir: base_dir.clone(),
            setup_data: parking_lot::RwLock::new(serde_json::Value::Null),
            started: parking_lot::RwLock::new(std::time::Instant::now()),
            counts: Default::default(),
        });

        let _ = run_ctx.counts.options.set(script_options(&plan));
        let _ = run_ctx.counts.services.sources.set(opts.secret_services);
        if let Some(spans) = opts.spans {
            let _ = run_ctx.counts.spans.set(spans);
        }

        // Thresholds.
        let mut thresholds = compile_thresholds(&plan.thresholds).map_err(EngineError::Config)?;
        crate::thresholds::count_nothing_as_zero(&mut thresholds, &plan);

        let needed = thresholds.iter().flat_map(|t| t.selector.tags.iter());
        let needed: Vec<&str> = needed.map(|(name, _)| name.as_str()).collect();
        let system_tags = plan.defaults.system_tags.as_deref();
        if let Some(system_tags) = SystemTags::choose(system_tags, &needed) {
            let _ = run_ctx.counts.system_tags.set(system_tags);
        }

        // Scenarios.
        let mut scenarios = Vec::new();
        let mut external_targets = HashMap::new();
        let scale_map: HashMap<String, watch::Sender<u64>> = HashMap::new();
        let scale = Arc::new(parking_lot::Mutex::new(scale_map));
        let test_throttle = plan.defaults.http.requests_per_second;
        // Every agent sends its share.
        let part = opts.partition.map_or(1.0, Partition::fraction);
        let test_throttle = test_throttle.map(|rate| Arc::new(Throttle::new(rate * part)));
        if let Some(partition) = opts.partition {
            let _ = run_ctx.counts.partition.set(partition);
        }
        for (name, scenario) in &plan.scenarios {
            let mut spec = scenario
                .executor_spec()
                .map_err(|e| EngineError::Config(format!("scenario `{name}`: {e}")))?;
            if let Some(partition) = opts.partition {
                spec = partition_spec(&spec, partition);
            }
            if let loadr_config::ExecutorSpec::ExternallyControlled { .. } = &spec {
                let (tx, rx) = watch::channel(0u64);
                scale.lock().insert(name.clone(), tx);
                external_targets.insert(name.clone(), rx);
            }
            let mut program = ScenarioProgram::compile(&plan, name, scenario, &base_dir)?;
            program.test_throttle = test_throttle.clone();
            let program = Arc::new(program);
            scenarios.push(PreparedScenario {
                run_spec: ScenarioRunSpec {
                    name: Arc::from(name.as_str()),
                    spec,
                    graceful_stop: scenario
                        .graceful_stop
                        .map(|d| d.as_duration())
                        .unwrap_or(Duration::from_secs(30)),
                    graceful_ramp_down: scenario
                        .graceful_ramp_down
                        .map(|d| d.as_duration())
                        .unwrap_or(Duration::from_secs(30)),
                },
                program,
            });
        }
        if scenarios.is_empty() {
            return Err(EngineError::Config(
                "test has no scenarios to run".to_string(),
            ));
        }

        let run_id: Arc<str> = Arc::from(
            opts.run_id
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
                .as_str(),
        );
        let (snapshots_tx, snapshots_rx) = watch::channel(Arc::new(Snapshot::default()));
        let (thresholds_tx, thresholds_rx) = watch::channel(Arc::new(Vec::new()));
        let (status_tx, status_rx) = watch::channel(RunStatus::Pending);
        let (pause_tx, _pause_rx) = watch::channel(opts.paused);
        let handle = RunHandle {
            run_id: run_id.clone(),
            snapshots: snapshots_rx,
            thresholds: thresholds_rx,
            status: status_rx,
            soft_stop: CancellationToken::new(),
            hard_stop: CancellationToken::new(),
            pause: Arc::new(pause_tx),
            stop_reason: Arc::new(parking_lot::Mutex::new(None)),
            scale,
        };

        Ok(Engine {
            plan_name: plan.name.clone(),
            run_id,
            scenarios,
            thresholds,
            run_ctx,
            protocols: Arc::new(opts.protocols),
            script: opts.script,
            outputs: opts.outputs,
            builtins,
            snapshot_interval: opts.snapshot_interval,
            http_defaults: Arc::new(plan.defaults.http.clone()),
            standalone: plan.js.as_ref().is_some_and(|js| js.standalone),
            summary_trend_stats: plan.summary_trend_stats.clone(),
            summary_time_unit: plan.summary_time_unit,
            summary_sections: opts.summary_sections,
            no_setup: opts.no_setup,
            no_teardown: opts.no_teardown,
            handle,
            snapshots_tx,
            thresholds_tx,
            numbers: crate::summary::number_trends(&plan),
            no_color: opts.no_color,
            status_tx,
            external_targets,
        })
    }

    pub fn handle(&self) -> RunHandle {
        self.handle.clone()
    }

    /// Run the test to completion.
    pub async fn run(mut self) -> Result<RunResult, EngineError> {
        let started_ms = crate::metrics::now_millis();
        let (bus, samples_rx) = MetricsBus::new();
        self.status_tx.send_replace(RunStatus::Running);

        // Abort channel: threshold failures, abort_test assertions.
        let (abort_tx, mut abort_rx) = mpsc::unbounded_channel::<(Cause, String)>();

        // Start outputs.
        let mut outputs = std::mem::take(&mut self.outputs);
        for output in &mut outputs {
            output.start().await?;
        }

        // Aggregator task.
        let agg_task = {
            let snapshots_tx = self.snapshots_tx.clone();
            let thresholds_tx = self.thresholds_tx.clone();
            let thresholds = std::mem::take(&mut self.thresholds);
            let abort_tx = abort_tx.clone();
            let interval = self.snapshot_interval;
            tokio::spawn(aggregator_loop(
                samples_rx,
                Arc::clone(&self.builtins),
                outputs,
                thresholds,
                snapshots_tx,
                thresholds_tx,
                abort_tx,
                interval,
            ))
        };

        // A FlowRunner for setup/teardown host calls (plan-level defaults).
        let lifecycle_program = Arc::new(ScenarioProgram {
            name: Arc::from("setup"),
            steps: Vec::new(),
            exec: None,
            on_start: None,
            on_stop: None,
            think_time: None,
            pacing: None,
            throttle: None,
            test_throttle: None,
            faults: None,
            barriers: parking_lot::Mutex::new(std::collections::HashMap::new()),
            tags: Arc::new({
                let mut t = Tags::new();
                t.insert("scenario".into(), "setup".into());
                t
            }),
            http: self.http_defaults.clone(),
            cookies_auto: self.http_defaults.cookies,
            standalone: self.standalone,
            env: Default::default(),
            min_iteration_duration: Duration::ZERO,
            goal: Goal::Iterations(1),
            executor: Default::default(),
            start_time: Duration::ZERO,
            iterations: Default::default(),
        });
        let lifecycle_runner = Arc::new(FlowRunner {
            program: lifecycle_program,
            protocols: self.protocols.clone(),
            builtins: self.builtins.clone(),
        });

        // setup()
        if let Some(script) = self.script.as_ref().filter(|_| !self.no_setup) {
            let mut vu = VuContext::new(
                0,
                Arc::from("setup"),
                lifecycle_runner.program.tags.clone(),
                bus.clone(),
                self.run_ctx.clone(),
                self.http_defaults.cookies,
            );
            let setup_result =
                crate::flow::with_host(&lifecycle_runner, &mut vu, |host| script.setup(host));
            match setup_result {
                Ok(data) => {
                    *self.run_ctx.setup_data.write() = data;
                }
                Err(e) => {
                    let text = format!("setup() failed: {e}");
                    let error = match (vu.abort.take(), e) {
                        (Some(reason), _) => EngineError::Aborted(reason),
                        (None, ScriptError::Timeout(_)) => EngineError::SetupTimeout(text),
                        (None, _) => EngineError::Script(text),
                    };
                    self.handle.kill(error.to_string());
                    // The aggregator ends once nothing can send samples any more.
                    drop((bus, lifecycle_runner, vu));
                    let _ = agg_task.await;
                    return Err(error);
                }
            }
        }

        // VU gauge reporter.
        let active_counters: Vec<Arc<AtomicU64>> = self
            .scenarios
            .iter()
            .map(|_| Arc::new(AtomicU64::new(0)))
            .collect();
        *self.run_ctx.counts.active.lock() = active_counters.clone();
        let gauge_task = {
            let bus = bus.clone();
            let builtins = self.builtins.clone();
            let counters = active_counters.clone();
            let stop = self.handle.hard_stop.clone();
            let done = CancellationToken::new();
            let done_child = done.clone();
            let task = tokio::spawn(async move {
                let tags = Arc::new(Tags::new());
                let mut max_seen = 0u64;
                let mut ticker = tokio::time::interval(Duration::from_secs(1));
                loop {
                    tokio::select! {
                        _ = ticker.tick() => {}
                        _ = stop.cancelled() => break,
                        _ = done_child.cancelled() => break,
                    }
                    let active: u64 = counters.iter().map(|c| c.load(Ordering::Relaxed)).sum();
                    max_seen = max_seen.max(active);
                    bus.gauge(&builtins.vus, active as f64, &tags);
                    bus.gauge(&builtins.vus_max, max_seen as f64, &tags);
                }
            });
            (task, done)
        };

        // Spawn scenarios.
        let vu_ids = Arc::new(AtomicU64::new(0));
        let (loading, mut loaded) = mpsc::channel(1);
        let (start_tx, start) = watch::channel(None);
        let mut scenario_tasks = Vec::new();
        let scenario_names: Vec<String> = self
            .scenarios
            .iter()
            .map(|s| s.run_spec.name.to_string())
            .collect();
        for (i, prepared) in self.scenarios.drain(..).enumerate() {
            let runner = Arc::new(FlowRunner {
                program: prepared.program.clone(),
                protocols: self.protocols.clone(),
                builtins: self.builtins.clone(),
            });
            let env = ExecEnv {
                runner,
                run_ctx: self.run_ctx.clone(),
                metrics: bus.clone(),
                builtins: self.builtins.clone(),
                script: self.script.clone(),
                soft_stop: self.handle.soft_stop.clone(),
                hard_stop: self.handle.hard_stop.clone(),
                pause: self.handle.pause.subscribe(),
                vu_ids: vu_ids.clone(),
                active_vus: active_counters[i].clone(),
                abort_tx: abort_tx.clone(),
                loading: Some(loading.clone()),
                start: start.clone(),
                external_target: self
                    .external_targets
                    .get(prepared.run_spec.name.as_ref())
                    .cloned(),
            };
            scenario_tasks.push(tokio::spawn(run_scenario(prepared.run_spec, env)));
        }
        drop(abort_tx);

        // Nobody sends: this ends when every VU that starts with the test has
        // loaded its script.
        drop(loading);
        let _ = loaded.recv().await;
        let mut paused = self.handle.pause.subscribe();
        // A threshold may already fail because of what setup() has sent.
        let early = tokio::select! {
            _ = paused.wait_for(|paused| !paused) => None,
            () = self.handle.soft_stop.cancelled() => None,
            reason = abort_rx.recv() => reason,
        };
        let now = std::time::Instant::now();
        *self.run_ctx.started.write() = now;
        bus.start_clock();
        let _ = start_tx.send(Some(now));

        // Wait for completion or abort.
        let mut aborted: Option<(Cause, String)> = None;
        let all_done = futures::future::join_all(scenario_tasks);
        tokio::pin!(all_done);
        let abort = async {
            match early {
                Some(reason) => Some(reason),
                None => abort_rx.recv().await,
            }
        };
        tokio::select! {
            biased;
            reason = abort => {
                if let Some(reason) = reason {
                    tracing::warn!(reason = %reason.1, "aborting run");
                    aborted = Some(reason.clone());
                    *self.handle.stop_reason.lock() = Some(reason);
                    let _ = self.status_tx.send(RunStatus::Stopping);
                    self.handle.soft_stop.cancel();
                    // Safety net: hard-cancel if graceful stop hangs.
                    let hard = self.handle.hard_stop.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(35)).await;
                        hard.cancel();
                    });
                    (&mut all_done).await;
                }
            }
            _ = &mut all_done => {}
            _ = self.handle.soft_stop.cancelled() => {
                let _ = self.status_tx.send(RunStatus::Stopping);
                let hard = self.handle.hard_stop.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(35)).await;
                    hard.cancel();
                });
                (&mut all_done).await;
            }
        }
        if aborted.is_none() {
            // The VU that asked for the abort may have been the last to finish.
            let reason = abort_rx.try_recv().ok();
            aborted = reason.or_else(|| self.handle.stop_reason.lock().clone());
        }
        // teardown()
        if let Some(script) = self.script.as_ref().filter(|_| !self.no_teardown) {
            let mut vu = VuContext::new(
                0,
                Arc::from("teardown"),
                lifecycle_runner.program.tags.clone(),
                bus.clone(),
                self.run_ctx.clone(),
                self.http_defaults.cookies,
            );
            let setup_data = self.run_ctx.setup_data.read().clone();
            let result = crate::flow::with_host(&lifecycle_runner, &mut vu, |host| {
                script.teardown(host, setup_data)
            });
            if let Err(e) = result {
                tracing::error!(error = %e, "teardown() failed");
                let text = format!("teardown() failed: {e}");
                aborted = aborted.or(Some(match (vu.abort.take(), e) {
                    (Some(reason), _) => (Cause::Aborted, reason),
                    (None, ScriptError::Timeout(_)) => (Cause::TeardownTimeout, text),
                    (None, _) => (Cause::Script, text),
                }));
            }
        }
        if aborted.is_none() {
            let failed = self.run_ctx.counts.failed.lock();
            let failed = failed.as_ref();
            aborted = failed.map(|why| (Cause::MarkedFailed, format!("{MARKED_FAILED}{why}")));
        }
        let (cause, aborted) = aborted.unzip();

        // Stop gauge reporter, close the bus, finish aggregation.
        gauge_task.1.cancel();
        let _ = gauge_task.0.await;
        drop(bus);
        let (mut aggregator, mut outputs, (thresholds, threshold_statuses), timeline) = agg_task
            .await
            .map_err(|e| EngineError::Other(format!("aggregator task panicked: {e}")))?;

        let mut summary = Summary::build(
            self.plan_name.clone(),
            self.run_id.to_string(),
            started_ms,
            scenario_names,
            &mut aggregator,
            threshold_statuses,
            aborted.clone(),
            timeline,
            &self.summary_trend_stats,
        );
        summary.cause = cause;
        summary.time_unit = self.summary_time_unit;
        summary.numbers = self.numbers;
        if self.summary_sections {
            summary.add_sections(&mut aggregator);
        }
        for output in &mut outputs {
            output.finish(&summary).await;
        }

        // handleSummary(data): let JS produce a custom end-of-run report.
        let mut custom_summary = None;
        let mut summary_files = Vec::new();
        if let Some(script) = &self.script {
            if script.has_function("handleSummary") {
                match script.instantiate_summary() {
                    Ok(mut vu_script) => {
                        // Detached bus: the summary VU's samples are discarded. Keep the
                        // receiver alive so sends don't fail, but never read from it.
                        let (summary_bus, _summary_rx) = MetricsBus::new();
                        let mut vu = VuContext::new(
                            0,
                            Arc::from("summary"),
                            lifecycle_runner.program.tags.clone(),
                            summary_bus,
                            self.run_ctx.clone(),
                            self.http_defaults.cookies,
                        );
                        let data = if self.standalone {
                            let setup_data = self.run_ctx.setup_data.read().clone();
                            summary.no_color = self.no_color;
                            summary.select(&thresholds, &aggregator, &self.summary_trend_stats);
                            summary.to_script_json(setup_data)
                        } else {
                            summary.to_json()
                        };
                        let result = crate::flow::with_host(&lifecycle_runner, &mut vu, |host| {
                            vu_script.call_function(host, "handleSummary", &[data])
                        });
                        match result {
                            Ok(serde_json::Value::String(s)) => custom_summary = Some(s),
                            Ok(serde_json::Value::Null) => {}
                            Ok(serde_json::Value::Object(outputs)) if self.standalone => {
                                let mut text = String::new();
                                for (target, content) in outputs {
                                    let content = match content {
                                        serde_json::Value::String(s) => s,
                                        other => other.to_string(),
                                    };
                                    match target.as_str() {
                                        "stdout" | "stderr" => text.push_str(&content),
                                        _ => summary_files.push((target, content)),
                                    }
                                }
                                custom_summary = Some(text);
                            }
                            Ok(other) => {
                                custom_summary =
                                    Some(serde_json::to_string_pretty(&other).unwrap_or_default())
                            }
                            Err(e) => tracing::error!(error = %e, "handleSummary() failed"),
                        }
                    }
                    Err(e) => tracing::error!(error = %e, "could not run handleSummary()"),
                }
            }
        }

        let passed = summary.thresholds_passed && aborted.is_none();
        let _ = self.status_tx.send(RunStatus::Finished { passed });
        Ok(RunResult {
            passed: summary.thresholds_passed,
            summary,
            aborted,
            custom_summary,
            summary_files,
        })
    }
}

/// Scenarios, thresholds and tags in the names and values that scripts use.
fn script_options(plan: &TestPlan) -> serde_json::Value {
    let camel = |name: &str| {
        let mut words = name.split('_');
        let mut out = words.next().unwrap_or_default().to_string();
        for word in words {
            if word == "vus" {
                out.push_str("VUs");
                continue;
            }
            out.push_str(&word[..1].to_uppercase());
            out.push_str(&word[1..]);
        }
        out
    };
    let scenario = |scenario: &loadr_config::Scenario| {
        let fields = serde_json::to_value(scenario).unwrap_or_default();
        let fields = fields.as_object().cloned().unwrap_or_default();
        fields
            .into_iter()
            .filter(|(name, _)| name != "flow")
            .map(|(name, value)| match value.as_str() {
                Some(kind) if name == "executor" => (name, kind.replace('_', "-").into()),
                _ => (camel(&name), value),
            })
            .collect::<serde_json::Map<_, _>>()
    };
    let scenarios: serde_json::Map<_, _> = plan
        .scenarios
        .iter()
        .map(|(name, it)| (name.clone(), scenario(it).into()))
        .collect();
    let throw = plan.defaults.http.throw_errors;
    let mut options = serde_json::json!({ "scenarios": scenarios, "throw": throw });
    if !plan.thresholds.is_empty() {
        options["thresholds"] = serde_json::json!(plan.thresholds);
    }
    if !plan.defaults.tags.is_empty() {
        options["tags"] = serde_json::json!(plan.defaults.tags);
    }
    options
}

fn record(
    agg: &mut Aggregator,
    builtins: &BuiltinMetrics,
    emission: Emission,
    samples: Option<&mut Vec<Sample>>,
) {
    match emission {
        Emission::Sample(sample) => {
            agg.record(&sample);
            if let Some(samples) = samples {
                samples.push(sample);
            }
        }
        Emission::StartClock => agg.start_clock(),
        Emission::Request(request) => {
            agg.record_all(&request.tags, request.each(builtins));
            if let Some(samples) = samples {
                samples.extend(request.each(builtins).map(|(metric, kind, value)| Sample {
                    metric: Arc::clone(metric),
                    kind,
                    value,
                    tags: Arc::clone(&request.tags),
                    timestamp_ms: request.timestamp_ms,
                }));
            }
        }
    }
}

/// The aggregator loop: drains samples, snapshots once per interval, feeds
/// outputs, and evaluates thresholds continuously.
#[allow(clippy::too_many_arguments)]
async fn aggregator_loop(
    mut samples_rx: mpsc::UnboundedReceiver<Emission>,
    builtins: Arc<BuiltinMetrics>,
    mut outputs: Vec<Box<dyn Output>>,
    thresholds: Vec<CompiledThreshold>,
    snapshots_tx: watch::Sender<Arc<Snapshot>>,
    thresholds_tx: watch::Sender<Arc<Vec<ThresholdStatus>>>,
    abort_tx: mpsc::UnboundedSender<(Cause, String)>,
    interval: Duration,
) -> (
    Aggregator,
    Vec<Box<dyn Output>>,
    (Vec<CompiledThreshold>, Vec<ThresholdStatus>),
    Vec<TimelinePoint>,
) {
    let mut agg = Aggregator::new();
    let mut timeline: Vec<TimelinePoint> = Vec::new();
    let mut batch: Vec<Sample> = Vec::with_capacity(1024);
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut abort_sent = false;

    loop {
        tokio::select! {
            maybe = samples_rx.recv() => {
                match maybe {
                    Some(emission) => {
                        // Only outputs need the samples themselves.
                        let keep = !outputs.is_empty();
                        record(&mut agg, &builtins, emission, keep.then_some(&mut batch));
                        // Opportunistically drain without yielding.
                        for _ in 0..1024 {
                            let Ok(emission) = samples_rx.try_recv() else { break };
                            record(&mut agg, &builtins, emission, keep.then_some(&mut batch));
                        }
                        if batch.len() >= 8192 {
                            for output in &mut outputs {
                                output.on_samples(&batch).await;
                            }
                            batch.clear();
                        }
                    }
                    None => break,
                }
            }
            _ = ticker.tick() => {
                if !batch.is_empty() {
                    for output in &mut outputs {
                        output.on_samples(&batch).await;
                    }
                    batch.clear();
                }
                let snapshot = Arc::new(agg.snapshot());
                timeline.push(TimelinePoint::from_snapshot(&snapshot));
                for output in &mut outputs {
                    output.on_snapshot(&snapshot).await;
                }
                let _ = snapshots_tx.send(snapshot);
                let (statuses, abort) = evaluate_all(&thresholds, &agg, agg.elapsed());
                let _ = thresholds_tx.send(Arc::new(statuses));
                if abort && !abort_sent {
                    abort_sent = true;
                    let reason = "threshold crossed (abort_on_fail)".to_string();
                    let _ = abort_tx.send((Cause::Thresholds, reason));
                }
            }
        }
    }
    if !batch.is_empty() {
        for output in &mut outputs {
            output.on_samples(&batch).await;
        }
    }
    // Final threshold evaluation over the complete data.
    let statuses = evaluate_final(&thresholds, &agg);
    let _ = thresholds_tx.send(Arc::new(statuses.clone()));
    let last_statuses = statuses;
    let final_snapshot = Arc::new(agg.snapshot());
    // Capture a trailing point for the residual window since the last tick so
    // short runs (shorter than one interval) still produce a timeline, and the
    // tail of every run is represented.
    if final_snapshot.interval_secs > 0.0
        && final_snapshot
            .series
            .iter()
            .any(|s| s.interval_count > 0 || s.metric == "vus")
    {
        timeline.push(TimelinePoint::from_snapshot(&final_snapshot));
    }
    let _ = snapshots_tx.send(final_snapshot);
    (agg, outputs, (thresholds, last_statuses), timeline)
}

/// Replace `${env.NAME}` in the settings that hold logins: those of the proxy, client
/// certificates, outputs and `observe`. Called where a test runs, not where it is read,
/// so that the values do not end up in anything written about the test.
pub fn resolve_settings(plan: &mut TestPlan) -> Result<(), String> {
    fn resolve<T: serde::Serialize + serde::de::DeserializeOwned>(
        what: &str,
        setting: &mut T,
        env: &HashMap<String, String>,
    ) -> Result<(), String> {
        let named = |e: String| format!("{what}: {e}");
        let given = serde_json::to_value(&*setting).map_err(|e| named(e.to_string()))?;
        let resolved = resolve_static_value(&given, env).map_err(named)?;
        if let Some((_, rest)) = resolved.to_string().split_once("${env.") {
            let name = rest.split('}').next().unwrap_or_default();
            return Err(named(format!("environment variable `{name}` is not set")));
        }
        if resolved != given {
            // Without the reason, which could quote a value.
            *setting = serde_json::from_value(resolved).map_err(|_| named("invalid".into()))?;
        }
        Ok(())
    }
    let env = crate::script::env();
    let http = &mut plan.defaults.http;
    resolve("defaults.http.proxy", &mut http.proxy, &env)?;
    resolve("tls.key_password", &mut http.tls.key_password, &env)?;
    resolve("tls.client_certs", &mut http.tls.client_certs, &env)?;
    resolve("outputs", &mut plan.outputs, &env)?;
    resolve("observe", &mut plan.observe, &env)
}

/// `value` with every `${env.NAME}` in it replaced.
pub fn resolve_static_value(
    value: &serde_json::Value,
    env: &HashMap<String, String>,
) -> Result<serde_json::Value, String> {
    Ok(match value {
        serde_json::Value::String(s) => {
            let tpl = Template::parse(s).map_err(|e| e.to_string())?;
            if tpl.is_literal() {
                value.clone()
            } else {
                let rendered = tpl
                    .render(|expr| {
                        expr.strip_prefix("env.")
                            .and_then(|name| env.get(name).cloned())
                            // Non-env expressions resolve at runtime; keep as-is.
                            .or(Some(format!("${{{expr}}}")))
                    })
                    .map_err(|e| e.to_string())?;
                serde_json::Value::String(rendered)
            }
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|v| resolve_static_value(v, env))
                .collect::<Result<_, _>>()?,
        ),
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(k.clone(), resolve_static_value(v, env)?);
            }
            serde_json::Value::Object(out)
        }
        other => other.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_take_variables() {
        crate::script::give_env([("SETTING_KEY".to_string(), "hunter2".to_string())]);
        let plan = |name: &str| {
            let text = format!(
                r#"
defaults:
  http:
    proxy: "http://me:${{env.{name}}}@proxy.test:3128"
    tls: {{ key_password: "${{env.{name}}}" }}
outputs:
  - {{ type: influxdb, url: "http://db.test", database: d, token: "${{env.{name}}}", interval: 5s }}
scenarios: {{ s: {{ executor: constant-vus, vus: 1, duration: 1s, flow: [] }} }}
"#
            );
            serde_yaml::from_str::<TestPlan>(&text).expect("plan")
        };
        let mut good = plan("SETTING_KEY");
        resolve_settings(&mut good).expect("resolved");
        let http = &good.defaults.http;
        assert_eq!(
            http.proxy.as_deref(),
            Some("http://me:hunter2@proxy.test:3128")
        );
        assert_eq!(http.tls.key_password.as_deref(), Some("hunter2"));
        let outputs = serde_json::to_string(&good.outputs).expect("json");
        assert!(outputs.contains(r#""token":"hunter2""#), "{outputs}");

        let error = resolve_settings(&mut plan("SETTING_NONE")).expect_err("not set");
        assert!(error.contains("`SETTING_NONE` is not set"), "{error}");
    }
}
