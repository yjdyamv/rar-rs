//! Member destination handling: streams, timestamps, redirects and the
//! safe-path policy.

use std::fs;
use std::path::{Path, PathBuf};

use crate::engine::ReadEngine;
use crate::error::{RarError, RarResult};
use crate::format::dispatch::entry_view::{
    REDIR_FILE_COPY, REDIR_HARDLINK, REDIR_UNIX_SYMLINK, REDIR_WINDOWS_JUNCTION,
    REDIR_WINDOWS_SYMLINK, RedirectSpec,
};
use crate::fs::safe_path::sanitize_archive_path_corrected;
#[cfg(any(unix, windows))]
use crate::fs::safe_path::{RedirectTree, resolve_redirect_target};
#[cfg(windows)]
use crate::fs::windows;

/// Restore a stored Unix mode (`chmod`), mirroring official UnRAR's rule.
///
/// UnRAR strips the set-user-ID and set-group-ID bits of *files* when the
/// extracting process is not root (`if (geteuid()!=0) FileAttr &=
/// ~(S_ISUID|S_ISGID);` in its `extract.cpp`), and keeps them when it is.
/// Those two bits are the only mode bits that change the identity a later
/// execution runs as, so an untrusted archive must not be able to install a
/// setuid executable as a side effect of extraction; a privileged extractor
/// asked for the stored mode and gets it.
///
/// Directories keep their stored mode, like UnRAR (its directory path calls
/// `SetFileAttr` without the `geteuid` test): the set-group-ID bit there only
/// selects the group of entries created inside, which confers no privilege
/// and is a commonly stored mode for shared directories. The sticky bit is
/// preserved everywhere, and the file-type bits are ignored by `chmod`.
///
/// Best-effort like the timestamp restoration: a filesystem that cannot
/// represent the mode must not fail an otherwise complete extraction.
#[cfg(unix)]
fn apply_unix_mode(dest_path: &Path, mode: u32, is_directory: bool) {
    use std::os::unix::fs::PermissionsExt;
    /// `S_ISUID | S_ISGID`.
    const SET_ID_BITS: u32 = 0o6000;
    let mode = if is_directory || extractor_is_privileged() {
        mode
    } else {
        mode & !SET_ID_BITS
    };
    let _ = fs::set_permissions(dest_path, fs::Permissions::from_mode(mode));
}

/// Whether the extracting process runs with effective uid 0. The same
/// `geteuid() != 0` test UnRAR uses before it strips stored set-ID bits.
#[cfg(unix)]
fn extractor_is_privileged() -> bool {
    // SAFETY: `geteuid` takes no arguments, has no side effects and cannot
    // fail; it only reads the process's effective uid.
    unsafe { libc::geteuid() == 0 }
}

/// Apply the attributes WinRAR restores on Windows: the stored DOS bits
/// for Windows-host members, the archive bit for other hosts (whose
/// attribute field holds a Unix mode), plus the directory bit. Failures
/// are deliberately ignored, like the timestamp restoration.
#[cfg(windows)]
fn apply_windows_attributes(hdr: &crate::model::FileHeader, dest_path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY,
        FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW,
    };

    const STORED_DOS_ATTRIBUTES: u64 = (FILE_ATTRIBUTE_READONLY
        | FILE_ATTRIBUTE_HIDDEN
        | FILE_ATTRIBUTE_SYSTEM
        | FILE_ATTRIBUTE_ARCHIVE
        | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED) as u64;
    let mut attrs = match hdr.host_attributes() {
        crate::model::HostAttributes::Dos => (hdr.attributes & STORED_DOS_ATTRIBUTES) as u32,
        crate::model::HostAttributes::UnixMode(_) | crate::model::HostAttributes::Other => {
            if hdr.is_directory {
                FILE_ATTRIBUTE_DIRECTORY
            } else {
                FILE_ATTRIBUTE_ARCHIVE
            }
        }
    };
    if hdr.is_directory {
        attrs |= FILE_ATTRIBUTE_DIRECTORY;
    }
    if attrs == 0 {
        // `SetFileAttributesW` rejects a zero mask; `FILE_ATTRIBUTE_NORMAL`
        // is the documented way to say "no special attributes".
        attrs = FILE_ATTRIBUTE_NORMAL;
    }
    let wide: Vec<u16> = dest_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let _ = unsafe { SetFileAttributesW(wide.as_ptr(), attrs) };
}

