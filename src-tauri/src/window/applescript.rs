use std::process::Command;

/// 截止前启动并回收子进程；超时先终止，不能留下继续发键的进程。
pub(crate) fn command_with_deadline(
    cmd: &mut Command,
    deadline: std::time::Instant,
) -> Result<std::process::Output, String> {
    use wait_timeout::ChildExt;
    let remaining = deadline
        .checked_duration_since(std::time::Instant::now())
        .ok_or_else(|| "INJECT_DEADLINE_EXPIRED".to_string())?;
    if remaining.is_zero() {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    match child.wait_timeout(remaining) {
        Ok(Some(_)) => child.wait_with_output().map_err(|e| e.to_string()),
        result => {
            let _ = child.kill();
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Err(match result {
                Ok(None) => "INJECT_DEADLINE_EXPIRED".into(),
                Err(e) => e.to_string(),
                Ok(Some(_)) => unreachable!(),
            })
        }
    }
}

pub(crate) fn execute_applescript_with_deadline(
    script: &str,
    deadline: std::time::Instant,
) -> Result<(), String> {
    let mut command = Command::new("osascript");
    command.args(["-e", script]);
    let output = command_with_deadline(&mut command, deadline)?;
    if !output.status.success() {
        return Err(format!(
            "AppleScript error: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    if String::from_utf8_lossy(&output.stdout).trim() == "not found" {
        return Err("Tab not found".into());
    }
    Ok(())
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
        if stdout == "not found" {
            Err("Tab not found".to_string())
        } else {
            Ok(())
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
}
