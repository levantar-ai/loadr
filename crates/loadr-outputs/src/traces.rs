//! Traces of a run over OTLP: a span for the run, below it one for each scenario, each
//! of its VUs and each iteration.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use indexmap::IndexMap;
use loadr_config::OtlpProtocol;
use loadr_core::error::EngineError;
use loadr_core::output::{IterationSpan, Output};
use loadr_core::summary::Summary;
use prost::Message as _;
use tokio::sync::{mpsc, oneshot};

use crate::http_client;
use crate::otlp::{self, string_attr, OtlpOutput};
use crate::proto::opentelemetry::proto::collector::trace::v1::trace_service_client::TraceServiceClient;
use crate::proto::opentelemetry::proto::collector::trace::v1::ExportTraceServiceRequest;
use crate::proto::opentelemetry::proto::common::v1::{
    any_value, AnyValue, InstrumentationScope, KeyValue,
};
use crate::proto::opentelemetry::proto::resource::v1::Resource;
use crate::proto::opentelemetry::proto::trace::v1::{ResourceSpans, ScopeSpans, Span, Status};

/// Iterations that may wait to be sent; more are left out, so that a slow collector
/// does not slow down the test.
const WAITING: usize = 1 << 16;
const BATCH: usize = 1000;
const PAUSE: Duration = Duration::from_secs(2);

pub struct TracesOutput {
    target: OtlpOutput,
    spans: Option<mpsc::Receiver<IterationSpan>>,
    task: Option<(oneshot::Sender<Summary>, tokio::task::JoinHandle<()>)>,
}

/// A scenario, or a VU in it.
type Place = (Arc<str>, Option<u64>);

/// Where spans belong.
struct Ids {
    trace: [u8; 16],
    run: u64,
    known: HashMap<Place, Parent>,
}

/// The span of a place, and when its iterations ran.
#[derive(Clone, Copy)]
struct Parent {
    id: u64,
    start_ms: u64,
    end_ms: u64,
}

fn random() -> u64 {
    use std::hash::{BuildHasher as _, Hasher as _};
    // Seeded anew each time; 0 means no span.
    let random = std::collections::hash_map::RandomState::new();
    random.build_hasher().finish().max(1)
}

impl Ids {
    fn new() -> Self {
        let trace = [random().to_be_bytes(), random().to_be_bytes()].concat();
        Ids {
            trace: trace.try_into().unwrap_or([1; 16]),
            run: random(),
            known: Default::default(),
        }
    }

    fn span(&self, id: u64, parent: u64, name: &str, times: (u64, u64)) -> Span {
        Span {
            trace_id: self.trace.to_vec(),
            span_id: id.to_be_bytes().to_vec(),
            parent_span_id: match parent {
                0 => Vec::new(),
                parent => parent.to_be_bytes().to_vec(),
            },
            name: name.to_string(),
            kind: 1,
            start_time_unix_nano: times.0.saturating_mul(1_000_000),
            end_time_unix_nano: times.1.saturating_mul(1_000_000),
            ..Default::default()
        }
    }

    fn iteration(&mut self, done: &IterationSpan) -> Span {
        let start_ms = done.end_ms.saturating_sub(done.duration.as_millis() as u64);
        let mut parent = 0;
        for vu in [None, Some(done.vu)] {
            let place = self.known.entry((done.scenario.clone(), vu));
            let place = place.or_insert_with(|| Parent {
                id: random(),
                start_ms,
                end_ms: done.end_ms,
            });
            place.start_ms = place.start_ms.min(start_ms);
            place.end_ms = place.end_ms.max(done.end_ms);
            parent = place.id;
        }
        let mut span = self.span(random(), parent, "iteration", (start_ms, done.end_ms));
        span.attributes = vec![
            string_attr("test.scenario", &done.scenario),
            number_attr("test.vu", done.vu),
            number_attr("test.iteration.number", done.iteration),
            number_attr("test.scenario.iteration.number", done.scenario_iteration),
        ];
        if done.interrupted {
            span.attributes.push(KeyValue {
                key: "test.iteration.interrupted".to_string(),
                value: Some(AnyValue {
                    value: Some(any_value::Value::BoolValue(true)),
                }),
            });
        }
        span.status = done.error.clone().map(failed);
        span
    }

