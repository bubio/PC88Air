use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use base64::Engine;
use pc88_app::storage::{MediaStorage, RomStorage};
use pc88_app::{
    BasicMode, BootConfig, BootPatch, BootSource, Cpu, CpuClock, Drive, ExecutionUnit, Frame,
    GUEST_HZ, InitialDisk, Key, KeyAction, MountStatus, Reset, Session, SessionError, SessionMode,
    SessionSnapshot, StatusObservation, Volume,
};
use serde_json::{Map, Value, json};

use crate::catalog::Tool;
use crate::debugging::{self, watch_stop};

pub(crate) type Contents = Result<Vec<Value>, String>;

pub(crate) fn call(
    tool: Tool,
    arguments: &Map<String, Value>,
    session: &mut Session,
    storage: &(impl MediaStorage + RomStorage),
    rom_directories: &[PathBuf],
    interrupt: Option<&dyn Fn() -> bool>,
) -> Value {
    let (_, properties, _) = tool.definition();
    let result = if let Some(name) = arguments
        .keys()
        .find(|name| properties.get(*name).is_none())
    {
        Err(format!("Unknown argument {name}."))
    } else if let Some(reply) = debugging::call(tool, &Args(arguments), session, storage, interrupt)
    {
        reply
    } else {
        execute(
            tool,
            Args(arguments),
            session,
            storage,
            rom_directories,
            interrupt,
        )
        .map(|content| Reply {
            content,
            is_error: false,
        })
    };
    match result {
        Ok(reply) => json!({"content":reply.content, "isError":reply.is_error}),
        Err(reason) => json!({"content":[text(reason)], "isError":true}),
    }
}

/// A tool's content; `is_error` marks a failure that still reports what it saw.
pub(crate) struct Reply {
    pub(crate) content: Vec<Value>,
    pub(crate) is_error: bool,
}

pub(crate) fn text(text: impl Into<String>) -> Value {
    json!({"type":"text", "text":text.into()})
}

