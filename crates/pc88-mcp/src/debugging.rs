//! Tools for looking inside a run: memory, write watches, waiting on the
//! screen, the guest's sound and scripted input.

use std::fs;
use std::num::NonZeroU32;
use std::path::Path;

use base64::Engine;
use pc88_app::storage::MediaStorage;
use pc88_app::{
    Cpu, Frame, Key, KeyAction, MemoryLocation, MemoryRegion, PCM_RATE_HZ, Session, SessionError,
    StoppedAt, WatchEntry, WatchSpace, WriteWatch,
};
use pc88_app::{Drive, MAX_STATE_BYTES};
use serde_json::{Map, Value, json};

use crate::catalog::Tool;
use crate::speed::{self, fnv1a};
use crate::tools::{
    Args, Contents, Reply, boot, disk_name, execution_error, file_name, reason, screen, text,
};

pub(crate) type Interrupt<'a> = Option<&'a dyn Fn() -> bool>;

/// Runs the tools of this module; `None` for the others.
pub(crate) fn call(
    tool: Tool,
    args: &Args<'_>,
    session: &mut Session,
    storage: &impl MediaStorage,
    interrupt: Interrupt<'_>,
) -> Option<Result<Reply, String>> {
    let content = match tool {
        Tool::ReadMemory => read_memory(args, session),
        Tool::WatchAdd => watch_add(args, session),
        Tool::WatchList => Ok(vec![text(watch_list(session.watches()))]),
        Tool::WatchRemove => watch_remove(args, session),
        Tool::WaitFor => return Some(wait_for(args, session, interrupt)),
        Tool::CaptureAudio => capture_audio(args, session, interrupt),
        Tool::RunSequence => run_sequence(args, session, interrupt),
        Tool::MeasureSpeed => speed::measure(args, session, interrupt),
        Tool::SaveState => save_state(args, session),
        Tool::LoadState => load_state(args, session, storage),
        _ => return None,
    };
    Some(content.map(|content| Reply {
        content,
        is_error: false,
    }))
}

/// Turns a watch stop into the frames or instructions it completed and the
/// line that says so; any other error stays an error.
pub(crate) fn watch_stop(error: SessionError, session: &Session) -> Result<(u32, String), String> {
    match error {
        SessionError::Watch { completed, at, .. } => Ok((completed, describe_stop(at, session))),
        other => Err(execution_error(other, session)),
    }
}

fn describe_stop(at: StoppedAt, session: &Session) -> String {
    let what = session
        .watches()
        .iter()
        .find(|entry| entry.id == at.id)
        .map_or_else(|| at.id.to_string(), describe_watch);
    let hit = at.hit;
    let place = match hit.location {
        MemoryLocation::Region(MemoryRegion::Ram, offset) if offset == usize::from(hit.address) => {
            String::new()
        }
        location => format!(" ({location})"),
    };
    let alu = if hit.via_alu { " through the ALU" } else { "" };
    format!(
        "Stopped by watch {what}: {:04X}{place}, PC={:04X} wrote {:02X}{alu} ({:02X} -> {:02X}) at frame {}, T={}. Main PC={:04X}.",
        hit.address,
        hit.pc,
        hit.value,
        hit.before,
        hit.after,
        hit.frame,
        hit.tick,
        session.machine().main_cpu().registers.pc,
    )
}

// MARK: - Memory

fn address(args: &Args<'_>, name: &str) -> Result<usize, String> {
    let value = args
        .0
        .get(name)
        .ok_or_else(|| format!("{name} is required."))?;
    let number = match value {
        Value::Number(number) => number.as_u64(),
        Value::String(raw) => {
            let t = raw.trim().to_ascii_lowercase();
            if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix('$')) {
                u64::from_str_radix(hex, 16).ok()
            } else if let Some(hex) = t.strip_suffix('h') {
                u64::from_str_radix(hex, 16).ok()
            } else {
                t.parse().ok()
            }
        }
        _ => None,
    };
    number
        .filter(|n| *n <= 0xffff)
        .map(|n| n as usize)
        .ok_or_else(|| format!("{name} must be 0-65535, or hex such as 0xC000, C000H or $C000."))
}

