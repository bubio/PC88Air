use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use pc88_app::{AudioBuffer, AudioUpdate, GuestTick, Volume};
use sdl3::AudioSubsystem;
use sdl3::audio::{AudioCallback, AudioFormatNum, AudioSpec, AudioStream, AudioStreamWithCallback};

#[derive(Clone, Copy, Debug, Default)]
pub struct AudioMetrics {
    pub requested: u64,
    pub supplied: u64,
    pub discarded: u64,
    pub underrun_frames: u64,
    pub underrun_events: u64,
    pub overrun_events: u64,
    pub last_block_start: Option<GuestTick>,
}

#[derive(Debug)]
struct Fifo {
    frames: VecDeque<[i16; 2]>,
    stats: AudioMetrics,
    flush: u64,
    active: bool,
    error: Option<String>,
    /// Applied as samples leave the queue, so a change is heard at once.
    volume: Volume,
    buffer: AudioBuffer,
}

impl Fifo {
    /// Queued before playback starts, so that a late guest is not heard.
    fn start_frames(&self) -> usize {
        self.buffer.millis() as usize * 48
    }

    /// Leaves room for guest blocks that arrive while the queue is at its
    /// playing level.
    fn capacity(&self) -> usize {
        self.start_frames() + 2176
    }

    fn flush(&mut self) {
        self.stats.discarded += self.frames.len() as u64;
        self.frames.clear();
        self.flush = self.flush.wrapping_add(1);
        self.active = false;
    }
}

impl Default for Fifo {
    /// Plays at full level until the session sends its own.
    fn default() -> Self {
        Self {
            frames: VecDeque::new(),
            stats: AudioMetrics::default(),
            flush: 0,
            active: false,
            error: None,
            volume: Volume::FULL,
            buffer: AudioBuffer::default(),
        }
    }
}

/// Scales one sample, rounding half away from zero; 100% leaves it unchanged.
fn scale(sample: i16, volume: Volume) -> i16 {
    let scaled = i32::from(sample) * i32::from(volume.percent());
    let half = i32::from(Volume::MAX / 2) * scaled.signum();
    // |result| <= |sample| because the percentage is at most 100.
    ((scaled + half) / i32::from(Volume::MAX)) as i16
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AudioQueue(Arc<Mutex<Fifo>>);

impl AudioQueue {
    pub(crate) fn push(&self, update: AudioUpdate) {
        let mut fifo = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match update {
            AudioUpdate::Volume(volume) => fifo.volume = volume,
            AudioUpdate::Buffer(buffer) => {
                // Playback starts over once the new amount is queued.
                if buffer != fifo.buffer {
                    fifo.buffer = buffer;
                    fifo.flush();
                }
            }
            AudioUpdate::Flush => fifo.flush(),
            AudioUpdate::Samples(block) => {
                fifo.stats.last_block_start = Some(block.start_tick);
                let overflow =
                    (fifo.frames.len() + block.samples.len()).saturating_sub(fifo.capacity());
                if overflow != 0 {
                    fifo.stats.overrun_events += 1;
                    fifo.stats.discarded += overflow as u64;
                }
                let old = overflow.min(fifo.frames.len());
                fifo.frames.drain(..old);
                fifo.frames
                    .extend(block.samples.into_iter().skip(overflow - old));
            }
        }
    }

    pub(crate) fn metrics(&self) -> AudioMetrics {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).stats
    }

    pub(crate) fn error(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .error
            .take()
    }

    pub(crate) fn playback(
        &self,
        audio: &AudioSubsystem,
    ) -> Result<AudioStreamWithCallback<Playback>, String> {
        let spec = AudioSpec {
            freq: Some(48_000),
            channels: Some(2),
            format: Some(i16::audio_format()),
        };
        let callback = Playback {
            queue: self.clone(),
            flush: 0,
            buffer: Vec::new(),
        };
        let playback = audio
            .open_playback_stream(&spec, callback)
            .map_err(|error| error.to_string())?;
        playback.resume().map_err(|error| error.to_string())?;
        Ok(playback)
    }
}

pub(crate) struct Playback {
    queue: AudioQueue,
    flush: u64,
    buffer: Vec<i16>,
}

