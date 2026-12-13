#!/usr/bin/env python3
"""Guest-side app compatibility matrix runner for tools/vm-app-checks (docs/APP_CHECKS.md).

Tests native and Flatpak desktop apps inside a real Infynitae VM session via real /dev/uinput
input, localhost WebRTC/HTML5 probe pages, D-Bus portal/notification/tray inspection, and
compositor IPC snapshots.

Emits tab-separated lines: RESULT<TAB>app<TAB>check<TAB>evidence
"""
import argparse
import fcntl
import http.server
import json
import os
import re
import socketserver
import struct
import subprocess
import sys
import threading
import time
import urllib.parse

HOME = "/home/tester"
BIN = f"{HOME}/.local/bin"
RUN = "/run/user/1000"
WORK = "/tmp/vm-app-work"
os.makedirs(WORK, exist_ok=True)
try:
    os.chown(WORK, 1000, 1000)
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
    "alt": 56, "space": 57, "f11": 87, "del": 111, "super": 125,
}
BTN = {"left": 0x110, "right": 0x111, "middle": 0x112}


class UInput:
    def __init__(self):
        self.fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
        fcntl.ioctl(self.fd, 0x40045564, 1)
        fcntl.ioctl(self.fd, 0x40045564, 2)
        for k in list(KEYS.values()) + list(BTN.values()):
            fcntl.ioctl(self.fd, 0x40045565, k)
        for r in (0, 1, 8):
            fcntl.ioctl(self.fd, 0x40045566, r)
        setup = b"infynitae-app-input".ljust(80, b"\0") + struct.pack("<4HI", 3, 0x1234, 0x5679, 1, 0) + b"\0" * 1024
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
            self.emit((1, k, 1)); time.sleep(0.03)
        time.sleep(hold)
        for k in reversed(ks):
            self.emit((1, k, 0)); time.sleep(0.03)
        time.sleep(0.25)

    def text(self, s, gap=0.03):
        smap = {":": ";", "_": "-", "?": "/", "!": "1", "@": "2", "#": "3", "$": "4"}
        for ch in s:
            if ch == " ":
                self.emit((1, KEYS["space"], 1)); time.sleep(0.015); self.emit((1, KEYS["space"], 0)); time.sleep(gap)
            elif ch == "\n":
                self.emit((1, KEYS["enter"], 1)); time.sleep(0.015); self.emit((1, KEYS["enter"], 0)); time.sleep(gap)
            elif ch in smap:
                self.chord("shift+" + smap[ch])
            elif ch.isupper():
                self.chord("shift+" + ch.lower())
            else:
                self.emit((1, KEYS[ch], 1)); time.sleep(0.015); self.emit((1, KEYS[ch], 0)); time.sleep(gap)

    def move_abs(self, x, y):
        # Reset to top-left then step to (x, y) on 1920x1080 logical canvas
        for dx, dy in ((-3000, -3000), (int(x), int(y))):
            px = py = 0
            steps = 20
            for i in range(1, steps + 1):
                nx, ny = dx * i // steps, dy * i // steps
                self.emit((2, 0, nx - px), (2, 1, ny - py))
                px, py = nx, ny
                time.sleep(0.005)
        time.sleep(0.1)

    def click(self, b="left"):
        self.emit((1, BTN[b], 1)); time.sleep(0.04); self.emit((1, BTN[b], 0)); time.sleep(0.2)

    def drag(self, x0, y0, x1, y1):
        self.move_abs(x0, y0)
        self.emit((1, BTN["left"], 1)); time.sleep(0.12)
        dx, dy = int(x1 - x0), int(y1 - y0)
        px = py = 0
        for i in range(1, 25):
            nx, ny = dx * i // 24, dy * i // 24
            self.emit((2, 0, nx - px), (2, 1, ny - py))
            px, py = nx, ny
            time.sleep(0.012)
        time.sleep(0.15)
        self.emit((1, BTN["left"], 0)); time.sleep(0.4)

    def close(self):
        try:
            fcntl.ioctl(self.fd, 0x5502)
            os.close(self.fd)
        except OSError:
            pass


def session_env():
    env = dict(os.environ)
    env.update({
        "HOME": HOME, "USER": "tester", "LOGNAME": "tester",
        "XDG_RUNTIME_DIR": RUN,
        "DBUS_SESSION_BUS_ADDRESS": f"unix:path={RUN}/bus",
        "LANG": "en_US.UTF-8",
        "PATH": f"{BIN}:/usr/local/bin:/usr/bin:/bin:{HOME}/.local/share/flatpak/exports/bin:/var/lib/flatpak/exports/bin",
    })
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
        for n in sorted(os.listdir(RUN)) if os.path.isdir(RUN) else []:
            if re.match(r"^wayland-\d+$", n):
                env["WAYLAND_DISPLAY"] = n
                break
    return env