fn space(args: &Args<'_>) -> Result<Option<MemoryRegion>, String> {
    match args.string("space")?.unwrap_or("cpu") {
        "cpu" => Ok(None),
        name => MemoryRegion::from_name(name)
            .map(Some)
            .ok_or_else(|| format!("Unknown space {name}.")),
    }
}

fn cpu(args: &Args<'_>) -> Result<Cpu, String> {
    match args.string("cpu")?.unwrap_or("main") {
        "main" => Ok(Cpu::Main),
        "sub" => Ok(Cpu::Sub),
        _ => Err("cpu must be main or sub.".into()),
    }
}

fn read_memory(args: &Args<'_>, session: &Session) -> Contents {
    let start = address(args, "address")?;
    let length = args.integer("length", 1, 4096, Some(256))? as usize;
    let cpu = cpu(args)?;
    let region = space(args)?;
    let bytes: Vec<u8> = match region {
        None => (0..length)
            .map(|i| session.peek_memory(cpu, None, (start + i) & 0xffff))
            .collect::<Option<_>>()
            .ok_or("This machine has no sub CPU.")?,
        Some(region) => {
            if start >= region.size() {
                return Err(format!(
                    "{} offsets run 0-{:X}.",
                    region.name(),
                    region.size() - 1
                ));
            }
            (start..region.size().min(start + length))
                .filter_map(|offset| session.peek_memory(cpu, Some(region), offset))
                .collect()
        }
    };
    Ok(vec![text(hex_dump(&bytes, start))])
}

