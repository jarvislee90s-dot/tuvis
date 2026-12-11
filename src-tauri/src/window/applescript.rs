use crate::inject::delivery_facts::WriteDispatchFact;
use std::process::Command;

/// 截止前启动并回收子进程；超时先终止，不能留下继续发键的进程。
///
/// **B4 终审：不得先 wait 再排空管道**。旧实现 `wait_timeout` 等子进程退出后才
/// `wait_with_output` 读 stdout/stderr——子进程输出超过管道缓冲区（约 64KB）时会
/// 阻塞在 write 上永不退出，调用方只能超时 kill 并误报 DEADLINE。本实现复用
/// [`crate::inject::macos_console::run_status_until`] 的非阻塞读循环：边读边等、
/// 有界输出/有界回收，满管道不会再被当成「超时」。
/// 共用进程边界的 **typed 启动事实**：`run_status_until` 的字符串码只在这一处
/// 翻译为事实，调用方（engine tmux 发键）直接消费，不再按错误文案回猜。
/// - `NotStarted`：截止先于 spawn / 并发槽满 / spawn 失败（进程从未启动）；
/// - `UnknownAfterStart`：spawn 后超时/读错/回收失败（可能已执行）；
/// - `Dispatched`：命令正常返回（由调用方再按退出码/输出语义处置）。
fn command_start_fact(error: &str) -> WriteDispatchFact {
    if [
        "COMMAND_DEADLINE_EXPIRED",
        "COMMAND_CONCURRENCY_LIMIT",
        "COMMAND_SPAWN_FAIL",
    ]
    .iter()
    .any(|code| error.starts_with(code))
    {
        WriteDispatchFact::NotStarted
    } else {
        WriteDispatchFact::UnknownAfterStart
    }
}

/// `command_with_deadline` 的结构化结果（旧字符串 API 保留为薄包装）。
pub(crate) struct CommandWithDeadlineRun {
    pub result: Result<crate::inject::macos_console::CommandStatus, String>,
    pub fact: WriteDispatchFact,
}

pub(crate) fn command_with_deadline_observed(
    cmd: &mut Command,
    deadline: std::time::Instant,
    on_started: &mut dyn FnMut(),
) -> CommandWithDeadlineRun {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    match crate::inject::macos_console::run_status_until_started(
        &program, &args, deadline, on_started,
    ) {
        Ok(output) => CommandWithDeadlineRun {
            result: Ok(output),
            fact: WriteDispatchFact::Dispatched,
        },
        Err(error) => {
            let fact = command_start_fact(&error);
            CommandWithDeadlineRun {
                result: Err(error),
                fact,
            }
        }
    }
}

pub(crate) fn command_with_deadline(
    cmd: &mut Command,
    deadline: std::time::Instant,
) -> Result<crate::inject::macos_console::CommandStatus, String> {
    let run = command_with_deadline_observed(cmd, deadline, &mut || {});
    run.result.map_err(|error| {
        // 旧字符串口径（兼容非发键调用方）：仅截止先于 spawn 包一层未发送说明；
        // 发键路径改用 observed 结构化事实，不走此文案。
        if run.fact == WriteDispatchFact::NotStarted
            && error.starts_with("COMMAND_DEADLINE_EXPIRED")
        {
            format!("INJECT_SEND_NOT_STARTED: 本次按键未发送：{error}")
        } else {
            error
        }
    })
}

/// 按键脚本执行的**结构化结果**：错误文案之外，携带底层显式证据得出的投递事实。
///
/// 这是「脚本 stdout/stderr → 投递事实」的**唯一适配点**；调用方（engine）不得再
/// 按错误文本二次推断事实。
pub(crate) struct KeyScriptRun {
    pub result: Result<(), String>,
    pub fact: WriteDispatchFact,
    /// 聚焦脚本（或 final 守卫）明确拒绝时的细分；其余情况为 None。
    pub focus_denial: Option<crate::inject::delivery_facts::FocusDenial>,
}

pub(crate) fn execute_key_applescript_with_deadline(
    script: &str,
    deadline: std::time::Instant,
) -> Result<(), String> {
    execute_key_applescript_with_deadline_observed(script, deadline).result
}

