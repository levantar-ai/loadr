//! A proxy that delays, fails and drops some of what goes through it, and leaves the
//! rest alone. It tells HTTP/1.1, HTTP/2 and gRPC from other protocols by itself.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper::header::{HeaderValue, CONTENT_TYPE, UPGRADE};
use hyper::{Request, Response, StatusCode, Version};
use hyper_util::rt::{TokioExecutor, TokioIo};
use loadr_config::ServerFaults;
use rand::RngExt as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

/// How long a client may be silent before it counts as one that waits for the server to
/// speak first, as those of MySQL do.
const SILENCE: Duration = Duration::from_millis(200);

pub struct Route {
    pub listen: SocketAddr,
    /// `HOST:PORT`.
    pub upstream: String,
}

/// The faults as arguments of `loadr chaos proxy`.
pub fn arguments(faults: &ServerFaults) -> Vec<String> {
    let mut args = Vec::new();
    args.extend(faults.delay.map(|delay| format!("--delay={delay}")));
    args.extend(faults.jitter.map(|jitter| format!("--jitter={jitter}")));
    if faults.error_rate > 0.0 {
        args.push(format!("--error-rate={}", faults.error_rate));
        args.push(format!("--status={}", faults.status));
    }
    if faults.drop_rate > 0.0 {
        args.push(format!("--drop-rate={}", faults.drop_rate));
    }
    args.extend(faults.paths.iter().map(|path| format!("--path={path}")));
    args
}

struct Shared {
    faults: ServerFaults,
    /// After this, everything passes.
    ends: Option<Instant>,
    seen: AtomicU64,
    hit: AtomicU64,
}

/// What happens to one request or connection.
struct Fate {
    delay: Duration,
    drop: bool,
    fail: bool,
}

impl Shared {
    fn fate(&self, path: Option<&str>) -> Fate {
        let faults = &self.faults;
        let over = self.ends.is_some_and(|ends| Instant::now() >= ends);
        let elsewhere = path.is_some_and(|path| {
            !faults.paths.is_empty() && !faults.paths.iter().any(|start| path.starts_with(start))
        });
        if over || elsewhere {
            return Fate {
                delay: Duration::ZERO,
                drop: false,
                fail: false,
            };
        }
        let mut rng = rand::rng();
        let jitter = faults
            .jitter
            .map_or(0.0, |jitter| jitter.as_duration().as_secs_f64());
        let delay = faults
            .delay
            .map_or(0.0, |delay| delay.as_duration().as_secs_f64())
            + rng.random_range(-1.0..=1.0) * jitter;
        Fate {
            delay: Duration::from_secs_f64(delay.max(0.0)),
            drop: rng.random_range(0.0..1.0) < faults.drop_rate,
            fail: rng.random_range(0.0..1.0) < faults.error_rate,
        }
    }

    fn count(&self, fate: &Fate) {
        self.seen.fetch_add(1, Relaxed);
        if fate.drop || fate.fail || !fate.delay.is_zero() {
            self.hit.fetch_add(1, Relaxed);
        }
    }
}

pub struct Proxy {
    listeners: Vec<(TcpListener, Arc<str>)>,
    shared: Arc<Shared>,
}

impl Proxy {
    /// `lasts`: how long there are faults, from now on.
    pub async fn bind(
        routes: Vec<Route>,
        faults: ServerFaults,
        lasts: Option<Duration>,
    ) -> std::io::Result<Self> {
        let mut listeners = Vec::new();
        for Route { listen, upstream } in routes {
            let listener = TcpListener::bind(listen).await;
            let listener = listener.map_err(|e| {
                std::io::Error::new(e.kind(), format!("cannot listen on {listen}: {e}"))
            })?;
            listeners.push((listener, upstream.into()));
        }
        let shared = Arc::new(Shared {
            faults,
            ends: lasts.map(|lasts| Instant::now() + lasts),
            seen: AtomicU64::new(0),
            hit: AtomicU64::new(0),
        });
        Ok(Proxy { listeners, shared })
    }

    pub fn addresses(&self) -> Vec<SocketAddr> {
        let addresses = self
            .listeners
            .iter()
            .map(|(listener, _)| listener.local_addr());
        addresses.flatten().collect()
    }

