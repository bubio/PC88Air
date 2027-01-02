//! Debugging state that explicit runs consult: write watches and an audio
//! capture. Neither is part of the machine, so save states hold neither.

use pc88_machine::{MemoryRegion, PcmSample, WatchHit, WatchSpace, WriteWatch};

use crate::storage::MediaStorage;
use crate::{Cpu, ExecutionUnit, Session, SessionError, SessionMode, StateError};

/// As in Bubilator88Core.
pub const WATCH_CAPACITY: usize = 64;
/// Named checkpoints a session keeps in memory; each holds a whole save state.
pub const CHECKPOINT_CAPACITY: usize = 16;

/// A watch hit, with the id of the watch it hit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StoppedAt {
    pub id: u32,
    pub hit: WatchHit,
}

/// A watch as the session lists it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WatchEntry {
    pub id: u32,
    pub watch: WriteWatch,
}

#[derive(Debug, Default)]
pub(crate) struct Debugging {
    pub(crate) watches: Vec<WatchEntry>,
    /// Kept apart from `watches` so a run can borrow it next to the machine.
    pub(crate) armed: Vec<WriteWatch>,
    next_id: u32,
    /// Stereo PCM of every explicit run since the capture started.
    pub(crate) audio: Option<Vec<[i16; 2]>>,
    /// Named save states kept for this session only.
    checkpoints: Vec<(String, Vec<u8>)>,
}

impl Debugging {
    pub(crate) fn sink(audio: &mut Option<Vec<[i16; 2]>>) -> impl FnMut(PcmSample) + '_ {
        move |sample| {
            if let Some(audio) = audio {
                audio.push([sample.left, sample.right]);
            }
        }
    }
}

impl bincode::Encode for Debugging {
    fn encode<E: bincode::enc::Encoder>(
        &self,
        _: &mut E,
    ) -> Result<(), bincode::error::EncodeError> {
        Ok(())
    }
}

impl<Context> bincode::Decode<Context> for Debugging {
    fn decode<D: bincode::de::Decoder<Context = Context>>(
        _: &mut D,
    ) -> Result<Self, bincode::error::DecodeError> {
        Ok(Self::default())
    }
}

bincode::impl_borrow_decode!(Debugging);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WatchError {
    Full,
    /// The range runs past the end of the space; carries its size.
    OutOfRange(usize),
    Empty,
}

impl std::fmt::Display for WatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full => write!(
                f,
                "{WATCH_CAPACITY} watches are set already; remove one first"
            ),
            Self::OutOfRange(0x10000) => f.write_str("the range runs past FFFF"),
            Self::OutOfRange(size) => write!(f, "offsets run 0-{:X}", size - 1),
            Self::Empty => f.write_str("length must be at least 1"),
        }
    }
}

impl std::error::Error for WatchError {}

impl Session {
    /// Adds a watch that stops explicit runs after the main-CPU instruction
    /// that writes into it.
    ///
    /// # Errors
    ///
    /// Rejects an empty range, one past its space, or a 65th watch.
    pub fn add_watch(&mut self, watch: WriteWatch) -> Result<WatchEntry, WatchError> {
        let size = match watch.space {
            WatchSpace::Cpu => 0x10000,
            WatchSpace::Region(region) => region.size(),
        };
        if watch.length == 0 {
            return Err(WatchError::Empty);
        }
        if watch.start + watch.length > size {
            return Err(WatchError::OutOfRange(size));
        }
        let debug = &mut self.debug;
        if debug.watches.len() == WATCH_CAPACITY {
            return Err(WatchError::Full);
        }
        debug.next_id += 1;
        let entry = WatchEntry {
            id: debug.next_id,
            watch,
        };
        debug.watches.push(entry);
        debug.armed.push(watch);
        Ok(entry)
    }

    pub fn watches(&self) -> &[WatchEntry] {
        &self.debug.watches
    }

    /// Removes one watch by id; returns whether it existed.
    pub fn remove_watch(&mut self, id: u32) -> bool {
        let debug = &mut self.debug;
        let Some(index) = debug.watches.iter().position(|entry| entry.id == id) else {
            return false;
        };
        debug.watches.remove(index);
        debug.armed.remove(index);
        true
    }

    pub fn clear_watches(&mut self) {
        self.debug.watches.clear();
        self.debug.armed.clear();
    }

    /// Keeps a save state under `name`, replacing one of the same name.
    /// Returns its size in bytes.
    ///
    /// # Errors
    ///
    /// As `save_state`, and rejects a checkpoint beyond the capacity.
    pub fn save_checkpoint(&mut self, name: &str) -> Result<usize, StateError> {
        let data = self.save_state()?;
        let size = data.len();
        let checkpoints = &mut self.debug.checkpoints;
        if let Some(slot) = checkpoints.iter_mut().find(|(kept, _)| kept == name) {
            slot.1 = data;
        } else if checkpoints.len() == CHECKPOINT_CAPACITY {
            return Err(StateError::Encode(format!(
                "{CHECKPOINT_CAPACITY} checkpoints are kept already"
            )));
        } else {
            checkpoints.push((name.to_owned(), data));
        }
        Ok(size)
    }