fn execute(
    tool: Tool,
    args: Args<'_>,
    session: &mut Session,
    storage: &(impl MediaStorage + RomStorage),
    rom_directories: &[PathBuf],
    interrupt: Option<&dyn Fn() -> bool>,
) -> Contents {
    let message = match tool {
        Tool::ReadMemory
        | Tool::WaitFor
        | Tool::CaptureAudio
        | Tool::WatchAdd
        | Tool::WatchList
        | Tool::WatchRemove
        | Tool::RunSequence
        | Tool::MeasureSpeed
        | Tool::SaveState
        | Tool::LoadState => unreachable!("debugging::call runs {}", tool.name()),
        Tool::Status => status(session.observe_status().value, session.watches().len()).to_string(),
        Tool::ReadText => session.observe_text().value,
        Tool::Reset => {
            let warm = args.boolean("warm")?.unwrap_or(false);
            let mode = args.string("mode")?;
            let clock = args.string("clock")?;
            let ext_ram = args.string("ext_ram")?;
            let reset = if warm {
                if mode.is_some() || clock.is_some() || ext_ram.is_some() {
                    return Err("mode, clock and ext_ram apply to a cold reset only.".into());
                }
                Reset::Warm
            } else {
                Reset::Cold(
                    BootPatch::parse(mode, clock)
                        .and_then(|patch| patch.with_ext_ram(ext_ram))
                        .map_err(reason)?,
                )
            };
            session
                .reset(reset, storage, rom_directories)
                .map_err(reason)?;
            if warm { "Warm reset." } else { "Cold reset." }.into()
        }
        Tool::Step => {
            let cpu = match args.string("cpu")?.unwrap_or("main") {
                "main" => Cpu::Main,
                "sub" => Cpu::Sub,
                _ => return Err("cpu must be main or sub.".into()),
            };
            let (step, stop) =
                match session.execute_steps_until(cpu, args.count("count", 1, 100_000)?, interrupt)
                {
                    Ok(step) => (step.value, String::new()),
                    Err(error) => {
                        let (executed, line) = watch_stop(error, session)?;
                        let step = session
                            .observe_step(cpu)
                            .map_err(|error| execution_error(error, session))?;
                        (
                            pc88_app::StepResult { executed, ..step },
                            format!(" {line}"),
                        )
                    }
                };
            let r = step.registers;
            let next = step.next;
            let bytes = next
                .bytes
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "Executed {} instruction(s).{stop}\nPC={:04X} SP={:04X} AF={:04X} BC={:04X} DE={:04X} HL={:04X} IX={:04X} IY={:04X}\nAF'={:04X} BC'={:04X} DE'={:04X} HL'={:04X} I={:02X} R={:02X}\nNext: {:04X}: {bytes}  {}",
                step.executed,
                r.pc,
                r.sp,
                r.af,
                r.bc,
                r.de,
                r.hl,
                r.ix,
                r.iy,
                r.af_alt,
                r.bc_alt,
                r.de_alt,
                r.hl_alt,
                r.i,
                r.r,
                next.address,
                next.mnemonic,
            )
        }
        Tool::RunFrames => {
            let count = args.count("frames", 60, 36_000)?;
            let screenshot = args.boolean("screenshot")?.unwrap_or(false);
            let line = match session.execute_frames_until(count, interrupt) {
                Ok(ran) => format!("Ran {} frame(s).", ran.value),
                Err(error) => {
                    let (ran, stop) = watch_stop(error, session)?;
                    format!("Ran {ran} frame(s). {stop}")
                }
            };
            let mut output = vec![text(line)];
            if screenshot {
                output.push(screen(&session.observe_screen().value, None)?.remove(0));
            }
            return Ok(output);
        }
        Tool::Key => key_action(args, session, interrupt)?,
        Tool::TypeText => {
            let input = args.required_string("text")?;
            let limit = args.count("max_frames", 6_000, 36_000)?;
            let progress = match session.execute_text_until(input, limit, interrupt) {
                Ok(progress) => progress.value,
                Err(error) => {
                    let (frames, stop) = watch_stop(error, session)?;
                    return Ok(vec![text(format!(
                        "Typing stopped after {frames} frame(s). {stop}"
                    ))]);
                }
            };
            if !progress.complete {
                return Err(format!(
                    "Text input reached max_frames after {} frame(s).",
                    progress.frames
                ));
            }
            format!("Typed in {} frame(s).", progress.frames)
        }
        Tool::Screenshot => {
            let path = args.path(false)?;
            return screen(&session.observe_screen().value, path);
        }
        Tool::DiskImages => {
            let path = args.path(true)?.ok_or("path is required.")?;
            let found = storage.read_media(path).map_err(reason)?;
            let images = found.container.images();
            let labels = images
                .iter()
                .map(|image| (image.name_bytes(), image.write_protected));
            format!(
                "{} holds {} image(s):\n{}",
                file_name(path),
                images.len(),
                list_images(labels)
            )
        }
        Tool::MountDisk => {
            let drive = args.drive()?;
            let path = args.path(true)?.ok_or("path is required.")?;
            let image_index = args.integer("image", 0, 255, Some(0))? as usize;
            let write_protected = args.boolean("write_protected")?.unwrap_or(false);
            let candidate = InitialDisk {
                path: path.to_owned(),
                image_index,
                write_protected,
            };
            let result = session
                .change_mount_until(
                    drive,
                    Some(candidate),
                    storage,
                    false,
                    interrupt.unwrap_or(&|| false),
                )
                .map_err(reason)?;
            require_committed(session, drive, result.value)?;
            let media = session.machine().media();
            let mounted = media
                .mounted(drive.number())
                .ok_or("Mount result is unavailable.")?;
            let container = media
                .container(mounted.container)
                .ok_or("Mount image is unavailable.")?;
            let images = container.images();
            let label = disk_name(images[mounted.image_index].name_bytes());
            let mut result = format!("Drive {}: {label}.", drive.number());
            if images.len() > 1 {
                let list = list_images(
                    images
                        .iter()
                        .map(|image| (image.name_bytes(), image.write_protected)),
                );
                result.push_str(&format!(" The file holds {} images:\n{list}", images.len()));
            }
            result
        }
        Tool::EjectDisk => {
            let drive = args.drive()?;
            let result = session
                .change_mount_until(drive, None, storage, false, interrupt.unwrap_or(&|| false))
                .map_err(reason)?;
            require_committed(session, drive, result.value)?;
            format!("Drive {} is empty.", drive.number())
        }
        Tool::SetWriteProtect => {
            let drive = args.drive()?;
            let protect = args.boolean("protected")?.ok_or("protected is required.")?;
            let result = session
                .set_write_protect(drive, protect, storage, false)
                .map_err(reason)?;
            require_committed(session, drive, result.value)?;
            let state = session.snapshot().mounted_media[usize::from(drive.unit())]
                .as_ref()
                .is_some_and(|medium| medium.write_protected);
            format!(
                "Drive {} is {}.",
                drive.number(),
                if state { "write-protected" } else { "writable" }
            )
        }
        Tool::Pause => {
            session.set_running(false).map_err(reason)?;
            "Paused.".into()
        }
        Tool::Resume => {
            session.set_running(true).map_err(reason)?;
            "Running in real time.".into()
        }
        Tool::SetVolume => {
            let percent = args.integer("volume", 0, u32::from(Volume::MAX), None)?;
            if session.snapshot().mode == SessionMode::Headless {
                return Err("Headless sessions have no audio output.".into());
            }
            let volume = u8::try_from(percent)
                .ok()
                .and_then(Volume::new)
                .ok_or("volume must be 0-100.")?;
            session.set_volume(volume).map_err(reason)?;
            format!("Volume is {}%.", volume.percent())
        }
    };
    Ok(vec![text(message)])
}

