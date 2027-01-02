//! The self-hosted web explorer: `/`, `/ui/tree`, `/ui/blob`, `/ui/blame`, `/ui/log`,
//! `/ui/diff` and `/ui/search`. Pages are rendered here, load nothing from elsewhere and run no script; see
//! `docs/ROCAOS_WEB_EXPLORER.md`.
//!
//! Everything a repository holds is untrusted: it reaches a page only through [`escape`] and a
//! link only through [`encode`].

use std::{fmt::Write as _, fs::File, io::Read};

use rocaos_cli::{Error, Result};

use super::{
    authorized, decode, decode_bytes, field, form,
    http::{Request, Response},
    same, Daemon,
};

const CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; form-action 'self'";
/// The policy of `/ui/search` and `/ui/blame`, which show no images.
const TEXT_CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'";
const HTML: &str = "text/html; charset=utf-8";
const COOKIE: &str = "rocaos_session";
/// Cap of a login form: it is read before its sender is known.
const MAX_LOGIN: u64 = 8 << 10;

/// The routes answered here. They are matched whole: a Git remote under any of these as a path
/// prefix keeps its Smart-HTTP routes and their authentication.
pub fn serves(path: &str) -> bool {
    matches!(path, "/" | "/ui" | "/ui/" | "/ui/tree" | "/ui/blob" | "/ui/log" | "/ui/diff")
        || matches!(path, "/ui/login" | "/ui/search" | "/ui/blame")
}

// ---- authentication ----

pub struct Sessions {
    token: Option<String>,
    /// The cookie value of a logged-in browser: random, new with every start, not the token.
    session: String,
}

impl Sessions {
    pub fn new(token: Option<String>) -> Result<Sessions> {
        let mut session = String::new();
        if token.is_some() {
            let mut random = [0u8; 32];
            File::open("/dev/urandom")?.read_exact(&mut random)?;
            session = random.iter().map(|b| format!("{b:02x}")).collect();
        }
        Ok(Sessions { token, session })
    }

    fn has_session(&self, r: &Request) -> bool {
        r.header("cookie").is_some_and(|cookies| {
            cookies
                .split(';')
                .filter_map(|c| c.trim().split_once('='))
                .any(|(name, value)| name == COOKIE && same(value, &self.session))
        })
    }

    /// Refuses a request before its body is read. The cookie only reads: pages, the archives
    /// they link to, `/grep` and `/blame`. Everything else needs the `Authorization` header, as ever.
    pub fn gate(&self, r: &Request) -> Option<Response> {
        let reading = matches!(r.method.as_str(), "GET" | "HEAD");
        if r.path == "/ui/login" {
            let small = r.header("transfer-encoding").is_none()
                && r.header("content-encoding").is_none()
                && r.header("content-length")
                    .is_none_or(|n| n.parse::<u64>().is_ok_and(|n| n <= MAX_LOGIN));
            return (!small).then(|| Response::text(413, "login form too large"));
        }
        if r.path == "/healthz" || authorized(r, &self.token) {
            return None;
        }
        let api = matches!(r.path.as_str(), "/archive" | "/grep" | "/blame");
        if reading && (serves(&r.path) || api) && self.has_session(r) {
            return None;
        }
        if reading && serves(&r.path) {
            let next = match r.query.as_str() {
                "" => r.path.clone(),
                q => format!("{}?{q}", r.path),
            };
            return Some(policy(&r.path, login_page(401, &next, "")));
        }
        Some(Response::text(401, "authentication required"))
    }
}

/// A place on this server to go to after the login; anything else is the dashboard.
fn local(next: &str) -> &str {
    let safe = next.starts_with('/')
        && !next.starts_with("//")
        && next.bytes().all(|b| b.is_ascii_graphic() && b != b'\\');
    if safe {
        next
    } else {
        "/"
    }
}

fn login_page(status: u16, next: &str, error: &str) -> Response {
    let body = format!(
        "<h1>Log in</h1><p class=bad>{}</p>\
         <form method=post action=\"/ui/login\">\
         <input type=hidden name=next value=\"{}\">\
         <label>Bearer token <input type=password name=token required autofocus></label> \
         <button>Log in</button></form>",
        escape(error),
        escape(local(next)),
    );
    let mut response = page(status, "Log in", &body);
    if status == 401 {
        // Not `Basic`, so that a browser shows the form instead of its own dialog.
        response.headers.push(("WWW-Authenticate", "Bearer realm=\"rocaos\"".into()));
    }
    response
}

fn redirect(to: &str) -> Response {
    let mut response = secured(Response::new(303, HTML, Vec::new()));
    response.headers.push(("Location", to.into()));
    response
}

/// `/ui/login`: the form, and on `POST` the session cookie. `None` for other paths.
pub fn login(sessions: &Sessions, r: &Request) -> Option<Response> {
    if r.path != "/ui/login" {
        return None;
    }
    Some(match r.method.as_str() {
        "GET" | "HEAD" => match &sessions.token {
            Some(_) => login_page(200, "/", ""),
            None => redirect("/"),
        },
        "POST" => {
            let fields = std::str::from_utf8(&r.body).ok().and_then(|b| form(b).ok());
            let Some(fields) = fields else { return Some(login_page(400, "/", "Bad form.")) };
            let next = local(field(&fields, "next").unwrap_or("/"));
            match &sessions.token {
                None => redirect(next),
                Some(token) if field(&fields, "token").is_some_and(|t| same(t, token)) => {
                    let mut response = redirect(next);
                    let cookie = format!(
                        "{COOKIE}={}; Path=/; HttpOnly; SameSite=Strict",
                        sessions.session
                    );
                    response.headers.push(("Set-Cookie", cookie));
                    response
                }
                Some(_) => login_page(401, next, "Wrong token."),
            }
        }
        _ => secured(Response::text(405, "method not allowed")),
    })
}

