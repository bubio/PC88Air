use std::{env, fs, path::PathBuf, process, slice};

use pc88_app::{BootConfig, Launch, Session, SessionMode, open_session};
use pc88_mcp::Handler;
use pc88_storage::FsStorage;
use serde_json::{Value, json};

/// Writes 41H to 9000H and 42H to 9001H, sounds SSG tone A, then halts.
const PROGRAM: [u8; 35] = [
    0xf3, // DI
    0x3e, 0x41, 0x32, 0x00, 0x90, // LD (9000H),41H
    0x3e, 0x42, 0x32, 0x01, 0x90, // 0006: LD A,42H / 0008: LD (9001H),A
    0x3e, 0x07, 0xd3, 0x44, 0x3e, 0x3e, 0xd3, 0x45, // mixer: tone A only
    0x3e, 0x08, 0xd3, 0x44, 0x3e, 0x0f, 0xd3, 0x45, // volume A: 15
    0x3e, 0x00, 0xd3, 0x44, 0x3e, 0x80, 0xd3, 0x45, // period A: 80H
];

struct Assets(PathBuf);

impl Assets {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("pc88air-debugging-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        let mut rom = PROGRAM.to_vec();
        rom.push(0x76); // HALT
        fs::write(path.join("N88.ROM"), rom).unwrap();
        Self(path)
    }

    fn session(&self) -> Session {
        let launch = Launch {
            rom_directories: slice::from_ref(&self.0),
            rhythm_directory: &self.0,
            config: BootConfig::default(),
            mode: SessionMode::Headless,
            disks: [None, None],
            calendar: None,
        };
        open_session(&FsStorage, &FsStorage, launch)
            .unwrap()
            .session
    }
}

