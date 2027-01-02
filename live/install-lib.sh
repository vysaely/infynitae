# Shared by install.sh, update.sh and setup-drivers.sh (bash, sourced): installing packages
# unattended and safely, and the optional parts a user chose to leave out.

INFY_STATE="${XDG_STATE_HOME:-$HOME/.local/state}/infyae"
# the optional parts left out at install (`SKIP="keyring fonts"`); infyae-update keeps them out
INSTALL_CHOICES="$INFY_STATE/install-choices"
# the packages install.sh and infyae-update installed, one per line: only these are removed
# again with an extra; what the user had before stays
INSTALLED_PKGS="$INFY_STATE/installed-packages"
INFY_LIVE="$(cd "$(dirname "${BASH_SOURCE:-$0}")" 2>/dev/null && pwd -P)"
[ -f "$INFY_LIVE/packages.txt" ] || INFY_LIVE="${INFYAE_DIR:-$HOME/infyae}/live"

# pacman holds a lock while it runs: wait for another package manager (an update in a terminal,
# pamac) instead of failing; a lock nothing holds is left by a crashed pacman, and removing it
# is the user's decision
pacman_wait_lock() {
    local waited=0
    while [ -e /var/lib/pacman/db.lck ]; do
        if ! pgrep -x 'pacman|pamac|pamac-daemon|packagekitd|yay|paru' >/dev/null 2>&1; then
            echo "==> pacman's lock file is left over, and no package manager is running." >&2
            echo "    Remove it (sudo rm /var/lib/pacman/db.lck), then run this again." >&2
            return 1
        fi
        [ "$waited" = 0 ] && echo "==> Waiting for another package manager to finish..."
        sleep 3
        waited=$((waited + 3))
        if [ "$waited" -ge 900 ]; then
            echo "==> Another package manager has been busy for 15 minutes; try again later." >&2
            return 1
        fi
    done
}

# pacman with nobody at the keyboard. --noconfirm takes each question's default answer, and the
# default for "replace a conflicting package?" is no, which stops the install (pulseaudio for
# pipewire-pulse, rust for rustup); --ask 4 answers that one question yes.
pacman_run() {
    pacman_wait_lock || return 1
    sudo pacman "$@" --noconfirm --ask 4
}

# the packages of "$@" that are not installed, one per line
missing_pkgs() {
    local p
    for p in "$@"; do
        pacman -Qi "$p" >/dev/null 2>&1 || printf '%s\n' "$p"
    done
}

record_installed_pkgs() {
    mkdir -p "$INFY_STATE"
    { cat "$INSTALLED_PKGS" 2>/dev/null; printf '%s\n' "$@"; } | awk 'NF && !seen[$0]++' > "$INSTALLED_PKGS.tmp" \
        && mv -f "$INSTALLED_PKGS.tmp" "$INSTALLED_PKGS"
}
forget_installed_pkgs() {
    [ -f "$INSTALLED_PKGS" ] || return 0
    awk -v gone="$*" 'BEGIN { n = split(gone, g, " "); for (i = 1; i <= n; i++) drop[g[i]] = 1 } !($0 in drop)' \
        "$INSTALLED_PKGS" > "$INSTALLED_PKGS.tmp" && mv -f "$INSTALLED_PKGS.tmp" "$INSTALLED_PKGS"
}

# the optional parts: "group package…" lines of packages-optional.txt (in unless left out) and
# packages-extra.txt (out unless chosen)
optional_groups() {
    grep -v '^[[:space:]]*\(#\|$\)' "$INFY_LIVE/packages-optional.txt" | awk '{print $1}'
}
extra_groups() {
    grep -v '^[[:space:]]*\(#\|$\)' "$INFY_LIVE/packages-extra.txt" | awk '{print $1}'
}
group_pkgs() {
    cat "$INFY_LIVE/packages-optional.txt" "$INFY_LIVE/packages-extra.txt" | grep -v '^[[:space:]]*\(#\|$\)' \
        | awk -v g="$1" '$1 == g { for (i = 2; i <= NF; i++) print $i }'
}
# a touchscreen (the Steam Deck, a convertible): udev marks it ID_INPUT_TOUCHSCREEN
has_touchscreen() {
    grep -qs '^E:ID_INPUT_TOUCHSCREEN=1' /run/udev/data/c13:* 2>/dev/null
}

has_accelerometer() {
    local dev f
    for dev in /sys/bus/iio/devices/iio:device*; do
        [ -d "$dev" ] || continue
        for f in "$dev"/in_accel*_raw "$dev"/in_accel_raw; do
            [ -e "$f" ] && return 0
        done
        if [ -f "$dev/name" ]; then
            case "$(cat "$dev/name" 2>/dev/null)" in
                *accel*|*ACCEL*|*accelerometer*|*Accelerometer*) return 0 ;;
            esac
        fi
    done
    return 1
}
# a tablet-mode switch (convertibles): SW_TABLET_MODE, bit 1 of an input device's switches
has_tablet_mode_switch() {
    awk '/^B: SW=/ { split($2, a, "="); n = split(a[2], w, " ");
        if (and(strtonum("0x" w[n]), 2)) found = 1 } END { exit !found }' /proc/bus/input/devices 2>/dev/null
}
# a battery (laptop or handheld)
has_battery() {
    ls -d "${INFYAE_POWER_SUPPLY:-/sys/class/power_supply}"/BAT* >/dev/null 2>&1
}
# convertibles and handhelds (touchscreen + battery): a power-button tap suspends instead of powering off
wants_power_key_suspend() {
    has_tablet_mode_switch || has_accelerometer || { has_touchscreen && has_battery; }
}
# an Intel CPU in a laptop (a battery): thermald manages its heat
intel_laptop() {
    grep -q GenuineIntel /proc/cpuinfo 2>/dev/null && has_battery
}
# a file manager other than Thunar is in use: Thunar is not added beside it
other_file_manager() {
    local fm
    for fm in dolphin nautilus nemo pcmanfm pcmanfm-qt caja yazi lf; do
        command -v "$fm" >/dev/null 2>&1 && return 0
    done
    return 1
}
group_applies() {
    case "$1" in
        autorotate) has_accelerometer ;;
        # an on-screen keyboard, on convertibles and touchscreens (the Steam Deck)
        osk) has_tablet_mode_switch || has_accelerometer || has_touchscreen ;;
        # Intel's thermal manager, on Intel laptops only
        thermal) intel_laptop ;;
        # Thunar with its previews (tumbler) when it is there or nothing else is
        files) command -v thunar >/dev/null 2>&1 || ! other_file_manager ;;
        *) return 0 ;;
    esac
}
is_skipped() {
    case " ${SKIP:-} " in *" $1 "*) return 0 ;; esac
    return 1
}
# an extra chosen (WITH="recorder music")
is_chosen() {
    case " ${WITH:-} " in *" $1 "*) return 0 ;; esac
    return 1
}
# WITH as the --with-<group> options of install.sh and infyae-update give it: "all" is every
# extra, each once; a word that names no extra stops it
expand_extras() {
    local group out=""
    for group in ${WITH:-}; do
        if [ "$group" = all ]; then
            out="$out $(extra_groups)"
        elif extra_groups | grep -qx -- "$group"; then
            out="$out $group"
        else
            echo "==> --with-$group: there is no such extra. The extras: $(extra_groups | paste -sd ' ')" >&2
            return 1
        fi
    done
    WITH=$(printf '%s\n' $out | awk 'NF && !seen[$0]++' | paste -sd ' ')
}
# REMOVE as the --without-<group> options of infyae-update give it: "all" is every extra;
# removes those groups from WITH (and turns FOREIGN_APPS off when foreign-apps is removed).
expand_without_extras() {
    local group out="" kept=""
    for group in ${REMOVE:-}; do
        if [ "$group" = all ]; then
            out="$out $(extra_groups)"
        elif extra_groups | grep -qx -- "$group"; then
            out="$out $group"
        else
            echo "==> --without-$group: there is no such extra. The extras: $(extra_groups | paste -sd ' ')" >&2
            return 1
        fi
    done
    REMOVE=$(printf '%s\n' $out | awk 'NF && !seen[$0]++' | paste -sd ' ')
    [ -n "$REMOVE" ] || return 0
    for group in ${WITH:-}; do
        case " $REMOVE " in
            *" $group "*) ;;
            *) kept="$kept $group" ;;
        esac
    done
    WITH="${kept# }"
    case " $REMOVE " in
        *" foreign-apps "*) FOREIGN_APPS=false ;;
    esac
}

# Packages belonging to one extra group, one per line.
extra_group_pkgs() {
    case "$1" in
        foreign-apps) printf '%s\n' bubblewrap fuse2 libsm waydroid flatpak umu-launcher ;;
        *) group_pkgs "$1" ;;
    esac
}

# Packages of the extras in REMOVE that Infyae installed, not wanted by the system or any
# still-chosen extra, and not required by any installed package outside this removal set.
removable_extra_pkgs() {
    local group p theirs="" keep_pkgs="" raw_cands="" cands="" next="" reqs r blocked changed=1
    [ -n "${REMOVE:-}" ] || return 0
    keep_pkgs="$(grep -v '^[[:space:]]*#' "$INFY_LIVE/packages.txt" 2>/dev/null)"
    for group in $(optional_groups); do
        is_skipped "$group" && continue
        keep_pkgs="$keep_pkgs $(group_pkgs "$group")"
    done
    for group in $(extra_groups); do
        is_chosen "$group" || continue
        keep_pkgs="$keep_pkgs $(extra_group_pkgs "$group")"
    done
    for group in $REMOVE; do
        raw_cands="$raw_cands $(extra_group_pkgs "$group")"
    done
    # one line, so that the words match between spaces
    keep_pkgs=$(printf '%s ' $keep_pkgs)
    for p in $(printf '%s\n' $raw_cands | awk 'NF && !seen[$0]++'); do
        case " $keep_pkgs " in *" $p "*) continue ;; esac
        pacman -Qi "$p" >/dev/null 2>&1 || continue
        if grep -qxF -- "$p" "$INSTALLED_PKGS" 2>/dev/null; then
            cands="$cands $p"
        else
            theirs="$theirs $p"
        fi
    done
    [ -z "$theirs" ] || echo "==> Keeping$theirs: not installed by Infyae, as far as its record goes (sudo pacman -Rs$theirs removes them)" >&2
    cands="${cands# }"
    [ -n "$cands" ] || return 0
    # Drop any candidate required by an installed package outside the candidate set (fixed point).
    while [ "$changed" -eq 1 ] && [ -n "$cands" ]; do
        changed=0
        next=""
        for p in $cands; do
            reqs=$(LC_ALL=C pacman -Qi "$p" 2>/dev/null | awk -F ': ' '$1 ~ /^Required By/ { print $2; exit }')
            blocked=""
            for r in $reqs; do
                [ "$r" = "None" ] && continue
                case " $cands " in
                    *" $r "*) ;;
                    *) blocked="$blocked $r" ;;
                esac
            done
            if [ -n "$blocked" ]; then
                echo "==> Keeping $p (needed by:${blocked})" >&2
                changed=1
            else
                next="$next $p"
            fi
        done
        cands="${next# }"
    done
    [ -n "$cands" ] && printf '%s\n' $cands
    return 0
}

