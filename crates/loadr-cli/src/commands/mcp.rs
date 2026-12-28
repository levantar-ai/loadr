//! `loadr mcp`: lets AI agents check and run tests and read the docs, over the
//! Model Context Protocol: JSON-RPC 2.0, one message per line on stdin and stdout.
//!
//! Clients up to version 2025-11-25 of the protocol say `initialize` first, newer
//! ones say their version in every request. Both work.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use clap::Args;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use tokio::task::AbortHandle;

const VERSION: &str = "2026-07-28";
/// Those with `initialize`, the newest first.
const OLD_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const META: &str = "io.modelcontextprotocol";
/// As much of a run's output as goes into an answer, in bytes.
const MOST_OUTPUT: usize = 30_000;

/// Every page of the docs: its path and text.
static DOCS: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/docs.rs"));

const INSTRUCTIONS: &str = "loadr runs load tests written in YAML or JavaScript. \
    Read `getting-started/first-test.md` before writing a first one, and \
    `js/loadr.d.ts` for everything that scripts can import. \
    Check a test with `validate_test`, then try it with one VU and a few iterations \
    before running it in full. Only put load on systems that the user has named.";

#[derive(Args)]
pub struct McpArgs {
    /// Only tests below this directory can be checked and run
    #[arg(long, value_name = "DIR", default_value = ".")]
    pub dir: PathBuf,
}

/// A code and message of JSON-RPC, with `data`.
type Failure = (i32, String, Value);

fn failure(code: i32, message: impl Into<String>) -> Failure {
    (code, message.into(), Value::Null)
}

pub fn execute(args: McpArgs) -> anyhow::Result<i32> {
    let dir = args
        .dir
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("--dir {}: {e}", args.dir.display()))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(dir));
    // The read of stdin may never return.
    runtime.shutdown_background();
    result.map(|()| 0)
}

async fn serve(dir: PathBuf) -> anyhow::Result<()> {
    let dir = Arc::new(dir);
    let (answers, mut outgoing) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(answer) = outgoing.recv().await {
            let line = format!("{answer}\n");
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                return;
            }
        }
    });
    let mut calls = tokio::task::JoinSet::new();
    let running = Arc::new(Mutex::new(HashMap::<String, AbortHandle>::new()));
    let mut initialized = false;
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).split(b'\n');
    while let Some(line) = lines.next_segment().await? {
        while calls.try_join_next().is_some() {}
        if line.trim_ascii().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_slice(&line) {
            Ok(request) => request,
            Err(e) => {
                answers.send(respond(&Value::Null, Err(failure(-32700, e.to_string()))))?;
                continue;
            }
        };
        let id = request["id"].clone();
        let Some(method) = request["method"].as_str() else {
            answers.send(respond(&id, Err(failure(-32600, "not a request"))))?;
            continue;
        };
        let params = &request["params"];
        if id.is_null() {
            if method == "notifications/cancelled" {
                if let Some(call) = running.lock().remove(&params["requestId"].to_string()) {
                    call.abort();
                }
            }
            continue;
        }
        initialized |= method == "initialize";
        let answer = match check_version(params, initialized) {
            Err(e) => Err(e),
            Ok(()) if method == "tools/call" => match tool_call(params) {
                Err(e) => Err(e),
                Ok(call) => {
                    let key = id.to_string();
                    // Held until the call is in the list, or a short one would stay there.
                    let mut list = running.lock();
                    let (dir, answers, running) = (dir.clone(), answers.clone(), running.clone());
                    let task = calls.spawn(async move {
                        let result = call.run(&dir).await;
                        if running.lock().remove(&id.to_string()).is_some() {
                            let _ = answers.send(respond(&id, Ok(result)));
                        }
                    });
                    list.insert(key, task);
                    continue;
                }
            },
            Ok(()) => answer(method, params),
        };
        answers.send(respond(&id, answer))?;
    }
    calls.shutdown().await;
    drop(answers);
    writer.await?;
    Ok(())
}

