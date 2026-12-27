//! Redis for scripts: single servers, sentinels and clusters.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::future::BoxFuture;
use loadr_config::{HttpDefaults, TlsConfig};
use loadr_core::error::ProtocolError;
use loadr_core::protocol::{PreparedRequest, ProtocolHandler, ProtocolResponse};
use loadr_core::session::{Payload, SessionEvent, SessionIo};
use loadr_core::vu::VuContext;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use url::Url;

use crate::net::{ms_since, IoStream, Network};
use crate::tls::ScriptTls;

/// Not `redis`, which is the plugin for YAML tests.
pub(crate) const NAME: &str = "redis-client";

pub struct RedisHandler {
    network: Arc<Network>,
    tls: TlsConfig,
    base_dir: std::path::PathBuf,
}

impl RedisHandler {
    pub fn new(defaults: &HttpDefaults, base_dir: &std::path::Path) -> Result<Self, ProtocolError> {
        Ok(RedisHandler {
            network: Arc::new(Network::new(defaults)?),
            tls: defaults.tls.clone(),
            base_dir: base_dir.to_path_buf(),
        })
    }
}

/// What `loadr-js/src/stdlib.js` asks for: one command of one client.
#[derive(serde::Deserialize)]
struct Call {
    /// Clients with the same options share their connections.
    options: Value,
    args: Vec<String>,
}

#[derive(serde::Deserialize)]
struct Options {
    /// `host:port` of the server, the sentinels or the first cluster nodes.
    nodes: Vec<String>,
    username: Option<String>,
    password: Option<String>,
    client_name: Option<String>,
    #[serde(default)]
    database: u32,
    tls: Option<ScriptTls>,
    dial_timeout_ms: f64,
    read_timeout_ms: f64,
    write_timeout_ms: f64,
    pool_size: usize,
    /// Ask the sentinels at `nodes` for the server of this name.
    master_name: Option<String>,
    sentinel_username: Option<String>,
    sentinel_password: Option<String>,
    #[serde(default)]
    cluster: bool,
    #[serde(default)]
    max_redirects: usize,
    /// Read from replicas too.
    #[serde(default)]
    read_only: bool,
}

/// The connections of one VU to one server. They stay open between iterations.
struct Client {
    options: Options,
    network: Arc<Network>,
    tls: Option<Arc<rustls::ClientConfig>>,
    user: u64,
    idle: Mutex<HashMap<String, Vec<Connection>>>,
    limit: tokio::sync::Semaphore,
    /// Which nodes of a cluster have which slots.
    slots: Mutex<Vec<Slots>>,
}

#[derive(Clone, Debug, PartialEq)]
struct Slots {
    first: u16,
    last: u16,
    /// The master first.
    nodes: Vec<String>,
}

/// By their options.
type Clients = HashMap<String, Arc<Client>>;

#[async_trait]
impl ProtocolHandler for RedisHandler {
    fn name(&self) -> &str {
        NAME
    }

    async fn execute(
        &self,
        _: &mut VuContext,
        _: &PreparedRequest,
    ) -> Result<ProtocolResponse, ProtocolError> {
        Err(ProtocolError::InvalidRequest(
            "only scripts have this client: YAML tests use the redis plugin".to_string(),
        ))
    }

    fn session(
        &self,
        ctx: &mut VuContext,
        options: Value,
        io: SessionIo,
    ) -> Result<BoxFuture<'static, ()>, ProtocolError> {
        let invalid = |e: serde_json::Error| ProtocolError::InvalidRequest(e.to_string());
        let call: Call = serde_json::from_value(options).map_err(invalid)?;
        let key = call.options.to_string();
        let user = ctx.vu_id;
        let clients = ctx.extensions.get_or_insert_with(Clients::default);
        let client = match clients.get(&key) {
            Some(client) => client.clone(),
            None => {
                let options: Options = serde_json::from_value(call.options).map_err(invalid)?;
                let tls = match &options.tls {
                    None => None,
                    Some(own) => {
                        let config =
                            crate::tls::client_config_for(&self.tls, own, &self.base_dir, vec![])?;
                        Some(Arc::new(config))
                    }
                };
                let client = Arc::new(Client {
                    network: self.network.clone(),
                    tls,
                    user,
                    idle: Mutex::default(),
                    limit: tokio::sync::Semaphore::new(options.pool_size.clamp(1, 1000)),
                    slots: Mutex::default(),
                    options,
                });
                clients.insert(key, client.clone());
                client
            }
        };
        Ok(Box::pin(async move {
            let started = Instant::now();
            let result = client.run(&call.args).await;
            let status = i64::from(result.is_err());
            let mut event = match result {
                Ok(value) => SessionEvent::new("reply", Payload::Json(value)),
                Err(Failure::Refused(e)) => SessionEvent::new("refused", Payload::Text(e)),
                Err(Failure::Broken { message, .. }) => {
                    SessionEvent::new("broken", Payload::Text(message))
                }
            };
            event.status = Some(status);
            let event = event
                .sample("redis_reqs", 1.0)
                .sample("redis_req_duration", ms_since(started));
            io.events.send(event.last()).await;
        }))
    }
}

