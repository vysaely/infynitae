#!/usr/bin/env bash
# infynitae-drivers: finds the GPUs (AMD, Intel, NVIDIA, virtual machines) and installs their
# Vulkan and Xwayland packages; with --gaming also the 32-bit ones (multilib: Steam, Wine, 32-bit
# games), and on their own when Steam or Wine is installed already. --dry-run only says what it
# would do.

# the checkout these scripts run from: the one install.sh recorded, else ~/infynitae
INFYNITAE_DIR=; { IFS= read -r INFYNITAE_DIR < "$HOME/.config/infynitae/checkout"; } 2>/dev/null || :
INFYNITAE_DIR="${INFYNITAE_DIR:-$HOME/infynitae}"
set -e
# files it creates are readable by everyone, like any installed file: the session's private
# umask (077) would make /etc/pam.d/infynitae unreadable to the lock screen, and the session
# entry unreadable to a display manager
umask 022

DRY_RUN=false
GAMING=false
for arg in "$@"; do
    case "$arg" in
        --dry-run) DRY_RUN=true ;;
        --gaming) GAMING=true ;;
    esac
done
# 32-bit drivers (56 packages, ~400 MB) only for what needs them: Steam, Wine, or a machine that
# has them already
if pacman -Qq steam wine wine-staging lutris 2>/dev/null | grep -q . \
    || pacman -Qq lib32-mesa >/dev/null 2>&1; then
    GAMING=true
fi

# the shared, unattended pacman (waits for another package manager, replaces a conflicting
# package instead of stopping); next to this script in the repo, or in the checkout when this is
# the installed ~/.local/bin/infynitae-drivers
for lib in "$(dirname "$0")/install-lib.sh" "$INFYNITAE_DIR/live/install-lib.sh"; do
    if [ -f "$lib" ]; then
        # shellcheck disable=SC1090
        . "$lib"
        break
    fi
done
if ! command -v pacman_run >/dev/null 2>&1; then
    pacman_run() { sudo pacman "$@" --noconfirm --ask 4; }
fi

echo "==> Graphics drivers"

# 1. lspci, to name the GPUs
if ! command -v lspci >/dev/null 2>&1; then
    echo "==> Installing pciutils (GPU detection)..."
    if [ "$DRY_RUN" = true ]; then
        echo "==> [Dry-run] would install pciutils"
    else
        pacman_run -S --needed pciutils
    fi
fi

# 2. [multilib] in pacman.conf: the 32-bit drivers (gaming)
PACMAN_CONF="${PACMAN_CONF:-/etc/pacman.conf}"
if [ "$GAMING" = true ] && ! grep -q "^\[multilib\]" "$PACMAN_CONF"; then
    if [ "$DRY_RUN" = true ]; then
        echo "==> [Dry-run] would enable [multilib] in $PACMAN_CONF"
    else
        echo "==> Enabling [multilib] in $PACMAN_CONF..."
        sudo sed -i '/^#\[multilib\]$/,/^#Include/ s/^#//' "$PACMAN_CONF"
        if ! grep -q "^\[multilib\]" "$PACMAN_CONF"; then
            echo "==> $PACMAN_CONF has no [multilib] section; 32-bit drivers (Steam) are left out." >&2
        else
            pacman_run -Syu --needed
        fi
    fi
fi
MULTILIB=false
[ "$GAMING" = true ] && grep -q "^\[multilib\]" "$PACMAN_CONF" && MULTILIB=true

# 3. the GPUs
GPU_OUTPUT=""
if command -v lspci >/dev/null 2>&1; then
    GPU_OUTPUT=$(lspci -nn | grep -iE 'vga|3d controller|display controller' 2>/dev/null || true)
fi

SYS_DRM_VENDORS=""
NVIDIA_PCI_IDS=""
for card in /sys/class/drm/card*/device; do
    if [ -f "$card/vendor" ]; then
        v=$(cat "$card/vendor" 2>/dev/null || true)
        SYS_DRM_VENDORS="$SYS_DRM_VENDORS $v"
        if [ "${v,,}" = "0x10de" ] && [ -f "$card/device" ]; then
            d=$(cat "$card/device" 2>/dev/null || true)
            d="${d#0x}"
            d="${d#0X}"
            [ -n "$d" ] && NVIDIA_PCI_IDS="$NVIDIA_PCI_IDS $d"
        fi
    fi
done
if [ -n "$GPU_OUTPUT" ]; then
    while IFS= read -r id; do
        [ -n "$id" ] && NVIDIA_PCI_IDS="$NVIDIA_PCI_IDS $id"
    done < <(printf '%s\n' "$GPU_OUTPUT" | grep -ioE '\[10de:[0-9a-f]{4}\]' | sed -E 's/.*:([0-9a-fA-F]{4})\].*/\1/' || true)