fn hex_dump(bytes: &[u8], start: usize) -> String {
    bytes
        .chunks(16)
        .enumerate()
        .map(|(row, chunk)| {
            let hex = chunk
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            let ascii: String = chunk
                .iter()
                .map(|&byte| {
                    if (0x20..=0x7e).contains(&byte) {
                        char::from(byte)
                    } else {
                        '.'
                    }
                })
                .collect();
            let at = (start + row * 16) & 0xffff;
            format!("{at:04X}  {hex:<47}  {ascii}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// MARK: - Watches

fn describe_watch(entry: &WatchEntry) -> String {
    let watch = entry.watch;
    let space = match watch.space {
        WatchSpace::Cpu => "cpu",
        WatchSpace::Region(region) => region.name(),
    };
    let end = watch.start + watch.length - 1;
    if watch.length == 1 {
        format!("{} ({space} {:04X})", entry.id, watch.start)
    } else {
        format!("{} ({space} {:04X}-{end:04X})", entry.id, watch.start)
    }
}

fn watch_add(args: &Args<'_>, session: &mut Session) -> Contents {
    let start = address(args, "address")?;
    let length = args.integer("length", 1, 65_536, Some(1))? as usize;
    let space = space(args)?.map_or(WatchSpace::Cpu, WatchSpace::Region);
    let entry = session
        .add_watch(WriteWatch {
            space,
            start,
            length,
        })
        .map_err(|error| capitalized(&error.to_string()))?;
    Ok(vec![text(format!(
        "Added watch {}.",
        describe_watch(&entry)
    ))])
}

fn watch_list(watches: &[WatchEntry]) -> String {
    if watches.is_empty() {
        return "No watches.".into();
    }
    watches
        .iter()
        .map(describe_watch)
        .collect::<Vec<_>>()
        .join("\n")
}

fn watch_remove(args: &Args<'_>, session: &mut Session) -> Contents {
    if args.boolean("all")?.unwrap_or(false) {
        session.clear_watches();
    } else {
        let id = args.string("id")?.ok_or("Give id or all.")?;
        let removed = id
            .trim()
            .parse()
            .is_ok_and(|number| session.remove_watch(number));
        if !removed {
            return Err(format!("No watch {id}."));
        }
    }
    Ok(vec![text(format!(
        "{} watch(es) left.",
        session.watches().len()
    ))])
}

fn capitalized(message: &str) -> String {
    let mut chars = message.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect::<String>() + "."
    })
}

// MARK: - Screen

#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Rect {
    const SCREEN: Self = Self {
        x: 0,
        y: 0,
        width: 640,
        height: 400,
    };

    fn parse(value: Option<&Value>) -> Result<Option<Self>, String> {
        let Some(value) = value else {
            return Ok(None);
        };
        let object = value.as_object().ok_or("region must be an object.")?;
        if let Some(name) = object
            .keys()
            .find(|name| !["x", "y", "width", "height"].contains(&name.as_str()))
        {
            return Err(format!("Unknown region field {name}."));
        }
        let field = |name: &str| {
            object
                .get(name)
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .ok_or_else(|| format!("region.{name} must be a non-negative integer."))
        };
        let rect = Self {
            x: field("x")?,
            y: field("y")?,
            width: field("width")?,
            height: field("height")?,
        };
        if rect.width == 0
            || rect.height == 0
            || rect.x >= 640
            || rect.y >= 400
            || rect.width > 640 - rect.x
            || rect.height > 400 - rect.y
        {
            return Err("region must lie within the 640x400 screen.".into());
        }
        Ok(Some(rect))
    }

    /// The region's pixels, row by row.
    fn pixels(self, frame: &Frame) -> Vec<u32> {
        (self.y..self.y + self.height)
            .flat_map(|row| {
                let start = row * frame.width + self.x;
                frame.pixels[start..start + self.width].iter().copied()
            })
            .collect()
    }

    /// FNV-1a over the region's RGB bytes, independent of host and build.
    fn hash(self, frame: &Frame) -> String {
        let bytes = self.pixels(frame).into_iter().flat_map(|pixel| {
            let [_, red, green, blue] = pixel.to_be_bytes();
            [red, green, blue]
        });
        format!("{:016x}", fnv1a(bytes))
    }
}

fn current_frame(session: &Session) -> Frame {
    session.observe_screen().value
}

/// The whole screen's hash, as `wait_for` reports it.
pub(crate) fn screen_hash(session: &Session) -> String {
    Rect::SCREEN.hash(&current_frame(session))
}

enum Condition<'a> {
    Text(&'a str),
    Stable(u32),
    Changed,
    Hash(String),
}

fn wait_for(
    args: &Args<'_>,
    session: &mut Session,
    interrupt: Interrupt<'_>,
) -> Result<Reply, String> {
    let text_condition = args.string("text")?;
    let stable = args
        .0
        .get("stable_frames")
        .map(|_| args.integer("stable_frames", 2, 3600, None))
        .transpose()?;
    let changed = args.boolean("changed")?.unwrap_or(false);
    let hash = args.string("hash")?;
    let given = usize::from(text_condition.is_some())
        + usize::from(stable.is_some())
        + usize::from(changed)
        + usize::from(hash.is_some());
    if given != 1 {
        return Err("Give exactly one of text, stable_frames, changed or hash.".into());
    }
    let condition = match (text_condition, stable, hash) {
        (Some(""), ..) => return Err("text must not be empty.".into()),
        (Some(text), ..) => Condition::Text(text),
        (_, Some(frames), _) => Condition::Stable(frames),
        (.., Some(hash)) => Condition::Hash(hash.trim().to_ascii_lowercase()),
        _ => Condition::Changed,
    };
    let region = Rect::parse(args.0.get("region"))?;
    if region.is_some() && matches!(condition, Condition::Text(_)) {
        return Err("region applies to screen conditions, not text.".into());
    }
    let rect = region.unwrap_or(Rect::SCREEN);
    let limit = args.integer("max_frames", 1, 36_000, Some(600))?;
    let one = NonZeroU32::MIN;

    let initial = rect.pixels(&current_frame(session));
    let mut previous = initial.clone();
    let mut same_since = 0;
    let mut check = |session: &Session, frame: u32| -> bool {
        match &condition {
            Condition::Text(text) => session.observe_text().value.contains(text),
            Condition::Hash(hash) => rect.hash(&current_frame(session)) == *hash,
            Condition::Changed => rect.pixels(&current_frame(session)) != initial,
            Condition::Stable(stable) => {
                let pixels = rect.pixels(&current_frame(session));
                if pixels == previous {
                    return frame - same_since >= *stable;
                }
                previous = pixels;
                same_since = frame;
                false
            }
        }
    };

    let mut frames = 0;
    let mut matched = check(session, 0);
    let mut stop = None;
    while !matched && frames < limit {
        match session.execute_frames_until(one, interrupt) {
            Ok(_) => frames += 1,
            Err(error) => {
                stop = Some(watch_stop(error, session)?.1);
                break;
            }
        }
        matched = check(session, frames);
    }

    let what = match &condition {
        Condition::Text(text) => format!("\"{text}\""),
        Condition::Stable(_) => "the screen to settle".into(),
        Condition::Changed => "the screen to change".into(),
        Condition::Hash(hash) => format!("hash {hash}"),
    };
    let line = if let Some(stop) = &stop {
        format!("Waited {frames} frame(s) for {what}. {stop}")
    } else if matched {
        match condition {
            Condition::Text(_) => format!("Found {what} after {frames} frame(s)."),
            Condition::Stable(stable) => format!(
                "The screen settled; it has not changed for {stable} frame(s) ({frames} run)."
            ),
            Condition::Changed => format!("The screen changed after {frames} frame(s)."),
            Condition::Hash(_) => format!("Matched {what} after {frames} frame(s)."),
        }
    } else {
        format!("Gave up after {frames} frame(s) waiting for {what}.")
    };
    let frame = current_frame(session);
    let mut lines = vec![line];
    if !matches!(condition, Condition::Text(_)) || region.is_some() {
        lines.push(format!(
            "Region {},{} {}x{} hash {} at frame {}.",
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            rect.hash(&frame),
            session.snapshot().frame_count
        ));
    }
    let mut content = vec![text(lines.join("\n"))];
    if args.boolean("screenshot")?.unwrap_or(false) {
        content.extend(screen(&frame, None)?);
    }
    // As in Bubilator88Core, giving up is a tool error that keeps its content.
    Ok(Reply {
        content,
        is_error: !matched && stop.is_none(),
    })
}

// MARK: - Sound

struct Loudness {
    sum_squares: f64,
    count: usize,
    peak: [i16; 2],
}

impl Loudness {
    fn of(samples: &[[i16; 2]]) -> Self {
        let mut loudness = Self {
            sum_squares: 0.0,
            count: 0,
            peak: [0; 2],
        };
        for pair in samples {
            for (channel, &sample) in pair.iter().enumerate() {
                let level = f64::from(sample) / 32768.0;
                loudness.sum_squares += level * level;
                loudness.peak[channel] = loudness.peak[channel].max(sample.saturating_abs());
            }
            loudness.count += 2;
        }
        loudness
    }

    fn rms(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            (self.sum_squares / self.count as f64).sqrt()
        }
    }

    fn peak(&self) -> f64 {
        f64::from(self.peak[0].max(self.peak[1])) / 32768.0
    }

    fn dbfs(level: f64) -> String {
        if level < 1e-5 {
            "silent".into()
        } else {
            format!("{:.1} dBFS", 20.0 * level.log10())
        }
    }
}

