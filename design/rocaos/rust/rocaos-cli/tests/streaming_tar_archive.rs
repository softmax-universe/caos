//! `rocaos archive` and `GET /archive` against `git archive` and the system `tar`.

use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
};

use rocaos_cli::codec;

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");
const TOKEN: &str = "test-token";

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("rocaos_tar_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("token"), format!("{TOKEN}\n")).unwrap();
        Sandbox(fs::canonicalize(dir).unwrap())
    }

    fn path(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }

    fn run(&self, program: &str, cwd: &str, args: &[&str]) -> Output {
        let program = if program == "git" && Path::new("/usr/bin/git").is_file() {
            "/usr/bin/git"
        } else {
            program
        };
        let mut c = Command::new(program);
        c.args(args)
            .current_dir(self.path(cwd))
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        for who in ["AUTHOR", "COMMITTER"] {
            c.env(format!("GIT_{who}_NAME"), "t").env(format!("GIT_{who}_EMAIL"), "t@example.com");
        }
        c.stdin(Stdio::null()).output().unwrap()
    }

    fn bytes(&self, program: &str, cwd: &str, args: &[&str]) -> Vec<u8> {
        let out = self.run(program, cwd, args);
        assert!(
            out.status.success(),
            "{program} {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    }

    fn ok(&self, program: &str, cwd: &str, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.bytes(program, cwd, args)).trim_end().to_string()
    }

    fn git(&self, args: &[&str]) -> String {
        self.ok("git", "src", args)
    }

    fn read(&self, p: &str) -> Vec<u8> {
        fs::read(self.path(p)).unwrap()
    }

    /// `rocaos archive store <args>`, to standard output.
    fn archive(&self, args: &[&str]) -> Vec<u8> {
        let mut all = vec!["archive", "store"];
        all.extend_from_slice(args);
        all.push("-");
        self.bytes(ROCAOS, "", &all)
    }
}

fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// A directory path of more than 120 characters.
fn deep() -> String {
    ["nested-directory-number"; 6].join("/")
}

