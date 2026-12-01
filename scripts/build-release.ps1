<#
.SYNOPSIS
    Build Windows x64 Release binaries for Agent Awake and assemble the portable ZIP package with SHA-256 checksums.
.DESCRIPTION
    Uses cargo on PATH by default. Optionally accepts -ToolchainRoot for isolated local toolchains.
    Applies --remap-path-prefix so compiled release binaries never embed local usernames or build directories.
#>
param(
    [string]$ToolchainRoot = "",
    [string]$Version = "0.2.1",
    [string]$OutDir = ""
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$rootDir = Split-Path -Parent $scriptDir
if (-not $OutDir) {
    $OutDir = Join-Path $rootDir "dist"
}

if ($ToolchainRoot -and (Test-Path "$ToolchainRoot\cargo\bin\cargo.exe")) {
    $env:RUSTUP_HOME = "$ToolchainRoot\rustup"
    $env:CARGO_HOME = "$ToolchainRoot\cargo"
    $lmBin = Get-ChildItem "$ToolchainRoot\llvm-mingw" -Recurse -Filter "dlltool.exe" -ErrorAction SilentlyContinue |
        Select-Object -First 1 -ExpandProperty DirectoryName
    $extraPath = @("$ToolchainRoot\cargo\bin")
    if ($lmBin) { $extraPath += $lmBin }
    if (Test-Path "$ToolchainRoot\mingit\cmd") { $extraPath += "$ToolchainRoot\mingit\cmd" }
    $env:PATH = ($extraPath -join ';') + ";" + $env:PATH
}

# Remap local absolute paths out of panic/debug strings in release binaries
$remaps = @(
    "--remap-path-prefix=$rootDir=/agent-awake"
)
if ($env:CARGO_HOME) { $remaps += "--remap-path-prefix=$($env:CARGO_HOME)=/cargo" }
if ($env:RUSTUP_HOME) { $remaps += "--remap-path-prefix=$($env:RUSTUP_HOME)=/rustup" }
if ($env:USERPROFILE) { $remaps += "--remap-path-prefix=$($env:USERPROFILE)=/user" }
if ($ToolchainRoot) { $remaps += "--remap-path-prefix=$ToolchainRoot=/toolchains" }
$env:RUSTFLAGS = (($env:RUSTFLAGS, ($remaps -join ' ')) | Where-Object { $_ -and $_.Trim() -ne '' }) -join ' '

Push-Location $rootDir
try {
    Write-Host "=== Building Agent Awake v$Version (Release x64) ==="
    cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }

    $portableDir = Join-Path $OutDir "portable"
    if (Test-Path $portableDir) { Remove-Item -Recurse -Force $portableDir }
    New-Item -ItemType Directory -Force -Path $portableDir | Out-Null

    Copy-Item -Force "$rootDir\target\release\agent-awake-app.exe" "$portableDir\agent-awake-app.exe"
    Copy-Item -Force "$rootDir\target\release\agent-awake.exe" "$portableDir\agent-awake.exe"
    Copy-Item -Force "$rootDir\LICENSE" "$portableDir\LICENSE"
    if (Test-Path "$rootDir\THIRD_PARTY_NOTICES.md") {
        Copy-Item -Force "$rootDir\THIRD_PARTY_NOTICES.md" "$portableDir\THIRD_PARTY_NOTICES.md"
    }
    if (Test-Path "$rootDir\scripts\install.ps1") {
        Copy-Item -Force "$rootDir\scripts\install.ps1" "$portableDir\install.ps1"
    }
    if (Test-Path "$rootDir\scripts\uninstall.ps1") {
        Copy-Item -Force "$rootDir\scripts\uninstall.ps1" "$portableDir\uninstall.ps1"
    }

    $readmeTxt = @"
Agent Awake v$Version (Windows x64 Portable)
============================================================

Quick Start:
1. Run `agent-awake-app.exe` to open the status window and system tray icon.
   (Pass `--background` to start minimized in the system tray, or `--legacy-ui`
   to use the classic Win32 fallback window.)
2. Optional: Install official Hooks (backs up existing files automatically):
      .\agent-awake.exe hooks install --agent all
   For OpenAI Codex, open Codex CLI in a terminal and run `/hooks` once to
   review and trust the Agent Awake entries.
3. Optional: Install to %LOCALAPPDATA%\Programs\AgentAwake and add to user PATH:
      powershell -ExecutionPolicy Bypass -File .\install.ps1
4. To uninstall cleanly (preserves your original Hooks and backups):
      powershell -ExecutionPolicy Bypass -File .\uninstall.ps1

Files Included:
- agent-awake-app.exe      Main GUI & system tray daemon
- agent-awake.exe          Companion CLI, Hook bridge, MCP server & wake trigger
- install.ps1              Optional per-user installer script
- uninstall.ps1            Clean uninstaller script
- LICENSE                  MIT License (with upstream copyright notices)
- THIRD_PARTY_NOTICES.md   Upstream & crate license notices

Note: Agent Awake is an independent open-source project and is not affiliated
with OpenAI or Google.
"@
    Set-Content -Path "$portableDir\README.txt" -Value $readmeTxt -Encoding UTF8

    $zipName = "Agent-Awake-v$Version-windows-x64-portable.zip"
    $zipPath = Join-Path $OutDir $zipName
    if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
    Compress-Archive -Path "$portableDir\*" -DestinationPath $zipPath -Force

    # Generate SHA256SUMS.txt
    $sumLines = @()
    foreach ($artifact in @(
        (Get-Item $zipPath),
        (Get-Item "$portableDir\agent-awake-app.exe"),
        (Get-Item "$portableDir\agent-awake.exe")
    )) {
        $hash = (Get-FileHash -Algorithm SHA256 -Path $artifact.FullName).Hash.ToLowerInvariant()
        $sumLines += "$hash  $($artifact.Name)"
    }
    $sumPath = Join-Path $OutDir "SHA256SUMS.txt"
    Set-Content -Path $sumPath -Value ($sumLines -join "`n") -Encoding ASCII

    Write-Host "=== Release Artifacts ==="
    Get-Item "$portableDir\agent-awake-app.exe", "$portableDir\agent-awake.exe", $zipPath, $sumPath |
        Select-Object Name, @{Name="SizeKB";Expression={[math]::Round($_.Length / 1KB, 1)}} |
        Format-Table -AutoSize
} finally {
    Pop-Location
}
