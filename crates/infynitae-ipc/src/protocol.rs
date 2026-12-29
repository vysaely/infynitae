//! The shell protocol (C7.3; owner decision 2026-10-20, D2/D3/D8): one JSON object per line in each
//! direction.
//!
//! Requests: `{"id": <number|string>, "cmd": <name>, ...}`. `snapshot`, `subscribe` and
//! `unsubscribe` are queries; `lock` asks the adapter to lock the session now; `navigate`, `viewport_fit`, `viewport_restore`, `focus`,
//! `acknowledge_attention`, `move_element` and `resize_element` (a size asked of the window, or
//! `"maximized": {"anchor", "size"}` to maximize it, session restore) are commands Core validates
//! and executes. Elements are
//! named `[instance, element]` (INV-STAGE-3), outputs by their id. `layers` is a diagnostic
//! query: each window's surfaces and the physical rects they are drawn at. `clipboard` gives the
//! compositor's clipboard history; `clipboard_use`, `clipboard_pin` and `clipboard_delete` act on
//! one of its entries (`"entry": id`).
//!
//! Replies: `{"id": …, "ok": true, "generation": g}` (plus `"snapshot"` for the queries that return
//! one) or `{"id": …, "ok": false, "error": <code>}`; nothing was changed by a failed request.
//! Events (subscribers only): `{"event": <name>, "generation": g, …}`, totally ordered per
//! connection; a subscriber that missed some re-syncs with a Snapshot and the events after it.

use infynitae_core::output::OutputId;
use infynitae_core::stage::ElementRef;
use infynitae_core::{ClusterLayout, Core, NavigateTo, ShellCommand, ShellError, ShellStream};

use crate::json::{self, Value};

/// The longest request line accepted, in bytes; a longer one closes the connection.
pub const MAX_LINE: usize = 64 * 1024;

/// What a request asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Snapshot,
    /// Lock the session now, in the compositor itself (black and locked within a frame, then the
    /// lock screen): before sleep, the lock must not wait for a lock screen to start (2026-11-06).
    Lock,
    /// Something the adapter does itself (`night_light`, `keyboard_layout`).
    Ask(Ask),
    /// A diagnostic: every window's surfaces as Core holds them and the rects it draws them at.
    Layers,
    /// The clipboard history as the adapter last gave it (`ShellServer::set_clipboard`).
    Clipboard,
    Subscribe,
    Unsubscribe,
    Command(ShellCommand),
    /// Capture the next physical key chord without acting on it (`capture-chord`).
    CaptureChord,
}

/// What the adapter does itself when a shell asks (2026-11-07): the screens' colours warmer
/// (`{"cmd": "night_light", "on": true|false}`, without `on`: the other way round) or the next
/// keyboard layout (`{"cmd": "keyboard_layout"}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    NightLight(Option<bool>),
    NextKeyboardLayout,
    /// `{"cmd": "osk", "on": …}`: the on-screen keyboard shown or hidden by hand.
    Osk(Option<bool>),
    Clipboard(ClipboardAsk),
}

/// `{"cmd": "clipboard_use" | "clipboard_delete", "entry": id}`, `{"cmd": "clipboard_pin",
/// "entry": id, "on": true|false}`, and `{"cmd": "clipboard_clear"}`: an entry of the clipboard
/// history becomes the clipboard again, is pinned (kept before the others and dropped last) or
/// unpinned, is deleted, or all unpinned entries are cleared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardAsk {
    Use(u64),
    Pin(u64, bool),
    Delete(u64),
    Clear,
}

/// Why a request was not executed, as its reply names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// Not one JSON object.
    Parse,
    /// `cmd` names no request.
    UnknownCommand,
    /// A field is missing or has the wrong type.
    Invalid,
    /// Core refused the command.
    Shell(ShellError),
    /// A key chord capture is already in progress.
    Busy,
    /// Key chord capture was cancelled.
    Cancelled,
    /// Key chord capture timed out.
    Timeout,
}

impl RequestError {
    pub fn code(self) -> &'static str {
        match self {
            RequestError::Parse => "parse_error",
            RequestError::UnknownCommand => "unknown_command",
            RequestError::Invalid => "invalid_request",
            RequestError::Busy => "busy",
            RequestError::Cancelled => "cancelled",
            RequestError::Timeout => "timeout",
            RequestError::Shell(e) => match e {
                ShellError::ForeignPort => "foreign_port",
                ShellError::StaleElement => "stale_element",
                ShellError::UnknownOutput => "unknown_output",
                ShellError::InvalidArgument => "invalid_argument",
                ShellError::NotMapped => "not_mapped",
                ShellError::Presenting => "presenting",
                ShellError::Busy => "busy",
                ShellError::Refused => "refused",
            },
        }
    }
}