    /// The run with its scenarios and their VUs.
    fn finish(&self, summary: &Summary) -> Vec<Span> {
        let end_ms = summary.ended_ms.max(summary.started_ms);
        let mut run = self.span(self.run, 0, "run", (summary.started_ms, end_ms));
        let name = summary.name.iter();
        run.attributes = name.map(|name| string_attr("test.name", name)).collect();
        run.status = match &summary.aborted {
            Some(reason) => Some(failed(reason.clone())),
            None if !summary.thresholds_passed => Some(failed("the test failed".to_string())),
            None => None,
        };
        let known = &self.known;
        let below = known.iter().map(|((scenario, vu), place)| {
            let above = known
                .get(&(scenario.clone(), None))
                .filter(|_| vu.is_some());
            let above = above.map_or(self.run, |above| above.id);
            let name = if vu.is_some() { "vu" } else { "scenario" };
            let mut span = self.span(place.id, above, name, (place.start_ms, place.end_ms));
            span.attributes = vec![string_attr("test.scenario", scenario)];
            span.attributes
                .extend(vu.map(|vu| number_attr("test.vu", vu)));
            span
        });
        [run].into_iter().chain(below).collect()
    }
}

fn failed(message: String) -> Status {
    Status { message, code: 2 }
}

fn number_attr(key: &str, value: u64) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        value: Some(AnyValue {
            value: Some(any_value::Value::IntValue(value as i64)),
        }),
    }
}

impl TracesOutput {
    /// The output, and where the engine puts iterations.
    pub fn new(
        endpoint: String,
        protocol: OtlpProtocol,
        headers: IndexMap<String, String>,
    ) -> (Self, mpsc::Sender<IterationSpan>) {
        let (sender, spans) = mpsc::channel(WAITING);
        let output = TracesOutput {
            target: OtlpOutput::new(endpoint, protocol, headers, PAUSE),
            spans: Some(spans),
            task: None,
        };
        (output, sender)
    }
}

/// How to reach the collector.
enum Client {
    Grpc {
        endpoint: String,
        headers: otlp::GrpcHeaders,
        client: Option<TraceServiceClient<tonic::transport::Channel>>,
    },
    Http {
        uri: http::Uri,
        headers: Vec<(http::HeaderName, http::HeaderValue)>,
        client: Box<http_client::HttpClient>,
    },
}

impl Client {
    async fn send(&mut self, spans: Vec<Span>) {
        if spans.is_empty() {
            return;
        }
        let request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: vec![string_attr("service.name", "loadr")],
                    ..Default::default()
                }),
                scope_spans: vec![ScopeSpans {
                    scope: Some(InstrumentationScope {
                        name: "loadr".to_string(),
                        version: env!("CARGO_PKG_VERSION").to_string(),
                        ..Default::default()
                    }),
                    spans,
                }],
            }],
        };
        let sent = match self {
            Client::Http {
                uri,
                headers,
                client,
            } => match http_client::post(client, uri, headers, request.encode_to_vec()).await {
                Ok(status) if status.is_success() => Ok(()),
                Ok(status) => Err(format!("{} answered {status}", http_client::place(uri))),
                Err(e) => Err(e),
            },
            Client::Grpc {
                endpoint,
                headers,
                client,
            } => {
                let mut request = tonic::Request::new(request);
                for (name, value) in headers {
                    request.metadata_mut().insert(name.clone(), value.clone());
                }
                if client.is_none() {
                    match otlp::connect(endpoint).await {
                        Ok(channel) => *client = Some(TraceServiceClient::new(channel)),
                        Err(e) => {
                            tracing::warn!(endpoint = %http_client::place(endpoint), "cannot send traces: {e}");
                            return;
                        }
                    }
                }
                let Some(connected) = client else { return };
                let answer = connected.export(request).await;
                answer.map(|_| ()).map_err(|status| {
                    *client = None;
                    status.to_string()
                })
            }
        };
        if let Err(e) = sent {
            tracing::warn!("cannot send traces: {e}");
        }
    }
}

#[async_trait]
impl Output for TracesOutput {
    fn name(&self) -> &str {
        "traces"
    }

    async fn start(&mut self) -> Result<(), EngineError> {
        let mut client = match self.target.protocol() {
            OtlpProtocol::Grpc => {
                let endpoint = self.target.grpc_endpoint();
                otlp::check(&endpoint)?;
                Client::Grpc {
                    endpoint,
                    headers: self.target.grpc_headers(),
                    client: None,
                }
            }
            OtlpProtocol::Http => Client::Http {
                uri: self.target.http_uri("traces")?,
                headers: self.target.http_headers(),
                client: Box::new(http_client::client()),
            },
        };
        let Some(mut spans) = self.spans.take() else {
            return Ok(());
        };
        let mut ids = Ids::new();
        let (finish, mut finished) = oneshot::channel::<Summary>();
        let task = tokio::spawn(async move {
            let mut last = None;
            while last.is_none() {
                let mut batch = Vec::with_capacity(BATCH);
                let full = async {
                    while batch.len() < BATCH {
                        match spans.recv().await {
                            Some(done) => batch.push(ids.iteration(&done)),
                            None => std::future::pending().await,
                        }
                    }
                };
                tokio::select! {
                    () = full => {}
                    () = tokio::time::sleep(PAUSE) => {}
                    summary = &mut finished => last = Some(summary),
                }
                client.send(batch).await;
            }
            // Only complete with the iterations that still wait.
            spans.close();
            let mut waiting = Vec::new();
            while spans.recv_many(&mut waiting, BATCH).await > 0 {
                let batch = waiting.drain(..).map(|done| ids.iteration(&done));
                client.send(batch.collect()).await;
            }
            if let Some(Ok(summary)) = last {
                client.send(ids.finish(&summary)).await;
            }
        });
        self.task = Some((finish, task));
        Ok(())
    }

