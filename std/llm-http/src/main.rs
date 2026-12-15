//! llm-http: the model, as a client of the Anthropic Messages API over HTTP.
//!
//! `llm-step` never calls a model itself. It runs a request for every round
//! (`dispatch_model_round` there) and this worker is the one it runs unless
//! its caller names another. The contract is the one every model request
//! meets:
//!
//!   message     the request body, as JSON: what is POSTed to `/v1/messages`
//!   request-id  what makes one round's request differ from another's. The
//!               caller chooses it and nothing here reads it.
//!   (result)    the API's response JSON, as a blob
//!
//! and two arguments of its own:
//!
//!   base-url    where the API is, when it is not `DEFAULT_BASE_URL` (a test
//!               names its stub)
//!   affinity    the key of a resident process (design/daemons.md). llm-step
//!               passes its session.
//!
//! The API key is the `anthropic-api-key` secret, granted to THIS image and to
//! nothing that calls it: the step that asks for a round never holds the key.
//!
//! A reply that stops at the token cap is continued here, by sending what the
//! model has said so far back as an assistant prefill, so the caller gets one
//! reply for one round whatever it took to produce.
//!
//! RESIDENT. A round is a job, and a turn is many rounds, so a job that names
//! an `affinity` on this image (std/llm-step-runtime declares it resident) is
//! answered by a process that stays: it finishes with `caos next` and the
//! server hands it the session's next round. Nothing is kept between jobs but
//! the process; every job reads its own arguments and its own secret. The
//! program is baked into the image (std/image-with-worker), so the key
//! `(base, affinity)` names this code and no other.

use std::fs;
use std::process::ExitCode;

use llm_client::{post_messages, DEFAULT_BASE_URL};
use serde_json::{json, Value};
use worker_common::{arg, caos, path, read_arg, read_arg_opt, scratch, secret};

/// How many times a reply that stopped at the token cap is continued before it
/// is returned as it stands, still saying `max_tokens`.
const MAX_CONTINUATIONS: u32 = 8;

fn main() -> ExitCode {
    let mut job = 0u32;
    loop {
        job += 1;
        let timing = Timing::start();
        // Which of this process's jobs this is: what shows, in a round's
        // timing, that it was answered by a process that had stayed.
        timing.phase(&format!("job {job}"));
        let outcome = run(&timing);
        timing.phase("exit");
        timing.leave();
        if let Err(error) = outcome {
            // A failed round ends the process: the job fails, and the next
            // round starts a new one.
            eprintln!("llm-http: {error}");
            return ExitCode::FAILURE;
        }
        if !stays() {
            return ExitCode::SUCCESS;
        }
        // `caos next` posts this job's result and returns with the next job's
        // arguments at /cas/args: 0 for a job, 10 to leave.
        match std::process::Command::new("caos").arg("next").status() {
            Ok(status) if status.success() => {}
            Ok(status) if status.code() == Some(10) => return ExitCode::SUCCESS,
            Ok(status) => {
                eprintln!("llm-http: caos next: {status}");
                return ExitCode::FAILURE;
            }
            Err(error) => {
                eprintln!("llm-http: running caos next: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
}

/// Whether to stay for the next round: the image allows it and the job is
/// keyed. `caos next` is refused otherwise, and a refusal would fail a job
/// that had succeeded.
fn stays() -> bool {
    std::env::var_os("CAOS_RESIDENT").is_some_and(|value| value == "1")
        && std::path::Path::new(&arg("affinity")).exists()
}

fn run() -> Result<(), String> {
    let api_key = secret("anthropic-api-key")?;
    let base_url = read_arg_opt("base-url")?.unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
    let body: Value = serde_json::from_str(&read_arg("message")?)
        .map_err(|error| format!("message is not JSON: {error}"))?;
    let status = |text: &str| eprintln!("llm-http: {text}");
    let reply = converse(&body, &status, &|request| {
        post_messages(&base_url, &api_key, request, &status)
    })?;
    let out = scratch("llm-http")?.join("response");
    fs::write(&out, reply.to_string()).map_err(|error| format!("writing the reply: {error}"))?;
    caos(["put", path(&out), "/cas/out"])
}

/// One round: `body` sent with `post`, and sent again with the reply so far as
/// an assistant prefill for as long as the model stops at the token cap. The
/// result is the last response, with `content` holding every block of the
/// round in order.
fn converse(
    body: &Value,
    status: &dyn Fn(&str),
    post: &dyn Fn(&Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let model = body["model"].as_str().unwrap_or("the model").to_string();
    let cap = &body["max_tokens"];
    let mut messages = body["messages"]
        .as_array()
        .cloned()
        .ok_or("message has no messages array")?;
    let mut blocks = Vec::new();
    let mut continuation = 0u32;
    loop {
        if continuation == 0 {
            status(&format!("calling {model}…"));
        } else {
            status(&format!(
                "{model} hit the {cap}-token cap; continuing ({continuation}/{MAX_CONTINUATIONS})…"
            ));
        }
        let mut request = body.clone();
        request["messages"] = Value::Array(messages.clone());
        let started = std::time::Instant::now();
        let mut response = post(&request)?;
        status(&format!(
            "{model} answered in {:.1}s",
            started.elapsed().as_secs_f64()
        ));
        let round = response["content"]
            .as_array()
            .cloned()
            .ok_or("API response has no content array")?;
        blocks.extend(round.iter().cloned());
        if response["stop_reason"] == "max_tokens" && continuation < MAX_CONTINUATIONS {
            messages.push(json!({"role": "assistant", "content": round}));
            continuation += 1;
            continue;
        }
        response["content"] = Value::Array(blocks);
        return Ok(response);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn reply(text: &str, stop: &str) -> Value {
        json!({"content": [{"type": "text", "text": text}], "stop_reason": stop})
    }

    #[test]
    fn a_capped_reply_is_continued_with_a_prefill_and_returned_whole() {
        let body = json!({
            "model": "m",
            "max_tokens": 8,
            "messages": [{"role": "user", "content": "go"}],
        });
        let sent = RefCell::new(Vec::new());
        let post = |request: &Value| {
            sent.borrow_mut().push(request.clone());
            Ok(match sent.borrow().len() {
                1 => reply("one", "max_tokens"),
                _ => reply("two", "end_turn"),
            })
        };
        let response = converse(&body, &|_| {}, &post).unwrap();
        assert_eq!(response["stop_reason"], "end_turn");
        assert_eq!(
            response["content"],
            json!([{"type": "text", "text": "one"}, {"type": "text", "text": "two"}])
        );
        let sent = sent.borrow();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], body);
        assert_eq!(
            sent[1]["messages"],
            json!([
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": [{"type": "text", "text": "one"}]},
            ])
        );
    }

    #[test]
    fn a_reply_that_never_converges_is_returned_still_capped() {
        let body = json!({"model": "m", "max_tokens": 8, "messages": []});
        let calls = RefCell::new(0u32);
        let post = |_: &Value| {
            *calls.borrow_mut() += 1;
            Ok(reply("more", "max_tokens"))
        };
        let response = converse(&body, &|_| {}, &post).unwrap();
        assert_eq!(response["stop_reason"], "max_tokens");
        assert_eq!(*calls.borrow(), MAX_CONTINUATIONS + 1);
        assert_eq!(
            response["content"].as_array().unwrap().len() as u32,
            MAX_CONTINUATIONS + 1
        );
    }
}
