//! Z80 registers and resumable instruction execution.

pub mod bus;
pub mod disassemble;
mod instructions;

use bus::{BusCycle, BusError, BusRequest, BusResponse, CycleSink, NoSink};
use instructions::{Access, Instruction, State};
pub use instructions::{InstructionStart, PolledPort};

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InterruptMode {
    #[default]
    Mode0,
    Mode1,
    Mode2,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
enum Decode {
    Opcode(Option<instructions::Index>),
    Cb,
    Ed,
    Halt,
    Irq,
    Nmi,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Debug, Default)]
enum Phase {
    #[default]
    Boundary,
    Decode(Decode),
    Execute(Instruction, State),
}

/// Byte-paired Z80 registers, including the alternate bank.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct Registers {
    pub af: u16,
    pub bc: u16,
    pub de: u16,
    pub hl: u16,
    pub af_alt: u16,
    pub bc_alt: u16,
    pub de_alt: u16,
    pub hl_alt: u16,
    pub ix: u16,
    pub iy: u16,
    pub sp: u16,
    pub pc: u16,
    pub i: u8,
    pub r: u8,
}

impl Default for Registers {
    fn default() -> Self {
        Self {
            af: 0,
            bc: 0,
            de: 0,
            hl: 0,
            af_alt: 0,
            bc_alt: 0,
            de_alt: 0,
            hl_alt: 0,
            ix: 0,
            iy: 0,
            sp: u16::MAX,
            pc: 0,
            i: 0,
            r: 0,
        }
    }
}

/// A byte delivered at the end of a fetch or interrupt acknowledge.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fetch {
    Opcode(u8),
    InterruptVector(u8),
}

/// A Z80's CPU-local state, independent of the machine bus.
#[derive(bincode::Encode, bincode::Decode, Clone, Debug, Default)]
pub struct Z80 {
    pub registers: Registers,
    pub iff1: bool,
    pub iff2: bool,
    pub interrupt_mode: InterruptMode,
    irq_asserted: bool,
    nmi_line: bool,
    nmi_pending: bool,
    halted: bool,
    inhibit_irq: bool,
    wz: u16,
    q: u8,
    t_states: u64,
    pending: Option<BusRequest>,
    phase: Phase,
    responses: Vec<BusResponse>,
    next_access: Option<Access>,
}

/// State at the last bus cycle of a simple IN. Time and the refresh
/// counter are tracked separately by a caller checking a read-only loop.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct InputState {
    state: State,
    opcode: u8,
    port: u16,
}

impl Z80 {
    pub fn input_state(&self) -> Option<InputState> {
        let BusCycle::IoRead(port) = self.pending?.cycle else {
            return None;
        };
        let Phase::Execute(instruction, state) = self.phase else {
            return None;
        };
        let opcode = match instruction {
            Instruction::Base(0xdb, None) => 0xdb,
            Instruction::Ed(code) if code & 0xc7 == 0x40 => code,
            _ => return None,
        };
        Some(InputState {
            state: state.without_refresh(),
            opcode,
            port,
        })
    }

    /// Repeat a verified read-only interval ending at the same pending IN.
    /// The caller guarantees no reads or writes of R in the interval.
    pub fn repeat_input(&mut self, elapsed: u64, refresh: u8) -> Option<BusRequest> {
        let mut request = self.pending?;
        let Phase::Execute(instruction, _) = self.phase else {
            return None;
        };
        if !matches!(request.cycle, BusCycle::IoRead(_)) {
            return None;
        }
        request.completes_at = request.completes_at.checked_add(elapsed)?;
        request.started_at += elapsed;
        self.t_states += elapsed;
        self.registers.r =
            (self.registers.r & 0x80) | (self.registers.r.wrapping_add(refresh) & 0x7f);
        self.phase = Phase::Execute(instruction, State::from_cpu(self));
        self.pending = Some(request);
        Some(request)
    }

    /// Returns completed CPU-local T-states.
    pub const fn t_states(&self) -> u64 {
        self.t_states
    }

    /// Updates the maskable IRQ line without disturbing a pending fetch.
    pub fn set_irq_line(&mut self, asserted: bool) {
        self.irq_asserted = asserted;
    }

    /// Latches a nonmaskable interrupt on the assertion edge.
    pub fn set_nmi_line(&mut self, asserted: bool) {
        self.nmi_pending |= asserted && !self.nmi_line;
        self.nmi_line = asserted;
    }

    pub const fn halted(&self) -> bool {
        self.halted
    }

    pub const fn at_instruction_boundary(&self) -> bool {
        matches!(self.phase, Phase::Boundary) && self.pending.is_none()
    }

    fn boundary_decode(&self) -> Decode {
        if self.nmi_pending {
            Decode::Nmi
        } else if self.irq_asserted && self.iff1 && !self.inhibit_irq {
            Decode::Irq
        } else if self.halted {
            Decode::Halt
        } else {
            Decode::Opcode(None)
        }
    }

    /// Completes HALT fetches through `limit` on a bus with no WAIT or
    /// read effects. The caller must keep interrupt lines stable throughout.
    pub fn run_halted(&mut self, limit: u64) {
        if self.irq_asserted || self.nmi_pending || !self.halted || !self.at_instruction_boundary()
        {
            return;
        }
        let count = limit.saturating_sub(self.t_states) / 4;
        if count == 0 {
            return;
        }
        self.t_states += count * 4;
        self.registers.r =
            (self.registers.r & 0x80) | (self.registers.r.wrapping_add(count as u8) & 0x7f);
        self.inhibit_irq = false;
        self.q = 0;
    }

