//! The setuid worker client is not a general-purpose root CLI. Only immutable
//! CAS metadata and materialization need elevation; caller sources never do.
use std::path::PathBuf;
use std::sync::OnceLock;

pub const SERVER_FILE: &str = "/run/caos/server-url";
pub const NEXT_SOCKET: &str = "/run/caos/next.sock";

unsafe extern "C" {
    fn getuid() -> u32;
    fn geteuid() -> u32;
    fn seteuid(uid: u32) -> i32;
}

#[derive(Clone, Copy)]
struct Identity {
    real: u32,
    effective: u32,
}

impl Identity {
    fn elevated(self) -> bool {
        self.real != self.effective
    }
}

fn identity() -> Identity {
    // Remember the EXEC identity, not a temporarily dropped effective uid.
    static IDS: OnceLock<Identity> = OnceLock::new();
    *IDS.get_or_init(|| Identity {
        real: unsafe { getuid() },
        effective: unsafe { geteuid() },
    })
}

pub fn is_setuid() -> bool {
    identity().elevated()
}

pub fn runner_allowed(real_uid: u32) -> bool {
    real_uid == 0
}

pub fn require_runner_root() -> Result<(), String> {
    if runner_allowed(identity().real) {
        Ok(())
    } else {
        Err("caos runner requires real uid 0; a setuid worker cannot start a runner".into())
    }
}

/// Call at the binary entrypoint, before creating threads or network clients.
/// No ambient config (proxies, TLS paths, temp dirs, Git, loader variables, ...)
/// from the unprivileged caller may cause root IO or influence a root child.
/// Non-setuid host tools and the real-root runner retain their environment.
pub fn initialize_worker() {
    if is_setuid() {
        for (key, _) in std::env::vars_os() {
            std::env::remove_var(key);
        }
        std::env::set_var("PATH", "/usr/bin:/bin");
    }
}

fn configured_path(setuid: bool, supplied: Option<String>, fixed: &str) -> PathBuf {
    if setuid {
        PathBuf::from(fixed)
    } else {
        PathBuf::from(supplied.unwrap_or_else(|| fixed.into()))
    }
}

pub fn cas_dir() -> PathBuf {
    configured_path(is_setuid(), std::env::var(crate::CAS_DIR_ENV).ok(), "/cas")
}

pub fn next_socket() -> PathBuf {
    configured_path(
        is_setuid(),
        std::env::var("CAOS_NEXT_SOCKET").ok(),
        NEXT_SOCKET,
    )
}

pub fn server_url() -> Result<String, String> {
    configured_server(is_setuid(), std::env::var(crate::SERVER_ENV).ok(), || {
        // /run and /run/caos must both be protected against rename/replacement.
        trusted_directory(std::path::Path::new("/run"))?;
        trusted_directory(std::path::Path::new("/run/caos"))?;
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(SERVER_FILE).map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return Err(format!(
                "{SERVER_FILE} must be a root-owned, non-writable regular file"
            ));
        }
        std::fs::read_to_string(SERVER_FILE)
            .map_err(|e| format!("reading root-controlled {SERVER_FILE}: {e}"))
    })
}

fn configured_server(
    setuid: bool,
    supplied: Option<String>,
    trusted: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    if setuid {
        let value = trusted()?;
        if value.trim().is_empty() {
            return Err(format!("empty root-controlled {SERVER_FILE}"));
        }
        Ok(value.trim().into())
    } else {
        supplied.ok_or_else(|| format!("{} must be set to the caos server URL", crate::SERVER_ENV))
    }
}

fn trusted_directory(dir: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{} must be a root-owned, non-writable directory",
            dir.display()
        ));
    }
    Ok(())
}

/// Publish before spawning /worker. No worker-controlled directory or symlink
/// may be used for this configuration, including on a reused container.
pub fn publish_server_url(url: &str) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    trusted_directory(std::path::Path::new("/run"))?;
    let dir = std::path::Path::new(SERVER_FILE).parent().unwrap();
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    trusted_directory(dir)?;
    // Remove any old file without following it. The checked parent is root-only
    // writable; create_new prevents following a symlink even on an unexpected race.
    match std::fs::remove_file(SERVER_FILE) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.to_string()),
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(SERVER_FILE)
        .map_err(|e| e.to_string())?;
    use std::io::Write;
    file.write_all(url.as_bytes()).map_err(|e| e.to_string())?;
    file.set_permissions(std::fs::Permissions::from_mode(0o644))
        .map_err(|e| e.to_string())
}

