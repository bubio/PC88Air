use std::fs;
use std::path::PathBuf;

use pc88_app::storage::{ImageWrite, MediaStorage, RomStorage, StorageError, WriteBack};
use pc88_storage::{FsStorage, source_revision};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pc88air-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn rom_selection_preserves_empty_and_short_reads_and_reports_found_errors() {
    let fixture = Fixture::new("rom");
    let cwd = fixture.0.join("current");
    let explicit = fixture.0.join("specified");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(&explicit).unwrap();
    let paths = [cwd.clone(), explicit.clone()];
    assert!(matches!(
        FsStorage.read_roms(&paths),
        Err(StorageError::MissingRom {
            name: "N88.ROM",
            ..
        })
    ));
    fs::write(cwd.join("N88.ROM"), []).unwrap();
    fs::write(explicit.join("N88.ROM"), [1, 2]).unwrap();
    fs::write(cwd.join("N88EXT2.ROM"), [7]).unwrap();
    fs::write(explicit.join("N88_2.ROM"), [8]).unwrap();
    fs::write(cwd.join("N88EXT3.ROM"), [3]).unwrap();
    fs::write(cwd.join("N88_3.ROM"), [4]).unwrap();
    let load = FsStorage.read_roms(&paths).unwrap();
    assert_eq!(load.paths[0], cwd.join("N88.ROM"));
    assert!(load.roms.n88.is_empty());
    assert!(load.roms.disk_rom.is_empty());
    assert!(load.roms.font.is_empty());
    assert_eq!(load.roms.extensions[2], [7]);
    assert_eq!(load.roms.extensions[3], [4]);
    assert_eq!(
        FsStorage
            .read_roms(std::slice::from_ref(&explicit))
            .unwrap()
            .roms
            .n88,
        [1, 2]
    );
    fs::create_dir(cwd.join("DISK.ROM")).unwrap();
    assert!(
        matches!(FsStorage.read_roms(&paths), Err(StorageError::Io { path, .. }) if path == cwd.join("DISK.ROM"))
    );
}

fn wav(channels: u16, bits: u16, samples: &[u8]) -> Vec<u8> {
    let rate = 22_050u32;
    let align = channels * bits / 8;
    let mut bytes = b"RIFF\0\0\0\0WAVEJUNK\x01\0\0\0\x17\0fmt \x10\0\0\0".to_vec();
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(channels.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * u32::from(align)).to_le_bytes());
    bytes.extend(align.to_le_bytes());
    bytes.extend(bits.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend((samples.len() as u32).to_le_bytes());
    bytes.extend(samples);
    if samples.len() & 1 != 0 {
        bytes.push(0);
    }
    let length = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&length.to_le_bytes());
    bytes
}

#[test]
fn rhythm_prefers_valid_overrides_and_reports_only_invalid_files() {
    let fixture = Fixture::new("rhythm");
    fs::write(fixture.0.join("2608_BD.WAV"), wav(1, 8, &[0, 128, 255])).unwrap();
    fs::write(
        fixture.0.join("2608_SD.WAV"),
        wav(2, 16, &[0, 128, 255, 127]),
    )
    .unwrap();
    fs::write(fixture.0.join("2608_TOP.WAV"), wav(2, 16, &[0, 128, 255])).unwrap();
    let loaded = FsStorage.read_rhythm(&fixture.0);
    assert_eq!(loaded.samples.len(), 6);
    assert_eq!(loaded.samples[0].rate.get(), 22_050);
    assert_eq!(
        *loaded.samples[0].samples,
        [[i16::MIN; 2], [0; 2], [32_512; 2]]
    );
    assert_eq!(*loaded.samples[1].samples, [[i16::MIN, i16::MAX]]);
    let defaults = FsStorage.read_rhythm(&Fixture::new("defaults").0);
    assert!(defaults.diagnostics.is_empty());
    assert_eq!(defaults.samples.len(), 6);
    for (index, sample) in defaults.samples.iter().enumerate() {
        assert_eq!(sample.voice, pc88_machine::RhythmVoice::ALL[index]);
        assert_eq!(sample.rate.get(), 44_100);
        assert!(sample.samples.iter().any(|frame| *frame != [0, 0]));
        if index >= 2 {
            assert_eq!(loaded.samples[index].samples, sample.samples);
        }
    }
    assert_eq!(loaded.diagnostics.len(), 1);
    assert_eq!(loaded.diagnostics[0].path, fixture.0.join("2608_TOP.WAV"));
}

