use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use session_protocol::v3::apply::{apply, client_signature, mint, Transition};
use session_protocol::v3::canonical::canonical_bytes;
use session_protocol::v3::oid::{ensure_genesis, g3, hex_lower};
use session_protocol::v3::paths;
use session_protocol::v3::records::{
    AsyncRecord, Block, CallStatus, Identity, IdentityKind, Role, TaskStatus, TranscriptEntry,
    INTERRUPT_TEXT,
};
use session_protocol::v3::refs;
use session_protocol::v3::view::Session;
use session_protocol::v3::{
    validate_spine, GitStore, Kind, Mode, ObjectStore, Oid, RefUpdate, TreeEntry,
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum ToolCommand {
    ChildId {
        parent: String,
        tool: String,
    },
    Ref {
        id: String,
    },
    Root {
        repo: PathBuf,
        id: String,
        title: String,
        source_trees: Vec<(String, Oid)>,
    },
    Turn {
        repo: PathBuf,
        id: String,
        user: String,
        title: String,
        source_trees: Vec<(String, Oid)>,
        head: Option<Oid>,
        actor: String,
        text: String,
        secret_hash: Oid,
        configuration: Oid,
    },
    Interject {
        repo: PathBuf,
        head: Option<Oid>,
        actor: String,
        text: String,
        refname: Option<String>,
    },
    /// Declare a tool call WITHOUT running it -- what a harness that drives the
    /// model itself records before handing the call to a tools-only step
    /// (`caos mcp`): an assistant message carrying the `tool_use`.
    Declare {
        repo: PathBuf,
        head: Option<Oid>,
        actor: String,
        id: String,
        tool: String,
        input: String,
        refname: Option<String>,
    },
    /// Interrupt whatever is driving the session: the system message that
    /// says so.
    Interrupt {
        repo: PathBuf,
        head: Option<Oid>,
        refname: Option<String>,
    },
    Create {
        repo: PathBuf,
        refname: String,
        user: String,
        id: String,
        new: Oid,
    },
    Fetch {
        repo: PathBuf,
        refname: String,
    },
    Read {
        repo: PathBuf,
        head: Oid,
        path: String,
    },
    WaitTerminal {
        repo: PathBuf,
        refname: String,
        request: Oid,
        timeout_secs: u64,
    },
    SourceTree {
        repo: PathBuf,
        head: Oid,
        name: String,
    },
    Transcript {
        repo: PathBuf,
        head: Oid,
    },
    Tools {
        repo: PathBuf,
        head: Oid,
    },
    ToolObservation {
        repo: PathBuf,
        head: Oid,
        id: String,
    },
    Async {
        repo: PathBuf,
        head: Oid,
        task: Option<Oid>,
    },
    AsyncStart {
        repo: PathBuf,
        head: Oid,
        task: Oid,
        target_ref: Option<String>,
        refname: Option<String>,
    },
    Children {
        repo: PathBuf,
        head: Oid,
    },
    Parents {
        repo: PathBuf,
        head: Oid,
        validate: bool,
        started_tool: Option<String>,
    },
}

#[derive(Debug)]
struct ToolError {
    code: u8,
    message: Option<String>,
}

impl ToolError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: Some(message.into()),
        }
    }

    fn code(code: u8) -> Self {
        Self {
            code,
            message: None,
        }
    }
}

impl From<String> for ToolError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

fn main() -> ExitCode {
    match parse_args(std::env::args().skip(1).collect()).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if let Some(message) = error.message {
                eprintln!("llm-test-tool: {message}");
            }
            ExitCode::from(error.code)
        }
    }
}

fn parse_args(args: Vec<String>) -> Result<ToolCommand, ToolError> {
    let mut args = Arguments::new(args);
    let command = args.next("subcommand")?;
    let parsed = match command.as_str() {
        "child-id" => ToolCommand::ChildId {
            parent: args.required("--parent")?,
            tool: args.required("--tool")?,
        },
        "ref" => ToolCommand::Ref {
            id: args.required("--id")?,
        },
        "root" => {
            let repo = args.repo()?;
            let id = args.required("--id")?;
            let title = args.required("--title")?;
            let source_trees = args.source_trees()?;
            ToolCommand::Root {
                repo,
                id,
                title,
                source_trees,
            }
        }
        "turn" => {
            let repo = args.repo()?;
            let id = args.required("--id")?;
            let user = args.required("--user")?;
            let title = args.required("--title")?;
            let head = args
                .take("--head")?
                .map(|value| parse_oid(&value, "session head"))
                .transpose()?;
            let actor = args.required("--actor")?;
            let text = args.required("--text")?;
            let secret_hash = args.oid("--secret-hash", "secret hash")?;
            let configuration = args.oid("--configuration", "model configuration")?;
            let source_trees = args.source_trees()?;
            ToolCommand::Turn {
                repo,
                id,
                user,
                title,
                source_trees,
                head,
                actor,
                text,
                secret_hash,
                configuration,
            }
        }
        "interject" => ToolCommand::Interject {
            repo: args.repo()?,
            head: args
                .take("--head")?
                .map(|value| parse_oid(&value, "session head"))
                .transpose()?,
            actor: args.required("--actor")?,
            text: args.required("--text")?,
            refname: args.take("--ref")?,
        },
        "declare" => ToolCommand::Declare {
            repo: args.repo()?,
            head: args
                .take("--head")?
                .map(|value| parse_oid(&value, "session head"))
                .transpose()?,
            actor: args.required("--actor")?,
            id: args.required("--id")?,
            tool: args.required("--tool")?,
            input: args.required("--input")?,
            refname: args.take("--ref")?,
        },
        "interrupt" => ToolCommand::Interrupt {
            repo: args.repo()?,
            head: args
                .take("--head")?
                .map(|value| parse_oid(&value, "session head"))
                .transpose()?,
            refname: args.take("--ref")?,
        },
        "create" => ToolCommand::Create {
            repo: args.repo()?,
            refname: args.required("--ref")?,
            user: args.required("--user")?,
            id: args.required("--id")?,
            new: args.oid("--new", "new head")?,
        },
        "fetch" => ToolCommand::Fetch {
            repo: args.repo()?,
            refname: args.required("--ref")?,
        },
        "read" => ToolCommand::Read {
            repo: args.repo()?,
            head: args.oid("--head", "session head")?,
            path: args.required("--path")?,
        },
        "wait-terminal" => ToolCommand::WaitTerminal {
            repo: args.repo()?,
            refname: args.required("--ref")?,
            request: args.oid("--request", "request")?,
            timeout_secs: args
                .take("--timeout-secs")?
                .map(|value| parse_u64(&value, "timeout"))
                .transpose()?
                .unwrap_or(BACKSTOP_SECS),
        },
        "source-tree" => ToolCommand::SourceTree {
            repo: args.repo()?,
            head: args.oid("--head", "session head")?,
            name: args.required("--name")?,
        },
        "transcript" => ToolCommand::Transcript {
            repo: args.repo()?,
            head: args.oid("--head", "session head")?,
        },
        "tools" => ToolCommand::Tools {
            repo: args.repo()?,
            head: args.oid("--head", "session head")?,
        },
        "tool-observation" => ToolCommand::ToolObservation {
            repo: args.repo()?,
            head: args.oid("--head", "session head")?,
            id: args.required("--id")?,
        },
        "async" => ToolCommand::Async {
            repo: args.repo()?,
            head: args.oid("--head", "session head")?,
            task: args
                .take("--task")?
                .map(|value| parse_oid(&value, "async task"))
                .transpose()?,
        },
        "async-start" => ToolCommand::AsyncStart {
            repo: args.repo()?,
            head: args.oid("--head", "session head")?,
            task: args.oid("--task", "async task")?,
            target_ref: args.take("--target-ref")?,
            refname: args.take("--ref")?,
        },
        "children" => ToolCommand::Children {
            repo: args.repo()?,
            head: args.oid("--head", "session head")?,
        },
        "parents" => {
            let repo = args.repo()?;
            let head = args.oid("--head", "session head")?;
            let validate = args.flag("--validate");
            let started_tool = args.take("--started-tool")?;
            ToolCommand::Parents {
                repo,
                head,
                validate,
                started_tool,
            }
        }
        _ => return Err(ToolError::new(format!("unknown subcommand {command:?}"))),
    };
    args.finish()?;
    Ok(parsed)
}

