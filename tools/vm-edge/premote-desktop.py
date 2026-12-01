#!/usr/bin/env python3
"""VM verification for Infynitae's RemoteDesktop + ScreenCast portal flow.

Written for VM execution; not yet run in a live VM (verified offline with
py_compile, --self-test, and tools/test-premote-desktop on a private mocked
session bus inside safe-run).

Exercises org.freedesktop.portal.RemoteDesktop and org.freedesktop.portal.ScreenCast
through xdg-desktop-portal in the test VM with REMOTE_DESKTOP="true" and
infynitae-reload portal:
  1. RemoteDesktop.AvailableDeviceTypes includes keyboard + pointer (& 3 == 3).
  2. CreateSession -> SelectDevices -> ScreenCast.SelectSources -> Start ->
     OpenPipeWireRemote + GStreamer frame capture.
  3. Pointer and keyboard input methods (NotifyPointerMotion,
     NotifyPointerMotionAbsolute, NotifyPointerButton, NotifyPointerAxis,
     NotifyPointerAxisDiscrete, NotifyKeyboardKeycode, NotifyKeyboardKeysym)
     against a probe terminal window.
  4. infynitae msg journal records virtual-pointer, virtual-keyboard, and
     capture-start for infynitae-portal.
  5. Lock-screen input blocking (infynitae msg lock blocks remote pointer and
     keyboard events; unlocks in finally via /dev/uinput or --unlock-cmd).
  6. Session.Close in finally and no xdg-desktop-portal-wlr process.

Consent note: live/remote/remote-desktop-ask reads MENU_PICKER from
~/.config/infynitae/config (it has no REMOTE_DESKTOP_ASK setting yet). By
default this script points MENU_PICKER at a temporary auto-approve picker and
sets SCREENSHARE_ASK="false", then restores the original config in finally
(pass --no-auto-approve if the harness already approves prompts).

Usage in the test VM:
  sudo -E python3 tools/vm-edge/premote-desktop.py
  python3 tools/vm-edge/premote-desktop.py --skip-lock
  python3 tools/vm-edge/premote-desktop.py --self-test

VM dependencies: python-gobject (Gio, GLib, Gst), gst-plugin-pipewire,
alacritty or xterm, and infynitae on PATH or in ~/.local/bin.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
import fcntl
import json
import os
from pathlib import Path
import pwd
import random
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
import time
from typing import Any, Callable, Dict, List, Optional, Sequence, Set, Tuple

import gi
from gi.repository import Gio, GLib

DEST = "org.freedesktop.portal.Desktop"
PATH = "/org/freedesktop/portal/desktop"
RD_IFACE = "org.freedesktop.portal.RemoteDesktop"
SC_IFACE = "org.freedesktop.portal.ScreenCast"
SESSION_IFACE = "org.freedesktop.portal.Session"
REQUEST_IFACE = "org.freedesktop.portal.Request"
PROPS_IFACE = "org.freedesktop.DBus.Properties"

DEVICE_KEYBOARD = 1
DEVICE_POINTER = 2
DEVICE_ALL = DEVICE_KEYBOARD | DEVICE_POINTER
SOURCE_MONITOR = 1
CURSOR_HIDDEN = 1
AXIS_VERTICAL = 0
STATE_RELEASED = 0
STATE_PRESSED = 1

# Linux evdev codes from /usr/include/linux/input-event-codes.h
BTN_LEFT = 0x110
KEY_ESC = 1
KEY_BACKSPACE = 14
KEY_TAB = 15
KEY_ENTER = 28
KEY_LEFTSHIFT = 42
KEY_SPACE = 57

EVDEV_KEYS: Dict[str, int] = {
    "1": 2, "2": 3, "3": 4, "4": 5, "5": 6, "6": 7, "7": 8, "8": 9, "9": 10, "0": 11,
    "-": 12, "=": 13,
    "q": 16, "w": 17, "e": 18, "r": 19, "t": 20, "y": 21, "u": 22, "i": 23, "o": 24, "p": 25,
    "a": 30, "s": 31, "d": 32, "f": 33, "g": 34, "h": 35, "j": 36, "k": 37, "l": 38,
    "z": 44, "x": 45, "c": 46, "v": 47, "b": 48, "n": 49, "m": 50,
    ",": 51, ".": 52, "/": 53,
    " ": KEY_SPACE, "\n": KEY_ENTER,
}

# XKB keysyms from /usr/include/xkbcommon/xkbcommon-keysyms.h
KEYSYM_S = 0x0073
KEYSYM_Y = 0x0079
KEYSYM_M_UPPER = 0x004D
KEYSYM_Z_UPPER = 0x005A

KEYCODE_PROBE_TEXT = "rdkc"
KEYSYM_PROBE_SYMS: Tuple[Tuple[int, str], ...] = (
    (KEYSYM_S, "s"),
    (KEYSYM_Y, "y"),
    (KEYSYM_M_UPPER, "M"),
)
KEYSYM_PROBE_TEXT = "".join(ch for _, ch in KEYSYM_PROBE_SYMS)
LOCK_PROBE_TEXT = "leak"

REQUIRED_JOURNAL_EVENTS = ("virtual-pointer", "virtual-keyboard", "capture-start")
PROBE_TITLE = "premote-desktop-probe"

# Linux uinput constants from /usr/include/linux/uinput.h
EV_SYN = 0x00
EV_KEY = 0x01
SYN_REPORT = 0x00
UI_SET_EVBIT = 0x40045564
UI_SET_KEYBIT = 0x40045565
UI_DEV_SETUP = 0x405C5503
UI_DEV_CREATE = 0x5501
UI_DEV_DESTROY = 0x5502
BUS_VIRTUAL = 0x06


class CheckRunner:
    """Tracks PASS/FAIL checks matching tools/vm-edge/pscreencast.py output."""

    def __init__(self, stream: Any = None) -> None:
        self.stream = stream if stream is not None else sys.stdout
        self.results: List[Tuple[str, bool, str]] = []

    def check(self, name: str, ok: bool, detail: str = "") -> bool:
        passed = bool(ok)
        self.results.append((name, passed, detail))
        prefix = "PASS " if passed else "FAIL "
        if detail:
            print(f"{prefix}{name} {detail}", file=self.stream, flush=True)
        else:
            print(f"{prefix}{name}", file=self.stream, flush=True)
        return passed

    def summary(self) -> str:
        passed = sum(1 for _, ok, _ in self.results if ok)
        return f"SUMMARY {passed} of {len(self.results)}"

    def print_summary(self) -> None:
        print(self.summary(), file=self.stream, flush=True)

    def exit_code(self) -> int:
        if not self.results:
            return 1
        return 0 if all(ok for _, ok, _ in self.results) else 1


def sender_token(unique_name: str) -> str:
    return unique_name.lstrip(":").replace(".", "_")


def request_handle_path(unique_name: str, handle_token: str) -> str:
    return f"/org/freedesktop/portal/desktop/request/{sender_token(unique_name)}/{handle_token}"


def parse_start_results(results: Dict[str, Any]) -> Tuple[int, List[Tuple[int, Dict[str, Any]]]]:
    devices = int(results.get("devices", 0))
    raw_streams = results.get("streams", [])
    streams: List[Tuple[int, Dict[str, Any]]] = []
    for entry in raw_streams:
        if isinstance(entry, (tuple, list)) and len(entry) == 2:
            node_id, props = entry
            streams.append((int(node_id), dict(props) if isinstance(props, dict) else {}))
    return devices, streams


def stream_dimensions(stream_props: Dict[str, Any]) -> Optional[Tuple[int, int]]:
    size = stream_props.get("size")
    if isinstance(size, (tuple, list)) and len(size) == 2:
        w, h = int(size[0]), int(size[1])
        if w > 0 and h > 0:
            return (w, h)
    return None


def snapshot_is_locked(snapshot: Dict[str, Any]) -> bool:
    return bool(snapshot.get("locked", False))


def find_snapshot_element(snapshot: Dict[str, Any], title_substr: str) -> Optional[Dict[str, Any]]:
    needle = title_substr.lower()
    for elem in snapshot.get("elements", []):
        if not isinstance(elem, dict):
            continue
        title = str(elem.get("title") or "").lower()
        app_id = str(elem.get("app_id") or "").lower()
        if needle in title or needle in app_id:
            return elem
    return None


def snapshot_has_focus(snapshot: Dict[str, Any], title_substr: str) -> bool:
    elem = find_snapshot_element(snapshot, title_substr)
    if elem is None:
        return False
    return snapshot.get("focus") == elem.get("id")


def window_center_in_stream(
    snapshot: Dict[str, Any],
    title_substr: str,
    stream_size: Tuple[int, int],
    stream_pos: Optional[Tuple[int, int]] = None,
) -> Optional[Tuple[float, float]]:
    """Maps a window's canvas center from infynitae msg snapshot to stream-local logical px."""
    elem = find_snapshot_element(snapshot, title_substr)
    if elem is None:
        return None
    anchor = elem.get("anchor")
    size = elem.get("size")
    outputs = [o for o in (snapshot.get("outputs") or []) if isinstance(o, dict)]
    if not (isinstance(anchor, list) and len(anchor) == 2 and isinstance(size, list) and len(size) == 2):
        return None
    if not outputs:
        return None
    out = outputs[0]
    if stream_pos is not None:
        for cand in outputs:
            pos = cand.get("position")
            if isinstance(pos, list) and len(pos) == 2 and int(pos[0]) == stream_pos[0] and int(pos[1]) == stream_pos[1]:
                out = cand
                break
    mode = out.get("mode")
    scale = float(out.get("scale", 1.0) or 1.0)
    cam = out.get("camera")
    if not (isinstance(mode, list) and len(mode) == 2 and isinstance(cam, dict)):
        return None
    center = cam.get("center")
    zoom = float(cam.get("zoom", 1.0) or 1.0)
    if not (isinstance(center, list) and len(center) == 2 and scale > 0 and zoom > 0):
        return None
    ext_w = float(mode[0]) / scale
    ext_h = float(mode[1]) / scale
    cx = float(anchor[0]) + float(size[0]) / 2.0
    cy = float(anchor[1]) + float(size[1]) / 2.0
    sx = ext_w / 2.0 + (cx - float(center[0])) * zoom
    sy = ext_h / 2.0 + (cy - float(center[1])) * zoom
    max_x = max(1.0, float(stream_size[0]) - 1.0)
    max_y = max(1.0, float(stream_size[1]) - 1.0)
    return (min(max(1.0, sx), max_x), min(max(1.0, sy), max_y))


