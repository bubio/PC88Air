use pc88_fdc::{BYTE_CYCLES, Fdc, Media, MediaError, REVOLUTION_CYCLES, Sector, SectorId, Track};

#[test]
fn both_spindles_wrap_at_one_revolution_even_beyond_u64_time() {
    let mut fdc = Fdc::default();
    let mut elapsed = 0u128;
    for cycles in [0, REVOLUTION_CYCLES - 1, 1, u64::MAX, 19] {
        fdc.advance(cycles);
        elapsed += u128::from(cycles);
        let expected = (elapsed % u128::from(REVOLUTION_CYCLES)) as u64;
        assert_eq!(fdc.rotation_phase(0), Some(expected));
        assert_eq!(fdc.rotation_phase(1), Some(expected));
        assert_eq!(fdc.rotation_phase(2), None);
    }
}

const ID: SectorId = SectorId {
    cylinder: 7,
    head: 3,
    record: 9,
    size: 0,
};

#[derive(Default)]
struct Disk {
    sectors: Vec<(SectorId, Vec<u8>, bool)>,
    protected: bool,
}

impl Media for Disk {
    fn ready(&self, unit: u8) -> bool {
        unit == 0
    }
    fn write_protected(&self, _: u8) -> bool {
        self.protected
    }
    fn sector_count(&self, track: Track) -> usize {
        if track
            == (Track {
                unit: 0,
                cylinder: 0,
                head: 0,
            })
        {
            self.sectors.len()
        } else {
            0
        }
    }
    fn sector(&self, track: Track, slot: usize) -> Option<Sector<'_>> {
        if slot >= self.sector_count(track) {
            return None;
        }
        let (id, bytes, deleted) = &self.sectors[slot];
        Some(Sector {
            id: *id,
            bytes,
            deleted: *deleted,
            status: 0,
        })
    }
    fn write_sector(
        &mut self,
        track: Track,
        slot: usize,
        bytes: &[u8],
        deleted: bool,
    ) -> Result<(), MediaError> {
        if self.protected {
            return Err(MediaError::WriteProtected);
        }
        if slot >= self.sector_count(track) {
            return Err(MediaError::MissingSector);
        }
        self.sectors[slot].1.copy_from_slice(bytes);
        self.sectors[slot].2 = deleted;
        Ok(())
    }
    fn format_track(&mut self, track: Track, ids: &[SectorId], fill: u8) -> Result<(), MediaError> {
        if self.protected {
            return Err(MediaError::WriteProtected);
        }
        if track.unit != 0 {
            return Err(MediaError::MissingSector);
        }
        self.sectors = ids
            .iter()
            .map(|id| (*id, vec![fill; 128 << id.size], false))
            .collect();
        Ok(())
    }
}

fn command(fdc: &mut Fdc, disk: &mut Disk, bytes: &[u8]) {
    for &byte in bytes {
        fdc.write_data(byte, disk);
    }
}

fn result(fdc: &mut Fdc, disk: &mut Disk) -> [u8; 7] {
    assert_eq!(fdc.status() & 0xf0, 0xd0);
    std::array::from_fn(|_| fdc.read_data(disk))
}

#[test]
fn seeking_unconnected_units_reports_abnormal_seek_end_and_not_ready() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![],
        protected: false,
    };
    for command_bytes in [&[0x0f, 2, 1][..], &[0x07, 3][..]] {
        let unit = command_bytes[1];
        command(&mut fdc, &mut disk, command_bytes);
        assert!(fdc.irq());
        command(&mut fdc, &mut disk, &[8]);
        assert_eq!(fdc.read_data(&disk), 0x68 | unit);
        assert_eq!(fdc.read_data(&disk), 0);
    }
}

#[test]
fn read_rearms_128_cycles_after_the_data_port_read() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![0xa5, 0x5a, 0x11], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 9, 0, 3]);
    assert!(fdc.irq());
    fdc.advance(40);
    assert_eq!(fdc.read_data(&disk), 0xa5);
    assert!(!fdc.irq());
    fdc.advance(BYTE_CYCLES - 1);
    assert_eq!(fdc.read_data(&disk), 0xff);
    fdc.advance(1);
    assert!(fdc.irq());
    assert_eq!(fdc.read_data(&disk), 0x5a);
    fdc.terminal_count();
    assert!(fdc.irq());
    assert_eq!(result(&mut fdc, &mut disk), [0, 0, 0, 8, 3, 1, 0]);
    assert!(!fdc.irq());
    assert_eq!(fdc.status(), 0x80);
}

