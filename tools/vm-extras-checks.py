#!/usr/bin/env python3
"""Guest-side extras checks for tools/vm-extras.

Runs as root inside the test VM (needs /dev/uinput for keyboard/pointer input) while executing
user commands as `tester` against the live session environment.

Emits tab-separated lines: RESULT<TAB>group<TAB>check<TAB>evidence
"""
import argparse
import fcntl
import glob
import json
import os
import re
import struct
import subprocess
import sys
import time
import wave
import math
import zlib

HOME = "/home/tester"
BIN = f"{HOME}/.local/bin"
CFG = f"{HOME}/.config/infynitae/config"
STATE = f"{HOME}/.local/state/infynitae"
RUN = "/run/user/1000"

OFFICIAL_7ZIP_MSI = "https://github.com/ip7z/7zip/releases/download/26.06/7z2606-x64.msi"
OFFICIAL_NPP_PORTABLE_ZIP = "https://github.com/notepad-plus-plus/notepad-plus-plus/releases/download/v8.9.9.1/npp.8.9.9.1.portable.x64.zip"
OFFICIAL_PYTHON_EMBED_ZIP = "https://www.python.org/ftp/python/3.13.1/python-3.13.1-embed-amd64.zip"
OFFICIAL_KEEPASSXC_APPIMAGE = "https://github.com/keepassxreboot/keepassxc/releases/download/2.7.10/KeePassXC-2.7.10-x86_64.AppImage"
FLATHUB_CALCULATOR_REF = "https://dl.flathub.org/repo/appstream/org.gnome.Calculator.flatpakref"
OFFICIAL_MARKOR_APK = "https://github.com/gsantner/markor/releases/download/v2026.10.0/net.gsantner.markor-v164-2026.10.0-flavorDefault-release.apk"

KEYS = {
    "esc": 1, "1": 2, "2": 3, "3": 4, "4": 5, "5": 6, "6": 7, "7": 8, "8": 9, "9": 10, "0": 11,
    "-": 12, "=": 13, "bs": 14, "tab": 15,
    "q": 16, "w": 17, "e": 18, "r": 19, "t": 20, "y": 21, "u": 22, "i": 23, "o": 24, "p": 25,
    "[": 26, "]": 27, "enter": 28, "ctrl": 29,
    "a": 30, "s": 31, "d": 32, "f": 33, "g": 34, "h": 35, "j": 36, "k": 37, "l": 38, ";": 39,
    "'": 40, "`": 41, "shift": 42, "\\": 43,
    "z": 44, "x": 45, "c": 46, "v": 47, "b": 48, "n": 49, "m": 50, ",": 51, ".": 52, "/": 53,
    "alt": 56, "space": 57, "f1": 59, "f10": 68, "up": 103, "left": 105, "right": 106, "down": 108,
    "del": 111, "super": 125, "menu": 127,  # KEY_COMPOSE, the Menu key (139 is XF86MenuKB)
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
        setup = b"infynitae-extras-input".ljust(80, b"\0") + struct.pack("<4HI", 3, 0x1234, 0x5678, 1, 0) + b"\0" * 1024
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


def sh(cmd, timeout=60):
    env = session_env()
    try:
        r = subprocess.run(
            ["su", "tester", "-c", cmd],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=timeout,
        )
        return r.returncode, r.stdout.strip()
    except subprocess.TimeoutExpired as e:
        out = (e.stdout or b"").decode("utf-8", "replace") if isinstance(e.stdout, bytes) else (e.stdout or "")
        return 124, f"TIMEOUT({timeout}s): {out[-200:]}"


def sh_out(cmd, timeout=60):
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


def until(pred, timeout=15.0, step=0.25):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        v = pred()
        if v:
            return v
        time.sleep(step)
    return pred()


def focus_el(e):
    eid = e.get("id")
    if isinstance(eid, list) and len(eid) == 2:
        sh(f"infynitae msg focus {eid[0]} {eid[1]}")


def close_all():
    for e in els():
        eid = e.get("id")
        if isinstance(eid, list) and len(eid) == 2:
            sh(f"infynitae msg close {eid[0]} {eid[1]}")
    if not until(lambda: not els(), 6.0, 0.25):
        for e in els():
            eid = e.get("id")
            if isinstance(eid, list) and len(eid) == 2:
                sh(f"infynitae msg force-close {eid[0]} {eid[1]}")
        until(lambda: not els(), 4.0, 0.25)
    time.sleep(0.3)


RESULTS = []


def check(group, name, ok, evidence=""):
    res = "PASS" if ok else "FAIL"
    ev = str(evidence).replace("\t", " ").replace("\n", " | ")[:280]
    RESULTS.append((res, group, name, ev))
    print(f"{res}\t{group}\t{name}\t{ev}", flush=True)
    return ok


def skip(group, name, reason):
    ev = str(reason).replace("\t", " ").replace("\n", " | ")[:280]
    RESULTS.append(("SKIP", group, name, ev))
    print(f"SKIP\t{group}\t{name}\t{ev}", flush=True)


def restart_compositor(ui, group, label="compositor restart"):
    old_pid = compositor_pid()
    ui.chord("ctrl+alt+bs")
    restarted = until(lambda: (p := compositor_pid()) != "" and p != old_pid, 25, 0.4)
    lock_after = until(lambda: locked() and sh_out("pgrep -u tester -x infynitae-lock") != "", 15, 0.3)
    if lock_after:
        ui.text("tester")
        ui.chord("enter")
        until(lambda: not locked() and sh_out("pgrep -u tester -x infynitae-lock") == "", 15, 0.3)
    time.sleep(3.0)
    ok = bool(restarted) and not locked()
    check(group, f"{label} recovers and unlocks cleanly", ok, f"pid {old_pid} -> {compositor_pid()} locked={locked()}")
    return ok


def edge_boxes(ui, chord, typed_text=None, before_open=None):
    """The layout dump of a fresh Edge with the panel of `chord` open. `before_open` runs once that
    Edge is up: a notification sent earlier went to the Edge this one replaces."""
    box = "/tmp/vm-extras-boxes"
    sh(f"rm -f {box}; pkill -u tester -f 'infynitae-supervise.*infynitae-edge'; pkill -u tester -f infynitae-edge; true")
    time.sleep(0.7)
    run_bg(f"INFYNITAE_EDGE_BOXES={box} infynitae-edge")
    time.sleep(1.8)
    if before_open:
        before_open()
    ui.chord(chord)
    until(lambda: os.path.exists(box) and "card " in open(box).read(), 6, 0.2)
    if typed_text:
        ui.text(typed_text, gap=0.05)
        time.sleep(0.8)
    else:
        time.sleep(0.8)
    content = open(box).read() if os.path.exists(box) else ""
    ui.chord("esc")
    time.sleep(0.4)
    sh("infynitae-reload edge >/dev/null 2>&1")
    time.sleep(1.0)
    return content


def make_test_png(path, w=64, h=64):
    raw = b"".join(b"\x00" + b"\x40\x80\xc0\xff" * w for _ in range(h))
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xffffffff)
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)
    os.chown(path, 1000, 1000)


def make_test_wav(path, secs=2.0, freq=440.0):
    sr = 44100
    n = int(sr * secs)
    with wave.open(path, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sr)
        frames = b"".join(struct.pack("<h", int(12000 * math.sin(2 * math.pi * freq * i / sr))) for i in range(n))
        wf.writeframes(frames)
    os.chown(path, 1000, 1000)


def read_proc_ticks(pid):
    try:
        parts = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
        return int(parts[11]) + int(parts[12])
    except Exception:
        return None


def read_proc_rss_mb(pid):
    try:
        for line in open(f"/proc/{pid}/smaps_rollup"):
            if line.startswith("Pss:"):
                return int(line.split()[1]) / 1024.0
    except Exception:
        pass
    try:
        for line in open(f"/proc/{pid}/status"):
            if line.startswith("VmRSS:"):
                return int(line.split()[1]) / 1024.0
    except Exception:
        pass
    return 0.0


def measure_replay_cost(duration=8.0):
    hz = os.sysconf(os.sysconf_names["SC_CLK_TCK"])
    names = ["infynitae-record-stream", "ffmpeg", "gpu-screen-recorder", "gsr-kms-server", "infynitae"]
    def find_pids():
        out = {}
        for d in os.listdir("/proc"):
            if not d.isdigit():
                continue
            try:
                cmd = open(f"/proc/{d}/cmdline", "rb").read().replace(b"\0", b" ").decode("utf-8", "replace").strip()
                comm = open(f"/proc/{d}/comm").read().strip()
            except Exception:
                continue
            if "infynitae-record-stream" in cmd:
                out.setdefault("infynitae-record-stream", []).append(int(d))
            elif cmd.startswith("ffmpeg ") and "infynitae-replay/chunk" in cmd:
                out.setdefault("ffmpeg", []).append(int(d))
            elif comm.startswith("gpu-screen-reco"):
                out.setdefault("gpu-screen-recorder", []).append(int(d))
            elif comm == "gsr-kms-server":
                out.setdefault("gsr-kms-server", []).append(int(d))
            elif comm == "infynitae":
                out.setdefault("infynitae", []).append(int(d))
        return out
    p0 = find_pids()
    t0 = time.monotonic()
    s0 = {pid: read_proc_ticks(pid) for pids in p0.values() for pid in pids}
    time.sleep(duration)
    dt = time.monotonic() - t0
    stats = {}
    for name in names:
        pids = p0.get(name, [])
        if not pids:
            continue
        cpu = 0.0
        mem = 0.0
        for pid in pids:
            t_start = s0.get(pid)
            t_end = read_proc_ticks(pid)
            if t_start is not None and t_end is not None and dt > 0:
                cpu += 100.0 * (t_end - t_start) / (hz * dt)
            mem += read_proc_rss_mb(pid)
        stats[name] = (round(cpu, 2), round(mem, 1))
    return stats


