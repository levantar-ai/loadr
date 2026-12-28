//! The load agent: connects to a controller, registers, receives assignments,
//! runs partitioned test plans and streams metric deltas back.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use loadr_core::{
    Aggregator, Cause, Engine, EngineOptions, Output, ProtocolRegistry, RunHandle, RunStatus,
    Sample, ScriptEngine, Snapshot, Summary, Tags,
};
use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};

use crate::error::AgentError;
use crate::pb;
use crate::pb::agent_message::Msg as AgentMsg;
use crate::pb::controller_message::Msg as CtrlMsg;
use crate::pb::coordination_client::CoordinationClient;
use crate::{now_unix_ms, PROTOCOL_VERSION};

/// Builds a [`ProtocolRegistry`] for one run from the plan's HTTP defaults and
/// the run's base directory (where data files were materialized).
pub type ProtocolFactory = Arc<
    dyn Fn(&loadr_config::HttpDefaults, &std::path::Path) -> Result<ProtocolRegistry, String>
        + Send
        + Sync,
>;

/// Builds a script engine for one run from the plan's `js:` block and the
/// run's base directory.
pub type ScriptFactory = Arc<
    dyn Fn(&loadr_config::JsConfig, &std::path::Path) -> Result<Arc<dyn ScriptEngine>, String>
        + Send
        + Sync,
>;

/// Injected runtime dependencies (keeps `loadr-agent` decoupled from the
/// protocol and JS crates).
#[derive(Clone)]
pub struct RunnerDeps {
    pub protocols: ProtocolFactory,
    pub script: Option<ScriptFactory>,
    /// Adds what the plan's text leaves out, given the directory of the test's files.
    pub complete: Option<PlanHook>,
}

pub type PlanHook =
    Arc<dyn Fn(&mut loadr_config::TestPlan, &Path) -> Result<(), String> + Send + Sync>;

/// TLS settings for the agent → controller channel.
#[derive(Debug, Clone, Default)]
pub struct AgentTls {
    /// CA bundle to verify the controller certificate.
    pub ca_pem: Option<PathBuf>,
    /// Client certificate for mTLS.
    pub cert_pem: Option<PathBuf>,
    /// Client private key for mTLS.
    pub key_pem: Option<PathBuf>,
    /// Override the TLS server name (when connecting by IP).
    pub domain: Option<String>,
}

/// Agent configuration.
#[derive(Clone)]
pub struct AgentConfig {
    /// Controller endpoint, e.g. `http://10.0.0.1:7777` or `https://...`.
    pub controller_addr: String,
    /// Stable agent identity. Defaults to a fresh UUID; set it explicitly to
    /// resume the same identity across restarts.
    pub agent_id: Option<String>,
    pub agent_name: String,
    pub labels: HashMap<String, String>,
    pub tls: Option<AgentTls>,
    /// Where assignment data files are materialized (`<work_dir>/<run_id>/`).
    pub work_dir: PathBuf,
    pub deps: RunnerDeps,
}

/// The run currently executing (or armed and waiting for `Start`).
struct ActiveRun {
    run_id: String,
    handle: RunHandle,
    start_tx: Option<oneshot::Sender<i64>>,
}

type SharedRun = Arc<Mutex<Option<ActiveRun>>>;

/// The last run that ended. A connection may break with the outcome on its way, so each
/// new one begins with it.
struct EndedRun {
    run_id: String,
    /// Once it was sent. Until then it waits behind the last metrics of the run.
    outcome: Option<pb::AgentMessage>,
}

type SharedEnd = Arc<Mutex<Option<EndedRun>>>;

fn ends(ended: &SharedEnd, run_id: &str) {
    *ended.lock() = Some(EndedRun {
        run_id: run_id.to_string(),
        outcome: None,
    });
}

enum SessionEnd {
    Shutdown,
    Disconnected,
}

