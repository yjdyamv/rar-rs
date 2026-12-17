//! Cross-family dispatch and shared adapters for the container pipelines:
//! bounded-memory writer adapters ([`io_adapters`]), the stream accessors
//! ([`stream_mut`], [`stream_len`],
//! [`seek_past_data_area`]), the format-neutral
//! member entry points in [`write`](mod@write), the cross-volume split merge
//! ([`split_member`]), the shared legacy [`legacy_checksum`], DOS time fields
//! ([`dos_time`]), format-side entry views ([`entry_view`]) and the
//! family-neutral read orchestration in [`read`].

pub(crate) mod dos_time;
pub(crate) mod entry_view;
pub(crate) mod io_adapters;
pub(crate) mod legacy_checksum;
pub(crate) mod read;
pub(crate) mod split_member;
pub(crate) mod stream_access;
pub(crate) mod write;

pub(crate) use self::stream_access::{seek_past_data_area, stream_len, stream_mut};
