use std::path::PathBuf;

use pc88_machine::GuestTick;

use crate::{BootConfig, Drive, ResolvedBoot, SessionMode, Volume};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountedMedia {
    pub drive: Drive,
    pub image_index: usize,
    /// Original D88 label bytes.
    pub name: Vec<u8>,
    pub write_protected: bool,
    /// D88 file backing the image, when the session loaded it from storage.
    pub path: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionSnapshot {
    pub generation: u64,
    pub guest_tick: GuestTick,
    pub frame_count: u64,
    pub mode: SessionMode,
    pub active_boot: ResolvedBoot,
    /// Configuration of the active boot before `Auto` was resolved.
    pub active_config: BootConfig,
    pub pending_boot: Option<BootConfig>,
    pub drive_activity: [bool; 2],
    pub mounted_media: [Option<MountedMedia>; 2],
    pub volume: Volume,
    /// The built-in boot ROM stands in for a missing `N88.ROM`.
    pub builtin_boot_rom: bool,
}
