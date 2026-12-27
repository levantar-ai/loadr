//! Starts Chrome and connects to it with the DevTools protocol, for the `browser.js` of
//! `loadr-js`, whose VUs share one Chrome, and for [`chromiumoxide`].
//!
//! Chrome's debugging port has no login: scripts and pages could connect to it and get
//! around [`allowed`], as could other users of this machine. So it is a pipe instead, on
//! which every VU has a session of its own.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use loadr_core::session::{Payload, SessionCommand, SessionEvent, SessionIo};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, OnceCell};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::Message;

/// The DevTools commands that `browser.js` needs. Others can read and write files
/// of this machine or reach the pages of other VUs.
const ALLOWED: &[&str] = &[
    "Browser.getVersion",
    "Browser.grantPermissions",
    "Browser.resetPermissions",
    "DOM.describeNode",
    "DOM.getContentQuads",
    "Emulation.setCPUThrottlingRate",
    "Emulation.setDefaultBackgroundColorOverride",
    "Emulation.setDeviceMetricsOverride",
    "Emulation.setEmulatedMedia",
    "Emulation.setFocusEmulationEnabled",
    "Emulation.setGeolocationOverride",
    "Emulation.setLocaleOverride",
    "Emulation.setScriptExecutionDisabled",
    "Emulation.setTimezoneOverride",
    "Emulation.setTouchEmulationEnabled",
    "Emulation.setUserAgentOverride",
    "Fetch.continueRequest",
    "Fetch.continueWithAuth",
    "Fetch.disable",
    "Fetch.enable",
    "Fetch.failRequest",
    "Fetch.fulfillRequest",
    "Input.dispatchKeyEvent",
    "Input.dispatchMouseEvent",
    "Input.dispatchTouchEvent",
    "Input.insertText",
    "Network.emulateNetworkConditions",
    "Network.enable",
    "Network.getResponseBody",
    "Network.setExtraHTTPHeaders",
    "Page.addScriptToEvaluateOnNewDocument",
    "Page.bringToFront",
    "Page.captureScreenshot",
    "Page.enable",
    "Page.getFrameTree",
    "Page.getLayoutMetrics",
    "Page.getNavigationHistory",
    "Page.handleJavaScriptDialog",
    "Page.navigate",
    "Page.navigateToHistoryEntry",
    "Page.reload",
    "Page.setBypassCSP",
    "Page.setLifecycleEventsEnabled",
    "Runtime.addBinding",
    "Runtime.callFunctionOn",
    "Runtime.enable",
    "Runtime.evaluate",
    "Runtime.getProperties",
    "Runtime.releaseObject",
    "Security.setIgnoreCertificateErrors",
    "Storage.clearCookies",
    "Storage.getCookies",
    "Storage.setCookies",
    "Target.attachToTarget",
    "Target.closeTarget",
    "Target.createBrowserContext",
    "Target.createTarget",
    "Target.disposeBrowserContext",
    "Target.setDiscoverTargets",
];

/// Whether a script may send this command.
fn allowed(command: &Value) -> Result<(), String> {
    let method = command["method"].as_str().unwrap_or_default();
    if !ALLOWED.contains(&method) {
        return Err(format!("`{method}` is not available to scripts"));
    }
    if let Some(url) = command["params"]["url"].as_str() {
        openable(url)?;
    }
    Ok(())
}

/// Whether a test may open this address. Files of this machine are off limits, since a
/// test may have come from someone else, for example to an agent.
pub(crate) fn openable(url: &str) -> Result<(), String> {
    let scheme = url.split(':').next().unwrap_or_default();
    let allowed = ["http", "https", "about", "data", "blob"];
    if !allowed
        .iter()
        .any(|a| scheme.trim().eq_ignore_ascii_case(a))
    {
        return Err(format!("pages cannot be opened from {scheme}: addresses"));
    }
    Ok(())
}

/// The connection to Chrome that all VUs share.
struct Pipe {
    commands: mpsc::UnboundedSender<String>,
    /// `None` once Chrome is gone.
    routes: Mutex<Option<Routes>>,
}