def find_user_procs(match_fn, uid=1000):
    """Scan /proc directly for processes owned by `uid`, avoiding pgrep/su self-matches."""
    found = []
    for d in os.listdir("/proc"):
        if not d.isdigit():
            continue
        try:
            uid_ok = False
            for line in open(f"/proc/{d}/status"):
                if line.startswith("Uid:"):
                    uid_ok = int(line.split()[1]) == uid
                    break
            if not uid_ok:
                continue
            comm = open(f"/proc/{d}/comm").read().strip()
            cmd = open(f"/proc/{d}/cmdline", "rb").read().replace(b"\0", b" ").decode("utf-8", "replace").strip()
        except Exception:
            continue
        if match_fn(comm, cmd):
            found.append((int(d), comm, cmd))
    return found


def quick_row_count(boxes):
    """Count rows in Quick Settings (`hit settings/quick 10`, `11`, `12`, ...)."""
    return sum(1 for l in boxes.splitlines() if re.match(r"^hit settings/quick 1\d ", l))


def search_result_labels(boxes):
    """Only `label apps/results ...` lines (never the `query ...` echo line)."""
    return "\n".join(l for l in boxes.splitlines() if l.startswith("label apps/results "))


def launcher_labels(boxes):
    """Only `label apps/list ...` lines (installed app entries, never open windows or query echo)."""
    return "\n".join(l for l in boxes.splitlines() if l.startswith("label apps/list "))


def update_cmd(args, timeout=600):
    return sh(f"infynitae-update {args} 2>&1", timeout=timeout)


def check_recorder(ui):
    g = "recorder"
    # 1. Absent before install
    b_before = edge_boxes(ui, "super+a")
    s_before = edge_boxes(ui, "super+w", "Replay keeps")
    q_before = quick_row_count(b_before)
    sr_before = search_result_labels(s_before)
    check(g, "before install: recorder binaries and packages absent",
          not os.path.exists(f"{BIN}/infynitae-recorder") and not os.path.exists(f"{BIN}/infynitae-record-stream")
          and sh("pacman -Qq ffmpeg gpu-screen-recorder 2>/dev/null")[0] != 0,
          f"bins={os.path.exists(f'{BIN}/infynitae-recorder')}/{os.path.exists(f'{BIN}/infynitae-record-stream')}")
    check(g, "before install: Quick Settings hides Replay switch",
          q_before == 2, [l for l in b_before.splitlines() if "settings/quick" in l][:6])
    check(g, "before install: launcher search hides Recording settings",
          "Replay keeps" not in sr_before, sr_before[:160])

    # 2. Install --with-recorder
    rc, out = update_cmd("--with-recorder")
    check(g, "infynitae-update --with-recorder succeeds",
          rc == 0 and os.access(f"{BIN}/infynitae-recorder", os.X_OK) and os.access(f"{BIN}/infynitae-record-stream", os.X_OK)
          and sh("pacman -Qi ffmpeg gpu-screen-recorder >/dev/null 2>&1")[0] == 0,
          out[-220:])

    # 3. UI shows Replay switch and Recording settings
    b_after = edge_boxes(ui, "super+a")
    s_after = edge_boxes(ui, "super+w", "Replay keeps")
    q_after = quick_row_count(b_after)
    sr_after = search_result_labels(s_after)
    check(g, "installed: Quick Settings shows Replay switch",
          q_after == q_before + 1, [l for l in b_after.splitlines() if "settings/quick" in l][:8])
    check(g, "installed: launcher search shows Recording settings",
          "Replay keeps" in sr_after, sr_after[:160])

    # 4. Replay buffer runs, measure cost, save clip, continuous recording
    sh("rm -rf ~/Videos/Clips ~/Videos/Recordings")
    sh("infynitae-settings set ENABLE_REPLAY_BUFFER true && infynitae-reload recorder 2>&1")
    sup_up = until(lambda: sh_out("cat $XDG_RUNTIME_DIR/infynitae-recorder-supervisor.pid 2>/dev/null") != "", 10)
    time.sleep(13.0)
    engine = sh_out("cat $XDG_RUNTIME_DIR/infynitae-replay-engine 2>/dev/null || echo none")
    cost = measure_replay_cost(8.0)
    check(g, "replay buffer runs continuously (cost measured)",
          bool(sup_up) and (any(k in cost for k in ("infynitae-record-stream", "ffmpeg", "gpu-screen-recorder"))),
          f"engine={engine} cpu%_pssMB={cost}")

    rc_clip, out_clip = sh("infynitae-recorder replay-save 2>&1", timeout=30)
    time.sleep(1.5)
    clip_file = sh_out("ls -1t ~/Videos/Clips/*.mp4 2>/dev/null | head -1")
    clip_probe = sh_out(f"ffprobe -v error -select_streams v:0 -show_entries stream=width,height -of csv=p=0 '{clip_file}' 2>&1") if clip_file else ""
    check(g, "replay-save produces valid MP4 clip",
          rc_clip == 0 and bool(clip_file) and "," in clip_probe,
          f"rc={rc_clip} file={clip_file} probe={clip_probe} out={out_clip[:100]}")

    rc_rs, out_rs = sh("infynitae-recorder record-start 2>&1", timeout=20)
    time.sleep(3.5)
    rc_rp, out_rp = sh("infynitae-recorder record-stop 2>&1", timeout=20)
    rec_file = sh_out("ls -1t ~/Videos/Recordings/*.mp4 2>/dev/null | head -1")
    rec_probe = sh_out(f"ffprobe -v error -select_streams v:0 -show_entries stream=width,height -of csv=p=0 '{rec_file}' 2>&1") if rec_file else ""
    sup_still = sh("kill -0 $(cat $XDG_RUNTIME_DIR/infynitae-recorder-supervisor.pid) 2>/dev/null")[0] == 0
    check(g, "continuous recording produces valid MP4 without killing replay",
          rc_rs == 0 and rc_rp == 0 and bool(rec_file) and "," in rec_probe and sup_still,
          f"file={rec_file} probe={rec_probe} sup_still={sup_still}")

    # 5. Survives reload + compositor restart with ONE supervisor
    rc_rel, _ = sh("infynitae-reload all 2>&1", timeout=40)
    time.sleep(2.5)
    sups_rel = find_user_procs(lambda comm, cmd: "infynitae-recorder supervisor" in cmd)
    check(g, "survives infynitae-reload all with single supervisor",
          rc_rel == 0 and len(sups_rel) == 1, f"rc={rc_rel} supervisors={len(sups_rel)} {sups_rel}")

    restart_compositor(ui, g)
    time.sleep(4.0)
    sups_rst = find_user_procs(lambda comm, cmd: "infynitae-recorder supervisor" in cmd)
    eng_alive = bool(find_user_procs(lambda comm, cmd: "infynitae-record-stream" in cmd or comm.startswith("gpu-screen-reco")))
    check(g, "survives compositor restart with single supervisor and live capture",
          len(sups_rst) == 1 and eng_alive, f"supervisors={len(sups_rst)} eng_alive={eng_alive} {sups_rst}")

    # 6. Removal --without-recorder
    rc_rm, out_rm = update_cmd("--without-recorder")
    time.sleep(1.5)
    procs_left = find_user_procs(lambda comm, cmd: any(x in cmd for x in (
        "infynitae-recorder", "infynitae-record-stream", "gpu-screen-recorder", "infynitae-replay/chunk"
    )))
    b_rm = edge_boxes(ui, "super+a")
    s_rm = edge_boxes(ui, "super+w", "Replay keeps")
    q_rm = quick_row_count(b_rm)
    sr_rm = search_result_labels(s_rm)
    check(g, "infynitae-update --without-recorder removes binaries, packages and stops services",
          rc_rm == 0 and not os.path.exists(f"{BIN}/infynitae-recorder")
          and not os.path.exists(f"{BIN}/infynitae-record-stream")
          and sh("pacman -Qq gpu-screen-recorder 2>/dev/null")[0] != 0
          and not procs_left,
          f"rc={rc_rm} procs={procs_left} out={out_rm[-160:]}")
    check(g, "after removal: Quick Settings and search hide recorder UI",
          q_rm == q_before and "Replay keeps" not in sr_rm,
          f"quick_rows={q_rm} (want {q_before}) search={sr_rm[:100]}")
    sh("infynitae-reload all >/dev/null 2>&1")
    time.sleep(1.0)
    after_rel = find_user_procs(lambda comm, cmd: "infynitae-recorder" in cmd or "infynitae-record-stream" in cmd)
    check(g, "after removal: infynitae-reload all does not spawn checkout recorder",
          not after_rel, f"procs={after_rel}")
    sh("infynitae-settings set ENABLE_REPLAY_BUFFER false >/dev/null 2>&1")


