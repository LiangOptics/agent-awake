<#
.SYNOPSIS
    安装 Agent Awake 到当前用户目录（%LOCALAPPDATA%\Programs\AgentAwake）。
.DESCRIPTION
    默认仅复制程序文件并配置用户 PATH；修改客户端 Hooks 与启用开机自启动需显式传参或在交互提示中确认。
#>
param(
    [string]$InstallDir = "$env:LOCALAPPDATA\Programs\AgentAwake",
    [switch]$InstallHooks,
    [switch]$EnableAutostart,
    [switch]$StartNow
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$rootDir = Split-Path -Parent $scriptDir

$srcCli = if (Test-Path "$scriptDir\agent-awake.exe") { "$scriptDir\agent-awake.exe" }
          elseif (Test-Path "$rootDir\dist\portable\agent-awake.exe") { "$rootDir\dist\portable\agent-awake.exe" }
          else { "$rootDir\target\release\agent-awake.exe" }

$srcApp = if (Test-Path "$scriptDir\agent-awake-app.exe") { "$scriptDir\agent-awake-app.exe" }
          elseif (Test-Path "$rootDir\dist\portable\agent-awake-app.exe") { "$rootDir\dist\portable\agent-awake-app.exe" }
          else { "$rootDir\target\release\agent-awake-app.exe" }

if (-not (Test-Path $srcCli) -or -not (Test-Path $srcApp)) {
    throw "未找到编译后的 agent-awake.exe 或 agent-awake-app.exe，请先执行 scripts\build-release.ps1。"
}

Write-Host "[1/4] 停止旧版本守护进程（如有）..."
if (Test-Path "$InstallDir\agent-awake.exe") {
    & "$InstallDir\agent-awake.exe" shutdown 2>$null | Out-Null
    Start-Sleep -Milliseconds 400
}
Get-Process -Name "agent-awake-app" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue

Write-Host "[2/4] 复制程序文件至 $InstallDir ..."
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Copy-Item -Force $srcCli "$InstallDir\agent-awake.exe"
Copy-Item -Force $srcApp "$InstallDir\agent-awake-app.exe"
if (Test-Path "$rootDir\LICENSE") { Copy-Item -Force "$rootDir\LICENSE" "$InstallDir\LICENSE" }
if (Test-Path "$rootDir\THIRD_PARTY_NOTICES.md") { Copy-Item -Force "$rootDir\THIRD_PARTY_NOTICES.md" "$InstallDir\THIRD_PARTY_NOTICES.md" }
if (Test-Path "$rootDir\README.md") { Copy-Item -Force "$rootDir\README.md" "$InstallDir\README.md" }
Copy-Item -Force "$scriptDir\uninstall.ps1" "$InstallDir\uninstall.ps1" -ErrorAction SilentlyContinue

Write-Host "[3/4] 将安装目录加入当前用户 PATH（幂等）..."
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
$parts = @($userPath -split ';' | Where-Object { $_ -and $_.Trim() -ne "" })
if ($parts -notcontains $InstallDir) {
    $newPath = ($parts + $InstallDir) -join ';'
    [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
}

Write-Host "[4/4] 可选集成配置..."
if ($InstallHooks) {
    Write-Host "  - 安装 Codex 与 Antigravity Hooks（自动备份原配置）..."
    & "$InstallDir\agent-awake.exe" hooks install --agent all
} else {
    Write-Host "  - 未指定 -InstallHooks，暂不修改 Codex/Antigravity 配置文件。如需安装请运行："
    Write-Host "      `"$InstallDir\agent-awake.exe`" hooks install --agent all"
}

if ($EnableAutostart) {
    & "$InstallDir\agent-awake.exe" autostart enable
} else {
    Write-Host "  - 未指定 -EnableAutostart，暂不启用开机自启动。如需启用请运行："
    Write-Host "      `"$InstallDir\agent-awake.exe`" autostart enable"
}

if ($StartNow) {
    Start-Process -FilePath "$InstallDir\agent-awake-app.exe" -ArgumentList "--background"
    Write-Host "  - 已在后台托盘启动 Agent Awake。"
}

Write-Host "安装完成。"
