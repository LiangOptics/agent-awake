//! Windows Task Scheduler (`WakeToRun`) 定时唤醒任务管理。
//! 所有由本程序创建的计划任务均严格隔离在 `\AgentAwake\` 命名空间下，
//! 卸载或清理时绝不触碰用户自己的任何计划任务。

use crate::models::{AppError, AppResult};
use crate::system;
use chrono::{DateTime, Local};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub const TASK_FOLDER: &str = r"\AgentAwake";

/// Windows 计划任务运行状态诊断快照（只读查询，用于复查日志）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScheduledTaskRunInfo {
    pub last_run_time: Option<String>,
    pub last_task_result: Option<String>,
    pub next_run_time: Option<String>,
}

/// 计划任务调度器抽象（支持注入 FakeScheduler 以进行隔离测试）。
pub trait WakeScheduler: Send + Sync {
    /// 创建一个带 `WakeToRun=true` 的一次性唤醒任务，在 `run_at_epoch` 触发 `cli_exe resume-tick --id <resume_id>`。
    fn schedule_resume_wake(
        &self,
        resume_id: &str,
        run_at_epoch: f64,
        cli_exe: &Path,
    ) -> AppResult<String>;

    /// 删除指定计划任务。
    fn delete_task(&self, task_name: &str) -> AppResult<()>;

    /// 清理 `\AgentAwake\` 命名空间下全部由本程序创建的任务。
    fn delete_all_owned_tasks(&self) -> AppResult<usize>;

    /// 列出 `\AgentAwake\` 命名空间下现存任务名。
    fn list_owned_tasks(&self) -> AppResult<Vec<String>>;

    /// 只读查询指定计划任务的 LastRunTime / LastTaskResult / NextRunTime（用于复查诊断日志）。
    fn query_task_run_info(&self, task_name: &str) -> Option<ScheduledTaskRunInfo> {
        let _ = task_name;
        None
    }
}

/// 真实 Windows Task Scheduler 实现（使用 `schtasks.exe` + UTF-16 XML `WakeToRun`）。
#[derive(Default)]
pub struct WindowsTaskScheduler;

impl WindowsTaskScheduler {
    pub fn task_name_for(resume_id: &str) -> String {
        let safe: String = resume_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(24)
            .collect();
        format!(r"{TASK_FOLDER}\Resume_{safe}")
    }

    /// 生成符合 Windows Task Scheduler 1.2 规范、启用 `<WakeToRun>true</WakeToRun>` 的任务 XML。
    pub fn build_task_xml(resume_id: &str, run_at_epoch: f64, cli_exe: &Path) -> AppResult<String> {
        let dt_utc = DateTime::from_timestamp(run_at_epoch.floor() as i64, 0)
            .ok_or_else(|| AppError::msg("无效的唤醒时间戳"))?;
        let dt_local: DateTime<Local> = dt_utc.with_timezone(&Local);
        let boundary = dt_local.format("%Y-%m-%dT%H:%M:%S").to_string();
        let command = xml_escape(&cli_exe.to_string_lossy());
        let args = xml_escape(&format!("resume-tick --id \"{resume_id}\""));
        let desc = xml_escape(&format!(
            "Agent Awake 自动续跑唤醒任务 (ID: {resume_id})，在额度恢复后唤醒系统并尝试续跑。"
        ));

        Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>{desc}</Description>
    <Author>Agent Awake</Author>
  </RegistrationInfo>
  <Triggers>
    <TimeTrigger>
      <StartBoundary>{boundary}</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>true</WakeToRun>
    <ExecutionTimeLimit>PT10M</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{args}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
        ))
    }
}

impl WakeScheduler for WindowsTaskScheduler {
    fn schedule_resume_wake(
        &self,
        resume_id: &str,
        run_at_epoch: f64,
        cli_exe: &Path,
    ) -> AppResult<String> {
        let task_name = Self::task_name_for(resume_id);
        let xml = Self::build_task_xml(resume_id, run_at_epoch, cli_exe)?;
        // Windows schtasks XML 需要 UTF-16LE + BOM
        let mut utf16_bytes = vec![0xFFu8, 0xFEu8];
        for unit in xml.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let xml_path = std::env::temp_dir().join(format!(
            "agent-awake-task-{}-{}.xml",
            std::process::id(),
            crate::models::new_id()
        ));
        std::fs::write(&xml_path, &utf16_bytes)?;

        let output = system::no_window_command("schtasks")
            .args([
                "/Create",
                "/TN",
                &task_name,
                "/XML",
                &xml_path.to_string_lossy(),
                "/F",
            ])
            .output();
        let _ = std::fs::remove_file(&xml_path);

        let output = output.map_err(|e| AppError::msg(format!("执行 schtasks 失败: {e}")))?;
        if !output.status.success() {
            let err = system::decode_windows_output(&output.stderr);
            let out = system::decode_windows_output(&output.stdout);
            return Err(AppError::msg(format!(
                "创建定时唤醒任务失败: {} {}",
                err.trim(),
                out.trim()
            )));
        }
        Ok(task_name)
    }

