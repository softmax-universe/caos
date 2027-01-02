//! `rocaos grep`, `GET /grep` and `/ui/search` against unmodified `git grep`.

use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
};

use rocaos_cli::json::Json;

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");
const TOKEN: &str = "test-token";
const EVIL: &str = "<img src=x onerror=alert(1)>\"'&";
const CSP: &str = "content-security-policy: default-src 'none'; style-src 'unsafe-inline'; \
                   form-action 'self'; frame-ancestors 'none'\r\n";

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("rocaos_grep_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("token"), format!("{TOKEN}\n")).unwrap();
        let t = Sandbox(dir);
        t.git(&["init", "-q", "-b", "main"]);
        t
    }

    fn run(&self, program: &str, cwd: &str, args: &[&str]) -> Output {
        let program = if program == "git" && Path::new("/usr/bin/git").is_file() {
            "/usr/bin/git"
        } else {
            program
        };
        Command::new(program)
            .args(args)
            .current_dir(self.0.join(cwd))
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// The standard output of a command that has to end with `code`.
    fn output(&self, program: &str, cwd: &str, args: &[&str], code: i32) -> String {
        let out = self.run(program, cwd, args);
        assert_eq!(
            out.status.code(),
            Some(code),
            "{program} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn git(&self, args: &[&str]) -> String {
        self.output("git", "src", args, 0)
    }

    fn rocaos(&self, args: &[&str]) -> String {
        self.output(ROCAOS, "", args, 0)
    }

    fn grep(&self, args: &[&str]) -> String {
        let all = [&["grep", "store"], args].concat();
        self.rocaos(&all)
    }

    fn json(&self, args: &[&str]) -> Json {
        Json::parse(&self.grep(args)).expect("JSON")
    }

    fn write(&self, name: &str, data: impl AsRef<[u8]>) {
        let path = self.0.join("src").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn commit(&self) {
        self.git(&["add", "-A", "--", ".", ":!vendor"]);
        self.git(&["commit", "-q", "-m", "c"]);
    }

    fn import(&self) {
        self.rocaos(&["init", "store"]);
        self.rocaos(&["import-git", "src", "store"]);
    }

    fn oid(&self, name: &str) -> String {
        self.git(&["rev-parse", name]).trim().to_string()
    }

    /// `git grep` in a commit, without the commit in front of the paths.
    fn git_grep(&self, options: &[&str], pattern: &str, path: &str) -> String {
        let mut args = vec!["-c", "core.quotePath=false", "grep", "--no-color", "-I"];
        args.extend_from_slice(options);
        args.extend(["-e", pattern, "HEAD"]);
        if !path.is_empty() {
            args.extend(["--", path]);
        }
        let out = self.run("git", "src", &args);
        assert!(matches!(out.status.code(), Some(0 | 1)), "git grep {pattern:?}");
        String::from_utf8_lossy(&out.stdout)
            .split_inclusive('\n')
            .map(|l| l.strip_prefix("HEAD:").unwrap_or(l))
            .collect()
    }
}

/// A tree with repeated files and directories, a binary, a symlink and a gitlink.
fn fixture(name: &str) -> Sandbox {
    let t = Sandbox::new(name);
    let code = "use std;\n\nfn alpha_one(x: u32) {\n    // Alpha12 beta345 gamma\n    \
                let word = \"a.b*c\";\n}\n\nfn beta() {}\nsword words word_ word\n\
                foooo fo f\n\ttab 42 end\n\n\n\n\n\n\n\nlast alpha_one without newline";
    t.write("lib/a.rs", code);
    t.write("lib/sub/b.rs", "fn gamma() {}\nalpha12\n-dash- {x} [y] (z) a+b\n");
    t.write("copy/a.rs", code);
    t.write("copy/sub/b.rs", "fn gamma() {}\nalpha12\n-dash- {x} [y] (z) a+b\n");
    t.write("lib.txt", "alpha in a file that sorts before lib/\n");
    t.write("lib0", "alpha after lib/\n");
    t.write("bin", b"alpha\0alpha_one\n");
    std::os::unix::fs::symlink("alpha_one", t.0.join("src/link")).unwrap();
    let gitlink = format!("160000,{},vendor/sub", "1".repeat(40));
    t.git(&["update-index", "--add", "--cacheinfo", &gitlink]);
    t.commit();
    t.import();
    t
}

#[test]
fn text_output_is_that_of_git_grep() {
    let t = fixture("parity");
    let regexes = [
        "alpha",
        "^fn [a-z_]+\\(",
        "(alpha|beta)[0-9]{2,3}",
        "\\bword\\b",
        "\\w+_one",
        "fo+ ",
        "fo?o?$",
        "a\\.b\\*c",
        "[[:digit:]]{2} +end",
        "^[^a-z]*[{[(]",
        "(o|oo)+ f",
        "lpha_one([^a-z]|$)",
        "a.b",
        "\\{x\\}",
        "no such thing",
    ];
    let compare = |ours: &[&str], theirs: &[&str], pattern: &str, path: &str| {
        let expected = t.git_grep(theirs, pattern, path);
        let mut args = vec!["grep", "store"];
        args.extend_from_slice(ours);
        args.extend(["--", pattern, "HEAD"]);
        if !path.is_empty() {
            args.push(path);
        }
        let code = i32::from(expected.is_empty());
        assert_eq!(t.output(ROCAOS, "", &args, code), expected, "{args:?}");
    };
    for pattern in regexes {
        compare(&["-n"], &["-E", "-n"], pattern, "");
        compare(&[], &["-E"], pattern, "");
    }
    for pattern in ["ALPHA", "Beta[0-9]", "[^A]lpha"] {
        compare(&["-n", "-i"], &["-E", "-n", "-i"], pattern, "");
        compare(&["--line-number", "--ignore-case"], &["-E", "-n", "-i"], pattern, "");
    }
    for pattern in ["a.b*c", "[y]", "(z) a+b", "-dash-", "{x}", ""] {
        compare(&["-n", "-F"], &["-F", "-n"], pattern, "");
    }
    // In a file that ends in a newline, `git grep` also finds `^$` behind it: a line that is
    // not there. This one does not end in one.
    compare(&["-n"], &["-E", "-n"], "^$", "lib/a.rs");
    compare(&["-n", "-C", "2"], &["-E", "-n", "-C", "2"], "^$", "lib/a.rs");
    compare(&["-n", "--fixed-strings", "-i"], &["-F", "-n", "-i"], "A.B*C", "");
    for context in ["1", "2", "5", "40"] {
        for pattern in ["alpha", "word", "gamma", "last"] {
            compare(&["-n", "-C", context], &["-E", "-n", "-C", context], pattern, "");
        }
        compare(&["--context", context], &["-E", "-C", context], "beta", "");
    }
    for path in ["lib", "lib/", "lib/sub", "lib/sub/b.rs", "copy", "lib.txt", "nothing"] {
        compare(&["-n"], &["-E", "-n"], "alpha", path);
        compare(&["-n", "-C", "1"], &["-E", "-n", "-C", "1"], "alpha", path);
    }
    compare(&["-n", "--max-count", "2"], &["-n", "--max-count", "2"], "alpha", "");
    compare(&["-n", "--max-count", "1", "-C", "3"], &["-n", "--max-count", "1", "-C", "3"],
        "alpha", "");

    // Binary files are passed over unless asked for.
    let plain = t.grep(&["-n", "alpha"]);
    assert!(!plain.contains("bin:") && !plain.contains("link:"), "{plain}");
    for flag in ["-a", "--text"] {
        let all = t.grep(&["-n", flag, "alpha"]);
        assert!(all.starts_with("bin:1:alpha\0alpha_one\n"), "{all:?}");
    }

    // A ref, a tag, a commit and a tree name the same files.
    t.git(&["tag", "-a", "-m", "r", "v1"]);
    t.rocaos(&["import-git", "src", "store"]);
    for name in ["main", "refs/heads/main", "v1", &t.oid("HEAD"), &t.oid("HEAD^{tree}")] {
        assert_eq!(t.grep(&["-n", "alpha", name]), plain, "{name}");
    }
    for (args, code) in [
        (vec!["("], 2),
        (vec!["a", "no-such-ref"], 1),
        (vec!["a", "HEAD", "lib", "more"], 2),
        (vec!["a", "--max-count", "x"], 2),
        (vec![], 2),
    ] {
        let all = [vec!["grep", "store"], args].concat();
        assert_eq!(t.output(ROCAOS, "", &all, code), "");
    }
}

fn list<'a>(json: &'a Json, key: &str) -> &'a [Json] {
    json.get(key).and_then(Json::array).unwrap_or_else(|| panic!("no {key} in {json:?}"))
}

