use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use pc88_app::{AudioUpdate, GuestTick, Volume};
use sdl3::AudioSubsystem;
use sdl3::audio::{AudioCallback, AudioFormatNum, AudioSpec, AudioStream, AudioStreamWithCallback};

const CAPACITY: usize = 4096;
// At 48 kHz, wait for three guest blocks to cover a delayed wakeup.
const PLAYBACK_START_FRAMES: usize = 1920;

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
            AudioUpdate::Flush => {
                fifo.stats.discarded += fifo.frames.len() as u64;
                fifo.frames.clear();
                fifo.flush = fifo.flush.wrapping_add(1);
                fifo.active = false;
            }
            AudioUpdate::Samples(block) => {
                fifo.stats.last_block_start = Some(block.start_tick);
                let overflow = (fifo.frames.len() + block.samples.len()).saturating_sub(CAPACITY);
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
        let start_frames = frames.clamp(PLAYBACK_START_FRAMES, CAPACITY);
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
