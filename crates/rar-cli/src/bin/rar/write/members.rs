//! Selected sources, before and after conversion to link records. These
//! remain the cleanup set even when the editor writes some files in place.
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::time::SystemTime;

use super::{Inputs, Policy, Selection};
use crate::error::{CliError, CliResult};
use crate::links::{self, IdenticalMode, LinkRedirect};
use crate::name_policy::Collected;
use crate::transaction::Published;
use rar_rs::{
    ArchiveVersion, ArchiveWriter, CompressionLevel, EntryWriteOptions, RedirectMember, WriteEntry,
};

pub(crate) struct Members {
    pub files: Vec<Collected>,
    redirects: Vec<LinkRedirect>,
    stdin: Option<String>,
}

impl Members {
    /// Listing-only `-oi` modes consume the command without opening a writer.
    pub fn select(
        inputs: Inputs,
        policy: &Policy<'_>,
        version: ArchiveVersion,
        moving: bool,
    ) -> CliResult<Option<Self>> {
        let (mut files, stdin) = match inputs {
            Inputs::Disk(files) => (files, None),
            Inputs::Stream(name) => (Vec::new(), Some(name)),
        };
        let args = policy.args;
        let misc = policy.misc;
        // A moved directory link is a leaf, even without -ol. Separate it
        // before -oh can mistake links to a directory for hard links.
        let mut directory_links = Vec::new();
        if moving && !misc.skip_links {
            let links = files
                .extract_if(.., |item| !item.is_dir && item.path.is_dir())
                .collect();
            let (unresolved, links) = links::split_link_redirects(links, true, false, false);
            if !unresolved.is_empty() {
                return Err("cannot move an unresolved directory link".into());
            }
            directory_links = links;
        }
        let (mut files, mut redirects) = links::split_link_redirects(
            files,
            args.store_links,
            args.store_hardlinks && version.is_rar50_plus(),
            misc.skip_links,
        );
        redirects.append(&mut directory_links);
        if let Some(spec) = links::parse_identical(misc.identical.as_deref())? {
            if matches!(spec.mode, IdenticalMode::List | IdenticalMode::ListBare) {
                links::print_identical_groups(&files, &spec);
                return Ok(None);
            }
            if version.is_rar50_plus() {
                let (kept, mut copies) = links::apply_identical_redirects(files, &spec);
                files = kept;
                // A hard link's original can itself become a file copy.
                // Emit copies first so every dependency precedes its uses.
                copies.append(&mut redirects);
                redirects = copies;
            }
        }
        Ok(Some(Self {
            files,
            redirects,
            stdin,
        }))
    }

