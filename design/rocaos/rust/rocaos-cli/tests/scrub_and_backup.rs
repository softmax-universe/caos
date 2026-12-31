//! `rocaos scrub` next to a live writer, and `rocaos backup` checked by unmodified `git`.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const ROCAOS: &str = env!("CARGO_BIN_EXE_rocaos");
const HELPER: &str = env!("CARGO_BIN_EXE_git-remote-rocaos");

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(program: &str, cwd: &Path, args: &[&str]) -> Output {
    let exe = if program == "git" && Path::new("/usr/bin/git").is_file() {
        "/usr/bin/git"
    } else {
        program
    };
    let bin = Path::new(HELPER).parent().unwrap().to_path_buf();
    let old = env::var_os("PATH").unwrap_or_default();
    let path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&old))).unwrap();
    Command::new(exe)
        .current_dir(cwd)
        .args(args)
        .env("PATH", path)
        .env("HOME", cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap()
}

fn ok(program: &str, cwd: &Path, args: &[&str]) -> String {
    let out = run(program, cwd, args);
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn scrub_and_backup() {
    let root = Scratch(env::temp_dir().join(format!("rocaos_scrub_cli_{}", std::process::id())));
    let dir = root.0.as_path();
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir.join("work")).unwrap();
    let (store, copy) = (dir.join("store"), dir.join("copy"));
    let (store_s, copy_s) = (store.to_str().unwrap(), copy.to_str().unwrap());

    ok(ROCAOS, dir, &["init", store_s]);
    let work = dir.join("work");
    ok("git", &work, &["init", "-q", "-b", "main"]);
    for i in 0..3 {
        fs::write(work.join("f"), format!("revision {i}\n")).unwrap();
        ok("git", &work, &["add", "f"]);
        ok("git", &work, &["commit", "-qm", "step"]);
    }
    ok("git", &work, &["push", "-q", &format!("rocaos://{store_s}"), "main"]);

    assert!(ok(ROCAOS, dir, &["scrub", store_s, "--json"]).starts_with("{\"ok\":true"));
    assert!(ok(ROCAOS, dir, &["backup", store_s, copy_s]).starts_with("ok:"));
    ok(ROCAOS, dir, &["fsck", copy_s]);
    ok("git", dir, &["clone", "-q", &format!("rocaos://{copy_s}"), "clone"]);
    ok("git", &dir.join("clone"), &["fsck", "--full"]);
    assert_eq!(
        ok("git", &dir.join("clone"), &["rev-parse", "HEAD"]),
        ok("git", &work, &["rev-parse", "HEAD"])
    );

    // A writer holds the store: scrub still runs, backup needs the lock.
    {
        let writer = rocaos::Store::open(&store).unwrap();
        ok(ROCAOS, dir, &["scrub", store_s]);
        let out = run(ROCAOS, dir, &["backup", store_s, dir.join("no").to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(7));
        assert!(writer.scrub_online().unwrap().is_clean());
        writer.hot_backup(dir.join("library")).unwrap();
    }

    let slab = copy.join("pack_delta.000001.slab");
    let mut bytes = fs::read(&slab).unwrap();
    bytes[80] ^= 1;
    fs::write(&slab, &bytes).unwrap();
    let out = run(ROCAOS, dir, &["scrub", copy_s, "--json"]);
    assert_eq!(out.status.code(), Some(3));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"seg_id\":1,\"offset\":0,"), "{text}");
    assert!(text.contains("\"failure_kind\":\"record_checksum\""), "{text}");
    assert_eq!(fs::read(&slab).unwrap(), bytes);
}
