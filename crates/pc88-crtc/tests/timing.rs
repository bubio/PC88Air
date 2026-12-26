use pc88_crtc::{Crtc, Event, Monitor};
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