/// The capture's report, as Bubilator88Core words it, with the frames,
/// samples and channel peaks PC88Air adds.
fn audio_report(samples: &[[i16; 2]], first_frame: u64, last_frame: u64) -> Vec<String> {
    let rate = PCM_RATE_HZ as usize;
    let total = Loudness::of(samples);
    let mut lines = vec![format!(
        "Overall: peak {}, RMS {}.",
        Loudness::dbfs(total.peak()),
        Loudness::dbfs(total.rms())
    )];
    if samples.len() > rate {
        let seconds = samples
            .chunks(rate)
            .map(|second| Loudness::dbfs(Loudness::of(second).rms()))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("Per second (RMS): {seconds}."));
    }
    lines.push(format!(
        "Frames {first_frame}-{last_frame}, {} stereo samples at {rate} Hz. Peak left {} ({}), right {} ({}).",
        samples.len(),
        Loudness::dbfs(f64::from(total.peak[0]) / 32768.0),
        total.peak[0],
        Loudness::dbfs(f64::from(total.peak[1]) / 32768.0),
        total.peak[1],
    ));
    lines
}

fn wav(samples: &[[i16; 2]]) -> Vec<u8> {
    let data = samples.len() * 4;
    let rate = PCM_RATE_HZ as u32;
    let mut out = Vec::with_capacity(44 + data);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data as u32).to_le_bytes());
    for pair in samples {
        for sample in pair {
            out.extend_from_slice(&sample.to_le_bytes());
        }
    }
    out
}

