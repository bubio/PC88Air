use crate::temporary::Temporary;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use pc88_app::storage::{FileId, ImageWrite, MediaSource, SourceRevision, StorageError, WriteBack};
use pc88_d88::D88Container;
use sha2::{Digest, Sha256};

use crate::{io_error, media::file_identity, source_revision};

pub(crate) fn replace(request: WriteBack<'_>) -> Result<MediaSource, StorageError> {
    let path = &request.source.canonical_path;
    // Keep a path lock across replacement and a file lock across hard-link aliases.
    let sidecar = lock_path(path)?;
    let _path_lock = open_lock(&sidecar).map_err(|error| io_error(&sidecar, error))?;
    let mut original = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| io_error(path, error))?;
    original.lock().map_err(|error| io_error(path, error))?;
    let metadata = original.metadata().map_err(|error| io_error(path, error))?;
    let id = file_identity(&original, &metadata).map_err(|error| io_error(path, error))?;
    if !request.revalidate_file_id && id != request.source.file_id {
        return Err(conflict(path, "D88 file identity changed"));
    }
    let bytes = read_bytes(&mut original).map_err(|error| io_error(path, error))?;
    if source_revision(&bytes) != request.source.source_revision {
        return Err(conflict(path, "D88 contents changed"));
    }
    if request.changes.is_empty() {
        if !path_matches(path, id) {
            return Err(conflict(
                path,
                "D88 destination changed during verification",
            ));
        }
        return Ok(verified_source(path, id, request.source.source_revision));
    }

    let replacement = assemble(path, bytes, request.changes)?;
    let revision = source_revision(&replacement);
    let (temporary, mut file) = Temporary::create(path).map_err(|error| io_error(path, error))?;
    file.write_all(&replacement)
        .and_then(|()| file.set_permissions(metadata.permissions()))
        .and_then(|()| file.sync_all())
        .map_err(|error| io_error(path, error))?;
    let new_id = identify(&file).map_err(|error| io_error(path, error))?;
    drop(file);
    if !path_matches(path, id) {
        return Err(conflict(path, "D88 destination changed before replacement"));
    }
    let current = read_bytes(&mut original).map_err(|error| io_error(path, error))?;
    if source_revision(&current) != request.source.source_revision {
        return Err(conflict(path, "D88 contents changed before replacement"));
    }
    if let Err(error) = fs::rename(&temporary.0, path) {
        match destination_id(path) {
            Ok(observed) if observed == id => return Err(io_error(path, error)),
            Ok(observed) if observed == new_id => {}
            Ok(_) => return Err(conflict(path, "D88 destination changed during replacement")),
            Err(_) => {
                return Err(StorageError::RevalidationRequired {
                    path: path.to_owned(),
                    reason: format!(
                        "could not verify the destination after replacement failed: {error}"
                    ),
                });
            }
        }
    }
    verify(path, new_id, revision)
}

fn lock_path(path: &Path) -> Result<PathBuf, StorageError> {
    let name = path
        .file_name()
        .ok_or_else(|| invalid(path, "missing D88 file name"))?;
    let digest = Sha256::digest(name.as_encoded_bytes());
    let mut prefix = [0; 16];
    prefix.copy_from_slice(&digest[..16]);
    let hash = u128::from_le_bytes(prefix);
    Ok(path.with_file_name(format!(".pc88air-{hash:032x}.lock")))
}

fn open_lock(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

fn read_bytes(file: &mut File) -> io::Result<Vec<u8>> {
    file.rewind()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn identify(file: &File) -> io::Result<FileId> {
    file_identity(file, &file.metadata()?)
}

fn path_matches(path: &Path, id: FileId) -> bool {
    destination_id(path).is_ok_and(|observed| observed == id)
}

fn destination_id(path: &Path) -> io::Result<FileId> {
    File::open(path).and_then(|current| identify(&current))
}

fn verify(
    path: &Path,
    expected_id: FileId,
    expected_revision: SourceRevision,
) -> Result<MediaSource, StorageError> {
    let observed = (|| {
        let mut file = File::open(path)?;
        let id = identify(&file)?;
        let bytes = read_bytes(&mut file)?;
        Ok::<_, io::Error>((id, source_revision(&bytes)))
    })()
    .map_err(|error| StorageError::RevalidationRequired {
        path: path.to_owned(),
        reason: format!("could not verify the D88 destination: {error}"),
    })?;
    if observed != (expected_id, expected_revision) {
        return Err(conflict(
            path,
            "unexpected file identity or contents after replacement",
        ));
    }
    Ok(verified_source(path, expected_id, expected_revision))
}

fn verified_source(path: &Path, file_id: FileId, source_revision: SourceRevision) -> MediaSource {
    MediaSource {
        canonical_path: path.to_owned(),
        file_id,
        source_revision,
        host_write_protected: false,
    }
}

fn assemble(
    path: &Path,
    bytes: Vec<u8>,
    changes: &[ImageWrite<'_>],
) -> Result<Vec<u8>, StorageError> {
    let mut result = Vec::with_capacity(bytes.len());
    let disk = D88Container::parse(bytes).map_err(|error| invalid(path, error.to_string()))?;
    let mut images = vec![None; disk.images().len()];
    for change in changes {
        let entry = images
            .get_mut(change.image_index)
            .ok_or_else(|| invalid(path, "D88 image index out of range"))?;
        if entry.is_some() {
            return Err(invalid(path, "duplicate replacement for a D88 image"));
        }
        if disk.images()[change.image_index].write_protected {
            return Err(invalid(path, "D88 image is write-protected"));
        }
        let replacement = D88Container::parse(change.bytes.to_vec())
            .map_err(|error| invalid(path, error.to_string()))?;
        if replacement.images().len() != 1 {
            return Err(invalid(
                path,
                "a D88 replacement must contain exactly one image",
            ));
        }
        *entry = Some(change.bytes);
    }
    for (index, entry) in images.into_iter().enumerate() {
        let bytes = entry
            .or_else(|| disk.image_bytes(index))
            .ok_or_else(|| invalid(path, "missing D88 image"))?;
        result.extend_from_slice(bytes);
    }
    Ok(result)
}

fn invalid(path: &Path, reason: impl Into<String>) -> StorageError {
    StorageError::Invalid {
        path: path.to_owned(),
        reason: reason.into(),
    }
}

fn conflict(path: &Path, reason: &str) -> StorageError {
    StorageError::Conflict {
        path: path.to_owned(),
        reason: reason.into(),
    }
}
