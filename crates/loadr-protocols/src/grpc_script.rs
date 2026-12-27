//! gRPC for scripts: clients that connect once, and calls that send and receive
//! message by message.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use loadr_core::error::ProtocolError;
use loadr_core::script::test_file;
use loadr_core::session::{Payload, SessionCommand, SessionEvent, SessionIo};
use loadr_core::vu::VuContext;
use prost::Message as _;
use prost_reflect::{DescriptorPool, DynamicMessage, MethodDescriptor, SerializeOptions};
use serde_json::json;
use tonic::metadata::MetadataMap;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Status};

use super::{cache_get, cache_put, reflect, DynamicCodec, GrpcHandler};
use crate::net::{ms_since, IoStream, Network};
use crate::tls::ScriptTls;

/// What `loadr-js/src/stdlib.js` asks for.
#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Options {
    Connect(Box<Connect>),
    Call {
        client: u32,
        method: String,
        metadata: Vec<(String, String)>,
        /// 0: no limit.
        timeout_ms: f64,
    },
    Close {
        client: u32,
    },
}

#[derive(serde::Deserialize)]
struct Connect {
    client: u32,
    /// `host:port`
    address: String,
    plaintext: bool,
    timeout_ms: f64,
    reflect: bool,
    metadata: Vec<(String, String)>,
    /// `.proto` files and the directories they are looked for in.
    files: Vec<String>,
    includes: Vec<String>,
    /// Compiled descriptor sets.
    sets: Vec<String>,
    #[serde(default)]
    tls: ScriptTls,
    authority: Option<String>,
    max_receive: Option<usize>,
    max_send: Option<usize>,
}

#[derive(Clone)]
struct Client {
    channel: Channel,
    pool: DescriptorPool,
    max_receive: Option<usize>,
    max_send: Option<usize>,
}

/// The clients of a VU. They stay connected between iterations.
type Clients = Arc<Mutex<HashMap<u32, Client>>>;

/// shortcut: scripts cannot tell when a client is garbage, so only the newest are
/// kept; raise it if a VU ever needs more at once.
const CLIENTS: usize = 100;

pub(super) fn session(
    handler: &GrpcHandler,
    ctx: &mut VuContext,
    options: serde_json::Value,
    io: SessionIo,
) -> Result<BoxFuture<'static, ()>, ProtocolError> {
    let invalid = |e: String| ProtocolError::InvalidRequest(e);
    let options: Options = serde_json::from_value(options).map_err(|e| invalid(e.to_string()))?;
    let clients = ctx.extensions.get_or_insert_with(Clients::default).clone();
    match options {
        Options::Close { client } => {
            if let Ok(mut clients) = clients.lock() {
                clients.remove(&client);
            }
            Ok(Box::pin(async move {
                let closed = SessionEvent::new("closed", Payload::None);
                io.events.send(closed.last()).await;
            }))
        }
        Options::Connect(options) => {
            let (handler, user) = (handler.clone(), ctx.vu_id);
            Ok(Box::pin(async move {
                let timeout = duration(options.timeout_ms);
                let id = options.client;
                let connecting = tokio::time::timeout(timeout, connect(&handler, *options, user));
                let client = connecting
                    .await
                    .unwrap_or_else(|_| Err(format!("connecting timed out after {timeout:?}")));
                let event = match client {
                    Ok(client) => {
                        if let Ok(mut clients) = clients.lock() {
                            clients.insert(id, client);
                            if clients.len() > CLIENTS {
                                let oldest = clients.keys().min().copied();
                                oldest.and_then(|oldest| clients.remove(&oldest));
                            }
                        }
                        SessionEvent::new("open", Payload::None)
                    }
                    Err(e) => SessionEvent::new("error", Payload::Json(json!(e))),
                };
                io.events.send(event.last()).await;
            }))
        }
        Options::Call {
            client,
            method,
            metadata,
            timeout_ms,
        } => {
            let client = clients.lock().ok().and_then(|c| c.get(&client).cloned());
            let client = client.ok_or_else(|| {
                invalid("the gRPC client is not connected: call connect() first".to_string())
            })?;
            let (service, name) = method
                .trim_start_matches('/')
                .rsplit_once('/')
                .ok_or_else(|| invalid(format!("`{method}` is not `package.Service/Method`")))?;
            let method = client
                .pool
                .get_service_by_name(service)
                .or_else(|| STANDARD.get_service_by_name(service))
                .ok_or_else(|| invalid(format!("no service `{service}` in the loaded protos")))?
                .methods()
                .find(|m| m.name() == name)
                .ok_or_else(|| invalid(format!("`{service}` has no method `{name}`")))?;
            let metadata = metadata_map(&metadata)?;
            Ok(Box::pin(call(client, method, metadata, timeout_ms, io)))
        }
    }
}

