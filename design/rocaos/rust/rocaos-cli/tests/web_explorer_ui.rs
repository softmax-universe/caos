//! The web explorer of `rocaos serve`, next to unmodified `git` on the same address.

use std::{
    cell::Cell,
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
};

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");
const TOKEN: &str = "test-token";
const EVIL: &str = "<script>alert(1)<!--\"'&";
const CSP: &str = "content-security-policy: default-src 'none'; style-src 'unsafe-inline'; \
                   img-src 'self' data:; form-action 'self'\r\n";

struct Sandbox(PathBuf, Cell<u64>);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("rocaos_ui_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("token"), format!("{TOKEN}\n")).unwrap();
        let t = Sandbox(dir, Cell::new(1_700_000_000));
        t.git(&["init", "-q", "-b", "main"]);
        t
    }

    fn run(&self, program: &str, cwd: &str, args: &[&str]) -> String {
        let exe = if program == "git" && Path::new("/usr/bin/git").is_file() {
            "/usr/bin/git"
        } else {
            program
        };
        let time = format!("{} +0100", self.1.get());
        let out = Command::new(exe)
            .args(args)
            .current_dir(self.0.join(cwd))
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", EVIL.replace(['<', '>'], "") + "&amp")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_AUTHOR_DATE", &time)
            .env("GIT_COMMITTER_NAME", "c")
            .env("GIT_COMMITTER_EMAIL", "c@example.com")
            .env("GIT_COMMITTER_DATE", &time)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{program} {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    fn git(&self, args: &[&str]) -> String {
        self.run("git", "src", args)
    }

    fn rocaos(&self, args: &[&str]) -> String {
        self.run(ROCAOS, "", args)
    }

    fn write(&self, name: &str, data: impl AsRef<[u8]>) {
        let path = self.0.join("src").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        self.1.set(self.1.get() + 60);
        self.git(&["add", "-A", "--", ".", ":!vendor"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }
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
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(": "))
    }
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
        let end = reply.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&reply[..end + 2]).into_owned();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        let head = head
            .lines()
            .map(|l| match l.split_once(':') {
                Some((name, value)) => format!("{}:{value}\r\n", name.to_ascii_lowercase()),
                None => format!("{l}\r\n"),
            })
            .collect();
        Reply { status, head, body: reply[end + 4..].to_vec() }
    }

    /// A page: checked for the policy and for nothing that could run or be loaded.
    fn page(&self, path: &str, status: u16, headers: &str) -> String {
        let reply = self.send("GET", path, headers, "");
        let text = reply.text();
        assert_eq!(reply.status, status, "{path}: {text}");
        assert!(reply.head.contains(CSP), "{path}: {}", reply.head);
        assert_eq!(reply.header("x-content-type-options"), Some("nosniff"), "{path}");
        assert_eq!(reply.header("content-type"), Some("text/html; charset=utf-8"), "{path}");
        for bad in ["<script", "<!--", "<img", "<link", "src=", "href=\"http", "href=\"//"] {
            assert!(!text.contains(bad), "{path} has {bad}: {text}");
        }
        text
    }

    fn get(&self, path: &str) -> String {
        self.page(path, 200, "")
    }
}

fn has(page: &str, wanted: &[&str]) {
    for w in wanted {
        assert!(page.contains(w), "no {w:?} in {page}");
    }
}

/// Percent encoding of everything, so that the tests do not share the server's encoder.
fn q(s: &str) -> String {
    s.bytes().map(|b| format!("%{b:02X}")).collect()
}

