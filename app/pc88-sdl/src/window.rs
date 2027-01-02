use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use pc88_app::storage::{MediaStorage, RomStorage};
use pc88_app::{
    AudioBuffer, BootPatch, HostedSession, PublishedFrame, Reset, Runtime, RuntimeAutomation,
    RuntimeRequest, Session, Volume,
};
use sdl3::EventPump;
use sdl3::GamepadSubsystem;
use sdl3::event::{Event, WindowEvent};
use sdl3::gamepad::Gamepad;
use sdl3::keyboard::{Mod, Scancode};
use sdl3::messagebox::{
    ButtonData, ClickedButton, MessageBoxButtonFlag, MessageBoxFlag, show_message_box,
    show_simple_message_box,
};
use sdl3::mouse::MouseButton;
use sdl3::pixels::{Color, PixelFormat};
use sdl3::rect::Rect;
use sdl3::render::{
    BlendMode, FRect, ScaleMode, Texture, TextureCreator, WindowCanvas, create_renderer,
};
use sdl3::sys::render::SDL_RendererLogicalPresentation;

use crate::audio::{AudioMetrics, AudioQueue};
use sdl3::video::WindowContext;

use crate::controls::Controls;
use crate::crt::CrtFilter;
use crate::gamepad::KeyConfig;
use crate::input::{KeyboardInput, WindowKeys, host_shortcut, physically_held};
use crate::rows::{differ, spans};
use crate::status::{BAR_HEIGHT, StatusBar};

const WIDTH: u32 = 640;
const HEIGHT: u32 = 400;
const WINDOW_HEIGHT: u32 = HEIGHT + BAR_HEIGHT as u32;

type ScreenshotWriter = fn(&pc88_app::Frame, Option<&Path>) -> Result<PathBuf, String>;

