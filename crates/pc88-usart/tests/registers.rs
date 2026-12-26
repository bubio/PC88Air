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
