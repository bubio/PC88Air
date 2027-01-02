//! Filesystem adapters for PC88Air session storage.

mod media;
mod rhythm;
mod rom;
mod state;
mod temporary;
mod write_back;

pub use media::source_revision;

use std::io;
use std::path::{Path, PathBuf};

use pc88_app::storage::{
    MediaLoad, MediaSource, MediaStorage, RhythmLoad, RomLoad, RomStorage, StorageError, WriteBack,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct FsStorage;

impl RomStorage for FsStorage {
    fn read_roms(&self, directories: &[PathBuf]) -> Result<RomLoad, StorageError> {
        rom::read(directories)
    }

    fn read_rhythm(&self, directory: &Path) -> RhythmLoad {
        rhythm::read(directory)
    }
}

impl MediaStorage for FsStorage {
    fn read_media(&self, path: &Path) -> Result<MediaLoad, StorageError> {
        media::read(path)
    }

    fn write_back(&self, request: WriteBack<'_>) -> Result<MediaSource, StorageError> {
        write_back::replace(request)
    }
}

fn io_error(path: &Path, source: io::Error) -> StorageError {
    StorageError::Io {
        path: path.to_owned(),
        source,
    }
}
