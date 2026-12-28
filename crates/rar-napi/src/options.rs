//! Option mapping: JS-facing option structs validate and convert onto
//! the rar-rs typed option structs.

use napi::bindgen_prelude::*;

use crate::{
  AppendArchiveOptions, CreateArchiveOptions, ExtractArchiveOptions, ExtractMemberOptions,
};

pub(crate) const JS_MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

// ── Conversions from the JS-facing option structs to the rar-rs library
// structs, so each field mapping lives in one place next to its struct.

pub(crate) fn checked_js_integer(value: f64, field: &str, min: u64, max: u64) -> Result<u64> {
  if !value.is_finite() || value.fract() != 0.0 || value.abs() > JS_MAX_SAFE_INTEGER {
    return Err(Error::new(
      Status::InvalidArg,
      format!("`{field}` must be a safe integer"),
    ));
  }
  if value < min as f64 || value > max as f64 {
    return Err(Error::new(
      Status::InvalidArg,
      format!("`{field}` must be in the range {min}..={max}"),
    ));
  }
  Ok(value as u64)
}

pub(crate) fn checked_optional_js_integer(
  value: Option<f64>,
  field: &str,
  min: u64,
  max: u64,
) -> Result<Option<u64>> {
  value
    .map(|value| checked_js_integer(value, field, min, max))
    .transpose()
}

/// Like [`checked_optional_js_integer`], but for a `usize` field. A value
/// above `usize::MAX` (possible on a 32-bit target) is an argument error
/// instead of silently clamping to a different number than the caller asked
/// for.
pub(crate) fn checked_optional_js_usize(value: Option<f64>, field: &str) -> Result<Option<usize>> {
  checked_optional_js_integer(value, field, 0, JS_MAX_SAFE_INTEGER as u64)?
    .map(|value| {
      usize::try_from(value).map_err(|_| {
        Error::new(
          Status::InvalidArg,
          format!("`{field}` is too large for this platform"),
        )
      })
    })
    .transpose()
}

/// Fill one optional builder field without repeating a five-line `if let`
/// for every option.
trait WriterOptionsExt: Sized {
  fn apply_if_some<T>(self, value: Option<T>, apply: impl FnOnce(Self, T) -> Self) -> Self {
    match value {
      Some(value) => apply(self, value),
      None => self,
    }
  }
}

impl WriterOptionsExt for rar_rs::WriterOptions {}

impl CreateArchiveOptions {
  pub(crate) fn level(&self) -> Result<u8> {
    checked_js_integer(self.level.unwrap_or(3.0), "level", 0, 5).map(|value| value as u8)
  }

  pub(crate) fn max_total_bytes(&self) -> Result<Option<u64>> {
    checked_optional_js_integer(
      self.max_total_bytes,
      "maxTotalBytes",
      0,
      JS_MAX_SAFE_INTEGER as u64,
    )
  }

