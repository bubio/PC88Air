use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use encoding_rs::SHIFT_JIS;
use pc88_app::{
    AudioBuffer, BasicMode, BootConfig, BootPatch, BootSource, CpuClock, Drive, ExtRamSize,
    InitialDisk, MediaImage, Reset, Runtime, RuntimeRequest, Volume,
};
use sdl3::dialog::{DialogError, DialogFileFilter, show_open_file_dialog};
use sdl3::keyboard::Scancode;
use sdl3::pixels::Color;
use sdl3::render::{FPoint, FRect, WindowCanvas};
use sdl3::video::Window;

use crate::status::{BACKGROUND, StatusBar, TEXT};
use crate::window::WindowOptions;

/// Panel opacity; the guest screen shows through behind the menu.
const PANEL_ALPHA: u8 = 216;
/// Cursor row, much lighter than the panel so the selection stands out.
pub(crate) const CURSOR: Color = Color::RGB(255, 252, 240);

/// Rows per drive: insert, image selection and eject.
const DRIVE_ACTIONS: usize = 3;
const ACTIONS: [&str; 17] = [
    "Drive 1: Insert / Replace",
    "Drive 1: Select Image",
    "Drive 1: Eject",
    "Drive 2: Insert / Replace",
    "Drive 2: Select Image",
    "Drive 2: Eject",
    "CPU Clock",
    "BASIC Mode",
    "Boot Source",
    "Extended RAM",
    "Volume",
    "Audio Buffer",
    "CRT Filter",
    "Scaling",
    "Auto Resume",
    "Hot Reset",
    "Cold Reset",
];
const PANEL_Y: i32 = 118;
const ROW_HEIGHT: i32 = 13;
const ROW_Y: i32 = PANEL_Y + 40;
const MESSAGE_Y: i32 = 376;
/// Column for setting values and connection details beside the actions.
const VALUE_X: i32 = 252;
const CPU_CLOCK: usize = 2 * DRIVE_ACTIONS;
const BASIC_MODE: usize = CPU_CLOCK + 1;
const BOOT_SOURCE: usize = CPU_CLOCK + 2;
const EXT_RAM: usize = CPU_CLOCK + 3;
const VOLUME: usize = CPU_CLOCK + 4;
const AUDIO_BUFFER: usize = CPU_CLOCK + 5;
const CRT_FILTER: usize = CPU_CLOCK + 6;
const SCALING: usize = CPU_CLOCK + 7;
const AUTO_RESUME: usize = CPU_CLOCK + 8;
const HOT_RESET: usize = CPU_CLOCK + 9;
const COLD_RESET: usize = CPU_CLOCK + 10;
/// Percentage points per key press or click on the Volume row.
const VOLUME_STEP: i16 = 10;
const KANJI: [&[u8]; 2] = [
    include_bytes!("../../pc88-machine/assets/kanji1.bin"),
    include_bytes!("../../pc88-machine/assets/kanji2.bin"),
];

type DialogResult = Result<Vec<PathBuf>, DialogError>;
type ImageResult = Result<Vec<MediaImage>, String>;

enum ImageChoice {
    Manual(Option<usize>),
    Drop(Option<PathBuf>),
}

// Keep the continuation with the request so retry resumes the same drop.
enum AfterMount {
    StayOpen,
    Close,
    MountSecond(PathBuf, usize),
    ColdReset,
}

enum Selection {
    File(Drive, Receiver<DialogResult>),

    Inspect(Drive, PathBuf, Receiver<ImageResult>, ImageChoice),
    Image(Drive, PathBuf, Vec<MediaImage>, usize),
}

struct Changing {
    disk: Option<InitialDisk>,
    after: AfterMount,
    outcome: Receiver<Result<(), String>>,
}

/// A media change the machine owner rejected, kept so the user can retry it.
pub(crate) struct MediaFailure {
    drive: Drive,
    disk: Option<InitialDisk>,
    after: AfterMount,
    pub(crate) message: String,
}

#[derive(Default)]
pub(crate) struct Controls {
    pub(crate) open: bool,
    cursor: usize,
    selection: Option<Selection>,
    changing: [Option<Changing>; 2],
    draft: Option<BootConfig>,
    /// A level sent to the owner but not yet seen in its snapshot.
    volume_draft: Option<Volume>,
    message: Option<String>,
    /// The native file dialog closed; the window must take keyboard focus back.
    refocus: bool,
    /// Records a boot setting the user chose, so the host can keep it.
    boot_chosen: Option<fn(BootPatch) -> Result<(), String>>,
    /// Records a volume the user chose, so the host can keep it.
    volume_chosen: Option<fn(Volume) -> Result<(), String>>,
    audio_buffer: AudioBuffer,
    /// Records a buffer length the user chose, so the host can keep it.
    buffer_chosen: Option<fn(AudioBuffer) -> Result<(), String>>,
    auto_resume: bool,
    secondary: bool,
    resume_chosen: Option<fn(bool) -> Result<(), String>>,
    pub(crate) crt_filter: bool,
    /// The filter was switched; the screen must be filtered again from scratch.
    pub(crate) crt_changed: bool,
    crt_chosen: Option<fn(bool) -> Result<(), String>>,
    /// Fill the window instead of stopping at a whole multiple.
    pub(crate) fit_scaling: bool,
    scaling_chosen: Option<fn(bool) -> Result<(), String>>,
}

