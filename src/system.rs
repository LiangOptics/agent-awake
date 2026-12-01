//! Windows 进程指纹（防 PID 复用）、进程树查询、SSH 远程命令识别、只读 winsqlite3 桥接与 powercfg 诊断。
//! 部分进程检查复用自 Barista (`rust/barista/src/system.rs`, Copyright (c) 2026 Connor Bescos, MIT License)，
//! `powercfg /requests` 解析参考自 Agent Power Guard (`src/probes.rs`, Copyright (c) 2026 Agent Power Guard, MIT License)。

use crate::signal::ProbeHealth;
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 返回进程唯一创建时间指纹，用于防止 Windows PID 复用误判。进程不存在或已退出时返回 None。
pub fn process_identity(pid: i32) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    imp::process_identity(pid)
}

/// 返回进程的可执行文件完整路径与本地启动时间字符串（若存活且可查询）。
pub fn process_details(pid: i32) -> Option<(Option<String>, Option<String>, Option<String>)> {
    if pid <= 0 {
        return None;
    }
    imp::process_details(pid)
}

/// 返回 (parent_pid, 小写无后缀进程名)。
pub fn parent_and_name(pid: i32) -> Option<(i32, String)> {
    if pid <= 0 {
        return None;
    }
    imp::parent_and_name(pid)
}

/// 返回全部进程的 (pid, ppid, 小写无后缀进程名)。
pub fn list_processes() -> Vec<(i32, i32, String)> {
    imp::list_processes()
}

/// 查找指定父进程的直接子进程。
pub fn child_pids(parent: i32) -> Vec<i32> {
    list_processes()
        .into_iter()
        .filter(|(_, ppid, _)| *ppid == parent)
        .map(|(pid, _, _)| pid)
        .collect()
}

/// 递归获取某进程的所有后代进程 (pid, name)。
pub fn descendant_processes(root_pid: i32) -> Vec<(i32, String)> {
    let table = list_processes();
    let mut visited = HashSet::new();
    visited.insert(root_pid);
    let mut result = Vec::new();
    let mut grew = true;
    while grew {
        grew = false;
        for (pid, ppid, name) in &table {
            if visited.contains(ppid) && visited.insert(*pid) {
                result.push((*pid, name.clone()));
                grew = true;
            }
        }
    }
    result
}

/// 判断某 Agent 进程树下是否存在正在运行的 SSH / SCP / SFTP / Rsync 远程客户端子进程。
pub fn has_ssh_descendant(root_pid: i32) -> bool {
    descendant_processes(root_pid).into_iter().any(|(_, name)| {
        matches!(
            name.as_str(),
            "ssh" | "scp" | "sftp" | "rsync" | "plink" | "mosh-client"
        )
    })
}

/// 判断命令行文本是否代表 SSH 远程命令（用于 Hook PreToolUse 检测）。
pub fn is_ssh_command_text(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    for token in lower
        .split(|c: char| c.is_whitespace() || matches!(c, '|' | ';' | '&' | '(' | ')' | '"' | '\''))
    {
        let base = token
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .trim_end_matches(".exe");
        if matches!(
            base,
            "ssh" | "scp" | "sftp" | "rsync" | "plink" | "pscp" | "psftp"
        ) {
            return true;
        }
    }
    false
}

/// 判断某进程名是否为本机常规代理/远程控制/编辑器空闲背景进程（绝不可单独作为保活依据）。
pub fn is_ignored_background_network_app(process_name: &str) -> bool {
    let lower = process_name.to_ascii_lowercase();
    let base = lower.strip_suffix(".exe").unwrap_or(&lower);
    matches!(
        base,
        "v2rayn"
            | "xray"
            | "sing-box"
            | "clash"
            | "mihomo"
            | "tailscaled"
            | "tailscale-ipn"
            | "uu"
            | "uuremote"
            | "netease_uu"
            | "language_server"
            | "rust-analyzer"
            | "clangd"
            | "pyrefly"
    )
}

/// 沿当前进程向上寻找最近的非 Shell 祖先（即触发 Hook 的 Agent 进程 PID）。
pub fn agent_process_id() -> Option<i32> {
    const SHELLS: [&str; 12] = [
        "sh",
        "bash",
        "zsh",
        "dash",
        "fish",
        "env",
        "cmd",
        "powershell",
        "pwsh",
        "conhost",
        "agent-awake",
        "barista",
    ];
    let mut current = parent_and_name(std::process::id() as i32)?.0;
    for _ in 0..8 {
        if current <= 4 {
            return None;
        }
        let (parent, name) = parent_and_name(current)?;
        if !SHELLS.contains(&name.trim_matches('-')) {
            return Some(current);
        }
        current = parent;
    }
    None
}

