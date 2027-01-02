//! In-memory files for tests that need to change them behind a session.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use pc88_machine::{D88Container, RomSet};

use crate::storage::{
    FileId, MediaLoad, MediaSource, MediaStorage, RhythmLoad, RhythmSample, RomLoad, RomStorage,
    SourceRevision, StorageError, WriteBack,
};
use crate::{BootConfig, InitialDisk, Launch, Session, SessionMode, open_session};

#[derive(Clone, Debug)]
pub(crate) struct FakeFile {
    pub(crate) id: u128,
    pub(crate) revision: u8,
    pub(crate) host_protected: bool,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Saved {
    pub(crate) path: PathBuf,
    /// The image index and generation of each written image.
    pub(crate) images: Vec<(usize, u64)>,
    pub(crate) retry: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Files {
    pub(crate) disks: HashMap<PathBuf, FakeFile>,
    /// `None` reports a missing ROM.
    pub(crate) roms: Option<RomSet>,
    pub(crate) rhythm: Vec<RhythmSample>,
    pub(crate) saved: Vec<Saved>,
    pub(crate) fail_save: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FakeStorage(Arc<Mutex<Files>>);

impl FakeStorage {
    /// Holds a halting ROM and one file for each name, each with its own identity.
    pub(crate) fn with_disks(names: &[&str]) -> Self {
        let storage = Self::default();
        let mut files = storage.files();
        files.roms = Some(RomSet {
            n88: vec![0xf3, 0x76],
            ..RomSet::default()
        });
        for (index, name) in names.iter().enumerate() {
            files.disks.insert(
                name.into(),
                FakeFile {
                    id: index as u128 + 1,
                    revision: index as u8 + 1,
                    host_protected: false,
                    bytes: d88(&[("DISK", false)]),
                },
            );
        }
        drop(files);
        storage
    }

    pub(crate) fn files(&self) -> MutexGuard<'_, Files> {
        self.0.lock().unwrap()
    }

    pub(crate) fn change(&self, name: &str, change: impl FnOnce(&mut FakeFile)) {
        change(self.files().disks.get_mut(Path::new(name)).unwrap());
    }

    pub(crate) fn open(&self, mode: SessionMode, disks: [Option<InitialDisk>; 2]) -> Session {
        open_session(
            self,
            self,
            Launch {
                rom_directories: &[],
                rhythm_directory: Path::new("."),
                config: BootConfig::default(),
                mode,
                disks,
                calendar: None,
            },
        )
        .unwrap()
        .session
    }
}

/// A D88 file with one 256-byte sector on the first track of each image.
pub(crate) fn d88(images: &[(&str, bool)]) -> Vec<u8> {
    const TRACK: usize = 0x2b0;
    let mut file = Vec::new();
    for (name, protected) in images {
        let mut bytes = vec![0; TRACK + 16 + 256];
        let size = bytes.len() as u32;
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        bytes[0x1a] = if *protected { 0x10 } else { 0 };
        bytes[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
        bytes[0x20..0x24].copy_from_slice(&(TRACK as u32).to_le_bytes());
        bytes[TRACK..TRACK + 6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
        bytes[TRACK + 14..TRACK + 16].copy_from_slice(&256u16.to_le_bytes());
        file.extend(bytes);
    }
    file
}

pub(crate) fn disk(name: &str) -> InitialDisk {
    InitialDisk {
        path: name.into(),
        image_index: 0,
        write_protected: false,
    }
}

/// Starts a guest write to the sector of a zero-based unit and leaves the
/// drive waiting for its data.
pub(crate) fn begin_guest_write(session: &mut Session, unit: u8) {
    for (port, value) in [
        (0xff, 0x99),
        (0xff, 0x0f),
        (0xfd, 1),
        (0xff, 0x0e),
        (0xfd, 1),
        (0xfd, unit),
        (0xfd, 0),
        (0xfd, 1),
    ] {
        session.machine.write_main_port(port, value);
    }
    assert!(session.machine.drive_busy(unit));
}

pub(crate) fn finish_guest_write(session: &mut Session, value: u8) {
    for _ in 0..256 {
        session.machine.write_main_port(0xfd, value);
    }
}

pub(crate) fn guest_write(session: &mut Session, unit: u8, value: u8) {
    begin_guest_write(session, unit);
    finish_guest_write(session, value);
    assert!(!session.machine.drive_busy(unit));
}

impl RomStorage for FakeStorage {
    fn read_roms(&self, _: &[PathBuf]) -> Result<RomLoad, StorageError> {
        let roms = self.files().roms.clone().ok_or(StorageError::MissingRom {
            name: "N88.ROM",
            directories: Vec::new(),
        })?;
        Ok(RomLoad {
            roms,
            paths: Vec::new(),
        })
    }

    fn read_rhythm(&self, _: &Path) -> RhythmLoad {
        RhythmLoad {
            samples: self.files().rhythm.clone(),
            diagnostics: Vec::new(),
        }
    }
}

impl MediaStorage for FakeStorage {
    fn read_media(&self, path: &Path) -> Result<MediaLoad, StorageError> {
        let files = self.files();
        let file = files.disks.get(path).ok_or_else(|| StorageError::Invalid {
            path: path.into(),
            reason: "no such disk".into(),
        })?;
        Ok(MediaLoad {
            source: MediaSource {
                file_id: FileId {
                    volume: 1,
                    index: file.id,
                },
                canonical_path: path.into(),
                source_revision: SourceRevision {
                    byte_len: file.bytes.len() as u64,
                    sha256: [file.revision; 32],
                },
                host_write_protected: file.host_protected,
            },
            container: D88Container::parse(file.bytes.clone()).unwrap(),
        })
    }

    /// Replaces the file as a real save does: a new identity and revision.
    fn write_back(&self, request: WriteBack<'_>) -> Result<MediaSource, StorageError> {
        let path = request.source.canonical_path.clone();
        let mut files = self.files();
        files.saved.push(Saved {
            path: path.clone(),
            images: request
                .changes
                .iter()
                .map(|change| (change.image_index, change.dirty_generation))
                .collect(),
            retry: request.revalidate_file_id,
        });
        if files.fail_save {
            return Err(StorageError::Conflict {
                path,
                reason: "cannot save".into(),
            });
        }
        let file = files.disks.get_mut(&path).unwrap();
        file.id += 100;
        file.revision += 100;
        let mut source = request.source.clone();
        source.file_id.index = file.id;
        source.source_revision.sha256 = [file.revision; 32];
        Ok(source)
    }
}
