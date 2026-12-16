//! Editing workflows over existing archives: shared rename-map and comment
//! edits, plus the per-family RAR4 and RAR5 surgical rewrite engines.

pub(crate) mod rar4;
pub(crate) mod rar5;
pub(crate) mod rename;
pub(crate) mod volume_comment;
