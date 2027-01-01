//! Archive compression versions.
//!
//! [`ArchiveVersion`] is the single version table spanning every member
//! codec this library reads and writes — the legacy RAR 1.5–4.x family
//! (`v15`–`v36`, keyed by the member `unp_ver` field) and the RAR5 family
//! (`v50`/`v70`, keyed by the member `comp_version` field):
//!
//! | Version | Codec                        | Container          | Writable |
//! |---------|------------------------------|--------------------|----------|
//! | `v14`   | RAR13 (Unpack15)             | RAR 1.3/1.4 (`RE~^`)| yes     |
//! | `v15`   | RAR15 (adaptive-Huffman LZ)  | RAR 1.5–4.x        | yes      |
//! | `v20`   | RAR20 (LZSS + Huffman)       | RAR 1.5–4.x        | yes      |
//! | `v26`   | RAR20 (LZSS + Huffman)       | RAR 1.5–4.x        | —        |
//! | `v29`   | RAR29 (LZSS + Huffman + PPMd)| RAR 1.5–4.x        | yes      |
//! | `v36`   | RAR29 (same codec as `v29`)  | RAR 1.5–4.x        | —        |
//! | `v50`   | RAR5 v50 (64-entry distance) | RAR5               | yes      |
//! | `v70`   | RAR7 (80-entry DCX)          | RAR5               | yes      |
//!
//! The physical container is *derived* from the version, not a separate
//! axis: `v15`–`v36` always live in the legacy `Rar!\x1a\x07\x00` (7-byte
//! signature, fixed-width headers) container, `v50`/`v70` in the modern
//! 8-byte-signature RAR5 container. Readers report a version per member
//! ([`crate::EntryMetadata::version`]); writers select the version on the
//! writer options ([`crate::WriterOptions::compression`] /
//! `CreateOptions::compression`). `v14`, `v15`, `v20`, `v29`, `v50` and
//! `v70` are writable; `v26` (same RAR20 codec as `v20`, read-only) and
//! `v36` (same RAR29 codec as `v29`, read-only) exist for interoperability,
//! and the legacy writers only produce their upstream equivalents (`v20`
//! for v26, `v29` for v36), matching how WinRAR's newer writable profiles
//! map onto the oldest repack format. The `v14` writer emits the DOS-era
//! `RE~^` container (stored or Unpack15-compressed members,
//! solid chains, archive comments, `-p` member encryption and old-style
//! `.rar`/`.rNN` volume sets; 2026-09).
//! The `v15`/`v20` writers cover the same feature set as the `v29` pipeline
//! (solid chains, `-p` member encryption and `-hp` header encryption;
//! 2026-09).

/// Which container family an archive belongs to.
///
/// This vocabulary lives with [`ArchiveVersion`] because the container is
/// derived from the version's family entry rather than tracked as a second
/// independent axis. [`crate::detect::ArchiveFamily`] is a re-export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ArchiveFamily {
    /// The RAR 1.3/1.4 container (`RE~^`).
    Rar13To14,
    /// The RAR 1.5–4.x container (7-byte `Rar!\x1a\x07\x00`).
    Rar15To40,
    /// The RAR5/RAR7 container (8-byte `Rar!\x1a\x07\x01\x00`).
    Rar5Plus,
}

impl ArchiveFamily {
    /// Whether this is the DOS-era RAR 1.3/1.4 (`RE~^`) container family.
    pub const fn is_rar13(self) -> bool {
        matches!(self, Self::Rar13To14)
    }

    /// Whether this is the RAR 1.5–4.x (`Rar!\x1a\x07\x00`) container family.
    pub const fn is_rar15_to40(self) -> bool {
        matches!(self, Self::Rar15To40)
    }

    /// Whether this is either legacy container family (RAR 1.3–4.x).
    pub const fn is_rar13_to40(self) -> bool {
        !self.is_rar5_plus()
    }

    /// Whether this is the modern RAR5/RAR7 container family.
    pub const fn is_rar5_plus(self) -> bool {
        matches!(self, Self::Rar5Plus)
    }
}