fn absolute_path<'a>(args: &Args<'a>, name: &str) -> Result<Option<&'a Path>, String> {
    let path = args.string(name)?.map(Path::new);
    if path.is_some_and(|path| !path.is_absolute()) {
        return Err(format!("{name} must be an absolute path."));
    }
    Ok(path)
}

fn save_wav(path: &Path, samples: &[[i16; 2]]) -> Result<String, String> {
    fs::write(path, wav(samples)).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(format!("Saved {}.", path.display()))
}

fn capture_audio(args: &Args<'_>, session: &mut Session, interrupt: Interrupt<'_>) -> Contents {
    let count = args.count("frames", 120, 3600)?;
    let path = absolute_path(args, "path")?;
    let inline = args.boolean("audio")?.unwrap_or(false);
    let first = session.snapshot().frame_count;
    session.start_audio_capture();
    let run = session.execute_frames_until(count, interrupt);
    let samples = session.take_audio_capture();
    let (frames, stop) = match run {
        Ok(ran) => (ran.value, None),
        Err(error) => {
            let (frames, line) = watch_stop(error, session)?;
            (frames, Some(line))
        }
    };
    let last = session.snapshot().frame_count;
    let seconds = samples.len() as f64 / PCM_RATE_HZ as f64;
    let mut lines = vec![format!(
        "Captured {frames} frame(s), {seconds:.2} s.{}",
        stop.map(|line| format!(" {line}")).unwrap_or_default()
    )];
    lines.extend(audio_report(&samples, first, last));
    if let Some(path) = path {
        lines.push(save_wav(path, &samples)?);
    }
    let mut content = vec![text(lines.join("\n"))];
    if inline {
        content.push(json!({
            "type":"audio", "mimeType":"audio/wav",
            "data":base64::engine::general_purpose::STANDARD.encode(wav(&samples)),
        }));
    }
    Ok(content)
}

// MARK: - Sequences

const MAX_SEQUENCE_SCREENSHOTS: usize = 64;
/// About 11 minutes, or 125 MB of PCM.
const MAX_SEQUENCE_AUDIO_FRAMES: u64 = 36_000;

enum SequenceStep<'a> {
    Run(NonZeroU32),
    Key(KeyAction),
    Screenshot(Option<&'a str>),
}

fn parse_step(index: usize, value: &Value) -> Result<SequenceStep<'_>, String> {
    let fields = value
        .as_object()
        .ok_or_else(|| format!("steps[{index}] must be an object."))?;
    let allowed: &[&str] = if fields.contains_key("run") {
        &["run"]
    } else if fields.contains_key("screenshot") {
        &["screenshot", "label"]
    } else {
        &["key", "action", "frames"]
    };
    if let Some(name) = fields.keys().find(|name| !allowed.contains(&name.as_str())) {
        return Err(format!("steps[{index}]: unexpected {name}."));
    }
    let step = Args(fields);
    let fail = |message: String| format!("steps[{index}]: {message}");
    if fields.contains_key("run") {
        return step
            .count("run", 1, 36_000)
            .map(SequenceStep::Run)
            .map_err(fail);
    }
    if fields.contains_key("screenshot") {
        if step.boolean("screenshot").map_err(fail)? != Some(true) {
            return Err(fail("screenshot must be true.".into()));
        }
        return Ok(SequenceStep::Screenshot(
            step.string("label").map_err(fail)?,
        ));
    }
    let action = step.string("action").map_err(fail)?.unwrap_or("tap");
    if action == "release_all" {
        return Ok(SequenceStep::Key(KeyAction::ReleaseAll));
    }
    let name = step.required_string("key").map_err(fail)?;
    let key = Key::from_name(name).ok_or_else(|| fail(format!("Unknown key {name}.")))?;
    let input = match action {
        "tap" => KeyAction::Tap {
            key,
            frames: step.count("frames", 3, 600).map_err(fail)?,
        },
        "down" => KeyAction::Down(key),
        "up" => KeyAction::Up(key),
        _ => return Err(fail(format!("Unknown action {action}."))),
    };
    Ok(SequenceStep::Key(input))
}