/// Keep only the security zone from a Mark of the Web stream: the
/// `[ZoneTransfer]` section header and its `ZoneId=` line (WinRAR's `-om`
/// without the `1` modifier omits the potentially sensitive `ReferrerUrl`
/// and `HostUrl` fields).
#[cfg(windows)]
fn filter_motw_zone(stream: &[u8]) -> Option<Vec<u8>> {
    let text = String::from_utf8_lossy(stream);
    let mut out = String::new();
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("[ZoneTransfer]") {
            out.push_str("[ZoneTransfer]\r\n");
            in_section = true;
        } else if in_section && trimmed.to_ascii_lowercase().starts_with("zoneid=") {
            out.push_str(trimmed);
            out.push_str("\r\n");
        }
    }
    (!out.is_empty()).then(|| out.into_bytes())
}

/// Write the "STM" stream records attached to member `idx` onto the
/// extracted file (`file:name`); Windows only.
pub(crate) fn extract_member_streams(
    cx: &mut dyn ReadEngine,
    idx: usize,
    dest_path: &Path,
    spec: &crate::options::DecodeSpec,
) -> RarResult<()> {
    #[cfg(windows)]
    {
        for (name, data) in crate::format::rar5::read::decode::read_member_streams(cx, idx, spec)? {
            windows::write_stream(dest_path, &name, &data)?;
        }
    }
    #[cfg(not(windows))]
    {
        // The STM path is Windows-only; keep every parameter consumed so the
        // Linux/wasm `-D warnings` builds stay clean.
        let _ = (cx, idx, dest_path, spec);
    }
    Ok(())
}

/// Copy the archive file's Mark of the Web (its `Zone.Identifier`
/// stream) onto an extracted file (WinRAR's `-om`); Windows only.
pub(crate) fn propagate_member_mark_of_the_web(
    cx: &dyn ReadEngine,
    dest_path: &Path,
    plan: &crate::options::ExtractPlan,
) {
    #[cfg(windows)]
    {
        let Some(options) = plan.mark_web.as_ref() else {
            return;
        };
        if let Some(extensions) = &options.extensions {
            let ext = dest_path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.to_ascii_lowercase());
            let matches = ext.is_some_and(|ext| extensions.iter().any(|wanted| wanted == &ext));
            if !matches {
                return;
            }
        }
        let Some(stream) = windows::read_stream(cx.path(), ":Zone.Identifier") else {
            return;
        };
        let data = if options.all_fields {
            stream
        } else {
            match filter_motw_zone(&stream) {
                Some(data) => data,
                None => return,
            }
        };
        let _ = windows::write_stream(dest_path, ":Zone.Identifier", &data);
    }
    #[cfg(not(windows))]
    {
        // MOTW is a Windows concept; keep all parameters consumed.
        let _ = (cx, dest_path, plan);
    }
}