#[derive(Clone, Debug)]
pub struct WindowOptions {
    pub hidden: bool,
    pub frame_limit: Option<u64>,
    /// Minimum interval between redraws of the same guest frame.
    pub presentation_interval: Duration,
    pub save_screenshot: Option<ScreenshotWriter>,
    pub input_ready: Option<fn()>,
    /// Called with each boot setting changed in the control panel.
    pub boot_chosen: Option<fn(BootPatch) -> Result<(), String>>,
    /// Called with each volume chosen in the control panel.
    pub volume_chosen: Option<fn(Volume) -> Result<(), String>>,
    /// Sound queued before it plays.
    pub audio_buffer: AudioBuffer,
    /// Called with each audio buffer chosen in the control panel.
    pub buffer_chosen: Option<fn(AudioBuffer) -> Result<(), String>>,
    pub auto_resume: bool,
    /// Another desktop owns the settings and automatic checkpoint.
    pub secondary: bool,
    pub resume_chosen: Option<fn(bool) -> Result<(), String>>,
    /// Guest keys for each controller button.
    pub key_config: KeyConfig,
    /// Show the guest screen through the CRT filter.
    pub crt_filter: bool,
    /// Called with each CRT filter choice in the control panel.
    pub crt_chosen: Option<fn(bool) -> Result<(), String>>,
    /// Fill the window instead of stopping at a whole multiple.
    pub fit_scaling: bool,
    /// Called with each scaling choice in the control panel.
    pub scaling_chosen: Option<fn(bool) -> Result<(), String>>,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            hidden: false,
            frame_limit: None,
            presentation_interval: Duration::from_secs_f64(1.0 / 60.0),
            save_screenshot: None,
            input_ready: None,
            boot_chosen: None,
            volume_chosen: None,
            audio_buffer: AudioBuffer::default(),
            buffer_chosen: None,
            auto_resume: true,
            secondary: false,
            resume_chosen: None,
            key_config: KeyConfig::default(),
            crt_filter: false,
            crt_chosen: None,
            fit_scaling: false,
            scaling_chosen: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PresentationTiming {
    pub frame_id: u64,
    pub slot: Instant,
    pub started: Instant,
    pub finished: Instant,
    pub success: bool,
}

/// Runs the SDL desktop adapter on the calling thread.
///
/// # Errors
///
/// Reports SDL or guest-owner startup failures.
pub fn run_window(
    session: Session,
    storage: impl RomStorage + MediaStorage + Send + 'static,
    rom_directories: Vec<PathBuf>,
    options: WindowOptions,
    frame_timing: impl FnMut(&PublishedFrame) + Send + 'static,
    presentation: impl FnMut(PresentationTiming, AudioMetrics),
) -> Result<HostedSession, String> {
    run_window_with_automation(
        session,
        storage,
        rom_directories,
        options,
        frame_timing,
        presentation,
        (),
    )
}

/// Runs the desktop with an optional automation transport on the guest owner.
///
/// # Errors
///
/// Reports SDL or guest-owner startup failures.
pub fn run_window_with_automation<S: RomStorage + MediaStorage + Send + 'static>(
    session: Session,
    storage: S,
    rom_directories: Vec<PathBuf>,
    options: WindowOptions,
    mut frame_timing: impl FnMut(&PublishedFrame) + Send + 'static,
    presentation: impl FnMut(PresentationTiming, AudioMetrics),
    automation: impl RuntimeAutomation<S>,
) -> Result<HostedSession, String> {
    if options.presentation_interval.is_zero() {
        return Err("presentation interval must be positive".into());
    }
    let sdl = sdl3::init().map_err(|error| error.to_string())?;
    let video = sdl.video().map_err(|error| error.to_string())?;
    // Every crate shares the workspace version, so this is the application's.
    let title = concat!("PC88Air ", env!("CARGO_PKG_VERSION"));
    let mut builder = video.window(title, WIDTH, WINDOW_HEIGHT);
    builder.position_centered().resizable();
    if options.hidden {
        builder.hidden();
    }
    let mut window = builder.build().map_err(|error| error.to_string())?;
    // Neither scaling goes below 1x: integer scaling would crop there.
    window
        .set_minimum_size(WIDTH, WINDOW_HEIGHT)
        .map_err(|error| error.to_string())?;
    // Preserve the bundle's full-resolution Dock icon on macOS.
    let bundled = cfg!(target_os = "macos")
        && std::env::current_exe().is_ok_and(|path| path.ends_with("Contents/MacOS/pc88air"));
    if !bundled
        && let Ok(mut stream) =
            sdl3::iostream::IOStream::from_bytes(include_bytes!("../../../assets/window.png"))
        && let Ok(icon) = sdl3::surface::Surface::load_png_io(&mut stream)
    {
        window.set_icon(icon);
    }
    let mut canvas = create_renderer(window, None).map_err(|error| error.to_string())?;
    let _window_keys = WindowKeys::install(canvas.window());
    // The control panel is drawn translucent over the guest screen.
    canvas.set_blend_mode(BlendMode::Blend);
    set_presentation(&mut canvas, false)?;
    // Controllers are optional: the keyboard still works without them.
    let gamepads = sdl
        .gamepad()
        .inspect_err(|error| eprintln!("PC88Air: controllers unavailable: {error}"))
        .ok();
    let mut events = sdl.event_pump().map_err(|error| error.to_string())?;
    // Initialize both the textured screen and the status bar before starting
    // the guest clocks. A clear alone doesn't exercise the first textured draw.
    let creator = canvas.texture_creator();
    let mut texture = creator
        .create_texture_streaming(PixelFormat::XRGB8888, WIDTH, HEIGHT)
        .map_err(|error| error.to_string())?;
    texture.set_scale_mode(ScaleMode::Nearest);
    texture
        .with_lock(None, |bytes, _| bytes.fill(0))
        .map_err(|error| error.to_string())?;
    draw_screen(
        &mut canvas,
        &texture,
        &StatusBar::from_snapshot(&session.snapshot()),
        false,
    )?;
    if !canvas.present() {
        return Err(sdl3::get_error().to_string());
    }
    let audio = sdl.audio().map_err(|error| error.to_string())?;
    let fifo = AudioQueue::default();
    let _playback = fifo.playback(&audio)?;
    let producer = fifo.clone();
    let window_thread = thread::current();
    let runtime = Runtime::start_with_automation(
        session,
        storage,
        rom_directories,
        move |update| producer.push(update),
        move |frame| {
            window_thread.unpark();
            frame_timing(frame);
        },
        automation,
    )
    .map_err(|error| error.to_string())?;
    runtime
        .send_control(RuntimeRequest::SetAudioBuffer(options.audio_buffer))
        .map_err(|error| error.to_string())?;
    if let Some(input_ready) = options.input_ready {
        input_ready();
    }
    let result = render_loop(
        &mut canvas,
        &mut texture,
        &mut events,
        gamepads.as_ref(),
        &runtime,
        &fifo,
        options,
        presentation,
    );
    let mut hosted = runtime.stop()?;
    if let Err(error) = result {
        hosted.error.get_or_insert(error);
    }
    Ok(hosted)
}