impl Playback {
    fn fill(&mut self, frames: usize) -> bool {
        let mut fifo = self.queue.0.lock().unwrap_or_else(PoisonError::into_inner);
        let flush = self.flush != fifo.flush;
        self.flush = fifo.flush;
        // Prime the queue before draining the first guest frame after a flush.
        let start_frames = frames.clamp(fifo.start_frames(), fifo.capacity());
        fifo.active |= fifo.frames.len() >= start_frames;
        let count = if fifo.active {
            frames.min(fifo.frames.len())
        } else {
            0
        };
        fifo.stats.requested += frames as u64;
        fifo.stats.supplied += count as u64;
        if fifo.active && count < frames {
            fifo.stats.underrun_events += 1;
            fifo.stats.underrun_frames += (frames - count) as u64;
        }
        self.buffer.clear();
        let volume = fifo.volume;
        let (first, second) = fifo.frames.as_slices();
        let split = count.min(first.len());
        self.buffer.extend_from_slice(first[..split].as_flattened());
        self.buffer
            .extend_from_slice(second[..count - split].as_flattened());
        fifo.frames.drain(..count);
        drop(fifo);
        if volume.percent() != Volume::MAX {
            for sample in &mut self.buffer {
                *sample = scale(*sample, volume);
            }
        }
        self.buffer.resize(frames * 2, 0);
        flush
    }
}

