//! Run the test servers standalone (demos, manual testing):
//!
//!   cargo run -p loadr-testserver --example serve

use loadr_testserver::{GrpcEchoServer, HttpTestServer, WsEchoServer};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let http = HttpTestServer::spawn().await?;
    let https = HttpTestServer::spawn_tls().await?;
    let ws = WsEchoServer::spawn().await?;
    let grpc = GrpcEchoServer::spawn().await?;
    println!("HTTP={}", http.base_url());
    println!("HTTPS={}", https.base_url());
    println!("WS={}", ws.base_url());
    println!("GRPC={}", grpc.base_url());
    println!("endpoints: / /json /xml /html /echo /status/<n> /delay/<ms> /cookies /gzip /redirect/<n> /login /large/<kb> /headers /counter");
    tokio::signal::ctrl_c().await?;
    Ok(())
}