enum Failure {
    /// The server says no.
    Refused(String),
    /// The connection is of no use any more.
    Broken { message: String, unused: bool },
}

impl From<String> for Failure {
    fn from(message: String) -> Failure {
        Failure::Broken {
            message,
            unused: true,
        }
    }
}

impl From<Failure> for String {
    fn from(failure: Failure) -> String {
        match failure {
            Failure::Refused(message) | Failure::Broken { message, .. } => message,
        }
    }
}

impl Client {
    async fn run(&self, args: &[String]) -> Result<Value, Failure> {
        let _turn = self.limit.acquire().await.map_err(|e| e.to_string())?;
        if self.options.cluster {
            return self.run_in_cluster(args).await;
        }
        let nodes = match &self.options.master_name {
            Some(name) => vec![self.ask_sentinels(name).await?],
            None => self.options.nodes.clone(),
        };
        let mut failure = "there is no server to connect to".to_string();
        for node in &nodes {
            match self.run_on(node, args, &[]).await {
                Ok(value) => return Ok(value),
                Err(Failure::Broken {
                    message,
                    unused: true,
                }) => failure = message,
                Err(e) => return Err(e),
            }
        }
        Err(failure.into())
    }

    /// Run a command on a node, after others that prepare the connection for it.
    async fn run_on(&self, node: &str, args: &[String], before: &[&str]) -> Result<Value, Failure> {
        loop {
            let idle = self.idle.lock().ok();
            let idle = idle.and_then(|mut idle| idle.get_mut(node).and_then(Vec::pop));
            let reused = idle.is_some();
            let mut connection = match idle {
                Some(connection) => connection,
                None => {
                    let opening = self.open(node);
                    let limit = milliseconds(self.options.dial_timeout_ms);
                    let opened = tokio::time::timeout(limit, opening).await;
                    let opened = opened.unwrap_or_else(|_| {
                        Err(format!("connecting to {node} timed out after {limit:?}").into())
                    });
                    opened?
                }
            };
            for command in before {
                self.exchange(&mut connection, &[command.to_string()])
                    .await?;
            }
            let result = self.exchange(&mut connection, args).await;
            match &result {
                // The server closed the connection while it was idle.
                Err(Failure::Broken { unused: true, .. }) if reused => continue,
                Err(Failure::Broken { .. }) => {}
                _ => {
                    if let Ok(mut idle) = self.idle.lock() {
                        idle.entry(node.to_string()).or_default().push(connection);
                    }
                }
            }
            return result;
        }
    }

    async fn open(&self, node: &str) -> Result<Connection, Failure> {
        let options = &self.options;
        let login = (options.username.as_deref(), options.password.as_deref());
        let mut connection = self.dial(node, login).await?;
        let mut ask = async |args: &[&str]| {
            let args: Vec<_> = args.iter().map(ToString::to_string).collect();
            self.exchange(&mut connection, &args).await
        };
        if options.database > 0 {
            ask(&["SELECT", &options.database.to_string()]).await?;
        }
        if let Some(name) = &options.client_name {
            ask(&["CLIENT", "SETNAME", name]).await?;
        }
        if options.read_only {
            ask(&["READONLY"]).await?;
        }
        Ok(connection)
    }

    /// Connect and log in.
    async fn dial(
        &self,
        node: &str,
        (username, password): (Option<&str>, Option<&str>),
    ) -> Result<Connection, Failure> {
        let url = Url::parse(&format!("http://{node}"));
        let url = url.map_err(|e| format!("`{node}` is not a host and a port: {e}"))?;
        let mut timings = Default::default();
        let (tcp, _) = self.network.dial(&url, self.user, &mut timings).await?;
        let stream: Box<dyn IoStream> = match &self.tls {
            None => Box::new(tcp),
            Some(config) => {
                let name = crate::tls::server_name(None, &url).map_err(|e| e.to_string())?;
                let connector = tokio_rustls::TlsConnector::from(config.clone());
                let stream = connector.connect(name, tcp).await;
                Box::new(stream.map_err(|e| format!("tls handshake with {node} failed: {e}"))?)
            }
        };
        let mut connection = Connection(BufReader::new(stream));
        if let Some(password) = password.filter(|password| !password.is_empty()) {
            let login = username.filter(|name| !name.is_empty()).into_iter();
            let login = ["AUTH"].into_iter().chain(login).chain([password]);
            let login: Vec<_> = login.map(String::from).collect();
            self.exchange(&mut connection, &login).await?;
        }
        Ok(connection)
    }

