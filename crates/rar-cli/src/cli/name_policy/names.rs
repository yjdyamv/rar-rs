//! Convert source paths into stored member names under the selected path and case policy.

use super::{CaseKind, NamePolicy};

impl NamePolicy {
    pub(super) fn plain_arg_name(&self, arg: &str) -> String {
        if self.full_paths || self.full_paths_drive {
            full_path_name(arg, self.full_paths_drive)
        } else {
            arg_to_name(arg)
        }
    }

    /// Apply the remaining name switches after traversal has removed the
    /// argument-specific base for `-ep1`.
    pub(super) fn stored_name(&self, rel: &str) -> String {
        let mut name = rel.to_string();
        if self.basename_only {
            name = name.rsplit('/').next().unwrap_or(&name).to_string();
        }
        if let Some(prefix) = &self.exclude_prefix {
            let prefix = prefix.trim_end_matches('/');
            let with_slash = format!("{prefix}/");
            // Only a *path* prefix (`sub/...`) is stripped. A member whose name
            // is exactly the prefix (the `sub` directory entry itself, or a file
            // named `sub`) is kept unchanged, matching WinRAR -- clearing it
            // dropped the directory entry from the archive.
            if name.starts_with(&with_slash) {
                name = name[with_slash.len()..].to_string();
            }
        }
        if let Some(prefix) = self.path_prefix.as_deref().and_then(normalize_path_prefix) {
            name = format!("{prefix}/{name}");
        }
        match self.case {
            Some(CaseKind::Lower) => name.to_lowercase(),
            Some(CaseKind::Upper) => name.to_uppercase(),
            None => name,
        }
    }
}

/// Keep `-ap` in the same slash-separated form as the archive catalog:
/// collapse separators to `/`, drop outer separators and `.` components,
/// and on Windows replace `:` with `_` (the archive would otherwise carry a
/// member name like `C:\win\a.txt` that only this platform can address).
/// `..` is deliberately kept — official stores `-ap..\esc\\` as
/// `..\esc\a.txt`, and the extractor clamps it away.
fn normalize_path_prefix(prefix: &str) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    for component in prefix.replace('\\', "/").split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        #[cfg(windows)]
        out.push(component.replace(':', "_"));
        #[cfg(not(windows))]
        out.push(component.to_string());
    }
    (!out.is_empty()).then(|| out.join("/"))
}

/// Normalize a path argument into an archive name: relative paths stay as
/// given, absolute paths drop the leading slash — and, on Windows, the drive
/// letter (`C:\dir\f` stores `dir/f`, matching the official `rar a`) — and
/// leading `.`/`./` components are removed (like `rar`: `.\sel\root.txt`
/// stores `sel/root.txt`). Interior components are preserved verbatim.
pub fn arg_to_name(arg: &str) -> String {
    let normalized = arg.replace('\\', "/");
    // The official tool drops the drive from an absolute Windows path in its
    // default mode (the same form `-ep2` produces explicitly). Keeping `C:`
    // made the default store the un-extractable `C:/...` name.
    #[cfg(windows)]
    let normalized = {
        let bytes = normalized.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            normalized[2..].to_owned()
        } else {
            normalized
        }
    };
    let mut rest = normalized.as_str();
    loop {
        rest = rest.trim_start_matches('/');
        match rest.strip_prefix("./") {
            Some(tail) => rest = tail,
            None => {
                if rest == "." {
                    rest = "";
                }
                break;
            }
        }
    }
    rest.trim_end_matches('/').to_string()
}

/// Full-path stored name for `-ep2` / `-ep3`: the absolute path with the
/// drive letter dropped (`-ep2`) or with `:` replaced by `_` (`-ep3`,
/// WinRAR's convention, e.g. `C:\dir\f` → `C_/dir/f`).
fn full_path_name(arg: &str, keep_drive: bool) -> String {
    let abs = std::path::absolute(arg)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| arg.replace('\\', "/"));
    #[cfg(windows)]
    {
        let bytes = abs.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            if keep_drive {
                return format!("{}_{}", &abs[..1], &abs[2..]);
            }
            return abs[2..].trim_start_matches('/').to_string();
        }
        if keep_drive {
            return abs;
        }
        abs.trim_start_matches('/').to_string()
    }
    #[cfg(not(windows))]
    {
        // There is no drive to preserve on Unix. Both switches produce
        // the same root-relative name as the archive writer.
        let _ = keep_drive;
        abs.trim_start_matches('/').to_string()
    }
}

pub(super) fn join_rel(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{rel}/{name}")
    }
}
