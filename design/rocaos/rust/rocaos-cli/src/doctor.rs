//! `rocaos doctor`: health and space use of a store, without changing it.
//!
//! Opening a store recovers it and a GC preview has to run GC, so both happen on a private
//! scratch copy of the directory (under `TMPDIR`, mode `0700`, removed afterwards). The store
//! itself is only read. See `docs/FAST_PACK_PUSH_AND_DOCTOR.md`.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use rocaos::{HeadStatus, Sha1Oid, Sha256Oid, Store};

use crate::{
    json::quote,
    repo::{is_store, Repo},
    Error, Result, EXIT_LOCKED,
};

/// The live ratio of the compaction preview, the default of `rocaos compact`.
pub const COMPACT_RATIO: f64 = 0.5;
const CLI_LOCK: &str = "rocaos-cli.lock";
const ENGINE_LOCK: &str = "rocaos.lock";
/// `RPK1` framing: header and trailing tag.
const HEADER: usize = 77;
const TAG: u64 = 16;

/// A private copy of a store directory, removed on drop.
pub struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Scratch {
    /// Copies the store's files, keeping holes. The caller keeps writers out meanwhile.
    pub fn copy(store: &Path) -> Result<Scratch> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "rocaos-doctor-{}-{}-{nanos}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let scratch = Scratch(dir);
        for entry in fs::read_dir(store)? {
            let entry = entry?;
            let name = entry.file_name();
            if !entry.path().is_file() || name == CLI_LOCK || name == ENGINE_LOCK {
                continue;
            }
            copy_sparse(&entry.path(), &scratch.0.join(name))
                .map_err(|e| Error::io(format!("scratch copy in {}: {e}", scratch.0.display())))?;
        }
        Ok(scratch)
    }
}

fn copy_sparse(from: &Path, to: &Path) -> io::Result<()> {
    let mut input = File::open(from)?;
    let mut out = File::options().write(true).create_new(true).open(to)?;
    let mut buffer = vec![0; 64 << 10];
    let mut length = 0;
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if buffer[..n].iter().all(|&b| b == 0) {
            out.seek(SeekFrom::Current(n as i64))?;
        } else {
            out.write_all(&buffer[..n])?;
        }
        length += n as u64;
    }
    out.set_len(length)
}

/// Bytes of one pack segment by what they hold.
#[derive(Clone, Copy, Debug, Default)]
pub struct Segment {
    pub id: u32,
    pub bytes: u64,
    pub live_bytes: u64,
    pub tombstoned_bytes: u64,
    /// Records of reclaimed objects and superseded copies.
    pub dead_bytes: u64,
    /// Whether it has a `.ridx` file, the cold tier.
    pub cold: bool,
}

impl Segment {
    pub fn utilization(&self) -> f64 {
        ratio(self.live_bytes, self.bytes)
    }
}

/// Objects that have a pack record.
#[derive(Clone, Copy, Debug, Default)]
pub struct Objects {
    pub live: u64,
    pub tombstoned: u64,
    pub reclaimed: u64,
    /// Live or tombstoned ones whose record is in a segment with a `.ridx` file.
    pub cold_tier: u64,
}

