//! `loadr run` — standalone runs (optionally with the live web UI) and
//! submission to a distributed controller.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::prelude::{Engine as _, BASE64_STANDARD};
use clap::Args;
use loadr_core::EngineOptions;
use owo_colors::OwoColorize;
use serde_json::{Map, Value};

use crate::load_flags::LoadFlags;
use crate::script_test::{self, ScriptTest};

#[derive(Args)]
pub struct RunArgs {
    /// Test definition file (YAML), or a JavaScript/TypeScript test
    pub test: PathBuf,
    /// Environment override (`env.<name>` block), or `KEY=VALUE` to set a
    /// variable for this run. Repeatable.
    #[arg(short, long)]
    pub env: Vec<String>,
    /// Let scripts `open()` files below this directory too, not only those next
    /// to the test. Repeatable.
    #[arg(long, value_name = "DIR")]
    pub allow_read: Vec<PathBuf>,
    #[command(flatten)]
    pub load: LoadFlags,
    /// JSON file with options for scripts, which override them
    #[arg(short, long, env = "LOADR_CONFIG", value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// File of secrets for `secrets.get()`, one `NAME=VALUE` per line, or
    /// `SOURCE:FILE` for `secrets.source("SOURCE")`. Repeatable.
    #[arg(long, value_name = "FILE")]
    pub secrets: Vec<String>,
    /// Wait for a click on Resume in the web UI before starting the load.
    /// Implies --ui.
    #[arg(short, long)]
    pub paused: bool,
    /// Serve the web UI until Ctrl-C, also after the test. Same as --ui.
    #[arg(short, long)]
    pub linger: bool,
    /// Write what scripts print to a file
    #[arg(long, env = "LOADR_CONSOLE_OUTPUT", value_name = "PATH")]
    pub console_output: Option<String>,
    /// Serve the live web UI during the run
    #[arg(long)]
    pub ui: bool,
    /// Web UI bind address
    #[arg(long, default_value = "127.0.0.1:6464")]
    pub ui_bind: String,
    /// Write the end-of-run summary as JSON
    #[arg(long, value_name = "PATH")]
    pub summary_export: Option<PathBuf>,
    /// Write a JUnit XML report (thresholds + checks as testcases) for CI
    #[arg(long, value_name = "PATH")]
    pub junit: Option<PathBuf>,
    /// Extra output, `kind=value` (json=path, csv=path, prometheus=addr,
    /// influxdb=url,db, statsd=addr, otlp=endpoint). Repeatable.
    #[arg(long, value_name = "SPEC")]
    pub output: Vec<String>,
    /// Submit to a controller's API address (e.g. `controller-host:6464`)
    /// instead of running locally
    #[arg(long, value_name = "HOST:PORT")]
    pub controller: Option<String>,
    /// Plugins directory
    #[arg(long, env = "LOADR_PLUGINS_DIR")]
    pub plugins_dir: Option<PathBuf>,
    /// Run only scenarios that carry at least one of these tags (comma-separated).
    #[arg(long, value_delimiter = ',')]
    pub tags: Vec<String>,
    /// Skip scenarios that carry any of these tags (comma-separated).
    #[arg(long, value_delimiter = ',')]
    pub exclude_tags: Vec<String>,
    /// Log every HTTP request and response, with bodies or only `headers`.
    /// Logins and cookies are left out.
    #[arg(
        long,
        value_enum,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "full"
    )]
    pub http_debug: Option<HttpDebug>,
    /// What to print at the end
    #[arg(
        long,
        env = "LOADR_SUMMARY_MODE",
        value_enum,
        default_value = "compact",
        value_name = "MODE"
    )]
    pub summary_mode: SummaryMode,
    /// Find slow script lines: profile one VU (on V8) and write a `.cpuprofile`
    /// for Chrome DevTools or VS Code.
    #[arg(long, value_name = "PATH", conflicts_with = "controller")]
    pub profile: Option<PathBuf>,
    /// Debug one VU (on V8) with Chrome DevTools. The VU waits for the debugger
    /// and stops on the script's first line. Loopback addresses only.
    #[arg(
        long,
        value_name = "HOST:PORT",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "127.0.0.1:9229",
        conflicts_with_all = ["controller", "profile"]
    )]
    pub inspect: Option<std::net::SocketAddr>,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum HttpDebug {
    Headers,
    Full,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum SummaryMode {
    /// The figures of the whole test
    Compact,
    /// Those of each group and scenario too
    Full,
    /// Nothing
    Disabled,
}

pub fn execute(args: RunArgs, quiet: bool) -> anyhow::Result<i32> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        match &args.controller {
            Some(addr) => submit_remote(&args, addr).await,
            None => run_local(args, quiet).await,
        }
    })
}

