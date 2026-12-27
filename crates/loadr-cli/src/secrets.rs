//! Secrets from the command line: `--secret` and `--secrets`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use loadr_config::{Dur, SecretSource, TestPlan};
use loadr_core::vu::SecretLookup;
use serde::Deserialize;

const LARGEST: usize = 1 << 20;

/// A web service that has the secrets.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Service {
    /// With `{name}` where the name of the secret goes.
    url: String,
    #[serde(default)]
    method: Option<String>,
    /// Values may have `${env.NAME}` in them.
    #[serde(default)]
    headers: BTreeMap<String, String>,
    /// Where the secret is in a JSON answer, `data.value`. By default it is all of it.
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    timeout: Option<Dur>,
    /// How often to try again after an error that may pass.
    #[serde(default)]
    retries: Option<u32>,
}

/// Put `NAME=VALUE` into the plan's secrets.
pub fn set(entry: &str, plan: &mut TestPlan) -> anyhow::Result<()> {
    let named = entry.split_once('=').filter(|(name, _)| !name.is_empty());
    // Without the entry, which may be a secret.
    let (name, value) = named.context("--secret: use NAME=VALUE")?;
    insert(plan, name.to_string(), value);
    Ok(())
}

fn insert(plan: &mut TestPlan, name: String, value: &str) {
    let secret = SecretSource {
        value: Some(value.to_string()),
        ..Default::default()
    };
    plan.secrets.insert(name, secret);
}

/// Read `[SOURCE:]FILE` into the plan's secrets. Gives the source's name, `""` for the
/// usual one, and how to ask it if it is a service: `[SOURCE:]URL` or `[SOURCE:]FILE.json`.
pub fn read(from: &str, plan: &mut TestPlan) -> anyhow::Result<Option<(String, SecretLookup)>> {
    let is_url = |text: &str| text.starts_with("https://") || text.starts_with("http://");
    // `C:` is a drive.
    let named = from
        .split_once(':')
        .filter(|(name, _)| name.len() > 1 && !is_url(from));
    let (source, place) = named.unwrap_or(("", from));
    let mut service = None;
    if is_url(place) {
        let bare = serde_json::json!({ "url": place });
        service = Some(serde_json::from_value(bare)?);
    }
    let read = || std::fs::read_to_string(place).with_context(|| format!("--secrets {place}"));
    if service.is_none() && place.ends_with(".json") {
        let about = serde_json::from_str(&read()?);
        service = Some(about.with_context(|| format!("--secrets {place}"))?);
    }
    if let Some(service) = service {
        let lookup = lookup(service).with_context(|| format!("--secrets {place}"))?;
        return Ok(Some((source.to_string(), lookup)));
    }
    for (number, line) in read()?.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            // Without the line, which may be a secret.
            anyhow::bail!("--secrets {place}: line {} is not NAME=VALUE", number + 1);
        };
        let name = match source {
            "" => name.trim().to_string(),
            source => format!("{source}:{}", name.trim()),
        };
        insert(plan, name, value.trim());
    }
    Ok(None)
}

fn lookup(mut service: Service) -> anyhow::Result<SecretLookup> {
    anyhow::ensure!(
        service.url.contains("{name}"),
        "the URL has no {{name}} in it"
    );
    let url = url::Url::parse(&service.url.replace("{name}", "name"))?;
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        name => name == Some(url::Host::Domain("localhost")),
    };
    anyhow::ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && local),
        "secrets need https://"
    );
    let env = loadr_core::script::env();
    for (name, value) in &mut service.headers {
        let given = serde_json::Value::from(value.as_str());
        let resolved = loadr_core::engine::resolve_static_value(&given, &env);
        let resolved = resolved.map_err(|e| anyhow::anyhow!("header {name}: {e}"))?;
        *value = resolved.as_str().unwrap_or_default().to_string();
        anyhow::ensure!(
            !value.contains("${env."),
            "header {name}: a variable is not set"
        );
    }
    let service = Arc::new(service);
    Ok(Arc::new(move |name| {
        // On its own thread: the caller may be inside a tokio runtime already.
        std::thread::scope(|scope| {
            let asking = scope.spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?;
                runtime.block_on(ask(&service, name))
            });
            asking.join().unwrap_or_else(|_| Err("failed".to_string()))
        })
    }))
}

/// The secret `name`, `None` if the service does not know it.
async fn ask(service: &Service, name: &str) -> Result<Option<String>, String> {
    let escaped: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
    let url = service.url.replace("{name}", &escaped.replace('+', "%20"));
    let limit = service
        .timeout
        .map_or(Duration::from_secs(30), |time| time.as_duration());
    let client = loadr_outputs::http_client();
    let mut pause = Duration::from_secs(1);
    let mut left = service.retries.unwrap_or(3);
    loop {
        let asked = tokio::time::timeout(limit, once(service, &client, &url)).await;
        let problem = match asked {
            Ok(Ok((status, text))) if status.is_success() => {
                return found(service, &text).map(Some)
            }
            Ok(Ok((http::StatusCode::NOT_FOUND, _))) => return Ok(None),
            Ok(Ok((status, _))) => {
                if !status.is_server_error() && status != http::StatusCode::TOO_MANY_REQUESTS {
                    return Err(format!("the service answered {status}"));
                }
                format!("the service answered {status}")
            }
            Ok(Err(e)) => e,
            Err(_) => "the service did not answer in time".to_string(),
        };
        if left == 0 {
            return Err(problem);
        }
        left -= 1;
        tokio::time::sleep(pause).await;
        pause *= 2;
    }
}

