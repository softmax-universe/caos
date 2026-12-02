use crate::v3::Error;
use std::collections::HashSet;
use std::fmt;

use super::apply::{apply, is_session_commit, Transition};
use super::canonical::parse_canonical;
use super::events::Event;
use super::kinds::Kind;
use super::oid::{empty_tree, g3, Oid};
use super::paths;
use super::records::*;
use super::tree::{diff, Change, DryRunStore, Mode, ObjectStore, TreeBuilder};
use super::view::Session;

type Payloads = Vec<(String, Vec<u8>)>;
type FileChanges = Vec<(String, Option<(Mode, Vec<u8>)>)>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Malformed {
    pub commit: Oid,
    pub reason: String,
}

impl fmt::Display for Malformed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "malformed session commit {}: {}",
            self.commit, self.reason
        )
    }
}

impl std::error::Error for Malformed {}

impl From<Malformed> for String {
    fn from(malformed: Malformed) -> String {
        malformed.to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Validated {
    pub parent: Oid,
    pub kind: Kind,
}

pub fn validate_commit(store: &dyn ObjectStore, commit: &Oid) -> Result<Validated, Malformed> {
    validate_commit_inner(store, commit).map_err(|reason| Malformed {
        commit: commit.clone(),
        reason: reason.to_string(),
    })
}

pub fn validate_spine(
    store: &dyn ObjectStore,
    head: &Oid,
    known_valid: &mut HashSet<Oid>,
) -> Result<Vec<Oid>, Malformed> {
    let mut current = head.clone();
    let mut validated = Vec::new();
    loop {
        if known_valid.contains(&current) {
            break;
        }
        if current == g3() {
            break;
        }
        let result = validate_commit(store, &current)?;
        validated.push(current.clone());
        if result.kind == Kind::SessionRoot {
            break;
        }
        current = result.parent;
    }
    // A valid transition does not certify its ancestors. Publish the cache
    // entries only once the walk reaches a previously validated boundary.
    known_valid.extend(validated.iter().cloned());
    Ok(validated)
}

fn validate_commit_inner(store: &dyn ObjectStore, commit: &Oid) -> Result<Validated, Error> {
    let info = store.read_commit(commit).map_err(Error::from)?;
    if !info.extra_headers.is_empty() {
        return Err("session commits must not have extra headers".into());
    }
    // The first parent is the spine. A root may instead parent the commit its
    // content came from, and a fork may carry the commit it merged in as a
    // second parent (`apply::mint_with_parents`); both exist so that git can find
    // the base when that repository's newer commit is merged in later.
    let Some(parent) = info.parents.first().cloned() else {
        return Err("a parent is required".into());
    };
    let merged = &info.parents[1..];
    let kind = Kind::parse_message(&info.message).map_err(|_| {
        format!(
            "commit message is not a registered kind: {:?}",
            String::from_utf8_lossy(&info.message)
        )
    })?;
    if kind == Kind::SessionRoot {
        if parent != g3() && is_session_commit(store, &parent)? {
            return Err(
                ("a root parents G3 or the commit its content came from, not a session commit"
                    .to_string())
                .into(),
            );
        }
    } else if parent == g3() {
        return Err("only a root may parent G3".into());
    }
    if !merged.is_empty() {
        if kind != Kind::SessionFork {
            return Err("only a fork has more than one parent".into());
        }
        if merged.len() != 1 {
            return Err("a fork merges one commit in".into());
        }
        if is_session_commit(store, &merged[0])? {
            return Err("a fork merges a content commit in, not a session commit".into());
        }
    }
    let parent_tree = if kind == Kind::SessionRoot {
        empty_tree()
    } else {
        let parent_info = store.read_commit(&parent).map_err(Error::from)?;
        Kind::parse_message(&parent_info.message)
            .map_err(|_| "parent is not a session commit".to_string())?;
        parent_info.tree
    };

    validate_root_shape(store, &info.tree)?;
    let child = Session::open(store, commit)?;
    let parent_view = if kind == Kind::SessionRoot {
        None
    } else {
        Some(
            Session::open(store, &parent)
                .map_err(|error| format!("parent tree is malformed: {error}"))?,
        )
    };

    let changes = diff(
        store,
        (kind != Kind::SessionRoot).then_some(&parent_tree),
        &info.tree,
    )?;
    if changes.is_empty() && child.current_events()?.is_empty() {
        return Err("no-op commit".into());
    }
    validate_delta(store, &changes)?;

    if kind == Kind::SessionFork
        && child.identity()?.kind
            != (IdentityKind::Fork {
                source: parent.clone(),
            })
    {
        return Err("session fork identity does not name its source".into());
    }

    if kind == Kind::SessionRoot {
        if !matches!(child.identity()?.kind, IdentityKind::Root)
            || !child.current_events()?.is_empty()
        {
            return Err("invalid root identity or execution history".into());
        }
        if parent != g3() {
            // A root's content IS its parent commit's tree: the parent is only
            // worth having if git finding it as a merge base says something
            // true about the content.
            let seed = store.read_commit(&parent).map_err(Error::from)?.tree;
            if diff(store, Some(&seed), &info.tree)?.iter().any(|change| {
                change.path != paths::CAOS_DIR && !under(&change.path, paths::CAOS_DIR)
            }) {
                return Err("root content differs from its parent commit's tree".into());
            }
        }
        return Ok(Validated { parent, kind });
    }

    let mut dry_run = DryRunStore::new(store);
    // A fork that merged a commit in starts from the merged content: what it
    // holds outside .caos/. Without that second parent, a fork's content is its
    // source's, and re-applying the transition proves it.
    let fork_content = if kind == Kind::SessionFork && !merged.is_empty() {
        let mut content = TreeBuilder::from(Some(info.tree.clone()));
        content.delete(paths::CAOS_DIR);
        Some(content.build(&mut dry_run)?)
    } else {
        None
    };
    let transition = reconstruct(kind, parent_view.as_ref(), &child, &changes, fork_content)?;
    let mut applied = apply(
        &mut dry_run,
        (kind != Kind::SessionRoot).then_some(&parent),
        &transition,
    )
    .map_err(|error| format!("{}: {error}", kind.as_str()))?;
    if applied.events != child.current_events()? {
        return Err("execution events do not match the transition".into());
    }
    // Replay old forks using their original identity representation. New
    // writers add fork_source, but that must not invalidate existing history.
    if kind == Kind::SessionFork {
        let bytes = child
            .snapshot()
            .read(paths::IDENTITY)?
            .ok_or("missing identity")?;
        if parse_canonical(&bytes)?.get("fork_source").is_none() {
            let mut legacy = TreeBuilder::from(Some(applied.tree));
            legacy.put(paths::IDENTITY, Mode::Blob, bytes);
            applied.tree = legacy.build(&mut dry_run)?;
        }
    }
    if applied.tree != info.tree {
        return Err((first_differing_path(&dry_run, kind, &applied.tree, &info.tree)?).into());
    }

    Ok(Validated { parent, kind })
}

fn validate_root_shape(store: &dyn ObjectStore, tree: &Oid) -> Result<(), Error> {
    let snapshot = super::tree::Snapshot::new(store, tree.clone());
    match snapshot.read(paths::FORMAT)? {
        Some(bytes) => paths::validate_format(&bytes)?,
        None => return Err("session format is missing".into()),
    }
    for entry in snapshot.list(".caos")? {
        if !matches!(
            entry.name.as_str(),
            "format" | "identity.json" | "title" | "transcript"
        ) {
            return Err((format!("unknown session metadata .caos/{}", entry.name)).into());
        }
    }
    Session::open_tree(store, tree)?.identity()?;
    let title = snapshot
        .read(paths::TITLE)?
        .ok_or_else(|| "title is missing".to_string())?;
    parse_title(&title).map_err(|error| format!("title: {error}"))?;
    Ok(())
}

fn validate_delta(store: &dyn ObjectStore, changes: &[Change]) -> Result<(), Error> {
    for change in changes {
        paths::validate_tree_path(&change.path)?;
        let under_caos = under(&change.path, paths::CAOS_DIR);

        if let Some((mode, oid)) = &change.after {
            if under_caos && *mode != Mode::Blob {
                return Err((format!("non-blob mode under .caos at {}", change.path)).into());
            }

            if canonical_record_path(&change.path) {
                let bytes = store.read_blob(oid).map_err(Error::from)?;
                parse_canonical(&bytes)
                    .map_err(|error| format!("unparseable record at {}: {error}", change.path))?;
            }
        }
    }
    Ok(())
}

fn canonical_record_path(path: &str) -> bool {
    path == paths::IDENTITY || transcript_record_path(path)
}

fn reconstruct(
    kind: Kind,
    parent_snapshot: Option<&Session<'_>>,
    child_snapshot: &Session<'_>,
    changes: &[Change],
    fork_content: Option<Oid>,
) -> Result<Transition, Error> {
    if kind != Kind::SessionRoot && parent_snapshot.is_none() {
        return Err((format!("{}: parent snapshot is missing", kind.as_str())).into());
    }
    match kind {
        Kind::SessionRoot => Err("root is validated independently".into()),
        Kind::SessionFork => Ok(Transition::SessionFork {
            identity: child_snapshot.identity()?,
            title: child_snapshot.title()?,
            content: fork_content,
        }),
        Kind::MetadataTitleSet => Ok(Transition::TitleSet {
            title: child_snapshot.title()?,
        }),
        Kind::MessageAppend => {
            let (entry, payloads) = transcript_change(kind, child_snapshot, changes)?;
            Ok(Transition::MessageAppend { entry, payloads })
        }
        Kind::ToolStart => {
            let (_, record) = tool_change(kind, child_snapshot, changes)?;
            let directory = paths::call_payload_dir(&record.id);
            Ok(Transition::ToolStart {
                payloads: payload_changes(kind, child_snapshot, changes, &directory)?,
                record,
            })
        }
        Kind::ToolComplete => {
            let (_, record) = tool_change(kind, child_snapshot, changes)?;
            let payload_dir = paths::call_payload_dir(&record.id);
            Ok(Transition::ToolComplete {
                payloads: payload_changes(kind, child_snapshot, changes, &payload_dir)?,
                files: file_changes(child_snapshot, changes)?
                    .into_iter()
                    .filter(|(path, _)| record.files.contains(path))
                    .collect(),
                record,
            })
        }
        Kind::AsyncStart => Ok(Transition::AsyncStart {
            record: async_change(kind, child_snapshot, changes)?.1,
        }),
        Kind::AsyncTerminal => {
            let (task, record) = async_change(kind, child_snapshot, changes)?;
            Ok(Transition::AsyncTerminal {
                task,
                status: record.status,
                result: record.result,
                reason: record.reason,
            })
        }
        Kind::SubagentSpawn => {
            let (_, tool) = tool_change(kind, child_snapshot, changes)?;
            let (_, child) = child_change(kind, child_snapshot, changes)?;
            let payload_dir = paths::call_payload_dir(&tool.id);
            Ok(Transition::SubagentSpawn {
                payloads: payload_changes(kind, child_snapshot, changes, &payload_dir)?,
                tool,
                child,
            })
        }
        Kind::SubagentTerminal => {
            let (child, record) = child_change(kind, child_snapshot, changes)?;
            let terminal_head = record
                .terminal_head
                .ok_or_else(|| format!("{}: changed child has no terminal_head", kind.as_str()))?;
            Ok(Transition::SubagentTerminal {
                child,
                terminal_head,
                status: record.status,
            })
        }
        Kind::PublicationPending => Ok(Transition::PublicationPending {
            record: publication_change(kind, child_snapshot, changes)?.1,
        }),
        Kind::PublicationTerminal => {
            let (publication, record) = publication_change(kind, child_snapshot, changes)?;
            let evidence = record
                .evidence
                .ok_or_else(|| format!("{}: changed publication has no evidence", kind.as_str()))?;
            Ok(Transition::PublicationTerminal {
                publication,
                status: record.status,
                evidence,
                observed: record.observed,
            })
        }
        Kind::FilesApply => Ok(Transition::FilesApply {
            files: file_changes(child_snapshot, changes)?,
        }),
    }
}

fn transcript_change(
    kind: Kind,
    child: &Session<'_>,
    changes: &[Change],
) -> Result<(TranscriptEntry, Payloads), Error> {
    let path = single_change(changes, kind, "transcript record", transcript_record_path)?;
    let bytes = child
        .snapshot()
        .read(path)?
        .ok_or_else(|| format!("{}: changed transcript record is absent", kind.as_str()))?;
    let entry = TranscriptEntry::parse(&bytes)
        .map_err(|error| format!("{}: transcript record is invalid: {error}", kind.as_str()))?;
    let (ordinal, message_id) = paths::parse_transcript_entry_path(path)
        .map_err(|error| format!("{}: transcript path is invalid: {error}", kind.as_str()))?;
    let payload_dir = paths::transcript_payload_dir(ordinal, &message_id);
    let payloads = payload_changes(kind, child, changes, &payload_dir)?;
    Ok((entry, payloads))
}

fn tool_change(
    kind: Kind,
    child: &Session<'_>,
    _changes: &[Change],
) -> Result<(String, CallRecord), Error> {
    let records: Vec<_> = child
        .current_events()?
        .into_iter()
        .filter_map(|event| match event {
            Event::Tool(r) => Some((r.id.clone(), r)),
            _ => None,
        })
        .collect();
    if records.len() != 1 {
        return Err((format!("{} requires one tool event", kind.as_str())).into());
    }
    Ok(records.into_iter().next().unwrap())
}

fn async_change(
    kind: Kind,
    child: &Session<'_>,
    _changes: &[Change],
) -> Result<(Oid, AsyncRecord), Error> {
    let records: Vec<_> = child
        .current_events()?
        .into_iter()
        .filter_map(|event| match event {
            Event::Async(r) => Some((r.task.clone(), r)),
            _ => None,
        })
        .collect();
    if records.len() != 1 {
        return Err((format!("{} requires one async event", kind.as_str())).into());
    }
    Ok(records.into_iter().next().unwrap())
}

fn child_change(
    kind: Kind,
    child: &Session<'_>,
    _changes: &[Change],
) -> Result<(String, ChildRecord), Error> {
    let records: Vec<_> = child
        .current_events()?
        .into_iter()
        .filter_map(|event| match event {
            Event::Child(r) => Some((r.id.clone(), r)),
            _ => None,
        })
        .collect();
    if records.len() != 1 {
        return Err((format!("{} requires one child event", kind.as_str())).into());
    }
    Ok(records.into_iter().next().unwrap())
}

fn publication_change(
    kind: Kind,
    child: &Session<'_>,
    _changes: &[Change],
) -> Result<(String, PublicationRecord), Error> {
    let records: Vec<_> = child
        .current_events()?
        .into_iter()
        .filter_map(|event| match event {
            Event::Publication(r) => Some((r.id.clone(), r)),
            _ => None,
        })
        .collect();
    if records.len() != 1 {
        return Err((format!("{} requires one publication event", kind.as_str())).into());
    }
    Ok(records.into_iter().next().unwrap())
}

fn single_change<'a>(
    changes: &'a [Change],
    kind: Kind,
    what: &str,
    matches: impl Fn(&str) -> bool,
) -> Result<&'a str, Error> {
    let mut paths = changes
        .iter()
        .filter(|change| matches(&change.path))
        .map(|change| change.path.as_str());
    let Some(path) = paths.next() else {
        return Err((format!("{}: no single {what} changed", kind.as_str())).into());
    };
    if paths.next().is_some() {
        return Err((format!("{}: no single {what} changed", kind.as_str())).into());
    }
    Ok(path)
}