struct Arguments {
    values: Vec<String>,
}

impl Arguments {
    fn new(values: Vec<String>) -> Self {
        Self { values }
    }

    fn next(&mut self, what: &str) -> Result<String, ToolError> {
        if self.values.is_empty() {
            return Err(ToolError::new(format!("missing {what}")));
        }
        Ok(self.values.remove(0))
    }

    fn take(&mut self, flag: &str) -> Result<Option<String>, ToolError> {
        let Some(index) = self.values.iter().position(|value| value == flag) else {
            return Ok(None);
        };
        self.values.remove(index);
        if index == self.values.len() {
            return Err(ToolError::new(format!("missing value for {flag}")));
        }
        Ok(Some(self.values.remove(index)))
    }

    fn required(&mut self, flag: &str) -> Result<String, ToolError> {
        self.take(flag)?
            .ok_or_else(|| ToolError::new(format!("missing {flag}")))
    }

    fn oid(&mut self, flag: &str, what: &str) -> Result<Oid, ToolError> {
        parse_oid(&self.required(flag)?, what)
    }

    fn repo(&mut self) -> Result<PathBuf, ToolError> {
        self.required("--repo").map(PathBuf::from)
    }

    fn flag(&mut self, flag: &str) -> bool {
        let Some(index) = self.values.iter().position(|value| value == flag) else {
            return false;
        };
        self.values.remove(index);
        true
    }

    fn source_trees(&mut self) -> Result<Vec<(String, Oid)>, ToolError> {
        let mut source_trees = Vec::new();
        while let Some(value) = self.take("--source-tree")? {
            let (name, commit) = value
                .split_once('=')
                .ok_or_else(|| ToolError::new("--source tree must be <name>=<commit>"))?;
            paths::validate_source_tree_name(name).map_err(ToolError::new)?;
            source_trees.push((name.to_string(), parse_oid(commit, "source tree commit")?));
        }
        Ok(source_trees)
    }

    fn finish(self) -> Result<(), ToolError> {
        if self.values.is_empty() {
            Ok(())
        } else {
            Err(ToolError::new(format!(
                "unexpected arguments: {}",
                self.values.join(" ")
            )))
        }
    }
}

fn parse_oid(value: &str, what: &str) -> Result<Oid, ToolError> {
    Oid::parse(value, what).map_err(ToolError::new)
}

fn parse_u64(value: &str, what: &str) -> Result<u64, ToolError> {
    value
        .parse()
        .map_err(|error| ToolError::new(format!("invalid {what} {value:?}: {error}")))
}

