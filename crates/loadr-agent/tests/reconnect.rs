//! What happens when a connection breaks at a bad moment. These are the counterexamples
//! that TLC finds for `specs/tla/broken/Coordination.*`, played against the real thing.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use loadr_agent::pb::agent_message::Msg as Up;
use loadr_agent::pb::controller_message::Msg as Down;
use loadr_agent::pb::coordination_client::CoordinationClient;
use loadr_agent::pb::coordination_server::{Coordination, CoordinationServer};
use loadr_agent::pb::{self, AgentMessage, ControllerMessage};
use loadr_agent::{
    Agent, AgentConfig, Controller, ControllerConfig, ControllerHandle, RunnerDeps, SubmitOptions,
    PROTOCOL_VERSION,
};
use loadr_core::ProtocolRegistry;
use tokio::sync::mpsc;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status, Streaming};

const SOON: Duration = Duration::from_secs(10);

const PLAN: &str = "
scenarios:
  s:
    executor: shared-iterations
    vus: 1
    iterations: 1
    flow:
      - think_time: { type: constant, duration: 1ms }
";

/// An agent whose every message the test decides on.
struct Puppet {
    up: mpsc::Sender<AgentMessage>,
    down: Streaming<ControllerMessage>,
}

impl Puppet {
    async fn connect(controller: &ControllerHandle, id: &str, resume: &str) -> Self {
        let address = format!("http://{}", controller.addr());
        let mut client = CoordinationClient::connect(address).await.expect("connect");
        let (up, rx) = mpsc::channel(16);
        let register = pb::Register {
            agent_id: id.into(),
            agent_name: id.into(),
            protocol_version: PROTOCOL_VERSION,
            resume_run_id: resume.into(),
            ..Default::default()
        };
        let register = AgentMessage {
            msg: Some(Up::Register(register)),
        };
        up.send(register).await.expect("register");
        let down = client.session(ReceiverStream::new(rx)).await;
        let down = down.expect("session").into_inner();
        let mut puppet = Puppet { up, down };
        assert!(matches!(puppet.next().await, Down::Registered(_)));
        until(|| controller.agents().iter().any(|a| a.id == id && a.healthy)).await;
        puppet
    }

    async fn next(&mut self) -> Down {
        let message = tokio::time::timeout(SOON, self.down.message()).await;
        let message = message.expect("a message in time").expect("a connection");
        message.expect("a message").msg.expect("content")
    }

    async fn ends(&self, run: &str, kind: &str) {
        self.up.send(ends(run, kind)).await.expect("send");
    }
}

fn ends(run: &str, kind: &str) -> AgentMessage {
    let mut nothing = loadr_core::Aggregator::new();
    let (name, run_id) = (None, run.to_string());
    let summary = loadr_core::Summary::build(
        name,
        run_id,
        0,
        vec![],
        &mut nothing,
        vec![],
        None,
        vec![],
        &[],
    );
    AgentMessage {
        msg: Some(Up::Event(pb::RunEvent {
            run_id: run.into(),
            kind: kind.into(),
            summary_json: serde_json::to_vec(&summary).expect("json"),
            ..Default::default()
        })),
    }
}

