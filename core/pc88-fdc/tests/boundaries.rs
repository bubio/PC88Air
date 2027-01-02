//! Status bits, result IDs and sector searches at their edges: the second
//! drive, head 1, the last sector of a track and terminal count there.

use pc88_fdc::{BYTE_CYCLES, Fdc, Media, MediaError, REVOLUTION_CYCLES, Sector, SectorId, Track};

struct Entry {
    id: SectorId,
    bytes: Vec<u8>,
    deleted: bool,
    status: u8,
}

/// A sector with this C, H, R and N, filled with `fill`.
fn sector(id: [u8; 4], fill: u8) -> Entry {
    Entry {
        id: id.into(),
        bytes: vec![fill; 0x80 << id[3]],
        deleted: false,
        status: 0,
    }
}

/// N = 0 sectors with these R, each filled with `fill` plus its slot.
fn records(cylinder: u8, head: u8, records: &[u8], fill: u8) -> Vec<Entry> {
    (fill..)
        .zip(records)
        .map(|(fill, &record)| sector([cylinder, head, record, 0], fill))
        .collect()
}

struct Disks {
    ready: [bool; 4],
    protected: bool,
    tracks: Vec<(Track, Vec<Entry>)>,
}

impl Disks {
    fn new() -> Self {
        Self {
            ready: [true; 4],
            protected: false,
            tracks: Vec::new(),
        }
    }

    fn track(mut self, unit: u8, cylinder: u8, head: u8, sectors: Vec<Entry>) -> Self {
        let track = Track {
            unit,
            cylinder,
            head,
        };
        self.tracks.push((track, sectors));
        self
    }

    fn sectors(&self, track: Track) -> &[Entry] {
        self.tracks
            .iter()
            .find(|(at, _)| *at == track)
            .map_or(&[], |(_, sectors)| sectors)
    }
}

impl Media for Disks {
    fn ready(&self, unit: u8) -> bool {
        self.ready[usize::from(unit)]
    }
    fn write_protected(&self, _: u8) -> bool {
        self.protected
    }
    fn sector_count(&self, track: Track) -> usize {
        self.sectors(track).len()
    }
    fn sector(&self, track: Track, slot: usize) -> Option<Sector<'_>> {
        let entry = self.sectors(track).get(slot)?;
        Some(Sector {
            id: entry.id,
            bytes: &entry.bytes,
            deleted: entry.deleted,
            status: entry.status,
        })
    }
    fn write_sector(
        &mut self,
        track: Track,
        slot: usize,
        bytes: &[u8],
        _: bool,
    ) -> Result<(), MediaError> {
        let (_, sectors) = self
            .tracks
            .iter_mut()
            .find(|(at, _)| *at == track)
            .ok_or(MediaError::MissingSector)?;
        sectors[slot].bytes = bytes.to_vec();
        Ok(())
    }
    fn format_track(&mut self, _: Track, _: &[SectorId], _: u8) -> Result<(), MediaError> {
        Err(MediaError::WriteFailed)
    }
}

fn command(fdc: &mut Fdc, disks: &mut Disks, bytes: &[u8]) {
    for &byte in bytes {
        fdc.write_data(byte, disks);
    }
}

fn result(fdc: &mut Fdc, disks: &Disks) -> [u8; 7] {
    assert_eq!(fdc.status() & 0xf0, 0xd0);
    std::array::from_fn(|_| fdc.read_data(disks))
}

fn sense(fdc: &mut Fdc, disks: &mut Disks) -> [u8; 2] {
    command(fdc, disks, &[0x08]);
    std::array::from_fn(|_| fdc.read_data(disks))
}

/// A controller with `unit`'s head on `cylinder`. Neither drive double-steps.
fn fdc_at(disks: &mut Disks, unit: u8, cylinder: u8) -> Fdc {
    let mut fdc = Fdc::default();
    fdc.set_drive_control(0x0c);
    command(&mut fdc, disks, &[0x0f, unit, cylinder]);
    fdc.advance(fdc.cycles_until_event().unwrap_or(0));
    assert_eq!(sense(&mut fdc, disks), [0x20 | unit, cylinder]);
    fdc
}

