//! macOS 只读屏读底座（批次 B3，spec §2.3 B3.1）：按会话 `pid → tty → 宿主`
//! 精确分发到 tmux / iTerm2 / Terminal.app，读回终端当前屏的逐行文本。
//!
//! # 为什么不用 AXUIElement 全局无障碍抓取
//!
//! 无障碍树是「窗口级」视角：同一窗口里多标签页、多个 pane 的文本无法与目标会话
//! 精确对位，且权限面更大（需要辅助功能授权，误读非目标窗口的风险不可消除）。
//! 本模块只认两条事实：进程的 tty（`ps -o tty=`）与宿主的 tty 映射
//! （tmux pane_tty / iTerm2 session tty / Terminal tab tty），全路径**相等**匹配
//! ——权限边界明确，绝不误读非目标窗口。
//!
//! # 严格降级红线（spec §2.3 B3.1）
//!
//! `None` 是唯一失败形态：无 Automation 权限、tty 无法映射、进程已退出、
//! AppleScript / tmux 非零退出、输出为空、输出超界、子进程超时、并发超限——
//! 一律 `None`，由上层走既有 `Unavailable` 降级。**绝不允许**把屏读失败伪装成
//! 「无滞留」「Default 档」或「已切档」：本模块不返回任何默认值，空输出也按失败
//! 处理。宿主是否在场由 **Apple Events 之外**的 `pgrep -x` 判定（未运行不向其
//! 发 AppleScript——既不拉起未启动的终端 App，也不额外触发授权弹窗）。
//!
//! # 有界时延与有界资源（进程 + 管道 + 回收共用同一截止时间）
//!
//! 所有外部子进程（`ps` / `pgrep` / `tmux` / `osascript`）走 [`SystemRunner`]：
//!
//! - spawn 后 stdout/stderr 重定向到**每次唯一**的临时文件（不建管道读线程，
//!   不存在「子进程退出后无期限 join 管道」的阻塞面）；
//! - 5 ms 步长轮询 `try_wait`，硬超时 [`COMMAND_TIMEOUT`]（600 ms）；超时立即
//!   `kill()` + `wait()` 回收（不留僵尸），检查并上报 kill/wait 错误，输出整体
//!   丢弃；临时文件由 RAII 守卫在所有路径上删除；
//! - 单命令输出有界读取（[`MAX_COMMAND_OUTPUT_BYTES`] = 256 KiB），超界按通道
//!   失败处理（不截断解析半屏）；
//! - 全局并发上限 [`MAX_CONCURRENT_COMMANDS`]（2）：超限直接 `Err` → 调用方
//!   `None`，屏读不得挤占主线程与系统资源。
//!
//! # 宿主分发顺序
//!
//! 1. **tmux**：`pgrep -x tmux` 在场才列 pane
//!    （`tmux list-panes -a -F "#{pane_id} #{pane_tty}"`）；运行中但清单失败 =
//!    通道失败 → `None`（不得当空清单继续）。按 pane_tty 全路径相等命中 →
//!    `tmux capture-pane -p -t <pane_id>`。命中即终结：此时 tty 属于 pane，
//!    读宿主终端窗口只会读到 tmux 客户端 UI，语义不同。
//! 2. **iTerm2 / Terminal.app**：各自 `pgrep -x` 在场才发 AppleScript；脚本遍历
//!    window/tab/session，`tty of s/t` 全路径相等后 `contents of s/t` 读文本。
//!    iTerm2 未命中（空输出 / `not found`）才尝试 Terminal.app；任一通道
//!    `Err`（权限 / 超时 / 非零 / 超界）→ Fatal → 整体 `None`，不换通道重试。

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// 单个外部命令的硬超时（spec §2.3 B3.1 有界等待）。超时即 kill + wait。
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_millis(600);

/// 单命令 stdout 读取上限（有界输出；超界 = 通道失败，不解析半屏）。
pub(crate) const MAX_COMMAND_OUTPUT_BYTES: u64 = 256 * 1024;

/// 全局并发上限：屏读是诊断/阶段机辅助能力，不得同时铺开挤占资源。
const MAX_CONCURRENT_COMMANDS: usize = 2;

