//! Native macOS backend (`--backend=macos` / `CAOS_RUNNER_BACKEND=macos`) for
//! `caos-runnerd`.
//!
//! Each configured `host://<profile>=<slots>[:preserve_home]` advertises
//! `required: {"base": <git_blob_oid(profile)>}` to `POST /runner/poll`, never
//! polling `{}`. Jobs run in isolated `<work_root>/<nonce>` directories (`0700`)
//! via `<CAOS_BIN> runner --job=-` in a dedicated process group (`setpgid(0, 0)`),
//! with single-shot exit (`CAOS_RUNNER_TTL_MS=0`), atomic PGID + `simctl` teardown,
//! startup orphan reaping (`kern.boottime` + `proc_pidinfo`/`proc_listpgrppids`),
//! and async-signal-safe `SIGTERM`/`SIGINT` self-pipe graceful shutdown + requeue.

#[cfg(any(target_os = "macos", test))]
mod imp {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    const ENV_HOST_PROFILES: &str = "CAOS_HOST_PROFILES";
    const ENV_PREFLIGHT_PREFIX: &str = "CAOS_MACOS_PREFLIGHT_CMD";
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) const ENV_MACOS_PATH: &str = "CAOS_MACOS_PATH";
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) const ENV_MACOS_PASSTHROUGH: &str = "CAOS_MACOS_PASSTHROUGH_ENV";
    const DEFAULT_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct HostProfile {
        pub(crate) name: String,
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        pub(crate) image_oid: String,
        pub(crate) slots: u32,
        pub(crate) preserve_home: bool,
        pub(crate) preflight_cmd: Option<String>,
    }

    pub(crate) struct MacosConfig {
        pub(crate) server_url: String,
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        pub(crate) token: Option<String>,
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        pub(crate) profiles: Vec<HostProfile>,
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        pub(crate) work_root: PathBuf,
        pub(crate) caos_bin: String,
        pub(crate) worker_bin: String,
        pub(crate) user_home: Option<String>,
        pub(crate) user_name: Option<String>,
        pub(crate) developer_dir: Option<String>,
        pub(crate) custom_path: Option<String>,
        pub(crate) passthrough_env: Vec<(String, String)>,
    }

    pub(crate) struct MacosJob {
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        pub(crate) arg_tree: String,
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        pub(crate) nonce: String,
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        pub(crate) image_ref: String,
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        pub(crate) payload: String,
        pub(crate) secret_values: Vec<String>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct JobMeta {
        pub(crate) boottime_sec: i64,
        pub(crate) boottime_usec: i32,
        pub(crate) owner_pid: i32,
        pub(crate) worker_pgid: i32,
        pub(crate) leader_start_sec: u64,
        pub(crate) leader_start_usec: u64,
        pub(crate) req: String,
        pub(crate) nonce: String,
    }

    impl JobMeta {
        pub(crate) fn to_json(&self) -> String {
            serde_json::json!({
                "boottime_sec": self.boottime_sec,
                "boottime_usec": self.boottime_usec,
                "owner_pid": self.owner_pid,
                "worker_pgid": self.worker_pgid,
                "leader_start_sec": self.leader_start_sec,
                "leader_start_usec": self.leader_start_usec,
                "req": self.req,
                "nonce": self.nonce,
            })
            .to_string()
        }

        pub(crate) fn from_json(text: &str) -> Option<Self> {
            let v: serde_json::Value = serde_json::from_str(text).ok()?;
            Some(Self {
                boottime_sec: v.get("boottime_sec")?.as_i64()?,
                boottime_usec: v.get("boottime_usec")?.as_i64()?.try_into().ok()?,
                owner_pid: v.get("owner_pid")?.as_i64()?.try_into().ok()?,
                worker_pgid: v.get("worker_pgid")?.as_i64()?.try_into().ok()?,
                leader_start_sec: v.get("leader_start_sec")?.as_u64()?,
                leader_start_usec: v.get("leader_start_usec")?.as_u64()?,
                req: v.get("req")?.as_str()?.to_string(),
                nonce: v.get("nonce")?.as_str()?.to_string(),
            })
        }
    }

    /// Exact git blob SHA-1 hex digest: `sha1("blob <len>\0<content>")`.
    pub(crate) fn git_blob_oid(content: &[u8]) -> String {
        use sha1::{Digest, Sha1};
        let mut hasher = Sha1::new();
        hasher.update(format!("blob {}\0", content.len()).as_bytes());
        hasher.update(content);
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn is_valid_host_spec(spec: &str) -> bool {
        !spec.is_empty()
            && !spec.starts_with('-')
            && spec
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
            && !spec
                .split('/')
                .any(|c| c.is_empty() || c == "." || c == "..")
    }

    fn is_safe_nonce(nonce: &str) -> bool {
        !nonce.is_empty()
            && nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }

    fn env_slug(s: &str) -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect()
    }

    pub(crate) fn profile_preflight_keys(profile: &str) -> (String, String) {
        let spec = profile.strip_prefix("host://").unwrap_or(profile);
        let full = format!("{ENV_PREFLIGHT_PREFIX}_{}", env_slug(spec));
        let leaf = spec.rsplit('/').next().unwrap_or(spec);
        let leaf_key = format!("{ENV_PREFLIGHT_PREFIX}_{}", env_slug(leaf));
        (full, leaf_key)
    }

    fn resolve_preflight_cmd<F>(profile: &str, lookup_env: &F) -> Option<String>
    where
        F: Fn(&str) -> Option<String>,
    {
        let (full_key, leaf_key) = profile_preflight_keys(profile);
        for key in [&full_key, &leaf_key] {
            if let Some(val) = lookup_env(key) {
                let trimmed = val.trim();
                return (!trimmed.is_empty()).then(|| trimmed.to_string());
            }
        }
        lookup_env(ENV_PREFLIGHT_PREFIX)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// Parse `CAOS_HOST_PROFILES` (`<profile>=<slots>[:preserve_home],...`).
    pub(crate) fn parse_host_profiles_with<F>(
        raw: &str,
        lookup_env: F,
    ) -> Result<Vec<HostProfile>, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("{ENV_HOST_PROFILES} must not be empty"));
        }
        let mut seen = HashSet::new();
        let mut profiles = Vec::new();
        for entry in trimmed.split(',') {
            let item = entry.trim();
            if item.is_empty() {
                return Err(format!(
                    "invalid empty entry in {ENV_HOST_PROFILES}: {raw:?}"
                ));
            }
            let (profile, spec) = item.split_once('=').ok_or_else(|| {
                format!(
                    "invalid profile entry {item:?}: expected <profile>=<slots>[:preserve_home]"
                )
            })?;
            let profile = profile.trim();
            let host_spec = profile
                .strip_prefix("host://")
                .filter(|s| is_valid_host_spec(s))
                .ok_or_else(|| {
                    format!("invalid host profile {profile:?}: expected host://<spec>")
                })?;
            let _ = host_spec;
            if !seen.insert(profile.to_string()) {
                return Err(format!("duplicate host profile {profile:?}"));
            }

            let mut parts = spec.trim().split(':');
            let slots_str = parts.next().unwrap_or("");
            let slots: u32 = slots_str
                .trim()
                .parse()
                .map_err(|_| format!("invalid slot count {slots_str:?} for {profile}"))?;
            if slots == 0 {
                return Err(format!("slot count for {profile} must be >= 1"));
            }

            let mut preserve_home = false;
            for flag in parts {
                match flag.trim() {
                    "preserve_home" => preserve_home = true,
                    other => {
                        return Err(format!(
                        "unknown profile option {other:?} for {profile} (supported: preserve_home)"
                    ));
                    }
                }
            }

            profiles.push(HostProfile {
                name: profile.to_string(),
                image_oid: git_blob_oid(profile.as_bytes()),
                slots,
                preserve_home,
                preflight_cmd: resolve_preflight_cmd(profile, &lookup_env),
            });
        }
        Ok(profiles)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn parse_host_profiles(raw: &str) -> Result<Vec<HostProfile>, String> {
        parse_host_profiles_with(raw, |k| std::env::var(k).ok())
    }

    pub(crate) fn child_path_env(
        caos_bin: &str,
        user_home: Option<&str>,
        custom_path: Option<&str>,
    ) -> String {
        let mut entries = Vec::new();
        if let Some(dir) = Path::new(caos_bin).parent() {
            if !dir.as_os_str().is_empty() {
                entries.push(dir.display().to_string());
            }
        }
        if let Some(custom) = custom_path.map(str::trim).filter(|s| !s.is_empty()) {
            entries.push(custom.to_string());
        } else {
            if let Some(home) = user_home.map(str::trim).filter(|s| !s.is_empty()) {
                entries.push(format!("{home}/.cargo/bin"));
                entries.push(format!("{home}/.local/bin"));
            }
            entries.push(DEFAULT_PATH.to_string());
        }
        entries.join(":")
    }

    fn is_reserved_child_env_key(key: &str) -> bool {
        key.starts_with("CAOS_")
            || matches!(
                key,
                "HOME"
                    | "TMPDIR"
                    | "PATH"
                    | "LANG"
                    | "USER"
                    | "LOGNAME"
                    | "GIT_TERMINAL_PROMPT"
                    | "RUSTUP_HOME"
                    | "CARGO_HOME"
                    | "DEVELOPER_DIR"
            )
    }

    pub(crate) fn parse_passthrough_env_with<F>(
        raw: &str,
        lookup_env: F,
    ) -> Result<Vec<(String, String)>, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for item in raw.split(',') {
            let key = item.trim();
            if key.is_empty() {
                continue;
            }
            if !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || key.as_bytes()[0].is_ascii_digit()
            {
                return Err(format!(
                    "invalid env var name {key:?} in {ENV_MACOS_PASSTHROUGH}"
                ));
            }
            if is_reserved_child_env_key(key) {
                return Err(format!(
                    "reserved env var {key:?} is not allowed in {ENV_MACOS_PASSTHROUGH}"
                ));
            }
            if seen.insert(key.to_string()) {
                if let Some(val) = lookup_env(key) {
                    out.push((key.to_string(), val));
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn child_env_vars(
        config: &MacosConfig,
        profile: &HostProfile,
        job_dir: &Path,
    ) -> Result<Vec<(String, String)>, String> {
        let home = if profile.preserve_home {
            config
                .user_home
                .clone()
                .ok_or_else(|| "HOME missing for :preserve_home profile".to_string())?
        } else {
            job_dir.join("home").to_string_lossy().into_owned()
        };
        let mut vars: Vec<(String, String)> = vec![
            ("CAOS_SERVER_URL".to_string(), config.server_url.clone()),
            (
                "CAOS_CAS_DIR".to_string(),
                job_dir.join("cas").to_string_lossy().into_owned(),
            ),
            (
                "CAOS_SECRET_DIR".to_string(),
                job_dir.join("secret").to_string_lossy().into_owned(),
            ),
            ("CAOS_WORKER_BIN".to_string(), config.worker_bin.clone()),
            ("CAOS_RUNNER_TTL_MS".to_string(), "0".to_string()),
            (
                "TMPDIR".to_string(),
                job_dir.join("tmp").to_string_lossy().into_owned(),
            ),
            (
                "CAOS_DERIVED_DATA".to_string(),
                job_dir.join("derived_data").to_string_lossy().into_owned(),
            ),
            (
                "CAOS_SIM_SET".to_string(),
                job_dir.join("sim").to_string_lossy().into_owned(),
            ),
            ("HOME".to_string(), home),
            (
                "PATH".to_string(),
                child_path_env(
                    &config.caos_bin,
                    config.user_home.as_deref(),
                    config.custom_path.as_deref(),
                ),
            ),
            ("LANG".to_string(), "en_US.UTF-8".to_string()),
            ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
        ];
        let resolved_user = config
            .user_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                config
                    .user_home
                    .as_deref()
                    .and_then(|h| Path::new(h).file_name())
                    .and_then(|n| n.to_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        if let Some(user) = resolved_user {
            vars.push(("USER".to_string(), user.clone()));
            vars.push(("LOGNAME".to_string(), user));
        }
        if !profile.preserve_home {
            if let Some(host_home) = config
                .user_home
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                vars.push(("RUSTUP_HOME".to_string(), format!("{host_home}/.rustup")));
                vars.push((
                    "CARGO_HOME".to_string(),
                    job_dir.join("home/.cargo").to_string_lossy().into_owned(),
                ));
            }
        }
        if let Some(dev_dir) = &config.developer_dir {
            vars.push(("DEVELOPER_DIR".to_string(), dev_dir.clone()));
        }
        for (k, v) in &config.passthrough_env {
            vars.push((k.clone(), v.clone()));
        }
        Ok(vars)
    }

    pub(crate) fn extract_secret_values(job: &serde_json::Value) -> Vec<String> {
        match job.get("secrets") {
            Some(serde_json::Value::Object(map)) => map
                .values()
                .filter_map(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn mask_secrets(log: String, secret_values: &[String]) -> String {
        let mut values: Vec<&str> = secret_values
            .iter()
            .map(String::as_str)
            .filter(|v| !v.is_empty())
            .collect();
        if values.is_empty() || log.is_empty() {
            return log;
        }
        values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        let mut out = String::with_capacity(log.len());
        let mut i = 0;
        while i < log.len() {
            if let Some(&matched) = values.iter().find(|&&v| log[i..].starts_with(v)) {
                out.push_str("[redacted secret]");
                i += matched.len();
            } else {
                let ch = log[i..].chars().next().expect("non-empty tail");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        out
    }

    pub(crate) fn macos_job_from_poll(
        job: crate::Job,
        raw: serde_json::Value,
    ) -> Result<MacosJob, String> {
        if !is_safe_nonce(&job.nonce) {
            return Err(format!("unsafe job nonce {:?}", job.nonce));
        }
        Ok(MacosJob {
            arg_tree: job.arg_tree,
            nonce: job.nonce,
            image_ref: job.image_ref,
            payload: job.payload,
            secret_values: extract_secret_values(&raw),
        })
    }

    #[cfg(test)]
    pub(crate) fn parse_job_reply(body: &str) -> Result<Option<MacosJob>, String> {
        crate::parse_poll_response(body)?
            .map(|(job, raw)| macos_job_from_poll(job, raw))
            .transpose()
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn run(_server_url: String, _token: Option<String>) -> Result<(), String> {
    Err("--backend=macos is only supported on macOS (aarch64-apple-darwin)".to_string())
}

#[cfg(target_os = "macos")]
mod darwin {
    use super::imp::*;
    use crate::{poll_job, post_failure_payload, post_result_json, POLL_RETRY};
    use std::ffi::c_void;
    use std::io::{Read, Write};
    use std::os::fd::RawFd;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    const ENV_HOST_PROFILES: &str = "CAOS_HOST_PROFILES";
    const ENV_WORK_ROOT: &str = "CAOS_MACOS_WORK_ROOT";
    const ENV_CAOS_BIN: &str = "CAOS_BIN";
    const ENV_WORKER_BIN: &str = "CAOS_WORKER_BIN";
    const ENV_DEVELOPER_DIR: &str = "DEVELOPER_DIR";
    const ENV_PREFLIGHT_TIMEOUT_SECS: &str = "CAOS_MACOS_PREFLIGHT_TIMEOUT_SECS";

    const META_FILE: &str = ".meta.json";
    const REQUEUE_TIMEOUT_SECS: u64 = 5;
    const ORPHAN_STALE_AGE: Duration = Duration::from_secs(10);
    const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
    const DEFAULT_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(15);

    fn default_bin_path(env_key: &str, sibling_names: &[&str], fallback: &str) -> String {
        if let Ok(val) = std::env::var(env_key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                for sibling_name in sibling_names {
                    let candidate = dir.join(sibling_name);
                    if candidate.is_file() {
                        return candidate.to_string_lossy().into_owned();
                    }
                }
            }
        }
        fallback.to_string()
    }

    fn config_from_env(server_url: String, token: Option<String>) -> Result<MacosConfig, String> {
        let raw_profiles = std::env::var(ENV_HOST_PROFILES)
            .map_err(|_| format!("{ENV_HOST_PROFILES} is required for --backend=macos"))?;
        let profiles = parse_host_profiles(&raw_profiles)?;
        let user_home = std::env::var("HOME")
            .ok()
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty());
        if profiles.iter().any(|p| p.preserve_home) && user_home.is_none() {
            return Err("HOME must be set when a profile uses :preserve_home".to_string());
        }
        let work_root = match std::env::var(ENV_WORK_ROOT) {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
            _ => {
                let home = user_home.as_deref().ok_or_else(|| {
                    format!("either {ENV_WORK_ROOT} or HOME must be set for --backend=macos")
                })?;
                PathBuf::from(home).join("Library/Caches/caos-runnerd/runs")
            }
        };
        let caos_bin = default_bin_path(ENV_CAOS_BIN, &["caos"], "caos");
        let worker_bin = default_bin_path(
            ENV_WORKER_BIN,
            &["caos-worker-runner", "worker-runner"],
            "caos-worker-runner",
        );
        let developer_dir = std::env::var(ENV_DEVELOPER_DIR)
            .ok()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty());
        let custom_path = std::env::var(ENV_MACOS_PATH)
            .ok()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let user_name = std::env::var("USER")
            .ok()
            .or_else(|| std::env::var("LOGNAME").ok())
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty());
        let passthrough_env = match std::env::var(ENV_MACOS_PASSTHROUGH) {
            Ok(raw) if !raw.trim().is_empty() => {
                parse_passthrough_env_with(&raw, |k| std::env::var(k).ok())?
            }
            _ => Vec::new(),
        };

        Ok(MacosConfig {
            server_url,
            token,
            profiles,
            work_root,
            caos_bin,
            worker_bin,
            user_home,
            user_name,
            developer_dir,
            custom_path,
            passthrough_env,
        })
    }

    fn post_requeue(config: &MacosConfig, req: &str, nonce: &str) -> Result<(), String> {
        let body = serde_json::json!({
            "req": req,
            "nonce": nonce,
            "requeue": true,
        });
        post_result_json(
            &config.server_url,
            config.token.as_deref(),
            &body,
            REQUEUE_TIMEOUT_SECS,
        )
    }

    fn post_macos_failure(
        config: &MacosConfig,
        job: &MacosJob,
        error: &str,
        log: &str,
    ) -> Result<(), String> {
        post_failure_payload(
            &config.server_url,
            config.token.as_deref(),
            &job.arg_tree,
            &job.nonce,
            error,
            log,
        )
    }

    fn make_tree_writable_and_remove(path: &Path) -> std::io::Result<()> {
        fn chmod_tree(p: &Path) {
            let Ok(meta) = std::fs::symlink_metadata(p) else {
                return;
            };
            if meta.file_type().is_symlink() {
                return;
            }
            if meta.is_dir() {
                let mut perms = meta.permissions();
                perms.set_mode(perms.mode() | 0o700);
                let _ = std::fs::set_permissions(p, perms);
                if let Ok(entries) = std::fs::read_dir(p) {
                    for entry in entries.flatten() {
                        chmod_tree(&entry.path());
                    }
                }
            } else {
                let mut perms = meta.permissions();
                perms.set_mode(perms.mode() | 0o600);
                let _ = std::fs::set_permissions(p, perms);
            }
        }
        chmod_tree(path);
        std::fs::remove_dir_all(path)
    }

    fn remove_dir_all_force(path: &Path) {
        let err = match std::fs::remove_dir_all(path) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(1 | 13)) =>
            {
                match make_tree_writable_and_remove(path) {
                    Ok(()) => return,
                    Err(e2) if e2.kind() == std::io::ErrorKind::NotFound => return,
                    Err(e2) => e2,
                }
            }
            Err(e) => e,
        };
        eprintln!("caos-runnerd: failed removing {}: {err}", path.display());
    }

    fn shutdown_job_simulators(sim_dir: &Path) {
        let has_entries = std::fs::read_dir(sim_dir)
            .ok()
            .and_then(|mut it| it.next())
            .is_some();
        if !has_entries {
            return;
        }
        let _ = Command::new("xcrun")
            .args(["simctl", "--set"])
            .arg(sim_dir)
            .args(["shutdown", "all"])
            .output();
    }

    const SIGINT: i32 = 2;
    const SIGKILL: i32 = 9;
    const SIGTERM: i32 = 15;
    const ESRCH: i32 = 3;
    const EINTR: i32 = 4;
    const CTL_KERN: i32 = 1;
    const KERN_BOOTTIME: i32 = 21;
    const PROC_PIDTBSDINFO: i32 = 3;
    const F_GETFL: i32 = 3;
    const F_SETFL: i32 = 4;
    const F_SETFD: i32 = 2;
    const FD_CLOEXEC: i32 = 1;
    const O_NONBLOCK: i32 = 4;

    static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
    static WAKE_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

    #[repr(C)]
    struct Timeval {
        tv_sec: i64,
        tv_usec: i32,
        _pad: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct ProcBsdInfo {
        pub pbi_flags: u32,
        pub pbi_status: u32,
        pub pbi_xstatus: u32,
        pub pbi_pid: u32,
        pub pbi_ppid: u32,
        pub pbi_uid: u32,
        pub pbi_gid: u32,
        pub pbi_ruid: u32,
        pub pbi_rgid: u32,
        pub pbi_svuid: u32,
        pub pbi_svgid: u32,
        pub rfu_1: u32,
        pub pbi_comm: [u8; 16],
        pub pbi_name: [u8; 32],
        pub pbi_nfiles: u32,
        pub pbi_pgid: u32,
        pub pbi_pjobc: u32,
        pub e_tdev: u32,
        pub e_tpgid: u32,
        pub pbi_nice: i32,
        pub pbi_start_tvsec: u64,
        pub pbi_start_tvusec: u64,
    }

    #[repr(C)]
    struct SigAction {
        sa_handler: usize,
        sa_mask: u32,
        sa_flags: i32,
    }

    extern "C" {
        fn __error() -> *mut i32;
        fn sysctl(
            name: *const i32,
            namelen: u32,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *const c_void,
            newlen: usize,
        ) -> i32;
        fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut c_void,
            buffersize: i32,
        ) -> i32;
        fn proc_listpgrppids(pgrpid: i32, buffer: *mut c_void, buffersize: i32) -> i32;
        fn kill(pid: i32, sig: i32) -> i32;
        fn killpg(pgrp: i32, sig: i32) -> i32;
        fn setpgid(pid: i32, pgid: i32) -> i32;
        fn getpgrp() -> i32;
        fn pipe(fds: *mut i32) -> i32;
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        fn read(fd: i32, buf: *mut c_void, count: usize) -> isize;
        fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
        fn sigaction(sig: i32, act: *const SigAction, oact: *mut SigAction) -> i32;
    }

    extern "C" fn handle_shutdown_signal(_signum: i32) {
        let saved_errno = unsafe { *__error() };
        SHUTTING_DOWN.store(true, Ordering::Release);
        let fd = WAKE_WRITE_FD.load(Ordering::Acquire);
        if fd >= 0 {
            let byte: u8 = 1;
            unsafe {
                let _ = write(fd, (&byte as *const u8).cast::<c_void>(), 1);
            }
        }
        unsafe {
            *__error() = saved_errno;
        }
    }

    fn install_signal_handlers() -> Result<RawFd, String> {
        let mut fds = [-1i32; 2];
        if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
            return Err(format!("pipe: {}", std::io::Error::last_os_error()));
        }
        let (read_fd, write_fd) = (fds[0], fds[1]);
        unsafe {
            let _ = fcntl(read_fd, F_SETFD, FD_CLOEXEC);
            let _ = fcntl(write_fd, F_SETFD, FD_CLOEXEC);
            let flags = fcntl(write_fd, F_GETFL, 0);
            if flags >= 0 {
                let _ = fcntl(write_fd, F_SETFL, flags | O_NONBLOCK);
            }
        }
        SHUTTING_DOWN.store(false, Ordering::Release);
        WAKE_WRITE_FD.store(write_fd, Ordering::Release);

        let sa = SigAction {
            sa_handler: handle_shutdown_signal as *const () as usize,
            sa_mask: 0,
            sa_flags: 0,
        };
        for sig in [SIGINT, SIGTERM] {
            if unsafe { sigaction(sig, &sa, std::ptr::null_mut()) } != 0 {
                return Err(format!(
                    "sigaction({sig}): {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(read_fd)
    }

    pub(super) fn current_boottime() -> Result<(i64, i32), String> {
        let mib = [CTL_KERN, KERN_BOOTTIME];
        let mut tv = Timeval {
            tv_sec: 0,
            tv_usec: 0,
            _pad: 0,
        };
        let mut size = std::mem::size_of::<Timeval>();
        let rc = unsafe {
            sysctl(
                mib.as_ptr(),
                2,
                (&mut tv as *mut Timeval).cast::<c_void>(),
                &mut size,
                std::ptr::null(),
                0,
            )
        };
        if rc != 0 {
            return Err(format!(
                "sysctl kern.boottime: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok((tv.tv_sec, tv.tv_usec))
    }

    pub(super) fn proc_bsd_info(pid: i32) -> Result<ProcBsdInfo, i32> {
        if pid <= 0 {
            return Err(ESRCH);
        }
        let mut info = unsafe { std::mem::zeroed::<ProcBsdInfo>() };
        let expected = std::mem::size_of::<ProcBsdInfo>() as i32;
        let rc = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut ProcBsdInfo).cast::<c_void>(),
                expected,
            )
        };
        if rc == expected {
            Ok(info)
        } else {
            let err = std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(ESRCH);
            Err(if err == 0 { ESRCH } else { err })
        }
    }

    /// Note: on macOS `proc_listpgrppids(pgrpid, buf, bufsize_bytes)` returns the
    /// number of PIDs written to `buf` (NOT bytes).
    pub(super) fn list_pgrp_pids(pgid: i32) -> Vec<i32> {
        if pgid <= 0 {
            return Vec::new();
        }
        let mut cap = 256usize;
        loop {
            let mut buf = vec![0i32; cap];
            let byte_len = (buf.len() * std::mem::size_of::<i32>()) as i32;
            let count =
                unsafe { proc_listpgrppids(pgid, buf.as_mut_ptr().cast::<c_void>(), byte_len) };
            if count <= 0 {
                return Vec::new();
            }
            let count = count as usize;
            if count < buf.len() || cap >= 65536 {
                buf.truncate(count.min(buf.len()));
                return buf;
            }
            cap *= 2;
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum OrphanAction {
        SkipLiveOwner,
        Clean { kill_pgid: bool },
    }

    pub(super) fn decide_orphan_action(
        meta: &JobMeta,
        cur_boot: (i64, i32),
        my_pid: i32,
        my_pgrp: i32,
    ) -> OrphanAction {
        if (meta.boottime_sec, meta.boottime_usec) != cur_boot {
            return OrphanAction::Clean { kill_pgid: false };
        }
        if meta.owner_pid == my_pid {
            return OrphanAction::SkipLiveOwner;
        }
        let alive = unsafe { kill(meta.owner_pid, 0) } == 0;
        if alive {
            match proc_bsd_info(meta.owner_pid) {
                Err(ESRCH) => {}
                Ok(owner_info)
                    if owner_info.pbi_start_tvsec > meta.leader_start_sec.saturating_add(1) => {}
                Ok(_) | Err(_) => return OrphanAction::SkipLiveOwner,
            }
        } else {
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if errno != ESRCH {
                // Unexpected permission/process state: do not clobber if owner state is unclear.
                return OrphanAction::SkipLiveOwner;
            }
        }
        if meta.worker_pgid <= 1 || meta.worker_pgid == my_pgrp {
            return OrphanAction::Clean { kill_pgid: false };
        }
        let kill_pgid = match proc_bsd_info(meta.worker_pgid) {
            Ok(info) => {
                (info.pbi_start_tvsec, info.pbi_start_tvusec)
                    == (meta.leader_start_sec, meta.leader_start_usec)
            }
            Err(ESRCH) => list_pgrp_pids(meta.worker_pgid).into_iter().any(|pid| {
                proc_bsd_info(pid).is_ok_and(|info| {
                    info.pbi_pgid == meta.worker_pgid as u32
                        && (info.pbi_start_tvsec, info.pbi_start_tvusec)
                            >= (meta.leader_start_sec, meta.leader_start_usec)
                })
            }),
            Err(_) => false,
        };
        OrphanAction::Clean { kill_pgid }
    }

    pub(super) fn reap_orphans(config: &MacosConfig) {
        let Ok(entries) = std::fs::read_dir(&config.work_root) else {
            return;
        };
        let cur_boot = match current_boottime() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("caos-runnerd: orphan reaper skipped: {e}");
                return;
            }
        };
        let my_pid = std::process::id() as i32;
        let my_pgrp = unsafe { getpgrp() };

        for entry in entries.flatten() {
            let job_dir = entry.path();
            if !job_dir.is_dir() {
                continue;
            }
            let meta_path = job_dir.join(META_FILE);
            let Ok(meta_text) = std::fs::read_to_string(&meta_path) else {
                let stale = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age >= ORPHAN_STALE_AGE);
                if stale {
                    remove_dir_all_force(&job_dir);
                }
                continue;
            };
            let Some(meta) = JobMeta::from_json(&meta_text) else {
                remove_dir_all_force(&job_dir);
                continue;
            };
            match decide_orphan_action(&meta, cur_boot, my_pid, my_pgrp) {
                OrphanAction::SkipLiveOwner => continue,
                OrphanAction::Clean { kill_pgid } => {
                    if kill_pgid {
                        eprintln!(
                            "caos-runnerd: reaping orphan pgid {} for nonce {}",
                            meta.worker_pgid, meta.nonce
                        );
                        unsafe {
                            let _ = killpg(meta.worker_pgid, SIGKILL);
                        }
                    } else {
                        eprintln!(
                            "caos-runnerd: cleaning orphaned job dir for nonce {}",
                            meta.nonce
                        );
                    }
                    shutdown_job_simulators(&job_dir.join("sim"));
                    if let Err(e) = post_requeue(config, &meta.req, &meta.nonce) {
                        eprintln!("caos-runnerd: orphan requeue for nonce {}: {e}", meta.nonce);
                    }
                    remove_dir_all_force(&job_dir);
                }
            }
        }
    }

    struct ActiveSlot {
        slot_id: u32,
        pgid: Option<i32>,
    }

    #[derive(Default)]
    struct SlotsState {
        slots: Vec<ActiveSlot>,
        requeueing: usize,
    }

    struct SlotRegistry {
        state: Mutex<SlotsState>,
        cv: Condvar,
    }

    impl SlotRegistry {
        fn new() -> Self {
            Self {
                state: Mutex::new(SlotsState::default()),
                cv: Condvar::new(),
            }
        }

        fn register_or_requeue(&self, slot_id: u32) -> bool {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if SHUTTING_DOWN.load(Ordering::Acquire) {
                st.requeueing += 1;
                return false;
            }
            st.slots.push(ActiveSlot {
                slot_id,
                pgid: None,
            });
            true
        }

        fn finish_early_requeue(&self) {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.requeueing = st.requeueing.saturating_sub(1);
            self.cv.notify_all();
        }

        fn set_pgid(&self, slot_id: u32, pgid: i32) {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(slot) = st.slots.iter_mut().find(|s| s.slot_id == slot_id) {
                slot.pgid = Some(pgid);
            }
        }

        fn remove_slot(&self, slot_id: u32) {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.slots.retain(|s| s.slot_id != slot_id);
            self.cv.notify_all();
        }

        fn kill_all_and_wait(&self, timeout: Duration) {
            let pgids: Vec<i32> = {
                let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                st.slots.iter().filter_map(|s| s.pgid).collect()
            };
            for pgid in pgids {
                if pgid > 1 {
                    unsafe {
                        let _ = killpg(pgid, SIGKILL);
                    }
                }
            }
            let deadline = Instant::now() + timeout;
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            while !st.slots.is_empty() || st.requeueing > 0 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    eprintln!(
                        "caos-runnerd: shutdown timeout reached with {} active slot(s)",
                        st.slots.len()
                    );
                    break;
                }
                let (next_st, res) = self
                    .cv
                    .wait_timeout(st, remaining)
                    .unwrap_or_else(|p| p.into_inner());
                st = next_st;
                if res.timed_out() {
                    // Re-sweep any slot whose pgid was registered mid-spawn.
                    let late_pgids: Vec<i32> = st.slots.iter().filter_map(|s| s.pgid).collect();
                    drop(st);
                    for pgid in late_pgids {
                        if pgid > 1 {
                            unsafe {
                                let _ = killpg(pgid, SIGKILL);
                            }
                        }
                    }
                    st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                }
            }
        }
    }

    fn shutdown_coordinator(wake_read_fd: RawFd, registry: Arc<SlotRegistry>) {
        let mut buf = [0u8; 1];
        loop {
            let n = unsafe { read(wake_read_fd, buf.as_mut_ptr().cast::<c_void>(), 1) };
            if n > 0 {
                break;
            }
            if n == 0 {
                return;
            }
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == EINTR {
                if SHUTTING_DOWN.load(Ordering::Acquire) {
                    break;
                }
                continue;
            }
            break;
        }
        eprintln!("caos-runnerd: shutdown signal received; draining active macOS slots");
        registry.kill_all_and_wait(SHUTDOWN_TIMEOUT);
        std::process::exit(0);
    }

    fn create_private_dir(path: &Path) -> Result<(), String> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(|e| format!("creating {}: {e}", path.display()))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod {}: {e}", path.display()))
    }

    fn prepare_job_dir(work_root: &Path, nonce: &str) -> Result<PathBuf, String> {
        create_private_dir(work_root)?;
        let job_dir = work_root.join(nonce);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&job_dir)
            .map_err(|e| format!("creating {}: {e}", job_dir.display()))?;
        std::fs::set_permissions(&job_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod {}: {e}", job_dir.display()))?;
        for sub in ["cas", "secret", "tmp", "home", "derived_data", "sim"] {
            create_private_dir(&job_dir.join(sub))?;
        }
        Ok(job_dir)
    }

    fn write_meta_file(job_dir: &Path, meta: &JobMeta) -> Result<(), String> {
        let tmp = job_dir.join(".meta.json.tmp");
        let dst = job_dir.join(META_FILE);
        std::fs::write(&tmp, meta.to_json())
            .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &dst).map_err(|e| format!("renaming {}: {e}", dst.display()))
    }

    fn poll_profile(
        config: &MacosConfig,
        profile: &HostProfile,
    ) -> Result<Option<MacosJob>, String> {
        poll_job(
            &config.server_url,
            config.token.as_deref(),
            serde_json::json!({ "base": profile.image_oid }),
        )?
        .map(|(job, raw)| macos_job_from_poll(job, raw))
        .transpose()
    }

    fn preflight_timeout() -> Duration {
        std::env::var(ENV_PREFLIGHT_TIMEOUT_SECS)
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&secs| secs > 0)
            .map(Duration::from_secs)
            .unwrap_or(DEFAULT_PREFLIGHT_TIMEOUT)
    }

    fn run_preflight(cmd: &str) -> bool {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", cmd])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            command.pre_exec(|| {
                if setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("caos-runnerd: preflight command failed to spawn: {e}");
                return false;
            }
        };
        let pgid = child.id() as i32;
        let timeout = preflight_timeout();
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) => {
                    let shutting_down = SHUTTING_DOWN.load(Ordering::Acquire);
                    if shutting_down || Instant::now() >= deadline {
                        if pgid > 1 {
                            unsafe {
                                let _ = killpg(pgid, SIGKILL);
                            }
                        } else {
                            let _ = child.kill();
                        }
                        let _ = child.wait();
                        if !shutting_down {
                            eprintln!(
                                "caos-runnerd: preflight command timed out after {}s",
                                timeout.as_secs()
                            );
                        }
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    eprintln!("caos-runnerd: preflight try_wait failed: {e}");
                    if pgid > 1 {
                        unsafe {
                            let _ = killpg(pgid, SIGKILL);
                        }
                    }
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }

    fn sleep_interruptible(dur: Duration) {
        let step = Duration::from_millis(100);
        let mut elapsed = Duration::ZERO;
        while elapsed < dur && !SHUTTING_DOWN.load(Ordering::Acquire) {
            let chunk = step.min(dur - elapsed);
            std::thread::sleep(chunk);
            elapsed += chunk;
        }
    }

    fn spawn_and_wait_child(
        config: &MacosConfig,
        profile: &HostProfile,
        job_dir: &Path,
        job: &MacosJob,
        slot_id: u32,
        registry: &SlotRegistry,
    ) -> Result<(ExitStatus, String), String> {
        let envs = child_env_vars(config, profile, job_dir)?;
        let mut cmd = Command::new(&config.caos_bin);
        cmd.args(["runner", "--job=-"])
            .env_clear()
            .envs(envs)
            .current_dir(job_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: async-signal-safe `setpgid(0, 0)` puts `caos runner`, `worker-runner`,
        // and all descendants into a single dedicated PGID equal to the child PID.
        unsafe {
            cmd.pre_exec(|| {
                if setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child: Child = cmd
            .spawn()
            .map_err(|e| format!("spawning {}: {e}", config.caos_bin))?;
        let pgid = child.id() as i32;
        registry.set_pgid(slot_id, pgid);

        if SHUTTING_DOWN.load(Ordering::Acquire) {
            unsafe {
                let _ = killpg(pgid, SIGKILL);
            }
        }

        if let (Ok((boottime_sec, boottime_usec)), Ok(info)) =
            (current_boottime(), proc_bsd_info(pgid))
        {
            let meta = JobMeta {
                boottime_sec,
                boottime_usec,
                owner_pid: std::process::id() as i32,
                worker_pgid: pgid,
                leader_start_sec: info.pbi_start_tvsec,
                leader_start_usec: info.pbi_start_tvusec,
                req: job.arg_tree.clone(),
                nonce: job.nonce.clone(),
            };
            if let Err(e) = write_meta_file(job_dir, &meta) {
                eprintln!("caos-runnerd: warning writing .meta.json: {e}");
            }
        }

        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(job.payload.as_bytes()) {
                if e.kind() != std::io::ErrorKind::BrokenPipe {
                    eprintln!("caos-runnerd: writing job stdin: {e}");
                }
            }
            drop(stdin);
        }

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let (status, captured) = std::thread::scope(|scope| {
            let drain_out = scope.spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut out) = stdout_pipe {
                    let _ = out.read_to_end(&mut buf);
                }
                buf
            });
            let drain_err = scope.spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut err) = stderr_pipe {
                    let _ = err.read_to_end(&mut buf);
                }
                buf
            });

            // Sole owner of `Child::wait()`: coordinator never calls waitpid.
            let status = child.wait();
            // Sweep any remaining descendants in `pgid` immediately so inherited
            // pipe FDs close and reader threads never hang waiting on EOF.
            unsafe {
                let _ = killpg(pgid, SIGKILL);
            }
            let out_bytes = drain_out.join().unwrap_or_default();
            let err_bytes = drain_err.join().unwrap_or_default();
            let mut combined = String::from_utf8_lossy(&out_bytes).into_owned();
            combined.push_str(&String::from_utf8_lossy(&err_bytes));
            (status, combined)
        });

        let status = status.map_err(|e| format!("waiting for {}: {e}", config.caos_bin))?;
        Ok((status, captured))
    }

    fn execute_job(
        config: &MacosConfig,
        profile: &HostProfile,
        slot_id: u32,
        job: &MacosJob,
        registry: &SlotRegistry,
    ) -> bool {
        if !registry.register_or_requeue(slot_id) {
            if let Err(e) = post_requeue(config, &job.arg_tree, &job.nonce) {
                eprintln!("runnerd slot {slot_id}: shutdown requeue failed: {e}");
            }
            registry.finish_early_requeue();
            return false;
        }

        eprintln!(
            "runnerd slot {slot_id} ({}): arg_tree {} -> {} (nonce {})",
            profile.name, job.arg_tree, job.image_ref, job.nonce
        );

        let job_dir = match prepare_job_dir(&config.work_root, &job.nonce) {
            Ok(dir) => dir,
            Err(e) => {
                if SHUTTING_DOWN.load(Ordering::Acquire) {
                    if let Err(rq_err) = post_requeue(config, &job.arg_tree, &job.nonce) {
                        eprintln!("runnerd slot {slot_id}: shutdown requeue failed: {rq_err}");
                    }
                    registry.remove_slot(slot_id);
                    return false;
                }
                registry.remove_slot(slot_id);
                let _ = post_macos_failure(config, job, &format!("preparing job dir: {e}"), "");
                return true;
            }
        };

        let outcome = spawn_and_wait_child(config, profile, &job_dir, job, slot_id, registry);
        shutdown_job_simulators(&job_dir.join("sim"));
        remove_dir_all_force(&job_dir);

        if SHUTTING_DOWN.load(Ordering::Acquire) {
            if let Ok((_, raw_log)) = &outcome {
                let masked = mask_secrets(raw_log.clone(), &job.secret_values);
                if !masked.is_empty() {
                    eprint!("{masked}");
                }
            }
            if let Err(e) = post_requeue(config, &job.arg_tree, &job.nonce) {
                eprintln!("runnerd slot {slot_id}: shutdown requeue failed: {e}");
            }
            registry.remove_slot(slot_id);
            return false;
        }

        registry.remove_slot(slot_id);

        match outcome {
            Ok((status, raw_log)) => {
                let masked = mask_secrets(raw_log, &job.secret_values);
                eprint!("{masked}");
                if !status.success() {
                    let error = format!("host worker exited with {status}");
                    eprintln!("runnerd slot {slot_id}: arg_tree {}: {error}", job.arg_tree);
                    if let Err(e) = post_macos_failure(config, job, &error, &masked) {
                        eprintln!("runnerd slot {slot_id}: reporting failure: {e}");
                    }
                }
            }
            Err(error) => {
                eprintln!("runnerd slot {slot_id}: arg_tree {}: {error}", job.arg_tree);
                if let Err(e) = post_macos_failure(config, job, &error, "") {
                    eprintln!("runnerd slot {slot_id}: reporting failure: {e}");
                }
            }
        }
        true
    }

    fn slot_loop(
        config: &MacosConfig,
        profile: &HostProfile,
        slot_id: u32,
        registry: &SlotRegistry,
    ) {
        let mut preflight_failing = false;
        while !SHUTTING_DOWN.load(Ordering::Acquire) {
            if let Some(cmd) = &profile.preflight_cmd {
                if !run_preflight(cmd) {
                    if !preflight_failing {
                        eprintln!(
                            "runnerd slot {slot_id} ({}): preflight failed; pausing polls",
                            profile.name
                        );
                        preflight_failing = true;
                    }
                    sleep_interruptible(POLL_RETRY);
                    continue;
                }
                if preflight_failing {
                    eprintln!(
                        "runnerd slot {slot_id} ({}): preflight recovered",
                        profile.name
                    );
                    preflight_failing = false;
                }
            }

            match poll_profile(config, profile) {
                Ok(Some(job)) => {
                    if !execute_job(config, profile, slot_id, &job, registry) {
                        break;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    if SHUTTING_DOWN.load(Ordering::Acquire) {
                        break;
                    }
                    eprintln!(
                        "runnerd slot {slot_id} ({}): poll failed: {e}",
                        profile.name
                    );
                    sleep_interruptible(POLL_RETRY);
                }
            }
        }
    }

    pub(crate) fn run(server_url: String, token: Option<String>) -> Result<(), String> {
        let config = Arc::new(config_from_env(server_url, token)?);
        let wake_read_fd = install_signal_handlers()?;
        create_private_dir(&config.work_root)?;
        eprintln!(
            "caos-runnerd (macos): server {}, work_root {}, profiles: {}",
            config.server_url,
            config.work_root.display(),
            config
                .profiles
                .iter()
                .map(|p| format!(
                    "{}={}({}{})",
                    p.name,
                    p.slots,
                    &p.image_oid[..8],
                    if p.preserve_home {
                        ",preserve_home"
                    } else {
                        ""
                    }
                ))
                .collect::<Vec<_>>()
                .join(", ")
        );

        reap_orphans(&config);

        let registry = Arc::new(SlotRegistry::new());
        let coord_reg = Arc::clone(&registry);
        std::thread::spawn(move || shutdown_coordinator(wake_read_fd, coord_reg));

        let mut handles = Vec::new();
        let mut slot_id = 0u32;
        for profile in &config.profiles {
            for _ in 0..profile.slots {
                let config = Arc::clone(&config);
                let profile = profile.clone();
                let registry = Arc::clone(&registry);
                let id = slot_id;
                slot_id += 1;
                handles.push(std::thread::spawn(move || {
                    slot_loop(&config, &profile, id, &registry);
                }));
            }
        }
        for handle in handles {
            let _ = handle.join();
        }
        Ok(())
    }

    #[cfg(test)]
    mod macos_darwin_tests {
        use super::*;
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        #[test]
        fn abi_structs_match_macos_sdk() {
            assert_eq!(std::mem::size_of::<Timeval>(), 16);
            assert_eq!(std::mem::size_of::<ProcBsdInfo>(), 136);
            assert_eq!(std::mem::offset_of!(ProcBsdInfo, pbi_pgid), 100);
            assert_eq!(std::mem::offset_of!(ProcBsdInfo, pbi_start_tvsec), 120);
            assert_eq!(std::mem::offset_of!(ProcBsdInfo, pbi_start_tvusec), 128);
            assert_eq!(std::mem::size_of::<SigAction>(), 16);
            assert_eq!(std::mem::offset_of!(SigAction, sa_handler), 0);
            assert_eq!(std::mem::offset_of!(SigAction, sa_mask), 8);
            assert_eq!(std::mem::offset_of!(SigAction, sa_flags), 12);
        }

        fn spawn_leader_in_new_pgrp(script: &str) -> (Child, i32, ProcBsdInfo) {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", script]);
            unsafe {
                cmd.pre_exec(|| {
                    if setpgid(0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let child = cmd.spawn().unwrap();
            let pgid = child.id() as i32;
            let info = proc_bsd_info(pgid).unwrap();
            (child, pgid, info)
        }

        #[test]
        fn orphan_reaper_kills_leader_exited_descendant_requeues_and_cleans_dir() {
            // Spawn a PGID leader that starts a sleeping descendant and exits,
            // leaving only the descendant alive in `pgid`.
            let (mut leader, pgid, leader_info) =
                spawn_leader_in_new_pgrp("sleep 30 >/dev/null 2>&1 & exit 0");
            let _ = leader.wait().unwrap();
            // Wait briefly for kernel to finalize leader exit (ESRCH on leader).
            for _ in 0..50 {
                if proc_bsd_info(pgid).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                !list_pgrp_pids(pgid).is_empty(),
                "sleeping descendant must still be in pgid {pgid}"
            );

            // Start mock server capturing /runner/result requeue POST.
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                if let Ok((stream, _)) = listener.accept() {
                    let mut reader = BufReader::new(stream);
                    let mut req_line = String::new();
                    let _ = reader.read_line(&mut req_line);
                    let mut len = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut body = vec![0u8; len];
                    if len > 0 {
                        let _ = reader.read_exact(&mut body);
                    }
                    let _ = reader.into_inner().write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    );
                    let _ = tx.send((req_line, String::from_utf8_lossy(&body).into_owned()));
                }
            });

            let work_root =
                std::env::temp_dir().join(format!("runnerd-reap-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&work_root);
            let job_dir = work_root.join("orphan-nonce-1");
            std::fs::create_dir_all(&job_dir).unwrap();

            let (boottime_sec, boottime_usec) = current_boottime().unwrap();
            let meta = JobMeta {
                boottime_sec,
                boottime_usec,
                owner_pid: 999_999_999, // dead owner
                worker_pgid: pgid,
                leader_start_sec: leader_info.pbi_start_tvsec,
                leader_start_usec: leader_info.pbi_start_tvusec,
                req: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                nonce: "orphan-nonce-1".to_string(),
            };
            write_meta_file(&job_dir, &meta).unwrap();

            let config = MacosConfig {
                server_url: format!("http://{addr}"),
                token: None,
                profiles: Vec::new(),
                work_root: work_root.clone(),
                caos_bin: "caos".to_string(),
                worker_bin: "caos-worker-runner".to_string(),
                user_home: None,
                user_name: None,
                developer_dir: None,
                custom_path: None,
                passthrough_env: Vec::new(),
            };

            reap_orphans(&config);

            // Descendant in `pgid` was killed, dir removed, and requeue POSTed.
            for _ in 0..50 {
                if list_pgrp_pids(pgid).is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(list_pgrp_pids(pgid).is_empty());
            assert!(!job_dir.exists());
            let (req_line, body) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(req_line.starts_with("POST /runner/result"), "{req_line}");
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["requeue"], true);
            assert_eq!(v["nonce"], "orphan-nonce-1");
            let _ = std::fs::remove_dir_all(&work_root);
        }

        #[test]
        fn orphan_decision_skips_killpg_on_reboot_or_pid_reuse() {
            let (mut live, pgid, info) = spawn_leader_in_new_pgrp("sleep 30");
            let cur_boot = current_boottime().unwrap();
            let my_pid = std::process::id() as i32;
            let my_pgrp = unsafe { getpgrp() };

            // Pre-reboot metadata: must NOT killpg even though `pgid` is a live process.
            let pre_reboot = JobMeta {
                boottime_sec: cur_boot.0 - 10,
                boottime_usec: cur_boot.1,
                owner_pid: 999_999_999,
                worker_pgid: pgid,
                leader_start_sec: info.pbi_start_tvsec,
                leader_start_usec: info.pbi_start_tvusec,
                req: "r".to_string(),
                nonce: "n".to_string(),
            };
            assert_eq!(
                decide_orphan_action(&pre_reboot, cur_boot, my_pid, my_pgrp),
                OrphanAction::Clean { kill_pgid: false }
            );

            // Same boot, dead owner, but PID reused (start time differs): must NOT killpg.
            let pid_reused = JobMeta {
                boottime_sec: cur_boot.0,
                boottime_usec: cur_boot.1,
                owner_pid: 999_999_999,
                worker_pgid: pgid,
                leader_start_sec: info.pbi_start_tvsec.saturating_sub(5),
                leader_start_usec: info.pbi_start_tvusec,
                req: "r".to_string(),
                nonce: "n".to_string(),
            };
            assert_eq!(
                decide_orphan_action(&pid_reused, cur_boot, my_pid, my_pgrp),
                OrphanAction::Clean { kill_pgid: false }
            );

            // Exact start time match -> killpg = true.
            let exact_match = JobMeta {
                leader_start_sec: info.pbi_start_tvsec,
                ..pid_reused
            };
            assert_eq!(
                decide_orphan_action(&exact_match, cur_boot, my_pid, my_pgrp),
                OrphanAction::Clean { kill_pgid: true }
            );

            let _ = live.kill();
            let _ = live.wait();
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn run(server_url: String, token: Option<String>) -> Result<(), String> {
    darwin::run(server_url, token)
}

#[cfg(test)]
mod tests {
    use super::imp::*;
    use std::collections::HashMap;
    use std::path::PathBuf;

    #[test]
    fn git_blob_oid_matches_git_hash_object() {
        assert_eq!(
            git_blob_oid(b""),
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        );
        assert_eq!(
            git_blob_oid(b"host://darwin-arm64/xcode"),
            "6971e91fce77d78c2c66139f16e5067a01592dc5"
        );
    }

    #[test]
    fn parse_host_profiles_supports_preserve_home_and_preflight_precedence() {
        let mut envs = HashMap::new();
        envs.insert(
            "CAOS_MACOS_PREFLIGHT_CMD".to_string(),
            "global-check".to_string(),
        );
        envs.insert(
            "CAOS_MACOS_PREFLIGHT_CMD_IPHONE_PAIRED".to_string(),
            "iphone-check".to_string(),
        );
        envs.insert("CAOS_MACOS_PREFLIGHT_CMD_GUI".to_string(), "".to_string());

        let parsed = parse_host_profiles_with(
            "host://darwin-arm64/xcode=2, host://darwin-arm64/iphone-paired=1:preserve_home, host://darwin-arm64/gui=1:preserve_home",
            |k| envs.get(k).cloned(),
        )
        .unwrap();

        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].name, "host://darwin-arm64/xcode");
        assert_eq!(
            parsed[0].image_oid,
            git_blob_oid(b"host://darwin-arm64/xcode")
        );
        assert_eq!(parsed[0].slots, 2);
        assert!(!parsed[0].preserve_home);
        assert_eq!(parsed[0].preflight_cmd.as_deref(), Some("global-check"));

        assert_eq!(parsed[1].name, "host://darwin-arm64/iphone-paired");
        assert_eq!(parsed[1].slots, 1);
        assert!(parsed[1].preserve_home);
        assert_eq!(parsed[1].preflight_cmd.as_deref(), Some("iphone-check"));

        assert_eq!(parsed[2].name, "host://darwin-arm64/gui");
        assert_eq!(parsed[2].slots, 1);
        assert!(parsed[2].preserve_home);
        assert_eq!(parsed[2].preflight_cmd, None);

        for bad in [
            "",
            "host://darwin-arm64/xcode=0",
            "host://darwin-arm64/xcode=1:unknown",
            "docker://alpine=1",
            "host://../bad=1",
            "host://darwin-arm64/xcode=1,host://darwin-arm64/xcode=2",
            "host://darwin-arm64/xcode=1,,host://darwin-arm64/gui=1",
        ] {
            assert!(
                parse_host_profiles_with(bad, |_| None).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn child_env_isolates_or_preserves_home_and_masks_secrets() {
        let passthrough = parse_passthrough_env_with(
            "GIT_CONFIG_COUNT, GIT_CONFIG_KEY_0, UNSET_KEY",
            |k| match k {
                "GIT_CONFIG_COUNT" => Some("1".to_string()),
                "GIT_CONFIG_KEY_0" => Some("credential.useHttpPath".to_string()),
                _ => None,
            },
        )
        .unwrap();
        assert!(parse_passthrough_env_with("CAOS_RUNNER_TOKEN", |_| None).is_err());
        assert!(parse_passthrough_env_with("HOME", |_| None).is_err());

        let config = MacosConfig {
            server_url: "http://100.64.0.1:9090".to_string(),
            token: Some("tok".to_string()),
            profiles: Vec::new(),
            work_root: PathBuf::from("/Users/ci/Library/Caches/caos-runnerd/runs"),
            caos_bin: "/Users/ci/bin/caos".to_string(),
            worker_bin: "/Users/ci/bin/caos-worker-runner".to_string(),
            user_home: Some("/Users/ci".to_string()),
            user_name: None,
            developer_dir: Some("/Applications/Xcode.app/Contents/Developer".to_string()),
            custom_path: None,
            passthrough_env: passthrough,
        };
        let job_dir = PathBuf::from("/Users/ci/Library/Caches/caos-runnerd/runs/n1");

        let isolated = HostProfile {
            name: "host://darwin-arm64/xcode".to_string(),
            image_oid: "0".repeat(40),
            slots: 2,
            preserve_home: false,
            preflight_cmd: None,
        };
        let env_iso: HashMap<String, String> = child_env_vars(&config, &isolated, &job_dir)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(
            env_iso["HOME"],
            "/Users/ci/Library/Caches/caos-runnerd/runs/n1/home"
        );
        assert_eq!(
            env_iso["TMPDIR"],
            "/Users/ci/Library/Caches/caos-runnerd/runs/n1/tmp"
        );
        assert_eq!(
            env_iso["CAOS_CAS_DIR"],
            "/Users/ci/Library/Caches/caos-runnerd/runs/n1/cas"
        );
        assert_eq!(
            env_iso["CAOS_SECRET_DIR"],
            "/Users/ci/Library/Caches/caos-runnerd/runs/n1/secret"
        );
        assert_eq!(env_iso["CAOS_RUNNER_TTL_MS"], "0");
        assert_eq!(
            env_iso["PATH"],
            "/Users/ci/bin:/Users/ci/.cargo/bin:/Users/ci/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
        assert_eq!(env_iso["RUSTUP_HOME"], "/Users/ci/.rustup");
        assert_eq!(
            env_iso["CARGO_HOME"],
            "/Users/ci/Library/Caches/caos-runnerd/runs/n1/home/.cargo"
        );
        assert_eq!(
            env_iso["DEVELOPER_DIR"],
            "/Applications/Xcode.app/Contents/Developer"
        );
        assert_eq!(env_iso["USER"], "ci");
        assert_eq!(env_iso["LOGNAME"], "ci");
        assert_eq!(env_iso["GIT_TERMINAL_PROMPT"], "0");
        assert_eq!(env_iso["GIT_CONFIG_COUNT"], "1");
        assert_eq!(env_iso["GIT_CONFIG_KEY_0"], "credential.useHttpPath");
        assert!(!env_iso.contains_key("UNSET_KEY"));

        let preserved = HostProfile {
            preserve_home: true,
            ..isolated
        };
        let env_pres: HashMap<String, String> = child_env_vars(&config, &preserved, &job_dir)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(env_pres["HOME"], "/Users/ci");
        assert!(!env_pres.contains_key("RUSTUP_HOME"));

        let parsed = parse_job_reply(
            r#"{"job":{"req":"aaaa","nonce":"n-1","image_ref":"host://darwin-arm64/xcode","secrets":{"A":"secret-long","B":"secret"}}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            mask_secrets(
                "leaked secret-long and secret".to_string(),
                &parsed.secret_values
            ),
            "leaked [redacted secret] and [redacted secret]"
        );

        let meta = JobMeta {
            boottime_sec: 1700000000,
            boottime_usec: 123456,
            owner_pid: 42,
            worker_pgid: 43,
            leader_start_sec: 1700000100,
            leader_start_usec: 654321,
            req: "aaaa".to_string(),
            nonce: "n-1".to_string(),
        };
        assert_eq!(JobMeta::from_json(&meta.to_json()), Some(meta));
    }
}
