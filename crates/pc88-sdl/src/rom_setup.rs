use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use encoding_rs::SHIFT_JIS;
use sdl3::dialog::{DialogError, show_open_folder_dialog};
use sdl3::event::{Event, WindowEvent};
use sdl3::keyboard::Scancode;
use sdl3::mouse::MouseButton;
use sdl3::pixels::Color;
use sdl3::render::{FRect, WindowCanvas, create_renderer};
use sdl3::sys::locale::SDL_GetPreferredLocales;
use sdl3::sys::render::SDL_RendererLogicalPresentation;
use sdl3::sys::stdinc::SDL_free;
use sdl3::video::Window;

use crate::controls::{CURSOR, draw_sjis, problem};
use crate::input::WindowKeys;
use crate::status::BACKGROUND;
use crate::window::logical_position;

const PBIOS: &str = "http://retropc.net/cisc/m88/download.html";
const BEHAVIOR: &str = "https://github.com/uraraworks/PC88Behavior";

const WIDTH: i32 = 480;
const HEIGHT: i32 = 400;
const MARGIN: i32 = 12;
/// Half-width characters that fit between the margins.
const CELLS: usize = ((WIDTH - 2 * MARGIN) / 8) as usize;
const LINE_HEIGHT: i32 = 20;
const NOTICE_LINES: usize = 3;
const BUTTON_Y: i32 = 76;
const BUTTON_HEIGHT: i32 = 46;
const BUTTON_PITCH: i32 = 52;
const FOOTER_Y: i32 = BUTTON_Y + BUTTON_PITCH * BUTTONS.len() as i32 + 4;
const BUTTON: Color = Color::RGB(200, 190, 164);
const BORDER: Color = Color::RGB(124, 114, 96);

/// The user's answer to a missing `N88.ROM`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RomSetup {
    /// A folder that holds `N88.ROM`.
    Folder(PathBuf),
    /// Start with the built-in boot ROM.
    BuiltIn,
    Quit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Action {
    BuiltIn,
    ChooseFolder,
    Open(&'static str),
    Quit,
}

/// The choices from top to bottom.
const BUTTONS: [Action; 5] = [
    Action::BuiltIn,
    Action::ChooseFolder,
    Action::Open(PBIOS),
    Action::Open(BEHAVIOR),
    Action::Quit,
];

/// The window's words in one language.
struct Text {
    title: &'static str,
    /// The label and explanation of each of `BUTTONS`.
    buttons: [(&'static str, &'static str); BUTTONS.len()],
    compatibility: &'static str,
    /// How the native folder dialog reaches hidden folders. SDL has no option
    /// to show them, and the Linux and macOS dialogs do not mention their
    /// shortcuts.
    hidden_folders: &'static str,
    rom_missing: &'static str,
    page_opened: &'static str,
    page_failed: &'static str,
    folder_without_rom: &'static str,
    folder_failed: &'static str,
}

static JAPANESE: Text = Text {
    title: "PC88Air — ROMの設定",
    buttons: [
        (
            "ROMなしで始める",
            "同梱のゲーム用。games のD88をドロップして遊べます。",
        ),
        (
            "ROMフォルダーを選択",
            "N88.ROM の入ったフォルダーを選びます。",
        ),
        ("PBIOS の配布ページを開く", "ディスク起動用の互換ROMです。"),
        (
            "PC88Behavior の配布ページを開く",
            "BASICにも対応した互換ROMです。",
        ),
        ("終了", ""),
    ],
    compatibility: "互換ROMでは動作しないソフトがあります。",
    hidden_folders: if cfg!(target_os = "linux") {
        "隠しフォルダーは選択画面で Ctrl+H、パス入力は Ctrl+L"
    } else if cfg!(target_os = "macos") {
        "隠しフォルダーは選択画面で Command+Shift+.（ピリオド）"
    } else {
        ""
    },
    rom_missing: "BIOS ROM（N88.ROM）が見つかりません。\nBASICや同梱以外のゲームにはBIOS ROMが必要です。",
    page_opened: "互換ROMを用意したら、この画面に戻ってください。",
    page_failed: "ブラウザーで開けませんでした。",
    folder_without_rom: "選んだフォルダーに N88.ROM がありません。",
    folder_failed: "フォルダーを選択できませんでした。",
};

static ENGLISH: Text = Text {
    title: "PC88Air — ROM Setup",
    buttons: [
        (
            "Start without a ROM",
            "For the bundled games: drop a D88 from games/.",
        ),
        ("Choose a ROM folder", "Pick the folder that holds N88.ROM."),
        (
            "Open the PBIOS download page",
            "A compatible ROM for starting disks.",
        ),
        (
            "Open the PC88Behavior download page",
            "A compatible ROM that also supports BASIC.",
        ),
        ("Quit", ""),
    ],
    compatibility: "Some software does not run on compatible ROMs.",
    hidden_folders: if cfg!(target_os = "linux") {
        "Folder dialog: Ctrl+H hidden folders, Ctrl+L enter a path"
    } else if cfg!(target_os = "macos") {
        "Folder dialog: Command+Shift+. shows hidden folders"
    } else {
        ""
    },
    rom_missing: "No BIOS ROM (N88.ROM) was found.\nBASIC and games other than the bundled ones need it.",
    page_opened: "Come back to this window once you have the ROM.",
    page_failed: "Could not open the browser.",
    folder_without_rom: "The folder you chose has no N88.ROM.",
    folder_failed: "Could not choose a folder.",
};

impl Text {
    /// Japanese if it is the user's first language, or else English.
    fn for_language(language: Option<&str>) -> &'static Self {
        if language == Some("ja") {
            &JAPANESE
        } else {
            &ENGLISH
        }
    }
}