/// 轮询子进程退出的步长（5 ms：600 ms 预算内 120 次检查，足够灵敏且不空转）。
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// 在跑命令数（生产全局共享；测试用 [`ActiveCommand::acquire`] 直接占位验证上限）。
static ACTIVE_COMMANDS: AtomicUsize = AtomicUsize::new(0);
/// 临时输出文件序号（与进程号/纳秒共同保证唯一）。
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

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
/// 超时 / 输出超界 / 并发超限 / 无效 UTF-8），调用方必须**停止**本次屏读并
/// 返回 `None`，不得换通道重试（红线：权限被拒时换通道重读同样不可信，且会
/// 放大时延）。
pub(crate) trait CommandRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String>;
}

/// 并发槽守卫：持有期间占用 1 个全局槽位，Drop 归还（panic 也不泄漏）。
struct ActiveCommand;

impl ActiveCommand {
    fn acquire() -> Result<Self, String> {
        let previous = ACTIVE_COMMANDS.fetch_add(1, Ordering::AcqRel);
        if previous >= MAX_CONCURRENT_COMMANDS {
            ACTIVE_COMMANDS.fetch_sub(1, Ordering::AcqRel);
            return Err(format!(
                "COMMAND_CONCURRENCY_LIMIT: 屏读命令并发超过上限 {MAX_CONCURRENT_COMMANDS}"
            ));
        }
        Ok(Self)
    }
}

impl Drop for ActiveCommand {
    fn drop(&mut self) {
        ACTIVE_COMMANDS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 临时输出文件对（stdout / stderr）：RAII 删除，任何返回路径都不留残片。
struct TempOutputFiles {
    stdout: PathBuf,
    stderr: PathBuf,
}

impl TempOutputFiles {
    fn create(program: &str) -> Result<(Self, File, File), String> {
        let dir = std::env::temp_dir();
        for _ in 0..8 {
            let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let base = format!("tuvis-screen-{}-{nanos}-{seq}", std::process::id());
            let stdout = dir.join(format!("{base}.out"));
            let stderr = dir.join(format!("{base}.err"));
            let Ok(stdout_file) = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&stdout)
            else {
                continue;
            };
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&stderr)
            {
                Ok(stderr_file) => {
                    return Ok((Self { stdout, stderr }, stdout_file, stderr_file));
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&stdout);
                }
            }
        }
        Err(format!(
            "COMMAND_TEMP_FILE_FAIL: {program}: 无法创建临时输出文件"
        ))
    }
}

impl Drop for TempOutputFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.stdout);
        let _ = std::fs::remove_file(&self.stderr);
    }
}

/// 生产执行器：临时文件承接输出 + 轮询 + 硬超时（进程/回收/输出共用截止时间）
/// + 有界读取 + 全局并发上限。
pub(crate) struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
        let _active = ActiveCommand::acquire()?;
        let (files, stdout_file, stderr_file) = TempOutputFiles::create(program)?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .map_err(|e| format!("COMMAND_SPAWN_FAIL: {program}: {e}"))?;

        let deadline = Instant::now() + COMMAND_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        // 超时：SIGKILL + wait 回收；kill/wait 错误不得静默吞掉
                        // （回收失败意味着可能留下活进程/僵尸，必须进入错误文案）。
                        let kill_error = child.kill().err().map(|e| format!("; kill={e}"));
                        let wait_error = child.wait().err().map(|e| format!("; wait={e}"));
                        return Err(format!(
                            "COMMAND_TIMEOUT: {program} 超过 {}ms，输出已丢弃{}{}",
                            COMMAND_TIMEOUT.as_millis(),
                            kill_error.unwrap_or_default(),
                            wait_error.unwrap_or_default()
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

        if !status.success() {
            let stderr = read_bounded(&files.stderr, program).unwrap_or_default();
            return Err(format!(
                "COMMAND_NONZERO: {program}: {}",
                String::from_utf8_lossy(&stderr).trim()
            ));
        }
        let stdout = read_bounded(&files.stdout, program)?;
        String::from_utf8(stdout).map_err(|e| format!("COMMAND_INVALID_UTF8: {program}: {e}"))
    }
}

/// 有界读取：先 `stat` 长度（超界直接失败，不读入内存），再整体读入。
fn read_bounded(path: &Path, program: &str) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(path)
        .map_err(|e| format!("COMMAND_OUTPUT_READ_FAIL: {program}: {e}"))?
        .len();
    if len > MAX_COMMAND_OUTPUT_BYTES {
        return Err(format!(
            "COMMAND_OUTPUT_LIMIT: {program}: {len} 字节超过上限 {MAX_COMMAND_OUTPUT_BYTES}"
        ));
    }
    std::fs::read(path).map_err(|e| format!("COMMAND_OUTPUT_READ_FAIL: {program}: {e}"))
}