/// Decide whether the plan needs a JS engine.
fn plan_uses_js(plan: &loadr_config::TestPlan) -> bool {
    if plan.js.is_some() {
        return true;
    }
    fn step_uses(step: &loadr_config::Step) -> bool {
        match step {
            loadr_config::Step::Js(_) => true,
            // `while`/`if` conditions are JS expressions.
            loadr_config::Step::While(_) | loadr_config::Step::If(_) => true,
            loadr_config::Step::Group(g) => g.steps.iter().any(step_uses),
            loadr_config::Step::Repeat(r) => r.steps.iter().any(step_uses),
            loadr_config::Step::Random(r) => {
                r.choices.iter().any(|c| c.steps.iter().any(step_uses))
            }
            loadr_config::Step::Retry(r) => r.until.is_some() || r.steps.iter().any(step_uses),
            loadr_config::Step::Foreach(f) => {
                f.items
                    .as_str()
                    .map(|s| s.contains("${js:"))
                    .unwrap_or(false)
                    || f.steps.iter().any(step_uses)
            }
            loadr_config::Step::Switch(sw) => {
                sw.value.contains("${js:")
                    || sw.cases.values().any(|st| st.iter().any(step_uses))
                    || sw.default.iter().any(step_uses)
            }
            loadr_config::Step::During(d) => d.steps.iter().any(step_uses),
            loadr_config::Step::Parallel(p) => p.branches.iter().any(|b| b.iter().any(step_uses)),
            loadr_config::Step::Rendezvous(_) => false,
            loadr_config::Step::Request(r) => {
                let text_has_js = |s: &str| s.contains("${js:");
                r.url.contains("${js:")
                    || r.headers.values().any(|v| text_has_js(v))
                    || r.params.values().any(|v| text_has_js(v))
                    || r.assert
                        .iter()
                        .chain(r.checks.iter())
                        .any(|c| matches!(c, loadr_config::Condition::Js { .. }))
            }
            loadr_config::Step::ThinkTime(_) => false,
        }
    }
    plan.scenarios
        .values()
        .any(|s| s.exec.is_some() || s.flow.iter().any(step_uses))
}

/// Build a fully wired engine for a plan (protocols, JS, outputs, plugins).
pub fn build_engine(
    plan: loadr_config::TestPlan,
    base_dir: PathBuf,
    run_id: Option<String>,
    extra_outputs: Vec<Box<dyn loadr_core::Output>>,
    plugins_dir: Option<&Path>,
    devtools: Option<loadr_js::DevTools>,
    how: EngineOptions,
) -> anyhow::Result<(
    loadr_core::Engine,
    Vec<Box<dyn loadr_plugin_api::ServicePlugin>>,
)> {
    let mut protocols = loadr_protocols::builtin_registry(&plan.defaults.http, &base_dir)
        .map_err(|e| anyhow::anyhow!("protocol setup failed: {e}"))?;

    // Browser protocol lives in its own crate (pulls in headless Chrome via CDP).
    // The handler is lazy — Chrome only launches on first `protocol: browser` use.
    protocols.register(std::sync::Arc::new(
        loadr_browser::BrowserHandler::from_config(&plan.defaults.http)
            .map_err(|e| anyhow::anyhow!("browser protocol setup failed: {e}"))?,
    ));

    // Plugins declared in the plan.
    let plugins_dir = plugins_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(loadr_plugin_api::default_plugins_dir);
    let mut outputs = extra_outputs;
    let mut services: Vec<Box<dyn loadr_plugin_api::ServicePlugin>> = Vec::new();
    for plugin_ref in &plan.plugins {
        if !plugin_ref.enabled {
            continue;
        }
        let loaded = loadr_plugin_api::PluginRegistry::load_ref(plugin_ref, &plugins_dir)
            .map_err(|e| anyhow::anyhow!("plugin `{}`: {e}", plugin_ref.name))?;
        match loaded {
            loadr_plugin_api::LoadedPlugin::Protocol(handler) => protocols.register(handler),
            loadr_plugin_api::LoadedPlugin::Output(output) => outputs.push(output),
            loadr_plugin_api::LoadedPlugin::Service(service) => services.push(service),
            loadr_plugin_api::LoadedPlugin::Extractor(_)
            | loadr_plugin_api::LoadedPlugin::Assertion(_) => {
                tracing::info!(
                    plugin = %plugin_ref.name,
                    "extractor/assertion plugin loaded (used via `type: plugin` extract/assert entries)"
                );
            }
        }
    }

    // Built-in outputs from the plan.
    outputs.extend(
        loadr_outputs::build_outputs(&plan.outputs, &base_dir)
            .map_err(|e| anyhow::anyhow!("output setup failed: {e}"))?,
    );

    // JS engine when needed.
    let script: Option<Arc<dyn loadr_core::ScriptEngine>> = if plan_uses_js(&plan) {
        let default_cfg = loadr_config::JsConfig {
            script: Some(String::new()),
            ..Default::default()
        };
        let mut cfg = plan.js.clone().unwrap_or(default_cfg);
        if devtools.is_some() {
            anyhow::ensure!(
                cfg.engine != Some(loadr_config::JsRuntime::Quickjs),
                "--profile and --inspect need `js.engine: v8`"
            );
            cfg.engine = Some(loadr_config::JsRuntime::V8);
        }
        let mut engine = loadr_js::JsEngine::new(&cfg, &base_dir)
            .map_err(|e| anyhow::anyhow!("JS setup failed: {e}"))?;
        if let Some(devtools) = devtools {
            engine = engine.with_devtools(devtools);
        }
        Some(Arc::new(engine))
    } else {
        anyhow::ensure!(
            devtools.is_none(),
            "--profile and --inspect need a test that uses JavaScript"
        );
        None
    };

    let engine = loadr_core::Engine::new(
        plan,
        base_dir,
        EngineOptions {
            run_id,
            protocols,
            script,
            outputs,
            ..how
        },
    )?;
    Ok((engine, services))
}

