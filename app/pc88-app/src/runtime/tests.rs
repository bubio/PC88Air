//! The owner thread, driven from outside and inspected from its automation slot.

use std::sync::atomic::AtomicUsize;
use std::task::Wake;

use super::*;
use crate::fake::{
    FakeStorage, Saved, begin_guest_write, d88, disk, finish_guest_write, guest_write,
};

const PATIENCE: Duration = Duration::from_secs(20);

type Job = Box<dyn FnOnce(&mut Session) + Send>;

/// Runs closures on the owner thread between its own steps.
struct Probe {
    control: RuntimeControl,
    jobs: Receiver<Job>,
    connected: bool,
    restart: Result<(), String>,
}

impl RuntimeAutomation<FakeStorage> for Probe {
    fn control(&self) -> RuntimeControl {
        self.control.clone()
    }

    fn connection(&self) -> Option<AutomationConnection> {
        self.connected.then(|| AutomationConnection {
            endpoint: "here".into(),
            token: "secret".into(),
        })
    }

    fn take_diagnostic(&mut self) -> Option<String> {
        Some("port taken".into())
    }

    fn service_one(
        &mut self,
        session: &mut Session,
        _: &FakeStorage,
        _: &[PathBuf],
        _: &dyn Fn() -> bool,
    ) -> bool {
        self.jobs.try_recv().map(|job| job(session)).is_ok()
    }

    fn stop(&mut self) {
        self.connected = false;
    }

    fn restart(&mut self) -> Result<(), String> {
        self.connected = true;
        self.restart.clone()
    }
}

#[derive(Clone, Copy, Debug)]
struct Timing {
    id: u64,
    scheduled: Instant,
    deadline: Instant,
    started: Instant,
    completed: Instant,
    published: Instant,
}

struct Host {
    runtime: Runtime,
    control: RuntimeControl,
    jobs: mpsc::Sender<Job>,
    audio: Receiver<AudioUpdate>,
    frames: Receiver<Timing>,
}

impl Host {
    fn start(session: Session, storage: &FakeStorage) -> Self {
        Self::start_with(session, storage, Ok(()), |_| {})
    }

    fn start_with(
        session: Session,
        storage: &FakeStorage,
        restart: Result<(), String>,
        mut on_frame: impl FnMut(u64) + Send + 'static,
    ) -> Self {
        let control = RuntimeControl::default();
        let (jobs, receiver) = mpsc::channel();
        let (audio_sender, audio) = mpsc::channel();
        let (frame_sender, frames) = mpsc::channel();
        let runtime = Runtime::start_with_automation(
            session,
            storage.clone(),
            Vec::new(),
            move |update| {
                let _ = audio_sender.send(update);
            },
            move |frame| {
                let _ = frame_sender.send(Timing {
                    id: frame.id,
                    scheduled: frame.scheduled,
                    deadline: frame.deadline.unwrap(),
                    started: frame.started,
                    completed: frame.completed,
                    published: frame.published,
                });
                on_frame(frame.id);
            },
            Probe {
                control: control.clone(),
                jobs: receiver,
                connected: true,
                restart,
            },
        )
        .unwrap();
        Self {
            runtime,
            control,
            jobs,
            audio,
            frames,
        }
    }