fn duration(ms: f64) -> Duration {
    Duration::from_secs_f64((ms / 1000.0).clamp(0.0, 86_400.0))
}

/// Values of `-bin` keys arrive in base64, the way they travel.
fn metadata_map(pairs: &[(String, String)]) -> Result<MetadataMap, ProtocolError> {
    let mut headers = http::HeaderMap::new();
    for (name, value) in pairs {
        let invalid = |e: String| ProtocolError::InvalidRequest(format!("metadata `{name}`: {e}"));
        let key: http::HeaderName = name.parse().map_err(|e| invalid(format!("{e}")))?;
        let value = value.parse().map_err(|e| invalid(format!("{e}")))?;
        headers.append(key, value);
    }
    Ok(MetadataMap::from_headers(headers))
}

fn metadata_pairs(metadata: MetadataMap) -> Vec<(String, String)> {
    let headers = metadata.into_headers();
    let pairs = headers.iter().map(|(name, value)| {
        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
        (name.as_str().to_string(), value)
    });
    pairs.collect()
}

async fn connect(handler: &GrpcHandler, options: Connect, user: u64) -> Result<Client, String> {
    let file = |path: &String| {
        test_file(&handler.base_dir, path).map_err(|e| format!("cannot load {path}: {e}"))
    };
    let mut includes = Vec::new();
    for path in &options.includes {
        includes.push(file(path)?);
    }
    let mut files = Vec::new();
    for path in &options.files {
        // Named relative to one of the include directories, or to the test.
        let found = options
            .includes
            .iter()
            .find_map(|dir| test_file(&handler.base_dir, &format!("{dir}/{path}")).ok());
        files.push(match found {
            Some(found) => found,
            None => file(path)?,
        });
    }
    let mut pool = DescriptorPool::new();
    if !files.is_empty() {
        pool = handler
            .pool_from_protos(&files, &includes)
            .map_err(|e| e.to_string())?;
    }
    for path in &options.sets {
        let bytes = std::fs::read(file(path)?).map_err(|e| format!("cannot load {path}: {e}"))?;
        pool.decode_file_descriptor_set(bytes.as_slice())
            .map_err(|e| format!("{path} is not a descriptor set: {e}"))?;
    }

    let scheme = if options.plaintext { "http" } else { "https" };
    let authority = options.authority.as_deref().unwrap_or(&options.address);
    let origin = format!("{scheme}://{authority}");
    let origin: http::Uri = origin.parse().map_err(|e| format!("{authority}: {e}"))?;
    let endpoint = Endpoint::from_shared(format!("http://{}", options.address))
        .map_err(|e| format!("invalid address `{}`: {e}", options.address))?
        .origin(origin)
        .tcp_nodelay(true);
    let failed = |e: tonic::transport::Error| {
        // The outer error only says "transport error".
        let mut cause: &dyn std::error::Error = &e;
        while let Some(source) = cause.source() {
            cause = source;
        }
        format!("cannot connect to {}: {cause}", options.address)
    };
    let network = handler.network.clone();
    let channel = if options.plaintext {
        let connector = tower::service_fn(move |uri: http::Uri| {
            let network = network.clone();
            async move {
                let (_, tcp) = dial(&network, user, &uri).await?;
                std::io::Result::Ok(hyper_util::rt::TokioIo::new(tcp))
            }
        });
        endpoint
            .connect_with_connector(connector)
            .await
            .map_err(failed)?
    } else {
        let alpn = vec![b"h2".to_vec()];
        let config = crate::tls::client_config_for(
            &handler.script_tls,
            &options.tls,
            &handler.base_dir,
            alpn,
        );
        let config = Arc::new(config.map_err(|e| e.to_string())?);
        let name = handler.script_tls.server_name.clone();
        let connector = tower::service_fn(move |uri: http::Uri| {
            let (config, name) = (Arc::clone(&config), name.clone());
            let network = network.clone();
            async move { connect_tls(&uri, &network, user, config, name.as_deref()).await }
        });
        endpoint
            .connect_with_connector(connector)
            .await
            .map_err(failed)?
    };

    if options.reflect {
        let metadata = metadata_map(&options.metadata).map_err(|e| e.to_string())?;
        // One server may show different users different services.
        let key = format!(
            "services:{origin:?}:{:?}",
            options.metadata,
            origin = authority
        );
        pool = match cache_get(&key) {
            Some(pool) => pool,
            None => {
                let pool = reflect(channel.clone(), None, metadata).await?;
                cache_put(key, pool.clone());
                pool
            }
        };
    }
    Ok(Client {
        channel,
        pool,
        max_receive: options.max_receive,
        max_send: options.max_send,
    })
}

