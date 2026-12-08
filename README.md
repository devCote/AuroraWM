# AuroraWM v1.1 — Universal Hardware Monitoring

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
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\Install.ps1 -CreateLocalCertificate -InstallSensors
```

Alternatively, use `-CertificateThumbprint <thumbprint>` with an existing locally trusted code-signing certificate in LocalMachine\My. Do not distribute private keys. UIAccess binaries must be signed and installed in a protected location. The installer refuses an existing WM or conflicting autostart. Start the WM from a **normal** (not elevated) shell:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\AuroraWM\Start.ps1"
```

The application is installed under `C:\Program Files\AuroraWM`. Autostart is enabled under `AuroraWM Production`. Existing migrated installations may retain their previous launcher location. The public theme and hotkeys are copied to `%USERPROFILE%\.glzr\glazewm\aurora-final\ultra-preview\config.native.yaml`. Alt+E uses Aurora Explorer's App Paths registration; install Aurora Explorer separately. Zen and the ComfyUI Alt+N shortcut require those applications independently; the ComfyUI path is an example. Win+E stays with Windows Explorer.

## Optional AMD / Intel temperature monitoring

The native Rust HardwareSensors collector uses PawnIO instead of the AMD Ryzen Master Monitoring SDK. The release bundles the tested collector executable, not the third-party driver or modules. The installer fetches the pinned official PawnIO 2.2.0 installer and signed modules 0.2.11 with SHA-256 verification. Review the driver setup and keep its default restricted access. No browser, .NET, AMD SDK or C++ bridge is needed.

`-InstallSensors` enables this optional feature. To install it after installing WM, run `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\sensors\Install.ps1 -InstallDriver` as administrator (in a source checkout use `source\sensors` instead). For source builds, append `-BuildFromSource`. On a fresh PC no Rust toolchain is needed for the binary release. On unsupported hardware the sensor installation reports failure; WM remains installed.

AMD Ryzen 7 7700: live temperature samples and Top Bar display confirmed. Intel package-temperature backend implemented but not yet tested on real Intel hardware; support varies by CPU. No claim of calibrated absolute accuracy or complete model coverage. No additional tray icon or new permanent user-mode process beyond HardwareSensors.

## Build from source

Install Rust via rustup, Visual Studio Build Tools (Desktop development with C++, x64 MSVC and Windows SDK), and the x86_64-pc-windows-msvc target for the nightly toolchain specified by `source/rust-toolchain.toml`. Run `Install.ps1 -BuildFromSource -CreateLocalCertificate -InstallSensors` elevated from the source repository. The locked Cargo release build is used; no WM unit/regression suite is run by the new installer. The original upstream build and validation scripts are retained as applicable; the workflow under `source/.github` is not an active repository workflow.

## Uninstall

Exit WM normally with Ctrl+Alt+Shift+E, then run `Uninstall.ps1` elevated. Session data, configuration, local certificates and the optional PawnIO collector are retained. Do not remove a trusted certificate shared by other applications.

## License and compatibility

AuroraWM is based on [GlazeWM](https://github.com/glzr-io/glazewm) and retains its GPL-3.0 license and attribution in `source/LICENSE.md` and upstream documentation. Release v1.1 updates the hardware monitoring package; the unchanged WM executable still displays AuroraWM v1.0 (Windows version resource 1.0.0.0). Internal executable names, config paths, IPC names and recovery identifiers are retained for compatibility. They are not the product brand.

## Release notes

This packaging revision uses the new AuroraWM installation directory for fresh installs, source builds, uninstall and rollback. Existing migrated installations retain their working configuration directory and internal protocol identifiers. No executable was rebuilt.

This is a captured working installation, not a newly tested Windows 11 build. The update preserves the existing WM executable and verifies the tested collector against its local build record. Review source and binaries before publishing, including third-party license and attribution requirements. Personal session data, credentials, private keys and the AMD SDK are not included. The release binaries are separately packaged from the source tree; new-machine signing occurs locally.
