//! WebSocket handler built on tokio-tungstenite with hand-rolled connection
//! phases (DNS/TCP/TLS timed individually, upgrade handshake as `waiting`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{SinkExt as _, StreamExt as _};
use loadr_config::HttpDefaults;
use loadr_core::error::ProtocolError;
use loadr_core::protocol::{
    PreparedRequest, ProtocolHandler, ProtocolResponse, Timings, WsRequest,
};
use loadr_core::session::{Payload, SessionCommand, SessionEvent, SessionIo};
use loadr_core::vu::VuContext;
use serde_json::json;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest as _};
use url::Url;

use crate::net::{host_port, ms_since, IoStream, Network};
use crate::tls::Tls;

/// WebSocket protocol handler.
#[derive(Clone)]
pub struct WsHandler {
    tls: Arc<Tls>,
    server_name: Option<String>,
    network: Arc<Network>,
}

impl WsHandler {
    /// Build the handler; the rustls config (no ALPN — WebSocket runs over
    /// HTTP/1.1) is built once. `base_dir` resolves relative TLS file paths.
    pub fn new(defaults: &HttpDefaults, base_dir: &std::path::Path) -> Result<Self, ProtocolError> {
        let tls = Tls::new(&defaults.tls, base_dir, &[])?;
        Ok(WsHandler {
            tls: Arc::new(tls),
            server_name: defaults.tls.server_name.clone(),
            network: Arc::new(Network::new(defaults)?),
        })
    }
}

#[async_trait]
impl ProtocolHandler for WsHandler {
    fn name(&self) -> &str {
        "ws"
    }

    async fn execute(
        &self,
        ctx: &mut VuContext,
        request: &PreparedRequest,
    ) -> Result<ProtocolResponse, ProtocolError> {
        let url = Url::parse(&request.url).map_err(|e| {
            ProtocolError::InvalidRequest(format!("invalid url `{}`: {e}", request.url))
        })?;
        if !matches!(url.scheme(), "ws" | "wss") {
            return Err(ProtocolError::InvalidRequest(format!(
                "ws handler cannot handle scheme `{}`",
                url.scheme()
            )));
        }
        let ws_opts = request.options.ws.clone().unwrap_or_default();

        let start = Instant::now();
        let deadline = tokio::time::Instant::now() + request.timeout;
        match self.run(request, &url, &ws_opts, deadline, ctx.vu_id).await {
            Ok(response) => Ok(response),
            Err(SessionError::Transport {
                message, timings, ..
            }) => Ok(ProtocolResponse {
                status: 0,
                error: Some(message),
                timings,
                url: url.to_string(),
                ..ProtocolResponse::default()
            }),
            Err(SessionError::Timeout { timings }) => {
                let mut timings = timings;
                timings.duration_ms = ms_since(start) - timings.blocked_ms;
                Ok(ProtocolResponse {
                    status: 0,
                    error: Some(format!("request timed out after {:?}", request.timeout)),
                    timings,
                    url: url.to_string(),
                    ..ProtocolResponse::default()
                })
            }
            Err(SessionError::Invalid(e)) => Err(e),
        }
    }

    fn session(
        &self,
        ctx: &mut VuContext,
        options: serde_json::Value,
        io: SessionIo,
    ) -> Result<BoxFuture<'static, ()>, ProtocolError> {
        let options: ScriptOptions = serde_json::from_value(options)
            .map_err(|e| ProtocolError::InvalidRequest(e.to_string()))?;
        let url = Url::parse(&options.url)
            .map_err(|e| ProtocolError::InvalidRequest(format!("`{}`: {e}", options.url)))?;
        let user = ctx.vu_id;
        if !matches!(url.scheme(), "ws" | "wss") {
            return Err(ProtocolError::InvalidRequest(format!(
                "a WebSocket URL starts with ws:// or wss://, not {}://",
                url.scheme()
            )));
        }
        let handler = self.clone();
        Ok(Box::pin(async move {
            handler.script_session(url, options, user, io).await;
        }))
    }
}

/// What a script asks for, see `openSocket` in `loadr-js/src/stdlib.js`.
#[derive(serde::Deserialize)]
struct ScriptOptions {
    url: String,
    headers: Vec<(String, String)>,
    protocols: Vec<String>,
    timeout_ms: f64,
    #[serde(default)]
    compression: bool,
}

