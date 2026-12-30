use std::collections::BTreeSet;
use std::{env, fs, path::PathBuf, process, slice};

use base64::Engine;
use pc88_app::{BootConfig, Launch, SessionMode, open_session};
use pc88_mcp::Handler;
use pc88_storage::FsStorage;
use serde_json::{Value, json};

const TOOLS: [&str; 14] = [
    "status",
    "reset",
    "step",
    "run_frames",
    "key",
    "type_text",
    "screenshot",
    "read_text",
    "mount_disk",
    "eject_disk",
    "disk_images",
    "set_write_protect",
    "pause",
    "resume",
];

fn reference() -> Value {
    serde_json::from_str(include_str!("fixtures/bubilator88core_stdio.json")).unwrap()
}

fn array(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn case<'a>(fixture: &'a Value, name: &str, arguments: Value) -> &'a Value {
    array(&fixture["trace"])
        .iter()
        .find(|row| row["name"] == name && row["arguments"] == arguments)
        .unwrap_or_else(|| panic!("missing reference call for {name} with {arguments}"))
}

#[test]
fn reference_negotiates_and_distinguishes_protocol_errors() {
    let fixture = reference();
    assert_eq!(
        fixture["revision"],
        "60c3cbd82d71aaa3c171e04f57d343a1933ff2f5"
    );
    assert_eq!(
        fixture["initialize"],
        json!([
            ["2025-06-18", "2025-06-18"],
            ["2025-03-26", "2025-03-26"],
            ["2024-11-05", "2024-11-05"],
            ["1999-01-01", "2025-06-18"],
        ])
    );
    assert_eq!(fixture["notification_response_count"], 0);
    assert_eq!(fixture["ping"], json!({}));
    assert_eq!(
        fixture["errors"],
        json!({
            "unknown_method": -32601,
            "unknown_tool": -32602,
            "invalid_params": -32602,
            "invalid_json": -32700,
        })
    );
}

#[test]
fn reference_catalog_covers_the_public_tool_subset() {
    let fixture = reference();
    let catalog = array(&fixture["catalog"]);
    let names: BTreeSet<_> = catalog
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, BTreeSet::from(TOOLS));
    assert_eq!(catalog.len(), TOOLS.len());
    assert!(
        array(&fixture["other_tools"])
            .iter()
            .all(|name| { !names.contains(name.as_str().unwrap()) })
    );

    for tool in catalog {
        assert_eq!(tool["schema"]["type"], "object");
        assert_eq!(tool["schema"]["additionalProperties"], false);
    }
    let schema = |name| &catalog.iter().find(|tool| tool["name"] == name).unwrap()["schema"];
    assert_eq!(schema("mount_disk")["required"], json!(["drive", "path"]));
    assert_eq!(
        schema("mount_disk")["properties"]["drive"]["enum"],
        json!([1, 2])
    );
    assert_eq!(
        schema("set_write_protect")["required"],
        json!(["drive", "protected"])
    );
    assert_eq!(schema("type_text")["required"], json!(["text"]));
    assert_eq!(schema("key")["properties"]["frames"]["maximum"], 600);
    assert_eq!(schema("step")["properties"]["count"]["maximum"], 100_000);
    assert_eq!(
        schema("run_frames")["properties"]["frames"]["maximum"],
        36_000
    );
}