fn switch_euid(uid: u32) -> Result<(), String> {
    if unsafe { seteuid(uid) } != 0 {
        return Err(format!(
            "seteuid({uid}): {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn with_identity<T>(
    ids: Identity,
    switch: impl Fn(u32) -> Result<(), String>,
    body: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    if !ids.elevated() {
        return body();
    }
    switch(ids.real)?;
    let result = body();
    // Fail closed: restoration failure must not continue privileged operations.
    switch(ids.effective)?;
    result
}

/// Snapshot all caller-source bytes while unprivileged, before any networking
/// (which can start threads). The worker CLI is single-threaded at this point.
pub(crate) fn as_caller<T>(body: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    with_identity(identity(), switch_euid, body)
}

/// Only for CAS-reference metadata (including parent canonicalization and a
/// CAS symlink's own link text). Never read caller-source bytes or walk a source
/// directory here. Callers must propagate credential errors, not treat them as
/// a missing/dangling reference.
pub(crate) fn cas_metadata<T>(body: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let ids = identity();
    with_identity(
        Identity {
            real: ids.effective,
            effective: ids.real,
        },
        switch_euid,
        body,
    )
}

/// Worker commands use HTTP, not git subprocesses. Refuse rather than run an
/// executable, hook or helper controlled by a setuid caller's cwd/config.
pub(crate) fn forbid_root_child() -> Result<(), String> {
    if is_setuid() {
        Err("subprocesses are not permitted in the setuid worker client".into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn only_real_root_may_start_runner() {
        assert!(runner_allowed(0));
        assert!(!runner_allowed(1000));
        assert!(!runner_allowed(65534));
    }

    #[test]
    fn elevated_paths_ignore_environment() {
        for fixed in ["/cas", NEXT_SOCKET] {
            assert_eq!(
                configured_path(true, Some("/attacker".into()), fixed),
                PathBuf::from(fixed)
            );
            assert_eq!(
                configured_path(false, Some("/test".into()), fixed),
                PathBuf::from("/test")
            );
            assert_eq!(configured_path(false, None, fixed), PathBuf::from(fixed));
        }
        assert!(Identity {
            real: 1000,
            effective: 0
        }
        .elevated());
        assert!(!Identity {
            real: 0,
            effective: 0
        }
        .elevated());
    }

    #[test]
    fn elevated_server_never_falls_back_to_caller_environment() {
        assert_eq!(
            configured_server(true, Some("http://attacker".into()), || Ok(
                "http://trusted\n".into()
            ))
            .unwrap(),
            "http://trusted"
        );
        assert_eq!(
            configured_server(true, Some("http://attacker".into()), || Err(
                "missing file".into()
            ))
            .unwrap_err(),
            "missing file"
        );
        assert!(
            configured_server(true, Some("http://attacker".into()), || Ok(String::new())).is_err()
        );
        assert_eq!(
            configured_server(false, Some("http://test".into()), || panic!(
                "host read trusted file"
            ))
            .unwrap(),
            "http://test"
        );
        assert!(configured_server(false, None, || panic!("host read trusted file")).is_err());
    }

    #[test]
    fn restoration_failure_is_not_success() {
        let result = with_identity(
            Identity {
                real: 1000,
                effective: 0,
            },
            |uid| {
                if uid == 0 {
                    Err("restore failed".into())
                } else {
                    Ok(())
                }
            },
            || Ok(42),
        );
        assert_eq!(result.unwrap_err(), "restore failed");
    }

    #[test]
    fn ordinary_invocations_do_not_switch_identity() {
        for uid in [0, 1000] {
            assert_eq!(
                with_identity(
                    Identity {
                        real: uid,
                        effective: uid
                    },
                    |_| panic!("unexpected identity switch"),
                    || Ok(42)
                )
                .unwrap(),
                42
            );
        }
    }

    #[test]
    fn source_read_is_bracketed_even_on_permission_failure() {
        let events = RefCell::new(Vec::new());
        let result: Result<(), String> = with_identity(
            Identity {
                real: 1000,
                effective: 0,
            },
            |uid| {
                events.borrow_mut().push(uid);
                Ok(())
            },
            || {
                assert_eq!(*events.borrow(), [1000]);
                Err("Permission denied".into())
            },
        );
        assert_eq!(result.unwrap_err(), "Permission denied");
        assert_eq!(*events.borrow(), [1000, 0]);
    }

    struct Uploads(RefCell<Vec<Vec<u8>>>);

    impl crate::Transport for Uploads {
        fn put_object(&self, kind: &str, data: &[u8]) -> Result<gix::ObjectId, String> {
            self.0.borrow_mut().push(data.to_vec());
            crate::hash_bytes(kind, data)
        }
        fn has_object(&self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn get_object(&self, _: &str) -> Result<(String, Vec<u8>), String> {
            panic!("unexpected fetch")
        }
        fn server_url(&self) -> Result<String, String> {
            panic!("unexpected server lookup")
        }
    }

    #[test]
    fn snapshotted_directory_never_reopens_sources_during_upload() {
        let dir = crate::scratch_dir().unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/file"), b"caller-readable bytes").unwrap();
        let hashed = crate::hash_path_with_snapshot(None, &dir, true).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let uploads = Uploads(RefCell::new(Vec::new()));
        crate::send(&uploads, &hashed).unwrap();
        assert!(uploads
            .0
            .borrow()
            .iter()
            .any(|data| data == b"caller-readable bytes"));
    }

    #[test]
    fn cas_symlinks_reuse_placeholder_hashes_not_source_bytes() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = crate::scratch_dir().unwrap();
        let cas = dir.join("cas");
        std::fs::create_dir(&cas).unwrap();
        let oid = crate::hash_bytes("blob", b"original").unwrap();
        crate::write_placeholder(&cas.join("value"), "blob", &oid.to_string()).unwrap();
        symlink(cas.join("value"), dir.join("staged")).unwrap();
        let hashed = crate::hash_path_with_snapshot(Some(&cas), &dir.join("staged"), true).unwrap();
        assert_eq!(hashed.oid, oid);
        assert!(matches!(hashed.body, crate::Body::Stored));
        // Out-of-CAS symlinks retain their link text, never dereference root files.
        symlink("/proc/1/environ", dir.join("outside")).unwrap();
        let hashed =
            crate::hash_path_with_snapshot(Some(&cas), &dir.join("outside"), true).unwrap();
        assert!(matches!(hashed.body, crate::Body::Link(_)));
        std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_drop_never_opens_source() {
        let result = with_identity(
            Identity {
                real: 1000,
                effective: 0,
            },
            |_| Err("drop failed".into()),
            || -> Result<(), String> { panic!("source opened") },
        );
        assert_eq!(result.unwrap_err(), "drop failed");
    }
}
