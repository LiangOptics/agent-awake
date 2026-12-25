<p align="center">
  <img src="assets/agent-awake.png" alt="Agent Awake Logo" width="96" height="96" />
</p>

<h1 align="center">Agent Awake</h1>

<p align="center">
  <strong>AI 正在工作时保持电脑唤醒，AI 空闲时允许 Windows 正常睡眠。</strong>
</p>

<p align="center">
  <a href="README.md">English</a> · <a href="README.zh-CN.md"><strong>简体中文</strong></a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/平台-Windows%2010%2F11%20x64-0078D6?logo=windows" alt="Windows x64" />
  <img src="https://img.shields.io/badge/语言-纯%20Rust%20原生-DEA584?logo=rust" alt="Rust" />
  <img src="https://img.shields.io/badge/许可证-MIT-10B981" alt="MIT License" />
  <img src="https://img.shields.io/badge/体积-~1.1%20MB%20单文件-0284C7" alt="轻量原生" />
</p>

---

**Agent Awake** 是一款使用纯 Rust 编写的 Windows 轻量原生工具，专为 **OpenAI Codex** 和 **Google Antigravity** 打造：精确识别 AI Agent 的真实任务运行状态，仅在任务执行期间阻止 Windows 自动睡眠，并在模型额度耗尽后按客户端实际支持能力在额度恢复时自动续跑原任务。

> **免责声明：** Agent Awake 是独立的开源社区项目，**并非** OpenAI 或 Google 官方产品，也不代表二者立场。

---

## 核心设计理念

Agent Awake 不是普通的“常亮防休眠 / 晃鼠标”工具：

- 仅仅打开 Codex 或 Antigravity 软件窗口，**不会**永久阻止 Windows 睡眠；
- 当任意有效任务正在推理、等待模型响应、执行本地命令、跑编译或运行远程 SSH 任务时，即使本机 CPU 占用接近 0%，也会持续阻止系统自动睡眠；
- **允许显示器按原计划自动关闭，允许正常锁屏，尊重用户手动睡眠/关机**（仅申请 `PowerRequestSystemRequired`，绝不申请 `PowerRequestDisplayRequired`）；
- 不模拟鼠标移动或键盘输入，不人为制造 CPU/磁盘/网络负载；
- 所有任务结束后经过 30 秒防抖复核，自动释放电源请求，恢复 Windows 原有睡眠策略。

---

## 主要功能

- **双端精准任务识别**：融合官方生命周期 Hooks、Codex 结构化会话日志（`~/.codex/sessions/**/*.jsonl`）、Antigravity 只读状态库（`conversation_summaries.db` + `-wal`，直连 Windows 内置 `winsqlite3.dll`）、进程创建时间指纹（防 PID 复用）及可选 stdio MCP 租约。
- **统一 Windows 电源仲裁**：基于原生 `PowerCreateRequest` / `PowerSetRequest` / `PowerClearRequest`，一个 Agent 结束绝不会误解除另一个正在运行 Agent 的唤醒保护。
- **额度耗尽原生 UIA 桌面自动续跑**：识别额度耗尽与重置时间，持久化最小必要上下文（不存任何凭据），内置 2–10 分钟随机 Jitter、30–60 秒唤醒静置期、24 小时自动唤醒保护阈值、401/403/429 熔断与有限网络退避；通过独立 COM 线程上的原生 Windows UI Automation（UIA）主动定位并四态核验目标窗口与会话（支持 Codex `ProseMirror` 与 Antigravity `ComboBox` 富文本输入框），采用分层写入 + 回读校验与「发送」按钮 `InvokePattern` 可靠提交，不强杀桌面端、不触碰 writer lock、不盲点屏幕坐标，动作后 5–30 秒内核实进入生成态。
- **自定义临时保持唤醒（1–24 小时）与安全清除日志**：支持原生弹窗设置 1–24 小时临时保持唤醒（仍允许息屏与锁屏），带实时倒计时、跨重启绝对到期持久化及到期自动还原原睡眠策略；支持带二次确认的一键清除历史与轮转日志，完整保留配置与任务状态。
- **现代 Windows 11 原生界面与托盘**：纯 Rust Win32 + DWM + GDI+ 现代卡片 UI（约 1.2 MB、后台托盘常驻约 13 MB、空闲 CPU 0%），支持深/浅色一键切换、主界面/托盘睡眠策略即时同步与 `--legacy-ui` 经典界面回退。
- **纯本地低权限与零遥测**：不依赖 Electron / WebView2 / Python / Node.js，不监听任何网络端口，零遥测上传，Named Pipe 按当前用户 SID 严格权限隔离。

---

## 界面预览

### 任务运行态（深浅双主题）

| 浅色主题（深色主横幅 + 浅彩磨砂双卡） | 深色主题（运行中） |
|---|---|
| ![浅色运行态](assets/screenshots/01-light-active.png) | ![深色运行态](assets/screenshots/02-dark-active.png) |

