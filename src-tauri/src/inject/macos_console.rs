//! macOS 只读屏读底座（批次 B3，spec §2.3 B3.1）：按会话 `pid → tty → 宿主`
//! 精确分发到 tmux / iTerm2 / Terminal.app，读回终端当前屏的逐行文本。
//!
//! # 为什么不用 AXUIElement 全局无障碍抓取
//!
//! 无障碍树是「窗口级」视角：同一窗口里多标签页、多个 pane 的文本无法与目标会话
//! 精确对位，且权限面更大（需要辅助功能授权，误读非目标窗口的风险不可消除）。
//! 本模块只认两条事实：进程的 tty（`ps -o tty=`）与宿主的 tty 映射
//! （tmux pane_tty / iTerm2 session tty / Terminal tab tty），全路径**相等**匹配
//! ——权限边界明确、延迟可控（① 设计实测 80–100 ms），绝不误读非目标窗口。
//!
//! # 严格降级红线（spec §2.3 B3.1）
//!
//! `None` 是唯一失败形态：无 Automation 权限、tty 无法映射、进程已退出、
//! AppleScript / tmux 非零退出、输出为空、子进程超时——一律 `None`，由上层走
//! 既有 `Unavailable` 降级。**绝不允许**把屏读失败伪装成「无滞留」「Default
//! 档」或「已切档」：本模块不返回任何默认值，空输出也按失败处理。
//!
//! # 有界时延
//!
//! 所有外部子进程（`osascript` / `tmux`）走 [`SystemRunner`]：spawn 后轮询
//! `try_wait`，硬超时 [`COMMAND_TIMEOUT`]（600 ms），超时 `kill()` + `wait()`
//! 回收（不留僵尸进程，也不阻塞调用线程超过预算）。stdout/stderr 由独立线程
//! 持续排空，避免大输出（Terminal.app `contents` 可含历史屏）把管道写满导致
//! 子进程假死、再被误判超时。
//!
//! # 宿主分发顺序
//!
//! 1. **tmux**：`tmux list-panes -a -F "#{pane_id} #{pane_tty}"` 按 pane_tty
//!    全路径相等命中 → `tmux capture-pane -p -t <pane_id>`。命中即终结：
//!    此时 tty 属于 pane，读宿主终端窗口只会读到 tmux 客户端 UI，语义不同。
//! 2. **iTerm2**：AppleScript 遍历 window/tab/session，`tty of s` 全路径相等
//!    后 `contents of s`。
//! 3. **Terminal.app**：AppleScript 遍历 window/tab，`tty of t` 全路径相等后
//!    `contents of t`。
//!
//! AppleScript 通道的应用级错误视为通道级失败（权限/超时 → 整体 `None`，不再
//! 换通道重试——拒绝服务时第二个通道同样不可信，且测试钉死了「一次失败零重试」）；
//! 脚本内「应用未运行 / 无该 tty」以 `Ok("not found")` 表达，属于「未命中」，
//! 继续尝试下一通道。

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 单个外部命令的硬超时（spec §2.3 B3.1 有界等待）。超时即 kill + wait。
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_millis(600);

/// 轮询子进程退出的步长（5 ms：600 ms 预算内 120 次检查，足够灵敏且不空转）。
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// 屏读宿主的精确分发结果（B3.1）。tmux 由 pane 清单直接解析；iTerm2 /
/// Terminal.app 变体携带已归一的 `/dev/` 全路径 tty。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MacTerminalHost {
    Tmux { pane_id: String },
    ITerm2 { tty: String },
    TerminalApp { tty: String },
}

/// 可注入的命令执行器（单测用 FakeRunner 隔离真实 `osascript` / `tmux`；
/// 生产用 [`SystemRunner`]）。`Err` 表示通道级失败（spawn 失败 / 非零退出 /
/// 超时 / 无效 UTF-8），调用方必须**停止**本次屏读并返回 `None`，不得换通道
/// 重试（红线：权限被拒时换通道重读同样不可信，且会放大时延）。
pub(crate) trait CommandRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String>;
}