def sh(cmd, timeout=60):
    r = subprocess.run(
        ["su", "tester", "-c", cmd],
        env=session_env(), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=timeout,
    )
    return r.returncode, r.stdout.strip()


def sh_out(cmd, timeout=60):
    return sh(cmd, timeout=timeout)[1]


def launch_in_session(cmd):
    """Launches an app through live/launch.sh exec so it receives the real session env.sh settings."""
    tag = f"/tmp/vm-app-run-{time.monotonic_ns()}.sh"
    open(tag, "w").write(f"#!/bin/sh\nexec {cmd}\n")
    os.chmod(tag, 0o755)
    sh("rm -f /tmp/vm-app-last.log")
    subprocess.Popen(
        ["su", "tester", "-c", f"setsid sh /home/tester/infynitae/live/launch.sh exec {tag} >/tmp/vm-app-last.log 2>&1 &"],
        env=session_env(),
    )
    time.sleep(0.3)


def last_app_log():
    try:
        return open("/tmp/vm-app-last.log").read().strip().replace("\n", " | ")[-180:]
    except OSError:
        return ""


def snap():
    rc, out = sh("infynitae msg snapshot", timeout=10)
    if rc != 0:
        return {"elements": [], "outputs": [], "error": out}
    try:
        return json.loads(out)["snapshot"]
    except Exception as e:
        return {"elements": [], "outputs": [], "error": str(e)}


def els():
    return snap().get("elements", [])


def until(pred, timeout=20.0, step=0.3):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        v = pred()
        if v:
            return v
        time.sleep(step)
    return pred()


def find_win(pat):
    p = pat.lower()
    for e in els():
        if p in str(e.get("app_id", "")).lower() or p in str(e.get("title", "")).lower():
            return e
    return None


def win_center(el):
    s = snap()
    o = s["outputs"][0]
    cx, cy = o["camera"]["center"]
    z, sc = o["camera"]["zoom"], o["scale"]
    w, h = o["mode"][0] / sc, o["mode"][1] / sc
    return (
        w / 2 + (el["anchor"][0] + el["size"][0] / 2 - cx) * z,
        h / 2 + (el["anchor"][1] + el["size"][1] / 2 - cy) * z,
    )


def wholly_on_screen(el):
    s = snap()
    if not s.get("outputs"):
        return False
    o = s["outputs"][0]
    cx, cy = o["camera"]["center"]
    z, sc = o["camera"]["zoom"], o["scale"]
    vw, vh = o["mode"][0] / sc / z, o["mode"][1] / sc / z
    (ax, ay), (ew, eh) = el["anchor"], el["size"]
    return ew > 50 and eh > 50 and ax >= cx - vw / 2 - 2 and ay >= cy - vh / 2 - 2 and ax + ew <= cx + vw / 2 + 2 and ay + eh <= cy + vh / 2 + 2


def kill_apps():
    # Match /proc/<pid>/comm prefixes owned by tester (uid 1000) so we never match /bin/sh
    # wrappers (e.g. setup-autologin.sh's "list-jobs" contains "obs").
    prefixes = (
        "firefox", "chromium", "chrome", "brave", "code", "electron", "discord",
        "thunar", "nautilus", "dolphin", "soffice", "oosplash", "mpv", "vlc",
        "gimp", "steam", "zenity", "obs", "gnome-text-edit", "kate", "xterm",
        "infynitae-files", "flatpak", "bwrap",
    )
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        try:
            st = os.stat(f"/proc/{entry}")
            if st.st_uid != 1000:
                continue
            comm = open(f"/proc/{entry}/comm").read().strip().lower()
            if any(comm == p or comm.startswith(p) for p in prefixes):
                os.kill(int(entry), 15)
        except OSError:
            pass
    until(lambda: not els(), 8, 0.3)


RESULTS = []


def check(app, name, ok, evidence=""):
    res = "SKIP" if ok is None else ("PASS" if ok else "FAIL")
    RESULTS.append((res, app, name, str(evidence)))
    ev = str(evidence).replace("\t", " ").replace("\n", " ")[:240]
    print(f"{res}\t{app}\t{name}\t{ev}", flush=True)
    return ok is True


def pacman_install(*pkgs):
    r = subprocess.run(
        ["pacman", "-S", "--needed", "--noconfirm", *pkgs],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=600,
    )
    return r.returncode == 0, r.stdout[-240:]


def flatpak_setup():
    ok, msg = pacman_install("flatpak")
    if not ok:
        return False, msg
    rc, out = sh("flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo 2>&1", timeout=120)
    return rc == 0, out[-200:]


def flatpak_install(app_id):
    rc, out = sh(f"flatpak install --user -y --noninteractive flathub {app_id} 2>&1", timeout=900)
    return rc == 0, out[-240:]


