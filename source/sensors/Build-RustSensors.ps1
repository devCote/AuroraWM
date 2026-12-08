$ErrorActionPreference='Stop'
$reg=Get-ItemProperty 'HKLM:\SOFTWARE\AMD\RyzenMasterMonitoringSDK' -ErrorAction Stop
$sdk=$reg.InstallationPath
if(!$sdk -or !(Test-Path "$sdk\bin\Platform.dll")){throw 'Install official AMD Ryzen Master Monitoring SDK 3.1.x first.'}
$sdkFull=[IO.Path]::GetFullPath($sdk).TrimEnd('\')
$pf=[IO.Path]::GetFullPath($env:ProgramFiles).TrimEnd('\')+'\'
if(!$sdkFull.StartsWith($pf,[StringComparison]::OrdinalIgnoreCase)){throw 'Use the default protected AMD SDK install location under Program Files.'}
if(!(Test-Path "$sdkFull\bin\Platform.dll")){throw 'AMD Platform.dll missing.'}
$headers=@('GlobalDef.h','IPlatform.h','IDeviceManager.h','ICPUEx.h')
$dirs=@(foreach($h in $headers){$f=Get-ChildItem -LiteralPath $sdk -Filter $h -File -Recurse|Select-Object -First 1;if(!$f){throw "SDK header missing: $h"};$f.DirectoryName})
$dirs=@($dirs|Sort-Object -Unique)
$vswhere="${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs=& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if(!$vs){throw 'MSVC Build Tools not found.'}
$vcvars=Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
$stage=Join-Path $PSScriptRoot 'stage'
New-Item -ItemType Directory -Path $stage -Force|Out-Null
Remove-Item "$stage\BUILD.OK" -ErrorAction SilentlyContinue
$inc=($dirs|ForEach-Object{'/I"'+$_+'"'}) -join ' '
$bat=@"
@echo off
call "$vcvars" || exit /b 1
cl /nologo /std:c++17 /EHsc /O2 /MT /LD $inc "$PSScriptRoot\amd_bridge.cpp" /Fe:"$stage\AuroraAmdTemp.dll" /Fo:"$stage\amd_bridge.obj" /link advapi32.lib /IMPLIB:"$stage\AuroraAmdTemp.lib"
exit /b %errorlevel%
"@
$batpath=Join-Path $stage 'build-bridge.cmd'
Set-Content -LiteralPath $batpath -Value $bat -Encoding ASCII
& cmd.exe /d /c ('"'+$batpath+'"')
if($LASTEXITCODE -ne 0){throw 'AMD adapter build failed.'}
& rustc +nightly --edition=2021 --target x86_64-pc-windows-msvc --test "$PSScriptRoot\main.rs" -o "$stage\protocol-tests.exe"
if($LASTEXITCODE -ne 0){throw 'Rust test build failed.'}
& "$stage\protocol-tests.exe"
if($LASTEXITCODE -ne 0){throw 'Rust protocol test failed.'}
& rustc +nightly --edition=2021 --target x86_64-pc-windows-msvc -C opt-level=3 -C lto=fat -C codegen-units=1 -C panic=abort -C strip=symbols "$PSScriptRoot\main.rs" -o "$stage\HardwareSensors.exe"
if($LASTEXITCODE -ne 0){throw 'Rust collector build failed.'}
[pscustomobject]@{Exe=(Get-FileHash "$stage\HardwareSensors.exe").Hash;Bridge=(Get-FileHash "$stage\AuroraAmdTemp.dll").Hash}|ConvertTo-Json|Set-Content "$stage\BUILD.OK"
Write-Host 'RUST SENSORS BUILD PASS. Existing collector unchanged.' -ForegroundColor Green
