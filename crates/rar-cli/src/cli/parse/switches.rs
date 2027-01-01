//! Normalize WinRAR switch spellings into clap long options.

/// Exact rar switch spellings and the clap long option they map to. A long
/// value may already carry its own `=value` (`-ad1`, `-o+`), `-idq` maps to
/// `--quiet` (informational messages only) and `-inul` to `--silent` (every
/// message, errors included, matching the official switch).
const EXACT_SWITCHES: &[(&str, &str)] = &[
    ("-da", "--delete-archive"),
    ("-df", "--delete-after"),
    ("-t", "--test-after"),
    ("-as", "--sync-archive"),
    ("-ds", "--no-sort"),
    ("-se", "--solid-reset=extension"),
    ("-sv", "--solid-reset=volume"),
    ("-sd", "--solid-reset=continuous"),
    ("-so", "--stdout"),
    ("-htb", "--blake2"),
    ("-htc", "--hash-crc"),
    ("-ao", "--archive-attr"),
    ("-oc", "--ntfs-compressed"),
    ("-mlp", "--large-pages"),
    ("-m", "--level"),
    ("-p", "--password-prompt"),
    ("-p-", "--password="),
    ("-hp", "--header-encrypt"),
    ("-ag", "--auto-name"),
    ("-dh", "--shared-files"),
    ("-dr", "--recycle-bin"),
    ("-dw", "--wipe"),
    ("-vp", "--pause-volumes"),
    ("-vd", "--erase-disk"),
    ("-vn", "--old-numbering"),
    ("-v-", "--no-volumes"),
    ("-v", "--auto-volumes"),
    ("-s", "--solid"),
    ("-ep", "--basename-only"),
    ("-ep1", "--exclude-base-dir"),
    ("-ep2", "--full-paths"),
    ("-ep3", "--full-paths-drive"),
    ("-r", "--recurse"),
    ("-r0", "--recurse-zero"),
    ("-r-", "--no-recurse"),
    ("-cl", "--lowercase"),
    ("-cu", "--uppercase"),
    ("-y", "--yes"),
    ("-idq", "--quiet"),
    ("-inul", "--silent"),
    ("-ierr", "--err"),
    ("-iver", "--version-info"),
    ("-cfg-", "--no-config"),
    ("-idc", "--id=c"),
    ("-idd", "--id=d"),
    ("-idn", "--id=n"),
    ("-idp", "--id=p"),
    ("-@", "--list-files="),
    ("-@-", "--list-files="),
    ("-@+", "--list-files=+"),
    ("-ac", "--clear-attr"),
    ("-ai", "--ignore-attr"),
    ("-os", "--save-streams"),
    ("-oni", "--allow-names"),
    ("-ow", "--owner"),
    ("-o+", "--overwrite=always"),
    ("-o-", "--overwrite=never"),
    ("-o", "--overwrite=ask"),
    ("-or", "--auto-rename"),
    ("-kb", "--keep-broken"),
    ("-tk", "--keep-time"),
    ("-tl", "--set-latest-time"),
    ("-tsp", "--ts-preserve"),
    ("-ol-", "--skip-links"),
    ("-ola", "--unsafe-links"),
    ("-ol", "--links"),
    ("-oh", "--hardlinks"),
    ("-f", "--freshen"),
    ("-u", "--update-files"),
    ("-k", "--lock"),
    ("-ed1", "--no-empty-dirs1"),
    ("-ed", "--no-empty-dirs"),
    ("-c-", "--no-comment"),
    ("-ad", "--append-dir"),
    ("-ad1", "--append-dir=1"),
    ("-ad2", "--append-dir=2"),
];

/// Prefix rar switches and the `--long=` template their remainder is
/// appended to. **Sorted by descending prefix length** so a longer, more
/// specific switch always wins (`-mcl` before `-mc`, `-ver` before `-v`,
/// `-ep4` before `-e`); `prefix_table_is_longest_first` pins the order.
const PREFIX_SWITCHES: &[(&str, &str)] = &[
    ("-ieml", "--email="),
    ("-ilog", "--log-errors="),
    ("-ioff", "--power-off="),
    ("-isnd", "--sound="),
    ("-limd", "--disk-write-limit="),
    ("-limm", "--memory-limit="),
    ("-limt", "--time-limit="),
    ("-mcl", "--long-match="),
    ("-mdx", "--dict-extract="),
    ("-ep4", "--exclude-prefix="),
    ("-sfx", "--sfx-module="),
    ("-ver", "--version-control="),
    // `-mes` is the only supported `-me` parameter and is its own switch;
    // it must be matched before the `-me` prefix form (and, like every
    // four-character prefix, before the three-character entries).
    ("-mes", "--skip-encrypted"),
    ("-ams", "--save-archive-metadata"),
    ("-amr", "--restore-archive-meta"),
    ("-log", "--log="),
    ("-mt", "--threads="),
    ("-ms", "--store-types="),
    ("-mc", "--mc="),
    ("-me", "--me="),
    ("-ma", "--archive-format="),
    ("-md", "--dict-size="),
    ("-ap", "--archive-path="),
    ("-x@", "--exclude-list="),
    ("-n@", "--include-list="),
    ("-hp", "--header-encrypt="),
    ("-rv", "--recovery-volumes="),
    ("-sc", "--charset="),
    ("-ri", "--priority="),
    ("-oi", "--identical="),
    ("-om", "--mark-web="),
    ("-am", "--archive-meta="),
    ("-op", "--output-path="),
    ("-ta", "--after="),
    ("-tb", "--before="),
    ("-tn", "--tn-filter="),
    ("-to", "--to-filter="),
    ("-tk", "--keep-time="),
    ("-ts", "--ts="),
    ("-ag", "--auto-name="),
    ("-sl", "--size-less="),
    ("-sm", "--size-more="),
    ("-si", "--stdin-name="),
    ("-m", "--level="),
    ("-p", "--password="),
    ("-v", "--volume-size="),
    ("-x", "--exclude="),
    ("-n", "--include="),
    ("-w", "--work-dir="),
    ("-e", "--exclude-attrs="),
    ("-z", "--comment-file="),
];

