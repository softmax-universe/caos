//! The slice of HTTP/1.1 that Git and `caosd` clients use: `Content-Length` and chunked
//! bodies, `Expect: 100-continue`, gzip request bodies and keep-alive.

use std::{
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    net::TcpStream,
    time::Duration,
};

use rocaos_cli::codec;

const MAX_HEAD: u64 = 64 << 10;
/// Cap of one request body, as sent and after decompression.
const MAX_BODY: usize = 1 << 29;
const IO_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    /// Names are lower case.
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    /// A body produced while it is sent, instead of `body`.
    pub stream: Option<Stream>,
    /// Further header lines. Values must not hold line breaks.
    pub headers: Vec<(&'static str, String)>,
}

/// Writes a whole response body. An error cuts the response short.
pub type Stream = Box<dyn FnOnce(&mut dyn Write) -> rocaos_cli::Result<()>>;

impl Response {
    pub fn new(status: u16, content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self { status, content_type, body: body.into(), stream: None, headers: Vec::new() }
    }

    pub fn streamed(content_type: &'static str, stream: Stream) -> Self {
        Self { stream: Some(stream), ..Self::new(200, content_type, Vec::new()) }
    }

    pub fn text(status: u16, message: impl std::fmt::Display) -> Self {
        Self::new(status, "text/plain; charset=utf-8", format!("{message}\n"))
    }

    pub fn json(body: String) -> Self {
        Self::new(200, "application/json", body)
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        303 => "See Other",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "bad request")
}

/// One line without its line ending, taking its bytes out of `budget`.
fn read_line(input: &mut impl BufRead, budget: &mut u64) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let n = input.take(*budget).read_until(b'\n', &mut line)?;
    if n == 0 {
        return Ok(None);
    }
    *budget -= n as u64;
    if line.pop() != Some(b'\n') {
        return Err(invalid());
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line).map(Some).map_err(|_| invalid())
}

fn read_exactly(input: &mut impl Read, len: usize, out: &mut Vec<u8>) -> io::Result<()> {
    if input.take(len as u64).read_to_end(out)? != len {
        return Err(invalid());
    }
    Ok(())
}

/// The body as framed on the wire; `Err` carries the status to answer with.
fn read_body(input: &mut impl BufRead, length: Option<usize>) -> Result<Vec<u8>, u16> {
    let mut body = Vec::new();
    if let Some(length) = length {
        if length > MAX_BODY {
            return Err(413);
        }
        read_exactly(input, length, &mut body).map_err(|_| 400u16)?;
        return Ok(body);
    }
    let mut budget = MAX_HEAD;
    loop {
        let line = read_line(input, &mut budget).map_err(|_| 400u16)?.ok_or(400u16)?;
        budget = MAX_HEAD;
        let size = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).map_err(|_| 400u16)?;
        if size == 0 {
            // Trailers end with an empty line.
            while !read_line(input, &mut budget).map_err(|_| 400u16)?.ok_or(400u16)?.is_empty() {}
            return Ok(body);
        }
        if size > MAX_BODY - body.len() {
            return Err(413);
        }
        read_exactly(input, size, &mut body).map_err(|_| 400u16)?;
        if !read_line(input, &mut budget).map_err(|_| 400u16)?.ok_or(400u16)?.is_empty() {
            return Err(400);
        }
    }
}

/// Frames what is written to it as HTTP chunks.
struct Chunked<'a>(&'a mut TcpStream);

