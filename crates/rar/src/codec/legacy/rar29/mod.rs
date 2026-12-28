//! RAR 2.9/3.x/4.x codec: decoder and encoder side by side.

pub(crate) mod decoder;
pub(crate) mod encoder;

pub(crate) use decoder::*;

/// Largest byte range one RAR 2.9 VM filter record may cover.
///
/// The reference VM executes a standard filter over one bounded block per
/// record (WinRAR emits x86 chunks of 64 KiB, the VM accepts 128 KiB).
/// Enforcing the ceiling on decode keeps `filtered_range` from buffering a
/// whole member's output just because a hand-made record declares a huge
/// block, and keeps the streaming decoder's memory bounded by the flush
/// chunk plus one filter block.
pub(crate) const MAX_VM_FILTER_BLOCK_SIZE: usize = 128 * 1024;