#[test]
fn terminal_count_preserves_the_next_sectors_pending_byte_irq() {
    let mut fdc = Fdc::default();
    let next_id = SectorId { record: 10, ..ID };
    let mut disk = Disk {
        sectors: vec![(ID, vec![0xa5], false), (next_id, vec![0x5a], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x03, 0xff, 1]);
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 10, 0, 1]);
    assert!(fdc.irq());
    assert_eq!(fdc.read_data(&disk), 0xa5);
    assert_eq!(fdc.status() & 0xf0, 0xf0);
    assert!(fdc.irq());

    fdc.terminal_count();
    assert_eq!(fdc.status() & 0xf0, 0xd0);
    assert!(fdc.irq());
    assert_eq!(result(&mut fdc, &mut disk), [0, 0, 0, 7, 3, 10, 0]);
}

// Bubilator88Core never reports an overrun. PC88Behavior's DISK.ROM takes
// about 36 instructions per byte to read the boot sector.
#[test]
fn a_byte_read_long_after_it_is_ready_completes_without_overrun() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![5, 6, 7], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 9, 0, 3]);
    assert_eq!(fdc.read_data(&disk), 5);
    fdc.advance(10 * BYTE_CYCLES);
    assert_eq!(fdc.cycles_until_event(), None);
    assert_eq!(fdc.read_data(&disk), 6);
    fdc.advance(10 * BYTE_CYCLES);
    assert_eq!(fdc.read_data(&disk), 7);
    fdc.terminal_count();
    assert_eq!(result(&mut fdc, &mut disk), [0, 0, 0, 8, 3, 1, 0]);
}

#[test]
fn the_first_byte_of_a_sector_waits_for_the_guest() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![5, 6, 7], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 9, 0, 3]);
    fdc.advance(10 * BYTE_CYCLES);
    assert_eq!(fdc.cycles_until_event(), None);
    assert_eq!(fdc.read_data(&disk), 5);
    assert_eq!(fdc.cycles_until_event(), Some(BYTE_CYCLES));
}

#[test]
fn rotation_selects_duplicate_ids_by_physical_order() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![0x11; 3], false), (ID, vec![0x22; 3], false)],
        protected: false,
    };
    fdc.advance(REVOLUTION_CYCLES / 2);
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 9, 0, 3]);
    assert_eq!(fdc.read_data(&disk), 0x22);
    fdc.terminal_count();
    result(&mut fdc, &mut disk);
    assert_eq!(fdc.rotation_phase(0), Some(REVOLUTION_CYCLES / 2));
}

#[test]
fn read_id_waits_for_a_header_and_returns_the_recorded_not_physical_chrn() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![
            (ID, vec![4; 3], false),
            (SectorId { record: 2, ..ID }, vec![5; 3], false),
        ],
        protected: false,
    };
    fdc.advance(1);
    command(&mut fdc, &mut disk, &[0x4a, 0]);
    assert!(fdc.drive_busy(0));
    assert!(!fdc.drive_busy(1));
    let wait = fdc.cycles_until_event().unwrap();
    assert_eq!(wait, REVOLUTION_CYCLES / 2 - 1 + BYTE_CYCLES);
    fdc.advance(wait - 1);
    assert!(!fdc.irq());
    fdc.advance(1);
    assert!(fdc.irq());
    assert_eq!(result(&mut fdc, &mut disk), [0, 0, 0, 7, 3, 2, 0]);
}

