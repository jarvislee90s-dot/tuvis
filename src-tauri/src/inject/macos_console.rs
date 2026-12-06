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
//! AppleScript / tmux 非零退出、输出为空、输出超界、子进程超时、并发超限、
//! 宿主探测失败——一律 `None`，由上层走既有 `Unavailable` 降级。**绝不允许**把
//! 屏读失败伪装成「无滞留」「Default 档」或「已切档」：本模块不返回任何默认值，
//! 空输出也按失败处理。宿主是否在场由 **Apple Events 之外**的 `pgrep -x` 判定
//! （未运行不向其发 AppleScript——既不拉起未启动的终端 App，也不额外触发授权
//! 弹窗）；`pgrep` 的超时/spawn 错误是**探测失败**（整次 `None`），不是「未运行」。
//!
//! # 有界时延、有界输出、有界回收
//!
//! 所有外部子进程（`ps` / `pgrep` / `tmux` / `osascript`）走 [`SystemRunner`]：
//!
//! - **截止时间在 `spawn` 之前建立**（spawn 本身也计入预算）：`try_wait` 轮询、
//!   输出获取、超时 kill 后的回收共用同一 [`COMMAND_TIMEOUT`]（600 ms）口径；
//!   回收窗口另有小常量 [`REAP_GRACE`] 上界，仍卡则把 `Child` 移交后台线程回收
//!   并立即报错——调用线程**绝不**无限等待。
//! - **不落盘**：stdout/stderr 用管道 + `take(MAX+1)` 有界读取（内存上限
//!   [`MAX_COMMAND_OUTPUT_BYTES`] + 1 字节）；运行中每拍检查「读满上限」标志，
//!   一旦越界立即 `kill()` + 回收 + `Err`。屏幕原文不会写入临时文件，不存在
//!   文件权限/残留删除问题。
//! - **全局并发上限** [`MAX_CONCURRENT_COMMANDS`]（2）：超限直接 `Err` → 调用方
//!   `None`，屏读不得挤占主线程与系统资源。
//!
//! # 宿主分发顺序
//!
//! 1. **tmux**：`pgrep -x tmux` 在场才列 pane
//!    （`tmux list-panes -a -F "#{pane_id} #{pane_tty}"`；exit 1 = 无 server/无 pane
//!    → 空清单继续；其它非零/超时 = 通道失败 → `None`）。按 pane_tty 全路径相等
//!    命中 → `tmux capture-pane -p -t <pane_id>`。命中即终结：此时 tty 属于 pane，
//!    读宿主终端窗口只会读到 tmux 客户端 UI，语义不同。
//! 2. **iTerm2 / Terminal.app**：各自 `pgrep -x` 在场才发 AppleScript；脚本遍历
//!    window/tab/session，`tty of s/t` 全路径相等后 `contents of s/t` 读文本。
//!    iTerm2 未命中（空输出 / `not found`）才尝试 Terminal.app；任一通道
//!    `Err`（权限 / 超时 / 非零 / 超界）→ Fatal → 整体 `None`，不换通道重试。
//!
//! # 目标复核（pid 入口）
//!
//! 屏读结果**接受之前**再次 `ps` 复核目标进程仍是同一 tty（进程退出 / 换 tty
//! → `None`）——屏读期间终端可能换窗/会话可能退出，只凭一次 tty 映射不足以
//! 证明读到的是目标会话。

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wait_timeout::ChildExt;

/// 单个外部命令的硬超时（spec §2.3 B3.1 有界等待）。截止时间在 spawn 之前建立。
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_millis(600);

/// 超时 kill 后的**有界**回收窗口；窗口内仍未退出 → 移交后台线程回收，调用方
/// 立刻返回错误（绝不无限等）。
const REAP_GRACE: Duration = Duration::from_millis(100);

/// 单命令单路输出的内存上限（有界读取；超界 = 通道失败，不解析半屏）。
pub(crate) const MAX_COMMAND_OUTPUT_BYTES: u64 = 256 * 1024;

/// 全局并发上限：屏读是诊断/阶段机辅助能力，不得同时铺开挤占资源。
const MAX_CONCURRENT_COMMANDS: usize = 2;

/// 轮询子进程退出的步长（5 ms：600 ms 预算内 120 次检查，足够灵敏且不空转）。
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// 在跑命令数（生产全局共享；测试用 [`ActiveCommand::acquire`] 直接占位验证上限）。
static ACTIVE_COMMANDS: AtomicUsize = AtomicUsize::new(0);

