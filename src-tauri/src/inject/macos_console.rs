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
//! 空输出也按失败处理。宿主是否在场由 **Apple Events 之外**的 `pgrep -a -x` 判定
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
//! - **不落盘**：stdout/stderr 用管道**非阻塞读**（`O_NONBLOCK`，单线程）：每次
//!   `read` 只取「全局上限剩余额度」（`min(8192, remaining)`），累计达到
//!   [`MAX_COMMAND_OUTPUT_BYTES`] 立即 `kill()` + 回收 + `Err(OutputLimit)`；
//!   读循环每轮检查截止（持续可读的子进程也无法绕过预算）。屏幕原文不写临时
//!   文件，不存在文件权限/残留删除问题。
//! - **全局并发上限** [`MAX_CONCURRENT_COMMANDS`]（2）：超限直接 `Err` → 调用方
//!   `None`，屏读不得挤占主线程与系统资源。
//!
//! # 宿主分发顺序
//!
//! 1. **tmux**：`pgrep -a -x tmux` 在场才列 pane
//!    （`tmux list-panes -a -F "#{pane_id} #{pane_tty}"`；exit 1 且 stderr 明确
//!    为 `no server running` / `no panes` / `can't find pane` → 空清单继续；
//!    `failed to connect to server` / `no current client` / 其它错误不证明目标
//!    不存在 → `None`）。按 pane_tty 全路径相等命中 →
//!    `tmux capture-pane -p -t <pane_id>`。命中即终结：此时 tty 属于 pane，
//!    读宿主终端窗口只会读到 tmux 客户端 UI，语义不同。
//! 2. **iTerm2 / Terminal.app**：各自 `pgrep -a -x` 在场才发 AppleScript；脚本用
//!    **单表达式对象绑定** `contents of (first <tab|session> … whose tty is …)`
//!    ——tty 过滤与 `contents` 读取作用于同一个对象 specifier，不会因多窗口/
//!    多 tab 重排把别的 tab 内容当目标（变量中转/位置下标双读都不行：`contents`
//!    对引用返回对象描述，位置下标两次求值之间存在重排窗口）。
//!    iTerm2 未命中（空输出 / `not found`）才尝试 Terminal.app；任一通道
//!    `Err`（权限 / 超时 / 非零 / 超界）→ Fatal → 整体 `None`，不换通道重试。
//!    脚本内**匹配查询不包 `try`**（`set hits to (… whose tty is …)` 抛错 →
//!    osascript 非零 → Fatal/None，绝不当作 no-match 回退）；no-match 只由
//!    `count of hits == 0` 判定；`contents` 读取包在只做重抛的 handler 里，
//!    读取失败原样 `error errMsg number errNum` 传播。
//!
//! # 目标复核（pid 入口）
//!
//! 屏读结果**接受之前**再次 `ps` 复核目标进程仍是同一 tty **且同一启动时间**
//! （`lstart`；进程退出 / 换 tty / PID 复用 → `None`）——屏读期间终端可能换窗/
//! 会话可能退出，只凭一次 tty 映射不足以证明读到的是目标会话。**边界如实申报**：
//! `lstart` 为秒级精度，同一秒内被复用且 tty 恰好相同的 PID 无法排除。

use std::os::unix::io::AsRawFd;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use wait_timeout::ChildExt;

/// 单个外部命令的硬超时（spec §2.3 B3.1 有界等待）。截止时间在 spawn 之前建立。
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_millis(600);

/// 超时 kill 后的**有界**回收窗口；窗口内仍未退出 → 移交后台线程回收，调用方
/// 立刻返回错误（绝不无限等）。
const REAP_GRACE: Duration = Duration::from_millis(100);

/// 单命令**累计**输出上限（stdout+stderr；有界读取，超界 = 通道失败并立即
/// kill，不解析半屏、不落盘）。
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

    /// 带调用方截止的版本：默认实现按公共默认值执行，SystemRunner 覆写为
    /// [`run_status_until`]（每条命令共用调用方给定的绝对截止时间）。
    fn run_status_until(
        &self,
        program: &str,
        args: &[String],
        deadline: Instant,
    ) -> Result<CommandStatus, String> {
        let _ = deadline;
        self.run_status(program, args)
    }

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

/// 把调用方绝对截止时间注入整条屏读命令链：包装一个 `CommandRunner`，
/// `run_status` 委托给底层 runner 的 `run_status_until`。屏读链上所有命令
/// （pgrep / ps / tmux / osascript）共享同一预算；预算耗尽后不再 spawn 新命令。
struct DeadlineRunner<'a> {
    inner: &'a dyn CommandRunner,
    deadline: Instant,
}

impl CommandRunner for DeadlineRunner<'_> {
    fn run_status(&self, program: &str, args: &[String]) -> Result<CommandStatus, String> {
        self.inner.run_status_until(program, args, self.deadline)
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

/// 生产执行器：**单线程非阻塞读取** + 统一截止时间 + 有界输出/回收 + 全局并发上限。
///
/// 不创建任何读取线程：spawn 后把 stdout/stderr fd 设为 `O_NONBLOCK`，主线程循环
/// `read`（EAGAIN 时 `try_wait` + 5ms 睡眠），直到双流 EOF + 子进程退出，或
/// 截止/超限/读错误。因此不存在「子进程退出后无限 join 管道线程」的阻塞面。
pub(crate) struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run_status(&self, program: &str, args: &[String]) -> Result<CommandStatus, String> {
        // **截止时间先于 spawn 建立**：spawn、读取、轮询、超时回收共用预算。
        // 测试构建放宽预算：门禁并行执行时，假 shell 脚本可能因系统调度超过
        // 生产 600ms 预算，造成与被测逻辑无关的假红；生产路径不变。
        let budget = if cfg!(test) {
            Duration::from_secs(5)
        } else {
            COMMAND_TIMEOUT
        };
        let deadline = Instant::now() + budget;
        run_status_until(program, args, deadline)
    }

    fn run_status_until(
        &self,
        program: &str,
        args: &[String],
        deadline: Instant,
    ) -> Result<CommandStatus, String> {
        // 模式回读把同一绝对截止时间传到这里：预算耗尽直接返回命令级 deadline
        // 错误（不会 spawn 新命令），超时后 kill + 有界回收（见 run_status_until）。
        run_status_until(program, args, deadline)
    }
}

/// 带**调用方截止时间**的命令执行（`window::applescript::command_with_deadline`
/// 复用本函数）：与 [`SystemRunner`] 完全同一条非阻塞读循环、输出上限、并发槽与
/// 有界回收，只是预算由调用方给定。
///
/// 为什么必须复用：旧实现先 `wait_timeout` 等子进程退出、退出后才读管道——子进程
/// 输出超过管道缓冲区（约 64KB）时会阻塞在 write 上永不退出，调用方只能超时 kill
/// 并误报 DEADLINE。本实现边读边等，持续排空 stdout/stderr，不会因满管道误判。
pub(crate) fn run_status_until(
    program: &str,
    args: &[String],
    deadline: Instant,
) -> Result<CommandStatus, String> {
    run_status_until_started(program, args, deadline, &mut || {})
}