fn run_sequence(args: &Args<'_>, session: &mut Session, interrupt: Interrupt<'_>) -> Contents {
    let raw = args
        .0
        .get("steps")
        .and_then(Value::as_array)
        .ok_or("steps must be an array.")?;
    if raw.is_empty() || raw.len() > 1000 {
        return Err("steps must hold 1-1000 steps.".into());
    }
    // Check every step before running any.
    let steps = raw
        .iter()
        .enumerate()
        .map(|(index, step)| parse_step(index, step))
        .collect::<Result<Vec<_>, _>>()?;
    let shots = steps
        .iter()
        .filter(|step| matches!(step, SequenceStep::Screenshot(_)))
        .count();
    if shots > MAX_SEQUENCE_SCREENSHOTS {
        return Err(format!(
            "At most {MAX_SEQUENCE_SCREENSHOTS} screenshots per sequence."
        ));
    }
    let audio_path = absolute_path(args, "audio_path")?;
    let frames: u64 = steps
        .iter()
        .map(|step| match step {
            SequenceStep::Run(frames) => u64::from(frames.get()),
            SequenceStep::Key(KeyAction::Tap { frames, .. }) => 2 * u64::from(frames.get()),
            _ => 0,
        })
        .sum();
    // The recording stays in memory until the sequence ends.
    if audio_path.is_some() && frames > MAX_SEQUENCE_AUDIO_FRAMES {
        return Err(format!(
            "A recorded sequence runs at most {MAX_SEQUENCE_AUDIO_FRAMES} frames; this one runs {frames}."
        ));
    }

    let first = session.snapshot().frame_count;
    if audio_path.is_some() {
        session.start_audio_capture();
    }
    let result = play(&steps, session, interrupt);
    let samples = session.take_audio_capture();
    let (images, mut summary, stop) = result?;
    let last = session.snapshot().frame_count;
    summary.insert("start_frame".into(), json!(first));
    summary.insert("end_frame".into(), json!(last));
    summary.insert("frames_run".into(), json!(last - first));
    if let Some(stop) = stop {
        summary.insert("stopped".into(), json!(stop));
    }
    if let Some(path) = audio_path {
        let mut lines = audio_report(&samples, first, last);
        lines.push(save_wav(path, &samples)?);
        summary.insert("audio".into(), json!(lines));
    }
    let mut content = vec![text(Value::Object(summary).to_string())];
    content.extend(images);
    Ok(content)
}

type Played = (Vec<Value>, Map<String, Value>, Option<String>);

fn play(
    steps: &[SequenceStep<'_>],
    session: &mut Session,
    interrupt: Interrupt<'_>,
) -> Result<Played, String> {
    let mut images = Vec::new();
    let mut screenshots = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let ran = match *step {
            SequenceStep::Run(frames) => session.execute_frames_until(frames, interrupt).map(drop),
            SequenceStep::Key(action) => session.execute_key_until(action, interrupt).map(drop),
            SequenceStep::Screenshot(label) => {
                let frame = current_frame(session);
                images.extend(screen(&frame, None)?);
                screenshots.push(json!({
                    "step":index, "label":label, "frame":session.snapshot().frame_count,
                }));
                Ok(())
            }
        };
        if let Err(error) = ran {
            let (_, line) = watch_stop(error, session)?;
            let mut summary = Map::new();
            summary.insert("steps_run".into(), json!(index));
            summary.insert("screenshots".into(), json!(screenshots));
            return Ok((images, summary, Some(format!("steps[{index}]: {line}"))));
        }
    }
    let mut summary = Map::new();
    summary.insert("steps_run".into(), json!(steps.len()));
    summary.insert("screenshots".into(), json!(screenshots));
    Ok((images, summary, None))
}