/// 分离式启动子进程（无控制台黑窗，独立进程组）。
pub fn detach_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
}

/// 隐藏控制台窗口执行短命令。
pub fn no_window_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// `powercfg /requests` 解析结果（兼容中英文 Windows 输出）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PowerRequestsReport {
    pub health: ProbeHealth,
    pub system_owners: Vec<String>,
    pub display_owners: Vec<String>,
    pub raw_output: String,
}

pub fn parse_powercfg_requests(stdout: &str, stderr: &str, exit_ok: bool) -> PowerRequestsReport {
    let combined = format!("{stdout}\n{stderr}");
    let lower = combined.to_ascii_lowercase();
    if !exit_ok
        || lower.contains("requires administrator")
        || lower.contains("access is denied")
        || combined.contains("需要管理员权限")
        || combined.contains("拒绝访问")
    {
        return PowerRequestsReport {
            health: ProbeHealth::Unavailable("powercfg /requests 需要管理员权限".to_string()),
            system_owners: Vec::new(),
            display_owners: Vec::new(),
            raw_output: combined,
        };
    }

    let mut section = "";
    let mut system_owners = Vec::new();
    let mut display_owners = Vec::new();
    for line in stdout.lines() {
        let t = line.trim();
        if t.is_empty() || t == "None." || t == "无。" {
            continue;
        }
        if t.starts_with("DISPLAY:") {
            section = "DISPLAY";
        } else if t.starts_with("SYSTEM:") {
            section = "SYSTEM";
        } else if t.starts_with("AWAYMODE:")
            || t.starts_with("EXECUTION:")
            || t.starts_with("PERFBOOST:")
            || t.starts_with("ACTIVELOCKSCREEN:")
        {
            section = "";
        } else if t.starts_with('[') {
            match section {
                "SYSTEM" => system_owners.push(t.to_string()),
                "DISPLAY" => display_owners.push(t.to_string()),
                _ => {}
            }
        }
    }

    PowerRequestsReport {
        health: ProbeHealth::Available,
        system_owners,
        display_owners,
        raw_output: stdout.to_string(),
    }
}

pub fn query_powercfg_requests() -> PowerRequestsReport {
    match no_window_command("powercfg").arg("/requests").output() {
        Ok(out) => parse_powercfg_requests(
            &decode_windows_output(&out.stdout),
            &decode_windows_output(&out.stderr),
            out.status.success(),
        ),
        Err(e) => PowerRequestsReport {
            health: ProbeHealth::Unavailable(format!("无法执行 powercfg: {e}")),
            ..Default::default()
        },
    }
}

/// Windows 控制台在中文系统下可能输出 UTF-8 或 GBK/OEM 文本，优先 UTF-8，失败则有损解码。
pub fn decode_windows_output(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        // 通过 MultiByteToWideChar(CP_ACP) 正确解码简体中文 Windows 控制台输出（CP936/GBK）。
        extern "system" {
            fn MultiByteToWideChar(
                code_page: u32,
                flags: u32,
                multi_byte: *const u8,
                cb_multi_byte: i32,
                wide_char: *mut u16,
                cch_wide_char: i32,
            ) -> i32;
        }
        const CP_ACP: u32 = 0;
        unsafe {
            let len = MultiByteToWideChar(
                CP_ACP,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                std::ptr::null_mut(),
                0,
            );
            if len > 0 {
                let mut wide = vec![0u16; len as usize];
                let written = MultiByteToWideChar(
                    CP_ACP,
                    0,
                    bytes.as_ptr(),
                    bytes.len() as i32,
                    wide.as_mut_ptr(),
                    len,
                );
                if written > 0 {
                    return String::from_utf16_lossy(&wide[..written as usize]);
                }
            }
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// 对日志与持久化错误信息中的 OAuth Token、Cookie、API Key、密码等敏感凭据进行脱敏。
pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();
    // 1. 脱敏 Bearer Token
    out = redact_after_prefix(&out, "Bearer ");
    out = redact_after_prefix(&out, "bearer ");
    // 2. 脱敏 Cookie / Set-Cookie 整段值
    out = redact_header_value(&out, "Cookie:");
    out = redact_header_value(&out, "cookie:");
    out = redact_header_value(&out, "Set-Cookie:");
    out = redact_header_value(&out, "set-cookie:");
    // 3. 脱敏常见 JSON/KV 敏感字段
    for key in [
        "access_token",
        "refresh_token",
        "id_token",
        "api_key",
        "apikey",
        "password",
        "passwd",
        "secret",
        "authorization",
    ] {
        out = redact_kv_secret(&out, key);
    }
    // 4. 脱敏 sk- 开头密钥
    out = redact_sk_tokens(&out);
    out
}

fn redact_after_prefix(input: &str, prefix: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        result.push_str(&rest[..idx + prefix.len()]);
        let after = &rest[idx + prefix.len()..];
        let tok_len = after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '}' | ')'))
            .unwrap_or(after.len());
        if tok_len > 0 {
            result.push_str("[REDACTED]");
        }
        rest = &after[tok_len..];
    }
    result.push_str(rest);
    result
}