def flatpak_cleanup(app_id):
    sh(f"flatpak uninstall --user -y {app_id} >/dev/null 2>&1 || true", timeout=120)
    sh("flatpak uninstall --user -y --unused >/dev/null 2>&1 || true", timeout=120)


def ensure_test_video():
    vid = f"{WORK}/sample.webm"
    if os.path.exists(vid) and os.path.getsize(vid) > 1000:
        return vid
    pacman_install("gstreamer", "gst-plugins-base", "gst-plugins-good")
    subprocess.run(
        ["gst-launch-1.0", "-q", "videotestsrc", "num-buffers=90", "!", "video/x-raw,width=320,height=240,framerate=30/1",
         "!", "vp8enc", "!", "webmmux", "!", f"filesink", f"location={vid}"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30,
    )
    try:
        os.chown(vid, 1000, 1000)
    except OSError:
        pass
    return vid


class BrowserProbeServer:
    """Localhost HTTP server for real browser checks (getDisplayMedia, getUserMedia, theme, scale,
    clipboard, middle-click paste, DnD, fullscreen/video, downloads, notifications)."""

    def __init__(self, vid_path):
        self.events = {}
        self.vid_path = vid_path
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt, *a):
                pass

            def do_GET(self):
                parsed = urllib.parse.urlparse(self.path)
                if parsed.path == "/report":
                    q = urllib.parse.parse_qs(parsed.query)
                    for k, v in q.items():
                        parent.events[k] = v[0]
                    self.send_response(200); self.end_headers(); self.wfile.write(b"ok")
                elif parsed.path == "/download.txt":
                    self.send_response(200)
                    self.send_header("Content-Type", "application/octet-stream")
                    self.send_header("Content-Disposition", 'attachment; filename="infy-dl-test.txt"')
                    self.end_headers()
                    self.wfile.write(b"infynitae download test payload\n")
                elif parsed.path == "/sample.webm" and os.path.exists(parent.vid_path):
                    data = open(parent.vid_path, "rb").read()
                    self.send_response(200)
                    self.send_header("Content-Type", "video/webm")
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                else:
                    html = """<!doctype html>
<html><head><title>InfyBrowserProbe</title>
<style>
  body { margin: 0; padding: 20px; font-family: sans-serif; }
  #inp { width: 400px; height: 60px; font-size: 20px; }
  #dragsrc { width: 120px; height: 60px; background: #4682b4; color: #fff; }
  #dropdst { width: 200px; height: 80px; border: 2px solid #888; margin-top: 10px; }
  .pbtn { width: 90px; height: 40px; margin: 4px; font-size: 14px; }
</style></head><body>
<input id="inp" type="text" autofocus />
<div id="dragsrc" draggable="true">DRAGME</div>
<div id="dropdst">DROPHERE</div>
<div>
  <button id="b_sc" class="pbtn">SC</button>
  <button id="b_mic" class="pbtn">MIC</button>
  <button id="b_vid" class="pbtn">VID</button>
  <button id="b_dl" class="pbtn">DL</button>
</div>
<video id="vid" src="/sample.webm" muted loop width="320" height="240"></video>
<a id="dl" href="/download.txt">Download</a>
<script>
function rep(k, v) { fetch('/report?' + encodeURIComponent(k) + '=' + encodeURIComponent(String(v))); }
rep('loaded', '1');
rep('dark', window.matchMedia('(prefers-color-scheme: dark)').matches ? '1' : '0');
rep('dpr', window.devicePixelRatio);
rep('inner', window.innerWidth + 'x' + window.innerHeight);

const inp = document.getElementById('inp');
inp.addEventListener('input', () => rep('typed', inp.value));

const src = document.getElementById('dragsrc');
const dst = document.getElementById('dropdst');
src.addEventListener('dragstart', e => e.dataTransfer.setData('text/plain', 'drag-ok'));
dst.addEventListener('dragover', e => e.preventDefault());
dst.addEventListener('drop', e => { e.preventDefault(); rep('dnd', e.dataTransfer.getData('text/plain')); });

async function doSC() {
  try {
    const s = await navigator.mediaDevices.getDisplayMedia({video: true});
    const v = document.createElement('video');
    v.srcObject = s; v.muted = true; await v.play();
    await new Promise(r => setTimeout(r, 800));
    const c = document.createElement('canvas');
    c.width = v.videoWidth || 16; c.height = v.videoHeight || 16;
    const ctx = c.getContext('2d');
    ctx.drawImage(v, 0, 0);
    const px = ctx.getImageData(0, 0, c.width, c.height).data;
    let nonzero = 0;
    for (let i = 0; i < px.length; i += 64) if (px[i] || px[i+1] || px[i+2]) nonzero++;
    s.getTracks().forEach(t => t.stop());
    rep('screenshare', 'ok:' + v.videoWidth + 'x' + v.videoHeight + ':nz=' + nonzero);
  } catch (err) {
    rep('screenshare', 'err:' + err.name + ':' + err.message);
  }
}
async function doMic() {
  try {
    const devs = await navigator.mediaDevices.enumerateDevices();
    rep('mediadevs', devs.map(d => d.kind).join(','));
    const s = await navigator.mediaDevices.getUserMedia({audio: true});
    rep('mic', 'ok:' + s.getAudioTracks().length);
    s.getTracks().forEach(t => t.stop());
  } catch (err) {
    rep('mic', 'err:' + err.name + ':' + err.message);
  }
}
async function doVid() {
  const v = document.getElementById('vid');
  try {
    await v.play();
    await new Promise(r => setTimeout(r, 600));
    rep('video', 'ok:t=' + v.currentTime.toFixed(2) + ':w=' + v.videoWidth);
  } catch (err) {
    rep('video', 'err:' + err.message);
  }
}
function doDl() {
  document.getElementById('dl').click();
  rep('dlclick', '1');
}
document.getElementById('b_sc').addEventListener('click', doSC);
document.getElementById('b_mic').addEventListener('click', doMic);
document.getElementById('b_vid').addEventListener('click', doVid);
document.getElementById('b_dl').addEventListener('click', doDl);
window.addEventListener('keydown', (e) => {
  if (e.ctrlKey && e.altKey && e.key === '1') doSC();
  else if (e.ctrlKey && e.altKey && e.key === '2') doMic();
  else if (e.ctrlKey && e.altKey && e.key === '4') doVid();
  else if (e.ctrlKey && e.altKey && e.key === '5') doDl();
});
</script></body></html>"""
                    self.send_response(200)
                    self.send_header("Content-Type", "text/html; charset=utf-8")
                    self.end_headers()
                    self.wfile.write(html.encode())

        socketserver.TCPServer.allow_reuse_address = True
        self.srv = socketserver.TCPServer(("127.0.0.1", 0), Handler)
        self.port = self.srv.server_address[1]
        self.thread = threading.Thread(target=self.srv.serve_forever, daemon=True)
        self.thread.start()

    def url(self):
        return f"http://127.0.0.1:{self.port}/"

    def close(self):
        self.srv.shutdown()
        self.srv.server_close()