fn require_committed(
    session: &mut Session,
    drive: Drive,
    status: MountStatus,
) -> Result<(), String> {
    if status == MountStatus::Committed {
        return Ok(());
    }
    session.cancel_media_change(drive);
    Err(format!(
        "Drive {} is busy. Retry when the operation has finished.",
        drive.number()
    ))
}

pub(crate) fn reason(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub(crate) fn screen(frame: &Frame, path: Option<&Path>) -> Contents {
    let png = pc88_app::encode_png(frame).map_err(reason)?;
    let mut content = vec![json!({
        "type":"image", "mimeType":"image/png", "data":base64::engine::general_purpose::STANDARD.encode(&png),
    })];
    if let Some(path) = path {
        fs::write(path, png).map_err(|error| format!("{}: {error}", path.display()))?;
        content.push(text(format!("Saved {}.", path.display())));
    }
    Ok(content)
}

fn status(state: StatusObservation, watches: usize) -> Value {
    let model = state.snapshot;
    let active = boot(model.active_boot.into());
    let pending = model.pending_boot.map(boot);
    let disks = Drive::ALL.map(|drive| {
        let number = drive.number();
        if let Some(medium) = &model.mounted_media[usize::from(drive.unit())] {
            json!({"drive":number,"name":disk_name(&medium.name),"image":medium.image_index,"write_protected":medium.write_protected})
        } else {
            json!({"drive":number,"name":null})
        }
    });
    let drive_activity = Drive::ALL.map(|drive| {
        json!({"drive":drive.number(), "accessing":model.drive_activity[usize::from(drive.unit())]})
    });
    let frame_rate = (GUEST_HZ as f64 / state.frame_ticks as f64 * 100.0).round() / 100.0;
    json!({
        "mode":active["mode"],"clock":active["clock"],"ext_ram":active["ext_ram"],"frame_rate":frame_rate,
        "real_time":model.mode == SessionMode::Running, "debugger":"running",
        "frames_run":model.frame_count,"t_states":state.main_t_states,"pc":format!("{:04X}",state.main_pc),"disks":disks,
        "cd":{"drive_active":false,"mounted":false},"tape":{"loaded":false},"recording":false,"write_tracking":false,"watches":watches,
        "pc88air":{"generation":model.generation,"active_boot":active,"pending_boot":pending,"drive_activity":drive_activity,"volume":model.volume.percent()},
    })
}

pub(crate) fn boot(config: BootConfig) -> Value {
    let mode = match config.basic_mode {
        BasicMode::N => "n-basic",
        BasicMode::V2 => "n88-v2",
        BasicMode::V1Hard => "n88-v1h",
        BasicMode::V1Soft => "n88-v1s",
    };
    let clock = match config.cpu_clock {
        CpuClock::Mhz4 => "4mhz",
        CpuClock::Mhz8 => "8mhz",
    };
    let source = match config.boot_source {
        BootSource::Auto => "auto",
        BootSource::Rom => "rom",
        BootSource::Disk => "disk",
    };
    json!({"mode":mode,"clock":clock,"ext_ram":config.ext_ram.name(),"boot_source":source})
}

pub(crate) fn disk_name(bytes: &[u8]) -> String {
    encoding_rs::SHIFT_JIS.decode(bytes).0.into_owned()
}

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn list_images<'a>(labels: impl Iterator<Item = (&'a [u8], bool)>) -> String {
    labels
        .enumerate()
        .map(|(index, (label, protected))| {
            let name = if label.is_empty() {
                "(no name)".into()
            } else {
                disk_name(label)
            };
            let protection = if protected { "  (write-protected)" } else { "" };
            format!("{index}  {name}{protection}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) struct Args<'a>(pub(crate) &'a Map<String, Value>);

impl<'a> Args<'a> {
    pub(crate) fn string(&self, name: &str) -> Result<Option<&'a str>, String> {
        self.0
            .get(name)
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| format!("{name} must be a string."))
            })
            .transpose()
    }

    pub(crate) fn required_string(&self, name: &str) -> Result<&'a str, String> {
        self.string(name)?
            .ok_or_else(|| format!("{name} is required."))
    }

    pub(crate) fn boolean(&self, name: &str) -> Result<Option<bool>, String> {
        self.0
            .get(name)
            .map(|v| {
                v.as_bool()
                    .ok_or_else(|| format!("{name} must be a boolean."))
            })
            .transpose()
    }

    pub(crate) fn integer(
        &self,
        name: &str,
        min: u32,
        max: u32,
        default: Option<u32>,
    ) -> Result<u32, String> {
        match self.0.get(name) {
            None => default.ok_or_else(|| format!("{name} is required.")),
            Some(value) => value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(|| format!("{name} must be {min}-{max}.")),
        }
    }

    pub(crate) fn count(&self, name: &str, default: u32, max: u32) -> Result<NonZeroU32, String> {
        self.integer(name, 1, max, Some(default)).and_then(|n| {
            NonZeroU32::new(n).ok_or_else(|| format!("{name} must be greater than zero."))
        })
    }

    pub(crate) fn drive(&self) -> Result<Drive, String> {
        Drive::from_number(self.integer("drive", 1, 2, None)? as u8)
            .ok_or_else(|| "drive must be 1-2.".into())
    }

    pub(crate) fn path(&self, required: bool) -> Result<Option<&'a Path>, String> {
        let raw = if required {
            Some(self.required_string("path")?)
        } else {
            self.string("path")?
        };
        let path = raw.map(Path::new);
        if path.is_some_and(|path| !path.is_absolute()) {
            return Err("path must be an absolute path.".into());
        }
        Ok(path)
    }
}