/// Restore a member's stored timestamps on the extracted file: the
/// modification time always (when the header carries one), plus access
/// time when requested via [`crate::ExtractOptions`]. The creation time is set
/// through `SetFileTime` on Windows (std has no creation-time setter)
/// and is a no-op on Unix, where the change time cannot be set
/// (matching WinRAR's behavior).
pub(crate) fn apply_member_times(
    hdr: &crate::model::FileHeader,
    dest_path: &Path,
    plan: &crate::options::ExtractPlan,
) {
    let mut times = std::fs::FileTimes::new();
    let mut any = false;
    // The shared entry-time helpers normalize legacy local civil seconds;
    // RAR5 regular members default to the Unix epoch when no time record
    // exists (like WinRAR); link redirects without one stay untouched.
    if plan.set_mtime
        && crate::format::dispatch::entry_view::file_header_has_mtime(hdr)
        && let Some(mtime) = crate::format::dispatch::entry_view::file_header_modified_time(hdr)
    {
        times = times.set_modified(mtime);
        any = true;
    }
    if plan.set_access_time
        && let Some(accessed) = crate::format::dispatch::entry_view::file_header_accessed_time(hdr)
    {
        times = times.set_accessed(accessed);
        any = true;
    }
    if any {
        let _ = std::fs::File::options()
            .write(true)
            .open(dest_path)
            .and_then(|f| f.set_times(times));
    }
    #[cfg(windows)]
    if plan.set_creation_time
        && let Some(created) = crate::format::dispatch::entry_view::file_header_created_time(hdr)
        && let Some((secs, ns)) = crate::civil_time::system_time_to_unix_signed(created)
    {
        let _ = windows::set_creation_time(dest_path, secs, ns);
    }
}

/// Restore a member's stored attributes on the extracted path: the
/// Unix permission bits (`chmod`, with UnRAR's set-ID rule for
/// non-root extractors — see `apply_unix_mode`) for Unix-host members,
/// the DOS attributes (`SetFileAttributesW`) for Windows-host members.
///
/// Applied after the member's data (and its NTFS streams) are in place,
/// so a read-only attribute cannot block the writes that follow. The
/// application is best-effort like [`apply_member_times`]: a
/// filesystem that cannot represent the attributes must not fail an
/// otherwise complete extraction.
pub(crate) fn apply_member_attributes(
    hdr: &crate::model::FileHeader,
    dest_path: &Path,
    plan: &crate::options::ExtractPlan,
) {
    // `-ai`: leave the filesystem's own defaults instead of restoring the
    // archived attributes. The data and timestamps are unaffected.
    if plan.ignore_attributes {
        return;
    }
    #[cfg(unix)]
    if let crate::model::HostAttributes::UnixMode(mode) = hdr.host_attributes() {
        apply_unix_mode(dest_path, mode, hdr.is_directory);
    }
    #[cfg(windows)]
    apply_windows_attributes(hdr, dest_path);
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (hdr, dest_path);
    }
}

