//! caos-cli: the user-facing caos client.
//!
//! This is what a person runs from inside their working tree. It uses the server
//! as a `caos` git remote ([`caos::GitTransport`]): objects are built in the
//! local working repo and exchanged with the server by negotiated push/fetch, so
//! a large unchanged tree is almost free to "upload" and an edit ships only its
//! delta. Compute is triggered over HTTP against the same server — its URL is
//! the `caos` remote's URL, never an env var, unless `--server=<url>` ahead of
//! the command overrides it for that invocation.
//!
//! There is no `/cas` here — that's the worker's world. The commands: `run`
//! (compute, with the result checked out to any host path, or a file result
//! streamed to stdout when no path is given), `curry` (bind args to an image,
//! printing the curried ref), `import-image` (get a docker image into caos,
//! printing its hash), and `talk`/`tui`/`chat` (agent sessions — see
//! design/agent-harness.md; `talk` is the everyday surface, `chat` the
//! explicit one-turn form). The object-level commands (`get`/`put`/…) live
//! only in the worker `caos`, which runs inside a sandbox with a real `/cas`.

use std::process::ExitCode;

use caos::{prog_name, GitTransport};

mod tui;

fn main() -> ExitCode {
    ensure_helper_on_path();
    caos::install_ticket_transport(Box::new(IrohTransport {
        client: std::sync::OnceLock::new(),
    }));
    caos::set_secret_readers(caos_cli::secret_store::reader_keys());
    let args: Vec<String> = std::env::args().collect();
    let args = match take_global_flags(&args).and_then(|(global, args)| {
        if let Some(server) = global.server {
            caos::set_server_override(&server)?;
        }
        if let Some(priority) = global.priority {
            caos::set_request_priority(priority)?;
        }
        Ok(args)
    }) {
        Ok(args) => args,
        Err(err) => {
            eprintln!("{}: {err}", prog_name(&args));
            return ExitCode::FAILURE;
        }
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{}: {err}", prog_name(&args));
            ExitCode::FAILURE
        }
    }
}

/// The flags that come BEFORE the command and apply to every request it sends.
#[derive(Debug, Default, PartialEq)]
struct GlobalFlags {
    server: Option<String>,
    priority: Option<i64>,
}

/// The range `--priority` accepts: the server's (design/runner-protocol.md,
/// "Priority"). The server clamps anything outside it; refusing it here says so.
const PRIORITY_RANGE: std::ops::RangeInclusive<i64> = -100..=100;

/// Consume the flags that come BEFORE the command and apply to all of them,
/// returning argv with them removed, so every command still sees its own
/// arguments from `args[2..]`, and the flags they named.
///
/// `--server=<url>` (or `--server <url>`) names the caos server for this
/// invocation, overriding the checkout's `caos` git remote — for every
/// command: `caos-cli --server=caos://<ticket> watch <ticket>`.
///
/// `--priority=<n>` (or `--priority <n>`) is the scheduling priority of every
/// request for work the command sends: `caos-cli --priority=10 run-tool test`.
/// It is a header, never a computation argument, so it changes no result and
/// no cache key; that is why it goes here and not among the command's
/// `--name=value` arguments, which are the worker's.
///
/// Only flags ahead of the command are global; a `--server` after it belongs to
/// that command (`secrets-push` and `tui` take their own; `mcp` takes only this
/// one), and a `--priority` after it is the worker's argument like any other.
fn take_global_flags(args: &[String]) -> Result<(GlobalFlags, Vec<String>), String> {
    let mut rest = args.iter().skip(1);
    let mut flags = GlobalFlags::default();
    let mut out = vec![args.first().cloned().unwrap_or_default()];
    while let Some(arg) = rest.next() {
        let mut value = |name: &str| -> Result<Option<String>, String> {
            if let Some(value) = arg.strip_prefix(&format!("--{name}=")) {
                Ok(Some(value.to_string()))
            } else if *arg == format!("--{name}") {
                rest.next()
                    .cloned()
                    .map(Some)
                    .ok_or(format!("--{name} needs a value: --{name}=<value>"))
            } else {
                Ok(None)
            }
        };
        if let Some(server) = value("server")? {
            if server.is_empty() || server.starts_with('-') || server.chars().any(char::is_control)
            {
                return Err(format!("invalid --server URL: {server:?}"));
            }
            if flags.server.replace(server).is_some() {
                return Err("--server given more than once".to_string());
            }
        } else if let Some(priority) = value("priority")? {
            let priority = priority
                .parse::<i64>()
                .ok()
                .filter(|p| PRIORITY_RANGE.contains(p))
                .ok_or(format!(
                    "--priority needs an integer from {} to {}, got {priority:?}",
                    PRIORITY_RANGE.start(),
                    PRIORITY_RANGE.end()
                ))?;
            if flags.priority.replace(priority).is_some() {
                return Err("--priority given more than once".to_string());
            }
        } else {
            out.push(arg.clone());
            break;
        }
    }
    out.extend(rest.cloned());
    Ok((flags, out))
}

