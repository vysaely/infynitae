//! Native Wayland clipboard over `ext_data_control_v1` (with `wl-copy`/`wl-paste` fallback
//! when running under a compositor without `ext_data_control_manager_v1`).
//!
//! Infynitae's compositor advertises `ext_data_control_manager_v1` and persists selections in
//! memory as soon as they are set, so both copy and paste complete natively over Wayland in
//! under a millisecond without spawning external CLI tools.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

/// Default upper bound on pasted text (1 MiB).
pub const MAX_PASTE_BYTES: usize = 1024 * 1024;

/// Preferred plain-text MIME types in priority order.
const TEXT_MIMES: &[&str] = &[
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];

const IO_TIMEOUT: Duration = Duration::from_secs(1);

/// Picks the highest-priority plain-text MIME type advertised by an offer.
pub(crate) fn pick_text_mime(offered: &[String]) -> Option<&'static str> {
    TEXT_MIMES
        .iter()
        .copied()
        .find(|&pref| offered.iter().any(|m| m.eq_ignore_ascii_case(pref)))
}

fn nonblocking_pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0i32; 2];
    // SAFETY: `fds` is a valid 2-element array for pipe2(2).
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(format!(
            "Could not create clipboard pipe: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: pipe2 returned two valid owned file descriptors.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Reads up to `max_bytes` from a non-blocking pipe fd until EOF or `deadline`.
pub(crate) fn read_pipe_bounded(
    fd: OwnedFd,
    max_bytes: usize,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    let raw = fd.as_raw_fd();
    loop {
        if out.len() >= max_bytes {
            break;
        }
        let want = chunk.len().min(max_bytes - out.len());
        // SAFETY: `raw` is a valid open fd and `chunk` is a valid mutable buffer.
        let n = unsafe { libc::read(raw, chunk.as_mut_ptr().cast(), want) };
        if n > 0 {
            out.extend_from_slice(&chunk[..n as usize]);
            continue;
        }
        if n == 0 {
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if err.kind() != std::io::ErrorKind::WouldBlock {
            return Err(format!("Could not read clipboard: {err}"));
        }
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return Err("Clipboard read timed out".into());
        };
        let ms = rem.as_millis().min(i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd: raw,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: single valid pollfd struct.
        let ret = unsafe { libc::poll(&mut pfd, 1, ms.max(1)) };
        if ret < 0 {
            let perr = std::io::Error::last_os_error();
            if perr.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("Could not poll clipboard pipe: {perr}"));
        }
        if ret == 0 {
            return Err("Clipboard read timed out".into());
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLNVAL)) != 0 {
            return Err("Clipboard pipe error".into());
        }
        if (pfd.revents & libc::POLLIN) == 0 && (pfd.revents & libc::POLLHUP) != 0 {
            break;
        }
    }
    Ok(out)
}

fn write_all_bounded(fd: OwnedFd, data: &[u8], timeout: Duration) {
    let raw = fd.as_raw_fd();
    // SAFETY: set O_NONBLOCK so a stuck receiver can never hang our clipboard server thread.
    unsafe {
        let flags = libc::fcntl(raw, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    let deadline = Instant::now() + timeout;
    let mut off = 0;
    while off < data.len() {
        // SAFETY: `raw` is valid and `data[off..]` is valid readable memory.
        let n = unsafe {
            libc::write(
                raw,
                data[off..].as_ptr().cast(),
                (data.len() - off).min(65536),
            )
        };
        if n > 0 {
            off += n as usize;
            continue;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if err.kind() != std::io::ErrorKind::WouldBlock {
            break;
        }
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let ms = rem.as_millis().min(i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd: raw,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: single valid pollfd struct.
        let ret = unsafe { libc::poll(&mut pfd, 1, ms.max(1)) };
        if ret <= 0 || (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            break;
        }
    }
}

/* ---- Native Wayland paste (`ext_data_control_v1`) ---------------------------------------- */

#[derive(Default)]
struct PasteState {
    seat: Option<wl_seat::WlSeat>,
    manager: Option<ExtDataControlManagerV1>,
    offers: HashMap<u32, Vec<String>>,
    selection: Option<ExtDataControlOfferV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for PasteState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_seat" && state.seat.is_none() {
                state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(name, 1, qh, ()));
            } else if interface == "ext_data_control_manager_v1" && state.manager.is_none() {
                state.manager = Some(registry.bind::<ExtDataControlManagerV1, _, _>(
                    name,
                    version.min(1),
                    qh,
                    (),
                ));
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for PasteState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlManagerV1, ()> for PasteState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlManagerV1,
        _: <ExtDataControlManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for PasteState {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                state.offers.insert(id.id().protocol_id(), Vec::new());
            }
            ext_data_control_device_v1::Event::Selection { id } => {
                if let Some(old) = state.selection.take() {
                    old.destroy();
                }
                state.selection = id;
            }
            ext_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => {
                offer.destroy();
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(PasteState, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for PasteState {
    fn event(
        state: &mut Self,
        offer: &ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            state
                .offers
                .entry(offer.id().protocol_id())
                .or_default()
                .push(mime_type);
        }
    }
}

enum NativePaste {
    Ok(String),
    Empty,
    Unavailable,
    Err(String),
}

fn paste_native(max_bytes: usize) -> NativePaste {
    let Ok(conn) = Connection::connect_to_env() else {
        return NativePaste::Unavailable;
    };
    let mut queue = conn.new_event_queue::<PasteState>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut state = PasteState::default();
    if queue.roundtrip(&mut state).is_err() {
        return NativePaste::Unavailable;
    }
    let (Some(manager), Some(seat)) = (&state.manager, &state.seat) else {
        return NativePaste::Unavailable;
    };
    let device = manager.get_data_device(seat, &qh, ());
    if queue.roundtrip(&mut state).is_err() {
        device.destroy();
        return NativePaste::Err("Wayland clipboard roundtrip failed".into());
    }
    let Some(offer) = state.selection.take() else {
        device.destroy();
        return NativePaste::Empty;
    };
    let mimes = state
        .offers
        .get(&offer.id().protocol_id())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let Some(mime) = pick_text_mime(mimes) else {
        offer.destroy();
        device.destroy();
        return NativePaste::Empty;
    };
    let (read_fd, write_fd) = match nonblocking_pipe() {
        Ok(fds) => fds,
        Err(e) => {
            offer.destroy();
            device.destroy();
            return NativePaste::Err(e);
        }
    };
    offer.receive(mime.to_string(), write_fd.as_fd());
    drop(write_fd);
    let _ = conn.flush();
    let res = read_pipe_bounded(read_fd, max_bytes, IO_TIMEOUT);
    offer.destroy();
    device.destroy();
    match res {
        Ok(bytes) => NativePaste::Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) => NativePaste::Err(e),
    }
}

fn paste_fallback(max_bytes: usize) -> Result<String, String> {
    let mut child = Command::new("timeout")
        .args(["1", "wl-paste", "--no-newline", "--type", "text"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not read clipboard: {e}"))?;
    let mut buf = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout.take(max_bytes as u64).read_to_end(&mut buf);
    }
    let status = child
        .wait()
        .map_err(|e| format!("Could not read clipboard: {e}"))?;
    if !status.success() && buf.len() < max_bytes {
        return Err("Nothing to paste from clipboard".into());
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Reads plain text from the Wayland clipboard natively via `ext_data_control_v1`,
/// falling back to `wl-paste` if the compositor does not advertise `ext_data_control_manager_v1`.
pub fn paste_text(max_bytes: usize) -> Result<String, String> {
    match paste_native(max_bytes) {
        NativePaste::Ok(s) => Ok(s),
        NativePaste::Empty => Err("Nothing to paste from clipboard".into()),
        NativePaste::Err(e) => Err(e),
        NativePaste::Unavailable => paste_fallback(max_bytes),
    }
}

/* ---- Native Wayland copy server (`ext_data_control_v1`) ---------------------------------- */

struct CopyState {
    seat: Option<wl_seat::WlSeat>,
    manager: Option<ExtDataControlManagerV1>,
    current: Vec<u8>,
    source: Option<ExtDataControlSourceV1>,
    cancelled: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for CopyState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_seat" && state.seat.is_none() {
                state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(name, 1, qh, ()));
            } else if interface == "ext_data_control_manager_v1" && state.manager.is_none() {
                state.manager = Some(registry.bind::<ExtDataControlManagerV1, _, _>(
                    name,
                    version.min(1),
                    qh,
                    (),
                ));
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for CopyState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlManagerV1, ()> for CopyState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlManagerV1,
        _: <ExtDataControlManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for CopyState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::Selection { id: Some(offer) }
            | ext_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => {
                offer.destroy();
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(CopyState, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for CopyState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlOfferV1,
        _: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlSourceV1, ()> for CopyState {
    fn event(
        state: &mut Self,
        source: &ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { fd, .. } => {
                write_all_bounded(fd, &state.current, IO_TIMEOUT);
            }
            ext_data_control_source_v1::Event::Cancelled => {
                if state
                    .source
                    .as_ref()
                    .is_some_and(|cur| cur.id() == source.id())
                {
                    state.source = None;
                    state.cancelled = true;
                }
                source.destroy();
            }
            _ => {}
        }
    }
}

fn copy_fallback(text: &str) {
    if let Ok(mut child) = Command::new("timeout")
        .args(["1", "wl-copy"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

fn serve_native_copy(rx: &mpsc::Receiver<String>, first: String) -> Option<String> {
    let Ok(conn) = Connection::connect_to_env() else {
        copy_fallback(&first);
        return None;
    };
    let mut queue = conn.new_event_queue::<CopyState>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut state = CopyState {
        seat: None,
        manager: None,
        current: first.into_bytes(),
        source: None,
        cancelled: false,
    };
    if queue.roundtrip(&mut state).is_err() {
        copy_fallback(&String::from_utf8_lossy(&state.current));
        return None;
    }
    let (Some(manager), Some(seat)) = (state.manager.clone(), state.seat.clone()) else {
        copy_fallback(&String::from_utf8_lossy(&state.current));
        return None;
    };
    let device = manager.get_data_device(&seat, &qh, ());

    let set_source = |state: &mut CopyState, text: Vec<u8>| {
        if let Some(old) = state.source.take() {
            old.destroy();
        }
        state.current = text;
        state.cancelled = false;
        let src = manager.create_data_source(&qh, ());
        for &mime in TEXT_MIMES {
            src.offer(mime.to_string());
        }
        device.set_selection(Some(&src));
        state.source = Some(src);
    };

    let initial = std::mem::take(&mut state.current);
    set_source(&mut state, initial);
    let _ = conn.flush();

    let wl_fd = conn.as_fd().as_raw_fd();
    loop {
        if let Ok(next) = rx.try_recv() {
            set_source(&mut state, next.into_bytes());
            if conn.flush().is_err() {
                return Some(String::from_utf8_lossy(&state.current).into_owned());
            }
            continue;
        }
        if queue.dispatch_pending(&mut state).is_err() {
            break;
        }
        if state.cancelled {
            break;
        }
        let _ = conn.flush();
        if let Some(guard) = conn.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: wl_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // Poll in short slices so a new copy request is picked up immediately.
            // SAFETY: single valid pollfd struct.
            let ret = unsafe { libc::poll(&mut pfd, 1, 50) };
            if ret > 0 && (pfd.revents & libc::POLLIN) != 0 {
                if guard.read().is_err() {
                    break;
                }
            } else {
                drop(guard);
                if ret > 0 && (pfd.revents & (libc::POLLERR | libc::POLLHUP)) != 0 {
                    break;
                }
            }
        }
    }
    if let Some(src) = state.source.take() {
        src.destroy();
    }
    device.destroy();
    None
}

fn copy_sender() -> &'static mpsc::Sender<String> {
    static TX: OnceLock<mpsc::Sender<String>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut pending: Option<String> = None;
            loop {
                let text = match pending.take() {
                    Some(t) => t,
                    None => match rx.recv() {
                        Ok(t) => t,
                        Err(_) => break,
                    },
                };
                pending = serve_native_copy(&rx, text);
            }
        });
        tx
    })
}

/// Copies `text` to the Wayland clipboard natively via `ext_data_control_v1` off the UI thread.
/// Falls back to `wl-copy` if the compositor does not advertise `ext_data_control_manager_v1`.
pub fn copy_text(text: &str) -> Result<(), String> {
    copy_sender()
        .send(text.to_owned())
        .map_err(|_| "Clipboard worker stopped".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_text_mime_prefers_utf8_and_rejects_binary() {
        let offered = vec![
            "image/png".to_string(),
            "text/plain".to_string(),
            "text/plain;charset=utf-8".to_string(),
        ];
        assert_eq!(pick_text_mime(&offered), Some("text/plain;charset=utf-8"));

        let fallback = vec!["STRING".to_string(), "UTF8_STRING".to_string()];
        assert_eq!(pick_text_mime(&fallback), Some("UTF8_STRING"));

        let binary = vec![
            "image/png".to_string(),
            "application/octet-stream".to_string(),
        ];
        assert_eq!(pick_text_mime(&binary), None);
    }

    #[test]
    fn read_pipe_bounded_reads_and_caps_payload() {
        let (r, w) = nonblocking_pipe().unwrap();
        write_all_bounded(w, b"hello infynitae clipboard", IO_TIMEOUT);
        let got = read_pipe_bounded(r, 15, IO_TIMEOUT).unwrap();
        assert_eq!(got, b"hello infynitae");
    }
}
