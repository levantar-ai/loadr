//! `loadr mcp`, as an AI agent uses it.

use std::io::{BufRead, BufReader, Lines, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

struct Client {
    server: Child,
    input: Option<ChildStdin>,
    output: Lines<BufReader<ChildStdout>>,
}

impl Client {
    fn new(dir: &Path) -> Self {
        let mut server = Command::new(env!("CARGO_BIN_EXE_loadr"))
            .arg("mcp")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("loadr mcp");
        let input = server.stdin.take();
        let output = BufReader::new(server.stdout.take().expect("stdout")).lines();
        Self {
            server,
            input,
            output,
        }
    }

    fn send(&mut self, message: &str) {
        writeln!(self.input.as_mut().expect("open"), "{message}").expect("send");
    }

    fn receive(&mut self) -> Value {
        let line = self.output.next().expect("an answer").expect("text");
        serde_json::from_str(&line).expect("json")
    }

    /// As the protocol has it since July 2026: every request says its version.
    fn ask(&mut self, id: u64, method: &str, mut params: Value) -> Value {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.send(&request.to_string());
        let answer = self.receive();
        assert_eq!(answer["id"], id, "{answer}");
        answer
    }

    /// The text of a tool's result, and whether it is an error.
    fn call(&mut self, tool: &str, arguments: Value) -> (String, bool) {
        let params = json!({ "name": tool, "arguments": arguments });
        let answer = self.ask(7, "tools/call", params);
        let result = &answer["result"];
        assert_eq!(result["resultType"], "complete", "{answer}");
        let text = result["content"][0]["text"].as_str().expect("text");
        (text.to_string(), result["isError"] == true)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

fn dir_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tmp");
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).expect("write");
    }
    dir
}

