//! HTTP/1.1 over one iroh stream, blocking, for the caos client.
//!
//! The server is `tiny_http` and speaks ordinary HTTP; the only thing this
//! transport changes is what carries the bytes. So rather than invent a request
//! encoding, [`HttpClient`] writes a request onto a bi-stream and parses the
//! response off it — which also means the listener's HTTP handler is a plain
//! splice to the server's port, with nothing to keep in sync.
//!
//! BLOCKING ON THE OUTSIDE, async within: `caos` is a threaded blocking program
//! (`run_chat_turn` waits on `GET /run` in one thread while another polls
//! status), and it stays that way. One runtime and one connection live here for
//! the life of the process, and every request is a stream on that connection —
//! so a concurrent caller gets a stream, not a queue, and the object walk costs
//! a stream rather than a handshake.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::io::AsyncReadExt;
use tokio::runtime::Runtime;

use crate::{Client, RecvStream, SendStream, Ticket};

/// A response, decoded far enough to hand back: its header fields, and
/// everything after the header block, de-chunked.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    /// Every header field, in the order the server sent them, names as sent.
    /// KEPT, not just used for framing: the server answers with receipts in
    /// headers (`X-Caos-Cache`, `X-Caos-Image` on `GET /run`), and a transport
    /// that dropped them would make a ticket client see less than an HTTP one.
    /// Look one up with [`Response::header`], which ignores case as HTTP does.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// The first header field called `name`, compared without regard to case.
    pub fn header(&self, name: &str) -> Option<&str> {
        header_lookup(&self.headers, name)
    }
}

/// The first value of `name` in `headers`, case-insensitively. Shared so every
/// response type that carries a header list answers lookups the same way.
pub fn header_lookup<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// The largest response body this client will buffer, whatever the framing.
///
/// A BOUND, not an expectation: bodies are held in memory, so a size read off
/// the wire (a `Content-Length`, a chunk size) must not be able to ask for more
/// than a process could ever hold, nor overflow the arithmetic that adds it up.
/// Packs and objects are far below this; anything above is refused as an error.
pub const MAX_BODY: usize = 4 << 30;

/// The largest header block this client will buffer while looking for its end.
pub const MAX_HEAD: usize = 1 << 20;

/// One runtime, and one connection per server, kept for the life of the process.
pub struct HttpClient {
    runtime: Runtime,
    /// Keyed by ticket URL. A process normally talks to one server, but the
    /// object API and a sub-run can name different ones, and a map costs
    /// nothing.
    ///
    /// `Arc` so that REPLACING an entry cannot cut off a request in flight: two
    /// threads can find the same dead connection and each dial a fresh one, and
    /// the loser's handle has to stay alive for as long as its own exchange is
    /// still using it.
    connections: Mutex<HashMap<String, Arc<Client>>>,
}

impl HttpClient {
    pub fn new() -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("starting a runtime for the caos:// transport: {e}"))?;
        Ok(Self {
            runtime,
            connections: Mutex::new(HashMap::new()),
        })
    }

    /// Send one request and read its response.
    ///
    /// `timeout` bounds the whole exchange. Most callers pass None — `GET /run`
    /// waits for the work — and the ones that pass a value would rather fail
    /// than wait (a reachability probe, a trace edge).
    pub fn request(
        &self,
        url: &str,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        body: Option<&[u8]>,
        timeout: Option<std::time::Duration>,
    ) -> Result<Response, String> {
        let request = encode_request(method, path, headers, body);
        let exchange = async {
            // The handle is held for the whole exchange, not just the open: see
            // `connections`.
            let (client, send, recv) = self.open(url).await?;
            let response = exchange(send, recv, method, request).await;
            // The path can improve under a long-lived client — a connection
            // starts relayed and upgrades once holepunching succeeds — so the
            // trace reports it per request rather than once at connect.
            client.trace_path();
            drop(client);
            response
        };
        self.runtime.block_on(async {
            match timeout {
                Some(limit) => tokio::time::timeout(limit, exchange)
                    .await
                    .map_err(|_| format!("{method} {path}: timed out"))?,
                None => exchange.await,
            }
        })
    }

    /// A stream on this server's connection, dialing it the first time.
    ///
    /// RETRIED ONCE THROUGH A FRESH CONNECTION, because a cached one can be
    /// dead: the server restarted, the relay dropped us, the laptop slept. The
    /// retry is what keeps a long-lived client (the TUI) from needing a restart
    /// of its own, and it is safe to retry blind — no request byte has been
    /// written yet.
    async fn open(&self, url: &str) -> Result<(Arc<Client>, SendStream, RecvStream), String> {
        if let Some(client) = self.cached(url) {
            if let Ok((send, recv)) = client.open().await {
                return Ok((client, send, recv));
            }
        }
        let ticket = Ticket::parse(url)?;
        let client = Arc::new(Client::connect(&ticket).await?);
        let (send, recv) = client.open().await?;
        self.connections
            .lock()
            .expect("connection map")
            .insert(url.to_string(), client.clone());
        Ok((client, send, recv))
    }

    fn cached(&self, url: &str) -> Option<Arc<Client>> {
        self.connections
            .lock()
            .expect("connection map")
            .get(url)
            .cloned()
    }
}

