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
//! printing its hash), and `talk`/`chat` (agent sessions — see
//! design/agent-harness.md; `talk` is the everyday surface, `chat` the
//! explicit one-turn form). The object-level commands (`get`/`put`/…) live
//! only in the worker `caos`, which runs inside a sandbox with a real `/cas`.

use std::process::ExitCode;

use caos::{prog_name, GitTransport};

fn main() -> ExitCode {
    caos_cli::host_runtime::ensure_helper_on_path();
    caos_cli::host_runtime::install_ticket_transport();
    let args: Vec<String> = std::env::args().collect();
    let args = match take_global_flags(&args).and_then(|(server, args)| {
        if let Some(server) = server {
            caos::set_server_override(&server)?;
        }
        Ok(args)
    }) {
        Ok(args) => args,
        Err(err) => {
            eprintln!("{}: {err}", prog_name(&args));
            return ExitCode::FAILURE;
        }
    };
    if command_needs_secret_readers(args.get(1).map(String::as_str)) {
        caos::set_secret_readers(caos_cli::secret_store::reader_keys());
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{}: {err}", prog_name(&args));
            ExitCode::FAILURE
        }
    }
}

/// Consume the flags that come BEFORE the command and apply to all of them,
/// returning argv with them removed, so every command still sees its own
/// arguments from `args[2..]`, and the `--server` they named.
///
/// `--server=<url>` (or `--server <url>`) names the caos server for this
/// invocation, overriding the checkout's `caos` git remote — for every
/// command: `caos-cli --server=caos://<ticket> watch <ticket>`. Only flags
/// ahead of the command are global; a `--server` after it belongs to that
/// command (`secrets-push` takes its own; `mcp` takes only this one).
fn take_global_flags(args: &[String]) -> Result<(Option<String>, Vec<String>), String> {
    let mut rest = args.iter().skip(1);
    let mut server = None;
    let mut out = vec![args.first().cloned().unwrap_or_default()];
    while let Some(arg) = rest.next() {
        let value = if let Some(value) = arg.strip_prefix("--server=") {
            value.to_string()
        } else if arg == "--server" {
            rest.next()
                .cloned()
                .ok_or("--server needs a URL: --server=<url>")?
        } else {
            out.push(arg.clone());
            break;
        };
        if server.replace(value).is_some() {
            return Err("--server given more than once".to_string());
        }
    }
    out.extend(rest.cloned());
    if let Some(server) = &server {
        if server.is_empty() || server.starts_with('-') || server.chars().any(char::is_control) {
            return Err(format!("invalid --server URL: {server:?}"));
        }
    }
    Ok((server, out))
}

/// Only commands that evaluate images or submit session work present reader keys.
/// Object reads, status/version queries, and managing the secret store do not.
fn command_needs_secret_readers(command: Option<&str>) -> bool {
    matches!(
        command,
        Some(
            "run"
                | "curry"
                | "prepare-request"
                | "talk"
                | "mcp"
                | "chat"
                | "run-tool"
                | "eval-path"
        )
    )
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
        Some("tui") => Err(
            "the TUI is now a separate binary; run caos-tui with the same session options".into(),
        ),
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
         usage: {prog} [--server=<url>] <command> ...\n  \
         (--server names the caos server, overriding the checkout's `caos` git remote)\n  \
         {prog} run [output] --base:<type>=<image> [--name=value | --name:@=path ...]\n  \
         {prog} curry [--unbind=<name> ...] --base:<type>=<arg tree> [--name=value | --name:@=path ...]\n    \
         (an image is --base:@=<dir>, --base:docker=<ref> or --base:hash=<oid>)\n  \
         {prog} prepare-request --base:<type>=<image-or-arg tree> [--name=value | --name:@=path ...]\n  \
         {prog} import-image [--base docker://<ref>] <docker-archive>\n  \
         {prog} talk [<prompt>] [-c <name>] [--new] [--log] [--username <name>] [session options]\n  \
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
         {prog} secrets-push --dir=<d> [--server=<url>]"
    )
}

#[cfg(test)]
mod global_flag_tests {
    use super::take_global_flags;

    #[test]
    fn only_evaluation_and_session_commands_read_secret_config() {
        for command in [
            "run",
            "curry",
            "prepare-request",
            "talk",
            "mcp",
            "chat",
            "run-tool",
            "eval-path",
        ] {
            let args = argv(&["caos-cli", "--server=http://h", command]);
            let (_, args) = take_global_flags(&args).unwrap();
            assert!(
                super::command_needs_secret_readers(args.get(1).map(String::as_str)),
                "{command}"
            );
        }
        for command in [
            "get-version",
            "get",
            "status",
            "watch",
            "import-image",
            "secrets-init",
            "secrets-push",
            "tui",
            "--help",
            "unknown",
        ] {
            assert!(
                !super::command_needs_secret_readers(Some(command)),
                "{command}"
            );
        }
        assert!(!super::command_needs_secret_readers(None));
    }

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn server_before_the_command_is_taken_out() {
        let (server, rest) =
            take_global_flags(&argv(&["caos-cli", "--server=caos://t", "watch", "abc"])).unwrap();
        assert_eq!(server.as_deref(), Some("caos://t"));
        assert_eq!(rest, argv(&["caos-cli", "watch", "abc"]));
        let (server, rest) = take_global_flags(&argv(&[
            "caos-cli",
            "--server",
            "http://h:1",
            "status",
            "x",
        ]))
        .unwrap();
        assert_eq!(server.as_deref(), Some("http://h:1"));
        assert_eq!(rest, argv(&["caos-cli", "status", "x"]));
    }

    #[test]
    fn server_after_the_command_belongs_to_the_command() {
        let args = argv(&["caos-cli", "secrets-push", "--dir=d", "--server=http://h"]);
        let (server, rest) = take_global_flags(&args).unwrap();
        assert_eq!(server, None);
        assert_eq!(rest, args);
    }

    #[test]
    fn no_flags_leaves_argv_alone() {
        for args in [
            argv(&["caos-cli"]),
            argv(&["caos-cli", "run", "--base:@=x"]),
        ] {
            assert_eq!(take_global_flags(&args).unwrap(), (None, args));
        }
    }

    #[test]
    fn bad_server_flags_are_refused() {
        for args in [
            argv(&["caos-cli", "--server"]),
            argv(&["caos-cli", "--server=", "watch", "t"]),
            argv(&["caos-cli", "--server", "--other", "watch"]),
            argv(&["caos-cli", "--server=a", "--server=b", "watch", "t"]),
        ] {
            assert!(take_global_flags(&args).is_err(), "{args:?}");
        }
    }
}
