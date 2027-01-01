//! Pack pushes and imports through one write batch, `rocaos doctor`, and the depth limit of
//! the `grep` cache (`docs/FAST_PACK_PUSH_AND_DOCTOR.md`).

use std::{
    collections::HashMap,
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    ops::ControlFlow,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Instant, SystemTime},
};

use rocaos::{ObjectKind, OpenOptions, Sha1Oid};
use rocaos_cli::{
    grep,
    json::Json,
    object::{self, Algo, Kind, Oid},
    pack,
    regex::Matcher,
    repo::{Config, Objects, Repo},
    Error, Result, EXIT_CLOSURE,
};

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");
const HELPER: &str = env!("CARGO_BIN_EXE_git-remote-rocaos");
const TOKEN: &str = "test-token";

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("rocaos_fast_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("token"), format!("{TOKEN}\n")).unwrap();
        Sandbox(fs::canonicalize(dir).unwrap())
    }

    fn path(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }

    fn command(&self, program: &str, cwd: &str, args: &[&str]) -> Command {
        let program = if program == "git" && Path::new("/usr/bin/git").is_file() {
            "/usr/bin/git"
        } else {
            program
        };
        let bin = Path::new(HELPER).parent().unwrap().to_path_buf();
        let old = env::var_os("PATH").unwrap_or_default();
        let path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&old))).unwrap();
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
        c.stdin(Stdio::null());
        c
    }

    fn run(&self, program: &str, cwd: &str, args: &[&str]) -> Output {
        self.command(program, cwd, args).output().unwrap()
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

    fn commit(&self, repo: &str, file: &str, data: impl AsRef<[u8]>) -> String {
        fs::write(self.path(repo).join(file), data).unwrap();
        self.git(repo, &["add", "-A"]);
        self.git(repo, &["commit", "-qm", "step"]);
        self.git(repo, &["rev-parse", "HEAD"])
    }

    /// A repository with `files` distinct files, a branch, and a tag of a tag.
    fn work(&self, name: &str, format: &str, files: usize) {
        let format = format!("--object-format={format}");
        self.git("", &["init", "-q", "-b", "main", &format, name]);
        for i in 0..files {
            let dir = self.path(name).join(format!("d{}", i % 20));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(format!("f{i}")), format!("file number {i}\n").repeat(4)).unwrap();
        }
        self.commit(name, "first", "one\n");
        self.commit(name, "second", "two\n");
        self.git(name, &["branch", "side", "HEAD~1"]);
        self.git(name, &["tag", "-a", "-m", "inner", "inner", "HEAD~1"]);
        self.git(name, &["tag", "-a", "-m", "outer", "outer", "inner"]);
    }

    fn refs(&self, repo: &str) -> String {
        self.git(repo, &["for-each-ref", "--format=%(objectname) %(refname)"])
    }

    /// Clones `url` and checks that it holds exactly the refs of `source` and passes `fsck`.
    fn clone_matches(&self, source: &str, url: &str, into: &str) {
        self.git("", &["clone", "-q", "--mirror", url, into]);
        assert_eq!(self.refs(into), self.refs(source));
        self.git(into, &["fsck", "--full"]);
    }
}

struct Server {
    child: Child,
    http: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(t: &Sandbox, store: &str, args: &[&str]) -> Server {
        let mut child = Command::new(ROCAOS)
            .args(["serve", store, "--http", "127.0.0.1:0"])
            .args(args)
            .current_dir(&t.0)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let line = lines.next().expect("server exited").unwrap();
        let http = line.strip_prefix("rocaos serve HTTP ").expect(&line).to_string();
        thread::spawn(move || lines.for_each(|l| eprintln!("server: {}", l.unwrap_or_default())));
        Server { child, http }
    }

