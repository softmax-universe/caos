//! A push through the server's real `pre-receive` hook — the server binary,
//! linked under the hook's name exactly as `loose::install_hooks` links it —
//! may not create, move or delete a server-owned ref, nor point a request ref
//! anywhere but at its own name; every other push still lands.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "caos-push-refs-{name}-{}-{:?}",
        std::process::id(),
        std::time::Instant::now()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Fixture {
    root: PathBuf,
    server: PathBuf,
    client: PathBuf,
    a: String,
    b: String,
    tree: String,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = scratch(name);
        let server = root.join("server.git");
        let client = root.join("client");
        let hooks = root.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_server"), hooks.join("pre-receive"))
            .unwrap();
        ok(&root, &["init", "-q", "--bare", server.to_str().unwrap()]);
        // Test-only: the server hands git this in the environment instead.
        ok(
            &server,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );
        ok(
            &root,
            &["init", "-q", "-b", "main", client.to_str().unwrap()],
        );
        ok(
            &client,
            &["remote", "add", "caos", server.to_str().unwrap()],
        );
        std::fs::write(client.join("f"), "a").unwrap();
        ok(&client, &["add", "f"]);
        ok(&client, &["commit", "-q", "-m", "a"]);
        let a = ok(&client, &["rev-parse", "HEAD"]);
        let tree = ok(&client, &["rev-parse", "HEAD^{tree}"]);
        std::fs::write(client.join("f"), "b").unwrap();
        ok(&client, &["commit", "-q", "-am", "b"]);
        let b = ok(&client, &["rev-parse", "HEAD"]);
        Fixture {
            root,
            server,
            client,
            a,
            b,
            tree,
        }
    }

    fn push(&self, refspec: &str) -> Output {
        git(&self.client, &["push", "-q", "--force", "caos", refspec])
    }

    fn server_ref(&self, name: &str) -> String {
        String::from_utf8_lossy(&git(&self.server, &["rev-parse", "--verify", "-q", name]).stdout)
            .trim()
            .to_string()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_push_cannot_write_a_server_owned_ref() {
    let f = Fixture::new("owned");
    for target in [
        format!("refs/caos/res/{}", "c".repeat(40)),
        format!("refs/caos/locator-trees/{}", "c".repeat(40)),
        "refs/caos/seed".to_string(),
        "refs/keys/reader".to_string(),
    ] {
        let out = f.push(&format!("{}:{target}", f.b));
        assert!(!out.status.success(), "push to {target} was accepted");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("written by the server only"), "{stderr}");
        assert_eq!(f.server_ref(&target), "", "{target} was created");
    }
}

#[test]
fn a_push_cannot_move_or_delete_a_server_owned_ref() {
    let f = Fixture::new("move");
    // The server pinned a result (with update-ref, as compute.rs does).
    ok(&f.client, &["push", "-q", "caos", "main"]);
    let pinned = format!("refs/caos/res/{}", "c".repeat(40));
    ok(&f.server, &["update-ref", &pinned, &f.a]);
    assert!(!f.push(&format!("{}:{pinned}", f.b)).status.success());
    assert_eq!(f.server_ref(&pinned), f.a);
    assert!(!f.push(&format!(":{pinned}")).status.success());
    assert_eq!(f.server_ref(&pinned), f.a);
}

#[test]
fn a_request_ref_points_only_at_its_own_name() {
    let f = Fixture::new("req");
    let good = format!("refs/caos/req/{}", f.tree);
    assert!(f.push(&format!("{}:{good}", f.tree)).status.success());
    assert_eq!(f.server_ref(&good), f.tree);
    // Re-pushing the same content is fine (`caos::push` does, after a reset).
    assert!(f.push(&format!("{}:{good}", f.tree)).status.success());
    // Pointing it elsewhere, or deleting it, is not.
    assert!(!f.push(&format!("{}:{good}", f.b)).status.success());
    assert!(!f.push(&format!(":{good}")).status.success());
    assert_eq!(f.server_ref(&good), f.tree);
    let lying = format!("refs/caos/req/{}", "d".repeat(40));
    assert!(!f.push(&format!("{}:{lying}", f.b)).status.success());
    assert_eq!(f.server_ref(&lying), "");
}

#[test]
fn ordinary_pushes_still_land() {
    let f = Fixture::new("ordinary");
    for target in [
        "refs/heads/main",
        "refs/caos/dev",
        "refs/caos/v4/sessions/abc/head",
    ] {
        let out = f.push(&format!("{}:{target}", f.b));
        assert!(
            out.status.success(),
            "{target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(f.server_ref(target), f.b);
    }
    // One bad update refuses the whole push, atomically or not.
    let out = git(
        &f.client,
        &[
            "push",
            "-q",
            "--force",
            "caos",
            &format!("{}:refs/heads/other", f.a),
            &format!("{}:refs/caos/res/{}", f.a, "e".repeat(40)),
        ],
    );
    assert!(!out.status.success());
    assert_eq!(f.server_ref("refs/heads/other"), "");
}
