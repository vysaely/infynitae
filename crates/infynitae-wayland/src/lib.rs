//! Infynitae Native Smithay adapter (FOUNDATION_ARCHITECTURE C1.2).
//!
//! Bridges Wayland protocols (compositor, xdg-shell, layer-shell, outputs, seat, presentation-time,
//! fractional scale, activation, and data control) to Core. Surface commits extract snapshots for
//! Core, Core effects drive protocol responses in order, and render elements from Core render lists
//! are presented through damage trackers.
//!
//! Every Smithay handler receives `&mut` protocol state. That state holds the Core but never an
//! authority port or the output-lifecycle token: those types are `!Send` and the state is asserted
//! `Send` below, so storing one here is a compile error (C7.4, E0277). tools/verify-architecture
//! also rejects any mention of the authority entry points in this crate's sources.

#![deny(unsafe_code)]

pub mod app_sizes;
pub mod background;
pub mod capture_indicator;
pub mod clipboard;
mod commit_timing;
pub mod convert;
pub mod corners;
pub mod cursor;
pub mod desk;
pub mod display_settings;
pub mod extension;
mod fifo;
pub mod fitted;
pub mod frame_schedule;
mod frames;
pub mod gamma;
mod handlers;
pub mod idle_inhibit;
pub mod idle_notify;
mod image_copy;
mod input_method;
pub mod journal;
mod keyboard;
mod launch;
mod layers;
pub mod limits;
mod lock;
pub mod logger;
mod not_responding;
pub mod osk;
pub mod output_management;
pub mod output_power;
mod outputs;
pub mod ownership;
mod pointer;
pub mod registry;
pub mod screencopy;
pub mod session;
mod shortcuts_inhibit;
mod signals;
mod snapshot;
mod syncobj;
pub mod tearing;
pub mod trust;
mod unmapped_ping;
pub mod virtual_input;
mod wlr_toplevels;
mod x11_keys;
pub mod xwayland;

pub use handlers::ACTIVATION_TOKENS_KEPT;
pub use handlers::FrameDone;
pub use keyboard::PreemptionStrategy;
pub use pointer::{TabletAxes, TabletEvent, TabletPadDescriptor, tablet_tool_button};

/// Acquires a mutex, recovering the inner value if a previous holder panicked.
/// Prevents one panic from cascading into repeated crashes on later lock acquisitions.
pub fn lock_unpoisoned<T: ?Sized>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

use infynitae_core::Core;
use infynitae_core::stage::ElementId;
use smithay::desktop::{PopupManager, Window};
use smithay::input::{Seat, SeatState};
use smithay::reexports::wayland_server::backend::{
    ClientData, ClientId, DisconnectReason, GlobalId, ObjectId,
};
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::wayland::compositor::{CompositorClientState, CompositorState};
use smithay::wayland::dmabuf::{DmabufFeedbackBuilder, DmabufState};
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::presentation::PresentationState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::shell::wlr_layer::WlrLayerShellState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::xdg_activation::XdgActivationState;

/// `clk_id` announced by `wp_presentation`: CLOCK_MONOTONIC on Linux. Frame times handed to
/// `complete_frames` are on this clock.
const CLOCK_MONOTONIC: u32 = 1;

/// The current time on the clock `wp_presentation` announces. A backend that presents in real
/// time takes the frame time it hands to `complete_frames` from here and from nowhere else, so
/// the timestamps clients receive are on the clock they were told (a lockstep test supplies
/// virtual frame times instead).
pub fn presentation_clock_now() -> std::time::Duration {
    smithay::utils::Clock::<smithay::utils::Monotonic>::new()
        .now()
        .into()
}

pub use idle_notify::IdleNotifyState;

/// MAX_APP_SCALE when the config has none (owner, 2026-10-31): zooming only scales what apps
/// drew; they never re-render for it (a HiDPI screen still gets its own scale). Re-rendering
/// made a terminal re-flow its text as you zoomed.
pub const DEFAULT_MAX_APP_SCALE: f64 = 1.0;

/// Compositor-side magnification/minification filter (`SCALING_FILTER`, Display Settings
/// "Zoomed windows").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ZoomFilter {
    /// Nearest-neighbor magnification when zoomed in; cached area-averaging when zoomed out.
    /// Default when `SCALING_FILTER` is absent or unrecognized (`nearest` is an alias).
    #[default]
    Sharp,
    /// Bilinear magnification when zoomed in; cached area-averaging when zoomed out (`linear`).
    Smooth,
    /// AMD FidelityFX Super Resolution 1 (EASU + mild RCAS) when zoomed in; cached area-averaging
    /// when zoomed out.
    Fsr,
    /// AMD FidelityFX Super Resolution 1 (EASU + stronger RCAS) when zoomed in; cached
    /// area-averaging when zoomed out.
    FsrSharp,
    /// Legacy option: skip zoomed-out averaging as well (no FSR).
    Fast,
}

impl ZoomFilter {
    /// Parse a `SCALING_FILTER` value (trimmed, case-insensitive). Unknown or empty values fall
    /// back to [`ZoomFilter::Sharp`], preserving today's default behaviour.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "smooth" | "linear" => Self::Smooth,
            "fsr" => Self::Fsr,
            "fsr-sharp" => Self::FsrSharp,
            "fast" => Self::Fast,
            _ => Self::Sharp,
        }
    }

    /// Canonical config token written for each variant.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sharp => "sharp",
            Self::Smooth => "smooth",
            Self::Fsr => "fsr",
            Self::FsrSharp => "fsr-sharp",
            Self::Fast => "fast",
        }
    }

    /// Whether zoomed-in enlargement runs AMD FSR 1 (`EASU` + `RCAS`).
    pub const fn is_fsr(self) -> bool {
        matches!(self, Self::Fsr | Self::FsrSharp)
    }

    /// Normalized RCAS sharpening strength in `[0.0, 1.0]` (`0.5` mild, `1.0` stronger).
    pub const fn rcas_sharpness(self) -> f32 {
        match self {
            Self::Fsr => 0.5,
            Self::FsrSharp => 1.0,
            Self::Sharp | Self::Smooth | Self::Fast => 0.0,
        }
    }

    /// Whether zoomed-out windows use area-averaging downsampling.
    pub const fn averages_zoom_out(self) -> bool {
        !matches!(self, Self::Fast)
    }

    /// Whether Smithay's base GLES texture filter for magnification is `Nearest`.
    pub const fn uses_nearest_upscale(self) -> bool {
        !matches!(self, Self::Smooth)
    }
}
/// What a backend does to each client buffer as it arrives (`set_dmabuf_mark`).
pub type DmabufMark = Box<dyn Fn(&smithay::backend::allocator::dmabuf::Dmabuf) + Send>;

/// `FRAME_GUARD`: a third of a refresh. On the owner's PC refreshes were missed from about there on (under
/// 0.8% of frames submitted earlier, 9-29% later; 2026-11-03).
pub const DEFAULT_FRAME_GUARD: u32 = 33;

/// The window border without a BORDER_WIDTH, ACCENT or BORDER_INACTIVE line: config/config's
/// values ("1", "#7aa2f7", "#333b54"), as `parse_color_hex` reads them.
const DEFAULT_BORDER_WIDTH: i32 = 1;
const DEFAULT_BORDER_ACTIVE: smithay::backend::renderer::Color32F =
    smithay::backend::renderer::Color32F::new(122.0 / 255.0, 162.0 / 255.0, 247.0 / 255.0, 1.0);
const DEFAULT_BORDER_INACTIVE: smithay::backend::renderer::Color32F =
    smithay::backend::renderer::Color32F::new(51.0 / 255.0, 59.0 / 255.0, 84.0 / 255.0, 1.0);
pub use registry::SurfaceRegistry;

/// Per-client data the composition root attaches when inserting a client.
#[derive(Debug, Default)]
pub struct ClientState {
    compositor: CompositorClientState,
    /// Whether the client is xwayland-satellite (its surfaces are X11 windows), once asked.
    x11: std::sync::OnceLock<bool>,
    /// Who the client is, for the privileged globals (`trust`). Unset: the compositor's own
    /// connection (an internal socket pair, a test), which is trusted.
    identity: std::sync::OnceLock<trust::Identity>,
    /// The client's process id when it connected (`SO_PEERCRED`), for the journal.
    pid: std::sync::OnceLock<i32>,
    /// Connected through the recorder's own socket (`session::recorder_socket_path`, M2): the
    /// replay buffer Infynitae started, left out of the capture mark.
    recorder: bool,
}

impl ClientState {
    /// A client whose identity is known when it connects (a sandbox's listener).
    pub fn with_identity(identity: trust::Identity) -> ClientState {
        let state = ClientState::default();
        let _ = state.identity.set(identity);
        state
    }

    /// Sets the identity of a client that connected to the ordinary socket (once; before its
    /// first request is read).
    pub fn identify(&self, identity: trust::Identity) {
        let _ = self.identity.set(identity);
    }

    /// Sets the process id the client connected with (once).
    pub fn set_pid(&self, pid: i32) {
        let _ = self.pid.set(pid);
    }

    pub fn pid(&self) -> Option<i32> {
        self.pid.get().copied()
    }

    /// A client of the recorder's own socket.
    pub fn recorder() -> ClientState {
        ClientState {
            recorder: true,
            ..ClientState::default()
        }
    }

    pub fn is_recorder(&self) -> bool {
        self.recorder
    }

    pub fn identity(&self) -> Option<&trust::Identity> {
        self.identity.get()
    }
}

impl ClientData for ClientState {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

/// Per-window border render state: stable element ids for the four sides, plus the last drawn
/// colour, corner radii, and commit counter (bumped when colour or corner shape changes so the
/// damage tracker repaints the border).
#[derive(Debug)]
pub struct BorderState {
    pub ids: [smithay::backend::renderer::element::Id; 4],
    pub color: smithay::backend::renderer::Color32F,
    pub shape: [f32; 4],
    pub commit: smithay::backend::renderer::utils::CommitCounter,
}

/// An element's protocol handle (C2.2: handles stay in the adapter).
struct ElementHandle {
    id: ElementId,
    window: Window,
}

/// Configuration for input devices (pointers, mice, touchpads) loaded from ~/.config/infynitae/config.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InputDeviceConfig {
    pub mouse_accel_profile: Option<String>,
    pub mouse_accel_speed: Option<f64>,
    pub touchpad_tap: Option<bool>,
    pub touchpad_natural_scroll: Option<bool>,
}

