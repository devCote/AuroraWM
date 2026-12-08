[CmdletBinding()]
param([switch]$UIAccess, [string]$OutputDirectory, [switch]$Offline)
$ErrorActionPreference = 'Stop'
$target = 'x86_64-pc-windows-msvc'
if (!$env:VERSION_NUMBER) { $env:VERSION_NUMBER = '1.0.0' }
if (!$env:CARGO_PROFILE_RELEASE_LTO) { $env:CARGO_PROFILE_RELEASE_LTO = 'thin' }
if (!$env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $PSScriptRoot 'target' }
if (!$OutputDirectory) {
    $folder = if ($UIAccess) { 'dist-uiaccess' } else { 'dist' }
    $OutputDirectory = Join-Path $PSScriptRoot $folder
}
$out = [IO.Path]::GetFullPath($OutputDirectory)
$flags = @()
if ($Offline) { $flags += '--offline' }
if ($UIAccess) { $flags += @('--features','wm/ui_access') }

function Get-Sha256($file) {
    $sha = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($file)
    try { [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-','') }
    finally { $stream.Dispose(); $sha.Dispose() }
}

Push-Location $PSScriptRoot
try {
    & {
        $ErrorActionPreference = 'Continue'
        $PSNativeCommandUseErrorActionPreference = $false
        & cargo build --locked --release --target $target --workspace @flags 2>&1
        if ($LASTEXITCODE -ne 0) { throw "Cargo build exit $LASTEXITCODE" }
    }
    [IO.Directory]::CreateDirectory($out) | Out-Null
    $files = [ordered]@{
        'LICENSE.md'='LICENSE.md'; 'README.md'='README.md'; 'README.ru.md'='README.ru.md';
        'ROADMAP.md'='ROADMAP.md';
        'config.native.yaml'='resources/assets/sample-config.yaml'; 'Install.ps1'='Install.ps1';
        'AutoStart.ps1'='AutoStart.ps1'; 'Uninstall.ps1'='Uninstall.ps1';
        'PackageTransaction.ps1'='PackageTransaction.ps1'; 'Rollback.ps1'='Rollback.ps1'
    }
    $binaries = @('glazewm.exe','glazewm-cli.exe','glazewm-watcher.exe')
    $targetDir = Join-Path $env:CARGO_TARGET_DIR "$target/release"
    foreach ($name in $binaries) { $files[$name] = Join-Path $targetDir $name }
    $allowed = @($files.Keys) + @('build.json','SHA256SUMS.txt','UIACCESS-UNSIGNED.txt')
    foreach ($entry in Get-ChildItem -LiteralPath $out -Force) {
        if ($entry.PSIsContainer -or $entry.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint) -or $entry.Name -notin $allowed) {
            throw "Unexpected artifact entry $($entry.Name). Select an empty output directory."
        }
    }
    $warningPath = Join-Path $out 'UIACCESS-UNSIGNED.txt'
    if (!$UIAccess -and (Test-Path -LiteralPath $warningPath)) { throw 'Use a separate directory for the standard package.' }
    foreach ($name in $files.Keys) { Copy-Item -LiteralPath $files[$name] -Destination (Join-Path $out $name) -Force }
    $hashes = [ordered]@{}
    foreach ($name in $binaries) { $hashes[$name] = Get-Sha256 (Join-Path $out $name) }
    @{UIAccess=[bool]$UIAccess;Hashes=$hashes} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $out 'build.json') -Encoding UTF8
    if ($UIAccess) {
        'Unsigned UIAccess build. Windows requires a trusted signature and an approved secure installation location before normal launch.' |
            Set-Content -LiteralPath $warningPath -Encoding ASCII
    }
    $checksumFiles = @($files.Keys) + 'build.json'
    if ($UIAccess) { $checksumFiles += 'UIACCESS-UNSIGNED.txt' }
    $checksumFiles | ForEach-Object { "$(Get-Sha256 (Join-Path $out $_))  $_" } |
        Set-Content -LiteralPath (Join-Path $out 'SHA256SUMS.txt') -Encoding ASCII
    Write-Host "BUILD PASS $out"
} finally { Pop-Location }