/// Load a YAML test, printing what is wrong with it.
fn load_yaml(
    path: &Path,
    opts: &loadr_config::LoadOptions,
) -> anyhow::Result<loadr_config::Loaded> {
    match loadr_config::load_file(path, opts) {
        Ok(loaded) => Ok(loaded),
        Err(loadr_config::ConfigError::Invalid(diags)) => {
            for d in &diags {
                eprintln!("{}", d.to_string().red());
            }
            anyhow::bail!("test definition is invalid");
        }
        Err(loadr_config::ConfigError::Deserialize(d)) => {
            eprintln!("{}", d.to_string().red());
            anyhow::bail!("test definition failed to parse");
        }
        Err(e) => Err(e.into()),
    }
}

/// Load the script to run, with the options of `--config` below its own and
/// those of the other flags above them.
fn load_script(args: &RunArgs, opts: &loadr_config::LoadOptions) -> anyhow::Result<ScriptTest> {
    let below = match &args.config {
        None => Map::new(),
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| anyhow::anyhow!("--config {}: {e}", path.display()))?;
            serde_json::from_str(&text)
                .map_err(|e| anyhow::anyhow!("--config {}: {e}", path.display()))?
        }
    };
    let mut above = args.load.load()?;
    above.extend(args.load.settings()?);
    script_test::load(&args.test, below, above, opts)
}

/// Add the secrets in `file` (`FILE` or `SOURCE:FILE`) to the plan's.
fn read_secrets(file: &str, plan: &mut loadr_config::TestPlan) -> anyhow::Result<()> {
    // `C:` is a drive.
    let named = file.split_once(':').filter(|(name, _)| name.len() > 1);
    let (source, path) = named.map_or((None, file), |(name, path)| (Some(name), path));
    let text =
        std::fs::read_to_string(path).map_err(|e| anyhow::anyhow!("--secrets {path}: {e}"))?;
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            // Without the line, which may be a secret.
            anyhow::bail!("--secrets {path}: line {} is not NAME=VALUE", number + 1);
        };
        let name = match source {
            Some(source) => format!("{source}:{}", name.trim()),
            None => name.trim().to_string(),
        };
        let secret = loadr_config::SecretSource {
            value: Some(value.trim().to_string()),
            ..Default::default()
        };
        plan.secrets.insert(name, secret);
    }
    Ok(())
}