/// What GC and compaction would do now (`gc`, then `compact 0.5`), tried on the copy.
#[derive(Clone, Copy, Debug, Default)]
pub struct GcPreview {
    pub would_tombstone: u32,
    pub would_reclaim: u32,
    pub segments_compactable: u32,
    pub reclaimable_bytes: i64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Wal {
    pub segments: u64,
    pub bytes: u64,
    /// Frames an open replays after `index.snap` (all of them without one).
    pub tail_frames: u32,
    pub index_snapshot: bool,
    /// The log ends in an uncommitted record, which the next open cuts off.
    pub torn_tail: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Cells {
    pub bytes: u64,
    pub allocated_bytes: u64,
    /// Freed by the next index snapshot.
    pub reclaimable_bytes: u64,
}

impl Cells {
    pub fn utilization(&self) -> f64 {
        ratio(self.bytes.saturating_sub(self.reclaimable_bytes), self.bytes)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Scrub {
    pub segments_checked: u64,
    pub records_verified: u64,
    pub cells_verified: u64,
    /// `(segment, offset, failure kind)`.
    pub findings: Vec<(u32, u64, String)>,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub objects: Objects,
    pub segments: Vec<Segment>,
    pub wal: Wal,
    pub cells: Cells,
    /// `0` is unlimited.
    pub commit_horizon: u32,
    pub shallow: bool,
    pub gc: GcPreview,
    pub scrub: Scrub,
    /// Why part of the report is missing.
    pub errors: Vec<String>,
}

fn ratio(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        1.0
    } else {
        part as f64 / whole as f64
    }
}

impl Report {
    pub fn healthy(&self) -> bool {
        self.scrub.findings.is_empty() && self.errors.is_empty()
    }

    /// Record bytes no live or tombstoned object needs.
    pub fn dead_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.dead_bytes).sum()
    }

    pub fn segment_utilization(&self) -> f64 {
        let sum = |f: fn(&Segment) -> u64| self.segments.iter().map(f).sum();
        ratio(sum(|s| s.live_bytes), sum(|s| s.bytes))
    }

    pub fn json(&self) -> String {
        let list = |items: Vec<String>| format!("[{}]", items.join(","));
        let segments = self.segments.iter().map(|s| {
            format!(
                "{{\"id\":{},\"bytes\":{},\"live_bytes\":{},\"tombstoned_bytes\":{},\
                 \"dead_bytes\":{},\"utilization\":{:.4},\"cold\":{}}}",
                s.id,
                s.bytes,
                s.live_bytes,
                s.tombstoned_bytes,
                s.dead_bytes,
                s.utilization(),
                s.cold
            )
        });
        let findings = self.scrub.findings.iter().map(|(segment, offset, kind)| {
            format!(
                "{{\"segment_id\":{segment},\"offset\":{offset},\"failure_kind\":{}}}",
                quote(kind)
            )
        });
        let (o, w, c, g, s) = (&self.objects, &self.wal, &self.cells, &self.gc, &self.scrub);
        format!(
            "{{\"ok\":{},\"objects\":{{\"live\":{},\"tombstoned\":{},\"reclaimed\":{},\
             \"cold_tier\":{}}},\"segment_utilization\":{:.4},\"dead_bytes\":{},\
             \"segments\":{},\"wal\":{{\"segments\":{},\"bytes\":{},\"tail_frames\":{},\
             \"index_snapshot\":{},\"torn_tail\":{}}},\"cells\":{{\"bytes\":{},\
             \"allocated_bytes\":{},\"reclaimable_bytes\":{},\"utilization\":{:.4}}},\
             \"commit_horizon\":{},\"shallow\":{},\"gc_preview\":{{\"would_tombstone\":{},\
             \"would_reclaim\":{},\"segments_compactable\":{},\"reclaimable_bytes\":{}}},\
             \"scrub\":{{\"ok\":{},\"segments_checked\":{},\"records_verified\":{},\
             \"cells_verified\":{},\"findings\":{}}},\"errors\":{}}}",
            self.healthy(),
            o.live,
            o.tombstoned,
            o.reclaimed,
            o.cold_tier,
            self.segment_utilization(),
            self.dead_bytes(),
            list(segments.collect()),
            w.segments,
            w.bytes,
            w.tail_frames,
            w.index_snapshot,
            w.torn_tail,
            c.bytes,
            c.allocated_bytes,
            c.reclaimable_bytes,
            c.utilization(),
            self.commit_horizon,
            self.shallow,
            g.would_tombstone,
            g.would_reclaim,
            g.segments_compactable,
            g.reclaimable_bytes,
            s.findings.is_empty(),
            s.segments_checked,
            s.records_verified,
            s.cells_verified,
            list(findings.collect()),
            list(self.errors.iter().map(|e| quote(e)).collect()),
        )
    }

    pub fn text(&self) -> String {
        let (o, w, c, g, s) = (&self.objects, &self.wal, &self.cells, &self.gc, &self.scrub);
        let mut out = format!(
            "status: {}\n\
             objects: {} live, {} tombstoned, {} reclaimed, {} in the cold tier\n\
             segments: {} ({:.1}% live, {} dead bytes)\n",
            if self.healthy() { "ok" } else { "DAMAGED" },
            o.live,
            o.tombstoned,
            o.reclaimed,
            o.cold_tier,
            self.segments.len(),
            100.0 * self.segment_utilization(),
            self.dead_bytes()
        );
        for seg in &self.segments {
            out += &format!(
                "  segment {}: {} bytes, {:.1}% live{}\n",
                seg.id,
                seg.bytes,
                100.0 * seg.utilization(),
                if seg.cold { ", cold" } else { "" }
            );
        }
        out += &format!(
            "wal: {} segments, {} bytes, {} frames to replay{}{}\n\
             cells.slab: {} bytes, {:.1}% used, {} reclaimable\n\
             commit horizon: {}{}\n\
             gc dry run: would tombstone {}, reclaim {}, compact {} segments freeing {} bytes\n\
             scrub: {} records, {} cells, {} findings\n",
            w.segments,
            w.bytes,
            w.tail_frames,
            if w.index_snapshot { " after index.snap" } else { " (no index.snap)" },
            if w.torn_tail { ", torn tail" } else { "" },
            c.bytes,
            100.0 * c.utilization(),
            c.reclaimable_bytes,
            match self.commit_horizon {
                0 => "unlimited".to_string(),
                n => n.to_string(),
            },
            if self.shallow { " (history may be shallow)" } else { "" },
            g.would_tombstone,
            g.would_reclaim,
            g.segments_compactable,
            g.reclaimable_bytes,
            s.records_verified,
            s.cells_verified,
            s.findings.len()
        );
        for (segment, offset, kind) in &s.findings {
            out += &format!("  {kind} at segment {segment} offset {offset}\n");
        }
        for error in &self.errors {
            out += &format!("error: {error}\n");
        }
        out
    }
}

/// One `RPK1` record of a Git object.
#[derive(Clone, Copy)]
struct Record {
    segment: usize,
    bytes: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Id {
    Sha1([u8; 20]),
    Sha256([u8; 32]),
}

/// Reads the record headers of one segment. Bytes that are no whole record are left unlisted;
/// the scrub judges them.
fn records(path: &Path, segment: usize, latest: &mut HashMap<Id, Record>) -> Result<u64> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut at = 0;
    let mut header = [0; HEADER];
    let mut listed = 0;
    while at + HEADER as u64 + TAG <= length {
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut header)?;
        let payload = u32::from_be_bytes(header[9..13].try_into().expect("four bytes"));
        let bytes = HEADER as u64 + u64::from(payload) + TAG;
        if &header[..4] != b"RPK1" || at + bytes > length {
            break;
        }
        let oid = &header[13..45];
        // Without the zlib and delta flags: 4..6 are the SHA-1 namespace, 1 is a handle's delta.
        let id = match header[4] & 0x9f {
            0 | 2 | 3 => Some(Id::Sha256(oid.try_into().expect("32 bytes"))),
            4..=6 => Some(Id::Sha1(oid[..20].try_into().expect("20 bytes"))),
            _ => None,
        };
        if let Some(id) = id {
            latest.insert(id, Record { segment, bytes });
            listed += bytes;
        }
        at += bytes;
    }
    // Other record kinds are not Git objects: count them as in use.
    Ok(at - listed)
}

