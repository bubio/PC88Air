//! Test inputs and provenance for fixed reference runs.

pub const BUBILATOR_WINDOWS: &str = "5b3ab701fe611711b5470b33af6e3f3d7291c040";
pub const BUBILATOR_CORE: &str = "60c3cbd82d71aaa3c171e04f57d343a1933ff2f5";
pub const QUASI88: &str = "b74475c0ad245b2f45cbd1737f9223f175dc3152";
pub const MAIN_CLOCKS_HZ: [u32; 2] = [3_993_624, 7_987_248];
pub const RHYTHM_FILES: [&str; 6] = [
    "2608_BD.WAV",
    "2608_SD.WAV",
    "2608_TOP.WAV",
    "2608_HH.WAV",
    "2608_TOM.WAV",
    "2608_RIM.WAV",
];

pub const RTC_SEED: RtcSeed = RtcSeed {
    year: 2024,
    month: 2,
    day: 28,
    hour: 23,
    minute: 59,
    second: 58,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RtcSeed {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

#[derive(Debug, Eq, PartialEq)]
pub struct AssetIdentity<'a> {
    pub file_name: &'a str,
    pub provenance: &'a str,
    pub byte_len: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BasicMode {
    N,
    V1Soft,
    V1Hard,
    V2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BootSource {
    Rom,
    Disk,
}

#[derive(Debug, Eq, PartialEq)]
pub struct MachineConfig {
    pub main_clock_hz: u32,
    pub basic_mode: BasicMode,
    pub boot_source: BootSource,
}

#[derive(Debug, Eq, PartialEq)]
pub struct TimedInput<'a> {
    pub guest_tick: u64,
    pub action: &'a str,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Observation<'a> {
    pub checkpoint: &'a str,
    pub quantity: &'a str,
    pub expected: i64,
    pub unit: &'a str,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Tolerance<'a> {
    pub quantity: &'a str,
    pub maximum_difference: u64,
    pub rationale: &'a str,
}

#[derive(Debug)]
pub struct ReferenceCase<'a> {
    pub reference_revision: &'a str,
    pub asset_hashes: &'a [AssetIdentity<'a>],
    pub machine_config: MachineConfig,
    pub rtc_seed: RtcSeed,
    pub timed_input: &'a [TimedInput<'a>],
    pub checkpoints: &'a [&'a str],
    pub expected_observations: &'a [Observation<'a>],
    pub tolerances: &'a [Tolerance<'a>],
    pub known_differences: &'a [&'a str],
}

/// A synthetic ROM that masks interrupts and halts at the reset vector.
pub fn halt_rom() -> Vec<u8> {
    let mut bytes = vec![0; 32 * 1024];
    bytes[..2].copy_from_slice(&[0xf3, 0x76]);
    bytes
}

/// A single-image 2D D88 fixture with one 256-byte C0/H0/R1 sector.
pub fn single_sector_d88(fill: u8, write_protected: bool) -> Vec<u8> {
    const DISK_HEADER: u32 = 0x2b0;
    const SECTOR_HEADER: u32 = 16;
    const SECTOR_SIZE: u16 = 256;
    const DISK_SIZE: u32 = DISK_HEADER + SECTOR_HEADER + SECTOR_SIZE as u32;

    let mut disk = vec![0; DISK_SIZE as usize];
    disk[..7].copy_from_slice(b"Fixture");
    disk[0x1a] = if write_protected { 0x10 } else { 0 };
    disk[0x1c..0x20].copy_from_slice(&DISK_SIZE.to_le_bytes());
    disk[0x20..0x24].copy_from_slice(&DISK_HEADER.to_le_bytes());
    let sector = &mut disk[DISK_HEADER as usize..];
    sector[..6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
    sector[14..16].copy_from_slice(&SECTOR_SIZE.to_le_bytes());
    sector[16..].fill(fill);
    disk
}

/// Six distinguishable signed PCM fixtures in OPNA rhythm file order.
pub fn rhythm_pcm() -> [[i16; 8]; 6] {
    std::array::from_fn(|voice| {
        let peak = (voice as i16 + 1) * 512;
        [0, peak, -peak, peak / 2, -peak / 2, 0, peak / 4, 0]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_rom_starts_with_di_and_halt() {
        let rom = halt_rom();
        assert_eq!(rom.len(), 32 * 1024);
        assert_eq!(&rom[..2], &[0xf3, 0x76]);
    }

    #[test]
    fn synthetic_disk_has_one_distinguishable_sector_and_protection_flag() {
        let d88 = single_sector_d88(0xa5, true);
        assert_eq!(d88.len(), 0x3c0);
        assert_eq!(d88[0x1a], 0x10);
        assert_eq!(&d88[0x2b0..0x2b6], &[0, 0, 1, 1, 1, 0]);
        assert_eq!(&d88[0x2c0..], &[0xa5; 256]);
        assert_eq!(single_sector_d88(0x5a, false)[0x1a], 0);
    }

    #[test]
    fn each_rhythm_fixture_has_a_distinct_peak() {
        let samples = rhythm_pcm();
        for (index, voice) in samples.iter().enumerate() {
            assert_eq!(voice[1], (index as i16 + 1) * 512);
        }
    }
}