/// A family-level gate, not a preflight for a particular archive. Keep missing
/// implementations distinct from features without a corresponding wire field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OperationSupport {
    Supported,
    NotImplemented(&'static str),
    NotApplicable(&'static str),
}

impl OperationSupport {
    pub(crate) fn require(self) -> crate::RarResult<()> {
        match self {
            Self::Supported => Ok(()),
            Self::NotImplemented(reason) | Self::NotApplicable(reason) => {
                Err(crate::RarError::unsupported(reason))
            }
        }
    }

    pub(crate) fn require_option(self) -> crate::RarResult<()> {
        match self {
            Self::Supported => Ok(()),
            Self::NotImplemented(reason) | Self::NotApplicable(reason) => {
                Err(crate::RarError::invalid_option(reason))
            }
        }
    }
}

/// Capabilities of the container, independent of whether a specific member
/// version can be selected for creation (notably the V26 and V36 aliases).
pub(crate) struct ContainerCapabilities {
    pub append: OperationSupport,
    pub edit: OperationSupport,
    pub lock: OperationSupport,
    pub queue_comment: OperationSupport,
    pub edit_member_comment: OperationSupport,
    pub replace_member: OperationSupport,
    pub file_version: OperationSupport,
    pub archive_origin: OperationSupport,
    pub quick_open: OperationSupport,
    pub blake2: OperationSupport,
    pub recovery_record: OperationSupport,
    pub recovery_sectors: OperationSupport,
    pub recovery_volumes: OperationSupport,
    pub owner_and_streams: OperationSupport,
    pub dictionary: OperationSupport,
    pub rar4_dict_bits: OperationSupport,
    pub encrypt_headers: OperationSupport,
}

/// The member codec family selected by an [`ArchiveVersion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Codec {
    /// RAR 1.3/1.4 Unpack15.
    Rar13,
    /// RAR 1.5 adaptive-Huffman LZ.
    Rar15,
    /// RAR 2.x LZSS + Huffman (shared by v20 and v26).
    Rar20,
    /// RAR 3.x/4.x LZSS + Huffman + PPMd (shared by v29 and v36).
    Rar29,
    /// RAR5 v50 LZSS + Huffman.
    Rar50,
    /// RAR7 v70 LZSS + Huffman with the 80-entry distance table.
    Rar70,
}

impl Codec {
    /// Stable short name of the codec family.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rar13 => "rar13",
            Self::Rar15 => "rar15",
            Self::Rar20 => "rar20",
            Self::Rar29 => "rar29",
            Self::Rar50 => "rar50",
            Self::Rar70 => "rar70",
        }
    }
}

/// A member compression version in the archive version table.
///
/// The version selects the codec (`RAR15`/`RAR20`/`RAR29`/`RAR50`/`RAR70`)
/// and fixes the container family the member lives in. Two-digit `vXX`
/// naming covers both families uniformly: the legacy RAR 1.5–4.x unpack
/// versions (`15`/`20`/`26`/`29`/`36`) and the RAR5 member codec versions
/// (`50`/`70`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArchiveVersion {
    /// RAR 1.3/1.4 member: the `RE~^` container with the Unpack15 codec
    /// (member `unp_ver` 2). Its own container family, distinct from the
    /// RAR 1.5–4.x `Rar!\x1a\x07\x00` signature.
    V14,
    /// RAR 1.5 unpack version: the original adaptive-Huffman + plain LZ
    /// codec.
    V15,
    /// RAR 2.x unpack version: LZSS + Huffman.
    V20,
    /// RAR 3.x-era unpack version 26: LZSS + Huffman (RAR20 codec), used
    /// by early RAR3 files declaring the older value.
    V26,
    /// RAR 3.x/4.x unpack version 29: LZSS + Huffman + PPMd. The legacy
    /// RAR4 write pipeline emits this version.
    V29,
    /// RAR 4.x-era unpack version 36: the same RAR29 codec as `v29`, no
    /// behavioural difference. Read-only; writers emit `v29`.
    V36,
    /// RAR5 v50 compression (64-entry distance table).
    V50,
    /// RAR7 (v70) compression with the 80-entry extended distance table
    /// and a byte-size dictionary.
    V70,
}

