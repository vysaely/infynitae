//! Display-free benchmark of the compositor's per-frame adapter path (`convert::output_elements`,
//! `convert::output_elements_screencopy`, `cursor_animation_due`, transparency/privacy predicates,
//! and registry/window lookups).
//!
//! Measurement, not a gate: `#[ignore]`, run explicitly in release:
//!
//! `nice -n 19 cargo test --release -p infynitae-backend-headless --test perf_frame_path -- --ignored --nocapture`

mod common;

use std::hint::black_box;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use common::input::*;
use common::{Lockstep, Probe, output};
use infynitae_backend_headless::VirtualOutput;
use infynitae_core::geom::CanvasPos;
use infynitae_core::navigation::PersistedCameras;
use infynitae_wayland::convert;
use infynitae_wayland::cursor::{TestCursorImageDesc, TestTempDir, make_xcursor_file};
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use wayland_client::protocol::wl_shm;
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    Shape, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;

wayland_client::delegate_noop!(Probe: ignore WpCursorShapeManagerV1);
wayland_client::delegate_noop!(Probe: ignore WpCursorShapeDeviceV1);

fn bind_cursor_shape(r: &Rig) -> WpCursorShapeDeviceV1 {
    let (name, _, _) =
        r.ls.probe
            .globals
            .iter()
            .find(|(_, i, _)| i == "wp_cursor_shape_manager_v1")
            .cloned()
            .expect("wp_cursor_shape_manager_v1 offered");
    let mgr: WpCursorShapeManagerV1 = r.ls.registry().bind(name, 1, &r.ls.qh, ());
    let pointer = r.ls.probe.pointer.clone().expect("probe pointer");
    mgr.get_pointer(&pointer, &r.ls.qh, ())
}

const APP_IDS: &[&str] = &[
    "org.mozilla.firefox",
    "com.mitchellh.ghostty",
    "org.chromium.Chromium",
    "code",
    "com.obsproject.Studio",
    "org.kde.dolphin",
    "discord",
    "org.gnome.TextEditor",
    "com.spotify.Client",
    "org.libreoffice.LibreOffice",
];

fn paint(ls: &mut Lockstep, idx: usize, argb: u32) {
    let (w, h) = ls.probe.surfaces[idx].size;
    let len = (w * h * 4) as usize;
    let fd = smithay::reexports::rustix::fs::memfd_create(
        "infynitae-perf-frame",
        smithay::reexports::rustix::fs::MemfdFlags::CLOEXEC,
    )
    .unwrap();
    let file = std::fs::File::from(fd);
    std::os::unix::fs::FileExt::write_all_at(&file, &argb.to_le_bytes().repeat(len / 4), 0)
        .unwrap();
    let shm = ls.probe.shm.clone().unwrap();
    let pool = shm.create_pool(file.as_fd(), len as i32, &ls.qh, ());
    let b = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &ls.qh, ());
    let wl = &ls.probe.surfaces[idx].wl;
    wl.attach(Some(&b), 0, 0);
    wl.damage_buffer(0, 0, w, h);
    wl.commit();
    ls.pump();
}

fn install_cursor_theme(rig: &mut Rig) -> TestTempDir {
    let dir = TestTempDir::new("perf-frame-cursor");
    let cursors = dir.path().join("bench").join("cursors");
    std::fs::create_dir_all(&cursors).unwrap();
    let px_default = [0x44u8, 0x33, 0x22, 0xFF].repeat(24 * 24);
    let default_bytes = make_xcursor_file(&[(24, 24, 24, (2, 2), 0, &px_default)]);
    std::fs::write(cursors.join("default"), default_bytes).unwrap();
    let anim_pixels: Vec<Vec<u8>> = (0..12)
        .map(|i| [i as u8 * 20, 0x40, 0x80, 0xFF].repeat(24 * 24))
        .collect();
    let anim_descs: Vec<TestCursorImageDesc<'_>> = anim_pixels
        .iter()
        .map(|px| (24, 24, 24, (12, 12), 50, px.as_slice()))
        .collect();
    std::fs::write(cursors.join("wait"), make_xcursor_file(&anim_descs)).unwrap();
    rig.ls
        .state
        .set_cursor_theme_with_search_paths("bench", 24, vec![dir.path().to_path_buf()]);
    dir
}

