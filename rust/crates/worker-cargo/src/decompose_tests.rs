use super::*;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "t4-cargo-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn write(&self, rel: &str, text: &str) {
        let p = self.0.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn delta_stages_only_fresh_files_including_replaced_paths() {
    let f = Fixture::new();
    f.write("target/debug/deps/old", "old");
    f.write("target/debug/deps/relinked", "baked dummy");
    for name in ["old", "relinked"] {
        File::options()
            .write(true)
            .open(f.0.join(format!("target/debug/deps/{name}")))
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
            .unwrap();
    }
    let start = SystemTime::now();
    f.write("target/debug/deps/relinked", "real binary");
    f.write("target/debug/deps/new", "new");
    // Assign explicit times: wall-clock now can round below start on filesystems
    // with coarse mtimes. This exercises the inclusive boundary deterministically.
    for name in ["relinked", "new"] {
        File::options()
            .write(true)
            .open(f.0.join(format!("target/debug/deps/{name}")))
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(start))
            .unwrap();
    }
    f.write("child/relinked", "child copy");
    fs::create_dir_all(f.0.join("out/debug/deps")).unwrap();
    link(
        f.0.join("child/relinked"),
        f.0.join("out/debug/deps/relinked"),
    )
    .unwrap();
    stage_delta(&f.0.join("target"), start, &f.0.join("out")).unwrap();
    assert!(!f.0.join("out/debug/deps/old").exists());
    assert_eq!(
        fs::read_to_string(f.0.join("out/debug/deps/relinked")).unwrap(),
        "real binary"
    );
    assert_eq!(
        fs::read_to_string(f.0.join("child/relinked")).unwrap(),
        "child copy"
    );
    assert_eq!(
        fs::read_to_string(f.0.join("out/debug/deps/new")).unwrap(),
        "new"
    );
}

#[test]
fn artifact_union_uses_links_and_keeps_existing_files() {
    let f = Fixture::new();
    f.write("child/debug/a", "artifact");
    f.write("out/debug/keep", "kept");
    link_files(&f.0.join("child"), &f.0.join("out")).unwrap();
    assert!(fs::symlink_metadata(f.0.join("out/debug/a"))
        .unwrap()
        .is_symlink());
    assert_eq!(
        fs::read_to_string(f.0.join("out/debug/a")).unwrap(),
        "artifact"
    );
    link_files(&f.0.join("child"), &f.0.join("out")).unwrap();
    assert_eq!(
        fs::read_to_string(f.0.join("out/debug/keep")).unwrap(),
        "kept"
    );
}

#[test]
fn member_parsing_normalizes_and_deduplicates_deps() {
    let manifest = r#"[package]
name = "app"
[dependencies]
a = { path = "../dep" }
[dev-dependencies]
b = { path = "../dep" }
[[bin]]
name = "app"
path = "bin/app.rs"
"#
    .parse()
    .unwrap();
    let member = parse_member("crates/app", &manifest).unwrap();
    assert_eq!(member.deps, vec!["crates/dep"]);
    assert_eq!(member.target_paths, vec!["bin/app.rs"]);
    assert!(normalize("crates/app", "../../../escape").is_err());
}