    /// Executes an ordinary M1 fetch and as much of its instruction as the
    /// sink accepts. On false, use the regular cycle path (including IRQ/NMI).
    pub fn try_fetch_with<S: CycleSink>(&mut self, sink: &mut S) -> bool {
        if self.pending.is_some() {
            return false;
        }
        let decode = match self.phase {
            Phase::Boundary => self.boundary_decode(),
            Phase::Decode(decode) => decode,
            Phase::Execute(..) => return false,
        };
        if matches!(decode, Decode::Nmi | Decode::Irq) {
            return false;
        }
        let Some(completes_at) = self.t_states.checked_add(4) else {
            return false;
        };
        let request = BusRequest {
            cycle: BusCycle::OpcodeFetch(self.registers.pc),
            started_at: self.t_states,
            completes_at,
        };
        let Some((response, end)) = sink.perform(request) else {
            return false;
        };
        self.inhibit_irq = false;
        self.t_states = end;
        self.decode(decode, response, sink);
        true
    }

    /// Returns the next uncommitted CPU cycle. Repeated calls return the same request.
    /// Update registers or interrupt mode only at an instruction boundary.
    ///
    /// # Errors
    ///
    /// Rejects overflowing deadlines or a pending fetch-only request.
    pub fn request_cycle(&mut self) -> Result<BusRequest, BusError> {
        if let Some(request) = self.pending {
            return if matches!(self.phase, Phase::Boundary) {
                Err(BusError::WrongExecutionMode)
            } else {
                Ok(request)
            };
        }
        let boundary = match self.phase {
            Phase::Boundary => Some(self.boundary_decode()),
            Phase::Decode(decode) => Some(decode),
            Phase::Execute(..) => None,
        };
        let access = if let Some(decode) = boundary {
            match decode {
                Decode::Irq => Access::new(
                    BusCycle::InterruptAcknowledge,
                    if self.interrupt_mode == InterruptMode::Mode0 {
                        6
                    } else {
                        7
                    },
                ),
                Decode::Nmi => Access::new(BusCycle::Internal, 5),
                _ => Access::new(BusCycle::OpcodeFetch(self.registers.pc), 4),
            }
        } else {
            self.next_access.ok_or(BusError::WrongExecutionMode)?
        };
        let request = self.issue(access)?;
        if let Some(decode) = boundary {
            if matches!(self.phase, Phase::Boundary) {
                self.inhibit_irq = false;
                if matches!(decode, Decode::Nmi) {
                    self.nmi_pending = false;
                }
            }
            self.phase = Phase::Decode(decode);
        }
        Ok(request)
    }

    /// Delays a CPU cycle before the machine commits its effects.
    ///
    /// # Errors
    ///
    /// Rejects stale requests or overflowing deadlines.
    pub fn defer_cycle(&mut self, request: BusRequest, waits: u64) -> Result<BusRequest, BusError> {
        if matches!(self.phase, Phase::Boundary) {
            return Err(BusError::StaleRequest);
        }
        self.defer(request, waits)
    }

    /// Completes the cycle once. Returns true at the next instruction boundary.
    ///
    /// # Errors
    ///
    /// Rejects stale requests and responses of the wrong kind.
    pub fn complete_cycle(
        &mut self,
        request: BusRequest,
        response: BusResponse,
    ) -> Result<bool, BusError> {
        self.complete_cycle_with(request, response, &mut NoSink)
    }

    /// Completes the cycle like `complete_cycle`, then lets `sink` perform the
    /// instruction's following cycles in place. Returns true at the next
    /// instruction boundary.
    ///
    /// # Errors
    ///
    /// Rejects stale requests and responses of the wrong kind.
    pub fn complete_cycle_with<S: CycleSink>(
        &mut self,
        request: BusRequest,
        response: BusResponse,
        sink: &mut S,
    ) -> Result<bool, BusError> {
        if self.pending != Some(request) || matches!(self.phase, Phase::Boundary) {
            return Err(BusError::StaleRequest);
        }
        let expects_read = !matches!(
            request.cycle,
            BusCycle::Internal | BusCycle::MemoryWrite { .. } | BusCycle::IoWrite { .. }
        );
        if expects_read != matches!(response, BusResponse::Read(_)) {
            return Err(BusError::UnexpectedResponse);
        }
        self.t_states = request.completes_at;
        self.pending = None;
        match self.phase {
            Phase::Decode(decode) => self.decode(decode, response, sink),
            Phase::Execute(instruction, mut state) => {
                if let (BusCycle::IoRead(port), BusResponse::Read(value)) =
                    (request.cycle, response)
                    && state.finish_input(instruction, port, value)
                {
                    self.finish(state);
                } else {
                    self.responses.push(response);
                    self.evaluate(instruction, state, sink);
                }
            }
            Phase::Boundary => unreachable!("validated pending request"),
        }
        Ok(self.at_instruction_boundary())
    }