// MARK: - States

/// Exactly one of path and name.
enum StateTarget<'a> {
    File(&'a Path),
    Named(&'a str),
}

fn state_target<'a>(args: &Args<'a>) -> Result<StateTarget<'a>, String> {
    match (absolute_path(args, "path")?, args.string("name")?) {
        (Some(path), None) => Ok(StateTarget::File(path)),
        (None, Some(name)) if !name.trim().is_empty() => Ok(StateTarget::Named(name)),
        (None, Some(_)) => Err("name must not be empty.".into()),
        _ => Err("Give either path or name.".into()),
    }
}

/// What a state holds, so a caller can tell which build and scene it is.
fn describe_state(session: &Session) -> String {
    let snapshot = session.snapshot();
    let active = boot(snapshot.active_boot.into());
    let drives = Drive::ALL
        .map(
            |drive| match &snapshot.mounted_media[usize::from(drive.unit())] {
                Some(medium) => format!(
                    "drive {}: {} ({} image {})",
                    drive.number(),
                    disk_name(&medium.name),
                    medium.path.as_deref().map_or_else(|| "?".into(), file_name),
                    medium.image_index,
                ),
                None => format!("drive {}: empty", drive.number()),
            },
        )
        .join(", ");
    format!(
        "Frame {}, {} {}; {drives}.",
        snapshot.frame_count,
        active["mode"].as_str().unwrap_or_default(),
        active["clock"].as_str().unwrap_or_default(),
    )
}

fn save_state(args: &Args<'_>, session: &mut Session) -> Contents {
    let line = match state_target(args)? {
        StateTarget::File(path) => {
            let data = session.save_state().map_err(reason)?;
            fs::write(path, data).map_err(|error| format!("{}: {error}", path.display()))?;
            format!("Saved {}.", path.display())
        }
        StateTarget::Named(name) => {
            session.save_checkpoint(name).map_err(reason)?;
            format!("Saved checkpoint {name}.")
        }
    };
    Ok(vec![text(format!("{line}\n{}", describe_state(session)))])
}