  /// Build the library writer options. The password is passed in separately
  /// because the task takes it out of this struct at construction, so the
  /// buffer it lives in is wiped when the task ends.
  pub(crate) fn to_writer_options(
    &self,
    password: Option<&rar_rs::Password>,
  ) -> Result<rar_rs::WriterOptions> {
    // WinRAR documents `-rr`/`-rv` as a 0-100 percentage. The library writes
    // the stored byte verbatim (its own contract is deliberately lenient),
    // so the binding is where a JS caller's 101 becomes an argument error
    // instead of an archive the official tools misread.
    let recovery_percent =
      checked_optional_js_integer(self.recovery_percent, "recoveryPercent", 0, 100)?
        .filter(|&value| value != 0)
        .map(|value| value as u8);
    let recovery_sectors =
      checked_optional_js_integer(self.recovery_sectors, "recoverySectors", 0, u32::MAX as u64)?
        .filter(|&value| value != 0)
        .map(|value| value as u32);
    let recovery_volume_count = checked_optional_js_integer(
      self.recovery_volume_count,
      "recoveryVolumeCount",
      0,
      u32::MAX as u64,
    )?
    .filter(|&value| value != 0)
    .map(|value| value as u32);
    let recovery_volumes_percent = checked_optional_js_integer(
      self.recovery_volumes_percent,
      "recoveryVolumesPercent",
      0,
      100,
    )?
    .filter(|&value| value != 0)
    .map(|value| value as u8);
    let volume_size = checked_optional_js_integer(
      self.volume_size,
      "volumeSize",
      1,
      JS_MAX_SAFE_INTEGER as u64,
    )?;
    let threads = checked_optional_js_usize(self.threads, "threads")?;
    let kdf_strength = checked_optional_js_integer(
      self.kdf_strength,
      "kdfStrength",
      0,
      rar_rs::MAX_KDF_STRENGTH as u64,
    )?
    .map(|value| value as u8);
    let format = self.format.as_deref().unwrap_or("rar5");
    let compression = match format {
      "rar5" => None,
      "rar7" => Some(rar_rs::ArchiveVersion::V70),
      "rar4" => Some(rar_rs::ArchiveVersion::V29),
      "rar2" => Some(rar_rs::ArchiveVersion::V20),
      "rar15" => Some(rar_rs::ArchiveVersion::V15),
      "rar13" => Some(rar_rs::ArchiveVersion::V14),
      other => {
        return Err(Error::new(
          Status::InvalidArg,
          format!("unknown format: `{other}` (expected rar5, rar7, rar4, rar2, rar15, or rar13)"),
        ));
      }
    };
    let dictionary = match self.dict_size.as_deref() {
      Some(_) if format == "rar4" || format == "rar2" || format == "rar15" || format == "rar13" => {
        return Err(Error::new(
          Status::InvalidArg,
          "RAR4 archives do not support configurable dictionary sizes",
        ));
      }
      Some(s) => {
        // `rar7` may use any byte dictionary (like `-ma7`), including
        // non-power-of-two sizes through 4 GiB; `rar5` keeps the strict
        // power-of-two rule because a plain v50 log has no way to carry
        // them.
        let parsed = if format == "rar7" {
          rar_rs::parse_dict_size(s)
            .or_else(|| rar_rs::parse_dict_bytes(s).map(|bytes| (None, Some(bytes))))
            .ok_or_else(|| Error::new(Status::InvalidArg, format!("invalid dictionary size: {s}")))
        } else {
          parse_dict_size(s)
        };
        Some(dictionary_from_parsed(parsed?)?)
      }
      None => None,
    };
    let solid_mode = match self.solid_reset.as_deref() {
      None | Some("") => None,
      Some("continuous") => Some(rar_rs::SolidMode::Continuous),
      Some("volume") => Some(rar_rs::SolidMode::PerVolume),
      Some("extension") => Some(rar_rs::SolidMode::PerExtension),
      Some(other) => {
        return Err(Error::new(
          Status::InvalidArg,
          format!("unknown solidReset: `{other}` (expected continuous, volume, or extension)"),
        ));
      }
    };
    let solid_mode = solid_mode.unwrap_or(if self.solid.unwrap_or(false) {
      rar_rs::SolidMode::Continuous
    } else {
      rar_rs::SolidMode::Disabled
    });
    let opts = rar_rs::WriterOptions::new()
      .solid_mode(solid_mode)
      .quick_open(self.quick_open.unwrap_or(false))
      .old_numbering(self.old_numbering.unwrap_or(false))
      .blake2(self.blake2.unwrap_or(false))
      .encrypt_headers(self.encrypt_headers.unwrap_or(false))
      .save_ctime(self.save_ctime.unwrap_or(false))
      .save_atime(self.save_atime.unwrap_or(false))
      .save_mtime(self.save_mtime.unwrap_or(true))
      .time_precision(if self.time_precision_seconds.unwrap_or(false) {
        rar_rs::TimePrecision::Seconds
      } else {
        rar_rs::TimePrecision::Nanoseconds
      })
      .save_owner(self.save_owner.unwrap_or(false))
      .save_streams(self.save_streams.unwrap_or(false));
    let opts = opts.apply_if_some(password.filter(|pw| !pw.is_empty()), |opts, pw| {
      opts.password(pw)
    });
    let opts = opts.apply_if_some(kdf_strength, |opts, value| opts.kdf_strength(value));
    let opts = opts.apply_if_some(recovery_percent, |opts, value| opts.recovery_percent(value));
    let opts = opts.apply_if_some(recovery_sectors, |opts, value| opts.recovery_sectors(value));
    let opts = opts.apply_if_some(recovery_volume_count, |opts, value| {
      opts.recovery_volume_count(value)
    });
    let opts = opts.apply_if_some(recovery_volumes_percent, |opts, value| {
      opts.recovery_volumes_percent(value)
    });
    let opts = opts.apply_if_some(volume_size, |opts, value| opts.volume_size(value));
    let opts = opts.apply_if_some(dictionary, |opts, value| opts.dictionary_size(value));
    let opts = opts.apply_if_some(compression, |opts, value| opts.compression(value));
    let opts = opts.apply_if_some(threads, |opts, threads| {
      opts.thread_count(rar_rs::ThreadCount::from(threads))
    });
    Ok(opts)
  }
}

