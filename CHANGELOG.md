# Changelog

All notable changes to **Agent Awake** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.4] - 2026-12-27

### Added
- **Manual Scheduled Wake & Resume Task Creation (Custom Start Time)**:
  - Added an always-visible `+ 新建任务` button in the Auto-Resume card header (modern and legacy UIs) plus a system tray menu entry (`新建自动唤醒与恢复任务...`), so users can create new wake-and-resume tasks at any time even after cancelling all pending tasks.
  - Added a native Win32 modal dialog supporting target app selection (**OpenAI Codex Desktop** / **Google Antigravity Desktop**), one-click capture of the currently open conversation, quick preset buttons (`+15分钟`, `+1小时`, `+3小时`), and flexible schedule parsing (`YYYY-MM-DD HH:MM`, `HH:MM` with automatic next-day rollover, `+30m`, `+2h`, `45分钟`).
- **Exact WakeToRun Scheduling & 7-Day Horizon for Manual Tasks**:
  - Added `ResetTimeSource::UserScheduled`, `ManualResumeDraft`, and `ResumeManager::create_manual_resume` with exact `scheduled_at` timing (0 jitter) and up to a 7-day wake horizon while keeping automatic quota-reset tasks capped at the 24-hour safety horizon.
- **CLI Support for Manual Resume Tasks**:
  - Added `agent-awake resume add [--client codex|antigravity] (--at "YYYY-MM-DD HH:MM" | --at "HH:MM" | --in 30m) [--title "..."] [--project "..."] [--from-current]`.
- **Acceptance Test Suite**:
  - Added `tests/uia_v024_manual_schedule_tests.rs` covering time parsing, recreating tasks after cancel-all, exact Codex and Antigravity wake-and-resume execution, and 48-hour manual horizon vs 24-hour auto-quota cap (**57 / 57** passing tests).

### Fixed
- Excluded internal `manual-*` placeholder session IDs from `TargetSessionSpec::thread_id` matching so manually created desktop tasks never trigger false `ThreadID=MISMATCHED` verification failures.

## [0.2.3] - 2026-12-25

### Added
- **Four-State Session Identity Verification & App Disambiguation**:
  - Added strict four-state field verification (`MATCHED` / `MISMATCHED` / `UNAVAILABLE` / `AMBIGUOUS`), full candidate top-level window enumeration, and MSIX package-family verification (`OpenAI.Codex_*` vs `OpenAI.ChatGPT-Desktop_*`) so Codex Desktop is never confused with plain ChatGPT Desktop or IME helper windows.
- **Active Sidebar Session Navigation & Multi-Task Recovery Controls**:
  - Added automatic sidebar/project expansion, search-box navigation, finite read-only local UIA rechecks (up to 3), global UIA operation mutex, and independent per-task management (`resume locate --id`, `resume bind --id`, `resume cancel --id`, `resume retry --id`).
- **Reliable Rich-Editor Auto-Send Closed Loop (`ProseMirror` / `Lexical`)**:
  - Added controlled Windows 11 foreground window activation (`AllowSetForegroundWindow` + temporary `AttachThreadInput`) for background tray daemons, layered input writing (guarded clipboard paste / `KEYEVENTF_UNICODE` / `ValuePattern::SetValue`) with mandatory read-back verification, and enabled Send-button `InvokePattern` submission (single `Enter` fallback only when needed).
- **Google Antigravity Native UIA Support**:
  - Added `UiaControlType::ComboBox` (`50003`) detection for Antigravity's `Message input`, stop-button recognition for `Cancel (Ctrl+D)` (`agy-stop-button`), and authoritative active session/project extraction from `Conversation:` / `Project:` breadcrumbs.
- **Expanded Acceptance Test Suites**:
  - Added `tests/uia_v022_navigation_acceptance_tests.rs` and `tests/uia_v023_autosend_acceptance_tests.rs` (52 total passing tests).