fn load_state(args: &Args<'_>, session: &mut Session, storage: &impl MediaStorage) -> Contents {
    let (data, line) = match state_target(args)? {
        StateTarget::File(path) => {
            let data = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
            if data.len() > MAX_STATE_BYTES {
                return Err(format!("{}: the file is too large.", path.display()));
            }
            (data, format!("Loaded {}.", path.display()))
        }
        StateTarget::Named(name) => (
            session
                .checkpoint(name)
                .ok_or_else(|| format!("No checkpoint {name}."))?
                .to_vec(),
            format!("Loaded checkpoint {name}."),
        ),
    };
    session.restore_headless(&data, storage).map_err(reason)?;
    Ok(vec![text(format!("{line}\n{}", describe_state(session)))])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_dump_matches_the_reference_layout() {
        let bytes: Vec<u8> = (0x40..0x52).collect();
        assert_eq!(
            hex_dump(&bytes, 0xfff8),
            "FFF8  40 41 42 43 44 45 46 47 48 49 4A 4B 4C 4D 4E 4F  @ABCDEFGHIJKLMNO\n0008  50 51                                            PQ"
        );
    }

    #[test]
    fn wav_header_describes_48khz_stereo_pcm() {
        let file = wav(&[[1, -1], [2, -2]]);
        let long = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
        let short = |at: usize| u16::from_le_bytes(file[at..at + 2].try_into().unwrap());
        assert_eq!((&file[..4], long(4)), (b"RIFF".as_slice(), 36 + 8));
        assert_eq!((&file[8..16], long(16)), (b"WAVEfmt ".as_slice(), 16));
        assert_eq!((short(20), short(22)), (1, 2));
        assert_eq!((long(24), long(28)), (48_000, 192_000));
        assert_eq!((short(32), short(34)), (4, 16));
        assert_eq!((&file[36..40], long(40)), (b"data".as_slice(), 8));
        assert_eq!(&file[44..], &[1, 0, 0xff, 0xff, 2, 0, 0xfe, 0xff]);
    }

    fn frame() -> Frame {
        Frame {
            pixels: (0..640 * 400).collect(),
            ..Session::new(
                Default::default(),
                pc88_app::SessionMode::Headless,
                Default::default(),
                Default::default(),
            )
            .observe_screen()
            .value
        }
    }

    #[test]
    fn a_region_reads_its_own_pixels_row_by_row() {
        let rect = Rect {
            x: 638,
            y: 398,
            width: 2,
            height: 2,
        };
        assert_eq!(rect.pixels(&frame()), [255_358, 255_359, 255_998, 255_999]);
    }

    #[test]
    fn a_region_hash_covers_the_rgb_bytes_only() {
        let mut frame = frame();
        frame.pixels[0] = 0xff61_6263;
        let pixel = Rect {
            width: 1,
            height: 1,
            ..Rect::SCREEN
        };
        assert_eq!(
            pixel.hash(&frame),
            format!("{:016x}", fnv1a(b"abc".iter().copied()))
        );
    }

    #[test]
    fn a_region_must_lie_within_the_screen() {
        let parse = |x: u64, y: u64, width: u64, height: u64| {
            Rect::parse(Some(&json!({"x":x,"y":y,"width":width,"height":height})))
                .map(|rect| rect.is_some())
        };
        for (x, y, width, height) in [(0, 0, 640, 400), (639, 399, 1, 1), (600, 390, 40, 10)] {
            assert_eq!(parse(x, y, width, height), Ok(true), "{x},{y}");
        }
        for (x, y, width, height) in [
            (0, 0, 0, 1),
            (0, 0, 1, 0),
            (640, 0, 1, 1),
            (0, 400, 1, 1),
            (600, 0, 41, 1),
            (0, 390, 1, 11),
        ] {
            assert!(parse(x, y, width, height).is_err(), "{x},{y}");
        }
        assert!(matches!(Rect::parse(None), Ok(None)));
        assert_eq!(
            Rect::parse(Some(&json!({"left":1}))).err().unwrap(),
            "Unknown region field left."
        );
        assert_eq!(
            Rect::parse(Some(&json!({"x":-1}))).err().unwrap(),
            "region.x must be a non-negative integer."
        );
    }

    #[test]
    fn the_audio_report_gives_levels_overall_per_second_and_per_channel() {
        // Half scale on the left alone: the RMS over both channels is 3 dB below.
        let mut samples = vec![[-16384, 0]; 48_000];
        let one_second = audio_report(&samples, 3, 58);
        assert_eq!(
            one_second,
            [
                "Overall: peak -6.0 dBFS, RMS -9.0 dBFS.",
                "Frames 3-58, 48000 stereo samples at 48000 Hz. Peak left -6.0 dBFS (16384), right silent (0).",
            ]
        );
        samples.push([0, 8192]);
        let longer = audio_report(&samples, 3, 59);
        assert_eq!(longer[1], "Per second (RMS): -9.0 dBFS, -15.1 dBFS.");
        assert!(longer[2].ends_with("right -12.0 dBFS (8192)."));
        assert_eq!(
            audio_report(&[], 0, 0)[0],
            "Overall: peak silent, RMS silent."
        );
        assert_eq!(
            audio_report(&[[0, i16::MIN]], 0, 1)[0],
            "Overall: peak -0.0 dBFS, RMS -3.0 dBFS."
        );
    }

    #[test]
    fn levels_from_minus_100_dbfs_are_given_a_number() {
        assert_eq!(Loudness::dbfs(1e-5), "-100.0 dBFS");
        assert_eq!(Loudness::dbfs(0.9e-5), "silent");
        assert_eq!(Loudness::dbfs(1.0), "0.0 dBFS");
    }
}
