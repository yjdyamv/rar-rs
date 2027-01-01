//! `.rev` recovery volumes, one implementation per container family:
//! RAR4 GF(2^8) parity files and the RAR5 REV5 container.

pub(crate) mod rar4;
pub(crate) mod rar5;

use crate::error::{RarError, RarResult};
use crate::fs::atomic::StagedSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Recorded during the matcher’s existing directory walk, before filtering
/// malformed rows or selecting a legacy group. Survives early errors.
#[derive(Default)]
pub(crate) struct RecoveryScan {
    pub(crate) candidates: std::collections::BTreeSet<PathBuf>,
    pub(crate) diagnostics: Vec<RarError>,
}

/// Keep damaged originals in the same journaled commit as their replacements.
/// Never replace a newly occupied missing slot, a symlink or an earlier backup.
fn prepare_rebuilt_volume(set: &mut StagedSet, path: &Path, damaged: bool) -> RarResult<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound && !damaged => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(meta) if damaged && meta.is_file() => {}
        Ok(_) => {
            return Err(RarError::Io(std::io::Error::new(
                ErrorKind::AlreadyExists,
                format!(
                    "{}: unexpected entry at rebuilt volume path",
                    path.display()
                ),
            )));
        }
    }
    let mut parked = path.with_added_extension("bad");
    let mut counter = 2usize;
    loop {
        match parked.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
            Ok(_) => {
                parked = path.with_added_extension(format!("bad{counter}"));
                counter += 1;
            }
        }
    }
    set.park(path, parked);
    Ok(())
}
