use pc88_crtc::{Crtc, Event, Geometry, Monitor};
use std::num::NonZeroU64;

#[test]
fn retrace_and_frame_start_respect_both_reset_geometries() {
    for (monitor, active, total) in [(Monitor::Khz15, 200, 256), (Monitor::Khz24, 400, 448)] {
        let mut crtc = Crtc::new(monitor, NonZeroU64::new(4).unwrap());
        let mut events = Vec::new();
        crtc.advance(active * 4 - 1, |event| events.push(event));
        assert!(!crtc.vertical_retrace());
        assert!(events.is_empty());
        crtc.advance(1, |event| events.push(event));
        assert!(crtc.vertical_retrace());
        crtc.advance((total - active) * 4, |event| events.push(event));
        assert_eq!(events, [Event::VerticalRetrace, Event::FrameStart]);
        assert_eq!(crtc.scanline(), 0);
        assert!(!crtc.vertical_retrace());
    }
}

#[test]
fn monitor_timing_carries_the_scanline_fraction_across_each_frame() {
    for (monitor, blanking, period) in [
        (Monitor::Khz15, 99_966, 127_956),
        (Monitor::Khz24, 128_692, 144_134),
    ] {
        let mut crtc = Crtc::from_monitor_clock(monitor, NonZeroU64::new(7_987_248).unwrap());
        assert_eq!(crtc.frame_ticks(), period);
        for _ in 0..120 {
            crtc.advance(blanking - 1, |_| panic!("early retrace"));
            crtc.advance(1, |event| assert_eq!(event, Event::VerticalRetrace));
            assert!(crtc.vertical_retrace());
            crtc.advance(period - blanking - 1, |_| panic!("early frame start"));
            crtc.advance(1, |event| assert_eq!(event, Event::FrameStart));
            assert_eq!(crtc.scanline(), 0);
        }
    }
}

#[test]
fn reprogramming_during_the_scan_keeps_fractional_line_progress() {
    let mut crtc = Crtc::new(Monitor::Khz15, NonZeroU64::new(4).unwrap());
    let mut events = Vec::new();
    crtc.advance(11, |event| events.push(event));
    crtc.write_command(0);
    for byte in [78, 1, 1, 0] {
        crtc.write_parameter(byte);
    }
    assert_eq!(crtc.geometry().active_scanlines(), 200);
    crtc.write_parameter(19);
    assert_eq!(crtc.geometry().active_scanlines(), 4);
    assert_eq!(crtc.ticks_until_scanline(), 1);
    crtc.write_command(0x21);
    crtc.advance(13, |event| events.push(event));
    assert_eq!(
        events,
        [Event::VerticalRetrace, Event::FrameStart, Event::TextRow(0)]
    );
    assert!(crtc.reverse_display());
    assert_eq!(crtc.read_status(), 0x10);
}

#[test]
fn text_attributes_hide_once_and_cursor_twice_each_blink_cycle() {
    let mut crtc = Crtc::new(Monitor::Khz24, NonZeroU64::MIN);
    crtc.write_command(0);
    for byte in [78, 0x93, 19, 0x20, 19] {
        crtc.write_parameter(byte);
    }

    let expected = [
        (23, true, true),
        (24, false, true),
        (25, false, false),
        (47, false, false),
        (48, false, true),
        (72, false, true),
        (73, false, false),
        (96, false, false),
        (97, true, true),
        (121, false, true),
        (122, false, false),
    ];
    let frame_ticks = crtc.frame_ticks();
    let mut previous_frame = 0;
    for (frame, text_hidden, cursor_hidden) in expected {
        crtc.advance((frame - previous_frame) * frame_ticks, |_| {});
        assert_eq!(crtc.blink_off(), text_hidden, "frame {frame}");
        assert_eq!(crtc.cursor_blink_off(), cursor_hidden, "frame {frame}");
        previous_frame = frame;
    }
}

