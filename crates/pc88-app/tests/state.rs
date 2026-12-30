#[allow(dead_code)]
mod support;

use pc88_app::{Cpu, CpuClock, Drive, Key, StateError};
use pc88_storage::FsStorage;
use std::{fs, num::NonZeroU32};
use support::{Assets, observe};

#[test]
fn checkpoint_resumes_mid_frame_with_matching_video_pcm_and_disk_writes() {
    let assets = Assets::new("state-replay");
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let mut live = assets.open(clock, 59);
        observe(&mut live);
        live.set_guest_key(Key::new(2, 1).unwrap(), true).unwrap();
        live.execute_steps(Cpu::Main, NonZeroU32::new(250).unwrap())
            .unwrap();
        let before = live.snapshot();
        let state = live.save_state().unwrap();
        assert_eq!(live.snapshot(), before);
        let mut restored = assets
            .open(clock, 0)
            .load_state(&state, &FsStorage)
            .unwrap();
        assert_eq!(restored.snapshot(), before);
        assert_eq!(
            restored.machine().latest_frame(),
            live.machine().latest_frame()
        );
        let first = observe(&mut live);
        assert_eq!(first.sector, vec![0x5a; 256]);
        assert!(first.pcm.samples.iter().any(|s| *s != [0; 2]));
        assert_eq!(observe(&mut restored), first);
        for session in [&mut restored, &mut live] {
            session
                .set_guest_key(Key::new(2, 2).unwrap(), true)
                .unwrap();
        }
        assert_eq!(observe(&mut restored), observe(&mut live));
        assert_eq!(restored.save_state().unwrap(), live.save_state().unwrap());
    }
}

#[test]
fn rejects_stale_or_damaged_states_without_changing_the_session_or_disk() {
    let assets = Assets::new("state-errors");
    let mut live = assets.open(CpuClock::Mhz4, 59);
    live.reserve_drive(Drive::One).unwrap();
    assert!(matches!(live.save_state(), Err(StateError::Busy)));
    live.release_drive(Drive::One);
    let before = live.snapshot();
    let state = live.save_state().unwrap();
    for length in [0, 7, 39, state.len() - 1] {
        assert!(matches!(
            live.load_state(&state[..length], &FsStorage),
            Err(StateError::Corrupt)
        ));
    }
    let mut bad = state.clone();
    bad[4] = 2;
    assert!(matches!(
        live.load_state(&bad, &FsStorage),
        Err(StateError::Version(2))
    ));
    bad = state.clone();
    bad[41] ^= 1;
    assert!(matches!(
        live.load_state(&bad, &FsStorage),
        Err(StateError::Corrupt)
    ));
    let mut disk = fs::read(assets.disk()).unwrap();
    disk[0] ^= 1;
    fs::write(assets.disk(), &disk).unwrap();
    assert!(matches!(
        live.load_state(&state, &FsStorage),
        Err(StateError::Media(_))
    ));
    assert_eq!(fs::read(assets.disk()).unwrap(), disk);
    assert_eq!(live.snapshot(), before);
}

#[test]
fn file_replacement_preserves_the_previous_save_on_failure() {
    let assets = Assets::new("state-file");
    let path = assets.disk().with_extension("p88s");
    let mut live = assets.open(CpuClock::Mhz8, 0);
    FsStorage.save_state(&path, &live).unwrap();
    let old = live.snapshot();
    observe(&mut live);
    live.reserve_drive(Drive::Two).unwrap();
    assert!(matches!(
        FsStorage.save_state(&path, &live),
        Err(StateError::Busy)
    ));
    live.release_drive(Drive::Two);
    assert_eq!(FsStorage.load_state(&path, &live).unwrap().snapshot(), old);
    FsStorage.save_state(&path, &live).unwrap();
    assert_eq!(
        FsStorage.load_state(&path, &live).unwrap().snapshot(),
        live.snapshot()
    );
    fs::write(assets.disk().with_file_name("N88.ROM"), [0x76]).unwrap();
    let changed = assets.open(CpuClock::Mhz8, 0);
    assert!(matches!(
        FsStorage.load_state(&path, &changed),
        Err(StateError::RomMismatch)
    ));
}

#[test]
fn desktop_close_resumes_paused_with_sub_cpu_pending_boot_and_released_keys() {
    use pc88_app::{BootConfig, ExtRamSize, Session, SessionMode, SoundChip, Volume};
    use pc88_machine::RomSet;
    let config = BootConfig {
        ext_ram: ExtRamSize::Mb1,
        sound_chip: SoundChip::Ym2203,
        ..Default::default()
    };
    let roms = RomSet {
        n88: vec![0xf3, 0x76],
        disk_rom: vec![0x18, 0xfe],
        ..Default::default()
    };
    let mut live = Session::new(config, SessionMode::Paused, roms, Default::default());
    live.explicit_frame().unwrap();
    live.execute_steps(Cpu::Sub, NonZeroU32::new(5).unwrap())
        .unwrap();
    live.stage_boot(BootConfig::default()).unwrap();
    live.set_volume(Volume::FULL).unwrap();
    let key = Key::new(2, 1).unwrap();
    live.set_guest_key(key, true).unwrap();
    live.close_media(&FsStorage, false).unwrap();
    let bytes = live.save_state().unwrap();
    let restored = live.load_state(&bytes, &FsStorage).unwrap();
    let mut expected = live.snapshot();
    expected.mode = SessionMode::Paused;
    assert_eq!(restored.snapshot(), expected);
    assert_eq!(
        restored.machine().sub_cpu().unwrap().registers,
        live.machine().sub_cpu().unwrap().registers
    );
    assert!(live.machine().key_pressed(key));
    assert!(!restored.machine().key_pressed(key));
    let expected_frame = restored.machine().share_frame().unwrap();
    let runtime = pc88_app::Runtime::start(restored, FsStorage, vec![], |_| {}, |_| {}).unwrap();
    let initial = runtime
        .frame()
        .expect("paused restore must publish immediately");
    assert_eq!(initial.id, expected.frame_count);
    assert_eq!(initial.frame, expected_frame);
    assert_eq!(runtime.stop().unwrap().session.snapshot(), expected);
}

