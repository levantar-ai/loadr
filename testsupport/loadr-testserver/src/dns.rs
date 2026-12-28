use std::net::{Ipv4Addr, SocketAddr};

use hickory_proto::op::{Message, MessageType, ResponseCode};
use hickory_proto::rr::{rdata, RData, Record, RecordType};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, UdpSocket};

use crate::error::TestServerError;

/// DNS server on UDP and TCP. Knows `example.test` (A, MX) and `big.test`, whose
/// answer only fits over TCP; a query for `silent.test` gets no answer.
pub struct DnsTestServer {
    /// Bound address (always `127.0.0.1` with an ephemeral port).
    pub addr: SocketAddr,
    tasks: [tokio::task::JoinHandle<()>; 2],
}

fn answer(query: &[u8], tcp: bool) -> Option<Vec<u8>> {
    let mut message = Message::from_vec(query).ok()?;
    let question = message.queries.first()?.clone();
    let name = question.name().clone();
    message.metadata.message_type = MessageType::Response;
    message.metadata.recursion_available = true;
    message.edns = None;
    let mut add = |data| {
        message.add_answer(Record::from_rdata(name.clone(), 300, data));
    };
    let text = name.to_ascii().to_ascii_lowercase();
    match (text.trim_end_matches('.'), question.query_type()) {
        ("silent.test", _) => return None,
        ("example.test", RecordType::A) => add(RData::A(rdata::A(Ipv4Addr::new(192, 0, 2, 1)))),
        ("example.test", RecordType::MX) => {
            add(RData::MX(rdata::MX::new(
                10,
                "mail.example.test.".parse().ok()?,
            )));
        }
        ("big.test", _) if !tcp => message.metadata.truncation = true,
        ("big.test", _) => {
            (0..200).for_each(|n| add(RData::A(rdata::A(Ipv4Addr::new(10, 0, 0, n)))))
        }
        _ => message.metadata.response_code = ResponseCode::NXDomain,
    }
    message.to_vec().ok()
}

impl DnsTestServer {
    /// Spawns the server on `127.0.0.1` with an ephemeral port.
    pub async fn spawn() -> Result<Self, TestServerError> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let addr = tcp.local_addr()?;
        let udp = UdpSocket::bind(addr).await?;
        let over_udp = async move {
            let mut buffer = [0; 4096];
            while let Ok((n, peer)) = udp.recv_from(&mut buffer).await {
                if let Some(reply) = answer(&buffer[..n], false) {
                    let _ = udp.send_to(&reply, peer).await;
                }
            }
        };
        let over_tcp = async move {
            while let Ok((mut stream, _)) = tcp.accept().await {
                let Ok(length) = stream.read_u16().await else {
                    continue;
                };
                let mut query = vec![0; length.into()];
                if stream.read_exact(&mut query).await.is_ok() {
                    if let Some(reply) = answer(&query, true) {
                        let _ = stream.write_u16(reply.len() as u16).await;
                        let _ = stream.write_all(&reply).await;
                    }
                }
            }
        };
        Ok(Self {
            addr,
            tasks: [tokio::spawn(over_udp), tokio::spawn(over_tcp)],
        })
    }
}

impl Drop for DnsTestServer {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|task| task.abort());
    }
}