remove_extra_pkgs() {
    local -a rem=()
    mapfile -t rem < <(removable_extra_pkgs)
    if [ ${#rem[@]} -gt 0 ]; then
        echo "==> Removing extra packages: ${rem[*]}"
        if pacman_run -Rs "${rem[@]}"; then
            forget_installed_pkgs "${rem[@]}"
        else
            warn "Could not remove some extra packages: ${rem[*]}"
        fi
    fi
}

# Remove references to any desktop entry ID in "$@" from ~/.config/mimeapps.list.
prune_mimeapps_for() {
    local list="${XDG_CONFIG_HOME:-$HOME/.config}/mimeapps.list" ids="" id
    [ -f "$list" ] || return 0
    for id in "$@"; do
        ids="$ids $id"
    done
    awk -v ids="$ids" '
        BEGIN {
            n = split(ids, arr, " ")
            for (i = 1; i <= n; i++) if (arr[i] != "") drop[arr[i]] = 1
        }
        /^\[/ || !/=/ { print; next }
        {
            idx = index($0, "=")
            key = substr($0, 1, idx - 1)
            val = substr($0, idx + 1)
            m = split(val, parts, ";")
            kept = ""
            for (i = 1; i <= m; i++) {
                if (parts[i] == "" || (parts[i] in drop)) continue
                kept = (kept == "" ? parts[i] : kept ";" parts[i])
            }
            if (kept != "") {
                if (substr(val, length(val)) == ";") kept = kept ";"
                print key "=" kept
            }
        }
    ' "$list" > "$list.tmp.$$" && mv -f "$list.tmp.$$" "$list" || rm -f "$list.tmp.$$"
}

# a PID from the recorder's PID files that still belongs to it
recorder_pid() {
    case "$1" in '' | 0 | 1 | *[!0-9]*) return 1 ;; esac
    tr '\0' ' ' < "/proc/$1/cmdline" 2>/dev/null | grep -qE 'infyae-record|gpu-screen-recorder|ffmpeg'
}

# Stop running services/helpers of the extras in REMOVE before removing their files and packages.
stop_removed_extras() {
    local group rt sup rpid rec_pid cache_dir
    rt="${XDG_RUNTIME_DIR:-/tmp/infyae-runtime-$(id -u)}"
    cache_dir="${XDG_CACHE_HOME:-$HOME/.cache}"
    for group in ${REMOVE:-}; do
        case "$group" in
            recorder)
                # a PID file can outlive its program: a PID is used only while it is a recorder's
                sup=$(cat "$rt/infyae-recorder-supervisor.pid" 2>/dev/null || true)
                recorder_pid "$sup" && { kill -TERM "$sup" 2>/dev/null || true; }
                rpid=$(cat "$rt/infyae-replay.pid" 2>/dev/null || true)
                recorder_pid "$rpid" && { kill -TERM -"$rpid" "$rpid" 2>/dev/null || true; }
                # a running recording gets the time to finish its file
                rec_pid=$(cat "$rt/infyae-recording.pid" 2>/dev/null || true)
                if recorder_pid "$rec_pid"; then
                    kill -INT -"$rec_pid" 2>/dev/null || true
                    for _ in $(seq 50); do
                        kill -0 -"$rec_pid" 2>/dev/null || break
                        sleep 0.1
                    done
                fi
                pkill -u "$(id -u)" -f 'infyae-recorder supervisor' 2>/dev/null || true
                pkill -u "$(id -u)" -f '^([^ ]*/)?infyae-record-stream( |$)' 2>/dev/null || true
                pkill -u "$(id -u)" -f "^ffmpeg .*${rt}/infyae-replay/chunk" 2>/dev/null || true
                pkill -u "$(id -u)" -f "^ffmpeg .*/dev/shm/infyae-replay/chunk" 2>/dev/null || true
                pkill -u "$(id -u)" -f "^ffmpeg .*${cache_dir}/infyae-replay/chunk" 2>/dev/null || true
                sleep 0.5
                pkill -KILL -u "$(id -u)" -f 'infyae-recorder supervisor' 2>/dev/null || true
                pkill -KILL -u "$(id -u)" -f '^([^ ]*/)?infyae-record-stream( |$)' 2>/dev/null || true
                rm -f "$rt/infyae-recorder-supervisor.pid" "$rt/infyae-replay.pid" \
                    "$rt/infyae-recording.pid" "$rt/infyae-replay-engine" "$rt/infyae-gsr-failed"
                ;;
            foreign-apps)
                pkill -u "$(id -u)" -f 'infyae-winapp watch' 2>/dev/null || true
                if command -v waydroid >/dev/null 2>&1; then
                    waydroid session stop >/dev/null 2>&1 || true
                fi
                ;;
            gamemode)
                systemctl --user stop gamemoded.service 2>/dev/null || true
                pkill -u "$(id -u)" -x gamemoded 2>/dev/null || true
                ;;
        esac
    done
}

# Remove installed scripts, binaries, desktop handlers and stale MIME defaults for extras in REMOVE.
remove_extra_files() {
    local group bin="${1:-$HOME/.local/bin}" apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
    local touched_apps=false
    for group in ${REMOVE:-}; do
        case "$group" in
            recorder)
                rm -f "$bin/infyae-recorder" "$bin/infyae-record-stream" "$bin/infyae-record-stream.previous"
                ;;
            foreign-apps)
                rm -f "$bin/infyae-windows-run" "$bin/infyae-android-run" \
                    "$bin/infyae-sandbox-socket" "$bin/infyae-sandbox-socket.previous" \
                    "$bin/infyae-winapp" "$bin/infyae-winapp.previous" \
                    "$apps/infyae-windows-run.desktop" "$apps/infyae-android-run.desktop" \
                    "$apps/infyae-winapp.desktop" "$INFY_STATE/winapp-default"
                prune_mimeapps_for infyae-windows-run.desktop infyae-android-run.desktop infyae-winapp.desktop
                touched_apps=true
                ;;
            files)
                prune_mimeapps_for thunar.desktop xarchiver.desktop
                ;;
            keyring)
                rm -f "$bin/infyae-keyring" "$bin/infyae-keyring.previous"
                ;;
            viewers)
                prune_mimeapps_for io.github.celluloid_player.Celluloid.desktop org.xfce.ristretto.desktop org.xfce.mousepad.desktop
                ;;
        esac
    done
    if [ "$touched_apps" = true ] && [ -d "$apps" ] && command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q "$apps" 2>/dev/null || true
    fi
}
load_install_choices() {
    # an install from before these were saved: nothing added that it may have left out
    SKIP="" BLUETOOTH=false POWER_PROFILES=false TERMINAL_PKG=false FOREIGN_APPS=false DISK_GUARD=true SNAP_PAC=false
    unset WITH
    # shellcheck disable=SC1090
    [ -f "$INSTALL_CHOICES" ] && . "$INSTALL_CHOICES"
    # an install from before the extras were out by default had each one it did not leave out
    # (the extras keep their old --no-<group> names): it keeps them
    if [ -z "${WITH+set}" ]; then
        local group
        WITH=""
        for group in $(extra_groups); do
            is_skipped "$group" || WITH="$WITH $group"
        done
        WITH="${WITH# }"
    else
        # Silently drop retired extras (e.g. removed edge cards) from older install-choices files.
        local group kept=""
        for group in ${WITH:-}; do
            extra_groups | grep -qx -- "$group" && kept="$kept $group"
        done
        WITH="${kept# }"
    fi
    return 0
}
save_install_choices() {
    mkdir -p "$INFY_STATE"
    printf 'SKIP="%s"\nWITH="%s"\nBLUETOOTH=%s\nPOWER_PROFILES=%s\nTERMINAL_PKG=%s\nFOREIGN_APPS=%s\nDISK_GUARD=%s\nSNAP_PAC=%s\n' "${SKIP:-}" \
        "${WITH:-}" "${BLUETOOTH:-false}" "${POWER_PROFILES:-false}" "${TERMINAL_PKG:-false}" \
        "${FOREIGN_APPS:-false}" "${DISK_GUARD:-true}" "${SNAP_PAC:-false}" > "$INSTALL_CHOICES"
}

# The hardware parts: chosen, and the hardware is there. Asked again at each update, so an
# adapter added later gets its packages.
want_bluetooth() {
    [ "${BLUETOOTH:-false}" = true ] && [ -n "$(ls /sys/class/bluetooth 2>/dev/null)" ]
}
# tlp, when installed, manages power instead
want_power_profiles() {
    [ "${POWER_PROFILES:-false}" = true ] && ls -d /sys/class/power_supply/BAT* >/dev/null 2>&1 \
        && ! pacman -Qi tlp >/dev/null 2>&1
}
# Windows and Android programs and Flatpak apps (docs/SECURITY.md); umu-launcher is in [multilib]
want_foreign_apps() {
    [ "${FOREIGN_APPS:-false}" = true ]
}
# `sudo waydroid init` has run: it makes this folder (Waydroid's tools/actions/initializer.py)
waydroid_ready() {
    [ -d /var/lib/waydroid/rootfs ]
}
# a terminal for Super+Q, when there is none
want_terminal() {
    [ "${TERMINAL_PKG:-false}" = true ] && ! command -v kitty >/dev/null 2>&1 \
        && ! command -v alacritty >/dev/null 2>&1 && ! command -v foot >/dev/null 2>&1
}