fn peek(store: &Store, id: &Id) -> Result<HeadStatus> {
    Ok(match id {
        Id::Sha1(b) => store.peek(&Sha1Oid(*b))?,
        Id::Sha256(b) => store.peek(&Sha256Oid(*b))?,
    })
}

fn numbered(name: &str, prefix: &str, suffix: &str) -> Option<u32> {
    name.strip_prefix(prefix)?.strip_suffix(suffix)?.parse().ok()
}

/// Reports on a scratch copy, which this consumes: recovery and the GC preview change it.
pub fn examine(copy: Scratch) -> Result<Report> {
    let dir = copy.0.clone();
    let mut report = Report::default();
    match rocaos::scrub_dir(&dir) {
        Ok(scrub) => {
            report.scrub = Scrub {
                segments_checked: scrub.segments_checked,
                records_verified: scrub.records_verified,
                cells_verified: scrub.cells_verified,
                findings: scrub
                    .findings
                    .into_iter()
                    .map(|f| (f.segment_id, f.offset, f.failure_kind))
                    .collect(),
            }
        }
        Err(e) => report.errors.push(format!("scrub: {e}")),
    }

    // The files as the store has them, before recovery touches the copy.
    let mut names = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        names.push((entry.file_name().to_string_lossy().into_owned(), entry.metadata()?));
    }
    let mut ids: Vec<u32> =
        names.iter().filter_map(|(n, _)| numbered(n, "pack_delta.", ".slab")).collect();
    ids.sort_unstable();
    let mut latest = HashMap::new();
    let mut other = Vec::new();
    for (index, &id) in ids.iter().enumerate() {
        let path = dir.join(format!("pack_delta.{id:06}.slab"));
        other.push(records(&path, index, &mut latest)?);
        report.segments.push(Segment {
            id,
            bytes: fs::metadata(&path)?.len(),
            cold: dir.join(format!("pack_delta_{id:06}.ridx")).is_file(),
            ..Segment::default()
        });
    }
    for (name, meta) in &names {
        if name.starts_with("handles.") && name.ends_with(".wal") {
            report.wal.segments += 1;
            report.wal.bytes += meta.len();
        } else if name == "index.snap" {
            report.wal.index_snapshot = true;
        } else if name == "cells.slab" {
            report.cells.bytes = meta.len();
            report.cells.allocated_bytes = meta.blocks() * 512;
        }
    }

    if let Err(e) = inspect_open(&dir, &mut report, &latest, &other) {
        report.errors.push(e.to_string());
    }
    Ok(report)
}

