$ErrorActionPreference='Stop'
if (!([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Administrator required.' }
if (Get-Process glazewm,glazewm-watcher -ErrorAction SilentlyContinue) { throw 'Exit WM normally first (Ctrl+Alt+Shift+E).' }
$dest=Join-Path $env:ProgramFiles 'GlazeWM Ultra Aurora'
$launcher=Join-Path $env:LOCALAPPDATA 'GlazeWM-Ultra-Production\Start-AuroraFinal.ps1'
$run='HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$name='GlazeWM Ultra Aurora Production'
$ps=Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\powershell.exe'
$expected='"{0}" -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{1}"' -f $ps,$launcher
if (Test-Path $run) { $v=(Get-Item $run).GetValue($name,$null); if ($null -ne $v -and $v -cne $expected) { throw 'Unexpected autostart command.' } }
if (Test-Path $dest) { . "$dest\PackageTransaction.ps1"; Assert-AuroraPackage $dest $true; & "$dest\Uninstall.ps1" -UIAccess }
if (Test-Path $run) { Remove-ItemProperty -Path $run -Name $name -ErrorAction SilentlyContinue }
if (Test-Path $launcher) { Remove-Item -LiteralPath $launcher }
Write-Host 'WM removed; configuration, sessions, certificates and optional sensors preserved.'