# The packages Infyae wants that are not installed, one per line: the required ones, the
# optional parts not left out that fit this machine, the hardware parts. NetworkManager is not
# among them: a machine on iwd or systemd-networkd keeps its own networking.
wanted_pkgs() {
    local group
    missing_pkgs $(cat "$INFY_LIVE/packages.txt")
    for group in $(optional_groups); do
        is_skipped "$group" && continue
        group_applies "$group" || continue
        missing_pkgs $(group_pkgs "$group")
    done
    for group in $(extra_groups); do
        is_chosen "$group" || continue
        group_applies "$group" || continue
        missing_pkgs $(group_pkgs "$group")
    done
    want_terminal && echo foot
    want_bluetooth && missing_pkgs bluez bluez-utils
    want_power_profiles && missing_pkgs power-profiles-daemon
    if want_foreign_apps; then
        missing_pkgs bubblewrap fuse2 libsm waydroid flatpak
        if grep -q '^\[multilib\]' /etc/pacman.conf 2>/dev/null; then
            missing_pkgs umu-launcher
        else
            warn "umu-launcher is in [multilib], which is off: Windows programs need it (infyae-drivers --gaming turns it on)"
        fi
    fi
    if [ "${DISK_GUARD:-true}" = true ] && [ "$(findmnt -no FSTYPE / 2>/dev/null)" = btrfs ]; then
        missing_pkgs btrfs-progs
    fi
    if [ "${SNAP_PAC:-false}" = true ] && [ "$(findmnt -no FSTYPE / 2>/dev/null)" = btrfs ]; then
        missing_pkgs snap-pac
    fi
    # the compiler through rustup: the source pins its version (rust-toolchain.toml), which
    # Arch's own rust package ignores; rustup replaces it
    missing_pkgs rustup
}

# The hardware parts' services run.
enable_hw_services() {
    if want_bluetooth && ! systemctl is-enabled --quiet bluetooth.service 2>/dev/null; then
        sudo systemctl enable --now bluetooth.service || warn "Could not enable bluetooth.service"
    fi
    if want_power_profiles && ! systemctl is-enabled --quiet power-profiles-daemon.service 2>/dev/null; then
        sudo systemctl enable --now power-profiles-daemon.service || warn "Could not enable power-profiles-daemon.service"
    fi
}

# Build jobs: linking needs ~1.5 GB per job, so fewer on a machine with little memory.
build_jobs() {
    local mem_gb jobs
    mem_gb=$(awk '/MemTotal/ { print int($2 / 1048576) }' /proc/meminfo)
    jobs=$(nproc)
    [ $((mem_gb * 2 / 3)) -lt "$jobs" ] && jobs=$((mem_gb * 2 / 3))
    [ "$jobs" -ge 1 ] || jobs=1
    echo "$jobs"
}

# One password, at the start: what needs root later runs unattended. sudo's permission is kept
# fresh in the background while the calling script runs (a build takes minutes), and no longer.
sudo_once() {
    if ! command -v sudo >/dev/null 2>&1; then
        echo "==> sudo is not installed: install it and allow your user (the wheel group), then run this again." >&2
        return 1
    fi
    if ! sudo -v; then
        echo "==> Your user cannot use sudo: add it to the wheel group and allow wheel in sudoers (visudo)." >&2
        return 1
    fi
    local parent=$$
    ( while kill -0 "$parent" 2>/dev/null; do sudo -n true; sleep 50; done ) >/dev/null 2>&1 &
    SUDO_KEEPER=$!
}

# The root steps are done: the keeper stops and sudo's permission ends now, not minutes later,
# so nothing that runs afterwards (a build) can use it.
end_sudo() {
    [ -n "${SUDO_KEEPER:-}" ] && kill "$SUDO_KEEPER" 2>/dev/null
    SUDO_KEEPER=""
    sudo -k 2>/dev/null || true
}

# Whether commit $2 carries a good signature by key $1: a GnuPG fingerprint (or its end), or for
# an SSH signature the key as git prints it (SHA256:...; needs gpg.ssh.allowedSignersFile).
signed_by() {
    local want out
    want=$(printf '%s' "$1" | tr -d ' ' | tr '[:lower:]' '[:upper:]')
    out=$(git verify-commit --raw "$2" 2>&1) || return 1
    if printf '%s\n' "$out" | awk -v w="$want" '
        $2 == "VALIDSIG" {
            n = length(w)
            if (n >= 16 && (substr($3, length($3) - n + 1) == w || substr($NF, length($NF) - n + 1) == w)) ok = 1
        }
        END { exit !ok }'; then
        return 0
    fi
    case "$1" in
        SHA256:*) printf '%s\n' "$out" | grep -q 'Good "git" signature' && printf '%s\n' "$out" | grep -qF "$1" ;;
        *) return 1 ;;
    esac
}

# ---- the install steps install.sh and update.sh share -------------------------------------------
# One list each, so an installed copy never differs from a fresh one. A step that cannot be done
# is said and skipped: the rest of Infyae still installs.
warn() { echo "==> $*" >&2; }

# Compiled binaries installed into ~/.local/bin (each keeps one .previous generation).
infyae_binary_names() {
    printf '%s\n' \
        infyae xwayland-satellite \
        infyae-portal infyae-bus-watch infyae-polkit infyae-lock \
        infyae-wallpaper infyae-record-stream infyae-xres-pid infyae-xembed-tray \
        infyae-calc infyae-ctl infyae-edge-apps infyae-shot infyae-files infyae-tasks \
        infyae-sandbox-socket infyae-health infyae-winapp infyae-keyring
}

# Remove compiled binaries that were retired from the repo (plus their .previous backups).
prune_retired_binaries() {
    local bin="${1:-$HOME/.local/bin}" b
    if [ -x "$bin/infyae-edge-apps" ]; then
        for b in infyae-island infyae-edge-c infyae-edge-rs; do
            rm -f "$bin/$b" "$bin/$b.previous"
        done
    fi
}

# Scripts from the source into ~/.local/bin ($1 source, $2 bin dir); a third word names the extra
# a script belongs to, installed only when chosen.
install_scripts() {
    local src="$1" bin="${2:-$HOME/.local/bin}" from to group
    mkdir -p "$bin"
    put() {
        install -m 755 "$1" "$2.new" && mv -f "$2.new" "$2" || warn "Could not install $2"
    }
    while read -r from to group; do
        [ -n "$from" ] || continue
        [ -z "$group" ] || is_chosen "$group" || continue
        put "$src/$from" "$bin/$to"
    done <<'LIST'
live/dev.sh infyae-dev
live/settings.sh infyae-settings
live/setup-drivers.sh infyae-drivers
update.sh infyae-update
live/infyae-reload infyae-reload
live/infyae-restore infyae-restore
live/record/infyae-recorder infyae-recorder recorder
live/infyae-session infyae-session
live/xdg-open xdg-open
live/xdg-terminal-exec xdg-terminal-exec
live/infyae-open-with infyae-open-with
live/battery-limit infyae-battery-limit
live/infyae-xkill infyae-xkill
live/infyae-sleep-lock infyae-sleep-lock
live/infyae-automount infyae-automount
live/infyae-format-drive infyae-format-drive
live/infyae-disk-guard infyae-disk-guard
live/infyae-update-check infyae-update-check
live/windows-run infyae-windows-run foreign-apps
live/android-run infyae-android-run foreign-apps
live/greeter/infyae-login-screen infyae-login-screen
live/greeter/infyae-greeter infyae-greeter
live/greeter/infyae-greeter-screen infyae-greeter-screen
LIST
}

# Copy live/ scripts to ~/infyae/live when updating from another checkout.
sync_live_dir() {
    # the scripts run from the checkout itself (recorded once, ~/.config/infyae/checkout):
    # nothing is copied into ~/infyae any more
    record_checkout "$1"
}

# Swap each installed binary with its .previous generation in place.
rollback_binaries() {
    local bin="${1:-$HOME/.local/bin}" b swapped=0 compositor_swapped=false satellite_swapped=false
    while IFS= read -r b; do
        if [ -e "$bin/$b" ] && [ -e "$bin/$b.previous" ] && ! cmp -s "$bin/$b" "$bin/$b.previous"; then
            cp -pf "$bin/$b" "$bin/$b.prev.tmp" \
                && mv -f "$bin/$b.previous" "$bin/$b.next.tmp" \
                && mv -f "$bin/$b.prev.tmp" "$bin/$b.previous" \
                && mv -f "$bin/$b.next.tmp" "$bin/$b" \
                || {
                    rm -f "$bin/$b.prev.tmp" "$bin/$b.next.tmp"
                    warn "Could not swap $bin/$b with $bin/$b.previous"
                    return 1
                }
            swapped=$((swapped + 1))
            [ "$b" = "infyae" ] && compositor_swapped=true
            [ "$b" = "xwayland-satellite" ] && satellite_swapped=true
        fi
    done <<EOF
$(infyae_binary_names)
EOF
    if [ "$satellite_swapped" = true ]; then
        rm -f "$bin/.xwayland-satellite.stamp"
    fi
    ROLLBACK_SWAPPED="$swapped"
    ROLLBACK_COMPOSITOR_SWAPPED="$compositor_swapped"
    return 0
}