impl Drop for Assets {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn call(handler: &mut Handler<'_, FsStorage>, name: &str, arguments: Value) -> Value {
    let input = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    handler.handle(input.to_string().as_bytes()).unwrap()["result"].clone()
}

fn first_text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

fn frames_run(handler: &mut Handler<'_, FsStorage>) -> u64 {
    let status: Value =
        serde_json::from_str(first_text(&call(handler, "status", json!({})))).unwrap();
    status["frames_run"].as_u64().unwrap()
}

#[test]
fn read_memory_dumps_cpu_and_physical_memory_without_running() {
    let assets = Assets::new("read");
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    call(&mut handler, "run_frames", json!({"frames":1}));
    let cpu = call(
        &mut handler,
        "read_memory",
        json!({"address":"9000H","length":2}),
    );
    assert_eq!(
        first_text(&cpu),
        "9000  41 42                                            AB"
    );
    let ram = call(
        &mut handler,
        "read_memory",
        json!({"address":"0x9000","length":1,"space":"ram"}),
    );
    assert_eq!(first_text(&ram), format!("9000  {:<47}  A", "41"));
    assert_eq!(frames_run(&mut handler), 1);

    let past = call(
        &mut handler,
        "read_memory",
        json!({"address":0x4000,"space":"gvram-blue"}),
    );
    assert_eq!(past["isError"], true);
    assert_eq!(first_text(&past), "gvram-blue offsets run 0-3FFF.");
    let sub = call(
        &mut handler,
        "read_memory",
        json!({"address":0,"cpu":"sub"}),
    );
    assert_eq!(first_text(&sub), "This machine has no sub CPU.");
}

#[test]
fn a_watch_stops_run_frames_at_the_first_write_and_can_be_removed() {
    let assets = Assets::new("watch");
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    let added = call(&mut handler, "watch_add", json!({"address":"9001H"}));
    assert_eq!(first_text(&added), "Added watch 1 (cpu 9001).");
    let ran = call(&mut handler, "run_frames", json!({"frames":10}));
    assert_eq!(ran["isError"], false);
    let line = first_text(&ran);
    assert!(
        line.starts_with("Ran 0 frame(s). Stopped by watch 1 (cpu 9001): 9001, PC=0008 wrote 42 ("),
        "{line}"
    );
    assert!(
        line.ends_with("-> 42) at frame 0, T=88. Main PC=000B."),
        "{line}"
    );

    let status: Value =
        serde_json::from_str(first_text(&call(&mut handler, "status", json!({})))).unwrap();
    assert_eq!(status["watches"], 1);
    assert_eq!(
        first_text(&call(&mut handler, "watch_list", json!({}))),
        "1 (cpu 9001)"
    );
    let missing = call(&mut handler, "watch_remove", json!({"id":"9"}));
    assert_eq!(
        (missing["isError"].clone(), first_text(&missing)),
        (json!(true), "No watch 9.")
    );
    let removed = call(&mut handler, "watch_remove", json!({"all":true}));
    assert_eq!(first_text(&removed), "0 watch(es) left.");
    let ran = call(&mut handler, "run_frames", json!({"frames":2}));
    assert_eq!(first_text(&ran), "Ran 2 frame(s).");
}

#[test]
fn watch_add_rejects_a_range_past_its_space() {
    let assets = Assets::new("range");
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    let past = call(
        &mut handler,
        "watch_add",
        json!({"address":"0FFFH","length":2,"space":"tvram"}),
    );
    assert_eq!(first_text(&past), "Offsets run 0-FFF.");
}

fn capture(handler: &mut Handler<'_, FsStorage>, frames: u32, path: &PathBuf) -> Vec<u8> {
    let result = call(
        handler,
        "capture_audio",
        json!({"frames":frames,"path":path.to_str().unwrap()}),
    );
    assert_eq!(result["isError"], false, "{result}");
    fs::read(path).unwrap()
}

#[test]
fn capture_audio_records_the_guest_mix_and_joins_without_gaps() {
    let assets = Assets::new("audio");
    let whole = assets.0.join("whole.wav");
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    let result = call(
        &mut handler,
        "capture_audio",
        json!({"frames":60,"path":whole.to_str().unwrap(),"audio":true}),
    );
    let report = first_text(&result);
    assert!(report.starts_with("Captured 60 frame(s), "), "{report}");
    assert!(report.contains("Frames 0-60, "), "{report}");
    assert!(!report.contains("Overall: peak silent"), "{report}");
    assert_eq!(result["content"][1]["mimeType"], "audio/wav");
    let whole = fs::read(&whole).unwrap();

    let parts = Assets::new("audio-parts");
    let mut session = parts.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&parts.0));
    let first = capture(&mut handler, 25, &parts.0.join("a.wav"));
    let second = capture(&mut handler, 35, &parts.0.join("b.wav"));
    let joined = [&first[44..], &second[44..]].concat();
    assert_eq!(joined, whole[44..]);
}

