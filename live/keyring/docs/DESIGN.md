# Design

## What it does

Apps (libsecret, browsers, Discord, Mael) keep passwords through the Secret Service, a standard set of D-Bus
calls on the session bus under the name `org.freedesktop.secrets`. This program answers those calls in place of
gnome-keyring. Source: `src/service.rs` (the calls), `src/store.rs` (the file), `src/dh.rs` (encryption on the bus).

## The file

One file, `~/.local/share/infynitae-keyring/login.keyring`, readable by the owner only (0600, folder 0700).

- A key is made from the password with Argon2id (64 MiB, 3 passes): about half a second per unlock, and as costly
  per guess for anyone trying passwords on a stolen copy.
- Everything that matters (secrets, labels, attributes) is one block encrypted with XChaCha20-Poly1305 under that
  key. Changing any byte of the file, encrypted or not, makes the unlock fail: the clear part is authenticated too.
- In clear: the Argon2 cost, salts, and one SHA-256 per attribute of each item. Apps search for their items before
  unlocking, so the search has to work while locked. Someone with the file sees how many items there are and which
  share an attribute value, and can confirm a guessed value (an app's name); not the values, the secrets or the
  labels. gnome-keyring keeps the same kind of hashes.
- Written to a temporary file, synced, then renamed over the old one: a crash leaves the old file or the new one.

## On the bus

- Sessions: `plain`, or `dh-ietf1024-sha256-aes128-cbc-pkcs7` (what libsecret asks for). The second keeps secrets
  unreadable to a bus monitor. The specification fixes the algorithm. A session serves only the app that opened it,
  and ends when that app leaves the bus.
- Unlock asks for the password with the edge's card (`infynitae-edge ask --secret`), three tries per prompt. The
  first unlock, when there is no file yet, asks for a new password twice and makes the file.
- Lock (`infynitae-keyring lock`, or an app's Lock call) forgets the key and the contents; they are zeroed in memory.
- Refused over the bus: deleting the whole keyring.
- The process turns off core dumps and ptrace by other processes of the owner (`PR_SET_DUMPABLE`).

## What is guarded, and the limits

1. Per app (done): each item keeps the program that saved it (`/proc/<pid>/exe` of its bus connection). Another
   program reading, changing, replacing or deleting it gets a card first: "Allow once" (that run of the program,
   cleared when the keyring locks), "Always allow" (kept in the file), "Deny" (left out of GetSecrets, refused elsewhere). Imported items have no
   saver, so the first program to use each one asks once. A program is told apart by its executable: firm for an
   app, coarse for scripts (all Python scripts are /usr/bin/python3); the file it runs must be the file at that
   path (same device and inode), else it counts as unknown and is always asked. A program on a FUSE filesystem is
   known by the SHA-256 of its file instead: an AppImage (the Epic Games launcher) mounts itself at a new random
   path every run, so "Always allow" kept under the path was asked again on every start. After an update of such
   an app its hash changes and the owner is asked once more. Labels and attributes are not guarded: apps need them
   to find their own items.
   The limit, plainly: this stops honest apps from reading each other's passwords unseen. It does not stop a
   hostile program of the same user, which can pose as another program (connect, then start the saver's program
   keeping the connection; or load code into it with LD_PRELOAD). A wall against that needs a sandbox identity
   (Flatpak) or another user id (review 2026-11-11, finding 2).
2. Unlocked by the lock screen's password too, and locked with the screen (stage 2, done): infynitae-lock writes
   `lock` to the control socket (`$XDG_RUNTIME_DIR/infynitae-keyring/control`, folder 0700, peers of another uid
   refused) when the screen locks, and the lock screen's PAM file hands the password back on unlock with one line:

       auth  optional  pam_exec.so expose_authtok quiet /usr/local/bin/infynitae-keyring pam-unlock

   The keyring checks it by opening the file with it, so this works only when the keyring's password is the login
   password; a wrong one changes nothing and the keyring asks in its own prompt later. A prompt open at that moment
   closes as unlocked. Not yet: unlocking at the first login of the day (the tty `login` runs before the service);
   until then the first app to need a secret asks once.
3. Switching from gnome-keyring: `infynitae-keyring init`, then `infynitae-keyring import` while gnome-keyring still
   runs (it reads every item of its unlocked collections over an encrypted session, keeping labels and attributes;
   an item whose attributes are here already is left out), then stop gnome-keyring and start this one. The two
   cannot both serve the bus name; this one does not take it from a running gnome-keyring unless given `--replace`.
   One process at a time writes the file (a lock on the folder): `import` refuses while the service runs.
4. One collection ("login", also the default alias); a request for a new collection gets "login".
5. Limits on what is stored (`store::limits`): 100,000 items, 64 attributes of at most 1 KiB each, labels of 4 KiB,
   secrets of 1 MiB, 32 MiB in all (each write re-encrypts it all). A request over one is refused (InvalidArgs), and every write checks that the
   new file reads back before it replaces the old one, so no request can leave a file that no longer opens.
6. A permission card unanswered for 60 s counts as Deny; property setters do not hold their object while a card
   waits, so a card left open holds up no other app. The control socket serves at most 4 requests at once. Per app
   at most 16 prompts and 64 sessions open (review 2026-11-11, second part).
   One password card at a time; a prompt is run or dismissed only by the app that asked for it, a session closed
   only by its app; prompts and sessions go when their app leaves the bus. A keyring opened slowly (Argon2) while
   it was opened another way is not installed over the newer one, and a new keyring is never made over a file.
7. Memory is not locked against swap (with a 64 MiB Argon2 the lock limit would be hit); a swapped page could hold a
   secret while unlocked. Encrypted or no swap avoids it.

## Tests

- `cargo test`: the file (wrong password, every byte checked, nothing in clear, odd files), the transfer encryption
  (the RFC prime, both sides agree, weak keys refused), the service state (search while locked, sessions per app,
  a failed write changes nothing).
- `tests/bus.sh` also covers stage 2: the control folder and socket permissions, the lock message infynitae-lock
  sends, pam-unlock with a right and a wrong password, and an open prompt closing when the lock screen unlocks.
  And per-app access: another program (Python through libsecret) is asked about secret-tool's item; dismiss, deny,
  allow once (ends with that run), always allow (kept across a restart), and refused overwrites and deletes.
  Always allow for a program run from a FUSE mount at a new path each run (`tests/fuse_one.py`, as an AppImage).
- `tests/bus.sh`: the real `secret-tool` and libsecret against the daemon on a private bus (`dbus-run-session`),
  with a script answering the prompts: make, store, lookup, lock, wrong password, dismiss, restart, replace, binary
  secrets, sessions of other apps, refusals, nothing secret in the file or the log. The desktop's keyring is never
  touched.
- `tests/import.sh`: a real gnome-keyring on a private bus with its own home holds three items; the import copies
  them (once: a second import adds nothing), and secret-tool reads them back through this keyring with the same
  labels and attributes.