impl Controls {
    pub(crate) fn new(options: &WindowOptions) -> Self {
        Self {
            boot_chosen: options.boot_chosen,
            volume_chosen: options.volume_chosen,
            audio_buffer: options.audio_buffer,
            buffer_chosen: options.buffer_chosen,
            auto_resume: options.auto_resume,
            resume_chosen: options.resume_chosen,
            secondary: options.secondary,
            crt_filter: options.crt_filter,
            crt_chosen: options.crt_chosen,
            fit_scaling: options.fit_scaling,
            scaling_chosen: options.scaling_chosen,
            ..Self::default()
        }
    }

    pub(crate) fn toggle(&mut self) {
        if !matches!(self.selection, Some(Selection::File(..))) {
            self.open = !self.open;
            self.selection = None;
        }
    }

    pub(crate) fn drop_disks(&mut self, runtime: &Runtime, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if self.selection.is_some() || self.changing.iter().any(Option::is_some) {
            self.message = Some("Disk operation in progress. Drop again when finished.".into());
            return;
        }
        let target =
            if paths.len() == 1 && self.open && (DRIVE_ACTIONS..CPU_CLOCK).contains(&self.cursor) {
                Drive::Two
            } else {
                Drive::One
            };
        self.open = true;
        if paths.len() > 2
            || paths.iter().any(|path| {
                !path.extension().is_some_and(|ext| {
                    ["d88", "d77", "d98"]
                        .iter()
                        .any(|suffix| ext.eq_ignore_ascii_case(*suffix))
                })
            })
        {
            self.message = Some("Drop one or two D88, D77 or D98 files.".into());
            return;
        }
        let mut paths = paths.into_iter();
        let Some(first) = paths.next() else { return };
        self.message = None;
        self.cursor = usize::from(target.unit()) * DRIVE_ACTIONS;
        self.inspect(runtime, target, first, ImageChoice::Drop(paths.next()));
    }

    pub(crate) fn poll(&mut self, runtime: &Runtime) -> Option<MediaFailure> {
        // The snapshot clones paths, so take it only while a choice is in flight.
        if self.draft.is_some() || self.volume_draft.is_some() {
            let snapshot = runtime.snapshot();
            if self.draft.is_some() && snapshot.pending_boot == self.draft {
                self.draft = None;
            }
            if self.volume_draft == Some(snapshot.volume) {
                self.volume_draft = None;
            }
        }
        let failure = self.poll_media_change(Some(runtime));
        match self.selection.take() {
            Some(Selection::File(drive, pending)) => match pending.try_recv() {
                Err(TryRecvError::Empty) => self.selection = Some(Selection::File(drive, pending)),
                Ok(result) => {
                    self.refocus = true;
                    self.finish_file_dialog(runtime, drive, result);
                }
                Err(TryRecvError::Disconnected) => {
                    self.refocus = true;
                    self.message = Some("File selection stopped.".into());
                }
            },
            Some(Selection::Inspect(drive, path, pending, choice)) => {
                match (pending.try_recv(), choice) {
                    (Ok(Ok(images)), _) if images.is_empty() => {
                        self.message = Some("No images in this disk file.".into())
                    }
                    (Ok(Ok(images)), ImageChoice::Drop(second)) => {
                        let second = second
                            .map(|file| (file, 0))
                            .or_else(|| (images.len() >= 2).then(|| (path.clone(), 1)));
                        if let Some((file, index)) = second {
                            self.mount(
                                runtime,
                                Drive::One,
                                path,
                                0,
                                AfterMount::MountSecond(file, index),
                            );
                        } else {
                            self.mount(runtime, drive, path, 0, AfterMount::ColdReset);
                        }
                    }
                    (Ok(Ok(images)), ImageChoice::Manual(Some(_))) if images.len() == 1 => {
                        self.message = Some("This disk file holds only one image.".into())
                    }
                    (Ok(Ok(images)), ImageChoice::Manual(None)) if images.len() == 1 => {
                        self.mount(runtime, drive, path, 0, AfterMount::Close)
                    }
                    (Ok(Ok(images)), ImageChoice::Manual(index)) => {
                        let index = index.filter(|&i| i < images.len()).unwrap_or(0);
                        self.selection = Some(Selection::Image(drive, path, images, index))
                    }
                    (Ok(Err(error)), _) => self.message = Some(error),
                    (Err(TryRecvError::Empty), choice) => {
                        self.selection = Some(Selection::Inspect(drive, path, pending, choice))
                    }
                    (Err(TryRecvError::Disconnected), _) => {
                        self.message = Some("Media inspection stopped.".into())
                    }
                }
            }
            selection => self.selection = selection,
        }
        failure.map(|mut failure| {
            failure.message.push_str(
                "\n\nIf the source changed, restore its original contents, then choose Retry.",
            );
            failure
        })
    }