def parse_journal_events(tsv_text: str, program_substr: str = "infynitae-portal") -> Set[str]:
    """Extracts allowed event names for program_substr from infynitae msg journal TSV output."""
    events: Set[str] = set()
    for line in tsv_text.splitlines():
        fields = line.split("\t")
        if len(fields) < 6:
            continue
        _ts, event, program, _pid, _detail, outcome = fields[:6]
        if program_substr in program and outcome == "allowed":
            events.add(event)
    return events


def patch_config_text(original: str, updates: Dict[str, str]) -> str:
    """Replaces all existing assignments for keys in updates and appends the new values."""
    out_lines: List[str] = []
    for line in original.splitlines():
        stripped = line.lstrip()
        if any(stripped.startswith(f"{key}=") for key in updates):
            continue
        out_lines.append(line)
    for key, val in updates.items():
        out_lines.append(f'{key}="{val}"')
    return ("\n".join(out_lines) + "\n") if out_lines else ""


class PortalClient:
    """D-Bus client for org.freedesktop.portal.RemoteDesktop and ScreenCast."""

    def __init__(
        self,
        bus: Any,
        timeout_s: int = 20,
        token_fn: Optional[Callable[[str], str]] = None,
    ) -> None:
        self.bus = bus
        self.timeout_s = max(1, int(timeout_s))
        self.timeout_ms = self.timeout_s * 1000
        self._token_fn = token_fn or (lambda prefix: f"{prefix}{random.randrange(1 << 30)}")

    def get_available_device_types(self) -> int:
        reply = self.bus.call_sync(
            DEST,
            PATH,
            PROPS_IFACE,
            "Get",
            GLib.Variant("(ss)", (RD_IFACE, "AvailableDeviceTypes")),
            GLib.VariantType("(v)"),
            0,
            self.timeout_ms,
            None,
        )
        return int(reply.unpack()[0])

    def request(
        self,
        iface: str,
        method: str,
        sig: str,
        args: Sequence[Any],
        timeout_s: Optional[int] = None,
    ) -> Tuple[Optional[int], Dict[str, Any]]:
        """Calls a Request-returning portal method and waits for Request::Response."""
        token = self._token_fn("t")
        expected_handle = request_handle_path(self.bus.get_unique_name(), token)
        loop = GLib.MainLoop()
        out: Dict[str, Tuple[int, Dict[str, Any]]] = {}

        def on_resp(_c: Any, _s: Any, _p: Any, _i: Any, _sig: Any, params: GLib.Variant) -> None:
            code, results = params.unpack()
            out["r"] = (int(code), dict(results))
            if loop.is_running():
                loop.quit()

        # Subscribe before invoking the method so a fast Response cannot race ahead of us.
        sub = self.bus.signal_subscribe(
            DEST,
            REQUEST_IFACE,
            "Response",
            expected_handle,
            None,
            Gio.DBusSignalFlags.NONE,
            on_resp,
        )
        try:
            call_args = list(args)
            opts = dict(call_args[-1])
            opts["handle_token"] = GLib.Variant("s", token)
            call_args[-1] = opts
            reply = self.bus.call_sync(
                DEST,
                PATH,
                iface,
                method,
                GLib.Variant(sig, tuple(call_args)),
                GLib.VariantType("(o)"),
                0,
                self.timeout_ms,
                None,
            )
            actual_handle = reply.unpack()[0] if reply is not None else expected_handle
            if actual_handle and actual_handle != expected_handle and "r" not in out:
                self.bus.signal_unsubscribe(sub)
                sub = self.bus.signal_subscribe(
                    DEST,
                    REQUEST_IFACE,
                    "Response",
                    actual_handle,
                    None,
                    Gio.DBusSignalFlags.NONE,
                    on_resp,
                )
            if "r" not in out:
                wait_s = self.timeout_s if timeout_s is None else max(1, int(timeout_s))
                timer_id = GLib.timeout_add_seconds(wait_s, loop.quit)
                try:
                    loop.run()
                finally:
                    GLib.source_remove(timer_id)
        finally:
            self.bus.signal_unsubscribe(sub)
        return out.get("r", (None, {}))

    def create_session(self, session_token: Optional[str] = None) -> Tuple[Optional[int], Dict[str, Any]]:
        stoken = session_token or self._token_fn("s")
        return self.request(
            RD_IFACE,
            "CreateSession",
            "(a{sv})",
            [{"session_handle_token": GLib.Variant("s", stoken)}],
        )

    def select_devices(self, session: str, types: int = DEVICE_ALL) -> Tuple[Optional[int], Dict[str, Any]]:
        return self.request(
            RD_IFACE,
            "SelectDevices",
            "(oa{sv})",
            [session, {"types": GLib.Variant("u", types)}],
        )

    def select_sources(
        self,
        session: str,
        types: int = SOURCE_MONITOR,
        multiple: bool = False,
        cursor_mode: int = CURSOR_HIDDEN,
    ) -> Tuple[Optional[int], Dict[str, Any]]:
        return self.request(
            SC_IFACE,
            "SelectSources",
            "(oa{sv})",
            [
                session,
                {
                    "types": GLib.Variant("u", types),
                    "multiple": GLib.Variant("b", multiple),
                    "cursor_mode": GLib.Variant("u", cursor_mode),
                },
            ],
        )

    def start(
        self,
        session: str,
        parent_window: str = "",
        options: Optional[Dict[str, GLib.Variant]] = None,
    ) -> Tuple[Optional[int], Dict[str, Any]]:
        return self.request(
            RD_IFACE,
            "Start",
            "(osa{sv})",
            [session, parent_window, dict(options or {})],
        )

    def open_pipewire_remote(self, session: str) -> int:
        fd_list = Gio.UnixFDList()
        reply, out_fds = self.bus.call_with_unix_fd_list_sync(
            DEST,
            PATH,
            SC_IFACE,
            "OpenPipeWireRemote",
            GLib.Variant("(oa{sv})", (session, {})),
            GLib.VariantType("(h)"),
            0,
            self.timeout_ms,
            fd_list,
            None,
        )
        if out_fds is None:
            raise RuntimeError("OpenPipeWireRemote returned no UnixFDList")
        idx = int(reply.unpack()[0])
        return int(out_fds.get(idx))

    def _notify(self, method: str, sig: str, values: Tuple[Any, ...]) -> None:
        self.bus.call_sync(
            DEST, PATH, RD_IFACE, method, GLib.Variant(sig, values), None, 0, self.timeout_ms, None,
        )

    def notify_pointer_motion(self, session: str, dx: float, dy: float) -> None:
        self._notify("NotifyPointerMotion", "(oa{sv}dd)", (session, {}, float(dx), float(dy)))

    def notify_pointer_motion_absolute(self, session: str, stream: int, x: float, y: float) -> None:
        self._notify("NotifyPointerMotionAbsolute", "(oa{sv}udd)", (session, {}, int(stream), float(x), float(y)))

    def notify_pointer_button(self, session: str, button: int, state: int) -> None:
        self._notify("NotifyPointerButton", "(oa{sv}iu)", (session, {}, int(button), int(state)))

    def notify_pointer_axis(self, session: str, dx: float, dy: float, finish: bool = False) -> None:
        opts: Dict[str, GLib.Variant] = {"finish": GLib.Variant("b", True)} if finish else {}
        self._notify("NotifyPointerAxis", "(oa{sv}dd)", (session, opts, float(dx), float(dy)))

    def notify_pointer_axis_discrete(self, session: str, axis: int, steps: int) -> None:
        self._notify("NotifyPointerAxisDiscrete", "(oa{sv}ui)", (session, {}, int(axis), int(steps)))

    def notify_keyboard_keycode(self, session: str, keycode: int, state: int) -> None:
        self._notify("NotifyKeyboardKeycode", "(oa{sv}iu)", (session, {}, int(keycode), int(state)))

    def notify_keyboard_keysym(self, session: str, keysym: int, state: int) -> None:
        self._notify("NotifyKeyboardKeysym", "(oa{sv}iu)", (session, {}, int(keysym), int(state)))

    def close_session(self, session: str) -> None:
        self.bus.call_sync(DEST, session, SESSION_IFACE, "Close", None, None, 0, self.timeout_ms, None)