/// How long the server may take to confirm that the connection closes.
const CLOSE_TIME: Duration = Duration::from_secs(3);

type Stream = tokio_tungstenite::WebSocketStream<Box<dyn IoStream>>;
type UpgradeResponse = tungstenite::handshake::client::Response;

enum SessionError {
    /// `status` is the server's answer when it refused the upgrade, or 0.
    Transport {
        message: String,
        status: i64,
        timings: Timings,
    },
    Timeout {
        timings: Timings,
    },
    Invalid(ProtocolError),
}

fn transport_error(message: String, timings: Timings) -> SessionError {
    SessionError::Transport {
        message,
        status: 0,
        timings,
    }
}

impl WsHandler {
    /// [`Self::connect_once`], and again if the server left out an issuer that is known now.
    async fn connect(
        &self,
        url: &Url,
        headers: &[(String, String)],
        subprotocols: &[String],
        compression: bool,
        deadline: tokio::time::Instant,
        user: u64,
    ) -> Result<(Stream, UpgradeResponse, Timings), SessionError> {
        loop {
            let known = crate::certs::known_issuers();
            let connecting =
                self.connect_once(url, headers, subprotocols, compression, deadline, user);
            let connected = connecting.await;
            if connected.is_ok() || !crate::certs::found_issuers(known, &self.network, user).await {
                return connected;
            }
        }
    }

    /// Connect and upgrade, measuring each phase.
    async fn connect_once(
        &self,
        url: &Url,
        headers: &[(String, String)],
        subprotocols: &[String],
        compression: bool,
        deadline: tokio::time::Instant,
        user: u64,
    ) -> Result<(Stream, UpgradeResponse, Timings), SessionError> {
        let mut timings = Timings::default();
        let transport = transport_error;

        // --- Connect: DNS → TCP → (TLS) ---
        let (host, port) = host_port(url).map_err(|e| transport(e, timings))?;
        let dialing = self.network.dial(url, user, &mut timings);
        let (tcp, _) = tokio::time::timeout_at(deadline, dialing)
            .await
            .map_err(|_| SessionError::Timeout { timings })?
            .map_err(|e| transport(e, timings))?;

        let stream: Box<dyn IoStream> = if url.scheme() == "wss" {
            let tls_start = Instant::now();
            let connector = tokio_rustls::TlsConnector::from(self.tls.for_url(url));
            let sni = crate::tls::server_name(self.server_name.as_deref(), url)
                .map_err(SessionError::Invalid)?;
            let tls = tokio::time::timeout_at(deadline, connector.connect(sni, tcp))
                .await
                .map_err(|_| SessionError::Timeout { timings })?
                .map_err(|e| {
                    transport(
                        format!("tls handshake with {host}:{port} failed: {e}"),
                        timings,
                    )
                })?;
            timings.tls_ms = ms_since(tls_start);
            Box::new(tls)
        } else {
            Box::new(tcp)
        };
        let stream = match compression {
            true => crate::deflate::wrap(stream),
            false => stream,
        };
        timings.blocked_ms = timings.dns_ms + timings.connect_ms + timings.tls_ms;

        // --- Upgrade handshake (counted as waiting) ---
        let mut hs_request = url.as_str().into_client_request().map_err(|e| {
            SessionError::Invalid(ProtocolError::InvalidRequest(format!(
                "invalid websocket url `{url}`: {e}"
            )))
        })?;
        if !subprotocols.is_empty() {
            let value = subprotocols.join(", ");
            let value = http::HeaderValue::from_str(&value).map_err(|e| {
                SessionError::Invalid(ProtocolError::InvalidRequest(format!(
                    "invalid subprotocols: {e}"
                )))
            })?;
            hs_request
                .headers_mut()
                .insert("Sec-WebSocket-Protocol", value);
        }
        if compression {
            let offer = http::HeaderValue::from_static(crate::deflate::OFFER);
            hs_request
                .headers_mut()
                .insert("Sec-WebSocket-Extensions", offer);
        }
        for (name, value) in headers {
            let name: http::HeaderName = name.parse().map_err(|e| {
                SessionError::Invalid(ProtocolError::InvalidRequest(format!(
                    "invalid header name `{name}`: {e}"
                )))
            })?;
            let value = http::HeaderValue::from_str(value).map_err(|e| {
                SessionError::Invalid(ProtocolError::InvalidRequest(format!(
                    "invalid value for header `{name}`: {e}"
                )))
            })?;
            hs_request.headers_mut().insert(name, value);
        }

        let hs_start = Instant::now();
        let (ws, hs_response) = tokio::time::timeout_at(
            deadline,
            tokio_tungstenite::client_async(hs_request, stream),
        )
        .await
        .map_err(|_| SessionError::Timeout { timings })?
        .map_err(|e| SessionError::Transport {
            status: match &e {
                tungstenite::Error::Http(response) => response.status().as_u16().into(),
                _ => 0,
            },
            message: format!("websocket handshake failed: {e}"),
            timings,
        })?;
        timings.waiting_ms = ms_since(hs_start);
        Ok((ws, hs_response, timings))
    }