    fn finish_file_dialog(&mut self, runtime: &Runtime, drive: Drive, result: DialogResult) {
        match result {
            Ok(paths) => {
                if let Some(path) = paths.into_iter().next() {
                    self.inspect(runtime, drive, path, ImageChoice::Manual(None));
                } else {
                    self.open = false;
                }
            }
            Err(DialogError::Canceled) => self.open = false,
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    /// Reads the image list before choosing the mount operation.
    fn inspect(&mut self, runtime: &Runtime, drive: Drive, path: PathBuf, choice: ImageChoice) {
        let (reply, outcome) = mpsc::sync_channel(1);
        let request = RuntimeRequest::InspectMedia {
            path: path.clone(),
            reply,
        };
        if runtime.request(request).is_ok() {
            self.selection = Some(Selection::Inspect(drive, path, outcome, choice));
        } else {
            self.busy();
        }
    }

    /// Lists the images of the mounted D88 file so another one can be chosen.
    fn reselect(&mut self, runtime: &Runtime, drive: Drive) {
        let snapshot = runtime.snapshot();
        match &snapshot.mounted_media[usize::from(drive.unit())] {
            None => self.message = Some(format!("Drive {} is empty.", drive.number())),
            Some(media) => match &media.path {
                Some(path) => self.inspect(
                    runtime,
                    drive,
                    path.clone(),
                    ImageChoice::Manual(Some(media.image_index)),
                ),
                None => self.message = Some("The disk file is unknown.".into()),
            },
        }
    }

    /// Reports once that the window should be raised after the file dialog.
    pub(crate) fn take_refocus(&mut self) -> bool {
        std::mem::take(&mut self.refocus)
    }

    pub(crate) fn poll_media_change(&mut self, runtime: Option<&Runtime>) -> Option<MediaFailure> {
        let mut failure = None;
        for drive in Drive::ALL {
            let index = usize::from(drive.unit());
            let Some(changing) = &self.changing[index] else {
                continue;
            };
            let result = match changing.outcome.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => continue,
                Err(TryRecvError::Disconnected) => Err("Machine owner stopped.".into()),
            };
            let changing = self.changing[index].take().unwrap();
            match result {
                Ok(()) => {
                    self.message = None;
                    // During shutdown only drain replies, never start another operation.
                    let Some(runtime) = runtime else { continue };
                    match changing.after {
                        AfterMount::StayOpen => {}
                        AfterMount::Close => self.open = false,
                        AfterMount::MountSecond(path, index) => {
                            self.open = true;
                            self.cursor = DRIVE_ACTIONS;
                            self.mount(runtime, Drive::Two, path, index, AfterMount::ColdReset);
                        }
                        AfterMount::ColdReset => {
                            if runtime
                                .send_control(RuntimeRequest::Reset(Reset::Cold(
                                    BootPatch::default(),
                                )))
                                .is_ok()
                            {
                                self.open = false;
                                self.draft = None;
                            } else {
                                self.message = Some("Machine owner stopped.".into());
                            }
                        }
                    }
                }
                Err(error) => {
                    let message = format!("Drive {}: {error}", drive.number());
                    self.message = Some(message.clone());
                    self.open = true;
                    failure = Some(MediaFailure {
                        drive,
                        disk: changing.disk,
                        after: changing.after,
                        message,
                    });
                }
            }
        }
        failure
    }

    /// Repeats a failed change after the user restored its source.
    pub(crate) fn retry(&mut self, runtime: &Runtime, failure: MediaFailure) {
        self.change(runtime, failure.drive, failure.disk, true, failure.after);
    }

    /// Whether holding `code` keeps acting. Only cursor movement does, so a held
    /// key never repeats an action or a setting change.
    pub(crate) fn repeats(&self, code: Scancode) -> bool {
        match code {
            Scancode::Up | Scancode::Down | Scancode::Tab => true,
            Scancode::Left | Scancode::Right => {
                matches!(self.selection, Some(Selection::Image(..)))
            }
            _ => false,
        }
    }

    pub(crate) fn key(&mut self, code: Scancode, window: &Window, runtime: &Runtime) {
        if let Some(Selection::Image(drive, path, images, index)) = &mut self.selection {
            match code {
                Scancode::Up | Scancode::Left => {
                    *index = (*index + images.len() - 1) % images.len()
                }
                Scancode::Down | Scancode::Right => *index = (*index + 1) % images.len(),
                Scancode::Return | Scancode::KpEnter => {
                    let (drive, path, index) = (*drive, path.clone(), *index);
                    self.selection = None;
                    self.mount(runtime, drive, path, index, AfterMount::Close);
                }
                Scancode::Escape => {
                    self.selection = None;
                    self.open = false;
                }
                _ => {}
            }
            return;
        }
        if self.selection.is_some() {
            return;
        }
        match code {
            Scancode::Escape => self.open = false,
            Scancode::Up => self.cursor = (self.cursor + ACTIONS.len() - 1) % ACTIONS.len(),
            Scancode::Down | Scancode::Tab => self.cursor = (self.cursor + 1) % ACTIONS.len(),
            Scancode::Return | Scancode::KpEnter => self.action(window, runtime),
            Scancode::Left if self.cursor == VOLUME => self.step_volume(runtime, -VOLUME_STEP),
            Scancode::Right if self.cursor == VOLUME => self.step_volume(runtime, VOLUME_STEP),
            Scancode::Left if self.cursor == AUDIO_BUFFER => {
                self.set_audio_buffer(runtime, self.audio_buffer.shorter());
            }
            Scancode::Right if self.cursor == AUDIO_BUFFER => {
                self.set_audio_buffer(runtime, self.audio_buffer.longer());
            }
            Scancode::Left | Scancode::Right
                if (CPU_CLOCK..=EXT_RAM).contains(&self.cursor)
                    || [CRT_FILTER, SCALING, AUTO_RESUME].contains(&self.cursor) =>
            {
                self.action(window, runtime)
            }
            _ => {}
        }
    }

    pub(crate) fn click(&mut self, x: f32, y: f32, window: &Window, runtime: &Runtime) {
        if StatusBar::menu_hit(x, y) {
            self.toggle();
        } else if self.open
            && self.selection.is_none()
            && (8.0..632.0).contains(&x)
            && (ROW_Y as f32..(ROW_Y + ROW_HEIGHT * ACTIONS.len() as i32) as f32).contains(&y)
        {
            self.cursor = (y as i32 - ROW_Y) as usize / ROW_HEIGHT as usize;
            self.action(window, runtime);
        }
    }

    fn action(&mut self, window: &Window, runtime: &Runtime) {
        if self.changing.iter().flatten().any(|change| {
            matches!(
                change.after,
                AfterMount::MountSecond(..) | AfterMount::ColdReset
            )
        }) {
            return;
        }
        if self.cursor < CPU_CLOCK {
            let drive = Drive::ALL[self.cursor / DRIVE_ACTIONS];
            let unit = usize::from(drive.unit());
            if self.changing[unit].is_some() {
                self.message = Some(format!(
                    "Drive {} is busy. Try again after it completes.",
                    drive.number()
                ));
                return;
            }
            match self.cursor % DRIVE_ACTIONS {
                0 => {
                    let (reply, receiver) = mpsc::sync_channel(1);
                    let result = show_open_file_dialog(
                        &[DialogFileFilter {
                            name: "D88 disk images",
                            pattern: "d88;d77;d98",
                        }],
                        None::<PathBuf>,
                        false,
                        window,
                        Box::new(move |result, _| {
                            let _ = reply.try_send(result);
                        }),
                    );
                    match result {
                        Ok(()) => self.selection = Some(Selection::File(drive, receiver)),
                        Err(error) => self.message = Some(error.to_string()),
                    }
                }
                1 => self.reselect(runtime, drive),
                _ => self.change(runtime, drive, None, false, AfterMount::StayOpen),
            }
            return;
        }
        if self.cursor == AUTO_RESUME {
            self.toggle_resume();
            return;
        }
        if self.cursor == CRT_FILTER {
            self.toggle_crt_filter();
            return;
        }
        if self.cursor == SCALING {
            self.toggle_scaling();
            return;
        }
        if self.cursor == VOLUME {
            // Enter and clicks only go up, so they wrap from 100% to silence.
            let delta = if self.volume(runtime).percent() == Volume::MAX {
                -i16::from(Volume::MAX)
            } else {
                VOLUME_STEP
            };
            self.step_volume(runtime, delta);
            return;
        }
        if self.cursor == AUDIO_BUFFER {
            // Enter and clicks only go up, so they wrap to the shortest.
            let next = self.audio_buffer.longer().unwrap_or_default();
            self.set_audio_buffer(runtime, Some(next));
            return;
        }
        if let Some(reset) = match self.cursor {
            HOT_RESET => Some(Reset::Warm),
            COLD_RESET => Some(Reset::Cold(BootPatch::default())),
            _ => None,
        } {
            if runtime.request(RuntimeRequest::Reset(reset)).is_err() {
                self.busy();
            }
            return;
        }
        let snapshot = runtime.snapshot();
        let boot = self
            .draft
            .or(snapshot.pending_boot)
            .unwrap_or(snapshot.active_config);
        let chosen = match self.cursor {
            CPU_CLOCK => BootPatch {
                cpu_clock: Some(match boot.cpu_clock {
                    CpuClock::Mhz4 => CpuClock::Mhz8,
                    CpuClock::Mhz8 => CpuClock::Mhz4,
                }),
                ..BootPatch::default()
            },
            BASIC_MODE => BootPatch {
                basic_mode: Some(match boot.basic_mode {
                    BasicMode::V2 => BasicMode::V1Hard,
                    BasicMode::V1Hard => BasicMode::V1Soft,
                    BasicMode::V1Soft => BasicMode::N,
                    BasicMode::N => BasicMode::V2,
                }),
                ..BootPatch::default()
            },
            BOOT_SOURCE => BootPatch {
                boot_source: Some(match boot.boot_source {
                    BootSource::Auto => BootSource::Rom,
                    BootSource::Rom => BootSource::Disk,
                    BootSource::Disk => BootSource::Auto,
                }),
                ..BootPatch::default()
            },
            EXT_RAM => BootPatch {
                ext_ram: Some(match boot.ext_ram {
                    ExtRamSize::None => ExtRamSize::Kb128,
                    ExtRamSize::Kb128 => ExtRamSize::Mb1,
                    ExtRamSize::Mb1 => ExtRamSize::None,
                }),
                ..BootPatch::default()
            },
            _ => unreachable!(),
        };
        let boot = boot.with_patch(chosen);
        if runtime.request(RuntimeRequest::StageBoot(boot)).is_err() {
            self.busy();
            return;
        }
        self.draft = Some(boot);
        // Only the changed setting is kept, so one-run CLI options stay unsaved.
        if let Some(save) = self.boot_chosen
            && let Err(error) = save(chosen)
        {
            self.message = Some(format!("Settings not saved: {error}"));
        }
    }

    fn toggle_resume(&mut self) {
        let Some(save) = self.resume_chosen else {
            return;
        };
        match save(!self.auto_resume) {
            Ok(()) => {
                self.auto_resume = !self.auto_resume;
                self.message = None;
            }
            Err(error) => self.message = Some(error),
        }
    }

    /// Switches at once even when it cannot be saved: it only changes the host view.
    fn toggle_crt_filter(&mut self) {
        self.crt_filter = !self.crt_filter;
        self.crt_changed = true;
        self.message = self
            .crt_chosen
            .and_then(|save| save(self.crt_filter).err())
            .map(|error| format!("Settings not saved: {error}"));
    }

    /// Like the CRT filter, switches at once even when it cannot be saved.
    fn toggle_scaling(&mut self) {
        self.fit_scaling = !self.fit_scaling;
        self.message = self
            .scaling_chosen
            .and_then(|save| save(self.fit_scaling).err())
            .map(|error| format!("Settings not saved: {error}"));
    }

    fn volume(&self, runtime: &Runtime) -> Volume {
        self.volume_draft.unwrap_or(runtime.snapshot().volume)
    }

    /// Changes the level at once; unlike boot settings it needs no reset.
    fn step_volume(&mut self, runtime: &Runtime, delta: i16) {
        let current = self.volume(runtime);
        let volume = current.stepped(delta);
        if volume == current {
            return;
        }
        if runtime.request(RuntimeRequest::SetVolume(volume)).is_err() {
            self.busy();
            return;
        }
        self.volume_draft = Some(volume);
        if let Some(save) = self.volume_chosen
            && let Err(error) = save(volume)
        {
            self.message = Some(format!("Settings not saved: {error}"));
        }
    }

    /// Applies at once; playback restarts after a short silence.
    fn set_audio_buffer(&mut self, runtime: &Runtime, buffer: Option<AudioBuffer>) {
        let Some(buffer) = buffer else { return };
        if runtime
            .request(RuntimeRequest::SetAudioBuffer(buffer))
            .is_err()
        {
            self.busy();
            return;
        }
        self.audio_buffer = buffer;
        self.message = self
            .buffer_chosen
            .and_then(|save| save(buffer).err())
            .map(|error| format!("Settings not saved: {error}"));
    }

    fn busy(&mut self) {
        self.message = Some("Machine owner is busy. Retry the operation.".into());
    }

    fn mount(
        &mut self,
        runtime: &Runtime,
        drive: Drive,
        path: PathBuf,
        image_index: usize,
        after: AfterMount,
    ) {
        self.change(
            runtime,
            drive,
            Some(InitialDisk {
                path,
                image_index,
                write_protected: false,
            }),
            false,
            after,
        );
    }

    fn change(
        &mut self,
        runtime: &Runtime,
        drive: Drive,
        disk: Option<InitialDisk>,
        retry: bool,
        after: AfterMount,
    ) {
        let (reply, outcome) = mpsc::sync_channel(1);
        let request = RuntimeRequest::ChangeMedia {
            drive,
            disk: disk.clone(),
            retry,
            reply,
        };
        if runtime.request(request).is_ok() {
            self.changing[usize::from(drive.unit())] = Some(Changing {
                disk,
                after,
                outcome,
            });
            self.message = None;
        } else {
            self.busy();
        }
    }

    pub(crate) fn draw(&self, canvas: &mut WindowCanvas, runtime: &Runtime) -> Result<(), String> {
        if !self.open {
            return Ok(());
        }
        let snapshot = runtime.snapshot();
        canvas.set_draw_color(Color::RGBA(
            BACKGROUND.r,
            BACKGROUND.g,
            BACKGROUND.b,
            PANEL_ALPHA,
        ));
        canvas
            .fill_rect(FRect::new(
                0.0,
                PANEL_Y as f32,
                640.0,
                (400 - PANEL_Y) as f32,
            ))
            .map_err(problem)?;
        if let Some(Selection::Image(drive, _, images, index)) = &self.selection {
            draw_text(
                canvas,
                &format!(
                    "Drive {}: image {} of {}",
                    drive.number(),
                    index + 1,
                    images.len()
                ),
                10,
                PANEL_Y + 10,
            )?;
            draw_label(canvas, &images[*index].name, 10, PANEL_Y + 26)?;
            if images[*index].write_protected {
                draw_text(canvas, "Write protected", 10, PANEL_Y + 48)?;
            }
            return draw_text(
                canvas,
                "Up / Down: select   Enter: mount   Esc: cancel",
                10,
                PANEL_Y + 67,
            );
        }
        for drive in Drive::ALL {
            let index = usize::from(drive.unit());
            let x = 10 + index as i32 * 320;
            let busy = if self.changing[index].is_some() {
                " / Working"
            } else {
                ""
            };
            let mounted = &snapshot.mounted_media[index];
            let image = mounted.as_ref().map_or(String::from("Empty"), |media| {
                format!(
                    "Image {}{}",
                    media.image_index + 1,
                    if media.write_protected {
                        " / Protected"
                    } else {
                        ""
                    }
                )
            });
            draw_text(
                canvas,
                &format!("Drive {}   {image}{busy}", drive.number()),
                x,
                PANEL_Y + 7,
            )?;
            if let Some(media) = mounted {
                draw_label(canvas, &media.name, x, PANEL_Y + 17)?;
            }
        }
        for (index, action) in ACTIONS.iter().enumerate() {
            let y = ROW_Y + index as i32 * ROW_HEIGHT;
            if self.cursor == index {
                canvas.set_draw_color(CURSOR);
                canvas
                    .fill_rect(FRect::new(8.0, (y - 2) as f32, 624.0, ROW_HEIGHT as f32))
                    .map_err(problem)?;
            }
            draw_text(canvas, action, 12, y)?;
        }
        let active = snapshot.active_config;
        let next = self.draft.or(snapshot.pending_boot).unwrap_or(active);
        for (row, label) in [
            (CPU_CLOCK, clock_label as fn(BootConfig) -> &'static str),
            (BASIC_MODE, basic_label),
            (BOOT_SOURCE, source_label),
            (EXT_RAM, ext_ram_label),
        ] {
            let (now, later) = (label(active), label(next));
            // A changed value applies at the next reset of either kind.
            let value = if now == later {
                now.to_owned()
            } else {
                format!("{now} -> {later} (at Reset)")
            };
            draw_text(canvas, &value, VALUE_X, ROW_Y + row as i32 * ROW_HEIGHT)?;
        }
        let volume = self.volume_draft.unwrap_or(snapshot.volume);
        draw_text(
            canvas,
            &format!("{}%", volume.percent()),
            VALUE_X,
            ROW_Y + VOLUME as i32 * ROW_HEIGHT,
        )?;
        draw_text(
            canvas,
            &format!("{} ms", self.audio_buffer.millis()),
            VALUE_X,
            ROW_Y + AUDIO_BUFFER as i32 * ROW_HEIGHT,
        )?;
        draw_text(
            canvas,
            if self.crt_filter { "On" } else { "Off" },
            VALUE_X,
            ROW_Y + CRT_FILTER as i32 * ROW_HEIGHT,
        )?;
        draw_text(
            canvas,
            if self.fit_scaling { "Fit" } else { "Integer" },
            VALUE_X,
            ROW_Y + SCALING as i32 * ROW_HEIGHT,
        )?;
        let resume = match (self.resume_chosen, self.auto_resume) {
            (None, _) if self.secondary => "Off (Multiple instances)",
            (None, _) => "Unavailable",
            (_, true) => "On",
            (_, false) => "Off",
        };
        draw_text(
            canvas,
            resume,
            VALUE_X,
            ROW_Y + AUTO_RESUME as i32 * ROW_HEIGHT,
        )?;
        if let Some(automation) = runtime.automation_connection() {
            for (row, line) in [
                format!("MCP {}", automation.endpoint),
                "Bearer token".to_owned(),
                automation.token.clone(),
                format!("Generation {} / {:?}", snapshot.generation, snapshot.mode),
            ]
            .iter()
            .enumerate()
            {
                draw_text(canvas, line, VALUE_X, ROW_Y + row as i32 * ROW_HEIGHT)?;
            }
        }
        if self.selection.is_some() {
            draw_text(
                canvas,
                "Waiting for disk selection...",
                VALUE_X,
                ROW_Y + ROW_HEIGHT * 4,
            )?;
        }
        if let Some(message) = &self.message {
            let (encoded, _, _) = SHIFT_JIS.encode(message);
            draw_label(canvas, &encoded, 10, MESSAGE_Y)?;
        }
        Ok(())
    }
}

fn clock_label(config: BootConfig) -> &'static str {
    match config.cpu_clock {
        CpuClock::Mhz4 => "4 MHz",
        CpuClock::Mhz8 => "8 MHz",
    }
}

fn basic_label(config: BootConfig) -> &'static str {
    match config.basic_mode {
        BasicMode::V2 => "N88 V2",
        BasicMode::V1Hard => "N88 V1H",
        BasicMode::V1Soft => "N88 V1S",
        BasicMode::N => "N-BASIC",
    }
}

