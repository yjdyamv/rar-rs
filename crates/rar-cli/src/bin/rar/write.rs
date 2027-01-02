//! Shared archive write plan. Commands own selection; this module owns the
//! transition from selected inputs to staged bytes to published outputs.
mod members;
mod policy;
mod protection;
mod sources;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::archive_ops;
use crate::create::AddMode;
use crate::edit::open_editor;
use crate::error::{CliError, CliResult};
use crate::name_policy::Collected;
use crate::runtime::CliContext;
use crate::slots::{self, Replacement};
use crate::transaction::Target;
use rar_rs::internal::staging::WriteFormat;
use rar_rs::{ArchiveReader, ArchiveVersion, EditPlan, RecoveryRecord};

pub(crate) use members::Members;
use policy::Layout;
pub(crate) use policy::Policy;
pub(crate) use protection::Protection;
use sources::Sources;

pub(crate) enum Selection {
    Add {
        mode: AddMode,
        sync_keep: Option<HashSet<String>>,
        flattened: Vec<PathBuf>,
    },
    Refresh(Vec<Replacement>),
}

impl Selection {
    fn moving(&self) -> bool {
        matches!(
            self,
            Self::Add {
                mode: AddMode::Move | AddMode::MoveFiles,
                ..
            }
        )
    }
    fn sync_deletes(&self, reader: Option<&ArchiveReader>) -> bool {
        let Self::Add {
            sync_keep: Some(keep),
            ..
        } = self
        else {
            return false;
        };
        reader.is_some_and(|r| slots::sync_deletes(r, keep))
    }

    fn progress(&self) -> bool {
        matches!(self, Self::Add { .. })
    }
}

/// Stream labels never enter the disk snapshot or the deletion set.
pub(crate) enum Inputs {
    Disk(Vec<Collected>),
    Stream(String),
}

pub(crate) struct WritePlan<'a> {
    pub path: &'a Path,
    pub target: Target,
    pub reader: Option<ArchiveReader>,
    pub policy: Policy<'a>,
    pub selection: Selection,
    pub inputs: Inputs,
}

pub(crate) struct Summary {
    pub volumes: usize,
    pub files: usize,
}

