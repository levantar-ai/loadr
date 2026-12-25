const ENGINE: loadr_config::JsRuntime = loadr_config::JsRuntime::V8;

include!("suite/cases.rs");

fn engine_with(script: &str, timeout_ms: u64, memory_mb: u64) -> JsEngine {
    let config = loadr_config::JsConfig {
        file: None,
        script: Some(script.to_string()),
        timeout: Some(loadr_config::Dur::from_millis(timeout_ms)),
        memory_limit_mb: Some(memory_mb),
        engine: Some(ENGINE),
    };
    JsEngine::new(&config, Path::new(".")).expect("engine")
}

#[test]
fn really_runs_on_v8() {
    let mut vu = engine("").instantiate().expect("instantiate");
    // Only V8 has `Error.captureStackTrace` plus WebAssembly.
    let result = vu.eval(
        &mut MockHost::new(),
        "typeof Error.captureStackTrace + typeof WebAssembly",
    );
    assert_eq!(result.expect("eval"), json!("functionobject"));
}

#[test]
fn get_random_values_fills_the_given_view() {
    let mut vu = engine("").instantiate().expect("instantiate");
    let result = vu.eval(
        &mut MockHost::new(),
        "(() => { const all = new Uint8Array(64); const view = all.subarray(32);
           return [crypto.getRandomValues(view) === view, view.some(Boolean),
                   all.subarray(0, 32).some(Boolean)]; })()",
    );
    assert_eq!(result.expect("eval"), json!([true, true, false]));
}

/// tokio moves VUs between workers, including ones older than V8 itself.
#[test]
fn vus_move_between_threads() {
    let (tx, rx) = std::sync::mpsc::channel::<Box<dyn loadr_core::script::VuScript>>();
    let older_than_v8 = std::thread::spawn(move || {
        let mut vu = rx.recv().expect("vu");
        let deep = vu.eval(&mut MockHost::new(), "(function f(){ return f(); })()");
        assert!(
            matches!(&deep, Err(ScriptError::Exception(m)) if m.contains("call stack")),
            "stack limit follows the thread: {deep:?}"
        );
        assert_eq!(
            vu.eval(&mut MockHost::new(), "++n").expect("eval"),
            json!(2)
        );
        vu
    });
    let mut vu = engine("").instantiate().expect("instantiate");
    vu.eval(&mut MockHost::new(), "globalThis.n = 1")
        .expect("eval");
    tx.send(vu).expect("send");
    let mut vu = older_than_v8.join().expect("thread");
    assert_eq!(
        vu.eval(&mut MockHost::new(), "++n").expect("eval"),
        json!(3)
    );
}

#[test]
fn vu_survives_timeout_and_out_of_memory() {
    let engine = engine_with(
        "export function spin() { while (true) {} }
         export function hog() { const a = []; while (true) a.push(new Array(1000).fill(1.5)); }
         export function churn() { while (true) new Array(1000).fill(1.5); }
         export async function spinLater() { await null; while (true) {} }",
        1000,
        16,
    );
    let mut vu = engine.instantiate().expect("instantiate");
    let mut host = MockHost::new();
    for _ in 0..2 {
        for name in ["spin", "churn", "spinLater"] {
            let err = vu.call_function(&mut host, name, &[]).expect_err("spins");
            assert!(matches!(err, ScriptError::Timeout(_)), "{name}: {err:?}");
        }
        let err = vu.call_function(&mut host, "hog", &[]).expect_err("hogs");
        assert!(matches!(err, ScriptError::OutOfMemory), "got: {err:?}");
        assert_eq!(vu.eval(&mut host, "1 + 1").expect("usable"), json!(2));
    }
}

#[test]
fn single_huge_allocation_does_not_abort_the_process() {
    let engine = engine_with(
        "export function hog() { return new Array(3e7).fill(1.5).length; }",
        10_000,
        16,
    );
    let mut vu = engine.instantiate().expect("instantiate");
    let result = vu.call_function(&mut MockHost::new(), "hog", &[]);
    assert!(
        matches!(result, Err(ScriptError::OutOfMemory)),
        "{result:?}"
    );
}

#[test]
fn syntax_errors_name_the_line() {
    let config = loadr_config::JsConfig {
        script: Some("let ok = 1;\nlet = ;".to_string()),
        engine: Some(ENGINE),
        ..Default::default()
    };
    let err = JsEngine::new(&config, Path::new(".")).expect_err("syntax error");
    assert!(err.to_string().contains("test.js:2"), "{err}");
}