/// Runs a read, with a terminal count after `limit` bytes if it gets there.
/// Returns the first byte of every 128 and the result.
fn read(fdc: &mut Fdc, disks: &mut Disks, bytes: &[u8], limit: usize) -> (Vec<u8>, [u8; 7]) {
    let (data, result) = read_all(fdc, disks, bytes, limit);
    (data.iter().step_by(0x80).copied().collect(), result)
}

fn read_all(fdc: &mut Fdc, disks: &mut Disks, bytes: &[u8], limit: usize) -> (Vec<u8>, [u8; 7]) {
    command(fdc, disks, bytes);
    let mut data = Vec::new();
    while fdc.status() & 0xf0 != 0xd0 {
        if data.len() == limit {
            fdc.terminal_count();
        } else if fdc.status() & 0x80 != 0 {
            data.push(fdc.read_data(disks));
        } else {
            let wait = fdc.cycles_until_event().expect("the command must end");
            fdc.advance(wait);
        }
    }
    (data, result(fdc, disks))
}

const TO_THE_END: usize = usize::MAX;

#[test]
fn media_hear_of_an_idle_drive_unless_they_decline() {
    assert!(Disks::new().needs_idle_notification());
}

#[test]
fn sense_drive_status_reports_track_zero_ready_two_sides_and_protection() {
    for (ready, protected, cylinder, select, st3) in [
        (true, false, 0, 0, 0x38),
        (true, false, 0, 5, 0x3d),
        (true, false, 3, 0, 0x28),
        (true, true, 0, 1, 0x79),
        // An empty drive has no disk to be protected.
        (false, true, 0, 1, 0x11),
        // The media call it ready, but no such drive is connected.
        (true, true, 0, 2, 0x12),
    ] {
        let mut disks = Disks::new();
        let mut fdc = fdc_at(&mut disks, 0, cylinder);
        disks.ready = [ready; 4];
        disks.protected = protected;
        command(&mut fdc, &mut disks, &[0x04, select]);
        assert_eq!(fdc.read_data(&disks), st3, "{ready} {protected} {select}");
        assert_eq!(fdc.status(), 0x80);
    }
}

#[test]
fn overlapping_seeks_wake_the_cpu_in_deadline_order() {
    let mut disks = Disks::new();
    let mut fdc = Fdc::default();
    command(&mut fdc, &mut disks, &[0x0f, 0, 3]);
    let last = fdc.cycles_until_event().unwrap();
    command(&mut fdc, &mut disks, &[0x0f, 1, 1]);
    let first = fdc.cycles_until_event().unwrap();
    assert_eq!(last, 3 * first);
    fdc.advance(first - 1);
    assert!(!fdc.irq());
    assert_eq!(fdc.cycles_until_event(), Some(1));
    fdc.advance(1);
    assert!(fdc.irq());
    assert_eq!(sense(&mut fdc, &mut disks), [0x21, 1]);
    assert!(!fdc.irq());
    assert_eq!(fdc.cycles_until_event(), Some(last - first));
    fdc.advance(last - first);
    assert!(fdc.irq());
    assert_eq!(sense(&mut fdc, &mut disks), [0x20, 3]);
    assert_eq!(fdc.cycles_until_event(), None);
}

#[test]
fn a_seek_on_an_empty_drive_ends_abnormally_where_it_was() {
    let mut disks = Disks::new();
    disks.ready[1] = false;
    let mut fdc = Fdc::default();
    command(&mut fdc, &mut disks, &[0x0f, 1, 4]);
    assert_eq!(fdc.status(), 0x82);
    fdc.advance(fdc.cycles_until_event().unwrap());
    assert_eq!(fdc.status(), 0x80);
    assert_eq!(sense(&mut fdc, &mut disks), [0x69, 0]);
}

