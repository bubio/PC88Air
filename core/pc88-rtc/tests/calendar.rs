use pc88_rtc::{Calendar, Rtc};
use std::num::NonZeroU64;

fn fixture() -> Calendar {
    Calendar {
        year: 24,
        month: 2,
        day: 28,
        weekday: 3,
        hour: 23,
        minute: 59,
        second: 58,
    }
}

fn pulse(rtc: &mut Rtc, command: u8, data: bool) {
    rtc.set_pins(command, data, true, false);
    rtc.set_pins(command, data, false, false);
}

fn execute(rtc: &mut Rtc, command: u8) {
    rtc.set_pins(command, false, false, true);
    rtc.set_pins(command, false, false, false);
}

fn shift_in(rtc: &mut Rtc, register: u64, bits: u8) {
    for index in 0..bits {
        pulse(rtc, 7, register & (1 << index) != 0);
    }
}

#[test]
fn splits_elapsed_ticks_and_rolls_through_leap_day() {
    let clock = NonZeroU64::new(5).unwrap();
    let mut rtc = Rtc::new(fixture(), clock).unwrap();
    rtc.advance_ticks(9);
    assert_eq!(rtc.calendar().second, 59);
    rtc.advance_ticks(1);
    assert_eq!(
        rtc.calendar(),
        Calendar {
            day: 29,
            weekday: 4,
            hour: 0,
            minute: 0,
            second: 0,
            ..fixture()
        }
    );
    rtc.advance_ticks(86_400 * 5);
    assert_eq!((rtc.calendar().month, rtc.calendar().day), (3, 1));
}

#[test]
fn serial_transfer_reads_and_sets_the_year_and_rolls_into_year_zero() {
    let mut rtc = Rtc::new(fixture(), NonZeroU64::MIN).unwrap();
    shift_in(&mut rtc, 3, 4);
    execute(&mut rtc, 7);
    shift_in(&mut rtc, 1, 4);
    execute(&mut rtc, 7);
    let mut read = 0;
    for index in 0..48 {
        read |= u64::from(rtc.data_out()) << index;
        pulse(&mut rtc, 7, false);
    }
    assert_eq!(
        &read.to_le_bytes()[..6],
        &[0x58, 0x59, 0x23, 0x28, 0x23, 0x24]
    );

    let new_time = u64::from_le_bytes([0x59, 0x59, 0x23, 0x31, 0xc5, 0x99, 0, 0]);
    shift_in(&mut rtc, new_time | (2 << 48), 52);
    execute(&mut rtc, 7);
    rtc.advance_ticks(1);
    assert_eq!(rtc.calendar().year, 99);
    assert_eq!(rtc.calendar().second, 59);
    shift_in(&mut rtc, 0, 4);
    execute(&mut rtc, 7);
    rtc.advance_ticks(1);
    assert_eq!(
        rtc.calendar(),
        Calendar {
            year: 0,
            month: 1,
            day: 1,
            weekday: 6,
            hour: 0,
            minute: 0,
            second: 0
        }
    );
}

#[test]
fn serial_set_ignores_command_pins_that_change_while_data_is_clocked() {
    // N88-BASIC V2 writes the whole of port 10h for each bit, so C0-C2
    // carry unrelated values between the strobes (seen with TIME$=).
    let mut rtc = Rtc::new(fixture(), NonZeroU64::MIN).unwrap();
    shift_in(&mut rtc, 1, 4);
    execute(&mut rtc, 7);
    let new_time = u64::from_le_bytes([0x00, 0x00, 0x00, 0x29, 0x24, 0x24, 0, 0]);
    let register = new_time | (2 << 48);
    for index in 0..52 {
        pulse(&mut rtc, index as u8 % 7, register & (1 << index) != 0);
    }
    execute(&mut rtc, 7);
    assert_eq!(
        rtc.calendar(),
        Calendar {
            day: 29,
            weekday: 4,
            hour: 0,
            minute: 0,
            second: 0,
            ..fixture()
        }
    );
}