    fn decode<S: CycleSink>(&mut self, decode: Decode, response: BusResponse, sink: &mut S) {
        let byte = match response {
            BusResponse::Read(byte) => byte,
            BusResponse::Written => 0,
        };
        self.refresh();
        let instruction = match decode {
            Decode::Halt => {
                self.q = 0;
                self.phase = Phase::Boundary;
                return;
            }
            Decode::Nmi => {
                self.halted = false;
                self.iff1 = false;
                Instruction::Interrupt(0x66, None)
            }
            Decode::Irq => {
                self.halted = false;
                self.iff1 = false;
                self.iff2 = false;
                match self.interrupt_mode {
                    // Bubilator88Core runs only an RST byte in IM0 and treats
                    // any other byte as an acknowledge. The main CPU's i8214
                    // puts level * 2 on the bus; running INT3's 06h as
                    // `LD B,n` would swallow the ROM's next byte.
                    InterruptMode::Mode0 if byte & 0xc7 == 0xc7 => {
                        return self.opcode(byte, None, sink);
                    }
                    InterruptMode::Mode0 => {
                        self.q = 0;
                        self.phase = Phase::Boundary;
                        return;
                    }
                    InterruptMode::Mode1 => Instruction::Interrupt(0x38, None),
                    InterruptMode::Mode2 => {
                        let table = u16::from_be_bytes([self.registers.i, byte]);
                        Instruction::Interrupt(0, Some(table))
                    }
                }
            }
            Decode::Opcode(index) => {
                self.registers.pc = self.registers.pc.wrapping_add(1);
                return self.opcode(byte, index, sink);
            }
            Decode::Cb | Decode::Ed => {
                self.registers.pc = self.registers.pc.wrapping_add(1);
                if matches!(decode, Decode::Cb) {
                    Instruction::Cb(byte)
                } else {
                    Instruction::Ed(byte)
                }
            }
        };
        self.evaluate(instruction, State::from_cpu(self), sink);
    }

    fn opcode<S: CycleSink>(&mut self, byte: u8, index: Option<instructions::Index>, sink: &mut S) {
        use instructions::Index;
        match byte {
            0xdd | 0xfd => {
                self.q = 0;
                let index = if byte == 0xdd { Index::Ix } else { Index::Iy };
                self.phase = Phase::Decode(Decode::Opcode(Some(index)));
            }
            0xed => self.phase = Phase::Decode(Decode::Ed),
            0xcb => match index {
                Some(index) => {
                    self.evaluate(Instruction::IndexedCb(index), State::from_cpu(self), sink)
                }
                None => self.phase = Phase::Decode(Decode::Cb),
            },
            _ => self.evaluate(Instruction::Base(byte, index), State::from_cpu(self), sink),
        }
    }

    fn evaluate<S: CycleSink>(&mut self, instruction: Instruction, state: State, sink: &mut S) {
        let mut result = state;
        match instruction.run(&mut result, &mut self.responses, sink, &mut self.t_states) {
            Ok(()) => self.finish(result),
            Err(access) => {
                // Only a suspended instruction needs the initial register snapshot.
                self.phase = Phase::Execute(instruction, state);
                self.next_access = Some(access);
            }
        }
    }

    fn finish(&mut self, state: State) {
        state.commit(self);
        self.responses.clear();
        self.next_access = None;
        self.phase = Phase::Boundary;
    }

    fn refresh(&mut self) {
        self.registers.r = (self.registers.r & 0x80) | (self.registers.r.wrapping_add(1) & 0x7f);
    }

    fn issue(&mut self, access: Access) -> Result<BusRequest, BusError> {
        let request = BusRequest {
            cycle: access.cycle,
            started_at: self.t_states,
            completes_at: self
                .t_states
                .checked_add(u64::from(access.duration))
                .ok_or(BusError::TimingOverflow)?,
        };
        self.pending = Some(request);
        Ok(request)
    }

    /// Requests the bus phase at an instruction boundary.
    ///
    /// # Errors
    ///
    /// Returns an error if the next deadline would overflow.
    pub fn request_fetch(&mut self) -> Result<BusRequest, BusError> {
        if !matches!(self.phase, Phase::Boundary) {
            return Err(BusError::WrongExecutionMode);
        }
        if let Some(request) = self.pending {
            return Ok(request);
        }
        let (cycle, duration) = if self.iff1 && self.irq_asserted {
            (BusCycle::InterruptAcknowledge, 7)
        } else {
            (BusCycle::OpcodeFetch(self.registers.pc), 4)
        };
        self.issue(Access::new(cycle, duration))
    }

    /// Extends an uncommitted bus cycle by the supplied WAIT states.
    ///
    /// # Errors
    ///
    /// Rejects stale requests and deadlines that would overflow.
    pub fn defer_fetch(&mut self, request: BusRequest, waits: u64) -> Result<BusRequest, BusError> {
        if !matches!(self.phase, Phase::Boundary) {
            return Err(BusError::WrongExecutionMode);
        }
        self.defer(request, waits)
    }

    fn defer(&mut self, request: BusRequest, waits: u64) -> Result<BusRequest, BusError> {
        if self.pending != Some(request) {
            return Err(BusError::StaleRequest);
        }
        let request = BusRequest {
            completes_at: request
                .completes_at
                .checked_add(waits)
                .ok_or(BusError::TimingOverflow)?,
            ..request
        };
        self.pending = Some(request);
        Ok(request)
    }