/// Protocol state handed to every Smithay handler.
pub struct WaylandState {
    core: Core,
    dh: DisplayHandle,
    compositor: CompositorState,
    #[expect(
        dead_code,
        reason = "owns the xdg-output manager global for the state's lifetime"
    )]
    output_manager: OutputManagerState,
    #[expect(
        dead_code,
        reason = "owns the wp_presentation global for the state's lifetime"
    )]
    presentation: PresentationState,
    outputs: Vec<outputs::OutputHandle>,
    pub(crate) disabled_outputs: Vec<(GlobalId, std::time::Instant)>,
    /// The compositor started a process of its own (a shortcut, a launch, the wallpaper): the
    /// session reaps exits from then on (SIGCHLD), also without an `-e` command.
    pub(crate) spawned_children: bool,
    /// What X11 apps hear while a Wayland window has focus (XWAYLAND_KEYS, `x11_keys`).
    pub(crate) x11_keys: x11_keys::X11Keys,
    /// What the backend's framebuffer is (`set_host_window_target`).
    pub(crate) target: convert::RenderTarget,
    /// The cursor clients asked for, drawn when the target draws one (`cursor`).
    cursor: smithay::input::pointer::CursorImageStatus,
    /// When the current cursor shape was set (for animated cursor pacing).
    cursor_epoch: std::time::Duration,
    /// The focus (surface and origin) and position of the last `wl_pointer.motion` delivered,
    /// and whether pointer events wait for their `wl_pointer.frame` (`pointer`).
    pointer_sent: pointer::Sent,
    /// Core's `PointerMotion` effects applied, counted before a repeat is dropped (for tests).
    pointer_motions: u64,
    arrow: cursor::Arrow,
    capture_indicator: capture_indicator::CaptureIndicator,
    /// The desktop journal (`journal`): written only once a session opens it.
    journal: journal::Journal,
    /// Per-app remembered window sizes across launches (`app_sizes`).
    app_sizes: app_sizes::AppSizes,
    /// Apps out of sight yield the CPU; the game gets game mode (`background`).
    background: background::Background,
    pub(crate) cursor_theme: std::sync::Mutex<Option<cursor::CursorThemeManager>>,
    /// Cached `(scale.to_bits(), is_animated)` for the active named cursor so static cursors
    /// skip locking `cursor_theme` on every 1–8 kHz input wakeup.
    pub(crate) cursor_animated_cache: std::cell::Cell<Option<(u64, bool)>>,
    pub(crate) config_home: Option<std::path::PathBuf>,
    pub(crate) xcursor_path: Option<String>,
    xdg_shell: XdgShellState,
    shm: ShmState,
    popups: PopupManager,
    /// The number of xdg popups created so far: each popup's creation number orders the
    /// popups of its toplevel in the snapshot (xdg-shell stacking; see `snapshot`).
    popups_created: u64,
    seats: SeatState<WaylandState>,
    /// The single seat, with pointer and keyboard.
    seat: Seat<WaylandState>,
    pub(crate) popup_grab: Option<smithay::desktop::PopupGrab<WaylandState>>,
    pub(crate) nested_grab_keep_pointer: bool,
    pub(crate) ordered_preemption_strategy: keyboard::PreemptionStrategy,
    #[expect(
        dead_code,
        reason = "owns the zwp_pointer_constraints_v1 global for the state's lifetime"
    )]
    pointer_constraints: PointerConstraintsState,
    #[expect(
        dead_code,
        reason = "owns the zwp_relative_pointer_manager_v1 global for the state's lifetime"
    )]
    relative_pointer: RelativePointerManagerState,
    #[expect(
        dead_code,
        reason = "owns the zwp_pointer_gestures_v1 global for the state's lifetime"
    )]
    pointer_gestures: PointerGesturesState,
    #[expect(
        dead_code,
        reason = "owns the wp_fractional_scale_manager_v1 global for the state's lifetime"
    )]
    fractional_scale_manager: FractionalScaleManagerState,
    #[expect(
        dead_code,
        reason = "owns the wp_viewporter global for the state's lifetime"
    )]
    viewporter: ViewporterState,
    /// `wp_cursor_shape_v1`: a client names a cursor shape; the compositor draws it from the
    /// user's cursor theme (`cursor`), the same as a named cursor.
    #[expect(
        dead_code,
        reason = "owns the wp_cursor_shape_manager_v1 global for the state's lifetime"
    )]
    cursor_shape: smithay::wayland::cursor_shape::CursorShapeManagerState,
    /// `zxdg_exporter_v2` / `zxdg_importer_v2`: a portal dialog (file chooser, screen-share
    /// picker) takes another client's window as its parent, as `xdg_toplevel.set_parent` does.
    xdg_foreign: smithay::wayland::xdg_foreign::XdgForeignState,
    /// `wp_single_pixel_buffer_manager_v1`: one-colour buffers (scaled by a viewport), drawn as
    /// solid colour by every renderer here.
    #[expect(
        dead_code,
        reason = "owns the wp_single_pixel_buffer_manager_v1 global for the state's lifetime"
    )]
    single_pixel_buffer: smithay::wayland::single_pixel_buffer::SinglePixelBufferState,
    /// `ext_foreign_toplevel_list_v1`: the window list for bars and task switchers. A window is
    /// listed while it is mapped; Smithay keeps only weak handles, so the strong ones are here.
    foreign_toplevel_list: smithay::wayland::foreign_toplevel_list::ForeignToplevelListState,
    /// Apps keeping the screens on (`idle_inhibit`).
    idle_inhibit: idle_inhibit::IdleInhibit,
    /// Fullscreen games' frames shown at once (`tearing`).
    tearing: tearing::Tearing,
    #[expect(
        dead_code,
        reason = "owns the wp_fifo_manager_v1 global for the state's lifetime"
    )]
    fifo: smithay::wayland::fifo::FifoManagerState,
    /// Commits held until the time they are to be shown at (`commit_timing`).
    commit_timing: commit_timing::CommitTiming,
    /// Explicit sync, when the backend's GPU supports it (`syncobj`).
    syncobj: Option<smithay::wayland::drm_syncobj::DrmSyncobjState>,
    /// Clients whose held commits may apply: FIFO barriers lifted, commit times reached
    /// ([`Self::apply_released`]).
    released: Vec<smithay::reexports::wayland_server::Client>,
    /// Each finger's last location sent (`touch`: a cancel needs it).
    touch_last: Vec<(u32, infynitae_core::geom::CanvasPos)>,
    /// Lock-surface touch slots `(slot, (x, y))` for cancelling stationary fingers on the lock.
    lock_touch_last: Vec<(u32, (f64, f64))>,
    /// `zwp_tablet_manager_v2`: pens, drawing tablets and pad buttons (`pointer`).
    #[expect(
        dead_code,
        reason = "owns the zwp_tablet_manager_v2 global for the state's lifetime"
    )]
    tablet_manager: smithay::wayland::tablet_manager::TabletManagerState,
    pub(crate) tablet: pointer::TabletState,
    foreign_toplevels: std::collections::HashMap<
        ElementId,
        smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle,
    >,
    /// Input methods, text input and virtual keyboards (`input_method`).
    pub(crate) input_method: input_method::InputMethodState,
    /// `zwlr_output_manager_v1`: display settings tools (`output_management`).
    pub(crate) output_management: output_management::OutputManagementState,
    /// `zwlr_foreign_toplevel_manager_v1`: task bars (`wlr_toplevels`).
    wlr_toplevels: wlr_toplevels::WlrToplevelsState,
    /// `zwp_keyboard_shortcuts_inhibit_manager_v1` (`shortcuts_inhibit`).
    shortcuts_inhibit: shortcuts_inhibit::ShortcutsInhibitState,
    /// `wp_content_type_v1`: a surface says it shows a photo, a video or a game (`content_type`).
    #[expect(
        dead_code,
        reason = "owns the wp_content_type_manager_v1 global for the state's lifetime"
    )]
    content_type: smithay::wayland::content_type::ContentTypeState,
    /// `wp_alpha_modifier_v1`: a surface's opacity multiplier, applied where its render element
    /// is built (Smithay's surface element reads it).
    #[expect(
        dead_code,
        reason = "owns the wp_alpha_modifier_v1 global for the state's lifetime"
    )]
    alpha_modifier: smithay::wayland::alpha_modifier::AlphaModifierState,
    /// `xdg_system_bell_v1`: an app rings the bell; accepted and ignored (no sound or flash yet).
    #[expect(
        dead_code,
        reason = "owns the xdg_system_bell_v1 global for the state's lifetime"
    )]
    system_bell: smithay::wayland::xdg_system_bell::XdgSystemBellState,
    /// `wl_data_device_manager`: clipboard selection and drag-and-drop offers (2026-10-16).
    /// Selections are Smithay protocol objects; who sees and sets them follows Core's
    /// keyboard focus (`SeatHandler::focus_changed`).
    data_device: DataDeviceState,
    /// `zwp_primary_selection_device_manager_v1`: the primary selection, same focus rule.
    primary_selection: PrimarySelectionState,
    /// `zwlr_data_control_manager_v1` and `ext_data_control_manager_v1` (2026-10-25): clipboard
    /// tools (wl-copy, clipboard managers) set and read selections without a window of their own.
    /// Without them wl-copy mapped a window on every copy, which the open-focus rule could take
    /// for one the user opened (the camera jumped to it on every text selection).
    pub(crate) wlr_data_control: smithay::wayland::selection::wlr_data_control::DataControlState,
    pub(crate) ext_data_control: smithay::wayland::selection::ext_data_control::DataControlState,
    /// The client that set the clipboard and the primary selection (Smithay accepts a selection
    /// only from the keyboard-focused client). A selection whose owner's connection is gone is
    /// cleared, so other clients are told it is gone (Smithay does not do it by itself).
    pub(crate) selection_owners: [Option<ClientId>; 2],
    pub(crate) selection_sources: [Option<ObjectId>; 2],
    /// The compositor's copy of the clipboard and its history (`CLIPBOARD_PERSIST`,
    /// `CLIPBOARD_HISTORY`).
    pub clipboard: clipboard::Clipboard,
    pub(crate) data_control_owner: Option<(
        smithay::wayland::selection::SelectionTarget,
        Option<ClientId>,
        Option<ObjectId>,
    )>,
    /// The icon of the drag a client holds (`start_drag`), drawn at the pointer until the drop.
    pub(crate) drag_icon: Option<pointer::DragIcon>,
    /// The client and press serial of the last window menu shown at a client's request: a popup
    /// grab the same client asks with the same press is refused (`grab`), so the two menus of one
    /// right-click do not both open and the window menu keeps the pointer.
    pub(crate) window_menu_press: Option<(ClientId, smithay::utils::Serial)>,
    /// `xdg_activation_v1` (B10.7, INV-INPUT-9, W-SM-8).
    activation: XdgActivationState,
    /// Who may use the privileged globals (`trust`, `ALLOW_*`).
    pub(crate) trust: trust::SharedPolicy,
    /// `wp_security_context_manager_v1`: sandboxes (Flatpak) connect their apps through it.
    _security_context: smithay::wayland::security_context::SecurityContextState,
    /// Listeners a sandbox created, for the session loop to serve (`Session::dispatch`).
    pub(crate) security_listeners: Vec<(
        smithay::wayland::security_context::SecurityContextListenerSource,
        smithay::wayland::security_context::SecurityContext,
    )>,
    /// `zwlr_layer_shell_v1` (L1–L8) and its surfaces, in creation order.
    layer_shell: WlrLayerShellState,
    layers: Vec<layers::LayerHandle>,
    registry: SurfaceRegistry,
    elements: Vec<ElementHandle>,
    pub(crate) serial_outputs:
        std::collections::VecDeque<(smithay::utils::Serial, infynitae_core::output::OutputId)>,
    pub screencopy: screencopy::ScreencopyState,
    pub gamma: gamma::GammaState,
    /// Night light is on (`desk`), at this many kelvin (`NIGHT_LIGHT_TEMP`).
    /// The on-screen keyboard: which presses open it, and whether it is shown (`osk`).
    pub(crate) osk: osk::OskState,
    pub(crate) night_light: bool,
    pub(crate) night_light_temp: u32,
    /// The keyboard layout last written for the panels (`desk::note_keyboard_layout`).
    pub(crate) keyboard_layout_written: Option<usize>,
    /// The layout and options the config asked for when the keymap was last built
    /// ([`configured_xkb_names`]): a reload builds it again only when they change.
    xkb_names: (String, String),
    /// The config's screen settings at the last reload, and a change the backend has not taken
    /// yet (`display_settings`).
    display_settings: Option<display_settings::DisplaySettings>,
    display_change: Option<display_settings::DisplayChange>,
    pub output_power: output_power::OutputPowerState,
    /// Virtual pointers and seat-keymap virtual keyboards, as real input (`virtual_input`).
    pub(crate) virtual_input: virtual_input::VirtualInputState,
    /// `ext-image-copy-capture-v1` output capture (`image_copy`); frames join `screencopy`'s queue.
    #[expect(
        dead_code,
        reason = "owns the ext-image-copy-capture globals for the state's lifetime"
    )]
    image_copy: image_copy::ImageCopyState,
    pub dmabuf: DmabufState,
    /// The linux-dmabuf global, replaced when the backend names its GPU (`set_dmabuf_main_device`).
    dmabuf_global: Option<smithay::wayland::dmabuf::DmabufGlobal>,
    /// FIT_IS_FULLSCREEN and the window now filling each screen (`fitted`).
    pub fitted: fitted::Fitted,
    pub(crate) fitted_windows: fitted::FittedWindows,
    /// FRAME_GUARD: LATENCY off, how late in a refresh, in percent, a frame waits for the next.
    pub frame_guard_percent: u32,
    /// Run on each client buffer as it arrives (`set_dmabuf_mark`).
    pub(crate) dmabuf_mark: Option<DmabufMark>,
    /// A client's commit brought a buffer since the backend last asked (`take_new_buffer`).
    pub(crate) new_buffer: bool,
    /// What the session log last said of a pointer confine and a pointer lock request.
    pub(crate) constraint_logged: [Option<bool>; 2],
    /// The GPU clients allocate on (`set_dmabuf_main_device`), also offered to capture sessions.
    pub(crate) dmabuf_main_dev: Option<libc::dev_t>,
    /// Frames waiting for the GPU to finish them, for the backend (`take_frame_waits`); `None`:
    /// this backend does not wait.
    frame_waits: Option<Vec<handlers::FrameWait>>,
    /// Per-client and total cap on active `FrameWait` blockers.
    frame_wait_budget:
        handlers::FrameWaitBudget<smithay::reexports::wayland_server::backend::ClientId>,
    /// The formats clients may allocate (`set_dmabuf_device_formats`).
    dmabuf_formats: Vec<smithay::backend::allocator::Format>,
    /// Those the screens can show as they are (`add_dmabuf_scanout_formats`).
    dmabuf_scanout_formats: Vec<smithay::backend::allocator::Format>,
    /// Render-only dmabuf feedback (no scanout tranche), sent to a surface when it leaves fullscreen.
    dmabuf_render_feedback: Option<smithay::wayland::dmabuf::DmabufFeedback>,
    pub(crate) popup_pointer_grab_serial: Option<smithay::utils::Serial>,
    /// Install serial of the popup keyboard grab (the latest level of the chain), the identity by
    /// which teardown releases exactly that grab (A1).
    pub(crate) popup_keyboard_grab_serial: Option<smithay::utils::Serial>,
    /// The caller-owned effect buffer of C14.3 for the hot entries (input, commit): cleared,
    /// not freed, between events.
    effects: infynitae_core::protocol::EffectBuf,
    /// Reused storage: the elements one frame tick completes.
    ticked: Vec<infynitae_core::stage::ElementId>,
    #[expect(
        dead_code,
        reason = "owns the zxdg_decoration_manager_v1 global for the state's lifetime"
    )]
    xdg_decoration: smithay::wayland::shell::xdg::decoration::XdgDecorationState,
    pub border_width: i32,
    pub border_ignore_csd: bool,
    /// CLIP_TO_GEOMETRY: a window's surfaces are drawn only inside its window geometry, not in the
    /// margins apps keep around it (stale pixels there showed as black blocks beside Discord).
    pub clip_to_geometry: bool,
    /// SQUARE_CORNERS: every window is told it is tiled on all four sides, so apps that round
    /// their corners and draw shadows draw a plain rectangle instead.
    pub square_corners: bool,
    /// LATENCY: when each screen's frame is drawn (frame_schedule).
    pub latency_mode: crate::frame_schedule::LatencyMode,
    /// LATENCY_STATS: input-to-screen times in the session log every 10 s.
    pub latency_stats: bool,
    /// With LATENCY_STATS, the surface slowest to make into an element since the turn's last
    /// [`Self::take_slowest_surface`] (`convert::SlowestSurface`).
    slowest_surface: convert::SlowestSurface,
    /// GPU_RELIEF: a screen missing refreshes slows the windows out of use.
    pub gpu_relief: bool,
    /// WINDOW_CORNERS: the radius of a window's free corners, logical px (0 square; corners.rs).
    pub window_corners: f32,
    /// Whether the backend draws rounded corners (the DRM backend, once its corner shaders
    /// compiled): elsewhere windows stay square and borders keep their plain layout.
    pub corners_drawn: bool,
    /// This frame's rounded windows and border pieces, sorted by index into the element list
    /// returned by `convert::output_elements*` (avoids per-frame `HashMap` + `Id::clone`).
    pub rounding: Vec<(usize, convert::Rounding)>,
    pub border_active: smithay::backend::renderer::Color32F,
    pub border_inactive: smithay::backend::renderer::Color32F,
    pub border_state: std::collections::HashMap<infynitae_core::stage::ElementId, BorderState>,
    /// Scratch buffer reused across frames for `convert::output_elements_*` so
    /// `ProjectionFrame::entries` is not cloned into a fresh `Vec` every frame.
    pub(crate) frame_entries: Vec<infynitae_core::render::FrameEntry>,
    pub rendered_elements: Vec<infynitae_core::stage::ElementId>,
    pub input_config: InputDeviceConfig,
    pub scaling_filter: ZoomFilter,
    pub direct_scanout: Option<bool>,
    /// Client buffers may also go on overlay planes (`OVERLAY_PLANES`, off by default: amdgpu
    /// refused page flips for Electron's viewport-scaled subsurfaces there).
    pub overlay_planes: bool,
    /// The cursor on the GPU's cursor plane (`HARDWARE_CURSOR`, on by default): it moves without
    /// a redraw, and a fullscreen game with a cursor still goes to the screen directly.
    pub hardware_cursor: bool,
    pub wallpaper: Option<String>,
    pub wallpaper_mode: Option<String>,
    pub wallpaper_parallax: Option<String>,
    /// The config was read once: a wallpaper change after it restarts the wallpaper (the
    /// session script starts the first one).
    wallpaper_loaded: bool,
    pub keyboard_repeat_delay: i32,
    pub keyboard_repeat_rate: i32,
    pub private_elements: std::collections::HashSet<infynitae_core::stage::ElementId>,
    pub privacy_apps: Vec<String>,
    pub privacy_titles: Vec<String>,
    pub wine_transparency: bool,
    pub force_transparent_apps: Vec<String>,
    pub manual_idle_inhibit: bool,
    /// `ext_idle_notifier_v1`: user idle notifications for external idle listeners (swayidle).
    pub idle_notify: IdleNotifyState,
    /// Current virtual time for test harnesses driving the adapter in virtual time.
    pub(crate) current_time: Option<std::time::Duration>,
    /// Windows asked to close, until they go or their client answers a ping (`not_responding`).
    pub(crate) not_responding: not_responding::Watches<smithay::wayland::shell::xdg::ShellClient>,
    /// Windows configured but not drawn yet, pinged until they are (`unmapped_ping`).
    pub(crate) unmapped: unmapped_ping::Unmapped,
    /// The config's `EXEC_*` commands, by the index Core's `Effect::Exec` names.
    pub(crate) exec_commands: Vec<String>,
    /// Processes started from shortcuts, to tell the windows the user opened (`launch`).
    pub(crate) launches: launch::Launches,
    /// Directory holding live desktop scripts (launch.sh, infynitae-reload). Defaults to `live`
    /// in the [checkout](checkout_dir) in the real binary; test harnesses point it at a temporary
    /// folder.
    pub live_dir: std::path::PathBuf,
    /// Directory holding portal communication sockets (`bound_keys`, `shortcuts.sock`).
    /// `None` disables portal shortcut notification (e.g. in test harnesses).
    pub portal_runtime_dir: Option<std::path::PathBuf>,
    /// The session's own Wayland socket, X display and cookie, given to the shortcut actions
    /// (`launch.sh`) as to every other client the session starts (INV-XWAYLAND-1); `None` until
    /// the session listens (`set_client_env`). Before 2026-11-06 the actions got none of it and
    /// `live/env.sh` guessed: the newest socket in the session log, the first X socket in
    /// /tmp/.X11-unix, the newest cookie.
    pub(crate) client_env: Option<outputs::ClientEnv>,
    /// FOCUS_ON_OPEN / TELEPORT_ON_OPEN = "user" (the default): only windows the user opened.
    pub(crate) focus_open_user_only: bool,
    pub(crate) teleport_open_user_only: bool,
    /// FOCUS_ON_OPEN = "priority": new windows take the focus unless it is busy
    /// (`open_focus_held`).
    pub focus_open_priority: bool,
    /// The control menu's Do Not Disturb flag file (`do_not_disturb`); None without a runtime dir.
    pub dnd_flag: Option<std::path::PathBuf>,
    /// FOCUS_ON_ACTIVATE = "user" (the default): only tokens from the user's launches or the app
    /// itself move the focus (`request_activation`).
    pub(crate) activate_user_only: bool,
    /// `ext-session-lock-v1`, when the backend enforces it (`enable_session_lock`).
    session_lock: Option<lock::SessionLock>,
    // probe builds only: the Send assertion must be the one and only error
    #[cfg(feature = "probe_store_port_in_state")]
    leaked_port: infynitae_core::InputPort,
    #[cfg(feature = "probe_store_output_token_in_state")]
    leaked_token: infynitae_core::OutputLifecycleToken,
}

/// C7.4 / EC-15: protocol state must be `Send`.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<WaylandState>();
};

impl WaylandState {
    /// The backend draws into a window of a host compositor through GL (the nested Winit
    /// backend): its framebuffer's rows run bottom-up, so every output is drawn flipped, and the
    /// Canvas is cleared to an opaque colour (a transparent clear lets the host's desktop show
    /// through). The headless backend keeps the default: top-down rows, a transparent clear.
    pub fn set_host_window_target(&mut self) {
        self.set_target(convert::RenderTarget {
            flip_y: true,
            clear: convert::CANVAS_CLEAR,
            draw_cursor: false,
        });
    }

    /// The backend owns the display (the console backend): nobody else draws the pointer, so the
    /// compositor does (T8); the Canvas is opaque. The framebuffer's rows run top-down (Smithay's
    /// DRM compositor renders into its own swapchain the right way up).
    pub fn set_console_target(&mut self) {
        self.screencopy.enable_capture();
        self.set_target(convert::RenderTarget {
            flip_y: false,
            clear: convert::CANVAS_CLEAR,
            draw_cursor: true,
        });
    }

    fn set_target(&mut self, target: convert::RenderTarget) {
        self.target = target;
        for h in &mut self.outputs {
            if let (Some(model), Some(view)) = (self.core.output(h.id), self.core.view(h.id)) {
                h.tracker = convert::damage_tracker(model, &view, self.target);
                h.tracker_k = view.k;
            }
        }
    }

    /// Removes disabled output globals whose delay has elapsed.
    pub fn prune_disabled_outputs(&mut self) {
        if self.disabled_outputs.is_empty() {
            return;
        }
        let now = std::time::Instant::now();
        self.disabled_outputs.retain(|(global, deadline)| {
            if *deadline <= now {
                self.dh.remove_global::<WaylandState>(global.clone());
                false
            } else {
                true
            }
        });
    }

    /// How many absolute motions Core has sent, counting those the adapter then dropped as a
    /// repeat of what the client has (for tests: a motion Core should not have sent is seen even
    /// when it changed nothing on the wire).
    pub fn pointer_motions(&self) -> u64 {
        self.pointer_motions
    }

    /// Number of disabled output globals awaiting removal (for tests).
    pub fn disabled_outputs_count(&self) -> usize {
        self.disabled_outputs.len()
    }

    /// Forces expiration of disabled outputs' removal delays (for tests).
    pub fn expire_disabled_outputs(&mut self) {
        let past = std::time::Instant::now() - std::time::Duration::from_secs(1);
        for (_, deadline) in &mut self.disabled_outputs {
            *deadline = past;
        }
    }
}

