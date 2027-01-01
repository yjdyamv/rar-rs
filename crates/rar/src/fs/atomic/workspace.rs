//! A private workspace is visible during encoding, before the publication
//! journal can list its files. Register its identity before the first copy so
//! another CLI walk can skip it without guessing from a `.tmp` suffix.

use super::primitives::{create_dir_temp, sync_parent_dir};
use crate::error::RarResult;
use crate::fs::evidence::journal_stamp;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::{fs, io};

const REGISTRATION: &str = ".rar-rs.stage";

const PREFIX: &str = "rar-rs stage v1 ";

fn invalid_stage() -> io::Error {
    io::Error::other("invalid or changed staging registration")
}

/// Inodes can be reused as soon as publication removes the directory. A
/// delayed Drop must not mistake a new writer at the same path for its own.
pub(super) fn registration(dir: &Path) -> io::Result<String> {
    let path = dir.join(REGISTRATION);
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() >= 128 {
        return Err(invalid_stage());
    }
    let marker = fs::read_to_string(path)?;
    let id = marker
        .strip_prefix(PREFIX)
        .and_then(|s| s.strip_suffix('\n'))
        .ok_or_else(invalid_stage)?;
    let (stamp, nonce) = id.split_once('.').ok_or_else(invalid_stage)?;
    if nonce.len() != 32
        || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
        || stamp != journal_stamp(dir, true)?
    {
        return Err(invalid_stage());
    }
    Ok(id.to_owned())
}

/// A registration only excludes this directory from input discovery. It is
/// never authority to erase a tree left behind by another process.
pub fn is_private_stage(dir: &Path) -> bool {
    registration(dir).is_ok()
}

pub(crate) struct PrivateDirectory {
    path: PathBuf,
    token: String,
}

impl PrivateDirectory {
    pub(crate) fn create(parent: &Path, base: &str) -> RarResult<Self> {
        let path = create_dir_temp(parent, base)?;
        let setup = || -> RarResult<String> {
            let token = format!(
                "{}.{:032x}",
                journal_stamp(&path, true)?,
                rand::random::<u128>()
            );
            let mut file = fs::File::create_new(path.join(REGISTRATION))?;
            let result = writeln!(file, "{PREFIX}{token}").and_then(|()| file.sync_all());
            drop(file);
            if let Err(error) = result
                .map_err(Into::into)
                .and_then(|()| sync_parent_dir(&path))
            {
                let _ = fs::remove_file(path.join(REGISTRATION));
                return Err(error);
            }
            Ok(token)
        };
        match setup() {
            Ok(token) => Ok(Self { path, token }),
            Err(error) => {
                let _ = fs::remove_dir(&path);
                Err(error)
            }
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn owns_marker(&self, entry: &fs::DirEntry) -> bool {
        entry.file_name() == REGISTRATION && self.valid()
    }

    fn valid(&self) -> bool {
        registration(&self.path).is_ok_and(|found| found == self.token)
    }
}

impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        if self.valid() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// A crash between unlinking the marker and removing the directory can
/// leave an empty directory. Only that exact state may omit the marker.
pub(super) fn check_directory(dir: &Path, id: &str) -> io::Result<()> {
    match registration(dir) {
        Ok(token) if token == id => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let (stamp, _) = id.split_once('.').ok_or_else(invalid_stage)?;
            if stamp == journal_stamp(dir, true)? && fs::read_dir(dir)?.next().is_none() {
                return Ok(());
            }
            Err(invalid_stage())
        }
        Err(e) => Err(e),
        _ => Err(invalid_stage()),
    }
}

pub(super) fn is_registration(entry: &fs::DirEntry) -> bool {
    entry.file_name() == REGISTRATION
}

/// Recovery may remove the validated registration and an empty directory,
/// never recursively delete unlisted children.
pub(super) fn remove_empty(dir: &Path, id: &str) -> RarResult<()> {
    check_directory(dir, id)?;
    super::set::if_present(fs::remove_file(dir.join(REGISTRATION)))?;
    #[cfg(test)]
    super::crash_tests::crash_at("registration_removed");
    sync_parent_dir(dir)?;
    fs::remove_dir(dir)?;
    Ok(())
}