fn redact_header_value(input: &str, header: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(header) {
        result.push_str(&rest[..idx + header.len()]);
        let after = &rest[idx + header.len()..];
        let end = after.find(['\r', '\n']).unwrap_or(after.len());
        result.push_str(" [REDACTED]");
        rest = &after[end..];
    }
    result.push_str(rest);
    result
}

fn redact_kv_secret(input: &str, key: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut result = String::with_capacity(input.len());
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find(key) {
        let idx = pos + rel;
        let after_key = idx + key.len();
        let tail = &input[after_key..];
        let trimmed = tail.trim_start_matches(['"', '\'', ' ']);
        let sep_offset = tail.len() - trimmed.len();
        if trimmed.starts_with(':') || trimmed.starts_with('=') {
            let val_start_in_tail = sep_offset + 1;
            let after_sep = &tail[val_start_in_tail..];
            let ws_len = after_sep.len() - after_sep.trim_start().len();
            let val_part = &after_sep[ws_len..];
            let (quote_prefix, val_body) = if let Some(b) = val_part.strip_prefix('"') {
                ("\"", b)
            } else if let Some(b) = val_part.strip_prefix('\'') {
                ("'", b)
            } else {
                ("", val_part)
            };
            let val_len = if !quote_prefix.is_empty() {
                val_body.find(quote_prefix).unwrap_or(val_body.len())
            } else {
                val_body
                    .find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '&' | '}' | ')'))
                    .unwrap_or(val_body.len())
            };
            let prefix_end = after_key + val_start_in_tail + ws_len + quote_prefix.len();
            result.push_str(&input[pos..prefix_end]);
            result.push_str("[REDACTED]");
            pos = prefix_end + val_len;
        } else {
            result.push_str(&input[pos..after_key]);
            pos = after_key;
        }
    }
    result.push_str(&input[pos..]);
    result
}

fn redact_sk_tokens(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("sk-") {
        let prev_ok = idx == 0
            || !rest[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let after = &rest[idx..];
        let tok_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
            .unwrap_or(after.len());
        if prev_ok && tok_len >= 16 {
            result.push_str(&rest[..idx]);
            result.push_str("sk-[REDACTED]");
            rest = &after[tok_len..];
        } else {
            result.push_str(&rest[..idx + 3]);
            rest = &rest[idx + 3..];
        }
    }
    result.push_str(rest);
    result
}

/// 进程级/跨进程 Windows 命名互斥锁守卫（防止多个计划任务或调度器并发执行同一续跑任务）。
pub struct NamedMutexGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(not(windows))]
    _dummy: (),
}

#[cfg(windows)]
unsafe impl Send for NamedMutexGuard {}

impl NamedMutexGuard {
    /// 尝试获取命名互斥锁（`timeout_ms = 0` 表示立即非阻塞尝试）。
    pub fn try_acquire(name: &str, timeout_ms: u32) -> Option<Self> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
            use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
            let safe: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '\\') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let wide: Vec<u16> = safe.encode_utf16().chain([0]).collect();
            unsafe {
                let handle = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
                if handle.is_null() {
                    return None;
                }
                let wait = WaitForSingleObject(handle, timeout_ms);
                if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
                    Some(Self { handle })
                } else {
                    CloseHandle(handle);
                    None
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (name, timeout_ms);
            Some(Self { _dummy: () })
        }
    }
}

impl Drop for NamedMutexGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::ReleaseMutex;
            ReleaseMutex(self.handle);
            CloseHandle(self.handle);
        }
    }
}

/// 操作系统级写入锁三态探测结果（无法可靠判断时返回 `Unknown`，绝不误报已释放或已占用）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OsLockStatus {
    /// 已通过 OS `LockFileEx` 非破坏性探测明确确认未加锁。
    #[default]
    Unlocked,
    /// 已通过 OS `LockFileEx` / 共享冲突明确确认被其他进程持有独占锁。
    Locked,
    /// 探测遭遇权限/IO 异常或无法可靠判定真实锁持有状态 -> 对应 `LOCK_STATUS_UNKNOWN`。
    Unknown,
}

