# infynitae-keyring

The keyring for the Infynitae desktop: keeps passwords and other secrets for apps (browsers, Mael, Discord, ...)
through the standard Secret Service interface (org.freedesktop.secrets), so apps use it as they would
gnome-keyring.

Stage 1 is built and tested, not yet used on the desktop (docs/DESIGN.md: what it does, its limits):
- Secrets encrypted at rest (a key from the owner's password with Argon2id; the contents with XChaCha20-Poly1305,
  from reviewed libraries, nothing invented).
- Unlocked in the desktop's own prompt or by the lock screen's password; locked on demand and with the screen.
- Asks before one app uses a password another app saved (allow once, always, or deny).
- Imports everything from gnome-keyring (`infynitae-keyring import`).
- Tested against `secret-tool`, libsecret and a real gnome-keyring on a private bus (`tests/bus.sh`,
  `tests/import.sh`).

Reviewed (docs/REVIEW-2026-11-11.md, all findings fixed). Switching from gnome-keyring: `tools/switch.sh` (asks for
your login password; copies every password over; gnome-keyring's file is left as it was), then one line in
/etc/pam.d/infynitae that the script prints; `tools/switch-back.sh` undoes it. Both were run in the test VM.

    cargo build --release && tests/bus.sh && tests/import.sh
