use pc88_dma::Dma;

#[test]
fn text_cycle_holds_the_cpu_and_walks_through_terminal_count() {
    let mut dma = Dma::default();
    dma.write_port(0x64, 0xff);
    dma.write_port(0x64, 0xff);
    dma.write_port(0x65, 1);
    dma.write_port(0x65, 0x80);
    dma.write_port(0x68, 0x84);

    let first = dma.request_text_byte(4).unwrap();
    assert_eq!(dma.request_text_byte(5), Some(first));
    assert_eq!((first.address(), first.cpu_wait_tstates()), (0xffff, 4));
    assert!(dma.complete_text_byte(first));
    assert!(!dma.complete_text_byte(first));
    assert_eq!(dma.read_port(0x68), 0);

    let second = dma.request_text_byte(5).unwrap();
    assert_eq!((second.address(), second.cpu_wait_tstates()), (0, 5));
    assert!(dma.complete_text_byte(second));
    assert_eq!(dma.read_port(0x68), 0x14);
    assert_eq!(dma.read_port(0x68), 0x10);
    assert_eq!(dma.request_text_byte(4), None);
    dma.begin_vertical_retrace();
    assert_eq!(dma.read_port(0x68), 0);
    assert_eq!(dma.request_text_byte(4).unwrap().address(), 0xffff);
}

#[test]
fn register_readback_uses_the_shared_byte_flip_flop() {
    let mut dma = Dma::default();
    dma.write_port(0x64, 0x34);
    dma.write_port(0x64, 0x12);
    dma.write_port(0x65, 0x78);
    dma.write_port(0x65, 0x96);
    dma.write_port(0x68, 4);
    assert_eq!(dma.read_port(0x64), 0x34);
    assert_eq!(dma.read_port(0x65), 0x96);
    assert_eq!(dma.text_count(), 0x1678);
}

#[test]
fn zero_count_and_disabled_channel_do_not_request_reads() {
    let mut dma = Dma::default();
    dma.write_port(0x68, 4);
    assert_eq!(dma.request_text_byte(4), None);
    dma.write_port(0x65, 4);
    dma.write_port(0x65, 0x80);
    let pending = dma.request_text_byte(4).unwrap();
    dma.write_port(0x68, 0);
    assert_eq!(dma.request_text_byte(4), None);
    assert!(!dma.complete_text_byte(pending));
}

/// Sets channel 2 to the two-byte block at F3C8h.
fn two_byte_block(mode: u8) -> Dma {
    let mut dma = Dma::default();
    for (port, value) in [(0x64, 0xc8), (0x64, 0xf3), (0x65, 1), (0x65, 0x80)] {
        dma.write_port(port, value);
    }
    dma.write_port(0x68, mode);
    dma
}

fn transfer_byte(dma: &mut Dma) -> u16 {
    let transfer = dma.request_text_byte(0).unwrap();
    assert!(dma.complete_text_byte(transfer));
    transfer.address()
}

#[test]
fn only_auto_load_raises_update_and_leaving_it_keeps_terminal_count() {
    // (mode of the transfer, mode written afterwards, status)
    for (mode, next_mode, status) in [
        (0x04, None, 0x04),
        (0x84, None, 0x14),
        (0x84, Some(0x84), 0x14),
        (0x84, Some(0x80), 0x14),
        (0x84, Some(0x04), 0x04),
        (0x84, Some(0x00), 0x04),
    ] {
        let mut dma = two_byte_block(mode);
        transfer_byte(&mut dma);
        transfer_byte(&mut dma);
        if let Some(next_mode) = next_mode {
            dma.write_port(0x68, next_mode);
        }
        assert_eq!(
            dma.read_port(0x68),
            status,
            "{mode:02x} -> {next_mode:02x?}"
        );
    }
}

#[test]
fn only_channel_2_registers_restart_the_text_block() {
    for (port, restarts) in [
        (0x60, false),
        (0x63, false),
        (0x64, true),
        (0x65, true),
        (0x66, false),
    ] {
        let mut dma = two_byte_block(4);
        // The count's low byte is 1 and the address's is C8h.
        let value = if port == 0x65 { 1 } else { 0xc8 };
        assert_eq!(transfer_byte(&mut dma), 0xf3c8);
        let pending = dma.request_text_byte(0).unwrap();
        dma.write_port(port, value);
        assert_eq!(
            dma.complete_text_byte(pending),
            !restarts,
            "port {port:02x}"
        );
        if restarts {
            assert_eq!(transfer_byte(&mut dma), 0xf3c8);
        }
    }
}

#[test]
fn the_text_block_is_one_byte_longer_than_the_count_and_needs_the_channel() {
    let mut dma = two_byte_block(4);
    assert_eq!(dma.text_transfer_len(), Some(2));
    assert_eq!(dma.text_block(), Some((0xf3c8, 2)));
    dma.write_port(0x68, 0x80);
    assert_eq!(dma.text_transfer_len(), None);
    assert_eq!(dma.text_block(), None);
}

#[test]
fn the_remaining_addresses_shrink_until_the_block_ends() {
    let remaining = |dma: &Dma| dma.remaining_text_addresses().collect::<Vec<_>>();
    let mut dma = Dma::default();
    for (port, value) in [(0x64, 0xff), (0x64, 0xff), (0x65, 2), (0x65, 0x80)] {
        dma.write_port(port, value);
    }
    assert_eq!(remaining(&dma), []);
    dma.write_port(0x68, 0x84);
    for expected in [&[0xffff, 0, 1][..], &[0, 1], &[1]] {
        assert_eq!(remaining(&dma), expected);
        let transfer = dma.request_text_byte(4).unwrap();
        // A requested byte has not arrived yet.
        assert_eq!(remaining(&dma), expected);
        assert!(dma.complete_text_byte(transfer));
    }
    assert_eq!(remaining(&dma), []);
    dma.begin_vertical_retrace();
    assert_eq!(remaining(&dma), [0xffff, 0, 1]);
}
