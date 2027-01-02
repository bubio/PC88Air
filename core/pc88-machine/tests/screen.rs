//! What the text, its attributes, the cursor and the graphics look like,
//! following Bubilator88Core's `ScreenRenderer` and `readTextAttributes`.

use pc88_machine::{
    BasicMode, EmptyMedia, Frame, GuestTick, Machine, MachineProfile, Monitor, RomSet,
};

const COLORS: [u32; 8] = [
    0x000000, 0x0000ff, 0xff0000, 0xff00ff, 0x00ff00, 0x00ffff, 0xffff00, 0xffffff,
];
/// Port 52h: bits 4 to 6 are blue, red and green.
const BLUE: u8 = 0x10;
const WHITE: u32 = COLORS[7];
/// Transparent attributes, monochrome or in color, and none at all.
const MONO: u8 = 0;
const COLOR: u8 = 2;
const NO_ATTRIBUTES: u8 = 1;

/// Row `r` of each glyph is the code rotated left by `r`.
fn font() -> Vec<u8> {
    (0..2048_u32)
        .map(|at| ((at / 8) as u8).rotate_left(at % 8))
        .collect()
}

/// Characters from the left edge, then attribute pairs of column and value.
type Row<'a> = (&'a [u8], &'a [(u8, u8)]);

struct Text<'a> {
    monitor: Monitor,
    /// Port 30h: bit 0 is 80 columns, bit 1 monochrome text.
    port30: u8,
    display_mode: u8,
    rows: &'a [Row<'a>],
    ports: &'a [(u16, u8)],
}

impl Text<'_> {
    const PAIRS: usize = 4;

    fn machine(&self) -> Machine {
        let mut machine = Machine::new(
            MachineProfile {
                monitor: self.monitor,
                ..MachineProfile::default()
            },
            BasicMode::V2,
            true,
            RomSet {
                n88: vec![0xf3, 0x76],
                font: font(),
                ..RomSet::default()
            },
            EmptyMedia,
        );
        let pairs = if self.display_mode & 1 == 0 {
            Self::PAIRS
        } else {
            0
        };
        let stride = 80 + 2 * pairs;
        let mut text = vec![0; stride * 25];
        for (row, (characters, attributes)) in text.chunks_mut(stride).zip(self.rows) {
            row[..characters.len()].copy_from_slice(characters);
            // Unused pairs repeat the last one at column 127, off the screen.
            for (index, pair) in row[80..].chunks_mut(2).enumerate() {
                let (column, value) = attributes.get(index).copied().unwrap_or((127, 0));
                pair.copy_from_slice(&[column, value]);
            }
        }
        for (address, byte) in (0xf000..).zip(&text) {
            machine.write_main_memory(address, *byte);
        }
        let [low, high] = (text.len() as u16 - 1).to_le_bytes();
        let pitch = if self.monitor == Monitor::Khz24 {
            16
        } else {
            8
        };
        let retrace = if self.monitor == Monitor::Khz24 { 2 } else { 6 };
        for (port, value) in [
            (0x30, self.port30),
            (0x51, 0),
            (0x50, 78),
            (0x50, 24),
            (0x50, 0x40 | (pitch - 1)), // a block cursor, unless ports change it
            (0x50, retrace << 5),
            (0x50, self.display_mode << 5 | (Self::PAIRS as u8 - 1)),
            (0x64, 0),
            (0x64, 0xf0),
            (0x65, low),
            (0x65, 0x80 | high),
            (0x68, 4),
            (0x51, 0x20),
        ] {
            machine.write_main_port(port, value);
        }
        for &(port, value) in self.ports {
            machine.write_main_port(port, value);
        }
        machine
    }

    fn frame(&self) -> Frame {
        let mut machine = self.machine();
        machine.run_frames(2, |_| {}).unwrap();
        machine.latest_frame().unwrap().clone()
    }
}

const PLAIN: Text = Text {
    monitor: Monitor::Khz24,
    port30: 1,
    display_mode: MONO,
    rows: &[],
    ports: &[(0x31, 0x19)],
};

/// The eight pixels of a cell on a line of the frame, as a mask of those that
/// are not `background`, and their only color.
fn cell_on(frame: &Frame, column: usize, line: usize, background: u32) -> (u8, u32) {
    let start = line * frame.width + column * 8;
    let pixels = &frame.pixels[start..start + 8];
    let mut color = background;
    let mask = pixels.iter().fold(0, |mask, &pixel| {
        if pixel != background {
            assert!(
                color == background || color == pixel,
                "two colors in a cell: {pixels:06x?}"
            );
            color = pixel;
        }
        mask << 1 | u8::from(pixel != background)
    });
    (mask, color)
}

fn cell(frame: &Frame, column: usize, line: usize) -> (u8, u32) {
    cell_on(frame, column, line, 0)
}

/// The masks of the 16 lines of a cell.
fn cell_lines(frame: &Frame, column: usize, row: usize) -> [u8; 16] {
    std::array::from_fn(|line| cell(frame, column, row * 16 + line).0)
}

fn glyph(code: u8) -> [u8; 16] {
    std::array::from_fn(|line| code.rotate_left(line as u32 / 2))
}

#[test]
fn characters_repeat_each_font_row_on_two_lines() {
    let rows: &[Row] = &[(b"AB", &[]), (b"\0\0C", &[])];
    for (monitor, display_mode) in [
        (Monitor::Khz24, MONO),
        (Monitor::Khz15, MONO),
        (Monitor::Khz24, NO_ATTRIBUTES),
        (Monitor::Khz24, NO_ATTRIBUTES | COLOR),
    ] {
        let frame = Text {
            monitor,
            display_mode,
            rows,
            ..PLAIN
        }
        .frame();
        for (column, row, code) in [(0, 0, b'A'), (1, 0, b'B'), (2, 1, b'C'), (2, 0, 0)] {
            assert_eq!(
                cell_lines(&frame, column, row),
                glyph(code),
                "{monitor:?} {column} {row}"
            );
        }
        assert_eq!(cell(&frame, 0, 0), (0x41, WHITE));
    }
}

