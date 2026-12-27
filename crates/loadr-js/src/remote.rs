//! Modules imported from an `https://` URL.

use std::collections::HashMap;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Empty, Limited};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use parking_lot::Mutex;
use url::Url;

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 5;
const MAX_BYTES: usize = 10 * 1024 * 1024;

/// Downloads of this process: a test is loaded more than once per run.
static FETCHED: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

pub fn is_remote(name: &str) -> bool {
    name.starts_with("https://")
}

/// The URL that `specifier` means in the module `referrer`, `None` if it is not
/// a remote import. A remote module cannot import local files; that is a rule
/// against mistakes, not a sandbox: it runs with the rights of the script.
pub fn resolve(specifier: &str, referrer: &str) -> Option<Result<String, String>> {
    if specifier.starts_with("http://") {
        return Some(Err(format!("cannot import {specifier}: use https://")));
    }
    if is_remote(specifier) {
        return Some(
            Url::parse(specifier)
                .map(String::from)
                .map_err(|e| format!("cannot import {specifier}: {e}")),
        );
    }
    if !is_remote(referrer) {
        return None;
    }
    let is_path = specifier.starts_with(['.', '/']);
    let url = Url::parse(referrer).and_then(|base| base.join(specifier));
    Some(match url {
        Ok(url) if is_path && url.scheme() == "https" => Ok(url.into()),
        _ => Err(format!("cannot import '{specifier}' from {referrer}")),
    })
}

/// The modules that this process has downloaded, by URL.
pub fn fetched() -> HashMap<String, String> {
    FETCHED.lock().clone().unwrap_or_default()
}

/// Use these modules instead of downloading them.
pub fn provide(modules: HashMap<String, String>) {
    FETCHED
        .lock()
        .get_or_insert_with(HashMap::new)
        .extend(modules);
}

/// Download the module at `url`.
pub fn fetch(url: &str) -> Result<String, String> {
    let known = FETCHED
        .lock()
        .as_ref()
        .and_then(|all| all.get(url).cloned());
    if let Some(text) = known {
        return Ok(text);
    }
    // On its own thread: the caller may be inside a tokio runtime already.
    let text = std::thread::scope(|scope| {
        let download = scope.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?
                .block_on(async {
                    tokio::time::timeout(TIMEOUT, download(url))
                        .await
                        .unwrap_or_else(|_| Err("timed out".to_string()))
                })
        });
        download
            .join()
            .unwrap_or_else(|_| Err("failed".to_string()))
    })
    .map_err(|e| format!("cannot download module {url}: {e}"))?;
    let mut fetched = FETCHED.lock();
    let fetched = fetched.get_or_insert_with(HashMap::new);
    fetched.insert(url.to_string(), text.clone());
    Ok(text)
}

async fn download(url: &str) -> Result<String, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let https = hyper_rustls::HttpsConnectorBuilder::new()
        .with_webpki_roots()
        .https_only()
        .enable_http1()
        .build();
    let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build(https);
    let mut url = Url::parse(url).map_err(|e| e.to_string())?;
    for _ in 0..=MAX_REDIRECTS {
        let request = hyper::Request::get(url.as_str())
            .header("user-agent", "loadr")
            .body(Empty::new())
            .map_err(|e| e.to_string())?;
        let response = client.request(request).await.map_err(|e| e.to_string())?;
        let status = response.status();
        if status.is_redirection() {
            let location = response.headers().get("location");
            let location = location.and_then(|value| value.to_str().ok());
            let location = location.ok_or_else(|| format!("{status} without a location"))?;
            url = url.join(location).map_err(|e| e.to_string())?;
            continue;
        }
        if !status.is_success() {
            return Err(status.to_string());
        }
        let body = Limited::new(response.into_body(), MAX_BYTES);
        let body = body.collect().await.map_err(|e| e.to_string())?.to_bytes();
        return String::from_utf8(body.into()).map_err(|_| "it is not UTF-8 text".to_string());
    }
    Err("too many redirects".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_imports_stay_remote_and_encrypted() {
        let from = "https://cdn.test/lib/1.0/index.js";
        let ok = |specifier, referrer| resolve(specifier, referrer).unwrap().unwrap();
        assert_eq!(
            ok("https://cdn.test/a.js", "test.js"),
            "https://cdn.test/a.js"
        );
        assert_eq!(ok("./util.js", from), "https://cdn.test/lib/1.0/util.js");
        assert_eq!(ok("/etc/passwd", from), "https://cdn.test/etc/passwd");
        assert!(resolve("./local.js", "test.js").is_none());
        for bad in ["http://cdn.test/a.js", "file:///etc/passwd", "lodash"] {
            assert!(resolve(bad, from).unwrap().is_err(), "{bad}");
        }
    }
}
