<#
.SYNOPSIS
    安全卸载 Agent Awake：清理本程序创建的 Hooks、计划任务、开机自启动与电源请求，保留用户原有配置。
#>
param(
    [string]$InstallDir = "$env:LOCALAPPDATA\Programs\AgentAwake",
    [switch]$RemoveData
)

$ErrorActionPreference = "Continue"

$cli = if (Test-Path "$InstallDir\agent-awake.exe") {
    "$InstallDir\agent-awake.exe"
} else {
    $scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
    if (Test-Path "$scriptDir\agent-awake.exe") { "$scriptDir\agent-awake.exe" } else { $null }
}

Write-Host "[1/5] 停止 Agent Awake 守护进程并释放电源请求..."
if ($cli) {
    & $cli shutdown 2>$null | Out-Null
    Start-Sleep -Milliseconds 500
}
Get-Process -Name "agent-awake-app" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue

Write-Host "[2/5] 卸载本程序注册的 Codex 与 Antigravity Hooks（保留用户原有 Hooks）..."
if ($cli) {
    & $cli hooks uninstall --agent all
}

Write-Host "[3/5] 清理 \AgentAwake\ 命名空间下的定时唤醒计划任务（不触碰其他计划任务）..."
if ($cli) {
    & $cli scheduler clear
}

Write-Host "[4/5] 清理开机自启动项与用户 PATH..."
if ($cli) {
    & $cli autostart disable
} else {
    Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "AgentAwake" -ErrorAction SilentlyContinue
}
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($userPath) {
    $kept = @($userPath -split ';' | Where-Object { $_ -and $_.Trim() -ne "" -and $_.Trim().TrimEnd('\') -ine $InstallDir.TrimEnd('\') })
    [Environment]::SetEnvironmentVariable("Path", ($kept -join ';'), "User")
}

Write-Host "[5/5] 删除程序文件..."
if (Test-Path $InstallDir) {
    Remove-Item -Recurse -Force $InstallDir -ErrorAction SilentlyContinue
}
if ($RemoveData) {
    $dataDir = "$env:LOCALAPPDATA\AgentAwake"
    if (Test-Path $dataDir) {
        Remove-Item -Recurse -Force $dataDir -ErrorAction SilentlyContinue
    }
}

Write-Host "卸载完成。原有配置备份（如 *.agent-awake-backup）已保留以便随时回滚。"
