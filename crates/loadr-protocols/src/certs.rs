//! What certificates and the answers about them say: the status that a server sends
//! along (OCSP stapling), and where to get an issuer that it left out (AIA).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use http_body_util::BodyExt as _;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};

use crate::net::Network;

/// Known for the whole process: none of it is trusted because it is here.
#[derive(Default)]
struct Seen {
    /// The status that came with a certificate, as [`status`] gives it.
    stapled: Mutex<HashMap<Vec<u8>, Arc<str>>>,
    issuers: RwLock<Vec<CertificateDer<'static>>>,
    /// Where the issuers are that were missing.
    wanted: Mutex<Vec<String>>,
    tried: tokio::sync::Mutex<HashMap<String, Instant>>,
}

static SEEN: LazyLock<Seen> = LazyLock::new(Seen::default);

/// How long to leave an address alone after it had no certificate.
const PAUSE: Duration = Duration::from_secs(10);
const LARGEST: usize = 1 << 20;

/// Servers decide what is remembered, so there is a limit to it: this many of each kind.
const MOST: usize = 256;
const LARGEST_CERTIFICATE: usize = 1 << 14;

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Remembers what servers send while `inner` checks it.
#[derive(Debug)]
pub(crate) struct Watching {
    pub inner: Arc<dyn ServerCertVerifier>,
    pub fetch_issuers: bool,
}

impl ServerCertVerifier for Watching {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let check = |chain: &[CertificateDer<'_>]| {
            self.inner
                .verify_server_cert(end_entity, chain, server_name, ocsp_response, now)
        };
        let mut checked = check(intermediates);
        let unknown = rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer);
        if self.fetch_issuers && checked.as_ref().err() == Some(&unknown) {
            let known = SEEN.issuers.read().unwrap_or_else(|e| e.into_inner());
            let chain = [intermediates, known.as_slice()].concat();
            checked = check(&chain);
            if checked.is_err() {
                let all = [end_entity].into_iter().chain(&chain);
                let addresses = all.filter_map(|cert| issuer_address(cert));
                let mut wanted = locked(&SEEN.wanted);
                let room = MOST.saturating_sub(wanted.len());
                wanted.extend(addresses.take(room));
            }
        }
        if checked.is_ok() && end_entity.len() <= LARGEST_CERTIFICATE {
            let mut stapled = locked(&SEEN.stapled);
            match status(ocsp_response) {
                Some(status) => {
                    if stapled.len() >= MOST {
                        stapled.clear();
                    }
                    stapled.insert(end_entity.to_vec(), status.into());
                }
                None => drop(stapled.remove(end_entity.as_ref())),
            }
        }
        checked
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// The status that came with the server's certificate, if any did.
pub(crate) fn stapled(chain: Option<&[CertificateDer<'static>]>) -> Option<Arc<str>> {
    locked(&SEEN.stapled).get(chain?.first()?.as_ref()).cloned()
}

/// To compare with later, see [`found_issuers`].
pub(crate) fn known_issuers() -> usize {
    SEEN.issuers.read().map_or(0, |issuers| issuers.len())
}

/// After a failed connection: whether there are more issuers than the `known` ones, so
/// that it may work now. Fetches those that were missing by the rules of the test.
pub(crate) async fn found_issuers(known: usize, network: &Network, user: u64) -> bool {
    if !network.fetch_issuers {
        return false;
    }
    // One at a time: other users want the same. Only then the list, or they would find it
    // empty and give up while the first one still fetches (`specs/tla/IssuerFetch.tla`).
    let mut tried = SEEN.tried.lock().await;
    let wanted = std::mem::take(&mut *locked(&SEEN.wanted));
    for address in wanted {
        if tried.get(&address).is_some_and(|at| at.elapsed() < PAUSE) {
            continue;
        }
        let fetching = tokio::time::timeout(Duration::from_secs(5), fetch(&address, network, user));
        let found = match fetching.await {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => {
                tracing::warn!("cannot fetch the issuer of a certificate from {address}: {e}");
                Vec::new()
            }
            Err(_) => {
                tracing::warn!("no answer from {address}, which has the issuer of a certificate");
                Vec::new()
            }
        };
        let mut issuers = SEEN.issuers.write().unwrap_or_else(|e| e.into_inner());
        for cert in found {
            let fits = issuers.len() < MOST && cert.len() <= LARGEST_CERTIFICATE;
            if fits && !issuers.contains(&cert) {
                issuers.push(cert);
            }
        }
        if tried.len() >= MOST {
            tried.retain(|_, at| at.elapsed() < PAUSE);
        }
        if tried.len() < MOST {
            tried.insert(address, Instant::now());
        }
    }
    known_issuers() > known
}

async fn fetch(
    address: &str,
    network: &Network,
    user: u64,
) -> Result<Vec<CertificateDer<'static>>, String> {
    let url = url::Url::parse(address).map_err(|e| e.to_string())?;
    let (tcp, _) = network.dial(&url, user, &mut Default::default()).await?;
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let io = hyper_util::rt::TokioIo::new(tcp);
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| text(&e))?;
    let connection = tokio::spawn(connection);
    let request = http::Request::get(&url[url::Position::BeforePath..url::Position::AfterQuery])
        .header(
            http::header::HOST,
            &url[url::Position::BeforeHost..url::Position::AfterPort],
        )
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .map_err(|e| text(&e))?;
    let answer = sender.send_request(request).await.map_err(|e| text(&e))?;
    let status = answer.status();
    let body = http_body_util::Limited::new(answer.into_body(), LARGEST);
    let body = body.collect().await.map_err(|e| text(&e))?.to_bytes();
    connection.abort();
    if status != http::StatusCode::OK {
        return Err(format!("the answer is {status}"));
    }
    match certificates(&body) {
        found if found.is_empty() => Err("there is no certificate".to_string()),
        found => Ok(found),
    }
}

