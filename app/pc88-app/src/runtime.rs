use std::collections::HashSet;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::task::{Context, Poll, Waker};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pc88_machine::{Frame, GUEST_HZ, Key, PcmBlock};

use crate::storage::{MediaStorage, RomStorage};
use crate::{
    AudioBuffer, BootConfig, Drive, InitialDisk, MountStatus, Reset, Session, SessionMode,
    SessionSnapshot, Volume,
};

const MAX_REQUESTS: usize = 64;
const SAVE_PERIOD: Duration = Duration::from_secs(2);
const AUTOMATION_POLL: Duration = Duration::from_millis(8);

#[derive(Clone)]
pub struct AutomationConnection {
    pub endpoint: String,
    pub token: String,
}

impl std::fmt::Debug for AutomationConnection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AutomationConnection")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

pub trait RuntimeAutomation<S>: Send + 'static {
    fn control(&self) -> RuntimeControl {
        RuntimeControl::default()
    }
    fn connection(&self) -> Option<AutomationConnection> {
        None
    }
    fn take_diagnostic(&mut self) -> Option<String> {
        None
    }
    fn service_one(&mut self, _: &mut Session, _: &S, _: &[PathBuf], _: &dyn Fn() -> bool) -> bool {
        false
    }
    fn stop(&mut self) {}
    fn restart(&mut self) -> Result<(), String> {
        Ok(())
    }
}

impl<S> RuntimeAutomation<S> for () {}

#[derive(Clone, Debug, Default)]
pub struct RuntimeControl {
    closing: Arc<AtomicBool>,
    close_waker: Arc<Mutex<Option<Waker>>>,
    drives: [Arc<AtomicBool>; 2],
}

impl RuntimeControl {
    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    pub fn poll_closing(&self, context: &Context<'_>) -> Poll<()> {
        let mut waker = self
            .close_waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.is_closing() {
            Poll::Ready(())
        } else {
            match waker.as_mut() {
                Some(waker) => waker.clone_from(context.waker()),
                None => *waker = Some(context.waker().clone()),
            }
            Poll::Pending
        }
    }

    fn set_closing(&self, closing: bool) {
        self.closing.store(closing, Ordering::Release);
        if closing {
            let waker = self
                .close_waker
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }

    pub fn reserve(&self, drive: Drive) -> Option<DriveReservation> {
        let reserved = &self.drives[usize::from(drive.unit())];
        reserved
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(DriveReservation(Arc::clone(reserved)))
    }
}

#[derive(Debug)]
pub struct DriveReservation(Arc<AtomicBool>);

impl Drop for DriveReservation {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Debug)]
struct QueuedRequest(RuntimeRequest, Option<DriveReservation>);

#[derive(Debug)]
pub enum RuntimeRequest {
    Keyboard(Vec<Key>),
    TogglePause,
    Reset(Reset),
    StageBoot(BootConfig),
    SetVolume(Volume),
    /// Also sets how far a late session catches up.
    SetAudioBuffer(AudioBuffer),
    InspectMedia {
        path: PathBuf,
        reply: SyncSender<Result<Vec<MediaImage>, String>>,
    },
    ChangeMedia {
        drive: Drive,
        disk: Option<InitialDisk>,
        retry: bool,
        reply: MediaReply,
    },
    Close {
        retry: bool,
    },
    CancelClose,
    DiscardAndClose,
}

pub type MediaReply = SyncSender<Result<(), String>>;
type PendingMediaReply = Option<(MediaReply, Option<DriveReservation>)>;

#[derive(Debug)]
pub struct MediaImage {
    pub name: Vec<u8>,
    pub write_protected: bool,
}

#[derive(Debug)]
pub enum AudioUpdate {
    Samples(PcmBlock),
    Flush,
    /// The session's playback level, sent at start and after each change.
    Volume(Volume),
    /// A new queue length; [`AudioBuffer::default`] applies until the first one.
    Buffer(AudioBuffer),
}

#[derive(Debug)]
pub struct PublishedFrame {
    pub id: u64,
    pub frame: Arc<Frame>,
    // A weak reference identifies the exact predecessor without keeping its pixels alive.
    changes: Option<(Weak<Frame>, [bool; 400])>,
    pub scheduled: Instant,
    pub deadline: Option<Instant>,
    pub started: Instant,
    pub completed: Instant,
    pub published: Instant,
}

impl PublishedFrame {
    /// Frame IDs and ticks can recur after resets or loading a state.
    pub fn follows(&self, previous: &Self) -> bool {
        self.changes
            .as_ref()
            .is_some_and(|(base, _)| base.as_ptr() == Arc::as_ptr(&previous.frame))
    }