/// 屏读宿主的精确分发结果（B3.1）。tmux 由 pane 清单直接解析；iTerm2 /
/// Terminal.app 变体携带已归一的 `/dev/` 全路径 tty。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MacTerminalHost {
    Tmux { pane_id: String },
    ITerm2 { tty: String },
    TerminalApp { tty: String },
}

/// 命令结果（区分退出码）：`success/code` 供三态探测（如 `pgrep` exit 1 = 明确
/// 未运行）；`stdout/stderr` 已做 UTF-8 归一（stdout 严格、stderr lossy）与
/// 上限检查。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommandStatus {
    pub(crate) success: bool,
    pub(crate) code: Option<i32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// 可注入的命令执行器（单测用 FakeRunner 隔离真实 `osascript` / `tmux`；
/// 生产用 [`SystemRunner`]）。
///
/// [`CommandRunner::run_status`] 是原语：`Err` 表示**通道级失败**（spawn 失败 /
/// 超时 / 输出超界 / 并发超限 / 无效 UTF-8），调用方必须停止本次屏读并返回
/// `None`，不得换通道重试。[`CommandRunner::run`] 是「只认 exit 0」的薄壳，
/// 非零退出转 `Err`（带 stderr）。
pub(crate) trait CommandRunner {
    fn run_status(&self, program: &str, args: &[String]) -> Result<CommandStatus, String>;

    fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
        let status = self.run_status(program, args)?;
        if status.success {
            Ok(status.stdout)
        } else {
            Err(format!(
                "COMMAND_NONZERO: {program}: {}",
                status.stderr.trim()
            ))
        }
    }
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

/// 生产执行器：管道有界读取 + 统一截止时间 + 有界回收 + 全局并发上限。
pub(crate) struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run_status(&self, program: &str, args: &[String]) -> Result<CommandStatus, String> {
        let _active = ActiveCommand::acquire()?;
        // **截止时间先于 spawn 建立**：spawn、轮询、输出获取、超时回收共用预算。
        let deadline = Instant::now() + COMMAND_TIMEOUT;

        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("COMMAND_SPAWN_FAIL: {program}: {e}"))?;

        // 管道读取线程：`take(MAX+1)` 有界（内存与线程寿命都有上界）；读满上限
        // 置 overflow 标志，主线程在运行中即可发现并 kill（不等子进程退出）。
        let overflow = Arc::new(AtomicBool::new(false));
        let stdout_rx = spawn_bounded_reader(child.stdout.take(), Arc::clone(&overflow));
        let stderr_rx = spawn_bounded_reader(child.stderr.take(), Arc::clone(&overflow));

        let status = loop {
            if overflow.load(Ordering::Acquire) {
                let notes = kill_and_reap_bounded(child);
                return Err(format!(
                    "COMMAND_OUTPUT_LIMIT: {program} 单路输出超过 {MAX_COMMAND_OUTPUT_BYTES} 字节，已终止{notes}"
                ));
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    let now = Instant::now();
                    if now >= deadline {
                        let notes = kill_and_reap_bounded(child);
                        return Err(format!(
                            "COMMAND_TIMEOUT: {program} 超过 {}ms，输出已丢弃{notes}",
                            COMMAND_TIMEOUT.as_millis()
                        ));
                    }
                    // 轮询步长与剩余预算取小，保证不越过截止时间。
                    std::thread::sleep((deadline - now).min(POLL_INTERVAL));
                }
                Err(e) => {
                    let notes = kill_and_reap_bounded(child);
                    return Err(format!("COMMAND_WAIT_FAIL: {program}: {e}{notes}"));
                }
            }
        };

        // 输出获取继续使用剩余预算（不额外给无限等待）。
        let stdout_bytes = recv_bounded(&stdout_rx, deadline, program)?;
        let stderr_bytes = recv_bounded(&stderr_rx, deadline, program).unwrap_or_default();
        if overflow.load(Ordering::Acquire) || stdout_bytes.len() as u64 > MAX_COMMAND_OUTPUT_BYTES
        {
            return Err(format!(
                "COMMAND_OUTPUT_LIMIT: {program} 单路输出超过 {MAX_COMMAND_OUTPUT_BYTES} 字节"
            ));
        }
        let stdout = String::from_utf8(stdout_bytes)
            .map_err(|e| format!("COMMAND_INVALID_UTF8: {program}: {e}"))?;
        Ok(CommandStatus {
            success: status.success(),
            code: status.code(),
            stdout,
            stderr: String::from_utf8_lossy(&stderr_bytes).to_string(),
        })
    }
}

