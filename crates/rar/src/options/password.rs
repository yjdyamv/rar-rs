//! Password value type and validation.

use super::*;

/// A password that wipes its own storage, prints as a placeholder, and cannot
/// be read back by accident.
///
/// `String` is the wrong type for a secret: it is `Clone` for free, prints in
/// full under `{:?}`/`{}`, and leaves its bytes behind when it is dropped
/// (the allocator reuses the block, and core dumps, swap and crash reporters
/// read what is still in it). This wrapper keeps the same ergonomics —
/// `From<&str>`/`From<String>` so builders still take literals, [`Deref`] to
/// `str` so `options.password.as_deref()` keeps working — while making the
/// two dangerous operations explicit:
///
/// * [`Debug`](std::fmt::Debug) prints `<redacted>` and the crate does not
///   implement `Display`, so a password cannot reach a log by accident;
/// * the buffer is zeroized on drop ([`Zeroizing`]), including every clone.
///
/// A copy that leaves the process is out of reach: `-p<value>` on the command
/// line is visible in the process list, and passing a `String` in means the
/// caller's own buffer is the caller's to wipe. What this type guarantees is
/// the copy *this crate* holds.
///
/// Equality is constant-time (`crypto::constant_time_eq`), so comparing options
/// does not leak where two passwords first differ.
///
/// There is no `Default`. Options builders treat an empty password as no
/// password (the same convention as WinRAR), so a [`Password`] stored in an
/// option is always non-empty; a bare value may still be empty if constructed
/// directly, which [`Password::is_empty`] reports.
#[derive(Clone)]
pub struct Password(Zeroizing<String>);

impl Password {
    /// Borrow the plaintext. Use it only where the bytes are genuinely
    /// needed (deriving keys, handing them to a foreign API) — anything that
    /// stores the returned `&str` in a `String` recreates the copy this type
    /// exists to avoid.
    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }

    /// Whether the password contains no bytes. Options builders treat an
    /// empty value as "no password"; this accessor lets callers apply the same
    /// rule to a value they already hold.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Deref for Password {
    type Target = str;

    fn deref(&self) -> &str {
        self.0.as_str()
    }
}

impl AsRef<str> for Password {
    fn as_ref(&self) -> &str {
        self.0.as_str()
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl PartialEq for Password {
    fn eq(&self, other: &Self) -> bool {
        crate::crypto::constant_time_eq(self.0.as_bytes(), other.0.as_bytes())
    }
}

impl Eq for Password {}

impl From<&str> for Password {
    fn from(password: &str) -> Self {
        Self(Zeroizing::new(password.to_owned()))
    }
}

impl From<String> for Password {
    fn from(password: String) -> Self {
        Self(Zeroizing::new(password))
    }
}

impl From<&String> for Password {
    fn from(password: &String) -> Self {
        Self::from(password.as_str())
    }
}

impl From<Zeroizing<String>> for Password {
    fn from(password: Zeroizing<String>) -> Self {
        Self(password)
    }
}

impl From<&Password> for Password {
    fn from(password: &Password) -> Self {
        password.clone()
    }
}

/// The RAR5 key-derivation strength WinRAR writes (`2^15` chained HMAC-SHA256
/// iterations): the default for `CreateOptions::kdf_strength` and for
/// [`WriterOptions::kdf_strength`](crate::WriterOptions::kdf_strength).
///
/// WinRAR exposes no switch to change it, so a different value trades
/// compatibility-neutral cost (every RAR5 reader honours the stored field) for
/// resistance to offline password guessing. The format ceiling is
/// [`MAX_KDF_STRENGTH`](crate::MAX_KDF_STRENGTH).
pub const DEFAULT_KDF_STRENGTH: u8 = ENCR_PBKDF2_ITER_LOG;