/// The ISO 639 code of the language the OS prefers, if it reports one.
fn preferred_language() -> Option<String> {
    let mut count = 0;
    // SAFETY: SDL returns null or an array of `count` valid locales in one
    // allocation, which stays alive until the `SDL_free` below.
    unsafe {
        let locales = SDL_GetPreferredLocales(&raw mut count);
        if locales.is_null() {
            return None;
        }
        let language = (count > 0).then(|| {
            CStr::from_ptr((**locales).language)
                .to_string_lossy()
                .into_owned()
        });
        SDL_free(locales.cast());
        language
    }
}

type FolderResult = Result<Vec<PathBuf>, DialogError>;

struct Setup {
    text: &'static Text,
    cursor: usize,
    notice: String,
    folder: Option<Receiver<FolderResult>>,
}

/// Offers ROM setup on desktop startup. Closing the window quits.
///
/// # Errors
/// Returns a diagnostic if SDL cannot display the setup window.
pub fn set_up_rom() -> Result<RomSetup, String> {
    #[cfg(target_os = "linux")]
    crate::locale::use_utf8();
    let sdl = sdl3::init().map_err(problem)?;
    let video = sdl.video().map_err(problem)?;
    let words = Text::for_language(preferred_language().as_deref());
    let mut window = video
        .window(words.title, WIDTH as u32, HEIGHT as u32)
        .position_centered()
        .resizable()
        .build()
        .map_err(problem)?;
    window
        .set_minimum_size(WIDTH as u32, HEIGHT as u32)
        .map_err(problem)?;
    let mut canvas = create_renderer(window, None).map_err(problem)?;
    let _window_keys = WindowKeys::install(canvas.window());
    WindowKeys::repeat_cursor_keys(true);
    canvas
        .set_logical_size(
            WIDTH as u32,
            HEIGHT as u32,
            SDL_RendererLogicalPresentation::INTEGER_SCALE,
        )
        .map_err(problem)?;
    let mut events = sdl.event_pump().map_err(problem)?;
    let mut setup = Setup::new(words);
    loop {
        setup.draw(&mut canvas)?;
        if !canvas.present() {
            return Err(sdl3::get_error().to_string());
        }
        // The timeout also picks up the folder dialog's answer, which some
        // platforms deliver only while SDL pumps events.
        let first = events.wait_event_timeout(Duration::from_millis(50));
        for event in first.into_iter().chain(events.poll_iter()) {
            let action = match event {
                Event::Quit { .. }
                | Event::Window {
                    win_event: WindowEvent::CloseRequested,
                    ..
                } => return Ok(RomSetup::Quit),
                // The native folder dialog has the input until it closes.
                _ if setup.folder.is_some() => None,
                Event::KeyDown {
                    scancode: Some(code),
                    repeat,
                    ..
                } if !repeat || moves_cursor(code) => setup.key(code),
                Event::MouseMotion { x, y, .. } => {
                    if let Some(index) = hit(&canvas, x, y) {
                        setup.cursor = index;
                    }
                    None
                }
                Event::MouseButtonDown {
                    mouse_btn: MouseButton::Left,
                    x,
                    y,
                    ..
                } => hit(&canvas, x, y).map(|index| {
                    setup.cursor = index;
                    BUTTONS[index]
                }),
                _ => None,
            };
            if let Some(answer) = action.and_then(|action| setup.run(action, canvas.window())) {
                return Ok(answer);
            }
        }
        if let Some(result) = setup.take_folder_result() {
            // macOS leaves the key window unset after the native dialog closes.
            canvas.window_mut().raise();
            if let Some(answer) = setup.finish_folder(result) {
                return Ok(answer);
            }
        }
    }
}

