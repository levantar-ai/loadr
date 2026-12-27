//! Shared TLS client configuration built once per handler from
//! [`loadr_config::TlsConfig`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use loadr_config::TlsConfig;
use loadr_core::error::ProtocolError;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::net::IoStream;
use crate::old_tls::{self, OldTls};

/// Resolve a possibly-relative path against the test definition directory.
pub(crate) fn resolve_path(base_dir: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    }
}

/// Certificate verifier that accepts everything (`insecure_skip_verify`).
#[derive(Debug)]
struct NoVerify {
    schemes: Vec<SignatureScheme>,
}

impl NoVerify {
    fn new() -> Self {
        NoVerify {
            schemes: rustls::crypto::ring::default_provider()
                .signature_verification_algorithms
                .supported_schemes(),
        }
    }
}

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes.clone()
    }
}

fn read_pem_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, ProtocolError> {
    let data = std::fs::read(path)
        .map_err(|e| ProtocolError::Tls(format!("cannot read PEM file {}: {e}", path.display())))?;
    pem_certs(&data, &path.display().to_string())
}

fn pem_certs(data: &[u8], source: &str) -> Result<Vec<CertificateDer<'static>>, ProtocolError> {
    let certs = rustls_pemfile::certs(&mut &data[..])
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ProtocolError::Tls(format!("invalid certificate in {source}: {e}")))?;
    if certs.is_empty() {
        return Err(ProtocolError::Tls(format!(
            "no certificates found in {source}"
        )));
    }
    Ok(certs)
}

fn read_pem_key(
    path: &Path,
    password: Option<&str>,
) -> Result<PrivateKeyDer<'static>, ProtocolError> {
    let data = std::fs::read(path)
        .map_err(|e| ProtocolError::Tls(format!("cannot read key file {}: {e}", path.display())))?;
    pem_key(&data, password, &path.display().to_string())
}

fn pem_key(
    data: &[u8],
    password: Option<&str>,
    source: &str,
) -> Result<PrivateKeyDer<'static>, ProtocolError> {
    let text = String::from_utf8_lossy(data);
    if text.contains("BEGIN ENCRYPTED PRIVATE KEY") || text.contains("Proc-Type: 4,ENCRYPTED") {
        let password = password
            .filter(|password| !password.is_empty())
            .ok_or_else(|| ProtocolError::Tls(format!("the key in {source} needs a password")))?;
        return crate::pem::decrypt(&text, password)
            .map_err(|e| ProtocolError::Tls(format!("cannot decrypt the key in {source}: {e}")));
    }
    rustls_pemfile::private_key(&mut &data[..])
        .map_err(|e| ProtocolError::Tls(format!("invalid key in {source}: {e}")))?
        .ok_or_else(|| ProtocolError::Tls(format!("no private key found in {source}")))
}

/// TLS settings that a script gives for one connection, in PEM format.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct ScriptTls {
    pub ca: Vec<String>,
    pub cert: Option<String>,
    pub key: Option<String>,
    pub password: Option<String>,
    pub insecure: bool,
}

/// A certificate, its issuers and its key.
pub(crate) type Identity = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

/// How to open TLS connections.
pub(crate) enum Connector {
    Modern(Arc<rustls::ClientConfig>),
    Old(OldTls),
}

/// An open connection, and what was agreed on for it.
pub(crate) struct Connected {
    pub stream: Box<dyn IoStream>,
    pub http2: bool,
    /// Such as `tls1.3`.
    pub version: &'static str,
    pub cipher: String,
    /// The status that came with the server's certificate.
    pub stapled: Option<Arc<str>>,
}

