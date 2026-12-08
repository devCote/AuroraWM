# The manifest establishes a local package inventory, not publisher authenticity.
# Never execute scripts from the candidate directory during verification.
function Get-AuroraPackageFiles {
    @('glazewm.exe','glazewm-cli.exe','glazewm-watcher.exe','LICENSE.md','Uninstall.ps1','AutoStart.ps1','PackageTransaction.ps1','Rollback.ps1')
}
function Assert-AuroraPlainDirectory {
    param([Parameter(Mandatory)][string]$Path)
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction Stop
    if (!$item.PSIsContainer -or $item.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw "Not a plain directory: $Path"
    }
}
function Get-AuroraPackageHashes {
    param([Parameter(Mandatory)][string]$Path)
    Assert-AuroraPlainDirectory $Path
    $hashes = [ordered]@{}
    foreach ($name in (Get-AuroraPackageFiles)) {
        $file = Get-Item -LiteralPath (Join-Path $Path $name) -Force -ErrorAction Stop
        if ($file.PSIsContainer -or $file.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
            throw "Invalid package entry: $name"
        }
        $hashes[$name] = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
    }
    return $hashes
}
function Write-AuroraPackageManifest {
    param([string]$Path,[bool]$UIAccess,[string]$CertificateThumbprint)
    $manifest = [ordered]@{ Schema=1; Product='GlazeWM Ultra Aurora'; UIAccess=$UIAccess; CertificateThumbprint=$CertificateThumbprint; Hashes=(Get-AuroraPackageHashes $Path) }
    $manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $Path 'installation.json') -Encoding UTF8 -ErrorAction Stop
}
function Assert-AuroraPackage {
    param([string]$Path,[bool]$UIAccess)
    Assert-AuroraPlainDirectory $Path
    $allowed = @(Get-AuroraPackageFiles) + 'installation.json'
    foreach ($entry in Get-ChildItem -LiteralPath $Path -Force) {
        if ($entry.PSIsContainer -or $entry.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint) -or $entry.Name -notin $allowed) {
            throw "Unexpected installed file: $($entry.Name). Left untouched."
        }
    }
    $manifest = Get-Content -LiteralPath (Join-Path $Path 'installation.json') -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    if ($manifest.Schema -ne 1 -or $manifest.Product -cne 'GlazeWM Ultra Aurora' -or $manifest.UIAccess -isnot [bool] -or $manifest.UIAccess -ne $UIAccess) {
        throw "Unrecognized or incompatible installation manifest: $Path"
    }
    $hashes = Get-AuroraPackageHashes $Path
    foreach ($name in $hashes.Keys) {
        $expected = $manifest.Hashes.PSObject.Properties[$name]
        if (!$expected -or $expected.Value -ne $hashes[$name]) { throw "Installed hash mismatch: $name" }
        if ($UIAccess -and $name.EndsWith('.exe')) {
            $signature = Get-AuthenticodeSignature -LiteralPath (Join-Path $Path $name)
            if ($signature.Status -ne 'Valid' -or !$signature.SignerCertificate -or $signature.SignerCertificate.Thumbprint -ne $manifest.CertificateThumbprint) {
                throw "Invalid installed signature: $name"
            }
        }
    }
}
# Both directories must be siblings on the same volume. No removal or overwrite.
# If the second rename fails, restore the old package. On compensation failure
# leave the backup intact and print both exact paths for manual recovery.
function Switch-AuroraPackage {
    param([string]$Destination,[string]$Candidate,[bool]$UIAccess,[scriptblock]$BeforePromote)
    $dest = [IO.Path]::GetFullPath($Destination)
    $stage = [IO.Path]::GetFullPath($Candidate)
    if ($dest -eq $stage -or (Split-Path -Parent $dest) -ne (Split-Path -Parent $stage)) { throw 'Candidate must be a distinct sibling directory.' }
    Assert-AuroraPlainDirectory (Split-Path -Parent $dest)
    Assert-AuroraPackage $dest $UIAccess
    Assert-AuroraPackage $stage $UIAccess
    $backup = "$dest.previous-$([guid]::NewGuid().ToString('N'))"
    [IO.Directory]::Move($dest,$backup)
    try {
        if ($BeforePromote) { & $BeforePromote }
        [IO.Directory]::Move($stage,$dest)
    } catch {
        $original = $_
        try { [IO.Directory]::Move($backup,$dest) }
        catch { throw "Package swap failed and automatic recovery failed. Original: $backup ; Candidate: $stage ; Destination: $dest. Do not delete these directories. $_" }
        throw $original
    }
    return $backup
}

# Recover only the missing destination of an interrupted transaction.
# The operator must identify the exact previous package, never a guessed
# newest backup. Keep every other candidate/backup untouched.
function Restore-AuroraMissingPackage {
    param([string]$Destination,[string]$BackupDirectory,[bool]$UIAccess)
    $dest=[IO.Path]::GetFullPath($Destination)
    $backup=[IO.Path]::GetFullPath($BackupDirectory)
    $parent=Split-Path -Parent $dest
    $prefix="$dest.previous-"
    Assert-AuroraPlainDirectory $parent
    if ((Split-Path -Parent $backup) -ne $parent -or
        !$backup.StartsWith($prefix,[StringComparison]::OrdinalIgnoreCase) -or
        $backup.Substring($prefix.Length) -notmatch '^[0-9a-fA-F]{32}$') {
        throw 'Select an explicit sibling .previous-<32 hex digits> package.'
    }
    if (Test-Path -LiteralPath $dest) { throw 'Destination exists. Use normal verified rollback instead.' }
    Assert-AuroraPackage $backup $UIAccess
    # Directory.Move never replaces an existing destination.
    [IO.Directory]::Move($backup,$dest)
    Assert-AuroraPackage $dest $UIAccess
}