#[test]
fn a_command_in_progress_shows_busy() {
    let mut disks = Disks::new();
    let mut fdc = Fdc::default();
    command(&mut fdc, &mut disks, &[0x46]);
    assert_eq!(fdc.status(), 0x90);
}

#[test]
fn a_transfer_keeps_only_its_own_drive_busy() {
    for unit in [0, 1] {
        let mut disks = Disks::new().track(unit, 0, 1, records(0, 1, &[1], 7));
        let mut fdc = Fdc::default();
        let select = unit | 4;
        command(
            &mut fdc,
            &mut disks,
            &[0x46, select, 0, 1, 1, 0, 1, 0x1b, 0x80],
        );
        assert_eq!(fdc.read_data(&disks), 7);
        assert_eq!(
            [0, 1].map(|drive| fdc.drive_busy(drive)),
            [unit == 0, unit == 1]
        );
    }
}

#[test]
fn the_data_port_reads_ff_during_a_write_and_the_write_goes_on() {
    let mut disks = Disks::new().track(0, 0, 0, records(0, 0, &[1], 7));
    let mut fdc = Fdc::default();
    command(&mut fdc, &mut disks, &[0x45, 0, 0, 0, 1, 0, 1, 0x1b, 0x80]);
    assert_eq!(fdc.read_data(&disks), 0xff);
    for value in 0..0x80 {
        fdc.write_data(value, &mut disks);
        fdc.advance(BYTE_CYCLES);
    }
    assert_eq!(result(&mut fdc, &disks)[..3], [0, 0, 0]);
    assert!(disks.tracks[0].1[0].bytes.iter().copied().eq(0..0x80));
}

#[test]
fn a_seek_end_nobody_sensed_stays_on_the_line_while_read_id_searches() {
    let mut disks = Disks::new().track(0, 0, 0, records(0, 0, &[1], 7));
    let mut fdc = Fdc::default();
    command(&mut fdc, &mut disks, &[0x07, 1]);
    assert!(fdc.irq());
    command(&mut fdc, &mut disks, &[0x4a, 0]);
    assert_eq!(fdc.status(), 0x10);
    assert!(fdc.irq());
}

#[test]
fn a_terminal_count_does_not_end_read_id() {
    let mut disks = Disks::new().track(0, 0, 0, records(0, 0, &[1], 7));
    let mut fdc = Fdc::default();
    command(&mut fdc, &mut disks, &[0x4a, 0]);
    fdc.terminal_count();
    assert_eq!(fdc.status(), 0x10);
    assert!(!fdc.irq());
    fdc.advance(fdc.cycles_until_event().unwrap());
    assert_eq!(result(&mut fdc, &disks), [0, 0, 0, 0, 0, 1, 0]);
}

#[test]
fn a_terminal_count_raises_a_result_irq_that_its_first_byte_dropped() {
    let mut disks = Disks::new();
    let mut fdc = Fdc::default();
    command(&mut fdc, &mut disks, &[0x4a, 0]);
    assert!(fdc.irq());
    fdc.read_data(&disks);
    assert!(!fdc.irq());
    fdc.terminal_count();
    assert!(fdc.irq());
}

#[test]
fn read_id_takes_the_next_header_to_pass_the_head() {
    let quarter = REVOLUTION_CYCLES / 4;
    for (phase, record, wait) in [
        (0, 1, 0),
        (1, 2, quarter - 1),
        (quarter, 2, 0),
        (2 * quarter + 5, 4, quarter - 5),
        (3 * quarter + 1, 1, quarter - 1),
    ] {
        let mut disks = Disks::new().track(0, 0, 0, records(0, 0, &[1, 2, 3, 4], 0));
        let mut fdc = Fdc::default();
        fdc.advance(phase);
        command(&mut fdc, &mut disks, &[0x4a, 0]);
        assert_eq!(fdc.cycles_until_event(), Some(wait + BYTE_CYCLES));
        fdc.advance(wait + BYTE_CYCLES);
        assert_eq!(result(&mut fdc, &disks)[5], record, "phase {phase}");
    }
}

