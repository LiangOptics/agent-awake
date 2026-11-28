# Contributing to Agent Awake

Thank you for your interest in contributing to **Agent Awake**!

> **Disclaimer**: Agent Awake is an independent open-source community project and is **not** affiliated with, endorsed by, or an official product of OpenAI or Google.

---

## Project Scope

Agent Awake intentionally stays focused on two core capabilities:

1. **Accurate AI Agent Task Detection & Smart Windows Anti-Sleep** (keep Windows awake while OpenAI Codex or Google Antigravity is actively working, and restore normal Windows sleep as soon as all tasks finish).
2. **Quota-Exhaustion Auto-Resume & Scheduled Wake** (within official, supported client boundaries).

To keep Agent Awake lightweight (~1 MB single-file native Rust binary, ~13 MB tray RAM, 0% idle CPU), we intentionally **do not** accept features such as:

- Standalone quota/billing/token dashboards or charts
- Web management panels, HTTP servers, or mobile companion apps
- Wake-on-LAN services or mouse/keyboard jiggler hacks
- Electron, WebView2, Python, or Node.js runtime dependencies

---

## Local Development Setup (Windows x64)

### Prerequisites

- Windows 10/11 x64
- Rust toolchain (`stable`, MSVC or `x86_64-pc-windows-gnullvm`) with `rustfmt` and `clippy`

### Standard Verification Commands

Before opening a Pull Request, please run:

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo build --release
```

### UI Fallback Testing

Agent Awake ships with both the modern Windows 11 native UI (default) and the preserved legacy Win32 UI:

```powershell
# Default modern UI
.\target\release\agent-awake-app.exe

# Legacy Win32 fallback UI
.\target\release\agent-awake-app.exe --legacy-ui

# Compile-time feature checks
cargo check --no-default-features --features modern-ui
cargo check --no-default-features --features legacy-ui
```

---

## Contribution Guidelines

- **Never commit personal data**: Do not include usernames, real local paths, session UUIDs, logs, API keys, tokens, or unredacted screenshots.
- **Respect safety boundaries**: Never add flags that bypass sandbox/approval policies or official Hook trust flows.
- **Preserve attribution**: Retain upstream MIT notices in adapted files.
- **Add tests**: Include unit or scenario tests in `tests/comprehensive_scenarios.rs` for any detection, power arbitration, or auto-resume changes.