/// The load agent. [`Agent::run`] connects, registers and serves assignments
/// until the shutdown token fires, reconnecting with backoff on stream errors.
pub struct Agent;

impl Agent {
    /// Run the agent loop to completion (until `shutdown` is cancelled).
    pub async fn run(config: AgentConfig, shutdown: CancellationToken) -> Result<(), AgentError> {
        let agent_id = config
            .agent_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let endpoint = build_endpoint(&config)?;
        let current: SharedRun = Arc::new(Mutex::new(None));
        let ended: SharedEnd = Arc::new(Mutex::new(None));
        // The uplink outlives individual connections so run events and metric
        // batches queued during a reconnect are delivered afterwards.
        let (uplink_tx, mut uplink_rx) = mpsc::channel::<pb::AgentMessage>(256);
        let mut backoff = Duration::from_millis(500);

        while !shutdown.is_cancelled() {
            let outcome = match endpoint.connect().await {
                Ok(channel) => {
                    run_session(
                        channel,
                        &config,
                        &agent_id,
                        &current,
                        &ended,
                        &uplink_tx,
                        &mut uplink_rx,
                        &shutdown,
                    )
                    .await
                }
                Err(e) => Err(AgentError::Transport(format!("connect failed: {e}"))),
            };
            match outcome {
                Ok(SessionEnd::Shutdown) => break,
                Ok(SessionEnd::Disconnected) => {
                    backoff = Duration::from_millis(500);
                    tracing::warn!(agent_id = %agent_id, "controller connection lost; reconnecting");
                }
                Err(e) => {
                    tracing::warn!(agent_id = %agent_id, error = %e, "controller connection failed");
                }
            }
            if shutdown.is_cancelled() {
                break;
            }
            let jitter = Duration::from_millis(u64::from(now_unix_ms() as u32 % 250));
            tokio::select! {
                _ = tokio::time::sleep(backoff + jitter) => {}
                _ = shutdown.cancelled() => break,
            }
            backoff = (backoff * 2).min(Duration::from_secs(15));
        }

        if let Some(run) = current.lock().take() {
            run.handle.kill("agent shutting down");
        }
        Ok(())
    }
}

/// Assignments carry the test's data files and npm packages; gRPC's default
/// limit is 4 MiB.
const MAX_ASSIGNMENT_SIZE: usize = 64 * 1024 * 1024;

fn build_endpoint(config: &AgentConfig) -> Result<Endpoint, AgentError> {
    let mut endpoint = Channel::from_shared(config.controller_addr.clone())
        .map_err(|e| AgentError::Config(format!("invalid controller address: {e}")))?
        .connect_timeout(Duration::from_secs(5));
    if let Some(tls) = &config.tls {
        let mut tls_cfg = ClientTlsConfig::new();
        if let Some(ca) = &tls.ca_pem {
            tls_cfg = tls_cfg.ca_certificate(Certificate::from_pem(read_file(ca)?));
        }
        if let (Some(cert), Some(key)) = (&tls.cert_pem, &tls.key_pem) {
            tls_cfg = tls_cfg.identity(Identity::from_pem(read_file(cert)?, read_file(key)?));
        }
        if let Some(domain) = &tls.domain {
            tls_cfg = tls_cfg.domain_name(domain.clone());
        }
        endpoint = endpoint
            .tls_config(tls_cfg)
            .map_err(|e| AgentError::Tls(e.to_string()))?;
    }
    Ok(endpoint)
}