/// Connects for tonic, which only knows plain sockets.
pub(super) async fn dial(
    network: &Network,
    user: u64,
    uri: &http::Uri,
) -> std::io::Result<(url::Url, tokio::net::TcpStream)> {
    let url = url::Url::parse(&uri.to_string()).map_err(std::io::Error::other)?;
    let (tcp, _) = network
        .dial(&url, user, &mut Default::default())
        .await
        .map_err(std::io::Error::other)?;
    Ok((url, tcp))
}

async fn connect_tls(
    uri: &http::Uri,
    network: &Network,
    user: u64,
    config: Arc<rustls::ClientConfig>,
    server_name: Option<&str>,
) -> std::io::Result<hyper_util::rt::TokioIo<Box<dyn IoStream>>> {
    let connector = tokio_rustls::TlsConnector::from(config);
    loop {
        let known = crate::certs::known_issuers();
        let (url, tcp) = dial(network, user, uri).await?;
        let name = crate::tls::server_name(server_name, &url).map_err(std::io::Error::other)?;
        match connector.connect(name, tcp).await {
            Ok(stream) => return Ok(hyper_util::rt::TokioIo::new(Box::new(stream))),
            Err(_) if crate::certs::found_issuers(known, network, user).await => {}
            Err(e) => return Err(e),
        }
    }
}

/// How a call ended.
enum End {
    Status(Status, MetadataMap),
    /// The script sent something that is not a message of this method.
    Invalid(String),
}

