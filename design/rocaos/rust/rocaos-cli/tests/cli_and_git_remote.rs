//! End to end: the `rocaos` binary, and unmodified `git` through `git-remote-rocaos`.

use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");
const HELPER: &str = env!("CARGO_BIN_EXE_git-remote-rocaos");

/// A scratch directory with an isolated git configuration.
struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("rocaos_cli_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Sandbox(dir)
    }

    fn path(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }

    fn url(&self, store: &str) -> String {
        format!("rocaos://{}", self.path(store).display())
    }

    fn command(&self, program: &str, cwd: &str) -> Command {
        let program = if program == "git" && Path::new("/usr/bin/git").is_file() {
            "/usr/bin/git"
        } else {
            program
        };
        let bin = Path::new(HELPER).parent().unwrap().to_path_buf();
        let old = env::var_os("PATH").unwrap_or_default();
        let path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&old))).unwrap();
        let mut c = Command::new(program);
        c.current_dir(self.path(cwd))
            .env("PATH", path)
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        for who in ["AUTHOR", "COMMITTER"] {
            c.env(format!("GIT_{who}_NAME"), "t").env(format!("GIT_{who}_EMAIL"), "t@example.com");
        }
        c
    }

    fn run(&self, program: &str, cwd: &str, args: &[&str], input: &[u8]) -> Output {
        let mut child = self
            .command(program, cwd)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that fails early may not read its input.
        let _ = child.stdin.take().unwrap().write_all(input);
        child.wait_with_output().unwrap()
    }

    fn ok(&self, program: &str, cwd: &str, args: &[&str], input: &[u8]) -> Vec<u8> {
        let out = self.run(program, cwd, args, input);
        assert!(
            out.status.success(),
            "{program} {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    }

    /// `rocaos <args>`, trimmed stdout.
    fn rocaos(&self, args: &[&str]) -> String {
        text(self.ok(ROCAOS, "", args, b""))
    }

    fn rocaos_fails(&self, code: i32, args: &[&str]) -> String {
        let out = self.run(ROCAOS, "", args, b"");
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(code), "rocaos {args:?}: {err}");
        err
    }

    fn git(&self, cwd: &str, args: &[&str]) -> String {
        text(self.ok("git", cwd, args, b""))
    }

    fn git_fails(&self, cwd: &str, args: &[&str]) -> String {
        let out = self.run("git", cwd, args, b"");
        assert!(!out.status.success(), "git {args:?} unexpectedly succeeded");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn write(&self, file: &str, data: impl AsRef<[u8]>) {
        let path = self.path(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn commit(&self, repo: &str, file: &str, data: &str, message: &str) -> String {
        self.write(&format!("{repo}/{file}"), data);
        self.git(repo, &["add", "-A"]);
        self.git(repo, &["commit", "-qm", message]);
        self.git(repo, &["rev-parse", "HEAD"])
    }

    fn new_repo(&self, name: &str, format: &str) {
        let format = format!("--object-format={format}");
        self.git("", &["init", "-q", "-b", "main", &format, name]);
    }
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap().trim_end().to_string()
}

fn numbers(n: u32) -> String {
    (0..n).map(|i| format!("line {i}\n")).collect()
}

/// Every file below `dir`.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    out.sort();
    out
}

#[test]
fn objects_and_refs() {
    let t = Sandbox::new("objects");
    t.rocaos(&["init", "s", "--grace-epochs", "3", "--segment-mb", "1"]);
    t.rocaos_fails(1, &["stats", "absent"]);
    assert!(!t.path("absent").exists());
    t.rocaos_fails(2, &["init", "s", "--bogus"]);
    t.rocaos_fails(2, &["nonsense"]);

    t.write("hello", "hello\n");
    let blob = "ce013625030ba8dba906f756967f9e9ca394464a";
    assert_eq!(t.rocaos(&["hash-object", "s", "hello"]), blob);
    t.rocaos_fails(1, &["cat-file", "-t", "s", blob]);
    assert_eq!(t.rocaos(&["hash-object", "-w", "s", "hello"]), blob);
    let piped = t.ok(ROCAOS, "", &["hash-object", "-w", "--sha256", "s", "-"], b"hello\n");
    let blob256 = text(piped);
    assert_eq!(blob256, "2cf8d83d9ee29543b34a87727421fdecb7e3f3a183d337639025de576db9ebb4");
    for id in [blob, &blob256] {
        assert_eq!(t.rocaos(&["cat-file", "-t", "s", id]), "blob");
        assert_eq!(t.rocaos(&["cat-file", "-s", "s", id]), "6");
        assert_eq!(t.rocaos(&["cat-file", "-p", "s", id]), "hello");
        assert_eq!(t.ok(ROCAOS, "", &["cat-file", "--raw", "s", id], b""), b"blob 6\0hello\n");
    }
    t.rocaos_fails(2, &["cat-file", "s", blob]);
    t.rocaos_fails(2, &["cat-file", "-t", "s", "1234"]);

    // A tree and a commit; a missing dependency is refused.
    let mut tree = b"100644 hello\0".to_vec();
    tree.extend((0..20).map(|i| u8::from_str_radix(&blob[2 * i..2 * i + 2], 16).unwrap()));
    t.write("tree", &tree);
    let tree = t.rocaos(&["hash-object", "-t", "tree", "-w", "s", "tree"]);
    assert_eq!(t.rocaos(&["cat-file", "-p", "s", &tree]), format!("100644 blob {blob}\thello"));
    let commit = format!("tree {tree}\nauthor a <a@b> 1 +0000\ncommitter a <a@b> 1 +0000\n\nm\n");
    t.write("commit", &commit);
    let commit_id = t.rocaos(&["hash-object", "-t", "commit", "-w", "s", "commit"]);
    t.write("orphan", commit.replace(&tree, &"1".repeat(40)));
    t.rocaos_fails(6, &["hash-object", "-t", "commit", "-w", "s", "orphan"]);
    let tag = format!("object {commit_id}\ntype commit\ntag v\ntagger a <a@b> 1 +0000\n\nv\n");
    t.write("tag", &tag);
    let tag_id = t.rocaos(&["hash-object", "-t", "tag", "-w", "s", "tag"]);
    assert_eq!(t.rocaos(&["cat-file", "-t", "s", &tag_id]), "tag");

    // Compare-and-swap.
    let zero = "0".repeat(40);
    t.rocaos(&["refs", "cas", "s", "refs/heads/main", &commit_id, &zero]);
    t.rocaos_fails(4, &["refs", "cas", "s", "refs/heads/main", &commit_id, ""]);
    t.rocaos_fails(4, &["refs", "cas", "s", "refs/heads/main", &commit_id, blob]);
    t.rocaos(&["refs", "cas", "s", "refs/heads/main", &commit_id, &commit_id]);
    t.rocaos(&["refs", "cas", "s", "refs/tags/v", &tag_id]);
    t.rocaos(&["refs", "cas", "s", "refs/blobs/b", &blob256]);
    t.rocaos_fails(2, &["refs", "cas", "s", "refs/rocaos/x", blob]);
    t.rocaos_fails(2, &["refs", "cas", "s", "main", blob]);
    t.rocaos_fails(6, &["refs", "cas", "s", "refs/heads/x", &"1".repeat(40)]);
    assert_eq!(t.rocaos(&["refs", "get", "s", "refs/tags/v"]), tag_id);
    assert_eq!(t.rocaos(&["refs", "head", "s"]), "refs/heads/main");
    let listed = t.rocaos(&["refs", "list", "s", "--json"]);
    assert!(listed.contains(&format!("\"oid\":\"{blob256}\",\"format\":\"sha256\"")), "{listed}");
    assert_eq!(t.rocaos(&["refs", "list", "s", "--sha1"]).lines().count(), 2);
    t.rocaos_fails(4, &["refs", "delete", "s", "refs/tags/v", blob]);
    t.rocaos(&["refs", "delete", "s", "refs/tags/v"]);
    t.rocaos_fails(1, &["refs", "get", "s", "refs/tags/v"]);
    t.rocaos_fails(1, &["cat-file", "-t", "s", &tag_id]);
    assert_eq!(t.rocaos(&["fsck", "s"]), "ok: 2 refs, 4 objects");
}

#[test]
fn gc_stats_and_corruption() {
    let t = Sandbox::new("gc");
    t.rocaos(&["init", "s", "--segment-mb", "1"]);
    t.write("keep", "kept blob\n");
    t.write("drop", numbers(5000));
    let keep = t.rocaos(&["hash-object", "-w", "s", "keep"]);
    let dropped = t.rocaos(&["hash-object", "-w", "s", "drop"]);
    t.rocaos(&["refs", "cas", "s", "refs/blobs/keep", &keep]);
    t.rocaos(&["gc", "s", "--advance-epoch"]);
    assert!(t.rocaos(&["gc", "s", "--stage1"]).starts_with("stage1: tombstoned "));
    t.rocaos_fails(1, &["cat-file", "-t", "s", &dropped]);
    for _ in 0..3 {
        t.rocaos(&["gc", "s", "--advance-epoch"]);
    }
    let out = t.rocaos(&["gc", "s", "--stage2"]);
    assert!(out.contains("stage2: reclaimed") && !out.contains("reclaimed 0\n"), "{out}");
    assert!(t.rocaos(&["compact", "s", "0.9"]).starts_with("compact: "));
    t.rocaos_fails(2, &["compact", "s", "7"]);
    t.rocaos_fails(2, &["gc", "s", "--compact", "7"]);
    assert_eq!(t.rocaos(&["cat-file", "-p", "s", &keep]), "kept blob");

    let stats = t.rocaos(&["stats", "s", "--json"]);
    for key in ["segments", "physical_bytes", "apparent_bytes", "inodes", "wal_records_replayed"] {
        assert!(stats.contains(&format!("\"{key}\":")), "{stats}");
    }
    assert!(stats.contains("\"index_snapshot\":true"), "{stats}");
    assert!(t.rocaos(&["stats", "s"]).contains("sha1_refs: 1"));

    // Damage the referenced blob inside its slab: reported, and nothing on disk changes.
    t.rocaos(&["init", "c"]);
    let keep = t.rocaos(&["hash-object", "-w", "c", "drop"]);
    t.rocaos(&["refs", "cas", "c", "refs/blobs/keep", &keep]);
    t.rocaos(&["gc", "c"]);
    let slab = t.path("c/pack_delta.000001.slab");
    let mut data = fs::read(&slab).unwrap();
    let middle = data.len() / 3;
    data[middle] ^= 0x40;
    fs::write(&slab, data).unwrap();
    let before = files(&t.path("c"));
    t.rocaos_fails(3, &["fsck", "c"]);
    assert_eq!(files(&t.path("c")), before);
}

#[test]
fn packs_round_trip_with_deltas() {
    let t = Sandbox::new("packs");
    for format in ["sha1", "sha256"] {
        let repo = format!("repo_{format}");
        t.new_repo(&repo, format);
        for i in 0..5 {
            t.commit(&repo, "dir/file", &numbers(3000 + i * 7), &format!("c{i}"));
        }
        t.git(&repo, &["tag", "-a", "v", "-m", "v"]);
        let head = t.git(&repo, &["rev-parse", "HEAD"]);
        let tag = t.git(&repo, &["rev-parse", "v"]);
        t.git(&repo, &["repack", "-qadf"]);
        let offsets = ["pack-objects", "--all", "--stdout", "--delta-base-offset"];
        for (kind, args) in [("ofs", &offsets[..]), ("ref", &offsets[..3])] {
            let pack = t.ok("git", &repo, args, b"");
            let (file, store) = (format!("{kind}_{format}.pack"), format!("{kind}_{format}"));
            t.write(&file, pack);
            t.rocaos(&["init", &store]);
            let got = t.rocaos(&["import-pack", &store, &file]);
            assert!(got.starts_with("imported "), "{got}");
            assert_eq!(t.rocaos(&["cat-file", "-t", &store, &tag]), "tag");
            assert!(t.rocaos(&["cat-file", "-p", &store, &head]).ends_with("c4"));

            // Exports of a commit (engine writer) and of a tag (CLI writer) satisfy git.
            for root in [&head, &tag] {
                t.rocaos(&["export-pack", &store, "out.pack", root]);
                let check = format!("check_{kind}_{format}_{}", &root[..8]);
                t.new_repo(&check, format);
                let pack = fs::read(t.path("out.pack")).unwrap();
                t.ok("git", &check, &["index-pack", "--stdin", "--strict"], &pack);
                t.git(&check, &["update-ref", "refs/tags/root", root]);
                t.git(&check, &["fsck", "--full"]);
                t.rocaos(&["import-pack", &store, "out.pack"]);
            }
        }
    }
    let mut broken = fs::read(t.path("ofs_sha1.pack")).unwrap();
    let middle = broken.len() / 2;
    broken[middle] ^= 1;
    t.write("broken.pack", broken);
    t.rocaos_fails(3, &["import-pack", "ofs_sha1", "broken.pack"]);
}

#[test]
fn workspaces_mounts_merge_and_iblt() {
    let t = Sandbox::new("workspace");
    t.rocaos(&["init", "s"]);
    let blob = |name: &str| {
        t.write(name, format!("{name}\n"));
        t.rocaos(&["hash-object", "-w", "s", name])
    };
    let (a, b, c) = (blob("a"), blob("b"), blob("c"));
    let ws = |args: &[&str]| t.rocaos(&[&["workspace"], args].concat());
    let put = |w: &str, path: &str, oid: &str| ws(&["put", "s", w, path, "100644", oid]);

    ws(&["create", "s", "child"]);
    put("child", "lib.rs", &a);
    ws(&["create", "s", "base"]);
    put("base", "README", &a);
    ws(&["mount", "s", "base", "vendor", "child"]);
    let mounted = ws(&["step-id", "s", "base"]);
    ws(&["move-mount", "s", "base", "vendor", "third_party"]);
    assert_ne!(ws(&["step-id", "s", "base"]), mounted);
    ws(&["move-mount", "s", "base", "third_party", "vendor"]);
    assert_eq!(ws(&["step-id", "s", "base"]), mounted);

    for branch in ["left", "right"] {
        ws(&["create", "s", branch]);
        put(branch, "README", &a);
        ws(&["mount", "s", branch, "vendor", "child"]);
    }
    put("left", "left.txt", &b);
    put("right", "right.txt", &c);
    let merged = ws(&["merge-3way", "s", "base", "left", "right", "merged"]);
    assert_eq!(merged, ws(&["step-id", "s", "merged"]));

    // The checkpoint is an ordinary tree that git can clone.
    let root = ws(&["checkpoint", "s", "merged", "--ref", "refs/trees/merged"]);
    let listing = t.rocaos(&["cat-file", "-p", "s", &root]);
    for name in ["README", "left.txt", "right.txt", "vendor"] {
        assert!(listing.contains(name), "{listing}");
    }
    t.rocaos(&["fsck", "s"]);

    // One round trip of an IBLT sketch brings a stale workspace up to date.
    ws(&["iblt-encode", "s", "merged", "64", "sketch"]);
    assert_eq!(ws(&["iblt-reconcile", "s", "left", "sketch"]), "added 1 removed 0");
    assert_eq!(ws(&["iblt-reconcile", "s", "left", "sketch", "--apply"]), "added 1 removed 0 (applied)");
    assert_eq!(ws(&["step-id", "s", "left"]), merged);

    ws(&["rm", "s", "left", "right.txt"]);
    ws(&["unmount", "s", "left", "vendor"]);
    t.rocaos_fails(1, &["workspace", "rm", "s", "left", "absent"]);
    t.rocaos_fails(2, &["workspace", "put", "s", "left"]);

    ws(&["create", "s", "wide", "--sha256"]);
    let root = ws(&["checkpoint", "s", "wide"]);
    assert_eq!(root.len(), 64);
}

#[test]
fn git_push_clone_pull_tags_and_deletes() {
    let t = Sandbox::new("git");
    t.rocaos(&["init", "store"]);
    let url = t.url("store");
    // An empty store clones.
    t.git("", &["clone", "-q", &url, "empty"]);

    t.new_repo("a", "sha1");
    t.write("a/nested/deeper/file", "deep\n");
    t.write("a/run.sh", "#!/bin/sh\n");
    std::os::unix::fs::symlink("run.sh", t.path("a/link")).unwrap();
    t.git("a", &["add", "-A"]);
    t.git("a", &["update-index", "--chmod=+x", "run.sh"]);
    // A submodule gitlink to a commit this repository does not have.
    let gitlink = format!("160000,{},sub", "5".repeat(40));
    t.git("a", &["update-index", "--add", "--cacheinfo", &gitlink]);
    t.git("a", &["commit", "-qm", "one"]);
    let one = t.git("a", &["rev-parse", "HEAD"]);
    t.git("a", &["tag", "light"]);
    t.git("a", &["tag", "-a", "v1", "-m", "v1"]);
    t.git("a", &["tag", "-a", "nested", "-m", "nested", "v1"]);
    t.git("a", &["remote", "add", "origin", &url]);
    t.git("a", &["push", "-q", "origin", "main", "--tags"]);

    // Everything lives in slabs: no loose objects or other per-object files.
    assert!(files(&t.path("store")).len() < 10);

    // A clone by relative URL is a complete checkout.
    t.git("", &["clone", "-q", "rocaos://./store", "b"]);
    t.git("b", &["fsck", "--full"]);
    assert_eq!(t.git("b", &["rev-parse", "HEAD"]), one);
    assert_eq!(t.git("b", &["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(fs::read_to_string(t.path("b/nested/deeper/file")).unwrap(), "deep\n");
    assert_eq!(t.git("b", &["ls-files", "-s"]), t.git("a", &["ls-files", "-s"]));
    for tag in ["light", "v1", "nested"] {
        assert_eq!(t.git("b", &["rev-parse", tag]), t.git("a", &["rev-parse", tag]));
    }
    t.git("b", &["remote", "set-url", "origin", &url]);

    // Incremental pushes in both directions.
    t.commit("b", "from_b", &numbers(2000), "two");
    let three = t.commit("b", "from_b", &numbers(2001), "three");
    t.git("b", &["tag", "-a", "v2", "-m", "v2"]);
    t.git("b", &["push", "-q", "--follow-tags", "origin", "main"]);
    t.git("a", &["pull", "-q", "--ff-only", "origin", "main"]);
    assert_eq!(t.git("a", &["rev-parse", "HEAD"]), three);
    t.git("a", &["fetch", "-q", "--tags", "origin"]);
    assert_eq!(t.git("a", &["cat-file", "-t", "v2"]), "tag");
    t.git("a", &["fsck", "--full"]);

    // Divergence: rejected, until forced.
    let theirs = t.commit("a", "from_a", "a\n", "a");
    t.git("a", &["push", "-q", "origin", "main"]);
    let mine = t.commit("b", "from_b", "b\n", "b");
    let err = t.git_fails("b", &["push", "origin", "main"]);
    assert!(err.contains("rejected"), "{err}");
    // Also refused by the helper itself once git knows the remote commit.
    t.git("b", &["fetch", "-q", "origin"]);
    let err = t.git_fails("b", &["push", "origin", "main"]);
    assert!(err.contains("non-fast-forward"), "{err}");
    let stale = format!("--force-with-lease=main:{one}");
    t.git_fails("b", &["push", &stale, "origin", "main"]);
    assert_eq!(t.rocaos(&["refs", "get", "store", "refs/heads/main"]), theirs);
    t.git("b", &["push", "-q", "--force", "origin", "main"]);
    assert_eq!(t.rocaos(&["refs", "get", "store", "refs/heads/main"]), mine);

    // Moving a tag needs force; deleting branches and tags.
    t.git("b", &["tag", "-f", "-a", "v2", "-m", "moved"]);
    t.git_fails("b", &["push", "origin", "v2"]);
    t.git("b", &["push", "-q", "-f", "origin", "v2"]);
    t.git("b", &["push", "-q", "origin", "main:feature"]);
    assert!(t.git("b", &["ls-remote", "origin"]).contains("refs/heads/feature"));
    t.git("b", &["push", "-q", "origin", ":feature", ":refs/tags/nested", ":v1"]);
    let refs = t.git("b", &["ls-remote", "origin"]);
    assert!(!refs.contains("feature") && !refs.contains("v1") && !refs.contains("nested"), "{refs}");
    t.git("b", &["push", "-q", "--dry-run", "origin", ":refs/tags/light"]);
    assert!(t.rocaos(&["refs", "list", "store"]).contains("refs/tags/light"));

    // Garbage collection keeps everything that the refs reach.
    for _ in 0..3 {
        t.rocaos(&["gc", "store", "--advance-epoch", "--stage1", "--stage2", "--compact", "1"]);
    }
    t.rocaos(&["fsck", "store"]);
    t.git("", &["clone", "-q", &url, "c"]);
    t.git("c", &["fsck", "--full"]);
    assert_eq!(t.git("c", &["rev-parse", "HEAD"]), mine);
    assert_eq!(t.git("c", &["cat-file", "-t", "v2"]), "tag");
    // Objects that were reclaimed can be pushed again.
    t.git("a", &["push", "-q", "origin", "main:revived"]);
    t.git("c", &["fetch", "-q", "origin"]);
    assert_eq!(t.git("c", &["rev-parse", "origin/revived"]), theirs);
}

#[test]
fn git_sha256_and_concurrent_pushes() {
    let t = Sandbox::new("sha256");
    t.rocaos(&["init", "store"]);
    let url = t.url("store");
    t.new_repo("a", "sha256");
    let head = t.commit("a", "f", "x\n", "x");
    t.git("a", &["tag", "-a", "t", "-m", "t"]);
    t.git("a", &["push", "-q", &url, "main", "t"]);
    t.git("", &["clone", "-q", &url, "b"]);
    t.git("b", &["fsck", "--full"]);
    assert_eq!(t.git("b", &["rev-parse", "HEAD"]), head);
    assert_eq!(t.git("b", &["cat-file", "-t", "t"]), "tag");

    // Writers of one store queue on the lock.
    t.new_repo("c", "sha1");
    t.commit("c", "f", &numbers(500), "x");
    let pushes: Vec<_> = (0..4)
        .map(|i| {
            let spec = format!("main:branch{i}");
            t.command("git", "c").args(["push", "-q", &url, &spec]).spawn().unwrap()
        })
        .collect();
    for mut push in pushes {
        assert!(push.wait().unwrap().success());
    }
    assert_eq!(t.rocaos(&["refs", "list", "store", "--sha1"]).lines().count(), 4);
    t.rocaos(&["fsck", "store"]);

    let err = t.git_fails("", &["clone", &t.url("nothing"), "z"]);
    assert!(err.contains("not a RoCAOS store"), "{err}");
    assert!(!t.path("nothing").exists());

    // A non-CLI writer holding rocaos.lock causes rocaos commands to fail cleanly with exit 7.
    let held = rocaos::Store::open(t.path("store")).unwrap();
    t.rocaos_fails(7, &["stats", "store"]);
    drop(held);
    t.rocaos(&["fsck", "store"]);
}

#[test]
fn horizon_gc_keeps_fsck_clone_and_export_working() {
    let t = Sandbox::new("horizon");
    t.rocaos(&["init", "s", "--grace-epochs", "1"]);
    t.new_repo("src", "sha1");
    let url = t.url("s");
    t.git("src", &["remote", "add", "origin", &url]);
    let commits: Vec<String> =
        (0..10).map(|i| t.commit("src", "f", &numbers(i + 1), &format!("c{i}"))).collect();
    t.git("src", &["tag", "-a", "-m", "old", "v1", &commits[1]]);
    t.git("src", &["push", "-q", "origin", "main", "v1"]);

    assert!(t.rocaos(&["gc", "s", "--horizon", "3"]).starts_with("horizon: 3 parent commits"));
    t.rocaos(&["gc", "s", "--advance-epoch"]);
    t.rocaos(&["gc", "s"]);
    assert!(t.rocaos(&["stats", "s"]).contains("commit_horizon: 3"));
    assert!(t.rocaos(&["fsck", "s"]).ends_with("2 shallow boundary commits"));
    t.rocaos_fails(1, &["cat-file", "-p", "s", &commits[5]]);
    t.rocaos(&["cat-file", "-p", "s", &commits[6]]);
    t.rocaos(&["cat-file", "-p", "s", &commits[1]]);

    // The boundaries are `HEAD~3` and the tagged commit.
    t.git("", &["clone", "-q", &url, "copy"]);
    t.git("copy", &["fsck", "--full"]);
    assert_eq!(t.git("copy", &["rev-parse", "HEAD"]), commits[9]);
    assert_eq!(t.git("copy", &["rev-list", "--count", "HEAD"]), "4");
    let next = t.commit("copy", "f", "next\n", "next");
    t.git("copy", &["push", "-q", "origin", "main"]);
    assert_eq!(t.rocaos(&["refs", "get", "s", "refs/heads/main"]), next);

    t.rocaos(&["export-pack", "s", "out.pack", &next]);
    assert_eq!(fs::read_to_string(t.path("out.pack.shallow")).unwrap().lines().count(), 1);
    t.git("", &["init", "-q", "--bare", "packed"]);
    fs::copy(t.path("out.pack.shallow"), t.path("packed/shallow")).unwrap();
    let pack = fs::read(t.path("out.pack")).unwrap();
    t.ok("git", "packed", &["index-pack", "--strict", "--stdin"], &pack);
}
