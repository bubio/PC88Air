use std::{fmt, path::PathBuf};

use pc88_machine::{DiskMedia, Key, Machine, MachineProfile, Media, PcmBlock, RomSet, RunError};

use crate::debug::{Debugging, StoppedAt};
use crate::launch::{LaunchError, Sources};
use crate::media::PendingMedia;
use crate::storage::{RhythmSample, RomStorage, StorageError};
use crate::{
    BootConfig, BootPatch, CommandResult, Drive, ExecutionUnit, MountedMedia, Reset, ResolvedBoot,
    ResolvedSource, SessionSnapshot, Volume,
};

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionMode {
    Running,
    Paused,
    Closing,
    Headless,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionError {
    Closing,
    Headless,
    DriveReserved(Drive),
    EmptyDrive(Drive),
    UnsavedMedia(Drive),
    MountRejected(Drive),
    Guest(RunError),
    Interrupted {
        unit: ExecutionUnit,
        completed: u32,
    },
    /// An explicit run stopped after a write into a watch.
    Watch {
        unit: ExecutionUnit,
        completed: u32,
        at: StoppedAt,
    },
    GenerationOverflow,
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closing => f.write_str("session is closing"),
            Self::Headless => f.write_str("headless sessions do not run in real time"),
            Self::DriveReserved(drive) => write!(f, "drive {} is busy", drive.number()),
            Self::EmptyDrive(drive) => write!(f, "drive {} is empty", drive.number()),
            Self::UnsavedMedia(drive) => write!(f, "drive {} has unsaved changes", drive.number()),
            Self::MountRejected(drive) => write!(f, "drive {} rejected the mount", drive.number()),
            Self::Guest(error) => error.fmt(f),
            Self::Interrupted { unit, completed } => {
                write!(f, "shutdown interrupted after {completed} {}", unit.name())
            }
            Self::Watch { at, .. } => write!(f, "stopped by watch {}", at.id),
            Self::GenerationOverflow => f.write_str("session generation overflow"),
        }
    }
}

impl std::error::Error for SessionError {}

#[derive(bincode::Encode, bincode::Decode, Debug)]
pub struct Session {
    pub(crate) machine: Machine<DiskMedia>,
    pub(crate) active_boot: ResolvedBoot,
    /// Keeps `Auto` so the next cold boot and saved settings do not pin it.
    active_config: BootConfig,
    pub(crate) pending_boot: Option<BootConfig>,
    pub(crate) mode: SessionMode,
    pub(crate) generation: u64,
    pub(crate) drive_reservations: [bool; 2],
    pub(crate) pending_media: [Option<PendingMedia>; 2],
    pub(crate) before_close: Option<SessionMode>,
    rhythm: Vec<RhythmSample>,
    pub(crate) sources: Sources,
    /// Host playback level; resets and media changes keep it.
    pub(crate) volume: Volume,
    pub(crate) debug: Debugging,
}

impl Session {
    /// Creates a session from validated ROM inputs and prepared initial mounts.
    pub fn new(config: BootConfig, mode: SessionMode, roms: RomSet, media: DiskMedia) -> Self {
        let active_boot = config.resolve(media.mounted(Drive::One.number()).is_some());
        let profile = MachineProfile {
            main_cpu_clock: active_boot.cpu_clock,
            sound_chip: active_boot.sound_chip,
            ext_ram_cards: active_boot.ext_ram.cards(),
            ..MachineProfile::default()
        };
        let machine = Machine::new(
            profile,
            active_boot.basic_mode,
            active_boot.boot_source == ResolvedSource::Rom,
            roms,
            media,
        );
        Self {
            machine,
            active_boot,
            active_config: config,
            pending_boot: None,
            mode,
            generation: 0,
            drive_reservations: [false; 2],
            pending_media: [None; 2],
            before_close: None,
            rhythm: Vec::new(),
            sources: Sources::default(),
            volume: Volume::DEFAULT,
            debug: Debugging::default(),
        }
    }

