//! Controller buttons pressed as guest keys, assigned in a hand-edited file.
//!
//! The guest sees only keyboard matrix keys, like Bubilator88's controller
//! support: a button holds its keys down while it is held.

use std::collections::{HashMap, HashSet};

use pc88_app::Key;
use sdl3::gamepad::{Axis, Button};

/// The file written when none exists yet; every line can be edited.
pub const DEFAULT_KEY_CONFIG: &str = "\
# PC88Air controller keys
#
# <button> = <PC-88 key>[+<PC-88 key>...]
# Keys joined with + are pressed together. An empty value assigns nothing.
# Changes take effect the next time PC88Air starts.
#
# Buttons: up down left right a b x y lb rb lt rt back start ls rs
#   a, b, x and y are the bottom, right, left and top face buttons.
#   The left stick moves like up, down, left and right.
# PC-88 keys: a-z 0-9 kp0-kp9 f1-f10 space return esc tab bs ins del
#   shift ctrl grph kana capslock stop copy help clr rollup rolldown
#   up down left right kpplus kpminus kpmultiply kpdivide kpequal
#   kpcomma kpperiod at yen caret minus colon semicolon comma period
#   slash underscore leftbracket rightbracket, or row-bit such as 9-6.
#
# STOP is left unassigned so that a stray press cannot break a BASIC program.

up = kp8
down = kp2
left = kp4
right = kp6
a = space
b = esc
x = return
y = z
lb = x
rb = shift
lt =
rt =
back =
start =
ls =
rs =
";

/// A control that can carry keys, named as in the key file.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PadButton {
    Up,
    Down,
    Left,
    Right,
    A,
    B,
    X,
    Y,
    LeftShoulder,
    RightShoulder,
    LeftTrigger,
    RightTrigger,
    Back,
    Start,
    LeftStick,
    RightStick,
}

impl PadButton {
    const NAMES: [(&str, Self); 16] = [
        ("up", Self::Up),
        ("down", Self::Down),
        ("left", Self::Left),
        ("right", Self::Right),
        ("a", Self::A),
        ("b", Self::B),
        ("x", Self::X),
        ("y", Self::Y),
        ("lb", Self::LeftShoulder),
        ("rb", Self::RightShoulder),
        ("lt", Self::LeftTrigger),
        ("rt", Self::RightTrigger),
        ("back", Self::Back),
        ("start", Self::Start),
        ("ls", Self::LeftStick),
        ("rs", Self::RightStick),
    ];

    fn from_name(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        Self::NAMES
            .iter()
            .find(|(known, _)| *known == name)
            .map(|&(_, button)| button)
    }

    /// SDL names buttons by position, so `a` is the bottom one on every pad.
    fn from_sdl(button: Button) -> Option<Self> {
        Some(match button {
            Button::DPadUp => Self::Up,
            Button::DPadDown => Self::Down,
            Button::DPadLeft => Self::Left,
            Button::DPadRight => Self::Right,
            Button::South => Self::A,
            Button::East => Self::B,
            Button::West => Self::X,
            Button::North => Self::Y,
            Button::LeftShoulder => Self::LeftShoulder,
            Button::RightShoulder => Self::RightShoulder,
            Button::Back => Self::Back,
            Button::Start => Self::Start,
            Button::LeftStick => Self::LeftStick,
            Button::RightStick => Self::RightStick,
            _ => return None,
        })
    }
}

/// Keys assigned to each controller button.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KeyConfig {
    keys: HashMap<PadButton, Vec<Key>>,
}

/// A key file read line by line, with the lines that were skipped.
#[derive(Debug, Default)]
pub struct LoadedKeyConfig {
    pub config: KeyConfig,
    pub warnings: Vec<String>,
}

