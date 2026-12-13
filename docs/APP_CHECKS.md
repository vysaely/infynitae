# Infynitae app compatibility checks

Verification matrix for desktop apps running on Infynitae in the test VM (native and Flatpak where
both exist). Failures caused by Infynitae (compositor, portal, defaults, MIME types, session
environment) are fixed with a regression test first. Bugs inside an app itself are noted without
adding app-specific hacks.

## Check definitions

Each app is checked on the applicable items from this list:

1. **Opens**: launches cleanly from the session environment (`live/env.sh`) with no protocol error
   or crash and maps a window.
2. **Size and scale**: opens wholly on screen at a usable size at scale 1.0 and scales cleanly at
   fractional/HiDPI scale (1.5 / 2.0) without clipping or mismatched input coordinates.
3. **Theme**: follows `COLOR_SCHEME` (`prefer-dark` / `prefer-light`), accent colour, fonts and
   icons through `org.freedesktop.portal.Settings` and `live/settings.sh` (GTK 3/4, Qt 6, Firefox).
4. **Open/save dialogs**: Open and Save dialogs route through `org.freedesktop.portal.FileChooser`
   to `infynitae-files --portal` and return/write the chosen file.
5. **`xdg-open`**: opening HTTP/HTTPS links and local files launches the configured default app
   without blocking.
6. **Drag and drop**: `wl_data_device` drag-and-drop works within the app and between apps (or X11
   bridge where Xwayland).
7. **Copy/paste**: copying and pasting works both ways between the app and other Wayland/X11 apps,
   and copied data still pastes after the app closes (`CLIPBOARD_PERSIST`).
8. **Notifications**: desktop notifications reach the edge notification server (directly or via
   `org.freedesktop.portal.Notification`).
9. **Tray icon**: apps that provide a tray icon register with `org.kde.StatusNotifierWatcher` in
   the edge and expose their menu/activation.
10. **Fullscreen and video**: entering and leaving fullscreen (`F11` / app fullscreen /
    `Super+Shift+Enter`) resizes cleanly; video playback renders frames without protocol errors.
11. **Screen sharing (`getDisplayMedia`)**: browser WebRTC screen sharing opens the ScreenCast
    portal (`infynitae-portal`), receives a PipeWire stream, and renders live video frames.
12. **Camera and mic prompts**: browser/app media access enumerates virtual audio input
    (PipeWire/ALSA) and virtual camera (`vivid` V4L2 where available) and grants access on prompt.
13. **Downloads / open folder**: "Show in folder" / "Open containing folder" calls
    `org.freedesktop.FileManager1` (or `xdg-open` on `inode/directory`) and opens the configured
    file manager (`infynitae-files` by default).
14. **Keyboard layouts and IME**: switching `XKB_DEFAULT_LAYOUT` (e.g. `us` to `de`) changes typed
    characters inside the app; `text-input-v3` / IME events are accepted without protocol error.
15. **Middle-click paste**: selecting text and middle-clicking pastes from primary selection
    (`zwp_primary_selection_v1` / X11 PRIMARY).

## App matrix

Apps covered (native Arch package and Flathub Flatpak where both exist):

| App | Packaging | Scope of checks |
| :--- | :--- | :--- |
| Firefox | Native (`firefox`), Flatpak (`org.mozilla.firefox`) | 1-8, 10-15 |
| Chromium | Native (`chromium`), Flatpak (`org.chromium.Chromium`) | 1-8, 10-15 |
| Brave (Chromium-based) | Flatpak (`com.brave.Browser`) | 1-8, 10-15 |
| Electron app (VS Code / Discord) | Native (`code` or `discord`), Flatpak (`com.visualstudio.code` or `com.discordapp.Discord`) | 1-9, 13-15 |
| Thunar | Native (`thunar`; no official Flatpak) | 1-7, 13-15 |
| Nautilus | Native (`nautilus`; no official Flatpak) | 1-7, 13-15 |
| Dolphin | Native (`dolphin`; no official Flatpak) | 1-7, 13-15 |
| LibreOffice | Native (`libreoffice-fresh`), Flatpak (`org.libreoffice.LibreOffice`) | 1-7, 10, 14-15 |
| mpv / VLC | Native (`mpv`, `vlc`), Flatpak (`io.mpv.Mpv`, `org.videolan.VLC`) | 1-7, 9 (VLC), 10, 14 |
| GIMP | Native (`gimp`), Flatpak (`org.gimp.GIMP`) | 1-7, 14-15 |
| Steam | Native (`steam`, needs multilib/`--gaming`), Flatpak (`com.valvesoftware.Steam`) | 1-3, 5, 7, 9, 13, 14 |
| OBS Studio | Native (`obs-studio`), Flatpak (`com.obsproject.Studio`) | 1-4, 7, 9, 11 (PipeWire capture), 12, 14 |
| GTK4 / libadwaita app | Native (`gnome-text-editor`), Flatpak (`org.gnome.TextEditor`) | 1-7, 14-15 |
| Qt6 app | Native (`kate`), Flatpak (`org.kde.kate`) | 1-7, 14-15 |
| X11-only app via Xwayland | Native (`xterm`, `xclip` / X11-forced GTK3) | 1-2, 6-7, 14-15 |

## VM test results

Run of 2026-12-12 with `tools/vm-app-checks` on a fresh install of this tree. A failed check is not
yet proof of a fault in Infynitae: several depend on the app's own dialogs or on the test page.

| Batches | Passed | Failed |
| :--- | ---: | ---: |
| Six native batches | 86 | 8 |
| `flatpak-browsers` | 27 | 22 |
| `flatpak-apps` | 38 | 6 |

Open after that run:

- **Firefox Flatpak**: the page checks (keyboard layout, video, Open dialog, screen sharing, media
  devices, download, clipboard) failed; the copied text was Firefox's own Terms of Use page, so the
  first-run page covered the test page. Not retested without it.
- **Chromium and Brave Flatpak**: screen sharing ended with "Permission denied by user"; downloads
  did not appear in `~/Downloads`; middle-click paste typed nothing new. Brave also failed copy,
  paste and drag and drop. Causes not established. Their Open dialogs do use `infynitae-files`.
- **GIMP, LibreOffice and VS Code**: the Open dialog is not the portal's.
- **VLC Flatpak**: fullscreen was not entered. **Kate Flatpak**: the copy and paste check failed.
- **Steam Flatpak**: did not open; its `org.freedesktop.Platform` 26.08 runtime was not installed.

## Needs real hardware

The following app behaviours depend on physical GPU, audio/camera hardware, or vendor runtimes that
cannot be verified under software rendering (`virtio-vga`) in the VM:

- **Hardware-accelerated video decode/encode**: VA-API / NVDEC in Firefox, Chromium, Brave, mpv,
  VLC; VA-API / NVENC encoding in OBS Studio.
- **3D games and Steam/Proton**: Vulkan/OpenGL/DXVK rendering, direct scanout, tearing, VRR,
  pointer lock/confinement under real mouse movement, and `gamemode` CPU governor switching.
- **WebGL / GPU-composited browser and Electron smoothness**: frame pacing and GPU memory use in
  Firefox, Chromium, Brave, VS Code, Discord, and OBS canvas preview.
- **Physical camera and microphone hardware**: real USB/built-in UVC webcams, PipeWire echo
  cancellation, Bluetooth HFP/HSP headsets, and hardware mute switches.
- **DRM media and real account flows**: Widevine playback in browsers, Steam login/game launch,
  Discord voice/screen-share with remote peers.