#[test]
fn parallel_transfer_reads_the_legacy_five_bytes() {
    let mut rtc = Rtc::new(fixture(), NonZeroU64::MIN).unwrap();
    execute(&mut rtc, 3);
    execute(&mut rtc, 1);
    let mut read = 0;
    for index in 0..40 {
        read |= u64::from(rtc.data_out()) << index;
        pulse(&mut rtc, 1, false);
    }
    assert_eq!(&read.to_le_bytes()[..5], &[0x58, 0x59, 0x23, 0x28, 0x23]);
}

#[test]
fn the_next_output_change_is_predicted_to_the_tick() {
    for ticks_per_second in [4, 5] {
        let clock = NonZeroU64::new(ticks_per_second).unwrap();
        let mut rtc = Rtc::new(fixture(), clock).unwrap();
        for _ in 0..4 {
            let before = rtc.data_out();
            let ticks = rtc.ticks_until_data_out_change().unwrap();
            rtc.advance_ticks(ticks - 1);
            assert_eq!(rtc.data_out(), before);
            assert_eq!(rtc.ticks_until_data_out_change(), Some(1));
            rtc.advance_ticks(1);
            assert_ne!(rtc.data_out(), before);
        }
        // The shift register drives the output, so only the pins change it.
        execute(&mut rtc, 1);
        assert_eq!(rtc.ticks_until_data_out_change(), None);
    }
}

#[test]
fn a_seed_must_hold_a_date_and_time_that_exist() {
    let accepts = |time| Rtc::new(time, NonZeroU64::MIN).is_some();
    let last = Calendar {
        year: 99,
        month: 12,
        day: 31,
        weekday: 6,
        hour: 23,
        minute: 59,
        second: 59,
    };
    let first = Calendar {
        year: 0,
        month: 1,
        day: 1,
        weekday: 0,
        hour: 0,
        minute: 0,
        second: 0,
    };
    for time in [first, last] {
        assert!(accepts(time), "{time:?}");
    }
    // Each one breaks a single field.
    for time in [
        Calendar { year: 100, ..last },
        Calendar { month: 0, ..last },
        Calendar { month: 13, ..last },
        Calendar { day: 0, ..last },
        Calendar { day: 32, ..last },
        Calendar { weekday: 7, ..last },
        Calendar { hour: 24, ..last },
        Calendar { minute: 60, ..last },
        Calendar { second: 60, ..last },
    ] {
        assert!(!accepts(time), "{time:?}");
    }
}

#[test]
fn every_month_ends_on_its_last_day() {
    for (year, month, last_day) in [
        (23, 1, 31),
        (23, 2, 28),
        (24, 2, 29),
        // Year 00 is 2000, a leap year.
        (0, 2, 29),
        (23, 3, 31),
        (23, 4, 30),
        (23, 5, 31),
        (23, 6, 30),
        (23, 7, 31),
        (23, 8, 31),
        (23, 9, 30),
        (23, 10, 31),
        (23, 11, 30),
    ] {
        let time = Calendar {
            year,
            month,
            day: last_day,
            ..fixture()
        };
        let beyond = Calendar {
            day: last_day + 1,
            ..time
        };
        assert!(Rtc::new(beyond, NonZeroU64::MIN).is_none(), "{beyond:?}");
        let mut rtc = Rtc::new(time, NonZeroU64::MIN).unwrap();
        rtc.advance_ticks(2);
        assert_eq!(
            rtc.calendar(),
            Calendar {
                year,
                month: month + 1,
                day: 1,
                weekday: 4,
                hour: 0,
                minute: 0,
                second: 0,
            }
        );
    }
}

#[test]
fn seconds_carry_into_the_minutes_and_hours_of_the_same_day() {
    let start = Calendar {
        hour: 9,
        minute: 58,
        second: 57,
        ..fixture()
    };
    let mut rtc = Rtc::new(start, NonZeroU64::MIN).unwrap();
    rtc.advance_ticks(4 * 3600 + 5 * 60 + 6);
    assert_eq!(
        rtc.calendar(),
        Calendar {
            hour: 14,
            minute: 4,
            second: 3,
            ..start
        }
    );
}

