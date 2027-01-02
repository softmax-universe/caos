//! `rocaos doctor`: health and space use of a store, without changing it.
//!
//! The report is `Reader::doctor`, computed from a snapshot reader: nothing is copied or written
//! and no lock is held while the store is examined, so a writer goes on. The CLI opens its reader
//! from the directory alone, also while another process holds `rocaos.lock`; `rocaos serve` takes
//! one from its own store. See `docs/FAST_PACK_PUSH_AND_DOCTOR.md`.

use std::path::Path;

use rocaos::{Reader, ScrubFinding};

use crate::{json::quote, repo::is_store, Error, Result};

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

/// What GC and compaction (`compact 0.5`) would do now, computed without running them.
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
    /// Uncommitted trailing bytes: a torn tail, or a writer that is appending just now.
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

fn findings(found: Vec<ScrubFinding>) -> Vec<(u32, u64, String)> {
    found.into_iter().map(|f| (f.segment_id, f.offset, f.failure_kind)).collect()
}

/// The report of `reader`'s snapshot. `full_scrub` also verifies every committed byte; without
/// it the scrub counts stay zero.
pub fn examine(reader: &Reader, full_scrub: bool) -> Result<Report> {
    let found = reader.doctor(full_scrub)?;
    let mut report = Report {
        objects: Objects {
            live: found.live_objects,
            tombstoned: found.tombstoned_objects,
            reclaimed: found.reclaimed_objects,
            cold_tier: found.cold_tier_objects,
        },
        segments: found
            .segments
            .iter()
            .map(|s| Segment {
                id: s.id,
                bytes: s.bytes,
                live_bytes: s.live_bytes,
                tombstoned_bytes: s.tombstoned_bytes,
                dead_bytes: s.dead_bytes,
                cold: s.cold,
            })
            .collect(),
        wal: Wal {
            segments: found.wal_segments,
            bytes: found.wal_bytes,
            tail_frames: u32::try_from(found.wal_tail_frames).unwrap_or(u32::MAX),
            index_snapshot: found.index_snapshot,
            torn_tail: reader.torn_tail(),
        },
        cells: Cells {
            bytes: found.cells_bytes,
            allocated_bytes: found.cells_allocated_bytes,
            reclaimable_bytes: found.cells_reclaimable_bytes,
        },
        commit_horizon: u32::try_from(found.commit_horizon).unwrap_or(u32::MAX),
        shallow: found.shallow,
        gc: GcPreview {
            would_tombstone: u32::try_from(found.would_tombstone).unwrap_or(u32::MAX),
            would_reclaim: u32::try_from(found.tombstoned_unreachable).unwrap_or(u32::MAX),
            segments_compactable: u32::try_from(found.segments_compactable).unwrap_or(u32::MAX),
            reclaimable_bytes: i64::try_from(found.reclaimable_bytes).unwrap_or(i64::MAX),
        },
        scrub: Scrub::default(),
        errors: found.errors,
    };
    if let Some(scrub) = found.scrub {
        report.scrub = Scrub {
            segments_checked: scrub.segments_checked,
            records_verified: scrub.records_verified,
            cells_verified: scrub.cells_verified,
            findings: findings(scrub.findings),
        };
    }
    Ok(report)
}

/// The full report of a store directory, whether or not another process is writing it.
pub fn diagnose(dir: &Path) -> Result<Report> {
    if !is_store(dir) {
        return Err(Error::not_found(format!("not a RoCAOS store: {}", dir.display())));
    }
    match Reader::open_dir(dir) {
        Ok(reader) => examine(&reader, true),
        // A store too damaged to be indexed: report what the scrub of its files finds.
        Err(e) => {
            let mut report = Report { errors: vec![format!("open: {e}")], ..Report::default() };
            match rocaos::scrub_dir(dir) {
                Ok(scrub) => {
                    report.scrub = Scrub {
                        segments_checked: scrub.segments_checked,
                        records_verified: scrub.records_verified,
                        cells_verified: scrub.cells_verified,
                        findings: findings(scrub.findings),
                    }
                }
                Err(e) => report.errors.push(format!("scrub: {e}")),
            }
            Ok(report)
        }
    }
}
