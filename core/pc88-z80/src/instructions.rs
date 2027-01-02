use crate::bus::{BusCycle, BusRequest, BusResponse, CycleSink, LoopPoint};
use crate::{Decode, InterruptMode, Phase, Registers, Z80};

const C: u8 = 1;
const N: u8 = 2;
const PV: u8 = 4;
const X: u8 = 8;
const H: u8 = 0x10;
const Y: u8 = 0x20;
const Z: u8 = 0x40;
const S: u8 = 0x80;
const XY: u8 = X | Y;

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
pub(crate) enum Index {
    Ix,
    Iy,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
pub(crate) enum Instruction {
    Base(u8, Option<Index>),
    Cb(u8),
    Ed(u8),
    IndexedCb(Index),
    Interrupt(u16, Option<u16>),
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
pub(crate) struct Access {
    pub cycle: BusCycle,
    pub duration: u8,
}

impl Access {
    pub const fn new(cycle: BusCycle, duration: u8) -> Self {
        Self { cycle, duration }
    }
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct State {
    reg: Registers,
    iff1: bool,
    iff2: bool,
    mode: InterruptMode,
    halted: bool,
    inhibit_irq: bool,
    wz: u16,
    q: u8,
    flags_written: bool,
}

impl State {
    pub fn without_refresh(mut self) -> Self {
        self.reg.r = 0;
        self
    }

    pub fn from_cpu(cpu: &Z80) -> Self {
        Self {
            reg: cpu.registers,
            iff1: cpu.iff1,
            iff2: cpu.iff2,
            mode: cpu.interrupt_mode,
            halted: cpu.halted,
            inhibit_irq: cpu.inhibit_irq,
            wz: cpu.wz,
            q: cpu.q,
            flags_written: false,
        }
    }

    pub fn commit(mut self, cpu: &mut Z80) {
        self.end_instruction();
        self.store(cpu);
    }

    /// Settles Q, which SCF and CCF read, for the instruction that follows.
    fn end_instruction(&mut self) {
        self.q = if self.flags_written { self.f() } else { 0 };
        self.flags_written = false;
    }

    fn store(self, cpu: &mut Z80) {
        cpu.registers = self.reg;
        cpu.iff1 = self.iff1;
        cpu.iff2 = self.iff2;
        cpu.interrupt_mode = self.mode;
        cpu.halted = self.halted;
        cpu.inhibit_irq = self.inhibit_irq;
        cpu.wz = self.wz;
        cpu.q = self.q;
    }

    fn a(self) -> u8 {
        (self.reg.af >> 8) as u8
    }

    fn f(self) -> u8 {
        self.reg.af as u8
    }

    fn set_a(&mut self, value: u8) {
        self.reg.af = u16::from_be_bytes([value, self.f()]);
    }

    fn set_f(&mut self, value: u8) {
        self.reg.af = u16::from_be_bytes([self.a(), value]);
        self.flags_written = true;
    }

    fn alu(&mut self, operation: u8, value: u8) {
        let a = self.a();
        let old_flags = self.f();
        let (result, flags) = match operation {
            0..=3 | 7 => {
                let subtract = matches!(operation, 2 | 3 | 7);
                let carry = if operation & 1 != 0 && operation < 4 {
                    old_flags & C
                } else {
                    0
                };
                arithmetic8(a, value, carry, subtract)
            }
            4 => (a & value, szp(a & value) | H),
            5 => (a ^ value, szp(a ^ value)),
            _ => (a | value, szp(a | value)),
        };
        if operation == 7 {
            self.set_f((flags & !XY) | (value & XY));
        } else {
            self.set_a(result);
            self.set_f(flags);
        }
    }

    fn in_a(&mut self, port: u16, value: u8) {
        self.set_a(value);
        self.wz = port.wrapping_add(1);
    }

    fn in_c(&mut self, register: u8, value: u8) {
        self.wz = self.reg.bc.wrapping_add(1);
        if register != 6 {
            self.set_reg8(register, None, value);
        }
        self.set_f((self.f() & C) | szp(value));
    }

    /// A simple IN has no cycles after the port read. Resume at its final
    /// register update instead of replaying the operand fetch.
    pub fn finish_input(&mut self, instruction: Instruction, port: u16, value: u8) -> bool {
        match instruction {
            Instruction::Base(0xdb, _) => {
                self.reg.pc = self.reg.pc.wrapping_add(1);
                self.in_a(port, value);
            }
            Instruction::Ed(code) if code & 0xc7 == 0x40 => self.in_c((code >> 3) & 7, value),
            _ => return false,
        }
        true
    }

    fn test_bit(&mut self, operation: u8, value: u8, xy: u8) {
        let is_set = value & (1 << operation) != 0;
        self.set_f(
            (self.f() & C)
                | H
                | (xy & XY)
                | flag(!is_set, Z | PV)
                | flag(is_set && operation == 7, S),
        );
    }

    fn inc_dec(&mut self, value: u8, decrement: bool) -> u8 {
        let (result, flags) = arithmetic8(value, 1, 0, decrement);
        self.set_f((flags & !C) | (self.f() & C));
        result
    }

    fn rotate_a(&mut self, operation: u8) {
        let f = self.f();
        let (result, carry) = rotate(operation, self.a(), f & C);
        self.set_a(result);
        self.set_f(f & (S | Z | PV) | (result & XY) | carry);
    }

    fn step_pair(&mut self, pair: u8, index: Option<Index>, decrement: bool) {
        let value = self.pair(pair, index);
        self.set_pair(
            pair,
            index,
            if decrement {
                value.wrapping_sub(1)
            } else {
                value.wrapping_add(1)
            },
        );
    }

    fn condition(self, code: u8) -> bool {
        let flag = [Z, C, PV, S][usize::from(code >> 1)];
        (self.f() & flag != 0) == (code & 1 != 0)
    }

