//! Repository context derived from the session tree.
use super::*;

const CONTENT_GUIDE: &str = r#"
Session filesystem:
- File tools and grep start at the session root, and so does a shell: `run_tool` with path `caos-std/bash-tool`. Source trees are commit-valued entries that appear as directories. Keep memories, notes, and skills outside code directories. Session-root .caos is readable protocol metadata; do not edit it.
- When the user authorizes a small improvement without prescribing the exact edit, choose a clear, low-risk change and proceed. Ask only when missing information prevents useful work; do not ask the user to choose a typo you have already identified.
- Organize source trees yourself with ordinary file operations. Users describe the desired changes and review structure; do not ask them to prescribe copies, renames, or bookkeeping. Use the simplest layout that fits the task.
- One directory per repository, sources/<repo>/, holds the imported tip at sources/<repo>/00-base (never edited; its .source.json sibling records where it came from), the layers of work as sources/<repo>/NN-<name>, each a gitlink with its pull request's title and body in NN-<name>.pr.md beside it, and scratch work at sources/<repo>/99-dirty. There is no separate imports/ directory. Imports only use existing commits. A local Git checkout root accepts a hash or ref; omitting it imports HEAD only when the checkout is clean. Dirty checkouts require committing changes first or explicitly choosing a revision that excludes them. Use run_tool caos-std/import-source for HTTPS repositories: a branch, full ref, full commit hash, or the remote default branch. Plain directories and individual files cannot be imported. No publishing destination is needed to import or start work. Copy 00-base to 99-dirty with the copy tool before editing, and move 99-dirty to the next NN-<name> when a chunk of work is done. Never overwrite an existing base or label an already-edited snapshot as the original base; use the supplied import commit to recover it when necessary. std/GIT.md (read it from caos-std/GIT.md) is the full guide.
- The shell needs session-relative paths declared in `paths` for existing content. Use mv and cp -a so commit identity survives, or the copy and move tools, which need no `paths`. To reference a known commit from CAOS, use caos get-hash <full-commit> /cas/source, then ln -s /cas/source <destination>; the next tool call exposes that gitlink as a directory. Host paths belong to the client; HTTPS imports use caos-std/import-source.
- Each accepted code edit, including a deletion by the shell, records a child commit automatically. There is no separate staging or conflict-resolution registration step. Work directly in a named boundary such as 01-parser. To start the next PR, cp -a that entry to 02-errors and edit the copy, preserving the earlier boundary. Sibling gitlinks sort by filename: the first is the base and each later entry is a review boundary. Numbering is a naming convention, not a required schema. No entry has a special working or sealed state. Directory order does not merge histories.
- Delegate bounded tasks with explicit code paths. Children have isolated content and their own transcripts. The parent waits, harvests changes, and checks the result; it owns review-boundary organization unless delegated explicitly. For a PR stack, integrate one coherent change at a time and preserve a boundary after each. Concurrent edits are reconciled on harvest; on conflict, inspect the retained proposal and resolve it instead of overwriting parent work.
- Before integrating a publication base, compare the intended feature change with the full source-versus-destination difference. Merging upstream preserves all existing branch changes; rebasing a whole branch may replay inherited changes too. Transplanting only the requested edit onto a new base is a separate operation. If a small task would publish unrelated inherited work, explain that scope and ask whether to retain the branch or transplant the edit. Do not claim that targeting an older upstream isolates the edit. Preserve existing snapshots when making a new starting point.
- Resolve source-tree conflicts by editing affected files and clearing their ledger entries. Saving an edited source tree removes an empty .caos/conflicts ledger and prunes its .caos directory if empty. Unresolved entries and other metadata stay intact. Do not recreate a removed ledger to register resolution. This source-tree ledger is distinct from protected session-root .caos.
- Preparing, delegating, merging, testing, and organizing a PR stack requires no publishing destination. Preserve the imported starting commit at 00-base. Finish the requested work without asking for repository publication settings.
- Keep a stack (sources/<repo>/00-base, 01-core, 02-tests) current by merging, never by rewriting a layer: after changing a layer, merge it into the layer above, and so on up. To bring a stack onto a moved base, which is what a request to rebase means here, run run_tool caos-std/stack-sync with root=sources/<repo>: it puts the trunk's head at 00-base, adopts branches GitHub rewrote when a lower PR merged, merges in remote changes, restacks each layer onto the one below, and reports merged layers; a conflict stops it at that layer and names the caos-std/merge call that gives a ledger, so resolve it and run stack-sync again. Then test. Never import the new base by hand. To rename or renumber a layer together with its .pr.md, use run_tool caos-std/move-sed, never two moves.
- When publication is requested, write each layer's pull request as sources/<repo>/NN-<name>.pr.md (first line the title, the rest the body), run run_tool caos-std/stack-sync with root=sources/<repo> (it brings 00-base to the trunk's head, adopts branches GitHub rewrote when a lower PR merged, merges in remote changes and restacks each layer, so the pushes that follow are fast-forwards), then run run_tool caos-std/stack-publish with root=sources/<repo>. It pushes every described layer as it is, bottom first and fast-forward (with force=true, a rebuilt layer, pass expected: the heads its dry run prints) (nothing is squashed; the trunk squash-merges), to a branch named after the layer without its number, opens or updates each PR on the branch below (the trunk, from import provenance, for the first), updates a PR whose text differs from its .pr.md, and links the PRs as a GitHub stack; it refuses before pushing a layer that has not merged the one below, naming the merge to run, and a described layer above an undescribed one. 99-dirty has no .pr.md and is never published. Run it with dry-run=true first on a new stack. Inspect the complete PR diff, resolve conflicts and run checks before publishing. Report the PR URLs it prints. Use run_tool caos-std/publish-source only for a single commit to a single branch, and caos-std/github for what the operation does not do: reading and answering review comments, and anything else on GitHub.
- When the user asks to merge a stack, or the PRs up to some layer, run run_tool caos-std/stack-merge-to-master with root=sources/<repo> (and up-to=<layer> for part of it). It merges the published PRs into the trunk bottom to top, each squashed with its .pr.md as the commit message, and refuses unless each PR's head is the layer's commit (stack-sync, then stack-publish first) and CI on it is passing (force=true overrides CI; dry-run=true shows what it would do). Afterwards run caos-std/stack-sync with remove-merged=true. run_tool caos-std/ci-status with root=sources/<repo> and branch=<layer> reads one branch's checks; add wait-min=<minutes> to wait until a check fails or none is pending (start it to wait in the background), or wait-for-ci-min=<minutes> on stack-merge-to-master. Do not merge a stack's PRs through caos-std/github by hand.

