//! CLI compatibility fixtures for QUASI88 b74475c.

use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::slice;

use pc88_app::storage::{
    MediaLoad, MediaSource, MediaStorage, RomStorage, StorageError, WriteBack,
};
use pc88_app::{
    BasicMode, BootConfig, BootSource, CpuClock, ExtRamSize, Launch, ResolvedSource, SessionMode,
    SoundChip,
};
use pc88_storage::FsStorage;
use pc88air::cli::{CliError, parse_desktop};
use pc88air::open_headless;
use serde_json::{Value, json};

const ROM: BootSource = BootSource::Rom;
const DISK: BootSource = BootSource::Disk;
const AUTO: BootSource = BootSource::Auto;
const V2: BasicMode = BasicMode::V2;
const MHZ4: CpuClock = CpuClock::Mhz4;
const MHZ8: CpuClock = CpuClock::Mhz8;
const MULTI: &str = "複数 イメージ.d88";
const SINGLE: &str = "single.d88";

type SelectedImage = (&'static str, usize, &'static [u8]);

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    args: &'static [&'static str],
    config: BootConfig,
    disks: [Option<SelectedImage>; 2],
    source: ResolvedSource,
}

const fn boot(basic_mode: BasicMode, cpu_clock: CpuClock, boot_source: BootSource) -> BootConfig {
    BootConfig {
        basic_mode,
        cpu_clock,
        boot_source,
        sound_chip: SoundChip::Ym2608,
        ext_ram: ExtRamSize::Kb128,
    }
}

#[test]
fn desktop_selects_ym2203_explicitly() {
    assert_eq!(
        parse_desktop(&[]).unwrap().config.sound_chip,
        SoundChip::Ym2608
    );
    let options = parse_desktop(&[OsString::from("--ym2203")]).unwrap();
    assert_eq!(options.config.resolve(true).sound_chip, SoundChip::Ym2203);
}

const ONE: SelectedImage = (MULTI, 0, b"First");
const TWO: SelectedImage = (MULTI, 1, b"Second");
const OTHER: SelectedImage = (SINGLE, 0, b"Other");

const CASES: &[Case] = &[
    Case {
        name: "defaults",
        args: &[],
        config: boot(V2, MHZ4, AUTO),
        disks: [None, None],
        source: ResolvedSource::Rom,
    },
    // getconf.c converts explicit numbers to zero-based indices. In fname.c,
    // only an unspecified number enables the second-image auto assignment.
    Case {
        name: "same file with omitted image",
        args: &[MULTI],
        config: boot(V2, MHZ4, AUTO),
        disks: [Some(ONE), Some(TWO)],
        source: ResolvedSource::Disk,
    },
    Case {
        name: "same file with explicit first image",
        args: &[MULTI, "1"],
        config: boot(V2, MHZ4, AUTO),
        disks: [Some(ONE), None],
        source: ResolvedSource::Disk,
    },
    Case {
        name: "same file repeated without images",
        args: &[MULTI, MULTI],
        config: boot(V2, MHZ4, AUTO),
        disks: [Some(ONE), Some(TWO)],
        source: ResolvedSource::Disk,
    },
    Case {
        name: "two images in a single file, reversed",
        args: &["-diskboot", MULTI, "2", "1"],
        config: boot(V2, MHZ4, DISK),
        disks: [Some(TWO), Some(ONE)],
        source: ResolvedSource::Disk,
    },
    Case {
        name: "QUASI88 base-zero image number",
        args: &[MULTI, "0x2"],
        config: boot(V2, MHZ4, AUTO),
        disks: [Some(TWO), None],
        source: ResolvedSource::Disk,
    },
    Case {
        name: "two files with explicit modes",
        args: &["-8mhz", "-v1s", MULTI, "2", SINGLE],
        config: boot(BasicMode::V1Soft, MHZ8, AUTO),
        disks: [Some(TWO), Some(OTHER)],
        source: ResolvedSource::Disk,
    },
    Case {
        name: "last switch in each option group wins",
        args: &[
            "-diskboot",
            "-romboot",
            "-v1h",
            "-n",
            "-8mhz",
            "-4mhz",
            SINGLE,
        ],
        config: boot(BasicMode::N, MHZ4, ROM),
        disks: [Some(OTHER), None],
        source: ResolvedSource::Rom,
    },
    Case {
        name: "one-image container has no second drive",
        args: &["-v1h", SINGLE],
        config: boot(BasicMode::V1Hard, MHZ4, AUTO),
        disks: [Some(OTHER), None],
        source: ResolvedSource::Disk,
    },
];