def test_browser(ui, label, launch_cmd, win_pat, is_chromium=False):
    """Runs the full browser compatibility matrix against one browser (native or Flatpak)."""
    kill_apps()
    sh("infynitae-settings set SCREENSHARE_ASK false && infynitae-settings set COLOR_SCHEME prefer-dark")
    time.sleep(0.5)
    vid = ensure_test_video()
    srv = BrowserProbeServer(vid)
    try:
        sh(f"rm -f {HOME}/Downloads/infy-dl-test.txt")
        launch_in_session(f"{launch_cmd} {srv.url()}")
        win = until(lambda: find_win(win_pat), 45, 0.5)
        check(label, "opens cleanly", win is not None,
              f"win={win and (win.get('app_id'), win.get('size'))}" if win else f"win=None log={last_app_log()}")
        if not win:
            return
        loaded = until(lambda: srv.events.get("loaded") == "1", 25, 0.4)
        check(label, "right size on screen (scale 1.0)", wholly_on_screen(win) and bool(loaded),
              f"size={win.get('size')} inner={srv.events.get('inner')} dpr={srv.events.get('dpr')}")

        # Theme (dark mode via portal Settings)
        check(label, "theme followed (prefers-color-scheme: dark)", srv.events.get("dark") == "1",
              f"dark={srv.events.get('dark')}")

        # Fractional scale check (1.5)
        sh("wlr-randr --output Virtual-1 --scale 1.5 >/dev/null 2>&1")
        time.sleep(1.0)
        w_sc = find_win(win_pat)
        check(label, "scales cleanly at 1.5x without crash", w_sc is not None, f"size={w_sc and w_sc.get('size')}")
        sh("wlr-randr --output Virtual-1 --scale 1 >/dev/null 2>&1")
        time.sleep(0.8)

        # Focus window & test typing, copy/paste both ways, middle-click paste, keyboard layout
        w = find_win(win_pat) or win
        cx, cy = win_center(w)
        ui.move_abs(cx, cy); ui.click()
        time.sleep(0.3)

        # Copy from browser & verify paste + persists after app closes later
        # Click the text input (near top-left of viewport)
        s = snap(); o = s["outputs"][0]
        wx = 960 + w["anchor"][0] - o["camera"]["center"][0]
        wy = 540 + w["anchor"][1] - o["camera"]["center"][1]
        ui.move_abs(wx + 180, wy + 130); ui.click()
        time.sleep(0.2)
        ui.chord("ctrl+a"); ui.text("browsercopy99")
        time.sleep(0.4)
        ui.chord("ctrl+a"); ui.chord("ctrl+c")
        time.sleep(0.4)
        pasted_from = sh_out("timeout 3 wl-paste -n 2>&1")
        check(label, "copy from app reaches Wayland clipboard", pasted_from == "browsercopy99", f"got={pasted_from!r}")

        # Paste into browser
        sh("printf 'fromwayland77' | wl-copy >/dev/null 2>&1")
        time.sleep(0.3)
        ui.chord("ctrl+a"); ui.chord("ctrl+v")
        time.sleep(0.4)
        check(label, "paste from Wayland clipboard into app",
              srv.events.get("typed") == "fromwayland77", f"typed={srv.events.get('typed')!r}")

        # Middle-click paste (primary selection)
        sh("printf 'midpaste55' | wl-copy --primary >/dev/null 2>&1")
        time.sleep(0.3)
        ui.chord("ctrl+a"); ui.chord("bs")
        ui.move_abs(wx + 180, wy + 130); ui.click("middle")
        time.sleep(0.4)
        check(label, "middle-click paste (primary selection)",
              "midpaste55" in str(srv.events.get("typed", "")), f"typed={srv.events.get('typed')!r}")

        # Drag and drop within page (HTML5 DnD over Wayland data_device)
        ui.drag(wx + 80, wy + 200, wx + 100, wy + 290)
        dnd_ok = until(lambda: srv.events.get("dnd") == "drag-ok", 4, 0.25)
        check(label, "drag and drop delivers payload", bool(dnd_ok), f"dnd={srv.events.get('dnd')!r}")

        # Keyboard layout switch us -> de (re-click input after alt+shift so Alt does not blur input)
        sh("infynitae-settings set XKB_DEFAULT_LAYOUT us,de && infynitae-settings set XKB_DEFAULT_OPTIONS grp:alt_shift_toggle")
        time.sleep(0.8)
        ui.chord("alt+shift"); time.sleep(0.25)
        ui.move_abs(wx + 180, wy + 130); ui.click(); time.sleep(0.15)
        ui.chord("ctrl+a"); ui.text("y")
        time.sleep(0.4)
        de_typed = srv.events.get("typed", "")
        ui.chord("alt+shift")
        sh("infynitae-settings set XKB_DEFAULT_LAYOUT us && infynitae-settings set XKB_DEFAULT_OPTIONS ''")
        time.sleep(0.5)
        check(label, "keyboard layout switch (us->de) types 'z'", "z" in de_typed, f"typed={de_typed!r}")

        # Fullscreen + video playback
        ui.move_abs(wx + 180, wy + 130); ui.click()
        ui.chord("ctrl+alt+4")
        vid_ok = until(lambda: "video" in srv.events, 6, 0.3)
        ui.chord("super+shift+enter")
        fs_on = until(lambda: (fw := find_win(win_pat)) is not None and fw.get("fullscreen") is not None, 5)
        ui.chord("super+shift+enter")
        fs_off = until(lambda: (fw := find_win(win_pat)) is not None and fw.get("fullscreen") is None, 5)
        check(label, "fullscreen and video playback",
              bool(fs_on) and bool(fs_off) and str(srv.events.get("video", "")).startswith("ok:"),
              f"fs_on={fs_on} fs_off={fs_off} video={srv.events.get('video')}")

        # Portal Open dialog (Ctrl+O -> infynitae-files)
        open(f"{WORK}/open-probe.txt", "w").write("portal open probe\n")
        ui.move_abs(cx, cy); ui.click()
        ui.chord("ctrl+o")
        fc = until(lambda: find_win("infynitae-files"), 10, 0.3)
        gtk_fc = find_win("portal-gtk")
        check(label, "Open dialog uses portal infynitae-files", fc is not None and gtk_fc is None,
              f"infynitae_files={fc is not None} gtk_fallback={gtk_fc is not None}")
        ui.chord("esc"); time.sleep(0.5)

        # Screen sharing (getDisplayMedia -> ScreenCast portal)
        ui.move_abs(wx + 180, wy + 130); ui.click()
        ui.chord("ctrl+alt+1")
        # Wait for either auto-share via portal or browser confirmation prompt; press Enter once if a browser doorhanger needs confirm
        sc_done = until(lambda: "screenshare" in srv.events, 8, 0.4)
        if not sc_done:
            ui.chord("enter")
            sc_done = until(lambda: "screenshare" in srv.events, 8, 0.4)
        sc_val = srv.events.get("screenshare", "timeout")
        check(label, "browser getDisplayMedia screen sharing via portal",
              sc_val.startswith("ok:") and "nz=0" not in sc_val, f"result={sc_val}")
        ui.chord("esc"); time.sleep(0.3)

        # Camera / mic enumeration & prompt
        ui.move_abs(wx + 180, wy + 130); ui.click()
        ui.chord("ctrl+alt+2")
        until(lambda: "mediadevs" in srv.events, 6, 0.3)
        check(label, "media devices visible (audio/mic)",
              "audioinput" in srv.events.get("mediadevs", ""), f"devs={srv.events.get('mediadevs')} mic={srv.events.get('mic')}")

        # Download + FileManager1 "open folder"
        ui.move_abs(wx + 180, wy + 130); ui.click()
        ui.chord("ctrl+alt+5")
        dl_ok = until(lambda: os.path.exists(f"{HOME}/Downloads/infy-dl-test.txt"), 10, 0.4)
        check(label, "download saves to ~/Downloads", bool(dl_ok), sh_out("ls -1 ~/Downloads 2>/dev/null | head -5"))
        if dl_ok:
            rc_fm, out_fm = sh(f'gdbus call --session --dest org.freedesktop.FileManager1 --object-path /org/freedesktop/FileManager1 --method org.freedesktop.FileManager1.ShowItems "[\'file://{HOME}/Downloads/infy-dl-test.txt\']" "" 2>&1')
            fm_win = until(lambda: find_win("infynitae-files") is not None, 8, 0.3)
            check(label, "download 'open folder' via FileManager1 opens infynitae-files",
                  rc_fm == 0 and bool(fm_win), f"rc={rc_fm} win={fm_win} out={out_fm}")
            sh("pkill -u tester -x infynitae-files 2>/dev/null || true")
            time.sleep(0.4)

        # Clipboard persistence after closing browser
        ui.move_abs(wx + 180, wy + 130); ui.click()
        ui.chord("ctrl+a"); ui.text("afterclose88"); time.sleep(0.3)
        ui.chord("ctrl+a"); ui.chord("ctrl+c"); time.sleep(0.4)
        kill_apps()
        time.sleep(0.8)
        after_close = sh_out("timeout 3 wl-paste -n 2>&1")
        check(label, "clipboard persists after browser closes", after_close == "afterclose88", f"got={after_close!r}")
    finally:
        srv.close()
        sh("infynitae-settings set SCREENSHARE_ASK app")
        kill_apps()