impl AudioCallback<i16> for Playback {
    fn callback(&mut self, stream: &mut AudioStream, requested: i32) {
        let frames = (requested.max(0) as usize).div_ceil(2);
        let flushed = self.fill(frames);
        let result = if flushed { stream.clear() } else { Ok(()) }
            .and_then(|()| stream.put_data_i16(&self.buffer));
        if let Err(error) = result {
            self.queue
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .error = Some(error.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pc88_app::PcmBlock;

    /// The default 40 ms at 48 kHz, and the room above it.
    const PLAYBACK_START_FRAMES: usize = 1920;
    const CAPACITY: usize = 4096;

    #[test]
    fn playback_primes_three_guest_frames_and_covers_a_delayed_wakeup() {
        let queue = AudioQueue::default();
        let mut playback = Playback {
            queue: queue.clone(),
            flush: 0,
            buffer: Vec::new(),
        };
        for _ in 0..2 {
            let supplied_before = queue.metrics().supplied;
            queue.push(AudioUpdate::Samples(PcmBlock {
                start_tick: GuestTick::new(10),
                samples: vec![[1, 2]; 866],
            }));
            assert!(!playback.fill(960));
            assert!(playback.buffer.iter().all(|&sample| sample == 0));
            assert_eq!(queue.metrics().supplied, supplied_before);
            assert_eq!(queue.metrics().underrun_frames, 0);
            queue.push(AudioUpdate::Samples(PcmBlock {
                start_tick: GuestTick::new(20),
                samples: vec![[3, 4]; 867],
            }));
            assert!(!playback.fill(480));
            assert_eq!(queue.metrics().supplied, supplied_before);
            queue.push(AudioUpdate::Samples(PcmBlock {
                start_tick: GuestTick::new(30),
                samples: vec![[5, 6]; 866],
            }));
            for i in 0..5 {
                assert!(!playback.fill(480));
                if i == 1 {
                    assert_eq!(&playback.buffer[385 * 2..387 * 2], &[1, 2, 3, 4]);
                }
            }
            assert_eq!(&playback.buffer[..2], &[5, 6]);
            assert_eq!(queue.metrics().supplied, supplied_before + 2400);
            assert_eq!(queue.metrics().underrun_frames, 0);
            queue.push(AudioUpdate::Flush);
            assert!(playback.fill(960));
        }
    }

    fn push(queue: &AudioQueue, frames: usize) {
        queue.push(AudioUpdate::Samples(PcmBlock {
            start_tick: GuestTick::new(10),
            samples: vec![[1, 1]; frames],
        }));
    }

    fn playback(queue: &AudioQueue) -> Playback {
        Playback {
            queue: queue.clone(),
            flush: 0,
            buffer: Vec::new(),
        }
    }

    #[test]
    fn each_buffer_covers_a_guest_that_falls_behind_by_its_length() {
        for buffer in AudioBuffer::ALL {
            let queue = AudioQueue::default();
            let mut playback = playback(&queue);
            queue.push(AudioUpdate::Buffer(buffer));
            let millis = buffer.millis() as usize;
            push(&queue, millis * 48 - 1);
            playback.fill(48);
            assert_eq!(queue.metrics().supplied, 0, "{buffer:?}");
            push(&queue, 1);
            for _ in 0..millis {
                playback.fill(48);
            }
            // The guest catches up without losing any of its sound.
            push(&queue, millis * 48);
            let stats = queue.metrics();
            assert_eq!(
                (stats.underrun_frames, stats.discarded),
                (0, 0),
                "{buffer:?}"
            );
            playback.fill(millis * 48 + 1);
            assert_eq!(queue.metrics().underrun_frames, 1, "{buffer:?}");
        }
    }

    #[test]
    fn only_a_different_buffer_restarts_playback() {
        let queue = AudioQueue::default();
        let mut playback = playback(&queue);
        push(&queue, PLAYBACK_START_FRAMES);
        queue.push(AudioUpdate::Buffer(AudioBuffer::Ms40));
        assert!(!playback.fill(48));
        assert_eq!(queue.metrics().supplied, 48);
        queue.push(AudioUpdate::Buffer(AudioBuffer::Ms100));
        assert_eq!(
            queue.metrics().discarded,
            (PLAYBACK_START_FRAMES - 48) as u64
        );
        push(&queue, 4799);
        assert!(playback.fill(48));
        push(&queue, 1);
        assert_eq!(queue.metrics().supplied, 48);
        assert!(!playback.fill(48));
        assert_eq!(queue.metrics().supplied, 96);
    }

    #[test]
    fn playback_scales_samples_by_the_latest_volume() {
        let queue = AudioQueue::default();
        let mut playback = Playback {
            queue: queue.clone(),
            flush: 0,
            buffer: Vec::new(),
        };
        let samples = [[i16::MAX, i16::MIN], [5, -5], [1, -1]];
        let mut played = |percent| {
            queue.push(AudioUpdate::Volume(Volume::new(percent).unwrap()));
            queue.push(AudioUpdate::Samples(PcmBlock {
                start_tick: GuestTick::new(10),
                samples: vec![samples[0]; PLAYBACK_START_FRAMES - 2]
                    .into_iter()
                    .chain(samples[1..].iter().copied())
                    .collect(),
            }));
            playback.fill(PLAYBACK_START_FRAMES);
            playback.buffer[(PLAYBACK_START_FRAMES - 3) * 2..].to_vec()
        };
        assert_eq!(played(100), [i16::MAX, i16::MIN, 5, -5, 1, -1]);
        assert_eq!(played(80), [26214, -26214, 4, -4, 1, -1]);
        assert_eq!(played(0), [0; 6]);
    }

    #[test]
    fn bounded_fifo_counts_overrun_and_underrun_and_flushes_before_resuming() {
        let queue = AudioQueue::default();
        queue.push(AudioUpdate::Samples(PcmBlock {
            start_tick: GuestTick::new(10),
            samples: vec![[1, 2]; CAPACITY + 15],
        }));
        let mut playback = Playback {
            queue: queue.clone(),
            flush: 0,
            buffer: Vec::new(),
        };
        assert!(!playback.fill(CAPACITY + 1));
        assert_eq!(&playback.buffer[..4], &[1, 2, 1, 2]);
        assert_eq!(&playback.buffer[CAPACITY * 2..], &[0, 0]);
        let stats = queue.metrics();
        assert_eq!(stats.supplied, CAPACITY as u64);
        assert_eq!(stats.discarded, 15);
        assert_eq!(stats.underrun_frames, 1);
        assert_eq!(stats.last_block_start, Some(GuestTick::new(10)));
        queue.push(AudioUpdate::Flush);
        assert!(playback.fill(1));
        assert_eq!(playback.buffer, [0, 0]);
        assert_eq!(queue.metrics().underrun_frames, 1);
    }
}
