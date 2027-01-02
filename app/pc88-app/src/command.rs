use std::num::NonZeroU32;
use std::path::PathBuf;

use pc88_machine::{Cpu, Key};

use crate::boot::{BootConfig, BootPatch};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Drive {
    One,
    Two,
}

impl Drive {
    pub const ALL: [Self; 2] = [Self::One, Self::Two];

    pub const fn from_number(number: u8) -> Option<Self> {
        match number {
            1 => Some(Self::One),
            2 => Some(Self::Two),
            _ => None,
        }
    }

    pub const fn unit(self) -> u8 {
        match self {
            Self::One => 0,
            Self::Two => 1,
        }
    }

    pub const fn number(self) -> u8 {
        self.unit() + 1
    }
}

/// Host playback level in percent. It scales what the speakers play, never the
/// guest PCM, so observed audio stays the same at every level.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Volume(u8);

impl Volume {
    pub const MAX: u8 = 100;
    pub const DEFAULT: Self = Self(80);
    pub const FULL: Self = Self(Self::MAX);

    /// Returns `None` above [`Self::MAX`].
    pub const fn new(percent: u8) -> Option<Self> {
        if percent <= Self::MAX {
            Some(Self(percent))
        } else {
            None
        }
    }

    /// Parses a decimal percentage from 0 to 100.
    pub fn parse(text: &str) -> Option<Self> {
        text.parse().ok().and_then(Self::new)
    }

    pub const fn percent(self) -> u8 {
        self.0
    }

    /// Moves the level by `delta` percentage points, stopping at 0 and 100.
    pub fn stepped(self, delta: i16) -> Self {
        Self((i16::from(self.0) + delta).clamp(0, i16::from(Self::MAX)) as u8)
    }
}

impl Default for Volume {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How much sound the host queues before playing it. A longer queue delays the
/// sound but covers a slow host that falls behind for a moment.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AudioBuffer {
    #[default]
    Ms40,
    Ms100,
    Ms150,
    Ms200,
}

impl AudioBuffer {
    /// Every length, from the shortest.
    pub const ALL: [Self; 4] = [Self::Ms40, Self::Ms100, Self::Ms150, Self::Ms200];

    pub const fn millis(self) -> u32 {
        match self {
            Self::Ms40 => 40,
            Self::Ms100 => 100,
            Self::Ms150 => 150,
            Self::Ms200 => 200,
        }
    }

    /// Parses one of the lengths in milliseconds.
    pub fn parse(text: &str) -> Option<Self> {
        let millis = text.parse().ok()?;
        Self::ALL
            .into_iter()
            .find(|buffer| buffer.millis() == millis)
    }

    /// The next longer length, or `None` at the longest.
    pub fn longer(self) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|buffer| buffer.millis() > self.millis())
    }

    /// The next shorter length, or `None` at the shortest.
    pub fn shorter(self) -> Option<Self> {
        Self::ALL
            .into_iter()
            .rfind(|buffer| buffer.millis() < self.millis())
    }

    /// How many frames of about 18 ms a late session makes up for. The sound of
    /// the rest is never made, so the limit grows with the queue.
    pub(crate) const fn catch_up_frames(self) -> u32 {
        self.millis() / 18 - 1
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reset {
    Warm,
    Cold(BootPatch),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyAction {
    Down(Key),
    Up(Key),
    ReleaseAll,
    Tap { key: Key, frames: NonZeroU32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionEffect {
    Observe,
    ChangeState,
    RunGuest,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    Status,
    ReadText,
    Screenshot {
        path: Option<PathBuf>,
    },
    DiskImages {
        path: PathBuf,
    },
    Pause,
    Resume,
    SetBoot(BootConfig),
    Reset(Reset),
    Key(KeyAction),
    Step {
        cpu: Cpu,
        count: NonZeroU32,
    },
    RunFrames {
        frames: NonZeroU32,
        screenshot: bool,
    },
    TypeText {
        text: String,
        max_frames: NonZeroU32,
    },
    Mount {
        drive: Drive,
        path: PathBuf,
        image_index: usize,
        write_protected: bool,
    },
    Eject {
        drive: Drive,
    },
    SetWriteProtect {
        drive: Drive,
        protected: bool,
    },
    SetVolume(Volume),
}

impl Command {
    pub const fn execution_effect(&self) -> ExecutionEffect {
        match self {
            Self::Status | Self::ReadText | Self::Screenshot { .. } | Self::DiskImages { .. } => {
                ExecutionEffect::Observe
            }
            Self::Step { .. }
            | Self::RunFrames { .. }
            | Self::TypeText { .. }
            | Self::Key(KeyAction::Tap { .. }) => ExecutionEffect::RunGuest,
            Self::Pause
            | Self::Resume
            | Self::SetBoot(_)
            | Self::Reset(_)
            | Self::Key(_)
            | Self::Mount { .. }
            | Self::Eject { .. }
            | Self::SetWriteProtect { .. }
            | Self::SetVolume(_) => ExecutionEffect::ChangeState,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandResult<T> {
    pub generation: u64,
    pub value: T,
}

#[cfg(test)]
mod tests {
    use super::Volume;

    #[test]
    fn volume_accepts_only_zero_to_one_hundred_percent() {
        assert_eq!(Volume::parse("0").map(Volume::percent), Some(0));
        assert_eq!(Volume::parse("100").map(Volume::percent), Some(100));
        assert_eq!(Volume::parse("101"), None);
        assert_eq!(Volume::parse("-1"), None);
        assert_eq!(Volume::parse("50%"), None);
    }

    #[test]
    fn volume_steps_stop_at_the_ends() {
        assert_eq!(Volume::DEFAULT.stepped(10).percent(), 90);
        assert_eq!(Volume::DEFAULT.stepped(30).percent(), 100);
        assert_eq!(Volume::DEFAULT.stepped(-100).percent(), 0);
    }
}
