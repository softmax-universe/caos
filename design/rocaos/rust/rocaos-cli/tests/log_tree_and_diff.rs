//! `rocaos log`, `ls-tree`, `diff` and `GET /log`, `/tree`, `/diff` against unmodified `git`.

use std::{
    cell::RefCell,
    collections::HashMap,
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    thread,
};

use rocaos_cli::{
    diff,
    json::Json,
    object::{self, Algo, Kind, Oid},
    repo::Objects,
};

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");
const TOKEN: &str = "test-token";

struct Sandbox(PathBuf, RefCell<u64>);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("rocaos_inspect_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("token"), format!("{TOKEN}\n")).unwrap();
        Sandbox(fs::canonicalize(dir).unwrap(), RefCell::new(1_700_000_000))
    }

    fn path(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }

    /// Git commits get increasing times, a minute apart.
    fn run(&self, program: &str, cwd: &str, args: &[&str]) -> Output {
        let mut c = Command::new(program);
        c.args(args)
            .current_dir(self.path(cwd))
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        let time = format!("{} +0000", self.1.borrow());
        for who in ["AUTHOR", "COMMITTER"] {
            c.env(format!("GIT_{who}_NAME"), "t")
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

    fn json(&self, args: &[&str]) -> Json {
        Json::parse(&self.rocaos(args)).expect("JSON")
    }

    fn git(&self, args: &[&str]) -> String {
        let mut all = vec!["-c", "core.quotePath=false"];
        all.extend_from_slice(args);
        String::from_utf8_lossy(&self.bytes("git", "src", &all)).into_owned()
    }

    fn rev(&self, name: &str) -> String {
        self.git(&["rev-parse", name]).trim().to_string()
    }

    fn write(&self, name: &str, data: impl AsRef<[u8]>) {
        let path = self.path("src").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn init(&self) {
        self.bytes("git", "", &["init", "-q", "-b", "main", "src"]);
    }

    fn commit(&self, message: &str) -> String {
        *self.1.borrow_mut() += 60;
        self.git(&["add", "-A", "--", ".", ":!vendor"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.rev("HEAD")
    }

    fn import(&self) {
        self.rocaos(&["init", "store"]);
        self.rocaos(&["import-git", "src", "store"]);
    }

    /// The size of every data and log file of the store.
    fn store_sizes(&self) -> Vec<(String, u64)> {
        let mut sizes: Vec<_> = fs::read_dir(self.path("store"))
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.metadata().unwrap().len()))
            .collect();
        sizes.sort();
        sizes
    }
}

fn items(json: &Json) -> &[Json] {
    json.array().expect("array")
}

fn text<'a>(json: &'a Json, key: &str) -> &'a str {
    json.get(key).and_then(Json::str).unwrap_or_else(|| panic!("no {key} in {json:?}"))
}

fn oids(log: &Json) -> Vec<String> {
    items(log).iter().map(|c| text(c, "oid").to_string()).collect()
}

fn lines(s: &str) -> Vec<String> {
    s.lines().map(str::to_string).collect()
}