    fn pair(self, code: u8, index: Option<Index>) -> u16 {
        match code {
            0 => self.reg.bc,
            1 => self.reg.de,
            2 => match index {
                None => self.reg.hl,
                Some(Index::Ix) => self.reg.ix,
                Some(Index::Iy) => self.reg.iy,
            },
            _ => self.reg.sp,
        }
    }

    fn set_pair(&mut self, code: u8, index: Option<Index>, value: u16) {
        match code {
            0 => self.reg.bc = value,
            1 => self.reg.de = value,
            2 => match index {
                None => self.reg.hl = value,
                Some(Index::Ix) => self.reg.ix = value,
                Some(Index::Iy) => self.reg.iy = value,
            },
            _ => self.reg.sp = value,
        }
    }

    fn reg8(self, code: u8, index: Option<Index>) -> u8 {
        if code == 7 {
            self.a()
        } else {
            self.pair(code >> 1, index).to_be_bytes()[usize::from(code & 1)]
        }
    }

    fn set_reg8(&mut self, code: u8, index: Option<Index>, value: u8) {
        if code == 7 {
            self.set_a(value);
        } else {
            let pair = code >> 1;
            let mut bytes = self.pair(pair, index).to_be_bytes();
            bytes[usize::from(code & 1)] = value;
            self.set_pair(pair, index, u16::from_be_bytes(bytes));
        }
    }
}

type Pending<T = ()> = Result<T, Access>;

impl Z80 {
    /// Run register operations and short branches from side-effect-free,
    /// memory without WAIT. The caller holds interrupt lines stable through
    /// `limit` and observes every bus completion via `step`. If a port
    /// request is prepared, return the instruction's starting T-state.
    pub fn run_registers(
        &mut self,
        limit: u64,
        read: impl Fn(u16) -> u8,
        step: impl FnMut(u64),
    ) -> Option<u64> {
        self.run_registers_with::<false>(limit, read, step, &mut PolledPort::default())
    }

    /// Like `run_registers`, but `IN A,(n)` can read `poll` without stopping.
    /// A loop that only waits for it, or counts down meanwhile, is skipped
    /// without its `step`s.
    pub fn run_registers_polling(
        &mut self,
        limit: u64,
        read: impl Fn(u16) -> u8,
        step: impl FnMut(u64),
        poll: &mut PolledPort,
    ) -> Option<u64> {
        self.run_registers_with::<true>(limit, read, step, poll)
    }

    fn run_registers_with<const POLLS: bool>(
        &mut self,
        limit: u64,
        read: impl Fn(u16) -> u8,
        mut step: impl FnMut(u64),
        poll: &mut PolledPort,
    ) -> Option<u64> {
        if !self.at_instruction_boundary() || self.halted || self.nmi_pending || self.irq_asserted {
            return None;
        }
        let mut state = State::from_cpu(self);
        let mut t = self.t_states;
        let mut waiting = WaitingLoop::<POLLS>::default();
        // A taken JR is the longest supported instruction. Near a deadline
        // the ordinary cycle path can suspend partway through it.
        while limit.saturating_sub(t) >= 12 {
            let pc = state.reg.pc;
            let op = read(pc);
            let y = (op >> 3) & 7;
            let z = op & 7;
            let mut next = pc.wrapping_add(1);
            let mut refresh = 1;
            let mut cycles = 4;
            let flags = match op {
                0xdb if POLLS
                    && let low = read(next)
                    && low == poll.port
                    && t + 11 < poll.until =>
                {
                    state.in_a(u16::from_be_bytes([state.a(), low]), poll.value);
                    poll.reads = poll.reads.wrapping_add(1);
                    waiting.uses(A);
                    next = next.wrapping_add(1);
                    step(t + 4);
                    step(t + 7);
                    cycles = 11;
                    false
                }
                0xdb => {
                    if t != self.t_states {
                        state.commit(self);
                    }
                    let low = read(next);
                    let port = u16::from_be_bytes([state.a(), low]);
                    step(t + 4);
                    step(t + 7);
                    self.registers.pc = next;
                    self.inhibit_irq = false;
                    self.refresh();
                    self.t_states = t + 7;
                    self.responses.push(BusResponse::Read(low));
                    self.next_access = Some(Access::new(BusCycle::IoRead(port), 4));
                    self.phase = Phase::Execute(Instruction::Base(op, None), State::from_cpu(self));
                    return Some(t);
                }
                0x00 => false,
                0x04..=0x3d if (z == 4 || z == 5) && y != 6 => {
                    let value = state.inc_dec(state.reg8(y, None), z == 5);
                    state.set_reg8(y, None, value);
                    if z == 5 {
                        waiting.decrements(y);
                    } else {
                        waiting.uses(y);
                    }
                    true
                }
                0x07 | 0x0f | 0x17 | 0x1f => {
                    state.rotate_a(y);
                    waiting.uses(A);
                    true
                }
                0xc6..=0xfe if z == 6 => {
                    state.alu(y, read(next));
                    waiting.uses(A);
                    next = next.wrapping_add(1);
                    step(t + 4);
                    cycles = 7;
                    true
                }
                0x40..=0x7f if y != 6 && z != 6 => {
                    waiting.uses(y);
                    waiting.uses(z);
                    state.set_reg8(y, None, state.reg8(z, None));
                    false
                }
                0x80..=0xbf if z != 6 => {
                    waiting.uses(A);
                    waiting.uses(z);
                    state.alu(y, state.reg8(z, None));
                    true
                }
                0x03..=0x3b if z == 3 => {
                    state.step_pair(y >> 1, None, y & 1 != 0);
                    waiting.uses(y);
                    waiting.uses(y ^ 1);
                    step(t + 4);
                    cycles = 6;
                    false
                }
                0xcb => {
                    let code = read(next);
                    if code >> 6 != 1 || code & 7 == 6 {
                        break;
                    }
                    let value = state.reg8(code & 7, None);
                    waiting.uses(code & 7);
                    state.test_bit((code >> 3) & 7, value, value);
                    next = next.wrapping_add(1);
                    refresh = 2;
                    step(t + 4);
                    cycles = 8;
                    true
                }
                0x18 | 0x20 | 0x28 | 0x30 | 0x38 => {
                    let offset = read(next) as i8;
                    next = next.wrapping_add(1);
                    step(t + 4);
                    cycles = 7;
                    if op == 0x18 || state.condition(y - 4) {
                        step(t + 7);
                        cycles = 12;
                        next = next.wrapping_add_signed(i16::from(offset));
                        state.wz = next;
                    }
                    false
                }
                // `WaitingLoop` does not foresee the other flags JP can test.
                0xc3 | 0xc2 | 0xca | 0xd2 | 0xda => {
                    let target = u16::from_le_bytes([read(next), read(next.wrapping_add(1))]);
                    next = next.wrapping_add(2);
                    step(t + 4);
                    step(t + 7);
                    cycles = 10;
                    if op == 0xc3 || state.condition(y) {
                        next = target;
                    }
                    state.wz = target;
                    false
                }
                _ => break,
            };
            state.flags_written = flags;
            state.inhibit_irq = false;
            state.reg.pc = next;
            state.reg.r = (state.reg.r & 0x80) | (state.reg.r.wrapping_add(refresh) & 0x7f);
            t += cycles;
            step(t);
            if POLLS && flags {
                waiting.counter_set_flags = op & 0xc7 == 0x05;
            }
            if POLLS && next <= pc {
                waiting.skip(&mut state, &mut t, limit, poll);
            }
        }
        if t != self.t_states {
            state.commit(self);
            self.t_states = t;
        }
        None
    }
}

/// A port that `Z80::run_registers` can read.
#[derive(Clone, Copy, Debug, Default)]
pub struct PolledPort {
    pub port: u8,
    pub value: u8,
    /// The first T-state at which its value may have changed.
    pub until: u64,
    /// Reads made, including those of skipped passes.
    pub reads: u32,
}

/// Register code of A.
const A: u8 = 7;

/// Recognizes a loop that `Z80::run_registers` can skip: each pass leaves the
/// same state, except for one register that it only decrements. Without
/// `POLLS` it costs nothing.
#[derive(Default)]
struct WaitingLoop<const POLLS: bool> {
    previous: Option<Pass>,
    /// Registers used since then other than by DEC, one bit per code.
    used: u8,
    /// The latest register that DEC changed.
    counter: Option<u8>,
    /// Whether the flags, except carry, come from the latest DEC.
    counter_set_flags: bool,
}

/// Where a pass ended, after a backward jump.
#[derive(Clone, Copy)]
struct Pass {
    /// Without R, which changes on every pass.
    state: State,
    refresh: u8,
    t_states: u64,
    reads: u32,
}

impl<const POLLS: bool> WaitingLoop<POLLS> {
    fn uses(&mut self, register: u8) {
        if POLLS {
            self.used |= 1 << register;
        }
    }

