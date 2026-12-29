//! Loops that the caller repeats or skips must end as if each pass had run.

use pc88_z80::Z80;
use pc88_z80::bus::{
    BusCycle, BusError, BusRequest, BusResponse, CycleSink, LoopPoint, LoopSkip, NoSink,
};

const PORT_VALUE: u8 = 0;

/// Performs every cycle that starts before `end`.
struct Board {
    memory: Vec<u8>,
    end: u64,
    performed: u32,
    /// Whether `at_loop` skips passes.
    skips: bool,
    watched: Option<LoopPoint>,
    /// T-states of the CPU at each `at_loop`.
    points: Vec<u64>,
}

impl Board {
    fn new(program: &[u8], end: u64) -> Self {
        let mut memory = vec![0; 0x10000];
        memory[..program.len()].copy_from_slice(program);
        Self {
            memory,
            end,
            performed: 0,
            skips: false,
            watched: None,
            points: Vec::new(),
        }
    }

    fn respond(&mut self, cycle: BusCycle) -> BusResponse {
        match cycle {
            BusCycle::OpcodeFetch(address) | BusCycle::MemoryRead(address) => {
                BusResponse::Read(self.memory[usize::from(address)])
            }
            BusCycle::MemoryWrite { address, value } => {
                self.memory[usize::from(address)] = value;
                BusResponse::Written
            }
            BusCycle::IoRead(_) => BusResponse::Read(PORT_VALUE),
            BusCycle::InterruptAcknowledge => BusResponse::Read(0xff),
            BusCycle::IoWrite { .. } | BusCycle::Internal => BusResponse::Written,
        }
    }
}

impl CycleSink for Board {
    fn perform(&mut self, request: BusRequest) -> Option<(BusResponse, u64)> {
        if request.started_at() >= self.end {
            return None;
        }
        self.performed += 1;
        Some((self.respond(request.cycle()), request.completes_at()))
    }

    fn at_loop(&mut self, mut point: LoopPoint) -> Option<LoopSkip> {
        self.points.push(point.t_states());
        if !self.skips {
            return None;
        }
        let previous = self.watched.replace(point)?;
        if !previous.same_state(&point) {
            return None;
        }
        // At most 100 passes at a time, so a later skip starts from the point
        // that an earlier one moved.
        let period = point.t_states() - previous.t_states();
        let room = self.end.saturating_sub(point.t_states()) / period;
        let count = room.min(100) as u32;
        let start = point.t_states();
        let skip = point.skip(&previous, count);
        assert_eq!(point.t_states(), start + period * u64::from(count));
        self.watched = Some(point);
        (count != 0).then_some(skip)
    }
}

fn cpu_with(af: u16, bc: u16, r: u8) -> Z80 {
    let mut cpu = Z80::default();
    cpu.registers.af = af;
    cpu.registers.bc = bc;
    cpu.registers.r = r;
    cpu
}

/// Runs until a port read is pending and returns it.
fn run_to_input(cpu: &mut Z80, board: &mut Board) -> BusRequest {
    for _ in 0..100 {
        let request = cpu.request_cycle().unwrap();
        if matches!(request.cycle(), BusCycle::IoRead(_)) {
            return request;
        }
        let response = board.respond(request.cycle());
        cpu.complete_cycle(request, response).unwrap();
    }
    panic!("no port read");
}

fn complete_input(cpu: &mut Z80, request: BusRequest) {
    cpu.complete_cycle(request, BusResponse::Read(PORT_VALUE))
        .unwrap();
}

/// Loops that read a port until it changes.
const POLLING: [&[u8]; 2] = [
    // IN A,(40H); AND 1; JR Z,$-4
    &[0xdb, 0x40, 0xe6, 0x01, 0x28, 0xfa],
    // IN D,(C); JR Z,$-2
    &[0xed, 0x50, 0x28, 0xfc],
];

#[test]
fn a_repeated_input_ends_as_if_every_pass_had_run() {
    for program in POLLING {
        let mut board = Board::new(program, u64::MAX);
        let mut cpu = cpu_with(0x0040, 0x1234, 0xfd);
        // The first pass settles A and the flags.
        let request = run_to_input(&mut cpu, &mut board);
        complete_input(&mut cpu, request);
        run_to_input(&mut cpu, &mut board);
        let (time, refresh, state) = (cpu.t_states(), cpu.registers.r, cpu.input_state());
        assert!(state.is_some());

        let mut reference = cpu.clone();
        let mut request = reference.request_cycle().unwrap();
        for pass in 1..=60_u64 {
            complete_input(&mut reference, request);
            request = run_to_input(&mut reference, &mut board);
            assert_eq!(reference.input_state(), state);

            let mut repeated = cpu.clone();
            let elapsed = reference.t_states() - time;
            let refresh = reference.registers.r.wrapping_sub(refresh);
            assert_eq!(repeated.repeat_input(elapsed, refresh), Some(request));
            assert_eq!(
                format!("{repeated:?}"),
                format!("{reference:?}"),
                "pass {pass}"
            );
        }
        assert_eq!(cpu.registers.r & 0x80, 0x80);
    }
}

