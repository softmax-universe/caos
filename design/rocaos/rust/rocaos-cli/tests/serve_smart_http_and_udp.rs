//! `rocaos serve` end to end: unmodified `git` over HTTP and `rocaos://host:port`, the object
//! and ref endpoints, bearer tokens and the reliable UDP workspace push.

use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");
const HELPER: &str = env!("CARGO_BIN_EXE_git-remote-rocaos");

fn git_bin() -> &'static str {
    if Path::new("/usr/bin/git").is_file() {
        "/usr/bin/git"
    } else {
        "git"
    }
}

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("rocaos_serve_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Sandbox(dir)
    }

    fn path(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }

    fn run(&self, program: &str, cwd: &str, args: &[&str]) -> Output {
        let bin = Path::new(HELPER).parent().unwrap().to_path_buf();
        let old = env::var_os("PATH").unwrap_or_default();
        let path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&old))).unwrap();
        let program = if program == "git" { git_bin() } else { program };
        let mut c = Command::new(program);
        c.args(args)
            .current_dir(self.path(cwd))
            .env("PATH", path)
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        for proxy in ["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"] {
            c.env_remove(proxy);
        }
        for who in ["AUTHOR", "COMMITTER"] {
            c.env(format!("GIT_{who}_NAME"), "t").env(format!("GIT_{who}_EMAIL"), "t@example.com");
        }
        c.stdin(Stdio::null()).output().unwrap()
    }

    fn ok(&self, program: &str, cwd: &str, args: &[&str]) -> String {
        let out = self.run(program, cwd, args);
        assert!(
            out.status.success(),
            "{program} {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    fn git(&self, cwd: &str, args: &[&str]) -> String {
        self.ok("git", cwd, args)
    }

    fn git_fails(&self, cwd: &str, args: &[&str]) -> String {
        let out = self.run("git", cwd, args);
        assert!(!out.status.success(), "git {args:?} unexpectedly succeeded");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn write(&self, file: &str, data: impl AsRef<[u8]>) {
        let path = self.path(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn commit(&self, repo: &str, file: &str, data: impl AsRef<[u8]>, message: &str) -> String {
        self.write(&format!("{repo}/{file}"), data);
        self.git(repo, &["add", "-A"]);
        self.git(repo, &["commit", "-qm", message]);
        self.git(repo, &["rev-parse", "HEAD"])
    }

    fn fsck(&self, repo: &str) {
        self.git(repo, &["fsck", "--full"]);
    }
}

/// A running `rocaos serve`. Its `PATH` only holds a `git` that records being run, and a
/// monitor records any child process it ever has.
struct Server {
    child: Child,
    http: String,
    udp: String,
    children: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    trap: PathBuf,
}

impl Server {
    fn start(t: &Sandbox, args: &[&str]) -> Server {
        let trap = t.path("git-was-run");
        t.write("trap/git", format!("#!/bin/sh\n: > '{}'\nexit 1\n", trap.display()));
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        fs::set_permissions(t.path("trap/git"), mode).unwrap();
        let mut child = Command::new(ROCAOS)
            .args(["serve", "store", "--http", "127.0.0.1:0"])
            .args(args)
            .current_dir(&t.0)
            .env("PATH", t.path("trap"))
            .env("GIT_EXEC_PATH", t.path("trap"))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let mut address = |prefix: &str| {
            let line = lines.next().expect("server exited").unwrap();
            line.strip_prefix(prefix).unwrap_or_else(|| panic!("{line}")).to_string()
        };
        let http = address("rocaos serve HTTP ");
        let udp =
            if args.contains(&"--udp") { address("rocaos serve UDP ") } else { String::new() };
        thread::spawn(move || lines.for_each(|l| eprintln!("server: {}", l.unwrap_or_default())));

        let children = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, done, pid) = (children.clone(), stop.clone(), child.id());
        thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                for task in
                    fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten()
                {
                    let list = fs::read_to_string(task.path().join("children")).unwrap_or_default();
                    seen.fetch_add(list.split_whitespace().count(), Ordering::SeqCst);
                }
                thread::sleep(Duration::from_millis(1));
            }
        });
        Server { child, http, udp, children, stop, trap }
    }

    fn url(&self) -> String {
        format!("http://{}/", self.http)
    }

    /// One request on its own connection: status and body.
    fn request(&self, method: &str, path: &str, headers: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut s = TcpStream::connect(&self.http).unwrap();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{headers}\
             Content-Length: {}\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body).unwrap();
        let mut reply = Vec::new();
        s.read_to_end(&mut reply).unwrap();
        let text = String::from_utf8_lossy(&reply);
        let status = text.split(' ').nth(1).unwrap().parse().unwrap();
        let start = reply.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        (status, reply[start..].to_vec())
    }

    fn assert_ran_no_subprocess(&self) {
        assert_eq!(self.children.load(Ordering::SeqCst), 0, "rocaos serve had a child process");
        assert!(!self.trap.exists(), "rocaos serve ran git");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// No Git-style loose object (`ab/cdef...`) and only a handful of files.
fn assert_no_loose_objects(store: &Path) {
    let entries: Vec<_> = fs::read_dir(store).unwrap().map(|e| e.unwrap()).collect();
    assert!(entries.iter().all(|e| e.path().is_file()), "{entries:?}");
    assert!(entries.len() < 12, "{entries:?}");
}

#[test]
fn git_over_http_and_rocaos_host_port() {
    let t = Sandbox::new("git");
    t.ok(ROCAOS, "", &["init", "store"]);
    let server = Server::start(&t, &[]);
    let url = server.url();

    t.git("", &["clone", "-q", &url, "empty"]);
    t.git("", &["init", "-q", "-b", "main", "a"]);
    t.commit("a", "dir/file", "one\n", "one");
    // Incompressible and over git's post buffer: a chunked request.
    t.commit("a", "big", noise(1, 3 << 20), "big");
    t.git("a", &["push", "-q", &url, "main"]);
    t.git("", &["clone", "-q", &url, "clone_b"]);
    t.fsck("clone_b");
    assert_eq!(t.git("clone_b", &["rev-parse", "HEAD"]), t.git("a", &["rev-parse", "HEAD"]));
    assert_eq!(t.git("clone_b", &["symbolic-ref", "HEAD"]), "refs/heads/main");

    // Many commits make the next negotiation take several rounds, with gzip request bodies.
    for i in 0..80 {
        t.git("a", &["commit", "-q", "--allow-empty", "-m", &format!("c{i}")]);
    }
    let head = t.commit("a", "dir/file", "two\n", "two");
    t.git("a", &["push", "-q", &url, "main"]);
    t.git("clone_b", &["pull", "-q", "--ff-only"]);
    assert_eq!(t.git("clone_b", &["rev-parse", "HEAD"]), head);
    t.fsck("clone_b");

    // Both sides have commits the other lacks; a stale push is refused.
    let theirs = t.commit("a", "from_a", "a\n", "a");
    t.git("a", &["push", "-q", &url, "main"]);
    t.commit("clone_b", "from_b", "b\n", "b");
    assert!(t.git_fails("clone_b", &["push", "origin", "main"]).contains("rejected"));
    t.git("clone_b", &["pull", "-q", "--no-rebase", "--no-edit"]);
    t.git("clone_b", &["merge-base", "--is-ancestor", &theirs, "HEAD"]);
    t.git("clone_b", &["push", "-q", "origin", "main"]);
    let merged = t.git("clone_b", &["rev-parse", "HEAD"]);
    t.fsck("clone_b");

    // Branches and tags.
    t.git("clone_b", &["tag", "light"]);
    t.git("clone_b", &["tag", "-a", "v1", "-m", "v1"]);
    t.git("clone_b", &["push", "-q", "origin", "main:feature", "light", "v1"]);
    let refs = t.git("a", &["ls-remote", &url]);
    for name in ["HEAD", "refs/heads/feature", "refs/tags/light", "refs/tags/v1^{}"] {
        assert!(refs.contains(name), "{refs}");
    }
    assert!(t.git_fails("clone_b", &["push", "origin", "main:feature/x"]).contains("conflict"));
    t.git("a", &["fetch", "-q", "--tags", &url]);
    assert_eq!(t.git("a", &["cat-file", "-t", "v1"]), "tag");
    t.fsck("a");
    t.git("clone_b", &["push", "-q", "origin", ":feature", ":light"]);
    let refs = t.git("a", &["ls-remote", &url]);
    assert!(!refs.contains("feature") && !refs.contains("light"), "{refs}");

    // The remote helper reaches the same server, with or without a path prefix.
    let remote = format!("rocaos://{}/", server.http);
    t.git("", &["clone", "-q", &remote, "clone_c"]);
    t.fsck("clone_c");
    assert_eq!(t.git("clone_c", &["rev-parse", "HEAD"]), merged);
    let pushed = t.commit("clone_c", "from_c", "c\n", "c");
    t.git("clone_c", &["push", "-q", "origin", "main"]);
    let prefixed = format!("rocaos://{}/team/repo", server.http);
    t.git("", &["clone", "-q", &prefixed, "clone_d"]);
    assert_eq!(t.git("clone_d", &["rev-parse", "HEAD"]), pushed);
    t.fsck("clone_d");

    assert_no_loose_objects(&t.path("store"));
    server.assert_ran_no_subprocess();

    // What was acknowledged survives a kill, and local commands see the same refs.
    drop(server);
    assert_eq!(t.ok(ROCAOS, "", &["refs", "get", "store", "refs/heads/main"]), pushed);
    t.ok(ROCAOS, "", &["fsck", "store"]);
}

fn pkt(line: &str) -> Vec<u8> {
    format!("{:04x}{line}", line.len() + 4).into_bytes()
}

#[test]
fn object_and_ref_endpoints() {
    let t = Sandbox::new("api");
    t.ok(ROCAOS, "", &["init", "store"]);
    // An unreachable blob, tombstoned before the server starts.
    t.write("dropped", "dropped\n");
    let dropped = t.ok(ROCAOS, "", &["hash-object", "-w", "store", "dropped"]);
    t.ok(ROCAOS, "", &["gc", "store", "--advance-epoch"]);
    t.ok(ROCAOS, "", &["gc", "store", "--stage1"]);
    let server = Server::start(&t, &[]);
    assert_eq!(server.request("HEAD", &format!("/object/{dropped}"), "", b"").0, 410);
    let get = |path: &str| server.request("GET", path, "", b"");
    let post = |path: &str, body: &[u8]| server.request("POST", path, "", body);
    assert_eq!(get("/healthz").0, 200);

    let blob = "ce013625030ba8dba906f756967f9e9ca394464a";
    assert_eq!(post("/object/", b"blob 6\0hello\n"), (200, format!("{blob}\n").into_bytes()));
    assert_eq!(get(&format!("/object/{blob}")), (200, b"blob 6\0hello\n".to_vec()));
    assert_eq!(server.request("HEAD", &format!("/object/{blob}"), "", b"").0, 200);
    let missing = "1".repeat(40);
    assert_eq!(server.request("HEAD", &format!("/object/{missing}"), "", b"").0, 404);
    assert_eq!(post("/object/", b"blob 9\0hello\n").0, 400);

    // Compare-and-swap, as JSON and as a form.
    let name = "refs/tags/blob";
    let create = format!("{{\"name\":\"{name}\",\"new\":\"{blob}\",\"old\":null}}");
    assert_eq!(post("/ref", create.as_bytes()).0, 200);
    assert_eq!(post("/ref", create.as_bytes()).0, 409);
    assert_eq!(get(&format!("/ref?name={name}")), (200, format!("{blob}\n").into_bytes()));
    assert_eq!(post("/ref", format!("name=refs%2Fheads%2Fx&new={blob}").as_bytes()).0, 400);
    assert_eq!(post("/ref", format!("name={name}&new=&old={blob}").as_bytes()).0, 200);
    assert_eq!(get(&format!("/ref?name={name}")).0, 404);
    let (status, stats) = get("/stats");
    assert!(status == 200 && stats.starts_with(b"{\"ok\":true,"), "{status}");

    // A damaged pack and a commit whose tree is absent are reported, and move no ref.
    let commit =
        format!("tree {missing}\nauthor a <a@b> 1 +0000\ncommitter a <a@b> 1 +0000\n\nm\n");
    let id = String::from_utf8(
        Command::new(ROCAOS)
            .args(["hash-object", "-t", "commit", "store"])
            .arg({
                t.write("commit", &commit);
                t.path("commit")
            })
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let id = id.trim();
    t.git("", &["init", "-q", "src"]);
    let written = t.git("src", &["hash-object", "-w", "-t", "commit", "--literally", "../commit"]);
    assert_eq!(written, id);
    t.write("list", format!("{id}\n"));
    let pack = Command::new(git_bin())
        .args(["pack-objects", "--stdout", "-q"])
        .current_dir(t.path("src"))
        .stdin(fs::File::open(t.path("list")).unwrap())
        .output()
        .unwrap()
        .stdout;
    let command = format!("{} {id} refs/heads/bad\0report-status\n", "0".repeat(40));
    let mut damaged = pack.clone();
    *damaged.last_mut().unwrap() ^= 1;
    for (pack, why) in [(pack, "missing object"), (damaged, "checksum")] {
        let body = [pkt(&command), b"0000".to_vec(), pack].concat();
        let (status, report) = post("/git-receive-pack", &body);
        let report = String::from_utf8_lossy(&report);
        assert_eq!(status, 200);
        assert!(report.contains("unpack ") && report.contains(why), "{report}");
        assert!(report.contains("ng refs/heads/bad "), "{report}");
    }
    assert_eq!(get("/ref?name=refs/heads/bad").0, 404);
    server.assert_ran_no_subprocess();
}

#[test]
fn bearer_token_guards_everything_but_health() {
    let t = Sandbox::new("auth");
    t.ok(ROCAOS, "", &["init", "store"]);
    t.write("token", "s3cret-token\n");
    let server = Server::start(&t, &["--bearer-token-file", "token"]);
    assert_eq!(server.request("GET", "/healthz", "", b"").0, 200);
    for path in ["/stats", "/info/refs?service=git-upload-pack", "/ref?name=refs/heads/main"] {
        assert_eq!(server.request("GET", path, "", b"").0, 401, "{path}");
    }
    assert_eq!(server.request("POST", "/object/", "", b"blob 0\0").0, 401);
    let bearer = |token: &str| format!("Authorization: Bearer {token}\r\n");
    assert_eq!(server.request("GET", "/stats", &bearer("wrong"), b"").0, 401);
    assert_eq!(server.request("GET", "/stats", &bearer("s3cret-token"), b"").0, 200);

    t.git_fails("", &["clone", "-q", &server.url(), "no"]);
    let wrong = format!("http://user:wrong@{}/", server.http);
    t.git_fails("", &["clone", "-q", &wrong, "no"]);
    let url = format!("http://user:s3cret-token@{}/", server.http);
    t.git("", &["clone", "-q", &url, "yes"]);
    t.commit("yes", "f", "x\n", "x");
    t.git("yes", &["push", "-q", "origin", "HEAD:main"]);
    let remote = format!("rocaos://user:s3cret-token@{}/", server.http);
    t.git("", &["clone", "-q", &remote, "again"]);
    t.fsck("again");
    server.assert_ran_no_subprocess();
}

#[test]
fn udp_workspace_push_becomes_a_clonable_branch() {
    let t = Sandbox::new("udp");
    t.ok(ROCAOS, "", &["init", "store"]);
    t.ok(ROCAOS, "", &["init", "local"]);
    let secret = "07".repeat(32);
    let lease = |epoch: u32| {
        t.write(
            "leases.json",
            format!(
                "{{\"leases\":[{{\"grant_id\":7,\"epoch\":{epoch},\"workspace_id\":\"job\",\
                 \"secret_hex\":\"{secret}\"}}]}}"
            ),
        );
    };
    lease(1);
    let server = Server::start(&t, &["--udp", "[::1]:0", "--lease-file", "leases.json"]);

    let ws = |args: &[&str]| t.ok(ROCAOS, "", &[&["workspace"], args].concat());
    ws(&["create", "local", "job"]);
    let put = |path: &str, data: &[u8]| {
        t.write("blob", data);
        let oid = t.ok(ROCAOS, "", &["hash-object", "-w", "local", "blob"]);
        ws(&["put", "local", "job", path, "100644", &oid]);
    };
    let mut large: Vec<u8> =
        (0..).flat_map(|i| format!("line {i}\n").into_bytes()).take(24 << 10).collect();
    put("small.txt", b"inline\n");
    put("src/large.txt", &large);
    put("gone.txt", b"to be deleted\n");

    let push = |epoch: &str| {
        let out = t.run(
            ROCAOS,
            "",
            &[
                "workspace",
                "push-udp",
                "local",
                "job",
                &server.udp,
                "--grant",
                "7",
                "--epoch",
                epoch,
                "--secret-hex",
                &secret,
            ],
        );
        let log = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{log}");
        (String::from_utf8_lossy(&out.stdout).trim().to_string(), log)
    };
    let check = |root: &str, clone: &str| {
        assert_eq!(root, ws(&["checkpoint", "local", "job"]));
        let (status, tree) = server.request("GET", &format!("/object/{root}"), "", b"");
        assert!(status == 200 && tree.starts_with(b"tree "), "{status}");
        t.git("", &["clone", "-q", &server.url(), clone]);
        t.fsck(clone);
        assert_eq!(t.git(clone, &["rev-parse", "HEAD^{tree}"]), root);
    };
    let (first, log) = push("1");
    assert!(log.contains("3 of 3 files (0 as deltas)"), "{log}");
    check(&first, "one");
    assert_eq!(fs::read(t.path("one/src/large.txt")).unwrap(), large);

    lease(2);
    large[12_000..12_006].copy_from_slice(b"edited");
    put("src/large.txt", &large);
    ws(&["rm", "local", "job", "gone.txt"]);
    let (second, log) = push("2");
    assert!(log.contains("1 of 2 files (1 as deltas)"), "{log}");
    check(&second, "two");
    assert_eq!(fs::read(t.path("two/src/large.txt")).unwrap(), large);
    // The second seal continues the first one's branch.
    assert_eq!(t.git("two", &["rev-parse", "HEAD~1^{tree}"]), first);
    assert_no_loose_objects(&t.path("store"));

    // A client that lost its memory of the last push still converges.
    lease(3);
    ws(&["create", "local", "fresh"]);
    t.ok(ROCAOS, "", &["refs", "delete", "local", "refs/udp-pushed/job"]);
    ws(&["rm", "local", "job", "small.txt"]);
    let (third, _) = push("3");
    check(&third, "three");
    server.assert_ran_no_subprocess();

    // A restarted server does not issue a sealed epoch again.
    drop(server);
    let server = Server::start(&t, &["--udp", "[::1]:0", "--lease-file", "leases.json"]);
    let out = t.run(
        ROCAOS,
        "",
        &[
            "workspace",
            "push-udp",
            "local",
            "job",
            &server.udp,
            "--grant",
            "7",
            "--epoch",
            "3",
            "--secret-hex",
            &secret,
        ],
    );
    assert_eq!(out.status.code(), Some(5), "{}", String::from_utf8_lossy(&out.stderr));
}