/// A project with a local ES module, JSON, and npm packages of each kind.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (path, text) in [
        (
            "tests/lib/math.js",
            "import cfg from '../cfg.json';\nexport const twice = (n) => n * cfg.by;",
        ),
        ("tests/cfg.json", r#"{"by": 2}"#),
        (
            "tests/old.js",
            "const { shout } = require('cjs-pkg'); module.exports = { hey: shout('hey') };",
        ),
        (
            "tests/a.js",
            "import { b } from './b.js'; export const a = () => 'a' + b();",
        ),
        (
            "tests/b.js",
            "import { a } from './a.js'; export const b = () => typeof a;",
        ),
        (
            "node_modules/esm-pkg/package.json",
            r#"{"type":"module","exports":{".":{"require":"./no.cjs","import":"./i.js"},"./sub":"./sub.js"}}"#,
        ),
        ("node_modules/esm-pkg/i.js", "export default 'esm';"),
        ("node_modules/esm-pkg/sub.js", "export const sub = 'sub';"),
        ("node_modules/cjs-pkg/package.json", r#"{"main":"./lib"}"#),
        (
            "node_modules/cjs-pkg/lib/index.js",
            "exports.shout = require('./up').up; exports.env = process.env.NODE_ENV;",
        ),
        (
            "node_modules/cjs-pkg/lib/up.js",
            "exports.up = (s) => s.toUpperCase();",
        ),
        ("node_modules/needs-fs/index.js", "require('fs');"),
        ("package.json", "{}"),
    ] {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
    dir
}

fn run_in(dir: &Path, script: &str) -> Result<serde_json::Value, ScriptError> {
    let config = loadr_config::JsConfig {
        script: Some(script.to_string()),
        engine: Some(ENGINE),
        ..Default::default()
    };
    let engine = JsEngine::new(&config, dir)?;
    engine
        .instantiate()?
        .call_function(&mut MockHost::new(), "default", &[])
}

#[test]
fn imports_files_json_and_npm_packages() {
    let dir = project();
    let result = run_in(
        &dir.path().join("tests"),
        "import { check } from 'loadr';
         import { twice } from './lib/math.js';
         import esm from 'esm-pkg';
         import { sub } from 'esm-pkg/sub';
         import cjs, { shout } from 'cjs-pkg';
         import { hey } from './old';
         import { a } from './a.js';
         export default async () => {
           const late = await import('./lib/math.js');
           const missing = await import('./nope.js').catch((e) => e.message.includes('no such file'));
           return [typeof check, twice(21), esm, sub, shout('x'), cjs.shout === shout, hey, a(),
                   late.twice === twice, missing];
         };",
    );
    assert_eq!(
        result.expect("runs"),
        json!([
            "function",
            42,
            "esm",
            "sub",
            "X",
            true,
            "HEY",
            "afunction",
            true,
            true
        ])
    );
}

#[test]
fn import_failures_say_why() {
    let dir = project();
    let outside = dir.path().parent().expect("parent").join(format!(
        "{}.json",
        dir.path().file_name().expect("name").to_string_lossy()
    ));
    std::fs::write(&outside, "{}").expect("write");
    let escape = format!(
        "../../{}",
        outside.file_name().expect("name").to_string_lossy()
    );
    let read = format!("{:?}", outside);
    for (script, expected) in [
        ("import 'left-pad';".to_string(), "npm install"),
        ("import 'node:fs';".to_string(), "Node.js built-in"),
        ("import 'needs-fs';".to_string(), "Node.js built-in"),
        (format!("import '{escape}';"), "refusing to read outside"),
        (format!("__loadr_load({read});"), "refusing to read outside"),
    ] {
        let err = run_in(&dir.path().join("tests"), &script).expect_err("must fail");
        assert!(err.to_string().contains(expected), "{script}: {err}");
    }
    std::fs::remove_file(outside).expect("clean up");
}

fn eval_all(cases: &[(&str, serde_json::Value)]) {
    let mut vu = engine("").instantiate().expect("instantiate");
    for (code, expected) in cases {
        let result = vu.eval(&mut MockHost::new(), code);
        assert_eq!(&result.expect(code), expected, "{code}");
    }
}

#[test]
fn timers_fire_in_order_while_a_promise_is_awaited() {
    let engine = engine_with(
        "await new Promise((r) => setTimeout(r, 1));
         export async function order() {
           const seen = [];
           const later = (ms, v) => new Promise((r) => setTimeout(() => r(seen.push(v)), ms));
           const every = setInterval(() => seen.push('i'), 8);
           clearTimeout(setTimeout(() => seen.push('cancelled'), 1));
           await Promise.all([later(30, 'c'), later(1, 'a'), later(2, 'b')]);
           clearInterval(every);
           return seen;
         }
         export async function long() { await new Promise((r) => setTimeout(r, 60000)); }
         export function leave() { setTimeout(() => { throw new Error('stale'); }, 0); }
         export async function fails() {
           setTimeout(() => { throw new Error('in timer'); }, 0);
           await new Promise(() => {});
         }",
        500,
        64,
    );
    let mut vu = engine.instantiate().expect("instantiate");
    let mut host = MockHost::new();
    let seen = vu.call_function(&mut host, "order", &[]).expect("order");
    let seen: Vec<&str> = seen
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(&seen[..2], ["a", "b"]);
    assert_eq!(seen.last(), Some(&"c"));
    assert!(seen.contains(&"i"), "{seen:?}");

    let started = std::time::Instant::now();
    let long = vu.call_function(&mut host, "long", &[]);
    assert!(matches!(long, Err(ScriptError::Timeout(_))), "{long:?}");
    assert!(started.elapsed().as_secs() < 5);

    let fails = vu.call_function(&mut host, "fails", &[]);
    assert!(
        matches!(&fails, Err(ScriptError::Exception(m)) if m.contains("in timer")),
        "{fails:?}"
    );
    // A timer left behind by one call does not leak into the next.
    vu.call_function(&mut host, "leave", &[]).expect("leave");
    vu.call_function(&mut host, "order", &[]).expect("order");
}

#[test]
fn buffer_and_text_encoding() {
    eval_all(&[
        ("Buffer.from('héllo').toString('base64')", json!("aMOpbGxv")),
        ("Buffer.from('aMOpbGxv', 'base64').toString()", json!("héllo")),
        (
            "Buffer.concat([Buffer.from('ff', 'hex'), Buffer.alloc(1)]).length",
            json!(2),
        ),
        ("Buffer.from('a') instanceof Uint8Array", json!(true)),
        ("[...new TextEncoder().encode('é')]", json!([195, 169])),
        (
            "new TextDecoder().decode(new Uint8Array([0xef, 0xbb, 0xbf, 195, 169]))",
            json!("é"),
        ),
        (
            "(() => { try { new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([255])); }
               catch (e) { return e.name; } })()",
            json!("TypeError"),
        ),
    ]);
}

