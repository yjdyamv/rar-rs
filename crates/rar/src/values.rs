//! Shared input value types used by both the public option builders and the
//! lower layers. They live below `archive` so `format` and `engine` can name
//! them without turning them into raw primitives.

use crate::error::RarError;

/// A validated archive-member compression level in the range `0..=5`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CompressionLevel(u8);

impl CompressionLevel {
    /// Store input without compression.
    pub const STORE: Self = Self(0);
    /// Fastest compression.
    pub const FASTEST: Self = Self(1);
    /// Fast compression.
    pub const FAST: Self = Self(2);
    /// Normal compression, used by default.
    pub const NORMAL: Self = Self(3);
    /// Good compression.
    pub const GOOD: Self = Self(4);
    /// Best compression.
    pub const BEST: Self = Self(5);

    /// Return the numeric compression level.
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Default for CompressionLevel {
    fn default() -> Self {
        Self::NORMAL
    }
}

impl std::fmt::Display for CompressionLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for CompressionLevel {
    type Err = RarError;

    fn from_str(spec: &str) -> Result<Self, Self::Err> {
        let value: u8 = spec
            .trim()
            .parse()
            .map_err(|_| RarError::invalid_option(format!("invalid compression level: {spec}")))?;
        Self::try_from(value)
    }
}

impl TryFrom<u8> for CompressionLevel {
    type Error = RarError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if value <= Self::BEST.get() {
            Ok(Self(value))
        } else {
            Err(RarError::invalid_option(format!(
                "compression level must be in 0..=5, got {value}"
            )))
        }
    }
}

impl From<CompressionLevel> for u8 {
    fn from(level: CompressionLevel) -> Self {
        level.get()
    }
}

/// Controls whether and where solid compression chains are reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SolidMode {
    /// Do not share compression state between members.
    #[default]
    Disabled,
    /// Keep one solid chain across the archive, including volume boundaries.
    Continuous,
    /// Reset the solid chain at every volume boundary.
    PerVolume,
    /// Reset the solid chain when the next member's extension changes.
    PerExtension,
}

impl SolidMode {
    /// Whether consecutive compressed members share one solid chain.
    pub(crate) fn is_solid(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    /// Runtime chain-reset policy derived from this mode.
    pub(crate) fn reset(self) -> crate::options::SolidReset {
        match self {
            Self::Disabled | Self::Continuous => crate::options::SolidReset::Continuous,
            Self::PerVolume => crate::options::SolidReset::PerVolume,
            Self::PerExtension => crate::options::SolidReset::PerExtension,
        }
    }
}
