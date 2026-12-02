use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use session_protocol::v3::apply::{apply as apply_transition, client_signature, mint};
use session_protocol::v3::oid::ensure_genesis;
use session_protocol::v3::{GitStore, Identity, IdentityKind, MemoryStore, RefUpdate, TreeBuilder};

use super::*;

const SESSION: &str = "session";
const USER_ID: &str = "11111111111111111111111111111111";
const ASSISTANT_ID: &str = "22222222222222222222222222222222";

/// `observation_text` must agree with `caos mcp`'s `tool_outcome`, which is
/// what a reader of the result is shown: the length the step compares to
/// `--max-result-chars` is the length of the text that reader gets.
#[test]
fn observation_text_is_what_a_reader_is_shown() {
    let text = |value: Value| observation_text(value.to_string().as_bytes());
    assert_eq!(
        text(json!({"content": "plain", "is_error": false})).as_deref(),
        Some("plain")
    );
    assert_eq!(
        text(json!({"content": [
            {"type": "text", "text": "one"},
            {"type": "image", "source": "ignored"},
            {"type": "text", "text": "two"},
        ]}))
        .as_deref(),
        Some("one\ntwo")
    );
    assert_eq!(text(json!("bare")).as_deref(), Some("bare"));
    assert_eq!(observation_text(b"not json"), None);
}

struct Golden {
    store: MemoryStore,
    head: Oid,
    request: Oid,
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(fresh_name(label));
        fs::create_dir(&path).expect("create test directory");
        Self(path)
    }

    fn child(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove test directory");
    }
}

fn init_git(path: &Path, bare: bool) {
    let mut command = Command::new("git");
    command.args(["init", "--quiet", "--object-format=sha1"]);
    if bare {
        command.arg("--bare");
    }
    assert!(command.arg(path).status().expect("run git init").success());
}

fn add_git_remote(repository: &Path, remote: &Path) {
    let remote = format!("file://{}", remote.display());
    assert!(Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["remote", "add", "caos", &remote])
        .status()
        .expect("add git remote")
        .success());
}

fn append_memory(
    store: &mut MemoryStore,
    parent: &Oid,
    transition: Transition,
) -> Result<Oid, String> {
    let applied = apply_transition(store, Some(parent), &transition)?;
    let signature = inherited_signature(store, parent)?;
    mint(store, parent, &applied, transition.kind(), &signature)
}

fn root_with(
    store: &mut dyn ObjectStore,
    source_trees: BTreeMap<String, Oid>,
) -> Result<Oid, String> {
    let genesis = ensure_genesis(store)?;
    let mut content = TreeBuilder::from(None);
    for (name, commit) in source_trees {
        content.put_oid(&name, Mode::Commit, commit);
    }
    let transition = Transition::SessionRoot {
        identity: Identity {
            id: SESSION.to_string(),
            kind: IdentityKind::Root,
            owner: None,
        },
        title: "test session".to_string(),
        content: Some(content.build(store)?),
    };
    let applied = apply_transition(store, None, &transition)?;
    mint(
        store,
        &genesis,
        &applied,
        transition.kind(),
        &client_signature("test", "test@example.invalid", 1),
    )
}