#[test]
fn forty_columns_show_every_other_character_twice_as_wide() {
    // Odd columns are skipped, and so are attributes at odd positions.
    let frame = Text {
        port30: 0,
        display_mode: COLOR,
        rows: &[(b"\x1eX\xb1X\x01X", &[(0, 0x48), (3, 0x28), (4, 0x88)])],
        ..PLAIN
    }
    .frame();
    let line: Vec<_> = (0..6).map(|column| cell(&frame, column, 0)).collect();
    assert_eq!(
        line,
        [
            (0x03, COLORS[2]),
            (0xfc, COLORS[2]),
            (0xcf, COLORS[2]),
            (0x03, COLORS[2]),
            (0, 0),
            (0x03, COLORS[4]),
        ]
    );
}

#[test]
fn monochrome_attributes_decorate_the_text() {
    let normal = glyph(b'G');
    let with = |lines: &[usize]| {
        let mut cell = normal;
        for &line in lines {
            cell[line] = 0xff;
        }
        cell
    };
    // Code 47h: the upper three blocks on the left, and the third on the right.
    let mut blocks = [0; 16];
    blocks[..8].fill(0xf0);
    blocks[8..12].fill(0xff);
    for (value, expected) in [
        (0x00, normal),
        (0x01, [0; 16]),            // secret
        (0x04, normal.map(|b| !b)), // reverse
        (0x05, [0xff; 16]),         // reverse and secret
        (0x10, with(&[0])),         // upper line
        (0x20, with(&[15])),        // lower line
        (0x30, with(&[0, 15])),
        (0x24, with(&[15]).map(|b| !b)),
        (0x80, blocks),
        (0x84, blocks.map(|b| !b)),
        (0x48, normal), // unused bits
    ] {
        let frame = Text {
            rows: &[(b"GGG", &[(0, 0), (1, value), (2, 0)])],
            ..PLAIN
        }
        .frame();
        let columns = [0, 1, 2].map(|column| cell_lines(&frame, column, 0));
        assert_eq!(columns, [normal, expected, normal], "{value:02X}");
    }
}

#[test]
fn every_semigraphic_code_is_two_columns_of_four_blocks() {
    for code in [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80] {
        let frame = Text {
            rows: &[(&[code], &[(0, 0x80)])],
            ..PLAIN
        }
        .frame();
        let bit = code.trailing_zeros() as usize;
        let expected = std::array::from_fn(|line| match line / 4 == bit % 4 {
            true if bit < 4 => 0xf0,
            true => 0x0f,
            false => 0,
        });
        assert_eq!(cell_lines(&frame, 0, 0), expected, "{code:02X}");
    }
}

#[test]
fn color_attributes_keep_the_color_and_the_decoration_apart() {
    let frame = Text {
        display_mode: COLOR,
        rows: &[
            // Red; reverse, still red; green, still reversed; semigraphics.
            (b"GGGGG", &[(1, 0x48), (2, 0x04), (3, 0x88), (4, 0x38)]),
            // The next row inherits color 1 as semigraphics.
            (b"\x01\x01", &[(0, 0x00), (1, 0x20)]),
            (b"\x02\x02", &[]),
        ],
        ..PLAIN
    }
    .frame();
    // The first attribute of a row starts at its left edge.
    let line: Vec<_> = (0..5).map(|column| cell(&frame, column, 0)).collect();
    let reversed = !b'G';
    assert_eq!(
        line,
        [
            (b'G', COLORS[2]),
            (b'G', COLORS[2]),
            (reversed, COLORS[2]),
            (reversed, COLORS[4]),
            // Semigraphics of 47h, reversed.
            (0x0f, COLORS[1]),
        ]
    );
    assert_eq!(cell(&frame, 0, 16), (0xf0, COLORS[1]));
    assert_eq!(cell(&frame, 1, 31), (0xff, COLORS[1]));
    // A row does not inherit the lines.
    assert_eq!(cell(&frame, 0, 32 + 15), (0, 0));
    assert_eq!(cell(&frame, 0, 32 + 4), (0xf0, COLORS[1]));
}

#[test]
fn port_30_makes_colored_text_white() {
    let frame = Text {
        port30: 3,
        display_mode: COLOR,
        rows: &[(b"G", &[(0, 0x48)])],
        ..PLAIN
    }
    .frame();
    assert_eq!(cell(&frame, 0, 0), (b'G', WHITE));
}

#[test]
fn attribute_values_follow_the_sorted_positions() {
    // Positions 5 and 2 are sorted, and 2 moves to the left edge; the values
    // stay in the order of the pairs. Bit 7 of a position does not count.
    let frame = Text {
        display_mode: COLOR,
        rows: &[(b"GGGGGG", &[(0x85, 0x28), (2, 0x48)])],
        ..PLAIN
    }
    .frame();
    let colors: Vec<_> = (0..6).map(|column| cell(&frame, column, 0).1).collect();
    let mut expected = [COLORS[1]; 6];
    expected[5] = COLORS[2];
    assert_eq!(colors, expected);
}

#[test]
fn blinking_text_and_cursors_go_dark_for_part_of_the_period() {
    let machine = |ports| {
        Text {
            rows: &[(b"GG", &[(0, 0), (1, 0x02)])],
            ports,
            ..PLAIN
        }
        .machine()
    };
    // Block cursor at column 3 of row 0.
    let mut machine = machine(&[(0x31, 0x19), (0x51, 0x81), (0x50, 3), (0x50, 0)]);
    let states: Vec<_> = (0..70)
        .map(|_| {
            machine.run_frames(1, |_| {}).unwrap();
            let frame = machine.latest_frame().unwrap();
            (cell(frame, 1, 0).0 != 0, cell(frame, 3, 0).0 != 0)
        })
        .collect();
    let states = &states[2..];
    // The period is 32 + 1 frames: text is off for a quarter, and the cursor,
    // which blinks twice as fast, for two.
    let count = |f: fn(&(bool, bool)) -> bool| states[..66].iter().filter(|s| f(s)).count();
    assert_eq!((count(|s| !s.0), count(|s| !s.1)), (16, 36));
}