#[test]
fn disk_commands_on_an_empty_or_absent_drive_report_not_ready() {
    for (unit, st0) in [(0, 0x48), (1, 0x49), (2, 0x4a), (3, 0x4b)] {
        let mut disks = Disks::new().track(unit, 0, 0, records(0, 0, &[1], 7));
        disks.ready = [false, false, true, true];
        for bytes in [
            &[0x46, unit, 0, 0, 1, 0, 1, 0x1b, 0x80][..],
            &[0x45, unit, 0, 0, 1, 0, 1, 0x1b, 0x80],
            &[0x4a, unit],
        ] {
            let mut fdc = Fdc::default();
            command(&mut fdc, &mut disks, bytes);
            assert_eq!(result(&mut fdc, &disks)[0], st0, "{bytes:02x?}");
        }
    }
}

#[test]
fn a_recorded_error_ends_the_read_after_its_data() {
    for (status, [st0, st1, st2], fills) in [
        (0x00, [0x41, 0x80, 0x00], &[1, 2][..]),
        (0x10, [0x41, 0x80, 0x40], &[1, 2]),
        (0xa0, [0x41, 0x20, 0x00], &[1]),
        (0xb0, [0x41, 0x20, 0x20], &[1]),
        (0xe0, [0x41, 0x20, 0x00], &[1]),
    ] {
        let mut sectors = records(0, 0, &[1, 2], 1);
        sectors[0].status = status;
        let mut disks = Disks::new().track(1, 0, 0, sectors);
        let mut fdc = Fdc::default();
        let bytes = [0x46, 1, 0, 0, 1, 0, 2, 0x1b, 0x80];
        let (data, ended) = read(&mut fdc, &mut disks, &bytes, TO_THE_END);
        assert_eq!(data, fills, "{status:02x}");
        assert_eq!(ended[..3], [st0, st1, st2], "{status:02x}");
    }
}

#[test]
fn a_missing_data_field_ends_the_read_after_the_usual_pause() {
    let mut sectors = records(0, 0, &[1], 1);
    sectors[0].bytes.clear();
    let mut disks = Disks::new().track(0, 0, 0, sectors);
    let mut fdc = Fdc::default();
    fdc.advance(12_345);
    command(&mut fdc, &mut disks, &[0x46, 0, 0, 0, 1, 0, 1, 0x1b, 0x80]);
    assert_eq!(fdc.cycles_until_event(), Some(800));
}

/// The ID a terminal count reports is the one the read would go on to.
#[test]
fn a_terminal_count_names_the_next_sector_even_if_it_is_missing() {
    let mut disks = Disks::new().track(1, 0, 0, records(0, 0, &[1], 1)).track(
        1,
        0,
        1,
        records(0, 1, &[1, 2], 2),
    );
    for (opcode, head, record, eot, limit, expected) in [
        // R = 2 is not on head 0.
        (0x46, 0, 1, 3, 5, [1, 0, 0, 0, 0, 2, 0]),
        // The last sector of one head, and with Multi-Track of either.
        (0x46, 0, 1, 1, 5, [1, 0, 0, 1, 0, 1, 0]),
        (0x46, 1, 2, 2, 5, [5, 0, 0, 1, 1, 1, 0]),
        (0xc6, 1, 2, 2, 5, [5, 0, 0, 1, 0, 1, 0]),
        // Between two sectors of head 1, whose second is loaded.
        (0xc6, 1, 1, 2, 0x80, [5, 0, 0, 0, 1, 2, 0]),
    ] {
        let mut fdc = Fdc::default();
        let bytes = [opcode, 1 | head << 2, 0, head, record, 0, eot, 0x1b, 0x80];
        let (_, ended) = read(&mut fdc, &mut disks, &bytes, limit);
        assert_eq!(ended, expected, "{bytes:02x?}");
    }
}

