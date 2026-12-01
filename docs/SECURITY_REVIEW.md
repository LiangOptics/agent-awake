# Security & Privacy Pre-Release Audit (`SECURITY_REVIEW`)

**Audit Date:** 2026-12-01 (updated from 2026-11-28 baseline)  
**Target Release:** `Agent Awake v0.2.1` (Windows x64)  
**Scope:** Full source tree (including `src/uia/` and `src/ui/dialogs.rs`), scripts, tests, assets, Git history, third-party dependencies, and compiled Release binaries.

---

## 1. Executive Summary

| Audit Category | Finding | Remediation Applied | Final Status |
|---|---|---|---|
| **Credentials, API Keys, Tokens, SSH Keys** | **0 secrets found** in working tree, Git history, and compiled binaries | Added CI hygiene check & `.gitignore` exclusions for `.env`, `*.pem`, `*.key`, `id_*`, `known_hosts` | **PASS** |
| **Local Privacy in Dev Git History** | Private dev repo history contained 12 occurrences of local drive paths, Windows username, and local verification session IDs in internal dev reports | Created an **independent, clean-history public repository** (`release-preparation/public-repo/`) without pushing private dev history; preserved original dev repo untouched | **PASS** |
| **Local Paths in Scripts / Docs** | `scripts/build-release.ps1` had a local toolchain default path; dev reports referenced local directories | Removed local defaults from `scripts/build-release.ps1`; excluded private dev reports; replaced screenshots with sanitized synthetic-session captures | **PASS** |
| **Compiled EXE Binary Strings** | Initial dev Release binaries contained the local build path embedded by `rustc` panic metadata | Applied `--remap-path-prefix` in `scripts/build-release.ps1` and `.github/workflows/release.yml`, and verified **0 personal paths/usernames** in final Release EXEs | **PASS** |
| **Debug Symbols / PDB / Residue** | No `.pdb` files shipped; Release profile uses `strip = true`, `lto = true` | Excluded `*.pdb`, `target/`, `dist/`, runtime JSON/SQLite/log files via `.gitignore` | **PASS** |
| **Third-Party Dependency Licenses** | 55 crates in `Cargo.lock` audited (`MIT`, `MIT OR Apache-2.0`, `Unlicense OR MIT`, `Unicode-3.0`, and 1 unmodified transitive crate `option-ext 0.2.0` under `MPL-2.0`) | Documented full upstream MIT attributions and `MPL-2.0` source pointer in `THIRD_PARTY_NOTICES.md` | **PASS** |

---

## 2. Detailed Audit Checks

### 2.1 Accounts, API Keys & Credentials
Scanned all text files, scripts, Git patches, and compiled binaries against patterns for:
- GitHub tokens (`ghp_*`, `github_pat_*`, `gho_*`)
- OpenAI / Anthropic / Google / AWS / Telegram keys (`sk-*`, `AIza*`, `AKIA*`, bot tokens)
- Private keys (`-----BEGIN ... PRIVATE KEY-----`) and JWT / Bearer tokens (`eyJ*.*.*`)

**Result:** **0 real credentials detected.** No credential revocation or rotation is required.

### 2.2 SSH & Server Configuration
- No SSH private keys, `~/.ssh/config`, `known_hosts`, VPS IP addresses, or proxy credentials are present anywhere in the repository or release artifacts.
- Unit tests and demo screenshots use generic synthetic placeholders (e.g., `demo-workspace`, `ssh user@example-host`).

### 2.3 Personal Privacy & Runtime Data
- Real local logs (`%LOCALAPPDATA%\AgentAwake\logs\`), runtime `config.json`, `pending_resumes.json`, SQLite state files, and `*.agent-awake-backup` files are excluded from the repository and portable ZIP.
- A sanitized `config.example.json` template is provided for reference.
- Public screenshots in `assets/screenshots/` are captured strictly in isolated `--serve` test mode with synthetic project names (`demo-codex-app`, `demo-antigravity-app`) and zero real usernames, hostnames, or session IDs.

### 2.4 Binary & Resource Inspection
- Final Release builds (`agent-awake-app.exe` and `agent-awake.exe`) are compiled with `strip = true` and `--remap-path-prefix` for workspace, Cargo, Rustup, and user-profile directories.
- Post-build binary string scans confirm **0 occurrences** of personal usernames, local drive paths, or credentials in the release binaries.
- Embedded Win32 PE icon resources (`assets/agent-awake.ico`) contain only original artwork with no EXIF/author metadata.

---

## 3. Residual Notes for Human Reviewer
1. **Unsigned Windows Executables**: Initial open-source binaries are not Authenticode-signed; Windows SmartScreen may show an "Unknown publisher" prompt on first run. Users can verify integrity via `SHA256SUMS.txt` or build directly from source.
2. **GitHub Actions First Publish**: `.github/workflows/release.yml` creates a **Draft Release** and refuses to overwrite existing tags, requiring explicit maintainer approval before publishing.