#[test]
fn a_cursor_is_a_line_at_the_bottom_or_a_reversed_cell() {
    // Character parameter: 60h blinks, bit 6 selects the block.
    let cursor = |character: u8, rows| {
        let ports = [
            (0x31, 0x19),
            (0x51, 0),
            (0x50, 78),
            (0x50, 24),
            (0x50, character | 15),
            (0x50, 0x40),
            (0x50, 3),
            (0x51, 0x20),
            (0x51, 0x81),
            (0x50, 1),
            (0x50, 2),
        ];
        let text = Text {
            rows,
            ports: &ports,
            ..PLAIN
        };
        let mut machine = text.machine();
        // The first ten frames or so of a period hide it.
        machine.run_frames(12, |_| {}).unwrap();
        machine.latest_frame().unwrap().clone()
    };
    let rows: &[Row] = &[(b"GGG", &[]), (b"GGG", &[]), (b"GGG", &[])];
    let normal = glyph(b'G');
    let mut line = normal;
    line[15] = 0xff;
    for (character, expected) in [(0, line), (0x40, normal.map(|b| !b))] {
        let frame = cursor(character, rows);
        for row in 0..3 {
            for column in 0..3 {
                let here = (column, row) == (1, 2);
                assert_eq!(
                    cell_lines(&frame, column, row),
                    if here { expected } else { normal },
                    "{character:02X} {column} {row}"
                );
            }
        }
    }
    // Over reversed text, the block shows it plain and the line is a gap.
    let rows: &[Row] = &[(b"", &[]), (b"", &[]), (b"GGG", &[(0, 4)])];
    assert_eq!(cell_lines(&cursor(0x40, rows), 1, 2), normal);
    let mut gap = normal.map(|b| !b);
    gap[15] = 0;
    assert_eq!(cell_lines(&cursor(0, rows), 1, 2), gap);
}

/// Sets bytes of the three planes at the left edge of a row.
fn draw(machine: &mut Machine, row: u16, planes: [u8; 3]) {
    for (port, byte) in (0x5c..).zip(planes) {
        machine.write_main_port(port, 0);
        machine.write_main_memory(0xc000 + 80 * row, byte);
    }
    machine.write_main_port(0x5f, 0);
}

fn draw_and_run(text: &Text, planes: [u8; 3]) -> Frame {
    let mut machine = text.machine();
    draw(&mut machine, 0, planes);
    draw(&mut machine, 1, [0, 0, 0x80]);
    draw(&mut machine, 199, [0x01, 0, 0]);
    machine.run_frames(2, |_| {}).unwrap();
    machine.latest_frame().unwrap().clone()
}

#[test]
fn palette_changes_only_invalidate_rows_using_the_color_with_text_hidden() {
    for monitor in [Monitor::Khz15, Monitor::Khz24] {
        let mut machine = Text {
            monitor,
            ports: &[(0x31, 0x19), (0x53, 1)],
            ..PLAIN
        }
        .machine();
        for color in 0..8_u8 {
            draw(
                &mut machine,
                u16::from(color),
                [1, 2, 4].map(|bit| if color & bit == 0 { 0 } else { 0xff }),
            );
        }
        machine.run_frames(2, |_| {}).unwrap();
        for color in 1..8_u16 {
            let before = machine.share_frame().unwrap();
            machine.write_main_port(0x54 + color, 0);
            machine.run_frames(1, |_| {}).unwrap();
            let changes = machine.frame_row_changes(before.guest_tick);
            let after = machine.latest_frame().unwrap();
            for (y, changed) in changes.into_iter().take(16).enumerate() {
                assert_eq!(
                    changed,
                    y / 2 == usize::from(color),
                    "{monitor:?} {color} {y}"
                );
                assert_eq!(
                    after.pixels[y * 640],
                    if changed { 0 } else { before.pixels[y * 640] }
                );
            }
        }
    }
}

#[test]
fn color_graphics_combine_the_planes_under_the_text() {
    let text = Text {
        rows: &[(b"\x81", &[])],
        ..PLAIN
    };
    let frame = draw_and_run(&text, [0b0101_0101, 0b0011_0011, 0b0000_1111]);
    let mut expected = COLORS;
    expected[0] = WHITE;
    assert_eq!(frame.pixels[..8], expected);
    // Each graphics row is two lines.
    assert_eq!(frame.pixels[640..648], expected);
    assert_eq!(frame.pixels[1280], COLORS[4]);
    assert_eq!(frame.pixels[399 * 640 + 7], COLORS[1]);
    assert_eq!(frame.pixels[397 * 640 + 7], 0);

    // Port 53h hides text with bit 0, but no plane of color graphics.
    let hidden = Text {
        ports: &[(0x31, 0x19), (0x53, 0x0f)],
        ..text
    };
    let frame = draw_and_run(&hidden, [0b0101_0101, 0b0011_0011, 0b0000_1111]);
    assert_eq!(frame.pixels[..8], COLORS);
}

#[test]
fn turning_graphics_off_leaves_the_text() {
    let text = Text {
        rows: &[(b"G", &[])],
        ports: &[(0x31, 0x11)],
        ..PLAIN
    };
    let frame = draw_and_run(&text, [0xff; 3]);
    assert_eq!(cell_lines(&frame, 0, 0), glyph(b'G'));
    let mut machine = text.machine();
    assert!(machine.graphics_line(0).is_none());
    machine.write_main_port(0x31, 0x19);
    assert!(machine.graphics_line(0).is_some());
}

#[test]
fn monochrome_graphics_take_the_color_of_the_text() {
    let text = Text {
        display_mode: COLOR,
        rows: &[(b"\0\0", &[(0, 0x48)])],
        ports: &[(0x31, 0x09), (0x52, BLUE)],
        ..PLAIN
    };
    let planes = [0x81, 0x42, 0x24];
    let blue = COLORS[1];
    let frame = draw_and_run(&text, planes);
    // The planes are merged, on the background of port 52h.
    assert_eq!(cell_on(&frame, 0, 0, blue), (0xe7, COLORS[2]));
    assert_eq!(cell_on(&frame, 0, 1, blue), (0xe7, COLORS[2]));
    assert_eq!(cell_on(&frame, 0, 2, blue), (0x80, COLORS[2]));
    assert_eq!(cell_on(&frame, 1, 0, blue), (0, blue));

    // Port 53h hides planes.
    for (layers, mask) in [(2, 0x66), (4, 0xa5), (8, 0xc3), (0x0e, 0), (0xf0, 0xe7)] {
        let ports = [(0x31, 0x09), (0x52, BLUE), (0x53, layers)];
        let frame = draw_and_run(
            &Text {
                ports: &ports,
                ..text
            },
            planes,
        );
        assert_eq!(cell_on(&frame, 0, 0, blue).0, mask, "{layers:02X}");
    }
}

