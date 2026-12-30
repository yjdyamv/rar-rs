//! `@listfile` handling shared by the `rar` and `unrar` binaries.
//!
//! A parameter starting with `@` names a plain text file whose lines are
//! file/member names; `@` alone reads the list from stdin. `//` starts a
//! comment (it and the rest of the line are discarded, even inside a name),
//! and `-@` disables list processing (`-@+` re-enables it), like WinRAR.
//! `-sc<charset>l` overrides the automatic decoding (UTF-8 with a Windows ANSI
//! (`CP_ACP`, e.g. CP936) then Latin-1 fallback; UTF-16 lists are detected by
//! their byte order mark).
//!
//! List sources are capped at `MAX_LISTFILE_BYTES` so a malformed or hostile
//! list file cannot make the CLI allocate without bound.

use std::io::Read;

use crate::cli::error::{CliError, CliResult, EXIT_OPEN};

/// Maximum number of bytes accepted from one list file (or stdin).
const MAX_LISTFILE_BYTES: usize = 16 * 1024 * 1024;

/// Read a list source up to `MAX_LISTFILE_BYTES`, rejecting anything larger.
fn read_bounded(reader: impl Read, what: &str) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    reader
        .take(MAX_LISTFILE_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|error| format!("read {what}: {error}"))?;
    if buf.len() > MAX_LISTFILE_BYTES {
        return Err(format!(
            "{what} exceeds the {MAX_LISTFILE_BYTES}-byte list file limit"
        ));
    }
    Ok(buf)
}

/// Whether `@listfile` processing is enabled (`-@` disables it, `-@+`
/// re-enables it; the last switch wins).
pub fn enabled(spec: Option<&str>) -> bool {
    !matches!(spec, Some(""))
}

/// Expand `@listfile` arguments into their lines; every other argument is
/// passed through unchanged.
pub fn expand(specs: &[String], list_files: Option<&str>) -> CliResult<Vec<String>> {
    if !enabled(list_files) {
        return Ok(specs.to_vec());
    }
    let mut out = Vec::new();
    for spec in specs {
        let Some(path) = spec.strip_prefix('@') else {
            out.push(spec.clone());
            continue;
        };
        let bytes = if path.is_empty() {
            read_bounded(std::io::stdin().lock(), "stdin").map_err(CliError::from)?
        } else {
            let file = std::fs::File::open(path).map_err(|error| {
                CliError::with_fixed_code(format!("Cannot open {path}: {error}"), EXIT_OPEN)
            })?;
            read_bounded(file, &format!("list file {path}")).map_err(CliError::from)?
        };
        let text = crate::cli::charset::decode(&bytes, crate::cli::charset::OBJECT_LIST)
            .unwrap_or_else(|| decode(&bytes));
        for line in text.lines() {
            let name = line.split("//").next().unwrap_or_default().trim_end();
            if !name.is_empty() {
                out.push(name.to_string());
            }
        }
    }
    Ok(out)
}

/// Decode with the Windows system ANSI code page (`CP_ACP`: CP936 on
/// Chinese Windows), so a Notepad "ANSI" `@listfile` decodes natively.
///
/// Mirror of `rar-rs`'s `format::decode_system_ansi` (crate-internal there,
/// hence this local copy). Returns `None` off Windows, on conversion failure
/// or when the conversion would yield U+FFFD replacement characters.
#[cfg(windows)]
fn decode_system_ansi(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};

    if bytes.is_empty() {
        return Some(String::new());
    }
    let len = i32::try_from(bytes.len()).ok()?;
    // Size the UTF-16 buffer first, then convert into it.
    let wide_len =
        unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if wide_len <= 0 {
        return None;
    }
    let mut wide = vec![0u16; wide_len as usize];
    let written =
        unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), wide_len) };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    let decoded = String::from_utf16(&wide).ok()?;
    (!decoded.contains(char::REPLACEMENT_CHARACTER)).then_some(decoded)
}

/// Non-Windows stub: the legacy Windows code pages have no native
/// equivalent, so the byte-preserving Latin-1 fallback applies.
#[cfg(not(windows))]
fn decode_system_ansi(_bytes: &[u8]) -> Option<String> {
    None
}

/// Decode a list file: UTF-8 (with or without its BOM), UTF-16 by BOM,
/// otherwise the Windows system ANSI code page, with a byte-preserving
/// Latin-1 fallback for legacy single-byte encodings.
pub fn decode(bytes: &[u8]) -> String {
    // Notepad-style UTF-8 list files carry a BOM; without stripping it the
    // first entry would start with U+FEFF.
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_be_bytes(*pair))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => decode_system_ansi(bytes)
            .unwrap_or_else(|| bytes.iter().map(|&byte| byte as char).collect()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::{decode, enabled, expand, read_bounded};

    #[test]
    fn listfiles_expand_with_comments_and_passthrough() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("files.lst");
        std::fs::write(
            &list,
            b"a.txt\r\nb.txt // keep b\r\n// whole line comment\r\n\r\nc dir/\r\n",
        )
        .unwrap();
        let expanded = expand(
            &[format!("@{}", list.display()), "plain.txt".to_string()],
            None,
        )
        .unwrap();
        assert_eq!(expanded, ["a.txt", "b.txt", "c dir/", "plain.txt"]);

        // `-@` disables list processing entirely.
        let raw = expand(&[format!("@{}", list.display())], Some("")).unwrap();
        assert_eq!(raw.len(), 1);
        assert!(raw[0].starts_with('@'));
        assert!(!enabled(Some("")));
        assert!(enabled(Some("+")));
    }

    #[test]
    fn bounded_list_reader_rejects_oversized_sources() {
        let err = read_bounded(std::io::repeat(b'a').take(17 * 1024 * 1024), "list").unwrap_err();
        assert!(err.contains("list file limit"), "{err}");
        assert_eq!(read_bounded(&b"a.txt\n"[..], "list").unwrap(), b"a.txt\n");
    }

    #[test]
    fn utf16_bom_is_detected() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "a.txt\r\nb.txt".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode(&bytes), "a.txt\r\nb.txt");
        // Legacy single-byte encodings fall back to the ANSI code page on
        // Windows and to byte-preserving Latin-1 elsewhere. `CP_ACP` is
        // locale-dependent (CP936 on Chinese Windows), so assert the
        // no-replacement-character contract rather than the decoded text.
        #[cfg(windows)]
        assert!(
            !decode(&[0xE9, b'.', b't']).contains(char::REPLACEMENT_CHARACTER),
            "ANSI fallback leaked U+FFFD"
        );
        #[cfg(not(windows))]
        assert_eq!(decode(&[0xE9, b'.', b't']), "é.t");
        // A UTF-8 BOM must not leak into the first entry.
        assert_eq!(decode(&[0xEF, 0xBB, 0xBF, b'a', b'.', b't']), "a.t");
    }

    /// The CLI's local mirror of the library's `format::decode_system_ansi`:
    /// a successful decode must never leak U+FFFD, while the decoded text
    /// itself depends on the machine's `CP_ACP` (so it is not asserted).
    #[cfg(windows)]
    #[test]
    fn ansi_decode_declines_replacement_characters() {
        assert_eq!(super::decode_system_ansi(b""), Some(String::new()));
        for bytes in [&[0xE9][..], &[0xE9, b'.', b't'][..], &[0xD6, 0xD0][..]] {
            if let Some(text) = super::decode_system_ansi(bytes) {
                assert!(
                    !text.contains(char::REPLACEMENT_CHARACTER),
                    "ANSI decode of {bytes:02X?} leaked U+FFFD: {text:?}"
                );
            }
        }
    }
}
