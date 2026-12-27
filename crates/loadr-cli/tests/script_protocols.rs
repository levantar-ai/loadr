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
    assert_eq!(failed.status.code(), Some(99), "{stdout}");
    assert!(
        stdout.contains("run marked as failed by the script: bad data"),
        "{stdout}"
    );
    assert!(stdout.contains("✓ options (1 / 1)"), "{stdout}");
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

/// Pages in scripts need Linux or macOS. Like the tests of `loadr-browser`, these fail
/// where Chrome does not start.
#[cfg(unix)]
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
