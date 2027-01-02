//! JSON-RPC envelopes, the stdio framing, and the wording of tool replies.

use std::{env, fs, path::PathBuf, process};

use pc88_app::storage::RomLoad;
use pc88_app::{BootConfig, CpuClock, MAX_STATE_BYTES, Session, SessionMode};
use pc88_mcp::{Handler, stdio};
use pc88_storage::FsStorage;
use serde_json::{Value, json};

const HALT: [u8; 2] = [0xf3, 0x76];

fn session(program: &[u8]) -> Session {
    let mut roms = RomLoad::builtin_boot().roms;
    roms.n88 = program.to_vec();
    Session::new(
        BootConfig::default(),
        SessionMode::Headless,
        roms,
        Default::default(),
    )
}

/// The built-in boot ROM without a disk writes a notice on the text screen.
fn notice(cpu_clock: CpuClock) -> Session {
    Session::new(
        BootConfig {
            cpu_clock,
            ..BootConfig::default()
        },
        SessionMode::Headless,
        RomLoad::builtin_boot().roms,
        Default::default(),
    )
}

fn handle(session: &mut Session, message: &Value) -> Option<Value> {
    Handler::new(session, &FsStorage, &[]).handle_message(message)
}

fn call(session: &mut Session, name: &str, arguments: Value) -> (bool, String) {
    let message = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    let result = handle(session, &message).unwrap()["result"].clone();
    (
        result["isError"].as_bool().unwrap(),
        result["content"][0]["text"].as_str().unwrap().to_owned(),
    )
}

fn ok(session: &mut Session, name: &str, arguments: Value) -> String {
    let (is_error, text) = call(session, name, arguments);
    assert!(!is_error, "{name}: {text}");
    text
}

fn refused(session: &mut Session, name: &str, arguments: Value) -> String {
    let (is_error, text) = call(session, name, arguments);
    assert!(is_error, "{name}: {text}");
    text
}

#[test]
fn malformed_requests_are_rejected_with_their_id_when_it_is_usable() {
    let mut session = session(&HALT);
    for (message, id, code) in [
        (json!({"id":1,"method":"ping"}), json!(1), -32600),
        (
            json!({"jsonrpc":"1.0","id":1,"method":"ping"}),
            json!(1),
            -32600,
        ),
        (
            json!({"jsonrpc":"2.0","id":[1],"method":"ping"}),
            Value::Null,
            -32600,
        ),
        (json!({"jsonrpc":"2.0","id":"a"}), json!("a"), -32600),
        (
            json!({"jsonrpc":"2.0","id":1,"method":5,"result":{}}),
            json!(1),
            -32600,
        ),
        (json!([]), Value::Null, -32600),
        (
            json!({"jsonrpc":"2.0","id":1,"method":"ping","params":[]}),
            json!(1),
            -32602,
        ),
    ] {
        let reply = handle(&mut session, &message).unwrap();
        assert_eq!((&reply["id"], &reply["error"]["code"]), (&id, &json!(code)));
    }
    // Responses and notifications get no answer.
    for message in [
        json!({"jsonrpc":"2.0","id":1,"result":{}}),
        json!({"jsonrpc":"2.0","id":1,"error":{}}),
        json!({"jsonrpc":"2.0","method":"ping"}),
    ] {
        assert_eq!(handle(&mut session, &message), None, "{message}");
    }
    let without_params = json!({"jsonrpc":"2.0","id":1,"method":"ping"});
    assert_eq!(
        handle(&mut session, &without_params).unwrap()["result"],
        json!({})
    );
}

#[test]
fn stdio_answers_each_line_and_skips_blank_ones() {
    let mut session = session(&HALT);
    let mut handler = Handler::new(&mut session, &FsStorage, &[]);
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
        " \r\n\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\n",
        "{\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}",
    );
    let mut output = Vec::new();
    stdio::serve(&mut handler, input.as_bytes(), &mut output).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(output.ends_with('\n'));
    let replies: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let ids: Vec<_> = replies.iter().map(|reply| reply["id"].clone()).collect();
    assert_eq!(ids, [json!(1), Value::Null, json!(2)]);
    assert_eq!(replies[1]["error"]["code"], -32700);
}