class UInputKeyboard:
    """Minimal /dev/uinput keyboard used only to unlock the VM lock screen in finally."""

    def __init__(self) -> None:
        self.fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
        try:
            fcntl.ioctl(self.fd, UI_SET_EVBIT, EV_KEY)
            keys = set(EVDEV_KEYS.values()) | {KEY_ESC, KEY_BACKSPACE, KEY_TAB, KEY_ENTER, KEY_LEFTSHIFT}
            for code in sorted(keys):
                fcntl.ioctl(self.fd, UI_SET_KEYBIT, code)
            setup = struct.pack("=HHHH80sI", BUS_VIRTUAL, 1, 1, 1, b"premote-desktop-unlock", 0)
            fcntl.ioctl(self.fd, UI_DEV_SETUP, setup)
            fcntl.ioctl(self.fd, UI_DEV_CREATE)
            time.sleep(0.3)
        except Exception:
            os.close(self.fd)
            raise

    def _emit(self, etype: int, code: int, value: int) -> None:
        os.write(self.fd, struct.pack("=qqHHi", 0, 0, etype, code, value))

    def tap(self, keycode: int, delay: float = 0.02) -> None:
        self._emit(EV_KEY, keycode, 1)
        self._emit(EV_SYN, SYN_REPORT, 0)
        time.sleep(delay)
        self._emit(EV_KEY, keycode, 0)
        self._emit(EV_SYN, SYN_REPORT, 0)
        time.sleep(delay)

    def type_text(self, text: str) -> None:
        for ch in text:
            if ch.isupper():
                lower = ch.lower()
                if lower not in EVDEV_KEYS:
                    raise ValueError(f"unsupported unlock character: {ch!r}")
                self._emit(EV_KEY, KEY_LEFTSHIFT, 1)
                self._emit(EV_SYN, SYN_REPORT, 0)
                time.sleep(0.02)
                self.tap(EVDEV_KEYS[lower])
                self._emit(EV_KEY, KEY_LEFTSHIFT, 0)
                self._emit(EV_SYN, SYN_REPORT, 0)
                time.sleep(0.02)
            elif ch in EVDEV_KEYS:
                self.tap(EVDEV_KEYS[ch])
            else:
                raise ValueError(f"unsupported unlock character: {ch!r}")

    def close(self) -> None:
        if self.fd >= 0:
            try:
                fcntl.ioctl(self.fd, UI_DEV_DESTROY)
            except OSError:
                pass
            try:
                os.close(self.fd)
            except OSError:
                pass
            self.fd = -1