#[test]
fn reconciles_remote_only_proposal_tree_as_merged() {
    let directory = TestDirectory::new("llm-step-remote-tree");
    let remote = directory.child("remote.git");
    let writer = directory.child("writer");
    let client = directory.child("client");
    init_git(&remote, true);
    init_git(&writer, false);
    init_git(&client, false);
    add_git_remote(&writer, &remote);
    add_git_remote(&client, &remote);
    assert!(Command::new("git")
        .arg("-C")
        .arg(&remote)
        .args(["config", "uploadpack.allowAnySHA1InWant", "true"])
        .status()
        .expect("configure object fetch")
        .success());

    let mut writer_store = GitStore::open(&writer, Some("caos")).unwrap();
    let base_tree = writer_store.write_tree(&[]).unwrap();
    let signature = client_signature("test", "test@example.invalid", 1);
    let base = writer_store
        .commit(&base_tree, &[], "base\n", &signature)
        .unwrap();
    let mut current_builder = TreeBuilder::from(Some(base_tree.clone()));
    current_builder.put("current", Mode::Blob, b"current\n".to_vec());
    let current_tree = current_builder.build(&mut writer_store).unwrap();
    let current = writer_store
        .commit(
            &current_tree,
            std::slice::from_ref(&base),
            "current\n",
            &signature,
        )
        .unwrap();
    let mut proposal_builder = TreeBuilder::from(Some(base_tree));
    proposal_builder.put("proposal", Mode::Blob, b"proposal\n".to_vec());
    let proposal_tree = proposal_builder.build(&mut writer_store).unwrap();
    let root = root_with(&mut writer_store, BTreeMap::new()).unwrap();
    let session_ref = session_protocol::v3::refs::head_ref(SESSION).unwrap();
    writer_store
        .push(&[
            RefUpdate {
                refname: session_ref.clone(),
                expected: None,
                new: Some(root.clone()),
            },
            RefUpdate {
                refname: format!("refs/caos/req/{current}"),
                expected: None,
                new: Some(current.clone()),
            },
            RefUpdate {
                refname: format!("refs/caos/req/{proposal_tree}"),
                expected: None,
                new: Some(proposal_tree.clone()),
            },
        ])
        .unwrap();

    let client_store = GitStore::open(&client, Some("caos")).unwrap();
    assert_eq!(
        client_store.fetch_ref(&session_ref).unwrap(),
        Some(root.clone())
    );
    client_store.fetch_object(&current).unwrap();
    assert!(!client_store.has_local(&proposal_tree).unwrap());
    let mut state = progress::State::from_store(client_store, session_ref, root).unwrap();
    let proposal = mint_source_tree_commit(&mut state, &proposal_tree, &base, "bash").unwrap();
    assert!(state.store().has_local(&proposal_tree).unwrap());
    let resolution = reconcile(
        state.store_mut(),
        &base,
        &proposal,
        Some(&current),
        &signature,
    )
    .unwrap();
    assert!(matches!(resolution, SourceTreeResolution::Merged { .. }));

    let mut before = TreeBuilder::from(None);
    before.put_oid("code", Mode::Commit, base.clone());
    before.put("memory", Mode::Blob, b"before".to_vec());
    let before = before.build(state.store_mut()).unwrap();
    let mut proposed = TreeBuilder::from(Some(before.clone()));
    proposed.put_oid("code", Mode::Commit, proposal.clone());
    proposed.put("memory", Mode::Blob, b"after".to_vec());
    let proposed = proposed.build(state.store_mut()).unwrap();
    let mut current_files = TreeBuilder::from(Some(before.clone()));
    current_files.put_oid("code", Mode::Commit, current.clone());
    current_files.put("unrelated", Mode::Blob, b"keep".to_vec());
    let current_files = current_files.build(state.store_mut()).unwrap();
    let changes =
        session_protocol::v3::tree::diff(state.store(), Some(&before), &proposed).unwrap();
    let FilePlan {
        files, conflicts, ..
    } = plan_file_changes(state.store_mut(), &changes, &current_files, None).unwrap();
    assert!(conflicts.is_empty());
    assert_eq!(
        files
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["code", "memory"]
    );
    let merged = Oid::parse_line(&files[0].1.as_ref().unwrap().1, "merged code").unwrap();
    assert!(state.store().is_ancestor(&current, &merged).unwrap());
    assert!(state.store().is_ancestor(&proposal, &merged).unwrap());
    let source_changes = &changes[..1];
    let FilePlan {
        files,
        conflicts,
        source_resolution,
    } = plan_file_changes(
        state.store_mut(),
        source_changes,
        &current_files,
        Some("code"),
    )
    .unwrap();
    assert!(conflicts.is_empty());
    let resolution = source_resolution.unwrap();
    assert!(matches!(resolution, SourceTreeResolution::Merged { .. }));
    assert_eq!(
        Oid::parse_line(&files[0].1.as_ref().unwrap().1, "source result").unwrap(),
        *resolution.new_pointer().unwrap()
    );
    let FilePlan {
        files,
        source_resolution,
        ..
    } = plan_file_changes(state.store_mut(), source_changes, &proposed, Some("code")).unwrap();
    assert!(files.is_empty());
    assert!(matches!(
        source_resolution,
        Some(SourceTreeResolution::AlreadyApplied { .. })
    ));
    let mut removed = TreeBuilder::from(Some(current_files.clone()));
    removed.put("code", Mode::Blob, b"replaced".to_vec());
    let removed = removed.build(state.store_mut()).unwrap();
    assert!(plan_file_changes(state.store_mut(), source_changes, &removed, Some("code")).is_err());
    let mut collision = TreeBuilder::from(Some(current_files));
    collision.put("memory", Mode::Blob, b"concurrent".to_vec());
    let collision = collision.build(state.store_mut()).unwrap();
    let FilePlan {
        files, conflicts, ..
    } = plan_file_changes(state.store_mut(), &changes, &collision, None).unwrap();
    assert!(
        files.is_empty(),
        "a conflict must not apply half the shell result"
    );
    assert_eq!(conflicts, ["memory"]);
}

