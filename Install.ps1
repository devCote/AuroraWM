[CmdletBinding()]
param([switch]$CreateLocalCertificate,[string]$CertificateThumbprint,[switch]$BuildFromSource,[switch]$InstallSensors)
$ErrorActionPreference='Stop'
$identity=[Security.Principal.WindowsIdentity]::GetCurrent()
if (!([Security.Principal.WindowsPrincipal]::new($identity)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run this installer elevated, using the same desktop account. Start WM afterwards from a normal shell.' }
$dest=Join-Path $env:ProgramFiles 'AuroraWM'
$cfg=Join-Path $HOME '.glzr\glazewm\aurora-final\ultra-preview\config.native.yaml'
$launcher=Join-Path $env:LOCALAPPDATA 'AuroraWM\Start.ps1'
$run='HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runName='AuroraWM Production'
if ((Test-Path $dest) -or (Test-Path (Join-Path $env:ProgramFiles 'GlazeWM Ultra Aurora')) -or (Test-Path (Join-Path $env:LOCALAPPDATA 'GlazeWM-Ultra-Production\Start-AuroraFinal.ps1')) -or (Test-Path $cfg) -or (Test-Path $launcher)) { throw 'Existing WM installation or configuration. Fresh install only; no changes.' }
if (Get-Process glazewm,glazewm-watcher -ErrorAction SilentlyContinue) { throw 'Exit existing WM first.' }
if (Test-Path $run) { $k=Get-Item $run; foreach ($n in 'GlazeWM','GlazeWM Ultra Aurora','GlazeWM Ultra Aurora Production',$runName) { if ($null -ne $k.GetValue($n,$null)) { throw "Existing WM autostart: $n" } } }
foreach ($dll in 'vcruntime140.dll','vcruntime140_1.dll','msvcp140.dll') { if (!(Test-Path "$env:WINDIR\System32\$dll")) { throw 'Install Microsoft Visual C++ x64 Redistributable first: https://aka.ms/vc14/vc_redist.x64.exe' } }
if ($CreateLocalCertificate -and $CertificateThumbprint) { throw 'Choose one certificate option.' }
if (!$CreateLocalCertificate -and $CertificateThumbprint -notmatch '^[0-9A-Fa-f]{40}$') { throw 'Provide -CertificateThumbprint or explicitly authorize -CreateLocalCertificate.' }
$payload=Join-Path $PSScriptRoot 'payload'
if ($BuildFromSource -or !(Test-Path "$payload\build.json")) {
    if (!(Test-Path "$PSScriptRoot\source\Cargo.toml")) { throw 'Source or release payload missing.' }
    $payload=Join-Path $PSScriptRoot ('dist\uiaccess-'+[guid]::NewGuid().ToString('N'))
    $old=$env:RUSTFLAGS
    try { $env:RUSTFLAGS='-D warnings'; & "$PSScriptRoot\source\Build.ps1" -UIAccess -OutputDirectory $payload } finally { $env:RUSTFLAGS=$old }
}
$meta=Get-Content "$payload\build.json" -Raw | ConvertFrom-Json
if ($meta.UIAccess -ne $true) { throw 'UIAccess package required.' }
foreach ($n in 'glazewm.exe','glazewm-cli.exe','glazewm-watcher.exe') { if ((Get-FileHash "$payload\$n").Hash -ne $meta.Hashes.PSObject.Properties[$n].Value) { throw "Package checksum mismatch: $n" } }
if ($CreateLocalCertificate) {
    Write-Host 'Creating a dedicated non-exportable local code-signing key and trusting its public certificate on this PC.' -ForegroundColor Yellow
    $cert=New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=Aurora WM Local Code Signing' -CertStoreLocation 'Cert:\LocalMachine\My' -KeyExportPolicy NonExportable -HashAlgorithm SHA256 -KeyLength 3072 -NotAfter (Get-Date).AddYears(5)
    $cer=Join-Path $env:TEMP ('aurora-'+[guid]::NewGuid().ToString('N')+'.cer')
    try {
        Export-Certificate -Cert $cert -FilePath $cer | Out-Null
        Import-Certificate -FilePath $cer -CertStoreLocation 'Cert:\LocalMachine\Root' | Out-Null
        Import-Certificate -FilePath $cer -CertStoreLocation 'Cert:\LocalMachine\TrustedPublisher' | Out-Null
    } finally { Remove-Item -LiteralPath $cer -ErrorAction SilentlyContinue }
    $CertificateThumbprint=$cert.Thumbprint
}
& "$payload\Install.ps1" -CertificateThumbprint $CertificateThumbprint
. "$dest\PackageTransaction.ps1"
Assert-AuroraPackage $dest $true
New-Item -ItemType Directory -Path (Split-Path $cfg),(Split-Path $launcher) -Force | Out-Null
Copy-Item "$PSScriptRoot\config.example.yaml" $cfg
Copy-Item "$PSScriptRoot\Start.ps1" $launcher
$ps=Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\powershell.exe'
$cmd='"{0}" -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{1}"' -f $ps,$launcher
New-Item -Path $run -Force | Out-Null
New-ItemProperty -Path $run -Name $runName -PropertyType String -Value $cmd | Out-Null
Write-Host 'Installed signed WM. Autostart enabled. Start from normal PowerShell or sign out and in.' -ForegroundColor Green
Write-Host ('powershell.exe -NoProfile -ExecutionPolicy Bypass -File "{0}"' -f $launcher)
if ($InstallSensors) {
    $sensor=Join-Path $PSScriptRoot 'sensors\Install.ps1'
    if (!(Test-Path -LiteralPath $sensor)) { $sensor=Join-Path $PSScriptRoot 'source\sensors\Install.ps1' }
    try {
        if ($BuildFromSource) { & $sensor -InstallDriver -BuildFromSource } else { & $sensor -InstallDriver }
    } catch { Write-Warning "WM installed; optional sensor setup failed: $_. Retry the sensor installer separately." }
} else { Write-Host 'Optional AMD/Intel sensors: use -InstallSensors or run sensors/Install.ps1 -InstallDriver. No SDK required.' }
