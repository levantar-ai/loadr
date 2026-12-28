//! Small networking helpers shared by the protocol handlers.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use loadr_config::{DnsPolicy, DnsSelect, Dur, HttpDefaults};
use loadr_core::error::ProtocolError;
use loadr_core::protocol::Timings;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// Milliseconds elapsed since `start` as `f64`.
pub(crate) fn ms_since(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

/// Object-safe async byte stream (TCP or TLS) used behind `Box<dyn _>`.
pub(crate) trait IoStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> IoStream for T {}

/// How to reach the hosts that a test names: overrides, DNS, what is off limits
/// and which address of this machine to use.
#[derive(Default)]
pub struct Network {
    /// Pattern and address, the most specific pattern first.
    hosts: Vec<(String, String)>,
    block_hosts: Vec<String>,
    block_ips: Vec<ipnet::IpNet>,
    local_ips: Vec<LocalIps>,
    dns: Option<Dns>,
    pub(crate) fetch_issuers: bool,
}

struct Dns {
    /// `None` keeps answers for the whole test.
    ttl: Option<Duration>,
    select: DnsSelect,
    policy: DnsPolicy,
    known: Mutex<HashMap<String, Answer>>,
}

struct Answer {
    at: Instant,
    addresses: Vec<IpAddr>,
    turn: usize,
}

/// `count` addresses in a row.
#[derive(Debug, PartialEq)]
struct LocalIps {
    first: IpAddr,
    count: u128,
}

impl LocalIps {
    fn parse(text: &str) -> Option<LocalIps> {
        let number = |ip: IpAddr| match ip {
            IpAddr::V4(ip) => u128::from(u32::from(ip)),
            IpAddr::V6(ip) => u128::from(ip),
        };
        let text = text.trim();
        let (first, last) = if let Ok(net) = text.parse::<ipnet::IpNet>() {
            // Without the network's own address and its broadcast address.
            match net {
                ipnet::IpNet::V4(v4) if v4.prefix_len() < 31 => {
                    let ends = (u32::from(v4.network()) + 1, u32::from(v4.broadcast()) - 1);
                    (Ipv4Addr::from(ends.0).into(), Ipv4Addr::from(ends.1).into())
                }
                _ => (net.network(), net.broadcast()),
            }
        } else {
            let (first, last) = text.split_once('-').unwrap_or((text, text));
            (first.trim().parse().ok()?, last.trim().parse().ok()?)
        };
        let ordered = first.is_ipv4() == last.is_ipv4() && first <= last;
        ordered.then(|| LocalIps {
            first,
            count: (number(last) - number(first)).saturating_add(1),
        })
    }

    fn at(&self, index: u128) -> IpAddr {
        match self.first {
            IpAddr::V4(ip) => Ipv4Addr::from(u32::from(ip) + index as u32).into(),
            IpAddr::V6(ip) => Ipv6Addr::from(u128::from(ip) + index).into(),
        }
    }
}

/// Whether `pattern` (`name` or `*.name`, `*` for everything) covers `host`.
pub(crate) fn covers(pattern: &str, host: &str) -> bool {
    match pattern.strip_prefix('*') {
        Some(end) => host.len() > end.len() && host.ends_with(end),
        None => host == pattern,
    }
}

impl Network {
    pub fn new(defaults: &HttpDefaults) -> Result<Self, ProtocolError> {
        let invalid = |what: &str, text: &str| {
            ProtocolError::InvalidRequest(format!("`{text}` in `{what}` is not valid"))
        };
        // These end up in one of Chrome's flags, where spaces and commas mean something.
        let plain = |c: char| c.is_ascii_alphanumeric() || ".-_:[]".contains(c);
        let pattern = |text: &str| {
            let name = text.trim().to_ascii_lowercase();
            let rest = name.strip_prefix('*').unwrap_or(&name);
            let whole = !name.is_empty() && rest.chars().all(plain);
            whole.then_some(name)
        };
        let mut hosts = Vec::new();
        for (host, address) in &defaults.hosts {
            let host = pattern(host).ok_or_else(|| invalid("hosts", host))?;
            let address = address.trim();
            if address.is_empty() || !address.chars().all(plain) {
                return Err(invalid("hosts", address));
            }
            hosts.push((host, address.to_string()));
        }
        hosts.sort_by_key(|(host, _)| (host.starts_with('*'), std::cmp::Reverse(host.len())));

        let mut network = Network {
            fetch_issuers: defaults.tls.fetch_issuers,
            hosts,
            ..Default::default()
        };
        for host in &defaults.block_hosts {
            let host = pattern(host).ok_or_else(|| invalid("block_hosts", host))?;
            network.block_hosts.push(host);
        }
        for text in &defaults.block_ips {
            let net = text.parse::<ipnet::IpNet>().ok();
            let net = net.or_else(|| text.parse::<IpAddr>().ok().map(Into::into));
            let net = net.ok_or_else(|| invalid("block_ips", text))?;
            network.block_ips.push(net);
        }
        for text in &defaults.local_ips {
            let ips = LocalIps::parse(text).ok_or_else(|| invalid("local_ips", text))?;
            network.local_ips.push(ips);
        }
        if let Some(dns) = &defaults.dns {
            let ttl = match dns.ttl.as_deref() {
                None => Some(Duration::from_secs(300)),
                Some("inf") => None,
                Some(text) => {
                    let ttl = Dur::parse(text).map_err(|_| invalid("dns.ttl", text))?;
                    Some(ttl.as_duration())
                }
            };
            network.dns = Some(Dns {
                ttl,
                select: dns.select,
                policy: dns.policy,
                known: Mutex::default(),
            });
        }
        Ok(network)
    }

    /// The address of this machine for the user `user`.
    pub(crate) fn local_ip(&self, user: u64) -> Option<IpAddr> {
        let all = self.local_ips.iter();
        let all = all.fold(0u128, |sum, ips| sum.saturating_add(ips.count));
        // Users are counted from 1.
        let mut index = u128::from(user.saturating_sub(1)).checked_rem(all)?;
        for ips in &self.local_ips {
            if index < ips.count {
                return Some(ips.at(index));
            }
            index -= ips.count;
        }
        None
    }

    /// The addresses to try for `host:port`, best first. Records the time of a
    /// lookup in `timings`; an address needs none.
    pub(crate) async fn resolve(
        &self,
        host: &url::Host<&str>,
        port: u16,
        user: u64,
        timings: &mut Timings,
    ) -> Result<Vec<SocketAddr>, String> {
        let name = match host {
            url::Host::Domain(name) => name.trim_end_matches('.').to_ascii_lowercase(),
            url::Host::Ipv4(ip) => ip.to_string(),
            url::Host::Ipv6(ip) => ip.to_string(),
        };
        self.check_name(&name)?;

        let named = format!("{name}:{port}");
        let mut hosts = self.hosts.iter();
        let mapped = hosts.find(|(pattern, _)| covers(pattern, &named) || covers(pattern, &name));
        let mut addresses = match (mapped, host) {
            (Some((_, mapped)), _) => {
                let ip = mapped.trim_matches(['[', ']']).parse::<IpAddr>();
                if let Ok(ip) = ip {
                    vec![SocketAddr::new(ip, port)]
                } else if let Ok(address) = mapped.parse::<SocketAddr>() {
                    vec![address]
                } else {
                    let (name, port) = match mapped.rsplit_once(':') {
                        Some((name, port)) => (name, port.parse().ok()),
                        None => (mapped.as_str(), Some(port)),
                    };
                    let port = port.ok_or_else(|| format!("hosts: `{mapped}` is not valid"))?;
                    self.lookup(name, port, timings).await?
                }
            }
            (None, url::Host::Ipv4(ip)) => vec![SocketAddr::new((*ip).into(), port)],
            (None, url::Host::Ipv6(ip)) => vec![SocketAddr::new((*ip).into(), port)],
            (None, url::Host::Domain(_)) => self.lookup(&name, port, timings).await?,
        };
        self.check_addresses(&addresses)?;
        if let Some(local) = self.local_ip(user) {
            addresses.retain(|address| address.is_ipv4() == local.is_ipv4());
            if addresses.is_empty() {
                return Err(format!("{name} cannot be reached from {local}"));
            }
        }
        Ok(addresses)
    }

    async fn lookup(
        &self,
        name: &str,
        port: u16,
        timings: &mut Timings,
    ) -> Result<Vec<SocketAddr>, String> {
        let ask = async |timings: &mut Timings| {
            let start = Instant::now();
            let found = tokio::net::lookup_host((name, port)).await;
            let found = found.map_err(|e| format!("dns lookup for `{name}` failed: {e}"))?;
            let found: Vec<IpAddr> = found.map(|address| address.ip()).collect();
            timings.dns_ms = ms_since(start);
            match found.is_empty() {
                true => Err(format!("dns lookup for `{name}` returned no addresses")),
                false => Ok(found),
            }
        };
        let with_port = |ip: IpAddr| SocketAddr::new(ip, port);
        let Some(dns) = &self.dns else {
            return Ok(ask(timings).await?.into_iter().map(with_port).collect());
        };

        let fresh = |answer: &Answer| dns.ttl.is_none_or(|ttl| answer.at.elapsed() < ttl);
        let known = dns
            .known
            .lock()
            .map_err(|e| e.to_string())?
            .get(name)
            .is_some_and(fresh);
        let answer = match known {
            true => None,
            false => Some(ask(timings).await?),
        };
        let mut known = dns.known.lock().map_err(|e| e.to_string())?;
        let entry = known.entry(name.to_string()).or_insert_with(|| Answer {
            at: Instant::now(),
            addresses: Vec::new(),
            turn: 0,
        });
        if let Some(mut addresses) = answer {
            let v4 = addresses.iter().any(IpAddr::is_ipv4);
            let v6 = addresses.iter().any(IpAddr::is_ipv6);
            match dns.policy {
                DnsPolicy::Any => {}
                DnsPolicy::OnlyIpv4 => addresses.retain(IpAddr::is_ipv4),
                DnsPolicy::OnlyIpv6 => addresses.retain(IpAddr::is_ipv6),
                DnsPolicy::PreferIpv4 if v4 => addresses.retain(IpAddr::is_ipv4),
                DnsPolicy::PreferIpv6 if v6 => addresses.retain(IpAddr::is_ipv6),
                DnsPolicy::PreferIpv4 | DnsPolicy::PreferIpv6 => {}
            }
            entry.addresses = addresses;
            entry.at = Instant::now();
        }
        let count = entry.addresses.len();
        let chosen = match dns.select {
            DnsSelect::First => 0,
            DnsSelect::Random => rand::random_range(0..count.max(1)),
            DnsSelect::RoundRobin => entry.turn % count.max(1),
        };
        entry.turn = entry.turn.wrapping_add(1);
        let chosen = entry.addresses.get(chosen);
        let chosen = chosen.ok_or_else(|| format!("dns: `{name}` has no address of that kind"))?;
        Ok(vec![with_port(*chosen)])
    }

    fn check_name(&self, name: &str) -> Result<(), String> {
        match self.block_hosts.iter().find(|p| covers(p, name)) {
            Some(pattern) => Err(format!("the hostname {name} is blocked by `{pattern}`")),
            None => Ok(()),
        }
    }

    fn check_addresses(&self, addresses: &[SocketAddr]) -> Result<(), String> {
        for address in addresses {
            let ip = address.ip().to_canonical();
            if let Some(net) = self.block_ips.iter().find(|net| net.contains(&ip)) {
                return Err(format!("the address {ip} is blocked by `{net}`"));
            }
        }
        Ok(())
    }

    /// The hosts to replace, for Chrome's `--host-resolver-rules`.
    pub fn resolver_rules(&self) -> String {
        let mapped = self.hosts.iter();
        let mapped = mapped.map(|(host, address)| format!("MAP {host} {address}"));
        mapped.collect::<Vec<_>>().join(", ")
    }

    /// Whether some hosts or addresses are off limits.
    pub fn blocks(&self) -> bool {
        !self.block_ips.is_empty() || !self.block_hosts.is_empty()
    }

    /// Whether a proxy may connect to the host of `url`. The proxy looks the name up for
    /// itself, so `hosts` has no part in this.
    // shortcut: a name that this machine and the proxy know by different addresses can
    // get around `block_ips`; `block_hosts` always holds.
    pub(crate) async fn check(&self, url: &url::Url) -> Result<(), String> {
        let (host, port) = host_port(url)?;
        let name = host
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase();
        self.check_name(&name)?;
        if self.block_ips.is_empty() {
            return Ok(());
        }
        let addresses = match name.parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, port)],
            Err(_) => self.lookup(&name, port, &mut Timings::default()).await?,
        };
        self.check_addresses(&addresses)
    }

    /// Connect to the host of `url`, recording how long each part takes.
    pub async fn dial(
        &self,
        url: &url::Url,
        user: u64,
        timings: &mut Timings,
    ) -> Result<(TcpStream, SocketAddr), String> {
        let host = url
            .host()
            .ok_or_else(|| format!("url `{url}` has no host"))?;
        let (_, port) = host_port(url)?;
        // `url` takes hosts of schemes that it does not know, such as `grpc:`, as names.
        let ip = match host {
            url::Host::Domain(name) => name.parse::<Ipv4Addr>().ok(),
            _ => None,
        };
        let host = ip.map_or(host, url::Host::Ipv4);
        let addresses = self.resolve(&host, port, user, timings).await?;
        let start = Instant::now();
        let mut failure = String::new();
        for address in addresses {
            match loadr_core::protocol::connect(address, self.local_ip(user)).await {
                Ok(tcp) => {
                    let _ = tcp.set_nodelay(true);
                    timings.connect_ms = ms_since(start);
                    return Ok((tcp, address));
                }
                Err(e) => failure = format!("connection to {address} failed: {e}"),
            }
        }
        Err(failure)
    }
}

