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
        self.pending
            .is_some_and(|request| reads_pio_status(request.cycle()))
    }

    fn accesses_pio<M: Media>(self, bus: &Bus<M>) -> bool {
        self.pending
            .is_some_and(|request| bus.is_pio(request.cycle()))
    }

    /// Whether the main CPU is about to change what a speculating sub CPU
    /// relies on: the PIO, or the CRTC, which can end the frame earlier.
    /// Reading the PIO status has no effect on the peer.
    fn disturbs_sub<M: Media>(self, bus: &Bus<M>) -> bool {
        match self.pending.map(BusRequest::cycle) {
            Some(BusCycle::IoWrite { port, .. }) if port as u8 == CRTC_PARAMETER => true,
            Some(cycle) => bus.is_pio(cycle) && !reads_pio_status(cycle),
            None => false,
        }
    }

    /// Accesses that do not need the devices to catch up. The PIO does not
    /// depend on time.
    fn ignores_time<M: Media>(self, cpu: Cpu, bus: &Bus<M>) -> bool {
        let Some(cycle) = self.pending.map(BusRequest::cycle) else {
            return false;
        };
        match (cpu, cycle) {
            (Cpu::Sub, _) if is_stable_fdc_access(cycle) => true,
            (Cpu::Main, BusCycle::IoRead(port)) if port as u8 >= 0xfc => true,
            (Cpu::Main, BusCycle::IoRead(port)) if bus.is_stable_status(port) => true,
            _ => bus.is_pio(cycle),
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
    /// `mode.pio` lets it also access the PIO.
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

    /// The part of `run_ahead` after its usual early return. Copies of it at
    /// each call would not fit in a small instruction cache with the rest.
    #[expect(clippy::too_many_arguments, reason = "the scheduler's hot loop state")]
    #[inline(never)]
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
        let main_irq = side == Cpu::Main && bus.irq.selected().is_some();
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
            if side == Cpu::Sub && self.pending.is_none() && !cpu.halted() {
                let InPlace { bus, visited, .. } = &mut ahead;
                let limit = window.end.saturating_sub(1);
                let step = |t| {
                    if visited.track_steps {
                        visited.times.push(window.tick(t));
                    }
                };
                let port_start = if let Some(until) = mode.pio.until(window) {
                    let mut poll = PolledPort {
                        port: PIO_STATUS,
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
            let irq = |cpu: &Z80, bus: &Bus<M>| match side {
                Cpu::Main => main_irq,
                // The disk firmware receives the IM 0 NOP after entering HALT.
                Cpu::Sub => cpu.halted() && bus.fdc.irq(),
            };
            if self.pending.is_none() {
                cpu.set_irq_line(irq(cpu, ahead.bus));
                // Sub RAM reads have no side effects. Keep the fetch that
                // coincides with an FDC event on the ordinary cycle path.
                if side == Cpu::Sub && cpu.halted() && !ahead.visited.track_steps {
                    cpu.run_halted(window.end.saturating_sub(1));
                } else if let Some(start) = cpu.run_instructions(&mut ahead) {
                    self.instruction_started_at = start.t_states;
                    self.instruction_pc = start.pc;
                }
                // A just-executed HALT can expose the FDC interrupt.
                self.request(cpu, irq(cpu, ahead.bus), |cpu| {
                    cpu.try_fetch_with(&mut ahead)
                })?;
            }
            let Some(request) = self.pending else {
                continue;
            };
            if request.completes_at() >= window.end
                || (self.touches_devices() && !self.runs_port_ahead(side, ahead.bus, mode))
                || self.dma_write(side, ahead.bus, mode.track_drives)
                || (mode.pio == PioAhead::Speculative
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

    fn runs_port_ahead<M: Media>(self, side: Cpu, bus: &Bus<M>, mode: Ahead) -> bool {
        self.pending.is_some_and(|request| {
            mode.allows_port(bus, side, request.cycle(), request.completes_at())
        })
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

/// Whether this cycle of the sub CPU reads the FDC status or acknowledges its
/// interrupt. The status stays the same until the FDC's next event, and an
/// acknowledge does not reach the FDC.
fn is_stable_fdc_access(cycle: BusCycle) -> bool {
    matches!(cycle, BusCycle::InterruptAcknowledge)
        || matches!(cycle, BusCycle::IoRead(port) if port as u8 == 0xfa)
}

/// Port C of the PIO, for both CPUs.
const PIO_STATUS: u8 = 0xfe;

fn reads_pio_status(cycle: BusCycle) -> bool {
    matches!(cycle, BusCycle::IoRead(port) if port as u8 == PIO_STATUS)
}

const CRTC_PARAMETER: u8 = 0x50;

/// How long after a PIO access of the main CPU a transfer is taken to go on,
/// about 5 ms. It affects only the speed.
const PIO_QUIET_TICKS: u64 = 40_000;

/// How `Slot::run_ahead` treats port accesses.
#[derive(Clone, Copy)]
struct Ahead {
    /// Port accesses can apply a pending disk change, so they are not run
    /// ahead.
    track_drives: bool,
    pio: PioAhead,
}

impl Ahead {
    /// Whether a port cycle can precede the devices' catch-up.
    fn allows_port<M: Media>(
        self,
        bus: &Bus<M>,
        side: Cpu,
        cycle: BusCycle,
        completes_at: u64,
    ) -> bool {
        if self.track_drives {
            return false;
        }
        if bus.is_pio(cycle) {
            return self.pio.allows(cycle, completes_at);
        }
        match (side, cycle) {
            (Cpu::Main, BusCycle::IoRead(port)) if bus.is_stable_status(port) => true,
            (Cpu::Main, _) => bus.is_private_port(cycle),
            (Cpu::Sub, _) => is_stable_fdc_access(cycle),
        }
    }
}

/// Which accesses to the PIO a CPU may run ahead. Times are its own T-states.
#[derive(Clone, Copy, PartialEq)]
enum PioAhead {
    None,
    /// Those that complete before this time, when the other CPU may next
    /// access the PIO.
    Before(u64),
    /// Status reads until then. The other CPU has already read the status
    /// ahead of this CPU's other accesses.
    PollsBefore(u64),
    /// All status reads, but nothing with an effect, so that `Speculation` can
    /// take the run back.
    Speculative,
}

impl PioAhead {
    fn allows(self, cycle: BusCycle, completes_at: u64) -> bool {
        match self {
            Self::None => false,
            Self::Before(until) => completes_at < until,
            Self::PollsBefore(until) => completes_at < until && reads_pio_status(cycle),
            Self::Speculative => reads_pio_status(cycle),
        }
    }

    /// The end of the time in which only this CPU can change the PIO status.
    fn until(self, window: Window) -> Option<u64> {
        match self {
            Self::None => None,
            Self::Before(until) | Self::PollsBefore(until) => Some(until),
            Self::Speculative => Some(window.end),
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
        if let BusCycle::IoRead(_) | BusCycle::IoWrite { .. } = request.cycle() {
            self.accessed_port(request);
        }
        response
    }

    fn accessed_port(&mut self, request: BusRequest) {
        if self.bus.is_pio(request.cycle()) {
            if let Some(idle) = &mut self.idle {
                idle.pio_at = Some(request.completes_at());
            }
        } else if let BusCycle::IoWrite { port, .. } = request.cycle()
            && port as u8 != 0x44
        {
            // Selecting a sound register cannot change the memory map.
            self.plain = PlainRam::of(self.bus, self.side, self.visited);
        }
    }

    /// Handles internal cycles and plain RAM on either CPU. Other cycles
    /// fall through to `perform_any`.
    #[inline]
    fn perform_plain(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
        let cycle = request.cycle();
        let first = request.completes_at();
        // Sub RAM is private and wait-free. A speculative run can restore
        // CPU state but cannot roll back writes to RAM.
        if self.side == Cpu::Sub {
            if first >= self.window.end {
                return None;
            }
            let response = match cycle {
                BusCycle::OpcodeFetch(address) | BusCycle::MemoryRead(address) => {
                    BusResponse::Read(self.bus.read_sub(address))
                }
                BusCycle::MemoryWrite { address, value }
                    if self.mode.pio != PioAhead::Speculative =>
                {
                    self.bus.write_sub(address, value);
                    BusResponse::Written
                }
                BusCycle::Internal => BusResponse::Written,
                _ => return None,
            };
            self.visit(first);
            return Some((response, first));
        }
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
        let byte = self.bus.plain_byte(address);
        let response = if let Some(value) = write {
            // An unchanged stack write and a steady RAM read have no
            // effect on loop detection.
            if *byte != value {
                *byte = value;
                if let Some(idle) = &mut self.idle
                    && idle.watched.is_some()
                {
                    idle.rest();
                }
            }
            BusResponse::Written
        } else {
            if matches!(cycle, BusCycle::OpcodeFetch(_))
                && let Some(idle) = &mut self.idle
                && idle.watched.is_some()
            {
                idle.opcode(*byte);
            }
            BusResponse::Read(*byte)
        };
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
                idle.observe(cycle, response, false, true);
            }
            return Some((response, end));
        }
        let mut end = first;
        match cycle {
            BusCycle::Internal => {}
            BusCycle::IoRead(_) | BusCycle::IoWrite { .. } => {
                if self.side == Cpu::Main {
                    end = first.max(self.window.bus_free);
                    if end >= self.window.end {
                        return None;
                    }
                }
                if !self.mode.allows_port(self.bus, self.side, cycle, end) {
                    return None;
                }
                if end != first {
                    self.visit(first);
                }
            }
            BusCycle::MemoryWrite { .. } if self.mode.pio == PioAhead::Speculative => return None,
            BusCycle::OpcodeFetch(_) | BusCycle::MemoryRead(_) | BusCycle::MemoryWrite { .. } => {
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

    fn read_word(&mut self, address: u16, start: u64) -> Option<(u16, u64)> {
        // Plain RAM is contiguous, has fixed WAIT and excludes step tracking.
        // Two data reads leave the idle loop detector unchanged.
        let high = address.checked_add(1)?;
        if !self.plain.contains(address)
            || !self.plain.contains(high)
            || self.visited.poll.is_some()
            || start < self.window.bus_free
        {
            return None;
        }
        let end = start.checked_add(2 * (3 + u64::from(self.plain.read_wait)))?;
        if end >= self.window.end {
            return None;
        }
        let word = u16::from_le_bytes([*self.bus.plain_byte(address), *self.bus.plain_byte(high)]);
        Some((word, end))
    }

    fn push_word(&mut self, sp: u16, word: u16, start: u64) -> Option<u64> {
        let low = sp.checked_sub(2)?;
        let high = sp - 1;
        if !self.plain.contains(low)
            || !self.plain.contains(high)
            || self.plain.races_dma(low)
            || self.plain.races_dma(high)
            || self.visited.poll.is_some()
            || self.idle.as_ref()?.watched.is_some()
            || start < self.window.bus_free
        {
            return None;
        }
        let end = start.checked_add(7 + 2 * u64::from(self.plain.write_wait))?;
        if end >= self.window.end {
            return None;
        }
        let [hi, lo] = word.to_be_bytes();
        *self.bus.plain_byte(high) = hi;
        *self.bus.plain_byte(low) = lo;
        Some(end)
    }

    fn at_loop(&mut self, mut point: LoopPoint) -> Option<LoopSkip> {
        let idle = self.idle.as_deref_mut()?;
        let previous = idle.repeated(&point)?;
        let start = point.t_states();
        let period = start - previous.t_states();
        if period > IdleLoop::MAX_PERIOD {
            idle.rest();
            return None;
        }
        // The devices may have changed since an earlier pass read them.
        let bus = &mut *self.bus;
        let unchanged = idle.inputs().iter().all(|&(port, value)| {
            if port == PIO_STATUS {
                return bus.main_pio_status() == Some(value);
            }
            let port = u16::from(port);
            bus.is_stable_status(port) && bus.read_main_port(port) == value
        });
        let polls = idle.pio_polls;
        let end = if polls == 0 {
            self.window.end
        } else {
            let until = self.mode.pio.until(self.window).unwrap_or(0);
            until.min(self.window.end)
        };
        let room = u32::try_from(end.saturating_sub(1).saturating_sub(start)).unwrap_or(u32::MAX);
        let count = room / period as u32;
        if !unchanged || count == 0 {
            idle.watch(point);
            return None;
        }
        // The other history does not count the skipped passes.
        self.visited.poll = None;
        let skip = point.skip(&previous, count);
        if polls != 0 {
            idle.pio_at = Some(point.t_states());
            if polls & count & 1 != 0 {
                bus.flip_main_poll_boundary();
            }
        }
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
    /// Loop points seen since `watched` was set or lost. It starts below zero
    /// after `rest`.
    seen: i8,
    /// Distinct port reads since `watched`.
    inputs: [(u8, u8); Self::MAX_INPUTS],
    input_count: usize,
    /// Reads of the PIO status since `watched`.
    pio_polls: u32,
    /// The latest opcode fetch read EDh, which may be a prefix.
    after_ed: bool,
    /// The latest access to the PIO that ran ahead, in T-states.
    pio_at: Option<u64>,
}

impl IdleLoop {
    const MAX_INPUTS: usize = 4;
    /// Number of backward jumps before watching starts and the maximum
    /// number of jumps in a loop we recognize.
    const MAX_POINTS: i8 = 8;
    /// How much longer a loop that cannot be skipped waits for that.
    const REST_POINTS: i8 = 56;
    /// In T-states. Limit tracking costs when only one scanline is available.
    const MAX_PERIOD: u64 = 200;

    fn clear(&mut self) {
        self.watched = None;
        self.seen = 0;
    }

    /// Leaves a loop that cannot be skipped alone for longer, since watching
    /// costs time on every cycle.
    fn rest(&mut self) {
        self.clear();
        self.seen = -Self::REST_POINTS;
    }

    fn watch(&mut self, point: LoopPoint) {
        self.watched = Some(point);
        self.seen = 0;
        self.input_count = 0;
        self.pio_polls = 0;
        self.after_ed = false;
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
                if self.watched.is_some() {
                    self.rest();
                } else {
                    self.watch(*point);
                }
            }
        }
        repeated
    }

    fn opcode(&mut self, opcode: u8) {
        // EI, LD R,A and LD A,R.
        if opcode == 0xfb || (self.after_ed && matches!(opcode, 0x4f | 0x5f)) {
            self.clear();
        }
        self.after_ed = opcode == 0xed;
    }

    /// `unchanged` marks a write that left memory as it was, and `steady` an
    /// address whose WAIT stays as it is.
    #[inline]
    fn observe(&mut self, cycle: BusCycle, response: BusResponse, unchanged: bool, steady: bool) {
        if self.watched.is_none() {
            return;
        }
        match (cycle, response) {
            (BusCycle::Internal, _) => {}
            (BusCycle::OpcodeFetch(_), BusResponse::Read(opcode)) if steady => {
                self.opcode(opcode);
            }
            (BusCycle::MemoryRead(_), _) if steady => {}
            (BusCycle::MemoryWrite { .. }, _) if steady && unchanged => {}
            (BusCycle::IoRead(port), BusResponse::Read(value))
                if is_status_port(port) || port as u8 == PIO_STATUS =>
            {
                self.pio_polls += u32::from(port as u8 == PIO_STATUS);
                let input = (port as u8, value);
                if self.inputs().contains(&input) {
                } else if let Some(slot) = self.inputs.get_mut(self.input_count) {
                    *slot = input;
                    self.input_count += 1;
                } else {
                    self.clear();
                }
            }
            // Writes that change RAM and other non-repeatable cycles often
            // recur in busy code. Delay the next probe while running normally.
            _ => self.rest(),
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
    let steady = matches!(
        cycle,
        BusCycle::OpcodeFetch(address)
        | BusCycle::MemoryRead(address)
        | BusCycle::MemoryWrite { address, .. } if bus.is_wait_steady(address)
    );
    let response = perform(bus, side, request, instruction_started_at);
    idle.observe(cycle, response, unchanged, steady);
    response
}

/// Commits a cycle's effect on the bus. `instruction_started_at` times the
/// sub CPU's FDC data reads within the instruction.
#[inline(never)]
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
        // The FDC holds its line until the sub CPU serves it.
        (Cpu::Sub, BusCycle::InterruptAcknowledge) => BusResponse::Read(0),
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

/// Runs the sub CPU ahead together with the FDC, which nothing else observes.
/// Each event of the FDC precedes a cycle that completes at the same time.
#[inline(never)]
fn run_disk_ahead<M: Media>(
    slot: &mut Slot,
    cpu: &mut Z80,
    bus: &mut Bus<M>,
    visited: &mut Visited,
    origin: GuestTick,
    horizon: GuestTick,
    mode: Ahead,
) -> Result<(), RunError> {
    loop {
        let event = bus.fdc_event_at();
        let window = Window::new(origin, 2, horizon.min(event), bus.dma_hold_until);
        slot.run_ahead(cpu, bus, Cpu::Sub, window, visited, None, mode)?;
        if mode.track_drives {
            return Ok(());
        }
        let due = slot.due_at(origin, 2)?;
        if event < horizon && event <= due {
            bus.run_fdc_to(event)?;
        } else if due < horizon && slot.touches_devices() && !slot.accesses_pio(bus) {
            bus.run_fdc_to(due)?;
            slot.commit(cpu, bus, Cpu::Sub, 2, due, None)?;
        } else {
            return Ok(());
        }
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
        // Stepping one instruction must leave the other CPU where the
        // interleaved loop would, so it never runs ahead.
        // Watches stop after the writing instruction, so the main CPU must
        // not have run past it. Run-ahead does not change results.
        let watching = bus.watches.armed();
        let run_ahead = !matches!(stop, Stop::Instruction(_)) && !watching;
        // `run_disk_ahead` advances the FDC then, except while a disk change is
        // pending.
        let mut deadlines = bus.deadlines(run_ahead);
        let mut idle = IdleLoop::default();
        let mut speculation: Option<Speculation> = None;
        // During a transfer the main CPU keeps accessing the PIO, so running
        // the sub CPU first would be in vain.
        let mut speculate_from = *now;
        loop {
            if run_ahead {
                let track_drives = deadlines.track_drives;
                let mut sub_horizon = deadlines.boundary.min(limit);
                let horizon = sub_horizon.min(deadlines.input_change);
                // A CRTC write may shorten the frame to the very next line.
                // Only speculative sub-CPU cycles can be rolled back.
                let line = bus
                    .tick
                    .checked_advance(bus.crtc.ticks_until_scanline())
                    .ok_or(RunError::Clock)?
                    .max(*now);
                sub_horizon = sub_horizon.min(line);
                // The sub CPU does not see the main CPU's input change, but it
                // is a step that can apply a disk change.
                if track_drives {
                    sub_horizon = sub_horizon.min(horizon);
                }
                // The main CPU cannot have changed what the sub CPU read by now.
                if speculation.as_ref().is_some_and(|s| s.until <= *now) {
                    speculation = None;
                }
                // A change can only be requested between runs.
                debug_assert!(speculation.is_none() || !deadlines.track_drives);
                let origin = scheduler.origin;
                let window = |ratio| Window::new(origin, ratio, horizon, bus.dma_hold_until);
                let (main_window, sub_window) = (window(main_ratio), window(2));
                // While a disk change is pending, each access can apply it.
                let mode = |pio| Ahead {
                    track_drives,
                    pio: if track_drives { PioAhead::None } else { pio },
                };
                let ahead = (|| {
                    if let Some(sub) = &mut self.sub {
                        scheduler.sub_visited.track(track_drives);
                        if speculation.is_none() {
                            let pio = if scheduler.main.pending.is_some() {
                                let main = scheduler.main.due_at(origin, main_ratio)?;
                                PioAhead::Before(sub_window.t_state(main))
                            } else {
                                PioAhead::None
                            };
                            run_disk_ahead(
                                &mut scheduler.sub,
                                sub,
                                bus,
                                &mut scheduler.sub_visited,
                                origin,
                                sub_horizon,
                                mode(pio),
                            )?;
                        }
                        if speculation.is_none()
                            && scheduler.sub.polls_pio()
                            && *now >= speculate_from
                            && !track_drives
                            && !scheduler.main.accesses_pio(bus)
                            && !scheduler.main.disturbs_sub(bus)
                            && let until = bus.sub_quiet_until().min(limit)
                            && scheduler.sub.due_at(origin, 2)? < until
                        {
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
                                mode(PioAhead::Speculative),
                            )?;
                        }
                    }
                    scheduler.main_visited.track(track_drives);
                    loop {
                        let until = main_window.t_state(scheduler.sub.due_at(origin, 2)?);
                        scheduler.main.run_ahead(
                            &mut self.main,
                            bus,
                            Cpu::Main,
                            main_window,
                            &mut scheduler.main_visited,
                            // A skipped loop would leave no steps.
                            (!track_drives).then_some(&mut idle),
                            mode(if speculation.is_some() {
                                PioAhead::PollsBefore(until)
                            } else {
                                PioAhead::Before(until)
                            }),
                        )?;
                        let Some(sub) = &mut self.sub else {
                            return Ok(());
                        };
                        let main_due = scheduler.main.due_at(origin, main_ratio)?;
                        let accessed = if scheduler.main.accesses_pio(bus) {
                            Some(main_due)
                        } else {
                            idle.pio_at.map(|t| main_window.tick(t))
                        };
                        idle.pio_at = None;
                        if let Some(at) = accessed {
                            speculate_from = GuestTick::new(at.value() + PIO_QUIET_TICKS);
                        }
                        if scheduler.main.disturbs_sub(bus)
                            && let Some(early) = speculation.take_if(|s| main_due < s.until)
                        {
                            early.take_back(sub, &mut scheduler.sub, bus);
                        }
                        // Each pass commits an access, or this returns.
                        if speculation.is_some()
                            || track_drives
                            || !scheduler.sub.accesses_pio(bus)
                            || scheduler.sub.due_at(origin, 2)? >= main_due.min(sub_horizon)
                        {
                            return Ok(());
                        }
                        // The main CPU leaves the PIO alone until then.
                        run_disk_ahead(
                            &mut scheduler.sub,
                            sub,
                            bus,
                            &mut scheduler.sub_visited,
                            origin,
                            sub_horizon,
                            mode(PioAhead::Before(sub_window.t_state(main_due))),
                        )?;
                        if !scheduler.main.accesses_pio(bus) {
                            return Ok(());
                        }
                    }
                })();
                // A rollback also restores the single-line deadline. The
                // main CPU may already have run beyond it without touching
                // the display or the peer.
                if self.sub.is_some() && speculation.is_none() {
                    deadlines.boundary = deadlines.boundary.min(line);
                }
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
            // Speculation ends no later than the FDC's next event.
            let sub_until = speculation.as_ref().map_or(limit, |s| s.until);
            let next = main
                .min(sub)
                .min(deadlines.boundary)
                .min(sub_until)
                .min(limit);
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
                || (main_io && !scheduler.main.ignores_time(Cpu::Main, bus))
                || (sub_io && !scheduler.sub.ignores_time(Cpu::Sub, bus))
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
            if !catch_up && sub == next && run_ahead && !deadlines.track_drives {
                bus.run_fdc_to(next)?;
            }

            // Peripherals advance first. Main PIO commits before sub PIO on a tie.
            let same_input_change =
                next < deadlines.input_change && !(main_io && scheduler.main.moves_input_change());
            let polled = if main_io
                && !catch_up
                // `idle` recognizes the loops that wait for the sub CPU.
                && !(run_ahead && !deadlines.track_drives && scheduler.main.accesses_pio(bus))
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
                    bus.next_boundary(deadlines, run_ahead)
                } else {
                    bus.deadlines(run_ahead)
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
