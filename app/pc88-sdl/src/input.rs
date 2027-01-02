use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};

use pc88_app::{Key, Runtime, RuntimeRequest};
use sdl3::gamepad::{Axis, Button};
use sdl3::keyboard::{Mod, Scancode};

use crate::gamepad::{GamepadInput, KeyConfig};

/// Set while a menu has the keyboard. The native hook takes no Rust state.
#[cfg(windows)]
static CURSOR_KEYS_REPEAT: AtomicBool = AtomicBool::new(false);

pub(crate) struct WindowKeys;

impl WindowKeys {
    pub(crate) fn install(_window: &sdl3::video::Window) -> Self {
        #[cfg(windows)]
        {
            use sdl3::sys::{properties, system, video};
            // The main-thread hook receives the live SDL window's native handle.
            unsafe {
                let properties = video::SDL_GetWindowProperties(_window.raw());
                let hwnd = properties::SDL_GetPointerProperty(
                    properties,
                    video::SDL_PROP_WINDOW_WIN32_HWND_POINTER,
                    std::ptr::null_mut(),
                );
                system::SDL_SetWindowsMessageHook(Some(filter_native_repeat), hwnd);
            }
        }
        Self
    }

    /// Lets held cursor keys repeat, for as long as a menu has the keyboard.
    pub(crate) fn repeat_cursor_keys(_enabled: bool) {
        #[cfg(windows)]
        CURSOR_KEYS_REPEAT.store(_enabled, Ordering::Relaxed);
    }
}

impl Drop for WindowKeys {
    fn drop(&mut self) {
        Self::repeat_cursor_keys(false);
        #[cfg(windows)]
        // Remove the main-thread hook before releasing the window.
        unsafe {
            sdl3::sys::system::SDL_SetWindowsMessageHook(None, std::ptr::null_mut());
        }
    }
}

#[cfg(windows)]
unsafe extern "C" fn filter_native_repeat(
    hwnd: *mut std::ffi::c_void,
    message: *mut sdl3::sys::system::MSG,
) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        VK_DOWN, VK_LEFT, VK_RIGHT, VK_TAB, VK_UP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, WM_KEYDOWN, WM_SYSKEYDOWN};

    // SDL's opaque MSG is a Win32 MSG valid during the callback.
    let message = unsafe { &*message.cast::<MSG>() };
    let repeat = message.hwnd == hwnd
        && matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN)
        && message.lParam & (1 << 30) != 0;
    // SDL can reset its key state when a native dialog takes focus, and would
    // then report a repeat as a fresh press. Only cursor keys may risk that.
    !repeat
        || (CURSOR_KEYS_REPEAT.load(Ordering::Relaxed)
            && [VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_TAB]
                .iter()
                .any(|&key| message.wParam == usize::from(key)))
}

/// Host keys and controller buttons published to the guest matrix.
///
/// `blocked` holds keys that were already down when the game screen regained
/// the keyboard. SDL's Cocoa backend resets its key state on focus changes, so
/// the OS repeat of such a key would otherwise arrive as a fresh press.
#[derive(Debug, Default)]
pub(crate) struct KeyboardInput {
    held: HashMap<Scancode, Key>,
    blocked: HashSet<Scancode>,
    pad: GamepadInput,
    dirty: bool,
}

impl KeyboardInput {
    pub(crate) fn new(keys: KeyConfig) -> Self {
        Self {
            pad: GamepadInput::new(keys),
            ..Self::default()
        }
    }

    pub(crate) fn pad_button(&mut self, pad: u32, button: Button, pressed: bool) {
        self.dirty |= self.pad.button(pad, button, pressed);
    }

    pub(crate) fn pad_axis(&mut self, pad: u32, axis: Axis, value: i16, accepts_press: bool) {
        self.dirty |= self.pad.axis(pad, axis, value, accepts_press);
    }

    pub(crate) fn pad_removed(&mut self, pad: u32) {
        self.dirty |= self.pad.remove(pad);
    }