    /// Runs `job` on the owner thread and returns after its effects are published.
    fn with<T: Send + 'static>(&self, job: impl FnOnce(&mut Session) -> T + Send + 'static) -> T {
        let (reply, result) = mpsc::channel();
        self.jobs
            .send(Box::new(move |session| {
                let _ = reply.send(job(session));
            }))
            .unwrap();
        let value = result.recv_timeout(PATIENCE).unwrap();
        // The owner takes this job only after it published the first one.
        let (reply, result) = mpsc::channel();
        self.jobs
            .send(Box::new(move |_| {
                let _ = reply.send(());
            }))
            .unwrap();
        result.recv_timeout(PATIENCE).unwrap();
        value
    }

    fn send(&self, request: RuntimeRequest) {
        self.runtime.send_control(request).unwrap();
    }

    /// Sends a request that the owner handles before it runs another job.
    fn apply(&self, request: RuntimeRequest) {
        self.send(request);
        self.with(|_| {});
    }

    fn change(&self, drive: Drive, name: Option<&str>) -> Receiver<Result<(), String>> {
        let (reply, result) = mpsc::sync_channel(1);
        self.send(RuntimeRequest::ChangeMedia {
            drive,
            disk: name.map(disk),
            retry: false,
            reply,
        });
        result
    }

    /// The audio updates so far, without the samples.
    fn audio_events(&self) -> Vec<String> {
        self.audio
            .try_iter()
            .filter(|update| !matches!(update, AudioUpdate::Samples(_)))
            .map(|update| format!("{update:?}"))
            .collect()
    }

    fn stop(self) -> HostedSession {
        self.runtime.stop().unwrap()
    }
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + PATIENCE;
    while !ready() {
        assert!(Instant::now() < end, "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn paused(storage: &FakeStorage) -> Session {
    storage.open(SessionMode::Paused, [Some(disk("a")), None])
}

fn mounted(runtime: &Runtime, drive: Drive) -> Option<PathBuf> {
    let media = runtime.snapshot().mounted_media;
    media[usize::from(drive.unit())]
        .as_ref()
        .and_then(|disk| disk.path.clone())
}

/// Each frame is due when the last one ends, except that a session later than
/// `catch_up` frames gives up the rest.
fn assert_schedule(frames: &[Timing], catch_up: u32) {
    for pair in frames.windows(2) {
        let cadence = pair[0].deadline - pair[0].scheduled;
        assert_eq!(
            pair[1].scheduled,
            pair[0].deadline.max(pair[0].started - cadence * catch_up)
        );
    }
}

#[test]
fn a_longer_audio_buffer_lets_a_late_session_catch_up_further() {
    let storage = FakeStorage::with_disks(&[]);
    let session = storage.open(SessionMode::Paused, [None, None]);
    let host = Host::start_with(session, &storage, Ok(()), |id| {
        if id == 3 {
            thread::sleep(Duration::from_millis(80));
        }
    });
    host.apply(RuntimeRequest::SetAudioBuffer(AudioBuffer::Ms200));
    host.apply(RuntimeRequest::TogglePause);
    let frames: Vec<_> = (0..8)
        .map(|_| host.frames.recv_timeout(PATIENCE).unwrap())
        .collect();
    assert_schedule(&frames, 10);
    let events = host.audio_events();
    let buffer = format!("{:?}", AudioUpdate::Buffer(AudioBuffer::Ms200));
    assert!(events.contains(&buffer), "{events:?}");
}

#[test]
fn catching_up_stops_at_the_limit() {
    let ms = Duration::from_millis;
    let due = Instant::now();
    let next = |late, catch_up| next_due(due, due + ms(late), ms(18), catch_up) - due;
    assert_eq!(next(36, 1), ms(18));
    assert_eq!(next(50, 1), ms(32));
    assert_eq!(next(90, 4), ms(18));
    assert_eq!(next(100, 4), ms(28));
    // The limit never reaches past the sound that is queued.
    assert_eq!(
        AudioBuffer::ALL.map(AudioBuffer::catch_up_frames),
        [1, 4, 7, 10]
    );
}

#[test]
fn a_running_session_publishes_each_frame_on_the_guest_schedule() {
    let storage = FakeStorage::with_disks(&[]);
    let session = storage.open(SessionMode::Running, [None, None]);
    // One slow callback makes the owner late, and it must not rush to catch up.
    let host = Host::start_with(session, &storage, Ok(()), |id| {
        if id == 3 {
            thread::sleep(Duration::from_millis(80));
        }
    });
    let frames: Vec<_> = (0..8)
        .map(|_| host.frames.recv_timeout(PATIENCE).unwrap())
        .collect();
    for (index, frame) in frames.iter().enumerate() {
        assert_eq!(frame.id, index as u64 + 1);
        assert!(frame.scheduled <= frame.started);
        assert!(frame.started <= frame.completed && frame.completed <= frame.published);
        let rate = 1.0 / (frame.deadline - frame.scheduled).as_secs_f64();
        assert!((50.0..65.0).contains(&rate), "{rate} Hz");
    }
    assert_schedule(&frames, 1);
    // The owner wakes for the frames, not only for its periodic saves.
    let prompt = frames
        .iter()
        .filter(|frame| frame.started - frame.scheduled < SAVE_PERIOD / 2);
    assert!(prompt.count() >= 4);
    let (frame, count) = host
        .runtime
        .frame_with_status(|snapshot| snapshot.frame_count);
    assert_eq!(frame.unwrap().id, count);
    assert!(count >= 8);
    let samples = host.audio.try_iter().find_map(|update| match update {
        AudioUpdate::Samples(block) => Some(block.samples.len()),
        _ => None,
    });
    assert!(samples.is_some_and(|count| count > 500));
    let hosted = host.stop();
    assert_eq!(hosted.error, None);
    assert!(!hosted.media_saved);
}

#[test]
fn pausing_stops_the_frames_and_drops_queued_audio() {
    let storage = FakeStorage::with_disks(&[]);
    let session = storage.open(SessionMode::Running, [None, None]);
    let host = Host::start(session, &storage);
    host.frames.recv_timeout(PATIENCE).unwrap();
    host.audio_events();
    host.apply(RuntimeRequest::TogglePause);
    let snapshot = host.runtime.snapshot();
    assert_eq!(snapshot.mode, SessionMode::Paused);
    assert_eq!(host.audio_events(), ["Flush"]);
    host.frames.try_iter().count();
    thread::sleep(Duration::from_millis(60));
    assert_eq!(
        host.with(|session| session.machine.frame_count()),
        snapshot.frame_count
    );
    assert_eq!(host.frames.try_iter().count(), 0);
    host.apply(RuntimeRequest::TogglePause);
    assert_eq!(host.runtime.snapshot().mode, SessionMode::Running);
    assert_eq!(host.audio_events(), ["Flush"]);
    host.frames.recv_timeout(PATIENCE).unwrap();
    // Automation changes the mode without a request.
    host.with(|session| session.set_running(false).map(|_| ()))
        .unwrap();
    assert_eq!(host.runtime.snapshot().mode, SessionMode::Paused);
    assert_eq!(host.audio_events(), ["Flush"]);
}

#[test]
fn row_hints_require_the_same_frame_even_when_ids_and_ticks_match() {
    let now = Instant::now();
    let publish = || PublishedFrame {
        id: 1,
        frame: Arc::new(Frame {
            guest_tick: pc88_machine::GuestTick::new(1),
            width: 640,
            height: 400,
            pixels: Vec::new(),
        }),
        changes: None,
        scheduled: now,
        deadline: None,
        started: now,
        completed: now,
        published: now,
    };
    let previous = publish();
    let mut next = publish();
    assert!(!next.follows(&previous));
    assert!(next.rows_to_check(&previous).into_iter().all(|row| row));
    next.changes = Some((Arc::downgrade(&previous.frame), [false; 400]));
    assert!(next.follows(&previous));
    assert!(!next.follows(&publish()));
    assert!(!next.rows_to_check(&previous).into_iter().any(|row| row));
    assert!(next.rows_to_check(&publish()).into_iter().all(|row| row));
}

#[test]
fn frames_that_automation_runs_are_published() {
    let storage = FakeStorage::with_disks(&[]);
    let session = storage.open(SessionMode::Paused, [None, None]);
    let host = Host::start(session, &storage);
    assert!(host.runtime.frame().is_none());
    host.with(|_| {});
    assert!(host.runtime.frame().is_none());
    host.with(|session| {
        session.explicit_frame().unwrap();
    });
    let frame = host.runtime.frame().unwrap();
    assert_eq!((frame.id, frame.deadline), (1, None));
    // A job that runs no frame leaves the published one in place.
    host.with(|session| session.set_volume(Volume::FULL).map(|_| ()))
        .unwrap();
    assert!(Arc::ptr_eq(&frame, &host.runtime.frame().unwrap()));
    assert_eq!(host.runtime.snapshot().volume, Volume::FULL);
    let events = host.audio_events();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(
        events[1],
        format!("{:?}", AudioUpdate::Volume(Volume::FULL))
    );
}

#[test]
fn the_host_keyboard_changes_only_the_keys_that_differ() {
    let storage = FakeStorage::with_disks(&[]);
    let session = storage.open(SessionMode::Paused, [None, None]);
    let host = Host::start(session, &storage);
    let keys = [0, 1, 2].map(|bit| Key::new(2, bit).unwrap());
    let pressed = move |session: &mut Session| keys.map(|key| session.machine.key_pressed(key));
    host.with(move |session| session.set_guest_key(keys[2], true).map(|_| ()))
        .unwrap();
    let generation = host.runtime.snapshot().generation;
    host.apply(RuntimeRequest::Keyboard(vec![keys[0]]));
    assert_eq!(host.with(pressed), [true, false, true]);
    host.apply(RuntimeRequest::Keyboard(vec![keys[0]]));
    assert_eq!(host.runtime.snapshot().generation, generation + 1);
    // A key that automation holds stays down.
    host.apply(RuntimeRequest::Keyboard(vec![keys[1]]));
    assert_eq!(host.with(pressed), [false, true, true]);
    assert_eq!(host.runtime.snapshot().generation, generation + 2);
    let mut hosted = host.stop();
    assert_eq!(pressed(&mut hosted.session), [false, false, true]);
}

#[test]
fn settings_and_resets_are_applied_and_failures_are_reported_once() {
    let storage = FakeStorage::with_disks(&[]);
    let session = storage.open(SessionMode::Paused, [None, None]);
    let host = Host::start(session, &storage);
    assert_eq!(host.runtime.diagnostic().as_deref(), Some("port taken"));
    assert_eq!(host.runtime.diagnostic(), None);
    let config = BootConfig {
        cpu_clock: crate::CpuClock::Mhz8,
        ..BootConfig::default()
    };
    assert_ne!(config, BootConfig::default());
    host.apply(RuntimeRequest::StageBoot(config));
    assert_eq!(host.runtime.snapshot().pending_boot, Some(config));
    host.audio_events();
    let key = Key::new(2, 1).unwrap();
    host.apply(RuntimeRequest::Keyboard(vec![key]));
    host.apply(RuntimeRequest::Reset(Reset::Warm));
    let snapshot = host.runtime.snapshot();
    assert_eq!(snapshot.active_config, config);
    assert_eq!(snapshot.pending_boot, None);
    assert_eq!(host.audio_events(), ["Flush"]);
    // The host still holds the key, so the next report presses it again.
    host.apply(RuntimeRequest::Keyboard(vec![key]));
    assert!(host.with(move |session| session.machine.key_pressed(key)));
    assert_eq!(host.runtime.diagnostic(), None);
    storage.files().roms = None;
    host.apply(RuntimeRequest::Reset(Reset::Cold(Default::default())));
    assert_eq!(
        host.runtime.diagnostic().as_deref(),
        Some("missing required ROM N88.ROM in []")
    );
    assert_eq!(host.runtime.diagnostic(), None);
    assert_eq!(host.audio_events(), Vec::<String>::new());
}

#[test]
fn inspecting_a_file_lists_its_images_without_mounting_it() {
    let storage = FakeStorage::with_disks(&["a", "b"]);
    storage.change("b", |file| {
        file.bytes = d88(&[("ONE", false), ("TWO", true)])
    });
    let host = Host::start(paused(&storage), &storage);
    let inspect = |name: &str| {
        let (reply, result) = mpsc::sync_channel(1);
        host.send(RuntimeRequest::InspectMedia {
            path: name.into(),
            reply,
        });
        result.recv_timeout(PATIENCE).unwrap()
    };
    let images: Vec<_> = inspect("b")
        .unwrap()
        .into_iter()
        .map(|image| (image.name, image.write_protected))
        .collect();
    assert_eq!(images, [(b"ONE".to_vec(), false), (b"TWO".to_vec(), true)]);
    assert_eq!(inspect("none").unwrap_err(), "none: no such disk");
    assert_eq!(mounted(&host.runtime, Drive::One), Some("a".into()));
}

#[test]
fn a_media_change_answers_when_it_is_done_and_holds_its_drive_until_then() {
    let storage = FakeStorage::with_disks(&["a", "b"]);
    let host = Host::start(paused(&storage), &storage);
    let done = host.change(Drive::Two, Some("b"));
    assert_eq!(done.recv_timeout(PATIENCE).unwrap(), Ok(()));
    assert_eq!(mounted(&host.runtime, Drive::Two), Some("b".into()));
    let failed = host.change(Drive::Two, Some("none"));
    assert_eq!(
        failed.recv_timeout(PATIENCE).unwrap(),
        Err("none: no such disk".into())
    );

    host.with(|session| begin_guest_write(session, 0));
    let queued = host.change(Drive::One, Some("b"));
    host.with(|_| {});
    assert_eq!(queued.try_recv(), Err(mpsc::TryRecvError::Empty));
    let refused = host.change(Drive::One, None);
    assert_eq!(
        refused.recv_timeout(PATIENCE).unwrap(),
        Err("drive 1 is busy".into())
    );
    host.with(|session| finish_guest_write(session, 7));
    assert_eq!(queued.recv_timeout(PATIENCE).unwrap(), Ok(()));
    assert_eq!(mounted(&host.runtime, Drive::One), Some("b".into()));
    // The answer frees the drive.
    let ejected = host.change(Drive::One, None);
    assert_eq!(ejected.recv_timeout(PATIENCE).unwrap(), Ok(()));
    assert_eq!(mounted(&host.runtime, Drive::One), None);
}

#[test]
fn a_queued_change_that_automation_made_reports_its_failure() {
    let storage = FakeStorage::with_disks(&["a"]);
    let host = Host::start(paused(&storage), &storage);
    host.runtime.diagnostic();
    storage.files().fail_save = true;
    let files = storage.clone();
    host.with(move |session| {
        begin_guest_write(session, 0);
        session.change_mount(Drive::One, None, &files).unwrap();
        finish_guest_write(session, 7);
    });
    assert_eq!(host.runtime.diagnostic().as_deref(), Some("a: cannot save"));
    assert_eq!(mounted(&host.runtime, Drive::One), Some("a".into()));
}

#[test]
fn closing_saves_the_disks_and_ends_the_owner() {
    let storage = FakeStorage::with_disks(&["a"]);
    let host = Host::start(paused(&storage), &storage);
    host.with(|session| {
        guest_write(session, 0, 7);
        begin_guest_write(session, 0);
    });
    let queued = host.change(Drive::One, None);
    host.with(|_| {});
    assert!(!host.control.is_closing());
    assert!(!host.runtime.is_finished());
    host.audio_events();
    host.runtime
        .request(RuntimeRequest::Close { retry: false })
        .unwrap();
    assert!(host.control.is_closing());
    assert_eq!(
        queued.recv_timeout(PATIENCE).unwrap(),
        Err("Media change canceled: shutdown".into())
    );
    wait_for("the owner did not end", || host.runtime.is_finished());
    assert_eq!(host.audio_events(), ["Flush", "Flush"]);
    assert!(matches!(
        host.runtime.request(RuntimeRequest::TogglePause),
        Err(TrySendError::Disconnected(RuntimeRequest::TogglePause))
    ));
    assert!(matches!(
        host.runtime.send_control(RuntimeRequest::CancelClose),
        Err(mpsc::SendError(RuntimeRequest::CancelClose))
    ));
    let hosted = host.stop();
    assert!(hosted.media_saved);
    assert_eq!(hosted.error, None);
    assert_eq!(storage.files().saved.len(), 1);
}

/// Starts with an unsaved write and storage that refuses to save it.
fn unsavable(restart: Result<(), String>) -> (Host, FakeStorage) {
    let storage = FakeStorage::with_disks(&["a"]);
    storage.files().fail_save = true;
    let mut session = paused(&storage);
    guest_write(&mut session, 0, 7);
    let host = Host::start_with(session, &storage, restart, |_| {});
    host.runtime.diagnostic();
    (host, storage)
}

fn wait_for_close_failure(host: &Host) {
    let mut failure = None;
    wait_for("closing did not fail", || {
        failure = host.runtime.close_failure();
        failure.is_some()
    });
    assert_eq!(failure.as_deref(), Some("a: cannot save"));
    assert_eq!(host.runtime.close_failure(), None);
}

#[test]
fn a_failed_close_can_be_retried() {
    let (host, storage) = unsavable(Ok(()));
    let connection = host.runtime.automation_connection().unwrap();
    assert_eq!(connection.token, "secret");
    assert_eq!(
        format!("{connection:?}"),
        "AutomationConnection { endpoint: \"here\", .. }"
    );
    let key = Key::new(2, 1).unwrap();
    host.apply(RuntimeRequest::Keyboard(vec![key]));
    host.send(RuntimeRequest::Close { retry: false });
    wait_for_close_failure(&host);
    assert_eq!(host.runtime.snapshot().mode, SessionMode::Closing);
    assert!(host.runtime.automation_connection().is_none());
    let attempts = storage.files().saved.len();
    // Another plain close does not try again, and keys no longer reach the guest.
    host.send(RuntimeRequest::Close { retry: false });
    host.send(RuntimeRequest::Keyboard(vec![key]));
    storage.files().fail_save = false;
    host.send(RuntimeRequest::Close { retry: true });
    wait_for("the owner did not end", || host.runtime.is_finished());
    let retried = Saved {
        path: "a".into(),
        images: vec![(0, 1)],
        retry: true,
    };
    assert_eq!(storage.files().saved[attempts..], [retried]);
    let hosted = host.stop();
    assert!(hosted.media_saved);
    assert!(!hosted.session.machine.key_pressed(key));
}

#[test]
fn a_canceled_close_resumes_the_session_and_its_automation() {
    let (host, storage) = unsavable(Err("port lost".into()));
    // Without a close there is nothing to cancel or discard.
    host.apply(RuntimeRequest::CancelClose);
    host.apply(RuntimeRequest::DiscardAndClose);
    assert_eq!(host.runtime.diagnostic(), None);
    host.send(RuntimeRequest::Close { retry: false });
    wait_for_close_failure(&host);
    assert!(host.control.is_closing());
    let attempts = storage.files().saved.len();
    host.apply(RuntimeRequest::CancelClose);
    assert!(!host.control.is_closing());
    assert_eq!(host.runtime.snapshot().mode, SessionMode::Paused);
    assert!(host.runtime.automation_connection().is_some());
    assert_eq!(host.runtime.diagnostic().as_deref(), Some("port lost"));
    // The next save attempt waits for a whole period again.
    host.with(|_| {});
    assert_eq!(storage.files().saved.len(), attempts);
    host.send(RuntimeRequest::Close { retry: false });
    wait_for_close_failure(&host);
    host.send(RuntimeRequest::DiscardAndClose);
    wait_for("the owner did not end", || host.runtime.is_finished());
    assert!(!host.stop().media_saved);
}

#[test]
fn a_shutdown_in_progress_holds_back_automation_and_frames() {
    let storage = FakeStorage::with_disks(&[]);
    let session = storage.open(SessionMode::Running, [None, None]);
    let host = Host::start(session, &storage);
    host.frames.recv_timeout(PATIENCE).unwrap();
    host.control.set_closing(true);
    // A step that had already begun may still finish.
    thread::sleep(Duration::from_millis(300));
    host.frames.try_iter().count();
    let (sender, served) = mpsc::channel();
    host.jobs
        .send(Box::new(move |_| {
            let _ = sender.send(());
        }))
        .unwrap();
    assert_eq!(
        served.recv_timeout(Duration::from_millis(60)),
        Err(RecvTimeoutError::Timeout)
    );
    assert_eq!(host.frames.try_iter().count(), 0);
    host.control.set_closing(false);
    served.recv_timeout(PATIENCE).unwrap();
    host.frames.recv_timeout(PATIENCE).unwrap();
}

/// Waits for the first periodic save, which fails, and for its report.
fn first_failed_autosave(mode: SessionMode) -> (Host, FakeStorage, Instant) {
    let storage = FakeStorage::with_disks(&["a"]);
    storage.files().fail_save = true;
    let mut session = storage.open(mode, [Some(disk("a")), None]);
    guest_write(&mut session, 0, 7);
    let start = Instant::now();
    let host = Host::start(session, &storage);
    host.runtime.diagnostic();
    wait_for("no save", || !storage.files().saved.is_empty());
    assert!(start.elapsed() >= SAVE_PERIOD);
    host.with(|_| {});
    assert_eq!(host.runtime.diagnostic().as_deref(), Some("a: cannot save"));
    (host, storage, start)
}

#[test]
fn a_periodic_save_reports_a_repeated_failure_once() {
    let (host, storage, start) = first_failed_autosave(SessionMode::Paused);
    wait_for("no second save", || storage.files().saved.len() >= 2);
    assert!(start.elapsed() >= SAVE_PERIOD * 2);
    host.with(|_| {});
    assert_eq!(host.runtime.diagnostic(), None);
    assert_eq!(host.with(|session| session.machine.frame_count()), 0);
}

#[test]
fn a_running_session_keeps_running_through_periodic_saves() {
    let (host, _storage, _) = first_failed_autosave(SessionMode::Running);
    host.frames.try_iter().count();
    host.frames.recv_timeout(PATIENCE).unwrap();
}

#[test]
fn a_full_queue_hands_the_request_back() {
    let storage = FakeStorage::with_disks(&[]);
    let session = storage.open(SessionMode::Paused, [None, None]);
    let host = Host::start(session, &storage);
    let (release, blocked) = mpsc::channel::<()>();
    let (sender, entered) = mpsc::channel();
    host.jobs
        .send(Box::new(move |_| {
            let _ = sender.send(());
            let _ = blocked.recv();
        }))
        .unwrap();
    entered.recv_timeout(PATIENCE).unwrap();
    for _ in 0..MAX_REQUESTS {
        host.runtime.request(RuntimeRequest::TogglePause).unwrap();
    }
    assert!(matches!(
        host.runtime.request(RuntimeRequest::Close { retry: false }),
        Err(TrySendError::Full(RuntimeRequest::Close { retry: false }))
    ));
    // A close that was not queued does not count as one.
    assert!(!host.control.is_closing());
    drop(release);
    host.with(|_| {});
    assert_eq!(host.runtime.snapshot().mode, SessionMode::Paused);
}

#[derive(Default)]
struct CountingWaker(AtomicUsize);

impl Wake for CountingWaker {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn closing_wakes_the_latest_waiting_task_once() {
    let control = RuntimeControl::default();
    let wakers = [(); 2].map(|()| Arc::new(CountingWaker::default()));
    let poll = |index: usize| {
        let waker = Waker::from(Arc::clone(&wakers[index]));
        control.poll_closing(&Context::from_waker(&waker))
    };
    let counts = || {
        wakers
            .each_ref()
            .map(|waker| waker.0.load(Ordering::SeqCst))
    };
    assert_eq!(poll(0), Poll::Pending);
    assert_eq!(poll(1), Poll::Pending);
    control.set_closing(false);
    assert_eq!(counts(), [0, 0]);
    control.set_closing(true);
    assert_eq!(counts(), [0, 1]);
    assert_eq!(poll(0), Poll::Ready(()));
    control.set_closing(true);
    assert_eq!(counts(), [0, 1]);
}

#[test]
fn a_reservation_holds_one_drive_until_it_is_dropped() {
    let control = RuntimeControl::default();
    let reservation = control.reserve(Drive::One);
    assert!(reservation.is_some());
    assert!(control.reserve(Drive::One).is_none());
    assert!(control.clone().reserve(Drive::Two).is_some());
    drop(reservation);
    assert!(control.reserve(Drive::One).is_some());
}

#[test]
fn a_runtime_without_automation_has_no_connection_or_diagnostic() {
    let storage = FakeStorage::with_disks(&[]);
    let session = storage.open(SessionMode::Paused, [None, None]);
    let runtime = Runtime::start(session, storage, Vec::new(), |_| {}, |_| {}).unwrap();
    assert!(runtime.automation_connection().is_none());
    assert_eq!(runtime.diagnostic(), None);
    assert!(!runtime.control.is_closing());
    runtime.stop().unwrap();
    let mut idle = ();
    let mut session = FakeStorage::with_disks(&[]).open(SessionMode::Paused, [None, None]);
    let storage = FakeStorage::default();
    assert!(!RuntimeAutomation::<FakeStorage>::service_one(
        &mut idle,
        &mut session,
        &storage,
        &[],
        &|| false
    ));
}