fn test_entry(message_id: &str, role: Role, blocks: Vec<Block>) -> TranscriptEntry {
    TranscriptEntry {
        message_id: message_id.to_string(),
        session: SESSION.to_string(),
        role,
        actor: "test".to_string(),
        model: None,
        blocks,
        proposal: None,
        source_tree_resolution: None,
    }
}

fn golden_two_calls() -> Result<Golden, String> {
    golden_with_first("read", json!({"file-path":"files/a"}))
}

fn golden_with_first(first_name: &str, first_input: Value) -> Result<Golden, String> {
    let mut store = MemoryStore::new();
    let root = root_with(&mut store, BTreeMap::new())?;
    let user = append_memory(
        &mut store,
        &root,
        Transition::MessageAppend {
            entry: test_entry(
                USER_ID,
                Role::User,
                vec![Block::Text {
                    text: "  inspect this  ".to_string(),
                }],
            ),
            payloads: Vec::new(),
        },
    )?;
    let request = Oid::parse(&"a".repeat(40), "request")?;
    let first_args = format!(
        "{}/args-first.json",
        paths::transcript_payload_dir(1, ASSISTANT_ID)
    );
    let second_args = format!(
        "{}/args-second.json",
        paths::transcript_payload_dir(1, ASSISTANT_ID)
    );
    let response = vec![
        json!({"type":"text", "text":"I will inspect it."}),
        json!({"type":"tool_use", "id":"first", "name":first_name, "input":first_input}),
        json!({"type":"tool_use", "id":"second", "name":"ls", "input":{"path":"files"}}),
    ];
    let head = append_memory(
        &mut store,
        &user,
        Transition::MessageAppend {
            entry: TranscriptEntry {
                message_id: ASSISTANT_ID.to_string(),
                session: SESSION.to_string(),
                role: Role::Assistant,
                actor: "test-model".to_string(),
                model: Some("test-model".to_string()),
                blocks: vec![
                    Block::Text {
                        text: "I will inspect it.".to_string(),
                    },
                    Block::ToolUse {
                        id: "first".to_string(),
                        name: first_name.to_string(),
                        arguments: first_args,
                    },
                    Block::ToolUse {
                        id: "second".to_string(),
                        name: "ls".to_string(),
                        arguments: second_args,
                    },
                ],
                proposal: None,
                source_tree_resolution: None,
            },
            payloads: vec![
                (
                    "response.json".to_string(),
                    canonical_payload_bytes(&Value::Array(response))?,
                ),
                (
                    "args-first.json".to_string(),
                    canonical_bytes(&first_input)?,
                ),
                (
                    "args-second.json".to_string(),
                    canonical_bytes(&json!({"path":"files"}))?,
                ),
            ],
        },
    )?;
    Ok(Golden {
        store,
        head,
        request,
    })
}

