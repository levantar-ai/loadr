//! ICMP echo: `ping://host`. The duration is the time until the reply.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use loadr_config::HttpDefaults;
use loadr_core::error::ProtocolError;
use loadr_core::protocol::{PreparedRequest, ProtocolHandler, ProtocolResponse, Timings};
use loadr_core::vu::VuContext;
use url::Url;

use crate::net::{ms_since, Network};

/// As much as other tools send. Its first half tells our replies from others'.
const PAYLOAD: usize = 32;

pub struct PingHandler(Network);

fn parse(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|e| format!("invalid url `{raw}`: {e}"))?;
    let bare = matches!(url.path(), "" | "/") && url.query().is_none() && url.port().is_none();
    match url.host_str() {
        Some(host) if url.scheme() == "ping" && !host.is_empty() && bare => Ok(url),
        _ => Err(format!("`{raw}` must be ping://host")),
    }
}

impl PingHandler {
    pub fn new(defaults: &HttpDefaults) -> Result<Self, ProtocolError> {
        Ok(PingHandler(Network::new(defaults)?))
    }

    async fn run(
        &self,
        url: &Url,
        timeout: Duration,
        user: u64,
        timings: &mut Timings,
    ) -> Result<IpAddr, String> {
        let host = url.host().ok_or("no host")?;
        let addresses = self.0.resolve(&host, 0, user, timings).await?;
        let to = addresses.first().ok_or("no address")?.ip();
        timings.blocked_ms = timings.dns_ms;
        let start = Instant::now();
        let payload: [u8; PAYLOAD] = rand::random();
        os::echo(to, self.0.local_ip(user), payload, timeout).await?;
        timings.waiting_ms = ms_since(start);
        timings.duration_ms = timings.waiting_ms;
        Ok(to)
    }
}

#[async_trait]
impl ProtocolHandler for PingHandler {
    fn name(&self) -> &str {
        "ping"
    }

    async fn execute(
        &self,
        ctx: &mut VuContext,
        request: &PreparedRequest,
    ) -> Result<ProtocolResponse, ProtocolError> {
        let url = parse(&request.url).map_err(ProtocolError::InvalidRequest)?;
        let start = Instant::now();
        let mut timings = Timings::default();
        let run = self.run(&url, request.timeout, ctx.vu_id, &mut timings);
        let result = tokio::time::timeout(request.timeout, run).await;
        let mut response = match result {
            Ok(Ok(address)) => ProtocolResponse {
                bytes_sent: 8 + PAYLOAD as u64,
                bytes_received: 8 + PAYLOAD as u64,
                extras: serde_json::json!({ "address": address }),
                ..Default::default()
            },
            Ok(Err(error)) => {
                timings.duration_ms = ms_since(start);
                ProtocolResponse {
                    error: Some(error),
                    ..Default::default()
                }
            }
            Err(_) => {
                timings.duration_ms = ms_since(start);
                crate::http::timeout_response(request, start)
            }
        };
        response.timings = timings;
        response.url = request.url.clone();
        response.protocol_version = "ping".to_string();
        Ok(response)
    }
}

/// Unprivileged ICMP sockets.
#[cfg(unix)]
mod os {
    use super::*;
    use socket2::{Domain, Protocol, SockAddr, Socket, Type};
    use std::net::SocketAddr;

    const REQUEST_V6: u8 = 128;

    fn packet(v4: bool, payload: &[u8]) -> Vec<u8> {
        // Type, code, checksum, identifier and sequence number; Linux sets the
        // identifier itself, and every kernel the checksum of version 6.
        let mut packet = vec![if v4 { 8 } else { REQUEST_V6 }, 0, 0, 0];
        packet.extend_from_slice(&payload[..2]);
        packet.extend_from_slice(&[0, 1]);
        packet.extend_from_slice(payload);
        if v4 {
            let sum = checksum(&packet);
            packet[2..4].copy_from_slice(&sum.to_be_bytes());
        }
        packet
    }

