//! `rocaos blame`, `rocaos log -- <path>`, `GET /blame` and `/ui/blame` against unmodified `git`.

use std::{
    cell::RefCell,
    collections::HashSet,
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
};

use rocaos_cli::{
    blame::{self, Range},
    inspect,
    json::Json,
    object::{Kind, Oid},
    repo::{Objects, Snapshot},
    Result,
};

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");
const TOKEN: &str = "test-token";
const EVIL: &str = "<script>alert(1)<!--\"'&";

struct Sandbox(PathBuf, RefCell<u64>);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("rocaos_blame_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("token"), format!("{TOKEN}\n")).unwrap();
        let t = Sandbox(fs::canonicalize(dir).unwrap(), RefCell::new(1_700_000_000));
        t.bytes("git", "", &["init", "-q", "-b", "main", "src"]);
        t
    }

    fn run(&self, program: &str, cwd: &str, args: &[&str]) -> Output {
        let program = if program == "git" && Path::new("/usr/bin/git").is_file() {
            "/usr/bin/git"
        } else {
            program
        };
        let mut c = Command::new(program);
        c.args(args)
            .current_dir(self.0.join(cwd))
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        let time = format!("{} +0130", self.1.borrow());
        for who in ["AUTHOR", "COMMITTER"] {
            c.env(format!("GIT_{who}_NAME"), "Ann & Bo")
                .env(format!("GIT_{who}_EMAIL"), "t@example.com")
                .env(format!("GIT_{who}_DATE"), &time);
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

    fn rocaos(&self, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.bytes(ROCAOS, "", args)).into_owned()
    }

    /// The exit code of a command that has to fail.
    fn refused(&self, args: &[&str]) -> i32 {
        let out = self.run(ROCAOS, "", args);
        assert!(!out.status.success(), "{args:?} succeeded");
        out.status.code().unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.bytes("git", "src", args)).into_owned()
    }

    fn rev(&self, name: &str) -> String {
        self.git(&["rev-parse", name]).trim().to_string()
    }

    fn write(&self, name: &str, data: impl AsRef<[u8]>) {
        let path = self.0.join("src").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn remove(&self, name: &str) {
        fs::remove_file(self.0.join("src").join(name)).unwrap();
    }

    /// Commits are a minute apart.
    fn commit(&self, message: &str) -> String {
        *self.1.borrow_mut() += 60;
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.rev("HEAD")
    }

    /// Merges `branch`, the tree being what `resolve` leaves.
    fn merge(&self, branch: &str, resolve: impl FnOnce()) -> String {
        *self.1.borrow_mut() += 60;
        self.run("git", "src", &["merge", "--no-ff", "--no-commit", branch]);
        resolve();
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", &format!("merge {branch}")]);
        self.rev("HEAD")
    }

    fn import(&self) {
        self.rocaos(&["init", "store"]);
        self.rocaos(&["import-git", "src", "store"]);
    }

    /// `git blame --porcelain` is what `rocaos blame --porcelain` writes, byte for byte, but
    /// for the indent heuristic, which `rocaos` does not have.
    fn same_blame(&self, repo: &str, path: &str, rev: &str, range: Option<&str>) {
        let mut theirs = vec!["blame", "--porcelain", "--no-indent-heuristic"];
        let mut ours = vec!["blame", "store", path, rev, "--porcelain"];
        if let Some(range) = range {
            theirs.extend(["-L", range]);
            ours.extend(["-L", range]);
        }
        theirs.extend([rev, "--", path]);
        let theirs = String::from_utf8_lossy(&self.bytes("git", repo, &theirs)).into_owned();
        // The one header that Git does not have.
        let ours = self.rocaos(&ours).replace("\nshallow\n", "\n");
        assert_eq!(ours, theirs, "blame {path} {rev} {range:?}");
    }

    /// `rocaos log -- <path>` lists the commits of `git log -- <path>`.
    fn same_log(&self, repo: &str, path: &str, rev: &str) {
        let theirs = self.bytes("git", repo, &["log", "--format=%H", rev, "--", path]);
        let ours = self.rocaos(&["log", "store", rev, "--json", "--", path]);
        let ours = Json::parse(&ours).expect("JSON");
        let ours: String = ours
            .array()
            .unwrap()
            .iter()
            .map(|c| format!("{}\n", c.get("oid").and_then(Json::str).unwrap()))
            .collect();
        assert_eq!(ours, String::from_utf8_lossy(&theirs), "log {rev} -- {path}");
    }
}