    /// Skip comparisons only when the renderer saw the exact previous frame.
    pub fn rows_to_check(&self, previous: &Self) -> [bool; 400] {
        match &self.changes {
            Some((_, rows)) if self.follows(previous) => *rows,
            _ => [true; 400],
        }
    }
}

#[derive(Debug)]
struct Latest {
    frame: Option<Arc<PublishedFrame>>,
    snapshot: SessionSnapshot,
    diagnostic: Option<String>,
    close_failure: Option<String>,
    connection: Option<AutomationConnection>,
}

#[derive(Debug)]
pub struct HostedSession {
    /// Only a successful close has flushed all media for a new checkpoint.
    pub media_saved: bool,
    pub session: Session,
    pub error: Option<String>,
}

#[derive(Debug)]
pub struct Runtime {
    requests: SyncSender<QueuedRequest>,
    latest: Arc<Mutex<Latest>>,
    owner: JoinHandle<HostedSession>,
    control: RuntimeControl,
}

impl Runtime {
    /// Runs the machine on a single owner thread, independent of display and audio.
    ///
    /// # Errors
    ///
    /// Reports an OS failure to start the thread.
    pub fn start(
        session: Session,
        storage: impl RomStorage + MediaStorage + Send + 'static,
        rom_directories: Vec<PathBuf>,
        audio: impl FnMut(AudioUpdate) + Send + 'static,
        frame_timing: impl FnMut(&PublishedFrame) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_with_automation(session, storage, rom_directories, audio, frame_timing, ())
    }

    /// Starts the owner with an optional automation transport.
    ///
    /// # Errors
    ///
    /// Reports an OS failure to start the thread.
    pub fn start_with_automation<S: RomStorage + MediaStorage + Send + 'static>(
        session: Session,
        storage: S,
        rom_directories: Vec<PathBuf>,
        audio: impl FnMut(AudioUpdate) + Send + 'static,
        frame_timing: impl FnMut(&PublishedFrame) + Send + 'static,
        mut automation: impl RuntimeAutomation<S>,
    ) -> io::Result<Self> {
        let (requests, receiver) = mpsc::sync_channel(MAX_REQUESTS);
        let control = automation.control();
        let owner_control = control.clone();
        // A paused checkpoint will not produce another frame until resumed.
        let snapshot = session.snapshot();
        let frame = session.machine.share_frame().map(|frame| {
            let now = Instant::now();
            Arc::new(PublishedFrame {
                id: snapshot.frame_count,
                frame,
                changes: None,
                scheduled: now,
                deadline: None,
                started: now,
                completed: now,
                published: now,
            })
        });
        let latest = Arc::new(Mutex::new(Latest {
            frame,
            snapshot,
            diagnostic: automation.take_diagnostic(),
            close_failure: None,
            connection: automation.connection(),
        }));
        let published = Arc::clone(&latest);
        let owner = thread::Builder::new()
            .name("pc88-guest".into())
            .spawn(move || {
                run_owner(
                    session,
                    &storage,
                    &rom_directories,
                    &receiver,
                    &published,
                    audio,
                    frame_timing,
                    automation,
                    &owner_control,
                )
            })?;
        Ok(Self {
            requests,
            latest,
            owner,
            control,
        })
    }

    /// # Errors
    ///
    /// Returns the request when the queue is full or the owner has stopped.
    pub fn request(&self, request: RuntimeRequest) -> Result<(), TrySendError<RuntimeRequest>> {
        let close = matches!(request, RuntimeRequest::Close { .. });
        let Some(queued) = self.prepare(request) else {
            return Ok(());
        };
        self.requests
            .try_send(queued)
            .map_err(|error| match error {
                TrySendError::Full(request) => TrySendError::Full(request.0),
                TrySendError::Disconnected(request) => TrySendError::Disconnected(request.0),
            })?;
        if close {
            self.control.set_closing(true);
        }
        Ok(())
    }

    /// # Errors
    ///
    /// Returns the request if the guest owner stopped.
    pub fn send_control(
        &self,
        request: RuntimeRequest,
    ) -> Result<(), mpsc::SendError<RuntimeRequest>> {
        if matches!(request, RuntimeRequest::Close { .. }) {
            self.control.set_closing(true);
        }
        let Some(queued) = self.prepare(request) else {
            return Ok(());
        };
        self.requests
            .send(queued)
            .map_err(|error| mpsc::SendError(error.0.0))
    }

    fn prepare(&self, request: RuntimeRequest) -> Option<QueuedRequest> {
        let reservation = if let RuntimeRequest::ChangeMedia { drive, reply, .. } = &request {
            let Some(reservation) = self.control.reserve(*drive) else {
                let _ = reply.try_send(Err(crate::SessionError::DriveReserved(*drive).to_string()));
                return None;
            };
            Some(reservation)
        } else {
            None
        };
        Some(QueuedRequest(request, reservation))
    }

    pub fn automation_connection(&self) -> Option<AutomationConnection> {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connection
            .clone()
    }

    pub fn frame(&self) -> Option<Arc<PublishedFrame>> {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .frame
            .clone()
    }

    /// Sample the frame and its status under one lock, without cloning media
    /// paths on each UI poll. The projection must not block or reenter Runtime.
    pub fn frame_with_status<T>(
        &self,
        project: fn(&SessionSnapshot) -> T,
    ) -> (Option<Arc<PublishedFrame>>, T) {
        let latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        (latest.frame.clone(), project(&latest.snapshot))
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot
            .clone()
    }

    pub fn diagnostic(&self) -> Option<String> {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .diagnostic
            .take()
    }

    pub fn close_failure(&self) -> Option<String> {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close_failure
            .take()
    }

    pub fn is_finished(&self) -> bool {
        self.owner.is_finished()
    }

    /// Stops the owner at its next request boundary and returns its session.
    ///
    /// # Errors
    ///
    /// Reports if the owner thread panicked.
    pub fn stop(self) -> Result<HostedSession, &'static str> {
        self.control.set_closing(true);
        drop(self.requests);
        self.owner.join().map_err(|_| "guest owner thread panicked")
    }
}

