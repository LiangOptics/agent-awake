# Changelog

All notable changes to **Agent Awake** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-11-28

### Added
- **Unified Windows Power Management**: Native `PowerCreateRequest` / `PowerSetRequest(PowerRequestSystemRequired)` / `PowerClearRequest` arbitration that prevents automatic system sleep only while active tasks exist, while allowing display turn-off, Windows lock screen, and manual sleep.
- **OpenAI Codex Detection**:
  - Official `~/.codex/hooks.json` integration with safe backup, merge, repair, and uninstall (respecting Codex `/hooks` trust).
  - Incremental `~/.codex/sessions/**/*.jsonl` rollout log monitoring for reasoning, tool calls, remote SSH commands, cancellation (`turn_aborted`), and quota exhaustion (`usage_limit_exceeded`).
- **Google Antigravity Detection**:
  - Native Antigravity 2.0 `~/.gemini/config/hooks.json` integration under a dedicated `agent-awake` key (intentionally omitting `PreToolUse`).
  - Read-only `conversation_summaries.db` + `-wal` monitoring via Windows built-in `winsqlite3.dll`, cross-checked against process creation-time fingerprints.
  - Optional lightweight stdio MCP server (`agent-awake mcp`).
- **Quota-Exhaustion Auto-Resume & Wake Scheduler**:
  - Mode A (Energy-Saving, default): releases wake lock on quota exhaustion and schedules a per-user Windows Task Scheduler `<WakeToRun>true</WakeToRun>` task under `\AgentAwake\`.
  - Mode B (Reliable Resume, opt-in): keeps system awake while allowing display off.
  - Official headless resume for Codex (`codex exec resume --skip-git-repo-check`) and Antigravity CLI (`agy --conversation <id> --print`), with early-exit verification and per-attempt stderr diagnostics.
  - Honest `ManualOnly` notification handling for Antigravity Desktop sessions (no UI click simulation).
- **Native Windows 11 UI & System Tray**:
  - Pure Rust Win32 + DWM + GDI+ modern Fluent interface with deep status Hero Card, pastel frosted-glass Codex & Antigravity cards, dark/light theme toggle, Toggle Switch for auto-resume, colored event capsules, and `--legacy-ui` fallback.
  - Custom multi-resolution app icon embedded in EXE resources, taskbar window, and 4-state system tray icon.
- **CLI, Packaging & Verification**:
  - Companion `agent-awake.exe` CLI (`status`, `hooks`, `hook`, `mcp`, `pause`, `hold`, `resume`, `autostart`, `scheduler`, `diag`, `shutdown`).
  - Portable Windows x64 ZIP package with SHA-256 checksums and safe install/uninstall scripts.