async fn call(
    client: Client,
    method: MethodDescriptor,
    metadata: MetadataMap,
    timeout_ms: f64,
    io: SessionIo,
) {
    let SessionIo {
        mut commands,
        events,
        ..
    } = io;
    let streams = method.is_client_streaming() || method.is_server_streaming();
    let started = Instant::now();
    let bytes_sent = std::sync::atomic::AtomicUsize::new(0);
    let mut bytes_received = 0;
    if streams {
        let begun = SessionEvent::default().sample("grpc_streams", 1.0);
        events.send(begun).await;
    }

    let (send, outgoing) = futures::channel::mpsc::unbounded();
    let writing = async {
        let mut send = Some(send);
        // Ends when the script lets go of the call.
        while let Some(SessionCommand { kind, payload }) = commands.recv().await {
            match (kind.as_str(), payload) {
                ("message", Payload::Json(json)) => {
                    let message = match DynamicMessage::deserialize(method.input(), json) {
                        Ok(message) => message,
                        Err(e) => {
                            let name = method.input().full_name().to_string();
                            return End::Invalid(format!("the message does not match {name}: {e}"));
                        }
                    };
                    let size = message.encoded_len() + 5;
                    bytes_sent.fetch_add(size, std::sync::atomic::Ordering::Relaxed);
                    let sent = send.as_ref().map(|send| send.unbounded_send(message));
                    if streams && matches!(sent, Some(Ok(()))) {
                        let sent = SessionEvent::default()
                            .sample("grpc_streams_msgs_sent", 1.0)
                            .sample("data_sent", size as f64);
                        events.send(sent).await;
                    }
                }
                ("end", _) => send = None,
                ("cancel", _) => break,
                _ => {}
            }
        }
        End::Status(
            Status::cancelled("cancelled by the script"),
            MetadataMap::new(),
        )
    };

    let reading = async {
        let path = format!("/{}/{}", method.parent_service().full_name(), method.name());
        let path = match http::uri::PathAndQuery::try_from(path) {
            Ok(path) => path,
            Err(e) => return End::Invalid(e.to_string()),
        };
        let mut grpc = tonic::client::Grpc::new(client.channel);
        if let Some(limit) = client.max_receive {
            grpc = grpc.max_decoding_message_size(limit);
        }
        if let Some(limit) = client.max_send {
            grpc = grpc.max_encoding_message_size(limit);
        }
        if let Err(e) = grpc.ready().await {
            let status = Status::unavailable(format!("connection failed: {e}"));
            return End::Status(status, MetadataMap::new());
        }
        let mut request = tonic::Request::new(outgoing);
        *request.metadata_mut() = metadata;
        if timeout_ms > 0.0 {
            request.set_timeout(duration(timeout_ms));
        }
        // On the wire a unary call is a stream of one message.
        let codec = DynamicCodec::for_method(&method);
        let response = match grpc.streaming(request, path, codec).await {
            Ok(response) => response,
            Err(status) => return failed(status),
        };
        let (headers, mut messages, _) = response.into_parts();
        let headers = json!(metadata_pairs(headers));
        events
            .send(SessionEvent::new("headers", Payload::Json(headers)))
            .await;
        loop {
            match messages.message().await {
                Ok(Some(message)) => {
                    let size = message.encoded_len() + 5;
                    bytes_received += size;
                    let mut event = SessionEvent::new("message", Payload::Json(to_json(&message)));
                    if streams {
                        event = event
                            .sample("grpc_streams_msgs_received", 1.0)
                            .sample("data_received", size as f64);
                    }
                    if !events.send(event).await {
                        return failed(Status::cancelled("the test has ended"));
                    }
                }
                Ok(None) => {
                    let trailers = messages.trailers().await.ok().flatten();
                    return End::Status(Status::ok(""), trailers.unwrap_or_default());
                }
                Err(status) => return failed(status),
            }
        }
    };

    let limit = async {
        match timeout_ms > 0.0 {
            true => tokio::time::sleep(duration(timeout_ms)).await,
            false => std::future::pending().await,
        }
    };
    let end = tokio::select! {
        biased;
        end = reading => end,
        end = writing => end,
        () = limit => End::Status(
            Status::deadline_exceeded(format!("no answer within {:?}", duration(timeout_ms))),
            MetadataMap::new(),
        ),
    };
    let (status, trailers) = match end {
        End::Status(status, trailers) => (status, trailers),
        End::Invalid(message) => {
            let event = SessionEvent::new("invalid", Payload::Json(json!(message)));
            events.send(event.last()).await;
            return;
        }
    };
    let failed = status.code() != Code::Ok;
    let end = json!({
        "status": status.code() as i32,
        "message": status.message(),
        "details": details(&status, method.parent_pool()),
        "trailers": metadata_pairs(trailers),
    });
    let mut event = SessionEvent::new("end", Payload::Json(end));
    event.status = Some((status.code() as i32).into());
    if !streams {
        let bytes_sent = bytes_sent.load(std::sync::atomic::Ordering::Relaxed);
        event = event
            .sample("grpc_reqs", 1.0)
            .sample("grpc_req_duration", ms_since(started))
            .sample("data_sent", bytes_sent as f64)
            .sample("data_received", bytes_received as f64);
    }
    let event = event.sample("http_req_failed", f64::from(failed));
    events.send(event.last()).await;
}

fn failed(status: Status) -> End {
    let trailers = status.metadata().clone();
    End::Status(status, trailers)
}