### 空闲待机与额度恢复等待态

| 空闲状态（允许系统睡眠） | 额度耗尽等待恢复（自动续跑已就绪） |
|---|---|
| ![空闲状态](assets/screenshots/03-light-idle.png) | ![额度等待态](assets/screenshots/04-light-quota-waiting.png) |

---

## 工作原理

```text
OpenAI Codex（官方 Hooks + Rollout JSONL）──┐
                                            ├──► 统一任务注册表 ──► Windows 电源管理
Google Antigravity（Hooks + 状态库 + MCP）──┘     (30s 结束复核 /     (仅 SystemRequired，
                                                   进程指纹校验)       允许息屏与锁屏)
                                                        │
                                                 识别到额度耗尽
                                                        ▼
                                            续跑引擎 + Windows 定时唤醒
                                          （模式 A 节能唤醒 / 模式 B 保持唤醒）
```

---

## 支持的 AI Agent

| 客户端 | 任务识别与智能防睡眠 | 额度恢复自动续跑 | 说明 |
|---|---|---|---|
| **OpenAI Codex Desktop** | 支持（Hooks + 共享会话日志） | 支持（**Windows 原生 UIA**） | 多重核验窗口与目标会话，优先点击明确 `Continue` 按钮或在空输入框安全续跑，5–30 秒内核实进入生成态；绝不强杀桌面端或删除 writer lock |
| **OpenAI Codex CLI** | 支持（Hooks + 会话日志） | 任务检测与防睡眠 | 统一采用桌面原生 UIA 自动续跑，不再调用无人值守 CLI 或自动 Fork |
| **Google Antigravity Desktop** | 支持（Hooks + `conversation_summaries.db` + `-wal`） | 支持（**Windows 原生 UIA**） | 识别 `ComboBox`（`Message input`）输入框与 `Cancel (Ctrl+D)` 停止态并通过原生 UIA 安全续跑；若系统处于锁屏态则自动进入 `WAITING_FOR_UNLOCK` 等待解锁，绝不绕过锁屏 |
| **Google Antigravity CLI (`agy`)** | 支持（Hooks + 本地状态库） | 任务检测与防睡眠 | 绝不传递 `--dangerously-skip-permissions` |

---

## 下载与安装

### 方式 A：Windows x64 便携版（v0.2.3 推荐）

1. 前往 [GitHub Releases](../../releases) 下载 `Agent-Awake-v0.2.3-windows-x64-portable.zip` 与 `SHA256SUMS.txt`。
2. 在 PowerShell 校验 SHA-256：
   ```powershell
   Get-FileHash .\Agent-Awake-v0.2.3-windows-x64-portable.zip -Algorithm SHA256
   ```
3. 解压后直接双击运行 `agent-awake-app.exe` 即可。

> **SmartScreen 提示说明：** 开源发布版本未购买商业代码签名证书，Windows 首次运行时可能提示“未知发布者”。您可核对 `SHA256SUMS.txt` 或直接从源码自行编译。

### 方式 B：使用自带脚本安装至当前用户目录

```powershell
# 默认仅复制到 %LOCALAPPDATA%\Programs\AgentAwake 并配置用户 PATH
# 未加显式参数前不会修改您的 Hooks 或开机自启动
powershell -ExecutionPolicy Bypass -File .\install.ps1

# 如需同时安装 Hooks、开启自启动并立即后台运行：
powershell -ExecutionPolicy Bypass -File .\install.ps1 -InstallHooks -EnableAutostart -StartNow
```

