//! `loadr record` — capture live HTTP(S) traffic through a proxy and emit a
//! ready-to-run, auto-correlated loadr scenario. With `--browser`: open Chrome and
//! write a script with the clicks and keys.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::color::Colorize as _;
use clap::Args;

use loadr_record::{ca::Ca, Emit, Recording};

const BROWSER: &str = include_str!("../../templates/record.js");

#[derive(Args)]
pub struct RecordArgs {
    /// Open Chrome at this address and write what you do there, clicks and keys,
    /// as a script for `loadr/browser`. It ends when you close the window
    #[arg(long, value_name = "URL", conflicts_with_all = ["har", "trust", "listen", "ca_dir"])]
    pub browser: Option<String>,

    /// Address the recording proxy listens on
    #[arg(short, long, default_value = "127.0.0.1:8888")]
    pub listen: SocketAddr,

    /// Where to write the result (default: stdout)
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Emit the raw HAR document instead of a loadr scenario
    #[arg(long)]
    pub har: bool,

    /// Print the CA certificate location + trust instructions and exit
    #[arg(long)]
    pub trust: bool,

    /// Override the directory holding the recorder CA
    #[arg(long)]
    pub ca_dir: Option<PathBuf>,
}

pub fn execute(args: RecordArgs) -> anyhow::Result<i32> {
    if let Some(url) = &args.browser {
        return record_browser(url, args.output.as_deref());
    }
    // rustls needs a process-wide crypto provider for both the MITM server
    // certs and the upstream client.
    let _ = rustls::crypto::ring::default_provider().install_default();

    let ca_dir = args.ca_dir.clone().unwrap_or_else(Ca::default_dir);
    let ca = Ca::load_or_create(&ca_dir)?;
    let cert_path = ca_dir.join("record-ca-cert.pem");

    if args.trust {
        print_trust(&cert_path);
        return Ok(0);
    }

    let recording = Recording::new();
    let emit = if args.har { Emit::Har } else { Emit::Scenario };

    print_banner(&args.listen, &cert_path);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let cfg = loadr_record::RecordConfig {
            listen: args.listen,
            recording: recording.clone(),
            ca: Arc::new(ca),
        };
        tokio::select! {
            r = loadr_record::run(cfg) => { r?; }
            _ = tokio::signal::ctrl_c() => {
                eprintln!("\n{} stopping — {} transaction(s) captured",
                    "record:".red().bold(), recording.len());
            }
        }

        if recording.is_empty() {
            eprintln!(
                "{} nothing captured — was the proxy configured?",
                "warning:".yellow().bold()
            );
            return Ok::<i32, anyhow::Error>(0);
        }

        let (text, warnings) = loadr_record::render(&recording, emit)?;
        for w in &warnings {
            eprintln!("{} {w}", "note:".cyan().bold());
        }
        match &args.output {
            Some(path) => {
                std::fs::write(path, &text)?;
                eprintln!("{} wrote {}", "record:".green().bold(), path.display());
            }
            None => print!("{text}"),
        }
        Ok(0)
    })
}

fn record_browser(url: &str, output: Option<&Path>) -> anyhow::Result<i32> {
    let is_new = output.is_some_and(|path| !path.exists());
    if let Some(path) = output {
        anyhow::ensure!(
            crate::script_test::is_script(path),
            "--browser writes a script: end the name in .js or .ts"
        );
        // Before someone clicks through a whole shop for nothing.
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    }
    let url = match url.contains("://") {
        true => url.to_string(),
        false => format!("http://{url}"),
    };
    let dir = tempfile::tempdir()?;
    let day = serde_json::json!({
        "js": { "script": BROWSER, "timeout": "24h" },
        "scenarios": { "record": {
            "executor": "per-vu-iterations", "vus": 1, "iterations": 1,
            "max_duration": "24h", "graceful_stop": "1s", "exec": "default",
        } },
    });
    std::fs::write(dir.path().join("record.yaml"), day.to_string())?;
    let steps = dir.path().join("steps");
    eprintln!(
        "{} opening {url}. Close the window when you are done.",
        "record:".red().bold()
    );
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args(["run", "--quiet", "--console-output"])
        .args([&steps, &dir.path().join("record.yaml")])
        .stdout(std::process::Stdio::null())
        .env("LOADR_RECORD_URL", url);
    if std::env::var_os("LOADR_BROWSER_HEADLESS").is_none() {
        command.env("LOADR_BROWSER_HEADLESS", "false");
    }
    let mut child = command.spawn()?;
    // Ctrl-C ends the recording, not this program: it still has to write the script.
    let runtime = tokio::runtime::Runtime::new()?;
    let _guard = runtime.enter();
    runtime.spawn(async { while tokio::signal::ctrl_c().await.is_ok() {} });
    child.wait()?;

    let printed = std::fs::read_to_string(&steps).unwrap_or_default();
    let scripts = printed.lines().rev();
    // Between the time and the number of the VU.
    let mut scripts = scripts.filter_map(|line| -> Option<String> {
        let start = line.find('"')?;
        let mut values = serde_json::Deserializer::from_str(&line[start..]).into_iter();
        values.next()?.ok()
    });
    let Some(script) = scripts.find(|script| script.contains(".goto(")) else {
        if let Some(path) = output.filter(|_| is_new) {
            let _ = std::fs::remove_file(path);
        }
        anyhow::bail!("nothing was recorded");
    };
    match output {
        Some(path) => {
            std::fs::write(path, &script)?;
            let wrote = path.display();
            eprintln!("{} wrote {wrote}", "record:".green().bold());
            eprintln!("Try it: loadr run {wrote}");
        }
        None => print!("{script}"),
    }
    Ok(0)
}

fn print_banner(listen: &SocketAddr, cert_path: &std::path::Path) {
    eprintln!(
        "{} recording proxy on {}",
        "loadr record".red().bold(),
        listen.to_string().bold()
    );
    eprintln!("  Point your client at it, e.g.:");
    eprintln!(
        "    {}",
        format!("export HTTP_PROXY=http://{listen} HTTPS_PROXY=http://{listen}").dimmed()
    );
    eprintln!(
        "    {}",
        format!("curl -x http://{listen} https://example.com/").dimmed()
    );
    eprintln!(
        "  For HTTPS, trust the CA once: {}",
        format!("loadr record --trust  ({})", cert_path.display()).dimmed()
    );
    eprintln!("  {} to stop and emit the scenario.\n", "Ctrl-C".bold());
}

fn print_trust(cert_path: &std::path::Path) {
    println!("loadr record CA certificate:\n  {}\n", cert_path.display());
    println!("Trust it so the recorder can capture HTTPS (MITM on localhost only):\n");
    println!("  macOS:");
    println!("    sudo security add-trusted-cert -d -r trustRoot \\");
    println!(
        "      -k /Library/Keychains/System.keychain {}\n",
        cert_path.display()
    );
    println!("  Linux (Debian/Ubuntu):");
    println!(
        "    sudo cp {} /usr/local/share/ca-certificates/loadr-record.crt",
        cert_path.display()
    );
    println!("    sudo update-ca-certificates\n");
    println!("  Firefox / Chrome: import it under Settings → Certificates → Authorities.\n");
    println!("Remove it when you're done recording if you prefer — a new one is minted on demand.");
}
