//! `hash-object`, `cat-file`, `refs`, `export-pack` and `import-pack`.

use rocaos_cli::{
    object::{self, Algo, Kind, Oid},
    pack,
    repo::{self, Objects, Repo, Snapshot},
    Error, Result, EXIT_CLOSURE,
};

use super::{emit, json_string, line, path, read_input, write_output, Args};

pub fn hash_object(args: &Args) -> Result<()> {
    args.allow(&["-t", "-w"])?;
    let [dir, file] = args.exactly(1)?;
    let kind = Kind::parse(&args.value::<String>("-t")?.unwrap_or_else(|| "blob".into()))?;
    let body = read_input(file)?;
    let oid = if args.has("-w") {
        let mut repo = Repo::open(path(dir))?;
        let oid = repo.put(args.algo(), kind, &body)?;
        repo.close(false)?;
        oid
    } else {
        object::hash(args.algo(), kind, &body)
    };
    line(oid)
}

pub fn cat_file(args: &Args) -> Result<()> {
    args.allow(&["-t", "-s", "-p", "--raw"])?;
    let [dir, id] = args.exactly(1)?;
    let modes: Vec<&str> =
        ["-t", "-s", "-p", "--raw"].into_iter().filter(|m| args.has(m)).collect();
    let [mode] = modes[..] else {
        return Err(Error::usage("cat-file needs exactly one of -t, -s, -p, --raw"));
    };
    let oid = Oid::parse(id)?;
    // The lock is only held to take the snapshot.
    let (kind, body) = Snapshot::open(path(dir))?.get(&oid)?;
    match mode {
        "-t" => line(kind.name()),
        "-s" => line(body.len()),
        "--raw" => emit(&object::frame(kind, &body)),
        _ if kind == Kind::Tree => {
            let mut out = Vec::new();
            for e in object::tree_entries(oid.algo(), &body)? {
                let kind = match e.mode {
                    "40000" => "tree",
                    "160000" => "commit",
                    _ => "blob",
                };
                out.extend_from_slice(format!("{:0>6} {kind} {}\t", e.mode, e.oid).as_bytes());
                out.extend_from_slice(e.name);
                out.push(b'\n');
            }
            emit(&out)
        }
        _ => emit(&body),
    }
}

/// The namespaces a command looks at.
fn namespaces(args: &Args) -> Vec<Algo> {
    args.algo_flag().map_or_else(|| Algo::ALL.to_vec(), |a| vec![a])
}

/// `""` or all zeros mean "does not exist".
fn expected(old: &str, algo: Algo) -> Result<Option<Oid>> {
    if old.bytes().all(|b| b == b'0') {
        return Ok(None);
    }
    let old = Oid::parse(old)?;
    if old.algo() != algo {
        return Err(Error::usage("old and new ids are from different namespaces"));
    }
    Ok(Some(old))
}

pub fn refs(args: &Args) -> Result<()> {
    args.allow(&["--json"])?;
    let sub = args.positional.get(1).map(String::as_str).unwrap_or_default();
    let rest = args.positional.len().saturating_sub(2);
    match sub {
        "list" => {
            let [dir] = args.exactly(2)?;
            let repo = Repo::open(path(dir))?;
            let mut all = Vec::new();
            for algo in namespaces(args) {
                all.extend(repo.refs(algo)?);
            }
            if args.has("--json") {
                let items: Vec<String> = all
                    .iter()
                    .map(|(name, oid)| {
                        format!(
                            "{{\"name\":{},\"oid\":\"{oid}\",\"format\":\"{}\"}}",
                            json_string(name),
                            oid.algo().name()
                        )
                    })
                    .collect();
                line(format!("[{}]", items.join(",")))
            } else {
                all.iter().try_for_each(|(name, oid)| line(format!("{oid} {name}")))
            }
        }
        "get" => {
            let [dir, name] = args.exactly(2)?;
            let repo = Repo::open(path(dir))?;
            for algo in namespaces(args) {
                if let Some(oid) = repo.get_ref(algo, name)? {
                    return line(oid);
                }
            }
            Err(Error::not_found(format!("ref not found: {name}")))
        }
        "cas" if rest == 3 || rest == 4 => {
            let p = &args.positional;
            let new = Oid::parse(&p[4])?;
            let expect = p.get(5).map(|old| expected(old, new.algo())).transpose()?;
            let mut repo = Repo::open(path(&p[2]))?;
            repo.set_ref(&p[3], new, expect)?;
            repo.close(false)
        }
        "delete" if rest == 2 || rest == 3 => {
            let p = &args.positional;
            let name = &p[3];
            let old = p.get(4).map(|o| Oid::parse(o)).transpose()?;
            let mut repo = Repo::open(path(&p[2]))?;
            let mut algos = old.map_or_else(|| namespaces(args), |o| vec![o.algo()]);
            let mut found = Vec::new();
            for algo in algos.drain(..) {
                if repo.get_ref(algo, name)?.is_some() {
                    found.push(algo);
                }
            }
            let [algo] = found[..] else {
                return Err(if found.is_empty() {
                    Error::not_found(format!("ref not found: {name}"))
                } else {
                    Error::usage(format!("{name} exists in both namespaces; pass --sha1 or --sha256"))
                });
            };
            repo.delete_ref(algo, name, old)?;
            repo.close(false)
        }
        "head" if rest == 1 || rest == 2 => {
            let mut repo = Repo::open(path(&args.positional[2]))?;
            match args.positional.get(3) {
                Some(name) => {
                    repo.set_head(args.algo(), name)?;
                    repo.close(false)
                }
                None => match repo.head_ref(args.algo())? {
                    Some(name) => line(name),
                    None => Err(Error::not_found("no branches")),
                },
            }
        }
        _ => Err(Error::usage("usage: rocaos refs <list|get|cas|delete|head> <store> ...")),
    }
}