/// 同 [`run_status_until`]，但在**子进程真实 spawn 成功点**回调 `on_started`
/// （1A：final 发键脚本的运行中阶段诊断唯一真实边界——回调前绝不冒充已调用；
/// 回调仅诊断，不改变返回结果与任何投递事实）。
pub(crate) fn run_status_until_started(
    program: &str,
    args: &[String],
    deadline: Instant,
    on_started: &mut dyn FnMut(),
) -> Result<CommandStatus, String> {
    if Instant::now() >= deadline {
        return Err("COMMAND_DEADLINE_EXPIRED".to_string());
    }
    let slot = ActiveCommand::acquire()?;

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("COMMAND_SPAWN_FAIL: 启动命令失败: {program}: {e}"))?;
    // 真实 spawn 成功点：进程已创建，尚未读输出/判退出。
    on_started();

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    if let Some(pipe) = stdout_pipe.as_ref() {
        if let Err(e) = set_nonblocking(pipe.as_raw_fd()) {
            let notes = terminate_and_note(child, slot, deadline);
            return Err(format!(
                "COMMAND_SET_NONBLOCK_FAIL: {program}: STDOUT: {e}{notes}"
            ));
        }
    }
    if let Some(pipe) = stderr_pipe.as_ref() {
        if let Err(e) = set_nonblocking(pipe.as_raw_fd()) {
            let notes = terminate_and_note(child, slot, deadline);
            return Err(format!(
                "COMMAND_SET_NONBLOCK_FAIL: {program}: STDERR: {e}{notes}"
            ));
        }
    }

    let limit = MAX_COMMAND_OUTPUT_BYTES as usize;
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let mut stdout_eof = stdout_pipe.is_none();
    let mut stderr_eof = stderr_pipe.is_none();
    let mut status: Option<ExitStatus> = None;
    loop {
        // 每轮先查截止：持续可读时也不让读取循环越过预算（EAGAIN 短睡后
        // 下一轮同样先查）。
        if Instant::now() >= deadline {
            let notes = terminate_and_note(child, slot, deadline);
            return Err(timeout_error(program, notes));
        }
        if !stdout_eof {
            if let Some(pipe) = stdout_pipe.as_ref() {
                let budget = limit.saturating_sub(stdout_bytes.len() + stderr_bytes.len());
                match read_available(
                    pipe.as_raw_fd(),
                    &mut stdout_bytes,
                    budget,
                    program,
                    "STDOUT",
                    deadline,
                ) {
                    Ok(ReadProgress::Eof) => stdout_eof = true,
                    Ok(ReadProgress::Drained) => {}
                    Ok(ReadProgress::Limit) => {
                        let notes = terminate_and_note(child, slot, deadline);
                        return Err(output_limit_error(program, notes));
                    }
                    Ok(ReadProgress::TimedOut) => {
                        let notes = terminate_and_note(child, slot, deadline);
                        return Err(timeout_error(program, notes));
                    }
                    Err(e) => {
                        let notes = terminate_and_note(child, slot, deadline);
                        return Err(format!("{e}{notes}"));
                    }
                }
            } else {
                stdout_eof = true;
            }
        }
        if !stderr_eof {
            if let Some(pipe) = stderr_pipe.as_ref() {
                let budget = limit.saturating_sub(stdout_bytes.len() + stderr_bytes.len());
                match read_available(
                    pipe.as_raw_fd(),
                    &mut stderr_bytes,
                    budget,
                    program,
                    "STDERR",
                    deadline,
                ) {
                    Ok(ReadProgress::Eof) => stderr_eof = true,
                    Ok(ReadProgress::Drained) => {}
                    Ok(ReadProgress::Limit) => {
                        let notes = terminate_and_note(child, slot, deadline);
                        return Err(output_limit_error(program, notes));
                    }
                    Ok(ReadProgress::TimedOut) => {
                        let notes = terminate_and_note(child, slot, deadline);
                        return Err(timeout_error(program, notes));
                    }
                    Err(e) => {
                        let notes = terminate_and_note(child, slot, deadline);
                        return Err(format!("{e}{notes}"));
                    }
                }
            } else {
                stderr_eof = true;
            }
        }
        // 累计上限兜底（read_available 内已按剩余额度截断；这里再判一次防
        // 边界漂移：达到 LIMIT 即失败，绝不继续读）。
        if stdout_bytes.len() + stderr_bytes.len() >= limit {
            let notes = terminate_and_note(child, slot, deadline);
            return Err(output_limit_error(program, notes));
        }
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(s)) => status = Some(s),
                Ok(None) => {}
                Err(e) => {
                    let notes = terminate_and_note(child, slot, deadline);
                    return Err(format!("COMMAND_WAIT_FAIL: {program}: {e}{notes}"));
                }
            }
        }
        if stdout_eof && stderr_eof && status.is_some() {
            // 成功出口前再查一次截止：双流 EOF 也可能刚好耗完预算。
            if Instant::now() >= deadline {
                let notes = terminate_and_note(child, slot, deadline);
                return Err(timeout_error(program, notes));
            }
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            let notes = terminate_and_note(child, slot, deadline);
            return Err(timeout_error(program, notes));
        }
        std::thread::sleep((deadline - now).min(POLL_INTERVAL));
    }

    let status = status.expect("loop exit requires a child status");
    let stdout = String::from_utf8(stdout_bytes)
        .map_err(|e| format!("COMMAND_INVALID_UTF8: 命令输出不是有效 UTF-8: {program}: {e}"))?;
    Ok(CommandStatus {
        success: status.success(),
        code: status.code(),
        stdout,
        stderr: String::from_utf8_lossy(&stderr_bytes).to_string(),
    })
}

/// fd 设为非阻塞（`O_NONBLOCK`）：读循环用 EAGAIN 判定「暂无数据」，绝不阻塞。
fn set_nonblocking(fd: std::os::unix::io::RawFd) -> Result<(), String> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(format!(
            "fcntl(F_GETFL) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(format!(
            "fcntl(F_SETFL) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// 单次非阻塞读取的结果（**读取本身有界**：最多累计到调用方给的 budget）。
#[derive(Debug)]
enum ReadProgress {
    /// 读到 EOF（写端已关闭）。
    Eof,
    /// 当前暂无更多数据（EAGAIN）——外层 `try_wait`/截止检查后短睡再来。
    Drained,
    /// 累计输出已达到本次 budget（= 全局上限剩余额度）：调用方必须立即 kill
    /// 并报 `OutputLimit`。
    Limit,
    /// 读取过程中触及截止时间：调用方必须立即 kill 并报 `Timeout`。
    TimedOut,
}

/// 非阻塞读取当前可读字节，**每次 read 只取剩余额度**（`min(8192, allowed)`），
/// 累计到 budget 立即返回 [`ReadProgress::Limit`]；每轮读前检查截止，持续可读的
/// 子进程也无法绕过预算。`Err` = 真实读错误（**必须传播，不得吞掉**）。
fn read_available(
    fd: std::os::unix::io::RawFd,
    buf: &mut Vec<u8>,
    budget: usize,
    program: &str,
    stream: &str,
    deadline: Instant,
) -> Result<ReadProgress, String> {
    let mut allowed = budget;
    if allowed == 0 {
        return Ok(ReadProgress::Limit);
    }
    loop {
        if Instant::now() >= deadline {
            return Ok(ReadProgress::TimedOut);
        }
        let mut chunk = [0u8; 8192];
        let want = chunk.len().min(allowed);
        let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), want) };
        if n > 0 {
            let n = n as usize;
            buf.extend_from_slice(&chunk[..n]);
            allowed -= n;
            if allowed == 0 {
                return Ok(ReadProgress::Limit);
            }
        } else if n == 0 {
            return Ok(ReadProgress::Eof);
        } else {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                return Ok(ReadProgress::Drained);
            }
            return Err(match stream {
                "STDOUT" => format!("COMMAND_STDOUT_READ_FAIL: 读取标准输出失败: {program}: {err}"),
                _ => format!("COMMAND_STDERR_READ_FAIL: 读取标准错误输出失败: {program}: {err}"),
            });
        }
    }
}

/// 达到/超过累计输出上限的统一错误文案。
fn output_limit_error(program: &str, notes: String) -> String {
    format!(
        "COMMAND_OUTPUT_LIMIT: {program} 累计输出达到/超过 {MAX_COMMAND_OUTPUT_BYTES} 字节，已终止{notes}"
    )
}

/// 命令超时的统一错误文案。
fn timeout_error(program: &str, notes: String) -> String {
    format!("COMMAND_TIMEOUT: {program} 超过截止时间，输出已丢弃{notes}")
}

