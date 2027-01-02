//! One `POST` to a `rocaos serve`.

use std::{
    io::{Read, Write},
    net::TcpStream,
    time::Duration,
};

use crate::{Error, Result};

/// A scrub of a large store takes a while.
const TIMEOUT: Duration = Duration::from_secs(3600);

/// The body of a `200` answer.
pub fn post(address: &str, token: Option<&str>, path: &str, body: &[u8]) -> Result<Vec<u8>> {
    let mut stream = TcpStream::connect(address)
        .map_err(|e| Error::io(format!("cannot connect to {address}: {e}")))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply)?;
    let end = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| Error::io("bad HTTP response"))?;
    let head = String::from_utf8_lossy(&reply[..end]).into_owned();
    let body = reply.split_off(end + 4);
    let status = head.split(' ').nth(1).unwrap_or_default();
    if status != "200" {
        return Err(Error::io(format!(
            "server answered {path} with {status}: {}",
            String::from_utf8_lossy(&body).trim()
        )));
    }
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .and_then(|n| n.parse::<usize>().ok());
    if length != Some(body.len()) {
        return Err(Error::io("truncated HTTP response"));
    }
    Ok(body)
}
