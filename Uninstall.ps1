$ErrorActionPreference='Stop'
if (!([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Administrator required.' }
if (Get-Process glazewm,glazewm-watcher -ErrorAction SilentlyContinue) { throw 'Exit WM normally first (Ctrl+Alt+Shift+E).' }
$dest=Join-Path $env:ProgramFiles 'AuroraWM'
if (Test-Path (Join-Path $env:ProgramFiles 'GlazeWM Ultra Aurora')) { throw 'Legacy installation exists. Use its own uninstaller; no changes.' }
$launchers=@((Join-Path $env:LOCALAPPDATA 'AuroraWM\Start.ps1'),(Join-Path $env:LOCALAPPDATA 'GlazeWM-Ultra-Production\Start-AuroraFinal.ps1'))
$run='HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'; $name='AuroraWM Production'
$ps=Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\powershell.exe'
$expected=@($launchers | ForEach-Object {'"{0}" -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{1}"' -f $ps,$_})
$v=$null
if (Test-Path $run) { $v=(Get-Item $run).GetValue($name,$null); if ($null -ne $v -and $v -cnotin $expected) { throw 'Unexpected autostart command.' } }
$helper=Join-Path $PSScriptRoot 'source'; if (!(Test-Path "$helper\Uninstall.ps1")) { $helper=Join-Path $PSScriptRoot 'payload' }
if (Test-Path $dest) {
    # Use the new path-aware helper from the release/repository, not the old installed script.
    if (!(Test-Path "$helper\Uninstall.ps1") -or !(Test-Path "$helper\PackageTransaction.ps1")) { throw 'Missing release uninstall helper.' }
    . "$helper\PackageTransaction.ps1"
    Assert-AuroraPackage $dest $true
    & "$helper\Uninstall.ps1" -UIAccess
    if (Test-Path $dest) { throw 'WM removal incomplete.' }
}
if ($null -ne $v) { Remove-ItemProperty -LiteralPath $run -Name $name; for ($i=0;$i -lt $expected.Count;$i++) { if ($v -ceq $expected[$i] -and (Test-Path -LiteralPath $launchers[$i])) { Remove-Item -LiteralPath $launchers[$i] } } }
Write-Host 'WM removed; configuration, sessions, certificates and optional sensors preserved.'
