//! Clap help rendering with WinRAR switch labels.
//!
//! The parser still normalizes WinRAR switches into clap's internal long
//! options before parsing. Clap cannot natively display multi-character
//! single-dash switches (`-df`, `-idq`, ...), so the help table is generated
//! from the same clap argument metadata while showing the WinRAR spellings.
//! Long-only extensions without a WinRAR form keep their clap spelling.

use clap::{Arg, Command};

/// WinRAR spelling for each clap long option. Values use the WinRAR syntax
/// shown in `rar -?` / `unrar -?`.
const SWITCH_LABELS: &[(&str, &str)] = &[
    ("yes", "-y"),
    ("quiet", "-idq"),
    ("silent", "-inul"),
    ("err", "-ierr"),
    ("work-dir", "-w<path>"),
    ("id", "-id[c,d,n,p,q]"),
    ("clear-attr", "-ac"),
    ("ignore-attr", "-ai"),
    ("exclude-attrs", "-e[+]<attr>"),
    ("skip-encrypted", "-mes"),
    ("save-streams", "-os"),
    ("archive-attr", "-ao"),
    ("ntfs-compressed", "-oc"),
    ("large-pages", "-mlp"),
    ("shared-files", "-dh"),
    ("charset", "-sc<charset>[obj]"),
    ("hash-crc", "-htc"),
    ("list-files", "-@[+|-]"),
    ("exclude", "-x<mask>"),
    ("include", "-n<mask>"),
    ("exclude-list", "-x@<list>"),
    ("include-list", "-n@<list>"),
    ("allow-names", "-oni"),
    ("priority", "-ri<P>[:<S>]"),
    ("pause-volumes", "-vp"),
    ("auto-volumes", "-v"),
    ("time-limit", "-limt<sec>"),
    ("disk-write-limit", "-limd<size>"),
    ("memory-limit", "-limm<size>"),
    ("erase-disk", "-vd"),
    ("identical", "-oi[0-4][:<min>]"),
    ("mark-web", "-om[-|1][=lst]"),
    ("me", "-me<par>"),
    ("skip-links", "-ol-"),
    ("unsafe-links", "-ola"),
    ("freshen", "-f"),
    ("update-files", "-u"),
    ("lock", "-k"),
    ("solid-reset", "-s[d|v|e]"),
    ("comment-file", "-z<file>"),
    ("log", "-log[AFPU][=name]"),
    ("archive-meta", "-am[s,r]"),
    ("save-archive-metadata", "-ams"),
    ("restore-archive-meta", "-amr"),
    ("log-errors", "-ilog[name]"),
    ("version-control", "-ver[n]"),
    ("owner", "-ow"),
    ("ts-preserve", "-tsp"),
    ("version-info", "-iver"),
    ("no-config", "-cfg-"),
    ("email", "-ieml[.][addr]"),
    ("power-off", "-ioff[n]"),
    ("sound", "-isnd[-]"),
    ("password", "-p<password>"),
    ("overwrite", "-o[+|-]"),
    ("auto-rename", "-or"),
    ("ts", "-ts[m,c,a][+,-,1]"),
    ("dict-extract", "-mdx<size>"),
    ("dict-size", "-md<size>"),
    ("lowercase", "-cl"),
    ("uppercase", "-cu"),
    ("keep-time", "-tk[<date>]"),
    ("set-latest-time", "-tl"),
    ("recovery-percent", "-rr<N>%"),
    ("recovery-sectors", "-rr<N>"),
    ("threads", "-mt<N>"),
    ("append-dir", "-ad[1,2]"),
    ("stdout", "-so"),
    ("keep-broken", "-kb"),
    ("delete-archive", "-da"),
    ("output-path", "-op<path>"),
    ("archive-path", "-ap<path>"),
    ("level", "-m<0..5>"),
    ("volume-size", "-v<size>[u]"),
    ("no-volumes", "-v-"),
    ("old-numbering", "-vn"),
    ("solid", "-s"),
    ("no-solid", "-s-"),
    ("blake2", "-htb"),
    ("quick-open", "-qo+"),
    ("header-encrypt", "-hp<password>"),
    ("archive-format", "-ma<ver>"),
    ("recovery-volumes", "-rv[N][%]"),
    ("basename-only", "-ep"),
    ("exclude-base-dir", "-ep1"),
    ("full-paths", "-ep2"),
    ("full-paths-drive", "-ep3"),
    ("no-recurse", "-r-"),
    ("recurse", "-r"),
    ("recurse-zero", "-r0"),
    ("after", "-ta<date>"),
    ("before", "-tb<date>"),
    ("tn-filter", "-tn<time>"),
    ("to-filter", "-to<time>"),
    ("auto-name", "-ag[format]"),
    ("sfx-module", "-sfx[module]"),
    ("links", "-ol"),
    ("hardlinks", "-oh"),
    ("size-less", "-sl<size>"),
    ("size-more", "-sm<size>"),
    ("no-empty-dirs", "-ed"),
    ("no-empty-dirs1", "-ed1"),
    ("no-comment", "-c-"),
    ("store-types", "-ms<list>"),
    ("delete-after", "-df"),
    ("test-after", "-t"),
    ("exclude-prefix", "-ep4<path>"),
    ("sync-archive", "-as"),
    ("no-sort", "-ds"),
    ("solid-params", "-s<par>"),
    ("mc", "-mc<par>"),
    ("long-match", "-mcl<par>"),
    ("recycle-bin", "-dr"),
    ("wipe", "-dw"),
    ("stdin-name", "-si<name>"),
    ("flat", "-ep"),
    ("help", "-?, -h, --help"),
    ("version", "-V, --version"),
];

