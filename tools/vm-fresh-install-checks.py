#!/usr/bin/env python3
"""Guest-side core checks for tools/vm-fresh-install.

Runs as root inside the test VM (needs /dev/uinput for real keyboard/pointer input) while executing
user commands as `tester` against the live session environment (dynamically resolved so compositor
restarts changing WAYLAND_DISPLAY work without hardcoding).

Emits tab-separated lines: RESULT<TAB>group<TAB>check<TAB>evidence
where RESULT is PASS, FAIL, or SKIP.
"""
import argparse
import fcntl
import json
import os
import re
import struct
import subprocess
import sys
import time

HOME = "/home/tester"
BIN = f"{HOME}/.local/bin"
CFG = f"{HOME}/.config/infynitae/config"
STATE = f"{HOME}/.local/state/infynitae"
RUN = "/run/user/1000"
OUT = f"{HOME}/results"
os.makedirs(OUT, exist_ok=True)
try:
    os.chown(OUT, 1000, 1000)
except OSError:
    pass

KEYS = {
    "esc": 1, "1": 2, "2": 3, "3": 4, "4": 5, "5": 6, "6": 7, "7": 8, "8": 9, "9": 10, "0": 11,
    "-": 12, "=": 13, "bs": 14, "tab": 15,
    "q": 16, "w": 17, "e": 18, "r": 19, "t": 20, "y": 21, "u": 22, "i": 23, "o": 24, "p": 25,
    "[": 26, "]": 27, "enter": 28, "ctrl": 29,
    "a": 30, "s": 31, "d": 32, "f": 33, "g": 34, "h": 35, "j": 36, "k": 37, "l": 38, ";": 39,
    "'": 40, "`": 41, "shift": 42, "\\": 43,
    "z": 44, "x": 45, "c": 46, "v": 47, "b": 48, "n": 49, "m": 50, ",": 51, ".": 52, "/": 53,
    "alt": 56, "space": 57, "f1": 59, "f4": 62, "f11": 87, "print": 99,
    "up": 103, "left": 105, "right": 106, "down": 108, "del": 111,
    "mute": 113, "voldown": 114, "volup": 115, "super": 125,
}
BTN = {"left": 0x110, "right": 0x111, "middle": 0x112}


class UInput:
    def __init__(self):
        self.fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
        fcntl.ioctl(self.fd, 0x40045564, 1)  # EV_KEY
        fcntl.ioctl(self.fd, 0x40045564, 2)  # EV_REL
        for k in list(KEYS.values()) + list(BTN.values()):
            fcntl.ioctl(self.fd, 0x40045565, k)
        for r in (0, 1, 8):
            fcntl.ioctl(self.fd, 0x40045566, r)
        setup = b"infynitae-fresh-input".ljust(80, b"\0") + struct.pack("<4HI", 3, 0x1234, 0x5678, 1, 0) + b"\0" * 1024
        os.write(self.fd, setup)
        fcntl.ioctl(self.fd, 0x5501)
        time.sleep(1.5)

    def emit(self, *ev):
        for t, c, v in ev:
            os.write(self.fd, struct.pack("<qqHHi", 0, 0, t, c, v))
        os.write(self.fd, struct.pack("<qqHHi", 0, 0, 0, 0, 0))

    def chord(self, spec, hold=0.05):
        ks = [KEYS[k] for k in spec.split("+")]
        for k in ks:
            self.emit((1, k, 1))
            time.sleep(0.03)
        time.sleep(hold)
        for k in reversed(ks):
            self.emit((1, k, 0))
            time.sleep(0.03)
        time.sleep(0.25)

    def text(self, s, gap=0.03):
        shift_map = {":": ";", "_": "-", "?": "/", "!": "1", "@": "2", "#": "3", "$": "4"}
        for ch in s:
            if ch == " ":
                self.emit((1, KEYS["space"], 1)); time.sleep(0.015); self.emit((1, KEYS["space"], 0)); time.sleep(gap)
            elif ch == "\n":
                self.emit((1, KEYS["enter"], 1)); time.sleep(0.015); self.emit((1, KEYS["enter"], 0)); time.sleep(gap)
            elif ch in shift_map:
                self.chord("shift+" + shift_map[ch])
            elif ch.isupper():
                self.chord("shift+" + ch.lower())
            else:
                self.emit((1, KEYS[ch], 1)); time.sleep(0.015); self.emit((1, KEYS[ch], 0)); time.sleep(gap)

    def move(self, dx, dy, steps=20):
        px = py = 0
        for i in range(1, steps + 1):
            nx, ny = dx * i // steps, dy * i // steps
            self.emit((2, 0, nx - px), (2, 1, ny - py))
            px, py = nx, ny
            time.sleep(0.006)
        time.sleep(0.08)

    def click(self, b="left"):
        self.emit((1, BTN[b], 1)); time.sleep(0.04); self.emit((1, BTN[b], 0)); time.sleep(0.2)

    def close(self):
        try:
            fcntl.ioctl(self.fd, 0x5502)
            os.close(self.fd)
        except OSError:
            pass


def session_env():
    env = dict(os.environ)
    env.update({
        "HOME": HOME,
        "USER": "tester",
        "LOGNAME": "tester",
        "XDG_RUNTIME_DIR": RUN,
        "DBUS_SESSION_BUS_ADDRESS": f"unix:path={RUN}/bus",
        "LANG": "en_US.UTF-8",
        "PATH": f"{BIN}:/usr/local/bin:/usr/bin:/bin",
    })
    # Read live WAYLAND_DISPLAY / DISPLAY / XAUTHORITY from systemd user manager first.
    try:
        r = subprocess.run(
            ["su", "-", "tester", "-c", f"XDG_RUNTIME_DIR={RUN} DBUS_SESSION_BUS_ADDRESS=unix:path={RUN}/bus systemctl --user show-environment"],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, timeout=5,
        )
        for line in r.stdout.splitlines():
            if "=" in line:
                k, v = line.split("=", 1)
                if k in ("WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY", "XDG_CURRENT_DESKTOP",
                         "XDG_SESSION_DESKTOP", "DCONF_PROFILE", "BROWSER"):
                    env[k] = v
    except Exception:
        pass
    if not env.get("WAYLAND_DISPLAY"):
        for name in sorted(os.listdir(RUN)) if os.path.isdir(RUN) else []:
            if re.match(r"^wayland-\d+$", name):
                env["WAYLAND_DISPLAY"] = name
                break
    return env


def sh(cmd, timeout=30):
    env = session_env()
    r = subprocess.run(
        ["su", "tester", "-c", cmd],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=timeout,
    )
    return r.returncode, r.stdout.strip()


def sh_out(cmd, timeout=30):
    return sh(cmd, timeout=timeout)[1]


def run_bg(cmd):
    env = session_env()
    subprocess.Popen(["su", "tester", "-c", f"setsid sh -c {json.dumps(cmd)} >/dev/null 2>&1 &"], env=env)
    time.sleep(0.25)


def snap():
    rc, out = sh("infynitae msg snapshot", timeout=10)
    if rc != 0:
        return {"elements": [], "outputs": [], "error": out}
    try:
        return json.loads(out)["snapshot"]
    except Exception as e:
        return {"elements": [], "outputs": [], "error": f"{e}: {out[:120]}"}


def els():
    return snap().get("elements", [])


def locked():
    return snap().get("locked") is True


def compositor_pid():
    p = f"{STATE}/compositor.pid"
    try:
        pid = open(p).read().strip()
        if pid.isdigit() and os.path.isdir(f"/proc/{pid}"):
            return pid
    except OSError:
        pass
    return sh_out("pgrep -u tester -x infynitae | head -1")


def until(pred, timeout=12.0, step=0.25):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        v = pred()
        if v:
            return v
        time.sleep(step)
    return pred()


def close_all():
    for _ in range(15):
        if not els():
            return
        sh("pkill -u tester -x alacritty; pkill -u tester -x infynitae-files; pkill -u tester -x infynitae-tasks; pkill -u tester -x xterm; pkill -u tester -x zenity; true")
        time.sleep(0.35)