#[test]
fn pages_show_a_repository_and_escape_all_of_it() {
    let t = Sandbox::new("pages");
    t.write("README.md", format!("# Title\n{EVIL}\n"));
    t.write("dir/a b+c.txt", "one\ntwo\nthree\n");
    t.write(EVIL, format!("{EVIL}\n"));
    t.write("bin", b"\x00\x01<script>");
    let gitlink = format!("160000,{},vendor/sub", "1".repeat(40));
    t.git(&["update-index", "--add", "--cacheinfo", &gitlink]);
    let base = t.commit("one");
    t.write("dir/a b+c.txt", "one\n2\nthree\n");
    t.write("new", format!("{EVIL}\n"));
    let head = t.commit(&format!("subject {EVIL}\n\nbody {EVIL}"));
    t.git(&["tag", "-a", "-m", "release", "v1"]);
    // Characters Git allows in a ref name.
    t.git(&["branch", "<img/x\"'&", &base]);
    t.rocaos(&["init", "store"]);
    t.rocaos(&["import-git", "src", "store"]);
    let readme = t.git(&["rev-parse", "HEAD:README.md"]);
    t.rocaos(&["workspace", "create", "store", "<b>ws"]);
    t.rocaos(&["workspace", "put", "store", "<b>ws", "only/<i>", "100644", &readme]);
    let server = Server::start(&t, &[]);

    for path in ["/", "/ui", "/ui/"] {
        let home = server.get(path);
        has(&home, &[
            &format!("git clone http://{}/", server.address),
            "rocaos sync pull",
            "Branches (2)",
            "Tags (1)",
            "&lt;img/x&quot;&#39;&amp;</a>",
            "&lt;b&gt;ws",
            "LtHash1024",
            "slab segments",
            ".ridx indexes",
            "physical bytes",
            "/archive?ref=refs/heads/main&amp;format=tar.gz",
        ]);
        assert!(!home.contains("<b>"), "{home}");
    }

    let tree = server.get("/ui/tree");
    has(&tree, &[
        "100644",
        "&lt;script&gt;alert(1)&lt;!--&quot;&#39;&amp;</a>",
        "href=\"/ui/tree?ref=HEAD&amp;path=dir\"",
        "<h3>README.md</h3><pre class=box># Title\n&lt;script&gt;",
    ]);
    let vendor = server.get("/ui/tree?ref=main&path=vendor");
    has(&vendor, &["160000", "<span class=badge>gitlink</span>", &"1".repeat(40)]);
    let dir = server.get("/ui/tree?ref=main&path=dir");
    has(&dir, &["href=\"/ui/blob?ref=main&amp;path=dir/a%20b%2Bc.txt\"", "12 B"]);
    let tagged = server.get(&format!("/ui/tree?ref={}", q("<img/x\"'&")));
    has(&tagged, &["README.md"]);

    let file = "/ui/blob?ref=main&path=dir/a%20b%2Bc.txt";
    has(&server.get(file), &[
        &t.git(&["rev-parse", "HEAD:dir/a b+c.txt"]),
        "12 bytes",
        "<tr id=\"L2\"><td><a class=mono href=\"#L2\">2</a></td><td><pre>2</pre>",
        "&amp;raw=1\">Raw</a>",
    ]);
    let raw = server.send("GET", &format!("{file}&raw=1"), "", "");
    assert_eq!((raw.status, raw.body.as_slice()), (200, &b"one\n2\nthree\n"[..]));
    assert_eq!(raw.header("content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(raw.header("x-content-type-options"), Some("nosniff"));
    assert!(raw.head.contains(CSP));
    let evil = server.get(&format!("/ui/blob?path={}", q(EVIL)));
    has(&evil, &["<pre>&lt;script&gt;alert(1)&lt;!--&quot;&#39;&amp;</pre>"]);
    let binary = server.get("/ui/blob?path=bin");
    has(&binary, &["Binary file, not shown", "Download"]);
    assert!(!binary.contains("alert") && !binary.contains('\0'));
    let raw = server.send("GET", "/ui/blob?path=bin&raw=1", "", "");
    assert_eq!(raw.body, b"\x00\x01<script>");
    assert_eq!(raw.header("content-type"), Some("application/octet-stream"));
    assert_eq!(raw.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(raw.header("content-disposition"), Some("attachment; filename=\"bin\""));

    let log = server.get("/ui/log?ref=main");
    has(&log, &[
        &format!("href=\"/ui/diff?commit={head}\""),
        &format!("href=\"/ui/tree?ref={base}\""),
        "2023-11-14T23:15:20+01:00",
        "subject &lt;script&gt;",
        "body &lt;script&gt;",
        "&amp;amp &lt;a@example.com&gt;",
    ]);
    assert!(!log.contains("shallow boundary"));
    let one = server.get("/ui/log?limit=1");
    has(&one, &["href=\"/ui/log?ref=HEAD&amp;limit=2\">More"]);
    assert!(!one.contains(&base));

    let diff = server.get(&format!("/ui/diff?commit={head}"));
    has(&diff, &[
        "2 files changed",
        "<span class=plus>+2</span> <span class=bad>-1</span>",
        "<span class=hunk>@@ ",
        "<span class=del>-two</span>",
        "<span class=add>+2</span>",
        "<span class=add>+&lt;script&gt;",
        "<span class=meta>+++ b/new</span>",
    ]);
    let root = server.get(&format!("/ui/diff?commit={base}"));
    has(&root, &["5 files changed", "new file mode 100644", "Binary files /dev/null and b/bin"]);
    let range = server.get(&format!("/ui/diff?base={base}&head=v1"));
    has(&range, &["2 files changed"]);
    let workspace = server.get("/ui/diff?base_workspace=%3Cb%3Ews&head=main");
    has(&workspace, &["workspace &lt;b&gt;ws → main", "only/&lt;i&gt;", "deleted"]);
    assert!(!workspace.contains("<i>"));
    let both = "/ui/diff?base_workspace=%3Cb%3Ews&head_workspace=%3Cb%3Ews";
    has(&server.get(both), &["0 files changed"]);
    let listed = server.get("/ui/tree?workspace=%3Cb%3Ews&path=only");
    has(&listed, &["&lt;i&gt;</a>"]);
    let inside = server.get("/ui/blob?workspace=%3Cb%3Ews&path=only/%3Ci%3E");
    has(&inside, &["# Title"]);

    for (path, status) in [
        ("/ui/tree?ref=%3Cscript%3E", 404),
        ("/ui/tree?path=%3Cscript%3E", 404),
        ("/ui/tree?workspace=%3Cscript%3E", 404),
        ("/ui/tree?ref=HEAD&workspace=x", 400),
        ("/ui/blob?path=dir", 400),
        ("/ui/log?limit=%3Cscript%3E", 400),
        ("/ui/diff?base=HEAD", 400),
        ("/ui/diff?commit=HEAD&base=HEAD", 400),
    ] {
        server.page(path, status, "");
    }
    assert_eq!(server.send("POST", "/ui/tree", "", "").status, 405);
    let login = server.send("GET", "/ui/login", "", "");
    assert_eq!((login.status, login.header("location")), (303, Some("/")));

    // Git on the very same address, also below a path that looks like a page.
    let url = format!("http://{}/", server.address);
    t.run("git", "", &["clone", "-q", &url, "clone"]);
    assert_eq!(t.run("git", "clone", &["rev-parse", "HEAD"]), head);
    t.run("git", "clone", &["fsck", "--full"]);
    t.run("git", "", &["clone", "-q", &format!("{url}ui/tree"), "clone2"]);
}

#[test]
fn the_log_and_commit_pages_mark_the_horizon() {
    let t = Sandbox::new("horizon");
    for i in 0..4 {
        t.write("f", format!("{i}\n"));
        t.commit(&format!("c{i}"));
    }
    t.rocaos(&["init", "store"]);
    t.rocaos(&["import-git", "src", "store"]);
    t.rocaos(&["gc", "store", "--horizon", "1"]);
    let server = Server::start(&t, &[]);
    let log = server.get("/ui/log");
    assert_eq!(log.matches("shallow boundary").count(), 1, "{log}");
    let kept = t.git(&["rev-parse", "HEAD~1"]);
    has(&log, &[&kept, "commit horizon pruned"]);
    // The pruned commit is not listed.
    assert_eq!(log.matches("<pre class=box>").count(), 2, "{log}");
    let diff = server.get(&format!("/ui/diff?commit={kept}"));
    has(&diff, &["shallow boundary", "was pruned", "new file mode"]);
}

#[test]
fn the_token_guards_the_pages_and_a_cookie_only_reads() {
    let t = Sandbox::new("auth");
    t.write("f", "secret content\n");
    let head = t.commit("secret message");
    t.rocaos(&["init", "store"]);
    t.rocaos(&["import-git", "src", "store"]);
    let server = Server::start(&t, &["--bearer-token-file", "token"]);

    let pages = ["/", "/ui", "/ui/tree", "/ui/blob?path=f", "/ui/log", "/ui/diff?commit=HEAD"];
    for path in pages {
        let refused = server.page(path, 401, "");
        has(&refused, &["action=\"/ui/login\""]);
        assert!(!refused.contains("secret"), "{refused}");
        server.page(path, 401, "Cookie: rocaos_session=\r\n");
        server.page(path, 401, &format!("Cookie: rocaos_session={TOKEN}\r\n"));
        server.page(path, 200, &format!("Authorization: Bearer {TOKEN}\r\n"));
    }
    let form = server.page("/ui/blob?path=f&x=\"><b>", 401, "");
    assert!(!form.contains("<b>"), "{form}");

    let urlencoded = "Content-Type: application/x-www-form-urlencoded\r\n";
    let wrong = server.send("POST", "/ui/login", urlencoded, "token=nope&next=%2F");
    assert_eq!((wrong.status, wrong.header("set-cookie")), (401, None));
    let big = format!("token={}", "a".repeat(9000));
    assert_eq!(server.send("POST", "/ui/login", urlencoded, &big).status, 413);
    for elsewhere in ["//evil.example", "http://evil.example", "/%5Cevil", "/a%0D%0AX:%20y"] {
        let body = format!("token={TOKEN}&next={elsewhere}");
        let reply = server.send("POST", "/ui/login", urlencoded, &body);
        assert_eq!((reply.status, reply.header("location")), (303, Some("/")), "{elsewhere}");
    }

    let body = format!("token={TOKEN}&next=%2Fui%2Fblob%3Fpath%3Df");
    let reply = server.send("POST", "/ui/login", urlencoded, &body);
    assert_eq!((reply.status, reply.header("location")), (303, Some("/ui/blob?path=f")));
    let set = reply.header("set-cookie").unwrap();
    assert!(set.ends_with("; Path=/; HttpOnly; SameSite=Strict"), "{set}");
    assert!(!set.contains(TOKEN), "{set}");
    let cookie = format!("Cookie: other=1; {}\r\n", set.split(';').next().unwrap());
    for path in pages {
        server.page(path, 200, &cookie);
    }
    let archive = "/archive?ref=main&format=tar.gz";
    assert_eq!(server.send("GET", archive, "", "").status, 401);
    assert_eq!(server.send("GET", archive, &cookie, "").status, 200);

    // Everything else still wants the header, cookie or not.
    let others = [
        "/info/refs?service=git-upload-pack",
        "/ref?name=refs/heads/main",
        "/log",
        "/tree",
        "/diff?base=HEAD&head=HEAD",
        "/metrics",
        "/admin/stats",
        "/stats",
    ];
    for path in others {
        assert_eq!(server.send("GET", path, &cookie, "").status, 401, "{path}");
    }
    let update = format!("name=refs/heads/x&new={head}");
    for path in ["/ref", "/git-receive-pack", "/sync", "/replicate", "/admin/gc"] {
        assert_eq!(server.send("POST", path, &cookie, &update).status, 401, "{path}");
    }
    let challenge = server.send("GET", "/info/refs?service=git-upload-pack", "", "");
    assert_eq!(challenge.header("www-authenticate"), Some("Basic realm=\"rocaos\""));

    let url = format!("http://git:{TOKEN}@{}/", server.address);
    t.run("git", "", &["clone", "-q", &url, "clone"]);
    assert_eq!(t.run("git", "clone", &["rev-parse", "HEAD"]), head);
}