impl WaylandState {
    /// Creates the globals (`wl_compositor` v6 and `wl_subcompositor`, `wl_shm`, `xdg_wm_base`,
    /// `zxdg_output_manager_v1`, `wp_presentation`, `wl_seat` with pointer and keyboard,
    /// `zwp_relative_pointer_manager_v1`). Output globals follow Core's effects.
    pub fn new(display: &DisplayHandle, core: Core) -> Self {
        let mut seats = SeatState::new();
        let mut seat = seats.new_wl_seat(display, "seat0");
        seat.add_pointer();
        let mut repeat_delay = std::env::var("KEYBOARD_REPEAT_DELAY")
            .ok()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(200);
        let mut repeat_rate = std::env::var("KEYBOARD_REPEAT_RATE")
            .ok()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(35);
        let mut xkb_names = configured_xkb_names("");

        if let Ok(home) = std::env::var("HOME") {
            let config_path = format!("{home}/.config/infynitae/config");
            if let Ok(content) = std::fs::read_to_string(config_path) {
                for (key, val) in content.lines().filter_map(config_line) {
                    let key = key.trim();
                    let val = val.trim();
                    match key {
                        "KEYBOARD_REPEAT_DELAY" => {
                            if let Ok(d) = val.parse::<i32>() {
                                repeat_delay = d;
                            }
                        }
                        "KEYBOARD_REPEAT_RATE" => {
                            if let Ok(r) = val.parse::<i32>() {
                                repeat_rate = r;
                            }
                        }
                        _ => {}
                    }
                }
                xkb_names = configured_xkb_names(&content);
            }
        }

        // a layout that makes no keymap (empty, misspelled) is never the seat's: `us` then
        let (xkb_layout, xkb_options) =
            virtual_input::usable_keymap_names(&xkb_names.0, &xkb_names.1);
        virtual_input::set_seat_keymap_names(&xkb_layout, &xkb_options);
        let seat_keymap = virtual_input::keymap_text(
            &xkb_layout,
            (!xkb_options.is_empty()).then(|| xkb_options.clone()),
        );
        let xkb_config = smithay::input::keyboard::XkbConfig {
            layout: &xkb_layout,
            options: if xkb_options.is_empty() {
                None
            } else {
                Some(xkb_options)
            },
            ..Default::default()
        };
        seat.add_keyboard(xkb_config, repeat_delay, repeat_rate)
            .expect("the seat has a keyboard");
        let capabilities = convert::wm_capabilities(core.toplevel_capabilities());

        // the privileged globals are offered only to the clients the policy allows (`trust`)
        let journal = journal::Journal::default();
        let trust = trust::SharedPolicy::with_journal(journal.clone());
        if let Ok(home) = std::env::var("HOME")
            && let Ok(content) = std::fs::read_to_string(format!("{home}/.config/infynitae/config"))
        {
            trust.set(trust_policy(std::path::Path::new(&home), &content));
        }
        let live_dir = default_live_dir();
        let portal_runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
        use trust::Capability as Cap;
        // the primary selection exists before the data-control globals that also serve it
        let primary_selection = PrimarySelectionState::new::<Self>(display);
        let wlr_data_control =
            smithay::wayland::selection::wlr_data_control::DataControlState::new::<Self, _>(
                display,
                Some(&primary_selection),
                trust.gate(Cap::Clipboard).filter(),
            );
        let ext_data_control =
            smithay::wayland::selection::ext_data_control::DataControlState::new::<Self, _>(
                display,
                Some(&primary_selection),
                trust.gate(Cap::Clipboard).filter(),
            );
        let mut state = WaylandState {
            core,
            dh: display.clone(),
            compositor: CompositorState::new_v6::<Self>(display),
            output_manager: OutputManagerState::new_with_xdg_output::<Self>(display),
            fitted: fitted::Fitted::default(),
            fitted_windows: fitted::FittedWindows::new(),
            frame_guard_percent: DEFAULT_FRAME_GUARD,
            presentation: PresentationState::new::<Self>(display, CLOCK_MONOTONIC),
            outputs: Vec::new(),
            disabled_outputs: Vec::new(),
            spawned_children: false,
            x11_keys: Default::default(),
            target: convert::RenderTarget::default(),
            cursor: smithay::input::pointer::CursorImageStatus::default_named(),
            cursor_epoch: std::time::Duration::ZERO,
            pointer_sent: pointer::Sent::default(),
            pointer_motions: 0,
            arrow: cursor::Arrow::default(),
            capture_indicator: capture_indicator::CaptureIndicator::with_journal(journal.clone()),
            journal,
            app_sizes: app_sizes::AppSizes::in_memory(),
            background: background::Background::default(),
            cursor_theme: std::sync::Mutex::new(None),
            cursor_animated_cache: std::cell::Cell::new(None),
            config_home: None,
            xcursor_path: None,
            // only what Core's toplevel-request policy can grant is announced (M2)
            xdg_shell: XdgShellState::new_with_capabilities::<Self>(display, capabilities),
            shm: ShmState::new::<Self>(display, []),
            popups: PopupManager::default(),
            popups_created: 0,
            seats,
            seat,
            popup_grab: None,
            popup_pointer_grab_serial: None,
            popup_keyboard_grab_serial: None,
            nested_grab_keep_pointer: true,
            ordered_preemption_strategy: keyboard::PreemptionStrategy::Ordered,
            pointer_constraints: PointerConstraintsState::new::<Self>(display),
            relative_pointer: RelativePointerManagerState::new::<Self>(display),
            pointer_gestures: PointerGesturesState::new::<Self>(display),
            fractional_scale_manager: FractionalScaleManagerState::new::<Self>(display),
            viewporter: ViewporterState::new::<Self>(display),
            cursor_shape: smithay::wayland::cursor_shape::CursorShapeManagerState::new::<Self>(
                display,
            ),
            xdg_foreign: smithay::wayland::xdg_foreign::XdgForeignState::new::<Self>(display),
            single_pixel_buffer: smithay::wayland::single_pixel_buffer::SinglePixelBufferState::new::<
                Self,
            >(display),
            foreign_toplevel_list:
                smithay::wayland::foreign_toplevel_list::ForeignToplevelListState::new_with_filter::<
                    Self,
                >(display, trust.gate(Cap::Windows).filter()),
            idle_inhibit: idle_inhibit::IdleInhibit::new(display),
            tearing: tearing::Tearing::new(display),
            fifo: fifo::global(display),
            commit_timing: commit_timing::CommitTiming::new(display),
            syncobj: None,
            released: Vec::new(),
            touch_last: Vec::new(),
            lock_touch_last: Vec::new(),
            tablet_manager: smithay::wayland::tablet_manager::TabletManagerState::new::<Self>(
                display,
            ),
            tablet: pointer::TabletState::default(),
            foreign_toplevels: std::collections::HashMap::new(),
            shortcuts_inhibit: shortcuts_inhibit::ShortcutsInhibitState::new(display),
            wlr_toplevels: wlr_toplevels::WlrToplevelsState::new(display, trust.gate(Cap::Windows)),
            output_management: output_management::OutputManagementState::new(
                display,
                trust.gate(Cap::Display),
            ),
            input_method: input_method::InputMethodState::new(display, &trust),
            content_type: smithay::wayland::content_type::ContentTypeState::new::<Self>(display),
            alpha_modifier: smithay::wayland::alpha_modifier::AlphaModifierState::new::<Self>(
                display,
            ),
            system_bell: smithay::wayland::xdg_system_bell::XdgSystemBellState::new::<Self>(
                display,
            ),
            data_device: DataDeviceState::new::<Self>(display),
            primary_selection,
            wlr_data_control,
            ext_data_control,
            selection_owners: [None, None],
            selection_sources: [None, None],
            clipboard: clipboard::Clipboard::default(),
            data_control_owner: None,
            drag_icon: None,
            window_menu_press: None,
            activation: XdgActivationState::new::<Self>(display),
            _security_context: smithay::wayland::security_context::SecurityContextState::new::<
                Self,
                _,
            >(display, trust::SharedPolicy::unsandboxed),
            security_listeners: Vec::new(),
            layer_shell: WlrLayerShellState::new_with_filter::<Self, _>(
                display,
                trust.gate(Cap::Layers).filter(),
            ),
            layers: Vec::new(),
            registry: SurfaceRegistry::default(),
            elements: Vec::new(),
            serial_outputs: std::collections::VecDeque::new(),
            screencopy: screencopy::ScreencopyState::new(display, trust.gate(Cap::Capture)),
            gamma: gamma::GammaState::new(display, trust.gate(Cap::Display)),
            osk: osk::OskState::default(),
            night_light: false,
            night_light_temp: desk::DEFAULT_NIGHT_TEMP,
            keyboard_layout_written: None,
            xkb_names,
            display_settings: None,
            display_change: None,
            output_power: output_power::OutputPowerState::new(display, trust.gate(Cap::Display)),
            virtual_input: virtual_input::VirtualInputState::new(
                display,
                seat_keymap,
                trust.gate(Cap::Input),
            ),
            image_copy: image_copy::ImageCopyState::new(display, trust.gate(Cap::Capture)),
            dmabuf: DmabufState::new(),
            dmabuf_global: None,
            dmabuf_mark: None,
            new_buffer: false,
            constraint_logged: [None; 2],
            dmabuf_main_dev: None,
            frame_waits: None,
            frame_wait_budget: handlers::FrameWaitBudget::default(),
            dmabuf_formats: Vec::new(),
            dmabuf_scanout_formats: Vec::new(),
            dmabuf_render_feedback: None,
            effects: infynitae_core::protocol::EffectBuf::new(),
            ticked: Vec::new(),
            xdg_decoration: smithay::wayland::shell::xdg::decoration::XdgDecorationState::new::<Self>(
                display,
            ),
            border_width: DEFAULT_BORDER_WIDTH,
            border_ignore_csd: true,
            clip_to_geometry: true,
            square_corners: true,
            latency_mode: crate::frame_schedule::LatencyMode::Direct,
            latency_stats: false,
            slowest_surface: None,
            gpu_relief: true,
            border_active: DEFAULT_BORDER_ACTIVE,
            border_inactive: DEFAULT_BORDER_INACTIVE,
            window_corners: 8.0,
            corners_drawn: false,
            rounding: Vec::new(),
            border_state: std::collections::HashMap::new(),
            frame_entries: Vec::new(),
            rendered_elements: Vec::new(),
            input_config: InputDeviceConfig::default(),
            scaling_filter: ZoomFilter::default(),
            direct_scanout: Some(true),
            overlay_planes: false,
            hardware_cursor: true,
            wallpaper: None,
            wallpaper_mode: None,
            wallpaper_parallax: None,
            wallpaper_loaded: false,
            keyboard_repeat_delay: repeat_delay,
            keyboard_repeat_rate: repeat_rate,
            private_elements: std::collections::HashSet::new(),
            privacy_apps: Vec::new(),
            privacy_titles: Vec::new(),
            wine_transparency: true,
            force_transparent_apps: Vec::new(),
            manual_idle_inhibit: false,
            idle_notify: IdleNotifyState::new(display),
            current_time: None,
            not_responding: Default::default(),
            unmapped: Default::default(),
            exec_commands: Vec::new(),
            launches: launch::Launches::default(),
            live_dir,
            portal_runtime_dir,
            client_env: None,
            focus_open_user_only: false,
            focus_open_priority: true,
            dnd_flag: std::env::var_os("XDG_RUNTIME_DIR")
                .map(|d| std::path::PathBuf::from(d).join("infynitae/do-not-disturb")),
            teleport_open_user_only: true,
            activate_user_only: true,
            session_lock: None,
            // probe builds only: the Send assertion must be the one and only error
            #[cfg(feature = "probe_store_port_in_state")]
            leaked_port: unreachable!(),
            #[cfg(feature = "probe_store_output_token_in_state")]
            leaked_token: unreachable!(),
            trust,
        };
        // a guess until the backend names its GPU (the console does)
        if let Some(dev) = guess_dmabuf_device() {
            state.set_dmabuf_main_device(dev);
        }
        state.desk_start();
        state.note_keyboard_layout();
        state
    }

    /// Sets the directory holding live desktop scripts (launch.sh, infynitae-reload).
    pub fn set_live_dir(&mut self, dir: impl Into<std::path::PathBuf>) {
        self.live_dir = dir.into();
    }

    /// The GPU clients should allocate their buffers on (linux-dmabuf feedback main device): the
    /// render node the backend draws with. Replaces the global made with the previous device.
    pub fn set_dmabuf_main_device(&mut self, dev: libc::dev_t) {
        self.set_dmabuf_device_formats(dev, DMABUF_FORMATS.to_vec());
    }

    /// [`set_dmabuf_main_device`](Self::set_dmabuf_main_device) with the formats and modifiers
    /// the backend's renderer imports (tiled and compressed layouts render far faster than
    /// linear ones); an empty list keeps the linear formats.
    pub fn set_dmabuf_device_formats(
        &mut self,
        dev: libc::dev_t,
        formats: Vec<smithay::backend::allocator::Format>,
    ) {
        let formats = if formats.is_empty() {
            DMABUF_FORMATS.to_vec()
        } else {
            formats
        };
        self.dmabuf_formats = formats;
        self.dmabuf_main_dev = Some(dev);
        self.publish_dmabuf_global();
    }

    /// The formats a screen's main plane shows as they are. Clients hear of them first, so a
    /// fullscreen game allocates buffers the screen can take directly (direct scanout) and not
    /// a compressed layout only the GPU can read, which must be redrawn every frame.
    pub fn add_dmabuf_scanout_formats(
        &mut self,
        plane: impl IntoIterator<Item = smithay::backend::allocator::Format>,
    ) {
        let new = scanout_tranche(&self.dmabuf_formats, plane);
        let before = self.dmabuf_scanout_formats.len();
        for format in new {
            if !self.dmabuf_scanout_formats.contains(&format) {
                self.dmabuf_scanout_formats.push(format);
            }
        }
        if self.dmabuf_scanout_formats.len() != before {
            log_line!(
                "[infynitae] Client buffers: {} formats/modifiers the screen shows directly",
                self.dmabuf_scanout_formats.len()
            );
            self.publish_dmabuf_global();
        }
    }

    /// From now on a client's frame is applied only once the GPU has finished it; the backend
    /// takes the frames to watch with [`Self::take_frame_waits`].
    pub fn enable_frame_waits(&mut self) {
        self.frame_waits = Some(Vec::new());
    }

    /// The frames that began to wait since the last call.
    pub fn take_frame_waits(&mut self) -> Vec<handlers::FrameWait> {
        self.frame_waits
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }

    /// A frame of `client` is finished: what waited for it is applied.
    pub fn frame_ready(&mut self, client: &smithay::reexports::wayland_server::Client) {
        use smithay::wayland::compositor::CompositorHandler;
        self.frame_wait_budget.release(&client.id());
        let dh = self.dh.clone();
        self.client_compositor_state(client)
            .blocker_cleared(self, &dh);
    }

    /// The commits held for the clients in `released` apply, each client's once. Not while a
    /// frame tick or an effect is being applied: a commit applied runs the commit handler.
    pub(crate) fn apply_released(&mut self) {
        if self.released.is_empty() {
            return;
        }
        use smithay::wayland::compositor::CompositorHandler;
        let dh = self.dh.clone();
        let mut released = std::mem::take(&mut self.released);
        for client in released.drain(..) {
            self.client_compositor_state(&client)
                .blocker_cleared(self, &dh);
        }
        // the storage is kept (INV-ALLOC-1); a commit applied above may have released more
        released.append(&mut self.released);
        self.released = released;
    }

    /// The format and modifier of the buffer `id` shows, when it is a dmabuf.
    pub fn window_buffer_format(
        &self,
        id: ElementId,
    ) -> Option<smithay::backend::allocator::Format> {
        use smithay::backend::allocator::Buffer as _;
        let surface = self.window_surface(id)?;
        smithay::wayland::compositor::with_states(&surface, |states| {
            let state = states
                .data_map
                .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()?
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let dmabuf = smithay::wayland::dmabuf::get_dmabuf(state.buffer()?).ok()?;
            Some(dmabuf.format())
        })
    }

    /// Whether a client sent a buffer since the last call.
    pub fn take_new_buffer(&mut self) -> bool {
        std::mem::take(&mut self.new_buffer)
    }

    /// A backend with a display notes on each client buffer what the display needs to know of it.
    pub fn set_dmabuf_mark(&mut self, mark: DmabufMark) {
        self.dmabuf_mark = Some(mark);
    }

    /// Builds per-screen dmabuf feedback preferring `plane`'s direct-scanout formats.
    /// Sent to a fullscreen surface on that screen so Mesa/Vulkan reallocates scanout-ready buffers.
    pub fn build_scanout_dmabuf_feedback(
        &self,
        plane: impl IntoIterator<Item = smithay::backend::allocator::Format>,
    ) -> Option<smithay::wayland::dmabuf::DmabufFeedback> {
        use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
        let dev = self.dmabuf_main_dev?;
        let scanout = scanout_tranche(&self.dmabuf_formats, plane);
        if scanout.is_empty() {
            return None;
        }
        DmabufFeedbackBuilder::new(dev, self.dmabuf_formats.iter().copied())
            .add_preference_tranche(dev, Some(TrancheFlags::Scanout), scanout)
            .build()
            .ok()
    }

    /// Updates a window's per-surface `zwp_linux_dmabuf_feedback_v1` (`Some` when entering
    /// fullscreen/scanout on a screen, `None` to revert to render-only feedback when leaving).
    /// No-op if the client did not bind per-surface feedback or the feedback is unchanged.
    pub fn set_window_dmabuf_feedback(
        &self,
        window: ElementId,
        feedback: Option<&smithay::wayland::dmabuf::DmabufFeedback>,
    ) {
        let Some(target) = feedback.or(self.dmabuf_render_feedback.as_ref()) else {
            return;
        };
        let Some(surface) = self.window_surface(window) else {
            return;
        };
        smithay::wayland::compositor::with_states(&surface, |states| {
            if let Some(sf) =
                smithay::wayland::dmabuf::SurfaceDmabufFeedbackState::from_states(states)
            {
                sf.set_feedback(target);
            }
        });
    }

    /// (Re)creates the linux-dmabuf global from the device and formats known now.
    fn publish_dmabuf_global(&mut self) {
        use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
        let Some(dev) = self.dmabuf_main_dev else {
            return;
        };
        let formats = self.dmabuf_formats.clone();
        self.dmabuf_render_feedback = DmabufFeedbackBuilder::new(dev, formats.iter().copied())
            .build()
            .ok();
        let mut builder = DmabufFeedbackBuilder::new(dev, formats.iter().copied());
        if !self.dmabuf_scanout_formats.is_empty() {
            builder = builder.add_preference_tranche(
                dev,
                Some(TrancheFlags::Scanout),
                self.dmabuf_scanout_formats.iter().copied(),
            );
        }
        let global = match builder.build() {
            Ok(feedback) => self
                .dmabuf
                .create_global_with_default_feedback::<Self>(&self.dh, &feedback),
            Err(_) => self.dmabuf.create_global::<Self>(&self.dh, formats),
        };
        if let Some(old) = self.dmabuf_global.replace(global) {
            self.dmabuf.destroy_global::<Self>(&self.dh, old);
        }
    }

    pub fn set_border_config(
        &mut self,
        width: i32,
        active: smithay::backend::renderer::Color32F,
        inactive: smithay::backend::renderer::Color32F,
    ) {
        self.border_width = width.max(0);
        self.border_active = active;
        self.border_inactive = inactive;
    }

    /// Whether an element's toplevel negotiated Client-Side Decorations (CSD).
    pub fn is_csd_element(&self, element: infynitae_core::stage::ElementId) -> bool {
        use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        self.window(element)
            .and_then(|w| w.toplevel())
            .map(|t| t.current_state().decoration_mode == Some(Mode::ClientSide))
            .unwrap_or(false)
    }

    pub fn core(&self) -> &Core {
        &self.core
    }