#[test]
fn urls_and_events() {
    eval_all(&[
        (
            "(() => { const u = new URL('../b?x=1#h', 'https://u:p@Example.com:8443/a/c/');
               const q = u.searchParams; q.append('y', 'a b'); q.set('x', '2');
               return [u.href, u.host, u.port, u.origin, u.hash]; })()",
            json!([
                "https://u:p@example.com:8443/a/b?x=2&y=a+b#h",
                "example.com:8443",
                "8443",
                "https://example.com:8443",
                "#h"
            ]),
        ),
        (
            "(() => { const u = new URL('http://h/?a=1'); const q = u.searchParams;
               u.search = '?a=2&a=3'; u.pathname = '/p q'; return [q.getAll('a'), `${u}`]; })()",
            json!([["2", "3"], "http://h/p%20q?a=2&a=3"]),
        ),
        (
            "[...new URLSearchParams({ a: 1, b: '&' })].concat([`${new URLSearchParams([['k', 'é']])}`])",
            json!([["a", "1"], ["b", "&"], "k=%C3%A9"]),
        ),
        ("[URL.canParse('nope'), URL.canParse('a:b')]", json!([false, true])),
        (
            "(() => { let n = 0; const t = new EventTarget(); const add = () => n++;
               t.addEventListener('x', add); t.addEventListener('x', add);
               t.addEventListener('x', { handleEvent: (e) => (n += e.type.length * 10) }, { once: true });
               t.dispatchEvent(new Event('x')); t.dispatchEvent(new Event('x')); return n; })()",
            json!(12),
        ),
    ]);
}

#[test]
fn node_buffer_can_be_imported_and_required() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("c.cjs"),
        "module.exports = require('node:buffer').Buffer;",
    )
    .expect("write");
    let config = loadr_config::JsConfig {
        file: None,
        script: Some(
            "import { Buffer as A } from 'buffer'; import B from './c.cjs';
             export const same = () => A === B && A === globalThis.Buffer;"
                .to_string(),
        ),
        timeout: None,
        memory_limit_mb: None,
        engine: Some(ENGINE),
    };
    let engine = JsEngine::new(&config, dir.path()).expect("engine");
    let mut vu = engine.instantiate().expect("instantiate");
    let same = vu.call_function(&mut MockHost::new(), "same", &[]);
    assert_eq!(same.expect("same"), json!(true));
}

