use pc88_z80::bus::{BusCycle, BusError, BusRequest, BusResponse};
use pc88_z80::{InterruptMode, Z80};

struct Board {
    cpu: Z80,
    memory: Vec<u8>,
    ports: Vec<(u16, u8)>,
    trace: Vec<BusRequest>,
    vector: u8,
}

impl Board {
    fn new(program: &[u8]) -> Self {
        let mut memory = vec![0; 0x10000];
        memory[..program.len()].copy_from_slice(program);
        Self {
            cpu: Z80::default(),
            memory,
            ports: Vec::new(),
            trace: Vec::new(),
            vector: 0xff,
        }
    }

    fn commit(&mut self, request: BusRequest) -> bool {
        let response = match request.cycle() {
            BusCycle::OpcodeFetch(address) | BusCycle::MemoryRead(address) => {
                BusResponse::Read(self.memory[usize::from(address)])
            }
            BusCycle::MemoryWrite { address, value } => {
                self.memory[usize::from(address)] = value;
                BusResponse::Written
            }
            BusCycle::IoRead(_) => BusResponse::Read(0x81),
            BusCycle::IoWrite { port, value } => {
                self.ports.push((port, value));
                BusResponse::Written
            }
            BusCycle::InterruptAcknowledge => BusResponse::Read(self.vector),
            BusCycle::Internal => BusResponse::Written,
        };
        self.trace.push(request);
        self.cpu.complete_cycle(request, response).unwrap()
    }

    fn execute(&mut self) -> u64 {
        let start = self.cpu.t_states();
        for _ in 0..32 {
            let request = self.cpu.request_cycle().unwrap();
            if self.commit(request) {
                return self.cpu.t_states() - start;
            }
        }
        panic!("instruction did not finish");
    }
}

#[test]
fn alu_and_relative_branch_use_documented_flags_and_timing() {
    let mut board = Board::new(&[0x3e, 0x7f, 0xc6, 1, 0x20, 2, 0, 0, 0]);
    assert_eq!(board.execute(), 7);
    assert_eq!(board.execute(), 7);
    assert_eq!(board.cpu.registers.af, 0x8094);
    assert_eq!(board.execute(), 12);
    assert_eq!(board.cpu.registers.pc, 8);
}

#[test]
fn wait_on_a_write_keeps_one_bus_commit_and_pauses_mid_instruction() {
    let mut board = Board::new(&[0x32, 0x34, 0x12]);
    board.cpu.registers.af = 0x5a00;
    for _ in 0..3 {
        let request = board.cpu.request_cycle().unwrap();
        assert!(!board.commit(request));
    }
    let write = board.cpu.request_cycle().unwrap();
    assert_eq!(
        write.cycle(),
        BusCycle::MemoryWrite {
            address: 0x1234,
            value: 0x5a
        }
    );
    let delayed = board.cpu.defer_cycle(write, 5).unwrap();
    assert_eq!(board.cpu.request_cycle(), Ok(delayed));
    assert_eq!(
        board.cpu.complete_cycle(write, BusResponse::Written),
        Err(BusError::StaleRequest)
    );
    assert_eq!(board.memory[0x1234], 0);
    assert!(board.commit(delayed));
    assert_eq!(
        board.cpu.complete_cycle(delayed, BusResponse::Written),
        Err(BusError::StaleRequest)
    );
    assert_eq!(board.memory[0x1234], 0x5a);
    assert_eq!(board.cpu.t_states(), 18);
    assert_eq!(
        board
            .trace
            .iter()
            .filter(|cycle| cycle.cycle() == write.cycle())
            .count(),
        1
    );
}

#[test]
fn indexed_cb_copies_the_rotated_byte_and_uses_two_m1_cycles() {
    let mut board = Board::new(&[0xdd, 0xcb, 0xfe, 0x00]);
    board.cpu.registers.ix = 0x1202;
    board.memory[0x1200] = 0x81;
    assert_eq!(board.execute(), 23);
    assert_eq!(board.memory[0x1200], 3);
    assert_eq!(board.cpu.registers.bc >> 8, 3);
    assert_eq!(board.cpu.registers.r, 2);
    assert_eq!(board.cpu.registers.af as u8, 5);
}