    /// Consumes a committed fetch result exactly once.
    ///
    /// # Errors
    ///
    /// Rejects a stale request or a response other than a read byte.
    pub fn complete_fetch(
        &mut self,
        request: BusRequest,
        response: BusResponse,
    ) -> Result<Fetch, BusError> {
        if !matches!(self.phase, Phase::Boundary) {
            return Err(BusError::WrongExecutionMode);
        }
        if self.pending != Some(request) {
            return Err(BusError::StaleRequest);
        }
        let BusResponse::Read(byte) = response else {
            return Err(BusError::UnexpectedResponse);
        };
        let fetch = match request.cycle {
            BusCycle::OpcodeFetch(_) => {
                self.registers.pc = self.registers.pc.wrapping_add(1);
                Fetch::Opcode(byte)
            }
            BusCycle::InterruptAcknowledge => {
                self.iff1 = false;
                self.iff2 = false;
                Fetch::InterruptVector(byte)
            }
            _ => return Err(BusError::UnexpectedResponse),
        };
        // M1 increments only the low seven bits of the refresh register.
        self.refresh();
        self.t_states = request.completes_at;
        self.pending = None;
        Ok(fetch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FNV-1a, enough to fingerprint bus traces and CPU state.
    struct Digest(u64);

    impl Digest {
        fn add(&mut self, bytes: &[u8]) {
            for &byte in bytes {
                self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }

        fn add_debug(&mut self, value: impl std::fmt::Debug) {
            self.add(format!("{value:?}").as_bytes());
        }
    }

    /// xorshift64*, so every case is reproducible from its seed.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn byte(&mut self) -> u8 {
            self.next() as u8
        }

        fn word(&mut self) -> u16 {
            self.next() as u16
        }
    }

    /// Random contents that only remember the bytes written.
    struct Memory {
        seed: u64,
        written: Vec<(u16, u8)>,
    }

    impl Memory {
        fn read(&self, address: u16) -> u8 {
            self.written
                .iter()
                .rev()
                .find(|(at, _)| *at == address)
                .map_or_else(
                    || (Rng(self.seed ^ u64::from(address) << 32 | 1).next() >> 56) as u8,
                    |(_, value)| *value,
                )
        }

        fn write(&mut self, address: u16, value: u8) {
            self.written.push((address, value));
        }
    }

    enum Start {
        Opcode(&'static [u8], u8),
        Irq(InterruptMode),
        Nmi,
        Halted,
    }

    /// The bus the traced instruction sees: random WAITs, memory and ports.
    struct Harness<'a> {
        rng: Rng,
        memory: Memory,
        vector: u8,
        digest: &'a mut Digest,
    }

    impl Harness<'_> {
        /// WAIT states for the next cycle. Draws from the generator in the
        /// same order whichever path performs the cycle.
        fn waits(&mut self, cycle: BusCycle) -> Option<u64> {
            (self.rng.byte() & 3 == 0 && cycle != BusCycle::Internal)
                .then(|| u64::from(self.rng.byte() & 3))
        }

        fn respond(&mut self, request: BusRequest) -> BusResponse {
            self.digest.add_debug(request);
            match request.cycle() {
                BusCycle::OpcodeFetch(address) | BusCycle::MemoryRead(address) => {
                    BusResponse::Read(self.memory.read(address))
                }
                BusCycle::MemoryWrite { address, value } => {
                    self.memory.write(address, value);
                    BusResponse::Written
                }
                BusCycle::IoRead(port) => BusResponse::Read((port >> 3) as u8 ^ self.vector),
                BusCycle::InterruptAcknowledge => BusResponse::Read(self.vector),
                BusCycle::IoWrite { .. } | BusCycle::Internal => BusResponse::Written,
            }
        }
    }

    /// Performs memory and internal cycles in place, declining ports, the
    /// interrupt acknowledge and some cycles chosen by their start time.
    struct InPlace<'h, 'a>(&'h mut Harness<'a>);

    impl CycleSink for InPlace<'_, '_> {
        fn perform(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
            let declined = matches!(
                request.cycle(),
                BusCycle::IoRead(_) | BusCycle::IoWrite { .. } | BusCycle::InterruptAcknowledge
            ) || request.started_at().wrapping_mul(0x9e37_79b9) >> 7 & 3 == 0;
            if declined {
                return None;
            }
            let waits = self.0.waits(request.cycle()).unwrap_or(0);
            let request = BusRequest {
                completes_at: request.completes_at() + waits,
                ..request
            };
            Some((self.0.respond(request), request.completes_at()))
        }
    }

