//! Opt-in HTTP/1 transport for a desktop session on the IPv4 loopback address.

use std::convert::Infallible;
use std::future::poll_fn;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener as StdListener};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use base64::Engine;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{self, HeaderName, HeaderValue};
use hyper::http::uri::Authority;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{HeaderMap, Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use pc88_app::storage::{MediaStorage, RomStorage};
use pc88_app::{Drive, DriveReservation, RuntimeControl, SessionError, SessionSnapshot};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time;

use crate::Handler;
use crate::handler::{parse_error, request_envelope};
use crate::tools::shutdown_text;

pub use pc88_app::ExecutionUnit;

pub const PORT: u16 = 18_801;
const CONNECTIONS: usize = 8;
const WAITING: usize = 4;
const HEADER_BYTES: usize = 16 * 1024;
const BODY_BYTES: usize = 1024 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const BODY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct Credentials(String);

impl Credentials {
    pub fn generate() -> io::Result<Self> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Self(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
        ))
    }

    pub fn token(&self) -> &str {
        &self.0
    }
}

/// A queued message. Dropping the client does not remove accepted work.
pub struct Call {
    message: Value,
    reply: oneshot::Sender<Option<Value>>,
    reservation: Option<DriveReservation>,
}

impl Call {
    pub fn message(&self) -> &Value {
        &self.message
    }

    pub fn execute(self, handler: &mut Handler<'_, impl MediaStorage + RomStorage>) {
        let reply = handler.handle_message(&self.message);
        self.respond(reply);
    }

    pub fn execute_until(
        self,
        handler: &mut Handler<'_, impl MediaStorage + RomStorage>,
        interrupt: &dyn Fn() -> bool,
    ) {
        let reply = handler.handle_message_until(&self.message, Some(interrupt));
        self.respond(reply);
    }

    pub fn respond(self, response: Option<Value>) {
        drop(self.reservation);
        let _ = self.reply.send(response);
    }

    /// Sends the owner's committed progress at a shutdown boundary.
    pub fn interrupt(self, unit: ExecutionUnit, completed: u32, snapshot: &SessionSnapshot) {
        let content = shutdown_text(unit, completed, snapshot);
        let response = json!({
            "jsonrpc":"2.0", "id":self.message["id"],
            "result":{"isError":true,"content":[{"type":"text","text":content}]},
        });
        self.respond(Some(response));
    }

    pub fn cancel(self) {
        let id = &self.message["id"];
        let response = if id.is_null() {
            None
        } else if self.message["method"] == "tools/call" {
            Some(json!({
                "jsonrpc":"2.0", "id":id,
                "result":{"isError":true,"content":[{"type":"text","text":"Canceled: shutdown"}]},
            }))
        } else {
            Some(json!({
                "jsonrpc":"2.0", "id":id,
                "error":{"code":-32000,"message":"Canceled: shutdown"},
            }))
        };
        self.respond(response);
    }
}

type Admission = Arc<Mutex<Option<mpsc::Sender<Call>>>>;
pub type Calls = mpsc::Receiver<Call>;

pub struct Loopback {
    address: SocketAddrV4,
    admission: Admission,
    stop: watch::Sender<bool>,
    listener_closed: Option<std_mpsc::Receiver<()>>,
    worker: Option<JoinHandle<io::Result<()>>>,
}

impl Loopback {
    /// Begins listening on IPv4 loopback. The owner executes calls in receive order.
    pub fn bind(port: u16, credentials: &Credentials) -> io::Result<(Self, Calls)> {
        Self::bind_controlled(port, credentials, RuntimeControl::default())
    }

