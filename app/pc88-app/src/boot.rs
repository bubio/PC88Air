use std::fmt;

use pc88_machine::{BasicMode, CpuClock, SoundChip};

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BootSource {
    #[default]
    Auto,
    Rom,
    Disk,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolvedSource {
    Rom,
    Disk,
}

/// Extended RAM sizes offered to hosts; Bubilator88's `ext_ram` names them.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExtRamSize {
    None,
    #[default]
    Kb128,
    Mb1,
}

impl ExtRamSize {
    pub const fn cards(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Kb128 => 1,
            Self::Mb1 => 8,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Kb128 => "128kb",
            Self::Mb1 => "1mb",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::None, Self::Kb128, Self::Mb1]
            .into_iter()
            .find(|size| size.name() == value)
    }
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BootConfig {
    pub basic_mode: BasicMode,
    pub cpu_clock: CpuClock,
    pub boot_source: BootSource,
    pub sound_chip: SoundChip,
    pub ext_ram: ExtRamSize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BootPatch {
    pub basic_mode: Option<BasicMode>,
    pub cpu_clock: Option<CpuClock>,
    pub boot_source: Option<BootSource>,
    pub ext_ram: Option<ExtRamSize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BootInputError {
    BasicMode(String),
    CpuClock(String),
    ExtRam(String),
}

impl fmt::Display for BootInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BasicMode(value) => write!(f, "invalid BASIC mode {value:?}"),
            Self::CpuClock(value) => write!(f, "invalid CPU clock {value:?}"),
            Self::ExtRam(value) => write!(f, "invalid extended RAM size {value:?}"),
        }
    }
}

impl std::error::Error for BootInputError {}

impl BootPatch {
    /// Validates the named modes and clocks in the automation contract.
    ///
    /// # Errors
    ///
    /// Reports an unsupported BASIC mode or clock.
    pub fn parse(mode: Option<&str>, clock: Option<&str>) -> Result<Self, BootInputError> {
        let basic_mode = match mode {
            None => None,
            Some("n-basic") => Some(BasicMode::N),
            Some("n88-v1s") => Some(BasicMode::V1Soft),
            Some("n88-v1h") => Some(BasicMode::V1Hard),
            Some("n88-v2") => Some(BasicMode::V2),
            Some(value) => return Err(BootInputError::BasicMode(value.to_owned())),
        };
        let cpu_clock = match clock {
            None => None,
            Some("4mhz") => Some(CpuClock::Mhz4),
            Some("8mhz") => Some(CpuClock::Mhz8),
            Some(value) => return Err(BootInputError::CpuClock(value.to_owned())),
        };
        Ok(Self {
            basic_mode,
            cpu_clock,
            boot_source: None,
            ext_ram: None,
        })
    }

    /// Adds the named extended RAM size (`none`, `128kb` or `1mb`).
    ///
    /// # Errors
    ///
    /// Reports a size the automation contract does not offer.
    pub fn with_ext_ram(mut self, size: Option<&str>) -> Result<Self, BootInputError> {
        self.ext_ram = match size {
            None => None,
            Some(value) => Some(
                ExtRamSize::parse(value).ok_or_else(|| BootInputError::ExtRam(value.to_owned()))?,
            ),
        };
        Ok(self)
    }
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedBoot {
    pub basic_mode: BasicMode,
    pub cpu_clock: CpuClock,
    pub boot_source: ResolvedSource,
    pub sound_chip: SoundChip,
    pub ext_ram: ExtRamSize,
}

impl BootConfig {
    pub fn resolve(self, drive_one_mounted: bool) -> ResolvedBoot {
        let boot_source = match self.boot_source {
            BootSource::Auto if drive_one_mounted => ResolvedSource::Disk,
            BootSource::Auto | BootSource::Rom => ResolvedSource::Rom,
            BootSource::Disk => ResolvedSource::Disk,
        };
        ResolvedBoot {
            basic_mode: self.basic_mode,
            cpu_clock: self.cpu_clock,
            boot_source,
            sound_chip: self.sound_chip,
            ext_ram: self.ext_ram,
        }
    }

    pub fn with_patch(self, patch: BootPatch) -> Self {
        Self {
            basic_mode: patch.basic_mode.unwrap_or(self.basic_mode),
            cpu_clock: patch.cpu_clock.unwrap_or(self.cpu_clock),
            boot_source: patch.boot_source.unwrap_or(self.boot_source),
            sound_chip: self.sound_chip,
            ext_ram: patch.ext_ram.unwrap_or(self.ext_ram),
        }
    }
}

impl From<ResolvedBoot> for BootConfig {
    fn from(active: ResolvedBoot) -> Self {
        Self {
            basic_mode: active.basic_mode,
            cpu_clock: active.cpu_clock,
            sound_chip: active.sound_chip,
            ext_ram: active.ext_ram,
            boot_source: match active.boot_source {
                ResolvedSource::Rom => BootSource::Rom,
                ResolvedSource::Disk => BootSource::Disk,
            },
        }
    }
}