#[test]
fn cursor_and_underrun_registers_follow_the_display_commands() {
    let mut crtc = Crtc::new(Monitor::Khz24, NonZeroU64::MIN);
    crtc.write_command(0x81);
    crtc.write_parameter(31);
    crtc.write_parameter(17);
    assert_eq!(crtc.cursor(), Some((31, 17)));
    crtc.write_command(0x20);
    crtc.set_underrun(true);
    assert_eq!(crtc.read_status(), 0x08);
    crtc.write_command(0x20);
    assert_eq!(crtc.read_status(), 0x10);
    crtc.write_command(0x40);
    assert_eq!(crtc.read_status(), 0);
}

fn program(crtc: &mut Crtc, parameters: [u8; 5]) {
    crtc.write_command(0);
    for byte in parameters {
        crtc.write_parameter(byte);
    }
}

#[test]
fn reset_parameters_split_into_geometry_cursor_shape_and_attributes() {
    // The field order is columns, rows, scanlines_per_row, retrace_rows,
    // skip_line, display_mode, attributes_per_row.
    let geometry =
        |columns, rows, scanlines_per_row, retrace_rows, skip_line, mode, attributes| Geometry {
            columns,
            rows,
            scanlines_per_row,
            retrace_rows,
            skip_line,
            display_mode: mode,
            attributes_per_row: attributes,
        };
    // (parameters, geometry, cursor mode, rows the DMA fetches)
    let cases = [
        (
            [0xce, 0x18, 0x0f, 0x60, 0x13],
            geometry(80, 25, 16, 4, false, 0, 20),
            0,
            25,
        ),
        (
            [0x26, 0x58, 0xc7, 0x20, 0x49],
            geometry(40, 25, 8, 2, true, 2, 10),
            2,
            13,
        ),
        // Bit 5 of the last byte turns attributes off, and so does bit 7.
        (
            [0x76, 0x13, 0x33, 0xe0, 0x25],
            geometry(120, 20, 20, 8, false, 1, 0),
            1,
            20,
        ),
        (
            [0x4e, 0x31, 0xe7, 0x1f, 0x89],
            geometry(80, 50, 8, 1, true, 4, 0),
            3,
            25,
        ),
        // A row holds at most 20 attributes.
        (
            [0x4e, 0x18, 0x0f, 0x40, 0x5f],
            geometry(80, 25, 16, 3, false, 2, 20),
            0,
            25,
        ),
    ];
    for (parameters, expected, cursor_mode, fetched_rows) in cases {
        let mut crtc = Crtc::new(Monitor::Khz24, NonZeroU64::MIN);
        program(&mut crtc, parameters);
        assert_eq!(crtc.geometry(), expected, "{parameters:02x?}");
        assert_eq!(crtc.cursor_mode(), cursor_mode, "{parameters:02x?}");
        assert_eq!(expected.fetched_rows(), fetched_rows, "{parameters:02x?}");
        let per_fetch = if expected.skip_line { 2 } else { 1 };
        assert_eq!(expected.rows_per_fetch(), per_fetch, "{parameters:02x?}");
    }
}

#[test]
fn display_commands_use_only_their_own_low_bits() {
    let mut crtc = Crtc::new(Monitor::Khz24, NonZeroU64::MIN);
    for (command, reversed) in [(0x21, true), (0x3e, false)] {
        crtc.write_command(command);
        assert_eq!(crtc.reverse_display(), reversed, "{command:02x}");
        assert_eq!(crtc.read_status(), 0x10, "{command:02x}");
    }
    // Bit 0 of the interrupt mask also decides whether the display goes on.
    for (command, mask, status) in [(0x5d, 1, 0x10), (0x43, 3, 0x10), (0x5e, 2, 0), (0x40, 0, 0)] {
        crtc.write_command(0x20);
        crtc.write_command(command);
        assert_eq!(crtc.interrupt_mask(), mask, "{command:02x}");
        assert_eq!(crtc.read_status(), status, "{command:02x}");
    }
    assert_eq!(crtc.read_parameter(), 0);
}

