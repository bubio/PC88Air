use pc88_app::{BasicMode, CpuClock, Drive, SessionMode, SessionSnapshot};
use sdl3::pixels::Color;
use sdl3::render::{FPoint, FRect, WindowCanvas};

use crate::controls::problem;

/// Top of the status bar below the 640x400 guest screen.
pub(crate) const BAR_Y: i32 = 400;
pub(crate) const BAR_HEIGHT: i32 = 20;
/// Menu button at the right end; clicks here open the control panel.
pub(crate) const MENU_X: i32 = 512;

const DRIVE_WIDTH: i32 = 66;
const MODE_X: i32 = 2 * DRIVE_WIDTH + 12;
/// Right of the longest mode text, such as "8MHz V1S*".
const BOOT_ROM_X: i32 = MODE_X + 88;

// Beige of the PC-8801 case, with dark text and darker beige accents.
pub(crate) const BACKGROUND: Color = Color::RGB(222, 214, 192);
const MENU_BACKGROUND: Color = Color::RGB(200, 190, 164);
const MENU_OPEN: Color = Color::RGB(180, 169, 141);
const SEPARATOR: Color = Color::RGB(170, 160, 134);
pub(crate) const TEXT: Color = Color::RGB(52, 46, 38);
const DIM: Color = Color::RGB(124, 114, 96);
const LAMP_ON: Color = Color::RGB(240, 40, 24);
const LAMP_OFF: Color = Color::RGB(120, 52, 44);
const LAMP_RIM: Color = Color::RGB(70, 60, 48);
const DISK_BODY: Color = Color::RGB(34, 33, 38);
const DISK_MEDIA: Color = Color::RGB(122, 120, 126);
const DISK_LABEL: Color = Color::RGB(250, 250, 246);
const EMPTY_SLOT: Color = Color::RGB(190, 180, 156);
const LOCK: Color = Color::RGB(196, 124, 0);
const PAUSED: Color = LOCK;

/// 5.25-inch disk with a paper label, spindle hole and head slot.
const DISK_ICON: [&str; 14] = [
    "##############",
    "#ll#lllllllll#",
    "####lllllllll#",
    "#############.",
    "######rr######",
    "#####r..r#####",
    "####r....r#.##",
    "####r....r####",
    "#####r..r#####",
    "##############",
    "######rr######",
    "######rr######",
    "######rr######",
    "##############",
];
/// Padlock shown for a write-protected disk.
const LOCK_ICON: [&str; 10] = [
    "..####..", ".##..##.", ".#....#.", ".#....#.", "########", "########", "###..###", "###..###",
    "########", "########",
];

/// What the status bar shows; a change triggers a redraw even when the guest
/// publishes no new frame, such as while paused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StatusBar {
    drives: [DriveStatus; 2],
    clock: CpuClock,
    basic: BasicMode,
    pending: bool,
    paused: bool,
    builtin_boot_rom: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DriveStatus {
    lamp: bool,
    inserted: bool,
    write_protected: bool,
}

impl StatusBar {
    pub(crate) fn from_snapshot(snapshot: &SessionSnapshot) -> Self {
        Self {
            drives: Drive::ALL.map(|drive| {
                let index = usize::from(drive.unit());
                let mounted = snapshot.mounted_media[index].as_ref();
                DriveStatus {
                    lamp: snapshot.drive_activity[index],
                    inserted: mounted.is_some(),
                    write_protected: mounted.is_some_and(|media| media.write_protected),
                }
            }),
            clock: snapshot.active_boot.cpu_clock,
            basic: snapshot.active_boot.basic_mode,
            pending: snapshot.pending_boot.is_some(),
            paused: snapshot.mode == SessionMode::Paused,
            builtin_boot_rom: snapshot.builtin_boot_rom,
        }
    }

    pub(crate) fn menu_hit(x: f32, y: f32) -> bool {
        (MENU_X as f32..640.0).contains(&x)
            && (BAR_Y as f32..(BAR_Y + BAR_HEIGHT) as f32).contains(&y)
    }