fn numbered(prefix: &str, n: usize) -> String {
    (1..=n).map(|i| format!("{prefix} {i}\n")).collect()
}

/// A history with edits, a merge that resolves a conflict, one that does not, a mode change, a
/// file that goes and comes back, and subtrees that nothing touches. Returns every commit.
fn fixture(t: &Sandbox) -> Vec<String> {
    let mut all = Vec::new();
    let file = "dir/sub/file.txt";
    t.write(file, numbered("line", 20));
    t.write("other/deep/leaf", "untouched\n");
    t.write("dir/sibling", "sibling\n");
    t.write("tail", "no newline");
    t.write("tool", "#!/bin/sh\n");
    all.push(t.commit("one"));
    let text = numbered("line", 20).replace("line 3\n", "three\n").replace("line 15\n", "");
    t.write(file, &text);
    all.push(t.commit("two\nstill the subject\n\nbody"));
    t.write("dir/sibling", "sibling\nmore\n");
    fs::set_permissions(t.0.join("src/tool"), std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap();
    all.push(t.commit("beside it"));

    t.git(&["checkout", "-q", "-b", "side"]);
    let side = text.replace("line 8\n", "side eight\n").replace("line 20\n", "side twenty\n");
    t.write(file, &side);
    all.push(t.commit("on the side"));
    t.write("tail", "no newline\nstill none");
    all.push(t.commit("tail"));
    t.git(&["checkout", "-q", "main"]);
    let main = text.replace("line 8\n", "main eight\n").replace("line 1\n", "first\nline 1\n");
    t.write(file, &main);
    all.push(t.commit("on main"));
    let resolved = main
        .replace("main eight\n", "main eight\nside eight\nboth\n")
        .replace("line 20\n", "side twenty\n");
    all.push(t.merge("side", || t.write(file, &resolved)));

    // A merge that takes one side whole.
    t.git(&["checkout", "-q", "-b", "quiet"]);
    t.write("other/deep/leaf", "touched\n");
    all.push(t.commit("quiet"));
    t.git(&["checkout", "-q", "main"]);
    t.write("dir/sibling", "again\n");
    all.push(t.commit("again"));
    all.push(t.merge("quiet", || {}));

    t.remove("tool");
    all.push(t.commit("tool goes"));
    t.write("tool", "#!/bin/sh\necho\n");
    all.push(t.commit("tool returns"));
    t.write(file, resolved.replace("line 5\n", "line five\n") + "end\n");
    all.push(t.commit("three"));
    all.push(t.commit("nothing"));
    all
}

const FILES: [&str; 5] =
    ["dir/sub/file.txt", "dir/sibling", "other/deep/leaf", "tail", "tool"];

#[test]
fn blame_and_path_log_agree_with_git() {
    let t = Sandbox::new("git");
    let all = fixture(&t);
    t.import();
    for rev in &all {
        for path in FILES {
            if t.run("git", "src", &["cat-file", "-e", &format!("{rev}:{path}")]).status.success() {
                t.same_blame("src", path, rev, None);
            }
        }
        for path in FILES.into_iter().chain(["dir", "dir/sub", "other", "nothing", "tail/x"]) {
            t.same_log("src", path, rev);
        }
    }
    let file = FILES[0];
    for range in ["2,4", "3,", ",3", "2,+5", "9,7", "1,1000", "22,22"] {
        t.same_blame("src", file, "main", Some(range));
    }
    for range in ["0,1", "1000,", "a,b", "1,+0"] {
        assert_eq!(t.refused(&["blame", "store", file, "-L", range]), 2, "{range}");
    }
    assert_eq!(t.refused(&["blame", "store", "no/such"]), 1);
    assert_eq!(t.refused(&["blame", "store", "dir"]), 2);
    assert_eq!(t.refused(&["blame", "store", "../x"]), 2);
    assert_eq!(t.refused(&["blame", "store", file, "--json", "--porcelain"]), 2);
    assert_eq!(t.refused(&["log", "store", "--", "a", "b"]), 2);

    // The defaults, the limit and the text forms.
    let limited = t.rocaos(&["log", "store", "-n", "2", "--", file]);
    let listed = t.git(&["log", "--format=%H", "-n", "2", "--", file]);
    assert_eq!(limited.matches("\ntree ").count(), 2);
    for oid in listed.lines() {
        assert!(limited.contains(&format!("commit {oid}\n")), "{limited}");
    }
    assert_eq!(t.rocaos(&["log", "store", "--"]), t.rocaos(&["log", "store"]));
    let text = t.rocaos(&["blame", "store", file, "-L", "1,2"]);
    assert_eq!(text.lines().count(), 2);
    assert!(text.starts_with(&all[5][..9]), "{text}");
    assert!(text.contains("(Ann & Bo 2023-11-"), "{text}");
    assert!(text.contains(&format!("\n^{}", &all[0][..8])), "{text}");

    let json = Json::parse(&t.rocaos(&["blame", "store", file, "--json", "-L", "1,3"])).unwrap();
    assert_eq!(json.get("commit").and_then(Json::str), Some(all.last().unwrap().as_str()));
    let hunks = json.get("hunks").and_then(Json::array).unwrap();
    let commit = hunks[0].get("commit").and_then(Json::str).unwrap();
    assert_eq!(commit, all[5]);
    let origin = json.get("commits").and_then(|c| c.get(commit)).unwrap();
    assert_eq!(origin.get("previous").and_then(Json::str), Some(all[2].as_str()));
    assert_eq!(origin.get("boundary"), Some(&Json::Bool(false)));
    assert_eq!(hunks[0].get("previous_line").and_then(Json::u64), Some(1));
}

/// A small generator, so that the histories are the same every time.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (self.0 >> 33) as usize % n
    }
}