/// Whole multiples with nearest sampling keep every guest pixel, and the CRT
/// filter's one-row scanline gaps, the same size. `fit` fills the window instead.
fn set_presentation(canvas: &mut WindowCanvas, fit: bool) -> Result<(), String> {
    let mode = if fit {
        SDL_RendererLogicalPresentation::LETTERBOX
    } else {
        SDL_RendererLogicalPresentation::INTEGER_SCALE
    };
    canvas
        .set_logical_size(WIDTH, WINDOW_HEIGHT, mode)
        .map_err(|error| error.to_string())
}

/// Creates the 1x picture that fractional scaling enlarges in one step, so
/// that text drawn dot by dot scales like the guest screen.
///
/// Returns `None` if the renderer cannot; the picture is then drawn directly.
fn composition<'a>(
    canvas: &WindowCanvas,
    creator: &'a TextureCreator<WindowContext>,
) -> Option<Texture<'a>> {
    let mut target = creator
        .create_texture_target(PixelFormat::XRGB8888, WIDTH, WINDOW_HEIGHT)
        .inspect_err(|error| eprintln!("PC88Air: smooth scaling unavailable: {error}"))
        .ok()?;
    target.set_blend_mode(BlendMode::None);
    target.set_scale_mode(ScaleMode::Linear);
    // These two treat PIXELART as nearest, which makes dots uneven.
    if !matches!(canvas.renderer_name.as_str(), "direct3d" | "software") {
        // SAFETY: the texture is alive. A refusal leaves linear sampling.
        unsafe {
            sdl3::sys::render::SDL_SetTextureScaleMode(
                target.raw(),
                sdl3::sys::surface::SDL_ScaleMode::PIXELART,
            );
        }
    }
    Some(target)
}

/// Draws the window's picture into `target` at 1x, then enlarges it.
fn draw_composed(
    canvas: &mut WindowCanvas,
    target: &mut Texture<'_>,
    draw: impl FnOnce(&mut WindowCanvas) -> Result<(), String>,
) -> Result<(), String> {
    let mut drawn = Ok(());
    canvas
        .with_texture_canvas(target, |canvas| drawn = draw(canvas))
        .map_err(|error| error.to_string())?;
    drawn?;
    canvas.set_draw_color(Color::RGB(0, 0, 0));
    canvas.clear();
    canvas
        .copy(
            target,
            None,
            FRect::new(0.0, 0.0, WIDTH as f32, WINDOW_HEIGHT as f32),
        )
        .map_err(|error| error.to_string())
}

/// Converts window coordinates to the letterboxed logical area.
pub(crate) fn logical_position(canvas: &WindowCanvas, x: f32, y: f32) -> Option<(f32, f32)> {
    let (mut logical_x, mut logical_y) = (0.0, 0.0);
    // SAFETY: the canvas keeps its renderer alive, and SDL only writes the two locals.
    let mapped = unsafe {
        sdl3::sys::render::SDL_RenderCoordinatesFromWindow(
            canvas.raw(),
            x,
            y,
            &mut logical_x,
            &mut logical_y,
        )
    };
    mapped.then_some((logical_x, logical_y))
}

