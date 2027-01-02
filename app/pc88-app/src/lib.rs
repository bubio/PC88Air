//! Shared session commands and host storage contracts.

mod boot;
mod command;
mod debug;
#[cfg(test)]
mod fake;
mod headless;
mod launch;
mod media;
mod observe;
mod runtime;
mod session;
mod snapshot;
mod state;
pub use state::{MAX_STATE_BYTES, StateError};
pub mod storage;

pub use boot::{
    BootConfig, BootInputError, BootPatch, BootSource, ExtRamSize, ResolvedBoot, ResolvedSource,
};
pub use command::{
    AudioBuffer, Command, CommandResult, Drive, ExecutionEffect, KeyAction, Reset, Volume,
};
pub use debug::{CHECKPOINT_CAPACITY, StoppedAt, WATCH_CAPACITY, WatchEntry, WatchError};
pub use headless::{ExecutionUnit, StepResult, TextProgress};
pub use launch::{InitialDisk, Launch, LaunchError, StartedSession, open_session};
pub use media::MediaCompletion;
pub use observe::StatusObservation;
pub use pc88_machine::{
    BasicMode, Calendar, Cpu, CpuClock, Frame, GUEST_HZ, GuestTick, Key, MemoryLocation,
    MemoryRegion, MountStatus, PCM_RATE_HZ, PcmBlock, SUBSTITUTE_KANJI, SoundChip, WatchHit,
    WatchSpace, WriteWatch,
};
pub use runtime::{
    AudioUpdate, AutomationConnection, DriveReservation, HostedSession, MediaImage, PublishedFrame,
    Runtime, RuntimeAutomation, RuntimeControl, RuntimeRequest,
};
pub use session::{Session, SessionError, SessionMode};
pub use snapshot::{MountedMedia, SessionSnapshot};

/// Encodes the guest pixels without host controls or scaling.
///
/// # Errors
/// Returns the PNG encoder error if the frame cannot be encoded.
pub fn encode_png(frame: &Frame) -> Result<Vec<u8>, png::EncodingError> {
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, frame.width as u32, frame.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&frame.to_rgb8())?;
        writer.finish()?;
    }
    Ok(png)
}
