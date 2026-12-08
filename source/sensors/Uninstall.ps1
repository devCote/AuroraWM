$ErrorActionPreference='Stop'
$name='Aurora HardwareSensors'
$dest=Join-Path $env:ProgramFiles 'Aurora HardwareSensors'
$t=Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
if ($t) {
    if (@($t.Actions).Count -ne 1 -or $t.Actions[0].Execute -ne "$dest\HardwareSensors.exe") { throw 'Unexpected task; no changes.' }
    Stop-ScheduledTask -InputObject $t -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -InputObject $t -Confirm:$false
}
if (Test-Path $dest) { Remove-Item -LiteralPath $dest -Recurse -Force }
Write-Host 'Collector removed. AMD SDK and drivers left intact.'
