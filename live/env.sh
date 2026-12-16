#!/bin/sh
# env.sh: session environment setup and Wayland/X11 socket resolution
# Decouples Wayland clients from host desktop environments (e.g. KDE Plasma, GNOME)

# the checkout these scripts run from: the one install.sh recorded, else ~/infynitae
INFYNITAE_DIR=; { IFS= read -r INFYNITAE_DIR < "$HOME/.config/infynitae/checkout"; } 2>/dev/null || :
INFYNITAE_DIR="${INFYNITAE_DIR:-$HOME/infynitae}"

# 0. Infynitae's own programs live in ~/.local/bin. The session may start with a minimal PATH
# (systemd-run, a display manager), and every Super+key action runs from it; added once.
case ":$PATH:" in
    *":$HOME/.local/bin:"*) ;;
    *) export PATH="$HOME/.local/bin:$PATH" ;;
esac

# 1. Desktop Identity
export XDG_CURRENT_DESKTOP="infynitae:wlroots"
export XDG_SESSION_DESKTOP="infynitae"
export DESKTOP_SESSION="infynitae"
export XDG_SESSION_TYPE="wayland"

# 2. Decouple from KDE Plasma session daemons and hooks
unset KDE_FULL_SESSION
unset KDE_SESSION_VERSION
unset KDE_SESSION_UID
unset KDE_APPLICATIONS_AS_SCOPE
unset XDG_MENU_PREFIX
unset KDE_COLOR_SCHEME_PATH
unset KDE_FORBIDDEN_FILESYSTEMS

# 3. Decouple Qt from KDE platform theme daemon (kded6 / plasma-workspace)
export QT_QPA_PLATFORM="wayland;xcb"
# Qt apps in the system's colours through qt6ct when it is installed (settings.sh writes its
# palette from the Infynitae colours), else no platform theme
if command -v qt6ct >/dev/null 2>&1; then
    export QT_QPA_PLATFORMTHEME="qt6ct"
else
    export QT_QPA_PLATFORMTHEME=""
fi
export QT_WAYLAND_DISABLE_WINDOWDECORATION="1"
export QT_AUTO_SCREEN_SCALE_FACTOR="1"
# Qt 6 apps reconnect to a compositor that restarted (after a crash) instead of quitting
export QT_WAYLAND_RECONNECT="1"

# 4. Standard toolkit Wayland backends (with X11 fallback for Xwayland)
export GDK_BACKEND="wayland,x11,*"
export MOZ_ENABLE_WAYLAND="1"
# Leave SDL_VIDEODRIVER unset: older SDL2 builds bundled in Steam/Source games (such as Garry's Mod)
# treat a comma-separated list like "wayland,x11" as a single literal driver name and fail to init.
# SDL3 name; Valve's dota.sh / cs2.sh force x11 unless this one is set
export SDL_VIDEO_DRIVER="wayland,x11"
export CLUTTER_BACKEND="wayland"
export ELECTRON_OZONE_PLATFORM_HINT="auto"
export _JAVA_AWT_WM_NONREPARENTING="1"
unset GTK_MODULES
unset GTK_RC_FILES

# 4b. Hardware video acceleration & GPU vendor routing
if [ -e "/dev/nvidia0" ] || [ -d "/sys/module/nvidia" ]; then
    export LIBVA_DRIVER_NAME="nvidia"
    export __GLX_VENDOR_LIBRARY_NAME="nvidia"
fi

# 4c. Programs that open links run $BROWSER as one program name (Claude Code, gh, git, Python's
# webbrowser): it must not contain a space. xdg-open is Infynitae's non-blocking opener
# (live/xdg-open, installed to ~/.local/bin), which hands the link to the default browser.
export BROWSER="xdg-open"

# 5. Ensure XDG_RUNTIME_DIR is valid (required for Wayland sockets)
if [ -z "$XDG_RUNTIME_DIR" ]; then
    if [ -d "/run/user/$(id -u)" ] && [ -w "/run/user/$(id -u)" ]; then
        export XDG_RUNTIME_DIR="/run/user/$(id -u)"
    else
        FALLBACK_DIR="${INFYNITAE_ENV_TMP:-/tmp}/infynitae-runtime-$(id -u)"
        if [ -d "$FALLBACK_DIR" ] && [ -O "$FALLBACK_DIR" ]; then
            chmod 0700 "$FALLBACK_DIR"
        elif mkdir -m 0700 "$FALLBACK_DIR" 2>/dev/null; then
            :
        else
            FALLBACK_DIR=$(mktemp -d -t "infynitae-runtime-$(id -u)-XXXXXX")
            chmod 0700 "$FALLBACK_DIR"
        fi
        export XDG_RUNTIME_DIR="$FALLBACK_DIR"
    fi