#[test]
fn addresses_are_read_as_decimal_or_marked_hex() {
    let mut session = session(&HALT);
    for (address, at) in [
        (json!(65535), "FFFF"),
        (json!("4096"), "1000"),
        (json!("0x1f"), "001F"),
        (json!(" $C000 "), "C000"),
        (json!("0C000h"), "C000"),
    ] {
        let dump = ok(
            &mut session,
            "read_memory",
            json!({"address":address,"length":1}),
        );
        assert!(dump.starts_with(&format!("{at}  ")), "{address}: {dump}");
    }
    for address in [
        json!(65536),
        json!(-1),
        json!("C000"),
        json!("0x"),
        json!([]),
    ] {
        let error = refused(&mut session, "read_memory", json!({"address":address}));
        assert_eq!(
            error,
            "address must be 0-65535, or hex such as 0xC000, C000H or $C000."
        );
    }
}

#[test]
fn a_dump_wraps_around_cpu_memory_and_ends_with_a_region() {
    let mut session = session(&HALT);
    let wrapped = ok(
        &mut session,
        "read_memory",
        json!({"address":"0xFFF0","length":18}),
    );
    let lines: Vec<_> = wrapped.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[1].starts_with("0000  F3 76 "), "{wrapped}");
    let end = ok(
        &mut session,
        "read_memory",
        json!({"address":"0xFFE","length":16,"space":"tvram"}),
    );
    assert_eq!(end.split("  ").nth(1).unwrap().trim().len(), 5, "{end}");
}

#[test]
fn a_range_watch_is_listed_with_both_ends_and_removed_by_id() {
    let mut session = session(&HALT);
    let added = ok(
        &mut session,
        "watch_add",
        json!({"address":"9000H","length":4}),
    );
    assert_eq!(added, "Added watch 1 (cpu 9000-9003).");
    ok(
        &mut session,
        "watch_add",
        json!({"address":0,"space":"gvram-red"}),
    );
    assert_eq!(
        ok(&mut session, "watch_list", json!({})),
        "1 (cpu 9000-9003)\n2 (gvram-red 0000)"
    );
    assert_eq!(
        refused(&mut session, "watch_remove", json!({})),
        "Give id or all."
    );
    assert_eq!(
        ok(&mut session, "watch_remove", json!({"id":"1"})),
        "1 watch(es) left."
    );
    ok(&mut session, "watch_remove", json!({"all":true}));
    assert_eq!(ok(&mut session, "watch_list", json!({})), "No watches.");
}

#[test]
fn a_stop_names_the_physical_place_when_the_address_does_not() {
    // LD A,55H / LD (8000H),A through the text window, which starts at RAM 0.
    let program = [0xf3, 0x3e, 0x55, 0x32, 0x00, 0x80, 0x76];
    let mut session = session(&program);
    ok(&mut session, "watch_add", json!({"address":"8000H"}));
    let stop = ok(&mut session, "run_frames", json!({"frames":1}));
    assert!(
        stop.contains("(cpu 8000): 8000 (ram 0000), PC=0003 wrote 55 "),
        "{stop}"
    );
}

#[test]
fn waiting_for_text_reports_the_frame_that_showed_it() {
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let mut session = notice(clock);
        let found = ok(&mut session, "wait_for", json!({"text":"D88 disk"}));
        let frames = session.snapshot().frame_count;
        assert!(frames > 0);
        assert_eq!(
            found,
            format!("Found \"D88 disk\" after {frames} frame(s).")
        );
        let screen = ok(&mut session, "read_text", json!({}));
        assert!(screen.contains("D88 disk"), "{screen}");
        assert_eq!(
            ok(&mut session, "wait_for", json!({"text":"D88 disk"})),
            "Found \"D88 disk\" after 0 frame(s)."
        );
        assert_eq!(
            refused(
                &mut session,
                "wait_for",
                json!({"text":"no such","max_frames":2})
            ),
            "Gave up after 2 frame(s) waiting for \"no such\"."
        );
    }
    let mut session = notice(CpuClock::Mhz8);
    let region = json!({"x":0,"y":0,"width":1,"height":1});
    for (arguments, error) in [
        (json!({"text":""}), "text must not be empty."),
        (
            json!({"text":"A","region":region}),
            "region applies to screen conditions, not text.",
        ),
        (
            json!({}),
            "Give exactly one of text, stable_frames, changed or hash.",
        ),
    ] {
        assert_eq!(refused(&mut session, "wait_for", arguments), error);
    }
}

