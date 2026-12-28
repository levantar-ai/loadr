//! Tests written entirely in JavaScript or TypeScript: the script's `options`
//! say what to run, its exported functions are the scenarios.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use loadr_config::{CustomMetric, Dur, JsConfig, Loaded, MetricKindSpec};
use loadr_core::Cause;
use serde_json::{Map, Value};

use crate::because;
use crate::load_flags::put_over;

/// Longest a single iteration may take, sleeps and requests included.
const ITERATION_TIMEOUT_SECS: u64 = 600;

pub fn is_script(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str());
    matches!(extension, Some("js" | "mjs" | "ts" | "mts"))
}

/// A test that a script describes.
pub struct ScriptTest {
    pub loaded: Loaded,
    /// The plan as text.
    pub yaml: String,
    /// The script's `options`, with everything that takes precedence over them.
    pub options: Map<String, Value>,
}

fn base_dir(path: &Path) -> &Path {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    dir.unwrap_or(Path::new("."))
}

/// Build the plan for the script at `path`. `below` are options that the script
/// can override, those in `above` replace its own.
pub fn load(
    path: &Path,
    below: Map<String, Value>,
    above: Map<String, Value>,
    opts: &loadr_config::LoadOptions,
) -> anyhow::Result<ScriptTest> {
    let file = path.file_name().context("not a file")?;
    std::fs::metadata(path).with_context(|| path.display().to_string())?;
    let config = JsConfig {
        file: Some(PathBuf::from(file)),
        timeout: Some(Dur::from_secs(ITERATION_TIMEOUT_SECS)),
        standalone: true,
        ..Default::default()
    };
    let script = loadr_js::JsEngine::new(&config, base_dir(path))
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
        .map_err(because(Cause::Script))?;
    settings(path, script, config, (below, above), opts).map_err(because(Cause::Config))
}

fn settings(
    path: &Path,
    script: loadr_js::JsEngine,
    mut config: JsConfig,
    (below, above): (Map<String, Value>, Map<String, Value>),
    opts: &loadr_config::LoadOptions,
) -> anyhow::Result<ScriptTest> {
    let own = match script.options() {
        Value::Null => Map::new(),
        Value::Object(options) => options.clone(),
        _ => anyhow::bail!("`options` must be an object"),
    };
    // Scripts have no access to this machine, and native code would have all of it.
    let plugins = own.get("plugins").and_then(Value::as_array);
    anyhow::ensure!(
        !plugins.is_some_and(|all| all.iter().any(|plugin| !plugin["path"].is_null())),
        "options.plugins: a script cannot say where a plugin is. Install it, or give the \
         directory that has it to `loadr run --plugins-dir`"
    );
    let mut options = below;
    put_over(&mut options, own);
    put_over(&mut options, above);
    let (mut plan, warnings) = loadr_convert::plan_from_options(Some(&options));
    for warning in warnings {
        tracing::warn!("{}: {}", warning.element, warning.message);
    }

    // Without it the test would pass for the wrong reason.
    if let Some(chaos) = options.get("chaos").filter(|_| plan.chaos.is_empty()) {
        serde_json::from_value::<Vec<loadr_config::ChaosStep>>(chaos.clone())
            .map_err(|e| anyhow::anyhow!("options.chaos: {e}"))?;
    }

    plan.name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    plan.defaults.http.proxy_from_env = true;
    for (name, scenario) in &mut plan.scenarios {
        let function = scenario.exec.get_or_insert_with(|| "default".to_string());
        anyhow::ensure!(
            loadr_core::ScriptEngine::has_function(&script, function),
            "scenario `{name}` runs `{function}`, but {} does not export that function",
            path.display()
        );
    }
    for (name, (kind, time)) in script.metrics() {
        let kind = match kind.as_str() {
            "counter" => MetricKindSpec::Counter,
            "gauge" => MetricKindSpec::Gauge,
            "rate" => MetricKindSpec::Rate,
            _ => MetricKindSpec::Trend,
        };
        let metric = CustomMetric {
            kind,
            description: None,
            time,
        };
        plan.metrics.insert(name, metric);
    }
    let limits = plan.js.take().unwrap_or_default();
    config.setup_timeout = limits.setup_timeout;
    config.teardown_timeout = limits.teardown_timeout;
    config.summary_timeout = limits.summary_timeout;
    plan.js = Some(config);

    let yaml = serde_yaml::to_string(&plan)?;
    let mut loaded = loadr_config::load_str_with_base(&yaml, base_dir(path), opts)?;
    // All metrics of a script are known by now, so a rule about another one is a mistake.
    let mut problems = loaded.diagnostics.iter();
    if let Some(wrong) = problems.find(|d| d.path.starts_with("thresholds.")) {
        anyhow::bail!("{wrong}");
    }
    // Not in the text, which may be stored.
    loaded.plan.defaults.http.tls.identities = plan.defaults.http.tls.identities;
    Ok(ScriptTest {
        loaded,
        yaml,
        options,
    })
}

