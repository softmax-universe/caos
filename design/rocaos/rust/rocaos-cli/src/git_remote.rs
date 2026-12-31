//! `git-remote-rocaos`: `gitremote-helpers(7)` for `rocaos://<store_dir>` URLs, with the
//! `fetch` and `push` capabilities. Objects cross as packs and `git cat-file --batch`.

mod helper;

fn main() -> std::process::ExitCode {
    helper::main()
}
