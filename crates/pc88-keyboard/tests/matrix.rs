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