/// The certificates in a file: one, or a PKCS #7 bundle of them, as DER or PEM.
fn certificates(data: &[u8]) -> Vec<CertificateDer<'static>> {
    let whole;
    let mut data = data;
    if data.starts_with(b"-----BEGIN") {
        let found: Vec<_> = rustls_pemfile::certs(&mut &data[..]).flatten().collect();
        if !found.is_empty() {
            return found;
        }
        let text = String::from_utf8_lossy(data);
        let lines = text
            .lines()
            .skip(1)
            .take_while(|line| !line.starts_with("-----"));
        let base64 = lines.map(str::trim).collect::<String>();
        use base64::Engine as _;
        let decoded = base64::engine::general_purpose::STANDARD.decode(base64);
        whole = decoded.unwrap_or_default();
        data = &whole;
    }
    let Some(top) = items(data).into_iter().next().filter(|top| top.tag == 0x30) else {
        return Vec::new();
    };
    let own = |item: &Item| CertificateDer::from(item.all.to_vec());
    match items(top.body).as_slice() {
        // ContentInfo: a type, and SignedData with the certificates in its field 0.
        [kind, content, ..] if kind.tag == 6 => {
            let signed = items(content.body).into_iter().next();
            let fields = signed.map(|signed| items(signed.body)).unwrap_or_default();
            let bundle = fields.iter().find(|field| field.tag == 0xa0);
            let bundle = bundle.map(|bundle| items(bundle.body)).unwrap_or_default();
            bundle
                .iter()
                .filter(|cert| cert.tag == 0x30)
                .map(own)
                .collect()
        }
        [body, ..] if body.tag == 0x30 => vec![own(&top)],
        _ => Vec::new(),
    }
}

/// Where a certificate says its issuer is: the method `caIssuers` with a URL.
fn issuer_address(cert: &[u8]) -> Option<String> {
    const METHOD: [u8; 11] = [6, 8, 0x2b, 6, 1, 5, 5, 7, 0x30, 2, 0x86];
    cert.windows(METHOD.len())
        .enumerate()
        .filter(|(_, window)| *window == METHOD)
        .filter_map(|(at, _)| items(&cert[at + METHOD.len() - 1..]).into_iter().next())
        .map(|url| String::from_utf8_lossy(url.body).into_owned())
        .find(|url| url.starts_with("http://"))
}

