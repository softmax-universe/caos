//! How long each call took, carried from the tool server to the `Stop` hook.
//!
//! The server and the client measure a call after the step has recorded it, so
//! their `timing:` lines reach the model in the call's result but not the
//! session: a call's record is what the tool said, byte for byte. Without them
//! a recorded session cannot say which call was slow, or whether the time was
//! the tool's, the step's or the wire's.
//!
//! The tool server (`serve`) and the hooks are different processes with no
//! channel between them, so a call's timing travels through a spool file per
//! Claude Code session, one line per call. The `Stop` hook takes the file and
//! sends its lines with the stop (`llm-step --record=stop --timings=...`), which
//! writes them as ONE system entry ahead of the closing message: a call costs no
//! extra request, and neither does a turn. A call that finishes after its turn
//! ended (a background task) is in the next turn's entry.
//!
//! Everything here is best effort: a timing that cannot be written or recorded
//! is lost, and never fails a call or a hook.

use std::io::Write;
use std::path::PathBuf;

/// The first line of a recorded entry, so a reader can tell it from any other
/// system entry and knows the line format.
pub(super) const HEADER: &str = "caos-timings v1";

/// One line per call: its id, then these fields, tab separated.
///
/// `call-id  tool  received(UTC)  round-trip  server`
///
/// `server` is the server's own line without its `timing: ` prefix (it says how
/// much of the time was the step, and names the step's trace), empty when the
/// answer carried none.
pub(super) struct Call<'a> {
    pub id: &'a str,
    pub tool: &'a str,
    pub received: &'a str,
    pub round_trip: f64,
    pub server: Option<&'a str>,
}

impl Call<'_> {
    fn line(&self) -> String {
        let field = |text: &str| text.replace(['\t', '\n', '\r'], " ");
        format!(
            "{}\t{}\t{}\t{:.1}s\t{}\n",
            field(self.id),
            field(self.tool),
            field(self.received),
            self.round_trip,
            field(self.server.unwrap_or("")),
        )
    }
}

/// The spool file for a Claude Code session. `None` for an id that is not a
/// plain file name: the id comes from a tool argument, so it is not trusted
/// to be one.
fn spool(claude_session: &str) -> Option<PathBuf> {
    let plain = !claude_session.is_empty()
        && claude_session.len() <= 128
        && claude_session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then(|| {
        std::env::temp_dir()
            .join("caos-call-timings")
            .join(format!("{claude_session}.tsv"))
    })
}

/// Note one call's timing for the next `Stop` hook of its session.
pub(super) fn note(claude_session: &str, call: &Call<'_>) {
    let Some(path) = spool(claude_session) else {
        return;
    };
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // One `write` of a whole line on an append-mode file: calls finish on
        // threads of their own, and lines must not interleave.
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?
            .write_all(call.line().as_bytes())
    };
    if let Err(error) = write() {
        eprintln!("caos mcp serve: the call's timing was not noted: {error}");
    }
}

/// Everything noted since the last take, as the text of a timing entry; `None`
/// when there is nothing. The file is moved aside first, so a call that
/// finishes meanwhile starts a new one instead of being lost with this.
pub(super) fn take(claude_session: &str) -> Option<String> {
    let path = spool(claude_session)?;
    let taken = path.with_extension(format!("{}.taken", std::process::id()));
    std::fs::rename(&path, &taken).ok()?;
    let lines = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    (!lines.trim().is_empty()).then(|| format!("{HEADER}\n{lines}"))
}

/// Put back what [`take`] returned and could not be recorded, ahead of anything
/// noted since, for the next `Stop` to try again.
pub(super) fn give_back(claude_session: &str, text: &str) {
    let Some(path) = spool(claude_session) else {
        return;
    };
    let lines = text
        .strip_prefix(HEADER)
        .unwrap_or(text)
        .trim_start_matches('\n');
    let newer = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::write(&path, format!("{lines}\n{newer}").replace("\n\n", "\n"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call<'a>(id: &'a str, server: Option<&'a str>) -> Call<'a> {
        Call {
            id,
            tool: "run caos-std/edit",
            received: "2026-12-03T01:30:44Z",
            round_trip: 32.2,
            server,
        }
    }

    /// A line is one line of five tab separated fields, whatever the text.
    #[test]
    fn a_line_has_five_fields_on_one_line() {
        let line = call("toolu_1", Some("server 32.2s\n(step\t32.2s)")).line();
        assert_eq!(line.matches('\n').count(), 1, "{line:?}");
        assert!(line.ends_with('\n'));
        assert_eq!(line.trim_end().split('\t').count(), 5, "{line:?}");
        assert_eq!(
            call("toolu_2", None).line(),
            "toolu_2\trun caos-std/edit\t2026-12-03T01:30:44Z\t32.2s\t\n"
        );
    }

    /// An id that is not a plain name has no spool file, so a tool argument
    /// cannot name a path.
    #[test]
    fn only_a_plain_session_id_names_a_file() {
        assert!(spool("c6a7b0de-35d7-4f61-8f3f-8a6a6c1c4e11").is_some());
        for bad in ["", "../x", "a/b", "a b", ".", &"x".repeat(129)] {
            assert!(spool(bad).is_none(), "{bad:?}");
        }
    }

    /// What is noted comes back once, under the header; a second take finds
    /// nothing; a given-back text is taken again ahead of newer lines.
    #[test]
    fn notes_are_taken_once_and_can_be_given_back() {
        let session = format!("test-timings-{}", std::process::id());
        assert_eq!(take(&session), None);
        note(&session, &call("toolu_a", Some("server 1.0s")));
        note(&session, &call("toolu_b", None));
        let text = take(&session).expect("two notes");
        assert!(text.starts_with("caos-timings v1\ntoolu_a\t"), "{text}");
        assert_eq!(text.lines().count(), 3, "{text}");
        assert_eq!(take(&session), None);
        note(&session, &call("toolu_c", None));
        give_back(&session, &text);
        let again = take(&session).expect("given back");
        let ids: Vec<&str> = again
            .lines()
            .skip(1)
            .map(|l| l.split('\t').next().unwrap())
            .collect();
        assert_eq!(ids, ["toolu_a", "toolu_b", "toolu_c"], "{again}");
        assert_eq!(take(&session), None);
    }
}