/// Sets the time with the parallel commands, which carry no year.
fn set_parallel(rtc: &mut Rtc, register: u64) {
    execute(rtc, 1);
    for index in 0..40 {
        pulse(rtc, 1, register & (1 << index) != 0);
    }
    execute(rtc, 2);
}

#[test]
fn parallel_set_writes_five_bytes_and_keeps_the_year() {
    let mut rtc = Rtc::new(fixture(), NonZeroU64::MIN).unwrap();
    set_parallel(
        &mut rtc,
        u64::from_le_bytes([0x56, 0x34, 0x12, 0x17, 0xb5, 0, 0, 0]),
    );
    assert_eq!(
        rtc.calendar(),
        Calendar {
            year: 24,
            month: 11,
            day: 17,
            weekday: 5,
            hour: 12,
            minute: 34,
            second: 56,
        }
    );
}

#[test]
fn a_set_with_a_digit_above_nine_keeps_the_time() {
    // Read as tens and units, 0Ah would be a valid ten seconds.
    for second in [0x0a, 0xa0] {
        let mut rtc = Rtc::new(fixture(), NonZeroU64::MIN).unwrap();
        set_parallel(
            &mut rtc,
            u64::from_le_bytes([second, 0x34, 0x12, 0x17, 0xb5, 0, 0, 0]),
        );
        assert_eq!(rtc.calendar(), fixture(), "{second:02x}");
    }
}

#[test]
fn the_output_is_low_for_the_first_half_of_each_second() {
    // An odd rate gives the extra tick to the low half.
    for (ticks_per_second, low, high) in [(10, 5, 5), (5, 3, 2)] {
        let clock = NonZeroU64::new(ticks_per_second).unwrap();
        let mut rtc = Rtc::new(fixture(), clock).unwrap();
        for (level, ticks) in [(false, low), (true, high), (false, low)] {
            assert_eq!(rtc.data_out(), level);
            assert_eq!(rtc.ticks_until_data_out_change(), Some(ticks));
            rtc.advance_ticks(ticks);
        }
    }
}

#[test]
fn a_reset_clears_the_serial_interface_and_keeps_the_time() {
    let mut rtc = Rtc::new(fixture(), NonZeroU64::MIN).unwrap();
    // A latched set command stops the clock; the zeros it takes set no time.
    execute(&mut rtc, 2);
    rtc.advance_ticks(1);
    assert_eq!(rtc.calendar(), fixture());

    rtc.reset_interface();
    assert_eq!(rtc.calendar(), fixture());
    rtc.advance_ticks(1);
    assert_eq!(rtc.calendar().second, 59);
}

#[test]
fn a_command_runs_when_its_strobe_falls() {
    let mut rtc = Rtc::new(fixture(), NonZeroU64::MIN).unwrap();
    // The output leaves its 1 Hz signal once command 1 has run.
    let shifting = |rtc: &Rtc| rtc.ticks_until_data_out_change().is_none();
    rtc.set_pins(1, false, false, true);
    assert!(!shifting(&rtc));
    // C0-C2 count as they are at the falling edge.
    rtc.set_pins(0, false, false, true);
    rtc.set_pins(0, false, false, false);
    assert!(!shifting(&rtc));

    rtc.set_pins(0, false, false, true);
    rtc.set_pins(1, false, false, true);
    assert!(!shifting(&rtc));
    rtc.set_pins(1, false, false, false);
    assert!(shifting(&rtc));
}

#[test]
fn a_strobe_that_falls_as_the_clock_rises_runs_first() {
    let time = Calendar {
        second: 59,
        ..fixture()
    };
    let mut rtc = Rtc::new(time, NonZeroU64::MIN).unwrap();
    execute(&mut rtc, 3);
    rtc.set_pins(1, false, false, true);
    rtc.set_pins(1, false, true, false);
    // The clock already shifts: bit 1 of 59h is out, not bit 0.
    assert!(!rtc.data_out());
}