/// Create `link` as a real NTFS junction (reparse tag
/// `IO_REPARSE_TAG_MOUNT_POINT`) to `target`, which must be an absolute
/// Windows path (a drive path, a `\\server\share` UNC path, or one already
/// carrying the `\??\` NT prefix).
///
/// A junction is what WinRAR/UnRAR write for a stored redirect of type 3,
/// and unlike a directory *symlink* it needs no
/// `SeCreateSymbolicLinkPrivilege`, so an unprivileged extraction succeeds.
/// The buffer layout follows UnRAR's `win32lnk.cpp` (`ReparseDataLength` = 4
/// lengths + both NUL-terminated names, the substitute name recorded without
/// its NUL and the print name starting past it).
///
/// Any failure (a relative target, an over-long path, a filesystem that
/// refuses reparse points) returns an error and leaves nothing behind, so
/// the caller can fall back to a directory symlink instead of losing the
/// member.
#[cfg(windows)]
fn create_windows_junction(link: &Path, target: &str) -> std::io::Result<()> {
    /// `MAXIMUM_REPARSE_DATA_BUFFER_SIZE`: the documented ceiling for
    /// `FSCTL_SET_REPARSE_POINT` input.
    const MAX_BUFFER: usize = 16 * 1024;
    /// `IO_REPARSE_TAG_MOUNT_POINT` (from `winnt.h`; the enabled
    /// `windows-sys` features do not carry it, and
    /// `crates/rar-cli/src/bin/rar/links.rs` defines the same value).
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

    // A junction's substitute name must be an NT path. `read_link` returns
    // the stored body verbatim, which is the `\??\`-prefixed spelling the
    // writer captured (or a plain `C:\...` / `\\server\share` when the
    // archive came from elsewhere); normalize the three accepted shapes and
    // reject anything relative, which has no meaning as a mount point.
    let (substitute, print) = if let Some(rest) = target.strip_prefix(r"\??\") {
        let print = match rest.strip_prefix("UNC\\") {
            Some(unc) => format!(r"\\{unc}"),
            None => rest.to_string(),
        };
        (target.to_string(), print)
    } else if let Some(unc) = target.strip_prefix(r"\\") {
        // `\\server\share` -> `\??\UNC\server\share`.
        (format!(r"\??\UNC\{unc}"), target.to_string())
    } else if target.len() >= 3
        && target.as_bytes()[1] == b':'
        && matches!(target.as_bytes()[2], b'\\' | b'/')
    {
        (format!(r"\??\{target}"), target.to_string())
    } else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "junction target is not an absolute Windows path",
        ));
    };

    let substitute: Vec<u16> = substitute.encode_utf16().collect();
    let print: Vec<u16> = print.encode_utf16().collect();
    let substitute_bytes = (substitute.len() + 1) * 2; // NUL-terminated
    let print_bytes = (print.len() + 1) * 2;
    let data_length = 8 + substitute_bytes + print_bytes;
    let total = 8 + data_length;
    if total > MAX_BUFFER || data_length > u16::MAX as usize {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "junction target is too long for a reparse point",
        ));
    }

    // Little-endian throughout: every Windows target is little-endian.
    let mut buffer = Vec::with_capacity(total);
    buffer.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buffer.extend_from_slice(&(data_length as u16).to_le_bytes());
    buffer.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    buffer.extend_from_slice(&0u16.to_le_bytes()); // SubstituteNameOffset
    buffer.extend_from_slice(&((substitute.len() * 2) as u16).to_le_bytes());
    buffer.extend_from_slice(&(substitute_bytes as u16).to_le_bytes()); // PrintNameOffset
    buffer.extend_from_slice(&((print.len() * 2) as u16).to_le_bytes());
    for unit in substitute.iter().chain(std::iter::once(&0)) {
        buffer.extend_from_slice(&unit.to_le_bytes());
    }
    for unit in print.iter().chain(std::iter::once(&0)) {
        buffer.extend_from_slice(&unit.to_le_bytes());
    }
    debug_assert_eq!(buffer.len(), total);

    // A mount point is set on an existing, empty directory.
    fs::create_dir(link)?;
    if let Err(error) = set_reparse_point(link, &buffer) {
        let _ = fs::remove_dir(link);
        return Err(error);
    }
    Ok(())
}

