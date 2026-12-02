//! Pure MCP helpers shared by host clients and the HTTP server.
use serde_json::Value;

/// Recorded Claude Code sessions have a separate namespace.
pub const SESSION_PREFIX: &str = "cc/";

/// Supply the protocol validator, keeping this crate independent of the session
/// implementation (and its git/compression dependencies).
pub fn session_id_for(
    claude_session: &str,
    validate: impl FnOnce(&str) -> Result<(), String>,
) -> Result<String, String> {
    let id = format!("{SESSION_PREFIX}{claude_session}");
    validate(&id)?;
    Ok(id)
}

/// `(is_error, text)` for a call's recorded output, given which of `complete`,
/// `failed` and `cancelled` it is.
pub fn tool_outcome(status: &str, observation: &[u8]) -> Result<(bool, String), String> {
    match status {
        "complete" => {
            let value: Value = serde_json::from_slice(observation)
                .map_err(|error| format!("parsing tool observation: {error}"))?;
            let is_error = value
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let content = value
                .get("content")
                .map(tool_result_text)
                .unwrap_or_else(|| tool_result_text(&value));
            Ok((is_error, content))
        }
        "failed" => {
            let value: Value = serde_json::from_slice(observation).unwrap_or_else(|_| {
                Value::String(String::from_utf8_lossy(observation).into_owned())
            });
            Ok((true, tool_result_text(&value)))
        }
        "cancelled" => Ok((true, String::from_utf8_lossy(observation).into_owned())),
        other => Err(format!("a tool result has no status {other:?}")),
    }
}

pub fn tool_result_text(value: &Value) -> String {
    if let Some(blocks) = value.as_array() {
        let text = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>();
        if !text.is_empty() {
            return text.join("\n");
        }
    }
    value
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| serde_json::to_string(value).unwrap_or_else(|_| "null".to_string()))
}

pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_id_is_namespaced_then_validated() {
        assert_eq!(
            session_id_for("abc", |id| {
                assert_eq!(id, "cc/abc");
                Ok(())
            })
            .unwrap(),
            "cc/abc"
        );
        assert_eq!(
            session_id_for("bad", |_| Err("refused".into())),
            Err("refused".into())
        );
    }

    #[test]
    fn outcomes_preserve_text_errors_and_structured_fallbacks() {
        let observation = json!({"is_error":true,"content":[{"type":"image","data":"ignored"},{"type":"text","text":"one"},{"type":"text","text":"two"}]}).to_string();
        assert_eq!(
            tool_outcome("complete", observation.as_bytes()).unwrap(),
            (true, "one\ntwo".into())
        );
        assert_eq!(
            tool_outcome("failed", b"plain failure").unwrap(),
            (true, "plain failure".into())
        );
        assert_eq!(
            tool_outcome("cancelled", b"cancel").unwrap(),
            (true, "cancel".into())
        );
        assert!(tool_outcome("complete", b"not json").is_err());
        assert!(tool_outcome("unknown", b"").is_err());
        for value in [json!("text"), json!({"k":"v"}), json!([]), Value::Null] {
            let expected = value
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| value.to_string());
            assert_eq!(tool_result_text(&value), expected);
        }
    }

    #[test]
    fn encoding_preserves_only_the_unreserved_ascii_set() {
        for byte in 0..=127u8 {
            let input = String::from(byte as char);
            let expected = if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                input.clone()
            } else {
                format!("%{byte:02X}")
            };
            assert_eq!(percent_encode(&input), expected);
        }
        assert_eq!(percent_encode("cc/a +é"), "cc%2Fa%20%2B%C3%A9");
    }
}
