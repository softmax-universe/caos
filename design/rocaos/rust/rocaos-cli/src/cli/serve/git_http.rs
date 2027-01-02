//! Git Smart-HTTP, protocol version 0, SHA-1: `upload-pack` and `receive-pack` on the store.

use std::collections::HashSet;

use rocaos::HeadStatus;
use rocaos_cli::{
    object::{self, Algo, Kind, Oid},
    pack,
    repo::{self, Incoming, Objects, RefUpdate},
    Error, Result, EXIT_CLOSURE,
};

use super::{http::Response, Daemon, Hosted, View};

const AGENT: &str = concat!("agent=rocaos/", env!("CARGO_PKG_VERSION"), " object-format=sha1");
const UPLOAD_CAPS: &str = "multi_ack_detailed side-band-64k ofs-delta";
const RECEIVE_CAPS: &str = "report-status delete-refs side-band-64k ofs-delta atomic";
/// Payload of one side-band packet: 65520 minus the length and the band.
const BAND: usize = 65515;

fn pkt(out: &mut Vec<u8>, data: impl AsRef<[u8]>) {
    let data = data.as_ref();
    out.extend_from_slice(format!("{:04x}", data.len() + 4).as_bytes());
    out.extend_from_slice(data);
}

fn flush(out: &mut Vec<u8>) {
    out.extend_from_slice(b"0000");
}

/// `data` on side band 1, then a flush.
fn banded(out: &mut Vec<u8>, data: &[u8]) {
    for chunk in data.chunks(BAND) {
        out.extend_from_slice(format!("{:04x}\x01", chunk.len() + 5).as_bytes());
        out.extend_from_slice(chunk);
    }
    flush(out);
}

/// Takes one pkt-line off `data`; `None` inside is a flush packet.
fn next_pkt<'a>(data: &mut &'a [u8]) -> Result<Option<&'a [u8]>> {
    let bad = || Error::usage("malformed pkt-line");
    let head = data.get(..4).and_then(|h| std::str::from_utf8(h).ok()).ok_or_else(bad)?;
    let len = usize::from_str_radix(head, 16).map_err(|_| bad())?;
    if len == 0 {
        *data = &data[4..];
        return Ok(None);
    }
    let line = data.get(4..len).ok_or_else(bad)?;
    *data = &data[len..];
    Ok(Some(line))
}

fn text(line: &[u8]) -> Result<&str> {
    let line = std::str::from_utf8(line).map_err(|_| Error::usage("malformed pkt-line"))?;
    Ok(line.strip_suffix('\n').unwrap_or(line))
}

fn sha1_oid(hex: &str) -> Result<Oid> {
    match Oid::parse(hex)? {
        oid @ Oid::Sha1(_) => Ok(oid),
        Oid::Sha256(_) => Err(Error::usage("only SHA-1 is served over Git HTTP")),
    }
}

fn result(service: &str, body: Vec<u8>) -> Response {
    let content_type = match service {
        "git-upload-pack" => "application/x-git-upload-pack-result",
        _ => "application/x-git-receive-pack-result",
    };
    Response::new(200, content_type, body)
}

/// `GET /info/refs?service=...`
pub fn info_refs(view: &View, service: &str) -> Result<Response> {
    let (content_type, caps) = match service {
        "git-upload-pack" => ("application/x-git-upload-pack-advertisement", UPLOAD_CAPS),
        "git-receive-pack" => ("application/x-git-receive-pack-advertisement", RECEIVE_CAPS),
        _ => return Ok(Response::text(403, "only the smart HTTP protocol is served")),
    };
    let upload = service == "git-upload-pack";
    let mut caps = format!("{caps} {AGENT}");
    let mut refs: Vec<(String, Oid)> = Vec::new();
    if let Some(head) = view.head.as_ref().filter(|_| upload) {
        if let Some((_, oid)) = view.refs.iter().find(|(name, _)| name == head) {
            refs.push(("HEAD".into(), *oid));
            caps = format!("{caps} symref=HEAD:{head}");
        }
    }
    let advertised = |n: &str| n.starts_with("refs/heads/") || n.starts_with("refs/tags/");
    for (name, oid) in view.refs.iter().filter(|(name, _)| advertised(name)) {
        refs.push((name.clone(), *oid));
        let (mut kind, mut body) = view.snapshot.get(oid)?;
        if upload && kind == Kind::Tag {
            let mut target = *oid;
            while kind == Kind::Tag {
                target = object::references(Algo::Sha1, kind, &body)?[0];
                (kind, body) = view.snapshot.get(&target)?;
            }
            refs.push((format!("{name}^{{}}"), target));
        }
    }
    let shallow = if view.snapshot.shallow() {
        shallow_boundary(view, refs.iter().map(|(_, oid)| *oid))?
    } else {
        Vec::new()
    };
    // A client that is itself shallow insists on this capability.
    if upload && !shallow.is_empty() {
        caps.push_str(" shallow");
    }
    let mut out = Vec::new();
    pkt(&mut out, format!("# service={service}\n"));
    flush(&mut out);
    if refs.is_empty() {
        pkt(&mut out, format!("{} capabilities^{{}}\0{caps}\n", "0".repeat(40)));
    }
    for (i, (name, oid)) in refs.iter().enumerate() {
        let caps = if i == 0 { format!("\0{caps}") } else { String::new() };
        pkt(&mut out, format!("{oid} {name}{caps}\n"));
    }
    for oid in shallow {
        pkt(&mut out, format!("shallow {oid}\n"));
    }
    flush(&mut out);
    Ok(Response::new(200, content_type, out))
}