def check_files(ui):
    g = "files"
    check(g, "before install: thunar and xarchiver absent",
          sh("pacman -Qq thunar xarchiver 2>/dev/null")[0] != 0, "")
    rc, out = update_cmd("--with-files")
    check(g, "infynitae-update --with-files installs packages cleanly",
          rc == 0 and sh("pacman -Qi thunar tumbler ffmpegthumbnailer poppler-glib thunar-archive-plugin xarchiver gvfs-mtp >/dev/null 2>&1")[0] == 0,
          out[-220:])
    mime_dir = sh_out("gio mime inode/directory 2>&1 | head -1")
    mime_zip = sh_out("gio mime application/zip 2>&1 | head -1")
    check(g, "keeps infynitae-files for folders and registers xarchiver for archives",
          "infynitae-files.desktop" in mime_dir and "xarchiver.desktop" in mime_zip,
          f"dir={mime_dir} zip={mime_zip}")

    close_all()
    run_bg("thunar /tmp")
    th_win = until(lambda: any("thunar" in str(e.get("app_id", "")).lower() for e in els()), 10)
    check(g, "thunar opens Wayland window", bool(th_win), [e.get("app_id") for e in els()])
    close_all()

    rc_tumb, out_tumb = sh("gdbus call --session --dest org.freedesktop.thumbnails.Thumbnailer1 --object-path /org/freedesktop/thumbnails/Thumbnailer1 --method org.freedesktop.thumbnails.Thumbnailer1.GetSupported 2>&1", timeout=15)
    check(g, "tumbler thumbnailer D-Bus service responds", rc_tumb == 0 and "image/png" in out_tumb, out_tumb[:140])

    # FILE_MANAGER=thunar switches Super+E
    sh("infynitae-settings set FILE_MANAGER thunar")
    ui.chord("super+e")
    th_e = until(lambda: any("thunar" in str(e.get("app_id", "")).lower() for e in els()), 8)
    check(g, "FILE_MANAGER=thunar opens Thunar on Super+E", bool(th_e), [e.get("app_id") for e in els()])
    close_all()
    sh("infynitae-settings set FILE_MANAGER auto")

    sh("infynitae-reload all >/dev/null 2>&1")
    restart_compositor(ui, g)
    run_bg("thunar /tmp")
    th_win2 = until(lambda: any("thunar" in str(e.get("app_id", "")).lower() for e in els()), 10)
    check(g, "thunar opens after reload and compositor restart", bool(th_win2), [e.get("app_id") for e in els()])
    close_all()

    rc_rm, out_rm = update_cmd("--without-files")
    mime_after = sh_out("cat ~/.config/mimeapps.list 2>/dev/null || true")
    mime_dir2 = sh_out("gio mime inode/directory 2>&1 | head -1")
    check(g, "infynitae-update --without-files removes packages and cleans mimeapps",
          rc_rm == 0 and sh("pacman -Qq thunar xarchiver 2>/dev/null")[0] != 0
          and "thunar.desktop" not in mime_after and "xarchiver.desktop" not in mime_after
          and "infynitae-files.desktop" in mime_dir2,
          f"rc={rc_rm} dir={mime_dir2} out={out_rm[-140:]}")


def check_viewers(ui):
    g = "viewers"
    check(g, "before install: celluloid, ristretto, mousepad absent",
          sh("pacman -Qq celluloid ristretto mousepad 2>/dev/null")[0] != 0, "")
    rc, out = update_cmd("--with-viewers")
    check(g, "infynitae-update --with-viewers installs packages",
          rc == 0 and sh("pacman -Qi celluloid ristretto mousepad >/dev/null 2>&1")[0] == 0, out[-220:])
    m_txt = sh_out("gio mime text/plain 2>&1 | head -1")
    m_png = sh_out("gio mime image/png 2>&1 | head -1")
    m_mp4 = sh_out("gio mime video/mp4 2>&1 | head -1")
    check(g, "registers MIME defaults for text, image and video",
          "mousepad" in m_txt.lower() and "ristretto" in m_png.lower() and "celluloid" in m_mp4.lower(),
          f"txt={m_txt} png={m_png} mp4={m_mp4}")

    sh("printf 'hello viewers\\n' > /tmp/vm-view.txt")
    make_test_png("/tmp/vm-view.png")
    make_test_wav("/tmp/vm-view.wav", secs=3.0)
    for label, cmd, needle in [
        ("mousepad opens text via xdg-open", "xdg-open /tmp/vm-view.txt", "mousepad"),
        ("ristretto opens PNG via xdg-open", "xdg-open /tmp/vm-view.png", "ristretto"),
        ("celluloid opens audio via xdg-open", "xdg-open /tmp/vm-view.wav", "celluloid"),
    ]:
        close_all()
        run_bg(cmd)
        ok = until(lambda: any(needle in str(e.get("app_id", "")).lower() or needle in str(e.get("title", "")).lower() for e in els()), 10)
        check(g, label, bool(ok), [e.get("app_id") for e in els()])
        close_all()

    sh("infynitae-reload all >/dev/null 2>&1")
    restart_compositor(ui, g)
    run_bg("xdg-open /tmp/vm-view.txt")
    ok2 = until(lambda: any("mousepad" in str(e.get("app_id", "")).lower() for e in els()), 10)
    check(g, "mousepad opens after reload and compositor restart", bool(ok2), [e.get("app_id") for e in els()])
    close_all()

    rc_rm, out_rm = update_cmd("--without-viewers")
    ma = sh_out("cat ~/.config/mimeapps.list 2>/dev/null || true")
    check(g, "infynitae-update --without-viewers removes packages and stale mime defaults",
          rc_rm == 0 and sh("pacman -Qq celluloid ristretto mousepad 2>/dev/null")[0] != 0
          and not any(x in ma for x in ("mousepad.desktop", "ristretto.desktop", "Celluloid.desktop")),
          f"rc={rc_rm} out={out_rm[-140:]}")


def check_gamemode(ui):
    g = "gamemode"
    s_before = edge_boxes(ui, "super+w", "Game mode")
    sr_before = search_result_labels(s_before)
    check(g, "before install: gamemode absent and Game mode setting hidden",
          sh("pacman -Qq gamemode 2>/dev/null")[0] != 0 and "Game mode" not in sr_before,
          sr_before[:160])

    rc, out = update_cmd("--with-gamemode")
    in_grp = sh("grep -E '^gamemode:.*\\btester\\b' /etc/group >/dev/null 2>&1")[0] == 0
    check(g, "infynitae-update --with-gamemode installs package and adds user to gamemode group",
          rc == 0 and sh("pacman -Qi gamemode >/dev/null 2>&1")[0] == 0 and in_grp,
          f"rc={rc} group={in_grp} out={out[-160:]}")

    s_after = edge_boxes(ui, "super+w", "Game mode")
    sr_after = search_result_labels(s_after)
    check(g, "installed: Game mode setting appears in search",
          "Game mode" in sr_after, sr_after[:160])

    def test_dbus(label):
        rc_gm, out_gm = sh(
            "sleep 20 & p=$!; "
            "r1=$(gdbus call --session --dest com.feralinteractive.GameMode --object-path /com/feralinteractive/GameMode --method com.feralinteractive.GameMode.RegisterGame $p 2>&1); "
            "q1=$(gdbus call --session --dest com.feralinteractive.GameMode --object-path /com/feralinteractive/GameMode --method com.feralinteractive.GameMode.QueryStatus $p 2>&1); "
            "r2=$(gdbus call --session --dest com.feralinteractive.GameMode --object-path /com/feralinteractive/GameMode --method com.feralinteractive.GameMode.UnregisterGame $p 2>&1); "
            "kill $p 2>/dev/null || true; "
            "echo \"r1=$r1 q1=$q1 r2=$r2\"",
            timeout=20,
        )
        check(g, label, rc_gm == 0 and "(0,)" in out_gm and ("(1,)" in out_gm or "(2,)" in out_gm), out_gm)

    test_dbus("gamemoded D-Bus RegisterGame/QueryStatus/UnregisterGame works")
    sh("infynitae-reload all >/dev/null 2>&1")
    restart_compositor(ui, g)
    test_dbus("gamemoded works after reload and compositor restart")

    rc_rm, out_rm = update_cmd("--without-gamemode")
    s_rm = edge_boxes(ui, "super+w", "Game mode")
    sr_rm = search_result_labels(s_rm)
    gm_left = find_user_procs(lambda comm, cmd: comm == "gamemoded")
    check(g, "infynitae-update --without-gamemode removes package, stops daemon, hides setting",
          rc_rm == 0 and sh("pacman -Qq gamemode 2>/dev/null")[0] != 0
          and not gm_left and "Game mode" not in sr_rm,
          f"rc={rc_rm} daemons={gm_left} search={sr_rm[:100]} out={out_rm[-140:]}")


