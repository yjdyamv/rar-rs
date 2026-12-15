//! Public option structs for archive creation and extraction.

use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use zeroize::Zeroizing;

use crate::crypto::{ENCR_PBKDF2_ITER_LOG, MAX_KDF_COUNT_LOG};
use crate::error::{RarError, RarResult};
use crate::version::ArchiveVersion;

mod dictionary;
mod extract;
mod password;
mod write;

#[cfg(test)]
pub(crate) use dictionary::DEFAULT_RAR7_DICTIONARY_BYTES;
pub use dictionary::{DictionarySize, parse_dict_bytes, parse_dict_size, parse_dict_size_rar4};
pub(crate) use dictionary::{MAX_METADATA_BYTES, MAX_RAR7_DICTIONARY_BYTES, MIN_DICTIONARY_BYTES};
pub use extract::*;
pub(crate) use extract::{UnpackedLimitPhase, UnpackedSizeBudget};
pub use password::*;
pub(crate) use write::SolidReset;
pub(crate) use write::{
    CombinationRules, CreateOptions, require_writable_version, validate_combinations,
    validate_dictionary, validate_locator_estimate, validate_solid_reset,
};
pub use write::{FilterMode, FilterOptions};

#[cfg(test)]
mod tests {
    use super::{MAX_RAR7_DICTIONARY_BYTES, parse_dict_bytes, parse_dict_size};

    #[test]
    fn extract_options_validate_accepts_huge_caps() {
        let opts = super::ExtractOptions {
            max_unpacked_bytes: Some(u64::MAX),
            max_total_unpacked_bytes: Some(u64::MAX),
            max_dict_size: Some(u64::MAX),
            max_metadata_bytes: Some(u64::MAX),
            threads: Some(usize::MAX),
            ..super::ExtractOptions::default()
        };
        assert!(opts.validate().is_ok());
    }

    #[test]
    fn extract_options_validate_rejects_zero_caps() {
        let base = super::ExtractOptions::default();
        assert!(base.validate().is_ok());
        for zero in [
            super::ExtractOptions {
                max_unpacked_bytes: Some(0),
                ..base.clone()
            },
            super::ExtractOptions {
                max_total_unpacked_bytes: Some(0),
                ..base.clone()
            },
            super::ExtractOptions {
                max_dict_size: Some(0),
                ..base.clone()
            },
            super::ExtractOptions {
                max_metadata_bytes: Some(0),
                ..base.clone()
            },
        ] {
            assert!(zero.validate().is_err());
        }
    }

    #[test]
    fn dict_size_parses_rar5_range() {
        assert_eq!(parse_dict_size("128k"), Some((Some(0), None)));
        // A 64 KiB request is accepted and clamped up to the 128 KiB floor.
        assert_eq!(parse_dict_size("64k"), Some((Some(0), None)));
        assert_eq!(parse_dict_size("1m"), Some((Some(3), None)));
        assert_eq!(parse_dict_size("32m"), Some((Some(8), None)));
        assert_eq!(parse_dict_size("4g"), Some((Some(15), None)));
        // No unit means MiB.
        assert_eq!(parse_dict_size("64"), Some((Some(9), None)));
        // Case-insensitive suffix.
        assert_eq!(parse_dict_size("128K"), Some((Some(0), None)));
    }

    #[test]
    fn dict_size_rejects_invalid_rar5_values() {
        // Below the 128 KiB floor, non-power-of-two, unparsable, empty.
        assert_eq!(parse_dict_size("1k"), None);
        assert_eq!(parse_dict_size("3m"), None);
        assert_eq!(parse_dict_size("abc"), None);
        assert_eq!(parse_dict_size(""), None);
    }

    #[test]
    fn dict_size_parses_v70_range() {
        assert_eq!(
            parse_dict_size("5g"),
            Some((None, Some(5 * 1024 * 1024 * 1024)))
        );
        assert_eq!(
            parse_dict_size("64g"),
            Some((None, Some(64 * 1024 * 1024 * 1024)))
        );
        assert_eq!(
            parse_dict_size("126g"),
            Some((None, Some(MAX_RAR7_DICTIONARY_BYTES)))
        );
        assert_eq!(parse_dict_size("127g"), None);
        assert_eq!(parse_dict_size("128g"), None);
    }

