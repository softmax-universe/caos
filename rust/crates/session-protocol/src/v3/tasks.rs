//! Background computations and sessions share one lifecycle.
use super::{AsyncRecord, ChildRecord, Oid};
use crate::v3::Error;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Pending,
    Complete,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn finish(self, next: Self) -> Result<Self, Error> {
        if self != Self::Pending {
            return Err("task is already terminal".into());
        }
        if next == Self::Pending {
            return Err("task outcome must be terminal".into());
        }
        Ok(next)
    }
}

// A view across the two task payloads, without another lifecycle or identity.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskRecord {
    Computation(AsyncRecord),
    Session(ChildRecord),
}

impl TaskRecord {
    pub fn computation(&self) -> &Oid {
        match self {
            Self::Computation(task) => &task.task,
            Self::Session(child) => &child.relay,
        }
    }
    pub fn is_pending(&self) -> bool {
        (match self {
            Self::Computation(task) => task.status,
            Self::Session(child) => child.status,
        }) == TaskStatus::Pending
    }
}
