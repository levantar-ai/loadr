const ENGINE: loadr_config::JsRuntime = loadr_config::JsRuntime::V8;

include!("suite/cases.rs");

use hmac::{KeyInit as _, Mac as _, SimpleHmac};

fn engine_with(script: &str, timeout_ms: u64, memory_mb: u64) -> JsEngine {
    let config = loadr_config::JsConfig {
        file: None,
        script: Some(script.to_string()),
        timeout: Some(loadr_config::Dur::from_millis(timeout_ms)),
        memory_limit_mb: Some(memory_mb),
        engine: Some(ENGINE),
        standalone: false,
        ..Default::default()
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
    let script = "export function spin() { while (true) {} }
         export function hog() { const a = []; while (true) a.push(new Array(1000).fill(1.5)); }
         export function churn() { while (true) new Array(1000).fill(1.5); }
         export async function spinLater() { await null; while (true) {} }";
    let mut vu = engine_with(script, 1000, 16)
        .instantiate()
        .expect("instantiate");
    // A busy machine may need seconds to fill the heap.
    let mut patient = engine_with(script, 30_000, 16)
        .instantiate()
        .expect("instantiate");
    let mut host = MockHost::new();
    for _ in 0..2 {
        for name in ["spin", "churn", "spinLater"] {
            let err = vu.call_function(&mut host, name, &[]).expect_err("spins");
            assert!(matches!(err, ScriptError::Timeout(_)), "{name}: {err:?}");
        }
        let err = patient.call_function(&mut host, "hog", &[]);
        let err = err.expect_err("hogs");
        assert!(matches!(err, ScriptError::OutOfMemory), "got: {err:?}");
        for vu in [&mut vu, &mut patient] {
            assert_eq!(vu.eval(&mut host, "1 + 1").expect("usable"), json!(2));
        }
    }
}

/// Runs `call(i)` for enough VUs at once that each isolate has `per_isolate`.
fn crowd(
    engine: &JsEngine,
    per_isolate: usize,
    call: impl Fn(usize, Box<dyn loadr_core::script::VuScript>, MockHost) + Sync,
) {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let vus: Vec<_> = (0..2 * cores * per_isolate)
        .map(|_| engine.instantiate().expect("instantiate"))
        .collect();
    std::thread::scope(|scope| {
        for (i, vu) in vus.into_iter().enumerate() {
            let mut host = MockHost::new();
            host.slow = true;
            let call = &call;
            scope.spawn(move || call(i, vu, host));
        }
    });
}

#[test]
fn vus_that_share_an_isolate_wait_without_holding_each_other_up() {
    let engine = engine(
        "let mine;
         export async function work(id) {
           mine = globalThis.id = id;
           const seen = [];
           const later = Promise.resolve().then(() => seen.push(globalThis.id));
           sleep(0.4);
           seen.push(mine, globalThis.id);
           await later;
           return seen;
         }",
    );
    let started = std::time::Instant::now();
    crowd(&engine, 8, |i, mut vu, mut host| {
        let seen = vu.call_function(&mut host, "work", &[json!(i)]);
        assert_eq!(seen.expect("work"), json!([i, i, i]));
    });
    // One after the other they would take 3.2 s.
    assert!(started.elapsed().as_secs_f64() < 2.4);
}

#[test]
fn a_timeout_only_hits_the_vu_that_is_late() {
    let config = loadr_config::JsConfig {
        script: Some(
            "export function late() { sleep(1.5); while (true) {} }
             export function quick() { sleep(0.01); return 1; }"
                .to_string(),
        ),
        timeout: Some(loadr_config::Dur::from_millis(1000)),
        engine: Some(ENGINE),
        ..Default::default()
    };
    let engine = JsEngine::new(&config, Path::new(".")).expect("engine");
    let first = 2 * std::thread::available_parallelism().map_or(4, |n| n.get());
    crowd(&engine, 2, |i, mut vu, mut host| {
        if i < first {
            let late = vu.call_function(&mut host, "late", &[]);
            assert!(matches!(late, Err(ScriptError::Timeout(_))), "{late:?}");
        } else {
            let started = std::time::Instant::now();
            while started.elapsed().as_secs_f64() < 2.0 {
                let quick = vu.call_function(&mut host, "quick", &[]);
                assert_eq!(quick.expect("quick"), json!(1));
            }
        }
    });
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
        standalone: false,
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
        standalone: false,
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
            "[Buffer.from([251, 255]).toString('base64url'), ...Buffer.from('-_8', 'base64url'),
              Buffer.byteLength('-_8', 'base64url'), Buffer.isEncoding('base64url')]",
            json!(["-_8", 251, 255, 2, true]),
        ),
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
        standalone: false,
        file: None,
        script: Some(
            "import { Buffer as A } from 'buffer'; import B from './c.cjs';
             export const same = () => A === B && A === globalThis.Buffer;"
                .to_string(),
        ),
        timeout: None,
        memory_limit_mb: None,
        engine: Some(ENGINE),
        ..Default::default()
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
        standalone: false,
        ..Default::default()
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
        standalone: false,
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
        ..Default::default()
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
        standalone: false,
        ..Default::default()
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
fn v8_is_the_default_engine() {
    let config = |engine| loadr_config::JsConfig {
        // Only V8 has timers.
        script: Some("export default () => typeof setTimeout === 'function';".to_string()),
        engine,
        standalone: false,
        ..Default::default()
    };
    let on_v8 = |engine| {
        let engine = JsEngine::new(&config(engine), std::path::Path::new(".")).expect("engine");
        let mut vu = engine.instantiate().expect("instantiate");
        vu.call_function(&mut MockHost::new(), "default", &[])
            .expect("call")
    };
    assert_eq!(on_v8(None), json!(true));
    assert_eq!(on_v8(Some(loadr_config::JsRuntime::Quickjs)), json!(false));
}