#[test]
fn typescript_runs_and_imports_typescript() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (name, content) in [
        (
            "t.ts",
            "import { add } from './lib/add.js'; import { Kind } from './lib/kind';
             import type { Gone } from './lib/not-there';
             export const total = (extra: number): number => add(1, extra) + Kind.Two;
             export function fails(): never { throw new Error('here' as string); }",
        ),
        (
            "lib/add.ts",
            "export const add = <T extends number>(a: T, b: T) => a + b;",
        ),
        ("lib/kind.ts", "export enum Kind { One = 1, Two }"),
    ] {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write");
    }
    let config = loadr_config::JsConfig {
        file: Some("t.ts".into()),
        script: None,
        timeout: None,
        memory_limit_mb: None,
        engine: Some(ENGINE),
    };
    let engine = JsEngine::new(&config, dir.path()).expect("engine");
    let mut vu = engine.instantiate().expect("instantiate");
    let total = vu.call_function(&mut MockHost::new(), "total", &[json!(4)]);
    assert_eq!(total.expect("total"), json!(7));
    let error = vu.call_function(&mut MockHost::new(), "fails", &[]);
    let error = error.expect_err("fails").to_string();
    assert!(error.contains("t.ts:4"), "keeps line numbers: {error}");
}

#[test]
fn node_modules_can_be_imported_and_required() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("c.cjs"),
        "const util = require('util'), { Transform } = require('node:stream');
         class Upper extends Transform { _transform(c, e, done) { done(null, String(c).toUpperCase()); } }
         module.exports = () => new Promise((resolve) => {
           const out = [], up = new Upper();
           up.on('data', (c) => out.push(String(c)));
           up.on('end', () => resolve(util.format('%s-%d', out.join(''), 7)));
           up.write('a'); up.end('b');
         });",
    )
    .expect("write");
    let config = loadr_config::JsConfig {
        file: None,
        script: Some(
            "import crypto, { createHash, createHmac, timingSafeEqual } from 'node:crypto';
             import { EventEmitter } from 'events'; import path from 'path';
             import assert from 'assert'; import run from './c.cjs';
             export const stream = () => run();
             export function sync() {
               const seen = []; const e = new EventEmitter();
               e.once('x', (v) => seen.push(v)); e.emit('x', 1); e.emit('x', 2);
               assert.deepStrictEqual(seen, [1]);
               const n = crypto.randomInt(5, 7);
               return [
                 createHash('sha256').update('a').update('bc').digest('hex').slice(0, 8),
                 createHmac('SHA256', 'key').update('msg').digest().length,
                 timingSafeEqual(Buffer.from('a'), Buffer.from('a')),
                 path.join('/a', '../b'), n === 5 || n === 6, crypto.randomUUID().length,
               ];
             }"
            .to_string(),
        ),
        timeout: None,
        memory_limit_mb: None,
        engine: Some(ENGINE),
    };
    let engine = JsEngine::new(&config, dir.path()).expect("engine");
    let mut vu = engine.instantiate().expect("instantiate");
    let mut call = |name| {
        vu.call_function(&mut MockHost::new(), name, &[])
            .expect(name)
    };
    assert_eq!(call("stream"), json!("AB-7"));
    assert_eq!(call("sync"), json!(["ba7816bf", 32, true, "/b", true, 36]));
}

fn devtools_engine(script: &str, devtools: loadr_js::DevTools) -> JsEngine {
    let config = loadr_config::JsConfig {
        file: None,
        script: Some(script.to_string()),
        timeout: None,
        memory_limit_mb: None,
        engine: Some(ENGINE),
    };
    JsEngine::new(&config, std::path::Path::new("."))
        .expect("engine")
        .with_devtools(devtools)
}

#[test]
fn profile_finds_the_slow_line_across_calls_and_threads() {
    let profile = std::sync::Arc::new(loadr_js::Profile::default());
    let engine = devtools_engine(
        "export function f() {\n  let n = 0;\n  const end = Date.now() + 60; sleep(0.2);\n\
         while (Date.now() < end) { for (let i = 0; i < 1e5; i++) n += Math.sqrt(i); }\n\
         return n > 0; }",
        loadr_js::DevTools::Profile(profile.clone()),
    );
    let mut vu = engine.instantiate().expect("instantiate");
    // V8 blames the next line while it first compiles the loop, in call one.
    for _ in 0..5 {
        std::thread::scope(|scope| {
            scope.spawn(|| vu.call_function(&mut MockHost::new(), "f", &[]).expect("f"));
        });
    }
    let (share, place) = profile.slowest_lines(1).remove(0);
    assert!(share > 0.5 && place.contains(":4 f"), "{share} {place}");
    let json: serde_json::Value = serde_json::from_str(&profile.to_json()).expect("json");
    let samples = json["samples"].as_array().expect("samples").len();
    assert_eq!(
        json["timeDeltas"].as_array().expect("deltas").len(),
        samples
    );
    assert!(
        json["endTime"].as_i64().expect("end") > 250_000,
        "every call counts"
    );
}

