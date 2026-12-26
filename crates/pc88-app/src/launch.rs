use std::fmt;
use std::path::{Path, PathBuf};

use pc88_machine::{ContainerId, DiskMedia, ImageRef};

use crate::storage::{Diagnostic, MediaSource, MediaStorage, Protection, RomStorage, StorageError};
use crate::{BootConfig, Calendar, Drive, Session, SessionError, SessionMode};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InitialDisk {
    pub path: PathBuf,
    pub image_index: usize,
    pub write_protected: bool,
}

#[derive(Debug)]
pub struct Launch<'a> {
    pub rom_directories: &'a [PathBuf],
    pub rhythm_directory: &'a Path,
    pub config: BootConfig,
    pub mode: SessionMode,
    pub disks: [Option<InitialDisk>; 2],
    pub calendar: Option<Calendar>,
}

#[derive(Debug)]
pub struct StartedSession {
    pub session: Session,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug)]
pub enum LaunchError {
    Storage(StorageError),
    State(SessionError),
    MediaCanceled {
        save: Option<Result<(), Box<Self>>>,
    },
    ImageIndex {
        path: PathBuf,
        index: usize,
        count: usize,
    },
    InvalidCalendar,
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(error) => error.fmt(f),
            Self::State(error) => error.fmt(f),
            Self::MediaCanceled { save: None } => f.write_str("Media change canceled: shutdown"),
            Self::MediaCanceled { save: Some(Ok(())) } => {
                f.write_str("Media change canceled: shutdown (old media saved)")
            }
            Self::MediaCanceled {
                save: Some(Err(error)),
            } => {
                write!(f, "Media change canceled: shutdown (save failed: {error})")
            }
            Self::ImageIndex { path, index, count } => write!(
                f,
                "{}: image index {index} is outside 0..{count}",
                path.display()
            ),
            Self::InvalidCalendar => f.write_str("invalid guest RTC seed"),
        }
    }
}

impl std::error::Error for LaunchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            Self::State(error) => Some(error),
            Self::MediaCanceled {
                save: Some(Err(error)),
            } => Some(error),
            _ => None,
        }
    }
}

impl From<StorageError> for LaunchError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<SessionError> for LaunchError {
    fn from(error: SessionError) -> Self {
        Self::State(error)
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
pub(crate) struct MountedSource {
    pub(crate) container: ContainerId,
    pub(crate) source: MediaSource,
    pub(crate) saved_generations: Vec<u64>,
    aliases: Vec<MediaSource>,
}

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
pub(crate) struct Sources {
    pub(crate) files: Vec<MountedSource>,
    pub(crate) protections: Vec<(ImageRef, Protection)>,
}

impl MountedSource {
    fn is_dirty(&self, media: &DiskMedia) -> bool {
        self.saved_generations
            .iter()
            .enumerate()
            .any(|(image_index, &saved)| {
                media
                    .generation(ImageRef {
                        container: self.container,
                        image_index,
                    })
                    .is_some_and(|generation| generation > saved)
            })
    }
}

impl Sources {
    pub(crate) fn compact(&mut self, media: &mut DiskMedia) {
        let clean = self
            .files
            .iter()
            .filter(|entry| !entry.is_dirty(media))
            .map(|entry| entry.container)
            .collect();
        let ids = media.compact(&clean);
        let remap = |id: &mut ContainerId| {
            if let Some(&new) = ids.get(id) {
                *id = new;
                true
            } else {
                false
            }
        };
        self.files.retain_mut(|entry| remap(&mut entry.container));
        self.protections
            .retain_mut(|(image, _)| remap(&mut image.container));
    }

    pub(crate) fn load(
        &mut self,
        media: &mut DiskMedia,
        storage: &impl MediaStorage,
        disk: InitialDisk,
    ) -> Result<ImageRef, LaunchError> {
        let found = storage.read_media(&disk.path)?;
        let count = found.container.images().len();
        let header = found
            .container
            .images()
            .get(disk.image_index)
            .ok_or_else(|| LaunchError::ImageIndex {
                path: disk.path.clone(),
                index: disk.image_index,
                count,
            })?;
        let header_protected = header.write_protected;
        let host_protected = found.source.host_write_protected;
        let existing = self.files.iter_mut().find(|entry| {
            let same_id = entry.source.file_id == found.source.file_id;
            let mounted = Drive::ALL.into_iter().any(|drive| {
                media
                    .mounted(drive.number())
                    .is_some_and(|disk| disk.container == entry.container)
            });
            let dirty = entry.is_dirty(media);
            let known_path = entry.source.canonical_path == found.source.canonical_path
                || entry
                    .aliases
                    .iter()
                    .any(|alias| alias.canonical_path == found.source.canonical_path);
            (same_id && entry.source.source_revision == found.source.source_revision)
                || ((mounted || dirty) && (known_path || same_id))
        });
        let container = if let Some(existing) = existing {
            let alias = existing.aliases.iter().find(|alias| {
                alias.canonical_path == found.source.canonical_path
                    && alias.file_id == found.source.file_id
            });
            let main = &existing.source;
            let expected = if main.file_id == found.source.file_id
                || main.canonical_path == found.source.canonical_path
            {
                Some(main.source_revision)
            } else {
                alias.map(|alias| alias.source_revision)
            };
            if expected != Some(found.source.source_revision) {
                return Err(StorageError::Conflict {
                    path: disk.path,
                    reason: "D88 changed after its first read".into(),
                }
                .into());
            }
            if found.source.canonical_path != existing.source.canonical_path && alias.is_none() {
                existing.aliases.push(found.source);
            }
            existing.container
        } else {
            let container = media.add(found.container);
            self.files.push(MountedSource {
                container,
                source: found.source,
                saved_generations: vec![0; count],
                aliases: Vec::new(),
            });
            container
        };
        let image = ImageRef {
            container,
            image_index: disk.image_index,
        };
        if !self
            .protections
            .iter()
            .any(|(reference, _)| *reference == image)
        {
            let protection = Protection {
                host: host_protected,
                header: header_protected,
                user: disk.write_protected,
            };
            media.set_protection(image, protection.effective());
            self.protections.push((image, protection));
        }
        Ok(image)
    }
}

/// Loads and validates initial assets before constructing the machine.
///
/// # Errors
///
/// Reports unreadable assets, an invalid mount or an invalid calendar seed.
pub fn open_session(
    rom_storage: &impl RomStorage,
    media_storage: &impl MediaStorage,
    launch: Launch<'_>,
) -> Result<StartedSession, LaunchError> {
    let roms = rom_storage.read_roms(launch.rom_directories)?.roms;
    let mut media = DiskMedia::default();
    let mut sources = Sources::default();
    for (drive, disk) in Drive::ALL.into_iter().zip(launch.disks) {
        if let Some(disk) = disk {
            let image = sources.load(&mut media, media_storage, disk)?;
            media.set_mount(drive.number(), Some(image));
        }
    }
    let mut session = Session::new(launch.config, launch.mode, roms, media);
    session.sources = sources;
    if let Some(calendar) = launch.calendar
        && !session.machine.set_calendar(calendar)
    {
        return Err(LaunchError::InvalidCalendar);
    }
    let rhythm = rom_storage.read_rhythm(launch.rhythm_directory);
    session.install_rhythm(rhythm.samples);
    Ok(StartedSession {
        session,
        diagnostics: rhythm.diagnostics,
    })
}
