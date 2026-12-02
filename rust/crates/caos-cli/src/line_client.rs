//! Line-oriented talk/chat argument parsing and presentation.

use super::*;

pub fn default_title(message: &str) -> String {
    const MAX_CHARS: usize = 60;
    let compact = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= MAX_CHARS {
        compact
    } else {
        compact
            .chars()
            .take(MAX_CHARS - 1)
            .chain(std::iter::once('…'))
            .collect()
    }
}

pub fn cli_chat(t: &GitTransport, args: &[String]) -> Result<(), String> {
    let Some(id) = args.first().filter(|argument| !argument.starts_with('-')) else {
        return Err("usage: caos chat <session> [-m <message>] [options]".to_string());
    };
    let parsed = parse_cli_args(&args[1..], false)?;
    run_line_client(t, Some(id), parsed)
}

pub fn cli_talk(t: &GitTransport, args: &[String]) -> Result<(), String> {
    let parsed = parse_cli_args(args, true)?;
    let name = parsed.name.clone();
    run_line_client(t, name.as_deref(), parsed)
}

#[derive(Default)]
pub(super) struct LineArgs {
    pub(super) name: Option<String>,
    pub(super) new: bool,
    pub(super) log: bool,
    pub(super) message: Option<String>,
    pub(super) options: TurnOptions,
}

pub(super) fn parse_cli_args(
    args: &[String],
    positional_message: bool,
) -> Result<LineArgs, String> {
    let mut parsed = LineArgs::default();
    let mut message_from_flag = false;
    let mut message_from_position = false;
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        let next = |index: &mut usize| -> Result<String, String> {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("{argument} needs a value"))
        };
        match argument.as_str() {
            "-c" | "--session" | "--conversation" if positional_message => {
                parsed.name = Some(next(&mut index)?)
            }
            "-m" | "--message" => {
                if message_from_position {
                    return Err(
                        "pass the prompt either positionally or with -m, not both".to_string()
                    );
                }
                parsed.message = Some(next(&mut index)?);
                message_from_flag = true;
            }
            "--new" if positional_message => parsed.new = true,
            "--log" => parsed.log = true,
            "--base" => parsed.options.base = Some(next(&mut index)?),
            "--source-tree" => parsed.options.source_tree = Some(next(&mut index)?),
            "--system" => parsed.options.system = Some(next(&mut index)?),
            "--system-file" => parsed.options.system_file = Some(next(&mut index)?),
            "--model" => parsed.options.model = Some(next(&mut index)?),
            "--base-url" => parsed.options.base_url = Some(next(&mut index)?),
            "--username" => parsed.options.username = Some(next(&mut index)?),
            "-h" | "--help" => return Err("see `caos --help`".to_string()),
            other if positional_message && !other.starts_with('-') => {
                if message_from_flag {
                    return Err(
                        "pass the prompt either positionally or with -m, not both".to_string()
                    );
                }
                if message_from_position {
                    return Err(
                        "talk accepts one prompt; quote prompts containing spaces".to_string()
                    );
                }
                parsed.message = Some(other.to_string());
                message_from_position = true;
            }
            other if parsed.options.take_image_arg(other) => {}
            other => return Err(format!("unknown chat option {other:?}")),
        }
        index += 1;
    }
    Ok(parsed)
}

pub(super) fn run_line_client(
    t: &GitTransport,
    explicit_name: Option<&str>,
    parsed: LineArgs,
) -> Result<(), String> {
    let (id, fresh) = pick_session(t, explicit_name, parsed.new)?;
    if parsed.log {
        let load = session_load(t, &id)?.ok_or_else(|| format!("no session {id:?}"))?;
        print_replay(&load.replay, &mut std::io::stdout())?;
        return Ok(());
    }
    eprintln!("[session {id}{}]", if fresh { " — new" } else { "" });
    let require_absent = parsed.new && fresh;
    if let Some(message) = parsed.message {
        run_line_turn(t, &parsed.options, &id, &message, require_absent)
            .map_err(|(error, _)| error)?;
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        let mut message = String::new();
        std::io::stdin()
            .read_to_string(&mut message)
            .map_err(|error| format!("reading message: {error}"))?;
        return run_line_turn(t, &parsed.options, &id, &message, require_absent)
            .map_err(|(error, _)| error);
    }
    let mut line = String::new();
    let mut require_absent = require_absent;
    loop {
        eprint!("> ");
        std::io::stderr()
            .flush()
            .map_err(|error| error.to_string())?;
        line.clear();
        if std::io::stdin()
            .read_line(&mut line)
            .map_err(|error| format!("reading message: {error}"))?
            == 0
        {
            return Ok(());
        }
        if !line.trim().is_empty() {
            match run_line_turn(t, &parsed.options, &id, &line, require_absent) {
                Ok(()) => require_absent = false,
                Err((error, admitted)) => {
                    if admitted {
                        require_absent = false;
                    }
                    eprintln!("talk: {error}");
                }
            }
        }
    }
}

/// Run the request that answers a message, to its end.
pub(super) fn run_request(t: &GitTransport, id: &str, request: &str) -> Result<(), String> {
    oid(request, "request")?;
    let secrets = session_secrets(id)?;
    let server = t.server_url()?;
    compute_client_request_with_secrets(&server, request, &secrets).map(|_| ())
}

pub(super) fn run_line_turn(
    t: &GitTransport,
    options: &TurnOptions,
    id: &str,
    message: &str,
    require_absent: bool,
) -> Result<(), (String, bool)> {
    let before = transcript_len(t, id).map_err(|error| (error, false))?;
    let request = submit_line_message(t, options, id, message, require_absent)
        .map_err(|error| (error, false))?;
    (|| {
        if let Some(request) = request {
            // Nothing records which request answers a message, so say it.
            eprintln!("[request {request}]");
            run_request(t, id, &request)?;
        }
        let load = session_load(t, id)?
            .ok_or_else(|| format!("session {id:?} disappeared after its request"))?;
        for event in &load.replay.activity {
            if let TurnEvent::ToolCall { summary, .. } = event {
                println!("{summary}");
            }
        }
        for turn in load.replay.turns.iter().skip(before) {
            if turn.role == SessionRole::Agent {
                println!("{}", turn.message);
            }
        }
        Ok(())
    })()
    .map_err(|error| (error, true))
}

pub(super) fn transcript_len(t: &GitTransport, id: &str) -> Result<usize, String> {
    let store = open_store(t)?;
    let Some((_, head)) = fetch_head(t, &store, id)? else {
        return Ok(0);
    };
    usize::try_from(Session::open(&store, &head)?.transcript_len()?)
        .map_err(|_| "session transcript is too long".to_string())
}

pub(super) fn print_replay(replay: &SessionReplay, output: &mut impl Write) -> Result<(), String> {
    for turn in &replay.turns {
        writeln!(output, "{}: {}", turn.author, turn.message)
            .map_err(|error| format!("printing session: {error}"))?;
    }
    Ok(())
}
