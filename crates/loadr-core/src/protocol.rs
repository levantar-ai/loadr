//! The protocol abstraction: handlers execute prepared requests for VUs and
//! return responses with detailed phase timings.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tokio::net::{TcpSocket, TcpStream};

use crate::error::ProtocolError;
use crate::vu::VuContext;

static PRIVATE_PORTS: parking_lot::Mutex<Vec<u16>> = parking_lot::Mutex::new(Vec::new());

/// A local port that controls a program of loadr's own, such as Chrome. Tests cannot
/// [`connect`] to it while this lives.
pub struct PrivatePort(u16);

impl PrivatePort {
    pub fn new(port: u16) -> Self {
        PRIVATE_PORTS.lock().push(port);
        PrivatePort(port)
    }
}

impl Drop for PrivatePort {
    fn drop(&mut self) {
        let mut ports = PRIVATE_PORTS.lock();
        if let Some(at) = ports.iter().position(|port| *port == self.0) {
            ports.swap_remove(at);
        }
    }
}

/// A number for the kind of failure: 1000 and up for errors on the way, 1400 and
/// up for what a server answered, 0 if there was none.
pub fn error_code(status: i64, error: Option<&str>) -> i64 {
    let Some(error) = error.filter(|error| !error.is_empty()) else {
        return if status >= 400 { 1000 + status } else { 0 };
    };
    let error = error.to_ascii_lowercase();
    let has = |texts: &[&str]| texts.iter().any(|text| error.contains(text));
    match () {
        () if error.starts_with("the address ") && has(&["is blocked by"]) => 1110,
        () if error.starts_with("the hostname ") && has(&["is blocked by"]) => 1111,
        () if has(&["unknownissuer", "unknown issuer"]) => 1310,
        () if has(&["notvalidforname", "not valid for name"]) => 1311,
        () if has(&["timed out", "timeout", "time out", "deadline"]) => 1050,
        () if has(&["dns", "resolve", "lookup", "name or service"]) => 1101,
        () if has(&["refused"]) => 1212,
        () if has(&["reset by peer"]) => 1220,
        () if has(&["broken pipe"]) => 1201,
        () if has(&["tls", "certificate"]) => 1300,
        () if has(&["url", "uri"]) => 1020,
        () => 1000,
    }
}

/// Connect to what a test names. `from` is the address of this machine to use.
pub async fn connect(addr: SocketAddr, from: Option<IpAddr>) -> std::io::Result<TcpStream> {
    let tcp = match from {
        None => TcpStream::connect(addr).await?,
        Some(from) => {
            let socket = match from {
                IpAddr::V4(_) => TcpSocket::new_v4()?,
                IpAddr::V6(_) => TcpSocket::new_v6()?,
            };
            socket.bind(SocketAddr::new(from, 0))?;
            socket.connect(addr).await?
        }
    };
    let peer = tcp.peer_addr()?;
    if peer.ip().to_canonical().is_loopback() && PRIVATE_PORTS.lock().contains(&peer.port()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "this port controls loadr's own browser",
        ));
    }
    Ok(tcp)
}

/// Phase timings for one request, all in milliseconds.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct Timings {
    /// DNS resolution.
    pub dns_ms: f64,
    /// TCP connect.
    pub connect_ms: f64,
    /// TLS handshake.
    pub tls_ms: f64,
    /// Writing the request.
    pub sending_ms: f64,
    /// First byte wait (TTFB) after the request was sent.
    pub waiting_ms: f64,
    /// Reading the response body.
    pub receiving_ms: f64,
    /// sending + waiting + receiving (excludes connection setup).
    pub duration_ms: f64,
    /// Time spent acquiring a connection (dns + connect + tls when not reused).
    pub blocked_ms: f64,
}