    fn request(&self, method: &str, path: &str, headers: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(&self.http).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\n{headers}Content-Length: 0\r\n\
             Connection: close\r\n\r\n",
            self.http
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        let status = reply.split(' ').nth(1).unwrap().parse().unwrap();
        (status, reply)
    }
}

fn json(text: &str) -> Json {
    Json::parse(text.trim()).unwrap_or_else(|| panic!("not JSON: {text}"))
}

fn number(json: &Json, path: &[&str]) -> u64 {
    let found = path.iter().fold(Some(json), |j, key| j.and_then(|j| j.get(key)));
    found.and_then(Json::u64).unwrap_or_else(|| panic!("no number at {path:?}"))
}

#[test]
fn helper_and_smart_http_pushes_keep_tags_and_history() {
    let t = Sandbox::new("push");
    t.work("work", "sha1", 60);
    t.ok(ROCAOS, "", &["init", "local"]);
    t.ok(ROCAOS, "", &["init", "served"]);
    let server = Server::start(&t, "served", &[]);
    let local = format!("rocaos://{}", t.path("local").display());
    let http = format!("http://{}/", server.http);
    let local_push = ["push", "-q", &local, "--all"];
    let tags = |url: &str| t.git("work", &["push", "-q", url, "--tags"]);

    // No fall back to storing ref by ref.
    let out = t.run("git", "work", &local_push);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && !errors.contains("ref by ref"), "{errors}");
    t.git("work", &["push", "-q", &http, "--all"]);
    tags(&local);
    tags(&http);
    t.clone_matches("work", &local, "c1");
    t.clone_matches("work", &http, "c2");

    // Incremental: a new commit on old history, and a tag of a tag the store already has.
    t.commit("work", "third", "three\n");
    t.git("work", &["tag", "-a", "-m", "again", "again", "outer"]);
    for url in [local.as_str(), http.as_str()] {
        t.git("work", &["push", "-q", url, "main", "again"]);
    }
    t.clone_matches("work", &local, "c3");
    t.clone_matches("work", &http, "c4");
    t.ok(ROCAOS, "", &["fsck", "local"]);
}

#[test]
fn import_git_and_replicate_keep_both_formats() {
    let t = Sandbox::new("import");
    for format in ["sha1", "sha256"] {
        let (work, store, copy) =
            (format!("work-{format}"), format!("store-{format}"), format!("copy-{format}"));
        t.work(&work, format, 40);
        let first = json(&t.ok(ROCAOS, "", &["import-git", &work, &store, "--verify", "--json"]));
        assert_eq!(number(&first, &["objects"]), number(&first, &["objects_stored"]));
        let again = json(&t.ok(ROCAOS, "", &["import-git", &work, &store, "--json"]));
        assert_eq!(number(&again, &["objects_stored"]), 0);

        t.ok(ROCAOS, "", &["replicate", &store, &copy, "--verify"]);
        t.commit(&work, "third", "three\n");
        t.ok(ROCAOS, "", &["import-git", &work, &store]);
        t.ok(ROCAOS, "", &["replicate", &store, &copy, "--verify"]);
        t.ok(ROCAOS, "", &["fsck", &copy]);
        let exported = format!("out-{format}");
        t.ok(ROCAOS, "", &["export-git", &copy, &exported, "--verify"]);
        assert_eq!(t.refs(&exported), t.refs(&work));
    }

    // `POST /replicate` of a running server.
    t.ok(ROCAOS, "", &["init", "served"]);
    let server = Server::start(&t, "served", &[]);
    let url = format!("http://{}", server.http);
    t.ok(ROCAOS, "", &["replicate", "store-sha1", &url]);
    t.clone_matches("work-sha1", &format!("{url}/"), "cloned");
}