async fn once(
    service: &Service,
    client: &loadr_outputs::HttpClient,
    url: &str,
) -> Result<(http::StatusCode, String), String> {
    use http_body_util::BodyExt as _;
    let mut request = http::Request::builder()
        .method(service.method.as_deref().unwrap_or("GET"))
        .uri(url);
    for (name, value) in &service.headers {
        request = request.header(name, value);
    }
    let request = request.body(http_body_util::Full::default());
    let request = request.map_err(|e| e.to_string())?;
    let answer = client.request(request).await.map_err(|e| e.to_string())?;
    let status = answer.status();
    let body = http_body_util::Limited::new(answer.into_body(), LARGEST);
    let body = body.collect().await.map_err(|e| e.to_string())?.to_bytes();
    let text = String::from_utf8(body.into()).map_err(|_| "the answer is not text".to_string())?;
    Ok((status, text))
}

fn found(service: &Service, text: &str) -> Result<String, String> {
    let Some(path) = &service.path else {
        return Ok(text.trim_end_matches(['\r', '\n']).to_string());
    };
    let answer: serde_json::Value =
        serde_json::from_str(text).map_err(|_| "the answer is not JSON".to_string())?;
    let mut steps = path.split('.').filter(|step| !step.is_empty());
    let found = steps.try_fold(&answer, |value, step| match value {
        serde_json::Value::Array(items) => items.get(step.parse::<usize>().ok()?),
        value => value.get(step),
    });
    match found {
        Some(serde_json::Value::String(secret)) => Ok(secret.clone()),
        Some(serde_json::Value::Null) | None => Err(format!("the answer has no `{path}`")),
        Some(other) => Ok(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(from: &str) -> anyhow::Result<(TestPlan, Option<(String, SecretLookup)>)> {
        let mut plan = TestPlan::default();
        let service = read(from, &mut plan)?;
        Ok((plan, service))
    }

    #[test]
    fn files_and_flags() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("secrets");
        std::fs::write(&file, "# note\n\n a = b=c \n").expect("write");
        let file = file.display().to_string();
        let (plan, service) = read_all(&file).expect("read");
        assert!(service.is_none());
        assert_eq!(plan.secrets["a"].value.as_deref(), Some("b=c"));
        let (mut plan, _) = read_all(&format!("vault:{file}")).expect("read");
        assert_eq!(plan.secrets["vault:a"].value.as_deref(), Some("b=c"));
        set("x=y=z", &mut plan).expect("set");
        assert_eq!(plan.secrets["x"].value.as_deref(), Some("y=z"));
        for bad in ["hunter2", "=hunter2"] {
            let error = set(bad, &mut plan).expect_err(bad).to_string();
            assert!(!error.contains("hunter2"), "{error}");
        }
        std::fs::write(&file, "hunter2").expect("write");
        let error = format!("{:#}", read_all(&file).err().expect("not a pair"));
        assert!(
            error.contains("line 1") && !error.contains("hunter2"),
            "{error}"
        );
    }

    #[test]
    fn services_need_encryption_and_a_place_for_the_name() {
        for good in [
            "https://a.test/{name}",
            "http://127.0.0.1:1/{name}",
            "http://[::1]/{name}",
        ] {
            let (_, service) = read_all(good).expect(good);
            assert_eq!(service.expect("service").0, "");
            let (_, service) = read_all(&format!("vault:{good}")).expect(good);
            assert_eq!(service.expect("service").0, "vault");
        }
        for bad in [
            "http://a.test/{name}",
            "https://a.test/",
            "http://127.0.0.1.a.test/{name}",
        ] {
            assert!(read_all(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn answers() {
        let service = |path: Option<&str>| Service {
            url: String::new(),
            method: None,
            headers: BTreeMap::new(),
            path: path.map(str::to_string),
            timeout: None,
            retries: None,
        };
        let answer = r#"{"data": [{"value": "x"}, 5]}"#;
        assert_eq!(found(&service(None), "x \r\n"), Ok("x ".to_string()));
        assert_eq!(
            found(&service(Some("data.0.value")), answer),
            Ok("x".to_string())
        );
        assert_eq!(found(&service(Some("data.1")), answer), Ok("5".to_string()));
        for (path, text) in [("data.2", answer), ("nope", answer), ("a", "hunter2")] {
            let error = found(&service(Some(path)), text).expect_err(path);
            assert!(!error.contains("hunter2"), "{error}");
        }
    }
}
