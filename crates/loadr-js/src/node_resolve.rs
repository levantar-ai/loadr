//! Node-style module resolution for the V8 engine: relative files, JSON and
//! npm packages found in `node_modules`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::Value;

use crate::files::Files;
use crate::source::Sources;

/// Built-ins that exist inside Node only, to explain why an import failed.
const NODE_BUILTINS: &[&str] = &[
    "assert",
    "async_hooks",
    "buffer",
    "child_process",
    "cluster",
    "crypto",
    "dgram",
    "dns",
    "events",
    "fs",
    "http",
    "http2",
    "https",
    "module",
    "net",
    "os",
    "path",
    "perf_hooks",
    "process",
    "querystring",
    "readline",
    "stream",
    "string_decoder",
    "timers",
    "tls",
    "tty",
    "url",
    "util",
    "v8",
    "vm",
    "worker_threads",
    "zlib",
];

const EXTENSIONS: &[&str] = &["js", "mjs", "cjs", "json", "ts", "mts", "cts"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Esm,
    CommonJs,
    /// No extension or `package.json` settles it: go by the syntax.
    Detect,
}

/// Resolves imports for one test plan.
#[derive(Debug)]
pub struct Resolver {
    /// Directory the entry script's own imports are relative to.
    entry_dir: PathBuf,
    /// Imports are confined to this directory and the `node_modules` of it and
    /// its ancestors.
    root: PathBuf,
    /// Directory of the test, which `open()` may read from.
    pub base_dir: PathBuf,
    /// Contents of what was imported, shared by all VUs.
    pub sources: Sources,
    /// `SharedArray` items as JSON, by name.
    pub arrays: Mutex<HashMap<String, Arc<[String]>>>,
    /// Files that scripts opened to read in parts.
    pub files: Files,
    /// Kinds of the metrics that scripts created, by name.
    pub metrics: Mutex<BTreeMap<String, (String, bool)>>,
}

impl Resolver {
    pub fn new(entry_dir: &Path, base_dir: &Path) -> Self {
        let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let base = canonical(base_dir);
        // Never widen to the home directory or `/`: a stray `package.json` there
        // would expose unrelated files such as credentials.
        let home = std::env::home_dir().map(|home| canonical(&home));
        let root = private_ancestors(&base)
            .take_while(|dir| dir.parent().is_some() && Some(*dir) != home.as_deref())
            .find(|dir| dir.join("package.json").is_file() || dir.join(".git").exists())
            .unwrap_or(&base)
            .to_path_buf();
        Resolver {
            entry_dir: canonical(entry_dir),
            root,
            base_dir: base_dir.to_path_buf(),
            sources: Sources::default(),
            arrays: Mutex::default(),
            files: Files::default(),
            metrics: Mutex::default(),
        }
    }

    /// The path of a module, which for the entry script is only a name.
    pub fn path_of(&self, module: &str) -> String {
        let path = Path::new(module);
        if path.is_absolute() || crate::remote::is_remote(module) {
            return module.to_string();
        }
        let name = path.file_name().unwrap_or(path.as_os_str());
        self.entry_dir.join(name).to_string_lossy().into_owned()
    }

    /// Resolve `specifier` as written in the module `referrer` (an absolute
    /// path, or anything else for the entry script).
    pub fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        require: bool,
    ) -> Result<PathBuf, String> {
        let referrer = Path::new(referrer);
        let from = match referrer.parent() {
            Some(dir) if referrer.is_absolute() => dir,
            _ => &self.entry_dir,
        };
        let is_path = Path::new(specifier).is_absolute()
            || matches!(specifier.split('/').next(), Some("." | ".."));
        let found = if is_path {
            find_file(&from.join(specifier))
        } else if specifier.starts_with('#') {
            private_ancestors(from)
                .find_map(|dir| Some((dir, package_json(dir)?)))
                .and_then(|(dir, package)| {
                    let target = lookup(package.get("imports")?, specifier, require)?;
                    find_file(&dir.join(target))
                })
        } else {
            find_package(specifier, from, require)
        };
        let Some(found) = found.and_then(|path| path.canonicalize().ok()) else {
            let bare = specifier.strip_prefix("node:").unwrap_or(specifier);
            let name = bare.split('/').next().unwrap_or(bare);
            let why = if bare != specifier || NODE_BUILTINS.contains(&name) {
                "Node.js built-in modules are not available in loadr"
            } else if is_path {
                "no such file"
            } else {
                "not found in any node_modules directory; run `npm install` next to the test"
            };
            return Err(format!(
                "cannot find module '{specifier}' imported from {}: {why}",
                from.display()
            ));
        };
        let in_packages = found
            .ancestors()
            .filter(|dir| dir.ends_with("node_modules"))
            .any(|dir| dir.parent().is_some_and(|dir| self.root.starts_with(dir)));
        let allowed = found.starts_with(&self.root) || loadr_core::script::may_read(&found);
        if !in_packages && !allowed {
            return Err(format!(
                "cannot import '{specifier}': refusing to read outside {} \
                 (allow more with --allow-read <DIR>)",
                self.root.display()
            ));
        }
        let extension = found.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !EXTENSIONS.contains(&extension) {
            return Err(format!(
                "cannot import '{specifier}': only JavaScript, TypeScript and JSON files are supported"
            ));
        }
        Ok(found)
    }
}