/// A blob, a tree naming it and a commit naming the tree.
fn chain(algo: Algo) -> [(Kind, Vec<u8>); 3] {
    let blob = b"contents\n".to_vec();
    let mut tree = b"100644 file\0".to_vec();
    tree.extend_from_slice(object::hash(algo, Kind::Blob, &blob).bytes());
    let commit = format!(
        "tree {}\nauthor t <t@example.com> 0 +0000\ncommitter t <t@example.com> 0 +0000\n\nm\n",
        object::hash(algo, Kind::Tree, &tree)
    );
    [(Kind::Blob, blob), (Kind::Tree, tree), (Kind::Commit, commit.into_bytes())]
}

#[test]
fn a_pack_that_cannot_be_completed_stores_nothing() {
    let t = Sandbox::new("atomic");
    for algo in Algo::ALL {
        let [blob, tree, commit] = chain(algo);
        let ids = [&blob, &tree, &commit].map(|(kind, body)| object::hash(algo, *kind, body));
        let tag = format!("object {}\ntype commit\ntag v\n\nm\n", ids[2]).into_bytes();
        let mut repo = Repo::open_or_create(&t.path(algo.name())).unwrap();

        let incomplete = pack::write(algo, &[blob.clone(), commit.clone()]);
        assert_eq!(repo.ingest_pack(algo, &incomplete).unwrap_err().code, EXIT_CLOSURE);
        let dangling = pack::write(algo, &[blob.clone(), (Kind::Tag, tag.clone())]);
        assert_eq!(repo.ingest_pack(algo, &dangling).unwrap_err().code, EXIT_CLOSURE);
        let mut damaged = pack::write(algo, &[blob.clone(), tree.clone()]);
        *damaged.last_mut().unwrap() ^= 1;
        assert!(repo.ingest_pack(algo, &damaged).is_err());
        for id in &ids {
            assert!(!repo.contains(id).unwrap(), "{id} was stored");
        }

        let all = [(Kind::Tag, tag.clone()), commit, tree, blob];
        repo.ingest_pack(algo, &pack::write(algo, &all)).unwrap();
        let tag_id = object::hash(algo, Kind::Tag, &tag);
        assert_eq!(repo.get(&tag_id).unwrap(), (Kind::Tag, tag));
        assert!(ids.iter().all(|id| repo.contains(id).unwrap()));
    }
}

/// Name, contents and modification time of every file.
fn fingerprint(dir: &Path) -> Vec<(String, Vec<u8>, SystemTime)> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            (path.display().to_string(), fs::read(&path).unwrap(), modified)
        })
        .collect();
    files.sort();
    files
}

