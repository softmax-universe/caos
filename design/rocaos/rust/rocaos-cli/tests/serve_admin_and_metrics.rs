//! The online admin endpoints of `rocaos serve` and `rocaos remote-admin`, against a live
//! daemon next to unmodified `git`.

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
        let dir = env::temp_dir().join(format!("rocaos_admin_{name}_{}", std::process::id()));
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

    fn commit(&self, repo: &str, file: &str, data: impl AsRef<[u8]>) -> String {
        fs::write(self.path(repo).join(file), data).unwrap();
        self.git(repo, &["add", "-A"]);
        self.git(repo, &["commit", "-qm", "step"]);
        self.git(repo, &["rev-parse", "HEAD"])
    }

    /// `rocaos remote-admin <server> <args> --bearer-token-file token`
    fn admin(&self, server: &Server, args: &[&str]) -> Output {
        let url = format!("http://{}", server.http);
        let mut all = vec!["remote-admin", url.as_str()];
        all.extend_from_slice(args);
        all.extend(["--bearer-token-file", "token"]);
        self.run(ROCAOS, "", &all)
    }

    fn admin_json(&self, server: &Server, args: &[&str]) -> Json {
        let mut args = args.to_vec();
        args.push("--json");
        let out = self.admin(server, &args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        Json::parse(&String::from_utf8(out.stdout).unwrap()).unwrap()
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
        let udp =
            if args.contains(&"--udp") { address("rocaos serve UDP ") } else { String::new() };
        thread::spawn(move || lines.for_each(|l| eprintln!("server: {}", l.unwrap_or_default())));
        Server { child, http, udp }
    }

    /// A Git URL carrying the token.
    fn url(&self) -> String {
        format!("http://u:{TOKEN}@{}/", self.http)
    }

    fn request(&self, method: &str, path: &str, token: Option<&str>, body: &[u8]) -> (u16, String) {
        let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
        let mut s = TcpStream::connect(&self.http).unwrap();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{auth}\
             Content-Length: {}\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body).unwrap();
        let mut reply = Vec::new();
        s.read_to_end(&mut reply).unwrap();
        let text = String::from_utf8_lossy(&reply);
        let status = text.split(' ').nth(1).unwrap().parse().unwrap();
        (status, text.split_once("\r\n\r\n").unwrap().1.to_string())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn number(json: &Json, key: &str) -> u64 {
    json.get(key).and_then(Json::u64).unwrap_or_else(|| panic!("no number {key} in {json:?}"))
}

fn text<'a>(json: &'a Json, key: &str) -> &'a str {
    json.get(key).and_then(Json::str).unwrap_or_else(|| panic!("no string {key} in {json:?}"))
}

/// The value of one OpenMetrics sample line.
fn sample(metrics: &str, name: &str) -> u64 {
    let line = metrics.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' '));
    line.unwrap_or_else(|| panic!("no sample {name} in {metrics}")).parse().unwrap()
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