#[test]
fn a_drive_is_busy_once_a_disk_command_names_its_unit() {
    for unit in [0, 1] {
        let mut fdc = Fdc::default();
        let mut disk = Disk::default();
        command(&mut fdc, &mut disk, &[0x46]);
        assert_eq!([0, 1].map(|unit| fdc.drive_busy(unit)), [false; 2]);
        // Bit 2 is the head, not part of the unit.
        command(&mut fdc, &mut disk, &[4 | unit]);
        assert_eq!(
            [0, 1].map(|other| fdc.drive_busy(other)),
            [unit == 0, unit == 1]
        );
    }
}

#[test]
fn a_command_without_a_unit_leaves_both_drives_idle() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default();
    // Specify: the second byte holds the step rate and the head unload time.
    command(&mut fdc, &mut disk, &[0x03, 0]);
    assert_eq!([0, 1].map(|unit| fdc.drive_busy(unit)), [false; 2]);
}

#[test]
fn seek_completes_without_bus_traffic_and_sense_omits_the_head_bit() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default();
    command(&mut fdc, &mut disk, &[0x0f, 4, 2]);
    assert_eq!(fdc.status(), 0x81);
    let at = fdc.cycles_until_event().unwrap();
    fdc.advance(at - 1);
    assert!(!fdc.irq());
    fdc.advance(1);
    assert!(fdc.irq());
    command(&mut fdc, &mut disk, &[0x08]);
    assert_eq!(fdc.read_data(&disk), 0x20);
    assert_eq!(fdc.read_data(&disk), 2);
    assert!(!fdc.irq());
    assert_eq!(fdc.status(), 0x80);
}

/// The data sheet's SRT steps of 1 ms are for an 8 MHz clock. A 2D drive runs
/// the controller at 4 MHz, which doubles them.
#[test]
fn a_step_takes_two_milliseconds_per_srt_unit_and_six_with_the_disk_rom_setting() {
    const MILLISECOND: u64 = REVOLUTION_CYCLES / 200;
    let settings = (0..16).map(|srt| (Some(srt << 4 | 0x0a), u64::from(16 - srt) * 2));
    // DISK.ROM asks for SRT = Dh; the power-on setting is the fastest one.
    let named = [(Some(0xdf), 6), (None, 2)];
    for (specify, milliseconds) in settings.chain(named) {
        let mut fdc = Fdc::default();
        let mut disk = Disk::default();
        if let Some(value) = specify {
            command(&mut fdc, &mut disk, &[0x03, value, 0x03]);
        }
        command(&mut fdc, &mut disk, &[0x0f, 0, 3]);
        let expected = milliseconds * MILLISECOND * 3;
        assert_eq!(fdc.cycles_until_event(), Some(expected), "{specify:02x?}");
    }
}

#[test]
fn seeking_the_current_cylinder_and_recalibrating_at_zero_complete_immediately() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default();
    command(&mut fdc, &mut disk, &[0x07, 0]);
    assert!(fdc.irq());
    assert_eq!(fdc.cycles_until_event(), None);
    command(&mut fdc, &mut disk, &[0x08]);
    assert_eq!(fdc.read_data(&disk), 0x20);
    assert_eq!(fdc.read_data(&disk), 0);

    command(&mut fdc, &mut disk, &[0x0f, 0, 2]);
    assert!(!fdc.irq());
    fdc.advance(fdc.cycles_until_event().unwrap());
    command(&mut fdc, &mut disk, &[0x08]);
    assert_eq!(fdc.read_data(&disk), 0x20);
    assert_eq!(fdc.read_data(&disk), 2);

    command(&mut fdc, &mut disk, &[0x0f, 4, 2]);
    assert!(fdc.irq());
    assert_eq!(fdc.cycles_until_event(), None);
    command(&mut fdc, &mut disk, &[0x08]);
    assert_eq!(fdc.read_data(&disk), 0x20);
    assert_eq!(fdc.read_data(&disk), 2);
    assert!(!fdc.irq());
}

