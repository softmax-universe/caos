//! `workspace` subcommands: `LtHash1024` workspaces, COW mounts, merge, checkpoint, IBLT sync.

use rocaos::{RocaosError, Sha1Oid, Sha256Oid};
use rocaos_cli::{
    object::{Algo, Oid},
    repo::Repo,
    Error, Result,
};

use super::{line, path, read_input, write_output, Args};

const COMMANDS: [(&str, usize); 11] = [
    ("create", 2),
    ("put", 5),
    ("rm", 3),
    ("step-id", 2),
    ("mount", 4),
    ("unmount", 3),
    ("move-mount", 4),
    ("merge-3way", 5),
    ("checkpoint", 2),
    ("iblt-encode", 3),
    ("iblt-reconcile", 3),
];

pub fn run(args: &Args) -> Result<()> {
    let sub = args.positional.get(1).map(String::as_str).unwrap_or_default();
    let p: Vec<&str> = args.positional.iter().skip(2).map(String::as_str).collect();
    let fits = COMMANDS.iter().any(|&(name, n)| {
        name == sub && (p.len() == n || (name == "iblt-encode" && p.len() == n + 1))
    });
    if !fits {
        return Err(Error::usage("usage: rocaos workspace <command> <store> ... (see --help)"));
    }
    match sub {
        "checkpoint" => args.allow(&["--ref"])?,
        "iblt-reconcile" => args.allow(&["--apply"])?,
        _ => args.allow(&[])?,
    }
    let mut repo = Repo::open(path(p[0]))?;
    let store = repo.store();
    match sub {
        "create" => match args.algo() {
            Algo::Sha1 => store.create_workspace::<Sha1Oid>(p[1])?,
            Algo::Sha256 => store.create_workspace::<Sha256Oid>(p[1])?,
        },
        "put" => match Oid::parse(p[4])? {
            Oid::Sha1(id) => store.workspace_put_leaf(p[1], p[2], p[3], &id)?,
            Oid::Sha256(id) => store.workspace_put_leaf(p[1], p[2], p[3], &id)?,
        },
        "rm" => store.workspace_delete_leaf(p[1], p[2])?,
        "step-id" => line(store.workspace_step_id(p[1])?)?,
        "mount" => store.workspace_mount(p[1], p[2], p[3])?,
        "unmount" => store.workspace_unmount(p[1], p[2])?,
        "move-mount" => store.workspace_move_mount(p[1], p[2], p[3])?,
        "merge-3way" => line(store.workspace_merge_3way(p[1], p[2], p[3], p[4])?)?,
        "checkpoint" => {
            let sha256 = || store.workspace_checkpoint_tree::<Sha256Oid>(p[1]).map(Oid::Sha256);
            let sha1 = || store.workspace_checkpoint_tree::<Sha1Oid>(p[1]).map(Oid::Sha1);
            // Without a flag, the engine refuses the namespace the workspace is not in.
            let root = match args.algo_flag() {
                Some(Algo::Sha1) => sha1()?,
                Some(Algo::Sha256) => sha256()?,
                None => match sha1() {
                    Err(RocaosError::InvalidArgument(_)) => sha256()?,
                    other => other?,
                },
            };
            if let Some(name) = args.value::<String>("--ref")? {
                repo.set_ref(&name, root, None)?;
            }
            line(root)?;
        }
        "iblt-encode" => {
            let buckets = p[2].parse().ok().filter(|b| (1..=1 << 20).contains(b));
            let buckets =
                buckets.ok_or_else(|| Error::usage("buckets must be between 1 and 1048576"))?;
            let sketch = store.workspace_iblt_encode(p[1], buckets)?;
            write_output(p.get(3).copied().unwrap_or("-"), &sketch)?;
        }
        _ => {
            let sketch = read_input(p[2])?;
            let apply = args.has("--apply");
            let got = store.workspace_iblt_reconcile(p[1], &sketch, apply).map_err(|e| match e {
                RocaosError::CasConflict => Error::new(
                    rocaos_cli::EXIT_CONFLICT,
                    "sketch does not peel: encode it with more buckets",
                ),
                e => e.into(),
            })?;
            line(format!(
                "added {} removed {}{}",
                got.added_count,
                got.removed_count,
                if apply { " (applied)" } else { "" }
            ))?;
        }
    }
    match sub {
        "create" => repo.register_workspaces([p[1]])?,
        "merge-3way" => repo.register_workspaces([p[4]])?,
        _ => {}
    }
    repo.close(false)
}
