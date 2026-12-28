//! The `loadr` binary.

mod color;
mod commands;
#[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64"))]
mod glibc;
mod load_flags;
mod logging;
mod output_flag;
mod progress;
mod report_html;
mod script_test;
mod secrets;

use clap::{Parser, Subcommand};
use loadr_config::ConfigError;
use loadr_core::Cause;

#[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64"))]
#[global_allocator]
static ALLOCATOR: glibc::Malloc = glibc::Malloc;

#[derive(Parser)]
#[command(
    name = "loadr",
    version,
    about = "A modern load testing platform in one binary",
    long_about = "loadr runs declarative YAML load tests with embedded JavaScript, six built-in \
                  protocols, plugins, distributed agents and a live web UI.\n\
                  Docs: https://loadr.io/docs/",
    propagate_version = true
)]
struct Cli {
    /// Reduce output (errors only)
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    quiet: u8,
    /// Increase output (-v: debug, -vv: trace)
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,
    /// Disable colored output
    #[arg(long, global = true)]
    no_color: bool,
    /// Where log lines go: `stderr`, `stdout`, `none`, `file=PATH` or
    /// `loki=URL`. A file and Loki take `,level=LEVEL`, Loki `,label.NAME=VALUE`
    #[arg(
        long,
        global = true,
        env = "LOADR_LOG_OUTPUT",
        default_value = "stderr"
    )]
    log_output: String,
    #[arg(
        long,
        global = true,
        env = "LOADR_LOG_FORMAT",
        value_enum,
        default_value = "text"
    )]
    log_format: logging::LogFormat,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a test (standalone, or submit to a controller)
    Run(Box<commands::run::RunArgs>),
    /// Write a first test to start from
    New(commands::new::NewArgs),
    /// Pack a test and all the files it needs into one file, to run anywhere
    Archive(Box<commands::archive::ArchiveArgs>),
    /// List the files and modules that a test needs
    Deps(Box<commands::archive::DepsArgs>),
    /// Print a script's options, or a YAML test with its defaults, as JSON
    Inspect(Box<commands::archive::InspectArgs>),
    /// Validate test files and print diagnostics
    Validate(commands::validate::ValidateArgs),
    /// Convert tests of other tools, HAR and access-log files to loadr YAML
    Convert(commands::convert::ConvertArgs),
    /// Compare two run summaries and flag regressions
    Compare(commands::compare::CompareArgs),
    /// Run a plan across a parameter matrix and compare the results
    Sweep(commands::sweep::SweepArgs),
    /// Generate adversarial payloads for algorithmic-complexity (DoS) testing
    Payload(commands::payload::PayloadArgs),
    /// Record live HTTP(S) traffic through a proxy into an auto-correlated scenario
    Record(commands::record::RecordArgs),
    /// Generate a scenario from an API contract (OpenAPI) with example data
    Gen(commands::gen::GenArgs),
    /// Explain a run summary in plain language (root-cause read)
    Explain(commands::explain::ExplainArgs),
    /// Generate a scenario from a natural-language description (LLM)
    Scenario(commands::scenario::ScenarioArgs),
    /// Let AI agents check and run tests, over the Model Context Protocol
    Mcp(commands::mcp::McpArgs),
    /// Durable run history + statistical regression detection
    #[command(subcommand)]
    History(commands::history::HistoryCommand),
    /// Faults in services on Kubernetes, and a proxy that makes them anywhere
    #[command(subcommand)]
    Chaos(commands::chaos::ChaosCommand),
    /// Run the tests that LoadTest resources in a Kubernetes cluster describe
    Operator(commands::chaos::OperatorArgs),
    /// Run the distributed-mode controller
    Controller(commands::controller::ControllerArgs),
    /// Run a load-generating agent
    Agent(commands::agent::AgentArgs),
    /// Manage plugins
    #[command(subcommand)]
    Plugin(commands::plugin::PluginCommand),
    /// Render an HTML report from a summary JSON file
    Report(commands::report::ReportArgs),
    /// Print the JSON Schema for loadr test definitions
    Schema,
    /// Generate shell completions
    Completions {
        /// Shell to generate for
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Print version information
    Version,
}

/// An error with a cause that has its own exit code.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
struct Failed {
    cause: Cause,
    message: String,
}