# The binaries and scripts into ~/.local/bin, from the source at $1. Replaced by rename: a
# running compositor or script keeps its old file until it restarts, and each changed binary
# preserves one previous generation at ~/.local/bin/<name>.previous.
install_programs() {
    local src="$1" bin="$HOME/.local/bin" target_dir b sum
    local -A pre_sum=() post_sum=()
    BINARIES_CHANGED=false
    mkdir -p "$bin"
    while IFS= read -r b; do
        [ -e "$bin/$b" ] && pre_sum[$b]=$(cksum < "$bin/$b")
    done <<EOF
$(infyae_binary_names)
EOF
    put_bin() {
        if [ -e "$2" ]; then
            cp -pf "$2" "$2.previous.tmp" && mv -f "$2.previous.tmp" "$2.previous" \
                || { rm -f "$2.previous.tmp"; warn "Could not back up $2.previous"; }
        fi
        install -m 755 "$1" "$2.new" && mv -f "$2.new" "$2" || warn "Could not install $2"
    }
    case "${CARGO_TARGET_DIR:-target}" in
        /*) target_dir="$CARGO_TARGET_DIR" ;;
        *)  target_dir="$src/${CARGO_TARGET_DIR:-target}" ;;
    esac
    # the compositor only when its content changed: a running one then still runs the installed
    # file, and COMPOSITOR_CHANGED tells infyae-update whether a new start brings anything
    if cmp -s "$target_dir/release/infyae" "$bin/infyae"; then
        COMPOSITOR_CHANGED=false
    else
        COMPOSITOR_CHANGED=true
        put_bin "$target_dir/release/infyae" "$bin/infyae"
    fi
    install_scripts "$src" "$bin"
    # xwayland-satellite with our patch; a failed build keeps the copy already installed
    sh "$src/live/build-satellite.sh" "$src" "$bin"
    # the C helpers (portal, bus watcher, polkit agent, lock screen, wallpaper, recorder stream, X11 window process)
    sh "$src/live/build-helpers.sh" "$src" "$bin" "${WITH:-}" \
        || warn "Some helpers were not built (see above); Infyae runs without them"
    prune_retired_binaries "$bin"
    while IFS= read -r b; do
        if [ -e "$bin/$b" ]; then
            sum=$(cksum < "$bin/$b")
            post_sum[$b]="$sum"
            if [ -n "${pre_sum[$b]:-}" ] && [ "$sum" != "${pre_sum[$b]}" ]; then
                BINARIES_CHANGED=true
            fi
        fi
    done <<EOF
$(infyae_binary_names)
EOF
    # Keep all pre-existing .previous files at the exact state before this update when any binary
    # or script commit moved; leave existing .previous untouched on a no-op update.
    if [ "$BINARIES_CHANGED" = true ] || [ "${UPDATE_SCRIPTS_CHANGED:-false}" = true ]; then
        while IFS= read -r b; do
            if [ -n "${pre_sum[$b]:-}" ] && [ -e "$bin/$b" ] \
                && [ "${post_sum[$b]:-}" = "${pre_sum[$b]}" ]; then
                cp -pf "$bin/$b" "$bin/$b.previous.tmp" \
                    && mv -f "$bin/$b.previous.tmp" "$bin/$b.previous" \
                    || { rm -f "$bin/$b.previous.tmp"; warn "Could not sync $bin/$b.previous"; }
            fi
        done <<EOF
$(infyae_binary_names)
EOF
    fi
    install_tasks_entry "$src"
    install_files_entry "$src"
    install_calc_entry "$src"
}

# The task manager and settings entries, so the launcher lists both; none where not built.
install_tasks_entry() {
    local apps="$HOME/.local/share/applications" icons="$HOME/.local/share/icons/hicolor/scalable/apps" id
    [ -x "$HOME/.local/bin/infyae-tasks" ] || return 0
    mkdir -p "$apps" "$icons"
    [ -f "$1/live/tasks/infyae-tasks.svg" ] && install -m 644 "$1/live/tasks/infyae-tasks.svg" "$icons/infyae-tasks.svg" || true
    for id in infyae-tasks.desktop infyae-settings.desktop; do
        [ -f "$1/live/tasks/$id" ] || continue
        sed "s|^Exec=infyae-tasks|Exec=$HOME/.local/bin/infyae-tasks|" "$1/live/tasks/$id" > "$apps/$id.tmp" \
            && chmod 644 "$apps/$id.tmp" && mv -f "$apps/$id.tmp" "$apps/$id" \
            || { rm -f "$apps/$id.tmp"; warn "Could not install $apps/$id"; }
    done
}

# The file manager's entry, so the launcher and portals find it even when systemd's PATH omits ~/.local/bin.
install_files_entry() {
    local apps="$HOME/.local/share/applications" icons="$HOME/.local/share/icons/hicolor/scalable/apps" id=infyae-files.desktop
    [ -x "$HOME/.local/bin/infyae-files" ] || return 0
    mkdir -p "$apps" "$icons"
    [ -f "$1/live/applications/infyae-files.svg" ] && install -m 644 "$1/live/applications/infyae-files.svg" "$icons/infyae-files.svg" || true
    sed "s|^Exec=infyae-files|Exec=$HOME/.local/bin/infyae-files|" "$1/live/applications/$id" > "$apps/$id.tmp" \
        && chmod 644 "$apps/$id.tmp" && mv -f "$apps/$id.tmp" "$apps/$id" \
        || { rm -f "$apps/$id.tmp"; warn "Could not install $apps/$id"; }
}

# The scratchpad calculator's entry, so the launcher lists it; none where its program was not built.
install_calc_entry() {
    local apps="$HOME/.local/share/applications" icons="$HOME/.local/share/icons/hicolor/scalable/apps" id=infyae-calc.desktop
    [ -x "$HOME/.local/bin/infyae-calc" ] || return 0
    mkdir -p "$apps" "$icons"
    [ -f "$1/live/applications/infyae-calc.svg" ] && install -m 644 "$1/live/applications/infyae-calc.svg" "$icons/infyae-calc.svg" || true
    sed "s|^Exec=infyae-calc|Exec=$HOME/.local/bin/infyae-calc|" "$1/live/applications/$id" > "$apps/$id.tmp" \
        && chmod 644 "$apps/$id.tmp" && mv -f "$apps/$id.tmp" "$apps/$id" \
        || { rm -f "$apps/$id.tmp"; warn "Could not install $apps/$id"; }
}

# The checkout at $1 is the one Infyae runs from: the session scripts, the programs in
# ~/.local/bin, the compositor, the edge and the portal read this record (an install from before
# it has none, and they take ~/infyae). Replaced by rename: a script reading it meanwhile gets
# the old or the new path, never half of one.
record_checkout() {
    mkdir -p "$HOME/.config/infyae"
    printf '%s\n' "$1" > "$HOME/.config/infyae/checkout.new" \
        && mv -f "$HOME/.config/infyae/checkout.new" "$HOME/.config/infyae/checkout"
}

# A file as root, only when it changed ($1 source, $2 destination, $3 mode).
install_root_file() {
    cmp -s "$1" "$2" && return 0
    sudo install -D -m "$3" "$1" "$2" || warn "Could not install $2"
}

# System speed settings: real-time scheduling rights, ntsync, memory compaction.
install_speed_settings() {
    local src="$1"
    # real-time priority needs the realtime group (realtime-privileges)
    if getent group realtime >/dev/null && ! id -nG "$USER" | grep -qw realtime; then
        if sudo usermod -aG realtime "$USER"; then
            echo "==> Added $USER to the realtime group (applies from the next login)"
        else
            warn "Could not add you to the realtime group"
        fi
    fi
    # ntsync: kernel NT synchronization primitive for Wine and Proton games
    if modinfo ntsync >/dev/null 2>&1; then
        install_root_file "$src/live/ntsync.conf" /etc/modules-load.d/ntsync.conf 644
        sudo modprobe ntsync || true
    fi
    # background memory compaction causes latency spikes and stutter under memory pressure
    install_root_file "$src/live/99-infyae-memory.conf" /etc/sysctl.d/99-infyae-memory.conf 644
    sudo sysctl -p /etc/sysctl.d/99-infyae-memory.conf || true
}

# Btrfs root protection: dynamic/periodic chunk reclaim, weekly light data balance (never
# -musage), monthly scrub, 4 GiB emergency reserve (>= 20 GiB unallocated), and the root helper
# + polkit rule. No-op on non-btrfs roots.
install_btrfs_guard() {
    local src="$1" dry="${2:-false}" fstype reload_sys=false reclaim_needed=false f
    local btrfs_sys dev_out fs_unalloc dev_lines dev_count devid slack unalloc
    fstype=$(findmnt -no FSTYPE / 2>/dev/null || true)
    [ "$fstype" = btrfs ] || return 0

    btrfs_sys="${INFYAE_DISK_GUARD_BTRFS:-/sys/fs/btrfs}"
    for f in "$btrfs_sys"/*/allocation/data/dynamic_reclaim "$btrfs_sys"/*/allocation/data/periodic_reclaim; do
        [ -r "$f" ] || continue
        if [ "$(cat "$f" 2>/dev/null)" != 1 ]; then
            reclaim_needed=true
            break
        fi
    done

    if [ "$dry" = true ]; then
        cmp -s "$src/live/disk-guard/btrfs-reclaim.conf" /etc/tmpfiles.d/btrfs-reclaim.conf 2>/dev/null \
            || echo "==> [Dry-run] would install /etc/tmpfiles.d/btrfs-reclaim.conf"
        [ "$reclaim_needed" = true ] && echo "==> [Dry-run] would apply /etc/tmpfiles.d/btrfs-reclaim.conf"
        cmp -s "$src/live/disk-guard/btrfs-balance-light.service" /etc/systemd/system/btrfs-balance-light.service 2>/dev/null \
            || echo "==> [Dry-run] would install /etc/systemd/system/btrfs-balance-light.service"
        cmp -s "$src/live/disk-guard/btrfs-balance-light.timer" /etc/systemd/system/btrfs-balance-light.timer 2>/dev/null \
            || echo "==> [Dry-run] would install /etc/systemd/system/btrfs-balance-light.timer"
        systemctl is-enabled --quiet btrfs-balance-light.timer 2>/dev/null \
            || echo "==> [Dry-run] would enable btrfs-balance-light.timer"
        if systemctl cat btrfs-scrub@.timer >/dev/null 2>&1 \
            && ! systemctl is-enabled --quiet btrfs-scrub@-.timer 2>/dev/null; then
            echo "==> [Dry-run] would enable btrfs-scrub@-.timer"
        fi
        cmp -s "$src/live/infyae-disk-fix" /usr/local/lib/infyae-disk-fix 2>/dev/null \
            || echo "==> [Dry-run] would install /usr/local/lib/infyae-disk-fix"
        cmp -s "$src/live/50-infyae-disk-fix.rules" /etc/polkit-1/rules.d/50-infyae-disk-fix.rules 2>/dev/null \
            || echo "==> [Dry-run] would install /etc/polkit-1/rules.d/50-infyae-disk-fix.rules"
    else
        if ! cmp -s "$src/live/disk-guard/btrfs-reclaim.conf" /etc/tmpfiles.d/btrfs-reclaim.conf 2>/dev/null; then
            install_root_file "$src/live/disk-guard/btrfs-reclaim.conf" /etc/tmpfiles.d/btrfs-reclaim.conf 644
            reclaim_needed=true
        fi
        if [ "$reclaim_needed" = true ]; then
            sudo systemd-tmpfiles --create /etc/tmpfiles.d/btrfs-reclaim.conf 2>/dev/null || true
        fi
        if ! cmp -s "$src/live/disk-guard/btrfs-balance-light.service" /etc/systemd/system/btrfs-balance-light.service 2>/dev/null; then
            install_root_file "$src/live/disk-guard/btrfs-balance-light.service" \
                /etc/systemd/system/btrfs-balance-light.service 644
            reload_sys=true
        fi
        if ! cmp -s "$src/live/disk-guard/btrfs-balance-light.timer" /etc/systemd/system/btrfs-balance-light.timer 2>/dev/null; then
            install_root_file "$src/live/disk-guard/btrfs-balance-light.timer" \
                /etc/systemd/system/btrfs-balance-light.timer 644
            reload_sys=true
        fi
        [ "$reload_sys" = true ] && { sudo systemctl daemon-reload 2>/dev/null || true; }
        if ! systemctl is-enabled --quiet btrfs-balance-light.timer 2>/dev/null; then
            sudo systemctl enable --now btrfs-balance-light.timer \
                || warn "Could not enable btrfs-balance-light.timer"
        fi
        if systemctl cat btrfs-scrub@.timer >/dev/null 2>&1 \
            && ! systemctl is-enabled --quiet btrfs-scrub@-.timer 2>/dev/null; then
            sudo systemctl enable --now btrfs-scrub@-.timer \
                || warn "Could not enable btrfs-scrub@-.timer"
        fi
        install_root_file "$src/live/infyae-disk-fix" /usr/local/lib/infyae-disk-fix 755
        install_root_file "$src/live/50-infyae-disk-fix.rules" \
            /etc/polkit-1/rules.d/50-infyae-disk-fix.rules 644
    fi

    command -v btrfs >/dev/null 2>&1 || return 0
    if [ "$dry" = true ]; then
        dev_out=$(btrfs device usage -b / 2>/dev/null || true)
    else
        dev_out=$(sudo btrfs device usage -b / 2>/dev/null || true)
    fi
    dev_lines=$(printf '%s\n' "$dev_out" | awk '
        /, ID: [0-9]+$/ { if (id != "") print id, slack + 0, unalloc; id = $NF; slack = 0; unalloc = "NA"; next }
        /^[[:space:]]*Device slack:/ { slack = $NF; next }
        /^[[:space:]]*Unallocated:/ { unalloc = ($NF == "N/A" ? "NA" : $NF); next }
        END { if (id != "") print id, slack + 0, unalloc }')
    [ -n "$dev_lines" ] || return 0
    dev_count=$(printf '%s\n' "$dev_lines" | grep -c .)
    fs_unalloc=""
    while read -r devid slack unalloc; do
        [ -n "$devid" ] || continue
        if [ "$unalloc" = "NA" ] && [ "$dev_count" -eq 1 ]; then
            if [ -z "$fs_unalloc" ]; then
                if [ "$dry" = true ]; then
                    fs_unalloc=$(btrfs filesystem usage -b / 2>/dev/null \
                        | awk '/^[[:space:]]*Device unallocated:/ { print $NF; exit }')
                else
                    fs_unalloc=$(sudo btrfs filesystem usage -b / 2>/dev/null \
                        | awk '/^[[:space:]]*Device unallocated:/ { print $NF; exit }')
                fi
            fi
            unalloc="${fs_unalloc:-0}"
        fi
        case "$unalloc" in '' | *[!0-9]*) unalloc=0 ;; esac
        if [ "$slack" -ge 4290772992 ] 2>/dev/null; then
            echo "==> Root btrfs 4 GiB reserve is already set (devid $devid)"
        elif [ "$unalloc" -ge 21474836480 ] 2>/dev/null; then
            if [ "$dry" = true ]; then
                echo "==> [Dry-run] would reserve 4 GiB below root btrfs (devid $devid)"
            elif sudo btrfs filesystem resize "${devid}:-4G" /; then
                echo "==> Reserved 4 GiB below root btrfs (devid $devid)"
            else
                warn "Could not reserve 4 GiB on root btrfs (devid $devid)"
            fi
        else
            echo "==> Root btrfs has less than 20 GiB unallocated ($((unalloc / 1073741824)) GiB): skipping 4 GiB reserve"
        fi
    done <<EOF
$dev_lines
EOF
}

# Disk guard: the 60 s user timer everywhere (it also reports apps a running systemd-oomd closed),
# plus btrfs root setup on btrfs roots. No oomd rules are installed: a swap-kill rule on -.slice
# closed a whole desktop session (compositor and all apps) on the owner PC on 2026-11-21. Pass --dry-run as $2 to preview without changing files.
install_disk_guard() {
    local src="$1" dry=false reload_user=false udir
    [ "${2:-}" = "--dry-run" ] && dry=true
    [ "${DISK_GUARD:-true}" = true ] || return 0

    udir="$HOME/.config/systemd/user"
    if [ "$dry" = true ]; then
        cmp -s "$src/live/disk-guard/infyae-disk-guard.service" "$udir/infyae-disk-guard.service" 2>/dev/null \
            || echo "==> [Dry-run] would install $udir/infyae-disk-guard.service"
        cmp -s "$src/live/disk-guard/infyae-disk-guard.timer" "$udir/infyae-disk-guard.timer" 2>/dev/null \
            || echo "==> [Dry-run] would install $udir/infyae-disk-guard.timer"
        systemctl --user is-enabled --quiet infyae-disk-guard.timer 2>/dev/null \
            || echo "==> [Dry-run] would enable user infyae-disk-guard.timer"
    else
        mkdir -p "$udir"
        if ! cmp -s "$src/live/disk-guard/infyae-disk-guard.service" "$udir/infyae-disk-guard.service" 2>/dev/null; then
            install -m 644 "$src/live/disk-guard/infyae-disk-guard.service" "$udir/infyae-disk-guard.service"
            reload_user=true
        fi
        if ! cmp -s "$src/live/disk-guard/infyae-disk-guard.timer" "$udir/infyae-disk-guard.timer" 2>/dev/null; then
            install -m 644 "$src/live/disk-guard/infyae-disk-guard.timer" "$udir/infyae-disk-guard.timer"
            reload_user=true
        fi
        [ "$reload_user" = true ] && { systemctl --user daemon-reload 2>/dev/null || true; }
        if ! systemctl --user is-enabled --quiet infyae-disk-guard.timer 2>/dev/null \
            || ! systemctl --user is-active --quiet infyae-disk-guard.timer 2>/dev/null; then
            systemctl --user enable --now infyae-disk-guard.timer 2>/dev/null || true
        fi
    fi

    install_btrfs_guard "$src" "$dry"
}

install_update_check() {
    local src="$1" dry="${2:-}" svc tmr unit_dir reload_user unit_src base
    svc="$src/live/update-check/infyae-update-check.service"
    tmr="$src/live/update-check/infyae-update-check.timer"
    unit_dir="$HOME/.config/systemd/user"
    [ -f "$svc" ] && [ -f "$tmr" ] || return 0
    if [ "$dry" = "--dry-run" ]; then
        return 0
    fi
    mkdir -p "$unit_dir"
    reload_user=false
    for unit_src in "$svc" "$tmr"; do
        base=$(basename "$unit_src")
        if [ ! -f "$unit_dir/$base" ] || ! cmp -s "$unit_src" "$unit_dir/$base"; then
            cp "$unit_src" "$unit_dir/$base"
            reload_user=true
        fi
    done
    [ "$reload_user" = true ] && { systemctl --user daemon-reload 2>/dev/null || true; }
    if ! systemctl --user is-enabled --quiet infyae-update-check.timer 2>/dev/null \
        || ! systemctl --user is-active --quiet infyae-update-check.timer 2>/dev/null; then
        systemctl --user enable --now infyae-update-check.timer 2>/dev/null || true
    fi
}

install_health_timer() {
    local src="$1" dry="${2:-}" svc tmr unit_dir reload_user unit_src base
    svc="$src/live/health/infyae-health.service"
    tmr="$src/live/health/infyae-health.timer"
    unit_dir="$HOME/.config/systemd/user"
    [ -f "$svc" ] && [ -f "$tmr" ] || return 0
    if [ "$dry" = "--dry-run" ]; then
        return 0
    fi
    mkdir -p "$unit_dir"
    reload_user=false
    for unit_src in "$svc" "$tmr"; do
        base=$(basename "$unit_src")
        if [ ! -f "$unit_dir/$base" ] || ! cmp -s "$unit_src" "$unit_dir/$base"; then
            cp "$unit_src" "$unit_dir/$base"
            reload_user=true
        fi
    done
    [ "$reload_user" = true ] && { systemctl --user daemon-reload 2>/dev/null || true; }
    if ! systemctl --user is-enabled --quiet infyae-health.timer 2>/dev/null \
        || ! systemctl --user is-active --quiet infyae-health.timer 2>/dev/null; then
        systemctl --user enable --now infyae-health.timer 2>/dev/null || true
    fi
}

# The login screen (infyae-login-screen on) runs its own copies of the compositor and the lock
# screen: after an update they get the new ones, so the login screen never runs an older compositor
# than the desktop. Nothing when the login screen is off.
refresh_login_screen() {
    grep -q infyae-greeter /etc/greetd/config.toml 2>/dev/null || return 0
    [ -d /var/lib/infyae-greeter/.local/bin ] || return 0
    for f in infyae infyae-lock infyae-greeter infyae-greeter-screen; do
        [ -x "$HOME/.local/bin/$f" ] || continue
        cmp -s "$HOME/.local/bin/$f" "/var/lib/infyae-greeter/.local/bin/$f" && continue
        sudo install -o root -g root -m 755 "$HOME/.local/bin/$f" "/var/lib/infyae-greeter/.local/bin/$f" \
            || warn "Could not update the login screen's $f"
    done
}

# What outside the home folder Infyae needs, for this machine.
install_system_files() {
    local src="$1" tmp
    # the lock screen's password check (PAM)
    install_root_file "$src/live/lock/infyae.pam" /etc/pam.d/infyae 644
    # PAM cannot expand $HOME, so mirror the user's infyae-keyring to /usr/local/bin when built
    if [ -x "$HOME/.local/bin/infyae-keyring" ]; then
        install_root_file "$HOME/.local/bin/infyae-keyring" /usr/local/bin/infyae-keyring 755
    fi
    # apps out of sight run at a lower priority (BACKGROUND_PRIORITY): a limit that lets them
    # come back to normal (nice 0) and never above it, from the next login
    install_root_file "$src/live/90-infyae-nice.conf" /etc/security/limits.d/90-infyae-nice.conf 644
    # display managers start sessions without ~/.local/bin on PATH: a tiny launcher of the
    # user's own copy, and the session entry they list
    install_root_file "$src/live/infyae-session-shim" /usr/local/bin/infyae-session 755
    mkdir -p "$HOME/.local/share/wayland-sessions"
    cat > "$HOME/.local/share/wayland-sessions/infyae.desktop" <<'SESSION'
[Desktop Entry]
Name=Infyae
Comment=Infinite-canvas Wayland compositor
Exec=infyae-session
Type=Application
DesktopNames=infyae;wlroots
SESSION
    install_root_file "$HOME/.local/share/wayland-sessions/infyae.desktop" \
        /usr/share/wayland-sessions/infyae.desktop 644
    # an older install under a private umask made the folder root-only: display managers read it
    sudo chmod 755 /usr/share/wayland-sessions 2>/dev/null || true
    # the GlobalShortcuts portal (Discord, OBS push-to-talk); only replace when changed so its
    # mtime does not trigger an unnecessary xdg-desktop-portal restart during infyae-update
    mkdir -p "$HOME/.local/share/xdg-desktop-portal/portals"
    _portal_dst="$HOME/.local/share/xdg-desktop-portal/portals/infyae.portal"
    _portal_tmp=$(mktemp "$_portal_dst.XXXXXX")
    cat > "$_portal_tmp" <<'PORTAL'
[portal]
DBusName=org.freedesktop.impl.portal.desktop.infyae
Interfaces=org.freedesktop.impl.portal.GlobalShortcuts;org.freedesktop.impl.portal.Settings;
UseIn=infyae;wlroots;
PORTAL
    if ! cmp -s "$_portal_tmp" "$_portal_dst" 2>/dev/null; then
        chmod 644 "$_portal_tmp" && mv -f "$_portal_tmp" "$_portal_dst"
    else
        rm -f "$_portal_tmp"
    fi
    # "Format drive..." in file managers that read file-manager actions (PCManFM-Qt, PCManFM)
    mkdir -p "$HOME/.local/share/file-manager/actions"
    install -m 644 "$src/live/file-manager/infyae-format-drive.desktop" \
        "$HOME/.local/share/file-manager/actions/infyae-format-drive.desktop"
    # the battery's charge limit (BATTERY_LIMIT), settable by this user where supported
    if ls /sys/class/power_supply/BAT*/charge_control_end_threshold >/dev/null 2>&1; then
        tmp="$(mktemp)"
        escaped_grp=$(id -gn | sed 's/[&/\]/\\&/g')
        sed "s/@GROUP@/$escaped_grp/" "$src/live/99-infyae-battery.rules" > "$tmp"
        if ! cmp -s "$tmp" /etc/udev/rules.d/99-infyae-battery.rules; then
            install_root_file "$tmp" /etc/udev/rules.d/99-infyae-battery.rules 644
            sudo udevadm trigger --subsystem-match=power_supply 2>/dev/null || true
        fi
        rm -f "$tmp"
    fi
    # a convertible's or handheld's power button works like a tablet's: a tap sleeps, holding it shuts down
    if wants_power_key_suspend; then
        if ! cmp -s "$src/live/50-infyae-power-key.conf" /etc/systemd/logind.conf.d/50-infyae-power-key.conf; then
            install_root_file "$src/live/50-infyae-power-key.conf" \
                /etc/systemd/logind.conf.d/50-infyae-power-key.conf 644
            # a reload re-reads the setting and leaves the sessions alone (a restart would end them)
            sudo systemctl reload systemd-logind 2>/dev/null || true
        fi
    fi
    # thermald (the thermal part, Intel laptops) runs
    if pacman -Qi thermald >/dev/null 2>&1 && ! systemctl is-enabled --quiet thermald.service 2>/dev/null; then
        sudo systemctl enable --now thermald.service || warn "Could not enable thermald.service"
    fi
    # gamemode's CPU settings need the gamemode group
    if getent group gamemode >/dev/null && ! id -nG "$USER" | grep -qw gamemode; then
        sudo usermod -aG gamemode "$USER" || warn "Could not add you to the gamemode group"
    fi
    # RustDesk, when installed: the session restarts its service once the compositor runs, so it
    # sees a Wayland session (live/session.sh); this rule allows that one restart, nothing else
    if systemctl cat rustdesk.service >/dev/null 2>&1; then
        install_root_file "$src/live/remote/50-infyae-rustdesk.rules" \
            /etc/polkit-1/rules.d/50-infyae-rustdesk.rules 644
    fi
    # drives named by Roman numeral (DRIVE_NAMES, docs/DRIVES.md): the helper that writes their
    # block of /etc/fstab, and the rule that lets the person at the machine run it and mount
    # those lines without a password
    install_root_file "$src/live/infyae-drive-name" /usr/local/lib/infyae-drive-name 755
    install_root_file "$src/live/50-infyae-drive-names.rules" \
        /etc/polkit-1/rules.d/50-infyae-drive-names.rules 644
    # Clean shutdown/reboot guard (prevents respawning a locked session during system shutdown)
    mkdir -p "$HOME/.config/systemd/user"
    cat > "$HOME/.config/systemd/user/infyae-shutdown-guard.service" <<'GUARD'
[Unit]
Description=Stop Infyae session and show status screen on shutdown or reboot
DefaultDependencies=no
Before=shutdown.target exit.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'rm -f "%h/.local/state/infyae/stop"'
ExecStop=/bin/sh -c '[ -f "%h/.config/infyae/config" ] && . "%h/.config/infyae/config" 2>/dev/null || true; mkdir -p "%h/.local/state/infyae"; "%h/.local/bin/infyae" restore save 2>/dev/null || true; pkill -f "infyae restore [w]atch" 2>/dev/null || true; : > "%h/.local/state/infyae/stop"; case "${SHUTDOWN_SCREEN:-true}" in 0|false|no|off|FALSE|False) ;; *) msg="Shutting down…"; systemctl list-jobs 2>/dev/null | grep -q "reboot.target" && msg="Rebooting…"; if ! pgrep -x infyae-lock >/dev/null 2>&1 && [ -x "%h/.local/bin/infyae-lock" ]; then setsid -f "%h/.local/bin/infyae-lock" --status "$msg" >/dev/null 2>&1 || true; fi ;; esac'

[Install]
WantedBy=default.target
GUARD
    systemctl --user daemon-reload 2>/dev/null || true
    systemctl --user enable --now infyae-shutdown-guard.service 2>/dev/null || true
    sh "$src/live/setup-autologin.sh" --autostart >/dev/null 2>&1 || true
    install_speed_settings "$src"
    install_disk_guard "$src"
    refresh_login_screen
    install_update_check "$src"
    install_health_timer "$src"
}