/// What only the opened store can tell.
fn inspect_open(
    dir: &Path,
    report: &mut Report,
    latest: &HashMap<Id, Record>,
    other: &[u64],
) -> Result<()> {
    let repo = Repo::open(dir)?;
    let store = repo.store();
    let info = store.recovery_info()?;
    report.wal.tail_frames = info.wal_records_replayed;
    report.wal.torn_tail = info.had_truncation;
    (report.commit_horizon, report.shallow) = store.commit_horizon()?;

    for (segment, &bytes) in report.segments.iter_mut().zip(other) {
        segment.live_bytes = bytes;
    }
    for (id, record) in latest {
        let status = peek(store, id)?;
        let segment = &mut report.segments[record.segment];
        match status {
            HeadStatus::Live => {
                report.objects.live += 1;
                segment.live_bytes += record.bytes;
            }
            HeadStatus::Tombstoned => {
                report.objects.tombstoned += 1;
                segment.tombstoned_bytes += record.bytes;
            }
            HeadStatus::Missing => report.objects.reclaimed += 1,
        }
        if segment.cold && status != HeadStatus::Missing {
            report.objects.cold_tier += 1;
        }
    }
    for segment in &mut report.segments {
        segment.dead_bytes =
            segment.bytes.saturating_sub(segment.live_bytes + segment.tombstoned_bytes);
    }

    // An index snapshot is what gives dead cells back.
    let cells = || fs::metadata(dir.join("cells.slab")).map(|m| (m.len(), m.blocks() * 512));
    let before = cells()?;
    store.write_snapshot()?;
    let after = cells()?;
    report.cells.reclaimable_bytes =
        before.0.saturating_sub(after.0).max(before.1.saturating_sub(after.1));

    report.gc.would_tombstone = store.gc_stage1()?;
    report.gc.would_reclaim = store.gc_stage2()?;
    let compaction = store.compact_segments(COMPACT_RATIO)?;
    report.gc.segments_compactable = compaction.segments_compacted;
    report.gc.reclaimable_bytes = compaction.bytes_reclaimed_on_disk;
    Ok(())
}

/// Opens an existing lock file, if there is one: nothing is created.
fn existing(path: PathBuf) -> Result<Option<File>> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The report of a store directory no server holds. CLI writers wait while it is copied.
pub fn diagnose(dir: &Path) -> Result<Report> {
    if !is_store(dir) {
        return Err(Error::not_found(format!("not a RoCAOS store: {}", dir.display())));
    }
    let copy = {
        let cli = existing(dir.join(CLI_LOCK))?;
        if let Some(lock) = &cli {
            lock.lock_shared()?;
        }
        let engine = existing(dir.join(ENGINE_LOCK))?;
        if engine.as_ref().is_some_and(|lock| lock.try_lock_shared().is_err()) {
            return Err(Error::new(
                EXIT_LOCKED,
                "store locked: a server holds it; ask it with GET /admin/doctor",
            ));
        }
        Scratch::copy(dir)?
    };
    examine(copy)
}