/// Change how much load the only scenario of a YAML test runs.
fn override_load(plan: &mut loadr_config::TestPlan, flags: &LoadFlags) -> anyhow::Result<()> {
    use loadr_config::ExecutorKind;
    let options = flags.load()?;
    if options.is_empty() {
        return Ok(());
    }
    anyhow::ensure!(
        plan.scenarios.len() == 1,
        "--vus, --duration, --iterations, --stage and --once need a test with one scenario"
    );
    let changed = loadr_convert::plan_from_options(Some(&options)).0;
    let changed = changed.scenarios.into_values().next().unwrap_or_default();
    let scenario = plan.scenarios.values_mut().next().expect("one scenario");
    // More users or more time keep the kind of load.
    if flags.once || flags.iterations.is_some() || !flags.stage.is_empty() {
        scenario.executor = changed.executor;
        scenario.stages = changed.stages;
        scenario.iterations = changed.iterations;
        scenario.max_duration = changed.max_duration.or(scenario.max_duration);
        scenario.start_vus = changed.start_vus;
        let ramps = changed.executor == ExecutorKind::RampingVus;
        scenario.vus = changed.vus.or(scenario.vus).filter(|_| !ramps);
        scenario.duration = None;
        scenario.rate = None;
        scenario.start_rate = None;
        scenario.time_unit = None;
        scenario.pre_allocated_vus = None;
        scenario.max_vus = None;
    } else {
        if let Some(vus) = flags.vus {
            scenario.vus = Some(vus);
        }
        if let Some(duration) = &flags.duration {
            let duration = loadr_config::Dur::parse(duration).map_err(|e| anyhow::anyhow!(e))?;
            scenario.duration = Some(duration);
        }
    }
    Ok(())
}