#[test]
fn ei_defers_irq_through_halt_then_im2_fetches_the_vector() {
    let mut board = Board::new(&[0xed, 0x5e, 0xfb, 0x76]);
    board.vector = 0x20;
    board.cpu.registers.i = 0x41;
    board.memory[0x4120..=0x4121].copy_from_slice(&[0x34, 0x12]);
    assert_eq!(board.execute(), 8);
    assert_eq!(board.execute(), 4);
    board.cpu.set_irq_line(true);
    assert_eq!(board.execute(), 4);
    assert!(board.cpu.halted());
    assert_eq!(board.execute(), 19);
    assert!(!board.cpu.halted());
    assert_eq!(board.cpu.registers.pc, 0x1234);
    assert_eq!(&board.memory[0xfffd..=0xfffe], &[4, 0]);
}

#[test]
fn halt_refreshes_without_advancing_and_nmi_retn_restores_iff1() {
    let mut board = Board::new(&[0x76, 0x3e, 0x42]);
    board.cpu.iff1 = true;
    board.cpu.iff2 = true;
    board.cpu.registers.r = 0xfe;
    board.memory[0x66..=0x67].copy_from_slice(&[0xed, 0x45]);
    assert_eq!(board.execute(), 4);
    assert_eq!(board.execute(), 4);
    assert_eq!(board.cpu.registers.r, 0x80);
    assert_eq!(board.cpu.registers.pc, 1);
    assert_eq!(
        board.trace.last().unwrap().cycle(),
        BusCycle::OpcodeFetch(1)
    );
    board.cpu.set_nmi_line(true);
    assert_eq!(board.execute(), 11);
    assert!(!board.cpu.halted());
    assert!(!board.cpu.iff1);
    assert!(board.cpu.iff2);
    assert_eq!(board.cpu.registers.pc, 0x66);
    assert_eq!(board.execute(), 14);
    assert!(board.cpu.iff1);
    assert_eq!(board.cpu.registers.pc, 1);
    assert_eq!(board.execute(), 7);
    assert_eq!(board.cpu.registers.af >> 8, 0x42);
}

#[test]
fn mode_zero_executes_the_bus_opcode_and_mode_one_ignores_it() {
    for (mode, cycles, target) in [
        (InterruptMode::Mode0, 13, 0x08),
        (InterruptMode::Mode1, 13, 0x38),
    ] {
        let mut board = Board::new(&[]);
        board.cpu.interrupt_mode = mode;
        board.cpu.registers.pc = 0x1234;
        board.cpu.iff1 = true;
        board.cpu.iff2 = true;
        board.vector = 0xcf;
        board.cpu.set_irq_line(true);
        assert_eq!(board.execute(), cycles);
        assert_eq!(board.cpu.registers.pc, target);
        assert_eq!(&board.memory[0xfffd..=0xfffe], &[0x34, 0x12]);
        assert!(!board.cpu.iff1);
        assert!(!board.cpu.iff2);
    }
}

#[test]
fn mode_zero_acknowledges_a_non_rst_byte_without_running_it() {
    // A main-CPU INT3 puts 06h (`LD B,n`) on the bus.
    let mut board = Board::new(&[]);
    board.cpu.interrupt_mode = InterruptMode::Mode0;
    board.cpu.registers.pc = 0x1234;
    board.cpu.registers.bc = 0x5678;
    board.cpu.registers.sp = 0;
    board.cpu.iff1 = true;
    board.cpu.iff2 = true;
    board.vector = 0x06;
    board.cpu.set_irq_line(true);

    assert_eq!(board.execute(), 6);
    assert_eq!(
        (
            board.cpu.registers.pc,
            board.cpu.registers.bc,
            board.cpu.registers.sp
        ),
        (0x1234, 0x5678, 0)
    );
    assert!(!board.cpu.iff1 && !board.cpu.iff2);
}

