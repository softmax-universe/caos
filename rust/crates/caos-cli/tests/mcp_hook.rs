//! Exercise the hook protocol in the real CLI process, not just its worker.
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn prompt_refusal_flushes_the_end_log_and_exits_two() {
    check_refusal(
        &["--server=http://127.0.0.1:9", "mcp", "hook"],
        "NOT attached",
    );
}

#[test]
fn absent_server_flushes_the_end_log_and_exits_two() {
    check_refusal(&["mcp", "hook"], "no caos server");
}

fn check_refusal(args: &[&str], reason: &str) {
    let home = tempfile::tempdir().unwrap();
    let log = home.path().join("hooks.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_caos-cli"))
        .args(args)
        .env("HOME", home.path())
        .env("CAOS_CC_HOOK_LOG", &log)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(
        br#"{"hook_event_name":"UserPromptSubmit","session_id":"refusal-process","prompt":"/fork-caos-session invalid"}"#,
    ).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains(reason), "{stderr}");
    assert!(stderr.contains("NOT recorded"), "{stderr}");
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("start UserPromptSubmit"), "{log}");
    assert!(log.contains("end UserPromptSubmit"), "{log}");
    assert!(log.contains("ERR"), "{log}");
}