    pub(crate) fn press(&mut self, code: Scancode) {
        if self.blocked.contains(&code) {
            return;
        }
        if let Some(key) = matrix_key(code)
            && self.held.insert(code, key).is_none()
        {
            self.dirty = true;
        }
    }

    pub(crate) fn release(&mut self, code: Scancode) {
        if self.blocked.remove(&code) {
            return;
        }
        self.dirty |= self.held.remove(&code).is_some();
    }

    pub(crate) fn clear(&mut self) {
        self.dirty |= !self.held.is_empty();
        self.held.clear();
        self.blocked.clear();
        self.dirty |= self.pad.clear();
    }

    /// Ignores keys that are physically down until they are released once.
    pub(crate) fn resume(&mut self, physically_held: impl IntoIterator<Item = Scancode>) {
        self.blocked.extend(physically_held);
    }

    pub(crate) fn publish(&mut self, runtime: &Runtime) -> bool {
        if self.dirty {
            // The runtime merges a key that both sources hold.
            let keys = self.held.values().copied().chain(self.pad.keys()).collect();
            self.dirty = runtime.request(RuntimeRequest::Keyboard(keys)).is_err();
        }
        !self.dirty
    }

    /// Queues the release before routing the next key to a control.
    pub(crate) fn suspend(&mut self, runtime: &Runtime) -> bool {
        self.clear();
        self.publish(runtime)
    }
}

/// Command combinations belong to macOS (menus, Cmd+Q, Cmd+W); the guest has no
/// Command key, and SDL reports the letter before the menu acts on it.
pub(crate) fn host_shortcut(keymod: Mod) -> bool {
    cfg!(target_os = "macos") && keymod.intersects(Mod::LGUIMOD | Mod::RGUIMOD)
}

/// Matrix keys that are physically down right now.
///
/// Windows filters native repeats in its message hook, so it reports none.
#[cfg(target_os = "macos")]
pub(crate) fn physically_held() -> Vec<Scancode> {
    /// `kCGEventSourceStateCombinedSessionState`.
    const COMBINED_SESSION_STATE: i32 = 0;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
    }

    MAC_KEYS
        .iter()
        // SAFETY: The function only reads the session's key state for a
        // virtual key code and has no other precondition.
        .filter(|(virtual_key, _)| unsafe {
            CGEventSourceKeyState(COMBINED_SESSION_STATE, *virtual_key)
        })
        .map(|&(_, code)| code)
        .collect()
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn physically_held() -> Vec<Scancode> {
    Vec::new()
}