fn run(command: ToolCommand) -> Result<(), ToolError> {
    match command {
        ToolCommand::ChildId { parent, tool } => println!(
            "child {}",
            session_protocol::v3::ids::child_id(&parent, &tool)?
        ),
        ToolCommand::Ref { id } => println!("ref {}", refs::head_ref(&id)?),
        ToolCommand::Root {
            repo,
            id,
            title,
            source_trees,
        } => {
            let mut store = open(&repo)?;
            let head = session_root(&mut store, id, title, source_trees)?;
            println!("head {head}");
        }
        ToolCommand::Turn {
            repo,
            id,
            user,
            title,
            source_trees,
            head,
            actor,
            text,
            secret_hash,
            configuration,
        } => turn(TurnInput {
            repo,
            id,
            user,
            title,
            source_trees,
            head,
            actor,
            text,
            secret_hash,
            configuration,
        })?,
        ToolCommand::Interject {
            repo,
            head,
            actor,
            text,
            refname,
        } => {
            let mut store = open(&repo)?;
            let head = resolve_head(&store, head, refname.as_ref(), "interject")?;
            let id = Session::open(&store, &head)?.identity()?.id;
            let message_id = client_key()?;
            let transition = Transition::MessageAppend {
                entry: TranscriptEntry {
                    message_id: message_id.clone(),
                    session: id,
                    role: Role::User,
                    actor,
                    model: None,
                    blocks: vec![Block::Text { text }],
                    proposal: None,
                    source_tree_resolution: None,
                },
                payloads: Vec::new(),
            };
            let new = append(&mut store, &head, transition)?;
            if let Some(refname) = refname {
                push_with_lease(&store, refname, &head, &new)?;
            }
            println!("head {new}");
            println!("parent {head}");
            println!("message {message_id}");
        }
        ToolCommand::Declare {
            repo,
            head,
            actor,
            id,
            tool,
            input,
            refname,
        } => declare(DeclareInput {
            repo,
            head,
            actor,
            id,
            tool,
            input,
            refname,
        })?,
        ToolCommand::Interrupt {
            repo,
            head,
            refname,
        } => {
            let mut store = open(&repo)?;
            let head = resolve_head(&store, head, refname.as_ref(), "interrupt")?;
            let id = Session::open(&store, &head)?.identity()?.id;
            let transition = Transition::MessageAppend {
                entry: TranscriptEntry {
                    message_id: client_key()?,
                    session: id,
                    role: Role::System,
                    actor: "tester".to_string(),
                    model: None,
                    blocks: vec![Block::Text {
                        text: INTERRUPT_TEXT.to_string(),
                    }],
                    proposal: None,
                    source_tree_resolution: None,
                },
                payloads: Vec::new(),
            };
            let new = append(&mut store, &head, transition)?;
            if let Some(refname) = refname {
                push_with_lease(&store, refname, &head, &new)?;
            }
            println!("head {new}");
        }
        ToolCommand::Create {
            repo,
            refname,
            user,
            id,
            new,
        } => {
            let store = open(&repo)?;
            let active = refs::active_membership_ref(&user, &id)?;
            let archived = refs::archived_membership_ref(&user, &id)?;
            store.push(&[
                RefUpdate {
                    refname,
                    expected: None,
                    new: Some(new.clone()),
                },
                RefUpdate {
                    refname: active,
                    expected: None,
                    new: Some(new.clone()),
                },
                RefUpdate {
                    refname: archived,
                    expected: None,
                    new: None,
                },
            ])?;
            println!("pushed {new}");
        }
        ToolCommand::Fetch { repo, refname } => {
            let store = open(&repo)?;
            let Some(head) = store.fetch_ref(&refname)? else {
                return Err(ToolError::code(4));
            };
            println!("head {head}");
        }
        ToolCommand::Read { repo, head, path } => {
            let store = open(&repo)?;
            store.ensure_local(&head)?;
            let view = Session::open(&store, &head)?;
            let bytes = view
                .snapshot()
                .read(&path)?
                .ok_or_else(|| ToolError::new(format!("path {path:?} is absent")))?;
            std::io::stdout().write_all(&bytes).map_err(|error| {
                ToolError::new(format!("writing record to standard output: {error}"))
            })?;
        }
        ToolCommand::WaitTerminal {
            repo,
            refname,
            request,
            timeout_secs,
        } => wait_terminal(&repo, &refname, &request, timeout_secs)?,
        ToolCommand::SourceTree { repo, head, name } => {
            let store = open(&repo)?;
            store.ensure_local(&head)?;
            let source_tree = Session::open(&store, &head)?
                .source_tree(&name)?
                .ok_or_else(|| ToolError::code(4))?;
            println!("commit {}", source_tree.commit);
            println!(
                "initial {}",
                Session::open(&store, &head)?.reference_start(&name)?
            );
        }
        ToolCommand::Transcript { repo, head } => {
            let store = open(&repo)?;
            store.ensure_local(&head)?;
            let view = Session::open(&store, &head)?;
            for (ordinal, message_id, entry) in view.transcript(0, view.transcript_len()?)? {
                let role = match entry.role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                    Role::System => "system",
                };
                let text = text_blocks(&entry.blocks);
                println!(
                    "{ordinal} {role} {} {message_id} {}",
                    entry.actor,
                    serde_json::to_string(&text)
                        .map_err(|error| ToolError::new(error.to_string()))?
                );
            }
        }
        ToolCommand::Tools { repo, head } => {
            let store = open(&repo)?;
            store.ensure_local(&head)?;
            for tool in Session::open(&store, &head)?.tools()? {
                write_record(&tool.encode())?;
            }
        }
        ToolCommand::ToolObservation { repo, head, id } => {
            let store = open(&repo)?;
            store.ensure_local(&head)?;
            let path = format!("{}/observation.json", paths::call_payload_dir(&id));
            let bytes = Session::open(&store, &head)?.payload(&path)?;
            std::io::stdout().write_all(&bytes).map_err(|error| {
                ToolError::new(format!("writing observation to standard output: {error}"))
            })?;
        }
        ToolCommand::Async { repo, head, task } => {
            let store = open(&repo)?;
            store.ensure_local(&head)?;
            let view = Session::open(&store, &head)?;
            if let Some(task) = task {
                match view.async_task(&task)? {
                    Some(record) => write_record(&record.encode())?,
                    None => println!("none"),
                }
            } else {
                for record in view.async_tasks()? {
                    write_record(&record.encode())?;
                }
            }
        }
        ToolCommand::AsyncStart {
            repo,
            head,
            task,
            target_ref,
            refname,
        } => {
            let mut store = open(&repo)?;
            store.ensure_local(&head)?;
            let new = append(
                &mut store,
                &head,
                Transition::AsyncStart {
                    record: AsyncRecord {
                        task,
                        status: TaskStatus::Pending,
                        target_ref,
                        result: None,
                        reason: None,
                    },
                },
            )?;
            if let Some(refname) = refname {
                push_with_lease(&store, refname, &head, &new)?;
            }
            println!("head {new}");
        }
        ToolCommand::Children { repo, head } => {
            let store = open(&repo)?;
            store.ensure_local(&head)?;
            for record in Session::open(&store, &head)?.children()? {
                write_record(&record.encode())?;
            }
        }
        ToolCommand::Parents {
            repo,
            head,
            validate,
            started_tool,
        } => {
            let store = open(&repo)?;
            store.ensure_local(&head)?;
            if validate {
                validate_spine(&store, &head, &mut HashSet::new())
                    .map_err(|error| ToolError::new(error.to_string()))?;
            }
            parents(&store, head, started_tool.as_ref())?;
        }
    }
    Ok(())
}