async fn run_local(args: RunArgs, quiet: bool) -> anyhow::Result<i32> {
    let mut opts = loadr_config::LoadOptions::new();
    opts.env = script_test::apply_env(&args.env)?;
    loadr_core::script::allow_reads(&args.allow_read).map_err(anyhow::Error::msg)?;
    opts.check_files = true;
    let (loaded, yaml, options) = if script_test::is_script(&args.test) {
        let test = load_script(&args, &opts)?;
        (test.loaded, test.yaml, test.options)
    } else {
        let yaml = std::fs::read_to_string(&args.test).unwrap_or_default();
        (load_yaml(&args.test, &opts)?, yaml, Map::new())
    };
    for d in &loaded.diagnostics {
        if d.severity == loadr_config::Severity::Warning && !quiet {
            eprintln!("{}", d.to_string().yellow());
        }
    }
    let mut plan = loaded.plan;

    if !script_test::is_script(&args.test) {
        let problems = loadr_convert::apply_options(&mut plan, &args.load.settings()?);
        if let Some(warning) = problems.first() {
            anyhow::bail!("{}: {}", warning.element, warning.message);
        }
    }
    for file in &args.secrets {
        read_secrets(file, &mut plan)?;
    }

    // What a script can ask for too.
    let asked = |name: &str| options.get(name).is_some_and(|value| *value == true);
    // The HTTP handler reads this env var.
    let http_debug = match options.get("httpDebug") {
        Some(Value::Bool(true)) => Some("headers".to_string()),
        Some(Value::String(what)) if !what.is_empty() => Some(what.clone()),
        _ => None,
    };
    let http_debug = match args.http_debug {
        Some(HttpDebug::Headers) => Some("headers".to_string()),
        Some(HttpDebug::Full) => Some("full".to_string()),
        None => http_debug,
    };
    if let Some(what) = http_debug {
        std::env::set_var("LOADR_HTTP_DEBUG", what);
    }
    let console = options.get("consoleOutput").and_then(Value::as_str);
    if let Some(path) = &args.console_output {
        crate::logging::console_to(path.as_ref())?;
    } else if let Some(path) = console.filter(|path| !path.is_empty()) {
        let roots = [Path::new("."), &loaded.base_dir];
        let path = loadr_core::script::output_file(path, roots, &[".log", ".txt"])
            .map_err(|problem| anyhow::anyhow!("consoleOutput: cannot write {path}: {problem}"))?;
        crate::logging::console_to(&path)?;
    }
    if args.load.no_thresholds || asked("noThresholds") {
        plan.thresholds.clear();
    }
    let segment = options.get("executionSegment").and_then(Value::as_str);
    let segment = args.load.execution_segment.as_deref().or(segment);
    let cuts = options.get("executionSegmentSequence");
    let cuts = cuts.and_then(Value::as_str).filter(|cuts| !cuts.is_empty());
    let cuts = args.load.execution_segment_sequence.as_deref().or(cuts);
    let partition = segment.map(|text| {
        loadr_core::Partition::parse(text, cuts).ok_or_else(|| {
            let of = cuts.map(|cuts| format!(" of `{cuts}`")).unwrap_or_default();
            anyhow::anyhow!("`{text}` is not a part{of}, such as `1/4:1/2` or `10%`")
        })
    });
    let how = EngineOptions {
        partition: partition.transpose()?,
        no_setup: args.load.no_setup || asked("noSetup"),
        no_teardown: args.load.no_teardown || asked("noTeardown"),
        paused: args.paused || asked("paused"),
        summary_sections: args.summary_mode == SummaryMode::Full,
        ..Default::default()
    };
    let serve_ui = args.ui || args.linger || how.paused || asked("linger");

    // --scenario: keep only the named ones.
    for name in &args.load.scenario {
        let known: Vec<_> = plan.scenarios.keys().map(String::as_str).collect();
        anyhow::ensure!(
            plan.scenarios.contains_key(name),
            "there is no scenario `{name}`, only {}",
            known.join(", ")
        );
    }
    if !args.load.scenario.is_empty() {
        plan.scenarios
            .retain(|name, _| args.load.scenario.contains(name));
    }

    // --tags / --exclude-tags: keep only scenarios matching the tag filter.
    if !args.tags.is_empty() || !args.exclude_tags.is_empty() {
        let before = plan.scenarios.len();
        plan.scenarios.retain(|_, s| {
            let tags: std::collections::BTreeSet<&str> =
                s.tags.values().map(String::as_str).collect();
            let included =
                args.tags.is_empty() || args.tags.iter().any(|t| tags.contains(t.as_str()));
            let excluded = args.exclude_tags.iter().any(|t| tags.contains(t.as_str()));
            included && !excluded
        });
        if plan.scenarios.is_empty() {
            anyhow::bail!(
                "no scenarios match the tag filter (had {before}); checked --tags {:?} / --exclude-tags {:?}",
                args.tags,
                args.exclude_tags
            );
        }
        if !quiet {
            eprintln!(
                "{} running {} of {before} scenario(s) after tag filter",
                "→".cyan(),
                plan.scenarios.len()
            );
        }
    }

    if !script_test::is_script(&args.test) {
        override_load(&mut plan, &args.load)?;
    }

    // Ad-hoc outputs.
    let mut extra_outputs: Vec<Box<dyn loadr_core::Output>> = Vec::new();
    if !args.output.is_empty() {
        let mut configs = Vec::new();
        for spec in &args.output {
            configs
                .push(crate::output_flag::parse_output_flag(spec).map_err(|e| anyhow::anyhow!(e))?);
        }
        extra_outputs.extend(
            loadr_outputs::build_outputs(&configs, &loaded.base_dir)
                .map_err(|e| anyhow::anyhow!(e))?,
        );
    }

    // Capture observe (system-metric correlation) config + thresholds before the
    // plan is moved into the engine; collection happens post-run against the
    // summary, and observe-metric thresholds are evaluated then too.
    let observe_cfg = plan.observe.clone();
    let plan_thresholds = plan.thresholds.clone();

    let profile = args.profile.as_ref().map(|_| Arc::default());
    let devtools = match (&profile, args.inspect) {
        (Some(profile), _) => Some(loadr_js::DevTools::Profile(Arc::clone(profile))),
        (None, Some(addr)) => {
            let inspector = loadr_js::Inspector::start(addr).map_err(|e| anyhow::anyhow!(e))?;
            eprintln!(
                "{} waiting for a debugger: open chrome://inspect in Chrome ({})",
                "→".cyan(),
                inspector.url()
            );
            Some(loadr_js::DevTools::Inspect(inspector))
        }
        (None, None) => None,
    };
    let (engine, mut services) = build_engine(
        plan,
        loaded.base_dir.clone(),
        None,
        extra_outputs,
        args.plugins_dir.as_deref(),
        devtools,
        how,
    )?;
    let handle = engine.handle();

    // Optional live web UI for this run.
    let mut ui_handle = None;
    if serve_ui {
        let backend = Arc::new(SingleRunBackend {
            handle: handle.clone(),
            name: args.test.display().to_string(),
            yaml,
            summary: parking_lot::Mutex::new(None),
            started_ms: loadr_core::metrics::now_millis(),
        });
        let config = loadr_plugin_webui::WebUiConfig {
            bind: args.ui_bind.parse()?,
            auth: Default::default(),
            backend: backend.clone(),
        };
        let served = loadr_plugin_webui::WebUi::serve(config).await?;
        eprintln!(
            "{} web UI at http://{}/ (run page: /#/runs/{})",
            "→".cyan(),
            served.addr,
            handle.run_id
        );
        ui_handle = Some((served, backend));
    }

    // Ctrl-C: first = graceful stop, second = kill.
    {
        let handle = handle.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                eprintln!(
                    "\n{} stopping gracefully (Ctrl-C again to abort)",
                    "!".yellow()
                );
                handle.stop("interrupted by user");
                if tokio::signal::ctrl_c().await.is_ok() {
                    handle.kill("interrupted twice");
                    std::process::exit(130);
                }
            }
        });
    }

    let progress = if quiet {
        None
    } else {
        Some(tokio::spawn(crate::progress::show_progress(handle.clone())))
    };

    // `type: system` observe sources sample local /proc live — start them now.
    let system_samplers = loadr_outputs::observe::start_samplers(&observe_cfg);

    let mut result = engine.run().await?;

    if let Some(p) = progress {
        p.abort();
        eprintln!();
    }

    // Stop the system samplers and take their series (may be empty).
    let system_series = loadr_outputs::observe::stop_samplers(system_samplers);

    // observe: pull system metrics for the run window and overlay them on the
    // timeline so the report shows load↔system correlation. Best-effort — a
    // failing source never fails the run.
    if !observe_cfg.is_empty() && !result.summary.timeline.is_empty() {
        let start_ms = result.summary.started_ms as i64;
        let end_ms = result.summary.ended_ms as i64;
        let step = loadr_outputs::observe::step_for(&result.summary.timeline);
        let mut series =
            loadr_outputs::observe::collect(&observe_cfg, start_ms, end_ms, step).await;
        series.extend(system_series);
        if !series.is_empty() {
            loadr_outputs::observe::attach(&mut result.summary, &series);
            eprintln!(
                "{} observed {} system-metric series for correlation",
                "✓".green(),
                series.len()
            );

            // Evaluate thresholds that target an observed metric (post-run gate
            // on target health). Replace the engine's no-sample placeholders for
            // those metrics, then recompute pass/fail + the exit code.
            let observed_thresholds =
                loadr_outputs::observe::evaluate_thresholds(&plan_thresholds, &series);
            if !observed_thresholds.is_empty() {
                result.summary.thresholds.retain(|t| {
                    !observed_thresholds
                        .iter()
                        .any(|o| o.metric == t.metric && o.expression == t.expression)
                });
                result.summary.thresholds.extend(observed_thresholds);
                result.summary.thresholds_passed =
                    result.summary.thresholds.iter().all(|t| t.passed);
                result.passed = result.summary.thresholds_passed;
            }
        }
    }
    // A JS handleSummary() return value replaces the default console summary.
    if let Some(custom) = &result.custom_summary {
        print!("{custom}");
        if !custom.ends_with('\n') {
            println!();
        }
    } else if args.summary_mode != SummaryMode::Disabled {
        print!("{}", colorize_summary(&result.summary.render_console()));
    }

    for (path, content) in &result.summary_files {
        script_test::write_summary(path, content, Path::new("."), &loaded.base_dir)
            .map_err(|e| anyhow::anyhow!("handleSummary() cannot write {path}: {e}"))?;
        eprintln!("{} summary written to {path}", "✓".green());
    }

    if let (Some(path), Some(profile)) = (&args.profile, &profile) {
        std::fs::write(path, profile.to_json())?;
        eprintln!("slowest script lines (one VU, not counting sleeps and requests):");
        for (share, place) in profile.slowest_lines(10) {
            eprintln!("  {:5.1}%  {place}", share * 100.0);
        }
        eprintln!("{} profile written to {}", "✓".green(), path.display());
    }
    if let Some(path) = &args.summary_export {
        std::fs::write(path, serde_json::to_string_pretty(&result.summary)?)?;
        eprintln!("{} summary exported to {}", "✓".green(), path.display());
    }
    if let Some(path) = &args.junit {
        std::fs::write(path, result.summary.render_junit())?;
        eprintln!("{} JUnit report written to {}", "✓".green(), path.display());
    }
    if let Some((served, backend)) = ui_handle {
        *backend.summary.lock() = Some(result.summary.clone());
        eprintln!(
            "{} web UI still serving results at http://{}/ — Ctrl-C to exit",
            "→".cyan(),
            served.addr
        );
        let _ = tokio::signal::ctrl_c().await;
        served.shutdown().await;
    }
    for service in &mut services {
        service.stop();
    }

    Ok(exit_code(&result))
}