#[test]
fn debugger_pauses_inspects_and_resumes() {
    use tungstenite::Message;
    assert!(loadr_js::Inspector::start("0.0.0.0:0".parse().expect("addr")).is_err());
    let inspector =
        loadr_js::Inspector::start("127.0.0.1:0".parse().expect("addr")).expect("start");
    let url = inspector.url();
    let addr = url["ws://".len()..]
        .split('/')
        .next()
        .expect("addr")
        .to_string();

    let foreign_host = {
        use std::io::{Read as _, Write as _};
        let mut stream = std::net::TcpStream::connect(&addr).expect("connect");
        stream
            .write_all(b"GET /json HTTP/1.1\r\nHost: evil.example:9229\r\n\r\n")
            .expect("write");
        let mut reply = String::new();
        stream.read_to_string(&mut reply).expect("read");
        reply
    };
    assert!(foreign_host.starts_with("HTTP/1.1 403"), "{foreign_host}");

    let vu = std::thread::spawn(move || {
        let engine = devtools_engine(
            "export function f() {\n  const secret = 41;\n  debugger;\n  return secret + 1;\n}",
            loadr_js::DevTools::Inspect(inspector),
        );
        let mut vu = engine.instantiate().expect("instantiate");
        vu.call_function(&mut MockHost::new(), "f", &[]).expect("f")
    });

    let stream = std::net::TcpStream::connect(&addr).expect("connect");
    let (mut socket, _) = tungstenite::client(url.as_str(), stream).expect("handshake");
    // Send a command, or just wait, until a message satisfies `found`.
    let mut talk = |command: Option<serde_json::Value>,
                    found: &dyn Fn(&serde_json::Value) -> bool| {
        if let Some(command) = command {
            socket
                .send(Message::text(command.to_string()))
                .expect("send");
        }
        loop {
            let message = socket.read().expect("read").into_text().expect("text");
            let message: serde_json::Value = serde_json::from_str(&message).expect("json");
            if found(&message) {
                return message;
            }
        }
    };
    let paused = |m: &serde_json::Value| m["method"] == "Debugger.paused";
    talk(Some(json!({"id": 1, "method": "Runtime.enable"})), &|m| {
        m["id"] == 1
    });
    talk(Some(json!({"id": 2, "method": "Debugger.enable"})), &|m| {
        m["id"] == 2
    });
    // Stops on the first line, then at the `debugger` statement.
    talk(
        Some(json!({"id": 3, "method": "Runtime.runIfWaitingForDebugger"})),
        &paused,
    );
    let stop = talk(Some(json!({"id": 4, "method": "Debugger.resume"})), &paused);
    let frame = &stop["params"]["callFrames"][0];
    assert_eq!(frame["location"]["lineNumber"], 2);
    let value = talk(
        Some(json!({"id": 5, "method": "Debugger.evaluateOnCallFrame",
                    "params": {"callFrameId": frame["callFrameId"], "expression": "secret"}})),
        &|m| m["id"] == 5,
    );
    assert_eq!(value["result"]["result"]["value"], 41);
    // Closing the debugger lets the script run on.
    socket.close(None).expect("close");
    assert_eq!(vu.join().expect("vu"), json!(42));
}

#[test]
fn engine_is_chosen_by_what_the_script_imports() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.js"), "export default 1;").expect("write");
    // Only V8 has timers.
    let body = "export default () => typeof setTimeout === 'function';";
    let on_v8 = |import: &str, engine| {
        let config = loadr_config::JsConfig {
            file: None,
            script: Some(format!("{import}\n{body}")),
            timeout: None,
            memory_limit_mb: None,
            engine,
        };
        let engine = JsEngine::new(&config, dir.path()).expect("engine");
        let mut vu = engine.instantiate().expect("instantiate");
        vu.call_function(&mut MockHost::new(), "default", &[])
            .expect("call")
    };
    assert_eq!(on_v8("import a from './a.js';", None), json!(true));
    assert_eq!(on_v8("import { check } from 'loadr';", None), json!(false));
    assert_eq!(on_v8("import 'k6/http';", None), json!(false));
    assert_eq!(on_v8("", Some(ENGINE)), json!(true));
}