fn ext_ram_label(config: BootConfig) -> &'static str {
    match config.ext_ram {
        ExtRamSize::None => "None",
        ExtRamSize::Kb128 => "128 KB",
        ExtRamSize::Mb1 => "1 MB",
    }
}

fn source_label(config: BootConfig) -> &'static str {
    match config.boot_source {
        BootSource::Auto => "Auto",
        BootSource::Rom => "ROM",
        BootSource::Disk => "Disk",
    }
}

fn draw_text(canvas: &mut WindowCanvas, text: &str, x: i32, y: i32) -> Result<(), String> {
    canvas.set_draw_color(TEXT);
    canvas
        .draw_debug_text(text, (x as f32, y as f32))
        .map_err(problem)
}

fn draw_label(canvas: &mut WindowCanvas, bytes: &[u8], x: i32, y: i32) -> Result<(), String> {
    if bytes.is_empty() {
        return draw_text(canvas, "Unnamed image", x, y + 4);
    }
    draw_sjis(canvas, bytes, x, y, (x + 304).min(632))
}

/// Draws Shift-JIS text in the built-in 16-dot font, cut off at `right`.
pub(crate) fn draw_sjis(
    canvas: &mut WindowCanvas,
    bytes: &[u8],
    x: i32,
    y: i32,
    right: i32,
) -> Result<(), String> {
    let mut cells = bytes.iter().copied();
    let mut x_pos = x;
    let mut pixels = Vec::new();
    while let Some(byte) = cells.next() {
        if x_pos + 16 > right {
            break;
        }
        let wide = if (0x81..=0x9f).contains(&byte) || (0xe0..=0xfc).contains(&byte) {
            cells.next().and_then(|trail| kanji_glyph(byte, trail))
        } else {
            None
        };
        if let Some(glyph) = wide {
            for (row, &values) in glyph.as_chunks::<2>().0.iter().enumerate() {
                let bits = u16::from_be_bytes(values);
                for column in 0..16 {
                    if bits & (0x8000 >> column) != 0 {
                        pixels.push(FPoint::new(
                            (x_pos + column) as f32,
                            (y + row as i32) as f32,
                        ));
                    }
                }
            }
            x_pos += 16;
        } else {
            let code = if (0x20..=0x7e).contains(&byte) || (0xa1..=0xdf).contains(&byte) {
                byte
            } else {
                b'?'
            };
            let offset = usize::from(code) * 16;
            for (row, bits) in KANJI[0][offset..offset + 16].iter().enumerate() {
                for column in 0..8 {
                    if bits & (0x80 >> column) != 0 {
                        pixels.push(FPoint::new(
                            (x_pos + column) as f32,
                            (y + row as i32) as f32,
                        ));
                    }
                }
            }
            x_pos += 8;
        }
    }
    canvas.set_draw_color(TEXT);
    canvas.draw_points(pixels.as_slice()).map_err(problem)
}

