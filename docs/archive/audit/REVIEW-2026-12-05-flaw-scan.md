# Infynitae review: flaw scan (security, robustness, dependencies)

Read-only scan of `~/infynitae` at main `b6527ef`; nothing was built or run, and no file was
changed except this one. Two limits on method, stated plainly:

- No build, test or clippy run: the project rule pauses the AI lab before any cargo build, and
  the lab's Stage 5 run is holding this machine, so building was not an option. Everything below
  is from reading code, plus one read-only tool that needs no build: `cargo audit`.
- Five parallel reviewers were started for separate areas; all five stopped on a usage limit
  ("free usage limit reached"), so this is a single-reviewer scan: full reads of the security
  paths, targeted greps elsewhere. Line numbers are exact as of `b6527ef`.

## Headline

**No critical or high-severity flaw was found.** The security model is sound and honestly
documented; the shell socket, the journal, clipboard history, the portal consent path and the
installer all hold up. The real findings are one robustness theme (lock poisoning), a few
low-severity limits worth tightening, and dependency watch items. Ordered by importance:

## Findings

### 1. Medium — one panic can poison a lock, and the next grab crashes the compositor too

In production code the adapter and DRM backend grab shared locks with `.lock().unwrap()` in
roughly forty places: screencopy and image-copy frame lists (`screencopy.rs:199-256`,
`image_copy.rs:150-429`), gamma and output power (`gamma.rs:148-273`, `output_power.rs:72`),
the output-management and virtual-input handler state (`output_management.rs:649,755`,
`virtual_input.rs:390,495`), child-process ownership (`ownership.rs:52-189`), the DRM screen
maps (`backend-drm/src/lib.rs:363-1426`).

Rust poisons a `Mutex` when a thread panics while holding it. After that, every later
`.lock().unwrap()` panics as well — so one bug anywhere becomes a compositor crash, and the
crash then repeats until restart. The codebase already knows the gentler pattern and uses it in
two places: the journal writer returns quietly when its lock is poisoned (`journal.rs`, `write`),
and the trust policy's `set` does the same (`trust.rs`, `SharedPolicy::set`). The forty other
sites do not.

Fix: one small helper (`fn lock<T>(m: &Mutex<T>) -> MutexGuard<T>` returning
`m.lock().unwrap_or_else(|e| e.into_inner())`) and a seeded test: panic while holding a lock,
then confirm the next grab still works. This is mechanical and the risk it removes is real.

### 2. Medium (process, not code) — the vendored Smithay is past the project's own patch budget

`vendor/smithay-0.7.0` carries eight patches, 830 lines added (`patches/README.md`). The
project's own line — about ten patches or 600 lines, then move to a newer Smithay — is past on
line count. Until a release after 0.7.0 exists, every upstream security fix has to be backported
by hand as patch nine, ten, eleven. The big one, async page flips for tearing (P2, +497 lines),
is not on upstream `master` at all.

This is not a flaw in today's code — the patches are pinned by hash and each is documented — but
it is the main long-term supply-chain risk in the project. The plan in `patches/README.md`
(send P7/P8/P3+P4, open an issue on P2) is the right one; it is worth actually sending them.

### 3. Low — a refused app can make the compositor re-scan the filesystem on every attempt

`SharedPolicy::allows_identity` (`crates/infynitae-wayland/src/trust.rs`, around line 413): when
a native program is refused a power but its *name* is on the list, the policy is re-resolved
from scratch — every `PATH` directory statted — and replaced. That exists so an updated helper
(new file, new inode) is recognised without a restart. But re-resolution also runs when nothing
changed (the code checks `fresh == current` only *after* resolving). A native app looping on a
refused global — it can only loop on globals it can see, so this means an app the lists name —
costs the compositor thread a filesystem scan per attempt.

Fix: re-resolve at most once per second, or only when the named files' paths have newer mtimes
than the last resolution.

### 4. Low, and only in one configuration — a native app can impersonate a sandboxed app id

Any native (unsandboxed) client may bind `security-context-v1` and create listeners claiming
any sandbox engine and app id (`trust.rs`, `unsandboxed`; `session.rs`, the sandbox listener
serving). Connections through such a listener are then treated as that sandboxed app.