    pub fn machine(&self) -> &Machine<DiskMedia> {
        &self.machine
    }

    pub const fn volume(&self) -> Volume {
        self.volume
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        let media = self.machine.media();
        SessionSnapshot {
            generation: self.generation,
            guest_tick: self.machine.tick(),
            frame_count: self.machine.frame_count(),
            mode: self.mode,
            active_boot: self.active_boot,
            active_config: self.active_config,
            pending_boot: self.pending_boot,
            drive_activity: Drive::ALL.map(|drive| self.machine.drive_activity(drive.unit())),
            mounted_media: Drive::ALL.map(|drive| {
                let mounted = media.mounted(drive.number())?;
                let disk = media.container(mounted.container)?;
                let image = disk.images().get(mounted.image_index)?;
                Some(MountedMedia {
                    drive,
                    image_index: mounted.image_index,
                    name: image.name_bytes().to_vec(),
                    write_protected: media.write_protected(drive.unit()),
                    path: self
                        .sources
                        .files
                        .iter()
                        .find(|entry| entry.container == mounted.container)
                        .map(|entry| entry.source.canonical_path.clone()),
                })
            }),
            volume: self.volume,
            builtin_boot_rom: self.machine.roms().is_builtin_boot(),
        }
    }

    pub fn result<T>(&self, value: T) -> CommandResult<T> {
        CommandResult {
            generation: self.generation,
            value,
        }
    }

    /// Changes a guest key at the current execution boundary.
    ///
    /// # Errors
    ///
    /// Rejects a closing session or a generation overflow.
    pub fn set_guest_key(
        &mut self,
        key: Key,
        pressed: bool,
    ) -> Result<CommandResult<()>, SessionError> {
        self.ensure_open()?;
        if self.machine.key_pressed(key) != pressed {
            self.advance_generation()?;
            self.machine.set_key(key, pressed);
        }
        Ok(self.result(()))
    }

    pub(crate) fn install_rhythm(&mut self, samples: Vec<RhythmSample>) {
        for sample in &samples {
            self.machine
                .set_rhythm_sample(sample.voice, sample.rate, sample.samples.clone());
        }
        self.rhythm = samples;
    }

    /// Resets the guest without changing mounts or moving its clock backwards.
    ///
    /// # Errors
    ///
    /// Rejects an in-progress media operation, invalid ROM inputs or a closing session.
    pub fn reset(
        &mut self,
        reset: Reset,
        storage: &impl RomStorage,
        rom_directories: &[PathBuf],
    ) -> Result<CommandResult<ResolvedBoot>, LaunchError> {
        self.ensure_open()?;
        for drive in Drive::ALL {
            if self.drive_reservations[usize::from(drive.unit())] {
                return Err(SessionError::DriveReserved(drive).into());
            }
        }
        // As Bubilator88 does, both resets apply the staged settings and pick the
        // boot source again; only a power cycle clears RAM and rereads the ROMs.
        let (patch, replacement_roms) = match reset {
            Reset::Warm => (BootPatch::default(), None),
            Reset::Cold(patch) => match storage.read_roms(rom_directories) {
                Ok(load) => (patch, Some(load.roms)),
                // Keep the built-in boot ROM until the user adds a real one.
                Err(StorageError::MissingRom { .. }) if self.machine.roms().is_builtin_boot() => {
                    (patch, None)
                }
                Err(error) => return Err(error.into()),
            },
        };
        let config = self.next_boot_config(patch);
        // A disk still on its way to the drive counts as mounted.
        let mounted = self.machine.media().mounted(Drive::One.number()).is_some();
        let active = config.resolve(mounted);
        self.advance_generation()?;
        let mut profile = self.machine.profile();
        profile.main_cpu_clock = active.cpu_clock;
        profile.sound_chip = active.sound_chip;
        profile.ext_ram_cards = active.ext_ram.cards();
        self.pending_boot = None;
        self.machine.reset(
            profile,
            active.basic_mode,
            active.boot_source == ResolvedSource::Rom,
            replacement_roms,
            reset == Reset::Warm,
        );
        let rhythm = std::mem::take(&mut self.rhythm);
        self.install_rhythm(rhythm);
        self.active_boot = active;
        self.active_config = config;
        Ok(self.result(active))
    }