#[test]
fn doctor_reports_without_changing_the_store() {
    let t = Sandbox::new("doctor");
    let store = t.path("store");
    // Segments of 1 MiB, so that some are sealed and have a `.ridx`.
    let mut repo = Repo::init(&store, Config { grace_epochs: 2, segment_mb: 1 }).unwrap();
    let mut kept = None;
    let mut state = 1u64;
    for i in 0..40 {
        // Bytes that do not compress.
        let body: Vec<u8> = (0..100_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        let oid = repo.put(Algo::Sha1, Kind::Blob, &body).unwrap();
        if i < 30 {
            let name = format!("refs/tags/t{i}");
            repo.set_ref(&name, oid, None).unwrap();
            kept = Some(oid);
        }
    }
    repo.close(true).unwrap();
    assert!(kept.is_some());

    let before = fingerprint(&store);
    let report = json(&t.ok(ROCAOS, "", &["doctor", "store", "--json"]));
    assert_eq!(before, fingerprint(&store), "doctor changed the store");
    assert_eq!(report.get("ok"), Some(&Json::Bool(true)));
    // The 30 tagged blobs and the catalog are reachable; ten blobs are not, but not yet
    // collected.
    assert!(number(&report, &["objects", "live"]) >= 40);
    assert_eq!(number(&report, &["objects", "tombstoned"]), 0);
    assert!(number(&report, &["objects", "cold_tier"]) > 0);
    assert!(number(&report, &["gc_preview", "would_tombstone"]) >= 10);
    assert_eq!(number(&report, &["wal", "tail_frames"]), 0);
    assert!(number(&report, &["scrub", "records_verified"]) >= 40);

    // The preview says what `gc` then does.
    let out = t.ok(ROCAOS, "", &["gc", "store", "--stage1"]);
    let tombstoned = number(&report, &["gc_preview", "would_tombstone"]);
    assert_eq!(out, format!("stage1: tombstoned {tombstoned}"));
    let report = json(&t.ok(ROCAOS, "", &["doctor", "store", "--json"]));
    assert_eq!(number(&report, &["objects", "tombstoned"]), tombstoned);
    let text = t.ok(ROCAOS, "", &["doctor", "store"]);
    assert!(text.starts_with("status: ok\n"), "{text}");

    // Damage is reported with exit code 3, and still nothing is changed.
    let slab = store.join("pack_delta.000001.slab");
    let mut bytes = fs::read(&slab).unwrap();
    bytes[200] ^= 0xff;
    fs::write(&slab, bytes).unwrap();
    let before = fingerprint(&store);
    let out = t.run(ROCAOS, "", &["doctor", "store", "--json"]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(json(&String::from_utf8_lossy(&out.stdout)).get("ok"), Some(&Json::Bool(false)));
    assert_eq!(before, fingerprint(&store));

    assert_eq!(t.run(ROCAOS, "", &["doctor", "nowhere"]).status.code(), Some(1));
    assert!(!t.path("nowhere").exists());
}

#[test]
fn admin_doctor_and_ui_health_need_the_token() {
    let t = Sandbox::new("admin");
    t.work("work", "sha1", 10);
    t.ok(ROCAOS, "", &["import-git", "work", "store"]);
    let server = Server::start(&t, "store", &["--bearer-token-file", "token"]);
    let bearer = format!("Authorization: Bearer {TOKEN}\r\n");

    assert_eq!(server.request("GET", "/admin/doctor", "").0, 401);
    assert_eq!(server.request("POST", "/admin/doctor", &bearer).0, 405);
    let (status, page) = server.request("GET", "/ui", &bearer);
    assert_eq!(status, 200);
    assert!(page.contains("<h2>Health</h2>") && page.contains("GET /admin/doctor"), "{page}");

    let (status, reply) = server.request("GET", "/admin/doctor", &bearer);
    assert_eq!(status, 200, "{reply}");
    let report = json(reply.split_once("\r\n\r\n").unwrap().1);
    assert_eq!(report.get("ok"), Some(&Json::Bool(true)), "{reply}");
    assert!(number(&report, &["objects", "live"]) > 10);
    assert!(server.request("GET", "/ui", &bearer).1.contains("segment utilization"));

    // The CLI does not copy a store that a server is writing.
    let out = t.run(ROCAOS, "", &["doctor", "store"]);
    assert_eq!(out.status.code(), Some(7), "{}", String::from_utf8_lossy(&out.stderr));
    drop(server);

    let open = Server::start(&t, "store", &[]);
    assert_eq!(open.request("GET", "/admin/doctor", "").0, 403);
    assert!(!open.request("GET", "/ui", "").1.contains("<h2>Health</h2>"));
}

/// Trees in memory.
#[derive(Default)]
struct Memory(HashMap<Oid, (Kind, Vec<u8>)>);

impl Memory {
    fn add(&mut self, kind: Kind, body: Vec<u8>) -> Oid {
        let oid = object::hash(Algo::Sha1, kind, &body);
        self.0.insert(oid, (kind, body));
        oid
    }

    fn tree(&mut self, entries: &[(&str, &str, Oid)]) -> Oid {
        let mut body = Vec::new();
        for (mode, name, oid) in entries {
            body.extend(format!("{mode} {name}\0").into_bytes());
            body.extend_from_slice(oid.bytes());
        }
        self.add(Kind::Tree, body)
    }
}

impl Objects for Memory {
    fn get(&self, oid: &Oid) -> Result<(Kind, Vec<u8>)> {
        self.0.get(oid).cloned().ok_or_else(|| Error::not_found("missing"))
    }

    fn shallow(&self) -> bool {
        false
    }
}

#[test]
fn a_barren_tree_mounted_past_the_depth_limit_is_still_refused() {
    // Deeper recursion is not involved: the walk keeps its own stack.
    let mut memory = Memory::default();
    let blob = memory.add(Kind::Blob, b"nothing here\n".to_vec());
    // Twenty directories without a match, first seen near the root.
    let mut barren = memory.tree(&[("100644", "f", blob)]);
    for _ in 0..20 {
        barren = memory.tree(&[("40000", "d", barren)]);
    }
    let search = |memory: &Memory, root| {
        let options = grep::Options::new(Matcher::new("needle", true, false).unwrap());
        grep::search(memory, root, &options, |_, _, _| Ok(ControlFlow::Continue(())))
    };
    for (wraps, fits) in [(2000, true), (2040, false)] {
        let mut deep = barren;
        for _ in 0..wraps {
            deep = memory.tree(&[("40000", "d", deep)]);
        }
        // `a` is walked first and caches the tree as barren; `b` mounts it far down.
        let root = memory.tree(&[("40000", "a", barren), ("40000", "b", deep)]);
        assert_eq!(search(&memory, root).is_ok(), fits, "{wraps} levels above");
        // The uncached walk agrees.
        let alone = memory.tree(&[("40000", "b", deep)]);
        assert_eq!(search(&memory, alone).is_ok(), fits, "{wraps} levels above, uncached");
    }
}

/// End-to-end bulk push and import against one `fsync` per object. Prints its figures
/// (`--nocapture`); `ROCAOS_BENCH_FILES` sets the size.
#[test]
fn bulk_push_and_import_throughput() {
    let files = env::var("ROCAOS_BENCH_FILES").ok().and_then(|v| v.parse().ok()).unwrap_or(2000);
    let t = Sandbox::new("bench");
    t.work("work", "sha1", files);
    let listed = t.git("work", &["rev-list", "--all", "--objects", "--no-object-names"]);
    let count = listed.lines().count();

    let time = |what: &str, run: &dyn Fn()| {
        let start = Instant::now();
        run();
        let seconds = start.elapsed().as_secs_f64();
        println!("{what}: {count} objects in {seconds:.3} s = {:.0}/s", count as f64 / seconds);
    };
    t.ok(ROCAOS, "", &["init", "pushed"]);
    let url = format!("rocaos://{}", t.path("pushed").display());
    time("git push (one batch)", &|| {
        t.git("work", &["push", "-q", &url, "--all"]);
    });
    t.ok(ROCAOS, "", &["init", "served"]);
    let server = Server::start(&t, "served", &[]);
    let http = format!("http://{}/", server.http);
    time("git push over HTTP (one batch)", &|| {
        t.git("work", &["push", "-q", &http, "--all"]);
    });
    time("import-git (one batch)", &|| {
        t.ok(ROCAOS, "", &["import-git", "work", "imported"]);
    });

    // The same blobs, one durable write each.
    let bodies: Vec<String> = (0..files).map(|i| format!("file number {i}\n").repeat(4)).collect();
    let store = OpenOptions::default().open(t.path("single")).unwrap();
    let start = Instant::now();
    for body in &bodies {
        let _: Sha1Oid =
            rocaos::ObjectStore::post(&store, ObjectKind::Blob, body.as_bytes()).unwrap();
    }
    let seconds = start.elapsed().as_secs_f64();
    println!("per-object writes: {files} objects in {seconds:.3} s = {:.0}/s", files as f64 / seconds);

    t.ok(ROCAOS, "", &["fsck", "pushed"]);
    t.ok(ROCAOS, "", &["fsck", "imported"]);
}