    /// Runs one instruction from a random CPU state and records every bus
    /// cycle, the WAIT-extended timing and the CPU state at the boundary.
    /// `in_place` lets a sink perform cycles during execution.
    fn trace(start: &Start, seed: u64, digest: &mut Digest, in_place: bool) {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut memory = Memory {
            seed: rng.next(),
            written: Vec::new(),
        };
        let mut cpu = Z80 {
            registers: Registers {
                af: rng.word(),
                bc: rng.word(),
                de: rng.word(),
                hl: rng.word(),
                af_alt: rng.word(),
                bc_alt: rng.word(),
                de_alt: rng.word(),
                hl_alt: rng.word(),
                ix: rng.word(),
                iy: rng.word(),
                sp: rng.word(),
                pc: rng.word(),
                i: rng.byte(),
                r: rng.byte(),
            },
            iff1: rng.byte() & 1 != 0,
            iff2: rng.byte() & 1 != 0,
            interrupt_mode: [
                InterruptMode::Mode0,
                InterruptMode::Mode1,
                InterruptMode::Mode2,
            ][usize::from(rng.byte() % 3)],
            wz: rng.word(),
            q: rng.byte(),
            t_states: u64::from(rng.byte()),
            ..Z80::default()
        };
        match *start {
            Start::Opcode(prefix, opcode) => {
                let mut pc = cpu.registers.pc;
                for &byte in prefix.iter().chain([opcode].iter()) {
                    memory.write(pc, byte);
                    pc = pc.wrapping_add(1);
                }
                // DDCB/FDCB put the displacement before the opcode.
                if prefix.len() == 2 {
                    let at = cpu.registers.pc.wrapping_add(2);
                    memory.write(at.wrapping_add(1), opcode);
                    memory.write(at, rng.byte());
                }
            }
            Start::Irq(mode) => {
                cpu.interrupt_mode = mode;
                cpu.iff1 = true;
                cpu.set_irq_line(true);
            }
            Start::Nmi => cpu.set_nmi_line(true),
            Start::Halted => cpu.halted = true,
        }
        let vector = rng.byte();
        let mut harness = Harness {
            rng,
            memory,
            vector,
            digest,
        };
        for _ in 0..64 {
            if in_place && cpu.try_fetch_with(&mut InPlace(&mut harness)) {
                if cpu.at_instruction_boundary() {
                    break;
                }
                continue;
            }
            let mut request = cpu.request_cycle().unwrap();
            if let Some(waits) = harness.waits(request.cycle()) {
                request = cpu.defer_cycle(request, waits).unwrap();
            }
            let response = harness.respond(request);
            let done = if in_place {
                cpu.complete_cycle_with(request, response, &mut InPlace(&mut harness))
            } else {
                cpu.complete_cycle(request, response)
            };
            if done.unwrap() {
                break;
            }
        }
        let digest = harness.digest;
        assert!(
            cpu.at_instruction_boundary(),
            "an instruction ends within 64 cycles"
        );
        digest.add_debug((
            cpu.registers,
            cpu.iff1,
            cpu.iff2,
            cpu.interrupt_mode,
            cpu.halted,
            cpu.inhibit_irq,
            cpu.wz,
            cpu.q,
            cpu.t_states,
        ));
    }

    /// Locks the bus trace and resulting state of every opcode, prefix and
    /// interrupt entry, so a restructured executor can be checked against this
    /// one. Change the expected value only for an intended change in behavior.
    #[test]
    fn every_opcode_keeps_its_bus_trace_and_result() {
        assert_eq!(opcode_digest(false), 0x7017_3165_9acb_4924);
    }

    /// Performing cycles in place must not change any bus cycle, its timing
    /// or the resulting state, including when the sink declines midway.
    #[test]
    fn cycles_performed_in_place_keep_every_bus_trace_and_result() {
        assert_eq!(opcode_digest(true), 0x7017_3165_9acb_4924);
    }

    /// Runs until the next cycle starts at or after `end` and leaves that
    /// cycle pending. `blocks` runs instructions through the sink.
    fn run_random_code(cpu: &mut Z80, harness: &mut Harness<'_>, end: u64, blocks: bool) {
        /// Declines every cycle from `end` on, besides those `InPlace` does.
        struct Until<'h, 'a>(InPlace<'h, 'a>, u64);
        impl CycleSink for Until<'_, '_> {
            fn perform(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
                (request.started_at() < self.1)
                    .then(|| self.0.perform(request))
                    .flatten()
            }
        }
        loop {
            if blocks && cpu.pending.is_none() {
                let start = cpu.run_instructions(&mut Until(InPlace(harness), end));
                assert!(start.is_none() || !cpu.at_instruction_boundary());
            }
            let mut request = cpu.request_cycle().unwrap();
            if request.started_at() >= end {
                return;
            }
            if let Some(waits) = harness.waits(request.cycle()) {
                request = cpu.defer_cycle(request, waits).unwrap();
            }
            let response = harness.respond(request);
            cpu.complete_cycle(request, response).unwrap();
        }
    }

    /// Random code reaches prefixes, EI, HALT and interrupts in any order.
    #[test]
    fn instruction_blocks_match_the_cycle_path_over_random_code() {
        for seed in 1..=400_u64 {
            let run = |blocks: bool| {
                let mut digest = Digest(0xcbf2_9ce4_8422_2325);
                let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
                let mut cpu = Z80 {
                    registers: Registers {
                        pc: rng.word(),
                        sp: rng.word(),
                        hl: rng.word(),
                        ..Registers::default()
                    },
                    iff1: seed & 1 != 0,
                    interrupt_mode: InterruptMode::Mode1,
                    ..Z80::default()
                };
                let mut harness = Harness {
                    memory: Memory {
                        seed: rng.next(),
                        written: Vec::new(),
                    },
                    vector: rng.byte(),
                    rng,
                    digest: &mut digest,
                };
                let mut states = Vec::new();
                for step in 1..=12 {
                    cpu.set_irq_line(seed >> 1 & step & 3 == 1);
                    cpu.set_nmi_line(seed + step == 100);
                    run_random_code(&mut cpu, &mut harness, step * 97, blocks);
                    states.push(format!("{cpu:?}"));
                }
                states.push(format!("{:x}", digest.0));
                states
            };
            let (blocks, cycles) = (run(true), run(false));
            assert_eq!(blocks, cycles, "seed {seed}");
        }
    }

