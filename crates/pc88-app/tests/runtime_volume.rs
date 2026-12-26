use std::sync::mpsc;
use std::time::Duration;

use pc88_app::{AudioUpdate, BootConfig, Runtime, RuntimeRequest, Session, SessionMode, Volume};
use pc88_storage::FsStorage;

fn next_volume(updates: &mpsc::Receiver<AudioUpdate>) -> Volume {
    loop {
        match updates.recv_timeout(Duration::from_secs(5)) {
            Ok(AudioUpdate::Volume(volume)) => return volume,
            Ok(_) => {}
            Err(error) => panic!("no volume update: {error}"),
        }
    }
}

#[test]
fn owner_sends_the_starting_level_and_each_change_to_the_audio_output() {
    let mut session = Session::new(
        BootConfig::default(),
        SessionMode::Paused,
        Default::default(),
        Default::default(),
    );
    session.set_volume(Volume::new(65).unwrap()).unwrap();
    let (sender, updates) = mpsc::channel();
    let runtime = Runtime::start(
        session,
        FsStorage,
        Vec::new(),
        move |update| {
            let _ = sender.send(update);
        },
        |_| {},
    )
    .unwrap();
    assert_eq!(next_volume(&updates).percent(), 65);
    let quiet = Volume::new(20).unwrap();
    runtime
        .send_control(RuntimeRequest::SetVolume(quiet))
        .unwrap();
    assert_eq!(next_volume(&updates), quiet);
    let hosted = runtime.stop().unwrap();
    assert_eq!(hosted.session.snapshot().volume, quiet);
}
