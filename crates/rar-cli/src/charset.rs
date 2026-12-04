//! `-sc<charset>[objects]`: the character set used when reading list files
//! and comments (and when writing comments, log files and redirected
//! messages), like WinRAR.
//!
//! Charsets: `U` UTF-16 (BOM detects endianness, missing BOM means little
//! endian), `F` UTF-8, `A` the native single-byte ANSI code page (`CP_ACP`
//! on Windows), `O` the OEM/DOS code page. Objects: `G` `-ilog` log files,
//! `L` list files, `C` comment files, `R` messages sent to redirected files
//! and pipes (Windows-only in WinRAR; here it also covers Unix redirection).
//! Without objects the charset applies to all of them.

use std::sync::OnceLock;

/// Encoding selected by the charset letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf16,
    Utf8,
    Ansi,
    Oem,
}

/// Object bits (`G`, `L`, `C`, `R`).
pub const OBJECT_LOG: u8 = 0b0001;
pub const OBJECT_LIST: u8 = 0b0010;
pub const OBJECT_COMMENT: u8 = 0b0100;
pub const OBJECT_REDIRECT: u8 = 0b1000;
const OBJECTS_ALL: u8 = 0b1111;

/// A parsed `-sc` specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Charset {
    pub encoding: Encoding,
    pub objects: u8,
}

static ACTIVE: OnceLock<Charset> = OnceLock::new();

/// Parse `-sc<charset>[objects]`; the charset is mandatory, at least one
/// object letter must be valid, and later letters do not repeat.
pub fn parse(spec: &str) -> Result<Charset, String> {
    let mut chars = spec.chars();
    let Some(letter) = chars.next() else {
        return Err("invalid -sc: the character set is missing".to_string());
    };
    let encoding = match letter.to_ascii_lowercase() {
        'u' => Encoding::Utf16,
        'f' => Encoding::Utf8,
        'a' => Encoding::Ansi,
        'o' => Encoding::Oem,
        other => {
            return Err(format!(
                "invalid -sc character set '{other}': expected U, F, A or O"
            ));
        }
    };
    let mut objects = 0u8;
    for object in chars {
        let bit = match object.to_ascii_lowercase() {
            'g' => OBJECT_LOG,
            'l' => OBJECT_LIST,
            'c' => OBJECT_COMMENT,
            'r' => OBJECT_REDIRECT,
            other => {
                return Err(format!(
                    "invalid -sc object '{other}': expected G, L, C or R"
                ));
            }
        };
        objects |= bit;
    }
    Ok(Charset {
        encoding,
        objects: if objects == 0 { OBJECTS_ALL } else { objects },
    })
}

/// Install the process-wide charset; `None` keeps the automatic decoding.
pub fn configure(spec: Option<&str>) -> Result<(), String> {
    let Some(spec) = spec else {
        return Ok(());
    };
    let charset = parse(spec)?;
    let _ = ACTIVE.set(charset);
    Ok(())
}

/// The configured charset when it covers `object`.
fn active(object: u8) -> Option<Charset> {
    ACTIVE
        .get()
        .copied()
        .filter(|charset| charset.objects & object != 0)
}

/// Decode bytes for `object`; `None` means the caller's automatic detection
/// should be used instead.
pub fn decode(bytes: &[u8], object: u8) -> Option<String> {
    let charset = active(object)?;
    Some(match charset.encoding {
        Encoding::Utf16 => decode_utf16(bytes),
        Encoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        Encoding::Ansi => decode_ansi(bytes),
        Encoding::Oem => decode_oem(bytes),
    })
}

/// Encode text for `object`; `None` means the default UTF-8 path applies.
///
/// WinRAR writes a byte order mark to comment files (`-scu`/`-scf` with `cw`)
/// but not to redirected messages (`lb -scur`), so the two differ.
pub fn encode(text: &str, object: u8) -> Option<Vec<u8>> {
    Some(encode_with(active(object)?, text))
}

