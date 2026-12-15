//! Link/copy redirect members shared by the reader and writer APIs.

use crate::error::RarError;

/// A link/copy redirect member's kind and target.
///
/// Returned by [`EntryMetadata::redirect`](crate::EntryMetadata::redirect).
/// This is data returned by the library, so the struct is `#[non_exhaustive]`:
/// fields can be read directly and new metadata can be added without breaking
/// callers.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Redirect {
    /// What kind of link or copy this member represents.
    pub kind: RedirectType,
    /// Archive member name the link/copy points to.
    pub target: String,
}

/// What kind of link or copy a redirect member represents.
///
/// The numeric wire codes (1–5) are an RAR5 extra-record detail; callers name
/// the kind through this enum instead of spelling magic numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RedirectType {
    /// Unix symbolic link (wire code 1).
    UnixSymlink,
    /// Windows symbolic link (wire code 2).
    WindowsSymlink,
    /// Windows NTFS junction (wire code 3).
    WindowsJunction,
    /// Hard link (wire code 4).
    Hardlink,
    /// File copy (wire code 5).
    FileCopy,
}

impl RedirectType {
    /// Map the RAR5 redirect wire code to its type.
    pub const fn from_code(code: u64) -> Option<Self> {
        match code {
            1 => Some(Self::UnixSymlink),
            2 => Some(Self::WindowsSymlink),
            3 => Some(Self::WindowsJunction),
            4 => Some(Self::Hardlink),
            5 => Some(Self::FileCopy),
            _ => None,
        }
    }

    /// The RAR5 redirect wire code for this type.
    pub const fn code(self) -> u64 {
        match self {
            Self::UnixSymlink => 1,
            Self::WindowsSymlink => 2,
            Self::WindowsJunction => 3,
            Self::Hardlink => 4,
            Self::FileCopy => 5,
        }
    }
}

impl TryFrom<u64> for RedirectType {
    type Error = RarError;

    fn try_from(code: u64) -> Result<Self, Self::Error> {
        Self::from_code(code).ok_or_else(|| {
            RarError::invalid_option(format!(
                "redirect type must be in 1..=5 (Unix symlink, Windows symlink, junction, hardlink, file copy), got {code}"
            ))
        })
    }
}

impl From<RedirectType> for u64 {
    fn from(kind: RedirectType) -> Self {
        kind.code()
    }
}

#[cfg(test)]
mod tests {
    use super::RedirectType;

    #[test]
    fn wire_codes_round_trip_and_reject_unknown_values() {
        for kind in [
            RedirectType::UnixSymlink,
            RedirectType::WindowsSymlink,
            RedirectType::WindowsJunction,
            RedirectType::Hardlink,
            RedirectType::FileCopy,
        ] {
            let code = kind.code();
            assert_eq!(RedirectType::from_code(code), Some(kind));
            assert_eq!(RedirectType::try_from(code).unwrap(), kind);
            assert_eq!(u64::from(kind), code);
        }
        assert_eq!(RedirectType::from_code(0), None);
        assert_eq!(RedirectType::from_code(6), None);
        assert!(RedirectType::try_from(6).is_err());
    }
}
