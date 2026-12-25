//! Profiling and debugging of one VU, through V8's inspector protocol.

use std::cell::Cell;
use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tungstenite::{Message, WebSocket};
use v8::inspector::{
    Channel, ChannelImpl, StringBuffer, StringView, V8Inspector, V8InspectorClient,
    V8InspectorClientImpl, V8InspectorClientTrustLevel, V8InspectorSession,
};

const CONTEXT_GROUP: i32 = 1;

/// What to attach to the first VU.
#[derive(Debug, Clone)]
pub enum DevTools {
    Profile(Arc<Profile>),
    Inspect(Arc<Inspector>),
}

// ---------------------------------------------------------------------------
// profiles
// ---------------------------------------------------------------------------

/// CPU profile of every call into one VU. V8 samples the thread a profile was
/// started on and VUs change threads, so each call is profiled by itself.
#[derive(Debug, Default)]
pub struct Profile(Mutex<Merged>);

#[derive(Debug, Default)]
struct Merged {
    nodes: Vec<Value>,
    /// (parent id, call frame) -> id
    ids: HashMap<(u64, String), u64>,
    samples: Vec<u64>,
    deltas: Vec<i64>,
}

impl Profile {
    fn add(&self, profile: &Value) {
        let mut merged = self.0.lock();
        let merged = &mut *merged;
        let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
        let nodes = list(&profile["nodes"]);
        let mut parents = HashMap::new();
        for node in &nodes {
            for child in list(&node["children"]) {
                parents.insert(child.as_u64(), node["id"].as_u64());
            }
        }
        // V8 lists parents before their children.
        let mut new_ids = HashMap::new();
        for node in &nodes {
            let id = node["id"].as_u64();
            let parent = parents.get(&id).and_then(|p| new_ids.get(p)).copied();
            let frame = &node["callFrame"];
            let next = merged.nodes.len() as u64 + 1;
            let new = *merged
                .ids
                .entry((parent.unwrap_or(0), frame.to_string()))
                .or_insert(next);
            new_ids.insert(id, new);
            if new == next {
                merged.nodes.push(json!({
                    "id": new, "callFrame": frame, "hitCount": 0, "children": [], "positionTicks": [],
                }));
                if let Some(Value::Array(children)) = parent
                    .and_then(|p| merged.nodes.get_mut(p as usize - 1))
                    .and_then(|p| p.get_mut("children"))
                {
                    children.push(new.into());
                }
            }
            let target = &mut merged.nodes[new as usize - 1];
            let hits = |node: &Value| node["hitCount"].as_u64().unwrap_or(0);
            target["hitCount"] = (hits(target) + hits(node)).into();
            for tick in list(&node["positionTicks"]) {
                let Some(ticks) = target["positionTicks"].as_array_mut() else {
                    continue;
                };
                match ticks.iter_mut().find(|t| t["line"] == tick["line"]) {
                    Some(t) => {
                        t["ticks"] = (t["ticks"].as_u64().unwrap_or(0)
                            + tick["ticks"].as_u64().unwrap_or(0))
                        .into();
                    }
                    None => ticks.push(tick),
                }
            }
        }
        let samples = list(&profile["samples"]);
        merged
            .samples
            .extend(samples.iter().filter_map(|id| new_ids.get(&id.as_u64())));
        let deltas = list(&profile["timeDeltas"]);
        merged
            .deltas
            .extend(deltas.iter().filter_map(Value::as_i64));
    }

    /// The `.cpuprofile` format, which Chrome DevTools and VS Code open. Time
    /// between calls is left out.
    pub fn to_json(&self) -> String {
        let merged = self.0.lock();
        json!({
            "nodes": merged.nodes,
            "startTime": 0,
            "endTime": merged.deltas.iter().sum::<i64>(),
            "samples": merged.samples,
            "timeDeltas": merged.deltas,
        })
        .to_string()
    }

