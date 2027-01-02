use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use pc88_app::{BootConfig, BootPatch, InitialDisk};

pub const USAGE: &str = "pc88air mcp --rom-dir DIR [--mode MODE] [--clock 4mhz|8mhz]\n\
    [--ext-ram none|128kb|1mb] [--disk PATH[:IMAGE]] [--disk2 PATH[:IMAGE]]";

pub struct Options {
    pub rom_directory: PathBuf,
    pub config: BootConfig,
    pub disks: [Option<InitialDisk>; 2],
}

pub fn parse(args: &[OsString]) -> Result<Options, String> {
    let mut rom_directory = None;
    let mut config = BootConfig::default();
    let mut disks = [None, None];
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let option = arg.to_str().unwrap_or_default();
        match option {
            "--rom-dir" | "--mode" | "--clock" | "--ext-ram" | "--disk" | "--disk2" => {}
            _ => return Err(format!("unknown mcp option {arg:?}")),
        }
        let value = args
            .next()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("{option} requires a value"))?;
        match option {
            "--rom-dir" => rom_directory = Some(PathBuf::from(value)),
            "--disk" => disks[0] = Some(disk(value)?),
            "--disk2" => disks[1] = Some(disk(value)?),
            "--mode" | "--clock" => {
                let value = value
                    .to_str()
                    .ok_or_else(|| format!("invalid value for {option}"))?;
                let patch = if option == "--mode" {
                    BootPatch::parse(Some(value), None)
                } else {
                    BootPatch::parse(None, Some(value))
                };
                config = config.with_patch(patch.map_err(|error| error.to_string())?);
            }
            "--ext-ram" => {
                let patch = BootPatch::default()
                    .with_ext_ram(value.to_str())
                    .map_err(|error| error.to_string())?;
                config = config.with_patch(patch);
            }
            _ => unreachable!(),
        }
    }
    Ok(Options {
        rom_directory: rom_directory.ok_or("--rom-dir is required")?,
        config,
        disks,
    })
}

fn disk(path: &OsStr) -> Result<InitialDisk, String> {
    let bytes = path.as_encoded_bytes();
    let suffix = bytes
        .iter()
        .rposition(|&byte| byte == b':')
        .filter(|&index| {
            index > 0
                && !(index == 1 && bytes[0].is_ascii_alphabetic())
                && !bytes[index + 1..].is_empty()
                && bytes[index + 1..].iter().all(u8::is_ascii_digit)
        });
    let (path, image_index) = if let Some(index) = suffix {
        let number = std::str::from_utf8(&bytes[index + 1..])
            .ok()
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| format!("invalid image number in {path:?}"))?;
        // The ASCII colon is a boundary in the original OS string encoding.
        let file = unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[..index]) };
        (file, number)
    } else {
        (path, 0)
    };
    Ok(InitialDisk {
        path: path.into(),
        image_index,
        write_protected: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pc88_app::ExtRamSize;

    fn parsed(args: &[&str]) -> Result<Options, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse(&args)
    }

    #[test]
    fn only_digits_after_a_colon_select_an_image() {
        for (argument, path, image_index) in [
            ("game.d88", "game.d88", 0),
            ("game.d88:0", "game.d88", 0),
            ("game.d88:12", "game.d88", 12),
            ("a:b:3", "a:b", 3),
            // Not a drive letter, unlike the next one.
            ("1:5", "1", 5),
            ("C:5", "C:5", 0),
            (r"C:\game.d88:2", r"C:\game.d88", 2),
            (":5", ":5", 0),
            ("game.d88:", "game.d88:", 0),
            ("game.d88:1a", "game.d88:1a", 0),
            ("game.d88:-1", "game.d88:-1", 0),
        ] {
            let options = parsed(&["--rom-dir", "roms", "--disk2", argument]).unwrap();
            assert!(options.disks[0].is_none());
            let disk = options.disks[1].as_ref().unwrap();
            assert_eq!(
                (disk.path.as_path(), disk.image_index, disk.write_protected),
                (path.as_ref(), image_index, false),
                "{argument}"
            );
        }
        assert!(parsed(&["--rom-dir", "roms", "--disk", "ab:99999999999999999999"]).is_err());
    }

    #[test]
    fn ext_ram_takes_its_three_names() {
        for (name, size) in [
            ("none", ExtRamSize::None),
            ("128kb", ExtRamSize::Kb128),
            ("1mb", ExtRamSize::Mb1),
        ] {
            let options = parsed(&["--rom-dir", "roms", "--ext-ram", name]).unwrap();
            assert_eq!(options.config.ext_ram, size);
        }
        assert!(parsed(&["--rom-dir", "roms", "--ext-ram", "8"]).is_err());
    }

    #[test]
    fn missing_and_empty_values_are_refused() {
        for (args, error) in [
            (&[][..], "--rom-dir is required"),
            (&["--rom-dir"], "--rom-dir requires a value"),
            (&["--rom-dir", ""], "--rom-dir requires a value"),
            (&["roms"], "unknown mcp option \"roms\""),
        ] {
            assert_eq!(parsed(args).err().as_deref(), Some(error));
        }
    }
}