impl WritePlan<'_> {
    /// Listing-only modes return `None`; no stage is allocated for a listing
    /// or an empty selection. A sync-only deletion is a real mutation.
    pub fn execute(self, ctx: &mut CliContext) -> CliResult<Option<Summary>> {
        let Self {
            path,
            target,
            reader,
            policy,
            mut selection,
            inputs,
        } = self;
        let args = policy.args;
        let misc = policy.misc;
        let version = reader
            .as_ref()
            .map_or(policy.version, ArchiveReader::container_version);
        let (sources, original_atimes) = match &inputs {
            Inputs::Stream(_) => Default::default(),
            Inputs::Disk(files) => Sources::capture(files, &policy, &selection)?,
        };
        let Some(mut members) = Members::select(inputs, &policy, version, selection.moving())?
        else {
            return Ok(None);
        };
        if let Selection::Add {
            sync_keep: Some(keep),
            ..
        } = &mut selection
        {
            keep.extend(members.names().cloned());
        }
        if members.names().next().is_none() && !selection.sync_deletes(reader.as_ref()) {
            if matches!(selection, Selection::Refresh(_)) {
                crate::progress::banner();
                rar_cli::info!("Updating archive {}\n", path.display());
            }
            rar_cli::info!("WARNING: No files");
            return Err(CliError::silent(crate::error::EXIT_NO_FILES));
        }
        let logs = crate::log::specs_from(misc)?;
        let log_files: Vec<_> = if logs.is_empty() {
            Vec::new()
        } else {
            members.names().cloned().collect()
        };
        members.sort(&policy, &selection);
        let modified = sources::archive_time(
            args.keep_time.as_deref(),
            target.data().first().map(PathBuf::as_path),
            args.latest_time.then(|| members.latest()).flatten(),
        )?;
        let protection = Protection::resolve(&policy, reader.as_ref(), &selection, &members)?;
        let original = reader
            .map(|reader| Layout::capture(&target, reader))
            .transpose()?;
        if args.sfx_module.is_some() {
            check_sfx(path, &policy, version, original.as_ref())?;
        }
        let comment = misc
            .comment_file
            .as_deref()
            .map(crate::comment::read_comment)
            .transpose()?;
        let existing = original.is_some();
        let removing_comment = comment.as_ref().is_some_and(Vec::is_empty);
        let batch = Batch {
            protection,
            policy: &policy,
            members: &members,
            sources: &sources,
            original_atimes,
            selection: &selection,
            original,
            comment,
            modified,
        };
        let progress = selection.progress().then(|| {
            let (verb, label) = if existing {
                ("Updating", "Updating")
            } else {
                ("Creating", "Adding")
            };
            crate::progress::begin(label, &format!("{verb} archive {}", path.display()));
            crate::progress::FinishGuard::new("Done")
        });
        let outputs = target.publish(ctx, sources.tracking(), |staged, ctx| {
            let paths = batch.write(staged, ctx)?;
            sources.verify(false)?;
            Ok(paths)
        })?;
        if let Some(guard) = progress {
            guard.disarm();
            crate::progress::finish("Done", true);
        }
        if existing && args.sfx_module.is_some() {
            // Installation inherits the previous file's ordinary mode bits.
            crate::sfx::make_executable(&outputs.data()[0]);
        }
        if misc.comment_file.is_some() && !version.is_rar13() && !version.embeds_archive_comment() {
            let action = if removing_comment {
                "removed from"
            } else {
                "added to"
            };
            rar_cli::info!("Comment {action} {}", outputs.data()[0].display());
        }
        if misc.lock {
            rar_cli::info!("Locked {}", outputs.data()[0].display());
        }
        crate::log::write_logs_with_inputs(
            &logs,
            outputs.data(),
            &log_files,
            outputs.all(),
            &ctx.protected_log_paths,
        )?;
        let summary = Summary {
            volumes: outputs.data().len(),
            files: members.names().count(),
        };
        outputs.cleanup(
            || sources.verify(true),
            || {
                if ctx.cancel().is_some_and(rar_rs::CancelToken::is_cancelled) {
                    return Err(rar_rs::RarError::Cancelled.into());
                }
                members.cleanup(selection, &policy, &outputs, &sources)
            },
        )?;
        Ok(Some(summary))
    }
}

fn check_sfx(
    path: &Path,
    policy: &Policy<'_>,
    version: ArchiveVersion,
    original: Option<&Layout>,
) -> CliResult<()> {
    if version.is_rar13() {
        return Err("-sfx is not supported for RAR 1.3/1.4 archives (official tools only accept the DOS-era stub)".into());
    }
    if let Some(layout) = original {
        if !layout.limits.is_empty() {
            return Err("cannot change the SFX module of an existing volume set".into());
        }
    } else if policy.args.volume_sizes.is_empty() {
        let exe = path.with_extension(crate::sfx::sfx_extension());
        match exe.symlink_metadata() {
            Ok(_) => return Err(CliError::bad_archive(&exe)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CliError::from(e).context("sfx")),
        }
    } else if policy.args.old_numbering && version.is_rar15_to40() {
        return Err("SFX volume sets require part-number naming; remove -vn".into());
    }
    Ok(())
}

fn origin_matches(editor: &mut rar_rs::ArchiveEditor) -> CliResult<bool> {
    let origin = editor.archive_origin()?;
    Ok(origin.is_some_and(|o| {
        editor
            .path()
            .file_name()
            .is_some_and(|n| n.to_string_lossy() == o.name)
    }))
}

/// All paths below this boundary belong to the private staging directory.
struct Batch<'a> {
    protection: Protection,
    policy: &'a Policy<'a>,
    members: &'a Members,
    sources: &'a Sources,
    original_atimes: HashMap<PathBuf, SystemTime>,
    selection: &'a Selection,
    original: Option<Layout>,
    comment: Option<Vec<u8>>,
    modified: Option<SystemTime>,
}

