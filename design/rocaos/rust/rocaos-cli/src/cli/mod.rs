//! Argument handling and dispatch.

mod admin;
mod archive;
mod backup;
mod doctor;
mod grep;
mod inspect;
mod migrate;
mod objects;
mod push_udp;
mod remote_admin;
mod replicate;
mod scrub;
mod serve;
mod sync;
mod workspace;

use std::{
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
};

use rocaos_cli::{object::Algo, Error, Result};

const USAGE: &str = "usage: rocaos <command> [options] <store_dir> ...

  init <store> [--grace-epochs N] [--segment-mb M]
  hash-object [-t blob|tree|commit|tag] [-w] <store> <file|->
  cat-file <-t|-s|-p|--raw> <store> <oid>
  refs list <store> [--json]
  refs get <store> <name>
  refs cas <store> <name> <new_oid> [<old_oid>]     old \"\" or zeros: create only
  refs delete <store> <name> [<old_oid>]
  refs head <store> [<branch_ref>]
  gc <store> [--advance-epoch] [--stage1] [--stage2] [--horizon <depth>] [--compact <max_live_ratio>]
  compact <store> [<max_live_ratio>]
  stats <store> [--json]
  fsck <store> [--json]
  scrub <store> [--json]                            online, read-only integrity check
  doctor <store> [--json]                           health and space report, changes nothing
  backup <src_store> <dst_dir> [--json]             point-in-time clone, then verified
  archive <store> <ref_or_oid|--workspace <ws>> <out.tar|out.tar.gz|->
        [--format tar|tar.gz] [--prefix <dir/>]     reproducible tarball, no checkout
  log <store> [<ref_or_oid>] [-n <limit>] [--json] [-- <path>]
  blame <store> <path> [<ref_or_oid>] [-L <start>,<end>] [--porcelain|--json]
  ls-tree <store> <ref_or_oid|--workspace <ws>> [<subpath>] [-r] [--json]
  diff <store> <base|--base-workspace <ws>> <head|--head-workspace <ws>> [--stat] [--json]
        [<path_prefix>]                             unified patch, no checkout
  grep <store> <pattern> [<ref_or_oid>|--workspace <ws>] [-i|--ignore-case]
        [-F|--fixed-strings] [-n|--line-number] [-C|--context <lines>] [-a|--text]
        [--max-count <n>] [<path_prefix>] [--json]  search code, no checkout; a pattern
                                                    starting with - goes after --
  export-pack <store> <out.pack|-> <root_oid>...
  import-pack <store> <in.pack|->
  import-git <git_repo_dir> <store> [--verify] [--json]
  export-git <store> <dest_git_bare_dir> [--verify] [--json]
  sync <push|pull|status> <work_dir> <rocaos:///path|http://h:p|udp://h:p> [--handle <ws>]
       [--checkpoint-ref <ref>] [--lease-file <json>] [--bearer-token-file <path>] [--delete]
  replicate <src> <dst> [--refs <prefix>] [--delete-missing-refs] [--workspaces]
        [--workspace <ws>]... [--poll-ms <N> [--max-cycles <K>]] [--verify]
        [--bearer-token-file <path>] [--json]     src, dst: rocaos:///path or http://h:p
  workspace create <store> <ws>
  workspace put <store> <ws> <path> <mode> <oid>
  workspace rm <store> <ws> <path>
  workspace step-id <store> <ws>
  workspace mount <store> <parent> <prefix> <child>
  workspace unmount <store> <parent> <prefix>
  workspace move-mount <store> <parent> <old_prefix> <new_prefix>
  workspace merge-3way <store> <base> <branch_a> <branch_b> <dst>
  workspace checkpoint <store> <ws> [--ref <name>]
  workspace iblt-encode <store> <ws> <buckets> [<out_file>]
  workspace iblt-reconcile <store> <ws> <sketch_file|-> [--apply]
  workspace push-udp <store> <ws> <udp_addr> --grant <id> --epoch <e> --secret-hex <64hex>
  serve <store> --http <addr:port> [--udp <addr:port> --lease-file <json>]
        [--bearer-token-file <path>] [--backup-root <dir>]
  remote-admin <http://host:port> <stats|metrics|scrub> [--bearer-token-file <path>] [--json]
  remote-admin <http://host:port> backup <name> [--bearer-token-file <path>] [--json]
  remote-admin <http://host:port> gc [--advance-epoch] [--horizon <depth>]
        [--compact <max_live_ratio>] [--bearer-token-file <path>] [--json]

