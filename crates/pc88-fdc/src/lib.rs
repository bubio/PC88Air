//! The FA's floppy controller and two-drive timing model.

use std::collections::VecDeque;

mod raw_track;

/// Local FDC time is measured in 4 MHz sub-CPU T-states.
pub const BYTE_CYCLES: u64 = 128;
/// T-states per revolution at 300 RPM.
pub const REVOLUTION_CYCLES: u64 = 800_000;
const READ_RESULT_GRACE: u64 = 800;
/// One unit of Specify's step rate time: the data sheet's 1 ms at 8 MHz, which
/// is 2 ms at the 4 MHz a 2D drive runs the controller at.
const STEP_UNIT_CYCLES: u64 = 2 * REVOLUTION_CYCLES / 200;
const CONNECTED_DRIVES: usize = 2;

const RQM: u8 = 0x80;
const DIO: u8 = 0x40;
const EXM: u8 = 0x20;
const BUSY: u8 = 0x10;
const ABNORMAL: u8 = 0x40;
const NOT_READY: u8 = 0x08;
/// ST1: the track has no ID, or the sector no data field; ST2: the latter.
const MISSING_MARK: u8 = 0x01;
const NO_DATA: u8 = 0x04;
const END_OF_CYLINDER: u8 = 0x80;
const CONTROL_MARK: u8 = 0x40;
/// Held in ST2's unused bit 7 after SK passed over a sector, until the read goes
/// on past it: the next byte or the end of the read turns it into CM, and an
/// earlier terminal count drops it. Never visible to the guest.
const PASSED_OVER: u8 = 0x80;
const DATA_ERROR: u8 = 0x20;

/// A physical track selection, independent of a sector's recorded ID.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct Track {
    pub unit: u8,
    pub cylinder: u8,
    pub head: u8,
}

/// The four ID bytes read from the disk.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SectorId {
    pub cylinder: u8,
    pub head: u8,
    pub record: u8,
    pub size: u8,
}

impl From<[u8; 4]> for SectorId {
    fn from([cylinder, head, record, size]: [u8; 4]) -> Self {
        Self {
            cylinder,
            head,
            record,
            size,
        }
    }
}

#[derive(Debug)]
pub struct Sector<'a> {
    pub id: SectorId,
    pub bytes: &'a [u8],
    pub deleted: bool,
    pub status: u8,
}