/// One value in DER.
struct Item<'a> {
    tag: u8,
    body: &'a [u8],
    all: &'a [u8],
}

/// The values in `data`, up to where it is damaged.
fn items(data: &[u8]) -> Vec<Item<'_>> {
    let mut items = Vec::new();
    let mut rest = data;
    while let [tag, length, after @ ..] = rest {
        let (length, after) = match length {
            0..0x80 => (usize::from(*length), after),
            _ => {
                let count = usize::from(length & 0x7f);
                let Some((digits, after)) = after.split_at_checked(count) else {
                    break;
                };
                if count > 4 {
                    break;
                }
                let number = |sum, digit: &u8| sum << 8 | usize::from(*digit);
                (digits.iter().fold(0, number), after)
            }
        };
        let Some((body, next)) = after.split_at_checked(length) else {
            break;
        };
        let all = &rest[..rest.len() - next.len()];
        items.push(Item {
            tag: *tag,
            body,
            all,
        });
        rest = next;
    }
    items
}

/// Seconds since 1970 of `20261227193219Z`.
fn seconds(time: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(time).ok()?;
    let part = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (part(0..4)?, part(4..6)?, part(6..8)?);
    // Years that start in March, so that a leap day is the last one.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + day - 1;
    let clock = part(8..10)? * 3600 + part(10..12)? * 60 + part(12..14)?;
    Some((days - 719_468) * 86_400 + clock)
}

const REASONS: [&str; 11] = [
    "unspecified",
    "key_compromise",
    "ca_compromise",
    "affiliation_changed",
    "superseded",
    "cessation_of_operation",
    "certificate_hold",
    "",
    "remove_from_crl",
    "privilege_withdrawn",
    "aa_compromise",
];

