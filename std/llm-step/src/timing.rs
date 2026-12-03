//! Where one run of the step spent its time.
//!
//! Every run records its phases (`state.open`, `tool dispatch run_tool`, a push
//! and so on, each with the milliseconds since the run began) and, as it
//! leaves, puts them at `/cas/out-trace`. That is perf data, and it rides
//! ALONGSIDE the result, never inside it (README.md, "Workers may leave perf
//! data"): a result is content-addressed and keys everything downstream, so
//! numbers that change every run would make every consumer miss. It is also
//! out of the model's sight, so recording it always costs no tokens. Read it
//! with `caos-std/read-trace` and `perf`.
//!
//! `CAOS_STEP_TIMING` still echoes each phase to stderr as it happens, for
//! someone running the step by hand. It is off by default for the same reason
//! the data goes out of band: stderr can end up in front of the model.
//!
//! Phase names are fixed labels and tool names, never arguments or paths, so
//! nothing in the data is a secret.

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();
static PHASES: Mutex<Vec<(u128, String)>> = Mutex::new(Vec::new());

/// The file format's first line. A reader can tell the format from it.
const HEADER: &str = "llm-step timing v1";

pub fn start() {
    let _ = START.set(Instant::now());
}

/// Note that `name` just finished, `ms` after the run began.
pub fn phase(name: &str) {
    let ms = START.get_or_init(Instant::now).elapsed().as_millis();
    if std::env::var_os("CAOS_STEP_TIMING").is_some() {
        eprintln!("llm-step timing: {ms}ms {name}");
    }
    if let Ok(mut phases) = PHASES.lock() {
        phases.push((ms, name.to_string()));
    }
}

/// The recorded phases as the text left at `/cas/out-trace`: the header, then
/// one `<ms>\t<name>` line per phase.
fn render(phases: &[(u128, String)]) -> String {
    let mut text = format!("{HEADER}\n");
    for (ms, name) in phases {
        // A name is one line: a newline in it would forge a phase.
        let name = name.replace(['\n', '\t'], " ");
        text.push_str(&format!("{ms}\t{name}\n"));
    }
    text
}

/// Leave the recorded phases at `/cas/out-trace`. Best effort: perf data never
/// fails a step, so a refusal is reported on stderr and nothing more.
pub fn leave() {
    if !std::path::Path::new("/cas").is_dir() {
        return;
    }
    let phases = match PHASES.lock() {
        Ok(phases) => phases.clone(),
        Err(_) => return,
    };
    let text = render(&phases);
    let file = match worker_common::scratch("step-timing") {
        Ok(dir) => dir.join("phases"),
        Err(error) => {
            eprintln!("llm-step: timing not left: {error}");
            return;
        }
    };
    if let Err(error) = std::fs::write(&file, text) {
        eprintln!("llm-step: timing not left: writing {}: {error}", file.display());
        return;
    }
    if let Err(error) = worker_common::caos(["put", &file.to_string_lossy(), "/cas/out-trace"]) {
        eprintln!("llm-step: timing not left: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_is_a_header_and_one_line_per_phase() {
        let phases = vec![(3, "state.open".to_string()), (40, "exit".to_string())];
        assert_eq!(render(&phases), "llm-step timing v1\n3\tstate.open\n40\texit\n");
    }

    #[test]
    fn a_name_cannot_forge_a_line() {
        let phases = vec![(1, "a\n99\tforged".to_string())];
        assert_eq!(render(&phases), "llm-step timing v1\n1\ta 99 forged\n");
    }
}
