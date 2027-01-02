//! Boot settings the desktop keeps between runs.
//!
//! Only the desktop reads this file; headless sessions start from their
//! arguments alone so that the same inputs replay identically.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pc88_app::{
    AudioBuffer, BasicMode, BootConfig, BootPatch, BootSource, CpuClock, ExtRamSize, Volume,
};

/// Overrides the settings file location, for tests and portable setups.
pub const PATH_VARIABLE: &str = "PC88AIR_SETTINGS";
const FILE_NAME: &str = "settings.ini";
const KEY_CONFIG_NAME: &str = "keyconfig.ini";

/// Returns the settings file, or `None` if the host gives no place for it.
pub fn path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(PATH_VARIABLE).filter(|path| !path.is_empty()) {
        return Some(path.into());
    }
    default_directory().map(|directory| directory.join(FILE_NAME))
}

#[cfg(windows)]
fn default_directory() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").filter(|path| !path.is_empty())?;
    Some(PathBuf::from(base).join("PC88Air"))
}

#[cfg(target_os = "macos")]
fn default_directory() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|path| !path.is_empty())?;
    Some(PathBuf::from(home).join("Library/Application Support/PC88Air"))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn default_directory() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let home = std::env::var_os("HOME").filter(|path| !path.is_empty())?;
            Some(PathBuf::from(home).join(".config"))
        })?;
    Some(base.join("pc88air"))
}

/// The controller key file, kept beside the settings file.
pub fn key_config_path(settings: &Path) -> Option<PathBuf> {
    settings
        .parent()
        .map(|directory| directory.join(KEY_CONFIG_NAME))
}

/// Reads the controller key file. A missing file reads as `default`, and with
/// `create` that text is first written there so that the user has a file to
/// edit.
///
/// Only the window holding the settings lock should pass `create`, so that no
/// two windows write the file at once.
///
/// # Errors
///
/// Reports a file that cannot be read, or with `create` one that cannot be
/// written. The default text still applies to the session in either case.
pub fn read_or_create_key_config(path: &Path, default: &str, create: bool) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        result => return result,
    }
    if create {
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }
        // A complete temporary file is renamed into place, so a failed write
        // never leaves an empty file that would read as "nothing assigned".
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".tmp");
        let temporary = PathBuf::from(temporary);
        fs::write(&temporary, default)?;
        fs::rename(&temporary, path)?;
    }
    Ok(default.to_owned())
}

/// Settings read from a file, with the problems that were skipped.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Loaded {
    pub boot: BootPatch,
    /// The last `-romdir`, searched first when a launch gives none.
    pub rom_directory: Option<PathBuf>,
    /// The last volume chosen in the control panel.
    pub volume: Option<Volume>,
    pub audio_buffer: Option<AudioBuffer>,
    pub resume: Option<bool>,
    /// The CRT filter switch from the control panel.
    pub crt_filter: Option<bool>,
    /// Whether the picture fills the window instead of a whole multiple.
    pub fit_scaling: Option<bool>,
    pub warnings: Vec<String>,
}

/// Reads saved settings; a missing file means nothing was saved yet.
pub fn load(path: &Path) -> Loaded {
    read(path).unwrap_or_else(|error| Loaded {
        warnings: vec![format!("could not read: {error}")],
        ..Loaded::default()
    })
}

fn read(path: &Path) -> io::Result<Loaded> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(parse(&text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Loaded::default()),
        Err(error) => Err(error),
    }
}

/// Parses `key = value` lines; unknown or invalid lines are reported and skipped.
pub fn parse(text: &str) -> Loaded {
    let mut loaded = Loaded::default();
    // Windows editors may save UTF-8 with a byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let parsed = line
            .split_once('=')
            .map(|(key, value)| (key.trim(), value.trim()))
            .and_then(|(key, value)| apply(&mut loaded, key, value).then_some(()));
        if parsed.is_none() {
            loaded
                .warnings
                .push(format!("line {}: ignored {line:?}", number + 1));
        }
    }
    loaded
}