impl Write for Chunked<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        // An empty chunk would end the body.
        if !data.is_empty() {
            write!(self.0, "{:x}\r\n", data.len())?;
            self.0.write_all(data)?;
            self.0.write_all(b"\r\n")?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Sends a streamed body, chunked or (for HTTP/1.0) up to the close of the connection. After a
/// failure the last chunk is missing, so that the client sees a truncated response.
fn write_stream(out: &mut TcpStream, chunked: bool, stream: Stream) -> io::Result<()> {
    let failed = |e: rocaos_cli::Error| {
        eprintln!("rocaos serve: response cut short: {e}");
        io::Error::other(e.message)
    };
    if !chunked {
        return stream(out).map_err(failed);
    }
    let mut body = BufWriter::with_capacity(64 << 10, Chunked(out));
    let result = stream(&mut body);
    if let Err(e) = result {
        // Dropping the buffer must not send more.
        let _ = body.into_parts();
        return Err(failed(e));
    }
    body.flush()?;
    drop(body);
    out.write_all(b"0\r\n\r\n")?;
    out.flush()
}

fn write_response(
    out: &mut TcpStream,
    head_only: bool,
    close: bool,
    http11: bool,
    response: Response,
) -> io::Result<()> {
    let framing = match &response.stream {
        None => format!("Content-Length: {}\r\n", response.body.len()),
        Some(_) if http11 => "Transfer-Encoding: chunked\r\n".into(),
        Some(_) => String::new(),
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\n{framing}Cache-Control: no-cache\r\n",
        response.status,
        reason(response.status),
        response.content_type,
    );
    for (name, value) in &response.headers {
        head += &format!("{name}: {value}\r\n");
    }
    // A response that names its own challenge (the web UI's login page) keeps it.
    if response.status == 401 && response.headers.iter().all(|(n, _)| *n != "WWW-Authenticate") {
        head += "WWW-Authenticate: Basic realm=\"rocaos\"\r\n";
    }
    if close {
        head += "Connection: close\r\n";
    }
    head += "\r\n";
    out.write_all(head.as_bytes())?;
    if !head_only {
        match response.stream {
            Some(stream) => write_stream(out, http11, stream)?,
            None => out.write_all(&response.body)?,
        }
    }
    out.flush()
}

/// Serves requests of one connection until it closes. `gate` sees each request before its body
/// is read and may refuse it; `handle` answers the others.
pub fn connection(
    stream: TcpStream,
    gate: impl Fn(&Request) -> Option<Response>,
    handle: impl Fn(Request) -> Response,
) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.set_nodelay(true)?;
    let mut out = stream.try_clone()?;
    let mut input = BufReader::new(stream);
    loop {
        let mut budget = MAX_HEAD;
        let Some(start) = read_line(&mut input, &mut budget)? else { return Ok(()) };
        let mut words = start.split(' ');
        let (Some(method), Some(target), Some(version)) =
            (words.next(), words.next(), words.next())
        else {
            let refusal = Response::text(400, "bad request");
            return write_response(&mut out, false, true, true, refusal);
        };
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let mut request = Request {
            method: method.into(),
            path: path.into(),
            query: query.into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        loop {
            let line = read_line(&mut input, &mut budget)?.ok_or_else(invalid)?;
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').ok_or_else(invalid)?;
            request.headers.push((name.to_ascii_lowercase(), value.trim().into()));
        }
        let head_only = request.method == "HEAD";
        let chunked = request.header("transfer-encoding");
        let length = request.header("content-length");
        let length = match (chunked, length) {
            (None, None) => Some(0),
            (None, Some(n)) => match n.parse() {
                Ok(n) => Some(n),
                Err(_) => return Err(invalid()),
            },
            (Some(te), None) if te.eq_ignore_ascii_case("chunked") => None,
            // Ambiguous framing is refused.
            _ => return Err(invalid()),
        };
        let expects =
            request.header("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue"));
        let http11 = version == "HTTP/1.1";
        let close = !http11
            || request.header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close"));

        if let Some(refusal) = gate(&request) {
            write_response(&mut out, head_only, true, true, refusal)?;
            // Take what a client is already sending, so that it can read the answer.
            if !expects && length != Some(0) {
                out.set_read_timeout(Some(Duration::from_secs(1)))?;
                io::copy(&mut input.take(1 << 20), &mut io::sink())?;
            }
            return Ok(());
        }
        if expects && length != Some(0) {
            out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        let mut body = match read_body(&mut input, length) {
            Ok(body) => body,
            Err(status) => {
                let refusal = Response::text(status, "body");
                return write_response(&mut out, head_only, true, true, refusal);
            }
        };
        match request.header("content-encoding") {
            None | Some("identity") => {}
            Some("gzip" | "x-gzip") => match codec::gzip_decompress(&body, MAX_BODY) {
                Some(plain) => body = plain,
                None => {
                    let r = Response::text(400, "bad gzip body");
                    return write_response(&mut out, head_only, true, true, r);
                }
            },
            Some(_) => {
                let r = Response::text(415, "unsupported Content-Encoding");
                return write_response(&mut out, head_only, true, true, r);
            }
        }
        request.body = body;
        let response = handle(request);
        write_response(&mut out, head_only, close, http11, response)?;
        if close {
            return Ok(());
        }
    }
}
