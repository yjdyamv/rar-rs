//! The commit journal's on-disk protocol: the versioned, tab-separated record
//! format, field escaping (raw bytes on Unix, so a non-UTF-8 name round-trips
//! exactly) and the hidden backup/park sibling names.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use super::primitives::parent_dir;
use super::primitives::{
    COMMIT_DONE_TAIL, COMMIT_JOURNAL_TAIL, COMMIT_JOURNAL_WRITING_TAIL, COMPONENT_MAX, fixed_name,
};
use crate::error::RarResult;
use crate::fs::evidence::{digest_hex, journal_stamp};

/// Hidden sibling used to park a destination file during [`super::commit_files_locked`].
///
/// Fixed, not unique: the name has to be recomputable from the base alone when
/// the journal is replayed after a crash (`fixed_name` budgets the component
/// so a 240-byte archive name still yields a legal 255-byte sibling).
pub(super) fn backup_sibling_path(dest: &Path, _suffix: &str) -> PathBuf {
    dest.with_file_name(super::primitives::fixed_name(
        &super::primitives::base_name(dest),
        super::primitives::BACKUP_TAIL,
    ))
}

// The legacy marker had room for 242 bytes, but truncating before a
// four-byte character could leave as few as 239. Even a base that fits
// exactly in that prefix can therefore share a decision with a longer one.
const FIRST_AMBIGUOUS_BASE_LEN: usize = COMPONENT_MAX - 1 - COMMIT_DONE_TAIL.len() - 3;

/// Keep ordinary names unchanged. For every potentially shared decision,
/// derive all three siblings from the *whole* base. A distinct final suffix
/// keeps even a literal short base equal to the digest out of this namespace.
fn commit_path(parent: &Path, base: &str, tail: &str) -> PathBuf {
    if base.len() < FIRST_AMBIGUOUS_BASE_LEN {
        return parent.join(fixed_name(base, tail));
    }
    let digest = digest_hex(&Sha256::digest(base.as_bytes()));
    parent.join(format!(".{digest}{tail}.hashed"))
}

/// A published legacy plan may still govern the destinations, but neither
/// its records nor an empty (possibly shared) marker identify the owner.
pub(super) fn legacy_journal_path(parent: &Path, base: &str) -> Option<PathBuf> {
    (base.len() >= FIRST_AMBIGUOUS_BASE_LEN)
        .then(|| parent.join(fixed_name(base, COMMIT_JOURNAL_TAIL)))
}

/// Published plan for an in-flight multi-file commit.
pub(super) fn journal_path(parent: &Path, base: &str) -> PathBuf {
    commit_path(parent, base, COMMIT_JOURNAL_TAIL)
}

/// Marker written after every staged file is installed, before the backups
/// are dropped. Its presence tells recovery the new set won.
pub(super) fn commit_done_path(parent: &Path, base: &str) -> PathBuf {
    commit_path(parent, base, COMMIT_DONE_TAIL)
}

/// Where the journal is written before it is renamed into place.
pub(super) fn journal_writing_path(parent: &Path, base: &str) -> PathBuf {
    commit_path(parent, base, COMMIT_JOURNAL_WRITING_TAIL)
}

/// Journal format for the escaped layout with explicit `park` records.
/// Versioned so a foreign or truncated journal is never misread as a commit
/// plan, and so a reader that does not know a record kind keeps the journal
/// instead of guessing.
pub(super) const VERSION: &str = "rar5commit v4";
pub(super) const DONE: &str = "rar5done v4 ";

pub(super) fn decision(body: &str) -> String {
    format!("{DONE}{}\n", digest_hex(&Sha256::digest(body.as_bytes())))
}

pub(super) fn namespace(parent: &Path, base: &str) -> io::Result<String> {
    #[cfg(any(unix, windows))]
    let parent = &parent.canonicalize()?;
    let id = journal_stamp(parent, true)?;
    Ok(format!(
        "{VERSION}\t{id}\t{}\t",
        digest_hex(&Sha256::digest(base.as_bytes()))
    ))
}

