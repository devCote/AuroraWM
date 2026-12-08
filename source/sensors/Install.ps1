# Optional fresh installation; run as the desktop user with administrator rights.
$ErrorActionPreference='Stop'
$identity=[Security.Principal.WindowsIdentity]::GetCurrent()
if (!([Security.Principal.WindowsPrincipal]::new($identity)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Administrator required.' }
$session=(Get-Process -Id $PID).SessionId
$desktop=@(Get-CimInstance Win32_Process -Filter "Name='explorer.exe' AND SessionId=$session" | Where-Object {(Invoke-CimMethod -InputObject $_ -MethodName GetOwnerSid).Sid -eq $identity.User.Value})
if (!$desktop.Count) { throw 'Use the same Windows account as the interactive desktop.' }
$stage=Join-Path $PSScriptRoot 'stage'
$meta=Get-Content "$stage\BUILD.OK" -Raw -Encoding UTF8 | ConvertFrom-Json
if ((Get-FileHash "$stage\HardwareSensors.exe").Hash -ne $meta.Exe -or (Get-FileHash "$stage\AuroraAmdTemp.dll").Hash -ne $meta.Bridge) { throw 'Build hashes differ.' }
$sdk=(Get-ItemProperty 'HKLM:\SOFTWARE\AMD\RyzenMasterMonitoringSDK').InstallationPath
$pf=[IO.Path]::GetFullPath($env:ProgramFiles).TrimEnd('\')+'\'
if (!([IO.Path]::GetFullPath($sdk).StartsWith($pf,[StringComparison]::OrdinalIgnoreCase)) -or !(Test-Path "$sdk\bin\Platform.dll")) { throw 'Install official AMD SDK under Program Files.' }
$dest=Join-Path $env:ProgramFiles 'Aurora HardwareSensors'
$name='Aurora HardwareSensors'
if ((Test-Path $dest) -or (Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue) -or (Get-Process HardwareSensors -ErrorAction SilentlyContinue)) { throw 'Existing collector found. Do not run two writers.' }
New-Item -ItemType Directory $dest | Out-Null
try {
    Copy-Item "$stage\HardwareSensors.exe","$stage\AuroraAmdTemp.dll" $dest
    if ((Get-FileHash "$dest\HardwareSensors.exe").Hash -ne $meta.Exe -or (Get-FileHash "$dest\AuroraAmdTemp.dll").Hash -ne $meta.Bridge) { throw 'Installed hashes differ.' }
    $action=New-ScheduledTaskAction -Execute "$dest\HardwareSensors.exe" -WorkingDirectory $dest
    $trigger=New-ScheduledTaskTrigger -AtLogOn -User $identity.Name
    $principal=New-ScheduledTaskPrincipal -UserId $identity.Name -LogonType Interactive -RunLevel Highest
    $settings=New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew
    Register-ScheduledTask -TaskName $name -Action $action -Trigger $trigger -Principal $principal -Settings $settings | Out-Null
    Start-ScheduledTask -TaskName $name
    $seen=0; $last=0
    for ($i=0; $i -lt 40; $i++) {
        Start-Sleep -Milliseconds 500
        try {
            $map=[IO.MemoryMappedFiles.MemoryMappedFile]::OpenExisting('Local\YasbHardwareSensorsV1',[IO.MemoryMappedFiles.MemoryMappedFileRights]::Read)
            try { $v=$map.CreateViewAccessor(0,80,[IO.MemoryMappedFiles.MemoryMappedFileAccess]::Read)
                try { $a=$v.ReadInt32(0);[Threading.Thread]::MemoryBarrier();$ver=$v.ReadUInt32(4);$stamp=$v.ReadInt64(8);$mask=$v.ReadUInt32(16);$temp=$v.ReadDouble(32);[Threading.Thread]::MemoryBarrier();$b=$v.ReadInt32(0)
                    $age=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()-$stamp
                    if (($a -band 1) -eq 0 -and $a -eq $b -and $ver -eq 1 -and $stamp -gt $last -and $age -ge -1000 -and $age -le 2500 -and ($mask -band 2) -ne 0 -and $temp -gt 0 -and $temp -le 125) { $last=$stamp;$seen++;Write-Host "CPU: $temp C" }
                } finally {$v.Dispose()}
            } finally {$map.Dispose()}
        } catch [IO.FileNotFoundException] {} catch [UnauthorizedAccessException] {}
        if ($seen -ge 3) {break}
    }
    if ($seen -lt 3) { throw 'Three fresh sensor frames not received.' }
    Write-Host 'Sensor installation verified.' -ForegroundColor Green
} catch {
    Stop-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $name -Confirm:$false -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $dest -Recurse -Force -ErrorAction SilentlyContinue
    throw
}
