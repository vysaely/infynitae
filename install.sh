#!/usr/bin/env bash
# Infyae installer for Arch Linux. In a terminal with no options it asks, in menus, what to
# install; with options, or through curl, it runs by itself. Your password once.
#   git clone https://github.com/vysaely/infyae.git ~/infyae && ~/infyae/install.sh
#   curl -fsSL https://raw.githubusercontent.com/vysaely/infyae/main/install.sh | bash
# Options (through curl: ... | bash -s -- --minimal): ./install.sh --help

# One block, closed on the last line: through curl, bash reads all of it before running any of it,
# so a download cut off part way runs nothing (without it bash runs each line as it arrives).
{
set -eE
# files it creates are readable by everyone, like any installed file: the session's private
# umask (077) would make /etc/pam.d/infyae unreadable to the lock screen, and the session
# entry unreadable to a display manager
umask 022

REPO_URL="https://github.com/vysaely/infyae.git"
# the checkout Infyae runs from: this one when the installer is run from a checkout (from any
# folder: path/to/install.sh), else, through curl, a new clone in ~/infyae
INSTALL_DIR="$HOME/infyae"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]:-.}")" 2>/dev/null && pwd -P)"
if [ -f "$HERE/Cargo.toml" ] && [ -d "$HERE/crates/infyae" ]; then
    INSTALL_DIR="$HERE"
fi

usage() {
    cat <<'USAGE'
Usage: install.sh [options]

Installs Infyae on Arch Linux. In a terminal with no options, menus ask what to install;
with any option it runs by itself. Asks for your password once; reboot when it is done.
The system is installed; the extras below only when chosen (docs/DEFAULT_BUILD.md).

  --defaults           no menus: minimal core + Infyae native stack (default)
  --full-system        also include optional hardware/system parts (automount, Noto fonts,
                       Bluetooth, laptop power modes, autorotate, OSK, realtime, thermald)
  --timezone=AREA/CITY the time zone, e.g. --timezone=Europe/Kyiv (the menus ask while the
                       system is on UTC; later: infyae-settings timezone)

Leave out a part:
  --no-notifications   notifications helper (libnotify; Edge serves notifications natively)
  --no-keyring         password store for apps (infyae-keyring + libsecret)
  --no-automount       USB drives mounted when plugged in (udisks2)
  --no-clipboard       clipboard history, Super+V (built into the compositor)
  --no-fonts           fonts for other languages and emoji (Noto)
  --no-terminal        a terminal when none is installed (foot)
  --no-bluetooth       Bluetooth, even with an adapter
  --no-power-profiles  power modes on a laptop (power-profiles-daemon)
  --no-autorotate      screen rotation on convertibles (iio-sensor-proxy)
  --no-osk             an on-screen keyboard on convertibles and touchscreens (squeekboard)
  --no-realtime        real-time audio and desktop priority (rtkit, realtime-privileges)
  --no-thermal         Intel's thermal manager on Intel laptops (thermald)
  --no-gtk-portal      GTK3 fallback portal (gtk3, xdg-desktop-portal-gtk; Infyae has its own portal/picker)
  --no-fuzzel          fuzzel fallback dmenu/launcher (Edge serves launcher and prompts natively)
  --no-disk-guard      btrfs cleanup/reserve and alerts when systemd-oomd closes an app
  --minimal            strip even notifications, keyring, clipboard, and terminal

Add an optional system part (off by default in the minimal default install):
  --with-automount     USB automount (udisks2, exfatprogs, dosfstools)
  --with-fonts         Noto fonts and emoji
  --with-bluetooth     Bluetooth (bluez, bluez-utils)
  --with-power-profiles laptop power modes (power-profiles-daemon)
  --with-realtime      real-time audio priority (rtkit, realtime-privileges)
  --with-autorotate    screen rotation on convertibles (iio-sensor-proxy, wlr-randr)
  --with-osk           on-screen keyboard (squeekboard)
  --with-thermal       Intel laptop thermald
  --with-gtk-portal    GTK3 fallback portal (gtk3, xdg-desktop-portal-gtk)
  --with-fuzzel        fuzzel fallback dmenu/launcher

Add an extra (later too: infyae-update --with-<extra>):
  --with-recorder      screen recording and replay clips (ffmpeg, gpu-screen-recorder)
  --with-files         a file manager (thunar) with previews, archives and phones, unless one
                       is in use
  --with-viewers       apps for videos and music (celluloid), pictures (ristretto) and text
                       (mousepad)
  --with-gamemode      the CPU at full speed while a fullscreen game runs (gamemode)
  --with-music         the edge's music card
  --with-foreign-apps  Windows programs (.exe, .msi), Android apps (.apk) and Flatpak apps, each in
                       a sandbox (umu-launcher, bubblewrap, fuse2, libsm, waydroid, flatpak with Flathub;
                       turns on --gaming). Android needs
                       `sudo waydroid init` once afterwards: it downloads Android (~1 GB)
  --with-all           every extra above
  --gaming             32-bit graphics drivers for Steam, Wine and 32-bit games (~400 MB), with
                       the gamemode extra; later: infyae-drivers --gaming.
                       The drivers are automatic when Steam or Wine is installed

Turn on:
  --replay-buffer      keep the last minutes of the screen, saved with Super+Alt+C (adds the
                       recorder)
  --snap-pac           pre/post btrfs snapshots around pacman transactions (snap-pac; needs
                       snapper configured for /)

Startup:
  --no-autologin       log in on tty1 instead of booting to the lock screen
                       (only without a display manager)

  -h, --help           show this help
USAGE
}