/// Escape one journal field so the tab-separated, one-record-per-line format
/// stays unambiguous: `\`, `\t` and `\n` get a backslash form, and every
/// other control character is written as `\r` or `\xNN`. Control characters
/// are legal on Unix, so they are escaped rather than rejected (rejecting
/// them here failed a whole multi-volume commit after staging).
#[cfg(not(unix))]
pub(super) fn escape_journal_field(name: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => {
                out.push_str("\\x");
                out.push(HEX[((c as u32 >> 4) & 0xF) as usize] as char);
                out.push(HEX[(c as u32 & 0xF) as usize] as char);
            }
            c => out.push(c),
        }
    }
    out
}

/// Inverse of [`escape_journal_field`]; `None` marks a malformed field (an
/// unknown escape, a truncated `\xNN`, or a raw control character).
#[cfg(not(unix))]
pub(super) fn unescape_journal_field(field: &str) -> Option<String> {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next()? {
                '\\' => out.push('\\'),
                't' => out.push('\t'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                'x' => {
                    let hi = chars.next()?.to_digit(16)?;
                    let lo = chars.next()?.to_digit(16)?;
                    out.push(char::from_u32(hi * 16 + lo)?);
                }
                _ => return None,
            },
            c if c.is_control() => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// Escape one file name into a journal field. On Unix the raw `OsStr` bytes
/// are escaped (`\xNN` for every byte >= 0x80 or control byte), so a name
/// that is not valid UTF-8 round-trips exactly; elsewhere the lossy spelling
/// is escaped as before.
#[cfg(unix)]
fn escape_journal_name(name: &OsStr) -> String {
    use std::os::unix::ffi::OsStrExt;
    escape_journal_bytes(name.as_bytes())
}

#[cfg(not(unix))]
fn escape_journal_name(name: &OsStr) -> String {
    escape_journal_field(&name.to_string_lossy())
}

/// Inverse of [`escape_journal_name`], rebuilding the raw name.
#[cfg(unix)]
pub(super) fn unescape_journal_name(field: &str) -> Option<OsString> {
    use std::os::unix::ffi::OsStringExt;
    unescape_journal_bytes(field.as_bytes()).map(OsString::from_vec)
}

#[cfg(not(unix))]
pub(super) fn unescape_journal_name(field: &str) -> Option<OsString> {
    unescape_journal_field(field).map(OsString::from)
}

/// Byte-level field escaping: `\`, `\t`, `\n` and `\r` keep their backslash
/// forms, printable ASCII stays literal, and every other byte (a control
/// byte or one above 0x7F) becomes `\xNN`. The escape is one byte per input
/// byte, so a non-UTF-8 name is not rewritten to U+FFFD like
/// `to_string_lossy` would.
#[cfg(unix)]
fn escape_journal_bytes(name: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(name.len());
    for &byte in name {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b if b.is_ascii_graphic() || b == b' ' => out.push(b as char),
            b => {
                out.push_str("\\x");
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0xF) as usize] as char);
            }
        }
    }
    out
}

/// Inverse of [`escape_journal_bytes`]: one output byte per literal byte and
/// per `\xNN`. `None` marks a malformed field (an unknown escape, a
/// truncated `\xNN`, or a raw control byte).
#[cfg(unix)]
fn unescape_journal_bytes(field: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(field.len());
    let mut index = 0;
    while index < field.len() {
        let byte = field[index];
        index += 1;
        match byte {
            b'\\' => {
                let escape = *field.get(index)?;
                index += 1;
                match escape {
                    b'\\' => out.push(b'\\'),
                    b't' => out.push(b'\t'),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b'x' => {
                        let hi = hex_digit(*field.get(index)?)?;
                        let lo = hex_digit(*field.get(index + 1)?)?;
                        index += 2;
                        out.push(hi * 16 + lo);
                    }
                    _ => return None,
                }
            }
            b if b.is_ascii_control() => return None,
            b => out.push(b),
        }
    }
    Some(out)
}