fn exit_code(result: &loadr_core::RunResult) -> i32 {
    if result.passed && result.aborted.is_none() {
        0
    } else {
        loadr_core::EXIT_THRESHOLD_FAILED
    }
}

fn colorize_summary(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.trim_start().starts_with('✓') {
                format!("{}\n", line.green())
            } else if line.trim_start().starts_with('✗') || line.trim_start().starts_with('!') {
                format!("{}\n", line.red())
            } else {
                format!("{line}\n")
            }
        })
        .collect()
}

/// Submit the test to a controller's REST API and stream its progress.
async fn submit_remote(args: &RunArgs, controller: &str) -> anyhow::Result<i32> {
    anyhow::ensure!(
        !args.env.iter().any(|entry| entry.contains('=')),
        "-e KEY=VALUE is not sent to agents; set the variable where they run"
    );
    anyhow::ensure!(
        args.allow_read.is_empty(),
        "--allow-read does not work with --controller: agents have only the test's own files"
    );
    let local = args.paused || !args.secrets.is_empty() || args.console_output.is_some();
    anyhow::ensure!(
        !local && args.http_debug.is_none() && args.summary_mode != SummaryMode::Full,
        "--paused, --secrets, --console-output, --http-debug and --summary-mode=full \
         do not work with --controller"
    );
    let flags = &args.load;
    let run = flags.no_setup || flags.no_teardown || flags.execution_segment.is_some();
    anyhow::ensure!(
        !run && !flags.no_thresholds && flags.scenario.is_empty(),
        "--no-setup, --no-teardown, --no-thresholds, --execution-segment and --scenario \
         do not work with --controller"
    );
    let mut load_opts = loadr_config::LoadOptions::new();
    load_opts.env = script_test::apply_env(&args.env)?;
    let (plan, yaml) = if script_test::is_script(&args.test) {
        let ScriptTest { loaded, yaml, .. } = load_script(args, &load_opts)?;
        anyhow::ensure!(
            loaded.plan.defaults.http.tls.identities.is_empty(),
            "`tlsAuth` keys are not sent to agents; use a YAML test with `defaults.http.tls`"
        );
        (loaded.plan, yaml)
    } else {
        anyhow::ensure!(
            flags.load()?.is_empty() && flags.settings()?.is_empty(),
            "the load and HTTP flags change only scripts with --controller"
        );
        let yaml = std::fs::read_to_string(&args.test)?;
        (loadr_config::load_str(&yaml, &load_opts)?.plan, yaml)
    };
    let base = if controller.starts_with("http") {
        controller.trim_end_matches('/').to_string()
    } else {
        format!("http://{controller}")
    };
    let client = crate::commands::controller::http_client();

    let dir = args.test.parent().unwrap_or(Path::new("")).join(".");
    let files = crate::commands::controller::collect_files(&plan, &[dir])
        .map_err(|e| anyhow::anyhow!(e))?;
    let files: std::collections::BTreeMap<_, _> = files
        .into_iter()
        .map(|(path, content)| (path, BASE64_STANDARD.encode(content)))
        .collect();

    let body = serde_json::json!({
        "name": args.test.file_stem().and_then(|s| s.to_str()),
        "yaml": yaml,
        "env": load_opts.env,
        "files": files,
    });
    let resp = crate::commands::controller::http_json(
        &client,
        http::Method::POST,
        &format!("{base}/api/runs"),
        Some(&body),
    )
    .await?;
    let run_id = resp["run_id"]
        .as_str()
        .or_else(|| resp["id"].as_str())
        .ok_or_else(|| anyhow::anyhow!("controller did not return a run id: {resp}"))?
        .to_string();
    eprintln!("{} submitted run {run_id} to {base}", "→".cyan());

    // Poll until finished.
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let info = crate::commands::controller::http_json(
            &client,
            http::Method::GET,
            &format!("{base}/api/runs/{run_id}"),
            None,
        )
        .await?;
        let state = info["run"]["state"]
            .as_str()
            .or_else(|| info["state"].as_str())
            .unwrap_or("unknown");
        match state {
            "finished" | "failed" => {
                let summary = crate::commands::controller::http_json(
                    &client,
                    http::Method::GET,
                    &format!("{base}/api/runs/{run_id}/summary"),
                    None,
                )
                .await?;
                if let Ok(summary) = serde_json::from_value::<loadr_core::Summary>(summary) {
                    print!("{}", colorize_summary(&summary.render_console()));
                    if let Some(path) = &args.summary_export {
                        std::fs::write(path, serde_json::to_string_pretty(&summary)?)?;
                    }
                    if let Some(path) = &args.junit {
                        std::fs::write(path, summary.render_junit())?;
                    }
                    let passed = summary.thresholds_passed && summary.aborted.is_none();
                    return Ok(if passed && state == "finished" {
                        0
                    } else {
                        loadr_core::EXIT_THRESHOLD_FAILED
                    });
                }
                return Ok(if state == "finished" { 0 } else { 1 });
            }
            _ => {
                eprint!("\r  remote run: {state}        ");
            }
        }
    }
}

