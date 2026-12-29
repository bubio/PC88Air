use pc88_irq::{InterruptController, Source};

#[test]
fn acknowledgement_blocks_other_pending_levels_until_software_reenables_them() {
    let mut irq = InterruptController::default();
    irq.write_mask(7);
    irq.request(Source::PeriodicClock);
    irq.request(Source::VerticalRetrace);
    irq.request(Source::ReceiveReady);
    assert_eq!(irq.selected(), Some(Source::ReceiveReady));
    assert_eq!(irq.acknowledge(), Some(0));
    assert_eq!(irq.selected(), None);
    irq.write_control(2);
    assert_eq!(irq.acknowledge(), Some(2));
    irq.write_control(2);
    assert_eq!(irq.selected(), None);
    irq.write_control(8);
    assert_eq!(irq.acknowledge(), Some(4));
}

#[test]
fn masking_clock_sources_clears_their_latches() {
    let mut irq = InterruptController::default();
    irq.request(Source::PeriodicClock);
    irq.write_mask(1);
    assert_eq!(irq.selected(), None);
    irq.request(Source::PeriodicClock);
    assert_eq!(irq.selected(), Some(Source::PeriodicClock));
    irq.write_mask(0);
    irq.write_mask(1);
    assert_eq!(irq.selected(), None);
}

#[test]
fn port_e6_enables_exactly_the_sources_whose_bits_are_set() {
    const BITS: [(u8, Source); 3] = [
        (1, Source::PeriodicClock),
        (2, Source::VerticalRetrace),
        (4, Source::ReceiveReady),
    ];
    for value in 0..8 {
        for (bit, source) in BITS {
            let mut irq = InterruptController::default();
            irq.write_mask(7);
            irq.write_mask(value);
            irq.request(source);
            let expected = (value & bit != 0).then_some(source);
            assert_eq!(irq.selected(), expected, "E6={value} {source:?}");
        }
    }
}

#[test]
fn sound_mask_hides_a_latched_timer_until_unmasked_or_released() {
    let mut irq = InterruptController::default();
    irq.set_sound_masked(false);
    irq.request(Source::SoundTimer);
    irq.set_sound_masked(true);
    assert_eq!(irq.selected(), None);
    irq.write_mask(7);
    irq.set_sound_masked(false);
    assert_eq!(irq.selected(), Some(Source::SoundTimer));
    irq.clear(Source::SoundTimer);
    assert_eq!(irq.selected(), None);
}

#[test]
fn the_sound_mask_starts_set_and_reads_back_whatever_port_e6_enables() {
    let mut irq = InterruptController::default();
    assert!(irq.sound_masked());
    for masked in [false, true, false] {
        irq.set_sound_masked(masked);
        for enables in [0, 7] {
            irq.write_mask(enables);
            assert_eq!(irq.sound_masked(), masked, "E6={enables}");
        }
    }
}