// PC88Air diagnoses invalid image numbers instead of using QUASI88's fallback.
const INVALID: &[(&[&str], &str)] = &[
    (&[MULTI, "0"], "image"),
    (&[MULTI, "-1"], "image"),
    (&[MULTI, "3"], "image"),
    (&[MULTI, "1", "2", "1"], "drive"),
    (&["-16mhz"], "-16mhz"),
    (&["-romdir"], "-romdir"),
    (&["broken.d88"], "broken.d88"),
];

struct Assets {
    root: PathBuf,
    other: PathBuf,
}

impl Assets {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("pc88air-cli-{label}-{}", std::process::id()));
        let other = root.join("指定 ROM とディスク");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(root.join("N88.ROM"), [0xf3, 0x76]).unwrap();
        fs::write(root.join("N80.ROM"), [0xf3, 0x76]).unwrap();
        fs::write(other.join("N88.ROM"), [0x76]).unwrap();
        fn image(label: &[u8]) -> Vec<u8> {
            let mut bytes = vec![0; 0x2b0];
            bytes[..label.len()].copy_from_slice(label);
            bytes[0x1c..0x20].copy_from_slice(&0x2b0_u32.to_le_bytes());
            bytes
        }
        let mut multi = image(b"First");
        multi.extend(image(b"Second"));
        fs::write(root.join(MULTI), multi).unwrap();
        fs::write(root.join(SINGLE), image(b"Other")).unwrap();
        fs::write(other.join(SINGLE), image(b"Search")).unwrap();
        fs::write(other.join("only there.d88"), image(b"Search")).unwrap();
        fs::write(root.join("broken.d88"), "bad D88").unwrap();
        Self { root, other }
    }
}