fn encode_with(charset: Charset, text: &str) -> Vec<u8> {
    let bom = charset.objects & OBJECT_REDIRECT == 0;
    match charset.encoding {
        Encoding::Utf16 => {
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            if bom {
                out.extend_from_slice(&[0xFF, 0xFE]);
            }
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
        Encoding::Utf8 => {
            let mut out = Vec::with_capacity(text.len() + 3);
            if bom {
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            out.extend_from_slice(text.as_bytes());
            out
        }
        Encoding::Ansi => encode_system_ansi(text),
        Encoding::Oem => encode_oem(text),
    }
}

/// Encode a redirected message for `-sc…r`; `None` keeps the UTF-8 bytes.
///
/// Rar.txt marks object `R` as Windows-only, and the Unix build leaves
/// redirected output in the native encoding, so the switch is accepted but
/// inert off Windows.
pub fn encode_message(bytes: &[u8]) -> Option<Vec<u8>> {
    if !cfg!(windows) {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    encode(&text, OBJECT_REDIRECT)
}

/// Decode a comment file read from disk: with `-sc…c` the bytes are decoded
/// and stored as UTF-8; otherwise they are passed through unchanged, so
/// archives written without `-sc` keep byte-identical comments.
pub fn comment_input(bytes: Vec<u8>) -> Vec<u8> {
    match decode(&bytes, OBJECT_COMMENT) {
        Some(text) => text.into_bytes(),
        None => bytes,
    }
}

/// Encode a stored comment for `cw` (or stdout) with `-sc…c`.
pub fn comment_output(bytes: &[u8]) -> Option<Vec<u8>> {
    let text = String::from_utf8_lossy(bytes);
    encode(&text, OBJECT_COMMENT)
}

/// Decode a UTF-16 payload: a BOM wins, otherwise little endian is assumed.
fn decode_utf16(bytes: &[u8]) -> String {
    let (rest, big_endian) = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        (rest, false)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        (rest, true)
    } else {
        (bytes, false)
    };
    let units: Vec<u16> = rest
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            if big_endian {
                u16::from_be_bytes(*pair)
            } else {
                u16::from_le_bytes(*pair)
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

#[cfg(windows)]
fn wide_to_string(wide: &[u16]) -> String {
    String::from_utf16_lossy(wide)
}

#[cfg(windows)]
fn decode_codepage(bytes: &[u8], codepage: u32) -> String {
    use windows_sys::Win32::Globalization::MultiByteToWideChar;

    if bytes.is_empty() {
        return String::new();
    }
    let Ok(len) = i32::try_from(bytes.len()) else {
        return String::new();
    };
    let wide_len =
        unsafe { MultiByteToWideChar(codepage, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if wide_len <= 0 {
        return String::new();
    }
    let mut wide = vec![0u16; wide_len as usize];
    let written = unsafe {
        MultiByteToWideChar(
            codepage,
            0,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            wide_len,
        )
    };
    if written <= 0 {
        return String::new();
    }
    wide.truncate(written as usize);
    wide_to_string(&wide)
}

#[cfg(windows)]
fn encode_codepage(text: &str, codepage: u32) -> Vec<u8> {
    use windows_sys::Win32::Globalization::WC_NO_BEST_FIT_CHARS;
    use windows_sys::Win32::Globalization::WideCharToMultiByte;

    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return Vec::new();
    }
    let Ok(len) = i32::try_from(wide.len()) else {
        return text.as_bytes().to_vec();
    };
    let mut used: i32 = 0;
    let narrow_len = unsafe {
        WideCharToMultiByte(
            codepage,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if narrow_len <= 0 {
        return text.as_bytes().to_vec();
    }
    let mut narrow = vec![0u8; narrow_len as usize];
    let written = unsafe {
        WideCharToMultiByte(
            codepage,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            len,
            narrow.as_mut_ptr(),
            narrow_len,
            std::ptr::null(),
            &mut used,
        )
    };
    if written <= 0 {
        return text.as_bytes().to_vec();
    }
    narrow.truncate(written as usize);
    narrow
}

#[cfg(windows)]
fn decode_ansi(bytes: &[u8]) -> String {
    decode_codepage(bytes, windows_sys::Win32::Globalization::CP_ACP)
}

#[cfg(windows)]
fn decode_oem(bytes: &[u8]) -> String {
    decode_codepage(bytes, windows_sys::Win32::Globalization::CP_OEMCP)
}

#[cfg(windows)]
fn encode_system_ansi(text: &str) -> Vec<u8> {
    encode_codepage(text, windows_sys::Win32::Globalization::CP_ACP)
}

#[cfg(windows)]
fn encode_oem(text: &str) -> Vec<u8> {
    encode_codepage(text, windows_sys::Win32::Globalization::CP_OEMCP)
}

#[cfg(not(windows))]
fn decode_ansi(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| byte as char).collect()
}

#[cfg(not(windows))]
fn decode_oem(bytes: &[u8]) -> String {
    decode_ansi(bytes)
}

#[cfg(not(windows))]
fn encode_system_ansi(text: &str) -> Vec<u8> {
    text.chars()
        .map(|ch| u8::try_from(u32::from(ch)).unwrap_or(b'?'))
        .collect()
}

#[cfg(not(windows))]
fn encode_oem(text: &str) -> Vec<u8> {
    encode_system_ansi(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_parses_charset_and_objects() {
        assert_eq!(
            parse("uc").unwrap(),
            Charset {
                encoding: Encoding::Utf16,
                objects: OBJECT_COMMENT
            }
        );
        let all = parse("F").unwrap();
        assert_eq!(all.objects, OBJECTS_ALL);
        assert_eq!(parse("oL").unwrap().encoding, Encoding::Oem);
        assert!(parse("").unwrap_err().contains("missing"));
        assert!(parse("xl").unwrap_err().contains("character set"));
        assert!(parse("az").unwrap_err().contains("object"));
    }

    #[test]
    fn utf16_decodes_by_bom_and_defaults_to_le() {
        assert_eq!(decode_utf16(&[0xFF, 0xFE, b'a', 0]), "a");
        assert_eq!(decode_utf16(&[0xFE, 0xFF, 0, b'a']), "a");
        assert_eq!(decode_utf16(&[b'a', 0]), "a");
    }

    #[test]
    fn encode_uses_bom_only_for_comment_files() {
        let comment = encode_with(parse("uc").unwrap(), "ab");
        assert_eq!(comment, [0xFF, 0xFE, b'a', 0, b'b', 0]);
        let redirect = encode_with(parse("ur").unwrap(), "ab");
        assert_eq!(redirect, [b'a', 0, b'b', 0]);
        let utf8 = encode_with(parse("fc").unwrap(), "ab");
        assert_eq!(utf8, [0xEF, 0xBB, 0xBF, b'a', b'b']);
    }
}