#[test]
fn replacement_disk_and_its_insertion_delay_survive_a_checkpoint() {
    use pc88_app::InitialDisk;
    use pc88_machine::{Media, Track};
    let assets = Assets::new("state-swap");
    let mut live = assets.open(CpuClock::Mhz4, 0);
    let mut image = fs::read(assets.disk()).unwrap();
    let mut second = image.clone();
    second[0x2c0] = 0xa5;
    image.extend(second);
    let path = assets.disk().with_file_name("交換用.d88");
    fs::write(&path, image).unwrap();
    let disk = InitialDisk {
        path,
        image_index: 1,
        write_protected: true,
    };
    live.change_mount(Drive::One, Some(disk), &FsStorage)
        .unwrap();
    let track = Track {
        unit: 0,
        cylinder: 0,
        head: 0,
    };
    assert!(!live.machine().media().ready(0));
    let fresh = assets.open(CpuClock::Mhz8, 0);
    let state = live.save_state().unwrap();
    let mut restored = fresh.load_state(&state, &FsStorage).unwrap();
    assert_eq!(restored.snapshot(), live.snapshot());
    for _ in 0..35 {
        assert_eq!(
            live.machine().media().ready(0),
            restored.machine().media().ready(0)
        );
        if live.machine().media().ready(0) {
            break;
        }
        live.explicit_frame().unwrap();
        restored.explicit_frame().unwrap();
    }
    let media = restored.machine().media();
    assert_eq!(media.sector(track, 0).unwrap().bytes[0], 0xa5);
    assert_eq!(media.mounted(1).unwrap().image_index, 1);
    assert!(media.write_protected(0));
    assert_eq!(live.snapshot(), restored.snapshot());
}

#[test]
fn old_and_new_checkpoints_only_require_the_replacement_disk() {
    use pc88_app::InitialDisk;
    use pc88_machine::Media;
    let assets = Assets::new("state-ejected");
    let mut live = assets.open(CpuClock::Mhz4, 0);
    let fresh = assets.open(CpuClock::Mhz8, 0);
    let path = assets.disk().with_file_name("replacement.d88");
    fs::copy(assets.disk(), &path).unwrap();
    let disk = InitialDisk {
        path: path.clone(),
        image_index: 0,
        write_protected: true,
    };
    live.change_mount(Drive::One, Some(disk), &FsStorage)
        .unwrap();
    live.change_mount(Drive::Two, None, &FsStorage).unwrap();
    let expected = live.snapshot();
    let legacy = live.save_state().unwrap();
    live.close_media(&FsStorage, false).unwrap();
    let compact = live.save_state().unwrap();
    fs::remove_file(assets.disk()).unwrap();
    for bytes in [&legacy, &compact] {
        let mut restored = fresh.load_state(bytes, &FsStorage).unwrap();
        assert_eq!(restored.snapshot().mounted_media, expected.mounted_media);
        assert!(!restored.machine().media().ready(0));
        for _ in 0..35 {
            restored.explicit_frame().unwrap();
        }
        assert!(restored.machine().media().ready(0));
        assert!(restored.machine().media().write_protected(0));
    }
    fs::remove_file(path).unwrap();
    assert!(matches!(
        fresh.load_state(&compact, &FsStorage),
        Err(StateError::Media(_))
    ));
}

/// A checkpoint file with a valid checksum around any compressed contents.
fn checkpoint_of(raw: &[u8]) -> Vec<u8> {
    use flate2::{Compression, write::ZlibEncoder};
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(raw).unwrap();
    let body = encoder.finish().unwrap();
    let mut data = b"P88S\x01\0\0\0".to_vec();
    data.extend(Sha256::digest(&body));
    data.extend(body);
    data
}

#[test]
fn oversized_checkpoints_are_refused_before_they_are_decoded() {
    use pc88_app::{BootConfig, MAX_STATE_BYTES, Session, SessionMode};
    const MAX_CONTENTS: usize = 128 << 20;
    let session = Session::new(
        BootConfig::default(),
        SessionMode::Headless,
        Default::default(),
        Default::default(),
    );
    let too_large = |data: &[u8]| match session.load_state(data, &FsStorage) {
        Err(StateError::TooLarge) => true,
        Err(StateError::Corrupt) => false,
        other => panic!("{:?}", other.map(|session| session.snapshot())),
    };
    let file = vec![0; MAX_STATE_BYTES + 1];
    assert!(too_large(&file));
    assert!(!too_large(&file[1..]));
    drop(file);
    // A small file can still expand past the limit.
    let contents = vec![0xff; MAX_CONTENTS + 1];
    assert!(too_large(&checkpoint_of(&contents)));
    assert!(!too_large(&checkpoint_of(&contents[1..])));
}
