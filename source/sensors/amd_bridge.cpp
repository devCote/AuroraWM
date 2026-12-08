// Native adapter for AMD Ryzen Master Monitoring SDK 3.1.x.
// No driver installation, raw register access or hardware configuration.
#include <windows.h>
#include <cmath>
#include <string>
#include "GlobalDef.h"
#include "IPlatform.h"
#include "IDeviceManager.h"
#include "ICPUEx.h"

static HMODULE module = nullptr;
static IPlatform* platform = nullptr;
static ICPUEx* cpu = nullptr;
using GetPlatformFn = IPlatform& (__stdcall*)();

extern "C" __declspec(dllexport) void sensor_close() {
    cpu = nullptr;
    if (platform) { platform->UnInit(); platform = nullptr; }
    if (module) { FreeLibrary(module); module = nullptr; }
}
extern "C" __declspec(dllexport) int sensor_open() {
    if (cpu) return 0;
    wchar_t root[32768]{};
    DWORD size = sizeof(root);
    if (RegGetValueW(HKEY_LOCAL_MACHINE, L"Software\\AMD\\RyzenMasterMonitoringSDK",
        L"InstallationPath", RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
        nullptr, root, &size) != ERROR_SUCCESS || !root[0]) return 1;
    std::wstring path(root);
    if (path.back() != L'\\') path += L'\\';
    path += L"bin\\Platform.dll";
    module = LoadLibraryExW(path.c_str(), nullptr,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!module) return 2;
    auto get = reinterpret_cast<GetPlatformFn>(GetProcAddress(module, "GetPlatform"));
    if (!get) { sensor_close(); return 3; }
    auto& p = get();
    if (!p.Init()) { sensor_close(); return 4; }
    platform = &p;
    cpu = (ICPUEx*)p.GetIDeviceManager().GetDevice(dtCPU, 0);
    if (!cpu) { sensor_close(); return 5; }
    return 0;
}
extern "C" __declspec(dllexport) int sensor_read(double* out) {
    if (!cpu || !out) return -100;
    CPUParameters p{};
    int rc = cpu->GetCPUParameters(p);
    if (rc != 0) return rc;
    if (!std::isfinite(p.dTemperature) || p.dTemperature <= 0.0 || p.dTemperature > 125.0) return -101;
    *out = p.dTemperature;
    return 0;
}
