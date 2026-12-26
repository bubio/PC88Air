//! Shared guest-time scheduler for the main and disk CPUs.

use std::fmt;

use pc88_fdc::Media;
use pc88_opna::ClockOverflow;
use pc88_z80::Z80;
use pc88_z80::bus::{BusCycle, BusError, BusRequest, BusResponse, CycleSink};

use crate::bus::Bus;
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

    /// PIO reads still commit in CPU order. Only the passage of device
    /// time can be deferred: FDC status is stable until its next event.
    fn polls_status(self, cpu: Cpu) -> bool {
        let Some(BusCycle::IoRead(port)) = self.pending.map(BusRequest::cycle) else {
            return false;
        };
        match cpu {
            Cpu::Sub => matches!(port as u8, 0xfa | 0xfc..=0xff),
            Cpu::Main => matches!(port as u8, 0..=0x0e | 0x51 | 0xfc..=0xff),
        }
    }

    /// Commits this CPU's memory and internal cycles that complete before
    /// `horizon`, without interleaving the other CPU. Stops at a cycle that
    /// touches devices. The CPUs share no memory and these cycles read only
    /// device state that changes at a deadline or at this CPU's own ports,
    /// so the commits match the interleaved order. Each considered completion
    /// time is recorded in `visited`, where the interleaved loop would have
    /// stepped.
    #[expect(clippy::too_many_arguments, reason = "the scheduler's hot loop state")]
    #[inline]
    fn run_ahead<M: Media>(
        &mut self,
        cpu: &mut Z80,
        bus: &mut Bus<M>,
        side: Cpu,
        ratio: u64,
        origin: GuestTick,
        horizon: GuestTick,
        visited: &mut Visited,
    ) -> Result<(), RunError> {
        // The other CPU can stop at several ports before this one is due.
        // Only the interleaved loop can commit a pending device access.
        if self.touches_devices() {
            return Ok(());
        }
        // Neither line changes before the horizon without a port cycle.
        let line = match side {
            Cpu::Main => bus.irq.selected().is_some(),
            Cpu::Sub => bus.fdc.irq(),
        };
        loop {
            if side == Cpu::Sub && self.pending.is_none() {
                let limit = horizon
                    .value()
                    .saturating_sub(origin.value())
                    .saturating_sub(1)
                    / 2;
                let track = visited.track_sub_steps;
                if let Some(start) = cpu.run_registers(
                    limit,
                    |pc| bus.read_sub(pc),
                    |t| {
                        if track {
                            visited.push(GuestTick::new(origin.value() + t * 2));
                        }
                    },
                ) {
                    self.instruction_started_at = start;
                    // The IN is already decoded and its final port cycle is
                    // the first access that must be interleaved.
                    self.pending = Some(cpu.request_cycle()?);
                    self.wait_sampled = false;
                    return Ok(());
                }
            }
            let irq = match side {
                Cpu::Main => line,
                // The disk firmware receives the IM 0 NOP after entering HALT.
                Cpu::Sub => cpu.halted() && line,
            };
            self.request(cpu, irq, |cpu| {
                cpu.try_fetch_with(&mut InPlace {
                    bus,
                    side,
                    ratio,
                    ahead: Ahead {
                        origin,
                        horizon,
                        visited,
                    },
                })
            })?;
            if self.pending.is_none() {
                continue;
            }
            let due = self.due_at(origin, ratio)?;
            if due >= horizon || self.touches_devices() || self.dma_write(side, bus) {
                return Ok(());
            }
            visited.push(due);
            let ahead = Ahead {
                origin,
                horizon,
                visited: &mut *visited,
            };
            self.commit(cpu, bus, side, ratio, due, Some(ahead))?;
        }
    }

    // A main-memory write may change a byte the CRTC is about to fetch.
    // Commit the preceding DMA reads first, including a tie with the write.
    fn dma_write<M: Media>(self, side: Cpu, bus: &Bus<M>) -> bool {
        side == Cpu::Main
            && bus.text_dma_active()
            && matches!(
                self.pending.map(BusRequest::cycle),
                Some(BusCycle::MemoryWrite { .. })
            )
    }

    /// Commits the pending cycle at `now`. While running ahead, the rest of
    /// the instruction's cycles that stay before the horizon follow in place.
    fn commit<M: Media>(
        &mut self,
        cpu: &mut Z80,
        bus: &mut Bus<M>,
        side: Cpu,
        ratio: u64,
        now: GuestTick,
        ahead: Option<Ahead<'_>>,
    ) -> Result<bool, RunError> {
        let Some(request) = self.pending else {
            return Ok(false);
        };
        let cycle = request.cycle();
        if side == Cpu::Main && cycle != BusCycle::Internal {
            if !self.wait_sampled {
                self.wait_sampled = true;
                let waits = bus.wait(cycle);
                if waits != 0 {
                    self.pending = Some(cpu.defer_cycle(request, waits)?);
                    return Ok(false);
                }
            }
            let held = bus.dma_hold_until.value().saturating_sub(now.value());
            if held != 0 {
                self.pending = Some(cpu.defer_cycle(request, held.div_ceil(ratio))?);
                return Ok(false);
            }
        }
        let response = perform(bus, side, request, self.instruction_started_at);
        self.pending = None;
        Ok(match ahead {
            Some(ahead) => {
                ahead.visited.observe(cycle, response);
                cpu.complete_cycle_with(
                    request,
                    response,
                    &mut InPlace {
                        bus,
                        side,
                        ratio,
                        ahead,
                    },
                )
            }
            None => cpu.complete_cycle(request, response),
        }?)
    }
}