#[test]
fn input_states_differ_by_register_port_and_opcode() {
    let state = |program: &[u8], af, bc| {
        let mut cpu = cpu_with(af, bc, 0);
        run_to_input(&mut cpu, &mut Board::new(program, u64::MAX));
        cpu.input_state()
    };
    let base = state(&[0xed, 0x50], 0, 0x1234);
    assert!(base.is_some());
    assert_eq!(state(&[0xed, 0x50], 0, 0x1234), base);
    assert_ne!(state(&[0xed, 0x50], 0, 0x1235), base);
    assert_ne!(state(&[0xed, 0x50], 1, 0x1234), base);
    assert_ne!(state(&[0xed, 0x58], 0, 0x1234), base);
}

#[test]
fn only_a_simple_input_can_repeat_from_its_state() {
    // INI goes on after the read. A prefixed IN A,(n) is left out too.
    for program in [&[0xed, 0xa2][..], &[0xdd, 0xdb, 0x40]] {
        let mut cpu = cpu_with(0, 0x1234, 0);
        run_to_input(&mut cpu, &mut Board::new(program, u64::MAX));
        assert_eq!(cpu.input_state(), None, "{program:02x?}");
    }
}

#[test]
fn a_cycle_other_than_a_port_read_does_not_repeat() {
    // LD (1234H),A: before a cycle, at each fetch or read, and at the write.
    let mut board = Board::new(&[0x32, 0x34, 0x12], u64::MAX);
    let mut cpu = Z80::default();
    loop {
        for _ in 0..2 {
            let before = format!("{cpu:?}");
            assert_eq!(cpu.input_state(), None);
            assert_eq!(cpu.repeat_input(10, 1), None);
            assert_eq!(format!("{cpu:?}"), before);
            cpu.request_cycle().unwrap();
        }
        let request = cpu.request_cycle().unwrap();
        let response = board.respond(request.cycle());
        if cpu.complete_cycle(request, response).unwrap() {
            break;
        }
    }
    assert_eq!(cpu.t_states(), 13);
}

#[test]
fn an_input_does_not_repeat_past_the_end_of_time() {
    let mut cpu = Z80::default();
    let request = run_to_input(&mut cpu, &mut Board::new(POLLING[0], u64::MAX));
    let before = format!("{cpu:?}");
    let room = u64::MAX - request.completes_at();
    assert_eq!(cpu.repeat_input(room + 1, 0), None);
    assert_eq!(format!("{cpu:?}"), before);
    let last = cpu.repeat_input(room, 0).unwrap();
    assert_eq!(last.completes_at(), u64::MAX);
}

/// Runs `program` until `end` with and without skipping, and returns the
/// number of cycles performed by each.
fn compare_skipping(program: &[u8], cpu: &Z80, end: u64) -> [u32; 2] {
    let run = |skips| {
        let mut cpu = cpu.clone();
        let mut board = Board::new(program, end);
        board.skips = skips;
        cpu.run_instructions(&mut board);
        (format!("{cpu:?}"), board.performed)
    };
    let (skipped, every) = (run(true), run(false));
    assert_eq!(skipped.0, every.0, "{program:02x?} until {end}");
    [skipped.1, every.1]
}

#[test]
fn skipped_loops_end_as_if_every_pass_had_run() {
    // LD A,(0010H); OR A; JR Z,$-4 has a pass of 29 T-states and 3 fetches.
    let program = [0x3a, 0x10, 0x00, 0xb7, 0x28, 0xfa];
    for r in [0x00, 0x7e, 0x80, 0xff] {
        for end in [100, 1_000, 5_000, 20_000, 20_011] {
            let [skipped, every] = compare_skipping(&program, &cpu_with(0, 0, r), end);
            if end >= 5_000 {
                assert!(skipped * 4 < every, "{skipped} of {every} cycles");
            }
        }
    }
}

#[test]
fn a_loop_that_changes_a_register_is_never_the_same() {
    // INC BC; JR $-1
    let [skipped, every] = compare_skipping(&[0x03, 0x18, 0xfd], &cpu_with(0, 0, 0), 5_000);
    assert_eq!(skipped, every);
}

