//! `run_registers` must leave the CPU where the ordinary cycle path does.

use pc88_z80::bus::{BusCycle, BusResponse};
use pc88_z80::{PolledPort, Z80};

const PORT: u8 = 0x40;

fn reader(program: &[u8]) -> impl Fn(u16) -> u8 + '_ {
    // HALT ends a block.
    |address| program.get(usize::from(address)).copied().unwrap_or(0x76)
}

/// Runs whole instructions through the cycle path until `end`.
fn run_cycles(cpu: &mut Z80, program: &[u8], value: u8, end: u64) {
    while cpu.t_states() < end {
        let request = cpu.request_cycle().unwrap();
        let response = match request.cycle() {
            BusCycle::OpcodeFetch(at) | BusCycle::MemoryRead(at) => {
                BusResponse::Read(reader(program)(at))
            }
            BusCycle::IoRead(_) => BusResponse::Read(value),
            _ => BusResponse::Written,
        };
        cpu.complete_cycle(request, response).unwrap();
    }
}

fn polled(value: u8, until: u64) -> PolledPort {
    PolledPort {
        port: PORT,
        value,
        until,
        reads: 0,
    }
}

#[test]
fn a_block_runs_until_a_jump_might_not_fit() {
    for (limit, end) in [(11, 0), (12, 4), (15, 4), (16, 8), (100, 92)] {
        let mut cpu = Z80::default();
        let mut steps = Vec::new();
        assert_eq!(cpu.run_registers(limit, |_| 0, |t| steps.push(t)), None);
        assert_eq!(cpu.t_states(), end, "limit {limit}");
        let expected: Vec<_> = (1..=end / 4).map(|step| step * 4).collect();
        assert_eq!(steps, expected);
    }
}

#[test]
fn a_block_does_not_start_when_something_else_comes_first() {
    let mut pending = Z80::default();
    pending.request_cycle().unwrap();
    let mut halted = Z80::default();
    run_cycles(&mut halted, &[0x76], 0, 4);
    assert!(halted.halted());
    let mut nmi = Z80::default();
    nmi.set_nmi_line(true);
    let mut irq = Z80::default();
    irq.set_irq_line(true);
    for mut cpu in [pending, halted, nmi, irq] {
        let before = format!("{cpu:?}");
        let end = cpu.run_registers(100, |_| 0, |_| panic!("no cycle runs"));
        assert_eq!(end, None);
        assert_eq!(format!("{cpu:?}"), before);
    }
}

#[test]
fn a_port_read_stops_the_block_at_its_request() {
    // NOP; IN A,(40H)
    let mut cpu = Z80::default();
    let mut steps = Vec::new();
    let start = cpu.run_registers(100, reader(&[0x00, 0xdb, PORT]), |t| steps.push(t));
    assert_eq!(start, Some(4));
    assert_eq!(steps, [4, 8, 11]);
    let request = cpu.request_cycle().unwrap();
    assert_eq!(request.cycle(), BusCycle::IoRead(PORT.into()));
    assert_eq!((request.started_at(), request.completes_at()), (11, 15));
}

#[test]
fn a_poll_is_read_only_while_its_value_holds() {
    // NOP; IN A,(40H): the read ends at 15.
    let program = [0x00, 0xdb, PORT];
    for (until, start, expected) in [
        (15, Some(4), &[4, 8, 11][..]),
        (16, None, &[4, 8, 11, 15][..]),
    ] {
        let mut cpu = Z80::default();
        let mut steps = Vec::new();
        let mut poll = polled(0x5a, until);
        let result = cpu.run_registers_polling(100, reader(&program), |t| steps.push(t), &mut poll);
        assert_eq!(result, start, "until {until}");
        assert_eq!(steps, expected);
        assert_eq!(poll.reads, u32::from(start.is_none()));
    }
}

#[test]
fn a_poll_answers_only_its_own_port() {
    let mut cpu = Z80::default();
    let program = [0xdb, PORT + 1];
    let mut poll = polled(0x5a, u64::MAX);
    let start = cpu.run_registers_polling(100, reader(&program), |_| {}, &mut poll);
    assert_eq!((start, poll.reads), (Some(0), 0));
}

/// Runs `program` with every register pair at `pair` and compares it with the
/// cycle path at several limits. A wrong skip ends in another state.
fn compare_with_cycles(program: &[u8], pair: u16) {
    for limit in [500, 5_000, 50_000] {
        let mut cpu = Z80::default();
        cpu.registers.bc = pair;
        cpu.registers.de = pair;
        cpu.registers.hl = pair;
        let mut reference = cpu.clone();
        let mut poll = polled(0, u64::MAX);
        let start = cpu.run_registers_polling(limit, reader(program), |_| {}, &mut poll);
        assert_eq!(start, None);
        run_cycles(&mut reference, program, 0, cpu.t_states());
        assert_eq!(cpu.t_states(), reference.t_states());
        assert_eq!(cpu.registers, reference.registers, "{program:02x?}");
    }
}

#[test]
fn a_counter_that_is_also_raised_can_reach_zero_within_a_pass() {
    // DEC r; DEC r; JR Z,out; INC twice; DEC r; JR $-7: leaves with r at 0,
    // which the values at the end of each pass never show.
    for (dec, inc) in [
        (0x05, 0x04), // B
        (0x0d, 0x0c), // C
        (0x15, 0x14), // D
        (0x1d, 0x1c), // E
        (0x25, 0x24), // H
        (0x2d, 0x2c), // L
        (0x0d, 0x03), // C, INC BC
        (0x1d, 0x13), // E, INC DE
        (0x2d, 0x23), // L, INC HL
    ] {
        let program = [dec, dec, 0x28, 0x05, inc, inc, dec, 0x18, 0xf7];
        compare_with_cycles(&program, 0x6060);
    }
}

#[test]
fn a_carry_that_differs_between_passes_prevents_a_skip() {
    // Each pass flips the carry by another path:
    // L: JR C,X; CP FFH; JR Y; X: OR A; Y: DEC B; JR NZ,L
    let program = [0x38, 0x04, 0xfe, 0xff, 0x18, 0x01, 0xb7, 0x05, 0x20, 0xf6];
    compare_with_cycles(&program, 0x6060);
}