/// 生产执行器：spawn + 轮询 + 硬超时 + 双线程排空管道。
pub(crate) struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("COMMAND_SPAWN_FAIL: {program}: {e}"))?;

        // 先起排空线程再轮询：子进程输出超过管道缓冲时不会阻塞退出。
        let stdout_reader = child.stdout.take().map(spawn_reader);
        let stderr_reader = child.stderr.take().map(spawn_reader);

        let deadline = Instant::now() + COMMAND_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        // 超时：kill 发 SIGKILL，wait 回收（避免僵尸）。排空线程
                        // 随管道 EOF 自行结束，不 join——保证调用线程不超预算。
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(format!(
                            "COMMAND_TIMEOUT: {program} 超过 {}ms",
                            COMMAND_TIMEOUT.as_millis()
                        ));
                    }
                    std::thread::sleep(POLL_INTERVAL);
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("COMMAND_WAIT_FAIL: {program}: {e}"));
                }
            }
        };

        let stdout = stdout_reader
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr = stderr_reader
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        if !status.success() {
            return Err(format!(
                "COMMAND_NONZERO: {program}: {}",
                String::from_utf8_lossy(&stderr).trim()
            ));
        }
        String::from_utf8(stdout).map_err(|e| format!("COMMAND_INVALID_UTF8: {program}: {e}"))
    }
}

fn spawn_reader(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    })
}

/// 按传入的 tmux pane 清单（每行 `pane_id pane_tty`）解析宿主。
/// **全路径相等**匹配（杜绝 `ttys003` 撞 `ttys0030` 的前缀撞号）；无命中返回
/// `None`，由上层继续 AppleScript 通道（tty 可能属于 iTerm2 / Terminal.app）。
/// 入参 tty 须已归一为 `/dev/` 全路径（本函数不做归一，匹配口径单点）。
pub(crate) fn resolve_host_with_tmux_panes(
    tty: &str,
    tmux_panes: &[String],
) -> Option<MacTerminalHost> {
    for line in tmux_panes {
        let mut parts = line.split_whitespace();
        if let (Some(pane_id), Some(pane_tty)) = (parts.next(), parts.next()) {
            if pane_tty == tty {
                return Some(MacTerminalHost::Tmux {
                    pane_id: pane_id.to_string(),
                });
            }
        }
    }
    None
}

/// 宿主读取结果的三态：成功 / 未命中（继续下一通道）/ 通道级失败（立即整体
/// `None`，不重试）。
enum HostRead {
    Lines(Vec<String>),
    Miss,
    Fatal,
}

/// 屏读核心（可注入执行器）：校验 tty → tmux 命中即 capture-pane → 否则
/// iTerm2 → Terminal.app AppleScript。任一通道失败（`Err`）立即返回 `None`；
/// 通道未命中（空输出 / `not found`）继续下一个。
pub(crate) fn read_screen_with_runner(
    runner: &dyn CommandRunner,
    tty: &str,
    tmux_panes: &[String],
) -> Option<Vec<String>> {
    // 空 / "??" / 非 /dev/ 全路径：无效 tty，直接 None，绝不启动子进程。
    let tty = tty.trim();
    if tty.is_empty() || tty == "??" || !tty.starts_with("/dev/") {
        return None;
    }

    if let Some(host) = resolve_host_with_tmux_panes(tty, tmux_panes) {
        // tmux 命中即终结：tty 属于 pane，读宿主终端窗口会读到 tmux 客户端 UI。
        return match read_host_with_runner(runner, &host) {
            HostRead::Lines(lines) => Some(lines),
            HostRead::Miss | HostRead::Fatal => None,
        };
    }

    for host in [
        MacTerminalHost::ITerm2 {
            tty: tty.to_string(),
        },
        MacTerminalHost::TerminalApp {
            tty: tty.to_string(),
        },
    ] {
        match read_host_with_runner(runner, &host) {
            HostRead::Lines(lines) => return Some(lines),
            HostRead::Miss => continue,
            HostRead::Fatal => return None,
        }
    }
    None
}

