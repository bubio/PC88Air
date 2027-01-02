//! APFS keeps the spelling a file was created with but matches NFC and NFD
//! names to the same file. A D88 opened by either spelling must be one medium
//! with one write-back lock.
#![cfg(target_os = "macos")]

use std::fs;
use std::path::PathBuf;

use pc88_app::storage::{ImageWrite, MediaStorage, WriteBack};
use pc88_storage::FsStorage;

/// "ゲーム ディスク.d88" with the voiced marks precomposed.
const NFC_NAME: &str = "\u{30b2}\u{30fc}\u{30e0} \u{30c7}\u{30a3}\u{30b9}\u{30af}.d88";
/// The same name with each voiced mark as a combining character.
const NFD_NAME: &str =
    "\u{30b1}\u{3099}\u{30fc}\u{30e0} \u{30c6}\u{3099}\u{30a3}\u{30b9}\u{30af}.d88";

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pc88air-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn lock_files(&self) -> Vec<String> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(".pc88air-") && name.ends_with(".lock"))
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn d88_image(label: u8) -> Vec<u8> {
    let mut bytes = vec![0; 0x2b0];
    bytes[0] = label;
    bytes[0x1c..0x20].copy_from_slice(&0x2b0_u32.to_le_bytes());
    bytes
}

fn replace_first_image(source: &pc88_app::storage::MediaSource, label: u8) {
    let image = d88_image(label);
    FsStorage
        .write_back(WriteBack {
            source,
            changes: &[ImageWrite {
                image_index: 0,
                dirty_generation: 1,
                bytes: &image,
            }],
            revalidate_file_id: false,
        })
        .unwrap();
}

#[test]
fn nfc_and_nfd_names_open_one_medium_with_one_lock() {
    assert_ne!(NFC_NAME, NFD_NAME);
    let fixture = Fixture::new("normalization");
    fs::write(fixture.0.join(NFD_NAME), d88_image(b'A')).unwrap();

    let composed = FsStorage.read_media(&fixture.0.join(NFC_NAME)).unwrap();
    let decomposed = FsStorage.read_media(&fixture.0.join(NFD_NAME)).unwrap();

    assert_eq!(composed.source.file_id, decomposed.source.file_id);
    assert_eq!(
        composed.source.canonical_path,
        decomposed.source.canonical_path
    );

    replace_first_image(&composed.source, b'B');
    let reread = FsStorage.read_media(&fixture.0.join(NFD_NAME)).unwrap();
    assert_eq!(
        reread.container.image_bytes(0),
        Some(d88_image(b'B').as_slice())
    );
    replace_first_image(&reread.source, b'C');

    assert_eq!(fixture.lock_files().len(), 1, "{:?}", fixture.lock_files());
    assert_eq!(fs::read(fixture.0.join(NFC_NAME)).unwrap(), d88_image(b'C'));
}
