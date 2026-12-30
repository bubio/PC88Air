//! Times guest frames on this host, for comparing hosts and builds.

use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use pc88_app::{GUEST_HZ, Session};
use serde_json::{Value, json};

use crate::debugging::{Interrupt, screen_hash};
use crate::tools::{Args, Contents, execution_error, text};

/// Runs frames one at a time, as the desktop does, and reports how long the
/// host took. The digests cover the guest's output, so equal ones show that
/// two builds or hosts did the same work.
pub(crate) fn measure(
    args: &Args<'_>,
    session: &mut Session,
    interrupt: Interrupt<'_>,
) -> Contents {
    let frames = args.count("frames", 600, 3600)?;
    if !session.watches().is_empty() {
        return Err("Remove the watches first; they slow the run.".into());
    }
    let before = session.snapshot();
    let mut times = Vec::with_capacity(frames.get() as usize);
    session.start_audio_capture();
    let run = (0..frames.get()).try_for_each(|_| {
        let started = Instant::now();
        session.execute_frames_until(NonZeroU32::MIN, interrupt)?;
        times.push(started.elapsed());
        Ok(())
    });
    let samples = session.take_audio_capture();
    run.map_err(|error| execution_error(error, session))?;

    let state = session.observe_status().value;
    let after = state.snapshot;
    let ticks = after.guest_tick.value() - before.guest_tick.value();
    let guest = Duration::from_secs_f64(ticks as f64 / GUEST_HZ as f64) / frames.get();
    let total: Duration = times.iter().sum();
    let late = times.iter().filter(|&&time| time > guest).count();
    times.sort_unstable();
    let percentile = |percent: usize| times[(times.len() * percent / 100).min(times.len() - 1)];
    let audio = fnv1a(samples.iter().flatten().flat_map(|s| s.to_le_bytes()));
    let report = json!({
        "frames":frames,
        "speed_percent":round(guest.as_secs_f64() * f64::from(frames.get()) / total.as_secs_f64() * 100.0),
        "frame_ms":{
            "guest":millis(guest),
            "mean":millis(total / frames.get()),
            "median":millis(percentile(50)),
            "p99":millis(percentile(99)),
            "max":millis(percentile(100)),
        },
        "late_frames":late,
        "first_frame":before.frame_count,
        "last_frame":after.frame_count,
        "t_states":state.main_t_states,
        "screen_hash":screen_hash(session),
        "audio_hash":format!("{audio:016x}"),
        "host":{
            "os":std::env::consts::OS,
            "arch":std::env::consts::ARCH,
            "optimized":!cfg!(debug_assertions),
        },
    });
    Ok(vec![text(Value::to_string(&report))])
}

/// Keeps microseconds, which is what a fast host's frames need.
fn millis(time: Duration) -> f64 {
    time.as_micros() as f64 / 1000.0
}

fn round(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

pub(crate) fn fnv1a(bytes: impl Iterator<Item = u8>) -> u64 {
    bytes.fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_matches_its_published_values() {
        for (text, hash) in [
            ("", 0xcbf2_9ce4_8422_2325),
            ("a", 0xaf63_dc4c_8601_ec8c),
            ("foobar", 0x8594_4171_f739_67e8),
        ] {
            assert_eq!(fnv1a(text.bytes()), hash, "{text}");
        }
    }

    #[test]
    fn times_keep_microseconds_and_speeds_one_decimal() {
        assert_eq!(millis(Duration::from_nanos(17_954_900)), 17.954);
        assert_eq!(round(1234.56), 1234.6);
        assert_eq!(round(99.94), 99.9);
    }
}
