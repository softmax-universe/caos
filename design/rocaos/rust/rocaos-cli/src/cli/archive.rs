//! `rocaos archive`: a tarball of a ref, object or workspace, without a checkout.

use std::{
    fs,
    io::{self, BufWriter, Write},
    path::PathBuf,
};

use rocaos_cli::{
    archive::{self, Format},
    repo::Repo,
    Error, Result,
};

use super::{path, Args};

pub fn run(args: &Args) -> Result<()> {
    args.allow(&["--workspace", "--format", "--prefix"])?;
    let workspaces = args.values("--workspace");
    let (dir, name, out) = match workspaces.as_slice() {
        [] => {
            let [dir, name, out] = args.exactly(1)?;
            (dir, Some(name), out)
        }
        [_] => {
            let [dir, out] = args.exactly(1)?;
            (dir, None, out)
        }
        _ => return Err(Error::usage("one --workspace at a time")),
    };
    let format = match args.value::<String>("--format")? {
        Some(name) => Format::parse(&name)?,
        None if out.ends_with(".tar.gz") || out.ends_with(".tgz") => Format::TarGz,
        None => Format::Tar,
    };
    let prefix = archive::check_prefix(&args.value::<String>("--prefix")?.unwrap_or_default())?;

    let repo = Repo::open(path(dir))?;
    let oid = match name {
        Some(name) => archive::resolve(&repo, name, args.algo_flag())?,
        None => archive::workspace_tree(&repo, &workspaces[0], args.algo_flag())?,
    };
    let snapshot = repo.snapshot()?;
    // Other processes need not wait while the archive is written.
    repo.close(false)?;
    let tree = archive::root_tree(&snapshot, oid)?;
    let write = |out: &mut dyn Write| archive::write(&snapshot, tree, &prefix, format, out);
    if out == "-" {
        write(&mut BufWriter::new(io::stdout().lock()))
    } else {
        write_file(out, write)
    }
}

/// Writes next to `out` and renames, so that a failure leaves no half an archive under that
/// name. A pipe or device is written to directly.
fn write_file(out: &str, write: impl Fn(&mut dyn Write) -> Result<()>) -> Result<()> {
    let failed = |e: io::Error| Error::io(format!("{out}: {e}"));
    let special = fs::metadata(out).is_ok_and(|m| !m.is_file());
    let target = if special {
        PathBuf::from(out)
    } else {
        PathBuf::from(format!("{out}.partial-{}", std::process::id()))
    };
    let file = fs::File::create(&target).map_err(failed)?;
    let result = write(&mut BufWriter::new(file))
        .and_then(|()| if special { Ok(()) } else { fs::rename(&target, out).map_err(failed) });
    if result.is_err() && !special {
        let _ = fs::remove_file(&target);
    }
    result
}
