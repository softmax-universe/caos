//! `rocaos replicate`: incremental store-to-store replication (`docs/STORE_REPLICATION.md`).
//!
//! Either side is a local store or a `rocaos serve`; both answer the same [`proto::Request`]s, so
//! one cycle reads the two ref maps, sends the destination only the objects it says it lacks
//! (Pack v2), and then changes all refs under compare-and-swap.

mod http;
pub mod proto;
pub mod serve;
mod workspaces;

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::PathBuf,
};

use crate::{
    json::Json,
    object::{Algo, Oid},
    repo::{Repo, Snapshot},
    sync::rpc,
    Error, Result, EXIT_CORRUPTION,
};
use proto::{decode_items, decode_oids, Item, Request, State, Update};

/// Ids asked for in one fetch.
const FETCH_IDS: usize = 10_000;

/// One side of a replication.
pub enum Endpoint {
    /// A store directory, locked only for the duration of each request.
    Local(PathBuf),
    Http { address: String, token: Option<String> },
}

impl Endpoint {
    /// `rocaos:///path`, a path, `http://host:port` or `rocaos://host:port`.
    pub fn parse(url: &str, token: Option<&str>) -> Result<Endpoint> {
        let server = url.strip_prefix("http://").or_else(|| {
            url.strip_prefix("rocaos://").filter(|r| !r.starts_with(['/', '.']))
        });
        if let Some(address) = server {
            let address = address.trim_end_matches('/');
            if address.is_empty() || address.contains(['/', '@', '\r', '\n', ' ']) {
                return Err(Error::usage("a server is http://host:port"));
            }
            let token = token.map(str::to_string);
            return Ok(Endpoint::Http { address: address.into(), token });
        }
        let path = url.strip_prefix("rocaos://").unwrap_or(url);
        if path.is_empty() || path.contains("://") {
            return Err(Error::usage(format!("not a store or server: {url:?}")));
        }
        Ok(Endpoint::Local(path.into()))
    }

    fn call(&self, request: &Request) -> Result<Vec<u8>> {
        let dir = match self {
            Endpoint::Http { address, token } => {
                let reply =
                    http::post(address, token.as_deref(), "/replicate", &request.encode())?;
                return rpc::decode_reply(reply);
            }
            Endpoint::Local(dir) => dir,
        };
        // Reading objects does not need the lock.
        if matches!(request, Request::Plan { .. } | Request::Fetch { .. }) {
            if let Some(answer) = serve::read(&Snapshot::open(dir)?, request) {
                return answer;
            }
        }
        let mut repo = Repo::open(dir)?;
        let answer = serve::handle(&mut repo, request)?;
        let wrote = matches!(
            request,
            Request::Store { .. } | Request::Update { .. } | Request::Workspace { .. }
        );
        repo.close(wrote)?;
        Ok(answer)
    }

    /// A request of `rocaos sync`, which reads workspaces.
    fn sync(&self, request: &rpc::Request) -> Result<Vec<u8>> {
        match self {
            Endpoint::Http { address, token } => {
                let body = request.encode()?;
                rpc::decode_reply(http::post(address, token.as_deref(), "/sync", &body)?)
            }
            Endpoint::Local(dir) => rpc::handle(&mut Repo::open(dir)?, request),
        }
    }

    /// Verifies every byte of the store without stopping its writer.
    fn scrub(&self) -> Result<()> {
        let clean = match self {
            Endpoint::Local(dir) => rocaos::scrub_dir(dir)?.is_clean(),
            Endpoint::Http { address, token } => {
                let reply = http::post(address, token.as_deref(), "/admin/scrub", &[])?;
                let json = Json::parse(&String::from_utf8_lossy(&reply));
                json.as_ref().and_then(|j| j.get("ok")) == Some(&Json::Bool(true))
            }
        };
        if clean {
            Ok(())
        } else {
            Err(Error::new(EXIT_CORRUPTION, "corruption: the replica's scrub found damage"))
        }
    }

    fn missing(&self, oids: Vec<Oid>) -> Result<Vec<Oid>> {
        if oids.is_empty() {
            return Ok(oids);
        }
        decode_oids(&self.call(&Request::Missing { oids })?)
    }
}

#[derive(Debug, Default)]
pub struct Options {
    /// Only refs whose name starts with this are copied or deleted.
    pub prefix: String,
    pub delete_missing: bool,
    pub workspaces: bool,
    /// Workspaces to mirror that the source may not have on record.
    pub named: Vec<String>,
    pub verify: bool,
}

/// What one cycle did.
#[derive(Debug, Default)]
pub struct Report {
    pub refs_updated: u64,
    pub refs_deleted: u64,
    pub objects_sent: u64,
    /// Bytes of the packs sent to the destination.
    pub pack_bytes: u64,
    pub workspaces_updated: u64,
    pub workspace_leaves: u64,
    /// SHA-256 workspaces, which are not mirrored.
    pub workspaces_skipped: u64,
}