    /// Send a command and wait for the answer.
    async fn exchange(
        &self,
        connection: &mut Connection,
        args: &[String],
    ) -> Result<Value, Failure> {
        let broken = |message: String, unused: bool| Failure::Broken { message, unused };
        let mut request = format!("*{}\r\n", args.len());
        for arg in args {
            request.push_str(&format!("${}\r\n{arg}\r\n", arg.len()));
        }
        let limit = milliseconds(self.options.write_timeout_ms);
        let sent = async {
            connection.0.write_all(request.as_bytes()).await?;
            connection.0.flush().await
        };
        match tokio::time::timeout(limit, sent).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(broken(format!("sending failed: {e}"), true)),
            Err(_) => return Err(broken(format!("sending timed out after {limit:?}"), false)),
        }
        let limit = milliseconds(self.options.read_timeout_ms);
        match tokio::time::timeout(limit, connection.answer()).await {
            Ok(answer) => answer,
            Err(_) => Err(broken(format!("no answer within {limit:?}"), false)),
        }
    }

    async fn ask_sentinels(&self, name: &str) -> Result<String, String> {
        let options = &self.options;
        let username = options.sentinel_username.as_deref();
        let login = (username, options.sentinel_password.as_deref());
        let command = ["SENTINEL", "get-master-addr-by-name", name].map(String::from);
        let mut failure = "there is no sentinel to ask".to_string();
        for node in &options.nodes {
            let asking = async {
                let mut connection = self.dial(node, login).await?;
                self.exchange(&mut connection, &command).await
            };
            let limit = milliseconds(options.dial_timeout_ms);
            let answer = tokio::time::timeout(limit, asking).await;
            let late = |_| Err(format!("{node} did not answer within {limit:?}").into());
            match answer.unwrap_or_else(late) {
                Ok(address) => match (address[0].as_str(), address[1].as_str()) {
                    (Some(host), Some(port)) => return Ok(host_and_port(host, port)),
                    _ => failure = format!("{node} does not know a master `{name}`"),
                },
                Err(e) => failure = e.into(),
            }
        }
        Err(failure)
    }

    async fn run_in_cluster(&self, args: &[String]) -> Result<Value, Failure> {
        let command = args.first().map(|name| name.to_ascii_uppercase());
        let command = command.unwrap_or_default();
        let slot = args.get(1).map(|key| slot_of(key));
        let known = self.slots.lock().map_err(|e| e.to_string())?.clone();
        let mut slots = match known.is_empty() {
            true => self.learn_slots().await?,
            false => known,
        };
        let mut target = None;
        let mut asking = false;
        for _ in 0..=self.options.max_redirects {
            let node = match target.take() {
                Some(node) => node,
                None => {
                    let owner = slots
                        .iter()
                        .find(|s| slot.is_none_or(|slot| (s.first..=s.last).contains(&slot)));
                    let nodes = owner.map(|s| s.nodes.as_slice()).unwrap_or_default();
                    let any = self.options.read_only && READS.contains(&command.as_str());
                    let turn = if any {
                        rand::random_range(0..nodes.len().max(1))
                    } else {
                        0
                    };
                    let node = nodes.get(turn);
                    let node = node.ok_or("no cluster node has this key's slot".to_string());
                    node?.clone()
                }
            };
            let before: &[&str] = if asking { &["ASKING"] } else { &[] };
            match self.run_on(&node, args, before).await {
                Ok(value) => return Ok(value),
                Err(Failure::Refused(message)) => {
                    let mut words = message.split(' ');
                    let kind = words.next().unwrap_or_default();
                    let address = words.nth(1).map(|address| match address.strip_prefix(':') {
                        // The same host.
                        Some(port) => {
                            let host = node.rsplit_once(':').map_or("", |(host, _)| host);
                            format!("{host}:{port}")
                        }
                        None => address.to_string(),
                    });
                    match (kind, address) {
                        ("MOVED", Some(address)) => {
                            target = Some(address);
                            asking = false;
                            slots = self.learn_slots().await.unwrap_or(slots);
                        }
                        ("ASK", Some(address)) => {
                            target = Some(address);
                            asking = true;
                        }
                        _ => return Err(Failure::Refused(message)),
                    }
                }
                Err(Failure::Broken { message, unused }) => {
                    // Its slots may have gone to another node.
                    if let Ok(mut slots) = self.slots.lock() {
                        slots.clear();
                    }
                    if !unused {
                        return Err(Failure::Broken { message, unused });
                    }
                    slots = self.learn_slots().await.map_err(|_| message)?;
                }
            }
        }
        let most = self.options.max_redirects;
        Err(format!("the cluster redirected the command more than {most} times").into())
    }

    async fn learn_slots(&self) -> Result<Vec<Slots>, String> {
        let command = ["CLUSTER", "SLOTS"].map(String::from);
        let mut failure = "there is no cluster node to ask".to_string();
        for node in &self.options.nodes {
            match self.run_on(node, &command, &[]).await {
                Ok(table) => {
                    let host = node.rsplit_once(':').map_or("", |(host, _)| host);
                    let slots = read_slots(&table, host);
                    if slots.is_empty() {
                        failure = format!("{node} knows no slots: is the cluster set up?");
                        continue;
                    }
                    *self.slots.lock().map_err(|e| e.to_string())? = slots.clone();
                    return Ok(slots);
                }
                Err(e) => failure = e.into(),
            }
        }
        Err(failure)
    }
}