#[test]
fn reference_calls_include_successes_rejections_and_observed_state() {
    let fixture = reference();
    let trace = array(&fixture["trace"]);
    for row in trace.windows(2) {
        let [before, after] = row else { unreachable!() };
        let response = &after["response"];
        if response["isError"] == true || response.get("code").is_some() {
            assert_eq!(before["state"], after["state"], "{}", after["name"]);
        }
    }

    let status = case(&fixture, "status", json!({}));
    assert_eq!(status["state"]["real_time"], false);
    assert_eq!(status["state"]["disks"][0]["name"], Value::Null);
    let reset = case(&fixture, "reset", json!({"clock": "8mhz"}));
    assert_eq!(reset["state"]["clock"], "8mhz");
    assert_eq!(reset["state"]["frames_run"], 0);
    let step = case(&fixture, "step", json!({}));
    assert_eq!(step["state"]["frames_run"], 0);
    assert_ne!(step["state"]["pc"], reset["state"]["pc"]);
    let frames = case(
        &fixture,
        "run_frames",
        json!({"frames": 1, "screenshot": true}),
    );
    assert_eq!(frames["state"]["frames_run"], 1);
    assert_eq!(frames["response"]["content"][1]["size"], json!([640, 400]));
    let key = case(&fixture, "key", json!({"key": "A"}));
    assert_eq!(key["state"]["frames_run"], 7);
    let text = case(&fixture, "type_text", json!({"text": "A"}));
    assert_eq!(text["state"]["frames_run"], 19);
    assert_eq!(
        case(&fixture, "read_text", json!({}))["state"],
        text["state"]
    );
    let mount = case(
        &fixture,
        "mount_disk",
        json!({"drive": 2, "path": "{fixture}\\contract.d88", "image": 1}),
    );
    assert_eq!(mount["state"]["disks"][1]["name"], "MCP SECOND");
    let protect = case(&fixture, "set_write_protect", json!({"drive": 2}));
    assert_eq!(protect["state"]["disks"][1]["write_protected"], true);
    let images = case(
        &fixture,
        "disk_images",
        json!({"path": "{fixture}\\contract.d88"}),
    );
    assert_eq!(
        images["response"]["content"][0]["text"],
        "contract.d88 holds 2 image(s):\n0  MCP FIRST\n1  MCP SECOND"
    );
    let eject = case(&fixture, "eject_disk", json!({"drive": 2}));
    assert_eq!(eject["state"]["disks"][1]["name"], Value::Null);
    for real_time_tool in ["pause", "resume"] {
        assert_eq!(
            case(&fixture, real_time_tool, json!({}))["response"]["isError"],
            true
        );
    }
}

struct Assets(PathBuf);

impl Assets {
    fn new() -> Self {
        let path = env::temp_dir().join(format!("pc88air-stdio-contract-{}", process::id()));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("N88.ROM"), [0xf3, 0, 0x76]).unwrap();
        let mut disk = Vec::new();
        for name in [b"MCP FIRST".as_slice(), b"MCP SECOND"] {
            let mut image = vec![0; 0x2b0 + 16 + 256];
            let len = image.len() as u32;
            image[..name.len()].copy_from_slice(name);
            image[0x1c..0x20].copy_from_slice(&len.to_le_bytes());
            image[0x20..0x24].copy_from_slice(&0x2b0u32.to_le_bytes());
            image[0x2b0..0x2b6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
            image[0x2be..0x2c0].copy_from_slice(&256u16.to_le_bytes());
            disk.extend(image);
        }
        fs::write(path.join("contract.d88"), disk).unwrap();
        Self(path)
    }

    fn launch(&self, mode: SessionMode) -> Launch<'_> {
        Launch {
            rom_directories: slice::from_ref(&self.0),
            rhythm_directory: &self.0,
            config: BootConfig::default(),
            mode,
            disks: [None, None],
            calendar: None,
        }
    }
}

