//! `rocaos backup`: hot backup, then scrub and `fsck` of the clone.

use rocaos_cli::{
    repo::{self, Repo},
    Error, Result, EXIT_CORRUPTION,
};

use super::{admin, line, path, Args};

pub fn run(args: &Args) -> Result<()> {
    args.allow(&["--json"])?;
    let [src, dst] = args.exactly(1)?;
    if !repo::is_store(path(src)) {
        return Err(Error::not_found(format!("{src}: not a RoCAOS store")));
    }
    let source = Repo::open(path(src))?;
    let st = source.store().hot_backup(dst)?;
    drop(source);

    let scrub = rocaos::scrub_dir(dst)?;
    if let Some(f) = scrub.findings.first() {
        return Err(Error::new(
            EXIT_CORRUPTION,
            format!(
                "corruption: backup {dst} is damaged ({} at segment {} offset {})",
                f.failure_kind, f.segment_id, f.offset
            ),
        ));
    }
    let clone = Repo::open(path(dst))?;
    let checked = admin::check_closure(&clone, None)?;
    drop(clone);

    if args.has("--json") {
        line(format!(
            "{{\"ok\":true,\"files_linked\":{},\"files_copied\":{},\"bytes_linked\":{},\
             \"bytes_copied\":{},\"refs\":{},\"objects\":{}}}",
            st.files_linked,
            st.files_copied,
            st.bytes_linked,
            st.bytes_copied,
            checked.refs,
            checked.objects
        ))
    } else {
        line(format!(
            "ok: {dst}: {} files linked, {} copied ({} bytes); verified {} refs, {} objects",
            st.files_linked, st.files_copied, st.bytes_copied, checked.refs, checked.objects
        ))
    }
}