    async fn run(
        &self,
        request: &PreparedRequest,
        url: &Url,
        ws_opts: &WsRequest,
        deadline: tokio::time::Instant,
        user: u64,
    ) -> Result<ProtocolResponse, SessionError> {
        let transport = transport_error;
        let (mut ws, hs_response, mut timings) = self
            .connect(
                url,
                &request.headers,
                &ws_opts.subprotocols,
                false,
                deadline,
                user,
            )
            .await?;

        // --- Send frames ---
        let mut msgs_sent: u64 = 0;
        let mut bytes_sent: u64 = 0;
        let mut sending_ms = 0.0;
        for frame in &ws_opts.send {
            if let Some(delay) = frame.delay {
                let sleep_until = tokio::time::Instant::now() + delay;
                tokio::time::sleep_until(sleep_until.min(deadline)).await;
                if tokio::time::Instant::now() >= deadline {
                    timings.sending_ms = sending_ms;
                    return Err(SessionError::Timeout { timings });
                }
            }
            let message = if frame.binary {
                Message::Binary(frame.payload.clone())
            } else {
                Message::Text(String::from_utf8_lossy(&frame.payload).into_owned().into())
            };
            let send_start = Instant::now();
            let sent = tokio::time::timeout_at(deadline, ws.send(message)).await;
            sending_ms += ms_since(send_start);
            match sent {
                Ok(Ok(())) => {
                    msgs_sent += 1;
                    bytes_sent += frame.payload.len() as u64;
                }
                Ok(Err(e)) => {
                    timings.sending_ms = sending_ms;
                    return Err(transport(format!("websocket send failed: {e}"), timings));
                }
                Err(_) => {
                    timings.sending_ms = sending_ms;
                    return Err(SessionError::Timeout { timings });
                }
            }
        }
        timings.sending_ms = sending_ms;

        // --- Receive until count / substring / session duration / timeout ---
        let target = match (&ws_opts.receive_count, &ws_opts.receive_until) {
            (Some(n), _) => *n,
            (None, Some(_)) => u64::MAX,
            (None, None) => msgs_sent.max(1),
        };
        let session_deadline = ws_opts
            .session_duration
            .map(|d| tokio::time::Instant::now() + d);
        let recv_deadline = session_deadline.map_or(deadline, |s| s.min(deadline));

        let mut msgs_received: u64 = 0;
        let mut bytes_received: u64 = 0;
        let mut last_message: Option<Message> = None;
        let mut error: Option<String> = None;
        let recv_start = Instant::now();
        while msgs_received < target {
            match tokio::time::timeout_at(recv_deadline, ws.next()).await {
                Err(_) => {
                    // Session deadline elapsing is a normal close; the overall
                    // request timeout is a failure.
                    if session_deadline.is_some_and(|s| s <= deadline) {
                        break;
                    }
                    error = Some(format!("request timed out after {:?}", request.timeout));
                    break;
                }
                Ok(None) => break,
                Ok(Some(Err(e))) => {
                    error = Some(format!("websocket receive failed: {e}"));
                    break;
                }
                Ok(Some(Ok(message))) => match message {
                    Message::Text(text) => {
                        msgs_received += 1;
                        bytes_received += text.len() as u64;
                        let matched = ws_opts
                            .receive_until
                            .as_deref()
                            .is_some_and(|needle| text.as_str().contains(needle));
                        last_message = Some(Message::Text(text));
                        if matched {
                            break;
                        }
                    }
                    Message::Binary(data) => {
                        msgs_received += 1;
                        bytes_received += data.len() as u64;
                        last_message = Some(Message::Binary(data));
                    }
                    Message::Close(_) => break,
                    // Ping/Pong/Frame are control noise; tungstenite answers pings.
                    _ => {}
                },
            }
        }
        timings.receiving_ms = ms_since(recv_start);
        timings.duration_ms = timings.sending_ms + timings.waiting_ms + timings.receiving_ms;

        let _ = ws.close(None).await;
        tracing::debug!(
            url = %url,
            msgs_sent,
            msgs_received,
            duration_ms = timings.duration_ms,
            "websocket session finished"
        );

        let (body, last_text): (Bytes, Option<String>) = match &last_message {
            Some(Message::Text(t)) => (
                Bytes::copy_from_slice(t.as_str().as_bytes()),
                Some(t.as_str().to_string()),
            ),
            Some(Message::Binary(b)) => (b.clone(), None),
            _ => (Bytes::new(), None),
        };
        let headers: Vec<(String, String)> = hs_response
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_string(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();

        Ok(ProtocolResponse {
            status: 101,
            status_text: "Switching Protocols".to_string(),
            headers,
            body,
            timings,
            bytes_sent,
            bytes_received,
            protocol_version: "ws".to_string(),
            error,
            url: url.to_string(),
            extras: serde_json::json!({
                "msgs_sent": msgs_sent,
                "msgs_received": msgs_received,
                "last_message": last_text,
            }),
        })
    }
    /// Run a connection for a script until either side closes it.
    async fn script_session(&self, url: Url, options: ScriptOptions, user: u64, io: SessionIo) {
        let SessionIo {
            mut commands,
            events,
            ..
        } = io;
        let started = Instant::now();
        let timeout = Duration::from_secs_f64((options.timeout_ms / 1000.0).clamp(0.0, 86_400.0));
        let deadline = tokio::time::Instant::now() + timeout;
        let connecting = self.connect(
            &url,
            &options.headers,
            &options.protocols,
            options.compression,
            deadline,
            user,
        );
        let connected = tokio::select! {
            connected = connecting => connected,
            () = let_go(&mut commands) => Err(transport_error(
                "closed before the connection was established".to_string(),
                Timings::default(),
            )),
        };
        let (ws, response, timings) = match connected {
            Ok(connected) => connected,
            Err(error) => {
                let (message, status) = match error {
                    SessionError::Transport {
                        message, status, ..
                    } => (message, status),
                    SessionError::Timeout { .. } => {
                        (format!("connecting timed out after {timeout:?}"), 0)
                    }
                    SessionError::Invalid(e) => (e.to_string(), 0),
                };
                let mut event = SessionEvent::new("error", Payload::Json(json!(message)))
                    .sample("ws_sessions", 1.0)
                    .sample("http_req_failed", 1.0);
                event.status = Some(status);
                events.send(event).await;
                let lost = json!({ "code": 1006, "reason": "", "status": status });
                events
                    .send(SessionEvent::new("close", Payload::Json(lost)).last())
                    .await;
                return;
            }
        };

        let headers = response.headers().iter().map(|(name, value)| {
            let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            (name.as_str().to_string(), value)
        });
        let open = json!({
            "status": response.status().as_u16(),
            "headers": headers.collect::<Vec<_>>(),
        });
        let mut event = SessionEvent::new("open", Payload::Json(open))
            .sample("ws_sessions", 1.0)
            .sample("ws_connecting", timings.blocked_ms);
        event.status = Some(101);
        events.send(event).await;

        let (mut sink, mut stream) = ws.split();
        // Reading goes on during a slow write: the server may be waiting for us
        // to read before it takes more.
        let pinged = std::sync::Mutex::new(std::collections::VecDeque::new());
        let closing = std::sync::atomic::AtomicBool::new(false);
        let writing = async {
            loop {
                let Some(SessionCommand { kind, payload }) = commands.recv().await else {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                };
                let data = match &payload {
                    Payload::Binary(data) => data.clone(),
                    Payload::Text(text) => Bytes::copy_from_slice(text.as_bytes()),
                    _ => Bytes::new(),
                };
                let size = data.len();
                let message = match (kind.as_str(), payload) {
                    ("send", Payload::Text(text)) => Message::Text(text.into()),
                    ("send", _) => Message::Binary(data),
                    ("ping", _) => {
                        if let Ok(mut pinged) = pinged.lock() {
                            pinged.push_back((data.clone(), Instant::now()));
                        }
                        Message::Ping(data)
                    }
                    ("close", Payload::Json(frame)) => {
                        let code = frame["code"].as_u64().unwrap_or(1000) as u16;
                        let reason = frame["reason"].as_str().unwrap_or_default().to_string();
                        closing.store(true, std::sync::atomic::Ordering::Relaxed);
                        let _ = sink
                            .send(Message::Close(Some(CloseFrame {
                                code: code.into(),
                                reason: reason.into(),
                            })))
                            .await;
                        break;
                    }
                    _ => continue,
                };
                let counts = matches!(message, Message::Text(_) | Message::Binary(_));
                if sink.send(message).await.is_err() {
                    // The reading half reports why.
                    break;
                }
                if counts {
                    let sent = SessionEvent::new("sent", Payload::Json(json!(size)))
                        .sample("ws_msgs_sent", 1.0)
                        .sample("data_sent", size as f64);
                    events.send(sent).await;
                }
            }
            tokio::time::sleep(CLOSE_TIME).await;
        };
        let reading = async {
            let mut goodbye = None;
            loop {
                let event = match stream.next().await {
                    None | Some(Err(tungstenite::Error::ConnectionClosed)) => {
                        break (goodbye, None)
                    }
                    Some(Err(e)) => break (goodbye, Some(e.to_string())),
                    Some(Ok(message)) => match message {
                        Message::Text(text) => {
                            let size = text.len() as f64;
                            SessionEvent::new("text", Payload::Text(text.as_str().to_string()))
                                .sample("ws_msgs_received", 1.0)
                                .sample("data_received", size)
                        }
                        Message::Binary(data) => {
                            let size = data.len() as f64;
                            SessionEvent::new("binary", Payload::Binary(data))
                                .sample("ws_msgs_received", 1.0)
                                .sample("data_received", size)
                        }
                        Message::Ping(data) => SessionEvent::new("ping", Payload::Binary(data)),
                        Message::Pong(data) => {
                            let sent = pinged.lock().ok().and_then(|mut pinged| {
                                let at = pinged.iter().position(|(sent, _)| *sent == data)?;
                                pinged.drain(..=at).next_back()
                            });
                            let event = SessionEvent::new("pong", Payload::Binary(data));
                            match sent {
                                Some((_, sent)) => event.sample("ws_ping", ms_since(sent)),
                                None => event,
                            }
                        }
                        Message::Close(frame) => {
                            goodbye = Some(frame.map_or((1005, String::new()), |frame| {
                                (frame.code.into(), frame.reason.to_string())
                            }));
                            continue;
                        }
                        Message::Frame(_) => continue,
                    },
                };
                if !events.send(event).await {
                    break (goodbye, None);
                }
            }
        };
        // Ends when the server has hung up, or did not answer our goodbye.
        let (goodbye, error) = tokio::select! {
            ended = reading => ended,
            () = writing => (None, None),
        };
        // Some servers hang up as soon as they are told goodbye.
        let closing = closing.load(std::sync::atomic::Ordering::Relaxed);
        let failed = goodbye.is_none() && error.is_some() && !closing;
        if let (Some(message), true) = (error, failed) {
            events
                .send(SessionEvent::new("error", Payload::Json(json!(message))))
                .await;
        }
        let (code, reason): (u16, _) = goodbye.unwrap_or((1006, String::new()));
        let close = json!({ "code": code, "reason": reason, "status": 101 });
        let event = SessionEvent::new("close", Payload::Json(close))
            .sample("ws_session_duration", ms_since(started))
            .sample("http_req_failed", f64::from(failed));
        events.send(event.last()).await;
    }
}

/// Resolves when the script closes a connection that is still being set up.
async fn let_go(commands: &mut tokio::sync::mpsc::UnboundedReceiver<SessionCommand>) {
    while let Some(command) = commands.recv().await {
        if command.kind == "close" {
            return;
        }
    }
}