/// A patch without what the two programs may write differently: abbreviated ids and the
/// function names after hunk headers.
fn hunks(patch: &[u8]) -> String {
    String::from_utf8_lossy(patch)
        .lines()
        .filter(|l| !l.starts_with("index "))
        .map(|l| match l.strip_prefix("@@ ").and_then(|r| r.split_once(" @@")) {
            Some((ranges, _)) => format!("@@ {ranges} @@"),
            None => l.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

/// `src` with two commits that differ in every way, and a gitlink.
fn fixture(t: &Sandbox) -> (String, String) {
    t.init();
    t.write("README", "hello\n");
    t.write("text.txt", numbered(40));
    t.write("same/deep/leaf", "untouched\n");
    t.write("dir/a.rs", "fn a() {}\n");
    t.write("dir/gone", "bye\n");
    t.write("bin", b"\x00\x01\x02");
    t.write("tool", "#!/bin/sh\n");
    t.write("tail", "no newline");
    t.write("becomes-link", "README");
    t.write("becomes-dir", "file\n");
    std::os::unix::fs::symlink("README", t.path("src/link")).unwrap();
    let gitlink = |c: &str| {
        let entry = format!("160000,{},vendor/sub", c.repeat(40));
        t.git(&["update-index", "--add", "--cacheinfo", &entry]);
    };
    gitlink("1");
    let base = t.commit("one");

    let edited = numbered(40)
        .replace("line 3\n", "line three\n")
        .replace("line 9\n", "")
        .replace("line 30\n", "line 30\nline 30 and a half\n");
    t.write("text.txt", edited);
    t.write("dir/a.rs", "fn a() {}\n\nfn b() {}\n");
    fs::remove_file(t.path("src/dir/gone")).unwrap();
    t.write("dir/new file", "added\n");
    t.write("empty", "");
    t.write("bin", b"\x00\x01\x03\x04");
    t.write("tail", "no newline\nstill none");
    fs::set_permissions(t.path("src/tool"), std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap();
    fs::remove_file(t.path("src/becomes-link")).unwrap();
    std::os::unix::fs::symlink("README", t.path("src/becomes-link")).unwrap();
    fs::remove_file(t.path("src/becomes-dir")).unwrap();
    t.write("becomes-dir/inside", "file\n");
    fs::remove_file(t.path("src/link")).unwrap();
    std::os::unix::fs::symlink("text.txt", t.path("src/link")).unwrap();
    gitlink("2");
    let head = t.commit("two\n\nWith a body and \"quotes\".");
    (base, head)
}

#[test]
fn log_lists_history_as_git_does_and_stops_at_the_horizon() {
    let t = Sandbox::new("log");
    t.init();
    for i in 0..3 {
        t.write("f", format!("{i}\n"));
        t.commit(&format!("main {i}"));
    }
    t.git(&["checkout", "-q", "-b", "side"]);
    t.write("g", "side\n");
    t.commit("side");
    t.git(&["checkout", "-q", "main"]);
    t.write("f", "after\n");
    t.commit("main after");
    *t.1.borrow_mut() += 60;
    t.git(&["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    t.git(&["tag", "-a", "-m", "release", "v1"]);
    t.import();

    let all = t.json(&["log", "store", "--json"]);
    assert_eq!(oids(&all), lines(&t.git(&["rev-list", "HEAD"])));
    assert!(items(&all).iter().all(|c| c.get("shallow").is_none()));
    let merge = &items(&all)[0];
    let parents: Vec<_> = items(merge.get("parents").unwrap()).iter().map(|p| p.str()).collect();
    assert_eq!(parents, [Some(t.rev("HEAD^1").as_str()), Some(t.rev("HEAD^2").as_str())]);
    assert_eq!(text(merge, "tree"), t.rev("HEAD^{tree}"));
    assert_eq!(text(merge, "message"), "merge\n");
    let author = t.git(&["log", "-1", "--date=raw", "--format=%an <%ae> %ad"]);
    assert_eq!(text(merge, "author"), author.trim());
    assert_eq!(text(merge, "committer"), author.trim());
    let time: u64 = t.git(&["log", "-1", "--format=%ct"]).trim().parse().unwrap();
    assert_eq!(merge.get("timestamp").and_then(Json::u64), Some(time));

    assert_eq!(oids(&t.json(&["log", "store", "v1", "-n", "2", "--json"])), oids(&all)[..2]);
    assert_eq!(oids(&t.json(&["log", "store", "side", "--json"])).len(), 4);
    assert_eq!(oids(&t.json(&["log", "store", "-n", "0", "--json"])).len(), 0);
    let plain = t.rocaos(&["log", "store", "-n", "1"]);
    assert!(plain.starts_with(&format!("commit {}\n", t.rev("HEAD"))), "{plain}");
    assert!(plain.ends_with("\n\n    merge\n"), "{plain}");
    let tree = t.rev("HEAD^{tree}");
    assert_eq!(t.run(ROCAOS, "", &["log", "store", &tree]).status.code(), Some(2));
    assert_eq!(t.run(ROCAOS, "", &["log", "store", "nothing"]).status.code(), Some(1));

    // Keep the tips and one parent edge behind them.
    t.rocaos(&["refs", "delete", "store", "refs/tags/v1"]);
    t.rocaos(&["refs", "delete", "store", "refs/heads/side"]);
    t.rocaos(&["gc", "store", "--horizon", "1"]);
    let kept = t.json(&["log", "store", "--json"]);
    assert_eq!(oids(&kept), [t.rev("HEAD"), t.rev("HEAD^1"), t.rev("HEAD^2")]);
    let shallow: Vec<bool> =
        items(&kept).iter().map(|c| c.get("shallow") == Some(&Json::Bool(true))).collect();
    assert_eq!(shallow, [false, true, true]);
    assert!(t.rocaos(&["log", "store"]).contains("\nshallow: true\n"));
}

#[test]
fn ls_tree_matches_git_and_lists_workspaces_without_writing() {
    let t = Sandbox::new("tree");
    let (base, head) = fixture(&t);
    t.import();
    for (args, git) in [
        (vec!["HEAD"], vec!["HEAD"]),
        (vec!["main", "-r"], vec!["-r", "HEAD"]),
        (vec![base.as_str(), "-r"], vec!["-r", base.as_str()]),
        (vec!["HEAD", "dir"], vec!["HEAD", "dir/"]),
        (vec!["HEAD", "same/", "-r"], vec!["-r", "HEAD", "same/"]),
        (vec!["HEAD", "vendor/sub"], vec!["HEAD", "vendor/sub"]),
        (vec!["HEAD", "text.txt"], vec!["HEAD", "text.txt"]),
    ] {
        let ours = t.rocaos(&[&["ls-tree", "store"][..], &args].concat());
        assert_eq!(ours, t.git(&[&["ls-tree", "-l"][..], &git].concat()), "{args:?}");
    }
    let listed = t.json(&["ls-tree", "store", &head, "-r", "--json"]);
    let find = |path: &str| items(&listed).iter().find(|e| text(e, "path") == path).unwrap();
    let link = find("vendor/sub");
    assert_eq!((text(link, "mode"), text(link, "kind")), ("160000", "commit"));
    assert_eq!(link.get("size"), Some(&Json::Null));
    assert_eq!(text(find("link"), "mode"), "120000");
    assert_eq!(find("link").get("size").and_then(Json::u64), Some(8));
    for missing in ["nothing", "text.txt/x", "text.txt/"] {
        let out = t.run(ROCAOS, "", &["ls-tree", "store", "HEAD", missing]);
        assert_eq!(out.status.code(), Some(1), "{missing}");
    }

    // A workspace with a mounted sub-handle.
    let blob = |data: &str| {
        t.write("../blob", data);
        t.rocaos(&["hash-object", "-w", "store", "blob"]).trim().to_string()
    };
    let (x, y) = (blob("x\n"), blob("yy\n"));
    for ws in ["ws", "child", "none"] {
        t.rocaos(&["workspace", "create", "store", ws]);
    }
    t.rocaos(&["workspace", "put", "store", "ws", "a/b/x", "100644", &x]);
    t.rocaos(&["workspace", "put", "store", "ws", "a-b", "100755", &y]);
    let sub = "3".repeat(40);
    t.rocaos(&["workspace", "put", "store", "ws", "sub", "160000", &sub]);
    for i in 0..150 {
        let path = format!("f{i:03}");
        t.rocaos(&["workspace", "put", "store", "child", &path, "100644", &x]);
    }
    t.rocaos(&["workspace", "mount", "store", "ws", "m/n", "child"]);
    let before = t.store_sizes();
    let flat = t.rocaos(&["ls-tree", "store", "--workspace", "ws", "-r"]);
    let top = t.rocaos(&["ls-tree", "store", "--workspace", "ws"]);
    let part = t.rocaos(&["ls-tree", "store", "--workspace", "ws", "m"]);
    assert_eq!(t.rocaos(&["ls-tree", "store", "--workspace", "none"]), "");
    assert_eq!(t.store_sizes(), before, "listing a workspace wrote to the store");
    assert_eq!(flat.lines().count(), 153);
    // The same as the tree the engine makes of it.
    let tree = t.rocaos(&["workspace", "checkpoint", "store", "ws"]).trim().to_string();
    assert_eq!(flat, t.rocaos(&["ls-tree", "store", &tree, "-r"]));
    assert_eq!(top, t.rocaos(&["ls-tree", "store", &tree]));
    assert_eq!(part, t.rocaos(&["ls-tree", "store", &tree, "m"]));

    // Once the mounted snapshot is no longer any workspace, the engine expands it.
    t.rocaos(&["workspace", "put", "store", "child", "later", "100644", &x]);
    assert_eq!(t.rocaos(&["ls-tree", "store", "--workspace", "ws", "-r"]), flat);
    assert_eq!(
        t.run(ROCAOS, "", &["ls-tree", "store", "--workspace", "absent"]).status.code(),
        Some(1)
    );
}

#[test]
fn diff_hunks_match_git() {
    let t = Sandbox::new("diff");
    let (base, head) = fixture(&t);
    t.import();
    let ours = t.bytes(ROCAOS, "", &["diff", "store", &base, &head]);
    let git = t.git(&["diff", "--no-renames", "--no-indent-heuristic", &base, &head]);
    assert_eq!(hunks(&ours), hunks(git.as_bytes()));
    let patch = String::from_utf8_lossy(&ours);
    assert!(patch.contains("Binary files a/bin and b/bin differ"), "{patch}");
    assert!(patch.contains("old mode 100644\nnew mode 100755\n"), "{patch}");
    assert!(!patch.contains("same/deep") && !patch.contains("README b/README"), "{patch}");

    let only = t.rocaos(&["diff", "store", &base, &head, "dir/"]);
    assert_eq!(
        hunks(only.as_bytes()),
        hunks(t.git(&["diff", "--no-renames", &base, &head, "--", "dir"]).as_bytes())
    );
    assert_eq!(t.rocaos(&["diff", "store", &head, &head]), "");

    let json = t.json(&["diff", "store", &base, &head, "--stat", "--json"]);
    let files = items(json.get("files").unwrap());
    let status: HashMap<&str, &str> =
        files.iter().map(|f| (text(f, "path"), text(f, "status"))).collect();
    for (path, want) in [
        ("empty", "added"),
        ("dir/gone", "deleted"),
        ("tool", "mode_changed"),
        ("text.txt", "modified"),
        ("vendor/sub", "modified"),
        ("becomes-link", "modified"),
        ("becomes-dir", "deleted"),
        ("becomes-dir/inside", "added"),
    ] {
        assert_eq!(status.get(path), Some(&want), "{path}");
    }
    assert!(files.iter().all(|f| f.get("patch").is_none()));
    for line in t.git(&["diff", "--no-renames", "--numstat", &base, &head]).lines() {
        let [added, deleted, path] = line.split('\t').collect::<Vec<_>>()[..] else { panic!() };
        let file = files.iter().find(|f| text(f, "path") == path).unwrap();
        let count = |key| file.get(key).and_then(Json::u64).unwrap();
        assert_eq!(count("insertions"), added.parse().unwrap_or(0), "{path}");
        assert_eq!(count("deletions"), deleted.parse().unwrap_or(0), "{path}");
        assert_eq!(file.get("binary"), Some(&Json::Bool(added == "-")), "{path}");
    }
    let full = t.json(&["diff", "store", &base, &head, "--json"]);
    assert!(text(&items(full.get("files").unwrap())[0], "patch").starts_with("diff --git "));
    let stat = t.rocaos(&["diff", "store", &base, &head, "--stat"]);
    let shortstat = t.git(&["diff", "--no-renames", "--shortstat", &base, &head]);
    assert_eq!(stat.lines().last(), shortstat.lines().last(), "{stat}");
    assert!(stat.contains(" text.txt") && stat.contains("Bin 3 -> 4 bytes"), "{stat}");

    // A workspace against a ref, on either side.
    t.rocaos(&["workspace", "create", "store", "ws"]);
    for line in t.git(&["ls-tree", "-r", &head]).lines() {
        let (entry, path) = line.split_once('\t').unwrap();
        let [mode, _, oid] = entry.split(' ').collect::<Vec<_>>()[..] else { panic!() };
        t.rocaos(&["workspace", "put", "store", "ws", path, mode, oid]);
    }
    let before = t.store_sizes();
    assert_eq!(t.rocaos(&["diff", "store", &head, "--head-workspace", "ws"]), "");
    let ahead = t.bytes(ROCAOS, "", &["diff", "store", &base, "--head-workspace", "ws"]);
    assert_eq!(ahead, ours);
    let back = t.rocaos(&["diff", "store", "--base-workspace", "ws", &base]);
    assert_eq!(back, t.rocaos(&["diff", "store", &head, &base]));
    assert_eq!(t.store_sizes(), before, "a workspace diff wrote to the store");
}

/// `git apply` of our patches turns the old files into the new ones, however they were edited.
#[test]
fn patches_of_random_edits_apply() {
    let t = Sandbox::new("fuzz");
    t.init();
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut random = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    // Few distinct lines, so that there are many ways to align them.
    let line = |r: u64| ["a\n", "b\n", "}\n", "\n", "    x();\n", "y\n"][r as usize];
    let mut old = Vec::new();
    for f in 0..60 {
        let body: Vec<&str> = (0..random(60)).map(|_| line(random(6))).collect();
        t.write(&format!("f{f}"), body.concat());
        old.push(body);
    }
    let base = t.commit("base");
    for (f, mut body) in old.into_iter().enumerate() {
        for _ in 0..random(8) + 1 {
            let at = random(body.len() as u64 + 1) as usize;
            if random(2) == 0 && at < body.len() {
                body.drain(at..body.len().min(at + 1 + random(5) as usize));
            } else {
                for _ in 0..random(4) + 1 {
                    body.insert(at, line(random(6)));
                }
            }
        }
        let mut text = body.concat();
        if random(4) == 0 {
            text.pop();
        }
        t.write(&format!("f{f}"), text);
    }
    // Far more edits than are searched for: shown as replaced, and still right.
    t.write("large", (0..9000).map(|i| format!("new {i}\n")).collect::<String>());
    let head = t.commit("head");
    t.import();
    let patch = t.bytes(ROCAOS, "", &["diff", "store", &base, &head]);
    fs::write(t.path("patch"), patch).unwrap();
    t.git(&["checkout", "-q", &base]);
    t.git(&["apply", "--index", "../patch"]);
    assert_eq!(t.git(&["write-tree"]).trim(), t.rev(&format!("{head}^{{tree}}")));
}

/// Objects that note which were read.
struct Counting(HashMap<Oid, (Kind, Vec<u8>)>, RefCell<Vec<Oid>>);

impl Counting {
    fn put(&mut self, kind: Kind, body: Vec<u8>) -> Oid {
        let oid = object::hash(Algo::Sha1, kind, &body);
        self.0.insert(oid, (kind, body));
        oid
    }

    fn tree(&mut self, entries: &[(&str, &str, Oid)]) -> Oid {
        let mut body = Vec::new();
        for (mode, name, oid) in entries {
            body.extend(format!("{mode} {name}\0").bytes());
            body.extend_from_slice(oid.bytes());
        }
        self.put(Kind::Tree, body)
    }
}

impl Objects for Counting {
    fn get(&self, oid: &Oid) -> rocaos_cli::Result<(Kind, Vec<u8>)> {
        self.1.borrow_mut().push(*oid);
        Ok(self.0[oid].clone())
    }

    fn shallow(&self) -> bool {
        false
    }
}

#[test]
fn identical_subtrees_are_not_read() {
    let mut o = Counting(HashMap::new(), RefCell::new(Vec::new()));
    let [one, two] = ["1\n", "2\n"].map(|d| o.put(Kind::Blob, d.into()));
    let same = o.tree(&[("100644", "f", one)]);
    let [before, after] = [one, two].map(|blob| {
        let changed = o.tree(&[("100644", "g", blob)]);
        o.tree(&[("40000", "changed", changed), ("40000", "same", same)])
    });
    let found = diff::changes(&o, Some(before), Some(after), "").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, b"changed/g");
    let read = o.1.borrow().clone();
    // The two roots and the two `changed` trees; no blob and nothing of `same`.
    assert_eq!(read.len(), 4);
    assert!(!read.contains(&same) && !read.contains(&one) && !read.contains(&two));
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
    fn start(t: &Sandbox) -> Server {
        let mut child = Command::new(ROCAOS)
            .args(["serve", "store", "--http", "127.0.0.1:0", "--bearer-token-file", "token"])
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

    fn request(&self, method: &str, path: &str, token: &str, body: &[u8]) -> (u16, String) {
        let mut s = TcpStream::connect(&self.address).unwrap();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
             Authorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body).unwrap();
        let mut reply = Vec::new();
        s.read_to_end(&mut reply).unwrap();
        let reply = String::from_utf8_lossy(&reply);
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        (head.split(' ').nth(1).unwrap().parse().unwrap(), body.to_string())
    }

    fn get(&self, path: &str) -> String {
        let (status, body) = self.request("GET", path, TOKEN, b"");
        assert_eq!(status, 200, "{path}: {body}");
        body
    }
}

#[test]
fn serve_answers_log_tree_and_diff() {
    let t = Sandbox::new("serve");
    let (base, head) = fixture(&t);
    t.import();
    t.rocaos(&["workspace", "create", "store", "ws"]);
    let blob = t.rev("HEAD:README");
    t.rocaos(&["workspace", "put", "store", "ws", "only", "100644", &blob]);

    // What the CLI answers, taken while the store is not being served.
    let same = |args: &[&str]| t.rocaos(args).trim_end().to_string();
    let log = same(&["log", "store", "--json"]);
    let tree = same(&["ls-tree", "store", "HEAD", "-r", "--json"]);
    let dir = same(&["ls-tree", "store", &base, "dir", "--json"]);
    let ws = same(&["ls-tree", "store", "--workspace", "ws", "--json"]);
    let patch = t.rocaos(&["diff", "store", &base, &head]);
    let stat = t.rocaos(&["diff", "store", &base, &head, "--stat"]);
    let json = same(&["diff", "store", &base, &head, "--json"]);
    let mixed = t.rocaos(&["diff", "store", "--base-workspace", "ws", "HEAD"]);

    let server = Server::start(&t);
    for path in ["/log", "/tree", "/diff?base=HEAD&head=HEAD"] {
        assert_eq!(server.request("GET", path, "wrong", b"").0, 401, "{path}");
    }
    assert_eq!(server.get("/log").trim_end(), log);
    assert_eq!(server.get("/log?ref=main&limit=100").trim_end(), log);
    assert_eq!(oids(&Json::parse(&server.get("/log?limit=1")).unwrap()), [head.clone()]);
    assert_eq!(server.get("/tree?recursive=1").trim_end(), tree);
    assert_eq!(server.get(&format!("/tree?ref={base}&path=dir&recursive=0")).trim_end(), dir);
    assert_eq!(server.get("/tree?workspace=ws").trim_end(), ws);
    assert_eq!(server.get(&format!("/diff?base={base}&head=main")), patch);
    assert_eq!(server.get(&format!("/diff?base={base}&head={head}&stat=1")), stat);
    assert_eq!(server.get(&format!("/diff?base={base}&head={head}&format=json")).trim_end(), json);
    assert_eq!(server.get("/diff?base_workspace=ws&head=HEAD"), mixed);
    assert_eq!(server.get("/diff?base_workspace=ws&head_workspace=ws"), "");
    for (path, status) in [
        ("/log?ref=nothing", 404),
        ("/log?limit=x", 400),
        ("/log?color=1", 400),
        ("/tree?ref=HEAD&workspace=ws", 400),
        ("/tree?workspace=absent", 404),
        ("/tree?path=absent", 404),
        ("/diff?base=HEAD", 400),
        ("/diff?base=HEAD&head=HEAD&format=xml", 400),
    ] {
        assert_eq!(server.request("GET", path, TOKEN, b"").0, status, "{path}");
    }

    // A write shows up in the next read.
    let commit = format!(
        "tree {}\nparent {head}\nauthor t <t@e> 1800000000 +0000\n\
         committer t <t@e> 1800000000 +0000\n\nthree\n",
        t.rev("HEAD^{tree}")
    );
    let framed = [format!("commit {}\0", commit.len()).as_bytes(), commit.as_bytes()].concat();
    let (status, oid) = server.request("POST", "/object", TOKEN, &framed);
    assert_eq!(status, 200);
    let update = format!("name=refs/heads/main&new={}&old={head}", oid.trim());
    assert_eq!(server.request("POST", "/ref", TOKEN, update.as_bytes()).0, 200);
    let newest = Json::parse(&server.get("/log?limit=2")).unwrap();
    assert_eq!(oids(&newest), [oid.trim().to_string(), head]);
}
