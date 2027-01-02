//! QUASI88-compatible desktop arguments and asset resolution.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use pc88_app::storage::{FileId, MediaStorage, StorageError};
use pc88_app::{
    BasicMode, BootConfig, BootPatch, BootSource, CpuClock, ExtRamSize, InitialDisk, SoundChip,
    Volume,
};

pub const USAGE: &str = "Usage: pc88air [OPTIONS] [D88 [IMAGE ...]] [D88 [IMAGE ...]]\n\
    Options: -n -v1s -v1h -v2 -4mhz -8mhz -extram 0|1|8 -romboot -diskboot\n\
             -romdir DIR -diskdir DIR --ym2203 --volume PERCENT\n\
             --mcp-listen --mcp-port PORT --help";

#[derive(Clone, Debug, Eq, PartialEq)]
struct DiskArgument {
    path: PathBuf,
    image_index: Option<usize>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DesktopOptions {
    pub config: BootConfig,
    /// Boot options given on the command line, which win over saved settings.
    pub explicit: BootPatch,
    pub rom_directory: Option<PathBuf>,
    pub disk_directory: Option<PathBuf>,
    pub mcp_listen: bool,
    /// Loopback MCP port; `None` uses the Bubilator88-compatible default.
    pub mcp_port: Option<u16>,
    /// Playback level for this run, which wins over the saved one.
    pub volume: Option<Volume>,
    disks: [Option<DiskArgument>; 2],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DesktopLaunch {
    pub config: BootConfig,
    pub rom_directories: Vec<PathBuf>,
    pub rhythm_directory: PathBuf,
    pub mcp_listen: bool,
    pub mcp_port: u16,
    pub disks: [Option<InitialDisk>; 2],
}

impl DesktopLaunch {
    /// Searches a saved ROM folder before the working directory, for a launch
    /// without `-romdir`. Rhythm samples come from the same folder.
    pub fn prefer_rom_directory(&mut self, directory: PathBuf) {
        self.rom_directories.retain(|known| *known != directory);
        self.rom_directories.insert(0, directory.clone());
        self.rhythm_directory = directory;
    }

    /// Searches the settings folder after every other ROM folder, so ROMs
    /// placed beside `settings.ini` are found without `-romdir`. Rhythm
    /// samples still come from the folder chosen before.
    pub fn fall_back_to_rom_directory(&mut self, directory: PathBuf) {
        if !self.rom_directories.contains(&directory) {
            self.rom_directories.push(directory);
        }
    }
}

#[derive(Debug)]
pub enum CliError {
    Unknown(OsString),
    MissingDirectory(&'static str),
    InvalidImage(OsString),
    /// `--mcp-port` without a port number from 1 to 65535.
    InvalidPort(Option<OsString>),
    /// `--volume` without a percentage from 0 to 100.
    InvalidVolume(Option<OsString>),
    /// `-extram` without 0, 1 or 8 cards.
    InvalidExtRam(Option<OsString>),
    ImageOutOfRange {
        path: PathBuf,
        number: usize,
        count: usize,
    },
    TooManyDrives,
    Storage(StorageError),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(option) => write!(f, "unknown option {option:?}"),
            Self::MissingDirectory(option) => write!(f, "{option} requires a directory"),
            Self::InvalidImage(value) => write!(f, "invalid one-based image number {value:?}"),
            Self::InvalidPort(Some(value)) => {
                write!(
                    f,
                    "--mcp-port requires a port from 1 to 65535, got {value:?}"
                )
            }
            Self::InvalidPort(None) => f.write_str("--mcp-port requires a port from 1 to 65535"),
            Self::InvalidVolume(Some(value)) => {
                write!(
                    f,
                    "--volume requires a percentage from 0 to 100, got {value:?}"
                )
            }
            Self::InvalidVolume(None) => {
                f.write_str("--volume requires a percentage from 0 to 100")
            }
            Self::InvalidExtRam(Some(value)) => {
                write!(
                    f,
                    "-extram requires 0, 1 or 8 (128 KB cards), got {value:?}"
                )
            }
            Self::InvalidExtRam(None) => f.write_str("-extram requires 0, 1 or 8 (128 KB cards)"),
            Self::ImageOutOfRange {
                path,
                number,
                count,
            } => write!(
                f,
                "{}: image {number} exceeds the {count} available images",
                path.display()
            ),
            Self::TooManyDrives => f.write_str("only two disk drives can be assigned"),
            Self::Storage(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for CliError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

/// Parses desktop options without converting file names to Unicode strings.
///
/// # Errors
///
/// Reports unknown options, bad image numbers and excess drive assignments.
pub fn parse_desktop(arguments: &[OsString]) -> Result<DesktopOptions, CliError> {
    let mut options = DesktopOptions::default();
    let mut args = arguments.iter().peekable();
    let mut slot = 0;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-n") => options.explicit.basic_mode = Some(BasicMode::N),
            Some("-v1s") => options.explicit.basic_mode = Some(BasicMode::V1Soft),
            Some("-v1h") => options.explicit.basic_mode = Some(BasicMode::V1Hard),
            Some("-v2") => options.explicit.basic_mode = Some(BasicMode::V2),
            Some("-4mhz") => options.explicit.cpu_clock = Some(CpuClock::Mhz4),
            Some("-8mhz") => options.explicit.cpu_clock = Some(CpuClock::Mhz8),
            Some("-extram") => {
                // QUASI88's form: the number of 128 KB cards.
                let value = args.next();
                let size = match value.and_then(|value| value.to_str()) {
                    Some("0") => ExtRamSize::None,
                    Some("1") => ExtRamSize::Kb128,
                    Some("8") => ExtRamSize::Mb1,
                    _ => return Err(CliError::InvalidExtRam(value.cloned())),
                };
                options.explicit.ext_ram = Some(size);
            }
            Some("-romboot") => options.explicit.boot_source = Some(BootSource::Rom),
            Some("-diskboot") => options.explicit.boot_source = Some(BootSource::Disk),
            Some("--ym2203") => options.config.sound_chip = SoundChip::Ym2203,
            Some("--mcp-listen") => options.mcp_listen = true,
            Some("--mcp-port") => {
                let value = args.next();
                let port = value
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse::<u16>().ok())
                    .filter(|&port| port != 0)
                    .ok_or_else(|| CliError::InvalidPort(value.cloned()))?;
                options.mcp_port = Some(port);
                options.mcp_listen = true;
            }
            Some("--volume") => {
                let value = args.next();
                let volume = value
                    .and_then(|value| value.to_str())
                    .and_then(Volume::parse)
                    .ok_or_else(|| CliError::InvalidVolume(value.cloned()))?;
                options.volume = Some(volume);
            }
            Some("-romdir" | "-diskdir") => {
                let (target, name) = if arg == "-romdir" {
                    (&mut options.rom_directory, "-romdir")
                } else {
                    (&mut options.disk_directory, "-diskdir")
                };
                let directory = args.next().filter(|value| {
                    !value.is_empty() && !value.as_encoded_bytes().starts_with(b"-")
                });
                *target = Some(directory.ok_or(CliError::MissingDirectory(name))?.into());
            }
            _ if arg.is_empty() || arg.as_encoded_bytes().starts_with(b"-") => {
                return Err(CliError::Unknown(arg.clone()));
            }
            _ => {
                let before = slot;
                while let Some(number) = args.peek().and_then(|arg| image_number(arg)) {
                    let value = args.next().expect("image argument was peeked");
                    let image_index =
                        number.ok_or_else(|| CliError::InvalidImage(value.clone()))?;
                    assign(&mut options, &mut slot, arg, Some(image_index))?;
                }
                if slot == before {
                    assign(&mut options, &mut slot, arg, None)?;
                }
            }
        }
    }
    options.config = options.config.with_patch(options.explicit);
    Ok(options)
}

fn image_number(argument: &OsStr) -> Option<Option<usize>> {
    let value = argument.to_str()?;
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (digits, radix) = if let Some(hex) = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))
    {
        (hex, 16)
    } else if unsigned.starts_with('0') {
        (unsigned, 8)
    } else {
        (unsigned, 10)
    };
    if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(radix)) {
        return None;
    }
    if value.starts_with('-') {
        return Some(None);
    }
    Some(
        usize::from_str_radix(digits, radix)
            .ok()
            .and_then(|number| number.checked_sub(1)),
    )
}

