//! caos-worker-rustc: build a caos worker from Rust source — as pure
//! orchestration over the cargo worker (design/cargo-workers.md, "rustc
//! re-layered on cargo"). No toolchain lives here: given `--src` (a single
//! .rs file, OR a whole project directory with its own `Cargo.toml`) it lays
//! out a cargo project as CAS links — the source as `src/main.rs` (or the
//! directory's own tree), the `--worker-common` crate tree linked in at
//! `worker-common/`, a generated manifest for the single-file case — and
//! tail-calls the cargo worker (`--cargo`, typically the std/cargo curry) to
//! compile it musl-static at the image's default (dev) profile, so a tool's
//! dependencies reuse the cargo image's seeded, precompiled `target/` (the
//! bake) rather than recompiling. The `finish` continuation takes the built
//! binary and emits at `/cas/out` a ready-to-run worker:
//! `curry(runner, worker1=<the binary>)` — normally the shared, warm-pooled
//! runner it DEPENDS on (std/rustc/DEPS). A caller may bind `output-runner` to
//! select a more capable runtime for the finished binary without changing the
//! runner on which rustc itself executes. Static musl means the binary runs on
//! any base (the glibc runner today, scratch eventually).
//!
//! So building a worker is itself a worker — memoized end to end: this run on
//! `(src, cargo, runner, worker-common)` — the bound `cargo`, `runner` and
//! `worker-common` are its LINKER INPUTS, wired in at publish
//! (build-builtins.sh; see
//! design/flake-images.md "rustc: the worker factory") — the inner compile on
//! the project tree. rustc itself runs as
//! `curry(runner, worker1=worker-rustc)` in the shared
//! pool; the old rust:1-bookworm rustc image is retired. User source may use
//! `std` + `worker_common` only — no crates.io deps.
//!
//! A failing user compile errors this run (with the cargo diagnostics), same
//! contract as the old in-image build.

use std::fs;
use std::path::Path;
use std::process::ExitCode;

use worker_common::{
    arg, caos, caos_curry, entries, file_name, link, own_image, path, read_arg, read_arg_opt,
    run_then, run_worker, scratch, Arg,
};

fn main() -> ExitCode {
    run_worker("rustc", run)
}

fn run() -> Result<(), String> {
    // `stage` is the arg SPEC ("Worker scripts") reserves for exactly this: a
    // single-file worker saying which of its stages it is up to. Nothing else
    // sets it — `finish` is reached only via our own curry in the run-then
    // continuation — so a caller never passes one.
    match read_arg_opt("stage")?.as_deref() {
        None | Some("") => start(),
        Some("finish") => finish(),
        Some(other) => Err(format!("unknown stage {other:?}")),
    }
}