fn kanji_glyph(lead: u8, trail: u8) -> Option<&'static [u8]> {
    if !(0x40..=0xfc).contains(&trail) || trail == 0x7f {
        return None;
    }
    let base = if lead < 0xa0 {
        lead - 0x81
    } else {
        lead - 0xc1
    };
    let second = trail >= 0x9f;
    let row = u16::from(base) * 2 + 0x21 + u16::from(second);
    let column = u16::from(if second {
        trail - 0x7e
    } else if trail >= 0x80 {
        trail - 0x20
    } else {
        trail - 0x1f
    });
    let jis = (row << 8) | column;
    let low = (jis & 0x1f) << 4;
    let (rom, address) = match row {
        0x21..=0x2f => (0, ((jis & 0x60) << 7) | ((jis & 0x700) << 1) | low),
        0x30..=0x4f => (0, ((jis & 0x60) << 9) | ((jis & 0x1f00) << 1) | low),
        0x50..=0x6f => (
            1,
            ((jis & 0x60) << 9) | ((jis & 0xf00) << 1) | low | (jis & 0x2000),
        ),
        0x70..=0x77 => (1, ((jis & 0x60) << 7) | ((jis & 0x700) << 1) | low),
        _ => return None,
    };
    let offset = usize::from(address) * 2;
    KANJI[rom].get(offset..offset + 32)
}

