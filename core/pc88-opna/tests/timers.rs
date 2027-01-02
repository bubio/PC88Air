use pc88_opna::{Bank, IrqEdge, Opna, SoundChip};
use pc88_time::ClockRatio;
use std::num::NonZeroU64;

fn write(chip: &mut Opna, bank: Bank, address: u8, value: u8) -> Option<IrqEdge> {
    chip.select_address(bank, address);
    chip.write_data(bank, value)
}

#[test]
fn timer_a_uses_the_same_reference_deadline_in_both_clock_modes() {
    for scale in [1, 2] {
        let mut opna = Opna::new(ClockRatio::new(1, NonZeroU64::new(scale).unwrap()));
        write(&mut opna, Bank::Main, 0x24, 0xff);
        write(&mut opna, Bank::Main, 0x25, 3);
        write(&mut opna, Bank::Main, 0x27, 5);
        assert_eq!(opna.advance_ticks(72 * scale - 1), Ok(None));
        assert_eq!(opna.read_status(Bank::Main), 0);
        assert_eq!(opna.advance_ticks(1), Ok(Some(IrqEdge::Asserted)));
        assert_eq!(opna.read_status(Bank::Main), 1);
        assert_eq!(
            write(&mut opna, Bank::Main, 0x27, 0x15),
            Some(IrqEdge::Cleared)
        );
        assert!(!opna.irq());
    }
}

#[test]
fn extended_timer_masks_clear_flags_without_stopping_the_counters() {
    for scale in [1, 2] {
        for (period, control, flag) in [(72, 0x05, 1), (1152, 0x0a, 2)] {
            let mut opna = Opna::new(ClockRatio::new(1, NonZeroU64::new(scale).unwrap()));
            write(&mut opna, Bank::Main, 0x24, 0xff);
            write(&mut opna, Bank::Main, 0x25, 3);
            write(&mut opna, Bank::Main, 0x26, 0xff);
            write(&mut opna, Bank::Main, 0x27, control);
            let period = period * scale;
            assert_eq!(opna.advance_ticks(period - 1), Ok(None));
            assert_eq!(opna.advance_ticks(1), Ok(Some(IrqEdge::Asserted)));
            for bank in [Bank::Main, Bank::Extended] {
                assert_eq!(opna.read_status(bank) & 3, flag);
            }
            assert_eq!(
                write(&mut opna, Bank::Extended, 0x10, flag),
                Some(IrqEdge::Cleared)
            );
            assert_eq!(opna.read_status(Bank::Main) & 3, 0);
            assert_eq!(opna.advance_ticks(period + 1), Ok(None));
            assert_eq!(write(&mut opna, Bank::Extended, 0x10, 0), None);
            for bank in [Bank::Main, Bank::Extended] {
                assert_eq!(opna.read_status(bank) & 3, 0);
            }
            assert_eq!(opna.advance_ticks(period - 2), Ok(None));
            assert_eq!(opna.advance_ticks(1), Ok(Some(IrqEdge::Asserted)));
            assert_eq!(
                write(&mut opna, Bank::Main, 0x27, control | (flag << 4)),
                Some(IrqEdge::Cleared)
            );
        }
    }
}

