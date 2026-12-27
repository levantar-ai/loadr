//! Where log lines go: the terminal, a file, or Grafana Loki. What scripts print
//! can have a file of its own.

use std::fs::File;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context as _;
use tracing::{Level, Metadata};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter};

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum LogFormat {
    Text,
    Json,
    /// The message and nothing else
    Raw,
}

static OUTPUT: OnceLock<Output> = OnceLock::new();
/// The file for what scripts print.
static CONSOLE: OnceLock<Mutex<File>> = OnceLock::new();
/// The end of the thread that sends to Loki.
static LOKI: Mutex<Option<Loki>> = Mutex::new(None);

enum Output {
    Stderr,
    Stdout,
    None,
    File(Mutex<File>),
    Loki(Mutex<mpsc::Sender<Line>>),
}

struct Line {
    level: Level,
    nanos: u128,
    text: String,
}

struct Loki {
    thread: std::thread::JoinHandle<()>,
}

fn open(path: &Path) -> anyhow::Result<Mutex<File>> {
    let file = File::options().create(true).append(true).open(path);
    Ok(Mutex::new(file.with_context(|| {
        format!("cannot open the log file {}", path.display())
    })?))
}

/// From now on, write what scripts print to `path`.
pub fn console_to(path: &Path) -> anyhow::Result<()> {
    let _ = CONSOLE.set(open(path)?);
    Ok(())
}

/// `output` is `stderr`, `stdout`, `none`, `file=PATH` or `loki=URL`; the last two
/// take `,level=LEVEL`, and Loki `,label.NAME=VALUE` too.
pub fn init(filter: &str, output: &str, format: LogFormat, color: bool) -> anyhow::Result<()> {
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;
    use tracing_subscriber::{fmt, EnvFilter, Layer as _};

    let (kind, rest) = output.split_once('=').unwrap_or((output, ""));
    let mut parts = rest.split(',');
    let target = parts.next().unwrap_or_default();
    let mut level = tracing_subscriber::filter::LevelFilter::TRACE;
    let mut labels = serde_json::Map::from_iter([("app".to_string(), "loadr".into())]);
    for part in parts {
        match part.split_once('=') {
            Some(("level", name)) => level = name.parse().with_context(|| part.to_string())?,
            Some((name, value)) if name.starts_with("label.") => {
                labels.insert(name["label.".len()..].to_string(), value.into());
            }
            _ => anyhow::bail!("--log-output: cannot read `{part}`"),
        }
    }
    let output = match kind {
        "stderr" => Output::Stderr,
        "stdout" => Output::Stdout,
        "none" => Output::None,
        "file" => Output::File(open(Path::new(match target {
            "" => "loadr.log",
            path => path,
        }))?),
        "loki" => {
            let url = match target {
                "" => "http://127.0.0.1:3100/loki/api/v1/push",
                url => url,
            };
            // Without the URL, which can hold a login.
            url::Url::parse(url).context("--log-output: the address of Loki")?;
            let (send, lines) = mpsc::channel();
            let url = url.to_string();
            let thread = std::thread::Builder::new().name("loki".to_string());
            let thread = thread.spawn(move || push(&url, &labels, &lines))?;
            *LOKI.lock().unwrap_or_else(|e| e.into_inner()) = Some(Loki { thread });
            Output::Loki(Mutex::new(send))
        }
        _ => anyhow::bail!("--log-output: `{kind}` is not stderr, stdout, none, file or loki"),
    };
    let terminal = match output {
        Output::Stderr => std::io::stderr().is_terminal(),
        Output::Stdout => std::io::stdout().is_terminal(),
        _ => false,
    };
    let _ = OUTPUT.set(output);

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(filter));
    let layer = fmt::layer()
        .with_writer(Router)
        .with_ansi(color && terminal);
    let layer = match format {
        LogFormat::Text => layer.boxed(),
        LogFormat::Json => layer.json().boxed(),
        LogFormat::Raw => layer.event_format(Raw).boxed(),
    };
    tracing_subscriber::registry()
        .with(layer.with_filter(level).with_filter(filter))
        .init();
    Ok(())
}

