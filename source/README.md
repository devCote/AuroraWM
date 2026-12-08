# GlazeWM Ultra — Aurora Edition

> **Development candidate (Phase 1C).** Phase 1B passed local Windows tests; Phase 1C is not yet Windows-validated. Replace WM, CLI and Watcher together (Watcher now requires parent creation time). Only manifest-owned packages support `-Update`; explicit `Rollback.ps1 -RecoverInterrupted` restores a missing destination from a verified `.previous-*` backup. No V3 migration or live replacement before acceptance. [Phase 1C acceptance](docs/PHASE_1C_ACCEPTANCE.md).

**A lightweight, native Windows tiling desktop with an integrated status bar, hardware telemetry and fast session recovery.**

[Русская версия](README.ru.md) · [Roadmap](ROADMAP.md) · [Architecture](docs/ARCHITECTURE.md) · [License](LICENSE.md)

Independent experimental fork of [GlazeWM v3.10.1](https://github.com/glzr-io/glazewm), combining Aurora Performance V3, Fast Recovery V2 and the Rust hardware sensor collector. Not an official GlazeWM distribution. This is a reconstructed source release candidate, not a signed public binary release. Windows CI and a clean-machine installation must pass before calling it production-ready. The Phase 0 follow-up candidate is source-edited but not Windows-validated; see [report](implementation/PHASE_0_FOLLOWUP_REPORT.md) and [acceptance procedure](docs/FOLLOWUP_ACCEPTANCE.md). Do not replace a working installation with this candidate yet.

## Features

- Native Rust window manager with a primary-monitor Aurora Cyan bar: 52 px canvas, 44 px islands, workspaces, active title/application icon, clock, language, tiling direction, resize and save indicators.
- Direct2D / DirectWrite software rendering, vector icons, cached text layouts and paths, partial redraw of hardware and direction islands, animation timer only when needed.
- Windows SMTC media metadata and controls, Core Audio, network and Bluetooth controls, experimental Explorer tray integration. Proton VPN button launches the client; it does not manage VPN connections.
- CPU/RAM through Windows APIs; NVIDIA GPU, VRAM, memory-controller activity and temperature through NVML when available. Optional AMD CPU package temperature collector in Rust with a small C++ SDK bridge. No Python, Qt or CLR in the Aurora runtime.
- Native session snapshots, window matching, workspace/tree/proportion/focus reconstruction, asynchronous allowlisted application launching and incremental recovery. Protected snapshots and history for manual saves. No automatic elevation of applications.

## Quick start (Windows x64)

Windows 11 recommended. Windows 10, ARM64 and other hardware configurations have not been validated. Install [Rustup](https://rustup.rs/) and [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with Desktop development with C++, MSVC x64 and Windows SDK. Install nightly (`rustup toolchain install nightly`). Optional fonts: [Inter](https://rsms.me/inter/) and [JetBrains Mono](https://www.jetbrains.com/lp/mono/); they are not bundled. Close other window managers and status bars first. Disable any existing GlazeWM/YASB/Zebar autostart manually if switching permanently.

From a normal PowerShell in the extracted repository:

```powershell
powershell -ExecutionPolicy Bypass -File .\Build.ps1
powershell -ExecutionPolicy Bypass -File .\Install.ps1 -AutoStart -StartNow
```

The default installation needs no administrator rights and does **not** enable UIAccess. It installs to `%LOCALAPPDATA%\Programs\GlazeWM Ultra Aurora`. Omit `-AutoStart` for a trial. The scripts preserve an existing `~/.glzr/glazewm/ultra-preview/config.native.yaml`. That filename and directory are intentional: the native bar and session engine use them as opt-in markers. Do not rename them. No previous patch archives are required. Build outputs are in `dist/`. GitHub Actions builds the unsigned standard package; download the artifact after a successful run, extract it and run `Install.ps1` with the same switches. Verify source and build provenance before running unsigned programs.

Manual start:

```powershell
& "$env:LOCALAPPDATA\Programs\GlazeWM Ultra Aurora\glazewm.exe" start --config "$HOME\.glzr\glazewm\ultra-preview\config.native.yaml"
```

To update or uninstall, exit GlazeWM cleanly using Alt+Shift+E, then run `powershell -ExecutionPolicy Bypass -File .\Uninstall.ps1` from the repository. Rebuild/reinstall as desired. Config and session files are retained. Do not run old and new managers concurrently.

### Optional UIAccess (advanced)

Normal mode cannot reliably manage elevated windows. To enable UIAccess, build with `Build.ps1 -UIAccess`, then run `dist-uiaccess/Install.ps1 -CertificateThumbprint YOUR_THUMBPRINT -AutoStart` as administrator **under the same desktop account**, using your own existing trusted code-signing certificate in `LocalMachine\My`. It installs into Program Files and verifies each signature. No certificate is shipped or created, and no Windows trust or UAC policy is changed. Start the installed `glazewm.exe` from an ordinary shell, not elevated. Uninstall with `Uninstall.ps1 -UIAccess` as administrator. Public signed distribution is a future release task.

### Optional CPU temperature

On supported AMD Ryzen systems, install the official [AMD Ryzen Master Monitoring SDK](https://www.amd.com/en/developer/ryzen-master-monitoring-sdk.html) (3.1.x tested design) in its default protected location. Run `sensors/Build-RustSensors.ps1` from a normal shell, then `sensors/Install.ps1` from an elevated shell under the same interactive account. The installer verifies three fresh temperature frames and registers an interactive elevated scheduled task. Do not run it alongside another writer of the legacy shared memory protocol. Removal: `sensors/Uninstall.ps1` as administrator. The proprietary SDK, headers, drivers and binaries are not distributed. Intel/unsupported CPUs can use the core without this collector; temperature may be unavailable. NVIDIA metrics are likewise conditional on NVML.

## Controls

| Shortcut | Action |
|---|---|
| Alt+1…9 | Focus workspace |
| Alt+Shift+1…9 | Move window to workspace |
| Alt+V | Toggle tiling direction |
| Alt+R | Resize mode |
| Alt+S | Save session manually |
| Ctrl+Alt+Shift+R | Restore session |
| Alt+Enter | Windows Terminal |
| Alt+Shift+R | Reload config |
| Alt+Shift+E | Exit cleanly |

See `resources/assets/sample-config.yaml` for all default bindings. Edit the installed YAML for your own apps. Alt+S confirms the visible arrangement; do not press it after a bad restore until you have corrected the layout. Session logs and snapshots live in `native-session/` next to the config; do not publish them.

## Performance — measured on one development PC

Ryzen 7 7700 / RTX 5070 12 GB / Windows 11 / 32 GB RAM. Measurements reported by the developer during interactive testing; different sample durations and workloads, not a controlled benchmark. Values labelled MB use Windows PowerShell 1MB (MiB). Sum of working sets includes shared pages; private bytes are committed memory, not unique resident memory.

| Version | Working set | Private bytes | CPU (normalized) | Threads |
|---|---:|---:|---:|---:|
| Initial Ultra | 116.78 | 85.60 | 0.153% | 57 |
| Performance V1 | 118.14 | 47.31 | 0.150% | 60 |
| Performance V2 | 117.10 | 45.27 | 0.205% | 33 |
| V2 + Rust collector | 97.94 | 39.25 | 0.303% | 28 |
| Performance V3 | **94.52** | **37.49** | **0.117%** | **22** |

V3 vs initial: 56.2% lower private bytes and 61.4% fewer threads. V3 vs V2+Rust: 61.4% lower sampled CPU. Rust collector alone: 2.23 MiB private bytes, 13.13 MiB working set in the V3 sample. A 30-second GPU counter audit showed zero dedicated/shared GPU memory for the WM process; DWM and AMD kernel/driver costs are excluded. Fast Recovery V2 restored three existing windows' tree in 3 ms and five windows across three workspaces in 2.264 s during a WM restart, with approximate Explorer matches. These are observations, not guarantees, and not a full cold-boot result. The reconstructed public package itself has not been benchmarked.

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\Measure-Aurora.ps1 -Seconds 60 -Label idle
powershell -ExecutionPolicy Bypass -File .\scripts\Audit-AuroraGpu.ps1 -Seconds 30
```

## Known limits

Primary-monitor bar; multi-monitor/DPI behavior needs broader validation. Tray interaction and quick settings are experimental; some controls open Windows Settings. Fast recovery only launches supported apps, may match similar Explorer windows approximately, cannot reconstruct missing folder tabs or Terminal working directories, and does not auto-launch elevated terminals. A partial/approximate restore preserves the previous snapshot until manual confirmation. The 25-second observation deadline is not a blocking delay. Application launch time is outside the WM's control. No signed public installer or hardware-independent verification yet.

## Project layout

- `packages/`: full upstream workspace plus native Aurora/session modifications.
- `sensors/`: optional collector and build/install/remove scripts.
- `scripts/`: performance diagnostics.
- `resources/assets/`: default configuration and upstream resources.
- `.github/workflows/`: build/test workflow (no upstream release publishing).

## Credits and license

Based on GlazeWM by glzr-io and contributors. Upstream license and documentation are preserved. Modifications are identified in this README and [CHANGELOG.md](CHANGELOG.md). GPL-3.0; see [LICENSE.md](LICENSE.md). AMD SDK and NVIDIA driver components are separately obtained under their respective terms. No proprietary SDK binaries or private signing materials are included. Review third-party dependency terms before distributing binaries. See [ROADMAP.md](ROADMAP.md) for release gates.