    fn decrements(&mut self, register: u8) {
        if POLLS {
            self.counter = Some(register);
        }
    }

    /// Called after a backward jump. Skips the passes that end by `limit` and
    /// before the counter reaches zero. The jumps test only Z and C: DEC keeps
    /// C, and leaves Z clear until then.
    fn skip(&mut self, state: &mut State, t: &mut u64, limit: u64, poll: &mut PolledPort) {
        let now = Pass {
            state: state.without_refresh(),
            refresh: state.reg.r,
            t_states: *t,
            reads: poll.reads,
        };
        let used = std::mem::take(&mut self.used);
        let counter = self.counter.take();
        let Some(before) = self.previous.replace(now) else {
            return;
        };
        let limit = limit.min(poll.until.saturating_sub(1));
        let mut passes = limit.saturating_sub(*t) / (*t - before.t_states);
        if before.state != now.state {
            let Some(register) = counter.filter(|r| self.counter_set_flags && used & (1 << r) == 0)
            else {
                return;
            };
            let left = state.reg8(register, None);
            let mut expected = before.state;
            expected.set_reg8(register, None, left);
            expected.set_f((before.state.f() & (Z | C)) | (state.f() & !(Z | C)));
            expected.flags_written = state.flags_written;
            if expected != now.state || before.state.reg8(register, None) != left.wrapping_add(1) {
                return;
            }
            passes = passes.min(u64::from(left.saturating_sub(1)));
            if passes == 0 {
                return;
            }
            // Repeat the last DEC for its flags.
            let value = state.inc_dec(left - passes as u8 + 1, true);
            state.set_reg8(register, None, value);
            state.flags_written = now.state.flags_written;
        }
        let refresh = now.refresh.wrapping_sub(before.refresh);
        let refresh = now.refresh.wrapping_add(refresh.wrapping_mul(passes as u8));
        state.reg.r = (now.refresh & 0x80) | (refresh & 0x7f);
        *t += passes * (now.t_states - before.t_states);
        let reads = now.reads.wrapping_sub(before.reads);
        poll.reads = poll.reads.wrapping_add(reads.wrapping_mul(passes as u32));
        // The next pass is compared with this one.
        self.previous = None;
    }
}

/// Where an instruction began.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InstructionStart {
    pub t_states: u64,
    pub pc: u16,
}

impl Z80 {
    /// Executes whole instructions while the sink performs their cycles. The
    /// registers stay in one working state instead of moving to and from the
    /// CPU for each instruction. The caller holds the interrupt lines stable.
    ///
    /// Stops where the interrupt lines must be sampled again: at an interrupt,
    /// or once the CPU halts. Also stops at a cycle the sink declines, which is
    /// left to `request_cycle`; if that is inside an instruction, returns where
    /// the instruction began.
    pub fn run_instructions<S: CycleSink>(&mut self, sink: &mut S) -> Option<InstructionStart> {
        if !self.at_instruction_boundary() || self.halted || self.nmi_pending {
            return None;
        }
        let mut state = State::from_cpu(self);
        while !state.halted && !(self.irq_asserted && state.iff1 && !state.inhibit_irq) {
            let start = InstructionStart {
                t_states: self.t_states,
                pc: state.reg.pc,
            };
            let mut decode = Decode::Opcode(None);
            let instruction = loop {
                let Some(byte) = self.fetch_with(state.reg.pc, sink) else {
                    state.store(self);
                    if self.t_states == start.t_states {
                        return None;
                    }
                    self.phase = Phase::Decode(decode);
                    return Some(start);
                };
                state.inhibit_irq = false;
                state.reg.pc = state.reg.pc.wrapping_add(1);
                state.reg.r = (state.reg.r & 0x80) | (state.reg.r.wrapping_add(1) & 0x7f);
                match (decode, byte) {
                    (Decode::Cb, _) => break Instruction::Cb(byte),
                    (Decode::Ed, _) => break Instruction::Ed(byte),
                    (_, 0xdd | 0xfd) => {
                        state.q = 0;
                        let index = if byte == 0xdd { Index::Ix } else { Index::Iy };
                        decode = Decode::Opcode(Some(index));
                    }
                    (_, 0xed) => decode = Decode::Ed,
                    (Decode::Opcode(Some(index)), 0xcb) => break Instruction::IndexedCb(index),
                    (_, 0xcb) => decode = Decode::Cb,
                    (Decode::Opcode(index), _) => break Instruction::Base(byte, index),
                    _ => unreachable!("only opcodes and prefixes are decoded here"),
                }
            };
            let decoded = state;
            let result = instruction.run(&mut state, &mut self.responses, sink, &mut self.t_states);
            if let Err(access) = result {
                decoded.store(self);
                self.phase = Phase::Execute(instruction, decoded);
                self.next_access = Some(access);
                return Some(start);
            }
            self.responses.clear();
            state.end_instruction();
            // A block instruction that repeats itself changes its counter. An
            // interrupt that IFF1 or a RETN could let in ends the repetition.
            if state.reg.pc <= start.pc
                && !matches!(instruction, Instruction::Ed(_))
                && !(self.irq_asserted && (state.iff1 || state.iff2))
            {
                let point = LoopPoint {
                    state: state.without_refresh(),
                    refresh: state.reg.r,
                    t_states: self.t_states,
                };
                if let Some(skip) = sink.at_loop(point) {
                    skip.apply(&mut state.reg, &mut self.t_states);
                }
            }
        }
        state.store(self);
        None
    }