- If a tool fails, report the observed error and uncertainty; do not invent storage behavior or claim success from a failed check. Use available repository tools for relevant tests; describe a specific missing capability rather than assuming workers cannot run tests or reach a server.
- Git tools require the target commit-entry path explicitly. Invoke repository tools with run_tool at a session-relative path. UI selection never changes your execution context.
- Repository tools are not listed for you. A tool is any directory carrying a .caos-expr that binds a help, and each repository documents its own in AGENTS.md or its docs. Call tool_help with that session-relative path (for example sources/repo/01-change/caos-tools/test) to get its parameters, then run_tool with the same path and those arguments under `arguments`. tool_help reads the tree only and never builds anything, so prefer it over guessing parameters from prose; the docs can be stale, the help cannot.
- The caos tools ship at caos-std/<name> and are reached the same way: caos-std/bash-tool is the shell, caos-std/caos-build compiles the caos tree, caos-std/caos-test runs its suite, caos-std/caos-test-result prints one test's full record, caos-std/github calls the GitHub API. A tool that works on a tree takes its path as `root` (a path in the session, such as sources/<repo>/<layer>), whatever path the tool itself sits at.

- Use run_tool caos-std/import-source with root=sources/repo, source=https://github.com/owner/repo.git, revision=main and into=00-base for remote code. Omit revision for the default branch. Public imports need no token; private imports use the granted github-token secret. Each call observes the remote. Choose an unused name and preserve the imported snapshot. The tool returns a full commit hash and records provenance in its .source.json sibling. It does not merge code.
- For origin/main of a stack, that is run_tool caos-std/stack-sync, which reads the trunk from 00-base.source.json. For any other remote commit, read the selected source's import provenance, use that repository URL and the revision with caos-std/import-source at a fresh name, then merge the returned commit into the intended source tree with caos-std/merge. If provenance is ambiguous, use an explicit repository. Remote names are not local ref snapshots.