/// For `map_err`: the same error, for `cause`.
pub fn because<E: Into<anyhow::Error>>(cause: Cause) -> impl Fn(E) -> anyhow::Error {
    move |e| {
        let e = e.into();
        // Has more to say than its text.
        if e.is::<ConfigError>() {
            return e;
        }
        let message = format!("{e:#}");
        Failed { cause, message }.into()
    }
}

fn exit_code(error: &anyhow::Error) -> i32 {
    let own = error.downcast_ref::<Failed>().map(|failed| failed.cause);
    let engine = error.downcast_ref::<loadr_core::EngineError>();
    let config = error.downcast_ref::<ConfigError>();
    let config = config.filter(|e| !matches!(e, ConfigError::Io { .. }));
    let cause = own
        .or_else(|| engine?.cause())
        .or(config.map(|_| Cause::Config));
    cause.map_or(1, |cause| cause as i32)
}

fn main() {
    let cli = Cli::parse();
    let color = !cli.no_color && std::env::var_os("NO_COLOR").is_none();
    color::set(color);
    let filter = match (cli.quiet, cli.verbose) {
        (q, _) if q > 0 => "error",
        (_, 0) => "warn,loadr=info",
        (_, 1) => "info,loadr=debug",
        _ => "debug,loadr=trace",
    };
    if let Err(e) = logging::init(filter, &cli.log_output, cli.log_format, color) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }

    #[cfg(unix)]
    raise_open_file_limit();

    let code = match run(cli) {
        Ok(code) => code,
        Err(e) => {
            if let Some(ConfigError::Invalid(problems)) = e.downcast_ref() {
                for problem in problems {
                    eprintln!("{}", color::Colorize::red(&problem.to_string()));
                }
            }
            eprintln!("error: {e:#}");
            exit_code(&e)
        }
    };
    logging::finish();
    std::process::exit(code);
}

/// VUs need open files for their connections, scripted ones a few more. Systems
/// allow far more than the 1024 that a process usually starts with.
#[cfg(unix)]
fn raise_open_file_limit() {
    use rustix::process::{getrlimit, setrlimit, Resource};
    let limit = getrlimit(Resource::Nofile);
    // macOS reports "unlimited" and then refuses it.
    for most in [limit.maximum, Some(10_240)] {
        let mut new = limit;
        new.current = most;
        let raises = most.is_none() || most > limit.current;
        if !raises || setrlimit(Resource::Nofile, new).is_ok() {
            return;
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<i32> {
    match cli.command {
        Command::Run(args) => commands::run::execute(*args, cli.quiet > 0),
        Command::New(args) => commands::new::execute(args),
        Command::Archive(args) => commands::archive::archive(*args),
        Command::Chaos(command) => commands::chaos::execute(command),
        Command::Operator(args) => commands::chaos::operator(args),
        Command::Deps(args) => commands::archive::deps(*args),
        Command::Inspect(args) => commands::archive::inspect(*args),
        Command::Validate(args) => commands::validate::execute(args),
        Command::Convert(args) => commands::convert::execute(args),
        Command::Compare(args) => commands::compare::execute(args),
        Command::Sweep(args) => commands::sweep::execute(args),
        Command::Payload(args) => commands::payload::execute(args),
        Command::Record(args) => commands::record::execute(args),
        Command::Gen(args) => commands::gen::execute(args),
        Command::Explain(args) => commands::explain::execute(args),
        Command::Scenario(args) => commands::scenario::execute(args),
        Command::Mcp(args) => commands::mcp::execute(args),
        Command::History(cmd) => commands::history::execute(cmd),
        Command::Controller(args) => commands::controller::execute(args),
        Command::Agent(args) => commands::agent::execute(args),
        Command::Plugin(cmd) => commands::plugin::execute(cmd),
        Command::Report(args) => commands::report::execute(args),
        Command::Schema => {
            println!(
                "{}",
                serde_json::to_string_pretty(&loadr_config::json_schema())?
            );
            Ok(0)
        }
        Command::Completions { shell } => {
            use clap::CommandFactory;
            clap_complete::generate(shell, &mut Cli::command(), "loadr", &mut std::io::stdout());
            Ok(0)
        }
        Command::Version => {
            println!("loadr {}", env!("CARGO_PKG_VERSION"));
            println!(
                "  protocols: http/1.1, http/2, websocket, sse, grpc, graphql, tcp, udp, dns, ping, browser"
            );
            println!("  js engines: V8 (default), QuickJS");
            println!("  arch: {}", std::env::consts::ARCH);
            Ok(0)
        }
    }
}