一键安全卸载（仅清理本程序条目与 `\AgentAwake\` 计划任务，完整保留您的原有 Hooks 与备份）：

```powershell
powershell -ExecutionPolicy Bypass -File .\uninstall.ps1
```

---

## 首次运行配置

1. 启动 `agent-awake-app.exe`，右键或左键右下角托盘图标查看状态。
2. 安装双端官方 Hooks（写入前自动生成 `*.agent-awake-backup` 备份，绝不覆盖您原有配置）：
   ```powershell
   agent-awake hooks install --agent all
   ```
3. **Codex 必做一步**：在终端启动 **Codex CLI**（`codex.exe`）后输入 `/hooks`，审核并信任 Agent Awake 的 Hook 条目（请勿在 Codex Desktop 聊天框内输入 `/hooks`）。
4. 可选开启开机自启动：托盘右键勾选“开机自启动”，或运行 `agent-awake autostart enable`。
5. 在任务运行时，以管理员身份打开 PowerShell 运行 `powercfg /requests`，应仅在 `SYSTEM:` 下看到 `agent-awake-app.exe`（`DISPLAY:` 下无本程序请求）。

---

## Windows 睡眠设置建议

- 保持您原有的系统睡眠时间（例如 15–60 分钟）与关闭显示器时间即可，Agent Awake **不会修改您的 Windows 电源计划**。
- 若使用 **模式 A（节能定时唤醒）**：
  1. 运行 `powercfg /a` 确认系统睡眠状态（传统 **S3 待机** 对 RTC 定时唤醒支持最稳定；部分 S0 现代待机笔记本可能限制唤醒计时器）。
  2. 在“控制面板 → 编辑电源计划 → 更改高级电源设置 → 睡眠 → 允许使用唤醒定时器”中确认已设为 **启用**。
  3. 若主板 BIOS 禁用了 RTC 唤醒或受限于现代待机，可在界面或托盘一键切换至 **模式 B（可靠续跑模式）**。

---

## 自动续跑与两种等待模式

| 模式 | 额度等待期间的行为 | 适用场景 |
|---|---|---|
| **模式 A：节能模式（默认）** | 释放防睡眠允许电脑正常睡眠，并在 `\AgentAwake\` 下创建 Windows 定时唤醒计划任务（`<WakeToRun>true</WakeToRun>`），到点唤醒后自动续跑 | 支持 S3 睡眠与 RTC 唤醒的台式机/笔记本 |
| **模式 B：可靠续跑模式（手动开启）** | 等待期间保持系统唤醒（仍允许息屏与锁屏），到点直接续跑 | BIOS 限制定时唤醒或希望稳妥无人值守的设备 |

> **如实说明**：自动续跑受客户端接口能力、账号状态、网络与 Windows 硬件唤醒能力共同影响，不能承诺在所有设备与所有客户端上 100% 自动恢复。

---

## 日常使用与常用命令

- **左键托盘图标**：打开或还原状态窗口（点击关闭仅隐藏至托盘，不中断后台守护）。
- **右键托盘图标**：暂停/恢复防睡眠、自定义临时保持唤醒（1–24 小时）、开关自动续跑、取消/立即重试待恢复任务、切换模式 A/B、开关自启动、查看日志、安全清除日志或彻底退出。
- **回退经典界面**：运行 `agent-awake-app.exe --legacy-ui` 即可随时切换回经典 Win32 状态窗口。

```powershell
agent-awake status [--json]
agent-awake hooks status|install|repair|uninstall [--agent codex|antigravity|all]
agent-awake pause on|off
agent-awake hold <1-24>h|<分钟数>|off
agent-awake resume list|cancel [--id ID]|locate --id ID|bind --id ID [--yes]|retry [--id ID]|enable|disable|mode energy|reliable
agent-awake uia-audit [--json]
agent-awake logs path|clear --yes
agent-awake autostart status|enable|disable
agent-awake scheduler list|clear
agent-awake diag
agent-awake shutdown
```

---

## 常见问题

**Q：为什么普通终端运行 `agent-awake diag` 提示 `powercfg /requests` 权限不足？**  
A：Windows 11 查询 `powercfg /requests` 需要管理员权限，但 Agent Awake 本身以普通用户权限即可正常调用 `PowerCreateRequest`/`PowerSetRequest` 实现防睡眠。

**Q：为什么“立即尝试恢复”按钮是灰色的？**  
A：仅当存在可自动恢复的待恢复任务时该按钮才会启用高亮，平时禁用可防止误操作。

**Q：为什么不把电脑一直保持不休眠？**  
A：Agent Awake 的核心价值正是“AI 干活时不睡、AI 干完活自动睡”，避免通宵任务结束后电脑整夜空转耗电。

---

## 安全与隐私

- 100% 本地运行：零网络监听端口、零遥测上报、零云端同步；
- Windows Named Pipe 仅限当前用户 SID、System 与管理员访问；
- 不持久化任何 API Key、OAuth Token、Cookie 或 SSH 私钥；
- 详见 [SECURITY.md](SECURITY.md) 与 [docs/SECURITY_REVIEW.md](docs/SECURITY_REVIEW.md)。

---

## 自行编译

环境要求：Windows 10/11 x64 + [Rust](https://rustup.rs/)（`stable`，MSVC 或 `x86_64-pc-windows-gnullvm`）：

```powershell
git clone https://github.com/LiangOptics/agent-awake.git
cd agent-awake

cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
powershell -ExecutionPolicy Bypass -File .\scripts\build-release.ps1
```

---

## 开发贡献

欢迎提交围绕检测稳定性、Windows 电源兼容性与轻量 UX 体验的 Issue 或 PR，提交前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)。

---

## 致谢与许可证

Agent Awake 在源码级整合与扩展了以下两个优秀的 MIT 开源项目，谨向原作者致谢：

- **[Barista](https://github.com/cb-117/barista)**（Copyright (c) 2026 Connor Bescos, MIT License）
- **[Agent Power Guard](https://github.com/Subham-Maity/agent-power-guard)**（Copyright (c) 2026 Agent Power Guard, MIT License）

本项目遵循 **[MIT License](LICENSE)** 开源，全部第三方依赖许可证详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