/// The default when no version is named is the RAR5 v50 codec.
impl Default for ArchiveVersion {
    fn default() -> Self {
        ArchiveVersion::V50
    }
}

impl ArchiveVersion {
    /// All member compression versions, in order.
    pub const ALL: [ArchiveVersion; 8] = [
        ArchiveVersion::V14,
        ArchiveVersion::V15,
        ArchiveVersion::V20,
        ArchiveVersion::V26,
        ArchiveVersion::V29,
        ArchiveVersion::V36,
        ArchiveVersion::V50,
        ArchiveVersion::V70,
    ];

    /// Stable machine-readable two-digit name (`"v14"` … `"v70"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            ArchiveVersion::V14 => "v14",
            ArchiveVersion::V15 => "v15",
            ArchiveVersion::V20 => "v20",
            ArchiveVersion::V26 => "v26",
            ArchiveVersion::V29 => "v29",
            ArchiveVersion::V36 => "v36",
            ArchiveVersion::V50 => "v50",
            ArchiveVersion::V70 => "v70",
        }
    }

    /// The container family this version lives in.
    pub const fn family(self) -> ArchiveFamily {
        match self {
            Self::V14 => ArchiveFamily::Rar13To14,
            Self::V15 | Self::V20 | Self::V26 | Self::V29 | Self::V36 => ArchiveFamily::Rar15To40,
            Self::V50 | Self::V70 => ArchiveFamily::Rar5Plus,
        }
    }

    /// The member codec family this version selects.
    pub const fn codec(self) -> Codec {
        match self {
            Self::V14 => Codec::Rar13,
            Self::V15 => Codec::Rar15,
            Self::V20 | Self::V26 => Codec::Rar20,
            Self::V29 | Self::V36 => Codec::Rar29,
            Self::V50 => Codec::Rar50,
            Self::V70 => Codec::Rar70,
        }
    }

    /// Whether this version lives in the RAR 1.3/1.4 (`RE~^`) container.
    pub const fn is_rar13(self) -> bool {
        matches!(self.family(), ArchiveFamily::Rar13To14)
    }

    /// Whether the archive comment lives *inside* the main header (a nested
    /// `0x75` block, RAR 1.5/2.x) instead of in a `CMT` block written after
    /// it (RAR 3.0+). Pre-3.0 readers ignore the newer envelope, so a comment
    /// has to be queued before the first member and cannot be edited in place.
    pub const fn embeds_archive_comment(self) -> bool {
        matches!(self, Self::V15 | Self::V20 | Self::V26)
    }

    /// Whether this version lives in the RAR 1.5–4.x container family
    /// (`v15`–`v36`), rather than the RAR 1.3/1.4 (`v14`) or RAR5/RAR7
    /// (`v50`/`v70`) containers.
    ///
    /// This is the narrow predicate for the `Rar!\x1a\x07\x00` container
    /// family; see [`Self::is_rar13`] for the DOS-era container and
    /// [`Self::is_rar13_to40`] for either old container.
    pub const fn is_rar15_to40(self) -> bool {
        matches!(self.family(), ArchiveFamily::Rar15To40)
    }

    /// Whether this version lives in any RAR 1.3–4.x container: the DOS-era
    /// RAR 1.3/1.4 (`RE~^`) or the RAR 1.5–4.x (`Rar!\x1a\x07\x00`) family.
    pub const fn is_rar13_to40(self) -> bool {
        !matches!(self.family(), ArchiveFamily::Rar5Plus)
    }

    /// Whether this version lives in the modern RAR5/RAR7 container
    /// (`v50`/`v70`).
    pub const fn is_rar50_plus(self) -> bool {
        matches!(self.family(), ArchiveFamily::Rar5Plus)
    }

    /// Whether the version is writable with the current writers: `v14`
    /// (DOS-era RAR 1.3/1.4 writer), `v15` (legacy RAR 1.5 adaptive-Huffman
    /// writer), `v20` (legacy RAR 2.x writer), `v29` (legacy RAR4 pipeline),
    /// `v50` and `v70` (RAR5 pipeline). `v26`/`v36` remain read-only: their codecs are identical
    /// to `v20`/`v29` and writers emit the upstream base version instead.
    pub const fn is_writable(self) -> bool {
        matches!(
            self,
            Self::V14 | Self::V15 | Self::V20 | Self::V29 | Self::V50 | Self::V70
        )
    }

    /// Map the version to its legacy member `unp_ver` field value (`15`/
    /// `20`/`26`/`29`/`36`), or `None` for the RAR5 family versions.
    pub const fn to_unp_ver(self) -> Option<u8> {
        match self {
            ArchiveVersion::V14 => Some(2),
            ArchiveVersion::V15 => Some(15),
            ArchiveVersion::V20 => Some(20),
            ArchiveVersion::V26 => Some(26),
            ArchiveVersion::V29 => Some(29),
            ArchiveVersion::V36 => Some(36),
            ArchiveVersion::V50 | ArchiveVersion::V70 => None,
        }
    }

    /// Whether this version selects the RAR7 (v70) extended distance code
    /// table (80 entries instead of the RAR5 64-entry table): v50 → 64
    /// codes, v70 → 80.
    pub const fn uses_rar7_distance_table(self) -> bool {
        matches!(self, ArchiveVersion::V70)
    }

    /// Map a legacy member `unp_ver` field (`15`/`20`/`26`/`29`/`36`) onto
    /// the version table, or `None` for an unknown value.
    pub const fn from_unp_ver(unp_ver: u8) -> Option<Self> {
        match unp_ver {
            2 => Some(ArchiveVersion::V14),
            15 => Some(ArchiveVersion::V15),
            20 => Some(ArchiveVersion::V20),
            26 => Some(ArchiveVersion::V26),
            29 => Some(ArchiveVersion::V29),
            36 => Some(ArchiveVersion::V36),
            _ => None,
        }
    }

    /// The RAR5-container version selected by the RAR7 (v70) flag: `true`
    /// maps to `V70`, `false` to `V50`. On read the flag is
    /// `comp_version == 1`; on write it is the presence of a byte-size
    /// dictionary (RAR7 carries the byte count, RAR5 a log2 field).
    pub const fn v50_or_v70(is_v70: bool) -> Self {
        if is_v70 {
            ArchiveVersion::V70
        } else {
            ArchiveVersion::V50
        }
    }
}