    /// Serve until `stop`. Returns how many requests (or connections, where it is not
    /// HTTP) it changed, and how many there were.
    pub async fn serve(self, stop: CancellationToken) -> (u64, u64) {
        let mut tasks = tokio::task::JoinSet::new();
        for (listener, upstream) in self.listeners {
            let shared = self.shared.clone();
            tasks.spawn(async move {
                // Ends with this task, and so do the connections.
                let mut connections = tokio::task::JoinSet::new();
                loop {
                    let Ok((tcp, _)) = listener.accept().await else {
                        // Such as too many open files.
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    while connections.try_join_next().is_some() {}
                    connections.spawn(connection(tcp, upstream.clone(), shared.clone()));
                }
            });
        }
        stop.cancelled().await;
        tasks.shutdown().await;
        (
            self.shared.hit.load(Relaxed),
            self.shared.seen.load(Relaxed),
        )
    }
}

fn is_http(start: &[u8]) -> bool {
    let methods = [
        "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "QUERY", "TRACE",
    ];
    start.starts_with(b"PRI * HTTP/2")
        || methods.iter().any(|method| {
            let rest = start.strip_prefix(method.as_bytes());
            rest.is_some_and(|rest| rest.starts_with(b" "))
        })
}

async fn connection(tcp: TcpStream, upstream: Arc<str>, shared: Arc<Shared>) {
    let _ = tcp.set_nodelay(true);
    let mut start = [0; 24];
    match tokio::time::timeout(SILENCE, tcp.peek(&mut start)).await {
        // Such as a health check.
        Ok(Ok(0) | Err(_)) => {}
        Ok(Ok(length)) if is_http(&start[..length]) => {
            let link = Arc::new(Link {
                upstream,
                sender: Default::default(),
            });
            let service = hyper::service::service_fn(move |request| {
                answer(request, link.clone(), shared.clone())
            });
            let server = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
            let served = server.serve_connection_with_upgrades(TokioIo::new(tcp), service);
            let _ = served.await;
        }
        _ => {
            let _ = tunnel(tcp, &upstream, &shared).await;
        }
    }
}

/// Bytes both ways. The delay comes before each answer, not before each piece of it.
async fn tunnel(client: TcpStream, upstream: &str, shared: &Shared) -> std::io::Result<()> {
    let fate = shared.fate(None);
    shared.count(&fate);
    if fate.drop || fate.fail {
        return Ok(());
    }
    let server = TcpStream::connect(upstream).await?;
    server.set_nodelay(true)?;
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let asked = AtomicBool::new(true);
    let up = async {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let length = from_client.read(&mut buffer).await?;
            if length == 0 {
                return to_server.shutdown().await;
            }
            asked.store(true, Relaxed);
            to_server.write_all(&buffer[..length]).await?;
        }
    };
    let down = async {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let length = from_server.read(&mut buffer).await?;
            if length == 0 {
                return to_client.shutdown().await;
            }
            if asked.swap(false, Relaxed) {
                tokio::time::sleep(shared.fate(None).delay).await;
            }
            to_client.write_all(&buffer[..length]).await?;
        }
    };
    tokio::try_join!(up, down).map(|_| ())
}

enum Sender {
    One(http1::SendRequest<Incoming>),
    Two(http2::SendRequest<Incoming>),
}

/// The connection to the server that belongs to one of a client.
struct Link {
    upstream: Arc<str>,
    sender: tokio::sync::Mutex<Option<Sender>>,
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

impl Link {
    async fn open(&self, version: Version) -> Result<Sender, Failure> {
        let tcp = TcpStream::connect(&*self.upstream).await?;
        tcp.set_nodelay(true)?;
        let io = TokioIo::new(tcp);
        if version == Version::HTTP_2 {
            let (sender, connection) = http2::handshake(TokioExecutor::new(), io).await?;
            tokio::spawn(connection);
            return Ok(Sender::Two(sender));
        }
        let (sender, connection) = http1::handshake(io).await?;
        tokio::spawn(connection.with_upgrades());
        Ok(Sender::One(sender))
    }

    async fn send(&self, mut request: Request<Incoming>) -> Result<Response<Incoming>, Failure> {
        let mut sender = self.sender.lock().await;
        // The server may have closed it since the last request.
        let open = match sender.as_mut() {
            Some(Sender::One(sender)) => sender.ready().await.is_ok(),
            Some(Sender::Two(sender)) => sender.ready().await.is_ok(),
            None => false,
        };
        if !open {
            *sender = Some(self.open(request.version()).await?);
        }
        match sender.as_mut() {
            Some(Sender::One(sender)) => {
                let path = request.uri().path_and_query().map(|path| path.as_str());
                *request.uri_mut() = path.unwrap_or("/").parse()?;
                Ok(sender.send_request(request).await?)
            }
            Some(Sender::Two(one)) => {
                let mut one = one.clone();
                // Others go over the same connection meanwhile.
                drop(sender);
                Ok(one.send_request(request).await?)
            }
            None => Err("no connection".into()),
        }
    }
}

type Answer = Response<BoxBody<Bytes, hyper::Error>>;

/// An error closes the connection or, with HTTP/2, resets the stream.
async fn answer(
    mut request: Request<Incoming>,
    link: Arc<Link>,
    shared: Arc<Shared>,
) -> Result<Answer, Failure> {
    let fate = shared.fate(Some(request.uri().path()));
    shared.count(&fate);
    tokio::time::sleep(fate.delay).await;
    if fate.drop {
        return Err("dropped".into());
    }
    if fate.fail {
        return Ok(injected(&request, shared.faults.status));
    }
    let client = request
        .headers()
        .contains_key(UPGRADE)
        .then(|| hyper::upgrade::on(&mut request));
    let mut response = match link.send(request).await {
        Ok(response) => response,
        Err(e) => {
            let text = format!("loadr's proxy cannot reach {}: {e}\n", link.upstream);
            return Ok(plain(StatusCode::BAD_GATEWAY, text));
        }
    };
    if let (Some(client), StatusCode::SWITCHING_PROTOCOLS) = (client, response.status()) {
        let server = hyper::upgrade::on(&mut response);
        tokio::spawn(async move {
            if let (Ok(client), Ok(server)) = tokio::join!(client, server) {
                let (mut client, mut server) = (TokioIo::new(client), TokioIo::new(server));
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            }
        });
    }
    Ok(response.map(|body| body.boxed()))
}

fn plain(status: StatusCode, text: String) -> Answer {
    let body = Full::new(Bytes::from(text)).map_err(|never| match never {});
    let mut response = Response::new(body.boxed());
    *response.status_mut() = status;
    response
}

fn injected(request: &Request<Incoming>, status: u16) -> Answer {
    let kind = request.headers().get(CONTENT_TYPE);
    if !kind.is_some_and(|kind| kind.as_bytes().starts_with(b"application/grpc")) {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
        return plain(status, "injected by loadr\n".to_string());
    }
    // gRPC has codes of its own, in headers of a "200 OK": UNAVAILABLE is 14.
    let mut response = plain(StatusCode::OK, String::new());
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/grpc"));
    headers.insert("grpc-status", HeaderValue::from_static("14"));
    headers.insert(
        "grpc-message",
        HeaderValue::from_static("injected by loadr"),
    );
    response
}