impl OsLockStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unlocked => "UNLOCKED",
            Self::Locked => "LOCKED",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// 持有某 Thread 写入锁的进程归属信息（含可执行路径与进程启动时间，防止 PID 复用误认）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriterLockHolder {
    pub pid: i32,
    pub process_name: String,
    pub executable_path: Option<String>,
    pub start_time: Option<String>,
    pub identity: Option<String>,
    pub is_codex_process: bool,
}

/// `.codex/thread-writer-locks/<thread_id>.lock` 的真实 OS 锁探测结果（绝不仅仅判断文件是否存在或 PID 是否存在）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriterLockInspection {
    /// 被探测的锁文件绝对路径。
    pub lock_path: Option<String>,
    /// 锁文件是否存在于磁盘（仅供日志诊断，不作为是否加锁依据）。
    pub lock_file_exists: bool,
    /// 三态 OS 锁探测结果：`Unlocked` / `Locked` / `Unknown`。
    pub os_lock_status: OsLockStatus,
    /// 便捷布尔标志（仅当 `os_lock_status == OsLockStatus::Locked` 时为 `true`）。
    pub is_locked: bool,
    /// 通过 Windows Restart Manager (`rstrtmgr.dll`) 识别到的真实锁持有进程列表（已校验 PID 存活及可执行路径）。
    pub holders: Vec<WriterLockHolder>,
    /// 探测过程诊断信息。
    pub detail: Option<String>,
}

impl WriterLockInspection {
    pub fn primary_holder(&self) -> Option<&WriterLockHolder> {
        self.holders
            .iter()
            .find(|h| h.is_codex_process)
            .or_else(|| self.holders.first())
    }

    pub fn primary_holder_pid(&self) -> Option<i32> {
        self.primary_holder().map(|h| h.pid)
    }

    pub fn is_unknown(&self) -> bool {
        self.os_lock_status == OsLockStatus::Unknown
    }
}

/// 非破坏性检测 Codex Thread 的真实 OS 写入锁持有状态及持有者 PID。
/// - 绝不删除、截断或抢占任何 `.lock` 文件；
/// - 若磁盘上存在残留 `.lock` 文件但 OS 未加锁且无活跃持有进程，明确返回 `OsLockStatus::Unlocked`；
/// - 若 OS 锁探测出现不可判定的异常，返回 `OsLockStatus::Unknown`（绝不误报已释放或已占用）。
pub fn inspect_thread_writer_lock(lock_path: &Path) -> WriterLockInspection {
    let path_str = lock_path.to_string_lossy().into_owned();
    if !lock_path.exists() {
        return WriterLockInspection {
            lock_path: Some(path_str),
            lock_file_exists: false,
            os_lock_status: OsLockStatus::Unlocked,
            is_locked: false,
            holders: Vec::new(),
            detail: None,
        };
    }

    #[cfg(windows)]
    {
        imp::inspect_file_lock_windows(lock_path)
    }
    #[cfg(not(windows))]
    {
        WriterLockInspection {
            lock_path: Some(path_str),
            lock_file_exists: true,
            os_lock_status: OsLockStatus::Unknown,
            is_locked: false,
            holders: Vec::new(),
            detail: Some("非 Windows 平台跳过 LockFileEx 探测".to_string()),
        }
    }
}

/// 轻量级唤醒后网络就绪检查（仅查本机 OS 路由表，不向 OpenAI 接口发包，避免高频外网探测）。
pub fn is_network_route_ready() -> bool {
    // UDP connect 仅执行本地内核路由决策，不会产生任何网络数据包；无默认路由或网卡未就绪时会立即返回错误。
    let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else {
        return false;
    };
    sock.connect("1.1.1.1:443").is_ok() || sock.connect("8.8.8.8:443").is_ok()
}

/// 检查唤醒后的系统时间是否处于合理范围（防 CMOS/休眠恢复瞬间时钟倒退或异常跳变）。
pub fn is_system_clock_sane(now_ts: f64, last_seen_ts: Option<f64>) -> bool {
    if !now_ts.is_finite() || now_ts < 1_700_000_000.0 {
        return false;
    }
    if let Some(prev) = last_seen_ts {
        // 允许小幅 NTP 回拨（<= 60s），若出现大幅倒退（> 300s）视为时钟异常未稳定
        if now_ts + 300.0 < prev {
            return false;
        }
    }
    true
}

