//! `init`, `gc`, `stats` and `fsck`.

use std::{fs, os::unix::fs::MetadataExt, path::Path};

use rocaos_cli::{
    object::{Algo, Oid},
    repo::{self, Config, Repo},
    Error, Result, EXIT_CORRUPTION,
};

use super::{line, path, Args};

pub fn init(args: &Args) -> Result<()> {
    args.allow(&["--grace-epochs", "--segment-mb"])?;
    let [dir] = args.exactly(1)?;
    let defaults = Config::default();
    let config = Config {
        grace_epochs: args.value("--grace-epochs")?.unwrap_or(defaults.grace_epochs),
        segment_mb: args.value("--segment-mb")?.unwrap_or(defaults.segment_mb),
    };
    if config.grace_epochs == 0 || config.segment_mb > 1 << 20 {
        return Err(Error::usage("--grace-epochs must be >= 1 and --segment-mb <= 1048576"));
    }
    Repo::init(path(dir), config)?.close(true)?;
    line(format!("Initialized RoCAOS store at {dir}"))
}

pub fn gc(args: &Args) -> Result<()> {
    args.allow(&["--advance-epoch", "--stage1", "--stage2", "--compact", "--horizon"])?;
    let [dir] = args.exactly(1)?;
    let ratio: Option<f64> = args.value("--compact")?;
    if ratio.is_some_and(|r| !(0.0..=1.0).contains(&r)) {
        return Err(Error::usage("--compact takes a ratio between 0 and 1"));
    }
    // Without a selection both stages run.
    let all = !["--advance-epoch", "--stage1", "--stage2", "--compact"].iter().any(|f| args.has(f));
    let horizon: Option<u32> = args.value("--horizon")?;
    let mut repo = Repo::open(path(dir))?;
    if let Some(depth) = horizon {
        repo.store().set_commit_horizon(depth)?;
        line(match depth {
            0 => "horizon: unlimited".to_string(),
            _ => format!("horizon: {depth} parent commits"),
        })?;
    }
    if args.has("--advance-epoch") {
        repo.store().advance_epoch()?;
        line("advanced epoch")?;
    }
    if all || args.has("--stage1") {
        line(format!("stage1: tombstoned {}", repo.store().gc_stage1()?))?;
    }
    if all || args.has("--stage2") {
        line(format!("stage2: reclaimed {}", repo.store().gc_stage2()?))?;
    }
    if let Some(ratio) = ratio {
        let st = repo.store().compact_segments(ratio)?;
        line(format!(
            "compact: {} of {} segments, {} records moved, {} bytes reclaimed",
            st.segments_compacted,
            st.segments_evaluated,
            st.records_evacuated,
            st.bytes_reclaimed_on_disk
        ))?;
    }
    repo.flush()?;
    repo.close(true)
}

pub fn compact(args: &Args) -> Result<()> {
    args.allow(&["--max-live-ratio"])?;
    let rest: Vec<&str> = args.positional.iter().skip(1).map(String::as_str).collect();
    let (dir, ratio) = match rest.as_slice() {
        [dir] => (*dir, args.value::<f64>("--max-live-ratio")?.unwrap_or(0.5)),
        [dir, raw] if args.value::<f64>("--max-live-ratio")?.is_none() => (
            *dir,
            raw.parse::<f64>()
                .map_err(|_| Error::usage(format!("invalid max_live_ratio: {raw:?}")))?,
        ),
        _ => return Err(Error::usage("usage: rocaos compact <store> [<max_live_ratio>]")),
    };
    if !(0.0..=1.0).contains(&ratio) {
        return Err(Error::usage("max_live_ratio must be between 0 and 1"));
    }
    let mut repo = Repo::open(path(dir))?;
    let st = repo.store().compact_segments(ratio)?;
    line(format!(
        "compact: {} of {} segments, {} records moved, {} bytes reclaimed",
        st.segments_compacted,
        st.segments_evaluated,
        st.records_evacuated,
        st.bytes_reclaimed_on_disk
    ))?;
    repo.flush()?;
    repo.close(true)
}

#[derive(Default)]
struct Usage {
    segments: u64,
    physical: u64,
    apparent: u64,
    inodes: u64,
}

fn measure(dir: &Path, usage: &mut Usage) -> Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    usage.inodes += 1;
    usage.physical += meta.blocks() * 512;
    if meta.is_dir() {
        for entry in fs::read_dir(dir)? {
            measure(&entry?.path(), usage)?;
        }
        return Ok(());
    }
    usage.apparent += meta.len();
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    if name.starts_with("pack_delta.") && name.ends_with(".slab") {
        usage.segments += 1;
    }
    Ok(())
}

pub fn stats(args: &Args) -> Result<()> {
    args.allow(&["--json"])?;
    let [dir] = args.exactly(1)?;
    let repo = Repo::open(path(dir))?;
    let info = repo.store().recovery_info()?;
    let refs = |algo| repo.refs(algo).map(|r| r.len());
    let (sha1_refs, sha256_refs) = (refs(Algo::Sha1)?, refs(Algo::Sha256)?);
    let mut usage = Usage::default();
    measure(repo.dir(), &mut usage)?;
    let fields = [
        ("segments", usage.segments.to_string()),
        ("physical_bytes", usage.physical.to_string()),
        ("apparent_bytes", usage.apparent.to_string()),
        ("inodes", usage.inodes.to_string()),
        ("index_snapshot", repo.dir().join("index.snap").exists().to_string()),
        ("commit_horizon", repo.store().commit_horizon()?.0.to_string()),
        ("sha1_refs", sha1_refs.to_string()),
        ("sha256_refs", sha256_refs.to_string()),
        ("had_truncation", info.had_truncation.to_string()),
        ("used_index_snapshot", info.used_index_snapshot.to_string()),
        ("snapshot_fallback_used", info.snapshot_fallback_used.to_string()),
        ("active_segment_id", info.active_segment_id.to_string()),
        ("active_segment_count", info.active_segment_count.to_string()),
        ("wal_records_replayed", info.wal_records_replayed.to_string()),
    ];
    if args.has("--json") {
        let body: Vec<String> = fields.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
        line(format!("{{{}}}", body.join(",")))
    } else {
        fields.iter().try_for_each(|(k, v)| line(format!("{k}: {v}")))
    }
}

/// Reads and re-hashes the closure of every ref (of one namespace with `--sha1`/`--sha256`).
pub fn fsck(args: &Args) -> Result<()> {
    args.allow(&["--json"])?;
    let [dir] = args.exactly(1)?;
    let repo = Repo::open(path(dir))?;
    let (mut refs, mut objects, mut shallow) = (0, 0u64, 0);
    for algo in Algo::ALL {
        if args.algo_flag().is_some_and(|a| a != algo) {
            continue;
        }
        let named = repo.refs(algo)?;
        refs += named.len();
        let roots: Vec<Oid> = named.into_iter().map(|(_, oid)| oid).collect();
        shallow += repo::walk(&repo, &roots, |_| Ok(false), |_, _, _| {
            objects += 1;
            Ok(())
        })
        // A ref whose closure cannot be read is damage, whatever the cause.
        .map_err(|e| Error::new(EXIT_CORRUPTION, format!("fsck failed: {e}")))?
        .len();
    }
    if args.has("--json") {
        line(format!(
            "{{\"ok\":true,\"refs\":{refs},\"objects\":{objects},\"shallow\":{shallow}}}"
        ))
    } else if shallow > 0 {
        line(format!("ok: {refs} refs, {objects} objects, {shallow} shallow boundary commits"))
    } else {
        line(format!("ok: {refs} refs, {objects} objects"))
    }
}
