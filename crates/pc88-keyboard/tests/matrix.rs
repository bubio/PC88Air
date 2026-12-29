use pc88_keyboard::{Key, Keyboard};

#[test]
fn keys_are_active_low_and_independent_within_a_row() {
    let mut keyboard = Keyboard::default();
    let a = Key::new(1, 2).unwrap();
    let b = Key::new(1, 7).unwrap();
    keyboard.set(a, true);
    keyboard.set(b, true);
    assert_eq!(keyboard.read(1), 0x7b);
    assert_eq!(keyboard.read(0), 0xff);
    keyboard.set(a, false);
    assert_eq!(keyboard.read(1), 0x7f);
}

#[test]
fn release_all_restores_idle_state_on_every_row() {
    let mut keyboard = Keyboard::default();
    for row in 0..15 {
        keyboard.set(Key::new(row, row % 8).unwrap(), true);
    }
    keyboard.release_all();
    assert!((0..16).all(|port| keyboard.read(port) == 0xff));
    assert_eq!(Key::new(15, 0), None);
    assert_eq!(Key::new(0, 8), None);
}

/// The key names of each row from bit 0 up, as in Bubilator88Core.
const NAMES: [&str; 14] = [
    "kp0 kp1 kp2 kp3 kp4 kp5 kp6 kp7",
    "kp8 kp9 kpmultiply kpplus kpequal kpcomma kpperiod return",
    "at a b c d e f g",
    "h i j k l m n o",
    "p q r s t u v w",
    "x y z leftbracket yen rightbracket caret minus",
    "0 1 2 3 4 5 6 7",
    "8 9 colon semicolon comma period slash underscore",
    "clr up right del grph kana shift ctrl",
    "stop f1 f2 f3 f4 f5 space esc",
    "tab down left help copy kpminus kpdivide capslock",
    "rolldown rollup",
    "f6 f7 f8 f9 f10 bs ins del2",
    "henkan kettei pc zenkaku",
];

#[test]
fn every_key_name_has_its_place_in_the_matrix() {
    for (row, names) in (0..).zip(NAMES) {
        for (bit, name) in (0..).zip(names.split(' ')) {
            assert_eq!(Key::from_name(name), Key::new(row, bit), "{name}");
        }
    }
    for (alias, name) in [
        ("enter", "return"),
        ("kpenter", "return"),
        ("kpreturn", "return"),
        ("escape", "esc"),
        ("RollUp", "rollup"),
    ] {
        assert_eq!(Key::from_name(alias), Key::from_name(name), "{alias}");
    }
}

#[test]
fn a_key_can_be_named_by_its_row_and_bit() {
    assert_eq!(Key::from_name("9-6"), Key::new(9, 6));
    assert_eq!(Key::from_name("0x0A-3"), Key::new(10, 3));
    assert_eq!(Key::from_name("10-0x3"), Key::new(10, 3));
    for name in [
        "", "f0", "f11", "15-0", "0-8", "96", "9-", "-6", "9-6-1", "0xg-1",
    ] {
        assert_eq!(Key::from_name(name), None, "{name}");
    }
}

#[test]
fn a_key_reads_as_pressed_only_while_it_is_held() {
    let mut keyboard = Keyboard::default();
    let key = Key::new(3, 5).unwrap();
    let neighbour = Key::new(3, 4).unwrap();
    assert!(!keyboard.pressed(key));
    keyboard.set(key, true);
    assert!(keyboard.pressed(key));
    assert!(!keyboard.pressed(neighbour));
    keyboard.set(key, false);
    assert!(!keyboard.pressed(key));
}
