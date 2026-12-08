# Changelog — Aurora fork

## Phase 1C — lifecycle and interrupted update recovery (source candidate)

- Watcher: verify WM creation FILETIME in initial and replacement snapshots; supervise process exit with five bounded backoff retries, no periodic healthy-child poll. Start all three executables from the same package.
- Close input admission; report failed hook removal, retain failed handles for retry; release state and tray wrappers before owner barrier; cache cleanup result to avoid repeated restoration. Drain an accepted snapshot write for up to two seconds without starting another. Bound final worker join after the native pump has stopped.
- Retire window generation only on confirmed property removal; reject stale destroy and reconcile reused HWND on show and existing cleanup tick. Always refresh after automatic resume. Fix duplicate mutex handle leak and existence probe; retain guard through final worker exit.
- Explicit verified rollback of an interrupted update with missing destination. Add isolated filesystem and lifecycle regression cases, byte-level lock hash, validation and export scripts.
- Phase 1C code is not yet compiled/tested in Windows. Full owner-failure cleanup, Watcher bootstrap, V3 migration and real signed/VM acceptance remain open. See [report](implementation/PHASE_1C_REPORT.md).

## Phase 1B — recovery identity and package lifecycle (local Windows validation passed)

- Added generation-aware Watcher recovery and pre-management effect capture, IPC v2, bounded tray shutdown and manifest-owned package update/rollback. 134 passed, 0 failed, 6 ignored in debug and release; 72 AutoStart and 16 package assertions in PS5.1/7. Standard and unsigned UIAccess builds passed; VM acceptance pending. No automatic migration of the working V3.


## Unreleased
- Phase 1A development candidate: Aurora initializes without waiting on the WM state thread, with an existing-tick readiness notification, headless fallback, cancellation, and bounded owner join on exit. Display work area refreshes on readiness. No rendering style or sensor changes.
- Register Windows window/display listeners before initial enumeration; roll back partial WinEvent, keyboard and RAWINPUT registration; validate Win32 input sizes and SHORT pressed bit; refresh displays after a suspend/resume transition.
- Stop input listeners on the live owner before normal cleanup; preserve normal cleanup on mouse listener reconfiguration error; request native loop shutdown after an unwinding WM worker panic.
- Explicit layout changes cancel unfinished session restore, keeping the last known-good snapshot protected until manual confirmation.
- Prior Phase 0 follow-up Windows logs verified: 127 passed, 0 failed, 6 ignored per profile, 72 registry mock assertions, both release builds. Phase 1A subsequently passed 132 tests in each local Windows profile; native acceptance remains pending. See [Phase 1A report](implementation/PHASE_1A_REPORT.md).
- Phase 0 follow-up source candidate (not Windows-validated): removed unsound ThreadBound Clone, release wrapper fields after into_inner, expose explicit owner-side close, reuse scoped rendezvous on macOS.
- Preserve unreadable snapshots; sort both history naming generations numerically; prune only after a successful candidate commit; retain rejected bytes during manual repair.
- Serialize cooperating installer/uninstaller instances per user; never delete shared Run key; conditional rollback; start only after commit. Local user-approved maintenance replaces external exit automation.
- Retry lost IPC slots and Watcher subscriptions, bound ordinary subscriptions, attempt desktop cleanup before graceful receipt, retry only unplaced session slots. See [follow-up report](implementation/PHASE_0_FOLLOWUP_REPORT.md).
- Restored the complete Windows workspace suite. Added deterministic geometry and display tests, corrected parser examples and optional syntax, and added a debug/release CI matrix with hashed unsigned packages.
- Protected native session snapshots from title-only and ambiguous restores. Session v1 now records an optional per-window marker, validates fallback copies, and commits saves off the WM thread.

- Replaced the Windows command WebSocket with authenticated, session-scoped named pipes. IPC v1 preserves argument boundaries, limits requests and subscriptions, and blocks external shell execution. Watcher receives handle-only updates and checks its parent before recovery. [Client migration](docs/IPC_MIGRATION.md)
- Fixed AutoStart registry handling so it creates the per-user Run key only when absent and changes only an exact, verified Aurora command value.
- Added isolated PowerShell regression coverage for foreign values, conflicts, idempotence, rollback, access errors and Unicode paths.
- Fixed a focus-history iterator that could hang directional focus when a floating window preceded a tiled target. The iterator advances in focus order, skips stale IDs and allocates no heap storage.
- Fixed Win32 Dispatcher ownership and shutdown. Wake messages carry no callback pointers. A pending synchronous call can time out, and a running call joins before its caller resumes.

## 0.1.0-preview (2026-12-02)
- Consolidated the GlazeWM 3.10.1 source workspace and development changes into a single source tree.
- Added portable build/install/remove scripts, optional UIAccess signing with an existing certificate, fresh optional sensor installation, Windows CI, bilingual documentation and roadmap.
- Changed default config location, default Aurora keybindings and startup identity; retained upstream license and attribution.
- This consolidation has not been compiled on Windows in the packaging environment.

## Development milestones
- Native Session / Ultra: persisted window identity, tree, workspace, proportions and focus; Win32 status bar.
- Aurora Cyan / Controls: DirectWrite text, Direct2D vector graphics, application icon, animated direction, media/audio, tray/network controls.
- Performance V1: animation timer lifetime, text layout cache and lean sensor collector.
- Performance V2: geometry caching, event-driven media, bounded runtime workers and current-thread watcher.
- Rust HardwareSensors: replaced .NET collector with native read-only AMD SDK bridge.
- Performance V3: dirty-region redraw for metrics and direction; diagnostics and full-redraw fallback.
- Session Recovery V1: partial placement and Terminal elevation-aware matching.
- Fast Recovery V2: event-triggered matching, non-blocking launches, incremental tree reconstruction, manual history and faster timeout policy.
