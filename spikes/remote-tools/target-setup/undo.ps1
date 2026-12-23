#Requires -RunAsAdministrator
# Reverses setup.ps1 from its state file. Safe to run again if an item could not be reversed.
[CmdletBinding()]
param(
    [string]$StateFile = 'C:\ProgramData\workcell-remote-tools-spike\state.json',
    [switch]$KeepWorkRoot
)

$ErrorActionPreference = 'Stop'

$state = Get-Content -LiteralPath $StateFile -Raw | ConvertFrom-Json
$capability = 'OpenSSH.Server~~~~0.0.1.0'
$sshDir = Join-Path $env:ProgramData 'ssh'
$sshdConfig = Join-Path $sshDir 'sshd_config'
$builtinRule = 'OpenSSH-Server-In-TCP'
$rulePrefix = 'workcell-remote-tools-spike'
$stateDir = Split-Path -Parent $StateFile
$backup = Join-Path $stateDir 'sshd_config.backup'
$account = $state.account
$keyFile = Join-Path $sshDir "spike_authorized_keys_$($account.ToLowerInvariant())"
$profileDir = Join-Path "$env:SystemDrive\Users" $account

$removed = New-Object System.Collections.Generic.List[string]
$restored = New-Object System.Collections.Generic.List[string]
$left = New-Object System.Collections.Generic.List[string]
$failed = New-Object System.Collections.Generic.List[string]

# Runs one reversal and carries on if it fails. Item names go into a report: no paths in them.
function Invoke-UndoStep($Done, [string]$Item, [scriptblock]$Action) {
    Write-Host "Undo: $Item"
    try {
        & $Action
        $Done.Add($Item)
    } catch {
        Write-Warning "$Item failed: $_"
        $failed.Add($Item)
    }
}

# Remove-Item in Windows PowerShell can follow junctions out of the tree; rd does not.
function Remove-Tree([string]$Path) {
    cmd.exe /c rd /s /q $Path
    if (Test-Path -LiteralPath $Path) { throw 'the directory is still there' }
}

$user = Get-LocalUser -Name $account -ErrorAction SilentlyContinue
$sid = if ($user) { $user.SID.Value } else { $state.accountSid }

if (Get-Service -Name sshd -ErrorAction SilentlyContinue) {
    Invoke-UndoStep $restored 'sshd service stopped' { Stop-Service -Name sshd -Force }
}

if (Get-NetFirewallRule -DisplayName "$rulePrefix*" -ErrorAction SilentlyContinue) {
    Invoke-UndoStep $removed 'spike firewall rules' {
        Remove-NetFirewallRule -DisplayName "$rulePrefix*"
    }
}

if ($state.builtinRuleEnabled -and
    (Get-NetFirewallRule -Name $builtinRule -ErrorAction SilentlyContinue)) {
    Invoke-UndoStep $restored "built-in SSH firewall rule, enabled=$($state.builtinRuleEnabled)" {
        Set-NetFirewallRule -Name $builtinRule -Enabled $state.builtinRuleEnabled
    }
}

if ($state.sshdConfigExisted) {
    Invoke-UndoStep $restored 'sshd_config from backup' {
        Copy-Item -LiteralPath $backup -Destination $sshdConfig -Force
    }
} elseif (Test-Path -LiteralPath $sshdConfig) {
    Invoke-UndoStep $removed 'sshd_config' { Remove-Item -LiteralPath $sshdConfig -Force }
}

if (Test-Path -LiteralPath $keyFile) {
    Invoke-UndoStep $removed 'authorized key file' { Remove-Item -LiteralPath $keyFile -Force }
}

if ($state.capabilityInstalled) {
    $left.Add('OpenSSH server capability (installed before setup)')
    if ($state.serviceStartType) {
        Invoke-UndoStep $restored 'sshd start type and running state' {
            Set-Service -Name sshd -StartupType $state.serviceStartType
            if ($state.serviceStatus -eq 'Running') { Start-Service -Name sshd }
        }
    }
} else {
    if ((Get-WindowsCapability -Online -Name $capability).State -ne 'NotPresent') {
        Invoke-UndoStep $removed 'OpenSSH server capability (a restart may be needed)' {
            Remove-WindowsCapability -Online -Name $capability | Out-Null
        }
    }
    # The built-in rule came with the capability.
    if (-not $state.builtinRuleEnabled -and
        (Get-NetFirewallRule -Name $builtinRule -ErrorAction SilentlyContinue)) {
        Invoke-UndoStep $removed 'built-in SSH firewall rule' {
            Remove-NetFirewallRule -Name $builtinRule
        }
    }
    if (-not $state.sshDirExisted -and (Test-Path -LiteralPath $sshDir)) {
        Invoke-UndoStep $removed 'OpenSSH data directory (host keys, logs)' { Remove-Tree $sshDir }
    }
}

# Processes of the account keep its profile loaded and would outlive it.
$processes = Get-Process -IncludeUserName |
    Where-Object { $_.UserName -eq "$env:COMPUTERNAME\$account" }
if ($processes) {
    Invoke-UndoStep $removed "running processes of $account" {
        $processes | Stop-Process -Force
        $processes | Wait-Process -Timeout 30
    }
}

if ($user) {
    Invoke-UndoStep $removed "local account $account" { Remove-LocalUser -Name $account }
}

if ($sid) {
    $userProfile = Get-CimInstance -ClassName Win32_UserProfile -Filter "SID='$sid'"
    if ($userProfile) {
        Invoke-UndoStep $removed "profile of $account" {
            $userProfile | Remove-CimInstance
        }
    }
    if (-not $state.profileDirExisted -and (Test-Path -LiteralPath $profileDir) -and
        -not (Get-CimInstance -ClassName Win32_UserProfile -Filter "SID='$sid'")) {
        Invoke-UndoStep $removed "profile directory of $account" { Remove-Tree $profileDir }
    }
}

if (Test-Path -LiteralPath $state.workRoot) {
    if ($state.workRootExisted -or $KeepWorkRoot) {
        $left.Add('work root (existed before setup, or -KeepWorkRoot)')
        if ($sid) {
            Invoke-UndoStep $removed "work root access of $account" {
                icacls.exe $state.workRoot /remove:g "*$sid" | Out-Null
                if ($LASTEXITCODE -ne 0) { throw 'icacls failed' }
            }
        }
    } else {
        Invoke-UndoStep $removed 'work root' { Remove-Tree $state.workRoot }
    }
}

if ($failed.Count -eq 0) {
    Invoke-UndoStep $removed 'spike state file and backup' {
        if (Test-Path -LiteralPath $backup) { Remove-Item -LiteralPath $backup -Force }
        Remove-Item -LiteralPath $StateFile -Force
        if (-not (Get-ChildItem -LiteralPath $stateDir -Force)) {
            Remove-Item -LiteralPath $stateDir
        }
    }
} else {
    $left.Add('spike state file and backup (kept so that undo.ps1 can run again)')
}
foreach ($item in $failed) { $left.Add("$item (FAILED, see the warning above)") }

Write-Host ''
Write-Host 'Removed:'
foreach ($item in $removed) { Write-Host "  $item" }
Write-Host 'Restored:'
foreach ($item in $restored) { Write-Host "  $item" }
Write-Host 'Left in place:'
foreach ($item in $left) { Write-Host "  $item" }
if ($failed.Count -gt 0) { exit 1 }
