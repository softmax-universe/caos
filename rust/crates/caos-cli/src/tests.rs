use super::*;
use session_protocol::v3::validate_spine;

#[test]
fn skip_warnings_print_once_per_message() {
    assert!(first_skip_warning("skip-warning-test: message one"));
    assert!(!first_skip_warning("skip-warning-test: message one"));
    assert!(first_skip_warning("skip-warning-test: message two"));
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

// A push or fetch may detach `git maintenance run --auto`, and git 2.54's
// geometric-repack ignores every gc knob; a detached repack still writing
// pack files makes the fixture's `remove_dir_all` fail with "Directory not
// empty" on the CI runner. Refuse background maintenance in every fixture
// repo, as the server does for its own.
fn no_background_maintenance(dir: &std::path::Path) {
    for (key, value) in [
        ("gc.auto", "0"),
        ("receive.autogc", "false"),
        ("maintenance.auto", "false"),
        ("maintenance.geometric-repack.enabled", "false"),
    ] {
        git(dir, &["config", key, value]);
    }
}

fn fixture(label: &str) -> (std::path::PathBuf, GitTransport, String) {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "caos-cli-v3-{label}-{}-{unique}",
        std::process::id()
    ));
    let remote = root.join("remote.git");
    let origin = root.join("origin.git");
    let repo = root.join("client");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--quiet", "--bare"]);
    no_background_maintenance(&remote);
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--quiet", "--bare"]);
    no_background_maintenance(&origin);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet", "-b", "main"]);
    no_background_maintenance(&repo);
    git(&repo, &["config", "user.name", "Alice"]);
    git(&repo, &["config", "user.email", "alice@example.com"]);
    git(
        &repo,
        &["remote", "add", caos::CAOS_REMOTE, remote.to_str().unwrap()],
    );
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    std::fs::write(repo.join("source_tree"), "base\n").unwrap();
    git(&repo, &["add", "source_tree"]);
    git(&repo, &["commit", "--quiet", "-m", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let transport = GitTransport::discover(&repo).unwrap();
    (root, transport, base)
}

fn fixture_reference(
    t: &GitTransport,
    id: &str,
    name: &str,
    commit: Option<&str>,
) -> Result<String, String> {
    let commit = commit
        .map(|value| oid(value, "fixture commit"))
        .transpose()?;
    if let Some(commit) = &commit {
        ensure_code_commit(t, &mut open_store(t)?, commit)?;
    }
    append_transition(t, id, &refs::head_ref(id)?, "fixture edit", |_, _| {
        Ok(Step::Mint(Transition::reference(
            name.into(),
            commit.clone(),
        )))
    })
}

fn options(transport: &GitTransport) -> TurnOptions {
    let mut store = open_store(transport).unwrap();
    let mut content = session_protocol::v3::tree::TreeBuilder::from(None);
    content.put_oid(
        "main",
        session_protocol::v3::Mode::Commit,
        oid(&git(transport.work_dir(), &["rev-parse", "HEAD"]), "head").unwrap(),
    );
    TurnOptions {
        username: Some("Alice".into()),
        initial_content: Some(content.build(&mut store).unwrap().to_string()),
        ..Default::default()
    }
}

fn commit_file(transport: &GitTransport, base: &str, contents: &str, message: &str) -> String {
    git(
        transport.work_dir(),
        &["checkout", "--quiet", "--detach", base],
    );
    std::fs::write(transport.work_dir().join("source_tree"), contents).unwrap();
    git(transport.work_dir(), &["add", "source_tree"]);
    git(transport.work_dir(), &["commit", "--quiet", "-m", message]);
    git(transport.work_dir(), &["rev-parse", "HEAD"])
}

fn create_idle_session(transport: &GitTransport, id: &str, base: &str) {
    submit_message_inner_with(
        transport,
        &options(transport),
        id,
        "start",
        false,
        None,
        None,
        |_, _, _, _| Ok(base.to_string()),
    )
    .unwrap();
}

#[test]
fn filesystem_previews_adjacent_boundaries_and_ordinary_content() {
    use session_protocol::v3::tree::{Mode, TreeBuilder};
    let (root, t, base) = fixture("filesystem");
    let repo = t.work_dir();
    std::fs::write(repo.join("source_tree"), "first change\n").unwrap();
    std::fs::write(repo.join("deleted"), "remove me\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "--quiet", "-m", "first"]);
    let first = git(repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("source_tree"), "second change\n").unwrap();
    std::fs::remove_file(repo.join("deleted")).unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "--quiet", "-m", "second"]);
    let second = git(repo, &["rev-parse", "HEAD"]);
    let mut store = open_store(&t).unwrap();
    let mut content = TreeBuilder::from(None);
    for (path, commit) in [
        ("feature/00-base", &base),
        ("feature/01-first", &first),
        ("feature/dirty", &second),
    ] {
        content.put_oid(path, Mode::Commit, oid(commit, "commit").unwrap());
    }
    content.put_oid(
        "memories/note",
        Mode::Blob,
        store.write_blob(b"remember this").unwrap(),
    );
    let tree = content.build(&mut store).unwrap().to_string();
    let rows = filesystem::list(&t, &tree, "feature").unwrap();
    assert_eq!(
        rows.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["dirty", "01-first", "00-base"]
    );
    let preview = filesystem::preview(&t, &tree, "feature").unwrap();
    assert!(preview.title.contains("01-first"));
    assert!(preview.text.contains("-first change"));
    assert!(preview.text.contains("+second change"));
    let file = filesystem::preview(&t, &tree, "feature/dirty/source_tree").unwrap();
    assert!(file.text.contains("+second change"));
    assert!(!file.text.contains("-base"));
    let deleted = filesystem::list(&t, &tree, "feature/dirty").unwrap();
    assert!(deleted
        .iter()
        .any(|e| e.name == "deleted" && e.change == '-'));
    assert!(filesystem::preview(&t, &tree, "feature/dirty/deleted")
        .unwrap()
        .text
        .contains("-remove me"));
    assert_eq!(
        filesystem::preview(&t, &tree, "feature/00-base/source_tree")
            .unwrap()
            .text,
        "base\n"
    );
    assert_eq!(
        filesystem::preview(&t, &tree, "memories/note")
            .unwrap()
            .text,
        "remember this"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn generated_title_parser_is_strict() {
    assert_eq!(
        parse_generated_title("  `Fix parser race`\n").unwrap(),
        "Fix parser race"
    );
    assert!(parse_generated_title("one\ntwo").is_err());
}

#[test]
fn default_titles_are_bounded() {
    assert_eq!(default_title("  one   two "), "one two");
    assert_eq!(default_title(&"x".repeat(100)).chars().count(), 60);
}

#[test]
fn session_refs_are_v3() {
    assert_eq!(
        session_ref("talk-1").unwrap(),
        "refs/caos/v4/sessions/74616c6b2d31/head"
    );
}

#[test]
fn empty_sessions_accept_messages_and_later_attachments() {
    let (root, transport, base) = fixture("empty-launch");
    let options = TurnOptions {
        initial_content: None,
        ..options(&transport)
    };
    let head = create_session(&transport, &options, "empty", "New session").unwrap();
    let load = session_load(&transport, "empty").unwrap().unwrap();
    assert!(load.source_trees.is_empty());
    assert!(create_session(&transport, &options, "empty", "duplicate").is_err());
    submit_message_inner_with(
        &transport,
        &options,
        "empty",
        "plan first",
        false,
        None,
        None,
        |_, _, _, _| Ok(base.clone()),
    )
    .unwrap();
    fixture_reference(&transport, "empty", "code", Some(&base)).unwrap();
    assert_eq!(
        session_load(&transport, "empty")
            .unwrap()
            .unwrap()
            .source_trees
            .len(),
        1
    );
    let store = open_store(&transport).unwrap();
    assert!(spine_contains(
        &store,
        oid(&session_head(&transport, "empty").unwrap().unwrap(), "head").unwrap(),
        &oid(&head, "root").unwrap()
    )
    .unwrap());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn imports_require_commits_and_preserve_git_revisions_and_provenance() {
    use session_protocol::v3::Mode;
    let (root, transport, base) = fixture("attach-host");
    let (other_root, other, other_base) = fixture("attach-other");
    let other_head = commit_file(&other, &other_base, "other repository\n", "other");
    git(
        other.work_dir(),
        &["push", "--quiet", "origin", "HEAD:refs/heads/main"],
    );
    git(
        &other_root.join("origin.git"),
        &["symbolic-ref", "HEAD", "refs/heads/main"],
    );
    create_idle_session(&transport, "attached", &base);
    let repository = other_root.join("origin.git").to_str().unwrap().to_string();
    source_trees::import_source(&transport, "attached", "api", &repository, Some("main")).unwrap();
    let replay = session_load(&transport, "attached")
        .unwrap()
        .unwrap()
        .replay;
    let notice = replay.turns.last().unwrap();
    assert_eq!(notice.role, SessionRole::System);
    assert_eq!(notice.message, format!("Imported at api: {other_head}"));
    assert!(!notice.commit.is_empty());
    let local_head = commit_file(&other, &other_head, "unpushed work\n", "local work");
    assert_eq!(
        source_trees::import_source(
            &transport,
            "attached",
            "clean",
            other.work_dir().to_str().unwrap(),
            None
        )
        .unwrap(),
        local_head
    );
    // Linked worktrees have a .git file rather than a .git directory.
    let linked = other_root.join("linked");
    git(
        other.work_dir(),
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ],
    );
    assert_eq!(
        source_trees::import_source(
            &transport,
            "attached",
            "linked",
            linked.to_str().unwrap(),
            None
        )
        .unwrap(),
        local_head
    );
    std::fs::write(other.work_dir().join("source_tree"), "uncommitted work\n").unwrap();
    std::fs::write(other.work_dir().join(".git/info/exclude"), "local-only\n").unwrap();
    std::fs::write(other.work_dir().join("local-only"), "not imported").unwrap();
    std::fs::create_dir(other.work_dir().join("src")).unwrap();
    std::fs::write(other.work_dir().join("src/public.txt"), "public").unwrap();
    std::fs::write(
        other.work_dir().join("src/private.txt"),
        "excluded by ancestor",
    )
    .unwrap();
    std::fs::write(
        other.work_dir().join(".gitignore"),
        "src/private.txt\nsource_tree\n",
    )
    .unwrap();
    std::fs::write(other.work_dir().join("src/staged.txt"), "staged").unwrap();
    git(other.work_dir(), &["add", "src/staged.txt"]);
    std::fs::write(other.work_dir().join("src/staged.txt"), "disk").unwrap();
    std::os::unix::fs::symlink("source_tree", other.work_dir().join("link")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        other.work_dir().join("src/public.txt"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let source_index = std::fs::read(other.work_dir().join(".git/index")).unwrap();
    assert!(source_trees::import_source(
        &transport,
        "attached",
        "subdir",
        other.work_dir().join("src").to_str().unwrap(),
        None,
    )
    .unwrap_err()
    .contains("checkout root"));
    let session_before = session_head(&transport, "attached").unwrap();
    assert!(source_trees::import_source(
        &transport,
        "attached",
        "local",
        other.work_dir().to_str().unwrap(),
        None,
    )
    .unwrap_err()
    .contains("uncommitted changes"));
    assert_eq!(
        session_head(&transport, "attached").unwrap(),
        session_before
    );
    assert_eq!(
        std::fs::read(other.work_dir().join(".git/index")).unwrap(),
        source_index
    );
    assert_eq!(git(other.work_dir(), &["rev-parse", "HEAD"]), local_head);
    assert_eq!(
        source_trees::import_source(
            &transport,
            "attached",
            "pinned",
            other.work_dir().to_str().unwrap(),
            Some(&other_head)
        )
        .unwrap(),
        other_head
    );
    assert_eq!(
        std::fs::read_to_string(other.work_dir().join("source_tree")).unwrap(),
        "uncommitted work\n"
    );
    let plain = other_root.join("plain folder");
    std::fs::create_dir(&plain).unwrap();
    std::fs::write(plain.join("note.txt"), "notes").unwrap();
    for source in [&plain, &plain.join("note.txt")] {
        let error = source_trees::import_source(
            &transport,
            "attached",
            "notes",
            source.to_str().unwrap(),
            None,
        )
        .unwrap_err();
        assert!(error.contains("local imports require a Git checkout root"));
    }
    // Local-only origins are not portable session metadata.
    assert!(
        source_trees::local_import_metadata("imports/local/base", other.work_dir())
            .unwrap()
            .is_none()
    );
    git(
        other.work_dir(),
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/team/project.git",
        ],
    );
    git(
        other.work_dir(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    // This URL cannot be fetched: provenance discovery must stay offline.
    source_trees::import_source(
        &transport,
        "attached",
        "imports/project/base",
        other.work_dir().to_str().unwrap(),
        Some(&local_head),
    )
    .unwrap();
    let store = open_store(&transport).unwrap();
    let imported_head = oid(
        &session_head(&transport, "attached").unwrap().unwrap(),
        "import",
    )
    .unwrap();
    let view = Session::open(&store, &imported_head).unwrap();
    let metadata = view
        .snapshot()
        .read("imports/project/base.source.json")
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&metadata).unwrap(),
        json!({
            "repository": "https://example.invalid/team/project.git", "default_branch": "main"
        })
    );
    assert_eq!(
        view.snapshot()
            .entry("imports/project/base")
            .unwrap()
            .unwrap()
            .oid
            .to_string(),
        local_head
    );
    // Sibling imports own independent provenance, even from different remotes.
    git(
        other.work_dir(),
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/other.git",
        ],
    );
    source_trees::import_source(
        &transport,
        "attached",
        "imports/project/other",
        other.work_dir().to_str().unwrap(),
        Some(&local_head),
    )
    .unwrap();
    let head = oid(
        &session_head(&transport, "attached").unwrap().unwrap(),
        "siblings",
    )
    .unwrap();
    let view = Session::open(&store, &head).unwrap();
    assert_eq!(
        view.snapshot()
            .read("imports/project/base.source.json")
            .unwrap()
            .unwrap(),
        metadata
    );
    let other_metadata: serde_json::Value = serde_json::from_slice(
        &view
            .snapshot()
            .read("imports/project/other.source.json")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        other_metadata["repository"],
        "https://example.invalid/other.git"
    );
    // A user file at this import's sidecar path is still never overwritten.
    append_transition(
        &transport,
        "attached",
        &refs::head_ref("attached").unwrap(),
        "fixture metadata",
        |_, _| {
            Ok(Step::Mint(Transition::FilesApply {
                files: vec![(
                    "imports/project/conflict.source.json".into(),
                    Some((Mode::Blob, b"notes".to_vec())),
                )],
            }))
        },
    )
    .unwrap();
    let before = session_head(&transport, "attached").unwrap().unwrap();
    assert!(source_trees::import_source(
        &transport,
        "attached",
        "imports/project/conflict",
        other.work_dir().to_str().unwrap(),
        Some(&local_head)
    )
    .unwrap_err()
    .contains("provenance"));
    assert_eq!(
        session_head(&transport, "attached").unwrap().unwrap(),
        before
    );
    git(
        other.work_dir(),
        &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
    );
    let (_, bytes) = source_trees::local_import_metadata("imports/other/base", other.work_dir())
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        json!({"repository": "https://example.invalid/other.git"})
    );
    git(
        other.work_dir(),
        &[
            "remote",
            "set-url",
            "origin",
            "https://user:secret@example.invalid/repo.git",
        ],
    );
    assert!(
        source_trees::local_import_metadata("imports/private/base", other.work_dir())
            .unwrap()
            .is_none()
    );
    let before = session_head(&transport, "attached").unwrap().unwrap();
    assert!(
        source_trees::import_source(&transport, "attached", "api", &repository, Some("main"))
            .is_err()
    );
    assert_eq!(
        session_head(&transport, "attached").unwrap().unwrap(),
        before
    );
    let load = session_load(&transport, "attached").unwrap().unwrap();
    let api = load
        .source_trees
        .iter()
        .find(|ws| ws.name == "api")
        .unwrap();
    assert_eq!(api.head, other_head);
    assert!(load.source_trees.iter().any(|tree| tree.name == "main"));
    assert!(!load
        .source_trees
        .iter()
        .any(|tree| tree.name.starts_with("api/")));
    let store = open_store(&transport).unwrap();
    use session_protocol::v3::CodeOps;
    let remote = GitStore::open(&root.join("remote.git"), None).unwrap();
    remote
        .read_commit(&oid(&other_head, "attached").unwrap())
        .unwrap();
    assert_eq!(
        store
            .tree_of(&oid(&other_head, "attached").unwrap())
            .unwrap(),
        remote
            .tree_of(&oid(&other_head, "attached").unwrap())
            .unwrap()
    );
    std::fs::remove_dir_all(root).unwrap();
    std::fs::remove_dir_all(other_root).unwrap();
}

#[test]
fn agent_publication_records_load_as_summaries() {
    // Older sessions hold these records, written by the agent's former
    // built-in publish_source; nothing writes them now, but the client
    // still reads them.
    use session_protocol::v3::ids;
    use session_protocol::v3::publication::Outcome;
    use session_protocol::v3::records::{Descriptor, PublicationRecord};
    let (root, transport, base) = fixture("publication-records");
    create_idle_session(&transport, "records-talk", &base);
    let head = oid(&base, "base").unwrap();
    let descriptor = Descriptor {
        source_base: head.clone(),
        source_head: head.clone(),
        target_base: head.clone(),
        policy: "force".into(),
        implementation: "caos/server-push".into(),
        commit_policy: "preserve".into(),
    };
    let key = "0".repeat(32);
    let repository = "https://github.com/owner/repo";
    let publication = ids::publication_id(
        "records-talk",
        &key,
        &ids::projection_id(&descriptor.to_value()).unwrap(),
        &head,
        repository,
        "refs/heads/feature",
        None,
    )
    .unwrap();
    let record = PublicationRecord {
        id: publication.clone(),
        key,
        descriptor,
        planned_head: head.clone(),
        repository: repository.into(),
        refname: "refs/heads/feature".into(),
        expected_old: None,
        source_tree_name: "publish/feature/01-core".into(),
        status: PublicationStatus::Pending,
        evidence: None,
        observed: None,
    };
    let outcome = Outcome::new(
        PublicationStatus::Complete,
        "push-success",
        None,
        Some(head.clone()),
    );
    append_transition(
        &transport,
        "records-talk",
        &refs::head_ref("records-talk").unwrap(),
        "recording a publication",
        |_, _| {
            Ok(Step::MintMany(vec![
                Transition::PublicationPending {
                    record: record.clone(),
                },
                Transition::PublicationTerminal {
                    publication: publication.clone(),
                    status: outcome.status,
                    evidence: outcome.evidence.clone(),
                    observed: outcome.observed.clone(),
                },
            ]))
        },
    )
    .unwrap();
    let load = session_load(&transport, "records-talk").unwrap().unwrap();
    assert_eq!(
        load.publications,
        vec![PublicationSummary {
            id: publication,
            source_tree: "publish/feature/01-core".into(),
            planned_head: base,
            status: PublicationStatus::Complete,
        }]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn repository_identity_normalizes_scp_and_https_spellings() {
    assert_eq!(
        normalize_repository_identity("git@github.com:softmax-universe/caos.git").unwrap(),
        normalize_repository_identity("https://github.com/softmax-universe/caos").unwrap()
    );
    assert_eq!(
        normalize_repository_identity("https://GITHUB.COM/softmax-universe/caos.git/").unwrap(),
        "https://github.com/softmax-universe/caos"
    );
}

#[test]
fn creation_interjection_idle_submit_and_source_tree_transitions_validate() {
    let (root, transport, base) = fixture("session");
    let options = options(&transport);
    let prepared = |_: &GitTransport, _: &TurnOptions, _: &str, _: &str| Ok(base.clone());
    assert_eq!(
        submit_message_inner_with(
            &transport, &options, "talk-1", "hello", false, None, None, prepared,
        )
        .unwrap(),
        Some(base.clone())
    );
    // A background reader may hold this cache ref while another follower fetches.
    let refname = session_ref("talk-1").unwrap();
    git(transport.work_dir(), &["update-ref", "-d", &refname]);
    let ref_lock = transport
        .work_dir()
        .join(".git")
        .join(format!("{refname}.lock"));
    std::fs::create_dir_all(ref_lock.parent().unwrap()).unwrap();
    std::fs::write(&ref_lock, "another reader").unwrap();
    let load = session_load(&transport, "talk-1").unwrap().unwrap();
    std::fs::remove_file(ref_lock).unwrap();
    assert_eq!(load.replay.turns[0].message, "hello");
    assert_eq!(load.source_trees[0].name, "main");
    let head = oid(&load.snapshot.head, "head").unwrap();
    let store = open_store(&transport).unwrap();
    // The head is the message itself: nothing is recorded but the fact.
    let first_message = head.to_string();
    assert_eq!(load.replay.turns[0].commit, first_message);
    assert!(validate_spine(&store, &head, &mut HashSet::new()).is_ok());
    let mut cursor = head.clone();
    loop {
        let commit = store.read_commit(&cursor).unwrap();
        assert_eq!(commit.parents.len(), 1, "every commit has one parent");
        if commit.parents[0].as_str() == G3 {
            assert_eq!(
                Kind::parse_message(&commit.message).unwrap(),
                Kind::SessionRoot
            );
            break;
        }
        assert_ne!(commit.parents[0].as_str(), base);
        cursor = commit.parents[0].clone();
    }
    let session_ref_prefix = format!("{}{}/*", refs::SESSIONS_PREFIX, refs::key_of("talk-1"));
    assert_eq!(
        git(
            transport.work_dir(),
            &[
                "ls-remote",
                "--refs",
                caos::CAOS_REMOTE,
                &session_ref_prefix
            ]
        )
        .lines()
        .count(),
        1
    );
    assert!(store
        .read_ref(&refs::active_membership_ref("Alice", "talk-1").unwrap())
        .unwrap()
        .is_some());
    assert!(store
        .read_ref(&refs::archived_membership_ref("Alice", "talk-1").unwrap())
        .unwrap()
        .is_none());

    // Every message is answered by a request of its own, prepared when it is
    // sent; whether another is still running is the sender's to know.
    let prepared_calls = std::cell::Cell::new(0);
    let next_request = submit_message_inner_with(
        &transport,
        &options,
        "talk-1",
        "while running",
        false,
        None,
        None,
        |_, _, _, _| {
            prepared_calls.set(prepared_calls.get() + 1);
            Ok(base.clone())
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(next_request, base);
    assert_eq!(prepared_calls.get(), 1);
    let store = open_store(&transport).unwrap();
    let (_, active_head) = fetch_head(&transport, &store, "talk-1").unwrap().unwrap();

    interrupt_session(&transport, "talk-1").unwrap();
    assert!(
        session_snapshot(&transport, "talk-1")
            .unwrap()
            .unwrap()
            .interrupted
    );
    let next_request = submit_message_inner_with(
        &transport,
        &options,
        "talk-1",
        "again",
        false,
        None,
        None,
        |_, _, _, _| Ok("b".repeat(40)),
    )
    .unwrap()
    .unwrap();
    assert_eq!(next_request, "b".repeat(40));
    assert_ne!(next_request, base);
    let replay = session_load(&transport, "talk-1").unwrap().unwrap().replay;
    assert_eq!(replay.turns.len(), 4);
    assert_eq!(replay.turns[0].commit, first_message);
    assert_eq!(replay.turns[1].commit, active_head.to_string());
    assert_eq!(replay.turns[2].message, INTERRUPT_TEXT);
    assert_eq!(
        replay
            .turns
            .iter()
            .map(|turn| &turn.commit)
            .collect::<HashSet<_>>()
            .len(),
        4
    );

    std::fs::write(transport.work_dir().join("other"), "other\n").unwrap();
    git(transport.work_dir(), &["add", "other"]);
    git(transport.work_dir(), &["commit", "--quiet", "-m", "other"]);
    let other = git(transport.work_dir(), &["rev-parse", "HEAD"]);
    fixture_reference(&transport, "talk-1", "other", Some(&other)).unwrap();
    fixture_reference(&transport, "talk-1", "other", None).unwrap();
    let summaries = list_user_sessions(&transport, "Alice", UserSessionStatus::Active).unwrap();
    assert_eq!(summaries[0].title, "hello");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn proposal_direct_conflict_and_rollback_follow_source_tree_preimages() {
    let (root, transport, base) = fixture("proposal");
    let options = options(&transport);
    submit_message_inner_with(
        &transport,
        &options,
        "proposal-talk",
        "start",
        false,
        None,
        None,
        |_, _, _, _| Ok("a".repeat(40)),
    )
    .unwrap();

    let ours = commit_file(&transport, &base, "ours\n", "ours");
    let theirs = commit_file(&transport, &base, "theirs\n", "theirs");
    submit_message_inner_with(
        &transport,
        &options,
        "proposal-talk",
        "use ours",
        false,
        Some(&ours),
        Some(&base),
        |_, _, _, _| Ok("b".repeat(40)),
    )
    .unwrap();
    let store = open_store(&transport).unwrap();
    let (_, head) = fetch_head(&transport, &store, "proposal-talk")
        .unwrap()
        .unwrap();
    let session = Session::open(&store, &head).unwrap();
    assert_eq!(
        session.source_tree("main").unwrap().unwrap().commit,
        oid(&ours, "ours").unwrap()
    );
    let (_, entry) = session.transcript_entry(1).unwrap().unwrap();
    assert!(matches!(
        entry.source_tree_resolution,
        Some(SourceTreeResolution::Direct { .. })
    ));
    drop(session);

    let error = submit_message_inner_with(
        &transport,
        &options,
        "proposal-talk",
        "use theirs",
        false,
        Some(&theirs),
        Some(&base),
        |_, _, _, _| panic!("conflicting proposals are not admitted"),
    )
    .unwrap_err();
    assert!(error.contains("source_tree"), "{error}");
    assert!(error.contains("conflicting proposal recorded"));
    let store = open_store(&transport).unwrap();
    let (_, conflict_head) = fetch_head(&transport, &store, "proposal-talk")
        .unwrap()
        .unwrap();
    let session = Session::open(&store, &conflict_head).unwrap();
    assert_eq!(
        session.source_tree("main").unwrap().unwrap().commit,
        oid(&ours, "ours").unwrap()
    );
    let (_, entry) = session.transcript_entry(2).unwrap().unwrap();
    assert!(matches!(
        entry.source_tree_resolution,
        Some(SourceTreeResolution::Conflict { .. })
    ));
    drop(session);

    fixture_reference(&transport, "proposal-talk", "main", Some(&base)).unwrap();
    let load = session_load(&transport, "proposal-talk").unwrap().unwrap();
    assert_eq!(load.source_trees[0].head, base);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn interjection_proposals_move_directly_and_record_conflicts() {
    let (root, transport, base) = fixture("active-proposal");
    let options = options(&transport);
    let request = "a".repeat(40);
    submit_message_inner_with(
        &transport,
        &options,
        "proposal-talk",
        "start",
        false,
        None,
        None,
        |_, _, _, _| Ok(request.clone()),
    )
    .unwrap();

    let ours = commit_file(&transport, &base, "ours\n", "ours");
    let theirs = commit_file(&transport, &base, "theirs\n", "theirs");
    // An interjection is only a message: nothing is prepared to answer it.
    submit_interjection(
        &transport,
        &options,
        "proposal-talk",
        "use ours",
        Some(&ours),
        Some(&base),
    )
    .unwrap();

    let store = open_store(&transport).unwrap();
    let (_, direct_head) = fetch_head(&transport, &store, "proposal-talk")
        .unwrap()
        .unwrap();
    let session = Session::open(&store, &direct_head).unwrap();
    assert_eq!(
        session.source_tree("main").unwrap().unwrap().commit,
        oid(&ours, "ours").unwrap()
    );
    let (_, entry) = session.transcript_entry(1).unwrap().unwrap();
    assert!(matches!(
        entry.source_tree_resolution,
        Some(SourceTreeResolution::Direct { .. })
    ));
    drop(session);
    drop(store);

    let error = submit_message_inner_with(
        &transport,
        &options,
        "proposal-talk",
        "use theirs",
        false,
        Some(&theirs),
        Some(&base),
        |_, _, _, _| panic!("conflicting interjections do not prepare a request"),
    )
    .unwrap_err();
    assert!(error.contains("source_tree"), "{error}");
    assert!(error.contains("conflicting proposal recorded"));

    let store = open_store(&transport).unwrap();
    let (_, conflict_head) = fetch_head(&transport, &store, "proposal-talk")
        .unwrap()
        .unwrap();
    let session = Session::open(&store, &conflict_head).unwrap();
    assert_eq!(
        session.source_tree("main").unwrap().unwrap().commit,
        oid(&ours, "ours").unwrap()
    );
    let (_, entry) = session.transcript_entry(2).unwrap().unwrap();
    assert!(matches!(
        entry.source_tree_resolution,
        Some(SourceTreeResolution::Conflict { .. })
    ));
    drop(session);
    drop(store);

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn fork_and_title_cas_preserve_source_and_manual_renames() {
    let (root, transport, base) = fixture("fork-title");
    let options = options(&transport);
    submit_message_inner_with(
        &transport,
        &options,
        "source",
        "start",
        false,
        None,
        None,
        |_, _, _, _| Ok(base.clone()),
    )
    .unwrap();
    let active_source = session_head(&transport, "source").unwrap().unwrap();
    // A session is a flat transcript, so it forks as it stands, with its
    // prompt still unanswered.
    assert!(fork_session(&transport, "Alice", "forked-active", "Fork", &active_source).is_ok());
    let source = session_head(&transport, "source").unwrap().unwrap();
    let fork = fork_session(&transport, "Alice", "forked", "Fork", &source).unwrap();
    let store = open_store(&transport).unwrap();
    let fork_oid = oid(&fork, "fork").unwrap();
    let view = Session::open(&store, &fork_oid).unwrap();
    assert!(
        matches!(view.identity().unwrap().kind, IdentityKind::Fork { source: ref parent } if parent.as_str() == source)
    );
    assert!(spine_contains(&store, fork_oid.clone(), &oid(&source, "source").unwrap()).unwrap());
    assert!(validate_spine(&store, &fork_oid, &mut HashSet::new()).is_ok());

    assert!(compare_and_set_session_title(&transport, "forked", "Fork", "Generated").unwrap());
    set_session_title(&transport, "forked", "Manual").unwrap();
    assert!(!compare_and_set_session_title(&transport, "forked", "Generated", "Late").unwrap());
    assert_eq!(
        session_snapshot(&transport, "forked")
            .unwrap()
            .unwrap()
            .title,
        "Manual"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn lost_submit_cas_rebuilds_on_the_winner_without_stale_parentage() {
    let (root, transport, _base) = fixture("lost-cas");
    let options = options(&transport);
    submit_message_inner_with(
        &transport,
        &options,
        "race",
        "start",
        false,
        None,
        None,
        |_, _, _, _| Ok("a".repeat(40)),
    )
    .unwrap();

    let stale = std::cell::RefCell::new(String::new());
    let calls = std::cell::Cell::new(0);
    submit_message_inner_with(
        &transport,
        &options,
        "race",
        "loser",
        false,
        None,
        None,
        |_, _, _, candidate| {
            calls.set(calls.get() + 1);
            // The winner lands while the loser's first candidate is being
            // prepared; the loser's retry is prepared again, on top of it.
            if calls.get() == 1 {
                *stale.borrow_mut() = candidate.to_string();
                submit_message_inner_with(
                    &transport,
                    &options,
                    "race",
                    "winner",
                    false,
                    None,
                    None,
                    |_, _, _, _| Ok("b".repeat(40)),
                )?;
            }
            Ok("c".repeat(40))
        },
    )
    .unwrap();
    assert_eq!(calls.get(), 2);
    let load = session_load(&transport, "race").unwrap().unwrap();
    assert_eq!(
        load.replay
            .turns
            .iter()
            .map(|turn| turn.message.as_str())
            .collect::<Vec<_>>(),
        ["start", "winner", "loser"]
    );
    let stale_parent = stale.borrow();
    let status = Command::new("git")
        .args([
            "merge-base",
            "--is-ancestor",
            stale_parent.as_str(),
            load.snapshot.head.as_str(),
        ])
        .current_dir(transport.work_dir())
        .status()
        .unwrap();
    assert!(!status.success(), "stale candidate became an ancestor");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn fresh_sessions_seed_the_same_named_source_tree() {
    let (root, transport, base) = fixture("same-source-tree");
    let options = options(&transport);
    for (id, request) in [("one", "a".repeat(40)), ("two", "b".repeat(40))] {
        submit_message_inner_with(
            &transport,
            &options,
            id,
            "start",
            false,
            None,
            None,
            |_, _, _, _| Ok(request.clone()),
        )
        .unwrap();
        let load = session_load(&transport, id).unwrap().unwrap();
        assert_eq!(load.source_trees.len(), 1);
        assert_eq!(load.source_trees[0].name, "main");
        assert_eq!(load.source_trees[0].base_commit, base);
    }
    std::fs::remove_dir_all(root).unwrap();
}
