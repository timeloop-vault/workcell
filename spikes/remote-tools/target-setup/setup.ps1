#Requires -RunAsAdministrator
# Prepares a Windows 11 machine as the target of the remote-tools spike. undo.ps1 reverses it.
[CmdletBinding()]
param(
    [ValidatePattern('^[A-Za-z0-9_-]{1,20}$')]
    [string]$Account = 'wcspike',
    [Parameter(Mandatory = $true)]
    [string]$AuthorizedKeyFile,
    [Parameter(Mandatory = $true)]
    [string]$AllowFrom,
    [string]$WorkRoot = 'C:\spike-work',
    [int]$ToolPort = 47100,
    [string]$StateFile = 'C:\ProgramData\workcell-remote-tools-spike\state.json',
    [switch]$ExistingSshd
)

$ErrorActionPreference = 'Stop'

$capability = 'OpenSSH.Server~~~~0.0.1.0'
$sshDir = Join-Path $env:ProgramData 'ssh'
$sshdConfig = Join-Path $sshDir 'sshd_config'
$sshd = Join-Path $env:SystemRoot 'System32\OpenSSH\sshd.exe'
$builtinRule = 'OpenSSH-Server-In-TCP'
$rulePrefix = 'workcell-remote-tools-spike'
$stateDir = Split-Path -Parent $StateFile
$backup = Join-Path $stateDir 'sshd_config.backup'
# sshd on Windows compares user names in lower case.
$sshUser = $Account.ToLowerInvariant()
$keyName = "spike_authorized_keys_$sshUser"
$keyFile = Join-Path $sshDir $keyName

Write-Host '1. Checking that setup can run'
if (Test-Path -LiteralPath $StateFile) { throw 'State file exists: setup already ran. Run undo.ps1.' }
if ($AllowFrom.Trim() -in 'Any', '*', '0.0.0.0/0') {
    throw '-AllowFrom must name the cell subnet, not every address.'
}
if (-not $ExistingSshd -and ((Test-Path -LiteralPath $sshdConfig) -or
        (Get-Service -Name sshd -ErrorAction SilentlyContinue))) {
    throw ('An SSH server is already set up. Setup would restrict SSH logins to the spike ' +
        'account, turn password login off and restart sshd. Pass -ExistingSshd to accept that.')
}
if (Get-LocalUser -Name $Account -ErrorAction SilentlyContinue) {
    throw "Local account $Account already exists."
}
# The state directory gets a restricted ACL below, so never take over a directory in use.
if ((Test-Path -LiteralPath $stateDir) -and (Get-ChildItem -LiteralPath $stateDir -Force)) {
    throw 'The state file directory exists and is not empty.'
}
$publicKey = (Get-Content -LiteralPath $AuthorizedKeyFile -Raw).Trim()
if ($publicKey -notmatch '^(ssh-|ecdsa-|sk-)') { throw 'Not an OpenSSH public key file.' }

Write-Host '2. Recording the current state'
$service = Get-Service -Name sshd -ErrorAction SilentlyContinue
$rule = Get-NetFirewallRule -Name $builtinRule -ErrorAction SilentlyContinue
$state = [ordered]@{
    account             = $Account
    accountSid          = $null
    authorizedKeyFile   = $AuthorizedKeyFile
    allowFrom           = $AllowFrom
    workRoot            = $WorkRoot
    toolPort            = $ToolPort
    capabilityInstalled = (Get-WindowsCapability -Online -Name $capability).State -eq 'Installed'
    serviceStartType    = if ($service) { [string]$service.StartType } else { $null }
    serviceStatus       = if ($service) { [string]$service.Status } else { $null }
    sshDirExisted       = Test-Path -LiteralPath $sshDir
    sshdConfigExisted   = Test-Path -LiteralPath $sshdConfig
    builtinRuleEnabled  = if ($rule) { [string]$rule.Enabled } else { $null }
    workRootExisted     = Test-Path -LiteralPath $WorkRoot
    profileDirExisted   = Test-Path -LiteralPath (Join-Path "$env:SystemDrive\Users" $Account)
}
New-Item -ItemType Directory -Force -Path $stateDir | Out-Null
icacls.exe $stateDir /setowner '*S-1-5-32-544' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'icacls could not set the state directory owner.' }
icacls.exe $stateDir /inheritance:r /grant '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' |
    Out-Null
if ($LASTEXITCODE -ne 0) { throw 'icacls could not restrict the state directory.' }
if ($state.sshdConfigExisted) { Copy-Item -LiteralPath $sshdConfig -Destination $backup }
$state | ConvertTo-Json | Set-Content -LiteralPath $StateFile -Encoding UTF8

