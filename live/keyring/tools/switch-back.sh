#!/usr/bin/env bash
# Undoes tools/switch.sh: gnome-keyring is the keyring again (its own file was never changed). infynitae-keyring's
# file stays in ~/.local/share/infynitae-keyring; passwords saved only there since the switch are not copied back.
set -euo pipefail
UNIT_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
DBUS_DIR=${XDG_DATA_HOME:-$HOME/.local/share}/dbus-1/services
AUTOSTART=${XDG_CONFIG_HOME:-$HOME/.config}/autostart
systemctl --user disable --now infynitae-keyring.service 2>/dev/null || true
rm -f "$UNIT_DIR/infynitae-keyring.service" "$DBUS_DIR/org.freedesktop.secrets.service"
rm -f "$AUTOSTART/gnome-keyring-secrets.desktop"
systemctl --user unmask gnome-keyring-daemon.socket gnome-keyring-daemon.service >/dev/null 2>&1 || true
systemctl --user daemon-reload
systemctl --user start gnome-keyring-daemon.socket
gnome-keyring-daemon --start --components=secrets >/dev/null
echo "gnome-keyring is back. If /etc/pam.d/infynitae has the pam_exec line, put back:"
echo "    -auth       optional    pam_gnome_keyring.so"