    #[test]
    fn dict_bytes_parses_non_power_of_two_for_v70() {
        // The v70 escape hatch accepts the sizes parse_dict_size rejects.
        assert_eq!(parse_dict_bytes("6m"), Some(6 * 1024 * 1024));
        assert_eq!(parse_dict_bytes("6M"), Some(6 * 1024 * 1024));
        assert_eq!(parse_dict_bytes("3g"), Some(3 * 1024 * 1024 * 1024));
        assert_eq!(parse_dict_bytes("128k"), Some(128 * 1024));
        assert_eq!(parse_dict_bytes("32m"), Some(32 * 1024 * 1024));
        assert_eq!(parse_dict_bytes("126g"), Some(MAX_RAR7_DICTIONARY_BYTES));
        // Out of range / unparsable still rejected.
        assert_eq!(parse_dict_bytes("1k"), None);
        assert_eq!(parse_dict_bytes("127g"), None);
        assert_eq!(parse_dict_bytes("abc"), None);
        assert_eq!(parse_dict_bytes(""), None);
    }

    #[test]
    fn dictionary_size_parses_and_validates_winrar_specs() {
        use super::DictionarySize;

        assert_eq!(
            DictionarySize::parse("64m").map(DictionarySize::bytes),
            Some(64 * 1024 * 1024)
        );
        // RAR4's 64 KiB request clamps up to the RAR5 floor.
        assert_eq!(
            DictionarySize::parse("64k").map(DictionarySize::bytes),
            Some(128 * 1024)
        );
        assert_eq!(DictionarySize::parse("3m"), None);
        assert_eq!(DictionarySize::parse("abc"), None);
        assert_eq!(
            DictionarySize::parse_bytes("6m").map(DictionarySize::bytes),
            Some(6 * 1024 * 1024)
        );
        assert_eq!(DictionarySize::parse_bytes("1k"), None);
        let parsed: DictionarySize = "4g".parse().unwrap();
        assert_eq!(
            parsed,
            DictionarySize::try_from(4 * 1024 * 1024 * 1024).unwrap()
        );
        assert!("3m".parse::<DictionarySize>().is_err());
    }

    #[test]
    fn extract_options_equality_ignores_execution_hooks() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        let base = super::ExtractOptions::default();
        let hooked = super::ExtractOptions::default()
            .with_progress(|_, _| {})
            .with_member_progress(|_, _, _| {})
            .with_cancel(Arc::new(AtomicBool::new(false)));
        assert_eq!(base, hooked);
        assert!(base.same_policy_as(&hooked));
        assert_ne!(
            base,
            super::ExtractOptions {
                keep_broken: true,
                ..base.clone()
            }
        );
    }

    #[test]
    fn unpacked_size_budget_checks_total_and_overflow() {
        use super::{UnpackedLimitPhase, UnpackedSizeBudget};

        let mut budget = UnpackedSizeBudget::new(Some(10));
        budget
            .charge(4, "a.bin", UnpackedLimitPhase::Extracting)
            .unwrap();
        budget
            .charge(6, "b.bin", UnpackedLimitPhase::Verifying)
            .unwrap();
        assert_eq!(budget.total(), 10);

        let err = budget
            .charge(1, "c.bin", UnpackedLimitPhase::Extracting)
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("exceeds limit while extracting c.bin")
        );

        let mut overflow = UnpackedSizeBudget::new(None);
        overflow
            .charge(u64::MAX, "a.bin", UnpackedLimitPhase::Verifying)
            .unwrap();
        let err = overflow
            .charge(1, "b.bin", UnpackedLimitPhase::Verifying)
            .unwrap_err();
        assert!(err.to_string().contains("overflow while verifying archive"));
    }
}

#[cfg(test)]
mod password_tests {
    use super::Password;
    use zeroize::Zeroizing;

    #[test]
    fn debug_never_prints_the_secret() {
        let password = Password::from("hunter2");
        assert_eq!(format!("{password:?}"), "<redacted>");
        let carrier = Some(password.clone());
        assert!(!format!("{carrier:?}").contains("hunter2"));
    }

    #[test]
    fn every_source_keeps_the_bytes() {
        for password in [
            Password::from("hunter2"),
            Password::from(String::from("hunter2")),
            Password::from(&String::from("hunter2")),
            Password::from(Zeroizing::new(String::from("hunter2"))),
            Password::from(&Password::from("hunter2")),
        ] {
            assert_eq!(password.expose(), "hunter2");
            assert_eq!(password.as_ref(), "hunter2");
            assert_eq!(&*password, "hunter2");
        }
    }

    #[test]
    fn equality_compares_the_whole_secret() {
        assert_eq!(Password::from("same"), Password::from(String::from("same")));
        assert_ne!(Password::from("same"), Password::from("same "));
        assert_ne!(Password::from("same"), Password::from("diff"));
    }

    #[test]
    fn empty_is_a_value_not_a_default() {
        assert_eq!(Password::from("").expose(), "");
        assert!(Password::from("").is_empty());
        assert!(!Password::from("x").is_empty());
        assert_ne!(Password::from(""), Password::from("x"));
    }
}
