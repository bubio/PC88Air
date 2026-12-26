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