/// Serialize a request.
///
/// `Connection: close` because the stream IS the connection: one request, one
/// stream, and the server's answer ends when it closes its half. `Host` is a
/// placeholder — HTTP/1.1 requires the field, and the far end of this stream is
/// one server's port, so there is nothing to choose between.
pub fn encode_request(
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
) -> Vec<u8> {
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: caos\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = body {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    let mut bytes = request.into_bytes();
    if let Some(body) = body {
        bytes.extend_from_slice(body);
    }
    bytes
}

/// Write one request onto a stream and read its response.
///
/// Public as the seam a test drives: given a stream pair from any listener, this
/// is the whole client, with no endpoint or runtime involved.
///
/// Finishing the send side is part of the request: `Connection: close` says this
/// exchange is the whole session, and the EOF is what makes the server act
/// on it rather than wait for a second request.
pub async fn exchange(
    mut send: SendStream,
    mut recv: RecvStream,
    method: &str,
    request: Vec<u8>,
) -> Result<Response, String> {
    send.write_all(&request)
        .await
        .map_err(|e| format!("writing the request: {e}"))?;
    send.finish().map_err(|e| format!("finishing: {e}"))?;
    read_response(&mut recv, method).await
}

/// Read one response, framed by its own headers.
///
/// THE FRAMING IS NOT OPTIONAL, and this is the one place it would be tempting to
/// skip: reading to EOF and parsing afterwards works for every small answer and
/// HANGS on the big ones. The server hands tiny_http `data_length = None` for
/// anything it streams — which is every object and every pack-sized body
/// (`server/src/git.rs` says why) — so those come back `Transfer-Encoding:
/// chunked` and the socket is NOT closed after the terminating chunk. Measured
/// symptom: a `caos-cli run` that printed nothing and never returned, while the
/// server's log showed its requests being answered one after another.
///
/// So read until the headers are complete, then until the BODY is complete by
/// whichever rule the headers give: the chunked terminator, `Content-Length`, or
/// end-of-stream if neither.
async fn read_response(
    recv: &mut (impl tokio::io::AsyncRead + Unpin),
    method: &str,
) -> Result<Response, String> {
    let mut raw = Vec::new();
    // Where the next search for the end of the head starts. Each read only
    // searches what it added (plus three bytes of overlap for a terminator
    // split across reads), so a slow head costs linear time, not quadratic.
    let mut scanned = 0;
    let (head_end, body_start) = loop {
        if let Some(split) = find_header_end_from(&raw, scanned) {
            break split;
        }
        scanned = raw.len().saturating_sub(3);
        if raw.len() > MAX_HEAD {
            return Err(format!(
                "the response head is larger than {MAX_HEAD} bytes without ending"
            ));
        }
        if !read_more(recv, &mut raw).await? {
            return Err(format!(
                "the response ended inside its headers after {} bytes",
                raw.len()
            ));
        }
    };
    let head = decode_head(&raw[..head_end])?;

    let mut body = raw.split_off(body_start);
    drop(raw);
    // A HEAD RESPONSE HAS NO BODY, whatever its headers say — and the caos server
    // says plenty: `has_object` and `server_holds` ask with HEAD, and tiny_http
    // answers with the `Content-Length` of the object it is NOT sending. Waiting
    // for those bytes gets end-of-stream instead, which read as
    // `the response ended after 0 of 96 body bytes` and made `server_holds`
    // answer "no" for objects the server holds — so every run re-pushed.
    // The same rule covers the bodiless statuses.
    let body = if method.eq_ignore_ascii_case("HEAD")
        || head.status == 204
        || head.status == 304
        || (100..200).contains(&head.status)
    {
        Vec::new()
    } else if head.chunked {
        // STREAMED: each read is decoded once, as it arrives, and never looked
        // at again. Re-parsing the whole buffer after every read was quadratic
        // in the body, which a pack-sized answer made visible.
        let mut decoder = ChunkedDecoder::new(MAX_BODY);
        let mut done = decoder.feed(&body)?;
        drop(body);
        let mut buf = vec![0u8; 64 * 1024];
        while !done {
            let read = read_some(recv, &mut buf).await?;
            if read == 0 {
                return Err(format!(
                    "the response ended inside a chunked body after {} bytes",
                    decoder.body().len()
                ));
            }
            done = decoder.feed(&buf[..read])?;
        }
        decoder.into_body()
    } else if let Some(length) = head.content_length {
        if length > MAX_BODY {
            return Err(format!(
                "the response declares a {length}-byte body; the limit is {MAX_BODY}"
            ));
        }
        while body.len() < length {
            if !read_more(recv, &mut body).await? {
                return Err(format!(
                    "the response ended after {} of {length} body bytes",
                    body.len()
                ));
            }
        }
        // A HEAD response carries the length of a body it does not send, so the
        // loop above is a no-op there and this keeps the caller from seeing
        // anything that followed.
        body.truncate(length);
        body
    } else {
        // Nothing frames it: the body is whatever arrives before the end.
        while read_more(recv, &mut body).await? {
            if body.len() > MAX_BODY {
                return Err(format!("the response body is larger than {MAX_BODY} bytes"));
            }
        }
        body
    };
    Ok(Response {
        status: head.status,
        reason: head.reason,
        headers: head.headers,
        body,
    })
}

/// Append whatever arrives next. False at end of stream.
async fn read_more(
    recv: &mut (impl tokio::io::AsyncRead + Unpin),
    into: &mut Vec<u8>,
) -> Result<bool, String> {
    let mut buf = vec![0u8; 64 * 1024];
    let read = read_some(recv, &mut buf).await?;
    into.extend_from_slice(&buf[..read]);
    Ok(read > 0)
}

/// One read into `buf`. Zero at end of stream.
async fn read_some(
    recv: &mut (impl tokio::io::AsyncRead + Unpin),
    buf: &mut [u8],
) -> Result<usize, String> {
    // The TOKIO `read`, spelled out: the stream carries an inherent one with a
    // different signature, and picking that up by accident would compile into
    // something subtly different.
    AsyncReadExt::read(recv, buf)
        .await
        .map_err(|e| format!("reading the response: {e}"))
}

/// What a response's header block says about the rest of it.
struct Head {
    status: u16,
    reason: String,
    headers: Vec<(String, String)>,
    chunked: bool,
    content_length: Option<usize>,
}

fn decode_head(head: &[u8]) -> Result<Head, String> {
    let head = std::str::from_utf8(head).map_err(|_| "the response head is not UTF-8")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut fields = status_line.splitn(3, ' ');
    let version = fields.next().unwrap_or_default();
    if !version.starts_with("HTTP/") {
        return Err(format!("not an HTTP response: {status_line:?}"));
    }
    let status: u16 = fields
        .next()
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| format!("no status code in {status_line:?}"))?;
    let reason = fields.next().unwrap_or("").to_string();

    let mut chunked = false;
    let mut content_length = None;
    let mut headers = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        headers.push((name.to_string(), value.to_string()));
        if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        }
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse().ok();
        }
    }
    Ok(Head {
        status,
        reason,
        headers,
        chunked,
        // Chunked wins, as HTTP requires: a body framed twice is a body framed
        // wrong, and honoring a length alongside it would cut it short.
        content_length: if chunked { None } else { content_length },
    })
}

