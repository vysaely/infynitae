#!/bin/sh
# Builds Infynitae's C helpers and installs them into a bin directory (install.sh, update.sh).
#   build-helpers.sh <repo> <bin dir> [extras]
# The extras are the ones chosen (install-lib.sh's WITH, "recorder music"): the parts of the
# others are not built. Without that argument every part is.
# Each binary is built to a temporary file and renamed into place, so a running helper keeps its
# old file. A helper whose libraries are missing is reported, never silently skipped.
REPO="$1"
BIN="$2"
LIVE="$REPO/live"
if [ $# -ge 3 ]; then EXTRAS=" $3 "; else EXTRAS=all; fi
mkdir -p "$BIN"
FAILED=""

chosen() {
    [ "$EXTRAS" = all ] && return 0
    case "$EXTRAS" in *" $1 "*) return 0 ;; esac
    return 1
}

save_and_install_bin() {
    _staged="$1"
    _target="$2"
    chmod 755 "$_staged" || return 1
    if [ -e "$_target" ]; then
        if cmp -s "$_staged" "$_target"; then
            rm -f "$_staged"
            return 0
        fi
        cp -pf "$_target" "$_target.previous.tmp" \
            && mv -f "$_target.previous.tmp" "$_target.previous" \
            || { rm -f "$_target.previous.tmp"; return 1; }
    fi
    mv -f "$_staged" "$_target"
}

