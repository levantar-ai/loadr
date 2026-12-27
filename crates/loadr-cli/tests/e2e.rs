//! End-to-end tests driving the real `loadr` binary against in-repo servers.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_loadr");

fn write_test(dir: &std::path::Path, name: &str, yaml: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, yaml).expect("write test yaml");
    path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_run_produces_metrics_and_passes() {
    let server = loadr_testserver::HttpTestServer::spawn()
        .await
        .expect("server");
    let dir = tempfile::tempdir().expect("tmp");
    let yaml = format!(
        r#"
name: e2e-standalone
defaults:
  http: {{ base_url: {base} }}
scenarios:
  hit:
    executor: shared-iterations
    vus: 4
    iterations: 30
    flow:
      - request:
          name: json
          url: /json
          extract:
            - {{ type: jsonpath, name: token, expression: "$.token" }}
          checks:
            - {{ type: status, equals: 200 }}
            - {{ type: jsonpath, name: has items, expression: "$.items[0].id", equals: 1 }}
      - request:
          name: echo token
          method: POST
          url: /echo
          body: "tok=${{token}}"
          checks:
            - {{ type: body_contains, value: tok-123 }}
thresholds:
  http_reqs: [ "count==60" ]
  checks: [ "rate>0.99" ]
  http_req_failed: [ "rate<0.01" ]
"#,
        base = server.base_url()
    );
    let test = write_test(dir.path(), "t.yaml", &yaml);
    let summary_path = dir.path().join("summary.json");
    let junit_path = dir.path().join("junit.xml");

    let output = Command::new(BIN)
        .args([
            "run",
            "--quiet",
            "--summary-export",
            summary_path.to_str().expect("path"),
            "--junit",
            junit_path.to_str().expect("path"),
            test.to_str().expect("path"),
        ])
        .output()
        .expect("run loadr");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "expected success.\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("http_req_duration"),
        "summary missing metrics: {stdout}"
    );
    assert!(stdout.contains("✓"), "summary missing checks: {stdout}");

    let summary: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&summary_path).expect("summary file"))
            .expect("summary json");
    assert_eq!(summary["thresholds_passed"], serde_json::json!(true));
    let reqs = summary["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|m| m["metric"] == "http_reqs")
        .expect("http_reqs");
    assert_eq!(reqs["agg"]["sum"], serde_json::json!(60.0));

    // JUnit report: well-formed, names the suite, and reports the thresholds as
    // a green testsuite that any CI test panel can ingest.
    let junit = std::fs::read_to_string(&junit_path).expect("junit file");
    assert!(junit.starts_with("<?xml version=\"1.0\""), "junit: {junit}");
    assert!(junit.contains("<testsuites name=\"loadr: e2e-standalone\""));
    assert!(junit.contains("<testsuite name=\"thresholds\""));
    assert!(junit.contains("classname=\"threshold\""));
    assert!(junit.contains("</testsuites>"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn threshold_failure_exits_99() {
    let server = loadr_testserver::HttpTestServer::spawn()
        .await
        .expect("server");
    let dir = tempfile::tempdir().expect("tmp");
    let yaml = format!(
        r#"
scenarios:
  s:
    executor: per-vu-iterations
    vus: 1
    iterations: 3
    flow: [ {{ request: {{ url: {base}/delay/30 }} }} ]
thresholds:
  http_req_duration: [ "max<1" ]
"#,
        base = server.base_url()
    );
    let test = write_test(dir.path(), "t.yaml", &yaml);
    let output = Command::new(BIN)
        .args(["run", "--quiet", test.to_str().expect("path")])
        .output()
        .expect("run loadr");
    assert_eq!(
        output.status.code(),
        Some(99),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_control_while_if_repeat() {
    // while/if conditions are JS — exercise them through the real engine.
    let server = loadr_testserver::HttpTestServer::spawn()
        .await
        .expect("server");
    let dir = tempfile::tempdir().expect("tmp");
    let yaml = format!(
        r#"
defaults:
  http: {{ base_url: {base} }}
js: {{ script: "" }}
metrics:
  loops: {{ kind: counter }}
scenarios:
  s:
    executor: shared-iterations
    vus: 1
    iterations: 1
    flow:
      - js: "session.vars.n = 0"
      - while:
          condition: "Number(session.vars.n) < 3"
          steps:
            - request: {{ name: loop, url: /json, checks: [ {{ type: status, equals: 200 }} ] }}
            - js: "session.vars.n = Number(session.vars.n) + 1; session.counterAdd('loops', 1)"
      - if:
          condition: "Number(session.vars.n) === 3"
          then:
            - request: {{ name: done, url: /headers, checks: [ {{ type: status, equals: 200 }} ] }}
          else:
            - request: {{ name: never, url: /status/500 }}
      - repeat:
          times: 2
          steps:
            - request: {{ name: twice, url: /json }}
thresholds:
  loops: [ "count==3" ]
  checks: [ "rate>0.99" ]
"#,
        base = server.base_url()
    );
    let test = dir.path().join("t.yaml");
    std::fs::write(&test, yaml).expect("write");
    let summary = dir.path().join("s.json");
    let output = Command::new(BIN)
        .args([
            "run",
            "--quiet",
            "--summary-export",
            summary.to_str().expect("p"),
            test.to_str().expect("p"),
        ])
        .output()
        .expect("run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "flow control run failed.\nstdout: {stdout}\nstderr: {stderr}"
    );
    let s: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&summary).expect("summary")).expect("json");
    // 1 iteration: 3 loop reqs + 1 done + 2 repeat = 6 http_reqs; loops==3.
    let reqs = s["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|m| m["metric"] == "http_reqs")
        .expect("http_reqs");
    assert_eq!(reqs["agg"]["sum"], serde_json::json!(6.0));
    assert_eq!(s["thresholds_passed"], serde_json::json!(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn javascript_lifecycle_run() {
    let server = loadr_testserver::HttpTestServer::spawn()
        .await
        .expect("server");
    let dir = tempfile::tempdir().expect("tmp");
    std::fs::write(
        dir.path().join("script.js"),
        r#"
import http from 'k6/http';
import { check } from 'k6';
import { Counter } from 'k6/metrics';

const visits = new Counter('visits');

export function setup() {
  const res = http.get('/json');
  return { token: res.json().token };
}

export default function (data) {
  const res = http.get('/echo?from=js', { headers: { 'X-Token': data.token } });
  check(res, {
    'status 200': (r) => r.status === 200,
    'token forwarded': (r) => r.body.includes('tok-123'),
  });
  visits.add(1);
}
"#,
    )
    .expect("write script");
    let yaml = format!(
        r#"
defaults:
  http: {{ base_url: {base} }}
js: {{ file: script.js }}
scenarios:
  scripted:
    executor: per-vu-iterations
    vus: 2
    iterations: 5
    exec: default
thresholds:
  visits: [ "count==10" ]
  checks: [ "rate>0.99" ]
"#,
        base = server.base_url()
    );
    let test = write_test(dir.path(), "t.yaml", &yaml);
    let output = Command::new(BIN)
        .args(["run", "--quiet", test.to_str().expect("path")])
        .output()
        .expect("run loadr");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("visits"), "custom metric missing: {stdout}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn report_renders_html() {
    let server = loadr_testserver::HttpTestServer::spawn()
        .await
        .expect("server");
    let dir = tempfile::tempdir().expect("tmp");
    let yaml = format!(
        r#"
name: report-demo
scenarios:
  s:
    executor: per-vu-iterations
    vus: 1
    iterations: 2
    flow: [ {{ request: {{ url: {base}/json, checks: [ {{ type: status, equals: 200 }} ] }} }} ]
"#,
        base = server.base_url()
    );
    let test = write_test(dir.path(), "t.yaml", &yaml);
    let summary = dir.path().join("s.json");
    let html = dir.path().join("report.html");
    let run = Command::new(BIN)
        .args([
            "run",
            "--quiet",
            "--summary-export",
            summary.to_str().expect("p"),
            test.to_str().expect("p"),
        ])
        .output()
        .expect("run");
    assert!(run.status.success());
    let report = Command::new(BIN)
        .args([
            "report",
            summary.to_str().expect("p"),
            "-o",
            html.to_str().expect("p"),
        ])
        .output()
        .expect("report");
    assert!(report.status.success());
    let content = std::fs::read_to_string(&html).expect("html");
    assert!(content.contains("report-demo"));
    assert!(content.contains("PASSED"));
    assert!(content.contains("http_req_duration"));
}

#[test]
fn convert_jmx_output_validates() {
    let jmx = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../loadr-convert/tests/data");
    let sample = std::fs::read_dir(&jmx)
        .expect("convert test data")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.extension().and_then(|e| e.to_str()) == Some("jmx"))
        .expect("a .jmx sample");
    let dir = tempfile::tempdir().expect("tmp");
    let out = dir.path().join("converted.yaml");
    let convert = Command::new(BIN)
        .args([
            "convert",
            sample.to_str().expect("p"),
            "-o",
            out.to_str().expect("p"),
        ])
        .output()
        .expect("convert");
    assert!(
        convert.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&convert.stderr)
    );
    let validate = Command::new(BIN)
        .args(["validate", "--no-check-files", out.to_str().expect("p")])
        .output()
        .expect("validate");
    assert!(
        validate.status.success(),
        "converted plan invalid: {}",
        String::from_utf8_lossy(&validate.stderr)
    );
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Read controller stderr until both listen addresses are known.
fn parse_controller_addrs(child: &mut Child) -> (String, String) {
    let stderr = child.stderr.take().expect("controller stderr");
    let mut reader = BufReader::new(stderr);
    let mut grpc = None;
    let mut ui = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut line = String::new();
    while (grpc.is_none() || ui.is_none()) && std::time::Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Some(rest) = line.split("controller listening on ").nth(1) {
            grpc = rest.split_whitespace().next().map(str::to_string);
        }
        if let Some(rest) = line.split("web UI at http://").nth(1) {
            ui = rest
                .trim()
                .trim_end_matches('/')
                .split('/')
                .next()
                .map(str::to_string);
        }
    }
    // Keep draining in the background so the child never blocks on stderr.
    std::thread::spawn(move || {
        let mut sink = String::new();
        while reader.read_line(&mut sink).unwrap_or(0) > 0 {
            sink.clear();
        }
    });
    (grpc.expect("grpc addr"), ui.expect("ui addr"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn distributed_controller_and_agents_via_binary() {
    let server = loadr_testserver::HttpTestServer::spawn()
        .await
        .expect("server");
    let dir = tempfile::tempdir().expect("tmp");

    let mut controller = ChildGuard(
        Command::new(BIN)
            .args([
                "controller",
                "--bind",
                "127.0.0.1:0",
                "--ui-bind",
                "127.0.0.1:0",
                "--storage-dir",
                dir.path().join("ctrl").to_str().expect("p"),
            ])
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn controller"),
    );
    let (grpc_addr, ui_addr) = parse_controller_addrs(&mut controller.0);

    let mut agents = Vec::new();
    for i in 0..2 {
        agents.push(ChildGuard(
            Command::new(BIN)
                .args([
                    "agent",
                    "--join",
                    &grpc_addr,
                    "--name",
                    &format!("e2e-agent-{i}"),
                    "--work-dir",
                    dir.path().join(format!("agent{i}")).to_str().expect("p"),
                ])
                .stderr(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .expect("spawn agent"),
        ));
    }

    // Wait for both agents to register.
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http::<http_body_util::Full<bytes::Bytes>>();
    let agents_url: hyper::Uri = format!("http://{ui_addr}/api/agents").parse().expect("uri");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let response = client.get(agents_url.clone()).await;
        if let Ok(response) = response {
            use http_body_util::BodyExt as _;
            let body = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            let count = value.as_array().map(|a| a.len()).unwrap_or(0);
            if count >= 2 {
                break;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "agents never registered"
        );
    }

    // Submit a run through `loadr run --controller`.
    let yaml = format!(
        r#"
name: e2e-distributed
scenarios:
  fleet:
    executor: shared-iterations
    vus: 4
    iterations: 40
    graceful_stop: 2s
    flow:
      - request:
          url: {base}/json
          checks: [ {{ type: status, equals: 200 }} ]
thresholds:
  http_reqs: [ "count==40" ]
  checks: [ "rate>0.99" ]
"#,
        base = server.base_url()
    );
    let test = write_test(dir.path(), "dist.yaml", &yaml);
    let summary_path = dir.path().join("dist-summary.json");
    let run = Command::new(BIN)
        .args([
            "run",
            "--controller",
            &ui_addr,
            "--summary-export",
            summary_path.to_str().expect("p"),
            test.to_str().expect("p"),
        ])
        .output()
        .expect("remote run");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success(),
        "distributed run failed.\nstdout: {stdout}\nstderr: {stderr}"
    );

    let summary: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&summary_path).expect("summary"))
            .expect("summary json");
    assert_eq!(summary["thresholds_passed"], serde_json::json!(true));
    let reqs = summary["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|m| m["metric"] == "http_reqs")
        .expect("http_reqs");
    assert_eq!(
        reqs["agg"]["sum"],
        serde_json::json!(40.0),
        "exact iteration split across 2 agents"
    );
    // Both agents contributed (instance tags in the snapshot series).
    let instances: std::collections::BTreeSet<&str> = summary["snapshot"]["series"]
        .as_array()
        .expect("series")
        .iter()
        .filter_map(|s| s["tags"]["instance"].as_str())
        .collect();
    assert!(
        instances.len() >= 2,
        "expected both agents in series tags, got {instances:?}"
    );

    // The script's imports travel from here to the agents, including packages
    // installed above the plan; this one exceeds gRPC's default 4 MiB.
    let load = dir.path().join("project/load");
    for (path, content) in [
        ("lib/two.js", "export default 2;".to_string()),
        ("lib/four.txt", "4".to_string()),
        (
            "script.js",
            "import two from './lib/two.js'; import three from 'three';
             const four = open('./lib/four.txt');
             export default function () {
               if (two + three !== 5 || four !== '4') throw new Error('wrong files');
               check(null, { shipped: () => true });
             }"
            .to_string(),
        ),
        (
            "../node_modules/three/index.js",
            format!("/*{}*/ module.exports = 3;", "x".repeat(5 << 20)),
        ),
    ] {
        let path = load.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write");
    }
    let test = write_test(
        &load,
        "npm.yaml",
        r#"
name: e2e-distributed-npm
js: { engine: v8, file: ./script.js }
scenarios:
  s: { executor: shared-iterations, vus: 2, iterations: 4, exec: default }
thresholds:
  checks: [ "count==4" ]
"#,
    );
    let run = Command::new(BIN)
        .args(["run", "--controller", &ui_addr])
        .arg(&test)
        .output()
        .expect("remote run");
    assert!(
        run.status.success(),
        "distributed npm run failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    // How it ended on the agents is how it ends here.
    for (script, code) in [
        ("exec.test.abort('enough')", 108),
        ("exec.test.fail('bad')", 110),
    ] {
        let script = format!(
            "import exec from 'loadr/execution';
            export const options = {{ iterations: 2, vus: 2 }};
            export default () => {script};"
        );
        let test = write_test(&load, "ends.js", &script);
        let mut run = Command::new(BIN)
            .args(["run", "--quiet", "--controller", &ui_addr])
            .arg(&test)
            .stdout(Stdio::null())
            .spawn()
            .expect("remote run");
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = run.try_wait().expect("wait") {
                break status.code();
            }
            if std::time::Instant::now() > deadline {
                let _ = run.kill();
                panic!("{script} never ended");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(status, Some(code), "{script}");
    }
}

#[test]
fn profile_flag_reports_slow_lines_and_writes_a_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("s.ts"),
        "export default function (): void {\n  let n: number = 0;\n\
         for (let i = 0; i < 2e7; i++) n += Math.sqrt(i);\n  if (n < 0) throw n;\n}",
    )
    .unwrap();
    let yaml = "js: { file: ./s.ts }\nscenarios:\n  s: { executor: per-vu-iterations, vus: 1, \
                iterations: 2, exec: default }\n";
    let test = write_test(dir.path(), "t.yaml", yaml);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_loadr"))
            .arg("run")
            .arg(&test)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let output = run(&["--profile", "out.cpuprofile"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("s.ts:3 default"), "{stderr}");
    let profile = std::fs::read_to_string(dir.path().join("out.cpuprofile")).unwrap();
    assert!(profile.contains("timeDeltas"));

    let output = run(&["--inspect=0.0.0.0:0"]);
    assert!(!output.status.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn script_runs_on_its_own() {
    let server = loadr_testserver::HttpTestServer::spawn()
        .await
        .expect("server");
    let dir = tempfile::tempdir().expect("tmp");
    std::fs::write(
        dir.path().join("users.json"),
        r#"[{"n":"ada"},{"n":"bob"}]"#,
    )
    .expect("write");
    let script = r#"
import http from 'loadr/http';
import { check } from 'loadr';
import { SharedArray } from 'loadr/data';
import { Counter } from 'loadr/metrics';
import exec from 'loadr/execution';

const users: { n: string }[] = new SharedArray('users', () => JSON.parse(open('users.json')));
const seen = new Counter('seen');
export const options = {
  scenarios: {
    shop: { executor: 'shared-iterations', vus: 2, iterations: 6, exec: 'shop' },
  },
  thresholds: { checks: ['rate==1'], seen: ['count==6'], 'http_reqs{kind:batch}': ['count==60'] },
};

export function shop() {
  const base = __ENV.BASE;
  const jar = http.cookieJar();
  const fresh = Object.keys(jar.cookiesForURL(base)).length === 0;
  jar.set(base, 'user', users[exec.scenario.iterationInTest % users.length].n);
  const user = jar.cookiesForURL(base).user[0];
  jar.set(base, 'safe', '1', { secure: true });
  const { body } = http.get(`${base}/cookies`, { cookies: { user: { value: 'eve', replace: true } } });
  check(body, {
    'cookie replaced once': () => body.includes('eve') && !body.includes(user) && !body.includes('safe'),
    'jar keeps its own': () => jar.cookiesForURL(base).user[0] === user
      && jar.cookiesForURL(base.replace('http:', 'https:')).safe[0] === '1',
  });
  const started = Date.now();
  const all = http.batch(
    Array.from({ length: 10 }, () => ['GET', `${base}/delay/200`, null, { tags: { kind: 'batch' } }])
  );
  check(all, {
    'all fine': (all) => all.every((r) => r.status === 200),
    'in parallel': () => Date.now() - started < 1800,
    'no cookies from the last iteration': () => fresh,
  });
  seen.add(1);
}

export function handleSummary(data) {
  const failed = data.root_group.checks.filter((c) => c.fails).map((c) => c.name);
  const { checks, seen, 'http_reqs{kind:batch}': batch } = data.metrics;
  const counts = [checks.values.rate, seen.values.count, batch.values.count];
  return {
    stdout: `iterations: ${data.metrics.iterations.values.count}, ${counts}, failed: ${failed}\n`,
    [`${__ENV.OUT}/summary.json`]: JSON.stringify(data.metrics.seen),
  };
}
"#;
    let test = write_test(dir.path(), "shop.ts", script);
    let output = Command::new(BIN)
        .args([
            "run",
            "--quiet",
            "-e",
            &format!("BASE={}", server.base_url()),
        ])
        .args(["-e", &format!("OUT={}", dir.path().display())])
        .arg(&test)
        .output()
        .expect("run loadr");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert_eq!(
        stdout, "iterations: 6, 1,6,60, failed: \n",
        "stderr: {stderr}"
    );
    let written = std::fs::read_to_string(dir.path().join("summary.json")).expect("summary file");
    let seen: serde_json::Value = serde_json::from_str(&written).expect("json");
    assert_eq!(seen["values"]["count"], serde_json::json!(6));
    assert_eq!(
        seen["thresholds"]["count==6"]["ok"],
        serde_json::json!(true)
    );

    // The command line replaces the script's own load, and a script can stop
    // the whole test.
    let script = "import exec from 'loadr/execution';
        export const options = { stages: [{ duration: '1h', target: 5 }] };
        export default () => { if (__ITER === 2) exec.test.abort('enough'); }";
    let test = write_test(dir.path(), "abort.js", script);
    let output = Command::new(BIN)
        .args(["run", "--quiet", "--no-color", "--vus=1", "--duration=20s"])
        .arg(&test)
        .output()
        .expect("run loadr");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(108), "stdout: {stdout}");
    assert!(stdout.contains("enough"), "stdout: {stdout}");
    assert!(!stdout.contains('\x1b'), "stdout: {stdout}");

    // `validate` reads scripts too, and names what is missing.
    let test = write_test(dir.path(), "none.js", "export function other() {}");
    let output = Command::new(BIN)
        .args(["validate"])
        .arg(&test)
        .output()
        .expect("validate");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("does not export"), "stderr: {stderr}");
}
