//! Session role is fixed at open time. Only a writer has a finalization lifecycle.

use super::{RarArchive, RarError, RarResult, ReadState, WriteState};

// Keep the decoder's ~19 KiB of inline Huffman tables off the stack: passing
// RarArchive by value during append otherwise overflows Windows debug builds.
pub(super) enum Session {
    Read {
        read: Box<ReadState>,
        staged: Option<Box<WriteState>>,
    },
    Create(Writer),
    Append(Box<ReadState>, Writer),
}

pub(super) struct Writer {
    state: Box<WriteState>,
    phase: WritePhase,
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
    pub(super) fn reader() -> Self {
        Self::Read {
            read: Box::default(),
            staged: None,
        }
    }

    pub(super) fn create(state: WriteState) -> Self {
        Self::Create(Writer {
            state: Box::new(state),
            phase: WritePhase::Active(RarArchive::close),
        })
    }

    pub(super) fn append() -> Self {
        Self::Append(
            Box::default(),
            Writer {
                state: Box::default(),
                phase: WritePhase::Active(RarArchive::close),
            },
        )
    }

    pub(super) fn read(&self) -> Option<&ReadState> {
        match self {
            Self::Read { read, .. } | Self::Append(read, _) => Some(read),
            Self::Create(_) => None,
        }
    }

    pub(super) fn read_mut(&mut self) -> &mut ReadState {
        match self {
            Self::Read { read, .. } | Self::Append(read, _) => read,
            Self::Create(_) => panic!("read context not available"),
        }
    }

    pub(super) fn write(&self) -> Option<&WriteState> {
        match self {
            Self::Read { staged, .. } => staged.as_deref(),
            Self::Create(w) | Self::Append(_, w) => Some(&w.state),
        }
    }

    pub(super) fn write_mut(&mut self) -> Option<&mut WriteState> {
        match self {
            Self::Read { staged, .. } => staged.as_deref_mut(),
            Self::Create(w) | Self::Append(_, w) => Some(&mut w.state),
        }
    }

    pub(super) fn phase(&self) -> Option<WritePhase> {
        match self {
            Self::Read { .. } => None,
            Self::Create(w) | Self::Append(_, w) => Some(w.phase),
        }
    }

    pub(super) fn abort(&mut self) {
        if let Self::Create(w) | Self::Append(_, w) = self {
            w.phase = WritePhase::Aborted;
        }
    }

    pub(super) fn begin_finalize(&mut self) -> RarResult<bool> {
        let (Self::Create(w) | Self::Append(_, w)) = self else {
            return Ok(false);
        };
        match w.phase {
            WritePhase::Active(_) => {
                w.phase = WritePhase::Attempted;
                Ok(true)
            }
            WritePhase::Attempted => Err(RarError::invalid_state(
                "archive finalization was already attempted",
            )),
            WritePhase::Aborted => Ok(false),
        }
    }
}

/// A reader only borrows a writer during a rewrite. Shared emitters append
/// to its catalog, but only a post-commit rescan can publish new entries.
struct EditContext<'a> {
    archive: &'a mut RarArchive,
    original_len: usize,
    recovery: Option<u8>,
    completed: bool,
}

impl Drop for EditContext<'_> {
    fn drop(&mut self) {
        if let Session::Read { staged, .. } = &mut self.archive.session {
            *staged = None;
        }
        self.archive
            .entries
            .discard_emitted_since(self.original_len);
        if !self.completed {
            self.archive.recovery_percent = self.recovery;
        }
    }
}

impl RarArchive {
    /// Adopt only the catalog and decoder state. The output keeps its own
    /// destination, installation authority, writer settings and hooks.
    pub(in crate::archive) fn attach_catalog(&mut self, source: &mut Self) -> RarResult<()> {
        let Session::Read { read, staged: None } = &mut source.session else {
            return Err(RarError::invalid_state("expected a source catalog"));
        };
        let Session::Create(writer) = std::mem::replace(&mut self.session, Session::reader())
        else {
            return Err(RarError::invalid_state("expected a new output writer"));
        };
        self.session = Session::Append(std::mem::take(read), writer);
        self.entries = std::mem::take(&mut source.entries);
        self.archive_solid = source.archive_solid;
        Ok(())
    }

    pub(crate) fn is_reader(&self) -> bool {
        matches!(self.session, Session::Read { .. })
    }

    pub(in crate::archive) fn with_edit_context<T>(
        &mut self,
        writer: WriteState,
        run: impl FnOnce(&mut Self) -> RarResult<T>,
    ) -> RarResult<T> {
        let Session::Read { staged, .. } = &mut self.session else {
            return Err(RarError::invalid_state("editing requires a reader"));
        };
        if staged.is_some() {
            return Err(RarError::invalid_state("edit already in progress"));
        }
        *staged = Some(Box::new(writer));
        let mut context = EditContext {
            original_len: self.entries.len(),
            recovery: self.recovery_percent,
            archive: self,
            completed: false,
        };
        let result = run(context.archive);
        context.completed = result.is_ok();
        result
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