#[test]
fn a_multi_track_terminal_count_at_the_end_of_head_zero_names_head_one() {
    let mut disks = Disks::new().track(0, 0, 0, records(0, 0, &[1], 1));
    let mut fdc = Fdc::default();
    let bytes = [0xc6, 0, 0, 0, 1, 0, 1, 0x1b, 0x80];
    let (_, ended) = read(&mut fdc, &mut disks, &bytes, 5);
    assert_eq!(ended, [0, 0, 0, 0, 1, 1, 0]);
}

#[test]
fn a_slot_read_of_head_one_with_multi_track_steps_to_head_zero() {
    let mut disks = Disks::new().track(0, 0, 1, records(0, 1, &[0x11, 0x12], 1));
    let mut fdc = Fdc::default();
    let bytes = [0xc6, 4, 0, 1, 0x12, 0, 2, 0x1b, 0x80];
    let (data, ended) = read(&mut fdc, &mut disks, &bytes, 0x80);
    assert_eq!(data, [2]);
    assert_eq!(ended, [4, 0, 0, 1, 0, 1, 0]);
}

#[test]
fn td_bit_three_controls_the_second_drives_double_step() {
    for (control, expected) in [(0x04, &[9][..]), (0x08, &[]), (0x0c, &[])] {
        let mut disks = Disks::new().track(1, 6, 0, records(3, 0, &[1], 9));
        let mut fdc = fdc_at(&mut disks, 1, 3);
        fdc.set_drive_control(control);
        let bytes = [0x46, 1, 3, 0, 1, 0, 1, 0x1b, 0x80];
        let (data, _) = read(&mut fdc, &mut disks, &bytes, TO_THE_END);
        assert_eq!(data, expected, "{control:02x}");
    }
}

#[test]
fn read_track_uses_the_double_stepped_track_when_the_heads_own_is_empty() {
    let mut disks = Disks::new().track(0, 6, 0, records(3, 0, &[1], 9));
    let mut fdc = fdc_at(&mut disks, 0, 3);
    fdc.set_drive_control(0);
    let bytes = [0x42, 0, 3, 0, 1, 0, 1, 0x1b, 0x80];
    let (data, ended) = read(&mut fdc, &mut disks, &bytes, TO_THE_END);
    assert_eq!(data, [9]);
    assert_eq!(ended, [0x40, 0x80, 0, 3, 0, 1, 0]);
}

#[test]
fn a_write_does_not_take_a_track_without_its_sector_for_the_heads_own() {
    // Only Read Track and Read ID replace an empty track as a whole.
    let mut disks = Disks::new().track(0, 6, 0, records(3, 0, &[1], 9));
    let mut fdc = fdc_at(&mut disks, 0, 3);
    fdc.set_drive_control(0);
    command(&mut fdc, &mut disks, &[0x45, 0, 3, 0, 2, 0, 2, 0x1b, 0x80]);
    assert_eq!(result(&mut fdc, &disks), [0x40, 5, 0, 3, 0, 2, 0]);
}

/// From cylinder 0x20 a sector with another N will do, but an exact ID on the
/// double-stepped track is better. `eot` below R selects the read by slot.
#[test]
fn an_exact_id_on_the_double_stepped_track_beats_another_n_at_the_head() {
    const C: u8 = 0x20;
    for eot in [0, 1] {
        for (at_head, stepped, expected) in [
            ([C, 0, 1, 1], [C, 0, 1, 0], 2),
            ([C, 0, 1, 0], [C, 0, 1, 0], 1),
            ([C, 0, 1, 1], [C, 0, 9, 0], 1),
        ] {
            let mut disks = Disks::new().track(0, C, 0, vec![sector(at_head, 1)]).track(
                0,
                2 * C,
                0,
                vec![sector(stepped, 2)],
            );
            let mut fdc = fdc_at(&mut disks, 0, C);
            fdc.set_drive_control(0);
            let bytes = [0x46, 0, C, 0, 1, 0, eot, 0x1b, 0x80];
            let (data, _) = read(&mut fdc, &mut disks, &bytes, TO_THE_END);
            assert_eq!(data[0], expected, "{eot} {at_head:02x?} {stepped:02x?}");
        }
    }
}