struct TurnInput {
    repo: PathBuf,
    id: String,
    user: String,
    title: String,
    source_trees: Vec<(String, Oid)>,
    head: Option<Oid>,
    actor: String,
    text: String,
    secret_hash: Oid,
    configuration: Oid,
}

struct DeclareInput {
    repo: PathBuf,
    head: Option<Oid>,
    actor: String,
    id: String,
    tool: String,
    input: String,
    refname: Option<String>,
}

/// The session head a command works at: `--head`, or what `--ref` names.
fn resolve_head(
    store: &GitStore,
    head: Option<Oid>,
    refname: Option<&String>,
    command: &str,
) -> Result<Oid, ToolError> {
    match head {
        Some(head) => {
            store.ensure_local(&head)?;
            Ok(head)
        }
        None => {
            let refname = refname.ok_or_else(|| {
                ToolError::new(format!("{command} needs either --head or --ref"))
            })?;
            store
                .fetch_ref(refname)?
                .ok_or_else(|| ToolError::new(format!("ref {refname} is absent")))
        }
    }
}

/// Record a tool call the way a harness that drives the model itself does: an
/// assistant message naming the call and carrying its arguments. Nothing runs --
/// the call is left PENDING, for a tools-only step to run.
fn declare(input: DeclareInput) -> Result<(), ToolError> {
    let mut store = open(&input.repo)?;
    let head = resolve_head(&store, input.head, input.refname.as_ref(), "declare")?;
    let arguments: serde_json::Value = serde_json::from_str(&input.input)
        .map_err(|error| ToolError::new(format!("parsing --input as JSON: {error}")))?;

    let view = Session::open(&store, &head)?;
    let session = view.identity()?.id;
    let ordinal = view.transcript_len()?;
    drop(view);

    let message_id = client_key()?;
    let dir = paths::transcript_payload_dir(ordinal, &message_id);
    let payload_name = format!("args-{}.json", paths::admit_external_id(&input.id));
    let entry = TranscriptEntry {
        message_id: message_id.clone(),
        session,
        role: Role::Assistant,
        actor: input.actor,
        model: Some("test-model".to_string()),
        blocks: vec![Block::ToolUse {
            id: input.id,
            name: input.tool,
            arguments: format!("{dir}/{payload_name}"),
        }],
        proposal: None,
        source_tree_resolution: None,
    };
    let new = append(
        &mut store,
        &head,
        Transition::MessageAppend {
            entry,
            payloads: vec![(payload_name, canonical_payload_bytes(&arguments)?)],
        },
    )?;
    if let Some(refname) = input.refname {
        push_with_lease(&store, refname, &head, &new)?;
    }
    println!("head {new}");
    println!("message {message_id}");
    Ok(())
}

/// A payload as the protocol frames one: the canonical encoding of
/// `{"payload": <value>}` with the wrapper stripped back off.
fn canonical_payload_bytes(value: &serde_json::Value) -> Result<Vec<u8>, ToolError> {
    const PREFIX: &[u8] = b"{\"payload\":";
    let wrapped = canonical_bytes(&serde_json::json!({ "payload": value }))?;
    if !wrapped.starts_with(PREFIX) || !wrapped.ends_with(b"}\n") {
        return Err(ToolError::new(
            "canonical payload wrapper had an unexpected shape",
        ));
    }
    Ok(wrapped[PREFIX.len()..wrapped.len() - 2].to_vec())
}

struct RequestTreeEntry {
    mode: &'static str,
    kind: &'static str,
    oid: Oid,
}

fn turn(input: TurnInput) -> Result<(), ToolError> {
    let mut fetch = vec![input.secret_hash.clone(), input.configuration.clone()];
    if let Some(head) = &input.head {
        fetch.push(head.clone());
    }
    fetch_objects(&input.repo, &fetch)?;

    let mut store = open(&input.repo)?;
    let creating = input.head.is_none();
    let prior = match input.head {
        Some(head) => head,
        None => session_root(
            &mut store,
            input.id.clone(),
            input.title,
            input.source_trees,
        )?,
    };
    let (human, _) = append_user_message(&mut store, &prior, input.actor, input.text)?;
    let request = prepare_turn_request(
        &input.repo,
        &mut store,
        &input.configuration,
        &human,
        &input.secret_hash,
    )?;
    // The prompt is the head: the request answers it, and nothing else is recorded.
    let admitted = human.clone();

    let refname = refs::head_ref(&input.id)?;
    push_plain(
        &input.repo,
        &[
            (human.clone(), format!("refs/caos/req/{human}")),
            (request.clone(), format!("refs/caos/req/{request}")),
        ],
    )?;
    let mut updates = vec![RefUpdate {
        refname: refname.clone(),
        expected: (!creating).then_some(prior.clone()),
        new: Some(admitted.clone()),
    }];
    if creating {
        updates.extend([
            RefUpdate {
                refname: refs::active_membership_ref(&input.user, &input.id)?,
                expected: None,
                new: Some(admitted.clone()),
            },
            RefUpdate {
                refname: refs::archived_membership_ref(&input.user, &input.id)?,
                expected: None,
                new: None,
            },
        ]);
    }
    push_updates(&store, updates, &refname, (!creating).then_some(&prior))?;

    println!("head {admitted}");
    println!("request {request}");
    println!("human {human}");
    println!("ref {refname}");
    Ok(())
}

fn session_root(
    store: &mut GitStore,
    id: String,
    title: String,
    source_trees: Vec<(String, Oid)>,
) -> Result<Oid, ToolError> {
    let genesis = ensure_genesis(store)?;
    let source_trees = source_trees.into_iter().collect::<BTreeMap<_, _>>();
    let transition = Transition::SessionRoot {
        identity: Identity {
            id,
            kind: IdentityKind::Root,
            owner: None,
        },
        title,
        content: Some({
            let mut content = session_protocol::v3::tree::TreeBuilder::from(None);
            for (name, commit) in source_trees {
                content.put_oid(&name, session_protocol::v3::Mode::Commit, commit);
            }
            content.build(store)?
        }),
    };
    let applied = apply(store, None, &transition)?;
    mint(store, &genesis, &applied, transition.kind(), &signature()).map_err(ToolError::new)
}