fn places(json: &Json) -> Vec<String> {
    list(json, "matches")
        .iter()
        .map(|m| {
            let path = m.get("path").and_then(Json::str).unwrap();
            format!("{path}:{}", m.get("line").and_then(Json::u64).unwrap())
        })
        .collect()
}

fn scanned(json: &Json) -> u64 {
    json.get("blobs_scanned").and_then(Json::u64).unwrap()
}

/// `path:line` of `git grep -n` output.
fn lines_of(output: &str) -> Vec<String> {
    output.lines().map(|l| l.splitn(3, ':').take(2).collect::<Vec<_>>().join(":")).collect()
}

#[test]
fn json_and_each_blob_once() {
    let t = fixture("json");
    let found = t.json(&["alpha", "--json"]);
    assert_eq!(places(&found), lines_of(&t.git_grep(&["-n"], "alpha", "")));
    // a.rs, b.rs (both twice), lib.txt, lib0 and bin; not the symlink or the gitlink.
    assert_eq!(scanned(&found), 5);
    assert_eq!(scanned(&t.json(&["alpha", "HEAD", "lib", "--json"])), 2);
    assert_eq!(scanned(&t.json(&["alpha", "HEAD", "copy/sub", "--json"])), 1);
    let first = &list(&found, "matches")[0];
    assert_eq!(first.get("path").and_then(Json::str), Some("copy/a.rs"));
    assert_eq!(first.get("oid").and_then(Json::str), Some(t.oid("HEAD:copy/a.rs").as_str()));
    assert_eq!(first.get("text").and_then(Json::str), Some("fn alpha_one(x: u32) {"));
    assert!(first.get("before").is_none());
    let context = t.json(&["^fn beta", "HEAD", "lib", "-C", "1", "--json"]);
    let m = &list(&context, "matches")[0];
    assert_eq!(list(m, "before")[0].get("line").and_then(Json::u64), Some(7));
    assert_eq!(list(m, "after")[0].get("line").and_then(Json::u64), Some(9));
    let none = t.output(ROCAOS, "", &["grep", "store", "zzz", "--json"], 1);
    assert!(none.starts_with("{\"matches\":[],\"truncated\":false,"), "{none}");
}