class ConfigGuard:
    """Temporarily updates ~/.config/infynitae/config and restores original bytes on exit."""

    def __init__(
        self,
        config_path: Path,
        auto_approve: bool,
        setup_portal: bool,
        reload_fn: Optional[Callable[[], None]] = None,
    ) -> None:
        self.config_path = config_path
        self.auto_approve = auto_approve
        self.setup_portal = setup_portal
        self.reload_fn = reload_fn
        self._had_file = False
        self._backup: Optional[bytes] = None
        self._tmp_dir: Optional[str] = None
        self._active = False

    def __enter__(self) -> "ConfigGuard":
        if not self.auto_approve and not self.setup_portal:
            return self
        self._had_file = self.config_path.exists()
        if self._had_file:
            self._backup = self.config_path.read_bytes()
        updates: Dict[str, str] = {}
        if self.auto_approve:
            self._tmp_dir = tempfile.mkdtemp(prefix="premote-desktop-cfg-")
            picker = Path(self._tmp_dir) / "approve.sh"
            picker.write_text(
                "#!/bin/sh\n"
                "awk 'BEGIN{m=\"\"} $0 == \"Allow this time\" {print; f=1; exit} "
                "m == \"\" && /^Monitor: / {m=$0} END{if (!f && m != \"\") print m}'\n",
                encoding="utf-8",
            )
            os.chmod(picker, 0o755)
            updates["MENU_PICKER"] = str(picker)
            updates["SCREENSHARE_ASK"] = "false"
        if self.setup_portal:
            updates["REMOTE_DESKTOP"] = "true"
        original = self._backup.decode("utf-8", errors="replace") if self._backup is not None else ""
        self.config_path.parent.mkdir(parents=True, exist_ok=True)
        self.config_path.write_text(patch_config_text(original, updates), encoding="utf-8")
        self._active = True
        if self.setup_portal and self.reload_fn is not None:
            self.reload_fn()
        return self

    def __exit__(self, _exc_type: Any, _exc: Any, _tb: Any) -> None:
        try:
            if self._active:
                if self._had_file and self._backup is not None:
                    self.config_path.write_bytes(self._backup)
                elif not self._had_file and self.config_path.exists():
                    self.config_path.unlink()
                if self.setup_portal and self.reload_fn is not None:
                    self.reload_fn()
        finally:
            if self._tmp_dir is not None:
                shutil.rmtree(self._tmp_dir, ignore_errors=True)
                self._tmp_dir = None


class ProbeHandle:
    """Interface for the probe window that captures typed characters."""

    def read_text(self) -> str:
        raise NotImplementedError

    def close(self) -> None:
        raise NotImplementedError