    /// The lines that took the most time, as (share of the total, place),
    /// without the time spent in `sleep` and HTTP requests.
    pub fn slowest_lines(&self, count: usize) -> Vec<(f64, String)> {
        let merged = self.0.lock();
        let mut parents = HashMap::new();
        for node in &merged.nodes {
            for child in node["children"].as_array().into_iter().flatten() {
                parents.insert(child.as_u64(), &node["callFrame"]);
            }
        }
        let name_of = |frame: &Value| frame["functionName"].as_str().unwrap_or("").to_string();
        let mut lines: HashMap<String, u64> = HashMap::new();
        for node in &merged.nodes {
            let frame = &node["callFrame"];
            let url = frame["url"].as_str().unwrap_or("");
            let mut function = name_of(frame);
            if function.is_empty() && url.is_empty() {
                // loadr's native functions have no name, their wrappers do.
                function = parents
                    .get(&node["id"].as_u64())
                    .map_or_else(String::new, |parent| name_of(parent));
                if function == "globalThis.sleep" || function == "request" {
                    continue;
                }
            }
            if function.is_empty() {
                function = "(anonymous)".to_string();
            }
            for tick in node["positionTicks"].as_array().into_iter().flatten() {
                let place = if url.is_empty() || url.starts_with("loadr:") {
                    format!("{function} (built in)")
                } else {
                    format!("{url}:{} {function}", tick["line"])
                };
                *lines.entry(place).or_default() += tick["ticks"].as_u64().unwrap_or(0);
            }
        }
        let total = lines.values().sum::<u64>().max(1) as f64;
        let mut lines: Vec<_> = lines
            .into_iter()
            .map(|(place, ticks)| (ticks as f64 / total, place))
            .collect();
        lines.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        lines.truncate(count);
        lines
    }
}

// ---------------------------------------------------------------------------
// debugger server
// ---------------------------------------------------------------------------

/// Serves one VU to Chrome DevTools.
#[derive(Debug)]
pub struct Inspector {
    addr: SocketAddr,
    id: String,
    /// Taken by the VU that is debugged.
    vu: Mutex<Option<Link>>,
}

/// The VU's end of the connection. `None` means the debugger disconnected.
#[derive(Debug)]
struct Link {
    incoming: Receiver<Option<String>>,
    outgoing: Sender<String>,
}

impl Inspector {
    /// Listen on `addr`, which must be a loopback address: whoever connects can
    /// run code in the test.
    pub fn start(addr: SocketAddr) -> Result<Arc<Self>, String> {
        if !addr.ip().is_loopback() {
            return Err(format!(
                "refusing to debug on {addr}: only loopback addresses such as 127.0.0.1 are allowed"
            ));
        }
        let listener =
            TcpListener::bind(addr).map_err(|e| format!("cannot listen on {addr}: {e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let (to_vu, incoming) = channel();
        let (outgoing, from_vu) = channel();
        let id = uuid::Uuid::new_v4().to_string();
        let inspector = Arc::new(Inspector {
            addr,
            id: id.clone(),
            vu: Mutex::new(Some(Link { incoming, outgoing })),
        });
        let server = Arc::new(Server {
            addr,
            id,
            debugger: Mutex::new((to_vu, from_vu)),
        });
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let server = Arc::clone(&server);
                // Errors end that connection only.
                std::thread::spawn(move || drop(server.serve(stream)));
            }
        });
        Ok(inspector)
    }

    pub fn url(&self) -> String {
        format!("ws://{}/{}", self.addr, self.id)
    }
}

struct Server {
    addr: SocketAddr,
    id: String,
    /// The debugger's end of the VU's `Link`, locked while one is connected.
    debugger: Mutex<(Sender<Option<String>>, Receiver<String>)>,
}

