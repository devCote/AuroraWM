[CmdletBinding()]
param([Parameter(Mandatory=$true)][string]$BackupDirectory)
$ErrorActionPreference='Stop'
$id=[Security.Principal.WindowsIdentity]::GetCurrent()
if (!([Security.Principal.WindowsPrincipal]::new($id)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Administrator required.' }
$backup=[IO.Path]::GetFullPath($BackupDirectory).TrimEnd('\')
$dest=Split-Path $backup -Parent
$auroraDest=Join-Path $env:ProgramFiles 'Aurora HardwareSensors'
$legacyDest=Join-Path $env:ProgramFiles 'YASB-HardwareSensors'
if ($dest -eq $auroraDest) { $name='Aurora HardwareSensors'; $other='YASB HardwareSensors' }
elseif ($dest -eq $legacyDest) { $name='YASB HardwareSensors'; $other='Aurora HardwareSensors' }
else { throw 'Unknown backup location.' }
if ((Split-Path $backup -Leaf) -notlike 'backup-before-pawnio-*' -or !(Test-Path "$backup\HardwareSensors.exe" -PathType Leaf)) { throw 'Select the protected backup directory printed by the installer.' }
foreach ($path in @($dest,$backup,"$backup\HardwareSensors.exe","$backup\AMDFamily17.bin","$backup\IntelMSR.bin","$dest\HardwareSensors.exe","$dest\AMDFamily17.bin","$dest\IntelMSR.bin")) {
    if ((Test-Path -LiteralPath $path) -and ((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Unexpected reparse point: $path" }
}
if (Get-ScheduledTask -TaskName $other -TaskPath '\' -ErrorAction SilentlyContinue) { throw 'Another known collector task exists; refusing rollback.' }
$task=Get-ScheduledTask -TaskName $name -TaskPath '\'
if (@($task.Actions).Count -ne 1 -or $task.Actions[0].Execute.Trim('"') -ne "$dest\HardwareSensors.exe") { throw 'Unexpected task action.' }
$session=(Get-Process -Id $PID).SessionId
$uid=$task.Principal.UserId
if ($uid -ne $id.User.Value -and $uid -ne $id.Name) {
    $sid=([Security.Principal.NTAccount]::new($uid)).Translate([Security.Principal.SecurityIdentifier]).Value
    if ($sid -ne $id.User.Value) { throw 'Collector belongs to another user.' }
}
foreach ($p in @(Get-CimInstance Win32_Process -Filter "Name='HardwareSensors.exe'")) {
    if ($p.ExecutablePath -ne "$dest\HardwareSensors.exe" -or $p.SessionId -ne $session -or (Invoke-CimMethod -InputObject $p -MethodName GetOwnerSid).Sid -ne $id.User.Value) { throw 'Another collector is running; refusing rollback.' }
}
Stop-ScheduledTask -InputObject $task
for ($i=0;$i -lt 30;$i++) { if (!(Get-Process HardwareSensors -ErrorAction SilentlyContinue)) { break }; Start-Sleep -Milliseconds 300 }
if (Get-Process HardwareSensors -ErrorAction SilentlyContinue) { throw 'Collector still running.' }
foreach ($n in 'HardwareSensors.exe','AMDFamily17.bin','IntelMSR.bin') {
    if (Test-Path "$backup\$n") { Copy-Item -LiteralPath "$backup\$n" -Destination "$dest\$n" -Force }
    elseif (Test-Path "$dest\$n") { Remove-Item -LiteralPath "$dest\$n" -Force }
}
Start-ScheduledTask -InputObject $task
Write-Host 'Previous collector restored. PawnIO driver retained; other software may use it.'
