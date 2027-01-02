//! Command-level disk protocol used when the sub-CPU ROM is absent.

use std::collections::VecDeque;

use pc88_fdc::{Media, Track};

#[derive(bincode::Encode, bincode::Decode, Debug)]
pub(crate) struct CompatDisk {
    port_a: u8,
    port_b: u8,
    main_c: u8,
    sub_c: u8,
    control: u8,
    expect_command: bool,
    command: u8,
    params: Vec<u8>,
    data: Vec<u8>,
    expected_bytes: Option<usize>,
    read_buffer: Vec<u8>,
    response: VecDeque<u8>,
    status: u8,
    surfaces: u8,
    tracks: [u8; 2],
    activity: Option<u8>,
}

impl Default for CompatDisk {
    fn default() -> Self {
        Self {
            port_a: 0,
            port_b: 0,
            main_c: 0,
            sub_c: 2,
            control: 0,
            expect_command: false,
            command: 0,
            params: Vec::new(),
            data: Vec::new(),
            expected_bytes: None,
            read_buffer: Vec::new(),
            response: VecDeque::new(),
            status: 0,
            surfaces: 0,
            tracks: [0; 2],
            activity: None,
        }
    }
}

impl CompatDisk {
    pub(crate) fn take_activity(&mut self) -> Option<u8> {
        self.activity.take()
    }

    pub(crate) fn drive_busy(&self, unit: u8) -> bool {
        matches!(self.command, 1 | 0x11) && self.expected_bytes.is_some() && self.params[1] == unit
    }

    pub(crate) fn read(&self, port: u8) -> u8 {
        match port {
            0xfc => self.port_a,
            0xfd => self.port_b,
            0xfe => (self.main_c << 4) | self.sub_c,
            _ => self.control,
        }
    }

    pub(crate) fn write(
        &mut self,
        port: u8,
        value: u8,
        media: &mut impl Media,
        sub: &[u8],
    ) -> bool {
        match port {
            0xfd => {
                self.port_b = value;
                let irq = self.accept_byte(value, media, sub);
                self.sub_c |= 4;
                irq
            }
            0xfe => {
                self.main_c = value >> 4;
                false
            }
            0xff if value & 0x80 != 0 => {
                self.control = value;
                self.main_c = 0;
                self.sub_c = 2;
                false
            }
            0xff if value & 8 != 0 => {
                let bit = 1 << ((value >> 1) & 3);
                let old = self.main_c;
                if value & 1 != 0 {
                    self.main_c |= bit;
                } else {
                    self.main_c &= !bit;
                }
                let rising = self.main_c & !old;
                if rising & 8 != 0 {
                    self.expect_command = true;
                    self.sub_c |= 2;
                }
                if old & !self.main_c & 1 != 0 {
                    self.sub_c &= !4;
                }
                if rising & 2 != 0
                    && let Some(byte) = self.response.front()
                {
                    self.port_a = *byte;
                    self.sub_c |= 1;
                }
                if rising & 4 != 0 {
                    self.sub_c &= !1;
                    self.response.pop_front();
                }
                false
            }
            _ => false,
        }
    }

    fn parameters(command: u8) -> usize {
        match command {
            1 | 2 | 9 | 0x0b | 0x11 => 4,
            5 | 0x14 | 0x17 | 0x23 => 1,
            _ => 0,
        }
    }

    fn accept_byte(&mut self, value: u8, media: &mut impl Media, sub: &[u8]) -> bool {
        if std::mem::take(&mut self.expect_command) {
            self.command = value;
            self.params.clear();
            self.data.clear();
            self.expected_bytes = None;
        } else if let Some(expected) = self.expected_bytes {
            self.data.push(value);
            return self.data.len() == expected && self.finish_write(media);
        } else if self.params.len() < Self::parameters(self.command) {
            self.params.push(value);
        } else {
            return false;
        }
        self.params.len() == Self::parameters(self.command) && self.execute(media, sub)
    }

    fn track(&self, unit: u8, track: u8) -> Option<Track> {
        if unit >= 2 {
            return None;
        }
        let double_sided = self.surfaces & (1 << unit) != 0;
        Some(Track {
            unit,
            cylinder: if double_sided { track / 2 } else { track },
            head: if double_sided { track & 1 } else { 0 },
        })
    }

    fn find(media: &impl Media, track: Track, record: u8) -> Option<usize> {
        (0..media.sector_count(track)).find(|slot| {
            media.sector(track, *slot).is_some_and(|sector| {
                sector.id.cylinder == track.cylinder
                    && sector.id.head == track.head
                    && sector.id.record == record
            })
        })
    }