### Fixed
- Fixed false `generating=true` detection caused by historical message text, sidebar buttons, or quota notices when an idle composer and Send button are present.
- Fixed active session title extraction via `Document(RootWebArea)`, filtering speaker labels (`你说：` / `ChatGPT 说：`), generic labels (`最近` / `Conversation Log`), and pasted-file template headers (`Files mentioned by the user:`).
- Fixed false `ThreadID=MISMATCHED` caused by random UUIDs inside long chat prose, long-thread node truncation (`max_nodes` raised to `2500` with lightweight descendant fallback), and DOM path drift via semantic re-location (`resolve_target_element`).
- Fixed manual retries being deferred by the 2-second user-interaction guard triggered by the user's own click.

## [0.2.1] - 2026-12-01

### Added
- **Unified Native Windows UI Automation (UIA) Desktop Auto-Resume Engine (`src/uia/`)**:
  - Replaced fragile headless CLI / auto-fork resumption with a pure Rust Win32 COM UIA engine running on dedicated MTA worker threads so the Win32 UI message loop is never blocked.
  - Added dedicated UIA adapters for **OpenAI Codex Desktop** and **Google Antigravity Desktop** (`CodexUiaAdapter`, `AntigravityUiaAdapter`), supporting strict multi-factor target window & session verification, unambiguous `Continue` button invocation, safe empty-input submission, and post-action generation verification (5–30s) to prevent false positives or duplicate sends.
  - Added Windows desktop lock-screen / RDP session detection (`session.rs`) that pauses into `WAITING_FOR_UNLOCK` instead of attempting to bypass lock screens, plus temporary display-wake (`PowerRequestDisplayRequired`) strictly scoped to the UIA wake window without interfering with `PowerRequestSystemRequired`.
  - Added read-only UIA control-tree auditing via `agent-awake uia-audit [--json]` and integrated it into `agent-awake diag`, exporting reports to `%LOCALAPPDATA%\AgentAwake\logs\uia-audit-report.txt`.
- **Quota-Wait Safety & Anti-Loop Guards**:
  - Added 2–10 minute randomized reset jitter (`quota_jitter_min_secs` / `quota_jitter_max_secs`), 30–60s post-wake stabilization window, 24-hour auto-wake horizon protection (`max_auto_wake_horizon_secs`), cross-process scheduler mutex (`Local\AgentAwake_ResumeScheduler_Mutex`), strict 401/403/ambiguous-429 circuit breaking, and bounded transient-network backoff (1 / 3 / 5 minutes).
  - Added optional on-demand read-only Codex quota reset check (passing auth headers via `curl -K -` stdin so tokens never appear in command-line arguments) and automatic Bearer-token log redaction.
- **Custom Temporary Wake Hold (1–24 Hours) & Synchronized Sleep Policy Controls**:
  - Added native Win32 modal dialogs (`src/ui/dialogs.rs`) for setting custom 1–24 hour temporary wake holds with strict input validation, live countdown, expected end time, persistent absolute expiry across app restarts, and automatic restoration of the previous sleep policy on expiry or cancel.
  - Synchronized sleep policy toggles (`EnergySaving` / `ReliableResume`) across the main window, top-right status controls, and system tray menu with immediate effect and rollback on Win32 power API failure.
- **Safe One-Click Log Clearing**:
  - Added `Clear Logs` button (with a native Win32 confirmation dialog) in the main window and tray menu, plus `agent-awake logs path | clear --yes` CLI commands, clearing main and rotated logs while preserving all configs, task states, and wake schedules.
- **Comprehensive v0.2.1 Acceptance Test Suite (`tests/uia_v021_acceptance_tests.rs`)**:
  - Added 28 dedicated acceptance tests covering UIA tree auditing, multi-session disambiguation, lock-screen handling, sleep policy synchronization, custom 1–24h temporary wake hold persistence, and safe log clearing alongside the updated 30-scenario integration suite.

### Changed
- Unified auto-resume execution mode to `DesktopUia` across config migration (`AppConfig::load_from`), CLI (`agent-awake hold <1-24>h`), and UI; legacy CLI headless resume and auto-fork flags are retained only for backward-compatible config deserialization and safely forced off.
- Enhanced `modern_window.rs`, `legacy_window.rs`, and tray menus to surface live UIA auto-resume states, temporary wake hold countdowns, and unified status badges.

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