/// 列出当前正在运行的 `codex` 相关进程 PID（用于唤醒后状态核查与防重复检查）。
pub fn find_codex_process_pids() -> Vec<i32> {
    list_processes()
        .into_iter()
        .filter(|(_, _, name)| name == "codex")
        .map(|(pid, _, _)| pid)
        .collect()
}

/// 一次性运行只读电源能力诊断（`powercfg /a`, `/waketimers`, `/lastwake`, `/requests`）。
pub fn run_power_diagnostics() -> String {
    let mut out = String::new();
    for args in [
        &["/a"][..],
        &["/waketimers"][..],
        &["/lastwake"][..],
        &["/requests"][..],
    ] {
        out.push_str(&format!("=== powercfg {} ===\n", args.join(" ")));
        match no_window_command("powercfg").args(args).output() {
            Ok(res) => {
                let s = decode_windows_output(&res.stdout);
                let e = decode_windows_output(&res.stderr);
                if !s.trim().is_empty() {
                    out.push_str(s.trim());
                    out.push('\n');
                }
                if !e.trim().is_empty() {
                    out.push_str(e.trim());
                    out.push('\n');
                }
            }
            Err(err) => out.push_str(&format!("执行失败: {err}\n")),
        }
        out.push('\n');
    }
    out
}

/// 动态加载 Windows 11 内置 `winsqlite3.dll` 执行只读 SQLite 查询（零 C 编译器依赖）。
#[cfg(windows)]
pub mod winsqlite {
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::path::Path;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    const SQLITE_OK: c_int = 0;
    const SQLITE_ROW: c_int = 100;
    const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
    const SQLITE_OPEN_URI: c_int = 0x0000_0040;

