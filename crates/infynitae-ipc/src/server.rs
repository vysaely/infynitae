//! The shell server (C7.1, C7.3, OBJ-31): connections, their requests in order, replies, and the
//! event stream of subscribers.
//!
//! Threads do the socket I/O only: one acceptor, and per connection a reader (lines in) and a
//! writer (lines out). Every request is executed on the compositor's thread, in
//! [`ShellServer::service`], which is the only code that holds the `ShellPort` (C7.4: `!Send`, it
//! never leaves that thread). A blocked shell never blocks the compositor: replies and events go
//! through a bounded queue, and a shell that lets it fill is disconnected (it re-syncs with a
//! Snapshot when it reconnects, C7.3). The threads wake the compositor's loop through `wake`;
//! nothing runs while no shell sends anything (INV-IDLE-1).

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use infynitae_core::input::keys::{KeyCapture, format_chord};
use infynitae_core::protocol::Effect;
use infynitae_core::{Core, ShellCommand, ShellError, ShellPort, ShellStream};

use crate::json::Value;
use crate::model::Model;
use crate::protocol::{self, MAX_LINE, Request, RequestError};

/// How many lines may wait for one shell before it is disconnected.
pub const OUTBOX: usize = 1024;

/// Maximum wait for `capture-chord` before timing out (`error: "timeout"`).
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

/// Connections open at once (each has two threads). One more is closed at once; the acceptor
/// goes on (owner, 2026-10-31). A shell needs one or two.
pub const MAX_CONNECTIONS: usize = 64;

/// Wakes the compositor's loop (a loop ping); called from the I/O threads.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Decides whether a connection is admitted (C7.1: the peer's uid); runs on the acceptor thread.
pub type Admit = Box<dyn Fn(&UnixStream) -> bool + Send>;

enum Inbound {
    Opened {
        id: u64,
        out: SyncSender<String>,
        stream: UnixStream,
    },
    Line(u64, String),
    Closed(u64),
}

struct Conn {
    id: u64,
    out: SyncSender<String>,
    stream: UnixStream,
    subscribed: bool,
    /// This connection opened a shell stream that it has not ended.
    streaming: bool,
}

struct Acceptor {
    path: PathBuf,
    stop: Arc<AtomicBool>,
}

/// What one service round did, for the loop.
#[derive(Debug, Default)]
pub struct Serviced {
    /// Core's effects of the commands executed, in order, for the adapter to apply.
    pub effects: Vec<Effect>,
    /// A command changed state (what is shown may have changed: the loop asks for a frame).
    pub changed: bool,
    /// A shell asked to lock the session (`lock`): the adapter locks.
    pub lock: bool,
    /// What shells asked of the adapter besides (night light, keyboard layout), in order.
    pub asks: Vec<crate::protocol::Ask>,
}

/// The shell server: owner of the `ShellPort` (C7.1) and of every connection's state (OBJ-31).
struct PendingCapture {
    conn_id: u64,
    req_id: Value,
    deadline: Instant,
}

pub struct ShellServer {
    port: ShellPort,
    wake: Wake,
    tx: SyncSender<Inbound>,
    rx: Receiver<Inbound>,
    next_id: Arc<Mutex<u64>>,
    conns: Vec<Conn>,
    /// The last copy the shells were given (or `None` before the first): events are its diff.
    model: Option<Model>,
    generation: u64,
    acceptor: Option<Acceptor>,
    /// Connections whose reader still runs (`MAX_CONNECTIONS`).
    live: Arc<std::sync::atomic::AtomicUsize>,
    /// The session is locked (`set_locked`).
    locked: bool,
    /// Subscribers are brought up to date at most this often (`set_refresh_every`; zero: on
    /// every `service`, as the tests drive it).
    refresh_every: Duration,
    /// The next time they may be (set by each refresh).
    next_refresh: Option<Instant>,
    /// A `service` came before `next_refresh`: Core may have changed since the last refresh, and
    /// one is owed at `next_refresh` (`wake_at`).
    refresh_owed: bool,
    /// In-flight `capture-chord` request (at most one at a time).
    capture: Option<PendingCapture>,
    capture_timeout: Duration,
    /// The clipboard history the adapter last gave (`set_clipboard`), as `clipboard` answers it.
    clipboard: Value,
}