/// 管道有界读取线程：最多读 `MAX+1` 字节；越界置标志并停止（关闭读端 → 子进程
/// 写端收到 SIGPIPE/EPIPE）。线程寿命因此有上界，不存在「无期限 join 管道」。
fn spawn_bounded_reader(
    pipe: Option<impl Read + Send + 'static>,
    overflow: Arc<AtomicBool>,
) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    if let Some(pipe) = pipe {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut limited = pipe.take(MAX_COMMAND_OUTPUT_BYTES + 1);
            let _ = limited.read_to_end(&mut buf);
            if buf.len() as u64 > MAX_COMMAND_OUTPUT_BYTES {
                overflow.store(true, Ordering::Release);
            }
            let _ = tx.send(buf);
        });
    }
    rx
}

/// 在**同一截止时间**内取回一路输出；超预算 → `Err`（严格降级，不用无界等待）。
fn recv_bounded(
    rx: &Receiver<Vec<u8>>,
    deadline: Instant,
    program: &str,
) -> Result<Vec<u8>, String> {
    let budget = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(budget) {
        Ok(buf) => Ok(buf),
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "COMMAND_OUTPUT_READ_TIMEOUT: {program} 输出获取超出命令预算"
        )),
        // 读端线程已结束但未发送（管道未建立）——按空输出处理，由调用方判空。
        Err(RecvTimeoutError::Disconnected) => Ok(Vec::new()),
    }
}

/// 超时/越界/等待错误后的有界回收：kill → `wait_timeout(REAP_GRACE)`；仍卡则把
/// `Child` 移交后台线程回收（调用线程立刻返回，不无限等）。返回诊断后缀。
fn kill_and_reap_bounded(mut child: Child) -> String {
    let mut notes = String::new();
    if let Err(e) = child.kill() {
        notes.push_str(&format!("; kill={e}"));
    }
    match child.wait_timeout(REAP_GRACE) {
        Ok(Some(_)) => {}
        Ok(None) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            notes.push_str("; wait=回收窗口内未退出，已转后台回收");
        }
        Err(e) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            notes.push_str(&format!("; wait={e}，已转后台回收"));
        }
    }
    notes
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

/// 宿主在场探测三态（B3 复审 round 2）：`pgrep -x` exit 0 = 运行、exit 1 =
/// 明确未运行；**超时/spawn 失败/其它退出码 = 探测失败**——整次屏读必须
/// `None`，不得把「不知道」当成「未运行」继续换通道。
enum HostProbe {
    Running,
    NotRunning,
    Failed,
}