# The parts' own apps open their files: folders in infyae-files (or Thunar when chosen without
# it), archives in Xarchiver, videos and music in Celluloid/mpv/VLC, pictures in Ristretto/Loupe/imv,
# PDFs in Evince/Papers/Okular/Zathura, text in Mousepad/TextEditor, web links in any installed
# browser, and mailto links in any installed mail client. Only for types with no default of yours in
# ~/.config/mimeapps.list: a choice you made is never changed.
install_default_apps() {
    local list="$HOME/.config/mimeapps.list" user_apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
    local d dir p t types chosen add=""
    mkdir -p "$HOME/.config"
    [ -f "$list" ] || : > "$list"
    chosen=$(awk '/^\[/ { s = ($0 == "[Default Applications]") } s && /=/ { sub(/=.*/, ""); print }' "$list")
    for d in \
        infyae-files.desktop thunar.desktop \
        xarchiver.desktop \
        firefox.desktop org.mozilla.firefox.desktop chromium.desktop org.chromium.Chromium.desktop \
        brave-browser.desktop brave.desktop com.brave.Browser.desktop \
        google-chrome.desktop com.google.Chrome.desktop vivaldi-stable.desktop librewolf.desktop zen.desktop \
        org.gnome.Evince.desktop org.gnome.Papers.desktop okularApplication_pdf.desktop org.pwmt.zathura.desktop mupdf.desktop \
        io.github.celluloid_player.Celluloid.desktop mpv.desktop vlc.desktop \
        org.xfce.ristretto.desktop org.gnome.Loupe.desktop imv.desktop \
        org.xfce.mousepad.desktop org.gnome.TextEditor.desktop \
        thunderbird.desktop org.mozilla.Thunderbird.desktop org.gnome.Geary.desktop betterbird.desktop claws-mail.desktop; do
        p=""
        for dir in "$user_apps" /usr/share/applications \
            "${XDG_DATA_HOME:-$HOME/.local/share}/flatpak/exports/share/applications" \
            /var/lib/flatpak/exports/share/applications; do
            if [ -f "$dir/$d" ]; then
                p="$dir/$d"
                break
            fi
        done
        [ -n "$p" ] || continue
        types=$(sed -n 's/^MimeType=//p' "$p" | tr ';' '\n')
        for t in $types; do
            printf '%s\n' "$chosen" | grep -qxF "$t" && continue
            add="$add$t=$d
"
            chosen="$chosen
$t"
        done
    done
    [ -n "$add" ] || return 0
    if grep -qx '\[Default Applications\]' "$list"; then
        awk -v add="$add" '{ print } $0 == "[Default Applications]" { printf "%s", add }' "$list" \
            > "$list.new" && mv -f "$list.new" "$list"
    else
        printf '\n[Default Applications]\n%s' "$add" >> "$list"
    fi
    echo "==> Default apps for $(printf '%s' "$add" | grep -c .) more file types (~/.config/mimeapps.list)"
}

