//! Script engine abstraction. `loadr-js` implements these traits with V8 and QuickJS;
//! the engine only sees trait objects, keeping the runtime swappable.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

use parking_lot::Mutex;

use crate::error::ScriptError;
use crate::protocol::RequestOptions;
use crate::session::{SessionCommand, SessionEvent};

/// Factory for per-VU script instances plus run-level lifecycle hooks.
pub trait ScriptEngine: Send + Sync {
    /// Run `setup()` (if exported). The returned JSON is shared with every VU
    /// and passed to scenario functions as their first argument.
    fn setup(&self, host: &mut dyn ScriptHost) -> Result<serde_json::Value, ScriptError>;

    /// Run `teardown(setupData)` (if exported).
    fn teardown(
        &self,
        host: &mut dyn ScriptHost,
        setup_data: serde_json::Value,
    ) -> Result<(), ScriptError>;

    /// Create an isolated runtime for one VU.
    fn instantiate(&self) -> Result<Box<dyn VuScript>, ScriptError>;

    /// [`ScriptEngine::instantiate`] for `handleSummary()`.
    fn instantiate_summary(&self) -> Result<Box<dyn VuScript>, ScriptError> {
        self.instantiate()
    }

    /// True when the module exports the named function.
    fn has_function(&self, name: &str) -> bool;
}

/// A per-VU script runtime. Calls are synchronous; the engine invokes them via
/// `block_in_place`, and host functions may block on async I/O internally.
pub trait VuScript: Send {
    /// Call an exported function: `fn(setup_data, context)`. Returns its result.
    fn call_function(
        &mut self,
        host: &mut dyn ScriptHost,
        name: &str,
        args: &[serde_json::Value],
    ) -> Result<serde_json::Value, ScriptError>;

    /// Evaluate an expression/snippet in the VU's context and return its value.
    fn eval(
        &mut self,
        host: &mut dyn ScriptHost,
        code: &str,
    ) -> Result<serde_json::Value, ScriptError>;

    fn has_function(&self, name: &str) -> bool;
}

/// Log levels for script `console.*` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptLogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// An HTTP request issued from script code.
#[derive(Debug, Clone, Default)]
pub struct HostHttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: Option<f64>,
    /// Extra tags for the request's samples.
    pub tags: Vec<(String, String)>,
    /// Metric name override.
    pub name: Option<String>,
    /// Status ranges that count as success; empty means the request is left
    /// out of `http_req_failed`. `None`: below 400.
    pub expected_statuses: Option<Vec<(i64, i64)>>,
    pub max_redirects: Option<u32>,
    /// Use this cookie jar instead of the VU's.
    pub jar: Option<u32>,
    /// Cookies of the jar to leave out of this request.
    pub without_cookies: Vec<String>,
    /// Drop the response body, `None`: as the plan says.
    pub discard_body: Option<bool>,
}

/// The response handed back to script code.
#[derive(Debug, Clone, Default)]
pub struct HostHttpResponse {
    pub status: i64,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub duration_ms: f64,
    pub timings: crate::protocol::Timings,
    pub error: Option<String>,
    pub url: String,
    pub protocol_version: String,
    /// See [`crate::protocol::LastConnection`].
    pub connection: Option<std::sync::Arc<str>>,
}

/// Host services exposed to scripts. Implemented by the engine; methods are
/// synchronous from the script's perspective.
pub trait ScriptHost {
    /// Execute an HTTP request (blocking until the response arrives).
    fn http_request(&mut self, req: HostHttpRequest) -> HostHttpResponse;

    /// Execute requests in parallel; responses are in the order of `reqs`.
    fn http_batch(&mut self, reqs: Vec<HostHttpRequest>) -> Vec<HostHttpResponse> {
        reqs.into_iter().map(|req| self.http_request(req)).collect()
    }

    /// Execute a request over any protocol, also a plugin's (`None`: the one of the
    /// address). `options` are the protocol's own, and what it reports besides the
    /// response is the second result. An error is a mistake in the script.
    fn protocol_request(
        &mut self,
        _req: HostHttpRequest,
        _protocol: Option<&str>,
        _options: RequestOptions,
    ) -> Result<(HostHttpResponse, serde_json::Value), String> {
        Err("requests are not available here".to_string())
    }

    /// `sleep(seconds)`.
    fn sleep(&mut self, seconds: f64);

    /// Record a `checks` sample.
    fn check(&mut self, name: &str, pass: bool, tags: &[(String, String)]);

    /// Record to a custom metric (registering it on first use).
    fn metric_add(
        &mut self,
        metric: &str,
        kind: crate::metrics::MetricKind,
        value: f64,
        tags: &[(String, String)],
    ) -> Result<(), String>;