fn run(args: &[String]) -> Result<(), String> {
    match args.get(1).map(String::as_str) {
        // `run [output] --base:<type>=<image> [...]`. `[output]` is a host path
        // to check the result out to — the run's only positional, and the only
        // token that isn't a `--flag`. Every `--name[:type]=value` after it is a
        // computation argument and therefore part of the ArgTree (the cache
        // key), including the reserved `--base`, which names the worker to run.
        Some("run") => {
            let (output, kvs) = match &args[2..] {
                [] => return Err(usage(args)),
                [output, kvs @ ..] if !output.starts_with("--") => (Some(output.as_str()), kvs),
                kvs => (None, kvs),
            };
            caos::cli_run(&transport()?, output, kvs)
        }
        // `curry [--unbind=<name> ...] --base:<type>=<arg tree> [--name=value | --name:@=path ...]` —
        // bind args to the `--base` ArgTree (a bare image, a curry node, or a flat
        // args tree), printing a ref to the curried ArgTree (run it like any
        // other). Path args are host paths to ingest;
        // `--unbind` releases a bound arg so it can be rebound.
        Some("curry") => caos::cli_curry(&transport()?, &args[2..]),
        // `prepare-request --base:<type>=<image> [...]` — build and push the
        // exact flat runnable request without executing it.
        Some("prepare-request") => caos::cli_prepare_request(&transport()?, &args[2..]),
        // `import-image [--base docker://<ref>] <docker-archive>` — store a
        // docker-archive image into caos and print the git hash of the resulting
        // git-docker image. With `--base`, the archive's layers are stored as a
        // delta to stack on that stock base (which stays out of git).
        Some("import-image") => match &args[2..] {
            [archive] => caos::import_image(&transport()?, archive, None),
            [flag, base, archive] if flag == "--base" => {
                caos::import_image(&transport()?, archive, Some(base))
            }
            _ => Err(usage(args)),
        },
        // `talk [<prompt>] [flags]` — agent session, everyday surface:
        // continues the repo's most recent session (`-c` picks one,
        // `--new` starts another); with no prompt on a terminal it loops, one
        // turn per line. Flag parsing and usage live in the session client.
        Some("talk") => caos_cli::cli_talk(&transport()?, &args[2..]),
        // `mcp hook` / `mcp serve` — record a Claude Code session as an ordinary
        // session. Its transport is not this one: the process is started
        // by Claude Code, not by a person standing in the repository.
        Some("mcp") => caos_cli::cli_mcp(&args[2..]),
        Some("tui") => tui::run(&args[2..]).map_err(|error| format!("tui: {error}")),
        // `chat <name> [-m <message>] [flags]` — one explicit turn of a named
        // session on its shared canonical head. Flag parsing (and the
        // chat-specific usage) lives in the session client.
        Some("chat") => caos_cli::cli_chat(&transport()?, &args[2..]),
        // `run-tool <script | name> [--name=value ...]` — run a caos-tool (a
        // directory with a `.caos-expr`, `caos-tools/<name>` for a bare name) as a caos
        // job over this repo's tree: what an agent's tool invocation does,
        // callable by hand. See `caos::cli_run_tool` for the result conventions.
        Some("run-tool") => caos::cli_run_tool(&transport()?, &args[2..]),
        // `eval-path [--tree=<oid>] <path>` — evaluate the `.caos-expr` files
        // from the tree root down to <path> and print the result's
        // "<kind> <hash>". With no --tree, the tracked source tree is the
        // start. See design/caos-expr.md.
        Some("eval-path") => {
            let (tree, path) = match &args[2..] {
                [path] => (None, path.as_str()),
                [flag, path] if flag.starts_with("--tree=") => {
                    (Some(&flag["--tree=".len()..]), path.as_str())
                }
                _ => return Err(usage(args)),
            };
            caos::cli_eval_path(&transport()?, tree, path)
        }
        // `get <hash> <path>` — check a result out on the host, the escape
        // hatch from laziness. `run-tool` prints a hash and materializes
        // nothing, which is right for the common case and useless when you
        // want to read a test's full record (its output, the inner stack's
        // logs). Objects it already has cost nothing, so checking out a
        // 218 MB image you have most of is a local write, not a download.
        Some("get") => match &args[2..] {
            [hash, path] => caos::cli_get(&transport()?, hash, path),
            _ => Err(usage(args)),
        },
        // `status [--all] <arg tree hash>` — what is running under an ArgTree,
        // or (with --all) what happened, as JSON
        // (SPEC.md "Tracing"). The same view `run`/`run-tool` show live, for a
        // run happening elsewhere or one you want to look at after the fact.
        Some("status") => match &args[2..] {
            [arg_tree] => caos::cli_status(&transport()?, arg_tree, false),
            [flag, arg_tree] if flag == "--all" => caos::cli_status(&transport()?, arg_tree, true),
            _ => Err(usage(args)),
        },
        // `get-version` — the caos revision the server was started from, as
        // text. For a CI job to build a pinned `:@@=` locator for the std
        // that matches the deploy; it is not a `run-tool` feature.
        Some("get-version") => match &args[2..] {
            [] => caos::cli_get_version(&transport()?),
            _ => Err(usage(args)),
        },
        // `watch <ticket>` — the live view `run`/`run-tool` draw while they
        // wait, for a run you are not attached to. The ticket is the one they
        // print, and the one an agent's `start` returns. (An ArgTree hash
        // works too, for a request formed and run directly.) Returns when the
        // run has no current work.
        Some("watch") => match &args[2..] {
            [arg_tree] => caos::cli_watch(&transport()?, arg_tree),
            _ => Err(usage(args)),
        },
        // `secrets-init --dir=<d>` / `secrets-push --dir=<d> [--server=<url>]` — the
        // server-held store (SPEC.md, "Secrets"). No caos tree needed.
        Some("secrets-init") => caos_cli::secret_store::cli_secrets_init(&args[2..]),
        Some("secrets-push") => caos_cli::secret_store::cli_secrets_push(&args[2..]),
        _ => Err(usage(args)),
    }
}

