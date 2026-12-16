//! Transactional replacement handles used by the CLI and tests.

/// Replacement of a whole archive volume set.
pub use crate::archive::volume_set::StagedVolumeSet;
/// Replacement of a single archive file.
pub use crate::fs::atomic::StagedCopy;
