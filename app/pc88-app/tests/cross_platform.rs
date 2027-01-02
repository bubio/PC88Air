//! Windows and macOS must replay the synthetic assets to the same bytes.
//!
//! The expected digests live in `fixtures/cross_platform.json` and are only
//! rewritten when `PC88AIR_UPDATE_FIXTURES=1`; every other run compares.

mod support;

use std::{fs, path::Path};

use pc88_app::CpuClock;
use sha2::{Digest, Sha256};
use support::{Assets, replay};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/cross_platform.json"
);

fn sha256(bytes: impl IntoIterator<Item = u8>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes.into_iter().collect::<Vec<_>>());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Final frame, every unconverted guest PCM sample, and the medium's sector
/// and generation at each boundary.
fn digests(clock: CpuClock, name: &str) -> [(&'static str, String); 3] {
    let assets = Assets::new(name);
    let observations = replay(&assets, clock, 59, false);
    let last = observations
        .last()
        .expect("replay returns three boundaries");
    let frame = (last.frame.width as u32)
        .to_le_bytes()
        .into_iter()
        .chain((last.frame.height as u32).to_le_bytes())
        .chain(last.frame.to_rgb8());
    let pcm = observations
        .iter()
        .flat_map(|observation| &observation.pcm.samples)
        .flatten()
        .flat_map(|sample| sample.to_le_bytes());
    // Headless sessions never write back, so the guest's view of the medium
    // at each boundary is what the replay produced.
    assert_eq!(
        last.sector, [0xa5; 256],
        "the second write reached the medium"
    );
    let media = observations.iter().flat_map(|observation| {
        observation
            .medium_generation
            .to_le_bytes()
            .into_iter()
            .chain(observation.sector.iter().copied())
    });
    [
        ("frame", sha256(frame)),
        ("pcm", sha256(pcm)),
        ("media", sha256(media)),
    ]
}

fn render() -> String {
    let clocks = [
        ("mhz4", CpuClock::Mhz4, "cross-platform-4"),
        ("mhz8", CpuClock::Mhz8, "cross-platform-8"),
    ];
    let entries: Vec<_> = clocks
        .into_iter()
        .map(|(label, clock, name)| {
            let fields: Vec<_> = digests(clock, name)
                .iter()
                .map(|(field, digest)| format!("    \"{field}\": \"{digest}\""))
                .collect();
            format!("  \"{label}\": {{\n{}\n  }}", fields.join(",\n"))
        })
        .collect();
    format!("{{\n{}\n}}\n", entries.join(",\n"))
}

#[test]
fn synthetic_replay_matches_the_shared_expected_digests() {
    let actual = render();
    let fixture = Path::new(FIXTURE);
    if std::env::var_os("PC88AIR_UPDATE_FIXTURES").is_some_and(|value| value == "1") {
        fs::write(fixture, &actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(fixture)
        .unwrap_or_else(|error| panic!("{}: {error}", fixture.display()));
    assert_eq!(
        actual.replace("\r\n", "\n"),
        expected.replace("\r\n", "\n"),
        "the replay differs from {}",
        fixture.display()
    );
}
