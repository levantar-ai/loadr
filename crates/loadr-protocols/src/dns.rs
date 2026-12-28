//! DNS lookups: `dns://server[:port]/name?type=A` (RFC 4501). The status is the
//! server's response code, the body its answers as JSON.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Instant;

use async_trait::async_trait;
use hickory_proto::op::{Edns, Message, MessageType, Query};
use hickory_proto::rr::{Name, RecordType};
use loadr_config::HttpDefaults;
use loadr_core::error::ProtocolError;
use loadr_core::protocol::{PreparedRequest, ProtocolHandler, ProtocolResponse, Timings};
use loadr_core::vu::VuContext;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UdpSocket;
use url::Url;

use crate::net::{ms_since, Network};

/// Answers over UDP can have this size, which passes nearly all networks unsplit.
const MAX_UDP: u16 = 1232;

pub struct DnsHandler(Network);

struct Lookup {
    server: Url,
    query: Query,
    tcp: bool,
}

fn parse(raw: &str) -> Result<Lookup, String> {
    let mut server = Url::parse(raw).map_err(|e| format!("invalid url `{raw}`: {e}"))?;
    if server.scheme() != "dns" || server.host_str().is_none_or(str::is_empty) {
        return Err(format!("`{raw}` must be dns://server/name?type=A"));
    }
    if server.port().is_none() {
        let _ = server.set_port(Some(53));
    }
    let name = percent_encoding::percent_decode_str(server.path().trim_start_matches('/'))
        .decode_utf8_lossy()
        .into_owned();
    if name.is_empty() {
        return Err(format!(
            "`{raw}` names nothing to look up: dns://server/name"
        ));
    }
    let mut kind = RecordType::A;
    let mut tcp = false;
    for (key, value) in server.query_pairs() {
        match &*key.to_ascii_lowercase() {
            "type" => {
                kind = value
                    .to_ascii_uppercase()
                    .parse()
                    .map_err(|_| format!("there is no DNS record type `{value}`"))?;
            }
            "tcp" => tcp = matches!(&*value, "1" | "true"),
            other => {
                return Err(format!(
                    "dns: there is no option `{other}`, only type and tcp"
                ))
            }
        }
    }
    let mut name =
        Name::from_utf8(&name).map_err(|e| format!("`{name}` is not a DNS name: {e}"))?;
    name.set_fqdn(true);
    Ok(Lookup {
        server,
        query: Query::query(name, kind),
        tcp,
    })
}

/// The answer to `query`; `None` for anything else that arrives, such as a late one.
fn read(reply: &[u8], id: u16, query: &Query) -> Option<Message> {
    let message = Message::from_vec(reply).ok()?;
    let ours = message.metadata.id == id
        && message.metadata.message_type == MessageType::Response
        && message.queries.first().is_none_or(|q| q == query);
    ours.then_some(message)
}

impl DnsHandler {
    pub fn new(defaults: &HttpDefaults) -> Result<Self, ProtocolError> {
        Ok(DnsHandler(Network::new(defaults)?))
    }

    async fn run(&self, lookup: &Lookup, user: u64) -> Result<ProtocolResponse, String> {
        let mut message = Message::query();
        message.add_query(lookup.query.clone());
        message.metadata.recursion_desired = true;
        let mut edns = Edns::new();
        edns.set_max_payload(MAX_UDP);
        message.set_edns(edns);
        let id = message.metadata.id;
        let question = message.to_vec().map_err(|e| e.to_string())?;

        let mut response = ProtocolResponse {
            protocol_version: "dns".to_string(),
            url: lookup.server.to_string(),
            ..Default::default()
        };
        let mut answer = None;
        if !lookup.tcp {
            let reply = self.over_udp(lookup, &question, id, user, &mut response);
            // An answer that was cut off is there in full over TCP.
            answer = Some(reply.await?).filter(|reply| !reply.metadata.truncation);
        }
        let answer = match answer {
            Some(answer) => answer,
            None => {
                self.over_tcp(lookup, &question, id, user, &mut response)
                    .await?
            }
        };

        let code = answer.metadata.response_code;
        response.status = u16::from(code).into();
        response.status_text = match response.status {
            0 => "NOERROR".to_string(),
            1 => "FORMERR".to_string(),
            2 => "SERVFAIL".to_string(),
            3 => "NXDOMAIN".to_string(),
            4 => "NOTIMP".to_string(),
            5 => "REFUSED".to_string(),
            _ => code.to_string(),
        };
        let records: Vec<_> = answer
            .answers
            .iter()
            .map(|record| {
                serde_json::json!({
                    "name": record.name.to_string(),
                    "type": record.record_type().to_string(),
                    "ttl": record.ttl,
                    "value": record.data.to_string(),
                })
            })
            .collect();
        response.extras = serde_json::json!({
            "answers": records.len(),
            "authoritative": answer.metadata.authoritative,
        });
        response.body = serde_json::Value::from(records).to_string().into();
        let t = &mut response.timings;
        t.duration_ms = t.sending_ms + t.waiting_ms + t.receiving_ms;
        Ok(response)
    }