    /// The composition root and backends reach Core through the state, as handlers do.
    pub fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    /// One Core entry into the state's reusable [`EffectBuf`](infynitae_core::protocol::EffectBuf)
    /// (C14.3), whose effects are then applied in order: `f` calls an `_into` entry of Core. On
    /// an error nothing is applied. The buffer is cleared, not freed, so a steady stream of
    /// events allocates nothing for its effects (INV-ALLOC-1).
    pub fn with_effects<R, E>(
        &mut self,
        f: impl FnOnce(&mut Core, &mut infynitae_core::protocol::EffectBuf) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut fx = std::mem::take(&mut self.effects);
        fx.clear();
        let result = f(&mut self.core, &mut fx);
        if result.is_ok() {
            self.apply(&fx);
            if self.core.take_physical_input_activity() {
                let now = self.current_time.unwrap_or_else(presentation_clock_now);
                self.notify_activity(now);
            }
        }
        self.effects = fx;
        result
    }

    /// Advances any active camera zoom glide on `output` to `now` and applies Core effects.
    pub fn zoom_tick(
        &mut self,
        output: infynitae_core::output::OutputId,
        now: std::time::Duration,
    ) {
        let fx = self.core.zoom_tick(output, now);
        if !fx.is_empty() {
            self.apply(&fx);
        }
    }

    /// A vblank of `output`: Core's frame clock decides which observed elements complete (into
    /// reused storage), and their callbacks complete and their feedback is presented.
    pub fn frame_tick(
        &mut self,
        output: infynitae_core::output::OutputId,
        now: std::time::Duration,
    ) {
        use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
        self.frame_tick_presented(output, now, 0, Kind::empty(), false, None);
    }

    /// Like [`Self::frame_tick`], forwarding hardware vblank sequence, `wp_presentation` flags,
    /// VRR/tearing status, and any directly scanned-out element to presentation feedback consumers.
    pub fn frame_tick_presented(
        &mut self,
        output: infynitae_core::output::OutputId,
        now: std::time::Duration,
        seq: u64,
        kind: smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
        variable_refresh: bool,
        zero_copy_element: Option<infynitae_core::stage::ElementId>,
    ) {
        self.frame_tick_presented_skipping(
            output,
            now,
            seq,
            kind,
            variable_refresh,
            zero_copy_element,
            &[],
        );
    }

    /// Like [`Self::frame_tick_presented`], skipping frame/feedback completion for `skip`
    /// elements whose initial-map frame was already taken at `queue_frame` time (still lifting
    /// their `wp_fifo_v1` barriers at hardware vblank).
    #[allow(clippy::too_many_arguments)]
    pub fn frame_tick_presented_skipping(
        &mut self,
        output: infynitae_core::output::OutputId,
        now: std::time::Duration,
        seq: u64,
        kind: smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
        variable_refresh: bool,
        zero_copy_element: Option<infynitae_core::stage::ElementId>,
        skip: &[infynitae_core::stage::ElementId],
    ) {
        let mut ticked = std::mem::take(&mut self.ticked);
        ticked.clear();
        self.core
            .frame_tick_into_skipping(output, skip, &mut ticked);
        self.complete_frames_presented(
            output,
            &ticked,
            now,
            seq,
            kind,
            variable_refresh,
            zero_copy_element,
        );
        self.ticked = ticked;
        self.complete_layer_frames(output, now);
        self.complete_lock_frames(output, now);
        // a fitted window set or cleared while drawing (fitted.rs) marks the window states dirty
        // after the last sync: told at this refresh (AUDIT_LAYERS finding 3)
        self.sync_wlr_toplevels();
        if self.target.draw_cursor
            && let Some(o) = self.smithay_output(output).cloned()
        {
            self.complete_cursor_frames(&o, now);
        }
        if let Some(o) = self.smithay_output(output).cloned() {
            self.complete_input_method_frames(&o, now);
        }
        // after every completion above: a held commit that applies now asks for its next frame
        self.apply_released();
    }

    /// The colour the empty Canvas is cleared to on this backend's target.
    pub fn clear_color(&self) -> smithay::backend::renderer::Color32F {
        self.target.clear
    }

    /// Sets the colour the empty Canvas is cleared to on this backend's target.
    pub fn set_clear_color(&mut self, clear: smithay::backend::renderer::Color32F) {
        self.target.clear = clear;
    }

    /// Reloads configuration from ~/.config/infynitae/config into Core and compositor state.
    /// `MAX_APP_SCALE`: how far apps render sharper as you zoom in (the scale policy's ceiling,
    /// PROV-1). Never below a screen's own scale, at most 8; absent or invalid,
    /// [`DEFAULT_MAX_APP_SCALE`].
    fn set_max_app_scale(&mut self, value: Option<f64>) {
        use infynitae_core::scale::ScalePolicyConfig;
        let screens = self
            .core
            .outputs()
            .iter()
            .map(|o| o.scale)
            .fold(1.0, f64::max);
        let h_cfg = value
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(DEFAULT_MAX_APP_SCALE)
            .clamp(screens, 8.0_f64.max(screens));
        let config = ScalePolicyConfig {
            h_cfg,
            ..*self.core.scale_config()
        };
        if config != *self.core.scale_config() {
            match self.core.set_scale_config(config) {
                Ok(fx) => self.apply(&fx),
                Err(e) => log_line!("[infynitae] MAX_APP_SCALE {h_cfg} refused: {e:?}"),
            }
        }
    }

    /// `ZOOM_SHARPEN`: "after" (apps re-render once a zoom settles, at whole scales only) or
    /// "live" (at each rung while zooming, the ladder's finer steps).
    fn set_zoom_sharpen(&mut self, after: bool) {
        use infynitae_core::scale::{DEFAULT_R, ScalePolicyConfig};
        let config = ScalePolicyConfig {
            sharpen_after: after,
            // a ratio of 2 leaves the whole scales (and the screens' own) as the only rungs
            r: if after { 2.0 } else { DEFAULT_R },
            ..*self.core.scale_config()
        };
        if config != *self.core.scale_config() {
            match self.core.set_scale_config(config) {
                Ok(fx) => self.apply(&fx),
                Err(e) => log_line!("[infynitae] ZOOM_SHARPEN refused: {e:?}"),
            }
        }
    }

    /// The defaults (config/config) of the keys `reload_config` writes straight into the state;
    /// each reload starts from them, so a key removed from the file goes back to its default as the
    /// keys read into locals do (audit B7).
    fn reset_config_keys(&mut self) {
        use infynitae_core::navigation::PanMode;
        self.core.set_pan_mode(PanMode::Free);
        self.screencopy
            .set_hide_cursor(screencopy::parse_screencopy_hide_cursor(None));
        self.capture_indicator.mode = crate::capture_indicator::CaptureMode::Edge;
        // FOCUS_FOLLOWS_MOUSE="strict"
        self.core.set_focus_follows_mouse(true);
        self.core.set_focus_follows_mouse_strict(true);
        self.core.set_focus_cycle_navigate(true);
        // FOCUS_ON_OPEN, TELEPORT_ON_OPEN and FOCUS_ON_ACTIVATE="user"
        self.core.set_focus_on_open(true);
        self.focus_open_user_only = true;
        self.focus_open_priority = false;
        self.core.set_teleport_on_open(true);
        self.teleport_open_user_only = true;
        self.core
            .set_activation_policy(infynitae_core::input::focus::ActivationPolicy::Strict);
        self.activate_user_only = true;
        self.core
            .set_enter_mode(infynitae_core::EnterMode::Maximize);
        self.core.set_fullscreen_pan(true);
        self.core
            .set_keep_on_top(infynitae_core::protocol::DEFAULT_KEEP_ON_TOP);
        self.core
            .set_placement_policy(infynitae_core::PlacementPolicy::ClusterTiling);
        self.set_clear_color(convert::CANVAS_CLEAR);
        self.border_width = DEFAULT_BORDER_WIDTH;
        self.latency_stats = false;
        self.square_corners = true;
        self.clip_to_geometry = true;
        self.border_ignore_csd = true;
        self.border_active = DEFAULT_BORDER_ACTIVE;
        self.border_inactive = DEFAULT_BORDER_INACTIVE;
        // unset: each device keeps its own
        self.input_config = InputDeviceConfig::default();
        self.keyboard_repeat_delay = 200;
        self.keyboard_repeat_rate = 35;
        if let Some(kb) = self.seat.get_keyboard() {
            kb.change_repeat_info(self.keyboard_repeat_rate, self.keyboard_repeat_delay);
        }
        self.privacy_apps.clear();
        self.privacy_titles.clear();
        self.force_transparent_apps.clear();
    }