    /// Shares admission state with the desktop runtime.
    pub fn bind_controlled(
        port: u16,
        credentials: &Credentials,
        control: RuntimeControl,
    ) -> io::Result<(Self, Calls)> {
        let listener = StdListener::bind((Ipv4Addr::LOCALHOST, port))?;
        listener.set_nonblocking(true)?;
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.local_addr()?.port());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (calls, receiver) = mpsc::channel(WAITING);
        let admission = Arc::new(Mutex::new(Some(calls)));
        let (stop, stopping) = watch::channel(false);
        let (closed, listener_closed) = std_mpsc::channel();
        let service = Arc::new(Service {
            address,
            authorization: format!("Bearer {}", credentials.token()),
            admission: Arc::clone(&admission),
            control,
        });
        let worker = thread::Builder::new()
            .name("pc88-mcp-http".into())
            .spawn(move || {
                runtime.block_on(async {
                    let listener = TcpListener::from_std(listener)?;
                    accept(listener, service, stopping, closed).await
                })
            })?;
        Ok((
            Self {
                address,
                admission,
                stop,
                listener_closed: Some(listener_closed),
                worker: Some(worker),
            },
            receiver,
        ))
    }

    pub fn address(&self) -> SocketAddrV4 {
        self.address
    }

    /// Stops admission and releases the port. Accepted calls still own their responses.
    pub fn stop_accepting(&mut self) {
        self.signal_stop();
        if let Some(closed) = self.listener_closed.take() {
            let _ = closed.recv();
        }
    }

    /// Joins the transport after the owner has answered or canceled its accepted calls.
    pub fn join(mut self) -> io::Result<()> {
        self.stop_accepting();
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| io::Error::other("MCP transport thread panicked"))??;
        }
        Ok(())
    }

    fn signal_stop(&self) {
        self.admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let _ = self.stop.send(true);
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.signal_stop();
    }
}

struct Service {
    address: SocketAddrV4,
    authorization: String,
    admission: Admission,
    control: RuntimeControl,
}

async fn accept(
    listener: TcpListener,
    service: Arc<Service>,
    mut stopping: watch::Receiver<bool>,
    closed: std_mpsc::Sender<()>,
) -> io::Result<()> {
    let slots = Arc::new(Semaphore::new(CONNECTIONS));
    let mut clients = JoinSet::new();
    let result = loop {
        tokio::select! {
            biased;
            _ = stopping.changed() => break Ok(()),
            () = poll_fn(|context| service.control.poll_closing(context)) => break Ok(()),
            _ = clients.join_next(), if !clients.is_empty() => {}
            result = listener.accept() => {
                let (stream, peer) = match result {
                    Ok(connection) => connection,
                    Err(error) => break Err(error),
                };
                if !peer.ip().is_loopback() {
                    continue;
                }
                if let Ok(slot) = Arc::clone(&slots).try_acquire_owned() {
                    let service = Arc::clone(&service);
                    clients.spawn(async move {
                        let _slot = slot;
                        serve_connection(stream, service).await;
                    });
                }
            }
        }
    };
    drop(listener);
    service
        .admission
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    let _ = closed.send(());
    while clients.join_next().await.is_some() {}
    result
}