    fn delete_task(&self, task_name: &str) -> AppResult<()> {
        if !task_name.starts_with(TASK_FOLDER) {
            return Err(AppError::msg("拒绝删除非 AgentAwake 命名空间的计划任务"));
        }
        let output = system::no_window_command("schtasks")
            .args(["/Delete", "/TN", task_name, "/F"])
            .output()
            .map_err(|e| AppError::msg(format!("执行 schtasks 删除失败: {e}")))?;
        if !output.status.success() {
            let stderr = system::decode_windows_output(&output.stderr);
            // 任务已不存在视为幂等成功
            if !stderr.contains("cannot find") && !stderr.contains("找不到") {
                return Err(AppError::msg(format!(
                    "删除计划任务失败: {}",
                    stderr.trim()
                )));
            }
        }
        Ok(())
    }

    fn list_owned_tasks(&self) -> AppResult<Vec<String>> {
        let output = system::no_window_command("schtasks")
            .args(["/Query", "/TN", &format!(r"{TASK_FOLDER}\"), "/FO", "LIST"])
            .output()
            .map_err(|e| AppError::msg(format!("查询计划任务失败: {e}")))?;
        if !output.status.success() {
            return Ok(Vec::new());
        }
        let text = system::decode_windows_output(&output.stdout);
        let mut names = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed
                .strip_prefix("TaskName:")
                .or_else(|| trimmed.strip_prefix("任务名:"))
            {
                let name = rest.trim();
                if name.starts_with(TASK_FOLDER) && !names.contains(&name.to_string()) {
                    names.push(name.to_string());
                }
            }
        }
        Ok(names)
    }

    fn delete_all_owned_tasks(&self) -> AppResult<usize> {
        let tasks = self.list_owned_tasks()?;
        let mut removed = 0;
        for t in tasks {
            if self.delete_task(&t).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn query_task_run_info(&self, task_name: &str) -> Option<ScheduledTaskRunInfo> {
        if !task_name.starts_with(TASK_FOLDER) {
            return None;
        }
        let output = system::no_window_command("schtasks")
            .args(["/Query", "/TN", task_name, "/FO", "LIST", "/V"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = system::decode_windows_output(&output.stdout);
        Some(parse_schtasks_verbose_info(&text))
    }
}

pub fn parse_schtasks_verbose_info(text: &str) -> ScheduledTaskRunInfo {
    let mut info = ScheduledTaskRunInfo::default();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Last Run Time:")
            .or_else(|| trimmed.strip_prefix("上次运行时间:"))
        {
            info.last_run_time = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed
            .strip_prefix("Last Result:")
            .or_else(|| trimmed.strip_prefix("上次结果:"))
        {
            info.last_task_result = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed
            .strip_prefix("Next Run Time:")
            .or_else(|| trimmed.strip_prefix("下次运行时间:"))
        {
            info.next_run_time = Some(rest.trim().to_string());
        }
    }
    info
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 供测试使用的模拟调度器（不触碰真实 Windows Task Scheduler）。
#[derive(Clone, Default)]
pub struct FakeScheduler {
    pub tasks: Arc<Mutex<Vec<(String, f64)>>>,
    pub fail_schedule: Arc<Mutex<bool>>,
}

impl WakeScheduler for FakeScheduler {
    fn schedule_resume_wake(
        &self,
        resume_id: &str,
        run_at_epoch: f64,
        _cli_exe: &Path,
    ) -> AppResult<String> {
        if *self.fail_schedule.lock().unwrap() {
            return Err(AppError::msg("模拟 WakeToRun 创建失败"));
        }
        let name = WindowsTaskScheduler::task_name_for(resume_id);
        let mut list = self.tasks.lock().unwrap();
        list.retain(|(n, _)| n != &name);
        list.push((name.clone(), run_at_epoch));
        Ok(name)
    }

    fn delete_task(&self, task_name: &str) -> AppResult<()> {
        self.tasks.lock().unwrap().retain(|(n, _)| n != task_name);
        Ok(())
    }

    fn delete_all_owned_tasks(&self) -> AppResult<usize> {
        let mut list = self.tasks.lock().unwrap();
        let n = list.len();
        list.clear();
        Ok(n)
    }

    fn list_owned_tasks(&self) -> AppResult<Vec<String>> {
        Ok(self
            .tasks
            .lock()
            .unwrap()
            .iter()
            .map(|(n, _)| n.clone())
            .collect())
    }

    fn query_task_run_info(&self, task_name: &str) -> Option<ScheduledTaskRunInfo> {
        let list = self.tasks.lock().unwrap();
        list.iter()
            .find(|(n, _)| n == task_name)
            .map(|(_, ts)| ScheduledTaskRunInfo {
                last_run_time: Some("N/A".to_string()),
                last_task_result: Some("0".to_string()),
                next_run_time: Some(crate::models::format_local_time(*ts)),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn builds_valid_wake_to_run_xml() {
        let xml = WindowsTaskScheduler::build_task_xml(
            "abc-123",
            1_800_000_000.0,
            &PathBuf::from(r"C:\Program Files\AgentAwake\agent-awake.exe"),
        )
        .unwrap();
        assert!(xml.contains("<WakeToRun>true</WakeToRun>"));
        assert!(xml.contains("resume-tick --id &quot;abc-123&quot;"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
    }
}