pub(crate) fn problem(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod drop_tests {
    use super::*;
    use pc88_app::{AudioUpdate, Session, SessionMode};
    use pc88_storage::FsStorage;
    use std::fs;
    use std::time::{Duration, Instant};

    #[test]
    fn resume_changes_only_after_settings_are_saved() {
        let mut controls = Controls::new(&WindowOptions {
            auto_resume: true,
            resume_chosen: Some(|_| Err("write failed".into())),
            ..WindowOptions::default()
        });
        controls.toggle_resume();
        assert!(controls.auto_resume);
        assert_eq!(controls.message.as_deref(), Some("write failed"));
        controls.resume_chosen = Some(|_| Ok(()));
        controls.toggle_resume();
        assert!(!controls.auto_resume);
        assert!(controls.message.is_none());
    }

    #[test]
    fn scaling_switches_even_when_settings_are_not_saved() {
        let mut controls = Controls::new(&WindowOptions {
            scaling_chosen: Some(|_| Err("write failed".into())),
            ..WindowOptions::default()
        });
        controls.toggle_scaling();
        assert_eq!(
            (controls.fit_scaling, controls.message.as_deref()),
            (true, Some("Settings not saved: write failed"))
        );
    }

    #[test]
    fn the_last_row_stays_above_the_message() {
        const { assert!(ROW_Y + ROW_HEIGHT * (ACTIONS.len() as i32 - 1) + 8 <= MESSAGE_Y) };
    }

    #[test]
    fn crt_filter_switches_even_when_settings_are_not_saved() {
        let mut controls = Controls::new(&WindowOptions {
            crt_chosen: Some(|_| Err("write failed".into())),
            ..WindowOptions::default()
        });
        controls.toggle_crt_filter();
        assert_eq!(
            (
                controls.crt_filter,
                controls.crt_changed,
                controls.message.as_deref()
            ),
            (true, true, Some("Settings not saved: write failed"))
        );
    }

    #[test]
    fn the_audio_buffer_steps_through_its_lengths_and_is_saved() {
        let session = Session::new(
            BootConfig::default(),
            SessionMode::Paused,
            Default::default(),
            Default::default(),
        );
        let (updates, heard) = mpsc::channel();
        let audio = move |update| {
            if let AudioUpdate::Buffer(buffer) = update {
                updates.send(buffer.millis()).unwrap();
            }
        };
        let runtime = Runtime::start(session, FsStorage, vec![], audio, |_| {}).unwrap();
        let mut controls = Controls::new(&WindowOptions {
            audio_buffer: AudioBuffer::Ms150,
            buffer_chosen: Some(|buffer| match buffer {
                AudioBuffer::Ms200 => Err("write failed".into()),
                _ => Ok(()),
            }),
            ..WindowOptions::default()
        });
        controls.set_audio_buffer(&runtime, controls.audio_buffer.longer());
        // A length that cannot be saved still applies.
        assert_eq!(
            (controls.audio_buffer, controls.message.as_deref()),
            (AudioBuffer::Ms200, Some("Settings not saved: write failed"))
        );
        controls.set_audio_buffer(&runtime, controls.audio_buffer.longer());
        assert_eq!(controls.audio_buffer, AudioBuffer::Ms200);
        controls.set_audio_buffer(&runtime, controls.audio_buffer.shorter());
        assert_eq!(
            (controls.audio_buffer, controls.message.as_deref()),
            (AudioBuffer::Ms150, None)
        );
        runtime.stop().unwrap();
        assert_eq!(heard.iter().collect::<Vec<_>>(), [200, 150]);
    }

    fn settle(controls: &mut Controls, runtime: &Runtime) {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(controls.poll(runtime).is_none());
            if !matches!(controls.selection, Some(Selection::Inspect(..)))
                && controls.changing.iter().all(Option::is_none)
            {
                return;
            }
            assert!(Instant::now() < until, "disk change timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn drops_cold_reset_once_after_all_mounts_succeed() {
        let dir = std::env::temp_dir().join(format!("pc88air-drop-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let first = dir.join("一 枚目.D88");
        let second = dir.join("second.d88");
        let multi = dir.join("multi.d88");
        fs::write(dir.join("N88.ROM"), [0xf3, 0x76]).unwrap();
        let mut disk = vec![0; 0x2b0];
        disk[0x1c..0x20].copy_from_slice(&0x2b0_u32.to_le_bytes());
        fs::write(&first, &disk).unwrap();
        disk[0] = b'B';
        fs::write(&second, &disk).unwrap();
        fs::write(&multi, disk.repeat(2)).unwrap();
        let session = Session::new(
            BootConfig::default(),
            SessionMode::Paused,
            Default::default(),
            Default::default(),
        );
        let runtime =
            Runtime::start(session, FsStorage, vec![dir.clone()], |_| {}, |_| {}).unwrap();
        // A reply from the same queue also covers a reset queued by the last poll.
        let generation = || {
            let (reply, outcome) = mpsc::sync_channel(1);
            runtime
                .send_control(RuntimeRequest::InspectMedia {
                    path: first.clone(),
                    reply,
                })
                .unwrap();
            outcome
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            runtime.snapshot().generation
        };
        let mut controls = Controls::default();
        let before = runtime.snapshot();
        controls.drop_disks(&runtime, vec![first.clone(), second.clone()]);
        settle(&mut controls, &runtime);
        let mounted = runtime.snapshot().mounted_media;
        assert_eq!(mounted[0].as_ref().unwrap().path.as_ref(), Some(&first));
        assert_eq!(mounted[1].as_ref().unwrap().path.as_ref(), Some(&second));
        assert!(!controls.open);
        assert_eq!(generation(), before.generation + 3);
        assert_eq!(
            runtime.snapshot().active_boot.boot_source,
            pc88_app::ResolvedSource::Disk
        );
        assert_eq!(runtime.snapshot().mode, SessionMode::Paused);

        controls.drop_disks(&runtime, vec![multi.clone()]);
        settle(&mut controls, &runtime);
        assert_eq!(generation(), before.generation + 6);
        let mounted = runtime.snapshot().mounted_media;
        for (index, disk) in mounted.iter().enumerate() {
            let disk = disk.as_ref().unwrap();
            assert_eq!(disk.path.as_ref(), Some(&multi));
            assert_eq!(disk.image_index, index);
        }
        assert!(!controls.open);
        controls.open = true;
        controls.reselect(&runtime, Drive::Two);
        settle(&mut controls, &runtime);
        assert!(matches!(
            controls.selection,
            Some(Selection::Image(Drive::Two, _, _, 1))
        ));
        controls.toggle();
        controls.drop_disks(&runtime, vec![second.clone(), first.clone(), multi.clone()]);
        assert!(controls.message.is_some());
        controls.drop_disks(&runtime, vec![dir.join("missing.d88"), first.clone()]);
        settle(&mut controls, &runtime);
        assert!(controls.message.is_some());
        assert_eq!(generation(), before.generation + 6);
        assert_eq!(runtime.snapshot().mounted_media, mounted);
        controls.drop_disks(&runtime, vec![first.clone(), dir.join("missing.d88")]);
        let until = Instant::now() + Duration::from_secs(5);
        let failed = loop {
            if let Some(failed) = controls.poll(&runtime) {
                break failed;
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        assert_eq!(failed.drive, Drive::Two);
        assert_eq!(generation(), before.generation + 7);
        fs::copy(&second, dir.join("missing.d88")).unwrap();
        controls.retry(&runtime, failed);
        settle(&mut controls, &runtime);
        assert_eq!(generation(), before.generation + 9);
        controls.inspect(
            &runtime,
            Drive::One,
            second.clone(),
            ImageChoice::Manual(None),
        );
        settle(&mut controls, &runtime);
        assert_eq!(generation(), before.generation + 10);
        controls.drop_disks(&runtime, vec![first.clone()]);
        settle(&mut controls, &runtime);
        assert_eq!(generation(), before.generation + 12);
        let hosted = runtime.stop().unwrap();
        assert_eq!(hosted.session.machine().roms().n88, [0xf3, 0x76]);
        fs::remove_file(dir.join("N88.ROM")).unwrap();
        fs::remove_file(dir.join("missing.d88")).unwrap();
        for path in [first, second, multi] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn only_cursor_movement_repeats_while_a_key_is_held() {
        let mut controls = Controls::default();
        assert!(controls.repeats(Scancode::Up));
        assert!(controls.repeats(Scancode::Down));
        assert!(controls.repeats(Scancode::Tab));
        assert!(!controls.repeats(Scancode::Return));
        assert!(!controls.repeats(Scancode::Escape));

        controls.cursor = CPU_CLOCK;
        assert!(!controls.repeats(Scancode::Right));
        controls.selection = Some(Selection::Image(Drive::One, PathBuf::new(), Vec::new(), 0));
        assert!(controls.repeats(Scancode::Right));
    }
}