    /// Runs one frame only when the desktop session is running.
    ///
    /// # Errors
    ///
    /// Reports a guest execution or generation error.
    pub fn automatic_frame(&mut self) -> Result<Option<PcmBlock>, SessionError> {
        if self.mode != SessionMode::Running {
            return Ok(None);
        }
        self.advance_frame().map(Some)
    }

    /// Runs one explicit frame in either desktop or headless mode.
    ///
    /// # Errors
    ///
    /// Rejects a closing session or a guest execution failure.
    pub fn explicit_frame(&mut self) -> Result<CommandResult<PcmBlock>, SessionError> {
        self.ensure_open()?;
        if self.mode == SessionMode::Running {
            self.set_running(false)?;
        }
        let block = self.advance_frame()?;
        Ok(self.result(block))
    }

    fn advance_frame(&mut self) -> Result<PcmBlock, SessionError> {
        let (_, pcm) = self
            .machine
            .run_frame_output()
            .map_err(SessionError::Guest)?;
        self.advance_generation()?;
        Ok(pcm)
    }

    /// Stages the configuration for the next successful reset.
    ///
    /// # Errors
    ///
    /// Rejects changes while closing or if the generation cannot advance.
    pub fn stage_boot(
        &mut self,
        config: BootConfig,
    ) -> Result<CommandResult<BootConfig>, SessionError> {
        self.ensure_open()?;
        if self.pending_boot != Some(config) {
            self.advance_generation()?;
            self.pending_boot = Some(config);
        }
        Ok(self.result(config))
    }

    /// The configuration the next reset applies, with `patch` on top.
    pub fn next_boot_config(&self, patch: BootPatch) -> BootConfig {
        self.pending_boot
            .unwrap_or(self.active_config)
            .with_patch(patch)
    }

    /// Sets the host playback level. The guest and its PCM are unaffected.
    ///
    /// # Errors
    ///
    /// Rejects a closing session or a generation overflow.
    pub fn set_volume(&mut self, volume: Volume) -> Result<CommandResult<Volume>, SessionError> {
        self.ensure_open()?;
        if self.volume != volume {
            self.advance_generation()?;
            self.volume = volume;
        }
        Ok(self.result(volume))
    }

    /// Controls whether a desktop session advances in real time.
    ///
    /// # Errors
    ///
    /// Rejects a closing or headless session.
    pub fn set_running(
        &mut self,
        running: bool,
    ) -> Result<CommandResult<SessionMode>, SessionError> {
        self.ensure_open()?;
        if self.mode == SessionMode::Headless {
            return Err(SessionError::Headless);
        }
        let mode = if running {
            SessionMode::Running
        } else {
            SessionMode::Paused
        };
        if self.mode != mode {
            self.advance_generation()?;
            self.mode = mode;
        }
        Ok(self.result(mode))
    }

    /// Reserves a drive before beginning I/O, without publishing a media change.
    ///
    /// # Errors
    ///
    /// Rejects duplicate reservations and reservations during closing.
    pub fn reserve_drive(&mut self, drive: Drive) -> Result<(), SessionError> {
        self.ensure_open()?;
        let reservation = &mut self.drive_reservations[usize::from(drive.unit())];
        if *reservation {
            return Err(SessionError::DriveReserved(drive));
        }
        *reservation = true;
        Ok(())
    }

    pub fn release_drive(&mut self, drive: Drive) {
        self.drive_reservations[usize::from(drive.unit())] = false;
    }

