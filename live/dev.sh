#!/bin/sh
# dev.sh: tools for changing the desktop while it runs (see its usage below).
set -e
umask 077

ACTION="${1:-help}"
if [ $# -gt 0 ]; then
    shift
fi
STATE_DIR="$HOME/.local/state/infyae"
mkdir -p "$STATE_DIR"

# the checkout these scripts run from: the one install.sh recorded, else ~/infyae
INFYAE_DIR=; { IFS= read -r INFYAE_DIR < "$HOME/.config/infyae/checkout"; } 2>/dev/null || :
INFYAE_DIR="${INFYAE_DIR:-$HOME/infyae}"
REPO_DIR="$INFYAE_DIR"

case "$ACTION" in
    reload|r)
        # the helpers (edge, wallpaper, portal…) restart in place; windows stay open
        exec "$REPO_DIR/live/infyae-reload" all
        ;;
    logs|log|l)
        TARGET="${1:-all}"
        case "$TARGET" in
            shell|helpers|h)
                tail -n 50 -f "$STATE_DIR/helpers.log"
                ;;
            session|s)
                tail -n 50 -f "$STATE_DIR/session.log"
                ;;
            crash|c)
                if [ -f "$STATE_DIR/crash.log" ]; then
                    tail -n 50 -f "$STATE_DIR/crash.log"
                else
                    echo "No crashes recorded in $STATE_DIR/crash.log"
                fi
                ;;
            *)
                echo "Streaming logs (Ctrl+C to stop)"
                touch "$STATE_DIR/session.log" "$STATE_DIR/helpers.log"
                tail -n 30 -f "$STATE_DIR/session.log" "$STATE_DIR/helpers.log" "$STATE_DIR/crash.log" 2>/dev/null
                ;;
        esac
        ;;
    test|nested|t)
        if [ -z "$WAYLAND_DISPLAY" ] && [ -z "$DISPLAY" ]; then
            echo "Error: 'infyae-dev test' runs a nested window inside an existing desktop (e.g. KDE)." >&2
            echo "On a TTY console, run:  infyae-session" >&2
            exit 1
        fi
        echo "==> Opening Infyae in a nested window (the running desktop stays untouched)"
        CARGO_BIN="${CARGO_TARGET_DIR:-$REPO_DIR/target}/release/infyae"
        if [ ! -f "$CARGO_BIN" ]; then
            CARGO_BIN="$HOME/.local/bin/infyae"
        fi
        exec "$CARGO_BIN" --nested --title "Infyae nested" --width 1280 --height 800 "$@"
        ;;
    build|b)
        echo "==> Building infyae (release)..."
        cd "$REPO_DIR"
        cargo build --release -p infyae
        cp -f "${CARGO_TARGET_DIR:-target}/release/infyae" "$HOME/.local/bin/infyae"
        echo "==> Installed ~/.local/bin/infyae"
        ;;
    check|test-all)
        echo "==> Checking architecture..."
        cd "$REPO_DIR"
        python3 tools/verify-architecture
        echo "==> Running slot tests..."
        cargo test -p infyae-backend-headless --test t1_window_slots
        echo "==> Checks passed."
        ;;
    *)
        echo "infyae-dev"
        echo "Usage: infyae-dev <command>"
        echo ""
        echo "Commands:"
        echo "  reload, r       Restart the helpers in place: edge, wallpaper, portal… (windows stay)"
        echo "  test, t         Open a nested window to test compositor changes"
        echo "  logs, l [type]  Stream logs (all, helpers, session, crash)"
        echo "  build, b        Build release binary and install to ~/.local/bin/infyae"
        echo "  check           Verify architecture and run slot tests"
        ;;
esac