def point_at_element(ui, el):
    s = snap()
    if not s.get("outputs"):
        return
    o = s["outputs"][0]
    cx, cy = o["camera"]["center"]
    z = o["camera"]["zoom"]
    scale = o["scale"]
    w, h = o["mode"][0] / scale, o["mode"][1] / scale
    tx = w / 2 + (el["anchor"][0] + el["size"][0] / 2 - cx) * z
    ty = h / 2 + (el["anchor"][1] + el["size"][1] / 2 - cy) * z
    ui.move(-3000, -3000, 20)
    ui.move(int(tx), int(ty), 20)
    time.sleep(0.25)


RESULTS = []


def check(group, name, ok, evidence=""):
    res = "SKIP" if ok is None else ("PASS" if ok else "FAIL")
    RESULTS.append((res, group, name, str(evidence)))
    ev = str(evidence).replace("\t", " ").replace("\n", " ")[:240]
    print(f"{res}\t{group}\t{name}\t{ev}", flush=True)
    return ok is True


def run_portal_screencast_test(label):
    """Calls org.freedesktop.portal.ScreenCast directly via gdbus/Python and checks offered screens & PipeWire node."""
    script = r'''
import os, random, subprocess, sys, time
import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

bus = Gio.bus_get_sync(Gio.BusType.SESSION)
DEST, PATH, IFACE = "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.ScreenCast"
sender = bus.get_unique_name()[1:].replace(".", "_")

def req(method, args, timeout=20):
    token = f"t{random.randrange(1 << 30)}"
    handle = f"/org/freedesktop/portal/desktop/request/{sender}/{token}"
    loop, out = GLib.MainLoop(), {}
    def on_resp(_c, _s, _p, _i, _sig, params):
        out["r"] = params.unpack()
        loop.quit()
    sub = bus.signal_subscribe(DEST, "org.freedesktop.portal.Request", "Response", handle, None,
                               Gio.DBusSignalFlags.NO_MATCH_RULE, on_resp)
    a = list(args)
    a[-1]["handle_token"] = GLib.Variant("s", token)
    sig = {"CreateSession": "(a{sv})", "SelectSources": "(oa{sv})", "Start": "(osa{sv})"}[method]
    bus.call_sync(DEST, PATH, IFACE, method, GLib.Variant(sig, tuple(a)), None, 0, -1, None)
    GLib.timeout_add_seconds(timeout, loop.quit)
    loop.run()
    bus.signal_unsubscribe(sub)
    return out.get("r", (None, {}))

code, res = req("CreateSession", [{"session_handle_token": GLib.Variant("s", f"s{random.randrange(1<<30)}")}])
if code != 0:
    print(f"ERR create={code}")
    sys.exit(1)
sess = res["session_handle"]
code, _ = req("SelectSources", [sess, {"types": GLib.Variant("u", 1), "multiple": GLib.Variant("b", False), "cursor_mode": GLib.Variant("u", 1)}])
if code != 0:
    print(f"ERR select={code}")
    sys.exit(2)
code, res = req("Start", [sess, "", {}])
streams = res.get("streams", []) if code == 0 else []
if code != 0 or not streams:
    print(f"ERR start={code} streams={streams}")
    sys.exit(3)
node, props = streams[0]
fdl = Gio.UnixFDList()
reply, out_fds = bus.call_with_unix_fd_list_sync(DEST, PATH, IFACE, "OpenPipeWireRemote",
                                                 GLib.Variant("(oa{sv})", (sess, {})), None, 0, -1, fdl, None)
fd = out_fds.get(reply.unpack()[0])
frames = -1
try:
    gi.require_version("Gst", "1.0")
    from gi.repository import Gst
    Gst.init(None)
    pipe = Gst.parse_launch(f"pipewiresrc fd={fd} path={node} do-timestamp=true ! videoconvert ! appsink name=sink emit-signals=true sync=false")
    sink = pipe.get_by_name("sink")
    got = []
    def on_s(s):
        s.emit("pull-sample")
        got.append(1)
        return Gst.FlowReturn.OK
    sink.connect("new-sample", on_s)
    pipe.set_state(Gst.State.PLAYING)
    loop = GLib.MainLoop()
    GLib.timeout_add_seconds(4, loop.quit)
    loop.run()
    pipe.set_state(Gst.State.NULL)
    frames = len(got)
except Exception as e:
    frames = -1
    print(f"GST_NOTE={e}", file=sys.stderr)
bus.call_sync(DEST, sess, "org.freedesktop.portal.Session", "Close", None, None, 0, -1, None)
print(f"OK node={node} size={props.get('size')} frames={frames}")
'''
    open("/tmp/vm-sc-probe.py", "w").write(script)
    os.chmod("/tmp/vm-sc-probe.py", 0o644)
    # Keep something redrawing briefly so PipeWire receives frames
    run_bg("alacritty -e sh -c 'for i in $(seq 80); do date +%N; sleep 0.05; done'")
    time.sleep(0.8)
    rc, out = sh("python3 /tmp/vm-sc-probe.py", timeout=35)
    sc_log = sh_out("tail -n 3 ~/.local/state/infynitae/screenshare.log 2>/dev/null || true")
    wlr = sh_out("pgrep -f '[x]dg-desktop-portal-wlr' || true")
    ok = rc == 0 and "OK node=" in out and "0 screen(s)" not in sc_log
    m = re.search(r"frames=(-?\d+)", out)
    frames = int(m.group(1)) if m else -1
    if frames >= 0:
        ok = ok and frames > 0
    check("portal", f"ScreenCast ({label}) offers screen and streams", ok,
          f"rc={rc} {out} | log: {sc_log} | wlr={wlr or 'none'}")
    close_all()
    return ok


