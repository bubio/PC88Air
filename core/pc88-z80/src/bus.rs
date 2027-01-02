//! Suspendable, CPU-local bus requests.

use crate::Registers;
use crate::instructions::State;

/// The access that the machine commits at a scheduled bus boundary.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub enum BusCycle {
    /// An M1 opcode fetch.
    OpcodeFetch(u16),
    /// A memory read.
    MemoryRead(u16),
    /// A memory write.
    MemoryWrite { address: u16, value: u8 },
    /// A read from a full 16-bit Z80 port address.
    IoRead(u16),
    /// A write to a full 16-bit Z80 port address.
    IoWrite { port: u16, value: u8 },
    /// An interrupt acknowledge cycle that samples the vector.
    InterruptAcknowledge,
    /// An on-chip cycle that advances the CPU without accessing the bus.
    Internal,
}

/// A bus transaction whose side effects have not occurred yet.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct BusRequest {
    pub(crate) cycle: BusCycle,
    pub(crate) started_at: u64,
    pub(crate) completes_at: u64,
}

impl BusRequest {
    /// Returns the access to commit.
    pub const fn cycle(self) -> BusCycle {
        self.cycle
    }

    /// Returns the starting CPU-local T-state.
    pub const fn started_at(self) -> u64 {
        self.started_at
    }

    /// Returns the CPU-local T-state at which to complete the request.
    pub const fn completes_at(self) -> u64 {
        self.completes_at
    }
}

/// Performs bus cycles in place while an instruction executes, so it runs
/// once instead of once per cycle.
pub trait CycleSink {
    /// Commits `request` now and returns its response and the T-state it
    /// completed at, including any WAIT. Returns `None`, without side effects,
    /// to leave the cycle to `request_cycle` and `complete_cycle`.
    fn perform(&mut self, request: BusRequest) -> Option<(BusResponse, u64)>;

    /// Optionally complete two consecutive three-state reads in address order.
    /// Decline both without side effects if either cycle needs individual handling.
    fn read_word(&mut self, _address: u16, _start: u64) -> Option<(u16, u64)> {
        None
    }

    /// Optionally finish a PUSH, CALL or RST with one internal T-state and
    /// two three-state writes, high byte first. Decline without side effects.
    fn push_word(&mut self, _sp: u16, _word: u16, _start: u64) -> Option<u64> {
        None
    }

    /// Called after a jump to the same or an earlier address. If the CPU has
    /// been at `point` before and nothing it reads can have changed, the sink
    /// may return whole periods of that loop to skip.
    fn at_loop(&mut self, _point: LoopPoint) -> Option<LoopSkip> {
        None
    }
}

/// The CPU's complete state after a backward jump. The refresh counter is kept
/// apart, since it changes on every pass.
#[derive(Clone, Copy, Debug)]
pub struct LoopPoint {
    pub(crate) state: State,
    pub(crate) refresh: u8,
    pub(crate) t_states: u64,
}

/// Time to add to a CPU that repeats a loop without any other effect.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoopSkip {
    t_states: u64,
    refresh: u8,
}

impl LoopPoint {
    pub const fn t_states(&self) -> u64 {
        self.t_states
    }

    /// Whether the CPU will execute the same instructions from both points,
    /// as long as it reads the same values and does not read R.
    pub fn same_state(&self, other: &Self) -> bool {
        self.state == other.state
    }

    /// Moves this point `count` times the distance from `previous`.
    pub fn skip(&mut self, previous: &Self, count: u32) -> LoopSkip {
        let refresh = self.refresh.wrapping_sub(previous.refresh);
        let skip = LoopSkip {
            t_states: (self.t_states - previous.t_states) * u64::from(count),
            refresh: refresh.wrapping_mul(count as u8) & 0x7f,
        };
        self.advance(skip);
        skip
    }

    fn advance(&mut self, skip: LoopSkip) {
        self.t_states += skip.t_states;
        self.refresh = (self.refresh & 0x80) | (self.refresh.wrapping_add(skip.refresh) & 0x7f);
    }
}

impl LoopSkip {
    pub(crate) fn apply(self, registers: &mut Registers, t_states: &mut u64) {
        *t_states += self.t_states;
        registers.r = (registers.r & 0x80) | (registers.r.wrapping_add(self.refresh) & 0x7f);
    }
}

/// Performs nothing in place: every cycle goes through `request_cycle`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoSink;

impl CycleSink for NoSink {
    fn perform(&mut self, _: BusRequest) -> Option<(BusResponse, u64)> {
        None
    }
}

/// A committed machine response.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub enum BusResponse {
    /// A byte read from memory, a port, or an interrupt acknowledge.
    Read(u8),
    /// A write completed.
    Written,
}

/// An invalid completion or a CPU-local timing overflow.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BusError {
    /// The transaction is no longer pending.
    StaleRequest,
    /// The response does not match the requested access.
    UnexpectedResponse,
    /// The CPU-local timeline cannot represent the requested deadline.
    TimingOverflow,
    /// A fetch-only operation was mixed with instruction execution.
    WrongExecutionMode,
}
