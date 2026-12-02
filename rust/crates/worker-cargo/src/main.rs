//! caos-worker-cargo: whole-workspace `cargo check` / `build` / `test` (see
//! design/archive/cargo-workers.md, phase 1). Input is a cargo workspace source tree
//! (`--tree`, or run-then's `in`) plus `--cmd` (check | build | test,
//! typically curried). The image bakes the pinned toolchain, the vendored
//! crates.io sources for the caos workspace's Cargo.lock, and that lockfile's
//! deps *pre-compiled* at a fixed workspace root — cargo fingerprints are
//! absolute-path-keyed (and toolchain-keyed), so bake and use share one image
//! and one path. The worker materializes the source tree at that root (fresh
//! mtimes, so workspace crates always rebuild — only the baked deps are
//! reused) and runs cargo `--offline`.
//!
//! Optional args: `--target` (a rustc target triple) and `--profile` (default
//! `dev`; the caos deps bake is dev, other profiles compile from scratch).
//! Both ride the cache key like any arg. `--cmd=build` defaults `--target` to
//! [`worker_common::MUSL_TARGET`], so a produced binary is static and runs on
//! any base — which is what lets a std entry be built by cargo *directly* from
//! a `.caos-expr` (static text cannot compute a triple).
//!
//! **Any cargo outcome is a value, never a worker error** — a compile error or
//! failing test is something the model must see and react to (and it caches:
//! same tree, same diagnostics). The result is a tree, the bash tool's shape
//! minus the workspace round-trip (cargo writes only target/, never the
//! source, so there is no staged-back `tree`):
//!
//! ```text
//! exit    blob  cargo's exit code, decimal (128+signal if killed)
//! stdout  blob  captured stdout, the last 100KB
//! stderr  blob  captured stderr, the last 100KB (cargo's diagnostics)
//! bin     tree  (cmd=build, exit 0) the produced executables, by name —
//!               what a worker-producing caller (rustc) is after
//! ```
//!
//! Only infrastructure failures (fetch failed, no baked workspace root) error
//! the run.
//!
//! A workspace whose lockfile differs from the baked one still builds — with
//! `--offline` against the baked vendor dir — but any dependency not in the
//! baked Cargo.lock fails resolution with cargo's "try without --offline"
//! error, which is the honest phase-0 boundary: changing deps needs a new
//! image (nix-built today; a cargo-deps worker later).

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use worker_common::{
    arg, caos, entries, file_name, path, read_arg, read_arg_opt, run_worker, scratch, MUSL_TARGET,
};

/// Keep at most this many bytes (the tail) of each captured stream.
const STREAM_CAP: usize = 100_000;

/// Written by the flake's image build: the absolute workspace root the deps
/// bake ran in (fingerprints pin it), holding the pre-compiled `target/`.
const WS_ROOT_FILE: &str = "/ws-root";

/// Written beside [`WS_ROOT_FILE`]: the absolute target directory Crane used
/// for the dependency bake. Build-script executables and their `OUT_DIR`s are
/// fingerprinted with this path, so worker Cargo must not infer a different
/// default when one of those scripts reruns.
const TARGET_DIR_FILE: &str = "/target-dir";

mod decompose;

fn main() -> ExitCode {
    run_worker("cargo", run)
}

/// Two args, because they answer different questions.
///
/// `mode` is the CALLER's choice of strategy: flat (absent — today's
/// whole-workspace behavior) or the per-crate decomposition (`all`). `stage` is
/// this worker's own position within that decomposition (`crate`/`job`/
/// `combine` — see `decompose.rs`), set only by its own curries, and it is the
/// arg SPEC ("Worker scripts") reserves for saying which stage a single-file
/// worker is up to.
///
/// They used to be one `mode`, which read as if `all` were a stage. It is not:
/// nothing is "up to all". Splitting them also means the tracing display can
/// name a node by its stage without ever mistaking a caller's request for a
/// position in the pipeline.
fn run() -> Result<(), String> {
    let cmd = read_arg("cmd")?;
    if let Some(stage) = read_arg_opt("stage")?.as_deref().filter(|s| !s.is_empty()) {
        return match stage {
            "crate" => decompose::crate_mode(&cmd),
            "job" => decompose::job(&cmd),
            "combine" => decompose::combine(),
            other => Err(format!("unknown stage {other:?}")),
        };
    }
    match read_arg_opt("mode")?.as_deref() {
        None | Some("") => flat(&cmd),
        Some("all") => decompose::all(&cmd),
        Some(other) => Err(format!("unknown mode {other:?}")),
    }
}