# Windows and Android programs (FOREIGN_APPS): the app that opens a file type now, as GLib picks
# it (a choice in mimeapps.list, else the first app that says it handles the type); empty when
# none does.
default_app() {
    LC_ALL=C gio mime "$1" 2>/dev/null | sed -n 's/^Default application for .*: //p'
}
# "type<TAB>app" for each type of the foreign-app handlers in $1/live/applications that another app opens now.
foreign_other_defaults() {
    local f t cur
    for f in "$1"/live/applications/infyae-*-run.desktop; do
        for t in $(sed -n 's/^MimeType=//p' "$f" | tr ';' ' '); do
            cur=$(default_app "$t")
            [ -n "$cur" ] && [ "$cur" != "${f##*/}" ] && printf '%s\t%s\n' "$t" "$cur"
        done
    done
    return 0
}
# The handlers into ~/.local/share/applications. Each opens its types by default where no other
# app does, and everywhere with FOREIGN_DEFAULTS=true (the installer's menu asked). An app that
# opens a type now is written in mimeapps.list as its default first: GLib would otherwise pick
# the handler in the user's own folder over it, a change nobody chose. GLib ignores an entry whose
# program is not on PATH, and the install runs before ~/.local/bin is on it.
# Files installs Flatpak files for the user, and Flatpak finds their runtimes only in the user's
# own remotes: Arch's Flathub file (/usr/share/flatpak/remotes.d) is added to the system's.
install_foreign_apps() {
    local src="$1" apps="$HOME/.local/share/applications" others f id t cur
    local PATH="$HOME/.local/bin:$PATH"
    if command -v flatpak >/dev/null 2>&1; then
        flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo \
            || warn "Could not add Flathub: Flatpak files will not find their runtimes (flatpak remote-add --user flathub https://dl.flathub.org/repo/flathub.flatpakrepo adds it)"
    fi
    if ! command -v gio >/dev/null 2>&1; then
        warn "gio is missing (glib2): .exe and .apk files are not linked to Windows and Android programs"
        return 0
    fi
    others=$(foreign_other_defaults "$src")
    mkdir -p "$apps"
    for f in "$src"/live/applications/infyae-*-run.desktop; do
        id="${f##*/}"
        install -m 644 "$f" "$apps/$id" || { warn "Could not install $apps/$id"; continue; }
        for t in $(sed -n 's/^MimeType=//p' "$f" | tr ';' ' '); do
            cur=$(printf '%s\n' "$others" | awk -F '\t' -v t="$t" '$1 == t { print $2 }')
            if [ -n "$cur" ] && [ "${FOREIGN_DEFAULTS:-false}" != true ]; then
                gio mime "$t" "$cur" >/dev/null || warn "Could not keep $cur for $t"
            else
                gio mime "$t" "$id" >/dev/null || warn "Could not make $id open $t"
            fi
        done
    done
    # "Open with" lists the handlers for a type another app keeps: GLib finds them in the folder's
    # mimeinfo.cache
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q "$apps" || warn "Could not update $apps/mimeinfo.cache"
    fi
}

