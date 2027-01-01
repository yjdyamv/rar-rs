//! RAR 1.3/1.4 container capabilities and write limits.

use crate::error::{RarError, RarResult};
use crate::version::{
    ContainerCapabilities,
    OperationSupport::{NotApplicable, NotImplemented, Supported},
};

pub(crate) const CAPABILITIES: ContainerCapabilities = ContainerCapabilities {
    append: NotImplemented("appending to RAR 1.3/1.4 archives is not supported"),
    edit: NotImplemented("editing RAR 1.3/1.4 archives is not supported"),
    lock: NotImplemented("locking RAR 1.3/1.4 archives is not supported"),
    queue_comment: Supported,
    edit_member_comment: NotImplemented("editing RAR 1.3/1.4 archives is not supported"),
    replace_member: NotImplemented(
        "in-place member replacement is only supported for RAR5 archives",
    ),
    file_version: NotApplicable("file versions are only supported for RAR5 archives"),
    archive_origin: NotApplicable(
        "archive-origin metadata (-ams) is only supported for RAR5 archives",
    ),
    quick_open: NotApplicable("quick-open is not supported for RAR 1.3/1.4 archives"),
    blake2: NotApplicable("BLAKE2sp hashes are not supported for RAR 1.3/1.4 archives"),
    recovery_record: NotApplicable("recovery records are not supported for RAR 1.3/1.4 archives"),
    recovery_sectors: NotApplicable("recovery records are not supported for RAR 1.3/1.4 archives"),
    recovery_volumes: NotApplicable("recovery volumes are not supported for RAR 1.3/1.4 archives"),
    owner_and_streams: NotApplicable(
        "owner and stream records are not supported for RAR 1.3/1.4 archives",
    ),
    dictionary: NotApplicable("RAR 1.3/1.4 archives do not support configurable dictionary sizes"),
    rar4_dict_bits: NotApplicable("RAR4 dictionary bits are only supported for -ma4 archives"),
    encrypt_headers: NotApplicable("header encryption is not supported for RAR 1.3/1.4 archives"),
};

/// Reject a member the RAR 1.3/1.4 container cannot describe: its file
/// header stores both sizes in 32-bit fields.
pub(crate) fn ensure_member_size(unpacked: u64) -> RarResult<()> {
    if unpacked > u32::MAX as u64 {
        return Err(RarError::invalid_option(format!(
            "RAR 1.3/1.4 members cannot exceed {} bytes (got {unpacked})",
            u32::MAX
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ensure_member_size;

    #[test]
    fn rar13_member_size_above_u32_is_rejected() {
        assert!(ensure_member_size(0).is_ok());
        assert!(ensure_member_size(u32::MAX as u64).is_ok());
        assert!(ensure_member_size(u32::MAX as u64 + 1).is_err());
    }
}
