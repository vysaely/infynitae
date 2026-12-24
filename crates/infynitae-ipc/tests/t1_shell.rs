//! INC-11 exit tests on the production path of the shell protocol: the production Core and the
//! production server over real Unix sockets (C7.3, INV-SHELL-1/2, INV-STAGE-3, OB-35). Elements
//! are made through Core's protocol entries (the adapter's calls), so no Wayland client is needed;
//! the binary's end-to-end test (crates/infynitae/tests/shell.rs) covers the adapter and the loop.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use infynitae_core::Core;
use infynitae_core::geom::{LocalPoint, LocalRect, LocalSize};
use infynitae_core::navigation::PersistedCameras;
use infynitae_core::output::{OutputDescriptor, OutputKey, Transform};
use infynitae_core::scale::InteractionKind;
use infynitae_core::snapshot::{
    InputRegion, SnapshotSurface, SurfaceKey, SurfaceRole, SurfaceTree,
};
use infynitae_core::stage::ElementId;
use infynitae_ipc::ShellServer;
use infynitae_ipc::json::{self, Value};

fn win(k: u64, w: i32, h: i32, mapped: bool) -> SurfaceTree {
    SurfaceTree {
        geometry: LocalRect {
            loc: LocalPoint::default(),
            size: LocalSize { w, h },
        },
        surfaces: vec![SnapshotSurface {
            key: SurfaceKey::from_raw(std::num::NonZeroU64::new(k).unwrap()),
            role: SurfaceRole::Root,
            size: if mapped {
                LocalSize { w, h }
            } else {
                LocalSize::default()
            },
            mapped,
            input: InputRegion::Infinite,
            frame_requested: false,
        }],
    }
}

/// A Core with one 1920×1080 output, and a server with nothing connected.
fn setup() -> (Core, ShellServer, u64) {
    let (mut core, _input, shell, mut token) = Core::new(PersistedCameras::default());
    let (o, _) = core
        .output_connected(
            &mut token,
            OutputDescriptor {
                key: OutputKey {
                    device: "test".into(),
                    connector: "T-1".into(),
                    make: "Test".into(),
                    model: "Test".into(),
                    serial: None,
                },
                mode: (1920, 1080),
                transform: Transform::Normal,
                scale_120: 120,
                refresh_mhz: 60_000,
            },
        )
        .unwrap();
    let server = ShellServer::new(shell, Arc::new(|| {}));
    (core, server, o.get())
}

fn map_win(core: &mut Core, k: u64, w: i32, h: i32) -> ElementId {
    let id = core.toplevel_created();
    core.toplevel_committed(id, win(k, w, h, false)).unwrap();
    core.toplevel_committed(id, win(k, w, h, true)).unwrap();
    id
}

/// A connected shell: its end of a socket pair, read line by line.
struct Shell {
    w: UnixStream,
    r: BufReader<UnixStream>,
}

fn connect(server: &mut ShellServer) -> Shell {
    let (a, b) = UnixStream::pair().unwrap();
    server.connect(a);
    b.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
    Shell {
        r: BufReader::new(b.try_clone().unwrap()),
        w: b,
    }
}

impl Shell {
    fn send(&mut self, line: &str) {
        self.w.write_all(line.as_bytes()).unwrap();
        self.w.write_all(b"\n").unwrap();
    }

    /// The lines that arrive while `server` is serviced, until `done` says enough (bounded).
    fn read_until(
        &mut self,
        server: &mut ShellServer,
        core: &mut Core,
        done: impl Fn(&[Value]) -> bool,
    ) -> Vec<Value> {
        let mut got = Vec::new();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !done(&got) {
            server.service(core);
            let mut line = String::new();
            match self.r.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => got.push(json::parse(line.trim_end()).expect("the server sends JSON")),
                Err(_) => {} // timeout: service again
            }
        }
        got
    }

    /// Sends a request and returns everything up to and including its reply (events first).
    fn request(&mut self, server: &mut ShellServer, core: &mut Core, line: &str) -> Vec<Value> {
        self.send(line);
        self.read_until(server, core, |got| {
            got.last().is_some_and(|v| v.get("ok").is_some())
        })
    }

    fn reply(&mut self, server: &mut ShellServer, core: &mut Core, line: &str) -> Value {
        self.request(server, core, line).pop().expect("a reply")
    }
}

fn gen_of(v: &Value) -> u64 {
    v.get("generation").and_then(Value::as_u64).unwrap()
}

fn eref(core: &Core, id: ElementId) -> String {
    format!("[{},{}]", core.stage().instance().get(), id.get())
}

/// C7.2 Queries: the snapshot holds the outputs (with their camera), the elements bottom to top
/// with title and app_id, the focus and the attention.
#[test]
fn a_snapshot_is_a_derived_copy_of_core() {
    let (mut core, mut server, o) = setup();
    let a = map_win(&mut core, 1, 400, 300);
    let b = map_win(&mut core, 2, 300, 200);
    core.toplevel_metadata(b, Some("Terminal"), Some("org.example.Term"))
        .unwrap();
    let mut shell = connect(&mut server);
    let reply = shell.reply(&mut server, &mut core, r#"{"id":1,"cmd":"snapshot"}"#);
    assert_eq!(reply.get("id").and_then(Value::as_u64), Some(1));
    assert_eq!(reply.get("ok"), Some(&Value::Bool(true)));
    let s = reply.get("snapshot").unwrap();
    assert_eq!(
        s.get("instance").and_then(Value::as_u64),
        Some(core.stage().instance().get())
    );
    let outputs = s.get("outputs").and_then(Value::as_array).unwrap();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].get("id").and_then(Value::as_u64), Some(o));
    assert_eq!(outputs[0].get("name").and_then(Value::as_str), Some("T-1"));
    assert!(
        outputs[0]
            .get("camera")
            .and_then(|c| c.get("zoom"))
            .is_some()
    );
    let elements = s.get("elements").and_then(Value::as_array).unwrap();
    let ids: Vec<String> = elements
        .iter()
        .map(|e| e.get("id").unwrap().to_json())
        .collect();
    assert_eq!(ids, [eref(&core, a), eref(&core, b)], "bottom to top");
    assert_eq!(
        elements[1].get("title").and_then(Value::as_str),
        Some("Terminal")
    );
    assert_eq!(
        elements[1].get("app_id").and_then(Value::as_str),
        Some("org.example.Term")
    );
    assert_eq!(elements[0].get("title"), Some(&Value::Null));
    assert_eq!(
        elements[0].get("size").map(Value::to_json).as_deref(),
        Some("[400,300]")
    );
}