impl KeyConfig {
    /// Parses `button = key+key` lines; unknown or invalid lines are reported
    /// and skipped, and buttons the text leaves out carry nothing.
    #[must_use]
    pub fn parse(text: &str) -> LoadedKeyConfig {
        let mut loaded = LoadedKeyConfig::default();
        // Windows editors may save UTF-8 with a byte order mark.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(['#', ';']) {
                continue;
            }
            match parse_line(line) {
                Some((button, keys)) => {
                    loaded.config.keys.insert(button, keys);
                }
                None => loaded
                    .warnings
                    .push(format!("line {}: ignored {line:?}", number + 1)),
            }
        }
        loaded
    }

    fn keys(&self, button: PadButton) -> &[Key] {
        self.keys.get(&button).map_or(&[], Vec::as_slice)
    }
}

fn parse_line(line: &str) -> Option<(PadButton, Vec<Key>)> {
    let (button, value) = line.split_once('=')?;
    let button = PadButton::from_name(button.trim())?;
    let value = value.trim();
    if value.is_empty() {
        return Some((button, Vec::new()));
    }
    let keys = value
        .split('+')
        .map(|name| Key::from_name(name.trim()))
        .collect::<Option<Vec<_>>>()?;
    Some((button, keys))
}

/// Where a held direction or button comes from on one controller.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Source {
    Button(PadButton),
    /// Left stick directions and analog triggers, which pass a threshold.
    Axis(PadButton),
}

/// Axis travel, out of 32767, that presses a direction or trigger.
const PRESS: i16 = 9830;
/// Travel below which a pressed one is released; the gap stops chatter.
const RELEASE: i16 = 6553;

/// Controller buttons currently held, by controller instance id.
#[derive(Debug, Default)]
pub(crate) struct GamepadInput {
    config: KeyConfig,
    held: HashSet<(u32, Source)>,
}

impl GamepadInput {
    pub(crate) fn new(config: KeyConfig) -> Self {
        Self {
            config,
            held: HashSet::new(),
        }
    }

    /// Returns whether the guest keys may have changed.
    pub(crate) fn button(&mut self, pad: u32, button: Button, pressed: bool) -> bool {
        PadButton::from_sdl(button)
            .is_some_and(|button| self.set(pad, Source::Button(button), pressed))
    }

    /// Returns whether the guest keys may have changed. Without
    /// `accepts_press` the axis can only release what it holds, so a stick
    /// returning to centre while the game lacks the keys is not lost.
    pub(crate) fn axis(&mut self, pad: u32, axis: Axis, value: i16, accepts_press: bool) -> bool {
        let pairs: &[(PadButton, i16)] = match axis {
            Axis::LeftX => &[
                (PadButton::Left, value.saturating_neg()),
                (PadButton::Right, value),
            ],
            // SDL reports up as negative.
            Axis::LeftY => &[
                (PadButton::Up, value.saturating_neg()),
                (PadButton::Down, value),
            ],
            Axis::TriggerLeft => &[(PadButton::LeftTrigger, value)],
            Axis::TriggerRight => &[(PadButton::RightTrigger, value)],
            Axis::RightX | Axis::RightY => &[],
        };
        let mut changed = false;
        for &(button, travel) in pairs {
            let source = Source::Axis(button);
            let held = self.held.contains(&(pad, source));
            let pressed = if held {
                travel > RELEASE
            } else {
                accepts_press && travel > PRESS
            };
            changed |= self.set(pad, source, pressed);
        }
        changed
    }

    /// Releases everything a disconnected controller held.
    pub(crate) fn remove(&mut self, pad: u32) -> bool {
        let before = self.held.len();
        self.held.retain(|&(id, _)| id != pad);
        self.held.len() != before
    }

    pub(crate) fn clear(&mut self) -> bool {
        let changed = !self.held.is_empty();
        self.held.clear();
        changed
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.held.iter().flat_map(|&(_, source)| {
            let (Source::Button(button) | Source::Axis(button)) = source;
            self.config.keys(button).iter().copied()
        })
    }