fn probe_host(runner: &dyn CommandRunner, process: &str) -> HostProbe {
    match runner.run_status("pgrep", &["-x".to_string(), process.to_string()]) {
        Ok(status) if status.success => HostProbe::Running,
        Ok(status) if status.code == Some(1) => HostProbe::NotRunning,
        Ok(_) => HostProbe::Failed,
        Err(_) => HostProbe::Failed,
    }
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

/// 生产编排（给定 tty，不依赖 pid）：严格校验 tty → `pgrep -x` 三态判定宿主
/// （未运行跳过；**探测失败 → 整次 `None`**；tmux 运行中 list 超时/非零 →
/// `None`，只有 exit 1 = 无 pane 才继续）→ 按 tmux / iTerm2 / Terminal.app
/// 精确分发。无效 tty 在任何子进程启动前返回 `None`。
pub(crate) fn read_screen_lines_for_tty_with_runner(
    runner: &dyn CommandRunner,
    tty: &str,
) -> Option<Vec<String>> {
    // 校验先于一切探测：垃圾 tty 不得触发任何 spawn（含 pgrep）。
    let tty = normalize_and_validate_tty(tty)?;

    // 三态探测：探测失败（超时/spawn 错误）立即整体 None——不得把「不知道」
    // 当成「未运行」继续换通道（那会把探测问题伪装成宿主不存在）。
    let tmux_probe = probe_host(runner, "tmux");
    if matches!(tmux_probe, HostProbe::Failed) {
        log::debug!("macOS 屏读：tmux 在场探测失败（pgrep 超时/spawn 错误）→ 放弃屏读");
        return None;
    }
    let iterm_probe = probe_host(runner, "iTerm2");
    if matches!(iterm_probe, HostProbe::Failed) {
        log::debug!("macOS 屏读：iTerm2 在场探测失败（pgrep 超时/spawn 错误）→ 放弃屏读");
        return None;
    }
    let terminal_probe = probe_host(runner, "Terminal");
    if matches!(terminal_probe, HostProbe::Failed) {
        log::debug!("macOS 屏读：Terminal 在场探测失败（pgrep 超时/spawn 错误）→ 放弃屏读");
        return None;
    }

    if matches!(tmux_probe, HostProbe::Running) {
        // 运行中：exit 1 = 无 server/无 pane（空清单继续）；其它非零/超时 = 通道
        // 失败 → None。空清单绝不能由「读不到」冒充（那会错误地落到宿主终端窗口
        // 读 tmux 客户端 UI）。
        let panes = match runner.run_status(
            "tmux",
            &[
                "list-panes".to_string(),
                "-a".to_string(),
                "-F".to_string(),
                "#{pane_id} #{pane_tty}".to_string(),
            ],
        ) {
            Ok(status) if status.success => status
                .stdout
                .lines()
                .map(str::to_string)
                .collect::<Vec<String>>(),
            Ok(status) if status.code == Some(1) => Vec::new(),
            Ok(status) => {
                log::debug!(
                    "macOS 屏读：tmux 运行中但 pane 清单非零退出（code={:?}）→ 放弃屏读",
                    status.code
                );
                return None;
            }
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
    if matches!(iterm_probe, HostProbe::Running) {
        hosts.push(MacTerminalHost::ITerm2 { tty: tty.clone() });
    }
    if matches!(terminal_probe, HostProbe::Running) {
        hosts.push(MacTerminalHost::TerminalApp { tty });
    }
    read_hosts_with_runner(runner, &hosts)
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

/// 经 runner 取 pid 的 tty 并做严格形态校验（`ps` 也走 600 ms 硬超时）。
fn tty_for_pid_with_runner(runner: &dyn CommandRunner, pid: u32) -> Option<String> {
    let raw = runner
        .run(
            "ps",
            &[
                "-p".to_string(),
                pid.to_string(),
                "-o".to_string(),
                "tty=".to_string(),
            ],
        )
        .ok()?;
    normalize_and_validate_tty(&raw)
}

/// pid 入口的可注入内核：`ps` → tty 严格校验 → 屏读 → **接受前再次 `ps` 复核
/// 同一 tty**（目标退出/换 tty → `None`）。
fn read_screen_lines_for_pid_with_runner(
    runner: &dyn CommandRunner,
    pid: u32,
) -> Option<Vec<String>> {
    let tty = tty_for_pid_with_runner(runner, pid)?;
    let lines = read_screen_lines_for_tty_with_runner(runner, &tty)?;
    // 目标复核：屏读期间进程可能退出或换终端——只接受「读前读后同一 tty」的结果。
    let tty_after = tty_for_pid_with_runner(runner, pid)?;
    if tty_after != tty {
        log::debug!("macOS 屏读目标复核失败（pid={pid}：读前 {tty} / 读后 {tty_after}）→ 丢弃结果");
        return None;
    }
    Some(lines)
}

/// 生产入口：`pid → tty → 宿主` 屏读（B3.1）。进程退出 / 无 tty / tty 形态
/// 非法 / 目标复核不一致 / 无权限 / 超时 / 输出超界 / 并发超限一律 `None`
/// （调用方走 `Unavailable` 降级）。
pub(crate) fn read_screen_lines_for_pid(pid: u32) -> Option<Vec<String>> {
    read_screen_lines_for_pid_with_runner(&SystemRunner, pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    /// FakeRunner 的脚本化结果：`Success` = exit 0 + stdout；`Failure` = 通道级
    /// 失败（spawn/超时等）；`Exit` = 指定退出码（三态探测用）。
    enum FakeOutcome {
        Success(String),
        Failure(String),
        Exit {
            code: i32,
            stdout: String,
            stderr: String,
        },
    }

    struct FakeRunner {
        results: RefCell<Vec<FakeOutcome>>,
        calls: RefCell<Vec<(String, Vec<String>)>>,
        panic_on_call: bool,
    }

    impl FakeRunner {
        fn new(results: Vec<Result<String, String>>) -> Self {
            Self::from_outcomes(
                results
                    .into_iter()
                    .map(|r| match r {
                        Ok(out) => FakeOutcome::Success(out),
                        Err(e) => FakeOutcome::Failure(e),
                    })
                    .collect(),
            )
        }

        fn from_outcomes(results: Vec<FakeOutcome>) -> Self {
            Self {
                results: RefCell::new(results.into_iter().rev().collect()),
                calls: RefCell::new(Vec::new()),
                panic_on_call: false,
            }
        }

        fn exit(code: i32) -> Self {
            Self::from_outcomes(vec![FakeOutcome::Exit {
                code,
                stdout: String::new(),
                stderr: String::new(),
            }])
        }

        fn exit_ok(stdout: &str) -> Self {
            Self::from_outcomes(vec![FakeOutcome::Exit {
                code: 0,
                stdout: stdout.to_string(),
                stderr: String::new(),
            }])
        }

        fn err(message: &str) -> Self {
            Self::new(vec![Err(message.into())])
        }

        fn timeout() -> Self {
            Self::err("COMMAND_TIMEOUT: fake")
        }

        fn panic_if_called() -> Self {
            Self {
                panic_on_call: true,
                ..Self::from_outcomes(vec![])
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run_status(&self, program: &str, args: &[String]) -> Result<CommandStatus, String> {
            assert!(!self.panic_on_call, "invalid tty spawned a command");
            self.calls
                .borrow_mut()
                .push((program.into(), args.to_vec()));
            match self
                .results
                .borrow_mut()
                .pop()
                .expect("unexpected extra command")
            {
                FakeOutcome::Success(stdout) => Ok(CommandStatus {
                    success: true,
                    code: Some(0),
                    stdout,
                    stderr: String::new(),
                }),
                FakeOutcome::Failure(e) => Err(e),
                FakeOutcome::Exit {
                    code,
                    stdout,
                    stderr,
                } => Ok(CommandStatus {
                    success: code == 0,
                    code: Some(code),
                    stdout,
                    stderr,
                }),
            }
        }
    }

    /// SystemRunner 测试串行锁：全局并发槽只有 2 个，多个真实子进程测试并行会
    /// 互相抢槽（并发超限错误会顶掉预期超时/输出断言）。
    fn system_runner_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn unique_marker(tag: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("tuvis-{tag}-{}-{nanos}", std::process::id())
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
        // pgrep exit 1 = 明确未运行 → 跳过；三个宿主都不在场 → 零 osascript。
        let runner = FakeRunner::from_outcomes(vec![
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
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
    fn pgrep_timeout_is_probe_failure_and_returns_none() {
        // 探测失败 ≠ 未运行：不得继续换通道，整次 None。
        let runner = FakeRunner::timeout();
        assert_eq!(
            read_screen_lines_for_tty_with_runner(&runner, "/dev/ttys003"),
            None
        );
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1, "首个 pgrep 超时即收口");
        assert_eq!(calls[0].0, "pgrep");
    }

    #[test]
    fn iterm_miss_then_terminal_hit_in_production_order() {
        let runner = FakeRunner::from_outcomes(vec![
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 0,
                stdout: "111\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 0,
                stdout: "222\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Success("not found".into()),
            FakeOutcome::Success("screen line".into()),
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
        let runner = FakeRunner::from_outcomes(vec![
            FakeOutcome::Exit {
                code: 0,
                stdout: "1\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 2,
                stdout: String::new(),
                stderr: "tmux: bad usage".into(),
            },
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
    fn tmux_list_exit_1_means_empty_panes_and_continues() {
        // tmux 运行中但 list exit 1（无 server/无 pane）→ 空清单，继续宿主通道。
        let runner = FakeRunner::from_outcomes(vec![
            FakeOutcome::Exit {
                code: 0,
                stdout: "1\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 0,
                stdout: "2\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: "no server running".into(),
            },
            FakeOutcome::Success("terminal line".into()),
        ]);
        assert_eq!(
            read_screen_lines_for_tty_with_runner(&runner, "/dev/ttys003"),
            Some(vec!["terminal line".into()])
        );
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 5);
        assert_eq!(calls[3].0, "tmux");
        assert_eq!(calls[4].0, "osascript");
    }

    #[test]
    fn tmux_running_and_matching_pane_reads_capture_pane() {
        let runner = FakeRunner::from_outcomes(vec![
            FakeOutcome::Exit {
                code: 0,
                stdout: "1\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 0,
                stdout: "%7 /dev/ttys003\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Success("pane line".into()),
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
    fn pid_entry_rechecks_same_tty_before_accepting_screen() {
        let runner = FakeRunner::from_outcomes(vec![
            FakeOutcome::Success("ttys003 \n".into()),
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 0,
                stdout: "2\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Success("screen line".into()),
            FakeOutcome::Success("ttys003 \n".into()),
        ]);
        assert_eq!(
            read_screen_lines_for_pid_with_runner(&runner, 4242),
            Some(vec!["screen line".into()])
        );
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[0].0, "ps");
        assert_eq!(calls[5].0, "ps", "接受前必须再复核一次 tty");
    }

    #[test]
    fn pid_entry_returns_none_when_target_disappears_or_tty_changes() {
        // 目标在屏读后退出：复核 ps 失败 → None。
        let gone = FakeRunner::from_outcomes(vec![
            FakeOutcome::Success("ttys003 \n".into()),
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 0,
                stdout: "2\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Success("screen line".into()),
            FakeOutcome::Failure("ps: no such process".into()),
        ]);
        assert_eq!(read_screen_lines_for_pid_with_runner(&gone, 4242), None);

        // 目标换了 tty：复核不一致 → None。
        let changed = FakeRunner::from_outcomes(vec![
            FakeOutcome::Success("ttys003 \n".into()),
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
            FakeOutcome::Exit {
                code: 0,
                stdout: "2\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Success("screen line".into()),
            FakeOutcome::Success("ttys004 \n".into()),
        ]);
        assert_eq!(read_screen_lines_for_pid_with_runner(&changed, 4242), None);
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
        // shell 先把自己的 pid 落到文件再 exec 成 sleep：超时 kill+回收后按
        // `kill -0` 的**退出码**判定（0 = 仍存在；非 0 = 已不存在）。命令 spawn
        // 失败必须 panic，不得当成「进程不存在」蒙混过关。
        let pid_file = std::env::temp_dir().join(format!("{}.pid", unique_marker("screen-test")));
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
        let status = Command::new("kill")
            .args(["-0", &pid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("kill -0 必须可执行（spawn 失败不得当作进程不存在）");
        assert!(
            !status.success(),
            "超时子进程未被回收（pid {pid} 的 kill -0 退出码为 success）"
        );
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
    fn system_runner_kills_child_when_output_exceeds_bound_while_running() {
        let _lock = system_runner_test_lock();
        // `yes` 无限输出：读取端到 256 KiB+1 即置超限标志 → 主线程在运行中 kill。
        let marker = unique_marker("output-limit");
        let start = Instant::now();
        let err = SystemRunner
            .run("sh", &["-c".to_string(), format!("exec yes {marker}")])
            .unwrap_err();
        let elapsed = start.elapsed();
        assert!(err.contains("COMMAND_OUTPUT_LIMIT"), "{err}");
        assert!(
            elapsed < Duration::from_millis(1500),
            "输出超限返回耗时 {elapsed:?}，超过 1.5s 预算"
        );
        let leftover = Command::new("pgrep")
            .args(["-f", &marker])
            .output()
            .expect("pgrep 必须可执行");
        assert!(
            leftover.stdout.is_empty(),
            "输出超限后仍有残留进程：{:?}",
            String::from_utf8_lossy(&leftover.stdout)
        );
    }

    #[test]
    fn system_runner_spills_no_screen_text_to_temp_files() {
        // 优先不落盘：屏幕原文只经内存管道，临时目录不得出现任何 tuvis-screen-*。
        let _lock = system_runner_test_lock();
        let dir = std::env::temp_dir();
        let count = |dir: &std::path::Path| -> usize {
            std::fs::read_dir(dir)
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .filter(|e| e.file_name().to_string_lossy().starts_with("tuvis-screen-"))
                        .count()
                })
                .unwrap_or(0)
        };
        let before = count(&dir);
        SystemRunner
            .run("sh", &["-c".to_string(), "printf hello".to_string()])
            .unwrap();
        assert_eq!(count(&dir), before, "不得落盘屏幕原文临时文件");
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