#[test]
fn a_live_workspace_with_mounts() {
    let t = fixture("workspace");
    let (a, b) = (t.oid("HEAD:lib/a.rs"), t.oid("HEAD:lib/sub/b.rs"));
    t.rocaos(&["workspace", "create", "store", "child"]);
    t.rocaos(&["workspace", "put", "store", "child", "b.rs", "100644", &b]);
    t.rocaos(&["workspace", "create", "store", "ws"]);
    t.rocaos(&["workspace", "put", "store", "ws", "z/a.rs", "100755", &a]);
    t.rocaos(&["workspace", "put", "store", "ws", "link", "120000", &b]);
    t.rocaos(&["workspace", "mount", "store", "ws", "m1", "child"]);
    t.rocaos(&["workspace", "mount", "store", "ws", "m2", "child"]);
    let found = t.json(&["gamma|alpha_one", "--workspace", "ws", "--json"]);
    assert_eq!(places(&found), ["m1/b.rs:1", "m2/b.rs:1", "z/a.rs:3", "z/a.rs:4", "z/a.rs:19"]);
    assert_eq!(scanned(&found), 2);
    let below = t.grep(&["-n", "gamma", "--workspace", "ws", "m2"]);
    assert_eq!(below, "m2/b.rs:1:fn gamma() {}\n");
    t.rocaos(&["workspace", "create", "store", "empty"]);
    t.output(ROCAOS, "", &["grep", "store", "a", "--workspace", "empty"], 1);
    t.output(ROCAOS, "", &["grep", "store", "a", "--workspace", "missing"], 1);
}