/// Commands that replicas can answer.
const READS: [&str; 16] = [
    "EXISTS",
    "GET",
    "HGET",
    "HGETALL",
    "HKEYS",
    "HLEN",
    "HVALS",
    "LINDEX",
    "LLEN",
    "LRANGE",
    "MGET",
    "SCARD",
    "SISMEMBER",
    "SMEMBERS",
    "SRANDMEMBER",
    "TTL",
];

fn milliseconds(ms: f64) -> Duration {
    // 0 and less: no limit.
    let ms = if ms > 0.0 { ms } else { f64::from(u32::MAX) };
    Duration::from_secs_f64(ms.min(f64::from(u32::MAX)) / 1000.0)
}

fn host_and_port(host: &str, port: &str) -> String {
    match host.contains(':') {
        true => format!("[{host}]:{port}"),
        false => format!("{host}:{port}"),
    }
}

/// The answer to `CLUSTER SLOTS`. Nodes without a name are at `asked`.
fn read_slots(table: &Value, asked: &str) -> Vec<Slots> {
    let row = |row: &Value| {
        let slot = |i: usize| row[i].as_u64().and_then(|slot| u16::try_from(slot).ok());
        let nodes = row.as_array()?.iter().skip(2).filter_map(|node| {
            let port = node[1].as_u64()?.to_string();
            let host = node[0]
                .as_str()
                .filter(|host| !host.is_empty() && *host != "?");
            Some(match host {
                Some(host) => host_and_port(host, &port),
                None => format!("{asked}:{port}"),
            })
        });
        let nodes: Vec<_> = nodes.collect();
        Some(Slots {
            first: slot(0)?,
            last: slot(1)?,
            nodes: (!nodes.is_empty()).then_some(nodes)?,
        })
    };
    let rows = table.as_array().into_iter().flatten();
    rows.filter_map(row).collect()
}

/// The slot of a key, or of its part in braces: CRC-16/XMODEM.
fn slot_of(key: &str) -> u16 {
    let tag = key
        .split_once('{')
        .and_then(|(_, rest)| rest.split_once('}'));
    let key = tag
        .map(|(tag, _)| tag)
        .filter(|tag| !tag.is_empty())
        .unwrap_or(key);
    let mut crc = 0u16;
    for byte in key.bytes() {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x8000 == 0 { 0 } else { 0x1021 };
        }
    }
    crc % 16384
}

struct Connection(BufReader<Box<dyn IoStream>>);

/// The most that an answer may hold, and how deep its lists may go.
const LONGEST: usize = 512 << 20;
const DEEPEST: usize = 32;

impl Connection {
    async fn answer(&mut self) -> Result<Value, Failure> {
        // Nothing came at all: the command may have come too late.
        let first = self.0.fill_buf().await.map(<[u8]>::is_empty);
        if !matches!(first, Ok(false)) {
            return Err(Failure::Broken {
                message: "the server closed the connection".to_string(),
                unused: true,
            });
        }
        let read = self.value(0).await;
        let read = read.map_err(|message| Failure::Broken {
            message,
            unused: false,
        })?;
        read.map_err(Failure::Refused)
    }

