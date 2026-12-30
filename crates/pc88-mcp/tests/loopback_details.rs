//! Addressing, drive reservations and shutdown of the loopback transport.
#![cfg(feature = "loopback")]

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddrV4, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use pc88_app::{BootConfig, Session, SessionMode};
use pc88_mcp::Handler;
use pc88_mcp::http::{Calls, Credentials, Loopback};
use pc88_storage::FsStorage;
use serde_json::{Value, json};

const PATIENCE: Duration = Duration::from_secs(10);
const PING: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

struct Server {
    transport: Loopback,
    calls: Calls,
    token: String,
}

/// One HTTP response, with its header in lower case.
struct Reply {
    code: u16,
    header: String,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

impl Server {
    fn start() -> Self {
        let credentials = Credentials::generate().unwrap();
        let (transport, calls) = Loopback::bind(0, &credentials).unwrap();
        Self {
            transport,
            calls,
            token: credentials.token().into(),
        }
    }

    fn port(&self) -> u16 {
        self.transport.address().port()
    }

    fn connect(&self) -> TcpStream {
        let socket = TcpStream::connect(self.transport.address()).unwrap();
        socket.set_read_timeout(Some(PATIENCE)).unwrap();
        socket
    }

    fn request(&self, line: &str, host: &str, body: &str) -> String {
        format!(
            "{line} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n{body}",
            self.token,
            body.len()
        )
    }

    fn post(&self, body: &str) -> String {
        self.request("POST /mcp", &format!("localhost:{}", self.port()), body)
    }

    /// Sends a message without waiting for its reply.
    fn submit(&self, message: &Value) -> TcpStream {
        let mut socket = self.connect();
        socket
            .write_all(self.post(&message.to_string()).as_bytes())
            .unwrap();
        socket
    }

    fn wait_for_calls(&self, count: usize) {
        let end = Instant::now() + PATIENCE;
        while self.calls.len() != count {
            assert!(Instant::now() < end, "{} calls", self.calls.len());
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn exchange(&self, request: &str) -> Reply {
        let mut socket = self.connect();
        socket.write_all(request.as_bytes()).unwrap();
        read_reply(&mut socket)
    }
}

/// Reads one response and leaves the connection open.
fn read_reply(socket: &mut TcpStream) -> Reply {
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        header.push(byte[0]);
    }
    let header = String::from_utf8(header).unwrap().to_ascii_lowercase();
    let length = header
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; length];
    socket.read_exact(&mut body).unwrap();
    Reply {
        code: header.split(' ').nth(1).unwrap().parse().unwrap(),
        header,
        body,
    }
}

fn tool(id: u32, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}})
}