#[derive(Default)]
struct Routes {
    last: u64,
    /// What Chrome has to say to each VU. Its queue has no limit, so that a VU that is
    /// behind does not hold up the others.
    members: HashMap<u64, mpsc::UnboundedSender<String>>,
    /// Which VU each DevTools session belongs to.
    sessions: HashMap<String, u64>,
}

/// The parts of a message that tell whom it is for.
#[derive(Deserialize)]
struct Envelope<'a> {
    id: Option<u64>,
    #[serde(borrow, rename = "sessionId")]
    session: Option<Cow<'a, str>>,
    #[serde(borrow)]
    result: Option<Opened<'a>>,
}

#[derive(Default, Deserialize)]
struct Opened<'a> {
    #[serde(borrow, rename = "sessionId")]
    session: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "browserContextId")]
    context: Option<Cow<'a, str>>,
}

impl Pipe {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<String>) {
        let (commands, outgoing) = mpsc::unbounded_channel();
        let routes = Mutex::new(Some(Routes::default()));
        (Arc::new(Pipe { commands, routes }), outgoing)
    }

    fn send(&self, command: &Value) {
        let _ = self.commands.send(command.to_string());
    }

    /// End a VU's session, and with it its pages and contexts.
    fn detach(&self, session: &str) {
        let params = json!({ "sessionId": session });
        self.send(&json!({ "id": 0, "method": "Target.detachFromTarget", "params": params }));
    }

    /// Pages must not write files. `None` is the context that Chrome starts with.
    fn refuse_downloads(&self, context: Option<&str>) {
        let mut params = json!({ "behavior": "deny" });
        if let Some(context) = context {
            params["browserContextId"] = context.into();
        }
        self.send(&json!({ "id": 0, "method": "Browser.setDownloadBehavior", "params": params }));
    }

    async fn join(self: &Arc<Self>) -> Result<(Member, mpsc::UnboundedReceiver<String>), String> {
        const GONE: &str = "lost Chrome";
        let (tx, mut messages) = mpsc::unbounded_channel();
        let id = {
            let mut routes = self.routes.lock();
            let routes = routes.as_mut().ok_or(GONE)?;
            routes.last += 1;
            routes.members.insert(routes.last, tx);
            routes.last
        };
        let mut member = Member {
            pipe: self.clone(),
            id,
            session: String::new(),
        };
        self.send(&json!({ "id": id, "method": "Target.attachToBrowserTarget" }));
        let answer = messages.recv().await.ok_or(GONE)?;
        let answer: Value = serde_json::from_str(&answer).unwrap_or_default();
        let session = answer["result"]["sessionId"].as_str();
        member.session = session.ok_or_else(|| answer.to_string())?.to_string();
        Ok((member, messages))
    }

    /// Hand a message from Chrome to the VU it is for.
    fn deliver(&self, message: String) {
        let Ok(envelope) = serde_json::from_str::<Envelope>(&message) else {
            return;
        };
        let mut routes = self.routes.lock();
        let Some(routes) = routes.as_mut() else {
            return;
        };
        // Outside of sessions there are only the answers to this pipe's own commands.
        let owner = match &envelope.session {
            Some(session) => routes.sessions.get(session.as_ref()).copied(),
            None => envelope.id,
        };
        let opened = envelope.result.unwrap_or_default();
        if let Some(context) = opened.context {
            self.refuse_downloads(Some(&context));
        }
        let member = owner.and_then(|id| Some((id, routes.members.get(&id)?)));
        match (member, opened.session) {
            (Some((id, events)), opened) => {
                if let Some(session) = opened {
                    routes.sessions.insert(session.into_owned(), id);
                }
                let _ = events.send(message);
            }
            // The VU left before Chrome answered.
            (None, Some(session)) => self.detach(&session),
            (None, None) => {}
        }
    }
}

/// A VU's place on the pipe, until it is dropped.
struct Member {
    pipe: Arc<Pipe>,
    id: u64,
    session: String,
}