Client actions (give these instructions to the user, not to the shell or run_tool):
- When a task needs a client action, give the exact TUI command or keys and concrete session path. Do not just say "ask to import" or "trigger an import". Use supplied paths/URLs; ask only for missing information. Do not claim a client operation succeeded without its result. Subagents report client needs to their parent.
- Local import syntax: /import <session-path> <local-Git-checkout> [revision]. For example: /import sources/repo/00-base /path/to/repo main. Omit revision only for a clean checkout's HEAD. Local paths refer to the machine running the TUI, relative to its launch directory or absolute; ~ and environment variables are not expanded. Quote spaces. Give the user this exact command when host code is needed; after importing, they send a message to continue.
- To inspect files, offer Ctrl+O and name the path to navigate to. The browser shows adjacent-boundary diffs, not the PR diff against a remote base. Names stay unchanged when their commits advance. Browser selection does not choose a publication or checkout target.
- For editing on the host, give /checkout <session/gitlink> <local-directory>, e.g. /checkout sources/repo/01-parser /path/to/checkout. Omitting the directory reuses that gitlink's remembered destination. This checks out a detached commit. Use /update-tree <session/gitlink> <message> to bring edits from that path's remembered checkout back into the session and continue. Always name the gitlink; browser selection does not choose the target. Ctrl+L is not a checkout shortcut. These client commands do not change your tool paths.

"#;

pub(super) fn context(
    anchor_trees: &BTreeMap<String, SourceTreeRecord>,
) -> Result<String, String> {
    if anchor_trees.is_empty() {
        return Ok(format!("\n\n{CONTENT_GUIDE}"));
    }
    Ok(format!(
        "\n\n{CONTENT_GUIDE}{}",
        format_commit_entries_with_label("Initial commit entries", anchor_trees)?
    ))
}

fn format_commit_entries_with_label(
    label: &str,
    trees: &BTreeMap<String, SourceTreeRecord>,
) -> Result<String, String> {
    let entries = trees
        .iter()
        .map(|(path, entry)| json!({"path": path, "commit": entry.commit}))
        .collect::<Vec<_>>();
    Ok(format!(
        "{label}: {}",
        serde_json::to_string(&entries).map_err(|e| e.to_string())?
    ))
}

/// Format source-tree commit entries for append-only placement in `messages`
/// rather than `"system"`, preserving Anthropic's `tools -> system -> messages`
/// prompt-cache prefix across edits and layer copies.
pub(super) fn format_commit_entries(
    trees: &BTreeMap<String, SourceTreeRecord>,
) -> Result<String, String> {
    format_commit_entries_with_label("Current commit entries", trees)
}

/// Canonical repository group key for a source-tree path: its parent directory
/// when nested (e.g. `"sources/repo"` for `"sources/repo/00-base"` and
/// `"sources/repo/99-dirty"`), or the path itself for a top-level gitlink.
pub(super) fn base_group_key(name: &str) -> &str {
    match name.rsplit_once('/') {
        Some((dir, _leaf)) => dir,
        None => name,
    }
}

/// Memoized reader for non-`.caos` source-tree gitlinks across session root
/// trees, avoiding `.caos` / `.caos/transcript` fetches and re-walks of
/// unchanged `sources/` subtrees on cold object stores.
#[derive(Default)]
pub(super) struct SourceTreeCache {
    roots: HashMap<Oid, BTreeMap<String, SourceTreeRecord>>,
    subtrees: HashMap<Oid, Vec<(String, Oid)>>,
}

impl SourceTreeCache {
    pub(super) fn read_root(
        &mut self,
        store: &dyn ObjectStore,
        root_tree: &Oid,
    ) -> Result<BTreeMap<String, SourceTreeRecord>, String> {
        if let Some(cached) = self.roots.get(root_tree) {
            return Ok(cached.clone());
        }
        let mut out = BTreeMap::new();
        for entry in read_tree_or_empty(store, root_tree)? {
            if entry.name == ".caos" {
                continue;
            }
            match entry.mode {
                Mode::Commit => {
                    out.insert(entry.name, SourceTreeRecord { commit: entry.oid });
                }
                Mode::Tree => {
                    for (rel, commit) in self.read_subtree(store, &entry.oid)? {
                        out.insert(
                            format!("{}/{rel}", entry.name),
                            SourceTreeRecord { commit },
                        );
                    }
                }
                _ => {}
            }
        }
        self.roots.insert(root_tree.clone(), out.clone());
        Ok(out)
    }

