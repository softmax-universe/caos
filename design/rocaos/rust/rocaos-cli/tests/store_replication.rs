//! `rocaos replicate` end to end, checked with unmodified `git` against the replica.

use std::{
    env, fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::Duration,
};

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");
const HELPER: &str = env!("CARGO_BIN_EXE_git-remote-rocaos");

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("rocaos_repl_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Sandbox(dir)
    }

    fn path(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }

    fn command(&self, program: &str, cwd: &str) -> Command {
        let bin = Path::new(HELPER).parent().unwrap().to_path_buf();
        let old = env::var_os("PATH").unwrap_or_default();
        let path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&old))).unwrap();
        let program = match program {
            "git" if Path::new("/usr/bin/git").is_file() => "/usr/bin/git",
            "rocaos" => ROCAOS,
            other => other,
        };
        let mut c = Command::new(program);
        c.current_dir(self.path(cwd))
            .env("PATH", path)
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null());
        for proxy in ["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"] {
            c.env_remove(proxy);
        }
        for who in ["AUTHOR", "COMMITTER"] {
            c.env(format!("GIT_{who}_NAME"), "t").env(format!("GIT_{who}_EMAIL"), "t@example.com");
        }
        c
    }

    fn run(&self, program: &str, cwd: &str, args: &[&str]) -> Output {
        self.command(program, cwd).args(args).output().unwrap()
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

    fn rocaos(&self, args: &[&str]) -> String {
        self.ok("rocaos", "", args)
    }

    /// `replicate --json` of one cycle.
    fn replicate(&self, args: &[&str]) -> String {
        self.rocaos(&[&["replicate", "--json"], args].concat())
    }

    fn replicate_fails(&self, args: &[&str]) -> (i32, String) {
        let out = self.run("rocaos", "", &[&["replicate"], args].concat());
        assert!(!out.status.success(), "replicate {args:?} unexpectedly succeeded");
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    fn url(&self, store: &str) -> String {
        format!("rocaos://{}", self.path(store).display())
    }

    fn write(&self, file: &str, data: impl AsRef<[u8]>) {
        let path = self.path(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn commit(&self, repo: &str, file: &str, data: impl AsRef<[u8]>) -> String {
        self.write(&format!("{repo}/{file}"), data);
        self.git(repo, &["add", "-A"]);
        self.git(repo, &["commit", "-qm", "c"]);
        self.git(repo, &["rev-parse", "HEAD"])
    }

    /// A clone of the replica holds exactly `tip` and passes `git fsck --full`.
    fn failover(&self, url: &str, clone: &str, tip: &str) {
        self.git("", &["clone", "-q", url, clone]);
        assert_eq!(self.git(clone, &["rev-parse", "HEAD"]), tip);
        self.git(clone, &["fsck", "--full"]);
    }

    fn step_id(&self, store: &str, ws: &str) -> String {
        self.rocaos(&["workspace", "step-id", store, ws])
    }
}

fn number(json: &str, key: &str) -> u64 {
    let rest = json.split(&format!("\"{key}\":")).nth(1).expect(key);
    rest.split([',', '}']).next().unwrap().parse().unwrap()
}

/// Incompressible bytes.
fn noise(len: usize, mut seed: u64) -> Vec<u8> {
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect()
}

struct Server {
    child: Child,
    url: String,
}

impl Server {
    fn start(t: &Sandbox, store: &str, extra: &[&str]) -> Server {
        let mut child = t
            .command("rocaos", "")
            .args(["serve", store, "--http", "127.0.0.1:0"])
            .args(extra)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        stderr.read_line(&mut line).unwrap();
        let address = line.trim().strip_prefix("rocaos serve HTTP ").expect(&line).to_string();
        thread::spawn(move || {
            let _ = stderr.read_to_end(&mut Vec::new());
        });
        Server { child, url: format!("http://{address}") }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn local_to_local_sends_only_what_is_missing() {
    let t = Sandbox::new("local");
    t.rocaos(&["init", "src"]);
    t.git("", &["init", "-q", "-b", "main", "work"]);
    t.write("work/dir/big.bin", noise(400_000, 7));
    t.commit("work", "a.txt", "one\n");
    t.git("work", &["tag", "-a", "v1", "-m", "v1"]);
    t.git("work", &["branch", "other"]);
    t.git("work", &["remote", "add", "origin", &t.url("src")]);
    t.git("work", &["push", "-q", "origin", "main", "other", "v1"]);

    // A second namespace in the same store.
    t.git("", &["init", "-q", "--object-format=sha256", "-b", "main", "work256"]);
    let tip256 = t.commit("work256", "s.txt", "sha256\n");
    t.git("work256", &["push", "-q", &t.url("src"), "main"]);

    let first = t.replicate(&["src", "dst", "--verify"]);
    assert_eq!(number(&first, "refs_updated"), 4, "{first}");
    assert!(number(&first, "pack_bytes") > 400_000, "{first}");
    assert_eq!(t.rocaos(&["refs", "list", "dst"]), t.rocaos(&["refs", "list", "src"]));
    let idle = t.replicate(&["src", "dst"]);
    assert_eq!(number(&idle, "objects_sent") + number(&idle, "refs_updated"), 0, "{idle}");

    // One changed file: a commit, a tree and a blob; the big blob and `dir` stay.
    t.commit("work", "a.txt", "two\n");
    t.git("work", &["push", "-q", "origin", "main"]);
    let second = t.replicate(&["src", "dst"]);
    assert_eq!(number(&second, "objects_sent"), 3, "{second}");
    assert!(number(&second, "pack_bytes") < 1_000, "{second}");

    // A small edit of a large file travels as a delta.
    let mut big = noise(400_000, 7);
    big[200_000] ^= 1;
    t.commit("work", "dir/big.bin", big);
    t.git("work", &["push", "-q", "origin", "main"]);
    let edit = t.replicate(&["src", "dst", "--verify"]);
    assert_eq!(number(&edit, "objects_sent"), 4, "{edit}");
    assert!(number(&edit, "pack_bytes") < 2_000, "{edit}");

    // Back to old content: the destination has that blob, only a commit and tree travel.
    let tip = t.commit("work", "a.txt", "one\n");
    t.git("work", &["push", "-q", "origin", "main"]);
    let third = t.replicate(&["src", "dst"]);
    assert_eq!(number(&third, "objects_sent"), 2, "{third}");
    t.failover(&t.url("dst"), "clone", &tip);
    assert_eq!(t.git("clone", &["cat-file", "-t", "v1"]), "tag");
    t.rocaos(&["export-git", "dst", "exported256", "--sha256", "--verify"]);
    assert_eq!(t.git("exported256", &["rev-parse", "main"]), tip256);
    t.rocaos(&["fsck", "dst"]);

    // Deletions need the flag, and stay inside the prefix.
    t.git("work", &["push", "-q", "origin", ":other", ":v1"]);
    assert_eq!(number(&t.replicate(&["src", "dst"]), "refs_deleted"), 0);
    let heads = t.replicate(&["src", "dst", "--delete-missing-refs", "--refs", "refs/heads/"]);
    assert_eq!(number(&heads, "refs_deleted"), 1, "{heads}");
    assert!(t.rocaos(&["refs", "list", "dst"]).contains("refs/tags/v1"));
    t.replicate(&["src", "dst", "--delete-missing-refs"]);
    assert_eq!(t.rocaos(&["refs", "list", "dst"]), t.rocaos(&["refs", "list", "src"]));

    // A branch that became a directory: without the flag nothing at all changes.
    t.git("work", &["push", "-q", "origin", "main:topic"]);
    t.replicate(&["src", "dst"]);
    let before = t.rocaos(&["refs", "list", "dst"]);
    t.commit("work", "b.txt", "b\n");
    t.git("work", &["push", "-q", "origin", "main", ":topic"]);
    t.git("work", &["push", "-q", "origin", "main:topic/deeper"]);
    let (code, message) = t.replicate_fails(&["src", "dst"]);
    assert_eq!(code, 4, "{message}");
    assert_eq!(t.rocaos(&["refs", "list", "dst"]), before);
    t.replicate(&["src", "dst", "--delete-missing-refs"]);
    assert_eq!(t.rocaos(&["refs", "list", "dst"]), t.rocaos(&["refs", "list", "src"]));

    assert_eq!(t.replicate_fails(&["src", "src"]).0, 2);
    assert_eq!(t.replicate_fails(&["nowhere", "dst"]).0, 1);
    assert_eq!(t.replicate_fails(&["src", "dst", "--max-cycles", "2"]).0, 2);
}

#[test]
fn a_hot_standby_follows_a_live_server() {
    let t = Sandbox::new("standby");
    t.rocaos(&["init", "primary"]);
    let server = Server::start(&t, "primary", &[]);
    t.git("", &["init", "-q", "-b", "main", "work"]);
    t.write("work/big.bin", noise(200_000, 11));
    t.commit("work", "a.txt", "0\n");
    t.git("work", &["push", "-q", &server.url, "main"]);
    for i in 0..4 {
        t.write(&format!("files/f{i}"), format!("file {i}\n"));
    }
    t.rocaos(&["sync", "push", "files", &server.url, "--handle", "agent"]);
    t.replicate(&[&server.url, "standby", "--workspaces", "--verify"]);

    let mut follower = t
        .command("rocaos", "")
        .args(["replicate", &server.url, "standby", "--workspaces", "--verify", "--json"])
        .args(["--poll-ms", "100", "--max-cycles", "40"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut tip = String::new();
    for i in 1..=8 {
        tip = t.commit("work", "a.txt", format!("{i}\n"));
        t.git("work", &["push", "-q", &server.url, "main"]);
        t.write("files/f0", format!("round {i}\n"));
        t.write(&format!("files/new{i}"), "n\n");
        t.rocaos(&["sync", "push", "files", &server.url, "--handle", "agent"]);
        thread::sleep(Duration::from_millis(150));
    }
    assert!(follower.wait().unwrap().success());
    let mut log = String::new();
    follower.stdout.take().unwrap().read_to_string(&mut log).unwrap();
    assert_eq!(log.lines().count(), 40, "{log}");
    let total: u64 = log.lines().map(|l| number(l, "pack_bytes")).sum();
    assert!(total < 20_000, "the unchanged blob was sent again: {total}");

    // The follower may have finished before the last writes.
    t.replicate(&[&server.url, "standby", "--workspaces"]);
    drop(server);
    assert_eq!(t.rocaos(&["refs", "list", "standby"]), t.rocaos(&["refs", "list", "primary"]));
    assert_eq!(t.step_id("standby", "agent"), t.step_id("primary", "agent"));
    t.failover(&t.url("standby"), "clone", &tip);
    t.rocaos(&["sync", "pull", "restored", &t.url("standby"), "--handle", "agent"]);
    assert_eq!(fs::read_to_string(t.path("restored/f0")).unwrap(), "round 8\n");
    t.rocaos(&["scrub", "standby"]);
}

#[test]
fn a_local_store_feeds_a_server_replica() {
    let t = Sandbox::new("push");
    t.rocaos(&["init", "src"]);
    t.rocaos(&["init", "replica"]);
    t.write("token", "secret-token\n");
    let server = Server::start(&t, "replica", &["--bearer-token-file", "token"]);
    t.git("", &["init", "-q", "-b", "trunk", "work"]);
    t.write("work/big.bin", noise(100_000, 3));
    t.commit("work", "a.txt", "one\n");
    t.git("work", &["tag", "-a", "v1", "-m", "v1"]);
    t.git("work", &["push", "-q", &t.url("src"), "trunk", "v1"]);
    t.write("files/x", "x\n");
    t.rocaos(&["sync", "push", "files", &t.url("src"), "--handle", "ws"]);

    let flags = ["--workspaces", "--verify", "--bearer-token-file", "token"];
    let args = [&["src", server.url.as_str()][..], &flags].concat();
    assert_ne!(t.replicate_fails(&["src", &server.url]).0, 0);
    let first = t.replicate(&args);
    assert_eq!(number(&first, "workspaces_updated"), 1, "{first}");
    let tip = t.commit("work", "a.txt", "two\n");
    t.git("work", &["push", "-q", &t.url("src"), "trunk"]);
    let second = t.replicate(&args);
    assert_eq!(number(&second, "objects_sent"), 3, "{second}");
    assert!(number(&second, "pack_bytes") < 1_000, "{second}");

    let authority = server.url.strip_prefix("http://").unwrap();
    let with_token = format!("http://git:secret-token@{authority}");
    t.failover(&with_token, "clone", &tip);
    drop(server);
    assert_eq!(t.step_id("replica", "ws"), t.step_id("src", "ws"));
    t.rocaos(&["fsck", "replica"]);
}

#[test]
fn a_server_without_a_token_takes_heads_and_tags_only() {
    let t = Sandbox::new("open");
    t.rocaos(&["init", "src"]);
    t.rocaos(&["init", "replica"]);
    t.git("", &["init", "-q", "-b", "main", "work"]);
    let tip = t.commit("work", "a.txt", "a\n");
    t.git("work", &["push", "-q", &t.url("src"), "main", "main:refs/notes/n"]);
    let server = Server::start(&t, "replica", &[]);
    assert_eq!(t.replicate_fails(&["src", &server.url]).0, 2);
    t.replicate(&["src", &server.url, "--refs", "refs/heads/"]);
    t.failover(&server.url, "clone", &tip);
}

#[test]
fn workspaces_are_mirrored_incrementally() {
    let t = Sandbox::new("workspaces");
    for i in 0..300 {
        t.write(&format!("files/d{}/f{i}", i % 3), format!("content {i}\n"));
    }
    t.rocaos(&["sync", "push", "files", &t.url("src"), "--handle", "hot"]);
    // More leaves than one sketch holds: the manifests are compared.
    let first = t.replicate(&["src", "dst", "--workspaces"]);
    assert_eq!(number(&first, "workspace_leaves"), 300, "{first}");
    assert_eq!(number(&first, "objects_sent"), 300, "{first}");
    assert_eq!(t.step_id("dst", "hot"), t.step_id("src", "hot"));
    let idle = t.replicate(&["src", "dst", "--workspaces"]);
    assert_eq!(number(&idle, "workspaces_updated"), 0, "{idle}");

    t.write("files/d0/f0", "changed\n");
    fs::remove_file(t.path("files/d1/f1")).unwrap();
    // A file turns into a directory, and one gets content the replica already has.
    fs::remove_file(t.path("files/d2/f2")).unwrap();
    t.write("files/d2/f2/inner", "content 5\n");
    t.rocaos(&["sync", "push", "files", &t.url("src"), "--handle", "hot"]);
    let second = t.replicate(&["src", "dst", "--workspaces"]);
    assert_eq!(number(&second, "workspace_leaves"), 4, "{second}");
    assert_eq!(number(&second, "objects_sent"), 1, "{second}");
    assert_eq!(t.step_id("dst", "hot"), t.step_id("src", "hot"));

    // A mount is mirrored as plain files, and stays so without further changes.
    t.rocaos(&["workspace", "create", "src", "parent"]);
    t.rocaos(&["workspace", "mount", "src", "parent", "sub", "hot"]);
    let mounted = t.replicate(&["src", "dst", "--workspaces"]);
    assert_eq!(number(&mounted, "workspaces_updated"), 1, "{mounted}");
    assert_eq!(number(&mounted, "objects_sent"), 0, "{mounted}");
    let idle = t.replicate(&["src", "dst", "--workspaces"]);
    assert_eq!(number(&idle, "workspaces_updated"), 0, "{idle}");
    t.rocaos(&["sync", "pull", "out", &t.url("dst"), "--handle", "parent"]);
    assert_eq!(fs::read_to_string(t.path("out/sub/d0/f0")).unwrap(), "changed\n");

    assert_eq!(t.replicate_fails(&["src", "dst", "--workspace", "absent"]).0, 1);
    t.rocaos(&["workspace", "create", "src", "wide", "--sha256"]);
    let skipped = t.replicate(&["src", "dst", "--workspaces"]);
    assert_eq!(number(&skipped, "workspaces_skipped"), 1, "{skipped}");
}

#[test]
fn a_commit_horizon_keeps_a_follower_but_refuses_a_fresh_one() {
    let t = Sandbox::new("horizon");
    t.rocaos(&["init", "src", "--grace-epochs", "1", "--segment-mb", "1"]);
    t.git("", &["init", "-q", "-b", "main", "work"]);
    for i in 0..6 {
        t.commit("work", "a.txt", format!("{i}\n"));
    }
    t.git("work", &["push", "-q", &t.url("src"), "main"]);
    t.replicate(&["src", "early"]);
    let tip = t.commit("work", "a.txt", "last\n");
    t.git("work", &["push", "-q", &t.url("src"), "main"]);
    t.rocaos(&["gc", "src", "--horizon", "2"]);
    for _ in 0..3 {
        t.rocaos(&["gc", "src", "--advance-epoch"]);
    }
    t.replicate(&["src", "early"]);
    t.failover(&t.url("early"), "clone", &tip);

    let (code, message) = t.replicate_fails(&["src", "late"]);
    assert_eq!(code, 6, "{message}");
    assert!(message.contains("rocaos backup"), "{message}");
    assert_eq!(t.rocaos(&["refs", "list", "late"]), "");
    // Seeded from a backup, it follows.
    t.rocaos(&["backup", "src", "seeded"]);
    let tip = t.commit("work", "a.txt", "after\n");
    t.git("work", &["push", "-q", &t.url("src"), "main"]);
    t.replicate(&["src", "seeded"]);
    t.git("", &["clone", "-q", &t.url("seeded"), "clone2"]);
    assert_eq!(t.git("clone2", &["rev-parse", "HEAD"]), tip);
    t.git("clone2", &["fsck", "--full"]);
}