/// A fully rendered request, ready for a protocol handler.
#[derive(Debug, Clone)]
pub struct PreparedRequest {
    /// Metric name tag for this request.
    pub name: String,
    /// Resolved protocol: `http`, `ws`, `grpc`, `graphql`, `tcp`, `udp`, `dns`, `ping`, or a plugin name.
    pub protocol: String,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    pub timeout: Duration,
    pub follow_redirects: bool,
    pub max_redirects: u32,
    /// Protocol-specific options, already template-rendered.
    pub options: RequestOptions,
}

/// Protocol-specific options.
#[derive(Debug, Clone, Default)]
pub struct RequestOptions {
    pub ws: Option<WsRequest>,
    pub grpc: Option<GrpcRequest>,
    pub socket: Option<SocketRequest>,
    /// Free-form options for plugin protocols.
    pub plugin: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default)]
pub struct WsRequest {
    pub subprotocols: Vec<String>,
    pub send: Vec<WsFrame>,
    pub receive_count: Option<u64>,
    pub receive_until: Option<String>,
    pub session_duration: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct WsFrame {
    pub payload: Bytes,
    pub binary: bool,
    pub delay: Option<Duration>,
}

#[derive(Debug, Clone, Default)]
pub struct GrpcRequest {
    pub proto_files: Vec<std::path::PathBuf>,
    pub proto_includes: Vec<std::path::PathBuf>,
    pub reflection: bool,
    pub service: String,
    pub method: String,
    /// Unary request message (JSON-encoded).
    pub message: Option<serde_json::Value>,
    /// Streaming request messages.
    pub messages: Vec<serde_json::Value>,
    pub metadata: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct SocketRequest {
    pub payload: Bytes,
    pub read_bytes: Option<u64>,
    pub read_until_close: bool,
    pub read_timeout: Option<Duration>,
}

/// The connection that a VU's last HTTP request used, for scripts: the server's IP
/// address and port, and for HTTPS the TLS version and cipher suite, a line each.
#[derive(Debug, Default)]
pub struct LastConnection(pub Option<std::sync::Arc<str>>);

/// The response from a protocol handler.
#[derive(Debug, Clone, Default)]
pub struct ProtocolResponse {
    /// HTTP status, gRPC status or DNS response code, or 0 when not applicable.
    pub status: i64,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    pub timings: Timings,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    /// e.g. `HTTP/1.1`, `HTTP/2`, `grpc`, `ws`.
    pub protocol_version: String,
    /// Transport-level failure, if any (the request still produced samples).
    pub error: Option<String>,
    /// Final URL after redirects.
    pub url: String,
    /// Protocol-specific extras (ws message counts, grpc messages, ...).
    pub extras: serde_json::Value,
}

impl ProtocolResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn body_text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    /// Failed = transport error or status >= 400 (HTTP) / non-zero (gRPC, DNS).
    pub fn failed(&self) -> bool {
        if self.error.is_some() {
            return true;
        }
        match self.protocol_version.as_str() {
            v if v.starts_with("HTTP") => self.status >= 400,
            "grpc" | "dns" => self.status != 0,
            _ => false,
        }
    }
}

/// A protocol implementation (built-in or plugin-provided).
#[async_trait]
pub trait ProtocolHandler: Send + Sync {
    /// Protocol name as used in YAML (`http`, `ws`, ...).
    fn name(&self) -> &str;

    /// Execute one request for a VU. Transport failures should be reported via
    /// `ProtocolResponse::error` where possible (so timings/bytes still count);
    /// `Err` is for situations where no meaningful response exists.
    async fn execute(
        &self,
        ctx: &mut VuContext,
        request: &PreparedRequest,
    ) -> Result<ProtocolResponse, ProtocolError>;

    /// Open a connection that a script drives, see [`crate::session`]. What the
    /// `options` are is between the handler and `loadr-js`.
    fn session(
        &self,
        _ctx: &mut VuContext,
        _options: serde_json::Value,
        _io: crate::session::SessionIo,
    ) -> Result<futures::future::BoxFuture<'static, ()>, ProtocolError> {
        Err(ProtocolError::InvalidRequest(format!(
            "`{}` is not available to scripts",
            self.name()
        )))
    }
}