fn flat(cmd: &str) -> Result<(), String> {
    // `build` is the only cmd that PRODUCES something a caller keeps, so it is
    // the only one that defaults its target: a staged binary must run on a base
    // that is not this image, which means musl-static. check/test/clippy stage
    // nothing and keep building for the host — forcing a cross target on them
    // would change what they check and stop `test` from running its binaries.
    let target = match read_arg_opt("target")? {
        Some(t) => Some(t),
        None if cmd == "build" => Some(MUSL_TARGET.to_string()),
        None => None,
    };
    let profile = read_arg_opt("profile")?.unwrap_or_else(|| "dev".to_string());
    let mut argv: Vec<&str> = match cmd {
        "check" => vec!["check", "--workspace", "--all-targets"],
        "build" => vec!["build", "--workspace"],
        "test" => vec!["test", "--workspace"],
        "clippy" => vec!["clippy", "--workspace", "--all-targets"],
        // --no-deps: we lint OUR docs, not the dependency graph's. Deps'
        // rustdoc warnings are not ours to fix and would cost minutes.
        "doc" => vec!["doc", "--workspace", "--no-deps"],
        // fmt is purely syntactic: no dep graph, no codegen, so none of the
        // build flags below apply and cargo-fmt rejects them outright.
        "fmt" => vec!["fmt", "--all", "--check"],
        other => {
            return Err(format!(
                "unknown cmd {other:?} (want check|build|test|clippy|doc|fmt)"
            ))
        }
    };
    if cmd != "fmt" {
        argv.extend(["--profile", &profile]);
        if let Some(t) = &target {
            argv.extend(["--target", t]);
        }
    }
    // `-D warnings` rides after a `--` separator, so it must be appended
    // last — after the profile/target flags above. clippy-driver comes from
    // the image's toolchain (bake.env's PATH), which carries the clippy
    // component for exactly this.
    if cmd == "clippy" {
        argv.extend(["--", "-D", "warnings"]);
    }

    // The workspace tree: run-then's `in`, or a direct `--tree` arg.
    let tree = if Path::new(&arg("in")).exists() {
        arg("in")
    } else {
        arg("tree")
    };
    if !Path::new(&tree).exists() {
        return Err(format!("no workspace tree at {tree} (pass --tree or in)"));
    }
    caos(["get", "-r", &tree])?; // the whole source tree, in full

    // fmt reads the TREE, not the baked workspace root. It needs no deps and
    // no target/, and the baked root is not a clean checkout: materialize
    // copies the tree over it without pruning, so crane's dummy sources from
    // the bake survive underneath. One of those — crates/runnerd/src/lib.rs,
    // a crate that has only a main.rs — is invisible to check/build/test
    // (an empty lib compiles fine) but `cargo fmt --all` autodiscovers it as
    // a lib target and reports a diff in a file the tree does not contain.
    let ws = if cmd == "fmt" {
        tree.clone()
    } else {
        // Materialize at the baked workspace root, beside the pre-compiled
        // target/. Fresh mtimes (fs::copy stamps now) keep cargo honest:
        // newer than every baked fingerprint, so workspace crates always
        // recompile while the deps stay fresh (their vendored sources sit at
        // store epoch).
        let ws = ws_root()?;
        materialize(Path::new(&tree), Path::new(&ws))?;
        ws
    };

    // Read BEFORE cargo runs: stage_binaries tells this build's executables
    // from the bake's by mtime, and the reference point has to predate the
    // link it is meant to catch.
    let started = std::time::SystemTime::now();
    let out = run_cargo(&argv, &ws)?;
    let exit = exit_code(&out.status);

    let res = scratch("result")?;
    fs::write(res.join("exit"), format!("{exit}\n")).map_err(|e| format!("writing exit: {e}"))?;
    fs::write(res.join("stdout"), tail(&out.stdout)).map_err(|e| format!("writing stdout: {e}"))?;
    fs::write(res.join("stderr"), tail(&out.stderr)).map_err(|e| format!("writing stderr: {e}"))?;
    if cmd == "build" && exit == 0 {
        stage_binaries(target.as_deref(), &profile, started, &res)?;
    }
    caos(["put", path(&res), "/cas/out"])
}

