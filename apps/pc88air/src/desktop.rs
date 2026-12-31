use crate::automation;
use crate::performance;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{fs, io};

use pc88_app::{BootPatch, Launch, Session, SessionMode, StateError, Volume};
use pc88_sdl::{
    DEFAULT_KEY_CONFIG, KeyConfig, RomSetup, WindowOptions, run_window_with_automation, set_up_rom,
};
use pc88_storage::FsStorage;
use pc88air::cli::parse_desktop;
use pc88air::session_factory::{open_desktop, open_desktop_without_rom};
use pc88air::settings;
use pc88air::{startup_stamp, startup_timing_enabled};

// Keep the file in place across launches. Unlinking it can let another process
// lock a different file at the same path while the first lock is still held.
fn lock_settings(ini: &Path) -> io::Result<Option<fs::File>> {
    let directory = ini
        .parent()
        .ok_or_else(|| io::Error::other("invalid settings path"))?;
    fs::create_dir_all(directory)?;
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("session.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

fn archive_failed_resume(path: &Path) -> io::Result<PathBuf> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("expected a regular checkpoint file"));
    }
    for index in 0..=u32::MAX {
        let backup = if index == 0 {
            path.with_file_name("resume.failed.p88s")
        } else {
            path.with_file_name(format!("resume.failed.{index}.p88s"))
        };
        // Reserve the name exclusively before renaming over our own empty file.
        match fs::File::create_new(&backup) {
            Ok(file) => drop(file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
        if let Err(error) = fs::rename(path, &backup) {
            let _ = fs::remove_file(&backup);
            return Err(error);
        }
        return Ok(backup);
    }
    Err(io::Error::other("no available checkpoint backup name"))
}

fn warn(message: &str) {
    eprintln!("PC88Air: {message}");
    #[cfg(not(test))]
    pc88_sdl::show_warning(message);
}

/// Reads the controller keys, with the problems to report; a file that
/// cannot be read leaves the built-in defaults in effect.
fn key_config(ini: Option<&Path>, writable: bool) -> (KeyConfig, Vec<String>) {
    let Some(path) = ini.and_then(settings::key_config_path) else {
        return (KeyConfig::parse(DEFAULT_KEY_CONFIG).config, Vec::new());
    };
    let mut problems = Vec::new();
    let text = settings::read_or_create_key_config(&path, DEFAULT_KEY_CONFIG, writable)
        .unwrap_or_else(|error| {
            problems.push(format!("{}: {error}", path.display()));
            DEFAULT_KEY_CONFIG.to_owned()
        });
    let loaded = KeyConfig::parse(&text);
    problems.extend(
        loaded
            .warnings
            .iter()
            .map(|warning| format!("{}: {warning}", path.display())),
    );
    (loaded.config, problems)
}

fn resume_slot(
    ini: Option<&Path>,
    enabled: bool,
    restore: bool,
    session: &mut Session,
) -> Option<PathBuf> {
    let ini = ini?;
    let path = ini.with_file_name("resume.p88s");
    if path == ini {
        return None;
    }
    // Keep the destination available when the panel enables saving mid-session.
    if enabled && restore {
        match FsStorage.load_state(&path, session) {
            Ok(saved) => *session = saved,
            Err(StateError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => match archive_failed_resume(&path) {
                Ok(backup) => warn(&format!(
                    "Could not resume. Starting a new session.\n{error}\n\nPrevious session moved to {}",
                    backup.display()
                )),
                Err(reason) => {
                    warn(&format!(
                        "Could not resume. Auto-save disabled for this session.\n{error}\n\nCould not move {}: {reason}",
                        path.display()
                    ));
                    return None;
                }
            },
        }
    }
    Some(path)
}

fn save_resume(path: &Path, session: &Session) -> Result<(), StateError> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory).map_err(StateError::Io)?;
    }
    FsStorage.save_state(path, session)
}

pub fn run(args: &[OsString]) -> ExitCode {
    startup_stamp("desktop_begin");
    let result = if args.len() == 1 && args[0] == "--sdl-smoke-test" {
        // Scripts read the version from this line for SDL3-version.txt.
        pc88_sdl::check_video()
            .map(|()| eprintln!("PC88Air: SDL {} (static)", pc88_sdl::sdl_version()))
    } else {
        start(args)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if args.len() == 1 && args[0] == "--sdl-smoke-test" {
                eprintln!("PC88Air: {error}");
            } else {
                warn(&error);
            }
            ExitCode::FAILURE
        }
    }
}

