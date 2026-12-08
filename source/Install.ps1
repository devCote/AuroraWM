param([switch]$AutoStart,[switch]$StartNow,[string]$CertificateThumbprint,[switch]$WaitForLocalExit,[switch]$Update)
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot 'AutoStart.ps1')
. (Join-Path $PSScriptRoot 'PackageTransaction.ps1')
if ($Update -and ($AutoStart -or $StartNow)) { throw 'Update preserves AutoStart and requires a manual restart. Do not combine with AutoStart or StartNow.' }
$sourceRoot=$PSScriptRoot
Invoke-AuroraInstallLock {
$src=$sourceRoot
if (!(Test-Path "$src\build.json")) { $src=Join-Path $src 'dist' }
$meta=Get-Content -LiteralPath "$src\build.json" -Raw -Encoding UTF8 | ConvertFrom-Json
if ($meta.UIAccess -isnot [bool] -or !$meta.Hashes) { throw 'Invalid build metadata.' }
$admin=([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
Assert-AuroraStopped -WaitForLocalExit:$WaitForLocalExit
if ($meta.UIAccess) {
    if (!$admin -or $CertificateThumbprint -notmatch '^[0-9a-fA-F]{40}$') { throw 'UIAccess requires administrator and an existing trusted code-signing certificate thumbprint.' }
    if ($StartNow) { throw 'Start UIAccess later from a normal user shell.' }
    $cert=Get-Item -LiteralPath "Cert:\LocalMachine\My\$CertificateThumbprint" -ErrorAction Stop
    if (!$cert.HasPrivateKey) { throw 'Certificate has no private key.' }
    $dest=Join-Path $env:ProgramFiles 'GlazeWM Ultra Aurora'
} else {
    if ($admin) { throw 'Install normal mode from a non-elevated shell.' }
    $dest=Join-Path $env:LOCALAPPDATA 'Programs\GlazeWM Ultra Aurora'
}
$cfg=Join-Path $HOME '.glzr\glazewm\ultra-preview\config.native.yaml'
$names=@('glazewm.exe','glazewm-cli.exe','glazewm-watcher.exe')
foreach ($n in $names) { if ((Get-FileHash -LiteralPath "$src\$n").Hash -ne $meta.Hashes.PSObject.Properties[$n].Value) { throw "Hash mismatch: $n" } }
$run='HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
if ($AutoStart) {
    if (Test-Path -LiteralPath $run) {
        $runKey=Get-Item -LiteralPath $run -ErrorAction Stop
        $stock=$runKey.GetValue('GlazeWM',$null,[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -ne $stock) { throw 'The original GlazeWM has an AutoStart value. Disable it manually before enabling Aurora AutoStart. The existing setting was left unchanged.' }
    }
}
if ($Update) {
    if (!(Test-Path -LiteralPath $dest)) { throw 'Update requires an existing manifest-owned installation.' }
    Assert-AuroraPackage $dest ([bool]$meta.UIAccess)
} elseif (Test-Path -LiteralPath $dest) { throw "Existing installation: $dest. Use -Update only for a manifest-owned installation." }
$parent=Split-Path -Parent $dest
if (!(Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Path $parent | Out-Null }
Assert-AuroraPlainDirectory $parent
$stage="$dest.stage-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $stage -ErrorAction Stop | Out-Null
try {
    foreach ($n in $names) {
        Copy-Item -LiteralPath "$src\$n" -Destination "$stage\$n"
        if ((Get-FileHash -LiteralPath "$stage\$n").Hash -ne $meta.Hashes.PSObject.Properties[$n].Value) { throw "Staged hash mismatch: $n" }
        if ($meta.UIAccess) {
            $sig=Set-AuthenticodeSignature -FilePath "$stage\$n" -Certificate $cert -HashAlgorithm SHA256
            if ($sig.Status -ne 'Valid') { throw "Invalid signature: $n ($($sig.Status))" }
        }
    }
    foreach ($n in @('LICENSE.md','Uninstall.ps1','AutoStart.ps1','PackageTransaction.ps1','Rollback.ps1')) {
        Copy-Item -LiteralPath "$src\$n" -Destination "$stage\$n"
    }
    Write-AuroraPackageManifest $stage ([bool]$meta.UIAccess) $CertificateThumbprint
    Assert-AuroraPackage $stage ([bool]$meta.UIAccess)
    if ($Update) {
        Assert-AuroraStopped
        $backup=Switch-AuroraPackage -Destination $dest -Candidate $stage -UIAccess ([bool]$meta.UIAccess)
        Write-Host "UPDATE COMMITTED. Previous package: $backup"
        Write-Host 'AutoStart and configuration preserved. Start manually from a normal user shell.'
        return
    }
    Assert-AuroraStopped
    [IO.Directory]::Move($stage,$dest)
} catch {
    # Keep staging on any failure: a failed compensation may need it.
    Write-Warning "Inspect candidate directory if present: $stage"
    throw
}
$autoStartAttempted = $false
try {
    New-Item -ItemType Directory -Path (Split-Path $cfg) -Force | Out-Null
    if (!(Test-Path $cfg)) { Copy-Item -LiteralPath "$src\config.native.yaml" -Destination $cfg }
    if ($AutoStart) {
        $cmd=Get-AuroraRunCommand -InstallPath $dest -ConfigPath $cfg
        $autoStartAttempted = $true
        Set-AuroraAutoStart -RunPath $run -Command $cmd -ExpectedOwnedCommand $cmd
    }
} catch {
    $originalError = $_
    $preserve = $false
    if ($autoStartAttempted) {
        # Unknown registry outcome: avoid deleting binaries an existing Run
        # value may reference. Preserve on inspection failure, too.
        try {
            if (Test-Path -LiteralPath $run) {
                $current = (Get-Item -LiteralPath $run -ErrorAction Stop).GetValue('GlazeWM Ultra Aurora', $null,
                    [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
                $preserve = ($null -ne $current -and $current -ceq $cmd)
            }
        } catch { $preserve = $true }
    }
    if ($preserve) { Write-Warning "Installation retained at ${dest}: AutoStart outcome must be checked manually." }
    else { Write-Warning "Valid package retained at ${dest}; setup did not complete. Inspect configuration/AutoStart; use the verified uninstaller before retrying a fresh install." }
    throw $originalError
}
Write-Host "Installed: $dest"
Write-Host "Config: $cfg"
Write-Host "Start from a normal shell: & '$dest\glazewm.exe' start --config '$cfg'"

# Launch only after installation and AutoStart have committed. A launch
# failure is not a reason to recursively remove a committed installation.
if ($StartNow) {
    try {
        Start-Process -FilePath "$dest\glazewm.exe" -ArgumentList ('start --config "{0}"' -f $cfg) -WorkingDirectory $dest -ErrorAction Stop
    } catch {
        throw "Installation committed at ${dest}; StartNow failed. Start manually. $_"
    }
}
}