/// A Git repository `src` with every kind of entry, imported into `store`.
fn fixture(t: &Sandbox, format: &str) {
    let object_format = format!("--object-format={format}");
    t.ok("git", "", &["init", "-q", "-b", "main", &object_format, "src"]);
    let write = |name: &str, data: &[u8]| {
        let path = t.path("src").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    };
    write("README", b"hello\n");
    write("empty", b"");
    // Bytewise, `a-b` < `a.txt` < `a/` < `a0`.
    for name in ["a/x", "a-b", "a.txt", "a0", "\u{fc}ml\u{e4}ut file"] {
        write(name, name.as_bytes());
    }
    write(&format!("{}/leaf.txt", deep()), b"deep\n");
    write(&"n".repeat(180), b"long name\n");
    // Exactly at and just past the limit of the `ustar` name field.
    write(&"e".repeat(100), b"100\n");
    write(&"f".repeat(101), b"101\n");
    write("bin/tool", b"#!/bin/sh\necho tool\n");
    write("big/noise.bin", &noise(700_000));
    write("big/text.txt", &b"a line that repeats itself\n".repeat(20_000));
    fs::set_permissions(
        t.path("src/bin/tool"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    std::os::unix::fs::symlink("../README", t.path("src/bin/readme-link")).unwrap();
    std::os::unix::fs::symlink(format!("{}/leaf.txt", deep()), t.path("src/long-link")).unwrap();
    t.git(&["add", "-A"]);
    let gitlink = "1".repeat(if format == "sha1" { 40 } else { 64 });
    t.git(&["update-index", "--add", "--cacheinfo", &format!("160000,{gitlink},vendor/sub")]);
    t.git(&["commit", "-qm", "one"]);
    t.git(&["tag", "-a", "-m", "release", "v1"]);
    t.ok(ROCAOS, "", &["init", "store"]);
    t.ok(ROCAOS, "", &["import-git", "src", "store"]);
}

#[derive(Debug, PartialEq)]
struct Member {
    path: String,
    kind: u8,
    executable: bool,
    link: String,
    data: Vec<u8>,
    mode: u64,
    owner_and_time: [u64; 3],
}

/// Reads `ustar` with PAX headers, checking checksums and the end of the archive.
fn parse(tar: &[u8]) -> Vec<Member> {
    let text = |f: &[u8]| {
        String::from_utf8(f.split(|&b| b == 0).next().unwrap().to_vec()).unwrap()
    };
    let octal = |f: &[u8]| u64::from_str_radix(text(f).trim(), 8).unwrap_or(0);
    let mut members = Vec::new();
    let mut pax = BTreeMap::new();
    let mut at = 0;
    assert_eq!(tar.len() % 10240, 0);
    loop {
        let h = &tar[at..at + 512];
        at += 512;
        if h.iter().all(|&b| b == 0) {
            assert!(tar[at..].len() >= 512 && tar[at..].iter().all(|&b| b == 0));
            return members;
        }
        let sum: u64 = (0..512).map(|i| if (148..156).contains(&i) { 32 } else { h[i].into() }).sum();
        assert_eq!(sum, octal(&h[148..156]), "checksum");
        assert_eq!(&h[257..263], b"ustar\0");
        let size = octal(&h[124..136]) as usize;
        let data = tar[at..at + size].to_vec();
        at += size.div_ceil(512) * 512;
        match h[156] {
            b'x' => {
                let mut rest = &data[..];
                while !rest.is_empty() {
                    let space = rest.iter().position(|&b| b == b' ').unwrap();
                    let len: usize = text(&rest[..space]).parse().unwrap();
                    let record = std::str::from_utf8(&rest[space + 1..len - 1]).unwrap();
                    let (key, value) = record.split_once('=').unwrap();
                    pax.insert(key.to_string(), value.to_string());
                    rest = &rest[len..];
                }
            }
            // git's global header holds the commit id.
            b'g' => {}
            kind => {
                let mut path = text(&h[..100]);
                let prefix = text(&h[345..500]);
                if !prefix.is_empty() {
                    path = format!("{prefix}/{path}");
                }
                let mode = octal(&h[100..108]);
                members.push(Member {
                    path: pax.remove("path").unwrap_or(path),
                    kind,
                    executable: kind == b'0' && mode & 0o100 != 0,
                    link: pax.remove("linkpath").unwrap_or_else(|| text(&h[157..257])),
                    data,
                    mode,
                    owner_and_time: [&h[108..116], &h[116..124], &h[136..148]].map(octal),
                });
                pax.clear();
            }
        }
    }
}

/// Our archive holds what `git archive` of `rev` holds (less the directory of the gitlink),
/// in the same order, byte for byte.
fn assert_like_git(t: &Sandbox, ours: &[u8], rev: &str, prefix: &str) {
    let prefix_arg = format!("--prefix={prefix}");
    let theirs = t.bytes("git", "src", &["archive", "--format=tar", &prefix_arg, rev]);
    let gitlink = format!("{prefix}vendor/sub/");
    let theirs: Vec<Member> = parse(&theirs).into_iter().filter(|m| m.path != gitlink).collect();
    let ours = parse(ours);
    let content = |m: &Member| (m.path.clone(), m.kind, m.executable, m.link.clone());
    assert_eq!(
        ours.iter().map(content).collect::<Vec<_>>(),
        theirs.iter().map(content).collect::<Vec<_>>()
    );
    for (a, b) in ours.iter().zip(&theirs) {
        assert!(a.data == b.data, "content of {}", a.path);
    }
    for m in &ours {
        let mode = match m.kind {
            b'5' => 0o755,
            b'2' => 0o777,
            _ if m.executable => 0o755,
            _ => 0o644,
        };
        assert_eq!((m.mode, m.owner_and_time), (mode, [0; 3]), "{}", m.path);
    }
}

#[test]
fn archives_match_git_and_extract() {
    let t = Sandbox::new("git");
    fixture(&t, "sha1");
    let head = t.git(&["rev-parse", "HEAD"]);
    let tree = t.git(&["rev-parse", "HEAD^{tree}"]);

    t.ok(ROCAOS, "", &["archive", "store", "main", "out.tar"]);
    t.ok(ROCAOS, "", &["archive", "store", "main", "out.tar.gz"]);
    let tar = t.read("out.tar");
    let gz = t.read("out.tar.gz");
    assert_like_git(&t, &tar, "HEAD", "");
    assert!(gz.len() < tar.len() && gz.starts_with(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0]));
    assert!(codec::gzip_decompress(&gz, tar.len()).as_ref() == Some(&tar));
    assert!(t.bytes("gzip", "", &["-dc", "out.tar.gz"]) == tar);
    let members = parse(&tar);
    assert!(members.iter().any(|m| m.path.len() > 120 && m.path.ends_with("leaf.txt")));
    assert!(members.iter().any(|m| m.executable && m.path == "bin/tool"));
    assert!(members.iter().any(|m| m.kind == b'2' && m.link.len() > 100));
    assert!(!members.iter().any(|m| m.path.starts_with("vendor/sub")));

    // Every name of the same tree gives the same bytes.
    for name in ["HEAD", "refs/heads/main", "heads/main", "v1", &head, &tree] {
        assert!(t.archive(&[name]) == tar, "{name}");
    }
    assert!(t.archive(&["main", "--format", "tar.gz"]) == gz);
    t.ok(ROCAOS, "", &["archive", "store", "main", "as.tgz"]);
    assert!(t.read("as.tgz") == gz);
    t.ok(ROCAOS, "", &["archive", "store", "main", "forced.tar.gz", "--format", "tar"]);
    assert!(t.read("forced.tar.gz") == tar);

    let prefixed = t.archive(&["main", "--prefix", "pkg-1.0/"]);
    assert_like_git(&t, &prefixed, "HEAD", "pkg-1.0/");
    assert!(t.archive(&["main", "--prefix", "pkg-1.0"]) == prefixed);
    // A prefix that makes even short names need PAX headers.
    let long = format!("{}/{}/", "p".repeat(70), "q".repeat(70));
    assert_like_git(&t, &t.archive(&["main", "--prefix", &long]), "HEAD", &long);

    // The system tar extracts both to the tree git would.
    for dir in ["from-tar", "from-gz", "from-git"] {
        fs::create_dir(t.path(dir)).unwrap();
    }
    t.ok("tar", "from-tar", &["-xf", "../out.tar"]);
    t.ok("tar", "from-gz", &["-xzf", "../out.tar.gz"]);
    t.git(&["archive", "-o", "../git.tar", "HEAD"]);
    t.ok("tar", "from-git", &["-xf", "../git.tar"]);
    fs::remove_dir(t.path("from-git/vendor/sub")).unwrap();
    fs::remove_dir(t.path("from-git/vendor")).unwrap();
    // `vendor/` itself is a directory of the tree, so it stays in ours.
    for dir in ["from-tar", "from-gz"] {
        fs::remove_dir(t.path(dir).join("vendor")).unwrap();
        t.ok("git", "", &["diff", "--no-index", "--exit-code", "from-git", dir]);
        let mode = fs::metadata(t.path(dir).join("bin/tool")).unwrap().permissions();
        assert!(std::os::unix::fs::PermissionsExt::mode(&mode) & 0o100 != 0);
        assert!(fs::symlink_metadata(t.path(dir).join("long-link")).unwrap().is_symlink());
    }

    // Failures leave existing files alone and no partial ones.
    fs::write(t.path("keep.tar"), "keep").unwrap();
    let blob = t.git(&["rev-parse", "HEAD:README"]);
    for (args, code) in [
        (vec!["nope"], 1),
        (vec!["refs/rocaos/catalog"], 1),
        (vec![blob.as_str()], 2),
        (vec!["main", "--prefix", "../up"], 2),
        (vec!["main", "--prefix", "/abs"], 2),
        (vec!["main", "--format", "zip"], 2),
        (vec!["--workspace", "nope"], 1),
    ] {
        let mut all = vec!["archive", "store"];
        all.extend(&args);
        all.push("keep.tar");
        let out = t.run(ROCAOS, "", &all);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        assert_eq!(t.read("keep.tar"), b"keep");
    }
    let partial = fs::read_dir(&t.0)
        .unwrap()
        .any(|e| e.unwrap().file_name().to_string_lossy().contains(".partial-"));
    assert!(!partial);
}

#[test]
fn sha256_store() {
    let t = Sandbox::new("sha256");
    fixture(&t, "sha256");
    let tar = t.archive(&["main"]);
    assert_like_git(&t, &tar, "HEAD", "");
    assert!(t.archive(&["v1", "--sha256"]) == tar);
    assert!(t.archive(&[&t.git(&["rev-parse", "HEAD"])]) == tar);
}

/// Puts the files of the index of `src` into the workspace `ws`, `vendor/sub` included.
fn fill_workspace(t: &Sandbox) {
    t.ok(ROCAOS, "", &["workspace", "create", "store", "ws"]);
    let staged = t.bytes("git", "src", &["ls-files", "-s", "-z"]);
    for line in String::from_utf8(staged).unwrap().split_terminator('\0') {
        let (meta, path) = line.split_once('\t').unwrap();
        let mut fields = meta.split(' ');
        let (mode, oid) = (fields.next().unwrap(), fields.next().unwrap());
        t.ok(ROCAOS, "", &["workspace", "put", "store", "ws", path, mode, oid]);
    }
}

#[test]
fn live_workspace() {
    let t = Sandbox::new("ws");
    fixture(&t, "sha1");
    fill_workspace(&t);
    t.ok(ROCAOS, "", &["archive", "store", "--workspace", "ws", "ws.tar"]);
    assert_like_git(&t, &t.read("ws.tar"), "HEAD", "");
    t.ok(ROCAOS, "", &["archive", "store", "--workspace", "ws", "ws.tar.gz", "--prefix", "w/"]);
    let plain = t.bytes("gzip", "", &["-dc", "ws.tar.gz"]);
    assert_like_git(&t, &plain, "HEAD", "w/");

    // The workspace is read as it is now, without a commit or a ref.
    fs::write(t.path("new"), "new content\n").unwrap();
    let oid = t.ok(ROCAOS, "", &["hash-object", "-w", "store", "new"]);
    t.ok(ROCAOS, "", &["workspace", "put", "store", "ws", "README", "100644", &oid]);
    let members = parse(&t.archive(&["--workspace", "ws"]));
    let readme = members.iter().find(|m| m.path == "README").unwrap();
    assert_eq!(readme.data, b"new content\n");
}

struct Server {
    child: Child,
    http: String,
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
        let http = line.strip_prefix("rocaos serve HTTP ").unwrap().to_string();
        thread::spawn(move || lines.for_each(|l| eprintln!("server: {}", l.unwrap_or_default())));
        Server { child, http }
    }

    /// The status, the head and the body, unchunked.
    fn get(&self, request: &str, token: Option<&str>) -> (u16, String, Vec<u8>) {
        let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
        let mut s = TcpStream::connect(&self.http).unwrap();
        s.write_all(format!("{request}\r\nHost: x\r\n{auth}\r\n").as_bytes()).unwrap();
        let mut input = BufReader::new(s);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(input.read_line(&mut head).unwrap() > 0, "no response: {head}");
        }
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        let header = |name: &str| {
            head.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(": ").map(str::to_string))
        };
        let mut body = Vec::new();
        if request.starts_with("HEAD") {
        } else if header("Transfer-Encoding").is_some() {
            loop {
                let mut size = String::new();
                input.read_line(&mut size).unwrap();
                let size = usize::from_str_radix(size.trim_end(), 16).expect("truncated body");
                let mut chunk = vec![0; size + 2];
                input.read_exact(&mut chunk).unwrap();
                assert_eq!(&chunk[size..], b"\r\n");
                if size == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..size]);
            }
        } else if let Some(length) = header("Content-Length") {
            body.resize(length.parse().unwrap(), 0);
            input.read_exact(&mut body).unwrap();
        } else {
            input.read_to_end(&mut body).unwrap();
        }
        (status, head, body)
    }

    fn archive(&self, query: &str) -> (u16, String, Vec<u8>) {
        self.get(&format!("GET /archive?{query} HTTP/1.1"), Some(TOKEN))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn streaming_over_http() {
    let t = Sandbox::new("http");
    fixture(&t, "sha1");
    fill_workspace(&t);
    let tar = t.archive(&["main"]);
    let gz = t.archive(&["main", "--format", "tar.gz", "--prefix", "src/"]);
    let server = Server::start(&t, &["--bearer-token-file", "token"]);

    for token in [None, Some("wrong")] {
        assert_eq!(server.get("GET /archive?ref=main HTTP/1.1", token).0, 401);
    }
    let (status, head, body) = server.archive("ref=main");
    assert_eq!(status, 200, "{head}");
    assert!(head.contains("Content-Type: application/x-tar\r\n"));
    assert!(head.contains("Transfer-Encoding: chunked\r\n") && !head.contains("Content-Length"));
    assert!(body == tar);
    assert_like_git(&t, &body, "HEAD", "");

    let (status, head, body) = server.archive("ref=refs%2Ftags%2Fv1&format=tar.gz&prefix=src%2F");
    assert_eq!(status, 200);
    assert!(head.contains("Content-Type: application/gzip\r\n"));
    assert!(body == gz);

    let (status, _, body) = server.archive("workspace=ws");
    assert_eq!(status, 200);
    assert!(body == tar);

    // HTTP/1.0 has no chunks: the body ends with the connection.
    let (status, head, body) = server.get("GET /archive?ref=main HTTP/1.0", Some(TOKEN));
    assert!(status == 200 && !head.contains("Transfer-Encoding") && body == tar);
    let (status, _, body) = server.get("HEAD /archive?ref=main HTTP/1.1", Some(TOKEN));
    assert!(status == 200 && body.is_empty());

    for (query, expected) in [
        ("ref=nope", 404),
        ("workspace=nope", 404),
        ("", 400),
        ("ref=main&workspace=ws", 400),
        ("ref=main&format=zip", 400),
        ("ref=main&prefix=..%2F", 400),
        ("ref=main&prefx=a", 400),
    ] {
        assert_eq!(server.archive(query).0, expected, "{query}");
    }

    // Keep-alive goes on after a streamed response.
    let mut s = TcpStream::connect(&server.http).unwrap();
    let auth = format!("Authorization: Bearer {TOKEN}\r\n");
    let requests = format!(
        "GET /archive?ref=main HTTP/1.1\r\n{auth}\r\n\
         GET /healthz HTTP/1.1\r\nConnection: close\r\n\r\n"
    );
    s.write_all(requests.as_bytes()).unwrap();
    let mut reply = Vec::new();
    s.read_to_end(&mut reply).unwrap();
    assert!(reply.ends_with(b"{\"ok\":true}"));

    // A ref pushed to the running server is served.
    fs::write(t.path("src/README"), "second\n").unwrap();
    t.git(&["commit", "-qam", "two"]);
    let url = format!("http://u:{TOKEN}@{}/", server.http);
    t.git(&["push", "-q", &url, "main"]);
    assert_like_git(&t, &server.archive("ref=main").2, "HEAD", "");

    // Without a token file the endpoint is as open as the rest of the server.
    drop(server);
    let open = Server::start(&t, &[]);
    assert_eq!(open.get("GET /archive?ref=v1 HTTP/1.1", None).0, 200);
}