fn key_action(
    args: Args<'_>,
    session: &mut Session,
    interrupt: Option<&dyn Fn() -> bool>,
) -> Result<String, String> {
    let action = args.string("action")?.unwrap_or("tap");
    if action == "release_all" {
        session.execute_key(KeyAction::ReleaseAll).map_err(reason)?;
        return Ok("Released every key.".into());
    }
    let name = args.required_string("key")?;
    let key = Key::from_name(name).ok_or_else(|| format!("Unknown key {name}."))?;
    let input = match action {
        "down" => KeyAction::Down(key),
        "up" => KeyAction::Up(key),
        "tap" => KeyAction::Tap {
            key,
            frames: args.count("frames", 3, 600)?,
        },
        _ => return Err(format!("Unknown action {action}.")),
    };
    let count = match session.execute_key_until(input, interrupt) {
        Ok(count) => count.value,
        Err(error) => {
            let (frames, stop) = watch_stop(error, session)?;
            return Ok(format!("Tapped {name} ({frames} frames). {stop}"));
        }
    };
    Ok(match action {
        "tap" => format!("Tapped {name} ({count} frames)."),
        _ => format!("{name} is {action}."),
    })
}

pub(crate) fn execution_error(error: SessionError, session: &Session) -> String {
    if let SessionError::Interrupted { unit, completed } = error {
        shutdown_text(unit, completed, &session.snapshot())
    } else {
        reason(error)
    }
}

pub(crate) fn shutdown_text(
    unit: ExecutionUnit,
    completed: u32,
    snapshot: &SessionSnapshot,
) -> String {
    json!({
        "reason":"shutdown", "completed":completed, "unit":unit.name(),
        "guest_tick":snapshot.guest_tick.value(), "generation":snapshot.generation,
    })
    .to_string()
}