fn text(reply: &Reply) -> String {
    let reply = reply.json();
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn each_server_gets_its_own_256_bit_token() {
    let tokens = [(); 2].map(|()| Credentials::generate().unwrap().token().to_owned());
    assert_ne!(tokens[0], tokens[1]);
    for token in tokens {
        // 32 bytes in Base64 without padding.
        assert_eq!(token.len(), 43);
    }
}

#[test]
fn only_the_server_s_own_loopback_address_and_path_are_served() {
    let mut server = Server::start();
    let port = server.port();
    let local = format!("127.0.0.1:{port}");
    let absolute = format!("POST http://{local}/mcp");
    let user = format!("user@{local}");
    let requests: Vec<_> = [
        ("POST /mcp", local.as_str(), None),
        ("POST /mcp", &format!("LOCALHOST:{port}"), None),
        ("POST /mcp", &format!("127.0.0.2:{port}"), Some(403)),
        ("POST /mcp", &format!("127.0.0.1:{}", port ^ 1), Some(403)),
        ("POST /mcp", "127.0.0.1", Some(403)),
        ("POST /mcp", &user, Some(403)),
        (&absolute, &local, Some(404)),
        ("POST /", &local, Some(404)),
        ("POST /mcp?a=1", &local, Some(404)),
    ]
    .into_iter()
    .map(|(line, host, code)| (server.request(line, host, PING), code))
    .collect();
    for (request, code) in requests {
        if let Some(code) = code {
            assert_eq!(server.exchange(&request).code, code, "{request}");
        } else {
            let mut socket = server.connect();
            socket.write_all(request.as_bytes()).unwrap();
            let call = server.calls.blocking_recv().unwrap();
            call.respond(Some(json!({})));
            assert_eq!(read_reply(&mut socket).code, 200, "{request}");
        }
    }
    assert!(server.calls.try_recv().is_err());
}

#[test]
fn a_waiting_media_call_reserves_its_drive() {
    let mut server = Server::start();
    let eject = |id, drive| tool(id, "eject_disk", json!({"drive":drive}));
    let mut waiting = Vec::new();
    for (count, message) in [
        eject(1, 1),
        eject(2, 2),
        // Neither of these changes a disk.
        tool(3, "status", json!({"drive":1})),
        json!({"jsonrpc":"2.0","id":4,"method":"other","params":{"name":"eject_disk","arguments":{"drive":1}}}),
    ]
    .iter()
    .enumerate()
    {
        waiting.push(server.submit(message));
        server.wait_for_calls(count + 1);
    }
    let first = server.calls.try_recv().unwrap();
    for (name, drive) in [
        ("mount_disk", 1),
        ("eject_disk", 2),
        ("set_write_protect", 1),
    ] {
        let message = tool(9, name, json!({"drive":drive}));
        let reply = server.exchange(&server.post(&message.to_string()));
        assert_eq!(reply.json()["id"], 9);
        assert_eq!(reply.json()["result"]["isError"], true);
        assert_eq!(text(&reply), format!("drive {drive} is busy"));
    }
    // The answer frees the drive.
    first.respond(Some(json!({"done":1})));
    assert_eq!(read_reply(&mut waiting[0]).json(), json!({"done":1}));
    waiting.push(server.submit(&eject(5, 1)));
    server.wait_for_calls(4);
}

#[test]
fn a_call_executes_until_it_is_interrupted() {
    let mut server = Server::start();
    let mut session = Session::new(
        BootConfig::default(),
        SessionMode::Paused,
        Default::default(),
        Default::default(),
    );
    let mut handler = Handler::new(&mut session, &FsStorage, &[]);
    for (interrupted, expected) in [
        (false, "Ran 2 frame(s)."),
        (true, "\"reason\":\"shutdown\""),
    ] {
        let mut socket = server.submit(&tool(1, "run_frames", json!({"frames":2})));
        let call = server.calls.blocking_recv().unwrap();
        call.execute_until(&mut handler, &|| interrupted);
        let reply = read_reply(&mut socket);
        assert!(text(&reply).contains(expected), "{}", text(&reply));
    }
    assert_eq!(session.snapshot().frame_count, 2);
}

#[test]
fn an_open_connection_is_told_to_close_once_the_server_stops() {
    let mut server = Server::start();
    let ping = server.post(PING);
    let mut busy = server.connect();
    busy.write_all(ping.as_bytes()).unwrap();
    let call = server.calls.blocking_recv().unwrap();
    call.respond(Some(json!({})));
    let reply = read_reply(&mut busy);
    assert!(
        !reply.header.contains("connection: close"),
        "{}",
        reply.header
    );
    let mut idle = server.connect();
    idle.write_all(ping.as_bytes()).unwrap();
    let call = server.calls.blocking_recv().unwrap();
    call.respond(Some(json!({})));
    read_reply(&mut idle);

    busy.write_all(ping.as_bytes()).unwrap();
    let call = server.calls.blocking_recv().unwrap();
    server.transport.stop_accepting();
    call.respond(Some(json!({})));
    let reply = read_reply(&mut busy);
    assert_eq!(reply.code, 200);
    assert!(
        reply.header.contains("connection: close"),
        "{}",
        reply.header
    );
    // Stopping comes before any other reason to refuse a request.
    let get = ping.replacen("POST", "GET", 1);
    idle.write_all(get.as_bytes()).unwrap();
    assert_eq!(read_reply(&mut idle).code, 503);
}

fn refuses_connections(address: SocketAddrV4) -> bool {
    TcpStream::connect(address).is_err_and(|error| error.kind() == ErrorKind::ConnectionRefused)
}

#[test]
fn joining_waits_until_the_open_connections_have_ended() {
    let mut server = Server::start();
    let address = server.transport.address();
    let ping = server.post(PING);
    let mut idle = server.connect();
    idle.write_all(ping.as_bytes()).unwrap();
    let call = server.calls.blocking_recv().unwrap();
    call.respond(Some(json!({})));
    read_reply(&mut idle);
    // The next request on the connection stays unfinished.
    idle.write_all(&ping.as_bytes()[..20]).unwrap();
    let closing = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        let closed = Instant::now();
        drop(idle);
        closed
    });
    server.transport.join().unwrap();
    let joined = Instant::now();
    assert!(joined >= closing.join().unwrap());
    assert!(refuses_connections(address));
}

#[test]
fn dropping_the_server_ends_its_calls_and_frees_the_port() {
    let Server {
        transport,
        mut calls,
        ..
    } = Server::start();
    let address = transport.address();
    drop(transport);
    let end = Instant::now() + PATIENCE;
    while !refuses_connections(address) {
        assert!(Instant::now() < end, "the port is still open");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(calls.blocking_recv().is_none());
}