#[test]
fn reversed_cells_invert_monochrome_graphics_and_punch_out_the_text() {
    let frame = draw_and_run(
        &Text {
            display_mode: COLOR,
            rows: &[(b"\x18\x18", &[(0, 0x48), (0, 0x04), (1, 0)])],
            ports: &[(0x31, 0x09), (0x52, BLUE)],
            ..PLAIN
        },
        [0x81, 0, 0],
    );
    // Two pairs at column 0 mark it once, so the reverse begins at column 1.
    let blue = COLORS[1];
    assert_eq!(cell_on(&frame, 0, 0, blue), (0x99, COLORS[2]));
    assert_eq!(cell_on(&frame, 1, 0, blue), (!0x18, COLORS[2]));
}

#[test]
fn four_hundred_lines_show_blue_above_red() {
    let text = Text {
        ports: &[(0x31, 0x08)],
        ..PLAIN
    };
    for monitor in [Monitor::Khz24, Monitor::Khz15] {
        let frame = draw_and_run(&Text { monitor, ..text }, [0x81, 0x42, 0x24]);
        for (line, expected) in [
            (0, (0x81, WHITE)),
            (1, (0, 0)),
            (199, (0x01, WHITE)),
            (200, (0x42, WHITE)),
            (399, (0, 0)),
        ] {
            assert_eq!(cell(&frame, 0, line), expected, "{monitor:?} {line}");
        }
    }
}

#[test]
fn a_15_khz_monitor_switches_between_200_and_400_lines() {
    let text = Text {
        monitor: Monitor::Khz15,
        rows: &[(b"\0A", &[])],
        ports: &[(0x31, 0x08)],
        ..PLAIN
    };
    let mut machine = text.machine();
    draw(&mut machine, 0, [0x81, 0, 0]);
    machine.run_frames(1, |_| {}).unwrap();
    // Each mode is drawn over the other, and twice to reuse its lines.
    for (port31, second) in [(0x08, 0), (0x09, 0x81), (0x08, 0), (0x00, 0), (0x08, 0)] {
        machine.write_main_port(0x31, port31);
        for _ in 0..3 {
            machine.run_frames(1, |_| {}).unwrap();
            let frame = machine.latest_frame().unwrap();
            let first = if port31 == 0 { 0 } else { 0x81 };
            assert_eq!(cell(frame, 0, 0).0, first, "{port31:02x}");
            assert_eq!(cell(frame, 0, 1).0, second, "{port31:02x}");
            // The characters still take two lines for each of their rows.
            assert_eq!(cell(frame, 1, 0).0, 0x41);
            assert_eq!(cell(frame, 1, 1).0, 0x41);
        }
    }
}

#[test]
fn short_screens_and_short_transfers_leave_the_rest_blank() {
    // Five rows are active; the DMA block holds two rows and three characters.
    let ports = [
        (0x31, 0x19),
        (0x51, 0),
        (0x50, 78),
        (0x50, 4),
        (0x50, 15),
        (0x50, 0xe0),
        (0x50, 3),
        (0x65, (2 * 88 + 3 - 1) as u8),
        (0x65, 0x80),
        (0x51, 0x20),
    ];
    const FIVE: Row = (b"GGGGG", &[]);
    let text = Text {
        rows: &[FIVE; 6],
        ports: &ports,
        ..PLAIN
    };
    let frame = text.frame();
    let lit = |row: usize, column| cell(&frame, column, row * 16).0 != 0;
    let shown = [0, 1, 2, 3, 4, 5].map(|row| [lit(row, 0), lit(row, 2), lit(row, 3)]);
    assert_eq!(
        shown,
        [
            [true; 3],
            [true; 3],
            [true, true, false],
            [false; 3],
            [false; 3],
            [false; 3],
        ]
    );
}

#[test]
fn screen_text_reads_ascii_and_half_width_kana() {
    let rows: &[Row] = &[
        (b" A~\x7f\xa0\xa1\xdf\xe0\x1fz  ", &[]),
        (b"", &[]),
        (b"A\x41B", &[(0, 0), (1, 0x80), (2, 0)]),
    ];
    let screen = |port30| {
        let mut machine = Text {
            port30,
            rows,
            ..PLAIN
        }
        .machine();
        machine.run_until(GuestTick::new(144_000), |_| {}).unwrap();
        machine.screen_text()
    };
    let wide = screen(1);
    let lines: Vec<_> = wide.lines().collect();
    assert_eq!(lines.len(), 25);
    assert_eq!(lines[..4], [" A~  ｡ﾟ  z", "", "A B", ""]);
    // Every other character with 40 columns; column 1 has no attribute there.
    let narrow = screen(0);
    let lines: Vec<_> = narrow.lines().collect();
    assert_eq!(lines[..3], [" ~ ﾟ", "", "AB"]);
}

#[test]
fn text_glyphs_are_read_by_character_and_scanline() {
    let text = Text {
        rows: &[(b"GH", &[]), (b"\0I", &[])],
        ..PLAIN
    };
    let mut machine = text.machine();
    machine.run_until(GuestTick::new(180_000), |_| {}).unwrap();
    assert!(machine.text_visible());
    let read = [(0, 0), (1, 0), (1, 1), (1, 2), (1, 15), (1, 16), (79, 399)]
        .map(|(column, line)| machine.text_glyph(column, line));
    let expected = [0x47, 0x48, 0x48, 0x90, 0x24, 0x49, 0].map(Some);
    assert_eq!(read, expected);
    assert_eq!(machine.text_glyph(80, 0), None);
    assert_eq!(machine.text_glyph(0, 400), None);
    // With 40 columns, an odd cell shows the character before it.
    machine.write_main_port(0x30, 0);
    assert_eq!(machine.text_glyph(1, 0), Some(0x47));
    // Port 53h bit 0 or a stopped CRTC hides the text.
    machine.write_main_port(0x53, 1);
    assert!(!machine.text_visible());
    assert_eq!(machine.text_glyph(0, 0), None);
    machine.write_main_port(0x53, 0x0e);
    assert!(machine.text_visible());
    machine.write_main_port(0x51, 0);
    assert!(!machine.text_visible());
}