/// T-states at which a CPU reaches loop points before `end`.
fn loop_points(program: &[u8], cpu: &mut Z80, end: u64) -> Vec<u64> {
    let mut board = Board::new(program, end);
    cpu.run_instructions(&mut board);
    board.points
}

#[test]
fn only_jumps_to_the_same_or_an_earlier_address_are_loop_points() {
    // JR $
    let points = loop_points(&[0x18, 0xfe], &mut Z80::default(), 36);
    assert_eq!(points, [12, 24, 36]);
    // JR $+3; NOP; JR $-3
    let points = loop_points(&[0x18, 0x01, 0x00, 0x18, 0xfb], &mut Z80::default(), 48);
    assert_eq!(points, [24, 48]);
}

#[test]
fn a_repeating_block_instruction_is_no_loop_point() {
    // LDIR; HALT
    let mut cpu = cpu_with(0, 4, 0);
    cpu.registers.hl = 0x1000;
    cpu.registers.de = 0x2000;
    let points = loop_points(&[0xed, 0xb0, 0x76], &mut cpu, 1_000);
    assert_eq!(points, []);
    assert!(cpu.halted());
}

#[test]
fn an_interrupt_that_iff1_or_retn_can_let_in_prevents_loop_points() {
    let points = |irq, iff2| {
        let mut cpu = Z80::default();
        cpu.set_irq_line(irq);
        cpu.iff2 = iff2;
        loop_points(&[0x18, 0xfe], &mut cpu, 24)
    };
    assert_eq!(points(false, false), [12, 24]);
    assert_eq!(points(false, true), [12, 24]);
    assert_eq!(points(true, false), [12, 24]);
    assert_eq!(points(true, true), []);

    // EI; JR $: the jump runs before the interrupt.
    let mut cpu = Z80::default();
    cpu.set_irq_line(true);
    assert_eq!(loop_points(&[0xfb, 0x18, 0xfe], &mut cpu, 100), []);
    assert_eq!((cpu.t_states(), cpu.registers.pc), (16, 1));
}

#[test]
fn an_nmi_needs_a_new_edge_of_its_line() {
    let next = |cpu: &Z80| cpu.clone().request_cycle().unwrap().cycle();
    let mut board = Board::new(&[], u64::MAX);
    let mut cpu = Z80::default();
    cpu.set_nmi_line(false);
    assert_eq!(next(&cpu), BusCycle::OpcodeFetch(0));

    cpu.set_nmi_line(true);
    assert_eq!(next(&cpu), BusCycle::Internal);
    while {
        let request = cpu.request_cycle().unwrap();
        let response = board.respond(request.cycle());
        !cpu.complete_cycle(request, response).unwrap()
    } {}
    cpu.set_nmi_line(true);
    assert_eq!(next(&cpu), BusCycle::OpcodeFetch(0x66));
    cpu.set_nmi_line(false);
    assert_eq!(next(&cpu), BusCycle::OpcodeFetch(0x66));
    cpu.set_nmi_line(true);
    assert_eq!(next(&cpu), BusCycle::Internal);
}

#[test]
fn an_in_place_fetch_runs_the_instruction_unless_it_must_be_requested() {
    let run = |cpu: &mut Z80, end| cpu.try_fetch_with(&mut Board::new(&[0x3e, 0x42], end));

    let mut cpu = Z80::default();
    assert!(run(&mut cpu, 100));
    assert_eq!((cpu.registers.af >> 8, cpu.t_states()), (0x42, 7));
    assert!(cpu.at_instruction_boundary());

    // The sink declines the fetch.
    let mut cpu = Z80::default();
    assert!(!run(&mut cpu, 0));
    // An interrupt or a pending cycle comes first.
    cpu.set_nmi_line(true);
    assert!(!run(&mut cpu, 100));
    let mut cpu = Z80::default();
    cpu.iff1 = true;
    cpu.set_irq_line(true);
    assert!(!run(&mut cpu, 100));
    let mut cpu = Z80::default();
    cpu.request_cycle().unwrap();
    assert!(!run(&mut cpu, 100));
    assert_eq!(cpu.t_states(), 0);
}

#[test]
fn a_cycle_without_a_sink_stays_pending() {
    let mut cpu = Z80::default();
    assert!(!cpu.try_fetch_with(&mut NoSink));
    let request = cpu.request_cycle().unwrap();
    assert_eq!(
        cpu.complete_cycle_with(request, BusResponse::Written, &mut NoSink),
        Err(BusError::UnexpectedResponse)
    );
    assert_eq!(cpu.request_cycle(), Ok(request));
}