struct Server {
    child: Child,
    address: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Reply {
    status: u16,
    /// Lower-cased names, the values as sent.
    head: String,
    body: String,
}

impl Server {
    fn start(t: &Sandbox, args: &[&str]) -> Server {
        let mut child = Command::new(ROCAOS)
            .args(["serve", "store", "--http", "127.0.0.1:0"])
            .args(args)
            .current_dir(&t.0)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let line = lines.next().expect("server exited").unwrap();
        let address = line.strip_prefix("rocaos serve HTTP ").unwrap().to_string();
        thread::spawn(move || lines.for_each(|l| eprintln!("server: {}", l.unwrap_or_default())));
        Server { child, address }
    }

    fn send(&self, method: &str, path: &str, headers: &str, body: &str) -> Reply {
        let mut s = TcpStream::connect(&self.address).unwrap();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n{headers}\
             Content-Length: {}\r\n\r\n{body}",
            self.address,
            body.len()
        );
        s.write_all(request.as_bytes()).unwrap();
        let mut reply = Vec::new();
        s.read_to_end(&mut reply).unwrap();
        let reply = String::from_utf8_lossy(&reply).into_owned();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        let head = head
            .lines()
            .map(|l| match l.split_once(':') {
                Some((name, value)) => format!("{}:{value}\r\n", name.to_ascii_lowercase()),
                None => format!("{l}\r\n"),
            })
            .collect();
        Reply { status, head, body: body.to_string() }
    }

    fn grep(&self, query: &str) -> Json {
        let reply = self.send("GET", &format!("/grep?{query}"), "", "");
        assert_eq!(reply.status, 200, "{query}: {}", reply.body);
        Json::parse(&reply.body).expect("JSON")
    }

    /// A search page, checked for its headers and for nothing that could run or be loaded.
    fn page(&self, query: &str, status: u16, headers: &str) -> String {
        let reply = self.send("GET", &format!("/ui/search{query}"), headers, "");
        assert_eq!(reply.status, status, "{query}: {}", reply.body);
        assert!(reply.head.contains(CSP), "{}", reply.head);
        assert!(reply.head.contains("x-content-type-options: nosniff\r\n"), "{}", reply.head);
        assert!(reply.head.contains("x-frame-options: DENY\r\n"), "{}", reply.head);
        for bad in ["<script", "<img", "<link", "src=\"", "href=\"http"] {
            assert!(!reply.body.contains(bad), "{query} has {bad}: {}", reply.body);
        }
        reply.body
    }
}

fn truncated(json: &Json) -> bool {
    json.get("truncated") == Some(&Json::Bool(true))
}

/// Percent encoding of everything.
fn q(s: &str) -> String {
    s.bytes().map(|b| format!("%{b:02X}")).collect()
}

#[test]
fn get_grep() {
    let t = fixture("api");
    let long = format!("{}needle{}\n", "é".repeat(3000), "y".repeat(3000));
    t.write("long", long);
    t.commit();
    t.rocaos(&["import-git", "src", "store"]);
    t.rocaos(&["workspace", "create", "store", "ws"]);
    t.rocaos(&["workspace", "put", "store", "ws", "only", "100644", &t.oid("HEAD:lib0")]);
    let server = Server::start(&t, &[]);

    let all = server.grep("q=alpha");
    assert_eq!(places(&all), lines_of(&t.git_grep(&["-n"], "alpha", "")));
    assert!(!truncated(&all));
    let folded = server.grep("q=ALPHA&i=1&path=lib/&ref=main");
    assert_eq!(places(&folded), lines_of(&t.git_grep(&["-n", "-i"], "ALPHA", "lib")));
    let fixed = server.grep(&format!("q={}&fixed=1", q("a.b*c")));
    assert_eq!(places(&fixed), ["copy/a.rs:5", "lib/a.rs:5"]);
    let two = server.grep("q=alpha&limit=2");
    assert_eq!((places(&two).len(), truncated(&two)), (2, true));
    let exact = server.grep(&format!("q=alpha&limit={}", places(&all).len()));
    assert!(!truncated(&exact));
    assert_eq!(places(&server.grep("q=alpha&workspace=ws")), ["only:1"]);

    let cut = server.grep("q=needle");
    let hit = &list(&cut, "matches")[0];
    let text = hit.get("text").and_then(Json::str).unwrap();
    assert!(text.contains("needle") && text.len() <= 1000 && !text.contains('\u{fffd}'), "{text}");
    assert_eq!(hit.get("text_truncated"), Some(&Json::Bool(true)));

    for (query, status) in [
        ("", 400),
        ("q=", 400),
        ("q=%28", 400),
        ("q=a&i=2", 400),
        ("q=a&limit=x", 400),
        ("q=a&nope=1", 400),
        ("q=a&ref=HEAD&workspace=ws", 400),
        ("q=a&ref=nope", 404),
        ("q=a&workspace=nope", 404),
    ] {
        assert_eq!(server.send("GET", &format!("/grep?{query}"), "", "").status, status, "{query}");
    }
}

