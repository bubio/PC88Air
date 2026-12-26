use std::path::{Path, PathBuf};

use pc88_app::storage::{RhythmLoad, RomLoad, RomStorage, StorageError};
use pc88_app::{Launch, LaunchError, SessionMode, StartedSession, open_session};
use pc88_storage::FsStorage;

/// Supplies the built-in boot ROM in place of the user's ROM files.
struct BuiltinRom;

impl RomStorage for BuiltinRom {
    fn read_roms(&self, _: &[PathBuf]) -> Result<RomLoad, StorageError> {
        Ok(RomLoad::builtin_boot())
    }

    fn read_rhythm(&self, directory: &Path) -> RhythmLoad {
        FsStorage.read_rhythm(directory)
    }
}

/// Creates a running desktop session, taking one host RTC reading at startup.
///
/// # Errors
///
/// Reports invalid startup assets, media selections or a bad RTC seed.
pub fn open_desktop(launch: Launch<'_>) -> Result<StartedSession, LaunchError> {
    open(&FsStorage, launch)
}

/// Creates the same session with the built-in boot ROM, ignoring ROM files.
///
/// # Errors
///
/// Reports invalid media selections or a bad RTC seed.
pub fn open_desktop_without_rom(launch: Launch<'_>) -> Result<StartedSession, LaunchError> {
    open(&BuiltinRom, launch)
}

fn open(
    rom_storage: &impl RomStorage,
    mut launch: Launch<'_>,
) -> Result<StartedSession, LaunchError> {
    launch.mode = SessionMode::Running;
    #[cfg(windows)]
    launch.calendar.get_or_insert_with(host_calendar);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if launch.calendar.is_none() {
        launch.calendar = host_calendar();
    }
    open_session(rom_storage, &FsStorage, launch)
}

#[cfg(windows)]
pub(crate) fn host_calendar() -> pc88_app::Calendar {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;

    let mut time = SYSTEMTIME::default();
    // GetLocalTime writes a complete SYSTEMTIME to this valid buffer.
    unsafe { GetLocalTime(&raw mut time) };
    pc88_app::Calendar {
        year: (time.wYear % 100) as u8,
        month: time.wMonth as u8,
        day: time.wDay as u8,
        weekday: time.wDayOfWeek as u8,
        hour: time.wHour as u8,
        minute: time.wMinute as u8,
        second: time.wSecond as u8,
    }
}

/// Reads the local time; `None` keeps the fixed headless seed if it fails.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn host_calendar() -> Option<pc88_app::Calendar> {
    // SAFETY: `time` accepts a null output pointer, and `localtime_r` fills the
    // valid local `tm` from the valid local `now`; a null result means failure.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut local: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&raw const now, &raw mut local).is_null())
            .then(|| calendar_from_tm(&local))
    }
}

/// Converts a broken-down local time to the guest RTC fields.
///
/// A leap second (`tm_sec == 60`) is held at 59 because the RTC counts to 59.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn calendar_from_tm(time: &libc::tm) -> pc88_app::Calendar {
    let field = |value: i32| u8::try_from(value).unwrap_or(0);
    pc88_app::Calendar {
        year: field((time.tm_year + 1900).rem_euclid(100)),
        month: field(time.tm_mon + 1),
        day: field(time.tm_mday),
        weekday: field(time.tm_wday),
        hour: field(time.tm_hour),
        minute: field(time.tm_min),
        second: field(time.tm_sec.min(59)),
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    fn tm(year: i32, month: i32, day: i32, weekday: i32, hms: (i32, i32, i32)) -> libc::tm {
        // SAFETY: `tm` is a plain C struct for which all-zero bytes are valid.
        let mut time: libc::tm = unsafe { std::mem::zeroed() };
        time.tm_year = year - 1900;
        time.tm_mon = month - 1;
        time.tm_mday = day;
        time.tm_wday = weekday;
        (time.tm_hour, time.tm_min, time.tm_sec) = hms;
        time
    }

    fn calendar(fields: [u8; 7]) -> pc88_app::Calendar {
        let [year, month, day, weekday, hour, minute, second] = fields;
        pc88_app::Calendar {
            year,
            month,
            day,
            weekday,
            hour,
            minute,
            second,
        }
    }

    #[test]
    fn converts_new_year_eve_and_new_year_on_a_sunday() {
        assert_eq!(
            calendar_from_tm(&tm(1999, 12, 31, 5, (23, 59, 59))),
            calendar([99, 12, 31, 5, 23, 59, 59])
        );
        assert_eq!(
            calendar_from_tm(&tm(2023, 1, 1, 0, (0, 0, 0))),
            calendar([23, 1, 1, 0, 0, 0, 0])
        );
    }

    #[test]
    fn keeps_two_digit_years_across_the_century() {
        assert_eq!(
            calendar_from_tm(&tm(2000, 2, 29, 2, (12, 34, 56))),
            calendar([0, 2, 29, 2, 12, 34, 56])
        );
    }

    #[test]
    fn holds_a_leap_second_at_59() {
        assert_eq!(
            calendar_from_tm(&tm(2016, 12, 31, 6, (23, 59, 60))).second,
            59
        );
    }

    #[test]
    fn reads_the_host_clock() {
        let now = host_calendar().expect("the host has a local time");
        assert!((1..=12).contains(&now.month), "{now:?}");
        assert!(now.weekday <= 6, "{now:?}");
    }
}
