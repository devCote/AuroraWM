$ErrorActionPreference='Stop'
$admin=([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if ($admin) { throw 'Start WM from a normal user shell.' }
$bin=Join-Path $env:ProgramFiles 'GlazeWM Ultra Aurora'
$cfg=Join-Path $HOME '.glzr\glazewm\aurora-final\ultra-preview\config.native.yaml'
if (Get-Process glazewm,glazewm-watcher -ErrorAction SilentlyContinue) { return }
if (!(Test-Path $cfg)) { throw 'Configuration missing.' }
. "$bin\PackageTransaction.ps1"
Assert-AuroraPackage $bin $true
$env:GLAZE_ULTRA_HEIGHT='52';$env:GLAZE_ULTRA_ALPHA='255';$env:GLAZE_ULTRA_STAGE='full';$env:GLAZE_ULTRA_WORKERS='4'
foreach ($n in 'GLAZE_ULTRA_TRACE','GLAZE_ULTRA_DIAGNOSTIC','GLAZE_ULTRA_FULL_REDRAW','GLAZE_ULTRA_RENDER_STATS','GLAZE_DIRECT_QA_TRACE','GLAZE_WATCHER_LOG') { Remove-Item "Env:$n" -ErrorAction SilentlyContinue }
Start-Process "$bin\glazewm.exe" -ArgumentList ('start --config "{0}"' -f $cfg) -WorkingDirectory $bin