/// The status in an OCSP response (RFC 6960), and on a second line all of it as JSON.
/// Whether its signature is right is not checked.
fn status(response: &[u8]) -> Option<String> {
    let first = |data| items(data).into_iter().next();
    let top = items(first(response)?.body);
    let [answered, ..] = top.as_slice() else {
        return None;
    };
    let mut found = serde_json::json!({
        "produced_at": 0, "this_update": 0, "next_update": 0,
        "revoked_at": 0, "revocation_reason": "", "status": "server_failed",
    });
    if answered.body == [0] {
        let basic = items(first(top.get(1)?.body)?.body).into_iter().nth(1)?;
        let data = items(first(first(basic.body)?.body)?.body);
        let at = data.iter().position(|item| item.tag == 0x18)?;
        let one = items(first(data.get(at + 1)?.body)?.body);
        let [_, state, updated, more @ ..] = one.as_slice() else {
            return None;
        };
        found["produced_at"] = seconds(data[at].body)?.into();
        found["this_update"] = seconds(updated.body)?.into();
        if let Some(next) = more.iter().find(|item| item.tag == 0xa0) {
            found["next_update"] = seconds(first(next.body)?.body)?.into();
        }
        found["status"] = match state.tag & 0x1f {
            0 => "good",
            1 => "revoked",
            _ => "unknown",
        }
        .into();
        if state.tag & 0x1f == 1 {
            let details = items(state.body);
            found["revoked_at"] = seconds(details.first()?.body)?.into();
            let reason = details.get(1).and_then(|reason| first(reason.body));
            let reason = reason
                .and_then(|reason| reason.body.first().copied())
                .unwrap_or(0);
            let reason = REASONS
                .get(usize::from(reason))
                .copied()
                .unwrap_or_default();
            found["revocation_reason"] = reason.into();
        }
    }
    Some(format!("{}\n{found}", found["status"].as_str()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        for (text, wanted) in [
            ("19700101000000Z", 0),
            ("20000229235959Z", 951_868_799),
            ("20261227193219Z", 1_798_399_939),
        ] {
            assert_eq!(seconds(text.as_bytes()), Some(wanted), "{text}");
        }
        assert_eq!(seconds(b"2026"), None);
        assert_eq!(seconds("２０２６１２２７".as_bytes()), None);
    }

    fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
        let body = parts.concat();
        let length = (body.len() as u16).to_be_bytes();
        [&[tag, 0x82], &length[..], &body].concat()
    }

    fn response(state: &[u8]) -> Vec<u8> {
        let time = |text: &str| der(0x18, &[text.as_bytes()]);
        let next = der(0xa0, &[&time("20270101193219Z")]);
        let one = der(
            0x30,
            &[&der(0x30, &[]), state, &time("20261227193219Z"), &next],
        );
        let version_and_name = [der(0xa0, &[&[2, 1, 0]]), der(0xa1, &[])].concat();
        let made = time("20261227193220Z");
        let data = der(0x30, &[&version_and_name, &made, &der(0x30, &[&one])]);
        let basic = der(4, &[&der(0x30, &[&data])]);
        let bytes = der(0xa0, &[&der(0x30, &[&[6, 1, 1], &basic])]);
        der(0x30, &[&[10, 1, 0], &bytes])
    }

    #[test]
    fn certificate_status() {
        let read = |state: &[u8]| {
            let found = status(&response(state)).expect("status");
            let (status, all) = found.split_once('\n').expect("two lines");
            let all: serde_json::Value = serde_json::from_str(all).expect("json");
            assert_eq!(all["status"], status);
            all
        };
        let good = read(&[0x80, 0]);
        assert_eq!(
            (&good["status"], &good["revoked_at"]),
            (&"good".into(), &0.into())
        );
        assert_eq!(good["produced_at"], 1_798_399_940);
        assert_eq!(good["next_update"], 1_798_831_939);
        let when = der(0x18, &[b"20261201000000Z"]);
        let revoked = read(&der(0xa1, &[&when, &[0xa0, 3, 10, 1, 1]]));
        assert_eq!(revoked["revocation_reason"], "key_compromise");
        assert_eq!(revoked["revoked_at"], 1_796_083_200);
        assert_eq!(read(&[0x82, 0])["status"], "unknown");

        // "Try later" has nothing else, and damage is not an answer.
        assert!(status(&[0x30, 3, 10, 1, 3]).is_some_and(|s| s.starts_with("server_failed")));
        let whole = response(&[0x80, 0]);
        for length in 0..whole.len() {
            assert_eq!(status(&whole[..length]), None, "{length}");
        }
    }

    #[test]
    fn issuers_and_bundles() {
        let key = rcgen::KeyPair::generate().expect("key");
        let mut params = rcgen::CertificateParams::new(["a.test".to_string()]).expect("params");
        let method = |method: u8, url: &str| {
            let oid = [6, 8, 0x2b, 6, 1, 5, 5, 7, 0x30, method];
            der(0x30, &[&oid, &[0x86, url.len() as u8], url.as_bytes()])
        };
        let all = [
            method(1, "http://ocsp.test/"),
            method(2, "http://ca.test/a.der"),
        ];
        let access = der(0x30, &[&all[0], &all[1]]);
        let id = [1, 3, 6, 1, 5, 5, 7, 1, 1];
        params
            .custom_extensions
            .push(rcgen::CustomExtension::from_oid_content(&id, access));
        let cert = params.self_signed(&key).expect("certificate");
        let address = issuer_address(cert.der());
        assert_eq!(address.as_deref(), Some("http://ca.test/a.der"));

        let wanted = vec![cert.der().clone()];
        assert_eq!(certificates(cert.der()), wanted);
        assert_eq!(certificates(cert.pem().as_bytes()), wanted);
        let signed = der(
            0x30,
            &[&[2, 1, 1], &der(0x31, &[]), &der(0xa0, &[cert.der()])],
        );
        let bundle = der(0x30, &[&[6, 1, 1], &der(0xa0, &[&signed])]);
        assert_eq!(certificates(&bundle), wanted);
        assert!(certificates(b"<html>").is_empty() && certificates(&[]).is_empty());
    }
}
