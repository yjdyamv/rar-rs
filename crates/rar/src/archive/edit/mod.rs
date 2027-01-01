//! Editing workflows over existing archives: shared rename-map and comment
//! edits, plus the per-family RAR4 and RAR5 surgical rewrite engines.

pub(crate) mod outcome;
pub(crate) mod rar4;
pub(crate) mod rar5;
pub(crate) mod rename;
mod source;
pub(crate) mod volume_comment;
pub(crate) mod volumes;

/// Validation stops after planning, before any temporary output is created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditMode {
    Validate,
    Apply,
}

/// Structural counts shared by both rewrite engines. Renames count explicit
/// pairs only, not descendants expanded by a directory rename.
pub(crate) struct EditSummary {
    pub deleted: usize,
    pub renamed: usize,
}