fn read_file(path: &Path) -> Result<Vec<u8>, AgentError> {
    std::fs::read(path).map_err(|e| AgentError::Io {
        path: path.display().to_string(),
        source: e,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_session(
    channel: Channel,
    config: &AgentConfig,
    agent_id: &str,
    current: &SharedRun,
    ended: &SharedEnd,
    uplink_tx: &mpsc::Sender<pb::AgentMessage>,
    uplink_rx: &mut mpsc::Receiver<pb::AgentMessage>,
    shutdown: &CancellationToken,
) -> Result<SessionEnd, AgentError> {
    let mut client =
        CoordinationClient::new(channel).max_decoding_message_size(MAX_ASSIGNMENT_SIZE);
    let (tx, rx) = mpsc::channel::<pb::AgentMessage>(64);

    // Queue Register before opening the stream: the controller only answers
    // the Session call once it has read the registration.
    let running = current.lock().as_ref().map(|r| r.run_id.clone());
    let (last, outcome) = match ended.lock().as_ref() {
        Some(ended) => (Some(ended.run_id.clone()), ended.outcome.clone()),
        None => (None, None),
    };
    let resume_run_id = running.or(last).unwrap_or_default();
    let register = pb::AgentMessage {
        msg: Some(AgentMsg::Register(pb::Register {
            agent_id: agent_id.to_string(),
            agent_name: config.agent_name.clone(),
            protocol_version: PROTOCOL_VERSION,
            loadr_version: env!("CARGO_PKG_VERSION").to_string(),
            cpu_cores: std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(1),
            labels: config.labels.clone(),
            resume_run_id,
        })),
    };
    for message in [register].into_iter().chain(outcome) {
        tx.try_send(message)
            .map_err(|_| AgentError::Transport("could not queue register message".into()))?;
    }

    let mut inbound = client
        .session(ReceiverStream::new(rx))
        .await
        .map_err(|e| AgentError::Transport(format!("session open failed: {e}")))?
        .into_inner();

    let mut registered = false;
    let mut heartbeat = tokio::time::interval(Duration::from_secs(2));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let end = |registered: bool| -> Result<SessionEnd, AgentError> {
        if registered {
            Ok(SessionEnd::Disconnected)
        } else {
            Err(AgentError::Transport(
                "disconnected before registration completed".into(),
            ))
        }
    };

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(SessionEnd::Shutdown),
            msg = uplink_rx.recv() => {
                if let Some(m) = msg {
                    if let Some(AgentMsg::Event(event)) = &m.msg {
                        let mut ended = ended.lock();
                        let ended = ended.as_mut().filter(|it| it.run_id == event.run_id);
                        if let Some(ended) = ended.filter(|_| event.kind != "started") {
                            ended.outcome = Some(m.clone());
                        }
                    }
                    if tx.send(m).await.is_err() {
                        return end(registered);
                    }
                }
            }
            res = inbound.message() => {
                match res {
                    Ok(Some(cm)) => {
                        handle_controller_message(
                            cm,
                            config,
                            current,
                            ended,
                            uplink_tx,
                            &mut registered,
                        )
                        .await;
                    }
                    Ok(None) => return end(registered),
                    Err(status) => {
                        tracing::warn!(error = %status, "controller stream error");
                        return end(registered);
                    }
                }
            }
            _ = heartbeat.tick() => {
                if tx.send(make_heartbeat(current)).await.is_err() {
                    return end(registered);
                }
            }
        }
    }
}

async fn handle_controller_message(
    cm: pb::ControllerMessage,
    config: &AgentConfig,
    current: &SharedRun,
    ended: &SharedEnd,
    uplink_tx: &mpsc::Sender<pb::AgentMessage>,
    registered: &mut bool,
) {
    match cm.msg {
        Some(CtrlMsg::Registered(r)) => {
            if r.protocol_version != PROTOCOL_VERSION {
                tracing::warn!(
                    controller = r.protocol_version,
                    agent = PROTOCOL_VERSION,
                    "coordination protocol version mismatch"
                );
            }
            *registered = true;
            tracing::info!(controller_id = %r.controller_id, "registered with controller");
        }
        Some(CtrlMsg::Assignment(a)) => {
            let run_id = a.run_id.clone();
            if let Err(detail) = handle_assignment(a, config, current, ended, uplink_tx) {
                tracing::warn!(run_id = %run_id, error = %detail, "assignment failed");
                ends(ended, &run_id);
                let _ = uplink_tx
                    .send(failed_event(&run_id, detail, Some(Cause::Config)))
                    .await;
            }
        }
        Some(CtrlMsg::Start(s)) => {
            let mut cur = current.lock();
            if let Some(run) = cur.as_mut() {
                if run.run_id == s.run_id {
                    if let Some(start_tx) = run.start_tx.take() {
                        let _ = start_tx.send(s.start_unix_ms);
                    }
                }
            }
        }
        Some(CtrlMsg::Control(c)) => {
            let handle = current
                .lock()
                .as_ref()
                .filter(|r| r.run_id == c.run_id)
                .map(|r| r.handle.clone());
            let Some(handle) = handle else {
                tracing::debug!(run_id = %c.run_id, "control for unknown run ignored");
                return;
            };
            match c.action.as_str() {
                "stop" => handle.stop("controller requested stop"),
                "kill" => handle.kill("controller requested kill"),
                "pause" => handle.pause(true),
                "resume" => handle.pause(false),
                "scale" => {
                    if let Err(e) = handle.scale(&c.scenario, c.value) {
                        tracing::warn!(scenario = %c.scenario, error = %e, "scale failed");
                    }
                }
                other => tracing::warn!(action = other, "unknown control action"),
            }
        }
        None => {}
    }
}

/// Materialize an assignment, build the engine and arm it behind the start
/// barrier. Returns a human-readable failure reason on error.
fn handle_assignment(
    a: pb::Assignment,
    config: &AgentConfig,
    current: &SharedRun,
    ended: &SharedEnd,
    uplink_tx: &mpsc::Sender<pb::AgentMessage>,
) -> Result<(), String> {
    {
        let cur = current.lock();
        if let Some(run) = cur.as_ref() {
            if run.run_id == a.run_id {
                // Duplicate assignment (e.g. after a resume): keep the run.
                return Ok(());
            }
            if !matches!(run.handle.status(), RunStatus::Finished { .. }) {
                return Err(format!("agent is busy with run {}", run.run_id));
            }
        }
    }
    if a.partition_count == 0 || a.partition_index >= a.partition_count {
        return Err(format!(
            "invalid partition {}/{}",
            a.partition_index, a.partition_count
        ));
    }
    validate_run_id(&a.run_id).map_err(|e| e.to_string())?;
    let run_dir = config.work_dir.join(&a.run_id);
    std::fs::create_dir_all(&run_dir)
        .map_err(|e| format!("cannot create {}: {e}", run_dir.display()))?;
    materialize_files(&run_dir, &a.files).map_err(|e| e.to_string())?;

    let yaml =
        std::str::from_utf8(&a.plan_yaml).map_err(|e| format!("plan is not valid UTF-8: {e}"))?;
    let mut load_opts = loadr_config::LoadOptions::new();
    if !a.env.is_empty() {
        load_opts.env = Some(a.env.clone());
    }
    let loaded = loadr_config::load_str_with_base(yaml, &run_dir, &load_opts)
        .map_err(|e| format!("invalid plan: {e}"))?;
    let mut plan = loaded.plan;
    if let Some(complete) = &config.deps.complete {
        complete(&mut plan, &run_dir)?;
    }

    loadr_core::engine::resolve_settings(&mut plan)?;
    let protocols = (config.deps.protocols)(&plan.defaults.http, &run_dir)?;
    let script = match (&plan.js, &config.deps.script) {
        (Some(js), Some(factory)) => Some(factory(js, &run_dir)?),
        (Some(_), None) => {
            return Err("plan uses JavaScript but this agent has no script engine".into())
        }
        _ => None,
    };

    let mut extra_tags = Tags::new();
    extra_tags.insert("instance".to_string(), config.agent_name.clone());

    let output = DeltaOutput {
        run_id: a.run_id.clone(),
        agg: Aggregator::new(),
        uplink: uplink_tx.clone(),
    };
    let engine = Engine::new(
        plan,
        run_dir,
        EngineOptions {
            run_id: Some(a.run_id.clone()),
            protocols,
            script,
            outputs: vec![Box::new(output)],
            partition: Some(loadr_core::Partition::one(
                a.partition_index,
                a.partition_count,
            )),
            extra_tags,
            snapshot_interval: Duration::from_millis(500),
            ..Default::default()
        },
    )
    .map_err(|e| format!("engine setup failed: {e}"))?;

    let handle = engine.handle();
    let (start_tx, start_rx) = oneshot::channel::<i64>();
    *current.lock() = Some(ActiveRun {
        run_id: a.run_id.clone(),
        handle,
        start_tx: Some(start_tx),
    });
    spawn_run(
        engine,
        start_rx,
        a.run_id,
        uplink_tx.clone(),
        current.clone(),
        ended.clone(),
    );
    Ok(())
}

/// Hold the engine ready, wait for the synchronized start, run to completion
/// and report the outcome.
fn spawn_run(
    engine: Engine,
    start_rx: oneshot::Receiver<i64>,
    run_id: String,
    uplink: mpsc::Sender<pb::AgentMessage>,
    current: SharedRun,
    ended: SharedEnd,
) {
    tokio::spawn(async move {
        let clear = |current: &SharedRun, run_id: &str| {
            let mut cur = current.lock();
            if cur.as_ref().map(|r| r.run_id == run_id).unwrap_or(false) {
                *cur = None;
            }
        };
        let Ok(start_ms) = start_rx.await else {
            tracing::debug!(run_id = %run_id, "assignment dropped before start");
            clear(&current, &run_id);
            return;
        };
        let now = now_unix_ms() as i64;
        if start_ms > now {
            tokio::time::sleep(Duration::from_millis((start_ms - now) as u64)).await;
        }
        let _ = uplink
            .send(run_event(&run_id, "started", String::new(), Vec::new()))
            .await;
        let result = engine.run().await;
        ends(&ended, &run_id);
        match result {
            Ok(result) => {
                let summary_json = serde_json::to_vec(&result.summary).unwrap_or_default();
                let (kind, detail) = match result.aborted {
                    Some(reason) => ("aborted", reason),
                    None => ("finished", String::new()),
                };
                let _ = uplink
                    .send(run_event(&run_id, kind, detail, summary_json))
                    .await;
            }
            Err(e) => {
                let _ = uplink
                    .send(failed_event(&run_id, e.to_string(), e.cause()))
                    .await;
            }
        }
        clear(&current, &run_id);
    });
}

fn run_event(run_id: &str, kind: &str, detail: String, summary_json: Vec<u8>) -> pb::AgentMessage {
    pb::AgentMessage {
        msg: Some(AgentMsg::Event(pb::RunEvent {
            run_id: run_id.to_string(),
            kind: kind.to_string(),
            detail,
            summary_json,
            cause: String::new(),
        })),
    }
}

fn failed_event(run_id: &str, detail: String, cause: Option<Cause>) -> pb::AgentMessage {
    let cause = serde_json::to_value(cause).unwrap_or_default();
    pb::AgentMessage {
        msg: Some(AgentMsg::Event(pb::RunEvent {
            run_id: run_id.to_string(),
            kind: "failed".to_string(),
            detail,
            summary_json: Vec::new(),
            cause: cause.as_str().unwrap_or_default().to_string(),
        })),
    }
}

fn make_heartbeat(current: &SharedRun) -> pb::AgentMessage {
    let (run_id, run_state, active_vus) = match current.lock().as_ref() {
        Some(run) => {
            let state = match run.handle.status() {
                RunStatus::Pending => "pending",
                RunStatus::Running => "running",
                RunStatus::Stopping => "stopping",
                RunStatus::Finished { .. } => "finished",
            };
            let vus = run
                .handle
                .snapshot()
                .find("vus")
                .and_then(|s| s.agg.last)
                .unwrap_or(0.0);
            (run.run_id.clone(), state.to_string(), vus.max(0.0) as u64)
        }
        None => (String::new(), "idle".to_string(), 0),
    };
    pb::AgentMessage {
        msg: Some(AgentMsg::Heartbeat(pb::Heartbeat {
            active_vus,
            cpu_load: 0.0,
            run_id,
            run_state,
        })),
    }
}

/// Validate a data-file relative path: it must be relative and contain only
/// normal components (no `..`, no `.`, no root or prefix).
pub fn validate_data_file_path(path: &str) -> Result<(), AgentError> {
    if path.is_empty() {
        return Err(AgentError::Security("empty data file path".into()));
    }
    let p = Path::new(path);
    if p.is_absolute() || path.starts_with('/') || path.starts_with('\\') {
        return Err(AgentError::Security(format!(
            "absolute data file path `{path}` rejected"
        )));
    }
    if !p.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(AgentError::Security(format!(
            "data file path `{path}` must not contain `..`, `.` or a root"
        )));
    }
    Ok(())
}