/// macOS virtual key codes (`kVK_*`) for the keys `matrix_key` handles, paired
/// with the scancode SDL's Cocoa backend reports for them.
///
/// Caps Lock is left out: its key state is the lock, not the key, and SDL
/// reports each toggle as a press. Help has no Mac key of its own; SDL reports
/// the Help key of older Mac keyboards as Insert.
#[cfg(any(target_os = "macos", test))]
const MAC_KEYS: &[(u16, Scancode)] = {
    use Scancode::*;
    &[
        (0x00, A),
        (0x0b, B),
        (0x08, C),
        (0x02, D),
        (0x0e, E),
        (0x03, F),
        (0x05, G),
        (0x04, H),
        (0x22, I),
        (0x26, J),
        (0x28, K),
        (0x25, L),
        (0x2e, M),
        (0x2d, N),
        (0x1f, O),
        (0x23, P),
        (0x0c, Q),
        (0x0f, R),
        (0x01, S),
        (0x11, T),
        (0x20, U),
        (0x09, V),
        (0x0d, W),
        (0x07, X),
        (0x10, Y),
        (0x06, Z),
        (0x12, _1),
        (0x13, _2),
        (0x14, _3),
        (0x15, _4),
        (0x17, _5),
        (0x16, _6),
        (0x1a, _7),
        (0x1c, _8),
        (0x19, _9),
        (0x1d, _0),
        (0x52, Kp0),
        (0x53, Kp1),
        (0x54, Kp2),
        (0x55, Kp3),
        (0x56, Kp4),
        (0x57, Kp5),
        (0x58, Kp6),
        (0x59, Kp7),
        (0x5b, Kp8),
        (0x5c, Kp9),
        (0x43, KpMultiply),
        (0x45, KpPlus),
        (0x41, KpPeriod),
        (0x4e, KpMinus),
        (0x4b, KpDivide),
        (0x4c, KpEnter),
        (0x24, Return),
        (0x32, Grave),
        (0x21, LeftBracket),
        (0x2a, Backslash),
        (0x5d, International3),
        (0x1e, RightBracket),
        (0x18, Equals),
        (0x1b, Minus),
        (0x27, Apostrophe),
        (0x29, Semicolon),
        (0x2b, Comma),
        (0x2f, Period),
        (0x2c, Slash),
        (0x5e, International1),
        (0x73, Home),
        (0x7e, Up),
        (0x7c, Right),
        (0x7d, Down),
        (0x7b, Left),
        (0x75, Delete),
        (0x72, Insert),
        (0x3a, LAlt),
        (0x3d, RAlt),
        (0x38, LShift),
        (0x3c, RShift),
        (0x3b, LCtrl),
        (0x3e, RCtrl),
        (0x31, Space),
        (0x35, Escape),
        (0x30, Tab),
        (0x33, Backspace),
        (0x7a, F1),
        (0x78, F2),
        (0x63, F3),
        (0x76, F4),
        (0x60, F5),
        (0x61, F6),
        (0x62, F7),
        (0x64, F8),
        (0x65, F9),
        (0x6d, F10),
    ]
};