#[test]
fn speaks_both_versions_of_the_protocol() {
    let dir = dir_with(&[]);
    let mut client = Client::new(dir.path());
    let found = client.ask(1, "server/discover", json!({}));
    let result = &found["result"];
    assert_eq!(result["supportedVersions"], json!(["2026-07-28"]));
    assert!(result["capabilities"]["tools"].is_object());
    assert!(result["ttlMs"].is_u64() && result["cacheScope"] == "public");
    let me = &result["_meta"]["io.modelcontextprotocol/serverInfo"];
    assert_eq!(me["name"], "loadr");

    let meta = json!({ "io.modelcontextprotocol/protocolVersion": "1900-01-01",
        "io.modelcontextprotocol/clientCapabilities": {} });
    let old = json!({ "jsonrpc": "2.0", "id": "a", "method": "tools/list",
        "params": { "_meta": meta } });
    client.send(&old.to_string());
    let answer = client.receive();
    assert_eq!(answer["error"]["code"], -32022, "{answer}");
    assert_eq!(answer["error"]["data"]["supported"], json!(["2026-07-28"]));

    let code = |client: &mut Client, message: &str| {
        client.send(message);
        client.receive()["error"]["code"].clone()
    };
    assert_eq!(code(&mut client, "{"), -32700);
    assert_eq!(code(&mut client, r#"{"id":1}"#), -32600);
    // Without a version, and nothing agreed before.
    let bare = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    assert_eq!(code(&mut client, bare), -32602);
    let missing = client.ask(2, "resources/list", json!({}));
    assert_eq!(missing["error"]["code"], -32601);
    let unknown = client.ask(3, "tools/call", json!({ "name": "rm" }));
    assert_eq!(unknown["error"]["code"], -32602);

    let mut client = Client::new(dir.path());
    for (asks, gets) in [("2025-06-18", "2025-06-18"), ("2020-01-01", "2025-11-25")] {
        let hello = json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": asks, "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" } } });
        client.send(&hello.to_string());
        let answer = client.receive();
        assert_eq!(answer["result"]["protocolVersion"], gets, "{answer}");
        assert_eq!(answer["result"]["serverInfo"]["name"], "loadr");
    }
    client.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    client.send(bare);
    let tools = client.receive();
    let tools = tools["result"]["tools"].as_array().expect("tools");
    let names: Vec<_> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names,
        ["validate_test", "run_test", "search_docs", "read_docs"]
    );
    assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object"));
    assert_eq!(tools[1]["annotations"]["readOnlyHint"], false);

    // It ends when the client goes away.
    client.input = None;
    assert!(client.server.wait().expect("ends").success());
}

#[test]
fn checks_and_runs_tests() {
    let script = "import { check } from 'loadr';
        export const options = { iterations: 1, thresholds: { checks: ['rate==1'] } };
        export default function () {
            console.log(`secret is ${__ENV.WORD}`);
            check(null, { 'the word': () => __ENV.WORD === 'x y' });
        }";
    let dir = dir_with(&[
        ("ok.js", script),
        ("bad.yaml", "scenarios:\n  a:\n    executr: x\n"),
    ]);
    let mut client = Client::new(dir.path());

    let (text, error) = client.call("validate_test", json!({ "file": "ok.js" }));
    assert!(!error && text.contains("is valid"), "{text}");
    let (text, error) = client.call("validate_test", json!({ "file": "bad.yaml" }));
    assert!(error && text.contains("executr"), "{text}");

    let run = json!({ "file": "ok.js", "env": { "WORD": "x y" } });
    let (text, error) = client.call("run_test", run.clone());
    assert!(!error, "{text}");
    assert!(text.starts_with("Exit code 0: success"), "{text}");
    assert!(text.contains("the word (1 / 1)"), "{text}");
    let mut more = run;
    more["iterations"] = json!(3);
    more["vus"] = json!(1);
    let (text, _) = client.call("run_test", more);
    assert!(text.contains("the word (3 / 3)"), "{text}");
    let (text, error) = client.call("run_test", json!({ "file": "ok.js" }));
    assert!(error, "{text}");
    assert!(
        text.starts_with("Exit code 99: thresholds failed"),
        "{text}"
    );
}

/// What the agent passes can come from a page it has read.
#[test]
fn does_not_leave_the_directory_or_take_options() {
    let outside = dir_with(&[("secret.yaml", "password: hunter2\n")]);
    let plugin = "plugins: [{ name: x, path: ./x.so }]
scenarios:
  a: { executor: shared-iterations, vus: 1, iterations: 1, flow: [{ request: { url: 'http://127.0.0.1:1/' } }] }
";
    let dir = dir_with(&[
        ("ok.js", "export default function () {}"),
        ("plugin.yaml", plugin),
        (
            "missing.js",
            "export const options = { plugins: ['x'] }; export default function () {}",
        ),
    ]);
    let mut client = Client::new(dir.path());
    let secret = outside.path().join("secret.yaml");
    let up = format!(
        "../{}/secret.yaml",
        outside.path().file_name().expect("name").to_string_lossy()
    );
    let mut files = vec![
        secret.display().to_string(),
        up.clone(),
        "--help".to_string(),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, dir.path().join("link.yaml")).expect("link");
        files.push("link.yaml".to_string());
    }
    for tool in ["validate_test", "run_test"] {
        for file in &files {
            let (text, error) = client.call(tool, json!({ "file": file }));
            assert!(error && !text.contains("hunter2"), "{file}: {text}");
            assert!(!text.contains("Usage"), "{file}: {text}");
        }
    }
    for wrong in [
        json!({}),
        json!({ "file": 5 }),
        json!({ "file": "ok.js", "out": "x" }),
        json!({ "file": "ok.js", "env": { "A=B": "x" } }),
        json!({ "file": "ok.js", "duration": "--ui" }),
        json!({ "file": "plugin.yaml" }),
    ] {
        let (text, error) = client.call("run_test", wrong.clone());
        assert!(error && !text.starts_with("Exit code 0"), "{wrong}: {text}");
    }
    let (text, _) = client.call("run_test", json!({ "file": "plugin.yaml" }));
    assert!(text.contains("only installed plugins"), "{text}");
    // Results only go into result files, and only in here.
    let write = |to: &str| {
        let outputs = format!("outputs: [{{ type: json, path: '{to}' }}]");
        let test = plugin.replace("plugins: [{ name: x, path: ./x.so }]", &outputs);
        std::fs::write(dir.path().join("out.yaml"), test).expect("write");
    };
    let planted = outside.path().join("planted.json");
    let up = up.replace("secret.yaml", "planted.json");
    for to in [&planted.display().to_string(), &up, "ok.js", ".hidden.json"] {
        write(to);
        let (text, error) = client.call("run_test", json!({ "file": "out.yaml" }));
        assert!(error && text.contains("cannot write"), "{to}: {text}");
    }
    assert!(!planted.exists() && !dir.path().join(".hidden.json").exists());
    let script = std::fs::read_to_string(dir.path().join("ok.js")).expect("read");
    assert_eq!(script, "export default function () {}");
    write("results.json");
    client.call("run_test", json!({ "file": "out.yaml" }));
    assert!(dir.path().join("results.json").exists());
    // Variables are for the test, not for loadr.
    let run = json!({ "file": "missing.js", "env": { "LOADR_PLUGINS_DIR": "/planted" } });
    let (text, error) = client.call("run_test", run);
    assert!(error && text.contains("plugin `x`"), "{text}");
    assert!(!text.contains("/planted"), "{text}");
}