def check_edge_card_extra(ui, extra, panel_token, card_id, setup_fn, data_hit, cleanup_fn, before_open=None):
    """`data_hit` is the id of a hit the card draws only when it has something to show."""
    g = extra
    cfg_orig = open(CFG).read()
    try:
        sh(f"infynitae-settings set PANEL_CONTROL 'SUPER+A bottom right hover clock volume {panel_token} dnd replay session'")
        sh("infynitae-reload edge >/dev/null 2>&1")
        time.sleep(1.0)
        b_before = edge_boxes(ui, "super+a")
        check(g, f"before install: {card_id} hidden with no broken card",
              f"card {card_id} " not in b_before and "not installed" not in b_before.lower(),
              [l for l in b_before.splitlines() if l.startswith("card ")])

        rc, out = update_cmd(f"--with-{extra}")
        check(g, f"infynitae-update --with-{extra} rebuilds Edge and succeeds", rc == 0, out[-200:])

        setup_fn()
        b_on = edge_boxes(ui, "super+a", before_open=before_open)
        check(g, f"installed: {card_id} card renders with data",
              f"card {card_id} " in b_on and f"hit {card_id} {data_hit} " in b_on,
              [l for l in b_on.splitlines() if card_id in l or l.startswith("card ")][:8])

        sh("infynitae-reload all >/dev/null 2>&1")
        restart_compositor(ui, g)
        b_rst = edge_boxes(ui, "super+a")
        check(g, f"survives reload and compositor restart: {card_id} still renders",
              f"card {card_id} " in b_rst,
              [l for l in b_rst.splitlines() if l.startswith("card ")][:8])

        rc_rm, out_rm = update_cmd(f"--without-{extra}")
        b_rm = edge_boxes(ui, "super+a")
        check(g, f"infynitae-update --without-{extra} removes card cleanly without broken placeholder",
              rc_rm == 0 and f"card {card_id} " not in b_rm and "not installed" not in b_rm.lower(),
              f"rc={rc_rm} cards={[l for l in b_rm.splitlines() if l.startswith('card ')]}")
    finally:
        cleanup_fn()
        open(CFG, "w").write(cfg_orig)
        os.chown(CFG, 1000, 1000)
        sh("infynitae-reload edge >/dev/null 2>&1")


def check_games(ui):
    def setup():
        steam = f"{HOME}/.local/share/Steam/steamapps"
        sh(f"mkdir -p {steam}")  # as the user: umu later writes beside it
        with open(f"{steam}/libraryfolders.vdf", "w") as f:
            f.write(f'"libraryfolders"\n{{\n\t"0"\n\t{{\n\t\t"path"\t\t"{HOME}/.local/share/Steam"\n\t\t"apps"\n\t\t{{\n\t\t\t"440"\t\t"1"\n\t\t}}\n\t}}\n}}\n')
        with open(f"{steam}/appmanifest_440.acf", "w") as f:
            f.write('"AppState"\n{\n\t"appid"\t\t"440"\n\t"name"\t\t"Team Fortress 2"\n\t"StateFlags"\t\t"4"\n\t"LastPlayed"\t\t"1733000000"\n}\n')
    def cleanup():
        sh("rm -rf ~/.local/share/Steam")
    check_edge_card_extra(ui, "games", "steam/games", "steam/games", setup, 0, cleanup)


def check_music(ui):
    def setup():
        # A minimal MPRIS player, built here: the desktop's own build already needs cc and GIO, and
        # a package from a mirror may be missing (404), which looked like a missing card.
        src = r'''
#include <gio/gio.h>
static const char *status = "Playing";
static const char XML[] =
"<node><interface name='org.mpris.MediaPlayer2'>"
"<property name='Identity' type='s' access='read'/>"
"<property name='DesktopEntry' type='s' access='read'/></interface>"
"<interface name='org.mpris.MediaPlayer2.Player'>"
"<property name='PlaybackStatus' type='s' access='read'/>"
"<property name='Metadata' type='a{sv}' access='read'/>"
"<property name='Position' type='x' access='read'/>"
"<method name='PlayPause'/></interface></node>";
static GVariant *get(GDBusConnection *c, const char *sender, const char *path, const char *iface,
                     const char *prop, GError **err, gpointer d) {
    if (g_str_equal(prop, "Identity")) return g_variant_new_string("VM Player");
    if (g_str_equal(prop, "DesktopEntry")) return g_variant_new_string("vm-player");
    if (g_str_equal(prop, "PlaybackStatus")) return g_variant_new_string(status);
    if (g_str_equal(prop, "Position")) return g_variant_new_int64(15000000);
    const char *artists[] = {"VM Synth", NULL};
    GVariantBuilder b;
    g_variant_builder_init(&b, G_VARIANT_TYPE("a{sv}"));
    g_variant_builder_add(&b, "{sv}", "xesam:title", g_variant_new_string("Test Sonata"));
    g_variant_builder_add(&b, "{sv}", "xesam:artist", g_variant_new_strv(artists, -1));
    g_variant_builder_add(&b, "{sv}", "mpris:length", g_variant_new_int64(180000000));
    return g_variant_builder_end(&b);
}
static void call(GDBusConnection *c, const char *sender, const char *path, const char *iface,
                 const char *method, GVariant *args, GDBusMethodInvocation *inv, gpointer d) {
    status = g_str_equal(status, "Playing") ? "Paused" : "Playing";
    g_dbus_method_invocation_return_value(inv, NULL);
}
static const GDBusInterfaceVTable VTABLE = {call, get, NULL};
static void on_bus(GDBusConnection *c, const char *name, gpointer d) {
    GDBusNodeInfo *info = g_dbus_node_info_new_for_xml(XML, NULL);
    for (int i = 0; info->interfaces[i]; i++)
        g_dbus_connection_register_object(c, "/org/mpris/MediaPlayer2", info->interfaces[i],
                                          &VTABLE, NULL, NULL, NULL);
}
int main(void) {
    g_bus_own_name(G_BUS_TYPE_SESSION, "org.mpris.MediaPlayer2.vmplayer", 0, on_bus, NULL, NULL,
                   NULL, NULL);
    g_main_loop_run(g_main_loop_new(NULL, FALSE));
}
'''
        open("/tmp/vm-mpris.c", "w").write(src)
        rc, out = sh("cc -o /tmp/vm-mpris /tmp/vm-mpris.c $(pkg-config --cflags --libs gio-2.0)")
        run_bg("/tmp/vm-mpris")
        up = until(lambda: "Test Sonata" in sh_out(
            "gdbus call --session --dest org.mpris.MediaPlayer2.vmplayer"
            " --object-path /org/mpris/MediaPlayer2 --method org.freedesktop.DBus.Properties.Get"
            " org.mpris.MediaPlayer2.Player Metadata 2>&1"), 8)
        check("music", "the test's player answers on the session bus", rc == 0 and up, out[-200:])
    def cleanup():
        sh("pkill -u tester -x vm-mpris; rm -f /tmp/vm-mpris /tmp/vm-mpris.c")
    check_edge_card_extra(ui, "music", "media", "music/playing", setup, 5, cleanup)


def check_chat(ui):
    def setup():
        apps = f"{HOME}/.local/share/applications"
        os.makedirs(apps, exist_ok=True)
        with open(f"{apps}/discord.desktop", "w") as f:
            f.write("[Desktop Entry]\nType=Application\nName=Discord\nExec=true\n")
        os.chown(f"{apps}/discord.desktop", 1000, 1000)
        sh("infynitae-reload edge >/dev/null 2>&1")
        time.sleep(1.5)
    def notify():
        sh('notify-send -a Discord "Alice" "Hello from chat extra"')
        time.sleep(0.5)
    def cleanup():
        sh("rm -f ~/.local/share/applications/discord.desktop")
    check_edge_card_extra(ui, "chat", "discord/messages", "discord/messages", setup, 10, cleanup, before_open=notify)


def files_menu(ui, path, letter):
    """Files with `path` selected: opens its menu, goes to the row starting with `letter`, Enter.
    "a" is "Add to apps", "r" is "Remove from apps". Files stays open: it does the work."""
    close_all()
    run_bg(f"infynitae-files --select '{path}'")
    win = until(lambda: next((e for e in els() if e.get("app_id") == "infynitae-files"), None), 10)
    if win:
        focus_el(win)
    time.sleep(1.2)
    ui.chord("menu")
    time.sleep(0.5)
    ui.text(letter, gap=0.05)
    time.sleep(0.3)
    ui.chord("enter")
    time.sleep(0.5)
    return win


def added_entry(path):
    """(entry file, its fields) of the launcher entry Files made for `path`, or (None, {})."""
    for entry in glob.glob(f"{HOME}/.local/share/applications/infynitae-added-*.desktop"):
        fields = dict(l.split("=", 1) for l in open(entry).read().splitlines() if "=" in l)
        if fields.get("X-Infynitae-File") == path:
            return entry, fields
    return None, {}


def add_to_apps(ui, path, timeout=20, confirm=False, during=None):
    files_menu(ui, path, "a")
    if confirm:
        ui.chord("enter")  # an AppImage asks first: Enter is "Add"
    if during:
        during()
    until(lambda: added_entry(path)[0], timeout, 0.5)
    return added_entry(path)