fi

DETECTED_AMD=false
DETECTED_INTEL=false
DETECTED_NVIDIA=false
DETECTED_VM=false

if echo "$GPU_OUTPUT" | grep -iqE '\b(amd|ati|radeon)\b|\[1002:' || echo "$SYS_DRM_VENDORS" | grep -iqE '\b0x1002\b'; then
    DETECTED_AMD=true
fi

if echo "$GPU_OUTPUT" | grep -iqE '\bintel\b|\[8086:' || echo "$SYS_DRM_VENDORS" | grep -iqE '\b0x8086\b'; then
    DETECTED_INTEL=true
fi

if echo "$GPU_OUTPUT" | grep -iqE '\bnvidia\b|\[10de:' || echo "$SYS_DRM_VENDORS" | grep -iqE '\b0x10de\b'; then
    DETECTED_NVIDIA=true
fi

if echo "$GPU_OUTPUT" | grep -iqE '\b(virtio|vmware|virtualbox|qemu)\b|\[(1af4|15ad|80ee|1b36):' || \
   echo "$SYS_DRM_VENDORS" | grep -iqE '\b(0x1af4|0x15ad|0x80ee|0x1b36)\b'; then
    DETECTED_VM=true
fi

TARGET_PKGS=()

# Wayland, Xwayland, Mesa and Vulkan loaders
TARGET_PKGS+=(
    mesa
    lib32-mesa
    vulkan-icd-loader
    lib32-vulkan-icd-loader
    xorg-xwayland
    xwayland-satellite
)

if [ "$DETECTED_AMD" = true ]; then
    echo "    Found: AMD GPU"
    TARGET_PKGS+=(vulkan-radeon lib32-vulkan-radeon)
fi

if [ "$DETECTED_INTEL" = true ]; then
    echo "    Found: Intel GPU"
    TARGET_PKGS+=(vulkan-intel lib32-vulkan-intel intel-media-driver)
fi

NVIDIA_NOTE=""
if [ "$DETECTED_NVIDIA" = true ]; then
    echo "    Found: NVIDIA GPU"
    TARGET_PKGS+=(nvidia-utils lib32-nvidia-utils egl-wayland libva-nvidia-driver)
    # the kernel driver: nvidia-utils is only its user-space half. The open modules (the only
    # ones in Arch's repositories now) need a Turing card or newer (PCI device id >= 0x1e00:
    # GTX 16xx, RTX 20xx+); an older card needs a legacy driver from the AUR, and nouveau drives
    # it until then. PCI device ids work even when pci.ids is too old to name a new card.
    if ! pacman -Qq 2>/dev/null | grep -qE '^nvidia(-open)?(-dkms|-lts)?$|^nvidia-[0-9]+xx-dkms$'; then
        NVIDIA_OPEN_SUPPORTED=false
        for dev in $NVIDIA_PCI_IDS; do
            if [[ "$dev" =~ ^[0-9a-fA-F]+$ ]] && [ "$((16#$dev))" -ge "$((16#1e00))" ]; then
                NVIDIA_OPEN_SUPPORTED=true
                break
            fi
        done
        if [ -z "$NVIDIA_PCI_IDS" ] && echo "$GPU_OUTPUT" | grep -qE '\b(TU|GA|GH|AD|GB)[0-9]{3}'; then
            NVIDIA_OPEN_SUPPORTED=true
        fi
        if [ "$NVIDIA_OPEN_SUPPORTED" = true ]; then
            TARGET_PKGS+=(nvidia-open-dkms)
            # dkms builds it for every installed kernel: each needs its headers
            for k in $(pacman -Qq 2>/dev/null | grep -E '^linux(-[a-z0-9-]+)?$' | grep -vE '^linux-(headers|docs|firmware|api-headers|tools)|-(headers|docs|firmware|tools)$' || true); do
                case "$k" in
                    linux|linux-lts|linux-zen|linux-hardened|linux-rt|linux-rt-lts)
                        TARGET_PKGS+=("$k-headers")
                        ;;
                    *)
                        if pacman -Qq "$k-headers" >/dev/null 2>&1 || pacman -Si "$k-headers" >/dev/null 2>&1; then
                            TARGET_PKGS+=("$k-headers")
                        fi
                        ;;
                esac
            done
        else
            # nouveau needs none of the NVIDIA driver's packages (exact names, not substrings);
            # add vulkan-nouveau so Vulkan/Steam does not pull lib32-nvidia-utils (which blacklists nouveau)
            KEEP=()
            for pkg in "${TARGET_PKGS[@]}"; do
                case "$pkg" in
                    nvidia-utils | lib32-nvidia-utils | libva-nvidia-driver) ;;
                    *) KEEP+=("$pkg") ;;
                esac
            done
            TARGET_PKGS=("${KEEP[@]}" vulkan-nouveau lib32-vulkan-nouveau)
            NVIDIA_NOTE="This NVIDIA card is older than Turing: Arch's driver no longer supports it. It runs on nouveau (slow, no reclocking); for full speed install a legacy driver from the AUR (e.g. nvidia-580xx-dkms)."
        fi
    fi
    # hybrid graphics (integrated AMD/Intel + discrete NVIDIA): prime-run offloads apps to NVIDIA
    if [ -z "$NVIDIA_NOTE" ] && { [ "$DETECTED_AMD" = true ] || [ "$DETECTED_INTEL" = true ]; }; then
        TARGET_PKGS+=(nvidia-prime)
    fi
