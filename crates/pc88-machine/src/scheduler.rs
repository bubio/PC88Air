//! Shared guest-time scheduler for the main and disk CPUs.

use std::fmt;

use pc88_fdc::Media;
use pc88_opna::ClockOverflow;
use pc88_z80::bus::{BusCycle, BusError, BusRequest, BusResponse, CycleSink, LoopPoint, LoopSkip};
use pc88_z80::{PolledPort, Z80};

use crate::bus::{Bus, is_status_port, moves_input_change};
use crate::{GuestTick, Machine, PcmSample};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cpu {
    Main,
    Sub,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunError {
    MissingSubCpu,
    Clock,
    Bus(BusError),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSubCpu => f.write_str("the disk compatibility route has no sub CPU"),
            Self::Clock => f.write_str("unrepresentable or reversed guest time"),
            Self::Bus(error) => write!(f, "bus cycle failed: {error:?}"),
        }
    }
}

impl std::error::Error for RunError {}

impl From<BusError> for RunError {
    fn from(error: BusError) -> Self {
        Self::Bus(error)
    }
}

impl From<ClockOverflow> for RunError {
    fn from(_: ClockOverflow) -> Self {
        Self::Clock
    }
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default)]
struct Slot {
    pending: Option<BusRequest>,
    wait_sampled: bool,
    instruction_started_at: u64,
    /// PC of the instruction in progress, for watch hits.
    instruction_pc: u16,
}

impl Slot {
    fn request(
        &mut self,
        cpu: &mut Z80,
        irq: bool,
        try_fetch: impl FnOnce(&mut Z80) -> bool,
    ) -> Result<(), RunError> {
        if self.pending.is_none() {
            if cpu.at_instruction_boundary() {
                self.instruction_started_at = cpu.t_states();
                self.instruction_pc = cpu.registers.pc;
            }
            cpu.set_irq_line(irq);
            if try_fetch(cpu) {
                return Ok(());
            }
            self.pending = Some(cpu.request_cycle()?);
            self.wait_sampled = false;
        }
        Ok(())
    }

    fn due_at(self, origin: GuestTick, ratio: u64) -> Result<GuestTick, RunError> {
        let Some(request) = self.pending else {
            return Ok(GuestTick::new(u64::MAX));
        };
        let tick = request
            .completes_at()
            .checked_mul(ratio)
            .ok_or(RunError::Clock)?;
        origin.checked_advance(tick).ok_or(RunError::Clock)
    }

    /// Port and interrupt-acknowledge cycles observe or change device state.
    fn touches_devices(self) -> bool {
        self.pending.is_some_and(|request| {
            matches!(
                request.cycle(),
                BusCycle::IoRead(_) | BusCycle::IoWrite { .. } | BusCycle::InterruptAcknowledge
            )
        })
    }

    /// Whether the main CPU's pending cycle can move `Deadlines::input_change`.
    fn moves_input_change(self) -> bool {
        matches!(
            self.pending.map(BusRequest::cycle),
            Some(BusCycle::IoRead(port) | BusCycle::IoWrite { port, .. })
                if moves_input_change(port)
        )
    }

    /// The sub CPU reads PIO port C, which has no effect on the peer.
    fn polls_pio(self) -> bool {
        matches!(self.pending.map(BusRequest::cycle), Some(BusCycle::IoRead(port)) if port as u8 == SUB_PIO_STATUS)
    }

