//! `rocaos remote-admin`: the admin endpoints of a live `rocaos serve`.

use std::{
    io::{Read, Write},
    net::TcpStream,
    time::Duration,
};

use rocaos_cli::{
    json::Json, Error, Result, EXIT_CONFLICT, EXIT_CORRUPTION, EXIT_IO, EXIT_NOT_FOUND, EXIT_USAGE,
};

use super::{emit, json_string, line, read_token, Args};

/// A scrub or a backup of a large store takes a while.
const TIMEOUT: Duration = Duration::from_secs(3600);

fn request(url: &str, token: Option<&str>, method: &str, path: &str, body: &str) -> Result<String> {
    let address = url
        .strip_prefix("http://")
        .map(|a| a.trim_end_matches('/'))
        .filter(|a| !a.is_empty() && !a.contains(['/', '@', '\r', '\n', ' ']))
        .ok_or_else(|| Error::usage("the server is http://host:port"))?;
    let mut stream = TcpStream::connect(address)
        .map_err(|e| Error::io(format!("cannot connect to {address}: {e}")))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    let (head, body) =
        reply.split_once("\r\n\r\n").ok_or_else(|| Error::io("bad HTTP response"))?;
    let status = head.split(' ').nth(1).unwrap_or_default();
    if status != "200" {
        let code = match status {
            "400" => EXIT_USAGE,
            "404" => EXIT_NOT_FOUND,
            "409" => EXIT_CONFLICT,
            _ => EXIT_IO,
        };
        return Err(Error::new(code, format!("server answered {status}: {}", body.trim())));
    }
    let length = head.lines().find_map(|l| l.strip_prefix("Content-Length: "));
    if length.and_then(|n| n.parse().ok()) != Some(body.len()) {
        return Err(Error::io("truncated HTTP response"));
    }
    Ok(body.to_string())
}

fn compact(value: &Json) -> String {
    match value {
        Json::Null => "null".into(),
        Json::Bool(b) => b.to_string(),
        Json::Number(n) => n.clone(),
        Json::String(s) => s.clone(),
        Json::Array(items) => {
            format!("[{}]", items.iter().map(compact).collect::<Vec<_>>().join(", "))
        }
        Json::Object(map) => {
            let fields: Vec<_> =
                map.iter().map(|(k, v)| format!("{k}={}", compact(v))).collect();
            fields.join(" ")
        }
    }
}

pub fn run(args: &Args) -> Result<()> {
    let command = args.positional.get(2).map(String::as_str).unwrap_or_default();
    let mut flags = vec!["--bearer-token-file", "--json"];
    if command == "gc" {
        flags.extend(["--advance-epoch", "--horizon", "--compact"]);
    }
    args.allow(&flags)?;
    let (url, method, path, body) = match command {
        "stats" | "metrics" | "scrub" => {
            let [url, _] = args.exactly(1)?;
            match command {
                "stats" => (url, "GET", "/admin/stats", String::new()),
                "metrics" if args.has("--json") => {
                    return Err(Error::usage("metrics is text; for JSON use stats --json"))
                }
                "metrics" => (url, "GET", "/metrics", String::new()),
                _ => (url, "POST", "/admin/scrub", String::new()),
            }
        }
        "backup" => {
            let [url, _, name] = args.exactly(1)?;
            (url, "POST", "/admin/backup", format!("{{\"dst_dir\":{}}}", json_string(name)))
        }
        "gc" => {
            let [url, _] = args.exactly(1)?;
            let mut fields = vec![format!("\"advance_epoch\":{}", args.has("--advance-epoch"))];
            if let Some(depth) = args.value::<u32>("--horizon")? {
                fields.push(format!("\"horizon\":{depth}"));
            }
            if let Some(ratio) = args.value::<f64>("--compact")? {
                if !(0.0..=1.0).contains(&ratio) {
                    return Err(Error::usage("--compact takes a ratio between 0 and 1"));
                }
                fields.push(format!("\"compact_max_live_ratio\":{ratio}"));
            }
            (url, "POST", "/admin/gc", format!("{{{}}}", fields.join(",")))
        }
        _ => {
            return Err(Error::usage(
                "usage: rocaos remote-admin <http://host:port> <stats|metrics|scrub|backup|gc>",
            ))
        }
    };
    let token = read_token(args)?;
    let reply = request(url, token.as_deref(), method, path, &body)?;
    if command == "metrics" {
        return emit(reply.as_bytes());
    }
    let Some(json @ Json::Object(map)) = &Json::parse(&reply) else {
        return Err(Error::io("the server did not answer with a JSON object"));
    };
    if args.has("--json") {
        line(&reply)?;
    } else {
        for (key, value) in map {
            line(format!("{key}: {}", compact(value)))?;
        }
    }
    // A scrub or a backup that found damage.
    if json.get("ok") == Some(&Json::Bool(false)) {
        return Err(Error::new(EXIT_CORRUPTION, "corruption: the scrub found damage"));
    }
    Ok(())
}