/// Offsets of the end of the header block: where the head stops, and where the
/// body starts. Searches from `from` on, which the caller advances as it reads
/// so that no byte is scanned more than a constant number of times.
fn find_header_end_from(raw: &[u8], from: usize) -> Option<(usize, usize)> {
    let from = from.min(raw.len());
    let tail = &raw[from..];
    tail.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| (from + at, from + at + 4))
        // A header block ended with bare LFs is malformed but cheap to accept,
        // and refusing it would turn a readable answer into a mystery.
        .or_else(|| {
            tail.windows(2)
                .position(|w| w == b"\n\n")
                .map(|at| (from + at, from + at + 2))
        })
}

/// The longest chunk-size line (size, extensions and all) or trailer line
/// accepted. Real ones are a few bytes; the cap is what keeps a peer that never
/// sends a line ending from growing a buffer without bound.
const MAX_CHUNK_LINE: usize = 4096;
/// The most trailer bytes accepted after the last chunk.
const MAX_TRAILERS: usize = 64 * 1024;

/// An incremental decoder for `Transfer-Encoding: chunked`.
///
/// STREAMING, so that each input byte is looked at once: [`feed`] takes
/// whatever the last read returned, carries partial lines and partial chunks
/// across calls in its own state, and appends payload straight to the body.
/// The decoder this replaced re-parsed the whole buffer from the start after
/// every read, which is quadratic in the body size.
///
/// Every size from the wire goes through checked arithmetic and is held to the
/// body limit before a byte of it is buffered: a size that overflows, is not
/// hex, or would take the body past the limit is an error, never a wrap or an
/// allocation.
///
/// [`feed`]: ChunkedDecoder::feed
#[derive(Debug)]
pub struct ChunkedDecoder {
    state: ChunkState,
    /// A size or trailer line not yet terminated.
    line: Vec<u8>,
    trailer_bytes: usize,
    body: Vec<u8>,
    limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkState {
    /// Reading a chunk-size line.
    Size,
    /// Copying this many more payload bytes.
    Data(usize),
    /// Expecting the CR of the CRLF after a chunk's payload.
    DataCr,
    /// Expecting the LF of the CRLF after a chunk's payload.
    DataLf,
    /// After the last chunk: reading trailer lines until a blank one.
    Trailers,
    Done,
}

impl ChunkedDecoder {
    /// A decoder that refuses a body larger than `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self {
            state: ChunkState::Size,
            line: Vec::new(),
            trailer_bytes: 0,
            body: Vec::new(),
            limit,
        }
    }

    /// The payload decoded so far.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn into_body(self) -> Vec<u8> {
        self.body
    }

    pub fn is_done(&self) -> bool {
        self.state == ChunkState::Done
    }

    /// Decode `input`. True once the terminating chunk and its trailers are
    /// complete; anything after that is not part of this body and is ignored.
    ///
    /// THREE OUTCOMES, not two: `Ok(true)` is a complete body, `Ok(false)` is
    /// "not yet, read more", and `Err` is framing that can never become valid.
    /// Collapsing the first two would fail every response larger than one read,
    /// and collapsing the last two would spin forever on a malformed one.
    pub fn feed(&mut self, mut input: &[u8]) -> Result<bool, String> {
        while !input.is_empty() && self.state != ChunkState::Done {
            match self.state {
                ChunkState::Size => {
                    let Some(line) = self.take_line(&mut input, MAX_CHUNK_LINE)? else {
                        continue;
                    };
                    let size = parse_chunk_size(&line)?;
                    if size == 0 {
                        self.state = ChunkState::Trailers;
                        continue;
                    }
                    let total = self
                        .body
                        .len()
                        .checked_add(size)
                        .filter(|total| *total <= self.limit)
                        .ok_or_else(|| {
                            format!(
                                "a {size}-byte chunk takes the body past its {}-byte limit",
                                self.limit
                            )
                        })?;
                    // Reserve what the chunk says, but only up to what has
                    // actually arrived: a size is a claim, not bytes.
                    self.body
                        .reserve(size.min(input.len()).min(total - self.body.len()));
                    self.state = ChunkState::Data(size);
                }
                ChunkState::Data(remaining) => {
                    let take = remaining.min(input.len());
                    self.body.extend_from_slice(&input[..take]);
                    input = &input[take..];
                    self.state = if take == remaining {
                        ChunkState::DataCr
                    } else {
                        ChunkState::Data(remaining - take)
                    };
                }
                ChunkState::DataCr => {
                    match input[0] {
                        b'\r' => self.state = ChunkState::DataLf,
                        // A bare LF is malformed but unambiguous.
                        b'\n' => self.state = ChunkState::Size,
                        other => {
                            return Err(format!(
                                "a chunk is longer than its size says (found {other:#04x} \
                                 where its CRLF belongs)"
                            ))
                        }
                    }
                    input = &input[1..];
                }
                ChunkState::DataLf => {
                    if input[0] != b'\n' {
                        return Err("a chunk's CR is not followed by LF".to_string());
                    }
                    input = &input[1..];
                    self.state = ChunkState::Size;
                }
                ChunkState::Trailers => {
                    let before = input.len();
                    let line = self.take_line(&mut input, MAX_CHUNK_LINE)?;
                    self.trailer_bytes = self.trailer_bytes.saturating_add(before - input.len());
                    if self.trailer_bytes > MAX_TRAILERS {
                        return Err(format!(
                            "the chunked trailers are larger than {MAX_TRAILERS} bytes"
                        ));
                    }
                    // Trailer fields carry nothing this client reads; the body
                    // is complete at the blank line that ends them.
                    if matches!(line, Some(line) if line.is_empty()) {
                        self.state = ChunkState::Done;
                    }
                }
                ChunkState::Done => {}
            }
        }
        Ok(self.state == ChunkState::Done)
    }

    /// Accumulate up to a line ending; the line without it once complete.
    fn take_line(&mut self, input: &mut &[u8], max: usize) -> Result<Option<Vec<u8>>, String> {
        match input.iter().position(|&b| b == b'\n') {
            Some(at) => {
                if self.line.len() + at > max {
                    return Err(format!("a chunk header or trailer longer than {max} bytes"));
                }
                self.line.extend_from_slice(&input[..at]);
                *input = &input[at + 1..];
                let mut line = std::mem::take(&mut self.line);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                Ok(Some(line))
            }
            None => {
                if self.line.len() + input.len() > max {
                    return Err(format!("a chunk header or trailer longer than {max} bytes"));
                }
                self.line.extend_from_slice(input);
                *input = &[];
                Ok(None)
            }
        }
    }
}