impl Connector {
    pub(crate) async fn connect(
        &self,
        name: ServerName<'static>,
        stream: Box<dyn IoStream>,
    ) -> Result<Connected, String> {
        let config = match self {
            Connector::Modern(config) => config.clone(),
            Connector::Old(old) => return old.connect(name, stream).await,
        };
        let connector = tokio_rustls::TlsConnector::from(config);
        let stream = connector.connect(name, stream).await;
        let stream = stream.map_err(|e| e.to_string())?;
        let session = stream.get_ref().1;
        let suite = session.negotiated_cipher_suite().map(|suite| suite.suite());
        let suite = suite.and_then(|suite| suite.as_str()).unwrap_or_default();
        Ok(Connected {
            http2: session.alpn_protocol() == Some(b"h2"),
            version: match session.protocol_version() {
                Some(rustls::ProtocolVersion::TLSv1_3) => "tls1.3",
                _ => "tls1.2",
            },
            cipher: suite.replace("TLS13_", "TLS_"),
            stapled: crate::certs::stapled(session.peer_certificates()),
            stream: Box::new(stream),
        })
    }
}

/// The TLS settings of a test: the same for every host, but for the client
/// certificate.
pub(crate) struct Tls {
    everywhere: Arc<Connector>,
    /// Domain patterns and the settings for them.
    by_domain: Vec<(Vec<String>, Arc<Connector>)>,
}

impl Tls {
    pub(crate) fn new(
        tls: &TlsConfig,
        base_dir: &Path,
        alpn: &[&[u8]],
    ) -> Result<Tls, ProtocolError> {
        let alpn = || alpn.iter().map(|name| name.to_vec()).collect::<Vec<_>>();
        let everywhere = client_config_for(tls, &ScriptTls::default(), base_dir, alpn())?;
        let mut by_domain = Vec::new();
        let mut add = |domains: &[String], script: ScriptTls| {
            let domains = domains
                .iter()
                .map(|name| name.to_ascii_lowercase())
                .collect();
            let config = client_config_for(tls, &script, base_dir, alpn())?;
            by_domain.push((domains, Arc::new(config)));
            Ok::<(), ProtocolError>(())
        };
        for identity in tls.identities.iter().filter(|it| !it.domains.is_empty()) {
            let script = ScriptTls {
                cert: Some(identity.cert.clone()),
                key: Some(identity.key.clone()),
                password: identity.password.clone(),
                ..Default::default()
            };
            add(&identity.domains, script)?;
        }
        for cert in &tls.client_certs {
            let read = |path: &Path| {
                let path = resolve_path(base_dir, path);
                std::fs::read_to_string(&path).map_err(|e| {
                    ProtocolError::Tls(format!("cannot read PEM file {}: {e}", path.display()))
                })
            };
            let script = ScriptTls {
                cert: Some(read(&cert.cert_file)?),
                key: Some(read(&cert.key_file)?),
                password: cert.key_password.clone(),
                ..Default::default()
            };
            add(&cert.domains, script)?;
        }
        Ok(Tls {
            everywhere: Arc::new(everywhere),
            by_domain,
        })
    }

    pub(crate) fn for_url(&self, url: &url::Url) -> Arc<Connector> {
        let host = url.host_str().unwrap_or_default();
        let mut configs = self.by_domain.iter();
        let own = configs.find(|(domains, _)| {
            domains
                .iter()
                .any(|pattern| crate::net::covers(pattern, host))
        });
        own.map_or(&self.everywhere, |(_, config)| config).clone()
    }
}

/// Leave only the ciphers `names` for TLS 1.2, and say which of them rustls does not have.
fn choose(provider: &mut rustls::crypto::CryptoProvider, names: &[String]) -> Vec<String> {
    let named = |suite: &rustls::SupportedCipherSuite, name: &str| {
        suite.suite().as_str().is_some_and(|known| known == name)
    };
    let missing = names.iter().filter(|name| {
        let mut known = provider.cipher_suites.iter();
        // Those of TLS 1.3 are always on.
        !known.any(|suite| named(suite, name))
            && !name.starts_with("TLS_AES")
            && !name.starts_with("TLS_CHACHA20")
    });
    let missing = missing.cloned().collect();
    provider
        .cipher_suites
        .retain(|suite| suite.tls13().is_some() || names.iter().any(|name| named(suite, name)));
    missing
}