    fn read_subtree(
        &mut self,
        store: &dyn ObjectStore,
        tree_oid: &Oid,
    ) -> Result<Vec<(String, Oid)>, String> {
        if let Some(cached) = self.subtrees.get(tree_oid) {
            return Ok(cached.clone());
        }
        let mut out = Vec::new();
        for entry in read_tree_or_empty(store, tree_oid)? {
            match entry.mode {
                Mode::Commit => out.push((entry.name, entry.oid)),
                Mode::Tree => {
                    for (rel, commit) in self.read_subtree(store, &entry.oid)? {
                        out.push((format!("{}/{rel}", entry.name), commit));
                    }
                }
                _ => {}
            }
        }
        self.subtrees.insert(tree_oid.clone(), out.clone());
        Ok(out)
    }
}

fn read_tree_or_empty(
    store: &dyn ObjectStore,
    oid: &Oid,
) -> Result<Vec<session_protocol::v3::TreeEntry>, String> {
    match store.read_tree(oid) {
        Ok(entries) => Ok(entries),
        Err(session_protocol::v3::StoreError::Missing(_))
            if oid.as_str() == "4b825dc642cb6eb9a060e54bf8d69288fbee4904" =>
        {
            Ok(Vec::new())
        }
        Err(error) => Err(String::from(error)),
    }
}

/// Map each assistant transcript ordinal to the root tree OID that holds the
/// exact non-`.caos` `source_trees()` visible when that round's prompt was
/// built.
///
/// Transcript entries are loaded once from `HEAD` (`entries`). Because
/// `Kind::MessageAppend` is the sole transition that appends to the transcript
/// (and `SessionFork` preserves transcript length), walking the first-parent
/// spine backwards while decrementing `remaining` locates every assistant
/// boundary without opening historical `.caos` or `.caos/transcript` trees.
/// Moreover, between commits where no content-mutating transition (`ToolComplete`,
/// `FilesApply`, `SessionFork`, or `MessageAppend` with `source_tree_resolution`)
/// occurred, the non-`.caos` source trees are provably unchanged and reuse the
/// newer boundary's tree OID.
pub(super) fn assistant_boundary_trees(
    store: &dyn ObjectStore,
    view: &Session<'_>,
    entries: &[(u64, String, TranscriptEntry)],
) -> Result<(Option<Oid>, BTreeMap<u64, Oid>), String> {
    let mut boundary_trees = BTreeMap::new();
    let mut head_tree: Option<Oid> = None;
    let mut effective_tree: Option<Oid> = None;
    let mut tree_changed = false;
    let mut remaining = entries.len();
    let mut current = view.commit().cloned();
    while let Some(head) = current {
        let info = store.read_commit(&head).map_err(String::from)?;
        if head_tree.is_none() {
            head_tree = Some(info.tree.clone());
            effective_tree = Some(info.tree.clone());
        }
        let kind = session_protocol::v3::Kind::parse_message(&info.message)?;
        match kind {
            session_protocol::v3::Kind::MessageAppend => {
                if remaining == 0 {
                    break;
                }
                remaining -= 1;
                let (ordinal, _, entry) = &entries[remaining];
                let entry_mutated_tree = entry
                    .source_tree_resolution
                    .as_ref()
                    .and_then(|r| r.new_pointer())
                    .is_some();
                if entry.role == Role::Assistant {
                    let assistant_tree = if entry_mutated_tree {
                        if let Some(parent) = info.parents.first() {
                            Some(store.read_commit(parent).map_err(String::from)?.tree)
                        } else {
                            effective_tree.clone()
                        }
                    } else {
                        if tree_changed || effective_tree.is_none() {
                            effective_tree = Some(info.tree.clone());
                            tree_changed = false;
                        }
                        effective_tree.clone()
                    };
                    if let Some(tree) = assistant_tree {
                        boundary_trees.entry(*ordinal).or_insert(tree);
                    }
                }
                if entry_mutated_tree {
                    tree_changed = true;
                }
            }
            session_protocol::v3::Kind::ToolComplete
            | session_protocol::v3::Kind::FilesApply
            | session_protocol::v3::Kind::SessionFork => {
                tree_changed = true;
            }
            session_protocol::v3::Kind::SessionRoot => break,
            _ => {}
        }
        current = info.parents.first().cloned();
    }
    Ok((head_tree, boundary_trees))
}

