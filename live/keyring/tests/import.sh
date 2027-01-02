#!/usr/bin/env bash
# Import from a real gnome-keyring: one runs on a private bus with its own home, holds items stored by secret-tool,
# and infyae-keyring import copies them; then this keyring serves the bus and secret-tool reads them back.
#   tests/import.sh [path to infyae-keyring]
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
bin=${1:-${CARGO_TARGET_DIR:-$here/../../target}/release/infyae-keyring}
[ -x "$bin" ] || { echo "no binary at $bin (cargo build --release -p infyae-keyring in live/)"; exit 2; }
if [ -z "${IKR_INNER:-}" ]; then
  T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
  mkdir -p "$T/home" "$T/run"; chmod 700 "$T/run"
  export T IKR_INNER=1 BIN=$bin HOME=$T/home XDG_DATA_HOME=$T/home/.local/share XDG_CONFIG_HOME=$T/home/.config \
    XDG_RUNTIME_DIR=$T/run
  exec timeout 300 dbus-run-session -- bash "$0" "$bin"
fi
fails=0
check() { if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: wanted [$3], got [$2]"; fails=$((fails+1)); fi; }
owned() { gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus -m org.freedesktop.DBus.NameHasOwner \
  org.freedesktop.secrets 2>/dev/null | grep -q true; }

echo -n 'gnome-pw' | gnome-keyring-daemon --unlock --components=secrets --daemonize > "$T/gk.env" 2>"$T/gk.log"
for _ in $(seq 50); do owned && break; sleep 0.1; done
owned || { echo "gnome-keyring did not start"; cat "$T/gk.log"; exit 1; }
printf 'mail-secret' | secret-tool store --label='Mail account' service mael user me@example.org
printf 'line one\nline two' | secret-tool store --label='Two lines' service notes
printf 'wifi-secret' | secret-tool store --label='Home Wi-Fi' setting-name 802-11-wireless-security ssid Home
check "gnome-keyring holds the three" "$(secret-tool lookup service mael user me@example.org)" mail-secret
attrs() { for q in "service mael" "service notes" "ssid Home"; do secret-tool search --all $q 2>&1 | grep -e '^attribute' -e '^label' | sort; done; }
attrs > "$T/attrs.before"

export INFYAE_KEYRING_DIR=$T/ours
echo 'our-pw' | "$BIN" init >/dev/null
check "init refuses to replace a keyring" "$(echo x | "$BIN" init 2>&1 | grep -c 'exists already')" 1
echo 'our-pw' | "$BIN" import > "$T/import.out"
cat "$T/import.out"
check "import reports three" "$(grep -o '^imported [0-9]*' "$T/import.out")" "imported 3"
echo 'our-pw' | "$BIN" import > "$T/import2.out"
check "a second import adds nothing" "$(grep -o '^imported [0-9]*' "$T/import2.out")" "imported 0"
check "and says why" "$(grep -c 'same attributes' "$T/import2.out")" 1
check "a wrong password imports nothing" "$(echo nope | "$BIN" import 2>&1 | grep -c 'does not open')" 1

# stop the test's gnome-keyring by the pid that owns the name on this private bus (never by name: that could
# match the desktop's own one)
gk=$(gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus \
  -m org.freedesktop.DBus.GetConnectionUnixProcessID org.freedesktop.secrets | sed 's/.*uint32 \([0-9]*\).*/\1/')
[ "$(cat /proc/"$gk"/environ 2>/dev/null | tr '\0' '\n' | grep -c "^HOME=$T/home$")" = 1 ] \
  || { echo "the name owner $gk is not this test's gnome-keyring; stopping"; exit 1; }
kill "$gk"
for _ in $(seq 50); do owned || break; sleep 0.1; done
cat > "$T/ask" <<'ASK'
#!/usr/bin/env bash
# a password card: the keyring's password; a choice card (imported items have no saver): always allow
if [ "$1" = --secret ]; then echo our-pw; else cat >/dev/null; echo "$1" >> "$T/asked-access"; echo "Always allow"; fi
ASK
chmod +x "$T/ask"
INFYAE_KEYRING_ASK=$T/ask "$BIN" serve 2>"$T/daemon.log" & pid=$!
for _ in $(seq 50); do owned && break; sleep 0.1; done
check "import refuses while the service has the folder" "$(echo our-pw | "$BIN" import 2>&1 | grep -c 'in use')" 1
check "mail secret, through ours" "$(secret-tool lookup service mael user me@example.org)" mail-secret
check "two lines kept" "$(secret-tool lookup service notes)" "$(printf 'line one\nline two')"
check "wifi secret" "$(secret-tool lookup ssid Home)" wifi-secret
attrs > "$T/attrs.after"
check "each imported item asked once (it has no saver)" "$(wc -l < "$T/asked-access")" 3
secret-tool lookup ssid Home >/dev/null
check "and not again after always allow" "$(wc -l < "$T/asked-access")" 3
check "labels and every attribute as in gnome-keyring" "$(diff "$T/attrs.before" "$T/attrs.after" && wc -l < "$T/attrs.after")" 8
kill $pid; wait $pid 2>/dev/null || true
[ "$fails" = 0 ] && echo "all passed" || { echo "$fails failed"; cat "$T/daemon.log"; exit 1; }