fn payload_changes(
    kind: Kind,
    child: &Session<'_>,
    changes: &[Change],
    directory: &str,
) -> Result<Payloads, Error> {
    if directory.starts_with(paths::CALLS_DIR) {
        let prefix = format!("{directory}/");
        return Ok(child
            .current_events()?
            .into_iter()
            .filter_map(|event| match event {
                Event::Payload { path, bytes } => path
                    .strip_prefix(&prefix)
                    .map(|name| (name.to_string(), bytes)),
                _ => None,
            })
            .collect());
    }
    let prefix = format!("{directory}/");
    changes
        .iter()
        .filter(|change| change.path.starts_with(&prefix))
        .map(|change| {
            let name = change
                .path
                .strip_prefix(&prefix)
                .expect("payload prefix was checked")
                .to_string();
            let bytes = child.snapshot().read(&change.path)?.ok_or_else(|| {
                format!(
                    "{}: changed payload {:?} is absent",
                    kind.as_str(),
                    change.path
                )
            })?;
            Ok((name, bytes))
        })
        .collect()
}

fn file_changes(child: &Session<'_>, changes: &[Change]) -> Result<FileChanges, Error> {
    changes
        .iter()
        .filter(|change| !change.path.starts_with(".caos/"))
        .map(|change| (change.path.clone(), change))
        .map(|(relative, change)| {
            let value = match &change.after {
                Some((mode, _)) => Some((
                    *mode,
                    if matches!(mode, Mode::Commit | Mode::Tree) {
                        change.after.as_ref().unwrap().1.encode_line()
                    } else {
                        child
                            .snapshot()
                            .read(&change.path)?
                            .ok_or_else(|| format!("changed file {:?} is absent", change.path))?
                    },
                )),
                None => None,
            };
            Ok((relative, value))
        })
        .collect()
}

fn first_differing_path(
    store: &dyn ObjectStore,
    kind: Kind,
    reapplied: &Oid,
    child: &Oid,
) -> Result<String, Error> {
    let changes = diff(store, Some(reapplied), child)?;
    let Some(first) = changes.first() else {
        return Ok(format!(
            "{}: re-applied tree oid differs without a leaf delta",
            kind.as_str()
        ));
    };
    let difference = match (&first.before, &first.after) {
        (Some(_), None) => "re-application kept it but child deleted it",
        (None, Some(_)) => "re-application deleted it but child kept it",
        (Some(_), Some(_)) => "re-application and child have different values",
        (None, None) => "re-application and child differ",
    };
    Ok(format!(
        "{}: re-applied tree differs first at path {} ({difference})",
        kind.as_str(),
        first.path
    ))
}

fn under(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn transcript_record_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(&format!("{}/", paths::TRANSCRIPT_DIR)) else {
        return false;
    };
    !rest.contains('/') && paths::parse_transcript_entry_path(path).is_ok()
}
