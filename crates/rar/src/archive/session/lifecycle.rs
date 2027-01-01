//! Session role is fixed at open time. Only a writer has a finalization lifecycle.

use super::{RarArchive, RarError, RarResult};

pub(super) enum Session {
    Read,
    Create(WritePhase),
    Append(WritePhase),
}

#[derive(Clone, Copy)]
pub(super) enum WritePhase {
    // Only writer constructors reference close, so reader-only binaries need
    // not link the writer graph through RarArchive::drop.
    Active(fn(&mut RarArchive) -> RarResult<()>),
    // Set before any trailing write. Even partial failure forbids re-entry.
    Attempted,
    Aborted,
}

impl Session {
    pub(super) fn phase(&self) -> Option<WritePhase> {
        match self {
            Self::Read => None,
            Self::Create(phase) | Self::Append(phase) => Some(*phase),
        }
    }

    pub(super) fn abort(&mut self) {
        if let Self::Create(phase) | Self::Append(phase) = self {
            *phase = WritePhase::Aborted;
        }
    }

    /// A reader or explicitly aborted writer has nothing to finalize.
    pub(super) fn begin_finalize(&mut self) -> RarResult<bool> {
        let (Self::Create(phase) | Self::Append(phase)) = self else {
            return Ok(false);
        };
        match phase {
            WritePhase::Active(_) => {
                *phase = WritePhase::Attempted;
                Ok(true)
            }
            WritePhase::Attempted => Err(RarError::invalid_state(
                "archive finalization was already attempted",
            )),
            WritePhase::Aborted => Ok(false),
        }
    }
}

impl RarArchive {
    pub(crate) fn is_reader(&self) -> bool {
        matches!(self.session, Session::Read)
    }

    pub(super) fn require_active_writer(&self) -> RarResult<()> {
        if self.accepts_writes() {
            Ok(())
        } else {
            Err(RarError::invalid_state("archive is not accepting members"))
        }
    }

    pub(super) fn accepts_writes(&self) -> bool {
        matches!(self.session.phase(), Some(WritePhase::Active(_)))
    }
}