#[test]
fn random_histories_with_merges_agree_with_git() {
    let t = Sandbox::new("random");
    let mut random = Random(7);
    let mut fresh = 0;
    let mut edit = |random: &mut Random| {
        let text = fs::read_to_string(t.0.join("src/a/f")).unwrap();
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        for _ in 0..1 + random.below(3) {
            let at = random.below(lines.len() + 1);
            fresh += 1;
            match random.below(3) {
                0 => lines.insert(at, format!("new {fresh}")),
                1 if at < lines.len() => lines[at] = format!("changed {fresh}"),
                _ if at < lines.len() && lines.len() > 5 => {
                    lines.remove(at);
                }
                _ => lines.push(String::new()),
            }
        }
        t.write("a/f", lines.join("\n") + "\n");
    };
    t.write("a/f", numbered("start", 30));
    t.commit("start");
    for round in 0..8 {
        let branch = format!("b{round}");
        t.git(&["checkout", "-q", "-b", &branch]);
        edit(&mut random);
        t.commit("on a branch");
        t.git(&["checkout", "-q", "main"]);
        edit(&mut random);
        t.commit("on main");
        // Where the merge conflicts, the markers are committed: lines like any other.
        t.merge(&branch, || {});
        if random.below(2) == 0 {
            edit(&mut random);
            t.commit("after");
        }
    }
    t.import();
    let revs = t.git(&["rev-list", "main"]);
    for rev in revs.lines() {
        t.same_blame("src", "a/f", rev, None);
    }
    t.same_log("src", "a/f", "main");
    t.same_log("src", "a", "main");
}

