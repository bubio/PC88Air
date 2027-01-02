//! Host I/O contracts for session assembly and media persistence.

use std::fmt;
use std::io;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use pc88_machine::{D88Container, RhythmVoice, RomSet};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug)]
pub struct RomLoad {
    pub roms: RomSet,
    pub paths: Vec<PathBuf>,
}

impl RomLoad {
    /// The built-in boot ROM, which no file backs.
    pub fn builtin_boot() -> Self {
        Self {
            roms: RomSet::builtin_boot(),
            paths: Vec::new(),
        }
    }
}

#[derive(bincode::Encode, bincode::Decode, Clone, Debug)]
pub struct RhythmSample {
    pub voice: RhythmVoice,
    pub rate: NonZeroU32,
    pub samples: Box<[[i16; 2]]>,
}

#[derive(Debug, Default)]
pub struct RhythmLoad {
    pub samples: Vec<RhythmSample>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FileId {
    pub volume: u64,
    pub index: u128,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceRevision {
    pub byte_len: u64,
    pub sha256: [u8; 32],
}

#[derive(bincode::Encode, bincode::Decode, Clone, Debug, Eq, PartialEq)]
pub struct MediaSource {
    pub file_id: FileId,
    pub canonical_path: PathBuf,
    pub source_revision: SourceRevision,
    pub host_write_protected: bool,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Protection {
    pub host: bool,
    pub header: bool,
    pub user: bool,
}

impl Protection {
    pub const fn effective(self) -> bool {
        self.host || self.header || self.user
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MediaBacking {
    pub source: MediaSource,
    pub dirty_generation: Option<u64>,
    pub write_protection: Protection,
}

#[derive(Debug)]
pub struct MediaLoad {
    pub source: MediaSource,
    pub container: D88Container,
}

#[derive(Clone, Copy, Debug)]
pub struct ImageWrite<'a> {
    pub image_index: usize,
    pub dirty_generation: u64,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug)]
pub struct WriteBack<'a> {
    pub source: &'a MediaSource,
    pub changes: &'a [ImageWrite<'a>],
    pub revalidate_file_id: bool,
}

#[derive(Debug)]
pub enum StorageError {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    MissingRom {
        name: &'static str,
        directories: Vec<PathBuf>,
    },
    Invalid {
        path: PathBuf,
        reason: String,
    },
    WriteUnavailable {
        path: PathBuf,
    },
    Conflict {
        path: PathBuf,
        reason: String,
    },
    RevalidationRequired {
        path: PathBuf,
        reason: String,
    },
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::MissingRom { name, directories } => {
                write!(f, "missing required ROM {name} in {directories:?}")
            }
            Self::Invalid { path, reason }
            | Self::Conflict { path, reason }
            | Self::RevalidationRequired { path, reason } => {
                write!(f, "{}: {reason}", path.display())
            }
            Self::WriteUnavailable { path } => {
                write!(f, "{}: D88 write-back unavailable", path.display())
            }
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub trait RomStorage {
    /// Searches ordered directories for ROMs using the shared file contract.
    fn read_roms(&self, directories: &[PathBuf]) -> Result<RomLoad, StorageError>;
    fn read_rhythm(&self, directory: &Path) -> RhythmLoad;
}

pub trait MediaStorage {
    fn read_media(&self, path: &Path) -> Result<MediaLoad, StorageError>;
    /// Returns the verified source identity and revision after replacing the file.
    fn write_back(&self, request: WriteBack<'_>) -> Result<MediaSource, StorageError>;
}
