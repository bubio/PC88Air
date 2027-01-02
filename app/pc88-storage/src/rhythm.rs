use std::fs;
use std::num::NonZeroU32;
use std::path::Path;

use pc88_app::storage::{Diagnostic, RhythmLoad, RhythmSample};
use pc88_machine::RhythmVoice;

const FILES: [(&str, &[u8]); 6] = [
    (
        "2608_BD.WAV",
        include_bytes!("../assets/rhythm/Rhythm_BD.wav"),
    ),
    (
        "2608_SD.WAV",
        include_bytes!("../assets/rhythm/Rhythm_SD.wav"),
    ),
    (
        "2608_TOP.WAV",
        include_bytes!("../assets/rhythm/Rhythm_TOP.wav"),
    ),
    (
        "2608_HH.WAV",
        include_bytes!("../assets/rhythm/Rhythm_HH.wav"),
    ),
    (
        "2608_TOM.WAV",
        include_bytes!("../assets/rhythm/Rhythm_TOM.wav"),
    ),
    (
        "2608_RIM.WAV",
        include_bytes!("../assets/rhythm/Rhythm_RIM.wav"),
    ),
];

pub(crate) fn read(directory: &Path) -> RhythmLoad {
    let mut load = RhythmLoad::default();
    for ((name, bundled), voice) in FILES.into_iter().zip(RhythmVoice::ALL) {
        let path = directory.join(name);
        let override_data = match fs::read(&path) {
            Ok(bytes) => decode(voice, &bytes).map(Some).map_err(str::to_owned),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        };
        match override_data {
            Ok(Some(sample)) => {
                load.samples.push(sample);
                continue;
            }
            Ok(None) => {}
            Err(reason) => load.diagnostics.push(Diagnostic { path, reason }),
        }
        match decode(voice, bundled) {
            Ok(sample) => load.samples.push(sample),
            Err(reason) => load.diagnostics.push(Diagnostic {
                path: name.into(),
                reason: format!("invalid bundled sample: {reason}"),
            }),
        }
    }
    load
}
fn decode(voice: RhythmVoice, bytes: &[u8]) -> Result<RhythmSample, &'static str> {
    let header = bytes.first_chunk::<12>().ok_or("truncated RIFF header")?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
        return Err("invalid RIFF/WAVE header");
    }
    let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let end = size.checked_add(8).ok_or("invalid RIFF size")?;
    let mut chunks = bytes.get(12..end).ok_or("truncated RIFF data")?;
    let mut format = None;
    let mut data = None;
    while !chunks.is_empty() {
        let Some((header, rest)) = chunks.split_first_chunk::<8>() else {
            return Err("truncated WAV chunk header");
        };
        let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let (chunk, tail) = rest.split_at_checked(size).ok_or("truncated WAV chunk")?;
        match &header[..4] {
            b"fmt " => format = Some(chunk),
            b"data" => data = Some(chunk),
            _ => {}
        }
        chunks = tail.get((size & 1)..).ok_or("missing WAV chunk padding")?;
    }
    let format = format
        .and_then(|bytes| bytes.first_chunk::<16>())
        .ok_or("missing PCM format")?;
    let encoding = u16::from_le_bytes([format[0], format[1]]);
    let channels = u16::from_le_bytes([format[2], format[3]]);
    let bits = u16::from_le_bytes([format[14], format[15]]);
    let rate = NonZeroU32::new(u32::from_le_bytes([
        format[4], format[5], format[6], format[7],
    ]))
    .ok_or("zero WAV sample rate")?;
    if encoding != 1 || !matches!(channels, 1 | 2) || !matches!(bits, 8 | 16) {
        return Err("expected 8-bit or 16-bit mono or stereo PCM");
    }
    let sample_bytes = usize::from(bits / 8);
    let frame_bytes = usize::from(channels) * sample_bytes;
    let data = data
        .filter(|data| !data.is_empty())
        .ok_or("missing PCM samples")?;
    if !data.len().is_multiple_of(frame_bytes) {
        return Err("incomplete PCM frame");
    }
    let sample = |bytes: &[u8]| {
        if bits == 8 {
            (i16::from(bytes[0]) - 128) << 8
        } else {
            i16::from_le_bytes([bytes[0], bytes[1]])
        }
    };
    let samples = data
        .chunks_exact(frame_bytes)
        .map(|frame| {
            let left = sample(frame);
            let right = if channels == 2 {
                sample(&frame[sample_bytes..])
            } else {
                left
            };
            [left, right]
        })
        .collect();
    Ok(RhythmSample {
        voice,
        rate,
        samples,
    })
}