/// Process-global map of URL scheme -> protocol-name, populated by the host
/// when it loads protocol *plugins* that declare the scheme(s) they serve
/// (via `plugin.toml`'s `[plugin].schemes` or the plugin's `info().schemes`).
///
/// Built-in scheme inference always wins; this map only extends `infer` so a
/// runtime-loaded protocol plugin — which cannot edit core — can claim a URL
/// scheme like `mongodb://`. The map is keyed by lowercase scheme and maps to
/// the registered protocol handler name (the plugin's `name()`), which the
/// `ProtocolRegistry` then resolves to a handler.
fn plugin_scheme_aliases() -> &'static RwLock<HashMap<String, String>> {
    static ALIASES: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();
    ALIASES.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Register URL scheme(s) that route to a loaded protocol plugin named
/// `protocol`. Idempotent; later registrations for the same scheme win.
///
/// Built-in schemes are never overridden by this map (see [`ProtocolRegistry::infer`]).
pub fn register_plugin_schemes(protocol: &str, schemes: &[String]) {
    if schemes.is_empty() {
        return;
    }
    let mut map = plugin_scheme_aliases().write().expect("scheme alias lock");
    for scheme in schemes {
        map.insert(scheme.to_ascii_lowercase(), protocol.to_string());
    }
}

/// Look up a plugin-declared scheme alias. Returns the protocol-handler name.
pub fn plugin_scheme(scheme: &str) -> Option<String> {
    plugin_scheme_aliases()
        .read()
        .expect("scheme alias lock")
        .get(&scheme.to_ascii_lowercase())
        .cloned()
}

/// Clear all registered plugin scheme aliases (test support).
#[doc(hidden)]
pub fn clear_plugin_schemes() {
    plugin_scheme_aliases()
        .write()
        .expect("scheme alias lock")
        .clear();
}

/// Registry of protocol handlers, keyed by name with scheme aliases.
#[derive(Default, Clone)]
pub struct ProtocolRegistry {
    handlers: HashMap<String, Arc<dyn ProtocolHandler>>,
}

impl ProtocolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, handler: Arc<dyn ProtocolHandler>) {
        self.handlers.insert(handler.name().to_string(), handler);
    }

    pub fn register_alias(&mut self, alias: &str, target: &str) {
        if let Some(h) = self.handlers.get(target).cloned() {
            self.handlers.insert(alias.to_string(), h);
        }
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn ProtocolHandler>> {
        self.handlers.get(name).cloned()
    }

    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.handlers.keys().cloned().collect();
        v.sort();
        v
    }

    /// Infer the protocol from an explicit setting or the URL scheme.
    ///
    /// Built-in schemes are matched first; an unknown scheme is then looked up
    /// against plugin-declared scheme aliases ([`register_plugin_schemes`])
    /// before falling back to `http`. An explicit `protocol:` that is neither a
    /// built-in alias nor a plugin scheme is passed through verbatim (so it can
    /// match a loaded plugin handler by name).
    pub fn infer(explicit: Option<&str>, url: &str) -> String {
        if let Some(p) = explicit {
            return match p {
                "https" => "http".to_string(),
                "websocket" | "wss" => "ws".to_string(),
                "sses" => "sse".to_string(),
                other => plugin_scheme(other).unwrap_or_else(|| other.to_string()),
            };
        }
        let scheme = url.split("://").next().unwrap_or("");
        match scheme {
            "http" | "https" => "http".to_string(),
            "ws" | "wss" => "ws".to_string(),
            "grpc" | "grpcs" => "grpc".to_string(),
            "sse" | "sses" => "sse".to_string(),
            "tcp" => "tcp".to_string(),
            "udp" => "udp".to_string(),
            "dns" => "dns".to_string(),
            "ping" => "ping".to_string(),
            other => plugin_scheme(other).unwrap_or_else(|| "http".to_string()),
        }
    }
}

