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