#[test]
fn a_frame_can_be_observed_before_the_first_one_is_complete() {
    for monitor in [Monitor::Khz24, Monitor::Khz15] {
        let text = Text {
            monitor,
            rows: &[(b"G", &[]), (b"H", &[])],
            ..PLAIN
        };
        let mut machine = text.machine();
        let retrace_end = machine.frame_ticks() - 100;
        machine
            .run_until(GuestTick::new(retrace_end), |_| {})
            .unwrap();
        draw(&mut machine, 199, [0xff, 0, 0]);
        assert!(machine.latest_frame().is_none());
        let frame = machine.observe_frame();
        assert_eq!((frame.width, frame.height), (640, 400));
        assert_eq!(frame.guest_tick, machine.tick());
        assert_eq!(cell_lines(&frame, 0, 0), glyph(b'G'), "{monitor:?}");
        assert_eq!(cell_lines(&frame, 0, 1), glyph(b'H'));
        for line in [398, 399] {
            assert_eq!(cell(&frame, 0, line), (0xff, COLORS[1]));
        }
        machine.run_frames(1, |_| {}).unwrap();
        assert_eq!(machine.tick().value(), machine.frame_ticks());
        assert_eq!(&machine.observe_frame(), machine.latest_frame().unwrap());
    }
}

#[test]
fn rgb_bytes_are_red_green_and_blue() {
    let frame = Frame {
        guest_tick: GuestTick::new(0),
        width: 2,
        height: 1,
        pixels: vec![0x12_34_56, 0x78_9a_bc],
    };
    assert_eq!(frame.to_rgb8(), [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc]);
}

/// Frames reuse the buffer of the last one, and its lines that did not change.
/// A host that still holds every frame leaves nothing to reuse.
#[test]
fn reused_lines_match_redrawn_ones_after_random_changes() {
    let mut random = 0x88_u32;
    let mut below = |limit: usize| {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (random >> 16) as usize % limit
    };
    const PORTS: [(u16, &[u8]); 10] = [
        (0x30, &[0, 1, 1, 2, 3]),
        (0x31, &[0x01, 0x08, 0x09, 0x18, 0x19, 0x19]),
        (0x32, &[0x00, 0x20]),
        (0x52, &[0x00, 0x10, 0x70]),
        (0x53, &[0x00, 0x01, 0x02, 0x0c]),
        (0x54, &[0x00, 0x07, 0x85]),
        (0x57, &[0x03, 0x05]),
        (0x5b, &[0x07, 0x3f]),
        (0x51, &[0x20, 0x21, 0x81, 0x80]),
        (0x50, &[0, 1, 2, 24]),
    ];
    for monitor in [Monitor::Khz24, Monitor::Khz15] {
        for display_mode in [MONO, COLOR] {
            let text = Text {
                monitor,
                display_mode,
                rows: &[
                    (b"Hello", &[(0, 0x48), (2, 0x84), (4, 0x20)]),
                    (b"\x0f\xf0", &[(0, 0x80), (1, 0x98)]),
                    (b"GGG", &[(0, 0), (1, 0x02), (2, 0x30)]),
                ],
                ports: &[(0x31, 0x19), (0x51, 0x81), (0x50, 1), (0x50, 0)],
                ..PLAIN
            };
            let (mut reused, mut redrawn) = (text.machine(), text.machine());
            let mut held: Vec<std::sync::Arc<Frame>> = Vec::new();
            let mut lit = 0;
            for frame in 0..150 {
                let mut changes = Vec::new();
                // Many frames change nothing.
                for _ in 0..below(4).saturating_sub(1) {
                    let row = [0, 1, 2, 99, 100, 199][below(6)];
                    let byte = below(256) as u8;
                    let changed = below(3);
                    let (port, values) = PORTS[below(PORTS.len())];
                    let value = values[below(values.len())];
                    changes.push((row, byte, changed, port, value));
                }
                for machine in [&mut reused, &mut redrawn] {
                    for &(row, byte, changed, port, value) in &changes {
                        match changed {
                            0 => {
                                machine.write_main_port(0x5c + u16::from(byte % 3), 0);
                                machine.write_main_memory(0xc000 + 80 * row, byte);
                                machine.write_main_port(0x5f, 0);
                            }
                            1 => machine.write_main_memory(0xf000 + row % 88, byte),
                            _ => machine.write_main_port(port, value),
                        }
                    }
                    machine.run_frames(1, |_| {}).unwrap();
                }
                let shown = redrawn.share_frame().unwrap();
                assert!(
                    reused.latest_frame() == Some(&*shown),
                    "{monitor:?} {display_mode} frame {frame}: {changes:02X?}"
                );
                lit += usize::from(shown.pixels.iter().any(|&pixel| pixel != shown.pixels[0]));
                if let Some(old) = held.last() {
                    let changes = reused.frame_row_changes(old.guest_tick);
                    let before = old.pixels.as_chunks::<640>().0;
                    let after = shown.pixels.as_chunks::<640>().0;
                    for (y, changed) in changes.into_iter().enumerate() {
                        assert!(
                            changed || before[y] == after[y],
                            "{monitor:?} frame {frame}, row {y}"
                        );
                    }
                }
                held.push(shown);
            }
            assert!(lit > 100);
        }
    }
}

#[test]
fn a_reversed_cell_inverts_the_dots_of_monochrome_graphics() {
    let text = Text {
        rows: &[(b"\0", &[(0, 0x04)])],
        ports: &[(0x31, 0x09), (0x52, BLUE)],
        ..PLAIN
    };
    let frame = draw_and_run(&text, [0x81, 0, 0]);
    assert_eq!(cell_on(&frame, 0, 0, COLORS[1]), (0x7e, WHITE));
}