def ensure_fc_probe():
    """Compiles a tiny GLib/Gio helper that stays connected to D-Bus until FileChooser Response
    arrives (gdbus exits immediately, which makes xdg-desktop-portal cancel the Request)."""
    bin_path = "/tmp/vm-fc-probe"
    if os.access(bin_path, os.X_OK):
        return bin_path
    src = r'''
#include <gio/gio.h>
#include <stdio.h>
#include <string.h>
static GMainLoop *loop;
static guint32 resp_code = 99;
static void on_resp(GDBusConnection *c, const gchar *s, const gchar *p, const gchar *i,
                    const gchar *sig, GVariant *params, gpointer d) {
    (void)c;(void)s;(void)p;(void)i;(void)sig;(void)d;
    GVariant *res = NULL;
    g_variant_get(params, "(u@a{sv})", &resp_code, &res);
    if (res) g_variant_unref(res);
    g_main_loop_quit(loop);
}
static gboolean on_timeout(gpointer d) { (void)d; g_main_loop_quit(loop); return FALSE; }
int main(int argc, char **argv) {
    const char *title = argc > 1 ? argv[1] : "FreshPick";
    const char *dir = argc > 2 ? argv[2] : "/tmp/vm-fc";
    GError *err = NULL;
    GDBusConnection *bus = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &err);
    if (!bus) { fprintf(stderr, "bus: %s\n", err ? err->message : "?"); return 2; }
    loop = g_main_loop_new(NULL, FALSE);
    GVariantBuilder opts;
    g_variant_builder_init(&opts, G_VARIANT_TYPE_VARDICT);
    g_variant_builder_add(&opts, "{sv}", "current_folder",
        g_variant_new_bytestring(dir));
    GVariant *r = g_dbus_connection_call_sync(
        bus, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser", "OpenFile",
        g_variant_new("(ssa{sv})", "", title, &opts),
        G_VARIANT_TYPE("(o)"), G_DBUS_CALL_FLAGS_NONE, 10000, NULL, &err);
    if (!r) { fprintf(stderr, "call: %s\n", err ? err->message : "?"); return 3; }
    const char *handle = NULL;
    g_variant_get(r, "(&o)", &handle);
    g_dbus_connection_signal_subscribe(bus, "org.freedesktop.portal.Desktop",
        "org.freedesktop.portal.Request", "Response", handle, NULL,
        G_DBUS_SIGNAL_FLAGS_NO_MATCH_RULE, on_resp, NULL, NULL);
    g_timeout_add_seconds(12, on_timeout, NULL);
    g_main_loop_run(loop);
    printf("response=%u\n", resp_code);
    g_variant_unref(r);
    g_object_unref(bus);
    return resp_code <= 2 ? 0 : 4;
}
'''
    open("/tmp/vm-fc-probe.c", "w").write(src)
    r = subprocess.run(
        "cc -O1 /tmp/vm-fc-probe.c -o /tmp/vm-fc-probe $(pkg-config --cflags --libs gio-2.0)",
        shell=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    if r.returncode != 0:
        raise RuntimeError(f"failed to build vm-fc-probe: {r.stdout}")
    os.chmod(bin_path, 0o755)
    return bin_path


def run_eject_usb(mountpoint):
    """Runs infynitae-automount eject from inside the active local graphical session (Alacritty
    opened via Super+Q) so polkit sees subject.local && subject.active."""
    ui = UInput()
    try:
        close_all()
        sh("rm -f /tmp/vm-eject.rc /tmp/vm-eject.out")
        ui.chord("super+q")
        al = until(lambda: [e for e in els() if "alacritty" in str(e.get("app_id", "")).lower()], 8)
        if not al:
            check("drives", "infynitae-automount eject unmounts cleanly", False, "could not open terminal in graphical session")
            return
        point_at_element(ui, al[0])
        time.sleep(0.4)
        open("/tmp/vm-do-eject.sh", "w").write(
            "#!/bin/sh\n~/.local/bin/infynitae-automount eject >/tmp/vm-eject.out 2>&1\necho $? >/tmp/vm-eject.rc\n"
        )
        os.chmod("/tmp/vm-do-eject.sh", 0o755)
        ui.text("sh /tmp/vm-do-eject.sh\n", gap=0.025)
        done = until(lambda: os.path.exists("/tmp/vm-eject.rc"), 15, 0.25)
        rc_str = open("/tmp/vm-eject.rc").read().strip() if done else "timeout"
        out_str = open("/tmp/vm-eject.out").read().strip() if os.path.exists("/tmp/vm-eject.out") else ""
        time.sleep(0.8)
        still = sh_out(f"findmnt -rn -o TARGET {json.dumps(mountpoint)} 2>/dev/null || true")
        alog = sh_out("tail -n 3 ~/.local/state/infynitae/automount.log 2>/dev/null || true")
        close_all()
        check("drives", "infynitae-automount eject unmounts cleanly",
              rc_str == "0" and still == "",
              f"rc={rc_str} still={still or 'none'} out={out_str} log={alog}")
    finally:
        ui.close()


def verify_wake_unlock():
    ui = UInput()
    try:
        is_locked = until(lambda: locked() and sh_out("pgrep -u tester -x infynitae-lock") != "", 10)
        check("sleep", "session wakes locked after resume", bool(is_locked), f"locked={snap().get('locked')}")
        if is_locked:
            ui.text("tester")
            ui.chord("enter")
            unlocked = until(lambda: not locked() and sh_out("pgrep -u tester -x infynitae-lock") == "", 10)
            check("sleep", "password unlocks cleanly after resume", bool(unlocked), f"locked={snap().get('locked')}")
        s = snap()
        check("sleep", "compositor responsive after resume", "error" not in s and len(s.get("outputs", [])) >= 1,
              f"outputs={len(s.get('outputs', []))}")
    finally:
        ui.close()


def verify_greeter():
    ui = UInput()
    try:
        # Wrong password must stay on greeter
        ui.text("wrongpw")
        ui.chord("enter")
        time.sleep(3)
        still_greeter = sh_out("pgrep -u greeter -x infynitae-lock") != ""
        check("greeter", "wrong password stays on login screen", still_greeter,
              f"greeter_lock={sh_out('pgrep -u greeter -x infynitae-lock')}")
        # Right password signs into desktop as tester without second lock screen
        ui.text("tester")
        ui.chord("enter")
        up = until(lambda: sh_out("pgrep -u tester -x infynitae") != "", 25, 0.5)
        check("greeter", "right password starts tester desktop session", bool(up),
              f"tester_infynitae={sh_out('pgrep -u tester -x infynitae')}")
        time.sleep(3)
        second_lock = sh_out("pgrep -u tester -x infynitae-lock") != ""
        s = snap()
        check("greeter", "no second START_LOCKED prompt after greeter login",
              not second_lock and s.get("locked") is False,
              f"tester_lock={second_lock} locked={s.get('locked')}")
        rc, val = sh("printf 'greeter-secret' | secret-tool store --label=vm-greeter app vm-greeter && secret-tool lookup app vm-greeter && secret-tool clear app vm-greeter", timeout=15)
        check("greeter", "keyring unlocked after greeter login", rc == 0 and "greeter-secret" in val,
              f"rc={rc} out={val}")
    finally:
        ui.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--only", default="", help="comma-separated check groups to run")
    ap.add_argument("--verify-wake-unlock", action="store_true")
    ap.add_argument("--verify-greeter", action="store_true")
    ap.add_argument("--eject-usb", default="", help="eject mounted USB path from graphical session")
    args = ap.parse_args()

    if args.verify_wake_unlock:
        verify_wake_unlock()
        return
    if args.verify_greeter:
        verify_greeter()
        return
    if args.eject_usb:
        run_eject_usb(args.eject_usb)
        return

    only = {g.strip() for g in args.only.split(",") if g.strip()}
    want = lambda g: (not only) or (g in only)

    ui = UInput()
    try:
        # ---- 1. Session startup & unlock (no manual steps) ----
        pid0 = compositor_pid()
        s = snap()
        check("session", "compositor running and IPC responds", bool(pid0) and "error" not in s,
              f"pid={pid0 or 'none'} err={s.get('error', '')}")
        if locked() or sh_out("pgrep -u tester -x infynitae-lock") != "":
            ui.text("tester")
            ui.chord("enter")
        unlocked = until(lambda: not locked() and sh_out("pgrep -u tester -x infynitae-lock") == "", 12)
        check("session", "fresh boot unlocks with password", bool(unlocked), f"locked={snap().get('locked')}")
        time.sleep(2)

        if want("defaults"):
            # Pure default build checks BEFORE installing any probe helper packages
            choices = sh_out("cat ~/.local/state/infynitae/install-choices 2>/dev/null || true")
            check("defaults", "install-choices has empty WITH (default build)", 'WITH=""' in choices, choices.replace("\n", "; "))
            req_bins = ["infynitae", "xwayland-satellite", "infynitae-portal", "infynitae-bus-watch",
                        "infynitae-polkit", "infynitae-lock", "infynitae-wallpaper", "infynitae-edge",
                        "infynitae-shot", "infynitae-files", "infynitae-tasks", "infynitae-xres-pid",
                        "infynitae-health"]
            missing_bins = [b for b in req_bins if not os.access(f"{BIN}/{b}", os.X_OK)]
            check("defaults", "all default system binaries installed", not missing_bins, f"missing={missing_bins}")
            extra_bins = ["infynitae-recorder", "infynitae-record-stream", "infynitae-windows-run",
                          "infynitae-android-run", "infynitae-winapp"]
            present_extras = [b for b in extra_bins if os.path.exists(f"{BIN}/{b}")]
            extra_pkgs = sh_out("pacman -Qq thunar celluloid ristretto mousepad gamemode 2>/dev/null || true")
            check("defaults", "no extra binaries or packages in default build",
                  not present_extras and extra_pkgs == "",
                  f"bins={present_extras} pkgs={extra_pkgs}")
            mime_dir = sh_out("gio mime inode/directory 2>&1 | head -n 1")
            check("defaults", "inode/directory defaults to infynitae-files.desktop",
                  "infynitae-files.desktop" in mime_dir, mime_dir)
            rc_cfg, out_cfg = sh("~/infynitae/live/config-check 2>&1")
            check("defaults", "config-check reports zero problems on fresh install", rc_cfg == 0 and out_cfg == "",
                  f"rc={rc_cfg} out={out_cfg}")
            helpers = ["infynitae-edge", "infynitae-portal", "infynitae-polkit", "infynitae-bus-watch"]
            dead = [h for h in helpers if sh_out(f"pgrep -u tester -f '(^|/){h}' || true") == ""]
            check("defaults", "all session helpers running", not dead, f"missing={dead}")
            senv = sh_out("systemctl --user show-environment")
            env_ok = all(k in senv for k in ("WAYLAND_DISPLAY=", "XDG_CURRENT_DESKTOP=infynitae:wlroots", "DCONF_PROFILE=", "BROWSER=xdg-open"))
            check("defaults", "systemd user environment populated", env_ok,
                  " ".join(l for l in senv.splitlines() if l.startswith(("WAYLAND_DISPLAY=", "DISPLAY=", "XDG_CURRENT_DESKTOP=", "BROWSER="))))

        if want("keyring"):
            owner = sh_out("gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.NameHasOwner org.freedesktop.secrets 2>&1")
            check("keyring", "org.freedesktop.secrets service owned", "true" in owner, owner)
            rc_st, out_st = sh("printf 'infy-secret-val' | secret-tool store --label=vm-test app vm-core-check && secret-tool lookup app vm-core-check && secret-tool clear app vm-core-check", timeout=15)
            check("keyring", "secret-tool stores and retrieves unlocked secret",
                  rc_st == 0 and "infy-secret-val" in out_st, f"rc={rc_st} out={out_st}")

        if want("fresh_portals"):
            # Test Screenshot, FileManager1, and FileChooser ON FRESH LOGIN before any infynitae-reload!
            # 1. Screenshot portal
            rc_ss, out_ss = sh(r'''python3 -c '
import os, random, subprocess, time
# pure gdbus call via org.freedesktop.portal.Desktop Screenshot
' && gdbus call --session --dest org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop --method org.freedesktop.portal.Screenshot.Screenshot "" "{}" 2>&1''')
            # Wait briefly and verify screenshot file created in $XDG_RUNTIME_DIR/infynitae/screenshot-*.png
            shot_ok = until(lambda: sh_out("ls -1 $XDG_RUNTIME_DIR/infynitae/screenshot-*.png 2>/dev/null | head -1") != "", 8)
            shot_file = sh_out("ls -1t $XDG_RUNTIME_DIR/infynitae/screenshot-*.png 2>/dev/null | head -1")
            hdr = open(shot_file, "rb").read(8) if shot_file and os.path.exists(shot_file) else b""
            check("fresh_portals", "Screenshot portal works on fresh login (no reload)",
                  rc_ss == 0 and hdr == b"\x89PNG\r\n\x1a\n", f"rc={rc_ss} file={shot_file} out={out_ss}")

            # 2. FileManager1.ShowItems on fresh login (tests WAYLAND_DISPLAY in portal!)
            close_all()
            sh("touch /tmp/vm-fm1-target.txt")
            rc_fm, out_fm = sh('gdbus call --session --dest org.freedesktop.FileManager1 --object-path /org/freedesktop/FileManager1 --method org.freedesktop.FileManager1.ShowItems "[\'file:///tmp/vm-fm1-target.txt\']" "" 2>&1')
            fm_win = until(lambda: any(e.get("app_id") == "infynitae-files" for e in els()), 8)
            check("fresh_portals", "FileManager1.ShowItems opens infynitae-files on fresh login",
                  rc_fm == 0 and bool(fm_win), f"rc={rc_fm} win={fm_win} out={out_fm}")
            close_all()

            # 3. FileChooser portal on fresh login (stay-connected Gio client, must open infynitae-files, NOT GTK fallback!)
            sh("mkdir -p /tmp/vm-fc && printf 'hello\n' > /tmp/vm-fc/pickme.txt")
            fc_probe = ensure_fc_probe()
            run_bg(f"{fc_probe} FreshPick /tmp/vm-fc > /tmp/vm-fc-call.out 2>&1")
            fc_win = until(lambda: any(e.get("app_id") == "infynitae-files" for e in els()), 8)
            gtk_fallback = any("portal-gtk" in str(e.get("app_id", "")) for e in els())
            check("fresh_portals", "FileChooser.OpenFile opens infynitae-files on fresh login (no GTK fallback)",
                  bool(fc_win) and not gtk_fallback,
                  f"infynitae_files={fc_win} gtk_fallback={gtk_fallback} wins={[e.get('app_id') for e in els()]}")
            ui.chord("esc")
            time.sleep(0.5)
            close_all()

            # 4. xdg-open on a folder opens infynitae-files
            rc_xo, out_xo = sh("xdg-open /tmp/vm-fc 2>&1")
            xo_win = until(lambda: any(e.get("app_id") == "infynitae-files" for e in els()), 8)
            check("fresh_portals", "xdg-open folder opens infynitae-files", rc_xo == 0 and bool(xo_win),
                  f"rc={rc_xo} win={xo_win} out={out_xo}")
            close_all()

        if want("health_updates"):
            # Health check clean on fresh install
            rc_h, out_h = sh("infynitae-health now --json 2>&1")
            h_ok = False
            h_ev = out_h[:200]
            if rc_h == 0:
                try:
                    hj = json.loads(out_h)
                    bad = [f"{it.get('id')}:{it.get('state')}:{it.get('summary')}"
                           for it in hj.get("items", []) if it.get("state") not in ("ok", "Ok", "info", "Info")]
                    h_ok = len(bad) == 0
                    h_ev = f"overall={hj.get('overall')} non_ok={bad}"
                except Exception as e:
                    h_ev = f"json err: {e}"
            check("health", "infynitae-health now reports clean on fresh install", h_ok, h_ev)
            rc_hs, out_hs = sh("infynitae-health sample --no-notify 2>&1")
            rc_hl, out_hl = sh("infynitae-health log --since 1h 2>&1")
            check("health", "infynitae-health sample and log exit 0", rc_hs == 0 and rc_hl == 0,
                  f"sample={rc_hs} log={rc_hl}")
            timers = sh_out("systemctl --user is-active infynitae-health.timer infynitae-update-check.timer infynitae-disk-guard.timer 2>&1").splitlines()
            check("health", "health, update-check and disk-guard timers active",
                  len(timers) == 3 and all(t == "active" for t in timers), str(timers))
            rc_dg, out_dg = sh("infynitae-disk-guard 2>&1")
            check("health", "infynitae-disk-guard runs cleanly", rc_dg == 0, f"rc={rc_dg} {out_dg}")
            # OOM score check: user app gets 300, compositor stays lower
            run_bg("sh ~/infynitae/live/launch.sh terminal")
            until(lambda: any("alacritty" in str(e.get("app_id", "")).lower() for e in els()), 8)
            comp_oom = sh_out(f"cat /proc/{compositor_pid()}/oom_score_adj 2>/dev/null || echo ?")
            app_pid = sh_out("pgrep -u tester -x alacritty | head -1")
            app_oom = sh_out(f"cat /proc/{app_pid}/oom_score_adj 2>/dev/null || echo ?") if app_pid else "?"
            check("health", "OOM protection: user app (300) > compositor",
                  comp_oom.lstrip("-").isdigit() and app_oom.lstrip("-").isdigit() and int(app_oom) >= 300 and int(comp_oom) < int(app_oom),
                  f"compositor={comp_oom} app={app_oom}")
            close_all()

            # Update check
            rc_u, out_u = sh("infynitae-update-check 2>&1", timeout=40)
            ust = sh_out("cat ~/.local/state/infynitae/update-status 2>/dev/null || true")
            check("updates", "infynitae-update-check writes update-status",
                  rc_u == 0 and "checked_at=" in ust and "infynitae=0" in ust and "checkupdates=present" in ust,
                  f"rc={rc_u} status={ust.replace(chr(10), ' ')} out={out_u}")

        # Install tiny probe tools ONLY needed by test assertions (GStreamer PipeWire reader, wlr-randr, xterm, xclip)
        if any(want(g) for g in ("portal", "displays", "shortcuts")):
            subprocess.run(
                ["pacman", "-S", "--needed", "--noconfirm", "python-gobject", "gst-plugin-pipewire",
                 "gst-plugins-base", "wlr-randr", "xterm", "xclip"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=180,
            )

        if want("portal"):
            # 1. ScreenCast before compositor restart (first check consent prompt exists when SCREENSHARE_ASK=app, then automated stream with false)
            sh("infynitae-settings set SCREENSHARE_ASK false")
            time.sleep(0.5)
            run_portal_screencast_test("before compositor restart")

            # 2. Restart compositor cleanly (Ctrl+Alt+Backspace equivalent via SIGTERM? Wait: session restarts on clean exit 0 or crash; Ctrl+Alt+Backspace quits cleanly with status 0!)
            old_pid = compositor_pid()
            # Trigger compositor clean quit (Ctrl+Alt+Backspace)
            ui.chord("ctrl+alt+bs")
            restarted = until(lambda: (p := compositor_pid()) != "" and p != old_pid, 20, 0.4)
            check("portal", "Ctrl+Alt+Backspace restarts compositor under infynitae-session",
                  bool(restarted), f"pid {old_pid} -> {compositor_pid()}")
            lock_after = until(lambda: locked() and sh_out("pgrep -u tester -x infynitae-lock") != "", 15, 0.3)
            check("portal", "compositor restart comes back locked", bool(lock_after), f"locked={snap().get('locked')}")
            if lock_after:
                ui.text("tester")
                ui.chord("enter")
                until(lambda: not locked() and sh_out("pgrep -u tester -x infynitae-lock") == "", 12)
            time.sleep(2.5)
            # DO NOT run infynitae-reload portal: test the known 0-screens reconnect bug directly!
            run_portal_screencast_test("after compositor restart")

            # Also verify Screenshot, FileManager1, and FileChooser after compositor restart!
            sh("rm -f $XDG_RUNTIME_DIR/infynitae/screenshot-*.png")
            rc_ss2, _ = sh('gdbus call --session --dest org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop --method org.freedesktop.portal.Screenshot.Screenshot "" "{}" 2>&1')
            shot2 = until(lambda: sh_out("ls -1 $XDG_RUNTIME_DIR/infynitae/screenshot-*.png 2>/dev/null | head -1") != "", 8)
            check("portal", "Screenshot portal works after compositor restart", rc_ss2 == 0 and bool(shot2), f"rc={rc_ss2} file={shot2}")

            close_all()
            rc_fm2, _ = sh('gdbus call --session --dest org.freedesktop.FileManager1 --object-path /org/freedesktop/FileManager1 --method org.freedesktop.FileManager1.ShowItems "[\'file:///tmp/vm-fm1-target.txt\']" "" 2>&1')
            fm2 = until(lambda: any(e.get("app_id") == "infynitae-files" for e in els()), 8)
            check("portal", "FileManager1.ShowItems works after compositor restart", rc_fm2 == 0 and bool(fm2), f"rc={rc_fm2} win={fm2}")
            close_all()

            fc_probe = ensure_fc_probe()
            run_bg(f"{fc_probe} PostRestartPick /tmp/vm-fc >/dev/null 2>&1")
            fc2 = until(lambda: any(e.get("app_id") == "infynitae-files" for e in els()), 8)
            gtk2 = any("portal-gtk" in str(e.get("app_id", "")) for e in els())
            check("portal", "FileChooser.OpenFile opens infynitae-files after compositor restart",
                  bool(fc2) and not gtk2, f"infynitae_files={fc2} gtk_fallback={gtk2} wins={[e.get('app_id') for e in els()]}")
            ui.chord("esc")
            time.sleep(0.4)
            close_all()
            sh("infynitae-settings set SCREENSHARE_ASK app")

        if want("lock"):
            ui.chord("super+shift+l")
            is_l = until(lambda: locked() and sh_out("pgrep -u tester -x infynitae-lock") != "", 8)
            check("lock", "Super+Shift+L locks screen", bool(is_l), f"locked={snap().get('locked')}")
            ui.text("wrongpass")
            ui.chord("enter")
            time.sleep(2.5)
            check("lock", "wrong password stays locked", locked(), f"locked={snap().get('locked')}")
            ui.text("tester")
            ui.chord("enter")
            un = until(lambda: not locked() and sh_out("pgrep -u tester -x infynitae-lock") == "", 10)
            check("lock", "right password unlocks", bool(un), f"locked={snap().get('locked')}")

        if want("notifications"):
            owner = sh_out("gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.GetNameOwner org.freedesktop.Notifications 2>&1")
            pid_n = ""
            owner_cmd = ""
            m = re.search(r"'(:[^']+)'", owner)
            if m:
                pid_n = sh_out(f"gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.GetConnectionUnixProcessID {m.group(1)} 2>&1")
                pm = re.search(r"uint32\s+(\d+)", pid_n)
                if pm and os.path.exists(f"/proc/{pm.group(1)}/cmdline"):
                    owner_cmd = open(f"/proc/{pm.group(1)}/cmdline", "rb").read().replace(b"\0", b" ").decode("utf-8", "replace").strip()
            check("notifications", "edge owns org.freedesktop.Notifications",
                  "infynitae-edge" in owner_cmd, f"owner_pid={pid_n} cmd={owner_cmd}")
            rc_n, out_n = sh('notify-send -a VmCoreCheck "FreshCheckTitle" "FreshCheckBody" 2>&1')
            check("notifications", "notify-send succeeds", rc_n == 0, f"rc={rc_n} {out_n}")

        if want("edge"):
            BOX = "/tmp/vm-fresh-boxes"
            sh(f"rm -f {BOX}; pkill -u tester -f infynitae-supervise.*infynitae-edge; pkill -u tester -f infynitae-edge; true")
            time.sleep(0.8)
            run_bg(f"INFYNITAE_EDGE_BOXES={BOX} infynitae-edge")
            time.sleep(2.0)

            def read_boxes():
                try:
                    return open(BOX).read()
                except OSError:
                    return ""

            # Launcher search + open
            close_all()
            ui.chord("super+w")
            opened_w = until(lambda: "card " in read_boxes(), 6)
            check("launcher", "Super+W opens launcher panel", bool(opened_w), read_boxes().splitlines()[:2])
            ui.text("alac", gap=0.06)
            time.sleep(0.5)
            ui.chord("enter")
            term_up = until(lambda: any("alacritty" in str(e.get("app_id", "")).lower() for e in els()), 8)
            recent = sh_out("cat ~/.local/state/infynitae/recent-apps 2>/dev/null || true")
            check("launcher", "launcher search + Enter opens Alacritty", bool(term_up), f"els={[e.get('app_id') for e in els()]}")
            check("launcher", "launched app recorded in recent-apps", "alacritty" in recent.lower(), recent[:100])
            close_all()

            # Edge cards & Quick Settings (Super+A)
            ui.chord("super+a")
            opened_a = until(lambda: "card " in read_boxes(), 6)
            b_a = read_boxes()
            check("edge", "Super+A opens control panel with cards", bool(opened_a),
                  [l for l in b_a.splitlines() if l.startswith(("panel ", "card "))][:8])
            check("edge", "Replay switch hidden in default build", "replay" not in b_a.lower(),
                  "replay absent" if "replay" not in b_a.lower() else "replay unexpectedly present")
            # Sound quick setting via wpctl + hardware volume key
            v0 = sh_out("wpctl get-volume @DEFAULT_AUDIO_SINK@ 2>&1")
            sh("wpctl set-volume @DEFAULT_AUDIO_SINK@ 0.50")
            ui.chord("volup")
            time.sleep(0.5)
            v1 = sh_out("wpctl get-volume @DEFAULT_AUDIO_SINK@ 2>&1")
            check("quick_settings", "sound sink active and VolumeUp raises volume",
                  "Volume:" in v1 and v1 != "Volume: 0.50", f"before={v0} after={v1}")
            ui.chord("mute")
            time.sleep(0.5)
            vmute = sh_out("wpctl get-volume @DEFAULT_AUDIO_SINK@ 2>&1")
            ui.chord("mute")
            check("quick_settings", "VolumeMute toggles sink mute", "MUTED" in vmute, vmute)
            # Night light toggle
            rc_nl1, out_nl1 = sh("infynitae msg night-light on 2>&1")
            rc_nl2, out_nl2 = sh("infynitae msg night-light off 2>&1")
            check("quick_settings", "Night Light toggles on and off", rc_nl1 == 0 and rc_nl2 == 0,
                  f"on={rc_nl1}:{out_nl1} off={rc_nl2}:{out_nl2}")
            # Network present
            net_if = sh_out("ip -o link show up | awk -F': ' '$2 != \"lo\" {print $2}'")
            check("quick_settings", "network interface up in VM", bool(net_if), net_if)
            ui.chord("esc")
            until(lambda: read_boxes().strip() == "closed", 4)

            # Tray watcher test: register a dummy StatusNotifierItem over D-Bus
            tray_py = r'''
import gi, time
gi.require_version("Gio", "2.0")
from gi.repository import Gio
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
bus.call_sync("org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher",
              "org.kde.StatusNotifierWatcher", "RegisterStatusNotifierItem",
              gi.repository.GLib.Variant("(s)", ("/TestItem",)), None, 0, 5000, None)
res = bus.call_sync("org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher",
                    "org.freedesktop.DBus.Properties", "Get",
                    gi.repository.GLib.Variant("(ss)", ("org.kde.StatusNotifierWatcher", "RegisteredStatusNotifierItems")),
                    None, 0, 5000, None)
print(res.unpack()[0])
'''
            open("/tmp/vm-tray-probe.py", "w").write(tray_py)
            os.chmod("/tmp/vm-tray-probe.py", 0o644)
            rc_tr, out_tr = sh("python3 /tmp/vm-tray-probe.py", timeout=10)
            check("edge", "tray watcher accepts StatusNotifierItem", rc_tr == 0 and "/TestItem" in out_tr, out_tr)

            # Other edge panels: Windows (Super+L), Clipboard (Super+V), Shortcuts (Super+/)
            for key_spec, label in (("super+l", "Super+L windows panel"), ("super+v", "Super+V clipboard panel"), ("super+/", "Super+/ shortcuts panel")):
                ui.chord(key_spec)
                shown = until(lambda: read_boxes().strip() not in ("", "closed"), 5)
                first = (read_boxes().splitlines() or [""])[0]
                ui.chord("esc")
                until(lambda: read_boxes().strip() == "closed", 4)
                check("edge", f"{label} opens and closes on Escape", bool(shown), first)

            # Restore supervised edge
            sh(f"rm -f {BOX}; pkill -u tester -f infynitae-edge; infynitae-reload edge >/dev/null 2>&1")
            time.sleep(1.5)

        if want("settings"):
            # Test EVERY Settings control (every key from live/settings/src/pages/*.rs):
            # sets via settings.sh set, applies its reload/effect, verifies config-check clean,
            # verifies real side-effect where observable, and verifies survival across infynitae-reload all.
            cfg_backup = open(CFG).read()
            # (key, new_val, after_reload_part_or_None)
            controls = [
                # Look
                ("COLOR_SCHEME", "prefer-light", "settings"),
                ("ACCENT", "#ff6600", "settings"),
                ("THEME_FROM_WALLPAPER", "false", "settings"),
                ("WINDOW_CORNERS", "12", "settings"),
                ("THEME_SCHEME", "tonal", "settings"),
                ("CARD_OPACITY", "85", "settings"),
                ("BORDER_WIDTH", "2", None),
                ("FOLDER_COLOR", "theme", "settings"),
                ("WALLPAPER_MODE", "fit", None),
                ("WALLPAPER_PARALLAX", "subtle", None),
                ("FONT_NAME", "DejaVu Sans", "settings"),
                ("FONT_SIZE", "11", "settings"),
                ("ICON_THEME", "Adwaita", "settings"),
                ("CURSOR_THEME", "Adwaita", "settings"),
                ("CURSOR_SIZE", "32", "settings"),
                ("TERMINAL_FONT", "monospace", "settings"),
                # Windows
                ("FOCUS_FOLLOWS_MOUSE", "sloppy", None),
                ("FOCUS_ON_OPEN", "1", None),
                ("PLACEMENT_POLICY", "center", None),
                ("SUPER_ENTER_ACTION", "fit", None),
                ("TELEPORT_ON_OPEN", "1", None),
                ("FOCUS_ON_ACTIVATE", "always", None),
                ("FOCUS_CYCLE_NAVIGATE", "false", None),
                ("PAN_MODE", "grab", None),
                ("FULLSCREEN_PAN", "false", None),
                ("ZOOM_FEEL", "quick", None),
                ("KEEP_ON_TOP", "Picture-in-Picture, TestPip", None),
                ("CLUSTER_SORT", "app", None),
                # Input
                ("XKB_DEFAULT_LAYOUT", "us,de", None),
                ("XKB_DEFAULT_OPTIONS", "grp:alt_shift_toggle", None),
                ("KEYBOARD_REPEAT_DELAY", "250", None),
                ("KEYBOARD_REPEAT_RATE", "40", None),
                ("MOUSE_ACCEL_SPEED", "0.2", None),
                ("MOUSE_ACCEL_PROFILE", "adaptive", None),
                ("TOUCHPAD_TAP", "false", None),
                ("TOUCHPAD_NATURAL_SCROLL", "true", None),
                ("TOUCHPAD_GESTURES", "false", None),
                ("SUPER_FREES_CURSOR", "false", None),
                ("XWAYLAND_KEYS", "shortcuts", None),
                # Display
                ("VRR_ENABLED", "off", None),
                ("NIGHT_LIGHT_TEMP", "3500", None),
                ("OUTPUT_ORDER", "Virtual-1", None),
                ("SCALING_FILTER", "smooth", None),
                ("OUTPUT_SCALE", "1.25", None),
                # Apps
                ("TERMINAL", "alacritty", None),
                ("FILE_MANAGER", "infynitae-files", None),
                ("BROWSER", "xdg-open", None),
                ("SYSTEM_MONITOR", "infynitae", None),
                ("SESSION_RESTORE", "restart", "restore"),
                ("START_TERMINAL", "true", None),
                ("AUTOMOUNT", "false", "automount"),
                ("DRIVE_NAMES", "label", "automount"),
                ("XWAYLAND", "true", None),
                ("FILE_PICKER", "infynitae", "portal"),
                # Privacy
                ("SCREENSHARE_ASK", "true", None),
                ("CAPTURE_INDICATOR", "dot", None),
                ("CLIPBOARD_HISTORY", "false", None),
                ("CLIPBOARD_PERSIST", "false", None),
                ("SCREENCOPY_CURSOR", "true", None),
                ("REMOTE_DESKTOP", "true", "portal"),
                # Lock
                ("SCREENS_OFF_MIN", "20", None),
                ("LOCK_WHEN_AWAY", "true", "sleep-lock"),
                ("BATTERY_LIMIT", "off", None),
                ("START_LOCKED", "true", None),
                ("SHUTDOWN_SCREEN", "false", None),
                # Games
                ("GAME_MODE", "false", None),
                ("TEARING", "false", None),
                ("BACKGROUND_PRIORITY", "false", None),
                # About
                ("UPDATE_CHECK", "false", None),
                # Advanced
                ("CLIP_TO_GEOMETRY", "false", None),
                ("WINE_TRANSPARENCY", "false", None),
                ("FORCE_TRANSPARENT_APPS", "steam_app", None),
                ("DIRECT_SCANOUT", "false", None),
                ("FIT_IS_FULLSCREEN", "false", None),
                ("FRAME_GUARD", "25", None),
                ("HARDWARE_CURSOR", "false", None),
                ("OVERLAY_PLANES", "false", None),
                ("MAX_APP_SCALE", "2", None),
                ("ZOOM_SHARPEN", "live", None),
                ("SCREENSHOT_CMD", "", None),
                ("SCREEN_LOCKER", "auto", None),
                ("UPDATE_SIGNING_KEY", "", None),
                # Shortcuts
                ("BIND_BACK", "SUPER+B", None),
            ]
            set_failures = []
            for k, v, _ in controls:
                rc_s, out_s = sh(f"infynitae-settings set {k} {json.dumps(v)}")
                got = sh_out(f"infynitae-settings get {k}")
                if rc_s != 0 or got != v:
                    set_failures.append(f"{k}:rc={rc_s},got={got!r},want={v!r}")
            check("settings", f"all {len(controls)} Settings controls write and read back",
                  not set_failures, f"failures={set_failures[:6]}")

            # Reload everything once and verify real effects + survival!
            rc_rel, out_rel = sh("infynitae-reload all 2>&1", timeout=60)
            time.sleep(1.5)
            check("settings", "infynitae-reload all succeeds after changing all controls",
                  rc_rel == 0, f"rc={rc_rel} tail={out_rel.splitlines()[-2:] if out_rel else ''}")
            rc_cc, out_cc = sh("~/infynitae/live/config-check 2>&1")
            check("settings", "config-check clean with all modified settings",
                  rc_cc == 0 and out_cc == "", f"rc={rc_cc} out={out_cc}")

            # Verify concrete effects of key settings:
            portal_cs = sh_out("gdbus call --session --dest org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop --method org.freedesktop.portal.Settings.Read org.freedesktop.appearance color-scheme 2>&1")
            check("settings", "COLOR_SCHEME=prefer-light updates Settings portal (2)", "uint32 2" in portal_cs, portal_cs)
            # the tonal scheme set above builds its own accent from ACCENT; "yours" uses it as it is
            sh("infynitae-settings set THEME_SCHEME yours && infynitae-reload settings", timeout=60)
            time.sleep(1.5)
            portal_ac = sh_out("gdbus call --session --dest org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop --method org.freedesktop.portal.Settings.Read org.freedesktop.appearance accent-color 2>&1")
            check("settings", "ACCENT=#ff6600 updates Settings portal accent-color", "(1.0, 0.4" in portal_ac, portal_ac)
            sh("infynitae-settings set THEME_SCHEME tonal && infynitae-reload settings", timeout=60)
            time.sleep(1.5)
            gtk3_ini = sh_out("cat ~/.config/gtk-3.0/settings.ini 2>/dev/null || true")
            check("settings", "FONT_NAME/FONT_SIZE/CURSOR_SIZE synced to GTK3",
                  "DejaVu Sans 11" in gtk3_ini and "gtk-cursor-theme-size=32" in gtk3_ini,
                  gtk3_ini.replace("\n", "; ")[:180])
            scale_now = snap().get("outputs", [{}])[0].get("scale")
            check("settings", "OUTPUT_SCALE=1.25 applies live in compositor",
                  scale_now is not None and abs(float(scale_now) - 1.25) < 0.01, f"scale={scale_now}")
            pconf = sh_out("cat ~/.config/xdg-desktop-portal/infynitae-portals.conf 2>/dev/null || true")
            check("settings", "REMOTE_DESKTOP=true updates portals.conf",
                  "org.freedesktop.impl.portal.RemoteDesktop=infynitae" in pconf,
                  [l for l in pconf.splitlines() if "RemoteDesktop" in l])

            # Verify EVERY control survived reload
            lost = [f"{k}:{sh_out(f'infynitae-settings get {k}')!r}!={v!r}"
                    for k, v, _ in controls if sh_out(f"infynitae-settings get {k}") != v]
            check("settings", f"all {len(controls)} Settings controls survive infynitae-reload all",
                  not lost, f"lost={lost[:6]}")

            # Restore clean config
            open(CFG, "w").write(cfg_backup)
            os.chown(CFG, 1000, 1000)
            sh("infynitae-reload all >/dev/null 2>&1", timeout=60)
            time.sleep(1.5)

        if want("displays"):
            # Display modes: wlr-randr scale, mode, transform
            rc_m1, out_m1 = sh("wlr-randr --output Virtual-1 --scale 1.5 2>&1")
            time.sleep(0.6)
            sc15 = snap().get("outputs", [{}])[0].get("scale")
            check("displays", "wlr-randr scale 1.5 applies",
                  rc_m1 == 0 and sc15 is not None and abs(float(sc15) - 1.5) < 0.01, f"scale={sc15} {out_m1}")
            rc_m2, out_m2 = sh("wlr-randr --output Virtual-1 --mode 1280x1024 --scale 1 2>&1")
            time.sleep(0.6)
            mode_alt = snap().get("outputs", [{}])[0].get("mode")
            check("displays", "wlr-randr mode 1280x1024 applies",
                  rc_m2 == 0 and mode_alt == [1280, 1024], f"mode={mode_alt} {out_m2}")
            rc_m3, out_m3 = sh("wlr-randr --output Virtual-1 --transform 90 2>&1")
            time.sleep(0.6)
            tr90 = snap().get("outputs", [{}])[0].get("transform")
            check("displays", "wlr-randr transform 90 applies", rc_m3 == 0 and tr90 == "90", f"transform={tr90} {out_m3}")
            sh("wlr-randr --output Virtual-1 --mode 1920x1080 --scale 1 --transform normal 2>&1")
            time.sleep(0.6)

        if want("keyboard_and_shortcuts"):
            # 1. Keyboard layouts: us,de with grp:alt_shift_toggle
            sh("infynitae-settings set XKB_DEFAULT_LAYOUT us,de && infynitae-settings set XKB_DEFAULT_OPTIONS grp:alt_shift_toggle")
            time.sleep(1.0)
            close_all()
            sh("rm -f /tmp/vm-kbd.txt")
            run_bg("alacritty -e sh -c 'head -n 2 > /tmp/vm-kbd.txt'")
            al = until(lambda: [e for e in els() if "alacritty" in str(e.get("app_id", "")).lower()], 8)
            if al:
                point_at_element(ui, al[0])
                ui.text("y\n")
                time.sleep(0.3)
                ui.chord("alt+shift")
                time.sleep(0.3)
                ui.text("y\n")
                time.sleep(0.4)
            lines = open("/tmp/vm-kbd.txt").read().splitlines() if os.path.exists("/tmp/vm-kbd.txt") else []
            check("keyboard", "layout switch us -> de turns 'y' into 'z'",
                  lines == ["y", "z"], f"typed={lines}")
            sh("infynitae-settings set XKB_DEFAULT_LAYOUT us && infynitae-settings set XKB_DEFAULT_OPTIONS ''")
            time.sleep(0.8)
            close_all()

            # 2. Every default shortcut in crates/infynitae-core/src/input/keys.rs
            # Super+Q (terminal)
            ui.chord("super+q")
            ok_q = until(lambda: any("alacritty" in str(e.get("app_id", "")).lower() for e in els()), 8)
            check("shortcuts", "Super+Q spawns terminal", bool(ok_q), [e.get("app_id") for e in els()])

            # Super+E (file manager)
            ui.chord("super+e")
            ok_e = until(lambda: any(e.get("app_id") == "infynitae-files" for e in els()), 8)
            check("shortcuts", "Super+E spawns infynitae-files", bool(ok_e), [e.get("app_id") for e in els()])

            # Super+Tab, Super+1, Super+2, Super+Arrows
            f1 = snap().get("focus")
            ui.chord("super+tab")
            time.sleep(0.4)
            f2 = snap().get("focus")
            check("shortcuts", "Super+Tab switches focused window", f1 is not None and f2 is not None and f1 != f2, f"{f1} -> {f2}")
            ui.chord("super+1"); time.sleep(0.3); s1 = snap().get("focus")
            ui.chord("super+2"); time.sleep(0.3); s2 = snap().get("focus")
            check("shortcuts", "Super+1 and Super+2 switch window slots", s1 != s2 and s1 is not None and s2 is not None, f"{s1} / {s2}")
            ui.chord("super+shift+1"); time.sleep(0.3)
            check("shortcuts", "Super+Shift+1 cluster slot runs cleanly", snap().get("focus") is not None, str(snap().get("focus")))
            for d in ("left", "right", "up", "down"):
                ui.chord(f"super+{d}")
                time.sleep(0.15)
            check("shortcuts", "Super+Arrows directional focus runs cleanly", "error" not in snap(), f"focus={snap().get('focus')}")

            # Super+Enter (maximize/fit), Super+Shift+Enter (fullscreen), Super+Shift+K (keep on top),
            # Super+Space / Super+Shift+Space (recenter), Super+Shift+G (arrange cluster),
            # Super+Shift+P (privacy), Super+Shift+I (idle inhibit), Super+Shift+O / T (tearing),
            # Super+M (window menu), Super+Shift+Tab (overview)
            al = [e for e in els() if "alacritty" in str(e.get("app_id", "")).lower()]
            if al:
                point_at_element(ui, al[0])
                sz_before = al[0]["size"]
                ui.chord("super+enter")
                time.sleep(0.5)
                al_after = [e for e in els() if e["id"] == al[0]["id"]]
                sz_after = al_after[0]["size"] if al_after else sz_before
                ui.chord("super+enter")
                time.sleep(0.4)
                check("shortcuts", "Super+Enter maximizes/restores window", sz_after != sz_before, f"{sz_before} -> {sz_after}")

                ui.chord("super+shift+enter")
                fs_on = until(lambda: any(e["id"] == al[0]["id"] and e.get("fullscreen") is not None for e in els()), 4)
                ui.chord("super+shift+enter")
                fs_off = until(lambda: any(e["id"] == al[0]["id"] and e.get("fullscreen") is None for e in els()), 4)
                check("shortcuts", "Super+Shift+Enter toggles fullscreen", bool(fs_on) and bool(fs_off), f"on={fs_on} off={fs_off}")

                ui.chord("super+shift+k")
                kot_on = until(lambda: any(e["id"] == al[0]["id"] and e.get("on_top") is True for e in els()), 4)
                ui.chord("super+shift+k")
                kot_off = until(lambda: any(e["id"] == al[0]["id"] and e.get("on_top") is False for e in els()), 4)
                check("shortcuts", "Super+Shift+K toggles keep-on-top", bool(kot_on) and bool(kot_off), f"on={kot_on} off={kot_off}")

                ui.chord("super+space"); time.sleep(0.25)
                ui.chord("super+shift+space"); time.sleep(0.25)
                check("shortcuts", "Super+Space and Super+Shift+Space recenter", "error" not in snap(), str(snap()["outputs"][0]["camera"]))

                ui.chord("super+shift+g"); time.sleep(0.3)
                check("shortcuts", "Super+Shift+G arranges cluster", "error" not in snap(), f"els={len(els())}")

                ui.chord("super+shift+p"); time.sleep(0.3); ui.chord("super+shift+p"); time.sleep(0.2)
                ui.chord("super+shift+i"); time.sleep(0.3); ui.chord("super+shift+i"); time.sleep(0.2)
                ui.chord("super+shift+o"); time.sleep(0.2); ui.chord("super+shift+t"); time.sleep(0.2)
                check("shortcuts", "Super+Shift+P/I/O/T toggles succeed", "error" not in snap(), "privacy/inhibit/tearing toggled")

                ui.chord("super+m"); time.sleep(0.4); ui.chord("esc"); time.sleep(0.3)
                ui.chord("super+shift+tab"); time.sleep(0.5); ui.chord("esc"); time.sleep(0.3)
                ui.chord("super+f1"); time.sleep(0.4); ui.chord("esc"); time.sleep(0.3)
                check("shortcuts", "Super+M, Super+Shift+Tab, Super+F1 open/close cleanly", "error" not in snap(), "ok")

            # Super+Shift+Escape (Task manager / System window)
            ui.chord("super+shift+esc")
            ok_tm = until(lambda: any(e.get("app_id") == "infynitae-tasks" for e in els()), 8)
            check("shortcuts", "Super+Shift+Escape spawns infynitae-tasks", bool(ok_tm), [e.get("app_id") for e in els()])

            # Super+Shift+C (close focused) and Super+Shift+Delete (force close, also X11 xterm)
            tm = [e for e in els() if e.get("app_id") == "infynitae-tasks"]
            if tm:
                point_at_element(ui, tm[0])
                ui.chord("super+shift+c")
                closed_tm = until(lambda: not any(e.get("app_id") == "infynitae-tasks" for e in els()), 5)
                check("shortcuts", "Super+Shift+C closes focused window", bool(closed_tm), [e.get("app_id") for e in els()])
            close_all()

            run_bg("xterm -T vm-xkill-test")
            xt = until(lambda: [e for e in els() if "xterm" in str(e.get("app_id", "")).lower() or "vm-xkill" in str(e.get("title", ""))], 10)
            if xt:
                point_at_element(ui, xt[0])
                ui.chord("super+shift+del")
                killed_xt = until(lambda: not any("vm-xkill" in str(e.get("title", "")) for e in els()), 6)
                check("shortcuts", "Super+Shift+Delete force-closes X11 window", bool(killed_xt), [e.get("title") for e in els()])
            else:
                check("shortcuts", "Super+Shift+Delete force-closes X11 window", False, "xterm did not map")

            # Super+Shift+BackSpace (reload shell)
            ui.chord("super+shift+bs")
            time.sleep(1.5)
            check("shortcuts", "Super+Shift+BackSpace reloads shell cleanly",
                  compositor_pid() != "" and sh_out("pgrep -u tester -f infynitae-edge") != "", "reloaded")

        if want("screenshots"):
            sh("rm -f ~/Pictures/Screenshots/shot-*.png ~/Pictures/Screenshots/region-*.png")
            ui.chord("super+shift+s")
            sf = until(lambda: sh_out("ls -1t ~/Pictures/Screenshots/shot-*.png 2>/dev/null | head -1"), 8)
            wh = None
            if sf and os.path.exists(sf):
                hdr = open(sf, "rb").read(24)
                if hdr[:8] == b"\x89PNG\r\n\x1a\n":
                    wh = struct.unpack(">II", hdr[16:24])
            clip_types = sh_out("timeout 3 wl-paste -l 2>/dev/null || true")
            check("screenshots", "Super+Shift+S saves 1920x1080 PNG and copies to clipboard",
                  wh == (1920, 1080) and "image/png" in clip_types,
                  f"file={sf} size={wh} clip={clip_types.splitlines()[:2]}")

            # PrintScreen alias
            sh("rm -f ~/Pictures/Screenshots/shot-*.png")
            ui.chord("print")
            sf2 = until(lambda: sh_out("ls -1t ~/Pictures/Screenshots/shot-*.png 2>/dev/null | head -1"), 8)
            check("screenshots", "PrintScreen saves screenshot", bool(sf2), sf2)

            # Super+S region screenshot opens infynitae-shot region and cancels cleanly on Escape
            # (match 'infynitae-shot region' so the background clipboard daemon from screen mode is excluded)
            ui.chord("super+s")
            shot_up = until(lambda: sh_out("pgrep -u tester -f 'infynitae-shot region'") != "", 6)
            time.sleep(1.8)
            ui.chord("esc")
            shot_gone = until(lambda: sh_out("pgrep -u tester -f 'infynitae-shot region'") == "", 4)
            if not shot_gone:
                ui.chord("esc")
                shot_gone = until(lambda: sh_out("pgrep -u tester -f 'infynitae-shot region'") == "", 4)
            check("screenshots", "Super+S opens region picker and Escape cancels",
                  bool(shot_up) and bool(shot_gone), f"opened={shot_up} closed={shot_gone}")

        if want("clipboard"):
            # Wayland + X11 clipboard persistence after exit + primary selection
            close_all()
            sh("printf 'persist-wl-test' | wl-copy >/dev/null 2>&1")
            time.sleep(0.4)
            p1 = sh_out("timeout 3 wl-paste -n 2>&1")
            hist = sh_out("infynitae msg clipboard 2>&1")
            check("clipboard", "Wayland clipboard persists and appears in history",
                  p1 == "persist-wl-test" and "persist-wl-test" in hist, f"paste={p1!r}")
            # Primary selection (middle-click paste)
            sh("printf 'primary-mid-test' | wl-copy --primary >/dev/null 2>&1")
            time.sleep(0.3)
            p_pri = sh_out("timeout 3 wl-paste --primary -n 2>&1")
            check("clipboard", "primary selection (middle-click paste) works", p_pri == "primary-mid-test", f"got={p_pri!r}")

        passed = sum(1 for r, *_ in RESULTS if r == "PASS")
        failed = sum(1 for r, *_ in RESULTS if r == "FAIL")
        skipped = sum(1 for r, *_ in RESULTS if r == "SKIP")
        print(f"SUMMARY pass={passed} fail={failed} skip={skipped}", flush=True)
        sys.exit(0 if failed == 0 else 1)
    finally:
        ui.close()


if __name__ == "__main__":
    main()
