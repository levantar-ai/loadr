//! Compressed WebSocket messages (RFC 7692), which `tungstenite` does not have: this
//! sits between it and the network, and translates the frames in both directions.

use std::io;
use std::sync::OnceLock;

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite,
    AsyncWriteExt as _, BufReader,
};

use crate::net::IoStream;

/// The value of `Sec-WebSocket-Extensions`. Each message is compressed on its own, so
/// that a connection does not need memory for the previous ones.
pub(crate) const OFFER: &str =
    "permessage-deflate; server_no_context_takeover; client_no_context_takeover";

/// `tungstenite` has the same limit for a message, and a lower one for a frame.
const MOST: usize = 64 << 20;
const FRAME: usize = 1 << 20;
/// What a compressed message ends with, which is not sent.
const TAIL: [u8; 4] = [0, 0, 0xff, 0xff];

const LAST: u8 = 0x80;
const COMPRESSED: u8 = 0x40;
const KIND: u8 = 0x0f;

/// What the server has agreed to.
#[derive(Clone, Copy)]
enum Agreed {
    Nothing,
    /// Whether its messages build on the ones before.
    Deflate {
        together: bool,
    },
}

/// A connection for `tungstenite`, that has yet to do the handshake.
pub(crate) fn wrap(network: Box<dyn IoStream>) -> Box<dyn IoStream> {
    let (theirs, ours) = tokio::io::duplex(64 << 10);
    tokio::spawn(async move {
        let agreed = OnceLock::new();
        let (from_server, to_server) = tokio::io::split(network);
        let (from_client, to_client) = tokio::io::split(ours);
        // Either side's end is the end of both.
        let ended = tokio::select! {
            ended = receive(BufReader::new(from_server), to_client, &agreed) => ended,
            ended = send(BufReader::new(from_client), to_server, &agreed) => ended,
        };
        if let Err(e) = ended {
            tracing::debug!(error = %e, "compressed websocket ended");
        }
    });
    Box::new(theirs)
}

struct Head {
    first: u8,
    length: usize,
    mask: Option<[u8; 4]>,
}

impl Head {
    async fn read(from: &mut (impl AsyncRead + Unpin)) -> io::Result<Head> {
        let [first, second] = from.read_u16().await?.to_be_bytes();
        let length = match second & 0x7f {
            126 => from.read_u16().await?.into(),
            127 => from.read_u64().await?,
            length => length.into(),
        };
        let mask = match second & 0x80 {
            0 => None,
            _ => Some(from.read_u32().await?.to_be_bytes()),
        };
        let length = usize::try_from(length)
            .ok()
            .filter(|length| *length <= MOST);
        Ok(Head {
            first,
            length: length.ok_or_else(|| io::Error::other("the frame is too large"))?,
            mask,
        })
    }

    async fn write(&self, to: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        let mut bytes = vec![self.first];
        let masked = if self.mask.is_some() { 0x80 } else { 0 };
        match self.length {
            0..126 => bytes.push(masked | self.length as u8),
            126..=0xffff => {
                bytes.push(masked | 126);
                bytes.extend((self.length as u16).to_be_bytes());
            }
            _ => {
                bytes.push(masked | 127);
                bytes.extend((self.length as u64).to_be_bytes());
            }
        }
        bytes.extend(self.mask.iter().flatten());
        to.write_all(&bytes).await
    }