    pub fn sort(&mut self, policy: &Policy<'_>, selection: &Selection) {
        let mut dirs: Vec<_> = self.files.extract_if(.., |item| item.is_dir).collect();
        // Unlike `a`, `u/f` sort even stored, non-solid files but never
        // consult rarfiles.lst. All commands emit directories deepest first.
        if !policy.args.no_sort {
            if matches!(selection, Selection::Refresh(_)) {
                crate::list::sort_solid_by_extension(&mut self.files);
            } else if policy.solid_enabled() && policy.args.level > 0 {
                let masks = crate::input::read_rarfiles_lst();
                if masks.is_empty() {
                    crate::list::sort_solid_by_extension(&mut self.files);
                } else {
                    crate::list::apply_rarfiles_order(&mut self.files, &masks);
                }
                crate::list::sort_solid_by_extension(&mut dirs);
            }
        }
        crate::list::sort_directories_deepest_first(&mut dirs);
        self.files.extend(dirs);
    }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.files
            .iter()
            .map(|f| &f.name)
            .chain(self.redirects.iter().map(|r| &r.name))
            .chain(self.stdin.iter())
    }

    /// Directories and redirect records have no file data of their own.
    pub fn has_payload(&self, index: usize) -> bool {
        self.files.get(index).is_some_and(|f| !f.is_dir)
            || (self.stdin.is_some() && index == self.files.len() + self.redirects.len())
    }

    pub fn sources(&self) -> impl Iterator<Item = (&PathBuf, &String)> {
        self.files
            .iter()
            .map(|f| (&f.path, &f.name))
            .chain(self.redirects.iter().map(|r| (&r.source_path, &r.name)))
    }

    pub(super) fn has_references(&self) -> bool {
        use rar_rs::RedirectType::{FileCopy, Hardlink};
        self.redirects
            .iter()
            .any(|r| matches!(r.kind, FileCopy | Hardlink))
    }

    pub fn estimate(&self) -> u64 {
        // WinRAR sizes the RAR5 locator from the uncompressed input total.
        self.files
            .iter()
            .filter(|f| !f.is_dir)
            .filter_map(|f| f.path.metadata().ok())
            .fold(0u64, |sum, m| sum.saturating_add(m.len()))
    }

    pub fn latest(&self) -> Option<SystemTime> {
        self.files
            .iter()
            .filter(|f| !f.is_dir)
            .filter_map(|f| f.path.metadata().ok()?.modified().ok())
            .max()
    }

    pub fn write(
        &self,
        mut writer: ArchiveWriter,
        written: &HashMap<usize, usize>,
        level: u8,
    ) -> CliResult<Vec<PathBuf>> {
        let options = |level| -> CliResult<_> {
            Ok(EntryWriteOptions::new().compression_level(
                CompressionLevel::try_from(level)
                    .map_err(|e| CliError::from(e).context("level"))?,
            ))
        };
        let mut pending = Vec::with_capacity(self.files.len() - written.len());
        for (i, item) in self.files.iter().enumerate() {
            if written.contains_key(&i) {
                continue;
            }
            let name = Some(item.name.as_str());
            pending.push(if item.is_dir {
                WriteEntry::Directory {
                    path: &item.path,
                    name,
                }
            } else {
                WriteEntry::Path {
                    path: &item.path,
                    name,
                    options: options(item.level)?,
                }
            });
        }
        writer
            .add_batch(&pending)
            .map_err(|e| CliError::from(e).context("add"))?;
        for link in &self.redirects {
            writer
                .add_redirect(
                    RedirectMember::new(&link.name, link.kind, &link.target)
                        .with_size(link.size)
                        .with_mtime(link.mtime, (link.mtime_ns != 0).then_some(link.mtime_ns)),
                )
                .map_err(|e| CliError::from(e).context(format!("link {}", link.name)))?;
        }
        if let Some(name) = &self.stdin {
            let mut data = Vec::new();
            std::io::stdin()
                .read_to_end(&mut data)
                .map_err(|e| CliError::from(e).context("stdin"))?;
            writer
                .add_bytes_with(name, &data, options(level)?)
                .map_err(|e| CliError::from(e).context("add stdin"))?;
        }
        Ok(writer
            .finish()
            .map_err(|e| CliError::from(e).context("close"))?
            .into_volume_paths())
    }

    /// Re-read the actual staged slots, not selection paths. This covers
    /// in-place edits, deferred appends and all streaming writers equally.
    pub(super) fn verify_sources(
        &self,
        reader: &mut rar_rs::ArchiveReader,
        positions: &[usize],
        occurrences: &HashMap<usize, usize>,
        sources: &super::Sources,
    ) -> CliResult<()> {
        use crate::cleanup::refused;
        use rar_rs::RedirectType::{FileCopy, Hardlink};
        let mut counts = HashMap::new();
        let slots: Vec<_> = reader
            .entries()
            .map(|entry| {
                let ordinal = entry.file_version().is_none().then(|| {
                    let count = counts.entry(entry.metadata().name()).or_insert(0usize);
                    *count += 1;
                    *count - 1
                });
                (entry.id(), ordinal)
            })
            .collect();
        drop(counts);
        let mut payloads = HashMap::new();
        let mut targets = HashMap::new();
        for link in &self.redirects {
            if matches!(link.kind, FileCopy | Hardlink) {
                targets.insert(link.target.as_str(), None);
            }
        }
        for (i, (path, name)) in self.sources().enumerate() {
            let (id, ordinal) = *slots
                .get(positions[i])
                .ok_or_else(|| refused("missing staged source"))?;
            let entry = reader.entry(id)?;
            // RAR 1.3/1.4 encode the directory marker in the name itself.
            let stored = if entry.is_dir() {
                entry.name().trim_end_matches('/')
            } else {
                entry.name()
            };
            if stored != name
                || ordinal.is_none()
                || occurrences
                    .get(&i)
                    .is_some_and(|&expected| Some(expected) != ordinal)
            {
                return Err(refused(format!("wrong staged slot for {name}")));
            }
            let payload = if let Some(file) = self.files.get(i) {
                if file.is_dir != entry.is_dir() || entry.redirect().is_some() {
                    return Err(refused(format!("wrong staged type for {name}")));
                }
                if file.is_dir {
                    continue;
                }
                id
            } else {
                let link = &self.redirects[i - self.files.len()];
                let record = entry
                    .redirect()
                    .ok_or_else(|| refused("missing staged redirect"))?;
                if link.kind != record.kind || link.target != record.target {
                    return Err(refused(format!("wrong staged link for {name}")));
                }
                if !matches!(record.kind, FileCopy | Hardlink) {
                    if sources.link(path).and_then(|p| p.to_str()) != Some(&record.target) {
                        return Err(refused(format!("link changed: {name}")));
                    }
                    continue;
                }
                // Generated links only refer to earlier inputs of this batch.
                // Use the verified live slot, not a same-named old version.
                targets
                    .get(record.target.as_str())
                    .copied()
                    .flatten()
                    .ok_or_else(|| refused("missing staged link target"))?
            };
            if let Some(target) = targets.get_mut(name.as_str())
                && target.replace(payload).is_some()
            {
                return Err(refused(format!("ambiguous link target: {name}")));
            }
            let digest = sources.digest(path)?;
            if payloads
                .insert(payload, digest)
                .is_some_and(|prior| prior != digest)
            {
                return Err(refused(format!("redirect content differs: {name}")));
            }
        }
        // Decode in archive order so solid chains can reuse their state.
        for (id, _) in slots {
            if let Some(expected) = payloads.get(&id)
                && rar_rs::internal::staging::payload_digest(reader, id).map_err(refused)?
                    != *expected
            {
                return Err(refused(format!(
                    "staged content differs: {}",
                    reader.entry(id)?.name()
                )));
            }
        }
        Ok(())
    }

    pub(super) fn cleanup(
        mut self,
        selection: Selection,
        policy: &Policy<'_>,
        outputs: &Published,
        sources: &super::Sources,
    ) -> CliResult<()> {
        if policy.misc.clear_attr {
            for file in self.files.iter().filter(|f| !f.is_dir) {
                crate::attrs::clear_archive_bit(&file.path);
            }
        }
        let args = policy.args;
        if !args.delete_after && !args.recycle_bin {
            return Ok(());
        }
        let dirs = match selection {
            Selection::Add {
                mode: crate::create::AddMode::Move,
                flattened,
                ..
            } => flattened,
            Selection::Add {
                mode: crate::create::AddMode::MoveFiles,
                ..
            } => {
                self.files.retain(|item| !item.is_dir);
                Vec::new()
            }
            _ => Vec::new(),
        };
        crate::cleanup::delete_sources(
            &self.files,
            self.redirects.into_iter().map(|link| link.source_path),
            dirs,
            args.recycle_bin,
            outputs.all(),
            |path| sources.check_entry(path),
        )
    }
}
