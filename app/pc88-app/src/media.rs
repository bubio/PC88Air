use pc88_machine::{DiskMedia, ImageRef, MountStatus};

use crate::launch::MountedSource;
use crate::storage::{ImageWrite, MediaSource, MediaStorage, Protection, StorageError, WriteBack};
use crate::{CommandResult, Drive, InitialDisk, LaunchError, Session, SessionError, SessionMode};

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
enum MediaChange {
    Mount(Option<ImageRef>),
    Protect { image: ImageRef, user: bool },
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
pub(crate) struct PendingMedia {
    change: MediaChange,
    retry: bool,
}

#[derive(Debug)]
pub struct MediaCompletion {
    pub drive: Drive,
    pub result: Result<CommandResult<MountStatus>, LaunchError>,
}

struct CapturedImage {
    index: usize,
    generation: u64,
    bytes: Vec<u8>,
}

struct SaveBatch {
    source: MediaSource,
    images: Vec<CapturedImage>,
}

impl MountedSource {
    fn capture_save(&self, media: &DiskMedia) -> Option<SaveBatch> {
        let disk = media.container(self.container)?;
        let images: Vec<_> = self
            .saved_generations
            .iter()
            .enumerate()
            .filter_map(|(index, saved)| {
                let image = ImageRef {
                    container: self.container,
                    image_index: index,
                };
                let generation = media.generation(image)?;
                (generation > *saved)
                    .then(|| disk.image_bytes(index))
                    .flatten()
                    .map(|bytes| CapturedImage {
                        index,
                        generation,
                        bytes: bytes.to_vec(),
                    })
            })
            .collect();
        (!images.is_empty()).then(|| SaveBatch {
            source: self.source.clone(),
            images,
        })
    }

    fn complete_save(
        &mut self,
        batch: SaveBatch,
        destination: MediaSource,
    ) -> Result<(), StorageError> {
        if self.source != batch.source || destination.canonical_path != self.source.canonical_path {
            return Err(StorageError::Conflict {
                path: self.source.canonical_path.clone(),
                reason: "save completion does not match the current backing".into(),
            });
        }
        self.source = destination;
        for image in batch.images {
            self.saved_generations[image.index] = image.generation;
        }
        Ok(())
    }
}

impl SaveBatch {
    fn persist(
        &self,
        storage: &impl MediaStorage,
        retry: bool,
    ) -> Result<MediaSource, StorageError> {
        let changes: Vec<_> = self
            .images
            .iter()
            .map(|image| ImageWrite {
                image_index: image.index,
                dirty_generation: image.generation,
                bytes: &image.bytes,
            })
            .collect();
        storage.write_back(WriteBack {
            source: &self.source,
            changes: &changes,
            revalidate_file_id: retry,
        })
    }
}

impl Session {
    /// Reserves the requested drive and validates the candidate before attempting a change.
    ///
    /// # Errors
    ///
    /// Reports invalid candidates, duplicate reservations and save failures.
    pub fn change_mount(
        &mut self,
        drive: Drive,
        disk: Option<InitialDisk>,
        storage: &impl MediaStorage,
    ) -> Result<CommandResult<MountStatus>, LaunchError> {
        self.change_mount_until(drive, disk, storage, false, &|| false)
    }

    /// Explicitly retries a mount after revalidating the old backing.
    ///
    /// # Errors
    ///
    /// Reports invalid candidates, duplicate reservations and save failures.
    pub fn retry_mount(
        &mut self,
        drive: Drive,
        disk: Option<InitialDisk>,
        storage: &impl MediaStorage,
    ) -> Result<CommandResult<MountStatus>, LaunchError> {
        self.change_mount_until(drive, disk, storage, true, &|| false)
    }

