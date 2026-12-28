//! The proxy between real clients and servers.

use std::time::{Duration, Instant};

use loadr_config::{Dur, ServerFaults};
use loadr_kube::proxy::{Proxy, Route};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

struct Running {
    address: String,
    stop: CancellationToken,
    counts: JoinHandle<(u64, u64)>,
}

impl Running {
    async fn to(upstream: &str, faults: ServerFaults, lasts: Option<Duration>) -> Self {
        let listen = "127.0.0.1:0".parse().expect("address");
        let upstream = upstream.to_string();
        let proxy = Proxy::bind(vec![Route { listen, upstream }], faults, lasts).await;
        let proxy = proxy.expect("bind");
        let address = proxy.addresses()[0].to_string();
        let stop = CancellationToken::new();
        let counts = tokio::spawn(proxy.serve(stop.clone()));
        Running {
            address,
            stop,
            counts,
        }
    }

    async fn end(self) -> (u64, u64) {
        self.stop.cancel();
        self.counts.await.expect("counts")
    }
}

/// Answers each request on a connection with its first line.
async fn http_server() -> String {
    let server = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = server.local_addr().expect("address").to_string();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = server.accept().await {
            tokio::spawn(async move {
                let mut buffer = [0; 4096];
                while let Ok(length @ 1..) = tcp.read(&mut buffer).await {
                    let request = String::from_utf8_lossy(&buffer[..length]).into_owned();
                    let line = request.lines().next().unwrap_or_default();
                    let answer = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{line}",
                        line.len()
                    );
                    let _ = tcp.write_all(answer.as_bytes()).await;
                }
            });
        }
    });
    address
}

/// The status, or 0 if the connection was closed, and the text of the answer.
async fn get(address: &str, path: &str) -> (u16, String) {
    let mut tcp = TcpStream::connect(address).await.expect("connect");
    let request = format!("GET {path} HTTP/1.1\r\nhost: shop\r\nconnection: close\r\n\r\n");
    tcp.write_all(request.as_bytes()).await.expect("send");
    let mut answer = String::new();
    let _ = tcp.read_to_string(&mut answer).await;
    let status = answer.split(' ').nth(1).and_then(|code| code.parse().ok());
    (status.unwrap_or(0), answer)
}

fn delay(ms: u64) -> Option<Dur> {
    Some(Dur::from_millis(ms))
}

#[tokio::test]
async fn http_is_delayed_and_fails_where_it_should() {
    let server = http_server().await;
    let faults = ServerFaults {
        delay: delay(500),
        error_rate: 1.0,
        status: 418,
        paths: vec!["/pay".to_string()],
        ..Default::default()
    };
    let proxy = Running::to(&server, faults, None).await;
    let start = Instant::now();
    let (status, text) = get(&proxy.address, "/pay/now?x=1").await;
    assert_eq!(status, 418, "{text}");
    assert!(start.elapsed() >= Duration::from_millis(500));
    let start = Instant::now();
    let (status, text) = get(&proxy.address, "/list?x=1").await;
    assert!(
        status == 200 && text.ends_with("GET /list?x=1 HTTP/1.1"),
        "{text}"
    );
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(proxy.end().await, (1, 2));
}

#[tokio::test]
async fn some_connections_are_dropped() {
    let server = http_server().await;
    let faults = ServerFaults {
        drop_rate: 0.5,
        ..Default::default()
    };
    let proxy = Running::to(&server, faults, None).await;
    let mut dropped = 0;
    for _ in 0..200 {
        match get(&proxy.address, "/").await {
            (0, _) => dropped += 1,
            (status, text) => assert_eq!(status, 200, "{text}"),
        }
    }
    assert!((60..140).contains(&dropped), "{dropped}");
    assert_eq!(proxy.end().await, (dropped, 200));
}

#[tokio::test]
async fn faults_end_when_time_is_up() {
    let server = http_server().await;
    let faults = ServerFaults {
        drop_rate: 1.0,
        ..Default::default()
    };
    let proxy = Running::to(&server, faults, Some(Duration::from_secs(2))).await;
    assert_eq!(get(&proxy.address, "/").await.0, 0);
    tokio::time::sleep(Duration::from_secs(2)).await;
    for _ in 0..20 {
        assert_eq!(get(&proxy.address, "/").await.0, 200);
    }
    assert_eq!(proxy.end().await, (1, 21));
}