#[test]
fn forty_columns_ignore_attributes_at_odd_positions() {
    let frame = Text {
        port30: 0,
        display_mode: COLOR,
        rows: &[
            // Only odd positions, so the frame's first color stays, even
            // after the last row of the frame before.
            (
                b"\x81\0\x81\0\x81",
                &[(1, 0x28), (3, 0x28), (1, 0x28), (1, 0x28)],
            ),
            (
                b"\x81\0\x81\0\x81",
                &[(0, 0x48), (1, 0x88), (1, 0x88), (1, 0x88)],
            ),
            (
                b"\x81\0\x81\0\x81",
                &[(1, 0x28), (3, 0x28), (1, 0x28), (1, 0x28)],
            ),
        ],
        ..PLAIN
    }
    .frame();
    for column in [0, 2, 4] {
        let colors = [0, 16, 32].map(|line| cell(&frame, column, line).1);
        assert_eq!(colors, [WHITE, COLORS[2], COLORS[2]], "{column}");
    }
}

#[test]
fn skipped_lines_leave_a_gap_below_short_rows() {
    // Ten lines a row, so the font's sixth row comes after the pitch.
    let text = Text {
        rows: &[(b"GG", &[]), (b"HH", &[])],
        ports: &[
            (0x31, 0x19),
            (0x51, 0),
            (0x50, 78),
            (0x50, 24),
            (0x50, 0x80 | 9),
            (0x50, 0xe0),
            (0x50, 3),
            (0x51, 0x20),
        ],
        ..PLAIN
    };
    let mut machine = text.machine();
    machine.run_frames(2, |_| {}).unwrap();
    let frame = machine.latest_frame().unwrap().clone();
    let lines: Vec<_> = (0..40).map(|line| cell(&frame, 0, line).0).collect();
    let expected: Vec<_> = b"GH"
        .iter()
        .flat_map(|&code| [&glyph(code)[..10], &[0; 10]].concat())
        .collect();
    assert_eq!(lines, expected);
    let read: Vec<_> = (0..40)
        .map(|line| machine.text_glyph(0, line).unwrap())
        .collect();
    assert_eq!(read, expected);
}

#[test]
fn port_52_sets_the_monochrome_background_from_bits_4_to_6_in_digital_mode() {
    let background = |ports: &[(u16, u8)]| {
        let ports = [&[(0x31, 0x09)], ports].concat();
        let frame = Text {
            ports: &ports,
            ..PLAIN
        }
        .frame();
        frame.pixels[0]
    };
    for (color, expected) in (0..8).zip(COLORS) {
        assert_eq!(background(&[(0x52, color << 4)]), expected);
        // The other bits have no effect.
        assert_eq!(background(&[(0x52, color << 4 | 0x8f)]), expected);
    }
    // Analog mode takes it from port 54h with bit 7. Each mode keeps its own
    // while the other is on.
    let analog = [(0x32, 0x20), (0x54, 0x87), (0x54, 0xc0), (0x52, 0x70)];
    assert_eq!(background(&analog), COLORS[1]);
    assert_eq!(background(&[&analog[..], &[(0x32, 0)]].concat()), WHITE);
    let back = [(0x32, 0), (0x52, 0x20), (0x32, 0x20)];
    assert_eq!(background(&[&analog[..], &back].concat()), COLORS[1]);
}

/// Monochrome graphics follow Bubilator88Core's `FrameCompositor`.
const MONO_GRAPHICS: &[(u16, u8)] = &[(0x31, 0x09), (0x52, BLUE)];

/// The dots and the color of the first two cells over a blue background.
fn mono_cells(text: &Text, more: &[(u16, u8)]) -> [(u8, u32); 2] {
    let ports = [MONO_GRAPHICS, more].concat();
    let frame = draw_and_run(
        &Text {
            ports: &ports,
            ..*text
        },
        [0x81, 0, 0],
    );
    [0, 1].map(|column| cell_on(&frame, column, 0, COLORS[1]))
}

#[test]
fn hiding_the_text_keeps_its_attributes_on_monochrome_graphics() {
    let text = Text {
        display_mode: COLOR,
        rows: &[(b"GG", &[(0, 0x48), (1, 0x04)])],
        ..PLAIN
    };
    let red = COLORS[2];
    assert_eq!(mono_cells(&text, &[(0x53, 1)]), [(0x81, red), (0xff, red)]);
    // The colors stay with monochrome text, which is white.
    let mono_text = Text { port30: 3, ..text };
    assert_eq!(
        mono_cells(&mono_text, &[(0x53, 1)]),
        [(0x81, red), (0xff, red)]
    );
    // A block cursor still reverses its cell.
    let cursor = [(0x53, 1), (0x51, 0x81), (0x50, 0), (0x50, 0)];
    let ports = [MONO_GRAPHICS, &cursor].concat();
    let mut machine = Text {
        ports: &ports,
        ..text
    }
    .machine();
    draw(&mut machine, 0, [0x81, 0, 0]);
    let mut masks = Vec::new();
    for _ in 0..40 {
        machine.run_frames(1, |_| {}).unwrap();
        let frame = machine.latest_frame().unwrap();
        masks.push(cell_on(frame, 0, 0, COLORS[1]).0);
    }
    assert!(masks.contains(&0x7e) && masks.contains(&0x81));
}

#[test]
fn only_analog_mode_changes_the_colors_of_monochrome_graphics() {
    let text = Text {
        display_mode: COLOR,
        rows: &[(b"\0G", &[(0, 0x48)])],
        ..PLAIN
    };
    // Palette 2 becomes green, by digital or analog writes.
    let [graphics, character] = mono_cells(&text, &[(0x56, 4)]);
    assert_eq!((graphics.1, character.1), (COLORS[2], COLORS[2]));
    let blue_background = [(0x54, 0x87), (0x54, 0xc0)];
    let analog = [
        &[(0x32, 0x20), (0x56, 0x00), (0x56, 0x47)],
        &blue_background[..],
    ]
    .concat();
    let [graphics, character] = mono_cells(&text, &analog);
    assert_eq!((graphics.1, character.1), (COLORS[4], COLORS[4]));
}