fn append_user_message(
    store: &mut GitStore,
    head: &Oid,
    actor: String,
    text: String,
) -> Result<(Oid, String), ToolError> {
    let message_id = client_key()?;
    let session = Session::open(store, head)?;
    let id = session.identity()?.id;
    drop(session);
    let transition = Transition::MessageAppend {
        entry: TranscriptEntry {
            message_id: message_id.clone(),
            session: id,
            role: Role::User,
            actor,
            model: None,
            blocks: vec![Block::Text { text }],
            proposal: None,
            source_tree_resolution: None,
        },
        payloads: Vec::new(),
    };
    Ok((append(store, head, transition)?, message_id))
}

fn prepare_turn_request(
    repo: &Path,
    store: &mut GitStore,
    configuration: &Oid,
    human: &Oid,
    secret_hash: &Oid,
) -> Result<Oid, ToolError> {
    let configuration_entries = store.read_tree(configuration).map_err(String::from)?;
    if !configuration_entries
        .iter()
        .any(|entry| entry.name == ".caos-curry")
    {
        return Err(ToolError::new(format!(
            "model configuration {configuration} is not a curry node"
        )));
    }
    let base = required_entry(&configuration_entries, "base", configuration)?;
    if base.mode != Mode::Blob {
        return Err(ToolError::new(format!(
            "model configuration {configuration} has a non-blob base"
        )));
    }
    let configured_image = String::from_utf8(store.read_blob(&base.oid).map_err(String::from)?)
        .map_err(|_| {
            ToolError::new(format!(
                "model configuration {configuration} base is not UTF-8"
            ))
        })?;
    let args = required_entry(&configuration_entries, "args", configuration)?;
    if args.mode != Mode::Tree {
        return Err(ToolError::new(format!(
            "model configuration {configuration} has non-tree args"
        )));
    }

    let request_base = match Oid::parse(&configured_image, "model configuration image") {
        Ok(image) => {
            store.read_tree(&image).map_err(String::from)?;
            RequestTreeEntry {
                mode: "040000",
                kind: "tree",
                oid: image,
            }
        }
        Err(_) if configured_image.starts_with("docker://") => RequestTreeEntry {
            mode: "100644",
            kind: "blob",
            oid: base.oid.clone(),
        },
        Err(error) => return Err(ToolError::new(error)),
    };
    store.read_commit(human).map_err(String::from)?;
    store.read_blob(secret_hash).map_err(String::from)?;
    let mut entries = store
        .read_tree(&args.oid)
        .map_err(String::from)?
        .into_iter()
        .map(|entry| {
            let (mode, kind) = match entry.mode {
                Mode::Blob => ("100644", "blob"),
                Mode::Executable => ("100755", "blob"),
                Mode::Link => ("120000", "blob"),
                Mode::Tree => ("040000", "tree"),
                Mode::Commit => ("160000", "commit"),
            };
            (
                entry.name,
                RequestTreeEntry {
                    mode,
                    kind,
                    oid: entry.oid,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    entries.insert(
        "head".to_string(),
        RequestTreeEntry {
            mode: "160000",
            kind: "commit",
            oid: human.clone(),
        },
    );
    entries.insert(
        "secret-hash".to_string(),
        RequestTreeEntry {
            mode: "100644",
            kind: "blob",
            oid: secret_hash.clone(),
        },
    );
    // The job's salt arg, fetched with the worker-side client: a worker's environment
    // does not carry it.
    let salt_path = "/cas/args/salt";
    if let Some(salt) = Command::new("caos")
        .args(["get", salt_path])
        .status()
        .ok()
        .filter(|status| status.success())
        .and_then(|_| fs::read_to_string(salt_path).ok())
        .map(|salt| salt.trim().to_string())
    {
        if !salt.is_empty() {
            entries.insert(
                "salt".to_string(),
                RequestTreeEntry {
                    mode: "100644",
                    kind: "blob",
                    oid: store.write_blob(salt.as_bytes()).map_err(String::from)?,
                },
            );
        }
    }
    entries.insert("base".to_string(), request_base);
    write_request_tree(repo, entries)
}

fn required_entry<'a>(
    entries: &'a [TreeEntry],
    name: &str,
    tree: &Oid,
) -> Result<&'a TreeEntry, ToolError> {
    entries
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| ToolError::new(format!("tree {tree} has no {name:?} entry")))
}

fn write_request_tree(
    repo: &Path,
    entries: BTreeMap<String, RequestTreeEntry>,
) -> Result<Oid, ToolError> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .args(["mktree", "-z"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| ToolError::new(format!("running git mktree: {error}")))?;
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| ToolError::new("git mktree has no standard input"))?;
        for (name, entry) in entries {
            write!(
                stdin,
                "{} {} {}\t{name}\0",
                entry.mode, entry.kind, entry.oid
            )
            .map_err(|error| ToolError::new(format!("writing git mktree input: {error}")))?;
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| ToolError::new(format!("waiting for git mktree: {error}")))?;
    if !output.status.success() {
        return Err(command_error("git mktree", &output));
    }
    let oid = String::from_utf8(output.stdout)
        .map_err(|_| ToolError::new("git mktree returned non-UTF-8 output"))?;
    parse_oid(oid.trim(), "turn request")
}

fn fetch_objects(repo: &Path, oids: &[Oid]) -> Result<(), ToolError> {
    let unique = oids
        .iter()
        .map(Oid::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "fetch.negotiationAlgorithm=noop",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "caos",
        ])
        .args(unique)
        .env("GIT_TERMINAL_PROMPT", "0");
    let output = command
        .output()
        .map_err(|error| ToolError::new(format!("running git fetch: {error}")))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error("git fetch", &output))
    }
}

fn push_plain(repo: &Path, updates: &[(Oid, String)]) -> Result<(), ToolError> {
    let refspecs = updates
        .iter()
        .map(|(oid, refname)| format!("{oid}:{refname}"))
        .collect::<Vec<_>>();
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["push", "--quiet", "caos"])
        .args(&refspecs)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|error| ToolError::new(format!("running git push: {error}")))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error("git push", &output))
    }
}