    type FnOpenV2 =
        unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
    type FnCloseV2 = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnBusyTimeout = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type FnPrepareV2 = unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        c_int,
        *mut *mut c_void,
        *mut *const c_char,
    ) -> c_int;
    type FnStep = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnFinalize = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnColumnCount = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char;

    struct Api {
        open_v2: FnOpenV2,
        close_v2: FnCloseV2,
        busy_timeout: FnBusyTimeout,
        prepare_v2: FnPrepareV2,
        step: FnStep,
        finalize: FnFinalize,
        column_count: FnColumnCount,
        column_text: FnColumnText,
    }

    unsafe impl Sync for Api {}
    unsafe impl Send for Api {}

    static API: OnceLock<Option<Api>> = OnceLock::new();

    fn load_api() -> Option<&'static Api> {
        API.get_or_init(|| unsafe {
            let name: Vec<u16> = "winsqlite3.dll".encode_utf16().chain([0]).collect();
            let module = LoadLibraryW(name.as_ptr());
            if module.is_null() {
                return None;
            }
            macro_rules! sym {
                ($s:literal, $t:ty) => {{
                    let ptr = GetProcAddress(module, concat!($s, "\0").as_ptr())?;
                    #[allow(clippy::missing_transmute_annotations)]
                    std::mem::transmute::<_, $t>(ptr)
                }};
            }
            Some(Api {
                open_v2: sym!("sqlite3_open_v2", FnOpenV2),
                close_v2: sym!("sqlite3_close_v2", FnCloseV2),
                busy_timeout: sym!("sqlite3_busy_timeout", FnBusyTimeout),
                prepare_v2: sym!("sqlite3_prepare_v2", FnPrepareV2),
                step: sym!("sqlite3_step", FnStep),
                finalize: sym!("sqlite3_finalize", FnFinalize),
                column_count: sym!("sqlite3_column_count", FnColumnCount),
                column_text: sym!("sqlite3_column_text", FnColumnText),
            })
        })
        .as_ref()
    }

    /// 以只读模式打开 SQLite 数据库并执行单条 SELECT，每行按字符串列返回。
    pub fn query_rows(db_path: &Path, sql: &str) -> Result<Vec<Vec<Option<String>>>, String> {
        let api = load_api().ok_or_else(|| "winsqlite3.dll 不可用".to_string())?;
        if !db_path.is_file() {
            return Err("数据库文件不存在".to_string());
        }
        // 使用 file: URI + mode=ro + immutable=0，避免锁定或写入目标客户端数据库。
        let normalized = db_path.to_string_lossy().replace('\\', "/");
        let uri = format!("file:/{normalized}?mode=ro");
        let c_uri = CString::new(uri).map_err(|e| e.to_string())?;
        let c_sql = CString::new(sql).map_err(|e| e.to_string())?;

        unsafe {
            let mut db: *mut c_void = std::ptr::null_mut();
            let rc = (api.open_v2)(
                c_uri.as_ptr(),
                &mut db,
                SQLITE_OPEN_READONLY | SQLITE_OPEN_URI,
                std::ptr::null(),
            );
            if rc != SQLITE_OK || db.is_null() {
                if !db.is_null() {
                    (api.close_v2)(db);
                }
                return Err(format!("sqlite3_open_v2 失败 (rc={rc})"));
            }
            (api.busy_timeout)(db, 500);

            let mut stmt: *mut c_void = std::ptr::null_mut();
            let rc = (api.prepare_v2)(db, c_sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut());
            if rc != SQLITE_OK || stmt.is_null() {
                (api.close_v2)(db);
                return Err(format!("sqlite3_prepare_v2 失败 (rc={rc})"));
            }

            let cols = (api.column_count)(stmt);
            let mut rows = Vec::new();
            loop {
                let step_rc = (api.step)(stmt);
                if step_rc == SQLITE_ROW {
                    let mut row = Vec::with_capacity(cols.max(0) as usize);
                    for i in 0..cols {
                        let ptr = (api.column_text)(stmt, i);
                        if ptr.is_null() {
                            row.push(None);
                        } else {
                            let val = CStr::from_ptr(ptr).to_string_lossy().into_owned();
                            row.push(Some(val));
                        }
                    }
                    rows.push(row);
                } else {
                    break;
                }
            }

            (api.finalize)(stmt);
            (api.close_v2)(db);
            Ok(rows)
        }
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, INVALID_HANDLE_VALUE, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    pub fn process_identity(pid: i32) -> Option<String> {
        process_details(pid).and_then(|(ident, _, _)| ident)
    }

    /// 返回 `(creation_fingerprint, executable_path, local_start_time_label)`；进程不存在或已退出返回 `None`。
    pub fn process_details(pid: i32) -> Option<(Option<String>, Option<String>, Option<String>)> {
        use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32);
            if handle.is_null() {
                return None;
            }
            let mut code = 0u32;
            let running = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
            if !running {
                CloseHandle(handle);
                return None;
            }
            let zero = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
            let timed =
                GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0;
            let (ident, start_label) = if timed {
                let raw =
                    (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
                // Windows FILETIME 以 1601-01-01 为起点，单位 100ns；与 Unix epoch (1970-01-01) 相差 11644473600 秒
                const WINDOWS_TO_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;
                let label = raw.checked_sub(WINDOWS_TO_UNIX_EPOCH_100NS).map(|ticks| {
                    let secs = (ticks / 10_000_000) as f64;
                    crate::models::format_local_time(secs)
                });
                (Some(raw.to_string()), label)
            } else {
                (None, None)
            };

            let mut path_buf = vec![0u16; 1024];
            let mut size = path_buf.len() as u32;
            let exe_path =
                if QueryFullProcessImageNameW(handle, 0, path_buf.as_mut_ptr(), &mut size) != 0
                    && size > 0
                {
                    Some(String::from_utf16_lossy(&path_buf[..size as usize]))
                } else {
                    None
                };
            CloseHandle(handle);
            Some((ident, exe_path, start_label))
        }
    }

    pub fn list_processes() -> Vec<(i32, i32, String)> {
        let mut result = Vec::new();
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return result;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
                let name = name.strip_suffix(".exe").unwrap_or(&name).to_string();
                result.push((
                    entry.th32ProcessID as i32,
                    entry.th32ParentProcessID as i32,
                    name,
                ));
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        result
    }

    pub fn parent_and_name(pid: i32) -> Option<(i32, String)> {
        list_processes()
            .into_iter()
            .find(|(p, _, _)| *p == pid)
            .map(|(_, ppid, name)| (ppid, name))
    }

    /// 通过 `LockFileEx(LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY)` + 动态加载 `rstrtmgr.dll`
    /// 非破坏性地探测文件是否被其他进程真实锁定及持有者 PID。
    pub fn inspect_file_lock_windows(path: &std::path::Path) -> super::WriterLockInspection {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;
        use std::sync::OnceLock;
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, GENERIC_READ,
            GENERIC_WRITE, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, LockFileEx, UnlockFileEx, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
            OPEN_EXISTING,
        };
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        use windows_sys::Win32::System::IO::OVERLAPPED;

        let holders = query_restart_manager_holders(path);
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();

        let (os_lock_status, detail) = unsafe {
            let h = CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                let err = GetLastError();
                if err == ERROR_SHARING_VIOLATION || err == ERROR_LOCK_VIOLATION {
                    (
                        super::OsLockStatus::Locked,
                        Some(format!("文件共享/独占锁冲突 (win32={err})")),
                    )
                } else {
                    (
                        super::OsLockStatus::Unknown,
                        Some(format!(
                            "CreateFileW 探测锁文件返回非锁冲突异常 (win32={err})，标记 LOCK_STATUS_UNKNOWN"
                        )),
                    )
                }
            } else {
                let mut ov: OVERLAPPED = std::mem::zeroed();
                let acquired = LockFileEx(
                    h,
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    1,
                    0,
                    &mut ov,
                );
                let result = if acquired != 0 {
                    // 成功获取说明无人持有 OS 字节独占锁，立刻释放并关闭句柄，绝不删除文件
                    let mut uov: OVERLAPPED = std::mem::zeroed();
                    UnlockFileEx(h, 0, 1, 0, &mut uov);
                    let codex_handle_holder = holders.iter().any(|h| h.is_codex_process);
                    if codex_handle_holder {
                        (
                            super::OsLockStatus::Unknown,
                            Some("LockFileEx 未命中但 Restart Manager 检测到活跃 Codex 进程仍持有句柄，标记 LOCK_STATUS_UNKNOWN".to_string()),
                        )
                    } else {
                        (super::OsLockStatus::Unlocked, None)
                    }
                } else {
                    let err = GetLastError();
                    if err == ERROR_LOCK_VIOLATION || err == ERROR_SHARING_VIOLATION {
                        (
                            super::OsLockStatus::Locked,
                            Some(format!(
                                "LockFileEx 检测到 OS 独占写锁已被持有 (win32={err})"
                            )),
                        )
                    } else {
                        (
                            super::OsLockStatus::Unknown,
                            Some(format!(
                                "LockFileEx 返回未知错误 (win32={err})，标记 LOCK_STATUS_UNKNOWN"
                            )),
                        )
                    }
                };
                CloseHandle(h);
                result
            }
        };

        return super::WriterLockInspection {
            lock_path: Some(path.to_string_lossy().into_owned()),
            lock_file_exists: true,
            os_lock_status,
            is_locked: os_lock_status == super::OsLockStatus::Locked,
            holders,
            detail,
        };

        // ---- 动态加载 rstrtmgr.dll 查询真实锁持有进程 ----
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct RmUniqueProcess {
            dw_process_id: u32,
            process_start_time_low: u32,
            process_start_time_high: u32,
        }

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct RmProcessInfo {
            process: RmUniqueProcess,
            str_app_name: [u16; 256],
            str_service_short_name: [u16; 64],
            application_type: i32,
            app_status: u32,
            ts_session_id: u32,
            b_restartable: i32,
        }

        type FnRmStartSession = unsafe extern "system" fn(*mut u32, u32, *mut u16) -> u32;
        type FnRmEndSession = unsafe extern "system" fn(u32) -> u32;
        type FnRmRegisterResources = unsafe extern "system" fn(
            u32,
            u32,
            *const *const u16,
            u32,
            *const c_void,
            u32,
            *const *const u16,
        ) -> u32;
        type FnRmGetList =
            unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut RmProcessInfo, *mut u32) -> u32;

        struct RmApi {
            start: FnRmStartSession,
            end: FnRmEndSession,
            register: FnRmRegisterResources,
            get_list: FnRmGetList,
        }
        unsafe impl Send for RmApi {}
        unsafe impl Sync for RmApi {}

        static RM_API: OnceLock<Option<RmApi>> = OnceLock::new();

        fn load_rm_api() -> Option<&'static RmApi> {
            RM_API
                .get_or_init(|| unsafe {
                    let lib: Vec<u16> = "rstrtmgr.dll".encode_utf16().chain([0]).collect();
                    let module = LoadLibraryW(lib.as_ptr());
                    if module.is_null() {
                        return None;
                    }
                    macro_rules! sym {
                        ($s:literal, $t:ty) => {{
                            let ptr = GetProcAddress(module, concat!($s, "\0").as_ptr())?;
                            #[allow(clippy::missing_transmute_annotations)]
                            std::mem::transmute::<_, $t>(ptr)
                        }};
                    }
                    Some(RmApi {
                        start: sym!("RmStartSession", FnRmStartSession),
                        end: sym!("RmEndSession", FnRmEndSession),
                        register: sym!("RmRegisterResources", FnRmRegisterResources),
                        get_list: sym!("RmGetList", FnRmGetList),
                    })
                })
                .as_ref()
        }

        fn query_restart_manager_holders(path: &std::path::Path) -> Vec<super::WriterLockHolder> {
            let Some(api) = load_rm_api() else {
                return Vec::new();
            };
            let mut session: u32 = 0;
            let mut key: [u16; 64] = [0; 64];
            let res = unsafe { (api.start)(&mut session, 0, key.as_mut_ptr()) };
            if res != 0 {
                return Vec::new();
            }

            let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            let ptrs = [wide_path.as_ptr()];
            let reg_res = unsafe {
                (api.register)(
                    session,
                    1,
                    ptrs.as_ptr(),
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                )
            };

            let mut holders = Vec::new();
            if reg_res == 0 {
                let mut needed: u32 = 0;
                let mut count: u32 = 0;
                let mut reason: u32 = 0;
                let first = unsafe {
                    (api.get_list)(
                        session,
                        &mut needed,
                        &mut count,
                        std::ptr::null_mut(),
                        &mut reason,
                    )
                };
                // ERROR_MORE_DATA == 234
                if (first == 234 || first == 0) && needed > 0 {
                    let mut buf: Vec<RmProcessInfo> =
                        vec![unsafe { std::mem::zeroed() }; needed as usize];
                    count = needed;
                    let second = unsafe {
                        (api.get_list)(
                            session,
                            &mut needed,
                            &mut count,
                            buf.as_mut_ptr(),
                            &mut reason,
                        )
                    };
                    if second == 0 {
                        let my_pid = std::process::id() as i32;
                        for info in buf.into_iter().take(count as usize) {
                            let pid = info.process.dw_process_id as i32;
                            if pid <= 0 || pid == my_pid {
                                continue;
                            }
                            // 仅纳入当前确实存活的进程，同时读取可执行路径与启动时间指纹（防 PID 复用误认）
                            let Some((identity, executable_path, start_time)) =
                                super::process_details(pid)
                            else {
                                continue;
                            };
                            let len = info
                                .str_app_name
                                .iter()
                                .position(|c| *c == 0)
                                .unwrap_or(info.str_app_name.len());
                            let app_name = String::from_utf16_lossy(&info.str_app_name[..len]);
                            let proc_name = super::parent_and_name(pid)
                                .map(|(_, n)| n)
                                .unwrap_or_else(|| app_name.to_ascii_lowercase());
                            let exe_lower = executable_path
                                .as_deref()
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            let is_codex = proc_name.contains("codex")
                                || app_name.to_ascii_lowercase().contains("codex")
                                || exe_lower.contains("codex");
                            holders.push(super::WriterLockHolder {
                                pid,
                                process_name: if proc_name.is_empty() {
                                    app_name
                                } else {
                                    proc_name
                                },
                                executable_path,
                                start_time,
                                identity,
                                is_codex_process: is_codex,
                            });
                        }
                    }
                }
            }

            unsafe {
                (api.end)(session);
            }
            holders
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn process_identity(_pid: i32) -> Option<String> {
        None
    }
    pub fn process_details(_pid: i32) -> Option<(Option<String>, Option<String>, Option<String>)> {
        None
    }
    pub fn list_processes() -> Vec<(i32, i32, String)> {
        Vec::new()
    }
    pub fn parent_and_name(_pid: i32) -> Option<(i32, String)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_command_detection_works() {
        assert!(is_ssh_command_text("ssh root@10.0.0.1 'python train.py'"));
        assert!(is_ssh_command_text(
            "C:\\Windows\\System32\\OpenSSH\\ssh.exe -p 2222 user@host"
        ));
        assert!(is_ssh_command_text("rsync -avz ./data host:/mnt/data"));
        assert!(is_ssh_command_text("scp model.pt server:/tmp/"));
        assert!(!is_ssh_command_text("cargo test --workspace"));
        assert!(!is_ssh_command_text("echo hello"));
    }

    #[test]
    fn powercfg_parser_handles_en_and_zh() {
        let zh_denied = "此命令需要管理员权限，并且必须从提升的命令提示符中执行。";
        let r = parse_powercfg_requests(zh_denied, "", false);
        assert!(!r.health.is_available());

        let ok_sample = "\
DISPLAY:
None.

SYSTEM:
[PROCESS] \\Device\\HarddiskVolume3\\AgentAwake\\agent-awake-app.exe
Agent Awake: Codex running

AWAYMODE:
None.
";
        let r2 = parse_powercfg_requests(ok_sample, "", true);
        assert!(r2.health.is_available());
        assert_eq!(r2.system_owners.len(), 1);
        assert!(r2.display_owners.is_empty());
    }

    #[test]
    fn ignored_network_apps_classified() {
        assert!(is_ignored_background_network_app("v2rayN.exe"));
        assert!(is_ignored_background_network_app("sing-box.exe"));
        assert!(is_ignored_background_network_app("tailscaled.exe"));
        assert!(is_ignored_background_network_app("language_server.exe"));
        assert!(!is_ignored_background_network_app("codex.exe"));
    }
}