/// Minimal UiBackend exposing exactly one externally-managed run.
struct SingleRunBackend {
    handle: loadr_core::RunHandle,
    name: String,
    yaml: String,
    summary: parking_lot::Mutex<Option<loadr_core::Summary>>,
    started_ms: u64,
}

#[async_trait::async_trait]
impl loadr_plugin_webui::UiBackend for SingleRunBackend {
    async fn start_test(
        &self,
        _name: Option<String>,
        _yaml: String,
        _env: Option<String>,
        _files: std::collections::BTreeMap<String, Vec<u8>>,
    ) -> Result<String, String> {
        Err("this UI is attached to a single `loadr run` invocation; use `loadr controller` to launch tests from the UI".into())
    }

    fn runs(&self) -> Vec<loadr_plugin_webui::RunInfo> {
        let (state, passed) = match self.handle.status() {
            loadr_core::RunStatus::Pending => ("pending", None),
            loadr_core::RunStatus::Running => ("running", None),
            loadr_core::RunStatus::Stopping => ("stopping", None),
            loadr_core::RunStatus::Finished { passed } => ("finished", Some(passed)),
        };
        let summary = self.summary.lock();
        vec![loadr_plugin_webui::RunInfo {
            run_id: self.handle.run_id.to_string(),
            name: Some(self.name.clone()),
            state: state.to_string(),
            passed,
            started_ms: self.started_ms,
            ended_ms: summary.as_ref().map(|s| s.ended_ms),
            scenarios: summary
                .as_ref()
                .map(|s| s.scenarios.clone())
                .unwrap_or_default(),
            agents: Vec::new(),
        }]
    }

