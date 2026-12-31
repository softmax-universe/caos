//! Standalone `rocaos` command-line interface; see `docs/ROCAOS_CLI_AND_GIT_REMOTE.md`.

mod cli;

fn main() -> std::process::ExitCode {
    cli::main()
}