#[test]
fn fm_busy_deadlines_follow_the_chip_clock_and_register_range() {
    for chip in [SoundChip::Ym2203, SoundChip::Ym2608] {
        for scale in [1, 2] {
            for bank in [Bank::Main, Bank::Extended] {
                if bank == Bank::Extended && chip == SoundChip::Ym2203 {
                    continue;
                }
                for (address, address_clocks, data_clocks) in [
                    (0x07, 0u64, 0u64),
                    (0x20, 0, 0),
                    (0x21, 17, 83),
                    (0x9f, 17, 83),
                    (0xa0, 17, 47),
                    (0xb6, 17, 47),
                    (0xb7, 0, 0),
                ] {
                    let mut opna =
                        Opna::with_chip(ClockRatio::new(1, NonZeroU64::new(scale).unwrap()), chip);
                    let divisor = if chip == SoundChip::Ym2608 { 2 } else { 1 };
                    opna.select_address(bank, address);
                    for (data_write, clocks) in [(false, address_clocks), (true, data_clocks)] {
                        if data_write {
                            opna.write_data(bank, 0);
                        }
                        let deadline = (clocks * scale).div_ceil(divisor);
                        let context = (chip, scale, bank, address, clocks);
                        if deadline > 0 {
                            opna.advance_ticks(deadline - 1).unwrap();
                            assert_eq!(opna.read_status(Bank::Main) & 0x80, 0x80, "{context:?}");
                            opna.advance_ticks_with_audio(1, |_| {}).unwrap();
                        }
                        assert_eq!(opna.read_status(Bank::Main) & 0x80, 0, "{context:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn both_address_latches_and_the_busy_flag_remain_independent() {
    let mut opna = Opna::new(ClockRatio::new(1, NonZeroU64::MIN));
    assert!(!opna.irq());
    write(&mut opna, Bank::Main, 0x31, 0xa5);
    write(&mut opna, Bank::Extended, 0x31, 0x5a);
    assert_eq!(opna.read_data(Bank::Main), 0xa5);
    assert_eq!(opna.read_data(Bank::Extended), 0x5a);
    assert_eq!(opna.read_status(Bank::Main), 0x80);
    assert_eq!(opna.advance_ticks(7), Ok(None));
    opna.select_address(Bank::Extended, 0xa0);
    assert_eq!(opna.advance_ticks(34), Ok(None));
    assert_eq!(opna.read_status(Bank::Main), 0x80);
    assert_eq!(opna.advance_ticks(1), Ok(None));
    assert_eq!(opna.read_status(Bank::Main), 0);
}

#[test]
fn flag_deadline_is_none_while_no_timer_runs() {
    let opna = Opna::new(ClockRatio::new(1, NonZeroU64::MIN));
    assert_eq!(opna.ticks_until_flag_change(), None);
}

#[test]
fn flag_deadline_is_the_first_tick_that_sets_a_timer_flag() {
    // The machine's 4 MHz ratio leaves a remainder after most advances.
    let machine = ClockRatio::new(4_000_000, NonZeroU64::new(7_987_248).unwrap());
    for ratio in [ClockRatio::new(1, NonZeroU64::new(2).unwrap()), machine] {
        // Timer A alone, then timer B alone, each with its flag enabled.
        for (control, flag) in [(0x05, 1), (0x0a, 2)] {
            for lead in [0, 1, 333] {
                let mut opna = Opna::new(ratio);
                write(&mut opna, Bank::Main, 0x24, 0xfe);
                write(&mut opna, Bank::Main, 0x26, 0xfc);
                write(&mut opna, Bank::Main, 0x27, control);
                opna.advance_ticks(lead).unwrap();
                let deadline = opna.ticks_until_flag_change().unwrap();
                let context = (ratio, control, lead, deadline);
                opna.advance_ticks(deadline - 1).unwrap();
                assert_eq!(opna.read_status(Bank::Main) & flag, 0, "{context:?}");
                opna.advance_ticks(1).unwrap();
                assert_eq!(opna.read_status(Bank::Main) & flag, flag, "{context:?}");
            }
        }
    }
}

#[test]
fn a_prescaler_change_scales_the_rest_of_a_running_timer() {
    // Timer A counts 4 x 72 cycles. Halfway, 2EH halves and 2FH thirds them.
    for (select, rest) in [(0x2d, 144), (0x2e, 72), (0x2f, 48)] {
        let mut opna = Opna::new(ClockRatio::new(1, NonZeroU64::MIN));
        write(&mut opna, Bank::Main, 0x24, 0xff);
        write(&mut opna, Bank::Main, 0x25, 0);
        write(&mut opna, Bank::Main, 0x27, 5);
        assert_eq!(opna.advance_ticks(144), Ok(None));
        opna.select_address(Bank::Main, select);
        assert_eq!(opna.advance_ticks(rest - 1), Ok(None), "{select:02x}");
        assert_eq!(opna.advance_ticks(1), Ok(Some(IrqEdge::Asserted)));
    }
}

#[test]
fn the_flag_control_masks_only_the_named_timer() {
    let mut opna = Opna::new(ClockRatio::new(1, NonZeroU64::MIN));
    write(&mut opna, Bank::Main, 0x24, 0xff);
    write(&mut opna, Bank::Main, 0x25, 3);
    write(&mut opna, Bank::Main, 0x27, 5);
    assert_eq!(opna.advance_ticks(72), Ok(Some(IrqEdge::Asserted)));
    assert!(opna.irq());
    // Mask timer B.
    assert_eq!(write(&mut opna, Bank::Extended, 0x10, 2), None);
    assert_eq!(opna.read_status(Bank::Main) & 3, 1);
    assert!(opna.irq());
    assert_eq!(
        write(&mut opna, Bank::Extended, 0x10, 1),
        Some(IrqEdge::Cleared)
    );
    assert!(!opna.irq());
}

#[test]
fn the_status_is_stable_once_busy_ends() {
    let mut opna = Opna::new(ClockRatio::new(1, NonZeroU64::MIN));
    assert!(opna.status_is_stable());
    write(&mut opna, Bank::Main, 0x30, 0);
    // 83 clocks at 8 MHz.
    opna.advance_ticks(41).unwrap();
    assert!(!opna.status_is_stable());
    opna.advance_ticks(1).unwrap();
    assert!(opna.status_is_stable());
}

#[test]
fn reads_return_ssg_registers_idle_ports_and_the_device_id() {
    for (chip, id) in [(SoundChip::Ym2203, 0xff), (SoundChip::Ym2608, 1)] {
        let mut opna = Opna::with_chip(ClockRatio::new(1, NonZeroU64::MIN), chip);
        for (address, expected) in [(0x0d, 0x5a), (0x0e, 0xff), (0x0f, 0xff), (0xff, id)] {
            write(&mut opna, Bank::Main, address, 0x5a);
            assert_eq!(opna.read_data(Bank::Main), expected, "{chip:?} {address:x}");
        }
    }
    let mut opn = Opna::with_chip(ClockRatio::new(1, NonZeroU64::MIN), SoundChip::Ym2203);
    write(&mut opn, Bank::Main, 0x10, 0x5a);
    assert_eq!(opn.read_data(Bank::Main), 0xff);
}

#[test]
fn a_running_timer_takes_a_new_period_from_its_next_overflow() {
    // Both a longer and a shorter period than the one in progress.
    for (address, enable, tick) in [(0x24, 5, 4 * 72), (0x26, 10, 16 * 72)] {
        for (first, second) in [(2, 5), (5, 2)] {
            let mut opna = Opna::new(ClockRatio::new(1, NonZeroU64::MIN));
            write(&mut opna, Bank::Main, address, (256 - first) as u8);
            write(&mut opna, Bank::Main, 0x27, enable);
            assert_eq!(opna.advance_ticks(tick), Ok(None));
            write(&mut opna, Bank::Main, address, (256 - second) as u8);
            assert_eq!(
                opna.ticks_until_flag_change(),
                Some((first - 1) * tick),
                "{address:x} {first} {second}"
            );
            for period in [first - 1, second, second] {
                assert_eq!(opna.advance_ticks(period * tick - 1), Ok(None));
                assert_eq!(opna.advance_ticks(1), Ok(Some(IrqEdge::Asserted)));
                write(&mut opna, Bank::Main, 0x27, enable | 0x30);
            }
        }
    }
}
