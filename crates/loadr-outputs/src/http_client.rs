//! Shared hyper HTTP client helper for the push-based outputs.

use std::sync::LazyLock;

use bytes::Bytes;
use http::{HeaderName, HeaderValue, Method, Request, StatusCode, Uri};
use http_body_util::{BodyExt as _, Full};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;

pub type HttpClient = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

/// Trusts the well-known authorities and those of this machine.
static TLS: LazyLock<rustls::ClientConfig> = LazyLock::new(|| {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    let _ = rustls::crypto::ring::default_provider().install_default();
    rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth()
});

/// An address for messages: the rest of it can hold logins.
pub(crate) fn place(address: &(impl ToString + ?Sized)) -> String {
    let uri = address.to_string().parse::<Uri>().unwrap_or_default();
    let port = uri.port().map(|port| format!(":{port}"));
    match (uri.scheme_str(), uri.host()) {
        (Some(scheme), Some(host)) => format!("{scheme}://{host}{}", port.unwrap_or_default()),
        _ => "(not an address)".to_string(),
    }
}

/// Build an HTTP/1.1 client.
pub fn client() -> HttpClient {
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(TLS.clone())
        .https_or_http()
        .enable_http1()
        .build();
    Client::builder(TokioExecutor::new()).build(connector)
}

/// POST `body` to `uri` with the given headers; returns the response status.
pub(crate) async fn post(
    client: &HttpClient,
    uri: &Uri,
    headers: &[(HeaderName, HeaderValue)],
    body: Vec<u8>,
) -> Result<StatusCode, String> {
    let mut builder = Request::builder().method(Method::POST).uri(uri.clone());
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    let request = builder
        .body(Full::new(Bytes::from(body)))
        .map_err(|err| format!("build request: {err}"))?;
    let response = client
        .request(request)
        .await
        .map_err(|err| format!("request to {} failed: {err}", place(uri)))?;
    let status = response.status();
    // Drain the body so the connection can be reused.
    let _ = response.into_body().collect().await;
    Ok(status)
}

/// GET `uri` with the given headers; returns the response status and body bytes.
pub(crate) async fn get(
    client: &HttpClient,
    uri: &Uri,
    headers: &[(HeaderName, HeaderValue)],
) -> Result<(StatusCode, Vec<u8>), String> {
    let mut builder = Request::builder().method(Method::GET).uri(uri.clone());
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    let request = builder
        .body(Full::new(Bytes::new()))
        .map_err(|err| format!("build request: {err}"))?;
    let response = client
        .request(request)
        .await
        .map_err(|err| format!("request to {} failed: {err}", place(uri)))?;
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .map_err(|err| format!("read body from {}: {err}", place(uri)))?
        .to_bytes()
        .to_vec();
    Ok((status, body))
}

#[cfg(test)]
mod tests {
    use super::place;

    #[test]
    fn messages_have_no_logins() {
        for (address, shown) in [
            (
                "https://me:hunter2@db.test:8086/w?p=hunter2",
                "https://db.test:8086",
            ),
            ("http://[::1]:80/hunter2", "http://[::1]:80"),
            ("http://me:hunter2 @db.test", "(not an address)"),
        ] {
            assert_eq!(place(address), shown);
        }
    }
}