    fn fetch_with<S: CycleSink>(&mut self, pc: u16, sink: &mut S) -> Option<u8> {
        let request = BusRequest {
            cycle: BusCycle::OpcodeFetch(pc),
            started_at: self.t_states,
            completes_at: self.t_states.checked_add(4)?,
        };
        let (response, end) = sink.perform(request)?;
        self.t_states = end;
        match response {
            BusResponse::Read(byte) => Some(byte),
            BusResponse::Written => unreachable!("a fetch reads a byte"),
        }
    }
}

struct Execute<'a, S> {
    state: &'a mut State,
    /// Responses recorded so far. Cycles the sink performs are appended, so
    /// the resumable path can replay them if the sink declines a later one.
    responses: &'a mut Vec<BusResponse>,
    replayed: usize,
    sink: &'a mut S,
    t_states: &'a mut u64,
}

impl Instruction {
    /// Replays the recorded responses, then lets `sink` perform the cycles
    /// after them until it declines one or the instruction ends. Declining
    /// leaves `state` partly updated.
    #[inline(always)]
    pub fn run<S: CycleSink>(
        self,
        state: &mut State,
        responses: &mut Vec<BusResponse>,
        sink: &mut S,
        t_states: &mut u64,
    ) -> Pending {
        // Only local state is replayed; the machine commits each bus access once.
        Execute {
            state,
            responses,
            replayed: 0,
            sink,
            t_states,
        }
        .instruction(self)
    }
}

impl<S: CycleSink> Execute<'_, S> {
    fn instruction(&mut self, instruction: Instruction) -> Pending {
        match instruction {
            Instruction::Base(code, index) => self.base(code, index)?,
            Instruction::Cb(code) => self.cb(code, None)?,
            Instruction::Ed(code) => self.ed(code)?,
            Instruction::IndexedCb(index) => {
                let address = self.address(Some(index))?;
                let code = self.byte()?;
                self.idle(2)?;
                self.cb(code, Some(address))?;
            }
            Instruction::Interrupt(target, table) => {
                self.push(self.state.reg.pc)?;
                self.state.reg.pc = if let Some(table) = table {
                    self.read_word(table)?
                } else {
                    target
                };
                self.state.wz = self.state.reg.pc;
            }
        }
        Ok(())
    }

    /// The next recorded response, or the sink's result for a new cycle.
    fn access(&mut self, cycle: BusCycle, duration: u8) -> Pending<BusResponse> {
        if let Some(&response) = self.responses.get(self.replayed) {
            self.replayed += 1;
            return Ok(response);
        }
        let access = Access::new(cycle, duration);
        let request = BusRequest {
            cycle,
            started_at: *self.t_states,
            completes_at: self
                .t_states
                .checked_add(u64::from(duration))
                .ok_or(access)?,
        };
        let (response, completes_at) = self.sink.perform(request).ok_or(access)?;
        self.responses.push(response);
        self.replayed += 1;
        *self.t_states = completes_at;
        Ok(response)
    }

    fn read_access(&mut self, cycle: BusCycle, duration: u8) -> Pending<u8> {
        match self.access(cycle, duration)? {
            BusResponse::Read(value) => Ok(value),
            BusResponse::Written => unreachable!("cycle response was validated"),
        }
    }

    fn write_access(&mut self, cycle: BusCycle, duration: u8) -> Pending {
        self.access(cycle, duration).map(|_| ())
    }

    fn idle(&mut self, duration: u8) -> Pending {
        self.write_access(BusCycle::Internal, duration)
    }