/// The CLI talks to the server as the `caos` git remote, over the local repo.
fn transport() -> Result<GitTransport, String> {
    GitTransport::from_cwd()
}

/// The caos revision this build came from, injected by the flake's wrapper
/// (`CAOS_REV`) rather than compiled in — a compile-time rev would re-key the
/// Rust workspace on every commit. `unknown` when run straight out of `cargo
/// build`, or from any build that did not set it, which is the honest answer:
/// the point of printing it is to tell a STALE command apart from a current
/// one, and a binary that cannot say is not evidence that it is current.
fn build_rev() -> String {
    std::env::var("CAOS_REV").unwrap_or_else(|_| "unknown".to_string())
}

fn usage(args: &[String]) -> String {
    let prog = prog_name(args);
    let rev = build_rev();
    format!(
        "{prog} ({rev})\n\
         usage: {prog} [--server=<url>] [--priority=<n>] <command> ...\n  \
         (--server names the caos server, overriding the checkout's `caos` git remote;\n   \
         --priority, -100 to 100, default 0, runs the command's work sooner or later\n   \
         when runners are busy, and never changes a result or its cache key)\n  \
         {prog} run [output] --base:<type>=<image> [--name=value | --name:@=path ...]\n  \
         {prog} curry [--unbind=<name> ...] --base:<type>=<arg tree> [--name=value | --name:@=path ...]\n    \
         (an image is --base:@=<dir>, --base:docker=<ref> or --base:hash=<oid>)\n  \
         {prog} prepare-request --base:<type>=<image-or-arg tree> [--name=value | --name:@=path ...]\n  \
         {prog} import-image [--base docker://<ref>] <docker-archive>\n  \
         {prog} talk [<prompt>] [-c <name>] [--new] [--log] [--username <name>] [session options]\n  \
         {prog} tui [-c <name>] [--new] [--username <name>] [session options]\n  \
         {prog} chat <name> [-m <message>] [--base <revspec>] [--log] [--username <name>] [session options]\n    \
         (a session names its two workers: --llm-step:@=<path> --llm-call:@=<path>,\n     \
         typed like any image arg — caos-std/<name> in a repo that mounted caos)\n  \
         {prog} --server=<url> mcp <hook | serve | diag> --llm-step:@@=<locator> [--base:@@=<locator>]\n    \
         (Claude Code: the hook that records a session, and the MCP tool server it spawns)\n  \
         {prog} run-tool <script | name> [--name=value ...]\n  \
         {prog} eval-path [--tree=<oid>] <path>\n  \
         {prog} get <hash> <path>\n  \
         {prog} status [--all] <arg tree hash>\n  \
         {prog} get-version\n  \
         {prog} watch <ticket>\n  \
         {prog} secrets-init --dir=<d>\n  \
         {prog} secrets-push --dir=<d> [--server=<url>] [--max-parallel=<n>]"
    )
}