    /// Enter/leave a named group (affects sample tags).
    fn group_push(&mut self, name: &str);
    fn group_pop(&mut self);

    /// console.log and friends.
    fn log(&mut self, level: ScriptLogLevel, message: &str);

    /// `__ENV.NAME`.
    fn env_var(&self, name: &str) -> Option<String>;

    /// The names in `__ENV`.
    fn env_names(&self) -> Vec<String> {
        Vec::new()
    }

    /// `open(path)` — read a data file relative to the test definition.
    fn open_file(&self, path: &str) -> Result<Vec<u8>, String>;

    /// Save a screenshot, relative to the working directory.
    fn save_image(&self, path: &str, _data: &[u8]) -> Result<(), String> {
        Err(format!("cannot save {path} here"))
    }

    /// Per-VU variable store shared with YAML `${...}` interpolation.
    fn get_var(&self, name: &str) -> Option<serde_json::Value>;
    fn set_var(&mut self, name: &str, value: serde_json::Value);

    /// Cookie jar access (manual cookie management).
    fn cookie_get(&self, url: &str, name: &str) -> Option<String>;
    fn cookie_set(&mut self, url: &str, name: &str, value: &str);
    fn cookies_clear(&mut self);

    /// `Cookie` header value for `url` from a jar (`None`: the VU's jar).
    fn jar_header(&mut self, _jar: Option<u32>, _url: &str) -> Option<String> {
        None
    }
    /// Store a `Set-Cookie` header value in a jar.
    fn jar_store(&mut self, _jar: Option<u32>, _url: &str, _set_cookie: &str) {}
    /// Remove the cookies that apply to `url`, or only those called `name`.
    fn jar_remove(&mut self, _jar: Option<u32>, _url: &str, _name: Option<&str>) {}