/// Lay out the project (pure linking — nothing is fetched) and tail into the
/// cargo worker; `finish` gets the compile's result.
///
/// `--src` is either a single `.rs` file (a bare worker: we generate a manifest
/// with `worker-common` as its one path dep) or a whole PROJECT DIRECTORY (its
/// own `Cargo.toml` + `src/` — so a tool can declare extra deps, e.g. `regex`,
/// that ride the cargo image's baked, seeded `target/`). Either way
/// `worker-common` is spliced in at `worker-common/` as a path dep, and the
/// compile runs at the cargo image's DEFAULT profile (dev) + musl target,
/// MATCHING the bake so it reuses the seeded dependency artifacts instead of
/// recompiling them (design/caos-expr.md, Phase 3; std/cargo/bake.nix).
fn start() -> Result<(), String> {
    for required in ["src", "worker-common"] {
        if !Path::new(&arg(required)).exists() {
            return Err(format!("--{required} is required"));
        }
    }
    // The cargo worker's image ref rides as a literal (a hash string, read as
    // content): rustc is a SEEDED core item, so bootstrap hand-builds its curry
    // binding `--cargo=<cargo image hash>` (design/caos-expr.md, Phase 3).
    let cargo = read_arg("cargo")?;
    // The default runner arrives the SAME way and is not normally a caller's
    // argument: rustc DEPENDS on it and curries onto it itself. A tool that
    // needs extra runtime capabilities can pass the distinct `output-runner`
    // arg; do not rebind `runner`, which is already part of the seeded rustc
    // curry and also determines where this factory executes.
    let runner = read_arg("runner")?;

    let proj = scratch("proj")?;
    let src = arg("src");
    // Fetch one level so we can tell a file from a project directory.
    caos(["get", &src])?;
    if Path::new(&src).is_dir() {
        // A whole project: link each of its top-level entries into proj (by CAS
        // hash — `caos put` resolves the links), then use its OWN Cargo.toml.
        // SKIP caos metadata: a deep-deps-shaped std tool carries `.caos-expr`,
        // `DEPS`, and a `DEEP-DEPS/` subtree of its (deepened) dependencies — none
        // of which is part of its cargo project. `DEEP-DEPS/` especially must not
        // reach cargo: it holds other tools' trees with their own nested
        // `Cargo.toml`s, which would derail package/workspace discovery.
        for entry in entries(&src)? {
            let name = file_name(&entry);
            if name == "DEEP-DEPS" || name == ".caos-expr" || name == "DEPS" {
                continue;
            }
            link(&entry, proj.join(name))?;
        }
        if !proj.join("Cargo.toml").exists() {
            return Err("--src is a directory but has no Cargo.toml".to_string());
        }
    } else {
        // A single .rs file: the source is src/main.rs and we generate a manifest.
        fs::create_dir(proj.join("src")).map_err(|e| format!("creating src dir: {e}"))?;
        link(&src, proj.join("src/main.rs"))?;
        fs::write(proj.join("Cargo.toml"), CARGO_TOML)
            .map_err(|e| format!("writing manifest: {e}"))?;
    }
    // worker-common as a path dep at a fixed location — the project's manifest
    // names it `worker-common = { path = "worker-common" }`.
    link(arg("worker-common"), proj.join("worker-common"))?;
    // Named code deps splice at their crate name, matching Cargo path deps.
    // Accept legacy depN args for one release; enumerate rather than stopping
    // at the first numeric gap. Duplicate destinations fail in link(), never
    // silently overwrite a source entry or another dependency.
    link_code_deps("/cas/args", &proj, dep_crate_name)?;
    caos(["put", path(&proj), "/cas/proj"])?;

    // No --profile: the cargo image's default is dev, which is what the bake
    // (musl, dev) precompiled the dependency graph at — so the tool's deps are
    // reused from the seeded target/ rather than recompiled. musl still links
    // static regardless of profile, so the binary runs on any base.
    let build = caos_curry(Arg::Hash(&cargo), &[("cmd", Arg::Lit("build"))])?;
    // Ourselves, in the `finish` position: rebuild our own curry (the runner
    // image with our bin re-bound) plus what finish needs. `cargo` and
    // `worker-common` deliberately don't ride — finish's cache key is just
    // (bin, runner, result).
    let bin = arg("worker1");
    let output_runner = arg("output-runner");
    let mut kvs: Vec<(&str, Arg)> =
        vec![("stage", Arg::Lit("finish")), ("runner", Arg::Lit(&runner))];
    if Path::new(&output_runner).exists() {
        kvs.push(("output-runner", Arg::Path(&output_runner)));
    }
    if Path::new(&bin).exists() {
        kvs.insert(0, ("worker1", Arg::Path(&bin)));
    }
    let me = caos_curry(Arg::Path(&own_image()), &kvs)?;
    run_then("/cas/proj", Arg::Hash(&build), Some(Arg::Hash(&me)))
}

/// The compile came back: a failing build errors the run (diagnostics in the
/// message); a good one becomes `curry(runner, bin=<binary>)` at `/cas/out`.
fn finish() -> Result<(), String> {
    let res = arg("result");
    caos(["get", &res])?; // one level: exit/stderr/bin placeholders appear
    let exit = read_blob(&format!("{res}/exit"))?;
    if exit.trim() != "0" {
        let stderr = read_blob(&format!("{res}/stderr")).unwrap_or_default();
        return Err(format!(
            "cargo build failed (exit {}):\n{}",
            exit.trim(),
            stderr.trim_end()
        ));
    }
    let bin = format!("{res}/bin/worker");
    caos(["get", &format!("{res}/bin")])?; // the binary's placeholder
    if !Path::new(&bin).exists() {
        return Err("cargo result carries no bin/worker".to_string());
    }
    // The default runner rides as a hash LITERAL (like `cargo`), while an
    // explicit output-runner is an already-resolved ArgTree at a CAS path.
    let output_runner = arg("output-runner");
    let default_runner;
    let runtime = if Path::new(&output_runner).exists() {
        Arg::Path(&output_runner)
    } else {
        default_runner = read_arg("runner")?;
        Arg::Hash(&default_runner)
    };
    let curried = caos_curry(runtime, &[("worker1", Arg::Path(&bin))])?;
    caos(["get-hash", &curried, "/cas/out"])
}

/// The generated manifest: the user's source as the `worker` binary, with the
/// linked-in `worker-common` as its one (path) dependency.
const CARGO_TOML: &str = "[package]\n\
     name = \"worker\"\n\
     version = \"0.0.0\"\n\
     edition = \"2021\"\n\
     \n\
     [[bin]]\n\
     name = \"worker\"\n\
     path = \"src/main.rs\"\n\
     \n\
     [dependencies]\n\
     worker-common = { path = \"worker-common\" }\n\
     \n\
     [profile.release]\n\
     strip = true\n";

/// Fetch and read a blob at a CAS path.
fn read_blob(cas_path: &str) -> Result<String, String> {
    caos(["get", cas_path])?;
    fs::read_to_string(cas_path).map_err(|e| format!("reading {cas_path}: {e}"))
}