impl ShellServer {
    /// `ipc::serve(ShellPort)` (C7.4): the port is consumed; no connection exists yet.
    pub fn new(port: ShellPort, wake: Wake) -> ShellServer {
        let (tx, rx) = mpsc::sync_channel(1024);
        ShellServer {
            port,
            wake,
            tx,
            rx,
            next_id: Arc::new(Mutex::new(1)),
            conns: Vec::new(),
            model: None,
            generation: 0,
            locked: false,
            refresh_every: Duration::ZERO,
            next_refresh: None,
            refresh_owed: false,
            live: Arc::default(),
            acceptor: None,
            capture: None,
            capture_timeout: CAPTURE_TIMEOUT,
            clipboard: Value::Arr(Vec::new()),
        }
    }

    /// Accepts connections on `listener` (bound at `path`), each admitted by `admit`.
    pub fn listen(&mut self, listener: UnixListener, path: PathBuf, admit: Admit) {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, wake, ids, stop_t) = (
            self.tx.clone(),
            self.wake.clone(),
            self.next_id.clone(),
            stop.clone(),
        );
        let live = self.live.clone();
        // the acceptor never ends before the server: a refused or failed connection is dropped
        let spawned = std::thread::Builder::new()
            .name("shell-accept".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    let Ok(stream) = stream else { continue };
                    if !admit(&stream) {
                        continue; // dropped: closed without a word
                    }
                    if live.load(Ordering::Acquire) >= MAX_CONNECTIONS {
                        continue; // too many open: closed at once
                    }
                    open(stream, &tx, &wake, &ids, &live);
                }
            });
        if let Err(e) = spawned {
            eprintln!("[infynitae] Shell socket: cannot start its acceptor: {e}");
        }
        self.acceptor = Some(Acceptor { path, stop: stop_t });
    }

    /// Adds a connection already admitted (a test's socket pair, or a launcher's).
    pub fn connect(&mut self, stream: UnixStream) {
        open(stream, &self.tx, &self.wake, &self.next_id, &self.live);
    }

    /// How many connections are open.
    pub fn connections(&self) -> usize {
        self.conns.len()
    }

    /// The current generation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Runs, on the compositor's thread, everything the shells sent since the last call, in
    /// arrival order (per connection: the order sent, C7.3), then brings the subscribers up to
    /// date. Call it after every loop dispatch; it does nothing when nothing arrived and nobody
    /// subscribes.
    /// The session's lock state for the next copies (the adapter's, given before `service`).
    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    /// Subscribers' events at most once per `every` instead of on every `service`: what changed
    /// in between goes out together, at the next `service` after it (`wake_at` says when).
    /// Requests are answered at once, from a fresh copy, whatever this is.
    pub fn set_refresh_every(&mut self, every: Duration) {
        self.refresh_every = every;
    }

    /// Overrides the `capture-chord` timeout (default 10 s); useful for unit tests.
    pub fn set_capture_timeout(&mut self, timeout: Duration) {
        self.capture_timeout = timeout;
    }

    /// The clipboard history as the adapter holds it now (an array of entries).
    pub fn set_clipboard(&mut self, entries: Value) {
        self.clipboard = entries;
    }

    /// When the loop must turn so subscribers get what changed (`None`: nothing is owed). A loop
    /// with nothing happening sleeps after that one turn (INV-IDLE-1).
    pub fn wake_at(&self) -> Option<Instant> {
        let refresh = self.refresh_owed.then_some(self.next_refresh).flatten();
        let capture = self.capture.as_ref().map(|c| c.deadline);
        match (refresh, capture) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn service(&mut self, core: &mut Core) -> Serviced {
        let mut done = Serviced::default();
        const MAX_PER_TURN: usize = 64;
        let mut processed = 0;
        while processed < MAX_PER_TURN {
            let Ok(msg) = self.rx.try_recv() else {
                break;
            };
            processed += 1;
            match msg {
                Inbound::Opened { id, out, stream } => self.conns.push(Conn {
                    id,
                    out,
                    stream,
                    subscribed: false,
                    streaming: false,
                }),
                Inbound::Closed(id) => self.close(id, core, &mut done),
                Inbound::Line(id, line) => {
                    if self.conns.iter().any(|c| c.id == id) {
                        self.request(id, &line, core, &mut done);
                    }
                }
            }
        }
        if processed == MAX_PER_TURN {
            (self.wake)();
        }
        if self.conns.iter().any(|c| c.subscribed) {
            if core.window_menu().is_none()
                && core.desktop_menu().is_none()
                && self.next_refresh.is_some_and(|t| Instant::now() < t)
            {
                self.refresh_owed = true;
            } else {
                self.refresh(core, &mut done);
            }
        } else {
            self.refresh_owed = false;
        }
        self.service_capture(core, &mut done);
        done
    }

    fn request(&mut self, id: u64, line: &str, core: &mut Core, done: &mut Serviced) {
        if !self.conns.iter().any(|c| c.id == id) {
            return;
        }
        let (rid, req) = protocol::parse_request(line, core);
        let reply = match req {
            Err(e) => protocol::error_reply(rid, e),
            Ok(Request::CaptureChord) => {
                if self.capture.is_some() || !core.begin_key_capture() {
                    protocol::error_reply(rid, RequestError::Busy)
                } else {
                    self.capture = Some(PendingCapture {
                        conn_id: id,
                        req_id: rid,
                        deadline: Instant::now() + self.capture_timeout,
                    });
                    return;
                }
            }
            Ok(Request::Snapshot) => {
                let g = self.refresh(core, done);
                protocol::ok_reply(rid, g, self.model.as_ref().map(Model::to_value))
            }
            Ok(Request::Lock) => {
                done.lock = true;
                done.changed = true;
                protocol::ok_reply(rid, self.generation, None)
            }
            Ok(Request::Ask(ask)) => {
                done.asks.push(ask);
                done.changed = true;
                protocol::ok_reply(rid, self.generation, None)
            }
            Ok(Request::Layers) => {
                protocol::ok_reply(rid, self.generation, Some(crate::model::layers(core)))
            }
            Ok(Request::Clipboard) => protocol::ok_reply(
                rid,
                self.generation,
                Some(Value::obj([("clipboard", self.clipboard.clone())])),
            ),
            Ok(Request::Subscribe) => {
                // the events up to this generation go to the subscribers there were; this one
                // starts from the snapshot it is given
                let g = self.refresh(core, done);
                if let Some(c) = self.conns.iter_mut().find(|c| c.id == id) {
                    c.subscribed = true;
                }
                protocol::ok_reply(rid, g, self.model.as_ref().map(Model::to_value))
            }
            Ok(Request::Unsubscribe) => {
                if let Some(c) = self.conns.iter_mut().find(|c| c.id == id) {
                    c.subscribed = false;
                }
                protocol::ok_reply(rid, self.generation, None)
            }
            // one shell stream at a time: Core has one ShellStream epoch, and a second shell's
            // steps would join (and its end would settle) the first shell's stream
            Ok(Request::Command(cmd))
                if stream_of(&cmd) != ShellStream::Atomic
                    && self.conns.iter().any(|c| c.id != id && c.streaming) =>
            {
                protocol::error_reply(rid, RequestError::Shell(ShellError::Busy))
            }
            // a stream can only be stepped or ended by the live connection that began it
            Ok(Request::Command(cmd))
                if matches!(stream_of(&cmd), ShellStream::Step | ShellStream::End)
                    && !self.conns.iter().any(|c| c.id == id && c.streaming) =>
            {
                protocol::error_reply(rid, RequestError::Shell(ShellError::Refused))
            }
            Ok(Request::Command(cmd)) => match core.shell_command(&mut self.port, cmd) {
                Ok(fx) => {
                    done.effects.extend(fx);
                    done.changed = true;
                    if let Some(c) = self.conns.iter_mut().find(|c| c.id == id) {
                        match stream_of(&cmd) {
                            ShellStream::Begin | ShellStream::Step => c.streaming = true,
                            ShellStream::End => c.streaming = false,
                            ShellStream::Atomic => {}
                        }
                    }
                    let g = self.refresh(core, done);
                    protocol::ok_reply(rid, g, None)
                }
                Err(e) => protocol::error_reply(rid, RequestError::Shell(e)),
            },
        };
        self.send(id, reply, core, done);
    }

    /// Compares Core's state with the last copy; when it changed, the generation advances and the
    /// subscribers get the events, stamped with it. Returns the current generation.
    fn refresh(&mut self, core: &mut Core, done: &mut Serviced) -> u64 {
        self.refresh_owed = false;
        if !self.refresh_every.is_zero() {
            self.next_refresh = Some(Instant::now() + self.refresh_every);
        }
        let unchanged = self
            .model
            .as_ref()
            .is_some_and(|old| old.matches(core, self.locked));
        if !unchanged {
            let next = Model::of(core).with_locked(self.locked);
            match &self.model {
                None => {}
                Some(old) => {
                    let events = old.events_to(&next);
                    if !events.is_empty() {
                        self.generation += 1;
                        let lines: Vec<String> = events
                            .into_iter()
                            .map(|e| protocol::event_line(e, self.generation))
                            .collect();
                        let subscribers: Vec<u64> = self
                            .conns
                            .iter()
                            .filter(|c| c.subscribed)
                            .map(|c| c.id)
                            .collect();
                        for id in subscribers {
                            for line in &lines {
                                self.send(id, line.clone(), core, done);
                            }
                        }
                    }
                }
            }
            self.model = Some(next);
        }
        if let Some((id, pos, output)) = core.take_window_menu_with_output() {
            let ev = crate::model::window_menu_event(core, id, pos, output);
            self.generation += 1;
            let line = protocol::event_line(ev, self.generation);
            let subscribers: Vec<u64> = self
                .conns
                .iter()
                .filter(|c| c.subscribed)
                .map(|c| c.id)
                .collect();
            for sub in subscribers {
                self.send(sub, line.clone(), core, done);
            }
        }
        if let Some((output, pos)) = core.take_desktop_menu() {
            let ev = crate::model::desktop_menu_event(core, output, pos);
            self.generation += 1;
            let line = protocol::event_line(ev, self.generation);
            let subscribers: Vec<u64> = self
                .conns
                .iter()
                .filter(|c| c.subscribed)
                .map(|c| c.id)
                .collect();
            for sub in subscribers {
                self.send(sub, line.clone(), core, done);
            }
        }
        self.generation
    }

    /// Queues a line for a connection; one whose queue is full (a shell that stopped reading) or
    /// gone is closed.
    fn send(&mut self, id: u64, line: String, core: &mut Core, done: &mut Serviced) {
        let Some(c) = self.conns.iter().find(|c| c.id == id) else {
            return;
        };
        match c.out.try_send(line) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.close(id, core, done);
            }
        }
    }

    /// The connection is gone (or is dropped): its threads end, and a stream it left open ends
    /// (C7.3: nothing to roll back; the epoch settles).
    fn service_capture(&mut self, core: &mut Core, done: &mut Serviced) {
        let Some(pending) = self.capture.as_ref() else {
            return;
        };
        if let Some(captured) = core.take_key_capture() {
            let pending = self.capture.take().unwrap();
            let reply = match captured {
                KeyCapture::Captured(chord) => match format_chord(chord) {
                    Some(name) => protocol::capture_reply(pending.req_id, self.generation, &name),
                    None => protocol::error_reply(pending.req_id, RequestError::Invalid),
                },
                KeyCapture::Cancelled => {
                    protocol::error_reply(pending.req_id, RequestError::Cancelled)
                }
                KeyCapture::Waiting => {
                    self.capture = Some(pending);
                    return;
                }
            };
            self.send(pending.conn_id, reply, core, done);
            return;
        }
        if Instant::now() >= pending.deadline {
            let pending = self.capture.take().unwrap();
            core.cancel_key_capture();
            self.send(
                pending.conn_id,
                protocol::error_reply(pending.req_id, RequestError::Timeout),
                core,
                done,
            );
        }
    }

    fn close(&mut self, id: u64, core: &mut Core, done: &mut Serviced) {
        let Some(i) = self.conns.iter().position(|c| c.id == id) else {
            return;
        };
        if self.capture.as_ref().is_some_and(|c| c.conn_id == id) {
            self.capture = None;
            core.cancel_key_capture();
        }
        let c = self.conns.remove(i);
        let _ = c.stream.shutdown(std::net::Shutdown::Both);
        if c.streaming
            && let Ok(fx) = core.end_shell_stream(&mut self.port)
        {
            done.effects.extend(fx);
            done.changed = true;
        }
    }
}