def remove_from_apps(ui, path, timeout=20):
    files_menu(ui, path, "r")
    return bool(until(lambda: not added_entry(path)[0], timeout, 0.5))


def open_from_launcher(ui, name, opened, timeout=40):
    """Whether the launcher lists `name`, and what `opened` says after Enter on it."""
    close_all()
    labels = launcher_labels(edge_boxes(ui, "super+w", name))
    ui.chord("super+w")
    time.sleep(0.8)
    ui.text(name, gap=0.05)
    time.sleep(0.8)
    ui.chord("enter")
    return name in labels, until(opened, timeout, 0.5)


def window(text):
    """The first window whose app id or title contains `text`. Not a Files window: its title is
    the folder it shows, which can have the app's name."""
    return next((e for e in els() if e.get("app_id") != "infynitae-files" and text in f"{e.get('app_id')} {e.get('title')}".lower()), None)


def windows():
    return [(e.get("app_id"), e.get("title")) for e in els()]


def icon_exists(fields):
    icon = fields.get("Icon", "")
    return icon.startswith("/") and os.path.exists(icon) and os.path.getsize(icon) > 0


def waydroid_ready(g):
    """Android's images downloaded and the container running. True when they are."""
    if sh("grep -q binder /proc/filesystems || modprobe binder_linux 2>/dev/null")[0] != 0:
        return check(g, "android (waydroid): kernel binder support available", False, "no binderfs / binder_linux in guest kernel")
    # In a software-rendered QEMU VM (virtio-vga without 3D virgl), Waydroid's default
    # gbm/mesa EGL fails to boot SurfaceFlinger; set software swiftshader in base props.
    rc_wi, out_wi = sh(
        "{ [ -d /var/lib/waydroid/rootfs ] || sudo waydroid init -s VANILLA 2>&1; } "
        "&& sudo sed -i -e 's/^ro.hardware.gralloc=.*/ro.hardware.gralloc=default/' "
        "-e 's/^ro.hardware.egl=.*/ro.hardware.egl=swiftshader/' /var/lib/waydroid/waydroid_base.prop "
        "&& (grep -q '^ro.hardware.gralloc=' /var/lib/waydroid/waydroid_base.prop || echo 'ro.hardware.gralloc=default' | sudo tee -a /var/lib/waydroid/waydroid_base.prop >/dev/null) "
        "&& (grep -q '^ro.hardware.egl=' /var/lib/waydroid/waydroid_base.prop || echo 'ro.hardware.egl=swiftshader' | sudo tee -a /var/lib/waydroid/waydroid_base.prop >/dev/null) "
        "&& sudo systemctl enable --now waydroid-container 2>&1",
        timeout=3600,  # about 1 GB of images from a slow mirror
    )
    return check(g, "android (waydroid): waydroid init and container start",
                 rc_wi == 0 and os.path.isdir("/var/lib/waydroid/rootfs"), out_wi[-200:])


