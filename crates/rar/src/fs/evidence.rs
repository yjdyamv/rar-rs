//! Evidence for destructive cleanup, not the bounded samples used by editors.
//! A directory entry and the object reached through a symlink are distinct.
#[cfg(unix)]
use std::fs::Metadata;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

/// Device and inode, or volume serial number and file index.
#[cfg(unix)]
pub fn handle_identity(file: &File) -> io::Result<(u64, u64)> {
    Ok(identity(&file.metadata()?))
}

#[cfg(unix)]
fn identity(meta: &Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

/// Device and inode, or volume serial number and file index.
#[cfg(windows)]
pub fn handle_identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // SAFETY: the file handle is borrowed and the output structure writable.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

/// Refuse destructive cleanup when file identity cannot be established.
#[cfg(not(any(windows, unix)))]
pub fn handle_identity(_: &File) -> io::Result<(u64, u64)> {
    Err(io::ErrorKind::Unsupported.into())
}

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    id: (u64, u64),
    kind: fs::FileType,
    // Creating staging files or removing children changes directory metadata.
    size_time: Option<(u64, SystemTime)>,
    link: Option<PathBuf>,
}

impl Entry {
    fn read(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        let (meta, id) = {
            let meta = path.symlink_metadata()?;
            let id = identity(&meta);
            (meta, id)
        };
        #[cfg(not(unix))]
        let (meta, id) = {
            let mut options = File::options();
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::{
                    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
                };
                options
                    .access_mode(0)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
            }
            #[cfg(not(windows))]
            options.read(true);
            let file = options.open(path)?;
            (file.metadata()?, handle_identity(&file)?)
        };
        #[cfg(windows)]
        let is_link = {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        };
        #[cfg(not(windows))]
        let is_link = meta.is_symlink();
        if !is_link && !meta.is_file() && !meta.is_dir() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(Self {
            id,
            kind: meta.file_type(),
            size_time: (!meta.is_dir())
                .then(|| meta.modified().map(|time| (meta.len(), time)))
                .transpose()?,
            link: is_link.then(|| fs::read_link(path)).transpose()?,
        })
    }
}

pub(crate) fn digest_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut digest = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(digest, "{byte:02x}").unwrap();
    }
    digest
}

/// Stable across rename. Bind recovery to the entry, not merely the bytes:
/// an independently created, byte-identical replacement is not ours either.
#[cfg(any(unix, windows))]
pub(crate) fn journal_stamp(path: &Path, directory: bool) -> io::Result<String> {
    let proof = FileProof::capture(path)?;
    let entry = &proof.entry;
    if entry.kind.is_dir() != directory || entry.link.is_some() {
        return Err(io::Error::other("unexpected transaction entry type"));
    }
    let mut hash = Sha256::new();
    hash.update(entry.id.0.to_le_bytes());
    hash.update(entry.id.1.to_le_bytes());
    if let Some((len, time)) = entry.size_time {
        let delta = time.duration_since(SystemTime::UNIX_EPOCH);
        hash.update(len.to_le_bytes());
        hash.update([u8::from(delta.is_err())]);
        hash.update(
            delta
                .unwrap_or_else(|e| e.duration())
                .as_nanos()
                .to_le_bytes(),
        );
        hash.update(proof.digest.expect("regular file"));
    }
    Ok(digest_hex(&hash.finalize()))
}

// These targets can publish, but cannot automatically replay an interrupted
// commit without a persistent, platform-provided object identity.
#[cfg(not(any(unix, windows)))]
pub(crate) fn journal_stamp(_: &Path, _: bool) -> io::Result<String> {
    Ok("unavailable".into())
}

#[derive(Default)]
pub(crate) struct HashSink(Sha256);

impl Write for HashSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl HashSink {
    /// Run verification once, collecting a plaintext digest only for a
    /// requested payload. Never publish a partial hash on a failed check.
    pub(crate) fn optional<E>(
        requested: bool,
        verify: impl FnOnce(&mut dyn Write) -> Result<u64, E>,
    ) -> Result<Option<[u8; 32]>, E> {
        if requested {
            let mut sink = Self::default();
            verify(&mut sink)?;
            Ok(Some(sink.finish()))
        } else {
            verify(&mut io::sink())?;
            Ok(None)
        }
    }