    /// When the main CPU, if it is about to, accesses the PIO or programs the
    /// CRTC, which can end the frame earlier.
    fn disturbs_sub_at(self, origin: GuestTick, ratio: u64) -> Result<Option<GuestTick>, RunError> {
        match self.pending.map(BusRequest::cycle) {
            Some(BusCycle::IoRead(port) | BusCycle::IoWrite { port, .. }) if port as u8 >= 0xfc => {
                self.due_at(origin, ratio).map(Some)
            }
            Some(BusCycle::IoWrite { port, .. }) if port as u8 == CRTC_PARAMETER => {
                self.due_at(origin, ratio).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// PIO reads still commit in CPU order. Only the passage of device
    /// time can be deferred: FDC status is stable until its next event.
    fn polls_status<M: Media>(self, cpu: Cpu, bus: &Bus<M>) -> bool {
        let Some(BusCycle::IoRead(port)) = self.pending.map(BusRequest::cycle) else {
            return false;
        };
        match cpu {
            Cpu::Sub => matches!(port as u8, 0xfa | 0xfc..=0xff),
            Cpu::Main => port as u8 >= 0xfc || bus.is_stable_status(port),
        }
    }

    /// Commits this CPU's memory and internal cycles that complete before
    /// the window ends, without interleaving the other CPU. Stops at a cycle
    /// that touches devices, unless `runs_port_ahead`. The CPUs share no memory
    /// and these cycles read only device state that changes at a deadline or at
    /// this CPU's own ports, so the commits match the interleaved order.
    /// `visited` records each considered completion time, where the interleaved
    /// loop would have stepped, if it tracks them. `idle` skips waiting loops.
    ///
    /// `mode.polls` lets the sub CPU also read the status of the PIO.
    #[expect(clippy::too_many_arguments, reason = "the scheduler's hot loop state")]
    #[inline]
    fn run_ahead<M: Media>(
        &mut self,
        cpu: &mut Z80,
        bus: &mut Bus<M>,
        side: Cpu,
        window: Window,
        visited: &mut Visited,
        idle: Option<&mut IdleLoop>,
        mode: Ahead,
    ) -> Result<(), RunError> {
        // The other CPU can stop at several ports before this one is due.
        // Only the interleaved loop can commit a pending device access.
        if self.touches_devices() && !self.runs_port_ahead(side, bus, mode) {
            return Ok(());
        }
        self.run_cycles_ahead(cpu, bus, side, window, visited, idle, mode)
    }

    /// The part of `run_ahead` after its usual early return.
    #[expect(clippy::too_many_arguments, reason = "the scheduler's hot loop state")]
    fn run_cycles_ahead<M: Media>(
        &mut self,
        cpu: &mut Z80,
        bus: &mut Bus<M>,
        side: Cpu,
        window: Window,
        visited: &mut Visited,
        idle: Option<&mut IdleLoop>,
        mode: Ahead,
    ) -> Result<(), RunError> {
        // Neither line changes before the horizon without a port cycle.
        let line = match side {
            Cpu::Main => bus.irq.selected().is_some(),
            Cpu::Sub => bus.fdc.irq(),
        };
        let low_read_wait = bus.stable_ram_wait().then(|| bus.ram_read_wait());
        let mut ahead = InPlace {
            plain: PlainRam::of(bus, side, visited),
            bus,
            side,
            window,
            low_read_wait,
            visited,
            idle,
            mode,
        };
        loop {
            if side == Cpu::Sub && self.pending.is_none() {
                let InPlace { bus, visited, .. } = &mut ahead;
                let limit = window.end.saturating_sub(1);
                let step = |t| {
                    if visited.track_steps {
                        visited.times.push(window.tick(t));
                    }
                };
                let until = match mode.polls {
                    Polls::None => None,
                    Polls::Before(until) => Some(until),
                    Polls::Speculative => Some(window.end),
                };
                let port_start = if let Some(until) = until {
                    let mut poll = PolledPort {
                        port: SUB_PIO_STATUS,
                        value: bus.sub_pio_status(),
                        until,
                        reads: 0,
                    };
                    let start =
                        cpu.run_registers_polling(limit, |pc| bus.read_sub(pc), step, &mut poll);
                    if poll.reads & 1 != 0 {
                        bus.set_sub_poll_boundary(!bus.sub_poll_boundary());
                    }
                    start
                } else {
                    cpu.run_registers(limit, |pc| bus.read_sub(pc), step)
                };
                if let Some(start) = port_start {
                    self.instruction_started_at = start;
                    // The IN is already decoded and its final port cycle is
                    // the first access that must be interleaved.
                    self.pending = Some(cpu.request_cycle()?);
                    self.wait_sampled = false;
                    return Ok(());
                }
            }
            let irq = |cpu: &Z80| match side {
                Cpu::Main => line,
                // The disk firmware receives the IM 0 NOP after entering HALT.
                Cpu::Sub => cpu.halted() && line,
            };
            if self.pending.is_none() {
                cpu.set_irq_line(irq(cpu));
                if let Some(start) = cpu.run_instructions(&mut ahead) {
                    self.instruction_started_at = start.t_states;
                    self.instruction_pc = start.pc;
                }
            }
            // The CPU may have halted just now.
            self.request(cpu, irq(cpu), |cpu| cpu.try_fetch_with(&mut ahead))?;
            let Some(request) = self.pending else {
                continue;
            };
            if request.completes_at() >= window.end
                || (self.touches_devices() && !self.runs_port_ahead(side, ahead.bus, mode))
                || self.dma_write(side, ahead.bus, mode.track_drives)
                || (mode.polls == Polls::Speculative
                    && matches!(request.cycle(), BusCycle::MemoryWrite { .. }))
            {
                return Ok(());
            }
            ahead.visit(request.completes_at());
            if self.defer(cpu, ahead.bus, side, window.ratio, || {
                window.tick(request.completes_at())
            })? {
                continue;
            }
            let response = ahead.commit(request, self.instruction_started_at);
            self.pending = None;
            cpu.complete_cycle_with(request, response, &mut ahead)?;
        }
    }

    /// Reads of a stable status and accesses to private ports need no
    /// synchronization, except that each can apply a pending media change.
    fn runs_port_ahead<M: Media>(self, side: Cpu, bus: &Bus<M>, mode: Ahead) -> bool {
        if side == Cpu::Sub {
            return self.polls_pio()
                && self
                    .pending
                    .is_some_and(|request| mode.polls.allow(request.completes_at()));
        }
        !mode.track_drives
            && self
                .pending
                .is_some_and(|request| main_port_runs_ahead(bus, request.cycle()))
    }

    // A main-memory write may change a byte the CRTC is about to fetch.
    // Commit the preceding DMA reads first, including a tie with the write.
    // While a disk change is pending, each transfer is also a step of its own.
    fn dma_write<M: Media>(self, side: Cpu, bus: &Bus<M>, track_drives: bool) -> bool {
        side == Cpu::Main
            && bus.text_dma_active()
            && matches!(
                self.pending.map(BusRequest::cycle),
                Some(BusCycle::MemoryWrite { address, .. })
                    if track_drives || bus.text_dma_reads(address)
            )
    }

    /// Extends a pending main-CPU bus cycle by its WAIT, then by the DMA bus
    /// hold. Returns whether it now completes later than `now`.
    #[inline]
    fn defer<M: Media>(
        &mut self,
        cpu: &mut Z80,
        bus: &Bus<M>,
        side: Cpu,
        ratio: u64,
        now: impl FnOnce() -> GuestTick,
    ) -> Result<bool, RunError> {
        let Some(request) = self.pending else {
            return Ok(false);
        };
        let cycle = request.cycle();
        if side == Cpu::Sub || cycle == BusCycle::Internal {
            return Ok(false);
        }
        if !self.wait_sampled {
            self.wait_sampled = true;
            let waits = bus.wait(cycle);
            if waits != 0 {
                self.pending = Some(cpu.defer_cycle(request, waits)?);
                return Ok(true);
            }
        }
        let held = bus.dma_hold_until.value().saturating_sub(now().value());
        if held != 0 {
            self.pending = Some(cpu.defer_cycle(request, held.div_ceil(ratio))?);
        }
        Ok(held != 0)
    }

    /// Commits the pending cycle at `now`. Returns true at the end of an
    /// instruction.
    fn commit<M: Media>(
        &mut self,
        cpu: &mut Z80,
        bus: &mut Bus<M>,
        side: Cpu,
        ratio: u64,
        now: GuestTick,
        idle: Option<&mut IdleLoop>,
    ) -> Result<bool, RunError> {
        if self.defer(cpu, bus, side, ratio, || now)? {
            return Ok(false);
        }
        let Some(request) = self.pending.take() else {
            return Ok(false);
        };
        let response = perform_watched(bus, side, request, self.instruction_started_at, idle);
        Ok(cpu.complete_cycle(request, response)?)
    }
}

/// Port C of the PIO, as the sub CPU sees it.
const SUB_PIO_STATUS: u8 = 0xfe;

const CRTC_PARAMETER: u8 = 0x50;

/// How long after a PIO access of the main CPU a transfer is taken to go on,
/// about 5 ms. It affects only the speed.
const PIO_QUIET_TICKS: u64 = 40_000;

/// How `Slot::run_ahead` treats port reads.
#[derive(Clone, Copy)]
struct Ahead {
    /// Port reads can apply a pending disk change, so they are not run ahead.
    track_drives: bool,
    polls: Polls,
}

/// Which reads of the PIO status the sub CPU may run ahead.
#[derive(Clone, Copy, PartialEq)]
enum Polls {
    None,
    /// Those that complete before this T-state, when the main CPU may next
    /// access the PIO.
    Before(u64),
    /// All, but no memory writes, so that `Speculation` can take the run back.
    Speculative,
}

impl Polls {
    fn allow(self, completes_at: u64) -> bool {
        match self {
            Self::None => false,
            Self::Before(until) => completes_at < until,
            Self::Speculative => true,
        }
    }
}

/// The sub CPU as it was before it read the PIO ahead of the main CPU. If the
/// main CPU then disturbs it before `until`, the sub CPU starts over. Unlike
/// other runs, this one passes the deadlines that the sub CPU cannot observe.
struct Speculation {
    cpu: Z80,
    slot: Slot,
    poll_boundary: bool,
    until: GuestTick,
}

impl Speculation {
    fn take_back<M: Media>(self, cpu: &mut Z80, slot: &mut Slot, bus: &mut Bus<M>) {
        *cpu = self.cpu;
        *slot = self.slot;
        bus.set_sub_poll_boundary(self.poll_boundary);
    }
}

/// The time a CPU may run ahead for, in its own T-states. Converting the
/// limits once keeps 64-bit tick arithmetic out of every bus cycle.
#[derive(Clone, Copy)]
struct Window {
    origin: GuestTick,
    ratio: u64,
    /// The first T-state at or after the horizon.
    end: u64,
    /// The first T-state after the DMA bus hold.
    bus_free: u64,
}

impl Window {
    fn new(origin: GuestTick, ratio: u64, horizon: GuestTick, hold_until: GuestTick) -> Self {
        debug_assert!(ratio.is_power_of_two());
        let mut window = Self {
            origin,
            ratio,
            end: 0,
            bus_free: 0,
        };
        window.end = window.t_state(horizon);
        window.bus_free = window.t_state(hold_until);
        window
    }

    /// The first T-state at or after `at`.
    fn t_state(self, at: GuestTick) -> u64 {
        // Dividing by the 1 or 2 guest ticks of a T-state, rounding up.
        let ticks = at.value().saturating_sub(self.origin.value());
        (ticks >> self.ratio.trailing_zeros()) + u64::from(ticks & (self.ratio - 1) != 0)
    }

    /// Callers pass T-states before `end`, so this cannot overflow.
    fn tick(self, t_state: u64) -> GuestTick {
        GuestTick::new(self.origin.value() + t_state * self.ratio)
    }
}

/// Whether a port cycle of the main CPU can precede the devices' catch-up.
fn main_port_runs_ahead<M: Media>(bus: &Bus<M>, cycle: BusCycle) -> bool {
    matches!(cycle, BusCycle::IoRead(port) if bus.is_stable_status(port))
        || bus.is_private_port(cycle)
}

/// `Bus::plain_ram` while one CPU runs ahead, empty if the cycles need more
/// than the memory access itself.
#[derive(Clone, Copy, Default)]
struct PlainRam {
    first: u16,
    length: u32,
    read_wait: u32,
    write_wait: u32,
    /// What text DMA may be about to read.
    dma_first: u16,
    dma_length: u32,
}

impl PlainRam {
    fn of<M: Media>(bus: &Bus<M>, side: Cpu, visited: &Visited) -> Self {
        if side == Cpu::Sub || visited.track_steps {
            return Self::default();
        }
        debug_assert!(!bus.watches.armed(), "a watch stops the CPUs one by one");
        let (first, length) = bus.plain_ram();
        let (dma_first, dma_length) = bus.text_dma_block();
        let wait = |cycle| bus.wait(cycle) as u32;
        Self {
            first,
            length,
            read_wait: wait(BusCycle::MemoryRead(first)),
            write_wait: wait(BusCycle::MemoryWrite {
                address: first,
                value: 0,
            }),
            dma_first,
            dma_length,
        }
    }

    fn contains(self, address: u16) -> bool {
        u32::from(address.wrapping_sub(self.first)) < self.length
    }

    fn races_dma(self, address: u16) -> bool {
        u32::from(address.wrapping_sub(self.dma_first)) < self.dma_length
    }
}

/// Performs an instruction's memory and internal cycles in place while its
/// CPU runs ahead, with the WAIT and DMA bus hold of `Slot::defer`.
struct InPlace<'a, M> {
    plain: PlainRam,
    bus: &'a mut Bus<M>,
    side: Cpu,
    window: Window,
    /// The fixed WAIT of main-CPU reads below C000h, if the mode has one.
    low_read_wait: Option<u64>,
    visited: &'a mut Visited,
    /// The main CPU's loop detector.
    idle: Option<&'a mut IdleLoop>,
    mode: Ahead,
}

impl<M: Media> InPlace<'_, M> {
    #[inline]
    fn visit(&mut self, t_state: u64) {
        if self.visited.track_steps {
            self.visited.times.push(self.window.tick(t_state));
        }
    }

    #[inline]
    fn commit(&mut self, request: BusRequest, instruction_started_at: u64) -> BusResponse {
        let response = perform_watched(
            self.bus,
            self.side,
            request,
            instruction_started_at,
            self.idle.as_deref_mut(),
        );
        self.visited.observe(request.cycle(), response);
        if matches!(request.cycle(), BusCycle::IoWrite { .. }) {
            // The write may have mapped other memory.
            self.plain = PlainRam::of(self.bus, self.side, self.visited);
        }
        response
    }

    /// The usual cases of `perform`: internal cycles, and ordinary RAM of the
    /// main CPU. It leaves every other cycle to `perform_any`.
    #[inline]
    fn perform_plain(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
        let cycle = request.cycle();
        let first = request.completes_at();
        let (address, write, wait) = match cycle {
            BusCycle::OpcodeFetch(address) | BusCycle::MemoryRead(address) => {
                (address, None, self.plain.read_wait)
            }
            BusCycle::MemoryWrite { address, value } if !self.plain.races_dma(address) => {
                (address, Some(value), self.plain.write_wait)
            }
            BusCycle::Internal if first < self.window.end && !self.visited.track_steps => {
                return Some((BusResponse::Written, first));
            }
            _ => return None,
        };
        let end = first + u64::from(wait);
        if !self.plain.contains(address)
            || first < self.window.bus_free
            || end >= self.window.end
            || self.visited.poll.is_some()
        {
            return None;
        }
        let watching = self
            .idle
            .as_deref_mut()
            .filter(|idle| idle.watched.is_some());
        if watching.is_some() && write.is_some() {
            return None;
        }
        let byte = self.bus.plain_byte(address);
        let response = if let Some(value) = write {
            *byte = value;
            BusResponse::Written
        } else {
            BusResponse::Read(*byte)
        };
        if let Some(idle) = watching {
            idle.observe(cycle, response, false);
        }
        Some((response, end))
    }

    fn perform_any(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
        let cycle = request.cycle();
        // The interleaved loop steps at the request's completion, again after
        // WAIT extends it, and again after the DMA bus hold extends it.
        let first = request.completes_at();
        if first >= self.window.end {
            return None;
        }
        if self.side == Cpu::Main
            && let BusCycle::OpcodeFetch(address) | BusCycle::MemoryRead(address) = cycle
            && address < 0xc000
            && let Some(waits) = self.low_read_wait
            && first >= self.window.bus_free
        {
            // Ordinary RAM and ROM reads in the fast modes never touch the
            // graphics ALU or its latches.
            let end = first.saturating_add(waits);
            if end >= self.window.end {
                return None;
            }
            if self.visited.track_steps {
                self.visit(first);
                if waits != 0 {
                    self.visit(end);
                }
            }
            let response = BusResponse::Read(self.bus.peek_main(address));
            self.visited.observe(cycle, response);
            if let Some(idle) = &mut self.idle {
                idle.observe(cycle, response, false);
            }
            return Some((response, end));
        }
        let mut end = first;
        match cycle {
            BusCycle::Internal => {}
            BusCycle::IoRead(port)
                if (self.side == Cpu::Sub
                    && !(port as u8 == SUB_PIO_STATUS && self.mode.polls.allow(first)))
                    || (self.side == Cpu::Main
                        && (self.mode.track_drives || !main_port_runs_ahead(self.bus, cycle))) =>
            {
                return None;
            }
            BusCycle::IoWrite { .. }
                if self.side == Cpu::Sub
                    || self.mode.track_drives
                    || !self.bus.is_private_port(cycle) =>
            {
                return None;
            }
            BusCycle::MemoryWrite { .. } if self.mode.polls == Polls::Speculative => return None,
            BusCycle::OpcodeFetch(_)
            | BusCycle::MemoryRead(_)
            | BusCycle::MemoryWrite { .. }
            | BusCycle::IoRead(_)
            | BusCycle::IoWrite { .. } => {
                if self.side == Cpu::Main {
                    let waited = first.saturating_add(self.bus.wait(cycle));
                    end = waited.max(self.window.bus_free);
                    if end >= self.window.end
                        || (self.bus.text_dma_active() && self.races_text_dma(cycle))
                    {
                        return None;
                    }
                    if waited != first && waited != end {
                        self.visit(first);
                        self.visit(waited);
                    } else if end != first {
                        self.visit(first);
                    }
                }
            }
            BusCycle::InterruptAcknowledge => return None,
        }
        self.visit(end);
        let response = self.commit(request, 0);
        Some((response, end))
    }
}

impl<M: Media> CycleSink for InPlace<'_, M> {
    #[inline]
    fn perform(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
        self.perform_plain(request)
            .or_else(|| self.perform_any(request))
    }