#[test]
fn ldir_repeats_at_an_interruptible_boundary_then_finishes() {
    let mut board = Board::new(&[0xed, 0xb0]);
    board.cpu.registers.af = 0x0041;
    board.cpu.registers.bc = 2;
    board.cpu.registers.hl = 0x1000;
    board.cpu.registers.de = 0x2000;
    board.memory[0x1000..=0x1001].copy_from_slice(&[0x31, 0x42]);
    assert_eq!(board.execute(), 21);
    assert_eq!(board.cpu.registers.pc, 0);
    assert_eq!(board.cpu.registers.bc, 1);
    assert_eq!(board.cpu.registers.af, 0x0045);
    assert_eq!(board.execute(), 16);
    assert_eq!(board.cpu.registers.pc, 2);
    assert_eq!(board.cpu.registers.bc, 0);
    assert_eq!(board.cpu.registers.af, 0x0061);
    assert_eq!(&board.memory[0x2000..=0x2001], &[0x31, 0x42]);
}

#[test]
fn cpir_and_cpdr_stop_at_a_match_or_when_the_count_ends() {
    for (opcode, step) in [(0xb1, 1), (0xb9, -1)] {
        // The second of three bytes matches: Z, and PV for the count left.
        for (count, matches_at, flags) in [(3, 1, 0x46), (2, 1, 0x42), (2, 9, 0x02)] {
            let mut board = Board::new(&[0xed, opcode]);
            board.cpu.registers.af = 0x4200;
            board.cpu.registers.bc = count;
            board.cpu.registers.hl = 0x1000;
            let at = |pass: i16| 0x1000_u16.wrapping_add_signed(step * pass);
            board.memory[usize::from(at(matches_at))] = 0x42;
            assert_eq!(board.execute(), 21);
            assert_eq!(board.cpu.registers.pc, 0);
            assert_eq!(board.execute(), 16);
            let registers = board.cpu.registers;
            assert_eq!(registers.pc, 2);
            assert_eq!((registers.hl, registers.bc), (at(2), count - 2));
            assert_eq!(registers.af as u8 & 0xc7, flags, "ED {opcode:02x}");
        }
    }
}

#[test]
fn index_prefixes_use_the_last_register_and_preserve_hl_for_indexed_loads() {
    let mut board = Board::new(&[0xdd, 0xfd, 0x66, 0xff, 0xfd, 0x74, 1, 0xcb, 0x7c]);
    board.cpu.registers.ix = 0x1001;
    board.cpu.registers.iy = 0x2001;
    board.memory[0x1000] = 0x11;
    board.memory[0x2000] = 0xa8;
    assert_eq!(board.execute(), 23);
    assert_eq!(board.cpu.registers.hl, 0xa800);
    assert_eq!(board.cpu.registers.iy, 0x2001);
    assert_eq!(board.execute(), 19);
    assert_eq!(board.memory[0x2002], 0xa8);
    assert_eq!(board.execute(), 8);
    assert_eq!(board.cpu.registers.af as u8, 0xb8);
    assert_eq!(board.cpu.registers.r, 7);
}

#[test]
fn waited_io_preserves_the_full_port_and_rejects_the_wrong_response() {
    let mut board = Board::new(&[0xed, 0x40, 0xd3, 0xfe]);
    board.cpu.registers.bc = 0x1234;
    board.cpu.registers.af = 0x9501;
    for _ in 0..2 {
        let fetch = board.cpu.request_cycle().unwrap();
        assert!(!board.commit(fetch));
    }
    let input = board.cpu.request_cycle().unwrap();
    assert_eq!(input.cycle(), BusCycle::IoRead(0x1234));
    let delayed = board.cpu.defer_cycle(input, 3).unwrap();
    assert_eq!(
        board.cpu.complete_cycle(delayed, BusResponse::Written),
        Err(BusError::UnexpectedResponse)
    );
    assert_eq!(board.cpu.t_states(), 8);
    assert!(board.commit(delayed));
    assert_eq!(board.cpu.t_states(), 15);
    assert_eq!(board.cpu.registers.bc, 0x8134);
    assert_eq!(board.cpu.registers.af, 0x9585);
    assert_eq!(board.execute(), 11);
    assert_eq!(board.ports, vec![(0x95fe, 0x95)]);
}