    async fn finish(&mut self, summary: &Summary) {
        let Some((finish, task)) = self.task.take() else {
            return;
        };
        let _ = finish.send(summary.clone());
        let abort = task.abort_handle();
        if tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .is_err()
        {
            abort.abort();
            tracing::warn!("the last traces were not sent in time");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::opentelemetry::proto::collector::trace::v1::trace_service_server::{
        TraceService, TraceServiceServer,
    };
    use crate::proto::opentelemetry::proto::collector::trace::v1::ExportTraceServiceResponse;

    struct Collector(mpsc::UnboundedSender<Span>);

    #[tonic::async_trait]
    impl TraceService for Collector {
        async fn export(
            &self,
            request: tonic::Request<ExportTraceServiceRequest>,
        ) -> Result<tonic::Response<ExportTraceServiceResponse>, tonic::Status> {
            assert_eq!(
                request.metadata().get("x-key").map(|v| v.as_bytes()),
                Some(&b"k"[..])
            );
            let resources = request.into_inner().resource_spans.into_iter();
            for scope in resources.flat_map(|resource| resource.scope_spans) {
                scope
                    .spans
                    .into_iter()
                    .for_each(|span| drop(self.0.send(span)));
            }
            Ok(tonic::Response::new(ExportTraceServiceResponse {}))
        }
    }

    // On one thread, so all iterations still wait when the run ends.
    #[tokio::test]
    async fn spans_reach_the_collector_as_a_tree() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address").to_string();
        let (sender, mut received) = mpsc::unbounded_channel();
        let incoming = tokio_stream::wrappers::TcpListenerStream::new(listener);
        let service = TraceServiceServer::new(Collector(sender));
        let server = tonic::transport::Server::builder().add_service(service);
        tokio::spawn(server.serve_with_incoming(incoming));

        let headers = IndexMap::from([("X-Key".to_string(), "k".to_string())]);
        let (mut output, spans) = TracesOutput::new(address, OtlpProtocol::Grpc, headers);
        output.start().await.expect("start");
        for (vu, iteration, end_ms) in [(1, 0, 1_100), (2, 0, 1_200), (1, 1, 1_300)] {
            let span = IterationSpan {
                scenario: "a".into(),
                vu,
                iteration,
                scenario_iteration: 0,
                end_ms,
                duration: Duration::from_millis(50),
                error: (vu == 2).then(|| "boom".to_string()),
                interrupted: false,
            };
            spans.send(span).await.expect("send");
        }
        let mut summary = crate::test_support::fixture_summary();
        (summary.started_ms, summary.ended_ms) = (1_000, 1_400);
        output.finish(&summary).await;

        let mut all = Vec::new();
        while let Ok(span) = received.try_recv() {
            all.push(span);
        }
        let named = |name: &str| all.iter().filter(|s| s.name == name).collect::<Vec<_>>();
        let ([run], [scenario]) = (&named("run")[..], &named("scenario")[..]) else {
            panic!("{all:?}");
        };
        let ms = |span: &Span| {
            (
                span.start_time_unix_nano / 1_000_000,
                span.end_time_unix_nano / 1_000_000,
            )
        };
        assert!(run.parent_span_id.is_empty() && run.status.is_none());
        assert_eq!((ms(run), ms(scenario)), ((1_000, 1_400), (1_050, 1_300)));
        assert_eq!(scenario.parent_span_id, run.span_id);
        let vus = named("vu");
        assert!(vus.len() == 2 && vus.iter().all(|vu| vu.parent_span_id == scenario.span_id));
        let iterations = named("iteration");
        assert_eq!(iterations.len(), 3);
        for iteration in iterations {
            let vu = vus.iter().find(|vu| vu.span_id == iteration.parent_span_id);
            assert!(vu.is_some_and(|vu| ms(vu).0 <= ms(iteration).0));
            let failed = iteration
                .status
                .as_ref()
                .map(|status| status.message.as_str());
            assert_eq!(failed, (ms(iteration).1 == 1_200).then_some("boom"));
        }
        assert!(all.iter().all(|span| span.trace_id == run.trace_id));
    }
}