impl Drop for ShellServer {
    fn drop(&mut self) {
        for c in &self.conns {
            let _ = c.stream.shutdown(std::net::Shutdown::Both);
        }
        if let Some(a) = self.acceptor.take() {
            a.stop.store(true, Ordering::Release);
            // the acceptor blocks in accept: one connection lets it see the flag
            let _ = UnixStream::connect(&a.path);
        }
    }
}

fn stream_of(cmd: &ShellCommand) -> ShellStream {
    match cmd {
        ShellCommand::Navigate { stream, .. } | ShellCommand::MoveElement { stream, .. } => *stream,
        _ => ShellStream::Atomic,
    }
}

/// Counts a connection while its reader runs.
struct Live(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Starts a connection's reader and writer threads and announces it. When a thread cannot be
/// started the connection is closed; nothing panics.
fn open(
    stream: UnixStream,
    tx: &SyncSender<Inbound>,
    wake: &Wake,
    ids: &Mutex<u64>,
    live: &Arc<std::sync::atomic::AtomicUsize>,
) {
    let (Ok(reader), Ok(writer), Ok(handle)) =
        (stream.try_clone(), stream.try_clone(), stream.try_clone())
    else {
        return;
    };
    let id = {
        let mut n = ids.lock().unwrap_or_else(|e| e.into_inner());
        let id = *n;
        *n += 1;
        id
    };
    let (out, outbox) = mpsc::sync_channel::<String>(OUTBOX);
    if tx
        .send(Inbound::Opened {
            id,
            out,
            stream: handle,
        })
        .is_err()
    {
        return;
    }
    if std::thread::Builder::new()
        .spawn(move || write_lines(writer, outbox))
        .is_err()
    {
        let _ = tx.send(Inbound::Closed(id));
        return;
    }
    live.fetch_add(1, Ordering::AcqRel);
    let counted = Live(live.clone());
    let (tx_r, wake_r) = (tx.clone(), wake.clone());
    let spawned = std::thread::Builder::new().spawn(move || {
        let _counted = counted;
        read_lines(id, reader, &tx_r, &wake_r)
    });
    if spawned.is_err() {
        // the closure (and its count) is dropped with the error
        let _ = tx.send(Inbound::Closed(id));
    }
    wake();
}

fn write_lines(mut w: UnixStream, outbox: Receiver<String>) {
    for mut line in outbox {
        line.push('\n');
        if w.write_all(line.as_bytes()).is_err() {
            return;
        }
    }
}

/// Reads lines until the end or an error; a line longer than [`MAX_LINE`] or not UTF-8 ends the
/// connection (the shell is broken; it reconnects).
fn read_lines(id: u64, mut r: UnixStream, tx: &SyncSender<Inbound>, wake: &Wake) {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    'read: loop {
        let n = match r.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
        while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
            if nl > MAX_LINE {
                break 'read;
            }
            let line: Vec<u8> = buf.drain(..=nl).collect();
            let Ok(text) = String::from_utf8(line) else {
                break 'read;
            };
            let text = text.trim_end_matches(['\n', '\r']);
            if text.is_empty() {
                continue;
            }
            if tx.try_send(Inbound::Line(id, text.to_owned())).is_err() {
                break 'read;
            }
            wake();
        }
        if buf.len() > MAX_LINE {
            break;
        }
    }
    wake();
    let _ = tx.send(Inbound::Closed(id));
    wake();
}
