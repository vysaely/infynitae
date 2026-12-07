import sys, os, re, time, glob
exec(open("/home/tester/g/feat.py").read().split("which = sys.argv[1:]")[0])
# Everyday use of the edge from apps, start to end, with real input: open it, use its cards,
# and how long each click takes to show. A screenshot at every step for a person to look at
# (results/u-*.png). Cards and their controls are read from the box dump's card and hit lines.
CFG = "/home/tester/.config/infynitae/config"
BOX = "/tmp/edge-boxes"
BACKUP = "/home/tester/.config/infynitae/panels.backup"
RT = "/run/user/1000"
SLOW = []
def line(name="CONTROL"):
    for l in open(CFG):
        if l.startswith(f"PANEL_{name}="): return l.strip()
    return ""
def boxes():
    wait(0.25)
    d = {"cards": {}, "order": [], "hits": {}, "state": "closed"}
    for l in open(BOX):
        w = l.split()
        if not w: continue
        if w[0] == "panel": d["panel"] = list(map(float, w[2:6])); d["state"] = w[6]
        elif w[0] == "card": d["cards"][w[1]] = list(map(float, w[2:6])); d["order"].append(w[1])
        elif w[0] == "hit": d["hits"][(w[1], int(w[2]))] = list(map(float, w[3:7]))
    return d
def at(x, y): move(-3000, -3000, 30); move(int(x), int(y), 30); wait(0.25)
def timed(name, act):
    """Does act, then how long until the edge has drawn something new (its box dump)."""
    mt = lambda: os.path.getmtime(BOX) if os.path.exists(BOX) else 0
    m0 = mt(); t0 = time.time(); act()
    while time.time() - t0 < 2.0 and mt() == m0: time.sleep(0.01)
    ms = (time.time() - t0) * 1000
    if ms > 300: SLOW.append(f"{name} {ms:.0f} ms")
    return ms
def click_at(x, y, b="left", name="click"):
    at(x, y); return timed(name, lambda: click(b))
def drag(x, y, dx, dy, hold=0.3):
    at(x, y); emit((1, BTN["left"], 1)); wait(0.15)
    move(int(dx / 2), int(dy / 2), 30); wait(0.2); move(int(dx / 2), int(dy / 2), 30); wait(hold)
    emit((1, BTN["left"], 0)); wait(0.8)
def to_end():
    # the wheel over the panel scrolls it to its last card
    p = boxes()["panel"]; at(p[0] + p[2] / 2, p[1] + p[3] / 2)
    for _ in range(30): emit((2, 8, -1)); wait(0.02)
    wait(0.4)
def restart_edge():
    sh("pkill -x infynitae-edge; true"); wait(1.0); run_bg(f"INFYNITAE_EDGE_BOXES={BOX} infynitae-edge"); wait(2.0)
def middle(r): return r[0] + r[2] / 2, r[1] + r[3] / 2

sh(f"sed -i '/^PANEL_CONTROL=/d' {CFG}; rm -f {BACKUP}"); restart_edge()
sh("pkill -f fakempris; true"); run_bg("python3 /home/tester/g/fakempris.py"); wait(2.0)

# --- A. everyday use (the default control panel; hit ids from sound.rs, quick.rs, music.rs)
ms = timed("Super+A", lambda: chord("super+a")); wait(1.0); d = boxes(); c = d["cards"]; shot("u-01-open")
check(f"Super+A opens the panel ({ms:.0f} ms)", d["state"] == "locked" and "calendar/clock" in c, d.get("state"))
check("the music card is there while something plays", c.get("music/playing", [0, 0, 0, 0])[3] > 0, sorted(c))
sh("pactl set-sink-volume @DEFAULT_SINK@ 30%"); wait(1.0)
vo = boxes()["hits"][("sound/volume", 1)]; before = sh("pactl get-sink-volume @DEFAULT_SINK@ | grep -o '[0-9]*%' | head -1")
drag(vo[0] + 10, vo[1] + vo[3] / 2, vo[2] - 20, 0); after = sh("pactl get-sink-volume @DEFAULT_SINK@ | grep -o '[0-9]*%' | head -1"); shot("u-02-volume")
check("dragging the volume slider changes the volume", before != after, f"{before} -> {after}")
dn = boxes()["hits"][("settings/quick", 30)]; ms = click_at(*middle(dn), name="Do not disturb"); wait(0.5); shot("u-03-dnd")
check(f"Do not disturb switches ({ms:.0f} ms)", os.path.exists(f"{RT}/infynitae/do-not-disturb"))
click_at(*middle(boxes()["hits"][("settings/quick", 30)]), name="Do not disturb off")
sh("notify-send -a Test 'A message' 'It arrived while the panel was open'"); wait(1.5); shot("u-04-notification")
check("a notification shows in the panel while it is open", boxes()["cards"].get("notifications/list", [0, 0, 0, 0])[3] > 0)
pp = boxes()["hits"].get(("music/playing", 5)); prop = "busctl --user get-property org.mpris.MediaPlayer2.fakeplayer /org/mpris/MediaPlayer2 org.mpris.MediaPlayer2.Player PlaybackStatus 2>/dev/null"
t0 = sh(prop)
if pp: click_at(*middle(pp), name="play/pause")
t1 = sh(prop); shot("u-05-media")
check("the music card's middle button plays or pauses", pp is not None and t0 != t1, f"{t0} -> {t1}")
# since PR 134 a panel opened by its key stays open while the desktop around it is used
click_at(300, 900, name="outside"); d = boxes()
check("a click outside leaves the panel open", d["state"] == "locked", d.get("state"))
chord("super+a"); wait(0.6)
check("its key closes it", boxes()["state"] == "closed", boxes()["state"])
chord("super+a"); wait(1.0); chord("esc"); wait(0.6)
check("Escape closes the panel", boxes()["state"] == "closed", boxes()["state"])

sh(f"sed -i '/^PANEL_CONTROL=/d' {CFG}"); sh("pkill -f fakempris; true")
print("slow (over 300 ms):", SLOW or "none", flush=True)
print("SUMMARY", sum(1 for _, ok in RES if ok), "of", len(RES), flush=True)
for n, ok in RES:
    if not ok: print("  failed:", n)