Every command accepts --sha1 / --sha256; ids tell their namespace by length (40 or 64 hex).
Exit codes: 0 ok, 1 not found, 2 usage, 3 corruption, 4 CAS conflict, 5 I/O, 6 missing closure.";

/// Flags that take a value.
const VALUED: [&str; 30] = [
    "-t",
    "--grace-epochs",
    "--segment-mb",
    "--compact",
    "--horizon",
    "--max-live-ratio",
    "--ref",
    "--http",
    "--udp",
    "--lease-file",
    "--bearer-token-file",
    "--grant",
    "--epoch",
    "--secret-hex",
    "--handle",
    "--checkpoint-ref",
    "--backup-root",
    "--refs",
    "--workspace",
    "--poll-ms",
    "--max-cycles",
    "--format",
    "--prefix",
    "-n",
    "--base-workspace",
    "--head-workspace",
    "-C",
    "--context",
    "--max-count",
    "-L",
];

pub struct Args {
    pub positional: Vec<String>,
    flags: Vec<(String, String)>,
    /// How many positional arguments came before `--`, if it was given.
    pub dashes: Option<usize>,
}

impl Args {
    /// `-t` takes a value for `hash-object` and is a switch for `cat-file`.
    fn parse(raw: impl Iterator<Item = String>) -> Result<Args> {
        let mut args = Args { positional: Vec::new(), flags: Vec::new(), dashes: None };
        let mut raw = raw.peekable();
        while let Some(a) = raw.next() {
            if a == "--" {
                args.dashes = Some(args.positional.len());
                args.positional.extend(raw);
                break;
            }
            if a.len() < 2 || !a.starts_with('-') {
                args.positional.push(a);
                continue;
            }
            let cat = args.positional.first().is_some_and(|c| c == "cat-file");
            // `-n` is a switch for `grep` and takes a value for `log`.
            let grep = args.positional.first().is_some_and(|c| c == "grep");
            let switch = (a == "-t" && cat) || (a == "-n" && grep);
            let value = if VALUED.contains(&a.as_str()) && !switch {
                raw.next().ok_or_else(|| Error::usage(format!("{a} needs a value")))?
            } else {
                String::new()
            };
            args.flags.push((a, value));
        }
        Ok(args)
    }

    /// Refuses flags other than `allowed` (and the global namespace flags).
    pub fn allow(&self, allowed: &[&str]) -> Result<()> {
        for (flag, _) in &self.flags {
            if !allowed.contains(&flag.as_str()) && flag != "--sha1" && flag != "--sha256" {
                return Err(Error::usage(format!("unknown option {flag}")));
            }
        }
        Ok(())
    }

    pub fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|(f, _)| f == flag)
    }

    pub fn value<T: std::str::FromStr>(&self, flag: &str) -> Result<Option<T>> {
        self.flags
            .iter()
            .rev()
            .find(|(f, _)| f == flag)
            .map(|(_, v)| {
                v.parse().map_err(|_| Error::usage(format!("invalid value for {flag}: {v:?}")))
            })
            .transpose()
    }

    /// Every value of a repeatable flag.
    pub fn values(&self, flag: &str) -> Vec<String> {
        self.flags.iter().filter(|(f, _)| f == flag).map(|(_, v)| v.clone()).collect()
    }

    /// The namespace chosen by flag, if any.
    pub fn algo_flag(&self) -> Option<Algo> {
        match (self.has("--sha1"), self.has("--sha256")) {
            (true, false) => Some(Algo::Sha1),
            (false, true) => Some(Algo::Sha256),
            _ => None,
        }
    }

    /// The flag's namespace, else SHA-1 (standard Git).
    pub fn algo(&self) -> Algo {
        self.algo_flag().unwrap_or(Algo::Sha1)
    }

    /// Exactly `N` positional arguments after the command words.
    pub fn exactly<const N: usize>(&self, skip: usize) -> Result<[&str; N]> {
        let rest: Vec<&str> = self.positional.iter().skip(skip).map(String::as_str).collect();
        rest.try_into().map_err(|_| Error::usage("wrong number of arguments (see rocaos --help)"))
    }
}

