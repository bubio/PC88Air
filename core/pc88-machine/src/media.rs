//! Host-independent D88 drive mounts.

use pc88_d88::{D88Container, UpdateError};
use pc88_fdc::{Media, MediaError, Sector, SectorId, Track};

use crate::{GUEST_HZ, Machine};

/// How long a swapped drive stays empty. Titles such as D.C.コネクション wait for
/// the drive to report no disk before they read the requested disk, but poll
/// only part of the time: D.C.コネクション pauses for 185 ms between bursts of
/// Sense Drive Status, so the 100 ms QUASI88 uses can pass unobserved. Half a
/// second stays below the time a person takes to swap a disk.
const SWAP_EMPTY_TICKS: u64 = GUEST_HZ / 2;

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ContainerId(usize);

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImageRef {
    pub container: ContainerId,
    pub image_index: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MountedDisk {
    /// Public drive number (1 or 2).
    pub drive: u8,
    pub container: ContainerId,
    /// Zero-based image index.
    pub image_index: usize,
}

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
struct ImageState {
    protected: bool,
    generation: u64,
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct Container {
    d88: D88Container,
    states: Vec<ImageState>,
}

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
pub struct DiskMedia {
    containers: Vec<Container>,
    drives: [Option<ImageRef>; 2],
    pending: [Option<MountChange>; 2],
    /// A replacement disk kept out of its empty drive until the guest tick.
    inserting: [Option<(ImageRef, u64)>; 2],
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
struct MountChange {
    image: Option<ImageRef>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MountStatus {
    Committed,
    Pending,
    Invalid,
    Busy,
}

impl Machine<DiskMedia> {
    /// Applies a validated mount when the selected drive finishes its current access.
    pub fn request_mount(&mut self, drive: u8, image: Option<ImageRef>) -> MountStatus {
        let Some(unit) = drive.checked_sub(1).filter(|&unit| unit < 2) else {
            return MountStatus::Invalid;
        };
        if image.is_some_and(|image| !self.media().contains(image)) {
            return MountStatus::Invalid;
        }
        let idle = !self.drive_busy(unit);
        let pending = &mut self.media_mut().pending[usize::from(unit)];
        if pending.is_some() {
            return MountStatus::Busy;
        }
        *pending = Some(MountChange { image });
        if idle {
            let now = self.tick().value();
            self.media_mut().drive_idle(unit, now);
            MountStatus::Committed
        } else {
            MountStatus::Pending
        }
    }

    pub fn cancel_mount(&mut self, drive: u8) -> bool {
        drive
            .checked_sub(1)
            .and_then(|unit| self.media_mut().pending.get_mut(usize::from(unit)))
            .is_some_and(|pending| pending.take().is_some())
    }

    pub fn mount_pending(&self, drive: u8) -> bool {
        drive
            .checked_sub(1)
            .and_then(|unit| self.media().pending.get(usize::from(unit)))
            .is_some_and(Option::is_some)
    }
}

impl DiskMedia {
    /// Drops disposable backings, keeping every drive and pending insertion valid.
    /// The caller must translate its own references using the returned ID map.
    pub fn compact(
        &mut self,
        disposable: &std::collections::HashSet<ContainerId>,
    ) -> std::collections::HashMap<ContainerId, ContainerId> {
        let images: Vec<_> = self
            .drives
            .iter_mut()
            .flatten()
            .chain(self.inserting.iter_mut().flatten().map(|(image, _)| image))
            .chain(
                self.pending
                    .iter_mut()
                    .flatten()
                    .filter_map(|change| change.image.as_mut()),
            )
            .collect();
        let mut ids = std::collections::HashMap::new();
        let mut index = 0;
        self.containers.retain(|_| {
            let old = ContainerId(index);
            index += 1;
            if disposable.contains(&old) && !images.iter().any(|image| image.container == old) {
                return false;
            }
            ids.insert(old, ContainerId(ids.len()));
            true
        });
        for image in images {
            image.container = ids[&image.container];
        }
        ids
    }

    /// Registers a backing once. Both drives can mount the same image reference.
    pub fn add(&mut self, d88: D88Container) -> ContainerId {
        let id = ContainerId(self.containers.len());
        let states = (0..d88.images().len())
            .map(|_| ImageState::default())
            .collect();
        self.containers.push(Container { d88, states });
        id
    }

    pub fn container(&self, id: ContainerId) -> Option<&D88Container> {
        self.containers.get(id.0).map(|container| &container.d88)
    }

    pub fn contains(&self, image: ImageRef) -> bool {
        self.container(image.container)
            .is_some_and(|container| image.image_index < container.images().len())
    }

    /// Changes a mount at a boundary chosen by the machine.
    pub fn set_mount(&mut self, drive: u8, image: Option<ImageRef>) -> bool {
        if image.is_some_and(|image| !self.contains(image)) {
            return false;
        }
        let Some(unit) = drive
            .checked_sub(1)
            .map(usize::from)
            .filter(|&unit| unit < self.drives.len())
        else {
            return false;
        };
        self.drives[unit] = image;
        self.inserting[unit] = None;
        true
    }

    /// The disk selected for a drive, including one still being inserted.
    pub fn mounted(&self, drive: u8) -> Option<MountedDisk> {
        let unit = usize::from(drive.checked_sub(1)?);
        let image = self
            .inserting
            .get(unit)?
            .map(|(image, _)| image)
            .or(self.drives[unit])?;
        Some(MountedDisk {
            drive,
            container: image.container,
            image_index: image.image_index,
        })
    }

    /// Sets session protection without changing the archived D88 header.
    pub fn set_protection(&mut self, image: ImageRef, protected: bool) -> bool {
        let Some(state) = self
            .containers
            .get_mut(image.container.0)
            .and_then(|container| container.states.get_mut(image.image_index))
        else {
            return false;
        };
        state.protected = protected;
        true
    }

    pub fn generation(&self, image: ImageRef) -> Option<u64> {
        Some(
            self.containers
                .get(image.container.0)?
                .states
                .get(image.image_index)?
                .generation,
        )
    }

    /// Inserts replacement disks at once, so that a reset never boots from an empty drive.
    pub(crate) fn finish_insertions(&mut self) {
        for (drive, inserting) in self.drives.iter_mut().zip(&mut self.inserting) {
            if let Some((image, _)) = inserting.take() {
                *drive = Some(image);
            }
        }
    }

    /// Replacing a disk empties the drive first; ejecting or filling an empty drive does not.
    fn apply_mount(&mut self, unit: usize, image: Option<ImageRef>, now: u64) {
        let swapping = self.drives[unit].is_some() || self.inserting[unit].is_some();
        match image {
            Some(image) if swapping => {
                let at =
                    self.inserting[unit].map_or(now.saturating_add(SWAP_EMPTY_TICKS), |(_, at)| at);
                self.drives[unit] = None;
                self.inserting[unit] = Some((image, at));
            }
            _ => {
                self.drives[unit] = image;
                self.inserting[unit] = None;
            }
        }
    }

    fn image_at(&self, unit: u8) -> Option<ImageRef> {
        self.drives.get(usize::from(unit)).copied().flatten()
    }

    fn update(
        &mut self,
        track: Track,
        f: impl FnOnce(&mut D88Container, usize, usize) -> Result<(), UpdateError>,
    ) -> Result<(), MediaError> {
        let image = self.image_at(track.unit).ok_or(MediaError::MissingSector)?;
        let physical = track_index(track).ok_or(MediaError::MissingSector)?;
        let container = &mut self.containers[image.container.0];
        let state = &mut container.states[image.image_index];
        if state.protected {
            return Err(MediaError::WriteProtected);
        }
        f(&mut container.d88, image.image_index, physical).map_err(|error| match error {
            UpdateError::MissingSector => MediaError::MissingSector,
            UpdateError::WriteProtected => MediaError::WriteProtected,
            UpdateError::WrongLength { .. } | UpdateError::InvalidTrack => MediaError::WriteFailed,
        })?;
        state.generation = state.generation.saturating_add(1);
        Ok(())
    }
}

impl Media for DiskMedia {
    fn needs_idle_notification(&self) -> bool {
        self.pending.iter().any(Option::is_some) || self.inserting.iter().any(Option::is_some)
    }

    fn drive_idle(&mut self, unit: u8, now: u64) {
        let unit = usize::from(unit);
        if let Some(change) = self.pending.get_mut(unit).and_then(Option::take) {
            self.apply_mount(unit, change.image, now);
        }
        if let Some((image, _)) = self
            .inserting
            .get_mut(unit)
            .and_then(|inserting| inserting.take_if(|(_, at)| now >= *at))
        {
            self.drives[unit] = Some(image);
        }
    }

    fn ready(&self, unit: u8) -> bool {
        self.image_at(unit).is_some()
    }

    fn write_protected(&self, unit: u8) -> bool {
        self.image_at(unit).is_some_and(|image| {
            let container = &self.containers[image.container.0];
            container.d88.images()[image.image_index].write_protected
                || container.states[image.image_index].protected
        })
    }

    fn sector_count(&self, track: Track) -> usize {
        let Some((image, physical)) = self.image_at(track.unit).zip(track_index(track)) else {
            return 0;
        };
        self.containers[image.container.0].d88.images()[image.image_index]
            .sectors(physical)
            .map_or(0, <[_]>::len)
    }

    fn sector(&self, track: Track, slot: usize) -> Option<Sector<'_>> {
        let image = self.image_at(track.unit)?;
        let disk = self.container(image.container)?;
        let physical = track_index(track)?;
        let entry = disk.images()[image.image_index]
            .sectors(physical)?
            .get(slot)?;
        Some(Sector {
            id: entry.id.into(),
            bytes: disk.sector_data(image.image_index, physical, slot)?,
            deleted: entry.deleted_mark != 0,
            status: entry.status,
        })
    }

    fn write_sector(
        &mut self,
        track: Track,
        slot: usize,
        bytes: &[u8],
        deleted: bool,
    ) -> Result<(), MediaError> {
        self.update(track, |disk, image, physical| {
            disk.write_sector(image, physical, slot, bytes, Some(deleted))
        })
    }

    fn format_track(&mut self, track: Track, ids: &[SectorId], fill: u8) -> Result<(), MediaError> {
        let ids: Vec<_> = ids
            .iter()
            .map(|id| [id.cylinder, id.head, id.record, id.size])
            .collect();
        self.update(track, |disk, image, physical| {
            disk.format_track(image, physical, &ids, fill)
        })
    }
}

fn track_index(track: Track) -> Option<usize> {
    (track.head < 2).then(|| usize::from(track.cylinder) * 2 + usize::from(track.head))
}
