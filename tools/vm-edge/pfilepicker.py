import json, os, sys, time
exec(open("/home/tester/vmlib.py").read())
# Infynitae portal file picker (infynitae-files --portal via infynitae-portal) end to end in the
# test VM with real /dev/uinput keys: opens a file, cancels with Escape, saves a file with an
# inline overwrite check via `zenity --file-selection` through xdg-desktop-portal; opens and saves
# from a GTK 3, a GTK 4 and a Qt 6 app and from Firefox started with the session's environment
# (launch.sh exec, so env.sh's GTK_USE_PORTAL, GDK_DEBUG and Qt settings apply, not the script's);
# verifies no GTK file dialog appears during normal use, and checks runtime fallback when the
# picker fails.
# Named pfilepicker.py (docs/FILE_PICKER.md section 9) so tools/vm-edge/ppicker.py (the accent
# colour picker VM test) stays untouched.
BIN = "/home/tester/.local/bin"
FILES_BIN = f"{BIN}/infynitae-files"
RUN = "/run/user/1000"
WORK = "/tmp/pfilepicker-work"

def wait_for_window(app_id, timeout=8.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            snap = json.loads(sh(f"{BIN}/infynitae msg snapshot"))["snapshot"]
            for el in snap.get("elements", []):
                if str(el.get("app_id", "")) == app_id:
                    return el
        except Exception:
            pass
        wait(0.2)
    return None

def run_zenity(tag, args):
    out_file = f"/tmp/pfc-{tag}.out"
    rc_file = f"/tmp/pfc-{tag}.rc"
    sh(f"rm -f {out_file} {rc_file}")
    script = f"/tmp/pfc-{tag}.sh"
    open(script, "w").write(
        f"XDG_RUNTIME_DIR={RUN} GTK_USE_PORTAL=1 GDK_DEBUG=portals "
        f"zenity --file-selection {args} > {out_file} 2>/tmp/pfc-{tag}.err; "
        f"echo $? > {rc_file}\n"
    )
    run_bg(f"sh {script}")
    return out_file, rc_file

# Small apps that show their toolkit's own Open or Save dialog (argv: open|save FOLDER) and print
# the chosen path. They set nothing about portals: that comes from the session's environment.
APPS = {
    "gtk3": """import gi, sys
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk
save = sys.argv[1] == "save"
d = Gtk.FileChooserNative.new("pfc", None, Gtk.FileChooserAction.SAVE if save else Gtk.FileChooserAction.OPEN, None, None)
d.set_current_folder(sys.argv[2])
if save: d.set_current_name("draft.txt")
print(d.get_filename() if d.run() == Gtk.ResponseType.ACCEPT else "")
""",
    "gtk4": """import gi, sys
gi.require_version("Gtk", "4.0")
from gi.repository import Gtk, Gio, GLib
save = sys.argv[1] == "save"
loop = GLib.MainLoop()
d = Gtk.FileDialog(initial_folder=Gio.File.new_for_path(sys.argv[2]))
if save: d.set_initial_name("draft.txt")
def done(dlg, res):
    try: print((dlg.save_finish if save else dlg.open_finish)(res).get_path())
    except GLib.Error: print("")
    loop.quit()
(d.save if save else d.open)(None, None, done)
loop.run()
""",
    # A dialog opened before Qt's event loop runs is Qt's own (VM, Qt 6.12.1: no OpenFile call on the
    # bus). Apps open theirs on a click, so this one waits until it has been running for a second.
    "qt6": """import sys
from PyQt6.QtCore import QTimer
from PyQt6.QtWidgets import QApplication, QFileDialog
app = QApplication(sys.argv[:1])
def show():
    if sys.argv[1] == "save": path, _ = QFileDialog.getSaveFileName(None, "pfc", sys.argv[2] + "/draft.txt")
    else: path, _ = QFileDialog.getOpenFileName(None, "pfc", sys.argv[2])
    print(path)
    app.quit()
QTimer.singleShot(1000, show)
app.exec()
""",
}
APP_IMPORTS = {"gtk3": "import gi; gi.require_version(\"Gtk\", \"3.0\"); from gi.repository import Gtk",
               "gtk4": "import gi; gi.require_version(\"Gtk\", \"4.0\"); from gi.repository import Gtk",
               "qt6": "import PyQt6.QtWidgets"}

def in_session(tag, cmd):
    # Through launch.sh exec, as a shortcut or the launcher starts an app: env.sh sets the session's
    # environment (the script's own E has no portal settings).
    script = f"/tmp/pfc-{tag}.sh"
    open(script, "w").write(cmd + "\n")
    os.chmod(script, 0o755)
    run_bg(f"sh /home/tester/infynitae/live/launch.sh exec {script}")

def run_app(kind, mode):
    tag = f"{kind}-{mode}"
    out_file, rc_file = f"/tmp/pfc-{tag}.out", f"/tmp/pfc-{tag}.rc"
    sh(f"rm -f {out_file} {rc_file}")
    open(f"/tmp/pfc-{kind}.py", "w").write(APPS[kind])
    in_session(tag, f"python3 /tmp/pfc-{kind}.py {mode} {WORK} > {out_file} 2>/tmp/pfc-{tag}.err; echo $? > {rc_file}")
    return out_file, rc_file

def wait_result(out_file, rc_file, timeout=8.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(rc_file):
            rc = open(rc_file).read().strip()
            out = open(out_file).read().strip() if os.path.exists(out_file) else ""
            return rc, out
        wait(0.15)
    return "timeout", ""

# Prepare deterministic test fixture folder and files.
sh(f"rm -rf {WORK} && mkdir -p {WORK}")
open(f"{WORK}/alpha.txt", "w").write("hello from infynitae picker test\n")
open(f"{WORK}/beta.txt", "w").write("second file\n")

# Save current config and switch FILE_PICKER="infynitae" for this run.
cfg_before = open(CFG).read() if os.path.exists(CFG) else ""
try:
    sh(f"sed -i '/^FILE_PICKER=/d' {CFG}")
    open(CFG, "a").write('FILE_PICKER="infynitae"\n')
    sh(f"sh /home/tester/infynitae/live/env.sh >/dev/null 2>&1; {BIN}/infynitae-reload portal >/dev/null 2>&1")
    wait(1.2)
    sh("pkill -f '^/usr/lib/xdg-desktop-portal-gtk' 2>/dev/null || true")
    wait(0.4)

    # 1. Open file via zenity --file-selection through the portal; pick alpha.txt with Enter.
    out_f, rc_f = run_zenity("open", f"--filename='{WORK}/'")
    win = wait_for_window("infynitae-files")
    check("OpenFile shows infynitae-files window", win is not None, str(win))
    shot("pfilepicker-1-open")
    if win is not None:
        # Navigate with Ctrl+L to exact file path so ordering/focus is unambiguous, then Enter.
        chord("ctrl+l"); wait(0.25)
        text(f"{WORK}/alpha.txt"); wait(0.15)
        chord("enter"); wait(0.35)
        chord("enter")
    rc, out = wait_result(out_f, rc_f)
    check("zenity --file-selection returns chosen path", rc == "0" and out == f"{WORK}/alpha.txt", f"rc={rc} out={out!r}")

    # 2. Cancel with Escape.
    out_f, rc_f = run_zenity("cancel", f"--filename='{WORK}/'")
    win = wait_for_window("infynitae-files")
    if win is not None:
        chord("esc")
    rc, out = wait_result(out_f, rc_f)
    check("Escape cancels zenity cleanly (rc 1)", rc == "1" and out == "", f"rc={rc} out={out!r}")

    # 3. Save file (new name) through the portal.
    out_f, rc_f = run_zenity("save", f"--save --filename='{WORK}/draft.txt'")
    win = wait_for_window("infynitae-files")
    check("SaveFile shows infynitae-files window", win is not None, str(win))
    shot("pfilepicker-2-save")
    if win is not None:
        # Stem "draft" is pre-selected before ".txt"; typing "saved" gives "saved.txt".
        text("saved"); wait(0.2)
        chord("enter")
    rc, out = wait_result(out_f, rc_f)
    check("zenity --save returns saved.txt", rc == "0" and out == f"{WORK}/saved.txt", f"rc={rc} out={out!r}")

    # 3b. GTK 3, GTK 4 and Qt 6 apps: Open returns alpha.txt, Save returns saved-KIND.txt.
    for kind in ("gtk3", "gtk4", "qt6"):
        if sh(f"python3 -c '{APP_IMPORTS[kind]}' >/dev/null 2>&1 && echo ok") != "ok":
            check(f"{kind} test app can run (python bindings installed)", False, "not installed")
            continue
        out_f, rc_f = run_app(kind, "open")
        win = wait_for_window("infynitae-files", timeout=15.0)
        check(f"{kind} Open shows infynitae-files window", win is not None, str(win))
        if win is not None:
            chord("ctrl+l"); wait(0.25)
            text(f"{WORK}/alpha.txt"); wait(0.15)
            chord("enter"); wait(0.35)
            chord("enter")
        rc, out = wait_result(out_f, rc_f, timeout=10.0)
        check(f"{kind} Open returns alpha.txt", rc == "0" and out == f"{WORK}/alpha.txt", f"rc={rc} out={out!r}")
        if win is None:
            sh(f"pkill -f /tmp/pfc-{kind}.py; true")

        out_f, rc_f = run_app(kind, "save")
        win = wait_for_window("infynitae-files", timeout=15.0)
        check(f"{kind} Save shows infynitae-files window", win is not None, str(win))
        shot(f"pfilepicker-{kind}-save")
        if win is not None:
            text(f"saved-{kind}"); wait(0.2)
            chord("enter")
        rc, out = wait_result(out_f, rc_f, timeout=10.0)
        check(f"{kind} Save returns saved-{kind}.txt", rc == "0" and out == f"{WORK}/saved-{kind}.txt",
              f"rc={rc} out={out!r}")
        if win is None:
            sh(f"pkill -f /tmp/pfc-{kind}.py; true")

    # 3c. Firefox: Ctrl+O opens page.html (its title shows it loaded; a text file leaves the window
    # title alone). Ctrl+S saves it as saved-firefox.html: Firefox asks for its Downloads folder, not
    # the page's.
    open(f"{WORK}/page.html", "w").write("<!doctype html><title>pfc-page</title><p>infynitae picker page</p>\n")
    saved_page = "/home/tester/Downloads/saved-firefox.html"
    sh(f"rm -f {saved_page}")
    in_session("firefox", "firefox --new-window about:blank")
    ff = until(lambda: has("firefox"), 40, 0.5)
    check("Firefox starts", bool(ff), str(ids()))
    if ff:
        wait(4)
        point_at("firefox")
        chord("ctrl+o")
        win = wait_for_window("infynitae-files", timeout=15.0)
        check("Firefox Open File shows infynitae-files window", win is not None, str(win))
        if win is not None:
            chord("ctrl+l"); wait(0.25)
            text(f"{WORK}/page.html"); wait(0.15)
            chord("enter"); wait(0.35)
            chord("enter")
        titles = lambda: [str(e.get("title", "")) for e in els()]
        loaded = until(lambda: any(t.startswith("pfc-page") for t in titles()), 10, 0.3)
        check("Firefox loads the picked page.html", bool(loaded), str(titles()))
        point_at("firefox")
        chord("ctrl+s")
        win = wait_for_window("infynitae-files", timeout=15.0)
        check("Firefox Save Page As shows infynitae-files window", win is not None, str(win))
        shot("pfilepicker-firefox-save")
        if win is not None:
            text("saved-firefox"); wait(0.2)
            chord("enter")
        saved = until(lambda: os.path.exists(saved_page) and "infynitae picker page" in open(saved_page).read(), 10, 0.3)
        check("Firefox writes saved-firefox.html with the page", bool(saved),
              sh("ls /home/tester/Downloads"))
        sh(f"rm -rf {saved_page} /home/tester/Downloads/saved-firefox_files")
    sh("pkill -f [f]irefox; true")
    until(lambda: not has("firefox"), 10, 0.3)

    # 4. All dialogs above were Infynitae's own window (each checked by app_id). The GTK portal process
    # may run anyway: the portals.conf default routes other interfaces (Settings fallback, Notification) to gtk.
    def gtk_dialog_shown():
        try:
            snap = json.loads(sh(f"{BIN}/infynitae msg snapshot"))["snapshot"]
        except Exception:
            return False
        return any("portal-gtk" in str(el.get("app_id", "")) or str(el.get("title", "")) in ("Open File", "Save File")
                   for el in snap.get("elements", []))
    check("no GTK file dialog appeared during normal runs", not gtk_dialog_shown(), "")

    # 5. Runtime fallback: broken infynitae-files falls back to GTK instead of hanging zenity.
    backup = f"{FILES_BIN}.vmtest.bak"
    sh(f"mv '{FILES_BIN}' '{backup}' && printf '#!/bin/sh\\nexit 1\\n' > '{FILES_BIN}' && chmod 755 '{FILES_BIN}'")
    try:
        out_f, rc_f = run_zenity("fallback", f"--filename='{WORK}/'")
        wait(1.5)
        deadline = time.monotonic() + 6.0
        shown = False
        while time.monotonic() < deadline and not shown:
            shown = gtk_dialog_shown()
            wait(0.3)
        check("broken picker falls back to the GTK file dialog (its window appears)", shown, "")
        chord("esc")
        wait_result(out_f, rc_f, timeout=4.0)
    finally:
        sh(f"mv -f '{backup}' '{FILES_BIN}'")
finally:
    open(CFG, "w").write(cfg_before)
    sh(f"sh /home/tester/infynitae/live/env.sh >/dev/null 2>&1; {BIN}/infynitae-reload portal >/dev/null 2>&1")
    sh(f"rm -rf {WORK} /tmp/pfc-*")

print("SUMMARY", sum(1 for _, ok in RES if ok), "of", len(RES), flush=True)
for n, ok in RES:
    if not ok: print("  failed:", n)