Write-Host "3. Creating the local account $Account"
$password = Read-Host -Prompt "Password for the new account $Account" -AsSecureString
$user = New-LocalUser -Name $Account -Password $password -PasswordNeverExpires `
    -Description 'workcell remote-tools spike, temporary'
$state.accountSid = $user.SID.Value
$state | ConvertTo-Json | Set-Content -LiteralPath $StateFile -Encoding UTF8
Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $user

Write-Host '4. Installing the OpenSSH server capability if absent'
if (-not $state.capabilityInstalled) {
    Add-WindowsCapability -Online -Name $capability | Out-Null
}
# Closed before sshd first starts: this rule admits any remote address.
if (Get-NetFirewallRule -Name $builtinRule -ErrorAction SilentlyContinue) {
    Disable-NetFirewallRule -Name $builtinRule
}

Write-Host '5. Writing the authorized key file'
New-Item -ItemType Directory -Force -Path $sshDir | Out-Null
Set-Content -LiteralPath $keyFile -Value $publicKey -Encoding Ascii
icacls.exe $keyFile /setowner '*S-1-5-32-544' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'icacls could not set the key file owner.' }
icacls.exe $keyFile /inheritance:r /grant '*S-1-5-32-544:F' '*S-1-5-18:F' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'icacls could not restrict the key file.' }

Write-Host '6. Editing sshd_config'
Set-Service -Name sshd -StartupType Manual
if (-not (Test-Path -LiteralPath $sshdConfig)) {
    # The first start generates sshd_config and the host keys.
    Start-Service -Name sshd
    Stop-Service -Name sshd
}
$original = [System.IO.File]::ReadAllText($sshdConfig)
# At the top: global keywords must precede any Match block, and the first value wins.
$globalBlock = @(
    '# BEGIN workcell-remote-tools-spike'
    "AllowUsers $sshUser"
    'PasswordAuthentication no'
    'PubkeyAuthentication yes'
    '# END workcell-remote-tools-spike'
) -join "`r`n"
$matchBlock = @(
    '# BEGIN workcell-remote-tools-spike'
    "Match User $sshUser"
    "    AuthorizedKeysFile __PROGRAMDATA__/ssh/$keyName"
    '# END workcell-remote-tools-spike'
) -join "`r`n"
$edited = $globalBlock + "`r`n" + $original.TrimEnd() + "`r`n" + $matchBlock + "`r`n"
[System.IO.File]::WriteAllText($sshdConfig, $edited)
& $sshd -t -f $sshdConfig
if ($LASTEXITCODE -ne 0) {
    [System.IO.File]::WriteAllText($sshdConfig, $original)
    throw 'sshd rejected the edited sshd_config; it was restored. Run undo.ps1.'
}

Write-Host "7. Setting firewall rules for TCP 22 and TCP $ToolPort"
New-NetFirewallRule -DisplayName "$rulePrefix SSH" -Direction Inbound -Action Allow `
    -Protocol TCP -LocalPort 22 -RemoteAddress $AllowFrom -Profile Any | Out-Null
New-NetFirewallRule -DisplayName "$rulePrefix tool port" -Direction Inbound -Action Allow `
    -Protocol TCP -LocalPort $ToolPort -RemoteAddress $AllowFrom -Profile Any | Out-Null

Write-Host '8. Preparing the work root'
New-Item -ItemType Directory -Force -Path $WorkRoot | Out-Null
$accountGrant = "*$($state.accountSid):(OI)(CI)M"
if ($state.workRootExisted) {
    icacls.exe $WorkRoot /grant $accountGrant | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'icacls could not grant access to the work root.' }
    Write-Warning 'The work root already existed: its inherited access was not changed.'
} else {
    # A new folder under a drive root inherits access for other local users.
    icacls.exe $WorkRoot /inheritance:r /grant '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' `
        $accountGrant | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'icacls could not restrict the work root.' }
}

Write-Host '9. Starting sshd'
# Restart, so that an sshd that was already running reads the new configuration.
Restart-Service -Name sshd

Write-Host ''
Write-Host "Done. Account $Account, OpenSSH server, key file, sshd_config blocks, firewall rules"
Write-Host "for TCP 22 and $ToolPort from $AllowFrom, work root $WorkRoot, sshd started (Manual)."
Write-Host 'To undo, in an elevated PowerShell:'
Write-Host "  powershell -ExecutionPolicy Bypass -File `"$PSScriptRoot\undo.ps1`" -StateFile `"$StateFile`""