#[test]
fn stops_a_run_that_is_not_wanted_any_more() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/", server.local_addr().expect("address"));
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    std::thread::spawn(move || {
        for connection in server.incoming().flatten() {
            count.fetch_add(1, Relaxed);
            let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
            let _ = (&connection).read(&mut [0; 4096]);
            let _ = (&connection).write_all(answer);
        }
    });
    let script = format!(
        "import {{ sleep }} from 'loadr';
        import http from 'loadr/http';
        export const options = {{ duration: '5m' }};
        export default function () {{ http.get('{url}'); sleep(0.05); }}"
    );
    let dir = dir_with(&[("long.js", &script)]);
    let mut client = Client::new(dir.path());
    let params = json!({ "name": "run_test", "arguments": { "file": "long.js" }, "_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {} } });
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
    client.send(&call.to_string());
    let wait_until = |what: &str, done: &dyn Fn() -> bool| {
        for _ in 0..100 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!("{what}");
    };
    wait_until("the run starts", &|| hits.load(Relaxed) > 3);
    // Meanwhile it answers others.
    let (text, _) = client.call("search_docs", json!({ "query": "thresholds" }));
    assert!(text.contains("yaml/thresholds.md"), "{text}");
    client.send(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#);
    let quiet = || {
        let before = hits.load(Relaxed);
        std::thread::sleep(Duration::from_secs(1));
        hits.load(Relaxed) == before
    };
    wait_until("the run ends", &quiet);
    // A cancelled request gets no answer, so this is the next.
    let (_, error) = client.call("read_docs", json!({ "page": "yaml/thresholds.md" }));
    assert!(!error);

    // The same when the client is gone, even if the server had no time to say so.
    let before = hits.load(Relaxed);
    client.send(&call.to_string());
    wait_until("the run starts", &|| hits.load(Relaxed) > before + 3);
    client.server.kill().expect("kill");
    wait_until("the run ends", &quiet);
}

#[test]
fn knows_the_docs() {
    let dir = dir_with(&[]);
    let mut client = Client::new(dir.path());
    let (text, error) = client.call("search_docs", json!({ "query": "Kafka plugin" }));
    assert!(!error && text.contains("plugins/kafka.md"), "{text}");
    let (text, _) = client.call("search_docs", json!({ "query": "qqqqqq" }));
    assert!(text.contains("yaml/overview.md"), "lists all pages: {text}");
    let (text, error) = client.call("read_docs", json!({ "page": "js/loadr.d.ts" }));
    assert!(!error && text.contains("declare module"), "{text}");
    let (text, error) = client.call("read_docs", json!({ "page": "../../Cargo.toml" }));
    assert!(error && text.contains("no page"), "{text}");
}