/// 单宿主读取：构造命令 → 经 runner 执行 → 输出归一。
fn read_host_with_runner(runner: &dyn CommandRunner, host: &MacTerminalHost) -> HostRead {
    let (program, args): (&str, Vec<String>) = match host {
        MacTerminalHost::Tmux { pane_id } => (
            "tmux",
            ["capture-pane", "-p", "-t", pane_id]
                .into_iter()
                .map(str::to_string)
                .collect(),
        ),
        MacTerminalHost::ITerm2 { tty } => (
            "osascript",
            vec!["-e".to_string(), iterm_screen_script(tty)],
        ),
        MacTerminalHost::TerminalApp { tty } => (
            "osascript",
            vec!["-e".to_string(), terminal_screen_script(tty)],
        ),
    };
    match runner.run(program, &args) {
        Ok(stdout) => match parse_screen_output(&stdout) {
            Some(lines) => HostRead::Lines(lines),
            None => HostRead::Miss,
        },
        Err(e) => {
            log::debug!("macOS 屏读通道失败（{program}）：{e}");
            HostRead::Fatal
        }
    }
}

/// 输出归一：`not found` / 全空白 = 未命中；否则逐行 `trim_end`，去掉尾部
/// 空行（`contents` / `capture-pane` 常带结尾换行）。中间空行保留（屏面结构
/// 是解析判据的一部分，不得压缩）。
fn parse_screen_output(stdout: &str) -> Option<Vec<String>> {
    if stdout.trim().is_empty() || stdout.trim() == "not found" {
        return None;
    }
    let mut lines: Vec<String> = stdout.lines().map(|l| l.trim_end().to_string()).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines)
    }
}

/// iTerm2 读取脚本：进程不在场 → `not found`（不拉起未启动的终端 App）；
/// 按 session 的 tty 全路径相等匹配后 `contents of s` 读文本。
fn iterm_screen_script(tty: &str) -> String {
    format!(
        r#"tell application "System Events"
    if not (exists process "iTerm2") then
        return "not found"
    end if
end tell
tell application "iTerm2"
    repeat with w in windows
        repeat with t in tabs of w
            repeat with s in sessions of t
                if tty of s is "{tty}" then
                    return contents of s
                end if
            end repeat
        end repeat
    end repeat
end tell
return "not found""#,
        tty = crate::inject::engine::applescript_escape(tty)
    )
}

/// Terminal.app 读取脚本：进程不在场 → `not found`；按 tab 的 tty 全路径
/// 相等匹配后 `contents of t` 读文本。`try` 包裹 tty 读取（个别 tab 在关闭
/// 竞态中取 tty 会抛错，单 tab 异常不得中断整轮遍历）。
fn terminal_screen_script(tty: &str) -> String {
    format!(
        r#"tell application "System Events"
    if not (exists process "Terminal") then
        return "not found"
    end if
end tell
tell application "Terminal"
    repeat with w in windows
        repeat with t in tabs of w
            try
                if tty of t is "{tty}" then
                    return contents of t
                end if
            end try
        end repeat
    end repeat
end tell
return "not found""#,
        tty = crate::inject::engine::applescript_escape(tty)
    )
}

