# Pull the newest ShareSticky database backup from the server VM, verify its
# SHA-256, and keep the newest $Keep copies. Safe to run by hand any time.
#
# On lib-host it runs daily at 23:30 local (the VM dumps at 03:30 UTC) from a
# copy in %LOCALAPPDATA%\ShareSticky, so switching branches can't change it:
#
#   $dir = "$env:LOCALAPPDATA\ShareSticky"; mkdir -Force $dir
#   copy scripts\pull-server-backup.ps1 $dir
#   Register-ScheduledTask -TaskName 'ShareSticky backup pull' -Force `
#     -Action (New-ScheduledTaskAction powershell.exe "-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$dir\pull-server-backup.ps1`"") `
#     -Trigger (New-ScheduledTaskTrigger -Daily -At 23:30) `
#     -Settings (New-ScheduledTaskSettingsSet -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 15))
#
# Registered from a normal (non-admin) shell it runs only while you're signed
# in; from an elevated shell, add -Principal with -LogonType S4U to run it
# signed out too. Progress and failures go to pull.log in the backup folder.
#
# The key used here can only download backups: on the VM its forced command
# is sharesticky-backup-send (deploy/install-backups.sh).
param(
    [string]$Server = 'sharesticky-pull@192.168.0.111',
    [string]$Dest = 'D:\B1_ISB1T\ShareSticky\Backups',
    [int]$Keep = 30
)
$ErrorActionPreference = 'Stop'
$log = Join-Path $Dest 'pull.log'

function Write-Log([string]$message) {
    "$(Get-Date -Format s) $message" | Add-Content -Path $log -Encoding utf8
}

try {
    New-Item -ItemType Directory -Force -Path $Dest | Out-Null
    $ssh = Join-Path $env:WINDIR 'System32\OpenSSH\ssh.exe'
    $key = Join-Path $env:USERPROFILE '.ssh\sharesticky_backup'
    $sshArgs = @('-i', $key, '-o', 'IdentitiesOnly=yes', '-o', 'BatchMode=yes',
                 '-o', 'StrictHostKeyChecking=yes', '-o', 'ConnectTimeout=20', $Server)

    # "<sha256>  <file name>" of the newest dump.
    # Take the whole output before looking at it: stopping the pipeline early
    # (Select-Object -First) can kill ssh and turn success into exit -1.
    $out = @(& $ssh @sshArgs 'sha256')
    $line = $out | Select-Object -First 1
    if ($LASTEXITCODE -ne 0 -or -not $line) { throw "could not read the checksum (ssh exit $LASTEXITCODE)" }
    $hash, $name = $line -split '\s+', 2
    if ($name -notmatch '^sharesticky-\d{8}T\d{6}Z\.dump$' -or $hash -notmatch '^[0-9a-f]{64}$') {
        throw "unexpected checksum line: $line"
    }
    $final = Join-Path $Dest $name
    if (Test-Path $final) {
        Write-Log "already have $name"
        exit 0
    }

    # Start-Process hands ssh the file itself as stdout, so the bytes land
    # unchanged (a PowerShell '>' would re-encode them as text).
    $part = "$final.part"
    $p = Start-Process -FilePath $ssh -ArgumentList ($sshArgs + 'dump') -NoNewWindow -Wait -PassThru `
        -RedirectStandardOutput $part
    if ($p.ExitCode -ne 0) { throw "download failed (ssh exit $($p.ExitCode))" }
    $got = (Get-FileHash -Algorithm SHA256 -Path $part).Hash.ToLower()
    if ($got -ne $hash) {
        Remove-Item $part -Force
        throw "checksum mismatch for $name (got $got, expected $hash)"
    }
    Move-Item $part $final -Force
    Write-Log "pulled $name ($((Get-Item $final).Length) bytes, sha256 ok)"

    Get-ChildItem $Dest -Filter 'sharesticky-*.dump' | Sort-Object Name -Descending |
        Select-Object -Skip $Keep | ForEach-Object {
            Remove-Item $_.FullName -Force
            Write-Log "removed old $($_.Name)"
        }
} catch {
    Write-Log "FAILED: $_"
    exit 1
}