impl Member {
    /// Pass on a script's command, or return the answer that refuses it.
    fn send(&self, command: &str) -> Result<(), String> {
        let command: Value = serde_json::from_str(command).unwrap_or_default();
        let owner = command["sessionId"].as_str().and_then(|session| {
            let routes = self.pipe.routes.lock();
            routes.as_ref()?.sessions.get(session).copied()
        });
        let checked = match owner {
            Some(id) if id == self.id => allowed(&command),
            _ => Err("this page is closed".to_string()),
        };
        match checked {
            Ok(()) => {
                self.pipe.send(&command);
                Ok(())
            }
            Err(reason) => {
                let error = json!({ "message": reason });
                let answer = json!({ "id": command["id"], "sessionId": command["sessionId"], "error": error });
                Err(answer.to_string())
            }
        }
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        if let Some(routes) = self.pipe.routes.lock().as_mut() {
            routes.members.remove(&self.id);
            routes.sessions.retain(|_, owner| *owner != self.id);
        }
        if !self.session.is_empty() {
            self.pipe.detach(&self.session);
        }
    }
}

pub(crate) type SharedChrome = Arc<OnceCell<Chrome>>;

/// A running Chrome. Dropping it ends the process and removes its files.
pub(crate) struct Chrome {
    pipe: Arc<Pipe>,
    process: Child,
    profile: PathBuf,
}