fn command_error(action: &str, output: &std::process::Output) -> ToolError {
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if detail.is_empty() {
        ToolError::new(format!("{action} failed with {}", output.status))
    } else {
        ToolError::new(format!("{action}: {detail}"))
    }
}

fn push_with_lease(
    store: &GitStore,
    refname: String,
    expected: &Oid,
    new: &Oid,
) -> Result<(), ToolError> {
    let updates = vec![RefUpdate {
        refname: refname.clone(),
        expected: Some(expected.clone()),
        new: Some(new.clone()),
    }];
    push_updates(store, updates, &refname, Some(expected))
}

fn push_updates(
    store: &GitStore,
    updates: Vec<RefUpdate>,
    refname: &str,
    expected: Option<&Oid>,
) -> Result<(), ToolError> {
    if let Err(error) = store.push(&updates) {
        let observed = store.read_ref(refname)?;
        if observed.as_ref() != expected {
            println!(
                "moved {}",
                observed.as_ref().map(Oid::as_str).unwrap_or("absent")
            );
            return Err(ToolError::code(3));
        }
        return Err(ToolError::new(error));
    }
    Ok(())
}

fn open(repo: &Path) -> Result<GitStore, ToolError> {
    GitStore::open(repo, Some("caos")).map_err(ToolError::new)
}

fn signature() -> session_protocol::v3::Signature {
    client_signature("caos", "caos@caos", 1_700_000_000)
}

fn append(store: &mut GitStore, head: &Oid, transition: Transition) -> Result<Oid, ToolError> {
    let applied = apply(store, Some(head), &transition)?;
    mint(store, head, &applied, transition.kind(), &signature()).map_err(ToolError::new)
}

fn client_key() -> Result<String, ToolError> {
    let mut bytes = [0_u8; 16];
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| ToolError::new(format!("generating message id: {error}")))?;
    Ok(hex_lower(&bytes))
}

fn write_record(bytes: &[u8]) -> Result<(), ToolError> {
    std::io::stdout()
        .write_all(bytes)
        .map_err(|error| ToolError::new(format!("writing record to standard output: {error}")))
}

