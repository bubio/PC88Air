mod support;

use pc88_app::CpuClock;
use pc88_app::storage::MediaStorage;
use pc88_storage::FsStorage;
use support::{Assets, observe, replay};

#[test]
fn fixed_rtc_and_timed_inputs_replay_frames_pcm_and_media_in_both_clocks() {
    let assets = Assets::new("headless-replay");
    let source = FsStorage
        .read_media(&assets.disk())
        .unwrap()
        .source
        .source_revision;
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let replayed = replay(&assets, clock, 59, true);
        assert_eq!(replayed, replay(&assets, clock, 59, true), "{clock:?}");
        let [initial, written, protected] = replayed.as_slice() else {
            unreachable!()
        };
        assert!(initial.frame.pixels.iter().any(|pixel| *pixel != 0));
        assert_ne!(
            initial.frame.pixels,
            observe(&mut assets.open(clock, 58)).frame.pixels
        );
        assert!(initial.pcm.samples.iter().all(|sample| *sample == [0; 2]));
        assert!(written.pcm.samples.iter().any(|sample| *sample != [0; 2]));
        assert_eq!(initial.sector, [0; 256]);
        assert_eq!(written.sector, [0x5a; 256]);
        assert_eq!(protected.sector, written.sector);
        assert_eq!(written.medium_generation, 1);
        assert_eq!(protected.medium_generation, written.medium_generation);
        let writable = replay(&assets, clock, 59, false);
        assert_eq!(writable[2].sector, [0xa5; 256]);
        assert_eq!(writable[2].medium_generation, 2);
        assert!(
            protected
                .state
                .mounted_media
                .iter()
                .all(|disk| disk.as_ref().unwrap().write_protected)
        );
        assert_eq!(protected.state.frame_count, 3);
        assert_eq!(
            FsStorage
                .read_media(&assets.disk())
                .unwrap()
                .source
                .source_revision,
            source
        );
    }
}
