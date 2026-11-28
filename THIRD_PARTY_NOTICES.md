# Third-Party Notices and Licenses

Agent Awake is an independent open-source project licensed under the MIT License.
It is **not** an official product of OpenAI or Google.

---

## 1. Upstream Open-Source Projects

Agent Awake integrates and adapts source-level design and implementation ideas from
the following MIT-licensed upstream projects, whose original copyright notices and
license terms are preserved in full:

### Barista
- **Repository**: https://github.com/cb-117/barista
- **Version / Commit Referenced**: `v0.1.2` (`71f49ff6851d71bf1c9e8b13776ae8e12ecf9d58`)
- **License**: MIT License
- **Copyright**: Copyright (c) 2026 Connor Bescos
- **Adapted Components**: Windows `PowerCreateRequest` / `PowerSetRequest` / `PowerClearRequest` wrapper, current-user SDDL Windows Named Pipe IPC, Codex `hooks.json` safe merge/backup/repair/uninstall protocol, `GetProcessTimes` PID-reuse protection, lightweight stdio MCP server, and read-only quota reset-time lookup.

### Agent Power Guard
- **Repository**: https://github.com/Subham-Maity/agent-power-guard
- **Version / Commit Referenced**: `v1.3.6` (`68f57fe39371ac1f03f361c04e355585b0920121`)
- **License**: MIT License
- **Copyright**: Copyright (c) 2026 Agent Power Guard
- **Adapted Components**: Windows `PowerRegisterSuspendResumeNotification` wake-event tracking (`WakeEventTracker`), rolling-window duty-cycle hysteresis filter (`SignalFilter`), and permission-aware `powercfg /requests` diagnostic parsing.

---

## 2. Third-Party Rust Crates

Agent Awake depends directly on the following open-source Rust crates (plus their transitive dependencies recorded in `Cargo.lock`):

| Crate | Version | License | Repository |
|---|---|---|---|
| `serde` | 1.0.229 | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| `serde_json` | 1.0.154 | MIT OR Apache-2.0 | https://github.com/serde-rs/json |
| `uuid` | 1.29.3 | Apache-2.0 OR MIT | https://github.com/uuid-rs/uuid |
| `chrono` | 0.4.45 | MIT OR Apache-2.0 | https://github.com/chronotope/chrono |
| `dirs` | 6.0.0 | MIT OR Apache-2.0 | https://github.com/soc/dirs-rs |
| `winreg` | 0.56.0 | MIT | https://github.com/gentoo90/winreg-rs |
| `windows-sys` | 0.61.2 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |

### Notable Transitive License Notice (`MPL-2.0`)
- **`option-ext` (`0.2.0`)** — transitive dependency of `dirs-sys` (`dirs`).
  - **License**: Mozilla Public License 2.0 (`MPL-2.0`)
  - **Source Repository**: https://github.com/soc/option-ext
  - **Compliance Note**: `option-ext` is used unmodified as an upstream crate dependency. Under MPL-2.0 Section 3.3, combining unmodified MPL-2.0 files in a larger MIT-licensed work is permitted, and the source code for `option-ext` remains publicly available at the repository URL above.

Other transitive crates in `Cargo.lock` are licensed under `MIT`, `MIT OR Apache-2.0`, `Unlicense OR MIT`, `MIT OR Apache-2.0 OR LGPL-2.1-or-later` (used under MIT/Apache-2.0), or `(MIT OR Apache-2.0) AND Unicode-3.0`. Full dependency metadata can be reproduced via `cargo metadata`.

---

## 3. Icons, Fonts, and Runtime Libraries

- **Application Icon (`assets/agent-awake.ico`, `assets/agent-awake.png`)**: Original artwork created for Agent Awake, released under the project's MIT License. Contains no OpenAI, Google, or Microsoft trademarked logos.
- **Fonts**: Agent Awake does not bundle third-party font files. It uses system-installed Windows fonts (`Microsoft YaHei UI` / `Segoe UI`).
- **Windows System Libraries**: Dynamically links only standard Windows OS libraries (`kernel32`, `user32`, `gdi32`, `gdiplus`, `shell32`, `dwmapi`, `advapi32`, `winsqlite3`).