/// The authorities that this machine trusts, for example a company's own, or those in
/// `SSL_CERT_FILE` and `SSL_CERT_DIR`.
static SYSTEM_ROOTS: LazyLock<Vec<CertificateDer<'static>>> = LazyLock::new(|| {
    let found = rustls_native_certs::load_native_certs();
    for e in &found.errors {
        tracing::debug!("cannot read a certificate of this machine: {e}");
    }
    found.certs
});

/// Build a [`Connector`] from loadr TLS settings and what a script adds to them.
///
/// Roots are the bundled webpki roots and this machine's; `ca_file` adds extra roots,
/// `cert_file`/`key_file` enable client auth and `insecure_skip_verify`
/// installs a verifier that accepts any certificate.
pub(crate) fn client_config_for(
    tls: &TlsConfig,
    script: &ScriptTls,
    base_dir: &Path,
    alpn: Vec<Vec<u8>>,
) -> Result<Connector, ProtocolError> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    roots.add_parsable_certificates(SYSTEM_ROOTS.iter().cloned());
    if let Some(ca) = &tls.ca_file {
        let path = resolve_path(base_dir, ca);
        for cert in read_pem_certs(&path)? {
            roots.add(cert).map_err(|e| {
                ProtocolError::Tls(format!("cannot add CA from {}: {e}", path.display()))
            })?;
        }
    }

    for ca in &script.ca {
        for cert in pem_certs(ca.as_bytes(), "`cacerts`")? {
            roots
                .add(cert)
                .map_err(|e| ProtocolError::Tls(format!("cannot add CA from `cacerts`: {e}")))?;
        }
    }

    // Restrict TLS versions when configured (default: 1.2 + 1.3).
    let parse_ver = |v: &str| -> Result<u8, ProtocolError> {
        match v.trim().trim_start_matches("TLSv").trim_start_matches("1.") {
            "0" => Ok(0),
            "1" => Ok(1),
            "2" => Ok(2),
            "3" => Ok(3),
            other => Err(ProtocolError::Tls(format!(
                "unsupported TLS version `{other}` (use `1.0`, `1.1`, `1.2` or `1.3`)"
            ))),
        }
    };
    let min = tls.min_version.as_deref().map(parse_ver).transpose()?;
    let max = tls.max_version.as_deref().map(parse_ver).transpose()?;
    let max = max.unwrap_or(3);
    let min = min.unwrap_or(if max < 2 { 0 } else { 2 });
    if min > max {
        return Err(ProtocolError::Tls(
            "TLS min_version is higher than max_version".to_string(),
        ));
    }
    let mut versions: Vec<&'static rustls::SupportedProtocolVersion> = Vec::new();
    for (n, v) in [
        (2u8, &rustls::version::TLS12),
        (3u8, &rustls::version::TLS13),
    ] {
        if (min..=max).contains(&n) {
            versions.push(v);
        }
    }
    let mut provider = rustls::crypto::ring::default_provider();
    let mut old = min < 2;
    let mut names = tls.cipher_suites.clone();
    if !names.is_empty() {
        // Some know this one by a shorter name.
        for name in names.iter_mut().filter(|it| it.ends_with("_POLY1305")) {
            name.push_str("_SHA256");
        }
        for name in choose(&mut provider, &names) {
            match old_tls::cipher(&name) {
                Some(_) => old = true,
                None => tracing::warn!("cipher {name} is not supported"),
            }
        }
    }
    let provider = Arc::new(provider);
    let insecure = tls.insecure_skip_verify || script.insecure;
    let inner: Arc<dyn ServerCertVerifier> = if insecure {
        tracing::warn!("TLS certificate verification is disabled (insecure_skip_verify)");
        Arc::new(NoVerify::new())
    } else {
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
            .build()
            .map_err(|e| ProtocolError::Tls(e.to_string()))?
    };
    let verifier = crate::certs::Watching {
        inner,
        fetch_issuers: tls.fetch_issuers,
    };
    let given = tls.identities.iter().find(|it| it.domains.is_empty());
    let given = given.filter(|_| script.cert.is_none() && script.key.is_none());
    let cert = script.cert.as_ref().or(given.map(|it| &it.cert));
    let key = script.key.as_ref().or(given.map(|it| &it.key));
    let password = script.password.as_deref();
    let password = password.or(given.and_then(|it| it.password.as_deref()));
    let identity = match (cert, key, &tls.cert_file, &tls.key_file) {
        (Some(cert), Some(key), ..) => Some((
            pem_certs(cert.as_bytes(), "`cert`")?,
            pem_key(key.as_bytes(), password, "`key`")?,
        )),
        (None, None, Some(cert), Some(key)) => Some((
            read_pem_certs(&resolve_path(base_dir, cert))?,
            read_pem_key(&resolve_path(base_dir, key), tls.key_password.as_deref())?,
        )),
        (None, None, None, None) => None,
        (Some(_), None, ..) | (None, Some(_), ..) => {
            return Err(ProtocolError::Tls(
                "`cert` and `key` must be given together".to_string(),
            ))
        }
        _ => {
            return Err(ProtocolError::Tls(
                "tls `cert_file` and `key_file` must be configured together".to_string(),
            ))
        }
    };
    if old {
        let ciphers: Vec<_> = names.iter().filter_map(|it| old_tls::cipher(it)).collect();
        if ciphers.is_empty() && !names.is_empty() {
            let text = "none of the ciphers is supported".to_string();
            return Err(ProtocolError::Tls(text));
        }
        let verifier = Arc::new(verifier);
        let old = OldTls::new((min, max), &ciphers, identity.as_ref(), &alpn, verifier);
        let old = old.map_err(|e| ProtocolError::Tls(format!("cannot use older TLS: {e}")))?;
        return Ok(Connector::Old(old));
    }
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&versions)
        .map_err(|e| ProtocolError::Tls(format!("no cipher for these TLS versions: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier));
    let mut config = match identity {
        Some((certs, key)) => builder
            .with_client_auth_cert(certs, key)
            .map_err(|e| ProtocolError::Tls(format!("invalid client certificate: {e}")))?,
        None => builder.with_no_client_auth(),
    };

    config.alpn_protocols = alpn;
    Ok(Connector::Modern(Arc::new(config)))
}

/// SNI server name for `url`, honoring the `server_name` override.
pub(crate) fn server_name(
    override_name: Option<&str>,
    url: &url::Url,
) -> Result<ServerName<'static>, ProtocolError> {
    if let Some(name) = override_name {
        return ServerName::try_from(name.to_string())
            .map_err(|e| ProtocolError::Tls(format!("invalid tls server_name `{name}`: {e}")));
    }
    match url.host() {
        Some(url::Host::Domain(d)) => ServerName::try_from(d.to_string())
            .map_err(|e| ProtocolError::Tls(format!("invalid server name `{d}`: {e}"))),
        Some(url::Host::Ipv4(ip)) => Ok(ServerName::IpAddress(ip.into())),
        Some(url::Host::Ipv6(ip)) => Ok(ServerName::IpAddress(ip.into())),
        None => Err(ProtocolError::InvalidRequest(format!(
            "url `{url}` has no host"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_may_give_an_encrypted_key() {
        let key = include_str!("../tests/keys/p8.pem");
        let open = pem_key(key.as_bytes(), Some("secret"), "`key`").expect("key");
        let pair = rcgen::KeyPair::try_from(&open).expect("pair");
        let params = rcgen::CertificateParams::new(["client.test".to_string()]).expect("params");
        let config = |password: Option<&str>| {
            let script = ScriptTls {
                cert: Some(params.self_signed(&pair).expect("certificate").pem()),
                key: Some(key.to_string()),
                password: password.map(str::to_string),
                ..Default::default()
            };
            client_config_for(&TlsConfig::default(), &script, Path::new("."), vec![])
        };
        let Ok(Connector::Modern(open)) = config(Some("secret")) else {
            panic!("no config");
        };
        assert!(open.client_auth_cert_resolver.has_certs());
        assert!(config(Some("wrong")).is_err());
        assert!(config(None).is_err());
    }
}