    /// Changes a mount unless shutdown precedes its commit point.
    ///
    /// # Errors
    ///
    /// Reports the same failures as [`Self::change_mount`] and shutdown cancellation.
    pub fn change_mount_until(
        &mut self,
        drive: Drive,
        disk: Option<InitialDisk>,
        storage: &impl MediaStorage,
        retry: bool,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<CommandResult<MountStatus>, LaunchError> {
        if interrupt() {
            return Err(LaunchError::MediaCanceled { save: None });
        }
        self.reserve_drive(drive)?;
        let candidate = disk
            .map(|disk| self.sources.load(self.machine.media_mut(), storage, disk))
            .transpose();
        match candidate {
            Ok(image) => self.apply_or_queue(
                drive,
                PendingMedia {
                    change: MediaChange::Mount(image),
                    retry,
                },
                storage,
                interrupt,
            ),
            Err(error) => {
                self.release_drive(drive);
                Err(error)
            }
        }
    }

    /// Changes user protection for the shared image at a safe boundary.
    ///
    /// # Errors
    ///
    /// Reports an empty or reserved drive, or an unsuccessful save.
    pub fn set_write_protect(
        &mut self,
        drive: Drive,
        user: bool,
        storage: &impl MediaStorage,
        retry: bool,
    ) -> Result<CommandResult<MountStatus>, LaunchError> {
        self.reserve_drive(drive)?;
        let Some(image) = self.mounted_image(drive) else {
            self.release_drive(drive);
            return Err(SessionError::EmptyDrive(drive).into());
        };
        self.apply_or_queue(
            drive,
            PendingMedia {
                change: MediaChange::Protect { image, user },
                retry,
            },
            storage,
            &|| false,
        )
    }

    pub fn cancel_media_change(&mut self, drive: Drive) -> bool {
        if self.pending_media[usize::from(drive.unit())]
            .take()
            .is_none()
        {
            return false;
        }
        self.release_drive(drive);
        true
    }

    /// Completes queued operations after the owner advances the machine.
    pub fn service_media(&mut self, storage: &impl MediaStorage) -> Vec<MediaCompletion> {
        self.service_media_until(storage, &|| false)
    }

    pub(crate) fn service_media_until(
        &mut self,
        storage: &impl MediaStorage,
        interrupt: &dyn Fn() -> bool,
    ) -> Vec<MediaCompletion> {
        let mut completions = Vec::new();
        if self.mode == SessionMode::Closing {
            return completions;
        }
        for drive in Drive::ALL {
            let unit = usize::from(drive.unit());
            if let Some(pending) = self.pending_media[unit]
                && self.media_boundary(drive, pending.change)
            {
                self.pending_media[unit] = None;
                completions.push(MediaCompletion {
                    drive,
                    result: self.finish_change(drive, pending, storage, interrupt),
                });
            }
        }
        completions
    }

    /// Saves the currently dirty generations in a desktop session.
    ///
    /// # Errors
    ///
    /// Reports the first unsuccessful persistence attempt.
    pub fn flush_disks(
        &mut self,
        storage: &impl MediaStorage,
        retry: bool,
    ) -> Result<(), LaunchError> {
        if self.is_headless_media() {
            return Ok(());
        }
        for drive in Drive::ALL {
            if let Some(image) = self.mounted_image(drive)
                && !self
                    .sources
                    .files
                    .iter()
                    .any(|entry| entry.container == image.container)
                && self
                    .machine
                    .media()
                    .generation(image)
                    .is_some_and(|generation| generation > 0)
            {
                return Err(SessionError::UnsavedMedia(drive).into());
            }
        }
        let mut error = None;
        for entry in &mut self.sources.files {
            if let Some(batch) = entry.capture_save(self.machine.media()) {
                let result = batch
                    .persist(storage, retry)
                    .and_then(|destination| entry.complete_save(batch, destination));
                if let Err(failed) = result {
                    error.get_or_insert(failed);
                }
            }
        }
        error.map_or(Ok(()), |error| Err(error.into()))
    }

    /// Stops guest execution, cancels queued changes and flushes dirty media.
    ///
    /// # Errors
    ///
    /// Keeps the session in Closing when saving fails. Call again to retry.
    pub fn close_media(
        &mut self,
        storage: &impl MediaStorage,
        retry: bool,
    ) -> Result<(), LaunchError> {
        if self.mode != SessionMode::Closing {
            self.advance_generation()?;
            self.before_close = Some(self.mode);
            self.mode = SessionMode::Closing;
            for drive in Drive::ALL {
                self.cancel_media_change(drive);
            }
        }
        self.flush_disks(storage, retry)?;
        self.sources.compact(self.machine.media_mut());
        Ok(())
    }

    /// Restores the execution mode without restarting canceled operations.
    ///
    /// # Errors
    ///
    /// Reports an unrepresentable session generation.
    pub fn cancel_close(&mut self) -> Result<bool, SessionError> {
        let Some(previous) = self.before_close else {
            return Ok(false);
        };
        self.advance_generation()?;
        self.before_close = None;
        self.mode = previous;
        Ok(true)
    }

    fn apply_or_queue(
        &mut self,
        drive: Drive,
        pending: PendingMedia,
        storage: &impl MediaStorage,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<CommandResult<MountStatus>, LaunchError> {
        if self.media_boundary(drive, pending.change) {
            self.finish_change(drive, pending, storage, interrupt)
        } else {
            self.pending_media[usize::from(drive.unit())] = Some(pending);
            Ok(self.result(MountStatus::Pending))
        }
    }

    fn media_boundary(&self, drive: Drive, change: MediaChange) -> bool {
        match change {
            MediaChange::Mount(_) => !self.machine.drive_busy(drive.unit()),
            MediaChange::Protect { image, .. } => Drive::ALL.into_iter().all(|mounted| {
                self.mounted_image(mounted) != Some(image)
                    || !self.machine.drive_busy(mounted.unit())
            }),
        }
    }

    fn finish_change(
        &mut self,
        drive: Drive,
        pending: PendingMedia,
        storage: &impl MediaStorage,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<CommandResult<MountStatus>, LaunchError> {
        let result = self.commit_change(drive, pending, storage, interrupt);
        self.release_drive(drive);
        result.map(|()| self.result(MountStatus::Committed))
    }

    fn commit_change(
        &mut self,
        drive: Drive,
        pending: PendingMedia,
        storage: &impl MediaStorage,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<(), LaunchError> {
        let current = self.mounted_image(drive);
        match pending.change {
            MediaChange::Mount(candidate) => {
                if interrupt() {
                    return Err(LaunchError::MediaCanceled { save: None });
                }
                if current == candidate {
                    return Ok(());
                }
                let saved = current.map_or(Ok(()), |image| {
                    self.flush_image_backing(drive, image, storage, pending.retry)
                });
                if interrupt() {
                    return Err(LaunchError::MediaCanceled {
                        save: current.map(|_| saved.map_err(Box::new)),
                    });
                }
                saved?;
                if self.machine.request_mount(drive.number(), candidate) != MountStatus::Committed {
                    return Err(SessionError::MountRejected(drive).into());
                }
            }
            MediaChange::Protect { image, user } => {
                let existing = self
                    .sources
                    .protections
                    .iter()
                    .position(|(reference, _)| *reference == image);
                let mut protection = existing.map_or(Protection::default(), |index| {
                    self.sources.protections[index].1
                });
                if protection.user == user {
                    return Ok(());
                }
                if user {
                    self.flush_image_backing(drive, image, storage, pending.retry)?;
                }
                protection.user = user;
                if !self
                    .machine
                    .media_mut()
                    .set_protection(image, protection.effective())
                {
                    return Err(SessionError::MountRejected(drive).into());
                }
                if let Some(index) = existing {
                    self.sources.protections[index].1 = protection;
                } else {
                    self.sources.protections.push((image, protection));
                }
            }
        }
        self.advance_generation()?;
        Ok(())
    }

    fn flush_image_backing(
        &mut self,
        drive: Drive,
        image: ImageRef,
        storage: &impl MediaStorage,
        retry: bool,
    ) -> Result<(), LaunchError> {
        if self.is_headless_media() {
            return Ok(());
        }
        let Some(entry) = self
            .sources
            .files
            .iter_mut()
            .find(|entry| entry.container == image.container)
        else {
            if self
                .machine
                .media()
                .generation(image)
                .is_some_and(|generation| generation > 0)
            {
                return Err(SessionError::UnsavedMedia(drive).into());
            }
            return Ok(());
        };
        if let Some(batch) = entry.capture_save(self.machine.media()) {
            let destination = batch.persist(storage, retry)?;
            entry.complete_save(batch, destination)?;
        }
        Ok(())
    }

    fn mounted_image(&self, drive: Drive) -> Option<ImageRef> {
        self.machine
            .media()
            .mounted(drive.number())
            .map(|disk| ImageRef {
                container: disk.container,
                image_index: disk.image_index,
            })
    }

    fn is_headless_media(&self) -> bool {
        self.mode == SessionMode::Headless || self.before_close == Some(SessionMode::Headless)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{self, FakeStorage, Saved};
    use crate::storage::{FileId, MediaLoad, RhythmLoad, RomLoad, RomStorage, SourceRevision};
    use crate::{BootConfig, Launch, open_session};
    use pc88_machine::{D88Container, Media, Track};
    use std::{cell::Cell, path::Path};

    #[derive(Default)]
    struct MemoryStorage {
        reads: Cell<u32>,
        writes: Cell<u32>,
        closing: Cell<bool>,
        fail_save: Cell<bool>,
    }

    impl RomStorage for MemoryStorage {
        fn read_roms(&self, _: &[std::path::PathBuf]) -> Result<RomLoad, StorageError> {
            Ok(RomLoad {
                roms: Default::default(),
                paths: Vec::new(),
            })
        }

        fn read_rhythm(&self, _: &Path) -> RhythmLoad {
            RhythmLoad::default()
        }
    }

    impl MediaStorage for MemoryStorage {
        fn read_media(&self, path: &Path) -> Result<MediaLoad, StorageError> {
            self.reads.set(self.reads.get() + 1);
            let mut bytes = vec![0; 0x2b0 + 16 + 256];
            let size = bytes.len() as u32;
            bytes[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
            bytes[0x20..0x24].copy_from_slice(&0x2b0u32.to_le_bytes());
            bytes[0x2b0..0x2b6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
            bytes[0x2be..0x2c0].copy_from_slice(&256u16.to_le_bytes());
            Ok(MediaLoad {
                source: MediaSource {
                    canonical_path: path.to_owned(),
                    file_id: FileId {
                        volume: 1,
                        index: u128::from(self.reads.get()),
                    },
                    source_revision: SourceRevision {
                        byte_len: u64::from(size),
                        sha256: [1; 32],
                    },
                    host_write_protected: false,
                },
                container: D88Container::parse(bytes).unwrap(),
            })
        }

        fn write_back(&self, request: WriteBack<'_>) -> Result<MediaSource, StorageError> {
            self.writes.set(self.writes.get() + 1);
            self.closing.set(true);
            if self.fail_save.get() {
                return Err(StorageError::Conflict {
                    path: request.source.canonical_path.clone(),
                    reason: "test storage conflict".into(),
                });
            }
            let mut result = request.source.clone();
            result.file_id.index += 1;
            Ok(result)
        }
    }

    fn disk(name: &str) -> InitialDisk {
        InitialDisk {
            path: name.into(),
            image_index: 0,
            write_protected: false,
        }
    }

    fn running_session(storage: &MemoryStorage) -> Session {
        open_session(
            storage,
            storage,
            Launch {
                rom_directories: &[],
                rhythm_directory: Path::new("."),
                config: BootConfig::default(),
                mode: SessionMode::Running,
                disks: [Some(disk("first.d88")), None],
                calendar: None,
            },
        )
        .unwrap()
        .session
    }

    #[test]
    fn ejected_dirty_backing_survives_until_successful_close() {
        let storage = MemoryStorage::default();
        let mut session = running_session(&storage);
        let old = session.sources.files[0].container;
        let media = session.machine.media_mut();
        let track = Track {
            unit: 0,
            cylinder: 0,
            head: 0,
        };
        media.write_sector(track, 0, &[42; 256], false).unwrap();
        assert!(media.set_mount(1, None));
        session.sources.compact(media);
        assert!(media.container(old).is_some());
        assert_eq!(session.sources.files.len(), 1);
        session.close_media(&storage, false).unwrap();
        assert_eq!(storage.writes.get(), 1);
        assert!(session.sources.files.is_empty());
        assert!(session.sources.protections.is_empty());
        assert!(session.machine.media().container(old).is_none());
    }

    #[test]
    fn save_completion_keeps_writes_newer_than_the_captured_generation() {
        let storage = MemoryStorage::default();
        let mut session = running_session(&storage);
        let track = Track {
            unit: 0,
            cylinder: 0,
            head: 0,
        };
        session
            .machine
            .media_mut()
            .write_sector(track, 0, &[1; 256], false)
            .unwrap();
        let entry = &mut session.sources.files[0];
        let batch = entry.capture_save(session.machine.media()).unwrap();
        let destination = batch.persist(&storage, false).unwrap();
        session
            .machine
            .media_mut()
            .write_sector(track, 0, &[2; 256], false)
            .unwrap();
        entry.complete_save(batch, destination).unwrap();
        let remaining = entry.capture_save(session.machine.media()).unwrap();
        assert_eq!(remaining.images[0].generation, 2);
        assert_eq!(&remaining.images[0].bytes[0x2c0..], &[2; 256]);
    }

    #[test]
    fn closing_cancels_queued_media_before_any_replacement_and_refuses_duplicate_reads() {
        let storage = MemoryStorage::default();
        let mut session = running_session(&storage);
        for (port, value) in [
            (0xff, 0x99),
            (0xff, 0x0f),
            (0xfd, 1),
            (0xff, 0x0e),
            (0xfd, 1),
            (0xfd, 0),
            (0xfd, 0),
            (0xfd, 1),
        ] {
            session.machine.write_main_port(port, value);
        }
        let initial = session.snapshot();
        let pending = session
            .change_mount(Drive::One, Some(disk("second.d88")), &storage)
            .unwrap();
        assert_eq!(pending.value, MountStatus::Pending);
        assert!(matches!(
            session.change_mount(Drive::One, Some(disk("third.d88")), &storage),
            Err(LaunchError::State(SessionError::DriveReserved(Drive::One)))
        ));
        assert_eq!(storage.reads.get(), 2);
        assert_eq!(session.snapshot(), initial);
        assert!(session.cancel_media_change(Drive::One));
        session.change_mount(Drive::One, None, &storage).unwrap();
        session.close_media(&storage, false).unwrap();
        assert!(session.cancel_close().unwrap());
        for _ in 0..256 {
            session.machine.write_main_port(0xfd, 0x5a);
        }
        assert!(session.service_media(&storage).is_empty());
        assert_eq!(session.snapshot().mounted_media, initial.mounted_media);
        assert_eq!(storage.writes.get(), 0);
    }

    #[test]
    fn close_during_save_cancels_the_mount_and_only_retries_a_failed_save() {
        for fail_save in [false, true] {
            for candidate in [None, Some(disk("second.d88"))] {
                let storage = MemoryStorage::default();
                storage.fail_save.set(fail_save);
                let mut session = running_session(&storage);
                session
                    .machine
                    .media_mut()
                    .write_sector(
                        Track {
                            unit: 0,
                            cylinder: 0,
                            head: 0,
                        },
                        0,
                        &[7; 256],
                        false,
                    )
                    .unwrap();
                let initial = session.snapshot();
                let result =
                    session.change_mount_until(Drive::One, candidate, &storage, false, &|| {
                        storage.closing.get()
                    });
                assert!(
                    matches!(result, Err(LaunchError::MediaCanceled { save: Some(save) }) if save.is_err() == fail_save)
                );
                assert_eq!(session.snapshot(), initial);
                assert_eq!(storage.writes.get(), 1);
                assert_eq!(session.close_media(&storage, false).is_err(), fail_save);
                assert_eq!(storage.writes.get(), if fail_save { 2 } else { 1 });
                assert_eq!(session.snapshot().mounted_media, initial.mounted_media);
                if fail_save {
                    assert!(session.cancel_close().unwrap());
                    storage.fail_save.set(false);
                    storage.closing.set(false);
                    assert!(session.service_media(&storage).is_empty());
                    assert_eq!(session.snapshot().mounted_media, initial.mounted_media);
                    session.change_mount(Drive::One, None, &storage).unwrap();
                    assert_eq!(storage.writes.get(), 3);
                    assert!(session.snapshot().mounted_media[0].is_none());
                }
            }
        }
    }

    fn write_protected(session: &Session) -> [bool; 2] {
        session
            .snapshot()
            .mounted_media
            .map(|disk| disk.unwrap().write_protected)
    }

    #[test]
    fn a_queued_mount_completes_once_the_drive_is_idle() {
        let storage = FakeStorage::with_disks(&["a", "b"]);
        let mut session = storage.open(SessionMode::Paused, [Some(fake::disk("a")), None]);
        fake::begin_guest_write(&mut session, 0);
        let pending = session
            .change_mount(Drive::One, Some(fake::disk("b")), &storage)
            .unwrap();
        assert_eq!(pending.value, MountStatus::Pending);
        assert!(session.service_media(&storage).is_empty());
        // The other drive does not wait.
        let other = session
            .change_mount(Drive::Two, Some(fake::disk("b")), &storage)
            .unwrap();
        assert_eq!(other.value, MountStatus::Committed);
        fake::finish_guest_write(&mut session, 7);
        let completions = session.service_media(&storage);
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].drive, Drive::One);
        assert_eq!(
            completions[0].result.as_ref().unwrap().value,
            MountStatus::Committed
        );
        let media = session.snapshot().mounted_media;
        assert_eq!(media[0].as_ref().unwrap().path, Some("b".into()));
        // The guest's last write reached the old disk before it left the drive.
        assert_eq!(
            storage.files().saved,
            [Saved {
                path: "a".into(),
                images: vec![(0, 1)],
                retry: false,
            }]
        );
        assert!(session.service_media(&storage).is_empty());
        assert!(!session.cancel_media_change(Drive::One));
        session.change_mount(Drive::One, None, &storage).unwrap();
    }

    #[test]
    fn protection_waits_for_every_drive_that_holds_the_image() {
        let storage = FakeStorage::with_disks(&["a", "b"]);
        let shared = [Some(fake::disk("a")), Some(fake::disk("a"))];
        let mut session = storage.open(SessionMode::Paused, shared);
        fake::begin_guest_write(&mut session, 1);
        let pending = session
            .set_write_protect(Drive::One, true, &storage, false)
            .unwrap();
        assert_eq!(pending.value, MountStatus::Pending);
        assert_eq!(write_protected(&session), [false; 2]);
        fake::finish_guest_write(&mut session, 7);
        assert_eq!(session.service_media(&storage).len(), 1);
        assert_eq!(write_protected(&session), [true; 2]);
        assert_eq!(storage.files().saved.len(), 1);

        let separate = [Some(fake::disk("a")), Some(fake::disk("b"))];
        let mut session = storage.open(SessionMode::Paused, separate);
        fake::begin_guest_write(&mut session, 1);
        let committed = session
            .set_write_protect(Drive::One, true, &storage, false)
            .unwrap();
        assert_eq!(committed.value, MountStatus::Committed);
        assert_eq!(write_protected(&session), [true, false]);
    }

    #[test]
    fn protection_changes_only_the_user_part_of_the_selected_image() {
        let storage = FakeStorage::with_disks(&["a", "b"]);
        storage.change("b", |file| file.host_protected = true);
        let disks = [Some(fake::disk("a")), Some(fake::disk("b"))];
        let mut session = storage.open(SessionMode::Paused, disks);
        assert_eq!(write_protected(&session), [false, true]);
        let generation = session.snapshot().generation;
        for (drive, user, protected, steps) in [
            (Drive::Two, false, [false, true], 0),
            (Drive::Two, true, [false, true], 1),
            (Drive::One, true, [true, true], 2),
            (Drive::One, true, [true, true], 2),
            (Drive::One, false, [false, true], 3),
            (Drive::Two, false, [false, true], 4),
        ] {
            session
                .set_write_protect(drive, user, &storage, false)
                .unwrap();
            assert_eq!(write_protected(&session), protected, "{drive:?} {user}");
            assert_eq!(session.snapshot().generation, generation + steps);
        }
        assert_eq!(session.sources.protections.len(), 2);
        session.change_mount(Drive::One, None, &storage).unwrap();
        // The failure releases the drive, so the second attempt says the same.
        for _ in 0..2 {
            assert!(matches!(
                session.set_write_protect(Drive::One, true, &storage, false),
                Err(LaunchError::State(SessionError::EmptyDrive(Drive::One)))
            ));
        }
    }

    #[test]
    fn a_disk_without_a_file_leaves_its_drive_only_while_unchanged() {
        for dirty in [false, true] {
            let storage = FakeStorage::with_disks(&[]);
            let mut media = DiskMedia::default();
            let container = media.add(D88Container::parse(fake::d88(&[("MEM", false)])).unwrap());
            let image = ImageRef {
                container,
                image_index: 0,
            };
            assert!(media.set_mount(2, Some(image)));
            let mut session = Session::new(
                BootConfig::default(),
                SessionMode::Paused,
                Default::default(),
                media,
            );
            if dirty {
                fake::guest_write(&mut session, 1, 7);
                for result in [
                    session.flush_disks(&storage, false),
                    session.change_mount(Drive::Two, None, &storage).map(|_| ()),
                ] {
                    assert!(matches!(
                        result,
                        Err(LaunchError::State(SessionError::UnsavedMedia(Drive::Two)))
                    ));
                }
                assert!(session.snapshot().mounted_media[1].is_some());
            } else {
                session.flush_disks(&storage, false).unwrap();
                session.change_mount(Drive::Two, None, &storage).unwrap();
                assert!(session.snapshot().mounted_media[1].is_none());
            }
        }
    }

    #[test]
    fn a_save_completion_must_match_the_file_it_was_captured_from() {
        let storage = FakeStorage::with_disks(&["a", "b"]);
        let mut session = storage.open(SessionMode::Paused, [Some(fake::disk("a")), None]);
        fake::guest_write(&mut session, 0, 7);
        let other = storage.read_media(Path::new("b")).unwrap().source;
        let entry = &mut session.sources.files[0];
        let original = entry.source.clone();
        let capture = |entry: &MountedSource| entry.capture_save(session.machine.media()).unwrap();

        // The destination is another file.
        let batch = capture(entry);
        assert!(entry.complete_save(batch, other).is_err());
        assert_eq!(entry.source, original);
        // The backing was replaced while the save was running.
        let batch = capture(entry);
        entry.source.file_id.index = 50;
        assert!(entry.complete_save(batch, original.clone()).is_err());
        assert_eq!(entry.saved_generations, [0]);
        entry.source = original.clone();
        let batch = capture(entry);
        entry.complete_save(batch, original).unwrap();
        assert_eq!(entry.saved_generations, [1]);
    }

    #[test]
    fn saving_writes_only_the_images_changed_since_the_last_save() {
        let storage = FakeStorage::with_disks(&["a", "b"]);
        storage.change("a", |file| {
            file.bytes = fake::d88(&[("ONE", false), ("TWO", false)]);
        });
        let second = InitialDisk {
            image_index: 1,
            ..fake::disk("a")
        };
        let mut session = storage.open(SessionMode::Paused, [Some(second), Some(fake::disk("b"))]);
        let saves = || std::mem::take(&mut storage.files().saved);
        let save = |path: &str, images: &[(usize, u64)], retry| Saved {
            path: path.into(),
            images: images.to_vec(),
            retry,
        };
        session.flush_disks(&storage, false).unwrap();
        assert_eq!(saves(), []);
        fake::guest_write(&mut session, 0, 7);
        session.flush_disks(&storage, true).unwrap();
        assert_eq!(saves(), [save("a", &[(1, 1)], true)]);
        session.flush_disks(&storage, false).unwrap();
        assert_eq!(saves(), []);
        // One failure does not keep the other disk from being tried.
        fake::guest_write(&mut session, 0, 8);
        fake::guest_write(&mut session, 1, 9);
        storage.files().fail_save = true;
        let error = session.flush_disks(&storage, false).unwrap_err();
        assert_eq!(error.to_string(), "a: cannot save");
        let both = [save("a", &[(1, 2)], false), save("b", &[(0, 1)], false)];
        assert_eq!(saves(), both);
        assert!(session.change_mount(Drive::One, None, &storage).is_err());
        saves();
        storage.files().fail_save = false;
        session.retry_mount(Drive::One, None, &storage).unwrap();
        assert_eq!(saves(), [save("a", &[(1, 2)], true)]);
        session.close_media(&storage, false).unwrap();
        assert_eq!(saves(), [save("b", &[(0, 1)], false)]);
    }

    #[test]
    fn headless_sessions_never_write_to_the_host() {
        let storage = FakeStorage::with_disks(&["a"]);
        let mut session = storage.open(SessionMode::Headless, [Some(fake::disk("a")), None]);
        fake::guest_write(&mut session, 0, 7);
        session.flush_disks(&storage, false).unwrap();
        session.change_mount(Drive::One, None, &storage).unwrap();
        session.close_media(&storage, false).unwrap();
        assert_eq!(storage.files().saved, []);
        assert_eq!(session.snapshot().mode, SessionMode::Closing);
        assert!(session.cancel_close().unwrap());
        assert_eq!(session.snapshot().mode, SessionMode::Headless);
        assert!(!session.cancel_close().unwrap());
    }

    #[test]
    fn a_failed_load_and_an_early_shutdown_leave_the_drive_free() {
        let storage = FakeStorage::with_disks(&["a"]);
        let mut session = storage.open(SessionMode::Paused, [Some(fake::disk("a")), None]);
        let before = session.snapshot();
        assert!(matches!(
            session.change_mount(Drive::One, Some(fake::disk("none")), &storage),
            Err(LaunchError::Storage(StorageError::Invalid { .. }))
        ));
        assert!(matches!(
            session.change_mount_until(Drive::One, None, &storage, false, &|| true),
            Err(LaunchError::MediaCanceled { save: None })
        ));
        assert_eq!(session.snapshot(), before);
        // Mounting the disk that is there already changes nothing.
        session
            .change_mount(Drive::One, Some(fake::disk("a")), &storage)
            .unwrap();
        assert_eq!(session.snapshot(), before);
    }
}
