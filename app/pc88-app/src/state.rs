//! Local, trusted session checkpoints. The checksum detects damage, not forgery.
//! Bump VERSION whenever a persisted field, enum order or interpretation changes.

use std::fmt;
use std::io::{Read, Write};

use flate2::{Compression, bufread::ZlibDecoder, write::ZlibEncoder};
use sha2::{Digest, Sha256};

use crate::storage::{MediaStorage, StorageError};
use crate::{Session, SessionMode};

const MAGIC: &[u8; 4] = b"P88S";
/// Version 1 lacks the machine's `Additions`, which follow the session since.
const VERSION: u32 = 2;
const HEADER: usize = 4 + 4 + 32;
/// Maximum file size, including the version and digest.
pub const MAX_STATE_BYTES: usize = 64 << 20;
const MAX_RAW: usize = 128 << 20;

#[derive(Debug)]
pub enum StateError {
    Busy,
    Version(u32),
    Corrupt,
    TooLarge,
    RomMismatch,
    Media(StorageError),
    Encode(String),
    Io(std::io::Error),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("disk operation in progress"),
            Self::Version(v) => write!(f, "unsupported save state version {v}"),
            Self::Corrupt => f.write_str("invalid or damaged save state"),
            Self::TooLarge => f.write_str("save state exceeds the size limit"),
            Self::RomMismatch => f.write_str("save state requires different ROMs"),
            Self::Media(e) => e.fmt(f),
            Self::Encode(e) => f.write_str(e),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for StateError {}

fn config() -> impl bincode::config::Config {
    bincode::config::standard()
        .with_little_endian()
        .with_limit::<MAX_RAW>()
}

impl Session {
    fn check_boundary(&self) -> Result<(), StateError> {
        // Host requests and their completion channels cannot cross a checkpoint.
        if self.drive_reservations.contains(&true) || self.pending_media.iter().any(Option::is_some)
        {
            return Err(StateError::Busy);
        }
        Ok(())
    }

    /// Captures a session between operations without running the guest or flushing disks.
    /// The result contains private ROM, sample and disk data. Keep it local.
    ///
    /// # Errors
    /// Reports outstanding media operations, encoding failures or oversized states.
    pub fn save_state(&self) -> Result<Vec<u8>, StateError> {
        self.check_boundary()?;
        let raw = bincode::encode_to_vec((self, self.machine.additions()), config())
            .map_err(|e| StateError::Encode(e.to_string()))?;
        if raw.len() > MAX_RAW {
            return Err(StateError::TooLarge);
        }
        let mut data = Vec::with_capacity(HEADER);
        data.extend_from_slice(MAGIC);
        data.extend_from_slice(&VERSION.to_le_bytes());
        data.resize(HEADER, 0);
        let mut encoder = ZlibEncoder::new(data, Compression::fast());
        encoder.write_all(&raw).map_err(StateError::Io)?;
        let mut data = encoder.finish().map_err(StateError::Io)?;
        let hash = Sha256::digest(&data[HEADER..]);
        data[8..HEADER].copy_from_slice(&hash);
        if data.len() > MAX_STATE_BYTES {
            return Err(StateError::TooLarge);
        }
        Ok(data)
    }

