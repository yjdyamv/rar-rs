use super::{CaseKind, NamePolicy};

impl NamePolicy {
    pub(super) fn plain_arg_name(&self, arg: &str) -> String {
        if self.full_paths || self.full_paths_drive {
            full_path_name(arg, self.full_paths_drive)
        } else {
            arg_to_name(arg)
        }
    }

    /// For an explicitly named file, `-ep1` strips all parent directories.
    pub(super) fn explicit_file_name(&self, rel: &str) -> String {
        if self.basename_only || self.strip_base {
            let basename = rel.rsplit('/').next().unwrap_or(rel);
            match &self.path_prefix {
                Some(prefix) => format!("{prefix}/{basename}"),
                None => basename.to_string(),
            }
        } else {
            self.stored_name(rel)
        }
    }

    /// The stored archive name for a member with the relative name `rel`,
    /// applying `-ep`, `-ep1`, `-ep4` and `-ap` in that order.
    pub(super) fn stored_name(&self, rel: &str) -> String {
        let mut name = rel.to_string();
        if self.strip_base
            && let Some((_, rest)) = name.split_once('/')
            && !rest.is_empty()
        {
            name = rest.to_string();
        }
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
        if let Some(kind) = self.case {
            name = match kind {
                CaseKind::Lower => name.to_lowercase(),
                CaseKind::Upper => name.to_uppercase(),
            };
        }
        match &self.path_prefix {
            Some(prefix) => match normalize_path_prefix(prefix) {
                Some(prefix) => format!("{prefix}\\{name}"),
                None => name,
            },
            None => name,
        }
    }
}

/// Normalize `-ap` the way official stores it: separators collapsed to `\`,
/// leading/trailing and repeated separators dropped, `.` components dropped,
/// and on Windows `:` replaced by `_` (the archive would otherwise carry a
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
    (!out.is_empty()).then(|| out.join("\\"))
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
        if keep_drive {
            abs
        } else {
            abs.trim_start_matches('/').to_string()
        }
    }
}

pub(super) fn join_rel(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{rel}/{name}")
    }
}