#[test]
fn color_0_is_black_for_graphics_and_the_background_for_characters() {
    let text = Text {
        display_mode: COLOR,
        rows: &[(b"\0G", &[(0, 0x08)])],
        ..PLAIN
    };
    assert_eq!(mono_cells(&text, &[]), [(0x81, COLORS[0]), (0, COLORS[1])]);
}

#[test]
fn reversing_the_screen_affects_monochrome_graphics_only_without_text() {
    let text = Text {
        rows: &[(b"\0G", &[])],
        ..PLAIN
    };
    // Command 21h starts the display reversed.
    let normal = [(0x81, WHITE), (b'G', WHITE)];
    assert_eq!(mono_cells(&text, &[(0x51, 0x21)]), normal);
    assert_eq!(
        mono_cells(&text, &[(0x51, 0x21), (0x53, 1)]),
        [(0x81, WHITE), (0, COLORS[1])]
    );
    // Without the text DMA, there are no attributes.
    assert_eq!(
        mono_cells(&text, &[(0x51, 0x21), (0x68, 0)]),
        [(0x7e, WHITE), (0xff, WHITE)]
    );
    assert_eq!(
        mono_cells(&text, &[(0x68, 0)]),
        [(0x81, WHITE), (0, COLORS[1])]
    );
    // Color graphics leave the reversal to the characters.
    let ports = [(0x31, 0x19), (0x51, 0x21)];
    let frame = Text {
        ports: &ports,
        ..text
    }
    .frame();
    assert_eq!(cell(&frame, 1, 0).0, !b'G');
}

#[test]
fn a_stopped_crtc_draws_monochrome_graphics_in_black_or_white() {
    let text = Text {
        display_mode: COLOR,
        rows: &[(b"GG", &[(0, 0x4c)])],
        ..PLAIN
    };
    for (port30, color) in [(1, COLORS[0]), (3, WHITE)] {
        let text = Text { port30, ..text };
        for command in [(0x51, 0x21), (0x51, 0x20)] {
            assert_eq!(
                mono_cells(&text, &[command, (0x51, 0)]),
                [(0x81, color), (0, COLORS[1])]
            );
        }
    }
}

#[test]
fn the_background_of_port_52_is_for_monochrome_screens_only() {
    for (port31, expected) in [(0x01, COLORS[1]), (0x11, 0), (0x19, 0)] {
        let frame = Text {
            ports: &[(0x31, port31), (0x52, BLUE)],
            ..PLAIN
        }
        .frame();
        assert_eq!(frame.pixels[0], expected, "{port31:02X}");
    }
}

#[test]
fn the_palette_changes_only_color_0_of_text_on_a_color_screen() {
    let pairs: Vec<_> = (0..4)
        .map(|color| (color, (color * 2) << 5 | 0x08))
        .collect();
    let digital: Vec<_> = (0x54..0x5c).map(|port| (port, 3)).collect();
    let analog: Vec<_> = [(0x32, 0x20)]
        .into_iter()
        .chain((0x54..0x5c).flat_map(|port| [(port, 0x3f), (port, 0x40)]))
        .collect();
    for palette in [&digital, &analog] {
        // Color graphics, and the same screen with them off.
        for port31 in [0x19, 0x11] {
            let ports = [&[(0x31, port31)], &palette[..]].concat();
            let text = Text {
                display_mode: COLOR,
                rows: &[(b"GGGG", &pairs)],
                ports: &ports,
                ..PLAIN
            };
            let frame = text.frame();
            // The first dot of G is clear and the second is set.
            let colors = [0, 1, 2, 3].map(|column| frame.pixels[column * 8 + 1]);
            let expected = [COLORS[3], COLORS[2], COLORS[4], COLORS[6]];
            assert_eq!(colors, expected, "{port31:02X}");
            let monochrome = Text { port30: 3, ..text }.frame();
            assert_eq!(monochrome.pixels[1], WHITE);
            // The graphics follow the palette.
            let dot = if port31 == 0x19 { COLORS[3] } else { 0 };
            assert_eq!(frame.pixels[0], dot);
        }
    }
}

#[test]
fn screen_text_reads_every_row_while_the_text_dma_is_running() {
    // Each row shows its letter, a semigraphic cell and the letter again.
    let characters: Vec<[u8; 3]> = (b'A'..).take(25).map(|letter| [letter; 3]).collect();
    let rows: Vec<Row> = characters
        .iter()
        .map(|row| (&row[..], &[(0, 0), (1, 0x80), (2, 0)][..]))
        .collect();
    let mut machine = Text {
        rows: &rows,
        ..PLAIN
    }
    .machine();
    let expected: String = ('A'..).take(25).map(|c| format!("{c} {c}\n")).collect();
    machine.run_frames(2, |_| {}).unwrap();
    let fetched = machine.text_dma_bytes().len();
    assert!((1..88 * 25).contains(&fetched), "{fetched} bytes");
    assert_eq!(machine.screen_text(), expected);

    // Reading does not fetch, and a byte fetched already keeps its old value.
    assert_eq!(machine.text_dma_bytes().len(), fetched);
    machine.write_main_memory(0xf000, b'0');
    machine.write_main_memory(0xf000 + 88 * 24, b'1');
    assert_eq!(machine.screen_text(), expected.replace("Y Y", "1 Y"));
}

/// Which of the first rows of the screen show their character, over the frames
/// that follow each other.
fn rows_shown<const ROWS: usize>(text: &Text, frames: usize) -> Vec<[u8; ROWS]> {
    let mut machine = text.machine();
    machine.run_frames(1, |_| {}).unwrap();
    (0..frames)
        .map(|_| {
            machine.run_frames(1, |_| {}).unwrap();
            let frame = machine.latest_frame().unwrap();
            std::array::from_fn(|row| cell(frame, 0, row * 16).0)
        })
        .collect()
}

