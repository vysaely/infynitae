#!/bin/sh
# Infynitae's shortcut actions (the compositor runs: launch.sh <action>)
# Dispatches shortcuts: terminal (Super+Q), file-manager (Super+E), apps (Super+W), windows (Super+L)
# The keys follow the owner's rule (2026-10-31): often used on the left hand (Super+Tab, Q, W, E, D,
# A, S, C, V), rare on the right (Super+Shift+L, Shift+O, Shift+P, Shift+I, Alt+P, Shift+BackSpace).

# the checkout these scripts run from: the one install.sh recorded, else ~/infynitae
INFYNITAE_DIR=; { IFS= read -r INFYNITAE_DIR < "$HOME/.config/infynitae/checkout"; } 2>/dev/null || :
INFYNITAE_DIR="${INFYNITAE_DIR:-$HOME/infynitae}"
ACTION="$1"

_infy_fast_env=false
if [ "${INFYNITAE_SETTINGS_APPLIED:-0}" = "1" ] && [ -n "${WAYLAND_DISPLAY:-}" ] \
    && [ -n "${XDG_RUNTIME_DIR:-}" ] && [ -f "$INFYNITAE_DIR/live/config.sh" ] \
    && [ -r "$XDG_RUNTIME_DIR/infynitae-env-pushed" ] \
    && [ -r "$XDG_RUNTIME_DIR/infynitae-portal.pid" ]; then
    IFS= read -r _infy_ep < "$XDG_RUNTIME_DIR/infynitae-env-pushed" 2>/dev/null || _infy_ep=""
    IFS= read -r _infy_pp < "$XDG_RUNTIME_DIR/infynitae-portal.pid" 2>/dev/null || _infy_pp=""
    case "$_infy_ep" in
        "$WAYLAND_DISPLAY|"*)
            if [ -n "$_infy_pp" ] && [ -d "/proc/$_infy_pp" ] && [ -O "/proc/$_infy_pp" ] \
                && [ -r "/proc/$_infy_pp/comm" ]; then
                IFS= read -r _infy_pc < "/proc/$_infy_pp/comm" 2>/dev/null || _infy_pc=""
                [ "$_infy_pc" = "infynitae-porta" ] && _infy_fast_env=true
            fi
            ;;
    esac
    unset _infy_ep _infy_pp _infy_pc
fi

if [ "$_infy_fast_env" = true ]; then
    # Live session already ran env.sh, synced this WAYLAND_DISPLAY, and has the portal running;
    # only re-read the user's config (0 external processes).
    . "$INFYNITAE_DIR/live/config.sh"
    case ":$PATH:" in
        *":$HOME/.local/bin:"*) ;;
        *) export PATH="$HOME/.local/bin:$PATH" ;;
    esac
elif [ -f "$INFYNITAE_DIR/live/env.sh" ]; then
    . "$INFYNITAE_DIR/live/env.sh"
fi
unset _infy_fast_env

# env.sh loaded the user's config (live/config.sh) and resolved WAYLAND_DISPLAY, DISPLAY and
# XAUTHORITY; a second copy of both ran here on every Super+key until 2026-11-06

# When memory runs out, the kernel ends an app before the desktop (session.sh, 1c): what an
# action opens gets an out-of-memory score of 300; the lock screen keeps the desktop's
if [ "$ACTION" != lock-screen ]; then
    oom=""
    read -r oom < /proc/self/oom_score_adj 2>/dev/null || true
    [ -n "$oom" ] && [ "$oom" -lt 300 ] && { echo 300 > /proc/self/oom_score_adj; } 2>/dev/null
fi

# Allow complete user-script overrides in ~/.config/infynitae/launch.sh if present
USER_SCRIPT="$HOME/.config/infynitae/launch.sh"
if [ -x "$USER_SCRIPT" ]; then
    exec "$USER_SCRIPT" "$ACTION"
fi

# The terminal: TERMINAL from the config, else the first installed (kitty, alacritty, foot…).
# Assigns TERM_CMD directly so Super+Q / Super+E do not fork a command-substitution subshell.
resolve_terminal() {
    if [ -n "${TERMINAL:-}" ] && [ "$TERMINAL" != "auto" ]; then
        TERM_CMD="$TERMINAL"
        return
    fi
    for t in kitty alacritty foot wezterm ghostty konsole xfce4-terminal gnome-terminal urxvt xterm; do
        if command -v "$t" >/dev/null 2>&1; then
            TERM_CMD="$t"
            return
        fi
    done
    TERM_CMD=""
}

# Resolve TERMINAL lazily only inside actions that spawn a terminal (avoid subshell + PATH scan on every shortcut).
TERM_CMD=""

INFYNITAE_BIN="${INFYNITAE_BIN:-}"
if [ -z "$INFYNITAE_BIN" ]; then
    if command -v infynitae >/dev/null 2>&1; then
        INFYNITAE_BIN="infynitae"
    else
        INFYNITAE_BIN="$HOME/.local/bin/infynitae"
    fi
fi

# The edge (ENABLE_EDGE) serves Super+W, Super+L, Super+A and Super+V when it is on and installed
# (EDGE_BIN; its name before 2026-10-31, infynitae-island, until an update builds the new one)
edge_on() {
    infy_on "${ENABLE_EDGE:-true}" || return 1
    for EDGE_BIN in "$HOME/.local/bin/infynitae-edge" "$HOME/.local/bin/infynitae-island"; do
        [ -x "$EDGE_BIN" ] && return 0
    done
    return 1
}