#[test]
fn inir_repeat_exposes_flags_at_the_next_irq_boundary() {
    let mut board = Board::new(&[]);
    board.cpu.registers.pc = 0x7bd7;
    board.cpu.registers.bc = 0x6d9d;
    board.cpu.registers.hl = 0x13b2;
    board.cpu.interrupt_mode = InterruptMode::Mode1;
    board.cpu.iff1 = true;
    board.memory[0x7bd7..=0x7bd8].copy_from_slice(&[0xed, 0xb2]);
    assert_eq!(board.execute(), 21);
    assert_eq!(board.cpu.registers.pc, 0x7bd7);
    assert_eq!(board.cpu.registers.bc, 0x6c9d);
    assert_eq!(board.cpu.registers.hl, 0x13b3);
    assert_eq!(board.cpu.registers.af as u8, 0x2b);
    let trace: Vec<_> = board
        .trace
        .iter()
        .map(|request| (request.cycle(), request.completes_at()))
        .collect();
    assert_eq!(
        trace,
        [
            (BusCycle::OpcodeFetch(0x7bd7), 4),
            (BusCycle::OpcodeFetch(0x7bd8), 8),
            (BusCycle::Internal, 9),
            (BusCycle::IoRead(0x6d9d), 13),
            (
                BusCycle::MemoryWrite {
                    address: 0x13b2,
                    value: 0x81
                },
                16
            ),
            (BusCycle::Internal, 21),
        ],
    );
    board.cpu.set_irq_line(true);
    assert_eq!(board.execute(), 13);
    assert_eq!(board.cpu.registers.pc, 0x38);
    assert_eq!(&board.memory[0xfffd..=0xfffe], &[0xd7, 0x7b]);
    assert_eq!(board.cpu.registers.af as u8, 0x2b);
}

// Bubilator88 KNOWN_PITFALLS "Z80 実装の信頼性": ED 08 acts as EX AF,AF' like
// BubiC. あたしのぱぴぷぺぽ uses it in its PIO handshake.
#[test]
fn ed_08_exchanges_af_with_the_alternate_bank() {
    let mut board = Board::new(&[0xed, 0x08]);
    board.cpu.registers.af = 0x1234;
    board.cpu.registers.af_alt = 0x5678;
    assert_eq!(board.execute(), 8);
    assert_eq!(
        (board.cpu.registers.af, board.cpu.registers.af_alt),
        (0x5678, 0x1234)
    );
}

/// Bubilator88Core's `daa()` (KNOWN_PITFALLS "Z80 DAA の減算側フラグ").
fn reference_daa(a: u8, f: u8) -> (u8, u8) {
    let (subtract, carry, half) = (f & 0x02 != 0, f & 0x01 != 0, f & 0x10 != 0);
    let mut adjusted = i32::from(a);
    let (mut set_carry, mut set_half) = (false, false);
    if !subtract {
        if adjusted & 0x0f > 9 || half {
            set_half = adjusted & 0x0f > 9;
            adjusted += 0x06;
        }
        if adjusted > 0x9f || carry {
            set_carry = true;
            adjusted += 0x60;
        }
    } else {
        set_carry = adjusted > 0x99 || carry;
        if adjusted & 0x0f > 9 || half {
            set_half = adjusted & 0x0f < 6;
            adjusted -= 0x06;
        }
        if adjusted > 0x9f || carry {
            adjusted -= 0x60;
        }
    }
    let result = adjusted as u8;
    let flags = (f & 0x02)
        | (result & 0xa8)
        | if result == 0 { 0x40 } else { 0 }
        | if result.count_ones().is_multiple_of(2) {
            0x04
        } else {
            0
        }
        | if set_half { 0x10 } else { 0 }
        | u8::from(set_carry);
    (result, flags)
}

#[test]
fn daa_matches_bubilator88core_for_every_a_and_nhc() {
    for a in 0..=0xffu8 {
        for nhc in 0..8u8 {
            let f = (nhc & 1) | ((nhc & 2) << 3) | ((nhc & 4) >> 1);
            let mut board = Board::new(&[0x27]);
            board.cpu.registers.af = u16::from_be_bytes([a, f]);
            board.execute();
            let (result, flags) = reference_daa(a, f);
            assert_eq!(
                board.cpu.registers.af,
                u16::from_be_bytes([result, flags]),
                "A={a:02x} F={f:02x}"
            );
        }
    }
}
