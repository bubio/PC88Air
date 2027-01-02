use std::path::PathBuf;

use pc88_app::Session;
use pc88_app::storage::{MediaStorage, RomStorage};
use serde_json::{Map, Value, json};

use crate::catalog::Tool;
use crate::tools;

pub const SUPPORTED_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// Routes individual JSON-RPC messages on the thread that owns the session.
pub struct Handler<'a, S> {
    session: &'a mut Session,
    storage: &'a S,
    rom_directories: &'a [PathBuf],
}

impl<'a, S: MediaStorage + RomStorage> Handler<'a, S> {
    pub fn new(session: &'a mut Session, storage: &'a S, rom_directories: &'a [PathBuf]) -> Self {
        Self {
            session,
            storage,
            rom_directories,
        }
    }

    pub fn handle(&mut self, input: &[u8]) -> Option<Value> {
        match serde_json::from_slice(input) {
            Ok(message) => self.handle_message(&message),
            Err(_) => Some(parse_error()),
        }
    }

    pub fn handle_message(&mut self, message: &Value) -> Option<Value> {
        self.handle_message_until(message, None)
    }

    pub fn handle_message_until(
        &mut self,
        message: &Value,
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Option<Value> {
        let (id, method) = match request_envelope(message) {
            Ok(request) => request,
            Err(response) => return response,
        };
        let empty = Map::new();
        let params = match &message["params"] {
            Value::Object(params) => params,
            Value::Null => &empty,
            _ => return Some(error(id, -32602, "Invalid params: expected an object")),
        };
        let result = match method {
            "initialize" => {
                let version = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .filter(|version| SUPPORTED_VERSIONS.contains(version))
                    .unwrap_or(SUPPORTED_VERSIONS[0]);
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "pc88air", "version": env!("CARGO_PKG_VERSION")},
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({"tools": Tool::catalog(self.session.snapshot().mode)}),
            "tools/call" => {
                let Some(tool) = params
                    .get("name")
                    .and_then(Value::as_str)
                    .and_then(Tool::named)
                else {
                    return Some(error(
                        id,
                        -32602,
                        "Invalid params: missing or unknown tool name",
                    ));
                };
                let arguments = match params.get("arguments") {
                    None | Some(Value::Null) => &empty,
                    Some(Value::Object(arguments)) => arguments,
                    _ => {
                        return Some(error(
                            id,
                            -32602,
                            "Invalid params: arguments must be an object",
                        ));
                    }
                };
                tools::call(
                    tool,
                    arguments,
                    self.session,
                    self.storage,
                    self.rom_directories,
                    interrupt,
                )
            }
            _ => return Some(error(id, -32601, "Method not found")),
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }
}

pub(crate) fn request_envelope(message: &Value) -> Result<(&Value, &str), Option<Value>> {
    let id = &message["id"];
    let reply_id = if id.is_string() || id.is_number() {
        id
    } else {
        &Value::Null
    };
    let invalid = || Some(error(reply_id, -32600, "Invalid Request"));
    if message["jsonrpc"] != "2.0" || !message.is_object() || (!id.is_null() && reply_id.is_null())
    {
        return Err(invalid());
    }
    let Some(method) = message["method"].as_str() else {
        if message.get("method").is_none()
            && (message.get("result").is_some() || message.get("error").is_some())
        {
            return Err(None);
        }
        return Err(invalid());
    };
    if id.is_null() {
        return Err(None);
    }
    Ok((id, method))
}

pub(crate) fn parse_error() -> Value {
    error(&Value::Null, -32700, "Parse error")
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}
