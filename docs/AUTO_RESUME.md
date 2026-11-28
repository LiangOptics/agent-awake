# 额度恢复与自动续跑技术方案（AUTO_RESUME）

## 1. 客户端实测能力矩阵（Windows 11 x64 本机实测）

| 客户端 | 本机版本 | 额度耗尽识别机制 | 真实恢复时间获取 | 官方非交互续跑接口 | 自动续跑支持结论 |
|---|---|---|---|---|---|
| **Codex Desktop & CLI** | `OpenAI.Codex 26.1120.6357.0` (`codex-cli 0.171.0-alpha.13.2`) + npm `0.157.1` | 共享 `~/.codex/sessions/**/*.jsonl`：`task_complete.error.codex_error_info == "usage_limit_exceeded"`；`turn_aborted` 精确区分用户主动取消 | 1) 错误文案 `try again at <时间>` 精确解析；2) `token_count.rate_limits.primary/secondary.resets_at` Unix 时间戳；3) 按需只读 ChatGPT 额度接口 | `codex exec resume <SESSION_ID> "<PROMPT>"`（共享 `~/.codex/sessions` 与 `state_5.sqlite`，Desktop 与 CLI 会话互通） | **完全支持（官方无头原会话续跑）** |
| **Antigravity CLI (`agy`)** | `agy.EXE 1.2.12` | 官方 `Stop` Hook（`terminationReason == "ERROR"` 且 `error` 匹配 `RESOURCE_EXHAUSTED`/`quota`/`429`，`transcriptPath` 位于 `antigravity-cli/`） | 若错误文本无明确重置时间戳，按用户配置的 `fallback_retry_interval_secs`（默认 15 分钟）结合指数退避重试 | `agy.EXE --conversation <CONVERSATION_ID> --print "<PROMPT>"`（位于原项目目录） | **支持（官方 CLI 无头原会话续跑）** |
| **Antigravity Desktop** | `Antigravity 2.36.0` (`language_server.exe`) | 官方 `Stop` Hook（`terminationReason == "ERROR"` + 额度关键字） | 错误文本或配置默认重试提醒时间 | **经实测验证**：Desktop 会话存储于 `~/.gemini/antigravity/conversations/`，与 CLI 目录重叠为 0；`ConversationService` 仅暴露 `Create/List/Get/Update/Delete`，**无官方无头继续已有 Desktop 会话的 RPC** | **不支持无头自动续跑**；诚实标记为 `ManualOnly`，保存恢复记录并弹出 Windows 原生通知，**严禁键鼠/坐标模拟点击** |

---

## 2. 持久化待续跑记录结构

保存路径：`%LOCALAPPDATA%\AgentAwake\pending_resumes.json`（原子写入，程序重启后自动恢复等待队列）。

保存字段仅包含必要上下文（**绝不保存明文 Token、Cookie 或 SSH 私钥**）：
- `id`、`client`（`codex` / `antigravity_cli` / `antigravity_desktop`）、`session_id`、`task_id`
- `cwd`（原项目工作目录）、`interrupted_at`、`reason`
- `quota_reset_at`、`reset_time_source`（标明来自官方时间戳 / 错误文案 / 只读接口 / 配置间隔）
- `minimal_context`（会话标题摘要）
- `sandbox_policy`、`approval_mode`、`model`（只读自 Codex `state_5.sqlite`）
- `retry_count`、`max_retries`（默认 5）、`next_attempt_at`、`status`、`can_auto_resume`、`scheduler_task_name`

---

## 3. 额度等待期间的睡眠策略（模式 A / 模式 B）

### 模式 A：节能模式（默认启用）
1. 当某任务因额度耗尽暂停时：
   - 若另一个 Agent（例如 Antigravity）仍在执行任务，继续保持系统唤醒；
   - 若无其他活跃任务，立即调用 `PowerClearRequest` 释放防睡眠请求，允许 Windows 按原有策略正常进入 S3 睡眠。
2. 在 `\AgentAwake\Resume_<id>` 命名空间下创建 Windows Task Scheduler 一次性计划任务，XML 显式配置 `<WakeToRun>true</WakeToRun>`、`<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>`，计划时间设为 `quota_reset_at + reset_safety_buffer_secs`（默认 +20 秒）。
3. 定时唤醒后执行 `agent-awake.exe resume-tick --id <id>`（同时 `WakeEventTracker` 收到 `PBT_APMRESUMEAUTOMATIC` 通知），重新检查：
   - 会话是否已被原客户端自行继续；
   - 原项目目录是否存在；
   - 额度是否已真正恢复。
4. 确认可恢复后，**先申请 `PowerRequestSystemRequired` 防睡眠保护，再拉起官方续跑命令**。
5. 若额度仍未恢复或拉起失败，立即释放无用保活请求，按指数退避（2m → 4m → 8m → 16m → 30m，或接口返回的新重置时间）顺延下一次唤醒。
6. **若创建 `WakeToRun` 任务失败，绝不偷偷切换成永久保活**，而是保持节能模式并在状态窗口和系统通知中明确提示。

### 模式 B：可靠续跑模式（仅用户主动选择）
- 仅在用户主动在托盘菜单或 CLI (`agent-awake resume mode reliable`) 启用后生效；
- 存在可自动续跑的待恢复任务期间，保持 `PowerRequestSystemRequired`（**仍允许显示器自动关闭和锁屏**），避免在不支持硬件 RTC 唤醒的主板/电源策略下错过续跑窗口。

---

## 4. 安全边界与防重复机制

1. **严格限定触发条件**：仅当确认任务因额度耗尽（`usage_limit_exceeded` / `RESOURCE_EXHAUSTED` 等）暂停时才入队；用户主动取消（`turn_aborted` / `USER_CANCELED`）和正常完成的任务绝不自动恢复。
2. **绝不重复启动同一会话**：
   - 内存级 `in_flight` 去重锁；
   - 恢复前查询 `TaskRegistry`、Codex `state_5.sqlite` 的 `updated_at`（若晚于中断时间 >15 秒则判定原客户端已自行继续）以及 Antigravity `conversation_summaries.db` 运行态。
3. **保留原权限与审批边界**：
   - Codex 恢复命令严禁附加 `--dangerously-bypass-approvals-and-sandbox` 或 `--dangerously-bypass-hook-trust`；
   - `agy` 恢复命令严禁附加 `--dangerously-skip-permissions`；
   - 绝不自动批准原本需要用户确认的操作，绝不切换账户规避额度限制。
4. **防重复执行副作用**：恢复指令明确要求模型先核查项目当前文件变更与任务进度，仅从尚未完成的位置安全继续，禁止重复执行已完成的文件删除、部署或数据库变更。
5. **随时可取消与手动重试**：支持通过托盘菜单或 CLI 一键取消待恢复任务（同时删除对应计划任务）或立即手动触发重试。