/// Normalize rar-style switches (`-htb`, `-ep1`, `-m3`, `-ap<path>`, ...)
/// into clap long options. clap short flags are single characters, so the
/// multi-character rar forms are mapped here; the single-character forms
/// (`-m`, `-p`, `-v`, `-s`) keep their rar spelling via `short`.
///
/// Simple spellings live in `EXACT_SWITCHES` and `PREFIX_SWITCHES`; only
/// the three that need real logic stay as code below.
/// Expand a combined `-id` switch into its letters.
///
/// WinRAR accepts `-idcdp` as one token meaning `-idc -idd -idp`, but
/// [`normalize_switch`] maps one token to one long option, so the split has to
/// happen first. Only letters WinRAR defines for `-id` are split (`c`, `d`,
/// `n`, `p`, `q`); anything else is left alone and rejected by clap as before.
#[allow(dead_code)] // shared by both binaries; only `rar` expands `-id*`
pub fn expand_id_switch(arg: &str) -> Vec<String> {
    if let Some(rest) = arg.strip_prefix("-id")
        && rest.chars().count() > 1
        && rest
            .chars()
            .all(|c| matches!(c, 'c' | 'd' | 'n' | 'p' | 'q'))
    {
        return rest.chars().map(|c| format!("-id{c}")).collect();
    }
    vec![arg.to_string()]
}

pub fn normalize_switch(arg: &str) -> String {
    // Official `rar`/`unrar` answer `-?` with the command and switch help —
    // the same display clap renders for `--help` — so translate the WinRAR
    // spelling onto it. `--help` is already a clap flag everywhere (root and
    // subcommands), so this works with and without a command and exits 0.
    if arg == "-?" {
        return "--help".into();
    }
    // `-s=<mode>` maps one letter to a full long; `-qo` distinguishes `-`;
    // and `-rr` mixes a percent (`-rr10%`, bare `-rr`/`-rr%` = 3%) with a
    // legacy RAR4 parity-sector count (`-rr10`), which `create` turns into a
    // percentage for RAR5. All three are measured against 6.23.
    if arg == "-s-" {
        return "--no-solid".into();
    }
    if let Some(rest) = arg.strip_prefix("-s=") {
        return match rest {
            "d" => "--solid-reset=continuous".into(),
            "v" => "--solid-reset=volume".into(),
            "e" => "--solid-reset=extension".into(),
            other => format!("--solid-params={other}"),
        };
    }
    if let Some(rest) = arg.strip_prefix("-qo") {
        return match rest {
            "-" => "--no-quick-open".into(),
            // A bare `-qo` spells out WinRAR's default (a record only where a
            // long data run earns one); `-qo+` forces it everywhere.
            "" => "--quick-open-auto".into(),
            _ => "--quick-open".into(),
        };
    }
    // A bare `-rv` (no count) asks for WinRAR's 10% default; keep the value
    // attached so the archive positional is not eaten as the count.
    if arg == "-rv" {
        return "--recovery-volumes=10%".into();
    }
    if let Some(rest) = arg.strip_prefix("-rr") {
        match rest.strip_suffix('%') {
            Some("") => return "--recovery-percent=3".into(),
            Some(percent) => return format!("--recovery-percent={percent}"),
            None => {}
        }
        if rest.is_empty() {
            return "--recovery-percent=3".into();
        }
        if rest == "-" {
            return "--recovery-percent=0".into();
        }
        return format!("--recovery-sectors={rest}");
    }

    for &(switch, long) in EXACT_SWITCHES {
        if switch == arg {
            return long.to_string();
        }
    }
    for &(prefix, long) in PREFIX_SWITCHES {
        if let Some(rest) = arg.strip_prefix(prefix) {
            return format!("{long}{rest}");
        }
    }
    arg.to_string()
}

#[cfg(test)]
mod tests {
    use super::normalize_switch;

    #[test]
    fn mcl_is_normalized_before_the_shorter_mc_prefix() {
        assert_eq!(normalize_switch("-mcl"), "--long-match=");
        assert_eq!(normalize_switch("-mcl123"), "--long-match=123");
        assert_eq!(normalize_switch("-mc123"), "--mc=123");
    }