    pub fn checkpoint(&self, name: &str) -> Option<&[u8]> {
        self.debug
            .checkpoints
            .iter()
            .find(|(kept, _)| kept == name)
            .map(|(_, data)| data.as_slice())
    }

    /// Replaces this headless session with a save state. Watches, captures,
    /// checkpoints and the volume stay, and the generation keeps counting up.
    /// Headless sessions keep disk writes in memory, so writes made since the
    /// save go back to the saved contents, as the rest of the machine does.
    ///
    /// # Errors
    ///
    /// As `load_state`, including a D88 that changed since the save, and
    /// rejects a session that is not headless or a state that was not.
    pub fn restore_headless(
        &mut self,
        data: &[u8],
        storage: &impl MediaStorage,
    ) -> Result<(), StateError> {
        if self.mode != SessionMode::Headless {
            return Err(StateError::Encode(
                "only a headless session can restore a state".into(),
            ));
        }
        let mut next = self.load_state(data, storage)?;
        if next.mode != SessionMode::Headless {
            return Err(StateError::Encode(
                "the state was saved by a session that was not headless".into(),
            ));
        }
        next.generation = self
            .generation
            .checked_add(1)
            .ok_or(StateError::Encode("session generation overflow".into()))?;
        next.debug = std::mem::take(&mut self.debug);
        // Host-only, like a reset; guest output does not depend on it.
        next.volume = self.volume;
        *self = next;
        Ok(())
    }

    /// Starts keeping the PCM of every explicit run, dropping any earlier capture.
    pub fn start_audio_capture(&mut self) {
        self.debug.audio = Some(Vec::new());
    }

    /// Ends the capture and returns its 48 kHz stereo samples.
    pub fn take_audio_capture(&mut self) -> Vec<[i16; 2]> {
        self.debug.audio.take().unwrap_or_default()
    }

    /// Reads `cpu`'s memory as it sees it now, or main-CPU memory by region.
    /// Reading has no effect on the guest.
    pub fn peek_memory(
        &self,
        cpu: Cpu,
        region: Option<MemoryRegion>,
        address: usize,
    ) -> Option<u8> {
        match (region, cpu) {
            (Some(region), _) => self.machine.peek_region(region, address),
            (None, Cpu::Main) => Some(self.machine.peek_main_memory(u16::try_from(address).ok()?)),
            (None, Cpu::Sub) => {
                self.machine.sub_cpu()?;
                Some(self.machine.read_sub_memory(u16::try_from(address).ok()?))
            }
        }
    }

    /// Runs whole frames, stopping at a watch. `completed` in the error
    /// counts the frames this call finished.
    pub(crate) fn run_debuggable(&mut self, frames: u32) -> Result<(), SessionError> {
        let start = self.machine.frame_count();
        let debug = &mut self.debug;
        let sink = Debugging::sink(&mut debug.audio);
        if debug.armed.is_empty() {
            return self
                .machine
                .run_frames(u64::from(frames), sink)
                .map_err(SessionError::Guest);
        }
        let hit = self
            .machine
            .run_frames_watched(u64::from(frames), &debug.armed, sink)
            .map_err(SessionError::Guest)?;
        match hit {
            None => Ok(()),
            Some(hit) => Err(SessionError::Watch {
                unit: ExecutionUnit::Frames,
                completed: u32::try_from(self.machine.frame_count() - start).unwrap_or(u32::MAX),
                at: StoppedAt {
                    id: self.debug.watches[hit.watch].id,
                    hit,
                },
            }),
        }
    }

    /// Steps one instruction; reports a watched main-CPU write.
    pub(crate) fn step_debuggable(&mut self, cpu: Cpu) -> Result<Option<StoppedAt>, SessionError> {
        let debug = &mut self.debug;
        let sink = Debugging::sink(&mut debug.audio);
        // A sub-CPU step cannot also stop at a main-CPU instruction
        // boundary, so watches apply to main-CPU steps only.
        if debug.armed.is_empty() || cpu == Cpu::Sub {
            self.machine
                .step_cpu(cpu, sink)
                .map_err(SessionError::Guest)?;
            return Ok(None);
        }
        let hit = self
            .machine
            .step_main_watched(&debug.armed, sink)
            .map_err(SessionError::Guest)?;
        Ok(hit.map(|hit| StoppedAt {
            id: self.debug.watches[hit.watch].id,
            hit,
        }))
    }
}
