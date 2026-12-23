//! DOS attribute masks (`-e[+]<attr>`, `-ao`, `-ac`, `-ai`).
//!
//! WinRAR's attribute switches speak the Windows DOS attribute bits. On a
//! Windows host the bits come from the filesystem; elsewhere the archive's
//! stored value is still interpreted the same way (a Unix-host member stores
//! permission bits in its attribute field, so the letter masks only line up
//! for DOS-host members, which is also true of UnRAR).

use crate::cli::error::CliError;

/// DOS attribute bits named by Rar.txt's `DSHARVC` letters. `V` is the
/// device bit and `C` the NTFS-compressed bit.
pub const DIRECTORY: u64 = 0x10;
pub const SYSTEM: u64 = 0x04;
pub const HIDDEN: u64 = 0x02;
pub const ARCHIVE: u64 = 0x20;
pub const READONLY: u64 = 0x01;
pub const COMPRESSED: u64 = 0x800;
pub const DEVICE: u64 = 0x40;

/// The include/exclude pair parsed from every `-e[+]<attr>` switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttrFilter {
    /// Non-zero: keep only members carrying at least one of these bits.
    pub include: u64,
    /// Drop members carrying any of these bits.
    pub exclude: u64,
}

impl AttrFilter {
    /// Parse the raw switch values collected by clap (`+rh`, `rh`, `-rh`,
    /// `0x20`, `040`, `32`).
    pub fn from_switches(values: &[String]) -> Result<Self, CliError> {
        let mut filter = Self::default();
        for value in values {
            let (include, spec) = match value.strip_prefix('+') {
                Some(rest) => (true, rest),
                None => (false, value.strip_prefix('-').unwrap_or(value)),
            };
            let mask = parse_attr_mask(spec)
                .ok_or_else(|| CliError::from(format!("invalid attribute mask: -e{value}")))?;
            if include {
                filter.include |= mask;
            } else {
                filter.exclude |= mask;
            }
        }
        Ok(filter)
    }

    pub fn is_empty(&self) -> bool {
        self.include == 0 && self.exclude == 0
    }

    /// Whether an item with `attrs` survives both masks.
    pub fn keeps(&self, attrs: u64) -> bool {
        if self.include != 0 && attrs & self.include == 0 {
            return false;
        }
        attrs & self.exclude == 0
    }
}

/// Parse `DSHARVC` letters, decimal, octal (`0…`) or hex (`0x…`).
pub fn parse_attr_mask(spec: &str) -> Option<u64> {
    if spec.is_empty() {
        return None;
    }
    let numeric = if let Some(digits) = spec.strip_prefix("0x").or_else(|| spec.strip_prefix("0X"))
    {
        u64::from_str_radix(digits, 16).ok()
    } else if spec.len() > 1 && spec.starts_with('0') && spec.chars().all(|c| c.is_ascii_digit()) {
        u64::from_str_radix(&spec[1..], 8).ok()
    } else {
        spec.parse::<u64>().ok()
    };
    if let Some(mask) = numeric {
        return Some(mask);
    }
    let mut mask = 0;
    for letter in spec.chars() {
        mask |= match letter.to_ascii_uppercase() {
            'D' => DIRECTORY,
            'S' => SYSTEM,
            'H' => HIDDEN,
            'A' => ARCHIVE,
            'R' => READONLY,
            'C' => COMPRESSED,
            'V' => DEVICE,
            _ => return None,
        };
    }
    Some(mask)
}

/// DOS attributes of a disk file or directory.
#[cfg(windows)]
pub fn attributes_of(path: &std::path::Path) -> Option<u64> {
    use std::os::windows::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .map(|meta| u64::from(meta.file_attributes()))
}

/// On other hosts the DOS bits do not exist; report the bits WinRAR's
/// mappings imply (Archive for a file, Directory for a directory) so the
/// letter masks keep their meaning and `-ao` does not silently drop files.
#[cfg(not(windows))]
pub fn attributes_of(path: &std::path::Path) -> Option<u64> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        let mut attrs = if meta.is_dir() { DIRECTORY } else { ARCHIVE };
        if mode & 0o200 == 0 {
            attrs |= READONLY;
        }
        Some(attrs)
    }
    #[cfg(not(unix))]
    {
        Some(if meta.is_dir() { DIRECTORY } else { ARCHIVE })
    }
}

/// `-ao`: only files whose Archive bit is set are added. Directories and
/// hosts without the bit pass through.
#[cfg(windows)]
pub fn has_archive_bit(path: &std::path::Path) -> bool {
    attributes_of(path).is_some_and(|attrs| attrs & ARCHIVE != 0)
}

#[cfg(not(windows))]
pub fn has_archive_bit(_path: &std::path::Path) -> bool {
    true
}

