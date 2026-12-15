//! The `grep` tool: validate the call, run the rgrep fold over the scope, render
//! its sparse result as `path:linenum:line`.
//!
//! Two stages, named by `--stage` (SPEC, "Worker scripts"), because a worker may
//! not block on a run: the first records a continuation and exits, and the server
//! calls the second with the fold's result.
//!
//! * absent: check the pattern compiles and the scope exists, then `run-then` the
//!   rgrep image (this tool's `--rgrep` arg) over the scope, with the pattern
//!   curried on, and this worker's own image as the `then`.
//! * `render`: walk the sparse tree rgrep returned (files are match blobs, `linenum:line` per line;
//!   subtrees recurse) and print the lines while they fit the budget, then count what
//!   is left and say how to narrow.
//!
//! A call the model got wrong is a VALUE, never a failed worker: `{stdout,
//! failed}`, the convention a reader tool answers with (design/tool-contract.md).

use std::fs;
use std::path::Path;
use std::process::ExitCode;

use worker_common::{
    arg, caos, caos_curry, cas_hash, entries, file_name, own_image, path, read_arg_opt, run_then,
    run_worker, scratch, Arg,
};

/// Rendered output past which the rest is only counted, so one search cannot fill
/// a model's context.
const MAX_BYTES: usize = 100_000;

fn main() -> ExitCode {
    run_worker("grep", run)
}

fn run() -> Result<(), String> {
    match read_arg_opt("stage")?.as_deref() {
        None | Some("") => start(),
        Some("render") => render(),
        Some(other) => Err(format!("unknown stage {other:?}")),
    }
}

/// An argument VERBATIM: a pattern's leading or trailing space is part of it.
fn input(name: &str) -> Result<Option<String>, String> {
    let file = arg(name);
    if !Path::new(&file).exists() {
        return Ok(None);
    }
    caos(["get", &file])?;
    fs::read_to_string(&file)
        .map(Some)
        .map_err(|e| format!("reading {name}: {e}"))
}

/// The answer for a call the model got wrong: `{stdout, failed}`.
fn failed(message: &str) -> Result<(), String> {
    let dir = scratch("grep-out")?;
    fs::write(dir.join("stdout"), format!("grep: {message}\n"))
        .map_err(|e| format!("writing stdout: {e}"))?;
    fs::write(dir.join("failed"), "grep failed\n")
        .map_err(|e| format!("writing failed: {e}"))?;
    caos(["put", path(&dir), "/cas/out"])
}

/// The answer under the root contract (design/tool-contract.md): `{stdout}`.
fn answer(text: &str) -> Result<(), String> {
    let dir = scratch("grep-out")?;
    fs::write(dir.join("stdout"), text).map_err(|e| format!("writing stdout: {e}"))?;
    caos(["put", path(&dir), "/cas/out"])
}

fn start() -> Result<(), String> {
    let Some(pattern) = input("pattern")? else {
        return failed("grep needs a string `pattern`");
    };
    if let Err(error) = regex::Regex::new(&pattern) {
        return failed(&format!("invalid pattern: {error}"));
    }
    // The scope is the root: a file, a directory, or a source tree, which
    // resolving with no path turns into its code tree.
    let root = arg("root");
    if fs::symlink_metadata(&root).is_err() {
        return failed("nothing is at the root path. Check it with ls on the directory above it");
    }
    let relative = String::new();
    let scope = "/cas/grep-scope";
    let output = std::process::Command::new("caos")
        .args(["resolve", &cas_hash(&root)?, "", scope])
        .output()
        .map_err(|e| format!("launching caos resolve: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.trim_end();
        let reason = reason.strip_prefix("caos: ").unwrap_or(reason);
        return failed(&format!("the root: {reason}"));
    }

    // The fold is the rgrep image with the pattern bound. Its cache key is
    // (subtree, pattern), which is what makes a scoped search cheap.
    let rgrep = cas_hash(&arg("rgrep"))?;
    let fold = caos_curry(Arg::Hash(&rgrep), &[("pattern", Arg::Lit(&pattern))])?;

    // `own_image` is the UNWRAPPED base: curry layers expand into args before a
    // request is stored, so the `then` rebinds `worker1` (the binary this image
    // ships as, when it is a runner-pool one) beside what the render stage needs.
    let me = own_image();
    let bin = arg("worker1");
    let mut then_args: Vec<(&str, Arg)> = vec![
        ("stage", Arg::Lit("render")),
        ("scope", Arg::Lit(&relative)),
    ];
    if Path::new(&bin).exists() {
        then_args.push(("worker1", Arg::Path(&bin)));
    }
    let then = caos_curry(Arg::Path(&me), &then_args)?;
    run_then(scope, Arg::Hash(&fold), Some(Arg::Hash(&then)))
}

fn render() -> Result<(), String> {
    let scope = input("scope")?.unwrap_or_default();
    let result = arg("result");
    caos(["get", &result])?;
    let p = Path::new(&result);

    // A file-scoped search's result is the match blob itself.
    if p.is_file() {
        let text = fs::read_to_string(p).map_err(|e| format!("reading the matches: {e}"))?;
        if text.is_empty() {
            return answer("no matches");
        }
        let rendered: String = text
            .lines()
            .map(|l| {
                if scope.is_empty() {
                    format!("{l}\n")
                } else {
                    format!("{scope}:{l}\n")
                }
            })
            .collect();
        return answer(rendered.trim_end());
    }

    let mut out = Render {
        text: String::new(),
        overflow_files: 0,
    };
    let prefix = if scope.is_empty() {
        String::new()
    } else {
        format!("{scope}/")
    };
    out.walk(p, &prefix)?;
    if out.text.is_empty() && out.overflow_files == 0 {
        return answer("no matches");
    }
    let mut text = out.text;
    if out.overflow_files > 0 {
        text += &format!(
            "\n[truncated — {} more matching file(s); narrow the pattern or search a \
             subdirectory]",
            out.overflow_files
        );
    }
    answer(text.trim_end())
}

struct Render {
    text: String,
    /// Matching files not rendered once the budget was hit.
    overflow_files: usize,
}

impl Render {
    /// Depth-first over the sparse tree: files are match blobs (`linenum:line`
    /// per line), subtrees recurse. Past [`MAX_BYTES`] of output, stop reading
    /// contents and just count matching files.
    fn walk(&mut self, dir: &Path, prefix: &str) -> Result<(), String> {
        caos(["get", path(dir)])?;
        for child in entries(path(dir))? {
            let name = file_name(&child);
            if child.is_dir() {
                self.walk(&child, &format!("{prefix}{name}/"))?;
                continue;
            }
            if self.text.len() >= MAX_BYTES {
                self.overflow_files += 1;
                continue;
            }
            caos(["get", path(&child)])?;
            let text = fs::read_to_string(&child)
                .map_err(|e| format!("reading {}: {e}", child.display()))?;
            for line in text.lines() {
                self.text.push_str(&format!("{prefix}{name}:{line}\n"));
            }
        }
        Ok(())
    }
}