#[test]
fn the_commit_horizon_is_a_marked_boundary() {
    let t = Sandbox::new("horizon");
    let mut text = numbered("line", 10);
    t.write("dir/f", &text);
    t.write("still", "same\n");
    t.commit("c0");
    for i in 1..6 {
        text = text.replace(&format!("line {i}\n"), &format!("changed {i}\n"));
        t.write("dir/f", &text);
        t.commit(&format!("c{i}"));
    }
    t.import();
    t.rocaos(&["gc", "store", "--horizon", "2"]);
    // What the store keeps is what a shallow clone of this depth has.
    let url = format!("file://{}/src", t.0.display());
    t.bytes("git", "", &["clone", "-q", "--depth", "3", &url, "shallow"]);
    for path in ["dir/f", "still"] {
        t.same_blame("shallow", path, "main", None);
        t.same_log("shallow", path, "main");
    }
    let floor = t.rev("HEAD~2");
    let porcelain = t.rocaos(&["blame", "store", "dir/f", "--porcelain"]);
    assert!(porcelain.contains("\nboundary\nshallow\n"), "{porcelain}");
    let text = t.rocaos(&["blame", "store", "dir/f"]);
    assert!(text.contains(&format!("~{}", &floor[..8])), "{text}");
    assert!(!text.contains('^'), "{text}");
    let json = Json::parse(&t.rocaos(&["blame", "store", "dir/f", "--json"])).unwrap();
    let origin = json.get("commits").and_then(|c| c.get(&floor)).unwrap();
    assert_eq!(origin.get("shallow"), Some(&Json::Bool(true)));
    assert_eq!(origin.get("previous"), Some(&Json::Null));
    let log = t.rocaos(&["log", "store", "--json", "--", "still"]);
    assert!(log.contains("\"shallow\":true") && log.contains(&floor), "{log}");

    let server = Server::start(&t, &[]);
    let page = server.page("/ui/blame?path=dir/f", 200, "");
    assert!(page.contains("horizon: may be older"), "{page}");
}

/// Remembers what is read.
struct Counting(Snapshot, RefCell<Vec<Oid>>);

impl Objects for Counting {
    fn get(&self, oid: &Oid) -> Result<(Kind, Vec<u8>)> {
        self.1.borrow_mut().push(*oid);
        self.0.get(oid)
    }

    fn shallow(&self) -> bool {
        self.0.shallow()
    }
}

#[test]
fn only_the_trees_along_the_path_are_read() {
    let t = Sandbox::new("spine");
    let all = fixture(&t);
    t.import();
    let mut unrelated = HashSet::new();
    for rev in &all {
        for path in ["other", "other/deep", "other/deep/leaf", "dir/sibling", "tail", "tool"] {
            let out = t.run("git", "src", &["rev-parse", "--verify", "-q", &format!("{rev}:{path}")]);
            if out.status.success() {
                unrelated.insert(Oid::parse(String::from_utf8_lossy(&out.stdout).trim()).unwrap());
            }
        }
    }
    let store = Counting(Snapshot::open(&t.0.join("store")).unwrap(), RefCell::default());
    let head = Oid::parse(all.last().unwrap()).unwrap();
    let path = b"dir/sub/file.txt";
    inspect::log_path(&store, head, usize::MAX, path).unwrap();
    let log_reads = store.1.replace(Vec::new());
    blame::blame(&store, head, path, Range::default()).unwrap();
    let blame_reads = store.1.replace(Vec::new());
    for reads in [&log_reads, &blame_reads] {
        assert!(!reads.is_empty());
        assert!(reads.iter().all(|oid| !unrelated.contains(oid)), "read beside the path");
    }
    // Each tree on the path once, however many commits share it.
    let trees: Vec<&Oid> = log_reads
        .iter()
        .filter(|oid| matches!(store.0.get(oid), Ok((Kind::Tree, _))))
        .collect();
    assert_eq!(trees.len(), trees.iter().collect::<HashSet<_>>().len());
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

    /// Status, head (lower case) and body.
    fn send(&self, method: &str, path: &str, headers: &str, body: &str) -> (u16, String, String) {
        let mut s = TcpStream::connect(&self.address).unwrap();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{headers}\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        s.write_all(request.as_bytes()).unwrap();
        let mut reply = String::new();
        s.read_to_string(&mut reply).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, head.to_ascii_lowercase(), body.to_string())
    }

    /// A page: checked for the policy and for nothing that could run or be loaded.
    fn page(&self, path: &str, status: u16, headers: &str) -> String {
        let (got, head, body) = self.send("GET", path, headers, "");
        assert_eq!(got, status, "{path}: {body}");
        assert!(head.contains("content-security-policy: default-src 'none';"), "{path}: {head}");
        assert!(head.contains("x-content-type-options: nosniff"), "{path}: {head}");
        for bad in ["<script", "<!--", "<img", "<link", "src=", "href=\"http", "href=\"//"] {
            assert!(!body.contains(bad), "{path} has {bad}: {body}");
        }
        body
    }
}