impl Drop for Chrome {
    fn drop(&mut self) {
        let _ = self.process.start_kill();
        // Chrome needs a moment to go, and holds on to its files until then.
        for _ in 0..50 {
            if matches!(self.process.try_wait(), Ok(Some(_)) | Err(_)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

const FLAGS: &[&str] = &[
    "--headless=new",
    "--remote-debugging-pipe",
    // Going back loads the page again, as a first visit does.
    "--disable-back-forward-cache",
    "--disable-background-networking",
    "--disable-background-timer-throttling",
    "--disable-backgrounding-occluded-windows",
    "--disable-breakpad",
    "--disable-component-update",
    "--disable-default-apps",
    "--disable-dev-shm-usage",
    "--disable-extensions",
    // Frames of other sites stay in the page's process, where scripts reach them.
    "--disable-features=IsolateOrigins,site-per-process,Translate,HttpsUpgrades,HttpsFirstBalancedModeAutoEnable",
    "--disable-site-isolation-trials",
    "--disable-hang-monitor",
    "--disable-popup-blocking",
    "--disable-prompt-on-repost",
    "--disable-renderer-backgrounding",
    "--disable-sync",
    "--force-color-profile=srgb",
    "--hide-scrollbars",
    "--metrics-recording-only",
    "--mute-audio",
    "--no-default-browser-check",
    "--no-first-run",
    "--password-store=basic",
    "--use-mock-keychain",
];

/// Start Chrome, without its sandbox only where that does not work: as root, and
/// in most containers.
async fn launch() -> Result<Chrome, String> {
    // shortcut: Chrome on Windows takes inherited handles instead of descriptors; add
    // `--remote-debugging-io-pipes` when someone can test it there.
    if cfg!(not(unix)) {
        return Err("browser pages in scripts need Linux or macOS".to_string());
    }
    launch_program(&crate::chrome_executable()?).await
}

async fn launch_program(program: &Path) -> Result<Chrome, String> {
    let failed = |problem| format!("cannot start {}: {problem}", program.display());
    match start(program, false).await {
        Err(first) if is_about_sandbox(&first) => {
            let second = start(program, true).await;
            let chrome = second.map_err(|second| failed(format!("{first}; {second}")))?;
            tracing::warn!("Chrome's sandbox does not work here, so it runs without");
            Ok(chrome)
        }
        started => started.map_err(failed),
    }
}

/// Such as "No usable sandbox!", "Running as root without --no-sandbox is not supported"
/// and "Failed to move to new namespace".
fn is_about_sandbox(line: &str) -> bool {
    line.contains("sandbox") || line.contains("namespace")
}

/// Chrome reads commands from descriptor 3 and answers on descriptor 4: move the pipes
/// there from stdin and stdout.
#[cfg(unix)]
fn use_descriptors_3_and_4(command: &mut Command) {
    let checked = |result: libc::c_int| match result {
        -1 => Err(std::io::Error::last_os_error()),
        descriptor => Ok(descriptor),
    };
    // SAFETY: between fork and exec only `dup2` and `open` run, which are safe there.
    unsafe {
        command.pre_exec(move || {
            checked(libc::dup2(0, 3))?;
            checked(libc::dup2(1, 4))?;
            let nothing = checked(libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY))?;
            checked(libc::dup2(nothing, 0))?;
            checked(libc::dup2(2, 1))?;
            Ok(())
        });
    }
}

async fn start(program: &Path, unprotected: bool) -> Result<Chrome, String> {
    let profile = crate::unique_user_data_dir();
    std::fs::create_dir_all(&profile).map_err(|e| e.to_string())?;
    let mut command = Command::new(program);
    command
        .args(FLAGS)
        .arg(format!("--user-data-dir={}", profile.display()));
    if unprotected {
        command.arg("--no-sandbox");
    }
    command
        .arg("about:blank")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    use_descriptors_3_and_4(&mut command);
    let mut process = command.spawn().map_err(|e| e.to_string())?;
    let streams = (
        process.stdin.take(),
        process.stdout.take(),
        process.stderr.take(),
    );
    let (pipe, mut outgoing) = Pipe::new();
    let chrome = Chrome {
        pipe: pipe.clone(),
        process,
        profile,
    };
    let (Some(mut stdin), Some(stdout), Some(stderr)) = streams else {
        return Err("no pipes".to_string());
    };
    // Every message ends with a zero byte. JSON has none, and `Member::send` only
    // passes on what it could parse.
    tokio::spawn(async move {
        while let Some(command) = outgoing.recv().await {
            let mut command = command.into_bytes();
            command.push(0);
            if stdin.write_all(&command).await.is_err() {
                break;
            }
        }
    });
    let reader = pipe.clone();
    tokio::spawn(async move {
        let mut stdout = BufReader::with_capacity(64 << 10, stdout);
        let mut message = Vec::new();
        while matches!(stdout.read_until(0, &mut message).await, Ok(1..)) {
            message.pop();
            if let Ok(message) = String::from_utf8(std::mem::take(&mut message)) {
                reader.deliver(message);
            }
        }
        *reader.routes.lock() = None;
    });
    // Chrome blocks when nobody reads what it says.
    let said = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut problem = String::new();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::debug!(target: "loadr::chrome", "{line}");
            if !is_about_sandbox(&problem) {
                problem = line;
            }
        }
        problem
    });
    let problem = match tokio::time::timeout(Duration::from_secs(20), pipe.join()).await {
        Ok(Ok(_)) => {
            pipe.refuse_downloads(None);
            return Ok(chrome);
        }
        Ok(Err(problem)) => problem,
        Err(_) => return Err("it did not get ready within 20 s".to_string()),
    };
    let said = tokio::time::timeout(Duration::from_secs(1), said).await;
    let said = said.map(Result::unwrap_or_default).unwrap_or_default();
    Err(format!("it stopped at once ({problem}; {said})"))
}