impl std::fmt::Display for ArchiveVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ArchiveVersion {
    type Err = crate::RarError;

    /// Parse the stable two-digit name (`v14` … `v70`), case-insensitively.
    fn from_str(spec: &str) -> Result<Self, Self::Err> {
        let normalized = spec.trim().to_ascii_lowercase();
        ArchiveVersion::ALL
            .into_iter()
            .find(|version| version.as_str() == normalized)
            .ok_or_else(|| {
                crate::RarError::invalid_option(format!("unknown archive version: {spec}"))
            })
    }
}

/// The member codec a legacy `unp_ver` value selects, with the read-only
/// alias values folded in: RAR 2.x declares `20`/`26` for one codec and RAR
/// 3.x/4.x `29`/`36` for another. Every legacy dispatch point (decode,
/// solid-chain rules, encode, member cipher, repack generation) keys on this
/// value instead of re-matching raw `unp_ver` bytes, so alias folding lives
/// here once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LegacyCodec {
    /// RAR 1.5 (`unp_ver 15`): adaptive-Huffman + plain LZ.
    Rar15,
    /// RAR 2.x (`unp_ver 20`/`26`): LZSS + Huffman with audio blocks.
    Rar20,
    /// RAR 3.x/4.x (`unp_ver 29`/`36`): LZSS + Huffman + PPMd.
    Rar29,
}

