//! Windows 进程指纹（防 PID 复用）、进程树查询、SSH 远程命令识别、只读 winsqlite3 桥接与 powercfg 诊断。
//! 部分进程检查复用自 Barista (`rust/barista/src/system.rs`, Copyright (c) 2026 Connor Bescos, MIT License)，
//! `powercfg /requests` 解析参考自 Agent Power Guard (`src/probes.rs`, Copyright (c) 2026 Agent Power Guard, MIT License)。

use crate::signal::ProbeHealth;
use std::collections::HashSet;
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
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32);
            if handle.is_null() {
                return None;
            }
            let mut code = 0u32;
            let running = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
            let zero = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
            let timed =
                GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0;
            CloseHandle(handle);
            (running && timed).then(|| {
                format!(
                    "{}",
                    (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)
                )
            })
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
}

#[cfg(not(windows))]
mod imp {
    pub fn process_identity(_pid: i32) -> Option<String> {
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
