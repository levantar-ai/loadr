//! TLS 1.0, TLS 1.1 and old ciphers, which rustls does not have: with OpenSSL, only for
//! tests that ask for them. Certificates are checked by the same rules as elsewhere.

use std::pin::Pin;
use std::sync::{Arc, LazyLock};

use openssl::error::ErrorStack;
use openssl::pkey::PKey;
use openssl::provider::Provider;
use openssl::ssl::{Ssl, SslContext, SslMethod, SslOptions, SslVerifyMode, SslVersion, StatusType};
use openssl::x509::X509;
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_openssl::SslStream;

use crate::net::IoStream;
use crate::tls::{Connected, Identity};

/// The ones that a test has to name are in `legacy`. Loaded until the program ends.
static PROVIDERS: LazyLock<Result<[Provider; 2], ErrorStack>> = LazyLock::new(|| {
    let load = |name| Provider::load(None, name);
    Ok([load("default")?, load("legacy")?])
});

/// The name that OpenSSL has for a cipher, such as `TLS_RSA_WITH_RC4_128_SHA`.
pub(crate) fn cipher(name: &str) -> Option<&'static str> {
    let plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !plain {
        return None;
    }
    let known = openssl::ssl::cipher_name(name);
    // Neither encrypted nor checked, or without a certificate.
    let open = ["_NULL_", "_anon_", "_EXPORT_"];
    let safe = !open.iter().any(|part| name.contains(part));
    (safe && known != "(NONE)").then_some(known)
}

pub(crate) struct OldTls {
    context: SslContext,
    verifier: Arc<dyn ServerCertVerifier>,
}

impl OldTls {
    /// `versions` are the lowest and the highest one: 0 is TLS 1.0. Without `ciphers`, all
    /// but the weak ones are offered.
    pub(crate) fn new(
        versions: (u8, u8),
        ciphers: &[&str],
        identity: Option<&Identity>,
        alpn: &[Vec<u8>],
        verifier: Arc<dyn ServerCertVerifier>,
    ) -> Result<Self, ErrorStack> {
        if let Err(e) = &*PROVIDERS {
            return Err(e.clone());
        }
        let version = |number| match number {
            0 => SslVersion::TLS1,
            1 => SslVersion::TLS1_1,
            2 => SslVersion::TLS1_2,
            _ => SslVersion::TLS1_3,
        };
        let mut context = SslContext::builder(SslMethod::tls_client())?;
        // OpenSSL leaves out the old versions, and the keys that go with them, above this.
        context.set_security_level(0);
        context.set_min_proto_version(Some(version(versions.0)))?;
        context.set_max_proto_version(Some(version(versions.1)))?;
        context.set_cipher_list(&match ciphers {
            [] => "DEFAULT:!aNULL:!eNULL:!PSK:!SRP:!RC4:!3DES:!IDEA:!SEED".to_string(),
            named => named.join(":"),
        })?;
        // Servers from before 2010 do not say whether they renegotiate safely. This client
        // never does. The crate has no name for SSL_OP_LEGACY_SERVER_CONNECT.
        let legacy_server_connect = SslOptions::from_bits_retain(4);
        context.set_options(legacy_server_connect | SslOptions::NO_RENEGOTIATION);
        if let Some((certs, key)) = identity {
            for (at, cert) in certs.iter().enumerate() {
                let cert = X509::from_der(cert)?;
                match at {
                    0 => context.set_certificate(&cert)?,
                    _ => context.add_extra_chain_cert(cert)?,
                }
            }
            let key = PKey::private_key_from_der(key.secret_der())?;
            context.set_private_key(&key)?;
            context.check_private_key()?;
        }
        if !alpn.is_empty() {
            let named = alpn
                .iter()
                .map(|name| [&[name.len() as u8], &name[..]].concat());
            context.set_alpn_protos(&named.collect::<Vec<_>>().concat())?;
        }
        // Checked below, before anything is sent.
        context.set_verify(SslVerifyMode::NONE);
        Ok(OldTls {
            context: context.build(),
            verifier,
        })
    }