pub fn export_pack(args: &Args) -> Result<()> {
    args.allow(&[])?;
    let [_, dir, out, ids @ ..] = args.positional.as_slice() else {
        return Err(Error::usage("usage: rocaos export-pack <store> <out.pack> <root_oid>..."));
    };
    let roots = ids.iter().map(|id| Oid::parse(id)).collect::<Result<Vec<_>>>()?;
    let Some(algo) = roots.first().map(Oid::algo) else {
        return Err(Error::usage("export-pack needs at least one root id"));
    };
    if roots.iter().any(|r| r.algo() != algo) {
        return Err(Error::usage("roots are from different namespaces"));
    }
    let repo = Repo::open(path(dir))?;
    let mut tagged = false;
    for root in &roots {
        tagged |= repo.get(root)?.0 == Kind::Tag;
    }
    // The engine's exporter reuses stored deltas but knows no tags.
    let mut objects = Vec::new();
    // A shallow store is walked for its boundary, a tagged export for its objects.
    let boundary = if tagged || repo.shallow() {
        repo::walk(&repo, &roots, |_| Ok(false), |_, kind, body| {
            if tagged {
                objects.push((kind, body));
            }
            Ok(())
        })?
    } else {
        Default::default()
    };
    let data = if tagged {
        pack::write(algo, &objects)
    } else {
        match algo {
            Algo::Sha1 => repo.store().export_pack_v2(
                &roots.iter().filter_map(sha1).collect::<Vec<_>>(),
            )?,
            Algo::Sha256 => repo.store().export_pack_v2(
                &roots.iter().filter_map(sha256).collect::<Vec<_>>(),
            )?,
        }
    };
    write_output(out, &data)?;
    if !boundary.is_empty() {
        // What `.git/shallow` needs before `git index-pack --strict` accepts the pack.
        let mut lines: Vec<String> = boundary.iter().map(|oid| format!("{oid}\n")).collect();
        lines.sort();
        if out == "-" {
            eprint!("rocaos: shallow boundary commits:\n{}", lines.concat());
        } else {
            write_output(&format!("{out}.shallow"), lines.concat().as_bytes())?;
        }
    }
    Ok(())
}

fn sha1(oid: &Oid) -> Option<rocaos::Sha1Oid> {
    match oid {
        Oid::Sha1(o) => Some(*o),
        Oid::Sha256(_) => None,
    }
}

fn sha256(oid: &Oid) -> Option<rocaos::Sha256Oid> {
    match oid {
        Oid::Sha256(o) => Some(*o),
        Oid::Sha1(_) => None,
    }
}

pub fn import_pack(args: &Args) -> Result<()> {
    args.allow(&[])?;
    let [dir, file] = args.exactly(1)?;
    let data = read_input(file)?;
    let mut repo = Repo::open(path(dir))?;
    // Without a flag the trailing checksum tells the namespace.
    let algo = args.algo_flag().unwrap_or_else(|| {
        let n = data.len().saturating_sub(32);
        if data.len() > 32 && Algo::Sha256.digest(&data[..n]).bytes() == &data[n..] {
            Algo::Sha256
        } else {
            Algo::Sha1
        }
    });
    let pack = pack::read(algo, &data, |id| repo.get(id).ok())?;
    let stored = repo.import(&pack.order, |oid| match pack.objects.get(oid) {
        Some(object) => Ok(object.clone()),
        None => Err(Error::new(EXIT_CLOSURE, format!("object {oid} is in neither pack nor store"))),
    })?;
    repo.close(true)?;
    line(format!("imported {stored} of {} objects", pack.order.len()))
}