AUTOLOGIN=true
TIMEZONE=""
REPLAY_BUFFER=false
GAMING=false
FOREIGN_APPS=false
# the file handlers take .exe and .apk files from another app only when the menu asked
FOREIGN_DEFAULTS=false
TERMINAL_PKG=true
BLUETOOTH=false
POWER_PROFILES=false
DISK_GUARD=true
SNAP_PAC=false
# Minimal by default: core Arch + Infyae native stack (Edge notifications, infyae-keyring,
# compositor clipboard, foot). Optional third-party/hardware packages are opt-in or --full-system.
SKIP="automount fonts autorotate osk realtime thermal gtk-portal fuzzel"
# the extras chosen (live/packages-extra.txt); "all" is read once the source is here
WITH=""
# menus: a person at a terminal, who gave no options
MENU=false
# (and a terminal that can draw them: without TERM, whiptail fails as if cancelled)
[ $# -eq 0 ] && [ -t 0 ] && [ -t 1 ] && [ -n "${TERM:-}" ] && [ "$TERM" != dumb ] && MENU=true
_unskip() {
    local out="" g
    for g in $SKIP; do [ "$g" = "$1" ] || out="$out $g"; done
    SKIP="${out# }"
}
for arg in "$@"; do
    case "$arg" in
        --no-notifications | --no-keyring | --no-automount | --no-clipboard | --no-fonts | --no-autorotate | --no-osk | --no-realtime | --no-thermal | --no-gtk-portal | --no-fuzzel)
            SKIP="$SKIP ${arg#--no-}" ;;
        # extras now, out unless chosen: the options of older install commands still run
        --no-recorder | --no-files | --no-gamemode | --no-viewers) ;;
        --no-terminal) TERMINAL_PKG=false ;;
        --no-bluetooth) BLUETOOTH=false ;;
        --no-power-profiles) POWER_PROFILES=false ;;
        --no-disk-guard) DISK_GUARD=false ;;
        --full-system)
            SKIP="" BLUETOOTH=true POWER_PROFILES=true ;;
        --with-bluetooth) BLUETOOTH=true ;;
        --with-power-profiles) POWER_PROFILES=true ;;
        --with-notifications | --with-keyring | --with-automount | --with-clipboard | --with-fonts | --with-autorotate | --with-osk | --with-realtime | --with-thermal | --with-gtk-portal | --with-fuzzel)
            _unskip "${arg#--with-}" ;;
        --minimal)
            SKIP="notifications keyring automount clipboard fonts autorotate osk realtime thermal gtk-portal fuzzel"
            TERMINAL_PKG=false BLUETOOTH=false POWER_PROFILES=false ;;
        --no-autologin) AUTOLOGIN=false ;;
        # the replay buffer records with the recorder
        --replay-buffer) REPLAY_BUFFER=true WITH="$WITH recorder" ;;
        --gaming) GAMING=true WITH="$WITH gamemode" ;;
        # umu-launcher is in [multilib], which --gaming turns on; Wine needs the 32-bit drivers.
        # --foreign-apps: the name before the extras
        --with-foreign-apps | --foreign-apps) FOREIGN_APPS=true GAMING=true WITH="$WITH foreign-apps" ;;
        --with-all) FOREIGN_APPS=true GAMING=true WITH="$WITH all" ;;
        --with-*) WITH="$WITH ${arg#--with-}" ;;
        --snap-pac) SNAP_PAC=true ;;
        --timezone=*) TIMEZONE="${arg#--timezone=}" ;;
        --defaults) ;;
        -h | --help) usage; exit 0 ;;
        *) echo "Unknown option: $arg" >&2; usage >&2; exit 2 ;;
    esac
