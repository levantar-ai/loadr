//! Chrome's way to the network in a test that blocks hosts or addresses: a SOCKS5
//! server on this machine (RFC 1928) that makes each connection by the test's rules.
//! Checking requests one by one would miss new windows, redirects and WebSockets.

use std::net::Ipv6Addr;
use std::sync::Arc;

use loadr_protocols::Network;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use url::Url;

/// Its port, and what keeps it going.
pub(crate) async fn start(network: Arc<Network>) -> std::io::Result<(u16, JoinSet<()>)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let mut server = JoinSet::new();
    server.spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let Ok((tcp, _)) = accepted else { continue };
                    let network = network.clone();
                    connections.spawn(async move {
                        let _ = serve(tcp, &network).await;
                    });
                }
                Some(_) = connections.join_next() => {}
            }
        }
    });
    Ok((port, server))
}

async fn serve(mut chrome: TcpStream, network: &Network) -> std::io::Result<()> {
    chrome.set_nodelay(true)?;
    let [5, methods] = chrome.read_u16().await?.to_be_bytes() else {
        return Ok(());
    };
    chrome.read_exact(&mut vec![0; methods.into()]).await?;
    chrome.write_all(&[5, 0]).await?;

    let mut request = [0; 4];
    chrome.read_exact(&mut request).await?;
    let host = match request {
        [5, 1, _, 1] => std::net::Ipv4Addr::from(chrome.read_u32().await?).to_string(),
        [5, 1, _, 3] => {
            let mut name = vec![0; chrome.read_u8().await?.into()];
            chrome.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).into_owned()
        }
        [5, 1, _, 4] => format!("[{}]", Ipv6Addr::from(chrome.read_u128().await?)),
        _ => return Ok(()),
    };
    let port = chrome.read_u16().await?;
    let answer = |code: u8| [5, code, 0, 1, 0, 0, 0, 0, 0, 0];

    let connected = match Url::parse(&format!("http://{host}:{port}")) {
        Ok(url) => network.dial(&url, 1, &mut Default::default()).await,
        Err(e) => Err(e.to_string()),
    };
    match connected {
        Ok((mut site, _)) => {
            chrome.write_all(&answer(0)).await?;
            tokio::io::copy_bidirectional(&mut chrome, &mut site).await?;
        }
        Err(reason) => {
            tracing::warn!("a page cannot reach {host}:{port}: {reason}");
            // Not allowed by the rules, or the host is unreachable.
            let code = if reason.contains("is blocked by") {
                2
            } else {
                4
            };
            chrome.write_all(&answer(code)).await?;
        }
    }
    Ok(())
}
