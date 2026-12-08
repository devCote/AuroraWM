# AuroraWM — optional PawnIO CPU temperature collector (pilot)

Native x64 Rust replacement for the existing HardwareSensors collector. No AMD SDK or C++ bridge is needed by the new binary. The WM and its 80-byte shared memory protocol remain unchanged. Intended for single-socket AMD Zen (families 17h/19h/1Ah) and Intel processors with a package digital thermal sensor; actual model coverage must be validated. AMD reports the control temperature (Tctl), not a separately corrected Tdie on early Ryzen models. Intel reads package temperature from the target and package thermal-status MSRs. No guessed ACPI values. Invalid samples publish an empty validity bit. One sample approximately every 1.1 seconds. No new permanent user-mode process; the existing interactive elevated collector is replaced. Driver access is limited by the official driver and module policy; this program only requests fixed thermal reads (AMD SMN indexing is performed by the signed module under the shared PCI mutex). No power, voltage, fan or tuning operations are requested.

## Install (Windows 10/11 x64)

Run Windows PowerShell elevated as the same desktop user. Review the script first. The official pinned PawnIO setup is shown interactively only when the driver library is absent and `-InstallDriver` is supplied. Keep its standard administrator-only access. Do not disable Windows protection. The two signed modules are fetched from the pinned official archive with SHA-256 verification. The source build needs Rust nightly MSVC x64 and Build Tools; the generated binary add-on includes a verified `stage/HardwareSensors.exe` and needs no compiler.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\Install.ps1 -InstallDriver
```

Fresh installations register the Aurora HardwareSensors interactive elevated task. The collector uses the existing shared-memory protocol; the WM need not restart. Three fresh frames are required. If the CPU is unsupported or the driver fails, the sensor installation fails without replacing an existing valid collector. No unit/regression suite is run.

For removal use Uninstall.ps1 elevated. Shared PawnIO remains installed. Rollback to a previous AMD SDK collector would require reinstalling the SDK.

## Third-party components

- Official driver: https://pawnio.eu/ and https://github.com/namazso/PawnIO.Setup/releases/tag/2.2.0
- Modules (LGPL-2.1-or-later): https://github.com/namazso/PawnIO.Modules/tree/0.2.11
- API: https://github.com/namazso/PawnIO.Modules/wiki/Using-PawnIO-Modules
- Thermal register interpretation reference: LibreHardwareMonitor CPU sensor source (MPL-2.0), https://github.com/LibreHardwareMonitor/LibreHardwareMonitor/tree/master/LibreHardwareMonitorLib/Hardware/Cpu

The installer obtains the official driver and modules directly, not from the Aurora repository. No third-party binary is redistributed in this package. Preserve AuroraWM GPL-3.0 and upstream notices in the repository.

## Validation status

AMD Ryzen 7 7700: native build, three live temperature readings (55.75, 54.00, 52.50 C), and actual Top Bar display confirmed by the user. Absolute accuracy has not been calibrated; Intel backend is implemented but not hardware-validated. Single-socket x64 AMD/Intel only; other CPU models may not expose valid readings.