Why this is low: a native app already runs with the user's rights, so impersonation gains it
nothing it did not have. It only matters in the configuration where the owner has removed
`native` from an `ALLOW_*` list and trusts specific sandboxed app ids instead — there, a hostile
native app could claim that id. The docs' own threat model (`docs/SECURITY.md`) already says
the lists are a guard against surprises for native apps, not against attacks. Worth one sentence
in `SECURITY.md` so nobody reads the lists as stronger than they are.

### 5. Low — capture requests deferred on a still screen have no bound

`Screencopy::defer` (`crates/infynitae-wayland/src/screencopy.rs:199`) moves frames whose screen
did not change into `waiting`, which is drained only when that output redraws
(`wake_waiting`). On a static screen nothing redraws, so a capturing client creating frame after
frame grows `waiting` without limit until it disconnects (then `forget` cleans up). Each entry
is small and the client is same-user, hence low; a cap that fails frames beyond, say, 64 waiting
is cheap insurance against a buggy screenshot tool leaking quietly.

### 6. Low — `crash.log` is world-readable and grows without limit

The panic hook (`crates/infynitae/src/main.rs`, `run`) appends every crash, with backtrace, to
`~/.local/state/infynitae/crash.log`, created with default permissions. Under a typical umask
that is 0644: any local user can read panic messages, which can contain window titles and paths.
The journal right beside it is 0600 and capped; this file is neither. Fix: create it 0600 and
rotate like the journal.

### 7. Low — dependency warnings to clear while they are cheap

`cargo audit` over the main lock and the six shipped helper locks (`live/edge-apps`, `files`,
`health`, `sandbox-socket`, `shot-rs`, `winapp`): **no vulnerabilities anywhere.** Four warnings:

- `tokio 1.53.2` — RUSTSEC-2026-0386, `AsyncFd` constructors unsound (I/O safety). It reaches
  the lock through `wasm-bindgen-futures`; nothing in the tree uses `AsyncFd` (grep: no hits).
  `cargo update -p tokio` clears it (fixed in 1.53.3).
- `cgmath 0.18.0` — unmaintained, and RUSTSEC-2026-0197 (`swap_columns` UB for identical
  indices). Nothing calls `swap_columns`; it arrives with the vendored Smithay. Nothing to do
  but watch — it is one more reason for finding 2.
- `paste 1.0.15` — unmaintained. Build-time only in practice.
- `chrono 0.4.45` — unmaintained (edge-apps and files locks).

The CI "Advisories" job already runs nightly across all locks with a dated, read ignore list;
these warnings do not fail it, which matches the job's stated policy.

### 8. Low — two panic paths a client can walk towards, both probably unreachable today

- `handlers.rs:934`: after a popup grab succeeds, `seat.get_keyboard().unwrap()`. The seat gets
  its keyboard at session setup, before clients connect, so this should never fire; but it is a
  panic armed by a client event. `let Some(kb) = ... else { grab.ungrab(...); return }` removes
  the question.
- `pointer.rs:1583`: `target.expect("focus comes from target")` in the tablet path. Reading the
  code, `focus(target)` returning a surface implies `target` was `Some`, so this holds — but it
  rests on that implication staying true. Same one-line treatment.

For balance, three neighbouring unwraps that look alarming and are safe: `fitted.rs:126`
(the removed value must be `Some` for the branch to be entered), `capture.rs:349` in the DRM
backend (the texture was just created or already existed), and the `NonZeroU64` expects in
`registry.rs:21` / `stage.rs:335` (they fire only after 2^64 allocations).

### 9. Low / by design — the config file is shell code

`live/config.sh` sources `~/.config/infynitae/config` directly. When the file does not parse,
it falls back to evaluating line by line the lines that pass `sh -n` — and `sh -n` accepts
`FOO=$(...)`, which then runs. This is safe only because the config is the owner's own file and
every writer into it quotes values (the settings script was fixed for exactly this, with tests).
Recording the rule where future writers will see it — "values written into the config must be
single-quoted shell literals, never interpolated raw" — is the whole fix needed.

### 10. Informational — recorder socket, credential fallback, password length

- The replay recorder's socket grants the Capture capability to whoever connects, checked
  before identity (`trust.rs`, `allows`). The socket sits in a 0700 directory with a 0600 file,
  so this is same-user only — the same trust statement the shell socket makes. Fine; noted
  because it is the one place a *connection path*, not a file identity, grants a power.
