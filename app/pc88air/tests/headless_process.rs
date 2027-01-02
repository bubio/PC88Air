use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs, process};

use pc88_app::storage::MediaStorage;
use pc88_storage::FsStorage;
use serde_json::{Value, json};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = env::temp_dir().join(format!("pc88air-headless-process-{}", process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn out(rom: &mut Vec<u8>, port: u8, value: u8) {
    rom.extend([0x3e, value, 0xd3, port]);
}

fn disk_command(rom: &mut Vec<u8>, command: u8, args: &[u8]) {
    out(rom, 0xff, 0x0f);
    out(rom, 0xfd, command);
    out(rom, 0xff, 0x0e);
    for &byte in args {
        out(rom, 0xfd, byte);
    }
}

fn guest() -> Vec<u8> {
    let mut rom = vec![0xf3];
    out(&mut rom, 0xff, 0x99);
    // Wait for A, write and read back the first sector.
    rom.extend([0xdb, 2, 0xe6, 2, 0x20, 0xfa]);
    disk_command(&mut rom, 1, &[1, 0, 0, 1]);
    rom.extend([0x06, 0, 0x3e, 0xa5, 0xd3, 0xfd, 0x10, 0xfc]);
    disk_command(&mut rom, 2, &[1, 0, 0, 1]);
    disk_command(&mut rom, 3, &[]);
    out(&mut rom, 0xff, 0x0b);
    // Halt early if the write could not be read back.
    rom.extend([0xdb, 0xfc, 0xfe, 0xa5, 0x28, 1, 0x76]);
    out(&mut rom, 0x5c, 0);
    rom.extend([0x3e, 0xa5, 0x32, 0, 0xc0, 0x76]);
    rom
}

fn d88() -> Vec<u8> {
    let mut image = vec![0; 0x2b0 + 16 + 256];
    let size = image.len() as u32;
    image[..6].copy_from_slice(b"REPLAY");
    image[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
    image[0x20..0x24].copy_from_slice(&0x2b0u32.to_le_bytes());
    image[0x2b0..0x2b6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
    image[0x2be..0x2c0].copy_from_slice(&256u16.to_le_bytes());
    image
}

fn replay(exe: &Path, folder: &Path, clock: &str) -> Vec<Value> {
    let mut child = Command::new(exe)
        .current_dir(folder)
        .args([
            "mcp",
            "--rom-dir",
            ".",
            "--clock",
            clock,
            "--disk",
            "replay.d88",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","id":0,"method":"initialize"})
    )
    .unwrap();
    for (index, (tool, args)) in [
        ("status", json!({})),
        ("run_frames", json!({"frames":1,"screenshot":true})),
        ("key", json!({"key":"A","action":"down"})),
        ("run_frames", json!({"frames":2,"screenshot":true})),
        ("key", json!({"key":"A","action":"up"})),
        ("status", json!({})),
    ]
    .into_iter()
    .enumerate()
    {
        let row = json!({"jsonrpc":"2.0","id":index+1,"method":"tools/call","params":{"name":tool,"arguments":args}});
        writeln!(stdin, "{row}").unwrap();
    }
    drop(stdin);
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let replies: Vec<Value> = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 7);
    for (index, reply) in replies.iter().enumerate() {
        assert_eq!(reply["id"], index);
        if index != 0 {
            assert_eq!(reply["result"]["isError"], false, "{reply}");
        }
    }
    replies
}

#[test]
fn independent_stdio_processes_replay_identically_and_keep_the_source_disk() {
    let folder = Fixture::new();
    let unpacked = Path::new(env!("CARGO_BIN_EXE_pc88air"));
    let launcher = folder.0.join(unpacked.file_name().unwrap());
    fs::copy(unpacked, &launcher).unwrap();
    let disk = folder.0.join("replay.d88");
    let rom = guest();
    fs::write(folder.0.join("N88.ROM"), &rom).unwrap();
    fs::write(&disk, d88()).unwrap();
    let original = FsStorage.read_media(&disk).unwrap().source.source_revision;
    for clock in ["4mhz", "8mhz"] {
        let first = replay(&launcher, &folder.0, clock);
        assert_eq!(first, replay(&launcher, &folder.0, clock), "{clock}");
        assert_ne!(
            first[2]["result"]["content"][1],
            first[4]["result"]["content"][1]
        );
        let last: Value =
            serde_json::from_str(first[6]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(last["frames_run"], 3);
        assert_eq!(last["clock"], clock);
        assert_eq!(last["pc"], format!("{:04X}", rom.len()));
        assert_eq!(
            FsStorage.read_media(&disk).unwrap().source.source_revision,
            original
        );
    }
}