    async fn over_udp(
        &self,
        lookup: &Lookup,
        question: &[u8],
        id: u16,
        user: u64,
        response: &mut ProtocolResponse,
    ) -> Result<Message, String> {
        let host = lookup.server.host().ok_or("no DNS server")?;
        let port = lookup.server.port().unwrap_or(53);
        let timings = &mut response.timings;
        let addresses = self.0.resolve(&host, port, user, timings).await?;
        let server = *addresses.first().ok_or("no address")?;
        timings.blocked_ms = timings.dns_ms;
        let any: IpAddr = match server.is_ipv4() {
            true => Ipv4Addr::UNSPECIFIED.into(),
            false => Ipv6Addr::UNSPECIFIED.into(),
        };
        let from = SocketAddr::new(self.0.local_ip(user).unwrap_or(any), 0);
        let socket = UdpSocket::bind(from).await;
        let socket = socket.map_err(|e| format!("udp bind failed: {e}"))?;
        // Only the server's own packets arrive on a connected socket.
        let failed = |e: std::io::Error| format!("DNS server {server}: {e}");
        socket.connect(server).await.map_err(failed)?;
        let start = Instant::now();
        socket.send(question).await.map_err(failed)?;
        timings.sending_ms = ms_since(start);
        response.bytes_sent += question.len() as u64;
        let start = Instant::now();
        let mut buffer = vec![0; usize::from(u16::MAX)];
        loop {
            let n = socket.recv(&mut buffer).await.map_err(failed)?;
            response.bytes_received += n as u64;
            if let Some(answer) = read(&buffer[..n], id, &lookup.query) {
                response.timings.waiting_ms = ms_since(start);
                return Ok(answer);
            }
        }
    }

    async fn over_tcp(
        &self,
        lookup: &Lookup,
        question: &[u8],
        id: u16,
        user: u64,
        response: &mut ProtocolResponse,
    ) -> Result<Message, String> {
        // What UDP took is part of the answer's time.
        let before = response.timings.waiting_ms;
        let (mut stream, server) = self
            .0
            .dial(&lookup.server, user, &mut response.timings)
            .await?;
        response.timings.blocked_ms = response.timings.dns_ms + response.timings.connect_ms;
        let failed = |e: std::io::Error| format!("DNS server {server}: {e}");
        let start = Instant::now();
        let length = question.len() as u16;
        let packet = [&length.to_be_bytes(), question].concat();
        stream.write_all(&packet).await.map_err(failed)?;
        response.timings.sending_ms += ms_since(start);
        let start = Instant::now();
        let length = stream.read_u16().await.map_err(failed)?;
        response.timings.waiting_ms = before + ms_since(start);
        let start = Instant::now();
        let mut reply = vec![0; length.into()];
        stream.read_exact(&mut reply).await.map_err(failed)?;
        response.timings.receiving_ms = ms_since(start);
        response.bytes_sent += packet.len() as u64;
        response.bytes_received += reply.len() as u64 + 2;
        read(&reply, id, &lookup.query)
            .ok_or_else(|| format!("DNS server {server}: the answer is not valid"))
    }
}

#[async_trait]
impl ProtocolHandler for DnsHandler {
    fn name(&self) -> &str {
        "dns"
    }

    async fn execute(
        &self,
        ctx: &mut VuContext,
        request: &PreparedRequest,
    ) -> Result<ProtocolResponse, ProtocolError> {
        let start = Instant::now();
        let run = tokio::time::timeout(request.timeout, async {
            self.run(&parse(&request.url)?, ctx.vu_id).await
        });
        let mut response = match run.await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => ProtocolResponse {
                error: Some(error),
                url: request.url.clone(),
                timings: Timings {
                    duration_ms: ms_since(start),
                    ..Default::default()
                },
                ..Default::default()
            },
            Err(_) => crate::http::timeout_response(request, start),
        };
        response.protocol_version = "dns".to_string();
        if response.error.is_some() {
            // 0 is what a server says when all is well.
            response.status = -1;
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_say_what_to_look_up() {
        let lookup = parse("dns://1.1.1.1/example.com?type=mx").expect("valid");
        assert_eq!(lookup.server.port(), Some(53));
        assert_eq!(lookup.query.query_type(), RecordType::MX);
        assert_eq!(lookup.query.name().to_string(), "example.com.");
        assert!(parse("dns://[::1]:5353/x?tcp=1").expect("valid").tcp);
        for (wrong, why) in [
            ("dns:///example.com", "must be"),
            ("dns://1.1.1.1", "names nothing"),
            ("dns://1.1.1.1/x?type=NOPE", "record type `NOPE`"),
            ("dns://1.1.1.1/x?typ=A", "option `typ`"),
            ("tcp://1.1.1.1/x", "must be"),
        ] {
            let error = parse(wrong).err().unwrap_or_default();
            assert!(error.contains(why), "{wrong}: {error}");
        }
    }

    #[test]
    fn answers_to_other_questions_are_ignored() {
        use hickory_proto::op::OpCode;
        let query = |name: &str| Query::query(name.parse().expect("name"), RecordType::A);
        let mut message = Message::new(7, MessageType::Response, OpCode::Query);
        message.add_query(query("a.test."));
        let reply = message.to_vec().expect("bytes");
        assert!(read(&reply, 7, &query("a.test.")).is_some());
        assert!(read(&reply, 8, &query("a.test.")).is_none());
        assert!(read(&reply, 7, &query("b.test.")).is_none());
        assert!(read(b"junk", 7, &query("a.test.")).is_none());
    }
}
