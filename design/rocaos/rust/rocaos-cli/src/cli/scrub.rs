//! `rocaos scrub`: reads the files only, so it runs next to a writer and never changes them.

use rocaos_cli::{repo, Error, Result, EXIT_CORRUPTION};

use super::{json_string, line, path, Args};

/// `{"ok":..,"segments":..,"ridx":..,"records":..,"cells":..,"findings":[..]}`
pub fn json(report: &rocaos::ScrubReport) -> String {
    format!(
        "{{\"ok\":{},\"segments\":{},\"ridx\":{},\"records\":{},\"cells\":{},\"findings\":[{}]}}",
        report.is_clean(),
        report.segments_checked,
        report.ridx_checked,
        report.records_verified,
        report.cells_verified,
        findings(report)
    )
}

/// The elements of the `findings` array.
pub fn findings(report: &rocaos::ScrubReport) -> String {
    let each = report.findings.iter().map(|f| {
        format!(
            "{{\"seg_id\":{},\"offset\":{},\"oid_hex\":{},\"failure_kind\":{}}}",
            f.segment_id,
            f.offset,
            f.oid_hex.as_deref().map_or("null".into(), json_string),
            json_string(&f.failure_kind)
        )
    });
    each.collect::<Vec<_>>().join(",")
}

pub fn run(args: &Args) -> Result<()> {
    args.allow(&["--json"])?;
    let [dir] = args.exactly(1)?;
    if !repo::is_store(path(dir)) {
        return Err(Error::not_found(format!("{dir}: not a RoCAOS store")));
    }
    let report = rocaos::scrub_dir(dir)?;
    if args.has("--json") {
        line(json(&report))?;
    } else {
        for f in &report.findings {
            line(format!(
                "damaged: segment {} offset {} {} {}",
                f.segment_id,
                f.offset,
                f.failure_kind,
                f.oid_hex.as_deref().unwrap_or("-")
            ))?;
        }
        line(format!(
            "{}: {} segments, {} indexes, {} records, {} cells",
            if report.is_clean() { "ok" } else { "corrupt" },
            report.segments_checked,
            report.ridx_checked,
            report.records_verified,
            report.cells_verified
        ))?;
    }
    if report.is_clean() {
        Ok(())
    } else {
        Err(Error::new(
            EXIT_CORRUPTION,
            format!("corruption: {} damaged location(s)", report.findings.len()),
        ))
    }
}
