//! Persistence for private PC88Air session files.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use pc88_app::{MAX_STATE_BYTES, Session, StateError};

use crate::{FsStorage, temporary::Temporary};

impl FsStorage {
    /// Writes a local checkpoint beside the destination, then replaces it in one rename.
    /// The caller owns the choice of directory and must flush desktop disks first.
    ///
    /// # Errors
    /// Returns the capture or filesystem error without truncating the old checkpoint.
    pub fn save_state(&self, path: &Path, session: &Session) -> Result<(), StateError> {
        let bytes = session.save_state()?;
        let (temporary, mut file) = Temporary::create(path).map_err(StateError::Io)?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(StateError::Io)?;
        drop(file);
        fs::rename(&temporary.0, path).map_err(StateError::Io)
    }

    /// Reads a trusted local checkpoint against a session initialized with the current ROMs.
    ///
    /// # Errors
    /// Rejects unreadable, oversized, incompatible or stale checkpoints.
    pub fn load_state(&self, path: &Path, current: &Session) -> Result<Session, StateError> {
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(StateError::Io)?
            .take(MAX_STATE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(StateError::Io)?;
        current.load_state(&bytes, self)
    }
}
