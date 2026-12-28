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
