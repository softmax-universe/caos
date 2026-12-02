//! Opt-in release benchmark of the actual response reader, excluding transport.
//! A deterministic AsyncRead caps reads at 16 KiB (including split framing).
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;
use tokio::io::{AsyncRead, ReadBuf};

struct Reads<'a>(&'a [u8]);
impl AsyncRead for Reads<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let take = self.0.len().min(out.remaining()).min(16 * 1024);
        out.put_slice(&self.0[..take]);
        self.0 = &self.0[take..];
        Poll::Ready(Ok(()))
    }
}

#[test]
#[ignore = "manual performance measurement; run with --release --ignored --nocapture"]
fn chunked_response_benchmark() {
    let mib: usize = std::env::var("BENCH_MIB")
        .unwrap_or_else(|_| "16".into())
        .parse()
        .unwrap();
    let repetitions: usize = std::env::var("BENCH_REPS")
        .unwrap_or_else(|_| "3".into())
        .parse()
        .unwrap();
    let size = mib * 1024 * 1024;
    let mut wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    let payload = [b'x'; 8192];
    for _ in 0..size / payload.len() {
        wire.extend_from_slice(b"2000\r\n");
        wire.extend_from_slice(&payload);
        wire.extend_from_slice(b"\r\n");
    }
    wire.extend_from_slice(b"0\r\n\r\n");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    for repetition in 0..repetitions {
        let mut reader = Reads(&wire);
        let started = Instant::now();
        let response = runtime
            .block_on(super::read_response(&mut reader, "GET"))
            .unwrap();
        let seconds = started.elapsed().as_secs_f64();
        assert_eq!(response.status, 200);
        assert_eq!(response.body.len(), size);
        assert!(response.body.iter().all(|&b| b == b'x'));
        println!("chunked mib={mib} repetition={repetition} seconds={seconds:.9}");
        std::hint::black_box(response);
    }
}