# build <name> <pkg-config modules> <sources...> [-- extra link flags]
build() {
    name="$1"
    mods="$2"
    shift 2
    srcs=""
    while [ $# -gt 0 ] && [ "$1" != "--" ]; do
        srcs="$srcs $1"
        shift
    done
    [ "$1" = "--" ] && shift
    if ! pkg-config --exists $mods 2>/dev/null; then
        echo "[build-helpers] $name: missing libraries ($mods); install them and run infynitae-update" >&2
        FAILED="$FAILED $name"
        return
    fi
    # shellcheck disable=SC2086
    if gcc -O2 -Wall $(pkg-config --cflags $mods) -o "$BIN/$name.new" $srcs $(pkg-config --libs $mods) "$@" \
        && save_and_install_bin "$BIN/$name.new" "$BIN/$name"; then
        echo "==> Built $name"
    else
        rm -f "$BIN/$name.new"
        echo "[build-helpers] $name: build failed (see above)" >&2
        FAILED="$FAILED $name"
    fi
}

build infynitae-portal "gio-2.0 gio-unix-2.0 wayland-client xkbcommon libpipewire-0.3 gbm libdrm" \
    "$LIVE/portal/infynitae-portal.c" "$LIVE/portal/remote-desktop.c" "$LIVE/portal/settings.c" \
    "$LIVE/portal/screencast.c" "$LIVE/portal/screenshot.c" "$LIVE/portal/file-chooser.c" "$LIVE/portal/file-manager.c" \
    "$LIVE/portal/wlr-virtual-pointer-protocol.c" "$LIVE/portal/virtual-keyboard-protocol.c" \
    "$LIVE/portal/xdg-output-protocol.c" "$LIVE/portal/ext-image-copy-capture-v1-protocol.c" \
    "$LIVE/portal/ext-image-capture-source-v1-protocol.c" \
    "$LIVE/portal/ext-foreign-toplevel-list-v1-protocol.c" "$LIVE/portal/linux-dmabuf-v1-protocol.c"
# drives mounting when plugged in and the lock before sleep, on one watcher of the system bus
build infynitae-bus-watch "gio-2.0 gio-unix-2.0" "$LIVE/bus-watch/infynitae-bus-watch.c"
build infynitae-polkit "polkit-agent-1 gtk+-3.0" "$LIVE/polkit/infynitae-polkit.c"
build infynitae-lock "wayland-client cairo pangocairo xkbcommon pam" \
    "$LIVE/lock/infynitae-lock.c" "$LIVE/lock/greetd.c" "$LIVE/lock/ext-session-lock-v1-protocol.c" -- -lm -lpthread
build infynitae-wallpaper "wayland-client cairo gdk-pixbuf-2.0" \
    "$LIVE/wallpaper/infynitae-wallpaper.c" "$LIVE/wallpaper/wlr-layer-shell-protocol.c" \
    "$LIVE/wallpaper/xdg-shell-protocol.c" "$LIVE/wallpaper/viewporter-protocol.c" -- -lm
# the edge was called the island before 2026-10-31: its old binary goes
[ -x "$BIN/infynitae-edge" ] && rm -f "$BIN/infynitae-island"
# Shared Cargo target directory for the unified live/ workspace (respects CARGO_TARGET_DIR so
# builds can live on a secondary disk rather than wearing the system NVMe).
RUST_TARGET="${CARGO_TARGET_DIR:-$LIVE/target}"

# build_rust <binary/package name> [cargo options]
build_rust() {
    _rust_name="$1"
    shift
    if command -v cargo >/dev/null 2>&1; then
        if cargo build --release --locked --quiet --manifest-path "$LIVE/Cargo.toml" \
            --target-dir "$RUST_TARGET" -p "$_rust_name" "$@" \
            && cp -f "$RUST_TARGET/release/$_rust_name" "$BIN/$_rust_name.new" \
            && save_and_install_bin "$BIN/$_rust_name.new" "$BIN/$_rust_name"; then
            echo "==> Built $_rust_name"
        else
            rm -f "$BIN/$_rust_name.new"
            echo "[build-helpers] $_rust_name: build failed (see above)" >&2
            FAILED="$FAILED $_rust_name"
        fi
    else
        echo "[build-helpers] $_rust_name: cargo is missing" >&2
        FAILED="$FAILED $_rust_name"
    fi
}

# build_rust_batch <package name>... : builds all listed workspace binaries in one Cargo invocation
# so shared crates compile once, falling back to per-package builds only if the batch fails.
build_rust_batch() {
    if ! command -v cargo >/dev/null 2>&1; then
        for _pkg in "$@"; do
            echo "[build-helpers] $_pkg: cargo is missing" >&2
            FAILED="$FAILED $_pkg"
        done
        return
    fi
    set -- "$@"
    _args=""
    for _pkg in "$@"; do
        _args="$_args -p $_pkg"
    done
    # shellcheck disable=SC2086
    if cargo build --release --locked --quiet --manifest-path "$LIVE/Cargo.toml" \
        --target-dir "$RUST_TARGET" $_args; then
        for _pkg in "$@"; do
            if cp -f "$RUST_TARGET/release/$_pkg" "$BIN/$_pkg.new" \
                && save_and_install_bin "$BIN/$_pkg.new" "$BIN/$_pkg"; then
                echo "==> Built $_pkg"
            else
                rm -f "$BIN/$_pkg.new"
                echo "[build-helpers] $_pkg: install failed" >&2
                FAILED="$FAILED $_pkg"
            fi
        done
    else
        for _pkg in "$@"; do
            build_rust "$_pkg"
        done
    fi
}

# Reclaim orphaned pre-workspace per-crate target/ directories now that live/ builds into live/target.
for _old_crate in ctl edge-apps files health keyring sandbox-socket settings shot-rs sysread tasks ui winapp; do
    [ -d "$LIVE/$_old_crate/target" ] && rm -rf "$LIVE/$_old_crate/target"
done

# the edge (docs/EDGE_APPS.md), with the cards of the extras chosen (its Cargo features), and
# infynitae-edge pointing at it (live/edge-pick)
EDGE_FEATURES=""
for f in music; do
    chosen "$f" && EDGE_FEATURES="$EDGE_FEATURES $f"
done
build_rust infynitae-edge-apps --no-default-features --features "$EDGE_FEATURES"
sh "$LIVE/edge-pick" "$BIN" || FAILED="$FAILED infynitae-edge"
if chosen recorder; then
    build infynitae-record-stream "wayland-client" \
        "$LIVE/record/infynitae-record-stream.c" "$LIVE/record/wlr-screencopy-protocol.c" -- -pthread -lrt
fi
# the process of an X11 window, from the X server (infynitae-xkill)
build infynitae-xres-pid "xcb xcb-res" "$LIVE/xres/infynitae-xres-pid.c"
# bridges X11 XEmbed tray icons (Wine/Proton, legacy X11 apps) into StatusNotifierItem
build infynitae-xembed-tray "gio-2.0 gio-unix-2.0 xcb xcb-res cairo" "$LIVE/xembed-tray/infynitae-xembed-tray.c"

RUST_PKGS="infynitae-calc infynitae-ctl infynitae-shot infynitae-files infynitae-tasks infynitae-health infynitae-keyring"
if chosen foreign-apps; then
    # the Wayland socket of a sandboxed Windows program (live/windows-run) and Windows apps runner
    RUST_PKGS="$RUST_PKGS infynitae-sandbox-socket infynitae-winapp"
fi
# shellcheck disable=SC2086
build_rust_batch $RUST_PKGS

if [ -n "$FAILED" ]; then
    echo "[build-helpers] Not built:$FAILED" >&2
    exit 1
fi
