//! PC-8801FA clock domains and ROM configuration.

pub use pc88_crtc::Monitor;
use pc88_opna::SoundChip;

use crate::boot_rom::BOOT_ROM;

pub const GUEST_HZ: u64 = 7_987_248;
pub const SUB_CPU_HZ: u64 = GUEST_HZ / 2;
pub const BASIC_CAPACITY: usize = 0x8000;
pub const EXTENSION_CAPACITY: usize = 0x2000;
pub const FONT_CAPACITY: usize = 0x0800;

pub(crate) const BUILTIN_ANK: &[u8; FONT_CAPACITY] = include_bytes!("../assets/ank.bin");
/// Built-in contents of `KANJI1.ROM` and `KANJI2.ROM`, for when they are missing.
pub const SUBSTITUTE_KANJI: [&[u8]; 2] = [
    include_bytes!("../assets/kanji1.bin"),
    include_bytes!("../assets/kanji2.bin"),
];

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BasicMode {
    N,
    V1Soft,
    V1Hard,
    #[default]
    V2,
}

impl BasicMode {
    pub(crate) fn standard_speed_waits(self) -> bool {
        matches!(self, Self::N | Self::V1Soft)
    }
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CpuClock {
    #[default]
    Mhz4,
    Mhz8,
}

impl CpuClock {
    pub const fn frequency(self) -> u64 {
        GUEST_HZ / self.guest_ticks_per_tstate()
    }

    pub const fn guest_ticks_per_tstate(self) -> u64 {
        match self {
            Self::Mhz4 => 2,
            Self::Mhz8 => 1,
        }
    }
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct MachineProfile {
    pub main_cpu_clock: CpuClock,
    pub sound_chip: SoundChip,
    pub monitor: Monitor,
    pub memory_wait: bool,
    /// Extended RAM cards of 128 KB each: 0 (none), 1 to 4, or 8 (1 MB).
    pub ext_ram_cards: u8,
}

impl Default for MachineProfile {
    fn default() -> Self {
        Self {
            main_cpu_clock: CpuClock::Mhz4,
            sound_chip: SoundChip::Ym2608,
            monitor: Monitor::Khz24,
            memory_wait: false,
            ext_ram_cards: 0,
        }
    }
}

impl MachineProfile {
    pub const REQUIRED_ROMS: &[&str] = &["N88.ROM"];
    pub const MAIN_RAM_BYTES: usize = 0x10000;
    pub const TEXT_RAM_BYTES: usize = 0x1000;
    pub const GRAPHICS_RAM_BYTES: usize = 0xc000;
    pub const DRIVES: usize = 2;
}

/// ROM bytes after host file validation. Empty images use the fallback mapping.
#[derive(bincode::Encode, bincode::Decode, Clone, Debug, Default, Eq, PartialEq)]
pub struct RomSet {
    pub n88: Vec<u8>,
    pub n80: Vec<u8>,
    pub extensions: [Vec<u8>; 4],
    pub disk_rom: Vec<u8>,
    pub font: Vec<u8>,
    pub kanji: [Vec<u8>; 2],
}

impl RomSet {
    /// The built-in boot ROM, for hosts whose user has no `N88.ROM`.
    ///
    /// It only starts the disk in drive 1; there is no BASIC or BIOS.
    pub fn builtin_boot() -> Self {
        Self {
            n88: BOOT_ROM.to_vec(),
            ..Self::default()
        }
    }

    pub fn is_builtin_boot(&self) -> bool {
        self.n88 == BOOT_ROM
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kanji_rom_holds_the_same_ank_glyphs() {
        assert_eq!(SUBSTITUTE_KANJI[0][0x1000..0x1800], BUILTIN_ANK[..]);
    }
}