/// The commits reachable from `roots` of which a parent was pruned by the commit horizon.
fn shallow_boundary(view: &View, roots: impl Iterator<Item = Oid>) -> Result<Vec<Oid>> {
    let mut stack: Vec<Oid> = roots.collect();
    let mut seen = HashSet::new();
    let mut boundary = Vec::new();
    while let Some(oid) = stack.pop() {
        if !seen.insert(oid) {
            continue;
        }
        let (kind, body) = view.snapshot.get(&oid)?;
        if kind == Kind::Tag {
            stack.extend(object::references(Algo::Sha1, kind, &body)?);
        } else if kind == Kind::Commit {
            let mut pruned = false;
            for parent in object::parents(Algo::Sha1, &body)? {
                if view.snapshot.head(&parent)? == HeadStatus::Live {
                    stack.push(parent);
                } else {
                    pruned = true;
                }
            }
            if pruned {
                boundary.push(oid);
            }
        }
    }
    Ok(boundary)
}

/// The parents of a commit that a walk may follow: all of them, but in a shallow store only
/// those still there.
fn parents(view: &View, body: &[u8]) -> Result<Vec<Oid>> {
    let mut parents = object::parents(Algo::Sha1, body)?;
    if view.snapshot.shallow() {
        let mut live = Vec::with_capacity(parents.len());
        for parent in parents {
            if view.snapshot.head(&parent)? == HeadStatus::Live {
                live.push(parent);
            }
        }
        parents = live;
    }
    Ok(parents)
}

/// The objects reachable from `wants` that a client having the closure of `common` lacks.
/// Exclusion is by ancestry and by the trees at the boundary, so a few old blobs may be resent.
/// The client has no parents of the commits in `cut`, its shallow boundary.
fn missing_objects(
    view: &View,
    wants: &[Oid],
    common: &[Oid],
    cut: &HashSet<Oid>,
) -> Result<Vec<(Kind, Vec<u8>)>> {
    let snapshot = &view.snapshot;
    // Commits and tags the client has.
    let mut known = HashSet::new();
    let mut stack = common.to_vec();
    while let Some(oid) = stack.pop() {
        if !known.insert(oid) {
            continue;
        }
        let (kind, body) = snapshot.get(&oid)?;
        match kind {
            Kind::Commit if !cut.contains(&oid) => stack.extend(parents(view, &body)?),
            Kind::Tag => stack.extend(object::references(Algo::Sha1, kind, &body)?),
            Kind::Commit | Kind::Tree | Kind::Blob => {}
        }
    }
    // Where the new history meets the known one.
    let mut boundary: Vec<Oid> = common.to_vec();
    let mut seen = HashSet::new();
    let mut stack = if common.is_empty() { Vec::new() } else { wants.to_vec() };
    while let Some(oid) = stack.pop() {
        if known.contains(&oid) {
            boundary.push(oid);
            continue;
        }
        if !seen.insert(oid) {
            continue;
        }
        let (kind, body) = snapshot.get(&oid)?;
        match kind {
            Kind::Commit => stack.extend(parents(view, &body)?),
            Kind::Tag => stack.extend(object::references(Algo::Sha1, kind, &body)?),
            Kind::Tree | Kind::Blob => {}
        }
    }
    let mut trees = Vec::new();
    for oid in boundary {
        let (kind, body) = snapshot.get(&oid)?;
        if kind == Kind::Commit {
            trees.push(object::references(Algo::Sha1, kind, &body)?[0]);
        }
    }
    let mut had = HashSet::new();
    repo::walk(
        snapshot,
        &trees,
        |_| Ok(false),
        |oid, _, _| {
            had.insert(oid);
            Ok(())
        },
    )?;
    let mut objects = Vec::new();
    repo::walk(
        snapshot,
        wants,
        |oid| Ok(known.contains(oid) || had.contains(oid)),
        |_, kind, body| {
            objects.push((kind, body));
            Ok(())
        },
    )?;
    Ok(objects)
}