impl Server {
    fn serve(&self, mut stream: TcpStream) -> Result<(), Box<dyn std::error::Error>> {
        let Server { addr, id, debugger } = self;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") && head.len() < 16 * 1024 {
            stream.read_exact(&mut byte)?;
            head.push(byte[0]);
        }
        let text = String::from_utf8_lossy(&head).to_string();
        let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
        let header = |name: &str| {
            text.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
        };
        // A web page can reach this port under its own host name (DNS rebinding).
        let host = header("host").unwrap_or("");
        let host = host.rsplit_once(':').map_or(host, |(name, _)| name);
        let is_local = host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if !is_local {
            stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")?;
            return Ok(());
        }
        if let (true, Some(key)) = (path == format!("/{id}"), header("sec-websocket-key")) {
            let Some(debugger) = debugger.try_lock() else {
                stream.write_all(b"HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\n\r\n")?;
                return Ok(());
            };
            let (to_vu, from_vu) = &*debugger;
            let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
            write!(
                stream,
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )?;
            stream.set_read_timeout(Some(Duration::from_millis(10)))?;
            let role = tungstenite::protocol::Role::Server;
            // Replies meant for an earlier debugger.
            while from_vu.try_recv().is_ok() {}
            let result = relay(
                WebSocket::from_raw_socket(stream, role, None),
                to_vu,
                from_vu,
            );
            to_vu.send(None)?;
            return result;
        }
        let body = match path.trim_end_matches('/') {
            "/json/version" => json!({ "Browser": "loadr", "Protocol-Version": "1.3" }),
            "/json" | "/json/list" => json!([{
                "id": id,
                "type": "node",
                "title": "loadr VU",
                "description": "loadr script",
                "url": "file://",
                "webSocketDebuggerUrl": format!("ws://{addr}/{id}"),
            }]),
            _ => {
                stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")?;
                return Ok(());
            }
        }
        .to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
            body.len()
        )?;
        Ok(())
    }
}