impl AppendArchiveOptions {
  pub(crate) fn level(&self) -> Result<u8> {
    checked_js_integer(self.level.unwrap_or(3.0), "level", 0, 5).map(|value| value as u8)
  }
}

impl ExtractArchiveOptions {
  /// `max_dict_size`: None (unset) keeps the WinRAR-style 4 GiB default
  /// cap; Some(0) means unlimited; other values raise/lower the cap.
  pub(crate) fn to_extract_options(&self) -> Result<rar_rs::ExtractOptions> {
    let max_dict_size = match checked_optional_js_integer(
      self.max_dict_size,
      "maxDictSize",
      0,
      JS_MAX_SAFE_INTEGER as u64,
    )? {
      None => Some(rar_rs::ExtractOptions::DEFAULT_MAX_DICT_SIZE),
      Some(0) => None,
      Some(value) => Some(value),
    };
    // Same encoding as `maxDictSize`: unset keeps the default ceiling,
    // 0 removes it.
    let max_metadata_bytes = match checked_optional_js_integer(
      self.max_metadata_bytes,
      "maxMetadataBytes",
      0,
      JS_MAX_SAFE_INTEGER as u64,
    )? {
      None => Some(rar_rs::ExtractOptions::DEFAULT_MAX_METADATA_BYTES),
      Some(0) => None,
      Some(value) => Some(value),
    };
    // Unset keeps the library's safe defaults (4 GiB per member, 32 GiB per
    // run); 0 removes the cap for trusted archives.
    let max_unpacked_bytes = match checked_optional_js_integer(
      self.max_unpacked_bytes,
      "maxUnpackedBytes",
      0,
      JS_MAX_SAFE_INTEGER as u64,
    )? {
      None => Some(rar_rs::ExtractOptions::DEFAULT_MAX_UNPACKED_BYTES),
      Some(0) => None,
      Some(value) => Some(value),
    };
    let max_total_unpacked_bytes = match checked_optional_js_integer(
      self.max_total_unpacked_bytes,
      "maxTotalUnpackedBytes",
      0,
      JS_MAX_SAFE_INTEGER as u64,
    )? {
      None => Some(rar_rs::ExtractOptions::DEFAULT_MAX_TOTAL_UNPACKED_BYTES),
      Some(0) => None,
      Some(value) => Some(value),
    };
    let threads = checked_optional_js_usize(self.threads, "threads")?;
    let mut options = rar_rs::ExtractOptions::new()
      .path_layout(if self.flat.unwrap_or(false) {
        rar_rs::PathLayout::Flat
      } else {
        rar_rs::PathLayout::Preserve
      })
      .max_unpacked_bytes(max_unpacked_bytes)
      .max_total_unpacked_bytes(max_total_unpacked_bytes)
      .max_dict_size(max_dict_size)
      .max_kdf_strength(rar_rs::MAX_KDF_STRENGTH)
      .max_metadata_bytes(max_metadata_bytes)
      .keep_broken(self.keep_broken.unwrap_or(false))
      .set_mtime(true)
      .set_creation_time(self.set_creation_time.unwrap_or(false))
      .set_access_time(self.set_access_time.unwrap_or(false))
      .skip_links(self.skip_links.unwrap_or(false))
      .allow_unsafe_links(self.allow_unsafe_links.unwrap_or(false))
      .allow_incompatible_names(self.allow_incompatible_names.unwrap_or(false))
      .file_version_suffix(self.file_version_suffix.unwrap_or(false))
      .strip_path_prefix(None)
      .error_policy(if self.collect_errors.unwrap_or(false) {
        rar_rs::ExtractErrorPolicy::Collect
      } else {
        rar_rs::ExtractErrorPolicy::Abort
      })
      .ignore_attributes(false);
    if let Some(threads) = threads {
      options = options.thread_count(rar_rs::ThreadCount::from(threads));
    }
    // The binding is non-interactive: never prompt for overwrites.
    let policy = if self.skip_existing.unwrap_or(false) {
      rar_rs::ExistingFilePolicy::Skip
    } else if self.auto_rename.unwrap_or(false) {
      rar_rs::ExistingFilePolicy::Rename
    } else if self.update.unwrap_or(false) {
      rar_rs::ExistingFilePolicy::Update
    } else if self.freshen.unwrap_or(false) {
      rar_rs::ExistingFilePolicy::Freshen
    } else {
      rar_rs::ExistingFilePolicy::Overwrite
    };
    options = options.existing_files(policy);
    Ok(options)
  }
}

