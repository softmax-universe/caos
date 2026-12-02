//! Errors shared by protocol readers, writers and storage adapters.
//!
//! Match structural variants for recovery. `Invalid` carries diagnostics for
//! rejected protocol input; its text is not a stable classification API.
//! Conversion to `String` is only for existing client/worker API boundaries.
use std::fmt;

use super::tree::StoreError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid(String),
    NoSuchPath {
        path: String,
    },
    NotDirectory {
        path: String,
        component: String,
    },
    Store(StoreError),
    Git {
        action: String,
        status: Option<i32>,
        stderr: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => message.fmt(f),
            Self::NoSuchPath { path } => write!(f, "no such path: {path}"),
            Self::NotDirectory { path, component } => {
                if path == component {
                    write!(f, "path {path}: is a file")
                } else {
                    write!(f, "path {path}: {component} is a file")
                }
            }
            Self::Store(error) => error.fmt(f),
            Self::Git {
                action,
                status,
                stderr,
            } => {
                if stderr.is_empty() {
                    write!(f, "{action} failed (exit code {status:?})")
                } else {
                    stderr.fmt(f)
                }
            }
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            _ => None,
        }
    }
}
impl From<String> for Error {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}
impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Self::Invalid(message.into())
    }
}
impl From<StoreError> for Error {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}
impl From<Error> for StoreError {
    fn from(error: Error) -> Self {
        match error {
            Error::Store(error) => error,
            other => Self::Other(other.to_string()),
        }
    }
}
impl From<String> for StoreError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}
impl From<Error> for String {
    fn from(error: Error) -> Self {
        error.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v3::{MemoryStore, Mode, ObjectStore, Oid, Snapshot, TreeBuilder};
    use std::error::Error as _;

    #[test]
    fn missing_paths_and_non_directory_components_are_structural() {
        let mut store = MemoryStore::new();
        let mut builder = TreeBuilder::from(None);
        builder.put("file", Mode::Blob, b"contents".to_vec());
        let tree = builder.build(&mut store).unwrap();
        let snapshot = Snapshot::new(&store, tree);
        assert!(
            matches!(snapshot.list("missing"), Err(Error::NoSuchPath { path }) if path == "missing")
        );
        assert!(
            matches!(snapshot.list("file"), Err(Error::NotDirectory { path, component }) if path == "file" && component == "file")
        );
        assert!(
            matches!(snapshot.entry("file/child"), Err(Error::NotDirectory { path, component }) if path == "file/child" && component == "file")
        );
        assert_eq!(snapshot.entry("missing").unwrap(), None);
    }

    #[test]
    fn storage_variants_and_error_sources_survive_conversion() {
        let store = MemoryStore::new();
        let oid = Oid::parse(&"a".repeat(40), "test").unwrap();
        let missing = store.read_blob(&oid).unwrap_err();
        let error = Error::from(missing.clone());
        assert!(matches!(&error, Error::Store(StoreError::Missing(found)) if found == &oid));
        assert!(error.source().is_some());
        assert_eq!(StoreError::from(error.clone()), missing);
        assert_eq!(String::from(error), format!("missing object {oid}"));
    }

    #[cfg(feature = "git-cli")]
    #[test]
    fn repository_open_reports_typed_git_failure() {
        let directory = tempfile::tempdir().unwrap();
        let error = crate::v3::GitStore::open(directory.path(), None)
            .err()
            .unwrap();
        assert!(
            matches!(error, Error::Git { action, status: Some(128), .. } if action == "git rev-parse")
        );
    }

    #[test]
    fn git_failures_preserve_status_without_parsing_diagnostics() {
        let error = Error::Git {
            action: "git fetch".into(),
            status: Some(128),
            stderr: "arbitrary diagnostic".into(),
        };
        assert!(matches!(
            error,
            Error::Git {
                status: Some(128),
                ..
            }
        ));
        assert_eq!(error.to_string(), "arbitrary diagnostic");
        assert!(Error::Git {
            action: "git fetch".into(),
            status: None,
            stderr: String::new()
        }
        .to_string()
        .contains("git fetch failed"));
    }
}