async fn serve_connection(stream: TcpStream, service: Arc<Service>) {
    let mut connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_headers(HEADER_BYTES / 4)
        .max_header_size(HEADER_BYTES)
        .serve_connection(
            TokioIo::new(stream),
            service_fn(move |request| {
                let service = Arc::clone(&service);
                Box::pin(async move { Ok::<_, Infallible>(service.request(request).await) })
            }),
        );
    let finished = poll_fn(|cx| connection.poll_without_shutdown(cx)).await;
    let mut socket = connection.into_parts().io.into_inner();
    if finished.is_err_and(|error| error.is_timeout()) {
        let _ = socket
            .write_all(
                b"HTTP/1.1 408 Request Timeout\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            )
            .await;
    }
    if socket.shutdown().await.is_ok() {
        // Let the peer read the rejection before closing with unread input.
        let _ = time::timeout(
            Duration::from_millis(250),
            tokio::io::copy(&mut socket, &mut tokio::io::sink()),
        )
        .await;
    }
}

impl Service {
    async fn request(&self, request: Request<Incoming>) -> Response<Full<Bytes>> {
        if !self.accepting() {
            return close(StatusCode::SERVICE_UNAVAILABLE);
        }
        if !self.valid_authority(request.headers()) {
            return close(StatusCode::FORBIDDEN);
        }
        let authorized = single_header(request.headers(), header::AUTHORIZATION)
            .is_some_and(|value| bool::from(value.as_bytes().ct_eq(self.authorization.as_bytes())));
        if !authorized {
            return close(StatusCode::UNAUTHORIZED);
        }
        if request.uri().authority().is_some()
            || request.uri().path_and_query().map(|value| value.as_str()) != Some("/mcp")
        {
            return close(StatusCode::NOT_FOUND);
        }
        if request.method() != Method::POST {
            let mut response = close(StatusCode::METHOD_NOT_ALLOWED);
            response
                .headers_mut()
                .insert(header::ALLOW, HeaderValue::from_static("POST"));
            return response;
        }
        let body = match time::timeout(BODY_TIMEOUT, read_body(request.into_body())).await {
            Ok(Ok(body)) => body,
            Ok(Err(status)) => return close(status),
            Err(_) => return close(StatusCode::REQUEST_TIMEOUT),
        };
        if !self.accepting() {
            return close(StatusCode::SERVICE_UNAVAILABLE);
        }
        let Ok(message) = serde_json::from_slice(&body) else {
            return json_response(parse_error());
        };
        if let Err(result) = request_envelope(&message) {
            return match result {
                Some(value) => json_response(value),
                None => response(StatusCode::ACCEPTED, Bytes::new()),
            };
        }
        let (reply, result) = oneshot::channel();
        {
            let admission = self
                .admission
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(queue) = admission.as_ref().filter(|_| !self.control.is_closing()) else {
                return close(StatusCode::SERVICE_UNAVAILABLE);
            };
            let Ok(slot) = queue.try_reserve() else {
                return close(StatusCode::SERVICE_UNAVAILABLE);
            };
            let reservation = if let Some(drive) = media_drive(&message) {
                let Some(reservation) = self.control.reserve(drive) else {
                    return json_response(json!({
                        "jsonrpc":"2.0", "id":message["id"],
                        "result":{"isError":true,"content":[{"type":"text","text":SessionError::DriveReserved(drive).to_string()}]},
                    }));
                };
                Some(reservation)
            } else {
                None
            };
            slot.send(Call {
                message,
                reply,
                reservation,
            });
        }
        let mut response = match result.await {
            Ok(Some(value)) => json_response(value),
            Ok(None) => response(StatusCode::ACCEPTED, Bytes::new()),
            Err(_) => return close(StatusCode::SERVICE_UNAVAILABLE),
        };
        if !self.accepting() {
            response
                .headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
        }
        response
    }

    fn accepting(&self) -> bool {
        !self.control.is_closing()
            && self
                .admission
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
    }

    fn valid_authority(&self, headers: &HeaderMap) -> bool {
        if !single_header(headers, header::HOST)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| self.local_authority(value))
        {
            return false;
        }
        if !headers.contains_key(header::ORIGIN) {
            return true;
        }
        single_header(headers, header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("http://"))
            .is_some_and(|value| self.local_authority(value))
    }

    fn local_authority(&self, value: &str) -> bool {
        let Ok(authority) = value.parse::<Authority>() else {
            return false;
        };
        !value.contains('@')
            && authority.port().map_or(80, |port| port.as_u16()) == self.address.port()
            && (authority.host().eq_ignore_ascii_case("localhost")
                || authority
                    .host()
                    .parse::<Ipv4Addr>()
                    .is_ok_and(|ip| ip == *self.address.ip()))
    }
}

fn media_drive(message: &Value) -> Option<Drive> {
    if message["method"] != "tools/call"
        || !matches!(
            message["params"]["name"].as_str(),
            Some("mount_disk" | "eject_disk" | "set_write_protect")
        )
    {
        return None;
    }
    match message["params"]["arguments"]["drive"].as_u64()? {
        1 => Some(Drive::One),
        2 => Some(Drive::Two),
        _ => None,
    }
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> Option<&HeaderValue> {
    let values = headers.get_all(name);
    let mut values = values.iter();
    values.next().filter(|_| values.next().is_none())
}

async fn read_body(mut body: Incoming) -> Result<Vec<u8>, StatusCode> {
    if body.size_hint().lower() > BODY_BYTES as u64 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut output = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.map_err(|_| StatusCode::BAD_REQUEST)?.into_data() {
            if data.len() > BODY_BYTES - output.len() {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            output.extend_from_slice(&data);
        }
    }
    Ok(output)
}

fn response(status: StatusCode, bytes: Bytes) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(bytes));
    *response.status_mut() = status;
    response
}

fn json_response(value: Value) -> Response<Full<Bytes>> {
    let mut reply = response(StatusCode::OK, Bytes::from(value.to_string()));
    reply.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    reply
}

fn close(status: StatusCode) -> Response<Full<Bytes>> {
    let mut reply = response(status, Bytes::new());
    reply
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    reply
}
