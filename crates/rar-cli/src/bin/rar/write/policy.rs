//! Map command options and the inspected container to a writer policy.
//! Only a new archive takes its layout from `-ma`, `-vn` and `-v`. Deleting
//! the final old member must not turn a rewrite into a fresh create.

use super::Selection;
use crate::args::{self, CreateArgs, RecoveryVolumes};
use crate::error::{CliError, CliResult};
use crate::parse::MiscSwitches;
use crate::time::{self, TsSettings};
use crate::transaction::Target;
use rar_rs::{
    AppendOptions, ArchiveReader, ArchiveVersion, DictionarySize, Password, RecoveryRecord,
    SolidMode, TimePrecision, WriterOptions,
};

pub(super) struct Layout {
    pub version: ArchiveVersion,
    pub sizes: Vec<u64>,
    old_numbering: bool,
    solid: bool,
    encrypted: bool,
    recovery: Option<RecoveryRecord>,
    recovery_count: usize,
    pub comment: Option<Vec<u8>>,
}

impl Layout {
    pub fn capture(target: &Target, mut reader: ArchiveReader) -> CliResult<Self> {
        let version = reader.container_version();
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
            encrypted: reader.headers_encrypted(),
            recovery: reader.recovery_record()?,
            recovery_count: target.recovery_count(),
            comment: reader.comment()?,
        })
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

pub(crate) struct Policy<'a> {
    pub args: &'a CreateArgs,
    pub misc: &'a MiscSwitches,
    pub password: Option<Password>,
    pub version: ArchiveVersion,
    pub ts: TsSettings,
    dictionary: Option<DictionarySize>,
    rar4_bits: Option<u8>,
}

impl<'a> Policy<'a> {
    pub fn parse(args: &'a CreateArgs, misc: &'a MiscSwitches) -> CliResult<Self> {
        crate::recycle::require_windows_recycle_bin(args.recycle_bin)?;
        let ma = args.archive_format.as_deref();
        let md = args.dict_size.as_deref();
        let (log, bytes) = match md {
            Some(spec) => args::resolve_dict_switch(spec, ma)?,
            None => (None, None),
        };
        let (version, modern) = args::archive_version(ma, log, bytes)?;
        let rar4_bits = args::rar4_dict_bits(ma, md)?;
        let dictionary = if version.is_rar50_plus() {
            modern
                .or(bytes)
                .or_else(|| log.map(|n| (128u64 * 1024) << n))
                .map(DictionarySize::try_from)
                .transpose()
                .map_err(|e| CliError::from(e).context("dictionary"))?
        } else {
            None
        };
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
            dictionary,
            rar4_bits,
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

    pub fn append(&self, selection: &Selection) -> AppendOptions {
        let mut opts = AppendOptions::new()
            .save_archive_origin(self.misc.saves_archive_metadata())
            .save_ctime(self.ts.save_ctime)
            .save_atime(self.ts.save_atime)
            .save_mtime(self.ts.save_mtime)
            .save_owner(self.misc.owner)
            .save_streams(self.misc.save_streams)
            .ignore_attributes(self.misc.ignore_attr)
            .blake2(self.args.blake2)
            .filters(self.filters())
            .time_precision(self.precision());
        if let Some(pw) = &self.password {
            opts = opts.password(pw.clone());
        }
        // Do not silently discard an explicit modern dictionary: the
        // legacy append path must reject unsupported settings.
        if let Some(size) = self.dictionary {
            opts = opts.dictionary_size(size);
        }
        if selection.progress() {
            opts = opts.with_member_progress(crate::progress::member_progress);
        }
        if self.misc.pause_volumes {
            opts = opts.with_volume_start(crate::progress::pause_before_volume);
        }
        opts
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
        estimate: u64,
    ) -> CliResult<WriterOptions> {
        let a = self.args;
        let version = original.map_or(self.version, |o| o.version);
        let encrypted = a.header_encrypt.is_some() || original.is_some_and(|o| o.encrypted);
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
        // Preserve validation of explicitly unsupported switches on creation,
        // but do not replay modern defaults into a legacy rebuild.
        if original.is_none() || version.is_rar50_plus() {
            let automatic =
                !a.no_quick_open && !a.quick_open && !encrypted && version.is_rar50_plus();
            opts = opts
                .blake2(a.blake2)
                .quick_open(a.quick_open && !a.no_quick_open)
                .quick_open_automatic(a.quick_open_auto || automatic);
            if original.is_some() && encrypted {
                opts = opts.quick_open(false).quick_open_automatic(false);
            }
            if let Some(size) = self.dictionary {
                opts = opts.dictionary_size(size);
            }
        }
        if version.is_rar50_plus() {
            opts = opts.estimated_size(estimate.max(1));
            if self.misc.saves_archive_metadata() {
                opts = opts.archive_origin_base(self.origin_name(staged, original));
            }
        }
        if let Some(bits) = self.rar4_bits
            && version.is_rar15_to40()
        {
            opts = opts.rar4_dictionary_bits(bits);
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
        let recovery = match (a.recovery_percent, a.recovery_sectors) {
            (Some(p), _) => Some(RecoveryRecord::Percent(p)),
            (_, Some(n)) if version.is_rar15_to40() => Some(RecoveryRecord::Sectors(n)),
            (_, Some(n)) => Some(RecoveryRecord::Percent(
                u8::try_from(n).map_err(|_| format!("invalid recovery percent: -rr{n}"))?,
            )),
            _ => original.and_then(|o| o.recovery),
        };
        opts = match recovery {
            Some(RecoveryRecord::Percent(p)) => opts.recovery_percent(p),
            Some(RecoveryRecord::Sectors(n)) => opts.recovery_sectors(n),
            None => opts,
        };
        Ok(match a.recovery_volumes {
            Some(RecoveryVolumes::Count(n)) => opts.recovery_volume_count(n),
            Some(RecoveryVolumes::Percent(p)) => opts.recovery_volumes_percent(p),
            None => match original.map_or(0, |o| o.recovery_count) {
                0 => opts,
                n => opts.recovery_volume_count(u32::try_from(n).unwrap_or(u32::MAX)),
            },
        })
    }
}