/// The health service and what servers attach to errors.
static STANDARD: LazyLock<DescriptorPool> = LazyLock::new(|| {
    struct Embedded;
    impl protox::file::FileResolver for Embedded {
        fn open_file(&self, name: &str) -> Result<protox::file::File, protox::Error> {
            let source = match name {
                "health.proto" => include_str!("proto/health.proto"),
                "errors.proto" => include_str!("proto/errors.proto"),
                _ => return protox::file::GoogleFileResolver::new().open_file(name),
            };
            protox::file::File::from_source(name, source)
        }
    }
    let mut compiler = protox::Compiler::with_file_resolver(Embedded);
    let compiled = compiler.open_files(["health.proto", "errors.proto"]);
    debug_assert!(compiled.is_ok(), "{:?}", compiled.err());
    compiler.descriptor_pool()
});

/// The messages in a server's `grpc-status-details-bin`, `{}` for unknown types.
fn details(status: &Status, pool: &DescriptorPool) -> Vec<serde_json::Value> {
    let options = SerializeOptions::new()
        .skip_default_fields(false)
        .use_proto_field_name(true);
    let decode = |name: &str, bytes: &[u8]| {
        let kind = STANDARD
            .get_message_by_name(name)
            .or_else(|| pool.get_message_by_name(name))?;
        DynamicMessage::decode(kind, bytes).ok()
    };
    let Some(whole) = decode("google.rpc.Status", status.details()) else {
        return Vec::new();
    };
    let list = whole.get_field_by_name("details");
    let list = list.as_deref().and_then(|list| list.as_list());
    let detail = |any: &prost_reflect::Value| {
        let any = any.as_message()?.transcode_to::<prost_types::Any>().ok()?;
        let name = any.type_url.rsplit('/').next()?;
        let message = decode(name, &any.value)?;
        let json = message
            .serialize_with_options(serde_json::value::Serializer, &options)
            .ok()?;
        // A well-known type, such as a duration, is not an object in JSON.
        let mut json = match json {
            serde_json::Value::Object(fields) => fields,
            value => serde_json::Map::from_iter([("value".to_string(), value)]),
        };
        json.insert("@type".to_string(), any.type_url.into());
        Some(json.into())
    };
    let list = list.unwrap_or_default().iter();
    list.map(|any| detail(any).unwrap_or_else(|| json!({})))
        .collect()
}

/// Unlike in YAML tests, fields that have their default value are listed too, so
/// that scripts can compare them.
fn to_json(message: &DynamicMessage) -> serde_json::Value {
    let options = SerializeOptions::new().skip_default_fields(false);
    message
        .serialize_with_options(serde_json::value::Serializer, &options)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_details_are_decoded() {
        let message = |name: &str, json: serde_json::Value| {
            let kind = STANDARD.get_message_by_name(name).expect(name);
            DynamicMessage::deserialize(kind, json).expect("message")
        };
        let violation = json!({ "fieldViolations": [{ "field": "a", "description": "short" }] });
        let bad = message("google.rpc.BadRequest", violation);
        let any = |url: &str, value: Vec<u8>| prost_types::Any {
            type_url: url.to_string(),
            value,
        };
        let mut whole = message("google.rpc.Status", json!({ "code": 3 }));
        let list = [
            any("x/google.rpc.BadRequest", bad.encode_to_vec()),
            any("x/no.Such", vec![1]),
            // Two seconds, which is the string "2s" in JSON.
            any("x/google.protobuf.Duration", vec![8, 2]),
        ];
        let list = list.map(|any| {
            let kind = STANDARD.get_message_by_name("google.protobuf.Any");
            let mut message = DynamicMessage::new(kind.expect("any"));
            message.transcode_from(&any).expect("transcode");
            prost_reflect::Value::Message(message)
        });
        whole.set_field_by_name("details", prost_reflect::Value::List(list.to_vec()));
        let status =
            Status::with_details(Code::InvalidArgument, "bad", whole.encode_to_vec().into());

        let details = details(&status, &DescriptorPool::new());
        assert_eq!(details[0]["field_violations"][0]["field"], "a");
        assert_eq!(details[0]["@type"], "x/google.rpc.BadRequest");
        assert_eq!(details[1], json!({}));
        assert_eq!(details[2]["value"], "2s");
        assert!(super::details(&Status::internal("x"), &DescriptorPool::new()).is_empty());
        assert!(STANDARD
            .get_service_by_name("grpc.health.v1.Health")
            .is_some());
    }
}
