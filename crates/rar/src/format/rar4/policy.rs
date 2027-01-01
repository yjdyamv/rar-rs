//! RAR4 container capabilities and write limits.

use crate::error::{RarError, RarResult};
use crate::version::{
    ContainerCapabilities,
    OperationSupport::{NotApplicable, NotImplemented, Supported},
};

pub(crate) const CAPABILITIES: ContainerCapabilities = ContainerCapabilities {
    append: Supported,
    edit: Supported,
    lock: Supported,
    queue_comment: Supported,
    edit_member_comment: Supported,
    replace_member: NotImplemented(
        "in-place member replacement is only supported for RAR5 archives",
    ),
    file_version: NotApplicable(
        "file versions are only supported for RAR5 archives; RAR 1.5-4.x keeps ;N in the name",
    ),
    archive_origin: NotApplicable(
        "archive-origin metadata (-ams) is only supported for RAR5 archives",
    ),
    quick_open: NotApplicable("quick-open is not supported for RAR4 archives"),
    blake2: NotApplicable("BLAKE2sp hashes are not supported for RAR4 archives"),
    recovery_record: Supported,
    recovery_sectors: Supported,
    recovery_volumes: Supported,
    owner_and_streams: NotImplemented(
        "owner and stream records are not supported for RAR4 archives",
    ),
    dictionary: NotApplicable("RAR4 archives do not support configurable dictionary sizes"),
    rar4_dict_bits: Supported,
    encrypt_headers: Supported,
};

/// Reject a member the RAR4 container cannot describe: its FILE_HEAD stores
/// the packed and unpacked sizes in 32-bit fields, so a larger member would
/// be written in full while its header declares a truncated length.
pub(crate) fn ensure_member_size(unpacked: u64) -> RarResult<()> {
    if unpacked > u32::MAX as u64 {
        return Err(RarError::invalid_option(format!(
            "RAR4 members cannot exceed {} bytes (got {unpacked})",
            u32::MAX
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ensure_member_size;

    #[test]
    fn rar4_member_size_above_u32_is_rejected() {
        assert!(ensure_member_size(0).is_ok());
        assert!(ensure_member_size(u32::MAX as u64).is_ok());
        assert!(ensure_member_size(u32::MAX as u64 + 1).is_err());
    }
}