// ---------------------------------------------------------------------------
// script modules
// ---------------------------------------------------------------------------

fn header(request: &HostHttpRequest, name: &str) -> Option<String> {
    let mut headers = request.headers.iter();
    headers
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

#[test]
fn http_module_shapes_requests() {
    let mut host = MockHost::new();
    let result = run_default(
        r#"
import http, { expectedStatuses, file, url } from 'loadr/http';
export default function () {
  http.post('http://t/json', { a: 1 });
  http.post('http://t/form', { note: 'hi', f: file('data', 'a "b".txt', 'text/plain') });
  http.get(url`http://t/users/${42}`, { tags: { kind: 'user' } });
  http.get('http://ada:s%40c@t/private');
  http.get('http://t/', {
    redirects: 0, responseType: 'none', cookies: { sid: 'x' },
    responseCallback: expectedStatuses(404, { min: 200, max: 299 }),
  });
  http.setResponseCallback(null);
  http.get('http://t/');
  const all = http.batch({ one: 'http://t/1', two: ['POST', 'http://t/2', 'body'] });
  return [Object.keys(all), all.two.request.method, http.batch(['http://t/3']).length];
}
"#,
        &mut host,
    );
    assert_eq!(result, json!([["one", "two"], "POST", 1]));
    let r = &host.requests;
    let body = |i: usize| String::from_utf8(r[i].body.clone().unwrap_or_default()).expect("utf-8");
    assert_eq!(body(0), r#"{"a":1}"#);
    assert_eq!(header(&r[0], "content-type").unwrap(), "application/json");

    let content_type = header(&r[1], "content-type").unwrap();
    let boundary = content_type.split("boundary=").nth(1).expect("boundary");
    assert_eq!(
        body(1),
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nhi\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"f\"; \
             filename=\"a %22b%22.txt\"\r\nContent-Type: text/plain\r\n\r\ndata\r\n\
             --{boundary}--\r\n"
        )
    );

    assert_eq!(r[2].url, "http://t/users/42");
    assert_eq!(r[2].name.as_deref(), Some("http://t/users/${}"));
    assert_eq!(r[2].tags, [("kind".to_string(), "user".to_string())]);

    // Credentials go in the header, and stay out of the metric's name.
    assert_eq!(r[3].url, "http://t/private");
    assert_eq!(r[3].name.as_deref(), Some("http://t/private"));
    assert_eq!(
        header(&r[3], "authorization").unwrap(),
        "Basic YWRhOnNAYw=="
    );

    assert_eq!(r[4].max_redirects, Some(0));
    assert_eq!(r[4].discard_body, Some(true));
    assert_eq!(header(&r[4], "cookie").unwrap(), "sid=x");
    assert_eq!(r[4].expected_statuses, Some(vec![(404, 404), (200, 299)]));
    assert_eq!(r[5].expected_statuses, Some(vec![]));
}

#[test]
fn http_module_reads_responses() {
    let mut host = MockHost::new();
    host.response_body = r#"{"users":[{"name":"ada","age":36},{"name":"bob","age":20}]}"#.into();
    host.response_headers = [
        ("content-type", "application/json"),
        ("set-cookie", "a=1; Path=/x; HttpOnly"),
        ("set-cookie", "b=2, 3; Max-Age=60"),
    ]
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .to_vec();
    let result = run_default(
        r#"
import http from 'loadr/http';
export default async function () {
  const [r, bytes] = await Promise.all([
    http.asyncRequest('GET', 'http://t/a'),
    http.asyncRequest('GET', 'http://t/b', null, { responseType: 'binary' }),
  ]);
  const paths = ['users.1.name', 'users.#', 'users.#.age', 'users.#(age>30).name',
    'users.#(name=="bob")#.age', 'nothing.here'];
  return {
    paths: paths.map((path) => r.json(path) ?? null),
    header: [r.headers['Content-Type'], r.headers['content-type']],
    cookies: [r.cookies.a[0].http_only, r.cookies.a[0].path, r.cookies.b[0].value],
    timing: r.timings.duration === r.timings.duration_ms,
    size: bytes.body.byteLength === r.body.length,
    json: Object.keys(JSON.parse(JSON.stringify(r))).sort().join(),
    changed: ((r.headers = { a: 1 }), r.headers),
  };
}
"#,
        &mut host,
    );
    assert_eq!(
        result,
        json!({
            "paths": ["bob", 2, [36, 20], "ada", [20], null],
            "header": ["application/json", "application/json"],
            "cookies": [true, "/x", "2, 3"],
            "timing": true,
            "size": true,
            "json": "body,cookies,duration_ms,error,error_code,headers,ocsp,protocol,remote_ip,\
                     remote_port,request,status,status_text,timings,tls_cipher_suite,\
                     tls_version,url",
            "changed": { "a": 1 },
        })
    );
}

#[test]
fn html_module_finds_and_submits() {
    let mut host = MockHost::new();
    host.response_body = r#"<h1>Hi &amp; bye</h1><a class="next" href="/page/2">more</a>
        <form action="/login" method="post"><input name="user" value="ada">
        <input type="hidden" name="csrf" value="t0k"><button type="submit" name="go" value="1">
        </button></form>"#
        .into();
    let result = run_default(
        r#"
import http from 'loadr/http';
import { parseHTML } from 'loadr/html';
export default function () {
  const page = http.get('http://t/start');
  page.submitForm({ fields: { user: 'bob' } });
  page.clickLink({ selector: '.next' });
  const list = parseHTML('<ul><li id="a">1</li><li>2</li></ul>').find('li');
  const seen = [];
  list.each((i, item) => seen.push([i, item.textContent(), item.getAttribute('id') ?? null]));
  return [page.html('h1').text(), page.html('a').attr('href'), list.size(), seen,
    list.filter((i, item) => item.id() === 'a').text(), list.attr('nope', 'none')];
}
"#,
        &mut host,
    );
    assert_eq!(
        result,
        json!([
            "Hi & bye",
            "/page/2",
            2,
            [[0, "1", "a"], [1, "2", null]],
            "1",
            "none"
        ])
    );
    let login = &host.requests[1];
    assert_eq!((&*login.method, &*login.url), ("POST", "http://t/login"));
    assert_eq!(login.body.as_deref(), Some(&b"user=bob&csrf=t0k&go=1"[..]));
    assert_eq!(host.requests[2].url, "http://t/page/2");
}

#[test]
fn shared_array_loads_once_and_is_read_only() {
    let engine = engine(
        r#"
import { SharedArray } from 'loadr/data';
let loads = 0;
const users = new SharedArray('users', () => { loads++; return [{ n: 1 }, { n: 2 }, { n: 3 }]; });
export default function () {
  let error;
  try { users[0] = 1; } catch (e) { error = e.name; }
  users[1].n = 99;
  return { loads, error, length: users.length, isArray: Array.isArray(users),
    sum: users.reduce((sum, u) => sum + u.n, 0), spread: [...users].length,
    json: JSON.stringify(users.slice(0, 2)), missing: users[3] ?? null, has: 2 in users };
}
"#,
    );
    let mut vu = engine.instantiate().expect("instantiate");
    let result = vu.call_function(&mut MockHost::new(), "default", &[]);
    assert_eq!(
        result.expect("runs"),
        json!({
            "loads": 0, "error": "TypeError", "length": 3, "isArray": true, "sum": 6,
            "spread": 3, "json": r#"[{"n":1},{"n":2}]"#, "missing": null, "has": true,
        })
    );
}

#[test]
fn module_top_level_sees_files_environment_and_options() {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::write(dir.path().join("rate.txt"), "0.05").expect("write");
    let config = loadr_config::JsConfig {
        script: Some(
            r#"
import { Rate } from 'loadr/metrics';
new Rate('failures');
export const options = { vus: Number(__ENV.PATH || __ENV.Path ? 3 : 0), limit: open('rate.txt') };
let escaped = false;
try { open('../outside.txt'); } catch { escaped = true; }
export default () => [escaped, __VU, __ITER];
"#
            .to_string(),
        ),
        engine: Some(ENGINE),
        ..Default::default()
    };
    let engine = JsEngine::new(&config, dir.path()).expect("engine");
    assert_eq!(engine.options(), &json!({ "vus": 3, "limit": "0.05" }));
    assert_eq!(
        engine.metrics(),
        [("failures".into(), ("rate".into(), false))]
    );
    let mut vu = engine.instantiate().expect("instantiate");
    let result = vu.call_function(&mut MockHost::new(), "default", &[]);
    assert_eq!(result.expect("runs"), json!([true, 7, 3]));
}

#[test]
fn other_script_modules_work() {
    let mut host = MockHost::new();
    host.env.insert("API_KEY".into(), "k3y".into());
    let result = run_default(
        r#"
import { fail, randomSeed } from 'loadr';
import { createHash, hmac } from 'loadr/crypto';
import { b64decode } from 'loadr/encoding';
import { setTimeout } from 'loadr/timers';
import secrets from 'loadr/secrets';
export default async function () {
  randomSeed(7);
  const first = Math.random();
  randomSeed(7);
  let failed;
  try { fail('no'); } catch (e) { failed = e.message; }
  await new Promise((done) => setTimeout(done, 1));
  return [first === Math.random(), failed, await secrets.get('API_KEY'), b64decode('aGk='),
    createHash('sha256').update('a').update('bc').digest('hex').slice(0, 8),
    hmac('sha256', 'k', 'd', 'binary').byteLength];
}
"#,
        &mut host,
    );
    assert_eq!(result, json!([true, "no", "k3y", "hi", "ba7816bf", 32]));
}

/// Scripts written for another tool import the same modules by its names and
/// expect form bodies, `Header-Case` names and ArrayBuffers.
#[test]
fn alias_modules_keep_their_own_conventions() {
    let mut host = MockHost::new();
    let result = run_default(
        r#"
import http from 'k6/http';
import encoding from 'k6/encoding';
export default function () {
  const r = http.post('http://t/', { a: 'x y', b: [1, 2] });
  return [Object.keys(r.headers), r.error, encoding.b64decode('aGk=').byteLength,
    encoding.b64decode('aGk=', 'std', 's')];
}
"#,
        &mut host,
    );
    assert_eq!(result, json!([["Content-Type"], "", 2, "hi"]));
    let request = &host.requests[0];
    assert_eq!(request.body.as_deref(), Some(&b"a=x+y&b=1&b=2"[..]));
    let config = loadr_config::JsConfig {
        script: Some("import x from 'k6/nothing'; export default () => {}".to_string()),
        engine: Some(ENGINE),
        ..Default::default()
    };
    let error = JsEngine::new(&config, Path::new(".")).expect_err("unsupported");
    assert!(error.to_string().contains("not available"), "{error}");
}

/// Published vectors, and every key format there and back.
#[test]
fn web_crypto_follows_the_standards() {
    let mut host = MockHost::new();
    let rsa = include_str!("suite/rfc7515_rs256.json");
    host.files.insert("rsa.json".into(), rsa.into());
    let script = r#"
import node from 'node:crypto';
const { subtle } = crypto;
const text = (s) => new TextEncoder().encode(s);
const hex = (data) => Buffer.from(data).toString('hex');
const unhex = (s) => new Uint8Array(Buffer.from(s, 'hex'));
const refused = (run) => run().then(() => 'accepted', (e) => e.name);
export default async function () {
  const out = {};
  const { key, input, signature } = JSON.parse(open('rsa.json'));
  const use = (format, data, name, usages, more) =>
    subtle.importKey(format, data, { name, ...more }, true, usages);

  const secret = await use('raw', text('Jefe'), 'HMAC', ['sign'], { hash: 'SHA-256' });
  out.hmac = hex(await subtle.sign('HMAC', secret, text('what do ya want for nothing?')));
  const pbkdf2 = await use('raw', text('passwd'), 'PBKDF2', ['deriveBits']);
  const salted = { name: 'PBKDF2', hash: 'SHA-256', salt: text('salt'), iterations: 1 };
  out.pbkdf2 = hex(await subtle.deriveBits(salted, pbkdf2, 256));
  const hkdf = await use('raw', new Uint8Array(22).fill(11), 'HKDF', ['deriveBits']);
  const [salt, info] = [unhex('000102030405060708090a0b0c'), unhex('f0f1f2f3f4f5f6f7f8f9')];
  out.hkdf = hex(await subtle.deriveBits({ name: 'HKDF', hash: 'SHA-256', salt, info }, hkdf, 336));

  const rs = { hash: 'SHA-256' };
  const own = await use('jwk', key, 'RSASSA-PKCS1-v1_5', ['sign'], rs);
  const signed = await subtle.sign('RSASSA-PKCS1-v1_5', own, text(input));
  out.rsa = Buffer.from(signed).toString('base64url') === signature;
  const { kty, n, e } = key;
  const anyone = await use('jwk', { kty, n, e }, 'RSASSA-PKCS1-v1_5', ['verify'], rs);
  out.verified = [await subtle.verify('RSASSA-PKCS1-v1_5', anyone, signed, text(input)),
    await subtle.verify('RSASSA-PKCS1-v1_5', anyone, signed, text('other'))];
  const spki = await subtle.exportKey('spki', anyone);
  const sealed = await subtle.encrypt('RSA-OAEP', await use('spki', spki, 'RSA-OAEP', ['encrypt'], rs), text('hi'));
  const pkcs8 = await subtle.exportKey('pkcs8', own);
  const opener = await use('pkcs8', pkcs8, 'RSA-OAEP', ['decrypt'], rs);
  out.oaep = Buffer.from(await subtle.decrypt('RSA-OAEP', opener, sealed)).toString();
  const pem = `-----BEGIN PUBLIC KEY-----\n${Buffer.from(spki).toString('base64')}\n-----END PUBLIC KEY-----`;
  out.node = node.createVerify('RSA-SHA256').update(input).verify(pem, signature, 'base64url');

  for (const namedCurve of ['P-256', 'P-384', 'P-521']) {
    const algorithm = { name: 'ECDSA', namedCurve, hash: 'SHA-256' };
    const pair = await subtle.generateKey(algorithm, true, ['sign', 'verify']);
    const copies = await Promise.all(['jwk', 'pkcs8'].map(async (format) =>
      subtle.importKey(format, await subtle.exportKey(format, pair.privateKey), algorithm, true, ['sign'])));
    const checks = await Promise.all(['jwk', 'spki', 'raw'].map(async (format) =>
      subtle.importKey(format, await subtle.exportKey(format, pair.publicKey), algorithm, true, ['verify'])));
    const results = [];
    for (const signer of copies) for (const checker of checks) {
      const signature = await subtle.sign(algorithm, signer, text('data'));
      results.push(await subtle.verify(algorithm, checker, signature, text('data')),
        !(await subtle.verify(algorithm, checker, signature, text('Data'))));
    }
    out[namedCurve] = results.length === 12 && results.every(Boolean);
  }

  const aes = await subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['wrapKey', 'unwrapKey']);
  const gcm = { name: 'AES-GCM', iv: new Uint8Array(12) };
  const wrapped = await subtle.wrapKey('raw', secret, aes, gcm);
  const back = await subtle.unwrapKey('raw', wrapped, aes, gcm, { name: 'HMAC', ...rs }, true, ['sign']);
  out.wrapped = Buffer.from(await subtle.exportKey('raw', back)).toString();
  const locked = await subtle.generateKey({ name: 'AES-CBC', length: 128 }, false, ['encrypt']);
  out.refused = [
    await refused(() => subtle.exportKey('raw', locked)),
    await refused(() => subtle.decrypt({ name: 'AES-CBC', iv: new Uint8Array(16) }, locked, text('x'))),
    await refused(() => subtle.encrypt(gcm, locked, text('x'))),
    await refused(() => use('spki', text('junk'), 'ECDSA', ['verify'], { namedCurve: 'P-256' })),
    await refused(() => subtle.unwrapKey('raw', text('0123456789abcdefg'), aes, gcm, 'HMAC', true, [])),
  ];
  const cipher = node.createCipheriv('aes-128-cbc', '0123456789abcdef', 'fedcba9876543210');
  const cbc = cipher.update('a secret', 'utf8', 'hex') + cipher.final('hex');
  const decipher = node.createDecipheriv('aes-128-cbc', '0123456789abcdef', 'fedcba9876543210');
  out.cipher = decipher.update(cbc, 'hex', 'utf8') + decipher.final('utf8');
  return out;
}
"#;
    let result = run_default(script, &mut host);
    let expected = json!({
        "hmac": "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
        "pbkdf2": "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc",
        "hkdf": "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf\
                 34007208d5b887185865",
        "rsa": true, "verified": [true, false], "oaep": "hi", "node": true,
        "P-256": true, "P-384": true, "P-521": true, "wrapped": "Jefe",
        "refused": ["InvalidAccessError", "InvalidAccessError", "InvalidAccessError",
            "DataError", "OperationError"],
        "cipher": "a secret",
    });
    assert_eq!(result, expected);
}

