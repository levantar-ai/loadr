//! Finds the files a V8 script imports, so distributed runs can send them to
//! agents.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use loadr_config::{JsConfig, JsRuntime};
use regex::Regex;

use crate::modules;

/// `from "x"`, `import "x"`, `import("x")` and `require("x")`.
#[allow(clippy::expect_used)]
static IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\b(from|import|require)\s*\(?\s*["']([^"'\n]+)["']"#).expect("valid regex")
});

/// Everything the script in `config` imports from disk, directly or not, as
/// (path relative to `base_dir`, content). The entry file is not included.
///
/// Imports that do not resolve are skipped: the text may be a comment or an
/// optional dependency, and a real one fails on the agent with a clear error.
// shortcut: only literal specifiers are found, not `require(someVariable)`; run
// the script and record its imports if packages turn out to need that.
pub fn imported_files(
    config: &JsConfig,
    base_dir: &Path,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut files = BTreeMap::new();
    let base = base_dir
        .canonicalize()
        .map_err(|e| format!("cannot open {}: {e}", base_dir.display()))?;
    let resolver = crate::resolver(config, &base);
    let entry = match (&config.script, &config.file) {
        (Some(script), _) => script.clone().into_bytes(),
        (None, Some(file)) => read(&base.join(file))?,
        (None, None) => return Ok(files),
    };

    if config.engine.unwrap_or_default() != JsRuntime::V8 {
        return Ok(files);
    }

    let mut seen = HashSet::new();
    // The entry's imports are relative to the resolver's entry directory.
    let mut queue = vec![(PathBuf::new(), entry)];
    while let Some((importer, source)) = queue.pop() {
        for import in IMPORT.captures_iter(&String::from_utf8_lossy(&source)) {
            let (keyword, specifier) = (&import[1], &import[2]);
            if modules::builtin_source(specifier).is_some() {
                continue;
            }
            let require = keyword == "require";
            let Ok(path) = resolver.resolve(specifier, &importer.to_string_lossy(), require) else {
                continue;
            };
            if !seen.insert(path.clone()) {
                continue;
            }
            let content = read(&path)?;
            add(&mut files, &base, &path, content.clone())?;
            // Resolving on the agent needs the manifests along the way.
            for dir in path.ancestors().skip(1) {
                let manifest = dir.join("package.json");
                if shipped_path(&base, &manifest).is_none() {
                    break;
                }
                if manifest.is_file() && seen.insert(manifest.clone()) {
                    let content = read(&manifest)?;
                    add(&mut files, &base, &manifest, content)?;
                }
            }
            if path.extension().is_none_or(|e| e != "json") {
                queue.push((path, content));
            }
        }
    }
    Ok(files)
}

/// `files` as [`imported_files`] gives them.
pub fn shipped(
    base_dir: &Path,
    files: impl IntoIterator<Item = PathBuf>,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let base = base_dir.canonicalize();
    let base = base.map_err(|e| format!("cannot open {}: {e}", base_dir.display()))?;
    let mut all = BTreeMap::new();
    for path in files {
        // Above the test they are only looked at.
        let manifest = path.ends_with("package.json") && shipped_path(&base, &path).is_none();
        if !manifest {
            add(&mut all, &base, &path, read(&path)?)?;
        }
    }
    Ok(all)
}