impl ExtractMemberOptions {
  /// `max_unpacked_bytes` / `max_total_unpacked_bytes`: unset keeps the
  /// library's safe defaults (4 GiB per member, 32 GiB per run); Some(0)
  /// removes the corresponding cap for trusted archives.
  pub(crate) fn to_extract_options(&self) -> Result<rar_rs::ExtractOptions> {
    let max_unpacked_bytes = match checked_optional_js_integer(
      self.max_unpacked_bytes,
      "maxUnpackedBytes",
      0,
      JS_MAX_SAFE_INTEGER as u64,
    )? {
      None => Some(rar_rs::ExtractOptions::DEFAULT_MAX_UNPACKED_BYTES),
      Some(0) => None,
      Some(value) => Some(value),
    };
    let max_total_unpacked_bytes = match checked_optional_js_integer(
      self.max_total_unpacked_bytes,
      "maxTotalUnpackedBytes",
      0,
      JS_MAX_SAFE_INTEGER as u64,
    )? {
      None => Some(rar_rs::ExtractOptions::DEFAULT_MAX_TOTAL_UNPACKED_BYTES),
      Some(0) => None,
      Some(value) => Some(value),
    };
    Ok(
      rar_rs::ExtractOptions::new()
        .max_unpacked_bytes(max_unpacked_bytes)
        .max_total_unpacked_bytes(max_total_unpacked_bytes),
    )
  }
}

/// Parse a WinRAR-style dictionary size (`-md<size>[k|m|g]`, no unit =
/// MiB) into the two `CreateOptions` fields: values up to 4 GiB must be
/// powers of two (RAR5 dict log), anything above is accepted as-is and
/// selects RAR7 (v70) with an actual byte size.
pub(crate) fn parse_dict_size(s: &str) -> Result<(Option<u8>, Option<u64>)> {
  rar_rs::parse_dict_size(s)
    .ok_or_else(|| Error::new(Status::InvalidArg, format!("invalid dictionary size: {s}")))
}

/// Resolve a parsed `(dict log, byte count)` pair into a `DictionarySize`: the
/// log (128 KiB units) supplies the byte count when only a log was given.
/// Shared by the create and append paths, which parse the spec the same way.
pub(crate) fn dictionary_from_parsed(
  parsed: (Option<u8>, Option<u64>),
) -> Result<rar_rs::DictionarySize> {
  let (dict_log, dict_bytes) = parsed;
  let bytes = dict_bytes
    .or_else(|| dict_log.map(|log| (128u64 * 1024) << log))
    .expect("dictionary parse returns a log or a byte count");
  rar_rs::DictionarySize::try_from(bytes).map_err(|err| {
    Error::new(
      Status::InvalidArg,
      format!("invalid dictionary size: {err}"),
    )
  })
}
