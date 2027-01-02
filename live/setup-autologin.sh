#!/bin/sh
# How Infyae starts after a reboot, for a machine without a display manager.
#
#   setup-autologin.sh --autostart   (as you) logging in on tty1 starts Infyae; you still
#                                    type your password at the text login. The installer runs this.
#   sudo setup-autologin.sh          tty1 logs you in by itself and Infyae starts at its lock
#                                    screen (START_LOCKED): the machine boots to the lock screen,
#                                    also reachable remotely (RustDesk) after a reboot.
#   sudo setup-autologin.sh --off    back to the text login with a password (auto-start stays).
#
# Autologin is safe only because the session starts locked: the compositor itself starts locked
# (--locked) before any app runs, every restart comes back locked, and a lock screen that cannot
# start ends the session instead of leaving it open.

set -e
# files it creates are readable by everyone, like any installed file: the session's private
# umask (077) would make /etc/pam.d/infyae unreadable to the lock screen, and the session
# entry unreadable to a display manager
umask 022

MODE="${1:-autologin}"
case "$MODE" in
    --autostart) MODE=autostart ;;
    --off) MODE=off ;;
    autologin) ;;
    *)
        echo "usage: setup-autologin.sh [--autostart | --off]" >&2
        exit 2
        ;;
esac

if [ "$MODE" != autostart ] && [ "$(id -u)" -ne 0 ]; then
    echo "Autologin changes a system setting: run it with sudo (sudo $0 ${1:-})." >&2
    echo "Only the tty1 auto-start, without autologin: $0 --autostart" >&2
    exit 1
fi

USER_NAME="${SUDO_USER:-$(id -un)}"
USER_HOME=$(getent passwd "$USER_NAME" | cut -d: -f6)
USER_SHELL=$(getent passwd "$USER_NAME" | cut -d: -f7)
GETTY_CONF=/etc/systemd/system/getty@tty1.service.d/autologin.conf

# autologin only onto a working lock screen: without one the session ends at once (it never
# starts unlocked), tty1 logs in again, and the machine loops
if [ "$MODE" = autologin ] \
    && { [ ! -x "$USER_HOME/.local/bin/infyae-lock" ] || [ ! -f /etc/pam.d/infyae ]; }; then
    echo "The lock screen is not installed (~/.local/bin/infyae-lock, /etc/pam.d/infyae):" >&2
    echo "autologin not enabled. Run the installer (or infyae-update) first." >&2
    exit 1
fi

if [ "$MODE" = off ]; then
    rm -f "$GETTY_CONF"
    systemctl daemon-reload
    echo "  -> tty1 asks for your password again (Infyae still starts after you log in)"
    exit 0
fi

# 1. Logging in on tty1 starts Infyae: the login shell's profile (zsh reads .zprofile, bash
#    .bash_profile, other shells .profile)
case "$USER_SHELL" in
    */zsh) PROFILE_TARGET="$USER_HOME/.zprofile" ;;
    */bash)
        if [ -f "$USER_HOME/.bash_profile" ] || [ ! -f "$USER_HOME/.profile" ]; then
            PROFILE_TARGET="$USER_HOME/.bash_profile"
        else
            PROFILE_TARGET="$USER_HOME/.profile"
        fi
        ;;
    *) PROFILE_TARGET="$USER_HOME/.profile" ;;
esac
if [ ! -f "$PROFILE_TARGET" ]; then
    # a new .bash_profile hides .bashrc from login shells unless it reads it, as Arch's own does
    case "$PROFILE_TARGET" in
        */.bash_profile) echo '[[ -f ~/.bashrc ]] && . ~/.bashrc' > "$PROFILE_TARGET" ;;
        *) touch "$PROFILE_TARGET" ;;
    esac
    chown "$USER_NAME:" "$PROFILE_TARGET"