    pub(crate) fn ensure_open(&self) -> Result<(), SessionError> {
        if self.mode == SessionMode::Closing {
            Err(SessionError::Closing)
        } else {
            Ok(())
        }
    }

    pub(crate) fn advance_generation(&mut self) -> Result<(), SessionError> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or(SessionError::GenerationOverflow)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeStorage, disk};
    use crate::{BootSource, CpuClock};
    use pc88_machine::RhythmVoice;
    use std::num::NonZeroU32;

    const COLD: Reset = Reset::Cold(BootPatch {
        basic_mode: None,
        cpu_clock: None,
        boot_source: None,
        ext_ram: None,
    });

    #[test]
    fn a_cold_reset_reads_the_roms_again_and_clears_ram() {
        let storage = FakeStorage::with_disks(&[]);
        let mut session = storage.open(SessionMode::Paused, [None, None]);
        let blank = session.machine.peek_main_memory(0x9000);
        let marker = !blank;
        session.machine.write_main_memory(0x9000, marker);
        storage.files().roms.as_mut().unwrap().n88 = vec![0x76];
        session.reset(Reset::Warm, &storage, &[]).unwrap();
        assert_eq!(session.machine.peek_main_memory(0x9000), marker);
        assert_eq!(session.machine.peek_main_memory(0), 0xf3);
        session.reset(COLD, &storage, &[]).unwrap();
        assert_eq!(session.machine.peek_main_memory(0x9000), blank);
        assert_eq!(session.machine.peek_main_memory(0), 0x76);
    }

    #[test]
    fn only_the_builtin_boot_rom_survives_a_missing_rom_file() {
        for builtin in [false, true] {
            let storage = FakeStorage::with_disks(&[]);
            if builtin {
                storage.files().roms = Some(RomSet::builtin_boot());
            }
            let mut session = storage.open(SessionMode::Paused, [None, None]);
            assert_eq!(session.snapshot().builtin_boot_rom, builtin);
            storage.files().roms = None;
            let before = session.snapshot();
            let result = session.reset(COLD, &storage, &[]);
            if builtin {
                result.unwrap();
                assert!(session.snapshot().builtin_boot_rom);
            } else {
                assert!(matches!(
                    result,
                    Err(LaunchError::Storage(StorageError::MissingRom { .. }))
                ));
                assert_eq!(session.snapshot(), before);
            }
        }
    }

    #[test]
    fn a_reset_applies_the_settings_and_picks_the_boot_source_again() {
        // Port 40H reports a ROM boot in bit 3.
        let rom_boot = |session: &mut Session| session.machine.read_main_port(0x40) & 8 != 0;
        let storage = FakeStorage::with_disks(&["a"]);
        let mut session = storage.open(SessionMode::Paused, [None, None]);
        assert!(rom_boot(&mut session));
        session
            .change_mount(Drive::One, Some(disk("a")), &storage)
            .unwrap();
        let clock = Some(CpuClock::Mhz4);
        let patch = BootPatch {
            cpu_clock: clock,
            ..BootPatch::default()
        };
        let active = session
            .reset(Reset::Cold(patch), &storage, &[])
            .unwrap()
            .value;
        assert_eq!(active.boot_source, ResolvedSource::Disk);
        assert!(!rom_boot(&mut session));
        assert_eq!(session.machine.profile().main_cpu_clock, CpuClock::Mhz4);
        assert_eq!(
            session.snapshot().active_config.boot_source,
            BootSource::Auto
        );
        session.change_mount(Drive::One, None, &storage).unwrap();
        let active = session.reset(Reset::Warm, &storage, &[]).unwrap().value;
        assert_eq!(active.boot_source, ResolvedSource::Rom);
        assert_eq!(active.cpu_clock, CpuClock::Mhz4);
        assert!(rom_boot(&mut session));
    }

    #[test]
    fn a_reserved_drive_blocks_a_reset() {
        let storage = FakeStorage::with_disks(&[]);
        let mut session = storage.open(SessionMode::Paused, [None, None]);
        session.reserve_drive(Drive::Two).unwrap();
        let before = session.snapshot();
        assert!(matches!(
            session.reset(Reset::Warm, &storage, &[]),
            Err(LaunchError::State(SessionError::DriveReserved(Drive::Two)))
        ));
        assert_eq!(session.snapshot(), before);
        session.release_drive(Drive::Two);
        session.reset(Reset::Warm, &storage, &[]).unwrap();
    }

    #[test]
    fn rhythm_samples_play_before_and_after_a_reset() {
        let plays = |session: &mut Session| {
            for (register, value) in [(0x11, 0x3f), (0x18, 0xdf), (0x10, 0x01)] {
                session.machine.write_main_port(0x44, register);
                session.machine.write_main_port(0x45, value);
            }
            let pcm = session.explicit_frame().unwrap().value;
            pcm.samples.iter().any(|sample| *sample != [0; 2])
        };
        let storage = FakeStorage::with_disks(&[]);
        let mut silent = storage.open(SessionMode::Paused, [None, None]);
        assert!(!plays(&mut silent));
        storage.files().rhythm = vec![RhythmSample {
            voice: RhythmVoice::BassDrum,
            rate: NonZeroU32::new(48_000).unwrap(),
            samples: vec![[8000; 2]; 4800].into(),
        }];
        let mut session = storage.open(SessionMode::Paused, [None, None]);
        assert!(plays(&mut session));
        session.reset(COLD, &storage, &[]).unwrap();
        assert!(plays(&mut session));
    }

    #[test]
    fn only_a_running_session_advances_by_itself() {
        let storage = FakeStorage::with_disks(&[]);
        let mut session = storage.open(SessionMode::Paused, [None, None]);
        assert!(session.automatic_frame().unwrap().is_none());
        let generation = session.set_running(true).unwrap().generation;
        assert_eq!(session.set_running(true).unwrap().generation, generation);
        assert_eq!(session.snapshot().mode, SessionMode::Running);
        let block = session.automatic_frame().unwrap().unwrap();
        assert!(!block.samples.is_empty());
        assert_eq!(session.snapshot().frame_count, 1);
        assert_eq!(session.snapshot().generation, generation + 1);
        // An explicit frame pauses the session first.
        session.explicit_frame().unwrap();
        assert_eq!(session.snapshot().mode, SessionMode::Paused);
        assert_eq!(session.snapshot().frame_count, 2);
        assert!(session.automatic_frame().unwrap().is_none());
    }

    #[test]
    fn a_closing_session_refuses_every_change() {
        let storage = FakeStorage::with_disks(&["a"]);
        let mut session = storage.open(SessionMode::Paused, [None, None]);
        session.close_media(&storage, false).unwrap();
        let before = session.snapshot();
        let closing = Err(SessionError::Closing);
        let key = Key::new(2, 1).unwrap();
        assert_eq!(session.set_guest_key(key, true).map(|_| ()), closing);
        assert_eq!(session.explicit_frame().map(|_| ()), closing);
        assert_eq!(session.set_running(true).map(|_| ()), closing);
        assert_eq!(session.set_volume(Volume::FULL).map(|_| ()), closing);
        assert_eq!(session.reserve_drive(Drive::One), closing);
        assert_eq!(
            session.stage_boot(BootConfig::default()).map(|_| ()),
            closing
        );
        assert!(matches!(
            session.reset(Reset::Warm, &storage, &[]),
            Err(LaunchError::State(SessionError::Closing))
        ));
        assert!(matches!(
            session.change_mount(Drive::One, Some(disk("a")), &storage),
            Err(LaunchError::State(SessionError::Closing))
        ));
        assert_eq!(session.snapshot(), before);
    }
}