/// The head is on cylinder 0, but both tracks hold sectors of cylinder 2.
#[test]
fn a_read_by_slot_stays_at_the_head_and_one_by_record_goes_where_more_is_read() {
    let disks = || {
        Disks::new()
            .track(0, 0, 0, records(2, 0, &[3], 0x10))
            .track(0, 2, 0, records(2, 0, &[3, 4, 5], 0x20))
    };
    for (eot, expected) in [(2, &[0x10][..]), (3, &[0x10]), (5, &[0x20, 0x21, 0x22])] {
        let bytes = [0x46, 0, 2, 0, 3, 0, eot, 0x1b, 0x80];
        let (data, _) = read(&mut Fdc::default(), &mut disks(), &bytes, TO_THE_END);
        assert_eq!(data, expected, "EOT {eot}");
    }
    // EOT = R reads by record: a longer field on the other track wins.
    let mut longer = disks();
    longer.tracks[1].1[0].bytes = vec![0x20; 0x100];
    for (eot, expected) in [(2, &[0x10][..]), (3, &[0x20, 0x20])] {
        let bytes = [0x46, 0, 2, 0, 3, 0, eot, 0x1b, 0x80];
        let (data, _) = read(&mut Fdc::default(), &mut longer, &bytes, TO_THE_END);
        assert_eq!(data, expected, "EOT {eot}");
    }
}

/// A sector read at a larger N counts with the bytes the read takes.
#[test]
fn the_heads_track_wins_a_tie_at_the_commanded_length() {
    let mut disks = Disks::new()
        .track(0, 0x20, 0, vec![sector([0x30, 0, 1, 0], 1)])
        .track(0, 0x30, 0, vec![sector([0x30, 0, 1, 1], 2)]);
    let mut fdc = fdc_at(&mut disks, 0, 0x20);
    let bytes = [0x46, 0, 0x30, 0, 1, 1, 1, 0x1b, 0xff];
    let (data, ended) = read(&mut fdc, &mut disks, &bytes, TO_THE_END);
    assert_eq!((data.len(), data[0]), (2, 1));
    assert_eq!(ended[1], 0x20);
}

#[test]
fn r_f0_is_the_first_record_that_eot_below_r_does_not_read_by_slot() {
    for (record, expected) in [(0xef, &[1, 1][..]), (0xf0, &[])] {
        let mut disks = Disks::new().track(0, 0, 0, vec![sector([0, 0, record, 1], 1)]);
        let bytes = [0x46, 0, 0, 0, record, 0, 1, 0x1b, 0x80];
        let (data, _) = read(&mut Fdc::default(), &mut disks, &bytes, TO_THE_END);
        assert_eq!(data, expected, "{record:02x}");
    }
}

#[test]
fn only_r1_on_a_track_of_one_sector_reads_r0_in_its_place() {
    for (records_on_track, record, expected) in
        [(&[0][..], 1, &[1][..]), (&[0], 2, &[]), (&[0, 2], 1, &[])]
    {
        let mut disks = Disks::new().track(0, 0, 0, records(0, 0, records_on_track, 1));
        let bytes = [0x46, 0, 0, 0, record, 0, record, 0x1b, 0x80];
        let (data, _) = read(&mut Fdc::default(), &mut disks, &bytes, TO_THE_END);
        assert_eq!(data, expected, "{records_on_track:?} {record}");
    }
}