/// The request id to echo: a number or a string as given, `null` otherwise.
pub fn request_id(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Num(n)) => Value::Num(*n),
        Some(Value::Str(s)) => Value::Str(s.clone()),
        _ => Value::Null,
    }
}

/// Parses one request line into its id and what it asks. Outputs are resolved against `core`'s
/// connected outputs (an id of a gone output is `unknown_output`); element references are resolved
/// by Core when the command runs.
pub fn parse_request(line: &str, core: &Core) -> (Value, Result<Request, RequestError>) {
    let Ok(v) = json::parse(line) else {
        return (Value::Null, Err(RequestError::Parse));
    };
    if !matches!(v, Value::Obj(_)) {
        return (Value::Null, Err(RequestError::Parse));
    }
    let id = request_id(v.get("id"));
    (id, request(&v, core))
}

fn request(v: &Value, core: &Core) -> Result<Request, RequestError> {
    use RequestError::Invalid;
    let cmd = v.get("cmd").and_then(Value::as_str).ok_or(Invalid)?;
    let output = || -> Result<OutputId, RequestError> {
        let raw = v.get("output").and_then(Value::as_u64).ok_or(Invalid)?;
        core.outputs()
            .iter()
            .map(|o| o.id)
            .find(|o| o.get() == raw)
            .ok_or(RequestError::Shell(ShellError::UnknownOutput))
    };
    let element = |key: &str| element_of(v.get(key)).ok_or(Invalid);
    let stream = || match v.get("stream") {
        None => Ok(ShellStream::Atomic),
        Some(s) => match s.as_str() {
            Some("begin") => Ok(ShellStream::Begin),
            Some("step") => Ok(ShellStream::Step),
            Some("end") => Ok(ShellStream::End),
            _ => Err(Invalid),
        },
    };
    Ok(match cmd {
        "snapshot" => Request::Snapshot,
        "lock" => Request::Lock,
        "night_light" => Request::Ask(Ask::NightLight(match v.get("on") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            _ => return Err(Invalid),
        })),
        "keyboard_layout" => Request::Ask(Ask::NextKeyboardLayout),
        "osk" => Request::Ask(Ask::Osk(match v.get("on") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            _ => return Err(Invalid),
        })),
        "layers" => Request::Layers,
        "clipboard" => Request::Clipboard,
        "clipboard_clear" => Request::Ask(Ask::Clipboard(ClipboardAsk::Clear)),
        "clipboard_use" | "clipboard_pin" | "clipboard_delete" => {
            let entry = v.get("entry").and_then(Value::as_u64).ok_or(Invalid)?;
            Request::Ask(Ask::Clipboard(match cmd {
                "clipboard_use" => ClipboardAsk::Use(entry),
                "clipboard_delete" => ClipboardAsk::Delete(entry),
                _ => match v.get("on") {
                    Some(Value::Bool(on)) => ClipboardAsk::Pin(entry, *on),
                    _ => return Err(Invalid),
                },
            }))
        }
        "subscribe" => Request::Subscribe,
        "unsubscribe" => Request::Unsubscribe,
        "capture-chord" | "capture_chord" => Request::CaptureChord,
        "navigate" => {
            let to = v.get("to").ok_or(Invalid)?;
            let to = if let Some(e) = to.get("element") {
                NavigateTo::Element(element_of(Some(e)).ok_or(Invalid)?)
            } else if let Some(p) = to.get("canvas") {
                let (x, y) = point(Some(p)).ok_or(Invalid)?;
                NavigateTo::Canvas(x, y)
            } else if let Some(p) = to.get("delta") {
                let (x, y) = point(Some(p)).ok_or(Invalid)?;
                NavigateTo::Delta(x, y)
            } else {
                return Err(Invalid);
            };
            let zoom = match v.get("zoom") {
                None | Some(Value::Null) => None,
                Some(z) => {
                    let z = z.as_f64().ok_or(Invalid)?;
                    if !z.is_finite() || z <= 0.0 {
                        return Err(Invalid);
                    }
                    Some(z)
                }
            };
            Request::Command(ShellCommand::Navigate {
                output: output()?,
                to,
                zoom,
                stream: stream()?,
            })
        }
        "viewport_fit" => Request::Command(ShellCommand::ViewportFit {
            output: output()?,
            element: element("element")?,
        }),
        "viewport_restore" => Request::Command(ShellCommand::ViewportRestore { output: output()? }),
        "focus" => Request::Command(ShellCommand::Focus {
            element: element("element")?,
        }),
        "acknowledge_attention" => Request::Command(ShellCommand::AcknowledgeAttention {
            element: element("element")?,
        }),
        "resize_element" => {
            let pair = |k: &str, v: &Value| -> Result<(i32, i32), RequestError> {
                let (w, h) = point(v.get(k)).ok_or(Invalid)?;
                let int = |x: f64| {
                    (x.fract() == 0.0 && x >= f64::from(i32::MIN) && x <= f64::from(i32::MAX))
                        .then_some(x as i32)
                };
                Ok((int(w).ok_or(Invalid)?, int(h).ok_or(Invalid)?))
            };
            let maximized = match v.get("maximized") {
                None | Some(Value::Null) => None,
                Some(m) => Some((point(m.get("anchor")).ok_or(Invalid)?, pair("size", m)?)),
            };
            Request::Command(ShellCommand::ResizeElement {
                element: element("element")?,
                size: pair("size", v)?,
                maximized,
            })
        }
        "move_element" => Request::Command(ShellCommand::MoveElement {
            element: element("element")?,
            to: point(v.get("to")).ok_or(Invalid)?,
            stream: stream()?,
        }),
        "fullscreen_element" | "fullscreen" => {
            let output = match v.get("output") {
                None | Some(Value::Null) => None,
                Some(o) => {
                    let raw = o.as_u64().ok_or(Invalid)?;
                    Some(
                        core.outputs()
                            .iter()
                            .map(|out| out.id)
                            .find(|out| out.get() == raw)
                            .ok_or(RequestError::Shell(ShellError::UnknownOutput))?,
                    )
                }
            };
            let fullscreen = match v.get("fullscreen") {
                None | Some(Value::Null) => true,
                Some(Value::Bool(b)) => *b,
                _ => return Err(Invalid),
            };
            Request::Command(ShellCommand::FullscreenElement {
                element: element("element")?,
                output,
                fullscreen,
            })
        }
        "keep_on_top" | "keep-on-top" => {
            let on = match v.get("on") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(b)) => Some(*b),
                _ => return Err(Invalid),
            };
            Request::Command(ShellCommand::KeepOnTop {
                element: element("element")?,
                on,
            })
        }
        "minimize_element" | "minimize" => Request::Command(ShellCommand::MinimizeElement {
            element: element("element")?,
        }),
        "maximize_element" | "maximize" => {
            let maximized = match v.get("maximized") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(b)) => Some(*b),
                _ => return Err(Invalid),
            };
            Request::Command(ShellCommand::MaximizeElement {
                element: element("element")?,
                maximized,
            })
        }
        "close_element" | "close" => Request::Command(ShellCommand::CloseElement {
            element: element("element")?,
        }),
        "force_close_element" | "force_close" => {
            Request::Command(ShellCommand::ForceCloseElement {
                element: element("element")?,
            })
        }
        // `{"cmd": "arrange", "layout": "magnet"|"app", "element"?}`: the cluster of the
        // window named, else of the focused one
        "arrange" => Request::Command(ShellCommand::ArrangeCluster {
            element: match v.get("element") {
                None | Some(Value::Null) => None,
                Some(e) => Some(element_of(Some(e)).ok_or(Invalid)?),
            },
            layout: v
                .get("layout")
                .and_then(Value::as_str)
                .and_then(ClusterLayout::parse)
                .ok_or(Invalid)?,
        }),
        "reorder_slot" | "reorder-slot" => {
            let from = v.get("from").and_then(Value::as_u64).ok_or(Invalid)?;
            let to = v.get("to").and_then(Value::as_u64).ok_or(Invalid)?;
            let from = usize::try_from(from).map_err(|_| Invalid)?;
            let to = usize::try_from(to).map_err(|_| Invalid)?;
            Request::Command(ShellCommand::ReorderWindowSlot { from, to })
        }
        _ => return Err(RequestError::UnknownCommand),
    })
}

