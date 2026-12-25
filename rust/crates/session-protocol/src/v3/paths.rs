use super::oid::hex_lower;

pub const FORMAT: &str = ".caos/format";
/// The format this build writes into every new session.
pub const FORMAT_BYTES: &str = "caos-session-v9\n";
/// v8 is v9 with every transcript entry in one directory. Each new message
/// rewrites that directory's listing, so an append costs more the longer the
/// session is, in bytes stored and sent (a thousand entries are a listing of
/// some 90 KB). v9 keeps a hundred entries to a directory
/// ([`transcript_entry_path`]). A v8 session is read and appended to as v8;
/// forking one makes a v9 session whose inherited entries stay where they
/// are, so a v9 reader takes both layouts.
pub const V8_FORMAT_BYTES: &str = "caos-session-v8\n";
/// v7 is v8 without the records in the tree: what a call, a task, a subagent
/// or a publication last was is found only by reading the commit messages of
/// the session's whole history. A v7 session is read and appended to as v7;
/// forking one makes a v8 session.
pub const V7_FORMAT_BYTES: &str = "caos-session-v7\n";
/// v6 is v7 under the names from before caos called a conversation a session:
/// `conversation.root`/`conversation.fork` commits and a transcript entry's
/// `conversation` key. A v6 session is read and appended to as v6; forking one
/// makes a v7 session.
pub const V6_FORMAT_BYTES: &str = "caos-conversation-v6\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Format {
    V6,
    V7,
    V8,
    V9,
}
pub const IDENTITY: &str = ".caos/identity.json";
pub const TITLE: &str = ".caos/title";
pub const TRANSCRIPT_DIR: &str = ".caos/transcript";
pub const CALLS_DIR: &str = ".caos/tools";
pub const CAOS_DIR: &str = ".caos";
pub const CONFLICTS_LEDGER: &str = ".caos/conflicts";

const MAX_PATH_COMPONENT: usize = 255;
pub const MAX_PATH: usize = 4096;
const MAX_TREE_DEPTH: usize = 64;
pub const MAX_TITLE: usize = 1024;
pub const MAX_JSON_INT: u64 = 9_007_199_254_740_991;

pub fn validate_format(bytes: &[u8]) -> Result<(), String> {
    parse_format(bytes).map(|_| ())
}

pub fn parse_format(bytes: &[u8]) -> Result<Format, String> {
    match bytes {
        bytes if bytes == FORMAT_BYTES.as_bytes() => Ok(Format::V9),
        bytes if bytes == V8_FORMAT_BYTES.as_bytes() => Ok(Format::V8),
        bytes if bytes == V7_FORMAT_BYTES.as_bytes() => Ok(Format::V7),
        bytes if bytes == V6_FORMAT_BYTES.as_bytes() => Ok(Format::V6),
        b"caos-conversation-v5\n" => Err("unsupported session format v5 (turn records); this build reads v6 to v9. Open it with an earlier v5 build".into()),
        b"caos-conversation-v4\n" => Err("unsupported session format v4; this build reads v6 to v9. Open it with the earlier v4 build".into()),
        _ => Err("session format is invalid".into()),
    }
}

pub fn validate_component(name: &str) -> Result<(), String> {
    let lower = name.to_ascii_lowercase();
    if name.is_empty()
        || name.len() > MAX_PATH_COMPONENT
        || matches!(name, "." | "..")
        || name.bytes().any(|byte| matches!(byte, b'/' | 0))
        || lower == ".git"
        || lower == "git~1"
        || name.ends_with(['.', ' '])
    {
        return Err(format!("invalid tree path component {name:?}"));
    }
    Ok(())
}

pub fn validate_tree_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > MAX_PATH || path.starts_with('/') || path.ends_with('/') {
        return Err(format!("invalid tree path {path:?}"));
    }
    let components: Vec<&str> = path.split('/').collect();
    if components.len() > MAX_TREE_DEPTH {
        return Err(format!("invalid tree path {path:?}"));
    }
    for component in components {
        validate_component(component).map_err(|_| format!("invalid tree path {path:?}"))?;
    }
    Ok(())
}

pub(crate) fn validate_unique(values: &[String], what: &str) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for value in values {
        if !seen.insert(value) {
            return Err(format!("duplicate {what} {value:?}"));
        }
    }
    Ok(())
}

pub fn validate_source_tree_name(name: &str) -> Result<(), String> {
    validate_tree_path(name)?;
    if name == CAOS_DIR || name.starts_with(".caos/") {
        return Err("code references belong outside .caos".into());
    }
    Ok(())
}

pub fn validate_protocol_id_component(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > MAX_PATH_COMPONENT
        || id.starts_with('.')
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(format!("invalid protocol id component {id:?}"));
    }
    Ok(())
}

pub fn admit_external_id(id: &str) -> String {
    if validate_protocol_id_component(id).is_ok() {
        id.to_string()
    } else {
        hex_lower(id.as_bytes())
    }
}

pub fn source_tree_commit_path(name: &str) -> String {
    name.to_string()
}

/// How many transcript entries a v9 session keeps to a directory.
pub const TRANSCRIPT_BUCKET: u64 = 100;

/// Where a session of `format` writes the entry at `ordinal`. v9:
/// `.caos/transcript/<bucket>/<ordinal>-<id>.json`, the bucket being the
/// ordinal divided by [`TRANSCRIPT_BUCKET`], in ten digits, so that the
/// buckets, like the entries in each, list in order. Earlier formats: one
/// directory, `.caos/transcript/<ordinal>-<id>.json`.
pub fn transcript_entry_path(format: Format, ordinal: u64, message_id: &str) -> String {
    format!(
        "{}.json",
        transcript_payload_dir(format, ordinal, message_id)
    )
}

