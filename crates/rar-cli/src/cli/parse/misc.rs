//! Shared clap flags and conversion of extraction-specific option values.

use super::{SizeSyntax, parse_size};
use clap::Args;

/// Lower-value WinRAR switches accepted for CLI parity. Most are no-ops
/// in this implementation (platform-specific or informational); a few
/// are wired in `rar`/`unrar`:
/// - `owner` (`-ow`): save owner/group on Unix (numeric ids)
/// - `ts_preserve` (`-tsp`): restore source access times on Unix
/// - `log_errors` (`-ilog`): append errors to a log file
#[derive(Args, Default)]
pub struct MiscSwitches {
    /// Message detail flags (`-idc`/`-idd`/`-idn`/`-idp`; accepted,
    /// `-idq` is the only effective message switch here)
    #[arg(global = true, long = "id", value_name = "FLAG", action = clap::ArgAction::Append)]
    #[allow(dead_code)]
    pub id_flags: Vec<String>,
    /// Clear the Archive attribute after archiving (`-ac`; Windows-only)
    #[arg(global = true, long = "clear-attr")]
    #[allow(dead_code)]
    pub clear_attr: bool,
    /// Ignore file attributes (`-ai`; we never set them on extract)
    #[arg(global = true, long = "ignore-attr")]
    #[allow(dead_code)]
    pub ignore_attr: bool,
    /// Exclude/include attribute masks (`-e[+]<attr>`, repeatable)
    #[arg(
        global = true,
        long = "exclude-attrs",
        value_name = "MASK",
        action = clap::ArgAction::Append
    )]
    pub exclude_attrs: Vec<String>,
    /// Skip encrypted members instead of stopping (`-mes`)
    #[arg(global = true, long = "skip-encrypted")]
    pub skip_encrypted: bool,
    /// Save NTFS streams (`-os`; Windows-only)
    #[arg(global = true, long = "save-streams")]
    pub save_streams: bool,
    /// Only add files with the Archive attribute set (`-ao`; Windows-only,
    /// accepted)
    #[arg(global = true, long = "archive-attr")]
    #[allow(dead_code)]
    pub archive_attr: bool,
    /// Set the NTFS Compressed attribute on extracted files (`-oc`;
    /// Windows-only, accepted)
    #[arg(global = true, long = "ntfs-compressed")]
    #[allow(dead_code)]
    pub ntfs_compressed: bool,
    /// Use large memory pages (`-mlp`; accepted)
    #[arg(global = true, long = "large-pages")]
    #[allow(dead_code)]
    pub large_pages: bool,
    /// Open shared files (`-dh`; accepted)
    #[arg(global = true, long = "shared-files")]
    #[allow(dead_code)]
    pub shared_files: bool,
    /// Charset for list files (`-sc<charset>l`; accepted)
    #[arg(
        global = true,
        long = "charset",
        value_name = "SET",
        overrides_with = "charset"
    )]
    #[allow(dead_code)]
    pub charset: Option<String>,
    /// Use CRC32 hash records (`-htc`; the default, accepted on every
    /// command like WinRAR)
    #[arg(global = true, long = "hash-crc")]
    #[allow(dead_code)]
    pub hash_crc: bool,
    /// Disable / enable `@listfile` processing (`-@` / `-@+`)
    #[arg(
        global = true,
        long = "list-files",
        value_name = "+",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "",
        overrides_with = "list_files"
    )]
    pub list_files: Option<String>,
    /// Exclude mask (repeatable, like `-x<mask>`); global, as in WinRAR
    #[arg(
        global = true,
        long = "exclude",
        value_name = "MASK",
        action = clap::ArgAction::Append
    )]
    pub exclude_masks: Vec<String>,
    /// Include mask (repeatable, like `-n<mask>`); global, as in WinRAR
    #[arg(
        global = true,
        long = "include",
        value_name = "MASK",
        action = clap::ArgAction::Append
    )]
    pub include_masks: Vec<String>,
    /// Exclude masks read from a list file (repeatable, like `-x@listfile`)
    #[arg(
        global = true,
        long = "exclude-list",
        value_name = "FILE",
        action = clap::ArgAction::Append
    )]
    pub exclude_list_files: Vec<String>,
    /// Include masks read from a list file (repeatable, like `-n@listfile`)
    #[arg(
        global = true,
        long = "include-list",
        value_name = "FILE",
        action = clap::ArgAction::Append
    )]
    pub include_list_files: Vec<String>,
    /// Allow potentially incompatible names (`-oni`; Windows-only)
    #[arg(global = true, long = "allow-names")]
    #[allow(dead_code)]
    pub allow_names: bool,
    /// Task priority and sleep (`-ri<P>[:<S>]`; Windows-only)
    #[arg(
        global = true,
        long = "priority",
        value_name = "P[:S]",
        overrides_with = "priority"
    )]
    #[allow(dead_code)]
    pub priority: Option<String>,
    /// Pause before each volume (`-vp`; no interactive prompts here)
    #[arg(global = true, long = "pause-volumes")]
    #[allow(dead_code)]
    pub pause_volumes: bool,
    /// Bare `-v`: volume-size autodetection on create (a fixed disk yields a
    /// single archive, which is what we do) and "list every volume" on
    /// `l`/`v`.
    #[arg(global = true, long = "auto-volumes")]
    pub auto_volumes: bool,
    /// Abort a long operation once this many seconds have elapsed
    /// (`-limt<sec>`; WinRAR reports exit 15).
    #[arg(global = true, long = "time-limit", value_name = "SEC")]
    pub time_limit: Option<u64>,
    /// Abort extraction once cumulative bytes written to disk would exceed
    /// SIZE (`-limd<size>`; WinRAR reports exit 15; `0` or bare removes the
    /// limit)
    #[arg(global = true, long = "disk-write-limit", value_name = "SIZE", value_parser = |s: &str| parse_size(s, SizeSyntax::WinRarLimit))]
    pub disk_write_limit: Option<u64>,
    /// Abort extraction when a compressed member's decoding dictionary
    /// exceeds SIZE (`-limm<size>`; WinRAR reports exit 15; `0` or bare
    /// removes the limit)
    #[arg(global = true, long = "memory-limit", value_name = "SIZE", value_parser = |s: &str| parse_size(s, SizeSyntax::WinRarLimit))]
    pub memory_limit: Option<u64>,
    /// Erase disk contents before creating volume (`-vd`; removable
    /// media only, never touched)
    #[arg(global = true, long = "erase-disk")]
    #[allow(dead_code)]
    pub erase_disk: bool,
    /// Save identical files as references (`-oi[0-4][:<minsize>]`; create
    /// side; accepted as a no-op on extraction)
    #[arg(global = true, long = "identical", value_name = "OPTS", num_args = 0..=1, default_missing_value = "", require_equals = true, overrides_with = "identical")]
    pub identical: Option<String>,
    /// Propagate Mark of the Web from the archive to extracted files
    /// (`-om[-|1][=ext;ext]`; Windows only)
    #[arg(global = true, long = "mark-web", value_name = "OPTS", num_args = 0..=1, default_missing_value = "", require_equals = true, overrides_with = "mark_web")]
    pub mark_web: Option<String>,
    /// Encryption parameters (`-me<par>`; accepted)
    #[arg(
        global = true,
        long = "me",
        value_name = "PAR",
        overrides_with = "me_params"
    )]
    #[allow(dead_code)]
    pub me_params: Option<String>,
    /// Skip symbolic links when archiving or extracting (`-ol-`)
    #[arg(global = true, long = "skip-links")]
    pub skip_links: bool,
    /// Extract links with dangerous targets as-is (`-ola`; disables the
    /// link safety checks)
    #[arg(global = true, long = "unsafe-links")]
    pub unsafe_links: bool,
    /// Freshen files (`-f`; `a -f` is equivalent to the `f` command)
    #[arg(global = true, long = "freshen")]
    pub freshen: bool,
    /// Update files (`-u`; `a -u` is equivalent to the `u` command)
    #[arg(global = true, long = "update-files")]
    pub update_files: bool,
    /// Lock the archive (`-k`)
    #[arg(global = true, long = "lock")]
    pub lock: bool,
    /// How the solid chain splits (`-sd`/`-sv`/`-se`, also `-s=d`/`-s=v`/
    /// `-s=e`): `continuous` keeps the statistics across the whole archive,
    /// `volume` resets them at each volume boundary and `extension` resets
    /// them when the member's file extension changes. Any of them enables
    /// solid mode; `off` is the unset default (`-s`/`-s=` are the only other
    /// enablers, so a bare `-sd` must not collapse into the default).
    /// Accepted on every command, like WinRAR's parser.
    #[arg(
        global = true,
        long = "solid-reset",
        value_name = "MODE",
        default_value = "off",
        value_parser = ["off", "continuous", "volume", "extension"]
    )]
    pub solid_reset: String,
    /// Read the comment from a file (`-z<file>`; a bare `-z` reads stdin).
    /// Used by the comment and create commands, accepted and ignored
    /// elsewhere
    #[arg(global = true, long = "comment-file", value_name = "FILE")]
    #[allow(dead_code)]
    pub comment_file: Option<String>,
    /// Write archive/file names to a log file (`-log[AFPU]*[=name]`; rar
    /// only — UnRAR rejects the switch like the official one)
    #[arg(global = true, long = "log", value_name = "SPEC", action = clap::ArgAction::Append)]
    pub log_specs: Vec<String>,
    /// Archive metadata save/restore (`-am[s,r]`; accepted)
    #[arg(
        global = true,
        long = "archive-meta",
        value_name = "SPEC",
        overrides_with = "archive_meta"
    )]
    #[allow(dead_code)]
    pub archive_meta: Option<String>,
    /// Preserve the archive's original name and creation time (`-am[s]`).
    #[arg(global = true, long = "save-archive-metadata")]
    pub save_archive_metadata: bool,
    /// Rename the archive back to its saved name and time (`-amr`, `ch`).
    #[arg(global = true, long = "restore-archive-meta")]
    pub restore_archive_meta: bool,
    /// Log errors to a file (`-ilog[name]`; default `rar.log`)
    #[arg(global = true, long = "log-errors", num_args = 0..=1, default_missing_value = "", require_equals = true, overrides_with = "log_errors")]
    pub log_errors: Option<String>,
    /// File version control (`-ver[n]`; keep old versions on update)
    #[arg(global = true, long = "version-control", value_name = "N")]
    pub version_control: Option<String>,
    /// Save owner/group on Unix (`-ow`)
    #[arg(global = true, long = "owner")]
    pub owner: bool,
    /// Preserve the source files' access time when archiving (`-tsp`)
    #[arg(global = true, long = "ts-preserve")]
    pub ts_preserve: bool,
    /// Display the version and quit (`-iver`)
    #[arg(global = true, long = "version-info")]
    pub version_info: bool,
    /// Ignore the configuration file and RARINISWITCHES (`-cfg-`)
    #[arg(global = true, long = "no-config")]
    #[allow(dead_code)]
    pub no_config: bool,
    /// Send archive by email (`-ieml[.][addr]`; never performed)
    #[arg(global = true, long = "email", value_name = "ADDR")]
    #[allow(dead_code)]
    pub email: Option<String>,
    /// Turn the PC off after the operation (`-ioff[n]`; never performed)
    #[arg(global = true, long = "power-off", value_name = "N")]
    #[allow(dead_code)]
    pub power_off: Option<String>,
    /// Notification sounds (`-isnd[-]`; no sounds are played)
    #[arg(global = true, long = "sound", value_name = "FLAG")]
    #[allow(dead_code)]
    pub sound: Option<String>,
}