/// Apply a prepared reparse buffer to the directory `path` via
/// `FSCTL_SET_REPARSE_POINT`.
#[cfg(windows)]
fn set_reparse_point(path: &Path, buffer: &[u8]) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    /// `FSCTL_SET_REPARSE_POINT` (`winioctl.h`).
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the access,
    // share and flag values are the documented combination for opening a
    // directory reparse point without following it.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0x8000_0000 | 0x4000_0000, // GENERIC_READ | GENERIC_WRITE
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }

    let mut returned = 0u32;
    // SAFETY: `handle` is a live handle from `CreateFileW`; `buffer` is a
    // live slice and its exact length is passed; the output buffer is null
    // with length 0, which is what `FSCTL_SET_REPARSE_POINT` requires.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            buffer.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    let error = if ok == 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    // SAFETY: `handle` came from `CreateFileW` and is closed exactly once
    // here, on every path.
    unsafe { CloseHandle(handle) };
    match error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Materialize a RAR5 file redirection (symlink, hardlink or file
/// copy) at `dest_path`.
///
/// Returns `Ok(None)` when the link's target is refused by the safe-path
/// policy (a target that escapes the extraction root). The caller skips the
/// member and keeps going, like WinRAR's "Skipping the potentially unsafe
/// ... link"; only the link is refused, never the whole run. The check runs
/// before the existing destination is touched, so a refused link leaves an
/// earlier file in place.
pub(crate) fn extract_redirection(
    dest_dir: &Path,
    dest_path: &Path,
    redir: &RedirectSpec,
    plan: &crate::options::ExtractPlan,
) -> RarResult<Option<PathBuf>> {
    // A link body is an attacker-controlled string, so it goes through the
    // safe-path policy just like member names do: a link whose target
    // escapes the destination would let a later member (or any other
    // consumer of the tree) write through it. `safe_paths = false` (or
    // `-ola`) opts out, which is the documented "trusted archive" escape
    // hatch. The policy is applied *before* the destination is touched, so
    // refusing a link cannot delete the file that was already there.
    // Hardlink / file-copy targets name archive members (already sanitized
    // by `safe_dest_path` below), so only the symlink types are checked here.
    #[cfg(any(unix, windows))]
    let is_symlink_target = matches!(
        redir.redir_type,
        REDIR_UNIX_SYMLINK | REDIR_WINDOWS_SYMLINK | REDIR_WINDOWS_JUNCTION
    );
    #[cfg(windows)]
    let resolved_target = if is_symlink_target {
        match resolved_link_target(dest_dir, dest_path, &redir.target, plan) {
            Ok(resolved) => resolved,
            Err(RarError::Security(_)) => return Ok(None),
            Err(other) => return Err(other),
        }
    } else {
        None
    };
    #[cfg(unix)]
    {
        if is_symlink_target {
            match check_link_target(dest_dir, dest_path, &redir.target, plan) {
                Ok(()) => {}
                Err(RarError::Security(_)) => return Ok(None),
                Err(other) => return Err(other),
            }
        }
    }
    // Re-extraction replaces an existing destination (the caller already
    // resolved the overwrite policy — a skip, freshen or auto-rename never
    // reaches this call). Creating a link does not overwrite an existing
    // entry the way the atomic replace used for regular members does, so
    // drop it first. A directory in the way is refused rather than deleted.
    match fs::symlink_metadata(dest_path) {
        Ok(meta) if meta.is_dir() => {
            return Err(RarError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "{}: refusing to replace a directory with a link member",
                    dest_path.display()
                ),
            )));
        }
        Ok(_) => fs::remove_file(dest_path)?,
        Err(_) => {}
    }
    match redir.redir_type {
        REDIR_UNIX_SYMLINK | REDIR_WINDOWS_SYMLINK | REDIR_WINDOWS_JUNCTION => {
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)?;
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&redir.target, dest_path)?;
            }
            #[cfg(windows)]
            {
                // Windows must know whether the link points at a
                // directory before it is created; a junction always does.
                let is_dir = redir.redir_type == REDIR_WINDOWS_JUNCTION
                    || resolved_target.as_deref().is_some_and(Path::is_dir);
                if redir.redir_type == REDIR_WINDOWS_JUNCTION {
                    // Recreate a stored junction as a real NTFS mount
                    // point, like WinRAR/UnRAR: it needs no
                    // SeCreateSymbolicLinkPrivilege, so an unprivileged
                    // extraction succeeds. Fall back to a directory
                    // symlink when the target is not an absolute
                    // Windows path (or the buffer is refused), so the
                    // member is still extracted.
                    if create_windows_junction(dest_path, &redir.target).is_err() {
                        std::os::windows::fs::symlink_dir(&redir.target, dest_path)?;
                    }
                } else if is_dir {
                    std::os::windows::fs::symlink_dir(&redir.target, dest_path)?;
                } else {
                    std::os::windows::fs::symlink_file(&redir.target, dest_path)?;
                }
            }
            #[cfg(not(any(unix, windows)))]
            {
                return Err(RarError::unsupported(
                    "symbolic links are not supported on this platform",
                ));
            }
        }
        REDIR_HARDLINK | REDIR_FILE_COPY => {
            // The target names an archive member, so it lives in the same
            // namespace the other members were extracted to: apply the same
            // `-ap<prefix>` strip the member paths went through.
            let target_name = plan
                .strip_path_prefix
                .as_deref()
                .map(crate::format::dispatch::read::members::strip_prefix_shape)
                .and_then(|prefix| {
                    (!prefix.is_empty()).then(|| {
                        redir
                            .target
                            .replace('\\', "/")
                            .strip_prefix(&format!("{prefix}/"))
                            .map(str::to_string)
                            .unwrap_or_else(|| redir.target.replace('\\', "/"))
                    })
                })
                .unwrap_or_else(|| redir.target.clone());
            let target_path = safe_dest_path_with(
                dest_dir,
                &target_name,
                plan.safe_paths,
                plan.allow_incompatible_names,
            )?;
            // The target of a hard link or file copy is a stored path, and
            // the member at that path may itself be a link. A hard link
            // shares the inode of whatever is there, so a hard link to a
            // symlink *is* that symlink at a shallower location: its relative
            // target now resolves from the new folder and may leave the root.
            // A file copy follows the source link instead, so its target is
            // resolved from the folder that holds the source.
            #[cfg(any(unix, windows))]
            if plan.safe_paths && !plan.allow_unsafe_links {
                // A hard link keeps the stored target text of the symlink it
                // links to, but that text is now read from the hard link's
                // own folder; a file copy follows the source link and reads
                // its target from the source's folder.
                let link_dir = if redir.redir_type == REDIR_HARDLINK {
                    link_dir_of(dest_dir, dest_path)
                } else {
                    link_dir_of(dest_dir, &target_path)
                };
                match read_link_text(&target_path) {
                    Ok(Some(target_text)) => {
                        match resolve_redirect_target(
                            &DestinationTree::new(dest_dir),
                            &link_dir,
                            &target_text,
                        ) {
                            Ok(_) => {}
                            Err(RarError::Security(_)) => return Ok(None),
                            Err(other) => return Err(other),
                        }
                    }
                    Ok(None) => {}
                    Err(RarError::Security(_)) => return Ok(None),
                    Err(other) => return Err(other),
                }
            }
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)?;
            }
            if redir.redir_type == REDIR_HARDLINK {
                fs::hard_link(&target_path, dest_path)?;
            } else {
                fs::copy(&target_path, dest_path)?;
            }
        }
        _ => {
            // Unknown redirection type: fall back to an empty regular
            // file so the archive remains extractable.
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(dest_path, [])?;
        }
    }
    Ok(Some(dest_path.to_path_buf()))
}

