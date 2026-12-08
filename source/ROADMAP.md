# Roadmap

## Phase 1C status — PARTIAL, source candidate

Phase 1B: 134 passed, 0 failed, 6 ignored in both local Windows profiles; 72 AutoStart and 16 package assertions in both PowerShell versions; 16 PASS, 4 SKIP. Phase 1C: supervised Watcher restart, parent creation identity, owner cleanup barrier, bounded shutdown save drain, stale HWND show/destroy checks, resume refresh, single-instance guard and explicit interrupted-update recovery implemented in source. Local Windows compilation/test of Phase 1C and all native acceptance remain pending. The generic ThreadBound cannot guarantee cleanup after an owner disappears. Watcher bootstrap gap, legacy V3 migration, Windows tray AutoStart ownership, signed UIAccess, actual crash/sleep/resume and clean installation acceptance remain open. No production replacement or public release. See `docs/PHASE_1C_ACCEPTANCE.md`.

- [ ] Validate Phase 1C on Windows; inspect all new regression tests and package fixtures.
- [ ] S01/S04/S05: isolated signed crash/exit, HWND reuse, sleep/resume, Watcher restart and IPC tests.
- [ ] S02: controlled V3 migration plan and tray AutoStart ownership consistency; signed clean install/update/interruption/recovery/rollback tests.
- [ ] Phase 1 completion gate: review remaining lifecycle and recovery coverage; measure baseline actual startup/input/idle resources before Phase 2/3.


Status: source release candidate / public preview. Completed means implemented in the archived development sources, not certification on arbitrary machines.

## Implemented / реализовано
- [x] Native Aurora bar, vector renderer and hardware monitoring islands.
- [x] SMTC events, resource caches, partial redraw, reduced Tokio workers.
- [x] Rust sensor collector and AMD read-only SDK bridge.
- [x] Session tree snapshots, incremental restore, approximate match protection and manual history.
- [x] Consolidated source, public build scripts, bilingual README, unsigned Windows CI workflow.

## Phase 0 follow-up — local Windows validation passed; acceptance pending
- [ ] F01/R03/R04: local Windows regression suite passed; A05 late owner disappearance remains partial.
- [ ] F03/R08/R09: local Windows failure tests passed; full crash/durability acceptance remains pending.
- [ ] F02/R01/R02: cooperative installer mutex, conditional undo and post-commit start; validate registry and concurrent operations in VM (no CAS against arbitrary third-party writers).
- [ ] F04/R05–R07: local-exit maintenance, retry and admission policy; signed UIAccess/Watcher/crash acceptance pending; A07/A08/A18/A24 still require validation or further work.
- [ ] F05/R10: placement retry source fix; real Explorer/Terminal and physical layout acceptance pending.
- [ ] Phase 0.9: 127 passed, 0 failed, 6 ignored in both local profiles; hosted CI, security scans and signed UIAccess/VM acceptance remain. Gate C/D/E remain NO-GO.
- [ ] Phase 1A: 132 passed, 0 failed, 6 ignored per local Windows profile. Native acceptance pending. No deployment. Phase 1B+ and performance work depend on acceptance.

[Follow-up report](implementation/PHASE_0_FOLLOWUP_REPORT.md) · [Acceptance](docs/FOLLOWUP_ACCEPTANCE.md)

## Phase 1A — startup and input lifecycle (development only)
- [ ] S01 / A43: stop native bar independently, bound the bar-owner join, request native loop stop after a worker unwind, stop input listeners before desktop cleanup. Full ThreadBound, tray and Watcher crash lifecycle remain open.
- [ ] S04 / A06, A15, A35, A47, A48: register Windows listeners before enumeration; correct SHORT pressed bit and RAWINPUT size validation; rollback partial hook/RAWINPUT registration; refresh display topology after resume. Need native input, startup race and failure-injection acceptance. A47's dispatcher message handling was already corrected by A04.
- [ ] S03: explicit layout commands interrupt restore without overwriting the last good snapshot. Full app/identity/topology and physical-layout checks remain open.
- [ ] A2-01 (startup subset moved earlier): Aurora starts independently; failure does not abort the WM. Need slow-shell/headless/work-area geometry acceptance.
- [ ] Phase 1B: S01 Watcher identity/original effects and owner cleanup; S02 manifest-based install/update/rollback. Local tests passed; S05 signed/cross-session IPC admission and resync remain to be validated.

