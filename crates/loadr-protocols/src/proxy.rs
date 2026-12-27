//! Which requests go through which HTTP proxy.

use std::net::IpAddr;

use base64::Engine as _;
use loadr_config::HttpDefaults;
use loadr_core::error::ProtocolError;
use url::Url;

#[derive(Default)]
pub(crate) struct Proxies {
    http: Option<Url>,
    https: Option<Url>,
    /// From `NO_PROXY`; `None` if the test names its proxy, which is for everything.
    direct: Option<Vec<String>>,
}

impl Proxies {
    pub(crate) fn new(
        defaults: &HttpDefaults,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ProtocolError> {
        // Errors leave out the address, which may hold a password.
        let parse = |from: &str, address: &str| {
            let address = match address.contains("://") {
                true => address.to_string(),
                false => format!("http://{address}"),
            };
            let url = Url::parse(&address).ok().filter(Url::has_host);
            let url = url.filter(|url| matches!(url.scheme(), "http" | "https"));
            url.ok_or_else(|| {
                ProtocolError::InvalidRequest(format!("{from} is not the address of an HTTP proxy"))
            })
        };
        if let Some(address) = &defaults.proxy {
            let proxy = Some(parse("`proxy`", address)?);
            return Ok(Proxies {
                http: proxy.clone(),
                https: proxy,
                direct: None,
            });
        }
        if !defaults.proxy_from_env {
            return Ok(Proxies::default());
        }
        let value = |name: &str| {
            let value = env(name).or_else(|| env(&name.to_ascii_lowercase()));
            value.filter(|value| !value.is_empty())
        };
        let proxy = |name: &str| value(name).map(|value| parse(name, &value)).transpose();
        let direct = value("NO_PROXY").unwrap_or_default().to_ascii_lowercase();
        let direct = direct.split(',').map(|entry| entry.trim().to_string());
        Ok(Proxies {
            http: proxy("HTTP_PROXY")?,
            https: proxy("HTTPS_PROXY")?,
            direct: Some(direct.filter(|entry| !entry.is_empty()).collect()),
        })
    }

    pub(crate) fn any_over_tls(&self) -> bool {
        let all = [&self.http, &self.https];
        all.into_iter().flatten().any(|url| url.scheme() == "https")
    }

    /// The proxy for a request to `url`, unless it goes there directly.
    pub(crate) fn of(&self, url: &Url) -> Option<&Url> {
        let proxy = match url.scheme() {
            "https" => self.https.as_ref(),
            _ => self.http.as_ref(),
        }?;
        let direct = self.direct.as_ref().is_some_and(|direct| {
            let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
            let ip = host.parse::<IpAddr>().ok();
            let local = host == "localhost" || ip.is_some_and(|ip| ip.is_loopback());
            local
                || direct
                    .iter()
                    .any(|entry| covers(entry, host, ip, url.port_or_known_default()))
        });
        (!direct).then_some(proxy)
    }
}

/// Whether `entry` of `NO_PROXY` is about this host: `*`, an address, a range of
/// addresses, a domain with all below it, or `.domain` for only what is below it.
fn covers(entry: &str, host: &str, ip: Option<IpAddr>, port: Option<u16>) -> bool {
    if entry == "*" {
        return true;
    }
    if let Some(ip) = ip {
        let range = entry.parse::<ipnet::IpNet>().ok();
        if range.is_some_and(|range| range.contains(&ip)) || entry.parse() == Ok(ip) {
            return true;
        }
    }
    let (name, only) = match entry.rsplit_once(':') {
        Some((name, only)) if only.parse::<u16>().is_ok() => (name, only.parse().ok()),
        _ => (entry, None),
    };
    let below = |domain: &str| {
        host.strip_suffix(domain)
            .is_some_and(|rest| rest.ends_with('.'))
    };
    let named = match name.trim_start_matches('*').strip_prefix('.') {
        Some(domain) => below(domain),
        None => host == name || below(name),
    };
    named && (only.is_none() || only == port)
}

/// The login in a proxy's address, for `Proxy-Authorization`.
pub(crate) fn login(proxy: &Url) -> Option<String> {
    if proxy.username().is_empty() {
        return None;
    }
    let plain = |text: &str| percent_encoding::percent_decode_str(text).collect::<Vec<u8>>();
    let mut login = plain(proxy.username());
    login.push(b':');
    login.extend(plain(proxy.password().unwrap_or_default()));
    let login = base64::engine::general_purpose::STANDARD.encode(login);
    Some(format!("Basic {login}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_the_environment() {
        let env = |name: &str| {
            let value = match name {
                "HTTP_PROXY" => "proxy.test:3128",
                "https_proxy" => "http://ann:p%40ss@secure.test",
                "NO_PROXY" => "skip.test, .below.test,10.0.0.0/8,port.test:81,192.0.2.1",
                _ => return None,
            };
            Some(value.to_string())
        };
        let mut defaults = HttpDefaults::default();
        let none = Proxies::new(&defaults, env).expect("no proxies");
        let url = |text: &str| Url::parse(text).expect(text);
        assert!(none.of(&url("http://a.test")).is_none());

        defaults.proxy_from_env = true;
        let proxies = Proxies::new(&defaults, env).expect("proxies");
        let of = |text: &str| proxies.of(&url(text)).and_then(Url::host_str);
        for target in [
            "http://a.test",
            "http://below.test",
            "http://port.test",
            "http://noskip.test",
        ] {
            assert_eq!(of(target), Some("proxy.test"), "{target}");
        }
        for target in [
            "http://localhost:80",
            "http://127.0.0.1",
            "https://[::1]",
            "http://skip.test",
            "https://a.skip.test",
            "http://a.below.test",
            "http://10.1.2.3",
            "http://port.test:81",
            "https://192.0.2.1",
        ] {
            assert_eq!(of(target), None, "{target}");
        }
        assert_eq!(of("https://a.test"), Some("secure.test"));
        let secure = proxies.of(&url("https://a.test")).and_then(login);
        assert_eq!(secure.as_deref(), Some("Basic YW5uOnBAc3M="));

        // The test's own is for everything.
        defaults.proxy = Some("http://own.test:1".to_string());
        let proxies = Proxies::new(&defaults, env).expect("own proxy");
        let own = proxies
            .of(&url("https://127.0.0.1"))
            .and_then(Url::host_str);
        assert_eq!(own, Some("own.test"));
        defaults.proxy = Some("socks5://user:pass@own.test".to_string());
        let error = Proxies::new(&defaults, env).err().map(|e| e.to_string());
        assert!(error.is_some_and(|e| !e.contains("pass") && e.contains("HTTP proxy")));
    }
}
