//! Local AF_UNIX client and server using length-prefixed JSON frames.
//! Frames start with a big-endian
//! u32 payload length bounded by MAX_FRAME_BYTES. Reject oversized frames instead of fragmenting
//! them. The transport waits for actual I/O, dispatches responses by request ID and
//! broadcasts events.

use std::collections::HashMap;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, Mutex};

use tp_contract::error::{bad_request, internal, ErrorBody, ErrorCode};
use tp_contract::model::{Capability, DaemonHello, Notice, NoticeSeverity, Topic, ALL_TOPICS};
use tp_contract::protocol::{Event, EventSeq, Frame, Outcome, Request, RequestId, Response};
use tp_contract::MAX_FRAME_BYTES;

/// Number of events retained by the daemon's broadcast channel. Keep this a power
/// of two because Tokio rounds channel capacities up to the next power of two.
pub const EVENT_BACKLOG: usize = 256;

/// Reserve the first two request IDs for the handshake.
const HELLO_REQUEST_ID: RequestId = 1;
const SUBSCRIBE_REQUEST_ID: RequestId = 2;
const FIRST_REQUEST_ID: RequestId = 3;

/// Encode length-prefixed JSON. Oversized payloads immediately produce invalid_request.
pub fn encode(frame: &Frame) -> Result<Vec<u8>, ErrorBody> {
    let body = serde_json::to_vec(frame)
        .map_err(|e| bad_request(format!("Frame serialization failed: {e}")))?;
    let len = u32::try_from(body.len()).map_err(|_| frame_too_big(body.len()))?;
    check_len(len)?;
    let mut bytes = Vec::with_capacity(4 + body.len());
    bytes.extend_from_slice(&len.to_be_bytes());
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

/// Decode a complete Frame including its four-byte prefix. Reject both truncated and trailing
/// bytes.
pub fn decode(bytes: &[u8]) -> Result<Frame, ErrorBody> {
    if bytes.len() < 4 {
        return Err(bad_request(format!(
            "Frame has only {} bytes. A four-byte length prefix is required.",
            bytes.len()
        )));
    }
    let (header, body) = bytes.split_at(4);
    let len = check_len(u32::from_be_bytes([
        header[0], header[1], header[2], header[3],
    ]))? as usize;
    if body.len() != len {
        return Err(bad_request(format!(
            "Length prefix declares {len} bytes, actual payload {} bytes. Fragmentation or trailing bytes are not allowed.",
            body.len()
        )));
    }
    serde_json::from_slice(body).map_err(|e| bad_request(format!("Invalid Frame JSON: {e}")))
}

fn check_len(len: u32) -> Result<u32, ErrorBody> {
    if len > MAX_FRAME_BYTES {
        return Err(frame_too_big(len as usize));
    }
    Ok(len)
}

fn frame_too_big(len: usize) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::InvalidRequest,
        format!("Frame size {len} exceeds the {MAX_FRAME_BYTES}-byte limit. Fragmentation is not allowed."),
    )
}

/// Resolve the same per-user directory as the menu bar app, independent of shell environment.
#[cfg(target_os = "macos")]
pub fn service_socket() -> std::io::Result<PathBuf> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let mut buffer = [0u8; libc::PATH_MAX as usize];
    // SAFETY: confstr writes at most buffer.len() bytes, including the terminating NUL.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if len <= 1 || len > buffer.len() {
        return Err(std::io::Error::other(
            "Could not resolve the macOS user temporary directory",
        ));
    }
    Ok(PathBuf::from(OsStr::from_bytes(&buffer[..len - 1])).join("dev.bespoke.teleport.sock"))
}

/// AF_UNIX server.
pub struct Server {
    listener: UnixListener,
    path: PathBuf,
}