# Windows apps in one folder (infyae-winapp, docs/WINDOWS_APPS.md), on a PC with umu-run (on
# PATH, or Faugus Launcher's copy): its handler for .exe and .msi files, made their default the
# first time (owner 2026-11-29: double-clicking one installs it there); a default chosen after that
# is kept. GLib ignores an entry whose program is not on PATH, and the install runs before
# ~/.local/bin is on it.
install_winapp() {
    local src="$1" apps="$HOME/.local/share/applications" id=infyae-winapp.desktop t ok=true
    local done_mark="$INFY_STATE/winapp-default"
    local PATH="$HOME/.local/bin:$PATH"
    is_chosen foreign-apps || return 0
    if ! command -v umu-run >/dev/null 2>&1 && [ ! -x "$HOME/.local/share/faugus-launcher/umu-run" ]; then
        return 0
    fi
    mkdir -p "$apps"
    install -m 644 "$src/live/winapp/$id" "$apps/$id" || { warn "Could not install $apps/$id"; return 0; }
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q "$apps" || warn "Could not update $apps/mimeinfo.cache"
    fi
    [ -f "$done_mark" ] && return 0
    if ! command -v gio >/dev/null 2>&1; then
        warn "gio is missing (glib2): .exe and .msi files do not open in the Windows apps folder"
        return 0
    fi
    for t in $(sed -n 's/^MimeType=//p' "$src/live/winapp/$id" | tr ';' ' '); do
        gio mime "$t" "$id" >/dev/null || { warn "Could not make $id open $t"; ok=false; }
    done
    [ "$ok" = true ] && mkdir -p "$INFY_STATE" && : > "$done_mark"
    return 0
}

# The config: created when missing, with the parts left out switched off too, so it says what the
# desktop does. Yours is never overwritten: settings added since are appended with their
# defaults and comments (a value of yours is never changed), and the whole new file goes to
# config.template.
install_config() {
    local src="$1" cfg="$HOME/.config/infyae/config" new
    mkdir -p "$HOME/.config/infyae"
    if [ -f "$cfg" ]; then
        cp -f "$src/config/config" "$cfg.template"
        # renamed settings keep their values under the new name (else the new name would be added
        # below at its default, over the old one): live/config-renames
        local old_name new_name how rest renamed="" value
        while read -r old_name new_name how rest; do
            case "$old_name$new_name" in '' | '#'* | *[!A-Z0-9_]*) continue ;; esac
            grep -q "^$old_name=" "$cfg" || continue
            [ -n "$renamed" ] || cp -f "$cfg" "$cfg.bak-$(date +%F)-rename"
            # an empty new one is not set, as in live/config.sh: the old value takes its place
            # ("last" takes an empty line as it is, the value of a reader that took the last line)
            [ "$how" = last ] || sed -i "/^$new_name=\(\"\"\|''\)\{0,1\}[[:space:]]*\$/d" "$cfg"
            if [ "$how" != last ] && grep -q "^$new_name=" "$cfg"; then
                sed -i "s/^$old_name=/#$old_name=/" "$cfg" # both: the new one is the one read
            elif [ "$how" = or ] || [ "$how" = last ] || [ "${how#*=}" != "$how" ]; then
                # merged, with a word changed or the last line: the value live/config.sh gives the
                # new name. For "last" it goes at the old line's place, so a later old name still
                # comes after it, and the new name's own lines are commented out
                value=$(CONFIG_FILE="$cfg" _infy_renames="$src/live/config-renames" \
                    sh -c '. "$1"; eval "printf %s \"\${$2:-}\""' sh "$src/live/config.sh" "$new_name")
                value=$(printf '%s' "$value" | sed "s/'/'\\\\''/g; s/[\\/&]/\\\\&/g")
                [ "$how" != last ] || sed -i "s/^$new_name=/#$new_name=/" "$cfg"
                sed -i "s/^$old_name=.*/$new_name='$value'/" "$cfg"
            else
                sed -i "s/^$old_name=/$new_name=/" "$cfg"
            fi
            renamed="$renamed $old_name"
        done < "$src/live/config-renames"
        [ -z "$renamed" ] || echo "==> Renamed in your config:$renamed"
        # each setting the config does not have, with the comment lines under it
        new=$(awk 'NR == FNR { if (match($0, /^[A-Z_]+=/)) have[substr($0, 1, RLENGTH)] = 1; next }
            match($0, /^[A-Z_]+=/) { take = !(substr($0, 1, RLENGTH) in have); if (take) print; next }
            take && /^[[:space:]]+#/ { print; next }
            { take = 0 }' "$cfg" "$src/config/config")
        if [ -n "$new" ]; then
            cp -f "$cfg" "$cfg.bak-$(date +%F)"
            [ -z "$(tail -c 1 "$cfg")" ] || echo >> "$cfg"
            printf '\n# New settings (%s), at their defaults:\n%s\n' "$(date +%F)" "$new" >> "$cfg"
            echo "==> Added $(printf '%s\n' "$new" | grep -c '^[A-Z_]*=') new settings to your config (before: $cfg.bak-$(date +%F))"
        else
            echo "==> Kept your config (new defaults: ~/.config/infyae/config.template)"
        fi
        return 0
    fi
    cp -f "$src/config/config" "$cfg"
    set_option() {
        escaped_val=$(printf '%s\n' "$2" | sed 's/[&/\]/\\&/g')
        sed -i "s/^$1=\"[^\"]*\"/$1=\"$escaped_val\"/" "$cfg"
    }
    is_skipped notifications && set_option NOTIFICATIONS none
    is_skipped automount && set_option AUTOMOUNT false
    is_skipped clipboard && { set_option CLIPBOARD_HISTORY false; set_option CLIPBOARD_PERSIST false; }
    is_skipped autorotate && set_option AUTO_ROTATE false
    [ "${REPLAY_BUFFER:-false}" = true ] && set_option ENABLE_REPLAY_BUFFER true
    echo "==> Created ~/.config/infyae/config"
}

# ---- the time zone ---------------------------------------------------------------------------
# Cloud images and live media start on UTC: the clock is right, the hour shown is not. The zone is
# a city (`timedatectl list-timezones`), so summer time follows by itself; nothing is looked up
# online (that would send the machine's address to someone).

# The system's zone ("UTC" when none is set).
current_timezone() {
    tz=$(timedatectl show -p Timezone --value 2>/dev/null)
    [ -n "$tz" ] || tz=$(readlink /etc/localtime 2>/dev/null | sed 's|.*/zoneinfo/||')
    echo "${tz:-UTC}"
}

# Whether the system still has no zone of its own.
timezone_unset() {
    case "$(current_timezone)" in UTC | Etc/UTC | Etc/Universal | Universal | Zulu) return 0 ;; esac
    return 1
}

# Asks for a zone in two whiptail menus (region, then city) and prints it; nothing on Cancel.
pick_timezone() {
    zones=$(timedatectl list-timezones 2>/dev/null) || return 1
    # shellcheck disable=SC2046
    area=$(whiptail --title "Time zone" --ok-button "Next" --cancel-button "Skip" --noitem \
        --menu "Your region:" "${MENU_H:-24}" "${MENU_W:-78}" 14 \
        $(printf '%s\n' "$zones" | cut -d/ -f1 | sort -u \
            | grep -xE 'Africa|America|Antarctica|Asia|Atlantic|Australia|Europe|Indian|Pacific' \
            | sed 's/$/ x/') \
        3>&1 1>&2 2>&3) || return 1
    # shellcheck disable=SC2046
    city=$(whiptail --title "Time zone: $area" --ok-button "Next" --cancel-button "Skip" --noitem \
        --menu "Your city (or the nearest one in your time zone):" "${MENU_H:-24}" "${MENU_W:-78}" 14 \
        $(printf '%s\n' "$zones" | sed -n "s|^$area/||p" | sed 's/$/ x/') \
        3>&1 1>&2 2>&3) || return 1
    echo "$area/$city"
}

# Sets the zone $1 (Area/City) and keeps the clock synchronised; false for a zone that is none.
set_timezone() {
    timedatectl list-timezones 2>/dev/null | grep -qx "$1" || { warn "Not a time zone: $1 (timedatectl list-timezones)"; return 1; }
    sudo timedatectl set-timezone "$1" || return 1
    timedatectl show -p NTP --value 2>/dev/null | grep -qx yes || sudo timedatectl set-ntp true 2>/dev/null || true
    echo "==> Time zone: $1 ($(date '+%H:%M'))"
}

