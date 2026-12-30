//! RAR5 read path: block scanning, quick-open resolution and member
//! decoding.
//!
//! Role split:
//! - [`open`] — RAR5 full/quick scan and quick-open parsing,
//! - [`solid`] — RAR5 solid-chain decode driver,
//! - [`decode`] — packed-data assembly and member decoding,
//! - [`payload`] — the member decode façade and chunk reader,
//! - [`verify`] — integrity verification of decoded members.
//!
//! The family-neutral read orchestration (opening across families,
//! extraction, destinations) lives in [`crate::format::dispatch::read`].

pub(crate) mod decode;
pub(crate) mod open;
pub(crate) mod payload;
pub(crate) mod solid;
pub(crate) mod verify;

pub(crate) use decode::read_streams_with;
#[cfg(feature = "parallel")]
pub(crate) use verify::verify_integrity_for;

use crate::error::{RarError, RarResult};
use crate::model::FileHeader;

/// The dictionary size a member declares, after enforcing the extraction cap
/// (`ExtractOptions::max_dict_size`, WinRAR's `-mdx`).
///
/// RAR5 uses `128 KiB << comp_dict_size`; RAR7 carries the byte count
/// directly, and a hostile header can push that to a multi-TiB value, so
/// every decode entry point must go through this before allocating.
pub(crate) fn capped_dict_bytes(hdr: &FileHeader, max_dict_size: Option<u64>) -> RarResult<u64> {
    let bytes = match hdr.dict_size_bytes {
        Some(bytes) => bytes,
        None => (128u64 * 1024) << hdr.comp_dict_size,
    };
    enforce_dict_cap(&hdr.name, bytes, max_dict_size)?;
    Ok(bytes)
}

/// Enforce the extraction dictionary cap with an actionable WinRAR-style
/// message: the actual dictionary size, the limit, and the exact switches
/// that raise it.
pub(crate) fn enforce_dict_cap(
    name: &str,
    bytes: u64,
    max_dict_size: Option<u64>,
) -> RarResult<()> {
    let Some(cap) = max_dict_size else {
        return Ok(());
    };
    if bytes <= cap {
        return Ok(());
    }
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    let size_text = if bytes.is_multiple_of(GIB) {
        format!("{}g", bytes / GIB)
    } else if bytes.is_multiple_of(MIB) {
        format!("{}m", bytes / MIB)
    } else if bytes.is_multiple_of(KIB) {
        format!("{}k", bytes / KIB)
    } else {
        bytes.to_string()
    };
    let cap_text = if cap.is_multiple_of(GIB) {
        format!("{} GiB", cap / GIB)
    } else if cap.is_multiple_of(MIB) {
        format!("{} MiB", cap / MIB)
    } else {
        format!("{cap} bytes")
    };
    let suggestion = if bytes < GIB && bytes.is_multiple_of(MIB) {
        format!("{}m", bytes / MIB)
    } else {
        format!("{}g", bytes.div_ceil(GIB))
    };
    Err(RarError::limit_exceeded(
        cap,
        format!(
            "{name}: dictionary size {size_text} ({bytes} bytes) exceeds the {cap_text} extraction cap; use -mdx{suggestion} or -md{suggestion} to extract anyway"
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::enforce_dict_cap;

    #[test]
    fn dictionary_cap_error_names_the_size_and_exact_switch() {
        let cap = 4 * 1024 * 1024 * 1024u64;
        let bytes = 4224 * 1024 * 1024u64;
        let err = enforce_dict_cap("ida95/ida-pro_95_armwin.exe", bytes, Some(cap)).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("dictionary size 4224m"), "{text}");
        assert!(text.contains("exceeds the 4 GiB extraction cap"), "{text}");
        assert!(
            text.contains("use -mdx5g or -md5g to extract anyway"),
            "{text}"
        );
        assert!(enforce_dict_cap("x", bytes, Some(bytes)).is_ok());
        assert!(enforce_dict_cap("x", bytes, None).is_ok());
    }
}
