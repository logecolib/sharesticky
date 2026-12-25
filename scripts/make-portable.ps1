<#
.SYNOPSIS
  Build the release app + network sidecar and refresh the portable test folder.

.DESCRIPTION
  The portable folder is what gets copied to a second machine (e.g. the Hyper-V
  VM) to test sharing: sharesticky.exe, sharesticky-net.exe, and the launcher and
  README from scripts/portable/. It lives outside the repo because it holds
  binaries.

  Build output location is asked of cargo rather than assumed, so this works
  whether or not a local .cargo/config.toml redirects the target dir.

.PARAMETER Destination
  Folder to refresh. Defaults to ShareSticky-portable next to the repo.

.PARAMETER SkipBuild
  Copy the exes from the last release build without rebuilding.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\make-portable.ps1
#>
param(
    [string]$Destination,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Destination) {
    $Destination = Join-Path (Split-Path -Parent $repo) 'ShareSticky-portable'
}

function Get-ReleaseDir([string]$manifest) {
    $meta = cargo metadata --format-version 1 --no-deps --manifest-path $manifest | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed for $manifest" }
    Join-Path $meta.target_directory 'release'
}

Push-Location $repo
try {
    if (-not $SkipBuild) {
        Write-Host '==> Building network sidecar (release)'
        cargo build --release --manifest-path net-sidecar/Cargo.toml
        if ($LASTEXITCODE -ne 0) { throw 'sidecar build failed' }

        # tauri:build puts MSVC and Strawberry Perl on PATH; --no-bundle skips
        # the installer, we only want the exe. The '--' is quoted because
        # Windows PowerShell swallows a bare -- instead of passing it to npm.
        Write-Host '==> Building app (release, no installer)'
        npm run tauri:build '--' --no-bundle
        if ($LASTEXITCODE -ne 0) { throw 'app build failed' }
    }

    $files = @(
        (Join-Path (Get-ReleaseDir 'src-tauri/Cargo.toml') 'sharesticky.exe'),
        (Join-Path (Get-ReleaseDir 'net-sidecar/Cargo.toml') 'sharesticky-net.exe'),
        (Join-Path $PSScriptRoot 'portable\run.bat'),
        (Join-Path $PSScriptRoot 'portable\READ-ME-FIRST.txt')
    )
    foreach ($f in $files) {
        if (-not (Test-Path $f)) { throw "missing $f - build first, or drop -SkipBuild" }
    }

    New-Item -ItemType Directory -Force $Destination | Out-Null
    Write-Host "==> Refreshing $Destination"
    foreach ($f in $files) {
        try {
            Copy-Item $f $Destination -Force
        } catch {
            throw "could not copy $(Split-Path -Leaf $f) - is ShareSticky running from $Destination? Quit it from the tray and retry. ($($_.Exception.Message))"
        }
    }

    $commit = git rev-parse --short HEAD
    Write-Host "==> Done: portable bundle from $commit"
    Get-ChildItem $Destination | Select-Object Name, Length, LastWriteTime | Format-Table -AutoSize
} finally {
    Pop-Location
}