// ---- HTML ----

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn show(bytes: &[u8]) -> String {
    escape(&String::from_utf8_lossy(bytes))
}

/// `value` of a query parameter. Only unreserved characters and `/` stay, so the result needs
/// no escaping inside an attribute.
fn encode(value: impl AsRef<[u8]>) -> String {
    let mut out = String::new();
    for &b in value.as_ref() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn secured(mut response: Response) -> Response {
    response.headers.extend([
        ("Content-Security-Policy", CSP.to_string()),
        ("X-Content-Type-Options", "nosniff".to_string()),
        ("X-Frame-Options", "DENY".to_string()),
        ("Referrer-Policy", "no-referrer".to_string()),
    ]);
    response
}

/// Puts the policy of the route on a page.
fn policy(path: &str, mut response: Response) -> Response {
    if matches!(path, "/ui/search" | "/ui/blame") {
        for (name, value) in &mut response.headers {
            if *name == "Content-Security-Policy" {
                *value = TEXT_CSP.to_string();
            }
        }
    }
    response
}

const STYLE: &str = "body{font:14px/1.45 system-ui,sans-serif;margin:0;color:#1f2328}\
header{background:#24292f;color:#fff;padding:.6em 1.2em}header a{color:#fff;font-weight:600}\
main{padding:0 1.2em 2em;max-width:80em;overflow-x:auto}a{color:#0969da;text-decoration:none}\
a:hover{text-decoration:underline}table{border-collapse:collapse;margin:.5em 0}\
td,th{border-bottom:1px solid #d8dee4;padding:.2em .8em;text-align:left;vertical-align:top}\
pre,code,.mono{font:12px/1.5 ui-monospace,monospace}pre{margin:0;white-space:pre-wrap;\
overflow-wrap:anywhere}pre.box{background:#f6f8fa;border:1px solid #d8dee4;padding:.8em}\
.code td{border:0;padding:0 .6em}.code td:first-child{text-align:right;user-select:none}\
.code td:first-child a{color:#8c959f}tr:target{background:#fff8c5}\
.badge{border:1px solid #bf8700;border-radius:1em;padding:0 .5em;font-size:12px;color:#7d4e00}\
.patch{border:1px solid #d8dee4;margin:1em 0}.patch span{display:block;white-space:pre-wrap;\
overflow-wrap:anywhere;padding:0 .6em}.add{background:#dafbe1}.del{background:#ffebe9}\
.hunk{background:#ddf4ff;color:#57606a}.meta{background:#f6f8fa;font-weight:600}\
.plus{color:#1a7f37}.bad{color:#cf222e}header form{display:inline;margin-left:2em}\
mark{background:#fff8c5;color:inherit;outline:1px solid #d4a72c}";

/// A whole page; `body` is HTML.
fn page(status: u16, title: &str, body: &str) -> Response {
    let html = format!(
        "<!doctype html>\n<html lang=en><head><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <title>{} · rocaos</title><style>{STYLE}</style></head>\
         <body><header><a href=\"/\">rocaos</a>\
         <form method=\"GET\" action=\"/ui/search\">\
         <input type=search name=q placeholder=\"Search code\" aria-label=\"Search code\" required> \
         <button>Search</button></form></header><main>{body}</main></body></html>\n",
        escape(title)
    );
    secured(Response::new(status, HTML, html))
}

// ---- requests ----

/// The decoded query.
struct Query(Vec<(String, String)>, Vec<u8>);

impl Query {
    /// `path` is kept as bytes; every other parameter is text.
    fn parse(query: &str) -> Result<Query> {
        let (mut fields, mut path) = (Vec::new(), Vec::new());
        for pair in query.split('&').filter(|s| !s.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match decode(key)?.as_str() {
                "path" => path = decode_bytes(value)?,
                key => fields.push((key.to_string(), decode(value)?)),
            }
        }
        Ok(Query(fields, path))
    }

    /// An empty value counts as none.
    fn get(&self, key: &str) -> Option<&str> {
        field(&self.0, key).filter(|v| !v.is_empty())
    }
}

/// Answers one UI route; errors become pages.
pub fn handle(d: &Daemon, r: &Request) -> Response {
    if !matches!(r.method.as_str(), "GET" | "HEAD") {
        return secured(Response::text(405, "method not allowed"));
    }
    let answer = Query::parse(&r.query).and_then(|q| match r.path.as_str() {
        "/ui/tree" => browse::tree(d, &q),
        "/ui/blob" => browse::blob(d, &q),
        "/ui/blame" => blame::page(d, &q),
        "/ui/log" => history::log(d, &q),
        "/ui/diff" => history::diff(d, &q),
        "/ui/search" => search::page(d, &q),
        _ => dashboard::page(d, r.header("host")),
    });
    let response = answer.unwrap_or_else(|e: Error| {
        let status = match e.code {
            1 => 404,
            2 => 400,
            4 => 409,
            6 => 422,
            _ => 500,
        };
        page(status, "Error", &format!("<h1>Error {status}</h1><p class=bad>{}</p>",
            escape(&e.message)))
    });
    policy(&r.path, response)
}

mod blame;
mod browse;
mod dashboard;
mod history;
mod search;
