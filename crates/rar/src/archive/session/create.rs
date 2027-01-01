//! Archive creation and append constructors for the private `RarArchive` session.

use super::*;

impl RarArchive {
    /// Create a new RAR archive with explicit options (overwrites an
    /// existing file).
    ///
    /// This is the full-featured constructor: `solid`, `quick_open` and
    /// `blake2` options can be combined with passwords, header encryption,
    /// recovery records and volume sizes.
    ///
    /// The archive data is staged in a temporary sibling file and moved to
    /// `path` only when [`Self::close`] succeeds, so an aborted or failed
    /// write never leaves a partial archive at `path`.
    pub(crate) fn create_with_options(
        path: impl AsRef<Path>,
        opts: crate::options::CreateOptions,
    ) -> RarResult<Self> {
        Self::create_prefixed(path.as_ref(), opts, None)
    }

    pub(crate) fn create_prefixed(
        path: &Path,
        opts: crate::options::CreateOptions,
        prefix: Option<(std::fs::File, u64)>,
    ) -> RarResult<Self> {
        let path = path.to_path_buf();
        // Legacy parity has no length table. It needs a readable ENDARC,
        // and extending only the SFX volume would make official repair pad
        // middle parts to its length. This applies to deferred parity too.
        if opts.compression.is_rar15_to40()
            && opts.recovery_volumes.is_some()
            && let Some((_, len)) = &prefix
        {
            if opts.encrypt_headers || opts.compression.to_unp_ver().is_none_or(|v| v < 29) {
                return Err(RarError::invalid_option(
                    "legacy SFX recovery volumes require RAR4 with plaintext headers; use -p instead of -hp or select RAR5",
                ));
            }
            if opts
                .volume_size
                .is_some_and(|limit| len.saturating_add(512) > limit)
            {
                return Err(RarError::invalid_option(
                    "RAR4 recovery volumes require enough first-volume space for the SFX module and headers",
                ));
            }
        }
        let mut archive = Self::new_with_options(path.clone(), opts)?;
        if let Err(error) = archive.open_write(prefix) {
            archive.abort();
            return Err(with_io_path("create", &path, error));
        }
        Ok(archive)
    }

    /// Create an archive writing into a caller-provided seekable sink
    /// (test seam; `Cursor<Vec<u8>>` gives an in-memory archive). The sink
    /// can be recovered with [`Self::finish_into_sink`] after closing.
    #[cfg(test)]
    pub(crate) fn create_with_sink(
        path: PathBuf,
        opts: crate::options::CreateOptions,
        sink: Box<dyn ArchiveStream>,
    ) -> RarResult<Self> {
        if opts.volume_size.is_some() {
            return Err(RarError::unsupported(
                "in-memory sinks are single-volume only",
            ));
        }
        if opts.compression.is_rar13() {
            return Err(RarError::unsupported(
                "in-memory sinks are not supported for RAR 1.3/1.4 archives",
            ));
        }
        if opts.recovery_volumes.is_some() {
            return Err(RarError::unsupported(
                "recovery volumes require files on disk",
            ));
        }
        let mut archive = Self::new_with_options(path, opts)?;
        archive.stream = Some(sink);
        archive.write_signature()?;
        archive.write_archive_encryption_header_if_needed()?;
        archive.write_archive_header()?;
        Ok(archive)
    }

