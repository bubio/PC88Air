//! The cross-wired 8255 PIO pair used by the main and disk CPUs.

const HANDSHAKE_A_STROBE: u8 = 0x10;
const HANDSHAKE_A_ACK: u8 = 0x40;
const INPUT_A_FULL: u8 = 0x20;
const OUTPUT_A_EMPTY: u8 = 0x80;
const INTERRUPT_A: u8 = 0x08;
const HANDSHAKE_B: u8 = 0x04;
const BUFFER_B_FLAG: u8 = 0x02;
const INTERRUPT_B: u8 = 0x01;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Main,
    Sub,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Port {
    A,
    B,
    C,
    Control,
}

/// An access reported at the calling CPU's committed I/O boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Access {
    pub side: Side,
    pub port: Port,
    pub value: u8,
    pub write: bool,
    pub poll_boundary: bool,
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct Endpoint {
    output: [u8; 3],
    input_mask: [u8; 3],
    pending_data: [bool; 2],
    mode_a: u8,
    mode_b: bool,
    next_poll_boundary: bool,
}

impl Default for Endpoint {
    fn default() -> Self {
        Self {
            output: [0; 3],
            input_mask: [0xff; 3],
            pending_data: [false; 2],
            mode_a: 0,
            mode_b: false,
            next_poll_boundary: true,
        }
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
pub struct Pio {
    endpoints: [Endpoint; 2],
}

impl Pio {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Indicates whether a data port has a byte awaiting its peer.
    pub fn pending(&self, side: Side, port: Port) -> bool {
        self.endpoints[side as usize]
            .pending_data
            .get(port as usize)
            .copied()
            .unwrap_or(false)
    }

    /// The value port C reads as. Only the peer's accesses and writes by this
    /// side change it.
    pub fn status(&self, side: Side) -> u8 {
        let local = side as usize;
        let mask = self.endpoints[local].input_mask[2];
        (self.endpoints[local ^ 1].output[2].rotate_left(4) & mask)
            | (self.endpoints[local].output[2] & !mask)
    }

    /// Whether the next read of port C is a `poll_boundary`.
    pub fn at_poll_boundary(&self, side: Side) -> bool {
        self.endpoints[side as usize].next_poll_boundary
    }

    /// Sets what `at_poll_boundary` returns, to take back reads of port C or
    /// to count ones whose value came from `status`.
    pub fn set_poll_boundary(&mut self, side: Side, next: bool) {
        self.endpoints[side as usize].next_poll_boundary = next;
    }

    /// Reads the local port and commits data and handshake effects.
    pub fn read(&mut self, side: Side, port: Port) -> Access {
        let local = side as usize;
        let peer = local ^ 1;
        let index = port as usize;
        let mut poll_boundary = false;
        let endpoint = &self.endpoints[local];
        let value = match port {
            Port::A | Port::B => {
                let mask = endpoint.input_mask[index];
                let value = (self.endpoints[peer].output[index ^ 1] & mask)
                    | (endpoint.output[index] & !mask);
                let mut c = endpoint.output[2];
                if port == Port::A && endpoint.mode_a != 0 {
                    c &= !INPUT_A_FULL;
                    if c & HANDSHAKE_A_STROBE != 0 {
                        c &= !INTERRUPT_A;
                    }
                }
                if port == Port::B && endpoint.mode_b {
                    c &= !BUFFER_B_FLAG;
                    if c & HANDSHAKE_B != 0 {
                        c &= !INTERRUPT_B;
                    }
                }
                self.set_c(local, c);
                if mask == 0xff {
                    self.endpoints[peer].pending_data[index ^ 1] = false;
                }
                value
            }
            Port::C => {
                let value = self.status(side);
                poll_boundary = endpoint.next_poll_boundary;
                self.endpoints[local].next_poll_boundary = !poll_boundary;
                value
            }
            Port::Control => 0xff,
        };
        Access {
            side,
            port,
            value,
            write: false,
            poll_boundary,
        }
    }

    /// Writes a port, applying output signals before the peer can observe them.
    pub fn write(&mut self, side: Side, port: Port, value: u8) -> Access {
        let local = side as usize;
        match port {
            Port::A | Port::B => {
                let index = port as usize;
                let endpoint = &mut self.endpoints[local];
                endpoint.output[index] = value;
                endpoint.pending_data[index] = true;
                let mut c = endpoint.output[2];
                if port == Port::A && endpoint.mode_a != 0 {
                    c &= !OUTPUT_A_EMPTY;
                    if c & HANDSHAKE_A_ACK != 0 {
                        c &= !INTERRUPT_A;
                    }
                }
                if port == Port::B && endpoint.mode_b {
                    c &= !BUFFER_B_FLAG;
                    if c & HANDSHAKE_B != 0 {
                        c &= !INTERRUPT_B;
                    }
                }
                self.set_c(local, c);
            }
            Port::C => self.set_c(local, value),
            Port::Control => self.write_control(local, value),
        }
        Access {
            side,
            port,
            value,
            write: true,
            poll_boundary: false,
        }
    }

    fn write_control(&mut self, local: usize, value: u8) {
        let endpoint = &mut self.endpoints[local];
        if value & 0x80 == 0 {
            let bit = 1 << ((value >> 1) & 7);
            let c = (endpoint.output[2] & !bit) | if value & 1 != 0 { bit } else { 0 };
            self.set_c(local, c);
            return;
        }
        endpoint.mode_a = if value & 0x40 != 0 {
            2
        } else {
            (value >> 5) & 1
        };
        endpoint.mode_b = value & 4 != 0;
        endpoint.input_mask = [
            if value & 0x10 != 0 || endpoint.mode_a == 2 {
                0xff
            } else {
                0
            },
            if value & 2 != 0 { 0xff } else { 0 },
            (if value & 8 != 0 { 0xf0 } else { 0 }) | (if value & 1 != 0 { 0x0f } else { 0 }),
        ];
        endpoint.output[..2].fill(0);
        endpoint.pending_data.fill(false);
        endpoint.next_poll_boundary = true;
        let c = (if endpoint.mode_a != 0 {
            OUTPUT_A_EMPTY
        } else {
            0
        }) | (if endpoint.mode_b && endpoint.input_mask[1] == 0 {
            BUFFER_B_FLAG
        } else {
            0
        });
        self.set_c(local, c);
    }

    fn set_c(&mut self, mut local: usize, mut value: u8) {
        while self.endpoints[local].output[2] != value {
            let previous = self.endpoints[local].output[2];
            self.endpoints[local].output[2] = value;
            local ^= 1;
            let endpoint = &self.endpoints[local];
            let before = previous.rotate_left(4);
            let after = value.rotate_left(4);
            let rising = !before & after;
            let falling = before & !after;
            value = endpoint.output[2];
            // Only rising handshake outputs propagate, so feedback terminates.
            if endpoint.mode_a != 0 {
                if falling & HANDSHAKE_A_STROBE != 0 {
                    value |= INPUT_A_FULL;
                }
                if falling & HANDSHAKE_A_ACK != 0 {
                    value |= OUTPUT_A_EMPTY;
                }
                if rising & value & (HANDSHAKE_A_STROBE | HANDSHAKE_A_ACK) != 0 {
                    value |= INTERRUPT_A;
                }
            }
            if endpoint.mode_b {
                if falling & HANDSHAKE_B != 0 {
                    value |= BUFFER_B_FLAG;
                }
                if rising & value & HANDSHAKE_B != 0 {
                    value |= INTERRUPT_B;
                }
            }
        }
    }
}