fn apply(loaded: &mut Loaded, key: &str, value: &str) -> bool {
    let boot = &mut loaded.boot;
    match key {
        "resume" => on_off(value)
            .map(|enabled| loaded.resume = Some(enabled))
            .is_some(),
        "crt_filter" => on_off(value)
            .map(|enabled| loaded.crt_filter = Some(enabled))
            .is_some(),
        "scaling" => {
            loaded.fit_scaling = match value {
                "integer" => Some(false),
                "fit" => Some(true),
                _ => return false,
            };
            true
        }
        "rom_directory" if !value.is_empty() => {
            loaded.rom_directory = Some(value.into());
            true
        }
        "volume" => Volume::parse(value)
            .map(|volume| loaded.volume = Some(volume))
            .is_some(),
        "audio_buffer" => AudioBuffer::parse(value)
            .map(|buffer| loaded.audio_buffer = Some(buffer))
            .is_some(),
        "cpu_clock" => BootPatch::parse(None, Some(value))
            .ok()
            .and_then(|patch| patch.cpu_clock)
            .map(|clock| boot.cpu_clock = Some(clock))
            .is_some(),
        "basic_mode" => BootPatch::parse(Some(value), None)
            .ok()
            .and_then(|patch| patch.basic_mode)
            .map(|mode| boot.basic_mode = Some(mode))
            .is_some(),
        "ext_ram" => ExtRamSize::parse(value)
            .map(|size| boot.ext_ram = Some(size))
            .is_some(),
        "boot_source" => {
            let source = match value {
                "auto" => BootSource::Auto,
                "rom" => BootSource::Rom,
                "disk" => BootSource::Disk,
                _ => return false,
            };
            boot.boot_source = Some(source);
            true
        }
        _ => false,
    }
}

fn on_off(value: &str) -> Option<bool> {
    match value {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// Formats the saved settings; fields never chosen are left out.
pub fn render(boot: BootPatch, rom_directory: Option<&str>, volume: Option<Volume>) -> String {
    let mut text = String::from("# PC88Air settings\n");
    if let Some(directory) = rom_directory {
        text.push_str(&format!("rom_directory = {directory}\n"));
    }
    if let Some(volume) = volume {
        text.push_str(&format!("volume = {}\n", volume.percent()));
    }
    if let Some(clock) = boot.cpu_clock {
        let value = match clock {
            CpuClock::Mhz4 => "4mhz",
            CpuClock::Mhz8 => "8mhz",
        };
        text.push_str(&format!("cpu_clock = {value}\n"));
    }
    if let Some(mode) = boot.basic_mode {
        let value = match mode {
            BasicMode::N => "n-basic",
            BasicMode::V1Soft => "n88-v1s",
            BasicMode::V1Hard => "n88-v1h",
            BasicMode::V2 => "n88-v2",
        };
        text.push_str(&format!("basic_mode = {value}\n"));
    }
    if let Some(source) = boot.boot_source {
        let value = match source {
            BootSource::Auto => "auto",
            BootSource::Rom => "rom",
            BootSource::Disk => "disk",
        };
        text.push_str(&format!("boot_source = {value}\n"));
    }
    if let Some(size) = boot.ext_ram {
        text.push_str(&format!("ext_ram = {}\n", size.name()));
    }
    text
}

/// Merges one chosen setting into the file at `path`.
///
/// # Errors
///
/// Reports a directory or file that cannot be written.
pub fn save_choice_to(path: &Path, choice: BootPatch) -> io::Result<()> {
    update(path, |saved| {
        saved.boot = BootPatch {
            basic_mode: choice.basic_mode.or(saved.boot.basic_mode),
            cpu_clock: choice.cpu_clock.or(saved.boot.cpu_clock),
            boot_source: choice.boot_source.or(saved.boot.boot_source),
            ext_ram: choice.ext_ram.or(saved.boot.ext_ram),
        };
    })
}

/// Records the ROM folder given with `-romdir` in the file at `path`.
///
/// # Errors
///
/// Reports a path that the file cannot hold, or a failed write.
pub fn save_rom_directory_to(path: &Path, directory: &Path) -> io::Result<()> {
    update(path, |saved| {
        saved.rom_directory = Some(directory.to_owned())
    })
}

/// Saves the ROM folder given with `-romdir` to the default location.
///
/// # Errors
///
/// Reports a host without a settings location or a failed write.
pub fn save_rom_directory(directory: &Path) -> Result<(), String> {
    let path = path().ok_or("no settings location")?;
    save_rom_directory_to(&path, directory).map_err(|error| format!("{}: {error}", path.display()))
}

/// Rewrites the file with one change, keeping every other saved setting. A file
/// that cannot be read is left alone, since its settings would be lost.
fn update(path: &Path, change: impl FnOnce(&mut Loaded)) -> io::Result<()> {
    let mut saved = read(path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("could not read the saved settings: {error}"),
        )
    })?;
    change(&mut saved);
    let rom_directory = saved
        .rom_directory
        .as_deref()
        .map(|directory| {
            // One trimmed line per value: a path the line cannot carry is refused.
            directory
                .to_str()
                .filter(|text| *text == text.trim() && !text.contains(['\r', '\n']))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("cannot save ROM folder {}", directory.display()),
                    )
                })
        })
        .transpose()?;
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    // Replacing a complete temporary file keeps the old settings if writing fails.
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    let mut text = render(saved.boot, rom_directory, saved.volume);
    for (key, value) in [("resume", saved.resume), ("crt_filter", saved.crt_filter)] {
        if let Some(enabled) = value {
            let value = if enabled { "on" } else { "off" };
            text.push_str(&format!("{key} = {value}\n"));
        }
    }
    if let Some(buffer) = saved.audio_buffer {
        text.push_str(&format!("audio_buffer = {}\n", buffer.millis()));
    }
    if let Some(fit) = saved.fit_scaling {
        let value = if fit { "fit" } else { "integer" };
        text.push_str(&format!("scaling = {value}\n"));
    }
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path)
}