/// How to load a resolved file, by Node's rules.
pub fn format(path: &Path) -> Format {
    match path.extension().and_then(|e| e.to_str()) {
        Some("mjs" | "mts") => return Format::Esm,
        Some("cjs" | "cts" | "json") => return Format::CommonJs,
        _ => {}
    }
    let package = path.ancestors().skip(1).find_map(package_json);
    match package.as_ref().and_then(|p| p.get("type")?.as_str()) {
        Some("module") => Format::Esm,
        Some("commonjs") => Format::CommonJs,
        _ => Format::Detect,
    }
}

/// `dir` and its parents, up to the first parent that every user may write to:
/// in `/tmp`, somebody else could have left a `node_modules`.
fn private_ancestors(dir: &Path) -> impl Iterator<Item = &Path> {
    let parents = dir.ancestors().skip(1);
    std::iter::once(dir).chain(parents.take_while(|parent| !is_world_writable(parent)))
}

#[cfg(unix)]
fn is_world_writable(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(dir).is_ok_and(|meta| meta.permissions().mode() & 0o002 != 0)
}

#[cfg(not(unix))]
fn is_world_writable(_dir: &Path) -> bool {
    false
}

fn package_json(dir: &Path) -> Option<Value> {
    let file = dir.join("package.json");
    let manifest = std::fs::read(&file).ok()?;
    loadr_core::script::needs_file(&file);
    serde_json::from_slice(&manifest).ok()
}

/// A file as named, with an extension added, or a directory's index.
fn find_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    // TypeScript projects import `./a.ts` by its compiled name, `./a.js`.
    if let Some(extension @ ("js" | "mjs" | "cjs")) = path.extension().and_then(|e| e.to_str()) {
        let typescript = path.with_extension(extension.replace("js", "ts"));
        if typescript.is_file() {
            return Some(typescript);
        }
    }
    let with_extension = |base: &Path| {
        EXTENSIONS
            .iter()
            .map(|ext| {
                let mut name = base.as_os_str().to_owned();
                name.push(format!(".{ext}"));
                PathBuf::from(name)
            })
            .find(|p| p.is_file())
    };
    with_extension(path).or_else(|| {
        let main = package_json(path)
            .and_then(|p| Some(path.join(p.get("main")?.as_str()?)))
            .and_then(|main| {
                Some(main.clone())
                    .filter(|p| p.is_file())
                    .or_else(|| with_extension(&main))
                    .or_else(|| with_extension(&main.join("index")))
            });
        main.or_else(|| with_extension(&path.join("index")))
    })
}

/// Look `specifier` up in every `node_modules` from `from` upwards.
fn find_package(specifier: &str, from: &Path, require: bool) -> Option<PathBuf> {
    let name_parts = if specifier.starts_with('@') { 2 } else { 1 };
    let split = specifier
        .match_indices('/')
        .nth(name_parts - 1)
        .map_or(specifier.len(), |(i, _)| i);
    let (name, subpath) = specifier.split_at(split);
    let dir = private_ancestors(from)
        .map(|dir| dir.join("node_modules").join(name))
        .find(|dir| dir.is_dir())?;
    match package_json(&dir).as_ref().and_then(|p| p.get("exports")) {
        Some(exports) => {
            let target = lookup(exports, &format!(".{subpath}"), require)?;
            find_file(&dir.join(target))
        }
        None => find_file(&dir.join(subpath.trim_start_matches('/'))),
    }
}