/// 超时/越界/读错误后的有界回收：kill → `wait_timeout(REAP_GRACE)`。
/// - 已退出：槽位随 `slot` 在本函数返回时释放；
/// - 仍未退出：**把 `Child` 与并发槽一起移交后台线程**（该线程 `wait()` 后才
///   drop 槽位）——未真正回收的子进程继续占用并发上限，调用线程立即返回错误，
///   绝不无限等待，也绝不把未回收资源排除在并发上限之外。
fn terminate_and_note(mut child: Child, slot: ActiveCommand, deadline: Instant) -> String {
    let mut notes = String::new();
    if let Err(e) = child.kill() {
        notes.push_str(&format!("; kill={e}"));
    }
    // scoped review Important 2：回收等待也受端点原始截止约束（最多 REAP_GRACE
    // 且不超过剩余预算）；超时移交后台清理线程，调用线程立即返回。
    let reap = deadline
        .saturating_duration_since(Instant::now())
        .min(REAP_GRACE);
    match child.wait_timeout(reap) {
        Ok(Some(_)) => {}
        Ok(None) => {
            std::thread::spawn(move || {
                let _ = child.wait();
                drop(slot);
            });
            notes.push_str(
                "; wait=reap deadline exceeded, cleanup continues in background (slot retained)",
            );
        }
        Err(e) => {
            std::thread::spawn(move || {
                let _ = child.wait();
                drop(slot);
            });
            notes.push_str(&format!(
                "; wait={e}, cleanup continues in background (slot retained)"
            ));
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

/// 宿主在场探测三态（B3 复审 round 2）：`pgrep -a -x` exit 0 = 运行、exit 1 =
/// 明确未运行；**超时/spawn 失败/其它退出码 = 探测失败**——整次屏读必须
/// `None`，不得把「不知道」当成「未运行」继续换通道。
enum HostProbe {
    Running,
    NotRunning,
    Failed,
}

fn probe_host(runner: &dyn CommandRunner, process: &str) -> HostProbe {
    // Tuvis 从 Terminal.app / iTerm2 启动时，宿主可以是 pgrep 的祖先进程。
    // macOS pgrep 默认排除祖先；-a 只影响宿主在场判断，后续仍按 tty 精确匹配。
    match runner.run_status(
        "pgrep",
        &["-a".to_string(), "-x".to_string(), process.to_string()],
    ) {
        Ok(status) if status.success => HostProbe::Running,
        Ok(status) if status.code == Some(1) => HostProbe::NotRunning,
        Ok(_) => HostProbe::Failed,
        Err(_) => HostProbe::Failed,
    }
}

/// 按顺序读取宿主清单：首个成功即返回；`Fatal` 立即整体 `None`。
fn read_hosts_with_target(
    runner: &dyn CommandRunner,
    hosts: &[MacTerminalHost],
) -> Option<(Vec<String>, MacTerminalHost)> {
    for host in hosts {
        match read_host_with_runner(runner, host) {
            HostRead::Lines(lines) => return Some((lines, host.clone())),
            HostRead::Miss => continue,
            HostRead::Fatal => return None,
        }
    }
    None
}

#[cfg(test)]
fn read_hosts_with_runner(
    runner: &dyn CommandRunner,
    hosts: &[MacTerminalHost],
) -> Option<Vec<String>> {
    read_hosts_with_target(runner, hosts).map(|(lines, _)| lines)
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

/// 生产编排（给定 tty，不依赖 pid）：严格校验 tty → `pgrep -a -x` 三态判定宿主
/// （未运行跳过；**探测失败 → 整次 `None`**；tmux 运行中 list 超时/非零 →
/// `None`，只有 exit 1 = 无 pane 才继续）→ 按 tmux / iTerm2 / Terminal.app
/// 精确分发。无效 tty 在任何子进程启动前返回 `None`。
#[cfg(test)]
pub(crate) fn read_screen_lines_for_tty_with_runner(
    runner: &dyn CommandRunner,
    tty: &str,
) -> Option<Vec<String>> {
    read_screen_and_host_with_runner(runner, tty, None).and_then(|e| e.lines)
}

/// 宿主读取证据（第四轮复审 Important 2）：除「哪一行屏来自哪个宿主」外，还带
/// 一条**即使 capture 失败也成立的宿主身份线索**——tmux 运行中且 pane 清单已
/// 定位到目标 tty 时，那个 pane_id 就是已确认的宿主身份，不依赖 capture 成功。
/// 它让读后核验能在屏内容读取失败时仍识别 pane 漂移，而不是把证据随 `None`
/// 一起丢掉。
struct ScreenHostEvidence {
    /// 屏内容（None = capture/AppleScript 失败或全通道 Miss——但 `confirmed_host`
    /// 可能仍有值，足以独立证明宿主漂移）
    lines: Option<Vec<String>>,
    /// 实际产出屏内容的宿主（无内容时为 None）
    read_host: Option<MacTerminalHost>,
    /// 已确认的宿主身份（与 `read_host` 可能不同：pane 命中但 capture 失败时
    /// 仍有此值；其它通道为 None，表示无独立于读结果的宿主证据）
    confirmed_host: Option<MacTerminalHost>,
}

fn read_screen_and_host_with_runner(
    runner: &dyn CommandRunner,
    tty: &str,
    bound_host: Option<&MacTerminalHost>,
) -> Option<ScreenHostEvidence> {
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
        // 运行中：exit 1 **不一律当无 pane**——只有 stderr 明确是「无 server /
        // 连不上 server / 无当前 client」才视为无 tmux（空清单继续）；其它 exit 1
        // 或错误（权限、参数、协议等）都是通道失败 → None。空清单绝不能由
        // 「读不到」冒充（那会错误地落到宿主终端窗口读 tmux 客户端 UI）。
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
            Ok(status) if status.code == Some(1) => {
                let stderr = status.stderr.to_ascii_lowercase();
                // 只接受**能明确证明无 server/pane** 的 stderr；`failed to connect
                // to server` / `no current client` 不证明目标不存在（可能只是本
                // 客户端/权限/环境问题）→ 通道失败 None，不回退 AppleScript。
                let no_server = ["no server running", "no panes", "can't find pane"]
                    .iter()
                    .any(|marker| stderr.contains(marker));
                if no_server {
                    Vec::new()
                } else {
                    log::debug!(
                        "macOS 屏读：tmux list-panes exit 1 且 stderr 不能证明无 server/pane（{}）→ 放弃屏读",
                        status.stderr.trim()
                    );
                    return None;
                }
            }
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
            // 第五轮复审 Important 3：pane 清单按 tty 精确命中**不同 pane**时，
            // 立即停止本拍——不启动该 pane 的 capture-pane（既省一次 FFI，也不
            // 让漂移宿主的屏内容有机会进入判据）。证据随 confirmed_host 返回。
            if bound_host.is_some_and(|bound| bound != &host) {
                log::debug!(
                    "macOS 屏读：tmux pane 已漂移（绑定 {bound_host:?} / 现 {host:?}）→ 本拍不 capture"
                );
                return Some(ScreenHostEvidence {
                    lines: None,
                    read_host: None,
                    confirmed_host: Some(host),
                });
            }
            // pane 清单已按 tty 精确命中 → 宿主身份已确认，与 capture-pane 成败
            // 无关。即使本拍无屏内容，也要把该身份带出去供读后核验比对。
            let confirmed = host.clone();
            let read = read_hosts_with_target(runner, std::slice::from_ref(&host));
            return Some(ScreenHostEvidence {
                lines: read.as_ref().map(|(lines, _)| lines.clone()),
                read_host: read.map(|(_, host)| host),
                confirmed_host: Some(confirmed),
            });
        }
    }

    let mut hosts: Vec<MacTerminalHost> = Vec::new();
    if matches!(iterm_probe, HostProbe::Running) {
        hosts.push(MacTerminalHost::ITerm2 { tty: tty.clone() });
    }
    if matches!(terminal_probe, HostProbe::Running) {
        hosts.push(MacTerminalHost::TerminalApp { tty });
    }
    let read = read_hosts_with_target(runner, &hosts);
    Some(ScreenHostEvidence {
        lines: read.as_ref().map(|(lines, _)| lines.clone()),
        read_host: read.map(|(_, host)| host),
        // iTerm2 / Terminal.app 无独立于读结果的宿主定位证据（未做逐 tab 清单
        // 比对），不在此声称已确认；读后身份比对仍由 ps 承担。
        confirmed_host: None,
    })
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

/// iTerm2 读取脚本：先取 **hits 列表**（`sessions of t whose tty is "<tty>"`），
/// `count of hits > 0` 才读取 `contents of (first session of t whose tty is
/// "<tty>")`；全部窗口/tab 无命中才返回 `"not found"`。
///
/// **错误分诊**（Task 9 B3 复审 round 5/6）：
/// - **匹配查询不包 `try`**：`set hits to (…)` 本身抛错（对象解析失败/非法索引
///   等）→ osascript 非零 → runner `Err` → `Fatal`/`None`，**不得**当成 no-match
///   或回退 Terminal.app；`-1719/-1728` 也不再被特判吞掉。
/// - 只有查询**成功**且 `count of hits == 0` 才是 no-match（继续下一窗口/tab）。
/// - **`contents` 读取包在只做重抛的 handler 里**：`on error errMsg number
///   errNum → error errMsg number errNum`——任何读取失败原样重抛 → osascript
///   非零 → Fatal，绝不吞成 `not found`。
///
/// **为什么 contents 用 `(first session of t whose tty is …)` 而不是
/// `item 1 of hits`**（2026-12-06 Terminal.app 实机取证）：`contents` 是
/// AppleScript 的「对象自身」运算符，`contents of item 1 of hits` / 变量中转
/// 会返回**对象描述**（22 字节）而非屏幕文本；直接 `whose` 对象 specifier
/// （`contents of (first … whose tty is …)`）才读到 1724 字节真实屏幕文本。
/// hits 列表只用于 no-match 判定；contents 行仍按 tty 身份解析（非位置下标），
/// 多窗口/多 tab 重排不会把 tty 匹配与内容读取拆开。
///
/// **不含 `System Events` 探测**——宿主是否在跑由调用方 `pgrep -a -x` 在 Apple
/// Events 之外判定，脚本只对已确认在跑的应用发事件，不额外触发授权弹窗、也
/// 不会拉起未启动的 App。iTerm2 本机无运行实例未实机验证；失败严格 `None`。
fn iterm_screen_script(tty: &str) -> String {
    format!(
        r#"tell application "iTerm2"
    repeat with w in windows
        repeat with t in tabs of w
            set hits to (sessions of t whose tty is "{tty}")
            if (count of hits) > 0 then
                try
                    return contents of (first session of t whose tty is "{tty}")
                on error errMsg number errNum
                    error errMsg number errNum
                end try
            end if
        end repeat
    end repeat
end tell
return "not found""#,
        tty = crate::inject::engine::applescript_escape(tty)
    )
}

/// Terminal.app 读取脚本：`set hits to (tabs of w whose tty is "<tty>")` 判
/// no-match（查询不包 `try`，查询错误直接让 osascript 非零 → Fatal）；命中才读
/// `contents of (first tab of w whose tty is "<tty>")`（**同一 tty 身份对象
/// specifier**，不用 `item 1 of hits`——理由与实机取证见
/// [`iterm_screen_script`] 文档）。`contents` 读取包在只做重抛的 handler 里：
/// 读取失败原样 `error errMsg number errNum` → osascript 非零 → Fatal。同样
/// 不含 `System Events`。
fn terminal_screen_script(tty: &str) -> String {
    format!(
        r#"tell application "Terminal"
    repeat with w in windows
        set hits to (tabs of w whose tty is "{tty}")
        if (count of hits) > 0 then
            try
                return contents of (first tab of w whose tty is "{tty}")
            on error errMsg number errNum
                error errMsg number errNum
            end try
        end if
    end repeat
end tell
return "not found""#,
        tty = crate::inject::engine::applescript_escape(tty)
    )
}

/// 目标进程身份：tty（严格形态校验后）+ 进程启动时间（`ps -o lstart=`）。
/// 启动时间用于防 **PID 复用**：pid 相同、tty 相同但启动时间不同 = 不是同一进程。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetIdentity {
    pub(crate) tty: String,
    pub(crate) start: String,
    /// 前台进程组校验：CLI 被挂起/退出后 shell 接管同一 tty 时，tpgid 会变；
    /// 只有 pgid == tpgid 且 stat 带 `+`（前台组成员）且不含 T/Z 才允许写入。
    pub(crate) foreground: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenReadTarget {
    pub(crate) identity: TargetIdentity,
    pub(crate) host: MacTerminalHost,
}

#[derive(Default)]
struct ScreenTargetState {
    pinned: Option<(u32, ScreenReadTarget)>,
    invalid: bool,
    #[cfg(test)]
    synthetic: bool,
}

thread_local! {
    static SCREEN_TARGET: std::cell::RefCell<Option<ScreenTargetState>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct ScopedScreenTarget;
impl ScopedScreenTarget {
    pub(crate) fn begin() -> Self {
        SCREEN_TARGET.with(|slot| *slot.borrow_mut() = Some(ScreenTargetState::default()));
        Self
    }
    #[cfg(test)]
    fn begin_with_runner() -> Self {
        Self::begin()
    }
}
impl Drop for ScopedScreenTarget {
    fn drop(&mut self) {
        SCREEN_TARGET.with(|slot| *slot.borrow_mut() = None);
    }
}

impl ScreenReadTarget {
    fn read_with_runner(runner: &dyn CommandRunner, pid: u32) -> Option<Vec<String>> {
        // T6 评审 Important 2：`None` 有两种来源——①底层读屏链瞬态不可用
        // （并发槽满 / pgrep 超时 / 屏读命令 deadline 耗尽），②目标身份已证实漂移
        // （读前读后 tty/lstart 不一致 / 宿主 pane 变）。只有②能把绑定永久置
        // invalid；①保留绑定，后续拍在原绑定复核通过后仍可恢复。
        // 区分在 read_screen_lines_for_pid_with_runner 内就地完成（它掌握证据），
        // 本处不再对任何 None 一律置 invalid。
        read_screen_lines_for_pid_with_runner(runner, pid)
    }
    #[cfg(test)]
    pub(crate) fn record_synthetic(pid: u32, target: Self) -> bool {
        SCREEN_TARGET.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(state) = slot.as_mut() else {
                return false;
            };
            state.synthetic = true;
            match &state.pinned {
                None => {
                    state.pinned = Some((pid, target));
                    true
                }
                Some((old_pid, old)) if *old_pid == pid && *old == target => !state.invalid,
                _ => {
                    state.invalid = true;
                    false
                }
            }
        })
    }
    pub(crate) fn current(pid: u32) -> Option<Self> {
        #[cfg(test)]
        if let Some(result) = SCREEN_TARGET.with(|slot| {
            let slot = slot.borrow();
            let state = slot.as_ref()?;
            state.synthetic.then(|| {
                state.pinned.as_ref().and_then(|(bound_pid, target)| {
                    (!state.invalid && *bound_pid == pid).then(|| target.clone())
                })
            })
        }) {
            return result;
        }
        Self::current_with_runner(&SystemRunner, pid)
    }
    fn current_with_runner(runner: &dyn CommandRunner, pid: u32) -> Option<Self> {
        let pinned = SCREEN_TARGET.with(|slot| {
            let slot = slot.borrow();
            let state = slot.as_ref()?;
            if state.invalid {
                return None;
            }
            let (bound_pid, target) = state.pinned.as_ref()?;
            (*bound_pid == pid).then(|| target.clone())
        })?;
        let valid = target_identity_with_runner(runner, pid)
            .is_some_and(|identity| identity == pinned.identity)
            && match &pinned.host {
                MacTerminalHost::Tmux { pane_id } => runner
                    .run(
                        "tmux",
                        &[
                            "list-panes".into(),
                            "-a".into(),
                            "-F".into(),
                            "#{pane_id} #{pane_tty} #{pane_in_mode} #{pane_dead}".into(),
                        ],
                    )
                    .ok()
                    .is_some_and(|output| {
                        output.lines().any(|line| {
                            let fields = line.split_whitespace().collect::<Vec<_>>();
                            fields.len() >= 4
                                && fields[0] == pane_id.as_str()
                                && normalize_and_validate_tty(fields[1])
                                    == Some(pinned.identity.tty.clone())
                                && fields[2] == "0"
                                && fields[3] == "0"
                        })
                    }),
                _ => true,
            };
        if valid {
            Some(pinned)
        } else {
            SCREEN_TARGET.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.invalid = true;
                }
            });
            None
        }
    }
}