    /// Validate options and build the archive state (without opening the
    /// stream).
    pub(crate) fn new_with_options(
        path: PathBuf,
        mut opts: crate::options::CreateOptions,
    ) -> RarResult<Self> {
        // Zero asks for no record at all: WinRAR prints "Adjusting rr0% value
        // to 0" and stores nothing, while both records have a floor (one RAR5
        // shard, two RAR4 sectors), so a stored 0 would otherwise write a
        // record nobody asked for — or fail the RAR5 close on a zero shard
        // count. Normalized once here so every read of these fields below
        // (option validation, the record itself, the volume budget) agrees.
        opts.recovery = match opts.recovery {
            crate::options::RecoveryRecordChoice::Percent(0)
            | crate::options::RecoveryRecordChoice::Sectors(0) => {
                crate::options::RecoveryRecordChoice::None
            }
            choice => choice,
        };
        opts.password = opts.password.filter(|password| !password.is_empty());
        opts.validate()?;
        let is_rar4 = opts.compression.is_rar15_to40();
        let is_rar13 = opts.compression.is_rar13();
        // Family-specific policy (options a container cannot express) is
        // validated through the one seam both write surfaces share, so this
        // layer carries no duplicated rule set and reports the same
        // `InvalidOption` the typed `WriterOptions` surface does.
        crate::archive::session::write::validate_write_options(
            opts.compression,
            &crate::archive::session::write::WriteOptionFlags::from_create(&opts),
        )?;
        // Header encryption is supported for multi-volume archives: every
        // volume starts with the plaintext encryption header and all
        // subsequent blocks are `[IV][AES-256-CBC header]` (WinRAR -hp
        // convention). `validate` still rejects header encryption without a
        // password, a zero volume size, and recovery volumes without a volume
        // size. Quick-open combines with both volumes and header encryption:
        // each volume's QO record is sealed under the archive key.
        // Automatic mode still reserves the locator, so it turns the "quick
        // open is on" switch on too and only gates the record itself.
        let quick_open = opts.quick_open.reserves_locator();
        let quick_open_auto = opts.quick_open.is_automatic();
        // WinRAR sizes the locator's offset fields from an estimate of the
        // archive's input size — the sum of the member sizes, measured against
        // 6.23: a 600-byte input still gets 4-byte fields when it compresses to
        // 103 bytes, a 100 000-byte input gets 5 when it compresses to 161, and
        // a 200 000-byte input split into 20 KiB volumes still gets 5 (the
        // volume size, which would say 4, plays no part). Callers hand the
        // total over as [`CreateOptions::estimated_size`].
        let offset_width = opts
            .estimated_size
            .map(crate::format::rar5::headers::locator::locator_offset_width);

        let archive = RarArchive {
            path,
            edit_commit: Default::default(),
            entries: crate::engine::Catalog::new(),
            sfx_offset: 0,
            family: if is_rar13 {
                crate::detect::ArchiveFamily::Rar13To14
            } else if is_rar4 {
                crate::detect::ArchiveFamily::Rar15To40
            } else {
                crate::detect::ArchiveFamily::Rar5Plus
            },
            archive_solid: false,
            stream: None,
            password: opts.password,
            header_encryption: opts.encrypt_headers,
            kdf_strength: opts.kdf_strength,
            archive_encr: None,
            archive_keys: None,
            recovery_percent: opts.recovery.percent(),
            recovery_sectors: opts.recovery.sectors(),
            recovery_volumes_percent: opts.recovery_volumes.percent(),
            recovery_volumes_count: opts.recovery_volumes.count(),
            cancel: None,
            volume_paths: Vec::new(),
            progress: None,
            progress_member: 0,
            volume_start: None,
            session: Session::create(WriteState {
                solid: SolidChain {
                    mode: opts.solid.is_solid(),
                    reset: match opts.solid {
                        crate::options::compression::SolidMode::PerVolume => {
                            crate::options::SolidReset::PerVolume
                        }
                        crate::options::compression::SolidMode::PerExtension => {
                            crate::options::SolidReset::PerExtension
                        }
                        crate::options::compression::SolidMode::Disabled
                        | crate::options::compression::SolidMode::Continuous => {
                            crate::options::SolidReset::Continuous
                        }
                    },
                    last_ext: None,
                    encoder_state: None,
                    chain_dict: None,
                    rar4_encoder: None,
                    legacy_encoder: None,
                    rar4_unp_ver: if is_rar4 {
                        opts.compression.to_unp_ver().unwrap_or(29)
                    } else {
                        0
                    },
                    rar4_run_has_member: false,
                    rar4_dict_bits: None,
                    rar4_dict_bits_cap: opts.rar4_dict_bits,
                },
                rar4: Rar4Append::default(),
                compression: CompressionSettings {
                    threads: opts.threads,
                    dict_size_log: opts.dict_size_log,
                    dict_size_bytes: opts.dict_size_bytes,
                    force_v70: opts.force_v70,
                    dict_basis: None,
                    filters: opts.filters,
                },
                meta: MetadataSettings {
                    ctime: opts.save_ctime,
                    atime: opts.save_atime,
                    mtime: opts.save_mtime,
                    owner: opts.save_owner,
                    streams: opts.save_streams,
                    ignore_attributes: opts.ignore_attributes,
                    save_archive_metadata: opts.save_archive_metadata,
                    archive_metadata_time: opts.archive_metadata_time,
                    archive_metadata_base: opts.archive_metadata_base,
                    time_precision_seconds: opts.time_precision
                        == crate::options::TimePrecision::Seconds,
                    blake2: opts.blake2,
                },
                locator: LocatorState {
                    quick_open,
                    quick_open_auto,
                    quick_open_hit: false,
                    volume_data_run: 0,
                    offset_width,
                    quick_open_entries: Vec::new(),
                    qo_offset_field_pos: None,
                    main_header_start: None,
                    rr_offset_field_pos: None,
                },
                output: OutputState {
                    pending: None,
                    volume_size: opts.volume_sizes.first().copied().or(opts.volume_size),
                    volume_sizes: opts.volume_sizes.clone(),
                    recovery_ratio: None,
                    old_numbering: opts.old_numbering,
                    demote_single_volume: opts.demote_single_volume,
                    current_volume: 0,
                    bytes_written: 0,
                    rar13_header_pending: false,
                    rar13_tail_patch: None,
                    legacy_tail_patch: None,
                },
                append_volume_size: None,
            }),
        };
        Ok(archive)
    }

    // ── Progress ──────────────────────────────────────────────────────────
}