    fn read(&mut self, address: u16) -> Pending<u8> {
        self.read_access(BusCycle::MemoryRead(address), 3)
    }

    fn write(&mut self, address: u16, value: u8) -> Pending {
        self.write_access(BusCycle::MemoryWrite { address, value }, 3)
    }

    fn input(&mut self, port: u16) -> Pending<u8> {
        self.read_access(BusCycle::IoRead(port), 4)
    }

    fn output(&mut self, port: u16, value: u8) -> Pending {
        self.write_access(BusCycle::IoWrite { port, value }, 4)
    }

    fn byte(&mut self) -> Pending<u8> {
        let address = self.state.reg.pc;
        self.state.reg.pc = address.wrapping_add(1);
        self.read(address)
    }

    fn word(&mut self) -> Pending<u16> {
        let pc = self.state.reg.pc;
        let word = self.read_word(pc)?;
        self.state.reg.pc = pc.wrapping_add(2);
        Ok(word)
    }

    fn read_word(&mut self, address: u16) -> Pending<u16> {
        if self.replayed == self.responses.len()
            && let Some((word, end)) = self.sink.read_word(address, *self.t_states)
        {
            // A later cycle may suspend this instruction. Replay both reads
            // individually even when they completed together.
            self.responses
                .extend(word.to_le_bytes().map(BusResponse::Read));
            self.replayed += 2;
            *self.t_states = end;
            return Ok(word);
        }
        Ok(u16::from_le_bytes([
            self.read(address)?,
            self.read(address.wrapping_add(1))?,
        ]))
    }

    fn write_word(&mut self, address: u16, value: u16) -> Pending {
        let [low, high] = value.to_le_bytes();
        self.write(address, low)?;
        self.write(address.wrapping_add(1), high)
    }

    fn finish_push(&mut self, word: u16) -> Pending {
        let sp = self.state.reg.sp;
        if self.replayed == self.responses.len()
            && let Some(end) = self.sink.push_word(sp, word, *self.t_states)
        {
            // No cycle follows these writes, so they cannot be replayed.
            self.state.reg.sp = sp.wrapping_sub(2);
            *self.t_states = end;
            return Ok(());
        }
        self.idle(1)?;
        self.push(word)
    }

    fn push(&mut self, word: u16) -> Pending {
        let [high, low] = word.to_be_bytes();
        self.state.reg.sp = self.state.reg.sp.wrapping_sub(1);
        self.write(self.state.reg.sp, high)?;
        self.state.reg.sp = self.state.reg.sp.wrapping_sub(1);
        self.write(self.state.reg.sp, low)
    }

    fn pop(&mut self) -> Pending<u16> {
        let value = self.read_word(self.state.reg.sp)?;
        self.state.reg.sp = self.state.reg.sp.wrapping_add(2);
        Ok(value)
    }

    fn address(&mut self, index: Option<Index>) -> Pending<u16> {
        let base = self.state.pair(2, index);
        if index.is_some() {
            let address = base.wrapping_add_signed(i16::from(self.byte()? as i8));
            self.state.wz = address;
            Ok(address)
        } else {
            Ok(base)
        }
    }

    fn memory_operand(&mut self, index: Option<Index>) -> Pending<u16> {
        let address = self.address(index)?;
        if index.is_some() {
            self.idle(5)?;
        }
        Ok(address)
    }

    fn jump(&mut self, target: u16) {
        self.state.reg.pc = target;
        self.state.wz = target;
    }

    fn relative(&mut self, taken: bool) -> Pending {
        let offset = self.byte()? as i8;
        if taken {
            self.idle(5)?;
            self.jump(self.state.reg.pc.wrapping_add_signed(i16::from(offset)));
        }
        Ok(())
    }

    fn base(&mut self, code: u8, index: Option<Index>) -> Pending {
        let y = (code >> 3) & 7;
        let z = code & 7;
        match code >> 6 {
            0 => self.misc(y, z, index),
            1 if code == 0x76 => {
                self.state.halted = true;
                Ok(())
            }
            1 => {
                if y == 6 {
                    let address = self.memory_operand(index)?;
                    self.write(address, self.state.reg8(z, None))?;
                } else if z == 6 {
                    let address = self.memory_operand(index)?;
                    let value = self.read(address)?;
                    self.state.set_reg8(y, None, value);
                } else {
                    self.state.set_reg8(y, index, self.state.reg8(z, index));
                }
                Ok(())
            }
            2 => {
                let value = if z == 6 {
                    let address = self.memory_operand(index)?;
                    self.read(address)?
                } else {
                    self.state.reg8(z, index)
                };
                self.state.alu(y, value);
                Ok(())
            }
            _ => self.control(y, z, index),
        }
    }

    fn misc(&mut self, y: u8, z: u8, index: Option<Index>) -> Pending {
        let pair = y >> 1;
        match z {
            0 => match y {
                0 => {}
                1 => std::mem::swap(&mut self.state.reg.af, &mut self.state.reg.af_alt),
                2 => {
                    self.idle(1)?;
                    let b = self.state.reg8(0, None).wrapping_sub(1);
                    self.state.set_reg8(0, None, b);
                    self.relative(b != 0)?;
                }
                3 => self.relative(true)?,
                _ => self.relative(self.state.condition(y - 4))?,
            },
            1 if y & 1 == 0 => {
                let value = self.word()?;
                self.state.set_pair(pair, index, value);
            }
            1 => {
                self.idle(7)?;
                let lhs = self.state.pair(2, index);
                let rhs = self.state.pair(pair, index);
                let (value, carry) = lhs.overflowing_add(rhs);
                self.state.wz = lhs.wrapping_add(1);
                self.state.set_pair(2, index, value);
                self.state.set_f(
                    (self.state.f() & (S | Z | PV))
                        | ((value >> 8) as u8 & XY)
                        | half16(lhs, rhs, value)
                        | u8::from(carry),
                );
            }
            2 => self.indirect_accumulator(y, index)?,
            3 => {
                self.idle(2)?;
                self.state.step_pair(pair, index, y & 1 != 0);
            }
            4 | 5 => {
                if y == 6 {
                    let address = self.memory_operand(index)?;
                    let value = self.read(address)?;
                    self.idle(1)?;
                    let value = self.state.inc_dec(value, z == 5);
                    self.write(address, value)?;
                } else {
                    let value = self.state.inc_dec(self.state.reg8(y, index), z == 5);
                    self.state.set_reg8(y, index, value);
                }
            }
            6 if y == 6 => {
                let address = self.address(index)?;
                let value = self.byte()?;
                if index.is_some() {
                    self.idle(2)?;
                }
                self.write(address, value)?;
            }
            6 => {
                let value = self.byte()?;
                self.state.set_reg8(y, index, value);
            }
            _ => self.accumulator(y),
        }
        Ok(())
    }

