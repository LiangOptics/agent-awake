# Agent Awake 系统架构设计（ARCHITECTURE）

## 1. 总体架构

Agent Awake 采用 **纯 Rust 原生双可执行文件、单守护进程、事件驱动 + 低频增量校核** 架构（无 Electron、无 WebView2、无常驻浏览器、无本地 TCP 端口）：

```text
+---------------------------+       +------------------------------+
| Codex Desktop / CLI       |       | Antigravity Desktop / CLI    |
|  - ~/.codex/hooks.json    |       |  - ~/.gemini/config/hooks.json|
|  - sessions/**/*.jsonl    |       |  - conversation_summaries.db |
|  - state_5.sqlite (RO)    |       |  - ConversationService (RO)  |
+-------------+-------------+       +--------------+---------------+
              | stdin JSON                         | stdin JSON
              v                                    v
        +------------------------------------------------+
        | agent-awake.exe (轻量 CLI / Hook / MCP / 计划任务入口) |
        +------------------------+-----------------------+
                                 | Windows Named Pipe
                                 | \\.\pipe\com.agentawake-<USER_SID>
                                 | (SDDL 仅当前用户 + 拒绝远程客户端)
                                 v
+-----------------------------------------------------------------------+
|              agent-awake-app.exe (系统托盘守护进程)                      |
|                                                                       |
|  +-----------------------+    +------------------------------------+  |
|  | Codex Rollout Monitor |    | Antigravity State & DB Monitor     |  |
|  | (增量偏移 tail + 额度)  |    | (mtime 触发只读 SQLite + LS API)    |  |
|  +-----------+-----------+    +-----------------+------------------+  |
|              |                                  |                     |
|              v                                  v                     |
|  +-----------------------------------------------------------------+  |
|  |              Unified Task Registry & 防误判状态机                 |  |
|  |  - Codex / Antigravity 独立会话表 + 30s 结束复核 + 信号丢失限时保护 |  |
|  |  - PID 创建时间校验 + 后台子任务跟踪 + 去重/乱序保护               |  |
|  +---------------+--------------------------------+----------------+  |
|                  |                                |                   |
|                  v                                v                   |
|  +-------------------------------+  +------------------------------+  |
|  | Windows Power Manager         |  | Auto-Resume Engine           |  |
|  | - PowerCreateRequest          |  | - pending_resumes.json       |  |
|  | - PowerRequestSystemRequired  |  | - 节能模式A (WakeToRun 计划)  |  |
|  | - 不阻息屏/锁屏/手动睡眠        |  | - 可靠模式B (息屏保活等待)    |  |
|  | - PowerRegisterSuspendResume  |  | - Codex CLI / agy 安全续跑    |  |
|  +-------------------------------+  +------------------------------+  |
|                                                                       |
|  +-----------------------------------------------------------------+  |
|  | 纯原生 Win32 托盘图标 (绿/灰/黄/红) + 简体中文菜单 + 原生状态窗口  |  |
|  +-----------------------------------------------------------------+  |
+-----------------------------------------------------------------------+
```

---

## 2. 模块划分

