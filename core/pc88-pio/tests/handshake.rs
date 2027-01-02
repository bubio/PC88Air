use pc88_pio::{Pio, Port, Side};

#[test]
fn data_crosses_from_main_b_to_sub_a_in_access_order() {
    let mut pio = Pio::default();
    assert_eq!(pio.read(Side::Sub, Port::A).value, 0);
    let written = pio.write(Side::Main, Port::B, 0xa5);
    assert!(pio.pending(Side::Main, Port::B));
    let read = pio.read(Side::Sub, Port::A);
    assert!(written.write && !read.write);
    assert_eq!((written.value, read.value), (0xa5, 0xa5));
    assert!(!pio.pending(Side::Main, Port::B));
}

#[test]
fn c_nibbles_are_cross_wired_and_bsr_updates_one_bit() {
    let mut pio = Pio::default();
    pio.write(Side::Main, Port::C, 0xa4);
    pio.write(Side::Main, Port::Control, 0x01);
    let first = pio.read(Side::Sub, Port::C);
    assert_eq!(first.value, 0x5a);
    assert!(first.poll_boundary);
    assert!(!pio.read(Side::Sub, Port::C).poll_boundary);
}

#[test]
fn falling_mode_one_acknowledge_restores_output_buffer_ready() {
    let mut pio = Pio::default();
    pio.write(Side::Sub, Port::Control, 0x94);
    assert_eq!(pio.read(Side::Sub, Port::C).value & 2, 2);
    pio.write(Side::Sub, Port::B, 0xa5);
    assert_eq!(pio.read(Side::Sub, Port::C).value & 2, 0);
    pio.write(Side::Main, Port::C, 0x40);
    pio.write(Side::Main, Port::C, 0);
    assert_eq!(pio.read(Side::Sub, Port::C).value & 2, 2);
    assert_eq!(pio.read(Side::Main, Port::A).value, 0xa5);
}

/// Each side with its peer. The wiring is the same both ways.
const SIDES: [(Side, Side); 2] = [(Side::Main, Side::Sub), (Side::Sub, Side::Main)];

/// Sets or clears one bit of port C through the control port.
fn set_bit(pio: &mut Pio, side: Side, bit: u8, high: bool) {
    pio.write(side, Port::Control, bit << 1 | u8::from(high));
}

#[test]
fn the_control_word_chooses_the_direction_of_each_port() {
    for (side, peer) in SIDES {
        for inputs in 0..16 {
            let [a, b, c_high, c_low] = [0x10, 0x02, 0x08, 0x01];
            let control = [a, b, c_high, c_low]
                .into_iter()
                .enumerate()
                .filter(|(index, _)| inputs & (1 << index) != 0)
                .fold(0x80, |control, (_, bit)| control | bit);
            let mut pio = Pio::default();
            pio.write(side, Port::Control, control);
            for (at, port, value) in [
                (peer, Port::A, 0x12),
                (peer, Port::B, 0x34),
                (peer, Port::C, 0x56),
                (side, Port::A, 0x9a),
                (side, Port::B, 0xbc),
                (side, Port::C, 0xde),
            ] {
                pio.write(at, port, value);
            }
            let pick = |bit, input, output| if control & bit != 0 { input } else { output };
            // An input shows the peer's other port, or its other half of C.
            assert_eq!(pio.read(side, Port::A).value, pick(a, 0x34, 0x9a));
            assert_eq!(pio.read(side, Port::B).value, pick(b, 0x12, 0xbc));
            assert_eq!(
                pio.read(side, Port::C).value,
                pick(c_high, 0x60, 0xd0) | pick(c_low, 0x05, 0x0e),
                "{control:02x}"
            );
            // Only reading an input takes the peer's byte.
            assert_eq!(pio.pending(peer, Port::B), control & a == 0);
            assert_eq!(pio.pending(peer, Port::A), control & b == 0);
        }
    }
}