#[test]
fn alternate_data_direction_and_tc_keep_partial_writes_off_the_disk() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![1, 2, 3], false)],
        protected: false,
    };
    let write = [0x49, 0, 7, 3, 9, 0, 9, 0, 3];
    command(&mut fdc, &mut disk, &write);
    fdc.write_data(0x44, &mut disk);
    fdc.terminal_count();
    assert_eq!(&result(&mut fdc, &mut disk)[..3], &[0, 0, 0]);
    assert_eq!(disk.sectors[0].1, [1, 2, 3]);

    command(&mut fdc, &mut disk, &write);
    assert_eq!(fdc.status() & 0xf0, 0xb0);
    fdc.advance(40);
    fdc.write_data(4, &mut disk);
    fdc.write_data(0xff, &mut disk);
    fdc.advance(BYTE_CYCLES - 1);
    assert!(!fdc.irq());
    fdc.advance(1);
    fdc.write_data(5, &mut disk);
    fdc.advance(BYTE_CYCLES);
    fdc.write_data(6, &mut disk);
    assert_eq!(&result(&mut fdc, &mut disk)[..3], &[0, 0, 0]);
    assert_eq!(disk.sectors[0], (ID, vec![4, 5, 6], true));

    disk.protected = true;
    command(&mut fdc, &mut disk, &write);
    assert_eq!(&result(&mut fdc, &mut disk)[..3], &[0x40, 2, 0]);
    assert_eq!(disk.sectors[0].1, [4, 5, 6]);
}

#[test]
fn a_write_past_the_last_sector_ends_normally_on_tc_and_otherwise_finds_no_data() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![1, 2, 3], false)],
        protected: false,
    };
    let write = [0x45, 0, 7, 3, 9, 0, 0xff, 0, 3];
    command(&mut fdc, &mut disk, &write);
    for value in [4, 5, 6] {
        fdc.write_data(value, &mut disk);
        fdc.advance(BYTE_CYCLES);
    }
    fdc.terminal_count();
    assert_eq!(&result(&mut fdc, &mut disk)[..3], &[0, 0, 0]);
    assert_eq!(disk.sectors[0].1, [4, 5, 6]);

    command(&mut fdc, &mut disk, &write);
    for value in [7, 8, 9] {
        fdc.write_data(value, &mut disk);
        fdc.advance(BYTE_CYCLES);
    }
    fdc.advance(REVOLUTION_CYCLES);
    assert_eq!(&result(&mut fdc, &mut disk)[..3], &[0x40, 4, 0]);
    assert_eq!(disk.sectors[0].1, [7, 8, 9]);
}

#[test]
fn read_result_grace_allows_tc_but_eot_without_tc_reports_end_of_cylinder() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![0xa5], false)],
        protected: false,
    };
    let read = [0x46, 0, 7, 3, 9, 0, 9, 0, 1];
    command(&mut fdc, &mut disk, &read);
    assert_eq!(fdc.read_data(&disk), 0xa5);
    fdc.advance(799);
    assert!(!fdc.irq());
    fdc.terminal_count();
    assert_eq!(&result(&mut fdc, &mut disk)[..3], &[0, 0, 0]);

    command(&mut fdc, &mut disk, &read);
    assert_eq!(fdc.read_data(&disk), 0xa5);
    fdc.advance(800);
    assert_eq!(result(&mut fdc, &mut disk), [0x40, 0x80, 0, 7, 3, 9, 0]);

    command(&mut fdc, &mut disk, &read);
    assert_eq!(fdc.read_data(&disk), 0xa5);
    fdc.advance(800);
    fdc.terminal_count();
    assert!(fdc.irq());
    assert_eq!(result(&mut fdc, &mut disk), [0, 0, 0, 8, 3, 1, 0]);
}

// Bubilator88Core ignores ND. PC88Behavior's DISK.ROM specifies DMA mode, and
// Ys's disk-CPU loader then halts for an IRQ on each byte.
#[test]
fn specify_dma_mode_still_raises_irq_for_each_byte() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![0xa5; 2], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x03, 0xdf, 2]);
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 9, 0, 2]);
    assert_eq!(fdc.status() & 0xf0, 0xf0);
    assert!(fdc.irq());
    assert_eq!(fdc.read_data(&disk), 0xa5);
    assert!(!fdc.irq());
    fdc.advance(BYTE_CYCLES);
    assert!(fdc.irq());
    fdc.terminal_count();
    assert!(fdc.irq());
    result(&mut fdc, &mut disk);
    assert!(!fdc.irq());
}