/// Builds `windows` mapped toplevels (each with 2 subsurfaces = 3 surfaces/window) arranged in a
/// grid centred in the view so every surface is visible when zoomed out to `zoom`.
fn scene(windows: usize, zoom: f64) -> Rig {
    let persisted = PersistedCameras::from_entries(vec![(
        VirtualOutput::key("A"),
        CanvasPos { x: 0, y: 0 },
        zoom,
    )])
    .unwrap();
    let mut r = Rig::new(Lockstep::with(persisted, &[output((1920, 1080), 120)]));
    let qh = r.ls.qh.clone();
    let cols = 5usize;
    for i in 0..windows {
        let w = r.ls.probe.toplevel(&qh, "W", (640, 480), 12);
        if let Some(tl) = r.ls.probe.surfaces[w].toplevel.clone() {
            tl.set_app_id(APP_IDS[i % APP_IDS.len()].to_string());
            tl.set_title(format!("Infynitae Compositor Notes — Document {i}"));
        }
        r.ls.pump();
        paint(&mut r.ls, w, 0xFF00_0000 | ((i as u32) * 0x0A_0B0C));
        for (j, off) in [(37, 41), (301, 222)].into_iter().enumerate() {
            let s =
                r.ls.probe
                    .subsurface(&qh, "S", w, off, (150 + 20 * j as i32, 90), false);
            r.ls.pump();
            paint(&mut r.ls, s, 0xFFFF_0000 >> (8 * j));
        }
        r.ls.probe.surfaces[w].wl.commit();
        r.ls.pump();
        r.frame();
        let (dx, dy) = if i % cols == cols - 1 {
            (((cols - 1) as f64) * 700.0, -520.0)
        } else {
            (-700.0, 0.0)
        };
        r.button(BTN_MIDDLE, true, logo());
        r.motion((dx * zoom, dy * zoom));
        r.button(BTN_MIDDLE, false, logo());
    }
    let core = r.ls.state.core();
    let ids: Vec<_> = r.ls.state.elements().collect();
    let (mut sx, mut sy) = (0i64, 0i64);
    for &id in &ids {
        let a = core.stage().anchor(id).unwrap();
        sx += a.x + 320;
        sy += a.y + 240;
    }
    let (gx, gy) = (sx / ids.len() as i64, sy / ids.len() as i64);
    let c = core.cameras().center(0).unwrap();
    let (cx, cy) = (c.x as f64 / 65536.0, c.y as f64 / 65536.0);
    r.button(BTN_MIDDLE, true, logo());
    r.motion(((cx - gx as f64) * zoom, (cy - gy as f64) * zoom));
    r.button(BTN_MIDDLE, false, logo());
    // Render one frame so ProjectionFrame is current, then place pointer squarely on a window
    // (row 1 lies above the gap between rows 1 and 2 in the 5x4 grid) so wp_cursor_shape_v1 works.
    r.frame();
    r.motion((0.0, -80.0));
    r.motion((1.0, 0.0));
    r.ls.state.border_width = 1;
    r.ls.state.window_corners = 8.0;
    r.ls.state.corners_drawn = true;
    r.ls.state.clip_to_geometry = true;
    r.ls.state.wine_transparency = true;
    r.ls.state.set_console_target();
    r
}

fn summarize(label: &str, unit: &str, samples: &mut [f64]) {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let med = samples[n / 2];
    let q1 = samples[n / 4];
    let q3 = samples[n * 3 / 4];
    let iqr = q3 - q1;
    println!(
        "{label:<52} n={n} median={med:.3} {unit} IQR={iqr:.3} {unit} range={:.3}-{:.3} {unit}",
        samples[0],
        samples[n - 1]
    );
}

fn bench(label: &str, unit: &str, runs: usize, batch: usize, scale: f64, mut f: impl FnMut()) {
    for _ in 0..3 {
        for _ in 0..batch {
            f();
        }
    }
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t0 = Instant::now();
        for _ in 0..batch {
            f();
        }
        let dt = t0.elapsed().as_secs_f64() * scale / (batch as f64);
        samples.push(dt);
    }
    summarize(label, unit, &mut samples);
}