impl Drop for Assets {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn mcp_launch_defaults_and_media_are_visible_over_stdio() {
    let assets = Assets::new("mcp");
    let rom_directory = assets.other.as_os_str();
    let mut first_image = assets.root.join(MULTI).into_os_string();
    first_image.push(":1");
    for mode in [None, Some("n88-v1s")] {
        for clock in [None, Some("8mhz")] {
            for drive_mask in 0..4 {
                let mut command = Command::new(env!("CARGO_BIN_EXE_pc88air"));
                command
                    .current_dir(&assets.root)
                    .args(["mcp", "--rom-dir"])
                    .arg(rom_directory);
                if let Some(mode) = mode {
                    command.args(["--mode", mode]);
                }
                if let Some(clock) = clock {
                    command.args(["--clock", clock]);
                }
                if drive_mask & 1 != 0 {
                    command.arg("--disk").arg(&first_image);
                }
                if drive_mask & 2 != 0 {
                    command.args(["--disk2", SINGLE]);
                }
                let mut child = command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                child.stdin.take().unwrap().write_all(concat!(
                    "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\r\n",
                    "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
                    "{\"jsonrpc\":\"2.0\",\"id\":\"status\",\"method\":\"tools/call\",\"params\":{\"name\":\"status\"}}"
                ).as_bytes()).unwrap();
                let output = child.wait_with_output().unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let replies: Vec<Value> = String::from_utf8(output.stdout)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                assert_eq!(replies.len(), 2);
                assert_eq!(replies[0]["id"], 1);
                assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
                assert_eq!(replies[1]["id"], "status");
                let status: Value = serde_json::from_str(
                    replies[1]["result"]["content"][0]["text"].as_str().unwrap(),
                )
                .unwrap();
                assert_eq!(
                    status["pc88air"]["active_boot"],
                    json!({
                        "mode": mode.unwrap_or("n88-v2"),
                        "clock": clock.unwrap_or("4mhz"),
                        "ext_ram": "128kb",
                        "boot_source": if drive_mask & 1 == 0 {"rom"} else {"disk"},
                    })
                );
                assert_eq!(status["real_time"], false);
                assert_eq!(status["frames_run"], 0);
                assert_eq!(
                    status["disks"][0]["name"],
                    if drive_mask & 1 == 0 {
                        Value::Null
                    } else {
                        json!("Second")
                    }
                );
                if drive_mask & 1 != 0 {
                    assert_eq!(status["disks"][0]["image"], 1);
                }
                assert_eq!(
                    status["disks"][1]["name"],
                    if drive_mask & 2 == 0 {
                        Value::Null
                    } else {
                        json!("Other")
                    }
                );
                if drive_mask & 2 != 0 {
                    assert_eq!(status["disks"][1]["image"], 0);
                }
            }
        }
    }
}

#[test]
fn mcp_launch_rejects_invalid_assets_without_protocol_output() {
    let assets = Assets::new("mcp-errors");
    for (rom, args, needle) in [
        (&assets.other, vec!["--disk", "broken.d88"], "broken.d88"),
        (&assets.other, vec!["--disk", "single.d88:1"], "image"),
        (&assets.other, vec!["--mcp-listen"], "--mcp-listen"),
        (&assets.root.join("missing"), vec![], "N88.ROM"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pc88air"))
            .current_dir(&assets.root)
            .args(["mcp", "--rom-dir"])
            .arg(rom)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains(needle));
    }
}

fn fixture_arguments(case: Case) -> Vec<OsString> {
    case.args.iter().map(OsString::from).collect()
}

#[test]
fn reference_expectations_resolve_to_the_expected_boot_and_media_state() {
    let assets = Assets::new("reference");
    for case in CASES {
        let args = fixture_arguments(*case);
        let launch = parse_desktop(&args)
            .unwrap()
            .resolve(&assets.root, &FsStorage)
            .unwrap();
        assert_eq!(launch.config, case.config, "{}", case.name);
        assert!(!launch.mcp_listen);
        for (actual, expected) in launch.disks.iter().zip(case.disks) {
            assert_eq!(
                actual.as_ref().map(|disk| (
                    disk.path.file_name().unwrap().to_str().unwrap(),
                    disk.image_index
                )),
                expected.map(|(name, index, _)| (name, index)),
                "{}",
                case.name
            );
        }
        let opened = open_headless(Launch {
            rom_directories: &launch.rom_directories,
            rhythm_directory: &launch.rhythm_directory,
            config: launch.config,
            mode: SessionMode::Headless,
            disks: launch.disks,
            calendar: None,
        })
        .unwrap_or_else(|error| panic!("{}: {error}", case.name));
        let snapshot = opened.session.snapshot();
        assert_eq!(
            snapshot.active_boot.basic_mode, case.config.basic_mode,
            "{}",
            case.name
        );
        assert_eq!(
            snapshot.active_boot.cpu_clock, case.config.cpu_clock,
            "{}",
            case.name
        );
        assert_eq!(
            snapshot.active_boot.boot_source, case.source,
            "{}",
            case.name
        );
        for (expected, actual) in case.disks.into_iter().zip(snapshot.mounted_media) {
            assert_eq!(
                actual
                    .as_ref()
                    .map(|disk| (disk.image_index, disk.name.as_slice())),
                expected.map(|(_, index, name)| (index, name)),
                "{}",
                case.name,
            );
        }
    }
}

#[test]
fn bare_relative_and_absolute_paths_use_the_contract_search_order() {
    let assets = Assets::new("paths");
    let explicit = assets.other.as_os_str().to_owned();
    let resolve = |disk: OsString| {
        parse_desktop(&[
            "-diskdir".into(),
            explicit.clone(),
            "-romdir".into(),
            explicit.clone(),
            "--mcp-listen".into(),
            disk,
        ])
        .unwrap()
        .resolve(&assets.root, &FsStorage)
    };
    for (disk, expected) in [
        (OsString::from(SINGLE), b"Search".as_slice()),
        (
            OsString::from(if cfg!(windows) {
                r".\single.d88"
            } else {
                "./single.d88"
            }),
            b"Other",
        ),
        (assets.root.join(SINGLE).into_os_string(), b"Other"),
        (
            assets.other.join("only there.d88").into_os_string(),
            b"Search",
        ),
        (OsString::from(MULTI), b"First"),
    ] {
        let launch = resolve(disk).unwrap();
        assert!(launch.mcp_listen);
        let path = &launch.disks[0].as_ref().unwrap().path;
        let media = FsStorage.read_media(path).unwrap();
        assert_eq!(media.container.images()[0].name_bytes(), expected);
        assert_eq!(
            FsStorage
                .read_roms(&launch.rom_directories)
                .unwrap()
                .roms
                .n88,
            [0xf3, 0x76]
        );
        assert_eq!(launch.rhythm_directory, assets.other);
    }
    let relative = PathBuf::from(".").join("only there.d88");
    assert!(resolve(relative.into_os_string()).is_err());
}

#[test]
fn public_launcher_preserves_windows_arguments_and_reports_invalid_inputs() {
    let assets = Assets::new("process");
    for (args, diagnostic) in INVALID {
        let result = Command::new(env!("CARGO_BIN_EXE_pc88air"))
            .current_dir(&assets.root)
            .args(*args)
            .output()
            .unwrap();
        assert!(!result.status.success(), "{args:?}");
        let text = String::from_utf8_lossy(&result.stderr);
        assert!(text.contains(diagnostic), "{args:?}: {text}");
        assert!(!text.contains("SDL3.dll"), "{args:?}: {text}");
    }
    let result = Command::new(env!("CARGO_BIN_EXE_pc88air"))
        .current_dir(&assets.root)
        .args([
            OsString::from("-diskdir"),
            assets.other.clone().into_os_string(),
            OsString::from(MULTI),
            OsString::from("3"),
        ])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains(MULTI));
    let help = Command::new(env!("CARGO_BIN_EXE_pc88air"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("-diskboot"));
}

#[test]
fn a_saved_rom_folder_is_searched_first_only_without_romdir() {
    let cwd = PathBuf::from("work");
    let saved = PathBuf::from("saved");
    let resolve = |args: &[&str]| {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse_desktop(&args)
            .unwrap()
            .resolve(&cwd, &FsStorage)
            .unwrap()
    };

    let mut launch = resolve(&[]);
    launch.prefer_rom_directory(saved.clone());
    assert_eq!(launch.rom_directories, [saved.clone(), cwd.clone()]);
    assert_eq!(launch.rhythm_directory, saved);

    // A saved folder equal to the working directory is listed once.
    let mut launch = resolve(&[]);
    launch.prefer_rom_directory(cwd.clone());
    assert_eq!(launch.rom_directories, slice::from_ref(&cwd));

    let launch = resolve(&["-romdir", "roms"]);
    assert_eq!(launch.rom_directories, [cwd.clone(), cwd.join("roms")]);
    assert_eq!(launch.rhythm_directory, cwd.join("roms"));
}

#[test]
fn the_settings_folder_is_searched_last_for_roms() {
    let cwd = PathBuf::from("work");
    let settings = PathBuf::from("settings");
    let mut launch = parse_desktop(&[])
        .unwrap()
        .resolve(&cwd, &FsStorage)
        .unwrap();
    launch.prefer_rom_directory(PathBuf::from("saved"));
    launch.fall_back_to_rom_directory(settings.clone());
    assert_eq!(
        launch.rom_directories,
        [PathBuf::from("saved"), cwd.clone(), settings]
    );
    assert_eq!(launch.rhythm_directory, PathBuf::from("saved"));

    // A settings folder already listed keeps its earlier place.
    let mut launch = parse_desktop(&[])
        .unwrap()
        .resolve(&cwd, &FsStorage)
        .unwrap();
    launch.fall_back_to_rom_directory(cwd.clone());
    assert_eq!(launch.rom_directories, [cwd]);
}

#[test]
fn explorer_drop_accepts_absolute_disk_paths_in_shell_order() {
    let assets = Assets::new("drop");
    let first = assets.other.join("only there.d88");
    let second = assets.root.join(MULTI);
    let resolve = |args: &[OsString]| {
        parse_desktop(args)
            .unwrap()
            .resolve(&assets.root, &FsStorage)
            .unwrap()
            .disks
    };
    let pair = resolve(&[first.clone().into(), second.clone().into()]);
    assert_eq!(
        pair[0].as_ref().unwrap().path,
        first.canonicalize().unwrap()
    );
    assert_eq!(
        pair[1].as_ref().unwrap().path,
        second.canonicalize().unwrap()
    );
    assert_eq!(pair[1].as_ref().unwrap().image_index, 0);
    let single = resolve(&[second.into()]);
    assert_eq!(single.map(|disk| disk.unwrap().image_index), [0, 1]);
}

fn parsed(args: &[&str]) -> Result<pc88air::cli::DesktopOptions, CliError> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    parse_desktop(&args)
}