/// `POST /git-upload-pack`: one stateless round of the negotiation, the pack after `done`.
pub fn upload_pack(view: &View, mut data: &[u8]) -> Result<Response> {
    const SERVICE: &str = "git-upload-pack";
    let (mut wants, mut common, mut caps) = (Vec::new(), Vec::new(), String::new());
    let mut cut = HashSet::new();
    let live = |oid: &Oid| Ok::<_, Error>(view.snapshot.head(oid)? == HeadStatus::Live);
    while !data.is_empty() {
        let Some(line) = next_pkt(&mut data)? else { break };
        let line = text(line)?;
        if let Some(hex) = line.strip_prefix("shallow ") {
            cut.insert(sha1_oid(hex)?);
            continue;
        }
        let Some(rest) = line.strip_prefix("want ") else {
            let mut out = Vec::new();
            pkt(&mut out, "ERR upload-pack: deepening and filtered fetches are not supported");
            return Ok(result(SERVICE, out));
        };
        let (hex, offered) = rest.split_once(' ').unwrap_or((rest, ""));
        let want = sha1_oid(hex)?;
        if !live(&want)? {
            let mut out = Vec::new();
            pkt(&mut out, format!("ERR upload-pack: not our ref {want}"));
            return Ok(result(SERVICE, out));
        }
        caps.push_str(offered);
        wants.push(want);
    }
    // A bare flush is git's probe before a large request.
    if wants.is_empty() {
        return Ok(result(SERVICE, Vec::new()));
    }
    let mut done = false;
    while !data.is_empty() {
        let Some(line) = next_pkt(&mut data)? else { break };
        match text(line)? {
            "done" => {
                done = true;
                break;
            }
            line => {
                let have = line.strip_prefix("have ").ok_or_else(|| Error::usage("bad request"))?;
                let have = sha1_oid(have)?;
                if live(&have)? {
                    common.push(have);
                }
            }
        }
    }
    let has = |name: &str| caps.split(' ').any(|c| c == name);
    let multi = has("multi_ack_detailed");
    let mut out = Vec::new();
    if multi {
        for oid in &common {
            pkt(&mut out, format!("ACK {oid} common\n"));
        }
    }
    if !done {
        match common.first() {
            Some(first) if !multi => pkt(&mut out, format!("ACK {first}\n")),
            _ => pkt(&mut out, "NAK\n"),
        }
        return Ok(result(SERVICE, out));
    }
    match if multi { common.last() } else { common.first() } {
        Some(oid) => pkt(&mut out, format!("ACK {oid}\n")),
        None => pkt(&mut out, "NAK\n"),
    }
    let pack = pack::write(Algo::Sha1, &missing_objects(view, &wants, &common, &cut)?);
    if has("side-band-64k") {
        banded(&mut out, &pack);
    } else {
        out.extend_from_slice(&pack);
    }
    Ok(result(SERVICE, out))
}

struct Command {
    old: Option<Oid>,
    new: Option<Oid>,
    name: String,
}

fn command_oid(hex: &str) -> Result<Option<Oid>> {
    let oid = sha1_oid(hex)?;
    Ok(oid.bytes().iter().any(|&b| b != 0).then_some(oid))
}

fn one_line(e: &Error) -> String {
    e.message.replace(['\n', '\0'], " ")
}

/// Only what is advertised can be pushed.
fn pushable(name: &str) -> bool {
    name.starts_with("refs/heads/") || name.starts_with("refs/tags/")
}

