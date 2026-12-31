//! `GET /archive?ref=<ref>|workspace=<ws>[&format=tar|tar.gz][&prefix=<dir/>]`

use rocaos_cli::{
    archive::{self, Format},
    Error, Result,
};

use super::{field, form, http::Response, Daemon};

/// The source is pinned before the response starts; its files are read while it is sent,
/// without the writer lock.
pub fn handle(d: &Daemon, query: &str) -> Result<Response> {
    let fields = form(query)?;
    if let Some((key, _)) =
        fields.iter().find(|(k, _)| !["ref", "workspace", "format", "prefix"].contains(&&**k))
    {
        return Err(Error::usage(format!("unknown parameter {key:?}")));
    }
    let format = field(&fields, "format").map_or(Ok(Format::Tar), Format::parse)?;
    let prefix = archive::check_prefix(field(&fields, "prefix").unwrap_or(""))?;
    let (oid, view) = match (field(&fields, "ref"), field(&fields, "workspace")) {
        (Some(name), None) => {
            let repo = d.repo.lock().map_err(|_| Error::io("writer lock"))?;
            (archive::resolve(&repo, name, None)?, d.view()?)
        }
        (None, Some(id)) => {
            let oid = d.write(|repo| archive::workspace_tree(repo, id, None))?;
            (oid, d.view()?)
        }
        _ => return Err(Error::usage("exactly one of ref and workspace is required")),
    };
    let tree = archive::root_tree(&view.snapshot, oid)?;
    Ok(Response::streamed(
        format.content_type(),
        Box::new(move |out| archive::write(&view.snapshot, tree, &prefix, format, out)),
    ))
}