fn terminal_tool(
    request: &Oid,
    id: &str,
    name: &str,
    result: ToolResult,
    block: Value,
) -> Result<Transition, String> {
    let call = Call {
        id: id.to_string(),
        name: name.to_string(),
        input: Value::Null,
    };
    let stub = CallSite::at(request, &call, ASSISTANT_ID).stub(None);
    let record = completed_record(&stub, result, None);
    tool_complete_transition(record, &block, Vec::new())
}

#[test]
fn durable_tool_calls_reject_unreplayable_ids() {
    let valid = json!({"type":"tool_use","id":"same","name":"read","input":{}});
    assert_eq!(
        durable_tool_calls(std::slice::from_ref(&valid)).unwrap()[0]["id"],
        "same"
    );
    let missing = json!({"type":"tool_use","name":"read","input":{}});
    assert!(durable_tool_calls(&[missing])
        .unwrap_err()
        .contains("no string id"));
    assert!(durable_tool_calls(&[valid.clone(), valid])
        .unwrap_err()
        .contains("repeats tool_use id"));
}

#[test]
fn terminal_response_rejects_tool_calls_before_recording() {
    let call = json!({"type":"tool_use","id":"call","name":"read","input":{}});
    assert!(validated_tool_calls("end_turn", &[]).unwrap().is_none());
    assert!(
        validated_tool_calls("end_turn", std::slice::from_ref(&call))
            .unwrap_err()
            .contains("end_turn")
    );
    assert_eq!(
        validated_tool_calls("tool_use", &[call]).unwrap().unwrap()[0]["id"],
        "call"
    );
}

#[test]
fn max_token_continuation_prefills_the_partial_assistant_blocks() {
    let mut messages = vec![user_text("prompt")];
    let blocks = vec![json!({"type":"text","text":"partial"})];
    append_max_tokens_prefill(&mut messages, blocks.clone());
    assert_eq!(messages[1], json!({"role":"assistant","content":blocks}));
}

#[test]
fn context_rebuilds_a_complete_tool_batch_in_declaration_order() {
    let mut golden = golden_two_calls().unwrap();
    let first_block = json!({
        "type":"tool_result", "tool_use_id":"first", "content":"one"
    });
    let first = terminal_tool(
        &golden.request,
        "first",
        "read",
        ToolResult::Complete {
            observation: format!("{}/observation.json", paths::call_payload_dir("first")),
            proposal: None,
        },
        first_block.clone(),
    )
    .unwrap();
    golden.head = append_memory(&mut golden.store, &golden.head, first).unwrap();
    let view = Session::open(&golden.store, &golden.head).unwrap();
    let pending = declaration_of(&view, "second").unwrap().unwrap().pending;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, "second");
    // The unfinished call is answered as unfinished, not cut from the context.
    let messages = context_messages(&view).unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(
        messages[2],
        message(
            "user",
            json!([
                first_block.clone(),
                error_block("second", "this call did not finish")
            ])
        )
    );

    let second_block = json!({
        "type":"tool_result", "tool_use_id":"second", "content":"two"
    });
    let second = terminal_tool(
        &golden.request,
        "second",
        "ls",
        ToolResult::Complete {
            observation: format!("{}/observation.json", paths::call_payload_dir("second")),
            proposal: None,
        },
        second_block.clone(),
    )
    .unwrap();
    golden.head = append_memory(&mut golden.store, &golden.head, second).unwrap();
    golden.head = append_memory(
        &mut golden.store,
        &golden.head,
        Transition::MessageAppend {
            entry: test_entry(
                "33333333333333333333333333333333",
                Role::System,
                vec![Block::Text {
                    text: "Independent task finished.".to_string(),
                }],
            ),
            payloads: Vec::new(),
        },
    )
    .unwrap();
    let view = Session::open(&golden.store, &golden.head).unwrap();
    assert!(declaration_of(&view, "first")
        .unwrap()
        .unwrap()
        .pending
        .is_empty());
    let messages = context_messages(&view).unwrap();
    assert_eq!(
        messages[0],
        json!({"role":"user", "content":"  inspect this"})
    );
    assert_eq!(
        messages[2],
        message("user", json!([first_block, second_block]))
    );
    assert_eq!(messages[3], user_text("Independent task finished."));
}