impl Server {
    /// Bind an AF_UNIX listener. Remove an existing socket left by a crash but never replace a file
    /// or directory.
    pub async fn bind(path: &Path) -> Result<Server, ErrorBody> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => {
                std::fs::remove_file(path).map_err(|e| {
                    io_error(
                        format!("Could not remove stale socket {}", path.display()),
                        e,
                    )
                })?;
                tracing::info!(path = %path.display(), "Removed stale socket file");
            }
            Ok(_) => {
                return Err(ErrorBody::new(
                    ErrorCode::Io,
                    format!(
                        "{} already exists and is not a socket. Refusing to replace it.",
                        path.display()
                    ),
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(format!("Could not inspect {}", path.display()), e)),
        }
        let listener = UnixListener::bind(path)
            .map_err(|e| io_error(format!("Could not bind {}", path.display()), e))?;
        // Restrict the socket to mode 0600. ListSubscriptions may return URLs with access tokens,
        // and ordinary umask defaults can leave the socket accessible to other users.
        // If chmod fails, continue serving and warn about the permissions.
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o600);
            if let Err(error) = std::fs::set_permissions(path, mode) {
                tracing::warn!(
                    error = %error,
                    path = %path.display(),
                    "Could not restrict socket permissions to 0600. Other local users may be able to read subscription URLs."
                );
            }
        }
        Ok(Server {
            listener,
            path: path.to_path_buf(),
        })
    }

    /// Accept one independent frame stream. The daemon spawns a task for each connection.
    pub async fn accept(&self) -> Result<Connection, ErrorBody> {
        let (stream, _addr) = self
            .listener
            .accept()
            .await
            .map_err(|e| io_error("Accept failed", e))?;
        Ok(Connection::from_stream(stream))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// One server-side connection. Separate read and write halves allow a single task to select between
/// receiving requests and sending events.
pub struct Connection {
    reader: FrameReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Connection {
    fn from_stream(stream: UnixStream) -> Self {
        let (reader, writer) = stream.into_split();
        Connection {
            reader: FrameReader::new(reader),
            writer,
        }
    }

    /// Read the next frame, cancellation-safely, using FrameReader. EOF, including partial-frame
    /// EOF, returns Io with detail.eof set to true.
    pub async fn next_frame(&mut self) -> Result<Frame, ErrorBody> {
        self.reader.next_frame().await
    }

    pub async fn send(&mut self, frame: Frame) -> Result<(), ErrorBody> {
        write_frame(&mut self.writer, &frame).await
    }
}

/// Connection-owned buffer to keep reads cancellation-safe.
/// Connection::next_frame competes with outgoing events in tokio::select!. Using read_exact with
/// future-local storage could lose a partial frame when that branch is cancelled. Use
/// AsyncReadExt::read and move received bytes directly into self.buffer.
struct FrameReader<R> {
    reader: R,
    buffer: Vec<u8>,
}

impl<R> FrameReader<R>
where
    R: AsyncRead + Unpin,
{
    fn new(reader: R) -> Self {
        FrameReader {
            reader,
            buffer: Vec::new(),
        }
    }

    async fn next_frame(&mut self) -> Result<Frame, ErrorBody> {
        loop {
            if let Some(frame) = take_frame(&mut self.buffer)? {
                return Ok(frame);
            }
            let mut chunk = [0_u8; 8192];
            let read = match self.reader.read(&mut chunk).await {
                Ok(0) => return Err(peer_closed(self.buffer.is_empty())),
                Ok(read) => read,
                Err(error) => return Err(io_error("Socket read failed", error)),
            };
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }
}

/// Extract a complete frame or return Ok(None) for more data. Reject excessive declared lengths
/// immediately.
fn take_frame(buffer: &mut Vec<u8>) -> Result<Option<Frame>, ErrorBody> {
    if buffer.len() < 4 {
        return Ok(None);
    }
    let len = check_len(u32::from_be_bytes([
        buffer[0], buffer[1], buffer[2], buffer[3],
    ]))? as usize;
    let total = 4 + len;
    if buffer.len() < total {
        return Ok(None);
    }
    let frame = decode(&buffer[..total])?;
    buffer.drain(..total);
    Ok(Some(frame))
}

/// A local client. Construction performs hello and verifies the protocol version.
pub struct Client {
    inner: Arc<ClientInner>,
    events: broadcast::WeakSender<Event>,
    reader_task: tokio::task::JoinHandle<()>,
}

type Reply = Result<Response, ErrorBody>;

/// Private replies for a single command, independent of observer subscriptions.
pub struct Replies(mpsc::Receiver<Reply>);

impl Replies {
    pub async fn next_reply(&mut self) -> Reply {
        self.0.recv().await.unwrap_or_else(|| Err(closed_error()))
    }
}

struct ClientInner {
    hello: DaemonHello,
    next_request_id: AtomicU64,
    pending: Mutex<HashMap<RequestId, mpsc::Sender<Reply>>>,
    /// None means the connection closed. Further requests immediately return Io.
    writer: Mutex<Option<OwnedWriteHalf>>,
}

impl Client {
    /// Connect and subscribe to all event topics.
    pub async fn connect(path: &Path, client_version: &str) -> Result<Client, ErrorBody> {
        Self::connect_with_topics(path, client_version, &ALL_TOPICS).await
    }

    /// Subscribe during the handshake so unrelated events never enter the client queue.
    /// An empty list skips the subscription for request-only clients.
    pub async fn connect_with_topics(
        path: &Path,
        client_version: &str,
        topics: &[Topic],
    ) -> Result<Client, ErrorBody> {
        Self::open(path, client_version, topics, false).await
    }

    /// Ask for local component checks only when a user runs diagnostics.
    pub async fn connect_for_diagnostics(
        path: &Path,
        client_version: &str,
    ) -> Result<Client, ErrorBody> {
        Self::open(path, client_version, &[], true).await
    }

    async fn open(
        path: &Path,
        client_version: &str,
        topics: &[Topic],
        diagnostics: bool,
    ) -> Result<Client, ErrorBody> {
        let stream = UnixStream::connect(path)
            .await
            .map_err(|e| io_error(format!("Could not connect to {}", path.display()), e))?;
        let (reader, mut writer) = stream.into_split();
        let mut reader = FrameReader::new(reader);

        // Complete the handshake before starting the read loop so Client always has the daemon's
        // actual hello.
        write_frame(
            &mut writer,
            &Frame::request(
                HELLO_REQUEST_ID,
                Request::Hello {
                    client_version: client_version.to_string(),
                    protocol_version: tp_contract::PROTOCOL_VERSION,
                    diagnostics,
                },
            ),
        )
        .await?;
        let hello = match expect_response(&mut reader, HELLO_REQUEST_ID, "hello").await? {
            Response::Hello(hello) => hello,
            _ => return Err(internal("Unexpected response for hello")),
        };
        if hello.protocol_version != tp_contract::PROTOCOL_VERSION {
            return Err(bad_request(format!(
                "Daemon protocol version {} does not match client protocol version {}. Refusing connection.",
                hello.protocol_version,
                tp_contract::PROTOCOL_VERSION
            )));
        }

        if !topics.is_empty() {
            write_frame(
                &mut writer,
                &Frame::request(
                    SUBSCRIBE_REQUEST_ID,
                    Request::Subscribe {
                        topics: topics.to_vec(),
                    },
                ),
            )
            .await?;
            match expect_response(&mut reader, SUBSCRIBE_REQUEST_ID, "subscribe").await? {
                Response::Subscribed { .. } => {}
                _ => return Err(internal("Unexpected response for subscribe")),
            }
        }

        // Clients can subscribe to state later, so always leave room for a recovered snapshot.
        let (events, _) = broadcast::channel(EVENT_BACKLOG + 1);
        let inner = Arc::new(ClientInner {
            hello,
            next_request_id: AtomicU64::new(FIRST_REQUEST_ID),
            pending: Mutex::new(HashMap::new()),
            writer: Mutex::new(Some(writer)),
        });
        // The socket reader owns the only sender so a daemon exit closes every event stream.
        let subscriptions = events.downgrade();
        let reader_task = tokio::spawn(reader_loop(reader, inner.clone(), events));
        Ok(Client {
            inner,
            events: subscriptions,
            reader_task,
        })
    }

    /// Wait for the first reply only. For commands this is the acceptance decision.
    pub async fn request(&self, request: Request) -> Reply {
        self.replies(request).await?.next_reply().await
    }

    /// Keep the reply stream until the command finishes, even if it finishes before we wake.
    pub async fn submit(&self, request: Request) -> Result<Replies, ErrorBody> {
        let mut replies = self.replies(request).await?;
        match replies.next_reply().await? {
            Response::Accepted => Ok(replies),
            _ => Err(internal("Expected command acceptance")),
        }
    }

    async fn replies(&self, request: Request) -> Result<Replies, ErrorBody> {
        let id = self.inner.next_request_id.fetch_add(1, Ordering::Relaxed);
        // Space for acceptance, at most one result per requested ID and a terminal reply.
        let capacity = match &request {
            Request::ProbeNodes { node_ids } => node_ids.len() + 2,
            _ => 2,
        };
        let (sender, receiver) = mpsc::channel(capacity);
        self.inner.pending.lock().await.insert(id, sender);

        let written = {
            let mut guard = self.inner.writer.lock().await;
            match guard.as_mut() {
                Some(writer) => write_frame(writer, &Frame::request(id, request)).await,
                None => Err(closed_error()),
            }
        };
        if let Err(error) = written {
            self.inner.pending.lock().await.remove(&id);
            return Err(error);
        }

        Ok(Replies(receiver))
    }

    /// Stream subscribed events. Broadcast consumers can lag independently.
    /// Call events() before triggering an operation whose events you need. The daemon does not
    /// replay earlier events. Sequence checking detects gaps in delivery.
    pub fn events(&self) -> broadcast::Receiver<Event> {
        match self.events.upgrade() {
            Some(events) => events.subscribe(),
            None => broadcast::channel(1).1, // Already closed, even for a late subscriber.
        }
    }

    /// Actual daemon version, PID and protocol version from the handshake.
    pub fn hello(&self) -> &DaemonHello {
        &self.inner.hello
    }

    /// Whether the daemon advertised the capability during the handshake.
    pub fn supports(&self, capability: Capability) -> bool {
        self.hello().capabilities.contains(&capability)
    }

    /// Close explicitly: stop the reader, close the writer so the peer sees EOF, then wake pending
    /// requests.
    pub async fn close(self) {
        self.reader_task.abort();
        let half = self.inner.writer.lock().await.take();
        if let Some(mut half) = half {
            let _ = half.shutdown().await;
        }
        self.inner.fail_pending(closed_error()).await;
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Stop the reader even when close was not called explicitly.
        self.reader_task.abort();
    }
}

impl ClientInner {
    /// Resolve all outstanding requests with the same error when their connection fails.
    async fn fail_pending(&self, error: ErrorBody) {
        let waiters: Vec<_> = {
            let mut guard = self.pending.lock().await;
            guard.drain().map(|(_, sender)| sender).collect()
        };
        for sender in waiters {
            let _ = sender.try_send(Err(error.clone()));
        }
    }

    async fn settle(&self, id: RequestId, outcome: Outcome) {
        let waiter = {
            let mut pending = self.pending.lock().await;
            match &outcome {
                Outcome::Ok {
                    response: Response::Accepted | Response::Probe { .. },
                } => pending.get(&id).cloned(),
                _ => pending.remove(&id),
            }
        };
        let result = match outcome {
            Outcome::Ok { response } => Ok(response),
            Outcome::Error { error } => Err(error),
        };
        match waiter {
            Some(sender) => {
                if let Err(mpsc::error::TrySendError::Full(_)) = sender.try_send(result) {
                    self.fail_pending(internal("Too many replies for request"))
                        .await;
                }
            }
            None => {
                // An unmatched response ID invalidates the connection's request mapping. Fail all
                // in-flight requests with Internal.
                tracing::error!(id, "Received a response with no matching request. Failing in-flight requests with Internal.");
                self.fail_pending(internal(format!(
                    "Response ID {id} matches no pending request"
                )))
                .await;
            }
        }
    }
}

fn deliver_event(
    events: &broadcast::Sender<Event>,
    last: &mut Option<EventSeq>,
    seq: EventSeq,
    event: Event,
) {
    if let Some(expected) = last
        .replace(seq)
        .and_then(|n| n.checked_add(1))
        .filter(|n| *n != seq)
    {
        // Emit a local notice for observed gaps. Do not fabricate the missing events.
        tracing::error!(expected, seq, "Event sequence gap");
        let notice = Notice {
            severity: NoticeSeverity::Error,
            code: ErrorCode::Internal,
            message: format!("Event sequence gap: expected {expected}, received {seq}"),
            at_ms: now_ms(),
        };
        let _ = events.send(Event::Notice { notice });
    }
    let _ = events.send(event);
}

/// Sole reader for this connection. Dispatch responses by ID, broadcast events and wake pending
/// callers when the loop ends.
async fn reader_loop(
    mut reader: FrameReader<OwnedReadHalf>,
    inner: Arc<ClientInner>,
    events: broadcast::Sender<Event>,
) {
    let mut last_seq = None;
    loop {
        match reader.next_frame().await {
            Ok(Frame::Response { id, outcome }) => inner.settle(id, outcome).await,
            Ok(Frame::Event { seq, event }) => deliver_event(&events, &mut last_seq, seq, event),
            Ok(Frame::Request { id, .. }) => {
                // A Request on the client side is a protocol error. Record it in the log.
                tracing::error!(
                    id,
                    "Received unexpected Request frame on client connection. Ignoring frame."
                );
            }
            Err(error) => {
                inner.writer.lock().await.take();
                inner.fail_pending(error).await;
                return;
            }
        }
    }
}

/// Wait for the specified response ID during the synchronous handshake.
async fn expect_response<R>(
    reader: &mut FrameReader<R>,
    expected_id: RequestId,
    what: &str,
) -> Result<Response, ErrorBody>
where
    R: AsyncRead + Unpin,
{
    match reader.next_frame().await? {
        Frame::Response { id, outcome } if id == expected_id => match outcome {
            Outcome::Ok { response } => Ok(response),
            Outcome::Error { error } => Err(error),
        },
        Frame::Response { id, .. } => Err(internal(format!(
            "{what} response ID mismatch: expected {expected_id}, received {id}"
        ))),
        Frame::Event { .. } => Err(internal(format!("Received event before {what}"))),
        Frame::Request { .. } => Err(internal(format!("Received request before {what}"))),
    }
}

async fn write_frame<W>(writer: &mut W, frame: &Frame) -> Result<(), ErrorBody>
where
    W: AsyncWrite + Unpin,
{
    let bytes = encode(frame)?;
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| io_error("Frame write failed", e))?;
    writer
        .flush()
        .await
        .map_err(|e| io_error("Frame flush failed", e))
}

fn peer_closed(clean: bool) -> ErrorBody {
    let message = if clean {
        "Peer closed the connection"
    } else {
        "Peer closed the connection before the frame was complete"
    };
    ErrorBody::new(ErrorCode::Io, message)
        .with_detail(serde_json::json!({ "eof": true, "partial_frame": !clean }))
}

fn closed_error() -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, "Connection to daemon is closed")
}

fn io_error(what: impl std::fmt::Display, error: std::io::Error) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, format!("{what}: {error}"))
        .with_detail(serde_json::json!({ "kind": format!("{:?}", error.kind()) }))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}