/// 经 runner 取 pid 身份（`ps` 也走 600 ms 硬超时）：`ps -p <pid> -o tty= -o lstart=`
/// → 首个 token = tty（归一/形态校验），其余 = 启动时间。任一缺失 → `None`。
fn target_identity_with_runner(runner: &dyn CommandRunner, pid: u32) -> Option<TargetIdentity> {
    let identity = target_identity_collect(runner, pid)?;
    // 前台进程组不满足 → 当前不可注入，但**身份证据已掌握**（第三轮复审
    // Important 2：调用方仍需用它做漂移判定，不能被这里提前吞掉）。
    identity.foreground.then_some(identity)
}

/// 身份采集（第三轮复审 Important 2）：把 `ps` 的 tty / lstart / 前台判定
/// 拆开——返回**包含 foreground=false 的完整身份**，供漂移判定优先使用；
/// 仅通道失败（ps 超时 / spawn 失败 / 字段不可解析）才返回 None（瞬态）。
fn target_identity_collect(runner: &dyn CommandRunner, pid: u32) -> Option<TargetIdentity> {
    let raw = runner
        .run(
            "ps",
            &[
                "-p".to_string(),
                pid.to_string(),
                "-o".to_string(),
                "tty=".to_string(),
                "-o".to_string(),
                "lstart=".to_string(),
                "-o".to_string(),
                "pgid=".to_string(),
                "-o".to_string(),
                "tpgid=".to_string(),
                "-o".to_string(),
                "stat=".to_string(),
            ],
        )
        .ok()?;
    // 尾部三列无空格（pgid / tpgid / stat），lstart 是中间段——英文 locale 为
    // 5 段，LANG=zh_CN.UTF-8 下 `ps` 输出 4 段（如 `四 12月/10 01:29:08 2026`）。
    // 从右侧固定列解析，lstart 保留完整非空原串；中间段不足 4 段（缺日期或
    // 时间）一律判为不可解析。
    let tokens = raw.split_whitespace().collect::<Vec<_>>();
    if tokens.len() < 1 + 4 + 3 {
        return None;
    }
    let tty = normalize_and_validate_tty(tokens[0])?;
    let stat = tokens[tokens.len() - 1];
    let tpgid = tokens[tokens.len() - 2].parse::<i64>().ok()?;
    let pgid = tokens[tokens.len() - 3].parse::<i64>().ok()?;
    let start = tokens[1..tokens.len() - 3].join(" ");
    // 启动时间必须含时刻（`HH:MM:SS`）——空串或只有日期（缺时间）都判失败，
    // 防止把不完整字段当成可比较的身份。
    if !start.split_whitespace().any(|t| t.contains(':')) {
        return None;
    }
    // 前台进程组：pgid == tpgid 且 stat 含 `+`（前台组成员）、不含 T（停止）/Z（僵尸）。
    let foreground = pgid > 0
        && pgid == tpgid
        && stat.contains('+')
        && !stat.contains('T')
        && !stat.contains('Z');
    Some(TargetIdentity {
        tty,
        start,
        foreground,
    })
}