#[allow(clippy::too_many_arguments)]
fn run_owner<S: RomStorage + MediaStorage>(
    mut session: Session,
    storage: &S,
    rom_directories: &[PathBuf],
    requests: &Receiver<QueuedRequest>,
    latest: &Mutex<Latest>,
    mut audio: impl FnMut(AudioUpdate),
    mut frame_timing: impl FnMut(&PublishedFrame),
    mut automation: impl RuntimeAutomation<S>,
    control: &RuntimeControl,
) -> HostedSession {
    let mut due = Instant::now();
    let mut save_due = due + SAVE_PERIOD;
    let mut last_save_error = None;
    let mut host_keys = HashSet::new();
    let mut media_replies: [PendingMediaReply; 2] = [None, None];
    let interrupt = || control.is_closing();
    let mut listening = automation.connection().is_some();
    let mut volume = session.volume();
    audio(AudioUpdate::Volume(volume));
    let mut audio_buffer = AudioBuffer::default();
    let mut media_saved = false;
    let error = loop {
        let now = Instant::now();
        let poll_at = if listening {
            now + AUTOMATION_POLL
        } else {
            save_due
        };
        let next = match session.mode {
            SessionMode::Running => requests.recv_timeout(
                due.min(save_due)
                    .min(poll_at)
                    .saturating_duration_since(now),
            ),
            SessionMode::Paused => {
                requests.recv_timeout(save_due.min(poll_at).saturating_duration_since(now))
            }
            SessionMode::Closing | SessionMode::Headless => {
                requests.recv().map_err(|_| RecvTimeoutError::Disconnected)
            }
        };
        match next {
            Ok(QueuedRequest(request, mut reservation)) => {
                let mut diagnostic = None;
                let mut close_failure = None;
                let mut media_reply = None;
                match request {
                    RuntimeRequest::Keyboard(keys) => {
                        if session.mode == SessionMode::Closing {
                            continue;
                        }
                        let keys: HashSet<_> = keys.into_iter().collect();
                        if keys != host_keys {
                            if let Err(error) = session.advance_generation() {
                                break Some(error.to_string());
                            }
                            for &key in host_keys.difference(&keys) {
                                session.machine.set_key(key, false);
                            }
                            for &key in keys.difference(&host_keys) {
                                session.machine.set_key(key, true);
                            }
                            host_keys = keys;
                        }
                    }
                    RuntimeRequest::TogglePause => {
                        match session.set_running(session.mode == SessionMode::Paused) {
                            Ok(_) => {
                                audio(AudioUpdate::Flush);
                                due = Instant::now();
                            }
                            Err(error) => diagnostic = Some(error.to_string()),
                        }
                    }
                    RuntimeRequest::Reset(reset) => {
                        match session.reset(reset, storage, rom_directories) {
                            Ok(_) => {
                                host_keys.clear();
                                audio(AudioUpdate::Flush);
                                due = Instant::now();
                            }
                            Err(error) => diagnostic = Some(error.to_string()),
                        }
                    }
                    RuntimeRequest::StageBoot(config) => {
                        if let Err(error) = session.stage_boot(config) {
                            diagnostic = Some(error.to_string());
                        }
                    }
                    RuntimeRequest::SetVolume(volume) => {
                        if let Err(error) = session.set_volume(volume) {
                            diagnostic = Some(error.to_string());
                        }
                    }
                    RuntimeRequest::SetAudioBuffer(buffer) => {
                        audio_buffer = buffer;
                        audio(AudioUpdate::Buffer(buffer));
                    }
                    RuntimeRequest::InspectMedia { path, reply } => {
                        let outcome = storage
                            .read_media(&path)
                            .map(|found| {
                                found
                                    .container
                                    .images()
                                    .iter()
                                    .map(|image| MediaImage {
                                        name: image.name_bytes().to_vec(),
                                        write_protected: image.write_protected,
                                    })
                                    .collect()
                            })
                            .map_err(|error| error.to_string());
                        let _ = reply.try_send(outcome);
                    }
                    RuntimeRequest::ChangeMedia {
                        drive,
                        disk,
                        retry,
                        reply,
                    } => {
                        let outcome =
                            session.change_mount_until(drive, disk, storage, retry, &interrupt);
                        match outcome {
                            Ok(result) if result.value == MountStatus::Pending => {
                                media_replies[usize::from(drive.unit())] =
                                    Some((reply, reservation.take()));
                            }
                            result => {
                                media_reply = Some((
                                    reply,
                                    result.map(|_| ()).map_err(|error| error.to_string()),
                                ))
                            }
                        }
                    }
                    RuntimeRequest::Close { retry } => {
                        if session.mode == SessionMode::Closing && !retry {
                            continue;
                        }
                        control.set_closing(true);
                        automation.stop();
                        listening = false;
                        for key in host_keys.drain() {
                            session.machine.set_key(key, false);
                        }
                        audio(AudioUpdate::Flush);
                        let outcome = session.close_media(storage, retry);
                        for (reply, reservation) in
                            media_replies.iter_mut().filter_map(Option::take)
                        {
                            drop(reservation);
                            let _ = reply
                                .try_send(Err(
                                    crate::LaunchError::MediaCanceled { save: None }.to_string()
                                ));
                        }
                        match outcome {
                            Ok(()) => {
                                media_saved = true;
                                break None;
                            }
                            Err(error) => close_failure = Some(error.to_string()),
                        }
                    }
                    RuntimeRequest::CancelClose => match session.cancel_close() {
                        Ok(true) => {
                            control.set_closing(false);
                            diagnostic = automation.restart().err();
                            listening = automation.connection().is_some();
                            due = Instant::now();
                            save_due = due + SAVE_PERIOD;
                        }
                        Ok(false) => {}
                        Err(error) => diagnostic = Some(error.to_string()),
                    },
                    RuntimeRequest::DiscardAndClose => {
                        if session.mode == SessionMode::Closing {
                            break None;
                        }
                    }
                }
                sync_volume(&session, &mut volume, &mut audio);
                let mut shared = latest.lock().unwrap_or_else(PoisonError::into_inner);
                if matches!(session.mode, SessionMode::Closing)
                    || (listening && shared.connection.is_none())
                {
                    shared.connection = automation.connection();
                }
                shared.snapshot = session.snapshot();
                if diagnostic.is_some() {
                    shared.diagnostic = diagnostic;
                }
                if close_failure.is_some() {
                    shared.close_failure = close_failure;
                }
                drop(shared);
                drop(reservation);
                if let Some((reply, result)) = media_reply {
                    let _ = reply.try_send(result);
                }
            }
            Err(RecvTimeoutError::Timeout) if interrupt() => {}
            Err(RecvTimeoutError::Timeout) => {
                let previous_mode = session.mode;
                let previous_frames = session.machine.frame_count();
                if listening
                    && automation.service_one(&mut session, storage, rom_directories, &interrupt)
                {
                    sync_volume(&session, &mut volume, &mut audio);
                    let snapshot = session.snapshot();
                    if snapshot.mode != previous_mode {
                        due = Instant::now();
                        audio(AudioUpdate::Flush);
                    }
                    let mut shared = latest.lock().unwrap_or_else(PoisonError::into_inner);
                    if snapshot.frame_count != previous_frames
                        && let Some(frame) = session.machine.share_frame()
                    {
                        shared.frame = Some(Arc::new(PublishedFrame {
                            id: snapshot.frame_count,
                            frame,
                            changes: None,
                            scheduled: now,
                            deadline: None,
                            started: now,
                            completed: Instant::now(),
                            published: Instant::now(),
                        }));
                    }
                    shared.snapshot = snapshot;
                    drop(shared);
                    publish_media_completions(
                        &mut session,
                        storage,
                        latest,
                        &mut media_replies,
                        &interrupt,
                    );
                }
                if Instant::now() < save_due
                    && (session.mode != SessionMode::Running || Instant::now() < due)
                {
                    continue;
                }
                if interrupt() {
                    continue;
                }
                if Instant::now() >= save_due {
                    let observed = session
                        .flush_disks(storage, false)
                        .err()
                        .map(|error| error.to_string());
                    if observed.is_some() && observed != last_save_error {
                        latest
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .diagnostic = observed.clone();
                    }
                    last_save_error = observed;
                    save_due = Instant::now() + SAVE_PERIOD;
                }
                if session.mode != SessionMode::Running || Instant::now() < due {
                    continue;
                }
                let previous = session.machine.tick();
                let started = Instant::now();
                let base = session
                    .machine
                    .share_frame()
                    .map(|frame| (Arc::downgrade(&frame), frame.guest_tick));
                let pcm = match session.automatic_frame() {
                    Ok(Some(pcm)) => pcm,
                    Ok(None) => continue,
                    Err(error) => break Some(error.to_string()),
                };
                let completed = Instant::now();
                let Some(frame) = session.machine.share_frame() else {
                    break Some("guest did not publish its completed frame".into());
                };
                let changes =
                    base.map(|(base, tick)| (base, session.machine.frame_row_changes(tick)));
                let ticks = frame.guest_tick.value() - previous.value();
                let cadence = Duration::from_secs_f64(ticks as f64 / GUEST_HZ as f64);
                let snapshot = session.snapshot();
                let mut shared = latest.lock().unwrap_or_else(PoisonError::into_inner);
                let published = Arc::new(PublishedFrame {
                    id: snapshot.frame_count,
                    frame,
                    changes,
                    scheduled: due,
                    deadline: Some(due + cadence),
                    started,
                    completed,
                    published: Instant::now(),
                });
                shared.frame = Some(Arc::clone(&published));
                shared.snapshot = snapshot;
                drop(shared);
                frame_timing(&published);
                audio(AudioUpdate::Samples(pcm));
                publish_media_completions(
                    &mut session,
                    storage,
                    latest,
                    &mut media_replies,
                    &interrupt,
                );
                due = next_due(due, started, cadence, audio_buffer.catch_up_frames());
            }
            Err(RecvTimeoutError::Disconnected) => break None,
        }
    };
    automation.stop();
    for key in host_keys {
        session.machine.set_key(key, false);
    }
    audio(AudioUpdate::Flush);
    HostedSession {
        session,
        error,
        media_saved,
    }
}