/// Where a CPU running ahead must stop, and where it records its steps.
struct Ahead<'a> {
    origin: GuestTick,
    horizon: GuestTick,
    visited: &'a mut Visited,
}

/// Performs an instruction's memory and internal cycles in place while its
/// CPU runs ahead, with the WAIT and DMA bus hold of `Slot::commit`.
struct InPlace<'a, M> {
    bus: &'a mut Bus<M>,
    side: Cpu,
    ratio: u64,
    ahead: Ahead<'a>,
}

impl<M: Media> InPlace<'_, M> {
    fn due(&self, completes_at: u64) -> Option<GuestTick> {
        self.ahead
            .origin
            .checked_advance(completes_at.checked_mul(self.ratio)?)
    }
}

impl<M: Media> CycleSink for InPlace<'_, M> {
    #[inline]
    fn perform(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
        let cycle = request.cycle();
        if !matches!(
            cycle,
            BusCycle::OpcodeFetch(_)
                | BusCycle::MemoryRead(_)
                | BusCycle::MemoryWrite { .. }
                | BusCycle::Internal
        ) {
            return None;
        }
        // The interleaved loop steps at the request's completion, again after
        // WAIT extends it, and again after the DMA bus hold extends it.
        let mut completes_at = request.completes_at();
        let first = self.due(completes_at)?;
        if self.side == Cpu::Sub {
            if first >= self.ahead.horizon {
                return None;
            }
            if self.ahead.visited.track_sub_steps {
                self.ahead.visited.push(first);
            }
            return Some((perform(self.bus, Cpu::Sub, request, 0), completes_at));
        }
        // Ordinary RAM and ROM reads in the fast modes have one fixed wait
        // and never touch the graphics ALU or its latches.
        if let BusCycle::OpcodeFetch(address) | BusCycle::MemoryRead(address) = cycle
            && address < 0xc000
            && self.bus.stable_ram_wait()
            && first >= self.bus.dma_hold_until
        {
            let waits = self.bus.ram_read_wait();
            let end = first.checked_advance(waits * self.ratio)?;
            if end >= self.ahead.horizon {
                return None;
            }
            self.ahead.visited.push(first);
            if waits != 0 {
                self.ahead.visited.push(end);
            }
            let response = BusResponse::Read(self.bus.peek_main(address));
            self.ahead.visited.observe(cycle, response);
            return Some((response, completes_at + waits));
        }
        let mut reached = first;
        let mut middle = None;
        if cycle != BusCycle::Internal {
            let waits = self.bus.wait(cycle);
            if waits != 0 {
                completes_at = completes_at.checked_add(waits)?;
                reached = self.due(completes_at)?;
            }
            let held = self
                .bus
                .dma_hold_until
                .value()
                .saturating_sub(reached.value());
            if held != 0 {
                completes_at = completes_at.checked_add(held.div_ceil(self.ratio))?;
                if waits != 0 {
                    middle = Some(reached);
                }
                reached = self.due(completes_at)?;
            }
        }
        if reached >= self.ahead.horizon
            || (matches!(cycle, BusCycle::MemoryWrite { .. }) && self.bus.text_dma_active())
        {
            return None;
        }
        self.ahead.visited.push(first);
        if let Some(step) = middle {
            self.ahead.visited.push(step);
        }
        if reached != first {
            self.ahead.visited.push(reached);
        }
        let response = perform(self.bus, self.side, request, 0);
        self.ahead.visited.observe(cycle, response);
        Some((response, completes_at))
    }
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
#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
struct Visited {
    track_sub_steps: bool,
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