/// pid 入口的可注入内核：`ps`（tty + lstart）→ tty 严格校验 → 屏读 → **接受前
/// 再次 `ps` 复核 tty 与启动时间都一致**（目标退出 / 换 tty / PID 复用 → `None`）。
fn read_screen_lines_for_pid_with_runner(
    runner: &dyn CommandRunner,
    pid: u32,
) -> Option<Vec<String>> {
    // Review Important 1（scoped）：invalid 后**根本不启动屏读链**（不跑 ps /
    // pgrep / osascript，不重新绑定到别的目标），后续轮询只会得到 None。
    let pinned = SCREEN_TARGET.with(|slot| {
        let slot = slot.borrow();
        let Some(state) = slot.as_ref() else {
            return Ok(None); // 无 scope：沿用原路径（调用方不固定绑定）
        };
        if state.invalid {
            return Err(()); // 已证实漂移：根本不启动屏读链
        }
        Ok(state.pinned.clone())
    });
    let pinned = match pinned {
        Ok(p) => p,
        Err(()) => return None,
    };

    // 第三轮复审 Important 2：用**完整身份采集**（含 foreground=false）判漂移，
    // 即使目标已不在前台（ps 字段仍可读）也能识别 tty/lstart 变化；仅通道级
    // 失败（ps 超时/spawn 失败）才是瞬态。
    let collected = target_identity_collect(runner, pid)?;
    // 读前即比对已知身份：已证实漂移（tty/lstart 不同）→ 立刻置 invalid 并
    // 返回，**不读新目标的屏**（即使宿主读屏会失败也不能被误判成瞬态）。
    if let Some((bound_pid, bound)) = &pinned {
        if *bound_pid != pid
            || bound.identity.tty != collected.tty
            || bound.identity.start != collected.start
        {
            log::debug!(
                "macOS 屏读读前目标已漂移（pid={pid}：绑定 {bound:?} / 现 {collected:?}）→ 绑定作废，停止轮询"
            );
            SCREEN_TARGET.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.invalid = true;
                }
            });
            return None;
        }
    }
    // 前台不可注入：本拍无有效身份，丢弃（但上面已完成漂移判定）。
    if !collected.foreground {
        return None;
    }
    let before = collected;

    let bound_host = pinned.as_ref().map(|(_, bound)| &bound.host);
    let evidence = read_screen_and_host_with_runner(runner, &before.tty, bound_host)?;
    let ScreenHostEvidence {
        lines,
        read_host,
        confirmed_host,
    } = evidence;
    // 第四轮复审 Important 2：宿主已确认漂移时**立即作废**，不依赖屏内容读取
    // 成功——tmux pane 清单按 tty 命中不同 pane 即铁证，即使 capture-pane 失败
    // 也不能把证据随 None 一起丢掉（纯通道失败仍按下文瞬态处理）。
    if let Some((_, bound)) = &pinned {
        if let Some(host) = confirmed_host.as_ref().or(read_host.as_ref()) {
            if &bound.host != host {
                log::debug!(
                    "macOS 屏读宿主已漂移（pid={pid}：绑定 {:?} / 现 {host:?}）→ 绑定作废，立即结束",
                    bound.host
                );
                SCREEN_TARGET.with(|slot| {
                    if let Some(state) = slot.borrow_mut().as_mut() {
                        state.invalid = true;
                    }
                });
                return None;
            }
        }
    }
    // 第五轮复审 Important 3：读后用完整身份采集（含 foreground=false）先比
    // **稳定身份**（tty + 启动时间）：变了即目标漂移，永久作废；只有稳定身份
    // 未变而前台状态变化（同身份 foreground=false）时仅丢本拍帧、保留绑定，
    // 目标恢复前台后仍可回读（不能被全结构比较误判为永久漂移）。只有复核命令
    // 本身通道失败才是瞬态（保留绑定，后续在原绑定复核通过后恢复）。
    let Some(after) = target_identity_collect(runner, pid) else {
        log::debug!("macOS 屏读目标复核暂不可用（pid={pid}）→ 保留绑定，本拍丢弃");
        return None;
    };
    if after.tty != before.tty || after.start != before.start {
        log::debug!(
            "macOS 屏读目标稳定身份已漂移（pid={pid}：读前 {before:?} / 读后 {after:?}）→ 绑定作废，立即结束"
        );
        SCREEN_TARGET.with(|slot| {
            if let Some(state) = slot.borrow_mut().as_mut() {
                state.invalid = true;
            }
        });
        return None;
    }
    if !after.foreground {
        log::debug!("macOS 屏读同身份目标暂不在前台（pid={pid}）→ 本拍丢帧，保留绑定待恢复");
        return None;
    }
    // 宿主身份已确认或读到屏内容都算有身份证据；两者皆无 = 纯通道失败（瞬态，
    // 不更新绑定、不采信任何帧）。
    let host = confirmed_host.or(read_host)?;
    // pane 已确认但 capture 失败：身份证据已处理，屏内容本拍丢弃（瞬态）。
    let lines = lines?;
    let target = ScreenReadTarget {
        identity: before,
        host,
    };
    // 接受帧前在原绑定域里做完整身份复核：pid + identity + host 全部一致才收。
    let accepted = SCREEN_TARGET.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(state) = slot.as_mut() else {
            return true;
        };
        if state.invalid {
            return false;
        }
        match &state.pinned {
            None => {
                state.pinned = Some((pid, target));
                true
            }
            Some((old_pid, old)) => {
                if *old_pid != pid || *old != target {
                    state.invalid = true;
                    false
                } else {
                    true
                }
            }
        }
    });
    accepted.then_some(lines)
}

/// 生产入口：`pid → tty → 宿主` 屏读（B3.1）。进程退出 / 无 tty / tty 形态
/// 非法 / 目标复核不一致 / 无权限 / 超时 / 输出超界 / 并发超限一律 `None`
/// （调用方走 `Unavailable` 降级）。
pub(crate) fn read_screen_lines_for_pid(pid: u32) -> Option<Vec<String>> {
    // 若本线程处于模式回读的「带截止」作用域，则整条命令链共用该截止；
    // 否则按公共预算（SystemRunner::run_status 的 600ms/测试 5s）。
    if let Some(deadline) = READBACK_DEADLINE.with(|slot| *slot.borrow()) {
        return read_screen_lines_for_pid_until(pid, deadline);
    }
    ScreenReadTarget::read_with_runner(&SystemRunner, pid)
}

thread_local! {
    /// 当前线程的模式回读绝对截止时间（ScopedReadbackDeadline 设置）。
    static READBACK_DEADLINE: std::cell::RefCell<Option<Instant>> =
        const { std::cell::RefCell::new(None) };
}

/// 在作用域内约束 macOS 屏读命令链共用同一绝对截止时间（RAII，panic 也恢复）。
/// 端点读回调用它包住每次 `screen_probe`（生产缝走 read_screen_lines_for_pid；
/// 测试缝不读屏，不受影响）。
pub(crate) struct ScopedReadbackDeadline(Option<Instant>);
impl ScopedReadbackDeadline {
    pub(crate) fn begin(deadline: Instant) -> Self {
        let previous = READBACK_DEADLINE.with(|slot| slot.replace(Some(deadline)));
        Self(previous)
    }
}
impl Drop for ScopedReadbackDeadline {
    fn drop(&mut self) {
        READBACK_DEADLINE.with(|slot| slot.replace(self.0));
    }
}