/// 生产入口：`pid → tty → 宿主` 屏读（B3.1）。进程退出 / 无 tty / 无权限 /
/// 超时一律 `None`（调用方走 `Unavailable` 降级）。
pub(crate) fn read_screen_lines_for_pid(pid: u32) -> Option<Vec<String>> {
    let tty = crate::window::get_tty_for_pid(pid).ok()?;
    let tty = crate::window::normalize_dev_tty(&tty);
    let runner = SystemRunner;
    // tmux 未安装 / 未运行 / 清单纯文本错误 → 空清单（非致命：继续 AppleScript）。
    let tmux_panes = runner
        .run(
            "tmux",
            &[
                "list-panes".to_string(),
                "-a".to_string(),
                "-F".to_string(),
                "#{pane_id} #{pane_tty}".to_string(),
            ],
        )
        .map(|out| out.lines().map(str::to_string).collect::<Vec<String>>())
        .unwrap_or_default();
    read_screen_with_runner(&runner, &tty, &tmux_panes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    struct FakeRunner {
        results: RefCell<Vec<Result<String, String>>>,
        calls: RefCell<Vec<(String, Vec<String>)>>,
        panic_on_call: bool,
    }

    impl FakeRunner {
        fn new(results: Vec<Result<String, String>>) -> Self {
            Self {
                results: RefCell::new(results.into_iter().rev().collect()),
                calls: RefCell::new(Vec::new()),
                panic_on_call: false,
            }
        }

        fn err(message: &str) -> Self {
            Self::new(vec![Err(message.into())])
        }

        fn timeout() -> Self {
            Self::err("timeout")
        }

        fn panic_if_called() -> Self {
            Self {
                panic_on_call: true,
                ..Self::new(vec![])
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
            assert!(!self.panic_on_call, "invalid tty spawned a command");
            self.calls
                .borrow_mut()
                .push((program.into(), args.to_vec()));
            self.results
                .borrow_mut()
                .pop()
                .expect("unexpected extra command")
        }
    }

    #[test]
    fn dispatch_prefers_tmux_pane_then_iterm_then_terminal_app() {
        assert_eq!(
            resolve_host_with_tmux_panes("/dev/ttys003", &["%12 /dev/ttys003".into()]),
            Some(MacTerminalHost::Tmux {
                pane_id: "%12".into()
            })
        );
        assert_eq!(resolve_host_with_tmux_panes("/dev/ttys003", &[]), None);
    }

    #[test]
    fn tmux_pane_matching_requires_the_full_tty_path() {
        let panes = vec!["%1 /dev/ttys0030".into(), "%2 /dev/ttys003".into()];
        assert_eq!(
            resolve_host_with_tmux_panes("/dev/ttys003", &panes),
            Some(MacTerminalHost::Tmux {
                pane_id: "%2".into()
            })
        );
        assert_eq!(resolve_host_with_tmux_panes("/dev/ttys03", &panes), None);
    }

    #[test]
    fn permission_denied_or_timeout_strictly_returns_none() {
        let runner = FakeRunner::err("Not authorized to send Apple events to Terminal.");
        assert_eq!(read_screen_with_runner(&runner, "/dev/ttys003", &[]), None);
        let timed_out = FakeRunner::timeout();
        assert_eq!(
            read_screen_with_runner(&timed_out, "/dev/ttys003", &[]),
            None
        );
    }

    #[test]
    fn invalid_or_missing_tty_returns_none_without_spawning() {
        let runner = FakeRunner::panic_if_called();
        assert_eq!(read_screen_with_runner(&runner, "??", &[]), None);
        assert_eq!(read_screen_with_runner(&runner, "", &[]), None);
    }

    #[test]
    fn timeout_is_not_retried_and_returns_promptly() {
        let runner = FakeRunner::timeout();
        let start = Instant::now();
        assert_eq!(read_screen_with_runner(&runner, "/dev/ttys003", &[]), None);
        assert_eq!(runner.calls.borrow().len(), 1);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn applescript_hosts_match_the_requested_tty() {
        let runner = FakeRunner::new(vec![Ok(String::new()), Ok("screen line".into())]);
        assert_eq!(
            read_screen_with_runner(&runner, "/dev/ttys003", &[]),
            Some(vec!["screen line".into()])
        );
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 2);
        for (program, args) in calls.iter() {
            assert_eq!(program, "osascript");
            let script = args.join(" ");
            assert!(script.contains("ttys003"));
            assert!(script.contains("tty"));
        }
        assert!(calls[0].1.join(" ").contains("iTerm"));
        assert!(calls[1].1.join(" ").contains("Terminal"));
    }

    #[test]
    fn production_entry_has_the_expected_signature() {
        let _: fn(u32) -> Option<Vec<String>> = read_screen_lines_for_pid;
    }

    // ---- 实现侧补充的纯核/执行器测试 ----

    #[test]
    fn tmux_hit_reads_via_capture_pane_and_never_falls_back() {
        let runner = FakeRunner::new(vec![Ok("pane line".into())]);
        assert_eq!(
            read_screen_with_runner(&runner, "/dev/ttys003", &["%7 /dev/ttys003".into()]),
            Some(vec!["pane line".into()])
        );
        let calls = runner.calls.borrow();
        assert_eq!(
            calls[0],
            (
                "tmux".into(),
                vec!["capture-pane".into(), "-p".into(), "-t".into(), "%7".into()]
            )
        );
        assert_eq!(calls.len(), 1);
    }

    #[test]
    fn tmux_capture_failure_is_strictly_none() {
        // tmux 命中时宿主终端窗口只显示 tmux 客户端 UI，不得回退误读。
        let runner = FakeRunner::err("no server running on /tmp/tmux-501/default");
        assert_eq!(
            read_screen_with_runner(&runner, "/dev/ttys003", &["%7 /dev/ttys003".into()]),
            None
        );
        assert_eq!(runner.calls.borrow().len(), 1);
    }

    #[test]
    fn all_channels_miss_is_none() {
        let runner = FakeRunner::new(vec![Ok("not found".into()), Ok("\n\n".into())]);
        assert_eq!(read_screen_with_runner(&runner, "/dev/ttys003", &[]), None);
        assert_eq!(runner.calls.borrow().len(), 2);
    }

    #[test]
    fn screen_output_parsing_trims_trailing_blank_lines_and_keeps_holes() {
        assert_eq!(
            parse_screen_output("line1\n\nline3\n\n"),
            Some(vec!["line1".into(), "".into(), "line3".into()])
        );
        assert_eq!(parse_screen_output("   \n\t\n"), None);
        assert_eq!(parse_screen_output("not found"), None);
        assert_eq!(parse_screen_output("  not found\n"), None);
    }

    #[test]
    fn applescript_scripts_escape_quotes_in_tty() {
        let tty = "/dev/ttys003\"x";
        let script = iterm_screen_script(tty);
        assert!(script.contains(r#"/dev/ttys003\"x"#));
        let script = terminal_screen_script(tty);
        assert!(script.contains(r#"/dev/ttys003\"x"#));
    }

    #[test]
    fn system_runner_reports_spawn_failure() {
        let err = SystemRunner
            .run("tuvis-definitely-not-a-command", &[])
            .unwrap_err();
        assert!(err.contains("COMMAND_SPAWN_FAIL"), "{err}");
    }

    #[test]
    fn system_runner_times_out_and_reaps_child() {
        // 真实子进程：600 ms 硬超时 kill + wait，调用线程不超预算。
        let start = Instant::now();
        let err = SystemRunner.run("sleep", &["5".to_string()]).unwrap_err();
        assert!(err.contains("COMMAND_TIMEOUT"), "{err}");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "超时返回耗时 {:?}，超过预算",
            start.elapsed()
        );
    }

    #[test]
    fn system_runner_returns_stdout_on_success_and_rejects_invalid_utf8() {
        assert_eq!(
            SystemRunner
                .run("sh", &["-c".to_string(), "printf hello".to_string()])
                .unwrap(),
            "hello"
        );
        // 0xFF 单字节：非法 UTF-8 必须整体报错，不做 lossy 解码。
        let err = SystemRunner
            .run("sh", &["-c".to_string(), "printf '\\377'".to_string()])
            .unwrap_err();
        assert!(err.contains("COMMAND_INVALID_UTF8"), "{err}");
    }
}