impl Report {
    pub fn fields(&self) -> [(&'static str, u64); 7] {
        [
            ("refs_updated", self.refs_updated),
            ("refs_deleted", self.refs_deleted),
            ("objects_sent", self.objects_sent),
            ("pack_bytes", self.pack_bytes),
            ("workspaces_updated", self.workspaces_updated),
            ("workspace_leaves", self.workspace_leaves),
            ("workspaces_skipped", self.workspaces_skipped),
        ]
    }
}

/// Copies those of `items` (one namespace, dependencies first) that the destination lacks.
fn transfer(src: &Endpoint, dst: &Endpoint, items: Vec<Item>, report: &mut Report) -> Result<()> {
    let lacking = dst.missing(items.iter().map(|i| i.oid).collect())?;
    let lacking: HashSet<Oid> = lacking.into_iter().collect();
    let need: Vec<Item> = items.into_iter().filter(|i| lacking.contains(&i.oid)).collect();
    let mut done = 0;
    while done < need.len() {
        let algo = need[done].oid.algo();
        let batch = need[done..need.len().min(done + FETCH_IDS)].to_vec();
        let asked = batch.len();
        let mut reply = src.call(&Request::Fetch { items: batch })?;
        let count = reply.get(..4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes);
        let count = count.map(|n| n as usize).filter(|&n| n > 0 && n <= asked);
        let count = count.ok_or_else(|| Error::io("bad fetch reply"))?;
        let pack = reply.split_off(4);
        report.objects_sent += count as u64;
        report.pack_bytes += pack.len() as u64;
        dst.call(&Request::Store { algo, pack })?;
        done += count;
    }
    Ok(())
}

/// Copies the closure of `wants` less what `haves` implies.
fn replicate_objects(
    src: &Endpoint,
    dst: &Endpoint,
    wants: Vec<Oid>,
    haves: Vec<Oid>,
    report: &mut Report,
) -> Result<()> {
    let wants = dst.missing(wants)?;
    if wants.is_empty() {
        return Ok(());
    }
    let plan = decode_items(&src.call(&Request::Plan { wants, haves })?)?;
    transfer(src, dst, plan, report)
}

fn state(end: &Endpoint, workspaces: bool, extra: &[String]) -> Result<State> {
    let request = Request::State { workspaces, extra: extra.to_vec() };
    State::decode(&end.call(&request)?)
}

/// Makes a local destination store if there is none, and refuses a store replicating itself.
pub fn prepare(src: &Endpoint, dst: &Endpoint) -> Result<()> {
    let Endpoint::Local(to) = dst else { return Ok(()) };
    if let Endpoint::Local(from) = src {
        if !crate::repo::is_store(from) {
            return Err(Error::not_found(format!("not a RoCAOS store: {}", from.display())));
        }
        if std::fs::canonicalize(from).ok() == std::fs::canonicalize(to).ok() {
            return Err(Error::usage("source and destination are the same store"));
        }
    }
    Repo::open_or_create(to)?.close(false)
}

/// One replication cycle.
pub fn cycle(src: &Endpoint, dst: &Endpoint, options: &Options) -> Result<Report> {
    let mut report = Report::default();
    let theirs = state(src, options.workspaces, &options.named)?;
    let ours = state(dst, options.workspaces, &options.named)?;
    let keyed = |refs: &[(String, Oid)]| -> BTreeMap<(u8, String), Oid> {
        refs.iter()
            .filter(|(name, _)| name.starts_with(&options.prefix))
            .map(|(name, oid)| ((oid.algo() as u8, name.clone()), *oid))
            .collect()
    };
    let (source, mine) = (keyed(&theirs.refs), keyed(&ours.refs));
    let mut updates: Vec<Update> = source
        .iter()
        .filter(|(key, new)| mine.get(key) != Some(new))
        .map(|(key, &new)| Update {
            name: key.1.clone(),
            old: mine.get(key).copied(),
            new: Some(new),
        })
        .collect();
    for algo in Algo::ALL {
        let mut seen = BTreeSet::new();
        let wants = updates
            .iter()
            .filter_map(|u| u.new)
            .filter(|o| o.algo() == algo && seen.insert(o.to_string()))
            .collect();
        let haves = ours.refs.iter().map(|r| r.1).filter(|o| o.algo() == algo).collect();
        replicate_objects(src, dst, wants, haves, &mut report)?;
    }
    if options.workspaces {
        workspaces::mirror(src, dst, &theirs, &ours, &options.named, &mut report)?;
    }
    report.refs_updated = updates.len() as u64;
    if options.delete_missing {
        for (key, &old) in mine.iter().filter(|(key, _)| !source.contains_key(key)) {
            updates.push(Update { name: key.1.clone(), old: Some(old), new: None });
            report.refs_deleted += 1;
        }
    }
    let heads: Vec<(Algo, String)> = theirs
        .heads
        .iter()
        .filter(|head| !ours.heads.contains(head))
        .filter(|(algo, name)| source.contains_key(&(*algo as u8, name.clone())))
        .cloned()
        .collect();
    if !updates.is_empty() || !heads.is_empty() {
        dst.call(&Request::Update { updates, heads })?;
    }
    if options.verify {
        dst.scrub()?;
    }
    Ok(report)
}
