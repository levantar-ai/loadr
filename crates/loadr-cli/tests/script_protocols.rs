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

/// Like the tests of `loadr-browser`, this fails where Chrome does not start.
#[test]
fn browser_script() {
    let dir = tempfile::tempdir().expect("tmp");
    let args = ["--output", "json=metrics.json"];
    passes(include_str!("scripts/browser.js"), dir.path(), &args);
    assert!(dir.path().join("shots/shop.png").exists());
    let metrics = std::fs::read_to_string(dir.path().join("metrics.json")).expect("metrics");
    assert!(metrics.contains("http://shop.test/two") && !metrics.contains("t0ken"));
}