    pub(crate) fn draw(&self, canvas: &mut WindowCanvas, menu_open: bool) -> Result<(), String> {
        fill(canvas, BACKGROUND, 0, BAR_Y, 640, BAR_HEIGHT)?;
        for (index, drive) in self.drives.iter().enumerate() {
            let x = 6 + index as i32 * DRIVE_WIDTH;
            drive.draw(canvas, index + 1, x)?;
            fill(canvas, SEPARATOR, x + DRIVE_WIDTH - 6, BAR_Y + 3, 1, 14)?;
        }
        self.draw_mode(canvas)?;
        if self.builtin_boot_rom {
            text(canvas, DIM, "Built-in boot ROM", BOOT_ROM_X, BAR_Y + 6)?;
        }
        let menu = if menu_open {
            MENU_OPEN
        } else {
            MENU_BACKGROUND
        };
        fill(canvas, menu, MENU_X, BAR_Y, 640 - MENU_X, BAR_HEIGHT)?;
        text(canvas, TEXT, "Ctrl+F11 Menu", MENU_X + 12, BAR_Y + 6)
    }

    pub(crate) fn screenshot_notice(canvas: &mut WindowCanvas) -> Result<(), String> {
        fill(
            canvas,
            BACKGROUND,
            MODE_X,
            BAR_Y,
            MENU_X - MODE_X,
            BAR_HEIGHT,
        )?;
        text(
            canvas,
            TEXT,
            "Screenshot saved in Pictures/PC88Air",
            MODE_X,
            BAR_Y + 6,
        )
    }

    fn draw_mode(&self, canvas: &mut WindowCanvas) -> Result<(), String> {
        let y = BAR_Y + 6;
        if self.paused {
            return text(canvas, PAUSED, "PAUSED", MODE_X, y);
        }
        let clock = match self.clock {
            CpuClock::Mhz4 => "4MHz",
            CpuClock::Mhz8 => "8MHz",
        };
        let basic = match self.basic {
            BasicMode::V2 => "V2",
            BasicMode::V1Hard => "V1H",
            BasicMode::V1Soft => "V1S",
            BasicMode::N => "N",
        };
        // `*` marks settings that take effect at the next reset.
        let pending = if self.pending { "*" } else { "" };
        text(
            canvas,
            TEXT,
            &format!("{clock} {basic}{pending}"),
            MODE_X,
            y,
        )
    }
}

impl DriveStatus {
    /// Drive number, access lamp, disk (or empty slot) and padlock.
    fn draw(self, canvas: &mut WindowCanvas, number: usize, x: i32) -> Result<(), String> {
        text(canvas, DIM, &number.to_string(), x, BAR_Y + 6)?;
        let lamp_x = x + 11;
        fill(canvas, LAMP_RIM, lamp_x, BAR_Y + 6, 12, 8)?;
        let lamp = if self.lamp { LAMP_ON } else { LAMP_OFF };
        fill(canvas, lamp, lamp_x + 1, BAR_Y + 7, 10, 6)?;
        let palette: &[(u8, Color)] = if self.inserted {
            &[(b'#', DISK_BODY), (b'r', DISK_MEDIA), (b'l', DISK_LABEL)]
        } else {
            &[(b'#', EMPTY_SLOT), (b'r', EMPTY_SLOT), (b'l', EMPTY_SLOT)]
        };
        icon(canvas, &DISK_ICON, palette, x + 28, BAR_Y + 3)?;
        if self.write_protected {
            icon(canvas, &LOCK_ICON, &[(b'#', LOCK)], x + 44, BAR_Y + 5)?;
        }
        Ok(())
    }
}

/// Draws a bitmap whose characters select colors from `palette`; others are
/// transparent.
fn icon(
    canvas: &mut WindowCanvas,
    rows: &[&str],
    palette: &[(u8, Color)],
    x: i32,
    y: i32,
) -> Result<(), String> {
    for &(key, color) in palette {
        let points: Vec<FPoint> = rows
            .iter()
            .enumerate()
            .flat_map(|(row, line)| {
                line.bytes()
                    .enumerate()
                    .filter(move |&(_, cell)| cell == key)
                    .map(move |(column, _)| {
                        FPoint::new((x + column as i32) as f32, (y + row as i32) as f32)
                    })
            })
            .collect();
        canvas.set_draw_color(color);
        canvas.draw_points(points.as_slice()).map_err(problem)?;
    }
    Ok(())
}

fn fill(
    canvas: &mut WindowCanvas,
    color: Color,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Result<(), String> {
    canvas.set_draw_color(color);
    canvas
        .fill_rect(FRect::new(x as f32, y as f32, width as f32, height as f32))
        .map_err(problem)
}

fn text(
    canvas: &mut WindowCanvas,
    color: Color,
    value: &str,
    x: i32,
    y: i32,
) -> Result<(), String> {
    canvas.set_draw_color(color);
    canvas
        .draw_debug_text(value, (x as f32, y as f32))
        .map_err(problem)
}