/// Extract `(host, port)` from a URL, failing when either is missing.
pub(crate) fn host_port(url: &url::Url) -> Result<(String, u16), String> {
    let host = url
        .host_str()
        .ok_or_else(|| format!("url `{url}` has no host"))?
        .to_string();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| format!("url `{url}` has no port"))?;
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadr_config::DnsConfig;

    fn network(yaml: &str) -> Network {
        let defaults: HttpDefaults = serde_json::from_str(yaml).expect("settings");
        Network::new(&defaults).expect("network")
    }

    async fn resolve(network: &Network, url: &str) -> Result<Vec<String>, String> {
        let url = url::Url::parse(url).expect("url");
        let host = url.host().expect("host");
        let found = network
            .resolve(&host, 80, 1, &mut Timings::default())
            .await?;
        Ok(found.iter().map(ToString::to_string).collect())
    }

    #[tokio::test]
    async fn hosts_and_blocks() {
        let network = network(
            r#"{ "hosts": { "*.shop.test": "10.0.0.1", "a.shop.test": "10.0.0.2:81",
                            "b.shop.test:80": "::1", "c.shop.test:443": "10.0.0.3" },
                 "block_hosts": ["*.bad.shop.test"], "block_ips": ["10.9.0.0/16", "::2"] }"#,
        );
        for (url, address) in [
            ("http://x.shop.test", "10.0.0.1:80"),
            ("http://A.shop.test", "10.0.0.2:81"),
            ("http://b.shop.test", "[::1]:80"),
            ("http://c.shop.test", "10.0.0.1:80"),
            ("http://bad.shop.test", "10.0.0.1:80"),
            ("http://10.8.0.1", "10.8.0.1:80"),
        ] {
            assert_eq!(resolve(&network, url).await, Ok(vec![address.to_string()]));
        }
        for url in [
            "http://x.bad.shop.test",
            "http://10.9.1.1",
            "http://[::ffff:10.9.1.1]",
            "http://[::2]",
        ] {
            let refused = resolve(&network, url).await.expect_err(url);
            assert!(refused.contains("is blocked by"), "{refused}");
            let url = url::Url::parse(url).expect("url");
            assert!(network.check(&url).await.is_err(), "{url}");
        }
    }

    /// A proxy does not know that the test means another host.
    #[tokio::test]
    async fn a_replaced_host_is_checked_as_the_proxy_sees_it() {
        let network =
            network(r#"{ "hosts": { "10.9.0.1": "10.8.0.1" }, "block_ips": ["10.9.0.0/16"] }"#);
        let url = url::Url::parse("http://10.9.0.1").expect("url");
        assert!(resolve(&network, url.as_str()).await.is_ok());
        assert!(network.check(&url).await.is_err());
    }

    #[test]
    fn hosts_are_only_names_and_addresses() {
        for (host, address) in [
            ("a.test", "10.0.0.1, MAP * 10.0.0.2"),
            ("a b", "::1"),
            ("a", ""),
        ] {
            let defaults = HttpDefaults {
                hosts: [(host.to_string(), address.to_string())].into(),
                ..Default::default()
            };
            assert!(Network::new(&defaults).is_err(), "{host} {address}");
        }
    }

    #[test]
    fn users_take_turns_with_local_addresses() {
        let network = network(r#"{ "local_ips": ["10.0.0.0/30", "10.1.0.7-10.1.0.8", "fd::1"] }"#);
        let ips: Vec<_> = (1..=6)
            .map(|user| network.local_ip(user).expect("ip").to_string())
            .collect();
        let expected = [
            "10.0.0.1", "10.0.0.2", "10.1.0.7", "10.1.0.8", "fd::1", "10.0.0.1",
        ];
        assert_eq!(ips, expected);
        assert_eq!(LocalIps::parse("10.0.0.2-10.0.0.1"), None);
        assert_eq!(Network::default().local_ip(1), None);
        let all = LocalIps::parse("::/0").expect("all");
        assert_eq!(all.count, u128::MAX);
    }

    #[tokio::test]
    async fn dns_answers_are_kept_and_shared_out() {
        let defaults = HttpDefaults {
            dns: Some(DnsConfig {
                ttl: Some("inf".to_string()),
                select: DnsSelect::RoundRobin,
                policy: DnsPolicy::OnlyIpv4,
            }),
            ..Default::default()
        };
        let network = Network::new(&defaults).expect("network");
        let dns = network.dns.as_ref().expect("dns");
        let addresses = ["10.0.0.1", "10.0.0.2"].map(|ip| ip.parse().expect("ip"));
        let answer = Answer {
            at: Instant::now(),
            addresses: addresses.to_vec(),
            turn: 0,
        };
        dns.known
            .lock()
            .expect("lock")
            .insert("many.test".to_string(), answer);
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.extend(resolve(&network, "http://many.test").await.expect("known"));
        }
        assert_eq!(seen, ["10.0.0.1:80", "10.0.0.2:80", "10.0.0.1:80"]);
    }

    #[test]
    fn wrong_settings_are_refused() {
        for wrong in [
            r#"{ "block_hosts": ["a.*.test"] }"#,
            r#"{ "block_ips": ["10.0.0.0/99"] }"#,
            r#"{ "local_ips": ["here"] }"#,
            r#"{ "dns": { "ttl": "soon" } }"#,
        ] {
            let defaults: HttpDefaults = serde_json::from_str(wrong).expect("settings");
            assert!(Network::new(&defaults).is_err(), "{wrong}");
        }
    }
}