    pub(crate) async fn connect(
        &self,
        name: ServerName<'static>,
        stream: Box<dyn IoStream>,
    ) -> Result<Connected, String> {
        let failed = |e: ErrorStack| e.to_string();
        let mut ssl = Ssl::new(&self.context).map_err(failed)?;
        if let ServerName::DnsName(name) = &name {
            ssl.set_hostname(name.as_ref()).map_err(failed)?;
        }
        ssl.set_status_type(StatusType::OCSP).map_err(failed)?;
        let mut stream = SslStream::new(ssl, stream).map_err(failed)?;
        let connected = Pin::new(&mut stream).connect().await;
        connected.map_err(|e| {
            let errors = e.ssl_error().map(ErrorStack::errors).unwrap_or_default();
            let reason = errors.last().and_then(|last| last.reason());
            reason.map_or_else(|| e.to_string(), str::to_string)
        })?;

        let ssl = stream.ssl();
        let chain = ssl.peer_cert_chain().into_iter().flatten();
        let chain = chain.map(|cert| cert.to_der().map(CertificateDer::from));
        let chain = chain.collect::<Result<Vec<_>, _>>().map_err(failed)?;
        let (own, issuers) = chain.split_first().ok_or("the server has no certificate")?;
        let stapled = ssl.ocsp_status().unwrap_or_default();
        self.verifier
            .verify_server_cert(own, issuers, &name, stapled, UnixTime::now())
            .map_err(|e| e.to_string())?;
        let cipher = ssl.current_cipher().and_then(|it| it.standard_name());
        Ok(Connected {
            http2: ssl.selected_alpn_protocol() == Some(b"h2"),
            version: match ssl.version2() {
                Some(SslVersion::TLS1) => "tls1.0",
                Some(SslVersion::TLS1_1) => "tls1.1",
                Some(SslVersion::TLS1_2) => "tls1.2",
                _ => "tls1.3",
            },
            cipher: cipher.unwrap_or_default().to_string(),
            stapled: crate::certs::stapled(Some(&chain)),
            stream: Box::new(stream),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use loadr_config::TlsConfig;
    use openssl::ssl::SslFiletype;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;
    use crate::tls::{client_config_for, ScriptTls};

    struct Files {
        dir: tempfile::TempDir,
    }

    impl Files {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("dir");
            let write = |name: &str, text: String| {
                std::fs::write(dir.path().join(name), text).expect("write");
            };
            let key = rcgen::KeyPair::generate().expect("key");
            let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("params");
            params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            let ca = rcgen::CertifiedIssuer::self_signed(params, key).expect("ca");
            write("ca.pem", ca.pem());
            // Old ciphers need such a key, which rcgen cannot make.
            let key = openssl::rsa::Rsa::generate(2048).expect("key");
            let key = PKey::from_rsa(key).expect("key");
            let key = key.private_key_to_pem_pkcs8().expect("pem");
            let key = String::from_utf8(key).expect("text");
            let pair = rcgen::KeyPair::from_pem(&key).expect("pair");
            let params = rcgen::CertificateParams::new(["old.test".to_string()]).expect("params");
            write(
                "cert.pem",
                params.signed_by(&pair, &ca).expect("cert").pem(),
            );
            write("key.pem", key);
            Files { dir }
        }

        fn path(&self, name: &str) -> std::path::PathBuf {
            self.dir.path().join(name)
        }
    }

    /// Connect a client with these settings to a server that has only this version and cipher.
    async fn connect(
        files: &Files,
        (version, cipher): (SslVersion, &str),
        tls: &TlsConfig,
        name: &'static str,
    ) -> Result<(&'static str, String), String> {
        let _ = PROVIDERS.as_ref().expect("providers");
        let mut server = SslContext::builder(SslMethod::tls_server()).expect("server");
        server.set_security_level(0);
        server
            .set_min_proto_version(Some(version))
            .expect("version");
        server
            .set_max_proto_version(Some(version))
            .expect("version");
        server.set_cipher_list(cipher).expect("cipher");
        let pem = SslFiletype::PEM;
        let (cert, key) = (files.path("cert.pem"), files.path("key.pem"));
        server.set_certificate_file(cert, pem).expect("cert");
        server.set_private_key_file(key, pem).expect("key");
        server.set_ca_file(files.path("ca.pem")).expect("ca");
        if tls.cert_file.is_some() {
            server.set_verify(SslVerifyMode::PEER | SslVerifyMode::FAIL_IF_NO_PEER_CERT);
        }
        let ssl = Ssl::new(&server.build()).expect("ssl");
        let (near, far) = tokio::io::duplex(1 << 14);
        let echo = tokio::spawn(async move {
            let mut stream = SslStream::new(ssl, far).expect("stream");
            Pin::new(&mut stream).accept().await.ok()?;
            let mut text = [0; 4];
            stream.read_exact(&mut text).await.ok()?;
            stream.write_all(&text).await.ok()
        });

        let client = client_config_for(tls, &ScriptTls::default(), Path::new("."), vec![]);
        let client = client.map_err(|e| e.to_string())?;
        let name = ServerName::try_from(name).expect("name");
        let mut connected = client.connect(name, Box::new(near)).await?;
        let mut text = [0; 4];
        connected.stream.write_all(b"ping").await.expect("write");
        connected.stream.read_exact(&mut text).await.expect("read");
        assert_eq!(&text, b"ping");
        echo.await.expect("server").expect("echo");
        Ok((connected.version, connected.cipher))
    }

    fn settings(files: &Files, versions: [Option<&str>; 2], ciphers: &[&str]) -> TlsConfig {
        let [min_version, max_version] = versions.map(|it| it.map(str::to_string));
        TlsConfig {
            ca_file: Some(files.path("ca.pem")),
            min_version,
            max_version,
            cipher_suites: ciphers.iter().map(|it| it.to_string()).collect(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn old_servers_can_be_tested() {
        let files = Files::new();
        let (v10, v11, v12) = (SslVersion::TLS1, SslVersion::TLS1_1, SslVersion::TLS1_2);
        let (rc4, des) = ("TLS_RSA_WITH_RC4_128_SHA", "TLS_RSA_WITH_3DES_EDE_CBC_SHA");
        let aes = "TLS_RSA_WITH_AES_128_CBC_SHA";
        for (server, versions, ciphers, expected) in [
            (
                (v10, "AES128-SHA"),
                [Some("1.0"), None],
                &[][..],
                ("tls1.0", aes),
            ),
            (
                (v10, "AES128-SHA"),
                [None, Some("1.1")],
                &[],
                ("tls1.0", aes),
            ),
            (
                (v11, "AES128-SHA"),
                [Some("TLSv1.1"), None],
                &[],
                ("tls1.1", aes),
            ),
            (
                (v10, "DES-CBC3-SHA"),
                [Some("1.0"), None],
                &[des],
                ("tls1.0", des),
            ),
            (
                (v10, "RC4-SHA"),
                [Some("1.0"), None],
                &[rc4],
                ("tls1.0", rc4),
            ),
            // A cipher that only the old library has, for a version that both have.
            ((v12, "RC4-SHA"), [None, None], &[aes, rc4], ("tls1.2", rc4)),
        ] {
            let tls = settings(&files, versions, ciphers);
            let agreed = connect(&files, server, &tls, "old.test").await;
            let (version, cipher) = agreed.unwrap_or_else(|e| panic!("{versions:?}: {e}"));
            assert_eq!((version, cipher.as_str()), expected);
        }

        // Only if a test asks for it.
        for (server, versions, ciphers) in [
            ((v10, "AES128-SHA"), [None, None], &[][..]),
            ((v10, "RC4-SHA"), [Some("1.0"), None], &[]),
            ((v10, "DES-CBC3-SHA"), [Some("1.0"), None], &[]),
            ((v10, "AES128-SHA"), [Some("1.1"), None], &[]),
            ((v12, "RC4-SHA"), [None, None], &[aes]),
        ] {
            let tls = settings(&files, versions, ciphers);
            let refused = connect(&files, server, &tls, "old.test").await;
            assert!(refused.is_err(), "{versions:?} {ciphers:?}");
        }
    }

    #[tokio::test]
    async fn old_servers_need_a_certificate_too() {
        let files = Files::new();
        let server = (SslVersion::TLS1, "AES128-SHA");
        let mut tls = settings(&files, [Some("1.0"), None], &[]);
        let wrong = connect(&files, server, &tls, "other.test").await;
        assert!(wrong.is_err_and(|e| e.contains("not valid for name")));
        // Its own, if the server wants one.
        tls.cert_file = Some(files.path("cert.pem"));
        tls.key_file = Some(files.path("key.pem"));
        connect(&files, server, &tls, "old.test")
            .await
            .expect("mutual");

        tls.ca_file = None;
        let unknown = connect(&files, server, &tls, "old.test").await;
        assert!(unknown.is_err_and(|e| e.contains("UnknownIssuer")));
        tls.insecure_skip_verify = true;
        connect(&files, server, &tls, "old.test")
            .await
            .expect("not checked");
    }

    #[test]
    fn ciphers_that_protect_nothing_are_not_offered() {
        for name in [
            "TLS_RSA_WITH_NULL_SHA",
            "TLS_DH_anon_WITH_AES_128_CBC_SHA",
            "TLS_RSA\0",
            "ALL:@SECLEVEL=0",
            "",
        ] {
            assert_eq!(cipher(name), None, "{name}");
        }
        assert_eq!(cipher("TLS_RSA_WITH_RC4_128_SHA"), Some("RC4-SHA"));
    }
}