#[cfg(unix)]
fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A journal record may only name a plain sibling of the journal's
/// directory. Reject separators, `.`/`..`, NUL and Windows drive-relative
/// names (`C:evil`), all of which would make `parent.join(name)` leave
/// `parent` — a planted journal must never become a file primitive outside
/// the archive's own directory. A backslash is a legal filename character on
/// Unix (v2 escapes it, so records stay unambiguous) and only Windows treats
/// it as a separator. On Unix the check runs on the raw bytes, so a
/// non-UTF-8 name is validated without a lossy round trip.
pub(super) fn plain_journal_name(name: &OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let bytes = name.as_bytes();
        let plain_bytes = !bytes.is_empty()
            && bytes != b"."
            && bytes != b".."
            && !bytes.contains(&0)
            && !bytes.contains(&b'/');
        let mut components = Path::new(name).components();
        plain_bytes
            && matches!(
                (components.next(), components.next()),
                (Some(Component::Normal(part)), None) if part == name
            )
    }
    #[cfg(not(unix))]
    {
        let Some(name) = name.to_str() else {
            return false;
        };
        if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
            return false;
        }
        if name.contains('/') {
            return false;
        }
        #[cfg(windows)]
        if name.contains('\\') {
            return false;
        }
        let mut components = Path::new(name).components();
        matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(part)), None) if part == OsStr::new(name)
        )
    }
}

pub(crate) struct WrittenJournal {
    pub(super) token: String,
    pub(super) workspace: Option<(PathBuf, String)>,
}

/// Serialize the commit plan: one record per file — `backup` (hidden, dropped
/// on success), `park` (kept on success) or `install` — with names relative to
/// `parent` and escaped. Written before anything moves, via a sibling rename
/// so a torn write cannot leave a half journal for recovery to misread.
pub(crate) fn write_commit_journal(
    parent: &Path,
    base: &str,
    backups: &[(PathBuf, PathBuf)],
    install: &[(PathBuf, PathBuf)],
    parks: &[(PathBuf, PathBuf)],
) -> RarResult<WrittenJournal> {
    fn leaf(path: &Path) -> io::Result<String> {
        let name = path
            .file_name()
            .filter(|name| plain_journal_name(name))
            .ok_or_else(|| io::Error::other("invalid journal leaf"))?;
        Ok(escape_journal_name(name))
    }
    let mut body = format!(
        "{}{:032x}\n",
        namespace(parent, base)?,
        rand::random::<u128>()
    );
    let mut private = None;
    let mut slots = std::collections::HashSet::new();
    let mut originals = std::collections::HashSet::new();
    let mut outputs = std::collections::HashSet::new();
    for (kind, records) in [("backup", backups), ("park", parks), ("install", install)] {
        for (from, to) in records {
            let installing = kind == "install";
            let destinations = if installing {
                &mut outputs
            } else {
                &mut originals
            };
            let dir = parent_dir(from);
            let nested = dir != parent;
            if parent_dir(to) != parent
                || !destinations.insert(leaf(to)?)
                || !slots.insert((nested, leaf(from)?))
                || (nested && (!installing || parent_dir(&dir) != parent))
            {
                return Err(io::Error::other("conflicting journal paths").into());
            }
            if nested {
                if let Some((previous, _)) = &private {
                    if previous != &dir {
                        return Err(io::Error::other("multiple staging directories").into());
                    }
                } else {
                    let id = super::workspace::registration(&dir)?;
                    body.push_str(&format!("dir\t{}\t{id}\n", leaf(&dir)?));
                    private = Some((dir, id));
                }
            }
            let stamp = journal_stamp(if installing { from } else { to }, false)?;
            let kind = if nested { "nested" } else { kind };
            body.push_str(&format!(
                "{kind}\t{}\t{}\t{stamp}\n",
                leaf(from)?,
                leaf(to)?
            ));
        }
    }
    if originals
        .union(&outputs)
        .any(|leaf| slots.contains(&(false, leaf.clone())))
    {
        return Err(io::Error::other("overlapping journal paths").into());
    }
    let marker = decision(&body);
    body.push_str(&marker);
    let path = journal_path(parent, base);
    let tmp = journal_writing_path(parent, base);
    // Persist both the complete plan and its published name before the
    // first park. Syncing only after installation can strand the backups.
    let mut file = fs::File::create_new(&tmp)?;
    file.write_all(body.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, &path)?;
    super::primitives::sync_parent_dir(parent)?;
    Ok(WrittenJournal {
        token: marker,
        workspace: private,
    })
}