/// Records a volume chosen in the control panel in the file at `path`.
///
/// # Errors
///
/// Reports a directory or file that cannot be written.
pub fn save_volume_to(path: &Path, volume: Volume) -> io::Result<()> {
    update(path, |saved| saved.volume = Some(volume))
}

/// Saves a volume chosen in the control panel to the default location.
///
/// # Errors
///
/// Reports a host without a settings location or a failed write.
pub fn save_volume(volume: Volume) -> Result<(), String> {
    let path = path().ok_or("no settings location")?;
    save_volume_to(&path, volume).map_err(|error| format!("{}: {error}", path.display()))
}

/// Saves the audio buffer length.
///
/// # Errors
/// Reports a missing settings location or a failed write.
pub fn save_audio_buffer(buffer: AudioBuffer) -> Result<(), String> {
    let path = path().ok_or("no settings location")?;
    update(&path, |saved| saved.audio_buffer = Some(buffer))
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Saves the automatic resume preference.
///
/// # Errors
/// Reports a missing settings location or a failed write.
pub fn save_resume(enabled: bool) -> Result<(), String> {
    let path = path().ok_or("no settings location")?;
    update(&path, |saved| saved.resume = Some(enabled))
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Saves the CRT filter switch.
///
/// # Errors
/// Reports a missing settings location or a failed write.
pub fn save_crt_filter(enabled: bool) -> Result<(), String> {
    let path = path().ok_or("no settings location")?;
    update(&path, |saved| saved.crt_filter = Some(enabled))
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Saves the scaling choice.
///
/// # Errors
/// Reports a missing settings location or a failed write.
pub fn save_scaling(fit: bool) -> Result<(), String> {
    let path = path().ok_or("no settings location")?;
    update(&path, |saved| saved.fit_scaling = Some(fit))
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Saves a setting chosen in the control panel to the default location.
///
/// # Errors
///
/// Reports a host without a settings location or a failed write.
pub fn save_choice(choice: BootPatch) -> Result<(), String> {
    let path = path().ok_or("no settings location")?;
    save_choice_to(&path, choice).map_err(|error| format!("{}: {error}", path.display()))
}

/// Applies saved settings under the explicit command-line options.
pub fn boot_config(saved: BootPatch, explicit: BootPatch, base: BootConfig) -> BootConfig {
    base.with_patch(saved).with_patch(explicit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(
        basic_mode: Option<BasicMode>,
        cpu_clock: Option<CpuClock>,
        boot_source: Option<BootSource>,
    ) -> BootPatch {
        BootPatch {
            basic_mode,
            cpu_clock,
            boot_source,
            ext_ram: None,
        }
    }

    #[test]
    fn rendered_settings_parse_back() {
        let all = patch(
            Some(BasicMode::V1Soft),
            Some(CpuClock::Mhz8),
            Some(BootSource::Auto),
        );
        let volume = Volume::new(35);
        assert_eq!(
            parse(&render(all, Some("ROM フォルダー/a=b"), volume)),
            Loaded {
                boot: all,
                rom_directory: Some("ROM フォルダー/a=b".into()),
                volume,
                audio_buffer: None,
                resume: None,
                crt_filter: None,
                fit_scaling: None,
                warnings: vec![]
            }
        );
    }

    #[test]
    fn invalid_lines_are_reported_and_valid_ones_kept() {
        let loaded = parse("cpu_clock = 9mhz\nfoo\nboot_source=rom\nvolume = 101\n");
        assert_eq!(loaded.boot, patch(None, None, Some(BootSource::Rom)));
        assert_eq!(loaded.volume, None);
        assert_eq!(loaded.warnings.len(), 3);
    }

    #[test]
    fn scaling_accepts_only_its_two_names() {
        assert_eq!(parse("scaling = integer").fit_scaling, Some(false));
        assert_eq!(parse("scaling = fit").fit_scaling, Some(true));
        let unknown = parse("scaling = 1.5");
        assert_eq!((unknown.fit_scaling, unknown.warnings.len()), (None, 1));
    }

    #[test]
    fn audio_buffer_accepts_only_its_four_lengths() {
        for buffer in AudioBuffer::ALL {
            let loaded = parse(&format!("audio_buffer = {}", buffer.millis()));
            assert_eq!(loaded.audio_buffer, Some(buffer));
        }
        let unknown = parse("audio_buffer = 60");
        assert_eq!((unknown.audio_buffer, unknown.warnings.len()), (None, 1));
    }

    #[test]
    fn explicit_options_win_over_saved_settings() {
        let saved = patch(
            Some(BasicMode::N),
            Some(CpuClock::Mhz8),
            Some(BootSource::Rom),
        );
        let explicit = patch(None, Some(CpuClock::Mhz4), None);
        let config = boot_config(saved, explicit, BootConfig::default());
        assert_eq!(
            (config.basic_mode, config.cpu_clock, config.boot_source),
            (BasicMode::N, CpuClock::Mhz4, BootSource::Rom)
        );
    }

    #[test]
    fn choices_merge_into_the_saved_file() {
        let directory =
            std::env::temp_dir().join(format!("pc88air-settings-{}", std::process::id()));
        let path = directory.join("nested").join(FILE_NAME);
        save_choice_to(&path, patch(None, Some(CpuClock::Mhz8), None)).unwrap();
        save_choice_to(&path, patch(None, None, Some(BootSource::Auto))).unwrap();
        let loaded = load(&path);
        fs::remove_dir_all(&directory).unwrap();
        assert_eq!(
            loaded.boot,
            patch(None, Some(CpuClock::Mhz8), Some(BootSource::Auto))
        );
    }

    #[test]
    fn rom_directory_and_choices_keep_each_other() {
        let directory =
            std::env::temp_dir().join(format!("pc88air-settings-rom-{}", std::process::id()));
        let path = directory.join(FILE_NAME);
        let roms = directory.join("roms");
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            &path,
            "resume = off\naudio_buffer = 150\ncrt_filter = on\nscaling = fit\n",
        )
        .unwrap();
        save_choice_to(&path, patch(None, Some(CpuClock::Mhz8), None)).unwrap();
        save_rom_directory_to(&path, &roms).unwrap();
        save_volume_to(&path, Volume::new(40).unwrap()).unwrap();
        save_choice_to(&path, patch(Some(BasicMode::N), None, None)).unwrap();
        let refused = save_rom_directory_to(&path, Path::new(" padded "));
        let loaded = load(&path);
        fs::remove_dir_all(&directory).unwrap();
        assert!(refused.is_err());
        assert_eq!(
            loaded,
            Loaded {
                boot: patch(Some(BasicMode::N), Some(CpuClock::Mhz8), None),
                rom_directory: Some(roms),
                volume: Volume::new(40),
                audio_buffer: Some(AudioBuffer::Ms150),
                resume: Some(false),
                crt_filter: Some(true),
                fit_scaling: Some(true),
                warnings: vec![]
            }
        );
    }

    #[test]
    fn a_missing_key_config_is_created_with_the_default() {
        let directory =
            std::env::temp_dir().join(format!("pc88air-keyconfig-new-{}", std::process::id()));
        let path = directory.join("nested").join(KEY_CONFIG_NAME);
        let text = read_or_create_key_config(&path, "a = space\n", true).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        fs::remove_dir_all(&directory).unwrap();
        assert_eq!(
            (text.as_str(), written.as_str()),
            ("a = space\n", "a = space\n")
        );
    }

    #[test]
    fn an_edited_key_config_is_kept() {
        let directory =
            std::env::temp_dir().join(format!("pc88air-keyconfig-edit-{}", std::process::id()));
        let path = directory.join(KEY_CONFIG_NAME);
        fs::create_dir_all(&directory).unwrap();
        fs::write(&path, "a = esc\n").unwrap();
        let text = read_or_create_key_config(&path, "a = space\n", true).unwrap();
        fs::remove_dir_all(&directory).unwrap();
        assert_eq!(text, "a = esc\n");
    }

    #[test]
    fn a_window_without_the_settings_lock_reads_the_default_without_writing() {
        let directory =
            std::env::temp_dir().join(format!("pc88air-keyconfig-read-{}", std::process::id()));
        let path = directory.join(KEY_CONFIG_NAME);
        let text = read_or_create_key_config(&path, "a = space\n", false).unwrap();
        assert_eq!((text.as_str(), directory.exists()), ("a = space\n", false));
    }

    #[test]
    fn the_key_config_sits_beside_the_settings() {
        assert_eq!(
            key_config_path(Path::new("/config/PC88Air/settings.ini")),
            Some(PathBuf::from("/config/PC88Air/keyconfig.ini"))
        );
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_first_line() {
        let loaded = parse("\u{feff}resume = off\n");
        assert_eq!((loaded.resume, loaded.warnings.len()), (Some(false), 0));
    }

    #[test]
    fn missing_file_loads_nothing() {
        let loaded = load(Path::new("/nonexistent/pc88air/settings.ini"));
        assert_eq!(loaded, Loaded::default());
    }

    #[test]
    fn every_boot_choice_survives_the_file() {
        for source in [BootSource::Auto, BootSource::Rom, BootSource::Disk] {
            for size in [ExtRamSize::None, ExtRamSize::Kb128, ExtRamSize::Mb1] {
                let boot = BootPatch {
                    ext_ram: Some(size),
                    ..patch(None, None, Some(source))
                };
                let loaded = parse(&render(boot, None, None));
                assert_eq!((loaded.boot, loaded.warnings), (boot, vec![]));
            }
        }
    }

    #[test]
    fn an_empty_rom_directory_is_reported_and_ignored() {
        let loaded = parse("rom_directory =\n");
        assert_eq!(loaded.rom_directory, None);
        assert_eq!(loaded.warnings, ["line 1: ignored \"rom_directory =\""]);
    }

    #[test]
    fn an_unreadable_file_is_reported_and_never_overwritten() {
        let directory =
            std::env::temp_dir().join(format!("pc88air-unreadable-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(FILE_NAME);
        fs::write(&path, b"resume = on\n\xff").unwrap();
        let loaded = load(&path);
        let saved = save_volume_to(&path, Volume::new(40).unwrap());
        let keys = read_or_create_key_config(&path, "a = space\n", true);
        let kept = fs::read(&path).unwrap();
        fs::remove_dir_all(&directory).unwrap();
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.warnings[0].starts_with("could not read: "));
        assert_eq!(saved.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(keys.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(kept, b"resume = on\n\xff");
    }
}