fn draw_screen(
    canvas: &mut WindowCanvas,
    texture: &Texture<'_>,
    status: &StatusBar,
    menu: bool,
) -> Result<(), String> {
    canvas.set_draw_color(Color::RGB(0, 0, 0));
    canvas.clear();
    canvas
        .copy(
            texture,
            None,
            FRect::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32),
        )
        .map_err(|error| error.to_string())?;
    status.draw(canvas, menu)
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate SDL resource the loop borrows from its owner"
)]
fn render_loop(
    canvas: &mut WindowCanvas,
    texture: &mut Texture<'_>,
    events: &mut EventPump,
    gamepads: Option<&GamepadSubsystem>,
    runtime: &Runtime,
    fifo: &AudioQueue,
    options: WindowOptions,
    mut present: impl FnMut(PresentationTiming, AudioMetrics),
) -> Result<(), String> {
    let id = canvas.window().id();
    let mut keyboard = KeyboardInput::new(options.key_config.clone());
    // SDL reports each connected controller as added, including those
    // present at startup; a closed handle would stop its events.
    let mut open_pads: HashMap<u32, Gamepad> = HashMap::new();
    let mut controls = Controls::new(&options);
    let creator = canvas.texture_creator();
    let mut fit = false;
    let mut composed = None;
    let new_filter = || CrtFilter::new(WIDTH as usize, HEIGHT as usize);
    let mut crt = controls.crt_filter.then(new_filter);
    let mut refilter = false;
    let mut pending: Option<(Arc<PublishedFrame>, StatusBar)> = None;

    let mut dropped = Vec::new();
    let mut notice_until = None;
    let mut next_slot = Instant::now();
    let mut uploaded: Option<Arc<PublishedFrame>> = None;
    let mut redraw = true;
    let mut presented_controls = false;
    let mut presented_status = None;
    let mut closing = false;
    // The game screen owns the keyboard while the window is focused and the
    // controls are closed; regaining it blocks keys that are still down.
    let mut focused = true;
    let mut game_has_keys = true;
    let mut sync_key_gate = |keyboard: &mut KeyboardInput, focused: bool, controls: &Controls| {
        let active = focused && !controls.open;
        if active && !game_has_keys {
            keyboard.resume(physically_held());
        }
        game_has_keys = active;
    };
    let stop_at = options
        .frame_limit
        .map(|frames| runtime.snapshot().frame_count.saturating_add(frames));
    while !runtime.is_finished() {
        WindowKeys::repeat_cursor_keys(controls.open);
        for event in events.poll_iter() {
            match event {
                Event::DropBegin { window_id, .. } if window_id == id => dropped.clear(),
                Event::DropFile {
                    window_id,
                    filename,
                    ..
                } if window_id == id => {
                    // A third path is enough to reject the entire drop.
                    if dropped.len() < 3 {
                        dropped.push(PathBuf::from(filename));
                    }
                }
                Event::DropComplete { window_id, .. } if window_id == id => {
                    if !closing && !dropped.is_empty() {
                        controls.drop_disks(runtime, std::mem::take(&mut dropped));
                    }
                }
                Event::RenderDeviceReset { .. } | Event::RenderTargetsReset { .. } => {
                    uploaded = None;
                }
                Event::Quit { .. } => request_close(runtime, &mut keyboard, &mut closing)?,
                Event::Window {
                    window_id,
                    win_event: WindowEvent::CloseRequested,
                    ..
                } if window_id == id => request_close(runtime, &mut keyboard, &mut closing)?,
                Event::Window {
                    window_id,
                    win_event: WindowEvent::FocusLost,
                    ..
                } if window_id == id => {
                    focused = false;
                    keyboard.clear();
                }
                Event::Window {
                    window_id,
                    win_event: WindowEvent::FocusGained,
                    ..
                } if window_id == id => focused = true,
                Event::Window {
                    window_id,
                    win_event:
                        WindowEvent::Exposed
                        | WindowEvent::Resized(_, _)
                        | WindowEvent::PixelSizeChanged(_, _)
                        | WindowEvent::DisplayChanged(_)
                        | WindowEvent::Shown
                        | WindowEvent::Maximized
                        | WindowEvent::Restored,
                    ..
                } if window_id == id => redraw = true,
                Event::KeyDown {
                    scancode: Some(code),
                    repeat: false,
                    window_id,
                    keymod,
                    ..
                } if window_id == id && !closing => match shortcut(code, keymod) {
                    Some(Shortcut::Menu) => {
                        if keyboard.suspend(runtime) {
                            controls.toggle();
                        }
                    }
                    Some(Shortcut::Screenshot) => {
                        if let (Some(save), Some(frame)) =
                            (options.save_screenshot, uploaded.as_ref())
                        {
                            let snapshot = runtime.snapshot();
                            let disk = snapshot.mounted_media[0]
                                .as_ref()
                                .and_then(|m| m.path.as_deref());
                            match save(&frame.frame, disk) {
                                Ok(path) => {
                                    eprintln!("PC88Air: Saved {}", path.display());
                                    notice_until = Some(Instant::now() + Duration::from_secs(2));
                                    redraw = true;
                                }
                                Err(error) => {
                                    eprintln!("PC88Air: {error}");
                                    keyboard.suspend(runtime);
                                    let _ = show_simple_message_box(
                                        MessageBoxFlag::ERROR,
                                        "PC88Air — Screenshot failed",
                                        &error,
                                        canvas.window(),
                                    );
                                }
                            }
                        }
                    }
                    _ if controls.open => controls.key(code, canvas.window(), runtime),
                    Some(Shortcut::Pause) => send_control(runtime, RuntimeRequest::TogglePause)?,
                    Some(Shortcut::Reset) => {
                        keyboard.clear();
                        send_control(runtime, RuntimeRequest::Reset(Reset::Warm))?;
                    }
                    None if host_shortcut(keymod) => {}
                    None => keyboard.press(code),
                },
                Event::KeyDown {
                    scancode: Some(code),
                    repeat: true,
                    window_id,
                    ..
                } if window_id == id && !closing && controls.open && controls.repeats(code) => {
                    controls.key(code, canvas.window(), runtime);
                }
                Event::MouseButtonDown {
                    window_id,
                    mouse_btn: MouseButton::Left,
                    x,
                    y,
                    ..
                } if window_id == id && !closing => {
                    if let Some((logical_x, logical_y)) = logical_position(canvas, x, y)
                        && (controls.open
                            || (StatusBar::menu_hit(logical_x, logical_y)
                                && keyboard.suspend(runtime)))
                    {
                        controls.click(logical_x, logical_y, canvas.window(), runtime);
                    }
                }
                Event::KeyUp {
                    scancode: Some(code),
                    window_id,
                    ..
                } if window_id == id => keyboard.release(code),
                Event::GamepadAdded { which, .. } => {
                    if let Some(gamepads) = gamepads {
                        match gamepads.open(which) {
                            Ok(pad) => {
                                open_pads.insert(which.raw(), pad);
                            }
                            Err(error) => eprintln!("PC88Air: controller {which}: {error}"),
                        }
                    }
                }
                Event::GamepadRemoved { which, .. } => {
                    open_pads.remove(&which.raw());
                    keyboard.pad_removed(which.raw());
                }
                // Like keys, buttons reach the guest only while the game
                // screen has the keyboard; releases always pass.
                Event::GamepadButtonDown { which, button, .. }
                    if focused && !controls.open && !closing =>
                {
                    keyboard.pad_button(which.raw(), button, true);
                }
                Event::GamepadButtonUp { which, button, .. } => {
                    keyboard.pad_button(which.raw(), button, false);
                }
                // Some paths open the panel without releasing held keys, so
                // an axis always reports its return to centre.
                Event::GamepadAxisMotion {
                    which, axis, value, ..
                } => keyboard.pad_axis(
                    which.raw(),
                    axis,
                    value,
                    focused && !controls.open && !closing,
                ),
                _ => {}
            }
            sync_key_gate(&mut keyboard, focused, &controls);
            keyboard.publish(runtime);
        }
        keyboard.publish(runtime);
        if !closing && let Some(failure) = controls.poll(runtime) {
            keyboard.suspend(runtime);
            if retry_choice(canvas.window(), &failure.message) {
                controls.retry(runtime, failure);
            }
        }
        // macOS leaves the key window unset after the native file dialog closes,
        // so keys would not reach the emulator until the window is clicked.
        if controls.take_refocus() {
            canvas.window_mut().raise();
        }
        sync_key_gate(&mut keyboard, focused, &controls);
        if let Some(error) = fifo.error() {
            return Err(error);
        }
        if let Some(error) = runtime.close_failure() {
            let request = exit_choice(canvas.window(), &error);
            if matches!(request, RuntimeRequest::CancelClose) {
                closing = false;
            }
            send_control(runtime, request)?;
        }
        if let Some(error) = runtime.diagnostic() {
            eprintln!("PC88Air: {error}");
            let _ = show_simple_message_box(
                MessageBoxFlag::WARNING,
                "PC88Air",
                &error,
                canvas.window(),
            );
        }
        // Lamps and pause state change without a new guest frame while paused.
        let (mut frame, mut status) = runtime.frame_with_status(StatusBar::from_snapshot);
        // Recover at most one intervening CRT frame. A reset, a longer gap
        // or changing the filter always takes the newest picture instead.
        if let Some((saved, saved_status)) = pending.take()
            && !controls.crt_changed
            && frame.as_ref().is_some_and(|latest| latest.follows(&saved))
        {
            frame = Some(saved);
            status = saved_status;
        }
        if notice_until.is_some_and(|end| Instant::now() >= end) {
            notice_until = None;
            redraw = true;
        }
        if presented_status.as_ref() != Some(&status) {
            redraw = true;
        }
        if fit != controls.fit_scaling {
            fit = controls.fit_scaling;
            set_presentation(canvas, fit)?;
            composed = fit.then(|| composition(canvas, &creator)).flatten();
            redraw = true;
        }
        // Switching filters redraws the current frame from scratch. The
        // request waits for the next redraw slot, which may be a later pass.
        if std::mem::take(&mut controls.crt_changed) {
            crt = controls.crt_filter.then(new_filter);
            refilter = true;
            redraw = true;
        }
        let Some(update) = frame.filter(|update| {
            uploaded.as_ref().is_none_or(|old| old.id != update.id)
                || ((redraw || controls.open || presented_controls) && Instant::now() >= next_slot)
        }) else {
            // Publication unparks us immediately. The timeout only polls
            // window events and changes made while emulation is paused.
            thread::park_timeout(Duration::from_millis(4));
            continue;
        };
        // The CRT afterglow keeps fading over identical guest frames.
        let stale = refilter || uploaded.is_none();
        let old = uploaded.as_ref().filter(|old| old.id != update.id);
        let mut changed = old.map_or([true; HEIGHT as usize], |old| update.rows_to_check(old));
        let pixels = &update.frame.pixels;
        if let Some(crt) = &mut crt {
            if stale || old.is_some() {
                let previous = old
                    .filter(|_| !stale)
                    .map(|old| old.frame.pixels.as_slice());
                crt.apply(pixels, previous, &mut changed);
            } else {
                changed.fill(false);
            }
        } else if let Some(old) = old {
            let (rows, _) = pixels.as_chunks::<{ WIDTH as usize }>();
            let (old_rows, _) = old.frame.pixels.as_chunks::<{ WIDTH as usize }>();
            for ((changed, row), old) in changed.iter_mut().zip(rows).zip(old_rows) {
                *changed = *changed && differ(row, old);
            }
        } else {
            changed.fill(false);
        }
        if stale {
            changed.fill(true);
        }
        let spans = spans(&changed);
        let picture = crt.as_ref().map_or(pixels.as_slice(), CrtFilter::output);
        for span in &spans {
            // Not a lock: that copies once more, and with OpenGL ES it sends
            // the whole texture for any part.
            let area = Rect::new(0, span.start as i32, WIDTH, span.len() as u32);
            let width = WIDTH as usize;
            let rows = as_bytes(&picture[span.start * width..span.end * width]);
            texture
                .update(area, rows, width * size_of::<u32>())
                .map_err(|error| error.to_string())?;
        }
        refilter = false;
        let frame_id = update.id;
        // The window already shows a frame that looks like the one before it.
        // It still gets a timing record, but drawing it again would only keep
        // the GPU and the desktop's compositor busy.
        let visible = !spans.is_empty() || redraw || controls.open || presented_controls;
        let draw = |canvas: &mut WindowCanvas| {
            draw_screen(canvas, texture, &status, controls.open)?;
            controls.draw(canvas, runtime)?;
            if notice_until.is_some() {
                StatusBar::screenshot_notice(canvas)?;
            }
            Ok(())
        };
        if visible {
            match &mut composed {
                Some(target) => draw_composed(canvas, target, draw)?,
                None => draw(canvas)?,
            }
        }
        // Present can block for a refresh. Keep the next frame if it has
        // already arrived, along with the status sampled at the same time.
        if visible
            && crt.is_some()
            && let (Some(next), next_status) = runtime.frame_with_status(StatusBar::from_snapshot)
            && next.follows(&update)
        {
            pending = Some((next, next_status));
        }
        uploaded = Some(update);
        let started = Instant::now();
        let success = !visible || canvas.present();
        present(
            PresentationTiming {
                frame_id,
                slot: next_slot,
                started,
                finished: Instant::now(),
                success,
            },
            fifo.metrics(),
        );
        if !success {
            return Err(sdl3::get_error().to_string());
        }
        if stop_at.is_some_and(|limit| frame_id >= limit) {
            request_close(runtime, &mut keyboard, &mut closing)?;
        }
        if !visible {
            continue;
        }
        // Rate-limit host redraws without delaying a newly published guest frame.
        next_slot = started + options.presentation_interval;
        presented_controls = controls.open;
        presented_status = Some(status);
        redraw = false;
    }
    if closing && let Some(failure) = controls.poll_media_change(None) {
        let _ = show_simple_message_box(
            MessageBoxFlag::INFORMATION,
            "PC88Air disk operation",
            &failure.message,
            canvas.window(),
        );
    }
    Ok(())
}