    fn run_handle(&self, run_id: &str) -> Option<loadr_core::RunHandle> {
        (run_id == &*self.handle.run_id).then(|| self.handle.clone())
    }

    fn run_snapshot(&self, run_id: &str) -> Option<Arc<loadr_core::Snapshot>> {
        (run_id == &*self.handle.run_id).then(|| self.handle.snapshot())
    }

    fn run_thresholds(&self, run_id: &str) -> Vec<loadr_core::ThresholdStatus> {
        if run_id == &*self.handle.run_id {
            self.handle.threshold_statuses().as_ref().clone()
        } else {
            Vec::new()
        }
    }

    fn run_summary(&self, run_id: &str) -> Option<loadr_core::Summary> {
        (run_id == &*self.handle.run_id)
            .then(|| self.summary.lock().clone())
            .flatten()
    }

    async fn stop_run(&self, run_id: &str, kill: bool) -> Result<(), String> {
        if run_id != &*self.handle.run_id {
            return Err("unknown run".into());
        }
        if kill {
            self.handle.kill("killed from web UI");
        } else {
            self.handle.stop("stopped from web UI");
        }
        Ok(())
    }

    async fn pause_run(&self, run_id: &str, paused: bool) -> Result<(), String> {
        if run_id != &*self.handle.run_id {
            return Err("unknown run".into());
        }
        self.handle.pause(paused);
        Ok(())
    }

    async fn scale_run(&self, run_id: &str, scenario: &str, vus: u64) -> Result<(), String> {
        if run_id != &*self.handle.run_id {
            return Err("unknown run".into());
        }
        self.handle.scale(scenario, vus)
    }

    fn agents(&self) -> Vec<loadr_plugin_webui::AgentView> {
        Vec::new()
    }

    fn tests(&self) -> Vec<loadr_plugin_webui::StoredTest> {
        vec![loadr_plugin_webui::StoredTest {
            name: self.name.clone(),
            yaml: self.yaml.clone(),
            updated_ms: self.started_ms,
        }]
    }

    fn save_test(&self, _name: String, _yaml: String) -> Result<(), String> {
        Err("read-only in single-run mode".into())
    }

    fn delete_test(&self, _name: &str) -> Result<(), String> {
        Err("read-only in single-run mode".into())
    }

    fn recent_logs(&self) -> Vec<loadr_plugin_webui::LogLine> {
        Vec::new()
    }
}
