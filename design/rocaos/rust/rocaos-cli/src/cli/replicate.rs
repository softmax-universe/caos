//! `rocaos replicate <src> <dst>`: one cycle, or a bounded or endless poll.

use std::{thread, time::Duration};

use rocaos_cli::{
    replicate::{cycle, prepare, Endpoint, Options},
    Error, Result, EXIT_CORRUPTION,
};

use super::{line, read_token, Args};

pub fn run(args: &Args) -> Result<()> {
    args.allow(&[
        "--refs",
        "--delete-missing-refs",
        "--workspaces",
        "--workspace",
        "--poll-ms",
        "--max-cycles",
        "--verify",
        "--bearer-token-file",
        "--json",
    ])?;
    let [src, dst] = args.exactly(1)?;
    let poll = args.value::<u64>("--poll-ms")?;
    let max = args.value::<u64>("--max-cycles")?;
    if max.is_some() && poll.is_none() {
        return Err(Error::usage("--max-cycles needs --poll-ms"));
    }
    if max == Some(0) {
        return Err(Error::usage("--max-cycles is at least 1"));
    }
    let named = args.values("--workspace");
    let options = Options {
        prefix: args.value("--refs")?.unwrap_or_default(),
        delete_missing: args.has("--delete-missing-refs"),
        workspaces: args.has("--workspaces") || !named.is_empty(),
        named,
        verify: args.has("--verify"),
    };
    let token = read_token(args)?;
    let src = Endpoint::parse(src, token.as_deref())?;
    let dst = Endpoint::parse(dst, token.as_deref())?;
    prepare(&src, &dst)?;

    let max = if poll.is_some() { max.unwrap_or(u64::MAX) } else { 1 };
    let mut done = 0;
    loop {
        done += 1;
        match cycle(&src, &dst, &options) {
            Ok(report) => {
                let fields = report.fields();
                if args.has("--json") {
                    let body: String =
                        fields.iter().map(|(k, v)| format!(",\"{k}\":{v}")).collect();
                    line(format!("{{\"cycle\":{done}{body}}}"))?;
                } else {
                    let body: String = fields.iter().map(|(k, v)| format!(" {k}={v}")).collect();
                    line(format!("cycle {done}:{body}"))?;
                }
            }
            // A follower outlives a restarting primary; damage stops it.
            Err(e) if done < max && e.code != EXIT_CORRUPTION => {
                eprintln!("rocaos: replicate cycle {done}: {e}")
            }
            Err(e) => return Err(e),
        }
        if done >= max {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(poll.unwrap_or_default()));
    }
}
