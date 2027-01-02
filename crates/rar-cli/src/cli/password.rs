//! Shared `-p<password>` argument and its prompt form.
//!
//! WinRAR: "If you omit a password in command line, you will be prompted with
//! \"Enter password\" message. You can also use file redirection or pipe to
//! specify a password if `<pwd>` parameter is missing." (Rar.txt, `-p[pwd]`), and
//! "-p- Do not query password". So a bare `-p` is a *prompt*, not an error:
//! [`resolve_bare_password`] turns it into the same `--password=<value>` token
//! an explicit `-p<value>` produces, asking on the console (echo off) when
//! stdin is a terminal and reading the piped line otherwise.

use clap::Args;
use zeroize::{Zeroize, Zeroizing};

/// Common `-p<password>` argument shared by every command.
#[derive(Args, Clone)]
pub struct PasswordArgs {
    /// Archive password (`-p-` explicitly disables password use)
    #[arg(
        short = 'p',
        long,
        global = true,
        value_name = "PASSWORD",
        num_args = 1,
        value_parser = parse_password,
        overrides_with = "password"
    )]
    pub password: Option<rar_rs::Password>,
}

/// A string that cannot come from argv (NUL), used to make an explicit `-p-`
/// behave like a wrong password on read commands: WinRAR reports
/// `Incorrect password` exit 11 for `-p-` against encrypted data, while an
/// absent `-p` is the "password required" exit 12.
const EXPLICIT_CLEARED_PASSWORD: &str = "\0";

impl PasswordArgs {
    /// Password to hand to read/list/test/print operations. An explicit `-p-`
    /// (empty password) becomes an impossible wrong password so encrypted
    /// archives answer exit 11 like WinRAR, while unencrypted ones ignore it.
    #[allow(dead_code)] // each binary uses this on its read commands
    pub fn read_password(&self) -> Option<&str> {
        self.password.as_deref().map(|password| {
            if password.is_empty() {
                EXPLICIT_CLEARED_PASSWORD
            } else {
                password
            }
        })
    }
}

/// Parse a password into the zeroizing library type so the parsed copy is
/// wiped when the command finishes.
pub fn parse_password(value: &str) -> Result<rar_rs::Password, String> {
    Ok(rar_rs::Password::from(value))
}

/// Wipe password values out of the normalized argv vector once clap has read
/// them. Explicit `-p<value>` arguments and the value injected for a bare
/// prompt would otherwise stay in process memory in plaintext.
pub fn zeroize_password_args(args: &mut [String]) {
    for index in 0..args.len() {
        if args[index] == "--password" {
            args[index].zeroize();
            if let Some(value) = args.get_mut(index + 1) {
                value.zeroize();
            }
        } else if args[index].starts_with("--password=")
            || args[index].starts_with("--header-encrypt=")
        {
            args[index].zeroize();
        }
    }
}

/// Non-writing commands accept -hp as a password spelling, not as a
/// request to encrypt an archive. A bare -hp reuses an earlier credential.
/// Return whether the next (higher priority) argument source can reuse it.
pub(super) fn normalize_read_credentials(args: &mut Vec<String>, mut supplied: bool) -> bool {
    let mut literal = false;
    args.retain_mut(|arg| {
        if literal || arg == "--" {
            literal = true;
            return true;
        }
        if arg == "--header-encrypt" {
            if supplied {
                return false;
            }
            *arg = "--password-prompt".into();
        } else if arg.starts_with("--header-encrypt=") {
            arg.replace_range(.."--header-encrypt".len(), "--password");
        }
        supplied |=
            arg == "--password" || arg == "--password-prompt" || arg.starts_with("--password=");
        true
    });
    supplied
}

/// Prompt text, matching the official tools ("Enter password: ").
const PROMPT: &str = "Enter password: ";

/// Resolve every password the command line left to the console.
///
/// Two forms ask for one:
///
/// - a value-less `-p` / `--password`. `parse::normalize_switch` maps a bare
///   `-p` to the private `--password-prompt` marker (clap has no such option,
///   and `num_args = 1` would otherwise treat the next argument — usually the
///   archive name — as the password); bare `--password` with nothing after it,
///   or with another switch after it, is the same case;
/// - a bare `-hp` when no password switch is present: Rar.txt documents it as
///   `"-hp[p] … similar to -p[pwd]"`, and WinRAR prompts for the password the
///   header encryption needs.
///
/// `-p-` becomes an empty value and is left alone, and `-p<value>` /
/// `--password <value>` never reach the prompt.
pub fn resolve_bare_password(args: &mut Vec<String>) -> Result<(), String> {
    resolve_bare_password_with(args, || crate::cli::secret::read_password(PROMPT))
}