#[test]
fn format_uses_the_received_id_and_fill() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default();
    command(&mut fdc, &mut disk, &[0x4d, 0, 0, 1, 0, 0xe5]);
    for value in [7, 3, 9, 0] {
        fdc.write_data(value, &mut disk);
        fdc.advance(BYTE_CYCLES);
    }
    assert_eq!(result(&mut fdc, &mut disk), [0, 0, 0, 7, 3, 9, 0]);
    assert_eq!(disk.sectors[0], (ID, vec![0xe5; 128], false));
}

fn crc16(bytes: &[u8]) -> [u8; 2] {
    let crc = bytes.iter().fold(0xffff_u16, |crc, &byte| {
        (0..8).fold(crc ^ (u16::from(byte) << 8), |crc, _| {
            if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            }
        })
    });
    crc.to_be_bytes()
}

fn read_bytes(fdc: &mut Fdc, disk: &Disk, count: usize) -> Vec<u8> {
    (0..count)
        .map(|_| {
            let byte = fdc.read_data(disk);
            fdc.advance(BYTE_CYCLES);
            byte
        })
        .collect()
}

#[test]
fn read_diagnostic_longer_than_the_data_field_streams_the_raw_track() {
    let mut fdc = Fdc::default();
    let first = SectorId {
        cylinder: 0,
        head: 0,
        record: 1,
        size: 1,
    };
    let second = SectorId { record: 2, ..first };
    let mut disk = Disk {
        sectors: vec![
            (first, vec![0x11; 256], false),
            (second, vec![0x22; 256], false),
        ],
        protected: false,
    };
    // Read Diagnostic of R1..R2 with N=2: 512 bytes from each data field.
    command(&mut fdc, &mut disk, &[0x42, 0, 0, 0, 1, 2, 2, 0x1b, 0xff]);
    let bytes = read_bytes(&mut fdc, &disk, 512);
    assert_eq!(bytes[..256], [0x11; 256]);
    let mut field = vec![0xa1, 0xa1, 0xa1, 0xfb];
    field.extend([0x11; 256]);
    assert_eq!(bytes[256..258], crc16(&field));
    assert_eq!(bytes[258..290], [0x4e; 32]);
    assert_eq!(bytes[290..302], [0; 12]);
    let mut id = vec![0xa1, 0xa1, 0xa1, 0xfe, 0, 0, 2, 1];
    let crc = crc16(&id);
    id.extend(crc);
    assert_eq!(bytes[302..312], id[..]);
    // The second sector streams from its own data field.
    assert_eq!(read_bytes(&mut fdc, &disk, 256), [0x22; 256]);
    read_bytes(&mut fdc, &disk, 256);
    fdc.advance(800);
    // N differs from both IDs and the CRC fails at the commanded length.
    assert_eq!(result(&mut fdc, &mut disk), [0x40, 0x24, 0x20, 0, 0, 2, 1]);
}

#[test]
fn read_diagnostic_of_the_recorded_length_reads_the_data_field_only() {
    let mut fdc = Fdc::default();
    let first = SectorId {
        cylinder: 0,
        head: 0,
        record: 1,
        size: 0,
    };
    let mut disk = Disk {
        sectors: vec![(first, vec![0x33; 128], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x42, 0, 0, 0, 1, 0, 1, 0x1b, 0x80]);
    assert_eq!(read_bytes(&mut fdc, &disk, 128), [0x33; 128]);
    fdc.advance(800);
    assert_eq!(result(&mut fdc, &mut disk)[..3], [0x40, 0x80, 0]);
}

#[test]
fn a_missing_following_id_is_not_reported_as_normal_eot() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![
            (ID, vec![0x44], false),
            (SectorId { record: 11, ..ID }, vec![0x55], false),
        ],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 11, 0, 1]);
    assert_eq!(fdc.read_data(&disk), 0x44);
    fdc.advance(800);
    assert_eq!(result(&mut fdc, &mut disk), [0x40, 4, 0, 7, 3, 10, 0]);
}