/// Teach this binary to reach a `caos://` server.
///
/// The transport is INSTALLED rather than linked into `caos` itself, because
/// that crate is also the worker's setuid `/bin/caos` and cargo unifies features
/// across workspace members — a dependency there would bake iroh, quinn and
/// tokio into every worker image. A host binary is the right place to pay for
/// it, and this is the host binary.
///
/// Lazy in the useful sense: the client is built on the first `caos://` request,
/// so an ordinary HTTP-remote run never binds an endpoint or starts a runtime.
struct IrohTransport {
    client: std::sync::OnceLock<Result<caos_iroh::http::HttpClient, String>>,
}

impl caos::TicketTransport for IrohTransport {
    fn request(
        &self,
        base: &str,
        request: &caos::ServerRequest,
    ) -> Result<caos::ServerResponse, String> {
        // Set CAOS_IROH_TRACE to see each request and how long it took. A ticket
        // server is remote by definition, so "which call is slow" is the first
        // question about any run that feels wrong, and it is invisible otherwise.
        let trace = std::env::var_os("CAOS_IROH_TRACE").is_some();
        if trace {
            eprintln!("caos-iroh: -> {} {}", request.method, request.path);
        }
        let started = std::time::Instant::now();
        let answer = self.send(base, request);
        if trace {
            match &answer {
                Ok(response) => eprintln!(
                    "caos-iroh: <- {} {} {} in {:.3}s ({} bytes)",
                    request.method,
                    request.path,
                    response.status,
                    started.elapsed().as_secs_f64(),
                    response.body.len()
                ),
                Err(error) => eprintln!(
                    "caos-iroh: <- {} {} failed in {:.3}s: {error}",
                    request.method,
                    request.path,
                    started.elapsed().as_secs_f64()
                ),
            }
        }
        answer
    }
}

impl IrohTransport {
    fn send(
        &self,
        base: &str,
        request: &caos::ServerRequest,
    ) -> Result<caos::ServerResponse, String> {
        let client = self
            .client
            .get_or_init(caos_iroh::http::HttpClient::new)
            .as_ref()
            .map_err(String::clone)?;
        let response = client.request(
            base,
            request.method,
            request.path,
            request.headers,
            request.body,
            request.timeout_secs.map(std::time::Duration::from_secs),
        )?;
        // Headers ride along: receipts such as `X-Caos-Cache` are only in them.
        Ok(caos::ServerResponse {
            status: response.status,
            reason: response.reason,
            headers: response.headers,
            body: response.body,
        })
    }
}