# Fast path for opening/toggling a panel on the already-running edge daemon without spawning a
# second infynitae-edge-apps binary (matches live/edge-apps/src/wayland.rs::send_panel).
edge_open() {
    _eo_rt="${XDG_RUNTIME_DIR:-}"
    if [ -n "$_eo_rt" ] && [ -r "$_eo_rt/infynitae-edge-rs.pid" ]; then
        IFS= read -r _eo_pid < "$_eo_rt/infynitae-edge-rs.pid" 2>/dev/null || _eo_pid=""
        case "$_eo_pid" in
            ''|*[!0-9]*) ;;
            *)
                if [ "$_eo_pid" -gt 1 ] && [ -d "/proc/$_eo_pid" ] && [ -O "/proc/$_eo_pid" ] \
                    && [ -r "/proc/$_eo_pid/comm" ]; then
                    IFS= read -r _eo_comm < "/proc/$_eo_pid/comm" 2>/dev/null || _eo_comm=""
                    case "$_eo_comm" in
                        infynitae-edge|infynitae-edge-*)
                            if printf '%s\n' "$1" > "$_eo_rt/infynitae-edge-rs.panel" 2>/dev/null \
                                && { kill -s RTMIN+2 "$_eo_pid" 2>/dev/null || kill -36 "$_eo_pid" 2>/dev/null; }; then
                                exit 0
                            fi
                            ;;
                    esac
                fi
                ;;
        esac
    fi
    exec "$EDGE_BIN" "${2:-$1}"
}

notify_err() {
    if command -v notify-send >/dev/null 2>&1; then
        notify-send -a Infynitae "$1" "${2:-}" 2>/dev/null || true
    fi
}

case "$ACTION" in
    terminal)
        # Super+Q: Terminal emulator (auto-detects kitty, alacritty, foot, or uses $TERMINAL);
        # with a command and its arguments (xdg-terminal-exec): that command in it
        resolve_terminal
        if [ -n "$TERM_CMD" ] && [ $# -gt 1 ]; then
            shift
            exec $TERM_CMD -e "$@"
        elif [ -n "$TERM_CMD" ]; then
            exec $TERM_CMD
        else
            echo "[infynitae] Error: No terminal emulator found. Please install kitty, alacritty, or foot." >&2
            notify_err "No terminal installed" "Install foot, kitty or alacritty, or set TERMINAL in config."
        fi
        ;;
    tablet-mode)
        # the convertible folded (on) or opened (off): opened, a keyboard that is showing goes away.
        [ "$2" = off ] && sh "$0" osk hide
        ;;
    osk)
        # the on-screen keyboard (squeekboard) shown or hidden; the compositor asks when a text
        # field is pressed or goes away, the panel's switch by hand. squeekboard's own showing
        # (for every active field) stays off. The session starts it hidden (session.sh); one
        # that is not running (OSK="off", or it ended) starts here and keeps running.
        command -v squeekboard >/dev/null 2>&1 || {
            [ "$2" = show ] && notify-send -a Infynitae "On-screen keyboard" \
                "It needs squeekboard: sudo pacman -S squeekboard" 2>/dev/null
            exit 0
        }
        osk_call() {
            gdbus call --session --dest sm.puri.OSK0 --object-path /sm/puri/OSK0 \
                --method sm.puri.OSK0.SetVisible "$1" >/dev/null 2>&1
        }
        if [ "$2" = show ]; then
            gsettings set org.gnome.desktop.a11y.applications screen-keyboard-enabled false 2>/dev/null
            if ! pgrep -u "$(id -u)" -x squeekboard >/dev/null; then
                squeekboard >/dev/null 2>&1 &
                # on the bus within about two seconds
                for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
                    osk_call true && exit 0
                    sleep 0.1
                done
            fi
            osk_call true
        else
            pgrep -u "$(id -u)" -x squeekboard >/dev/null && osk_call false
        fi
        ;;
    game-mode)
        # a fullscreen game started ("on <pid>") or ended ("off <pid>"), shown directly or not:
        # Feral's gamemode, when installed, runs the CPU at full speed while it lasts. An X11
        # game's process is xwayland-satellite's, which is enough for the CPU mode
        # "on <pid> quiet": a fullscreen window or one that plays like a game (not a maximised
        # browser): notifications wait too
        read -r gm_mode gm_pid gm_quiet <<GM_ARGS
