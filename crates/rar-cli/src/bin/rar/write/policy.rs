//! Map command options and the inspected container to a writer policy.
//! Only a new archive takes its layout from `-ma`, `-vn` and `-v`. Deleting
//! the final old member must not turn a rewrite into a fresh create.

use super::Selection;
use crate::args::{self, CreateArgs, RecoveryVolumes};
use crate::error::{CliError, CliResult};
use crate::parse::MiscSwitches;
use crate::time::{self, TsSettings};
use crate::transaction::Target;
use rar_rs::internal::staging::WriteFormat;
use rar_rs::{
    AppendOptions, ArchiveReader, ArchiveVersion, DictionarySize, Password, RecoveryRecord,
    SolidMode, TimePrecision, WriterOptions,
};

pub(super) struct Layout {
    pub version: ArchiveVersion,
    pub sizes: Vec<u64>,
    old_numbering: bool,
    solid: bool,
    recovery: Option<RecoveryRecord>,
    recovery_count: usize,
    pub comment: Option<Vec<u8>>,
}

impl Layout {
    pub fn capture(target: &Target, mut reader: ArchiveReader) -> CliResult<Self> {
        let version = match reader.container_version() {
            // Read-only aliases use the same writers as their base codecs.
            ArchiveVersion::V26 => ArchiveVersion::V20,
            ArchiveVersion::V36 => ArchiveVersion::V29,
            v => v,
        };
        let mut sizes = Vec::new();
        if target.data().len() > 1 {
            for path in target.data() {
                sizes.push(path.metadata()?.len());
            }
        }
        Ok(Self {
            version,
            old_numbering: !sizes.is_empty()
                && version.is_rar15_to40()
                && !reader.is_new_numbering(),
            sizes,
            solid: reader.is_solid(),
            recovery: reader.recovery_record()?,
            recovery_count: target.recovery_count(),
            comment: reader.comment()?,
        })
    }

    /// Deleting the replaced member can temporarily reduce a set to one
    /// tiny part. It is neither the final ceiling nor an independent archive.
    pub fn append_options(&self, format: &WriteFormat) -> AppendOptions {
        let options = format.append_options();
        let Some((_, full)) = self.sizes.split_last() else {
            return options;
        };
        let ceiling = if self.version.is_rar15_to40() {
            self.sizes.iter().max()
        } else {
            full.iter().min()
        };
        match ceiling {
            Some(&size) => options.volume_size(size),
            None => options,
        }
    }

    /// Retained-member appends inherit the input ratio, never the ratio of
    /// the temporary set after deletion. A rebuild carries the original count.
    pub fn inherited_parity(&self, volumes: usize, erased: bool) -> Option<RecoveryVolumes> {
        if self.recovery_count == 0 || self.sizes.is_empty() {
            return None;
        }
        let count = if erased {
            self.recovery_count
        } else {
            (self.recovery_count as u64 * volumes as u64).div_ceil(self.sizes.len() as u64) as usize
        };
        Some(RecoveryVolumes::Count(count as u32))
    }

    fn schedule(&self, selection: &Selection) -> Vec<u64> {
        let mut sizes = self.sizes.clone();
        if self.version.is_rar15_to40() && self.recovery.is_some() {
            // The legacy splitter reserves parity on every volume. Replaying
            // the short last part as a limit can force an extra part.
            sizes.truncate(1);
        } else if matches!(selection, Selection::Add { .. })
            && let Some(last) = sizes.last_mut()
        {
            // `a` allows the partially filled tail to absorb the new end block.
            *last = last.saturating_add(1 << 20);
        }
        sizes
    }
}

/// Generate parity once, after the last change to the private data volumes.
/// An existing row here is unexpected: never delete or overwrite it.
pub(super) fn apply_parity(
    request: RecoveryVolumes,
    reader: &ArchiveReader,
    paths: &[std::path::PathBuf],
) -> CliResult<()> {
    let count = request.rows(paths.len());
    let report = reader.volume_ownership_report();
    if report.confirmed_data_paths() != paths
        || !report.confirmed_recovery_paths().is_empty()
        || !report.unconfirmed_recovery_paths().is_empty()
        || !report.diagnostics().is_empty()
    {
        return Err("cannot confirm the staged volume set for -rv".into());
    }
    let rows = rar_rs::wire::build_recovery_volumes_for_set(paths, count)?;
    if rows.len() != count {
        return Err("incomplete recovery volume set".into());
    }
    Ok(())
}

