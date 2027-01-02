use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use std::{env, fs, process, slice};

use pc88_app::{BasicMode, BootConfig, BootSource, CpuClock, Launch, SessionMode, open_session};
use pc88_mcp::Handler;
use pc88_storage::FsStorage;
use serde_json::{Value, json};

struct RomDirectory(PathBuf);

impl RomDirectory {
    fn new() -> Self {
        let path = env::temp_dir().join(format!("pc88air-loopback-contract-{}", process::id()));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("N88.ROM"), [0x00, 0x18, 0xfd]).unwrap();
        Self(path)
    }
}

impl Drop for RomDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rpc(id: u32, tool: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":args}})
}

fn execute(handler: &mut Handler<'_, FsStorage>, tool: &str, args: Value) -> Value {
    let reply = handler.handle_message(&rpc(7, tool, args)).unwrap();
    assert_eq!(reply["id"], 7);
    reply["result"].clone()
}

fn observe(result: &Value) -> Value {
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn desktop_handler_cold_reset_publishes_one_committed_snapshot() {
    let rom = RomDirectory::new();
    let directories = slice::from_ref(&rom.0);
    let start = Launch {
        rom_directories: directories,
        rhythm_directory: &rom.0,
        config: BootConfig::default(),
        mode: SessionMode::Paused,
        disks: [None, None],
        calendar: None,
    };
    let mut session = open_session(&FsStorage, &FsStorage, start).unwrap().session;
    let pending = BootConfig {
        basic_mode: BasicMode::V1Soft,
        cpu_clock: CpuClock::Mhz8,
        boot_source: BootSource::Rom,
        ..BootConfig::default()
    };
    for (args, mode, clock) in [
        (json!({"mode":"n88-v2"}), "n88-v2", "8mhz"),
        (json!({"clock":"4mhz"}), "n88-v1s", "4mhz"),
        (json!({"mode":"n88-v1h","clock":"4mhz"}), "n88-v1h", "4mhz"),
    ] {
        let staged = session.stage_boot(pending).unwrap();
        let (before, after) = {
            let mut handler = Handler::new(&mut session, &FsStorage, directories);
            let before = observe(&execute(&mut handler, "status", json!({})));
            assert_eq!(before["pc88air"]["generation"], staged.generation);
            assert_eq!(
                before["pc88air"]["pending_boot"],
                json!({
                    "mode":"n88-v1s","clock":"8mhz","ext_ram":"128kb","boot_source":"rom",
                })
            );
            assert_eq!(execute(&mut handler, "reset", args)["isError"], false);
            (before, observe(&execute(&mut handler, "status", json!({}))))
        };
        assert_eq!(
            after["pc88air"]["active_boot"],
            json!({"mode":mode,"clock":clock,"ext_ram":"128kb","boot_source":"rom"})
        );
        assert_eq!(after["pc88air"]["pending_boot"], Value::Null);
        assert_eq!(
            after["pc88air"]["generation"],
            session.snapshot().generation
        );
        assert_eq!(after["disks"], before["disks"]);
        assert_eq!(
            after["pc88air"]["drive_activity"],
            before["pc88air"]["drive_activity"]
        );
    }
    {
        let mut handler = Handler::new(&mut session, &FsStorage, directories);
        assert_eq!(
            execute(&mut handler, "reset", json!({"ext_ram":"1mb"}))["isError"],
            false
        );
        let state = observe(&execute(&mut handler, "status", json!({})));
        assert_eq!(state["ext_ram"], "1mb");
        assert_eq!(state["pc88air"]["active_boot"]["ext_ram"], "1mb");
        for args in [
            json!({"ext_ram":"2mb"}),
            json!({"warm":true,"ext_ram":"none"}),
        ] {
            assert_eq!(execute(&mut handler, "reset", args)["isError"], true);
        }
    }
    session.stage_boot(pending).unwrap();
    let snapshot = session.snapshot();
    let missing = [rom.0.join("missing-mcp-rom")];
    let mut handler = Handler::new(&mut session, &FsStorage, &missing);
    let before = observe(&execute(&mut handler, "status", json!({})));
    assert_eq!(
        execute(&mut handler, "reset", json!({"mode":"n88-v1h"}))["isError"],
        true
    );
    assert_eq!(observe(&execute(&mut handler, "status", json!({}))), before);
    assert_eq!(session.snapshot(), snapshot);
}

#[test]
fn explicit_desktop_execution_leaves_the_shared_session_paused() {
    use pc88_app::Session;

    let mut session = Session::new(
        BootConfig::default(),
        SessionMode::Running,
        Default::default(),
        Default::default(),
    );
    for starting in [SessionMode::Running, SessionMode::Paused] {
        for (tool, argument, frame_delta) in [
            ("step", json!({"cpu":"main","count":1}), 0),
            ("run_frames", json!({"frames":2}), 2),
        ] {
            session
                .set_running(starting == SessionMode::Running)
                .unwrap();
            let before = session.snapshot();
            let mut handler = Handler::new(&mut session, &FsStorage, &[]);
            let state = observe(&execute(&mut handler, "status", json!({})));
            assert_eq!(state["real_time"], starting == SessionMode::Running);
            assert_eq!(state["debugger"], "running");
            let reply = execute(&mut handler, tool, argument);
            assert_eq!(reply["isError"], false, "{reply}");
            assert_eq!(
                observe(&execute(&mut handler, "status", json!({})))["real_time"],
                false
            );
            let after = session.snapshot();
            assert_eq!(after.mode, SessionMode::Paused);
            assert_eq!(after.frame_count - before.frame_count, frame_delta);
            assert!(after.guest_tick > before.guest_tick);
            assert!(session.automatic_frame().unwrap().is_none());
        }
    }
    let mut handler = Handler::new(&mut session, &FsStorage, &[]);
    let resumed = execute(&mut handler, "resume", json!({}));
    assert_eq!(resumed["isError"], false);
    assert_eq!(resumed["content"][0]["text"], "Running in real time.");
    assert!(session.automatic_frame().unwrap().is_some());
    let mut handler = Handler::new(&mut session, &FsStorage, &[]);
    let paused = execute(&mut handler, "pause", json!({}));
    assert_eq!(paused["isError"], false);
    assert_eq!(paused["content"][0]["text"], "Paused.");
    assert!(session.automatic_frame().unwrap().is_none());
}

#[test]
fn set_volume_changes_only_the_reported_desktop_volume() {
    let mut session = pc88_app::Session::new(
        BootConfig::default(),
        SessionMode::Paused,
        Default::default(),
        Default::default(),
    );
    let mut handler = Handler::new(&mut session, &FsStorage, &[]);
    let before = observe(&execute(&mut handler, "status", json!({})));
    assert_eq!(before["pc88air"]["volume"], 80);
    let set = execute(&mut handler, "set_volume", json!({"volume":35}));
    assert_eq!(set["isError"], false);
    assert_eq!(set["content"][0]["text"], "Volume is 35%.");
    for rejected in [json!({"volume":101}), json!({"volume":-1}), json!({})] {
        let result = execute(&mut handler, "set_volume", rejected);
        assert_eq!(result["isError"], true);
    }
    let after = observe(&execute(&mut handler, "status", json!({})));
    assert_eq!(after["pc88air"]["volume"], 35);
    assert_eq!(after["frames_run"], before["frames_run"]);
    assert_eq!(after["t_states"], before["t_states"]);
}

#[test]
fn headless_set_volume_is_a_tool_error() {
    let mut session = pc88_app::Session::new(
        BootConfig::default(),
        SessionMode::Headless,
        Default::default(),
        Default::default(),
    );
    let mut handler = Handler::new(&mut session, &FsStorage, &[]);
    let result = execute(&mut handler, "set_volume", json!({"volume":50}));
    assert_eq!(result["isError"], true);
    assert_eq!(
        result["content"][0]["text"],
        "Headless sessions have no audio output."
    );
    let status = observe(&execute(&mut handler, "status", json!({})));
    assert_eq!(status["pc88air"]["volume"], 80);
}

#[test]
fn input_interruptions_keep_the_request_id_and_committed_guest_state() {
    use std::cell::Cell;

    use pc88_app::{Key, Session};

    let mut session = Session::new(
        BootConfig::default(),
        SessionMode::Paused,
        Default::default(),
        Default::default(),
    );
    let existing = Key::new(8, 6).unwrap();
    let typed = Key::new(2, 1).unwrap();
    session.set_guest_key(existing, true).unwrap();
    for (id, name, args, stop_on_check, completed) in [
        (71, "key", json!({"key":"A","frames":3}), 2, 1),
        (72, "type_text", json!({"text":"AB"}), 3, 2),
    ] {
        let before = session.snapshot();
        let checks = Cell::new(0);
        let interrupt = || {
            let count = checks.get();
            checks.set(count + 1);
            count >= stop_on_check
        };
        let reply = Handler::new(&mut session, &FsStorage, &[])
            .handle_message_until(&rpc(id, name, args), Some(&interrupt))
            .unwrap();
        assert_eq!(reply["id"], id);
        assert_eq!(reply["result"]["isError"], true);
        let after = session.snapshot();
        assert_eq!(after.frame_count - before.frame_count, completed);
        assert_eq!(
            observe(&reply["result"]),
            json!({
                "reason":"shutdown","unit":"frames","completed":completed,
                "guest_tick":after.guest_tick.value(),"generation":after.generation,
            })
        );
        assert!(session.machine().key_pressed(existing));
        assert!(!session.machine().key_pressed(typed));
        assert!(session.automatic_frame().unwrap().is_none());
    }
    for (id, tool, args, frames) in [
        (73, "key", json!({"key":"A","frames":2}), 4),
        (74, "type_text", json!({"text":"A"}), 12),
    ] {
        let request = rpc(id, tool, args);
        let before = session.snapshot();
        let completed = Handler::new(&mut session, &FsStorage, &[])
            .handle_message_until(&request, None)
            .unwrap();
        let normal_frames = session.snapshot().frame_count - before.frame_count;
        assert_eq!(normal_frames, frames);

        let checks = Cell::new(0);
        let interrupt = || {
            let count = checks.get();
            checks.set(count + 1);
            count > frames
        };
        let before = session.snapshot();
        let reply = Handler::new(&mut session, &FsStorage, &[])
            .handle_message_until(&request, Some(&interrupt))
            .unwrap();
        assert_eq!(reply["id"], id);
        assert_eq!(reply["result"]["isError"], false);
        assert_eq!(reply, completed);
        assert!(interrupt());
        assert_eq!(
            session.snapshot().frame_count - before.frame_count,
            normal_frames
        );
        assert!(!session.machine().key_pressed(typed));
    }
}

struct Endpoint {
    port: u16,
    token: String,
}

impl Endpoint {
    fn connect(&self) -> TcpStream {
        let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket
    }

    fn header(&self, method: &str, framing: &str) -> String {
        format!(
            "{method} /mcp HTTP/1.1\r\nHost: localhost:{}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n{framing}",
            self.port, self.token,
        )
    }

    fn exchange(&self, header: &str, bytes: &[u8]) -> (u16, Vec<u8>) {
        let mut socket = self.connect();
        socket.write_all(header.as_bytes()).unwrap();
        if let Err(error) = socket.write_all(bytes) {
            assert!(matches!(
                error.kind(),
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
            ));
        }
        read_response(socket)
    }

    fn post(&self, request: &Value) -> (u16, Vec<u8>) {
        let body = request.to_string();
        let header = self.header("POST", &format!("Content-Length: {}\r\n\r\n", body.len()));
        self.exchange(&header, body.as_bytes())
    }

    fn status(&self) -> Value {
        observe(&self.call("status", json!({})))
    }

    fn call(&self, name: &str, arguments: Value) -> Value {
        let (code, body) = self.post(&rpc(8, name, arguments));
        assert_eq!(code, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["id"], 8);
        reply["result"].clone()
    }
}

fn public_endpoint() -> Endpoint {
    Endpoint {
        port: 18801,
        token: env::var("PC88AIR_TEST_LOOPBACK_TOKEN").unwrap(),
    }
}

fn read_response(mut socket: TcpStream) -> (u16, Vec<u8>) {
    let mut bytes = Vec::new();
    if let Err(error) = socket.read_to_end(&mut bytes) {
        assert!(
            error.kind() == ErrorKind::ConnectionReset && bytes.ends_with(b"\r\n\r\n"),
            "{error}: {bytes:?}"
        );
    }
    let boundary = bytes
        .windows(4)
        .position(|part| part == b"\r\n\r\n")
        .unwrap();
    let header = std::str::from_utf8(&bytes[..boundary]).unwrap();
    let code = header
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (code, bytes.split_off(boundary + 4))
}

#[test]
#[ignore = "requires a paused desktop with explicitly enabled local MCP"]
fn public_endpoint_rejects_requests_at_transport_boundaries_without_guest_changes() {
    let endpoint = public_endpoint();
    check_transport_boundaries(&endpoint);
}

/// The server drops connections unanswered until it has noticed that enough
/// of the earlier ones are closed.
fn wait_for_free_connection(endpoint: &Endpoint) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut answered = 0;
    // Two at once: the probe itself may hold the slot that it just found.
    while answered < 2 {
        assert!(Instant::now() < deadline, "no connection became free");
        let probes = [endpoint.connect(), endpoint.connect()];
        answered = probes
            .into_iter()
            .filter_map(|mut socket| {
                let request = endpoint.header("GET", "\r\n");
                socket.write_all(request.as_bytes()).ok()?;
                let mut byte = [0];
                socket.read(&mut byte).ok().filter(|&count| count == 1)
            })
            .count();
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn check_transport_boundaries(endpoint: &Endpoint) {
    let before = endpoint.status();
    assert_eq!(before["real_time"], false);
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let framing = format!("Content-Length: {}\r\n", ping.len());
    let valid = endpoint.header("POST", &format!("{framing}\r\n"));
    let missing = valid
        .lines()
        .filter(|line| !line.starts_with("Authorization:"))
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n";
    let wrong = Endpoint {
        port: endpoint.port,
        token: "invalid".into(),
    }
    .header("POST", &format!("{framing}\r\n"));
    for (request, code) in [(missing, 401), (wrong, 401)] {
        assert_eq!(endpoint.exchange(&request, ping.as_bytes()).0, code);
    }
    let wrong_host = valid.replace("localhost:", "example.invalid:");
    let wrong_origin = endpoint.header(
        "POST",
        &format!("{framing}Origin: http://example.invalid\r\n\r\n"),
    );
    for request in [wrong_host, wrong_origin] {
        assert!((400..500).contains(&endpoint.exchange(&request, ping.as_bytes()).0));
    }
    assert_eq!(
        endpoint.exchange(&endpoint.header("GET", "\r\n"), b"").0,
        405
    );
    let notice = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    assert_eq!(endpoint.post(&notice), (202, Vec::new()));
    for (input, error) in [(b"{".as_slice(), -32700), (b"[]", -32600)] {
        let header = endpoint.header("POST", &format!("Content-Length: {}\r\n\r\n", input.len()));
        let (code, output) = endpoint.exchange(&header, input);
        assert_eq!(code, 200);
        let reply: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(reply["id"], Value::Null);
        assert_eq!(reply["error"]["code"], error);
    }

    let prefix = endpoint.header("POST", &format!("{framing}X-Fill: "));
    for (size, expected) in [(16_384, 200), (16_385, 431)] {
        let header = format!("{prefix}{}\r\n\r\n", "a".repeat(size - prefix.len() - 4));
        assert_eq!(endpoint.exchange(&header, ping.as_bytes()).0, expected);
    }
    for (size, expected) in [(1_048_576, 200), (1_048_577, 413)] {
        let mut body = ping.as_bytes().to_vec();
        body.resize(size, b' ');
        let header = endpoint.header("POST", &format!("Content-Length: {size}\r\n\r\n"));
        assert_eq!(endpoint.exchange(&header, &body).0, expected);
        let mut chunked = Vec::new();
        for chunk in body.chunks(1 << 18) {
            write!(chunked, "{:X}\r\n", chunk.len()).unwrap();
            chunked.extend_from_slice(chunk);
            chunked.extend_from_slice(b"\r\n");
        }
        chunked.extend_from_slice(b"0\r\n\r\n");
        let header = endpoint.header("POST", "Transfer-Encoding: chunked\r\n\r\n");
        assert_eq!(endpoint.exchange(&header, &chunked).0, expected);
    }
    for (partial, deadline) in [("POST /mcp HTTP/1.1\r\n".to_owned(), 5), (valid, 10)] {
        let mut connection = endpoint.connect();
        let start = Instant::now();
        connection.write_all(partial.as_bytes()).unwrap();
        assert_eq!(read_response(connection).0, 408);
        assert!(start.elapsed() >= Duration::from_millis(deadline * 1000 - 250));
    }
    let open: Vec<_> = (0..8).map(|_| endpoint.connect()).collect();
    let mut overflow = endpoint.connect();
    overflow
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    match overflow.read(&mut [0; 1]) {
        Ok(0) => {}
        Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
        result => panic!("unexpected overflow response: {result:?}"),
    }
    for connection in open {
        let _ = connection.shutdown(Shutdown::Both);
    }
    wait_for_free_connection(endpoint);
    assert_eq!(endpoint.status(), before);
}

#[cfg(feature = "loopback")]
#[test]
fn transport_rejections_do_not_reach_the_shared_handler() {
    use pc88_app::Session;
    use pc88_mcp::http::{Credentials, Loopback};

    let credentials = Credentials::generate().unwrap();
    let (mut transport, mut calls) = Loopback::bind(0, &credentials).unwrap();
    let endpoint = Endpoint {
        port: transport.address().port(),
        token: credentials.token().into(),
    };
    assert!(
        Loopback::bind(endpoint.port, &credentials)
            .is_err_and(|error| error.kind() == ErrorKind::AddrInUse)
    );
    let owner = std::thread::spawn(move || {
        let mut session = Session::new(
            BootConfig::default(),
            SessionMode::Paused,
            Default::default(),
            Default::default(),
        );
        let mut handler = Handler::new(&mut session, &FsStorage, &[]);
        let mut processed = 0;
        while let Some(call) = calls.blocking_recv() {
            call.execute(&mut handler);
            processed += 1;
        }
        processed
    });
    check_transport_boundaries(&endpoint);
    transport.stop_accepting();
    assert_eq!(owner.join().unwrap(), 5);
    transport.join().unwrap();
}

#[cfg(feature = "loopback")]
#[test]
fn closing_preserves_accepted_calls_and_refuses_new_admission() {
    use pc88_mcp::http::{Credentials, Loopback};

    let credentials = Credentials::generate().unwrap();
    let (mut transport, mut calls) = Loopback::bind(0, &credentials).unwrap();
    let endpoint = Endpoint {
        port: transport.address().port(),
        token: credentials.token().into(),
    };
    let submit = |id| {
        let mut socket = endpoint.connect();
        let bytes = rpc(id, "run_frames", json!({"frames":1})).to_string();
        socket
            .write_all(
                endpoint
                    .header("POST", &format!("Content-Length: {}\r\n\r\n", bytes.len()))
                    .as_bytes(),
            )
            .unwrap();
        socket.write_all(bytes.as_bytes()).unwrap();
        socket
    };
    let executing = submit(1);
    wait_for_calls(&calls, 1);
    let active = calls.try_recv().unwrap();
    let waiting: Vec<_> = (2..=5).map(submit).collect();
    wait_for_calls(&calls, 4);
    assert_eq!(read_response(submit(6)).0, 503);
    let mut connected = endpoint.connect();
    let body = br#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
    let header = endpoint.header(
        "POST",
        &format!(
            "Expect: 100-continue\r\nContent-Length: {}\r\n\r\n",
            body.len()
        ),
    );
    connected.write_all(header.as_bytes()).unwrap();
    let mut interim = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    connected.read_exact(&mut interim).unwrap();
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    transport.stop_accepting();
    assert!(TcpStream::connect(transport.address()).is_err());
    connected.write_all(body).unwrap();
    assert_eq!(read_response(connected).0, 503);
    active.respond(Some(
        json!({"jsonrpc":"2.0","id":1,"result":{"isError":false}}),
    ));
    let (code, body) = read_response(executing);
    assert_eq!(code, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["result"]["isError"],
        false
    );
    while let Ok(call) = calls.try_recv() {
        call.cancel();
    }
    for (id, socket) in (2..=5).zip(waiting) {
        let (code, body) = read_response(socket);
        assert_eq!(code, 200);
        let response: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(response["id"], id);
        assert_eq!(response["result"]["isError"], true);
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("shutdown")
        );
    }
    let (rebound, _) = Loopback::bind(endpoint.port, &credentials).unwrap();
    transport.join().unwrap();
    rebound.join().unwrap();
}

#[cfg(feature = "loopback")]
fn wait_for_calls<T>(calls: &tokio::sync::mpsc::Receiver<T>, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while calls.len() != count {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(feature = "loopback")]
#[test]
fn transport_does_not_time_out_accepted_work_or_requeue_a_disconnected_call() {
    use std::num::NonZeroU32;

    use pc88_app::Session;
    use pc88_mcp::http::{Credentials, ExecutionUnit, Loopback};

    let credentials = Credentials::generate().unwrap();
    let (mut transport, mut calls) = Loopback::bind(0, &credentials).unwrap();
    let endpoint = Endpoint {
        port: transport.address().port(),
        token: credentials.token().into(),
    };
    let launch = |id, tool| {
        let mut socket = endpoint.connect();
        socket
            .set_read_timeout(Some(Duration::from_secs(18)))
            .unwrap();
        let body = rpc(id, tool, json!({"frames":2})).to_string();
        let head = endpoint.header("POST", &format!("Content-Length: {}\r\n\r\n", body.len()));
        socket.write_all(head.as_bytes()).unwrap();
        socket.write_all(body.as_bytes()).unwrap();
        socket
    };
    let connected = launch(31, "run_frames");
    wait_for_calls(&calls, 1);
    let active = calls.try_recv().unwrap();
    let disconnected = launch(32, "run_frames");
    wait_for_calls(&calls, 1);
    drop(disconnected);
    let mut owner = Session::new(
        BootConfig::default(),
        SessionMode::Paused,
        Default::default(),
        Default::default(),
    );
    owner.execute_frames(NonZeroU32::MIN).unwrap();
    let snapshot = owner.snapshot();

    // The receive deadline has elapsed while the owner still holds the call.
    std::thread::sleep(Duration::from_millis(10_100));
    transport.stop_accepting();
    active.interrupt(ExecutionUnit::Frames, 1, &snapshot);
    let (code, body) = read_response(connected);
    let response: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(code, 200);
    assert_eq!(response["id"], 31);
    assert_eq!(response["result"]["isError"], true);
    assert_eq!(
        observe(&response["result"]),
        json!({
            "reason":"shutdown", "unit":"frames", "completed":1,
            "guest_tick":snapshot.guest_tick.value(), "generation":snapshot.generation,
        })
    );
    let queued = calls.try_recv().unwrap();
    assert_eq!(queued.message()["id"], 32);
    queued.cancel();
    assert_eq!(owner.snapshot(), snapshot);
    assert!(calls.try_recv().is_err());
    transport.join().unwrap();
}

#[test]
#[ignore = "requires the PC88Air and pinned Windows reference desktops"]
fn public_execution_leaves_the_same_run_state_as_the_pinned_windows_reference() {
    let reference = Endpoint {
        port: env::var("PC88AIR_TEST_REFERENCE_PORT")
            .unwrap()
            .parse()
            .unwrap(),
        token: env::var("PC88AIR_TEST_REFERENCE_TOKEN").unwrap(),
    };
    for endpoint in [reference, public_endpoint()] {
        for initially_running in [true, false] {
            for (tool, params, prefix, frames) in [
                ("step", json!({"count":1}), "Executed 1 instruction(s).", 0),
                ("run_frames", json!({"frames":2}), "Ran 2 frame(s).", 2),
            ] {
                let (setup, expected) = if initially_running {
                    ("resume", "Running in real time.")
                } else {
                    ("pause", "Paused.")
                };
                let result = endpoint.call(setup, json!({}));
                assert_eq!(result["isError"], false);
                assert_eq!(result["content"][0]["text"], expected);
                let before = endpoint.status();
                assert_eq!(before["real_time"], initially_running);
                let executed = endpoint.call(tool, params);
                assert_eq!(executed["isError"], false);
                assert!(
                    executed["content"][0]["text"]
                        .as_str()
                        .unwrap()
                        .starts_with(prefix)
                );
                let after = endpoint.status();
                assert_eq!(after["real_time"], false);
                assert!(after["t_states"].as_u64().unwrap() > before["t_states"].as_u64().unwrap());
                if !initially_running {
                    assert_eq!(
                        after["frames_run"].as_u64().unwrap()
                            - before["frames_run"].as_u64().unwrap(),
                        frames
                    );
                }
                assert_eq!(endpoint.status(), after);
            }
        }
    }
}
