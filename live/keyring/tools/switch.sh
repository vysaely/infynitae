#!/usr/bin/env bash
# Moves the passwords from gnome-keyring to infynitae-keyring and makes it the desktop's keyring.
# Run it yourself, in a terminal, while gnome-keyring still runs and is unlocked. Each step says what it does;
# nothing is deleted: gnome-keyring's own file stays as it was (tools/switch-back.sh undoes the switch).
#
#   tools/switch.sh
set -euo pipefail
BIN=/usr/local/bin/infynitae-keyring
UNIT_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
DBUS_DIR=${XDG_DATA_HOME:-$HOME/.local/share}/dbus-1/services
AUTOSTART=${XDG_CONFIG_HOME:-$HOME/.config}/autostart
say() { printf '\n== %s\n' "$*"; }

say "1. The program in $BIN (the lock screen's PAM line runs it from there)"
if [ ! -x "$BIN" ]; then
    here=$(cd "$(dirname "$0")/.." && pwd)
    echo "not installed yet. Build and install it (asks for your sudo password):"
    echo "  cd $here && cargo build --release && sudo install -m 755 target/release/infynitae-keyring $BIN"
    echo "then run this again."
    exit 1
fi
echo "ok: $("$BIN" status 2>&1 | head -1)"
# its cards take their title on standard input (infynitae PR 41, 2026-11-11): an edge from before cannot show them
EDGE=$(command -v infynitae-edge || echo "$HOME/.local/bin/infynitae-edge")
if ! grep -q -a -- "--title-stdin" "$(readlink -f "$EDGE")" 2>/dev/null; then
    echo "the installed infynitae-edge is too old for the keyring's cards: run infynitae-update first"
    exit 1
fi

say "2. Make the new keyring (use your login password: the lock screen then opens it)"
state=$("$BIN" status 2>&1 || true)
# typed without echo (twice when the keyring is new), or one line of standard input; handed over by printf
# (a shell builtin: never on a command line), and forgotten at the end of this script
if [ -t 0 ]; then
    read -rsp "Login password: " pw; echo
    if printf '%s' "$state" | grep -q "not made yet"; then
        read -rsp "The same again: " pw2; echo
        if [ "$pw" != "$pw2" ]; then unset pw pw2; echo "the two did not match; nothing was made"; exit 1; fi
        unset pw2
    fi
else
    IFS= read -r pw
fi
trap 'unset pw' EXIT
if printf '%s' "$state" | grep -q "not made yet"; then
    printf '%s\n' "$pw" | "$BIN" init
else
    echo "already made"
fi

say "3. Copy every password from gnome-keyring (it must be running and unlocked)"
# the process name is cut to 15 characters ("gnome-keyring-d"): match the program's path instead
gk_pids() { pgrep -u "$(id -u)" -f '^/usr/bin/[g]nome-keyring-daemon' || true; }
if [ -z "$(gk_pids)" ]; then
    echo "gnome-keyring is not running: nothing to copy. Start it (log in again) and run this again, or go on"
    echo "without copying with: SKIP_IMPORT=1 $0"
    [ "${SKIP_IMPORT:-}" = 1 ] || exit 1
else
    printf '%s\n' "$pw" | "$BIN" import
fi

say "4. The user service, and the D-Bus file that starts it when an app asks for a password"
mkdir -p "$UNIT_DIR" "$DBUS_DIR" "$AUTOSTART"
cat > "$UNIT_DIR/infynitae-keyring.service" <<UNIT
[Unit]
Description=Infynitae keyring (Secret Service)

[Service]
Type=dbus
BusName=org.freedesktop.secrets
# the permission and password cards are shown by infynitae-edge, in ~/.local/bin
Environment=PATH=%h/.local/bin:/usr/local/bin:/usr/bin:/bin
ExecStart=$BIN serve
Restart=on-failure
UNIT
cat > "$DBUS_DIR/org.freedesktop.secrets.service" <<SVC
[D-BUS Service]
Name=org.freedesktop.secrets
Exec=/bin/false
SystemdService=infynitae-keyring.service
SVC
systemctl --user daemon-reload
systemctl --user enable infynitae-keyring.service 2>/dev/null || true
echo "written: $UNIT_DIR/infynitae-keyring.service, $DBUS_DIR/org.freedesktop.secrets.service"

say "5. Stop gnome-keyring's password part (its certificates part, pkcs11, is left alone)"
systemctl --user stop gnome-keyring-daemon.socket gnome-keyring-daemon.service 2>/dev/null || true
systemctl --user mask gnome-keyring-daemon.socket gnome-keyring-daemon.service >/dev/null
printf '[Desktop Entry]\nType=Application\nName=gnome-keyring secrets (off: infynitae-keyring)\nHidden=true\n' \
    > "$AUTOSTART/gnome-keyring-secrets.desktop"
for pid in $(gk_pids); do kill "$pid" 2>/dev/null || true; done
sleep 1

say "6. Start infynitae-keyring"
systemctl --user start infynitae-keyring.service
sleep 1
systemctl --user is-active infynitae-keyring.service
"$BIN" status

say "7. Left for you (needs sudo): the lock screen's password opens the keyring"
cat <<TXT
In /etc/pam.d/infynitae replace the line
    -auth       optional    pam_gnome_keyring.so
with
    auth        optional    pam_exec.so expose_authtok quiet $BIN pam-unlock
(for example: sudoedit /etc/pam.d/infynitae). Until then the keyring asks for its password once per session.

Check: open an app that keeps a password (a browser, Discord) and see that it is still signed in.
Undo: tools/switch-back.sh
TXT