fn start(arguments: &[OsString]) -> Result<(), String> {
    let options = parse_desktop(arguments).map_err(|error| error.to_string())?;
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut launch = options
        .resolve(&cwd, &FsStorage)
        .map_err(|error| error.to_string())?;
    let ini = settings::path();
    // Decide ownership once. A secondary window never takes over on exit.
    let (owner, secondary) = match ini.as_deref().map(lock_settings) {
        Some(Ok(file)) => {
            let secondary = file.is_none();
            (file, secondary)
        }
        Some(Err(error)) => {
            warn(&format!(
                "Settings and auto resume disabled for this session.\nCould not lock the settings folder: {error}"
            ));
            (None, false)
        }
        None => (None, false),
    };
    let writable = owner.is_some();
    let saved = ini.as_deref().map(settings::load).unwrap_or_default();
    let (key_config, key_problems) = key_config(ini.as_deref(), writable);
    // Lines skipped in either file are shown once, since a launch from the
    // Dock or Start menu has no console to print them to.
    let problems: Vec<String> = ini
        .as_deref()
        .into_iter()
        .flat_map(|path| {
            saved
                .warnings
                .iter()
                .map(move |warning| format!("{}: {warning}", path.display()))
        })
        .chain(key_problems)
        .collect();
    if !problems.is_empty() {
        warn(&format!(
            "Some settings were ignored.\n{}",
            problems.join("\n")
        ));
    }
    // `-romdir` is remembered once a launch with it succeeds; without it the
    // remembered folder is searched first.
    let mut explicit_rom_directory = options
        .rom_directory
        .is_some()
        .then(|| launch.rhythm_directory.clone());
    if explicit_rom_directory.is_none()
        && let Some(directory) = saved.rom_directory
    {
        launch.prefer_rom_directory(directory);
    }
    if let Some(directory) = ini.as_deref().and_then(Path::parent) {
        launch.fall_back_to_rom_directory(directory.to_owned());
    }
    // The control panel's last choice holds until `--volume` overrides it for a run.
    let volume = options.volume.or(saved.volume).unwrap_or(Volume::DEFAULT);
    let audio_buffer = saved.audio_buffer.unwrap_or_default();
    let resume = saved.resume.unwrap_or(true);
    let crt_filter = saved.crt_filter.unwrap_or(false);
    let fit_scaling = saved.fit_scaling.unwrap_or(false);
    let restore = launch.disks.iter().all(Option::is_none)
        && options.explicit == BootPatch::default()
        && options.config == Default::default();
    let saved = saved.boot;
    let mut without_rom = false;
    let mut started = loop {
        let open = if without_rom {
            open_desktop_without_rom
        } else {
            open_desktop
        };
        match open(Launch {
            rom_directories: &launch.rom_directories,
            rhythm_directory: &launch.rhythm_directory,
            config: settings::boot_config(saved, options.explicit, launch.config),
            mode: SessionMode::Running,
            disks: launch.disks.clone(),
            calendar: None,
        }) {
            Ok(started) => break started,
            Err(
                error @ pc88_app::LaunchError::Storage(
                    pc88_app::storage::StorageError::MissingRom { .. },
                ),
            ) => {
                // A chosen disk starts at once, as it does with a ROM.
                let setup = if launch.disks.iter().any(Option::is_some) {
                    RomSetup::BuiltIn
                } else {
                    set_up_rom().map_err(|reason| format!("{error} ({reason})"))?
                };
                match setup {
                    RomSetup::Folder(directory) => {
                        explicit_rom_directory = Some(directory.clone());
                        launch.rom_directories.clear();
                        launch.prefer_rom_directory(directory);
                    }
                    RomSetup::BuiltIn => {
                        // Remember only a folder that supplied the ROM.
                        explicit_rom_directory = None;
                        without_rom = true;
                    }
                    RomSetup::Quit => return Ok(()),
                }
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    let slot = resume_slot(
        ini.as_deref().filter(|_| writable),
        resume,
        restore,
        &mut started.session,
    );
    started
        .session
        .set_volume(volume)
        .map_err(|error| error.to_string())?;
    if writable
        && let Some(directory) = explicit_rom_directory
        && let Err(error) = settings::save_rom_directory(&directory)
    {
        warn(&format!("Could not save ROM folder.\n{error}"));
    }
    for diagnostic in started.diagnostics {
        eprintln!(
            "PC88Air: {}: {}",
            diagnostic.path.display(),
            diagnostic.reason
        );
    }
    let mut first_present = true;
    let report_audio = startup_timing_enabled();
    let mut audio_started = false;
    let trace = performance::Trace::from_environment().map_err(|error| error.to_string())?;
    let frames = trace.as_ref().map(performance::Trace::recorder);
    let presentations = trace.as_ref().map(performance::Trace::recorder);
    let hosted = run_window_with_automation(
        started.session,
        FsStorage,
        launch.rom_directories,
        WindowOptions {
            save_screenshot: Some(pc88air::save_screenshot),
            input_ready: Some(|| startup_stamp("input_ready")),
            boot_chosen: writable.then_some(settings::save_choice),
            volume_chosen: writable.then_some(settings::save_volume),
            audio_buffer,
            buffer_chosen: writable.then_some(settings::save_audio_buffer),
            auto_resume: writable && resume,
            secondary,
            resume_chosen: slot.is_some().then_some(settings::save_resume),
            key_config,
            crt_filter,
            crt_chosen: writable.then_some(settings::save_crt_filter),
            fit_scaling,
            scaling_chosen: writable.then_some(settings::save_scaling),
            ..WindowOptions::default()
        },
        move |frame| {
            if let Some(frames) = &frames {
                frames.frame(frame);
            }
        },
        move |timing, audio| {
            if let Some(presentations) = &presentations {
                presentations.present(timing, audio);
            }
            if timing.success && first_present {
                first_present = false;
                startup_stamp("first_present");
            }
            if report_audio && audio.requested > 0 && audio.supplied > 0 && !audio_started {
                audio_started = true;
                startup_stamp("first_audio");
            }
        },
        automation::DesktopAutomation::new(launch.mcp_listen, launch.mcp_port),
    );
    if let Some(trace) = trace {
        trace.finish().map_err(|error| error.to_string())?;
    }
    let hosted = hosted?;
    if let Some(error) = hosted.error {
        return Err(error);
    }
    if hosted.media_saved
        && let Some(path) = slot
        && ini
            .as_deref()
            .and_then(|ini| settings::load(ini).resume)
            .unwrap_or(resume)
    {
        save_resume(&path, &hosted.session)
            .map_err(|error| format!("Could not save session.\n{}\n{error}", path.display()))?;
    }
    drop(owner);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pc88_app::{BootConfig, CpuClock, Runtime, RuntimeRequest};
    use std::fs;

    #[test]
    fn desktop_lock_is_exclusive_per_folder_and_released_on_exit() {
        const CHILD: &str = "PC88AIR_LOCK_TEST_CHILD";
        if let Some(dir) = std::env::var_os(CHILD) {
            let dir = PathBuf::from(dir);
            assert!(lock_settings(&dir.join("other.ini")).unwrap().is_none());
            assert!(
                lock_settings(&dir.join("independent/settings.ini"))
                    .unwrap()
                    .is_some()
            );
            return;
        }
        let dir = std::env::temp_dir().join(format!("pc88air-lock-{}", std::process::id()));
        let ini = dir.join("settings.ini");
        let owner = lock_settings(&ini).unwrap().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .env(CHILD, &dir)
            .args([
                "--exact",
                "desktop::tests::desktop_lock_is_exclusive_per_folder_and_released_on_exit",
            ])
            .status()
            .unwrap();
        assert!(result.success());
        assert!(dir.join("independent/session.lock").exists());
        drop(owner);
        assert!(lock_settings(&ini).unwrap().is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    fn session(clock: CpuClock) -> Session {
        Session::new(
            BootConfig {
                cpu_clock: clock,
                ..Default::default()
            },
            SessionMode::Running,
            Default::default(),
            Default::default(),
        )
    }

    #[test]
    fn resume_restores_on_empty_launch_and_preserves_unreadable_checkpoint() {
        let dir = std::env::temp_dir().join(format!("pc88air-resume-{}", std::process::id()));
        let ini = dir.join("settings.ini");
        let path = dir.join("resume.p88s");
        let mut game = session(CpuClock::Mhz8);
        let slot = resume_slot(Some(&ini), true, true, &mut game).unwrap();
        assert_eq!(slot, path);
        let runtime = Runtime::start(game, FsStorage, vec![], |_| {}, |_| {}).unwrap();
        runtime
            .send_control(RuntimeRequest::Close { retry: false })
            .unwrap();
        let hosted = runtime.stop().unwrap();
        assert!(hosted.media_saved);
        let mut expected = hosted.session.snapshot();
        expected.mode = SessionMode::Running;
        save_resume(&slot, &hosted.session).unwrap();
        let mut fresh = session(CpuClock::Mhz4);
        let before = fresh.snapshot();
        assert_eq!(
            resume_slot(Some(&ini), true, false, &mut fresh),
            Some(path.clone())
        );
        assert_eq!(fresh.snapshot(), before);
        assert_eq!(
            resume_slot(Some(&ini), false, true, &mut fresh),
            Some(path.clone())
        );
        assert_eq!(fresh.snapshot(), before);
        assert!(resume_slot(Some(&ini), true, true, &mut fresh).is_some());
        assert_eq!(fresh.snapshot(), expected);
        assert_ne!(fresh.snapshot(), before);
        fs::write(&path, b"corrupt").unwrap();
        let backup = dir.join("resume.failed.p88s");
        fs::write(&backup, b"older").unwrap();
        let slot = resume_slot(Some(&ini), true, true, &mut fresh).unwrap();
        assert_eq!(fs::read(backup).unwrap(), b"older");
        assert_eq!(
            fs::read(dir.join("resume.failed.1.p88s")).unwrap(),
            b"corrupt"
        );
        assert!(!path.exists());
        save_resume(&slot, &fresh).unwrap();
        FsStorage.load_state(&path, &fresh).unwrap();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(resume_slot(Some(&ini), true, true, &mut fresh).is_none());
        assert!(path.is_dir());
        fs::remove_dir_all(dir).unwrap();
    }
}