$2
GM_ARGS
        [ "$gm_mode" = on ] && call=RegisterGame || call=UnregisterGame
        gdbus call --session --dest com.feralinteractive.GameMode \
            --object-path /com/feralinteractive/GameMode \
            --method "com.feralinteractive.GameMode.$call" "$gm_pid" >/dev/null 2>&1
        # GAME_QUIET: a notification drawn over the game ends its direct path to the screen
        # (and tearing) until it goes, so none show until the game ends (they are still listed).
        # The edge holds them while the game-quiet file is there; mako's do-not-disturb does
        # for mako. One the owner turned on stays on (only the one set here is removed)
        if infy_on "${GAME_QUIET:-true}"; then
            gm_dir="${XDG_RUNTIME_DIR:-/tmp}/infynitae"
            gm_mark="$gm_dir/game-quiet"
            gm_mako="$gm_dir/game-quiet-mako"
            if [ "$gm_mode" = on ] && [ "$gm_quiet" = quiet ]; then
                mkdir -p "$gm_dir" && : > "$gm_mark"
                if command -v makoctl >/dev/null 2>&1 && pidof mako >/dev/null 2>&1 \
                    && ! makoctl mode 2>/dev/null | grep -qx do-not-disturb; then
                    makoctl mode -a do-not-disturb >/dev/null 2>&1 && : > "$gm_mako"
                fi
            elif [ "$gm_mode" = off ]; then
                rm -f "$gm_mark"
                if [ -e "$gm_mako" ]; then
                    makoctl mode -r do-not-disturb >/dev/null 2>&1
                    rm -f "$gm_mako"
                fi
            fi
        fi
        ;;
    system-monitor)
        # Super+Shift+Escape: a window of its own if one is installed, else in the terminal
        SM="${SYSTEM_MONITOR:-auto}"
        case "$SM" in
            auto|infynitae|"")
                # Infynitae's own (live/tasks) when installed; started again it focuses itself
                [ -x "$HOME/.local/bin/infynitae-tasks" ] && exec "$HOME/.local/bin/infynitae-tasks"
                for m in missioncenter gnome-system-monitor plasma-systemmonitor; do
                    command -v "$m" >/dev/null 2>&1 && exec "$m"
                done
                for m in btop htop top; do
                    if command -v "$m" >/dev/null 2>&1; then
                        resolve_terminal
                        [ -n "$TERM_CMD" ] && exec $TERM_CMD -e "$m"
                    fi
                done
                notify_err "No system monitor installed" "Run infynitae-update or install btop or htop."
                ;;
            *)
                exec sh -c "$SM"
                ;;
        esac
        ;;
    file-manager|files)
        # Super+E: File explorer (configurable via ~/.config/infynitae/config)
        FM="${FILE_MANAGER:-auto}"
        case "$FM" in
            auto|"")
                if command -v infynitae-files >/dev/null 2>&1; then
                    exec infynitae-files
                fi
                if command -v yazi >/dev/null 2>&1; then
                    resolve_terminal
                    [ -n "$TERM_CMD" ] && exec $TERM_CMD -e yazi
                fi
                if command -v lf >/dev/null 2>&1; then
                    [ -n "$TERM_CMD" ] || resolve_terminal
                    [ -n "$TERM_CMD" ] && exec $TERM_CMD -e lf
                fi
                if command -v thunar >/dev/null 2>&1; then
                    exec thunar
                elif command -v nemo >/dev/null 2>&1; then
                    exec nemo
                elif command -v dolphin >/dev/null 2>&1; then
                    exec dolphin --new-window
                elif command -v pcmanfm-qt >/dev/null 2>&1; then
                    exec pcmanfm-qt
                else
                    [ -n "$TERM_CMD" ] || resolve_terminal
                    if [ -n "$TERM_CMD" ]; then
                        exec $TERM_CMD -e sh -c "ls -la; exec \$SHELL"
                    else
                        notify_err "No file manager installed" "Run infynitae-update or set FILE_MANAGER in config."
                    fi
                fi
                ;;
            yazi)
                resolve_terminal
                [ -n "$TERM_CMD" ] && exec $TERM_CMD -e yazi
                ;;
            lf)
                resolve_terminal
                [ -n "$TERM_CMD" ] && exec $TERM_CMD -e lf
                ;;
            ranger)
                resolve_terminal
                [ -n "$TERM_CMD" ] && exec $TERM_CMD -e ranger
                ;;
            dolphin)
                exec dolphin --new-window
                ;;
            *)
                # the command itself, after any VAR=value words
                fm_cmd=$(eval "set -- $FM; while :; do case \"\$1\" in [A-Za-z_]*=*) shift ;; *) break ;; esac; done; printf '%s' \"\$1\"" 2>/dev/null || true)
                if [ -n "$fm_cmd" ] && command -v "$fm_cmd" >/dev/null 2>&1; then
                    exec sh -c "$FM"
                elif command -v infynitae-files >/dev/null 2>&1; then
                    exec infynitae-files
                else
                    notify_err "File manager not found" "$FM is not installed; set FILE_MANAGER in config."
                    exit 1
                fi
                ;;
        esac
        ;;
    windows)
        # Super+L: the open windows in the edge; without the edge the key does nothing
        edge_on && edge_open windows toggle
        ;;
    shortcuts)
        # Super+/ or Super+F1: shortcut help overlay in the edge
        edge_on && edge_open shortcuts
        ;;
    apps|launcher|edge|island)
        # Super+W: the apps in the edge, else a launcher; LAUNCHER: any command, which is also
        # how another shell (Quickshell, eww, AGS…) takes the key. A compositor from before
        # 2026-11-01 sends "launcher" for Super+W, maybe with an edge that does not know "apps".
        L="${LAUNCHER:-auto}"
        case "$L" in
            auto|""|edge|island)
                if edge_on; then
                    [ "$ACTION" = apps ] && edge_open apps
                    grep -aq 'Search apps' "$EDGE_BIN" && edge_open apps
                    edge_open windows toggle
                elif command -v fuzzel >/dev/null 2>&1; then
                    exec fuzzel
                elif command -v rofi >/dev/null 2>&1; then
                    exec rofi -show drun
                elif command -v tofi-drun >/dev/null 2>&1; then
                    exec tofi-drun
                elif command -v wofi >/dev/null 2>&1; then
                    exec wofi --show drun
                else
                    notify_err "No app launcher installed" "Enable the edge or install fuzzel."
                fi
                ;;
            fuzzel)
                exec fuzzel
                ;;
            rofi)
                exec rofi -show drun
                ;;
            tofi)
                exec tofi-drun
                ;;
            wofi)
                exec wofi --show drun
                ;;
            *)
                exec sh -c "$L"
                ;;
        esac
        ;;
    overview|radar)
        # Super+Shift+Tab: the overview, a menu of the windows to go to
        if command -v "$INFYNITAE_BIN" >/dev/null 2>&1; then
            exec "$INFYNITAE_BIN" msg overview
        elif command -v fuzzel >/dev/null 2>&1; then
            exec fuzzel
        fi
        ;;
    reload|reload-shell|restart-shell)
        # Re-apply settings and reload all configured helpers (windows stay open)
        reload_rc=0
        "$INFYNITAE_DIR/live/infynitae-reload" all >/dev/null 2>&1 || reload_rc=$?

        if pidof waybar >/dev/null 2>&1; then
            killall -SIGUSR2 waybar 2>/dev/null || true
        fi
        if pidof mako >/dev/null 2>&1; then
            makoctl reload 2>/dev/null || true
        fi

        if command -v notify-send >/dev/null 2>&1; then
            if [ "$reload_rc" -eq 0 ]; then
                notify-send -a Infynitae -u low -h int:transient:1 "Settings reloaded" 2>/dev/null || true
            else
                notify-send -a Infynitae -u critical "Could not reload settings" \
                    "Check ~/.local/state/infynitae/helpers.log or run infynitae-reload." 2>/dev/null || true
            fi
        fi
        ;;
    screenshot)
        # Super+Shift+S / PrintScreen: Screenshot dispatcher (the whole screen)
        SHOT_DIR="${SCREENSHOT_DIR:-$HOME/Pictures/Screenshots}"
        mkdir -p "$SHOT_DIR"
        SHOT_FILE="$SHOT_DIR/shot-$(date +%Y%m%d-%H%M%S).png"
        SHOT_BIN="$HOME/.local/bin/infynitae-shot"
        if [ -n "$SCREENSHOT_CMD" ]; then
            exec sh -c "$SCREENSHOT_CMD \"\$1\"" -- "$SHOT_FILE"
        elif [ -x "$SHOT_BIN" ]; then
            if "$SHOT_BIN" screen "$SHOT_FILE" >/dev/null && [ -f "$SHOT_FILE" ]; then
                if command -v notify-send >/dev/null 2>&1; then
                    notify-send -a Infynitae "Screenshot saved" "$SHOT_FILE"
                fi
            elif command -v notify-send >/dev/null 2>&1; then
                notify-send -u critical -a Infynitae "Screenshot failed" "Could not capture the screen."
            fi
        elif command -v grim >/dev/null 2>&1; then
            grim "$SHOT_FILE"
            if [ -f "$SHOT_FILE" ] && command -v wl-copy >/dev/null 2>&1; then
                wl-copy < "$SHOT_FILE"
            fi
            if [ -f "$SHOT_FILE" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a Infynitae "Screenshot saved" "$SHOT_FILE"
            fi
        elif command -v spectacle >/dev/null 2>&1; then
            spectacle -b -n -o "$SHOT_FILE" 2>/dev/null || true
            if [ -f "$SHOT_FILE" ] && command -v wl-copy >/dev/null 2>&1; then
                wl-copy < "$SHOT_FILE"
            fi
        else
            notify_err "Screenshot tool not found" "Run infynitae-update or install grim."
        fi
        ;;
    force-close-x11)
        # Super+Shift+Delete on an X11 window: its own process, found from the X11 window (all X11
        # windows share xwayland-satellite's connection), and only one inside the session: the
        # compositor started this script, so its process is the session's root
        rc=0
        "$HOME/.local/bin/infynitae-xkill" "$2" "$3" "$PPID" || rc=$?
        case "$rc" in
            0) why="" ;;
            3) why="Its process is not one this session started, so it was left running." ;;
            2) why="Finding its process needs xprop and infynitae-xres-pid (infynitae-update builds it)." ;;
            *) why="No single process was found for its window." ;;
        esac
        if [ -n "$why" ] && command -v notify-send >/dev/null 2>&1; then
            notify-send -a Infynitae "Could not end ${3:-${2:-the window}}" \
                "$why It was asked to close." 2>/dev/null || true
        fi
        ;;
    not-responding)
        # a window asked to close is still there and its app did not answer the compositor's
        # ping: $2 $3 the window, $4 its title. End ends it as Super+Shift+Delete does. Only an
        # edge that says it can ask is asked (an older one takes "ask" as a reason to restart);
        # infynitae-edge-rs.features is the name an edge installed before 2026-12-06 writes.
        name=${4:-A window}
        if edge_on && [ -n "${XDG_RUNTIME_DIR:-}" ] && cat "$XDG_RUNTIME_DIR/infynitae-edge.features" \
            "$XDG_RUNTIME_DIR/infynitae-edge-rs.features" 2>/dev/null | grep -qx ask; then
            rc=0
            answer=$(printf 'End\nWait\n' | "$EDGE_BIN" ask "$name is not responding") || rc=$?
            # 3: the edge stopped before it could ask
            if [ "$rc" != 3 ]; then
                [ "$answer" = End ] && exec "$INFYNITAE_BIN" msg force-close "$2" "$3"
                exit 0
            fi
        fi
        if command -v notify-send >/dev/null 2>&1; then
            notify-send -a Infynitae -- "$name is not responding" \
                "Super+Shift+Delete ends it." 2>/dev/null || true
        fi
        ;;
    region-screenshot)
        # Super+S (Super+Shift+R too): Interactive region screenshot of the moment the key was
        # pressed
        SHOT_DIR="${SCREENSHOT_DIR:-$HOME/Pictures/Screenshots}"
        mkdir -p "$SHOT_DIR"
        SHOT_FILE="$SHOT_DIR/region-$(date +%Y%m%d-%H%M%S).png"
        SHOT_BIN="$HOME/.local/bin/infynitae-shot"
        if [ -x "$SHOT_BIN" ]; then
            LIVE_FLAG=""
            if ! infy_on "${FREEZE_SCREENSHOT:-true}"; then
                LIVE_FLAG="--live"
            fi
            # Enter in the editor copies without writing the file (an older binary always writes it)
            if "$SHOT_BIN" region $LIVE_FLAG "$SHOT_FILE" >/dev/null \
                && command -v notify-send >/dev/null 2>&1; then
                if [ -f "$SHOT_FILE" ]; then
                    notify-send -a Infynitae "Screenshot saved" "$SHOT_FILE"
                else
                    notify-send -a Infynitae "Screenshot copied"
                fi
            fi
        elif command -v slurp >/dev/null 2>&1 && command -v grim >/dev/null 2>&1; then
            # the moment of the key press (FREEZE_SCREENSHOT): each screen is captured first and
            # shown frozen above every window while the region is chosen, then cut from it
            FREEZE_DIR=""
            FREEZERS=""
            FREEZER="$HOME/.local/bin/infynitae-wallpaper"
            if infy_on "${FREEZE_SCREENSHOT:-true}" && [ -x "$FREEZER" ]; then
                FREEZE_DIR=$(mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/infynitae-freeze.XXXXXX")
                # the output names are the only "name" keys of the snapshot
                for out in $("$INFYNITAE_BIN" msg snapshot 2>/dev/null \
                    | grep -o '"name":"[^"]*"' | cut -d'"' -f4); do
                    grim -o "$out" "$FREEZE_DIR/$out.png" 2>/dev/null || continue
                    if command -v setpriv >/dev/null 2>&1; then
                        setpriv --no-new-privs --inh-caps=-all "$FREEZER" --overlay --output "$out" "$FREEZE_DIR/$out.png" stretch &
                    else
                        "$FREEZER" --overlay --output "$out" "$FREEZE_DIR/$out.png" stretch &
                    fi
                    FREEZERS="$FREEZERS $!"
                done
                # the frozen pictures on screen before slurp opens above them
                [ -n "$FREEZERS" ] && sleep 0.2
            fi
            unfreeze() {
                [ -n "$FREEZERS" ] && kill $FREEZERS 2>/dev/null
                FREEZERS=""
                [ -n "$FREEZE_DIR" ] && rm -rf "$FREEZE_DIR"
            }
            trap unfreeze EXIT INT TERM
            GEOM=$(slurp)
            if [ -n "$GEOM" ]; then
                # what is on screen now is the frozen moment: the region is cut from it
                grim -g "$GEOM" "$SHOT_FILE"
                unfreeze
                if [ -f "$SHOT_FILE" ] && command -v wl-copy >/dev/null 2>&1; then
                    wl-copy < "$SHOT_FILE"
                fi
                if [ -f "$SHOT_FILE" ] && command -v notify-send >/dev/null 2>&1; then
                    notify-send -a Infynitae "Screenshot saved" "$SHOT_FILE"
                fi
            fi
        elif command -v spectacle >/dev/null 2>&1; then
            spectacle -r -b -n -o "$SHOT_FILE" 2>/dev/null || true
            if [ -f "$SHOT_FILE" ] && command -v wl-copy >/dev/null 2>&1; then
                wl-copy < "$SHOT_FILE"
            fi
        else
            notify_err "Region screenshot tool not found" "Run infynitae-update or install grim and slurp."
        fi
        ;;
    browser)
        # Web browser
        b="${BROWSER:-auto}"
        [ "$b" = "auto" ] && b="xdg-open"
        if [ "$b" = "xdg-open" ] || [ "$b" = "gio open" ]; then
            def=""
            if command -v xdg-settings >/dev/null 2>&1; then
                def=$(xdg-settings get default-web-browser 2>/dev/null || true)
            fi
            if [ -z "$def" ] && command -v gio >/dev/null 2>&1; then
                def=$(LC_ALL=C gio mime x-scheme-handler/https 2>/dev/null | sed -n 's/^Default application for .*: //p')
            fi
            exec gtk-launch "${def:-firefox.desktop}"
        fi
        exec sh -c "$b"
        ;;
    volume-up)
        # Volume Up: PipeWire wpctl / PulseAudio pactl / amixer + synchronous OSD
        if command -v wpctl >/dev/null 2>&1; then
            wpctl set-volume -l 1.5 @DEFAULT_AUDIO_SINK@ 5%+
            _wv=$(wpctl get-volume @DEFAULT_AUDIO_SINK@ 2>/dev/null || true)
            _w=${_wv#Volume: }; _w=${_w%% *}
            VOL=""
            case "$_w" in
                [0-9]*.[0-9]*)
                    _whole=${_w%%.*}
                    _frac=${_w#*.}00
                    _frac=${_frac%"${_frac#??}"}
                    _frac=${_frac#0}
                    VOL=$(( ${_whole:-0} * 100 + ${_frac:-0} ))
                    ;;
            esac
            if [ -n "$VOL" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Audio" -h string:x-canonical-private-synchronous:volume -h "int:value:$VOL" -t 1200 "Volume: ${VOL}%"
            fi
        elif command -v pactl >/dev/null 2>&1; then
            pactl set-sink-volume @DEFAULT_SINK@ +5% >/dev/null 2>&1
            VOL=$(pactl get-sink-volume @DEFAULT_SINK@ 2>/dev/null | grep -Po '[0-9]+(?=%)' | head -1)
            if [ -n "$VOL" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Audio" -h string:x-canonical-private-synchronous:volume -h "int:value:$VOL" -t 1200 "Volume: ${VOL}%"
            fi
        elif command -v amixer >/dev/null 2>&1; then
            VOL=$(amixer set Master 5%+ 2>/dev/null | grep -o '[0-9]*%' | head -1 | tr -d '%')
            if [ -n "$VOL" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Audio" -h string:x-canonical-private-synchronous:volume -h "int:value:$VOL" -t 1200 "Volume: ${VOL}%"
            fi
        fi
        ;;
    volume-down)
        # Volume Down: PipeWire wpctl / PulseAudio pactl / amixer + synchronous OSD
        if command -v wpctl >/dev/null 2>&1; then
            wpctl set-volume -l 1.5 @DEFAULT_AUDIO_SINK@ 5%-
            _wv=$(wpctl get-volume @DEFAULT_AUDIO_SINK@ 2>/dev/null || true)
            _w=${_wv#Volume: }; _w=${_w%% *}
            VOL=""
            case "$_w" in
                [0-9]*.[0-9]*)
                    _whole=${_w%%.*}
                    _frac=${_w#*.}00
                    _frac=${_frac%"${_frac#??}"}
                    _frac=${_frac#0}
                    VOL=$(( ${_whole:-0} * 100 + ${_frac:-0} ))
                    ;;
            esac
            if [ -n "$VOL" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Audio" -h string:x-canonical-private-synchronous:volume -h "int:value:$VOL" -t 1200 "Volume: ${VOL}%"
            fi
        elif command -v pactl >/dev/null 2>&1; then
            pactl set-sink-volume @DEFAULT_SINK@ -5% >/dev/null 2>&1
            VOL=$(pactl get-sink-volume @DEFAULT_SINK@ 2>/dev/null | grep -Po '[0-9]+(?=%)' | head -1)
            if [ -n "$VOL" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Audio" -h string:x-canonical-private-synchronous:volume -h "int:value:$VOL" -t 1200 "Volume: ${VOL}%"
            fi
        elif command -v amixer >/dev/null 2>&1; then
            VOL=$(amixer set Master 5%- 2>/dev/null | grep -o '[0-9]*%' | head -1 | tr -d '%')
            if [ -n "$VOL" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Audio" -h string:x-canonical-private-synchronous:volume -h "int:value:$VOL" -t 1200 "Volume: ${VOL}%"
            fi
        fi
        ;;
    volume-mute)
        # Volume Mute: PipeWire wpctl / PulseAudio pactl / amixer + synchronous OSD
        if command -v wpctl >/dev/null 2>&1; then
            wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle
            _wv=$(wpctl get-volume @DEFAULT_AUDIO_SINK@ 2>/dev/null || true)
            case "$_wv" in
                *MUTED*|*muted*)
                    MSG="Muted"
                    ;;
                *)
                    _w=${_wv#Volume: }; _w=${_w%% *}
                    VOL=""
                    case "$_w" in
                        [0-9]*.[0-9]*)
                            _whole=${_w%%.*}
                            _frac=${_w#*.}00
                            _frac=${_frac%"${_frac#??}"}
                            _frac=${_frac#0}
                            VOL=$(( ${_whole:-0} * 100 + ${_frac:-0} ))
                            ;;
                    esac
                    MSG="Unmuted (${VOL}%)"
                    ;;
            esac
            if command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Audio" -h string:x-canonical-private-synchronous:volume -t 1200 "$MSG"
            fi
        elif command -v pactl >/dev/null 2>&1; then
            pactl set-sink-mute @DEFAULT_SINK@ toggle >/dev/null 2>&1
            MUTED=$(pactl get-sink-mute @DEFAULT_SINK@ 2>/dev/null | grep -i yes)
            if [ -n "$MUTED" ]; then
                MSG="Muted"
            else
                VOL=$(pactl get-sink-volume @DEFAULT_SINK@ 2>/dev/null | grep -Po '[0-9]+(?=%)' | head -1)
                MSG="Unmuted (${VOL}%)"
            fi
            if command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Audio" -h string:x-canonical-private-synchronous:volume -t 1200 "$MSG"
            fi
        elif command -v amixer >/dev/null 2>&1; then
            AM_OUT=$(amixer set Master toggle 2>/dev/null)
            if printf '%s' "$AM_OUT" | grep -q '\[off\]'; then
                MSG="Muted"
            else
                VOL=$(printf '%s' "$AM_OUT" | grep -o '[0-9]*%' | head -1 | tr -d '%')
                MSG="Unmuted (${VOL:-0}%)"
            fi
            if command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Audio" -h string:x-canonical-private-synchronous:volume -t 1200 "$MSG"
            fi
        fi
        ;;
    brightness-up)
        # Brightness Up: brightnessctl / light / sysfs kernel fallback (Steam Deck, Handhelds, Laptops)
        if command -v brightnessctl >/dev/null 2>&1; then
            _b=$(brightnessctl -m set +5% 2>/dev/null || true)
            _p=${_b#*,*,*,}; _p=${_p%%,*}
            PCT=""
            case "$_p" in [0-9]*%) PCT=${_p%\%} ;; esac
            if [ -z "$PCT" ]; then
                CUR=$(brightnessctl get 2>/dev/null)
                MAX=$(brightnessctl max 2>/dev/null)
                [ -n "$CUR" ] && [ -n "$MAX" ] && [ "$MAX" -gt 0 ] && PCT=$((CUR * 100 / MAX))
            fi
            if [ -n "$PCT" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Display" -h string:x-canonical-private-synchronous:brightness -h "int:value:$PCT" -t 1200 "Brightness: ${PCT}%"
            fi
        elif command -v light >/dev/null 2>&1; then
            light -A 5
            PCT=$(light -G 2>/dev/null | awk '{print int($1)}')
            if [ -n "$PCT" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Display" -h string:x-canonical-private-synchronous:brightness -h "int:value:$PCT" -t 1200 "Brightness: ${PCT}%"
            fi
        else
            for b in /sys/class/backlight/*; do
                if [ -w "$b/brightness" ] && [ -f "$b/max_brightness" ]; then
                    read -r CUR < "$b/brightness" 2>/dev/null || CUR=0
                    read -r MAX < "$b/max_brightness" 2>/dev/null || MAX=0
                    [ "$MAX" -gt 0 ] 2>/dev/null || continue
                    STEP=$((MAX / 20))
                    [ "$STEP" -lt 1 ] && STEP=1
                    NEW=$((CUR + STEP))
                    [ "$NEW" -gt "$MAX" ] && NEW=$MAX
                    echo "$NEW" > "$b/brightness" 2>/dev/null || true
                    PCT=$((NEW * 100 / MAX))
                    if command -v notify-send >/dev/null 2>&1; then
                        notify-send -a "Display" -h string:x-canonical-private-synchronous:brightness -h "int:value:$PCT" -t 1200 "Brightness: ${PCT}%"
                    fi
                    break
                fi
            done
        fi
        ;;
    brightness-down)
        # Brightness Down: brightnessctl / light / sysfs kernel fallback (Steam Deck, Handhelds, Laptops)
        if command -v brightnessctl >/dev/null 2>&1; then
            _b=$(brightnessctl -m set 5%- 2>/dev/null || true)
            _p=${_b#*,*,*,}; _p=${_p%%,*}
            PCT=""
            case "$_p" in [0-9]*%) PCT=${_p%\%} ;; esac
            if [ -z "$PCT" ]; then
                CUR=$(brightnessctl get 2>/dev/null)
                MAX=$(brightnessctl max 2>/dev/null)
                [ -n "$CUR" ] && [ -n "$MAX" ] && [ "$MAX" -gt 0 ] && PCT=$((CUR * 100 / MAX))
            fi
            if [ -n "$PCT" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Display" -h string:x-canonical-private-synchronous:brightness -h "int:value:$PCT" -t 1200 "Brightness: ${PCT}%"
            fi
        elif command -v light >/dev/null 2>&1; then
            light -U 5
            PCT=$(light -G 2>/dev/null | awk '{print int($1)}')
            if [ -n "$PCT" ] && command -v notify-send >/dev/null 2>&1; then
                notify-send -a "Display" -h string:x-canonical-private-synchronous:brightness -h "int:value:$PCT" -t 1200 "Brightness: ${PCT}%"
            fi
        else
            for b in /sys/class/backlight/*; do
                if [ -w "$b/brightness" ] && [ -f "$b/max_brightness" ]; then
                    read -r CUR < "$b/brightness" 2>/dev/null || CUR=0
                    read -r MAX < "$b/max_brightness" 2>/dev/null || MAX=0
                    [ "$MAX" -gt 0 ] 2>/dev/null || continue
                    STEP=$((MAX / 20))
                    [ "$STEP" -lt 1 ] && STEP=1
                    NEW=$((CUR - STEP))
                    [ "$NEW" -lt 1 ] && NEW=1
                    echo "$NEW" > "$b/brightness" 2>/dev/null || true
                    PCT=$((NEW * 100 / MAX))
                    if command -v notify-send >/dev/null 2>&1; then
                        notify-send -a "Display" -h string:x-canonical-private-synchronous:brightness -h "int:value:$PCT" -t 1200 "Brightness: ${PCT}%"
                    fi
                    break
                fi
            done
        fi
        ;;
    media-play-pause)
        if command -v playerctl >/dev/null 2>&1; then
            playerctl play-pause
        fi
        ;;
    media-next)
        if command -v playerctl >/dev/null 2>&1; then
            playerctl next
        fi
        ;;
    media-prev)
        if command -v playerctl >/dev/null 2>&1; then
            playerctl previous
        fi
        ;;
    exec)
        # a user command from the config (EXEC_<NAME>="CHORD:command"), with the session's env
        [ -n "$2" ] && exec sh -c "$2"
        ;;
    lock-screen)
        # Super+Shift+L: Lock screen (native infynitae-lock, hyprlock, swaylock, gtklock, waylock)
        LOCKER="${SCREEN_LOCKER:-auto}"
        case "$LOCKER" in
            auto|"")
                if command -v infynitae-lock >/dev/null 2>&1; then
                    exec infynitae-lock
                elif command -v hyprlock >/dev/null 2>&1; then
                    exec hyprlock
                elif command -v swaylock >/dev/null 2>&1; then
                    exec swaylock -f -c 000000
                elif command -v gtklock >/dev/null 2>&1; then
                    exec gtklock
                elif command -v waylock >/dev/null 2>&1; then
                    exec waylock
                else
                    notify_err "No screen locker installed" "Run infynitae-update or install swaylock."
                fi
                ;;
            *)
                exec sh -c "$LOCKER"
                ;;
        esac
        ;;
    control-menu)
        # Super+A: the edge's control panel, else the control menu (another command: BIND_CONTROL
        # and EXEC_ in the config)
        if edge_on; then
            edge_open control
        fi
        for m in "$HOME/.local/bin/infynitae-control-menu" "$INFYNITAE_DIR/live/control-menu"; do
            if [ -x "$m" ]; then exec "$m"; fi
        done
        ;;
    clipboard-history)
        # Super+V: Clipboard history picker (the edge's clipboard panel, or MENU_PICKER / fuzzel)
        # over the compositor's own history; with a compositor from before it, cliphist's
        if edge_on && [ -z "${MENU_PICKER:-}" ]; then
            edge_open clipboard
        fi
        if LIST=$("$INFYNITAE_BIN" msg clipboard 2>/dev/null); then
            PICKER="${MENU_PICKER:-fuzzel --dmenu}"
            # a line is "[pinned:]id<TAB>text"; Escape selects nothing and leaves the clipboard
            PICK=$(printf '%s\n' "$LIST" | $PICKER)
            ID=${PICK%%"$(printf '\t')"*}
            ID=${ID#pinned:}
            [ -n "$PICK" ] && exec "$INFYNITAE_BIN" msg clipboard use "$ID"
        elif command -v cliphist >/dev/null 2>&1; then
            PICKER="${MENU_PICKER:-fuzzel --dmenu}"
            # Escape in the picker selects nothing: the clipboard is left as it was
            PICK=$(cliphist list | $PICKER)
            [ -n "$PICK" ] && printf '%s\n' "$PICK" | cliphist decode | wl-copy
        elif command -v notify-send >/dev/null 2>&1; then
            notify-send -a Infynitae "Clipboard history needs cliphist" "Install it with: sudo pacman -S cliphist"
            exit 0
        fi
        ;;
    mute|toggle-mute)
        # Discord / App Global Shortcuts portal (in-app mute only, without muting OS hardware)
        if [ -S "$XDG_RUNTIME_DIR/infynitae/shortcuts.sock" ]; then
            "$INFYNITAE_BIN" msg shortcut mute 2>/dev/null || true
        fi
        ;;
    deafen|toggle-deafen)
        # Discord / App Global Shortcuts portal (in-app deafen only, without muting OS hardware)
        if [ -S "$XDG_RUNTIME_DIR/infynitae/shortcuts.sock" ]; then
            "$INFYNITAE_BIN" msg shortcut deafen 2>/dev/null || true
        fi
        ;;
    config-check)
        # the config changed while running: what it has that was skipped (unknown, unreadable)
        # keeps its default, and a notification names it
        exec "$INFYNITAE_DIR/live/config-check" --notify >/dev/null 2>&1
        ;;
    remember-window)
        # a per-window toggle kept for the window's app (the compositor, Super+Shift+P / Super+Shift+K):
        # remember-window KEY APP on|off adds the app to the comma list KEY in the config, or takes it out
        key="${2:-}" app="${3:-}" state="${4:-}"
        case "$key" in PRIVACY_APPS|KEEP_ON_TOP) ;; *) exit 1 ;; esac
        [ -n "$app" ] || exit 1
        [ -f "$HOME/.config/infynitae/config" ] || exit 0
        # read and written by settings.sh, as the Settings cards do: the last line of KEY in either
        # quotes, every line of it rewritten
        cur=$(sh "$INFYNITAE_DIR/live/settings.sh" get "$key") || exit 1
        new=$(RW_KEY="$key" RW_APP="$app" RW_ON="$state" RW_CUR="$cur" awk '
            function trim(s) { gsub(/^[ \t]+|[ \t]+$/, "", s); return s }
            BEGIN {
                k = ENVIRON["RW_KEY"]; app = tolower(ENVIRON["RW_APP"]); on = ENVIRON["RW_ON"] == "on"
                # PRIVACY_APPS takes commas or spaces; KEEP_ON_TOP holds titles with spaces: commas only
                n = split(ENVIRON["RW_CUR"], parts, k == "PRIVACY_APPS" ? "[, \t]+" : ","); out = ""; have = 0
                for (i = 1; i <= n; i++) {
                    p = trim(parts[i]); if (p == "") continue
                    if (tolower(p) == app) { have = 1; if (!on) continue }
                    out = out (out == "" ? "" : ", ") p
                }
                if (on && !have) out = out (out == "" ? "" : ", ") app
                print out
            }') || exit 1
        [ "$new" != "$cur" ] || exit 0
        sh "$INFYNITAE_DIR/live/settings.sh" set "$key" "$new" >/dev/null
        ;;
    notify-privacy-on)
        if command -v notify-send >/dev/null 2>&1; then
            notify-send -a "Infynitae" -i security-high -h int:transient:1 -h string:x-canonical-private-synchronous:privacy -t 1500 "This window is hidden from captures" 2>/dev/null || true
        fi
        ;;
    notify-privacy-off)
        if command -v notify-send >/dev/null 2>&1; then
            notify-send -a "Infynitae" -i security-low -h int:transient:1 -h string:x-canonical-private-synchronous:privacy -t 1500 "This window shows in captures again" 2>/dev/null || true
        fi
        ;;
    notify-capture-hidden)
        # the capture dot steps aside over a fullscreen window: a capture is still never silent
        if command -v notify-send >/dev/null 2>&1; then
            notify-send -a "Infynitae" -i camera-web -h int:transient:1 -h string:x-canonical-private-synchronous:capture -t 4000 "Screen is being captured" "The red dot is hidden while a window is fullscreen" 2>/dev/null || true
        fi
        ;;
    notify-tearing-on)
        # Super+Shift+O (Super+Shift+T too): the focused window tears while fullscreen
        if command -v notify-send >/dev/null 2>&1; then
            notify-send -a "Infynitae" -i video-display -h int:transient:1 -h string:x-canonical-private-synchronous:tearing -t 1500 "Tearing is on for this window" "Fullscreen frames show at once: lowest latency" 2>/dev/null || true
        fi
        ;;
    notify-tearing-off)
        if command -v notify-send >/dev/null 2>&1; then
            notify-send -a "Infynitae" -i video-display -h int:transient:1 -h string:x-canonical-private-synchronous:tearing -t 1500 "Tearing is off for this window" "Frames wait for the screen's refresh" 2>/dev/null || true
        fi
        ;;
    notify-idle-inhibit-on)
        if command -v notify-send >/dev/null 2>&1; then
            notify-send -a "Infynitae" -i display -h int:transient:1 -h string:x-canonical-private-synchronous:idle -t 1500 "Stay awake is on" "The screens stay on until you turn it off" 2>/dev/null || true
        fi
        ;;
    notify-idle-inhibit-off)
        if command -v notify-send >/dev/null 2>&1; then
            notify-send -a "Infynitae" -i display -h int:transient:1 -h string:x-canonical-private-synchronous:idle -t 1500 "Stay awake is off" "The screens turn off after the usual time" 2>/dev/null || true
        fi
        ;;
    toggle-idle-inhibit|inhibit-idle)
        if [ -S "$XDG_RUNTIME_DIR/infynitae/shortcuts.sock" ]; then
            "$INFYNITAE_BIN" msg shortcut idle_inhibit 2>/dev/null || true
        fi
        ;;
    toggle-privacy|privacy)
        if [ -S "$XDG_RUNTIME_DIR/infynitae/shortcuts.sock" ]; then
            "$INFYNITAE_BIN" msg shortcut privacy 2>/dev/null || true
        fi
        ;;
    save-replay|clip-save|clip)
        # Super+Alt+C: the replay saved as a clip (its length: REPLAY_BUFFER_MINUTES)
        if [ -x "$HOME/.local/bin/infynitae-recorder" ]; then
            exec "$HOME/.local/bin/infynitae-recorder" save-replay
        elif command -v infynitae-recorder >/dev/null 2>&1; then
            exec infynitae-recorder save-replay
        else
            notify_err "Screen recording is not installed" "Install it: infynitae-update --with-recorder"
            exit 1
        fi
        ;;
    record-toggle|toggle-record)
        # Super+Alt+P (Super+Alt+R too): a recording started or stopped
        if [ -x "$HOME/.local/bin/infynitae-recorder" ]; then
            exec "$HOME/.local/bin/infynitae-recorder" record-toggle
        elif command -v infynitae-recorder >/dev/null 2>&1; then
            exec infynitae-recorder record-toggle
        else
            notify_err "Screen recording is not installed" "Install it: infynitae-update --with-recorder"
            exit 1
        fi
        ;;
    record-start)
        if [ -x "$HOME/.local/bin/infynitae-recorder" ]; then
            exec "$HOME/.local/bin/infynitae-recorder" record-start
        elif command -v infynitae-recorder >/dev/null 2>&1; then
            exec infynitae-recorder record-start
        else
            notify_err "Screen recording is not installed" "Install it: infynitae-update --with-recorder"
            exit 1
        fi
        ;;
    record-stop)
        if [ -x "$HOME/.local/bin/infynitae-recorder" ]; then
            exec "$HOME/.local/bin/infynitae-recorder" record-stop
        elif command -v infynitae-recorder >/dev/null 2>&1; then
            exec infynitae-recorder record-stop
        else
            notify_err "Screen recording is not installed" "Install it: infynitae-update --with-recorder"
            exit 1
        fi
        ;;
    replay-start)
        if [ -x "$HOME/.local/bin/infynitae-recorder" ]; then
            exec "$HOME/.local/bin/infynitae-recorder" replay-start
        elif command -v infynitae-recorder >/dev/null 2>&1; then
            exec infynitae-recorder replay-start
        else
            notify_err "Screen recording is not installed" "Install it: infynitae-update --with-recorder"
            exit 1
        fi
        ;;
    replay-supervisor|record-supervisor)
        if [ -x "$HOME/.local/bin/infynitae-recorder" ]; then
            exec "$HOME/.local/bin/infynitae-recorder" supervisor
        elif command -v infynitae-recorder >/dev/null 2>&1; then
            exec infynitae-recorder supervisor
        else
            notify_err "Screen recording is not installed" "Install it: infynitae-update --with-recorder"
            exit 1
        fi
        ;;
    *)
        echo "Unknown action: $ACTION" >&2
        exit 1
        ;;
esac