# One-time, idempotent migration from legacy `infynitae` paths to `infyae`.
# Leaves compat symlinks behind so a still-running `infynitae` session keeps working until reboot,
# disables stale `infynitae-*` user units, and installs thin `infynitae-*` command shims.
migrate_from_infynitae() {
    local cfg_root="${XDG_CONFIG_HOME:-$HOME/.config}"
    local state_root="${XDG_STATE_HOME:-$HOME/.local/state}"
    local cache_root="${XDG_CACHE_HOME:-$HOME/.cache}"
    local data_root="${XDG_DATA_HOME:-$HOME/.local/share}"
    local bin_dir="${1:-$HOME/.local/bin}"
    local migrated=false

    _mig_dir() {
        local old="$1" new="$2"
        if [ -d "$old" ] && [ ! -L "$old" ]; then
            if [ ! -e "$new" ]; then
                mkdir -p "$(dirname "$new")"
                mv "$old" "$new" && ln -s "$(basename "$new")" "$old"
                migrated=true
            elif [ -d "$new" ]; then
                # Partial migration: merge missing files without clobbering newer infyae files.
                cp -an "$old/." "$new/" 2>/dev/null || true
                migrated=true
            fi
        fi
    }

    _mig_dir "$cfg_root/infynitae" "$cfg_root/infyae"
    _mig_dir "$state_root/infynitae" "$state_root/infyae"
    _mig_dir "$cache_root/infynitae" "$cache_root/infyae"
    _mig_dir "$cache_root/infynitae-replay" "$cache_root/infyae-replay"
    _mig_dir "$data_root/infynitae-keyring" "$data_root/infyae-keyring"
    _mig_dir "$data_root/infynitae" "$data_root/infyae"

    # Recover if a partial/aborted run left a 0-byte infyae/config while infynitae/config has data.
    if [ ! -s "$cfg_root/infyae/config" ] && [ -s "$cfg_root/infynitae/config" ] && [ ! -L "$cfg_root/infynitae" ]; then
        mkdir -p "$cfg_root/infyae"
        cp -p "$cfg_root/infynitae/config" "$cfg_root/infyae/config"
        migrated=true
    fi
    # Rewrite legacy infynitae setting values (non-comment lines only) inside infyae/config.
    if [ -s "$cfg_root/infyae/config" ] && grep -qE '^[[:space:]]*(FILE_PICKER|FILE_MANAGER|TASK_MANAGER|REPLAY_BACKEND|REPLAY_DIR)=.*infynitae' "$cfg_root/infyae/config" 2>/dev/null; then
        sed -i -E \
            -e '/^[[:space:]]*(FILE_PICKER|FILE_MANAGER|TASK_MANAGER|REPLAY_BACKEND)=/s/infynitae/infyae/g' \
            -e '/^[[:space:]]*REPLAY_DIR=/s|/dev/shm/infynitae-replay|/dev/shm/infyae-replay|g' \
            "$cfg_root/infyae/config"
        migrated=true
    fi

    if [ -f "$cfg_root/dconf/infynitae" ] && [ ! -e "$cfg_root/dconf/infyae" ]; then
        cp -p "$cfg_root/dconf/infynitae" "$cfg_root/dconf/infyae"
        migrated=true
    fi
    if [ -f "$cfg_root/infyae/dconf-profile" ] && grep -q 'user-db:infynitae' "$cfg_root/infyae/dconf-profile" 2>/dev/null; then
        sed -i 's/user-db:infynitae/user-db:infyae/g' "$cfg_root/infyae/dconf-profile"
        migrated=true
    fi
    if [ -f "$cfg_root/mimeapps.list" ] && grep -qE 'infynitae-(files|tasks|settings|calc|winapp|windows-run|android-run)\.desktop' "$cfg_root/mimeapps.list" 2>/dev/null; then
        sed -i 's/infynitae-\(files\|tasks\|settings\|calc\|winapp\|windows-run\|android-run\)\.desktop/infyae-\1.desktop/g' "$cfg_root/mimeapps.list"
        migrated=true
    fi

    # Remove stale portal routing files that would otherwise hijack RemoteDesktop/ScreenCast.
    local pf
    for pf in "$data_root/xdg-desktop-portal/portals/infynitae.portal" \
              "$cfg_root/xdg-desktop-portal/infynitae-portals.conf" \
              "$data_root/wayland-sessions/infynitae.desktop" \
              "$data_root/file-manager/actions/infynitae-format-drive.desktop"; do
        if [ -e "$pf" ] || [ -L "$pf" ]; then
            rm -f "$pf"
            migrated=true
        fi
    done

    # Remove duplicate built-in .desktop files and migrate user-added / winapp .desktop entries.
    local df new_df
    for df in infynitae-calc.desktop infynitae-files.desktop infynitae-settings.desktop \
              infynitae-tasks.desktop infynitae-winapp.desktop infynitae-windows-run.desktop \
              infynitae-android-run.desktop; do
        if [ -e "$data_root/applications/$df" ]; then
            rm -f "$data_root/applications/$df"
            migrated=true
        fi
    done
    for df in "$data_root"/applications/infynitae-added-*.desktop "$data_root"/applications/infynitae-winapp-*.desktop; do
        [ -f "$df" ] || continue
        new_df="$(dirname "$df")/$(basename "$df" | sed 's/^infynitae-/infyae-/')"
        if [ ! -e "$new_df" ]; then
            sed 's/infynitae/infyae/g; s/Infynitae/Infyae/g' "$df" > "$new_df"
        fi
        rm -f "$df"
        migrated=true
    done

    # Update managed theme markers in kitty, alacritty, qt5ct, qt6ct, GTK, mako, fuzzel, Xresources, and Firefox.
    local tf
    for tf in "$cfg_root/kitty/kitty.conf" "$cfg_root/alacritty/alacritty.toml" \
              "$cfg_root/qt5ct/qt5ct.conf" "$cfg_root/qt6ct/qt6ct.conf"; do
        if [ -f "$tf" ] && grep -q 'infynitae' "$tf" 2>/dev/null; then
            sed -i 's/infynitae/infyae/g' "$tf"
            migrated=true
        fi
    done
    for tf in "$cfg_root/gtk-3.0/gtk.css" "$cfg_root/gtk-4.0/gtk.css" \
              "$cfg_root/mako/config" "$cfg_root/fuzzel/fuzzel.ini" "$HOME/.Xresources" \
              "$cfg_root/foot/foot.ini" "$cfg_root/kdeglobals" \
              "$cfg_root/xdg-desktop-portal-wlr/config" \
              "$cfg_root/chromium-flags.conf" "$cfg_root/brave-flags.conf" \
              "$cfg_root/chrome-flags.conf" "$cfg_root/vivaldi-stable.conf" \
              "$cfg_root/code-flags.conf" "$cfg_root/electron-flags.conf"; do
        if [ -f "$tf" ] && head -n1 "$tf" 2>/dev/null | grep -q 'managed by infynitae'; then
            sed -i '1s/managed by infynitae/managed by infyae/' "$tf"
            migrated=true
        fi
    done
    rm -f "$cfg_root/kitty/infynitae-theme.conf" \
          "$cfg_root/alacritty/infynitae-theme.toml" \
          "$cfg_root/qt5ct/colors/infynitae.conf" \
          "$cfg_root/qt6ct/colors/infynitae.conf"
    for tf in "$HOME"/.mozilla/firefox/*/chrome/userChrome.css; do
        [ -f "$tf" ] || continue
        if grep -q 'infynitae\.css' "$tf" 2>/dev/null; then
            sed -i 's/infynitae\.css/infyae.css/g; s/Infynitae/Infyae/g' "$tf"
            rm -f "$(dirname "$tf")/infynitae.css"
            migrated=true
        fi
    done

    # Migrate D-Bus Secret Service activation and user unit from infynitae-keyring to infyae-keyring.
    local secrets_svc="$data_root/dbus-1/services/org.freedesktop.secrets.service"
    local unit_dir="$cfg_root/systemd/user"
    local units_changed=false
    if [ -f "$secrets_svc" ] && grep -q 'infynitae-keyring\.service' "$secrets_svc" 2>/dev/null; then
        sed -i 's/infynitae-keyring\.service/infyae-keyring.service/g' "$secrets_svc"
        if [ ! -e "$unit_dir/infyae-keyring.service" ]; then
            mkdir -p "$unit_dir"
            local kr_exec="%h/.local/bin/infyae-keyring"
            [ -x /usr/local/bin/infyae-keyring ] && kr_exec="/usr/local/bin/infyae-keyring"
            cat > "$unit_dir/infyae-keyring.service" <<UNIT
[Unit]
Description=Infyae keyring (Secret Service)

[Service]
Type=dbus
BusName=org.freedesktop.secrets
Environment=PATH=%h/.local/bin:/usr/local/bin:/usr/bin:/bin
ExecStart=$kr_exec serve
Restart=on-failure
UNIT
            units_changed=true
        fi
        migrated=true
    fi

    # Disable & remove stale infynitae-* user systemd units so they don't duplicate infyae-* units.
    local u
    for u in infynitae-shutdown-guard.service infynitae-disk-guard.timer infynitae-disk-guard.service \
        infynitae-update-check.timer infynitae-update-check.service infynitae-health.timer infynitae-health.service \
        infynitae-keyring.service
    do
        if [ -e "$unit_dir/$u" ] || [ -L "$unit_dir/$u" ]; then
            systemctl --user disable --now "$u" 2>/dev/null || true
            rm -f "$unit_dir/$u"
            units_changed=true
            migrated=true
        fi
    done
    if [ "$units_changed" = true ]; then
        systemctl --user daemon-reload 2>/dev/null || true
    fi

    # Keep thin command shims for the most common CLI entrypoints so `infynitae-update` etc. still work.
    if [ -d "$bin_dir" ]; then
        local cmd
        for cmd in update settings reload session; do
            if [ -x "$bin_dir/infyae-$cmd" ]; then
                printf '#!/bin/sh\nexec "%s/infyae-%s" "$@"\n' "$bin_dir" "$cmd" > "$bin_dir/infynitae-$cmd.tmp.$$" \
                    && chmod 755 "$bin_dir/infynitae-$cmd.tmp.$$" \
                    && mv -f "$bin_dir/infynitae-$cmd.tmp.$$" "$bin_dir/infynitae-$cmd"
            fi
        done
    fi

    if [ "$migrated" = true ]; then
        echo "==> Migrated legacy Infynitae config/state to Infyae (compat symlinks kept until reboot)."
    fi
}