#[test]
fn d88_aliases_have_the_same_identity_and_source_revision() {
    let fixture = Fixture::new("media");
    let first = fixture.0.join("original disk.d88");
    let alias = fixture.0.join("alias.d88");
    let mut bytes = vec![0; 0x2b0];
    bytes[0x1c..0x20].copy_from_slice(&0x2b0_u32.to_le_bytes());
    fs::write(&first, &bytes).unwrap();
    fs::hard_link(&first, &alias).unwrap();
    let original = FsStorage.read_media(&first).unwrap();
    let linked = FsStorage.read_media(&alias).unwrap();
    assert_eq!(original.source.file_id, linked.source.file_id);
    assert_eq!(original.source.source_revision, source_revision(&bytes));
    assert_eq!(
        original.source.source_revision,
        linked.source.source_revision
    );
    assert!(!original.source.host_write_protected);
    assert_eq!(
        FsStorage
            .write_back(WriteBack {
                source: &original.source,
                changes: &[],
                revalidate_file_id: false,
            })
            .unwrap(),
        original.source
    );
    assert_eq!(fs::read(&first).unwrap(), bytes);
    fs::write(&first, "invalid D88").unwrap();
    assert!(matches!(
        FsStorage.read_media(&alias),
        Err(StorageError::Invalid { .. })
    ));
}

fn d88_image(label: u8) -> Vec<u8> {
    let mut bytes = vec![0; 0x2b0];
    bytes[0] = label;
    bytes[0x1c..0x20].copy_from_slice(&0x2b0_u32.to_le_bytes());
    bytes
}

#[test]
fn write_back_replaces_one_image_and_returns_the_verified_destination() {
    let fixture = Fixture::new("replace");
    let path = fixture.0.join("two images.d88");
    let untouched = d88_image(b'B');
    fs::write(&path, [d88_image(b'A'), untouched.clone()].concat()).unwrap();
    let starting = FsStorage.read_media(&path).unwrap();
    let replacement = d88_image(b'C');
    let saved = FsStorage
        .write_back(WriteBack {
            source: &starting.source,
            changes: &[ImageWrite {
                image_index: 0,
                dirty_generation: 1,
                bytes: &replacement,
            }],
            revalidate_file_id: false,
        })
        .unwrap();
    let final_disk = FsStorage.read_media(&path).unwrap();
    assert_eq!(
        final_disk.container.image_bytes(0),
        Some(replacement.as_slice())
    );
    assert_eq!(
        final_disk.container.image_bytes(1),
        Some(untouched.as_slice())
    );
    assert_eq!(saved, final_disk.source);
    assert_ne!(saved.file_id, starting.source.file_id);
}

#[test]
fn retry_requires_original_content_but_can_adopt_a_new_file_id() {
    let fixture = Fixture::new("recover");
    let path = fixture.0.join("game.d88");
    let restore = fixture.0.join("restore.d88");
    let bytes = [d88_image(b'A'), d88_image(b'B')].concat();
    fs::write(&path, &bytes).unwrap();
    let initial = FsStorage.read_media(&path).unwrap().source;
    let replacement = d88_image(b'C');
    let change = [ImageWrite {
        image_index: 0,
        dirty_generation: 1,
        bytes: &replacement,
    }];
    let request = |revalidate_file_id| WriteBack {
        source: &initial,
        changes: &change,
        revalidate_file_id,
    };

    let external = [d88_image(b'A'), d88_image(b'X')].concat();
    fs::write(&path, &external).unwrap();
    assert!(matches!(
        FsStorage.write_back(request(false)),
        Err(StorageError::Conflict { .. })
    ));
    assert!(matches!(
        FsStorage.write_back(request(true)),
        Err(StorageError::Conflict { .. })
    ));
    assert_eq!(fs::read(&path).unwrap(), external);

    fs::write(&restore, &bytes).unwrap();
    fs::rename(&restore, &path).unwrap();
    assert!(matches!(
        FsStorage.write_back(request(false)),
        Err(StorageError::Conflict { .. })
    ));
    let saved = FsStorage.write_back(request(true)).unwrap();
    assert_eq!(saved, FsStorage.read_media(&path).unwrap().source);
    assert_eq!(
        fs::read(path).unwrap(),
        [replacement, d88_image(b'B')].concat()
    );
}

#[test]
fn cooperating_writers_cannot_both_replace_the_same_source_revision() {
    use std::sync::Barrier;
    use std::thread;

    let fixture = Fixture::new("concurrent");
    let path = fixture.0.join("shared.d88");
    fs::write(&path, d88_image(b'A')).unwrap();
    let source = FsStorage.read_media(&path).unwrap().source;
    let barrier = Barrier::new(2);
    let outputs = thread::scope(|scope| {
        (*b"BC")
            .map(|label| {
                let source = &source;
                let barrier = &barrier;
                scope.spawn(move || {
                    let image = d88_image(label);
                    barrier.wait();
                    FsStorage.write_back(WriteBack {
                        source,
                        changes: &[ImageWrite {
                            image_index: 0,
                            dirty_generation: 1,
                            bytes: &image,
                        }],
                        revalidate_file_id: false,
                    })
                })
            })
            .map(|thread| thread.join().unwrap())
    });
    assert_eq!(outputs.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(
        outputs
            .iter()
            .any(|result| matches!(result, Err(StorageError::Conflict { .. })))
    );
    let final_source = FsStorage.read_media(&path).unwrap().source;
    assert_eq!(outputs.into_iter().find_map(Result::ok), Some(final_source));
}