/// Put this binary's own directory on PATH, so `git` can find
/// `git-remote-caos`.
///
/// A `caos://` remote is served by a helper git execs BY NAME off PATH, and
/// `caos-cli` shells out to git for every push and fetch — so a client that can
/// reach a ticket server itself, while the git it drives cannot, fails halfway
/// through a run with `git: 'remote-caos' is not a git command`. Which is what
/// happened the first time this was tried end to end.
///
/// Derived from `current_exe` rather than baked in at build time, so it holds for
/// a cargo target directory, a nix store path and a copied-out binary alike —
/// the helper always ships beside the client.
///
/// APPENDED, not prepended: this is about adding a name nothing else provides,
/// not about winning over the user's own tools. A directory already on PATH is
/// left where it is.
fn ensure_helper_on_path() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    if std::env::split_paths(&path).any(|entry| entry == dir) {
        return;
    }
    let mut entries: Vec<std::path::PathBuf> = std::env::split_paths(&path).collect();
    entries.push(dir.to_path_buf());
    if let Ok(joined) = std::env::join_paths(entries) {
        // SAFETY: called once at the top of main, before any thread is spawned.
        unsafe { std::env::set_var("PATH", joined) };
    }
}

#[cfg(test)]
mod global_flag_tests {
    use super::{take_global_flags, GlobalFlags};

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn server_before_the_command_is_taken_out() {
        let (flags, rest) =
            take_global_flags(&argv(&["caos-cli", "--server=caos://t", "watch", "abc"])).unwrap();
        assert_eq!(flags.server.as_deref(), Some("caos://t"));
        assert_eq!(rest, argv(&["caos-cli", "watch", "abc"]));
        let (flags, rest) = take_global_flags(&argv(&[
            "caos-cli",
            "--server",
            "http://h:1",
            "status",
            "x",
        ]))
        .unwrap();
        assert_eq!(flags.server.as_deref(), Some("http://h:1"));
        assert_eq!(rest, argv(&["caos-cli", "status", "x"]));
    }

    #[test]
    fn priority_before_the_command_is_taken_out() {
        let (flags, rest) = take_global_flags(&argv(&[
            "caos-cli",
            "--priority=7",
            "--server=http://h",
            "run",
            "--base:@=x",
        ]))
        .unwrap();
        assert_eq!(
            flags,
            GlobalFlags {
                server: Some("http://h".to_string()),
                priority: Some(7),
            }
        );
        assert_eq!(rest, argv(&["caos-cli", "run", "--base:@=x"]));
        let (flags, _) =
            take_global_flags(&argv(&["caos-cli", "--priority", "-100", "run-tool", "t"])).unwrap();
        assert_eq!(flags.priority, Some(-100));
    }

    #[test]
    fn flags_after_the_command_belong_to_the_command() {
        // `--priority` after `run` is an argument of the worker, in its ArgTree.
        for args in [
            argv(&["caos-cli", "secrets-push", "--dir=d", "--server=http://h"]),
            argv(&["caos-cli", "run", "--base:@=x", "--priority=3"]),
        ] {
            let (flags, rest) = take_global_flags(&args).unwrap();
            assert_eq!(flags, GlobalFlags::default());
            assert_eq!(rest, args);
        }
    }

    #[test]
    fn no_flags_leaves_argv_alone() {
        for args in [
            argv(&["caos-cli"]),
            argv(&["caos-cli", "run", "--base:@=x"]),
        ] {
            assert_eq!(
                take_global_flags(&args).unwrap(),
                (GlobalFlags::default(), args)
            );
        }
    }

    #[test]
    fn bad_global_flags_are_refused() {
        for args in [
            argv(&["caos-cli", "--server"]),
            argv(&["caos-cli", "--server=", "watch", "t"]),
            argv(&["caos-cli", "--server", "--other", "watch"]),
            argv(&["caos-cli", "--server=a", "--server=b", "watch", "t"]),
            argv(&["caos-cli", "--priority"]),
            argv(&["caos-cli", "--priority=high", "run"]),
            argv(&["caos-cli", "--priority=101", "run"]),
            argv(&["caos-cli", "--priority=-101", "run"]),
            argv(&["caos-cli", "--priority=1", "--priority=2", "run"]),
        ] {
            assert!(take_global_flags(&args).is_err(), "{args:?}");
        }
    }
}