fn send_control(runtime: &Runtime, request: RuntimeRequest) -> Result<(), String> {
    runtime
        .send_control(request)
        .map_err(|error| error.to_string())
}

fn request_close(
    runtime: &Runtime,
    keyboard: &mut KeyboardInput,
    closing: &mut bool,
) -> Result<(), String> {
    if !*closing {
        keyboard.clear();
        keyboard.publish(runtime);
        send_control(runtime, RuntimeRequest::Close { retry: false })?;
        *closing = true;
    }
    Ok(())
}

/// Asks whether to repeat a failed disk change; only an explicit Retry does.
fn retry_choice(window: &sdl3::video::Window, message: &str) -> bool {
    let buttons = [
        ButtonData {
            flags: MessageBoxButtonFlag::RETURNKEY_DEFAULT,
            button_id: 1,
            text: "Retry",
        },
        ButtonData {
            flags: MessageBoxButtonFlag::ESCAPEKEY_DEFAULT,
            button_id: 2,
            text: "Cancel",
        },
    ];
    matches!(
        show_message_box(
            MessageBoxFlag::WARNING,
            &buttons,
            "PC88Air disk operation",
            message,
            window,
            None,
        ),
        Ok(ClickedButton::CustomButton(button)) if button.button_id == 1
    )
}

