//! Tests written entirely in JavaScript or TypeScript: the script's `options`
//! say what to run, its exported functions are the scenarios.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use loadr_config::{CustomMetric, Dur, JsConfig, Loaded, MetricKindSpec};

/// Longest a single iteration may take, sleeps and requests included.
const ITERATION_TIMEOUT_SECS: u64 = 600;

pub fn is_script(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str());
    matches!(extension, Some("js" | "mjs" | "ts" | "mts"))
}

/// Build the plan for the script at `path`. `vus` and `duration` replace the
/// load the script asks for. Also returns the plan as YAML.
pub fn load(
    path: &Path,
    vus: Option<u64>,
    duration: Option<&str>,
    opts: &loadr_config::LoadOptions,
) -> anyhow::Result<(Loaded, String)> {
    let base_dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file = path.file_name().context("not a file")?;
    let config = JsConfig {
        file: Some(PathBuf::from(file)),
        timeout: Some(Dur::from_secs(ITERATION_TIMEOUT_SECS)),
        standalone: true,
        ..Default::default()
    };
    let script = loadr_js::JsEngine::new(&config, base_dir)
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;

    let mut options = match script.options() {
        serde_json::Value::Null => None,
        serde_json::Value::Object(options) => Some(options.clone()),
        _ => anyhow::bail!("`options` must be an object"),
    };
    if let Some(duration) = duration {
        let options = options.get_or_insert_default();
        for replaced in ["scenarios", "stages", "iterations"] {
            options.remove(replaced);
        }
        options.insert("duration".to_string(), duration.into());
    }
    if let Some(vus) = vus {
        let options = options.get_or_insert_default();
        options.insert("vus".to_string(), vus.into());
    }
    let (mut plan, warnings) = loadr_convert::plan_from_options(options.as_ref());
    for warning in warnings {
        tracing::warn!("{}: {}", warning.element, warning.message);
    }

    plan.name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    for (name, scenario) in &mut plan.scenarios {
        let function = scenario.exec.get_or_insert_with(|| "default".to_string());
        anyhow::ensure!(
            loadr_core::ScriptEngine::has_function(&script, function),
            "scenario `{name}` runs `{function}`, but {} does not export that function",
            path.display()
        );
    }
    for (name, kind) in script.metrics() {
        let kind = match kind.as_str() {
            "counter" => MetricKindSpec::Counter,
            "gauge" => MetricKindSpec::Gauge,
            "rate" => MetricKindSpec::Rate,
            _ => MetricKindSpec::Trend,
        };
        let metric = CustomMetric {
            kind,
            description: None,
            time: false,
        };
        plan.metrics.insert(name, metric);
    }
    plan.js = Some(config);

    let yaml = serde_yaml::to_string(&plan)?;
    let loaded = loadr_config::load_str_with_base(&yaml, base_dir, opts)?;
    Ok((loaded, yaml))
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

/// Write a file that `handleSummary()` returned. Scripts may contain downloaded
/// code, so it must land in `cwd` (which `path` is relative to) or `test_dir`,
/// and never on a symlink, in something hidden such as `.git` or `.bashrc`, or on
/// anything but a report: source code and project files run or steer other tools.
pub fn write_summary(path: &str, content: &str, cwd: &Path, test_dir: &Path) -> anyhow::Result<()> {
    let target = cwd.join(path);
    let name = target.file_name().context("it is not a file name")?;
    let dir = target.parent().unwrap_or(cwd).canonicalize()?;
    let target = dir.join(name);
    let inside = [cwd, test_dir]
        .iter()
        .filter_map(|root| target.strip_prefix(root.canonicalize().ok()?).ok())
        .any(|inner| !inner.iter().any(|part| part.as_encoded_bytes()[0] == b'.'));
    anyhow::ensure!(
        inside,
        "it must be a visible file in the working directory or the test's directory"
    );
    let name = name.to_string_lossy().to_ascii_lowercase();
    let is_report = [".json", ".html", ".txt", ".xml", ".csv", ".md"]
        .iter()
        .any(|extension| name.ends_with(extension));
    anyhow::ensure!(
        is_report,
        "its name must end in .json, .html, .txt, .xml, .csv or .md"
    );
    let in_packages = target.iter().any(|part| part == "node_modules");
    anyhow::ensure!(
        !in_packages && !PROJECT_FILES.contains(&name.as_str()),
        "it is a project file"
    );
    anyhow::ensure!(!target.is_symlink(), "it is a symbolic link");
    std::fs::write(&target, content)?;
    Ok(())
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
