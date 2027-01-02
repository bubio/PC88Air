use std::sync::{Arc, Mutex};
use std::time::Duration;

use pc88_app::{BootConfig, Session, SessionMode};
use pc88_sdl::{WindowOptions, run_window};
use pc88_storage::FsStorage;

#[test]
#[ignore = "requires SDL video and playback drivers"]
fn sdl_submits_published_frames_and_pulls_audio_from_the_fifo() {
    let session = Session::new(
        BootConfig::default(),
        SessionMode::Running,
        Default::default(),
        Default::default(),
    );
    let frames = Arc::new(Mutex::new(Vec::new()));
    let trace = Arc::clone(&frames);
    let mut submissions = Vec::new();
    let hosted = run_window(
        session,
        FsStorage,
        Vec::new(),
        WindowOptions {
            hidden: true,
            frame_limit: Some(12),
            presentation_interval: Duration::from_millis(5),
            ..WindowOptions::default()
        },
        move |frame| {
            assert!(frame.scheduled <= frame.started);
            assert!(frame.started <= frame.completed);
            assert!(frame.completed <= frame.published);
            trace
                .lock()
                .unwrap()
                .push((frame.id, frame.frame.guest_tick, frame.published));
        },
        |timing, audio| submissions.push((timing, audio)),
    )
    .unwrap();
    assert!(hosted.error.is_none(), "{:?}", hosted.error);
    assert!(hosted.session.snapshot().frame_count >= 12);
    let frames = frames.lock().unwrap();
    assert!(
        frames
            .windows(2)
            .all(|pair| pair[0].0 + 1 == pair[1].0 && pair[0].1 < pair[1].1)
    );
    assert!(!submissions.is_empty());
    assert!(
        submissions
            .windows(2)
            .all(|pair| pair[0].0.frame_id < pair[1].0.frame_id)
    );
    for (timing, _) in &submissions {
        let (_, _, published) = frames
            .iter()
            .find(|(id, _, _)| *id == timing.frame_id)
            .unwrap();
        assert!(timing.success);
        assert!(*published <= timing.started);
        assert!(timing.slot <= timing.started);
        assert!(timing.started <= timing.finished);
    }
    let audio = submissions.last().unwrap().1;
    assert!(audio.requested > 0 && audio.supplied > 0);
    assert!(audio.last_block_start.is_some());
}