fn exit_choice(window: &sdl3::video::Window, error: &str) -> RuntimeRequest {
    let buttons = [
        ButtonData {
            flags: MessageBoxButtonFlag::RETURNKEY_DEFAULT,
            button_id: 1,
            text: "Retry",
        },
        ButtonData {
            flags: MessageBoxButtonFlag::ESCAPEKEY_DEFAULT,
            button_id: 2,
            text: "Cancel Exit",
        },
        ButtonData {
            flags: MessageBoxButtonFlag::NOTHING,
            button_id: 3,
            text: "Exit Without Saving",
        },
    ];
    let message = format!(
        "{error}\n\nRestore any changed source to its original contents before retrying. Exit Without Saving discards unsaved disk changes."
    );
    match show_message_box(
        MessageBoxFlag::ERROR,
        &buttons,
        "PC88Air could not save the disk",
        &message,
        window,
        None,
    ) {
        Ok(ClickedButton::CustomButton(button)) if button.button_id == 1 => {
            RuntimeRequest::Close { retry: true }
        }
        Ok(ClickedButton::CustomButton(button)) if button.button_id == 3 => {
            RuntimeRequest::DiscardAndClose
        }
        Err(error) => {
            eprintln!("PC88Air: {message} ({error})");
            RuntimeRequest::CancelClose
        }
        _ => RuntimeRequest::CancelClose,
    }
}