/// Send what is left. The process may end after this.
pub fn finish() {
    let loki = LOKI.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(loki) = loki {
        if let Some(Output::Loki(send)) = OUTPUT.get() {
            // Closes the channel: the thread sends the rest and ends.
            let (closed, _) = mpsc::channel();
            *send.lock().unwrap_or_else(|e| e.into_inner()) = closed;
        }
        let _ = loki.thread.join();
    }
}

/// Collects lines for a second at a time and sends them to Loki.
fn push(
    url: &str,
    labels: &serde_json::Map<String, serde_json::Value>,
    lines: &mpsc::Receiver<Line>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let Ok(runtime) = runtime else { return };
    let client = crate::commands::controller::http_client();
    let mut told = false;
    while let Ok(first) = lines.recv() {
        let until = std::time::Instant::now() + Duration::from_secs(1);
        let mut batch = vec![first];
        while let Ok(line) =
            lines.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
        {
            batch.push(line);
            // Loki refuses requests of more than 4 MB.
            if batch.iter().map(|line| line.text.len()).sum::<usize>() > 1 << 20 {
                break;
            }
        }
        let levels = [
            Level::ERROR,
            Level::WARN,
            Level::INFO,
            Level::DEBUG,
            Level::TRACE,
        ];
        let streams = levels.iter().filter_map(|level| {
            let lines = batch.iter().filter(|line| line.level == *level);
            let values: Vec<_> = lines
                .map(|line| (line.nanos.to_string(), &line.text))
                .collect();
            let mut labels = labels.clone();
            labels.insert("level".to_string(), level.as_str().to_lowercase().into());
            let stream = serde_json::json!({ "stream": labels, "values": values });
            (!values.is_empty()).then_some(stream)
        });
        let body = serde_json::json!({ "streams": streams.collect::<Vec<_>>() });
        let sending =
            crate::commands::controller::http_json(&client, http::Method::POST, url, Some(&body));
        let sent =
            runtime.block_on(async { tokio::time::timeout(Duration::from_secs(5), sending).await });
        if let (false, Ok(Err(e))) = (told, sent) {
            // Not a log line, which would come back here.
            let host = url::Url::parse(url).ok();
            let host = host.as_ref().and_then(url::Url::host_str);
            eprintln!("cannot send logs to {}: {e:#}", host.unwrap_or_default());
            told = true;
        }
    }
}

/// Only the message.
struct Raw;

impl<S, N> FormatEvent<S, N> for Raw
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _: &FmtContext<'_, S, N>,
        mut writer: tracing_subscriber::fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        writeln!(writer, "{}", message.0)
    }
}

/// Finds the place for each line.
struct Router;

struct Writer {
    level: Level,
    console: bool,
}

impl<'a> MakeWriter<'a> for Router {
    type Writer = Writer;
    fn make_writer(&'a self) -> Writer {
        Writer {
            level: Level::INFO,
            console: false,
        }
    }
    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Writer {
        Writer {
            level: *meta.level(),
            console: meta.target() == "loadr::js",
        }
    }
}

impl Write for Writer {
    /// `line` is a whole line.
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        let to_file = |file: &Mutex<File>| {
            let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
            file.write_all(plain(line).as_bytes())
        };
        match (OUTPUT.get(), CONSOLE.get().filter(|_| self.console)) {
            (_, Some(file)) => to_file(file)?,
            (Some(Output::File(file)), None) => to_file(file)?,
            (Some(Output::Stdout), None) => std::io::stdout().write_all(line)?,
            (Some(Output::None), None) => {}
            (Some(Output::Loki(send)), None) => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
                let line = Line {
                    level: self.level,
                    nanos: now.unwrap_or_default().as_nanos(),
                    text: String::from_utf8_lossy(line).trim_end().to_string(),
                };
                let _ = send.lock().unwrap_or_else(|e| e.into_inner()).send(line);
            }
            (Some(Output::Stderr) | None, None) => std::io::stderr().write_all(line)?,
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Without colors.
fn plain(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    let mut parts = text.split('\x1b');
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out.push_str(part.split_once('m').map_or(part, |(_, rest)| rest));
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn colors_are_removed() {
        let colored = "\x1b[2mnow\x1b[0m \x1b[32m INFO\x1b[0m am\n";
        assert_eq!(super::plain(colored.as_bytes()), "now  INFO am\n");
    }
}