| 模块路径 | 职责说明 | 来源与演进 |
|---|---|---|
| `src/models.rs` | 统一任务模型、IPC 协议、配置结构、待恢复记录模型 | 改编自 Barista `models.rs` 并大幅扩展 |
| `src/power.rs` | Windows `PowerCreateRequest` / `PowerSetRequest` / `PowerClearRequest` 幂等管理 + `FakePower` 测试桩 + `WakeEventTracker` | 整合 Barista `power.rs` + APG `probes.rs` 唤醒回调 |
| `src/ipc.rs` | Windows 命名管道服务端与客户端（SDDL 当前用户隔离、拒绝远程、`CancelSynchronousIo` 超时保护） | 复用并重构自 Barista `control.rs` |
| `src/system.rs` | Windows 进程创建时间指纹（防 PID 复用）、进程树/子进程查询、SSH 子进程识别、电池状态与 `powercfg` 解析 | 整合 Barista `system.rs` + APG `probes.rs` |
| `src/signal.rs` | 滑动窗口占空比 + 滞回滤波器（仅用于辅助活动信号降噪） | 移植自 Agent Power Guard `signal.rs` |
| `src/registry.rs` | 统一 Task Registry 与防误判状态机（Codex/Antigravity 独立汇总、30s 结束延迟复核、等待审批超时、信号丢失限时保守保护、乱序与重复事件幂等） | 全新设计，融合两项目最佳实践 |
| `src/hooks.rs` | Codex (`~/.codex/hooks.json`) 与 Antigravity (`~/.gemini/config/hooks.json`) 的安全安装、备份、合并、修复、卸载与事件处理 | 复用 Barista Codex Hooks 并新增原生 Antigravity 2.0 Hooks |
| `src/codex_monitor.rs` | Codex Rollout JSONL 增量跟踪器、`usage_limit_exceeded` 与 `turn_aborted` 识别、`resets_at` 解析、只读 ChatGPT 额度查询 | 融合 Barista `codex_account.rs` 与针对 0.171 格式的增量监控 |
| `src/antigravity_monitor.rs` | Antigravity 只读状态监测（`conversation_summaries.db` mtime 增量检测 + 存活校验后的 `daemon/hub_*.json` `ConversationService` 查询） | 全新实现，面向 Antigravity 2.36 实测接口 |
| `src/mcp.rs` | 精简 stdio MCP 服务器（仅保活租约/心跳/释放/状态，无统计功能） | 精简改编自 Barista `mcp.rs` |
| `src/scheduler.rs` | Windows Task Scheduler 定时唤醒任务管理（XML `WakeToRun=true` 创建、查询、清理） | 全新实现 |
| `src/resume.rs` | 自动续跑引擎：持久化队列、恢复前活跃/目录安全核查、Codex `codex exec resume` 与 `agy --conversation --print` 调用、指数退避与去重锁 | 全新实现 |
| `src/config.rs` | 配置与日志轮转管理（`%LOCALAPPDATA%\AgentAwake\`） | 全新实现 |
| `src/win_ui.rs` | 纯原生 Win32 简体中文状态与设置窗口、四色托盘图标动态绘制（绿/灰/黄/红）、开机自启动与 Windows 原生通知 | 全新实现（替代 Barista 的 WebView2 面板） |
| `src/bin/agent_awake.rs` | 轻量 CLI 入口（`hook` / `hooks` / `mcp` / `status` / `resume` / `diag` / `autostart` / `scheduler`） | 统一辅助入口 |
| `src/bin/agent_awake_app.rs` | 系统托盘守护进程主入口（支持 `--background` / `--headless` / `--serve` 隔离测试模式） | 守护进程入口 |

---

## 3. 核心防误判策略

1. **可靠任务开始 -> 立即保护**：收到 Hooks（`UserPromptSubmit` / `PreInvocation` / `PreToolUse`）、Rollout `task_started`、Antigravity `RUN_STATE_RUNNING` 或 MCP `acquire` 后立即申请 `PowerRequestSystemRequired`。
2. **可靠任务结束 -> 延迟 30 秒复核**：收到 `Stop` / `task_complete` / `RUN_STATE_IDLE` 时进入 `FinishingGrace`（默认 30s，可配置），期间仍保持防睡眠；到期后复核无新事件、无 `not_fully_idle` 后台子任务、无活跃关联子进程后才释放电源请求。
3. **CPU 为 0% 仍保活**：等待模型响应、等待流式输出或执行远程 SSH 命令期间，依赖生命周期状态与 `RunningRemoteSsh` 标记维持唤醒，绝不以 CPU 利用率归零判定结束。
4. **空闲软件绝不误防睡眠**：不以进程存在、Language Server 存活、网络/代理/TUN/Tailscale/UU 远程连接存在作为保活条件。
5. **信号丢失有限保护**：已确认运行的任务若短时间失去状态信号，默认保守维持 `signal_loss_hold_secs`（180s）后结合进程存活与结构化日志复核，避免无限期防睡眠。
6. **等待用户确认**：默认保持唤醒，超过可配置的 `approval_wait_timeout_secs`（默认 1800s）后释放保护，防止无人值守卡在确认框导致整夜不睡。
7. **PID 复用与崩溃保护**：绑定进程创建时间戳指纹，主进程异常退出时立即清理无效任务，同时保留明确追踪的独立后台命令子进程直到其退出。
8. **隔离网络噪声**：完全不监测代理软件（v2rayN）、sing-box TUN、Tailscale、网易 UU 远程的常规连接或流量。
