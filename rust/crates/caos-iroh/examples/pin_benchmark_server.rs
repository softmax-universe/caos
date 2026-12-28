//! Relay-free benchmark fixture: real caos-iroh Server -> local HTTP backend.
//! Prints a bare endpoint ticket on stdout; completed QUIC handshakes are logged
//! by Server::accept on stderr (one `caos-iroh: connected` per connection).
use std::net::SocketAddr;
use std::sync::Arc;

use caos_iroh::{Server, Ticket, ALPN};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, RelayMode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[tokio::main(worker_threads = 2)]
async fn main() {
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Arc::new(Server {
        to: backend.local_addr().unwrap().to_string(),
    });
    tokio::spawn(async move {
        loop {
            let (mut tcp, _) = backend.accept().await.unwrap();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = tcp.read(&mut buf).await.unwrap();
                    assert_ne!(n, 0);
                    head.extend_from_slice(&buf[..n]);
                }
                tcp.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                )
                .await
                .unwrap();
                tcp.shutdown().await.unwrap();
            });
        }
    });
    let endpoint = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind_addr("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .unwrap()
        .bind()
        .await
        .unwrap();
    let bound = *endpoint.bound_sockets().first().unwrap();
    let ticket = Ticket {
        addr: EndpointAddr::new(endpoint.id()).with_ip_addr(bound),
    };
    println!("{}", ticket.to_url().strip_prefix("caos://").unwrap());
    while let Some(incoming) = endpoint.accept().await {
        let server = server.clone();
        tokio::spawn(async move {
            server.accept(incoming).await.unwrap();
        });
    }
}
