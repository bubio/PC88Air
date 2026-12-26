//! Local, trusted session checkpoints. The checksum detects damage, not forgery.
//! Bump VERSION whenever a persisted field, enum order or interpretation changes.

use std::fmt;
use std::io::{Read, Write};

use flate2::{Compression, bufread::ZlibDecoder, write::ZlibEncoder};
use sha2::{Digest, Sha256};

use crate::storage::{MediaStorage, StorageError};
use crate::{Session, SessionMode};

const MAGIC: &[u8; 4] = b"P88S";
const VERSION: u32 = 1;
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
        let raw = bincode::encode_to_vec(self, config())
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
        if version != VERSION {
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
        let (mut next, used): (Self, _) =
            bincode::decode_from_slice(&raw, config()).map_err(|_| StateError::Corrupt)?;
        if used != raw.len() {
            return Err(StateError::Corrupt);
        }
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
