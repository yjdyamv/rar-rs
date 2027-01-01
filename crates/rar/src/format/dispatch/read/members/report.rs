//! Extraction reporting types: what a run wrote, skipped or failed on.

use std::path::{Path, PathBuf};

use crate::error::RarError;
use crate::fs::evidence::{FileProof, WriteReceipt};

/// What one extraction operation wrote and which members it left alone, each
/// in archive order.
///
/// Directory entries are neither: they carry no file data, so their creation
/// is silent. Members skipped by `-ol-` (`skip_links`) are not recorded
/// either. `skipped` covers the members the skip-existing policy left
/// untouched (`-o-`); a link refused because its target escapes the extraction
/// root (WinRAR's "Skipping the potentially unsafe ... link") is recorded
/// separately in `refused`. The report is the writer's own account — it cannot
/// disagree with what landed on disk, unlike a caller-side prediction.
///
/// `failures` is populated only under
/// [`ExtractErrorPolicy::Collect`](crate::options::ExtractErrorPolicy::Collect); with
/// the default `Abort` policy the first failing member ends the run and is
/// returned as the error instead, leaving no report to inspect.
///
/// Not `PartialEq`: the errors it can carry hold I/O sources, so two reports
/// of the same extraction are not comparable in general. Compare
/// [`written`](Self::written) and friends individually. Not `Clone` either:
/// a report owns its failures, and a failure cannot be duplicated.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct ExtractionReport {
    written: Vec<PathBuf>,
    outputs: Vec<TrackedOutput>,
    skipped: Vec<PathBuf>,
    refused: Vec<PathBuf>,
    corrected: Vec<String>,
    create_refused: Vec<PathBuf>,
    create_corrected: Vec<String>,
    failures: Vec<ExtractionFailure>,
}

#[derive(Debug)]
struct TrackedOutput {
    index: usize,
    path: PathBuf,
    proof: std::io::Result<FileProof>,
}

/// One member an extraction could not produce, under
/// [`ExtractErrorPolicy::Collect`](crate::options::ExtractErrorPolicy::Collect).
///
/// Not `Clone`: an error can hold a non-clonable I/O source. Keep the failure
/// in the report and borrow from it, or take it out with
/// [`into_parts`](Self::into_parts).
#[derive(Debug)]
#[non_exhaustive]
pub struct ExtractionFailure {
    /// The member's stored name, so a front end can name it without
    /// resolving an id against a reader that may already be gone.
    name: String,
    /// Archive-order catalog index of the member.
    index: usize,
    /// The failure itself: decode, integrity check, or install.
    error: RarError,
}

impl ExtractionFailure {
    pub(crate) fn new(name: String, index: usize, error: RarError) -> Self {
        Self { name, index, error }
    }

    /// The stored name of the member that failed.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The member's archive-order position in the catalog.
    pub const fn index(&self) -> usize {
        self.index
    }

    /// The error that stopped this member.
    pub const fn error(&self) -> &RarError {
        &self.error
    }

    /// Consume the failure, yielding the member name and its error.
    pub fn into_parts(self) -> (String, RarError) {
        (self.name, self.error)
    }
}

impl ExtractionReport {
    /// Destination paths of the members written by this run (files and
    /// created links), in archive order.
    pub fn written(&self) -> &[PathBuf] {
        &self.written
    }

    /// Number of members written.
    pub fn written_count(&self) -> usize {
        self.written.len()
    }

    /// Destination paths of the members the skip-existing policy left
    /// untouched (`-o-`), in archive order.
    pub fn skipped(&self) -> &[PathBuf] {
        &self.skipped
    }

    /// Number of members left untouched by the skip-existing policy.
    pub fn skipped_count(&self) -> usize {
        self.skipped.len()
    }

    /// Destination paths of the links refused because their target escapes
    /// the extraction root, in archive order. Kept apart from [`Self::skipped`]
    /// so a caller can treat a refused link as a warning (WinRAR exits 1)
    /// rather than as an ordinary skip.
    pub fn refused(&self) -> &[PathBuf] {
        &self.refused
    }

    /// Number of links refused for an unsafe target.
    pub fn refused_count(&self) -> usize {
        self.refused.len()
    }

    /// Destination paths of the members a plain-overwrite run could not
    /// create because a directory occupies the name (WinRAR prints
    /// `Cannot create <name>` for each and ends the run with the
    /// create-error code 9), in archive order.
    pub fn create_refused(&self) -> &[PathBuf] {
        &self.create_refused
    }

    /// Number of members whose destination name was occupied by a directory.
    pub fn create_refused_count(&self) -> usize {
        self.create_refused.len()
    }

    /// Stored names extracted under a corrected name because the literal
    /// name was rejected by the host (invalid characters like `*` on
    /// Windows). Official Rar/UnRAR print `Cannot create <name>`, correct
    /// every invalid character to `_` and end the run with the
    /// create-error code 9 — the member itself IS extracted.
    pub fn create_corrected(&self) -> &[String] {
        &self.create_corrected
    }