    fn at_loop(&mut self, mut point: LoopPoint) -> Option<LoopSkip> {
        let idle = self.idle.as_deref_mut()?;
        let previous = idle.repeated(&point)?;
        // The devices may have changed since an earlier pass read them.
        let bus = &mut *self.bus;
        let unchanged = idle.inputs().iter().all(|&(port, value)| {
            let port = u16::from(port);
            bus.is_stable_status(port) && bus.read_main_port(port) == value
        });
        let start = point.t_states();
        let period = start - previous.t_states();
        let room = u32::try_from(self.window.end - 1 - start).unwrap_or(u32::MAX);
        let count = u32::try_from(period).map_or(0, |period| room / period);
        if !unchanged || count == 0 {
            idle.watch(point);
            return None;
        }
        // The other history does not count the skipped passes.
        self.visited.poll = None;
        let skip = point.skip(&previous, count);
        idle.watch(point);
        Some(skip)
    }
}

impl<M: Media> InPlace<'_, M> {
    /// Whether text DMA could see this write too early. While a disk change
    /// is pending, each transfer is also a step of its own.
    fn races_text_dma(&self, cycle: BusCycle) -> bool {
        matches!(cycle, BusCycle::MemoryWrite { address, value }
            if self.mode.track_drives
                || (self.bus.text_dma_reads(address) && !self.bus.already_holds(address, value)))
    }
}

