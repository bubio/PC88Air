//! Extended RAM cards behind ports E2h/E3h, banked over 0000h-7FFFh.
//!
//! Follows Bubilator88Core: a card holds four 32 KB banks (128 KB), up to four
//! cards decode E3h as a plain 4-bit bank number, and eight cards (1 MB) use
//! the QUASI88-style 5-bit bank number with F0h-F7h reading back banks 0-7.

pub(crate) const BANK_BYTES: usize = 0x8000;
const BANKS_PER_CARD: usize = 4;

#[derive(bincode::Encode, bincode::Decode, Clone, Debug)]
pub(crate) struct ExtRam {
    cards: usize,
    banks: Box<[u8]>,
    read_enabled: bool,
    write_enabled: bool,
    /// Flat bank number; `None` when E3h selected nothing installed.
    selected: Option<usize>,
}

impl ExtRam {
    /// Returns `None` for 0 cards and for counts the E3h decode has no rule for.
    pub(crate) fn new(cards: u8) -> Option<Self> {
        let cards = usize::from(cards);
        if !matches!(cards, 1..=4 | 8) {
            return None;
        }
        Some(Self {
            cards,
            banks: vec![0; cards * BANKS_PER_CARD * BANK_BYTES].into_boxed_slice(),
            read_enabled: false,
            write_enabled: false,
            selected: Some(0),
        })
    }

    pub(crate) fn write_control(&mut self, value: u8) {
        self.read_enabled = value & 0x01 != 0;
        self.write_enabled = value & 0x10 != 0;
    }

    pub(crate) fn read_control(&self) -> u8 {
        let control = u8::from(self.read_enabled) | if self.write_enabled { 0x10 } else { 0 };
        !control | 0xee
    }

    pub(crate) fn select(&mut self, value: u8) {
        let total = self.cards * BANKS_PER_CARD;
        self.selected = if self.cards <= 4 {
            Some(usize::from(value & 0x0f)).filter(|bank| *bank < total)
        } else if value & 0xf8 == 0xf0 {
            // Software saves E3h with IN and restores it with OUT, so the
            // read-back values of banks 0-7 must select banks 0-7 again.
            Some(usize::from(value & 7))
        } else if value & 0x08 == 0 {
            Some(usize::from(((value & 0x30) >> 1) | (value & 7)))
        } else {
            None
        };
    }

    pub(crate) fn read_select(&self) -> u8 {
        let Some(bank) = self.selected else {
            return 0xff;
        };
        if self.cards <= 4 || bank < 8 {
            bank as u8 | 0xf0
        } else {
            (((bank & 0x18) << 1) | (bank & 7)) as u8
        }
    }

    pub(crate) fn read(&self, address: u16) -> Option<u8> {
        let bank = self.selected.filter(|_| self.read_enabled)?;
        Some(self.banks[bank * BANK_BYTES + usize::from(address)])
    }

    /// Whether the card hides main RAM from reads or writes.
    pub(crate) fn is_mapped(&self) -> bool {
        self.selected.is_some() && (self.read_enabled || self.write_enabled)
    }

    /// The byte a write to `address` would replace, when it goes to the card.
    pub(crate) fn write_target(&self, address: u16) -> Option<u8> {
        let bank = self.selected.filter(|_| self.write_enabled)?;
        Some(self.banks[bank * BANK_BYTES + usize::from(address)])
    }

    /// Returns whether the write went to the card instead of main RAM.
    pub(crate) fn write(&mut self, address: u16, value: u8) -> bool {
        let Some(bank) = self.selected.filter(|_| self.write_enabled) else {
            return false;
        };
        self.banks[bank * BANK_BYTES + usize::from(address)] = value;
        true
    }

    /// The front-panel reset keeps the contents and drops the port state. A
    /// different capacity is a refit, which starts empty as in Bubilator88.
    pub(crate) fn take_contents_from(&mut self, previous: &mut Self) {
        if self.cards == previous.cards {
            std::mem::swap(&mut self.banks, &mut previous.banks);
        }
    }
}