impl LegacyCodec {
    /// Fold a member `unp_ver` field onto its codec: `15` → RAR15,
    /// `20`/`26` → RAR20, `29`/`36` → RAR29. Unknown values (including `2`,
    /// the RAR13 wire value, and the RAR5 values) are `None`.
    pub(crate) const fn from_unp_ver(unp_ver: u8) -> Option<Self> {
        match unp_ver {
            15 => Some(Self::Rar15),
            20 | 26 => Some(Self::Rar20),
            29 | 36 => Some(Self::Rar29),
            _ => None,
        }
    }

    /// The version table entry this codec is written as (`v15`/`v20`/`v29`):
    /// writers only produce the base versions, never the aliases.
    pub(crate) const fn writable_version(self) -> ArchiveVersion {
        match self {
            Self::Rar15 => ArchiveVersion::V15,
            Self::Rar20 => ArchiveVersion::V20,
            Self::Rar29 => ArchiveVersion::V29,
        }
    }

    /// Human-readable codec family name for error messages.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Rar15 => "RAR 1.5",
            Self::Rar20 => "RAR 2.x",
            Self::Rar29 => "RAR 3.x/4.x",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ArchiveVersion, LegacyCodec};

    #[test]
    fn container_capabilities_distinguish_missing_operations_from_absent_fields() {
        use super::OperationSupport::{NotApplicable, NotImplemented, Supported};
        let dos = ArchiveVersion::V14.family().capabilities();
        assert!(matches!(dos.append, NotImplemented(_)));
        assert!(matches!(dos.edit, NotImplemented(_)));
        assert!(matches!(dos.encrypt_headers, NotApplicable(_)));
        for version in [ArchiveVersion::V26, ArchiveVersion::V36] {
            let legacy = version.family().capabilities();
            assert_eq!(legacy.edit, Supported);
            assert_eq!(legacy.append, Supported);
            assert!(matches!(legacy.replace_member, NotImplemented(_)));
            assert!(matches!(legacy.archive_origin, NotApplicable(_)));
        }
        let modern = ArchiveVersion::V70.family().capabilities();
        assert_eq!(modern.replace_member, Supported);
        assert!(matches!(modern.recovery_sectors, NotApplicable(_)));
    }

    #[test]
    fn the_table_is_exhaustive_and_two_digit_named() {
        assert_eq!(ArchiveVersion::ALL.len(), 8);
        for version in ArchiveVersion::ALL {
            let name = version.as_str();
            assert_eq!(name.len(), 3, "{version} name should be like \"v15\"");
            assert_eq!(format!("{version}"), name);
            assert_eq!(name.parse::<ArchiveVersion>().unwrap(), version);
            assert_eq!(
                name.to_ascii_uppercase().parse::<ArchiveVersion>().unwrap(),
                version
            );
        }
        assert!("v99".parse::<ArchiveVersion>().is_err());
        assert!("".parse::<ArchiveVersion>().is_err());
    }

    #[test]
    fn legacy_and_container_derived_isolation() {
        // v14 lives in the RAR 1.3/1.4 (`RE~^`) container; v15-v36 in the
        // legacy RAR 1.5-4.x container; v50/v70 in RAR5.
        assert!(ArchiveVersion::V14.is_rar13());
        assert!(!ArchiveVersion::V14.is_rar15_to40());
        for version in [
            ArchiveVersion::V15,
            ArchiveVersion::V20,
            ArchiveVersion::V26,
            ArchiveVersion::V29,
            ArchiveVersion::V36,
        ] {
            assert!(!version.is_rar13(), "{version}");
        }
        for version in [
            ArchiveVersion::V15,
            ArchiveVersion::V20,
            ArchiveVersion::V26,
            ArchiveVersion::V29,
            ArchiveVersion::V36,
        ] {
            assert!(version.is_rar15_to40(), "{version}");
        }
        for version in [ArchiveVersion::V50, ArchiveVersion::V70] {
            assert!(!version.is_rar15_to40(), "{version}");
        }
        for version in ArchiveVersion::ALL {
            assert_eq!(
                version.is_rar13_to40(),
                version.is_rar13() || version.is_rar15_to40(),
                "{version}"
            );
            assert_eq!(
                version.is_rar50_plus(),
                !version.is_rar13_to40(),
                "{version}"
            );
            assert_eq!(
                version.is_rar50_plus(),
                matches!(version, ArchiveVersion::V50 | ArchiveVersion::V70),
                "{version}"
            );
        }
    }

    #[test]
    fn only_v26_and_v36_are_read_only() {
        for version in [
            ArchiveVersion::V14,
            ArchiveVersion::V15,
            ArchiveVersion::V20,
            ArchiveVersion::V29,
            ArchiveVersion::V50,
            ArchiveVersion::V70,
        ] {
            assert!(version.is_writable(), "{version}");
        }
        for version in [ArchiveVersion::V26, ArchiveVersion::V36] {
            assert!(!version.is_writable(), "{version}");
        }
    }

    #[test]
    fn to_unp_ver_maps_the_legacy_versions_back() {
        for (version, unp_ver) in [
            (ArchiveVersion::V14, 2),
            (ArchiveVersion::V15, 15),
            (ArchiveVersion::V20, 20),
            (ArchiveVersion::V26, 26),
            (ArchiveVersion::V29, 29),
            (ArchiveVersion::V36, 36),
        ] {
            assert_eq!(version.to_unp_ver(), Some(unp_ver));
        }
        for version in [ArchiveVersion::V50, ArchiveVersion::V70] {
            assert_eq!(version.to_unp_ver(), None);
        }
    }

    #[test]
    fn only_v70_uses_the_extra_distance_table() {
        assert!(ArchiveVersion::V70.uses_rar7_distance_table());
        for version in ArchiveVersion::ALL {
            if version != ArchiveVersion::V70 {
                assert!(!version.uses_rar7_distance_table(), "{version}");
            }
        }
    }

    #[test]
    fn unp_ver_maps_onto_the_legacy_versions() {
        for (unp_ver, version) in [
            (15, ArchiveVersion::V15),
            (20, ArchiveVersion::V20),
            (26, ArchiveVersion::V26),
            (29, ArchiveVersion::V29),
            (36, ArchiveVersion::V36),
        ] {
            assert_eq!(ArchiveVersion::from_unp_ver(unp_ver), Some(version));
        }
        assert_eq!(ArchiveVersion::from_unp_ver(0), None);
        assert_eq!(ArchiveVersion::from_unp_ver(50), None);
    }

    #[test]
    fn v50_or_v70_maps_flags_onto_v50_v70() {
        assert_eq!(ArchiveVersion::v50_or_v70(false), ArchiveVersion::V50);
        assert_eq!(ArchiveVersion::v50_or_v70(true), ArchiveVersion::V70);
    }

    #[test]
    fn default_is_v50() {
        assert_eq!(ArchiveVersion::default(), ArchiveVersion::V50);
    }

    /// Alias folding lives on `LegacyCodec`: the read-only pairs map onto
    /// one codec, and writers emit the base version.
    #[test]
    fn legacy_codec_folds_the_alias_versions() {
        for (unp_ver, codec) in [
            (15, LegacyCodec::Rar15),
            (20, LegacyCodec::Rar20),
            (26, LegacyCodec::Rar20),
            (29, LegacyCodec::Rar29),
            (36, LegacyCodec::Rar29),
        ] {
            assert_eq!(LegacyCodec::from_unp_ver(unp_ver), Some(codec), "{unp_ver}");
        }
        assert_eq!(
            LegacyCodec::from_unp_ver(2),
            None,
            "the RAR13 wire value is not a legacy codec (v14 members report unp_ver 15)"
        );
        assert_eq!(
            LegacyCodec::from_unp_ver(30),
            None,
            "unknown versions stay unknown"
        );
        assert_eq!(LegacyCodec::from_unp_ver(50), None);

        assert_eq!(LegacyCodec::Rar15.writable_version(), ArchiveVersion::V15);
        assert_eq!(LegacyCodec::Rar20.writable_version(), ArchiveVersion::V20);
        assert_eq!(LegacyCodec::Rar29.writable_version(), ArchiveVersion::V29);
    }
}
