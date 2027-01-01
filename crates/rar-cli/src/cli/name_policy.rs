//! Name and filter policy for adding files — the `-ep` / `-ep1` / `-ap` /
//! `-x` / `-n` / `-cl` / `-cu` / `-r-` semantics of the `rar a` command.
//!
//! The CLI collects its arguments through [`collect`] and hands the result
//! to [`rar_rs::ArchiveWriter::add_batch`]; this module lives with the CLI
//! because the CLI is its only consumer.
//!
//! The wildcard expansion reproduces official 7.30 `Rar.exe a` argument
//! semantics, measured mask by mask (see the `wildcard_expansion` tests):
//! masks walk the tree segment by segment, a trailing `/` behaves like an
//! extra `*` segment, a wildcard segment may also match deeper levels
//! (walk-crossing) and, under `-r`/`-r0`, the last segment is re-applied
//! recursively. Directory entries are emitted only through the narrow gates
//! measured against the official tool.

use std::path::PathBuf;

mod matching;
mod names;
mod traversal;

pub use matching::{mask_match, member_matches};
pub use names::arg_to_name;
pub use traversal::{collect, is_link_like};

/// Case conversion applied to stored names (`-cl` / `-cu`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaseKind {
    Lower,
    Upper,
}

/// Name and filter policy for the `a` command (`-ep`, `-ep1`, `-ap`,
/// `-ep4`, `-x`, `-n`, `-cl`, `-cu`, `-r`, `-r0`, `-r-`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NamePolicy {
    pub path_prefix: Option<String>,
    /// Exclude this path prefix from stored names (`-ep4<path>`).
    pub exclude_prefix: Option<String>,
    /// Store basename-only names, no directory entries (`-ep`).
    pub basename_only: bool,
    /// Exclude the base directory from names (`-ep1`, wildcard paths).
    pub strip_base: bool,
    /// Store full paths without the drive letter (`-ep2`).
    pub full_paths: bool,
    /// Store full paths including the drive letter, `C:` written as `C_`
    /// (`-ep3`, WinRAR's convention).
    pub full_paths_drive: bool,
    /// Do not recurse into directories (`-r-`).
    pub no_recurse: bool,
    /// Recurse into every matched directory (`-r`; `-r0` behaves the same
    /// for the `a` command). Without it a wildcard mask only walks the
    /// levels its own segments describe; a plain directory argument still
    /// adds its whole tree (official defaults).
    pub recurse: bool,
    pub case: Option<CaseKind>,
    pub include_masks: Vec<String>,
    pub exclude_masks: Vec<String>,
}

/// One collected add target, ready to convert into a [`rar_rs::WriteEntry`].
#[derive(Debug, Clone)]
pub struct Collected {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub level: u8,
}

/// Everything [`collect`] produced: the members plus the plain-path
/// arguments that named nothing on disk. Official `Rar.exe` prints `Cannot
/// open <name>` for the latter (also into `-ilog`), creates the archive
/// anyway and still exits 10 even when other arguments added files.
#[derive(Debug, Default)]
pub struct Collection {
    pub members: Vec<Collected>,
    /// Literal directory walks omitted from the catalog by `-ep`. Only `m`
    /// needs these paths, to remove emptied directories after publication.
    pub flattened_dirs: Vec<PathBuf>,
    pub missing_args: Vec<String>,
}

#[cfg(test)]
mod tests;