fi
AUTORUN_MARKER="# Infyae tty1 autostart v4"
if ! grep -q "$AUTORUN_MARKER" "$PROFILE_TARGET"; then
    # an older block is replaced; the block goes first in the file, so nothing before it runs
    # in a shell that a key could stop
    if grep -q '^# end Infyae tty1 autostart$' "$PROFILE_TARGET"; then
        sed -i '/^# Infyae tty1 autostart/,/^# end Infyae tty1 autostart$/d' "$PROFILE_TARGET"
    elif grep -q '^# Infyae tty1 autostart' "$PROFILE_TARGET" && grep -q '^fi$' "$PROFILE_TARGET"; then
        sed -i '/^# Infyae tty1 autostart/,/^fi$/d' "$PROFILE_TARGET"
    fi
    if grep -q '^# end Infynitae tty1 autostart$' "$PROFILE_TARGET"; then
        sed -i '/^# Infynitae tty1 autostart/,/^# end Infynitae tty1 autostart$/d' "$PROFILE_TARGET"
    elif grep -q '^# Infynitae tty1 autostart' "$PROFILE_TARGET" && grep -q '^fi$' "$PROFILE_TARGET"; then
        sed -i '/^# Infynitae tty1 autostart/,/^fi$/d' "$PROFILE_TARGET"
    fi
    BLOCK=$(mktemp)
    cat <<'EOF' > "$BLOCK"
# Infyae tty1 autostart v4
# Ctrl+C, Ctrl+\ and Ctrl+Z on this console must never leave a shell nobody logged in to: this
# login shell ignores them and becomes a plain sh at once, which runs the session (with the
# keys back to normal for it and the apps) and then, whatever happened, asks for the password.
if [ -z "$WAYLAND_DISPLAY" ] && [ "$XDG_VTNR" = 1 ] && [ -x "$HOME/.local/bin/infyae-session" ]; then
    trap '' INT QUIT TSTP
    exec /bin/sh -c '
        trap "" INT QUIT TSTP
        if env --default-signal=INT true 2>/dev/null; then
            env --default-signal=INT,QUIT,TSTP "$HOME/.local/bin/infyae-session"
        else
            "$HOME/.local/bin/infyae-session"
        fi
        if [ "$(systemctl is-system-running 2>/dev/null)" = stopping ] ||
            systemctl list-jobs 2>/dev/null | grep -qE "shutdown\.target|reboot\.target|poweroff\.target|halt\.target"; then
            exit 0
        fi
        # the session ended (stopped, or its lock screen could not start): a shell on this
        # console only after your password, since with autologin nobody typed one. A wrong one
        # logs out and tty1 starts the session again, locked.
        exec su -l "$(id -un)"
    '
fi
# end Infyae tty1 autostart

EOF
    cat "$PROFILE_TARGET" >> "$BLOCK"
    cat "$BLOCK" > "$PROFILE_TARGET"
    rm -f "$BLOCK"
    chown "$USER_NAME:" "$PROFILE_TARGET"
    echo "  -> Logging in on tty1 starts Infyae ($PROFILE_TARGET)"
else
    echo "  -> tty1 already starts Infyae ($PROFILE_TARGET)"
fi

[ "$MODE" = autostart ] && exit 0

# 2. The session starts at the lock screen (START_LOCKED="true" in the config)
CONFIG_DIR="$USER_HOME/.config/infyae"
CONFIG_FILE="$CONFIG_DIR/config"
if [ ! -f "$CONFIG_FILE" ]; then
    mkdir -p "$CONFIG_DIR"
    cp "$(dirname "$0")/../config/config" "$CONFIG_FILE"
fi
# through settings.sh, as the Settings cards write it: every START_LOCKED line, in either quotes
CONFIG_FILE="$CONFIG_FILE" sh "$(dirname "$0")/settings.sh" set START_LOCKED true >/dev/null
chown -R "$USER_NAME:" "$CONFIG_DIR"
if [ "$(CONFIG_FILE="$CONFIG_FILE" sh "$(dirname "$0")/settings.sh" get START_LOCKED)" != true ]; then
    # never autologin into a session that does not start locked
    echo "START_LOCKED could not be set in $CONFIG_FILE: autologin not enabled" >&2
    exit 1
fi
echo "  -> The session starts at the lock screen (START_LOCKED in $CONFIG_FILE)"

# 3. tty1 logs in by itself
mkdir -p "$(dirname "$GETTY_CONF")"
# an older run under a private umask left these unreadable to anyone but root
chmod 755 "$(dirname "$GETTY_CONF")"
cat <<EOF > "$GETTY_CONF"
[Service]
ExecStart=
ExecStart=-/usr/bin/agetty -o '-p -f -- \\\\u' --noclear --autologin $USER_NAME %I \$TERM
Type=idle
EOF
chmod 644 "$GETTY_CONF"
systemctl daemon-reload
echo "  -> tty1 logs $USER_NAME in by itself"
echo ""
echo "Done: after a reboot the machine starts at the Infyae lock screen."
echo "Undo: sudo $0 --off"
