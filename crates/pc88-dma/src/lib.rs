//! Text DMA address generation and bus arbitration.

const TEXT_CHANNEL: usize = 2;
const TEXT_ENABLE: u8 = 1 << TEXT_CHANNEL;
const AUTO_LOAD: u8 = 0x80;
const UPDATE: u8 = 0x10;

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default)]
struct Channel {
    address: u16,
    count: u16,
}

/// A pending text byte and the associated CPU bus hold.
#[derive(Clone, Copy, Debug, Eq, PartialEq, bincode::Encode, bincode::Decode)]
pub struct TextTransfer {
    address: u16,
    sequence: u64,
    cpu_wait_tstates: u8,
}

impl TextTransfer {
    pub const fn address(self) -> u16 {
        self.address
    }

    pub const fn cpu_wait_tstates(self) -> u8 {
        self.cpu_wait_tstates
    }
}

/// The PC-8801 DMA registers and progress for text channel 2.
#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
pub struct Dma {
    channels: [Channel; 4],
    mode: u8,
    high_byte: bool,
    status: u8,
    text_offset: u16,
    text_block_done: bool,
    pending: Option<TextTransfer>,
    sequence: u64,
}

impl Dma {
    pub fn write_port(&mut self, port: u8, value: u8) {
        if port == 0x68 {
            self.mode = value;
            self.high_byte = false;
            if self.mode & AUTO_LOAD == 0 {
                self.status &= !UPDATE;
            }
            if self.mode & TEXT_ENABLE == 0 {
                self.pending = None;
            }
            return;
        }
        let Some((channel, count)) = Self::register(port) else {
            return;
        };
        let channel_registers = &mut self.channels[channel];
        let register = if count {
            &mut channel_registers.count
        } else {
            &mut channel_registers.address
        };
        let mut bytes = register.to_le_bytes();
        bytes[usize::from(self.high_byte)] = value;
        *register = u16::from_le_bytes(bytes);
        self.high_byte = !self.high_byte;
        if channel == TEXT_CHANNEL {
            self.text_offset = 0;
            self.text_block_done = false;
            self.pending = None;
        }
    }

    pub fn read_port(&mut self, port: u8) -> u8 {
        if port == 0x68 {
            let status = self.status;
            self.status &= UPDATE;
            return status;
        }
        let Some((channel, count)) = Self::register(port) else {
            return 0xff;
        };
        let registers = self.channels[channel];
        let register = if count {
            registers.count
        } else {
            registers.address
        };
        let value = register.to_le_bytes()[usize::from(self.high_byte)];
        self.high_byte = !self.high_byte;
        value
    }

    /// Clears the auto-load update flag at vertical retrace.
    pub fn begin_vertical_retrace(&mut self) {
        self.status &= !UPDATE;
        self.text_block_done = false;
    }

    /// Requests one memory read on the enabled text DMA channel.
    pub fn request_text_byte(&mut self, cpu_wait_tstates: u8) -> Option<TextTransfer> {
        if let Some(request) = self.pending {
            return Some(request);
        }
        if self.text_block_done || self.text_transfer_len().is_none() {
            return None;
        }
        let sequence = self.sequence.checked_add(1)?;
        let transfer = TextTransfer {
            address: self.channels[TEXT_CHANNEL]
                .address
                .wrapping_add(self.text_offset),
            sequence,
            cpu_wait_tstates,
        };
        self.sequence = sequence;
        self.pending = Some(transfer);
        Some(transfer)
    }

    /// Completes a pending read and latches terminal count on the final byte.
    pub fn complete_text_byte(&mut self, transfer: TextTransfer) -> bool {
        if self.pending != Some(transfer) {
            return false;
        }
        self.pending = None;
        if self.text_offset == self.text_count() {
            self.text_offset = 0;
            self.text_block_done = true;
            self.status |= TEXT_ENABLE;
            if self.mode & AUTO_LOAD != 0 {
                self.status |= UPDATE;
            }
        } else {
            self.text_offset += 1;
        }
        true
    }

    pub const fn text_count(&self) -> u16 {
        self.channels[TEXT_CHANNEL].count & 0x3fff
    }

    /// Returns the programmed block length when text DMA is enabled.
    pub fn text_transfer_len(&self) -> Option<usize> {
        let count = self.text_count();
        (self.mode & TEXT_ENABLE != 0 && count != 0).then_some(usize::from(count) + 1)
    }

    /// The first address and the length of the block that text DMA reads,
    /// which wraps around FFFFh.
    pub fn text_block(&self) -> Option<(u16, usize)> {
        let length = self.text_transfer_len()?;
        Some((self.channels[TEXT_CHANNEL].address, length))
    }

    /// The addresses that text DMA has yet to read before its block ends.
    pub fn remaining_text_addresses(&self) -> impl ExactSizeIterator<Item = u16> {
        let end = if self.text_block_done {
            0
        } else {
            self.text_transfer_len().unwrap_or(0)
        };
        let first = self.channels[TEXT_CHANNEL].address;
        (usize::from(self.text_offset)..end).map(move |offset| first.wrapping_add(offset as u16))
    }

    fn register(port: u8) -> Option<(usize, bool)> {
        (0x60..=0x67)
            .contains(&port)
            .then(|| (usize::from((port - 0x60) >> 1), port & 1 != 0))
    }
}