#[test]
fn authentication_and_backup_root() {
    let t = Sandbox::new("auth");
    t.ok(ROCAOS, "", &["init", "store"]);
    let endpoints = [
        ("GET", "/metrics"),
        ("GET", "/admin/stats"),
        ("POST", "/admin/scrub"),
        ("POST", "/admin/backup"),
        ("POST", "/admin/gc"),
    ];

    // A server without a token stays open for Git, but not for administration.
    {
        let open = Server::start(&t, &[]);
        for (method, path) in endpoints {
            assert_eq!(open.request(method, path, None, b"").0, 403, "{path}");
        }
    }
    let out = t.run(ROCAOS, "", &["serve", "store", "--http", "127.0.0.1:0", "--backup-root", "b"]);
    assert_eq!(out.status.code(), Some(2));

    // With a token but no --backup-root, backups are off.
    {
        let server = Server::start(&t, &["--bearer-token-file", "token"]);
        let body = br#"{"dst_dir":"x"}"#;
        assert_eq!(server.request("POST", "/admin/backup", Some(TOKEN), body).0, 403);
    }

    let server =
        Server::start(&t, &["--bearer-token-file", "token", "--backup-root", "backups"]);
    for (method, path) in endpoints {
        assert_eq!(server.request(method, path, None, b"").0, 401, "{path}");
        assert_eq!(server.request(method, path, Some("wrong"), b"").0, 401, "{path}");
    }
    let url = format!("http://{}", server.http);
    let out = t.run(ROCAOS, "", &["remote-admin", &url, "stats"]);
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&out.stderr).contains("401"));

    fs::create_dir_all(t.path("outside")).unwrap();
    std::os::unix::fs::symlink(t.path("outside"), t.path("backups/link")).unwrap();
    let absolute = t.path("outside/abs");
    for bad in [
        "../outside",
        "../outside/x",
        "a/../../outside/x",
        absolute.to_str().unwrap(),
        "link",
        "link/x",
        "",
        ".",
        "x.partial-1",
    ] {
        let body = format!("{{\"dst_dir\":\"{bad}\"}}");
        let (status, why) =
            server.request("POST", "/admin/backup", Some(TOKEN), body.as_bytes());
        assert!(status == 400 || status == 403, "{bad}: {status} {why}");
        let out = t.admin(&server, &["backup", bad]);
        assert!(!out.status.success(), "{bad}");
    }
    assert_eq!(fs::read_dir(t.path("outside")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(t.path("backups")).unwrap().count(), 1, "only the symlink");

    for (path, body) in [
        ("/admin/backup", &b"{}"[..]),
        ("/admin/backup", b"not json"),
        ("/admin/gc", br#"{"horizon":-1}"#),
        ("/admin/gc", br#"{"compact_max_live_ratio":2}"#),
        ("/admin/gc", br#"{"advance_epoch":1}"#),
        ("/admin/gc", br#"{"horizn":2}"#),
    ] {
        assert_eq!(server.request("POST", path, Some(TOKEN), body).0, 400, "{path}");
    }
    assert_eq!(server.request("GET", "/admin/gc", Some(TOKEN), b"").0, 405);

    // An absolute path below the root is inside it, and a used one is refused.
    let inside = t.path("backups/day/one");
    t.admin_json(&server, &["backup", inside.to_str().unwrap()]);
    assert_eq!(t.admin(&server, &["backup", "day/one"]).status.code(), Some(4));
}

#[test]
fn metrics_count_what_was_served() {
    let t = Sandbox::new("metrics");
    t.ok(ROCAOS, "", &["init", "store"]);
    let server = Server::start(&t, &["--bearer-token-file", "token"]);
    let fresh = t.admin_json(&server, &["stats"]);
    assert_eq!(number(&fresh, "http_object_requests"), 0);
    assert_eq!(text(&fresh, "last_scrub_status"), "never");

    let body = b"blob 6\0hello\n";
    let (status, reply) = server.request("POST", "/object", Some(TOKEN), body);
    assert_eq!(status, 200);
    let path = format!("/object/{}", reply.trim());
    assert_eq!(server.request("GET", &path, Some(TOKEN), b"").0, 200);
    assert_eq!(server.request("HEAD", &path, Some(TOKEN), b"").0, 200);
    // Refused requests are not counted.
    assert_eq!(server.request("GET", &path, None, b"").0, 401);
    let (_, advert) =
        server.request("GET", "/info/refs?service=git-upload-pack", Some(TOKEN), b"");
    let (status, sync) = server.request("POST", "/sync", Some(TOKEN), b"junk");
    assert_eq!(status, 200);

    let stats = t.admin_json(&server, &["stats"]);
    assert_eq!(number(&stats, "http_object_requests"), 3);
    assert_eq!(number(&stats, "http_object_request_bytes"), body.len() as u64);
    assert_eq!(number(&stats, "http_object_response_bytes"), (reply.len() + body.len()) as u64);
    assert_eq!(number(&stats, "http_git_requests"), 1);
    assert_eq!(number(&stats, "http_git_response_bytes"), advert.len() as u64);
    assert_eq!(number(&stats, "http_sync_requests"), 1);
    assert_eq!(number(&stats, "http_sync_request_bytes"), 4);
    assert!(number(&stats, "http_sync_response_bytes") >= sync.len() as u64);
    assert_eq!(number(&stats, "segments"), 1);
    assert_eq!(number(&stats, "sha1_refs"), 0);
    assert!(number(&stats, "inodes") > 1);
    assert!(number(&stats, "apparent_bytes") > 0 && number(&stats, "physical_bytes") > 0);

    let out = t.admin(&server, &["metrics"]);
    assert!(out.status.success());
    let metrics = String::from_utf8(out.stdout).unwrap();
    assert!(metrics.ends_with("# EOF\n"), "{metrics}");
    assert!(metrics.contains("# TYPE rocaos_http_requests counter\n"));
    assert_eq!(sample(&metrics, "rocaos_http_requests_total{service=\"object\"}"), 3);
    assert_eq!(sample(&metrics, "rocaos_http_requests_total{service=\"git\"}"), 1);
    assert_eq!(sample(&metrics, "rocaos_segments"), 1);
    assert_eq!(sample(&metrics, "rocaos_refs{algo=\"sha1\"}"), 0);
    assert_eq!(sample(&metrics, "rocaos_last_scrub_status{status=\"never\"}"), 1);

    let scrub = t.admin_json(&server, &["scrub"]);
    assert_eq!(scrub.get("ok"), Some(&Json::Bool(true)));
    assert!(number(&scrub, "records") >= 1);
    let stats = t.admin_json(&server, &["stats"]);
    assert_eq!(text(&stats, "last_scrub_status"), "ok");
    assert!(number(&stats, "last_scrub_timestamp") > 1_700_000_000);

    // Damage under the live daemon is reported, not repaired.
    let slab = t.path("store/pack_delta.000001.slab");
    let mut bytes = fs::read(&slab).unwrap();
    bytes[80] ^= 1;
    fs::write(&slab, &bytes).unwrap();
    let out = t.admin(&server, &["scrub", "--json"]);
    assert_eq!(out.status.code(), Some(3));
    let report = Json::parse(&String::from_utf8(out.stdout).unwrap()).unwrap();
    assert!(!report.get("findings").and_then(Json::array).unwrap().is_empty());
    let stats = t.admin_json(&server, &["stats"]);
    assert_eq!(text(&stats, "last_scrub_status"), "corrupt");
    assert_eq!(fs::read(&slab).unwrap(), bytes);
}

#[test]
fn udp_counters_and_fenced_epochs() {
    let t = Sandbox::new("udp");
    t.ok(ROCAOS, "", &["init", "store"]);
    let secret = "11".repeat(32);
    fs::write(
        t.path("leases.json"),
        format!(
            "{{\"leases\":[{{\"grant_id\":7,\"epoch\":2,\"workspace_id\":\"w\",\
             \"secret_hex\":\"{secret}\"}}]}}"
        ),
    )
    .unwrap();
    let server = Server::start(
        &t,
        &["--bearer-token-file", "token", "--udp", "127.0.0.1:0", "--lease-file", "leases.json"],
    );
    t.ok(ROCAOS, "", &["init", "local"]);
    fs::write(t.path("f"), "over udp\n").unwrap();
    let blob = t.ok(ROCAOS, "", &["hash-object", "-w", "local", "f"]);
    t.ok(ROCAOS, "", &["workspace", "create", "local", "w"]);
    t.ok(ROCAOS, "", &["workspace", "put", "local", "w", "f", "100644", &blob]);
    let push = |epoch: &str| {
        let args = ["workspace", "push-udp", "local", "w", &server.udp, "--grant", "7"];
        let mut args = args.to_vec();
        args.extend(["--epoch", epoch, "--secret-hex", &secret]);
        t.run(ROCAOS, "", &args)
    };
    // A lease takes effect when the daemon has read the file.
    thread::sleep(std::time::Duration::from_millis(500));

    assert!(!push("1").status.success());
    let stats = t.admin_json(&server, &["stats"]);
    let fenced = number(&stats, "udp_fenced_stale_epoch");
    assert!(fenced > 0, "{stats:?}");
    assert_eq!(number(&stats, "udp_ops_applied"), 0);

    let out = push("2");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stats = t.admin_json(&server, &["stats"]);
    let applied = number(&stats, "udp_ops_applied");
    assert!(applied >= 2, "{stats:?}");
    assert!(number(&stats, "udp_packets") >= fenced + applied);
    assert!(number(&stats, "udp_sacks_sent") >= applied);
    assert_eq!(number(&stats, "sha1_refs"), 1);
}

#[test]
fn online_backup_and_gc_next_to_git() {
    let t = Sandbox::new("gc");
    t.ok(ROCAOS, "", &["init", "store", "--segment-mb", "1"]);
    let server =
        Server::start(&t, &["--bearer-token-file", "token", "--backup-root", "backups"]);
    let url = server.url();
    t.git("", &["init", "-q", "-b", "main", "a"]);
    let mut tips = Vec::new();
    // Each revision replaces an incompressible file, so old ones are most of the store.
    for i in 0..8 {
        tips.push(t.commit("a", "big", noise(2 * i + 1, 600 << 10)));
    }
    t.git("a", &["push", "-q", &url, "main"]);
    t.git("", &["clone", "-q", &url, "full"]);

    // Backups while pushes and clones go on.
    thread::scope(|s| {
        let pushes = s.spawn(|| {
            for i in 0..4 {
                t.commit("a", "small", format!("{i}\n"));
                t.git("a", &["push", "-q", &url, "main"]);
                t.git("", &["clone", "-q", &url, &format!("during{i}")]);
            }
        });
        for i in 0..3 {
            let report = t.admin_json(&server, &["backup", &format!("b{i}")]);
            assert_eq!(report.get("ok"), Some(&Json::Bool(true)), "{report:?}");
            assert!(number(&report, "records") > 0);
        }
        pushes.join().unwrap();
    });
    let last = t.commit("a", "small", "after\n");
    t.git("a", &["push", "-q", &url, "main"]);
    for i in 0..3 {
        let copy = format!("backups/b{i}");
        t.ok(ROCAOS, "", &["fsck", &copy]);
        let clone = format!("restored{i}");
        t.git("", &["clone", "-q", &format!("rocaos://{}", t.path(&copy).display()), &clone]);
        t.git(&clone, &["fsck", "--full"]);
    }

    let before = t.admin_json(&server, &["stats"]);
    assert!(number(&before, "segments") > 2 && number(&before, "ridx") >= 2, "{before:?}");
    let (mut tombstoned, mut reclaimed) = (0, 0);
    for _ in 0..4 {
        let report = t.admin_json(
            &server,
            &["gc", "--advance-epoch", "--horizon", "2", "--compact", "0.8"],
        );
        assert_eq!(number(&report, "horizon"), 2);
        tombstoned += number(&report, "tombstoned");
        reclaimed += number(&report, "reclaimed");
    }
    assert!(tombstoned > 0 && reclaimed > 0, "{tombstoned} {reclaimed}");
    let after = t.admin_json(&server, &["stats"]);
    assert_eq!(number(&after, "commit_horizon"), 2);
    assert!(number(&after, "apparent_bytes") < number(&before, "apparent_bytes"), "{after:?}");
    assert!(t.admin(&server, &["scrub"]).status.success());
    assert_eq!(server.request("GET", &format!("/object/{}", tips[0]), Some(TOKEN), b"").0, 404);

    // A fresh clone is shallow and sound.
    t.git("", &["clone", "-q", &url, "shallow"]);
    t.git("shallow", &["fsck", "--full"]);
    assert_eq!(t.git("shallow", &["rev-parse", "HEAD"]), last);
    assert_eq!(t.git("shallow", &["rev-list", "--count", "HEAD"]), "3");

    // It pushes, and fetches what others push.
    let theirs = t.commit("shallow", "from_shallow", "s\n");
    t.git("shallow", &["push", "-q", "origin", "main"]);
    t.git("a", &["pull", "-q", "--ff-only", &url, "main"]);
    assert_eq!(t.git("a", &["rev-parse", "HEAD"]), theirs);
    let ours = t.commit("a", "from_a", "a\n");
    t.git("a", &["push", "-q", &url, "main"]);
    t.git("shallow", &["pull", "-q", "--ff-only"]);
    assert_eq!(t.git("shallow", &["rev-parse", "HEAD"]), ours);
    t.git("shallow", &["fsck", "--full"]);

    // A full clone from before the GC, not further behind than the horizon, keeps its history.
    t.git("during3", &["pull", "-q", "--ff-only"]);
    assert_eq!(t.git("during3", &["rev-parse", "HEAD"]), ours);
    assert_eq!(t.git("during3", &["rev-list", "--count", "HEAD"]), "15");
    t.git("during3", &["fsck", "--full"]);

    // One whose tip was pruned has to accept the new boundary.
    t.git("full", &["fetch", "-q", "--update-shallow"]);
    assert_eq!(t.git("full", &["rev-parse", "origin/main"]), ours);
    t.git("full", &["fsck", "--full"]);
}