/// An `--atomic` push: the pack and every ref in one write batch, all or nothing. Returns the
/// status report.
fn atomic_push(repo: &mut Hosted, commands: &[Command], data: &[u8]) -> Vec<u8> {
    let updates: Vec<RefUpdate> = commands
        .iter()
        .map(|c| RefUpdate {
            algo: Algo::Sha1,
            name: c.name.clone(),
            new: c.new,
            expect: Some(c.old),
        })
        .collect();
    let refused = match commands.iter().find(|c| !pushable(&c.name)) {
        Some(c) => Some((Some(c.name.clone()), "only heads and tags may be pushed".to_string())),
        None => {
            let incoming = match data {
                [] => Incoming::None,
                data => Incoming::Pack(Algo::Sha1, data),
            };
            let applied = repo.apply_atomic(incoming, &updates, &[], true);
            applied.err().map(|r| (r.name, one_line(&r.error)))
        }
    };
    let mut report = Vec::new();
    match &refused {
        Some((None, why)) => pkt(&mut report, format!("unpack {why}\n")),
        _ => pkt(&mut report, "unpack ok\n"),
    }
    for c in commands {
        let line = match &refused {
            None => format!("ok {}\n", c.name),
            Some((name, why)) if name.as_ref().is_none_or(|n| *n == c.name) => {
                format!("ng {} {why}\n", c.name)
            }
            Some(_) => format!("ng {} atomic push failed\n", c.name),
        };
        pkt(&mut report, line);
    }
    flush(&mut report);
    report
}

/// `POST /git-receive-pack`
pub fn receive_pack(daemon: &Daemon, mut data: &[u8]) -> Result<Response> {
    const SERVICE: &str = "git-receive-pack";
    let (mut commands, mut caps) = (Vec::new(), String::new());
    while !data.is_empty() {
        let Some(line) = next_pkt(&mut data)? else { break };
        let (line, offered) = match line.iter().position(|&b| b == 0) {
            Some(nul) => (&line[..nul], text(&line[nul + 1..])?),
            None => (line, ""),
        };
        caps.push_str(offered);
        let line = text(line)?;
        // A shallow client names its boundary before the commands.
        if line.starts_with("shallow ") {
            continue;
        }
        let mut words = line.splitn(3, ' ');
        let (Some(old), Some(new), Some(name)) = (words.next(), words.next(), words.next()) else {
            return Err(Error::usage("bad update command"));
        };
        commands.push(Command {
            old: command_oid(old)?,
            new: command_oid(new)?,
            name: name.into(),
        });
    }
    if commands.is_empty() {
        return Ok(result(SERVICE, Vec::new()));
    }

    let atomic = caps.split(' ').any(|c| c == "atomic");
    let statuses = daemon.write(|repo| {
        if atomic {
            return Ok(atomic_push(repo, &commands, data));
        }
        // One write batch: the whole pack is stored, or none of it.
        let unpacked = if data.is_empty() { Ok(()) } else { repo.ingest_pack(Algo::Sha1, data) };
        let unpacked = unpacked.map_err(|e| match e.code {
            EXIT_CLOSURE => Error::new(EXIT_CLOSURE, format!("missing object: {e}")),
            _ => e,
        });
        let unpacked = unpacked.and_then(|()| {
            for new in commands.iter().filter_map(|c| c.new) {
                if !repo.contains(&new)? {
                    return Err(Error::new(EXIT_CLOSURE, format!("missing object {new}")));
                }
            }
            Ok(())
        });
        let mut report = Vec::new();
        pkt(
            &mut report,
            match &unpacked {
                Ok(_) => "unpack ok\n".to_string(),
                Err(e) => format!("unpack {}\n", one_line(e)),
            },
        );
        // One flush for all the refs.
        repo.deferred(|repo| {
            for c in &commands {
                let outcome = match &unpacked {
                    // Only what is advertised can be pushed.
                    Ok(_) if !pushable(&c.name) => {
                        Err(Error::usage("only heads and tags may be pushed"))
                    }
                    Ok(_) => daemon.update_ref(repo, &c.name, c.new, Some(c.old)),
                    Err(_) => Err(Error::usage("unpacker error")),
                };
                pkt(
                    &mut report,
                    match outcome {
                        Ok(()) => format!("ok {}\n", c.name),
                        Err(e) => format!("ng {} {}\n", c.name, one_line(&e)),
                    },
                );
            }
            Ok(())
        })?;
        flush(&mut report);
        Ok(report)
    })?;
    let mut out = Vec::new();
    if caps.split(' ').any(|c| c == "side-band-64k") {
        banded(&mut out, &statuses);
    } else {
        out = statuses;
    }
    Ok(result(SERVICE, out))
}