/// `0x00RRGGBB` pixels as the bytes of an XRGB8888 texture.
fn as_bytes(pixels: &[u32]) -> &[u8] {
    // SAFETY: the bytes of a `u32` slice are initialized and need no alignment.
    unsafe { std::slice::from_raw_parts(pixels.as_ptr().cast(), size_of_val(pixels)) }
}

#[derive(Debug, PartialEq, Eq)]
enum Shortcut {
    Menu,
    Pause,
    Reset,
    Screenshot,
}

fn shortcut(code: Scancode, modifiers: Mod) -> Option<Shortcut> {
    if modifiers.intersects(
        Mod::LALTMOD | Mod::RALTMOD | Mod::LGUIMOD | Mod::RGUIMOD | Mod::MODEMOD | Mod::LEVEL5MOD,
    ) {
        return None;
    }
    let ctrl = modifiers.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD);
    let shift = modifiers.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD);
    match (code, ctrl, shift) {
        (Scancode::F11, true, false) => Some(Shortcut::Menu),
        (Scancode::P, true, false) => Some(Shortcut::Pause),
        (Scancode::R, true, true) => Some(Shortcut::Reset),
        (Scancode::F12, false, false) => Some(Shortcut::Screenshot),
        _ => None,
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;

    #[test]
    fn reset_requires_ctrl_shift_r_and_ignores_lock_keys() {
        let chord = Mod::RCTRLMOD | Mod::LSHIFTMOD;
        assert_eq!(
            shortcut(Scancode::R, chord | Mod::CAPSMOD),
            Some(Shortcut::Reset)
        );
        for mods in [
            Mod::NOMOD,
            Mod::LCTRLMOD,
            Mod::RSHIFTMOD,
            chord | Mod::LALTMOD,
            chord | Mod::RGUIMOD,
        ] {
            assert_eq!(shortcut(Scancode::R, mods), None);
        }
    }

    #[test]
    fn standalone_f11_is_free_and_f12_only_captures() {
        assert_eq!(shortcut(Scancode::F11, Mod::NOMOD), None);
        assert_eq!(shortcut(Scancode::F11, Mod::LCTRLMOD), Some(Shortcut::Menu));
        assert_eq!(shortcut(Scancode::P, Mod::RCTRLMOD), Some(Shortcut::Pause));
        assert_eq!(
            shortcut(Scancode::F12, Mod::NUMMOD),
            Some(Shortcut::Screenshot)
        );
        assert_eq!(shortcut(Scancode::F12, Mod::LCTRLMOD), None);
    }
}