impl Drop for Assets {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(handler: &mut Handler<'_, FsStorage>, method: &str, params: Value) -> Value {
    let input = json!({"jsonrpc":"2.0","id":"contract","method":method,"params":params});
    let reply = handler.handle(input.to_string().as_bytes()).unwrap();
    assert_eq!(reply["id"], input["id"]);
    assert_eq!(reply["jsonrpc"], "2.0");
    reply
}

fn status(handler: &mut Handler<'_, FsStorage>) -> Value {
    let reply = request(handler, "tools/call", json!({"name":"status"}));
    serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn handler_replays_the_pinned_reference() {
    let assets = Assets::new();
    let mut session = open_session(&FsStorage, &FsStorage, assets.launch(SessionMode::Headless))
        .unwrap()
        .session;
    let mut handler = Handler::new(&mut session, &FsStorage, slice::from_ref(&assets.0));
    let fixed = reference();
    for versions in array(&fixed["initialize"]) {
        let reply = request(
            &mut handler,
            "initialize",
            json!({"protocolVersion":versions[0]}),
        );
        assert_eq!(reply["result"]["protocolVersion"], versions[1]);
        assert_eq!(reply["result"]["capabilities"], json!({"tools":{}}));
    }
    assert_eq!(
        request(&mut handler, "ping", json!({}))["result"],
        fixed["ping"]
    );
    assert!(
        handler
            .handle(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none()
    );
    assert_eq!(
        handler.handle(b"{").unwrap()["error"]["code"],
        fixed["errors"]["invalid_json"]
    );
    for (method, params, label) in [
        ("unknown", json!({}), "unknown_method"),
        ("tools/call", json!({"name":"unknown"}), "unknown_tool"),
        (
            "tools/call",
            json!({"name":"status","arguments":[]}),
            "invalid_params",
        ),
    ] {
        assert_eq!(
            request(&mut handler, method, params)["error"]["code"],
            fixed["errors"][label]
        );
    }
    check_catalog(&mut handler, &fixed, false);

    for row in array(&fixed["trace"]) {
        let name = row["name"].as_str().unwrap();
        let mut args = row["arguments"].clone();
        if let Some(file) = args["path"]
            .as_str()
            .and_then(|path| path.strip_prefix("{fixture}\\"))
        {
            args["path"] = json!(assets.0.join(file));
        }
        let before = status(&mut handler);
        let reply = request(
            &mut handler,
            "tools/call",
            json!({"name":name,"arguments":args}),
        );
        let after = status(&mut handler);
        let expected = &row["response"];
        let protection_omitted = name == "set_write_protect" && args.get("protected").is_none();
        if expected.get("code").is_some() {
            assert_eq!(reply["error"]["code"], expected["code"], "{name} {args}");
            assert_eq!(before, after, "{name} {args}");
        } else if expected["isError"] == true || protection_omitted {
            assert_eq!(reply["result"]["isError"], true, "{name} {args}");
            assert_eq!(reply["result"]["content"][0]["type"], "text");
            assert!(
                !reply["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(before, after, "{name} {args}");
        } else {
            assert_eq!(reply["result"]["isError"], false, "{name} {args}: {reply}");
            let actual = array(&reply["result"]["content"]);
            let expected = array(&expected["content"]);
            assert_eq!(actual.len(), expected.len(), "{name}");
            for (actual, expected) in actual.iter().zip(expected) {
                assert_eq!(actual["type"], expected["type"], "{name}");
                if expected["type"] == "image" {
                    let png = base64::engine::general_purpose::STANDARD
                        .decode(actual["data"].as_str().unwrap())
                        .unwrap();
                    assert_eq!(actual["mimeType"], expected["mimeType"]);
                    let decoder = png::Decoder::new(std::io::Cursor::new(&png));
                    let reader = decoder.read_info().unwrap();
                    assert_eq!(
                        json!([reader.info().width, reader.info().height]),
                        expected["size"]
                    );
                    if name == "screenshot" {
                        assert_eq!(fs::read(assets.0.join("screen.png")).unwrap(), png);
                    }
                } else {
                    let actual = actual["text"].as_str().unwrap();
                    match name {
                        "step" => {
                            let expected = expected["text"].as_str().unwrap();
                            assert_eq!(actual.lines().next(), expected.lines().next());
                            assert!(actual.contains("PC=0001"));
                            assert!(actual.lines().last().unwrap().ends_with("NOP"));
                        }
                        "screenshot" => assert_eq!(
                            actual,
                            format!("Saved {}.", assets.0.join("screen.png").display())
                        ),
                        "read_text" => {
                            assert_eq!(json!(actual.split('\n').count()), expected["lines"])
                        }
                        "status" => {
                            assert_eq!(serde_json::from_str::<Value>(actual).unwrap(), after)
                        }
                        _ => assert_eq!(actual, expected["text"], "{name}"),
                    }
                }
            }
        }
        let want = row["state"].as_object().unwrap();
        for (field, value) in want {
            match field.as_str() {
                "frame_rate" => {
                    let rate = after[field].as_f64().unwrap();
                    assert!((rate - value.as_f64().unwrap()).abs() < 0.1);
                }
                "t_states" => {
                    let ticks = after[field].as_u64().unwrap();
                    let reference = value.as_u64().unwrap();
                    assert!(
                        ticks.abs_diff(reference) <= reference / 1_000 + 5,
                        "{name}: {ticks} vs {reference}"
                    );
                }
                "pc" if want["frames_run"] == 0 => assert_eq!(after[field], *value),
                "pc" => assert_eq!(after[field], "0003", "{name}"),
                "disks" => {
                    for (actual, expected) in array(&after[field]).iter().zip(array(value)) {
                        for (key, value) in expected.as_object().unwrap() {
                            if protection_omitted && key == "write_protected" {
                                assert_eq!(actual[key], false);
                            } else {
                                assert_eq!(actual[key], *value, "{name} {field}.{key}");
                            }
                        }
                    }
                }
                _ => assert_eq!(after[field], *value, "{name} {field}"),
            }
        }
        assert!(
            after["pc88air"]["generation"].as_u64().unwrap()
                >= before["pc88air"]["generation"].as_u64().unwrap()
        );
        if name == "mount_disk" && reply["result"]["isError"] == false {
            assert_eq!(after["disks"][1]["image"], 1);
        }
    }

    let before = status(&mut handler);
    for path in ["relative.png", "~", "C:relative.png"] {
        let reply = request(
            &mut handler,
            "tools/call",
            json!({"name":"screenshot","arguments":{"path":path}}),
        );
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(status(&mut handler), before);
    }
    let mut desktop = open_session(&FsStorage, &FsStorage, assets.launch(SessionMode::Paused))
        .unwrap()
        .session;
    let mut handler = Handler::new(&mut desktop, &FsStorage, slice::from_ref(&assets.0));
    check_catalog(&mut handler, &fixed, true);
}

fn check_catalog(handler: &mut Handler<'_, FsStorage>, fixed: &Value, real_time: bool) {
    let reply = request(handler, "tools/list", json!({}));
    let actual = array(&reply["result"]["tools"]);
    // Beyond the pinned catalog: `set_volume`, `run_sequence` and
    // `measure_speed` are PC88Air extensions; the debugging tools are reference tools it did not capture.
    assert_eq!(actual.len(), if real_time { 25 } else { 22 });
    for name in [
        "read_memory",
        "wait_for",
        "capture_audio",
        "watch_add",
        "watch_list",
        "watch_remove",
        "save_state",
        "load_state",
    ] {
        assert!(
            array(&fixed["other_tools"])
                .iter()
                .any(|other| other == name),
            "{name}"
        );
    }
    assert_eq!(
        actual.iter().any(|tool| tool["name"] == "set_volume"),
        real_time
    );
    for tool in array(&fixed["catalog"]) {
        let name = tool["name"].as_str().unwrap();
        let actual = actual.iter().find(|candidate| candidate["name"] == name);
        if !real_time && matches!(name, "pause" | "resume") {
            assert!(actual.is_none());
            continue;
        }
        let observed = &actual.unwrap()["inputSchema"];
        let mut wanted = tool["schema"].clone();
        for property in wanted["properties"].as_object_mut().unwrap().values_mut() {
            property.as_object_mut().unwrap().remove("description");
        }
        let mut observed = observed.clone();
        for property in observed["properties"].as_object_mut().unwrap().values_mut() {
            property.as_object_mut().unwrap().remove("default");
            property.as_object_mut().unwrap().remove("description");
        }
        if name == "reset" {
            // Added after the pinned capture; Bubilator88Core bf0e892 has it.
            assert!(
                observed["properties"]
                    .as_object_mut()
                    .unwrap()
                    .remove("ext_ram")
                    .is_some()
            );
        }
        if name == "mount_disk" {
            assert_eq!(
                observed["properties"]["image"]
                    .as_object_mut()
                    .unwrap()
                    .remove("maximum"),
                Some(json!(255))
            );
        }
        assert_eq!(observed, wanted, "{name}");
    }
}