    #[cfg(feature = "parallel")]
    pub(crate) fn digest(bytes: &[u8]) -> [u8; 32] {
        Sha256::digest(bytes).into()
    }

    pub(crate) fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

/// Evidence from the handle used by extraction, not a later reopen of its
/// destination. The file may still have a temporary name at this point.
pub(crate) struct WriteReceipt {
    id: io::Result<(u64, u64)>,
    digest: [u8; 32],
}

impl WriteReceipt {
    pub(crate) fn record<E>(
        file: &mut File,
        produce: impl FnOnce(&mut dyn Write) -> Result<(), E>,
    ) -> Result<Self, E> {
        let mut writer = RecordingWriter {
            file,
            hash: Sha256::new(),
        };
        produce(&mut writer)?;
        Ok(Self {
            id: handle_identity(writer.file),
            digest: writer.hash.finalize().into(),
        })
    }

    /// Metadata is restored after installation. Observe it then, but never
    /// accept a different file or substitute its contents for what we wrote.
    pub(crate) fn installed(self, path: &Path) -> io::Result<FileProof> {
        let entry = Entry::read(path)?;
        if entry.id != self.id? || entry.link.is_some() || !entry.kind.is_file() {
            return Err(io::Error::other("extraction destination changed"));
        }
        Ok(FileProof {
            entry,
            digest: Some(self.digest),
        })
    }
}

struct RecordingWriter<'a> {
    file: &'a mut File,
    hash: Sha256,
}

impl Write for RecordingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file.write(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// A snapshot of one named entry. Regular files are hashed in full.
#[derive(Debug, PartialEq, Eq)]
pub struct FileProof {
    entry: Entry,
    digest: Option<[u8; 32]>,
}

impl FileProof {
    /// Never open a symlink target implicitly or consume a non-regular file.
    pub fn capture(path: &Path) -> io::Result<Self> {
        let entry = Entry::read(path)?;
        let mut proof = Self {
            entry,
            digest: None,
        };
        if proof.entry.kind.is_file() && proof.entry.link.is_none() {
            let mut options = File::options();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.custom_flags(
                    windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
                );
            }
            let file = options.open(path)?;
            let mut sink = HashSink::default();
            let len = proof.entry.size_time.expect("regular file").0;
            if handle_identity(&file)? != proof.entry.id
                || !file.metadata()?.is_file()
                || io::copy(&mut file.take(len.saturating_add(1)), &mut sink)? != len
            {
                return Err(io::Error::other("file changed during capture"));
            }
            proof.digest = Some(sink.finish());
        }
        proof.check_entry(path)?;
        Ok(proof)
    }

    /// Check the directory entry, including link text, without reading data.
    pub fn check_entry(&self, path: &Path) -> io::Result<()> {
        if Entry::read(path)? != self.entry {
            return Err(io::Error::other("directory entry changed"));
        }
        Ok(())
    }

    /// Recheck both the name binding and every payload byte.
    pub fn verify(&self, path: &Path) -> io::Result<()> {
        if *self != Self::capture(path)? {
            return Err(io::Error::other("file changed"));
        }
        Ok(())
    }

    /// SHA-256 of ordinary file contents, never a symlink target.
    pub fn digest(&self) -> Option<[u8; 32]> {
        self.digest
    }

    /// Literal link destination, including dangling links.
    pub fn link(&self) -> Option<&Path> {
        self.entry.link.as_deref()
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    #[test]
    fn replacement_with_identical_bytes_and_times_is_not_the_original_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        fs::write(&path, b"data").unwrap();
        let proof = FileProof::capture(&path).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        fs::rename(&path, dir.path().join("original")).unwrap();
        fs::write(&path, b"data").unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);
        assert!(proof.verify(&path).is_err());
    }

    #[test]
    fn receipt_uses_the_written_bytes_not_a_later_read_of_the_destination() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output");
        let mut file = File::create(&path).unwrap();
        let receipt = WriteReceipt::record(&mut file, |out| out.write_all(b"written")).unwrap();
        drop(file);
        fs::write(&path, b"changed").unwrap();
        let proof = receipt.installed(&path).unwrap();
        assert!(proof.verify(&path).is_err());
    }
}
