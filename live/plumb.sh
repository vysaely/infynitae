#!/usr/bin/env bash
# Plan 9 Plumber-style context router for Infynitae.
# Reads the current Wayland primary selection (or $1) and routes URLs, file:line references,
# audio files, and local paths to the right app cleanly.
set -euo pipefail

raw="${1:-}"
if [ -z "$raw" ]; then
  if command -v wl-paste >/dev/null 2>&1; then
    raw="$(wl-paste --primary --no-newline 2>/dev/null || wl-paste --no-newline 2>/dev/null || true)"
  fi
fi

# Trim surrounding whitespace and quotes
target="$(printf '%s' "$raw" | sed -e 's/^[[:space:]"'\''<(`]*//' -e 's/[[:space:]"'\''>),.;:]*$//')"
[ -n "$target" ] || exit 0

# 1. Web URLs
case "$target" in
  http://*|https://*)
    exec xdg-open "$target" >/dev/null 2>&1 &
    exit 0
    ;;
esac

# Expand leading ~
case "$target" in
  "~/"*) target="$HOME/${target#~/}" ;;
esac

# 2. file:line[:col] code reference
file_part="$target"
line_part=""
if [[ "$target" =~ ^(.+):([0-9]+)(:[0-9]+)?$ ]]; then
  cand="${BASH_REMATCH[1]}"
  if [ -f "$cand" ]; then
    file_part="$cand"
    line_part="${BASH_REMATCH[2]}"
  fi
fi

# 3. Existing local path
if [ -e "$file_part" ]; then
  # Audio files -> Melodyae if installed, else xdg-open
  case "${file_part,,}" in
    *.mp3|*.flac|*.ogg|*.opus|*.wav|*.m4a|*.aac)
      if command -v melodyae >/dev/null 2>&1; then
        exec melodyae "$file_part" >/dev/null 2>&1 &
        exit 0
      fi
      ;;
  esac

  # file:line -> editor with line jump if supported
  if [ -n "$line_part" ]; then
    editor="${VISUAL:-${EDITOR:-}}"
    case "$(basename "${editor:-}")" in
      code|codium|zed)
        exec "$editor" --goto "$file_part:$line_part" >/dev/null 2>&1 &
        exit 0
        ;;
      hx|nvim|vim|nano)
        if command -v "${TERMINAL:-foot}" >/dev/null 2>&1; then
          exec "${TERMINAL:-foot}" -e "$editor" "+$line_part" "$file_part" >/dev/null 2>&1 &
          exit 0
        fi
        ;;
    esac
  fi

  exec xdg-open "$file_part" >/dev/null 2>&1 &
  exit 0
fi

exit 0