/// Run ids become directory names; require a single normal path component.
fn validate_run_id(run_id: &str) -> Result<(), AgentError> {
    if run_id.is_empty() || run_id.contains('/') || run_id.contains('\\') || run_id.contains("..") {
        return Err(AgentError::Security(format!("invalid run id `{run_id}`")));
    }
    Ok(())
}

fn materialize_files(dir: &Path, files: &[pb::DataFile]) -> Result<(), AgentError> {
    for f in files {
        validate_data_file_path(&f.relative_path)?;
        let path = dir.join(&f.relative_path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| AgentError::Io {
                path: parent.display().to_string(),
                source: e,
            })?;
        }
        std::fs::write(&path, &f.content).map_err(|e| AgentError::Io {
            path: path.display().to_string(),
            source: e,
        })?;
    }
    Ok(())
}

/// An [`Output`] that owns its own [`Aggregator`], records every sample into
/// it and ships drained [`loadr_core::MetricsDelta`]s to the controller on
/// each engine snapshot (plus one final flush at the end of the run).
struct DeltaOutput {
    run_id: String,
    agg: Aggregator,
    uplink: mpsc::Sender<pb::AgentMessage>,
}

impl DeltaOutput {
    fn batch(&self, delta: &loadr_core::MetricsDelta) -> Option<pb::AgentMessage> {
        let delta_json = serde_json::to_vec(delta).ok()?;
        Some(pb::AgentMessage {
            msg: Some(AgentMsg::Metrics(pb::MetricsBatch {
                run_id: self.run_id.clone(),
                delta_json,
            })),
        })
    }
}

#[async_trait]
impl Output for DeltaOutput {
    fn name(&self) -> &str {
        "controller-delta"
    }

    async fn on_samples(&mut self, samples: &[Sample]) {
        for sample in samples {
            self.agg.record(sample);
        }
    }

    async fn on_snapshot(&mut self, _snapshot: &Snapshot) {
        let delta = self.agg.take_delta();
        if delta.series.is_empty() {
            return;
        }
        let Some(msg) = self.batch(&delta) else {
            return;
        };
        // Never block the aggregator: when the uplink is congested (e.g. a
        // reconnect in progress) fold the delta back in and retry next flush.
        if self.uplink.try_send(msg).is_err() {
            self.agg.merge_delta(&delta);
        }
    }

    async fn finish(&mut self, _summary: &Summary) {
        let delta = self.agg.take_delta();
        if delta.series.is_empty() {
            return;
        }
        if let Some(msg) = self.batch(&delta) {
            let _ = self.uplink.send(msg).await;
        }
    }
}