/// Each element says whether it wants attention (owner, 2026-10-31: the edge marks its tile):
/// `true` for a window that opened without the focus or whose activation was refused, `false`
/// again once it is focused.
#[test]
fn a_snapshot_element_says_whether_it_wants_attention() {
    let (mut core, mut server, _o) = setup();
    let a = map_win(&mut core, 1, 400, 300);
    let b = map_win(&mut core, 2, 300, 200);
    let c = map_win(&mut core, 3, 200, 100);
    let mut shell = connect(&mut server);
    let focus = |shell: &mut Shell, server: &mut ShellServer, core: &mut Core, e: ElementId| {
        let line = format!(r#"{{"id":2,"cmd":"focus","element":{}}}"#, eref(core, e));
        let reply = shell.reply(server, core, &line);
        assert_eq!(reply.get("ok"), Some(&Value::Bool(true)));
    };
    focus(&mut shell, &mut server, &mut core, a);
    core.opened_without_focus(b);
    core.activation_request(c, false).unwrap();
    let marks = |shell: &mut Shell, server: &mut ShellServer, core: &mut Core| {
        let reply = shell.reply(server, core, r#"{"id":1,"cmd":"snapshot"}"#);
        reply
            .get("snapshot")
            .and_then(|s| s.get("elements"))
            .and_then(Value::as_array)
            .unwrap()
            .to_vec()
    };
    // the snapshot lists windows in stacking order, which a focus from the list changes (it
    // raises the window): each window's mark is read by its id, in a, b, c order
    let ids = [eref(&core, a), eref(&core, b), eref(&core, c)];
    let marks = |shell: &mut Shell, server: &mut ShellServer, core: &mut Core| {
        let elements = marks(shell, server, core);
        ids.iter()
            .map(|id| {
                elements
                    .iter()
                    .find(|e| e.get("id").map(Value::to_json).as_deref() == Some(id.as_str()))
                    .and_then(|e| e.get("attention").cloned())
            })
            .collect::<Vec<_>>()
    };
    let t = Some(Value::Bool(true));
    let f = Some(Value::Bool(false));
    assert_eq!(
        marks(&mut shell, &mut server, &mut core),
        [f.clone(), t.clone(), t.clone()]
    );
    focus(&mut shell, &mut server, &mut core, b);
    assert_eq!(
        marks(&mut shell, &mut server, &mut core),
        [f.clone(), f, t],
        "focused: no mark"
    );
}

/// C7.3: commands run in the order sent; each reply carries its request id and the generation
/// that resulted; a request that fails changes nothing and moves no generation (atomic).
#[test]
fn commands_run_in_order_and_failures_change_nothing() {
    let (mut core, mut server, o) = setup();
    let w = map_win(&mut core, 1, 400, 300);
    let mut shell = connect(&mut server);
    let g0 = gen_of(&shell.reply(&mut server, &mut core, r#"{"id":"a","cmd":"snapshot"}"#));
    // three commands in one write: executed in this order
    shell.send(&format!(
        r#"{{"id":1,"cmd":"navigate","output":{o},"to":{{"canvas":[100,100]}},"zoom":2.0}}
{{"id":2,"cmd":"navigate","output":{o},"to":{{"delta":[50,-50]}}}}
{{"id":3,"cmd":"move_element","element":{},"to":[7.5,8.5]}}"#,
        eref(&core, w)
    ));
    let got = shell.read_until(&mut server, &mut core, |g| {
        g.iter().filter(|v| v.get("ok").is_some()).count() == 3
    });
    let replies: Vec<&Value> = got.iter().filter(|v| v.get("ok").is_some()).collect();
    let ids: Vec<u64> = replies
        .iter()
        .filter_map(|r| r.get("id")?.as_u64())
        .collect();
    assert_eq!(ids, [1, 2, 3]);
    let gens: Vec<u64> = replies.iter().map(|r| gen_of(r)).collect();
    assert!(
        gens[0] > g0 && gens[1] > gens[0] && gens[2] > gens[1],
        "{gens:?}"
    );
    let q = 1i64 << 16;
    assert_eq!(
        core.cameras().center(0),
        Some(infynitae_core::geom::CanvasPos {
            x: 150 * q,
            y: 50 * q
        })
    );
    assert_eq!(core.cameras().zoom(0), Some(2.0));
    assert_eq!(
        core.stage().anchor(w),
        Some(infynitae_core::geom::CanvasPoint { x: 8, y: 8 }),
        "R3: 7.5 → 8, 8.5 → 8 (ties to even)"
    );

    let before = core.cameras().center(0);
    let g = gens[2];
    for (line, code) in [
        (
            format!(r#"{{"id":4,"cmd":"navigate","output":{o},"to":{{"canvas":[1e12,0]}}}}"#),
            "invalid_argument",
        ),
        (
            format!(
                r#"{{"id":4,"cmd":"navigate","output":{o},"to":{{"canvas":[0,0]}},"zoom":-1.0}}"#
            ),
            "invalid_request",
        ),
        (
            format!(
                r#"{{"id":4,"cmd":"navigate","output":{o},"to":{{"canvas":[0,0]}},"zoom":"invalid"}}"#
            ),
            "invalid_request",
        ),
        (
            format!(
                r#"{{"id":4,"cmd":"navigate","output":{},"to":{{"canvas":[0,0]}}}}"#,
                o + 7
            ),
            "unknown_output",
        ),
        (r#"{"id":4,"cmd":"navigate"}"#.to_owned(), "invalid_request"),
        (r#"{"id":4,"cmd":"teleport"}"#.to_owned(), "unknown_command"),
        ("{not json".to_owned(), "parse_error"),
        (
            r#"{"id":4,"cmd":"viewport_restore","output":1e30}"#.to_owned(),
            "invalid_request",
        ),
    ] {
        let r = shell.reply(&mut server, &mut core, &line);
        assert_eq!(r.get("ok"), Some(&Value::Bool(false)), "{line}");
        assert_eq!(r.get("error").and_then(Value::as_str), Some(code), "{line}");
    }
    assert_eq!(core.cameras().center(0), before);
    let r = shell.reply(&mut server, &mut core, r#"{"id":5,"cmd":"snapshot"}"#);
    assert_eq!(gen_of(&r), g, "no failed request moved the generation");
}

/// INV-STAGE-3: a destroyed element's reference and another instance's fail with stale_element; a
/// later element never answers to them.
#[test]
fn stale_references_fail_and_never_alias() {
    let (mut core, mut server, o) = setup();
    let w = map_win(&mut core, 1, 400, 300);
    let old = eref(&core, w);
    core.toplevel_destroyed(w);
    let fresh = map_win(&mut core, 2, 400, 300);
    assert_ne!(eref(&core, fresh), old);
    let mut shell = connect(&mut server);
    let other = core.stage().instance().get() ^ 1;
    for line in [
        format!(r#"{{"id":1,"cmd":"focus","element":{old}}}"#),
        format!(r#"{{"id":1,"cmd":"viewport_fit","output":{o},"element":{old}}}"#),
        format!(
            r#"{{"id":1,"cmd":"focus","element":[{other},{}]}}"#,
            fresh.get()
        ),
    ] {
        let r = shell.reply(&mut server, &mut core, &line);
        assert_eq!(
            r.get("error").and_then(Value::as_str),
            Some("stale_element"),
            "{line}"
        );
    }
    assert_eq!(core.focus().target(), None);
}

/// INV-SHELL-2: events carry increasing generations; a subscriber that missed some re-syncs with a
/// Snapshot and the events whose generation is greater than the snapshot's.
#[test]
fn subscribers_get_ordered_events_and_resync_by_snapshot() {
    let (mut core, mut server, o) = setup();
    let mut sub = connect(&mut server);
    let mut cmd = connect(&mut server);
    let r = sub.reply(&mut server, &mut core, r#"{"id":1,"cmd":"subscribe"}"#);
    let g0 = gen_of(&r);
    assert!(r.get("snapshot").is_some());
    let w = map_win(&mut core, 1, 400, 300);
    cmd.reply(
        &mut server,
        &mut core,
        &format!(r#"{{"id":2,"cmd":"navigate","output":{o},"to":{{"canvas":[10,10]}}}}"#),
    );
    // both: when one refresh covers the window and the navigation, the output's event comes first
    let events = sub.read_until(&mut server, &mut core, |g| {
        ["element_added", "output_changed"].iter().all(|name| {
            g.iter()
                .any(|e| e.get("event").and_then(Value::as_str) == Some(*name))
        })
    });
    let names: Vec<&str> = events
        .iter()
        .filter_map(|e| e.get("event")?.as_str())
        .collect();
    assert!(names.contains(&"element_added"), "{names:?}");
    assert!(names.contains(&"output_changed"), "{names:?}");
    let gens: Vec<u64> = events.iter().map(gen_of).collect();
    assert!(
        gens.windows(2).all(|p| p[0] <= p[1]) && gens[0] > g0,
        "{gens:?}"
    );
    // a snapshot now, then one more change: the subscriber's next events are newer than it
    let snap = gen_of(&sub.reply(&mut server, &mut core, r#"{"id":3,"cmd":"snapshot"}"#));
    core.toplevel_metadata(w, Some("x"), None).unwrap();
    let later = sub.read_until(&mut server, &mut core, |g| !g.is_empty());
    assert_eq!(
        later[0].get("event").and_then(Value::as_str),
        Some("element_changed")
    );
    assert!(gen_of(&later[0]) > snap);
}

/// Batched events (`set_refresh_every`, the live compositor's 8 ms): a change right after a
/// refresh waits, the server names when it is owed (`wake_at`), and it arrives at the next
/// `service` after that; with nothing changing nothing is owed, so an idle loop sleeps.
#[test]
fn batched_subscribers_get_a_change_by_the_wake_up_the_server_asks_for() {
    let (mut core, mut server, _o) = setup();
    server.set_refresh_every(Duration::from_millis(40));
    let mut sub = connect(&mut server);
    sub.reply(&mut server, &mut core, r#"{"id":1,"cmd":"subscribe"}"#);
    // the subscribe refreshed just now: a change at once is held back, and owed
    let w = map_win(&mut core, 1, 400, 300);
    core.toplevel_metadata(w, Some("held"), None).unwrap();
    server.service(&mut core);
    let owed = server.wake_at().expect("a refresh is owed");
    let mut line = String::new();
    assert!(
        sub.r.read_line(&mut line).is_err(),
        "nothing yet, inside the batch: {line}"
    );
    // at the time it asked for, the change goes out
    std::thread::sleep(owed.saturating_duration_since(Instant::now()));
    server.service(&mut core);
    assert_eq!(server.wake_at(), None, "nothing owed after the refresh");
    let events = sub.read_until(&mut server, &mut core, |g| !g.is_empty());
    assert_eq!(
        events[0].get("event").and_then(Value::as_str),
        Some("element_added")
    );
}

/// C7.3 reconnect and shell crash: the compositor keeps nothing of a closed connection; a stream it
/// left open is ended (its epoch settles); a new connection starts from a Snapshot.
#[test]
fn a_closed_connection_ends_its_stream_and_a_reconnect_resyncs() {
    let (mut core, mut server, _o) = setup();
    let w = map_win(&mut core, 1, 400, 300);
    let mut shell = connect(&mut server);
    let line = format!(
        r#"{{"id":1,"cmd":"move_element","element":{},"to":[5,5],"stream":"begin"}}"#,
        eref(&core, w)
    );
    let r = shell.reply(&mut server, &mut core, &line);
    assert_eq!(r.get("ok"), Some(&Value::Bool(true)));
    let open = |core: &Core| {
        core.scale_state(w)
            .is_some_and(|s| s.epoch.open && s.epoch.kind == Some(InteractionKind::ShellStream))
    };
    assert!(open(&core));
    drop(shell); // the shell crashed
    let end = Instant::now() + Duration::from_secs(5);
    while server.connections() > 0 && Instant::now() < end {
        server.service(&mut core);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(server.connections(), 0);
    assert!(!open(&core), "the stream's epoch settled");
    assert_eq!(
        core.stage().anchor(w),
        Some(infynitae_core::geom::CanvasPoint { x: 5, y: 5 }),
        "nothing rolled back"
    );
    let mut again = connect(&mut server);
    let r = again.reply(&mut server, &mut core, r#"{"id":1,"cmd":"snapshot"}"#);
    assert!(r.get("snapshot").is_some());
}

/// A shell that stops reading is disconnected once its queue is full; the compositor never waits
/// for it. A line longer than the limit ends its connection too.
#[test]
fn a_shell_that_does_not_read_or_floods_is_disconnected() {
    let (mut core, mut server, o) = setup();
    let silent = connect(&mut server);
    let mut sub_line = silent.w.try_clone().unwrap();
    sub_line
        .write_all(b"{\"id\":1,\"cmd\":\"subscribe\"}\n")
        .unwrap();
    let mut cmd = connect(&mut server);
    let _ = cmd.reply(&mut server, &mut core, r#"{"id":0,"cmd":"snapshot"}"#);
    assert_eq!(server.connections(), 2);
    // each navigate is one output_changed event for the subscriber, which never reads
    let mut n = 0;
    let end = Instant::now() + Duration::from_secs(20);
    while server.connections() == 2 && Instant::now() < end {
        n += 1;
        cmd.send(&format!(
            r#"{{"id":{n},"cmd":"navigate","output":{o},"to":{{"canvas":[{n},0]}}}}"#
        ));
        server.service(&mut core);
        if n % 64 == 0 {
            // let the reader catch up; the replies to `cmd` are read and dropped
            let _ = cmd.read_until(&mut server, &mut core, |g| g.len() >= 64);
        }
    }
    assert_eq!(
        server.connections(),
        1,
        "the silent subscriber was dropped after {n} events"
    );
    drop(silent);
    let mut flood = connect(&mut server);
    let long = "x".repeat(infynitae_ipc::protocol::MAX_LINE + 10);
    let _ = flood.w.write_all(long.as_bytes());
    let end = Instant::now() + Duration::from_secs(5);
    while server.connections() == 2 && Instant::now() < end {
        server.service(&mut core);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        server.connections(),
        1,
        "the flooding connection was closed"
    );
}

/// OB-35 (its T1 criterion): an attention mark is an event; it does not survive unmap or destroy,
/// and the shell is told so by an event.
#[test]
fn attention_marks_end_with_unmap_and_destroy_and_the_shell_is_told() {
    let (mut core, mut server, _o) = setup();
    let a = map_win(&mut core, 1, 400, 300);
    let b = map_win(&mut core, 2, 300, 200);
    let mut sub = connect(&mut server);
    sub.reply(&mut server, &mut core, r#"{"id":1,"cmd":"subscribe"}"#);
    let attention = |events: &[Value]| -> Option<String> {
        events
            .iter()
            .rfind(|e| e.get("event").and_then(Value::as_str) == Some("attention"))
            .map(|e| e.get("elements").unwrap().to_json())
    };
    for (victim, end) in [(a, "unmap"), (b, "destroy")] {
        core.activation_request(victim, false).unwrap();
        let ev = sub.read_until(&mut server, &mut core, |g| attention(g).is_some());
        assert_eq!(
            attention(&ev),
            Some(format!("[{}]", eref(&core, victim))),
            "{end}"
        );
        if end == "unmap" {
            core.toplevel_committed(victim, win(1, 400, 300, false))
                .unwrap();
        } else {
            core.toplevel_destroyed(victim);
        }
        let ev = sub.read_until(&mut server, &mut core, |g| attention(g).is_some());
        assert_eq!(
            attention(&ev).as_deref(),
            Some("[]"),
            "no mark survives the {end}"
        );
        assert!(core.focus().attention().is_empty());
    }
}

/// One shell stream at a time: while one shell's stream is open, another shell's stream steps are
/// refused with busy (its atomic commands still run); once the first ends, the second may stream.
#[test]
fn a_second_shell_cannot_join_an_open_stream() {
    let (mut core, mut server, o) = setup();
    let w = map_win(&mut core, 1, 400, 300);
    let mut a = connect(&mut server);
    let mut b = connect(&mut server);
    let mv = |stream: &str| {
        format!(
            r#"{{"id":1,"cmd":"move_element","element":{},"to":[1,1],"stream":"{stream}"}}"#,
            eref(&core, w)
        )
    };
    let (begin, step, end) = (mv("begin"), mv("step"), mv("end"));
    assert_eq!(
        a.reply(&mut server, &mut core, &begin).get("ok"),
        Some(&Value::Bool(true))
    );
    for line in [&begin, &step, &end] {
        let r = b.reply(&mut server, &mut core, line);
        assert_eq!(
            r.get("error").and_then(Value::as_str),
            Some("busy"),
            "{line}"
        );
    }
    let nav = format!(r#"{{"id":2,"cmd":"navigate","output":{o},"to":{{"canvas":[3,3]}}}}"#);
    assert_eq!(
        b.reply(&mut server, &mut core, &nav).get("ok"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        a.reply(&mut server, &mut core, &end).get("ok"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        b.reply(&mut server, &mut core, &begin).get("ok"),
        Some(&Value::Bool(true))
    );
}

/// A subscribed slow reader whose outbox fills while it is streaming is disconnected;
/// its open stream settles, remaining queued stream steps are dropped, and they do not
/// reopen or orphan Core's shell stream.
#[test]
fn a_subscribed_slow_reader_whose_outbox_fills_while_streaming_is_disconnected_and_stream_settles()
{
    let (mut core, mut server, o) = setup();
    let w = map_win(&mut core, 1, 400, 300);
    let open = |core: &Core| {
        core.scale_state(w)
            .is_some_and(|s| s.epoch.open && s.epoch.kind == Some(InteractionKind::ShellStream))
    };

    let mut streamer = connect(&mut server);
    // Subscribe so that state updates produce events in streamer's outbox
    streamer.send(r#"{"id":1,"cmd":"subscribe"}"#);
    let _ = streamer.read_until(&mut server, &mut core, |g| !g.is_empty());

    // Begin a stream
    let begin = format!(
        r#"{{"id":2,"cmd":"move_element","element":{},"to":[1,1],"stream":"begin"}}"#,
        eref(&core, w)
    );
    assert_eq!(
        streamer.reply(&mut server, &mut core, &begin).get("ok"),
        Some(&Value::Bool(true))
    );
    assert!(open(&core), "stream should be open");

    // Queue stream steps from streamer, but streamer stops reading socket replies/events
    for step_id in 3..=20 {
        let step = format!(
            r#"{{"id":{step_id},"cmd":"move_element","element":{},"to":[{step_id},{step_id}],"stream":"step"}}"#,
            eref(&core, w)
        );
        streamer.send(&step);
    }

    // Let the reader thread populate server.rx with the queued steps
    std::thread::sleep(Duration::from_millis(50));

    // Flood events to fill streamer's outbox (1024) and socket buffer
    let mut cmd = connect(&mut server);
    let _ = cmd.reply(&mut server, &mut core, r#"{"id":0,"cmd":"snapshot"}"#);
    let mut n = 0;
    let end = Instant::now() + Duration::from_secs(20);
    while server.connections() == 2 && Instant::now() < end {
        n += 1;
        cmd.send(&format!(
            r#"{{"id":{n},"cmd":"navigate","output":{o},"to":{{"canvas":[{n},0]}}}}"#
        ));
        server.service(&mut core);
        if n % 64 == 0 {
            let _ = cmd.read_until(&mut server, &mut core, |g| g.len() >= 64);
        }
    }

    assert_eq!(
        server.connections(),
        1,
        "streamer should have been disconnected"
    );
    assert!(
        !open(&core),
        "stream epoch must be settled, not left open by queued steps"
    );

    // Drain remaining navigate replies from cmd
    let _ = cmd.read_until(&mut server, &mut core, |g| {
        g.iter().any(|v| v.get("id") == Some(&Value::Num(n as f64)))
    });

    // A new stream can be begun by the surviving connection without being blocked as busy
    let begin_new = format!(
        r#"{{"id":100000,"cmd":"move_element","element":{},"to":[50,50],"stream":"begin"}}"#,
        eref(&core, w)
    );
    let r = cmd.reply(&mut server, &mut core, &begin_new);
    assert_eq!(
        r.get("ok"),
        Some(&Value::Bool(true)),
        "new connection must be able to stream"
    );
    assert!(open(&core));
}

/// A stream can only be stepped or ended by the live connection that began it; an idle connection
/// cannot step or end a stream that was never begun.
#[test]
fn a_stream_cannot_be_stepped_without_being_begun() {
    let (mut core, mut server, _o) = setup();
    let w = map_win(&mut core, 1, 400, 300);
    let mut shell = connect(&mut server);
    let step = format!(
        r#"{{"id":1,"cmd":"move_element","element":{},"to":[1,1],"stream":"step"}}"#,
        eref(&core, w)
    );
    let r = shell.reply(&mut server, &mut core, &step);
    assert_eq!(
        r.get("error").and_then(Value::as_str),
        Some("refused"),
        "step without begin must be refused"
    );
    let end = format!(
        r#"{{"id":2,"cmd":"move_element","element":{},"to":[1,1],"stream":"end"}}"#,
        eref(&core, w)
    );
    let r = shell.reply(&mut server, &mut core, &end);
    assert_eq!(
        r.get("error").and_then(Value::as_str),
        Some("refused"),
        "end without begin must be refused"
    );
}

/// Malformed requests are refused with the precise code and change nothing; string ids echo;
/// titles with any Unicode survive the JSON round trip.
#[test]
fn malformed_requests_are_refused_precisely_and_unicode_survives() {
    let (mut core, mut server, o) = setup();
    let w = map_win(&mut core, 1, 400, 300);
    core.toplevel_metadata(w, Some("日本語 \"quoted\" \\ tab\t😀"), Some("app"))
        .unwrap();
    let mut shell = connect(&mut server);
    let i = core.stage().instance().get();
    let before = core.cameras().center(0);
    for (line, code) in [
        (
            format!(r#"{{"id":"x","cmd":"focus","element":[{i},0]}}"#),
            "invalid_request",
        ),
        (
            format!(r#"{{"id":"x","cmd":"focus","element":[{i},1.5]}}"#),
            "invalid_request",
        ),
        (
            format!(r#"{{"id":"x","cmd":"focus","element":[{i},-1]}}"#),
            "invalid_request",
        ),
        (
            format!(r#"{{"id":"x","cmd":"focus","element":[{i}]}}"#),
            "invalid_request",
        ),
        (
            format!(r#"{{"id":"x","cmd":"focus","element":"{i}:1"}}"#),
            "invalid_request",
        ),
        (
            format!(
                r#"{{"id":"x","cmd":"move_element","element":[{i},{}],"to":[1,2],"stream":"later"}}"#,
                w.get()
            ),
            "invalid_request",
        ),
        (
            format!(
                r#"{{"id":"x","cmd":"navigate","output":{o},"to":{{"canvas":[1,2],"delta":[1,2]}},"to":{{}}}}"#
            ),
            "parse_error",
        ),
        (r#"[1,2,3]"#.to_owned(), "parse_error"),
        (r#"{"id":"x"}"#.to_owned(), "invalid_request"),
    ] {
        let r = shell.reply(&mut server, &mut core, &line);
        assert_eq!(r.get("error").and_then(Value::as_str), Some(code), "{line}");
        if code != "parse_error" {
            assert_eq!(r.get("id").and_then(Value::as_str), Some("x"), "{line}");
        }
    }
    assert_eq!(core.cameras().center(0), before);
    let r = shell.reply(&mut server, &mut core, r#"{"id":"snap","cmd":"snapshot"}"#);
    let title = r
        .get("snapshot")
        .and_then(|s| s.get("elements"))
        .and_then(Value::as_array)
        .and_then(|e| e[0].get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    assert_eq!(title.as_deref(), Some("日本語 \"quoted\" \\ tab\t😀"));
}

/// The `layers` diagnostic lists each window's surfaces and the rects they are drawn at, and
/// changes nothing (the generation stays).
#[test]
fn layers_lists_each_windows_surfaces_and_where_they_are_drawn() {
    let (mut core, mut server, _) = setup();
    let w = map_win(&mut core, 1, 300, 200);
    let mut shell = connect(&mut server);
    let g0 = gen_of(&shell.reply(&mut server, &mut core, r#"{"id":1,"cmd":"snapshot"}"#));
    let r = shell.reply(&mut server, &mut core, r#"{"id":2,"cmd":"layers"}"#);
    let windows = r.get("snapshot").and_then(|s| s.get("windows")).unwrap();
    let win = &windows.as_array().unwrap()[0];
    assert_eq!(win.get("id").unwrap().to_json(), eref(&core, w));
    let surfaces = win.get("surfaces").unwrap().as_array().unwrap();
    assert_eq!(surfaces.len(), 1);
    assert_eq!(
        surfaces[0].get("role").and_then(Value::as_str),
        Some("root")
    );
    assert_eq!(surfaces[0].get("size").unwrap().to_json(), "[300,200]");
    let drawn = win.get("drawn").unwrap().as_array().unwrap();
    assert_eq!(drawn.len(), 1, "the root is drawn on the one output");
    let rect = drawn[0].get("rect").unwrap().as_array().unwrap();
    let (w_px, h_px) = (
        rect[2].as_f64().unwrap() - rect[0].as_f64().unwrap(),
        rect[3].as_f64().unwrap() - rect[1].as_f64().unwrap(),
    );
    assert_eq!(
        (w_px, h_px),
        (300.0, 200.0),
        "at zoom 1 it is drawn at its size"
    );
    assert_eq!(gen_of(&r), g0, "a diagnostic changes nothing");
}

/// L8 (owner, 2026-10-31): the shell socket keeps at most MAX_CONNECTIONS open; one more is closed
/// at once, the acceptor goes on, and a closed connection frees its place.
#[test]
fn connections_beyond_the_limit_are_closed_and_the_socket_keeps_accepting() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    let (_core, mut server, _) = setup();
    let dir = std::env::temp_dir().join(format!("t1_shell_limit_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("shell.sock");
    let listener = UnixListener::bind(&path).unwrap();
    server.listen(listener, path.clone(), Box::new(|_| true));
    let closed_at_once = |s: &mut UnixStream| {
        s.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        matches!(s.read(&mut [0u8; 1]), Ok(0))
    };
    let mut open: Vec<UnixStream> = (0..infynitae_ipc::server::MAX_CONNECTIONS)
        .map(|_| UnixStream::connect(&path).unwrap())
        .collect();
    // the acceptor has taken them all
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !closed_at_once(open.last_mut().unwrap()),
        "within the limit it stays"
    );
    let mut extra = UnixStream::connect(&path).unwrap();
    assert!(closed_at_once(&mut extra), "one more is closed");
    // a closed one frees its place
    drop(open.pop());
    std::thread::sleep(Duration::from_millis(300));
    let mut again = UnixStream::connect(&path).unwrap();
    assert!(
        !closed_at_once(&mut again),
        "the acceptor still runs and has room"
    );
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `lock` (2026-11-06, live/infynitae-sleep-lock before a sleep): the server answers ok and tells
/// the adapter to lock (`Serviced::lock`); nothing in Core changes.
#[test]
fn lock_asks_the_adapter_to_lock() {
    let (mut core, mut server, _) = setup();
    let mut shell = connect(&mut server);
    shell.send(r#"{"id":9,"cmd":"lock"}"#);
    let end = Instant::now() + Duration::from_secs(5);
    let mut locked = false;
    while Instant::now() < end && !locked {
        locked = server.service(&mut core).lock;
    }
    assert!(locked, "the server asks the adapter to lock");
    let reply = shell
        .read_until(&mut server, &mut core, |got| !got.is_empty())
        .pop()
        .unwrap();
    assert_eq!(reply.get("id").and_then(Value::as_u64), Some(9));
    assert_eq!(reply.get("ok"), Some(&Value::Bool(true)));
}

fn setup_capture() -> (Core, infynitae_core::InputPort, ShellServer) {
    let (core, input, shell, _token) = Core::new(PersistedCameras::default());
    let server = ShellServer::new(shell, std::sync::Arc::new(|| {}));
    (core, input, server)
}

fn wait_until(
    server: &mut ShellServer,
    core: &mut Core,
    cond: impl Fn(&mut ShellServer, &Core) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        server.service(core);
        if cond(server, core) {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("condition not met within 2s");
}

#[test]
fn capture_chord_delivers_pressed_chord_and_rejects_second_client() {
    use infynitae_core::PhysicalEvent;
    use infynitae_core::input::bindings::Modifiers;
    use infynitae_core::input::keys::KEY_Q;
    use infynitae_core::protocol::EffectBuf;

    let (mut core, mut input, mut server) = setup_capture();
    let mut c1 = connect(&mut server);
    c1.send(r#"{"id":1,"cmd":"capture-chord"}"#);
    wait_until(&mut server, &mut core, |_, c| c.is_capturing_key());
    assert!(server.wake_at().is_some(), "timeout wake is scheduled");

    let mut c2 = connect(&mut server);
    c2.send(r#"{"id":2,"cmd":"capture_chord"}"#);
    let busy = c2
        .read_until(&mut server, &mut core, |got| !got.is_empty())
        .pop()
        .unwrap();
    assert_eq!(busy.get("id").and_then(Value::as_u64), Some(2));
    assert_eq!(busy.get("ok"), Some(&Value::Bool(false)));
    assert_eq!(busy.get("error").and_then(Value::as_str), Some("busy"));
    assert!(core.is_capturing_key());

    let mut fx = EffectBuf::default();
    let logo_shift = Modifiers {
        logo: true,
        shift: true,
        ..Modifiers::default()
    };
    core.physical_input(
        &mut input,
        PhysicalEvent::KeyboardKey {
            key: KEY_Q,
            pressed: true,
            modifiers: logo_shift,
            mods_changed: false,
            time_us: 100,
        },
        &mut fx,
    )
    .unwrap();
    core.physical_input(
        &mut input,
        PhysicalEvent::KeyboardKey {
            key: KEY_Q,
            pressed: false,
            modifiers: logo_shift,
            mods_changed: false,
            time_us: 110,
        },
        &mut fx,
    )
    .unwrap();

    let reply = c1
        .read_until(&mut server, &mut core, |got| !got.is_empty())
        .pop()
        .unwrap();
    assert_eq!(reply.get("id").and_then(Value::as_u64), Some(1));
    assert_eq!(reply.get("ok"), Some(&Value::Bool(true)));
    assert_eq!(
        reply.get("chord").and_then(Value::as_str),
        Some("SUPER+SHIFT+Q")
    );
    assert!(!core.is_capturing_key());
    assert!(server.wake_at().is_none());
}

#[test]
fn capture_chord_escape_cancels_with_cancelled_error() {
    use infynitae_core::PhysicalEvent;
    use infynitae_core::input::bindings::Modifiers;
    use infynitae_core::input::keys::KEY_ESC;
    use infynitae_core::protocol::EffectBuf;

    let (mut core, mut input, mut server) = setup_capture();
    let mut client = connect(&mut server);
    client.send(r#"{"id":3,"cmd":"capture-chord"}"#);
    wait_until(&mut server, &mut core, |_, c| c.is_capturing_key());

    let mut fx = EffectBuf::default();
    core.physical_input(
        &mut input,
        PhysicalEvent::KeyboardKey {
            key: KEY_ESC,
            pressed: true,
            modifiers: Modifiers::default(),
            mods_changed: false,
            time_us: 200,
        },
        &mut fx,
    )
    .unwrap();

    let reply = client
        .read_until(&mut server, &mut core, |got| !got.is_empty())
        .pop()
        .unwrap();
    assert_eq!(reply.get("id").and_then(Value::as_u64), Some(3));
    assert_eq!(reply.get("ok"), Some(&Value::Bool(false)));
    assert_eq!(
        reply.get("error").and_then(Value::as_str),
        Some("cancelled")
    );
    assert!(!core.is_capturing_key());
    assert!(server.wake_at().is_none());
}

#[test]
fn capture_chord_disconnect_cancels_core_capture() {
    let (mut core, _input, mut server) = setup_capture();
    let mut client = connect(&mut server);
    client.send(r#"{"id":4,"cmd":"capture-chord"}"#);
    wait_until(&mut server, &mut core, |_, c| c.is_capturing_key());

    drop(client);
    wait_until(&mut server, &mut core, |_, c| !c.is_capturing_key());
    assert!(server.wake_at().is_none());

    let mut next = connect(&mut server);
    next.send(r#"{"id":5,"cmd":"capture-chord"}"#);
    wait_until(&mut server, &mut core, |_, c| c.is_capturing_key());
}

#[test]
fn capture_chord_times_out_and_clears_wake() {
    let (mut core, _input, mut server) = setup_capture();
    server.set_capture_timeout(Duration::from_millis(30));
    let mut client = connect(&mut server);
    client.send(r#"{"id":6,"cmd":"capture-chord"}"#);
    wait_until(&mut server, &mut core, |_, c| c.is_capturing_key());
    assert!(server.wake_at().is_some());

    let reply = client
        .read_until(&mut server, &mut core, |got| !got.is_empty())
        .pop()
        .unwrap();
    assert_eq!(reply.get("id").and_then(Value::as_u64), Some(6));
    assert_eq!(reply.get("ok"), Some(&Value::Bool(false)));
    assert_eq!(reply.get("error").and_then(Value::as_str), Some("timeout"));
    assert!(!core.is_capturing_key());
    assert!(server.wake_at().is_none());
}

#[test]
fn show_window_menu_emits_ipc_event_and_window_menu_commands_apply() {
    let (mut core, mut server, _o) = setup();
    let w = map_win(&mut core, 1, 400, 300);
    let mut sub = connect(&mut server);
    let reply = sub.reply(&mut server, &mut core, r#"{"id":1,"cmd":"subscribe"}"#);
    assert_eq!(reply.get("ok"), Some(&Value::Bool(true)));

    // a window in the background cannot open the menu: only the focused one answers a click
    let mut cmd0 = connect(&mut server);
    let focus_w = format!(r#"{{"id":9,"cmd":"focus","element":{}}}"#, eref(&core, w));
    let r = cmd0.reply(&mut server, &mut core, &focus_w);
    assert_eq!(r.get("ok"), Some(&Value::Bool(true)));
    let other = map_win(&mut core, 2, 200, 150);
    assert_ne!(core.focus().target(), Some(other));
    core.show_window_menu(other, LocalPoint { x: 1, y: 1 });
    assert!(
        core.window_menu().is_none(),
        "an unfocused window opened the menu"
    );

    core.show_window_menu(w, LocalPoint { x: 24, y: 12 });
    let is_menu = |e: &Value| e.get("event").and_then(Value::as_str) == Some("window_menu");
    let ev = sub
        .read_until(&mut server, &mut core, |got| got.iter().any(is_menu))
        .into_iter()
        .find(is_menu)
        .unwrap();
    assert_eq!(ev.get("event").and_then(Value::as_str), Some("window_menu"));
    assert_eq!(
        ev.get("element").map(Value::to_json).as_deref(),
        Some(eref(&core, w).as_str())
    );
    // 400x300 centred at (-200, -150) on 1920x1080 camera (0, 0) -> top-left on screen (760, 390)
    assert_eq!(
        ev.get("position").map(Value::to_json).as_deref(),
        Some("[784,402]")
    );
    assert_eq!(ev.get("on_top"), Some(&Value::Bool(false)));
    assert_eq!(ev.get("maximized"), Some(&Value::Bool(false)));
    assert_eq!(ev.get("fullscreen"), Some(&Value::Bool(false)));

    let mut cmd = connect(&mut server);
    let w_ref = eref(&core, w);
    let r1 = cmd.reply(
        &mut server,
        &mut core,
        &format!(r#"{{"id":2,"cmd":"keep_on_top","element":{w_ref}}}"#),
    );
    assert_eq!(r1.get("ok"), Some(&Value::Bool(true)));
    assert!(core.stage().is_above(w));

    let r2 = cmd.reply(
        &mut server,
        &mut core,
        &format!(r#"{{"id":3,"cmd":"maximize","element":{w_ref}}}"#),
    );
    assert_eq!(r2.get("ok"), Some(&Value::Bool(true)));
    assert!(core.is_maximized(w));

    let r3 = cmd.reply(
        &mut server,
        &mut core,
        &format!(r#"{{"id":4,"cmd":"minimize","element":{w_ref}}}"#),
    );
    assert_eq!(r3.get("ok"), Some(&Value::Bool(true)));
    assert!(core.stage().is_minimized(w));

    let r4 = cmd.reply(
        &mut server,
        &mut core,
        &format!(r#"{{"id":5,"cmd":"close","element":{w_ref}}}"#),
    );
    assert_eq!(r4.get("ok"), Some(&Value::Bool(true)));

    // "End" to "<app> is not responding": the window's app is ended as by Super+Shift+Delete
    let r5 = cmd.reply(
        &mut server,
        &mut core,
        &format!(r#"{{"id":6,"cmd":"force_close","element":{w_ref}}}"#),
    );
    assert_eq!(r5.get("ok"), Some(&Value::Bool(true)));
}

#[test]
fn desktop_menu_emits_immediately_even_during_refresh_batching() {
    use infynitae_core::PhysicalEvent;
    use infynitae_core::input::bindings::Modifiers;
    let (mut core, mut input, shell, mut outputs) = Core::new(PersistedCameras::default());
    let (o, _) = core
        .output_connected(
            &mut outputs,
            OutputDescriptor {
                key: OutputKey {
                    device: "test".into(),
                    connector: "HDMI-A-1".into(),
                    make: "Test".into(),
                    model: "Test".into(),
                    serial: None,
                },
                mode: (1920, 1080),
                transform: Transform::Normal,
                scale_120: 120,
                refresh_mhz: 60_000,
            },
        )
        .unwrap();
    let _ = core.render_list(o);
    let mut server = ShellServer::new(shell, Arc::new(|| {}));
    server.set_refresh_every(Duration::from_secs(60));
    let mut sub = connect(&mut server);
    let reply = sub.reply(&mut server, &mut core, r#"{"id":1,"cmd":"subscribe"}"#);
    assert_eq!(reply.get("ok"), Some(&Value::Bool(true)));

    // Move pointer onto empty canvas and right-click
    core.physical_input_vec(
        &mut input,
        PhysicalEvent::PointerMotion {
            delta: (10.0, 20.0),
            delta_unaccel: (10.0, 20.0),
            time_us: 1_000,
        },
    )
    .unwrap();
    core.physical_input_vec(
        &mut input,
        PhysicalEvent::PointerButton {
            button: 0x111,
            pressed: true,
            modifiers: Modifiers::default(),
            time_us: 2_000,
        },
    )
    .unwrap();
    assert!(core.desktop_menu().is_some());
    let is_dm = |e: &Value| e.get("event").and_then(Value::as_str) == Some("desktop_menu");
    let ev = sub
        .read_until(&mut server, &mut core, |got| got.iter().any(is_dm))
        .into_iter()
        .find(is_dm)
        .unwrap();
    assert_eq!(ev.get("output").and_then(Value::as_str), Some("HDMI-A-1"));
    assert_eq!(
        ev.get("position").map(Value::to_json).as_deref(),
        Some("[970,560]")
    );
}

/// `arrange` (2026-11-21): a layout by name for the cluster of the window named; an unknown
/// layout (spiral was removed on 2026-11-28, grid on 2026-11-29) is an invalid request and moves
/// nothing.
#[test]
fn arrange_packs_the_named_windows_cluster() {
    let (mut core, mut server, _o) = setup();
    // both open centred in the view, one over the other
    let a = map_win(&mut core, 1, 400, 300);
    let b = map_win(&mut core, 2, 400, 300);
    let at = |core: &Core, id| core.stage().anchor(id).map(|p| (p.x, p.y));
    assert_eq!(at(&core, a), at(&core, b));
    let mut cmd = connect(&mut server);
    let a_ref = eref(&core, a);
    for (id, layout) in [(1, "spiral"), (2, "grid")] {
        let bad = cmd.reply(
            &mut server,
            &mut core,
            &format!(r#"{{"id":{id},"cmd":"arrange","layout":"{layout}","element":{a_ref}}}"#),
        );
        assert_eq!(
            bad.get("error").and_then(Value::as_str),
            Some("invalid_request"),
            "{layout}"
        );
        assert_eq!(at(&core, a), at(&core, b));
    }
    let a_at = at(&core, a).unwrap();
    let ok = cmd.reply(
        &mut server,
        &mut core,
        &format!(r#"{{"id":3,"cmd":"arrange","layout":"magnet","element":{a_ref}}}"#),
    );
    assert_eq!(ok.get("ok"), Some(&Value::Bool(true)));
    // both over the middle, so neither has a side to keep: A, first in the cluster, stays and
    // B goes to the nearest free spot, flush above it
    assert_eq!(at(&core, a), Some(a_at));
    assert_eq!(
        at(&core, b),
        Some((a_at.0, a_at.1 - 300)),
        "B flush above A"
    );
}

/// `clipboard` answers the history the adapter last gave (`set_clipboard`), empty before it gives
/// one; `clipboard_use`, `clipboard_pin` and `clipboard_delete` go to the adapter as asks, and one
/// without its entry, or a pin without `on`, is refused.
#[test]
fn clipboard_answers_the_adapters_history_and_passes_its_asks_on() {
    use infynitae_ipc::protocol::{Ask, ClipboardAsk};
    let (mut core, mut server, _) = setup();
    let mut shell = connect(&mut server);
    let r = shell.reply(&mut server, &mut core, r#"{"id":1,"cmd":"clipboard"}"#);
    assert_eq!(
        r.get("snapshot").and_then(|s| s.get("clipboard")),
        Some(&Value::Arr(Vec::new()))
    );
    server.set_clipboard(json::parse(r#"[{"id":4,"pinned":false,"text":"hello"}]"#).unwrap());
    let r = shell.reply(&mut server, &mut core, r#"{"id":2,"cmd":"clipboard"}"#);
    assert_eq!(
        r.get("snapshot").unwrap().to_json(),
        r#"{"clipboard":[{"id":4,"pinned":false,"text":"hello"}]}"#
    );
    for (line, ask) in [
        (
            r#"{"id":3,"cmd":"clipboard_use","entry":4}"#,
            ClipboardAsk::Use(4),
        ),
        (
            r#"{"id":4,"cmd":"clipboard_pin","entry":4,"on":true}"#,
            ClipboardAsk::Pin(4, true),
        ),
        (
            r#"{"id":5,"cmd":"clipboard_delete","entry":4}"#,
            ClipboardAsk::Delete(4),
        ),
        (r#"{"id":6,"cmd":"clipboard_clear"}"#, ClipboardAsk::Clear),
    ] {
        shell.send(line);
        let end = Instant::now() + Duration::from_secs(5);
        let mut asks = Vec::new();
        while Instant::now() < end && asks.is_empty() {
            asks = server.service(&mut core).asks;
        }
        assert_eq!(asks, [Ask::Clipboard(ask)], "{line}");
        let reply = shell
            .read_until(&mut server, &mut core, |got| !got.is_empty())
            .pop()
            .unwrap();
        assert_eq!(reply.get("ok"), Some(&Value::Bool(true)), "{line}");
    }
    for line in [
        r#"{"id":"x","cmd":"clipboard_use"}"#,
        r#"{"id":"x","cmd":"clipboard_pin","entry":4}"#,
    ] {
        let r = shell.reply(&mut server, &mut core, line);
        assert_eq!(
            r.get("error").and_then(Value::as_str),
            Some("invalid_request"),
            "{line}"
        );
    }
}

#[test]
#[ignore = "measurement; run in release with --ignored --nocapture"]
fn bench_service_unchanged_with_subscriber() {
    let (mut core, mut server, _o) = setup();
    for i in 1..=20u64 {
        let id = core.toplevel_created();
        let _ = core.toplevel_metadata(
            id,
            Some(&format!("Infynitae Compositor Notes — Window {i}")),
            Some(&format!("org.example.app{i}")),
        );
        let _ = core
            .toplevel_committed(id, win(i, 640, 480, false))
            .unwrap();
        let _ = core.toplevel_committed(id, win(i, 640, 480, true)).unwrap();
    }
    let mut shell = connect(&mut server);
    let sub = shell.reply(&mut server, &mut core, r#"{"id":1,"cmd":"subscribe"}"#);
    assert_eq!(sub.get("ok"), Some(&Value::Bool(true)));

    const RUNS: usize = 40;
    const BATCH: usize = 500;
    for _ in 0..3 {
        for _ in 0..BATCH {
            std::hint::black_box(server.service(&mut core).changed);
        }
    }
    let mut samples = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let t0 = Instant::now();
        for _ in 0..BATCH {
            std::hint::black_box(server.service(&mut core).changed);
        }
        samples.push(t0.elapsed().as_secs_f64() * 1e6 / (BATCH as f64));
    }
    samples.sort_by(f64::total_cmp);
    let med = samples[RUNS / 2];
    let iqr = samples[RUNS * 3 / 4] - samples[RUNS / 4];
    println!(
        "ShellServer::service unchanged (20 windows, 1 subscriber) n={RUNS} median={med:.3} us/call IQR={iqr:.3} us/call range={:.3}-{:.3} us/call",
        samples[0],
        samples[RUNS - 1]
    );
}