/// tty 归一 + 严格形态校验：非空、非 `??`、补 `/dev/` 前缀后必须是 macOS pty
/// 形态（`/dev/ttys*` / `/dev/ttyp*` / `/dev/pts/*`）。任何不合形态的输入一律
/// `None`——调用方必须在**任何宿主探测之前**用它拦下，不得拿垃圾 tty 去 spawn。
fn normalize_and_validate_tty(raw: &str) -> Option<String> {
    let tty = raw.trim();
    if tty.is_empty() || tty == "??" {
        return None;
    }
    let full = if tty.starts_with("/dev/") {
        tty.to_string()
    } else {
        format!("/dev/{tty}")
    };
    let suffix = full.strip_prefix("/dev/")?;
    let valid = if let Some(rest) = suffix
        .strip_prefix("ttys")
        .or_else(|| suffix.strip_prefix("ttyp"))
    {
        !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric())
    } else if let Some(rest) = suffix.strip_prefix("pts") {
        rest.strip_prefix('/')
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
    } else {
        false
    };
    valid.then_some(full)
}

/// 按传入的 tmux pane 清单（每行 `pane_id pane_tty`）解析宿主。
/// **全路径相等**匹配（杜绝 `ttys003` 撞 `ttys0030` 的前缀撞号，也不做
/// contains/ends_with 模糊匹配）；无命中返回 `None`，由上层继续 AppleScript
/// 通道（tty 可能属于 iTerm2 / Terminal.app）。入参 tty 须已归一为 `/dev/`
/// 全路径（本函数不做归一，匹配口径单点）。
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

/// 按顺序读取宿主清单：首个成功即返回；`Fatal` 立即整体 `None`。
fn read_hosts_with_runner(
    runner: &dyn CommandRunner,
    hosts: &[MacTerminalHost],
) -> Option<Vec<String>> {
    for host in hosts {
        match read_host_with_runner(runner, host) {
            HostRead::Lines(lines) => return Some(lines),
            HostRead::Miss => continue,
            HostRead::Fatal => return None,
        }
    }
    None
}

/// 单测专用宿主分发缝：给定 tmux 清单，按「tmux → iTerm2 → Terminal.app」
/// 顺序尝试（**不查宿主在场性**——那是生产编排
/// [`read_screen_lines_for_tty_with_runner`] 的职责，测试要能把两个 AppleScript
/// 通道都钉在调用序里）。生产与单测共用 [`read_hosts_with_runner`] 与
/// [`resolve_host_with_tmux_panes`]，仅宿主清单构造不同。
#[cfg(test)]
pub(crate) fn read_screen_with_runner(
    runner: &dyn CommandRunner,
    tty: &str,
    tmux_panes: &[String],
) -> Option<Vec<String>> {
    let tty = normalize_and_validate_tty(tty)?;
    if let Some(host) = resolve_host_with_tmux_panes(&tty, tmux_panes) {
        return read_hosts_with_runner(runner, std::slice::from_ref(&host));
    }
    let hosts = [
        MacTerminalHost::ITerm2 { tty: tty.clone() },
        MacTerminalHost::TerminalApp { tty },
    ];
    read_hosts_with_runner(runner, &hosts)
}

/// 生产编排（给定 tty，不依赖 pid）：严格校验 tty → `pgrep -x` 判定宿主在场
/// （未运行跳过；**运行中但清单/读取失败 → None**，不得当空清单继续）→ 按
/// tmux / iTerm2 / Terminal.app 精确分发。无效 tty 在任何子进程启动前返回
/// `None`。
pub(crate) fn read_screen_lines_for_tty_with_runner(
    runner: &dyn CommandRunner,
    tty: &str,
) -> Option<Vec<String>> {
    // 校验先于一切探测：垃圾 tty 不得触发任何 spawn（含 pgrep）。
    let tty = normalize_and_validate_tty(tty)?;

    let tmux_running = host_running(runner, "tmux");
    let iterm_running = host_running(runner, "iTerm2");
    let terminal_running = host_running(runner, "Terminal");

    if tmux_running {
        // 运行中但清单失败（超时/非零）是通道级失败：空清单会把「读不到」
        // 伪装成「无 pane」，从而错误地落到宿主终端窗口读 tmux 客户端 UI。
        let panes = match runner.run(
            "tmux",
            &[
                "list-panes".to_string(),
                "-a".to_string(),
                "-F".to_string(),
                "#{pane_id} #{pane_tty}".to_string(),
            ],
        ) {
            Ok(out) => out.lines().map(str::to_string).collect::<Vec<String>>(),
            Err(e) => {
                log::debug!("macOS 屏读：tmux 运行中但 pane 清单失败（{e}）→ 放弃屏读");
                return None;
            }
        };
        if let Some(host) = resolve_host_with_tmux_panes(&tty, &panes) {
            return read_hosts_with_runner(runner, std::slice::from_ref(&host));
        }
    }

    let mut hosts: Vec<MacTerminalHost> = Vec::new();
    if iterm_running {
        hosts.push(MacTerminalHost::ITerm2 { tty: tty.clone() });
    }
    if terminal_running {
        hosts.push(MacTerminalHost::TerminalApp { tty });
    }
    read_hosts_with_runner(runner, &hosts)
}