class TerminalProbe(ProbeHandle):
    """Launches a terminal window that writes every received byte to a temp file immediately."""

    def __init__(self, title: str, snapshot_fn: Callable[[], Dict[str, Any]]) -> None:
        self.title = title
        self._tmp_dir = tempfile.mkdtemp(prefix="premote-desktop-probe-")
        self.out_path = Path(self._tmp_dir) / "typed.txt"
        self.out_path.write_text("", encoding="utf-8")
        self.proc: Optional[subprocess.Popen[Any]] = None

        logger_script = Path(self._tmp_dir) / "logger.py"
        logger_script.write_text(
            "import os, sys, termios, tty\n"
            "out = open(sys.argv[1], 'ab', buffering=0)\n"
            "fd = sys.stdin.fileno()\n"
            "old = termios.tcgetattr(fd)\n"
            "tty.setcbreak(fd)\n"
            "try:\n"
            "    while True:\n"
            "        b = os.read(fd, 64)\n"
            "        if not b:\n"
            "            break\n"
            "        out.write(b)\n"
            "finally:\n"
            "    termios.tcsetattr(fd, termios.TCSADRAIN, old)\n"
            "    out.close()\n",
            encoding="utf-8",
        )

        term_cmd = self._terminal_command(title, logger_script, self.out_path)
        if term_cmd is None:
            self.close()
            raise RuntimeError("neither alacritty nor xterm is installed")
        self.proc = subprocess.Popen(
            term_cmd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            if find_snapshot_element(snapshot_fn(), title) is not None:
                time.sleep(0.4)
                return
            time.sleep(0.2)
        self.close()
        raise RuntimeError(f"probe window {title!r} did not appear in compositor snapshot")

    @staticmethod
    def _terminal_command(title: str, script: Path, out_path: Path) -> Optional[List[str]]:
        if shutil.which("alacritty"):
            return ["alacritty", "-T", title, "-e", sys.executable, str(script), str(out_path)]
        if shutil.which("xterm"):
            return ["xterm", "-T", title, "-e", sys.executable, str(script), str(out_path)]
        return None

    def read_text(self) -> str:
        try:
            return self.out_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def close(self) -> None:
        if self.proc is not None:
            try:
                self.proc.terminate()
                self.proc.wait(timeout=3)
            except Exception:
                try:
                    self.proc.kill()
                except Exception:
                    pass
            self.proc = None
        shutil.rmtree(self._tmp_dir, ignore_errors=True)


@dataclass
class HostEnv:
    """External VM boundaries injected into run_suite so offline tests never touch a desktop."""

    receive_frames: Callable[[int, int, float], Tuple[int, float, Tuple[Optional[int], Optional[int]]]]
    start_probe: Callable[[str], Optional[ProbeHandle]]
    snapshot: Callable[[], Dict[str, Any]]
    journal: Callable[[str], str]
    lock: Callable[[], bool]
    can_unlock: Callable[[], bool]
    unlock: Callable[[], bool]
    wlr_processes: Callable[[], str]
    sleep: Callable[[float], None] = time.sleep
    utc_now: Callable[[], datetime] = lambda: datetime.now(timezone.utc)


def find_infynitae_bin(name: str) -> str:
    local_bin = Path.home() / ".local" / "bin" / name
    if local_bin.is_file() and os.access(local_bin, os.X_OK):
        return str(local_bin)
    found = shutil.which(name)
    return found if found else name


def receive_pipewire_frames_live(
    fd: int,
    node_id: int,
    duration_s: float,
) -> Tuple[int, float, Tuple[Optional[int], Optional[int]]]:
    """Reads frames from pipewiresrc via GStreamer while a terminal forces screen damage."""
    gi.require_version("Gst", "1.0")
    from gi.repository import Gst

    Gst.init(None)
    mover: Optional[subprocess.Popen[Any]] = None
    pipe: Any = None
    pipe_started = False
    try:
        if shutil.which("xterm"):
            mover = subprocess.Popen(
                ["xterm", "-geometry", "80x20", "-e", "sh", "-c", "while :; do date +%N; sleep 0.01; done"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            time.sleep(1.0)
        elif shutil.which("alacritty"):
            mover = subprocess.Popen(
                ["alacritty", "-e", "sh", "-c", "while :; do date +%N; sleep 0.01; done"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            time.sleep(1.0)

        pipe = Gst.parse_launch(
            f"pipewiresrc fd={fd} path={node_id} do-timestamp=true ! "
            "videoconvert ! appsink name=sink emit-signals=true sync=false"
        )
        sink = pipe.get_by_name("sink")
        frames: List[float] = []
        caps: Dict[str, Optional[int]] = {"w": None, "h": None}

        def on_sample(s: Any) -> Any:
            sample = s.emit("pull-sample")
            if sample is not None:
                frames.append(time.monotonic())
                if caps["w"] is None:
                    st = sample.get_caps().get_structure(0)
                    caps["w"] = st.get_value("width")
                    caps["h"] = st.get_value("height")
            return Gst.FlowReturn.OK

        sink.connect("new-sample", on_sample)
        ret = pipe.set_state(Gst.State.PLAYING)
        if ret == Gst.StateChangeReturn.FAILURE:
            raise RuntimeError("GStreamer pipeline failed to enter PLAYING state")
        pipe_started = True
        loop = GLib.MainLoop()
        timer_id = GLib.timeout_add(max(100, int(duration_s * 1000)), loop.quit)
        try:
            loop.run()
        finally:
            GLib.source_remove(timer_id)
        gst_bus = pipe.get_bus()
        if gst_bus is not None:
            err_msg = gst_bus.pop_filtered(Gst.MessageType.ERROR)
            if err_msg is not None and not frames:
                err, dbg = err_msg.parse_error()
                raise RuntimeError(f"GStreamer error: {err} ({dbg})")
        secs = (frames[-1] - frames[0]) if len(frames) > 1 else 0.0
        fps = (len(frames) - 1) / secs if secs > 0 else 0.0
        return len(frames), fps, (caps["w"], caps["h"])
    finally:
        if pipe is not None:
            pipe.set_state(Gst.State.NULL)
        if not pipe_started:
            # pipewiresrc closes the fd when torn down from PLAYING; close it here only if it never started.
            try:
                os.close(fd)
            except OSError:
                pass
        if mover is not None:
            try:
                mover.terminate()
                mover.wait(timeout=3)
            except Exception:
                try:
                    mover.kill()
                except Exception:
                    pass


def send_keycode_string(client: PortalClient, session: str, text: str, sleep_fn: Callable[[float], None]) -> None:
    for ch in text:
        if ch.isupper():
            kc = EVDEV_KEYS[ch.lower()]
            client.notify_keyboard_keycode(session, KEY_LEFTSHIFT, STATE_PRESSED)
            sleep_fn(0.02)
            client.notify_keyboard_keycode(session, kc, STATE_PRESSED)
            sleep_fn(0.02)
            client.notify_keyboard_keycode(session, kc, STATE_RELEASED)
            sleep_fn(0.02)
            client.notify_keyboard_keycode(session, KEY_LEFTSHIFT, STATE_RELEASED)
            sleep_fn(0.02)
        else:
            kc = EVDEV_KEYS[ch]
            client.notify_keyboard_keycode(session, kc, STATE_PRESSED)
            sleep_fn(0.02)
            client.notify_keyboard_keycode(session, kc, STATE_RELEASED)
            sleep_fn(0.02)


def run_suite(
    client: PortalClient,
    host: HostEnv,
    args: argparse.Namespace,
    runner: Optional[CheckRunner] = None,
) -> int:
    """Runs the RemoteDesktop + ScreenCast verification suite against client and host."""
    checks = runner if runner is not None else CheckRunner()

    # 1. AvailableDeviceTypes includes keyboard + pointer (& 3 == 3).
    try:
        avail = client.get_available_device_types()
    except Exception as exc:
        checks.check(
            "RemoteDesktop.AvailableDeviceTypes includes keyboard and pointer",
            False,
            f"{exc} (is REMOTE_DESKTOP=\"true\" set and infynitae-reload portal run?)",
        )
        checks.print_summary()
        return checks.exit_code()
    if not checks.check(
        "RemoteDesktop.AvailableDeviceTypes includes keyboard and pointer",
        (avail & DEVICE_ALL) == DEVICE_ALL,
        f"bitmask {avail}",
    ):
        checks.print_summary()
        return checks.exit_code()

    session: Optional[str] = None
    probe: Optional[ProbeHandle] = None

    def _run_session() -> None:
        nonlocal session, probe

        # 2. Combined RemoteDesktop + ScreenCast session setup.
        code, res = client.create_session()
        session_handle = str(res.get("session_handle", "")) if code == 0 else ""
        if session_handle:
            session = session_handle
        if not checks.check(
            "RemoteDesktop.CreateSession succeeded",
            code == 0 and bool(session),
            f"response {code} session {session_handle!r}",
        ):
            return
        assert session is not None

        code, _ = client.select_devices(session, DEVICE_ALL)
        if not checks.check(
            "RemoteDesktop.SelectDevices (keyboard + pointer)",
            code == 0,
            f"response {code}",
        ):
            return

        code, _ = client.select_sources(session, SOURCE_MONITOR, multiple=False, cursor_mode=CURSOR_HIDDEN)
        if not checks.check(
            "ScreenCast.SelectSources (monitor)",
            code == 0,
            f"response {code}",
        ):
            return

        start_ts = (host.utc_now() - timedelta(seconds=1)).strftime("%Y-%m-%dT%H:%M:%SZ")
        code, res = client.start(session, parent_window="", options={})
        devices, streams = parse_start_results(res) if code == 0 else (0, [])
        devices_ok = checks.check(
            "RemoteDesktop.Start granted keyboard and pointer",
            code == 0 and (devices & DEVICE_ALL) == DEVICE_ALL,
            f"response {code} devices {devices}",
        )
        streams_ok = checks.check(
            "RemoteDesktop.Start returned a monitor stream",
            code == 0 and len(streams) >= 1,
            f"response {code} streams {streams}",
        )
        if not (devices_ok and streams_ok):
            return

        node_id, stream_props = streams[0]
        dim = stream_dimensions(stream_props) or (1920, 1080)

        # OpenPipeWireRemote + GStreamer frame reception check.
        if not args.skip_video:
            pw_fd = -1
            try:
                pw_fd = client.open_pipewire_remote(session)
            except Exception as exc:
                checks.check("ScreenCast.OpenPipeWireRemote returned a PipeWire fd", False, str(exc))
            else:
                if checks.check("ScreenCast.OpenPipeWireRemote returned a PipeWire fd", pw_fd >= 0, f"fd {pw_fd}"):
                    try:
                        frame_count, fps, caps = host.receive_frames(pw_fd, node_id, args.video_seconds)
                    except Exception as exc:
                        checks.check("PipeWire frames arrive", False, str(exc))
                    else:
                        checks.check(
                            "PipeWire frames arrive",
                            frame_count >= args.min_frames,
                            f"{frame_count} frames, {fps:.1f} fps, size {caps[0]}x{caps[1]} (stream {dim[0]}x{dim[1]})",
                        )

        # 3. Exercise pointer and keyboard Notify* methods against a probe window.
        try:
            probe = host.start_probe(PROBE_TITLE)
        except Exception as exc:
            checks.check("probe terminal window started", False, str(exc))
            probe = None

        target_xy = (dim[0] / 2.0, dim[1] / 2.0)
        raw_pos = stream_props.get("position")
        stream_pos = (
            (int(raw_pos[0]), int(raw_pos[1]))
            if isinstance(raw_pos, (tuple, list)) and len(raw_pos) == 2
            else None
        )
        if probe is not None:
            computed = window_center_in_stream(host.snapshot(), PROBE_TITLE, dim, stream_pos=stream_pos)
            if computed is not None:
                target_xy = computed

        try:
            client.notify_pointer_motion_absolute(session, node_id, target_xy[0], target_xy[1])
            host.sleep(0.08)
            checks.check(
                "NotifyPointerMotionAbsolute accepted",
                True,
                f"node {node_id} -> ({target_xy[0]:.1f}, {target_xy[1]:.1f})",
            )
        except Exception as exc:
            checks.check("NotifyPointerMotionAbsolute accepted", False, str(exc))

        try:
            client.notify_pointer_motion(session, 12.0, 8.0)
            host.sleep(0.04)
            client.notify_pointer_motion(session, -12.0, -8.0)
            host.sleep(0.04)
            checks.check("NotifyPointerMotion accepted", True, "delta (+12,+8) then (-12,-8)")
        except Exception as exc:
            checks.check("NotifyPointerMotion accepted", False, str(exc))

        try:
            client.notify_pointer_button(session, BTN_LEFT, STATE_PRESSED)
            host.sleep(0.05)
            client.notify_pointer_button(session, BTN_LEFT, STATE_RELEASED)
            host.sleep(0.15)
            if probe is not None:
                focused = snapshot_has_focus(host.snapshot(), PROBE_TITLE)
                checks.check("NotifyPointerButton click focused probe window", focused, f"focus={host.snapshot().get('focus')}")
            else:
                checks.check("NotifyPointerButton press and release accepted", True)
        except Exception as exc:
            checks.check("NotifyPointerButton press and release", False, str(exc))

        try:
            client.notify_pointer_axis(session, 0.0, 15.0, finish=False)
            host.sleep(0.03)
            client.notify_pointer_axis(session, 0.0, 0.0, finish=True)
            host.sleep(0.03)
            client.notify_pointer_axis_discrete(session, AXIS_VERTICAL, 1)
            host.sleep(0.03)
            client.notify_pointer_axis_discrete(session, AXIS_VERTICAL, -1)
            checks.check("NotifyPointerAxis and NotifyPointerAxisDiscrete accepted", True)
        except Exception as exc:
            checks.check("NotifyPointerAxis and NotifyPointerAxisDiscrete accepted", False, str(exc))

        # NotifyKeyboardKeycode (press + release).
        try:
            before_kc = probe.read_text() if probe is not None else ""
            send_keycode_string(client, session, KEYCODE_PROBE_TEXT, host.sleep)
            host.sleep(0.25)
            if probe is not None:
                after_kc = probe.read_text()
                delta_kc = after_kc[len(before_kc):]
                checks.check(
                    "NotifyKeyboardKeycode typed into probe window",
                    KEYCODE_PROBE_TEXT in delta_kc,
                    f"expected {KEYCODE_PROBE_TEXT!r}, got {delta_kc!r}",
                )
            else:
                checks.check("NotifyKeyboardKeycode press and release accepted", True)
        except Exception as exc:
            checks.check("NotifyKeyboardKeycode press and release", False, str(exc))

        # NotifyKeyboardKeysym (press + release, lowercase and shifted uppercase).
        try:
            before_ks = probe.read_text() if probe is not None else ""
            for sym, _ch in KEYSYM_PROBE_SYMS:
                client.notify_keyboard_keysym(session, sym, STATE_PRESSED)
                host.sleep(0.03)
                client.notify_keyboard_keysym(session, sym, STATE_RELEASED)
                host.sleep(0.03)
            host.sleep(0.25)
            if probe is not None:
                after_ks = probe.read_text()
                delta_ks = after_ks[len(before_ks):]
                checks.check(
                    "NotifyKeyboardKeysym typed into probe window",
                    KEYSYM_PROBE_TEXT in delta_ks,
                    f"expected {KEYSYM_PROBE_TEXT!r}, got {delta_ks!r}",
                )
            else:
                checks.check("NotifyKeyboardKeysym press and release accepted", True)
        except Exception as exc:
            checks.check("NotifyKeyboardKeysym press and release", False, str(exc))

        # 4. Verify infynitae msg journal saw virtual pointer, virtual keyboard, and capture.
        try:
            journal_text = host.journal(start_ts)
            seen = parse_journal_events(journal_text, "infynitae-portal")
            missing = [ev for ev in REQUIRED_JOURNAL_EVENTS if ev not in seen]
            checks.check(
                "infynitae msg journal recorded portal virtual input and capture",
                not missing,
                f"seen={sorted(seen)} missing={missing}",
            )
        except Exception as exc:
            checks.check("infynitae msg journal recorded portal virtual input and capture", False, str(exc))

        # 5. Lock-screen input blocking (always unlocks in finally).
        if not args.skip_lock:
            if not host.can_unlock():
                checks.check(
                    "lock-screen input blocking",
                    False,
                    "cannot unlock without /dev/uinput or --unlock-cmd; refusing to lock VM (run with sudo -E or --skip-lock)",
                )
            else:
                before_lock = probe.read_text() if probe is not None else ""
                locked_active = False
                try:
                    lock_requested = host.lock()
                    deadline = time.monotonic() + 6.0
                    while lock_requested and time.monotonic() < deadline:
                        if snapshot_is_locked(host.snapshot()):
                            locked_active = True
                            break
                        host.sleep(0.2)
                    checks.check("infynitae msg lock locked the session", locked_active)
                    if locked_active:
                        client.notify_pointer_motion(session, 25.0, 25.0)
                        client.notify_pointer_motion_absolute(session, node_id, target_xy[0], target_xy[1])
                        client.notify_pointer_button(session, BTN_LEFT, STATE_PRESSED)
                        client.notify_pointer_button(session, BTN_LEFT, STATE_RELEASED)
                        client.notify_pointer_axis(session, 0.0, 10.0, finish=True)
                        client.notify_pointer_axis_discrete(session, AXIS_VERTICAL, 1)
                        send_keycode_string(client, session, LOCK_PROBE_TEXT, host.sleep)
                        client.notify_keyboard_keysym(session, KEYSYM_Z_UPPER, STATE_PRESSED)
                        client.notify_keyboard_keysym(session, KEYSYM_Z_UPPER, STATE_RELEASED)
                        # Attempt to type the real unlock password via remote keyboard: must be blocked.
                        if args.unlock_password and all(
                            (ch.lower() in EVDEV_KEYS) for ch in args.unlock_password
                        ):
                            send_keycode_string(client, session, args.unlock_password + "\n", host.sleep)
                        host.sleep(0.8)
                        still_locked = snapshot_is_locked(host.snapshot())
                        after_lock = probe.read_text() if probe is not None else ""
                        leaked = after_lock[len(before_lock):]
                        checks.check(
                            "remote input blocked while session is locked",
                            still_locked and leaked == "",
                            f"still_locked={still_locked} leaked={leaked!r}",
                        )
                finally:
                    if locked_active or snapshot_is_locked(host.snapshot()):
                        unlocked = host.unlock()
                        checks.check("session unlocked after lock test", unlocked)

    try:
        _run_session()
    finally:
        if probe is not None:
            probe.close()
        if session is not None:
            try:
                client.close_session(session)
                checks.check("Session.Close closed portal session", True)
            except Exception as exc:
                checks.check("Session.Close closed portal session", False, str(exc))

    wlr = host.wlr_processes().strip()
    checks.check("no xdg-desktop-portal-wlr was used", wlr == "", wlr)
    checks.print_summary()
    return checks.exit_code()


def drop_to_session_user(runtime_dir: str) -> None:
    """Drops root privileges after opening /dev/uinput so session D-Bus and shell.sock accept us."""
    if os.geteuid() != 0:
        return
    rt_path = Path(runtime_dir)
    if not rt_path.exists():
        raise RuntimeError(f"session runtime directory {runtime_dir!r} does not exist")
    st = os.stat(rt_path)
    if st.st_uid == 0:
        raise RuntimeError(f"refusing to drop privileges to root owner of {runtime_dir!r}; set XDG_RUNTIME_DIR")
    pw = pwd.getpwuid(st.st_uid)
    os.environ["HOME"] = pw.pw_dir
    os.environ["USER"] = pw.pw_name
    os.environ["XDG_RUNTIME_DIR"] = runtime_dir
    os.environ.setdefault("DBUS_SESSION_BUS_ADDRESS", f"unix:path={runtime_dir}/bus")
    local_bin = f"{pw.pw_dir}/.local/bin"
    cur_path = os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin")
    if local_bin not in cur_path.split(":"):
        os.environ["PATH"] = f"{local_bin}:{cur_path}"
    os.initgroups(pw.pw_name, st.st_gid)
    os.setgid(st.st_gid)
    os.setuid(st.st_uid)


def run_live(args: argparse.Namespace) -> int:
    uinput: Optional[UInputKeyboard] = None
    if not args.skip_lock and not args.unlock_cmd:
        try:
            uinput = UInputKeyboard()
        except OSError:
            uinput = None

    try:
        if os.geteuid() == 0:
            rt = os.environ.get("XDG_RUNTIME_DIR", "")
            if not rt or rt == "/run/user/0":
                rt = "/run/user/1000"
            drop_to_session_user(rt)

        infynitae_bin = find_infynitae_bin("infynitae")
        reload_bin = find_infynitae_bin("infynitae-reload")
        cfg_path = Path(args.config) if args.config else Path.home() / ".config" / "infynitae" / "config"

        def reload_portal() -> None:
            subprocess.run([reload_bin, "portal"], check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            time.sleep(1.0)

        def snapshot() -> Dict[str, Any]:
            try:
                proc = subprocess.run(
                    [infynitae_bin, "msg", "snapshot"],
                    capture_output=True,
                    text=True,
                    timeout=5,
                    check=False,
                )
                if proc.returncode != 0 or not proc.stdout.strip():
                    return {}
                data = json.loads(proc.stdout)
                return dict(data.get("snapshot", {}))
            except (OSError, subprocess.TimeoutExpired, json.JSONDecodeError):
                return {}

        def journal(since_iso: str) -> str:
            proc = subprocess.run(
                [infynitae_bin, "msg", "journal", "--since", since_iso, "--app", "infynitae-portal"],
                capture_output=True,
                text=True,
                timeout=5,
                check=False,
            )
            return proc.stdout

        def lock_session() -> bool:
            proc = subprocess.run(
                [infynitae_bin, "msg", "lock"],
                capture_output=True,
                text=True,
                timeout=5,
                check=False,
            )
            return proc.returncode == 0

        def unlock_session() -> bool:
            for attempt in range(2):
                if not snapshot_is_locked(snapshot()):
                    return True
                if args.unlock_cmd:
                    subprocess.run(shlex.split(args.unlock_cmd), check=False, timeout=15)
                elif uinput is not None:
                    # Clear any partial input before typing the real password over physical uinput.
                    uinput.tap(KEY_ESC)
                    time.sleep(0.15)
                    uinput.type_text(args.unlock_password + "\n")
                else:
                    return False
                deadline = time.monotonic() + 10.0
                while time.monotonic() < deadline:
                    if not snapshot_is_locked(snapshot()):
                        return True
                    time.sleep(0.25)
                if attempt == 0:
                    time.sleep(0.5)
            return not snapshot_is_locked(snapshot())

        def wlr_processes() -> str:
            proc = subprocess.run(
                ["pgrep", "-fa", "xdg-desktop-portal-wlr"],
                capture_output=True,
                text=True,
                check=False,
            )
            return proc.stdout.strip()

        host = HostEnv(
            receive_frames=receive_pipewire_frames_live,
            start_probe=lambda title: TerminalProbe(title, snapshot),
            snapshot=snapshot,
            journal=journal,
            lock=lock_session,
            can_unlock=lambda: bool(args.unlock_cmd or uinput is not None),
            unlock=unlock_session,
            wlr_processes=wlr_processes,
        )

        with ConfigGuard(
            cfg_path,
            auto_approve=not args.no_auto_approve,
            setup_portal=args.setup_portal,
            reload_fn=reload_portal,
        ):
            bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            client = PortalClient(bus, timeout_s=args.timeout)
            return run_suite(client, host, args)
    finally:
        if uinput is not None:
            uinput.close()


class _FakeUnixFDList:
    def __init__(self, fds: List[int]) -> None:
        self._fds = fds

    def get(self, index: int) -> int:
        return self._fds[index]


class _FakeBus:
    """In-memory Gio.DBusConnection double used only by --self-test."""

    def __init__(self) -> None:
        self._unique_name = ":1.99"
        self._subs: Dict[int, Tuple[str, Callable[..., None]]] = {}
        self._next_sub = 1
        self.calls: List[Tuple[str, str, str, Any]] = []
        self.session_path = "/org/freedesktop/portal/desktop/session/1_99/s1"
        self.closed_sessions: List[str] = []

    def get_unique_name(self) -> str:
        return self._unique_name

    def signal_subscribe(
        self,
        _sender: str,
        _iface: str,
        _member: str,
        object_path: str,
        _arg0: Any,
        _flags: Any,
        callback: Callable[..., None],
    ) -> int:
        sid = self._next_sub
        self._next_sub += 1
        self._subs[sid] = (object_path, callback)
        return sid

    def signal_unsubscribe(self, sid: int) -> None:
        self._subs.pop(sid, None)

    def _emit_response(self, handle: str, code: int, results: Dict[str, GLib.Variant]) -> None:
        variant = GLib.Variant("(ua{sv})", (code, results))

        def deliver() -> bool:
            for path, cb in list(self._subs.values()):
                if path == handle:
                    cb(self, DEST, handle, REQUEST_IFACE, "Response", variant)
            return False

        GLib.idle_add(deliver)

    def call_sync(
        self,
        _dest: str,
        object_path: str,
        iface: str,
        method: str,
        params: Optional[GLib.Variant],
        _reply_type: Any,
        _flags: int,
        _timeout: int,
        _cancellable: Any,
    ) -> Optional[GLib.Variant]:
        unpacked = params.unpack() if params is not None else None
        self.calls.append((object_path, iface, method, unpacked))
        if iface == PROPS_IFACE and method == "Get":
            return GLib.Variant("(v)", (GLib.Variant("u", DEVICE_ALL),))
        if iface == SESSION_IFACE and method == "Close":
            self.closed_sessions.append(object_path)
            return None
        if method in ("CreateSession", "SelectDevices", "SelectSources", "Start"):
            assert unpacked is not None
            opts = unpacked[-1]
            handle = request_handle_path(self._unique_name, opts["handle_token"])
            if method == "CreateSession":
                self._emit_response(handle, 0, {"session_handle": GLib.Variant("s", self.session_path)})
            elif method in ("SelectDevices", "SelectSources"):
                self._emit_response(handle, 0, {})
            elif method == "Start":
                stream_props = {
                    "size": GLib.Variant("(ii)", (1920, 1080)),
                    "position": GLib.Variant("(ii)", (0, 0)),
                    "source_type": GLib.Variant("u", SOURCE_MONITOR),
                }
                streams = GLib.Variant("a(ua{sv})", [(42, stream_props)])
                self._emit_response(handle, 0, {"devices": GLib.Variant("u", DEVICE_ALL), "streams": streams})
            return GLib.Variant("(o)", (handle,))
        return None

    def call_with_unix_fd_list_sync(
        self,
        _dest: str,
        object_path: str,
        iface: str,
        method: str,
        params: Optional[GLib.Variant],
        _reply_type: Any,
        _flags: int,
        _timeout: int,
        _in_fds: Any,
        _cancellable: Any,
    ) -> Tuple[GLib.Variant, _FakeUnixFDList]:
        self.calls.append((object_path, iface, method, params.unpack() if params is not None else None))
        return GLib.Variant("(h)", (0,)), _FakeUnixFDList([123])


def run_self_test() -> int:
    """Offline check of D-Bus payload building, parsing, and lock/session cleanup."""
    bus = _FakeBus()
    counts = {"t": 0, "s": 0}

    def next_token(prefix: str) -> str:
        counts[prefix] = counts.get(prefix, 0) + 1
        return f"{prefix}{counts[prefix]}"

    client = PortalClient(bus, timeout_s=5, token_fn=next_token)

    state = {"locked": False, "typed": [], "probe_closed": False, "unlocked": False}

    class _FakeProbe(ProbeHandle):
        def read_text(self) -> str:
            return "".join(state["typed"])

        def close(self) -> None:
            state["probe_closed"] = True

    orig_call = bus.call_sync

    def recording_call(*call_args: Any, **call_kwargs: Any) -> Any:
        res = orig_call(*call_args, **call_kwargs)
        _dest, _path, iface, method, params = call_args[:5]
        if iface == RD_IFACE and not state["locked"] and params is not None:
            u = params.unpack()
            if method == "NotifyKeyboardKeycode" and u[3] == STATE_PRESSED:
                rev = {v: k for k, v in EVDEV_KEYS.items()}
                ch = rev.get(u[2])
                if ch:
                    state["typed"].append(ch)
            elif method == "NotifyKeyboardKeysym" and u[3] == STATE_PRESSED:
                sym_map = dict(KEYSYM_PROBE_SYMS)
                if u[2] in sym_map:
                    state["typed"].append(sym_map[u[2]])
        return res

    bus.call_sync = recording_call  # type: ignore[method-assign]

    def fake_snapshot() -> Dict[str, Any]:
        return {
            "locked": state["locked"],
            "focus": [1, 7],
            "outputs": [{"id": 1, "mode": [1920.0, 1080.0], "scale": 1.0, "camera": {"center": [0.0, 0.0], "zoom": 1.0}}],
            "elements": [{"id": [1, 7], "title": PROBE_TITLE, "app_id": "alacritty", "anchor": [-100.0, -100.0], "size": [400.0, 300.0]}],
        }

    def fake_journal(_since: str) -> str:
        return (
            "2026-12-01T12:00:00Z\tvirtual-pointer\t/home/tester/.local/bin/infynitae-portal\t10\tvirtual pointer created\tallowed\n"
            "2026-12-01T12:00:00Z\tvirtual-keyboard\t/home/tester/.local/bin/infynitae-portal\t10\tvirtual keyboard created\tallowed\n"
            "2026-12-01T12:00:00Z\tcapture-start\t/home/tester/.local/bin/infynitae-portal\t10\toutput DP-1\tallowed\n"
        )

    def fake_lock() -> bool:
        state["locked"] = True
        return True

    def fake_unlock() -> bool:
        state["locked"] = False
        state["unlocked"] = True
        return True

    host = HostEnv(
        receive_frames=lambda fd, node, _dur: (45, 30.0, (1920, 1080)) if (fd == 123 and node == 42) else (0, 0.0, (None, None)),
        start_probe=lambda _title: _FakeProbe(),
        snapshot=fake_snapshot,
        journal=fake_journal,
        lock=fake_lock,
        can_unlock=lambda: True,
        unlock=fake_unlock,
        wlr_processes=lambda: "",
        sleep=lambda _s: None,
    )

    args = parse_args(["--self-test"])
    runner = CheckRunner()
    rc = run_suite(client, host, args, runner=runner)
    methods = [m for _, _, m, _ in bus.calls]
    required = [
        "Get",
        "CreateSession",
        "SelectDevices",
        "SelectSources",
        "Start",
        "OpenPipeWireRemote",
        "NotifyPointerMotionAbsolute",
        "NotifyPointerMotion",
        "NotifyPointerButton",
        "NotifyPointerAxis",
        "NotifyPointerAxisDiscrete",
        "NotifyKeyboardKeycode",
        "NotifyKeyboardKeysym",
        "Close",
    ]
    missing = [m for m in required if m not in methods]
    if rc != 0 or missing or not state["unlocked"] or not state["probe_closed"] or bus.closed_sessions != [bus.session_path]:
        print(
            f"FAIL self-test invariants rc={rc} missing={missing} unlocked={state['unlocked']} "
            f"probe_closed={state['probe_closed']} closed={bus.closed_sessions}",
            flush=True,
        )
        return 1
    return 0


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="Verify Infynitae RemoteDesktop + ScreenCast portal flow in the test VM."
    )
    ap.add_argument("--self-test", action="store_true", help="Run offline mock-bus self-test and exit")
    ap.add_argument("--skip-video", action="store_true", help="Skip OpenPipeWireRemote and GStreamer frame checks")
    ap.add_argument("--skip-lock", action="store_true", help="Skip infynitae msg lock input-blocking check")
    ap.add_argument(
        "--no-auto-approve",
        action="store_true",
        help="Do not temporarily set MENU_PICKER / SCREENSHARE_ASK in config to auto-approve consent",
    )
    ap.add_argument(
        "--setup-portal",
        action="store_true",
        help="Temporarily set REMOTE_DESKTOP=\"true\" and run infynitae-reload portal (restored in finally)",
    )
    ap.add_argument("--config", default="", help="Path to Infynitae config (default ~/.config/infynitae/config)")
    ap.add_argument("--timeout", type=int, default=20, help="D-Bus request timeout in seconds (default 20)")
    ap.add_argument("--video-seconds", type=float, default=5.0, help="PipeWire capture duration in seconds (default 5.0)")
    ap.add_argument("--min-frames", type=int, default=10, help="Minimum PipeWire frames required (default 10)")
    ap.add_argument(
        "--unlock-password",
        default="tester",
        help="VM user password typed over /dev/uinput to unlock after lock check (default tester)",
    )
    ap.add_argument(
        "--unlock-cmd",
        default="",
        help="External command to unlock the session instead of /dev/uinput",
    )
    return ap.parse_args(argv)


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        return run_self_test()
    return run_live(args)


if __name__ == "__main__":
    raise SystemExit(main())