// Bubilator88 KNOWN_PITFALLS "FDC Seek 完了割り込みが ReadData を破壊": a seek end on another drive must not
// raise the line mid-transfer. A spurious IRQ wakes the sub CPU's HALT/INI
// loop before the byte is ready, and the data shifts by one byte.
#[test]
fn a_seek_ending_during_a_transfer_raises_irq_only_after_execution() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![0xa5, 0x5a], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x0f, 1, 4]);
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 9, 0, 2]);
    // End the seek just before the second byte, so that only it could raise
    // the line.
    let seek_end = fdc.cycles_until_event().unwrap();
    fdc.advance(seek_end - 1);
    assert_eq!(fdc.read_data(&disk), 0xa5);
    fdc.advance(1);
    assert!(!fdc.irq(), "seek end leaked into the transfer");
    fdc.advance(BYTE_CYCLES);
    assert!(fdc.irq());

    fdc.terminal_count();
    assert_eq!(result(&mut fdc, &mut disk), [0, 0, 0, 8, 3, 1, 0]);
    assert!(fdc.irq(), "the deferred seek end was lost");

    command(&mut fdc, &mut disk, &[0x08]);
    assert_eq!(fdc.read_data(&disk) & 0x23, 0x21);
    assert!(!fdc.irq());
}

// As in Bubilator88Core, moving a data byte drops the line whatever raised it,
// or a seek end that the program never sensed would wake every HALT between
// the bytes.
#[test]
fn a_seek_end_pending_before_a_transfer_leaves_the_line_with_the_first_byte() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![0xa5, 0x5a], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x0f, 1, 4]);
    let seek_end = fdc.cycles_until_event().unwrap();
    fdc.advance(seek_end);
    assert!(fdc.irq());

    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 9, 0, 2]);
    assert!(fdc.irq());
    assert_eq!(fdc.read_data(&disk), 0xa5);
    assert!(!fdc.irq());

    fdc.terminal_count();
    result(&mut fdc, &mut disk);
    assert!(fdc.irq(), "only Sense Interrupt Status takes the seek end");
    command(&mut fdc, &mut disk, &[0x08]);
    assert_eq!(fdc.read_data(&disk) & 0x23, 0x21);
    assert!(!fdc.irq());
}

// The disk firmware takes the No Data IRQ in its byte loop, then issues TC and
// halts with interrupts enabled until it sees the IRQ again (Tir na Nog).
#[test]
fn a_result_holds_the_line_through_tc_until_its_first_byte_is_read() {
    let mut fdc = Fdc::default();
    let mut disk = Disk {
        sectors: vec![(ID, vec![0x44], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 0x10, 0, 0x10, 0, 1]);
    assert!(fdc.irq());
    fdc.terminal_count();
    assert!(fdc.irq());
    assert_eq!(fdc.read_data(&disk), 0x40);
    assert!(!fdc.irq());
}

// Bubilator88Core's `hasReadErrorStatus` leaves the control mark out: a Read
// Data that meets a deleted sector carries CM, but TC still ends it normally
// with the next sector's ID (Super Pitfall checks this on track 0).
#[test]
fn terminal_count_after_a_deleted_sector_ends_normally_with_the_control_mark() {
    let mut fdc = Fdc::default();
    let next_id = SectorId { record: 10, ..ID };
    let mut disk = Disk {
        sectors: vec![(ID, vec![0x44], true), (next_id, vec![0x55], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 10, 0, 1]);
    assert_eq!(fdc.read_data(&disk), 0x44);
    fdc.terminal_count();
    assert_eq!(result(&mut fdc, &mut disk), [0, 0, 0x40, 7, 3, 10, 0]);
}

#[test]
fn a_read_continues_past_a_deleted_sector_to_the_next_one() {
    let mut fdc = Fdc::default();
    let next_id = SectorId { record: 10, ..ID };
    let mut disk = Disk {
        sectors: vec![(ID, vec![0x44], true), (next_id, vec![0x55], false)],
        protected: false,
    };
    command(&mut fdc, &mut disk, &[0x46, 0, 7, 3, 9, 0, 10, 0, 1]);
    assert_eq!(fdc.read_data(&disk), 0x44);
    assert_eq!(fdc.read_data(&disk), 0x55);
}