/// When the frame after the one that `started` is due. Limits the catch-up work
/// after a long host stall to `catch_up` frames.
fn next_due(due: Instant, started: Instant, cadence: Duration, catch_up: u32) -> Instant {
    let earliest = started.checked_sub(cadence * catch_up).unwrap_or(started);
    (due + cadence).max(earliest)
}

/// Passes a level changed by any request or MCP call on to the audio output.
fn sync_volume(session: &Session, sent: &mut Volume, audio: &mut impl FnMut(AudioUpdate)) {
    if session.volume() != *sent {
        *sent = session.volume();
        audio(AudioUpdate::Volume(*sent));
    }
}

fn publish_media_completions(
    session: &mut Session,
    storage: &impl MediaStorage,
    latest: &Mutex<Latest>,
    replies: &mut [PendingMediaReply; 2],
    interrupt: &dyn Fn() -> bool,
) {
    for completion in session.service_media_until(storage, interrupt) {
        let mut shared = latest.lock().unwrap_or_else(PoisonError::into_inner);
        shared.snapshot = session.snapshot();
        if let Some((reply, reservation)) = replies[usize::from(completion.drive.unit())].take() {
            let result = completion
                .result
                .map(|_| ())
                .map_err(|error| error.to_string());
            drop(reservation);
            let _ = reply.try_send(result);
        } else if let Err(error) = completion.result {
            shared.diagnostic = Some(error.to_string());
        }
    }
}

#[cfg(test)]
mod tests;
