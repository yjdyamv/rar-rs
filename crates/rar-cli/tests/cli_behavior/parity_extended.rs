//! Extended WinRAR CLI parity tests grouped by behavior.

mod archive_layout;
mod create;
mod damaged_archives;
mod extract;
mod filesystem;
mod listing;
mod metadata;
mod read_only;
mod recovery;
mod switches;
mod update;
mod volume_listing;
mod volumes;

/// SFX archives take the platform's executable extension (`.exe` on Windows,
/// `.sfx` elsewhere), matching official `rar s` / `a -sfx`.
fn sfx_ext() -> &'static str {
    if cfg!(windows) { "exe" } else { "sfx" }
}