/// Finds loops of the main CPU that only wait: they return to the same state
/// without changing memory, after reading memory and status ports. Such a loop
/// repeats exactly until a deadline changes a port or raises an interrupt.
///
/// It lives for one run, since callers may change the machine between runs.
#[derive(Default)]
struct IdleLoop {
    /// The point later ones are compared with.
    watched: Option<LoopPoint>,
    /// Loop points seen since `watched` was set or lost.
    seen: u8,
    /// Distinct port reads since `watched`.
    inputs: [(u8, u8); Self::MAX_INPUTS],
    input_count: usize,
}

impl IdleLoop {
    const MAX_INPUTS: usize = 4;
    /// A loop may contain this many backward jumps. It is also how long a
    /// loop with effects waits before it is watched again.
    const MAX_POINTS: u8 = 8;

    fn clear(&mut self) {
        self.watched = None;
        self.seen = 0;
    }

    fn watch(&mut self, point: LoopPoint) {
        self.watched = Some(point);
        self.seen = 0;
        self.input_count = 0;
    }

    fn inputs(&self) -> &[(u8, u8)] {
        &self.inputs[..self.input_count]
    }

    /// Returns the watched point if the CPU is back in the same state.
    fn repeated(&mut self, point: &LoopPoint) -> Option<LoopPoint> {
        let repeated = self.watched.filter(|watched| watched.same_state(point));
        if repeated.is_none() {
            self.seen += 1;
            if self.seen >= Self::MAX_POINTS {
                self.watch(*point);
            }
        }
        repeated
    }

