use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use pc88_app::storage::{RomLoad, StorageError};
use pc88_machine::RomSet;

use crate::io_error;

pub(crate) fn read(directories: &[PathBuf]) -> Result<RomLoad, StorageError> {
    let mut paths = Vec::new();
    let mut find = |names: &[&str]| -> Result<Option<Vec<u8>>, StorageError> {
        for directory in directories {
            for name in names {
                let path = directory.join(name);
                match fs::read(&path) {
                    Ok(bytes) => {
                        paths.push(path);
                        return Ok(Some(bytes));
                    }
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => return Err(io_error(&path, error)),
                }
            }
        }
        Ok(None)
    };

    let n88 = find(&["N88.ROM"])?.ok_or_else(|| StorageError::MissingRom {
        name: "N88.ROM",
        directories: directories.to_vec(),
    })?;
    let mut roms = RomSet {
        n88,
        n80: find(&["N80.ROM"])?.unwrap_or_default(),
        disk_rom: find(&["DISK.ROM"])?.unwrap_or_default(),
        font: find(&["FONT.ROM"])?.unwrap_or_default(),
        kanji: [
            find(&["KANJI1.ROM"])?.unwrap_or_default(),
            find(&["KANJI2.ROM"])?.unwrap_or_default(),
        ],
        ..RomSet::default()
    };
    for (bank, bytes) in roms.extensions.iter_mut().enumerate() {
        *bytes =
            find(&[&format!("N88_{bank}.ROM"), &format!("N88EXT{bank}.ROM")])?.unwrap_or_default();
    }
    Ok(RomLoad { roms, paths })
}
