[CmdletBinding()]
param([switch]$InstallDriver,[switch]$BuildFromSource)
$ErrorActionPreference='Stop'
$identity=[Security.Principal.WindowsIdentity]::GetCurrent()
if (!([Security.Principal.WindowsPrincipal]::new($identity)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run as administrator using the same desktop account.' }
if (![Environment]::Is64BitProcess) { throw '64-bit PowerShell required.' }
$session=(Get-Process -Id $PID).SessionId
$desktop=@(Get-CimInstance Win32_Process -Filter "Name='explorer.exe' AND SessionId=$session" | Where-Object {(Invoke-CimMethod -InputObject $_ -MethodName GetOwnerSid).Sid -eq $identity.User.Value})
if (!$desktop.Count) { throw 'Run in your interactive desktop session, not another account.' }
$cpu=@(Get-CimInstance Win32_Processor)
if ($cpu.Count -ne 1 -or $cpu[0].Manufacturer -notin @('AuthenticAMD','GenuineIntel')) { throw 'This pilot supports single-socket x64 AMD/Intel systems only.' }
Write-Host "CPU: $($cpu[0].Name)"
# Recognize the original deployed collector as well as fresh Aurora installations.
$auroraDest=Join-Path $env:ProgramFiles 'Aurora HardwareSensors'
$legacyDest=Join-Path $env:ProgramFiles 'YASB-HardwareSensors'
$auroraTask=Get-ScheduledTask -TaskName 'Aurora HardwareSensors' -TaskPath '\' -ErrorAction SilentlyContinue
$legacyTask=Get-ScheduledTask -TaskName 'YASB HardwareSensors' -TaskPath '\' -ErrorAction SilentlyContinue
if ($auroraTask -and $legacyTask) { throw 'Both known collector tasks exist; refusing to choose between them.' }
if ($legacyTask) {
    $dest=$legacyDest; $name='YASB HardwareSensors'; $task=$legacyTask
    Write-Host 'Recognized legacy YASB collector. Migrating in place; preserving its task.'
} else {
    $dest=$auroraDest; $name='Aurora HardwareSensors'; $task=$auroraTask
}
$exe=Join-Path $dest 'HardwareSensors.exe'
foreach ($path in @($dest,$exe,(Join-Path $dest 'AMDFamily17.bin'),(Join-Path $dest 'IntelMSR.bin'))) {
    if ((Test-Path -LiteralPath $path) -and ((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Unexpected reparse point: $path" }
}
if ($task) {
    $a=@($task.Actions)
    if ($a.Count -ne 1 -or $a[0].Execute.Trim('"') -ne $exe -or $a[0].Arguments -or ($a[0].WorkingDirectory -and $a[0].WorkingDirectory.Trim('"').TrimEnd('\') -ne $dest) -or !(Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'Unexpected existing task; no changes.' }
    $uid=$task.Principal.UserId
    if ($uid -ne $identity.User.Value -and $uid -ne $identity.Name) {
        try { $sid=([Security.Principal.NTAccount]::new($uid)).Translate([Security.Principal.SecurityIdentifier]).Value } catch { throw 'Cannot verify task owner.' }
        if ($sid -ne $identity.User.Value) { throw 'Collector belongs to another user.' }
    }
    if ($task.Principal.RunLevel -ne 'Highest' -or $task.Principal.LogonType -ne 'Interactive' -or $task.State -eq 'Disabled') { throw 'Unexpected collector task privileges or disabled state.' }
} elseif (Test-Path -LiteralPath $dest) { throw 'Existing collector directory without expected task. No changes.' }
function Assert-KnownWriters {
    $writers=@(Get-CimInstance Win32_Process -Filter "Name='HardwareSensors.exe'")
    if ($writers.Count -gt 1) { throw 'Multiple collectors found; no changes.' }
    foreach ($p in $writers) {
        if (!$task -or $p.ExecutablePath -ne $exe -or $p.SessionId -ne $session -or (Invoke-CimMethod -InputObject $p -MethodName GetOwnerSid).Sid -ne $identity.User.Value) { throw 'Another sensor writer exists; no changes.' }
    }
}
Assert-KnownWriters
$work=Join-Path $env:TEMP ('AuroraPawnIO-'+[guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
function Fetch-Verified([string]$Url,[string]$Out,[string]$Hash) {
    [Net.ServicePointManager]::SecurityProtocol=[Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $Out
    if ((Get-FileHash -LiteralPath $Out -Algorithm SHA256).Hash -ne $Hash) { throw "SHA256 mismatch: $Out" }
}
function Read-Frame {
    try {
        $m=[IO.MemoryMappedFiles.MemoryMappedFile]::OpenExisting('Local\YasbHardwareSensorsV1',[IO.MemoryMappedFiles.MemoryMappedFileRights]::Read)
        try { $v=$m.CreateViewAccessor(0,80,[IO.MemoryMappedFiles.MemoryMappedFileAccess]::Read)
            try {
                $a=$v.ReadInt32(0); [Threading.Thread]::MemoryBarrier()
                $ver=$v.ReadUInt32(4); $stamp=$v.ReadInt64(8); $mask=$v.ReadUInt32(16); $temp=$v.ReadDouble(32)
                [Threading.Thread]::MemoryBarrier(); $b=$v.ReadInt32(0)
                $age=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()-$stamp
                if (($a -band 1) -eq 0 -and $a -eq $b -and $ver -eq 1 -and $age -ge -1000 -and $age -le 2500 -and ($mask -band 2) -ne 0 -and $temp -gt 0 -and $temp -le 125) { return [pscustomobject]@{Stamp=$stamp;Temp=$temp} }
            } finally { $v.Dispose() }
        } finally { $m.Dispose() }
    } catch [IO.FileNotFoundException] {} catch [UnauthorizedAccessException] {}
}
function Wait-CollectorStopped {
    for ($i=0;$i -lt 30;$i++) {
        if (!(Get-CimInstance Win32_Process -Filter "Name='HardwareSensors.exe'")) { return }
        Start-Sleep -Milliseconds 300
    }
    throw 'Collector still running; refusing to replace its files.'
}
try {
    $dll=Join-Path $env:ProgramFiles 'PawnIO\PawnIOLib.dll'
    if (!(Test-Path -LiteralPath $dll)) {
        if (!$InstallDriver) { throw 'PawnIO missing. Re-run with -InstallDriver to open the verified official installer.' }
        Write-Host 'Downloading official PawnIO 2.2.0. Review the setup options; keep its normal administrator-only access.'
        $setup=Join-Path $work 'PawnIO_setup.exe'
        Fetch-Verified 'https://github.com/namazso/PawnIO.Setup/releases/download/2.2.0/PawnIO_setup.exe' $setup '1f519a22e47187f70a1379a48ca604981c4fcf694f4e65b734aaa74a9fba3032'
        if ((Get-AuthenticodeSignature -LiteralPath $setup).Status -ne 'Valid') { throw 'PawnIO installer signature is not valid.' }
        $r=Start-Process -FilePath $setup -Wait -PassThru
        if ($r.ExitCode -ne 0) { throw "PawnIO setup exit: $($r.ExitCode). If reboot is required, reboot and rerun." }
        if (!(Test-Path -LiteralPath $dll)) { throw 'PawnIOLib.dll not found after setup.' }
    }
    # Driver enforces module signatures. Pin the complete official module archive as well.
    $modzip=Join-Path $work 'modules.zip'
    Fetch-Verified 'https://github.com/namazso/PawnIO.Modules/releases/download/0.2.11/release_0_2_11.zip' $modzip '43608cb89bc84247fef1368a139013f7d043e17db6d6c8dfc9b46bf0905a81f4'
    Expand-Archive -LiteralPath $modzip -DestinationPath "$work\modules"
    foreach ($n in 'AMDFamily17.bin','IntelMSR.bin') {
        $f=@(Get-ChildItem -LiteralPath "$work\modules" -Recurse -File -Filter $n)
        if ($f.Count -ne 1) { throw "Expected one module: $n" }
        Copy-Item -LiteralPath $f[0].FullName -Destination "$work\$n"
    }
    if (!$BuildFromSource -and (Test-Path "$PSScriptRoot\stage\HardwareSensors.exe")) {
        $meta=Get-Content "$PSScriptRoot\stage\BUILD.OK" -Raw | ConvertFrom-Json
        if ((Get-FileHash "$PSScriptRoot\stage\HardwareSensors.exe").Hash -ne $meta.Exe -or (Get-FileHash "$PSScriptRoot\main.rs").Hash -ne $meta.Source) { throw 'Release hash mismatch.' }
        Copy-Item "$PSScriptRoot\stage\HardwareSensors.exe" "$work\HardwareSensors.exe"
    } else {
        Write-Host 'Compiling native Rust collector (no tests) ...'
        & rustc +nightly --edition=2021 --target x86_64-pc-windows-msvc -D warnings -C opt-level=3 -C lto=fat -C codegen-units=1 -C panic=abort -C strip=symbols "$PSScriptRoot\main.rs" -o "$work\HardwareSensors.exe"
        if ($LASTEXITCODE -ne 0 -or !(Test-Path "$work\HardwareSensors.exe")) { throw 'Collector build failed; existing collector unchanged.' }
    }
    # Recheck after the potentially lengthy download/build, before touching the active collector.
    Assert-KnownWriters
    $before=Read-Frame
    if ($before) { Write-Host ('Previous CPU temperature: {0:F2} C (not simultaneous)' -f $before.Temp) }
    $backup=$null; $created=$false; $changed=$false; $stopped=$false
    $files=@('HardwareSensors.exe','AMDFamily17.bin','IntelMSR.bin')
    try {
        if ($task) {
            $backup=Join-Path $dest ('backup-before-pawnio-'+(Get-Date -Format yyyyMMdd-HHmmss-fff))
            New-Item -ItemType Directory -Path $backup | Out-Null
            foreach ($n in $files) { if (Test-Path -LiteralPath "$dest\$n") { Copy-Item -LiteralPath "$dest\$n" -Destination $backup } }
            if (!(Test-Path "$backup\HardwareSensors.exe") -or (Get-FileHash "$backup\HardwareSensors.exe").Hash -ne (Get-FileHash $exe).Hash) { throw 'Backup verification failed.' }
            Write-Host "Backup: $backup"
            $stopped=$true
            Stop-ScheduledTask -InputObject $task
            Wait-CollectorStopped
        } else { New-Item -ItemType Directory -Path $dest | Out-Null; $created=$true }
        $changed=$true
        foreach ($n in $files) {
            Copy-Item -LiteralPath "$work\$n" -Destination "$dest\$n" -Force
            if ((Get-FileHash "$work\$n").Hash -ne (Get-FileHash "$dest\$n").Hash) { throw "Copy verification failed: $n" }
        }
        if (Test-Path "$dest\rust-sensors-error.txt") { Remove-Item -LiteralPath "$dest\rust-sensors-error.txt" -Force }
        if (!$task) {
            $action=New-ScheduledTaskAction -Execute $exe -WorkingDirectory $dest
            $trigger=New-ScheduledTaskTrigger -AtLogOn -User $identity.Name
            $principal=New-ScheduledTaskPrincipal -UserId $identity.Name -LogonType Interactive -RunLevel Highest
            $settings=New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew
            Register-ScheduledTask -TaskName $name -TaskPath '\' -Action $action -Trigger $trigger -Principal $principal -Settings $settings | Out-Null
        }
        $start=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        Start-ScheduledTask -TaskName $name -TaskPath '\'
        $seen=0; $last=$start
        for ($i=0;$i -lt 50;$i++) {
            Start-Sleep -Milliseconds 500
            $frame=Read-Frame
            if ($frame -and $frame.Stamp -gt $last) {
                $last=$frame.Stamp; $seen++
                Write-Host ('PawnIO CPU: {0:F2} C' -f $frame.Temp)
                if ($seen -ge 3) { break }
            }
        }
        if ($seen -lt 3 -or !(Get-CimInstance Win32_Process -Filter "Name='HardwareSensors.exe'" | Where-Object {$_.ExecutablePath -eq $exe -and $_.SessionId -eq $session})) {
            if (Test-Path "$dest\rust-sensors-error.txt") { Write-Warning (Get-Content "$dest\rust-sensors-error.txt" -Raw) }
            throw 'No verified fresh temperature samples. Rolling back.'
        }
    } catch {
        $failure=$_
        if ($changed) {
            Stop-ScheduledTask -TaskName $name -TaskPath '\' -ErrorAction SilentlyContinue
            Wait-CollectorStopped
            if ($backup) {
                foreach ($n in $files) {
                    if (Test-Path "$backup\$n") { Copy-Item -LiteralPath "$backup\$n" -Destination "$dest\$n" -Force }
                    elseif (Test-Path "$dest\$n") { Remove-Item -LiteralPath "$dest\$n" -Force }
                }
            } elseif ($created) {
                Unregister-ScheduledTask -TaskName $name -TaskPath '\' -Confirm:$false -ErrorAction SilentlyContinue
                Remove-Item -LiteralPath $dest -Recurse -Force
            }
        }
        if ($task -and $stopped) { Start-ScheduledTask -TaskName $name -TaskPath '\' }
        throw $failure
    }
    Write-Host '[PASS] PawnIO collector installed. Three fresh temperature samples.' -ForegroundColor Green
    Write-Host "Active collector: $exe"
    Write-Host "Scheduled task: $name"
    if ($backup) { Write-Host "Rollback files: $backup" }
    Write-Host 'No AMD SDK is required.'
} finally { Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue }
