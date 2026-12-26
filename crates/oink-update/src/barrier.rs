//! Reasons the backend can report when it cannot prepare for an update.
//! The backend owns admission and shutdown through its maintenance gate and Prepared token.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocker {
    Drag,
    Promise,
    FileProvider,
    ClipboardBulk,
    RemoteInput,
    HeldInput,
    RouterTransition,
    Audio,
    Microphone,
    Configuration,
    Locked,
    Suspended,
    SessionChanged,
    OwnerMissing,
    Consent,
    IntegrationUnavailable,
}