/// `[instance, element]`.
fn element_of(v: Option<&Value>) -> Option<ElementRef> {
    match v?.as_array()? {
        [i, e] => ElementRef::from_raw(i.as_u64()?, e.as_u64()?),
        _ => None,
    }
}

/// `[x, y]`, two finite numbers (Core checks the Canvas bound).
fn point(v: Option<&Value>) -> Option<(f64, f64)> {
    match v?.as_array()? {
        [x, y] => Some((x.as_f64()?, y.as_f64()?)),
        _ => None,
    }
}

/// `{"id", "ok": true, "generation", "chord"}`.
pub fn capture_reply(id: Value, generation: u64, chord: &str) -> String {
    Value::obj([
        ("id", id),
        ("ok", true.into()),
        ("generation", generation.into()),
        ("chord", chord.into()),
    ])
    .to_json()
}

/// `{"id", "ok": true, "generation"}`, with a snapshot when given.
pub fn ok_reply(id: Value, generation: u64, snapshot: Option<Value>) -> String {
    let mut m = vec![
        ("id".to_owned(), id),
        ("ok".to_owned(), true.into()),
        ("generation".to_owned(), generation.into()),
    ];
    if let Some(s) = snapshot {
        m.push(("snapshot".to_owned(), s));
    }
    Value::Obj(m).to_json()
}