fn respond(id: &Value, answer: Result<Value, Failure>) -> Value {
    match answer {
        Ok(mut result) => {
            result["resultType"] = json!("complete");
            result["_meta"] = json!({ format!("{META}/serverInfo"): me() });
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        Err((code, message, data)) => {
            let mut error = json!({ "code": code, "message": message });
            if !data.is_null() {
                error["data"] = data;
            }
            json!({ "jsonrpc": "2.0", "id": id, "error": error })
        }
    }
}

fn me() -> Value {
    json!({ "name": "loadr", "version": env!("CARGO_PKG_VERSION") })
}

fn check_version(params: &Value, initialized: bool) -> Result<(), Failure> {
    let meta = &params["_meta"];
    match meta[format!("{META}/protocolVersion")].as_str() {
        Some(VERSION) if meta[format!("{META}/clientCapabilities")].is_object() => Ok(()),
        Some(VERSION) => Err(failure(
            -32602,
            format!("`_meta` needs `{META}/clientCapabilities`"),
        )),
        Some(other) => {
            let data = json!({ "supported": [VERSION], "requested": other });
            Err((-32022, "Unsupported protocol version".to_string(), data))
        }
        None if initialized => Ok(()),
        None => Err(failure(
            -32602,
            format!("`_meta` needs `{META}/protocolVersion`, or say `initialize` first"),
        )),
    }
}

fn answer(method: &str, params: &Value) -> Result<Value, Failure> {
    let lasts = |mut result: Value| {
        result["ttlMs"] = json!(3_600_000);
        result["cacheScope"] = json!("public");
        result
    };
    match method {
        "initialize" => {
            let wanted = params["protocolVersion"].as_str().unwrap_or_default();
            let known = OLD_VERSIONS.iter().find(|version| **version == wanted);
            Ok(json!({
                "protocolVersion": known.unwrap_or(&OLD_VERSIONS[0]),
                "capabilities": { "tools": {} },
                "serverInfo": me(),
                "instructions": INSTRUCTIONS,
            }))
        }
        "ping" => Ok(json!({})),
        "server/discover" => Ok(lasts(json!({
            "supportedVersions": [VERSION],
            "capabilities": { "tools": {} },
            "instructions": INSTRUCTIONS,
        }))),
        "tools/list" => Ok(lasts(json!({ "tools": tools() }))),
        _ => Err(failure(-32601, format!("no method `{method}`"))),
    }
}

fn tools() -> Value {
    let file = json!({
        "type": "string",
        "description": "The test: a .yaml, .js or .ts file, relative to the working directory",
    });
    let env = json!({
        "type": "object",
        "additionalProperties": { "type": "string" },
        "description": "Variables for the test: `${env.NAME}` in YAML, `__ENV.NAME` in scripts",
    });
    // What it does at worst: a script can load modules from anywhere even when it is only
    // checked, and a run sends whatever the test says to wherever it says.
    enum Does {
        Reads,
        RunsCode,
        SendsLoad,
    }
    let tool = |name: &str, title: &str, says: &str, properties: Value, needs: &str, does: Does| {
        json!({
            "name": name,
            "title": title,
            "description": says,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": [needs],
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": matches!(does, Does::Reads),
                "destructiveHint": matches!(does, Does::SendsLoad),
                "openWorldHint": !matches!(does, Does::Reads),
            },
        })
    };
    json!([
        tool(
            "validate_test",
            "Check a load test",
            "Check a loadr test without putting load on anything. Says what is wrong, and \
             where. Of a script this runs the code outside of its functions, imports included.",
            json!({ "file": file }),
            "file",
            Does::RunsCode,
        ),
        tool(
            "run_test",
            "Run a load test",
            "Run a loadr test from this machine and return its summary: checks, thresholds, \
             response times and errors. It sends real traffic. Without `vus`, `duration` and \
             `iterations` it runs as the test says, and answers only when that is over.",
            json!({
                "file": file,
                "vus": { "type": "integer", "minimum": 1, "description": "Virtual users" },
                "duration": { "type": "string", "description": "Such as \"30s\" or \"5m\"" },
                "iterations": { "type": "integer", "minimum": 1,
                    "description": "In all, shared by the virtual users" },
                "env": env,
            }),
            "file",
            Does::SendsLoad,
        ),
        tool(
            "search_docs",
            "Search the loadr docs",
            "Find the pages of loadr's documentation that say most about some words. \
             The docs are those of the installed version.",
            json!({ "query": { "type": "string" } }),
            "query",
            Does::Reads,
        ),
        tool(
            "read_docs",
            "Read a page of the loadr docs",
            "Return one page. `js/loadr.d.ts` has the types of everything in scripts.",
            json!({ "page": { "type": "string", "description": "Such as \"yaml/overview.md\"" } }),
            "page",
            Does::Reads,
        ),
    ])
}

