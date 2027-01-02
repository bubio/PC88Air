//! The active-low keyboard matrix presented at guest I/O ports 00–0E.

const ROWS: usize = 15;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Key {
    row: u8,
    bit: u8,
}

impl Key {
    /// Returns a key position when both indices fit the physical matrix.
    pub const fn new(row: u8, bit: u8) -> Option<Self> {
        if (row as usize) < ROWS && bit < 8 {
            Some(Self { row, bit })
        } else {
            None
        }
    }

    /// Looks up a key by the names the MCP key tool and the controller key file
    /// accept, or by `row-bit` (decimal or `0x` hex).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        let position = match name.as_bytes() {
            [byte @ b'a'..=b'z'] => 17 + byte - b'a',
            [byte @ b'0'..=b'9'] => 48 + byte - b'0',
            [b'k', b'p', byte @ b'0'..=b'9'] => byte - b'0',
            [b'f', byte @ b'1'..=b'5'] => 73 + byte - b'1',
            [b'f', byte @ b'6'..=b'9'] => 96 + byte - b'6',
            _ => match name.as_str() {
                "kpmultiply" => 10,
                "kpplus" => 11,
                "kpequal" => 12,
                "kpcomma" => 13,
                "kpperiod" => 14,
                "enter" | "return" | "kpenter" | "kpreturn" => 15,
                "at" => 16,
                "leftbracket" => 43,
                "yen" => 44,
                "rightbracket" => 45,
                "caret" => 46,
                "minus" => 47,
                "colon" => 58,
                "semicolon" => 59,
                "comma" => 60,
                "period" => 61,
                "slash" => 62,
                "underscore" => 63,
                "clr" => 64,
                "up" => 65,
                "right" => 66,
                "del" => 67,
                "grph" => 68,
                "kana" => 69,
                "shift" => 70,
                "ctrl" => 71,
                "stop" => 72,
                "space" => 78,
                "esc" | "escape" => 79,
                "tab" => 80,
                "down" => 81,
                "left" => 82,
                "help" => 83,
                "copy" => 84,
                "kpminus" => 85,
                "kpdivide" => 86,
                "capslock" => 87,
                "rolldown" => 88,
                "rollup" => 89,
                "f10" => 100,
                "bs" => 101,
                "ins" => 102,
                "del2" => 103,
                "henkan" => 104,
                "kettei" => 105,
                "pc" => 106,
                "zenkaku" => 107,
                _ => {
                    let (row, bit) = name.split_once('-')?;
                    return Self::new(parse_number(row)?, parse_number(bit)?);
                }
            },
        };
        Self::new(position / 8, position % 8)
    }
}

fn parse_number(number: &str) -> Option<u8> {
    match number.strip_prefix("0x") {
        Some(hex) => u8::from_str_radix(hex, 16).ok(),
        None => number.parse().ok(),
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
pub struct Keyboard {
    rows: [u8; ROWS],
}

impl Default for Keyboard {
    fn default() -> Self {
        Self { rows: [0xff; ROWS] }
    }
}

impl Keyboard {
    /// Reads a guest row. The unconnected row 15 is always high.
    pub fn read(&self, port: u8) -> u8 {
        self.rows
            .get(usize::from(port & 0x0f))
            .copied()
            .unwrap_or(0xff)
    }

    pub fn set(&mut self, key: Key, pressed: bool) {
        let row = &mut self.rows[usize::from(key.row)];
        let mask = 1 << key.bit;
        if pressed {
            *row &= !mask;
        } else {
            *row |= mask;
        }
    }

    pub fn pressed(&self, key: Key) -> bool {
        self.rows[usize::from(key.row)] & (1 << key.bit) == 0
    }

    pub fn release_all(&mut self) {
        self.rows.fill(0xff);
    }
}