fi

# 5b. Route libseat to systemd-logind if systemd is active (avoids seatd conflicts and raw input hacks)
if [ -z "$LIBSEAT_BACKEND" ]; then
    if [ -d /run/systemd/seats ] || [ -d /run/systemd/system ] || { command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet systemd-logind 2>/dev/null; }; then
        export LIBSEAT_BACKEND="logind"
    fi
fi

# 6. Autodetect system keyboard layout before loading config.sh (which preserves it as fallback
# when XKB_DEFAULT_LAYOUT is unset or empty in ~/.config/infynitae/config)
if [ -z "${XKB_DEFAULT_LAYOUT:-}" ]; then
    if command -v localectl >/dev/null 2>&1; then
        _SYS_LAYOUT="" _SYS_VARIANT="" _SYS_OPTIONS=""
        _lc_out=$(localectl status 2>/dev/null || true)
        if [ -n "$_lc_out" ]; then
            _old_ifs=$IFS
            IFS='
'
            for _lc_line in $_lc_out; do
                case "$_lc_line" in
                    *"X11 Layout:"*)
                        _v=${_lc_line#*X11 Layout:}
                        _v=${_v#"${_v%%[! 	]*}"}
                        _v=${_v%%[ 	]*}
                        [ -n "$_v" ] && [ "$_v" != "n/a" ] && _SYS_LAYOUT="$_v"
                        ;;
                    *"X11 Variant:"*)
                        _v=${_lc_line#*X11 Variant:}
                        _v=${_v#"${_v%%[! 	]*}"}
                        _v=${_v%%[ 	]*}
                        [ -n "$_v" ] && [ "$_v" != "n/a" ] && _SYS_VARIANT="$_v"
                        ;;
                    *"X11 Options:"*)
                        _v=${_lc_line#*X11 Options:}
                        _v=${_v#"${_v%%[! 	]*}"}
                        [ -n "$_v" ] && [ "$_v" != "n/a" ] && _SYS_OPTIONS="$_v"
                        ;;
                esac
            done
            IFS=$_old_ifs
        fi
        [ -n "$_SYS_LAYOUT" ] && export XKB_DEFAULT_LAYOUT="$_SYS_LAYOUT"
        [ -n "$_SYS_VARIANT" ] && export XKB_DEFAULT_VARIANT="$_SYS_VARIANT"
        [ -n "$_SYS_OPTIONS" ] && export XKB_DEFAULT_OPTIONS="$_SYS_OPTIONS"
        unset _lc_out _lc_line _v _old_ifs _SYS_LAYOUT _SYS_VARIANT _SYS_OPTIONS
    elif [ -r /etc/vconsole.conf ]; then
        while IFS= read -r _vc_line; do
            case "$_vc_line" in
                KEYMAP=*)
                    _SYS_LAYOUT=${_vc_line#KEYMAP=}
                    _SYS_LAYOUT=${_SYS_LAYOUT#\"}
                    _SYS_LAYOUT=${_SYS_LAYOUT%\"}
                    [ -n "$_SYS_LAYOUT" ] && export XKB_DEFAULT_LAYOUT="$_SYS_LAYOUT"
                    break
                    ;;
            esac
        done < /etc/vconsole.conf
        unset _vc_line _SYS_LAYOUT
    fi
fi

# Load the user config and apply its settings
if [ -f "$INFYNITAE_DIR/live/config.sh" ]; then
    . "$INFYNITAE_DIR/live/config.sh"
fi
export XCURSOR_THEME="${CURSOR_THEME:-${XCURSOR_THEME:-Adwaita}}"
export XCURSOR_SIZE="${CURSOR_SIZE:-${XCURSOR_SIZE:-24}}"
export XKB_DEFAULT_LAYOUT="${XKB_DEFAULT_LAYOUT:-us}"
export XKB_DEFAULT_OPTIONS="${XKB_DEFAULT_OPTIONS:-}"
export FOCUS_FOLLOWS_MOUSE="${FOCUS_FOLLOWS_MOUSE:-strict}"
export MOUSE_ACCEL_PROFILE="${MOUSE_ACCEL_PROFILE:-flat}"
export MOUSE_ACCEL_SPEED="${MOUSE_ACCEL_SPEED:-0.0}"
export TOUCHPAD_TAP="${TOUCHPAD_TAP:-true}"
export TOUCHPAD_GESTURES="${TOUCHPAD_GESTURES:-true}"
export TOUCH_EDGE_SWIPE="${TOUCH_EDGE_SWIPE:-true}"
export KEYBOARD_REPEAT_DELAY="${KEYBOARD_REPEAT_DELAY:-200}"
export KEYBOARD_REPEAT_RATE="${KEYBOARD_REPEAT_RATE:-35}"
export PAN_MODE="${PAN_MODE:-free}"
export XWAYLAND="${XWAYLAND:-true}"
export SCREENCOPY_CURSOR="${SCREENCOPY_CURSOR:-false}"
export SCALING_FILTER="${SCALING_FILTER:-sharp}"
export OUTPUT_SCALE="${OUTPUT_SCALE:-1.0}"
if [ -z "${STEAM_FORCE_DESKTOPUI_SCALING:-}" ]; then
    export STEAM_FORCE_DESKTOPUI_SCALING="$OUTPUT_SCALE"
fi
export FILE_PICKER="${FILE_PICKER:-infynitae}"
# Apps ask the FileChooser portal for Open and Save dialogs, so they get the picker the portal
# routes to (section 7: Infynitae's, or GTK's when it is not installed). GTK 3 apps and Firefox read
# GTK_USE_PORTAL, GTK 4 apps GDK_DEBUG=portals, Qt apps qt6ct's standard_dialogs (settings.sh) or,
# without qt6ct, Qt's own portal theme. Without these, GTK 3 and Qt 6 apps showed their own dialogs
# in the test VM; Firefox 161 and GTK 4.24's FileDialog asked the portal anyway. FILE_PICKER="gtk"
# sets none of them.
case "$FILE_PICKER" in
    gtk) ;;
    *)
        export GTK_USE_PORTAL="1"
        case ",${GDK_DEBUG:-}," in
            *,portals,*) ;;
            *) export GDK_DEBUG="${GDK_DEBUG:+$GDK_DEBUG,}portals" ;;
        esac
        [ -n "$QT_QPA_PLATFORMTHEME" ] || export QT_QPA_PLATFORMTHEME="xdgdesktopportal"
        ;;
esac

# 6b. Isolated D-Bus/dconf database profile (prevents inheriting host desktop defaults).
# Must be created and exported BEFORE settings.sh apply so gsettings writes into user-db:infynitae
# on first login.
INFYNITAE_CFG_DIR="$HOME/.config/infynitae"
[ -d "$INFYNITAE_CFG_DIR" ] || mkdir -p "$INFYNITAE_CFG_DIR"
if [ ! -f "$INFYNITAE_CFG_DIR/dconf-profile" ]; then
    printf 'user-db:infynitae\n' > "$INFYNITAE_CFG_DIR/dconf-profile"
fi
export DCONF_PROFILE="$INFYNITAE_CFG_DIR/dconf-profile"

if [ "${INFYNITAE_SETTINGS_APPLIED:-0}" != "1" ] && [ -f "$INFYNITAE_DIR/live/settings.sh" ]; then
    export INFYNITAE_SETTINGS_APPLIED="1"
    sh "$INFYNITAE_DIR/live/settings.sh" apply >/dev/null 2>&1 || true
fi

# 7. XDG Desktop Portal routing & Global Shortcuts backend
PORTAL_DATA_DIR="$HOME/.local/share/xdg-desktop-portal/portals"
[ -d "$PORTAL_DATA_DIR" ] || mkdir -p "$PORTAL_DATA_DIR"
# ScreenCast goes through ours, which asks once per app before a share (owner, 2026-10-31);
# REMOTE_DESKTOP adds RemoteDesktop. Since 2026-11-25 ours shares the screen and takes
# screenshots itself, and xdg-desktop-portal-wlr is not used. A portal from before that passes
# ScreenCast through to wlr, and one from before the consent (no screenshare-ask next to it)
# leaves it to wlr directly.
REMOTE_IFACES="" SCREENCAST_BACKEND="wlr" RD_BACKEND="wlr" SCREENSHOT_BACKEND="wlr" DEFAULT_BACKEND="gtk;wlr"
if [ -x "$INFYNITAE_DIR/live/remote/screenshare-ask" ]; then
    REMOTE_IFACES="org.freedesktop.impl.portal.ScreenCast;" SCREENCAST_BACKEND="infynitae"
fi
case "${REMOTE_DESKTOP:-false}" in
    1|[Tt][Rr][Uu][Ee]|[Yy][Ee][Ss]|[Oo][Nn])
        REMOTE_IFACES="org.freedesktop.impl.portal.RemoteDesktop;org.freedesktop.impl.portal.ScreenCast;"
        SCREENCAST_BACKEND="infynitae" RD_BACKEND="infynitae" ;;
esac
# What the installed infynitae-portal can do, read from the binary once and kept in the runtime
# dir with the binary's mtime: Super+key starts no grep, and an update, rollback or removal in
# the running session is seen (an exported answer would stay until logout).
_infy_pbin="$HOME/.local/bin/infynitae-portal"
_infy_stamp="${XDG_RUNTIME_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/infynitae}/infynitae-portal-has"
_infy_has=""
if [ -f "$_infy_pbin" ]; then
    if [ -r "$_infy_stamp" ] && ! [ "$_infy_pbin" -nt "$_infy_stamp" ] \
        && ! [ "$_infy_pbin" -ot "$_infy_stamp" ]; then
        IFS= read -r _infy_has < "$_infy_stamp" 2>/dev/null || _infy_has=""
    fi
    if [ "${_infy_has#*|}" != "$_infy_pbin" ]; then
        _infy_has=""
        for _infy_l in infynitae-screencast org.freedesktop.impl.portal.Settings \
            org.freedesktop.impl.portal.FileChooser; do
            ! grep -qF "$_infy_l" "$_infy_pbin" 2>/dev/null || _infy_has="$_infy_has ${_infy_l##*[.-]}"
        done
        _infy_has="$_infy_has |$_infy_pbin"
        if ! { printf '%s\n' "$_infy_has" > "$_infy_stamp.$$" && touch -r "$_infy_pbin" "$_infy_stamp.$$" \
            && mv -f "$_infy_stamp.$$" "$_infy_stamp"; } 2>/dev/null; then
            rm -f "$_infy_stamp.$$"
        fi
    fi
    _infy_has="${_infy_has%%|*}"
fi
case "$_infy_has" in *" screencast "*)
    REMOTE_IFACES="${REMOTE_IFACES:-org.freedesktop.impl.portal.ScreenCast;}org.freedesktop.impl.portal.Screenshot;"
    SCREENCAST_BACKEND="infynitae" SCREENSHOT_BACKEND="infynitae" DEFAULT_BACKEND="gtk" ;;