    #[test]
    fn password_switch_forms_remain_distinct() {
        assert_eq!(normalize_switch("-p"), "--password-prompt");
        assert_eq!(normalize_switch("-p-"), "--password=");
        assert_eq!(normalize_switch("-psecret"), "--password=secret");
    }

    #[test]
    fn attached_si_value_normalizes() {
        assert_eq!(normalize_switch("-sidata.bin"), "--stdin-name=data.bin");
        assert_eq!(normalize_switch("-si"), "--stdin-name=");
        assert_eq!(normalize_switch("-@"), "--list-files=");
        assert_eq!(normalize_switch("-@+"), "--list-files=+");
    }

    /// The prefix scan relies on the table being sorted by descending prefix
    /// length: a shorter entry before a longer one would shadow it.
    #[test]
    fn prefix_table_is_longest_first() {
        use super::PREFIX_SWITCHES;
        for pair in PREFIX_SWITCHES.windows(2) {
            assert!(
                pair[0].0.len() >= pair[1].0.len(),
                "{} must not precede {}",
                pair[1].0,
                pair[0].0
            );
        }
    }

    /// The order-sensitive mappings a hand-ordered if-chain used to encode:
    /// a longer prefix must win, and an exact spelling must beat a prefix.
    #[test]
    fn switch_tables_resolve_the_order_sensitive_forms() {
        for (input, expected) in [
            ("-mlp", "--large-pages"),
            ("-mcl5", "--long-match=5"),
            ("-mc5", "--mc=5"),
            ("-mdx10m", "--dict-extract=10m"),
            ("-md1m", "--dict-size=1m"),
            ("-ma4", "--archive-format=4"),
            ("-msjpg", "--store-types=jpg"),
            ("-mt8", "--threads=8"),
            ("-m5", "--level=5"),
            ("-m", "--level"),
            ("-ver5", "--version-control=5"),
            ("-vn", "--old-numbering"),
            ("-v-", "--no-volumes"),
            ("-v", "--auto-volumes"),
            ("-v5m", "--volume-size=5m"),
            ("-limt10", "--time-limit=10"),
            ("-limd1.5k", "--disk-write-limit=1.5k"),
            ("-limd", "--disk-write-limit="),
            ("-limm1.5k", "--memory-limit=1.5k"),
            ("-limm", "--memory-limit="),
            ("-log=name", "--log==name"),
            ("-ep4src", "--exclude-prefix=src"),
            ("-ep2", "--full-paths"),
            ("-e+rh", "--exclude-attrs=+rh"),
            ("-s", "--solid"),
            ("-s-", "--no-solid"),
            ("-se", "--solid-reset=extension"),
            ("-s=e", "--solid-reset=extension"),
            ("-s=x", "--solid-params=x"),
            ("-scuc", "--charset=uc"),
            ("-si-", "--stdin-name=-"),
            ("-sl1k", "--size-less=1k"),
            ("-sm1k", "--size-more=1k"),
            ("-sfxmod", "--sfx-module=mod"),
            ("-t", "--test-after"),
            ("-tsp", "--ts-preserve"),
            ("-ts1", "--ts=1"),
            ("-tk", "--keep-time"),
            ("-tk20250101", "--keep-time=20250101"),
            ("-p", "--password-prompt"),
            ("-p-", "--password="),
            ("-psecret", "--password=secret"),
            ("-qo", "--quick-open-auto"),
            ("-qo+", "--quick-open"),
            ("-qo-", "--no-quick-open"),
            ("-rr", "--recovery-percent=3"),
            ("-rr%", "--recovery-percent=3"),
            ("-rr10%", "--recovery-percent=10"),
            ("-rr10", "--recovery-sectors=10"),
            ("-rr-", "--recovery-percent=0"),
            ("-ol-", "--skip-links"),
            ("-ola", "--unsafe-links"),
            ("-ol", "--links"),
            ("-o+", "--overwrite=always"),
            ("-o-", "--overwrite=never"),
            ("-o", "--overwrite=ask"),
            ("-or", "--auto-rename"),
            ("-opout", "--output-path=out"),
            ("-x@list", "--exclude-list=list"),
            ("-n@list", "--include-list=list"),
            ("-x*.tmp", "--exclude=*.tmp"),
            ("-n*.txt", "--include=*.txt"),
            ("-iemlme@x", "--email=me@x"),
            ("-ioff60", "--power-off=60"),
            ("-isnd-", "--sound=-"),
            ("-ilogerr", "--log-errors=err"),
            ("-hp", "--header-encrypt"),
            ("-hpsecret", "--header-encrypt=secret"),
            ("-rv3", "--recovery-volumes=3"),
            ("-agfmt", "--auto-name=fmt"),
            ("-mes", "--skip-encrypted"),
            ("-ams", "--save-archive-metadata"),
            ("-amr", "--restore-archive-meta"),
        ] {
            assert_eq!(normalize_switch(input), expected, "{input}");
        }
        // An unknown switch is left for clap to reject.
        assert_eq!(normalize_switch("-unknown"), "-unknown");
    }
}