/// The baked workspace root (recorded by the image build; fingerprints pin it).
pub(crate) fn ws_root() -> Result<String, String> {
    read_recorded_path(WS_ROOT_FILE)
}

/// The exact target directory used by both dependency bakes.
pub(crate) fn target_dir() -> Result<PathBuf, String> {
    Ok(PathBuf::from(read_recorded_path(TARGET_DIR_FILE)?))
}

fn read_recorded_path(file: &str) -> Result<String, String> {
    let value = fs::read_to_string(file)
        .map_err(|e| format!("reading {file}: {e}"))?
        .trim()
        .to_string();
    if value.is_empty() {
        return Err(format!("{file} is empty"));
    }
    Ok(value)
}

/// Run cargo with `argv` + `--offline` in `ws`, after pointing a writable
/// CARGO_HOME at the baked vendor config (idempotent; the vendor's store path
/// is stable, which is what keeps the deps fingerprints valid).
pub(crate) fn run_cargo(argv: &[&str], ws: &str) -> Result<std::process::Output, String> {
    let cargo_home = PathBuf::from("/tmp/cargo");
    fs::create_dir_all(&cargo_home).map_err(|e| format!("creating cargo home: {e}"))?;
    let vendor_config = std::env::var("CAOS_VENDOR_CONFIG")
        .map_err(|_| "CAOS_VENDOR_CONFIG not set (not the cargo worker image?)".to_string())?;
    // fs::copy preserves the store file's read-only mode, so a second run in
    // the same container (a dep job checks then builds) must clear the first
    // copy before overwriting.
    let config = cargo_home.join("config.toml");
    if let Err(e) = fs::remove_file(&config) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(format!("clearing vendor config: {e}"));
        }
    }
    fs::copy(&vendor_config, &config).map_err(|e| format!("copying vendor config: {e}"))?;

    // `--offline` is OURS, so it goes before any `--`: everything past that
    // separator belongs to the tool cargo drives (clippy's `-D warnings`),
    // and appending blind would hand it to clippy-driver, which rejects it.
    let (head, tail) = match argv.iter().position(|a| *a == "--") {
        Some(i) => (&argv[..i], &argv[i..]),
        None => (argv, &argv[argv.len()..]),
    };
    let mut cmd = Command::new("cargo");
    cmd.args(head);
    // cargo-fmt is not a build command — it has no notion of --offline and
    // errors on it. Everything else vendors, so it needs the flag.
    if head.first() != Some(&"fmt") {
        cmd.arg("--offline");
    }
    cmd.args(tail)
        .env("CARGO_TARGET_DIR", target_dir()?)
        .current_dir(ws);
    // rustdoc lints arrive by env, not argv — and ONLY for `doc`: cargo test
    // runs doctests through rustdoc too, so setting this unconditionally
    // would deny-warnings the test path as a side effect.
    if head.first() == Some(&"doc") {
        cmd.env("RUSTDOCFLAGS", "-D warnings");
    }
    cmd.output().map_err(|e| format!("running cargo: {e}"))
}

/// Stage the executables THIS build linked into `res/bin/<name>` — what a
/// worker-producing caller (rustc) is after. Cargo places a workspace's final
/// binaries directly in the profile dir (`target[/<triple>]/<debug|release>`);
/// everything else there (deps/, build/, .fingerprint/, *.d) is intermediate.
///
/// The profile dir is the image's BAKED one, so it already holds the bake's own
/// executables — every caos binary, ~39 MB of them. Staging the directory
/// wholesale put all of that in every `--cmd=build` result: `std/llm-stub`'s
/// was 45 MB to carry one 6 MB stub, fetched in full by each of the four llm
/// tests. Select by mtime, exactly as the decomposed path's
/// `stage_fresh_binaries` does and for the same reason — a path-set delta
/// cannot see a relink over a baked dummy, but a binary linked by this job
/// carries an mtime after the job started while baked ones sit at store epoch.
fn stage_binaries(
    target: Option<&str>,
    profile: &str,
    started: std::time::SystemTime,
    res: &Path,
) -> Result<(), String> {
    let mut dir = target_dir()?;
    if let Some(t) = target {
        dir = dir.join(t);
    }
    // Cargo's dir for the `dev` profile is `debug`; other profiles use their
    // own name.
    dir = dir.join(if profile == "dev" { "debug" } else { profile });

    let mut bins = Vec::new();
    for entry in entries(path(&dir))? {
        let meta = fs::metadata(&entry).map_err(|e| format!("{}: {e}", entry.display()))?;
        let fresh = meta.modified().map(|m| m >= started).unwrap_or(false);
        if meta.is_file() && meta.permissions().mode() & 0o111 != 0 && fresh {
            bins.push(entry);
        }
    }
    if bins.is_empty() {
        return Ok(());
    }
    let bin_dir = res.join("bin");
    fs::create_dir(&bin_dir).map_err(|e| format!("creating {}: {e}", bin_dir.display()))?;
    for b in bins {
        fs::copy(&b, bin_dir.join(file_name(&b)))
            .map_err(|e| format!("staging {}: {e}", b.display()))?;
    }
    Ok(())
}