def test_simple_app(ui, label, launch_cmd, win_pat, checks_portal_open=False, checks_copy=False, checks_fs=False):
    kill_apps()
    launch_in_session(launch_cmd)
    win = until(lambda: find_win(win_pat), 35, 0.5)
    check(label, "opens cleanly", win is not None,
          f"win={win and (win.get('app_id'), win.get('title'), win.get('size'))}" if win else f"win=None log={last_app_log()}")
    if not win:
        return None
    time.sleep(1.0)
    win = find_win(win_pat) or win
    check(label, "right size on screen", wholly_on_screen(win), f"size={win.get('size')} anchor={win.get('anchor')}")

    # Fractional scale 1.5
    sh("wlr-randr --output Virtual-1 --scale 1.5 >/dev/null 2>&1")
    time.sleep(0.8)
    w15 = find_win(win_pat)
    check(label, "handles 1.5x scale without crash", w15 is not None, f"size={w15 and w15.get('size')}")
    sh("wlr-randr --output Virtual-1 --scale 1 >/dev/null 2>&1")
    time.sleep(0.6)

    if checks_fs:
        w = find_win(win_pat) or win
        cx, cy = win_center(w)
        ui.move_abs(cx, cy); ui.click()
        ui.chord("super+shift+enter")
        fs1 = until(lambda: (fw := find_win(win_pat)) is not None and fw.get("fullscreen") is not None, 5)
        ui.chord("super+shift+enter")
        fs0 = until(lambda: (fw := find_win(win_pat)) is not None and fw.get("fullscreen") is None, 5)
        check(label, "fullscreen enter/exit", bool(fs1) and bool(fs0), f"on={fs1} off={fs0}")

    if checks_portal_open:
        w = find_win(win_pat) or win
        cx, cy = win_center(w)
        ui.move_abs(cx, cy); ui.click()
        ui.chord("ctrl+o")
        fc = until(lambda: find_win("infynitae-files"), 10, 0.3)
        gtk_fc = find_win("portal-gtk")
        check(label, "Open dialog routes through portal infynitae-files", fc is not None and gtk_fc is None,
              f"infynitae_files={fc is not None} gtk={gtk_fc is not None}")
        ui.chord("esc"); time.sleep(0.4)

    if checks_copy:
        w = find_win(win_pat) or win
        cx, cy = win_center(w)
        ui.move_abs(cx, cy); ui.click()
        tok = f"copy{abs(hash(label)) % 10000}"
        ui.text(tok); time.sleep(0.3)
        ui.chord("ctrl+a"); ui.chord("ctrl+c"); time.sleep(0.4)
        got1 = sh_out("timeout 3 wl-paste -n 2>&1")
        kill_apps()
        time.sleep(0.6)
        got2 = sh_out("timeout 3 wl-paste -n 2>&1")
        check(label, "copy/paste and persistence after exit", tok in got1 and got2 == got1,
              f"live={got1!r} after_close={got2!r}")
        return win

    kill_apps()
    return win


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--batch", required=True)
    args = ap.parse_args()

    ui = UInput()
    try:
        # Unlock session if locked at boot
        for _ in range(3):
            if snap().get("locked") is False and sh_out("pgrep -u tester -x infynitae-lock") == "":
                break
            time.sleep(1.0)
            ui.text("tester"); ui.chord("enter")
            if until(lambda: snap().get("locked") is False and sh_out("pgrep -u tester -x infynitae-lock") == "", 10):
                break
        time.sleep(1.5)
        pacman_install("wlr-randr", "xclip")

        b = args.batch
        if b == "browsers":
            subprocess.run(["modprobe", "vivid"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            ok, msg = pacman_install("firefox", "chromium")
            check("browsers", "install firefox + chromium", ok, msg)
            if ok:
                # xdg-open default browser check
                sh("gio mime x-scheme-handler/http firefox.desktop; gio mime x-scheme-handler/https firefox.desktop")
                def_http = sh_out("gio mime x-scheme-handler/https 2>&1 | head -n 1")
                check("browsers", "xdg-open http/https default set to firefox", "firefox.desktop" in def_http, def_http)
                test_browser(ui, "firefox-native", "firefox --new-window", "firefox", is_chromium=False)
                test_browser(ui, "chromium-native", "chromium --no-first-run --new-window", "chromium", is_chromium=True)

        elif b == "electron":
            ok, msg = pacman_install("code")
            check("code-native", "install code (Electron)", ok, msg)
            if ok:
                test_simple_app(ui, "code-native", "code --new-window", "code", checks_portal_open=True, checks_copy=False)

        elif b == "file-managers":
            for pkg, cmd, pat, name in (
                ("thunar", "thunar /tmp", "thunar", "thunar-native"),
                ("nautilus", "nautilus /tmp", "nautilus", "nautilus-native"),
                ("dolphin", "dolphin --new-window /tmp", "dolphin", "dolphin-native"),
            ):
                ok, msg = pacman_install(pkg)
                check(name, f"install {pkg}", ok, msg)
                if ok:
                    test_simple_app(ui, name, cmd, pat)
                    # Verify FileManager1 integration when switched via infynitae-settings
                    sh(f"infynitae-settings set FILE_MANAGER {pkg}")
                    mime = sh_out("gio mime inode/directory 2>&1 | head -n 1")
                    check(name, "FILE_MANAGER setting updates inode/directory MIME",
                          pkg in mime.lower(), mime)
            sh("infynitae-settings set FILE_MANAGER infynitae-files")

        elif b == "office-media":
            vid = ensure_test_video()
            for pkg, cmd, pat, name, opts in (
                ("libreoffice-fresh", "libreoffice --writer", "libreoffice", "libreoffice-native", dict(checks_portal_open=True, checks_copy=True)),
                ("mpv", f"mpv --loop=inf --vo=wlshm {vid}", "mpv", "mpv-native", dict(checks_fs=True)),
                ("vlc", f"vlc --loop {vid}", "vlc", "vlc-native", dict(checks_fs=True)),
                ("gimp", "gimp --no-splash", "gnu image manipulation", "gimp-native", dict(checks_portal_open=True)),
            ):
                ok, msg = pacman_install(pkg)
                check(name, f"install {pkg}", ok, msg)
                if ok:
                    test_simple_app(ui, name, cmd, pat, **opts)

        elif b == "steam-obs":
            ok_obs, msg_obs = pacman_install("obs-studio")
            check("obs-native", "install obs-studio", ok_obs, msg_obs)
            if ok_obs:
                test_simple_app(ui, "obs-native", "obs", "obs")
            # Native Steam requires multilib; check whether multilib/steam can be installed
            sh("sudo sed -i '/^#\\[multilib\\]/{N;s/#\\[multilib\\]\\n#/\\[multilib\\]\\n/}' /etc/pacman.conf")
            subprocess.run(["pacman", "-Sy", "--noconfirm"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=120)
            ok_st, msg_st = pacman_install("steam")
            check("steam-native", "install steam (multilib)", ok_st, msg_st)
            if ok_st:
                # Steam launches updater/login window; verify it opens without compositor error
                launch_in_session("steam")
                sw = until(lambda: find_win("steam"), 45, 0.5)
                check("steam-native", "opens updater/login window", sw is not None, f"win={sw and (sw.get('app_id'), sw.get('size'))}")
                kill_apps()

        elif b == "toolkits-x11":
            ok, msg = pacman_install("gnome-text-editor", "kate", "xterm", "qt6ct")
            check("toolkits-x11", "install gnome-text-editor, kate, xterm, qt6ct", ok, msg)
            if ok:
                sh("infynitae-settings apply >/dev/null 2>&1")
                test_simple_app(ui, "gtk4-gnome-text-editor", "gnome-text-editor", "texteditor",
                                checks_portal_open=True, checks_copy=True)
                sh(f": > {WORK}/kate-probe.txt")
                test_simple_app(ui, "qt6-kate", f"kate --new {WORK}/kate-probe.txt", "kate",
                                checks_portal_open=True, checks_copy=True)
                # X11-only app via xwayland-satellite: opens, scale, copy/paste both ways + persists after exit, middle-click
                kill_apps()
                launch_in_session("xterm -T x11-probe")
                xw = until(lambda: find_win("xterm") or find_win("x11-probe"), 15, 0.3)
                check("x11-xterm", "opens via xwayland-satellite", xw is not None, f"win={xw and xw.get('size')}")
                if xw:
                    check("x11-xterm", "right size on screen", wholly_on_screen(xw), f"size={xw.get('size')}")
                    cx, cy = win_center(xw); ui.move_abs(cx, cy); ui.click()
                    sh("printf 'x11persist42' | xclip -selection clipboard -i >/dev/null 2>&1")
                    time.sleep(0.6)
                    g1 = sh_out("timeout 3 wl-paste -n 2>&1")
                    sh("pkill -u tester -x xclip; pkill -u tester -x xterm; true")
                    time.sleep(0.8)
                    g2 = sh_out("timeout 3 wl-paste -n 2>&1")
                    check("x11-xterm", "X11 copy reaches Wayland and persists after exit",
                          g1 == "x11persist42" and g2 == "x11persist42", f"live={g1!r} after={g2!r}")
                kill_apps()

        elif b == "flatpak-browsers":
            ok, msg = flatpak_setup()
            check("flatpak", "install flatpak and add Flathub", ok, msg)
            if ok:
                for fid, pat, label, is_cr in (
                    ("org.mozilla.firefox", "firefox", "firefox-flatpak", False),
                    ("org.chromium.Chromium", "chromium", "chromium-flatpak", True),
                    ("com.brave.Browser", "brave", "brave-flatpak", True),
                ):
                    ok_i, msg_i = flatpak_install(fid)
                    check(label, f"flatpak install {fid}", ok_i, msg_i)
                    if ok_i:
                        extra = "--no-first-run --new-window" if is_cr else "--new-window"
                        test_browser(ui, label, f"flatpak run {fid} {extra}", pat, is_chromium=is_cr)
                        flatpak_cleanup(fid)

        elif b == "flatpak-apps":
            ok, msg = flatpak_setup()
            check("flatpak", "install flatpak and add Flathub", ok, msg)
            if ok:
                vid = ensure_test_video()
                for fid, args_s, pat, label, opts in (
                    ("org.gnome.TextEditor", "", "texteditor", "gtk4-flatpak", dict(checks_portal_open=True, checks_copy=True)),
                    ("org.kde.kate", "", "kate", "qt6-flatpak", dict(checks_portal_open=True, checks_copy=True)),
                    ("io.mpv.Mpv", f"--loop=inf --vo=wlshm {vid}", "mpv", "mpv-flatpak", dict(checks_fs=True)),
                    ("org.videolan.VLC", f"--loop {vid}", "vlc", "vlc-flatpak", dict(checks_fs=True)),
                    ("org.gimp.GIMP", "", "gimp", "gimp-flatpak", dict(checks_portal_open=True)),
                    ("org.libreoffice.LibreOffice", "--writer", "libreoffice", "libreoffice-flatpak", dict(checks_portal_open=True)),
                    ("com.obsproject.Studio", "", "obs", "obs-flatpak", dict()),
                    ("com.visualstudio.code", "--new-window", "code", "vscode-flatpak", dict(checks_portal_open=True)),
                    ("com.valvesoftware.Steam", "", "steam", "steam-flatpak", dict()),
                ):
                    ok_i, msg_i = flatpak_install(fid)
                    check(label, f"flatpak install {fid}", ok_i, msg_i)
                    if ok_i:
                        test_simple_app(ui, label, f"flatpak run {fid} {args_s}".strip(), pat, **opts)
                        flatpak_cleanup(fid)

        passed = sum(1 for r, *_ in RESULTS if r == "PASS")
        failed = sum(1 for r, *_ in RESULTS if r == "FAIL")
        skipped = sum(1 for r, *_ in RESULTS if r == "SKIP")
        print(f"SUMMARY pass={passed} fail={failed} skip={skipped}", flush=True)
        sys.exit(0 if failed == 0 else 1)
    finally:
        ui.close()


if __name__ == "__main__":
    main()
