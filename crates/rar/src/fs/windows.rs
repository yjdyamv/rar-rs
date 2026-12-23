//! Windows-specific filesystem FFI: NTFS alternate data streams and the
//! file timestamps `std` does not expose. This is the platform leaf for
//! those calls — the format modules consume it instead of touching Win32
//! directly.

use std::path::Path;

use crate::error::{RarError, RarResult};

/// Whether an archive-supplied NTFS stream name is safe to append to a
/// destination path. The on-disk form is `:stream`; only a single leading
/// colon is allowed, and no path separator or Windows-reserved character may
/// appear (a `\` or embedded `:` in the name is what could steer the
/// `CreateFileW` call off the intended file).
pub(crate) fn valid_stream_name(name: &str) -> bool {
    let rest = name.strip_prefix(':').unwrap_or(name);
    !rest.is_empty()
        && rest.chars().all(|c| {
            c >= ' '
                && c != ':'
                && c != '\\'
                && c != '/'
                && !matches!(c, '*' | '?' | '"' | '<' | '>' | '|')
        })
}

/// Read an NTFS alternate data stream (`path` + `stream_name` like
/// `:Zone.Identifier`) on Windows; `None` when the stream is absent or
/// unreadable (a missing Mark of the Web is normal, not an error).
pub(crate) fn read_stream(path: &Path, stream_name: &str) -> Option<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileSizeEx,
        OPEN_EXISTING, ReadFile,
    };
    if !valid_stream_name(stream_name) {
        return None;
    }
    let mut full: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    for unit in stream_name.encode_utf16() {
        full.insert(full.len() - 1, unit);
    }
    // SAFETY: `full` is NUL-terminated and outlives the call; the null
    // security-attributes and template pointers are the documented defaults.
    let handle = unsafe {
        CreateFileW(
            full.as_ptr(),
            0x8000_0000, // GENERIC_READ
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut size = 0i64;
    let mut data = Vec::new();
    // SAFETY: `handle` is a valid handle returned above and `size` is a
    // live i64 out-parameter.
    let sized = unsafe { GetFileSizeEx(handle, &mut size) } != 0;
    if sized && (1..=MAX_MOTW_BYTES as i64).contains(&size) {
        data.resize(size as usize, 0);
        let mut read = 0u32;
        // SAFETY: the buffer was sized from the checked stream size
        // (≤ MAX_MOTW_BYTES) so `data.len()` fits `u32`, and `read` is a
        // live out-parameter.
        let ok = unsafe {
            ReadFile(
                handle,
                data.as_mut_ptr() as *mut _,
                data.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            data.clear();
        } else {
            data.truncate(read as usize);
        }
    }
    // SAFETY: `handle` was opened above and is closed exactly once.
    unsafe { CloseHandle(handle) };
    (!data.is_empty()).then_some(data)
}

/// Upper bound for a Mark of the Web stream: real ones are a few hundred
/// bytes, so this only guards against a pathological file.
const MAX_MOTW_BYTES: usize = 1024 * 1024;

/// Write `data` through `write_chunk` in pieces of at most `max_chunk`
/// bytes. `WriteFile` takes a 32-bit byte count, so a larger NTFS stream
/// must be submitted in several calls; a short write resumes at the offset
/// it reached. Factored out so the chunking loop is testable without a real
/// >4 GiB stream.
fn write_chunked(
    data: &[u8],
    max_chunk: usize,
    mut write_chunk: impl FnMut(&[u8]) -> std::io::Result<usize>,
) -> RarResult<()> {
    let max_chunk = max_chunk.max(1);
    let mut written = 0usize;
    while written < data.len() {
        let take = (data.len() - written).min(max_chunk);
        let n = write_chunk(&data[written..written + take]).map_err(RarError::Io)?;
        if n == 0 {
            return Err(RarError::Io(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "NTFS stream write made no progress",
            )));
        }
        written += n;
    }
    Ok(())
}

/// Write an NTFS alternate data stream (`path` + `stream_name` like
/// `:custom1`) on Windows.
pub(crate) fn write_stream(path: &Path, stream_name: &str, data: &[u8]) -> RarResult<()> {
    if !valid_stream_name(stream_name) {
        return Err(RarError::format(format!(
            "invalid NTFS stream name {stream_name:?}"
        )));
    }
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_ALWAYS, WriteFile,
    };
    let mut full: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    for unit in stream_name.encode_utf16() {
        full.insert(full.len() - 1, unit);
    }
    // SAFETY: `full` is NUL-terminated and outlives the call; the null
    // security-attributes and template pointers are the documented defaults.
    let handle = unsafe {
        CreateFileW(
            full.as_ptr(),
            0x4000_0000 | 0x8000_0000, // GENERIC_WRITE | GENERIC_READ
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(RarError::Io(std::io::Error::last_os_error()));
    }
    let result = write_chunked(data, u32::MAX as usize, |chunk| {
        let mut written = 0u32;
        // SAFETY: `handle` is valid until `CloseHandle` below, `chunk`
        // points to `chunk.len()` initialized bytes (fits `u32` because the
        // cap is `u32::MAX`), and `written` is a live out-parameter.
        let ok = unsafe {
            WriteFile(
                handle,
                chunk.as_ptr() as *const _,
                chunk.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(written as usize)
        }
    });
    // SAFETY: `handle` was opened above and is closed exactly once.
    unsafe { CloseHandle(handle) };
    result
}

/// Set a file's creation time (Windows only) via `SetFileTime`.
pub(crate) fn set_creation_time(path: &Path, secs: i64, ns: u32) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, OPEN_EXISTING, SetFileTime,
    };
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the null
    // security-attributes and template pointers are the documented defaults.
    // `FILE_FLAG_BACKUP_SEMANTICS` allows opening directories.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_WRITE_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let ft_100ns =
        u64::try_from((i128::from(secs) + 11_644_473_600) * 10_000_000 + i128::from(ns) / 100)
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "timestamp is outside the Windows FILETIME range",
                )
            })?;
    let creation = FILETIME {
        dwLowDateTime: (ft_100ns & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ft_100ns >> 32) as u32,
    };
    // SAFETY: `handle` is valid, `creation` is a live FILETIME, and a null
    // last-access/last-write pointer means "leave unchanged".
    let ok = unsafe { SetFileTime(handle, &creation, std::ptr::null(), std::ptr::null()) };
    // SAFETY: `handle` was opened above and is closed exactly once.
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Read a Windows file timestamp via `GetFileTime` (std exposes no
/// access/creation-time reader). `want_access` selects the last-access
/// time, otherwise the creation time. Returns signed Unix (seconds, ns), so
/// a pre-1970 timestamp stays negative.
pub(crate) fn file_time(path: &Path, want_access: bool) -> Option<(i64, u32)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileTime, OPEN_EXISTING,
    };
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the null
    // security-attributes and template pointers are the documented defaults.
    // `FILE_FLAG_BACKUP_SEMANTICS` allows opening directories.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut access = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut write = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: `handle` is valid and all three FILETIME out-parameters are
    // live locals.
    let ok = unsafe { GetFileTime(handle, &mut creation, &mut access, &mut write) };
    // SAFETY: `handle` was opened above and is closed exactly once.
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return None;
    }
    let ft = if want_access {
        ((access.dwHighDateTime as u64) << 32) | access.dwLowDateTime as u64
    } else {
        ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64
    };
    Some((
        i64::try_from(ft / 10_000_000).ok()? - 11_644_473_600,
        ((ft % 10_000_000) * 100) as u32,
    ))
}

