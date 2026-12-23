# Target setup for the remote-tools spike

Two scripts that prepare a Windows 11 machine as the spike's target and put it back.

## What `setup.ps1` changes

- Creates a local account (default `wcspike`), a member of `Users` only. It asks for a password.
- Installs the OpenSSH server capability if it is absent.
- Writes your public key to `C:\ProgramData\ssh\spike_authorized_keys_<account>`.
- Edits `sshd_config`: only the spike account may log in, and only with a key. While the spike is
  set up, no other account can use SSH on this machine. With `-ExistingSshd`, an `AllowUsers`
  line already in the file still counts, so the accounts it names can log in too.
- Disables the built-in SSH firewall rule and allows TCP 22 and the tool port from `-AllowFrom`.
- Creates the work root if missing. A new work root stops inheriting access: only Administrators
  and SYSTEM (full control) and the spike account (Modify) can use it. An existing work root keeps
  its access; setup only adds Modify for the account and prints a warning.
- Sets `sshd` to manual start and starts it.
- Saves the prior state in `C:\ProgramData\workcell-remote-tools-spike`.

## Run

In an elevated Windows PowerShell, in this directory:

```
powershell -ExecutionPolicy Bypass -File .\setup.ps1 `
    -AuthorizedKeyFile C:\spike-keys\id_ed25519.pub -AllowFrom 192.0.2.0/24
```

Optional: `-Account wcspike -WorkRoot C:\spike-work -ToolPort 47100 -StateFile <path>`.

Setup refuses to run when an SSH server is already set up (`C:\ProgramData\ssh\sshd_config` or
the `sshd` service exists), because it would restrict SSH logins to the spike account, turn
password login off and restart `sshd`. Pass `-ExistingSshd` to accept that. Setup also refuses
`-AllowFrom` values `Any`, `*` and `0.0.0.0/0`.

The work-root access change and these two refusals were added after the measured run of
2026-12-23 and have not been run.

To undo (add `-KeepWorkRoot` to keep the files, `-StateFile` if you passed it to setup):

```
powershell -ExecutionPolicy Bypass -File .\undo.ps1
```

If setup stops part way, run `undo.ps1`, fix the cause, and run setup again. `undo.ps1` also stops
processes still running as the spike account. It ends with a list of what it removed, restored and
left in place.

Undo has limits. SSH host keys and logs created during setup stay if the OpenSSH capability or its
data directory existed before. A restored `sshd_config` overwrites edits made after setup.

## By hand

You add nothing else. These scripts do not install Godot, git or other tools.

They are PowerShell, not Rust, because they only call Windows' own management cmdlets, which have
no Rust equivalent worth writing for a throwaway spike.