    pub fn reload_config(&mut self) {
        let mut new_cursor_theme: Option<String> = None;
        let mut new_cursor_size: Option<u32> = None;
        let home = self
            .config_home
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| std::env::var("HOME").ok());
        if let Some(ref home) = home {
            let config_path = format!("{home}/.config/infynitae/config");
            if let Ok(content) = std::fs::read_to_string(config_path) {
                // for the clients that connect from now on
                self.trust
                    .set(trust_policy(std::path::Path::new(home), &content));
                self.reset_config_keys();
                let mut new_wallpaper: Option<String> = None;
                let mut new_wallpaper_mode: Option<String> = None;
                let mut new_wallpaper_parallax: Option<String> = None;
                let mut free_cursor_on_super = true;
                let mut bind_lines: Vec<(String, String)> = Vec::new();
                let mut exec_lines: Vec<(String, String)> = Vec::new();
                let mut max_app_scale: Option<f64> = None;
                let mut x11_keys_mode = x11_keys::Mode::default();
                // "after" unless the config says "live" (a config from before the setting too)
                let mut zoom_sharpen_after = true;
                let (mut background_priority, mut game_mode) = (true, true);
                let mut gpu_relief = true;
                let (mut tearing, mut tearing_always) = (true, false);
                let mut fit_is_fullscreen = true;
                let mut latency_mode = crate::frame_schedule::LatencyMode::Direct;
                let mut scaling_filter = ZoomFilter::default();
                let mut osk_mode = osk::OskMode::default();
                let mut zoom_feel = infynitae_core::navigation::ZoomFeel::Instant;
                // without a DIRECT_SCANOUT line: the environment's, as at start (main.rs), else on
                let mut direct_scanout = std::env::var("DIRECT_SCANOUT")
                    .map_or(true, |v| parse_bool(&v).unwrap_or(true));
                let mut touchpad_gestures = std::env::var("TOUCHPAD_GESTURES")
                    .map_or(true, |v| parse_bool(&v).unwrap_or(true));
                let mut hardware_cursor = true;
                let mut touch_edge_swipe = true;
                // off without a CLUSTER_SORT line, as in a config from before the setting
                let mut cluster_sort = infynitae_core::ClusterSort::default();
                let mut overlay_planes = false;
                let mut wine_transparency = true;
                let (mut clipboard_persist, mut clipboard_history) = (true, true);
                let mut frame_guard = DEFAULT_FRAME_GUARD;
                let mut night_light_temp = desk::DEFAULT_NIGHT_TEMP;
                // one corner for windows and the interface (owner 2026-11-13): WINDOW_CORNERS, else 8
                let mut window_corners = 8.0f32;
                // Super+I opens the System window's settings unless a PANEL_SETTINGS line says
                // otherwise
                let mut settings_panel_line = false;
                for line in content.lines() {
                    if let Some((key, val)) = config_line(line) {
                        let (key, val) = (key.as_str(), val.as_str());
                        if let Some(name) = key.strip_prefix("BIND_") {
                            bind_lines.push((name.to_ascii_uppercase(), val.to_string()));
                            continue;
                        }
                        if key.starts_with("EXEC_") {
                            exec_lines.push((key.to_string(), val.to_string()));
                            continue;
                        }
                        // the edge's panels: a key moves a built-in panel's key or opens the
                        // user's own panel (the edge reads the rest of the line itself)
                        if let Some(name) = key.strip_prefix("PANEL_") {
                            settings_panel_line |= name.eq_ignore_ascii_case("settings");
                            match panel_key(name, val) {
                                Some(PanelKey::Bind(action, chord)) => {
                                    bind_lines.push((action.to_string(), chord))
                                }
                                Some(PanelKey::Exec(line, command)) => {
                                    exec_lines.push((line, command))
                                }
                                None => {}
                            }
                            continue;
                        }
                        if let Some(name) = key.strip_prefix("PLACE_") {
                            if let Some((line, command)) = place_key(name, val) {
                                exec_lines.push((line, command));
                            }
                            continue;
                        }
                        match key {
                            "CURSOR_THEME" => {
                                let trimmed = val.trim();
                                if !trimmed.is_empty() {
                                    new_cursor_theme = Some(trimmed.to_string());
                                }
                            }
                            "CURSOR_SIZE" => {
                                if let Ok(sz) = val.parse::<u32>() {
                                    new_cursor_size = Some(sz);
                                }
                            }
                            "PAN_MODE" => match val.to_lowercase().as_str() {
                                "rts" => self
                                    .core
                                    .set_pan_mode(infynitae_core::navigation::PanMode::Rts),
                                // empty is unset: the default, as at start
                                // (docs/archive/AUDIT_CONFIG.md finding 3)
                                "free" | "" => self
                                    .core
                                    .set_pan_mode(infynitae_core::navigation::PanMode::Free),
                                _ => self
                                    .core
                                    .set_pan_mode(infynitae_core::navigation::PanMode::Grab),
                            },
                            "ZOOM_FEEL" => {
                                zoom_feel = infynitae_core::navigation::ZoomFeel::parse(val);
                            }
                            "SCREENCOPY_CURSOR" => {
                                let hide = !parse_bool(val).unwrap_or(false);
                                self.screencopy.set_hide_cursor(hide);
                            }
                            "MAX_APP_SCALE" => {
                                max_app_scale = val.parse::<f64>().ok();
                            }
                            "SCALING_FILTER" => {
                                scaling_filter = ZoomFilter::parse(val);
                            }
                            "GPU_RELIEF" => {
                                gpu_relief = parse_bool(val).unwrap_or(true);
                            }
                            "BACKGROUND_PRIORITY" => {
                                background_priority = parse_bool(val).unwrap_or(true);
                            }
                            "TEARING" => {
                                tearing = parse_bool(val).unwrap_or(true);
                                tearing_always = val.trim().eq_ignore_ascii_case("always");
                            }
                            "FIT_IS_FULLSCREEN" => {
                                fit_is_fullscreen = parse_bool(val).unwrap_or(true);
                            }
                            "FRAME_GUARD" => {
                                frame_guard = val
                                    .parse::<u32>()
                                    .map_or(DEFAULT_FRAME_GUARD, |p| p.min(90));
                            }
                            "GAME_MODE" => {
                                game_mode = parse_bool(val).unwrap_or(true);
                            }
                            "CAPTURE_INDICATOR" => {
                                self.capture_indicator.mode =
                                    crate::capture_indicator::CaptureMode::parse(val);
                            }
                            "FOCUS_FOLLOWS_MOUSE" => {
                                let v = val.trim();
                                let (ffm, strict) = if v.eq_ignore_ascii_case("strict") {
                                    (true, true)
                                } else if v.eq_ignore_ascii_case("click")
                                    || parse_bool(v) == Some(false)
                                {
                                    (false, false)
                                } else {
                                    (true, false)
                                };
                                self.core.set_focus_follows_mouse(ffm);
                                self.core.set_focus_follows_mouse_strict(strict);
                            }
                            "FOCUS_CYCLE_NAVIGATE" => {
                                self.core
                                    .set_focus_cycle_navigate(parse_bool(val).unwrap_or(true));
                            }
                            "FOCUS_ON_OPEN" => {
                                self.core.set_focus_on_open(parse_bool(val).unwrap_or(true));
                                self.focus_open_user_only = val.eq_ignore_ascii_case("user");
                                self.focus_open_priority = val.eq_ignore_ascii_case("priority");
                            }
                            "TELEPORT_ON_OPEN" => {
                                self.core
                                    .set_teleport_on_open(parse_bool(val).unwrap_or(true));
                                self.teleport_open_user_only = val.eq_ignore_ascii_case("user");
                            }
                            "SUPER_ENTER_ACTION" => {
                                if val.eq_ignore_ascii_case("fit") {
                                    self.core.set_enter_mode(infynitae_core::EnterMode::Fit);
                                } else {
                                    self.core
                                        .set_enter_mode(infynitae_core::EnterMode::Maximize);
                                }
                            }
                            "OSK" => {
                                osk_mode = osk::OskMode::parse(val);
                            }
                            "NIGHT_LIGHT_TEMP" => {
                                if let Ok(k) = val.parse::<u32>() {
                                    night_light_temp = k.clamp(1000, 10000);
                                }
                            }
                            "FULLSCREEN_PAN" => {
                                let enabled = !val.trim().eq_ignore_ascii_case("exclusive")
                                    && parse_bool(val).unwrap_or(true);
                                self.core.set_fullscreen_pan(enabled);
                            }
                            "TOUCH_EDGE_SWIPE" => {
                                touch_edge_swipe = parse_bool(val).unwrap_or(true);
                            }
                            "CLUSTER_SORT" => {
                                cluster_sort = infynitae_core::ClusterSort::parse(val);
                            }
                            "KEEP_ON_TOP" => {
                                self.core
                                    .set_keep_on_top(&val.split(',').collect::<Vec<_>>());
                            }
                            "PLACEMENT_POLICY" => match val.to_lowercase().as_str() {
                                "center" | "centred" | "centered" => {
                                    self.core.set_placement_policy(
                                        infynitae_core::PlacementPolicy::CentredInView,
                                    );
                                }
                                "origin" => {
                                    self.core.set_placement_policy(
                                        infynitae_core::PlacementPolicy::OriginAtCameraCentre,
                                    );
                                }
                                _ => {
                                    self.core.set_placement_policy(
                                        infynitae_core::PlacementPolicy::ClusterTiling,
                                    );
                                }
                            },
                            "CANVAS_COLOR" => {
                                if let Some(c) = crate::parse_color_hex(val) {
                                    self.set_clear_color(c);
                                }
                            }
                            "WINDOW_CORNERS" => {
                                if let Ok(r) = val.parse::<f32>() {
                                    window_corners = r.clamp(0.0, 24.0);
                                }
                            }
                            "BORDER_WIDTH" => {
                                if let Ok(w) = val.parse::<i32>() {
                                    self.border_width = w.max(0);
                                }
                            }
                            "LATENCY" => {
                                // empty is unset: the default (finding 3)
                                latency_mode = if val.is_empty() {
                                    crate::frame_schedule::LatencyMode::Direct
                                } else {
                                    crate::frame_schedule::LatencyMode::parse(val)
                                };
                            }
                            "LATENCY_STATS" => {
                                self.latency_stats = parse_bool(val).unwrap_or(false);
                            }
                            "SQUARE_CORNERS" => {
                                self.square_corners = parse_bool(val).unwrap_or(true);
                            }
                            "CLIP_TO_GEOMETRY" => {
                                self.clip_to_geometry = parse_bool(val).unwrap_or(true);
                            }
                            "BORDER_IGNORE_CSD" => {
                                self.border_ignore_csd = parse_bool(val).unwrap_or(true);
                            }
                            "ACCENT" => {
                                if let Some(c) = crate::parse_color_hex(val) {
                                    self.border_active = c;
                                }
                            }
                            "BORDER_INACTIVE" => {
                                if let Some(c) = crate::parse_color_hex(val) {
                                    self.border_inactive = c;
                                }
                            }
                            "MOUSE_ACCEL_PROFILE" => {
                                self.input_config.mouse_accel_profile = Some(val.to_string());
                            }
                            "MOUSE_ACCEL_SPEED" => {
                                if let Ok(s) = val.parse::<f64>() {
                                    self.input_config.mouse_accel_speed = Some(s.clamp(-1.0, 1.0));
                                }
                            }
                            "TOUCHPAD_TAP" => {
                                // empty is unset: the device's own default (finding 3)
                                self.input_config.touchpad_tap =
                                    (!val.is_empty()).then(|| parse_bool(val).unwrap_or(false));
                            }
                            "TOUCHPAD_NATURAL_SCROLL" => {
                                self.input_config.touchpad_natural_scroll =
                                    Some(parse_bool(val).unwrap_or(false));
                            }
                            "TOUCHPAD_GESTURES" => {
                                touchpad_gestures = parse_bool(val).unwrap_or(true);
                            }
                            "XWAYLAND_KEYS" => x11_keys_mode = x11_keys::Mode::parse(val),
                            "ZOOM_SHARPEN" => {
                                zoom_sharpen_after = !val.eq_ignore_ascii_case("live")
                            }
                            "DIRECT_SCANOUT" => {
                                direct_scanout = parse_bool(val).unwrap_or(true);
                            }
                            "FOCUS_ON_ACTIVATE" => {
                                use infynitae_core::input::focus::ActivationPolicy;
                                let v = val.trim();
                                self.activate_user_only = v.eq_ignore_ascii_case("user");
                                let policy = if v.eq_ignore_ascii_case("never")
                                    || parse_bool(v) == Some(false)
                                {
                                    ActivationPolicy::AttentionOnly
                                } else {
                                    ActivationPolicy::Strict
                                };
                                self.core.set_activation_policy(policy);
                            }
                            "SUPER_FREES_CURSOR" => {
                                free_cursor_on_super = parse_bool(val).unwrap_or(true);
                            }
                            "HARDWARE_CURSOR" => {
                                hardware_cursor = parse_bool(val).unwrap_or(true);
                            }
                            "OVERLAY_PLANES" => {
                                overlay_planes = parse_bool(val).unwrap_or(false);
                            }
                            "WALLPAPER" => {
                                let trimmed = val.trim();
                                if !trimmed.is_empty() {
                                    new_wallpaper = Some(trimmed.to_string());
                                }
                            }
                            "WALLPAPER_MODE" => {
                                let trimmed = val.trim();
                                if !trimmed.is_empty() {
                                    new_wallpaper_mode = Some(trimmed.to_string());
                                }
                            }
                            "WALLPAPER_PARALLAX" => {
                                let trimmed = val.trim();
                                if !trimmed.is_empty() {
                                    new_wallpaper_parallax = Some(trimmed.to_string());
                                }
                            }
                            "KEYBOARD_REPEAT_DELAY" => {
                                if let Ok(d) = val.parse::<i32>() {
                                    self.keyboard_repeat_delay = d;
                                    if let Some(kb) = self.seat.get_keyboard() {
                                        kb.change_repeat_info(self.keyboard_repeat_rate, d);
                                    }
                                }
                            }
                            "KEYBOARD_REPEAT_RATE" => {
                                if let Ok(r) = val.parse::<i32>() {
                                    self.keyboard_repeat_rate = r;
                                    if let Some(kb) = self.seat.get_keyboard() {
                                        kb.change_repeat_info(r, self.keyboard_repeat_delay);
                                    }
                                }
                            }
                            "PRIVACY_APPS" => {
                                self.privacy_apps = parse_list(val);
                            }
                            "PRIVACY_TITLES" => {
                                self.privacy_titles = parse_titles(val);
                            }
                            "WINE_TRANSPARENCY" => {
                                wine_transparency = parse_bool(val).unwrap_or(true);
                            }
                            "CLIPBOARD_PERSIST" => {
                                clipboard_persist = parse_bool(val).unwrap_or(true);
                            }
                            "CLIPBOARD_HISTORY" => {
                                clipboard_history = parse_bool(val).unwrap_or(true);
                            }
                            "FORCE_TRANSPARENT_APPS" => {
                                self.force_transparent_apps = parse_titles(val);
                            }
                            _ => {}
                        }
                    }
                }
                self.note_display_settings(display_settings::DisplaySettings::parse(&content));
                let xkb_names = configured_xkb_names(&content);
                if xkb_names != self.xkb_names {
                    self.set_keymap_names(&xkb_names.0, &xkb_names.1);
                    self.xkb_names = xkb_names;
                }
                if let Some(line) = default_settings_key(settings_panel_line) {
                    exec_lines.push(line);
                }
                let (bindings, commands, problems) = user_key_bindings(&bind_lines, &exec_lines);
                for p in problems {
                    log_line!("[infynitae] Config key binding ignored: {p}");
                }
                self.core.set_key_bindings(bindings);
                self.core.set_free_cursor_on_super(free_cursor_on_super);
                self.core.set_zoom_feel(zoom_feel);
                self.core.set_touchpad_gestures(touchpad_gestures);
                self.exec_commands = commands;
                self.set_max_app_scale(max_app_scale);
                self.x11_keys.mode = x11_keys_mode;
                self.set_zoom_sharpen(zoom_sharpen_after);
                self.background.game_mode = game_mode;
                self.set_tearing_enabled(tearing);
                self.set_tearing_always(tearing_always);
                self.background.enabled = background_priority;
                self.gpu_relief = gpu_relief;
                self.fitted.enabled = fit_is_fullscreen;
                self.latency_mode = latency_mode;
                self.scaling_filter = scaling_filter;
                self.osk.mode = osk_mode;
                self.direct_scanout = Some(direct_scanout);
                self.hardware_cursor = hardware_cursor;
                self.core.set_touch_edge_swipe(touch_edge_swipe);
                self.core.set_cluster_sort(cluster_sort);
                self.overlay_planes = overlay_planes;
                self.wine_transparency = wine_transparency;
                self.clipboard
                    .configure(clipboard_persist, clipboard_history);
                self.frame_guard_percent = frame_guard;
                if night_light_temp != self.night_light_temp {
                    self.night_light_temp = night_light_temp;
                    if self.night_light {
                        self.set_night_light(true);
                    }
                }
                self.window_corners = window_corners;
                if !background_priority {
                    self.background_restore_all();
                }
                let first_load = !std::mem::replace(&mut self.wallpaper_loaded, true);
                if new_wallpaper != self.wallpaper
                    || new_wallpaper_mode != self.wallpaper_mode
                    || new_wallpaper_parallax != self.wallpaper_parallax
                {
                    self.wallpaper = new_wallpaper;
                    self.wallpaper_mode = new_wallpaper_mode;
                    self.wallpaper_parallax = new_wallpaper_parallax;
                    // infynitae-reload finds this session's socket (the compositor itself has no
                    // WAYLAND_DISPLAY on the console) and expands the path; at the first load the
                    // session script starts the wallpaper
                    if !first_load {
                        let home = std::env::var("HOME").unwrap_or_default();
                        let reload = if self.live_dir != default_live_dir() {
                            self.live_dir.join("infynitae-reload")
                        } else {
                            let bin = std::path::PathBuf::from(format!(
                                "{home}/.local/bin/infynitae-reload"
                            ));
                            if bin.exists() {
                                bin
                            } else {
                                self.live_dir.join("infynitae-reload")
                            }
                        };
                        let mut cmd = std::process::Command::new(reload);
                        cmd.arg("wallpaper").stdout(std::process::Stdio::null());
                        let _ = self.spawn_command("infynitae-reload wallpaper", &mut cmd, false);
                    }
                }
            }
        }
        let theme_name = new_cursor_theme
            .or_else(|| std::env::var("CURSOR_THEME").ok())
            .or_else(|| std::env::var("XCURSOR_THEME").ok())
            .unwrap_or_else(|| "default".to_string());
        let cursor_size = new_cursor_size
            .or_else(|| {
                std::env::var("CURSOR_SIZE")
                    .ok()
                    .and_then(|s| s.parse().ok())
            })
            .or_else(|| {
                std::env::var("XCURSOR_SIZE")
                    .ok()
                    .and_then(|s| s.parse().ok())
            })
            .unwrap_or(24);
        let changed = match self.cursor_theme.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(mgr) => mgr.theme_name() != theme_name || mgr.size() != cursor_size,
                None => true,
            },
            Err(_) => true,
        };
        if changed {
            let home_path = self
                .config_home
                .as_ref()
                .map(|p| p.to_path_buf())
                .or_else(|| std::env::var("HOME").ok().map(std::path::PathBuf::from));
            let xcursor_path = self
                .xcursor_path
                .clone()
                .or_else(|| std::env::var("XCURSOR_PATH").ok());
            let paths =
                cursor::theme_search_paths_with(home_path.as_deref(), xcursor_path.as_deref());
            self.set_cursor_theme_with_search_paths(&theme_name, cursor_size, paths);
        }
    }

    /// Builds the seat's keymap from `layout` and `options` (one that makes none falls back as at
    /// start, `usable_keymap_names`). Every app's keyboard gets the new keymap; the apps and
    /// actions started from now on get its names (`apply_keymap_env`), the virtual keyboards
    /// that upload it count as the seat's, and the panels show its layout.
    fn set_keymap_names(&mut self, layout: &str, options: &str) {
        let (layout, options) = virtual_input::usable_keymap_names(layout, options);
        let options = (!options.is_empty()).then_some(options);
        let config = smithay::input::keyboard::XkbConfig {
            layout: &layout,
            options: options.clone(),
            ..Default::default()
        };
        if let Err(e) = self.keyboard_handle().set_xkb_config(self, config) {
            log_line!("[infynitae] Keyboard layout {layout:?}: {e:?}; the keymap stays as it was");
            return;
        }
        let options_text = options.clone().unwrap_or_default();
        virtual_input::set_seat_keymap_names(&layout, &options_text);
        self.virtual_input.seat_keymap = virtual_input::keymap_text(&layout, options);
        self.keyboard_layout_written = None;
        self.note_keyboard_layout();
        log_line!("[infynitae] Keyboard layout {layout:?}, options {options_text:?}");
    }

    /// Current input device configuration.
    pub fn input_config(&self) -> &InputDeviceConfig {
        &self.input_config
    }

    pub fn registry(&self) -> &SurfaceRegistry {
        &self.registry
    }

    /// The protocol handle of an element (render oracles and later increments).
    /// `elements` is pushed in monotonic `ElementId` order and `retain`ed on destroy, so it stays
    /// strictly ascending by `ElementId`.
    pub fn window(&self, id: ElementId) -> Option<&Window> {
        self.elements
            .binary_search_by_key(&id, |e| e.id)
            .ok()
            .map(|i| &self.elements[i].window)
    }

    /// The root `wl_surface` of a window, whether native Wayland (XDG) or XWayland (X11).
    pub fn window_surface(
        &self,
        id: ElementId,
    ) -> Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
        use smithay::wayland::seat::WaylandFocus;
        self.window(id)
            .and_then(|w| w.wl_surface().map(|s| s.into_owned()))
    }

    /// Elements in creation order.
    pub fn elements(&self) -> impl Iterator<Item = ElementId> + '_ {
        self.elements.iter().map(|e| e.id)
    }

    /// Whether an element is marked private (omitted/transparent during screencopy, screenshare, RustDesk).
    pub fn is_element_private(&self, element: infynitae_core::stage::ElementId) -> bool {
        if !self.private_elements.is_empty() && self.private_elements.contains(&element) {
            return true;
        }
        if self.privacy_apps.is_empty() && self.privacy_titles.is_empty() {
            return false;
        }
        if let Some(meta) = self.core.stage().meta(element) {
            if let Some(app_id) = &meta.app_id
                && any_contains_lowercased(app_id, &self.privacy_apps)
            {
                return true;
            }
            if let Some(title) = &meta.title
                && any_contains_lowercased(title, &self.privacy_titles)
            {
                return true;
            }
        }
        false
    }

    /// Toggles the privacy capture exemption on the currently focused window, and remembers it for the
    /// window's app (`PRIVACY_APPS`): its windows are private from the moment they open, after restarts too
    /// (owner 2026-11-11: "make the settings for some windows to always save for example privacy").
    pub fn toggle_privacy_focused(&mut self) {
        let Some(focused) = self.core.focus().target() else {
            return;
        };
        let app = self.app_key(focused);
        if self.is_element_private(focused) {
            self.private_elements.remove(&focused);
            // the app's entry goes now too, so the window is not private through it until the config is read
            if let Some(app) = &app {
                self.privacy_apps.retain(|p| !app.contains(p.as_str()));
            }
            log_line!("[infynitae] Privacy capture exemption disabled for window {focused:?}");
            self.spawn_action("notify-privacy-off");
            self.remember_for_app(focused, "PRIVACY_APPS", false);
        } else {
            self.private_elements.insert(focused);
            if let Some(app) = &app {
                self.privacy_apps.push(app.clone());
            }
            log_line!("[infynitae] Privacy capture exemption enabled for window {focused:?}");
            self.spawn_action("notify-privacy-on");
            self.remember_for_app(focused, "PRIVACY_APPS", true);
        }
    }

    /// A window's app as the per-app settings name it: its app id in lowercase (None without one).
    fn app_key(&self, element: ElementId) -> Option<String> {
        self.core
            .stage()
            .meta(element)
            .and_then(|m| m.app_id.as_deref())
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_lowercase)
    }

    /// Writes a per-window toggle into the config line `key` for the window's app (`launch.sh
    /// remember-window`): added when `on`, taken out when not. A window without an app id is not remembered.
    pub(crate) fn remember_for_app(&mut self, element: ElementId, key: &str, on: bool) {
        if let Some(app) = self.app_key(element) {
            self.spawn_action_args(
                "remember-window",
                &[key, &app, if on { "on" } else { "off" }],
            );
        }
    }

    /// Toggles stay-awake idle sleep inhibition (blocks DPMS monitor sleep and auto-lock).
    pub fn toggle_idle_inhibit(&mut self) {
        self.manual_idle_inhibit = !self.manual_idle_inhibit;
        if self.manual_idle_inhibit {
            log_line!("[infynitae] Idle sleep and auto-lock inhibited");
            self.spawn_action("notify-idle-inhibit-on");
        } else {
            log_line!("[infynitae] Idle sleep and auto-lock restored");
            self.spawn_action("notify-idle-inhibit-off");
        }
    }

    /// Whether idle sleep & screen auto-locking should be inhibited: stay-awake mode
    /// (Super+Shift+I), or an app showing a video or a game (`idle_inhibit`).
    pub fn is_idle_inhibited(&self) -> bool {
        self.manual_idle_inhibit || self.app_inhibits_idle()
    }

    /// Sets the current virtual time for test harnesses driving the adapter in virtual time.
    pub fn set_current_time(&mut self, now: std::time::Duration) {
        self.current_time = Some(now);
    }

    /// Earliest deadline among active, pending idle notifications (INV-IDLE-1).
    pub fn idle_notify_deadline(&self) -> Option<std::time::Duration> {
        let inhibited = self.is_idle_inhibited();
        self.idle_notify
            .notifications
            .iter()
            .filter(|n| n.resource.is_alive())
            .filter(|n| !n.is_idled && (n.ignore_inhibitor || !inhibited))
            .map(|n| self.idle_notify.last_activity + n.timeout)
            .min()
    }

    /// Evaluates idle notifications against `now`: sends `idled` once when timeout has passed,
    /// sends `resumed` if an idled notification became inhibited. Returns the next pending deadline.
    pub fn idle_notify_check(&mut self, now: std::time::Duration) -> Option<std::time::Duration> {
        self.idle_notify
            .notifications
            .retain(|n| n.resource.is_alive());
        let inhibited = self.is_idle_inhibited();
        for n in &mut self.idle_notify.notifications {
            if !n.ignore_inhibitor && inhibited {
                if n.is_idled {
                    n.resource.resumed();
                    n.is_idled = false;
                }
            } else {
                let deadline = self.idle_notify.last_activity + n.timeout;
                if now >= deadline && !n.is_idled {
                    n.resource.idled();
                    n.is_idled = true;
                }
            }
        }
        self.idle_notify_deadline()
    }

    /// Asks `element` to close and pings its client with the request (`not_responding`).
    /// For X11 windows behind xwayland-satellite, tracks the window without ping so apps that
    /// ignore `WM_DELETE_WINDOW` still offer End / Wait after `not_responding::WAIT`.
    pub(crate) fn request_close(&mut self, element: ElementId) {
        use smithay::reexports::wayland_server::Resource;
        let Some(toplevel) = self.window(element).and_then(|w| w.toplevel()).cloned() else {
            return;
        };
        toplevel.send_close();
        let client = toplevel.client();
        let is_x11 = toplevel
            .wl_surface()
            .client()
            .and_then(|c| c.get_credentials(&self.dh).ok())
            .is_some_and(|c| crate::ownership::is_xwayland_satellite(c.pid));
        let now = self.current_time.unwrap_or_else(presentation_clock_now);
        if is_x11 {
            self.not_responding.start_without_ping(element, now);
            return;
        }
        // a ping still out from an earlier request is as good as a new one
        match client.send_ping(smithay::utils::SERIAL_COUNTER.next_serial()) {
            Ok(()) | Err(smithay::wayland::shell::PingError::PingAlreadyPending(_)) => {
                self.not_responding.start(element, client, now);
            }
            Err(smithay::wayland::shell::PingError::DeadSurface) => {}
        }
    }

    /// Asks about each window asked to close that is still there unanswered after its wait
    /// (`launch.sh not-responding <instance> <element> <name>`), and pings the windows that have
    /// not drawn yet (`unmapped_ping`). Returns when the next of either wait ends, on the clock
    /// of `now`; the backend wakes then.
    pub fn not_responding_check(
        &mut self,
        now: std::time::Duration,
    ) -> Option<std::time::Duration> {
        let elements = &self.elements;
        let due = self
            .not_responding
            .due(now, |e| elements.iter().any(|h| h.id == e));
        for element in due {
            let meta = self.core.stage().meta(element);
            let name = meta
                .and_then(|m| m.title.clone().filter(|t| !t.is_empty()))
                .or_else(|| meta.and_then(|m| m.app_id.clone()))
                .unwrap_or_default();
            let instance = self.core.stage().instance().get().to_string();
            let id = element.get().to_string();
            log_line!("[infynitae] Window {id} ({name}) asked to close is not responding");
            self.spawn_action_args("not-responding", &[&instance, &id, &name]);
        }
        let stage = self.core.stage();
        let undrawn = self.unmapped.due(now, |e| {
            stage
                .state(e)
                .is_some_and(|s| s != infynitae_core::stage::Lifecycle::Mapped)
        });
        for element in undrawn {
            if let Some(toplevel) = self.window(element).and_then(|w| w.toplevel()) {
                // an error is a ping the client has not read yet, or a client that went
                let _ = toplevel
                    .client()
                    .send_ping(smithay::utils::SERIAL_COUNTER.next_serial());
            }
        }
        [self.not_responding.deadline(), self.unmapped.deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Physical input occurred: resets the timer to `now` and sends `resumed` to all idled notifications.
    pub fn notify_activity(&mut self, now: std::time::Duration) {
        self.idle_notify.last_activity = now;
        self.idle_notify
            .notifications
            .retain(|n| n.resource.is_alive());
        for n in &mut self.idle_notify.notifications {
            if n.is_idled {
                n.resource.resumed();
                n.is_idled = false;
            }
        }
    }

    /// Whether an element should force transparent blending (Wine/Proton/umu layered windows,
    /// colorkeys, and `FORCE_TRANSPARENT_APPS`). Fullscreen windows stay opaque so direct scanout
    /// is never disabled for fullscreen games.
    pub fn is_element_transparent(&self, element: infynitae_core::stage::ElementId) -> bool {
        if !self.wine_transparency || self.core.fullscreen_of(element).is_some() {
            return false;
        }
        if let Some(meta) = self.core.stage().meta(element) {
            if let Some(app_id) = &meta.app_id
                && (contains_lowercased(app_id, "wine")
                    || contains_lowercased(app_id, "proton")
                    || contains_lowercased(app_id, "steam_app_")
                    || contains_lowercased(app_id, "umu-")
                    || ends_with_ascii_lowercased(app_id.as_bytes(), b".exe")
                    || any_contains_lowercased(app_id, &self.force_transparent_apps))
            {
                return true;
            }
            if !self.force_transparent_apps.is_empty()
                && let Some(title) = &meta.title
                && any_contains_lowercased(title, &self.force_transparent_apps)
            {
                return true;
            }
        }
        false
    }

    /// Returns the current modifier state from Smithay's XKB seat state (OBJ-27).
    pub fn seat_modifiers(&self) -> infynitae_core::input::bindings::Modifiers {
        self.seat
            .get_keyboard()
            .map(|kb| convert::modifiers_from_smithay(&kb.modifier_state()))
            .unwrap_or_default()
    }

    /// Returns whether the seat's keyboard currently has an active grab.
    pub fn keyboard_is_grabbed(&self) -> bool {
        self.keyboard_handle().is_grabbed()
    }

    /// Returns the currently focused surface of the seat's keyboard, if any.
    pub fn keyboard_current_focus(
        &self,
    ) -> Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
        self.keyboard_handle().current_focus()
    }

    /// Returns Smithay's raw XKB modifier state for testing and observation.
    pub fn keyboard_modifier_state(&self) -> smithay::input::keyboard::ModifiersState {
        self.keyboard_handle().modifier_state()
    }

    /// Updates Smithay's XKB state for the physical key event carried by `token` and returns the
    /// resulting modifiers and whether the modifier state changed, without forwarding the key to
    /// any client. The token is consumed; a token minted by another Core mutates nothing (R2-02).
    /// Only a logical transition reaches XKB (R2-04, single implementation for every backend,
    /// C3): a press of a key Core already holds, or a release of a key Core does not hold, is a
    /// duplicate/orphan that Core will absorb, so the seat must not see it either.
    pub fn sync_seat_key(
        &mut self,
        token: infynitae_core::InputAuthToken,
    ) -> (infynitae_core::input::bindings::Modifiers, bool) {
        if token.core_id() != self.core.id() {
            return (self.seat_modifiers(), false);
        }
        let (key, pressed) = (token.key(), token.pressed());
        let is_down = self.core.is_key_down(key);
        if pressed == is_down {
            return (self.seat_modifiers(), false);
        }
        use smithay::backend::input::KeyState;
        use smithay::input::keyboard::Keycode;

        let kb = self.keyboard_handle();
        let code = Keycode::new(key + 8);
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let (_, mods_changed) =
            kb.input_intercept(self, code, state, |_state, _mods, _sym| None::<()>);
        let modifiers = convert::modifiers_from_smithay(&kb.modifier_state());
        (modifiers, mods_changed)
    }

    /// Returns the seat keyboard's active LED indicator state (Caps Lock, Num Lock, Scroll Lock).
    pub fn keyboard_led_state(&self) -> smithay::input::keyboard::LedState {
        self.keyboard_handle().led_state()
    }

    /// Returns the number of interaction serials currently held in the provenance ring buffer.
    pub fn serial_outputs_len(&self) -> usize {
        self.serial_outputs.len()
    }

    /// Records the causal output on which a user interaction serial occurred (D-B6 Rule 1 provenance).
    pub(crate) fn record_serial_output(
        &mut self,
        serial: smithay::utils::Serial,
        output: infynitae_core::output::OutputId,
    ) {
        if self.serial_outputs.len() >= 64 {
            self.serial_outputs.pop_front();
        }
        self.serial_outputs.push_back((serial, output));
    }

    /// Retrieves the causal output mapped to a serial, if known.
    pub(crate) fn serial_output(
        &self,
        serial: smithay::utils::Serial,
    ) -> Option<infynitae_core::output::OutputId> {
        self.serial_outputs
            .iter()
            .rev()
            .find(|(s, _)| *s == serial)
            .map(|(_, o)| *o)
    }

    /// Registers the backend gamma handler for querying and setting output gamma ramps.
    pub fn set_gamma_handler(
        &mut self,
        handler: std::sync::Arc<std::sync::Mutex<dyn gamma::GammaHandler>>,
    ) {
        self.gamma.set_handler(handler);
    }

    /// Registers the backend output power handler for blanking / waking displays.
    pub fn set_output_power_handler(
        &mut self,
        handler: std::sync::Arc<std::sync::Mutex<dyn output_power::OutputPowerHandler>>,
    ) {
        self.output_power.set_handler(handler);
    }

    /// Returns the current power mode of an output (defaults to `Mode::On`).
    pub fn output_power_mode(
        &self,
        output: infynitae_core::output::OutputId,
    ) -> output_power::OutputPowerMode {
        self.output_power.mode(output)
    }

    /// Sets the power mode for a specific output and notifies listeners and backend.
    pub fn set_output_power_mode(
        &mut self,
        output: infynitae_core::output::OutputId,
        mode: output_power::OutputPowerMode,
    ) {
        self.output_power.set_mode(output, mode);
    }

    /// Sets the power mode for all known outputs (e.g. idle sleep / wake on input).
    pub fn set_all_outputs_power_mode(&mut self, mode: output_power::OutputPowerMode) {
        let ids: Vec<infynitae_core::output::OutputId> =
            self.outputs.iter().map(|h| h.id).collect();
        for id in ids {
            self.output_power.set_mode(id, mode);
        }
    }
}

