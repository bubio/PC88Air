use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

use pc88_app::storage::{FileId, MediaLoad, MediaSource, SourceRevision, StorageError};
use pc88_d88::D88Container;
use sha2::{Digest, Sha256};

use crate::io_error;

pub fn source_revision(bytes: &[u8]) -> SourceRevision {
    SourceRevision {
        byte_len: bytes.len() as u64,
        sha256: Sha256::digest(bytes).into(),
    }
}

pub(crate) fn read(path: &Path) -> Result<MediaLoad, StorageError> {
    let canonical_path = fs::canonicalize(path).map_err(|error| io_error(path, error))?;
    let mut file = File::open(&canonical_path).map_err(|error| io_error(path, error))?;
    let metadata = file.metadata().map_err(|error| io_error(path, error))?;
    if !metadata.is_file() {
        return Err(StorageError::Invalid {
            path: path.to_owned(),
            reason: "expected a D88 file".into(),
        });
    }
    let file_id = file_identity(&file, &metadata).map_err(|error| io_error(path, error))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| io_error(path, error))?;
    let source_revision = source_revision(&bytes);
    let container = D88Container::parse(bytes).map_err(|error| StorageError::Invalid {
        path: path.to_owned(),
        reason: error.to_string(),
    })?;
    let host_write_protected = metadata.permissions().readonly()
        || !OpenOptions::new()
            .write(true)
            .open(&canonical_path)
            .is_ok_and(|probe| {
                probe
                    .metadata()
                    .and_then(|metadata| file_identity(&probe, &metadata))
                    .is_ok_and(|id| id == file_id)
            });
    Ok(MediaLoad {
        source: MediaSource {
            file_id,
            canonical_path,
            source_revision,
            host_write_protected,
        },
        container,
    })
}

#[cfg(windows)]
pub(crate) fn file_identity(file: &File, _: &Metadata) -> io::Result<FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };

    let mut info = FILE_ID_INFO::default();
    // The file handle and output buffer are valid for the duration of this call.
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if success != 0 {
        return Ok(FileId {
            volume: info.VolumeSerialNumber,
            index: u128::from_le_bytes(info.FileId.Identifier),
        });
    }
    let error = io::Error::last_os_error();
    let supports_legacy = error.raw_os_error().is_some_and(|code| {
        matches!(
            code as u32,
            ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED
        )
    });
    if !supports_legacy {
        return Err(error);
    }
    let mut legacy = BY_HANDLE_FILE_INFORMATION::default();
    // Older filesystems may expose only the 64-bit file index.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut legacy) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(FileId {
        volume: u64::from(legacy.dwVolumeSerialNumber),
        index: u128::from(legacy.nFileIndexHigh) << 32 | u128::from(legacy.nFileIndexLow),
    })
}

#[cfg(unix)]
pub(crate) fn file_identity(_: &File, metadata: &Metadata) -> io::Result<FileId> {
    use std::os::unix::fs::MetadataExt;

    Ok(FileId {
        volume: metadata.dev(),
        index: u128::from(metadata.ino()),
    })
}
