//! SDL host adapter for the desktop.
//!
//! SDL 3 is built from the pinned `sdl3-src` and linked statically on every
//! OS (the workspace `sdl3` dependency enables `build-from-source-static`),
//! so it is always present and no library is loaded at run time.

mod audio;
mod controls;
mod crt;
mod gamepad;
mod input;
#[cfg(target_os = "linux")]
mod locale;
mod rom_setup;
mod rows;
mod status;
mod window;

pub use audio::AudioMetrics;
pub use gamepad::{DEFAULT_KEY_CONFIG, KeyConfig, LoadedKeyConfig};
pub use rom_setup::{RomSetup, set_up_rom};
pub use window::{PresentationTiming, WindowOptions, run_window, run_window_with_automation};

/// Shows a diagnostic outside the window lifetime.
pub fn show_warning(message: &str) {
    use sdl3::messagebox::{MessageBoxFlag, show_simple_message_box};
    let _ = show_simple_message_box(MessageBoxFlag::WARNING, "PC88Air", message, None);
}

/// The version of the linked SDL, as `major.minor.patch`.
#[must_use]
pub fn sdl_version() -> String {
    sdl3::version::version().to_string()
}

/// Initializes SDL video and opens a hidden window on the calling thread.
///
/// # Errors
///
/// Returns an SDL diagnostic if initialization or window creation fails.
pub fn check_video() -> Result<(), String> {
    let sdl = sdl3::init().map_err(|error| error.to_string())?;
    let video = sdl.video().map_err(|error| error.to_string())?;
    let _window = video
        .window("PC88Air SDL check", 64, 64)
        .hidden()
        .build()
        .map_err(|error| error.to_string())?;
    Ok(())
}