fn matrix_key(code: Scancode) -> Option<Key> {
    use Scancode::*;

    let scan = code as u16;
    let (row, bit) = match code {
        _ if (A as u16..=Z as u16).contains(&scan) => {
            let index = scan as u8 - A as u8 + 17;
            (index / 8, index % 8)
        }
        _ if (_1 as u16..=_9 as u16).contains(&scan) => {
            let index = scan as u8 - _1 as u8 + 49;
            (index / 8, index % 8)
        }
        Scancode::_0 => (6, 0),
        _ if (Kp1 as u16..=Kp9 as u16).contains(&scan) => {
            let index = scan as u8 - Kp1 as u8 + 1;
            (index / 8, index % 8)
        }
        Kp0 => (0, 0),
        KpMultiply => (1, 2),
        KpPlus => (1, 3),
        KpPeriod => (1, 6),
        Return | KpEnter => (1, 7),
        Grave => (2, 0),
        LeftBracket => (5, 3),
        Backslash | International3 => (5, 4),
        RightBracket => (5, 5),
        Equals => (5, 6),
        Minus => (5, 7),
        Apostrophe => (7, 2),
        Semicolon => (7, 3),
        Comma => (7, 4),
        Period => (7, 5),
        Slash | International1 => (7, 6),
        Home => (8, 0),
        Up => (8, 1),
        Right => (8, 2),
        Delete => (8, 3),
        LAlt | RAlt => (8, 4),
        LShift | RShift => (8, 6),
        LCtrl | RCtrl => (8, 7),
        _ if (F1 as u16..=F5 as u16).contains(&scan) => (9, scan as u8 - F1 as u8 + 1),
        Space => (9, 6),
        Escape => (9, 7),
        Tab => (10, 0),
        Down => (10, 1),
        Left => (10, 2),
        Help => (10, 3),
        KpMinus => (10, 5),
        KpDivide => (10, 6),
        CapsLock => (10, 7),
        _ if (F6 as u16..=F10 as u16).contains(&scan) => (12, scan as u8 - F6 as u8),
        Backspace => (12, 5),
        Insert => (12, 6),
        _ => return None,
    };
    Key::new(row, bit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard() -> KeyboardInput {
        KeyboardInput::default()
    }

    #[cfg(windows)]
    #[test]
    fn native_repeats_reach_sdl_only_for_cursor_keys_in_a_menu() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_RETURN};
        use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, WM_KEYDOWN};

        let passes = |key: u16, repeat: bool| {
            let mut message = MSG {
                message: WM_KEYDOWN,
                wParam: usize::from(key),
                lParam: isize::from(repeat) << 30,
                ..Default::default()
            };
            // The hook only reads the message, which outlives the call.
            unsafe { filter_native_repeat(std::ptr::null_mut(), (&raw mut message).cast()) }
        };

        assert!(passes(VK_DOWN, false));
        assert!(!passes(VK_DOWN, true));
        WindowKeys::repeat_cursor_keys(true);
        assert!(passes(VK_DOWN, true));
        assert!(!passes(VK_RETURN, true));
        WindowKeys::repeat_cursor_keys(false);
        assert!(!passes(VK_DOWN, true));
    }

    #[test]
    fn resume_blocks_the_keys_held_at_that_moment() {
        let mut input = keyboard();

        input.resume([Scancode::A, Scancode::Return]);

        assert_eq!(
            input.blocked,
            HashSet::from([Scancode::A, Scancode::Return])
        );
        assert!(input.held.is_empty());
        assert!(!input.dirty);
    }

    #[test]
    fn a_blocked_press_changes_nothing() {
        let mut input = keyboard();
        input.resume([Scancode::A]);

        input.press(Scancode::A);

        assert!(input.held.is_empty());
        assert!(!input.dirty);
        assert!(input.blocked.contains(&Scancode::A));
    }

    #[test]
    fn a_blocked_release_only_lifts_the_block() {
        let mut input = keyboard();
        input.resume([Scancode::A]);

        input.release(Scancode::A);

        assert!(input.blocked.is_empty());
        assert!(input.held.is_empty());
        assert!(!input.dirty);
    }

    #[test]
    fn a_press_after_the_release_reaches_the_guest() {
        let mut input = keyboard();
        input.resume([Scancode::A]);
        input.release(Scancode::A);

        input.press(Scancode::A);

        assert_eq!(
            input.held.get(&Scancode::A),
            matrix_key(Scancode::A).as_ref()
        );
        assert!(input.dirty);
    }

    #[test]
    fn other_keys_pass_while_one_is_blocked() {
        let mut input = keyboard();
        input.resume([Scancode::A]);

        input.press(Scancode::B);

        assert!(input.held.contains_key(&Scancode::B));
        assert!(input.dirty);
    }

    /// `suspend` empties the block through `clear` before publishing.
    #[test]
    fn clear_empties_the_block() {
        let mut input = keyboard();
        input.press(Scancode::B);
        input.resume([Scancode::A]);

        input.clear();

        assert!(input.blocked.is_empty());
        assert!(input.held.is_empty());
        assert!(input.dirty);
    }

    #[test]
    fn command_combinations_stay_with_the_host_on_macos() {
        assert_eq!(host_shortcut(Mod::LGUIMOD), cfg!(target_os = "macos"));
        assert_eq!(
            host_shortcut(Mod::RGUIMOD | Mod::LSHIFTMOD),
            cfg!(target_os = "macos")
        );
        assert!(!host_shortcut(Mod::NOMOD));
        assert!(!host_shortcut(Mod::LALTMOD | Mod::LCTRLMOD));
    }

    #[test]
    fn every_mac_key_is_a_distinct_matrix_key() {
        let virtual_keys: HashSet<_> = MAC_KEYS.iter().map(|(key, _)| key).collect();
        let codes: HashSet<_> = MAC_KEYS.iter().map(|(_, code)| code).collect();

        assert_eq!(virtual_keys.len(), MAC_KEYS.len());
        assert_eq!(codes.len(), MAC_KEYS.len());
        for (virtual_key, code) in MAC_KEYS {
            assert!(
                matrix_key(*code).is_some(),
                "kVK {virtual_key:#04x} maps to {code:?}, which the guest lacks"
            );
        }
    }
}
