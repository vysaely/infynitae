#!/bin/sh
# Starts Infyae as a nested window on the desktop, with session.sh inside it.
# Close the window to end it. Log: live/logs/last.log in the checkout

# the checkout these scripts run from: the one install.sh recorded, else ~/infyae
INFYAE_DIR=; { IFS= read -r INFYAE_DIR < "$HOME/.config/infyae/checkout"; } 2>/dev/null || :
INFYAE_DIR="${INFYAE_DIR:-$HOME/infyae}"
BIN="$HOME/.local/bin/infyae"
if [ ! -x "$BIN" ] && [ -x "$INFYAE_DIR/target/release/infyae" ]; then
    BIN="$INFYAE_DIR/target/release/infyae"
fi
XWLS=""
if command -v xwayland-satellite >/dev/null 2>&1; then
    XWLS="--xwayland-satellite $(command -v xwayland-satellite)"
fi
mkdir -p "$INFYAE_DIR/live/logs"
exec "$BIN" --nested --width 1600 --height 900 $XWLS "$@" \
    --exec "$INFYAE_DIR/live/session.sh" > "$INFYAE_DIR/live/logs/last.log" 2>&1