impl MiscSwitches {
    #[allow(dead_code)] // only the `rar` binary consumes these
    /// `-ams` (and bare `-am`) asks the writer to save the archive's
    /// original name and creation time. The legacy `--archive-meta=<spec>`
    /// spelling is kept for compatibility.
    pub fn saves_archive_metadata(&self) -> bool {
        self.save_archive_metadata || matches!(self.archive_meta.as_deref(), Some("") | Some("s"))
    }

    /// `-amr`: restore the saved name and time (`ch` only).
    #[allow(dead_code)]
    pub fn restores_archive_metadata(&self) -> bool {
        self.restore_archive_meta || matches!(self.archive_meta.as_deref(), Some("r"))
    }
}

/// Parse the normalized `--mark-web` value (`-om[-|1][=ext;ext]`), or `None`
/// when the switch is absent.
pub fn mark_web(spec: Option<&str>) -> Result<Option<rar_rs::MarkOfTheWeb>, String> {
    match spec {
        Some(spec) => parse_mark_web(spec),
        None => Ok(None),
    }
}

/// `-ver[n]` selection (see [`crate::cli::archive_ops::VersionSelection`]): absent = the
/// current version only, bare `-ver` = every version (`name;N` kept in the
/// output name), `-verN` = version `N` only under the plain name (WinRAR).
pub fn version_selection(
    spec: Option<&str>,
) -> Result<crate::cli::archive_ops::VersionSelection, String> {
    match spec {
        None => Ok(crate::cli::archive_ops::VersionSelection::Current),
        Some("") => Ok(crate::cli::archive_ops::VersionSelection::All),
        Some(value) => value
            .parse::<u64>()
            .map(crate::cli::archive_ops::VersionSelection::Only)
            .map_err(|_| format!("invalid -ver value: {value}")),
    }
}

/// Parse the normalized `--mark-web` value (`-om[-|1][=ext;ext]`).
///
/// Returns `Ok(None)` for the off form (`-om-`); the extension list, when
/// present, is lowercased and stripped of leading dots.
pub fn parse_mark_web(spec: &str) -> Result<Option<rar_rs::MarkOfTheWeb>, String> {
    let (flags, list) = match spec.split_once('=') {
        Some((flags, list)) => (flags, Some(list)),
        None => (spec, None),
    };
    let all_fields = match flags {
        "" => false,
        "1" => true,
        "-" => return Ok(None),
        other => return Err(format!("Unknown option: om{other}")),
    };
    let extensions = list.and_then(|list| {
        let extensions: Vec<String> = list
            .split(';')
            .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|ext| !ext.is_empty())
            .collect();
        (!extensions.is_empty()).then_some(extensions)
    });
    let mark = rar_rs::MarkOfTheWeb {
        all_fields,
        extensions,
    };
    Ok(Some(mark))
}