fi

if [ "$DETECTED_VM" = true ]; then
    echo "    Found: virtual machine GPU"
    TARGET_PKGS+=(vulkan-virtio lib32-vulkan-virtio vulkan-swrast lib32-vulkan-swrast)
fi

if [ "$DETECTED_AMD" = false ] && [ "$DETECTED_INTEL" = false ] && [ "$DETECTED_NVIDIA" = false ] && [ "$DETECTED_VM" = false ]; then
    echo "    No known GPU found: using software Vulkan (vulkan-swrast)"
    TARGET_PKGS+=(vulkan-swrast lib32-vulkan-swrast)
fi

# the ones not installed yet (32-bit ones only for gaming, with multilib)
MISSING=()
for pkg in "${TARGET_PKGS[@]}"; do
    [ -z "$pkg" ] && continue
    case "$pkg" in lib32-*) [ "$MULTILIB" = true ] || continue ;; esac
    if ! pacman -Qi "$pkg" >/dev/null 2>&1; then
        MISSING+=("$pkg")
    fi
done

if [ ${#MISSING[@]} -gt 0 ]; then
    echo "==> Installing: ${MISSING[*]}"
    if [ "$DRY_RUN" = true ]; then
        echo "==> [Dry-run] would run: sudo pacman -S --needed --noconfirm ${MISSING[*]}"
    else
        pacman_run -S --needed "${MISSING[@]}"
    fi
else
    echo "==> Drivers already installed"
fi

# NVIDIA: the compositor needs the driver's kernel modesetting (nvidia_drm modeset=1); current
# drivers turn it on, an older setup may not
if [ "$DETECTED_NVIDIA" = true ] && [ -z "$NVIDIA_NOTE" ] \
    && ! grep -rqs 'nvidia.drm.*modeset=1' /etc/modprobe.d /usr/lib/modprobe.d \
    && ! grep -qs 'nvidia.drm.modeset=1' /proc/cmdline; then
    if [ "$DRY_RUN" = true ]; then
        echo "==> [Dry-run] would turn on NVIDIA kernel modesetting (/etc/modprobe.d/infynitae-nvidia.conf)"
    else
        echo "options nvidia_drm modeset=1 fbdev=1" | sudo tee /etc/modprobe.d/infynitae-nvidia.conf >/dev/null
        echo "==> NVIDIA kernel modesetting turned on (applies after a reboot)"
    fi
fi
# NVIDIA: keep video memory across sleep/wake so Wayland surfaces do not come back black
if [ "$DETECTED_NVIDIA" = true ] && [ -z "$NVIDIA_NOTE" ] \
    && ! grep -rqs 'NVreg_PreserveVideoMemoryAllocations=1' /etc/modprobe.d /usr/lib/modprobe.d \
    && ! grep -qs 'NVreg_PreserveVideoMemoryAllocations=1' /proc/cmdline; then
    if [ "$DRY_RUN" = true ]; then
        echo "==> [Dry-run] would preserve NVIDIA video memory across sleep (/etc/modprobe.d/infynitae-nvidia-sleep.conf)"
    else
        echo "options nvidia NVreg_PreserveVideoMemoryAllocations=1" | sudo tee /etc/modprobe.d/infynitae-nvidia-sleep.conf >/dev/null
        sudo systemctl enable nvidia-suspend.service nvidia-hibernate.service nvidia-resume.service >/dev/null 2>&1 || true
        echo "==> NVIDIA sleep memory preservation turned on (applies after a reboot)"
    fi
fi
if [ -n "$NVIDIA_NOTE" ]; then
    echo "==> Note: $NVIDIA_NOTE"
fi
