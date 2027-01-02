//! The asynchronous 8251 register interface used by the FA.

use pc88_time::GuestTick;

const TX_IDLE: u8 = 0x05;
const RX_READY: u8 = 0x02;
const OVERRUN: u8 = 0x10;
const ERRORS: u8 = 0x38;

/// A machine-visible transition at the supplied guest time.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct Event {
    pub tick: GuestTick,
    pub kind: EventKind,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventKind {
    ReceiveReady,
    ReceiveCleared,
    Transmit(u8),
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
pub struct Usart {
    mode: Option<u8>,
    command: u8,
    status: u8,
    received: u8,
}

impl Default for Usart {
    fn default() -> Self {
        Self {
            mode: None,
            command: 0,
            status: TX_IDLE,
            received: 0,
        }
    }
}

impl Usart {
    pub fn mode(&self) -> Option<u8> {
        self.mode
    }

    pub fn status(&self) -> u8 {
        self.status
    }

    pub fn receive_enabled(&self) -> bool {
        self.command & 4 != 0
    }

    /// Consumes a mode byte after reset, or a command after mode selection.
    pub fn write_control(&mut self, value: u8, tick: GuestTick) -> Option<Event> {
        if self.mode.is_none() {
            self.mode = Some(value);
        } else if value & 0x40 != 0 {
            let ready = self.status & RX_READY != 0;
            *self = Self::default();
            if ready {
                return Some(Event {
                    tick,
                    kind: EventKind::ReceiveCleared,
                });
            }
        } else {
            self.command = value;
            if value & 0x10 != 0 {
                self.status &= !ERRORS;
            }
        }
        None
    }

    /// Injects a byte at an external device's receive deadline.
    pub fn receive(&mut self, value: u8, tick: GuestTick) -> Option<Event> {
        self.received = value;
        if self.status & RX_READY != 0 {
            self.status |= OVERRUN;
            return None;
        }
        self.status |= RX_READY;
        Some(Event {
            tick,
            kind: EventKind::ReceiveReady,
        })
    }

    /// Reads the data register and lowers a previously asserted receive line.
    pub fn read_data(&mut self, tick: GuestTick) -> (u8, Option<Event>) {
        let event = (self.status & RX_READY != 0).then_some(Event {
            tick,
            kind: EventKind::ReceiveCleared,
        });
        self.status &= !RX_READY;
        (self.received, event)
    }

    /// Emits a transmit byte to the selected machine-side sink.
    pub fn write_data(&mut self, value: u8, tick: GuestTick) -> Option<Event> {
        self.status |= TX_IDLE;
        (self.command & 1 != 0).then_some(Event {
            tick,
            kind: EventKind::Transmit(value),
        })
    }
}
