//! A guest-clocked μPD4990A calendar with parallel and serial commands.

use std::num::NonZeroU64;

const SECONDS_PER_DAY: u64 = 86_400;
const DAYS_PER_CYCLE: u64 = 36_525;
const PARALLEL_MASK: u64 = (1 << 40) - 1;

/// Calendar fields as presented by the hardware, with a two-digit year.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct Calendar {
    pub year: u8,
    pub month: u8,
    pub day: u8,
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl Calendar {
    fn valid(self) -> bool {
        self.year < 100
            && (1..=12).contains(&self.month)
            && (1..=days_in_month(self.year, self.month)).contains(&self.day)
            && self.weekday < 7
            && self.hour < 24
            && self.minute < 60
            && self.second < 60
    }

    fn encoded(self) -> u64 {
        u64::from_le_bytes([
            bcd(self.second),
            bcd(self.minute),
            bcd(self.hour),
            bcd(self.day),
            (self.month << 4) | self.weekday,
            bcd(self.year),
            0,
            0,
        ])
    }

    fn decode(register: u64) -> Option<Self> {
        let [second, minute, hour, day, month_weekday, year, _, _] = register.to_le_bytes();
        let time = Self {
            year: parse_bcd(year)?,
            month: month_weekday >> 4,
            day: parse_bcd(day)?,
            weekday: month_weekday & 0x0f,
            hour: parse_bcd(hour)?,
            minute: parse_bcd(minute)?,
            second: parse_bcd(second)?,
        };
        time.valid().then_some(time)
    }

    fn advance(&mut self, seconds: u64) {
        let time_of_day = u64::from(self.hour) * 3600
            + u64::from(self.minute) * 60
            + u64::from(self.second)
            + seconds % SECONDS_PER_DAY;
        let days = seconds / SECONDS_PER_DAY + time_of_day / SECONDS_PER_DAY;
        self.hour = ((time_of_day / 3600) % 24) as u8;
        self.minute = ((time_of_day / 60) % 60) as u8;
        self.second = (time_of_day % 60) as u8;
        self.weekday = ((u64::from(self.weekday) + days % 7) % 7) as u8;

        let mut days = days % DAYS_PER_CYCLE;
        loop {
            let left = u64::from(days_in_month(self.year, self.month) - self.day);
            if days <= left {
                self.day += days as u8;
                return;
            }
            days -= left + 1;
            self.day = 1;
            if self.month == 12 {
                self.month = 1;
                self.year = (self.year + 1) % 100;
            } else {
                self.month += 1;
            }
        }
    }
}

/// Calendar oscillator and its serial I/O registers.
#[derive(bincode::Encode, bincode::Decode, Debug)]
pub struct Rtc {
    time: Calendar,
    ticks_per_second: NonZeroU64,
    subsecond: u64,
    command_shift: u8,
    calendar_shift: u64,
    mode: u8,
    /// Whether the latched command came through the serial register.
    serial: bool,
    clock: bool,
    strobe: bool,
}

impl Rtc {
    /// Seeds the guest calendar without reading the host clock.
    pub fn new(time: Calendar, ticks_per_second: NonZeroU64) -> Option<Self> {
        time.valid().then_some(Self {
            time,
            ticks_per_second,
            subsecond: 0,
            command_shift: 0,
            calendar_shift: 0,
            mode: 0,
            serial: false,
            clock: false,
            strobe: false,
        })
    }

    /// Clears the serial interface as a machine reset does; the time keeps running.
    pub fn reset_interface(&mut self) {
        self.command_shift = 0;
        self.calendar_shift = 0;
        self.mode = 0;
        self.serial = false;
        self.clock = false;
        self.strobe = false;
    }

    pub fn calendar(&self) -> Calendar {
        self.time
    }

    pub fn advance_ticks(&mut self, ticks: u64) {
        if self.mode == 2 {
            return;
        }
        let ticks_per_second = self.ticks_per_second.get();
        if ticks < ticks_per_second - self.subsecond {
            self.subsecond += ticks;
            return;
        }
        let total = u128::from(ticks) + u128::from(self.subsecond);
        let divisor = u128::from(ticks_per_second);
        self.subsecond = (total % divisor) as u64;
        self.time.advance((total / divisor) as u64);
    }

    /// Updates C0–C2, DATA IN, CLK and STB at the current guest tick.
    ///
    /// The levels are those written to the ports. As in Bubilator88Core, a
    /// command runs when STB falls, before a clock edge of the same write.
    pub fn set_pins(&mut self, command: u8, data: bool, clock: bool, strobe: bool) {
        let command = command & 7;
        if self.strobe && !strobe {
            self.serial = command == 7;
            self.mode = if self.serial {
                self.command_shift
            } else {
                command
            };
            match self.mode {
                2 => {
                    let register = if self.serial {
                        self.calendar_shift
                    } else {
                        (self.calendar_shift & PARALLEL_MASK)
                            | (self.time.encoded() & !PARALLEL_MASK)
                    };
                    if let Some(time) = Calendar::decode(register) {
                        self.time = time;
                    }
                    self.subsecond = 0;
                }
                3 => self.calendar_shift = self.time.encoded(),
                _ => {}
            }
        }
        if clock && !self.clock {
            if self.mode == 1 {
                // The width was fixed when the command was strobed; C0-C2 are
                // free to change while the data is clocked.
                if self.serial {
                    // Serial input passes through the four-bit command register.
                    self.calendar_shift =
                        (self.calendar_shift >> 1) | (u64::from(self.command_shift & 1) << 47);
                } else {
                    let parallel =
                        ((self.calendar_shift & PARALLEL_MASK) >> 1) | (u64::from(data) << 39);
                    self.calendar_shift = (self.calendar_shift & !PARALLEL_MASK) | parallel;
                }
            }
            self.command_shift = (self.command_shift >> 1) | (u8::from(data) << 3);
        }
        self.clock = clock;
        self.strobe = strobe;
    }

    pub fn data_out(&self) -> bool {
        if self.mode == 1 || self.mode == 2 {
            self.calendar_shift & 1 != 0
        } else {
            self.subsecond >= self.half_second()
        }
    }

    /// Ticks until time alone changes `data_out`, or `None` while only the
    /// pins can change it.
    pub fn ticks_until_data_out_change(&self) -> Option<u64> {
        if self.mode == 1 || self.mode == 2 {
            return None;
        }
        let edge = if self.data_out() {
            self.ticks_per_second.get()
        } else {
            self.half_second()
        };
        Some(edge - self.subsecond)
    }

    fn half_second(&self) -> u64 {
        self.ticks_per_second.get().div_ceil(2)
    }
}

fn days_in_month(year: u8, month: u8) -> u8 {
    match month {
        2 if year.is_multiple_of(4) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn bcd(value: u8) -> u8 {
    ((value / 10) << 4) | (value % 10)
}

fn parse_bcd(byte: u8) -> Option<u8> {
    let (tens, units) = (byte >> 4, byte & 0x0f);
    (tens < 10 && units < 10).then_some(tens * 10 + units)
}
