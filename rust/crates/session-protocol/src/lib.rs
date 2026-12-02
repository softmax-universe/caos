//! Session protocol: naming, records, transitions and validation shared by
//! the host client and workers (design/chat.md).
//!
//! The historical `v3` module path is an API name, not the content format:
//! new sessions use v7, v6 sessions remain readable, and v5 has an explicit
//! migration. Ref names use their independent v4 namespace. The v3 genesis
//! and ID domain separators are immutable wire constants, not version labels.

pub mod v3;