    fn read_sectors(&mut self, media: &impl Media, unit: u8, track_no: u8, start: u8, count: u8) {
        self.read_buffer.clear();
        let data = self
            .track(unit, track_no)
            .filter(|_| media.ready(unit))
            .and_then(|track| {
                let mut data = Vec::new();
                for index in 0..count {
                    let slot = Self::find(media, track, start.checked_add(index)?)?;
                    data.extend_from_slice(media.sector(track, slot)?.bytes);
                }
                (!data.is_empty()).then_some(data)
            });
        self.status = if let Some(data) = data {
            self.read_buffer = data;
            self.tracks[usize::from(unit)] = track_no;
            0xc0
        } else {
            0x81
        };
    }

    fn finish_write(&mut self, media: &mut impl Media) -> bool {
        self.expected_bytes = None;
        let [count, unit, track_no, start] = self.params.as_slice() else {
            return false;
        };
        let (count, unit, track_no, start) = (*count, *unit, *track_no, *start);
        // The lamp lights without a disk as well.
        if unit < 2 {
            self.activity = Some(unit);
        }
        self.status = 0x81;
        let Some(track) = self.track(unit, track_no) else {
            return true;
        };
        if !media.ready(unit) {
            return true;
        }
        self.tracks[usize::from(unit)] = track_no;
        if media.write_protected(unit) {
            return true;
        }
        let mut data = self.data.as_slice();
        for index in 0..count {
            let Some((slot, size)) = start.checked_add(index).and_then(|record| {
                let slot = Self::find(media, track, record)?;
                Some((slot, media.sector(track, slot)?.bytes.len()))
            }) else {
                return true;
            };
            let Some((bytes, remaining)) = data.split_at_checked(size) else {
                return true;
            };
            if media.write_sector(track, slot, bytes, false).is_err() {
                return true;
            }
            data = remaining;
        }
        self.status = 0x80;
        true
    }

    fn execute(&mut self, media: &mut impl Media, sub: &[u8]) -> bool {
        match self.command {
            0 => {
                self.tracks = [0; 2];
                self.status = 0x80;
            }
            1 | 0x11 => {
                let unit = self.params[1];
                let sector_size = self
                    .track(unit, self.params[2])
                    .and_then(|track| media.sector(track, 0))
                    .map_or(256, |sector| sector.bytes.len());
                let expected = usize::from(self.params[0]) * sector_size;
                self.expected_bytes = Some(expected);
                if expected != 0 {
                    return false;
                }
                return self.finish_write(media);
            }
            2 => {
                let unit = self.params[1];
                if unit < 2 {
                    self.activity = Some(unit);
                }
                self.read_sectors(media, unit, self.params[2], self.params[3], self.params[0]);
            }
            3 | 0x12 => self.response = std::mem::take(&mut self.read_buffer).into(),
            6 => self.response = [self.status].into(),
            7 => {
                self.response =
                    [(u8::from(media.ready(0)) << 4) | (u8::from(media.ready(1)) << 5)].into()
            }
            8 => self.response = [0x80].into(),
            9 | 0x0b => {
                let start = u16::from_be_bytes([self.params[0], self.params[1]]);
                let end_or_count = u16::from_be_bytes([self.params[2], self.params[3]]);
                let count = if self.command == 9 {
                    end_or_count
                        .checked_sub(start)
                        .map_or(0, |len| usize::from(len) + 1)
                } else {
                    usize::from(end_or_count)
                };
                self.response = (0..count)
                    .map(|offset| sub[usize::from(start.wrapping_add(offset as u16) & 0x7fff)])
                    .collect();
            }
            0x10 => {
                self.tracks = [0; 2];
                self.read_sectors(media, 0, 0, 1, 1);
            }
            0x13 => self.response = [0; 8].into(),
            0x14 => {
                let unit = self.params[0] & 3;
                let status = self.tracks.get(usize::from(unit)).map_or(unit, |track| {
                    unit | 0x28
                        | if *track == 0 { 0x10 } else { 0 }
                        | if media.ready(unit) && media.write_protected(unit) {
                            0x40
                        } else {
                            0
                        }
                });
                self.response = [status].into();
            }
            0x17 => {
                self.surfaces = self.params[0];
                self.status = 0x80;
            }
            0x18 => self.response = [self.surfaces].into(),
            0x23 => {
                let unit = self.params[0] & 3;
                self.response = [if unit < 2 && media.ready(unit) {
                    0
                } else {
                    0xff
                }]
                .into();
            }
            _ => self.status = 0x80,
        }
        true
    }
}