impl Sector<'_> {
    /// D88 records a sector whose ID has no data field after it with no bytes,
    /// with this status, or with both.
    const NO_DATA_FIELD: u8 = 0xf0;

    fn has_data_field(&self) -> bool {
        !self.bytes.is_empty() && self.status != Self::NO_DATA_FIELD
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaError {
    MissingSector,
    WriteProtected,
    WriteFailed,
}

/// Access to the mounted images in physical order. A sector's slot is its identity.
pub trait Media {
    fn ready(&self, unit: u8) -> bool;
    fn write_protected(&self, unit: u8) -> bool;
    fn sector_count(&self, track: Track) -> usize;
    fn sector(&self, track: Track, slot: usize) -> Option<Sector<'_>>;
    fn write_sector(
        &mut self,
        track: Track,
        slot: usize,
        bytes: &[u8],
        deleted: bool,
    ) -> Result<(), MediaError>;
    fn format_track(&mut self, track: Track, ids: &[SectorId], fill: u8) -> Result<(), MediaError>;

    /// Whether an idle notification can affect the backing before the next
    /// controller access. Unknown backings keep every notification.
    fn needs_idle_notification(&self) -> bool {
        true
    }

    /// Notifies the backing when the controller no longer accesses this drive.
    /// `now` is a monotonic time stamp whose unit the caller chooses.
    fn drive_idle(&mut self, _unit: u8, _now: u64) {}
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
struct Location {
    track: Track,
    slot: usize,
    id: SectorId,
    /// Set when the sector matched the command without its N: the read
    /// transfers the commanded length and fails the CRC.
    commanded_size: Option<u8>,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
enum Direction {
    Read,
    Write { deleted: bool },
    Format { track: Track, fill: u8 },
}

impl Direction {
    fn reads(self) -> bool {
        matches!(self, Self::Read)
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct Transfer {
    direction: Direction,
    st0: u8,
    st1: u8,
    st2: u8,
    expected_deleted: Option<bool>,
    end_record: u8,
    multi_track: bool,
    /// The read follows slots, not records (EOT < R): the command's head
    /// select and H, which the TC result after the last slot is built from.
    logical: Option<(u8, u8)>,
    previous: Option<Location>,
    missing_id: Option<SectorId>,
    id: SectorId,
    /// The command's CHRN, which an N-mismatch read reports unchanged.
    command_id: SectorId,
    /// A sector was read at the command's N, not its own. Unlike other data
    /// errors this does not end the read, as in Bubilator88Core.
    size_error: bool,
    locations: VecDeque<Location>,
    bytes: Vec<u8>,
    cursor: usize,
    ready_at: u128,
    diagnostic: Option<Diagnostic>,
}

/// Read Diagnostic transfers the command's sector length from each data
/// field in track order, whatever the recorded ID and length are.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
struct Diagnostic {
    length: usize,
    /// The ID the controller compares with the next sector it reads.
    expected: SectorId,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
struct DiskResult {
    st0: u8,
    st1: u8,
    st2: u8,
    id: SectorId,
}

impl DiskResult {
    /// The result once the controller has gone on past any skipped sector.
    fn settled(self) -> Self {
        Self {
            st2: settle_passed_over(self.st2),
            ..self
        }
    }

    fn bytes(self) -> [u8; 7] {
        [
            self.st0,
            self.st1,
            self.st2,
            self.id.cylinder,
            self.id.head,
            self.id.record,
            self.id.size,
        ]
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
enum Phase {
    #[default]
    Idle,
    Command {
        bytes: [u8; 9],
        len: usize,
        expected: usize,
    },
    Transfer(Transfer),
    DelayedResult {
        at: u128,
        result: DiskResult,
        read_tail: bool,
        terminal_id: Option<SectorId>,
    },
    Result {
        bytes: [u8; 7],
        len: usize,
        cursor: usize,
        terminal_id: Option<SectorId>,
    },
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
struct Seek {
    at: u128,
    cylinder: u8,
    status: u8,
}

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
struct Drive {
    cylinder: u8,
    seek: Option<Seek>,
    interrupt: Option<(u8, u8)>,
    seek_irq: bool,
    /// Keeps the seek's IRQ off the line until execution ends.
    seek_irq_held: bool,
}

/// A two-drive uPD765A controller with a guest-driven clock and no host I/O.
#[derive(bincode::Encode, bincode::Decode, Debug)]
pub struct Fdc {
    now: u128,
    phase: Phase,
    drives: [Drive; 4],
    step_cycles: u64,
    result_irq: bool,
    /// Unused. It keeps the layout of version 1 save states.
    reserved: bool,
    /// Port F4's TD bit is clear: the 96TPI mechanism steps twice per cylinder.
    double_step: [bool; CONNECTED_DRIVES],
}

impl Default for Fdc {
    fn default() -> Self {
        Self {
            now: 0,
            phase: Phase::Idle,
            drives: std::array::from_fn(|_| Drive::default()),
            step_cycles: STEP_UNIT_CYCLES,
            result_irq: false,
            reserved: false,
            double_step: [false; CONNECTED_DRIVES],
        }
    }
}

impl Fdc {
    /// Port F4: a clear TD bit (bit 2 for drive 1, bit 3 for drive 2) selects
    /// 48TPI stepping on the 96TPI mechanism, as in Bubilator88Core.
    pub fn set_drive_control(&mut self, value: u8) {
        for (unit, double) in self.double_step.iter_mut().enumerate() {
            *double = value & (0x04 << unit) == 0;
        }
    }

    /// The track under the head when it double-steps, if that differs from the
    /// PCN's track. A 2DD image written by a 48TPI program (ディガンの魔石's
    /// user disk) keeps logical cylinder C on physical cylinder 2C. Like
    /// Bubilator88Core, reads and writes try it after the PCN's track.
    fn double_step_track(&self, track: Track) -> Option<Track> {
        let double = *self.double_step.get(usize::from(track.unit))?;
        (double && (1..=0x7f).contains(&track.cylinder)).then_some(Track {
            cylinder: track.cylinder << 1,
            ..track
        })
    }

    /// Bubilator88Core's `d88TrackWithDataForCurrentPosition`: the PCN's track
    /// unless it is empty and the double-stepped one is not.
    fn track_with_data(&self, media: &impl Media, track: Track) -> Track {
        if media.sector_count(track) != 0 {
            return track;
        }
        self.double_step_track(track)
            .filter(|stepped| media.sector_count(*stepped) != 0)
            .unwrap_or(track)
    }

    pub fn rotation_phase(&self, unit: u8) -> Option<u64> {
        (usize::from(unit) < CONNECTED_DRIVES).then(|| self.spindle_phase())
    }

    fn spindle_phase(&self) -> u64 {
        // Both spindles share the controller's reset origin and clock.
        (self.now % u128::from(REVOLUTION_CYCLES)) as u64
    }

    /// A unit whose media must stay mounted until the transfer or seek ends.
    pub fn drive_busy(&self, unit: u8) -> bool {
        self.drives[..CONNECTED_DRIVES].get(usize::from(unit)).is_some_and(|drive| {
            drive.seek.is_some()
                || match &self.phase {
                    Phase::Transfer(transfer) => transfer.st0 & 3 == unit,
                    Phase::DelayedResult { result, .. } => result.st0 & 3 == unit,
                    Phase::Command { bytes, len, .. } if *len >= 2 => {
                        matches!(bytes[0] & 0x1f, 0x02 | 0x05..=0x07 | 0x09..=0x0a | 0x0c..=0x0d | 0x0f)
                            && bytes[1] & 3 == unit
                    }
                    _ => false,
                }
        })
    }

    pub fn status(&self) -> u8 {
        let status = match &self.phase {
            Phase::Idle => RQM,
            Phase::Command { .. } => RQM | BUSY,
            Phase::Transfer(transfer) => {
                BUSY | EXM
                    | if transfer.direction.reads() { DIO } else { 0 }
                    | if self.now >= transfer.ready_at {
                        RQM
                    } else {
                        0
                    }
            }
            Phase::DelayedResult { read_tail, .. } => BUSY | if *read_tail { DIO | EXM } else { 0 },
            Phase::Result { .. } => RQM | DIO | BUSY,
        };
        self.drives[..CONNECTED_DRIVES]
            .iter()
            .enumerate()
            .fold(status, |status, (unit, drive)| {
                status | if drive.seek.is_some() { 1 << unit } else { 0 }
            })
    }

    /// The INT line. It is a level: the CPU's acknowledge does not reach the
    /// controller, which drops the line once a data byte moves, the first
    /// result byte is read or Sense Interrupt Status takes the seek end.
    /// 摩訶迦羅's formatter halts twice on one result interrupt.
    pub fn irq(&self) -> bool {
        self.result_irq
            || self.drives.iter().any(|drive| self.seek_irq_visible(drive))
            || self.byte_ready()
    }

    /// A seek that ends during execution stays off the line until execution
    /// ends, as in Bubilator88Core (KNOWN_PITFALLS "FDC Seek 完了割り込みが
    /// ReadData を破壊"): a spurious IRQ wakes the sub CPU's HALT/INI loop
    /// before the byte is ready. Sense Interrupt Status still reports it.
    fn seek_irq_visible(&self, drive: &Drive) -> bool {
        drive.seek_irq && !(drive.seek_irq_held && self.executing())
    }

    fn executing(&self) -> bool {
        matches!(self.phase, Phase::Transfer(_) | Phase::DelayedResult { .. })
    }

    /// Moving a data byte drops the line whatever raised it, as in
    /// Bubilator88Core. A seek end still pending returns after execution.
    fn hold_seek_irqs(&mut self) {
        for drive in &mut self.drives {
            drive.seek_irq_held = drive.seek_irq;
        }
    }

    /// Returns the next byte-ready, result or seek boundary.
    pub fn cycles_until_event(&self) -> Option<u64> {
        let transfer = match &self.phase {
            // A ready byte waits for the guest: like Bubilator88Core, the
            // controller never reports an overrun.
            Phase::Transfer(transfer) if self.now < transfer.ready_at => Some(transfer.ready_at),
            Phase::DelayedResult { at, .. } => Some(*at),
            _ => None,
        };
        // A disconnected unit reports a seek error immediately. It can
        // raise an IRQ, but never has a scheduled head movement.
        let mut next = transfer;
        for drive in &self.drives[..CONNECTED_DRIVES] {
            if let Some(seek) = drive.seek {
                next = Some(next.map_or(seek.at, |at| at.min(seek.at)));
            }
        }
        next.map(|at| (at - self.now) as u64)
    }

    /// Advances both spindles and resolves deadlines before the next bus access.
    pub fn advance(&mut self, cycles: u64) {
        self.now += u128::from(cycles);
        let executing = self.executing();
        for drive in &mut self.drives[..CONNECTED_DRIVES] {
            if let Some(seek) = drive.seek.filter(|seek| seek.at <= self.now) {
                drive.cylinder = seek.cylinder;
                drive.interrupt = Some((seek.status, seek.cylinder));
                drive.seek_irq = true;
                drive.seek_irq_held = executing;
                drive.seek = None;
            }
        }
        match &self.phase {
            Phase::DelayedResult {
                at,
                result,
                terminal_id,
                ..
            } if self.now >= *at => {
                self.disk_result(
                    result.settled(),
                    terminal_id.filter(|_| result.st1 == END_OF_CYLINDER),
                );
            }
            _ => {}
        }
    }

    pub fn read_data(&mut self, media: &impl Media) -> u8 {
        self.read_data_with_instruction_progress(media, 0)
    }

    /// Accounts for elapsed sub-CPU cycles when rearming a non-DMA read.
    pub fn read_data_with_instruction_progress(&mut self, media: &impl Media, elapsed: u64) -> u8 {
        if let Phase::Result {
            bytes, len, cursor, ..
        } = &mut self.phase
        {
            let value = bytes[*cursor];
            *cursor += 1;
            self.result_irq = false;
            if *cursor == *len {
                self.phase = Phase::Idle;
            }
            return value;
        }
        if !self.byte_ready() || self.status() & DIO == 0 {
            return 0xff;
        }
        let Phase::Transfer(mut transfer) = std::mem::take(&mut self.phase) else {
            return 0xff;
        };
        self.hold_seek_irqs();
        let byte = transfer.bytes[transfer.cursor];
        transfer.cursor += 1;
        transfer.st2 = settle_passed_over(transfer.st2);
        if transfer.cursor == transfer.bytes.len() {
            self.finish_read_sector(transfer, media);
        } else {
            // The disk CPU starts the countdown at the input instruction.
            self.arm_transfer(transfer, BYTE_CYCLES.saturating_sub(elapsed));
        }
        byte
    }

    pub fn write_data(&mut self, value: u8, media: &mut impl Media) {
        match &mut self.phase {
            Phase::Idle => {
                let mut bytes = [0; 9];
                bytes[0] = value;
                let expected = command_len(value);
                if expected == 1 {
                    self.execute(bytes, media);
                } else {
                    self.phase = Phase::Command {
                        bytes,
                        len: 1,
                        expected,
                    };
                }
            }
            Phase::Command {
                bytes,
                len,
                expected,
            } => {
                bytes[*len] = value;
                *len += 1;
                if len == expected {
                    let bytes = *bytes;
                    self.phase = Phase::Idle;
                    self.execute(bytes, media);
                }
            }
            Phase::Transfer(transfer)
                if !transfer.direction.reads() && self.now >= transfer.ready_at =>
            {
                self.write_transfer_byte(value, media);
            }
            _ => {}
        }
    }

    /// Ends a data operation at the current bus boundary.
    pub fn terminal_count(&mut self) {
        match &mut self.phase {
            Phase::Transfer(transfer) => {
                let mut result = transfer.result(0);
                if !read_error(result.st1, result.st2) {
                    if transfer.direction.reads() {
                        result.id = transfer.next_read_id();
                    }
                    // The next sector is loaded but untouched.
                    if transfer.cursor == 0
                        && let Some(previous) = transfer.previous
                    {
                        result.st0 = (result.st0 & !4) | (previous.track.head << 2);
                    }
                }
                self.disk_result(result, None);
            }
            Phase::DelayedResult {
                result,
                read_tail,
                terminal_id,
                ..
            } if *read_tail || terminal_id.is_some() => {
                let mut result = *result;
                result.st2 &= !PASSED_OVER;
                if let Some(id) = terminal_id {
                    result.st1 = 0;
                    result.st0 &= !ABNORMAL;
                    result.id = *id;
                }
                self.disk_result(result, None);
            }
            Phase::Result {
                bytes,
                cursor: 0,
                terminal_id: Some(id),
                ..
            } => {
                bytes[0] &= !ABNORMAL;
                bytes[1] = 0;
                bytes[3..].copy_from_slice(&[id.cylinder, id.head, id.record, id.size]);
                self.result_irq = true;
            }
            // As in Bubilator88Core, TC raises the result IRQ again even after
            // the first result byte dropped it.
            Phase::Result { .. } => self.result_irq = true,
            _ => {}
        }
    }

    fn byte_ready(&self) -> bool {
        matches!(&self.phase, Phase::Transfer(transfer) if self.now >= transfer.ready_at)
    }

    fn execute(&mut self, bytes: [u8; 9], media: &impl Media) {
        let unit = bytes[1] & 3;
        let head = (bytes[1] >> 2) & 1;
        let st0 = unit | (head << 2);
        let ready = unit < 2 && media.ready(unit);
        let cylinder = self
            .drives
            .get(usize::from(unit))
            .map_or(0, |drive| drive.cylinder);
        let track = Track {
            unit,
            cylinder,
            head,
        };
        match bytes[0] & 0x1f {
            0x03 => {
                self.step_cycles = u64::from(16 - (bytes[1] >> 4)) * STEP_UNIT_CYCLES;
                // ND is ignored, as in Bubilator88Core: no DMA serves the
                // controller, so data bytes always raise IRQ and show EXM.
                // PC88Behavior's DISK.ROM specifies ND=0 and still expects this.
            }
            0x04 => {
                let mut st3 = st0;
                if cylinder == 0 {
                    st3 |= 0x10;
                }
                // An empty drive drops two-side as well as ready. D.C.コネクション
                // waits for two-side to clear before it accepts a swapped disk.
                if ready {
                    st3 |= 0x28;
                }
                if ready && media.write_protected(unit) {
                    st3 |= 0x40;
                }
                self.set_result([st3], false, None);
            }
            0x07 | 0x0f => {
                let target = if bytes[0] & 0x1f == 7 { 0 } else { bytes[2] };
                let drive = &mut self.drives[usize::from(unit)];
                if usize::from(unit) >= CONNECTED_DRIVES {
                    drive.interrupt = Some((unit | 0x20 | ABNORMAL | NOT_READY, cylinder));
                    drive.seek_irq = true;
                } else {
                    let steps = u64::from(cylinder.abs_diff(target));
                    let status = unit | 0x20 | if ready { 0 } else { ABNORMAL | NOT_READY };
                    if steps == 0 {
                        drive.seek = None;
                        drive.interrupt = Some((status, cylinder));
                        drive.seek_irq = true;
                    } else {
                        drive.seek = Some(Seek {
                            at: self.now + u128::from(self.step_cycles * steps),
                            cylinder: if ready { target } else { cylinder },
                            status,
                        });
                    }
                }
            }
            0x08 => {
                if let Some((status, cylinder)) = self.drives.iter_mut().find_map(|drive| {
                    let result = drive.interrupt.take()?;
                    drive.seek_irq = false;
                    Some(result)
                }) {
                    self.set_result([status, cylinder], false, None);
                } else {
                    self.set_result([0x80], false, None);
                }
            }
            0x0a => self.read_id(media, self.track_with_data(media, track), st0),
            0x02 | 0x05 | 0x06 | 0x09 | 0x0c | 0x0d => {
                self.start_transfer(bytes, media, track, st0, ready)
            }
            _ => self.set_result([0x80], false, None),
        }
    }

    fn read_id(&mut self, media: &impl Media, track: Track, st0: u8) {
        let count = if track.unit < 2 && media.ready(track.unit) {
            media.sector_count(track)
        } else {
            0
        };
        let mut result = DiskResult {
            st0,
            st1: MISSING_MARK,
            st2: 0,
            id: [track.cylinder, track.head, 1, 1].into(),
        };
        let Some(phase) = self.rotation_phase(track.unit).filter(|_| count != 0) else {
            result.st0 |= ABNORMAL;
            if track.unit >= 2 || !media.ready(track.unit) {
                result.st0 |= NOT_READY;
                result.st1 = NO_DATA;
                result.id = SectorId::default();
            }
            self.disk_result(result, None);
            return;
        };
        let slot = ((u128::from(phase) * count as u128).div_ceil(u128::from(REVOLUTION_CYCLES))
            % count as u128) as usize;
        let header = (slot as u128 * u128::from(REVOLUTION_CYCLES) / count as u128) as u64;
        let wait = (header + REVOLUTION_CYCLES - phase) % REVOLUTION_CYCLES + BYTE_CYCLES;
        if let Some(sector) = media.sector(track, slot) {
            result.id = sector.id;
            result.st1 = 0;
        } else {
            result.st0 |= ABNORMAL;
            result.st1 = NO_DATA;
            result.id = SectorId::default();
        }
        self.phase = Phase::DelayedResult {
            at: self.now + u128::from(wait),
            result,
            read_tail: false,
            terminal_id: None,
        };
    }

    fn start_transfer(
        &mut self,
        bytes: [u8; 9],
        media: &impl Media,
        track: Track,
        st0: u8,
        ready: bool,
    ) {
        let opcode = bytes[0] & 0x1f;
        let mut id = [bytes[2], bytes[3], bytes[4], bytes[5]].into();
        let direction = match opcode {
            0x05 | 0x09 => Direction::Write {
                deleted: opcode == 9,
            },
            0x0d => {
                id = [track.cylinder, track.head, 1, bytes[2]].into();
                Direction::Format {
                    track,
                    fill: bytes[5],
                }
            }
            _ => Direction::Read,
        };
        let mut transfer = Transfer {
            direction,
            st0,
            st1: 0,
            st2: 0,
            expected_deleted: matches!(opcode, 6 | 0x0c).then_some(opcode == 0x0c),
            end_record: bytes[6],
            multi_track: bytes[0] & 0x80 != 0,
            logical: None,
            previous: None,
            missing_id: None,
            id,
            command_id: id,
            size_error: false,
            locations: VecDeque::new(),
            bytes: Vec::new(),
            cursor: 0,
            ready_at: self.now,
            diagnostic: (opcode == 0x02).then(|| Diagnostic {
                length: match bytes[5] {
                    // DTL sets a 128-byte sector's length; an empty one would
                    // leave nothing to transfer.
                    0 => usize::from(bytes[8]).clamp(1, 0x80),
                    size => 0x80 << size.min(7),
                },
                expected: id,
            }),
        };
        if !ready {
            transfer.st0 |= NOT_READY;
            self.disk_result(transfer.result(NO_DATA), None);
            return;
        }
        if !direction.reads() && media.write_protected(track.unit) {
            self.disk_result(transfer.result(2), None);
            return;
        }
        if matches!(direction, Direction::Format { .. }) {
            if bytes[3] == 0 {
                self.disk_result(transfer.result(NO_DATA), None);
                return;
            }
            transfer.bytes.resize(usize::from(bytes[3]) * 4, 0);
        } else {
            let phase = self.spindle_phase();
            let mut searched = track;
            if matches!(opcode, 6 | 0x0c) {
                let stepped = self.double_step_track(track);
                let selection = select_read(media, track, stepped, id, bytes[6], bytes[0], phase);
                transfer.locations = selection.locations;
                transfer.missing_id = selection.missing_id;
                transfer.logical = selection.logical.then_some((track.head, id.head));
            } else {
                if opcode == 2 {
                    searched = self.track_with_data(media, track);
                }
                let track = searched;
                (transfer.locations, transfer.missing_id) =
                    select_sectors(media, track, id, bytes[6], bytes[0], phase, false);
                // A write whose start sector is not on the PCN's track looks
                // on the double-stepped one (Bubilator88Core's `executeWrite`).
                if transfer.locations.is_empty()
                    && let Some(stepped) = self.double_step_track(track).filter(|_| opcode != 2)
                {
                    let found =
                        select_sectors(media, stepped, id, bytes[6], bytes[0], phase, false);
                    if !found.0.is_empty() {
                        (transfer.locations, transfer.missing_id) = found;
                    }
                }
            }
            if !transfer.load_sector(media) {
                // As in Bubilator88Core. F2グランプリSR's protection tells a
                // read that finds no ID at all from one that finds others.
                let missing = if !direction.reads() {
                    NO_DATA | MISSING_MARK
                } else if media.sector_count(searched) == 0 {
                    MISSING_MARK
                } else {
                    NO_DATA
                };
                self.disk_result(transfer.result(missing), None);
                return;
            }
        }
        self.start_sector(transfer);
    }

    /// Starts the loaded sector. One without a data field has no byte to wait
    /// for, so the read ends there.
    fn start_sector(&mut self, transfer: Transfer) {
        if !transfer.bytes.is_empty() {
            self.arm_transfer(transfer, 0);
            return;
        }
        let mut result = transfer.result(0);
        result.st2 |= transfer.st2 & PASSED_OVER;
        self.phase = Phase::DelayedResult {
            at: self.now + u128::from(READ_RESULT_GRACE),
            result,
            read_tail: true,
            terminal_id: None,
        };
    }

    fn arm_transfer(&mut self, mut transfer: Transfer, delay: u64) {
        transfer.ready_at = self.now + u128::from(delay);
        self.phase = Phase::Transfer(transfer);
    }

    fn finish_read_sector(&mut self, mut transfer: Transfer, media: &impl Media) {
        let next = transfer.next_read_id();
        transfer.previous = transfer.locations.pop_front();
        // Read Diagnostic reports ID and data errors but reads on to EOT.
        let continues = transfer.diagnostic.is_some() || !read_error(transfer.st1, transfer.st2);
        if continues && transfer.load_sector(media) {
            // The next sector's first byte can raise IRQ before terminal count.
            self.start_sector(transfer);
        } else {
            let clean = !read_error(transfer.st1, transfer.st2) && !transfer.size_error;
            let ending = if clean {
                if let Some(id) = transfer.missing_id {
                    transfer.id = id;
                    NO_DATA
                } else {
                    END_OF_CYLINDER
                }
            } else {
                0
            };
            let passed_over = continues
                && transfer.locations.is_empty()
                && transfer.passed_over(transfer.missing_id);
            let mut result = transfer.result(ending);
            if passed_over {
                result.st2 |= PASSED_OVER;
            }
            self.phase = Phase::DelayedResult {
                at: self.now + u128::from(READ_RESULT_GRACE),
                result,
                read_tail: true,
                terminal_id: clean.then_some(next),
            };
        }
    }

    fn write_transfer_byte(&mut self, value: u8, media: &mut impl Media) {
        let Phase::Transfer(mut transfer) = std::mem::take(&mut self.phase) else {
            return;
        };
        self.hold_seek_irqs();
        transfer.bytes[transfer.cursor] = value;
        transfer.cursor += 1;
        if transfer.cursor < transfer.bytes.len() {
            self.arm_transfer(transfer, BYTE_CYCLES);
            return;
        }
        let result = match transfer.direction {
            Direction::Write { deleted } => {
                transfer.previous = transfer.locations.pop_front();
                match transfer.previous {
                    Some(location) => {
                        media.write_sector(location.track, location.slot, &transfer.bytes, deleted)
                    }
                    None => Err(MediaError::MissingSector),
                }
            }
            Direction::Format { track, fill } => {
                let ids: Vec<SectorId> = transfer
                    .bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(Into::into)
                    .collect();
                transfer.id = ids.last().copied().unwrap_or(transfer.id);
                media.format_track(track, &ids, fill)
            }
            Direction::Read => return,
        };
        match result {
            Ok(()) if transfer.load_sector(media) => self.arm_transfer(transfer, 0),
            Ok(()) => {
                if let Some(id) = transfer
                    .missing_id
                    .filter(|_| matches!(transfer.direction, Direction::Write { .. }))
                {
                    // The controller only learns that the next sector is absent
                    // after searching the track, so terminal count still ends
                    // the command normally for a write that ran out of sectors.
                    transfer.id = id;
                    self.phase = Phase::DelayedResult {
                        at: self.now + u128::from(REVOLUTION_CYCLES),
                        result: transfer.result(NO_DATA),
                        read_tail: false,
                        terminal_id: Some(id),
                    };
                    return;
                }
                let ending = if let Some(id) = transfer.missing_id {
                    transfer.id = id;
                    NO_DATA
                } else {
                    0
                };
                self.disk_result(transfer.result(ending), None);
            }
            Err(error) => {
                let status = match error {
                    MediaError::MissingSector => NO_DATA,
                    MediaError::WriteProtected => 2,
                    MediaError::WriteFailed => 0x20,
                };
                self.disk_result(transfer.result(status), None);
            }
        }
    }

    fn disk_result(&mut self, result: DiskResult, terminal_id: Option<SectorId>) {
        self.set_result(result.bytes(), true, terminal_id);
    }

    fn set_result<const N: usize>(
        &mut self,
        result: [u8; N],
        irq: bool,
        terminal_id: Option<SectorId>,
    ) {
        let mut bytes = [0; 7];
        bytes[..N].copy_from_slice(&result);
        self.phase = Phase::Result {
            bytes,
            len: N,
            cursor: 0,
            terminal_id,
        };
        self.result_irq = irq;
        for drive in &mut self.drives {
            drive.seek_irq_held = false;
        }
    }
}

impl Transfer {
    fn next_read_id(&self) -> SectorId {
        if self.cursor == 0 && self.previous.is_some() {
            return self.id;
        }
        if let Some(next) = self.locations.get(1) {
            return next.id;
        }
        let mut id = self.id;
        if let Some((head_select, head)) = self.logical {
            id.cylinder = id.cylinder.wrapping_add(1);
            id.head = if self.multi_track {
                head_select ^ 1
            } else {
                head
            };
            id.record = 1;
            return id;
        }
        if id.record < self.end_record {
            id.record += 1;
        } else {
            let head = (self.st0 >> 2) & 1;
            id.record = 1;
            if !self.multi_track || head == 1 {
                id.cylinder = id.cylinder.wrapping_add(1);
            }
            if self.multi_track {
                id.head = head ^ 1;
            }
        }
        id
    }

    fn result(&self, st1: u8) -> DiskResult {
        let st1 = st1 | self.st1 | if self.size_error { DATA_ERROR } else { 0 };
        let st2 = self.st2 & !PASSED_OVER;
        let abnormal = read_error(st1, st2);
        DiskResult {
            st0: self.st0 | if abnormal { ABNORMAL } else { 0 },
            st1,
            st2,
            id: if self.size_error {
                self.command_id
            } else {
                self.id
            },
        }
    }

    /// Whether SK passed over sectors since the last one read, when the read
    /// went on to `reached`, or to EOT if that is `None`. `select_sectors`
    /// takes consecutive records, so a gap can only be a skipped sector.
    fn passed_over(&self, reached: Option<SectorId>) -> bool {
        if self.expected_deleted.is_none() || self.logical.is_some() {
            return false;
        }
        let sought = match self.previous {
            None => Some(self.command_id),
            Some(Location { id, .. }) if id.record < self.end_record => Some(SectorId {
                record: id.record + 1,
                ..id
            }),
            Some(Location { track, id, .. }) => {
                (self.multi_track && track.head == 0).then_some(SectorId {
                    head: 1,
                    record: 1,
                    ..id
                })
            }
        };
        sought != reached
    }

    /// Loads the next sector, or returns false if there is none. `bytes` stays
    /// empty for a read of a sector without a data field.
    fn load_sector(&mut self, media: &impl Media) -> bool {
        let Some(location) = self.locations.front() else {
            return false;
        };
        let Some(sector) = media.sector(location.track, location.slot) else {
            return false;
        };
        if self.passed_over(Some(location.id)) {
            self.st2 |= PASSED_OVER;
        }
        self.id = location.id;
        self.st0 = (self.st0 & !4) | (location.track.head << 2);
        self.bytes.clear();
        self.cursor = 0;
        if self.direction.reads() {
            let deleted = sector.deleted || sector.status == 0x10;
            if self
                .expected_deleted
                .is_some_and(|expected| expected != deleted)
            {
                self.st2 |= CONTROL_MARK;
            }
            let missing = !sector.has_data_field();
            // As in Bubilator88Core, a read at another N takes the gap after the
            // ID for the data unless the image says there is no data mark.
            if missing
                && self.diagnostic.is_none()
                && (location.commanded_size.is_none() || sector.status == Sector::NO_DATA_FIELD)
            {
                let (st1, st2) = match sector.status {
                    0xa0 => (DATA_ERROR, 0),
                    0xb0 => (DATA_ERROR, DATA_ERROR),
                    _ => (MISSING_MARK, MISSING_MARK),
                };
                self.st1 |= st1;
                self.st2 |= st2;
                self.size_error |= location.commanded_size.is_some();
                return true;
            }
            // Read Diagnostic passes over the place of a missing field.
            if !(missing && self.diagnostic.is_some()) && !matches!(sector.status, 0 | 0x10) {
                self.st1 |= DATA_ERROR;
                if sector.status == 0xb0 {
                    self.st2 |= 0x20;
                }
            }
            if let Some(size) = location.commanded_size {
                self.size_error = true;
                let length = 0x80 << size.min(7);
                if sector.bytes.len() < length {
                    // The controller clocks on past the data field into the gap.
                    let location = *location;
                    self.bytes =
                        raw_track::continuation(media, location.track, location.slot, length);
                    return true;
                }
            }
            if let Some(diagnostic) = &mut self.diagnostic {
                if sector.id != diagnostic.expected {
                    self.st1 |= NO_DATA;
                }
                diagnostic.expected.record = diagnostic.expected.record.wrapping_add(1);
                if sector.bytes.len() != diagnostic.length {
                    if !missing {
                        // The CRC is checked at the commanded length, so it fails.
                        self.st1 |= 0x20;
                        self.st2 |= 0x20;
                    }
                    let location = *location;
                    self.bytes = raw_track::continuation(
                        media,
                        location.track,
                        location.slot,
                        diagnostic.length,
                    );
                    return true;
                }
            }
            self.bytes.extend_from_slice(sector.bytes);
        } else {
            // The controller writes the data mark itself, so the ID is enough.
            let size = match sector.bytes.len() {
                0 => 0x80 << sector.id.size.min(7),
                recorded => recorded,
            };
            self.bytes.resize(size, 0);
        }
        true
    }
}

/// A control mark alone is no read error (Bubilator88Core's `hasReadErrorStatus`):
/// the read goes on past the deleted sector and keeps CM in ST2.
fn read_error(st1: u8, st2: u8) -> bool {
    st1 != 0 || st2 & !CONTROL_MARK != 0
}

fn settle_passed_over(st2: u8) -> u8 {
    if st2 & PASSED_OVER == 0 {
        st2
    } else {
        st2 & !PASSED_OVER | CONTROL_MARK
    }
}

fn command_len(command: u8) -> usize {
    match command & 0x1f {
        0x02 | 0x05 | 0x06 | 0x09 | 0x0c => 9,
        0x0d => 6,
        0x03 | 0x0f => 3,
        0x04 | 0x07 | 0x0a => 2,
        _ => 1,
    }
}

/// The sectors a Read Data or Read Deleted Data command transfers.
struct Selection {
    locations: VecDeque<Location>,
    missing_id: Option<SectorId>,
    /// The read follows slots, not records.
    logical: bool,
}

impl Selection {
    fn not_found() -> Self {
        Self {
            locations: VecDeque::new(),
            missing_id: None,
            logical: false,
        }
    }

    /// The bytes read from the starting head, which Bubilator88Core compares
    /// when the head position and the command's C point at different tracks.
    fn bytes(&self, media: &impl Media, head: u8) -> usize {
        self.locations
            .iter()
            .filter(|location| location.track.head == head)
            .map(|location| {
                let recorded = media
                    .sector(location.track, location.slot)
                    .map_or(0, |sector| sector.bytes.len());
                location
                    .commanded_size
                    .map_or(recorded, |size| recorded.max(0x80 << size.min(7)))
            })
            .sum()
    }
}

/// Bubilator88Core's `executeRead`. Some loaders read with a C that is not the
/// head's position (ヴァルナ), so the command's track is tried as well: an EOT
/// < R read falls back to it when the head's track has no start sector, and a
/// normal read takes whichever track reads more, the head's on a tie. The
/// double-stepped track (`stepped`) stands in for the head's track when only
/// it holds the exact start sector, or when the head's track has none.
fn select_read(
    media: &impl Media,
    head: Track,
    stepped: Option<Track>,
    id: SectorId,
    eot: u8,
    command: u8,
    phase: u64,
) -> Selection {
    let commanded = Track {
        cylinder: id.cylinder,
        ..head
    };
    let stepped = stepped.filter(|stepped| *stepped != head);
    let has_exact = |track| slots_from(media, track, |sector| sector.id == id).is_some();
    let head_exact = has_exact(head);
    let at_stepped = || read_candidate(media, stepped?, id, eot, command, phase);
    let at_head = read_candidate(media, head, id, eot, command, phase);
    if eot < id.record {
        if !head_exact
            && stepped.is_some_and(has_exact)
            && let Some(selection) = at_stepped()
        {
            return selection;
        }
        if at_head.is_some() || commanded == head {
            return at_head.unwrap_or_else(Selection::not_found);
        }
        return at_stepped()
            .or_else(|| read_candidate(media, commanded, id, eot, command, phase))
            .unwrap_or_else(Selection::not_found);
    }
    let current = match at_head {
        Some(at_head) if head_exact || !stepped.is_some_and(has_exact) => Some(at_head),
        at_head => at_stepped().or(at_head),
    };
    if commanded == head {
        return current.unwrap_or_else(Selection::not_found);
    }
    match (
        current,
        read_candidate(media, commanded, id, eot, command, phase),
    ) {
        (Some(at_head), Some(other))
            if other.bytes(media, head.head) > at_head.bytes(media, head.head) =>
        {
            other
        }
        (Some(at_head), _) => at_head,
        (None, other) => other.unwrap_or_else(Selection::not_found),
    }
}

/// Bubilator88Core's `resolveReadCandidate` on one track. The start sector is
/// the one with the commanded CHRN; failing that, Bubilator88Core accepts
/// - for an EOT < R read, the sector with the commanded C, H and R whatever its
///   N, as LUXSOR's loader counts slots regardless of the recorded size;
/// - for R = 1, a track whose only sector is R = 0 (some protected tracks);
/// - from cylinder 0x20, the sector with the commanded C, H and R whatever its
///   N, for protection probes that check the CRC error.
///
/// R >= 0xF0 probes with EOT < R (XYLOS) stay on the record path and need the
/// exact ID, as the loader expects them not to be found.
fn read_candidate(
    media: &impl Media,
    track: Track,
    id: SectorId,
    eot: u8,
    command: u8,
    phase: u64,
) -> Option<Selection> {
    let by_slot = eot < id.record && id.record < 0xf0;
    let high_probe = eot < id.record && !by_slot;
    let exact = slots_from(media, track, |sector| sector.id == id);
    let any_size = || slots_from(media, track, |sector| same_record(sector.id, id));
    let logical = |start, commanded_size| Selection {
        locations: select_logical_slots(media, track, start, commanded_size, eot, command, phase),
        missing_id: None,
        logical: true,
    };
    if by_slot {
        if let Some(start) = exact {
            return Some(logical(start, None));
        }
        if let Some(start) = any_size() {
            return Some(logical(start, Some(id.size)));
        }
        return single_r0_slot(media, track, id).map(|start| logical(start, None));
    }
    if exact.is_none() {
        if let Some(start) = single_r0_slot(media, track, id) {
            return Some(logical(start, None));
        }
        if high_probe || id.cylinder < 0x20 {
            return None;
        }
        any_size()?;
    }
    let (locations, missing_id) =
        select_sectors(media, track, id, eot, command, phase, exact.is_none());
    (!locations.is_empty()).then_some(Selection {
        locations,
        missing_id,
        logical: false,
    })
}

/// A track holding one sector with R = 0, which a read of R = 1 takes as its
/// first slot (Bubilator88Core's `isSingleR0LogicalSlot`).
fn single_r0_slot(media: &impl Media, track: Track, id: SectorId) -> Option<usize> {
    let only = (id.record == 1 && media.sector_count(track) == 1)
        .then(|| media.sector(track, 0))
        .flatten()?;
    (only.id == SectorId { record: 0, ..id }).then_some(0)
}

/// Whether head 1 of an EOT < R Multi-Track read also follows slots.
fn reads_logical_slots(id: SectorId, eot: u8) -> bool {
    eot < id.record && id.record < 0xf0
}

/// Bubilator88Core's logical slot read (`resolveReadSequence`): from `start`,
/// the sectors in physical order up to slot EOT. Multi-Track then reads head 1
/// from its first sector of the cylinder, by slot again if EOT is below that
/// sector's R, else by record.
fn select_logical_slots(
    media: &impl Media,
    track: Track,
    start: usize,
    commanded_size: Option<u8>,
    eot: u8,
    command: u8,
    phase: u64,
) -> VecDeque<Location> {
    let count = media.sector_count(track);
    let end = (usize::from(eot).saturating_sub(1))
        .max(start)
        .min(count - 1);
    let mut selected: VecDeque<_> = (start..=end)
        .filter_map(|slot| location(media, track, slot))
        .collect();
    if let Some(first) = selected.front_mut() {
        first.commanded_size = commanded_size;
    }
    let Some(cylinder) = selected.front().map(|first| first.id.cylinder) else {
        return selected;
    };
    if command & 0x80 == 0 || track.head != 0 {
        return selected;
    }
    let back = Track { head: 1, ..track };
    let Some((slot, first)) = slots_from(media, back, |sector| sector.id.cylinder == cylinder)
        .and_then(|slot| Some((slot, location(media, back, slot)?)))
    else {
        return selected;
    };
    let single_track = command & !0x80;
    if reads_logical_slots(first.id, eot) {
        selected.extend(select_logical_slots(
            media,
            back,
            slot,
            None,
            eot,
            single_track,
            phase,
        ));
    } else {
        selected.extend(select_sectors(media, back, first.id, eot, single_track, phase, false).0);
    }
    selected
}

/// The same C, H and R, whatever the N.
fn same_record(sector: SectorId, id: SectorId) -> bool {
    SectorId {
        size: id.size,
        ..sector
    } == id
}

fn slots_from(
    media: &impl Media,
    track: Track,
    matches: impl Fn(&Sector) -> bool,
) -> Option<usize> {
    (0..media.sector_count(track)).find(|&slot| {
        media
            .sector(track, slot)
            .is_some_and(|sector| matches(&sector))
    })
}

fn location(media: &impl Media, track: Track, slot: usize) -> Option<Location> {
    media.sector(track, slot).map(|sector| Location {
        track,
        slot,
        id: sector.id,
        commanded_size: None,
    })
}

fn select_sectors(
    media: &impl Media,
    track: Track,
    id: SectorId,
    eot: u8,
    command: u8,
    phase: u64,
    any_size: bool,
) -> (VecDeque<Location>, Option<SectorId>) {
    let mut selected = VecDeque::new();
    for head in track.head..=if command & 0x80 != 0 { 1 } else { track.head } {
        let physical = Track { head, ..track };
        let count = media.sector_count(physical);
        let start = (u128::from(phase) * count as u128 / u128::from(REVOLUTION_CYCLES)) as usize;
        let mut wanted = if head == track.head {
            id
        } else {
            SectorId {
                head: 1,
                record: 1,
                ..id
            }
        };
        let diagnostic = command & 0x1f == 2;
        if diagnostic {
            for slot in 0..count {
                if let Some(sector) = media.sector(physical, slot) {
                    selected.push_back(Location {
                        track: physical,
                        slot,
                        id: sector.id,
                        commanded_size: None,
                    });
                    if sector.id.record == eot {
                        break;
                    }
                }
            }
            continue;
        }
        let mut cursor = start;
        let mut first = any_size && head == track.head;
        loop {
            let mark = |slot: usize, sector: Sector| {
                (
                    slot,
                    sector.deleted || sector.status == 0x10,
                    sector.id.size,
                )
            };
            let found = (0..count)
                .map(|offset| (cursor + offset) % count)
                .find_map(|slot| {
                    let sector = media.sector(physical, slot)?;
                    (sector.id == wanted).then(|| mark(slot, sector))
                })
                .or_else(|| {
                    // Bubilator88Core takes the first sector in physical
                    // order whose C, H and R match, whatever its N.
                    first.then_some(())?;
                    (0..count).find_map(|slot| {
                        let sector = media.sector(physical, slot)?;
                        same_record(sector.id, wanted).then(|| mark(slot, sector))
                    })
                });
            first = false;
            let Some((slot, deleted, size)) = found else {
                return (selected, Some(wanted));
            };
            let read = matches!(command & 0x1f, 6 | 0x0c);
            let wrong_mark = read && deleted != (command & 0x1f == 0x0c);
            // Without SK a wrong mark only sets CM, and the read goes on to EOT
            // as in Bubilator88Core's `resolveReadSequence`. With SK the sector is
            // passed over as on the uPD765; Bubilator88Core still reads it.
            // Both set CM: `Transfer::passed_over` finds the gap this leaves.
            if !wrong_mark || command & 0x20 == 0 {
                selected.push_back(Location {
                    track: physical,
                    slot,
                    id: wanted,
                    commanded_size: (size != wanted.size).then_some(wanted.size),
                });
            }
            if wanted.record >= eot {
                break;
            }
            wanted.record += 1;
            cursor = (slot + 1) % count;
        }
    }
    (selected, None)
}
