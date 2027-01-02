#!/usr/bin/env bash
# The keyring against real clients (secret-tool and libsecret through Python) on a private session bus, so the
# desktop's own keyring is never touched. A script stands in for the password card: it gives the answers queued in
# $T/answers one per prompt and logs each title; with none left it fails, as a dismissed card does.
#   tests/bus.sh [path to infyae-keyring]   (default: live/target/release, or $CARGO_TARGET_DIR/release)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
bin=${1:-${CARGO_TARGET_DIR:-$here/../../target}/release/infyae-keyring}
[ -x "$bin" ] || { echo "no binary at $bin (cargo build --release -p infyae-keyring in live/)"; exit 2; }
if [ -z "${IKR_INNER:-}" ]; then
  T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
  # a runtime folder of its own: the control socket goes there, never in the desktop's /run/user
  mkdir -p "$T/run"; chmod 700 "$T/run"
  export T IKR_INNER=1 BIN=$bin XDG_RUNTIME_DIR=$T/run
  exec timeout 300 dbus-run-session -- bash "$0" "$bin"
fi
export INFYAE_KEYRING_DIR=$T/data INFYAE_KEYRING_ASK=$T/ask
cat > "$T/ask" <<'ASK'
#!/usr/bin/env bash
# called as infyae-edge ask [--secret] --title-stdin: the title is the first line of standard input (never an
# argument), the choices the lines after it.
# a choice card (no --secret): the title to asked-access, the choices to last-choices, the answer from $T/choices;
# none queued: dismissed
for a in "$@"; do [ "$a" = --title-stdin ] || [ "$a" = --secret ] || { echo "ask: unexpected argument $a" >&2; exit 3; }; done
IFS= read -r title
if [ "$1" != --secret ]; then
  echo "$title" >> "$T/asked-access"
  cat > "$T/last-choices"
  [ -s "$T/choices" ] || exit 1
  head -n1 "$T/choices"; sed -i 1d "$T/choices"; exit 0