    fn indirect_accumulator(&mut self, y: u8, index: Option<Index>) -> Pending {
        let address = if y < 4 {
            self.state.pair(y >> 1, None)
        } else {
            self.word()?
        };
        self.state.wz = address.wrapping_add(1);
        match y {
            4 => self.write_word(address, self.state.pair(2, index)),
            5 => {
                let value = self.read_word(address)?;
                self.state.set_pair(2, index, value);
                Ok(())
            }
            _ if y & 1 == 0 => {
                let a = self.state.a();
                self.state.wz = u16::from_be_bytes([a, self.state.wz as u8]);
                self.write(address, a)
            }
            _ => {
                let value = self.read(address)?;
                self.state.set_a(value);
                Ok(())
            }
        }
    }

    fn control(&mut self, y: u8, z: u8, index: Option<Index>) -> Pending {
        let pair = y >> 1;
        match z {
            0 => {
                self.idle(1)?;
                if self.state.condition(y) {
                    let target = self.pop()?;
                    self.jump(target);
                }
            }
            1 if y & 1 == 0 => {
                let value = self.pop()?;
                if pair == 3 {
                    self.state.reg.af = value;
                } else {
                    self.state.set_pair(pair, index, value);
                }
            }
            1 => match pair {
                0 => {
                    let target = self.pop()?;
                    self.jump(target);
                }
                1 => {
                    let r = &mut self.state.reg;
                    std::mem::swap(&mut r.bc, &mut r.bc_alt);
                    std::mem::swap(&mut r.de, &mut r.de_alt);
                    std::mem::swap(&mut r.hl, &mut r.hl_alt);
                }
                2 => self.state.reg.pc = self.state.pair(2, index),
                _ => {
                    self.idle(2)?;
                    self.state.reg.sp = self.state.pair(2, index);
                }
            },
            2 => {
                let target = self.word()?;
                self.state.wz = target;
                if self.state.condition(y) {
                    self.jump(target);
                }
            }
            3 => match y {
                0 => {
                    let target = self.word()?;
                    self.jump(target);
                }
                2 | 3 => {
                    let low = self.byte()?;
                    let port = u16::from_be_bytes([self.state.a(), low]);
                    if y == 2 {
                        self.output(port, self.state.a())?;
                        self.state.wz = u16::from_be_bytes([self.state.a(), low.wrapping_add(1)]);
                    } else {
                        let value = self.input(port)?;
                        self.state.in_a(port, value);
                    }
                }
                4 => {
                    let address = self.state.reg.sp;
                    let value = self.read_word(address)?;
                    let [low, high] = self.state.pair(2, index).to_le_bytes();
                    self.idle(1)?;
                    self.write(address.wrapping_add(1), high)?;
                    self.write(address, low)?;
                    self.idle(2)?;
                    self.state.set_pair(2, index, value);
                    self.state.wz = value;
                }
                5 => std::mem::swap(&mut self.state.reg.de, &mut self.state.reg.hl),
                6 | 7 => {
                    self.state.iff1 = y == 7;
                    self.state.iff2 = y == 7;
                    self.state.inhibit_irq = y == 7;
                }
                _ => unreachable!("CB prefix is decoded separately"),
            },
            4 => {
                let target = self.word()?;
                self.state.wz = target;
                if self.state.condition(y) {
                    self.finish_push(self.state.reg.pc)?;
                    self.jump(target);
                }
            }
            5 if y & 1 == 0 => {
                let value = if pair == 3 {
                    self.state.reg.af
                } else {
                    self.state.pair(pair, index)
                };
                self.finish_push(value)?;
            }
            5 => {
                let target = self.word()?;
                self.finish_push(self.state.reg.pc)?;
                self.jump(target);
            }
            6 => {
                let value = self.byte()?;
                self.state.alu(y, value);
            }
            _ => {
                self.finish_push(self.state.reg.pc)?;
                self.jump(u16::from(y * 8));
            }
        }
        Ok(())
    }

    fn accumulator(&mut self, operation: u8) {
        let a = self.state.a();
        let f = self.state.f();
        let preserved = f & (S | Z | PV);
        match operation {
            0..=3 => self.state.rotate_a(operation),
            4 => {
                let (result, half, carry) = daa(a, f);
                self.state.set_a(result);
                self.state
                    .set_f(szp(result) | flag(half, H) | (f & N) | flag(carry, C));
            }
            5 => {
                self.state.set_a(!a);
                self.state.set_f((f & !(XY)) | (!a & XY) | H | N);
            }
            6 | 7 => {
                let xy = ((f ^ self.state.q) | a) & XY;
                let cf = if operation == 6 {
                    C
                } else {
                    flag(f & C != 0, H) | ((f ^ C) & C)
                };
                self.state.set_f(preserved | xy | cf);
            }
            _ => unreachable!(),
        }
    }