done
SKIP="$(echo $SKIP)"

# ---- checks before anything is changed -------------------------------------------------------
fail() { echo "==> $*" >&2; exit 1; }
[ "$(id -u)" -ne 0 ] || fail "Run the installer as your own user, not root: it asks for your password itself."
command -v pacman >/dev/null 2>&1 || fail "This installer is for Arch Linux (pacman was not found)."
[ -d /run/systemd/system ] || fail "Infyae needs systemd (logind runs the seat)."
getent ahosts archlinux.org >/dev/null 2>&1 || getent ahosts github.com >/dev/null 2>&1 \
    || fail "No internet connection (archlinux.org and github.com cannot be resolved)."
# the build needs ~3 GB (the compiler and the build), packages up to ~2 GB more
free_gb() {
    local d="$1"
    while [ ! -e "$d" ] && [ "$d" != "/" ]; do d=$(dirname "$d"); done
    df -Pk "$d" 2>/dev/null | awk 'NR == 2 { print int($4 / 1048576) }'
}
[ "${free_home:=$(free_gb "$HOME")}" -ge 4 ] 2>/dev/null || fail "Not enough free space in $HOME: 4 GB are needed for the build."
[ "${free_var:=$(free_gb /var/cache/pacman)}" -ge 2 ] 2>/dev/null || fail "Not enough free space for packages: 2 GB are needed in /var."
# what the build and the install write must be this user's: a folder left from a run with sudo
# (a clone, the compiler, the build) fails the build with "Permission denied (os error 13)"
not_mine=""
for p in "$HOME/.rustup" "$HOME/.cargo" "$INSTALL_DIR" "$INSTALL_DIR/target" "$HOME/.local/bin" \
    "$HOME/.local/state/infyae" "$HOME/.config/infyae"; do
    [ -e "$p" ] || continue
    if [ -n "$(find -H "$p" -maxdepth 3 ! -user "$(id -u)" -print -quit 2>/dev/null)" ] || [ ! -w "$p" ]; then
        not_mine="$not_mine $p"
    fi
done
[ -z "$not_mine" ] || fail "These belong to another user (probably root, from a run with sudo):$not_mine
    Give them back, then run this again:  sudo chown -R $USER: $not_mine"

# ---- 1. your password, once ---------------------------------------------------------------------
echo "==> Your password, once (packages, drivers, login setup)"
if [ -f "$INSTALL_DIR/live/install-lib.sh" ]; then
    . "$INSTALL_DIR/live/install-lib.sh"
migrate_from_infynitae "$HOME/.local/bin"
    sudo_once