#[test]
fn http_blame_is_guarded_and_escaped() {
    let t = Sandbox::new("http");
    let path = format!("d/{EVIL}");
    let encoded: String = path.bytes().map(|b| format!("%{b:02X}")).collect();
    t.write(&path, "keep\nold\n");
    t.write("bin", b"\0\x01");
    let base = t.commit("first");
    t.write(&path, format!("keep\n{EVIL}\n"));
    let head = t.commit(&format!("subject {EVIL}"));
    t.import();
    // The store is the server's once it runs.
    let cli = t.rocaos(&["blame", "store", &path, "--json"]);
    let server = Server::start(&t, &["--bearer-token-file", "token"]);

    let api = format!("/blame?path={encoded}");
    let ui = format!("/ui/blame?ref=main&path={encoded}");
    assert_eq!(server.send("GET", &api, "", "").0, 401);
    let refused = server.page(&ui, 401, "");
    assert!(!refused.contains("keep"), "{refused}");
    let form = "Content-Type: application/x-www-form-urlencoded\r\n";
    let mut s = TcpStream::connect(&server.address).unwrap();
    let login = format!("token={TOKEN}");
    write!(
        s,
        "POST /ui/login HTTP/1.1\r\nConnection: close\r\n{form}Content-Length: {}\r\n\r\n{login}",
        login.len()
    )
    .unwrap();
    let mut reply = String::new();
    s.read_to_string(&mut reply).unwrap();
    let cookie = reply.split("Set-Cookie: ").nth(1).unwrap().split(';').next().unwrap();
    let cookie = format!("Cookie: {cookie}\r\n");
    let bearer = format!("Authorization: Bearer {TOKEN}\r\n");

    for headers in [&cookie, &bearer] {
        let (status, _, body) = server.send("GET", &api, headers, "");
        assert_eq!(status, 200, "{body}");
        let json = Json::parse(&body).expect("JSON");
        assert_eq!(body.trim_end(), cli.trim_end());
        assert_eq!(json.get("hunks").and_then(Json::array).unwrap().len(), 2);
        server.page(&ui, 200, headers);
    }
    // The cookie only reads.
    assert_eq!(server.send("POST", "/blame", &cookie, "").0, 401);
    let (status, _, body) =
        server.send("GET", &format!("{api}&ref={base}&start=2&end=2"), &bearer, "");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"start\":2,\"end\":2") && body.contains("[\"old\"]"), "{body}");
    for (query, status) in [
        ("/blame".to_string(), 400),
        ("/blame?path=d".to_string(), 400),
        ("/blame?path=no".to_string(), 404),
        (format!("{api}&start=99"), 400),
        (format!("{api}&start=x"), 400),
        (format!("{api}&ref=nope"), 404),
        (format!("{api}&nope=1"), 400),
    ] {
        assert_eq!(server.send("GET", &query, &bearer, "").0, status, "{query}");
    }

    let page = server.page(&ui, 200, &bearer);
    let link = format!("d/%3Cscript%3Ealert%281%29%3C%21--%22%27%26");
    for wanted in [
        format!("href=\"/ui/diff?oid={head}\""),
        format!("href=\"/ui/diff?oid={base}\""),
        format!("href=\"/ui/blob?ref={base}&amp;path={link}#L2\""),
        "<pre>&lt;script&gt;alert(1)&lt;!--&quot;&#39;&amp;</pre>".to_string(),
        "Ann &amp; Bo".to_string(),
    ] {
        assert!(page.contains(&wanted), "no {wanted:?} in {page}");
    }
    let diff = server.page(&format!("/ui/diff?oid={head}"), 200, &bearer);
    assert!(diff.contains(&head), "{diff}");
    let blob = server.page(&format!("/ui/blob?ref=main&path={encoded}"), 200, &bearer);
    assert!(blob.contains(&format!("href=\"/ui/blame?ref=main&amp;path={link}\"")), "{blob}");
    let binary = server.page("/ui/blame?path=bin", 200, &bearer);
    assert!(binary.contains("Binary file, not shown"), "{binary}");
    for (query, status) in [
        ("/ui/blame?path=%3Cscript%3E", 404),
        ("/ui/blame?ref=%3Cscript%3E&path=bin", 404),
        ("/ui/blame?path=d", 400),
        ("/ui/blame", 400),
        ("/ui/blame?path=bin&workspace=x", 400),
    ] {
        server.page(query, status, &bearer);
    }
}