    fn cb(&mut self, code: u8, indexed: Option<u16>) -> Pending {
        let group = code >> 6;
        let operation = (code >> 3) & 7;
        let register = code & 7;
        let address = indexed.or_else(|| (register == 6).then_some(self.state.reg.hl));
        let value = if let Some(address) = address {
            let value = self.read(address)?;
            self.idle(1)?;
            value
        } else {
            self.state.reg8(register, None)
        };
        if group == 1 {
            let xy = if address.is_some() {
                (self.state.wz >> 8) as u8
            } else {
                value
            };
            self.state.test_bit(operation, value, xy);
            return Ok(());
        }
        let result = match group {
            0 => {
                let (result, carry) = rotate(operation, value, self.state.f() & C);
                self.state.set_f(szp(result) | carry);
                result
            }
            2 => value & !(1 << operation),
            _ => value | (1 << operation),
        };
        if let Some(address) = address {
            self.write(address, result)?;
        }
        if register != 6 {
            self.state.set_reg8(register, None, result);
        }
        Ok(())
    }

    fn ed(&mut self, code: u8) -> Pending {
        let y = (code >> 3) & 7;
        let z = code & 7;
        let pair = y >> 1;
        if code >> 6 == 2 && y >= 4 && z <= 3 {
            return self.block(y, z);
        }
        if code == 0x08 {
            // As BubiC and Bubilator88Core (KNOWN_PITFALLS "Z80 実装の信頼性"):
            // あたしのぱぴぷぺぽ runs ED 08 as EX AF,AF' in its PIO handshake.
            // Other undefined ED opcodes stay two-byte NOPs.
            std::mem::swap(&mut self.state.reg.af, &mut self.state.reg.af_alt);
            return Ok(());
        }
        if code >> 6 != 1 {
            return Ok(());
        }
        match z {
            0 => {
                let value = self.input(self.state.reg.bc)?;
                self.state.in_c(y, value);
            }
            1 => {
                let value = if y == 6 { 0 } else { self.state.reg8(y, None) };
                self.output(self.state.reg.bc, value)?;
                self.state.wz = self.state.reg.bc.wrapping_add(1);
            }
            2 => {
                self.idle(7)?;
                let lhs = self.state.reg.hl;
                let rhs = self.state.pair(pair, None);
                let subtract = y & 1 == 0;
                let carry = u16::from(self.state.f() & C);
                let (partial, first_carry) = if subtract {
                    lhs.overflowing_sub(rhs)
                } else {
                    lhs.overflowing_add(rhs)
                };
                let (result, last_carry) = if subtract {
                    partial.overflowing_sub(carry)
                } else {
                    partial.overflowing_add(carry)
                };
                let overflow = if subtract {
                    (lhs ^ rhs) & (lhs ^ result)
                } else {
                    !(lhs ^ rhs) & (lhs ^ result)
                };
                self.state.reg.hl = result;
                self.state.wz = lhs.wrapping_add(1);
                self.state.set_f(
                    ((result >> 8) as u8 & (S | XY))
                        | flag(result == 0, Z)
                        | half16(lhs, rhs, result)
                        | flag(overflow & 0x8000 != 0, PV)
                        | flag(subtract, N)
                        | flag(first_carry || last_carry, C),
                );
            }
            3 => {
                let address = self.word()?;
                self.state.wz = address.wrapping_add(1);
                if y & 1 == 0 {
                    self.write_word(address, self.state.pair(pair, None))?;
                } else {
                    let value = self.read_word(address)?;
                    self.state.set_pair(pair, None, value);
                }
            }
            4 => {
                let (result, flags) = arithmetic8(0, self.state.a(), 0, true);
                self.state.set_a(result);
                self.state.set_f(flags);
            }
            5 => {
                let target = self.pop()?;
                self.state.iff1 = self.state.iff2;
                self.jump(target);
            }
            6 => {
                self.state.mode = match y {
                    2 | 6 => InterruptMode::Mode1,
                    3 | 7 => InterruptMode::Mode2,
                    _ => InterruptMode::Mode0,
                };
            }
            _ => self.ed_misc(y)?,
        }
        Ok(())
    }

    fn ed_misc(&mut self, y: u8) -> Pending {
        match y {
            0..=3 => {
                self.idle(1)?;
                match y {
                    0 => self.state.reg.i = self.state.a(),
                    1 => self.state.reg.r = self.state.a(),
                    _ => {
                        let value = if y == 2 {
                            self.state.reg.i
                        } else {
                            self.state.reg.r
                        };
                        self.state.set_a(value);
                        self.state
                            .set_f(szxy(value) | flag(self.state.iff2, PV) | (self.state.f() & C));
                    }
                }
            }
            4 | 5 => {
                let address = self.state.reg.hl;
                let value = self.read(address)?;
                self.idle(4)?;
                let a = self.state.a();
                let (new_value, new_a) = if y == 4 {
                    ((a << 4) | (value >> 4), (a & 0xf0) | (value & 0x0f))
                } else {
                    ((value << 4) | (a & 0x0f), (a & 0xf0) | (value >> 4))
                };
                self.write(address, new_value)?;
                self.state.set_a(new_a);
                self.state.set_f(szp(new_a) | (self.state.f() & C));
                self.state.wz = address.wrapping_add(1);
            }
            _ => {}
        }
        Ok(())
    }

