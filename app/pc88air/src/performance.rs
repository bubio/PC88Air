use std::fs::OpenOptions;
use std::io::{self, BufWriter, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pc88_app::PublishedFrame;
use pc88_sdl::{AudioMetrics, PresentationTiming};
#[cfg(windows)]
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

const QUEUE_CAPACITY: usize = 512;

pub struct Trace {
    recorder: Recorder,
    writer: JoinHandle<io::Result<()>>,
}

#[derive(Clone)]
pub struct Recorder {
    events: SyncSender<Event>,
    omitted: Arc<AtomicUsize>,
}

enum Event {
    Frame {
        id: u64,
        guest_tick: u64,
        times: [Instant; 5],
    },
    Presentation(PresentationTiming, AudioMetrics),
}

struct Clock {
    instant: Instant,
    counter: i64,
    frequency: i64,
    alignment: i64,
}

impl Clock {
    /// Nanoseconds since the trace began.
    #[cfg(not(windows))]
    fn calibrate() -> io::Result<Self> {
        Ok(Self {
            instant: Instant::now(),
            counter: 0,
            frequency: 1_000_000_000,
            alignment: 0,
        })
    }

    /// The system's performance counter, to match other tools' traces.
    #[cfg(windows)]
    fn calibrate() -> io::Result<Self> {
        let (mut before, mut after, mut frequency) = (0, 0, 0);
        // QPC writes to live local buffers.
        if unsafe { QueryPerformanceFrequency(&raw mut frequency) } == 0
            || unsafe { QueryPerformanceCounter(&raw mut before) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let instant = Instant::now();
        if unsafe { QueryPerformanceCounter(&raw mut after) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            instant,
            counter: before + (after - before) / 2,
            frequency,
            alignment: after - before,
        })
    }

    fn counter_at(&self, instant: Instant) -> i128 {
        let ticks = |duration: Duration| {
            duration.as_nanos() as i128 * i128::from(self.frequency) / 1_000_000_000
        };
        i128::from(self.counter) + ticks(instant.saturating_duration_since(self.instant))
            - ticks(self.instant.saturating_duration_since(instant))
    }
}

impl Trace {
    pub fn from_environment() -> io::Result<Option<Self>> {
        let Some(path) = std::env::var_os("PC88AIR_PERFORMANCE_TRACE") else {
            return Ok(None);
        };
        let clock = Clock::calibrate()?;
        let mut output =
            BufWriter::new(OpenOptions::new().write(true).create_new(true).open(path)?);
        let (events, receiver) = mpsc::sync_channel::<Event>(QUEUE_CAPACITY);
        let omitted = Arc::new(AtomicUsize::new(0));
        let omissions = Arc::clone(&omitted);
        let writer = thread::Builder::new()
            .name("pc88-performance".into())
            .spawn(move || {
                writeln!(
                    output,
                    "pc88air-performance,1,{},{},{}",
                    std::process::id(),
                    clock.frequency,
                    clock.alignment
                )?;
                for event in receiver {
                    event.write(&mut output, &clock)?;
                }
                writeln!(output, "omitted,{}", omissions.load(Ordering::Relaxed))?;
                output.flush()
            })?;
        Ok(Some(Self {
            recorder: Recorder { events, omitted },
            writer,
        }))
    }

    pub fn recorder(&self) -> Recorder {
        self.recorder.clone()
    }

    pub fn finish(self) -> io::Result<()> {
        drop(self.recorder);
        self.writer
            .join()
            .map_err(|_| io::Error::other("Performance trace writer panicked."))?
    }
}

impl Recorder {
    pub fn frame(&self, frame: &PublishedFrame) {
        let Some(deadline) = frame.deadline else {
            return;
        };
        self.record(Event::Frame {
            id: frame.id,
            guest_tick: frame.frame.guest_tick.value(),
            times: [
                frame.scheduled,
                deadline,
                frame.started,
                frame.completed,
                frame.published,
            ],
        });
    }

    pub fn present(&self, timing: PresentationTiming, audio: AudioMetrics) {
        self.record(Event::Presentation(timing, audio));
    }

    fn record(&self, event: Event) {
        if self.events.try_send(event).is_err() {
            self.omitted.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Event {
    fn write(self, output: &mut impl Write, clock: &Clock) -> io::Result<()> {
        match self {
            Self::Frame {
                id,
                guest_tick,
                times,
            } => {
                let [scheduled, deadline, started, completed, published] =
                    times.map(|t| clock.counter_at(t));
                writeln!(
                    output,
                    "frame,{id},{guest_tick},{scheduled},{deadline},{started},{completed},{published}"
                )
            }
            Self::Presentation(timing, audio) => {
                let [slot, started, finished] =
                    [timing.slot, timing.started, timing.finished].map(|t| clock.counter_at(t));
                writeln!(
                    output,
                    "present,{},{slot},{started},{finished},{},{},{},{},{},{},{}",
                    timing.frame_id,
                    u8::from(timing.success),
                    audio.requested,
                    audio.supplied,
                    audio.discarded,
                    audio.underrun_frames,
                    audio.underrun_events,
                    audio.overrun_events
                )
            }
        }
    }
}