    #[test]
    fn halted_fetches_match_complete_cycles_through_the_limit() {
        let initial = Z80 {
            halted: true,
            registers: Registers {
                r: 0xfe,
                ..Registers::default()
            },
            t_states: 11,
            q: 0x28,
            ..Z80::default()
        };
        for limit in [0, 11, 14, 15, 16, 19, 1043, 1046] {
            let mut fast = initial.clone();
            fast.run_halted(limit);
            let mut stepped = initial.clone();
            while stepped.t_states() + 4 <= limit {
                let fetch = stepped.request_cycle().unwrap();
                stepped
                    .complete_cycle(fetch, BusResponse::Read(0xff))
                    .unwrap();
            }
            assert_eq!(fast.t_states(), stepped.t_states());
            assert_eq!(State::from_cpu(&fast), State::from_cpu(&stepped));
            assert_eq!(fast.request_cycle(), stepped.request_cycle());
        }
    }

    #[test]
    fn halted_fetches_leave_interrupts_and_pending_cycles_to_the_bus() {
        let halted = Z80 {
            halted: true,
            iff1: true,
            ..Z80::default()
        };
        let mut irq = halted.clone();
        irq.set_irq_line(true);
        let mut nmi = halted.clone();
        nmi.set_nmi_line(true);
        let mut pending = halted;
        pending.request_cycle().unwrap();
        for mut cpu in [irq, nmi, pending] {
            let mut reference = cpu.clone();
            cpu.run_halted(100);
            assert_eq!(cpu.t_states(), 0);
            assert_eq!(cpu.request_cycle(), reference.request_cycle());
        }
    }

    #[test]
    fn a_call_can_finish_with_a_paired_stack_write_after_its_operand() {
        struct Call;

        impl CycleSink for Call {
            fn perform(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
                match request.cycle() {
                    BusCycle::OpcodeFetch(0) => Some((BusResponse::Read(0xcd), 5)),
                    BusCycle::OpcodeFetch(0x1234) => None,
                    other => panic!("unexpected cycle {other:?}"),
                }
            }

            fn read_word(&mut self, address: u16, start: u64) -> Option<(u16, u64)> {
                assert_eq!((address, start), (1, 5));
                Some((0x1234, 13))
            }

            fn push_word(&mut self, sp: u16, word: u16, start: u64) -> Option<u64> {
                assert_eq!((sp, word, start), (0x9100, 3, 13));
                Some(start + 1 + 2 * (3 + 1))
            }
        }

        let mut cpu = Z80::default();
        cpu.registers.sp = 0x9100;
        cpu.run_instructions(&mut Call);
        assert!(cpu.at_instruction_boundary());
        assert!(cpu.responses.is_empty());
        assert_eq!(cpu.registers.pc, 0x1234);
        assert_eq!(cpu.registers.sp, 0x90fe);
        assert_eq!(cpu.t_states(), 22);
    }

    #[test]
    fn paired_operand_survives_suspension_between_the_data_reads() {
        struct Operand;

        impl CycleSink for Operand {
            fn perform(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
                match request.cycle() {
                    BusCycle::OpcodeFetch(0) => Some((BusResponse::Read(0x2a), 4)), // LD HL,(nn)
                    BusCycle::MemoryRead(0x9234) => Some((BusResponse::Read(0xcd), 16)),
                    BusCycle::MemoryRead(0x9235) => None,
                    other => panic!("unexpected access {other:?}"),
                }
            }

            fn read_word(&mut self, address: u16, start: u64) -> Option<(u16, u64)> {
                match (address, start) {
                    (1, 4) => Some((0x9234, 12)), // one WAIT per byte
                    (0x9234, 12) => None,
                    other => panic!("unexpected word {other:?}"),
                }
            }
        }

        let mut cpu = Z80::default();
        cpu.run_instructions(&mut Operand);
        let high = cpu.request_cycle().unwrap();
        assert_eq!(high.cycle(), BusCycle::MemoryRead(0x9235));
        assert_eq!(high.started_at(), 16);
        assert!(cpu.complete_cycle(high, BusResponse::Read(0xab)).unwrap());
        assert_eq!(cpu.registers.hl, 0xabcd);
        assert_eq!(cpu.registers.pc, 3);
        assert_eq!(cpu.t_states(), 19);
    }

    #[test]
    fn instruction_blocks_can_stop_after_every_cycle_of_an_opcode() {
        struct Trace<'a>(&'a [(BusRequest, BusResponse)]);