    /// Number of members extracted under an invalid-character correction.
    pub fn create_corrected_count(&self) -> usize {
        self.create_corrected.len()
    }

    /// Stored names whose Windows reserved device name was corrected during
    /// extraction (WinRAR prints `WARNING: Attempting to correct the invalid
    /// file or directory name` for each). Empty on POSIX.
    pub fn corrected(&self) -> &[String] {
        &self.corrected
    }

    /// Number of members extracted under a Windows reserved-device-name
    /// correction.
    pub fn corrected_count(&self) -> usize {
        self.corrected.len()
    }

    /// Members this run could not extract, in archive order.
    ///
    /// Populated only under
    /// [`ExtractErrorPolicy::Collect`](crate::options::ExtractErrorPolicy::Collect);
    /// the default `Abort` policy returns the first failure as an error
    /// instead, so a caller never sees a report that silently hid a failure.
    pub fn failures(&self) -> &[ExtractionFailure] {
        &self.failures
    }

    /// Number of members that could not be extracted.
    pub fn failed_count(&self) -> usize {
        self.failures.len()
    }

    /// Take the collected failures, consuming the report.
    pub fn into_failures(self) -> Vec<ExtractionFailure> {
        self.failures
    }

    /// Whether no member failed and none was refused for a create error.
    pub fn is_ok(&self) -> bool {
        self.failures.is_empty() && self.create_refused.is_empty()
    }

    /// Whether this run extracted nothing at all.
    ///
    /// True for a genuinely empty archive and for a run whose every member
    /// was skipped or refused; a caller that must not report "extracted" for a
    /// wholly failed run should check [`Self::failed_count`] as well.
    pub fn is_empty(&self) -> bool {
        self.written.is_empty() && self.skipped.is_empty() && self.refused.is_empty()
    }

    pub(crate) fn record_written(&mut self, path: PathBuf) {
        self.written.push(path);
    }

    /// Track directories as well. An explicit selection may include all files
    /// but omit an empty directory, which never enters the public write count.
    pub(crate) fn track_output(
        &mut self,
        index: usize,
        path: &Path,
        receipt: Option<WriteReceipt>,
    ) {
        let proof = match receipt {
            Some(file) => file.installed(path),
            // Directories and redirections have no decoded byte stream.
            None => FileProof::capture(path),
        };
        self.outputs.push(TrackedOutput {
            index,
            path: path.to_owned(),
            proof,
        });
    }

    pub(crate) fn verify_outputs(&self, entries: usize) -> std::io::Result<bool> {
        if self.outputs.len() != entries
            || self
                .outputs
                .iter()
                .enumerate()
                .any(|(i, out)| out.index != i)
        {
            return Ok(false);
        }
        for TrackedOutput { path, proof, .. } in &self.outputs {
            let check = proof
                .as_ref()
                .map_err(|e| std::io::Error::other(e.to_string()))
                .and_then(|p| p.verify(path));
            check.map_err(|e| std::io::Error::other(format!("{}: {e}", path.display())))?;
        }
        Ok(true)
    }

    pub(crate) fn record_skipped(&mut self, path: PathBuf) {
        self.skipped.push(path);
    }

    pub(crate) fn record_refused(&mut self, path: PathBuf) {
        self.refused.push(path);
    }

    pub(crate) fn record_create_refused(&mut self, path: PathBuf) {
        self.create_refused.push(path);
    }

    pub(crate) fn record_create_corrected(&mut self, name: String) {
        self.create_corrected.push(name);
    }

    pub(crate) fn record_corrected(&mut self, name: String) {
        self.corrected.push(name);
    }

    pub(crate) fn record_failure(&mut self, failure: ExtractionFailure) {
        self.failures.push(failure);
    }
}

/// Named result of one member for [`ExtractRun::finish_member`](super::ExtractRun::finish_member).
///
/// The variant decides the report bucket and whether the per-member progress
/// counter advances, so callers never infer a write from comparing paths.
pub(crate) enum MemberOutcome {
    /// A file or link was produced at `path`.
    Written {
        path: PathBuf,
        receipt: Option<WriteReceipt>,
        corrected: Option<String>,
        create_corrected: Option<String>,
    },
    /// Existing destination left untouched (`-o-`, `-f`, `-u`).
    Skipped(PathBuf),
    /// An unsafe link target was refused.
    Refused(PathBuf),
    /// The destination name was occupied by a directory.
    CreateRefused(PathBuf),
    /// A directory member was created.
    Directory(PathBuf),
    /// A member intentionally omitted without a report entry (`-ol-`).
    Ignored(PathBuf),
    /// The member failed; `error_policy` decides abort vs collect.
    Failed {
        error: RarError,
        corrected: Option<String>,
        create_corrected: Option<String>,
    },
}

impl MemberOutcome {
    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::Written { path, .. }
            | Self::Skipped(path)
            | Self::Refused(path)
            | Self::CreateRefused(path)
            | Self::Directory(path)
            | Self::Ignored(path) => Some(path),
            Self::Failed { .. } => None,
        }
    }
}
