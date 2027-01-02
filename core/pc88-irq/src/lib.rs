//! PC-8801 priority interrupt controller.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Source {
    ReceiveReady = 0,
    VerticalRetrace = 1,
    PeriodicClock = 2,
    Expansion3 = 3,
    SoundTimer = 4,
    Expansion5 = 5,
    Expansion6 = 6,
    Expansion7 = 7,
}

impl Source {
    const LEVELS: [Self; 8] = [
        Self::ReceiveReady,
        Self::VerticalRetrace,
        Self::PeriodicClock,
        Self::Expansion3,
        Self::SoundTimer,
        Self::Expansion5,
        Self::Expansion6,
        Self::Expansion7,
    ];

    const fn mask(self) -> u8 {
        1 << self as u8
    }

    pub const fn vector(self) -> u8 {
        (self as u8) * 2
    }
}

/// Holds pending edges and selects the lowest enabled level number.
#[derive(bincode::Encode, bincode::Decode, Debug)]
pub struct InterruptController {
    pending: u8,
    enabled: u8,
    limit: u8,
}

impl Default for InterruptController {
    fn default() -> Self {
        Self {
            pending: 0,
            enabled: 0xe8,
            limit: 7,
        }
    }
}

impl InterruptController {
    pub fn request(&mut self, source: Source) {
        self.pending |= source.mask() & self.enabled;
    }

    pub fn clear(&mut self, source: Source) {
        self.pending &= !source.mask();
    }

    /// Applies the priority threshold written at port E4.
    pub fn write_control(&mut self, value: u8) {
        self.limit = if value & 8 == 0 { value & 7 } else { 7 };
    }

    /// Applies the interrupt enables written at port E6.
    pub fn write_mask(&mut self, value: u8) {
        let enabled = (value & 2) | ((value & 1) << 2) | ((value & 4) >> 2);
        self.enabled = (self.enabled & !7) | enabled;
        self.pending &= enabled | !7;
    }

    /// Applies the YM2608 interrupt mask from the miscellaneous control port.
    pub fn set_sound_masked(&mut self, masked: bool) {
        let mask = Source::SoundTimer.mask();
        if masked {
            // A latched sound edge remains available when unmasked.
            self.enabled &= !mask;
        } else {
            self.enabled |= mask;
        }
    }

    pub fn sound_masked(&self) -> bool {
        self.enabled & Source::SoundTimer.mask() == 0
    }

    pub fn selected(&self) -> Option<Source> {
        let level = (self.pending & self.enabled).trailing_zeros() as u8;
        (level < self.limit).then(|| Source::LEVELS[usize::from(level)])
    }

    /// Clears the acknowledged level and holds further IRQs until E4 is written.
    pub fn acknowledge(&mut self) -> Option<u8> {
        let selected = self.selected()?;
        self.clear(selected);
        self.limit = 0;
        Some(selected.vector())
    }
}