else
    # through curl, before the clone: the clone brings the shared library
    sudo -v || fail "Your user cannot use sudo: add it to the wheel group and allow wheel in sudoers (visudo)."
    ( parent=$$; while kill -0 "$parent" 2>/dev/null; do sudo -n true; sleep 50; done ) >/dev/null 2>&1 &
    SUDO_KEEPER=$!
fi
trap 'kill "${SUDO_KEEPER:-}" 2>/dev/null || true' EXIT

# the system up to date first (Arch is only consistent whole: installing onto stale packages
# breaks things), the signing keys first so old keys do not refuse the new packages
update_system() {
    while [ -e /var/lib/pacman/db.lck ]; do
        pgrep -x 'pacman|pamac|pamac-daemon|packagekitd|yay|paru' >/dev/null 2>&1 \
            || fail "pacman's lock file is left over (no package manager is running): sudo rm /var/lib/pacman/db.lck, then run this again."
        echo "==> Waiting for another package manager to finish..."
        sleep 5
    done
    echo "==> Updating the system..."
    sudo pacman -Sy --needed --noconfirm archlinux-keyring
    sudo pacman -Su --noconfirm --ask 4
    SYSTEM_UPDATED=true
}

# ---- 2. the source --------------------------------------------------------------------------------
if [ ! -f "$INSTALL_DIR/Cargo.toml" ]; then
    [ -e "$INSTALL_DIR" ] && fail "$INSTALL_DIR exists but is not Infyae: move it away, then run this again."
    if ! command -v git >/dev/null 2>&1; then
        update_system
        sudo pacman -S --needed --noconfirm git
    fi
    echo "==> Downloading Infyae..."
    git clone -q "$REPO_URL" "$INSTALL_DIR"
elif [ -d "$INSTALL_DIR/.git" ] && git -C "$INSTALL_DIR" diff --quiet 2>/dev/null; then
    git -C "$INSTALL_DIR" pull -q --ff-only 2>/dev/null || echo "==> Could not get the latest source (offline or local commits): installing it as it is"
fi
cd "$INSTALL_DIR"
. "$INSTALL_DIR/live/install-lib.sh"
migrate_from_infynitae "$HOME/.local/bin"
[ -n "${SUDO_KEEPER:-}" ] || sudo_once
expand_extras || exit 2

# ---- 3. the menus (a person at a terminal, no options) ------------------------------------------
if [ "$MENU" = true ]; then
    command -v whiptail >/dev/null 2>&1 || sudo pacman -S --needed --noconfirm libnewt >/dev/null 2>&1 || true
    if command -v whiptail >/dev/null 2>&1; then
        . "$INSTALL_DIR/live/install-menu.sh"
        install_menu
        clear
    else
        echo "==> No menus (whiptail could not be installed): installing what fits this machine"
    fi
fi

# from here on everything is also written to the install log
mkdir -p "$INFY_STATE"
LOG="$INFY_STATE/install.log"
exec > >(tee -a "$LOG") 2>&1
echo "==> $(date '+%F %T') Infyae install${SKIP:+, leaving out: $SKIP}${WITH:+, with: $WITH}$([ "$GAMING" = true ] && echo ', gaming')$([ "$FOREIGN_APPS" = true ] && echo ', Windows, Android and Flatpak apps')"
trap 'echo "==> The install stopped (install.sh line $LINENO). Log: $LOG" >&2' ERR

[ "${SYSTEM_UPDATED:-false}" = true ] || update_system

# ---- 4. graphics drivers (Vulkan, Xwayland, NVIDIA's kernel driver; 32-bit ones for gaming) -----
if [ "$GAMING" = true ]; then
    bash "$INSTALL_DIR/live/setup-drivers.sh" --gaming
else
    bash "$INSTALL_DIR/live/setup-drivers.sh"
fi