#[test]
fn the_cursor_moves_only_while_enabled_and_keeps_its_place_until_both_bytes_arrive() {
    let mut crtc = Crtc::new(Monitor::Khz24, NonZeroU64::MIN);
    let place = |crtc: &mut Crtc, command, x, y| {
        crtc.write_command(command);
        crtc.write_parameter(x);
        crtc.write_parameter(y);
    };
    place(&mut crtc, 0x81, 31, 17);
    crtc.write_command(0x81);
    crtc.write_parameter(5);
    assert_eq!(crtc.cursor(), Some((31, 17)));
    place(&mut crtc, 0x9e, 5, 6);
    assert_eq!(crtc.cursor(), None);
}

#[test]
fn the_reset_command_stops_the_display_and_clears_underrun_and_cursor() {
    let mut crtc = Crtc::new(Monitor::Khz24, NonZeroU64::MIN);
    crtc.write_command(0x81);
    crtc.write_parameter(31);
    crtc.write_parameter(17);
    crtc.write_command(0x20);
    crtc.write_command(0);
    assert_eq!(crtc.read_status(), 0);
    assert_eq!(crtc.cursor(), None);
    crtc.set_underrun(true);
    crtc.write_command(0);
    assert_eq!(crtc.read_status(), 0);
}

#[test]
fn a_reset_returns_to_the_power_on_state_of_the_same_monitor() {
    for monitor in [Monitor::Khz15, Monitor::Khz24] {
        let fresh = || Crtc::new(monitor, NonZeroU64::new(4).unwrap());
        let mut crtc = fresh();
        program(&mut crtc, [38, 0x53, 0xc7, 0x20, 0x49]);
        crtc.write_command(0x81);
        crtc.write_parameter(31);
        crtc.write_parameter(17);
        crtc.write_command(0x43);
        crtc.write_command(0x21);
        crtc.set_underrun(true);
        crtc.advance(1001, |_| {});
        crtc.reset();
        assert_eq!(format!("{crtc:?}"), format!("{:?}", fresh()));
    }
}

#[test]
fn an_enabled_display_announces_each_text_row_once_a_frame() {
    let mut crtc = Crtc::new(Monitor::Khz15, NonZeroU64::new(3).unwrap());
    let frame = crtc.frame_ticks();
    crtc.advance(frame, |event| {
        assert!(!matches!(event, Event::TextRow(_)), "the display is off");
    });
    crtc.write_command(0x20);
    let mut events = Vec::new();
    for line in 0..256 {
        assert_eq!(crtc.scanline(), line);
        crtc.advance(3, |event| events.push((line + 1, event)));
    }
    let mut expected: Vec<_> = (1..25)
        .map(|row| (u16::from(row) * 8, Event::TextRow(row)))
        .collect();
    expected.extend([
        (200, Event::VerticalRetrace),
        (256, Event::FrameStart),
        (256, Event::TextRow(0)),
    ]);
    assert_eq!(events, expected);
}

#[test]
fn the_wait_until_the_next_frame_is_never_overestimated_and_nearly_exact() {
    for monitor in [Monitor::Khz15, Monitor::Khz24] {
        let mut crtc = Crtc::from_monitor_clock(monitor, NonZeroU64::new(3_993_624).unwrap());
        let frame = crtc.frame_ticks();
        for elapsed in (0..frame).step_by(37) {
            let remaining = frame - elapsed;
            let bound = crtc.min_ticks_until_frame();
            // A line takes at most one tick more than the bound counts for it.
            let lines_left = u64::from(crtc.geometry().total_scanlines() - crtc.scanline());
            assert!(bound <= remaining, "{bound} > {remaining}");
            assert!(remaining - bound < lines_left, "{bound} << {remaining}");
            crtc.advance(37, |_| {});
        }
    }
}
