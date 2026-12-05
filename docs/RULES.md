# Rules for settings and features (proposal, not yet adopted)

Written from `docs/reviews/2026-12-05-rework-audit.md`; ids in brackets are its findings.

## Settings

1. A new setting lands in one change with: its line and comment in `config/config` (what it does,
   default, options, when it applies), the code that reads it, a test that sets it and checks the
   effect, and either a Settings card or an entry in `FILE_ONLY`. [34 settings have no test naming them]
2. The comment says what happens in the shipped config. A setting that only acts when another is
   empty says so. [`BORDER_ACTIVE`, `IDLE_SLEEP_TIMEOUT_MIN`]
3. The default is the same in every reader and equals the one in `config/config`. [B3, B6, B9]
4. The last line for a key wins, `export` and both quote styles are accepted, and removing a line
   restores the default. [B4, B7, B10, B11]
5. A script that uses a setting loads it through `live/config.sh` itself. It does not expect the
   variable in its environment. [B1, B8]
6. Settings are written only through `live/settings.sh set`. [U4, B8]
7. A rename goes through `live/config-renames`, and every reader switches in the same change. No
   reader keeps its own fallback to the old name. [B2, `CONTROL_MODULES`]

## Dropping a feature

8. One change removes the code, the setting and its comment, the Settings card or `FILE_ONLY` entry,
   the tests that only covered it and the documents that describe it, and retires the key in
   `live/config-renames`. [`SWITCH_LOOK`, `CONTROL_MODULES`, `EDGE_IMPL`]
9. A decision to drop something is recorded in `docs/DECISIONS.md` with who decided. [`SWITCH_LOOK`]

## One way per job

10. One reader per language for the config, one yes/no word list, one `notify` and one `log` for
    shell scripts, one source for default colours. A second copy needs a test that compares the two.
    [U1 to U8, U12, U13]

## Tests and documents

11. Every `tools/test-*` runs in CI, or its first lines say why not. [C1, B14]
12. An `#[ignore]` for a known bug names where the bug is tracked. The fix removes the `ignore` in
    the same change. [B2 to B12]
13. A review or audit file lists a state per finding. When all are closed it moves to
    `docs/archive/`. [L3, L4, L5]
14. A document that says CI checks something names a step that exists. [B14]