impl std::fmt::Debug for ProtocolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProtocolRegistry")
            .field("handlers", &self.names())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infer_protocols() {
        assert_eq!(ProtocolRegistry::infer(None, "https://x/"), "http");
        assert_eq!(ProtocolRegistry::infer(None, "wss://x/"), "ws");
        assert_eq!(ProtocolRegistry::infer(None, "grpc://x/"), "grpc");
        assert_eq!(ProtocolRegistry::infer(None, "tcp://x:9"), "tcp");
        assert_eq!(ProtocolRegistry::infer(None, "sse://x/"), "sse");
        assert_eq!(ProtocolRegistry::infer(None, "sses://x/"), "sse");
        // Redis is a plugin now: its scheme falls back to http until the plugin
        // claims `redis`/`rediss` via register_plugin_schemes.
        assert_eq!(ProtocolRegistry::infer(None, "redis://x:6379"), "http");
        assert_eq!(ProtocolRegistry::infer(None, "/relative"), "http");
        assert_eq!(
            ProtocolRegistry::infer(Some("graphql"), "https://x/"),
            "graphql"
        );
        assert_eq!(
            ProtocolRegistry::infer(Some("websocket"), "https://x/"),
            "ws"
        );
        assert_eq!(ProtocolRegistry::infer(Some("sses"), "sses://x/"), "sse");
        assert_eq!(
            ProtocolRegistry::infer(Some("browser"), "https://x/"),
            "browser"
        );
    }

    #[test]
    fn plugin_scheme_routing() {
        clear_plugin_schemes();
        // Unknown scheme falls back to http until a plugin claims it.
        assert_eq!(ProtocolRegistry::infer(None, "mongodb://h/db"), "http");
        register_plugin_schemes("mongo", &["mongodb".to_string(), "mongo".to_string()]);
        // Now the URL scheme routes to the plugin handler name.
        assert_eq!(ProtocolRegistry::infer(None, "mongodb://h/db"), "mongo");
        assert_eq!(ProtocolRegistry::infer(None, "MONGO://h/db"), "mongo");
        // Explicit `protocol:` matching a plugin scheme also resolves.
        assert_eq!(ProtocolRegistry::infer(Some("mongodb"), "x"), "mongo");
        // Built-in schemes always win over plugin aliases.
        register_plugin_schemes("rogue", &["https".to_string()]);
        assert_eq!(ProtocolRegistry::infer(None, "https://h/"), "http");
        clear_plugin_schemes();
    }

    #[tokio::test]
    async fn tests_cannot_connect_to_private_ports() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let private = PrivatePort::new(port);
        for host in ["127.0.0.1", "::ffff:127.0.0.1"] {
            let address = SocketAddr::new(host.parse().unwrap(), port);
            let refusal = connect(address, None).await.unwrap_err().kind();
            // Windows cannot connect to an IPv4 address in this form at all.
            let impossible = cfg!(windows) && host.starts_with("::");
            assert!(
                impossible || refusal == std::io::ErrorKind::PermissionDenied,
                "{host}: {refusal}"
            );
        }
        drop(private);
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        assert!(connect(address, None).await.is_ok());
        let from = connect(address, address.ip().into()).await.unwrap();
        assert_eq!(from.local_addr().unwrap().ip(), address.ip());
    }

    #[test]
    fn response_failed_semantics() {
        let mut r = ProtocolResponse {
            status: 200,
            protocol_version: "HTTP/1.1".into(),
            ..Default::default()
        };
        assert!(!r.failed());
        r.status = 500;
        assert!(r.failed());
        r.status = 200;
        r.error = Some("boom".into());
        assert!(r.failed());
        let g = ProtocolResponse {
            status: 0,
            protocol_version: "grpc".into(),
            ..Default::default()
        };
        assert!(!g.failed());
    }
}