#[tokio::test]
async fn what_is_not_http_is_delayed_once_per_answer() {
    // Speaks first, as MySQL does, and then sends each line back in two pieces.
    let server = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = server.local_addr().expect("address").to_string();
    tokio::spawn(async move {
        let (mut tcp, _) = server.accept().await.expect("accept");
        tcp.write_all(b"hello\n").await.expect("send");
        let mut buffer = [0; 64];
        while let Ok(length @ 1..) = tcp.read(&mut buffer).await {
            let (one, two) = buffer[..length].split_at(length / 2);
            tcp.write_all(one).await.expect("send");
            tokio::time::sleep(Duration::from_millis(20)).await;
            tcp.write_all(two).await.expect("send");
        }
    });
    let faults = ServerFaults {
        delay: delay(200),
        ..Default::default()
    };
    let proxy = Running::to(&address, faults, None).await;
    let mut tcp = TcpStream::connect(&proxy.address).await.expect("connect");
    let mut hello = [0; 6];
    tcp.read_exact(&mut hello).await.expect("a greeting");
    assert_eq!(&hello, b"hello\n");
    let start = Instant::now();
    tcp.write_all(b"SELECT 1").await.expect("send");
    let mut echo = [0; 8];
    tcp.read_exact(&mut echo).await.expect("an answer");
    assert_eq!(&echo, b"SELECT 1");
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(200), "{took:?}");
    assert!(
        took < Duration::from_millis(390),
        "once, not twice: {took:?}"
    );
    assert_eq!(proxy.end().await, (1, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_and_websockets_pass_or_fail_in_their_own_way() {
    use loadr_testserver::{GrpcEchoServer, WsEchoServer};
    let grpc = GrpcEchoServer::spawn().await.expect("grpc");
    let upstream = grpc.url().replace("http://", "");
    // One call by hand: an EchoRequest without fields.
    let call = |address: String| async move {
        let tcp = TcpStream::connect(&address).await.expect("connect");
        let io = hyper_util::rt::TokioIo::new(tcp);
        let executor = hyper_util::rt::TokioExecutor::new();
        let shake = hyper::client::conn::http2::handshake(executor, io).await;
        let (mut sender, connection) = shake.expect("handshake");
        tokio::spawn(connection);
        let body = http_body_util::Full::new(bytes::Bytes::from_static(&[0; 5]));
        let request = hyper::Request::post(format!("http://{address}/loadr.test.Echo/UnaryEcho"))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(body);
        let answer = sender.send_request(request.expect("request")).await;
        let answer = answer.expect("answer");
        let early = answer.headers().get("grpc-status").cloned();
        let body = http_body_util::BodyExt::collect(answer.into_body()).await;
        let trailers = body.expect("body").trailers().cloned().unwrap_or_default();
        let status = early.or_else(|| trailers.get("grpc-status").cloned());
        status.map(|status| String::from_utf8_lossy(status.as_bytes()).into_owned())
    };
    let direct = call(upstream.clone()).await;
    let calm = ServerFaults {
        delay: delay(1),
        ..Default::default()
    };
    let through = Running::to(&upstream, calm.clone(), None).await;
    assert_eq!(call(through.address.clone()).await, direct);
    let errors = ServerFaults {
        error_rate: 1.0,
        ..Default::default()
    };
    let failing = Running::to(&upstream, errors, None).await;
    assert_eq!(call(failing.address.clone()).await.as_deref(), Some("14"));

    let ws = WsEchoServer::spawn().await.expect("ws");
    let upstream = ws.url().replace("ws://", "");
    let proxy = Running::to(upstream.trim_end_matches('/'), calm, None).await;
    let mut tcp = TcpStream::connect(&proxy.address).await.expect("connect");
    let hello = "GET / HTTP/1.1\r\nhost: x\r\nconnection: Upgrade\r\nupgrade: websocket\r\n\
        sec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
    tcp.write_all(hello.as_bytes()).await.expect("send");
    let mut buffer = [0; 1024];
    let length = tcp.read(&mut buffer).await.expect("an answer");
    assert!(buffer[..length].starts_with(b"HTTP/1.1 101"));
    // "hi" with a mask of zeros, and without one on its way back.
    tcp.write_all(&[0x81, 0x82, 0, 0, 0, 0, b'h', b'i'])
        .await
        .expect("send");
    let mut echo = [0; 4];
    tcp.read_exact(&mut echo).await.expect("an echo");
    assert_eq!(&echo, &[0x81, 2, b'h', b'i']);
}

#[tokio::test]
async fn a_server_that_is_not_there_is_a_bad_gateway() {
    let closed = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = closed.local_addr().expect("address").to_string();
    drop(closed);
    let faults = ServerFaults {
        delay: delay(1),
        ..Default::default()
    };
    let proxy = Running::to(&address, faults, None).await;
    assert_eq!(get(&proxy.address, "/").await.0, 502);
}