esac
# Settings (dark or light, the accent colour) from infynitae-portal once the installed one has it
# (built before 2026-11-06 it does not: the GTK portal alone answers then).
SETTINGS_IFACE="" SETTINGS_BACKEND="gtk"
case "$_infy_has" in *" Settings "*)
    SETTINGS_IFACE="org.freedesktop.impl.portal.Settings;" SETTINGS_BACKEND="infynitae;gtk" ;;
esac
# FileChooser (Open and Save dialogs) from infynitae-portal when FILE_PICKER requests it and both
# the portal binary and infynitae-files are installed.
FILECHOOSER_IFACE="" FILECHOOSER_BACKEND="gtk"
case "${FILE_PICKER:-infynitae}" in
    infynitae|auto)
        if [ "${_infy_has#* FileChooser }" != "$_infy_has" ] && [ -x "$HOME/.local/bin/infynitae-files" ]; then
            FILECHOOSER_IFACE="org.freedesktop.impl.portal.FileChooser;" FILECHOOSER_BACKEND="infynitae;gtk"
        fi
        ;;
esac
# Each file is written only when its content changes: infynitae-reload portal restarts
# xdg-desktop-portal when one is newer than its start (it reads them only then).
# (read with the shell's own read: no process started per Super+key)
_infy_put() {
    _infy_old=""
    if [ -f "$1" ]; then
        while IFS= read -r _infy_l || [ -n "$_infy_l" ]; do
            _infy_old="$_infy_old$_infy_l
"
        done < "$1"
    fi
    [ "$_infy_old" = "$2
" ] || printf '%s\n' "$2" > "$1"
}
_infy_put "$PORTAL_DATA_DIR/infynitae.portal" "[portal]
DBusName=org.freedesktop.impl.portal.desktop.infynitae
Interfaces=org.freedesktop.impl.portal.GlobalShortcuts;$SETTINGS_IFACE$FILECHOOSER_IFACE$REMOTE_IFACES
UseIn=infynitae;wlroots;"

PORTAL_CFG_DIR="$HOME/.config/xdg-desktop-portal"
[ -d "$PORTAL_CFG_DIR" ] || mkdir -p "$PORTAL_CFG_DIR"
_infy_put "$PORTAL_CFG_DIR/infynitae-portals.conf" "[preferred]
default=$DEFAULT_BACKEND
org.freedesktop.impl.portal.GlobalShortcuts=infynitae
org.freedesktop.impl.portal.RemoteDesktop=$RD_BACKEND
org.freedesktop.impl.portal.ScreenCast=$SCREENCAST_BACKEND
org.freedesktop.impl.portal.Screenshot=$SCREENSHOT_BACKEND
org.freedesktop.impl.portal.Settings=$SETTINGS_BACKEND
org.freedesktop.impl.portal.FileChooser=$FILECHOOSER_BACKEND
org.freedesktop.impl.portal.AppChooser=gtk
org.freedesktop.impl.portal.Notification=gtk"
unset -f _infy_put
unset _infy_old _infy_l _infy_pbin _infy_stamp _infy_has

# Ensure infynitae-portal is running
PORTAL_LOG="$HOME/.local/state/infynitae/portal.log"
[ -d "$HOME/.local/state/infynitae" ] || mkdir -p "$HOME/.local/state/infynitae"
for PORTAL_BIN in "$HOME/.local/bin/infynitae-portal" "$INFYNITAE_DIR/live/infynitae-portal"; do
    [ -x "$PORTAL_BIN" ] && break
done
# one instance. Every Super+key runs this file, so the running portal is found by the PID it was
# started with (a shell builtin read, no process scan: pgrep -f cost 14 ms a press), and only
# when that is gone by its program path (kernel process names stop at 15 characters).
_infy_portal_pid="${XDG_RUNTIME_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/infynitae}/infynitae-portal.pid"
_infy_portal_up=false
if [ -r "$_infy_portal_pid" ] && read -r _infy_p < "$_infy_portal_pid" 2>/dev/null \
    && [ -n "$_infy_p" ] && [ -d "/proc/$_infy_p" ] && [ -O "/proc/$_infy_p" ] \
    && [ -r "/proc/$_infy_p/comm" ] && read -r _infy_c < "/proc/$_infy_p/comm" \
    && [ "$_infy_c" = "infynitae-porta" ]; then
    _infy_portal_up=true
elif _infy_p=$(pgrep -u "$(id -u)" -f '(^|/)infynitae-portal( |$)' 2>/dev/null | head -1) && [ -n "$_infy_p" ]; then
    echo "$_infy_p" > "$_infy_portal_pid" 2>/dev/null
    _infy_portal_up=true
fi
if [ -x "$PORTAL_BIN" ] && [ "$_infy_portal_up" = false ]; then
    _infy_portal_lock="${_infy_portal_pid%.pid}.lock"
    if command -v flock >/dev/null 2>&1; then
        (
            flock -n 9 || exit 0
            if [ -r "$_infy_portal_pid" ] && read -r _infy_p < "$_infy_portal_pid" 2>/dev/null \
                && [ -n "$_infy_p" ] && [ -d "/proc/$_infy_p" ] && [ -O "/proc/$_infy_p" ] \
                && [ -r "/proc/$_infy_p/comm" ] && read -r _infy_c < "/proc/$_infy_p/comm" \
                && [ "$_infy_c" = "infynitae-porta" ]; then
                exit 0
            fi
            if [ -f "$PORTAL_LOG" ] && [ "$(wc -c < "$PORTAL_LOG" 2>/dev/null || echo 0)" -gt 2097152 ]; then
                mv -f "$PORTAL_LOG" "$PORTAL_LOG.old" 2>/dev/null || true
            fi
            if command -v setpriv >/dev/null 2>&1; then
                setpriv --no-new-privs --inh-caps=-all "$PORTAL_BIN" >> "$PORTAL_LOG" 2>&1 9>&- &
            else
                "$PORTAL_BIN" >> "$PORTAL_LOG" 2>&1 9>&- &
            fi
            echo $! > "$_infy_portal_pid" 2>/dev/null
        ) 9>"$_infy_portal_lock" 2>/dev/null
    else
        if [ -f "$PORTAL_LOG" ] && [ "$(wc -c < "$PORTAL_LOG" 2>/dev/null || echo 0)" -gt 2097152 ]; then
            mv -f "$PORTAL_LOG" "$PORTAL_LOG.old" 2>/dev/null || true
        fi
        if command -v setpriv >/dev/null 2>&1; then
            setpriv --no-new-privs --inh-caps=-all "$PORTAL_BIN" >> "$PORTAL_LOG" 2>&1 &
        else
            "$PORTAL_BIN" >> "$PORTAL_LOG" 2>&1 &
        fi
        echo $! > "$_infy_portal_pid" 2>/dev/null
    fi
    unset _infy_portal_lock
fi
unset _infy_portal_pid _infy_portal_up _infy_p _infy_c

# 8. Resolve WAYLAND_DISPLAY, DISPLAY and XAUTHORITY
# WAYLAND_DISPLAY when unset: the socket the newest compositor start announced, else the first
# real socket (not a symlink some other tool left).
if [ -z "$WAYLAND_DISPLAY" ] && [ -n "$XDG_RUNTIME_DIR" ]; then
    sock=$(grep -o 'Listening on Wayland socket: [^ ]*' "$HOME/.local/state/infynitae/session.log" 2>/dev/null | tail -1 | cut -d' ' -f5)
    if [ -n "$sock" ] && [ -S "$XDG_RUNTIME_DIR/$sock" ]; then
        export WAYLAND_DISPLAY="$sock"
    else
        for wsock in "$XDG_RUNTIME_DIR"/wayland-[0-9]*; do
            if [ -S "$wsock" ] && [ ! -L "$wsock" ]; then
                export WAYLAND_DISPLAY="${wsock##*/}"
                break
            fi
        done
    fi
fi

# Resolve DISPLAY: prioritize active unix socket owned by the current user
# (INFYNITAE_ENV_TMP: a folder used instead of /tmp, for tests)
_infy_x11="${INFYNITAE_ENV_TMP:-/tmp}/.X11-unix"
if [ -z "$DISPLAY" ] || [ ! -S "$_infy_x11/X${DISPLAY#*:}" ] || [ ! -O "$_infy_x11/X${DISPLAY#*:}" ]; then
    for xsock in "$_infy_x11"/X*; do
        if [ -S "$xsock" ] && [ -O "$xsock" ]; then
            num="${xsock##*/X}"
            export DISPLAY=":$num"
            break
        fi
    done
fi


# Update XAUTHORITY if unset, pointing to a missing file, or superseded by a newer session file:
LATEST_XAUTH=""
if [ -n "$XDG_RUNTIME_DIR" ]; then
    if [ -f "$XDG_RUNTIME_DIR/infynitae-xauth" ]; then
        LATEST_XAUTH="$XDG_RUNTIME_DIR/infynitae-xauth"
    else
        for _infy_xa in "$XDG_RUNTIME_DIR"/infynitae-xauth-*; do
            [ -f "$_infy_xa" ] || continue
            if [ -z "$LATEST_XAUTH" ] || [ "$_infy_xa" -nt "$LATEST_XAUTH" ]; then
                LATEST_XAUTH="$_infy_xa"
            fi
        done
        unset _infy_xa
    fi
fi

if [ -z "$XAUTHORITY" ] || [ ! -f "$XAUTHORITY" ]; then
    if [ -n "$LATEST_XAUTH" ] && [ -f "$LATEST_XAUTH" ]; then
        export XAUTHORITY="$LATEST_XAUTH"
    elif [ -f "$HOME/.Xauthority" ]; then
        export XAUTHORITY="$HOME/.Xauthority"
    fi
elif [ -n "$LATEST_XAUTH" ] && [ -f "$LATEST_XAUTH" ] && [ "$XAUTHORITY" != "$LATEST_XAUTH" ]; then
    # Active session created a newer auth file than inherited environment variable
    export XAUTHORITY="$LATEST_XAUTH"
fi

# Maintain persistent stable symlinks for all X11 clients (Steam, Wine, Games)
if [ -n "$XAUTHORITY" ] && [ -f "$XAUTHORITY" ]; then
    if [ -n "$XDG_RUNTIME_DIR" ] && [ "$XAUTHORITY" != "$XDG_RUNTIME_DIR/infynitae-xauth" ]; then
        ln -sf "$XAUTHORITY" "$XDG_RUNTIME_DIR/infynitae-xauth" 2>/dev/null || true
    fi
    # never replace a real ~/.Xauthority (another desktop's); only ours, a symlink, and skip if already pointing to it
    if [ "$XAUTHORITY" != "$HOME/.Xauthority" ] && ! [ "$HOME/.Xauthority" -ef "$XAUTHORITY" ] \
        && { [ -L "$HOME/.Xauthority" ] || [ ! -e "$HOME/.Xauthority" ]; }; then
        ln -sf "$XAUTHORITY" "$HOME/.Xauthority" 2>/dev/null || true
    fi
fi

# 9. Notify D-Bus / systemd activation environment if available: once per session and again only
# when a pushed value changed (an Xwayland restart: new DISPLAY or XAUTHORITY), not on every Super+key
_infy_env_key="$WAYLAND_DISPLAY|$DISPLAY|$XAUTHORITY|$XDG_CURRENT_DESKTOP|$XCURSOR_THEME|$XCURSOR_SIZE|$DCONF_PROFILE|$BROWSER|${GTK_USE_PORTAL:-}|${GDK_DEBUG:-}|${QT_QPA_PLATFORMTHEME:-}|${STEAM_FORCE_DESKTOPUI_SCALING:-}"
_infy_env_stamp="${XDG_RUNTIME_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/infynitae}/infynitae-env-pushed"
_infy_env_old=""
[ -r "$_infy_env_stamp" ] && read -r _infy_env_old < "$_infy_env_stamp" 2>/dev/null
if [ "$_infy_env_old" != "$_infy_env_key" ]; then
_infy_env_pushed=0
if command -v dbus-update-activation-environment >/dev/null 2>&1; then
    dbus-update-activation-environment --systemd \
        PATH \
        WAYLAND_DISPLAY \
        DISPLAY \
        XAUTHORITY \
        XDG_CURRENT_DESKTOP \
        XDG_SESSION_DESKTOP \
        DESKTOP_SESSION \
        XDG_SESSION_TYPE \
        XCURSOR_THEME \
        XCURSOR_SIZE \
        DCONF_PROFILE \
        BROWSER \
        GDK_BACKEND \
        MOZ_ENABLE_WAYLAND \
        ELECTRON_OZONE_PLATFORM_HINT \
        STEAM_FORCE_DESKTOPUI_SCALING \
        QT_QPA_PLATFORM \
        QT_QPA_PLATFORMTHEME \
        QT_AUTO_SCREEN_SCALE_FACTOR \
        QT_WAYLAND_DISABLE_WINDOWDECORATION \
        QT_WAYLAND_RECONNECT \
        GTK_USE_PORTAL \
        GDK_DEBUG 2>/dev/null && _infy_env_pushed=1
fi
if [ "$_infy_env_pushed" -eq 0 ] && command -v systemctl >/dev/null 2>&1; then
    systemctl --user import-environment \
        PATH \
        WAYLAND_DISPLAY \
        DISPLAY \
        XAUTHORITY \
        XDG_CURRENT_DESKTOP \
        XDG_SESSION_DESKTOP \
        DESKTOP_SESSION \
        XDG_SESSION_TYPE \
        XCURSOR_THEME \
        XCURSOR_SIZE \
        DCONF_PROFILE \
        BROWSER \
        GDK_BACKEND \
        MOZ_ENABLE_WAYLAND \
        ELECTRON_OZONE_PLATFORM_HINT \
        STEAM_FORCE_DESKTOPUI_SCALING \
        QT_QPA_PLATFORM \
        QT_QPA_PLATFORMTHEME \
        QT_AUTO_SCREEN_SCALE_FACTOR \
        QT_WAYLAND_DISABLE_WINDOWDECORATION \
        QT_WAYLAND_RECONNECT \
        GTK_USE_PORTAL \
        GDK_DEBUG 2>/dev/null || true
fi
printf '%s\n' "$_infy_env_key" > "$_infy_env_stamp" 2>/dev/null
unset _infy_env_pushed
fi
unset _infy_env_key _infy_env_stamp _infy_env_old