/// The user, password and server challenge of [MS-NLMP] section 4.2, whose key
/// (`NTOWFv2`) is published there.
#[test]
fn ntlm_answers_the_challenge() {
    use base64::prelude::{Engine as _, BASE64_STANDARD};
    let mut challenge = b"NTLMSSP\0\x02\0\0\0".to_vec();
    challenge.extend([0; 12]);
    challenge.extend([1, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
    challenge.extend([0; 8]);
    // A target of 4 bytes at 48: the end of the list.
    challenge.extend([4, 0, 4, 0, 48, 0, 0, 0, 0, 0, 0, 0]);
    let mut host = MockHost::new();
    host.response_status = 401;
    let offer = format!("NTLM {}", BASE64_STANDARD.encode(&challenge));
    host.response_headers = vec![("WWW-Authenticate".into(), offer)];
    let script = "import http from 'loadr/http';
        export default () => http.post('http://Domain%5CUser:Password@t/', 'body', { auth: 'ntlm' }).status;";
    assert_eq!(run_default(script, &mut host), json!(401));

    // A question without the body, then the answer with it, and no third try.
    let [hello, answer] = host.requests.as_slice() else {
        panic!("{} requests", host.requests.len());
    };
    assert_eq!(
        (hello.body.as_deref(), hello.url.as_str()),
        (None, "http://t/")
    );
    assert_eq!(hello.expected_statuses, Some(vec![(200, 399), (401, 401)]));
    assert_eq!(answer.body.as_deref(), Some(&b"body"[..]));
    assert_eq!(answer.expected_statuses, None);
    let token = header(answer, "authorization").expect("login");
    let token = BASE64_STANDARD
        .decode(token.strip_prefix("NTLM ").expect("ntlm"))
        .expect("base64");
    let field = |i: usize| {
        let number = |at: usize| usize::from(token[at]) + 256 * usize::from(token[at + 1]);
        let (length, start) = (number(12 + i * 8), number(16 + i * 8));
        &token[start..start + length]
    };
    let key = [
        0x0c, 0x86, 0x8a, 0x40, 0x3b, 0xfd, 0x7a, 0x93, 0xa3, 0x00, 0x1e, 0xf2, 0x2e, 0xf0, 0x2e,
        0x3f,
    ];
    let proof = |blob: &[u8]| {
        let mut mac = SimpleHmac::<md5::Md5>::new_from_slice(&key).expect("key");
        mac.update(&challenge[24..32]);
        mac.update(blob);
        mac.finalize().into_bytes().to_vec()
    };
    assert_eq!(field(0)[..16], proof(&field(0)[16..]), "LMv2");
    assert_eq!(field(1)[..16], proof(&field(1)[16..]), "NTLMv2");
    let wide = |text: &str| {
        text.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        (field(2), field(3)),
        (&wide("Domain")[..], &wide("User")[..])
    );
}

#[test]
fn requests_compress_and_responses_name_their_connection() {
    let mut host = MockHost::new();
    let result = run_default(
        r#"
import http from 'loadr/http';
export default function () {
  const r = http.post('http://t/', 'x'.repeat(5000), { compression: 'gzip, br' });
  let unknown;
  try { http.post('http://t/', 'x', { compression: 'lzma' }); } catch (e) { unknown = e.message; }
  return [r.remote_ip, r.remote_port, r.tls_version === http.TLS_1_3, r.tls_cipher_suite,
    JSON.parse(JSON.stringify(r)).remote_port, /lzma/.test(unknown),
    r.ocsp.status === http.OCSP_STATUS_REVOKED, r.ocsp.revocation_reason, r.ocsp.revoked_at];
}
"#,
        &mut host,
    );
    let expected = json!([
        "10.0.0.7",
        443,
        true,
        "TLS_AES_128_GCM_SHA256",
        443,
        true,
        true,
        "superseded",
        7
    ]);
    assert_eq!(result, expected);
    let [request] = host.requests.as_slice() else {
        panic!("{} requests", host.requests.len());
    };
    assert_eq!(
        header(request, "content-encoding").as_deref(),
        Some("gzip, br")
    );
    let mut gzip = Vec::new();
    let mut body = request.body.as_deref().expect("body");
    brotli::BrotliDecompress(&mut body, &mut gzip).expect("br");
    let mut text = String::new();
    let mut gzip = flate2::read::GzDecoder::new(&gzip[..]);
    std::io::Read::read_to_string(&mut gzip, &mut text).expect("gzip");
    assert_eq!(text, "x".repeat(5000));
}

#[test]
fn certificates_are_read() {
    let data = |name: &str| std::path::Path::new("tests/data").join(name).canonicalize();
    let [rsa, ec] = ["rsa.pem", "ec.pem"].map(|name| {
        let pem = std::fs::read_to_string(data(name).expect("fixture"));
        serde_json::to_string(&pem.expect("read")).expect("json")
    });
    let script = format!(
        "import x509, {{ getAltNames, getIssuer }} from 'loadr/crypto/x509';
         export default () => {{
           const [rsa, ec] = [x509.parse({rsa}), x509.parse({ec})];
           const fails = (pem) => {{ try {{ x509.parse(pem); }} catch (e) {{ return true; }} }};
           return [
             rsa.subject.organizationalUnitName.join(), rsa.subject.streetAddress,
             rsa.subject.names.length, 'streetAddress' in getIssuer({rsa}),
             getAltNames({rsa}).join(), rsa.signatureAlgorithm, rsa.notBefore.length,
             String(rsa.publicKey.key.n).slice(0, 9), rsa.publicKey.key.e,
             rsa.fingerPrint.slice(0, 4).join(), rsa.fingerPrint.length,
             ec.publicKey.algorithm, ec.publicKey.key.curve,
             String(ec.publicKey.key.x).slice(0, 9), String(ec.publicKey.key.y).slice(0, 9),
             ec.altNames.length, ec.subject.country, fails('x'), fails(undefined),
             fails('-----BEGIN CERTIFICATE-----\\nMCow\\n-----END CERTIFICATE-----'),
           ];
         }};"
    );
    let dir = tempfile::tempdir().expect("dir");
    assert_eq!(
        run_in(dir.path(), &script).expect("run"),
        serde_json::json!([
            "Ops,Dev",
            "1 High St",
            10,
            false,
            "acme.test,*.acme.test,x@acme.test,10.0.0.1,::1,https://acme.test/x",
            "SHA256-RSA",
            20,
            "156471678",
            65537,
            "10,231,212,199",
            20,
            "ECDSA",
            "P-256",
            "442088135",
            "794121526",
            0,
            "",
            true,
            true,
            true,
        ])
    );
}
