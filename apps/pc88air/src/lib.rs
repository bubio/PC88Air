//! Launcher composition for headless sessions.

pub mod cli;
pub mod session_factory;
pub mod settings;

/// Emits an opt-in startup marker from the Windows monotonic counter.
#[cfg(windows)]
pub fn startup_stamp(phase: &str) {
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };

    if !startup_timing_enabled() {
        return;
    }
    let (mut tick, mut frequency) = (0, 0);
    // Both counters write into valid local buffers.
    if unsafe {
        QueryPerformanceCounter(&raw mut tick) != 0
            && QueryPerformanceFrequency(&raw mut frequency) != 0
    } {
        eprintln!("PC88Air startup {phase} counter={tick} frequency={frequency}");
    }
}

/// Emits an opt-in startup marker from the host monotonic clock.
///
/// The counter is in nanoseconds, so the reported frequency is fixed.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn startup_stamp(phase: &str) {
    if !startup_timing_enabled() {
        return;
    }
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // The raw monotonic clock exists on every supported macOS and Linux, and
    // `now` is a valid local buffer for the duration of the call.
    #[cfg(target_os = "macos")]
    let clock = libc::CLOCK_UPTIME_RAW;
    #[cfg(target_os = "linux")]
    let clock = libc::CLOCK_MONOTONIC_RAW;
    if unsafe { libc::clock_gettime(clock, &raw mut now) } == 0 {
        let tick = i128::from(now.tv_sec) * 1_000_000_000 + i128::from(now.tv_nsec);
        eprintln!("PC88Air startup {phase} counter={tick} frequency=1000000000");
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn startup_stamp(_: &str) {}

pub fn startup_timing_enabled() -> bool {
    std::env::var_os("PC88AIR_STARTUP_TIMING").is_some_and(|value| value == "1")
}

use pc88_app::{Launch, LaunchError, SessionMode, StartedSession, open_session};
use pc88_storage::FsStorage;

/// Creates a headless guest using the fixed RTC seed.
///
/// # Errors
///
/// Reports invalid startup assets or media selections.
pub fn open_headless(mut launch: Launch<'_>) -> Result<StartedSession, LaunchError> {
    launch.mode = SessionMode::Headless;
    launch.calendar = None;
    open_session(&FsStorage, &FsStorage, launch)
}

/// Saves the displayed guest frame under Pictures/PC88Air.
///
/// # Errors
/// Reports an unavailable home directory, clock or file system error.
pub fn save_screenshot(
    frame: &pc88_app::Frame,
    disk: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(variable)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{variable} is not set"))?;
    let folder = std::path::PathBuf::from(home).join("Pictures/PC88Air");
    #[cfg(windows)]
    let now = session_factory::host_calendar();
    #[cfg(not(windows))]
    let now = session_factory::host_calendar().ok_or("Local time unavailable")?;
    let name = disk
        .and_then(std::path::Path::file_stem)
        .and_then(|stem| stem.to_str())
        .unwrap_or("PC88Air");
    let name: String = name.chars().take(64).collect();
    let stem = format!(
        "{name}-20{:02}{:02}{:02}-{:02}{:02}{:02}",
        now.year, now.month, now.day, now.hour, now.minute, now.second
    );
    let png = pc88_app::encode_png(frame).map_err(|error| error.to_string())?;
    write_screenshot(&folder, &stem, &png).map_err(|error| format!("{}: {error}", folder.display()))
}

fn write_screenshot(
    folder: &std::path::Path,
    stem: &str,
    png: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    use std::fs::{self, File};
    use std::io::{ErrorKind, Write};
    fs::create_dir_all(folder)?;
    let mut path = folder.join(format!("{stem}.png"));
    let mut suffix = 1;
    loop {
        match File::create_new(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(png) {
                    drop(file);
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                path = folder.join(format!("{stem}-{suffix}.png"));
                suffix += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod screenshot_tests {
    #[test]
    fn repeated_captures_preserve_both_files() {
        let dir = std::env::temp_dir().join(format!("pc88air-shots-{}", std::process::id()));
        let first = super::write_screenshot(&dir, "ゲーム", b"one").unwrap();
        let second = super::write_screenshot(&dir, "ゲーム", b"two").unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        std::fs::remove_file(first).unwrap();
        std::fs::remove_file(second).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