/// The modules of loadr itself that `script` imports.
pub fn builtin_imports(script: &str) -> Vec<String> {
    let names = IMPORT
        .captures_iter(script)
        .map(|found| found[2].to_string());
    let builtin = |name: &String| {
        modules::builtin_source(name).is_some()
            || modules::builtin_source(name.split('/').next().unwrap_or_default()).is_some()
    };
    names.filter(builtin).collect()
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

fn add(
    files: &mut BTreeMap<String, Vec<u8>>,
    base: &Path,
    path: &Path,
    content: Vec<u8>,
) -> Result<(), String> {
    let cannot = |why: &str| format!("cannot send {} to agents: {why}", path.display());
    let name = shipped_path(base, path)
        .ok_or_else(|| cannot("it is outside the directory of the test plan"))?;
    if name.contains("node_modules/.pnpm/") {
        return Err(cannot(
            "pnpm's linked node_modules are not supported; set `node-linker=hoisted`",
        ));
    }
    match files.insert(name, content.clone()) {
        Some(other) if other != content => Err(cannot(
            "another version of the package is installed next to the test plan",
        )),
        _ => Ok(()),
    }
}

/// Where `path` goes in the agent's run directory, which stands in for `base`.
/// Packages from the `node_modules` of a parent directory move into its own.
fn shipped_path(base: &Path, path: &Path) -> Option<String> {
    // Kubernetes mounts config maps as links into a directory that has a date for a name.
    let mounted = base.join("..data").canonicalize().ok();
    let relative = mounted.and_then(|dir| path.strip_prefix(dir).ok());
    let relative = relative.or_else(|| path.strip_prefix(base).ok());
    let relative = relative.or_else(|| {
        base.ancestors()
            .skip(1)
            .find(|dir| path.starts_with(dir.join("node_modules")))
            .and_then(|dir| path.strip_prefix(dir).ok())
    })?;
    let parts: Option<Vec<&str>> = relative.iter().map(|part| part.to_str()).collect();
    Some(parts?.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JsEngine;

    fn write(dir: &Path, files: &[(&str, &str)]) {
        for (name, content) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, content).expect("write");
        }
    }

    fn config() -> JsConfig {
        JsConfig {
            file: Some("t.js".into()),
            script: None,
            timeout: None,
            memory_limit_mb: None,
            engine: Some(JsRuntime::V8),
            standalone: false,
            ..Default::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn files_of_a_config_map_go_where_the_test_sees_them() {
        use std::os::unix::fs::symlink;
        let mount = tempfile::tempdir().expect("tempdir");
        write(
            mount.path(),
            &[
                (
                    "..2026_01_02/t.js",
                    "import { a } from './a.js'; export default () => a;",
                ),
                ("..2026_01_02/a.js", "export const a = 1;"),
            ],
        );
        symlink("..2026_01_02", mount.path().join("..data")).expect("link");
        for name in ["t.js", "a.js"] {
            symlink(format!("..data/{name}"), mount.path().join(name)).expect("link");
        }
        let files = imported_files(&config(), mount.path()).expect("files");
        let names: Vec<_> = files.keys().map(String::as_str).collect();
        assert_eq!(names, ["a.js"]);
    }

    /// The shipped files alone are enough to load the script elsewhere.
    #[test]
    fn a_script_runs_from_its_shipped_files() {
        let project = tempfile::tempdir().expect("tempdir");
        let script = "import http from 'loadr/http'; import { a } from './lib/a.js';
                      // import gone from 'gone'
                      export default () => a;";
        write(
            project.path(),
            &[
                ("package.json", "{}"),
                ("tests/t.js", script),
                (
                    "tests/lib/a.js",
                    "import users from '../users.json'; import pkg from 'pkg';
                     if (users.length + pkg !== 5) throw new Error('bad'); export const a = 1;",
                ),
                ("tests/users.json", "[1, 2]"),
                ("tests/unused.js", ""),
                (
                    "node_modules/pkg/package.json",
                    r#"{"exports": "./src/m.js"}"#,
                ),
                (
                    "node_modules/pkg/src/m.js",
                    "module.exports = require('./two') + require('dep');",
                ),
                ("node_modules/pkg/src/two.js", "module.exports = 2;"),
                (
                    "node_modules/pkg/node_modules/dep/index.js",
                    "module.exports = 1;",
                ),
            ],
        );
        let files = imported_files(&config(), &project.path().join("tests")).expect("files");
        let names: Vec<&str> = files.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "lib/a.js",
                "node_modules/pkg/node_modules/dep/index.js",
                "node_modules/pkg/package.json",
                "node_modules/pkg/src/m.js",
                "node_modules/pkg/src/two.js",
                "users.json",
            ]
        );

        let agent = tempfile::tempdir().expect("tempdir");
        write(agent.path(), &[("t.js", script)]);
        for (name, content) in &files {
            write(
                agent.path(),
                &[(name, std::str::from_utf8(content).expect("utf-8"))],
            );
        }
        JsEngine::new(&config(), agent.path()).expect("loads on the agent");
    }

    #[test]
    fn files_outside_the_plan_directory_are_an_error() {
        let project = tempfile::tempdir().expect("tempdir");
        write(
            project.path(),
            &[
                ("package.json", "{}"),
                ("shared.js", "export const a = 1;"),
                ("tests/t.js", "import { a } from '../shared.js';"),
            ],
        );
        let error = imported_files(&config(), &project.path().join("tests")).expect_err("outside");
        assert!(
            error.contains("outside the directory of the test plan"),
            "{error}"
        );
    }
}
