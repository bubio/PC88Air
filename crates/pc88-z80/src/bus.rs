//! Suspendable, CPU-local bus requests.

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