/// 宿主进程是否在运行（`pgrep -x`，Apple Events 之外）：找不到进程 = 未运行
/// （跳过，不发 AppleScript）；pgrep 本身失败（spawn/超时）也按未运行处理——
/// 宁可放弃该通道也不向未确认在跑的应用发 Apple Event。
fn host_running(runner: &dyn CommandRunner, process: &str) -> bool {
    runner
        .run("pgrep", &["-x".to_string(), process.to_string()])
        .is_ok()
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

/// iTerm2 读取脚本：遍历 window/tab/session，`tty of s` 全路径相等后
/// `contents of s`。**不含 `System Events` 探测**——宿主是否在跑由调用方
/// `pgrep -x` 在 Apple Events 之外判定，脚本只对已确认在跑的应用发事件，
/// 不额外触发授权弹窗、也不会拉起未启动的 App。
fn iterm_screen_script(tty: &str) -> String {
    format!(
        r#"tell application "iTerm2"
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

/// Terminal.app 读取脚本：遍历 window/tab，`tty of t` 全路径相等后
/// `contents of t`。同样不含 `System Events`。`try` 包裹 tty 读取（个别 tab
/// 在关闭竞态中取 tty 会抛错，单 tab 异常不得中断整轮遍历）。
fn terminal_screen_script(tty: &str) -> String {
    format!(
        r#"tell application "Terminal"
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

/// pid 入口的可注入内核（单测用 FakeRunner 钉住 `ps` 链路）：`ps` 也走 runner
/// 的 600 ms 硬超时 → tty 严格校验 → 生产编排。
fn read_screen_lines_for_pid_with_runner(
    runner: &dyn CommandRunner,
    pid: u32,
) -> Option<Vec<String>> {
    let pid_arg = pid.to_string();
    let raw = runner
        .run(
            "ps",
            &[
                "-p".to_string(),
                pid_arg,
                "-o".to_string(),
                "tty=".to_string(),
            ],
        )
        .ok()?;
    let tty = normalize_and_validate_tty(&raw)?;
    read_screen_lines_for_tty_with_runner(runner, &tty)
}

/// 生产入口：`pid → tty → 宿主` 屏读（B3.1）。进程退出 / 无 tty / tty 形态
/// 非法 / 无权限 / 超时 / 输出超界 / 并发超限一律 `None`（调用方走
/// `Unavailable` 降级）。
pub(crate) fn read_screen_lines_for_pid(pid: u32) -> Option<Vec<String>> {
    read_screen_lines_for_pid_with_runner(&SystemRunner, pid)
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

    /// SystemRunner 测试串行锁：全局并发槽只有 2 个，多个真实子进程测试并行会
    /// 互相抢槽（并发超限错误会顶掉预期超时/输出断言）。
    fn system_runner_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---- test-engineer 既有用例（约束 API 形状，勿改语义） ----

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
        assert_eq!(runner.calls.borrow().len(), 1, "Fatal 不得换通道重试");
        let timed_out = FakeRunner::timeout();
        assert_eq!(
            read_screen_with_runner(&timed_out, "/dev/ttys003", &[]),
            None
        );
        assert_eq!(timed_out.calls.borrow().len(), 1);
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
        assert_eq!(calls.len(), 2, "空输出 = 未命中，继续且只继续一次");
    }

    #[test]
    fn production_entry_has_the_expected_signature() {
        let _: fn(u32) -> Option<Vec<String>> = read_screen_lines_for_pid;
    }

    // ---- 实现侧补充：纯核 / 执行器 / 生产编排 ----

    #[test]
    fn tmux_hit_reads_via_capture_pane_and_never_falls_back() {
        let runner = FakeRunner::new(vec![Ok("pane line".into())]);
        assert_eq!(
            read_screen_with_runner(&runner, "/dev/ttys003", &["%7 /dev/ttys003".into()]),
            Some(vec!["pane line".into()])
        );
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0],
            (
                "tmux".into(),
                vec!["capture-pane".into(), "-p".into(), "-t".into(), "%7".into()]
            )
        );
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
    fn tmux_pane_match_is_full_path_not_contains() {
        // 裸后缀 / 前缀撞号 / 侧翼包含都不得命中，只有全路径全等才算。
        let panes = vec![
            "%1 ttys003".into(),
            "%2 /dev/ttys0030".into(),
            "%3 x/dev/ttys003y".into(),
            "%4 /dev/ttys003".into(),
        ];
        assert_eq!(
            resolve_host_with_tmux_panes("/dev/ttys003", &panes),
            Some(MacTerminalHost::Tmux {
                pane_id: "%4".into()
            })
        );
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
    fn applescript_scripts_do_not_probe_system_events() {
        // 宿主在场性由 pgrep 在 Apple Events 之外判定；脚本里不得再探测
        // System Events（那会额外触发授权/拉起）。
        for script in [
            iterm_screen_script("/dev/ttys003"),
            terminal_screen_script("/dev/ttys003"),
        ] {
            assert!(!script.contains("System Events"), "{script}");
            assert!(script.contains("/dev/ttys003"));
        }
    }

    #[test]
    fn tty_validation_accepts_only_mac_pty_shapes() {
        assert_eq!(
            normalize_and_validate_tty("ttys003").as_deref(),
            Some("/dev/ttys003")
        );
        assert_eq!(
            normalize_and_validate_tty("/dev/ttys003").as_deref(),
            Some("/dev/ttys003")
        );
        assert_eq!(
            normalize_and_validate_tty("/dev/ttyp001").as_deref(),
            Some("/dev/ttyp001")
        );
        assert_eq!(
            normalize_and_validate_tty("/dev/pts/3").as_deref(),
            Some("/dev/pts/3")
        );
        for invalid in [
            "",
            "??",
            "console",
            "/dev/console",
            "/dev/tty",
            "/dev/ttys",
            "/dev/ttys 003",
            "/dev/ttys003/extra",
            "/dev/pts/",
        ] {
            assert_eq!(normalize_and_validate_tty(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn production_orchestration_invalid_tty_spawns_nothing() {
        let runner = FakeRunner::panic_if_called();
        for invalid in ["", "??", "console", "/dev/tty"] {
            assert_eq!(
                read_screen_lines_for_tty_with_runner(&runner, invalid),
                None,
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn non_running_hosts_never_trigger_applescript() {
        let runner = FakeRunner::new(vec![
            Err("pgrep: no tmux".into()),
            Err("pgrep: no iTerm2".into()),
            Err("pgrep: no Terminal".into()),
        ]);
        assert_eq!(
            read_screen_lines_for_tty_with_runner(&runner, "/dev/ttys003"),
            None
        );
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 3, "三宿主各判一次在场");
        assert!(calls.iter().all(|(program, _)| program == "pgrep"));
    }

    #[test]
    fn iterm_miss_then_terminal_hit_in_production_order() {
        let runner = FakeRunner::new(vec![
            Err("pgrep: no tmux".into()),
            Ok("111".into()),
            Ok("222".into()),
            Ok("not found".into()),
            Ok("screen line".into()),
        ]);
        assert_eq!(
            read_screen_lines_for_tty_with_runner(&runner, "/dev/ttys003"),
            Some(vec!["screen line".into()])
        );
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 5);
        assert_eq!(calls[0].0, "pgrep");
        assert_eq!(calls[1].0, "pgrep");
        assert_eq!(calls[2].0, "pgrep");
        assert_eq!(calls[3].0, "osascript");
        assert!(calls[3].1.join(" ").contains("iTerm"));
        assert_eq!(calls[4].0, "osascript");
        assert!(calls[4].1.join(" ").contains("Terminal"));
        assert!(!calls[4].1.join(" ").contains("System Events"));
    }

    #[test]
    fn tmux_running_but_listing_failure_is_none_without_applescript() {
        let runner = FakeRunner::new(vec![
            Ok("1".into()),
            Err("pgrep: no iTerm2".into()),
            Err("pgrep: no Terminal".into()),
            Err("tmux: no server".into()),
        ]);
        assert_eq!(
            read_screen_lines_for_tty_with_runner(&runner, "/dev/ttys003"),
            None
        );
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[3].0, "tmux");
        assert!(calls.iter().all(|(program, _)| program != "osascript"));
    }

    #[test]
    fn tmux_running_and_matching_pane_reads_capture_pane() {
        let runner = FakeRunner::new(vec![
            Ok("1".into()),
            Err("pgrep: no iTerm2".into()),
            Err("pgrep: no Terminal".into()),
            Ok("%7 /dev/ttys003".into()),
            Ok("pane line".into()),
        ]);
        assert_eq!(
            read_screen_lines_for_tty_with_runner(&runner, "/dev/ttys003"),
            Some(vec!["pane line".into()])
        );
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 5);
        assert_eq!(calls[3].0, "tmux");
        assert_eq!(calls[4].0, "tmux");
        assert_eq!(calls[4].1[0], "capture-pane");
        assert_eq!(calls[4].1[3], "%7");
        assert!(calls.iter().all(|(program, _)| program != "osascript"));
    }

    #[test]
    fn pid_entry_uses_runner_ps_and_stops_on_bad_tty() {
        let runner = FakeRunner::new(vec![Ok("??".into())]);
        assert_eq!(read_screen_lines_for_pid_with_runner(&runner, 4242), None);
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1, "无效 tty 不得继续任何宿主探测");
        assert_eq!(calls[0].0, "ps");
        assert_eq!(
            calls[0].1,
            vec!["-p".to_string(), "4242".into(), "-o".into(), "tty=".into()]
        );
    }

    #[test]
    fn system_runner_reports_spawn_failure() {
        let _lock = system_runner_test_lock();
        let err = SystemRunner
            .run("tuvis-definitely-not-a-command", &[])
            .unwrap_err();
        assert!(err.contains("COMMAND_SPAWN_FAIL"), "{err}");
    }

    #[test]
    fn system_runner_times_out_and_reaps_child() {
        let _lock = system_runner_test_lock();
        // shell 先把自己的 pid 落到文件再 exec 成 sleep：超时 kill+wait 后
        // `kill -0 <pid>` 必须失败（若只 kill 不回收，僵尸仍会通过 kill -0）。
        let pid_file = std::env::temp_dir().join(format!(
            "tuvis-screen-test-{}-{}.pid",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let script = format!("echo $$ > '{}'; exec sleep 5", pid_file.display());
        let start = Instant::now();
        let err = SystemRunner
            .run("sh", &["-c".to_string(), script])
            .unwrap_err();
        let elapsed = start.elapsed();
        assert!(err.contains("COMMAND_TIMEOUT"), "{err}");
        assert!(
            elapsed < Duration::from_millis(1500),
            "超时返回耗时 {elapsed:?}，超过 1.5s 预算"
        );
        let pid = std::fs::read_to_string(&pid_file)
            .expect("子进程 pid 未落盘")
            .trim()
            .to_string();
        let _ = std::fs::remove_file(&pid_file);
        let alive = Command::new("kill")
            .args(["-0", &pid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(!alive, "超时子进程未被回收（pid {pid} 仍可 kill -0）");
    }

    #[test]
    fn system_runner_returns_stdout_on_success_and_rejects_invalid_utf8() {
        let _lock = system_runner_test_lock();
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

    #[test]
    fn system_runner_rejects_output_over_the_bound() {
        let _lock = system_runner_test_lock();
        let err = SystemRunner
            .run(
                "sh",
                &["-c".to_string(), "yes x | head -c 300000".to_string()],
            )
            .unwrap_err();
        assert!(err.contains("COMMAND_OUTPUT_LIMIT"), "{err}");
    }

    #[test]
    fn system_runner_rejects_when_global_concurrency_cap_is_reached() {
        let _lock = system_runner_test_lock();
        let first = ActiveCommand::acquire().expect("第 1 个槽位应可用");
        let second = ActiveCommand::acquire().expect("第 2 个槽位应可用");
        let err = SystemRunner.run("true", &[]).unwrap_err();
        assert!(err.contains("COMMAND_CONCURRENCY_LIMIT"), "{err}");
        drop(first);
        drop(second);
        assert!(ActiveCommand::acquire().is_ok(), "槽位释放后应可再次获取");
    }
}