/// 带结构化投递事实的按键脚本执行（旧 [`execute_key_applescript_with_deadline`]
/// 保留为薄包装，调用方 API 不变）。
///
/// 事实口径：
/// - 进程未启动（截止先于 spawn / 并发槽满 / spawn 失败）→ `NotStarted`；
/// - spawn 后超时/读错/输出不明 → `UnknownAfterStart`；
/// - 非零退出：仅单行 `偏移:偏移: syntax error … (-2741)` 编译拒绝 → `NotStarted`，
///   其余（运行期错误、嵌套 -2741）→ `UnknownAfterStart`；
/// - 正常输出：`found` 或写后 `focus drift` → `Dispatched`（已执行写语句）；
///   `focus mismatch` / `not found` → `NotStarted`（守卫写前拒绝）；
///   未知输出 → `UnknownAfterStart`。
///
/// **注意**：本函数不区分「聚焦就绪脚本（不含键）」与「final 发键脚本」——就绪
/// 脚本即便输出 `found` 也不代表已写。调用方（engine）对就绪段失败一律按
/// `NotStarted` 处理；本函数的结构化事实只用于 final 发键脚本。
pub(crate) fn execute_key_applescript_with_deadline_observed(
    script: &str,
    deadline: std::time::Instant,
) -> KeyScriptRun {
    execute_key_applescript_with_deadline_observed_started(script, deadline, &mut || {})
}

/// 同 [`execute_key_applescript_with_deadline_observed`]，另在 osascript 子进程
/// **真实 spawn 成功点**回调 `on_started`（仅 final 发键脚本使用：当次运行中
/// 阶段诊断；就绪脚本走无回调入口，不冒充 final 已启动）。
pub(crate) fn execute_key_applescript_with_deadline_observed_started(
    script: &str,
    deadline: std::time::Instant,
    on_started: &mut dyn FnMut(),
) -> KeyScriptRun {
    let args = vec!["-e".to_string(), script.to_string()];
    let output = match crate::inject::macos_console::run_status_until_started(
        "osascript",
        &args,
        deadline,
        on_started,
    ) {
        Ok(output) => output,
        Err(error) => {
            let not_started = command_start_fact(&error) == WriteDispatchFact::NotStarted;
            return if not_started {
                KeyScriptRun {
                    result: Err(format!(
                        "INJECT_SEND_NOT_STARTED: 按键进程未启动，本次未发送：{error}"
                    )),
                    fact: WriteDispatchFact::NotStarted,
                    focus_denial: None,
                }
            } else {
                KeyScriptRun {
                    result: Err(format!(
                        "INJECT_FOCUS_DRIFT_UNCERTAIN: 按键可能已送达，请先核对终端：{error}"
                    )),
                    fact: WriteDispatchFact::UnknownAfterStart,
                    focus_denial: None,
                }
            };
        }
    };
    if !output.success {
        // 严格编译判据在适配点内**直接产出事实**（不再由调用方按文案前缀回猜）。
        let (message, fact) = classify_key_script_stderr(&output.stderr);
        return KeyScriptRun {
            result: Err(message),
            fact,
            focus_denial: None,
        };
    }
    match output.stdout.trim() {
        "found" => KeyScriptRun {
            result: Ok(()),
            fact: WriteDispatchFact::Dispatched,
            focus_denial: None,
        },
        "not found" => KeyScriptRun {
            result: Err("Tab not found".into()),
            fact: WriteDispatchFact::NotStarted,
            focus_denial: None,
        },
        "focus mismatch" => KeyScriptRun {
            result: Err("INJECT_FOCUS_UNVERIFIED: 无法确认目标终端焦点，本次按键未发送".into()),
            fact: WriteDispatchFact::NotStarted,
            focus_denial: Some(crate::inject::delivery_facts::FocusDenial::TtyMismatch),
        },
        // readiness 采样末端不可分（双失配/竞态）：单独诊断，不冒充任一侧。
        "focus mismatch ambiguous" => KeyScriptRun {
            result: Err("INJECT_FOCUS_UNVERIFIED: 无法确认目标终端焦点，本次按键未发送".into()),
            fact: WriteDispatchFact::NotStarted,
            focus_denial: Some(crate::inject::delivery_facts::FocusDenial::Ambiguous),
        },
        // 聚焦就绪脚本细分（脚本内无发键语句）：tty 不符 vs 应用不在前台。
        "focus mismatch tty" => KeyScriptRun {
            result: Err("INJECT_FOCUS_UNVERIFIED: 无法确认目标终端焦点，本次按键未发送".into()),
            fact: WriteDispatchFact::NotStarted,
            focus_denial: Some(crate::inject::delivery_facts::FocusDenial::TtyMismatch),
        },
        "focus mismatch app" => KeyScriptRun {
            result: Err("INJECT_FOCUS_UNVERIFIED: 无法确认目标终端焦点，本次按键未发送".into()),
            fact: WriteDispatchFact::NotStarted,
            focus_denial: Some(crate::inject::delivery_facts::FocusDenial::AppNotFrontmost),
        },
        // 写后焦点/目标漂移：写语句已执行，结果须人工核对（不得当零写）。
        "focus drift" => KeyScriptRun {
            result: Err("INJECT_FOCUS_DRIFT_UNCERTAIN: 按键可能已送达，请先核对终端".into()),
            fact: WriteDispatchFact::Dispatched,
            focus_denial: None,
        },
        _ => KeyScriptRun {
            result: Err("INJECT_FOCUS_DRIFT_UNCERTAIN: 按键结果不明，请先核对终端".into()),
            fact: WriteDispatchFact::UnknownAfterStart,
            focus_denial: None,
        },
    }
}