pub fn path(s: &str) -> &Path {
    Path::new(s)
}

pub fn read_input(name: &str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    if name == "-" {
        io::stdin().read_to_end(&mut data)?;
    } else {
        data = std::fs::read(name).map_err(|e| Error::io(format!("{name}: {e}")))?;
    }
    Ok(data)
}

/// The one line of `--bearer-token-file`, if given.
pub fn read_token(args: &Args) -> Result<Option<String>> {
    let token = args
        .value::<String>("--bearer-token-file")?
        .map(std::fs::read_to_string)
        .transpose()?
        .map(|s| s.trim_end_matches(['\r', '\n']).to_string());
    if token.as_ref().is_some_and(|s| s.is_empty() || s.contains(['\r', '\n'])) {
        return Err(Error::usage("token file must hold one nonempty line"));
    }
    Ok(token)
}

pub fn write_output(name: &str, data: &[u8]) -> Result<()> {
    if name == "-" {
        emit(data)
    } else {
        std::fs::write(name, data).map_err(|e| Error::io(format!("{name}: {e}")))
    }
}

pub fn emit(data: &[u8]) -> Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(data)?;
    out.flush()?;
    Ok(())
}

pub fn line(text: impl std::fmt::Display) -> Result<()> {
    emit(format!("{text}\n").as_bytes())
}

pub use rocaos_cli::json::quote as json_string;

fn run(args: &Args) -> Result<()> {
    let command = args.positional.first().map(String::as_str);
    match command {
        Some("init") => admin::init(args),
        Some("gc") => admin::gc(args),
        Some("compact") => admin::compact(args),
        Some("stats") => admin::stats(args),
        Some("fsck") => admin::fsck(args),
        Some("scrub") => scrub::run(args),
        Some("doctor") => doctor::run(args),
        Some("backup") => backup::run(args),
        Some("hash-object") => objects::hash_object(args),
        Some("cat-file") => objects::cat_file(args),
        Some("refs") => objects::refs(args),
        Some("archive") => archive::run(args),
        Some("log") => inspect::log(args),
        Some("blame") => inspect::blame(args),
        Some("ls-tree") => inspect::ls_tree(args),
        Some("diff") => inspect::diff(args),
        Some("grep") => grep::run(args),
        Some("export-pack") => objects::export_pack(args),
        Some("import-pack") => objects::import_pack(args),
        Some("import-git") => migrate::import_git(args),
        Some("export-git") => migrate::export_git(args),
        Some("serve") => serve::run(args),
        Some("remote-admin") => remote_admin::run(args),
        Some("sync") => sync::run(args),
        Some("replicate") => replicate::run(args),
        Some("workspace") if args.positional.get(1).is_some_and(|c| c == "push-udp") => {
            push_udp::run(args)
        }
        Some("workspace") => workspace::run(args),
        _ => Err(Error::usage(USAGE)),
    }
}

pub fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let text = match raw.first().map(String::as_str) {
        Some("--version" | "-V") => Some(concat!("rocaos ", env!("CARGO_PKG_VERSION"))),
        Some("--help" | "-h" | "help") => Some(USAGE),
        _ => None,
    };
    let result = match text {
        Some(text) => line(text),
        None => Args::parse(raw.into_iter()).and_then(|args| run(&args)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // `grep` without a match only has its exit code, as `git grep`.
            if !e.message.is_empty() {
                eprintln!("rocaos: {e}");
            }
            ExitCode::from(e.code)
        }
    }
}