def check_foreign_apps(ui):
    g = "foreign-apps"
    check(g, "before install: foreign-apps binaries and handlers absent",
          not any(os.path.exists(f"{BIN}/{b}") for b in ("infynitae-windows-run", "infynitae-android-run", "infynitae-sandbox-socket", "infynitae-winapp"))
          and not os.path.exists(f"{HOME}/.local/share/applications/infynitae-winapp.desktop"),
          "clean default")

    rc, out = update_cmd("--with-foreign-apps", timeout=900)
    multilib = sh("grep -q '^\\[multilib\\]' /etc/pacman.conf")[0] == 0
    pkgs_ok = sh("pacman -Qi bubblewrap fuse2 libsm waydroid flatpak umu-launcher lib32-mesa >/dev/null 2>&1")[0] == 0
    bins_ok = all(os.access(f"{BIN}/{b}", os.X_OK) for b in ("infynitae-windows-run", "infynitae-android-run", "infynitae-sandbox-socket", "infynitae-winapp"))
    flathub = "flathub" in sh_out("flatpak remotes --user 2>&1")
    handlers_ok = all(os.path.exists(f"{HOME}/.local/share/applications/{d}") for d in ("infynitae-winapp.desktop", "infynitae-windows-run.desktop", "infynitae-android-run.desktop"))
    check(g, "infynitae-update --with-foreign-apps installs multilib, 32-bit drivers, umu, bwrap, waydroid, flatpak, Flathub and handlers",
          rc == 0 and multilib and pkgs_ok and bins_ok and flathub and handlers_ok,
          f"rc={rc} multilib={multilib} pkgs={pkgs_ok} bins={bins_ok} flathub={flathub} handlers={handlers_ok} tail={out[-120:]}")

    # Check winapp watcher started
    watchers = find_user_procs(lambda comm, cmd: "infynitae-winapp watch" in cmd)
    check(g, "infynitae-winapp watch runs after install", len(watchers) == 1, f"watchers={len(watchers)} {watchers}")

    # Download official test files into ~/Downloads
    sh("mkdir -p ~/Downloads ~/Windows ~/Apps")
    rc_dl1, _ = sh(f"curl -fsSL -o ~/Downloads/7z2606-x64.msi '{OFFICIAL_7ZIP_MSI}' 2>&1", timeout=120)
    rc_dl2, _ = sh(f"curl -fsSL -o ~/Downloads/npp-portable.zip '{OFFICIAL_NPP_PORTABLE_ZIP}' 2>&1 && mkdir -p ~/Apps/NotepadPP && unzip -qo ~/Downloads/npp-portable.zip -d ~/Apps/NotepadPP 2>&1", timeout=120)
    rc_dl3, _ = sh(f"curl -fsSL -o ~/Downloads/markor.apk '{OFFICIAL_MARKOR_APK}' 2>&1", timeout=120)
    if rc_dl2 != 0:
        # install unzip if missing and retry
        subprocess.run(["pacman", "-S", "--needed", "--noconfirm", "unzip"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        rc_dl2, _ = sh("mkdir -p ~/Apps/NotepadPP && unzip -qo ~/Downloads/npp-portable.zip -d ~/Apps/NotepadPP 2>&1", timeout=60)
    check(g, "downloaded official 7-Zip MSI, Notepad++ portable EXE and Markor APK",
          rc_dl1 == 0 and rc_dl2 == 0 and rc_dl3 == 0 and os.path.exists(f"{HOME}/Apps/NotepadPP/notepad++.exe"),
          f"7zip={rc_dl1} npp={rc_dl2} markor={rc_dl3}")

    # --- 1. Windows .msi installer via infynitae-winapp ---
    if rc_dl1 == 0 and pkgs_ok:
        rc_msi, out_msi = sh("infynitae-winapp run ~/Downloads/7z2606-x64.msi /qn 2>&1", timeout=600)
        desktop_7z = until(lambda: glob.glob(f"{HOME}/.local/share/applications/infynitae-winapp-*7-zip*.desktop"), 15, 0.5)
        entry_txt = open(desktop_7z[0]).read() if desktop_7z else ""
        icon_m = re.search(r"^Icon=(.+)$", entry_txt, re.M)
        icon_ok = bool(icon_m and os.path.exists(icon_m.group(1)) and open(icon_m.group(1), "rb").read(8) == b"\x89PNG\r\n\x1a\n")
        check(g, "winapp: 7-Zip MSI installs and watcher creates .desktop with PNG icon",
              rc_msi == 0 and bool(desktop_7z) and icon_ok,
              f"rc={rc_msi} desktop={desktop_7z} icon_ok={icon_ok} tail={out_msi[-140:]}")

        # Launcher lists 7-Zip
        l_boxes = edge_boxes(ui, "super+w", "7-Zip")
        l_lbls = launcher_labels(l_boxes)
        check(g, "winapp: 7-Zip appears in launcher", "7-Zip" in l_lbls, l_lbls[:160])

        # Open 7-Zip File Manager via its Exec=
        exec_m = re.search(r"^Exec=(.+)$", entry_txt, re.M)
        close_all()
        if exec_m:
            run_bg(exec_m.group(1))
            z_win = until(lambda: any("7z" in str(e.get("app_id", "")).lower() or "7-zip" in str(e.get("title", "")).lower() for e in els()), 25, 0.5)
        else:
            z_win = False
        check(g, "winapp: 7-Zip File Manager opens window on canvas", bool(z_win),
              [(e.get("app_id"), e.get("title")) for e in els()])
        close_all()
        # Wait for 7zFM / umu-run in ~/Games/Windows to finish exiting before running the next command
        until(lambda: not find_user_procs(lambda comm, cmd: "7zFM" in cmd or "umu-run" in cmd), 15, 0.5)

        # Shared folder open/save via installed 7z.exe in ~/Games/Windows
        sh("printf 'shared-winapp-data\\n' > ~/Windows/in.txt && rm -rf ~/Windows/out.zip ~/Windows/extracted")
        rc_io, out_io = sh(
            "infynitae-winapp run ~/Games/Windows/drive_c/Program\\ Files/7-Zip/7z.exe a 'Z:\\home\\tester\\Windows\\out.zip' 'Z:\\home\\tester\\Windows\\in.txt' 2>&1 "
            "&& infynitae-winapp run ~/Games/Windows/drive_c/Program\\ Files/7-Zip/7z.exe x -y '-oZ:\\home\\tester\\Windows\\extracted' 'Z:\\home\\tester\\Windows\\out.zip' 2>&1",
            timeout=120,
        )
        io_ok = rc_io == 0 and os.path.exists(f"{HOME}/Windows/extracted/in.txt") and open(f"{HOME}/Windows/extracted/in.txt").read().strip() == "shared-winapp-data"
        check(g, "winapp: file open/save in shared folder ~/Windows works", io_ok, f"rc={rc_io} tail={out_io[-140:]}")

        # Sound output check inside Wine/Proton: Proton ships no media player, so a Windows Python
        # plays the file through winmm.
        make_test_wav(f"{HOME}/Windows/beep.wav", secs=5.0)
        rc_py, out_py = sh(f"curl -fsSL -o ~/Downloads/winpython.zip '{OFFICIAL_PYTHON_EMBED_ZIP}' 2>&1 && unzip -qo ~/Downloads/winpython.zip -d ~/Apps/WinPython 2>&1", timeout=120)
        with open(f"{HOME}/Windows/beep.py", "w") as f:
            f.write("import winsound\nwinsound.PlaySound(r'Z:\\home\\tester\\Windows\\beep.wav', winsound.SND_FILENAME)\n")
        run_bg("infynitae-winapp run ~/Apps/WinPython/python.exe 'Z:\\home\\tester\\Windows\\beep.py' >/tmp/vm-winsound.log 2>&1")
        snd_seen = until(lambda: "Sink Input" in sh_out("pactl list sink-inputs 2>&1"), 40, 0.25)
        check(g, "winapp: sound plays through PipeWire/PulseAudio", bool(snd_seen),
              sh_out("pactl list short sink-inputs 2>&1") + f" python={rc_py} {out_py[-60:]} log=" + sh_out("tail -n 3 /tmp/vm-winsound.log 2>&1")[-140:])
        until(lambda: not find_user_procs(lambda comm, cmd: "beep.py" in cmd or "umu-run" in cmd), 20, 0.5)
        close_all()

        # Uninstall 7-Zip MSI -> removes .desktop, icon, and installed Program Files
        rc_un, out_un = sh(
            "infynitae-winapp run ~/Games/Windows/drive_c/windows/system32/msiexec.exe /x 'Z:\\home\\tester\\Downloads\\7z2606-x64.msi' /qn 2>&1",
            timeout=180,
        )
        gone_entry = until(lambda: not glob.glob(f"{HOME}/.local/share/applications/infynitae-winapp-*7-zip*.desktop"), 15, 0.5)
        gone_icon = not (icon_m and os.path.exists(icon_m.group(1)))
        gone_data = not os.path.exists(f"{HOME}/Games/Windows/drive_c/Program Files/7-Zip/7zFM.exe")
        check(g, "winapp: uninstall removes launcher entry, icon and installed data",
              rc_un == 0 and bool(gone_entry) and gone_icon and gone_data,
              f"rc={rc_un} entry_gone={gone_entry} icon_gone={gone_icon} data_gone={gone_data} tail={out_un[-100:]}")

    # --- 2. Portable .exe via Files "Add to apps" + infynitae-windows-run (sandboxed) ---
    if rc_dl2 == 0 and pkgs_ok:
        f_el = files_menu(ui, f"{HOME}/Apps/NotepadPP/notepad++.exe", "a")
        added_npp = until(lambda: glob.glob(f"{HOME}/.local/share/applications/infynitae-added-notepad*.desktop"), 12, 0.3)
        npp_txt = open(added_npp[0]).read() if added_npp else ""
        npp_icon_m = re.search(r"^Icon=(.+)$", npp_txt, re.M)
        npp_icon_ok = bool(npp_icon_m and os.path.exists(npp_icon_m.group(1)) and open(npp_icon_m.group(1), "rb").read(8) == b"\x89PNG\r\n\x1a\n")
        npp_pfx_m = re.search(r"^X-Infynitae-Prefix=(.+)$", npp_txt, re.M)
        check(g, "Add to apps (portable .exe): creates .desktop with PE name and PNG icon",
              bool(f_el) and bool(added_npp) and "Notepad++" in npp_txt and npp_icon_ok,
              f"desktop={added_npp} icon_ok={npp_icon_ok} all_added={glob.glob(f'{HOME}/.local/share/applications/infynitae-added-*.desktop')}")
        close_all()

        # Verify in launcher
        l_npp = edge_boxes(ui, "super+w", "Notepad")
        l_npp_lbls = launcher_labels(l_npp)
        check(g, "Add to apps (portable .exe): Notepad++ appears in launcher",
              "Notepad" in l_npp_lbls, l_npp_lbls[:160])

        # Launch via its Exec= (infynitae-windows-run sandboxed)
        npp_exec_m = re.search(r"^Exec=(.+)$", npp_txt, re.M)
        sh("printf 'hello-from-shared\\n' > ~/Windows/npp-test.txt")
        if npp_exec_m:
            # First run initializes GE-Proton + sandboxed C: drive (may take a few minutes)
            run_bg(f"{npp_exec_m.group(1)} 'Z:\\home\\tester\\Windows\\npp-test.txt' >/tmp/vm-npp.log 2>&1")
            npp_win = until(lambda: any("notepad" in str(e.get("title", "")).lower() or "notepad" in str(e.get("app_id", "")).lower() for e in els()), 360, 2.0)
        else:
            npp_win = False
        check(g, "windows-run (sandboxed): portable Notepad++ opens window with shared file",
              bool(npp_win), f"{[(e.get('app_id'), e.get('title')) for e in els()]} log=" + sh_out("grep -av MESA /tmp/vm-npp.log | tail -n 3")[-200:])
        close_all()
        sh("pkill -u tester -f 'notepad\\+\\+\\.exe' || true")
        until(lambda: not find_user_procs(lambda comm, cmd: "notepad++" in cmd or "umu-run" in cmd), 15, 0.5)

        # Remove from apps via Files GUI context menu (Menu -> 'r' -> Remove from apps -> Enter)
        files_menu(ui, f"{HOME}/Apps/NotepadPP/notepad++.exe", "r")
        removed_npp = until(lambda: not glob.glob(f"{HOME}/.local/share/applications/infynitae-added-notepad*.desktop"), 15, 0.5)
        pfx_path = f"{HOME}/.local/share/infynitae/windows/{npp_pfx_m.group(1)}" if npp_pfx_m else ""
        pfx_gone = bool(npp_pfx_m) and (not os.path.exists(pfx_path))
        icon_gone = bool(npp_icon_m) and (not os.path.exists(npp_icon_m.group(1)))
        check(g, "Remove from apps (portable .exe): removes entry, icon and prefix data",
              bool(added_npp) and bool(removed_npp) and icon_gone and pfx_gone,
              f"had_entry={bool(added_npp)} entry_gone={removed_npp} icon_gone={icon_gone} pfx_gone={pfx_gone} pfx={pfx_path}")
        close_all()

    # --- 3. Android .apk via Waydroid + infynitae-android-run + Add to apps ---
    if rc_dl3 == 0 and pkgs_ok:
        if waydroid_ready(g):
            rc_apk, out_apk = sh("infynitae-android-run --record /tmp/vm-apk-pkg ~/Downloads/markor.apk 2>&1", timeout=300)
            pkg = open("/tmp/vm-apk-pkg").read().strip() if os.path.exists("/tmp/vm-apk-pkg") else ""
            wd_desktop = until(lambda: glob.glob(f"{HOME}/.local/share/applications/waydroid.*markor*.desktop"), 20, 0.5)
            wd_diag = "" if rc_apk == 0 else " log=" + sh_out("tail -n 8 /var/lib/waydroid/waydroid.log 2>&1 || true")[-140:]
            check(g, "android-run: Markor APK installs, records package and creates launcher entry",
                  rc_apk == 0 and pkg == "net.gsantner.markor" and bool(wd_desktop),
                  f"rc={rc_apk} pkg={pkg!r} desktop={wd_desktop} tail={out_apk[-120:]}{wd_diag}")
            m_win = until(lambda: any("markor" in str(e.get("app_id", "")).lower() or "markor" in str(e.get("title", "")).lower() or "waydroid" in str(e.get("app_id", "")).lower() for e in els()), 25, 0.5)
            check(g, "android-run: Markor opens window on canvas", bool(m_win),
                  [(e.get("app_id"), e.get("title")) for e in els()])
            close_all()

            # Starting again right after a stop; removing an app that is not there touches nothing
            rc_again, out_again = sh("waydroid session stop; infynitae-android-run --remove not.installed 2>&1", timeout=200)
            check(g, "android-run: a stopped session starts again", rc_again == 0, f"rc={rc_again} {out_again[-140:]}")

            # Uninstall via infynitae-android-run --remove. Waydroid's own removal fails here, so
            # Android asks: Tab, Tab, Enter is its OK button.
            run_bg("sleep 12" + "".join(f"; sudo waydroid shell -- input keyevent {k}; sleep 1" for k in ("TAB", "TAB", "ENTER")))
            rc_arm, out_arm = sh(f"infynitae-android-run --remove {pkg or 'net.gsantner.markor'} 2>&1", timeout=180)
            wd_gone = until(lambda: not glob.glob(f"{HOME}/.local/share/applications/waydroid.*markor*.desktop"), 15, 0.5)
            check(g, "android-run: --remove uninstalls package and removes launcher entry",
                  rc_arm == 0 and bool(wd_gone), f"rc={rc_arm} entry_gone={wd_gone} out={out_arm[-140:]}")

    # Reload + compositor restart: single winapp watcher
    sh("infynitae-reload all >/dev/null 2>&1")
    restart_compositor(ui, g)
    watchers2 = find_user_procs(lambda comm, cmd: "infynitae-winapp watch" in cmd)
    check(g, "survives reload and compositor restart with single infynitae-winapp watch",
          len(watchers2) == 1, f"watchers={len(watchers2)} {watchers2}")

    # Removal --without-foreign-apps
    rc_rm, out_rm = update_cmd("--without-foreign-apps")
    time.sleep(1.0)
    w_left = find_user_procs(lambda comm, cmd: "infynitae-winapp watch" in cmd)
    bins_gone = not any(os.path.exists(f"{BIN}/{b}") for b in ("infynitae-windows-run", "infynitae-android-run", "infynitae-sandbox-socket", "infynitae-winapp"))
    handlers_gone = not any(os.path.exists(f"{HOME}/.local/share/applications/{d}") for d in ("infynitae-winapp.desktop", "infynitae-windows-run.desktop", "infynitae-android-run.desktop"))
    ma = sh_out("cat ~/.config/mimeapps.list 2>/dev/null || true")
    mime_clean = not any(x in ma for x in ("infynitae-winapp.desktop", "infynitae-windows-run.desktop", "infynitae-android-run.desktop"))
    check(g, "infynitae-update --without-foreign-apps stops watcher, removes binaries, handlers and packages",
          rc_rm == 0 and not w_left and bins_gone and handlers_gone and mime_clean
          and sh("pacman -Qq umu-launcher waydroid 2>/dev/null")[0] != 0,
          f"rc={rc_rm} w_left={w_left} bins_gone={bins_gone} handlers_gone={handlers_gone} mime_clean={mime_clean} out={out_rm[-140:]}")


def check_add_to_apps(ui):
    """Files "Add to apps" and "Remove from apps" for every kind of file, through its menu; each
    app is then started from the launcher."""
    g = "add-to-apps"
    rc, out = update_cmd("--with-foreign-apps", timeout=900)
    check(g, "foreign-apps is installed", rc == 0, f"rc={rc} tail={out[-160:]}")
    apps = f"{HOME}/Apps"
    sh(f"mkdir -p {apps} ~/Downloads")

    # --- script and program, in a folder with a space ---
    sh(f"mkdir -p '{apps}/My Tools' && rm -f /tmp/vm-script")
    script = f"{apps}/My Tools/vmscript.sh"
    with open(script, "w") as f:
        f.write("#!/bin/sh\nif [ -t 0 ]; then echo terminal; else echo none; fi > /tmp/vm-script\nsleep 5\n")
    program = f"{apps}/My Tools/vmprogram"
    sh(f"cp $(command -v alacritty) '{program}'")
    subprocess.run(["chown", "tester:tester", script])
    os.chmod(script, 0o755)

    entry, fields = add_to_apps(ui, script)
    check(g, "script: added, set to run in a terminal", bool(entry) and fields.get("Terminal") == "true", fields)
    listed, ran = open_from_launcher(ui, "vmscript", lambda: sh_out("cat /tmp/vm-script 2>/dev/null"))
    check(g, "script: the launcher starts it in a terminal", listed and ran == "terminal", f"listed={listed} ran={ran!r}")
    gone = remove_from_apps(ui, script)
    check(g, "script: removed, the file stays", bool(entry) and gone and os.path.exists(script), f"entry_gone={gone}")

    entry, fields = add_to_apps(ui, program)
    check(g, "program: added", bool(entry) and fields.get("Terminal") != "true", fields)
    listed, ran = open_from_launcher(ui, "vmprogram", lambda: window("alacritty") and find_user_procs(lambda comm, cmd: "My Tools/vmprogram" in cmd))
    check(g, "program: the launcher opens it", listed and bool(ran), f"listed={listed} windows={windows()}")
    gone = remove_from_apps(ui, program)
    check(g, "program: removed, the file stays", bool(entry) and gone and os.path.exists(program), f"entry_gone={gone}")

    # --- AppImage, downloaded without the exec bit ---
    appimage = f"{apps}/KeePassXC.AppImage"
    rc, out = sh(f"curl -fsSL -o {appimage} '{OFFICIAL_KEEPASSXC_APPIMAGE}' 2>&1", timeout=300)
    if check(g, "AppImage: downloaded KeePassXC", rc == 0, out):
        entry, fields = add_to_apps(ui, appimage, 60, confirm=True)
        check(g, "AppImage: added with its own name and icon",
              fields.get("Name") == "KeePassXC" and icon_exists(fields), fields)
        listed, win = open_from_launcher(ui, "KeePassXC", lambda: window("keepassxc"), 60)
        check(g, "AppImage: the launcher opens it", listed and bool(win), f"listed={listed} windows={windows()}")
        gone = remove_from_apps(ui, appimage)
        check(g, "AppImage: removed with its icon, the file stays",
              bool(entry) and gone and not icon_exists(fields) and os.path.exists(appimage), f"entry_gone={gone}")

    # --- Flatpak: a .flatpakref from Flathub, then the same app as a .flatpak bundle ---
    app = "org.gnome.Calculator"
    ref, bundle = f"{HOME}/Downloads/{app}.flatpakref", f"{HOME}/Downloads/calculator.flatpak"
    installed = lambda: app in sh_out("flatpak list --user --app --columns=application 2>&1").split()
    rc, out = sh(f"curl -fsSL -o {ref} '{FLATHUB_CALCULATOR_REF}' 2>&1", timeout=60)
    if check(g, "Flatpak: downloaded the Calculator .flatpakref", rc == 0, out):
        entry, fields = add_to_apps(ui, ref, 1500)
        check(g, "Flatpak (.flatpakref): installs the app",
              fields.get("X-Infynitae-Flatpak") == app and installed(), fields)
        listed, win = open_from_launcher(ui, "Calculator", lambda: window("calculator"), 60)
        check(g, "Flatpak (.flatpakref): the launcher opens it", listed and bool(win), f"listed={listed} windows={windows()}")
        close_all()
        rc_b, out_b = sh(f"flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo ~/.local/share/flatpak/repo {bundle} {app} stable 2>&1", timeout=300)
        gone = remove_from_apps(ui, ref, 180)
        left = sh_out("flatpak list --user --columns=application 2>&1")
        check(g, "Flatpak (.flatpakref): removes the app and the runtimes nothing else uses",
              bool(entry) and gone and left == "", f"entry_gone={gone} left={left!r}")
        if check(g, "Flatpak: made a .flatpak bundle of it", rc_b == 0, out_b):
            entry, fields = add_to_apps(ui, bundle, 1500)
            check(g, "Flatpak (.flatpak): installs the app",
                  fields.get("X-Infynitae-Flatpak") == app and installed(), fields)
            listed, win = open_from_launcher(ui, "Calculator", lambda: window("calculator"), 60)
            check(g, "Flatpak (.flatpak): the launcher opens it", listed and bool(win), f"listed={listed} windows={windows()}")
            gone = remove_from_apps(ui, bundle, 180)
            check(g, "Flatpak (.flatpak): removes the app", bool(entry) and gone and not installed(), f"entry_gone={gone}")

    # --- Windows installer (.msi), and a shortcut (.lnk) inside its C: drive ---
    msi = f"{HOME}/Downloads/7z2606-x64.msi"
    rc, out = sh(f"curl -fsSL -o {msi} '{OFFICIAL_7ZIP_MSI}' 2>&1", timeout=120)
    if check(g, "Windows: downloaded the 7-Zip .msi", rc == 0, out):
        drives = f"{HOME}/.local/share/infynitae/windows"
        before = set(os.listdir(drives)) if os.path.isdir(drives) else set()

        def installer():
            # the first run also downloads Proton
            win = until(lambda: window("7-zip"), 900, 2.0)
            if win:
                focus_el(win)
                time.sleep(2.0)
            return win

        made = []

        def cancel():
            if not installer():
                return
            made.extend(set(os.listdir(drives)) - before)
            # Escape asks "Are you sure": Tab goes from No to Yes
            for keys, wait in (("esc", 4), ("tab", 1), ("enter", 5)):
                ui.chord(keys)
                time.sleep(wait)
            if installer():  # "was interrupted": Finish
                ui.chord("enter")
            until(lambda: not set(os.listdir(drives)) - before, 60, 0.5)

        entry, _ = add_to_apps(ui, msi, 1, during=cancel)
        left = set(os.listdir(drives)) - before if os.path.isdir(drives) else set()
        check(g, "Windows (.msi): a cancelled installer leaves no entry and no C: drive",
              bool(made) and not entry and not left, f"made={made} left={left} entry={entry}")

        def click_through():
            # each page is a window of its own and gets the focus. Its buttons by their
            # underlined letters; the licence is ticked already (the .msi sets LicenseAccepted=1)
            if not installer():
                return
            for keys, wait in (("alt+n", 8), ("alt+n", 4), ("alt+n", 4), ("alt+i", 20), ("alt+f", 2)):
                ui.chord(keys)
                time.sleep(wait)

        entry, fields = add_to_apps(ui, msi, 60, during=click_through)
        prefix = fields.get("X-Infynitae-Prefix", "")
        drive = f"{HOME}/.local/share/infynitae/windows/{prefix}"
        own = f"{HOME}/.local/share/applications/infynitae-windows-{prefix}_*.desktop"
        texts = {p: open(p).read() for p in glob.glob(own)} if prefix else {}
        manager = next((t for t in texts.values() if "7-Zip File Manager" in t), "")
        icon_m = re.search(r"^Icon=(.+)$", manager, re.M)
        icon = icon_m.group(1) if icon_m else ""
        check(g, "Windows (.msi): its installer runs and its programs get entries with icons",
              bool(entry) and bool(manager) and os.path.exists(icon), f"fields={fields} entries={list(texts)} icon={icon} windows={windows()}")
        listed, win = open_from_launcher(ui, "7-Zip File Manager", lambda: window("7zfm"), 90)
        check(g, "Windows (.msi): the launcher opens the program", listed and bool(win), f"listed={listed} windows={windows()}")
        close_all()
        until(lambda: not find_user_procs(lambda comm, cmd: "7zFM" in cmd or "umu-run" in cmd), 20, 0.5)

        links = [p for p in glob.glob(f"{drive}/drive_c/**/*.lnk", recursive=True) if "File Manager" in p] if prefix else []
        if check(g, "Windows (.lnk): the installer left a shortcut", bool(links), links):
            l_entry, l_fields = add_to_apps(ui, links[0])
            check(g, "Windows (.lnk): added, in the same C: drive",
                  bool(l_entry) and l_fields.get("X-Infynitae-Prefix") == prefix, l_fields)
            run_bg(l_fields.get("Exec", "false"))
            win = until(lambda: window("7zfm"), 90, 0.5)
            check(g, "Windows (.lnk): its entry opens the program", bool(win), windows())
            close_all()
            until(lambda: not find_user_procs(lambda comm, cmd: "7zFM" in cmd or "umu-run" in cmd), 20, 0.5)
            gone = remove_from_apps(ui, links[0])
            check(g, "Windows (.lnk): removed, the drive stays", bool(l_entry) and gone and os.path.isdir(f"{drive}/drive_c"), f"entry_gone={gone}")

        gone = remove_from_apps(ui, msi, 60)
        check(g, "Windows (.msi): removed with its programs, icons and C: drive",
              bool(entry) and gone and not glob.glob(own) and not os.path.exists(icon) and not os.path.exists(drive),
              f"entry_gone={gone} entries={glob.glob(own)} icon={os.path.exists(icon)} drive={os.path.exists(drive)}")

    # --- Android package ---
    apk = f"{HOME}/Downloads/markor.apk"
    rc, out = sh(f"curl -fsSL -o {apk} '{OFFICIAL_MARKOR_APK}' 2>&1", timeout=120)
    if check(g, "Android: downloaded the Markor .apk", rc == 0, out) and waydroid_ready(g):
        entry, fields = add_to_apps(ui, apk, 300)
        check(g, "Android (.apk): installs the app",
              fields.get("X-Infynitae-Package") == "net.gsantner.markor", fields)
        listed, win = open_from_launcher(ui, "Markor", lambda: window("markor"), 60)
        check(g, "Android (.apk): the launcher opens it", listed and bool(win), f"listed={listed} windows={windows()}")
        # Android asks before it removes: Tab, Tab, Enter is its OK button
        files_menu(ui, apk, "r")
        time.sleep(12)
        for key in ("TAB", "TAB", "ENTER"):
            sh(f"sudo waydroid shell -- input keyevent {key}")
            time.sleep(1.0)
        gone = until(lambda: not added_entry(apk)[0], 120, 0.5)
        left = glob.glob(f"{HOME}/.local/share/applications/waydroid.*markor*.desktop")
        check(g, "Android (.apk): removes the app", bool(entry) and bool(gone) and not left, f"entry_gone={gone} left={left}")
    close_all()


def check_all(ui, skip_core):
    g = "all"
    rc, out = update_cmd("--with-all", timeout=900)
    choices = sh_out("cat ~/.local/state/infynitae/install-choices 2>/dev/null || true")
    all_groups = ["recorder", "files", "viewers", "gamemode", "games", "music", "chat", "foreign-apps"]
    in_with = all(grp in choices for grp in all_groups)
    rc_cfg, out_cfg = sh("~/infynitae/live/config-check 2>&1")
    check(g, "infynitae-update --with-all installs every extra and passes config-check",
          rc == 0 and in_with and rc_cfg == 0 and out_cfg == "",
          f"rc={rc} in_with={in_with} cfg_rc={rc_cfg} cfg={out_cfg} tail={out[-120:]}")

    sh("infynitae-reload all >/dev/null 2>&1")
    restart_compositor(ui, g, "--with-all compositor restart")

    # Verify health check is still clean with all extras installed
    rc_h, out_h = sh("infynitae-health now --json 2>&1")
    h_ok = False
    h_ev = out_h[:180]
    if rc_h == 0:
        try:
            hj = json.loads(out_h)
            bad = [f"{it.get('id')}:{it.get('state')}:{it.get('summary')}"
                   for it in hj.get("items", []) if it.get("state") not in ("ok", "Ok", "info", "Info")]
            h_ok = len(bad) == 0
            h_ev = f"overall={hj.get('overall')} non_ok={bad}"
            if bad:
                h_ev += " failed units: " + sh_out("systemctl --user --failed --plain --no-legend | cut -d' ' -f1 | tr '\\n' ' '")
        except Exception as e:
            h_ev = str(e)
    check(g, "infynitae-health now clean with --with-all", h_ok, h_ev)

    if not skip_core:
        # Close our uinput device before delegating to vm-fresh-install-checks.py
        ui.close()
        core_groups = "keyring,fresh_portals,health_updates,portal,lock,notifications,edge,settings,displays,keyboard_and_shortcuts,screenshots,clipboard"
        r = subprocess.run(
            ["python3", "/home/tester/vm-fresh-install-checks.py", "--only", core_groups],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=1800,
        )
        core_pass = core_fail = 0
        bad_lines = []
        for line in r.stdout.splitlines():
            parts = line.split("\t")
            if len(parts) >= 4 and parts[0] in ("PASS", "FAIL", "SKIP"):
                if parts[0] == "PASS":
                    core_pass += 1
                elif parts[0] == "FAIL":
                    core_fail += 1
                    bad_lines.append(f"{parts[1]}:{parts[2]}({parts[3][:80]})")
        check(g, "all core checks pass with --with-all installed",
              r.returncode == 0 and core_fail == 0 and core_pass > 0,
              f"pass={core_pass} fail={core_fail} fails={bad_lines[:4]}")
        return False  # ui already closed
    return True


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--only", default="recorder,files,viewers,gamemode,games,music,chat,foreign-apps,add-to-apps,all")
    ap.add_argument("--skip-core", action="store_true")
    args = ap.parse_args()
    groups = [x.strip() for x in args.only.split(",") if x.strip()]

    ui = UInput()
    ui_open = True
    try:
        if locked() or sh_out("pgrep -u tester -x infynitae-lock") != "":
            ui.text("tester")
            ui.chord("enter")
        unlocked = until(lambda: not locked() and sh_out("pgrep -u tester -x infynitae-lock") == "", 15)
        check("session", "fresh boot unlocks with password", bool(unlocked), f"locked={locked()}")
        time.sleep(2.0)

        dispatch = {
            "recorder": lambda: check_recorder(ui),
            "files": lambda: check_files(ui),
            "viewers": lambda: check_viewers(ui),
            "gamemode": lambda: check_gamemode(ui),
            "games": lambda: check_games(ui),
            "music": lambda: check_music(ui),
            "chat": lambda: check_chat(ui),
            "foreign-apps": lambda: check_foreign_apps(ui),
            "add-to-apps": lambda: check_add_to_apps(ui),
        }
        for grp in groups:
            if grp == "all":
                ui_open = check_all(ui, args.skip_core)
            elif grp in dispatch:
                dispatch[grp]()
            else:
                check("args", f"unknown group {grp}", False, "")

        passed = sum(1 for r, *_ in RESULTS if r == "PASS")
        failed = sum(1 for r, *_ in RESULTS if r == "FAIL")
        skipped = sum(1 for r, *_ in RESULTS if r == "SKIP")
        print(f"SUMMARY pass={passed} fail={failed} skip={skipped}", flush=True)
        sys.exit(0 if failed == 0 else 1)
    finally:
        if ui_open:
            ui.close()


if __name__ == "__main__":
    main()
