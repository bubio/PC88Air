//! Where the settings go, which depends on the environment of the process.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use pc88_app::{AudioBuffer, BootPatch, CpuClock, Volume};
use pc88air::settings;

const FOLDER: &str = if cfg!(windows) {
    "PC88Air"
} else if cfg!(target_os = "macos") {
    "Library/Application Support/PC88Air"
} else {
    ".config/pc88air"
};

/// Runs a test below in a process with only these of the variables set.
fn run(test: &str, variables: &[(&str, &Path)]) -> String {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", test, "--ignored", "--nocapture"]);
    for name in [
        settings::PATH_VARIABLE,
        "HOME",
        "APPDATA",
        "XDG_CONFIG_HOME",
    ] {
        command.env_remove(name);
    }
    let output = command.envs(variables.iter().copied()).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{text}");
    text
}

#[test]
#[ignore = "run by the tests below in a process of its own"]
fn print_path() {
    println!("path={:?};", settings::path());
}

#[test]
#[ignore = "run by the tests below in a process of its own"]
fn save_everything() {
    settings::save_rom_directory(Path::new("roms")).unwrap();
    settings::save_volume(Volume::new(40).unwrap()).unwrap();
    settings::save_audio_buffer(AudioBuffer::Ms100).unwrap();
    settings::save_resume(false).unwrap();
    settings::save_crt_filter(true).unwrap();
    settings::save_scaling(true).unwrap();
    settings::save_choice(BootPatch {
        cpu_clock: Some(CpuClock::Mhz8),
        ..BootPatch::default()
    })
    .unwrap();
}

#[test]
fn the_variable_wins_over_the_folder_of_the_host() {
    let base = std::env::temp_dir();
    let home = if cfg!(windows) { "APPDATA" } else { "HOME" };
    let chosen = base.join("chosen.ini");
    let default = base.join(FOLDER).join("settings.ini");
    let empty = Path::new("");
    let mut cases = vec![
        (
            vec![
                (settings::PATH_VARIABLE, chosen.as_path()),
                (home, base.as_path()),
            ],
            Some(chosen.clone()),
        ),
        (vec![(home, base.as_path())], Some(default.clone())),
        (
            vec![(settings::PATH_VARIABLE, empty), (home, base.as_path())],
            Some(default),
        ),
        (vec![(home, empty)], None::<PathBuf>),
        (vec![], None),
    ];
    if !cfg!(any(windows, target_os = "macos")) {
        cases.push((
            vec![("XDG_CONFIG_HOME", base.as_path()), (home, empty)],
            Some(base.join("pc88air/settings.ini")),
        ));
    }
    for (variables, expected) in cases {
        let text = run("print_path", &variables);
        assert!(
            text.contains(&format!("path={expected:?};")),
            "{variables:?}: {text}"
        );
    }
}

#[test]
fn each_choice_of_the_control_panel_reaches_the_file() {
    let directory =
        std::env::temp_dir().join(format!("pc88air-settings-location-{}", std::process::id()));
    let path = directory.join("settings.ini");
    run("save_everything", &[(settings::PATH_VARIABLE, &path)]);
    let loaded = settings::load(&path);
    fs::remove_dir_all(&directory).unwrap();
    assert_eq!(
        loaded,
        settings::Loaded {
            boot: BootPatch {
                cpu_clock: Some(CpuClock::Mhz8),
                ..BootPatch::default()
            },
            rom_directory: Some("roms".into()),
            volume: Volume::new(40),
            audio_buffer: Some(AudioBuffer::Ms100),
            resume: Some(false),
            crt_filter: Some(true),
            fit_scaling: Some(true),
            warnings: vec![],
        }
    );
}