pub(crate) struct Policy<'a> {
    pub args: &'a CreateArgs,
    pub misc: &'a MiscSwitches,
    pub password: Option<Password>,
    pub version: ArchiveVersion,
    pub ts: TsSettings,
}

impl<'a> Policy<'a> {
    pub fn parse(args: &'a CreateArgs, misc: &'a MiscSwitches) -> CliResult<Self> {
        crate::recycle::require_windows_recycle_bin(args.recycle_bin)?;
        let ma = args.archive_format.as_deref();
        let (version, _) = args::archive_version(ma, None, None)?;
        let password = args
            .header_encrypt
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(Password::from)
            .or_else(|| args.password.password.clone().filter(|pw| !pw.is_empty()));
        let ts = time::parse_ts_specs(&args.ts_specs)?;
        Ok(Self {
            args,
            misc,
            password,
            version,
            ts,
        })
    }

    fn precision(&self) -> TimePrecision {
        if self.ts.precision_seconds {
            TimePrecision::Seconds
        } else {
            TimePrecision::Nanoseconds
        }
    }

    fn filters(&self) -> rar_rs::FilterOptions {
        self.args
            .mc_params
            .as_deref()
            .map(args::parse_mc_params)
            .unwrap_or_default()
    }

    pub fn solid_enabled(&self) -> bool {
        let a = self.args;
        args::solid_enabled(
            a.solid,
            a.no_solid,
            a.solid_params.is_some(),
            &self.misc.solid_reset,
        )
    }

    fn solid_mode(&self, selection: &Selection, original: Option<&Layout>) -> SolidMode {
        let mode = if !self.solid_enabled() || matches!(selection, Selection::Refresh(_)) {
            SolidMode::Disabled
        } else {
            match self.misc.solid_reset.as_str() {
                "volume" => SolidMode::PerVolume,
                "extension" => SolidMode::PerExtension,
                _ if self.args.level == 0 && !selection.moving() => SolidMode::Disabled,
                _ => SolidMode::Continuous,
            }
        };
        if mode == SolidMode::Disabled && original.is_some_and(|o| o.solid) {
            SolidMode::Continuous
        } else {
            mode
        }
    }

    /// Interpret -md only once the actual container is known. In particular,
    /// an implicit RAR4 target must not silently clamp a modern request.
    fn dictionary(&self, version: ArchiveVersion, opts: WriterOptions) -> CliResult<WriterOptions> {
        let Some(md) = self.args.dict_size.as_deref() else {
            return Ok(opts);
        };
        if version == ArchiveVersion::V29 {
            if self.args.archive_format.as_deref() != Some("4")
                && rar_rs::parse_dict_size_rar4(md).is_some_and(|n| n > 4 << 20)
            {
                return Err("RAR4 dictionaries cannot exceed 4 MiB; use -ma4 to clamp -md".into());
            }
            let bits =
                args::rar4_dict_bits(Some("4"), Some(md))?.expect("explicit -ma4 dictionary");
            return Ok(opts.rar4_dictionary_bits(bits));
        }
        if !version.is_rar50_plus() {
            return Err(format!("-md is not supported for {version:?} archives").into());
        }
        let ma = (version == ArchiveVersion::V70).then_some("7");
        let (log, bytes) = args::resolve_dict_switch(md, ma)?;
        let bytes = bytes
            .or_else(|| log.map(|n| (128u64 * 1024) << n))
            .ok_or("missing dictionary size")?;
        let size =
            DictionarySize::try_from(bytes).map_err(|e| CliError::from(e).context("dictionary"))?;
        Ok(opts.dictionary_size(size))
    }

    /// Zero is a removal request, not the absence of a request. Legacy
    /// sector counts are positive, so removal always uses percent zero.
    pub(super) fn recovery(&self, version: ArchiveVersion) -> CliResult<Option<RecoveryRecord>> {
        let a = self.args;
        Ok(match (a.recovery_percent, a.recovery_sectors) {
            (Some(_), Some(_)) => return Err("conflicting recovery-record sizes".into()),
            (Some(p), _) => Some(RecoveryRecord::Percent(p)),
            (_, Some(0)) => Some(RecoveryRecord::Percent(0)),
            (_, Some(n)) if version.is_rar15_to40() => Some(RecoveryRecord::Sectors(n)),
            (_, Some(n)) => Some(RecoveryRecord::Percent(
                u8::try_from(n).map_err(|_| format!("invalid recovery percent: -rr{n}"))?,
            )),
            _ => None,
        })
    }

