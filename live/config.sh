#!/bin/sh
# Sourced by the session scripts instead of ~/.config/infynitae/config itself: loads the user's
# settings, then fixes the ones that are also environment variables other programs read.
# Rule for writers: values written into ~/.config/infynitae/config must be single-quoted shell
# literals, never interpolated raw.

# the checkout these scripts run from: the one install.sh recorded, else ~/infynitae
INFYNITAE_DIR=; { IFS= read -r INFYNITAE_DIR < "$HOME/.config/infynitae/checkout"; } 2>/dev/null || :
INFYNITAE_DIR="${INFYNITAE_DIR:-$HOME/infynitae}"

# the layout env.sh found (the system's), for a config that leaves it empty
_infy_layout="${XKB_DEFAULT_LAYOUT:-}" _infy_options="${XKB_DEFAULT_OPTIONS:-}"
_infy_config="${CONFIG_FILE:-$HOME/.config/infynitae/config}"
if [ -f "$_infy_config" ]; then
    if sh -n "$_infy_config" 2>/dev/null; then
        . "$_infy_config"
    else
        # a line the shell cannot read would end the script loading it (and the session with it):
        # only the settings that read on their own load, the others keep their defaults
        # (live/config-check names them in a notification)
        while IFS= read -r _infy_line || [ -n "$_infy_line" ]; do
            case "$_infy_line" in
                '' | '#'* | ' '*'#'* | '	'*'#'*) ;;
                *=*)
                    if sh -n -c "$_infy_line" 2>/dev/null; then
                        eval "$_infy_line" 2>/dev/null || true
                    fi
                    ;;
            esac
        done < "$_infy_config"
        unset _infy_line
    fi
fi
unset _infy_config
# settings renamed (live/config-renames): the old name still works where the new one is not set
_infy_renames_file="${_infy_renames:-$INFYNITAE_DIR/live/config-renames}"
if [ -f "$_infy_renames_file" ]; then
    while read -r _infy_old _infy_new _infy_rest; do
        case "$_infy_old$_infy_new" in
            '' | '#'* | *[!A-Z0-9_]*) continue ;; # blank lines, comments, retired names ("-")
        esac
        eval "[ -n \"\${$_infy_new:-}\" ] || [ -z \"\${$_infy_old:-}\" ] || $_infy_new=\"\$$_infy_old\""
    done < "$_infy_renames_file"
    unset _infy_old _infy_new _infy_rest
fi
unset _infy_renames_file

# the compositor checked the layout it uses makes a keymap (an empty or misspelled one does
# not) and gives it to what it starts: the apps use that one, never another
if [ -n "${INFYNITAE_XKB_LAYOUT:-}" ]; then
    export XKB_DEFAULT_LAYOUT="$INFYNITAE_XKB_LAYOUT"
    if [ -n "${INFYNITAE_XKB_OPTIONS:-}" ]; then export XKB_DEFAULT_OPTIONS="$INFYNITAE_XKB_OPTIONS"; else unset XKB_DEFAULT_OPTIONS; fi
fi
# XKB_DEFAULT_LAYOUT="" in the config means the system's layout: never an empty variable, which
# xkbcommon takes as no layout, so apps that build their own keymap from it (kitty) type nothing
if [ -z "${XKB_DEFAULT_LAYOUT:-}" ]; then
    export XKB_DEFAULT_LAYOUT="${_infy_layout:-us}"
fi
if [ -z "${XKB_DEFAULT_OPTIONS:-}" ]; then
    if [ -n "$_infy_options" ]; then export XKB_DEFAULT_OPTIONS="$_infy_options"; else unset XKB_DEFAULT_OPTIONS; fi
fi
unset _infy_layout _infy_options

# BROWSER is also the variable command-line programs (git, gh, Python's webbrowser, sign-in
# flows) run to open a link, as one program name: "auto" means the desktop's default opener
# (xdg-open), never a program "auto", and never a command with a space in it.
case "${BROWSER:-auto}" in
    auto) export BROWSER="xdg-open" ;;
esac

# WALLPAPER in the config may be written with '~' or '$HOME' in single quotes: expand it
case "${WALLPAPER:-}" in
    "~/"*) WALLPAPER="$HOME/${WALLPAPER#\~/}" ;;
    '$HOME/'*) WALLPAPER="$HOME/${WALLPAPER#\$HOME/}" ;;
    '${HOME}/'*) WALLPAPER="$HOME/${WALLPAPER#\$\{HOME\}/}" ;;
esac

# Find helper program: installed build (~/.local/bin), live script, or PATH
infy_bin() {
    for _infy_b in "$@"; do
        if [ -x "$HOME/.local/bin/$_infy_b" ]; then
            echo "$HOME/.local/bin/$_infy_b"
            return 0
        elif [ -x "$INFYNITAE_DIR/live/$_infy_b" ]; then
            echo "$INFYNITAE_DIR/live/$_infy_b"
            return 0
        elif command -v "$_infy_b" >/dev/null 2>&1; then
            command -v "$_infy_b"
            return 0
        fi
    done
    return 1
}

# A switch is on for 1, true, yes or on in any case, as the compositor reads it (parse_bool in
# crates/infynitae-wayland/src/lib.rs); the patterns spare a process per call
infy_on() {
    case "${1:-}" in
        1|[Tt][Rr][Uu][Ee]|[Yy][Ee][Ss]|[Oo][Nn]) return 0 ;;
        *) return 1 ;;
    esac
}
