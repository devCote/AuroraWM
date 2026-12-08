[CmdletBinding()]
param([Parameter(Mandatory)][string]$BackupDirectory,[switch]$UIAccess,[switch]$WaitForLocalExit,[switch]$RecoverInterrupted)
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot 'AutoStart.ps1')
. (Join-Path $PSScriptRoot 'PackageTransaction.ps1')
$admin=([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if ([bool]$UIAccess -ne $admin) { throw 'Use an elevated shell only for UIAccess rollback.' }
$root=if ($UIAccess) {$env:ProgramFiles} else {Join-Path $env:LOCALAPPDATA 'Programs'}
$dest=Join-Path $root 'GlazeWM Ultra Aurora'
$backup=[IO.Path]::GetFullPath($BackupDirectory)
if (!$backup.StartsWith("$dest.previous-",[StringComparison]::OrdinalIgnoreCase)) { throw 'Select an explicit Aurora backup directory.' }
Invoke-AuroraInstallLock {
    Assert-AuroraStopped -WaitForLocalExit:$WaitForLocalExit
    if ($RecoverInterrupted) {
        Restore-AuroraMissingPackage -Destination $dest -BackupDirectory $backup -UIAccess ([bool]$UIAccess)
        Write-Host "RECOVERY COMMITTED: $dest. Other backups and staging folders left untouched."
        return
    }
    $previous=Switch-AuroraPackage -Destination $dest -Candidate $backup -UIAccess ([bool]$UIAccess)
    Write-Host "ROLLBACK COMMITTED. Replaced package retained at: $previous"
    Write-Host 'Start manually from a normal user shell. Configuration and AutoStart were not changed.'
}
