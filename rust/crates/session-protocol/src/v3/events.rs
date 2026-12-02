//! Execution history belongs to commits, never to the content tree.
use super::canonical::{canonical_bytes, parse_canonical};
use super::{records::*, Kind};
use crate::v3::Error;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "event",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Event {
    Tool(CallRecord),
    Async(AsyncRecord),
    Child(ChildRecord),
    Publication(PublicationRecord),
    Payload {
        path: String,
        #[serde(with = "payload_bytes")]
        bytes: Vec<u8>,
    },
}

// New commits use standard padded base64. Legacy integer arrays remain readable.
mod payload_bytes {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Encoded {
            Base64(String),
            Legacy(Vec<u8>),
        }
        match Encoded::deserialize(deserializer)? {
            Encoded::Base64(text) => STANDARD.decode(text).map_err(serde::de::Error::custom),
            Encoded::Legacy(bytes) => Ok(bytes),
        }
    }
}

pub fn encode(kind: Kind, events: &[Event]) -> Vec<u8> {
    let mut bytes = kind.message();
    bytes.push(b'\n');
    bytes
        .extend(canonical_bytes(&serde_json::json!({"events": events})).expect("events serialize"));
    bytes
}

pub fn decode(bytes: &[u8]) -> Result<(Kind, Vec<Event>), Error> {
    let split = bytes
        .windows(2)
        .position(|s| s == b"\n\n")
        .ok_or("missing session events")?;
    let kind = Kind::parse(std::str::from_utf8(&bytes[..split]).map_err(|e| e.to_string())?)?;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        events: Vec<Event>,
    }
    let body: Body =
        serde_json::from_value(parse_canonical(&bytes[split + 2..])?).map_err(|e| e.to_string())?;
    for event in &body.events {
        match event {
            Event::Tool(r) => r.validate()?,
            Event::Async(r) => r.validate()?,
            Event::Child(r) => r.validate()?,
            Event::Publication(r) => r.validate()?,
            Event::Payload { path, .. } => super::paths::validate_tree_path(path)?,
        }
    }
    Ok((kind, body.events))
}
