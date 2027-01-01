//! Internal read/decode and extraction plans projected once from the public
//! option builders. Decode paths take `&DecodeSpec`; destination extraction
//! takes `&ExtractPlan` and per-run state lives in `ExtractRun`.

use super::{
    ExistingFilePolicy, ExtractErrorPolicy, ExtractOptions, Hooks, MarkOfTheWeb, PathLayout,
    ReadLimits, ReadOptions, ThreadCount,
};

/// Validated, call-local policy for decoding/verifying a member.
#[derive(Clone)]
pub(crate) struct DecodeSpec {
    pub(crate) limits: ReadLimits,
    pub(crate) allow_truncated: bool,
    #[cfg_attr(not(feature = "parallel"), allow(dead_code))]
    pub(crate) threads: Option<ThreadCount>,
    pub(crate) hooks: Hooks,
}

impl Default for DecodeSpec {
    fn default() -> Self {
        Self::from_read_options(&ReadOptions::default())
    }
}

impl DecodeSpec {
    /// Project read options into the decode policy.
    pub(crate) fn from_read_options(options: &ReadOptions) -> Self {
        Self {
            limits: options.limits.clone(),
            allow_truncated: options.allow_truncated,
            threads: options.threads,
            hooks: options.hooks.clone(),
        }
    }

    /// Project extraction options into the decode-only subset.
    pub(crate) fn from_extract_options(options: &ExtractOptions) -> Self {
        Self {
            limits: options.limits.clone(),
            allow_truncated: options.keep_broken,
            threads: options.threads,
            hooks: options.hooks.clone(),
        }
    }

    /// The effective service-payload ceiling; `None` means unbounded.
    pub(crate) fn metadata_limit(&self) -> u64 {
        self.limits.metadata_limit()
    }

    /// Maximum packed bytes accepted when a payload is aggregated in memory.
    pub(crate) fn max_packed_bytes(&self) -> u64 {
        ReadLimits::max_packed_bytes(&self.limits)
    }

    /// Maximum packed bytes accepted by the truly streaming STORE path.
    pub(crate) fn max_stream_packed_bytes(&self) -> u64 {
        ReadLimits::max_stream_packed_bytes(&self.limits)
    }
}

/// Validated, call-local policy for extracting members to disk.
#[derive(Clone)]
pub(crate) struct ExtractPlan {
    pub(crate) decode: DecodeSpec,
    pub(crate) safe_paths: bool,
    pub(crate) allow_incompatible_names: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) mark_web: Option<MarkOfTheWeb>,
    pub(crate) path_layout: PathLayout,
    pub(crate) existing_files: ExistingFilePolicy,
    pub(crate) set_mtime: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) set_creation_time: bool,
    pub(crate) set_access_time: bool,
    pub(crate) skip_links: bool,
    #[cfg_attr(not(any(unix, windows)), allow(dead_code))]
    pub(crate) allow_unsafe_links: bool,
    pub(crate) file_version_suffix: bool,
    pub(crate) strip_path_prefix: Option<String>,
    pub(crate) error_policy: ExtractErrorPolicy,
    pub(crate) ignore_attributes: bool,
    pub(crate) max_disk_write_bytes: Option<u64>,
    pub(crate) track_outputs: bool,
}

impl ExtractPlan {
    /// Project extraction options into the plan reused for one run.
    pub(crate) fn new(options: &ExtractOptions) -> Self {
        Self {
            decode: DecodeSpec::from_extract_options(options),
            safe_paths: options.safe_paths,
            allow_incompatible_names: options.allow_incompatible_names,
            mark_web: options.mark_web.clone(),
            path_layout: options.path_layout,
            existing_files: options.existing_files.clone(),
            set_mtime: options.set_mtime,
            set_creation_time: options.set_creation_time,
            set_access_time: options.set_access_time,
            skip_links: options.skip_links,
            allow_unsafe_links: options.allow_unsafe_links,
            file_version_suffix: options.file_version_suffix,
            strip_path_prefix: options.strip_path_prefix.clone(),
            error_policy: options.error_policy,
            ignore_attributes: options.ignore_attributes,
            max_disk_write_bytes: options.max_disk_write_bytes,
            track_outputs: options.track_outputs,
        }
    }

    /// Whether partial files are kept after a failed member (`-kb`).
    pub(crate) fn keep_broken(&self) -> bool {
        self.decode.allow_truncated
    }
}