/// Take `KEY=VALUE` entries out of `-e` arguments and set them as environment
/// variables; what is left names the plan's `env:` block to apply.
pub fn apply_env(entries: &[String]) -> anyhow::Result<Option<String>> {
    let mut block = None;
    for entry in entries {
        match entry.split_once('=') {
            Some(("", _)) => anyhow::bail!("-e {entry}: the variable has no name"),
            Some((name, value)) => std::env::set_var(name, value),
            None if block.is_some() => anyhow::bail!("only one environment can be chosen with -e"),
            None => block = Some(entry.clone()),
        }
    }
    Ok(block)
}

/// `KEY=VALUE`.
pub fn variable(entry: &str) -> Result<(String, String), String> {
    match entry.split_once('=') {
        Some((name, value)) if !name.is_empty() => Ok((name.to_string(), value.to_string())),
        _ => Err("expected KEY=VALUE".to_string()),
    }
}

/// Write a file that `handleSummary()` returned. Source code is not a report:
/// it would be run by other tools.
pub fn write_summary(path: &str, content: &str, cwd: &Path, test_dir: &Path) -> anyhow::Result<()> {
    let kinds = [".json", ".html", ".txt", ".xml", ".csv", ".md"];
    loadr_core::script::write_file(path, content.as_bytes(), [cwd, test_dir], &kinds)
        .map_err(anyhow::Error::msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_stay_in_the_project() {
        let root = tempfile::tempdir().expect("dir");
        let cwd = root.path().join("cwd");
        let test_dir = root.path().join("tests");
        std::fs::create_dir_all(cwd.join(".git/hooks")).expect("mkdir");
        std::fs::create_dir_all(cwd.join("out")).expect("mkdir");
        std::fs::create_dir_all(cwd.join("node_modules")).expect("mkdir");
        std::fs::create_dir_all(&test_dir).expect("mkdir");
        let write = |path: &str| write_summary(path, "x", &cwd, &test_dir);

        for allowed in ["summary.json", "out/a.txt", "../tests/b.txt"] {
            write(allowed).expect(allowed);
            assert!(cwd.join(allowed).is_file(), "{allowed}");
        }
        let absolute = root.path().join("evil.txt");
        for refused in [
            "../evil.txt",
            absolute.to_str().expect("utf-8"),
            ".git/hooks/pre-commit",
            "out/../.bashrc",
            "missing/a.txt",
            "test.js",
            "Makefile",
            "Package.json",
            "node_modules/a.json",
            "..",
        ] {
            assert!(write(refused).is_err(), "{refused}");
        }
        assert!(!absolute.exists());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&absolute, cwd.join("link.txt")).expect("symlink");
            std::os::unix::fs::symlink(root.path(), cwd.join("up")).expect("symlink");
            assert!(write("link.txt").is_err() && write("up/evil.txt").is_err());
            assert!(!absolute.exists());
        }
    }
}