/// Holding a key repeats only cursor movement, never a choice.
fn moves_cursor(code: Scancode) -> bool {
    matches!(code, Scancode::Up | Scancode::Down | Scancode::Tab)
}

impl Setup {
    fn new(text: &'static Text) -> Self {
        Self {
            text,
            cursor: 0,
            notice: text.rom_missing.into(),
            folder: None,
        }
    }

    fn key(&mut self, code: Scancode) -> Option<Action> {
        match code {
            Scancode::Up => self.cursor = (self.cursor + BUTTONS.len() - 1) % BUTTONS.len(),
            Scancode::Down | Scancode::Tab => self.cursor = (self.cursor + 1) % BUTTONS.len(),
            Scancode::Return | Scancode::KpEnter | Scancode::Space => {
                return Some(BUTTONS[self.cursor]);
            }
            Scancode::Escape => return Some(Action::Quit),
            _ => {}
        }
        None
    }

    fn run(&mut self, action: Action, window: &Window) -> Option<RomSetup> {
        match action {
            Action::BuiltIn => return Some(RomSetup::BuiltIn),
            Action::Quit => return Some(RomSetup::Quit),
            Action::ChooseFolder => {
                let (send, receive) = mpsc::channel();
                show_open_folder_dialog(
                    None::<&Path>,
                    false,
                    window,
                    Box::new(move |result, _| {
                        let _ = send.send(result);
                    }),
                );
                self.folder = Some(receive);
            }
            Action::Open(url) => {
                self.notice = match sdl3::url::open_url(url) {
                    Ok(()) => self.text.page_opened.into(),
                    Err(_) => format!("{}\n{url}", self.text.page_failed),
                };
            }
        }
        None
    }

    fn take_folder_result(&mut self) -> Option<Result<Vec<PathBuf>, String>> {
        let result = match self.folder.as_ref()?.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("SDL dialog closed".into()),
            Ok(Err(DialogError::Canceled)) => Ok(Vec::new()),
            Ok(result) => result.map_err(problem),
        };
        self.folder = None;
        Some(result)
    }

    fn finish_folder(&mut self, result: Result<Vec<PathBuf>, String>) -> Option<RomSetup> {
        match result {
            Ok(mut paths) => {
                let path = paths.pop()?;
                if path.join("N88.ROM").is_file() {
                    return Some(RomSetup::Folder(path));
                }
                self.notice = self.text.folder_without_rom.into();
            }
            Err(error) => self.notice = format!("{}\n{error}", self.text.folder_failed),
        }
        None
    }

    fn draw(&self, canvas: &mut WindowCanvas) -> Result<(), String> {
        canvas.set_draw_color(BACKGROUND);
        canvas.clear();
        for (row, line) in wrap(&self.notice).iter().take(NOTICE_LINES).enumerate() {
            text(canvas, line, MARGIN, 10 + row as i32 * LINE_HEIGHT)?;
        }
        for (index, (label, detail)) in self.text.buttons.iter().enumerate() {
            let y = BUTTON_Y + index as i32 * BUTTON_PITCH;
            let face = if index == self.cursor { CURSOR } else { BUTTON };
            fill(canvas, BORDER, y, 0)?;
            fill(canvas, face, y, 1)?;
            if detail.is_empty() {
                text(canvas, label, MARGIN + 10, y + 15)?;
            } else {
                text(canvas, label, MARGIN + 10, y + 5)?;
                text(canvas, detail, MARGIN + 26, y + 25)?;
            }
        }
        text(canvas, self.text.compatibility, MARGIN, FOOTER_Y)?;
        text(
            canvas,
            self.text.hidden_folders,
            MARGIN,
            FOOTER_Y + LINE_HEIGHT,
        )
    }
}

fn hit(canvas: &WindowCanvas, x: f32, y: f32) -> Option<usize> {
    let (x, y) = logical_position(canvas, x, y)?;
    button_at(x, y)
}

fn button_at(x: f32, y: f32) -> Option<usize> {
    if !(MARGIN as f32..(WIDTH - MARGIN) as f32).contains(&x) {
        return None;
    }
    (0..BUTTONS.len()).find(|&index| {
        let top = BUTTON_Y + index as i32 * BUTTON_PITCH;
        (top as f32..(top + BUTTON_HEIGHT) as f32).contains(&y)
    })
}

/// Breaks text into lines that fit the window, also at each newline.
fn wrap(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        let mut used = 0;
        for character in paragraph.chars() {
            let width = cells(character.encode_utf8(&mut [0; 4]));
            if used + width > CELLS {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            line.push(character);
            used += width;
        }
        lines.push(line);
    }
    lines
}