/// The destination tree as seen by [`resolve_redirect_target`].
///
/// Only the parts a redirect check needs are exposed: the stored target of a
/// link, and whether a name is a stable real directory. A missing path is not
/// a link and not stable, which is exactly how the check must treat a name a
/// later member could still create.
#[cfg(any(unix, windows))]
struct DestinationTree<'a> {
    root: &'a Path,
}

#[cfg(any(unix, windows))]
impl<'a> DestinationTree<'a> {
    fn new(root: &'a Path) -> Self {
        Self { root }
    }

    fn disk_path(&self, parts: &[String]) -> PathBuf {
        let mut path = self.root.to_path_buf();
        for part in parts {
            path.push(part);
        }
        path
    }
}

#[cfg(any(unix, windows))]
impl RedirectTree for DestinationTree<'_> {
    fn read_link(&self, path: &[String]) -> RarResult<Option<String>> {
        read_link_text(&self.disk_path(path))
    }

    fn is_stable_directory(&self, path: &[String]) -> bool {
        let path = self.disk_path(path);
        fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir() && !is_directory_link(&path))
    }
}

/// The stored target of the link at `path`, as Unicode text with `/`
/// separators. `None` when nothing is there or the entry is not a link.
///
/// A link whose target cannot be represented as text is refused rather than
/// ignored: the containment check cannot reason about bytes it cannot read.
#[cfg(any(unix, windows))]
fn read_link_text(path: &Path) -> RarResult<Option<String>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(RarError::Io(error)),
    };
    #[cfg(unix)]
    let is_link = meta.file_type().is_symlink();
    #[cfg(windows)]
    let is_link = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    if !is_link {
        return Ok(None);
    }
    let target = fs::read_link(path).map_err(RarError::Io)?;
    let Some(target) = target.to_str() else {
        return Err(RarError::security(format!(
            "link {} does not have a UTF-8 target",
            path.display()
        )));
    };
    Ok(Some(target.replace('\\', "/")))
}