fn text_blocks(blocks: &[Block]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            Block::Text { text } => Some(text.as_str()),
            Block::Payload { .. } | Block::ToolUse { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Wait for the turn `request` answers to end, as the transcript shows it: the
/// prompt the request's `head` names has an answer (an assistant message with no
/// call and no newer prompt after it), or an interruption after it (`idle`), or
/// the step's own failure message (`failed`).
fn wait_terminal(
    repo: &Path,
    refname: &str,
    request: &Oid,
    timeout_secs: u64,
) -> Result<(), ToolError> {
    let store = open(repo)?;
    let prompt_head = required_entry(
        &store.read_tree(request).map_err(String::from)?,
        "head",
        request,
    )?
    .oid
    .clone();
    let server = std::env::var("CAOS_SERVER_URL").ok();
    if server.is_none() {
        eprintln!(
            "wait-terminal: no CAOS_SERVER_URL, so a job that finishes without ending \
             the turn is only noticed by the {timeout_secs}s backstop"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut next_look = Instant::now() + DISPATCH_POLL;
    let mut finished_looks = 0;
    let mut last_trace = Err("the job's trace was never read".to_string());
    let mut seen = None;
    loop {
        if let Some(end) = turn_end(&store, refname, &prompt_head, &mut seen)? {
            return report_turn_end(end);
        }
        let now = Instant::now();
        if let (Some(server), true) = (&server, now >= next_look) {
            next_look = now + DISPATCH_POLL;
            last_trace = dispatch_trace(server, request);
            let finished = last_trace.as_deref().is_ok_and(dispatch_finished);
            finished_looks = if finished { finished_looks + 1 } else { 0 };
            if finished_looks >= FINISHED_LOOKS {
                // The step writes the session ref before the server records
                // `ended`, so the end may have landed since the last look at the
                // ref. Read it again, whatever was seen before.
                seen = None;
                if let Some(end) = turn_end(&store, refname, &prompt_head, &mut seen)? {
                    return report_turn_end(end);
                }
                eprintln!(
                    "wait-terminal: the turn's job {request} FINISHED and the transcript \
                     shows no end to the turn, so nothing more is coming. The job ran and \
                     stopped short; this is not a wait that ran out."
                );
                print_trace(&last_trace);
                return Err(ToolError::code(3));
            }
        }
        if now >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    eprintln!(
        "wait-terminal: the turn did not end in {timeout_secs}s and its job {request} is \
         not known to have finished. This is the backstop for a job that hangs, not \
         a bound on the queue: a node below with no started= is still waiting for a \
         runner, and one with started= and no ended= is running or died."
    );
    print_trace(&last_trace);
    Err(ToolError::code(2))
}

/// The backstop of `wait-terminal`, for a job that hangs. NOT a bound on how
/// long the turn's job may queue or run: a healthy wait ends when the
/// transcript does, and a failed one when the server says the job is over
/// ([`dispatch_finished`]). Both are causes, and neither depends on how busy
/// the runner pool is, which every earlier bound here (30s, 120s, 240s, 300s)
/// did.
const BACKSTOP_SECS: u64 = 1800;

/// How often `wait-terminal` asks the server whether the turn's job is over.
const DISPATCH_POLL: Duration = Duration::from_secs(5);

/// How many looks in a row must find the job over before that is believed.
const FINISHED_LOOKS: u32 = 2;

/// The session head at which the turn ended, and how.
type TurnEnd = (Oid, Result<(), String>);

/// Look at the session ref once. `seen` is the head last looked at, so an
/// unchanged ref costs no fetch; clear it to force one.
fn turn_end(
    store: &GitStore,
    refname: &str,
    prompt_head: &Oid,
    seen: &mut Option<Oid>,
) -> Result<Option<TurnEnd>, ToolError> {
    let observed = store.read_ref(refname)?;
    if observed == *seen || observed.is_none() {
        *seen = observed;
        return Ok(None);
    }
    *seen = observed;
    let Some(head) = store.fetch_ref(refname)? else {
        return Ok(None);
    };
    *seen = Some(head.clone());
    let prompt = Session::open(store, prompt_head)?.transcript_len()?;
    let outcome = turn_outcome(&Session::open(store, &head)?, prompt)?;
    Ok(outcome.map(|outcome| (head, outcome)))
}

fn report_turn_end((head, outcome): TurnEnd) -> Result<(), ToolError> {
    println!("head {head}");
    match outcome {
        Ok(()) => {
            println!("status idle");
            Ok(())
        }
        Err(error) => {
            println!("status failed");
            println!("error {error}");
            Err(ToolError::code(1))
        }
    }
}

/// One node of a request's trace, as `GET /status/<request>?all=1` gives it:
/// milliseconds from the root's request, absent for what has not happened.
#[derive(Debug, PartialEq, Eq)]
struct TraceNode {
    arg_tree: String,
    requested: Option<i64>,
    started: Option<i64>,
    ended: Option<i64>,
}

/// Every node of the trace under `request`, root first.
fn dispatch_trace(server: &str, request: &Oid) -> Result<Vec<TraceNode>, String> {
    let body = http_get(server, &format!("/status/{request}?all=1"))?;
    let value: serde_json::Value = serde_json::from_str(&body)
        .map_err(|error| format!("the status of {request} is not JSON: {error}"))?;
    let mut nodes = Vec::new();
    trace_nodes(&value, &mut nodes);
    if nodes.is_empty() {
        return Err(format!("the server has no trace for {request}"));
    }
    Ok(nodes)
}

fn trace_nodes(value: &serde_json::Value, nodes: &mut Vec<TraceNode>) {
    match value {
        serde_json::Value::Object(fields) => {
            if let Some(arg_tree) = fields.get("arg_tree").and_then(|v| v.as_str()) {
                let time = |name: &str| fields.get(name).and_then(|v| v.as_i64());
                nodes.push(TraceNode {
                    arg_tree: arg_tree.to_string(),
                    requested: time("requested"),
                    started: time("started"),
                    ended: time("ended"),
                });
            }
            for child in fields.values() {
                trace_nodes(child, nodes);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                trace_nodes(item, nodes);
            }
        }
        _ => {}
    }
}

/// True once the whole dispatch is over: the ROOT of the trace has ended.
///
/// The server records a request's `ended` only after its promise is resolved
/// (`run_dispatch` in the server's `compute.rs` wraps `resolve_promise`, which
/// runs every child and `then` handler before it returns). A turn's later
/// steps and its tool calls are all such promises (`run-request-then` with the
/// step as the callback), so the root's `ended` means no step of this turn is
/// queued or running, and none will be.
///
/// A DETACHED job (`caos sub-run`: a `run_async` task, a subagent's relay) is
/// not in this trace at all, and may still be running. That does not matter
/// here: such a job only appends a task or child record to the session ref. It
/// never calls the model, so it cannot end the turn.
///
/// Only the root is asked. A child that was killed and caught has `started`
/// and no `ended` for good, and the dispatch is over all the same.
fn dispatch_finished(nodes: &[TraceNode]) -> bool {
    nodes.first().is_some_and(|root| root.ended.is_some())
}

fn print_trace(trace: &Result<Vec<TraceNode>, String>) {
    let show = |time: Option<i64>| time.map_or("-".to_string(), |ms| ms.to_string());
    match trace {
        Ok(nodes) => {
            for node in nodes {
                eprintln!(
                    "  {} requested={} started={} ended={}",
                    node.arg_tree,
                    show(node.requested),
                    show(node.started),
                    show(node.ended)
                );
            }
        }
        Err(error) => eprintln!("  (no trace: {error})"),
    }
}

/// `GET <path>` on the caos server, body only. `server` is `http://host[:port]`,
/// what `CAOS_SERVER_URL` holds. HTTP/1.0, so the reply is neither chunked nor
/// kept alive and ends where the connection does.
fn http_get(server: &str, path: &str) -> Result<String, String> {
    use std::net::{TcpStream, ToSocketAddrs};

    let hostport = server
        .strip_prefix("http://")
        .ok_or_else(|| format!("{server} is not an http:// URL"))?
        .split('/')
        .next()
        .unwrap_or_default();
    let address = if hostport.contains(':') {
        hostport.to_string()
    } else {
        format!("{hostport}:80")
    };
    let failed = |what: &str, error: std::io::Error| format!("{what} {address}: {error}");
    let peer = address
        .to_socket_addrs()
        .map_err(|error| failed("resolving", error))?
        .next()
        .ok_or_else(|| format!("{address} resolves to no address"))?;
    let mut stream = TcpStream::connect_timeout(&peer, Duration::from_secs(10))
        .map_err(|error| failed("connecting to", error))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .and_then(|()| stream.set_write_timeout(Some(Duration::from_secs(30))))
        .map_err(|error| failed("configuring the connection to", error))?;
    write!(stream, "GET {path} HTTP/1.0\r\nHost: {hostport}\r\n\r\n")
        .map_err(|error| failed("writing to", error))?;
    let mut reply = Vec::new();
    stream
        .read_to_end(&mut reply)
        .map_err(|error| failed("reading from", error))?;
    let reply = String::from_utf8_lossy(&reply);
    let (head, body) = reply
        .split_once("\r\n\r\n")
        .ok_or_else(|| format!("{address} sent no HTTP header"))?;
    let status = head.lines().next().unwrap_or_default();
    if status.split(' ').nth(1) != Some("200") {
        return Err(format!("{address} answered {path} with {status:?}"));
    }
    Ok(body.to_string())
}

/// How the turn whose entries start at `from` ended, if it has: `Ok` for an
/// answer or an interruption, `Err` with the step's failure message.
fn turn_outcome(
    view: &Session<'_>,
    from: u64,
) -> Result<Option<Result<(), String>>, ToolError> {
    for ordinal in (from..view.transcript_len()?).rev() {
        let (_, entry) = view
            .transcript_entry(ordinal)?
            .ok_or_else(|| ToolError::new(format!("missing transcript ordinal {ordinal}")))?;
        match entry.role {
            Role::User => return Ok(None),
            Role::Assistant if entry.tool_uses().next().is_some() => return Ok(None),
            Role::Assistant => return Ok(Some(Ok(()))),
            Role::System if entry.is_interrupt() => return Ok(Some(Ok(()))),
            Role::System if entry.actor == "llm-step" => {
                return Ok(Some(Err(text_blocks(&entry.blocks))))
            }
            Role::System => {}
        }
    }
    Ok(None)
}

fn parents(
    store: &GitStore,
    mut current: Oid,
    started_tool: Option<&String>,
) -> Result<(), ToolError> {
    let mut found_started_tool = started_tool.is_none();
    loop {
        if current == g3() {
            return Err(ToolError::new(
                "session spine reached G3 without a root",
            ));
        }
        let info = store.read_commit(&current).map_err(String::from)?;
        let kind = Kind::parse_message(&info.message)?;
        // The first parent is the spine; only a fork that merged content in
        // has a second.
        let allowed = if kind == Kind::SessionFork { 2 } else { 1 };
        if info.parents.is_empty() || info.parents.len() > allowed {
            return Err(ToolError::new(format!(
                "session commit {current} has {} parents",
                info.parents.len()
            )));
        }
        println!("{current} {}", kind.as_str());
        if !found_started_tool && kind == Kind::ToolStart {
            let id = started_tool.expect("checked as present");
            found_started_tool = Session::open(store, &current)?
                .tool(id)?
                .is_some_and(|tool| tool.status == CallStatus::Started);
        }
        let parent = info.parents[0].clone();
        if kind == Kind::SessionRoot {
            // G3, or the commit the root's content came from: anything but a
            // session commit.
            if parent != g3()
                && Kind::parse_message(&store.read_commit(&parent).map_err(String::from)?.message)
                    .is_ok()
            {
                return Err(ToolError::new(format!(
                    "session root {current} parents a session commit"
                )));
            }
            return if found_started_tool {
                Ok(())
            } else {
                let id = started_tool.expect("checked as present");
                Err(ToolError::new(format!(
                    "tool {id:?} has no started record on the session spine"
                )))
            };
        }
        current = parent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_repeated_source_trees_and_defaults() {
        let command = parse_args(vec![
            "root".to_string(),
            "--repo".to_string(),
            "/repo".to_string(),
            "--id".to_string(),
            "session".to_string(),
            "--title".to_string(),
            "Title".to_string(),
            "--source-tree".to_string(),
            format!("main={}", "a".repeat(40)),
            "--source-tree".to_string(),
            format!("docs={}", "b".repeat(40)),
        ])
        .unwrap();
        let ToolCommand::Root { source_trees, .. } = command else {
            panic!("wrong command")
        };
        assert_eq!(source_trees.len(), 2);

        let command = parse_args(vec![
            "wait-terminal".to_string(),
            "--repo".to_string(),
            "/repo".to_string(),
            "--ref".to_string(),
            "refs/test".to_string(),
            "--request".to_string(),
            "c".repeat(40),
        ])
        .unwrap();
        assert!(matches!(
            command,
            ToolCommand::WaitTerminal {
                timeout_secs: BACKSTOP_SECS,
                ..
            }
        ));

        let command = parse_args(vec![
            "turn".to_string(),
            "--repo".to_string(),
            "/repo".to_string(),
            "--id".to_string(),
            "session".to_string(),
            "--user".to_string(),
            "tester".to_string(),
            "--title".to_string(),
            "Title".to_string(),
            "--actor".to_string(),
            "tester".to_string(),
            "--text".to_string(),
            "hello".to_string(),
            "--secret-hash".to_string(),
            "e".repeat(40),
            "--configuration".to_string(),
            "f".repeat(40),
            "--source-tree".to_string(),
            format!("main={}", "a".repeat(40)),
        ])
        .unwrap();
        assert!(matches!(
            command,
            ToolCommand::Turn {
                head: None,
                source_trees,
                ..
            } if source_trees.len() == 1
        ));

        let command = parse_args(vec![
            "parents".to_string(),
            "--repo".to_string(),
            "/repo".to_string(),
            "--head".to_string(),
            "a".repeat(40),
            "--validate".to_string(),
        ])
        .unwrap();
        assert!(matches!(
            command,
            ToolCommand::Parents { validate: true, .. }
        ));

        let command = parse_args(vec![
            "parents".to_string(),
            "--repo".to_string(),
            "/repo".to_string(),
            "--head".to_string(),
            "a".repeat(40),
            "--started-tool".to_string(),
            "toolu_01".to_string(),
        ])
        .unwrap();
        assert!(matches!(
            command,
            ToolCommand::Parents {
                started_tool: Some(ref id),
                ..
            } if id == "toolu_01"
        ));
    }

    fn nodes(json: &str) -> Vec<TraceNode> {
        let mut nodes = Vec::new();
        trace_nodes(&serde_json::from_str(json).unwrap(), &mut nodes);
        nodes
    }

    #[test]
    fn a_dispatch_is_finished_when_its_root_has_ended() {
        let running = nodes(
            r#"{"arg_tree":"a","requested":0,"started":9,"children":[
                {"arg_tree":"b","requested":20,"started":25,"ended":40},
                {"arg_tree":"c","requested":50}]}"#,
        );
        assert_eq!(running.len(), 3);
        assert_eq!(running[2].started, None);
        assert!(!dispatch_finished(&running));

        let over = nodes(
            r#"{"arg_tree":"a","requested":0,"started":9,"ended":90,"children":[
                {"arg_tree":"b","requested":20,"started":25,"ended":40}]}"#,
        );
        assert!(dispatch_finished(&over));

        // A killed child never ends; the root's end still covers it.
        let caught = nodes(
            r#"{"arg_tree":"a","requested":0,"started":9,"ended":90,"children":[
                {"arg_tree":"b","requested":20,"started":25}]}"#,
        );
        assert!(dispatch_finished(&caught));
    }

    #[test]
    fn no_trace_is_not_a_finished_dispatch() {
        assert!(!dispatch_finished(&nodes("null")));
    }
}
