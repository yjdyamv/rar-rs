//! Owned payloads for public edits, deferred path inputs for staged writes.
use std::fs::File;
use std::path::{Path, PathBuf};

use crate::archive::RarArchive;
use crate::archive::edit::source::InputStamp;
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
    stamp: InputStamp,
}

impl IncomingFile {
    pub(crate) fn capture(path: &Path, level: u8) -> RarResult<Self> {
        Ok(Self {
            path: path.to_owned(),
            level,
            stamp: InputStamp::read(&File::open(path)?)?,
        })
    }

    fn check(&self, file: &File) -> RarResult<()> {
        if InputStamp::read(file)? != self.stamp {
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
