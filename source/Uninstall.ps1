param([switch]$UIAccess,[switch]$WaitForLocalExit)
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot 'AutoStart.ps1')
. (Join-Path $PSScriptRoot 'PackageTransaction.ps1')
$admin=([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if ([bool]$UIAccess -ne $admin) { throw 'Use an elevated shell only for UIAccess uninstall.' }
Invoke-AuroraInstallLock {
Assert-AuroraStopped -WaitForLocalExit:$WaitForLocalExit
$root=if ($UIAccess) {$env:ProgramFiles} else {Join-Path $env:LOCALAPPDATA 'Programs'}
$dest=Join-Path $root 'GlazeWM Ultra Aurora'
$run='HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
if (Test-Path -LiteralPath $dest) {
    Assert-AuroraPackage $dest ([bool]$UIAccess)
    $cfg=Join-Path $HOME '.glzr\glazewm\ultra-preview\config.native.yaml'
    $cmd=Get-AuroraRunCommand -InstallPath $dest -ConfigPath $cfg
    Remove-AuroraAutoStart -RunPath $run -ExpectedOwnedCommand $cmd -FailOnConflict
}
if (Test-Path -LiteralPath $dest) {
    # Remove only verified package files. Never recursively delete an
    # unexpected subtree, even if another process changed the directory.
    foreach ($name in ((Get-AuroraPackageFiles) + 'installation.json')) {
        Remove-Item -LiteralPath (Join-Path $dest $name) -Force -ErrorAction Stop
    }
    [IO.Directory]::Delete($dest,$false)
}
Write-Host 'Removed application. Configuration, session history, AMD SDK and certificates preserved.'

}