/// `-ac`: clear the Archive bit after a successful add (Windows only).
#[cfg(windows)]
pub fn clear_archive_bit(path: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_ARCHIVE, SetFileAttributesW};
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    use std::os::windows::fs::MetadataExt;
    let mut attrs = meta.file_attributes();
    if attrs & FILE_ATTRIBUTE_ARCHIVE == 0 || meta.is_dir() {
        return;
    }
    attrs &= !FILE_ATTRIBUTE_ARCHIVE;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let _ = unsafe { SetFileAttributesW(wide.as_ptr(), attrs) };
}

#[cfg(not(windows))]
pub fn clear_archive_bit(_path: &std::path::Path) {}

/// Filter `collected` in place: `-e` masks plus `-ao`.
pub fn retain_collected(
    collected: &mut Vec<crate::cli::name_policy::Collected>,
    filter: AttrFilter,
    archive_only: bool,
) {
    if filter.is_empty() && !archive_only {
        return;
    }
    collected.retain(|item| {
        if archive_only && !item.is_dir && !has_archive_bit(&item.path) {
            return false;
        }
        if filter.is_empty() {
            return true;
        }
        let attrs =
            attributes_of(&item.path).unwrap_or(if item.is_dir { DIRECTORY } else { ARCHIVE });
        filter.keeps(attrs)
    });
}

/// Mark every extracted path as NTFS-compressed (`-oc`). Compression is a
/// file-system control operation, not an attribute bit: `SetFileAttributesW`
/// silently ignores `FILE_ATTRIBUTE_COMPRESSED`, so this uses
/// `FSCTL_SET_COMPRESSION`. Errors are best-effort — a volume without
/// compression support must not turn a successful extraction into a failure.
pub fn compress_extracted(paths: &[std::path::PathBuf]) {
    #[cfg(windows)]
    {
        for path in paths {
            let _ = compress_one(path);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = paths;
    }
}

#[cfg(windows)]
fn compress_one(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_READ,
        FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    // `FSCTL_SET_COMPRESSION` with `COMPRESSION_FORMAT_DEFAULT` (`1u16`).
    const FSCTL_SET_COMPRESSION: u32 = 0x0009_C040;
    const COMPRESSION_FORMAT_DEFAULT: u16 = 1;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // `FILE_FLAG_BACKUP_SEMANTICS` lets the same call open a directory.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let mut format = COMPRESSION_FORMAT_DEFAULT;
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_COMPRESSION,
            std::ptr::from_mut(&mut format).cast(),
            std::mem::size_of::<u16>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    let error = std::io::Error::last_os_error();
    unsafe { CloseHandle(handle) };
    if ok == 0 { Err(error) } else { Ok(()) }
}

/// Set a file's creation (and modification) time to `time`, the way
/// WinRAR's `ch -amr` restores the saved archive time. No-op on non-Windows
/// hosts (they have no portable creation time; the caller sets the mtime).
pub fn set_created_time(
    path: &std::path::Path,
    time: std::time::SystemTime,
) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FILE_WRITE_ATTRIBUTES, OPEN_EXISTING, SetFileTime,
        };

        let (secs, ns) =
            rar_rs::internal::time::system_time_to_unix_signed(time).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "timestamp is outside the Windows FILETIME range",
                )
            })?;
        let filetime =
            u64::try_from((i128::from(secs) + 11_644_473_600) * 10_000_000 + i128::from(ns) / 100)
                .map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "timestamp is outside the Windows FILETIME range",
                    )
                })?;
        let stamp = FILETIME {
            dwLowDateTime: (filetime & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (filetime >> 32) as u32,
        };
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_WRITE_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let ok = unsafe { SetFileTime(handle, &stamp, std::ptr::null(), std::ptr::null()) };
        let error = std::io::Error::last_os_error();
        unsafe { CloseHandle(handle) };
        if ok == 0 { Err(error) } else { Ok(()) }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, time);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_parse_letters_numbers_and_prefixes() {
        assert_eq!(parse_attr_mask("rh"), Some(READONLY | HIDDEN));
        assert_eq!(parse_attr_mask("+rh"), None);
        assert_eq!(parse_attr_mask("0x20"), Some(ARCHIVE));
        assert_eq!(parse_attr_mask("040"), Some(ARCHIVE));
        assert_eq!(parse_attr_mask("32"), Some(ARCHIVE));
        assert_eq!(parse_attr_mask("q"), None);
        let filter = AttrFilter::from_switches(&["+a".into(), "h".into()]).unwrap();
        assert_eq!(filter.include, ARCHIVE);
        assert_eq!(filter.exclude, HIDDEN);
        assert!(filter.keeps(ARCHIVE));
        assert!(!filter.keeps(ARCHIVE | HIDDEN));
        assert!(!filter.keeps(READONLY));
    }
}