#[test]
fn a_settled_screen_is_counted_from_its_last_change() {
    const STABLE: usize = 9;
    let mut reference = notice(CpuClock::Mhz8);
    let mut screens = Vec::new();
    for _ in 0..60 {
        screens.push(reference.observe_screen().value.pixels);
        reference.explicit_frame().unwrap();
    }
    let changed = |frame: usize| screens[frame] != screens[frame - 1];
    let first = (1..60).find(|&frame| changed(frame)).unwrap();
    let settled = (STABLE..60)
        .find(|&frame| !(frame + 1 - STABLE..=frame).any(changed))
        .unwrap();
    assert!(first < STABLE && settled > STABLE, "{first}, {settled}");

    let mut session = notice(CpuClock::Mhz8);
    let report = ok(&mut session, "wait_for", json!({"changed":true}));
    let lines: Vec<_> = report.lines().collect();
    assert_eq!(
        lines[0],
        format!("The screen changed after {first} frame(s).")
    );
    assert!(lines[1].starts_with("Region 0,0 640x400 hash "));
    assert!(lines[1].ends_with(&format!(" at frame {first}.")));

    let mut session = notice(CpuClock::Mhz8);
    let report = ok(&mut session, "wait_for", json!({"stable_frames":STABLE}));
    assert_eq!(
        report.lines().next().unwrap(),
        format!("The screen settled; it has not changed for {STABLE} frame(s) ({settled} run).")
    );
}

#[test]
fn a_watch_ends_a_wait_without_an_error() {
    // LD (9000H),A
    let mut session = session(&[0xf3, 0x32, 0x00, 0x90, 0x76]);
    ok(&mut session, "watch_add", json!({"address":"9000H"}));
    let stopped = ok(&mut session, "wait_for", json!({"changed":true}));
    assert!(
        stopped.starts_with(
            "Waited 0 frame(s) for the screen to change. Stopped by watch 1 (cpu 9000): "
        ),
        "{stopped}"
    );
}

#[test]
fn sequences_are_limited_in_steps_screenshots_and_recorded_frames() {
    let audio = temporary("sequence.wav");
    let steps = |count: usize, step: Value| {
        let mut steps = vec![json!({"run":1})];
        steps.resize(count, step);
        steps
    };
    let shot = json!({"screenshot":true});
    let tap = json!({"key":"z","frames":2});
    let shots = |count: usize| steps(count + 1, shot.clone());
    for (arguments, error) in [
        (json!({"steps":[]}), Some("steps must hold 1-1000 steps.")),
        (json!({"steps":steps(1000, json!({"run":1}))}), None),
        (
            json!({"steps":steps(1001, json!({"run":1}))}),
            Some("steps must hold 1-1000 steps."),
        ),
        (json!({"steps":shots(64)}), None),
        (
            json!({"steps":shots(65)}),
            Some("At most 64 screenshots per sequence."),
        ),
        (
            json!({"steps":[{"run":35996},tap],"audio_path":audio.path()}),
            None,
        ),
        (
            json!({"steps":[{"run":35997},tap],"audio_path":audio.path()}),
            Some("A recorded sequence runs at most 36000 frames; this one runs 36001."),
        ),
    ] {
        // The watch ends every accepted sequence in its first step.
        let mut session = session(&[0xf3, 0x32, 0x00, 0x90, 0x76]);
        ok(&mut session, "watch_add", json!({"address":"9000H"}));
        if let Some(error) = error {
            assert_eq!(refused(&mut session, "run_sequence", arguments), error);
        } else {
            let summary: Value =
                serde_json::from_str(&ok(&mut session, "run_sequence", arguments)).unwrap();
            assert_eq!(summary["steps_run"], 0);
            let stopped = summary["stopped"].as_str().unwrap();
            assert!(stopped.starts_with("steps[0]: Stopped by watch 1 "));
        }
    }
}