/// Where a client that needs a WebSocket can reach a Chrome of its own. The address holds
/// a secret, and is gone once the client has connected.
pub(crate) async fn address(chrome: &SharedChrome) -> Result<String, String> {
    let chrome = chrome.get_or_try_init(launch).await?;
    let (member, mut messages) = chrome.pipe.join().await?;
    let listener = TcpListener::bind("127.0.0.1:0").await;
    let listener = listener.map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let path = format!("/{:032x}", rand::random::<u128>());
    let address = format!("ws://127.0.0.1:{port}{path}");
    tokio::spawn(async move {
        #[allow(clippy::result_large_err)] // the callback's type is given
        let check = |request: &Request, response: Response| match request.uri().path() == path {
            true => Ok(response),
            false => Err(ErrorResponse::new(None)),
        };
        let mut socket = loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let accepting = tokio_tungstenite::accept_hdr_async(tcp, check);
            // Others must not keep the client waiting.
            if let Ok(Ok(socket)) = tokio::time::timeout(Duration::from_secs(1), accepting).await {
                break socket;
            }
        };
        drop(listener);
        // The client does not know about the session that stands for it. Text of a page
        // cannot contain this, since its quotes are escaped.
        let own = format!(r#","sessionId":"{}""#, member.session);
        loop {
            tokio::select! {
                command = socket.next() => {
                    let Some(Ok(command)) = command else { break };
                    let Ok(mut command) = serde_json::from_slice::<Value>(&command.into_data())
                    else {
                        continue;
                    };
                    if command["sessionId"].is_null() {
                        command["sessionId"] = member.session.as_str().into();
                    }
                    member.pipe.send(&command);
                }
                message = messages.recv() => {
                    let Some(message) = message else { break };
                    let message = message.replacen(&own, "", 1);
                    if socket.send(Message::text(message)).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    Ok(address)
}

pub(crate) async fn session(chrome: SharedChrome, io: SessionIo) {
    let SessionIo {
        mut commands,
        events,
        shared,
    } = io;
    let give_up = |message: String| {
        let event = SessionEvent::new("error", Payload::Json(json!(message)));
        let events = events.clone();
        async move {
            events.send(event.last()).await;
        }
    };
    // Chrome outlives this VU, so it must not run on the VU's runtime.
    let joined = shared.spawn(async move {
        let chrome = chrome.get_or_try_init(launch).await?;
        chrome.pipe.join().await
    });
    let (member, mut messages) = match joined.await {
        Ok(Ok(joined)) => joined,
        Ok(Err(e)) => return give_up(e).await,
        Err(e) => return give_up(e.to_string()).await,
    };
    let open = SessionEvent::new("open", Payload::Json(json!(member.session)));
    events.send(open).await;

    loop {
        let message = tokio::select! {
            command = commands.recv() => match command {
                None => break,
                Some(SessionCommand { payload: Payload::Text(command), .. }) => {
                    match member.send(&command) {
                        Ok(()) => continue,
                        Err(refusal) => refusal,
                    }
                }
                Some(_) => continue,
            },
            message = messages.recv() => match message {
                Some(message) => message,
                None => return give_up("Chrome has closed the connection".to_string()).await,
            },
        };
        let event = SessionEvent::new("text", Payload::Text(message));
        if !events.send(event).await {
            return;
        }
    }
    let closed = SessionEvent::new("closed", Payload::None);
    events.send(closed.last()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_cannot_reach_files_or_other_commands() {
        let command = |method: &str, url: &str| {
            allowed(&json!({ "method": method, "params": { "url": url } }))
        };
        assert!(command("Page.navigate", "https://example.com/").is_ok());
        assert!(command("Target.createTarget", "about:blank").is_ok());
        for url in [
            "file:///etc/passwd",
            " FILE:///etc/passwd",
            "chrome://version",
            "/etc",
        ] {
            assert!(command("Page.navigate", url).is_err(), "{url}");
            assert!(command("Target.createTarget", url).is_err(), "{url}");
        }
        for method in ["DOM.setFileInputFiles", "Browser.setDownloadBehavior", ""] {
            assert!(command(method, "https://example.com/").is_err(), "{method}");
        }
    }

    /// Like the tests in `tests/`, this fails where Chrome does not start.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_address_needs_its_secret_and_works_once() {
        let chrome = SharedChrome::default();
        let address = address(&chrome).await.unwrap();
        let (root, _) = address.rsplit_once('/').unwrap();
        for wrong in ["/", "/json/version", "/devtools/browser"] {
            let connected = tokio_tungstenite::connect_async(format!("{root}{wrong}")).await;
            assert!(connected.is_err(), "{wrong}");
        }
        let (mut socket, _) = tokio_tungstenite::connect_async(&address).await.unwrap();
        let command = r#"{"id":1,"method":"Browser.getVersion"}"#;
        socket.send(Message::text(command)).await.unwrap();
        let answer = socket.next().await.unwrap().unwrap().into_text().unwrap();
        assert!(
            answer.contains("Chrome") && !answer.contains("sessionId"),
            "{answer}"
        );
        assert!(tokio_tungstenite::connect_async(&address).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_a_broken_sandbox_is_turned_off() {
        use std::fs::Permissions;
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::unique_user_data_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("chrome");
        for (says, starts) in [
            ("[1:FATAL:zygote.cc] No usable sandbox! If you", 2),
            ("Running as root without --no-sandbox is not supported.", 2),
            ("error while loading shared libraries: libnss3.so", 1),
        ] {
            let script = format!("#!/bin/sh\necho start >> \"$0.log\"\necho '{says}' >&2\necho '#0 0x1' >&2\nexit 1\n");
            std::fs::write(&program, script).unwrap();
            std::fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
            assert!(launch_program(&program).await.is_err());
            let log = std::fs::read_to_string(dir.join("chrome.log")).unwrap();
            assert_eq!(log.lines().count(), starts, "{says}");
            std::fs::remove_file(dir.join("chrome.log")).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn every_vu_has_only_its_own_sessions() {
        let (pipe, mut outgoing) = Pipe::new();
        let join = |session: &'static str| {
            let pipe = pipe.clone();
            async move {
                let answer = async {
                    let id = pipe.routes.lock().as_ref().unwrap().last;
                    let result = json!({ "sessionId": session });
                    pipe.deliver(json!({ "id": id, "result": result }).to_string());
                };
                tokio::join!(biased; pipe.join(), answer).0.unwrap()
            }
        };
        let (one, mut to_one) = join("A").await;
        let (two, mut to_two) = join("B").await;
        while outgoing.try_recv().is_ok() {}

        // A page that VU 1 opens is VU 1's.
        pipe.deliver(r#"{"id":7,"sessionId":"A","result":{"sessionId":"A1"}}"#.into());
        pipe.deliver(r#"{"method":"Page.loadEventFired","sessionId":"A1","params":{}}"#.into());
        assert!(to_one.recv().await.unwrap().contains(r#""id":7"#));
        assert!(to_one.recv().await.unwrap().contains("loadEventFired"));
        assert!(to_two.try_recv().is_err());

        let command = r#"{"id":8,"method":"Page.enable","sessionId":"A1"}"#;
        assert!(one.send(command).is_ok());
        assert!(outgoing.try_recv().unwrap().contains("Page.enable"));
        assert!(two.send(command).unwrap_err().contains(r#""id":8"#));
        for bad in [
            r#"{"id":9,"method":"Page.enable"}"#,
            r#"{"id":9,"method":"DOM.setFileInputFiles","sessionId":"A1"}"#,
            "{\"id\":9,\"method\":\"Page.enable\",\"sessionId\":\"A1\"}\0{}",
            "not json",
        ] {
            assert!(one.send(bad).is_err(), "{bad}");
        }
        assert!(outgoing.try_recv().is_err());

        // A new context cannot download anything before the script hears of it.
        pipe.deliver(r#"{"id":10,"sessionId":"A","result":{"browserContextId":"C"}}"#.into());
        let refusal = outgoing.try_recv().unwrap();
        assert!(
            refusal.contains(r#""behavior":"deny","browserContextId":"C""#),
            "{refusal}"
        );
        assert!(to_one.recv().await.unwrap().contains(r#""id":10"#));

        drop(one);
        let last = outgoing.try_recv().unwrap();
        assert!(
            last.contains("detachFromTarget") && last.contains(r#""A""#),
            "{last}"
        );
        pipe.deliver(r#"{"method":"Page.loadEventFired","sessionId":"A1","params":{}}"#.into());
        *pipe.routes.lock() = None;
        assert!(to_two.recv().await.is_none());
        assert!(pipe.join().await.is_err());
    }
}