/// `{"id", "ok": false, "error"}`.
pub fn error_reply(id: Value, e: RequestError) -> String {
    Value::obj([("id", id), ("ok", false.into()), ("error", e.code().into())]).to_json()
}

/// An event stamped with its generation.
pub fn event_line(mut event: Value, generation: u64) -> String {
    if let Value::Obj(m) = &mut event {
        m.insert(1, ("generation".to_owned(), generation.into()));
    }
    event.to_json()
}

#[cfg(test)]
mod tests {
    use super::*;
    use infynitae_core::navigation::PersistedCameras;

    #[test]
    fn parse_request_crash_and_seed_corpus() {
        let (core, _, _, _) = Core::new(PersistedCameras::default());
        for line in [
            "",
            "\0",
            "[]",
            "123",
            r#"{"id":1,"cmd":"snapshot"}"#,
            r#"{"id":"x","cmd":"navigate","to":{"canvas":[0,0]},"zoom":NaN}"#,
            r#"{"id":2,"cmd":"navigate","to":{"canvas":[1e999,0]}}"#,
            r#"{"id":3,"cmd":"resize_element","element":[1,0],"size":[9e18,1]}"#,
            r#"{"id":4,"cmd":"fullscreen","element":[1,0],"output":-1}"#,
            r#"{"id":5,"cmd":"arrange","layout":"bad"}"#,
            r#"{"id":"\ud800","cmd":"snapshot"}"#,
            &format!(
                "{{\"id\":1,\"cmd\":\"snapshot\",\"a\":{}0{}}}",
                "[".repeat(40),
                "]".repeat(40)
            ),
        ] {
            let (id, res) = parse_request(line, &core);
            let _ = match res {
                Ok(_) => ok_reply(id, 0, None),
                Err(e) => error_reply(id, e),
            };
        }
    }

    #[test]
    fn parse_reorder_slot_accepts_indices_and_rejects_bad_args() {
        let (core, _, _, _) = Core::new(PersistedCameras::default());
        let (_, ok) = parse_request(r#"{"id":7,"cmd":"reorder_slot","from":2,"to":0}"#, &core);
        assert_eq!(
            ok,
            Ok(Request::Command(ShellCommand::ReorderWindowSlot {
                from: 2,
                to: 0
            }))
        );
        let (_, dash) = parse_request(r#"{"id":8,"cmd":"reorder-slot","from":1,"to":3}"#, &core);
        assert_eq!(
            dash,
            Ok(Request::Command(ShellCommand::ReorderWindowSlot {
                from: 1,
                to: 3
            }))
        );
        for bad in [
            r#"{"id":1,"cmd":"reorder_slot","from":0}"#,
            r#"{"id":1,"cmd":"reorder_slot","from":-1,"to":0}"#,
            r#"{"id":1,"cmd":"reorder_slot","from":"a","to":0}"#,
        ] {
            let (_, res) = parse_request(bad, &core);
            assert_eq!(res, Err(RequestError::Invalid), "{bad}");
        }
    }
}