#[test]
fn a_capture_gives_its_length_in_seconds() {
    let mut session = session(&HALT);
    let report = ok(&mut session, "capture_audio", json!({"frames":111}));
    let seconds = session.snapshot().guest_tick.value() as f64 / pc88_app::GUEST_HZ as f64;
    assert!(
        report.starts_with(&format!("Captured 111 frame(s), {seconds:.2} s.\n")),
        "{seconds}: {report}"
    );
}

#[test]
fn a_speed_report_agrees_with_its_own_frame_times() {
    let mut session = session(&HALT);
    ok(&mut session, "run_frames", json!({"frames":300}));
    let report: Value =
        serde_json::from_str(&ok(&mut session, "measure_speed", json!({"frames":200}))).unwrap();
    let ms = |name: &str| report["frame_ms"][name].as_f64().unwrap();
    assert!((17.0..19.0).contains(&ms("guest")), "{report}");
    let speed = report["speed_percent"].as_f64().unwrap();
    // The mean is given in whole microseconds.
    let slowest = ms("guest") / (ms("mean") + 0.001) * 100.0 - 0.1;
    let fastest = ms("guest") / ms("mean") * 100.0 + 0.1;
    assert!((slowest..=fastest).contains(&speed), "{report}");
    let late = report["late_frames"].as_u64().unwrap();
    assert_eq!(late == 0, ms("max") <= ms("guest"), "{report}");
    if ms("median") < ms("guest") {
        assert!(late < 100, "{report}");
    }
    assert!(ms("median") < ms("max"), "{report}");
    let waited = ok(&mut session, "wait_for", json!({"stable_frames":2}));
    let hash = report["screen_hash"].as_str().unwrap();
    assert!(
        waited.contains(&format!(" 640x400 hash {hash} at ")),
        "{waited}"
    );

    // Half of two frames is the second one.
    let two = ok(&mut session, "measure_speed", json!({"frames":2}));
    let two: Value = serde_json::from_str(&two).unwrap();
    assert_eq!(two["frame_ms"]["median"], two["frame_ms"]["max"]);
}

#[test]
fn a_key_stays_down_until_it_is_released() {
    let mut session = session(&HALT);
    let z = pc88_app::Key::from_name("z").unwrap();
    for (arguments, reply, pressed) in [
        (json!({"key":"z","action":"down"}), "z is down.", true),
        (json!({"key":"z","action":"up"}), "z is up.", false),
        (json!({"key":"z"}), "Tapped z (6 frames).", false),
        (json!({"key":"z","action":"down"}), "z is down.", true),
        (
            json!({"action":"release_all"}),
            "Released every key.",
            false,
        ),
    ] {
        assert_eq!(ok(&mut session, "key", arguments), reply);
        assert_eq!(session.machine().key_pressed(z), pressed);
    }
    assert_eq!(
        refused(&mut session, "key", json!({"key":"z","action":"hold"})),
        "Unknown action hold."
    );
}

/// A file in the temporary directory that is removed with this value.
struct Temporary(PathBuf);

fn temporary(name: &str) -> Temporary {
    Temporary(env::temp_dir().join(format!("pc88air-messages-{}-{name}", process::id())))
}