/// Head 0 is read by slot from R = 0x13. EOT = 5 then decides how head 1,
/// whose sectors are out of order, is read from its first one.
#[test]
fn a_slot_read_goes_on_by_slot_on_head_one_only_if_its_first_r_is_above_eot() {
    for (head_one, expected) in [
        ([4, 1, 5, 2, 3], &[0x10, 0x20, 0x22][..]),
        ([5, 1, 4, 2, 3], &[0x10, 0x20]),
        ([6, 1, 4, 2, 3], &[0x10, 0x20, 0x21, 0x22, 0x23, 0x24]),
        ([0xf0, 1, 4, 2, 3], &[0x10, 0x20]),
    ] {
        let mut disks = Disks::new()
            .track(0, 0, 0, records(0, 0, &[0x13], 0x10))
            .track(0, 0, 1, records(0, 1, &head_one, 0x20));
        let bytes = [0xc6, 0, 0, 0, 0x13, 0, 5, 0x1b, 0x80];
        let (data, _) = read(&mut Fdc::default(), &mut disks, &bytes, TO_THE_END);
        assert_eq!(data, expected, "{head_one:02x?}");
    }
}

#[test]
fn sk_still_passes_over_deleted_sectors_on_head_one_after_a_slot_read() {
    let mut head_one = records(0, 1, &[1, 2, 3], 0x20);
    head_one[1].deleted = true;
    let mut disks = Disks::new()
        .track(0, 0, 0, records(0, 0, &[0x13], 0x10))
        .track(0, 0, 1, head_one);
    let bytes = [0xe6, 0, 0, 0, 0x13, 0, 3, 0x1b, 0x80];
    let (data, _) = read(&mut Fdc::default(), &mut disks, &bytes, TO_THE_END);
    assert_eq!(data, [0x10, 0x20, 0x22]);
}

#[test]
fn a_read_longer_than_the_track_wraps_after_one_revolution() {
    let mut disks = Disks::new().track(0, 0, 0, records(0, 0, &[1, 2], 1));
    let bytes = [0x42, 0, 0, 0, 1, 6, 1, 0x1b, 0xff];
    let (data, _) = read_all(&mut Fdc::default(), &mut disks, &bytes, TO_THE_END);
    // 250 kbit/s for 200 ms.
    const TRACK_BYTES: usize = 6250;
    assert_eq!(data.len(), 0x2000);
    assert_eq!(data[..0x2000 - TRACK_BYTES], data[TRACK_BYTES..]);
}

#[test]
fn the_gap_after_a_data_field_follows_the_common_formats() {
    for (n, count, gap) in [
        (1, 16, 51),
        (2, 9, 80),
        (3, 5, 116),
        (1, 15, 32),
        (0, 16, 32),
    ] {
        let sectors = (1..=count)
            .map(|record| sector([0, 0, record, n], 1))
            .collect();
        let mut disks = Disks::new().track(0, 0, 0, sectors);
        // One sector's worth at the next N runs past the data and its CRC.
        let bytes = [0x42, 0, 0, 0, 1, n + 1, 1, 0x1b, 0xff];
        let (data, _) = read_all(&mut Fdc::default(), &mut disks, &bytes, TO_THE_END);
        let after = &data[(0x80 << n) + 2..];
        let found = after.iter().take_while(|&&byte| byte == 0x4e).count();
        assert_eq!(found, gap, "N = {n}, {count} sectors");
    }
}

#[test]
fn read_track_reports_a_recorded_error_but_reads_on() {
    let mut sectors = records(0, 0, &[1, 2], 1);
    sectors[0].status = 0xb0;
    let mut disks = Disks::new().track(0, 0, 0, sectors);
    let bytes = [0x42, 0, 0, 0, 1, 0, 2, 0x1b, 0x80];
    let (data, ended) = read(&mut Fdc::default(), &mut disks, &bytes, TO_THE_END);
    assert_eq!(data, [1, 2]);
    assert_eq!(ended[..3], [0x40, 0x20, 0x20]);
}