fi
echo "$title" >> "$T/asked"
[ -s "$T/answers" ] || exit 1
a=$(head -n1 "$T/answers")
sed -i 1d "$T/answers"
# WAIT: an ask card the owner leaves open (the lock screen's unlock should close it)
[ "$a" = WAIT ] && { sleep 30; exit 1; }
echo "$a"
ASK
chmod +x "$T/ask"
answers() { printf '%s\n' "$@" > "$T/answers"; : > "$T/asked"; }
choices() { printf '%s\n' "$@" > "$T/choices"; : > "$T/asked-access"; }
fails=0
check() { if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: wanted [$3], got [$2]"; fails=$((fails+1)); fi; }
start() {
  "$BIN" serve 2>>"$T/daemon.log" & pid=$!
  for _ in $(seq 50); do
    gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus -m org.freedesktop.DBus.NameHasOwner \
      org.freedesktop.secrets 2>/dev/null | grep -q true && return
    sleep 0.1
  done
  echo "the service did not start"; cat "$T/daemon.log"; exit 1
}
stop() { kill "$pid"; wait "$pid" 2>/dev/null || true; pid=; }
# a failed check or the time limit must not leave a service behind
trap '[ -n "${pid:-}" ] && kill "$pid" 2>/dev/null' EXIT

start
pw='a long pass phrase, with spaces and ü'
answers "$pw" "$pw"
printf 's3cret-marker' | secret-tool store --label=Mail service mael user me
check "the first store made the keyring through the prompt" "$(grep -c 'Choose a password' "$T/asked")" 1
check "the file is the owner's only" "$(stat -c %a "$T/data/login.keyring")" 600
check "the folder is the owner's only" "$(stat -c %a "$T/data")" 700
check "lookup while unlocked" "$(secret-tool lookup service mael user me)" s3cret-marker
check "lookup by one attribute" "$(secret-tool lookup service mael)" s3cret-marker
check "no secret, label or attribute value in the file in clear" \
  "$(grep -c -a -e s3cret-marker -e mael -e Mail "$T/data/login.keyring" || true)" 0
"$BIN" lock >/dev/null
answers "wrong one" "$pw"
check "lookup after lock asks, retries after a wrong password" "$(secret-tool lookup service mael user me)" s3cret-marker
check "the second title says wrong" "$(grep -c '^Wrong password' "$T/asked")" 1
"$BIN" lock >/dev/null
answers
check "a dismissed prompt gives nothing" "$(secret-tool lookup service mael user me || true)" ""
check "the control folder is the owner's only" "$(stat -c %a "$T/run/infyae-keyring")" 700
check "the control socket is the owner's only" "$(stat -c %a "$T/run/infyae-keyring/control")" 600
"$BIN" lock >/dev/null
answers
printf '%s\0' "wrong one" | "$BIN" pam-unlock 2>/dev/null
check "a wrong password through pam-unlock leaves it locked" "$(secret-tool lookup service mael user me || true)" ""
printf '%s\0' "$pw" | "$BIN" pam-unlock
check "the lock screen's password unlocks with no prompt" "$(secret-tool lookup service mael user me)" s3cret-marker
# what infyae-lock writes when the screen locks (live/lock/infyae-lock.c, keyring_lock)
python3 -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.sendall(b"lock\n"); s.shutdown(socket.SHUT_WR); print(s.recv(64).decode().strip())' \
  "$T/run/infyae-keyring/control" > "$T/lockreply"
check "the lock screen's lock message locks it" "$(cat "$T/lockreply")" locked
answers
check "locked after it" "$(secret-tool lookup service mael user me || true)" ""
printf '%s\0' "$pw" | "$BIN" pam-unlock
check "pam-unlock never fails the login" "$(printf 'x\0' | "$BIN" pam-unlock 2>/dev/null; echo $?)" 0
"$BIN" lock >/dev/null
answers WAIT
( secret-tool lookup service mael user me > "$T/waiting.out" ) & waiter=$!
for _ in $(seq 50); do grep -q . "$T/asked" 2>/dev/null && break; sleep 0.1; done
t0=$(date +%s)
printf '%s\0' "$pw" | "$BIN" pam-unlock
wait $waiter
check "an open prompt finishes when the lock screen unlocks" "$(cat "$T/waiting.out")" s3cret-marker
check "and does not wait for the card" "$(( $(date +%s) - t0 < 10 ))" 1
check "the card is closed" "$(pgrep -f "$T/ask" | wc -l)" 0
stop; start
answers "$pw"
check "after a restart the file opens with the password" "$(secret-tool lookup service mael user me)" s3cret-marker
printf 'second' | secret-tool store --label=Mail service mael user me
secret-tool search --all service mael > "$T/search.out" 2>&1
check "search reads the secret through the item (one struct in the reply)" "$(grep -c '^secret = second$' "$T/search.out")" 1
check "storing the same attributes replaces" "$(grep -c '^label = ' "$T/search.out")" 1
check "replaced value" "$(secret-tool lookup service mael user me)" second
"$BIN" lock >/dev/null
answers "$pw"
printf 'while-locked' | secret-tool store --label=Web service web
check "storing while locked unlocks first, then stores" "$(secret-tool lookup service web)" while-locked
check "status counts the items" "$("$BIN" status > "$T/status"; grep -o '[0-9]* items' "$T/status")" "2 items"
check "init refuses while the service has the folder" "$(echo x | "$BIN" init 2>&1 | grep -c 'in use')" 1
secret-tool clear service web
# another program (python3 through libsecret) asks for what secret-tool saved
other() { python3 -c 'import gi,sys; gi.require_version("Secret","1"); from gi.repository import Secret
v = Secret.password_lookup_sync(None, {"service": "mael", "user": "me"}, None); print(v if v is not None else "NONE")' 2>/dev/null; }
choices
check "another app is asked about and gets nothing when dismissed" "$(other)" NONE
check "the card names both programs" "$(grep -c 'python3.* wants to read "Mail", saved by secret-tool' "$T/asked-access")" 1
check "the card offers once, always, deny" "$(tr '\n' '|' < "$T/last-choices")" "Allow once|Always allow|Deny|"
: > "$T/asked-access"
check "the program that saved it is never asked" "$(secret-tool lookup service mael user me)" second
check "no card for it" "$(wc -l < "$T/asked-access")" 0
choices Deny
check "deny gives nothing" "$(other)" NONE
choices "Allow once"
check "allow once gives it" "$(other)" second
choices "Allow once"
check "allow once is cleared when the screen locks" "$(python3 -c '
import gi, socket, subprocess, sys
gi.require_version("Secret", "1")
from gi.repository import Secret
attrs = {"service": "mael", "user": "me"}
a = Secret.password_lookup_sync(None, attrs, None)
b = Secret.password_lookup_sync(None, attrs, None)
s = socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
s.sendall(b"lock\n")
s.shutdown(socket.SHUT_WR)
s.recv(64)
s.close()
subprocess.run([sys.argv[2], "pam-unlock"], input=(sys.argv[3] + "\0").encode(), check=True)
c = Secret.password_lookup_sync(None, attrs, None)
print(f"{a}|{b}|{c}")
' "$T/run/infyae-keyring/control" "$BIN" "$pw" 2>/dev/null)" "second|second|None"
check "lock cleared allow once so it asked again" "$(wc -l < "$T/asked-access")" 2
choices "Always allow"
check "allow once lasts only that run: a new run asks again" "$(other)" second
check "and was asked" "$(wc -l < "$T/asked-access")" 1
choices
check "always allow is remembered" "$(other)" second
check "with no card" "$(wc -l < "$T/asked-access")" 0
# the same program run from a mount at a new random path each run, as an AppImage runs (the Epic Games launcher
# from /tmp/.mount_EpicGa<random>): python3 served by tests/fuse_one.py
py=$(readlink -f "$(command -v python3)")
mounted() {
  local m; m=$(mktemp -d "$T/mount_XXXXXX")
  python3 "$here/fuse_one.py" "$py" "$m" &
  for _ in $(seq 50); do [ -e "$m/${py##*/}" ] && break; sleep 0.1; done
  v=$("$m/${py##*/}" -c 'import gi,sys; gi.require_version("Secret","1"); from gi.repository import Secret
v = Secret.password_lookup_sync(None, {"service": "mael", "user": "me"}, None); print(v if v is not None else "NONE")' 2>/dev/null)
  fusermount3 -u "$m"; wait $!
  echo "$v"
}
choices "Always allow"
check "a program run from a mount is asked" "$(mounted)" second
check "and was asked" "$(wc -l < "$T/asked-access")" 1
check "the card names it by its file name" "$(grep -c "^${py##*/} wants to read \"Mail\", saved by secret-tool" "$T/asked-access")" 1
choices
check "always allow is remembered when it runs again from a mount at another path" "$(mounted)" second
check "with no card" "$(wc -l < "$T/asked-access")" 0
stop; start
answers "$pw"; choices
check "and kept in the file across a restart" "$(other)" second
check "with no card after the restart" "$(wc -l < "$T/asked-access")" 0
check "the program from a mount too" "$(mounted)" second
check "with no card after the restart" "$(wc -l < "$T/asked-access")" 0
printf 'web-secret' | secret-tool store --label=Web service web2
choices Deny
check "another app may not overwrite an item when denied" \
  "$(python3 -c 'import gi; gi.require_version("Secret","1"); from gi.repository import Secret
Secret.password_store_sync(None, {"service": "web2"}, Secret.COLLECTION_DEFAULT, "W", "x", None)' 2>&1 | grep -c "did not allow")" 1
check "and it is unchanged" "$(secret-tool lookup service web2)" web-secret
choices Deny
check "nor delete it" "$(python3 -c 'import gi; gi.require_version("Secret","1"); from gi.repository import Secret
Secret.password_clear_sync(None, {"service": "web2"}, None)' 2>&1 | grep -c "did not allow")" 1
check "it is still there" "$(secret-tool lookup service web2)" web-secret
choices Deny
check "a third denial in a row still answers" "$(timeout 15 python3 -c 'import gi; gi.require_version("Secret","1"); from gi.repository import Secret
Secret.password_store_sync(None, {"service": "web2"}, Secret.COLLECTION_DEFAULT, "W", "x", None)' 2>&1 | grep -c "did not allow")" 1
secret-tool clear service web2
python3 "$here/bus_check.py" || fails=$((fails+1))
# bus_check.py leaves it locked; the file must still open (review 1: refused writes leave it readable)
printf '%s\0' "$pw" | "$BIN" pam-unlock
check "the file opens after the refused writes" "$(secret-tool lookup service mael user me)" second
secret-tool clear service mael user me
check "clear removes it" "$(secret-tool lookup service mael user me || true)" ""
stop
check "nothing secret in the daemon's log" "$(grep -c -e s3cret -e second -e "$pw" "$T/daemon.log" || true)" 0
[ "$fails" = 0 ] && echo "all passed" || { echo "$fails failed"; cat "$T/daemon.log"; exit 1; }