#[test]
#[ignore = "measurement; run in release with --ignored --nocapture"]
fn per_frame_adapter_benchmarks() {
    const RUNS: usize = 40;

    let mut r = scene(20, 0.45);
    let _cursor_dir = install_cursor_theme(&mut r);
    let o = r.ls.output();
    let mut renderer = PixmanRenderer::new().unwrap();

    let shown = r.ls.state.core_mut().render_list(o).unwrap().entries.len();
    assert_eq!(shown, 60, "expected all 20 windows x 3 surfaces in view");

    let shape_dev = bind_cursor_shape(&r);

    // 1. Full output_elements (20 windows x 3 surfaces, borders + rounding + static cursor)
    bench(
        "output_elements (20w x 3s, static cursor)",
        "us/frame",
        RUNS,
        200,
        1e6,
        || {
            let (els, k) = convert::output_elements(&mut r.ls.state, &mut renderer, o).unwrap();
            black_box((els.len(), k));
        },
    );

    // 2. Full output_elements with 12-frame animated cursor
    shape_dev.set_shape(r.ls.probe.last_serial, Shape::Wait);
    r.ls.pump();
    assert_eq!(
        r.ls.state.cursor_status(),
        &CursorImageStatus::Named(CursorIcon::Wait)
    );
    bench(
        "output_elements (20w x 3s, 12f anim cursor)",
        "us/frame",
        RUNS,
        200,
        1e6,
        || {
            let (els, k) = convert::output_elements(&mut r.ls.state, &mut renderer, o).unwrap();
            black_box((els.len(), k));
        },
    );

    // 3. output_elements_screencopy (empty privacy lists vs configured privacy lists)
    bench(
        "output_elements_screencopy (20w x 3s, empty priv)",
        "us/frame",
        RUNS,
        200,
        1e6,
        || {
            let (els, k) =
                convert::output_elements_screencopy(&mut r.ls.state, &mut renderer, o, true)
                    .unwrap();
            black_box((els.len(), k));
        },
    );
    r.ls.state.privacy_apps = vec!["keepassxc".into(), "1password".into()];
    r.ls.state.privacy_titles = vec!["private".into(), "password".into()];
    bench(
        "output_elements_screencopy (20w x 3s, 2+2 priv)",
        "us/frame",
        RUNS,
        200,
        1e6,
        || {
            let (els, k) =
                convert::output_elements_screencopy(&mut r.ls.state, &mut renderer, o, true)
                    .unwrap();
            black_box((els.len(), k));
        },
    );

    // 4. cursor_animation_due (every event-loop turn)
    let now = Duration::from_millis(123);
    assert!(r.ls.state.cursor_animation_due(now).is_some());
    bench(
        "cursor_animation_due (12f animated wait)",
        "ns/call",
        RUNS,
        50_000,
        1e9,
        || {
            black_box(r.ls.state.cursor_animation_due(now));
        },
    );
    shape_dev.set_shape(r.ls.probe.last_serial, Shape::Default);
    r.ls.pump();
    assert_eq!(
        r.ls.state.cursor_status(),
        &CursorImageStatus::Named(CursorIcon::Default)
    );
    bench(
        "cursor_animation_due (1f static default)",
        "ns/call",
        RUNS,
        50_000,
        1e9,
        || {
            black_box(r.ls.state.cursor_animation_due(now));
        },
    );

    // 5. Micro: is_element_transparent (60 calls = 1 frame of 20w x 3s)
    let frame_entries =
        r.ls.state
            .core_mut()
            .render_list(o)
            .unwrap()
            .entries
            .clone();
    let elem_ids: Vec<_> = r.ls.state.elements().collect();
    bench(
        "is_element_transparent (60 calls/frame)",
        "us/frame",
        RUNS,
        500,
        1e6,
        || {
            let mut hits = 0usize;
            for e in &frame_entries {
                if r.ls.state.is_element_transparent(e.element) {
                    hits += 1;
                }
            }
            black_box(hits);
        },
    );
    bench(
        "is_element_private (60 calls/frame, 2+2 priv)",
        "us/frame",
        RUNS,
        500,
        1e6,
        || {
            let mut hits = 0usize;
            for e in &frame_entries {
                if r.ls.state.is_element_private(e.element) {
                    hits += 1;
                }
            }
            black_box(hits);
        },
    );

    // 6. Micro: SurfaceRegistry::surface & WaylandState::window at 20w/60s and 60w/180s
    bench(
        "registry.surface (60 lookups @ 60 surfaces)",
        "us/frame",
        RUNS,
        500,
        1e6,
        || {
            let reg = r.ls.state.registry();
            let mut found = 0usize;
            for e in &frame_entries {
                if reg.surface(e.surface).is_some() {
                    found += 1;
                }
            }
            black_box(found);
        },
    );
    bench(
        "state.window (20 lookups @ 20 windows)",
        "us/frame",
        RUNS,
        500,
        1e6,
        || {
            let mut found = 0usize;
            for &id in &elem_ids {
                if r.ls.state.window(id).is_some() {
                    found += 1;
                }
            }
            black_box(found);
        },
    );

    // Heavy session: 60 windows x 3 surfaces = 180 surfaces (12 rows of 520 px = 6240 px; zoom 0.15 shows 7200 px)
    let mut r60 = scene(60, 0.15);
    let o60 = r60.ls.output();
    let entries60 = r60
        .ls
        .state
        .core_mut()
        .render_list(o60)
        .unwrap()
        .entries
        .clone();
    let ids60: Vec<_> = r60.ls.state.elements().collect();
    assert_eq!(
        entries60.len(),
        180,
        "expected all 60 windows x 3 surfaces in view"
    );
    bench(
        "registry.surface (180 lookups @ 180 surfaces)",
        "us/frame",
        RUNS,
        500,
        1e6,
        || {
            let reg = r60.ls.state.registry();
            let mut found = 0usize;
            for e in &entries60 {
                if reg.surface(e.surface).is_some() {
                    found += 1;
                }
            }
            black_box(found);
        },
    );
    bench(
        "state.window (60 lookups @ 60 windows)",
        "us/frame",
        RUNS,
        500,
        1e6,
        || {
            let mut found = 0usize;
            for &id in &ids60 {
                if r60.ls.state.window(id).is_some() {
                    found += 1;
                }
            }
            black_box(found);
        },
    );
}
