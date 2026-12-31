//! `import-git` / `export-git` round trips and `rocaos sync` against a local store, `rocaos serve`
//! over HTTP and its UDP port, checked with `/usr/bin/git`.

use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader},
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("rocaos_migrate_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Sandbox(dir)
    }

    fn path(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }

    fn run(&self, program: &str, cwd: &str, args: &[&str]) -> Output {
        let program = if program == "git" && std::path::Path::new("/usr/bin/git").is_file() {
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
        self.ok(ROCAOS, "", args)
    }

    fn write(&self, file: &str, data: impl AsRef<[u8]>) {
        let path = self.path(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn chmod(&self, file: &str, mode: u32) {
        fs::set_permissions(self.path(file), fs::Permissions::from_mode(mode)).unwrap();
    }

    fn commit(&self, repo: &str, message: &str) -> String {
        self.git(repo, &["add", "-A"]);
        self.git(repo, &["commit", "-qm", message]);
        self.git(repo, &["rev-parse", "HEAD"])
    }

    fn refs(&self, repo: &str) -> String {
        self.git(repo, &["for-each-ref", "--format=%(objectname) %(objecttype) %(refname)"])
    }
}

/// Relative path to (kind and permissions, content), without `.git` and `.rocaos-sync`.
fn snapshot(root: &Path) -> BTreeMap<String, (u32, Vec<u8>)> {
    fn add(root: &Path, dir: &Path, out: &mut BTreeMap<String, (u32, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            if name == ".git" || name == ".rocaos-sync" {
                continue;
            }
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                add(root, &path, out);
            } else if meta.is_symlink() {
                let target = fs::read_link(&path).unwrap();
                out.insert(name, (0o120000, target.to_string_lossy().into_owned().into_bytes()));
            } else {
                let mode = meta.permissions().mode() & 0o100;
                out.insert(name, (mode, fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    add(root, root, &mut out);
    out
}

const GITLINK: &str = "0123456789012345678901234567890123456789";

/// Branches, tags of every kind, custom refs, modes, nesting, a gitlink and deltas.
fn source_repo(t: &Sandbox, format: &str) {
    t.git("", &["init", "-q", "-b", "trunk", &format!("--object-format={format}"), "src"]);
    let large: String = (0..3000).map(|i| format!("line {i}\n")).collect();
    t.write("src/large.txt", &large);
    t.write("src/a/b/c/deep.txt", "deep\n");
    t.write("src/run.sh", "#!/bin/sh\necho hi\n");
    t.chmod("src/run.sh", 0o755);
    symlink("a/b", t.path("src/link")).unwrap();
    t.commit("src", "one");
    let gitlink = if format == "sha1" { GITLINK.into() } else { "ab".repeat(32) };
    t.git("src", &["update-index", "--add", "--cacheinfo", &format!("160000,{gitlink},sub")]);
    fs::create_dir_all(t.path("src/sub")).unwrap();
    t.git("src", &["commit", "-qm", "gitlink"]);
    t.git("src", &["tag", "-a", "v1", "-m", "first"]);
    t.git("src", &["tag", "light"]);
    t.git("src", &["tag", "-a", "nested", "-m", "tag of a tag", "v1"]);
    t.git("src", &["checkout", "-qb", "feature/x"]);
    t.write("src/large.txt", large.replace("line 1500\n", "changed\n"));
    t.commit("src", "feature");
    t.git("src", &["update-ref", "refs/caos/req/abc123", "HEAD"]);
    t.git("src", &["update-ref", "refs/cogora/step/1", "HEAD~1"]);
    let tree = t.git("src", &["rev-parse", "HEAD^{tree}"]);
    t.git("src", &["update-ref", "refs/caos/req/tree", &tree]);
    t.git("src", &["checkout", "-q", "trunk"]);
}

#[test]
fn import_gc_compact_export_round_trip() {
    for format in ["sha1", "sha256"] {
        let t = Sandbox::new(&format!("round_{format}"));
        source_repo(&t, format);
        t.git("", &["clone", "-q", "--mirror", "src", "server-repo.git"]);
        // The working repository, its `.git` and a bare mirror are all accepted.
        t.rocaos(&["import-git", "src", "from-work", "--verify"]);
        t.rocaos(&["import-git", "src/.git", "from-dotgit", "--verify"]);
        let json = t.rocaos(&["import-git", "server-repo.git", "store", "--verify", "--json"]);
        for key in ["\"refs\":8", "\"verified\":true", "\"source_inodes\":", "\"store_bytes\":"] {
            assert!(json.contains(key), "{key} in {json}");
        }
        // Again, into the same store: nothing new.
        let again = t.rocaos(&["import-git", "server-repo.git", "store", "--json"]);
        assert!(again.contains("\"objects_stored\":0,"), "{again}");

        for _ in 0..3 {
            t.rocaos(&["gc", "store", "--advance-epoch"]);
            t.rocaos(&["gc", "store"]);
        }
        t.rocaos(&["compact", "store", "1.0"]);
        t.rocaos(&["fsck", "store"]);
        let report = t.rocaos(&["export-git", "store", "out.git", "--verify"]);
        assert!(report.contains("verified: true"), "{report}");
        t.git("out.git", &["fsck", "--full"]);
        assert_eq!(t.refs("out.git"), t.refs("server-repo.git"));
        assert_eq!(t.git("out.git", &["symbolic-ref", "HEAD"]), "refs/heads/trunk");
        let tree = t.git("out.git", &["ls-tree", "trunk", "sub"]);
        assert!(tree.starts_with("160000 commit "), "{tree}");
        // A destination with content is left alone.
        let out = t.run(ROCAOS, "", &["export-git", "store", "out.git"]);
        assert_eq!(out.status.code(), Some(4));
    }
}

struct Server {
    child: Child,
    http: String,
    udp: String,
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
        let mut address = |prefix: &str| {
            let line = lines.next().expect("server exited").unwrap();
            line.strip_prefix(prefix).unwrap_or_else(|| panic!("{line}")).to_string()
        };
        let http = address("rocaos serve HTTP ");
        let udp = address("rocaos serve UDP ");
        std::thread::spawn(move || lines.for_each(drop));
        Server { child, http, udp }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const REF: &str = "refs/heads/synced";

/// The work directory every transport starts from.
fn work_dir(t: &Sandbox) {
    let large: String = (0..4000).map(|i| format!("row {i}\n")).collect();
    t.write("work/large.txt", large);
    t.write("work/src/deep/er/file.rs", "fn main() {}\n");
    t.write("work/bin/tool", "#!/bin/sh\n");
    t.chmod("work/bin/tool", 0o755);
    t.write("work/empty", "");
    t.write("work/becomes-dir", "a file\n");
    symlink("large.txt", t.path("work/link")).unwrap();
    for i in 0..150 {
        t.write(&format!("work/many/{i}.txt"), format!("{i}\n"));
    }
    t.write("work/.gitignore", "*.log\n/cache/\n");
    t.write("work/noise.log", "ignored\n");
    t.write("work/cache/x", "ignored\n");
    t.write("work/.git/config", "not synced\n");
}

/// What a clone or pull of `work` has to hold.
fn expected(t: &Sandbox) -> BTreeMap<String, (u32, Vec<u8>)> {
    let mut files = snapshot(&t.path("work"));
    files.remove("noise.log");
    files.remove("cache/x");
    files
}

/// Push, edit, status, push and `pull --delete` against one target. `next` runs before every
/// push that changes something; `clone` clones the checkpoint ref into a directory.
fn exercise(t: &Sandbox, target: &str, extra: &[&str], next: &dyn Fn(), clone: &dyn Fn(&str)) {
    let sync = |command: &str, dir: &str, more: &[&str]| {
        t.rocaos(&[&["sync", command, dir, target], extra, more].concat())
    };
    work_dir(t);
    next();
    let pushed = sync("push", "work", &["--checkpoint-ref", REF]);
    assert!(pushed.contains("157 changed, 0 deleted") && pushed.contains(REF), "{pushed}");
    clone("clone1");
    assert_eq!(snapshot(&t.path("clone1")), expected(t));
    sync("pull", "copy", &[]);
    assert_eq!(snapshot(&t.path("copy")), expected(t));

    // Nothing to do: no new commit, no lease used.
    let again = sync("push", "work", &["--checkpoint-ref", REF]);
    assert!(again.contains("0 changed, 0 deleted"), "{again}");
    let clean = sync("status", "work", &[]);
    assert_eq!(clean.lines().count(), 2, "{clean}");
    let digest = |s: &str| s.lines().rev().map(|l| l.split(' ').next_back().unwrap().to_string()).take(2).collect::<Vec<_>>();
    assert_eq!(digest(&clean)[0], digest(&clean)[1], "{clean}");

    t.write("work/large.txt", "rewritten\n");
    t.write("work/added.txt", "new\n");
    t.chmod("work/src/deep/er/file.rs", 0o755);
    fs::remove_file(t.path("work/bin/tool")).unwrap();
    fs::remove_file(t.path("work/becomes-dir")).unwrap();
    t.write("work/becomes-dir/inner", "now a directory\n");
    let status = sync("status", "work", &[]);
    let lines: Vec<&str> = status.lines().filter(|l| !l.contains("LtHash1024")).collect();
    assert_eq!(
        lines,
        [
            "A 100644 added.txt",
            "D 100644 becomes-dir",
            "A 100644 becomes-dir/inner",
            "D 100755 bin/tool",
            "M 100644 large.txt",
            "M 100755 src/deep/er/file.rs",
        ],
        "{status}"
    );
    next();
    let pushed = sync("push", "work", &["--checkpoint-ref", REF]);
    assert!(pushed.contains("4 changed, 2 deleted"), "{pushed}");
    clone("clone2");
    assert_eq!(snapshot(&t.path("clone2")), expected(t));

    // An untracked file survives, a tracked one that is gone does not.
    t.write("copy/untracked", "mine\n");
    sync("pull", "copy", &["--delete"]);
    let mut got = snapshot(&t.path("copy"));
    assert!(got.remove("untracked").is_some());
    assert_eq!(got, expected(t));
    assert!(!t.path("copy/bin").exists());
    // From the ref as well as from the workspace.
    sync("pull", "from-ref", &["--checkpoint-ref", REF]);
    assert_eq!(snapshot(&t.path("from-ref")), expected(t));
    assert_eq!(fs::metadata(t.path("from-ref/src/deep/er/file.rs")).unwrap().permissions().mode() & 0o777, 0o755);
    assert_eq!(fs::metadata(t.path("from-ref/added.txt")).unwrap().permissions().mode() & 0o777, 0o644);
}

/// The client's sketch and digest are the engine's, so `sync` reconciles by sketch.
#[test]
fn sketches_match_the_engine() {
    use rocaos::{ObjectKind, ObjectStore, Sha1Oid};
    use rocaos_cli::{
        object::Oid,
        sync::{iblt, rpc, tree::Entry},
    };
    let t = Sandbox::new("sketch");
    let store = rocaos::Store::open(t.path("store")).unwrap();
    store.create_workspace::<Sha1Oid>("w").unwrap();
    let mut leaves = BTreeMap::new();
    for i in 0..40 {
        let oid: Sha1Oid = store.post(ObjectKind::Blob, format!("{i}").as_bytes()).unwrap();
        // The last path needs several symbols.
        let path = if i == 39 { format!("{}/f", "long".repeat(100)) } else { format!("d/{i}") };
        let mode = if i % 2 == 0 { "100644" } else { "100755" };
        store.workspace_put_leaf("w", &path, mode, &oid).unwrap();
        leaves.insert(path, Entry { mode: mode.into(), oid: Oid::Sha1(oid) });
    }
    let engine = store.workspace_iblt_encode("w", rpc::BUCKETS).unwrap();
    let digest = iblt::step_id_of(
        leaves.iter().map(|(p, e)| (e.mode.as_str(), p.as_str(), e.oid.bytes())),
    );
    assert_eq!(digest, store.workspace_step_id("w").unwrap().0);
    let raw: Vec<_> =
        leaves.iter().map(|(p, e)| rpc::encode_sync_entry(p, e).unwrap()).collect();
    let ours = iblt::encode(&raw, rpc::BUCKETS);
    assert_eq!(engine[..4], ours[..4]);
    assert_eq!(engine[40..engine.len() - 16], ours[40..ours.len() - 16]);
    // A few entries apart: exactly those are recovered.
    let (theirs, mine) = iblt::difference(&engine, &iblt::encode(&raw[3..], rpc::BUCKETS)).unwrap();
    assert_eq!((theirs.len(), mine.len()), (3, 0));
    assert!(theirs.iter().all(|e| raw[..3].contains(e)));
}

#[test]
fn sync_with_a_local_store() {
    let t = Sandbox::new("local");
    let target = format!("rocaos://{}", t.path("store").display());
    // A workspace without a checkpoint ref keeps its files through garbage collection.
    let other = format!("rocaos://{}", t.path("bare").display());
    t.write("plain/kept", "kept\n");
    t.rocaos(&["sync", "push", "plain", &other]);
    for _ in 0..3 {
        t.rocaos(&["gc", "bare", "--advance-epoch"]);
        t.rocaos(&["gc", "bare"]);
    }
    t.rocaos(&["sync", "pull", "plain-copy", &other]);
    assert_eq!(snapshot(&t.path("plain-copy")), snapshot(&t.path("plain")));
    exercise(&t, &target, &[], &|| {}, &|dir| {
        t.rocaos(&["export-git", "store", &format!("{dir}.git"), "--verify"]);
        t.git("", &["clone", "-q", "-b", "synced", &format!("{dir}.git"), dir]);
    });
    // The workspace survives garbage collection.
    for _ in 0..3 {
        t.rocaos(&["gc", "store", "--advance-epoch"]);
        t.rocaos(&["gc", "store"]);
    }
    t.rocaos(&["sync", "pull", "after-gc", &target]);
    assert_eq!(snapshot(&t.path("after-gc")), expected(&t));
    let out = t.run(ROCAOS, "", &["sync", "pull", "none", &target, "--handle", "nope"]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn sync_over_http_and_udp() {
    let secret = "5a".repeat(32);
    for udp in [false, true] {
        let t = Sandbox::new(if udp { "udp" } else { "http" });
        t.rocaos(&["init", "store"]);
        t.write("token", "s3cret\n");
        let epoch = std::cell::Cell::new(0u32);
        let lease = || {
            epoch.set(epoch.get() + 1);
            t.write(
                "leases.tmp",
                format!(
                    "{{\"leases\":[{{\"grant_id\":9,\"epoch\":{},\"workspace_id\":\"default\",\
                     \"secret_hex\":\"{secret}\",\"refs\":[\"{REF}\"]}}]}}",
                    epoch.get()
                ),
            );
            fs::rename(t.path("leases.tmp"), t.path("leases.json")).unwrap();
            // The server reads the file every 100 ms.
            std::thread::sleep(std::time::Duration::from_millis(500));
        };
        lease();
        let server = Server::start(
            &t,
            &["--udp", "[::1]:0", "--lease-file", "leases.json", "--bearer-token-file", "token"],
        );
        let clone = |dir: &str| {
            let url = format!("http://u:s3cret@{}/", server.http);
            t.git("", &["clone", "-q", "-b", "synced", &url, dir]);
        };
        if udp {
            let target = format!("udp://{}", server.udp);
            exercise(&t, &target, &["--lease-file", "leases.json"], &lease, &clone);
            // A lease only reaches the refs it lists.
            let out = t.run(
                ROCAOS,
                "",
                &["sync", "push", "work", &target, "--lease-file", "leases.json",
                  "--checkpoint-ref", "refs/heads/main"],
            );
            assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
        } else {
            let target = format!("http://{}", server.http);
            exercise(&t, &target, &["--bearer-token-file", "token"], &|| {}, &clone);
            let out = t.run(ROCAOS, "", &["sync", "status", "work", &target]);
            assert!(String::from_utf8_lossy(&out.stderr).contains("401"));
        }
    }
}