    fn push(&mut self, tick: GuestTick) {
        self.times.push(tick);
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

    fn last(&self) -> Option<GuestTick> {
        self.times[self.head..].last().copied()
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
        loop {
            if run_ahead {
                let horizon = deadlines.boundary.min(deadlines.sound_flags).min(limit);
                let ahead = scheduler
                    .main
                    .run_ahead(
                        &mut self.main,
                        bus,
                        Cpu::Main,
                        main_ratio,
                        scheduler.origin,
                        horizon,
                        &mut scheduler.main_visited,
                    )
                    .and_then(|()| {
                        self.sub.as_mut().map_or(Ok(()), |sub| {
                            // Only a sub CPU port can start a disk command.
                            // Register operations cannot cross that port.
                            scheduler.sub_visited.track_sub_steps = deadlines.track_drives;
                            scheduler.sub.run_ahead(
                                sub,
                                bus,
                                Cpu::Sub,
                                2,
                                scheduler.origin,
                                horizon,
                                &mut scheduler.sub_visited,
                            )
                        })
                    });
                if let Err(error) = ahead {
                    // Report the devices at the latest time a CPU reached.
                    let latest = scheduler
                        .main_visited
                        .last()
                        .max(scheduler.sub_visited.last())
                        .max(self.sub.as_ref().and_then(|cpu| {
                            scheduler
                                .origin
                                .checked_advance(cpu.t_states().checked_mul(2)?)
                        }))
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
            // While idle there is no drive timestamp to recover. Retain the
            // peer's future steps in case this port access starts a transfer.
            let earlier = if deadlines.track_drives {
                scheduler
                    .main_visited
                    .take_through(next)
                    .max(scheduler.sub_visited.take_through(next))
            } else {
                for visited in [&mut scheduler.main_visited, &mut scheduler.sub_visited] {
                    if visited.times.last().is_some_and(|&t| t <= next) {
                        visited.head = visited.times.len();
                        visited.discard_consumed();
                    }
                }
                None
            };
            if next != *now {
                *step_start = earlier.map_or(*now, |tick| tick.max(*now));
                *now = next;
            }
            let main_io = main == next && scheduler.main.touches_devices();
            let sub_io = sub == next && scheduler.sub.touches_devices();
            let catch_up = next >= deadlines.boundary
                || (main == next && scheduler.main.dma_write(Cpu::Main, bus))
                || next >= deadlines.sound_flags
                || (main_io && !scheduler.main.polls_status(Cpu::Main))
                || (sub_io && !scheduler.sub.polls_status(Cpu::Sub))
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
                }
            } else if deadlines.track_drives && (main_io || sub_io) {
                // A pending media change can take effect even on a status poll.
                bus.handle_idle_drives(*step_start);
            }

            // Peripherals advance first. Main PIO commits before sub PIO on a tie.
            let polled = if main_io
                && !catch_up
                // EI invalidates the history. RETN can restore IFF1 from IFF2.
                && ((!self.main.iff1 && !self.main.iff2) || bus.irq.selected().is_none())
                && next >= bus.dma_hold_until
            {
                scheduler.main_visited.poll_loop(
                    &mut self.main,
                    &mut scheduler.main,
                    bus,
                    next,
                    deadlines.boundary.min(deadlines.sound_flags).min(limit),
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
                && scheduler
                    .main
                    .commit(&mut self.main, bus, Cpu::Main, main_ratio, next, None)?;
            let done_sub = if sub == next
                && let Some(sub) = &mut self.sub
            {
                scheduler.sub.commit(sub, bus, Cpu::Sub, 2, next, None)?
            } else {
                false
            };
            if catch_up {
                // A port access may have rescheduled a device.
                deadlines = bus.deadlines();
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
