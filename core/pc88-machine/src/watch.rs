//! Main-CPU memory views for debugging: side-effect-free reads by region and
//! write watches that stop a run after the instruction that hit them.

use std::fmt;

use pc88_video::{PLANE_SIZE, Plane};

use crate::profile::MachineProfile;

/// Main-CPU memory where it physically lives, addressed by offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MemoryRegion {
    /// The 64KB of main RAM, including the RAM under the ROMs and GVRAM.
    Ram,
    /// The 4KB high-speed text VRAM.
    TextRam,
    GvramBlue,
    GvramRed,
    GvramGreen,
}

impl MemoryRegion {
    pub const ALL: [Self; 5] = [
        Self::Ram,
        Self::TextRam,
        Self::GvramBlue,
        Self::GvramRed,
        Self::GvramGreen,
    ];

    /// The name the MCP `space` argument uses, as in Bubilator88Core.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ram => "ram",
            Self::TextRam => "tvram",
            Self::GvramBlue => "gvram-blue",
            Self::GvramRed => "gvram-red",
            Self::GvramGreen => "gvram-green",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|region| region.name() == name)
    }

    pub const fn size(self) -> usize {
        match self {
            Self::Ram => MachineProfile::MAIN_RAM_BYTES,
            Self::TextRam => MachineProfile::TEXT_RAM_BYTES,
            Self::GvramBlue | Self::GvramRed | Self::GvramGreen => PLANE_SIZE,
        }
    }

    pub(crate) const fn plane(plane: Plane) -> Self {
        match plane {
            Plane::Blue => Self::GvramBlue,
            Plane::Red => Self::GvramRed,
            Plane::Green => Self::GvramGreen,
        }
    }
}

/// Where a main-CPU write landed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryLocation {
    Region(MemoryRegion, usize),
    /// Extended RAM, mapped under 8000H; only CPU-address watches see it.
    ExtRam(u16),
}

impl fmt::Display for MemoryLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Region(region, offset) => write!(f, "{} {offset:04X}", region.name()),
            Self::ExtRam(address) => write!(f, "ext-ram {address:04X}"),
        }
    }
}

/// What a watch covers: CPU addresses whatever is mapped there, or a region.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WatchSpace {
    Cpu,
    Region(MemoryRegion),
}

/// A range of main-CPU memory whose first write stops a watched run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WriteWatch {
    pub space: WatchSpace,
    pub start: usize,
    pub length: usize,
}

impl WriteWatch {
    /// A CPU-address watch sees every write to its addresses. A region watch
    /// sees an ALU write only on the planes whose byte it changed, since the
    /// ALU's mode decides which planes it reaches.
    fn covers(&self, write: Write, location: MemoryLocation, changed: bool) -> bool {
        let address = write.address;
        if write.via_alu && !changed && matches!(self.space, WatchSpace::Region(_)) {
            return false;
        }
        let offset = match (self.space, location) {
            (WatchSpace::Cpu, _) => usize::from(address),
            (WatchSpace::Region(region), MemoryLocation::Region(hit, offset)) if region == hit => {
                offset
            }
            _ => return false,
        };
        (self.start..self.start + self.length).contains(&offset)
    }
}

/// The first watched write of a run. `pc`, `tick` and `frame` are filled in
/// when the writing instruction completes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WatchHit {
    /// Index into the watches the run was given.
    pub watch: usize,
    /// Address of the instruction that wrote.
    pub pc: u16,
    /// CPU address of the write.
    pub address: u16,
    pub location: MemoryLocation,
    /// The CPU's operand. Through the GVRAM ALU it is not the plane's new byte.
    pub value: u8,
    pub before: u8,
    pub after: u8,
    pub via_alu: bool,
    /// Guest tick and frame count at the end of the writing instruction.
    pub tick: u64,
    pub frame: u64,
}

/// Watches armed for one run. Never saved: save states hold none.
#[derive(Debug, Default)]
pub(crate) struct ArmedWatches {
    watches: Vec<WriteWatch>,
    pub(crate) hit: Option<WatchHit>,
}

impl ArmedWatches {
    pub(crate) fn arm(&mut self, watches: &[WriteWatch]) {
        self.watches.clear();
        self.watches.extend_from_slice(watches);
        self.hit = None;
    }

    pub(crate) fn disarm(&mut self) -> Option<WatchHit> {
        self.watches.clear();
        self.hit.take()
    }

    pub(crate) fn armed(&self) -> bool {
        !self.watches.is_empty()
    }

    /// Records the first write that a watch covers.
    pub(crate) fn observe(&mut self, write: Write, changes: &[(MemoryLocation, u8, u8)]) {
        if self.hit.is_some() {
            return;
        }
        for &(location, before, after) in changes {
            if let Some(watch) = self
                .watches
                .iter()
                .position(|watch| watch.covers(write, location, before != after))
            {
                self.hit = Some(WatchHit {
                    watch,
                    pc: 0,
                    address: write.address,
                    location,
                    value: write.value,
                    before,
                    after,
                    via_alu: write.via_alu,
                    tick: 0,
                    frame: 0,
                });
                return;
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Write {
    pub(crate) address: u16,
    pub(crate) value: u8,
    pub(crate) via_alu: bool,
}

impl bincode::Encode for ArmedWatches {
    fn encode<E: bincode::enc::Encoder>(
        &self,
        _: &mut E,
    ) -> Result<(), bincode::error::EncodeError> {
        Ok(())
    }
}

impl<Context> bincode::Decode<Context> for ArmedWatches {
    fn decode<D: bincode::de::Decoder<Context = Context>>(
        _: &mut D,
    ) -> Result<Self, bincode::error::DecodeError> {
        Ok(Self::default())
    }
}

bincode::impl_borrow_decode!(ArmedWatches);