async fn until(mut holds: impl FnMut() -> bool) {
    let wait = async {
        while !holds() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(SOON, wait).await.expect("in time");
}

fn state(controller: &ControllerHandle, run: &str) -> String {
    let mut runs = controller.runs().into_iter();
    let found = runs.find(|found| found.run_id == run);
    found.map(|run| run.state).unwrap_or_default()
}

/// Long enough that nobody is taken for lost here just because of the time.
async fn controller() -> ControllerHandle {
    let config = ControllerConfig {
        bind: ([127, 0, 0, 1], 0).into(),
        tls: None,
        agent_liveness: Duration::from_secs(60),
    };
    Controller::start(config).await.expect("controller")
}

async fn submit(controller: &ControllerHandle) -> String {
    let options = SubmitOptions {
        start_barrier: Duration::ZERO,
        ..Default::default()
    };
    controller.submit(PLAN.into(), options).await.expect("run")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_ends_when_its_agent_comes_back_without_it() {
    let controller = controller().await;
    let agent = Puppet::connect(&controller, "a", "").await;
    let run = submit(&controller).await;
    drop(agent);
    // The assignment was lost on the way, or the agent was restarted.
    let _agent = Puppet::connect(&controller, "a", "").await;
    until(|| state(&controller, &run) == "failed").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reconnected_agent_gets_the_start_and_the_stop_that_it_missed() {
    let controller = controller().await;
    let agent = Puppet::connect(&controller, "a", "").await;
    let run = submit(&controller).await;
    drop(agent);
    until(|| controller.agents().iter().all(|agent| !agent.healthy)).await;
    controller.stop_run(&run).await.expect("noted for later");

    let mut agent = Puppet::connect(&controller, "a", &run).await;
    assert!(matches!(agent.next().await, Down::Start(start) if start.run_id == run));
    assert!(matches!(agent.next().await, Down::Control(it) if it.action == "stop"));
    assert_eq!(state(&controller, &run), "running");
    agent.ends(&run, "aborted").await;
    until(|| state(&controller, &run) == "aborted").await;

    // Also one that comes back after the run is over.
    let mut agent = Puppet::connect(&controller, "a", &run).await;
    assert!(matches!(agent.next().await, Down::Start(_)));
    assert!(matches!(agent.next().await, Down::Control(it) if it.action == "stop"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outcome_that_comes_twice_counts_once() {
    let controller = controller().await;
    let first = Puppet::connect(&controller, "a", "").await;
    let second = Puppet::connect(&controller, "b", "").await;
    let run = submit(&controller).await;
    first.ends(&run, "finished").await;
    first.ends(&run, "finished").await;
    first.ends(&run, "failed").await;
    second.ends(&run, "finished").await;
    until(|| state(&controller, &run) == "finished").await;
    assert_eq!(controller.run_agent_summaries(&run).len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_failed_at_once_stays_failed() {
    let controller = controller().await;
    let mut agent = Puppet::connect(&controller, "a", "").await;
    let up = agent.up.clone();
    tokio::spawn(async move {
        loop {
            if let Down::Assignment(it) = agent.next().await {
                let _ = up.send(ends(&it.run_id, "failed")).await;
            }
        }
    });
    for _ in 0..200 {
        let run = submit(&controller).await;
        until(|| state(&controller, &run) == "failed").await;
        tokio::task::yield_now().await;
        assert_eq!(state(&controller, &run), "failed");
    }
}

/// A controller that hands its sessions to the test.
type Session = (
    Streaming<AgentMessage>,
    mpsc::Sender<Result<ControllerMessage, Status>>,
);
struct Sessions(mpsc::Sender<Session>);

#[tonic::async_trait]
impl Coordination for Sessions {
    type SessionStream =
        Pin<Box<dyn futures::Stream<Item = Result<ControllerMessage, Status>> + Send>>;

    async fn session(
        &self,
        request: Request<Streaming<AgentMessage>>,
    ) -> Result<Response<Self::SessionStream>, Status> {
        let (tx, rx) = mpsc::channel(16);
        let _ = self.0.send((request.into_inner(), tx)).await;
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }
}

async fn read(up: &mut Streaming<AgentMessage>) -> Up {
    let message = tokio::time::timeout(SOON, up.message()).await;
    let message = message.expect("a message in time").expect("a connection");
    message.expect("a message").msg.expect("content")
}

async fn registration(up: &mut Streaming<AgentMessage>) -> pb::Register {
    match read(up).await {
        Up::Register(register) => register,
        other => panic!("{other:?} before the registration"),
    }
}

async fn outcome(up: &mut Streaming<AgentMessage>) -> pb::RunEvent {
    loop {
        match read(up).await {
            Up::Event(event) if event.kind != "started" => return event,
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_repeats_the_outcome_that_a_broken_connection_may_have_lost() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
    let listener = listener.expect("bind");
    let address = listener.local_addr().expect("address");
    let (tx, mut sessions) = mpsc::channel(4);
    let server = tonic::transport::Server::builder()
        .add_service(CoordinationServer::new(Sessions(tx)))
        .serve_with_incoming(TcpListenerStream::new(listener));
    tokio::spawn(server);

    let stop = CancellationToken::new();
    let _stop = stop.clone().drop_guard();
    let dir = std::env::temp_dir().join(format!("loadr-reconnect-{}", uuid::Uuid::new_v4()));
    let config = AgentConfig {
        controller_addr: format!("http://{address}"),
        agent_id: Some("a".into()),
        agent_name: "a".into(),
        labels: Default::default(),
        tls: None,
        work_dir: dir.clone(),
        deps: RunnerDeps {
            protocols: Arc::new(|_, _| Ok(ProtocolRegistry::new())),
            script: None,
            complete: None,
        },
    };
    tokio::spawn(async move { Agent::run(config, stop).await });

    // One run that works, and one that the agent cannot even begin.
    for (run, plan, kind) in [("r1", PLAN, "finished"), ("r2", "nonsense", "failed")] {
        let (mut up, down) = sessions.recv().await.expect("a session");
        registration(&mut up).await;
        let send = async |msg| {
            let message = ControllerMessage { msg: Some(msg) };
            down.send(Ok(message)).await.expect("send");
        };
        send(Down::Registered(pb::Registered {
            protocol_version: PROTOCOL_VERSION,
            ..Default::default()
        }))
        .await;
        send(Down::Assignment(pb::Assignment {
            run_id: run.into(),
            plan_yaml: plan.into(),
            partition_count: 1,
            ..Default::default()
        }))
        .await;
        send(Down::Start(pb::Start {
            run_id: run.into(),
            start_unix_ms: 0,
        }))
        .await;
        loop {
            // The repeated one of the run before may come first.
            let event = outcome(&mut up).await;
            if event.run_id == run {
                assert_eq!(event.kind, kind);
                break;
            }
        }
        drop((up, down));

        let (mut up, down) = sessions.recv().await.expect("a second session");
        assert_eq!(registration(&mut up).await.resume_run_id, run);
        let again = outcome(&mut up).await;
        assert_eq!((again.run_id.as_str(), again.kind.as_str()), (run, kind));
        drop((up, down));
    }
    let _ = std::fs::remove_dir_all(dir);
}
