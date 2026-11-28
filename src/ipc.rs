//! Windows 本地安全 IPC（Named Pipe，仅允许当前登录用户访问，拒绝远程客户端，零 TCP 端口）。
//! 核心安全模型复用并重构自 Barista (`rust/barista/src/control.rs`, Copyright (c) 2026 Connor Bescos, MIT License)。

use crate::models::{AppError, AppResult, ControlReply, ControlRequest};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const MAX_CONNECTIONS: usize = 32;
pub type Handler = Arc<dyn Fn(ControlRequest) -> ControlReply + Send + Sync>;

/// 当前用户的默认命名管道路径。
pub fn default_pipe_path() -> String {
    if let Some(custom) = std::env::var("AGENT_AWAKE_PIPE")
        .ok()
        .filter(|v| !v.is_empty())
    {
        return custom;
    }
    #[cfg(windows)]
    return format!(
        r"\\.\pipe\com.agentawake-{}",
        win::current_user_sid().unwrap_or_else(|| "user".into())
    );
    #[cfg(not(windows))]
    return "/tmp/agent-awake.sock".to_string();
}

fn read_line_bounded(
    stream: &mut impl Read,
    limit: usize,
    deadline: Duration,
) -> AppResult<Vec<u8>> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    let give_up = Instant::now() + deadline;
    while data.len() <= limit {
        if Instant::now() >= give_up {
            return Err(AppError::msg("IPC 读取超时"));
        }
        let n = match stream.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        if n == 0 {
            return Err(AppError::msg("IPC 连接提前关闭"));
        }
        if let Some(pos) = buf[..n].iter().position(|b| *b == b'\n') {
            data.extend_from_slice(&buf[..pos]);
            if data.len() > limit {
                break;
            }
            return Ok(data);
        }
        data.extend_from_slice(&buf[..n]);
    }
    Err(AppError::msg("IPC 消息超出长度限制"))
}

fn write_line(stream: &mut impl Write, json: &str) -> AppResult<()> {
    let mut payload = json.as_bytes().to_vec();
    payload.push(b'\n');
    stream.write_all(&payload)?;
    stream.flush()?;
    Ok(())
}

#[derive(Clone)]
pub struct ControlClient {
    pub path: String,
}

impl ControlClient {
    pub fn new(path: impl Into<String>) -> Self {
        Self { path: path.into() }
    }

    pub fn send(&self, request: &ControlRequest) -> AppResult<ControlReply> {
        #[cfg(windows)]
        {
            let mut stream = win::connect(&self.path)?;
            let encoded =
                serde_json::to_string(request).map_err(|e| AppError::msg(e.to_string()))?;
            write_line(&mut stream, &encoded)?;
            let raw = read_line_bounded(&mut stream, 524_288, Duration::from_secs(5))?;
            serde_json::from_slice(&raw)
                .map_err(|e| AppError::msg(format!("无法解析守护进程应答: {e}")))
        }
        #[cfg(not(windows))]
        {
            let _ = request;
            Err(AppError::msg("仅支持 Windows 命名管道"))
        }
    }
}

pub struct ControlServer {
    stopped: Arc<AtomicBool>,
    path: String,
}

impl ControlServer {
    pub fn start(path: &str, handler: Handler) -> AppResult<Self> {
        let stopped = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        win::serve(path, handler, stopped.clone())?;
        #[cfg(not(windows))]
        {
            let _ = handler;
            return Err(AppError::msg("仅支持 Windows 命名管道"));
        }
        Ok(Self {
            stopped,
            path: path.to_string(),
        })
    }

    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        #[cfg(windows)]
        {
            let _ = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.path);
        }
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Slot(Arc<AtomicUsize>);
impl Slot {
    fn take(counter: &Arc<AtomicUsize>) -> Option<Slot> {
        let prev = counter.fetch_add(1, Ordering::SeqCst);
        if prev >= MAX_CONNECTIONS {
            counter.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Slot(counter.clone()))
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn respond(stream: &mut (impl Read + Write), handler: &Handler) {
    let reply = match read_line_bounded(stream, 131_072, Duration::from_secs(5)) {
        Ok(data) => match serde_json::from_slice::<ControlRequest>(&data) {
            Ok(req) => handler(req),
            Err(err) => ControlReply::fail(format!("无效 IPC 请求: {err}")),
        },
        Err(err) => ControlReply::fail(format!("读取 IPC 请求失败: {err}")),
    };
    if let Ok(encoded) = serde_json::to_string(&reply) {
        let _ = write_line(stream, &encoded);
    }
}

#[cfg(windows)]
pub mod win {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FlushFileBuffers, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, WaitNamedPipeW, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::System::IO::CancelSynchronousIo;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn token_user() -> Option<Vec<u8>> {
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
            let mut buf = vec![0u8; len as usize];
            let ok = GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr() as *mut c_void,
                len,
                &mut len,
            ) != 0;
            CloseHandle(token);
            ok.then_some(buf)
        }
    }