/// 严格编译拒绝判据：单行 `偏移:偏移: syntax error … (-2741)` → 编译器拒收、脚本
/// 未执行（[`WriteDispatchFact::NotStarted`]）；其余运行期错误/超时 →
/// [`WriteDispatchFact::UnknownAfterStart`]。事实与文案在同一适配点产出。
fn classify_key_script_stderr(stderr: &str) -> (String, WriteDispatchFact) {
    // -2741 是 AppleScript 编译器的语法拒绝，不会执行脚本中的任何语句。
    // 运行期错误和超时不享有此保证。
    let diagnostic = stderr.trim();
    let mut fields = diagnostic.splitn(3, ':');
    let is_offset = |field: Option<&str>| {
        field.is_some_and(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
    };
    if !diagnostic.contains('\n')
        && is_offset(fields.next())
        && is_offset(fields.next())
        && fields
            .next()
            .is_some_and(|message| message.trim_start().starts_with("syntax error:"))
        && diagnostic.ends_with("(-2741)")
    {
        return (
            format!("INJECT_SEND_NOT_STARTED: AppleScript 编译失败，本次未发送：{stderr}"),
            WriteDispatchFact::NotStarted,
        );
    }
    (
        format!("INJECT_FOCUS_DRIFT_UNCERTAIN: 按键可能已送达，请先核对终端：{stderr}"),
        WriteDispatchFact::UnknownAfterStart,
    )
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
    fn applescript_compile_rejection_is_definitely_unsent() {
        use crate::inject::delivery_facts::WriteDispatchFact;
        let (message, fact) = super::classify_key_script_stderr(
            "423:427: syntax error: 预期是行的结尾，却找到 text。 (-2741)\n",
        );
        assert!(message.starts_with("INJECT_SEND_NOT_STARTED:"));
        assert_eq!(fact, WriteDispatchFact::NotStarted);
        let (message, fact) =
            super::classify_key_script_stderr("execution error: Apple event timed out. (-1712)\n");
        assert!(message.starts_with("INJECT_FOCUS_DRIFT_UNCERTAIN:"));
        assert_eq!(fact, WriteDispatchFact::UnknownAfterStart);
        let (message, fact) =
            super::classify_key_script_stderr("execution error: tool returned (-2741)");
        assert!(message.starts_with("INJECT_FOCUS_DRIFT_UNCERTAIN:"));
        assert_eq!(fact, WriteDispatchFact::UnknownAfterStart);
        let (message, fact) = super::classify_key_script_stderr(
            "10:15: execution error: nested 423:427: syntax error: tool returned (-2741)",
        );
        assert!(message.starts_with("INJECT_FOCUS_DRIFT_UNCERTAIN:"));
        assert_eq!(fact, WriteDispatchFact::UnknownAfterStart);
    }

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