#[test]
fn wait_for_matches_a_region_hash_and_reports_giving_up_with_its_content() {
    let assets = Assets::new("wait");
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    let region = json!({"x":64,"y":28,"width":288,"height":256});
    let settled = call(
        &mut handler,
        "wait_for",
        json!({"stable_frames":5,"region":region}),
    );
    let report = first_text(&settled);
    assert!(report.starts_with("The screen settled"), "{report}");
    let hash = report
        .split(" hash ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .unwrap()
        .to_owned();
    let matched = call(
        &mut handler,
        "wait_for",
        json!({"hash":hash,"region":region}),
    );
    assert!(
        first_text(&matched).starts_with("Matched hash "),
        "{matched}"
    );

    let gave_up = call(
        &mut handler,
        "wait_for",
        json!({"changed":true,"max_frames":3,"screenshot":true}),
    );
    assert_eq!(gave_up["isError"], true);
    assert!(
        first_text(&gave_up)
            .starts_with("Gave up after 3 frame(s) waiting for the screen to change.")
    );
    assert_eq!(gave_up["content"][1]["mimeType"], "image/png");

    let both = call(&mut handler, "wait_for", json!({"text":"A","changed":true}));
    assert_eq!(
        first_text(&both),
        "Give exactly one of text, stable_frames, changed or hash."
    );
}

#[test]
fn run_sequence_returns_each_screenshot_with_its_frame() {
    let assets = Assets::new("sequence");
    let audio = assets.0.join("sequence.wav");
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    let result = call(
        &mut handler,
        "run_sequence",
        json!({
            "steps":[
                {"run":5},
                {"screenshot":true,"label":"title"},
                {"key":"z","frames":2},
                {"key":"right","action":"down"},
                {"run":3},
                {"key":"right","action":"up"},
                {"screenshot":true},
            ],
            "audio_path":audio.to_str().unwrap(),
        }),
    );
    assert_eq!(result["isError"], false, "{result}");
    let summary: Value = serde_json::from_str(first_text(&result)).unwrap();
    assert_eq!(
        summary["screenshots"],
        json!([
            {"step":1,"label":"title","frame":5},
            {"step":6,"label":null,"frame":12},
        ])
    );
    assert_eq!(
        (summary["start_frame"].clone(), summary["end_frame"].clone()),
        (json!(0), json!(12))
    );
    assert_eq!(result["content"].as_array().unwrap().len(), 3);
    // 12 frames of 48 kHz stereo, 4 bytes a sample.
    let wav = fs::read(&audio).unwrap();
    assert!((wav.len() - 44) / 4 > 9000, "{}", wav.len());
}

#[test]
fn run_sequence_checks_every_step_before_running_any() {
    let assets = Assets::new("sequence-check");
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    let result = call(
        &mut handler,
        "run_sequence",
        json!({"steps":[{"run":5},{"key":"nosuchkey"}]}),
    );
    assert_eq!(result["isError"], true);
    assert_eq!(first_text(&result), "steps[1]: Unknown key nosuchkey.");
    assert_eq!(frames_run(&mut handler), 0);
}

fn write_disk(path: &PathBuf, name: &[u8], marker: u8) {
    let mut image = vec![0; 0x2b0 + 16 + 256];
    let len = image.len() as u32;
    image[..name.len()].copy_from_slice(name);
    image[0x1c..0x20].copy_from_slice(&len.to_le_bytes());
    image[0x20..0x24].copy_from_slice(&0x2b0u32.to_le_bytes());
    image[0x2b0..0x2b6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
    image[0x2be..0x2c0].copy_from_slice(&256u16.to_le_bytes());
    image[0x2c0] = marker;
    fs::write(path, image).unwrap();
}

#[test]
fn a_named_checkpoint_restores_the_frame_and_keeps_watches() {
    let assets = Assets::new("checkpoint");
    let disk = assets.0.join("game.d88");
    write_disk(&disk, b"GAME", 1);
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    call(
        &mut handler,
        "mount_disk",
        json!({"drive":1,"path":disk.to_str().unwrap()}),
    );
    call(&mut handler, "run_frames", json!({"frames":5}));
    let saved = call(&mut handler, "save_state", json!({"name":"boss"}));
    assert_eq!(
        first_text(&saved),
        "Saved checkpoint boss.\nFrame 5, n88-v2 4mhz; drive 1: GAME (game.d88 image 0), drive 2: empty."
    );
    call(&mut handler, "watch_add", json!({"address":"0C000H"}));
    call(&mut handler, "run_frames", json!({"frames":20}));
    let loaded = call(&mut handler, "load_state", json!({"name":"boss"}));
    assert_eq!(loaded["isError"], false, "{loaded}");
    assert!(first_text(&loaded).starts_with("Loaded checkpoint boss.\nFrame 5, "));
    assert_eq!(frames_run(&mut handler), 5);
    assert_eq!(
        first_text(&call(&mut handler, "watch_list", json!({}))),
        "1 (cpu C000)"
    );
    let missing = call(&mut handler, "load_state", json!({"name":"ending"}));
    assert_eq!(first_text(&missing), "No checkpoint ending.");
}

#[test]
fn load_state_refuses_a_disk_rebuilt_since_the_save() {
    let assets = Assets::new("rebuilt");
    let disk = assets.0.join("game.d88");
    let state = assets.0.join("scene.p88s");
    write_disk(&disk, b"GAME", 1);
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    call(
        &mut handler,
        "mount_disk",
        json!({"drive":1,"path":disk.to_str().unwrap()}),
    );
    let saved = call(
        &mut handler,
        "save_state",
        json!({"path":state.to_str().unwrap()}),
    );
    assert_eq!(saved["isError"], false, "{saved}");
    call(&mut handler, "run_frames", json!({"frames":3}));
    write_disk(&disk, b"GAME", 2);
    let loaded = call(
        &mut handler,
        "load_state",
        json!({"path":state.to_str().unwrap()}),
    );
    assert_eq!(loaded["isError"], true);
    assert!(
        first_text(&loaded).contains("D88 changed since the checkpoint"),
        "{loaded}"
    );
    assert_eq!(frames_run(&mut handler), 3);
}

#[test]
fn wait_for_rejects_a_region_past_the_screen_without_overflowing() {
    let assets = Assets::new("huge-region");
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    let result = call(
        &mut handler,
        "wait_for",
        json!({"changed":true,"region":{"x":u64::MAX,"y":0,"width":1,"height":1}}),
    );
    assert_eq!(
        first_text(&result),
        "region must lie within the 640x400 screen."
    );
}

#[test]
fn run_sequence_limits_how_long_it_records() {
    let assets = Assets::new("long-sequence");
    let audio = assets.0.join("long.wav");
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    let result = call(
        &mut handler,
        "run_sequence",
        json!({"steps":[{"run":36000},{"key":"z","frames":1}],"audio_path":audio.to_str().unwrap()}),
    );
    assert_eq!(result["isError"], true);
    assert_eq!(
        first_text(&result),
        "A recorded sequence runs at most 36000 frames; this one runs 36002."
    );
    assert_eq!(frames_run(&mut handler), 0);
}

#[test]
fn measure_speed_runs_like_run_frames_and_reports_the_same_digests_each_time() {
    let assets = Assets::new("speed");
    let measure = || {
        let mut session = assets.session();
        let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
        let result = call(&mut handler, "measure_speed", json!({"frames":20}));
        assert_eq!(result["isError"], false, "{result}");
        let report: Value = serde_json::from_str(first_text(&result)).unwrap();
        let status: Value =
            serde_json::from_str(first_text(&call(&mut handler, "status", json!({})))).unwrap();
        (report, status)
    };
    let (report, status) = measure();
    assert_eq!(report["frames"], 20);
    assert_eq!(
        (&report["first_frame"], &report["last_frame"]),
        (&json!(0), &json!(20))
    );
    assert_eq!(report["t_states"], status["t_states"]);
    let ms = |name: &str| report["frame_ms"][name].as_f64().unwrap();
    assert!((17.0..19.0).contains(&ms("guest")), "{report}");
    assert!(ms("median") <= ms("p99") && ms("p99") <= ms("max"));
    assert!(report["speed_percent"].as_f64().unwrap() > 0.0);

    let (again, status_again) = measure();
    for digest in ["screen_hash", "audio_hash", "t_states"] {
        assert_eq!(again[digest], report[digest], "{digest}");
    }

    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    call(&mut handler, "run_frames", json!({"frames":20}));
    let plain: Value =
        serde_json::from_str(first_text(&call(&mut handler, "status", json!({})))).unwrap();
    assert_eq!(plain["t_states"], status_again["t_states"]);
    assert_eq!(plain["frames_run"], status_again["frames_run"]);
}

#[test]
fn measure_speed_refuses_watches_which_would_slow_the_run() {
    let assets = Assets::new("speed-watch");
    let mut session = assets.session();
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    call(&mut handler, "watch_add", json!({"address":"9001H"}));
    let refused = call(&mut handler, "measure_speed", json!({"frames":1}));
    assert_eq!(refused["isError"], true);
    assert_eq!(
        first_text(&refused),
        "Remove the watches first; they slow the run."
    );
    assert_eq!(frames_run(&mut handler), 0);
}