/// Pass messages both ways until the debugger leaves.
fn relay(
    mut socket: WebSocket<TcpStream>,
    to_vu: &Sender<Option<String>>,
    from_vu: &Receiver<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    loop {
        while let Ok(message) = from_vu.try_recv() {
            socket.send(Message::text(message))?;
        }
        match socket.read() {
            Ok(Message::Text(text)) => to_vu.send(Some(text.to_string()))?,
            Ok(Message::Close(_)) => return Ok(()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), TimedOut | WouldBlock) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

// ---------------------------------------------------------------------------
// the attached VU
// ---------------------------------------------------------------------------

/// Inspector session of a VU's isolate. Every method, and dropping it, needs
/// the isolate locked and a handle scope.
pub struct Attached {
    session: Box<V8InspectorSession>,
    inspector: V8Inspector,
    client: Arc<Client>,
    profile: Option<Arc<Profile>>,
}

// SAFETY: only used while holding the lock of the isolate it belongs to.
unsafe impl Send for Attached {}

/// Shared with the callbacks V8 makes.
struct Client {
    link: Option<Link>,
    replies: Mutex<Vec<String>>,
    session: Cell<*const V8InspectorSession>,
    started: AtomicBool,
    paused: AtomicBool,
}

impl Client {
    fn dispatch(&self, message: &str) {
        // SAFETY: set in `attach` to the boxed session, which outlives every
        // call; V8 allows dispatching from within its pause callback.
        if let Some(session) = unsafe { self.session.get().as_ref() } {
            // V8 reads one-byte messages as Latin-1.
            let wide: Vec<u16> = message.encode_utf16().collect();
            session.dispatch_protocol_message(StringView::from(&wide[..]));
        }
    }

    fn handle(&self, message: Option<String>) {
        match message {
            Some(message) => self.dispatch(&message),
            // Let the script run on, and start afresh for the next debugger.
            None => {
                for domain in ["Debugger", "Runtime", "Profiler", "HeapProfiler"] {
                    self.dispatch(
                        &json!({ "id": 0, "method": format!("{domain}.disable") }).to_string(),
                    );
                }
            }
        }
    }

    fn wait_while(&self, waiting: impl Fn() -> bool) {
        while let (true, Some(link)) = (waiting(), &self.link) {
            match link.incoming.recv() {
                Ok(message) => self.handle(message),
                Err(_) => return,
            }
        }
    }

    fn reply(&self, message: String) {
        match &self.link {
            Some(link) => drop(link.outgoing.send(message)),
            None => self.replies.lock().push(message),
        }
    }
}

struct Callbacks(Arc<Client>);

impl V8InspectorClientImpl for Callbacks {
    fn run_message_loop_on_pause(&self, _context_group_id: i32) {
        self.0.paused.store(true, Ordering::Relaxed);
        self.0.wait_while(|| self.0.paused.load(Ordering::Relaxed));
    }

    fn quit_message_loop_on_pause(&self) {
        self.0.paused.store(false, Ordering::Relaxed);
    }

    fn run_if_waiting_for_debugger(&self, _context_group_id: i32) {
        self.0.started.store(true, Ordering::Relaxed);
    }
}

impl ChannelImpl for Callbacks {
    fn send_response(&self, _call_id: i32, message: v8::UniquePtr<StringBuffer>) {
        self.send_notification(message);
    }

    fn send_notification(&self, message: v8::UniquePtr<StringBuffer>) {
        if let Some(message) = message.as_ref() {
            self.0.reply(message.string().to_string());
        }
    }

    fn flush_protocol_notifications(&self) {}
}

impl DevTools {
    /// `None` if another VU is being debugged already.
    pub fn attach(&self, scope: &mut v8::PinScope<'_, '_>) -> Option<Attached> {
        let (profile, link) = match self {
            DevTools::Profile(profile) => (Some(Arc::clone(profile)), None),
            DevTools::Inspect(inspector) => (None, Some(inspector.vu.lock().take()?)),
        };
        #[allow(clippy::arc_with_non_send_sync)]
        let client = Arc::new(Client {
            link,
            replies: Mutex::default(),
            session: Cell::new(std::ptr::null()),
            started: AtomicBool::new(false),
            paused: AtomicBool::new(false),
        });
        let callbacks = || Box::new(Callbacks(Arc::clone(&client)));
        if profile.is_some() {
            // More accurate lines for compiled code.
            scope.use_detailed_source_positions_for_profiling();
        }
        let context = scope.get_current_context();
        let inspector = V8Inspector::create(scope, V8InspectorClient::new(callbacks()));
        let name = StringView::from(&b"loadr VU"[..]);
        let aux = StringView::from(&br#"{"isDefault":true}"#[..]);
        inspector.context_created(context, CONTEXT_GROUP, name, aux);
        let session = Box::new(inspector.connect(
            CONTEXT_GROUP,
            Channel::new(callbacks()),
            StringView::empty(),
            V8InspectorClientTrustLevel::FullyTrusted,
        ));
        client.session.set(&*session);
        let attached = Attached {
            session,
            inspector,
            client,
            profile,
        };
        if attached.profile.is_some() {
            attached
                .client
                .dispatch(r#"{"id":1,"method":"Profiler.enable"}"#);
            attached.client.dispatch(
                r#"{"id":2,"method":"Profiler.setSamplingInterval","params":{"interval":200}}"#,
            );
        } else {
            let client = &attached.client;
            client.wait_while(|| !client.started.load(Ordering::Relaxed));
        }
        Some(attached)
    }
}

impl Attached {
    pub fn is_debugger(&self) -> bool {
        self.profile.is_none()
    }

    /// Stop on the first line of the test, when all its files are known.
    pub fn pause_on_start(&self) {
        if self.is_debugger() {
            let reason = StringView::from(&b"Break on start"[..]);
            self.session
                .schedule_pause_on_next_statement(reason, StringView::empty());
        }
    }

    pub fn before_call(&self) {
        if self.profile.is_some() {
            self.client
                .dispatch(r#"{"id":3,"method":"Profiler.start"}"#);
        }
        // Sent while the VU was idle, new breakpoints for example.
        while let Some(message) = self
            .client
            .link
            .as_ref()
            .and_then(|link| link.incoming.try_recv().ok())
        {
            self.client.handle(message);
        }
    }

    pub fn after_call(&self) {
        let Some(profile) = &self.profile else { return };
        self.client.replies.lock().clear();
        self.client.dispatch(r#"{"id":4,"method":"Profiler.stop"}"#);
        for reply in self.client.replies.lock().drain(..) {
            if let Ok(reply) = serde_json::from_str::<Value>(&reply) {
                if reply["id"] == 4 {
                    profile.add(&reply["result"]["profile"]);
                }
            }
        }
    }

    pub fn detach(self, context: v8::Local<'_, v8::Context>) {
        self.inspector.context_destroyed(context);
    }
}