    async fn body(&self, from: &mut (impl AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
        let mut body = vec![0; self.length];
        from.read_exact(&mut body).await?;
        if let Some(mask) = self.mask {
            apply(mask, &mut body);
        }
        Ok(body)
    }
}

fn apply(mask: [u8; 4], body: &mut [u8]) {
    let mask = mask.iter().cycle();
    body.iter_mut().zip(mask).for_each(|(byte, m)| *byte ^= m);
}

/// Pass on the request or answer that a connection starts with.
async fn handshake(
    from: &mut (impl AsyncBufRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    see: impl FnOnce(&str),
) -> io::Result<()> {
    let mut head = Vec::new();
    let mut limited = from.take(64 << 10);
    while !head.ends_with(b"\r\n\r\n") {
        if limited.read_until(b'\n', &mut head).await? == 0 {
            break;
        }
    }
    see(&String::from_utf8_lossy(&head).to_ascii_lowercase());
    to.write_all(&head).await?;
    to.flush().await
}

async fn receive(
    mut from: impl AsyncBufRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    agreed: &OnceLock<Agreed>,
) -> io::Result<()> {
    let see = |head: &str| {
        let answer = head
            .lines()
            .filter(|line| line.starts_with("sec-websocket-extensions:"));
        let deflate = answer
            .into_iter()
            .find(|line| line.contains("permessage-deflate"));
        let _ = agreed.set(match deflate {
            Some(line) => Agreed::Deflate {
                together: !line.contains("server_no_context_takeover"),
            },
            None => Agreed::Nothing,
        });
    };
    handshake(&mut from, &mut to, see).await?;
    let Some(Agreed::Deflate { together }) = agreed.get().copied() else {
        tokio::io::copy_buf(&mut from, &mut to).await?;
        return Ok(());
    };

    let mut state = Decompress::new(false);
    // The kind of the message that is on its way, and its parts.
    let mut message: Option<(u8, Vec<u8>)> = None;
    loop {
        let head = Head::read(&mut from).await?;
        let kind = head.first & KIND;
        let part = kind == 0 && message.is_some();
        // Pings and the like can come between the parts of a message.
        if !part && head.first & COMPRESSED == 0 {
            head.write(&mut to).await?;
            let mut body = (&mut from).take(head.length as u64);
            tokio::io::copy_buf(&mut body, &mut to).await?;
        } else {
            let (_, parts) = message.get_or_insert((kind, Vec::new()));
            parts.extend(head.body(&mut from).await?);
            if parts.len() > MOST {
                return Err(io::Error::other("the message is too large"));
            }
            if head.first & LAST == 0 {
                continue;
            }
            let (mut kind, mut parts) = message.take().unwrap_or_default();
            parts.extend(TAIL);
            let whole = inflate(&mut state, &parts)?;
            if !together {
                state.reset(false);
            }
            let mut rest = whole.as_slice();
            loop {
                let (frame, more) = rest.split_at(rest.len().min(FRAME));
                let head = Head {
                    first: kind | if more.is_empty() { LAST } else { 0 },
                    length: frame.len(),
                    mask: None,
                };
                head.write(&mut to).await?;
                to.write_all(frame).await?;
                (kind, rest) = (0, more);
                if rest.is_empty() {
                    break;
                }
            }
        }
        to.flush().await?;
    }
}

async fn send(
    mut from: impl AsyncBufRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    agreed: &OnceLock<Agreed>,
) -> io::Result<()> {
    handshake(&mut from, &mut to, |_| ()).await?;
    let mut state = Compress::new(Compression::fast(), false);
    loop {
        // There are no frames before the server's answer.
        if from.fill_buf().await?.is_empty() {
            return to.shutdown().await;
        }
        let mut head = Head::read(&mut from).await?;
        let mut body = head.body(&mut from).await?;
        let whole = head.first & LAST != 0 && matches!(head.first & KIND, 1 | 2);
        if whole && matches!(agreed.get(), Some(Agreed::Deflate { .. })) {
            body = deflate(&mut state, &body)?;
            head.first |= COMPRESSED;
            head.length = body.len();
        }
        if let Some(mask) = head.mask {
            apply(mask, &mut body);
        }
        head.write(&mut to).await?;
        to.write_all(&body).await?;
        to.flush().await?;
    }
}

fn deflate(state: &mut Compress, data: &[u8]) -> io::Result<Vec<u8>> {
    state.reset();
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    loop {
        let rest = &data[state.total_in() as usize..];
        state.compress_vec(rest, &mut out, FlushCompress::Sync)?;
        // With room to spare, there is nothing left to write.
        if out.len() < out.capacity() {
            break;
        }
        out.reserve(out.len());
    }
    if !out.ends_with(&TAIL) {
        return Err(io::Error::other("the message could not be compressed"));
    }
    out.truncate(out.len() - TAIL.len());
    Ok(out)
}

fn inflate(state: &mut Decompress, data: &[u8]) -> io::Result<Vec<u8>> {
    let start = state.total_in();
    let mut out = Vec::with_capacity(data.len() * 3 + 64);
    loop {
        let rest = &data[(state.total_in() - start) as usize..];
        let before = (rest.len(), out.len());
        let status = state.decompress_vec(rest, &mut out, FlushDecompress::Sync)?;
        if status == Status::StreamEnd {
            state.reset(false);
            return Ok(out);
        }
        if out.len() > MOST {
            return Err(io::Error::other("the message is too large"));
        }
        if out.len() == out.capacity() {
            out.reserve(out.len());
            continue;
        }
        let left = data.len() - (state.total_in() - start) as usize;
        if left == 0 {
            return Ok(out);
        }
        if (left, out.len()) == before {
            return Err(io::Error::other("the message is damaged"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The examples of RFC 7692, section 7.2.3.
    #[test]
    fn messages_of_the_standard() {
        let mut state = Decompress::new(false);
        let mut read = |bytes: &[u8]| {
            let whole = inflate(&mut state, &[bytes, &TAIL].concat()).expect("inflate");
            String::from_utf8(whole).expect("text")
        };
        assert_eq!(read(&[0xf2, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00]), "Hello");
        // This one builds on the one before.
        assert_eq!(read(&[0xf2, 0x00, 0x11, 0x00, 0x00]), "Hello");
        // One that is not compressed, and one that ends the stream.
        let plain = [
            0x00, 0x05, 0x00, 0xfa, 0xff, 0x48, 0x65, 0x6c, 0x6c, 0x6f, 0x00,
        ];
        assert_eq!(read(&plain), "Hello");
        assert_eq!(
            read(&[0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00, 0x00]),
            "Hello"
        );
        assert!(inflate(&mut Decompress::new(false), &[0xff; 9]).is_err());
    }

    /// Against a server that sends every frame back as it came, in two parts.
    #[tokio::test]
    async fn a_whole_connection() {
        use futures::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message;

        let (client, server) = tokio::io::duplex(1 << 20);
        let server = tokio::spawn(async move {
            let (from, mut to) = tokio::io::split(server);
            let mut from = BufReader::new(from);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                from.read_line(&mut request).await.expect("request");
            }
            let key = request
                .lines()
                .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "));
            let key = tokio_tungstenite::tungstenite::handshake::derive_accept_key(
                key.expect("key").as_bytes(),
            );
            let answer = format!(
                "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
                 Sec-WebSocket-Accept: {key}\r\nSec-WebSocket-Extensions: {OFFER}\r\n\r\n"
            );
            to.write_all(answer.as_bytes()).await.expect("answer");
            let mut seen = Vec::new();
            while let Ok(head) = Head::read(&mut from).await {
                let body = head.body(&mut from).await.expect("body");
                seen.push((head.first, body.len()));
                let data = head.first & COMPRESSED != 0;
                let (one, two) = body.split_at(if data { body.len() / 2 } else { body.len() });
                let frame = |first, body: &[u8]| Head {
                    first,
                    length: body.len(),
                    mask: None,
                };
                let first = if data { head.first & !LAST } else { head.first };
                frame(first, one).write(&mut to).await.expect("head");
                to.write_all(one).await.expect("body");
                if data {
                    // A ping in the middle of a message.
                    frame(LAST | 9, b"").write(&mut to).await.expect("ping");
                    frame(LAST, two).write(&mut to).await.expect("head");
                    to.write_all(two).await.expect("body");
                }
            }
            seen
        });
        let (mut socket, _) =
            tokio_tungstenite::client_async("ws://a.test/", wrap(Box::new(client)))
                .await
                .expect("handshake");
        let long = "all the same ".repeat(300_000);
        for text in ["hello", "", long.as_str()] {
            socket.send(Message::text(text)).await.expect("send");
            let answer = loop {
                match socket.next().await.expect("answer").expect("message") {
                    Message::Ping(_) | Message::Pong(_) => {}
                    message => break message.into_text().expect("text"),
                }
            };
            assert!(answer.as_str() == text, "{} bytes", text.len());
        }
        drop(socket);
        let seen = server.await.expect("server");
        let texts: Vec<_> = seen.iter().filter(|(first, _)| first & KIND == 1).collect();
        assert!(texts.len() == 3 && texts.iter().all(|(first, _)| first & COMPRESSED != 0));
        assert!(texts[2].1 < long.len() / 50, "{texts:?}");
    }

    #[test]
    fn messages_of_all_sizes() {
        let mut compress = Compress::new(Compression::fast(), false);
        let mut state = Decompress::new(false);
        let noise: Vec<u8> = (0..200_000).map(|_| rand::random()).collect();
        let sizes = (0..300).chain([4096, 65_535, 65_536, 200_000]);
        for data in sizes.flat_map(|size| [vec![b'x'; size], noise[..size].to_vec()]) {
            let mut small = deflate(&mut compress, &data).expect("deflate");
            small.extend(TAIL);
            assert!(
                inflate(&mut state, &small).expect("inflate") == data,
                "{}",
                data.len()
            );
            state.reset(false);
        }
        // Little that turns into very much.
        let bomb = deflate(&mut compress, &vec![0; MOST + (MOST / 4)]).expect("deflate");
        let refused = inflate(&mut state, &[bomb, TAIL.to_vec()].concat());
        assert!(refused.is_err_and(|e| e.to_string().contains("too large")));
    }
}