/// Width in half-width characters: one per Shift-JIS byte.
fn cells(text: &str) -> usize {
    SHIFT_JIS.encode(text).0.len()
}

fn text(canvas: &mut WindowCanvas, text: &str, x: i32, y: i32) -> Result<(), String> {
    draw_sjis(canvas, &SHIFT_JIS.encode(text).0, x, y, WIDTH)
}

/// Fills a button-sized rectangle, shrunk by `inset` on every side.
fn fill(canvas: &mut WindowCanvas, color: Color, y: i32, inset: i32) -> Result<(), String> {
    canvas.set_draw_color(color);
    canvas
        .fill_rect(FRect::new(
            (MARGIN + inset) as f32,
            (y + inset) as f32,
            (WIDTH - 2 * (MARGIN + inset)) as f32,
            (BUTTON_HEIGHT - 2 * inset) as f32,
        ))
        .map_err(problem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_stack_vertically_inside_the_window() {
        let x = WIDTH as f32 / 2.0;
        for index in 0..BUTTONS.len() {
            let y = (BUTTON_Y + index as i32 * BUTTON_PITCH) as f32;
            assert_eq!(button_at(x, y), Some(index));
            assert_eq!(button_at(x, y + BUTTON_HEIGHT as f32), None);
        }
        assert_eq!(button_at(0.0, BUTTON_Y as f32), None);
        const { assert!(FOOTER_Y + 2 * LINE_HEIGHT <= HEIGHT) };
    }

    #[test]
    fn fixed_text_fits_the_window() {
        for words in [&JAPANESE, &ENGLISH] {
            for (label, detail) in words.buttons {
                assert!(cells(label) * 8 + 20 <= CELLS * 8, "{label}");
                assert!(cells(detail) * 8 + 36 <= CELLS * 8, "{detail}");
            }
            // Fixed lines fit whole: wrapping would split English words.
            for line in [
                words.compatibility,
                words.hidden_folders,
                words.page_opened,
                words.page_failed,
                words.folder_without_rom,
                words.folder_failed,
            ]
            .into_iter()
            .chain(words.rom_missing.lines())
            {
                assert!(cells(line) <= CELLS, "{line}");
            }
            assert!(words.rom_missing.lines().count() <= NOTICE_LINES);
        }
    }

    #[test]
    fn only_a_japanese_system_gets_japanese_text() {
        for (language, title) in [
            (Some("ja"), JAPANESE.title),
            (Some("en"), ENGLISH.title),
            (Some("fr"), ENGLISH.title),
            (None, ENGLISH.title),
        ] {
            assert_eq!(Text::for_language(language).title, title, "{language:?}");
        }
    }

    #[test]
    fn long_text_wraps_without_losing_characters() {
        let text = "あ".repeat(CELLS);
        let lines = wrap(&text);
        assert!(lines.iter().all(|line| cells(line) <= CELLS));
        assert_eq!(lines.concat(), text);
    }

    #[test]
    fn keys_move_through_the_choices_and_pick_one() {
        let mut setup = Setup::new(&ENGLISH);
        assert_eq!(setup.key(Scancode::Return), Some(Action::BuiltIn));
        assert_eq!(setup.key(Scancode::Down), None);
        assert_eq!(setup.key(Scancode::Return), Some(Action::ChooseFolder));
        setup.key(Scancode::Up);
        setup.key(Scancode::Up);
        assert_eq!(setup.key(Scancode::Return), Some(Action::Quit));
        assert_eq!(setup.key(Scancode::Escape), Some(Action::Quit));
    }

    #[test]
    fn only_cursor_movement_repeats_while_a_key_is_held() {
        assert!(moves_cursor(Scancode::Down));
        assert!(!moves_cursor(Scancode::Return));
        assert!(!moves_cursor(Scancode::Escape));
    }

    #[test]
    fn a_folder_without_the_rom_keeps_the_window_open() {
        let mut setup = Setup::new(&ENGLISH);
        let missing = std::env::temp_dir().join("pc88air-no-such-folder");
        assert_eq!(setup.finish_folder(Ok(vec![missing])), None);
        assert_eq!(setup.notice, ENGLISH.folder_without_rom);
    }

    #[test]
    fn canceling_the_folder_dialog_keeps_the_notice() {
        let mut setup = Setup::new(&ENGLISH);
        let before = setup.notice.clone();
        assert_eq!(setup.finish_folder(Ok(Vec::new())), None);
        assert_eq!(setup.notice, before);
    }
}
