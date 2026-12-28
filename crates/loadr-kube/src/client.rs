//! The Kubernetes API over HTTP. Inside a cluster it is reached with the pod's service
//! account, from outside through `kubectl proxy`, which knows every way to log in.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite};

const ACCOUNT: &str = "/var/run/secrets/kubernetes.io/serviceaccount";
/// The paths that `kubectl proxy` lets through. On Windows it opens a port, which other
/// users of the machine can reach.
const NEEDED: &str = "^/api/v1/namespaces/[^/]+/(services|pods)(/|$),\
    ^/apis/(batch|networking.k8s.io|loadr.io)/";
const TIMEOUT: Duration = Duration::from_secs(30);
const MOST_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// What the API said.
    #[error("Kubernetes: {message}")]
    Refused { status: u16, message: String },
    #[error("{0}")]
    Failed(String),
}

impl Error {
    pub fn is_status(&self, code: u16) -> bool {
        matches!(self, Error::Refused { status, .. } if *status == code)
    }
}

pub(crate) fn failed(text: impl Into<String>) -> Error {
    Error::Failed(text.into())
}

enum Place {
    Tcp(String),
    Tls(String, tokio_rustls::TlsConnector),
    #[cfg(unix)]
    Unix(PathBuf),
}

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

pub struct Kube {
    place: Place,
    host: String,
    /// Read for every request, since Kubernetes replaces it from time to time.
    token: Option<PathBuf>,
    /// Where things are unless a namespace is given.
    pub namespace: String,
    // `kubectl proxy`, and the directory with its socket. In this order: it goes first.
    _proxy: Option<tokio::process::Child>,
    _dir: Option<tempfile::TempDir>,
}

impl Kube {
    /// The cluster that this runs in, or else the one that `kubectl` uses.
    /// `LOADR_KUBE_API` names another API that needs no login.
    pub async fn connect(context: Option<&str>) -> Result<Self, Error> {
        if let Ok(address) = std::env::var("LOADR_KUBE_API") {
            return Self::at(&address);
        }
        let host = std::env::var("KUBERNETES_SERVICE_HOST").ok();
        match host.filter(|host| !host.is_empty() && context.is_none()) {
            Some(host) => Self::inside(&host),
            None => Self::through_kubectl(context).await,
        }
    }

    /// An API without login at `http://HOST:PORT`, such as that of `kubectl proxy`.
    pub fn at(address: &str) -> Result<Self, Error> {
        let host = address
            .strip_prefix("http://")
            .map(|it| it.trim_end_matches('/'));
        let host = host.ok_or_else(|| failed(format!("{address} does not start with http://")))?;
        Ok(Self::new(Place::Tcp(host.to_string()), host, "default"))
    }

    fn new(place: Place, host: &str, namespace: &str) -> Self {
        Kube {
            place,
            host: host.to_string(),
            token: None,
            namespace: namespace.to_string(),
            _proxy: None,
            _dir: None,
        }
    }

    fn inside(host: &str) -> Result<Self, Error> {
        let read = |name: &str| {
            let path = format!("{ACCOUNT}/{name}");
            std::fs::read(&path).map_err(|e| failed(format!("{path}: {e}")))
        };
        let mut roots = rustls::RootCertStore::empty();
        for cert in rustls_pemfile::certs(&mut read("ca.crt")?.as_slice()).flatten() {
            let _ = roots.add(cert);
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| failed(e.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let port = std::env::var("KUBERNETES_SERVICE_PORT").unwrap_or("443".to_string());
        let host = match host.contains(':') {
            true => format!("[{host}]:{port}"),
            false => format!("{host}:{port}"),
        };
        let namespace = String::from_utf8_lossy(&read("namespace")?)
            .trim()
            .to_string();
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config));
        let mut kube = Self::new(Place::Tls(host.clone(), tls), &host, &namespace);
        kube.token = Some(PathBuf::from(format!("{ACCOUNT}/token")));
        Ok(kube)
    }

