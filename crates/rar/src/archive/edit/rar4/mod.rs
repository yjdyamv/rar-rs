//! Header-level edits on existing RAR 1.5–4.x archives (ADR 0005, stage A).
//!
//! Member rename, archive comments and lock use header-level rewrites,
//! including on multi-volume sets (official `rar` rewrites each volume
//! without rebalancing, so a volume may grow past `-v`). Deleting or
//! appending members of a solid archive or a volume set repacks it. Changing
//! recovery strength or member comments on a set also repacks the set.
//! RAR 3.x/4.x member comments use the official `CMT` sub-block (with the
//! member bit in its attributes) after the member data; RAR 1.5–2.9 archives
//! keep their nested layout and the reader accepts both.
//!
//! Rename rebuilds each FILE_HEAD's encoded name field in place (keeping
//! every other field byte-identical, including salt / nested comment /
//! extended time) and recomputes the header CRC16 over the reader's
//! coverage. Directory renames expand to descendants, mirroring the RAR5
//! engine. Recovery (`rr`) and any edit on an archive that carries a
//! NEWSUB record rebuild that record over the new prefix — the tags are
//! offset-based, so a renamed header would otherwise leave stale tags.
//!
//! Header-encrypted (`-hp`) archives are editable: the main header is the
//! plaintext marker carrying MHD_PASSWORD, so the layout scan decrypts every
//! later block header with the archive password and the rewrite re-encrypts
//! each block it rebuilds or inserts with a fresh salt (untouched blocks are
//! copied as ciphertext). Multi-volume sets are rewritten volume by volume
//! for renames and comment changes; a delete repacks the whole set.
//!
//! Lock (`k`) patches the 13-byte main header in place (mirroring the RAR5
//! lock). Recovery reads the whole archive into memory — the NEWSUB record
//! is XOR parity over the protected prefix, so the builder needs the
//! prefix anyway (the same bound the RAR4 creation path accepts) — and
//! stages a rewritten copy next to the archive before replacing it
//! atomically.
//!
//! Role split:
//! - [`layout`] — main-header access and the block/layout scan,
//! - [`headers`] — FILE_HEAD rename and legacy nested-comment stripping,
//! - [`comment`] — the `CMT` archive-comment block,
//! - [`transaction`] — append prelude and the combined edit transaction,
//! - [`repack`] — solid-archive decode/re-encode repack (stage C).

mod comment;
mod headers;
mod layout;
mod repack;
#[cfg(test)]
mod tests;
mod transaction;
mod volumes;

pub(crate) use comment::read_comment;
pub(crate) use layout::{archive_is_locked, lock_archive};
pub(crate) use repack::{
    RepackPlan, VolumeRepackPlan, repack_multivolume_archive, repack_solid_archive,
};
pub(crate) use transaction::{
    append_prelude, apply_multivolume_edits, edit_plan, lock_volume_set, restore_order,
};

/// Member IDs have already been resolved against the current catalog.
#[derive(Default)]
pub(crate) struct ResolvedEdit {
    pub(crate) deletes: Vec<usize>,
    pub(crate) renames: Vec<(usize, String)>,
    pub(crate) member_comments: Vec<(usize, Option<Vec<u8>>)>,
    pub(crate) comment: Option<Vec<u8>>,
    pub(crate) recovery: Option<RecoveryChange>,
}

/// An explicit change always overrides any existing record. Only an absent
/// change inherits: structural edits keep the sector count, single-volume solid
/// repacks approximate the old percentage, and set repacks use the first part's count.
#[derive(Clone, Copy)]
pub(crate) enum RecoveryChange {
    /// Zero removes the record.
    Percent(u8),
    /// Exact count; zero sectors are invalid even though zero percent removes the record.
    Sectors(u32),
}

/// Header byte count of the NEWSUB `RR` recovery record built by
/// `build_legacy_recovery_block` (32 fixed + 2-byte name + 20-byte tail);
/// the tag table and parity sectors follow as data.
pub(crate) const RECOVERY_HEAD_SIZE: usize = 54;

/// RAR4 header CRC16 (standard CRC-32 truncated to 16 bits over `bytes[2..]`,
/// the body after the CRC field). Re-exported from the shared legacy checksum
/// module so the submodules keep reaching it through `super::header_crc16`.
pub(crate) use crate::format::dispatch::legacy_checksum::header_crc16;