fn switch_label(arg: &Arg) -> String {
    if let Some(long) = arg.get_long()
        && let Some((_, label)) = SWITCH_LABELS.iter().find(|(key, _)| *key == long)
    {
        return (*label).to_string();
    }
    let mut label = String::new();
    if let Some(short) = arg.get_short() {
        label.push('-');
        label.push(short);
        label.push_str(", ");
    } else {
        label.push_str("    ");
    }
    if let Some(long) = arg.get_long() {
        label.push_str("--");
        label.push_str(long);
    }
    if let Some(names) = arg.get_value_names()
        && !names.is_empty()
    {
        label.push(' ');
        for (index, name) in names.iter().enumerate() {
            if index > 0 {
                label.push(' ');
            }
            label.push('<');
            label.push_str(name);
            label.push('>');
        }
    }
    label
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if line.is_empty() {
            line.push_str(word);
        } else if line.len() + 1 + word.len() <= width {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(std::mem::take(&mut line));
            line.push_str(word);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn terminal_width() -> usize {
    terminal_size::terminal_size()
        .map(|(width, _)| width.0 as usize)
        .or_else(|| std::env::var("COLUMNS").ok()?.parse().ok())
        .unwrap_or(100)
        .max(20)
}

fn render_options(rows: &[(String, String)], terminal_width: usize) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let width = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0);
    let desc_width = terminal_width.saturating_sub(2 + width + 2).max(20);
    let mut out = String::from("Options:\n");
    for (label, help) in rows {
        let wrapped = wrap_words(help, desc_width);
        if wrapped.is_empty() {
            out.push_str(&format!("  {label}\n"));
            continue;
        }
        out.push_str(&format!("  {label:<width$}  {}\n", wrapped[0]));
        for continuation in &wrapped[1..] {
            out.push_str(&format!("  {:width$}  {continuation}\n", ""));
        }
    }
    out.trim_end().to_string()
}

/// Replace internal `--long` option names in clap-generated error text with
/// their WinRAR switch spelling.
pub fn translate_cli_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"--") {
            let start = index + 2;
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'-' || bytes[end] == b'_')
            {
                end += 1;
            }
            let name = std::str::from_utf8(&bytes[start..end]).unwrap_or("");
            if name != "help"
                && name != "version"
                && let Some((_, label)) = SWITCH_LABELS.iter().find(|(key, _)| *key == name)
            {
                let base = label
                    .split_once(['<', '['])
                    .map_or(*label, |(prefix, _)| prefix);
                out.push_str(base);
                index = end;
                continue;
            }
        }
        let ch = text[index..].chars().next().unwrap();
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// Configure clap's generated help: keep the clap layout (usage, commands,
/// arguments) and render options in the same table format with WinRAR switch
/// labels. The original long options stay accepted by the parser.
pub fn configure(cmd: Command) -> Command {
    let propagate_version = cmd.is_propagate_version_set();
    configure_command(cmd, propagate_version, terminal_width())
}

fn configure_command(mut cmd: Command, inherited_version: bool, width: usize) -> Command {
    let show_version = cmd.get_version().is_some() || inherited_version;
    let propagate_version = cmd.is_propagate_version_set() || inherited_version;
    let mut rows = Vec::new();
    for arg in cmd.get_arguments() {
        if arg.is_positional() || arg.is_hide_set() {
            continue;
        }
        let help = arg
            .get_help()
            .or_else(|| arg.get_long_help())
            .map(|help| one_line(&help.to_string()))
            .unwrap_or_default();
        rows.push((switch_label(arg), help));
    }
    rows.push(("-?, -h, --help".to_string(), "Print help".to_string()));
    if show_version {
        rows.push(("-V, --version".to_string(), "Print version".to_string()));
    }
    let mut template = String::from("{before-help}{about-with-newline}\n{usage-heading} {usage}");
    if cmd.has_subcommands() {
        template.push_str("\n\nCommands:\n{subcommands}");
    }
    if cmd.get_positionals().any(|arg| !arg.is_hide_set()) {
        template.push_str("\n\nArguments:\n{positionals}");
    }
    template.push_str("{after-help}\n");
    cmd = cmd
        .term_width(width)
        .help_template(template)
        .after_help(render_options(&rows, width));
    cmd.mut_subcommands(|sub| configure_command(sub, propagate_version, width))
}