    /// What `loadr/execution` reports about the VU, scenario and run.
    fn execution(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
    /// Set or remove (`None`) a tag on everything this VU measures from now on.
    fn set_vu_tag(&mut self, _name: &str, _value: Option<&str>) {}
    /// Stop the whole test once the current script call returns.
    fn abort(&mut self, _reason: &str) {}
    /// Let the test go on, but not pass.
    fn fail_test(&mut self, _reason: &str) {}
    /// Scenarios, thresholds and tags as they are run.
    fn test_options(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    /// A value from the plan's `secrets:`.
    fn secret(&self, _name: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// Open a connection, see [`crate::session`]. `tags` go on its samples, and
    /// the iteration lasts until every connection opened with `hold` is gone.
    fn session_open(
        &mut self,
        _protocol: &str,
        _options: serde_json::Value,
        _tags: Vec<(String, String)>,
        _hold: bool,
    ) -> Result<u32, String> {
        Err("connections are not available here".to_string())
    }
    /// Pass a command on; ignored when the connection is gone.
    fn session_send(&mut self, _id: u32, _command: SessionCommand) {}
    /// The next event of any connection, waiting up to `wait` for one. An error
    /// means that the VU has to stop.
    fn session_next(
        &mut self,
        _wait: std::time::Duration,
    ) -> Result<Option<(u32, SessionEvent)>, String> {
        Ok(None)
    }
    /// Whether connections keep the iteration going.
    fn sessions_held(&self) -> bool {
        false
    }
    /// Close what the script left open. Ends every script call.
    fn sessions_close(&mut self) {}

    /// Info about the executing VU: (vu_id, iteration, scenario).
    fn vu_info(&self) -> (u64, u64, String);

    /// Data row access: `data('source')` returns the current row as JSON.
    fn data_row(&mut self, source: &str) -> Result<serde_json::Value, String>;
}

/// Files with a report's extension that other tools act on.
const PROJECT_FILES: [&str; 14] = [
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "tsconfig.json",
    "jsconfig.json",
    "deno.json",
    "composer.json",
    "requirements.txt",
    "constraints.txt",
    "cmakelists.txt",
    "pom.xml",
    "build.xml",
    "claude.md",
    "agents.md",
];

/// Write a file for a script, see [`output_file`].
pub fn write_file(
    path: &str,
    content: &[u8],
    roots: [&std::path::Path; 2],
    kinds: &[&str],
) -> Result<(), String> {
    std::fs::write(output_file(path, roots, kinds)?, content).map_err(|e| e.to_string())
}

/// Where a script may write what it calls `path`. Scripts may contain downloaded code,
/// so it must land in one of `roots` (`path` is relative to the first), and never on a
/// symlink, in something hidden such as `.git` or `.bashrc`, or on a file whose name does
/// not end in one of `kinds`: source code and project files run or steer other tools.
pub fn output_file(
    path: &str,
    roots: [&std::path::Path; 2],
    kinds: &[&str],
) -> Result<std::path::PathBuf, String> {
    let target = roots[0].join(path);
    let name = target.file_name().ok_or("it is not a file name")?;
    let dir = target.parent().unwrap_or(roots[0]).canonicalize();
    let target = dir.map_err(|e| e.to_string())?.join(name);
    let inside = roots
        .iter()
        .filter_map(|root| target.strip_prefix(root.canonicalize().ok()?).ok())
        .any(|inner| !inner.iter().any(|part| part.as_encoded_bytes()[0] == b'.'));
    if !inside {
        return Err(
            "it must be a visible file in the working directory or the test's directory".into(),
        );
    }
    let name = name.to_string_lossy().to_ascii_lowercase();
    if !kinds.iter().any(|kind| name.ends_with(kind)) {
        return Err(format!("its name must end in {}", kinds.join(", ")));
    }
    let in_packages = target.iter().any(|part| part == "node_modules");
    if in_packages || PROJECT_FILES.contains(&name.as_str()) {
        return Err("it is a project file".into());
    }
    if target.is_symlink() {
        return Err("it is a symbolic link".into());
    }
    Ok(target)
}

/// Read a file for `open(path)`.
pub fn read_test_file(base_dir: &std::path::Path, path: &str) -> Result<Vec<u8>, String> {
    let file = test_file(base_dir, path).map_err(|e| format!("open({path}): {e}"))?;
    std::fs::read(&file).map_err(|e| format!("open({path}): {e}"))
}

/// Why a file is not read.
pub const OUTSIDE: &str =
    "refusing to read outside the test directory (allow more with --allow-read <DIR>)";

/// The real path of `path`, which scripts may only use below `base_dir`.
pub fn test_file(base_dir: &std::path::Path, path: &str) -> Result<std::path::PathBuf, String> {
    let given = std::path::Path::new(path);
    let real = |path: &std::path::Path| path.canonicalize().map_err(|e| e.to_string());
    // What `import.meta.resolve()` gives.
    let url = url::Url::parse(path)
        .ok()
        .filter(|url| url.scheme() == "file");
    let path = url.and_then(|url| url.to_file_path().ok());
    let path = path.as_deref().unwrap_or(given);
    let file = real(&base_dir.join(path))?;
    let base = real(base_dir)?;
    if !file.starts_with(&base) && !may_read(&file) {
        return Err(OUTSIDE.to_string());
    }
    if file.is_file() {
        needs_file(&base.join(path));
    }
    Ok(file)
}

static READABLE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Whether [`allow_reads`] covers `file`, a real path.
pub fn may_read(file: &std::path::Path) -> bool {
    READABLE.lock().iter().any(|dir| file.starts_with(dir))
}

/// Let scripts also read and import files below `dirs`.
pub fn allow_reads(dirs: &[PathBuf]) -> Result<(), String> {
    for dir in dirs {
        let real = dir.canonicalize();
        let real = real.map_err(|e| format!("--allow-read {}: {e}", dir.display()))?;
        READABLE.lock().push(real);
    }
    Ok(())
}

static NEEDED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Remember that the test cannot run without the file at `path`, an absolute path.
pub fn needs_file(path: &std::path::Path) {
    use std::path::Component;
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => drop(plain.pop()),
            part => plain.push(part),
        }
    }
    NEEDED.lock().insert(plain);
}

/// All that this process has read for its tests: scripts, what they import, and what
/// they open.
pub fn needed_files() -> BTreeSet<PathBuf> {
    NEEDED.lock().clone()
}

static VISIBLE: OnceLock<HashSet<String>> = OnceLock::new();

/// Leave everything but `names` out of `__ENV`. Only the first call in a process counts.
pub fn show_only_env(names: impl IntoIterator<Item = String>) {
    let _ = VISIBLE.set(names.into_iter().collect());
}

/// Whether scripts may see the environment variable `name`.
pub fn shows_env(name: &str) -> bool {
    VISIBLE.get().is_none_or(|names| names.contains(name))
}

static GIVEN: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// Variables for the test alone, which this process and its children do not see.
pub fn give_env(variables: impl IntoIterator<Item = (String, String)>) {
    GIVEN.lock().extend(variables);
}

/// The environment that a test sees, apart from what [`shows_env`] says.
pub fn env() -> HashMap<String, String> {
    let mut all: HashMap<_, _> = std::env::vars().collect();
    all.extend(GIVEN.lock().clone());
    all
}
