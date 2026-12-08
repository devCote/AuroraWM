# AuroraWM v1.0

<img src="source/resources/assets/logo.svg" width="96" alt="AuroraWM icon">

A Windows x64 tiling window manager derived from GlazeWM, with the native Aurora Top Bar, session save/restore, focus mode, hardware telemetry and crash recovery. Zen Browser and Aurora Explorer are independent applications. Original GlazeWM GPL-3.0 license and upstream notices are in `source/`.

## Features

- Native Rust tiling window manager with keyboard navigation and nine workspaces.
- Native top bar with hardware, media and workspace status.
- Focus Mode (`Alt+F`) isolates the active window; `Alt` + backtick toggles the bar.
- `Alt+S` saves the layout; `Ctrl+Alt+Shift+R` restores it.
- Crash-recovery Watcher, transparent windows and a cyan accent theme.
- Independent from Aurora Explorer and browsers.

## Windows 11 x64: binary release

1. Extract the release ZIP into any local directory. Read the source and verify the SHA-256 of the release against the published checksum before running it.
2. Install the official Microsoft Visual C++ x64 Redistributable if necessary: https://aka.ms/vc14/vc_redist.x64.exe
3. Open Windows PowerShell as administrator under the same account used for the desktop. For a personal installation, explicitly authorize creating a dedicated local, non-exportable code-signing key and adding its public certificate to the machine trust stores:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\Install.ps1 -CreateLocalCertificate
```

Alternatively, use `-CertificateThumbprint <thumbprint>` with an existing locally trusted code-signing certificate in LocalMachine\My. Do not distribute private keys. UIAccess binaries must be signed and installed in a protected location. The installer refuses an existing WM or conflicting autostart. Start the WM from a **normal** (not elevated) shell:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\GlazeWM-Ultra-Production\Start-AuroraFinal.ps1"
```

Autostart is enabled. The public theme and hotkeys are copied to `%USERPROFILE%\.glzr\glazewm\aurora-final\ultra-preview\config.native.yaml`. Alt+E uses Aurora Explorer's App Paths registration; install Aurora Explorer separately. Zen and the ComfyUI Alt+N shortcut require those applications independently; the ComfyUI path is an example. Win+E stays with Windows Explorer.

## Optional AMD temperature collector

If the release has a `sensors` directory, install the official AMD Ryzen Master Monitoring SDK 3.1.x on supported AMD hardware, then run `sensors\Install.ps1` elevated. The AMD SDK and drivers are not bundled. The original sensor installer verifies that a fresh valid sensor frame is being received. For source builds, `source\sensors\Build-RustSensors.ps1` builds the optional bridge and collector; it retains its original protocol validation. No collector is required for basic WM operation. Remove it separately via its `Uninstall.ps1` if installed.

## Build from source

Install Rust via rustup, Visual Studio Build Tools (Desktop development with C++, x64 MSVC and Windows SDK), and the x86_64-pc-windows-msvc target for the nightly toolchain specified by `source/rust-toolchain.toml`. Run `Install.ps1 -BuildFromSource -CreateLocalCertificate` elevated from the source repository. The locked Cargo release build is used; no WM unit/regression suite is run by the new installer. The original upstream build and validation scripts are retained as applicable; the workflow under `source/.github` is not an active repository workflow.

## Uninstall

Exit WM normally with Ctrl+Alt+Shift+E, then run `Uninstall.ps1` elevated. Session data, configuration, local certificates and the optional AMD collector are retained. Do not remove a trusted certificate shared by other applications.

## License and compatibility

AuroraWM is based on [GlazeWM](https://github.com/glzr-io/glazewm) and retains its GPL-3.0 license and attribution in `source/LICENSE.md` and upstream documentation. The version shown in the tray is AuroraWM v1.0 (Windows version resource 1.0.0.0). Internal executable names, config paths, IPC names and recovery identifiers are retained for compatibility. They are not the product brand.

## Release notes

This is a captured working installation, not a newly tested Windows 11 build. The export requires the known source checksums to match; optional missing test fixtures are recorded separately. Review source and binaries before publishing, including third-party license and attribution requirements. Personal session data, credentials, private keys and the AMD SDK are not included. The release binaries are separately packaged from the source tree; new-machine signing occurs locally.