    /// One value: `Ok(Err)` is an error that the server reports.
    fn value(&mut self, depth: usize) -> BoxFuture<'_, Result<Result<Value, String>, String>> {
        Box::pin(async move {
            let mut line = Vec::new();
            // Short but for errors.
            let mut short = (&mut self.0).take(64 << 10);
            let read = short.read_until(b'\n', &mut line).await;
            read.map_err(|e| format!("reading failed: {e}"))?;
            let line = line
                .strip_suffix(b"\r\n")
                .ok_or("the answer is cut short")?;
            let line = String::from_utf8_lossy(line);
            let (kind, rest) = line.split_at_checked(1).ok_or("the answer is empty")?;
            let length = || match rest.parse::<i64>() {
                Ok(-1) => Ok(None),
                Ok(length) if (0..=LONGEST as i64).contains(&length) => Ok(Some(length as usize)),
                _ => Err(format!("`{line}` is not a length")),
            };
            Ok(Ok(match kind {
                "+" => rest.into(),
                "-" => return Ok(Err(rest.to_string())),
                ":" => json!(rest.parse::<i64>().map_err(|e| format!("`{rest}`: {e}"))?),
                "$" => match length()? {
                    None => Value::Null,
                    Some(length) => {
                        let mut text = Vec::new();
                        let mut body = (&mut self.0).take(length as u64 + 2);
                        let read = body.read_to_end(&mut text).await;
                        read.map_err(|e| format!("reading failed: {e}"))?;
                        if text.len() != length + 2 {
                            return Err("the answer is cut short".to_string());
                        }
                        text.truncate(length);
                        String::from_utf8_lossy(&text).into_owned().into()
                    }
                },
                "*" => match length()? {
                    None => Value::Null,
                    Some(_) if depth == DEEPEST => {
                        return Err("the answer has too many lists in lists".to_string())
                    }
                    Some(length) => {
                        let mut items = Vec::new();
                        for _ in 0..length {
                            // An error in a list, as in a script's result.
                            items.push(self.value(depth + 1).await?.unwrap_or_else(Value::from));
                        }
                        items.into()
                    }
                },
                _ => return Err(format!("`{line}` is not an answer of Redis")),
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read(bytes: &'static [u8]) -> Result<Value, String> {
        let (mut server, client) = tokio::io::duplex(1 << 16);
        server.write_all(bytes).await.expect("write");
        drop(server);
        let mut connection = Connection(BufReader::new(Box::new(client)));
        connection.answer().await.map_err(String::from)
    }

    #[tokio::test]
    async fn answers() {
        for (bytes, value) in [
            (&b"+OK\r\n"[..], json!("OK")),
            (b":-5\r\n", json!(-5)),
            (b"$4\r\na\r\nb\r\n", json!("a\r\nb")),
            (b"$-1\r\n", json!(null)),
            (
                b"*3\r\n:1\r\n*1\r\n$1\r\nx\r\n$-1\r\n",
                json!([1, ["x"], null]),
            ),
        ] {
            assert_eq!(read(bytes).await, Ok(value));
        }
        for (bytes, error) in [
            (&b"-ERR no\r\n"[..], "ERR no"),
            (b"", "closed the connection"),
            (b"$5\r\nab", "cut short"),
            (b"$99999999999\r\n", "is not a length"),
            (b"HTTP/1.1 400\r\n", "is not an answer of Redis"),
        ] {
            let message = read(bytes).await.expect_err(error);
            assert!(message.contains(error), "{message}");
        }
        let deep: &'static [u8] = Box::leak(b"*1\r\n".repeat(100).into_boxed_slice());
        assert!(read(deep).await.is_err());
    }

    #[test]
    fn slots() {
        // From the cluster specification.
        assert_eq!(slot_of("123456789"), 0x31C3);
        assert_eq!(slot_of("{user1000}.following"), slot_of("user1000"));
        assert_ne!(slot_of("foo{}{bar}"), slot_of("bar"));
        let table = json!([
            [0, 99, ["10.0.0.1", 1, "id"], ["", 2, "id"]],
            [100, 16383, ["::1", 3]]
        ]);
        let slots = read_slots(&table, "asked");
        assert_eq!(slots[0].nodes, ["10.0.0.1:1", "asked:2"]);
        assert_eq!(
            (slots[1].first, slots[1].nodes[0].as_str()),
            (100, "[::1]:3")
        );
    }
}
