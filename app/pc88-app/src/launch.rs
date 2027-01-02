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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeStorage, d88, disk};
    use pc88_machine::{Media, Track};

    const TRACK: Track = Track {
        unit: 0,
        cylinder: 0,
        head: 0,
    };

    #[derive(Default)]
    struct Loader {
        storage: FakeStorage,
        media: DiskMedia,
        sources: Sources,
    }

    impl Loader {
        fn new(names: &[&str]) -> Self {
            Self {
                storage: FakeStorage::with_disks(names),
                ..Self::default()
            }
        }

        fn load(&mut self, name: &str) -> Result<ImageRef, LaunchError> {
            self.sources
                .load(&mut self.media, &self.storage, disk(name))
        }

        fn mount(&mut self, drive: u8, name: &str) -> ImageRef {
            let image = self.load(name).unwrap();
            assert!(self.media.set_mount(drive, Some(image)));
            image
        }
    }

    fn assert_changed(result: Result<ImageRef, LaunchError>) {
        assert!(
            matches!(
                result,
                Err(LaunchError::Storage(StorageError::Conflict { .. }))
            ),
            "{result:?}"
        );
    }

    #[test]
    fn the_same_file_is_shared_and_other_files_are_not() {
        let mut loader = Loader::new(&["a", "b"]);
        // The copy has the same bytes but is another file.
        loader.storage.change("b", |file| file.revision = 1);
        let first = loader.mount(1, "a");
        assert_eq!(loader.mount(2, "a"), first);
        assert_ne!(loader.mount(2, "b"), first);
        assert_eq!(loader.sources.files.len(), 2);
        assert!(loader.sources.files[0].aliases.is_empty());
    }

    #[test]
    fn another_path_of_a_mounted_file_shares_its_disk_and_is_remembered_once() {
        let mut loader = Loader::new(&["a", "link"]);
        loader.storage.change("link", |file| {
            file.id = 1;
            file.revision = 1;
        });
        let first = loader.mount(1, "a");
        assert_eq!(loader.load("link").unwrap(), first);
        assert_eq!(loader.load("link").unwrap(), first);
        assert_eq!(loader.sources.files.len(), 1);
        assert_eq!(loader.sources.files[0].aliases.len(), 1);
        // A new file at that path is not the disk that the drive holds.
        loader.storage.change("link", |file| file.id = 9);
        assert_changed(loader.load("link"));
    }

    #[test]
    fn a_link_left_behind_by_a_save_still_names_the_mounted_disk() {
        let mut loader = Loader::new(&["a", "link"]);
        loader.storage.change("link", |file| {
            file.id = 1;
            file.revision = 1;
        });
        let first = loader.mount(1, "a");
        loader.load("link").unwrap();
        // Saving replaces the file of the first path only.
        let main = &mut loader.sources.files[0].source;
        main.file_id.index = 50;
        main.source_revision.sha256 = [50; 32];
        assert_eq!(loader.load("link").unwrap(), first);
        assert_eq!(loader.sources.files[0].aliases.len(), 1);
        loader.storage.change("link", |file| file.revision = 9);
        assert_changed(loader.load("link"));
    }

    #[test]
    fn a_mounted_file_that_changed_on_the_host_is_refused() {
        let mut loader = Loader::new(&["a"]);
        let first = loader.mount(1, "a");
        loader.storage.change("a", |file| file.revision = 9);
        assert_changed(loader.load("a"));
        loader.storage.change("a", |file| file.id = 9);
        assert_changed(loader.load("a"));
        // Replaced with the same bytes, it is still the same disk.
        loader.storage.change("a", |file| file.revision = 1);
        assert_eq!(loader.load("a").unwrap(), first);
        assert_eq!(loader.sources.files.len(), 1);
    }

    #[test]
    fn an_ejected_file_is_read_again_only_if_its_changes_were_saved() {
        for dirty in [false, true] {
            let mut loader = Loader::new(&["a", "b"]);
            let first = loader.mount(1, "a");
            if dirty {
                loader
                    .media
                    .write_sector(TRACK, 0, &[1; 256], false)
                    .unwrap();
            }
            loader.mount(1, "b");
            loader.storage.change("a", |file| file.revision = 9);
            if dirty {
                assert_changed(loader.load("a"));
            } else {
                assert_ne!(loader.load("a").unwrap(), first);
            }
        }
    }

    #[test]
    fn the_first_load_of_an_image_decides_its_protection() {
        let mut loader = Loader::new(&["a", "host"]);
        loader
            .storage
            .change("host", |file| file.host_protected = true);
        loader.storage.change("a", |file| {
            file.bytes = d88(&[("ONE", false), ("TWO", true)]);
        });
        loader.mount(1, "a");
        let protected = InitialDisk {
            write_protected: true,
            ..disk("a")
        };
        let Loader {
            storage,
            media,
            sources,
        } = &mut loader;
        sources.load(media, storage, protected).unwrap();
        assert!(!media.write_protected(0));
        let second = InitialDisk {
            image_index: 1,
            ..disk("a")
        };
        sources.load(media, storage, second).unwrap();
        loader.mount(2, "host");
        assert!(loader.media.write_protected(1));
        let expected = [
            Protection::default(),
            Protection {
                header: true,
                ..Protection::default()
            },
            Protection {
                host: true,
                ..Protection::default()
            },
        ];
        let protections = loader.sources.protections.iter().map(|(_, value)| *value);
        assert!(protections.eq(expected));
    }

    #[test]
    fn an_image_index_past_the_end_names_the_file_and_the_count() {
        let mut loader = Loader::new(&["a"]);
        let missing = InitialDisk {
            image_index: 1,
            ..disk("a")
        };
        let Loader {
            storage,
            media,
            sources,
        } = &mut loader;
        assert!(matches!(
            sources.load(media, storage, missing),
            Err(LaunchError::ImageIndex { path, index: 1, count: 1 }) if path == Path::new("a")
        ));
        assert!(sources.files.is_empty());
    }

    #[test]
    fn an_impossible_calendar_stops_the_launch() {
        let storage = FakeStorage::with_disks(&[]);
        let calendar = Calendar {
            year: 24,
            month: 13,
            day: 1,
            weekday: 0,
            hour: 0,
            minute: 0,
            second: 0,
        };
        let launch = |calendar| Launch {
            rom_directories: &[],
            rhythm_directory: Path::new("."),
            config: BootConfig::default(),
            mode: SessionMode::Headless,
            disks: [None, None],
            calendar: Some(calendar),
        };
        assert!(matches!(
            open_session(&storage, &storage, launch(calendar)),
            Err(LaunchError::InvalidCalendar)
        ));
        let calendar = Calendar {
            month: 12,
            ..calendar
        };
        assert!(open_session(&storage, &storage, launch(calendar)).is_ok());
    }
}
