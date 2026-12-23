#!/bin/sh
# Use as the bridge's ssh program for a Windows target whose SSH login shell is PowerShell.
# Sends the one cmd.exe line through that shell to cmd.exe. Set WIN_SSH_TARGET to the destination.
q=$(printf '%s' "$1" | sed "s/'/''/g")
exec ssh -o BatchMode=yes "${WIN_SSH_TARGET:?set WIN_SSH_TARGET}" "cmd /s /c '$q'; exit \$LASTEXITCODE"