    async fn through_kubectl(context: Option<&str>) -> Result<Self, Error> {
        let kubectl = || {
            let mut command = tokio::process::Command::new("kubectl");
            command.args(context.map(|name| format!("--context={name}")));
            command.stdin(Stdio::null()).kill_on_drop(true);
            // Ctrl-C is for loadr, which still has things to undo in the cluster.
            #[cfg(unix)]
            command.process_group(0);
            #[cfg(windows)]
            command.creation_flags(0x200); // CREATE_NEW_PROCESS_GROUP
            command
        };
        let missing = |e: std::io::Error| {
            failed(format!(
                "cannot start kubectl, which loadr needs to reach a cluster from outside: {e}"
            ))
        };
        let mut config = kubectl();
        config.args([
            "config",
            "view",
            "--minify",
            "--output=jsonpath={..namespace}",
        ]);
        let namespace = config.output().await.map_err(missing)?.stdout;
        let namespace = String::from_utf8_lossy(&namespace).trim().to_string();
        let namespace = Some(namespace).filter(|name| !name.is_empty());

        let dir = tempfile::tempdir().map_err(|e| failed(e.to_string()))?;
        let mut proxy = kubectl();
        proxy
            .args(["proxy", &format!("--accept-paths={NEEDED}")])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Only for this user, other than a port.
        #[cfg(unix)]
        proxy.arg(format!(
            "--unix-socket={}",
            dir.path().join("api").display()
        ));
        #[cfg(not(unix))]
        proxy.arg("--port=0");
        let mut proxy = proxy.spawn().map_err(missing)?;
        let (stdout, stderr) = (proxy.stdout.take(), proxy.stderr.take());
        let mut line = String::new();
        if let Some(stdout) = stdout {
            let mut stdout = tokio::io::BufReader::new(stdout);
            let _ = tokio::time::timeout(TIMEOUT, stdout.read_line(&mut line)).await;
        }
        if !line.starts_with("Starting to serve on") {
            let _ = proxy.start_kill();
            let mut why = String::new();
            if let Some(mut stderr) = stderr {
                let _ = stderr.read_to_string(&mut why).await;
            }
            return Err(failed(format!("kubectl proxy: {}", why.trim())));
        }
        #[cfg(unix)]
        let place = Place::Unix(dir.path().join("api"));
        #[cfg(not(unix))]
        let place = Place::Tcp(
            line.rsplit(' ')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string(),
        );
        let mut kube = Self::new(
            place,
            "localhost",
            namespace.as_deref().unwrap_or("default"),
        );
        kube._proxy = Some(proxy);
        kube._dir = Some(dir);
        Ok(kube)
    }

    async fn connection(&self) -> std::io::Result<Box<dyn Stream>> {
        Ok(match &self.place {
            Place::Tcp(address) => Box::new(tokio::net::TcpStream::connect(address).await?),
            Place::Tls(address, tls) => {
                let tcp = tokio::net::TcpStream::connect(address).await?;
                let host = address
                    .rsplit_once(':')
                    .map_or(address.as_str(), |(host, _)| host);
                let host = host.trim_matches(['[', ']']).to_string();
                let name = rustls::pki_types::ServerName::try_from(host);
                let name = name.map_err(std::io::Error::other)?;
                Box::new(tls.connect(name, tcp).await?)
            }
            #[cfg(unix)]
            Place::Unix(path) => Box::new(tokio::net::UnixStream::connect(path).await?),
        })
    }