# ---- 5. packages ----------------------------------------------------------------------------------
echo "==> Checking packages..."
mapfile -t PKGS < <(wanted_pkgs)
if [ ${#PKGS[@]} -gt 0 ]; then
    echo "==> Installing ${#PKGS[@]} packages: ${PKGS[*]}"
    pacman_run -S --needed "${PKGS[@]}"
    record_installed_pkgs "${PKGS[@]}"
fi
enable_hw_services
save_install_choices
# seat access: logind gives the compositor the GPU and the input devices; seatd only where
# logind does not run
if ! systemctl is-active --quiet systemd-logind 2>/dev/null; then
    sudo systemctl enable --now seatd 2>/dev/null || true
    sudo usermod -aG seat "$USER" 2>/dev/null || true
fi

# ---- 6. build ----------------------------------------------------------------------------------------
echo "==> Getting the Rust toolchain..."
rustup toolchain install || rustup show >/dev/null \
    || fail "The Rust toolchain could not be installed (see the error above)."
JOBS=$(build_jobs)
# a build folder linked to another drive that is not mounted: build here instead
if [ -L target ] && [ ! -d target/ ]; then
    echo "==> The build folder's drive is not mounted ($(readlink target)): building in ./target"
    rm target && mkdir target
fi
echo "==> Building Infyae ($JOBS jobs, a few minutes)..."
cargo build --release -p infyae -j "$JOBS"

# ---- 7. install -------------------------------------------------------------------------------------
echo "==> Installing..."
record_checkout "$INSTALL_DIR"
install_programs "$INSTALL_DIR"
migrate_from_infynitae "$HOME/.local/bin"
install_system_files "$INSTALL_DIR"
install_config "$INSTALL_DIR"
install_default_apps
[ "$FOREIGN_APPS" = true ] && install_foreign_apps "$INSTALL_DIR"
install_winapp "$INSTALL_DIR"
if [ "$SNAP_PAC" = true ] && [ "$(findmnt -no FSTYPE / 2>/dev/null)" = btrfs ] \
    && [ ! -f /etc/snapper/configs/root ]; then
    echo "==> snap-pac needs a snapper config for /: sudo snapper -c root create-config /"
fi
if [ -n "$TIMEZONE" ]; then
    set_timezone "$TIMEZONE" || true
elif timezone_unset; then
    echo "==> The time zone is still UTC: infyae-settings timezone Europe/Kyiv (your city) sets it"
fi
# terminals started outside Infyae find its commands too
for prof in "$HOME/.bashrc" "$HOME/.bash_profile" "$HOME/.profile" "$HOME/.zprofile"; do
    if [ -f "$prof" ] && ! grep -q '\.local/bin' "$prof"; then
        echo 'export PATH="$HOME/.local/bin:$PATH"' >> "$prof"
    fi
done

# ---- 8. how Infyae starts after a reboot: a display manager's session list; else tty1 logs in
#         by itself to the Infyae lock screen (or, with --no-autologin or no lock screen,
#         logging in on tty1 starts Infyae) --------------------------------------------------
AUTOLOGIN_ON=false
if systemctl is-enabled --quiet display-manager.service 2>/dev/null; then
    START_HOW="pick Infyae at your display manager's login"
elif [ "$AUTOLOGIN" = true ] && sudo sh live/setup-autologin.sh; then
    START_HOW="it starts at the Infyae lock screen"
    AUTOLOGIN_ON=true
else
    sh live/setup-autologin.sh --autostart
    START_HOW="log in on tty1 to start Infyae"
fi

echo ""
echo "==> Infyae is installed. Reboot, then $START_HOW."
echo "    Runs from:   $INSTALL_DIR"
echo "    Update:      infyae-update"
echo "    Config:      ~/.config/infyae/config"
echo "    Install log: $LOG"
if [ "$FOREIGN_APPS" = true ] && ! waydroid_ready; then
    echo "    Android apps: once, sudo waydroid init (downloads Android, ~1 GB),"
    echo "                 then sudo systemctl enable --now waydroid-container"
fi
if [ "$AUTOLOGIN_ON" = true ]; then
    echo "    Text login instead: sudo $INSTALL_DIR/live/setup-autologin.sh --off"
fi
}
