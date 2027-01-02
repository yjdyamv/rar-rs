//! Owned payloads for public edits, deferred path inputs for staged writes.
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::archive::RarArchive;
use crate::error::{RarError, RarResult};

pub(crate) enum Replacement {
    Bytes {
        data: Vec<u8>,
        mtime: u32,
        mtime_ns: u64,
    },
    File(IncomingFile),
}

impl Replacement {
    pub(super) fn len(&self) -> u64 {
        match self {
            Self::Bytes { data, .. } => data.len() as u64,
            Self::File(file) => file.stamp.len,
        }
    }
}

/// A stamp, not a handle per member. The separate cleanup proof still
/// compares the actual archived content before authorizing deletion.
pub(crate) struct IncomingFile {
    path: PathBuf,
    level: u8,
    stamp: Stamp,
}

#[derive(PartialEq, Eq)]
struct Stamp {
    #[cfg(any(unix, windows))]
    id: (u64, u64),
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl Stamp {
    fn read(file: &File) -> RarResult<Self> {
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(RarError::invalid_option(
                "replacement must be a regular file",
            ));
        }
        Ok(Self {
            #[cfg(any(unix, windows))]
            id: crate::fs::evidence::handle_identity(file)?,
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            changed: {
                use std::os::unix::fs::MetadataExt;
                (meta.ctime(), meta.ctime_nsec())
            },
        })
    }
}

impl IncomingFile {
    pub(crate) fn capture(path: &Path, level: u8) -> RarResult<Self> {
        Ok(Self {
            path: path.to_owned(),
            level,
            stamp: Stamp::read(&File::open(path)?)?,
        })
    }

    fn check(&self, file: &File) -> RarResult<()> {
        if Stamp::read(file)? != self.stamp {
            return Err(RarError::invalid_state(
                "replacement file changed during rewrite",
            ));
        }
        Ok(())
    }

    pub(super) fn emit(&self, archive: &mut RarArchive, name: &str) -> RarResult<()> {
        let mut file = File::open(&self.path)?;
        self.check(&file)?;
        // No neighboring copied block can depend on this encoder window.
        // The repack decoder still advances through the old solid chain.
        crate::format::dispatch::write::reset_solid_chain(archive);
        crate::format::rar5::write::add::add_open_file(
            archive,
            &mut file,
            &self.path,
            Some(name),
            self.level,
        )?;
        crate::format::dispatch::write::reset_solid_chain(archive);
        self.check(&file)?;
        self.check(&File::open(&self.path)?)
    }
}