/// The Infynitae checkout the desktop scripts run from: the one the installer recorded in
/// `~/.config/infynitae/checkout` (its first line), else `~/infynitae` (an install from before
/// the record, and the owner's). The shell scripts, the edge and the portal resolve it the same
/// way.
pub fn checkout_dir(home: &std::path::Path) -> std::path::PathBuf {
    std::fs::read_to_string(home.join(".config/infynitae/checkout"))
        .ok()
        .and_then(|s| {
            s.lines()
                .next()
                .filter(|l| !l.is_empty())
                .map(std::path::PathBuf::from)
        })
        .unwrap_or_else(|| home.join("infynitae"))
}

/// `live` in the checkout of `$HOME`.
fn default_live_dir() -> std::path::PathBuf {
    match std::env::var_os("HOME") {
        Some(h) => checkout_dir(std::path::Path::new(&h)).join("live"),
        None => std::path::PathBuf::from("/infynitae/live"),
    }
}

/// One `KEY=value` line of the config, which the session scripts source as shell: the value is
/// read as one shell word (`"…"` with `\"` escapes, `'…'`, or bare up to a blank), so a `#` or a
/// quote inside it is kept, and a ` # comment` after it is not. `None` for a comment or a line
/// without `=`. Pure.
/// The `ALLOW_*` lists of a config's text (`trust`); a key it lacks keeps its default.
fn trust_policy(home: &std::path::Path, content: &str) -> trust::Policy {
    let lines: Vec<(String, String)> = content.lines().filter_map(config_line).collect();
    let mut lists: Vec<(trust::Capability, String)> = lines
        .iter()
        .filter_map(|(k, v)| trust::Capability::from_key(k.trim()).map(|c| (c, v.clone())))
        .collect();
    // the locker SCREEN_LOCKER names may hold the lock too
    let locker = lines
        .iter()
        .rev()
        .find(|(k, _)| k == "SCREEN_LOCKER")
        .and_then(|(_, v)| v.split_whitespace().next().map(str::to_string))
        .filter(|l| l != "auto");
    if let Some(locker) = locker {
        match lists
            .iter_mut()
            .rev()
            .find(|(c, _)| *c == trust::Capability::Lock)
        {
            Some((_, list)) => list.push_str(&format!(" {locker}")),
            None => lists.push((
                trust::Capability::Lock,
                format!("{} {locker}", trust::Capability::Lock.default_list()),
            )),
        }
    }
    trust::Policy::from_lists(Some(home), lists.iter().map(|(c, v)| (*c, v.as_str())))
}

/// The keyboard layout and options `content` (the config) asks for: `XKB_DEFAULT_LAYOUT` and
/// `XKB_DEFAULT_OPTIONS`, where an empty or missing line keeps the compositor's environment's,
/// which the session set at start (the system's layout without a config line, `live/env.sh`).
fn configured_xkb_names(content: &str) -> (String, String) {
    let mut layout = std::env::var("XKB_DEFAULT_LAYOUT").unwrap_or_default();
    let mut options = std::env::var("XKB_DEFAULT_OPTIONS").unwrap_or_default();
    for (key, val) in content.lines().filter_map(config_line) {
        let val = val.trim();
        match key.trim() {
            "XKB_DEFAULT_LAYOUT" if !val.is_empty() => layout = val.to_string(),
            "XKB_DEFAULT_OPTIONS" if !val.is_empty() => options = val.to_string(),
            _ => {}
        }
    }
    (layout, options)
}

pub fn config_line(line: &str) -> Option<(String, String)> {
    let line = line.trim_start();
    if line.starts_with('#') {
        return None;
    }
    let line = line.strip_prefix("export ").unwrap_or(line);
    let (key, value) = line.split_once('=')?;
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut chars = value.trim_start().chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => break,
            '\'' => out.extend(chars.by_ref().take_while(|c| *c != '\'')),
            '"' => {
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some(e @ ('"' | '\\' | '$' | '`')) => out.push(e),
                            Some(e) => {
                                out.push('\\');
                                out.push(e);
                            }
                            None => out.push('\\'),
                        },
                        c => out.push(c),
                    }
                }
            }
            '\\' => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    Some((key.to_string(), out))
}