    // Start with the anticipated first leaf. A final metadata pass handles
    // demotion, zero-padding or a comment that changes the split points.
    fn origin_name(&self, staged: &std::path::Path, original: Option<&Layout>) -> Option<String> {
        let split = original.map_or_else(
            || self.args.volume_sizes.iter().any(|&n| n != 0),
            |o| !o.sizes.is_empty(),
        );
        let mut first = if split {
            rar_rs::internal::staging::first_part(staged)
        } else {
            staged.to_owned()
        };
        if self.args.sfx_module.is_some() && original.is_none() {
            first.set_extension(crate::sfx::sfx_extension());
        }
        first.file_name().map(|s| s.to_string_lossy().into_owned())
    }

    pub(super) fn writer(
        &self,
        staged: &std::path::Path,
        selection: &Selection,
        original: Option<&Layout>,
        protection: super::Protection,
        estimate: u64,
        requested_recovery: Option<RecoveryRecord>,
    ) -> CliResult<WriterOptions> {
        let a = self.args;
        let version = original.map_or(self.version, |o| o.version);
        let encrypted = protection.headers;
        let mut opts = WriterOptions::new()
            .compression(version)
            .solid_mode(self.solid_mode(selection, original))
            .encrypt_headers(encrypted)
            .filters(self.filters())
            .time_precision(self.precision())
            .save_ctime(self.ts.save_ctime)
            .save_atime(self.ts.save_atime)
            .save_mtime(self.ts.save_mtime)
            .save_owner(self.misc.owner)
            .save_streams(self.misc.save_streams)
            .ignore_attributes(self.misc.ignore_attr)
            .save_archive_origin(self.misc.saves_archive_metadata());
        let automatic = !a.no_quick_open
            && !a.quick_open
            && (a.quick_open_auto || (!encrypted && version.is_rar50_plus()));
        opts = self
            .dictionary(version, opts)?
            .blake2(a.blake2)
            .quick_open(a.quick_open && !a.no_quick_open)
            .quick_open_automatic(automatic);
        if version.is_rar50_plus() {
            opts = opts.estimated_size(estimate.max(1));
            if self.misc.saves_archive_metadata() {
                opts = opts.archive_origin_base(self.origin_name(staged, original));
            }
        }
        if let Some(pw) = &self.password {
            opts = opts.password(pw.clone());
        }
        if let Some(threads) = a.threads {
            opts = opts.thread_count(threads.into());
        }
        if selection.progress() {
            opts = opts.with_member_progress(crate::progress::member_progress);
        }
        if self.misc.pause_volumes {
            opts = opts.with_volume_start(crate::progress::pause_before_volume);
        }
        opts = if let Some(o) = original {
            opts.old_numbering(o.old_numbering)
                .volume_sizes(o.schedule(selection))
        } else {
            // RAR 7.30 clamps positive requests below 1000 bytes.
            opts.old_numbering(a.old_numbering).volume_sizes(
                a.volume_sizes
                    .iter()
                    .copied()
                    .filter(|s| *s > 0)
                    .map(|s| s.max(1000)),
            )
        };
        // Explicit protection replaces the carried strength. Bare `-rrN`
        // means sectors for RAR4 but percent for modern archives.
        let recovery = requested_recovery.or_else(|| original.and_then(|o| o.recovery));
        opts = match recovery {
            Some(RecoveryRecord::Percent(p)) => opts.recovery_percent(p),
            Some(RecoveryRecord::Sectors(n)) => opts.recovery_sectors(n),
            None => opts,
        };
        // Legacy full-parity rows carry no per-volume lengths. RAR 7.30
        // pads a short pre-ENDARC tail on repair, and can mistake a lone
        // full-parity row for an archive during `t`. Don't promise a usable
        // set without a readable ENDARC. `-rv0` may still remove old rows.
        let parity_requested = a.recovery_volumes.map_or_else(
            || original.is_some_and(|o| o.recovery_count != 0),
            RecoveryVolumes::enabled,
        );
        if parity_requested
            && version.is_rar15_to40()
            && (version != ArchiveVersion::V29 || encrypted)
        {
            return Err("legacy recovery volumes require -ma4 with plaintext headers; use -p or select RAR5".into());
        }
        if parity_requested {
            opts = WriteFormat::defer_parity(opts);
        }
        Ok(opts)
    }
}