    /// `unchanged` marks a write that left memory as it was.
    #[inline]
    fn observe(&mut self, cycle: BusCycle, response: BusResponse, unchanged: bool) {
        if self.watched.is_none() {
            return;
        }
        match (cycle, response) {
            // EI, and possible LD R,A or LD A,R even without ED.
            (BusCycle::OpcodeFetch(_), BusResponse::Read(0x4f | 0x5f | 0xfb)) => self.clear(),
            // The WAIT of higher addresses depends on the display.
            (
                BusCycle::Internal
                | BusCycle::OpcodeFetch(0..=0xbfff)
                | BusCycle::MemoryRead(0..=0xbfff),
                _,
            ) => {}
            (BusCycle::MemoryWrite { address, .. }, _) if unchanged && address < 0xc000 => {}
            (BusCycle::IoRead(port), BusResponse::Read(value)) if is_status_port(port) => {
                let input = (port as u8, value);
                if self.inputs().contains(&input) {
                } else if let Some(slot) = self.inputs.get_mut(self.input_count) {
                    *slot = input;
                    self.input_count += 1;
                } else {
                    self.clear();
                }
            }
            _ => self.clear(),
        }
    }
}

/// Performs a cycle and tells the main CPU's loop detector about it.
#[inline]
fn perform_watched<M: Media>(
    bus: &mut Bus<M>,
    side: Cpu,
    request: BusRequest,
    instruction_started_at: u64,
    idle: Option<&mut IdleLoop>,
) -> BusResponse {
    let cycle = request.cycle();
    let Some(idle) = idle.filter(|idle| idle.watched.is_some()) else {
        return perform(bus, side, request, instruction_started_at);
    };
    let unchanged = matches!(cycle, BusCycle::MemoryWrite { address, value }
        if bus.already_holds(address, value));
    let response = perform(bus, side, request, instruction_started_at);
    idle.observe(cycle, response, unchanged);
    response
}