/// Reject a link target that escapes the extraction root (safe-path
/// policy). Targets are resolved through links that are already in the
/// output tree, so a link added earlier in the run cannot re-root a later
/// relative target.
#[cfg(unix)]
fn check_link_target(
    dest_dir: &Path,
    dest_path: &Path,
    target: &str,
    plan: &crate::options::ExtractPlan,
) -> RarResult<()> {
    if plan.safe_paths && !plan.allow_unsafe_links {
        resolve_redirect_target(
            &DestinationTree::new(dest_dir),
            &link_dir_of(dest_dir, dest_path),
            target,
        )?;
    }
    Ok(())
}

/// `check_link_target` plus the on-disk path the target names
/// under the extraction root. `None` when the safe-path policy is off,
/// in which case the target is deliberately unconstrained.
#[cfg(windows)]
fn resolved_link_target(
    dest_dir: &Path,
    dest_path: &Path,
    target: &str,
    plan: &crate::options::ExtractPlan,
) -> RarResult<Option<PathBuf>> {
    if !plan.safe_paths || plan.allow_unsafe_links {
        return Ok(None);
    }
    let mut resolved = dest_dir.to_path_buf();
    let tree = DestinationTree::new(dest_dir);
    for part in resolve_redirect_target(&tree, &link_dir_of(dest_dir, dest_path), target)? {
        resolved.push(part);
    }
    Ok(Some(resolved))
}

/// Compute a destination path with an explicit safe-path policy.
pub(crate) fn safe_dest_path_with(
    dest_dir: &Path,
    name: &str,
    safe_paths: bool,
    allow_incompatible_names: bool,
) -> RarResult<PathBuf> {
    safe_dest_path_with_correction(dest_dir, name, safe_paths, allow_incompatible_names)
        .map(|(path, _)| path)
}

/// [`safe_dest_path_with`], also reporting whether a reserved device name was
/// corrected (WinRAR's "attempting to correct the invalid ... name" warning).
pub(crate) fn safe_dest_path_with_correction(
    dest_dir: &Path,
    name: &str,
    safe_paths: bool,
    allow_incompatible_names: bool,
) -> RarResult<(PathBuf, bool)> {
    let (sanitized, corrected) = if safe_paths {
        sanitize_archive_path_corrected(name, allow_incompatible_names)?
    } else {
        (name.replace('\\', "/"), false)
    };
    let dest_path = dest_dir.join(&sanitized);
    if safe_paths && let Some(parent) = dest_path.parent() {
        // Containment is checked *before* the member's parent directory
        // is created: a rejected name then leaves nothing behind, and the
        // check cannot be satisfied by a directory we just created. The
        // parent usually does not exist yet, so its nearest existing
        // ancestor is canonicalized (resolving any symlink on the way)
        // and the remaining plain components are appended verbatim.
        // Both the destination directory and its canonical form are part of
        // creating the member: a destination that denies writes must surface
        // as `cannot create <member>` (exit 9), the way official names it,
        // not as a raw I/O error (exit 6).
        fs::create_dir_all(dest_dir)
            .map_err(|error| RarError::create(&dest_path, error.to_string()))?;
        // WinRAR replaces a link standing in for the member's parent
        // directory instead of writing through it (and instead of refusing
        // when it points outside), so do that before the containment check
        // below canonicalizes the parent.
        replace_linked_ancestors(dest_dir, parent);
        let canon_dest = dest_dir
            .canonicalize()
            .map_err(|error| RarError::create(&dest_path, error.to_string()))?;
        let canon_parent = canonicalize_with_tail(parent, dest_dir);
        if !canon_parent.starts_with(&canon_dest) {
            return Err(RarError::security(format!(
                "entry {name:?} resolves outside the destination directory"
            )));
        }
    }
    Ok((dest_path, corrected))
}