/// Enumerate the NTFS alternate data streams of `path` on Windows:
/// `(stream_name_with_leading_colon, size)` pairs.
pub(crate) fn enumerate_streams(path: &Path) -> RarResult<Vec<(String, u64)>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, WIN32_FIND_STREAM_DATA,
    };
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut data = WIN32_FIND_STREAM_DATA {
        cStreamName: [0u16; 296],
        StreamSize: 0,
    };
    // SAFETY: `wide` is NUL-terminated, `data` is a live
    // WIN32_FIND_STREAM_DATA and the out-pointer type matches the documented
    // `FindStreamInfoStandard` layout.
    let handle = unsafe {
        FindFirstStreamW(
            wide.as_ptr(),
            FindStreamInfoStandard,
            &mut data as *mut _ as *mut core::ffi::c_void,
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Ok(Vec::new()); // no streams (or not NTFS)
    }
    let mut out = Vec::new();
    loop {
        let mut len = 0usize;
        while len < data.cStreamName.len() && data.cStreamName[len] != 0 {
            len += 1;
        }
        let name = String::from_utf16_lossy(&data.cStreamName[..len]);
        if !name.is_empty() {
            out.push((name, data.StreamSize as u64));
        }
        // SAFETY: `handle` came from FindFirstStreamW, `data` is live and
        // matches the structure the API writes.
        let ok = unsafe { FindNextStreamW(handle, &mut data as *mut _ as *mut core::ffi::c_void) };
        if ok == 0 {
            break;
        }
    }
    // SAFETY: `handle` came from FindFirstStreamW and is closed exactly once.
    unsafe { CloseHandle(handle) };
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{valid_stream_name, write_chunked};
    use crate::error::RarError;

    #[test]
    fn creation_time_round_trips_pre_epoch() {
        let path = std::env::temp_dir().join(format!(
            "rar-rs-ctime-{}-{:?}.tmp",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, b"x").unwrap();
        // 1960-01-01, before the Unix epoch but valid in FILETIME.
        let secs = -315_619_200i64;
        super::set_creation_time(&path, secs, 0).unwrap();
        assert_eq!(super::file_time(&path, false), Some((secs, 0)));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn stream_names_reject_path_separators_and_embedded_colons() {
        assert!(valid_stream_name(":Zone.Identifier"));
        assert!(valid_stream_name("Zone.Identifier"));
        assert!(!valid_stream_name(""));
        assert!(!valid_stream_name(":"));
        assert!(!valid_stream_name("..\\..\\evil"));
        assert!(!valid_stream_name(":..\\..\\evil"));
        assert!(!valid_stream_name(":a/b"));
        assert!(!valid_stream_name(":a:b"));
        assert!(!valid_stream_name(":a*b"));
    }

    #[test]
    fn chunked_write_resumes_partial_writes_and_caps_chunk_size() {
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        let mut got = Vec::new();
        let mut largest_chunk = 0usize;
        write_chunked(&data, 7, |chunk| {
            largest_chunk = largest_chunk.max(chunk.len());
            // Deliberately short writes force the resume-from-offset path.
            let n = chunk.len().min(3);
            got.extend_from_slice(&chunk[..n]);
            Ok(n)
        })
        .unwrap();
        assert_eq!(got, data);
        assert!(
            largest_chunk <= 7,
            "chunks must respect the cap: {largest_chunk}"
        );
    }

    #[test]
    fn chunked_write_rejects_zero_progress_and_io_failures() {
        let err = write_chunked(b"abc", 2, |_| Ok(0)).unwrap_err();
        assert!(
            matches!(&err, RarError::Io(e) if e.kind() == std::io::ErrorKind::WriteZero),
            "got {err}"
        );

        let err = write_chunked(b"abc", 2, |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "denied",
            ))
        })
        .unwrap_err();
        assert!(
            matches!(&err, RarError::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied),
            "got {err}"
        );
    }
}