/// Reads a yes/no config value (`1`/`true`/`yes`/`on` vs `0`/`false`/`off`/`no`).
pub fn parse_bool(val: &str) -> Option<bool> {
    let v = val.trim();
    if v.eq_ignore_ascii_case("1")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
        || v.eq_ignore_ascii_case("on")
    {
        Some(true)
    } else if v.eq_ignore_ascii_case("0")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

/// A list of window titles (or names that may be titles) from config: comma separated only, since a title can
/// hold spaces ("Private Browsing"); lowercased and trimmed.
pub fn parse_titles(val: &str) -> Vec<String> {
    val.split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// A list of app ids or screen names from config, comma or whitespace separated (neither holds a space),
/// lowercased and trimmed.
pub fn parse_list(val: &str) -> Vec<String> {
    val.split([' ', ',', '\t'])
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// The key of an edge panel's config line (`PANEL_<NAME>="KEY PLACE MODULES"`).
#[derive(Debug, PartialEq, Eq)]
pub enum PanelKey {
    /// A built-in panel (apps, control, windows, clipboard): its action's chord, as a
    /// `BIND_<ACTION>` line ("none" frees it).
    Bind(&'static str, String),
    /// The user's own panel: an `EXEC_` line (its name, "CHORD:command") that opens it.
    Exec(String, String),
}

/// The key a `PANEL_<name>` line gives its panel: the first word with a `+` (a chord), or
/// "none". `None`: the line names no key (the panel keeps its own, or has none). Pure.
pub fn panel_key(name: &str, value: &str) -> Option<PanelKey> {
    let chord = value
        .split(|c: char| c.is_whitespace() || c == ',' || c == ':')
        .find(|w| w.contains('+') || w.eq_ignore_ascii_case("none"))?;
    let lower = name.to_ascii_lowercase();
    if lower.is_empty() || !lower.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let action = match lower.as_str() {
        "apps" => Some("LAUNCHER"),
        "control" => Some("CONTROL"),
        "windows" => Some("WINDOWS"),
        "clipboard" => Some("CLIPBOARD"),
        _ => None,
    };
    match action {
        Some(a) => Some(PanelKey::Bind(a, chord.to_string())),
        None if chord.eq_ignore_ascii_case("none") => None,
        None => Some(PanelKey::Exec(
            format!("PANEL_{}", name.to_ascii_uppercase()),
            format!("{chord}:\"$HOME/.local/bin/infynitae-edge\" panel {lower}"),
        )),
    }
}

/// One `PLACE_<NAME>="x,y,zoom [CHORD]"` line from the config: its optional chord bound to jump
/// to that place via `infynitae msg navigate`.
pub fn place_key(name: &str, value: &str) -> Option<(String, String)> {
    let upper = name.to_ascii_uppercase();
    if upper.is_empty() || !upper.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let mut tokens = value.split_whitespace();
    let coords = tokens.next()?;
    let mut parts = coords.split(',');
    let parse_f = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite());
    let x = parse_f(parts.next()?)?;
    let y = parse_f(parts.next()?)?;
    let zoom = parse_f(parts.next()?).filter(|z| *z > 0.0)?;
    if parts.next().is_some() {
        return None;
    }
    let chord: Vec<&str> = tokens.collect();
    if chord.is_empty() {
        return None;
    }
    let chord = chord.join(" ");
    if chord.eq_ignore_ascii_case("none") {
        return None;
    }
    let norm = |v: f64| if v == 0.0 { 0.0 } else { v };
    Some((
        format!("PLACE_{upper}"),
        format!(
            "{chord}:\"$HOME/.local/bin/infynitae\" msg navigate {} {} {}",
            norm(x),
            norm(y),
            norm(zoom),
        ),
    ))
}

/// The settings are a page of the System window (`live/tasks`), not an edge panel: Super+I opens
/// it on Display unless a PANEL_SETTINGS line exists (then that line decides, as for any panel).
/// Added after the user's lines, so a key they bound wins. Pure.
pub fn default_settings_key(line_given: bool) -> Option<(String, String)> {
    (!line_given).then(|| {
        (
            "PANEL_SETTINGS".to_string(),
            "SUPER+I:\"$HOME/.local/bin/infynitae-tasks\" --page display".to_string(),
        )
    })
}

/// The user's key bindings from config lines: `BIND_<ACTION>="CHORD[,CHORD]"` gives an action
/// its own chords (its built-in chord is freed), `BIND_<ACTION>="none"` frees it without a new
/// one; `EXEC_<NAME>="CHORD:command"` runs a command. Returns the bindings, the commands (by
/// `Exec` index) and a description of each line that was not understood, or that names a chord
/// an earlier line already bound (the earlier line keeps it). Pure.
pub fn user_key_bindings(
    binds: &[(String, String)],
    execs: &[(String, String)],
) -> (
    infynitae_core::input::keys::UserBindings,
    Vec<String>,
    Vec<String>,
) {
    use infynitae_core::input::keys::{ACTION_NAMES, KeyAction, UserBindings, parse_chord};
    let mut out = UserBindings::default();
    let mut commands = Vec::new();
    let mut problems = Vec::new();
    // who bound each chord, for the duplicate report
    let mut bound_by: Vec<(infynitae_core::input::keys::Chord, String)> = Vec::new();
    let mut taken = |chord, line: String, problems: &mut Vec<String>, text: &str| {
        if let Some((_, first)) = bound_by.iter().find(|(c, _)| *c == chord) {
            problems.push(format!("{line}: \"{text}\" is already bound by {first}"));
            return true;
        }
        bound_by.push((chord, line));
        false
    };
    for (name, value) in binds {
        let Some(&(_, action)) = ACTION_NAMES.iter().find(|(n, _)| n == name) else {
            problems.push(format!("BIND_{name}: no such action"));
            continue;
        };
        out.moved.push(action);
        if value.eq_ignore_ascii_case("none") || value.is_empty() {
            continue;
        }
        for chord_text in value.split(',') {
            match parse_chord(chord_text) {
                Some(chord) => {
                    if !taken(
                        chord,
                        format!("BIND_{name}"),
                        &mut problems,
                        chord_text.trim(),
                    ) {
                        out.chords.push((chord, Some(action)));
                    }
                }
                None => problems.push(format!("BIND_{name}: \"{chord_text}\" is not a key chord")),
            }
        }
    }
    for (name, value) in execs {
        let Some((chord_text, command)) = value.split_once(':') else {
            problems.push(format!("{name}: expected \"CHORD:command\""));
            continue;
        };
        let (Some(chord), command) = (parse_chord(chord_text), command.trim()) else {
            problems.push(format!("{name}: \"{chord_text}\" is not a key chord"));
            continue;
        };
        if command.is_empty() {
            problems.push(format!("{name}: no command"));
            continue;
        }
        if commands.len() >= usize::from(u16::MAX) {
            problems.push(format!("{name}: too many EXEC_ commands"));
            continue;
        }
        if taken(chord, name.clone(), &mut problems, chord_text.trim()) {
            continue;
        }
        out.chords
            .push((chord, Some(KeyAction::Exec(commands.len() as u16))));
        commands.push(command.to_string());
    }
    (out, commands, problems)
}

/// The dmabuf formats offered when the backend names none: linear only, which any GPU can
/// import and scan out.
const DMABUF_FORMATS: [smithay::backend::allocator::Format; 2] = [
    smithay::backend::allocator::Format {
        code: smithay::backend::allocator::Fourcc::Argb8888,
        modifier: smithay::backend::allocator::Modifier::Linear,
    },
    smithay::backend::allocator::Format {
        code: smithay::backend::allocator::Fourcc::Xrgb8888,
        modifier: smithay::backend::allocator::Modifier::Linear,
    },
];

/// A DRM device for backends that do not name theirs: the first render node, else the first
/// card node.
/// The formats of a plane that clients may also allocate, in the clients' order.
fn scanout_tranche<F: PartialEq + Copy>(
    render: &[F],
    plane: impl IntoIterator<Item = F>,
) -> Vec<F> {
    let plane: Vec<F> = plane.into_iter().collect();
    render
        .iter()
        .copied()
        .filter(|f| plane.contains(f))
        .collect()
}

fn guess_dmabuf_device() -> Option<libc::dev_t> {
    use std::os::unix::fs::MetadataExt;
    let mut nodes: Vec<std::path::PathBuf> = std::fs::read_dir("/dev/dri")
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    nodes.sort();
    let pick = |prefix: &str| {
        nodes.iter().find_map(|p| {
            let name = p.file_name()?.to_string_lossy().into_owned();
            if name.starts_with(prefix) {
                std::fs::metadata(p).ok().map(|m| m.rdev() as libc::dev_t)
            } else {
                None
            }
        })
    };
    pick("renderD").or_else(|| pick("card"))
}

/// Parses a hex color `#RRGGBB` or `#RRGGBBAA` into a `Color32F`.
pub fn parse_color_hex(hex: &str) -> Option<smithay::backend::renderer::Color32F> {
    let s = hex
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim_start_matches('#');
    if !s.is_ascii() {
        return None;
    }
    if s.len() == 6 {
        let r = u8::from_str_radix(&s[0..2], 16).ok()? as f32 / 255.0;
        let g = u8::from_str_radix(&s[2..4], 16).ok()? as f32 / 255.0;
        let b = u8::from_str_radix(&s[4..6], 16).ok()? as f32 / 255.0;
        Some(smithay::backend::renderer::Color32F::new(r, g, b, 1.0))
    } else if s.len() == 8 {
        let r = u8::from_str_radix(&s[0..2], 16).ok()? as f32 / 255.0;
        let g = u8::from_str_radix(&s[2..4], 16).ok()? as f32 / 255.0;
        let b = u8::from_str_radix(&s[4..6], 16).ok()? as f32 / 255.0;
        let a = u8::from_str_radix(&s[6..8], 16).ok()? as f32 / 255.0;
        Some(smithay::backend::renderer::Color32F::new(r, g, b, a))
    } else {
        None
    }
}

/// INV-ARCH-2: `unsafe` is denied here (lint `unsafe_code`).
#[cfg(feature = "probe_unsafe_block")]
pub fn probe_unsafe_block() {
    unsafe {}
}

#[cfg(test)]
mod key_binding_config_tests {
    use super::user_key_bindings;
    use infynitae_core::input::keys::{KeyAction, parse_chord};

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// BIND_ moves actions (several chords allowed) or frees them with "none"; EXEC_ adds
    /// commands in order; lines that cannot be understood are reported, not applied.
    #[test]
    fn super_i_opens_the_system_window_settings_unless_a_line_names_its_key() {
        use super::default_settings_key;
        assert_eq!(
            default_settings_key(false),
            Some((
                "PANEL_SETTINGS".to_string(),
                "SUPER+I:\"$HOME/.local/bin/infynitae-tasks\" --page display".to_string()
            ))
        );
        assert_eq!(default_settings_key(true), None);
    }

    #[test]
    fn panel_lines_give_keys_to_panels() {
        use super::{PanelKey, panel_key};
        assert_eq!(
            panel_key("APPS", "SUPER+D top center search favorites apps"),
            Some(PanelKey::Bind("LAUNCHER", "SUPER+D".into()))
        );
        assert_eq!(
            panel_key("CONTROL", "none top right clock"),
            Some(PanelKey::Bind("CONTROL", "none".into()))
        );
        assert_eq!(
            panel_key("CONTROL", "bottom left"),
            None,
            "no key: its own stays"
        );
        assert_eq!(
            panel_key("Music", "SUPER+M right center volume tray"),
            Some(PanelKey::Exec(
                "PANEL_MUSIC".into(),
                "SUPER+M:\"$HOME/.local/bin/infynitae-edge\" panel music".into()
            ))
        );
        assert_eq!(panel_key("MINE", "top volume"), None);
        assert_eq!(panel_key("BAD;NAME", "SUPER+X volume"), None);
    }

    #[test]
    fn place_lines_bind_chords_and_report_conflicts() {
        use super::place_key;
        let line = place_key("work", "-200,150,1.25 SUPER+F1").unwrap();
        assert_eq!(
            line,
            (
                "PLACE_WORK".into(),
                "SUPER+F1:\"$HOME/.local/bin/infynitae\" msg navigate -200 150 1.25".into(),
            )
        );
        assert_eq!(place_key("NOTES", "800,-40,1"), None);
        assert_eq!(place_key("NOTES", "800,-40,1 none"), None);
        assert_eq!(place_key("BAD", "nan,0,1 SUPER+F2"), None);
        assert_eq!(place_key("ZERO", "0,0,0 SUPER+F2"), None);
        assert_eq!(place_key("", "0,0,1 SUPER+F2"), None);
        assert_eq!(place_key("BAD;NAME", "0,0,1 SUPER+F2"), None);

        let (b, cmds, problems) = user_key_bindings(&[], &[line]);
        assert_eq!(
            b.chords,
            vec![(parse_chord("SUPER+F1").unwrap(), Some(KeyAction::Exec(0)))]
        );
        assert_eq!(
            cmds,
            vec!["\"$HOME/.local/bin/infynitae\" msg navigate -200 150 1.25".to_string()]
        );
        assert!(problems.is_empty(), "{problems:?}");

        let taken = place_key("OTHER", "10,20,1 SUPER+Q").unwrap();
        let (_, cmds, problems) = user_key_bindings(&kv(&[("CLOSE", "SUPER+Q")]), &[taken]);
        assert!(cmds.is_empty());
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("PLACE_OTHER") && problems[0].contains("BIND_CLOSE"));
    }

    #[test]
    fn config_lines_become_bindings_and_commands() {
        let (b, cmds, problems) = user_key_bindings(
            &kv(&[
                ("TERMINAL", "SUPER+RETURN,SUPER+T"),
                ("LAUNCHER", "none"),
                ("TELEPORT", "SUPER+X"),
                ("LOCK", "SUPER+NOPE"),
            ]),
            &kv(&[
                ("EXEC_BROWSER", "SUPER+B: firefox --new-window"),
                ("EXEC_BAD", "firefox"),
            ]),
        );
        assert_eq!(
            b.chords,
            vec![
                (
                    parse_chord("SUPER+RETURN").unwrap(),
                    Some(KeyAction::SpawnTerminal)
                ),
                (
                    parse_chord("SUPER+T").unwrap(),
                    Some(KeyAction::SpawnTerminal)
                ),
                (parse_chord("SUPER+B").unwrap(), Some(KeyAction::Exec(0))),
            ]
        );
        assert_eq!(
            b.moved,
            vec![
                KeyAction::SpawnTerminal,
                KeyAction::ToggleLauncher,
                KeyAction::SpawnLockScreen
            ]
        );
        assert_eq!(cmds, vec!["firefox --new-window".to_string()]);
        assert_eq!(problems.len(), 3, "{problems:?}");
    }

    /// A chord bound by two lines stays with the first, and the second is reported.
    #[test]
    fn a_chord_bound_twice_is_reported() {
        let (b, cmds, problems) = user_key_bindings(
            &kv(&[("CLOSE", "SUPER+Q")]),
            &kv(&[("EXEC_X", "SUPER+Q:foo"), ("EXEC_Y", "SUPER+Y:bar")]),
        );
        assert_eq!(
            b.chords
                .iter()
                .filter(|(c, _)| *c == parse_chord("SUPER+Q").unwrap())
                .count(),
            1
        );
        assert_eq!(cmds, vec!["bar".to_string()]);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("EXEC_X") && problems[0].contains("BIND_CLOSE"));
    }

    /// Config lines are read as the shell reads them: quotes and `#` inside a value are kept,
    /// a trailing comment is not.
    #[test]
    fn config_values_are_read_as_shell_words() {
        use super::config_line;
        let v = |l: &str| config_line(l).map(|(_, v)| v);
        assert_eq!(
            v(r#"EXEC_NOTE="SUPER+N:sh -c 'notify-send hi'""#).as_deref(),
            Some("SUPER+N:sh -c 'notify-send hi'")
        );
        assert_eq!(
            v(r#"EXEC_WEB="SUPER+B:firefox https://x.org/#top"  # docs"#).as_deref(),
            Some("SUPER+B:firefox https://x.org/#top")
        );
        assert_eq!(v("PAN_MODE=rts # comment").as_deref(), Some("rts"));
        assert_eq!(v("BG='#1e1e2e'").as_deref(), Some("#1e1e2e"));
        assert_eq!(v(r#"X="a \"b\" c""#).as_deref(), Some(r#"a "b" c"#));
        assert_eq!(
            config_line("export KEY=1"),
            Some(("KEY".to_string(), "1".to_string()))
        );
        assert_eq!(config_line("# EXEC_X=\"SUPER+X:foo\""), None);
        assert_eq!(config_line("no equals"), None);
        assert_eq!(config_line("=empty_key"), None);
        assert_eq!(config_line("export   =empty"), None);
    }

    #[test]
    fn config_line_crash_and_seed_corpus() {
        use super::{
            config_line, panel_key, parse_bool, parse_color_hex, parse_list, parse_titles,
            place_key,
        };
        for sample in [
            "",
            "\0",
            "=x",
            "   \t\n",
            "KEY=",
            "KEY=\\",
            "KEY=\"unclosed\\",
            "KEY='unclosed",
            "KEY=\"🦀\\\"\\\\\\$`\\n\" # trailer",
            "export PANEL_X=\"SUPER+F1:sh -c 'true'\"",
            "PLACE_BAD=nan,inf,0 SUPER+1",
            "K=🦀🦀🦀🦀🦀🦀🦀🦀",
        ] {
            if let Some((k, v)) = config_line(sample) {
                let _ = parse_bool(&v);
                let _ = parse_titles(&v);
                let _ = parse_list(&v);
                let _ = parse_color_hex(&v);
                let _ = panel_key(&k, &v);
                let _ = place_key(&k, &v);
            }
        }
    }

    #[test]
    fn parse_color_hex_handles_non_ascii_and_malformed() {
        use super::parse_color_hex;
        assert!(parse_color_hex("aé123").is_none());
        assert!(parse_color_hex("#aé1234").is_none());
        assert!(parse_color_hex("#12345é").is_none());
        assert!(parse_color_hex("").is_none());
        assert!(parse_color_hex("invalid").is_none());

        let c = parse_color_hex("#ff0000").unwrap();
        assert_eq!((c.r(), c.g(), c.b(), c.a()), (1.0, 0.0, 0.0, 1.0));

        let c2 = parse_color_hex("#00ff0080").unwrap();
        assert_eq!((c2.r(), c2.g(), c2.b()), (0.0, 1.0, 0.0));
        assert!((c2.a() - 128.0 / 255.0).abs() < 1e-4);
    }

    #[test]
    fn list_settings_accept_commas_and_spaces_both() {
        use super::parse_list;
        let want = vec!["bitwarden".to_string(), "keepassxc".to_string()];
        assert_eq!(parse_list("bitwarden,keepassxc"), want);
        assert_eq!(parse_list("bitwarden keepassxc"), want);
        assert_eq!(parse_list("bitwarden, keepassxc"), want);
        assert_eq!(
            parse_list("  bitwarden \t keepassxc , 1password "),
            vec![
                "bitwarden".to_string(),
                "keepassxc".to_string(),
                "1password".to_string(),
            ]
        );
        assert!(parse_list("").is_empty());
        assert!(parse_list("  ,  ").is_empty());
        // titles keep their spaces: "Private Browsing" is one title, not two words that would each match
        use super::parse_titles;
        assert_eq!(
            parse_titles("Private Browsing, KeePassXC"),
            vec!["private browsing".to_string(), "keepassxc".to_string()]
        );
    }

    /// The lines every config reader shares (tools/config-cases): the key and value, and whether a
    /// switch is on, as live/config.sh's infy_on and the edge read them.
    #[test]
    fn config_cases_give_the_shells_key_value_and_switch() {
        use super::{config_line, parse_bool};
        let cases = include_str!("../../../tools/config-cases");
        let mut n = 0;
        for row in cases
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let f: Vec<&str> = row.splitn(4, '\t').collect();
            let (key, expected, on, line) = (f[0], f[1], f[2], f[3]);
            let got = config_line(line)
                .filter(|(k, _)| k == key)
                .map(|(_, v)| v)
                .unwrap_or_default();
            assert_eq!(got, expected, "{row:?}");
            match on {
                "on" => assert_eq!(parse_bool(&got), Some(true), "{row:?}"),
                "off" => assert_ne!(parse_bool(&got), Some(true), "{row:?}"),
                _ => {}
            }
            n += 1;
        }
        assert!(n >= 20, "only {n} cases read");
    }

    #[test]
    fn parse_bool_handles_yes_no_spellings_and_unknowns() {
        use super::parse_bool;
        for token in ["1", "true", "TRUE", "True", "yes", "Yes", "on", " ON "] {
            assert_eq!(parse_bool(token), Some(true), "{token:?}");
        }
        for token in ["0", "false", "False", "FALSE", "off", "Off", "no", " NO "] {
            assert_eq!(parse_bool(token), Some(false), "{token:?}");
        }
        for token in [
            "", "   ", "always", "user", "never", "priority", "click", "2",
        ] {
            assert_eq!(parse_bool(token), None, "{token:?}");
        }
    }

    #[test]
    fn default_border_inactive_is_opaque() {
        use smithay::reexports::wayland_server::Display;
        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let state = super::WaylandState::new(&display.handle(), core);
        // config/config's BORDER_INACTIVE="#333b54", exactly as a reload reads it (audit B7)
        assert_eq!(
            Some(state.border_inactive),
            super::parse_color_hex("#333b54")
        );
        assert_eq!(state.border_inactive.a(), 1.0);
        assert_eq!(state.border_inactive.a(), state.border_active.a());
        assert_eq!(state.window_corners, 8.0);
        assert_eq!(state.scaling_filter, super::ZoomFilter::Sharp);
    }

    #[test]
    fn zoom_filter_parse_and_properties() {
        use super::ZoomFilter;
        assert_eq!(ZoomFilter::default(), ZoomFilter::Sharp);
        for (input, want) in [
            ("sharp", ZoomFilter::Sharp),
            ("nearest", ZoomFilter::Sharp),
            (" NEAREST ", ZoomFilter::Sharp),
            ("smooth", ZoomFilter::Smooth),
            ("linear", ZoomFilter::Smooth),
            ("Linear", ZoomFilter::Smooth),
            ("fsr", ZoomFilter::Fsr),
            (" FSR ", ZoomFilter::Fsr),
            ("fsr-sharp", ZoomFilter::FsrSharp),
            ("FSR-SHARP", ZoomFilter::FsrSharp),
            ("fast", ZoomFilter::Fast),
            ("", ZoomFilter::Sharp),
            ("unknown-mode", ZoomFilter::Sharp),
        ] {
            assert_eq!(ZoomFilter::parse(input), want, "{input:?}");
        }
        assert_eq!(ZoomFilter::Sharp.as_str(), "sharp");
        assert_eq!(ZoomFilter::Smooth.as_str(), "smooth");
        assert_eq!(ZoomFilter::Fsr.as_str(), "fsr");
        assert_eq!(ZoomFilter::FsrSharp.as_str(), "fsr-sharp");
        assert_eq!(ZoomFilter::Fast.as_str(), "fast");

        assert!(!ZoomFilter::Sharp.is_fsr());
        assert!(!ZoomFilter::Smooth.is_fsr());
        assert!(ZoomFilter::Fsr.is_fsr());
        assert!(ZoomFilter::FsrSharp.is_fsr());
        assert_eq!(ZoomFilter::Fsr.rcas_sharpness(), 0.5);
        assert_eq!(ZoomFilter::FsrSharp.rcas_sharpness(), 1.0);
        assert!(ZoomFilter::Fsr.averages_zoom_out());
        assert!(!ZoomFilter::Fast.averages_zoom_out());
        assert!(!ZoomFilter::Smooth.uses_nearest_upscale());
        assert!(ZoomFilter::Sharp.uses_nearest_upscale());
        assert!(ZoomFilter::Fsr.uses_nearest_upscale());
    }

    #[test]
    fn reload_config_parses_and_resets_scaling_filter() {
        use smithay::reexports::wayland_server::Display;
        let temp = super::cursor::TestTempDir::new("wl_scaling_filter_reload");
        let cfg_dir = temp.path().join(".config/infynitae");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg = cfg_dir.join("config");

        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let mut state = super::WaylandState::new(&display.handle(), core);
        state.set_config_home(temp.path().to_path_buf());

        std::fs::write(&cfg, "SCALING_FILTER=\"fsr\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.scaling_filter, super::ZoomFilter::Fsr);

        std::fs::write(&cfg, "SCALING_FILTER=\"fsr-sharp\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.scaling_filter, super::ZoomFilter::FsrSharp);

        std::fs::write(&cfg, "SCALING_FILTER=\"linear\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.scaling_filter, super::ZoomFilter::Smooth);

        // Removing SCALING_FILTER falls back to Sharp (today's default behaviour).
        std::fs::write(&cfg, "BORDER_WIDTH=\"1\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.scaling_filter, super::ZoomFilter::Sharp);
    }

    #[test]
    fn reload_config_sets_and_resets_the_osk_mode() {
        use smithay::reexports::wayland_server::Display;
        let temp = super::cursor::TestTempDir::new("wl_osk_reload");
        let cfg_dir = temp.path().join(".config/infynitae");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg = cfg_dir.join("config");

        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let mut state = super::WaylandState::new(&display.handle(), core);
        state.set_config_home(temp.path().to_path_buf());

        std::fs::write(&cfg, "OSK=\"off\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.osk.mode, super::osk::OskMode::Off);

        std::fs::write(&cfg, "OSK=\"always\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.osk.mode, super::osk::OskMode::Clicks);

        // the line removed: the default, a finger's tap
        std::fs::write(&cfg, "BORDER_WIDTH=\"1\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.osk.mode, super::osk::OskMode::Taps);
    }

    #[test]
    fn reload_config_reads_the_accent_and_not_border_active() {
        use smithay::reexports::wayland_server::Display;
        let temp = super::cursor::TestTempDir::new("wl_accent_reload");
        let cfg_dir = temp.path().join(".config/infynitae");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg = cfg_dir.join("config");

        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let mut state = super::WaylandState::new(&display.handle(), core);
        state.set_config_home(temp.path().to_path_buf());

        let accent = super::parse_color_hex("#1188ee").unwrap();

        // BORDER_ACTIVE is ACCENT's old name: an update converts it (live/config-renames), the
        // compositor reads only ACCENT
        std::fs::write(&cfg, "BORDER_ACTIVE=\"#cc70a9\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.border_active, super::DEFAULT_BORDER_ACTIVE);

        std::fs::write(&cfg, "ACCENT=\"#1188ee\"\nBORDER_ACTIVE=\"#cc70a9\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.border_active, accent);

        // the line removed: the default again
        std::fs::write(&cfg, "ACCENT=\"\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.border_active, super::DEFAULT_BORDER_ACTIVE);
    }

    #[test]
    fn reload_config_takes_window_corners_and_not_corners() {
        use smithay::reexports::wayland_server::Display;
        let temp = super::cursor::TestTempDir::new("wl_corners_reload");
        let cfg_dir = temp.path().join(".config/infynitae");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg = cfg_dir.join("config");

        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let mut state = super::WaylandState::new(&display.handle(), core);
        state.set_config_home(temp.path().to_path_buf());

        // CORNERS was merged into WINDOW_CORNERS: an update converts it (live/config-renames)
        std::fs::write(&cfg, "CORNERS=\"4\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.window_corners, 8.0);

        std::fs::write(&cfg, "WINDOW_CORNERS=\"14\"\nCORNERS=\"4\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.window_corners, 14.0);
    }

    #[test]
    fn audit_config_line_preserves_quoted_whitespace() {
        assert_eq!(
            super::config_line("WALLPAPER=\"  leading.png  \"\n"),
            Some(("WALLPAPER".to_string(), "  leading.png  ".to_string()))
        );
    }

    #[test]
    fn audit_config_wayland_state_new_border_width_is_one() {
        use smithay::reexports::wayland_server::Display;
        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let state = super::WaylandState::new(&display.handle(), core);
        assert_eq!(state.border_width, 1);
    }

    #[test]
    fn audit_config_reload_resets_removed_save_keys_to_defaults() {
        use smithay::reexports::wayland_server::Display;
        let temp = super::cursor::TestTempDir::new("wl_audit_save_reset");
        let cfg_dir = temp.path().join(".config/infynitae");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg = cfg_dir.join("config");

        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let mut state = super::WaylandState::new(&display.handle(), core);
        state.set_config_home(temp.path().to_path_buf());

        std::fs::write(
            &cfg,
            "BORDER_WIDTH=\"5\"\n\
             ACCENT=\"#ff2244\"\n\
             BORDER_INACTIVE=\"#445566\"\n\
             SQUARE_CORNERS=\"false\"\n\
             CLIP_TO_GEOMETRY=\"false\"\n\
             BORDER_IGNORE_CSD=\"false\"\n\
             PAN_MODE=\"rts\"\n\
             FOCUS_FOLLOWS_MOUSE=\"off\"\n\
             FULLSCREEN_PAN=\"false\"\n\
             FOCUS_ON_OPEN=\"false\"\n\
             TELEPORT_ON_OPEN=\"false\"\n\
             TOUCHPAD_TAP=\"false\"\n\
             KEYBOARD_REPEAT_DELAY=\"500\"\n\
             PRIVACY_APPS=\"secret\"\n",
        )
        .unwrap();
        state.reload_config();

        std::fs::write(&cfg, "").unwrap();
        state.reload_config();

        assert_eq!(state.border_width, 1);
        assert_eq!(
            state.border_active,
            super::parse_color_hex("#7aa2f7").unwrap()
        );
        assert_eq!(
            state.border_inactive,
            super::parse_color_hex("#333b54").unwrap()
        );
        assert!(state.square_corners);
        assert!(state.clip_to_geometry);
        assert!(state.border_ignore_csd);
        assert_eq!(
            state.core.pan_mode,
            infynitae_core::navigation::PanMode::Free
        );
        assert!(state.core.focus_follows_mouse);
        assert!(state.core.fullscreen_pan);
        assert!(state.core.focus_on_open);
        assert!(state.core.teleport_on_open);
        assert_ne!(state.input_config.touchpad_tap, Some(false));
        assert_eq!(state.keyboard_repeat_delay, 200);
        assert!(state.privacy_apps.is_empty());
    }

    #[test]
    fn audit_config_pan_mode_empty_keeps_free_default() {
        use smithay::reexports::wayland_server::Display;
        let temp = super::cursor::TestTempDir::new("wl_audit_pan_mode");
        let cfg_dir = temp.path().join(".config/infynitae");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("config"), "PAN_MODE=\"\"\n").unwrap();

        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let mut state = super::WaylandState::new(&display.handle(), core);
        state.set_config_home(temp.path().to_path_buf());
        state.reload_config();
        assert_eq!(
            state.core.pan_mode,
            infynitae_core::navigation::PanMode::Free
        );
    }

    #[test]
    fn audit_config_touchpad_tap_empty_keeps_default_true() {
        use smithay::reexports::wayland_server::Display;
        let temp = super::cursor::TestTempDir::new("wl_audit_touchpad_tap");
        let cfg_dir = temp.path().join(".config/infynitae");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("config"), "TOUCHPAD_TAP=\"\"\n").unwrap();

        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let mut state = super::WaylandState::new(&display.handle(), core);
        state.set_config_home(temp.path().to_path_buf());
        state.reload_config();
        assert_ne!(state.input_config.touchpad_tap, Some(false));
    }

    #[test]
    fn audit_config_latency_empty_keeps_direct_default() {
        use smithay::reexports::wayland_server::Display;
        let temp = super::cursor::TestTempDir::new("wl_audit_latency");
        let cfg_dir = temp.path().join(".config/infynitae");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("config"), "LATENCY=\"\"\n").unwrap();

        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let mut state = super::WaylandState::new(&display.handle(), core);
        state.set_config_home(temp.path().to_path_buf());
        state.reload_config();
        assert_eq!(
            state.latency_mode,
            super::frame_schedule::LatencyMode::Direct
        );
    }

    /// CLUSTER_SORT (2026-11-21): its words on reload, and off again without the line.
    #[test]
    fn reload_config_reads_and_resets_cluster_sort() {
        use infynitae_core::ClusterSort;
        use smithay::reexports::wayland_server::Display;
        let temp = super::cursor::TestTempDir::new("wl_cluster_sort");
        let cfg_dir = temp.path().join(".config/infynitae");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg = cfg_dir.join("config");

        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let mut state = super::WaylandState::new(&display.handle(), core);
        state.set_config_home(temp.path().to_path_buf());
        assert_eq!(state.core().cluster_sort(), ClusterSort::default());

        std::fs::write(&cfg, "CLUSTER_SORT=\"tidy app\"\n").unwrap();
        state.reload_config();
        // "tidy" was removed (2026-11-28): an old config's word is read as nothing
        let app = ClusterSort { app: true };
        assert_eq!(state.core().cluster_sort(), app);

        std::fs::write(&cfg, "CLUSTER_SORT=\"off\"\n").unwrap();
        state.reload_config();
        assert_eq!(state.core().cluster_sort(), ClusterSort::default());

        // as the Settings card writes it (live/settings.sh set: single quotes)
        std::fs::write(&cfg, "CLUSTER_SORT='tidy app'\n").unwrap();
        state.reload_config();
        assert_eq!(state.core().cluster_sort(), app);

        std::fs::write(&cfg, "CLUSTER_SORT=\"tidy app\"\n").unwrap();
        state.reload_config();
        std::fs::write(&cfg, "").unwrap();
        state.reload_config();
        assert_eq!(state.core().cluster_sort(), ClusterSort::default());
    }

    #[test]
    fn reload_config_updates_and_resets_touchpad_gestures() {
        use smithay::reexports::wayland_server::Display;
        let temp = super::cursor::TestTempDir::new("wl_touchpad_gestures");
        let cfg_dir = temp.path().join(".config/infynitae");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg = cfg_dir.join("config");

        let (core, _, _, _) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let display: Display<super::WaylandState> = Display::new().unwrap();
        let mut state = super::WaylandState::new(&display.handle(), core);
        state.set_config_home(temp.path().to_path_buf());
        assert!(state.core().touchpad_gestures());

        std::fs::write(&cfg, "TOUCHPAD_GESTURES=\"false\"\n").unwrap();
        state.reload_config();
        assert!(!state.core().touchpad_gestures());

        // Empty value keeps default true.
        std::fs::write(&cfg, "TOUCHPAD_GESTURES=\"\"\n").unwrap();
        state.reload_config();
        assert!(state.core().touchpad_gestures());

        // Removing the key resets back to default true.
        std::fs::write(&cfg, "TOUCHPAD_GESTURES=\"false\"\n").unwrap();
        state.reload_config();
        assert!(!state.core().touchpad_gestures());
        std::fs::write(&cfg, "").unwrap();
        state.reload_config();
        assert!(state.core().touchpad_gestures());
    }
}

#[cfg(test)]
mod scanout_tranche_tests {
    /// Only what the renderer can also read is offered: a plane's format no client could be
    /// composited from would break the window the moment it leaves fullscreen.
    #[test]
    fn a_scanout_tranche_is_what_both_the_plane_and_the_renderer_take() {
        assert_eq!(super::scanout_tranche(&[1, 2, 3, 4], [9, 4, 2]), [2, 4]);
        assert!(super::scanout_tranche(&[1, 2], [3]).is_empty());
    }
}

#[cfg(test)]
mod checkout_dir_tests {
    use super::checkout_dir;
    use std::path::PathBuf;

    /// The installer's record, else `~/infynitae`.
    #[test]
    fn the_checkout_is_the_recorded_one_else_home_infynitae() {
        let temp = super::cursor::TestTempDir::new("checkout_dir");
        let home = temp.path();
        assert_eq!(checkout_dir(home), home.join("infynitae"));
        std::fs::create_dir_all(home.join(".config/infynitae")).unwrap();
        std::fs::write(home.join(".config/infynitae/checkout"), "").unwrap();
        assert_eq!(checkout_dir(home), home.join("infynitae"));
        std::fs::write(
            home.join(".config/infynitae/checkout"),
            "/src/my infynitae\n",
        )
        .unwrap();
        assert_eq!(checkout_dir(home), PathBuf::from("/src/my infynitae"));
    }

    #[test]
    fn lock_unpoisoned_recovers_after_panic() {
        use std::sync::{Arc, Mutex};
        let m = Arc::new(Mutex::new(1u32));
        let m2 = Arc::clone(&m);
        let res = std::thread::spawn(move || {
            let mut g = m2.lock().unwrap();
            *g = 42;
            panic!("simulated panic while holding lock");
        })
        .join();
        assert!(res.is_err());
        assert!(m.is_poisoned());
        let g = super::lock_unpoisoned(&m);
        assert_eq!(*g, 42);
    }
}

/// ASCII substring match comparing `haystack` bytes lowercased against `needle` verbatim
/// (matching `haystack.to_lowercase().contains(needle)`).
fn contains_ascii_lowercased(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    if first.is_ascii_uppercase() {
        return false;
    }
    let Some(limit) = haystack.len().checked_sub(needle.len()) else {
        return false;
    };
    let first_upper = first.to_ascii_uppercase();
    for i in 0..=limit {
        let b = haystack[i];
        if (b == first || b == first_upper)
            && haystack[i + 1..i + needle.len()]
                .iter()
                .zip(rest)
                .all(|(&hb, &nb)| hb.to_ascii_lowercase() == nb)
        {
            return true;
        }
    }
    false
}

/// Whether `bytes` (valid UTF-8) contains U+0130 (`İ` = `[0xC4, 0xB0]`) or U+212A (`K` =
/// `[0xE2, 0x84, 0xAA]`), the only non-ASCII scalars whose Unicode lowercase emits ASCII.
fn has_ascii_lowering_unicode(bytes: &[u8]) -> bool {
    for (i, &b) in bytes.iter().enumerate() {
        if b == 0xC4 && bytes.get(i + 1) == Some(&0xB0) {
            return true;
        }
        if b == 0xE2 && bytes.get(i + 1) == Some(&0x84) && bytes.get(i + 2) == Some(&0xAA) {
            return true;
        }
    }
    false
}

/// ASCII suffix match comparing `haystack` bytes lowercased against `suffix` verbatim.
/// Valid for any UTF-8 `haystack` whenever `suffix` contains neither `'i'` nor `'k'` (the only
/// ASCII letters produced by lowercasing non-ASCII Unicode scalars: U+0130 and U+212A).
fn ends_with_ascii_lowercased(haystack: &[u8], suffix: &[u8]) -> bool {
    haystack.len() >= suffix.len()
        && haystack[haystack.len() - suffix.len()..]
            .iter()
            .zip(suffix)
            .all(|(&hb, &sb)| hb.to_ascii_lowercase() == sb)
}

/// Equivalent to `haystack.to_lowercase().contains(needle)` without allocating on ASCII needles
/// (even when `haystack` contains non-ASCII characters like em-dashes in window titles), falling
/// back to `to_lowercase()` only when a non-ASCII needle or U+0130/U+212A could match.
fn contains_lowercased(haystack: &str, needle: &str) -> bool {
    if needle.is_ascii() {
        if contains_ascii_lowercased(haystack.as_bytes(), needle.as_bytes()) {
            return true;
        }
        if haystack.is_ascii() || !has_ascii_lowering_unicode(haystack.as_bytes()) {
            return false;
        }
    }
    haystack.to_lowercase().contains(needle)
}

fn any_contains_lowercased(haystack: &str, needles: &[String]) -> bool {
    if needles.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let has_special = !haystack.is_ascii() && has_ascii_lowering_unicode(bytes);
    let mut lower: Option<String> = None;
    for needle in needles {
        if needle.is_ascii() {
            if contains_ascii_lowercased(bytes, needle.as_bytes()) {
                return true;
            }
            if !has_special {
                continue;
            }
        }
        let l = lower.get_or_insert_with(|| haystack.to_lowercase());
        if l.contains(needle.as_str()) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod case_match_tests {
    use super::*;
    use infynitae_core::Core;
    use infynitae_core::navigation::PersistedCameras;
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn only_dotted_i_and_kelvin_lowercase_from_non_ascii_to_ascii() {
        let mut special = Vec::new();
        for c in '\u{80}'..=char::MAX {
            if c.to_lowercase().any(|lc| lc.is_ascii()) {
                special.push(c);
            }
        }
        assert_eq!(special, vec!['\u{0130}', '\u{212a}']);
    }

    #[test]
    fn contains_lowercased_matches_to_lowercase_contains_across_ascii_and_unicode() {
        let haystacks = [
            "",
            "org.mozilla.firefox",
            "WineDesktop",
            "Game.EXE",
            "Игра.EXE",
            "Page Title — Mozilla Firefox",
            "Prİvate Vault",
            "KeepassXC — Passwords",
            "Über-Secret",
            "Σigma",
            "αβγ",
        ];
        let needles = [
            "",
            "wine",
            ".exe",
            "firefox",
            "private",
            "keepass",
            "password",
            "über",
            "σigma",
            "UPPER",
            "i\u{307}vate",
        ];
        for h in haystacks {
            let ref_lower = h.to_lowercase();
            for n in needles {
                assert_eq!(
                    contains_lowercased(h, n),
                    ref_lower.contains(n),
                    "haystack={h:?} needle={n:?}"
                );
            }
            assert_eq!(
                ends_with_ascii_lowercased(h.as_bytes(), b".exe"),
                ref_lower.ends_with(".exe"),
                "ends_with .exe haystack={h:?}"
            );
        }
    }

    #[test]
    fn transparent_and_private_match_ascii_unicode_and_wine_rules() {
        let (mut core, _, _, _) = Core::new(PersistedCameras::default());
        let w_wine = core.toplevel_created();
        let _ = core.toplevel_metadata(w_wine, Some("App — Main"), Some("Game.EXE"));
        let w_priv = core.toplevel_created();
        let _ = core.toplevel_metadata(w_priv, Some("Keepass — Vault"), Some("org.example.App"));
        let w_plain = core.toplevel_created();
        let _ = core.toplevel_metadata(
            w_plain,
            Some("Notes — Mozilla Firefox"),
            Some("org.mozilla.firefox"),
        );
        let display: Display<WaylandState> = Display::new().unwrap();
        let mut state = WaylandState::new(&display.handle(), core);
        state.wine_transparency = true;
        state.privacy_apps = vec!["1password".into()];
        state.privacy_titles = vec!["keepass".into()];

        assert!(state.is_element_transparent(w_wine));
        assert!(!state.is_element_transparent(w_priv));
        assert!(!state.is_element_transparent(w_plain));
        assert!(!state.is_element_private(w_wine));
        assert!(state.is_element_private(w_priv));
        assert!(!state.is_element_private(w_plain));
    }
}