/// Whether `path` is a link that stands for a directory (a Windows junction,
/// a mount point or a directory symlink, a Unix directory symlink).
pub(crate) fn is_directory_link(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        let attributes = meta.file_attributes();
        // A directory symlink or junction carries both bits, and `is_dir()`
        // reads false for them because the reparse point wins. `read_link`
        // rules out directory-shaped reparse points that are not links (the
        // ones a cloud client leaves behind), which must not be deleted.
        attributes & FILE_ATTRIBUTE_DIRECTORY != 0
            && attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            && fs::read_link(path).is_ok()
    }
    #[cfg(not(windows))]
    {
        fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
    }
}

/// Remove a directory link without touching what it points at: `remove_dir`
/// drops a junction or a directory symlink on Windows, `remove_file` drops a
/// symlink on Unix.
pub(crate) fn remove_directory_link(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        fs::remove_dir(path)
    }
    #[cfg(not(windows))]
    {
        fs::remove_file(path)
    }
}

/// Drop the links an entry's parent chain runs through.
///
/// WinRAR never writes a member's bytes through a link: when a junction or
/// symlink stands where the member's parent directory has to be, it removes
/// the link, creates a real directory and extracts there — so `sub/c.txt`
/// lands inside the destination even if `sub` was a junction somewhere else.
/// Doing the same keeps the containment check below meaningful (it would
/// otherwise reject the escaping link, which official does not) and stops a
/// link inside the destination from redirecting the bytes.
///
/// Only components strictly inside `dest_dir` are considered, and only the
/// link itself is removed; the directory it points at is left alone.
fn replace_linked_ancestors(dest_dir: &Path, parent: &Path) {
    let Ok(relative) = parent.strip_prefix(dest_dir) else {
        return;
    };
    let mut current = dest_dir.to_path_buf();
    for component in relative.components() {
        current.push(component);
        if !is_directory_link(&current) {
            continue;
        }
        if remove_directory_link(&current).is_ok() {
            let _ = fs::create_dir(&current);
        }
    }
}

/// The archive-relative, slash-separated directory that holds a link
/// member — the base a redirect target resolves against.
#[cfg(any(unix, windows))]
fn link_dir_of(dest_dir: &Path, dest_path: &Path) -> String {
    dest_path
        .parent()
        .and_then(|parent| parent.strip_prefix(dest_dir).ok())
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

/// Canonicalize `path` even when its last components do not exist yet:
/// the nearest existing ancestor is canonicalized — so a symlink placed
/// by an earlier member is resolved — and the remaining components are
/// appended verbatim, since they are already known to be plain names.
///
/// `root` stops the upward walk; when it is reached without finding an
/// existing ancestor the unresolved path is returned, which then fails
/// the containment check instead of being trusted.
fn canonicalize_with_tail(path: &Path, root: &Path) -> PathBuf {
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cursor = path;
    let mut resolved = loop {
        if let Ok(canonical) = cursor.canonicalize() {
            break canonical;
        }
        match (cursor.file_name(), cursor.parent()) {
            (Some(component), Some(parent)) if cursor != root => {
                tail.push(component);
                cursor = parent;
            }
            _ => return path.to_path_buf(),
        }
    };
    for component in tail.iter().rev() {
        resolved.push(component);
    }
    resolved
}