    fn checksum(packet: &[u8]) -> u16 {
        let words = packet.chunks(2);
        let mut sum: u32 = words
            .map(|w| u32::from(w[0]) << 8 | u32::from(*w.get(1).unwrap_or(&0)))
            .sum();
        while sum > 0xffff {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        !(sum as u16)
    }

    /// Whether `packet` is the reply to the request with `payload`.
    fn replies(mut packet: &[u8], v4: bool, payload: &[u8]) -> bool {
        // macOS leaves the IP header in front.
        if v4 && packet.first().is_some_and(|byte| byte >> 4 == 4) {
            let header = usize::from(packet[0] & 0xf) * 4;
            packet = packet.get(header..).unwrap_or_default();
        }
        let reply = if v4 { 0 } else { 129 };
        packet.first() == Some(&reply) && packet.get(8..) == Some(payload)
    }

    pub async fn echo(
        to: IpAddr,
        from: Option<IpAddr>,
        payload: [u8; PAYLOAD],
        _timeout: Duration,
    ) -> Result<(), String> {
        let v4 = to.is_ipv4();
        let (domain, protocol) = match v4 {
            true => (Domain::IPV4, Protocol::ICMPV4),
            false => (Domain::IPV6, Protocol::ICMPV6),
        };
        let socket = Socket::new(domain, Type::DGRAM, Some(protocol)).map_err(|e| {
            let hint = match e.kind() {
                std::io::ErrorKind::PermissionDenied if cfg!(target_os = "linux") => {
                    "; allow it with: sudo sysctl net.ipv4.ping_group_range=\"0 2147483647\""
                }
                _ => "",
            };
            format!("this machine does not let loadr ping: {e}{hint}")
        })?;
        let failed = |e: std::io::Error| format!("ping {to} failed: {e}");
        if let Some(from) = from {
            socket
                .bind(&SockAddr::from(SocketAddr::new(from, 0)))
                .map_err(failed)?;
        }
        socket.set_nonblocking(true).map_err(failed)?;
        let socket = tokio::net::UdpSocket::from_std(socket.into()).map_err(failed)?;
        let request = packet(v4, &payload);
        socket
            .send_to(&request, SocketAddr::new(to, 0))
            .await
            .map_err(failed)?;
        let mut buffer = [0; 1500];
        loop {
            let n = socket.recv(&mut buffer).await.map_err(failed)?;
            if replies(&buffer[..n], v4, &payload) {
                return Ok(());
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn replies_are_told_apart() {
            let payload = [7; PAYLOAD];
            let mut reply = packet(true, &payload);
            // Summing a packet with its checksum gives zero.
            assert_eq!(checksum(&reply), 0);
            assert!(!replies(&reply, true, &payload), "our own request");
            reply[0] = 0;
            assert!(replies(&reply, true, &payload));
            assert!(!replies(&reply, true, &[8; PAYLOAD]), "somebody else's");
            let mut with_header = vec![0x45; 20];
            with_header.extend_from_slice(&reply);
            assert!(replies(&with_header, true, &payload));
            assert!(!replies(&[0x4f], true, &payload), "cut off");
        }
    }
}

/// The system's own echo calls, as sockets for it are for administrators only.
#[cfg(windows)]
mod os {
    use super::*;
    use windows_sys::Win32::Foundation::{GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        Icmp6CreateFile, Icmp6SendEcho2, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho2Ex,
        ICMPV6_ECHO_REPLY_LH, ICMP_ECHO_REPLY,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET6, SOCKADDR_IN6};

    fn v6(address: std::net::Ipv6Addr) -> SOCKADDR_IN6 {
        // SAFETY: a plain C structure, for which zeros are valid.
        let mut socket: SOCKADDR_IN6 = unsafe { std::mem::zeroed() };
        socket.sin6_family = AF_INET6;
        socket.sin6_addr.u.Byte = address.octets();
        socket
    }

    pub async fn echo(
        to: IpAddr,
        from: Option<IpAddr>,
        payload: [u8; PAYLOAD],
        timeout: Duration,
    ) -> Result<(), String> {
        let wait = timeout.as_millis().clamp(1, u32::MAX.into()) as u32;
        let call = move || send(to, from, &payload, wait);
        let sent = tokio::task::spawn_blocking(call).await;
        sent.map_err(|e| e.to_string())?
    }

    fn send(to: IpAddr, from: Option<IpAddr>, payload: &[u8], wait: u32) -> Result<(), String> {
        // Room for one reply with the payload, an error message and a status block, and
        // aligned for them.
        let mut buffer = [0u64; 64];
        let size = std::mem::size_of_val(&buffer) as u32;
        let (data, length) = (payload.as_ptr().cast(), payload.len() as u16);
        let reply = buffer.as_mut_ptr().cast();
        // SAFETY: every pointer is valid for the whole call, which returns only when the
        // reply is there or the time is over, and `size` is the size of the buffer.
        let (replies, status) = unsafe {
            let handle = match to {
                IpAddr::V4(_) => IcmpCreateFile(),
                IpAddr::V6(_) => Icmp6CreateFile(),
            };
            if handle == INVALID_HANDLE_VALUE {
                let e = std::io::Error::last_os_error();
                return Err(format!("this machine does not let loadr ping: {e}"));
            }
            let none = std::ptr::null_mut();
            let (null, options) = (std::ptr::null(), std::ptr::null());
            let replies = match to {
                IpAddr::V4(to) => {
                    let from = match from {
                        Some(IpAddr::V4(from)) => u32::from_ne_bytes(from.octets()),
                        _ => 0,
                    };
                    let to = u32::from_ne_bytes(to.octets());
                    IcmpSendEcho2Ex(
                        handle, none, None, null, from, to, data, length, options, reply, size,
                        wait,
                    )
                }
                IpAddr::V6(to) => {
                    let from = match from {
                        Some(IpAddr::V6(from)) => v6(from),
                        _ => v6(std::net::Ipv6Addr::UNSPECIFIED),
                    };
                    Icmp6SendEcho2(
                        handle,
                        none,
                        None,
                        null,
                        &from,
                        &v6(to),
                        data,
                        length,
                        options,
                        reply,
                        size,
                        wait,
                    )
                }
            };
            let status = match (replies, to) {
                (0, _) => GetLastError(),
                (_, IpAddr::V4(_)) => (*reply.cast::<ICMP_ECHO_REPLY>()).Status,
                (_, IpAddr::V6(_)) => (*reply.cast::<ICMPV6_ECHO_REPLY_LH>()).Status,
            };
            IcmpCloseHandle(handle);
            (replies, status)
        };
        match (replies, status) {
            (1.., 0) => Ok(()),
            (_, 11010) => Err(format!("ping {to} timed out")),
            (_, 11002 | 11003) => Err(format!("ping {to} failed: unreachable")),
            _ => Err(format!("ping {to} failed: error {status}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_hosts_only() {
        for right in ["ping://example.com", "ping://127.0.0.1/", "ping://[::1]"] {
            assert!(parse(right).is_ok(), "{right}");
        }
        for wrong in [
            "ping://",
            "ping://x:80",
            "ping://x/y",
            "ping://x?n=2",
            "tcp://x",
        ] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }

    #[tokio::test]
    async fn this_machine_answers() {
        let echo = os::echo(
            [127, 0, 0, 1].into(),
            None,
            [1; PAYLOAD],
            Duration::from_secs(5),
        );
        tokio::time::timeout(Duration::from_secs(10), echo)
            .await
            .expect("in time")
            .expect("reply");
    }
}