    fn sid_string(sid: PSID) -> Option<String> {
        unsafe {
            let mut text: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return None;
            }
            let len = (0..).take_while(|i| *text.add(*i) != 0).count();
            let val = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text as *mut c_void);
            Some(val)
        }
    }

    pub fn current_user_sid() -> Option<String> {
        let buf = token_user()?;
        let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        sid_string(user.User.Sid)
    }

    fn check_owner(handle: HANDLE) -> AppResult<()> {
        let buf = token_user().ok_or_else(|| AppError::msg("无法读取当前用户 SID"))?;
        let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        unsafe {
            let mut owner: PSID = std::ptr::null_mut();
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            let status = GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            );
            let same = status == 0 && EqualSid(owner, user.User.Sid) != 0;
            if !sd.is_null() {
                LocalFree(sd);
            }
            if same {
                Ok(())
            } else {
                Err(AppError::msg("命名管道不属于当前用户，拒绝通信"))
            }
        }
    }

    fn is_not_found(err: &std::io::Error) -> bool {
        matches!(
            err.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
        )
    }

    pub fn connect(path: &str) -> AppResult<std::fs::File> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let vanished_grace = Instant::now() + Duration::from_millis(250);
        loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
            {
                Ok(file) => {
                    check_owner(file.as_raw_handle() as HANDLE)?;
                    return Ok(file);
                }
                Err(e)
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                        && Instant::now() < deadline =>
                unsafe {
                    WaitNamedPipeW(wide(path).as_ptr(), 500);
                },
                Err(e) if is_not_found(&e) && Instant::now() < vanished_grace => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(e) if is_not_found(&e) => {
                    return Err(AppError::Unreachable(
                        "Agent Awake 守护进程未运行".to_string(),
                    ));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    struct Security {
        descriptor: PSECURITY_DESCRIPTOR,
    }
    unsafe impl Send for Security {}
    impl Drop for Security {
        fn drop(&mut self) {
            unsafe { LocalFree(self.descriptor) };
        }
    }

    fn security() -> AppResult<Security> {
        let sid = current_user_sid().ok_or_else(|| AppError::msg("无法读取当前用户 SID"))?;
        let sddl = wide(&format!("O:{sid}D:P(A;;GA;;;{sid})"));
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Security { descriptor })
    }

    fn create_instance(name: &[u16], security: &Security, first: bool) -> std::io::Result<HANDLE> {
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security.descriptor,
            bInheritHandle: 0,
        };
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX
                    | if first {
                        FILE_FLAG_FIRST_PIPE_INSTANCE
                    } else {
                        0
                    },
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                65_536,
                65_536,
                0,
                &attrs,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(handle)
        }
    }

    pub fn serve(path: &str, handler: Handler, stopped: Arc<AtomicBool>) -> AppResult<()> {
        let name = wide(path);
        let security = security()?;
        let first = create_instance(&name, &security, true).map_err(|e| {
            if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) || e.raw_os_error() == Some(231)
            {
                AppError::msg("已有另一个 Agent Awake 实例正在运行")
            } else {
                AppError::from(e)
            }
        })?;
        let slots = Arc::new(AtomicUsize::new(0));
        let first_ptr = first as usize;
        std::thread::Builder::new()
            .name("agent-awake-ipc".into())
            .spawn(move || {
                let mut next = Some(first_ptr as HANDLE);
                loop {
                    let handle = match next.take() {
                        Some(h) => h,
                        None => match create_instance(&name, &security, false) {
                            Ok(h) => h,
                            Err(_) => {
                                std::thread::sleep(Duration::from_millis(100));
                                continue;
                            }
                        },
                    };
                    let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) } != 0
                        || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
                    next = create_instance(&name, &security, false).ok();
                    let mut pipe = unsafe { std::fs::File::from_raw_handle(handle as _) };
                    if stopped.load(Ordering::SeqCst) {
                        break;
                    }
                    if !connected {
                        continue;
                    }
                    let Some(slot) = Slot::take(&slots) else {
                        if let Ok(encoded) =
                            serde_json::to_string(&ControlReply::fail("守护进程繁忙"))
                        {
                            let _ = write_line(&mut pipe, &encoded);
                        }
                        continue;
                    };
                    let handler = handler.clone();
                    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
                    let worker = std::thread::spawn(move || {
                        let _slot = slot;
                        respond(&mut pipe, &handler);
                        unsafe { FlushFileBuffers(pipe.as_raw_handle() as HANDLE) };
                        let _ = done_tx.send(());
                    });
                    let worker_handle = worker.as_raw_handle() as usize;
                    std::thread::spawn(move || {
                        if done_rx.recv_timeout(Duration::from_secs(6)).is_err()
                            && !worker.is_finished()
                        {
                            unsafe { CancelSynchronousIo(worker_handle as HANDLE) };
                        }
                        let _ = worker.join();
                    });
                }
            })?;
        Ok(())
    }
}
