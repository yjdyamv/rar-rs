//! RAR5 capabilities and create-side policy: mapping the
//! typed dictionary request onto the legacy create options. RAR7 (v70)
//! selection rules live here so RAR5/RAR7 concerns stay out of the
//! shared archive writer layer.

use crate::options::DictionarySize;
use crate::version::{
    ContainerCapabilities,
    OperationSupport::{NotApplicable, NotImplemented, Supported},
};

pub(crate) const CAPABILITIES: ContainerCapabilities = ContainerCapabilities {
    append: Supported,
    edit: Supported,
    lock: Supported,
    queue_comment: NotImplemented(
        "RAR5 archive comments are attached after creation through \
                     ArchiveEditor / EditPlan::set_comment (or set_volume_comment)",
    ),
    edit_member_comment: NotApplicable(
        "per-member comments are only supported for RAR 1.5-4.x archives",
    ),
    replace_member: Supported,
    file_version: Supported,
    archive_origin: Supported,
    quick_open: Supported,
    blake2: Supported,
    recovery_record: Supported,
    recovery_sectors: NotApplicable(
        "an exact recovery-sector count is a legacy RAR4 option; a RAR5 recovery record is sized by percent",
    ),
    recovery_volumes: Supported,
    owner_and_streams: Supported,
    dictionary: Supported,
    rar4_dict_bits: NotApplicable("RAR4 dictionary bits are only supported for -ma4 archives"),
    encrypt_headers: Supported,
};

/// Map a requested dictionary onto the legacy `(dict_size_log,
/// dict_size_bytes)` create fields.
///
/// `v70` selects RAR7 (v70) members, which always declare an actual byte
/// count (32 MiB when unset). Otherwise the size maps to a RAR5 log when
/// it fits (<= 4 GiB) and passes the byte count through above that:
/// like WinRAR's `-md`, a > 4 GiB request is capped at twice the member
/// size, so small members stay plain v50 with the capped log and only
/// members whose effective dictionary exceeds 4 GiB become v70.
pub(crate) fn dictionary_fields(
    v70: bool,
    dictionary: Option<DictionarySize>,
) -> (Option<u8>, Option<u64>) {
    if v70 {
        (
            None,
            Some(dictionary.unwrap_or(DictionarySize::DEFAULT).bytes()),
        )
    } else {
        (
            dictionary.and_then(DictionarySize::rar5_log),
            dictionary
                .filter(|size| size.rar5_log().is_none())
                .map(DictionarySize::bytes),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{DictionarySize, dictionary_fields};

    #[test]
    fn v50_maps_logs_and_passes_large_byte_counts_through() {
        let small = DictionarySize::try_from(64 * 1024 * 1024u64).unwrap();
        assert_eq!(dictionary_fields(false, Some(small)), (Some(9), None));
        assert_eq!(dictionary_fields(false, None), (None, None));
        let big = DictionarySize::try_from(6 * 1024 * 1024 * 1024u64).unwrap();
        assert_eq!(
            dictionary_fields(false, Some(big)),
            (None, Some(6 * 1024 * 1024 * 1024))
        );
    }

    #[test]
    fn v70_declares_byte_sizes_and_defaults_to_32_mib() {
        assert_eq!(
            dictionary_fields(true, None),
            (None, Some(32 * 1024 * 1024))
        );
        let small = DictionarySize::try_from(64 * 1024 * 1024u64).unwrap();
        assert_eq!(
            dictionary_fields(true, Some(small)),
            (None, Some(64 * 1024 * 1024))
        );
    }
}