impl Temporary {
    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn state_tools_check_their_target_and_the_file_size() {
    let mut session = session(&HALT);
    let file = temporary("large.p88s");
    for (arguments, error) in [
        (json!({}), "Give either path or name."),
        (
            json!({"path":file.path(),"name":"a"}),
            "Give either path or name.",
        ),
        (json!({"name":" "}), "name must not be empty."),
        (json!({"path":"a.p88s"}), "path must be an absolute path."),
    ] {
        for tool in ["save_state", "load_state"] {
            assert_eq!(refused(&mut session, tool, arguments.clone()), error);
        }
    }
    for (size, error) in [
        (MAX_STATE_BYTES, "invalid or damaged save state".into()),
        (
            MAX_STATE_BYTES + 1,
            format!("{}: the file is too large.", file.path()),
        ),
    ] {
        // Sparse, so it takes no disk space.
        fs::File::create(&file.0)
            .unwrap()
            .set_len(size as u64)
            .unwrap();
        assert_eq!(
            refused(&mut session, "load_state", json!({"path":file.path()})),
            error
        );
    }
}

fn write_disk(path: &PathBuf, images: &[(&str, bool)]) {
    let mut file = Vec::new();
    for (name, protected) in images {
        let mut image = vec![0; 0x2b0 + 16 + 256];
        let len = image.len() as u32;
        image[..name.len()].copy_from_slice(name.as_bytes());
        image[0x1a] = if *protected { 0x10 } else { 0 };
        image[0x1c..0x20].copy_from_slice(&len.to_le_bytes());
        image[0x20..0x24].copy_from_slice(&0x2b0u32.to_le_bytes());
        image[0x2b0..0x2b6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
        image[0x2be..0x2c0].copy_from_slice(&256u16.to_le_bytes());
        file.extend(image);
    }
    fs::write(path, file).unwrap();
}

#[test]
fn mounting_lists_the_images_only_when_there_are_several() {
    let mut session = session(&HALT);
    let single = temporary("single.d88");
    write_disk(&single.0, &[("GAME", false)]);
    let several = temporary("several.d88");
    write_disk(&several.0, &[("SIDE A", false), ("", true)]);
    let mount = |file: &Temporary, image| json!({"drive":1,"path":file.path(),"image":image});
    assert_eq!(
        ok(&mut session, "mount_disk", mount(&single, 0)),
        "Drive 1: GAME."
    );
    assert_eq!(
        ok(&mut session, "mount_disk", mount(&several, 0)),
        "Drive 1: SIDE A. The file holds 2 images:\n0  SIDE A\n1  (no name)  (write-protected)"
    );
}

#[test]
fn a_drive_in_use_refuses_media_changes_and_keeps_its_disk() {
    // Starts a sector write on drive 1 and never sends the data.
    let mut program = vec![0xf3];
    for (port, value) in [
        (0xff, 0x99),
        (0xff, 0x0f),
        (0xfd, 1),
        (0xff, 0x0e),
        (0xfd, 1),
        (0xfd, 0),
        (0xfd, 0),
        (0xfd, 1),
    ] {
        program.extend([0x3e, value, 0xd3, port]);
    }
    program.push(0x76);
    let mut session = session(&program);
    let disk = temporary("busy.d88");
    write_disk(&disk.0, &[("GAME", false)]);
    let mount = json!({"drive":1,"path":disk.path()});
    ok(&mut session, "mount_disk", mount.clone());
    ok(&mut session, "run_frames", json!({"frames":1}));
    let before = session.snapshot();
    assert_eq!(before.drive_activity, [true, false]);
    for (tool, arguments) in [
        ("eject_disk", json!({"drive":1})),
        ("mount_disk", mount),
        ("set_write_protect", json!({"drive":1,"protected":true})),
        ("eject_disk", json!({"drive":1})),
    ] {
        assert_eq!(
            refused(&mut session, tool, arguments),
            "Drive 1 is busy. Retry when the operation has finished."
        );
    }
    assert_eq!(session.snapshot().mounted_media, before.mounted_media);
}

#[test]
fn steps_name_the_cpu_and_count_up_to_a_watch() {
    let mut session = session(&[0xf3, 0x32, 0x00, 0x90, 0x76]);
    assert_eq!(
        refused(&mut session, "step", json!({"cpu":"sub"})),
        "the disk compatibility route has no sub CPU"
    );
    assert_eq!(
        refused(&mut session, "step", json!({"cpu":"third"})),
        "cpu must be main or sub."
    );
    ok(&mut session, "watch_add", json!({"address":"9000H"}));
    let stopped = ok(&mut session, "step", json!({"count":9}));
    assert!(
        stopped.starts_with("Executed 2 instruction(s). Stopped by watch 1 "),
        "{stopped}"
    );
    assert!(stopped.contains("\nPC=0004 "), "{stopped}");
}

#[test]
fn a_warm_reset_takes_no_settings() {
    let mut session = session(&HALT);
    for setting in [
        json!({"warm":true,"mode":"n88-v2"}),
        json!({"warm":true,"clock":"8mhz"}),
        json!({"warm":true,"ext_ram":"none"}),
    ] {
        assert_eq!(
            refused(&mut session, "reset", setting),
            "mode, clock and ext_ram apply to a cold reset only."
        );
    }
    assert_eq!(
        ok(&mut session, "reset", json!({"warm":true})),
        "Warm reset."
    );
}
