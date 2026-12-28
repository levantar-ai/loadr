//! Whole tests in JavaScript (`tests/scripts/`) against in-repo servers. Their own
//! checks and thresholds decide, so a run that exits with 0 has passed.

use std::path::Path;
use std::process::{Command, Output};

/// Run `script` in `dir` with `args`; panics with its output unless it passes.
fn passes(script: &str, dir: &Path, args: &[&str]) -> Output {
    std::fs::write(dir.join("test.js"), script).expect("write script");
    let output = Command::new(env!("CARGO_BIN_EXE_loadr"))
        .current_dir(dir)
        .arg("run")
        .args(args)
        .arg("test.js")
        .output()
        .expect("run loadr");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // An iteration that throws only leaves its checks out.
    let threw = stdout.contains("exec function failed") || stderr.contains("exec function failed");
    assert!(
        output.status.success() && !threw,
        "stdout: {stdout}\nstderr: {stderr}"
    );
    output
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_script() {
    let server = loadr_testserver::WsEchoServer::spawn().await.expect("ws");
    let dir = tempfile::tempdir().expect("tmp");
    let script = include_str!("scripts/ws.js");
    // Logins and tokens in an address stay out of the metrics.
    let url = server.url().replace("ws://", "ws://ada:t0ken@");
    let url = format!("WS={}/?key=t0ken", url.trim_end_matches('/'));
    let args = ["--output", "json=metrics.json", "-e", &url];
    let output = passes(script, dir.path(), &args);
    let metrics = std::fs::read_to_string(dir.path().join("metrics.json")).expect("metrics");
    assert!(metrics.contains("ws_sessions") && !metrics.contains("t0ken"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("t0ken"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_script_with_files_and_with_reflection() {
    let server = loadr_testserver::GrpcEchoServer::spawn()
        .await
        .expect("grpc");
    let dir = tempfile::tempdir().expect("tmp");
    let proto = include_str!("../../../testsupport/loadr-testserver/proto/echo.proto");
    let script = include_str!("scripts/grpc.js");
    let address = format!("GRPC={}", server.url());
    std::fs::write(dir.path().join("echo.proto"), proto).expect("write proto");
    passes(script, dir.path(), &["-e", &address]);
    std::fs::remove_file(dir.path().join("echo.proto")).expect("remove proto");
    passes(script, dir.path(), &["-e", &address, "-e", "REFLECT=1"]);
}

/// Build the example plugin, as tests of the plugin crate do, and install it into `dir`.
fn install_echo_plugin(dir: &Path) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let programs = Path::new(env!("CARGO_BIN_EXE_loadr"))
        .parent()
        .expect("dir");
    let built = Command::new(env!("CARGO"))
        .args(["build", "-p", "loadr-plugin-example-native-protocol"])
        // Not always `target`: `cargo llvm-cov` has its own.
        .arg("--target-dir")
        .arg(programs.parent().expect("target dir"))
        .current_dir(&root)
        .status();
    assert!(built.expect("run cargo").success());
    let (before, after) = (std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let library = format!("{before}native_protocol{after}");
    let built = programs.join(&library);
    let dir = dir.join("echo-proto");
    std::fs::create_dir_all(&dir).expect("create");
    std::fs::copy(built, dir.join(&library)).expect("copy");
    let about = std::fs::read_to_string(root.join("plugins/examples/native-protocol/plugin.toml"));
    let about = about
        .expect("read")
        .replace("libnative_protocol.so", &library);
    std::fs::write(dir.join("plugin.toml"), about).expect("write");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn any_protocol_from_a_script() {
    let tcp = loadr_testserver::TcpEchoServer::spawn().await.expect("tcp");
    let dns = loadr_testserver::DnsTestServer::spawn().await.expect("dns");
    let dir = tempfile::tempdir().expect("tmp");
    install_echo_plugin(&dir.path().join("plugins"));
    let (tcp, dns) = (format!("TCP={}", tcp.addr), format!("DNS={}", dns.addr));
    let args = ["--plugins-dir=plugins", "-e", &tcp, "-e", &dns];
    passes(include_str!("scripts/request.js"), dir.path(), &args);
}

/// Scripts cannot reach this machine; a plugin of their own could.
#[test]
fn a_script_does_not_choose_native_code() {
    let dir = tempfile::tempdir().expect("tmp");
    let script = "export const options = { plugins: [{ name: 'x', path: './x.so' }] };
        export default function () {}";
    let (code, output) = run(script, dir.path(), &[]);
    assert_eq!(code, Some(104), "{output}");
    assert!(output.contains("--plugins-dir"), "{output}");
}

#[test]
fn assertions() {
    let dir = tempfile::tempdir().expect("tmp");
    let script = include_str!("scripts/expect.js");
    // Those that fail on purpose are caught in the script.
    let output = passes(script, dir.path(), &[]);
    let output = String::from_utf8_lossy(&output.stdout);
    assert!(output.contains("✓ with a name (1 / 1)"), "{output}");

    let (code, output) = run(script, dir.path(), &["-e", "FAIL=hard"]);
    assert_eq!(code, Some(110), "{output}");
    assert!(output.contains("expect(404).toBe(200)"), "{output}");
    assert!(output.contains("✗ the page exists (0 / 1)"), "{output}");
    assert!(!output.contains("not reached"), "{output}");

    let (code, output) = run(script, dir.path(), &["-e", "FAIL=soft"]);
    assert_eq!(code, Some(110), "{output}");
    assert!(output.contains("went on"), "{output}");
}

#[test]
fn library_script() {
    let root = tempfile::tempdir().expect("tmp");
    // Two levels below, so that the test can try to leave its own directory.
    let dir = root.path().join("a/b");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let outside = dir.join("../../Cargo.toml");
    std::fs::write(outside, "").expect("write");
    std::fs::write(dir.join("people.csv"), include_str!("scripts/people.csv")).expect("write");
    let script = include_str!("scripts/library.js").replace("library.js'", "test.js'");
    let output = passes(&script, &dir, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("✓ options (1 / 1)"), "{stdout}");

    // The test runs to its end, but does not pass.
    let failed = Command::new(env!("CARGO_BIN_EXE_loadr"))
        .current_dir(&dir)
        .args(["run", "-e", "FAIL=bad data", "test.js"])
        .output()
        .expect("run loadr");
    let stdout = String::from_utf8_lossy(&failed.stdout);
    assert_eq!(failed.status.code(), Some(110), "{stdout}");
    assert!(
        stdout.contains("run marked as failed by the script: bad data"),
        "{stdout}"
    );
    assert!(stdout.contains("✓ options (1 / 1)"), "{stdout}");
}

/// Run `script` with `args`: its exit code, and all that it printed.
fn run(script: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    std::fs::write(dir.join("test.js"), script).expect("write script");
    loadr(dir, &[&["run", "test.js"], args].concat())
}

fn loadr(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_loadr"));
    let output = command.current_dir(dir).args(args).output();
    let output = output.expect("run loadr");
    let text = [output.stdout, output.stderr].concat();
    (output.status.code(), String::from_utf8_lossy(&text).into())
}

/// An archive has all that its test needs, and runs where nothing else is.
#[test]
fn archives_run_elsewhere() {
    let project = tempfile::tempdir().expect("tmp");
    let tests = project.path().join("tests");
    for (path, content) in [
        ("lib/a.js", "export default 'a';"),
        ("node_modules/pkg/package.json", r#"{"main": "b.js"}"#),
        ("node_modules/pkg/b.js", "module.exports = 'b';"),
        ("tests/data/c.txt", "c"),
        (
            "tests/one.proto",
            r#"syntax = "proto3"; import "two.proto"; service S { rpc D(M) returns (M); }"#,
        ),
        ("tests/two.proto", r#"syntax = "proto3"; message M {}"#),
        ("tests/unused.txt", ""),
        (
            "tests/plan.yaml",
            "scenarios: { s: { vus: 1, iterations: 1, executor: per-vu-iterations, \
          flow: [ { request: { url: 'http://127.0.0.1:1/', body: { file: data/c.txt } } } ] } }",
        ),
        (
            "tests/t.js",
            "import a from '../lib/a.js'; import b from 'pkg'; import grpc from 'loadr/grpc';
            const c = open('./data/c.txt'); const [d] = new grpc.Client().load([], 'one.proto');
            export const options = { vus: 1, iterations: 1 };
            export default () => console.log(
              `got ${a}${b}${c}${d.name} ${__ENV.E} ${__ENV.USED} ${typeof __ENV.PATH}`);
            export const teardown = () => console.log('torn down');",
        ),
    ] {
        let path = project.path().join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write");
    }
    let elsewhere = tempfile::tempdir().expect("tmp");
    let archive = elsewhere.path().join("t.tar");
    let archive = archive.to_str().expect("UTF-8");
    let flags = [
        "--iterations=3",
        "--no-teardown",
        "--no-system-env",
        "--allow-read=..",
    ];
    let set = ["-e", "E=e", "-e", "USED=no"];
    let args = [&["archive", "-O", archive, "t.js"], &flags[..], &set].concat();
    let (code, text) = loadr(&tests, &args);
    assert_eq!(code, Some(0), "{text}");
    let yaml = elsewhere.path().join("plan.tar");
    let yaml = yaml.to_str().expect("UTF-8");
    let (code, text) = loadr(&tests, &["archive", "-O", yaml, "plan.yaml"]);
    assert_eq!(code, Some(0), "{text}");

    let (code, text) = loadr(&tests, &["deps", "--json", "t.js"]);
    assert!(code == Some(107) && text.contains("--allow-read"), "{text}");
    std::fs::create_dir(project.path().join(".git")).expect("mkdir");
    let (code, text) = loadr(&tests, &["deps", "--json", "t.js"]);
    assert_eq!(code, Some(0), "{text}");
    let deps: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(deps["files"].as_array().map(Vec::len), Some(7), "{text}");
    assert_eq!(deps["modules"], serde_json::json!(["loadr/grpc"]));

    project.close().expect("remove");
    let (code, text) = loadr(elsewhere.path(), &["run", "-e", "USED=yes", "t.tar"]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        text.matches("got abcD e yes undefined").count(),
        3,
        "{text}"
    );
    assert!(!text.contains("torn down"), "{text}");
    let (code, text) = loadr(elsewhere.path(), &["deps", "plan.tar"]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(text, "Files\n  data/c.txt\n  plan.yaml\n");

    let inspect = ["inspect", "--execution-requirements", "t.tar"];
    let (code, text) = loadr(elsewhere.path(), &inspect);
    assert_eq!(code, Some(0), "{text}");
    let options: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(options["iterations"], 3);
    assert_eq!(options["totalDuration"], "10m30s");
}

#[test]
fn new_tests_are_valid() {
    let dir = tempfile::tempdir().expect("tmp");
    let files = ["minimal", "protocol", "browser"].map(|name| (format!("{name}.js"), Some(name)));
    for (file, template) in files.into_iter().chain([("t.yaml".to_string(), None)]) {
        let template = template.map(|name| format!("--template={name}"));
        let new = ["new", &file].into_iter().chain(template.as_deref());
        let (code, text) = loadr(dir.path(), &new.collect::<Vec<_>>());
        assert_eq!(code, Some(0), "{text}");
        let (code, text) = loadr(dir.path(), &["validate", &file]);
        assert!(
            code == Some(0) && !text.contains("warning"),
            "{file}: {text}"
        );
    }
}

/// A service is asked once for each secret, again if it fails, and logs hide the answer.
#[test]
fn secrets_from_a_service() {
    use std::io::{Read as _, Write as _};
    let server = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = server.local_addr().expect("address");
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = std::sync::Arc::clone(&asked);
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let mut stream = stream.expect("accept");
            let mut request = [0; 2048];
            let length = stream.read(&mut request).expect("read");
            let request = String::from_utf8_lossy(&request[..length]).into_owned();
            let first = log.lock().expect("lock").is_empty();
            let authorized = request
                .to_lowercase()
                .contains("authorization: bearer t0ken");
            let path = request.split(' ').nth(1).unwrap_or_default().to_string();
            log.lock().expect("lock").push(path);
            let (status, body) = match first || !authorized {
                true => ("503 Later", ""),
                false => ("200 OK", r#"{"data": {"value": "hunter2"}}"#),
            };
            let length = body.len();
            let answer = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
            );
            stream.write_all(answer.as_bytes()).expect("write");
        }
    });
    let dir = tempfile::tempdir().expect("tmp");
    let service = serde_json::json!({
        "url": format!("http://{address}/v1/{{name}}"), "path": "data.value",
        "headers": { "Authorization": "Bearer ${env.TOKEN}" },
    });
    std::fs::write(dir.path().join("vault.json"), service.to_string()).expect("write");
    let script = "import secrets from 'loadr/secrets'; import exec from 'loadr/execution';
        export default async function () {
          const vault = await secrets.source('vault');
          const [a, b] = [await vault.get('db pass'), await secrets.get('direct')];
          console.log(`got ${a} ${a.length} ${b.length}`);
          exec.test.fail(`not with ${a}`);
        }";
    let flags = ["--vus=3", "--iterations=3", "--secret=direct=12345"];
    let flags = [
        &flags[..],
        &["-e", "TOKEN=t0ken", "--secrets=vault:vault.json"],
    ]
    .concat();
    let (code, text) = run(script, dir.path(), &flags);
    assert_eq!(code, Some(110), "{text}");
    assert_eq!(text.matches("got *** 7 5").count(), 3, "{text}");
    assert!(text.contains("not with ***"), "{text}");
    assert!(!text.contains("hunter2"), "{text}");
    assert_eq!(*asked.lock().expect("lock"), ["/v1/db%20pass"; 2]);
}

/// As a company's own authority is, installed on its machines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authorities_that_the_machine_trusts() {
    let server = loadr_testserver::HttpTestServer::spawn_tls().await;
    let server = server.expect("https");
    let dir = tempfile::tempdir().expect("tmp");
    let file = dir.path().join("authority.pem");
    std::fs::write(&file, server.cert_pem().expect("pem")).expect("write");
    let script = "import http from 'loadr/http'; import { check } from 'loadr';
        export const options = { thresholds: { checks: ['rate==1'] } };
        export default () => check(http.get(__ENV.URL), { ok: (r) => r.status === 200 });";
    std::fs::write(dir.path().join("test.js"), script).expect("write");
    let url = format!("URL={}", server.url("/json"));
    for (file, code) in [(file, 0), (dir.path().join("none.pem"), 99)] {
        let status = Command::new(env!("CARGO_BIN_EXE_loadr"))
            .current_dir(dir.path())
            .args(["run", "--quiet", "-e", &url, "test.js"])
            .env("SSL_CERT_FILE", file)
            .status();
        assert_eq!(status.expect("run loadr").code(), Some(code));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn network_options() {
    let server = loadr_testserver::HttpTestServer::spawn().await;
    let server = server.expect("http");
    let port = server
        .base_url()
        .rsplit_once(':')
        .expect("port")
        .1
        .to_string();
    let dir = tempfile::tempdir().expect("tmp");
    let options = serde_json::json!({
        "hosts": { "*.shop.test": "127.0.0.1" },
        "blockHostnames": ["*.bad.shop.test"],
        "blacklistIPs": ["127.0.0.8/29"],
        "systemTags": ["url", "error_code", "status", "vu", "iter"],
        "httpDebug": "headers",
        "userAgent": "from the script",
        "vus": 3,
        "duration": "1m",
    });
    let script = format!(
        r#"import http from 'loadr/http';
        export const options = {options};
        export default function () {{
          const get = (url) => http.get(url, {{ headers: {{ Cookie: 'hidden' }} }});
          console.log(get('http://a.shop.test:{port}/headers?api_key=hidden&q=my-secret').status);
          console.log(get('http://a.bad.shop.test:{port}/').error_code);
          console.log(get('http://127.0.0.9:{port}/').error_code);
        }}"#
    );
    let args = [
        "--once",
        "--user-agent",
        "from the flag",
        "--log-output=file=loadr.log",
    ];
    let more = [
        "--output=json=out.json",
        "--summary-time-unit=us",
        "--console-output=console.log",
        "--secrets=mine.env",
    ];
    std::fs::write(dir.path().join("mine.env"), "MINE=my-secret").expect("write");
    let (code, text) = run(&script, dir.path(), &[&args[..], &more].concat());
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains("1 scenario(s)") && text.contains("iterations"),
        "{text}"
    );
    let durations = text.lines().find(|line| line.contains("http_req_duration"));
    assert!(
        durations.is_some_and(|line| !line.contains("ms ")),
        "{text}"
    );

    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).expect(name);
    let console = read("console.log");
    let lines: Vec<_> = console
        .lines()
        .filter_map(|line| line.split("js: ").nth(1))
        .collect();
    assert_eq!(lines, ["200 vu=1", "1111 vu=1", "1110 vu=1"]);
    let log = read("loadr.log");
    assert!(
        log.contains("user-agent: from the flag") && log.contains("cookie: ***"),
        "{log}"
    );
    assert!(!log.contains("hidden") && !log.contains("js: 200"), "{log}");
    assert!(log.contains("q=***") && !log.contains("my-secret"), "{log}");
    let samples = read("out.json");
    let requests: Vec<_> = samples
        .lines()
        .filter(|line| line.contains(r#""metric":"http_reqs""#) && line.contains(r#""point""#))
        .collect();
    assert!(requests[0].contains(r#""iter":"0""#) && requests[0].contains(r#""vu":"1""#));
    assert!(requests[1].contains(r#""error_code":"1111""#), "{samples}");
    assert!(
        requests.iter().all(|line| !line.contains(r#""method""#)),
        "{samples}"
    );
}

/// A proxy connects wherever it is told, so what is blocked must not reach it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_hosts_behind_a_proxy() {
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await;
    let proxy = proxy.expect("bind");
    let address = proxy.local_addr().expect("address");
    let dir = tempfile::tempdir().expect("tmp");
    let script = "import http from 'loadr/http';
        export default function () {
          for (const url of ['http://a.bad.test/', 'https://a.bad.test/', 'http://10.1.2.3/']) {
            console.log(http.get(url, { timeout: '2s' }).error_code);
          }
        }";
    std::fs::write(dir.path().join("test.js"), script).expect("write");
    let output = Command::new(env!("CARGO_BIN_EXE_loadr"))
        .current_dir(dir.path())
        .env("HTTP_PROXY", address.to_string())
        .env("HTTPS_PROXY", address.to_string())
        .args(["run", "--once", "test.js"])
        .args(["--block-host=*.bad.test", "--block-ip=10.0.0.0/8"])
        .output()
        .expect("run loadr");
    let text = String::from_utf8_lossy(&output.stderr);
    let codes: Vec<_> = text
        .lines()
        .filter_map(|line| line.split("js: ").nth(1))
        .collect();
    assert_eq!(codes, ["1111 vu=1", "1111 vu=1", "1110 vu=1"], "{text}");
}

#[test]
fn scripts_choose_only_logs_of_their_own() {
    let dir = tempfile::tempdir().expect("tmp");
    let script = |path: &str| {
        format!("export const options = {{ consoleOutput: '{path}' }}; export default () => console.log('hello');")
    };
    for refused in ["../escaped.log", ".bashrc", "test.js", ".git/a.log"] {
        let (code, text) = run(&script(refused), dir.path(), &["--once"]);
        assert!(
            code == Some(1) && text.contains("consoleOutput"),
            "{refused}: {text}"
        );
    }
    let (code, text) = run(&script("mine.log"), dir.path(), &["--once"]);
    assert_eq!(code, Some(0), "{text}");
    let log = std::fs::read_to_string(dir.path().join("mine.log")).expect("log");
    assert!(log.contains("hello"), "{log}");
}

#[test]
fn run_options() {
    let dir = tempfile::tempdir().expect("tmp");
    let script = r#"
        import exec from 'loadr/execution';
        import secrets from 'loadr/secrets';
        import { group, check, sleep } from 'loadr';
        export const options = {
          setupTimeout: '200ms',
          thresholds: { checks: ['rate>2'] },
          scenarios: {
            a: { executor: 'shared-iterations', iterations: 8, vus: 4 },
            b: { executor: 'shared-iterations', exec: 'b' },
          },
        };
        export function setup() { if (__ENV.SLOW) sleep(20); return 'setup'; }
        export default async function (data) {
          console.log(`#${exec.scenario.iterationInTest} ${data}`);
          const [one, two] = [await secrets.get('ONE'), await (await secrets.source('mine')).get('TWO')];
          console.log(`secret ${one} ${two.length}`);
          group('pay', () => check(1, { inside: true }));
        }
        export function b() { console.log('in b'); }
        export function teardown() { console.log('teardown'); }"#;
    std::fs::write(
        dir.path().join("a.env"),
        "# mine
ONE = first-secret
",
    )
    .expect("write");
    std::fs::write(dir.path().join("b.env"), "TWO=2=2").expect("write");
    let secrets = ["--secrets", "a.env", "--secrets", "mine:b.env"];
    let with = |args: &[&str]| run(script, dir.path(), &[&secrets[..], args].concat());

    // One half, and only one of the scenarios.
    let args = [
        "--execution-segment=1/2:1",
        "--scenario=a",
        "--no-teardown",
        "--no-thresholds",
    ];
    let (code, text) = with(&[&args[..], &["--summary-mode=full"]].concat());
    assert_eq!(code, Some(0), "{text}");
    for expected in [
        "#1 setup",
        "#3 setup",
        "#5 setup",
        "#7 setup",
        "secret *** 3",
        "group ::pay",
    ] {
        assert!(text.contains(expected), "no {expected}: {text}");
    }
    for unexpected in ["#0", "#2", "in b", "teardown", "first-secret"] {
        assert!(!text.contains(unexpected), "{unexpected}: {text}");
    }

    let (code, text) = with(&["-i", "1", "--no-setup", "--summary-mode=disabled"]);
    assert_eq!(code, Some(99), "the threshold: {text}");
    assert!(
        text.contains("#0 undefined") || text.contains("#0 null"),
        "{text}"
    );
    assert!(
        text.contains("teardown") && !text.contains("iterations."),
        "{text}"
    );

    let started = std::time::Instant::now();
    let (code, text) = with(&["-e", "SLOW=1"]);
    assert_eq!(code, Some(100), "{text}");
    assert!(
        text.contains("setup() failed") && text.contains("200ms"),
        "{text}"
    );
    assert!(started.elapsed().as_secs() < 15);

    std::fs::write(dir.path().join("wrong.env"), "a-secret").expect("write");
    for (wrong, says) in [
        (["--execution-segment", "2/1"], "is not a part"),
        (["--scenario", "c"], "there is no scenario `c`"),
        (["--secrets", "wrong.env"], "line 1 is not NAME=VALUE"),
    ] {
        let (code, text) = with(&wrong);
        assert!(code == Some(1) && text.contains(says), "{text}");
        assert!(!text.contains("a-secret"));
    }
}

/// A server with a few commands of Redis. It wants a login if there is a
/// `password`, and sends clients elsewhere if there is a `moved`.
async fn redis_server(password: Option<&'static str>, moved: Option<String>) -> String {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let values = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (values, moved) = (values.clone(), moved.clone());
            tokio::spawn(async move {
                let mut stream = BufReader::new(stream);
                let mut welcome = password.is_none();
                loop {
                    let mut line = String::new();
                    let mut args = Vec::new();
                    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    for _ in 0..line[1..].trim().parse().expect("count") {
                        line.clear();
                        stream.read_line(&mut line).await.expect("length");
                        let length: usize = line[1..].trim().parse().expect("length");
                        let mut arg = vec![0; length + 2];
                        stream.read_exact(&mut arg).await.expect("argument");
                        args.push(String::from_utf8_lossy(&arg[..length]).into_owned());
                    }
                    let args: Vec<_> = args.iter().map(String::as_str).collect();
                    let answer = match args[..] {
                        ["AUTH", "ann", given] if Some(given) == password => {
                            welcome = true;
                            "+OK\r\n".to_string()
                        }
                        _ if !welcome => "-NOAUTH log in first\r\n".to_string(),
                        ["CLUSTER", "SLOTS"] => {
                            let port = address.port();
                            format!("*1\r\n*3\r\n:0\r\n:16383\r\n*2\r\n$0\r\n\r\n:{port}\r\n")
                        }
                        _ if moved.is_some() => {
                            format!("-MOVED 1 {}\r\n", moved.as_deref().unwrap_or_default())
                        }
                        ["SET", key, value, ..] => {
                            let mut values = values.lock().expect("values");
                            values.insert(key.to_string(), value.to_string());
                            "+OK\r\n".to_string()
                        }
                        ["GET", key] => match values.lock().expect("values").get(key) {
                            Some(value) => format!("${}\r\n{value}\r\n", value.len()),
                            None => "$-1\r\n".to_string(),
                        },
                        ["HGETALL", _] => "*2\r\n$1\r\na\r\n$1\r\n1\r\n".to_string(),
                        ["EXPIRE", ..] => ":1\r\n".to_string(),
                        ["SLOW"] => continue,
                        _ => format!("-ERR no command {}\r\n", args[0]),
                    };
                    stream.write_all(answer.as_bytes()).await.expect("answer");
                }
            });
        }
    });
    address.to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redis_script() {
    let server = redis_server(Some("p@ss"), None).await;
    let target = redis_server(None, None).await;
    let other = redis_server(None, Some(target.clone())).await;
    let (host, port) = server.rsplit_once(':').expect("port");
    let script = format!(
        r#"import redis from 'loadr/redis';
        import {{ check }} from 'loadr';
        export const options = {{ iterations: 4, vus: 2, thresholds: {{ checks: ['rate==1'] }} }};
        const one = new redis.Client('redis://ann:p%40ss@{server}');
        const socket = {{ host: '{host}', port: {port}, readTimeout: 200 }};
        const two = new redis.Client({{ socket, username: 'ann', password: 'p@ss' }});
        const cluster = new redis.Client({{ cluster: {{ nodes: ['redis://{other}'] }} }});
        const error = (promise) => promise.then(() => 'none', (e) => e.message);
        export default async function () {{
          if (!__ITER) check(one.isConnected(), {{ 'not yet': (v) => v === false }});
          const key = `key ${{__VU}}`;
          const results = {{
            set: [await one.set(key, 1.5, 60), 'OK'],
            get: [await two.get(key), '1.5'],
            missing: [await one.get('no'), null],
            hash: [await one.hgetall('h'), {{ a: '1' }}],
            flag: [await one.expire(key, 5), true],
            all: [await Promise.all([1, 2, 3].map((n) => one.set(`${{key}} ${{n}}`, true))), ['OK', 'OK', 'OK']],
            refused: [await error(one.incr('x')), 'ERR no command INCR'],
            object: [/argument 2 of SET/.test(await error(one.set('x', {{}}))), true],
            slow: [/no answer within 200ms/.test(await error(two.sendCommand('SLOW'))), true],
            'slow disconnects': [two.isConnected(), false],
            'moved set': [await cluster.set('k', 'v'), 'OK'],
            'moved get': [await cluster.get('k'), 'v'],
            connected: [one.isConnected(), true],
          }};
          for (const [name, [got, wanted]] of Object.entries(results)) {{
            check(got, {{ [name]: (v) => JSON.stringify(v) === JSON.stringify(wanted) }});
          }}
        }}"#
    );
    let dir = tempfile::tempdir().expect("tmp");
    let (code, text) = run(&script, dir.path(), &[]);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("redis_req_duration"), "{text}");
    let block = format!("--block-ip={host}");
    let (code, text) = run(&script, dir.path(), &["--once", &block]);
    assert!(code == Some(99) || text.contains("is blocked by"), "{text}");
}

#[test]
fn yaml_tests_take_the_flags_too() {
    let dir = tempfile::tempdir().expect("tmp");
    let plan = "
scenarios:
  only:
    executor: constant-arrival-rate
    rate: 5
    duration: 1m
    pre_allocated_vus: 2
    flow:
      - request: { url: 'http://127.0.0.8:1/' }
";
    std::fs::write(dir.path().join("plan.yaml"), plan).expect("write");
    let output = Command::new(env!("CARGO_BIN_EXE_loadr"))
        .current_dir(dir.path())
        .args([
            "run",
            "plan.yaml",
            "-i",
            "3",
            "-u",
            "2",
            "--block-ip",
            "127.0.0.8",
        ])
        .args(["--tag", "team=a", "--output", "json=out.json"])
        .output()
        .expect("run loadr");
    let text = String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned();
    assert!(
        text.contains("iterations....................: 3 "),
        "{text}"
    );
    let samples = std::fs::read_to_string(dir.path().join("out.json")).expect("samples");
    assert!(samples.contains(r#""team":"a""#), "{samples}");
}

#[test]
fn a_config_file_is_below_the_script() {
    let dir = tempfile::tempdir().expect("tmp");
    let config = r#"{ "vus": 9, "iterations": 9, "tags": { "team": "a" }, "throw": true }"#;
    std::fs::write(dir.path().join("options.json"), config).expect("write");
    let script = |options: &str| {
        format!(
            "import http from 'loadr/http'; export const options = {options};
             export default function () {{
               try {{ http.get('http://127.0.0.1:1/'); }} catch {{ console.log('thrown'); }}
             }}"
        )
    };
    let args = ["--config", "options.json", "--output", "json=out.json"];
    let (_, text) = run(&script("{}"), dir.path(), &args);
    assert_eq!(text.matches("thrown").count(), 9, "{text}");
    let own = script("{ iterations: 2, vus: 1, throw: false, tags: { x: 1 } }");
    let (_, text) = run(&own, dir.path(), &args);
    assert_eq!(text.matches("thrown").count(), 0, "{text}");
    let samples = std::fs::read_to_string(dir.path().join("out.json")).expect("samples");
    let iterations = samples
        .lines()
        .filter(|line| line.contains(r#""metric":"iterations""#));
    let iterations: Vec<_> = iterations
        .filter(|line| line.contains(r#""point""#))
        .collect();
    assert_eq!(iterations.len(), 2, "{samples}");
    assert!(iterations[0].contains(r#""team":"a""#) && iterations[0].contains(r#""x":"1""#));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn script_options_take_effect() {
    let server = loadr_testserver::HttpTestServer::spawn()
        .await
        .expect("http");
    let dir = tempfile::tempdir().expect("tmp");
    let outside = tempfile::tempdir().expect("tmp");
    std::fs::write(outside.path().join("note.txt"), "hello").expect("write note");
    let outside = outside.path().to_str().expect("path");
    let base = format!("BASE={}", server.base_url());
    let output = passes(
        include_str!("scripts/options.js"),
        dir.path(),
        &[
            "--quiet",
            "--allow-read",
            outside,
            "-e",
            &base,
            "-e",
            &format!("OUTSIDE={outside}"),
        ],
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "count,p(99.9)\n");
}

/// Like the tests of `loadr-browser`, these fail where Chrome does not start.
#[cfg(not(target_os = "macos"))]
mod browser {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::passes;

    /// Asks everyone for a login. Returns its address and the logins it was given.
    async fn spawn_login_server(page: String) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address").to_string();
        let logins = Arc::new(Mutex::new(Vec::new()));
        let given = logins.clone();
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                let mut request = vec![0; 8192];
                let read = tcp.read(&mut request).await.unwrap_or_default();
                let request = String::from_utf8_lossy(&request[..read]).to_string();
                let login = request
                    .lines()
                    .find_map(|line| line.strip_prefix("Authorization: "));
                let status = match login {
                    Some(login) => {
                        given.lock().expect("lock").push(login.to_string());
                        "200 OK"
                    }
                    None => "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"",
                };
                let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                page.len()
            );
                let _ = tcp.write_all(answer.as_bytes()).await;
            }
        });
        (address, logins)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_page_login_stays_with_its_site() {
        let (other, leaked) = spawn_login_server("hello".to_string()).await;
        let page = format!("<title>In</title><img src='http://{other}/x'><iframe src='http://{other}/'></iframe><img src='/own'>");
        let (site, logins) = spawn_login_server(page).await;
        let dir = tempfile::tempdir().expect("tmp");
        let script = r#"
        import { browser } from 'loadr/browser';
        export default async function () {
          const httpCredentials = { username: 'ada', password: 'pw' };
          const page = await browser.newPage({ httpCredentials });
          await page.goto(`http://${__ENV.SITE}/`);
          if (await page.title() !== 'In') throw new Error('not logged in');
          // The page itself leads to the other site.
          const away = page.waitForNavigation();
          await page.evaluate((url) => { location = url; }, `http://${__ENV.OTHER}/`);
          await away;
          const failed = await page.goto('http://ada:t0ken@127.0.0.1:1/?key=t0ken').catch(String);
          if (/t0ken/.test(failed) || !/127.0.0.1:1/.test(failed)) throw new Error('bad message');
        }"#;
        let (site, other) = (format!("SITE={site}"), format!("OTHER={other}"));
        passes(script, dir.path(), &["-e", &site, "-e", &other]);
        assert!(logins.lock().expect("lock").len() >= 2, "page and image");
        assert_eq!(*leaked.lock().expect("lock"), Vec::<String>::new());
    }

    /// Serves the pages that `scripts/record.js` clicks through. Returns its address and
    /// what the pages asked for because of a click.
    fn spawn_shop() -> (String, Arc<Mutex<Vec<String>>>) {
        const SHOP: &str = r#"<title>Shop</title><form action=/done>
            <label>User name <input name=user></label>
            <label>Password <input type=password name=pw></label>
            <button type=button onclick="pw.type='text'">Show</button>
            <select name=size aria-label=Size><option value=s>Small<option value=l>Large</select>
            <label><input type=checkbox name=ok> I agree</label>
            <label><input type=checkbox name=fancy style="position:absolute;width:0;height:0;
              appearance:none;margin:0;border:0">Fancy box</label>
            <button>Send</button></form>
            <div contenteditable data-testid=note oninput="hit('note')">-</div>
            <button onclick="hit('delete1')">Delete</button><button onclick="hit('delete2')">Delete</button>
            <div id=plain onclick="hit('plain')"><i style="display:block;width:9px;height:9px"></i></div>
            <p ondblclick="hit('twice')">Twice</p><div id=host></div>
            <iframe src=/frame title=Pay></iframe><a href=/popup target=_blank>Popup</a>
            <script>const hit = (what) => fetch('/hit?' + what);
              const [pw] = document.getElementsByName('pw');
              // What a page could try to get into the script.
              window.__loadr_step?.(JSON.stringify({ action: 'press', value: 'forged', steps: [] }));
              host.attachShadow({ mode: 'open' }).innerHTML = '<button>Shadow</button>';
              host.shadowRoot.firstChild.onclick = () => hit('shadow');</script>"#;
        let server = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = format!("http://{}/", server.local_addr().expect("address"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let hits = seen.clone();
        std::thread::spawn(move || {
            for mut tcp in server.incoming().flatten() {
                use std::io::{Read as _, Write as _};
                let mut request = [0; 8192];
                let read = tcp.read(&mut request).unwrap_or_default();
                let request = String::from_utf8_lossy(&request[..read]).to_string();
                let path = request.split(' ').nth(1).unwrap_or_default();
                if path.contains('?') {
                    hits.lock().expect("lock").push(path.to_string());
                }
                let page = match path.split('?').next().unwrap_or_default() {
                    "/" => SHOP,
                    "/frame" => "<button onclick=\"fetch('/hit?pay')\">Pay now</button>",
                    "/popup" => "<button onclick=\"fetch('/hit?inside')\">Inside</button>",
                    _ => "<h1>Thanks</h1>",
                };
                let length = page.len();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {length}\r\n\
                     Connection: close\r\n\r\n{page}"
                );
                let _ = tcp.write_all(answer.as_bytes());
            }
        });
        (address, seen)
    }

    #[test]
    fn what_someone_does_in_a_browser_becomes_a_script() {
        let (site, seen) = spawn_shop();
        let dir = tempfile::tempdir().expect("tmp");
        let given = format!("SITE={site}");
        let person = include_str!("scripts/record.js");
        passes(
            person,
            dir.path(),
            &["-e", &given, "--console-output=steps"],
        );
        let steps = std::fs::read_to_string(dir.path().join("steps")).expect("steps");
        let last = steps.lines().last().expect("a line");
        let start = last.find('"').expect("a text");
        let mut values = serde_json::Deserializer::from_str(&last[start..]).into_iter::<String>();
        let script = values.next().expect("a value").expect("a script");
        for never in ["t0psecret", "cret", "forged"] {
            assert!(!script.contains(never), "{script}");
        }
        for line in [
            r#"await page.getByRole("textbox", { name: "User name", exact: true }).fill("ada \"x\"");"#,
            r#"await page.getByLabel("Password", { exact: true }).fill(__ENV.PASSWORD);"#,
            r#"await page.getByTestId("note").fill("#,
            r#"await page.getByRole("button", { name: "Delete", exact: true }).nth(1).click();"#,
            r#"await page.getByTitle("Pay", { exact: true }).contentFrame().getByRole("button""#,
            "const [page2] = await Promise.all([",
            "await page.goBack();",
            r#".press("Enter")"#,
        ] {
            assert!(script.contains(line), "{line} is not in\n{script}");
        }

        let first = std::mem::take(&mut *seen.lock().expect("lock"));
        assert!(first.iter().any(|path| path.contains("pw=t0psecret")));
        passes(&script, dir.path(), &["-e", "PASSWORD=t0psecret"]);
        let mut second = seen.lock().expect("lock").clone();
        // One event for a text instead of one for each letter.
        let mut first = first;
        first.dedup();
        second.dedup();
        assert_eq!(first, second, "{script}");
    }

    /// Ctrl-C reaches all programs of a terminal at once.
    #[cfg(unix)]
    #[test]
    fn a_recording_ends_with_its_script() {
        use rustix::process::{kill_process_group, Pid, Signal};
        use std::os::unix::process::CommandExt as _;
        let (site, seen) = spawn_shop();
        let dir = tempfile::tempdir().expect("tmp");
        let record = |file: &str| {
            std::process::Command::new(env!("CARGO_BIN_EXE_loadr"))
                .args(["record", "--browser", &format!("{site}?start"), "-o", file])
                .env("LOADR_BROWSER_HEADLESS", "true")
                .current_dir(dir.path())
                .stderr(std::process::Stdio::piped())
                .process_group(0)
                .spawn()
                .expect("loadr record")
        };
        let recording = record("flow.js");
        for _ in 0..200 {
            if !seen.lock().expect("lock").is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        let group = Pid::from_child(&recording);
        kill_process_group(group, Signal::INT).expect("Ctrl-C");
        let output = recording.wait_with_output().expect("ends");
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}");
        let script = std::fs::read_to_string(dir.path().join("flow.js")).expect("flow.js");
        let line = format!("goto(\"{site}?start\")");
        assert!(script.contains(&line), "{script}\n{text}");

        let output = record("flow.yaml").wait_with_output().expect("ends");
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && text.contains(".js"), "{text}");
        assert!(!dir.path().join("flow.yaml").exists());
    }

    /// A site which is also a proxy. Returns its port and the hosts it was asked for.
    async fn spawn_site() -> (u16, Arc<Mutex<Vec<String>>>) {
        const PAGE: &str = "<body style='margin:0'><div id=near style='height:100px'
            ondblclick=\"document.title = 'double'\">a</div><div style='height:3000px'></div>
            <div id=far>b</div><iframe id=framed src='/page'></iframe><script>
            new Worker('worker.js'); fetch('/post', { method: 'POST', body: 'héllo' })</script>";
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let other = TcpListener::bind(("127.0.0.3", port)).await.expect("bind");
        let seen = Arc::new(Mutex::new(Vec::new()));
        for listener in [listener, other] {
            let hosts = seen.clone();
            tokio::spawn(async move {
                while let Ok((mut tcp, _)) = listener.accept().await {
                    let mut request = vec![0; 8192];
                    let read = tcp.read(&mut request).await.unwrap_or_default();
                    let request = String::from_utf8_lossy(&request[..read]).to_string();
                    let path = request.split(' ').nth(1).unwrap_or_default();
                    let host = request.lines().find_map(|line| line.strip_prefix("Host: "));
                    let host = host.unwrap_or_default().to_string();
                    hosts.lock().expect("lock").push(host.clone());
                    let login = request
                        .lines()
                        .find_map(|line| line.strip_prefix("Authorization: "));
                    let html = "200 OK\r\nContent-Type: text/html";
                    let away = format!("302 Found\r\nLocation: http://127.0.0.3:{port}/");
                    let (head, body) = match (path, login) {
                    ("/", _) => (
                        "200 OK\r\nContent-Type: text/html;charset=utf-8\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2",
                        PAGE,
                    ),
                    ("/worker.js", _) => (
                        "200 OK\r\nContent-Type: text/javascript",
                        "setInterval(() => {}, 1000)",
                    ),
                    ("/away", _) => (away.as_str(), ""),
                    ("/login", None) => (
                        "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"",
                        "",
                    ),
                    ("/login", Some(login)) => (html, login),
                    (path, _) if path.starts_with("http://") => (html, "by proxy"),
                    _ => (html, "direct"),
                };
                    let length = body.len();
                    let answer = format!(
                    "HTTP/1.1 {head}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
                );
                    let _ = tcp.write_all(answer.as_bytes()).await;
                }
            });
        }
        (port, seen)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn browser_network_script() {
        let (port, seen) = spawn_site().await;
        let dir = tempfile::tempdir().expect("tmp");
        let site = format!("SITE=http://127.0.0.1:{port}");
        let other = format!("OTHER=http://127.0.0.3:{port}");
        let args = ["--config=hosts.json", "-e", &site, "-e", &other];
        let rules = [
            "--block-host=ads.test",
            "--block-ip=127.0.0.3/32",
            "-e",
            "BLOCKS=1",
        ];
        let hosts = r#"{ "hosts": { "shop.test": "127.0.0.1" } }"#;
        std::fs::write(dir.path().join("hosts.json"), hosts).expect("write");
        let script = include_str!("scripts/browser_network.js");
        passes(script, dir.path(), &args);
        let requests = seen.lock().expect("lock").len();
        passes(script, dir.path(), &[&args[..], &rules].concat());
        let seen = seen.lock().expect("lock");
        assert!(seen.len() > requests, "{seen:?}");
        let there: Vec<_> = seen
            .iter()
            .skip(requests)
            .filter(|host| host.contains("127.0.0.3"))
            .collect();
        assert!(there.is_empty(), "{there:?}");
    }

    #[test]
    fn browser_script() {
        let dir = tempfile::tempdir().expect("tmp");
        let args = ["--output", "json=metrics.json"];
        passes(include_str!("scripts/browser.js"), dir.path(), &args);
        assert!(dir.path().join("shots/shop.png").exists());
        let metrics = std::fs::read_to_string(dir.path().join("metrics.json")).expect("metrics");
        assert!(metrics.contains("http://shop.test/two") && !metrics.contains("t0ken"));
    }
}

#[test]
fn exit_codes_say_why() {
    let head = "import exec from 'loadr/execution';
        import { sleep } from 'loadr';
        export const options = { iterations: 1, teardownTimeout: '200ms', setupTimeout: '200ms',
            thresholds: { iterations: ['count > 1'] } };";
    let body = "export default function () {}";
    let cases = [
        (99, ""),
        (100, "export function setup() { sleep(9); }"),
        (101, "export function teardown() { sleep(9); }"),
        (107, "export function setup() { throw new Error('no'); }"),
        (107, "export function teardown() { throw new Error('no'); }"),
        (107, "import './none.js';"),
        (
            108,
            "export function setup() { exec.test.abort('enough'); }",
        ),
        (
            108,
            "export function teardown() { exec.test.abort('enough'); }",
        ),
        (110, "export function teardown() { exec.test.fail('bad'); }"),
    ];
    let runs = |code: i32, script: String, says: &str| {
        let dir = tempfile::tempdir().expect("tmp");
        let (got, text) = run(&script, dir.path(), &["--quiet"]);
        assert_eq!(got, Some(code), "{script}\n{text}");
        assert!(text.contains(says), "{text}");
    };
    std::thread::scope(|scope| {
        for (code, extra) in cases {
            scope.spawn(move || runs(code, format!("{head}\n{extra}\n{body}"), ""));
        }
        let abort = "export default () => { exec.test.fail('bad'); exec.test.abort('enough'); }";
        scope.spawn(move || runs(108, format!("{head}\n{abort}"), "run aborted: enough"));
        for (options, says) in [
            (
                "{ thresholds: { iterationz: ['count > 1'] } }",
                "iterationz",
            ),
            (
                "{ thresholds: { iterations: ['count >'] } }",
                "thresholds.iterations",
            ),
            (
                "{ scenarios: { a: { executor: 'shared-iterations', exec: 'b' } } }",
                "`b`",
            ),
        ] {
            let script = format!("export const options = {options};\n{body}");
            scope.spawn(move || runs(104, script, says));
        }
    });
}

/// As containers and build servers do it.
#[cfg(unix)]
#[test]
fn a_signal_ends_the_run_with_a_summary() {
    let dir = tempfile::tempdir().expect("tmp");
    let script = "import { sleep } from 'loadr';
        export const options = { duration: '1h' };
        export default () => { console.log('iterating'); sleep(0.1); }";
    std::fs::write(dir.path().join("test.js"), script).expect("write script");
    for signal in ["TERM", "INT"] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_loadr"))
            .current_dir(dir.path())
            .args(["run", "--summary-export", "out.json", "test.js"])
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("run loadr");
        let log = std::io::BufReader::new(child.stderr.take().expect("stderr"));
        let mut lines = std::io::BufRead::lines(log).map_while(Result::ok);
        assert!(lines.any(|line| line.contains("iterating")));
        let pid = child.id().to_string();
        let sent = Command::new("kill").args(["-s", signal, &pid]).status();
        assert!(sent.expect("kill").success());
        // Until it ends, or it could not write.
        lines.for_each(drop);
        assert_eq!(child.wait().expect("wait").code(), Some(105), "{signal}");
        let summary = std::fs::read(dir.path().join("out.json")).expect("summary");
        let summary: serde_json::Value = serde_json::from_slice(&summary).expect("json");
        assert_eq!(summary["cause"], "stopped");
        std::fs::remove_file(dir.path().join("out.json")).expect("remove");
    }
}

#[test]
fn errors_of_scripts_do_not_show_secrets() {
    let script = "import secrets from 'loadr/secrets';
        export const options = { iterations: 1 };
        async function at(place) {
            if (__ENV.AT === place) throw new Error('refused ' + await secrets.get('pw'));
        }
        export const setup = () => at('setup');
        export default () => at('default');
        export const teardown = () => at('teardown');
        export const handleSummary = () => at('summary');";
    for (place, code) in [
        ("setup", 107),
        ("default", 0),
        ("teardown", 107),
        ("summary", 0),
    ] {
        let dir = tempfile::tempdir().expect("tmp");
        let at = format!("AT={place}");
        let files = ["--summary-export=out.json", "-o", "json=samples.jsonl"];
        let flags = [&["--secret=pw=hunter2", "-e", &at][..], &files].concat();
        let (got, text) = run(script, dir.path(), &flags);
        assert_eq!(got, Some(code), "{text}");
        assert!(text.contains("refused ***"), "{place}: {text}");
        let written = ["out.json", "samples.jsonl"].map(|name| dir.path().join(name));
        let written = written.map(|file| std::fs::read_to_string(file).unwrap_or_default());
        assert!(!(text + &written.concat()).contains("hunter2"), "{place}");
    }
}

/// Thresholds also see what setup() sends: they end a test that still waits to be resumed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_threshold_ends_a_test_that_is_held() {
    use tokio::io::AsyncBufReadExt as _;
    let dir = tempfile::tempdir().expect("tmp");
    let script = "import http from 'loadr/http';
        export const options = { thresholds: {
            http_req_failed: [{ threshold: 'rate<0.1', abortOnFail: true }],
        } };
        export const setup = () => { http.get('http://127.0.0.1:1/'); };
        export default () => {};";
    std::fs::write(dir.path().join("test.js"), script).expect("write script");
    let mut loadr = tokio::process::Command::new(env!("CARGO_BIN_EXE_loadr"));
    loadr.current_dir(dir.path()).kill_on_drop(true);
    loadr.args(["run", "--paused", "--ui-bind", "127.0.0.1:0", "test.js"]);
    let mut loadr = loadr.stdout(std::process::Stdio::piped()).spawn();
    let stdout = loadr.as_mut().expect("run loadr").stdout.take();
    // It goes on serving its results, so the summary is the sign.
    let mut lines = tokio::io::BufReader::new(stdout.expect("stdout")).lines();
    let ends = async {
        while let Some(line) = lines.next_line().await.expect("text") {
            if line.contains("run aborted: threshold crossed") {
                return true;
            }
        }
        false
    };
    let limit = std::time::Duration::from_secs(30);
    assert!(tokio::time::timeout(limit, ends).await.expect("it ends"));
}