struct Call {
    tool: String,
    arguments: Map<String, Value>,
    known: Vec<String>,
}

/// Unknown tools are a mistake in the request; wrong arguments go back to the
/// model, which can correct them.
fn tool_call(params: &Value) -> Result<Call, Failure> {
    let name = params["name"].as_str().unwrap_or_default();
    let tools = tools();
    let tool = tools.as_array().into_iter().flatten();
    let tool = tool.into_iter().find(|tool| tool["name"] == name);
    let tool = tool.ok_or_else(|| failure(-32602, format!("no tool `{name}`")))?;
    let known = tool["inputSchema"]["properties"].as_object();
    Ok(Call {
        tool: name.to_string(),
        arguments: params["arguments"].as_object().cloned().unwrap_or_default(),
        known: known
            .into_iter()
            .flatten()
            .map(|(k, _)| k.clone())
            .collect(),
    })
}

impl Call {
    async fn run(self, dir: &Path) -> Value {
        let (text, is_error) = match self.output(dir).await {
            Ok((text, passed)) => (text, !passed),
            Err(e) => (format!("{e:#}"), true),
        };
        json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
    }

    fn text(&self, name: &str) -> anyhow::Result<&str> {
        let value = self.arguments.get(name).and_then(Value::as_str);
        value.ok_or_else(|| anyhow::anyhow!("`{name}` is needed, as text"))
    }

    /// The answer, and whether all is well.
    async fn output(&self, dir: &Path) -> anyhow::Result<(String, bool)> {
        for name in self.arguments.keys() {
            anyhow::ensure!(
                self.known.contains(name),
                "`{name}` is unknown here: use {}",
                self.known.join(", ")
            );
        }
        match self.tool.as_str() {
            "validate_test" => {
                let mut command = self.command("validate", dir)?;
                command.kill_on_drop(true);
                let (code, text) = finish(command).await?;
                Ok((text, code == Some(0)))
            }
            "run_test" => {
                let mut command = self.command("run", dir)?;
                // It ends by itself, and in order, when nobody waits for it any more.
                command.args(["--stop-with-stdin", "--only-installed-plugins"]);
                self.load(&mut command)?;
                let (code, text) = finish(command).await?;
                let says = match code {
                    Some(code) => format!("Exit code {code}: {}", meaning(code)),
                    None => "The run was killed".to_string(),
                };
                Ok((format!("{says}\n\n{text}"), code == Some(0)))
            }
            "search_docs" => Ok((search(self.text("query")?), true)),
            _ => {
                let page = self.text("page")?;
                let found = DOCS.iter().find(|(name, _)| *name == page);
                let (_, text) = found.ok_or_else(|| {
                    anyhow::anyhow!("there is no page `{page}`: find one with `search_docs`")
                })?;
                Ok(((*text).to_string(), true))
            }
        }
    }

    /// `loadr <command> FILE`, with a file that may be used.
    fn command(&self, command: &str, dir: &Path) -> anyhow::Result<tokio::process::Command> {
        let file = self.text("file")?;
        // The same words for a file that is not there and one outside.
        let path = dir.join(file).canonicalize().ok();
        let path = path.filter(|path| path.starts_with(dir) && path.is_file());
        let path =
            path.ok_or_else(|| anyhow::anyhow!("there is no file `{file}` in {}", dir.display()))?;
        let mut child = tokio::process::Command::new(std::env::current_exe()?);
        child.args(["--no-color", command]);
        // Relative, as it goes into messages and names; `./` since it may start with `-`.
        child.arg(Path::new(".").join(path.strip_prefix(dir)?));
        child.current_dir(dir);
        Ok(child)
    }