/// The size a chunk-size line declares, extensions ignored. Hex digits only,
/// accumulated with checked arithmetic, so an oversized size is an error.
fn parse_chunk_size(line: &[u8]) -> Result<usize, String> {
    // A chunk extension (`;name=value`) is legal and ignorable.
    let digits = line.split(|&b| b == b';').next().unwrap_or_default();
    let digits = digits.trim_ascii();
    if digits.is_empty() {
        return Err(format!(
            "a chunk size that is not hex: {:?}",
            String::from_utf8_lossy(line)
        ));
    }
    let mut size: usize = 0;
    for &digit in digits {
        let value = (digit as char).to_digit(16).ok_or_else(|| {
            format!(
                "a chunk size that is not hex: {:?}",
                String::from_utf8_lossy(digits)
            )
        })?;
        size = size
            .checked_mul(16)
            .and_then(|size| size.checked_add(value as usize))
            .ok_or_else(|| {
                format!(
                    "a chunk size that overflows: {:?}",
                    String::from_utf8_lossy(digits)
                )
            })?;
    }
    Ok(size)
}

#[cfg(test)]
#[path = "http_benchmark.rs"]
mod benchmark;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_carries_its_body_and_length() {
        let encoded = encode_request(
            "POST",
            "/object/",
            &[("x-caos", "1".to_string())],
            Some(b"blob 3\0abc"),
        );
        let text = String::from_utf8_lossy(&encoded);
        assert!(text.starts_with("POST /object/ HTTP/1.1\r\n"), "{text}");
        assert!(text.contains("x-caos: 1\r\n"), "{text}");
        assert!(text.contains("Content-Length: 10\r\n"), "{text}");
        assert!(text.ends_with("\r\n\r\nblob 3\0abc"), "{text}");
    }

    #[test]
    fn a_head_gives_the_status_and_the_framing() {
        let head = decode_head(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nServer: x").expect("head");
        assert_eq!(head.status, 200);
        assert_eq!(head.reason, "OK");
        assert_eq!(head.content_length, Some(5));
        assert!(!head.chunked);
    }

    #[test]
    fn a_404_is_a_head_and_not_an_error() {
        // `has_object` asks with HEAD and reads 404 as "no", so the status has
        // to survive as data all the way to the caller.
        let head = decode_head(b"HTTP/1.1 404 Not Found").expect("head");
        assert_eq!(head.status, 404);
        assert_eq!(head.reason, "Not Found");
    }

    #[test]
    fn chunked_framing_beats_a_content_length_beside_it() {
        let head =
            decode_head(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 5")
                .expect("head");
        assert!(head.chunked);
        assert_eq!(head.content_length, None);
    }

    /// The whole body in one call: `Some` once complete, `None` for "more".
    fn dechunk(body: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let mut decoder = ChunkedDecoder::new(MAX_BODY);
        Ok(decoder.feed(body)?.then(|| decoder.into_body()))
    }

    /// The same body fed in pieces of `step` bytes.
    fn dechunk_in_pieces(body: &[u8], step: usize) -> Result<Option<Vec<u8>>, String> {
        let mut decoder = ChunkedDecoder::new(MAX_BODY);
        for piece in body.chunks(step) {
            if decoder.feed(piece)? {
                return Ok(Some(decoder.into_body()));
            }
        }
        Ok(None)
    }

    #[test]
    fn a_chunked_body_is_reassembled_without_its_framing() {
        // What the server sends for anything it streams, which is every large
        // object. The extension on the second chunk is legal and ignorable.
        let body = b"5\r\nhello\r\n1;ext=1\r\n \r\n5\r\nworld\r\n0\r\n\r\n";
        assert_eq!(dechunk(body).expect("valid"), Some(b"hello world".to_vec()));
    }

    #[test]
    fn a_chunked_body_decodes_the_same_however_it_is_split() {
        let body = b"5\r\nhello\r\n1;name=\"q\";x\r\n \r\nA\r\n0123456789\r\n0\r\n\r\n";
        for step in 1..body.len() {
            assert_eq!(
                dechunk_in_pieces(body, step).expect("valid"),
                Some(b"hello 0123456789".to_vec()),
                "split every {step} bytes"
            );
        }
    }

    #[test]
    fn trailers_are_consumed_and_end_the_body() {
        let body = b"3\r\nabc\r\n0\r\nX-Checksum: 1\r\nX-Other: 2\r\n\r\n";
        assert_eq!(dechunk(body).expect("valid"), Some(b"abc".to_vec()));
        // A trailer without its blank line yet is not the end.
        assert_eq!(
            dechunk(b"3\r\nabc\r\n0\r\nX-Checksum: 1\r\n").expect("not yet"),
            None
        );
        // Bytes after the terminator belong to nothing and are ignored.
        assert_eq!(
            dechunk(b"1\r\na\r\n0\r\n\r\ngarbage").expect("valid"),
            Some(b"a".to_vec())
        );
    }

    #[test]
    fn an_incomplete_chunked_body_asks_for_more_rather_than_failing() {
        // The distinction the reader depends on: every response longer than one
        // read arrives here incomplete first.
        assert_eq!(dechunk(b"5\r\nhel").expect("not yet"), None);
        assert_eq!(dechunk(b"5\r\nhello\r\n").expect("not yet"), None);
        assert_eq!(dechunk(b"5\r\nhello\r").expect("not yet"), None);
        assert_eq!(dechunk(b"5\r\nhello\r\n0\r\n").expect("not yet"), None);
        // A header without its line ending yet is also just "more to come".
        assert_eq!(dechunk(b"5").expect("not yet"), None);
        assert_eq!(dechunk(b"").expect("not yet"), None);
    }

    #[test]
    fn a_chunk_size_that_is_not_hex_can_never_become_valid() {
        let error = dechunk(b"zz\r\nhello\r\n").expect_err("refused");
        assert!(error.contains("not hex"), "{error}");
        let error = dechunk(b"\r\nhello\r\n").expect_err("refused");
        assert!(error.contains("not hex"), "{error}");
        let error = dechunk(b"-5\r\nhello\r\n").expect_err("refused");
        assert!(error.contains("not hex"), "{error}");
    }

    #[test]
    fn a_chunk_size_that_overflows_is_refused_not_wrapped() {
        // usize::MAX + 1 in hex, and a size that fits but whose CRLF would
        // overflow the old `size + 2`.
        let error = dechunk(b"10000000000000000\r\nx\r\n").expect_err("refused");
        assert!(error.contains("overflows"), "{error}");
        let error = dechunk(b"ffffffffffffffffffffffff\r\n").expect_err("refused");
        assert!(error.contains("overflows"), "{error}");
        let error = dechunk(b"ffffffffffffffff\r\nx").expect_err("refused");
        assert!(error.contains("limit"), "{error}");
    }

    #[test]
    fn a_body_past_the_limit_is_refused_before_it_is_buffered() {
        let mut decoder = ChunkedDecoder::new(8);
        assert!(!decoder.feed(b"5\r\nhello\r\n").expect("under the limit"));
        let error = decoder.feed(b"4\r\n").expect_err("past the limit");
        assert!(error.contains("limit"), "{error}");
        assert_eq!(decoder.body(), b"hello");
    }

    #[test]
    fn a_chunk_longer_than_its_size_is_malformed() {
        let error = dechunk(b"3\r\nhello\r\n0\r\n\r\n").expect_err("refused");
        assert!(error.contains("longer than its size"), "{error}");
        let error = dechunk(b"3\r\nabc\rx").expect_err("refused");
        assert!(error.contains("not followed by LF"), "{error}");
    }

    #[test]
    fn an_endless_size_line_or_trailer_is_refused() {
        let error = dechunk(&vec![b'0'; MAX_CHUNK_LINE + 1]).expect_err("refused");
        assert!(error.contains("longer than"), "{error}");
        let mut many = b"0\r\n".to_vec();
        for _ in 0..(MAX_TRAILERS / 8 + 1) {
            many.extend_from_slice(b"X: 123\r\n");
        }
        let error = dechunk(&many).expect_err("refused");
        assert!(error.contains("trailers"), "{error}");
    }

    /// Linear time: a body of many small chunks, delivered a few bytes at a
    /// time, decodes in time proportional to its size. The re-parsing decoder
    /// this replaced re-scanned everything that had arrived on every read —
    /// for this input (~6 MB in 7-byte reads) on the order of 10^12 bytes — so
    /// a generous bound still tells the two apart.
    #[test]
    fn a_large_chunked_body_decodes_in_linear_time() {
        const CHUNKS: usize = 200_000;
        let mut wire = Vec::new();
        let mut expected = Vec::new();
        for i in 0..CHUNKS {
            let payload = format!("chunk-{i:06}");
            wire.extend_from_slice(format!("{:x};i={i}\r\n", payload.len()).as_bytes());
            wire.extend_from_slice(payload.as_bytes());
            wire.extend_from_slice(b"\r\n");
            expected.extend_from_slice(payload.as_bytes());
        }
        wire.extend_from_slice(b"0\r\n\r\n");
        let started = std::time::Instant::now();
        let decoded = dechunk_in_pieces(&wire, 7)
            .expect("valid")
            .expect("complete");
        let elapsed = started.elapsed();
        assert_eq!(decoded, expected);
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "{} wire bytes took {elapsed:?}",
            wire.len()
        );
    }

    #[test]
    fn a_head_keeps_every_header_for_the_caller() {
        let head = decode_head(
            b"HTTP/1.1 200 OK\r\nX-Caos-Cache: hit\r\nx-caos-image: docker://r@sha256:ab\r\nContent-Length: 0",
        )
        .expect("head");
        assert_eq!(
            head.headers,
            vec![
                ("X-Caos-Cache".to_string(), "hit".to_string()),
                (
                    "x-caos-image".to_string(),
                    "docker://r@sha256:ab".to_string()
                ),
                ("Content-Length".to_string(), "0".to_string()),
            ]
        );
        let response = Response {
            status: head.status,
            reason: head.reason,
            headers: head.headers,
            body: Vec::new(),
        };
        assert_eq!(response.header("x-caos-cache"), Some("hit"));
        assert_eq!(
            response.header("X-CAOS-IMAGE"),
            Some("docker://r@sha256:ab")
        );
        assert_eq!(response.header("x-absent"), None);
    }

    #[test]
    fn the_head_end_is_found_across_reads() {
        let raw = b"HTTP/1.1 200 OK\r\nA: b\r\n\r\nbody";
        let at = raw.len() - 4;
        // Resuming the search three bytes before the old end still sees a
        // terminator that straddles two reads.
        assert_eq!(find_header_end_from(raw, at - 5), Some((at - 4, at)));
        assert_eq!(find_header_end_from(raw, 0), Some((at - 4, at)));
        assert_eq!(
            find_header_end_from(b"HTTP/1.1 200 OK\n\n", 0),
            Some((15, 17))
        );
        assert_eq!(find_header_end_from(b"HTTP/1.1 200 OK\r\n", 0), None);
        assert_eq!(find_header_end_from(b"ab", 10), None);
    }
}