- If `get_credentials` ever fails at connect (`session.rs:359`), the client is recorded as
  native with no executable. With the shipped default lists (`native` present) it then has the
  native powers without being identified. Credential reads on a unix socket do not fail in
  practice; noted for completeness.
- The lock screen caps passwords at 256 bytes (`live/lock/infynitae-lock.c:40`): a longer
  passphrase is silently truncated to its first ~254 characters. Consistent on both sides, so
  no lockout — just a weaker secret than the owner may think they have.

### 11. Informational — fuzzing covers the parsers, not the state machine

`fuzz/fuzz_targets` has three targets (clipboard entry, config line, IPC request) — the right
places for untrusted text. The core state machine, which takes client-driven sizes and input
events, has no fuzz target; its protection is the seeded-control test suite instead, which is
strong. A core fuzzer would be a later addition, not a gap to fix now.

### 12. Informational — CI pins actions by tag

Workflow actions use mutable tags (`actions/checkout@v4`); the downloaded cargo-audit and
cargo-machete binaries are SHA256-pinned, and the workflow's permissions are `contents: read`.
Pinning actions by commit SHA would close the one unpinned input.

## What is solid

Checked and holding, briefly:

- **Core purity.** `infynitae-core` forbids unsafe; the 18 production unsafe sites in the
  adapter/backends are inventoried with reasoning per site and machine-checked by
  `tools/verify-architecture`. Production `unwrap`/`expect` in core are a handful of stated
  invariants; the hundreds counted elsewhere are in test files.
- **Trust model.** Sandbox identity comes from the security-context listener, never from the
  app; native identity is the real executable file (device+inode from `/proc/<pid>/exe`, pid
  from `SO_PEERCRED`), never a reported name. The recorder exception and the same-user
  statement are documented where they are made.
- **Shell socket.** 0700 directory, 0600 socket, peer-uid admission, 64 KiB line cap, JSON
  depth cap, bounded outbox (a slow shell is disconnected, never blocks the compositor),
  64-connection cap.
- **Journal and clipboard.** Journal file 0600, 1 MiB rotation, fields escaped so a hostile
  window title cannot forge a line. Clipboard history is memory-only, capped at 300 entries /
  64 MiB, and password-manager-marked copies are never read.
- **Shell quoting in the edge.** Values reach `sh -c` through a single-quote helper, and the
  tests prove it: clipboard and Wi-Fi join tests feed `;`, `$(...)` and newlines and assert
  nothing executed (`live/edge-apps/src/cards/clipboard.rs` test near line 900,
  `cards/settings.rs` `join_command` test).
- **Portal consent.** Only the bus owner of `org.freedesktop.portal.Desktop` may call the
  backend (`live/portal/remote-desktop.c:1343`, checks the real unique name); the app id is
  passed to the ask script as an argument after `--`, never as shell text; "always" is
  remembered only for sandbox ids, one per line, newline rejected.
- **Privilege boundaries.** The polkit rules are narrow (exact program `/usr/local/lib/infynitae-disk-fix`
  with no arguments, `local`+`active`; RustDesk restart limited to unit+verb). The disk-fix
  script itself uses fixed paths and an flock. XWayland displays are reserved without takeover,
  the cookie is 0600, and the satellite runs under `setpriv --no-new-privs` when available.
- **Install and update.** `build-satellite.sh` pins the commit, verifies `HEAD`, applies the
  patch, and keeps the previous binary. `update.sh` resets the checkout to the pre-update head
  when the new scripts fail. `curl | bash` install is over TLS from the project's own repo and
  says so in its header.
- **Config renames** are validated to `[A-Z0-9_]` before the one `eval` that uses them
  (`live/config.sh`).
- **Dependencies in CI.** Nightly `cargo-audit` across every shipped lock, downloaded tools
  checksum-pinned, workflow permissions read-only.

## Suggested order

1. The lock-poison helper (finding 1) — mechanical, removes the crash-cascade class.
2. `cargo update -p tokio` in the main lock (finding 7).
3. Throttle trust re-resolution (finding 3); cap screencopy `waiting` (finding 5);
   `crash.log` to 0600 with rotation (finding 6); the two `let Some` cleanups (finding 8).
4. One sentence in `docs/SECURITY.md` on sandbox-id impersonation (finding 4), and the
   config-quoting rule written down (finding 9).
5. Send the ready Smithay patches upstream when there is a quiet hour (finding 2).