/// Where a session of `format` writes the payloads of the entry at
/// `ordinal`: beside it, under its name without `.json`
/// ([`payload_dir_of`]).
pub fn transcript_payload_dir(format: Format, ordinal: u64, message_id: &str) -> String {
    if format >= Format::V9 {
        let bucket = ordinal / TRANSCRIPT_BUCKET;
        format!("{TRANSCRIPT_DIR}/{bucket:010}/{ordinal:012}-{message_id}")
    } else {
        format!("{TRANSCRIPT_DIR}/{ordinal:012}-{message_id}")
    }
}

/// The payload directory of the transcript entry at `entry_path`, in either
/// layout: the path without `.json`.
pub fn payload_dir_of(entry_path: &str) -> Result<String, String> {
    parse_transcript_entry_path(entry_path)?;
    Ok(entry_path
        .strip_suffix(".json")
        .expect("an entry path ends in .json")
        .to_string())
}

/// Whether `name`, under [`TRANSCRIPT_DIR`], is a v9 bucket of entries
/// rather than an entry or an entry's payloads.
pub fn is_transcript_bucket(name: &str) -> bool {
    name.len() == 10 && name.bytes().all(|byte| byte.is_ascii_digit())
}

/// Where a call's payloads live: under its id alone, which is unique within a
/// session (a model's `tool_use` id, or the harness's).
pub fn call_payload_dir(tool_id: &str) -> String {
    format!("{CALLS_DIR}/{}", admit_external_id(tool_id))
}

pub fn files_path(relative: &str) -> String {
    relative.to_string()
}

/// The ordinal and message id of the transcript entry at `path`, in either
/// layout. A bucketed entry must be in its ordinal's bucket.
pub fn parse_transcript_entry_path(path: &str) -> Result<(u64, String), String> {
    let invalid = || format!("invalid transcript entry path {path:?}");
    let rest = path
        .strip_prefix(&format!("{TRANSCRIPT_DIR}/"))
        .ok_or_else(invalid)?;
    let (bucket, filename) = match rest.split_once('/') {
        Some((bucket, filename)) if is_transcript_bucket(bucket) => (
            Some(bucket.parse::<u64>().map_err(|_| invalid())?),
            filename,
        ),
        Some(_) => return Err(invalid()),
        None => (None, rest),
    };
    if filename.contains('/') {
        return Err(invalid());
    }
    let stem = filename.strip_suffix(".json").ok_or_else(invalid)?;
    let (ordinal, message_id) = stem.split_once('-').ok_or_else(invalid)?;
    if ordinal.len() != 12
        || !ordinal.bytes().all(|byte| byte.is_ascii_digit())
        || validate_protocol_id_component(message_id).is_err()
    {
        return Err(invalid());
    }
    let ordinal = ordinal.parse::<u64>().map_err(|_| invalid())?;
    if bucket.is_some_and(|bucket| bucket != ordinal / TRANSCRIPT_BUCKET) {
        return Err(invalid());
    }
    Ok((ordinal, message_id.to_string()))
}

/// Where a v8 session keeps the latest record of every call, task, subagent
/// and publication. The events in the commit messages remain the history; this
/// is its index, so that asking what a call last was reads a path of the
/// newest tree instead of every commit of the session.
pub const RECORDS_DIR: &str = ".caos/records";
pub const CALL_RECORDS_DIR: &str = ".caos/records/tools";
pub const TASK_RECORDS_DIR: &str = ".caos/records/tasks";
/// The subagents this session spawned.
pub const CHILD_RECORDS_DIR: &str = ".caos/records/children";
/// The subagents of the sessions this one was forked from: readable by id, not
/// this session's to wait for.
pub const INHERITED_CHILD_RECORDS_DIR: &str = ".caos/records/inherited-children";
pub const PUBLICATION_RECORDS_DIR: &str = ".caos/records/publications";
/// The commit a fork was made from, as a line. Absent in a root.
pub const FORK_SOURCE: &str = ".caos/records/fork-source";

/// Two levels of sixteen directories, chosen by a hash of the name. A session
/// makes one call record per call, and a commit that adds an entry to a
/// directory rewrites that directory's whole listing: in one flat directory
/// every call would cost the length of the session again, in bytes stored.
fn shard(name: &str) -> String {
    let hash = super::oid::object_id(super::oid::ObjectKind::Blob, name.as_bytes());
    let hash = hash.as_str();
    format!("{}/{}", &hash[..1], &hash[1..2])
}

pub fn call_record_path(tool_id: &str) -> String {
    let name = admit_external_id(tool_id);
    format!("{CALL_RECORDS_DIR}/{}/{name}.json", shard(&name))
}

pub fn task_record_path(task: &super::oid::Oid) -> String {
    format!("{TASK_RECORDS_DIR}/{task}.json")
}

/// `dir` is [`CHILD_RECORDS_DIR`] or [`INHERITED_CHILD_RECORDS_DIR`].
pub fn child_record_path(dir: &str, child_id: &str) -> String {
    format!("{dir}/{}.json", admit_external_id(child_id))
}

/// `sequence` counts the publications before this one, so the directory lists
/// them in the order they were made.
pub fn publication_record_path(sequence: u64, id: &str) -> String {
    format!("{PUBLICATION_RECORDS_DIR}/{sequence:012}-{id}.json")
}