/// 带调用方绝对截止时间的屏读（T6 评审 Important 3）：整条命令链（pgrep / ps /
/// tmux / osascript）共享同一 `deadline`，预算耗尽后不再 spawn 新命令。
/// 只用于模式回读；其余阶段机沿用 [`read_screen_lines_for_pid`] 的公共预算。
pub(crate) fn read_screen_lines_for_pid_until(pid: u32, deadline: Instant) -> Option<Vec<String>> {
    let runner = DeadlineRunner {
        inner: &SystemRunner,
        deadline,
    };
    ScreenReadTarget::read_with_runner(&runner, pid)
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

        fn run_status_until(
            &self,
            program: &str,
            args: &[String],
            deadline: Instant,
        ) -> Result<CommandStatus, String> {
            // 测试假体：预算耗尽即命令级 deadline 失败（与 SystemRunner 同口径），
            // 否则委托 run_status（脚本化结果）。
            if Instant::now() >= deadline {
                return Err("COMMAND_DEADLINE_EXPIRED".into());
            }
            self.run_status(program, args)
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

    // 待实现接口契约：begin_with_runner 在当前线程建立空作用域；
    // read_with_runner 成功时固定屏读目标；current_with_runner 在动作前复核
    // 并返回 Option<ScreenReadTarget>，失败时清除绑定。Drop 清除作用域。
    const SCOPED_START: &str = "Fri Dec  5 09:57:06 2026";

    fn scoped_exit(code: i32) -> FakeOutcome {
        FakeOutcome::Exit {
            code,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    fn scoped_terminal_read() -> Vec<FakeOutcome> {
        vec![
            FakeOutcome::Success(format!("ttys003 {SCOPED_START} 1234 1234 S+\n")),
            scoped_exit(1),
            scoped_exit(1),
            scoped_exit(0),
            FakeOutcome::Success("screen line".into()),
            FakeOutcome::Success(format!("ttys003 {SCOPED_START} 1234 1234 S+\n")),
        ]
    }

    #[test]
    fn scoped_screen_target_retains_binding_for_same_tty_and_start() {
        let mut outcomes = scoped_terminal_read();
        outcomes.push(FakeOutcome::Success(format!(
            "ttys003 {SCOPED_START} 1234 1234 S+\n"
        )));
        let runner = FakeRunner::from_outcomes(outcomes);
        let _scope = ScopedScreenTarget::begin_with_runner();
        assert_eq!(
            ScreenReadTarget::read_with_runner(&runner, 4242),
            Some(vec!["screen line".into()])
        );
        assert!(ScreenReadTarget::current_with_runner(&runner, 4242).is_some());
    }

    #[test]
    fn scoped_screen_target_rejects_tty_drift_before_action() {
        let mut outcomes = scoped_terminal_read();
        outcomes.push(FakeOutcome::Success(format!(
            "ttys004 {SCOPED_START} 1234 1234 S+\n"
        )));
        let runner = FakeRunner::from_outcomes(outcomes);
        let _scope = ScopedScreenTarget::begin_with_runner();
        assert!(ScreenReadTarget::read_with_runner(&runner, 4242).is_some());
        assert!(ScreenReadTarget::current_with_runner(&runner, 4242).is_none());
        assert!(
            ScreenReadTarget::current_with_runner(&FakeRunner::panic_if_called(), 4242).is_none()
        );
    }

    #[test]
    fn scoped_screen_target_rejects_process_start_drift_before_action() {
        let mut outcomes = scoped_terminal_read();
        outcomes.push(FakeOutcome::Success(
            "ttys003 Sat Dec  6 10:00:00 2026 1234 1234 S+\n".into(),
        ));
        let runner = FakeRunner::from_outcomes(outcomes);
        let _scope = ScopedScreenTarget::begin_with_runner();
        assert!(ScreenReadTarget::read_with_runner(&runner, 4242).is_some());
        assert!(ScreenReadTarget::current_with_runner(&runner, 4242).is_none());
        assert!(
            ScreenReadTarget::current_with_runner(&FakeRunner::panic_if_called(), 4242).is_none()
        );
    }

    /// **真实证据：中文 locale 的 `ps` 输出必须被接受**（2026-12-10 实机
    /// `LANG=zh_CN.UTF-8` 观测：`ttys004 四 12月/10 01:29:08 2026 85448 85448 S+`，
    /// 仅 8 列——原「9 列门」会拒绝，只换隔离 locale 后立即读出首题与锚）。
    ///
    /// 本用例锁接受路径本身：完整 start 原串 + `foreground=true`；同时锁两种
    /// **保守拒绝**——同一中文日期格式下 pgid != tpgid，或缺时刻的日期串。
    #[test]
    fn chinese_locale_ps_identity_accepted_but_non_foreground_and_missing_time_rejected() {
        // 实机原始行（逐字，仅换进程号前的 pid 字段为测试值）：中文星期/月日、
        // 8 列、尾部三列 pgid/tpgid/stat。
        let chinese = |pgid: &str, tpgid: &str, stat: &str| {
            format!("ttys004 四 12月/10 01:29:08 2026 {pgid} {tpgid} {stat}\n")
        };
        // 接受路径：完整身份，start 保留完整中文原串，foreground=true。
        let runner = FakeRunner::new(vec![Ok(chinese("85448", "85448", "S+"))]);
        assert_eq!(
            target_identity_with_runner(&runner, 85448),
            Some(TargetIdentity {
                tty: "/dev/ttys004".into(),
                start: "四 12月/10 01:29:08 2026".into(),
                foreground: true,
            }),
            "中文 locale 的完整 ps 行必须得到完整 start 且前台可注入"
        );
        // 采集面保留 foreground=false 的完整身份（漂移判定仍需身份证据）。
        // 注意：collect 与 with_runner 各读一次 ps，FakeRunner 每行只消费一次，
        // 故两次调用各用一条相同 mock（同一 fake 连调会 "unexpected extra command"）。
        let runner = FakeRunner::new(vec![Ok(chinese("85448", "85449", "S+"))]);
        let collected = target_identity_collect(&runner, 85448).expect("字段可解析时必须返回身份");
        assert_eq!(collected.tty, "/dev/ttys004");
        assert_eq!(collected.start, "四 12月/10 01:29:08 2026");
        assert!(!collected.foreground, "pgid != tpgid 不得判前台");
        let runner = FakeRunner::new(vec![Ok(chinese("85448", "85449", "S+"))]);
        assert!(
            target_identity_with_runner(&runner, 85448).is_none(),
            "非前台目标不得被当作可注入身份"
        );
        // 缺时刻（只有日期）→ 不可解析，保守拒绝（不拿不完整字段当身份）。
        let runner = FakeRunner::new(vec![Ok(
            "ttys004 四 12月/10 2026 85448 85448 S+\n".to_string()
        )]);
        assert!(
            target_identity_collect(&runner, 85448).is_none(),
            "缺时刻的中文日期串必须保守拒绝"
        );
    }

    /// 第三轮复审 Important 2：ps 返回变化的 tty **且进程不在前台**时，
    /// 已知身份漂移必须优先作废绑定（不能被 foreground=false 的提前返回吞掉）。
    #[test]
    fn scoped_screen_target_non_foreground_tty_drift_still_invalidates() {
        let target = ScreenReadTarget {
            identity: TargetIdentity {
                tty: "/dev/ttys003".into(),
                start: SCOPED_START.into(),
                foreground: true,
            },
            host: MacTerminalHost::TerminalApp {
                tty: "/dev/ttys003".into(),
            },
        };
        let _scope = ScopedScreenTarget::begin_with_runner();
        assert!(ScreenReadTarget::record_synthetic(4242, target));
        // 只给一条 ps：tty 已漂移（ttys009），stat 无 '+'（非前台）。
        let runner = FakeRunner::from_outcomes(vec![FakeOutcome::Success(format!(
            "ttys009 {SCOPED_START} 1234 1234 S\n"
        ))]);
        assert!(ScreenReadTarget::read_with_runner(&runner, 4242).is_none());
        assert!(
            ScreenReadTarget::current(4242).is_none(),
            "已知 tty 漂移即使非前台也必须立即作废绑定"
        );
    }

    /// 第四轮复审 Important 2（读后完整身份）：同一次 `ps` 已报告 tty 漂移，
    /// 且进程不在前台时，绑定仍必须立即作废——旧助手会过滤 foreground=false
    /// 把证据吞掉。
    #[test]
    fn scoped_screen_target_non_foreground_identity_drift_after_read_invalidates() {
        // 先在同绑定域建立绑定（读前/读后都同身份）。
        let establish = FakeRunner::from_outcomes(scoped_terminal_read());
        let _scope = ScopedScreenTarget::begin_with_runner();
        assert!(ScreenReadTarget::read_with_runner(&establish, 4242).is_some());
        // 第二拍读前同身份、读后 tty 变了且 stat 无 '+'（非前台）——证据不能被
        // foreground=false 吞掉。
        let mut outcomes = scoped_terminal_read();
        outcomes[5] = FakeOutcome::Success(format!("ttys009 {SCOPED_START} 1234 1234 S\n"));
        let runner = FakeRunner::from_outcomes(outcomes);
        assert!(ScreenReadTarget::read_with_runner(&runner, 4242).is_none());
        // 用「原绑定同身份」的 ps 复核探针验证绑定真被作废：若只是瞬态保留绑定，
        // 这里会返回 Some（不能拿真机 ps 的偶然失败当证据）。
        let verify = FakeRunner::from_outcomes(vec![FakeOutcome::Success(format!(
            "ttys003 {SCOPED_START} 1234 1234 S+\n"
        ))]);
        assert!(
            ScreenReadTarget::current_with_runner(&verify, 4242).is_none(),
            "读后 tty 漂移即使非前台也必须立即作废绑定"
        );
    }

    /// 第五轮复审 Important 3（同身份前台变化）：读后 stable 身份（tty/lstart）
    /// 未变、仅 foreground=false → 本拍丢帧但**不永久作废绑定**，恢复前台后
    /// 同一绑定仍可回读。
    #[test]
    fn scoped_screen_target_same_identity_not_foreground_drops_frame_but_recovers() {
        let establish = FakeRunner::from_outcomes(scoped_terminal_read());
        let _scope = ScopedScreenTarget::begin_with_runner();
        assert!(ScreenReadTarget::read_with_runner(&establish, 4242).is_some());

        // 读前前台、读后同 tty/lstart 但 stat 无 '+' → 丢帧。
        let mut outcomes = scoped_terminal_read();
        outcomes[5] = FakeOutcome::Success(format!("ttys003 {SCOPED_START} 1234 1234 S\n"));
        assert!(
            ScreenReadTarget::read_with_runner(&FakeRunner::from_outcomes(outcomes), 4242)
                .is_none()
        );

        // 绑定仍在：用原身份的 ps 复核应返回 Some。
        let verify = FakeRunner::from_outcomes(vec![FakeOutcome::Success(format!(
            "ttys003 {SCOPED_START} 1234 1234 S+\n"
        ))]);
        assert!(
            ScreenReadTarget::current_with_runner(&verify, 4242).is_some(),
            "同身份前台变化不得永久作废绑定"
        );
        // 后续同目标读屏恢复。
        assert!(
            ScreenReadTarget::read_with_runner(
                &FakeRunner::from_outcomes(scoped_terminal_read()),
                4242
            )
            .is_some(),
            "恢复前台后同绑定必须可继续回读"
        );
    }

    /// 第四轮复审 Important 2（pane 漂移 + capture 失败）：tmux pane 清单已按
    /// tty 命中**不同** pane，即使 `capture-pane` 通道失败、本拍无屏内容，也
    /// 必须立即作废绑定（证据不随 None 一起丢）。
    #[test]
    fn scoped_screen_target_tmux_pane_drift_with_capture_failure_invalidates() {
        // 先用 tmux 通道建立绑定：pane %7。
        let establish = FakeRunner::from_outcomes(vec![
            FakeOutcome::Success(format!("ttys003 {SCOPED_START} 1234 1234 S+\n")),
            scoped_exit(0),
            scoped_exit(1),
            scoped_exit(1),
            FakeOutcome::Success("%7 /dev/ttys003\n".into()),
            FakeOutcome::Success("pane line".into()),
            FakeOutcome::Success(format!("ttys003 {SCOPED_START} 1234 1234 S+\n")),
        ]);
        let _scope = ScopedScreenTarget::begin_with_runner();
        assert_eq!(
            ScreenReadTarget::read_with_runner(&establish, 4242),
            Some(vec!["pane line".into()])
        );

        // 第二拍：pane 清单命中 %8（已确认漂移）——第五轮 Important 3：应立即
        // 停止，不启动该漂移 pane 的 capture-pane。
        let drift = FakeRunner::from_outcomes(vec![
            FakeOutcome::Success(format!("ttys003 {SCOPED_START} 1234 1234 S+\n")),
            scoped_exit(0),
            scoped_exit(1),
            scoped_exit(1),
            FakeOutcome::Success("%8 /dev/ttys003\n".into()),
        ]);
        assert!(ScreenReadTarget::read_with_runner(&drift, 4242).is_none());
        assert!(
            !drift
                .calls
                .borrow()
                .iter()
                .any(|(program, args)| program == "tmux"
                    && args.first().is_some_and(|a| a == "capture-pane")),
            "pane 已漂移不得启动 capture-pane：{:?}",
            drift.calls.borrow()
        );
        // 用原绑定同身份 + 原 pane %7 的复核探针验证绑定真被作废（真机 ps 偶然
        // 失败不能当证据）。
        let verify = FakeRunner::from_outcomes(vec![
            FakeOutcome::Success(format!("ttys003 {SCOPED_START} 1234 1234 S+\n")),
            FakeOutcome::Success("%7 /dev/ttys003 0 0\n".into()),
        ]);
        assert!(
            ScreenReadTarget::current_with_runner(&verify, 4242).is_none(),
            "pane 已确认变更即使 capture 失败也必须 invalid"
        );
    }

    /// T6 评审 Important 4：synthetic 绑定域——同 pid/tty/start 的回读必须
    /// 接受，漂移（不同 start）必须拒绝且立即作废绑定，不重新绑定。
    #[test]
    fn scoped_screen_target_synthetic_binding_same_ok_drift_rejected() {
        let target = ScreenReadTarget {
            identity: TargetIdentity {
                tty: "/dev/ttys777".into(),
                start: "Fri Dec  5 09:57:06 2026".into(),
                foreground: true,
            },
            host: MacTerminalHost::TerminalApp {
                tty: "/dev/ttys777".into(),
            },
        };
        {
            let _scope = ScopedScreenTarget::begin_with_runner();
            assert!(ScreenReadTarget::record_synthetic(4242, target.clone()));
            // 同绑定复核：current 返回原 target
            assert_eq!(
                ScreenReadTarget::current(4242),
                Some(target.clone()),
                "同绑定必须可继续回读"
            );
            // 漂移 target：record_synthetic 拒绝并置 invalid
            let drift = ScreenReadTarget {
                identity: TargetIdentity {
                    start: "Sat Dec  6 10:00:00 2026".into(),
                    ..target.identity.clone()
                },
                host: target.host.clone(),
            };
            assert!(
                !ScreenReadTarget::record_synthetic(4242, drift),
                "漂移必须拒绝（不得重新绑定）"
            );
            assert!(
                ScreenReadTarget::current(4242).is_none(),
                "漂移后绑定必须立即作废"
            );
        }
        // 作用域外不留绑定
        assert!(ScreenReadTarget::current(4242).is_none());
    }

    /// T6 评审 Important 2：已固定绑定后，一次**瞬态**读屏失败（pgrep 通道
    /// 超时）不得把绑定永久置 invalid；后续同目标读屏仍可恢复。
    #[test]
    fn scoped_screen_target_transient_read_failure_keeps_binding_and_recovers() {
        // 第一次完整读（固定绑定）
        let first = FakeRunner::from_outcomes(scoped_terminal_read());
        let _scope = ScopedScreenTarget::begin_with_runner();
        assert!(ScreenReadTarget::read_with_runner(&first, 4242).is_some());
        // current_with_runner 会真实调用 ps 复核目标身份；用脚本化 runner 提供
        // 同 tty/start 的复核结果（不能用 panic_if_called——复核本就该发生）。
        let mut verify_ok = scoped_terminal_read();
        verify_ok.push(FakeOutcome::Success(format!(
            "ttys003 {SCOPED_START} 1234 1234 S+\n"
        )));
        assert!(
            ScreenReadTarget::current_with_runner(&FakeRunner::from_outcomes(verify_ok), 4242)
                .is_some()
        );
        // 第二次瞬态失败：pgrep 第一次就超时（通道级 Err），整次 None
        let transient = FakeRunner::new(vec![Err("COMMAND_TIMEOUT: fake".into())]);
        assert!(ScreenReadTarget::read_with_runner(&transient, 4242).is_none());
        // 绑定仍在：可以用 current 复核（runner 返回同 tty/start → Some）
        let mut verify = scoped_terminal_read();
        verify.push(FakeOutcome::Success(format!(
            "ttys003 {SCOPED_START} 1234 1234 S+\n"
        )));
        let verify_runner = FakeRunner::from_outcomes(verify);
        assert!(
            ScreenReadTarget::current_with_runner(&verify_runner, 4242).is_some(),
            "瞬态失败后同绑定复核必须通过（不得永久 invalid）"
        );
        // 随后同目标读屏恢复
        let recover = FakeRunner::from_outcomes(scoped_terminal_read());
        assert!(
            ScreenReadTarget::read_with_runner(&recover, 4242).is_some(),
            "瞬态失败后同绑定读屏必须可恢复"
        );
    }

    #[test]
    fn scoped_screen_target_missing_read_leaves_no_binding() {
        let runner = FakeRunner::new(vec![Err("ps unavailable".into())]);
        let _scope = ScopedScreenTarget::begin_with_runner();
        assert!(ScreenReadTarget::read_with_runner(&runner, 4242).is_none());
        assert!(
            ScreenReadTarget::current_with_runner(&FakeRunner::panic_if_called(), 4242).is_none()
        );
    }

    #[test]
    fn scoped_screen_target_drop_clears_thread_local_binding() {
        let runner = FakeRunner::from_outcomes(scoped_terminal_read());
        {
            let _scope = ScopedScreenTarget::begin_with_runner();
            assert!(ScreenReadTarget::read_with_runner(&runner, 4242).is_some());
        }
        assert!(
            ScreenReadTarget::current_with_runner(&FakeRunner::panic_if_called(), 4242).is_none()
        );
        let _next_scope = ScopedScreenTarget::begin_with_runner();
        assert!(
            ScreenReadTarget::current_with_runner(&FakeRunner::panic_if_called(), 4242).is_none()
        );
    }

    #[test]
    fn scoped_screen_target_rejects_tmux_pane_drift_before_action() {
        let runner = FakeRunner::from_outcomes(vec![
            FakeOutcome::Success(format!("ttys003 {SCOPED_START} 1234 1234 S+\n")),
            scoped_exit(0),
            scoped_exit(1),
            scoped_exit(1),
            FakeOutcome::Success("%7 /dev/ttys003\n".into()),
            FakeOutcome::Success("pane line".into()),
            FakeOutcome::Success(format!("ttys003 {SCOPED_START} 1234 1234 S+\n")),
            FakeOutcome::Success(format!("ttys003 {SCOPED_START} 1234 1234 S+\n")),
            FakeOutcome::Success("%8 /dev/ttys003\n".into()),
        ]);
        let _scope = ScopedScreenTarget::begin_with_runner();
        assert_eq!(
            ScreenReadTarget::read_with_runner(&runner, 4242),
            Some(vec!["pane line".into()])
        );
        assert!(ScreenReadTarget::current_with_runner(&runner, 4242).is_none());
        assert!(
            ScreenReadTarget::current_with_runner(&FakeRunner::panic_if_called(), 4242).is_none()
        );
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
    fn applescript_scripts_bind_tty_and_contents_in_one_expression() {
        // **重排安全回归锁**（多窗口/多 tab 重排夹具）：tty 过滤与 contents 读取
        // 必须落在同一个对象 specifier 的一次求值里（`first … whose tty is …`），
        // 不得「先按位置匹配 tty、再按位置读 contents」（两次求值之间 tab 重排
        // 会把别的 tab 内容当目标），也不得用变量中转（`contents of 变量` 返回
        // 对象描述而非文本——实机：22 字节 vs 1724 字节）。
        let iterm = iterm_screen_script("/dev/ttys003");
        assert!(
            iterm.contains(r#"contents of (first session of t whose tty is "/dev/ttys003")"#),
            "{iterm}"
        );
        // 位置下标/变量中转都不得出现（出现即说明又拆成了两次求值）。
        assert!(!iterm.contains("session j"), "{iterm}");
        assert!(!iterm.contains("tab i of w"), "{iterm}");
        assert!(!iterm.contains("contents of s"), "{iterm}");

        let terminal = terminal_screen_script("/dev/ttys003");
        assert!(
            terminal.contains(r#"contents of (first tab of w whose tty is "/dev/ttys003")"#),
            "{terminal}"
        );
        assert!(!terminal.contains("tab i of w"), "{terminal}");
        assert!(!terminal.contains("contents of t"), "{terminal}");
    }

    #[test]
    fn applescript_query_is_unwrapped_and_contents_errors_are_rethrown() {
        // **错误分诊回归锁（Task 9 B3 复审 round 6）**：
        // - 匹配查询 `set hits to (… whose tty is …)` **不包 try**（查询本身
        //   抛错 → osascript 非零 → Fatal，不得当 no-match 回退 Terminal）；
        // - no-match 只由 `count of hits` 判定；
        // - `contents` 读取包在只做重抛的 handler 里：存在**独立整行**的
        //   `error errMsg number errNum`（不是 `on error ...` 子串误命中），
        //   且不存在 -1728/-1719 特判。
        for script in [
            iterm_screen_script("/dev/ttys003"),
            terminal_screen_script("/dev/ttys003"),
        ] {
            let lines: Vec<&str> = script.lines().collect();
            let hits_idx = lines
                .iter()
                .position(|l| l.trim_start().starts_with("set hits to ("))
                .expect("脚本必须有 hits 查询");
            // 查询前最近的非空行不得是 try（查询不包 try）。
            let prev_nonempty = lines[..hits_idx]
                .iter()
                .rev()
                .find(|l| !l.trim().is_empty())
                .expect("hits 前必须有上下文");
            assert_ne!(prev_nonempty.trim(), "try", "匹配查询不得包 try：{script}");
            // try 只允许出现一次（contents 读取），且位于查询之后。
            let try_idxs: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| l.trim() == "try")
                .map(|(i, _)| i)
                .collect();
            assert_eq!(
                try_idxs.len(),
                1,
                "只允许 contents 读取有一层 try：{script}"
            );
            assert!(try_idxs[0] > hits_idx, "{script}");
            // 独立的整行重抛（不是 contains("error errMsg...") 的子串误命中）。
            assert_eq!(
                lines
                    .iter()
                    .filter(|l| l.trim() == "error errMsg number errNum")
                    .count(),
                1,
                "必须有一行独立重抛语句：{script}"
            );
            assert!(script.contains("on error errMsg number errNum"), "{script}");
            assert!(!script.contains("-1728"), "{script}");
            assert!(!script.contains("-1719"), "{script}");
            assert!(script.contains("if (count of hits) > 0 then"), "{script}");
            assert!(script.contains(r#"return "not found""#), "{script}");
        }
    }

    #[test]
    fn channel_read_error_is_fatal_and_never_tries_next_host() {
        // FakeRunner 返回非 not-found 的通道错误（匹配查询失败 / contents 读取
        // 失败 / 非零退出）→ 上层必须 None，且不得再试 Terminal.app（错误必须
        // 传播，不得当 miss）。
        for error in [
            "execution error: iTerm2 got an error: can't get sessions (-1728)",
            "execution error: iTerm2 got an error: can't get contents (-1700)",
        ] {
            let runner = FakeRunner::new(vec![Err(format!("COMMAND_NONZERO: osascript: {error}"))]);
            assert_eq!(read_screen_with_runner(&runner, "/dev/ttys003", &[]), None);
            let calls = runner.calls.borrow();
            assert_eq!(calls.len(), 1, "Fatal 后不得再试 Terminal.app（{error}）");
            assert!(calls[0].1.join(" ").contains("iTerm"), "{:?}", calls[0]);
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
    fn pgrep_includes_ancestor_terminal_with_exact_name() {
        let runner = FakeRunner::from_outcomes(vec![FakeOutcome::Exit {
            code: 0,
            stdout: "49647\n".into(),
            stderr: String::new(),
        }]);
        assert!(matches!(
            probe_host(&runner, "Terminal"),
            HostProbe::Running
        ));
        assert_eq!(
            runner.calls.borrow().as_slice(),
            &[(
                "pgrep".to_string(),
                vec!["-a".to_string(), "-x".to_string(), "Terminal".to_string()]
            )]
        );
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
    fn tmux_list_exit_1_with_ambiguous_stderr_is_none() {
        // exit 1 **不一律**当无 tmux：只有能明确证明无 server/pane 的文案才空
        // 清单继续；`failed to connect to server` / `no current client` / 权限
        // 错误都不证明目标不存在 → 通道失败 None，不回落 AppleScript。
        for stderr in [
            "permission denied (socket)",
            "failed to connect to server",
            "no current client",
        ] {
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
                    stderr: stderr.into(),
                },
            ]);
            assert_eq!(
                read_screen_lines_for_tty_with_runner(&runner, "/dev/ttys003"),
                None,
                "stderr={stderr:?} 不得当无 server"
            );
            let calls = runner.calls.borrow();
            assert_eq!(calls.len(), 4, "stderr={stderr:?}");
            assert!(calls.iter().all(|(program, _)| program != "osascript"));
        }
    }

    #[test]
    fn tmux_list_exit_1_with_explicit_no_panes_continues() {
        // `no panes` / `can't find pane` 明确证明目标 pane 不存在 → 空清单继续。
        for stderr in ["no panes", "can't find pane"] {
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
                    stderr: stderr.into(),
                },
                FakeOutcome::Success("terminal line".into()),
            ]);
            assert_eq!(
                read_screen_lines_for_tty_with_runner(&runner, "/dev/ttys003"),
                Some(vec!["terminal line".into()]),
                "stderr={stderr:?}"
            );
        }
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
        let runner = FakeRunner::new(vec![Ok("??\n".into())]);
        assert_eq!(read_screen_lines_for_pid_with_runner(&runner, 4242), None);
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1, "无效 tty 不得继续任何宿主探测");
        assert_eq!(calls[0].0, "ps");
        assert_eq!(
            calls[0].1,
            vec![
                "-p".to_string(),
                "4242".into(),
                "-o".into(),
                "tty=".into(),
                "-o".into(),
                "lstart=".into(),
                "-o".into(),
                "pgid=".into(),
                "-o".into(),
                "tpgid=".into(),
                "-o".into(),
                "stat=".into()
            ]
        );
    }

    #[test]
    fn pid_entry_rechecks_same_tty_and_start_before_accepting_screen() {
        let start = "Fri Dec  5 09:57:06 2026";
        let runner = FakeRunner::from_outcomes(vec![
            FakeOutcome::Success(format!("ttys003 {start} 1234 1234 S+\n")),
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
            FakeOutcome::Success(format!("ttys003 {start} 1234 1234 S+\n")),
        ]);
        assert_eq!(
            read_screen_lines_for_pid_with_runner(&runner, 4242),
            Some(vec!["screen line".into()])
        );
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[0].0, "ps");
        assert_eq!(calls[5].0, "ps", "接受前必须再复核一次 tty 与启动时间");
    }

    #[test]
    fn pid_entry_returns_none_when_target_disappears_tty_changes_or_pid_reused() {
        let start = "Fri Dec  5 09:57:06 2026";
        let prefix = |last: FakeOutcome| -> FakeRunner {
            FakeRunner::from_outcomes(vec![
                FakeOutcome::Success(format!("ttys003 {start} 1234 1234 S+\n")),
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
                last,
            ])
        };

        // 目标在屏读后退出：复核 ps 失败 → None。
        let gone = prefix(FakeOutcome::Failure("ps: no such process".into()));
        assert_eq!(read_screen_lines_for_pid_with_runner(&gone, 4242), None);

        // 目标换了 tty：复核不一致 → None。
        let changed = prefix(FakeOutcome::Success(format!("ttys004 {start}\n")));
        assert_eq!(read_screen_lines_for_pid_with_runner(&changed, 4242), None);

        // PID 复用：tty 相同但启动时间不同 → 不是同一进程 → None。
        let reused = prefix(FakeOutcome::Success(
            "ttys003 Sat Dec  6 10:00:00 2026 1234 1234 S+\n".into(),
        ));
        assert_eq!(read_screen_lines_for_pid_with_runner(&reused, 4242), None);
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
        // 测试构建的命令预算放宽到 5s（并行门禁的假 shell 调度余量），
        // 故用 10s 子进程确保仍能触发超时回收。
        let script = format!("echo $$ > '{}'; exec sleep 10", pid_file.display());
        let start = Instant::now();
        let err = SystemRunner
            .run("sh", &["-c".to_string(), script])
            .unwrap_err();
        let elapsed = start.elapsed();
        assert!(err.contains("COMMAND_TIMEOUT"), "{err}");
        assert!(
            elapsed < Duration::from_millis(6000),
            "超时返回耗时 {elapsed:?}，超过 6s 预算"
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
    fn channel_output_limit_collapses_to_none_in_orchestration() {
        // 执行器 OutputLimit = 通道级失败：生产编排必须 None，绝不把半截屏当成功。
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
                code: 0,
                stdout: "2\n".into(),
                stderr: String::new(),
            },
            FakeOutcome::Failure(
                "COMMAND_OUTPUT_LIMIT: osascript: 累计输出超过 262144 字节，已终止".into(),
            ),
        ]);
        assert_eq!(
            read_screen_lines_for_tty_with_runner(&runner, "/dev/ttys003"),
            None
        );
    }

    #[test]
    fn read_available_propagates_read_errors_for_stderr() {
        // stderr 读取错误必须传播（不得 unwrap_or_default 吞掉）。
        let mut buf = Vec::new();
        let err = read_available(
            -1,
            &mut buf,
            1024,
            "test",
            "STDERR",
            Instant::now() + Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(err.contains("COMMAND_STDERR_READ_FAIL"), "{err}");
    }

    #[test]
    fn system_runner_bounds_continuously_readable_output_or_deadline() {
        let _lock = system_runner_test_lock();
        // 持续可读且不退出（shell 循环 printf）：读循环内按剩余额度截断 + 每轮
        // 查截止，必须在上限/1.5s 内收敛，不能无限增长/无限读。
        let marker = unique_marker("continuous");
        let script = format!("while :; do printf 0123456789abcdef; done # {marker}");
        let start = Instant::now();
        let err = SystemRunner
            .run("sh", &["-c".to_string(), script])
            .unwrap_err();
        let elapsed = start.elapsed();
        assert!(
            err.contains("COMMAND_OUTPUT_LIMIT") || err.contains("COMMAND_TIMEOUT"),
            "持续输出必须在 OutputLimit/Timeout 收敛：{err}"
        );
        assert!(
            elapsed < Duration::from_millis(1500),
            "持续输出返回耗时 {elapsed:?}，超过 1.5s 预算"
        );
        let leftover = Command::new("pgrep")
            .args(["-f", &marker])
            .output()
            .expect("pgrep 必须可执行");
        assert!(
            leftover.stdout.is_empty(),
            "持续输出收敛后仍有残留进程：{:?}",
            String::from_utf8_lossy(&leftover.stdout)
        );
    }

    #[test]
    fn system_runner_kills_child_when_output_exceeds_bound_while_running() {
        let _lock = system_runner_test_lock();
        // `yes` 无限输出：累计字节超上限时主线程在运行中立即 kill（不等退出）。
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