#[test]
fn the_control_port_sets_and_clears_each_bit_of_c() {
    for (side, _) in SIDES {
        let mut pio = Pio::default();
        pio.write(side, Port::Control, 0x80);
        for bit in 0..8 {
            pio.write(side, Port::C, 0);
            set_bit(&mut pio, side, bit, true);
            assert_eq!(pio.status(side), 1 << bit);
            pio.write(side, Port::C, 0xff);
            set_bit(&mut pio, side, bit, false);
            assert_eq!(pio.status(side), !(1 << bit));
        }
    }
}

#[test]
fn mode_zero_transfers_leave_port_c_alone() {
    for (side, peer) in SIDES {
        let mut pio = Pio::default();
        pio.write(side, Port::Control, 0x80);
        assert_eq!(pio.status(side), 0);
        for level in [0xff, 0] {
            pio.write(side, Port::C, level);
            for port in [Port::A, Port::B] {
                pio.write(side, port, 0x5a);
                pio.read(side, port);
            }
            for peer_level in [0xff, 0] {
                pio.write(peer, Port::C, peer_level);
                assert_eq!(pio.status(side), level);
            }
        }
    }
}

/// One port in a strobed mode, with the bits of C that it uses.
struct Strobed {
    control: u8,
    port: Port,
    /// Whether the CPU takes a byte from the port or gives it one.
    input: bool,
    /// C after the control word.
    idle: u8,
    /// The bit that enables the interrupt, which is also the peer's strobe or
    /// acknowledge as this side reads it.
    enable: u8,
    /// The buffer flag that the peer's falling edge raises.
    flag: u8,
    interrupt: u8,
}

const STROBED: [Strobed; 6] = [
    Strobed {
        control: 0xb0,
        port: Port::A,
        input: true,
        idle: 0x80,
        enable: 0x10,
        flag: 0x20,
        interrupt: 0x08,
    },
    Strobed {
        control: 0xa0,
        port: Port::A,
        input: false,
        idle: 0x80,
        enable: 0x40,
        flag: 0x80,
        interrupt: 0x08,
    },
    // Mode 2 does both on port A.
    Strobed {
        control: 0xc0,
        port: Port::A,
        input: true,
        idle: 0x80,
        enable: 0x10,
        flag: 0x20,
        interrupt: 0x08,
    },
    Strobed {
        control: 0xc0,
        port: Port::A,
        input: false,
        idle: 0x80,
        enable: 0x40,
        flag: 0x80,
        interrupt: 0x08,
    },
    Strobed {
        control: 0x86,
        port: Port::B,
        input: true,
        idle: 0x00,
        enable: 0x04,
        flag: 0x02,
        interrupt: 0x01,
    },
    Strobed {
        control: 0x84,
        port: Port::B,
        input: false,
        idle: 0x02,
        enable: 0x04,
        flag: 0x02,
        interrupt: 0x01,
    },
];

impl Strobed {
    fn access(&self, pio: &mut Pio, side: Side) {
        if self.input {
            pio.read(side, self.port);
        } else {
            pio.write(side, self.port, 0x5a);
        }
    }

    fn other_port(&self) -> Port {
        if self.port == Port::A {
            Port::B
        } else {
            Port::A
        }
    }
}

#[test]
fn a_strobed_port_flags_its_buffer_and_interrupts_when_enabled() {
    for (side, peer) in SIDES {
        for port in &STROBED {
            for enabled in [true, false] {
                let context = format!("{side:?} {:02x} {enabled}", port.control);
                let enable = if enabled { port.enable } else { 0 };
                let interrupt = if enabled { port.interrupt } else { 0 };
                let mut pio = Pio::default();
                pio.write(side, Port::Control, port.control);
                assert_eq!(pio.status(side), port.idle, "{context}");
                let base = port.idle & !port.flag | enable;
                pio.write(side, Port::C, base);

                pio.write(peer, Port::C, port.enable.rotate_left(4));
                assert_eq!(pio.status(side), base | interrupt, "{context}");
                pio.write(peer, Port::C, 0);
                let full = base | interrupt | port.flag;
                assert_eq!(pio.status(side), full, "{context}");

                // The other port, in mode 0, has no part in the handshake.
                pio.read(side, port.other_port());
                pio.write(side, port.other_port(), 0xa5);
                assert_eq!(pio.status(side), full, "{context}");

                port.access(&mut pio, side);
                assert_eq!(pio.status(side), base, "{context}");
            }
        }
    }
}

