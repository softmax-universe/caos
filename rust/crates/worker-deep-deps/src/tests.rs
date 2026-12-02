use super::*;
use std::os::unix::fs::PermissionsExt;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "t4-deep-{}-{}",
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
    fn output(&self, roots: &[&str]) -> PathBuf {
        let out = self.0.join("out");
        local(
            path(&self.0.join("src")),
            &out,
            &roots.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        )
        .unwrap();
        out
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn worker_and_local_modes_produce_the_same_content_and_modes() {
    let f = Fixture::new();
    f.write("src/app/nested/DEPS", "../../dep first\n../../dep second\n");
    f.write("src/dep/tool", "executable");
    fs::set_permissions(f.0.join("src/dep/tool"), fs::Permissions::from_mode(0o755)).unwrap();
    let local = f.output(&["app"]);
    let worker = f.0.join("worker");
    fs::create_dir(&worker).unwrap();
    deepen(
        path(&f.0.join("src")),
        "app",
        &worker,
        &mut HashMap::new(),
        &mut Vec::new(),
        false,
    )
    .unwrap();
    for mount in ["first", "second"] {
        let rel = format!("nested/DEEP-DEPS/{mount}/tool");
        let staged = worker.join(&rel);
        let copied = local.join("app").join(&rel);
        assert!(fs::symlink_metadata(&staged).unwrap().is_symlink());
        assert_eq!(fs::read(&staged).unwrap(), fs::read(&copied).unwrap());
        assert_eq!(
            fs::metadata(staged).unwrap().permissions().mode(),
            fs::metadata(copied).unwrap().permissions().mode()
        );
    }
}

#[test]
fn empty_deps_drops_both_deps_and_empty_mount_tree() {
    let f = Fixture::new();
    f.write("src/DEPS", "# empty\n\n");
    f.write("src/own", "kept");
    let out = f.output(&[]);
    assert!(!out.join("DEPS").exists());
    assert!(!out.join("DEEP-DEPS").exists());
    assert_eq!(fs::read_to_string(out.join("own")).unwrap(), "kept");
}

#[test]
fn same_basename_dependencies_stay_distinct() {
    let f = Fixture::new();
    f.write("src/app/DEPS", "../a/shared left\n../b/shared right\n");
    f.write("src/a/shared/value", "left");
    f.write("src/b/shared/value", "right");
    let out = f.output(&["app"]);
    for name in ["left", "right"] {
        assert_eq!(
            fs::read_to_string(out.join(format!("app/DEEP-DEPS/{name}/value"))).unwrap(),
            name
        );
    }
}

#[test]
fn nested_deps_are_deepened_and_shared_mounts_reproduced() {
    let f = Fixture::new();
    f.write("src/app/nested/DEPS", "../../dep first\n../../dep second\n");
    f.write("src/dep/DEPS", "../leaf value\n");
    f.write("src/leaf", "leaf");
    let out = f.output(&["app"]);
    for name in ["first", "second"] {
        assert_eq!(
            fs::read_to_string(out.join(format!("app/nested/DEEP-DEPS/{name}/DEEP-DEPS/value")))
                .unwrap(),
            "leaf"
        );
    }
    assert!(!out.join("app/nested/DEPS").exists());
}

#[test]
fn executable_file_deps_and_own_files_keep_modes() {
    let f = Fixture::new();
    f.write("src/app/DEPS", "../tool tool\n");
    f.write("src/tool", "executable");
    f.write("src/app/worker", "own");
    for p in ["src/tool", "src/app/worker"] {
        fs::set_permissions(f.0.join(p), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = f.output(&["app"]);
    for p in ["app/DEEP-DEPS/tool", "app/worker"] {
        assert_ne!(
            fs::metadata(out.join(p)).unwrap().permissions().mode() & 0o111,
            0
        );
    }
}

#[test]
fn malformed_deps_cycles_and_escaping_paths_fail() {
    let f = Fixture::new();
    f.write("src/app/DEPS", "../dep\n");
    assert!(
        local(path(&f.0.join("src")), &f.0.join("bad"), &["app".into()])
            .unwrap_err()
            .contains("malformed")
    );
    f.write("src/app/DEPS", "../app again\n");
    assert!(
        local(path(&f.0.join("src")), &f.0.join("cycle"), &["app".into()])
            .unwrap_err()
            .contains("cycle")
    );
    assert!(normalize("../escape").is_err());
}

#[test]
fn local_image_layout_dereferences_store_links() {
    let f = Fixture::new();
    f.write("src/store/value", "stored");
    fs::create_dir_all(f.0.join("src/app")).unwrap();
    std::os::unix::fs::symlink(f.0.join("src/store"), f.0.join("src/app/linked")).unwrap();
    let out = f.output(&["app"]);
    assert_eq!(
        fs::read_to_string(out.join("app/linked/value")).unwrap(),
        "stored"
    );
    assert!(!fs::symlink_metadata(out.join("app/linked/value"))
        .unwrap()
        .is_symlink());
}