fn assign(
    options: &mut DesktopOptions,
    slot: &mut usize,
    path: &OsStr,
    image_index: Option<usize>,
) -> Result<(), CliError> {
    let target = options
        .disks
        .get_mut(*slot)
        .ok_or(CliError::TooManyDrives)?;
    *target = Some(DiskArgument {
        path: path.into(),
        image_index,
    });
    *slot += 1;
    Ok(())
}

struct CheckedDisk {
    path: PathBuf,
    identity: FileId,
    count: usize,
    image_index: Option<usize>,
}

impl CheckedDisk {
    fn selected(&self, image_index: usize) -> InitialDisk {
        InitialDisk {
            path: self.path.clone(),
            image_index,
            write_protected: false,
        }
    }
}

impl DesktopOptions {
    /// Resolves search paths and validates D88 image numbers before launching.
    ///
    /// # Errors
    ///
    /// Reports any chosen disk that cannot be read or mounted.
    pub fn resolve(
        &self,
        cwd: &Path,
        storage: &impl MediaStorage,
    ) -> Result<DesktopLaunch, CliError> {
        let disk_dir = self.disk_directory.as_ref().map(|path| cwd.join(path));
        let check = |arg: &Option<DiskArgument>| {
            arg.as_ref()
                .map(|arg| check_disk(cwd, disk_dir.as_deref(), arg, storage))
                .transpose()
        };
        let first = check(&self.disks[0])?;
        let second = check(&self.disks[1])?;
        let first_mount = first
            .as_ref()
            .map(|disk| disk.selected(disk.image_index.unwrap_or(0)));
        let auto_second = first
            .as_ref()
            .filter(|disk| disk.image_index.is_none() && disk.count >= 2);
        let second_mount = if let Some(second) = &second {
            let auto_pair = auto_second.is_some_and(|first| first.identity == second.identity)
                && second.image_index.is_none();
            Some(second.selected(second.image_index.unwrap_or(usize::from(auto_pair))))
        } else {
            auto_second.map(|disk| disk.selected(1))
        };
        let rom_directory = self.rom_directory.as_ref().map(|path| cwd.join(path));
        let mut rom_directories = vec![cwd.to_owned()];
        if let Some(explicit) = &rom_directory
            && explicit != cwd
        {
            rom_directories.push(explicit.clone());
        }
        Ok(DesktopLaunch {
            config: self.config,
            rom_directories,
            rhythm_directory: rom_directory.unwrap_or_else(|| cwd.to_owned()),
            mcp_listen: self.mcp_listen,
            mcp_port: self.mcp_port.unwrap_or(pc88_mcp::http::PORT),
            disks: [first_mount, second_mount],
        })
    }
}

fn check_disk(
    cwd: &Path,
    disk_dir: Option<&Path>,
    argument: &DiskArgument,
    storage: &impl MediaStorage,
) -> Result<CheckedDisk, CliError> {
    let bare = argument.path.file_name() == Some(argument.path.as_os_str());
    let read = |path: &Path| {
        let loaded = storage.read_media(path).map_err(CliError::Storage)?;
        let count = loaded.container.images().len();
        if let Some(index) = argument.image_index
            && index >= count
        {
            return Err(CliError::ImageOutOfRange {
                path: path.to_owned(),
                number: index + 1,
                count,
            });
        }
        Ok(CheckedDisk {
            path: loaded.source.canonical_path,
            identity: loaded.source.file_id,
            count,
            image_index: argument.image_index,
        })
    };
    if let Some(directory) = disk_dir.filter(|_| bare) {
        match read(&directory.join(&argument.path)) {
            Err(CliError::Storage(StorageError::Io { source, .. }))
                if source.kind() == ErrorKind::NotFound => {}
            result => return result,
        }
    }
    read(&cwd.join(&argument.path))
}