    /// Builds a separate session from a trusted local checkpoint, using the current
    /// session as the ROM reference. Never writes media or modifies the caller.
    ///
    /// # Errors
    /// Rejects incompatible, corrupt or stale checkpoints and pending media operations.
    pub fn load_state(&self, data: &[u8], storage: &impl MediaStorage) -> Result<Self, StateError> {
        self.check_boundary()?;
        if data.len() > MAX_STATE_BYTES {
            return Err(StateError::TooLarge);
        }
        let (header, body) = data.split_at_checked(HEADER).ok_or(StateError::Corrupt)?;
        if &header[..4] != MAGIC {
            return Err(StateError::Corrupt);
        }
        let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
        if !(1..=VERSION).contains(&version) {
            return Err(StateError::Version(version));
        }
        if Sha256::digest(body)[..] != header[8..] {
            return Err(StateError::Corrupt);
        }
        let mut decoder = ZlibDecoder::new(body);
        let mut raw = Vec::new();
        decoder
            .by_ref()
            .take(MAX_RAW as u64 + 1)
            .read_to_end(&mut raw)
            .map_err(|_| StateError::Corrupt)?;
        if raw.len() > MAX_RAW {
            return Err(StateError::TooLarge);
        }
        if decoder.total_in() != body.len() as u64 {
            return Err(StateError::Corrupt);
        }
        let (mut next, mut used): (Self, _) =
            bincode::decode_from_slice(&raw, config()).map_err(|_| StateError::Corrupt)?;
        let additions = if version == 1 {
            None
        } else {
            let (additions, length) = bincode::decode_from_slice(&raw[used..], config())
                .map_err(|_| StateError::Corrupt)?;
            used += length;
            Some(additions)
        };
        if used != raw.len() {
            return Err(StateError::Corrupt);
        }
        next.machine.restore_additions(additions);
        next.check_boundary()?;
        if next.machine.roms() != self.machine.roms() {
            return Err(StateError::RomMismatch);
        }
        // Older checkpoints include clean disks that were already ejected.
        next.sources.compact(next.machine.media_mut());
        for entry in &next.sources.files {
            let path = &entry.source.canonical_path;
            let found = storage.read_media(path).map_err(StateError::Media)?;
            if found.source != entry.source {
                return Err(StateError::Media(StorageError::Conflict {
                    path: path.clone(),
                    reason: "D88 changed since the checkpoint".into(),
                }));
            }
        }
        if next.mode == SessionMode::Closing {
            next.mode = next.before_close.take().ok_or(StateError::Corrupt)?;
        }
        if next.mode != SessionMode::Headless {
            next.machine.release_keys();
        }
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{MediaLoad, MediaSource, WriteBack};
    use crate::{BootConfig, Frame};
    use pc88_machine::RomSet;

    struct NoFiles;

    impl MediaStorage for NoFiles {
        fn read_media(&self, _: &std::path::Path) -> Result<MediaLoad, StorageError> {
            unreachable!("no disk is mounted")
        }

        fn write_back(&self, _: WriteBack<'_>) -> Result<MediaSource, StorageError> {
            unreachable!("no disk is mounted")
        }
    }

    /// A monochrome screen of reversed rows on a blue background. The second
    /// row ends the display.
    fn session() -> Session {
        let roms = RomSet {
            n88: vec![0xf3, 0x76],
            ..RomSet::default()
        };
        let mut session = Session::new(
            BootConfig::default(),
            SessionMode::Headless,
            roms,
            Default::default(),
        );
        let machine = &mut session.machine;
        for row in 0..25 {
            let pairs = [0, 4, 0x60, if row == 1 { 2 } else { 0 }];
            for (address, byte) in (0xf000 + row * 84 + 80..).zip(pairs) {
                machine.write_main_memory(address, byte);
            }
        }
        let [low, high] = (25_u16 * 84 - 1).to_le_bytes();
        for (port, value) in [
            (0x30, 1),
            (0x31, 0x09),
            (0x52, 0x10),
            (0x51, 0),
            (0x50, 78),
            (0x50, 24),
            (0x50, 15),
            (0x50, 0x40),
            (0x50, 1),
            (0x64, 0),
            (0x64, 0xf0),
            (0x65, low),
            (0x65, 0x80 | high),
            (0x68, 4),
            (0x51, 0x20),
        ] {
            machine.write_main_port(port, value);
        }
        machine.run_frames(2, |_| {}).unwrap();
        session
    }

    fn next_frame(session: &mut Session) -> Frame {
        session.machine.run_frames(1, |_| {}).unwrap();
        session.machine.latest_frame().unwrap().clone()
    }

    /// The same state as version 1 wrote it.
    fn as_version_1(state: &[u8], session: &Session) -> Vec<u8> {
        let mut raw = Vec::new();
        ZlibDecoder::new(&state[HEADER..])
            .read_to_end(&mut raw)
            .unwrap();
        let additions = bincode::encode_to_vec(session.machine.additions(), config()).unwrap();
        assert!(raw.ends_with(&additions));
        raw.truncate(raw.len() - additions.len());
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&raw).unwrap();
        let body = encoder.finish().unwrap();
        [
            &MAGIC[..],
            &1_u32.to_le_bytes(),
            &Sha256::digest(&body),
            &body,
        ]
        .concat()
    }

    #[test]
    fn the_background_and_the_end_of_the_display_survive_a_checkpoint() {
        let mut live = session();
        let state = live.save_state().unwrap();
        let mut restored = live.load_state(&state, &NoFiles).unwrap();
        let expected = next_frame(&mut live);
        assert_eq!(expected.pixels[expected.width * 399], 0x0000ff);
        assert_eq!(next_frame(&mut restored), expected);
        assert_eq!(restored.save_state().unwrap(), live.save_state().unwrap());
    }

    #[test]
    fn a_state_of_version_1_keeps_the_one_background_it_has() {
        let mut live = session();
        for (port, value) in [(0x32, 0x20), (0x54, 0xb8), (0x54, 0xc0), (0x32, 0)] {
            live.machine.write_main_port(port, value);
        }
        let old = as_version_1(&live.save_state().unwrap(), &live);
        let mut restored = live.load_state(&old, &NoFiles).unwrap();
        // The version saved red, set in analog mode, for both modes.
        for port32 in [0, 0x20] {
            restored.machine.write_main_port(0x32, port32);
            next_frame(&mut restored);
            let frame = next_frame(&mut restored);
            assert_eq!(frame.pixels[frame.width * 399], 0xff0000);
        }
        // Bytes that a version does not have are damage.
        let mut mixed = live.save_state().unwrap();
        mixed[4] = 1;
        assert!(matches!(
            live.load_state(&mixed, &NoFiles),
            Err(StateError::Corrupt)
        ));
        let mut short = old;
        short[4] = 2;
        assert!(matches!(
            live.load_state(&short, &NoFiles),
            Err(StateError::Corrupt)
        ));
    }
}
