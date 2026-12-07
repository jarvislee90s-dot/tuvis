use std::process::Command;

/// 截止前启动并回收子进程；超时先终止，不能留下继续发键的进程。
///
/// **B4 终审：不得先 wait 再排空管道**。旧实现 `wait_timeout` 等子进程退出后才
/// `wait_with_output` 读 stdout/stderr——子进程输出超过管道缓冲区（约 64KB）时会
/// 阻塞在 write 上永不退出，调用方只能超时 kill 并误报 DEADLINE。本实现复用
/// [`crate::inject::macos_console::run_status_until`] 的非阻塞读循环：边读边等、
/// 有界输出/有界回收，满管道不会再被当成「超时」。
pub(crate) fn command_with_deadline(
    cmd: &mut Command,
    deadline: std::time::Instant,
) -> Result<crate::inject::macos_console::CommandStatus, String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    crate::inject::macos_console::run_status_until(&program, &args, deadline).map_err(|error| {
        // 统一成注入链既有错误词：engine 的 deadline 分支按它识别预算耗尽。
        if error.contains("COMMAND_TIMEOUT") || error.contains("COMMAND_DEADLINE_EXPIRED") {
            "INJECT_DEADLINE_EXPIRED".to_string()
        } else {
            error
        }
    })
}

pub(crate) fn execute_key_applescript_with_deadline(
    script: &str,
    deadline: std::time::Instant,
) -> Result<(), String> {
    let args = vec!["-e".to_string(), script.to_string()];
    let output = crate::inject::macos_console::run_status_until("osascript", &args, deadline)
        .map_err(|error| {
            if [
                "COMMAND_DEADLINE_EXPIRED",
                "COMMAND_CONCURRENCY_LIMIT",
                "COMMAND_SPAWN_FAIL",
            ]
            .iter()
            .any(|code| error.starts_with(code))
            {
                format!("INJECT_SEND_NOT_STARTED: 按键进程未启动，本次未发送：{error}")
            } else {
                format!("INJECT_FOCUS_DRIFT_UNCERTAIN: 按键可能已送达，请先核对终端：{error}")
            }
        })?;
    if !output.success {
        return Err(format!(
            "INJECT_FOCUS_DRIFT_UNCERTAIN: 按键可能已送达，请先核对终端：{}",
            output.stderr
        ));
    }
    parse_key_result(output.stdout.trim())
}

fn parse_key_result(result: &str) -> Result<(), String> {
    match result {
        "found" => Ok(()),
        "not found" => Err("Tab not found".into()),
        "focus mismatch" => {
            Err("INJECT_FOCUS_UNVERIFIED: 无法确认目标终端焦点，本次按键未发送".into())
        }
        "focus drift" => Err("INJECT_FOCUS_DRIFT_UNCERTAIN: 按键可能已送达，请先核对终端".into()),
        _ => Err("INJECT_FOCUS_DRIFT_UNCERTAIN: 按键结果不明，请先核对终端".into()),
    }
}

pub(crate) fn execute_key_applescript(script: &str) -> Result<(), String> {
    execute_key_applescript_with_deadline(
        script,
        std::time::Instant::now() + std::time::Duration::from_secs(30),
    )
}

/// 执行 AppleScript，成功返回 Ok
pub(crate) fn execute_applescript(script: &str) -> Result<(), String> {
    let output = Command::new("osascript")
        .arg("-e")
        .arg(script)
        .output()
        .map_err(|e| format!("Failed to execute AppleScript: {}", e))?;

    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        match stdout.as_str() {
            "not found" => Err("Tab not found".to_string()),
            "focus mismatch" => Err("INJECT_FOCUS_UNVERIFIED".to_string()),
            _ => Ok(()),
        }
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("AppleScript error: {}", stderr))
    }
}

#[cfg(test)]
mod deadline_tests {
    use std::time::{Duration, Instant};
    #[test]
    fn timed_out_process_cannot_write_later() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("late");
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 0.2; touch \"$1\"", "sh"]).arg(&file);
        assert!(
            super::command_with_deadline(&mut cmd, Instant::now() + Duration::from_millis(20))
                .is_err()
        );
        std::thread::sleep(Duration::from_millis(300));
        assert!(!file.exists());
    }

    #[test]
    fn expired_deadline_never_starts_process() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("started");
        let mut cmd = std::process::Command::new("touch");
        cmd.arg(&file);
        let result =
            super::command_with_deadline(&mut cmd, Instant::now() - Duration::from_millis(1));
        assert!(result.is_err());
        assert!(!file.exists());
    }

    /// 大输出（超过管道缓冲区）不得被误报成 DEADLINE：子进程持续输出 256KB
    /// 以内并正常退出，命令必须在预算内成功返回完整输出。
    #[test]
    fn large_output_is_drained_instead_of_deadline() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "yes x | head -c 200000; exit 0"]);
        let output =
            super::command_with_deadline(&mut cmd, Instant::now() + Duration::from_secs(2))
                .expect("满管道不得误报超时");
        assert!(output.success);
        assert_eq!(output.stdout.len(), 200000);
    }
}