/// Copy the fetched source tree into the workspace root as real, writable
/// files with fresh mtimes. The root itself already exists (it holds the
/// baked `target/`); a top-level `target` entry in the input is skipped —
/// it's build output (gitignored in any sane workspace), and letting it
/// shadow the baked artifacts would defeat the image.
pub(crate) fn materialize(src: &Path, ws: &Path) -> Result<(), String> {
    for entry in entries(path(src))? {
        if file_name(&entry) == "target" {
            continue;
        }
        copy_into(&entry, &ws.join(file_name(&entry)))?;
    }
    Ok(())
}

pub(crate) fn copy_into(src: &Path, dst: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
    if meta.file_type().is_symlink() {
        let dest = fs::read_link(src).map_err(|e| format!("{}: {e}", src.display()))?;
        symlink(&dest, dst).map_err(|e| format!("linking {}: {e}", dst.display()))?;
    } else if meta.is_dir() {
        fs::create_dir_all(dst).map_err(|e| format!("creating {}: {e}", dst.display()))?;
        for entry in entries(path(src))? {
            copy_into(&entry, &dst.join(file_name(&entry)))?;
        }
    } else {
        fs::copy(src, dst).map_err(|e| format!("copying {}: {e}", src.display()))?;
        fs::set_permissions(dst, fs::Permissions::from_mode(0o644))
            .map_err(|e| format!("chmod {}: {e}", dst.display()))?;
    }
    Ok(())
}

/// Cargo's exit code — or 128+signal when it died to one.
pub(crate) fn exit_code(status: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(-1)
}

/// The tail of a captured stream, capped at [`STREAM_CAP`] bytes (with a
/// marker so a truncated stream is recognizable as such).
pub(crate) fn tail(bytes: &[u8]) -> Vec<u8> {
    if bytes.len() <= STREAM_CAP {
        return bytes.to_vec();
    }
    let mut out = b"[... truncated ...]\n".to_vec();
    out.extend_from_slice(&bytes[bytes.len() - STREAM_CAP..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn tail_caps_and_marks() {
        let big = vec![b'x'; STREAM_CAP + 10];
        let t = tail(&big);
        assert!(t.starts_with(b"[... truncated ...]\n"));
        assert_eq!(t.len(), STREAM_CAP + "[... truncated ...]\n".len());
        assert_eq!(tail(b"small"), b"small");
    }

    #[test]
    fn copy_into_copies_files_and_dirs() {
        let src = PathBuf::from("/tmp/wc-test-src");
        let dst = PathBuf::from("/tmp/wc-test-dst");
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&dst);
        fs::create_dir_all(src.join("d")).unwrap();
        fs::write(src.join("d/f"), b"hi").unwrap();
        copy_into(&src, &dst).unwrap();
        assert_eq!(fs::read(dst.join("d/f")).unwrap(), b"hi");
    }

    #[test]
    fn recorded_paths_reject_empty_files() {
        let file = PathBuf::from("/tmp/wc-test-recorded-path");
        fs::write(&file, "  \n").unwrap();
        assert!(read_recorded_path(file.to_str().unwrap()).is_err());
        fs::write(&file, " /build/source/target\n").unwrap();
        assert_eq!(
            read_recorded_path(file.to_str().unwrap()).unwrap(),
            "/build/source/target"
        );
        fs::remove_file(file).unwrap();
    }
}