#[test]
fn later_mode_and_ext_ram_options_replace_earlier_ones() {
    let options = parsed(&["-n", "-v2"]).unwrap();
    assert_eq!(options.explicit.basic_mode, Some(V2));
    assert_eq!(options.config.basic_mode, V2);
    for (cards, size) in [
        ("0", ExtRamSize::None),
        ("1", ExtRamSize::Kb128),
        ("8", ExtRamSize::Mb1),
    ] {
        let options = parsed(&["-extram", cards]).unwrap();
        assert_eq!(options.explicit.ext_ram, Some(size));
        assert_eq!(options.config.ext_ram, size);
    }
    for args in [&["-extram"][..], &["-extram", "2"]] {
        assert!(matches!(parsed(args), Err(CliError::InvalidExtRam(_))));
    }
}

#[test]
fn empty_and_option_like_arguments_are_not_taken_as_paths() {
    for argument in ["", "-", "-game.d88"] {
        assert!(matches!(
            parsed(&[argument]),
            Err(CliError::Unknown(value)) if value == argument
        ));
    }
    for option in ["-romdir", "-diskdir"] {
        for args in [&[option][..], &[option, ""], &[option, "-n"]] {
            assert!(matches!(
                parsed(args),
                Err(CliError::MissingDirectory(name)) if name == option
            ));
        }
    }
}

