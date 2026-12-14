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
    # Remember a clean syntax check in the runtime dir with the config's mtime, so warm
    # Super+key presses skip spawning `sh -n` while any edit, rollback or path change re-checks.
    _infy_cfg_ok=0
    _infy_cfg_stamp=""
    case "$_infy_config" in
        /*)
            if [ -n "${XDG_RUNTIME_DIR:-}" ] && [ -d "$XDG_RUNTIME_DIR" ] && [ -O "$XDG_RUNTIME_DIR" ]; then
                _infy_cfg_stamp="$XDG_RUNTIME_DIR/infynitae-config-ok"
                if [ -r "$_infy_cfg_stamp" ] \
                    && ! [ "$_infy_config" -nt "$_infy_cfg_stamp" ] \
                    && ! [ "$_infy_config" -ot "$_infy_cfg_stamp" ]; then
                    _infy_cfg_seen=""
                    IFS= read -r _infy_cfg_seen < "$_infy_cfg_stamp" 2>/dev/null || _infy_cfg_seen=""
                    if [ "$_infy_cfg_seen" = "$_infy_config" ]; then
                        _infy_cfg_ok=1
                    fi
                fi
            fi
            ;;
    esac
    # the mtime is taken before the check: an edit made while it runs is newer and re-checks
    _infy_cfg_new=""
    if [ "$_infy_cfg_ok" = 0 ] && [ -n "$_infy_cfg_stamp" ]; then
        _infy_cfg_new="$_infy_cfg_stamp.$$"
        if ! { printf '%s\n' "$_infy_config" > "$_infy_cfg_new" \
            && touch -r "$_infy_config" "$_infy_cfg_new"; } 2>/dev/null; then
            rm -f "$_infy_cfg_new" 2>/dev/null || true
            _infy_cfg_new=""
        fi
    fi
    if [ "$_infy_cfg_ok" = 1 ]; then
        . "$_infy_config"
    elif sh -n "$_infy_config" 2>/dev/null; then
        [ -z "$_infy_cfg_new" ] || mv -f "$_infy_cfg_new" "$_infy_cfg_stamp" 2>/dev/null || true
        . "$_infy_config"
    else
        if [ -n "$_infy_cfg_stamp" ]; then
            rm -f "$_infy_cfg_stamp.$$" "$_infy_cfg_stamp" 2>/dev/null || true
        fi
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
    unset _infy_cfg_ok _infy_cfg_stamp _infy_cfg_seen _infy_cfg_new
fi
unset _infy_config
# A switch is on for 1, true, yes or on in any case, as the compositor reads it (parse_bool in
# crates/infynitae-wayland/src/lib.rs); the patterns spare a process per call
infy_on() {
    case "${1:-}" in
        1|[Tt][Rr][Uu][Ee]|[Yy][Ee][Ss]|[Oo][Nn]) return 0 ;;
        *) return 1 ;;
    esac
}

# settings renamed (live/config-renames): the old name still works where the new one is not set.
# A third column "or": several old switches into one new one, on when any of them is on. "A=B":
# the word A in the old value is B in the new one. "last": the last line in the config among the new
# name and the old ones merged into it with "last" gives the value, whichever name it has. An update
# writes the result into the config (install_config in live/install-lib.sh asks this loop for it).
_infy_renames_file="${_infy_renames:-$INFYNITAE_DIR/live/config-renames}"
if [ -f "$_infy_renames_file" ]; then
    _infy_merged=" "
    while read -r _infy_old _infy_new _infy_how _infy_rest; do
        case "$_infy_old$_infy_new" in
            '' | '#'* | *[!A-Z0-9_]*) continue ;; # blank lines, comments, retired names ("-")
        esac
        eval "_infy_v=\"\${$_infy_old:-}\" _infy_n=\"\${$_infy_new:-}\""
        [ -n "$_infy_v" ] || continue
        case "$_infy_how" in
            or)
                case "$_infy_merged" in
                    *" $_infy_new "*) infy_on "$_infy_v" || continue ;; # set by an earlier old name
                    *) [ -z "$_infy_n" ] || continue ;;
                esac
                ! infy_on "$_infy_v" || _infy_v=true
                _infy_merged="$_infy_merged$_infy_new "
                ;;
            last)
                _infy_w=$(awk -v n="$_infy_new" '$2 == n && $3 == "last" { printf "|%s", $1 }' "$_infy_renames_file")
                _infy_w=$(grep -E "^($_infy_new$_infy_w)=" "${CONFIG_FILE:-$HOME/.config/infynitae/config}" | tail -n 1)
                [ "${_infy_w%%=*}" = "$_infy_old" ] || continue
                ;;
            *=*)
                [ -z "$_infy_n" ] || continue
                _infy_out=
                case $- in *f*) _infy_noglob=1 ;; *) _infy_noglob=0; set -f ;; esac
                for _infy_w in $(printf '%s' "$_infy_v" | tr ',' ' '); do
                    [ "$_infy_w" != "${_infy_how%%=*}" ] || _infy_w="${_infy_how#*=}"
                    _infy_out="${_infy_out:+$_infy_out }$_infy_w"
                done
                [ "$_infy_noglob" = 0 ] && set +f
                unset _infy_noglob
                _infy_v="$_infy_out"
                ;;
            *) [ -z "$_infy_n" ] || continue ;;
        esac
        eval "$_infy_new=\"\$_infy_v\""
    done < "$_infy_renames_file"
    unset _infy_old _infy_new _infy_how _infy_rest _infy_v _infy_n _infy_w _infy_out _infy_merged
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
