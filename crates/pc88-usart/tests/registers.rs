use pc88_time::GuestTick;
use pc88_usart::{Event, EventKind, Usart};

#[test]
fn overrun_latches_and_a_read_lowers_the_ready_line_once() {
    let mut usart = Usart::default();
    let first = GuestTick::new(12);
    let second = GuestTick::new(19);
    let read = GuestTick::new(24);
    assert_eq!(
        usart.receive(0x34, first),
        Some(Event {
            tick: first,
            kind: EventKind::ReceiveReady
        })
    );
    assert_eq!(usart.receive(0x56, second), None);
    assert_eq!(usart.status(), 0x17);
    assert_eq!(
        usart.read_data(read),
        (
            0x56,
            Some(Event {
                tick: read,
                kind: EventKind::ReceiveCleared
            })
        )
    );
    assert_eq!(usart.read_data(read), (0x56, None));
}

#[test]
fn mode_command_errors_and_internal_reset_are_distinct() {
    let mut usart = Usart::default();
    let tick = GuestTick::new(12);
    usart.write_control(0x4e, tick);
    assert_eq!(usart.mode(), Some(0x4e));
    usart.write_control(0x05, tick);
    assert!(usart.receive_enabled());
    assert_eq!(
        usart.write_data(0x12, tick),
        Some(Event {
            tick,
            kind: EventKind::Transmit(0x12)
        })
    );
    usart.receive(1, tick);
    usart.receive(2, tick);
    usart.write_control(0x15, tick);
    assert_eq!(usart.status(), 7);
    assert_eq!(
        usart.write_control(0x40, tick),
        Some(Event {
            tick,
            kind: EventKind::ReceiveCleared
        })
    );
    assert_eq!(usart.mode(), None);
    assert_eq!(usart.status(), 5);
}

#[test]
fn a_command_enables_the_receiver_and_transmitter_separately() {
    let tick = GuestTick::new(12);
    let sent = Some(Event {
        tick,
        kind: EventKind::Transmit(0x12),
    });
    for (command, receives, transmits) in [
        (0x00, false, None),
        (0x01, false, sent),
        (0x04, true, None),
        (0x05, true, sent),
    ] {
        let mut usart = Usart::default();
        usart.write_control(0x4e, tick);
        assert!(!usart.receive_enabled());
        usart.write_control(command, tick);
        assert_eq!(usart.receive_enabled(), receives, "{command:02x}");
        assert_eq!(usart.write_data(0x12, tick), transmits, "{command:02x}");
    }
}

#[test]
fn errors_stay_until_a_command_resets_them() {
    let mut usart = Usart::default();
    let tick = GuestTick::new(12);
    usart.write_control(0x4e, tick);
    usart.receive(1, tick);
    usart.receive(2, tick);
    usart.write_control(0x05, tick);
    assert_eq!(usart.status(), 0x17);
    usart.write_control(0x15, tick);
    assert_eq!(usart.status(), 0x07);
}

#[test]
fn transmitting_leaves_a_received_byte_ready() {
    let mut usart = Usart::default();
    let tick = GuestTick::new(12);
    usart.receive(0x34, tick);
    usart.write_data(0x12, tick);
    assert_eq!(usart.status(), 0x07);
}

#[test]
fn an_internal_reset_reports_no_event_without_a_received_byte() {
    let mut usart = Usart::default();
    let tick = GuestTick::new(12);
    // The first byte is the mode, even with the reset bit set.
    assert_eq!(usart.write_control(0x40, tick), None);
    assert_eq!(usart.mode(), Some(0x40));
    assert_eq!(usart.write_control(0x40, tick), None);
    assert_eq!(usart.mode(), None);
}