    fn block(&mut self, y: u8, z: u8) -> Pending {
        let decrement = y & 1 != 0;
        let step = if decrement { -1 } else { 1 };
        let address = self.state.reg.hl;
        let next_address = address.wrapping_add_signed(step);
        let repeating = y >= 6;
        let repeat = match z {
            0 => {
                let value = self.read(address)?;
                self.write(self.state.reg.de, value)?;
                self.idle(2)?;
                self.state.reg.hl = next_address;
                self.state.reg.de = self.state.reg.de.wrapping_add_signed(step);
                self.state.reg.bc = self.state.reg.bc.wrapping_sub(1);
                let sum = self.state.a().wrapping_add(value);
                self.state.set_f(
                    (self.state.f() & (S | Z | C))
                        | block_xy(sum)
                        | flag(self.state.reg.bc != 0, PV),
                );
                self.state.reg.bc != 0
            }
            1 => {
                let value = self.read(address)?;
                self.idle(5)?;
                let (result, flags) = arithmetic8(self.state.a(), value, 0, true);
                self.state.reg.hl = next_address;
                self.state.reg.bc = self.state.reg.bc.wrapping_sub(1);
                self.state.wz = self.state.wz.wrapping_add_signed(step);
                let adjusted = result.wrapping_sub(u8::from(flags & H != 0));
                self.state.set_f(
                    (flags & (S | Z | H | N))
                        | (self.state.f() & C)
                        | block_xy(adjusted)
                        | flag(self.state.reg.bc != 0, PV),
                );
                self.state.reg.bc != 0 && result != 0
            }
            _ => {
                self.idle(1)?;
                let b = self.state.reg8(0, None).wrapping_sub(1);
                let (value, sum) = if z == 2 {
                    let port = self.state.reg.bc;
                    let value = self.input(port)?;
                    self.write(address, value)?;
                    self.state.set_reg8(0, None, b);
                    self.state.wz = port.wrapping_add_signed(step);
                    let c = self.state.reg8(1, None).wrapping_add_signed(step as i8);
                    (value, u16::from(value) + u16::from(c))
                } else {
                    let value = self.read(address)?;
                    self.state.set_reg8(0, None, b);
                    self.output(self.state.reg.bc, value)?;
                    self.state.wz = self.state.reg.bc.wrapping_add_signed(step);
                    (value, u16::from(value) + u16::from(next_address as u8))
                };
                self.state.reg.hl = next_address;
                self.state.set_f(
                    szxy(b)
                        | flag(sum > 0xff, H | C)
                        | flag(value & 0x80 != 0, N)
                        | parity((sum as u8 & 7) ^ b),
                );
                b != 0
            }
        };
        if repeating && repeat {
            self.idle(5)?;
            self.state.reg.pc = self.state.reg.pc.wrapping_sub(2);
            self.state.wz = self.state.reg.pc.wrapping_add(1);
            let mut flags = (self.state.f() & !XY) | ((self.state.reg.pc >> 8) as u8 & XY);
            if z >= 2 {
                flags = repeat_io_flags(flags, self.state.reg8(0, None));
            }
            self.state.set_f(flags);
        }
        Ok(())
    }
}

fn repeat_io_flags(mut flags: u8, b: u8) -> u8 {
    // The repeat cycle adjusts parity and half carry before an IRQ can observe them.
    let parity_input = if flags & C == 0 {
        b
    } else if flags & N != 0 {
        flags = (flags & !H) | flag(b & 0x0f == 0, H);
        b.wrapping_sub(1)
    } else {
        flags = (flags & !H) | flag(b & 0x0f == 0x0f, H);
        b.wrapping_add(1)
    };
    flags ^ parity(parity_input & 7) ^ PV
}

fn arithmetic8(lhs: u8, rhs: u8, carry: u8, subtract: bool) -> (u8, u8) {
    let (partial, first_carry) = if subtract {
        lhs.overflowing_sub(rhs)
    } else {
        lhs.overflowing_add(rhs)
    };
    let (result, last_carry) = if subtract {
        partial.overflowing_sub(carry)
    } else {
        partial.overflowing_add(carry)
    };
    let overflow = if subtract {
        (lhs ^ rhs) & (lhs ^ result)
    } else {
        !(lhs ^ rhs) & (lhs ^ result)
    };
    let flags = szxy(result)
        | flag((lhs ^ rhs ^ result) & 0x10 != 0, H)
        | flag(overflow & 0x80 != 0, PV)
        | flag(subtract, N)
        | flag(first_carry || last_carry, C);
    (result, flags)
}

fn rotate(operation: u8, value: u8, carry: u8) -> (u8, u8) {
    match operation {
        0 => (value.rotate_left(1), value >> 7),
        1 => (value.rotate_right(1), value & 1),
        2 => ((value << 1) | carry, value >> 7),
        3 => ((value >> 1) | (carry << 7), value & 1),
        4 => (value << 1, value >> 7),
        5 => (((value as i8) >> 1) as u8, value & 1),
        6 => ((value << 1) | 1, value >> 7),
        _ => (value >> 1, value & 1),
    }
}

fn szxy(value: u8) -> u8 {
    (value & (S | XY)) | flag(value == 0, Z)
}

fn parity(value: u8) -> u8 {
    flag(value.count_ones().is_multiple_of(2), PV)
}

/// DAA as Bubilator88Core and the PC-88 reference emulators do it (KNOWN_PITFALLS
/// "Z80 DAA の減算側フラグ"). It differs from the usual "correct by the original A" form for
/// subtraction with a non-BCD A: the 0x60 step follows the A after the 0x06
/// step, and C follows the original A. Returns the result, H and C.
fn daa(a: u8, f: u8) -> (u8, bool, bool) {
    let low_over = a & 0x0f > 9;
    let low_step = low_over || f & H != 0;
    let mut adjusted = i16::from(a);
    if f & N == 0 {
        if low_step {
            adjusted += 0x06;
        }
        let carry = adjusted > 0x9f || f & C != 0;
        if carry {
            adjusted += 0x60;
        }
        (adjusted as u8, low_over, carry)
    } else {
        let carry = a > 0x99 || f & C != 0;
        let half = low_step && a & 0x0f < 6;
        if low_step {
            adjusted -= 0x06;
        }
        if adjusted > 0x9f || f & C != 0 {
            adjusted -= 0x60;
        }
        (adjusted as u8, half, carry)
    }
}

fn szp(value: u8) -> u8 {
    szxy(value) | parity(value)
}

fn block_xy(value: u8) -> u8 {
    (value & X) | ((value & 2) << 4)
}

fn half16(lhs: u16, rhs: u16, result: u16) -> u8 {
    flag((lhs ^ rhs ^ result) & 0x1000 != 0, H)
}

fn flag(condition: bool, mask: u8) -> u8 {
    if condition { mask } else { 0 }
}
