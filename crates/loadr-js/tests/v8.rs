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
        (format!("__loadr_read({read});"), "refusing to read outside"),
    ] {
        let err = run_in(&dir.path().join("tests"), &script).expect_err("must fail");
        assert!(err.to_string().contains(expected), "{script}: {err}");
    }
    std::fs::remove_file(outside).expect("clean up");
}