#[test]
fn special_control_characters_end_the_display_or_the_transfer() {
    // Row 1 holds the control character, after an attribute that reverses.
    let screen = |display_mode, position, control, count: usize| {
        let pairs = [(0, 4), (position, control)];
        let rows: [Row; 5] = [
            (b"A", &[]),
            (b"B", &pairs),
            (b"C", &[(0, 0), (1, 0)]),
            (b"D", &[(0, 0)]),
            (b"E", &[(0, 0)]),
        ];
        rows_shown::<5>(
            &Text {
                display_mode,
                rows: &rows,
                ..PLAIN
            },
            count,
        )
    };
    let all = [0x41, !0x42, 0x43, 0x44, 0x45];
    let stopped = [0x41, !0x42, 0, 0, 0];
    for mode in [MONO, COLOR] {
        for position in [0x60, 0xe0] {
            assert_eq!(screen(mode, position, 2, 3), [stopped; 3]);
            // Bit 2 does nothing, and nor does an empty control character.
            assert_eq!(screen(mode, position, 4, 2), [all; 2]);
            assert_eq!(screen(mode, position, 0, 2), [all; 2]);
            // The next frame goes on with the row below the end.
            for control in [1, 3] {
                assert_eq!(
                    screen(mode, position, control, 3),
                    [stopped, [0x43, 0x44, 0x45, 0, 0], stopped],
                    "{control}"
                );
            }
        }
        // Another position is an ordinary attribute.
        assert_eq!(screen(mode, 0x61, 3, 2), [all; 2]);
    }
}

#[test]
fn a_special_control_character_is_not_an_attribute() {
    // Its slot comes first, and the values that follow keep their positions.
    let text = Text {
        rows: &[(b"AB", &[(0x60, 4), (0, 0), (1, 4)])],
        ..PLAIN
    };
    let frame = text.frame();
    assert_eq!(cell(&frame, 0, 0), (0x41, WHITE));
    assert_eq!(cell(&frame, 1, 0), (!0x42, WHITE));
}

#[test]
fn rows_below_the_end_of_the_display_have_no_text_or_attributes() {
    let text = Text {
        rows: &[(b"A", &[(0, 4), (0x60, 2)]), (b"B", &[(0, 4)])],
        ..PLAIN
    };
    let mut machine = text.machine();
    for _ in 0..2 {
        machine.run_frames(1, |_| {}).unwrap();
        let screen = machine.screen_text();
        assert!(screen.starts_with("A\n\n\n"), "{screen}");
    }
    let after_the_transfer = machine.tick().value() + 100_000;
    machine
        .run_until(GuestTick::new(after_the_transfer), |_| {})
        .unwrap();
    assert!(machine.screen_text().starts_with("A\n\n\n"));
    assert_eq!(machine.text_glyph(0, 0), Some(0x41));
    assert_eq!(machine.text_glyph(0, 16), None);
    // Without bits 0 and 1, the text goes on while the DMA fetches it.
    for control in [0, 4] {
        let mut machine = Text {
            rows: &[
                (b"A", &[(0x60, control)]),
                (b"B", &[(0x60, 2)]),
                (b"C", &[]),
            ],
            ..PLAIN
        }
        .machine();
        machine.run_frames(2, |_| {}).unwrap();
        assert!(machine.screen_text().starts_with("A\nB\n\n"));
        let frame = machine.latest_frame().unwrap();
        let shown = [0, 16, 32].map(|line| cell(frame, 0, line).0);
        assert_eq!(shown, [0x41, 0x42, 0]);
    }
    // The reversal of the whole screen still fills them.
    let ports = [(0x31, 0x19), (0x51, 0x21)];
    let frame = Text {
        ports: &ports,
        ..text
    }
    .frame();
    assert_eq!(cell(&frame, 0, 0), (0x41, WHITE));
    assert_eq!(cell(&frame, 0, 16), (0xff, WHITE));
}

#[test]
fn a_transfer_longer_than_the_screen_goes_on_in_the_next_frame() {
    // Two rows of characters without attributes fill the screen.
    let machine = |bytes: u16| {
        let mut machine = PLAIN.machine();
        for (row, code) in (0..).zip(*b"ABCDE") {
            machine.write_main_memory(0xf000 + 80 * row, code);
        }
        let [low, high] = (bytes - 1).to_le_bytes();
        for (port, value) in [
            (0x51, 0),
            (0x50, 78),
            (0x50, 1),
            (0x50, 15),
            (0x50, 0xe0),
            (0x50, NO_ATTRIBUTES << 5),
            (0x65, low),
            (0x65, 0x80 | high),
            (0x51, 0x20),
        ] {
            machine.write_main_port(port, value);
        }
        machine
    };
    for (bytes, screens) in [
        (160, ["AB", "AB", "AB", "AB"]),
        (320, ["AB", "CD", "AB", "CD"]),
        // The last frame of a block gets what is left of it.
        (400, ["AB", "CD", "E", "AB"]),
    ] {
        let mut machine = machine(bytes);
        machine.run_frames(1, |_| {}).unwrap();
        for expected in screens {
            // The transfer for the next picture has begun.
            let text = machine.screen_text().replace('\n', "");
            assert_eq!(text, expected, "{bytes}");
            machine.run_frames(1, |_| {}).unwrap();
            let frame = machine.latest_frame().unwrap();
            let shown = [0, 16].map(|line| cell(frame, 0, line).0);
            let mut codes = expected.bytes();
            assert_eq!(shown, [(); 2].map(|()| codes.next().unwrap_or(0)));
        }
    }
}

#[test]
fn terminal_count_comes_only_in_the_frame_that_ends_the_block() {
    // Twice the bytes of the screen, so that every other frame ends it.
    let ports = [(0x65, (2 * 2200_u16 - 1) as u8), (0x65, 0x91)];
    let mut machine = Text {
        ports: &ports,
        ..PLAIN
    }
    .machine();
    let ended: Vec<_> = (0..6)
        .map(|_| {
            machine.run_frames(1, |_| {}).unwrap();
            machine.read_main_port(0x68) & 4 != 0
        })
        .collect();
    assert_eq!(ended.iter().filter(|&&ended| ended).count(), 2, "{ended:?}");
    assert!(ended.windows(2).all(|pair| pair != [true, true]));
}
