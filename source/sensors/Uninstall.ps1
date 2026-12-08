$ErrorActionPreference='Stop'
$id=[Security.Principal.WindowsIdentity]::GetCurrent()
if (!([Security.Principal.WindowsPrincipal]::new($id)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Administrator required.' }
$name='Aurora HardwareSensors'; $dest=Join-Path $env:ProgramFiles 'Aurora HardwareSensors'
$t=Get-ScheduledTask -TaskName $name -TaskPath '\' -ErrorAction SilentlyContinue
if (!$t) { Write-Host 'No Aurora sensor task. Files left untouched.'; return }
if (@($t.Actions).Count -ne 1 -or $t.Actions[0].Execute.Trim('"') -ne "$dest\HardwareSensors.exe") { throw 'Unexpected task action.' }
$owner=$t.Principal.UserId
if ($owner -ne $id.User.Value) { $owner=([Security.Principal.NTAccount]::new($owner)).Translate([Security.Principal.SecurityIdentifier]).Value }
if ($owner -ne $id.User.Value) { throw 'Task belongs to another account.' }
foreach ($p in @(Get-CimInstance Win32_Process -Filter "Name='HardwareSensors.exe'")) { if ($p.ExecutablePath -ne "$dest\HardwareSensors.exe" -or (Invoke-CimMethod -InputObject $p -MethodName GetOwnerSid).Sid -ne $id.User.Value) { throw 'Unknown writer.' } }
Disable-ScheduledTask -InputObject $t | Out-Null
Stop-ScheduledTask -TaskName $name -TaskPath '\'
for ($i=0;$i -lt 30;$i++) { if (!(Get-Process HardwareSensors -ErrorAction SilentlyContinue)) { break }; Start-Sleep -Milliseconds 300 }
if (Get-Process HardwareSensors -ErrorAction SilentlyContinue) { Enable-ScheduledTask -InputObject $t | Out-Null; throw 'Writer still running.' }
Unregister-ScheduledTask -TaskName $name -TaskPath '\' -Confirm:$false
# Preserve any backup and do not touch shared driver installation.
foreach ($n in 'HardwareSensors.exe','AMDFamily17.bin','IntelMSR.bin','rust-sensors-error.txt') { $p=Join-Path $dest $n; if (Test-Path -LiteralPath $p -PathType Leaf) { Remove-Item -LiteralPath $p -Force } }
if ((Test-Path $dest) -and !(Get-ChildItem -LiteralPath $dest -Force)) { Remove-Item -LiteralPath $dest }
Write-Host 'Collector removed. Shared PawnIO driver retained.'