[Phase 1A report](implementation/PHASE_1A_REPORT.md) · [Acceptance](docs/PHASE_1A_ACCEPTANCE.md)


## P0 — public release gates / перед публичным стабильным релизом

- [ ] A03 PARTIAL. Authenticated Windows IPC v1 and isolated Windows x64 tests completed. Verify separate interactive users/logons, remote access, RDP, signed UIAccess, sleep/resume and Watcher recovery on a disposable desktop. [A03 report](implementation/PHASE_0_4_A03_REPORT.md)
- [x] Aurora AutoStart updates only its verified Run value; isolated regression tests preserve all foreign value names, types and data.
- [x] A02 focus-history traversal terminates and preserves order. Iterator and model navigation tests cover nested splits, floating windows, workspaces and monitor transitions.
- [x] A04 Win32 dispatcher queues tasks inside the process. Isolated Windows tests cover scoped cancellation, reentrancy, native delivery and owner-thread shutdown. A05 remains open for late thread-affine cleanup.
- [ ] A17 PARTIAL. Windows x64 workspace is green locally in debug and release, and lockfile validation is enabled. Confirm the first hosted Windows and security jobs. [A17 report](implementation/PHASE_0_6_A17_REPORT.md)
- [ ] Clean-machine install/uninstall and update tests, stock GlazeWM coexistence checks, Windows 11 UAC/UIAccess tests.
- [ ] Cold logon recovery, repeated restart, delayed/missing apps, multi-window duplicates, corrupted snapshots, non-admin/elevated terminals.
- [ ] Verify optional AMD collector across supported Ryzen generations; no conflicting writers or leaked scheduled tasks.
- [ ] Signed reproducible release or documented signing process; independent license and security review.

## P1 — recovery correctness / точность восстановления

- [ ] A09 PARTIAL. Snapshot protection and persistence verified with synthetic layout and Windows fixtures. Validate full restore with signed UIAccess and Explorer/Terminal on an isolated desktop. [A09 report](implementation/PHASE_0_5_A09_REPORT.md)
- [ ] Store stable Explorer folder identifiers and supported tab metadata; restore each window without title-only guesses.
- [ ] Terminal profile/CWD capture through a documented opt-in integration, not process-memory scraping; preserve user approval for elevation.
- [ ] Per-app launch adapters, cancellation and bounded retries; automated tree/geometry/focus assertions.
- [ ] Restore ordering and proportional geometry across DPI and monitor changes; snapshot version migration.

## P2 — portability and usability / переносимость
- [ ] Multi-monitor bars, DPI and narrower resolutions; configurable islands, theme, fonts and language.
- [ ] AMD/Intel GPU and non-Ryzen CPU sensors using supported interfaces, graceful missing-sensor UX.
- [ ] Improve tray menu handling and quick controls; real VPN integration only if a supported API exists.
- [ ] Setup wizard, documentation screenshots using synthetic data, portable release packaging and rollback.

## P3 — performance / производительность
- [ ] Repeatable A/B idle and interaction benchmark with CPU, frame latency, working set/private bytes, DWM and driver costs.
- [ ] Cold-logon startup tracing and recovery timing distribution (p50/p95); avoid polling regressions.
- [ ] Evaluate further reductions only when measurable; preserve smooth animations, correct layout and no extra VRAM burden.

No fixed deadlines or guaranteed performance claims. Reliability and safe installation take priority over further memory savings.