/// Find `key` in a package's `exports` or `imports` map.
fn lookup(map: &Value, key: &str, require: bool) -> Option<String> {
    let has_paths = map
        .as_object()
        .is_some_and(|o| o.keys().any(|k| k.starts_with(['.', '#'])));
    if !has_paths {
        return (key == ".").then(|| target(map, "", require)).flatten();
    }
    if let Some(value) = map.get(key) {
        return target(value, "", require);
    }
    // Patterns such as "./features/*.js"; the longest prefix wins.
    map.as_object()?
        .iter()
        .filter_map(|(pattern, value)| {
            let (prefix, suffix) = pattern.split_once('*')?;
            let star = key.strip_prefix(prefix)?.strip_suffix(suffix)?;
            Some((prefix.len(), value, star))
        })
        .max_by_key(|(len, ..)| *len)
        .and_then(|(_, value, star)| target(value, star, require))
}

fn target(value: &Value, star: &str, require: bool) -> Option<String> {
    match value {
        Value::String(path) => Some(path.replace('*', star)),
        Value::Array(options) => options.iter().find_map(|v| target(v, star, require)),
        // serde_json drops key order, so rank conditions here instead.
        Value::Object(conditions) => [if require { "require" } else { "import" }, "default"]
            .iter()
            .find_map(|c| target(conditions.get(*c)?, star, require)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn imports_stay_in_the_project_and_its_own_node_modules() {
        let dir = tempfile::tempdir().expect("tempdir");
        for file in [
            "app/package.json",
            "app/tests/t.js",
            "app/src/a.js",
            "node_modules/hoisted/index.js",
            "other/node_modules/pkg/index.js",
        ] {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, "{}").expect("write");
        }
        let tests = dir.path().join("app/tests");
        let resolver = Resolver::new(&tests, &tests);
        let resolve = |specifier| resolver.resolve(specifier, "test.js", false);
        assert!(resolve("../src/a.js").is_ok());
        assert!(resolve("hoisted").is_ok());
        let err = resolve("../../other/node_modules/pkg/index.js").expect_err("another project");
        assert!(err.contains("refusing to read outside"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn packages_in_world_writable_parents_are_ignored() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = dir.path().join("shared");
        let run = shared.join("agent/run");
        for file in [
            "node_modules/evil/index.js",
            "agent/node_modules/ok/index.js",
        ] {
            let path = shared.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, "").expect("write");
        }
        std::fs::write(shared.join("package.json"), "{}").expect("write");
        std::fs::create_dir_all(&run).expect("mkdir");
        let resolve = |name| Resolver::new(&run, &run).resolve(name, "test.js", false);
        assert!(resolve("evil").is_ok(), "found while the parent is private");
        let open = std::fs::Permissions::from_mode(0o1777);
        std::fs::set_permissions(&shared, open).expect("chmod");
        assert!(resolve("evil").is_err());
        assert!(resolve("ok").is_ok());
        let root = Resolver::new(&run, &run).root;
        assert_eq!(root, run.canonicalize().expect("run"));
    }

    #[test]
    fn home_is_never_the_project() {
        // `cargo test` runs below the home directory on developer machines.
        if let Some(home) = std::env::home_dir().and_then(|h| h.canonicalize().ok()) {
            assert_eq!(Resolver::new(&home, &home).root, home);
            let below = Resolver::new(&home.join("x"), &home.join("x"));
            assert_eq!(below.root, home.join("x"));
        }
    }

    #[test]
    fn exports_conditions_subpaths_and_patterns() {
        let exports = json!({
            ".": { "default": "./d.js", "import": "./i.mjs", "require": { "default": "./r.cjs" } },
            "./f/*": "./src/*.js",
            "./f/private/*": null,
        });
        let find = |key, require| lookup(&exports, key, require);
        assert_eq!(find(".", false).as_deref(), Some("./i.mjs"));
        assert_eq!(find(".", true).as_deref(), Some("./r.cjs"));
        assert_eq!(find("./f/a/b", false).as_deref(), Some("./src/a/b.js"));
        assert_eq!(find("./f/private/x", false), None);
        assert_eq!(find("./other", false), None);
        assert_eq!(
            lookup(&json!("./m.js"), ".", false).as_deref(),
            Some("./m.js")
        );
    }
}