fn resolve_bare_password_with(
    args: &mut Vec<String>,
    read: impl FnOnce() -> Option<Zeroizing<String>>,
) -> Result<(), String> {
    let end = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let switches = &args[..end];
    let bare: Vec<usize> = switches
        .iter()
        .enumerate()
        .filter(|(index, arg)| {
            arg.as_str() == "--password-prompt"
                || (arg.as_str() == "--password"
                    && args.get(index + 1).is_none_or(|next| next.starts_with('-')))
        })
        .map(|(index, _)| index)
        .collect();
    // `-hp` needs a password too; without a `-p` (or `-hp<pwd>`, which clap
    // turns into a value) the official tool asks for it here.
    let has_password_switch = switches.iter().any(|arg| arg.starts_with("--password"));
    let header_encryption_needs_one =
        !has_password_switch && switches.iter().any(|arg| arg == "--header-encrypt");
    if bare.is_empty() && !header_encryption_needs_one {
        return Ok(());
    }
    let Some(password) = read().filter(|pw| !pw.is_empty()) else {
        return Err("no password was entered".into());
    };
    for index in bare {
        // One prompt for repeated switches: WinRAR asks once and uses that
        // password for the command. The `=` form keeps a password that starts
        // with `-` from being parsed as a switch.
        args[index] = format!("--password={}", password.as_str());
    }
    if header_encryption_needs_one {
        args.insert(end, format!("--password={}", password.as_str()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{PROMPT, resolve_bare_password_with, zeroize_password_args};
    use zeroize::Zeroizing;

    fn resolve(args: &mut Vec<String>, password: Option<&str>) -> Result<(), String> {
        resolve_bare_password_with(args, || password.map(|pw| Zeroizing::new(pw.to_string())))
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn bare_short_flag_becomes_the_prompted_value() {
        let mut given = args(&["a", "texts.rar", "*.txt", "--password-prompt"]);
        assert!(resolve(&mut given, Some("secret")).is_ok());
        assert_eq!(
            given,
            args(&["a", "texts.rar", "*.txt", "--password=secret"])
        );
    }

    #[test]
    fn bare_long_flag_without_a_value_is_also_a_prompt() {
        let mut given = args(&["x", "texts.rar", "--password"]);
        assert!(resolve(&mut given, Some("secret")).is_ok());
        assert_eq!(given, args(&["x", "texts.rar", "--password=secret"]));

        // A following switch means the value is missing, as with `-p -y`.
        let mut given = args(&["x", "texts.rar", "--password", "-y"]);
        assert!(resolve(&mut given, Some("secret")).is_ok());
        assert_eq!(given, args(&["x", "texts.rar", "--password=secret", "-y"]));
    }

    #[test]
    fn bare_header_encryption_asks_for_the_password_it_needs() {
        // `-hp` reaches this point as `normalize_switch` spelled it.
        let mut given = args(&["a", "--header-encrypt", "secret.rar", "report.txt"]);
        assert!(resolve(&mut given, Some("pw")).is_ok());
        assert_eq!(
            given,
            args(&[
                "a",
                "--header-encrypt",
                "secret.rar",
                "report.txt",
                "--password=pw"
            ])
        );

        // An explicit password switch (including the disable form) means the
        // command line already decided; nothing is asked.
        for given in [
            args(&["a", "--header-encrypt", "--password-prompt", "secret.rar"]),
            args(&["a", "--header-encrypt", "--password=", "secret.rar"]),
            args(&["a", "--header-encrypt=pw2", "secret.rar"]),
        ] {
            let mut untouched = given.clone();
            assert!(resolve(&mut untouched, Some("pw")).is_ok());
            if given.iter().any(|arg| arg == "--password-prompt") {
                continue; // the bare `-p` is answered, `-hp` is not re-asked
            }
            assert_eq!(untouched, given);
        }
    }

    #[test]
    fn explicit_values_and_the_disable_form_are_untouched() {
        for given in [
            args(&["x", "texts.rar", "--password=secret"]),
            args(&["x", "texts.rar", "--password", "secret"]),
            args(&["x", "texts.rar", "--password="]),
        ] {
            let mut untouched = given.clone();
            assert!(resolve(&mut untouched, Some("other")).is_ok());
            assert_eq!(untouched, given);
        }
    }

    #[test]
    fn repeated_prompts_share_one_entry() {
        let mut given = args(&["x", "--password-prompt", "texts.rar", "--password"]);
        assert!(resolve(&mut given, Some("secret")).is_ok());
        assert_eq!(
            given,
            args(&["x", "--password=secret", "texts.rar", "--password=secret"])
        );
    }

    #[test]
    fn a_closed_console_aborts_instead_of_using_an_empty_password() {
        let mut given = args(&["x", "texts.rar", "--password-prompt"]);
        assert!(resolve(&mut given, Some("")).is_err());
        let error = resolve(&mut given, None).expect_err("closed stdin must abort");
        assert!(error.contains("no password"), "{error}");
        // The token is left as it came in, so nothing downstream sees a value.
        assert_eq!(given, args(&["x", "texts.rar", "--password-prompt"]));
    }

    #[test]
    fn the_prompt_matches_the_official_wording() {
        assert_eq!(PROMPT, "Enter password: ");
    }

    #[test]
    fn password_tokens_are_zeroized_after_parsing() {
        let mut given = args(&[
            "x",
            "--password=secret",
            "--password",
            "other",
            "texts.rar",
            "--header-encrypt=secret",
        ]);
        zeroize_password_args(&mut given);
        assert!(given[5].is_empty());
        assert_eq!(given[0], "x");
        assert_eq!(given[4], "texts.rar");
        assert!(
            !given
                .iter()
                .any(|arg| arg.contains("secret") || arg.contains("other")),
            "{given:?}"
        );
    }
}
