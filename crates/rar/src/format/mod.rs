//! Format implementations: RAR 1.3/1.4 (the `RE~^` family), RAR4 (the
//! legacy `Rar!\x1a\x07\x00` container family) and RAR5 (the modern
//! container, including RAR7 v70 members). Internal home of the historical
//! `crate::format::rar4` / `crate::rar50` module trees.

// The trees are `pub(crate)` (ADR 0007 retired the downstream `raw`
// feature); wire-level helpers needed outside the crate are re-exported
// through `wire`, and the remaining constants/helpers stay crate-internal.

pub(crate) mod dispatch;
pub(crate) mod legacy_names;
pub mod rar13;
pub mod rar4;
pub mod rar5;

impl crate::version::ArchiveFamily {
    pub(crate) const fn capabilities(self) -> &'static crate::version::ContainerCapabilities {
        match self {
            Self::Rar13To14 => &rar13::policy::CAPABILITIES,
            Self::Rar15To40 => &rar4::policy::CAPABILITIES,
            Self::Rar5Plus => &rar5::policy::CAPABILITIES,
        }
    }
}