    fn load(&self, command: &mut tokio::process::Command) -> anyhow::Result<()> {
        for name in ["vus", "iterations"] {
            if let Some(value) = self.arguments.get(name) {
                let number = value.as_u64().filter(|number| *number > 0);
                let number =
                    number.ok_or_else(|| anyhow::anyhow!("`{name}` must be a number above 0"))?;
                command.arg(format!("--{name}={number}"));
            }
        }
        if self.arguments.contains_key("duration") {
            command.arg(format!("--duration={}", self.text("duration")?));
        }
        let env = self.arguments.get("env").cloned().unwrap_or(json!({}));
        let env = env.as_object();
        let env = env.ok_or_else(|| anyhow::anyhow!("`env` must be an object"))?;
        for (name, value) in env {
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
            anyhow::ensure!(
                !name.is_empty() && name.chars().all(plain),
                "`{name}` is no name for a variable"
            );
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string);
            // Not `--env`, which could name the program that is started as Chrome.
            command.arg(format!("--test-env={name}={value}"));
        }
        Ok(())
    }
}

/// The exit code and everything that was printed.
async fn finish(mut command: tokio::process::Command) -> anyhow::Result<(Option<i32>, String)> {
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let _open = child.stdin.take();
    let output = child.wait_with_output().await?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok((output.status.code(), cut(text.trim())))
}

/// Without the middle, if it is too long: errors come first, the summary last.
fn cut(text: &str) -> String {
    if text.len() <= MOST_OUTPUT {
        return text.to_string();
    }
    let head = up_to(text, MOST_OUTPUT / 3).len();
    let tail = up_to(text, text.len() - MOST_OUTPUT * 2 / 3).len();
    let left_out = tail - head;
    format!(
        "{}\n[… {left_out} bytes left out …]\n{}",
        &text[..head],
        &text[tail..]
    )
}

/// The first `most` bytes, or fewer so that no character is cut.
fn up_to(text: &str, most: usize) -> &str {
    let mut ends = (0..=most.min(text.len())).rev();
    let end = ends.find(|end| text.is_char_boundary(*end));
    &text[..end.unwrap_or(0)]
}

fn meaning(code: i32) -> &'static str {
    match code {
        0 => "success, every threshold passed",
        99 => "thresholds failed",
        100 => "`setup()` took too long",
        101 => "`teardown()` took too long",
        104 => "the test is not valid",
        105 => "stopped from outside",
        107 => "error in the script",
        108 => "the test stopped itself",
        110 => "the script marked the test as failed",
        _ => "error",
    }
}

/// The pages with most of the words, with a line for each word.
fn search(query: &str) -> String {
    let query = query.to_lowercase();
    let words: Vec<&str> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| word.len() > 1)
        .collect();
    let mut found = Vec::new();
    for (name, text) in DOCS {
        let lower = text.to_lowercase();
        let mut score = 0;
        for word in &words {
            let times = lower.matches(word).count().min(20);
            // A page that has every word beats one that has one of them often.
            score += times + if times > 0 { 50 } else { 0 };
            score += if name.contains(word) { 60 } else { 0 };
        }
        if score > 0 {
            found.push((score, name, text));
        }
    }
    if found.is_empty() {
        let names: Vec<&str> = DOCS.iter().map(|(name, _)| *name).collect();
        return format!("Nothing found. The pages are:\n{}", names.join("\n"));
    }
    found.sort_by_key(|(score, ..)| std::cmp::Reverse(*score));
    let mut out = String::new();
    for (_, name, text) in found.iter().take(8) {
        out.push_str(&format!("## {name}\n"));
        let mut shown = Vec::new();
        for word in &words {
            let hit = text.lines().find(|line| line.to_lowercase().contains(word));
            if let Some(line) = hit.filter(|line| !shown.contains(line)) {
                shown.push(line);
                out.push_str(&format!("{}\n", up_to(line.trim(), 200)));
            }
        }
        out.push('\n');
    }
    out.push_str("Read a page with `read_docs`.");
    out
}