#[test]
fn drain_closes_every_pending_call() {
    let mut golden = golden_two_calls().unwrap();
    loop {
        let view = Session::open(&golden.store, &golden.head).unwrap();
        let declaration = declaration_of(&view, "first").unwrap().unwrap();
        let Some(call) = declaration.pending.first() else {
            break;
        };
        let reason = "interrupted before this tool ran";
        let transition = terminal_tool(
            &golden.request,
            &call.id,
            &call.name,
            ToolResult::Cancelled {
                reason: reason.to_string(),
            },
            error_block(&call.id, reason),
        )
        .unwrap();
        golden.head = append_memory(&mut golden.store, &golden.head, transition).unwrap();
    }
    let view = Session::open(&golden.store, &golden.head).unwrap();
    for id in ["first", "second"] {
        assert_eq!(
            view.tool(id).unwrap().unwrap().status,
            CallStatus::Cancelled
        );
    }
}

#[test]
fn async_notice_is_idempotent() {
    let mut store = MemoryStore::new();
    let root = root_with(&mut store, BTreeMap::new()).unwrap();
    let task = Oid::parse(&"b".repeat(40), "task").unwrap();
    let result = Oid::parse(&"c".repeat(40), "result").unwrap();
    let pending = append_memory(
        &mut store,
        &root,
        Transition::AsyncStart {
            record: AsyncRecord {
                task: task.clone(),
                status: TaskStatus::Pending,
                target_ref: Some("refs/caos/v4/sessions/session/head".to_string()),
                result: None,
                reason: None,
            },
        },
    )
    .unwrap();
    let terminal = append_memory(
        &mut store,
        &pending,
        Transition::AsyncTerminal {
            task: task.clone(),
            status: TaskStatus::Failed,
            result: Some(result),
            reason: None,
        },
    )
    .unwrap();
    let view = Session::open(&store, &terminal).unwrap();
    let notices = pending_task_notices(SESSION, &view).unwrap();
    assert_eq!(notices.len(), 1);
    let notice_id = ids::protocol_id("async-notice", &json!({"task":task.as_str()})).unwrap();
    assert_eq!(notices[0].message_id, notice_id);
    assert_eq!(
        notices[0].blocks,
        vec![Block::Text {
            text: format!(
                "Independent task {task} is failed. Its result is {}.",
                "c".repeat(40)
            )
        }]
    );
    let announced = append_memory(
        &mut store,
        &terminal,
        Transition::MessageAppend {
            entry: notices[0].clone(),
            payloads: Vec::new(),
        },
    )
    .unwrap();
    assert!(
        pending_task_notices(SESSION, &Session::open(&store, &announced).unwrap())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn subagent_notice_is_idempotent_and_names_the_checkpoint() {
    let mut store = MemoryStore::new();
    let fork = session_protocol::v3::fixtures::golden(&mut store);
    let head = store.read_commit(&fork).unwrap().parents[0].clone();
    let view = Session::open(&store, &head).unwrap();
    let child = view.children().unwrap().into_iter().next().unwrap();
    let terminal = child.terminal_head.clone().unwrap();
    let notices = pending_task_notices("golden-conversation", &view).unwrap();
    assert_eq!(notices.len(), 2);
    let notice = notices
        .iter()
        .find(|entry| {
            entry.message_id
                == ids::protocol_id(
                    "subagent-notice",
                    &json!({"child":child.id.as_str(),"terminal_head":terminal.as_str()}),
                )
                .unwrap()
        })
        .unwrap();
    assert_eq!(
        notice.blocks,
        vec![Block::Text {
            text: format!(
                "Subagent {} is completed. Its result is {terminal}.",
                child.id
            )
        }]
    );
    let mut announced = head.clone();
    for notice in notices {
        announced = append_memory(
            &mut store,
            &announced,
            Transition::MessageAppend {
                entry: notice,
                payloads: Vec::new(),
            },
        )
        .unwrap();
    }
    assert!(pending_task_notices(
        "golden-conversation",
        &Session::open(&store, &announced).unwrap()
    )
    .unwrap()
    .is_empty());
}

#[test]
fn turn_state_is_read_from_the_transcript() {
    let mut golden = golden_two_calls().unwrap();
    let view = Session::open(&golden.store, &golden.head).unwrap();
    let turn = Turn {
        request: golden.request.clone(),
        prompt: Some(0),
    };
    // The prompt's answer declared calls, so it is not the answer yet.
    assert!(!answered(&view, 0).unwrap());
    assert!(!interrupted(&view, &turn).unwrap());
    // Neither call has a record: the model is shown each as unfinished.
    let messages = context_messages(&view).unwrap();
    assert_eq!(
        messages[2],
        message(
            "user",
            json!([
                error_block("first", "this call did not finish"),
                error_block("second", "this call did not finish")
            ])
        )
    );

    // A system notice does not answer a prompt.
    append_text(
        &mut golden,
        "33333333333333333333333333333333",
        Role::System,
        "notice",
    );
    let view = Session::open(&golden.store, &golden.head).unwrap();
    assert!(!answered(&view, 0).unwrap());
    // A message with no call does, until a newer prompt arrives.
    append_answer(&mut golden, "44444444444444444444444444444444");
    let view = Session::open(&golden.store, &golden.head).unwrap();
    assert!(answered(&view, 0).unwrap());
    append_text(
        &mut golden,
        "55555555555555555555555555555555",
        Role::User,
        "and more",
    );
    let view = Session::open(&golden.store, &golden.head).unwrap();
    assert!(!answered(&view, 0).unwrap());
    // An interruption after the prompt stops the turn; one before it does not.
    append_text(
        &mut golden,
        "66666666666666666666666666666666",
        Role::System,
        session_protocol::v3::INTERRUPT_TEXT,
    );
    let view = Session::open(&golden.store, &golden.head).unwrap();
    assert!(interrupted(&view, &turn).unwrap());
    append_text(
        &mut golden,
        "77777777777777777777777777777777",
        Role::User,
        "go on",
    );
    let view = Session::open(&golden.store, &golden.head).unwrap();
    let later = Turn {
        request: golden.request.clone(),
        prompt: Some(6),
    };
    assert!(!interrupted(&view, &later).unwrap());
}

fn append_text(golden: &mut Golden, id: &str, role: Role, text: &str) {
    golden.head = append_memory(
        &mut golden.store,
        &golden.head,
        Transition::MessageAppend {
            entry: test_entry(
                id,
                role,
                vec![Block::Text {
                    text: text.to_string(),
                }],
            ),
            payloads: Vec::new(),
        },
    )
    .unwrap();
}

fn append_answer(golden: &mut Golden, id: &str) {
    let mut entry = test_entry(
        id,
        Role::Assistant,
        vec![Block::Text {
            text: "done".to_string(),
        }],
    );
    entry.model = Some("test-model".to_string());
    let response = json!([{"type":"text", "text":"done"}]);
    golden.head = append_memory(
        &mut golden.store,
        &golden.head,
        Transition::MessageAppend {
            entry,
            payloads: vec![(
                "response.json".to_string(),
                canonical_payload_bytes(&response).unwrap(),
            )],
        },
    )
    .unwrap();
}

#[test]
fn tool_paths_select_the_original_input_independently_of_definitions() {
    let mut store = MemoryStore::new();
    let source = test_oid('a');
    let head = root_with(
        &mut store,
        BTreeMap::from([("project/revision".into(), source.clone())]),
    )
    .unwrap();
    let view = Session::open(&store, &head).unwrap();
    for name in ["run_tool", "tool_help"] {
        // The definition need not exist until evaluation. Input selection
        // uses only stored source boundaries and has no code/dirty rule.
        let mut call = Call {
            id: "tool-path".into(),
            name: name.into(),
            input: json!({"path": "project/revision/generated/tool"}),
        };
        assert!(matches!(resolve_target(&view, &call).unwrap(),
                Target::SourceTree { name, commit } if name == "project/revision" && commit == source));
        call.input["path"] = json!("generated/tool");
        assert!(matches!(
            resolve_target(&view, &call).unwrap(),
            Target::Files
        ));
    }
}

#[test]
fn eval_path_scopes_a_session_path_and_yields_to_an_explicit_root() {
    let mut store = MemoryStore::new();
    let source = test_oid('a');
    let head = root_with(
        &mut store,
        BTreeMap::from([("project/revision".into(), source.clone())]),
    )
    .unwrap();
    let view = Session::open(&store, &head).unwrap();
    let eval = |input| Call {
        id: "eval".into(),
        name: tools::EVAL_PATH.into(),
        input,
    };

    // A path under a source tree selects it, and what is evaluated within
    // it is the path MINUS the prefix -- the same rule `run_tool` follows,
    // so the walk starts at the repository's own root expression.
    let under = eval(json!({"path": "project/revision/tests/hello"}));
    let target = resolve_target(&view, &under).unwrap();
    assert!(matches!(&target,
            Target::SourceTree { name, commit } if name == "project/revision" && *commit == source));
    assert_eq!(
        tool_path_in_scope(&under, Some("project/revision")).unwrap(),
        "tests/hello"
    );

    // The BARE name is the source tree's own root: `eval_path` alone
    // accepts it, and nothing is left to evaluate within the tree.
    let bare = eval(json!({"path": "project/revision"}));
    assert!(matches!(resolve_target(&view, &bare).unwrap(),
            Target::SourceTree { name, .. } if name == "project/revision"));
    assert_eq!(
        tool_path_in_scope(&bare, Some("project/revision")).unwrap(),
        ""
    );
    let as_tool = Call {
        id: "run".into(),
        name: "run_tool".into(),
        input: json!({"path": "project/revision"}),
    };
    assert!(matches!(
        resolve_target(&view, &as_tool).unwrap(),
        Target::Files
    ));

    // No path at all is the session root, and is not an error the way
    // it is for a tool that has nothing to run without one.
    let root = eval(json!({}));
    assert!(matches!(
        resolve_target(&view, &root).unwrap(),
        Target::Files
    ));
    assert_eq!(tool_path_in_scope(&root, None).unwrap(), "");
    assert!(scoped_path(&as_tool).is_ok());
    assert!(scoped_path(&Call {
        id: "run".into(),
        name: "run_tool".into(),
        input: json!({}),
    })
    .is_err());

    // An explicit `root` IS the object to evaluate, so no source tree gets
    // to select it and the path stays relative to that root.
    let rooted =
        eval(json!({"path": "project/revision/tests/hello", "root": test_oid('b').to_string()}));
    assert!(matches!(
        resolve_target(&view, &rooted).unwrap(),
        Target::Files
    ));
    assert_eq!(
        tool_path_in_scope(&rooted, None).unwrap(),
        "project/revision/tests/hello"
    );
    assert_eq!(eval_root(&rooted), Some(test_oid('b').to_string().as_str()));
    assert_eq!(eval_root(&eval(json!({"root": "  "}))), None);
}

fn test_oid(character: char) -> Oid {
    Oid::parse(&character.to_string().repeat(40), "test oid").unwrap()
}

/// A call a previous step left started is answered as unfinished, never run
/// again; and a step that finds another one finished it first leaves that
/// answer alone.
#[test]
fn a_call_left_started_is_closed_as_unfinished() {
    for concurrent in [false, true] {
        let args = json!({"path":"caos-std/github","arguments":{}});
        let golden = golden_with_first("run_tool", args.clone()).unwrap();
        let call = Call {
            id: "first".into(),
            name: "run_tool".into(),
            input: args,
        };
        let site = CallSite::at(&golden.request, &call, ASSISTANT_ID);
        let mut started = site.stub(None);
        started.status = CallStatus::Started;
        let mut objects = golden.store;
        let head = append_memory(
            &mut objects,
            &golden.head,
            Transition::ToolStart {
                record: started.clone(),
                payloads: Vec::new(),
            },
        )
        .unwrap();
        // The other step's answer, landing between this step's look and its push.
        let race = concurrent.then(|| {
            let record = completed_record(
                &started,
                ToolResult::Complete {
                    observation: observation_path(&started),
                    proposal: None,
                },
                None,
            );
            tool_complete_transition(record, &result_block("first", "done", false), Vec::new())
                .unwrap()
        });
        let store = ImportStore {
            objects,
            head: head.clone(),
            race,
            lost_ack: false,
        };
        let mut state =
            progress::State::from_store(store, "refs/conversations/session/head".into(), head)
                .unwrap();
        close_unfinished(&mut state, &started).unwrap();
        state.reload().unwrap();
        let record = state.session().unwrap().tool("first").unwrap().unwrap();
        assert_eq!(
            record.status,
            if concurrent {
                CallStatus::Complete
            } else {
                CallStatus::Failed
            }
        );
        // Looking again changes nothing.
        let before = state.head().clone();
        close_unfinished(&mut state, &started).unwrap();
        assert_eq!(*state.head(), before);
    }
}

struct ImportStore {
    objects: MemoryStore,
    head: Oid,
    race: Option<Transition>,
    lost_ack: bool,
}
session_protocol::delegate_object_store!(ImportStore, objects);
impl progress::RefStore for ImportStore {
    fn fetch_ref_value(&mut self, _: &str) -> Result<Option<Oid>, String> {
        Ok(Some(self.head.clone()))
    }
    fn push_ref_value(
        &mut self,
        _: &str,
        expected: Option<&Oid>,
        new: Option<&Oid>,
    ) -> Result<(), String> {
        if let Some(race) = self.race.take() {
            self.head = append_memory(&mut self.objects, &self.head, race)?;
            return Err("concurrent writer".into());
        }
        if expected != Some(&self.head) {
            return Err("stale head".into());
        }
        self.head = new.unwrap().clone();
        if self.lost_ack {
            self.lost_ack = false;
            return Err("lost acknowledgment".into());
        }
        Ok(())
    }
}
#[test]
fn registry_has_only_path_dispatch_and_runtime_operations() {
    let cfg = Config {
        api_key: String::new(),
        system: "caller-owned policy".into(),
        run_and_update_ref_image: None,
        tools_only: None,
        tool_call: None,
        max_result_chars: 0,
        record: None,
        list_tools: true,
        model: String::new(),
        base_url: String::new(),
        session: String::new(),
    };
    let names = registry(&cfg)
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(names, ["tool_help", "eval_path", "run_tool"]);
    let mut enabled = cfg.clone();
    enabled.run_and_update_ref_image = Some("image".into());
    let names = registry(&enabled)
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    for name in [
        "read", "ls", "write", "edit", "copy", "move", "remove", "grep", "log", "show", "diff",
    ] {
        assert!(!names.iter().any(|n| n == name));
    }
}

#[test]
fn context_contains_facts_not_the_callers_workflow_policy() {
    let golden = golden_two_calls().unwrap();
    let view = Session::open(&golden.store, &golden.head).unwrap();
    let text = source_trees::context(&view).unwrap();
    assert!(text.contains("Current commit entries:"));
    assert!(!text.contains("Session filesystem:"));
    assert!(!text.contains("When the user authorizes"));
}