#[test]
fn the_search_page_escapes_and_highlights() {
    let t = Sandbox::new("page");
    t.write(EVIL, format!("first\nneedle {EVIL} needle\n"));
    t.write("dir/é.txt", "a é needle\n");
    t.commit();
    t.import();
    let server = Server::start(&t, &[]);

    let empty = server.page("", 200, "");
    assert!(empty.contains("<form method=\"GET\" action=\"/ui/search\">"), "{empty}");
    let found = server.page("?q=needle&ref=&path=", 200, "");
    let escaped = "&lt;img src=x onerror=alert(1)&gt;&quot;&#39;&amp;";
    for wanted in [
        "2 matching lines".to_string(),
        format!("<pre><mark>needle</mark> {escaped} <mark>needle</mark></pre>"),
        format!(">{escaped}</a></h3>"),
        format!("href=\"/ui/blob?ref=HEAD&amp;path={}#L2\"", encoded(EVIL)),
        "href=\"/ui/blob?ref=HEAD&amp;path=dir/%C3%A9.txt#L1\"".to_string(),
        "<pre>a é <mark>needle</mark></pre>".to_string(),
    ] {
        assert!(found.contains(&wanted), "no {wanted:?} in {found}");
    }
    // The link of a match opens the file at that line.
    let path = format!("/ui/blob?ref=HEAD&path={}", encoded(EVIL));
    assert!(server.send("GET", &path, "", "").body.contains("<tr id=\"L2\">"));
    // A pattern that matches half of a character highlights all of it.
    let half = server.page("?q=%5Cxc3", 200, "");
    assert!(half.contains("a <mark>é</mark> needle"), "{half}");
    // A hostile pattern is only ever text, also in an error.
    server.page(&format!("?q={}&fixed=1", q("\"><script>")), 200, "");
    let bad = server.page(&format!("?q={}", q("<script>(")), 400, "");
    assert!(bad.contains("bad pattern"), "{bad}");
    server.page("?q=a&ref=nope", 404, "");
    // Every page has the search bar.
    let home = server.send("GET", "/", "", "").body;
    assert!(home.contains("action=\"/ui/search\"><input type=search name=q"), "{home}");
}

fn encoded(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) => (b as char).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

#[test]
fn search_needs_the_token_or_the_cookie() {
    let t = Sandbox::new("auth");
    t.write("f", "secret content\n");
    t.commit();
    t.import();
    let server = Server::start(&t, &["--bearer-token-file", "token"]);
    let bearer = format!("Authorization: Bearer {TOKEN}\r\n");

    let refused = server.page("?q=secret", 401, "");
    assert!(refused.contains("action=\"/ui/login\"") && !refused.contains("secret content"));
    let api = server.send("GET", "/grep?q=secret", "", "");
    assert_eq!(api.status, 401);
    assert!(!api.body.contains("secret"));
    assert_eq!(server.send("GET", "/grep?q=secret", &bearer, "").status, 200);
    server.page("?q=secret", 200, &bearer);

    let login = server.send(
        "POST",
        "/ui/login",
        "Content-Type: application/x-www-form-urlencoded\r\n",
        &format!("token={TOKEN}"),
    );
    let set = login.head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap();
    let cookie = format!("Cookie: {}\r\n", set.split(';').next().unwrap());
    assert!(server.page("?q=secret", 200, &cookie).contains("<mark>secret</mark>"));
    assert_eq!(server.send("GET", "/grep?q=secret", &cookie, "").status, 200);
    assert_eq!(server.send("POST", "/grep?q=secret", &cookie, "").status, 401);
    assert_eq!(server.send("POST", "/ui/search", &cookie, "").status, 401);
}