        impl CycleSink for Trace<'_> {
            fn perform(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
                let (&(expected, response), rest) = self.0.split_first()?;
                assert_eq!(request, expected);
                self.0 = rest;
                Some((response, request.completes_at()))
            }
        }

        for op in 0..=u8::MAX {
            for af in [0x5500, 0xaaff] {
                let initial = Z80 {
                    registers: Registers {
                        pc: 0xffff,
                        af,
                        hl: 0x4012,
                        r: 0xff,
                        ..Registers::default()
                    },
                    q: 0x28,
                    wz: 0x1234,
                    ..Z80::default()
                };
                let mut reference = initial.clone();
                let mut trace = Vec::new();
                loop {
                    let request = reference.request_cycle().unwrap();
                    let response = match request.cycle() {
                        BusCycle::OpcodeFetch(0xffff) => BusResponse::Read(op),
                        BusCycle::OpcodeFetch(_) | BusCycle::MemoryRead(_) => {
                            BusResponse::Read(0xfe)
                        }
                        BusCycle::IoRead(_) => BusResponse::Read(0xab),
                        _ => BusResponse::Written,
                    };
                    trace.push((request, response));
                    let done = reference.complete_cycle(request, response).unwrap();
                    let mut fast = initial.clone();
                    let mut sink = Trace(&trace);
                    fast.run_instructions(&mut sink);
                    assert!(sink.0.is_empty());
                    if !done {
                        let mut suspended = reference.clone();
                        assert_eq!(
                            fast.request_cycle().unwrap(),
                            suspended.request_cycle().unwrap()
                        );
                        assert_eq!(
                            format!("{fast:?}"),
                            format!("{suspended:?}"),
                            "opcode {op:02x}"
                        );
                    } else {
                        assert!(fast.at_instruction_boundary());
                        assert_eq!(fast.t_states(), reference.t_states());
                        assert_eq!(
                            State::from_cpu(&fast),
                            State::from_cpu(&reference),
                            "opcode {op:02x}"
                        );
                        break;
                    }
                }
            }
        }
    }

    #[test]
    fn no_wait_register_blocks_match_the_cycle_path() {
        let mut rng = Rng(0x1337);
        for op in 0..=u8::MAX {
            for operand in 0..=u8::MAX {
                let registers = Registers {
                    pc: 0xffff,
                    af: rng.word(),
                    bc: rng.word(),
                    de: rng.word(),
                    hl: rng.word(),
                    sp: rng.word(),
                    r: rng.byte(),
                    ..Registers::default()
                };
                let start = || Z80 {
                    registers,
                    q: 0x28,
                    wz: 0x1234,
                    inhibit_irq: true,
                    ..Z80::default()
                };
                let read = |pc| match pc {
                    0xffff => op,
                    0 => operand,
                    _ => 0x76,
                };
                let (mut fast, mut reference) = (start(), start());
                let mut ticks = Vec::new();
                let port_start = fast.run_registers(48, read, |t| ticks.push(t));
                for t in ticks {
                    let request = reference.request_cycle().unwrap();
                    assert_eq!(request.completes_at(), t);
                    let response = match request.cycle() {
                        BusCycle::OpcodeFetch(a) | BusCycle::MemoryRead(a) => {
                            BusResponse::Read(read(a))
                        }
                        BusCycle::Internal => BusResponse::Written,
                        other => panic!("unexpected {other:?}"),
                    };
                    reference.complete_cycle(request, response).unwrap();
                }
                if let Some(t) = port_start {
                    let request = reference.request_cycle().unwrap();
                    assert_eq!(request.started_at(), t + 7);
                    assert_eq!(fast.request_cycle().unwrap(), request);
                    for cpu in [&mut reference, &mut fast] {
                        assert!(
                            cpu.complete_cycle(request, BusResponse::Read(0xab))
                                .unwrap()
                        );
                    }
                }
                assert!(reference.at_instruction_boundary());
                assert_eq!(fast.t_states(), reference.t_states());
                assert_eq!(
                    State::from_cpu(&fast),
                    State::from_cpu(&reference),
                    "opcode {op:02x}, operand {operand:02x}"
                );
            }
        }
    }

    #[test]
    fn skipped_polling_loops_match_the_cycle_path() {
        const BODY: [&[u8]; 24] = [
            &[0xdb, 0xfe],
            &[0xdb, 0xfe],
            &[0xcb, 0x5f],
            &[0xcb, 0x40],
            &[0x05],
            &[0x05],
            &[0x25],
            &[0x3d],
            &[0x04],
            &[0x47],
            &[0x78],
            &[0x80],
            &[0x88],
            &[0xb8],
            &[0x0b],
            &[0x0f],
            &[0x17],
            &[0xe6, 0x08],
            &[0xce, 0x01],
            &[0xb7],
            &[0x00],
            &[0x28, 0x01],
            &[0x20, 0x00],
            &[0x38, 0x01],
        ];
        // JP P and JP PE test flags that change while a counter runs.
        const JUMPS: [u8; 14] = [
            0x20, 0x20, 0x20, 0x28, 0x30, 0x38, 0x18, 0xc2, 0xc2, 0xca, 0xd2, 0xc3, 0xf2, 0xea,
        ];
        let mut rng = Rng(0x88);
        let mut skipped = 0;
        for seed in 0..2_000 {
            let mut code = Vec::new();
            for _ in 0..=rng.byte() % 3 {
                let start = code.len();
                for _ in 0..rng.byte() % 5 {
                    code.extend_from_slice(BODY[usize::from(rng.byte()) % BODY.len()]);
                }
                // Mostly DEC B / JR NZ.
                if !rng.byte().is_multiple_of(4) {
                    code.push(0x05);
                }
                let jump = JUMPS[usize::from(rng.byte()) % JUMPS.len()];
                if jump < 0x40 {
                    let back = start as i32 - (code.len() as i32 + 2);
                    code.extend([jump, back as u8]);
                } else {
                    code.extend([jump, start as u8, 0]);
                }
            }
            code.extend([0x18, (-(code.len() as i32 + 2)) as u8]);
            let read = |pc: u16| code.get(usize::from(pc)).copied().unwrap_or(0);
            let value = rng.byte();
            let mut fast = Z80 {
                registers: Registers {
                    af: rng.word(),
                    bc: rng.word(),
                    de: rng.word(),
                    hl: rng.word(),
                    r: rng.byte(),
                    ..Registers::default()
                },
                ..Z80::default()
            };
            let mut reference = fast.clone();
            for _ in 0..3 {
                let limit = fast.t_states() + 1 + u64::from(rng.word() % 20_000);
                let mut steps = 0;
                let mut poll = PolledPort {
                    port: 0xfe,
                    value,
                    until: u64::MAX,
                    reads: 0,
                };
                let port_start = fast.run_registers_polling(limit, read, |_| steps += 1, &mut poll);
                assert_eq!(port_start, None);
                assert!(fast.t_states() <= limit);
                // A jump into an operand can reach an unsupported opcode.
                let next = read(fast.registers.pc);
                let unsupported = match next {
                    0x08 | 0x10 => true,
                    0x00..=0x3f => matches!(next & 7, 1 | 2 | 6),
                    0xc2 | 0xc3 | 0xca | 0xd2 | 0xda => false,
                    _ => next >= 0xc0,
                };
                assert!(
                    limit - fast.t_states() < 12 || unsupported,
                    "seed {seed}: stopped at {next:02x}"
                );
                let (mut cycles, mut reads) = (0, 0);
                while reference.t_states() < fast.t_states() {
                    let request = reference.request_cycle().unwrap();
                    let response = match request.cycle() {
                        BusCycle::OpcodeFetch(a) | BusCycle::MemoryRead(a) => {
                            BusResponse::Read(read(a))
                        }
                        BusCycle::IoRead(_) => {
                            reads += 1;
                            BusResponse::Read(value)
                        }
                        BusCycle::Internal => BusResponse::Written,
                        other => panic!("unexpected {other:?}"),
                    };
                    reference.complete_cycle(request, response).unwrap();
                    cycles += 1;
                }
                assert!(reference.at_instruction_boundary());
                assert_eq!(fast.t_states(), reference.t_states(), "seed {seed}");
                assert_eq!(poll.reads, reads, "seed {seed}");
                assert_eq!(
                    State::from_cpu(&fast),
                    State::from_cpu(&reference),
                    "seed {seed}: {code:02x?}"
                );
                skipped += u32::from(steps * 4 < cycles);
            }
        }
        assert!(skipped > 2_000, "too few programs skip: {skipped}");
    }

    fn opcode_digest(in_place: bool) -> u64 {
        const PREFIXES: [&[u8]; 7] = [
            &[],
            &[0xcb],
            &[0xed],
            &[0xdd],
            &[0xfd],
            &[0xdd, 0xcb],
            &[0xfd, 0xcb],
        ];
        let mut total = Digest(0xcbf2_9ce4_8422_2325);
        for (group, prefix) in PREFIXES.into_iter().enumerate() {
            let mut digest = Digest(0xcbf2_9ce4_8422_2325);
            for opcode in 0..=u8::MAX {
                for seed in 0..32 {
                    trace(
                        &Start::Opcode(prefix, opcode),
                        (group as u64) << 16 | u64::from(opcode) << 8 | seed,
                        &mut digest,
                        in_place,
                    );
                }
            }
            println!("prefix {prefix:02x?}: {:016x}", digest.0);
            total.add(&digest.0.to_le_bytes());
        }
        let mut digest = Digest(0xcbf2_9ce4_8422_2325);
        for seed in 0..128 {
            for mode in [
                InterruptMode::Mode0,
                InterruptMode::Mode1,
                InterruptMode::Mode2,
            ] {
                trace(&Start::Irq(mode), seed, &mut digest, in_place);
            }
            trace(&Start::Nmi, seed, &mut digest, in_place);
            trace(&Start::Halted, seed, &mut digest, in_place);
        }
        println!("interrupts: {:016x}", digest.0);
        total.add(&digest.0.to_le_bytes());
        total.0
    }

    #[test]
    fn a_deferred_fetch_can_be_completed_only_once() {
        let mut cpu = Z80::default();
        cpu.registers.pc = 0xffff;
        cpu.registers.r = 0xff;
        let fetch = cpu.request_fetch().unwrap();
        assert_eq!(fetch.cycle(), BusCycle::OpcodeFetch(0xffff));
        let delayed = cpu.defer_fetch(fetch, 2).unwrap();
        assert_eq!(delayed.completes_at(), 6);
        assert_eq!(cpu.registers.pc, 0xffff);
        assert_eq!(cpu.request_fetch(), Ok(delayed));
        assert_eq!(
            cpu.complete_fetch(fetch, BusResponse::Read(0)),
            Err(BusError::StaleRequest)
        );
        assert_eq!(
            cpu.complete_fetch(delayed, BusResponse::Read(0)),
            Ok(Fetch::Opcode(0))
        );
        assert_eq!(cpu.registers.pc, 0);
        assert_eq!(cpu.registers.r, 0x80);
        assert_eq!(cpu.t_states(), 6);
        assert_eq!(
            cpu.complete_fetch(delayed, BusResponse::Read(0)),
            Err(BusError::StaleRequest)
        );
    }

    #[test]
    fn irq_asserted_during_m1_is_observed_at_the_next_boundary() {
        let mut cpu = Z80 {
            iff1: true,
            iff2: true,
            ..Z80::default()
        };
        let fetch = cpu.request_fetch().unwrap();
        cpu.set_irq_line(true);
        assert_eq!(cpu.request_fetch(), Ok(fetch));
        cpu.complete_fetch(fetch, BusResponse::Read(0)).unwrap();
        let ack = cpu.request_fetch().unwrap();
        assert_eq!(ack.cycle(), BusCycle::InterruptAcknowledge);
        assert_eq!(ack.started_at(), 4);
        assert_eq!(ack.completes_at(), 11);
        assert_eq!(
            cpu.complete_fetch(ack, BusResponse::Read(0x20)),
            Ok(Fetch::InterruptVector(0x20))
        );
        assert_eq!(cpu.registers.pc, 1);
        assert!(!cpu.iff1 && !cpu.iff2);
    }
}