/// Commits a cycle's effect on the bus. `instruction_started_at` times the
/// sub CPU's FDC data reads within the instruction.
#[inline]
fn perform<M: Media>(
    bus: &mut Bus<M>,
    side: Cpu,
    request: BusRequest,
    instruction_started_at: u64,
) -> BusResponse {
    let cycle = request.cycle();
    match (side, cycle) {
        (_, BusCycle::Internal) => BusResponse::Written,
        (Cpu::Main, BusCycle::OpcodeFetch(address) | BusCycle::MemoryRead(address)) => {
            BusResponse::Read(bus.read_main(address))
        }
        (Cpu::Sub, BusCycle::OpcodeFetch(address) | BusCycle::MemoryRead(address)) => {
            BusResponse::Read(bus.read_sub(address))
        }
        (Cpu::Main, BusCycle::MemoryWrite { address, value }) => {
            bus.write_main(address, value);
            BusResponse::Written
        }
        (Cpu::Sub, BusCycle::MemoryWrite { address, value }) => {
            bus.write_sub(address, value);
            BusResponse::Written
        }
        (Cpu::Main, BusCycle::IoRead(port)) => BusResponse::Read(bus.read_main_port(port)),
        (Cpu::Sub, BusCycle::IoRead(port)) => BusResponse::Read(
            bus.read_sub_port(port, request.completes_at() - instruction_started_at),
        ),
        (Cpu::Main, BusCycle::IoWrite { port, value }) => {
            bus.write_main_port(port, value);
            BusResponse::Written
        }
        (Cpu::Sub, BusCycle::IoWrite { port, value }) => {
            bus.write_sub_port(port, value);
            BusResponse::Written
        }
        (Cpu::Main, BusCycle::InterruptAcknowledge) => {
            BusResponse::Read(bus.irq.acknowledge().unwrap_or(0xff))
        }
        (Cpu::Sub, BusCycle::InterruptAcknowledge) => {
            bus.fdc.acknowledge_irq();
            BusResponse::Read(0)
        }
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct Poll {
    state: pc88_z80::InputState,
    value: u8,
    tick: GuestTick,
    refresh: u8,
}

/// Completion times one CPU passed while running ahead, in ascending order.
/// They only time a pending disk change, so they are kept only until then.
#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
struct Visited {
    track_steps: bool,
    times: Vec<GuestTick>,
    head: usize,
    poll: Option<Poll>,
}

impl Visited {
    fn observe(&mut self, cycle: BusCycle, response: BusResponse) {
        if self.poll.is_some() {
            // Only ordinary RAM/ROM reads and internal cycles are repeatable.
            // Exclude EI and possible LD R,A or LD A,R even without ED.
            match (cycle, response) {
                (BusCycle::OpcodeFetch(_), BusResponse::Read(0x4f | 0x5f | 0xfb)) => (),
                (
                    BusCycle::Internal
                    | BusCycle::OpcodeFetch(0..=0xbfff)
                    | BusCycle::MemoryRead(0..=0xbfff),
                    _,
                ) => return,
                _ => (),
            }
            self.poll = None;
        }
    }

    /// Starts or stops recording. A poll loop seen without its steps cannot
    /// be replayed once they matter.
    fn track(&mut self, steps: bool) {
        if steps && !self.track_steps {
            self.poll = None;
        }
        if !steps {
            self.times.clear();
            self.head = 0;
        }
        self.track_steps = steps;
    }

    /// Consumes the times through `next` and returns the latest one before it.
    fn take_through(&mut self, next: GuestTick) -> Option<GuestTick> {
        // At a shared deadline both CPUs have usually exhausted their queues.
        if self.head < self.times.len()
            && let Some(&last) = self.times.last()
            && last < next
        {
            self.head = self.times.len();
            self.discard_consumed();
            return Some(last);
        }
        let mut earlier = None;
        while let Some(&tick) = self.times.get(self.head) {
            if tick > next {
                break;
            }
            if tick < next {
                earlier = Some(tick);
            }
            self.head += 1;
        }
        self.discard_consumed();
        earlier
    }

    fn discard_consumed(&mut self) {
        // A single keyboard read need not be followed by another poll.
        if self.times.len() > 128 {
            self.poll = None;
        }
        if self.poll.is_none() && self.head == self.times.len() {
            self.times.clear();
            self.head = 0;
        }
    }

    /// Read the port on every iteration, including PIO handshake effects.
    /// Only replay the read-only CPU work between identical IN results.
    /// The sub CPU and media callbacks still see every completion time.
    fn poll_loop<M: Media>(
        &mut self,
        cpu: &mut Z80,
        slot: &mut Slot,
        bus: &mut Bus<M>,
        now: GuestTick,
        horizon: GuestTick,
        ratio: u64,
    ) -> Result<bool, RunError> {
        let previous = self.poll.take();
        let Some(request) = slot.pending else {
            return Ok(false);
        };
        let (BusCycle::IoRead(port), Some(state)) = (request.cycle(), cpu.input_state()) else {
            self.discard_consumed();
            return Ok(false);
        };
        let value = bus.read_main_port(port);
        let refresh = cpu.registers.r;
        self.poll = Some(Poll {
            state,
            value,
            tick: now,
            refresh,
        });
        if let Some(previous) = previous
            && value == previous.value
            && state == previous.state
        {
            let duration = now.value() - previous.tick.value();
            if duration < horizon.value().saturating_sub(now.value())
                && let Some(request) =
                    cpu.repeat_input(duration / ratio, refresh.wrapping_sub(previous.refresh))
            {
                slot.pending = Some(request);
                slot.instruction_started_at += duration / ratio;
                for tick in &mut self.times {
                    *tick = GuestTick::new(tick.value() + duration);
                }
                self.head = 0;
                return Ok(true);
            }
        }
        self.times.clear();
        self.head = 0;
        slot.pending = None;
        cpu.complete_cycle(request, BusResponse::Read(value))?;
        Ok(true)
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
pub(crate) struct Scheduler {
    pub(crate) origin: GuestTick,
    main: Slot,
    sub: Slot,
    main_visited: Visited,
    sub_visited: Visited,
}

enum Stop {
    Time(GuestTick),
    Frame(u64),
    Instruction(Cpu),
}

impl<M: Media> Machine<M> {
    /// Runs both CPUs and devices through the specified guest tick.
    ///
    /// # Errors
    ///
    /// Reports invalid time or a failing bus cycle.
    pub fn run_until(
        &mut self,
        tick: GuestTick,
        emit: impl FnMut(PcmSample),
    ) -> Result<(), RunError> {
        if tick < self.tick() {
            return Err(RunError::Clock);
        }
        if tick == self.tick() {
            return Ok(());
        }
        self.run(Stop::Time(tick), emit)
    }

    /// Runs through the requested number of CRTC frame boundaries.
    ///
    /// # Errors
    ///
    /// Reports time overflow or a failing bus cycle.
    pub fn run_frames(&mut self, frames: u64, emit: impl FnMut(PcmSample)) -> Result<(), RunError> {
        if frames == 0 {
            return Ok(());
        }
        let target = self
            .frame_count()
            .checked_add(frames)
            .ok_or(RunError::Clock)?;
        self.run(Stop::Frame(target), emit)
    }

    /// Runs until the selected CPU reaches its next instruction boundary.
    ///
    /// # Errors
    ///
    /// Reports a missing sub CPU, time overflow, or a failing bus cycle.
    pub fn step_cpu(&mut self, cpu: Cpu, emit: impl FnMut(PcmSample)) -> Result<(), RunError> {
        if cpu == Cpu::Sub && self.sub.is_none() {
            return Err(RunError::MissingSubCpu);
        }
        self.run(Stop::Instruction(cpu), emit)
    }

    fn run(&mut self, stop: Stop, mut emit: impl FnMut(PcmSample)) -> Result<(), RunError> {
        // Only the frame a multi-frame run ends on can be observed, so earlier
        // frames skip their scanlines. Each frame starts from a cleared buffer
        // and reloads its attributes, so the last frame is drawn unchanged.
        // A run that fails partway may leave its last completed frame undrawn.
        if let Stop::Frame(target) = stop {
            self.bus.draw_from_frame = target - 1;
        }
        let mut now = self.bus.tick;
        let mut step_start = now;
        let result = self.run_cpus(stop, &mut now, &mut step_start, &mut emit);
        self.scheduler.main_visited.poll = None;
        self.scheduler.main_visited.discard_consumed();
        // Callers observe the devices at the CPUs' tick, even after an error.
        let caught_up = self.bus.catch_up(now, step_start, &mut emit);
        self.bus.draw_from_frame = 0;
        result.and(caught_up.map_err(RunError::from))
    }

    /// Runs the CPUs while the devices lag behind at `bus.tick`.
    ///
    /// Between catch-ups, CPU-visible timers and status bits are stable
    /// until their deadline. PIO transactions still follow CPU time order.
    fn run_cpus(
        &mut self,
        stop: Stop,
        now: &mut GuestTick,
        step_start: &mut GuestTick,
        emit: &mut impl FnMut(PcmSample),
    ) -> Result<(), RunError> {
        let main_ratio = self.profile().main_cpu_clock.guest_ticks_per_tstate();
        let limit = if let Stop::Time(tick) = stop {
            tick
        } else {
            GuestTick::new(u64::MAX)
        };
        let scheduler = &mut self.scheduler;
        let bus = &mut self.bus;
        let mut deadlines = bus.deadlines();
        // Stepping one instruction must leave the other CPU where the
        // interleaved loop would, so it never runs ahead.
        // Watches stop after the writing instruction, so the main CPU must
        // not have run past it. Run-ahead does not change results.
        let watching = bus.watches.armed();
        let run_ahead = !matches!(stop, Stop::Instruction(_)) && !watching;
        let mut idle = IdleLoop::default();
        let mut speculation: Option<Speculation> = None;
        // During a transfer the main CPU keeps accessing the PIO, so running
        // the sub CPU first would be in vain.
        let mut speculate_from = *now;
        loop {
            if run_ahead {
                let horizon = deadlines.boundary.min(deadlines.input_change).min(limit);
                // The main CPU cannot have changed what the sub CPU read by now.
                if speculation.as_ref().is_some_and(|s| s.until <= *now) {
                    speculation = None;
                }
                // A change can only be requested between runs.
                debug_assert!(speculation.is_none() || !deadlines.track_drives);
                let origin = scheduler.origin;
                let window = |ratio| Window::new(origin, ratio, horizon, bus.dma_hold_until);
                let (main_window, sub_window) = (window(main_ratio), window(2));
                let mode = |polls| Ahead {
                    track_drives: deadlines.track_drives,
                    polls,
                };
                // While a disk change is pending, each poll can apply it.
                let exact = |until| {
                    mode(if deadlines.track_drives {
                        Polls::None
                    } else {
                        Polls::Before(sub_window.t_state(until))
                    })
                };
                let mut ahead = Ok(());
                if let Some(sub) = &mut self.sub {
                    scheduler.sub_visited.track(deadlines.track_drives);
                    ahead = (|| {
                        let access = scheduler.main.disturbs_sub_at(origin, main_ratio)?;
                        if speculation.is_none() {
                            scheduler.sub.run_ahead(
                                sub,
                                bus,
                                Cpu::Sub,
                                sub_window,
                                &mut scheduler.sub_visited,
                                None,
                                access.map_or(mode(Polls::None), exact),
                            )?;
                        }
                        if access.is_some()
                            || *now < speculate_from
                            || deadlines.track_drives
                            || speculation.is_some()
                            || !scheduler.sub.polls_pio()
                        {
                            return Ok(());
                        }
                        let until = bus.sub_quiet_until().min(limit).max(horizon);
                        if scheduler.sub.due_at(origin, 2)? >= until {
                            return Ok(());
                        }
                        speculation = Some(Speculation {
                            cpu: sub.clone(),
                            slot: scheduler.sub,
                            poll_boundary: bus.sub_poll_boundary(),
                            until,
                        });
                        scheduler.sub.run_ahead(
                            sub,
                            bus,
                            Cpu::Sub,
                            Window::new(origin, 2, until, bus.dma_hold_until),
                            &mut scheduler.sub_visited,
                            None,
                            mode(Polls::Speculative),
                        )
                    })();
                }
                let ahead = ahead
                    .and_then(|()| {
                        scheduler.main_visited.track(deadlines.track_drives);
                        scheduler.main.run_ahead(
                            &mut self.main,
                            bus,
                            Cpu::Main,
                            main_window,
                            &mut scheduler.main_visited,
                            // A skipped loop would leave no steps.
                            (!deadlines.track_drives).then_some(&mut idle),
                            mode(Polls::None),
                        )
                    })
                    .and_then(|()| {
                        let Some(sub) = &mut self.sub else {
                            return Ok(());
                        };
                        let access = scheduler.main.disturbs_sub_at(origin, main_ratio)?;
                        if let Some(at) = access {
                            speculate_from = GuestTick::new(at.value() + PIO_QUIET_TICKS);
                            if let Some(early) = speculation.take_if(|s| at < s.until) {
                                early.take_back(sub, &mut scheduler.sub, bus);
                            }
                        }
                        if speculation.is_none() && scheduler.sub.polls_pio() {
                            // The main CPU leaves the PIO alone until then.
                            let until = scheduler.main.due_at(origin, main_ratio)?;
                            scheduler.sub.run_ahead(
                                sub,
                                bus,
                                Cpu::Sub,
                                sub_window,
                                &mut scheduler.sub_visited,
                                None,
                                exact(until),
                            )?;
                        }
                        Ok(())
                    });
                if let Err(error) = ahead {
                    // Report the devices at the latest time a CPU reached.
                    let reached = |cpu: &Z80, ratio| {
                        scheduler
                            .origin
                            .checked_advance(cpu.t_states().checked_mul(ratio)?)
                    };
                    let latest = reached(&self.main, main_ratio)
                        .max(self.sub.as_ref().and_then(|cpu| reached(cpu, 2)))
                        .unwrap_or(*now)
                        .max(*now);
                    if latest != *now {
                        *step_start = *now;
                        *now = latest;
                    }
                    return Err(error);
                }
            } else {
                scheduler
                    .main
                    .request(&mut self.main, bus.irq.selected().is_some(), |_| false)?;
                if let Some(sub) = &mut self.sub {
                    scheduler
                        .sub
                        .request(sub, sub.halted() && bus.fdc.irq(), |_| false)?;
                }
            }
            let main = scheduler.main.due_at(scheduler.origin, main_ratio)?;
            let sub = scheduler.sub.due_at(scheduler.origin, 2)?;
            let next = main.min(sub).min(deadlines.boundary).min(limit);
            if next < *now {
                return Err(RunError::Clock);
            }
            let earlier = if deadlines.track_drives {
                scheduler
                    .main_visited
                    .take_through(next)
                    .max(scheduler.sub_visited.take_through(next))
            } else {
                None
            };
            if next != *now {
                *step_start = earlier.map_or(*now, |tick| tick.max(*now));
                *now = next;
            }
            let main_io = main == next && scheduler.main.touches_devices();
            let sub_io = sub == next && scheduler.sub.touches_devices();
            let dma_write = main == next
                && scheduler
                    .main
                    .dma_write(Cpu::Main, bus, deadlines.track_drives);
            let catch_up = next >= deadlines.boundary
                // Each DMA transfer is a step that can apply a disk change.
                || (dma_write && deadlines.track_drives)
                || next >= deadlines.input_change
                || (main_io && !scheduler.main.polls_status(Cpu::Main, bus))
                || (sub_io && !scheduler.sub.polls_status(Cpu::Sub, bus))
                || ((main_io || sub_io) && (!run_ahead || next == limit));
            if catch_up {
                // The scheduler already limited this step to the first device
                // boundary. Port changes refresh the deadline below.
                if next > bus.tick {
                    bus.advance_to_boundary(
                        next.value() - bus.tick.value(),
                        (*step_start).max(bus.tick),
                        emit,
                    )?;
                }
                if !bus.stable_ram_wait()
                    || ((self.main.iff1 || self.main.iff2) && bus.irq.selected().is_some())
                {
                    scheduler.main_visited.poll = None;
                    scheduler.main_visited.discard_consumed();
                    idle.clear();
                }
            } else if dma_write {
                // The other devices neither see the write nor the transfers.
                bus.flush_text_dma(next);
            } else if deadlines.track_drives && (main_io || sub_io) {
                // A pending media change can take effect even on a status poll.
                bus.handle_idle_drives(*step_start);
            }

            // Peripherals advance first. Main PIO commits before sub PIO on a tie.
            let same_input_change =
                next < deadlines.input_change && !(main_io && scheduler.main.moves_input_change());
            let polled = if main_io
                && !catch_up
                // EI invalidates the history. RETN can restore IFF1 from IFF2.
                && ((!self.main.iff1 && !self.main.iff2) || bus.irq.selected().is_none())
                && next >= bus.dma_hold_until
            {
                // It replays time that the loop detector would not count.
                idle.clear();
                scheduler.main_visited.poll_loop(
                    &mut self.main,
                    &mut scheduler.main,
                    bus,
                    next,
                    deadlines.boundary.min(deadlines.input_change).min(limit),
                    main_ratio,
                )?
            } else {
                if main == next {
                    scheduler.main_visited.poll = None;
                    scheduler.main_visited.discard_consumed();
                }
                false
            };
            let done_main = main == next
                && !polled
                && scheduler.main.commit(
                    &mut self.main,
                    bus,
                    Cpu::Main,
                    main_ratio,
                    next,
                    Some(&mut idle),
                )?;
            let done_sub = if sub == next
                && let Some(sub) = &mut self.sub
            {
                // The main CPU has passed the sub CPU's earlier reads.
                speculation = None;
                scheduler.sub.commit(sub, bus, Cpu::Sub, 2, next, None)?
            } else {
                false
            };
            if catch_up {
                // A port access may have rescheduled a device.
                deadlines = if same_input_change {
                    bus.next_boundary(deadlines)
                } else {
                    bus.deadlines()
                };
            }
            if watching && let Some(hit) = &mut bus.watches.hit {
                // Finish the writing instruction even past a frame boundary,
                // so the hit names its PC and the CPU stops between instructions.
                if done_main {
                    hit.pc = scheduler.main.instruction_pc;
                    return Ok(());
                }
                if !matches!(stop, Stop::Time(_)) {
                    continue;
                }
            }
            if match stop {
                Stop::Time(tick) => next == tick,
                Stop::Frame(frame) => bus.frames >= frame,
                Stop::Instruction(Cpu::Main) => done_main,
                Stop::Instruction(Cpu::Sub) => done_sub,
            } {
                return Ok(());
            }
        }
    }
}
