function Get-AuroraRunCommand {
    param(
        [Parameter(Mandatory)][string]$InstallPath,
        [Parameter(Mandatory)][string]$ConfigPath
    )

    $exePath = [IO.Path]::GetFullPath((Join-Path $InstallPath 'glazewm.exe'))
    $config = [IO.Path]::GetFullPath($ConfigPath)
    if ($exePath.Contains('"') -or $config.Contains('"')) {
        throw 'AutoStart paths cannot contain a double quote.'
    }

    return '"{0}" start --config "{1}"' -f $exePath, $config
}

function Set-AuroraAutoStart {
    param(
        [Parameter(Mandatory)][string]$RunPath,
        [Parameter(Mandatory)][string]$Command,
        [Parameter(Mandatory)][string]$ExpectedOwnedCommand,
        [scriptblock]$AfterWrite
    )

    if (!(Test-Path -LiteralPath $RunPath)) {
        New-Item -Path $RunPath -ErrorAction Stop | Out-Null
    }
    $key = Get-Item -LiteralPath $RunPath -ErrorAction Stop
    $existing = $key.GetValue('GlazeWM Ultra Aurora', $null,
        [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $exists = $null -ne $existing
    $oldKind = if ($exists) { $key.GetValueKind('GlazeWM Ultra Aurora') }
    if ($exists -and ($oldKind -ne [Microsoft.Win32.RegistryValueKind]::String -or
        $existing -cne $ExpectedOwnedCommand)) {
        throw 'A conflicting Aurora Run value was left unchanged.'
    }

    # Never attempt undo if the write itself reports failure: its outcome may
    # be unknown. Never delete the shared Run key, even when it is empty.
    $wrote = $false
    try {
        New-ItemProperty -LiteralPath $RunPath -Name 'GlazeWM Ultra Aurora' `
            -Value $Command -PropertyType String -Force -ErrorAction Stop | Out-Null
        $wrote = $true
        if ($AfterWrite) { & $AfterWrite }
    }
    catch {
        $originalError = $_
        if ($wrote) {
            try {
                $current = Get-Item -LiteralPath $RunPath -ErrorAction Stop
                $value = $current.GetValue('GlazeWM Ultra Aurora', $null,
                    [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
                # Conditional best-effort compensation, not an atomic CAS.
                if ($null -ne $value -and $value -ceq $Command -and
                    $current.GetValueKind('GlazeWM Ultra Aurora') -eq [Microsoft.Win32.RegistryValueKind]::String) {
                    if ($exists) {
                        New-ItemProperty -LiteralPath $RunPath -Name 'GlazeWM Ultra Aurora' `
                            -Value $existing -PropertyType $oldKind -Force -ErrorAction Stop | Out-Null
                    } else {
                        Remove-ItemProperty -LiteralPath $RunPath -Name 'GlazeWM Ultra Aurora' -ErrorAction Stop
                    }
                } else {
                    Write-Warning 'Run value changed concurrently; compensation skipped.'
                }
            } catch { Write-Warning "AutoStart compensation failed: $_" }
        }
        throw $originalError
    }
}

function Remove-AuroraAutoStart {
    param(
        [Parameter(Mandatory)][string]$RunPath,
        [Parameter(Mandatory)][string]$ExpectedOwnedCommand,
        [switch]$FailOnConflict
    )

    if (!(Test-Path -LiteralPath $RunPath)) { return }
    $key = Get-Item -LiteralPath $RunPath -ErrorAction Stop
    $existing = $key.GetValue('GlazeWM Ultra Aurora', $null,
        [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    if ($null -eq $existing) { return }

    $kind = $key.GetValueKind('GlazeWM Ultra Aurora')
    if ($kind -ne [Microsoft.Win32.RegistryValueKind]::String -or
        $existing -cne $ExpectedOwnedCommand) {
        if ($FailOnConflict) {
            throw 'Conflicting Aurora Run value: uninstall stopped without removing files. Resolve the value manually.'
        }
        Write-Warning 'The GlazeWM Ultra Aurora Run value does not match this installation and was left unchanged.'
        return
    }

    Remove-ItemProperty -LiteralPath $RunPath -Name 'GlazeWM Ultra Aurora' -ErrorAction Stop
}


# Serialize Aurora's own installer/uninstaller across sessions of this user.
# This is cooperative coordination, not a registry security boundary or CAS.
function Invoke-AuroraInstallLock {
    param([Parameter(Mandatory)][scriptblock]$Action)
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $mutex = [Threading.Mutex]::new($false, "Global\GlazeWM.Ultra.Install.$sid")
    $held = $false
    try {
        try { $held = $mutex.WaitOne(15000) }
        catch [Threading.AbandonedMutexException] { $held = $true }
        if (!$held) { throw 'Another Aurora install or uninstall is active.' }
        & $Action
    } finally {
        if ($held) { $mutex.ReleaseMutex() }
        $mutex.Dispose()
    }
}

# Maintenance is deliberately local and user-initiated. The IPC policy does
# not authorize arbitrary clients to stop or reload the UIAccess WM.
function Assert-AuroraStopped {
    param([switch]$WaitForLocalExit)
    $running = @(Get-Process -Name glazewm,glazewm-watcher -ErrorAction SilentlyContinue)
    if (!$running.Count) { return }
    if (!$WaitForLocalExit) {
        throw 'Exit GlazeWM via its tray Exit or configured wm-exit hotkey first. The external IPC exit command is disabled.'
    }
    Write-Host 'Use GlazeWM tray Exit or the configured wm-exit hotkey now. No process will be forcibly terminated.'
    Wait-Process -InputObject $running -Timeout 60 -ErrorAction Stop
    if (Get-Process -Name glazewm,glazewm-watcher -ErrorAction SilentlyContinue) {
        throw 'GlazeWM or Watcher is still running. Maintenance stopped without changing files.'
    }
}
