//! Session checkpoints as files: replacement, leftovers and the size limit.

use std::fs::{self, File};
use std::path::PathBuf;

use pc88_app::{BootConfig, MAX_STATE_BYTES, Session, SessionMode, StateError};
use pc88_machine::{DiskMedia, RomSet};
use pc88_storage::FsStorage;

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pc88air-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn session() -> Session {
    let roms = RomSet {
        n88: vec![0x76],
        ..RomSet::default()
    };
    Session::new(
        BootConfig::default(),
        SessionMode::Headless,
        roms,
        DiskMedia::default(),
    )
}

#[test]
fn a_save_replaces_the_old_file_and_leaves_nothing_else_behind() {
    let fixture = Fixture::new("state-save");
    let path = fixture.0.join("slot.p88s");
    fs::write(&path, "an older save").unwrap();
    let mut live = session();
    live.explicit_frame().unwrap();
    FsStorage.save_state(&path, &live).unwrap();
    assert_eq!(fs::read(&path).unwrap(), live.save_state().unwrap());
    let restored = FsStorage.load_state(&path, &session()).unwrap();
    assert_eq!(restored.snapshot(), live.snapshot());
    assert_eq!(fixture.names(), ["slot.p88s"]);
}

#[test]
fn a_failed_save_removes_its_temporary_file() {
    let fixture = Fixture::new("state-failure");
    // A directory that is not empty cannot be replaced by a file.
    let path = fixture.0.join("slot.p88s");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("inside"), []).unwrap();
    assert!(matches!(
        FsStorage.save_state(&path, &session()),
        Err(StateError::Io(_))
    ));
    assert_eq!(fixture.names(), ["slot.p88s"]);

    let missing = fixture.0.join("missing").join("slot.p88s");
    assert!(matches!(
        FsStorage.save_state(&missing, &session()),
        Err(StateError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound
    ));
}

/// A crash can leave a temporary file that a later process with the same ID
/// runs into.
#[test]
fn a_save_steps_around_leftover_temporary_files() {
    let fixture = Fixture::new("state-leftover");
    let leftovers: Vec<_> = (0..16)
        .map(|sequence| {
            let name = format!(".pc88air-{}-{sequence}.tmp", std::process::id());
            fixture.0.join(name)
        })
        .collect();
    for path in &leftovers {
        fs::write(path, "leftover").unwrap();
    }
    let path = fixture.0.join("slot.p88s");
    FsStorage.save_state(&path, &session()).unwrap();
    assert!(FsStorage.load_state(&path, &session()).is_ok());
    for path in &leftovers {
        assert_eq!(fs::read(path).unwrap(), b"leftover");
    }
}

#[test]
fn a_file_one_byte_over_the_limit_is_too_large() {
    let fixture = Fixture::new("state-limit");
    let path = fixture.0.join("slot.p88s");
    let file = File::create(&path).unwrap();
    let limit = MAX_STATE_BYTES as u64;
    file.set_len(limit + 1).unwrap();
    assert!(matches!(
        FsStorage.load_state(&path, &session()),
        Err(StateError::TooLarge)
    ));
    file.set_len(limit).unwrap();
    assert!(matches!(
        FsStorage.load_state(&path, &session()),
        Err(StateError::Corrupt)
    ));
}