    /// One request. Answers that are not JSON, such as logs, come as text.
    async fn call(
        &self,
        method: Method,
        path: &str,
        kind: &str,
        body: Option<&Value>,
    ) -> Result<Value, Error> {
        let sending = async {
            let broken = |e: String| failed(format!("cannot reach the Kubernetes API: {e}"));
            let mut request = Request::builder()
                .method(&method)
                .uri(path)
                .header("host", &self.host)
                .header("accept", "application/json")
                .header("user-agent", concat!("loadr/", env!("CARGO_PKG_VERSION")))
                .header("content-type", kind);
            if let Some(token) = &self.token {
                let token = tokio::fs::read_to_string(token).await;
                let token = token.map_err(|e| broken(e.to_string()))?;
                request = request.header("authorization", format!("Bearer {}", token.trim()));
            }
            let body = body.map(Value::to_string).unwrap_or_default();
            let request = request.body(Full::new(Bytes::from(body)));
            let request = request.map_err(|e| failed(format!("{path}: {e}")))?;

            let stream = self.connection().await.map_err(|e| broken(e.to_string()))?;
            let handshake = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await;
            let (mut sender, connection) = handshake.map_err(|e| broken(e.to_string()))?;
            let connection = tokio::spawn(connection);
            let answer = sender.send_request(request).await;
            let answer = answer.map_err(|e| broken(e.to_string()))?;
            let status = answer.status().as_u16();
            let bytes = Limited::new(answer.into_body(), MOST_BYTES).collect().await;
            let bytes = bytes.map_err(|e| broken(e.to_string()))?.to_bytes();
            connection.abort();
            Ok((status, bytes))
        };
        let (status, bytes) = tokio::time::timeout(TIMEOUT, sending)
            .await
            .map_err(|_| failed("the Kubernetes API does not answer"))??;
        let text = || String::from_utf8_lossy(&bytes).into_owned();
        let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(text()));
        if (200..300).contains(&status) {
            return Ok(value);
        }
        let message = value["message"].as_str().map_or_else(text, str::to_string);
        Err(Error::Refused { status, message })
    }

    pub async fn get(&self, path: &str) -> Result<Value, Error> {
        self.call(Method::GET, path, "application/json", None).await
    }

    /// The same, or `None` if it does not exist.
    pub async fn find(&self, path: &str) -> Result<Option<Value>, Error> {
        match self.get(path).await {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.is_status(404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Value>, Error> {
        let mut answer = self.get(path).await?;
        match answer["items"].take() {
            Value::Array(items) => Ok(items),
            _ => Ok(Vec::new()),
        }
    }

    /// Create `object` in the list at `path`.
    pub async fn create(&self, path: &str, object: &Value) -> Result<Value, Error> {
        let made = self.call(Method::POST, path, "application/json", Some(object));
        made.await
    }

    /// The same, but it is fine if it is there already.
    pub async fn ensure(&self, path: &str, object: &Value) -> Result<(), Error> {
        match self.create(path, object).await {
            Err(e) if !e.is_status(409) => Err(e),
            _ => Ok(()),
        }
    }

    /// Change some fields; `null` removes one (RFC 7386).
    pub async fn merge(&self, path: &str, change: &Value) -> Result<Value, Error> {
        let kind = "application/merge-patch+json";
        self.call(Method::PATCH, path, kind, Some(change)).await
    }

    /// Delete what may be gone already. `grace` is how long pods may take, in seconds.
    pub async fn delete(&self, path: &str, grace: Option<u64>) -> Result<(), Error> {
        let mut options = serde_json::json!({ "propagationPolicy": "Background" });
        if let Some(seconds) = grace {
            options["gracePeriodSeconds"] = seconds.into();
        }
        let gone = self.call(Method::DELETE, path, "application/json", Some(&options));
        match gone.await {
            Err(e) if !e.is_status(404) => Err(e),
            _ => Ok(()),
        }
    }
}

/// `name` if it can be the name of something in Kubernetes. It goes into paths.
pub(crate) fn valid(name: &str) -> Result<&str, Error> {
    let fits = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-.".contains(c);
    let good = !name.is_empty() && name.len() <= 253 && name.chars().all(fits);
    if good && !name.starts_with('.') {
        return Ok(name);
    }
    Err(failed(format!("`{name}` is not a name in Kubernetes")))
}