#[test]
fn an_image_beyond_the_file_is_reported_with_the_number_given() {
    let assets = Assets::new("range");
    let error = parsed(&[MULTI, "5"])
        .unwrap()
        .resolve(&assets.root, &FsStorage)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .ends_with(": image 5 exceeds the 2 available images")
    );
    assert!(error.source().is_none());
}

/// Files of which those in one folder may not be read.
struct Locked<'a>(&'a Path);

impl MediaStorage for Locked<'_> {
    fn read_media(&self, path: &Path) -> Result<MediaLoad, StorageError> {
        if path.starts_with(self.0) {
            return Err(StorageError::Io {
                path: path.to_owned(),
                source: ErrorKind::PermissionDenied.into(),
            });
        }
        FsStorage.read_media(path)
    }

    fn write_back(&self, _: WriteBack<'_>) -> Result<MediaSource, StorageError> {
        unreachable!("resolving only reads")
    }
}

#[test]
fn only_a_missing_file_in_the_disk_folder_falls_back_to_the_working_directory() {
    let assets = Assets::new("fallback");
    let storage = Locked(&assets.other);
    let mut options = parsed(&[MULTI]).unwrap();
    assert!(options.resolve(&assets.root, &storage).is_ok());
    options.disk_directory = Some(assets.other.clone());
    assert!(options.resolve(&assets.root, &FsStorage).is_ok());
    let error = options.resolve(&assets.root, &storage).unwrap_err();
    assert!(matches!(
        &error,
        CliError::Storage(StorageError::Io { path, .. }) if *path == assets.other.join(MULTI)
    ));
    assert_eq!(error.source().unwrap().to_string(), error.to_string());
}