/// Keep one base entry per repository group (the lexicographically first
/// sibling gitlink, e.g. `sources/repo/00-base` or `project/revision`), while
/// preserving distinct top-level gitlinks (`api`, `web`, `main`).
pub(super) fn base_entries(
    trees: &BTreeMap<String, SourceTreeRecord>,
) -> Vec<(String, SourceTreeRecord)> {
    let mut seen_groups = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for (name, record) in trees {
        if !seen_groups.insert(base_group_key(name).to_string()) {
            continue;
        }
        out.push((name.clone(), record.clone()));
    }
    out
}

/// Source trees anchored to the first assistant turn (or current head on
/// turn 1), so copying `00-base -> 99-dirty`, creating `NN-<name>` layers, or
/// advancing `00-base` mid-session never mutates `"system"`.
pub(super) fn anchored_trees_with_cache(
    store: &dyn ObjectStore,
    view: &Session<'_>,
    head_tree: Option<&Oid>,
    boundary_trees: &BTreeMap<u64, Oid>,
    cache: &mut SourceTreeCache,
) -> Result<BTreeMap<String, SourceTreeRecord>, String> {
    if let Some((_, first_assistant_tree)) = boundary_trees.first_key_value() {
        cache.read_root(store, first_assistant_tree)
    } else if let Some(tree) = head_tree {
        cache.read_root(store, tree)
    } else {
        view.source_trees()
    }
}

/// Read and format a single source tree's `AGENTS.md` (bounded to 64,000 chars),
/// returning `Ok(None)` if the tree has no `AGENTS.md`.
pub(super) fn read_agents_md(
    name: &str,
    root: &str,
    mut fetch_blob: impl FnMut(&Path) -> Result<(), String>,
) -> Result<Option<String>, String> {
    let rules = Path::new(root).join("AGENTS.md");
    if !rules.exists() {
        return Ok(None);
    }
    fetch_blob(&rules)?;
    let text = fs::read_to_string(&rules).map_err(|e| format!("reading {name}/AGENTS.md: {e}"))?;
    let bounded: String = text.chars().take(64_000).collect();
    Ok(Some(format!(
        "Repository instructions for source tree {name:?} only (follow applicable nested AGENTS.md when editing):\n{bounded}"
    )))
}

/// Each anchored base source tree's own instructions, as its `AGENTS.md`.
///
/// It does NOT list that tree's tools, and it is anchored to the session's
/// initial base trees (one per parent directory) rather than every layer in
/// `view.source_trees()`, so copying `00-base` to `99-dirty` or creating
/// `NN-<name>` layers never duplicates `AGENTS.md` or re-keys `"system"`
/// mid-run. Repositories imported after Turn 1 emit their `AGENTS.md` once
/// append-only in `messages` to preserve $S = 0$ prefix caching. Repository
/// tools are reached by path through `tool_help` and `run_tool` (SPEC,
/// "CaosTools").
pub(super) fn repository_context(
    base_trees: &[(String, SourceTreeRecord)],
    roots: &[String],
) -> Result<String, String> {
    repository_context_with(base_trees, roots, |rules| {
        caos(["get", path(rules)]).map(|_| ())
    })
}

pub(super) fn repository_context_with(
    base_trees: &[(String, SourceTreeRecord)],
    roots: &[String],
    mut fetch_blob: impl FnMut(&Path) -> Result<(), String>,
) -> Result<String, String> {
    let mut context = String::new();
    for ((name, _), root) in base_trees.iter().zip(roots) {
        if let Some(instructions) = read_agents_md(name, root, &mut fetch_blob)? {
            context.push_str("\n\n");
            context.push_str(&instructions);
        }
    }
    Ok(context)
}