fn link_code_deps(
    args: &str,
    proj: &Path,
    crate_name: impl Fn(&str) -> Result<String, String>,
) -> Result<(), String> {
    for dep in entries(args)? {
        let arg_name = file_name(&dep);
        if let Some(expected) = dep_arg_name(&arg_name)? {
            let name = crate_name(path(&dep))?;
            if !valid_crate_name(&name) || expected.is_some_and(|expected| expected != name) {
                return Err(format!(
                    "--{arg_name} carries crate {name:?}, expected {expected:?}"
                ));
            }
            link(&dep, proj.join(&name))?;
        }
    }
    Ok(())
}

/// `Some(Some(name))` for dep-name, `Some(None)` for legacy depN.
fn dep_arg_name(arg: &str) -> Result<Option<Option<&str>>, String> {
    if let Some(name) = arg.strip_prefix("dep-") {
        if !valid_crate_name(name) {
            return Err(format!("invalid dependency name in --{arg}"));
        }
        return Ok(Some(Some(name)));
    }
    Ok(arg
        .strip_prefix("dep")
        .filter(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
        .map(|_| None))
}

fn valid_crate_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// The package name determines a single safe project path component.
fn manifest_crate_name(text: &str) -> Result<String, String> {
    let mut package = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            package = line == "[package]";
        } else if package {
            if let Some(("name", value)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                let name = value
                    .strip_prefix('"')
                    .and_then(|v| v.split_once('"').map(|(n, _)| n))
                    .or_else(|| {
                        value
                            .strip_prefix('\'')
                            .and_then(|v| v.split_once('\'').map(|(n, _)| n))
                    })
                    .ok_or("package name must be a quoted string")?;
                if valid_crate_name(name) {
                    return Ok(name.to_string());
                }
                return Err(format!("invalid dependency crate name {name:?}"));
            }
        }
    }
    Err("no [package] name".to_string())
}

/// Fetch a code-dep's Cargo.toml and read its package name.
fn dep_crate_name(dep: &str) -> Result<String, String> {
    caos(["get", dep])?;
    let text = read_blob(&format!("{dep}/Cargo.toml"))?;
    manifest_crate_name(&text).map_err(|e| format!("{dep}/Cargo.toml: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_and_legacy_deps() {
        assert_eq!(
            dep_arg_name("dep-llm-client").unwrap(),
            Some(Some("llm-client"))
        );
        assert_eq!(
            dep_arg_name("dep-session-protocol").unwrap(),
            Some(Some("session-protocol"))
        );
        for name in ["dep0", "dep2", "dep19"] {
            assert_eq!(dep_arg_name(name).unwrap(), Some(None));
        }
        for name in ["src", "dep", "dependency", "dep0x"] {
            assert_eq!(dep_arg_name(name).unwrap(), None);
        }
        for name in ["dep-", "dep-..", "dep-a/b", "dep-!bad"] {
            assert!(dep_arg_name(name).is_err());
        }
    }

    #[test]
    fn links_named_and_sparse_legacy_deps_and_rejects_conflicts() {
        let root = std::env::temp_dir().join(format!("caos-rustc-deps-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let args = root.join("args");
        let proj = root.join("proj");
        fs::create_dir(&args).unwrap();
        fs::create_dir(&proj).unwrap();
        for (arg, name) in [
            ("dep-llm-client", "llm-client"),
            ("dep2", "session-protocol"),
            ("src", "ignored"),
        ] {
            fs::write(args.join(arg), name).unwrap();
        }
        let name = |dep: &str| fs::read_to_string(dep).map_err(|e| e.to_string());
        link_code_deps(path(&args), &proj, name).unwrap();
        assert_eq!(
            fs::read_to_string(proj.join("llm-client")).unwrap(),
            "llm-client"
        );
        assert_eq!(
            fs::read_to_string(proj.join("session-protocol")).unwrap(),
            "session-protocol"
        );
        assert!(!proj.join("ignored").exists());
        // Neither a pre-existing project path nor two deps for one crate can
        // be overwritten; named/legacy aliases are not last-writer-wins.
        assert!(link_code_deps(path(&args), &proj, name).is_err());
        fs::remove_file(proj.join("llm-client")).unwrap();
        fs::remove_file(proj.join("session-protocol")).unwrap();
        fs::write(args.join("dep0"), "llm-client").unwrap();
        assert!(link_code_deps(path(&args), &proj, name).is_err());
        fs::remove_file(args.join("dep0")).unwrap();
        fs::write(args.join("dep-llm-client"), "wrong-name").unwrap();
        assert!(link_code_deps(path(&args), &proj, name)
            .unwrap_err()
            .contains("wrong-name"));
    }

    #[test]
    fn package_name_is_safe_and_comes_from_package_section() {
        let manifest = "[lib]\nname = \"wrong\"\n[package]\nname = \"llm-client\"\n";
        assert_eq!(manifest_crate_name(manifest).unwrap(), "llm-client");
        assert_eq!(
            manifest_crate_name("[package]\nname = 'foo-bar'").unwrap(),
            "foo-bar"
        );
        for text in [
            "[lib]\nname = \"wrong\"",
            "[package]\nname = \"../escape\"",
            "[package]\nname = \"\"",
        ] {
            assert!(manifest_crate_name(text).is_err());
        }
    }
}