impl Batch<'_> {
    fn write(mut self, staged: &Path, ctx: &mut CliContext) -> CliResult<Vec<PathBuf>> {
        let policy = self.policy;
        let password = policy.password.as_deref();
        let module = policy.args.sfx_module.as_deref();
        let mut current = vec![staged.to_owned()];
        let mut outcome = slots::EditOutcome::default();
        let version = self.original.as_ref().map_or(policy.version, |o| o.version);
        // Validate against the inspected container before deleting a slot or
        // choosing between an edit, an append and a complete reconstruction.
        let recovery = policy.recovery(version)?;
        let options = policy.writer(
            staged,
            self.selection,
            self.original.as_ref(),
            self.protection,
            self.members.estimate(),
            recovery,
        )?;
        let mut format = WriteFormat::resolve(&options, std::mem::take(&mut self.original_atimes))?;
        let prefix = if let Some(original) = &self.original {
            let prefix = crate::sfx::existing_prefix(staged)?;
            if prefix.is_some() && !original.limits.is_empty() {
                return Err("cannot update a multi-volume SFX archive".into());
            }
            if !matches!(self.selection, Selection::Refresh(items) if items.is_empty()) {
                let mut editor = open_editor(staged, password, ctx)?;
                outcome = slots::apply(
                    &mut editor,
                    self.members,
                    self.selection,
                    policy,
                    self.protection,
                    &format,
                    !original.limits.is_empty(),
                )?;
                // A repack may change the padding width even when it retains
                // members. Only an explicit erase outcome permits rebuilding.
                if !outcome.erased {
                    current = rar_rs::internal::staging::edited_data_paths(&editor).to_vec();
                }
            }
            prefix
        } else {
            module.map(crate::sfx::module_prefix).transpose()?
        };
        let rebuild = self.original.is_none() || outcome.erased;
        if self.protection.upgrade && !rebuild {
            return Err("-hp requires a full archive rewrite".into());
        }
        let mut comment = self.comment.take();
        if outcome.erased && comment.is_none() {
            comment = self.original.as_mut().and_then(|o| o.comment.take());
        }
        let mut paths = if !rebuild
            && matches!(self.selection, Selection::Refresh(_))
            && self.members.names().count() == outcome.written.len()
        {
            // Pure in-place refreshes need no append writer.
            current
        } else {
            let mut writer = if rebuild {
                ctx.create_with_prefix(staged, options, prefix)?
            } else {
                let first = current.first().ok_or("missing edited volume")?;
                ctx.append_writer(first, format.append_options())
                    .map_err(|e| CliError::from(e).context("open staged archive for append"))?
            };
            format.bind_access_times(&mut writer)?;
            if rebuild
                && (version.is_rar13() || version.embeds_archive_comment())
                && let Some(data) = comment.take()
            {
                writer
                    .set_archive_comment(data)
                    .map_err(|e| CliError::from(e).context("comment"))?;
            }
            if self.selection.progress() {
                let pending = self
                    .members
                    .names()
                    .enumerate()
                    .filter(|(i, _)| !outcome.written.contains_key(i))
                    .map(|(_, name)| name.clone());
                crate::progress::set_members(pending.enumerate().collect());
            }
            self.members
                .write(writer, &outcome.written, policy.args.level)?
        };
        let first = paths.first_mut().ok_or("missing staged data volumes")?;
        outcome.order.restore(first, password)?;
        if let Some(module) = module {
            if self.original.is_some() {
                crate::sfx::prepend_module_in_place(first, Some(module))?;
            } else {
                let exe = first.with_extension(crate::sfx::sfx_extension());
                if exe != *first {
                    std::fs::rename(&*first, &exe)?;
                    *first = exe;
                }
            }
        }
        self.finalize(&mut paths, comment, &outcome, &format, recovery, ctx)?;
        Ok(paths)
    }

    fn finalize(
        &self,
        paths: &mut Vec<PathBuf>,
        comment: Option<Vec<u8>>,
        outcome: &slots::EditOutcome,
        format: &WriteFormat,
        recovery: Option<RecoveryRecord>,
        ctx: &mut CliContext,
    ) -> CliResult<()> {
        let password = self.policy.password.as_deref();
        let misc = self.policy.misc;
        let save_origin = misc.saves_archive_metadata();
        let refresh_single = paths.len() == 1 && self.original.is_some();
        let retained = self.original.is_some() && !outcome.erased;
        if comment.is_some() || refresh_single || save_origin || retained {
            let mut editor = open_editor(&paths[0], password, ctx)?;
            let mut plan = match recovery.filter(|_| retained) {
                Some(RecoveryRecord::Percent(p)) => EditPlan::new().set_recovery(p),
                Some(RecoveryRecord::Sectors(n)) => EditPlan::new().set_recovery_sectors(n),
                None => EditPlan::new(),
            };
            if let Some(data) = comment {
                plan = plan.set_comment(data);
            }
            if editor.is_rar50_plus() {
                if save_origin && (refresh_single || !plan.is_empty()) {
                    plan = plan.set_archive_origin(true);
                } else if !save_origin && editor.archive_origin()?.is_some() {
                    plan = plan.set_archive_origin(false);
                }
            }
            if !plan.is_empty() || (retained && editor.is_rar50_plus()) {
                editor
                    .apply_with(plan, format.metadata_options())
                    .map_err(|e| CliError::from(e).context("archive metadata"))?;
            }
            // The final name is known only after the writer closes and the
            // comment has been emitted: demotion or 9 -> 10 can rename every
            // volume. Restamp through the editor so parity is regenerated.
            if save_origin && editor.is_rar50_plus() && !origin_matches(&mut editor)? {
                editor.apply_with(
                    EditPlan::new().set_archive_origin(true),
                    format.metadata_options(),
                )?;
                if !origin_matches(&mut editor)? {
                    return Err("archive origin does not match the final volume name".into());
                }
            }
            *paths = rar_rs::internal::staging::edited_data_paths(&editor).to_vec();
        }
        let first = paths.first().ok_or("missing finalized data volume")?;
        if misc.lock {
            open_editor(first, password, ctx)?
                .lock()
                .map_err(|e| CliError::from(e).context("lock"))?;
        }
        // Explicit REV counts and percentages refer to the *final* split,
        // not the original set or the intermediate append before metadata.
        let parity = self
            .policy
            .args
            .recovery_volumes
            .or_else(|| self.original.as_ref()?.inherited_parity())
            .filter(|request| paths.len() > 1 && request.enabled());
        let check_references = self.members.has_references();
        if self.policy.args.test_after
            || check_references
            || self.protection.payloads
            || self.sources.tracking()
            || parity.is_some()
        {
            let mut reader = ctx
                .open(first, password, archive_ops::OpenPurpose::CreateSource)?
                .reader;
            archive_ops::refuse_damaged(&reader)?;
            if let Some(request) = parity {
                policy::apply_parity(request, &reader, paths)?;
            }
            if self.protection.payloads || self.sources.tracking() {
                let positions =
                    outcome.positions(reader.entries().len(), self.members.names().count())?;
                self.protection
                    .verify(&reader, paths.len(), self.members, &positions)?;
                if self.sources.tracking() {
                    self.members.verify_sources(
                        &mut reader,
                        &positions,
                        &outcome.occurrences,
                        self.sources,
                    )?;
                }
            }
            if self.policy.args.test_after || check_references {
                let options = archive_ops::verify_options(None, None);
                let report = if self.policy.args.test_after {
                    reader.verify_with(options)
                } else {
                    // A fresh archive may never pass through the editor. Check
                    // the final names after flattening, rotation and append,
                    // without decoding every unrelated payload as `-t` would.
                    use rar_rs::RedirectType::{FileCopy, Hardlink};
                    let ids: Vec<_> = reader
                        .entries()
                        .filter(|e| {
                            e.redirect()
                                .is_some_and(|r| matches!(r.kind, FileCopy | Hardlink))
                        })
                        .map(|e| e.id())
                        .collect();
                    reader.verify_ids_with(&ids, options)
                }
                .map_err(|e| CliError::from(e).context("test failed"))?;
                if let Some(failure) = report.failures().first() {
                    return Err(format!(
                        "test failed: {} member(s) failed: {}",
                        report.failed(),
                        failure.error()
                    )
                    .into());
                }
            }
        }
        if let Some(time) = self.modified {
            crate::time::set_file_mtime(first, time)
                .map_err(|e| CliError::from(e).context("set staged archive time"))?;
        }
        Ok(())
    }
}