    fn set(&mut self, pad: u32, source: Source, pressed: bool) -> bool {
        if pressed {
            self.held.insert((pad, source))
        } else {
            self.held.remove(&(pad, source))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key {
        Key::from_name(name).unwrap()
    }

    fn input(text: &str) -> GamepadInput {
        GamepadInput::new(KeyConfig::parse(text).config)
    }

    fn held(input: &GamepadInput) -> HashSet<Key> {
        input.keys().collect()
    }

    #[test]
    fn the_default_file_parses_without_warnings() {
        assert!(KeyConfig::parse(DEFAULT_KEY_CONFIG).warnings.is_empty());
    }

    #[test]
    fn the_default_file_leaves_stop_unassigned() {
        let config = KeyConfig::parse(DEFAULT_KEY_CONFIG).config;
        assert!(!config.keys.values().flatten().any(|&k| k == key("stop")));
    }

    #[test]
    fn keys_joined_with_plus_are_pressed_together() {
        let mut pad = input("a = shift + z\n");
        pad.button(0, Button::South, true);
        assert_eq!(held(&pad), HashSet::from([key("shift"), key("z")]));
    }

    #[test]
    fn invalid_lines_are_reported_and_valid_ones_kept() {
        let loaded = KeyConfig::parse("a = space\nzz = esc\nb = nokey\nc\n");
        assert_eq!(
            (loaded.config.keys(PadButton::A), loaded.warnings.len()),
            (&[key("space")][..], 3)
        );
    }

    #[test]
    fn an_empty_value_assigns_nothing() {
        let mut pad = input("a =\n");
        pad.button(0, Button::South, true);
        assert!(held(&pad).is_empty());
    }

    #[test]
    fn a_release_lifts_the_keys() {
        let mut pad = input("a = space\n");
        pad.button(0, Button::South, true);
        pad.button(0, Button::South, false);
        assert!(held(&pad).is_empty());
    }

    #[test]
    fn the_stick_presses_past_the_threshold_and_holds_until_release() {
        let mut pad = input("up = kp8\n");
        pad.axis(0, Axis::LeftY, -(PRESS + 1), true);
        pad.axis(0, Axis::LeftY, -(RELEASE + 1), true);
        assert_eq!(held(&pad), HashSet::from([key("kp8")]));
    }

    #[test]
    fn the_stick_releases_below_the_release_threshold() {
        let mut pad = input("up = kp8\n");
        pad.axis(0, Axis::LeftY, -(PRESS + 1), true);
        pad.axis(0, Axis::LeftY, -RELEASE, true);
        assert!(held(&pad).is_empty());
    }

    #[test]
    fn the_stick_and_dpad_hold_a_direction_independently() {
        let mut pad = input("up = kp8\n");
        pad.button(0, Button::DPadUp, true);
        pad.axis(0, Axis::LeftY, i16::MIN, true);
        pad.button(0, Button::DPadUp, false);
        assert_eq!(held(&pad), HashSet::from([key("kp8")]));
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_first_line() {
        let loaded = KeyConfig::parse("\u{feff}up = kp8\n");
        assert_eq!(
            (loaded.config.keys(PadButton::Up), loaded.warnings.len()),
            (&[key("kp8")][..], 0)
        );
    }

    #[test]
    fn a_stick_that_cannot_press_still_releases() {
        let mut pad = input("up = kp8\n");
        pad.axis(0, Axis::LeftY, i16::MIN, true);
        pad.axis(0, Axis::LeftY, 0, false);
        assert!(held(&pad).is_empty());
    }

    #[test]
    fn a_stick_that_cannot_press_presses_nothing() {
        let mut pad = input("up = kp8\n");
        pad.axis(0, Axis::LeftY, i16::MIN, false);
        assert!(held(&pad).is_empty());
    }

    #[test]
    fn a_trigger_acts_as_a_button() {
        let mut pad = input("rt = tab\n");
        pad.axis(0, Axis::TriggerRight, i16::MAX, true);
        assert_eq!(held(&pad), HashSet::from([key("tab")]));
    }

    #[test]
    fn removing_a_controller_releases_only_its_buttons() {
        let mut pad = input("a = space\nb = esc\n");
        pad.button(1, Button::South, true);
        pad.button(2, Button::East, true);
        pad.remove(1);
        assert_eq!(held(&pad), HashSet::from([key("esc")]));
    }
}