#[test]
fn an_access_clears_the_interrupt_only_while_it_is_enabled() {
    for (side, _) in SIDES {
        for port in &STROBED {
            let mut pio = Pio::default();
            pio.write(side, Port::Control, port.control);
            pio.write(side, Port::C, port.flag | port.interrupt);
            port.access(&mut pio, side);
            assert_eq!(pio.status(side), port.interrupt, "{:02x}", port.control);
            pio.write(side, Port::C, port.flag | port.interrupt | port.enable);
            port.access(&mut pio, side);
            assert_eq!(pio.status(side), port.enable, "{:02x}", port.control);
        }
    }
}

#[test]
fn mode_two_reads_the_peer_where_mode_one_output_reads_itself() {
    for (side, peer) in SIDES {
        for (control, expected) in [(0xa0, 0x9a), (0xc0, 0x34)] {
            let mut pio = Pio::default();
            pio.write(side, Port::Control, control);
            pio.write(peer, Port::B, 0x34);
            pio.write(side, Port::A, 0x9a);
            assert_eq!(pio.read(side, Port::A).value, expected);
        }
    }
}

#[test]
fn a_strobed_output_drives_the_strobed_input_it_is_wired_to() {
    for (sender, receiver) in SIDES {
        let mut pio = Pio::default();
        pio.write(sender, Port::Control, 0x84);
        set_bit(&mut pio, sender, 2, true);
        pio.write(receiver, Port::Control, 0xb0);
        set_bit(&mut pio, receiver, 4, true);
        assert_eq!((pio.status(sender), pio.status(receiver)), (0x06, 0x90));

        // The sender's interrupt output is the receiver's strobe.
        set_bit(&mut pio, receiver, 6, true);
        assert_eq!((pio.status(sender), pio.status(receiver)), (0x07, 0xd8));
        pio.write(sender, Port::B, 0x5a);
        assert_eq!((pio.status(sender), pio.status(receiver)), (0x04, 0xf8));
        assert_eq!(pio.read(receiver, Port::A).value, 0x5a);
        assert_eq!((pio.status(sender), pio.status(receiver)), (0x04, 0xd0));
    }
}

#[test]
fn port_c_reads_alternate_the_poll_boundary_of_their_own_side() {
    for (side, peer) in SIDES {
        let mut pio = Pio::default();
        for expected in [true, false, true] {
            assert_eq!(pio.at_poll_boundary(side), expected);
            assert_eq!(pio.read(side, Port::C).poll_boundary, expected);
        }
        assert!(pio.at_poll_boundary(peer));
        pio.set_poll_boundary(side, true);
        assert!(pio.read(side, Port::C).poll_boundary);
        // A control word starts over.
        pio.write(side, Port::Control, 0x80);
        assert!(pio.at_poll_boundary(side));
    }
}

#[test]
fn a_reset_returns_every_port_to_a_quiet_input() {
    let mut pio = Pio::default();
    for (side, _) in SIDES {
        pio.write(side, Port::Control, 0xa4);
        for port in [Port::A, Port::B, Port::C] {
            pio.write(side, port, 0xff);
        }
        pio.read(side, Port::C);
    }
    pio.reset();
    for (side, peer) in SIDES {
        assert!(pio.at_poll_boundary(side));
        for port in [Port::A, Port::B] {
            assert!(!pio.pending(side, port));
            assert_eq!(pio.read(side, port).value, 0);
        }
        assert_eq!(pio.status(side), 0);
        pio.write(peer, Port::C, 0x12);
        assert_eq!(pio.status(side), 0x21);
        pio.write(peer, Port::C, 0);
    }
}
