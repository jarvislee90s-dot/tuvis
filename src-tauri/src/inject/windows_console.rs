#![cfg(windows)]
//! Windows ConPTY 注入通道（M9R 执行层重写，M6R–M9R 批次 Task 3）：`AttachConsole`
//! → 打开 `CONIN$` → `WriteConsoleInput` 写键事件。两处 M6 探测实证仍有效（落地照做）：
//! 1. AttachConsole 后 `GetStdHandle` 返回旧控制台陈旧句柄（stdin 为管道时必败）
//!    ——必须以 `CONIN$` 显式打开；
//! 2. `INPUT_RECORD` 必须拍平为 blittable 布局（嵌套结构体在 FFI 封送报
//!    0x8007007A）——本文件自定 20 字节平铺结构指针直传，与 ConIn.ps1 的
//!    C# 平铺完全同构。
//!
//! ## M9R 执行纪律（本文件落实项，证据 `research/refs/phase2-消息注入/`）
//! - **P1-2 进程级互斥**：控制台附加态进程全局唯一，[`CONSOLE_OP`] 串行化
//!   「定位 → 附加 → 写入 → 复位」全程单临界区——公共入口 [`inject_text_spec`] /
//!   [`inject_key_spec`] 各取一次锁；[`resolve_target_until`] 与 [`inject_via`] 为
//!   **无锁内部版**（调用方已持锁），禁止嵌套取锁（std Mutex 不可重入，嵌套即死锁）；
//! - **P1-1 RAII 复位**：[`AttachGuard`] Drop → `FreeConsole` 无条件复位，任何
//!   错误/panic 早退路径都兜底——滞留附加列表的进程在宿主终端窗口关闭时会收到
//!   CTRL_CLOSE_EVENT，本应用不装 SetConsoleCtrlHandler，默认行为是**被系统终止**
//!   （用户关一个收过消息的终端 = 兔维斯 整个应用跟着退出，故复位不可省，计划明文）；
//! - **自适应节流（§8.1）**：按族规格（`super::families`，M6R 探测定案表）分流——
//!   快消费者 80 字符/块（160 事件单次写入）、块间 50ms；慢消费者/长文切背压，
//!   每块后排空目标输入缓冲占用至 ≤ DRAIN_TO(40) 再续写（15ms 轮询）；
//! - **P2-1 真总预算**：正文 / 提交回车 / 122 重试 / 背压轮询共享一个 deadline
//!   （`families::inject_budget_ms`，背压按斜率放宽），每轮循环顶部检查，耗尽即
//!   中文报错（可重试语义）；
//! - **部分写续写（M6R 纪律）**：`WriteConsoleInput` 实写 < 分片长 → 从偏移续写
//!   （续写不睡眠）；122（ERROR_INSUFFICIENT_BUFFER）现语义 = 目标读武装期缓冲
//!   暂满、可重试（M6「消费墙首读预算 13~43 字符」叙事已被 M6R 推翻）→ 100ms
//!   重试同块；错误码仅在 Err 时读取（F7：ok=true 时错误码为噪声）；
//! - **P2-2 键域校验**：域外键在取锁/附加之前快速失败并报错，**不回退文本+回车**；
//! - **Task 4 占用监控 + 判冻回执（§8.1「背压与异常」行 / M6R F1 / D8 裁决：
//!   不自动介入）**：[`paced_write`] 在块写入后 / 背压轮询处 / 122·Ok(0) 重试
//!   睡眠后采样目标输入缓冲占用——`pending>0` 且**相邻采样无下降**（逐样本
//!   口径，质量评审 C1 定案）持续 ≥ `families::OCC_ABNORMAL_MS`(5s) 判冻结
//!   （宿主选择模式：写入成功 TUI 读不到）→ 本轮注入立即 Err，报中文状态回执
//!   [`FREEZE_ERR`]（引导用户点一下终端窗口手动恢复后重试；旧「自动解冻」自愈
//!   方案已撤除——评审/台账已裁决留痕，OccWatch 保留作诊断与错误归因）；
//! - **Task 4 屏读层（CONOUT$）**：[`read_input_tail`] 读输入行尾部（直发滞留
//!   回查与 Task 5 插队草稿确认用），与注入共用 [`CONSOLE_OP`] 单临界区；
//! - **实机验证归属**：分块/预算/背压/续写/占用监控/判冻回执/屏读的实机行为验证
//!   归 Task 12 `#[ignore]`（本任务门禁只锁编译 + 单测 + 既有 FFI 契约测试）。

use std::thread::sleep;
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use windows::core::Error as WinError;
use windows::core::HRESULT;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, FILETIME, GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    AttachConsole, FreeConsole, GetConsoleProcessList, GetConsoleScreenBufferInfo,
    GetNumberOfConsoleInputEvents, ReadConsoleOutputAttribute, ReadConsoleOutputCharacterW,
    WriteConsoleInputW, CONSOLE_SCREEN_BUFFER_INFO, COORD, INPUT_RECORD, KEY_EVENT,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, VkKeyScanW, MAPVK_VK_TO_VSC};

use super::engine::{
    control_records, enter_records, text_records, vk_arrow_records, vt_seq_records, KeyLayout,
    KeyRecordSpec,
};
use super::families::{self, FamilySpec, TuiFamily};

/// 122 重试间隔（§8.1：122 走 100ms 重试同块，受 deadline 约束）
const RETRY_GAP: Duration = Duration::from_millis(100);
/// 背压轮询间隔（§8.1：排空目标输入缓冲的 15ms 轮询步距，受 deadline 约束）
const DRAIN_POLL_GAP: Duration = Duration::from_millis(15);
/// 半成功防重警示后缀（I1，正文判冻回执与回车块错误共用）：前缀内容已进输入行、
/// 提交未完成，盲目重试会重复正文——对齐 macOS tmux「文本已入 pane」先例。
const PARTIAL_WARN: &str = "；正文可能已写入输入行，重试将重复——建议先人工确认终端";

/// 注入超时前缀码句（与写入事实前缀运行时拼接；单码字面量，门禁可识别）。
const INJECT_TIMEOUT_ZERO: &str = "INJECT_TIMEOUT: 注入超时（总预算耗尽），请重试";
/// 已写后的超时（提示先核对终端，不补发）。
const INJECT_TIMEOUT_AFTER_WRITE: &str = "INJECT_TIMEOUT: 注入超时（已写入部分事件），请先核对终端";

/// T7 批量读验发路径的两条「写前截止」报文：完整码句放常量（错误码门禁识别为
/// 已迁移码字面量），与 `ERR_ZERO_WRITE` 前缀在运行时拼接，避免双码前缀字面量。
const DEADLINE_BEFORE_WRITE_ZERO: &str = "INJECT_DEADLINE_EXPIRED: 实际写入前截止已到——零写入";
const DEADLINE_AFTER_PREWRITE_ZERO: &str = "INJECT_DEADLINE_EXPIRED: 写前检查后截止已到——零写入";

/// round 15/17：投递事实前缀与分类统一由 [`crate::inject::delivery_facts`] 提供
/// （跨平台纯函数，含反例单测）。
pub(crate) use crate::inject::delivery_facts::{
    classify_direct_write_error, classify_write_error, ERR_POSSIBLY_DELIVERED, ERR_ZERO_WRITE,
};
/// 判冻状态回执（§8.1/§8.3；D8 裁决：不自动介入——判冻即终止本轮注入，引导
/// 用户在电脑上点一下终端窗口手动恢复，点击即清除选择模式）
const FREEZE_ERR: &str = "目标终端疑似进入选择模式或暂停读取输入（输入积压）。请在电脑上点一下该终端窗口后重试（点击即清除选择模式），或稍后重发";

/// P1-2：进程级注入互斥。控制台「附加态」是进程全局唯一的资源，任何并发注入
/// （多会话同时 flush）都会互踩 attach/detach；此处串行化全部
/// 「定位 → 附加 → 写入 → 复位」临界区。锁纪律：公共入口各取一次锁；
/// `resolve_target_until` / `inject_via` 为无锁内部版，严禁嵌套取锁。
///
/// 最坏持锁时长 ≈ `families::inject_budget_ms`（背压按 45ms/字符斜率放宽，
/// 万字符最高 ≈460s）；等待方的 deadline 在**取锁之后**才起算——排队等待不计入
/// 自身预算，只会排队而不会误报超时。Task 4 落地：`read_input_tail`（屏读层）
/// 与注入共享此临界区（附加态的读侧同样互斥，杜绝读屏与写入互踩附加态/
/// 交错改读同一输入行）。
static CONSOLE_OP: Lazy<std::sync::Mutex<()>> = Lazy::new(|| std::sync::Mutex::new(()));

/// P1-1：附加态 RAII 守卫——构造前调用方已 `AttachConsole` 成功。**正常返回
/// 路径必须显式调用 [`AttachGuard::release`] 并把结果纳入调用结果**；Drop 只
/// 兜底提前返回/panic 的复位（失败记日志/计数并标记附加态不确定，不重试已进入
/// 的同步 FFI）。旧实现把释放结果吞在 Drop 里，调用方可能收到普通成功。
struct AttachGuard<'a> {
    io: &'a dyn ConsoleIo,
    /// 显式复位结果；Some 表示已释放（Drop 不再重复调用）。
    released: Option<Result<(), u32>>,
}

impl<'a> AttachGuard<'a> {
    fn new(io: &'a dyn ConsoleIo) -> Self {
        Self { io, released: None }
    }

    /// 显式复位：把 FreeConsole 结果交给调用方判断（正常返回路径必须调用）。
    /// 失败时记录日志/计数并标记「附加态不确定」；已进入的同步 FFI 不重试。
    fn release(&mut self) -> Result<(), u32> {
        if let Some(result) = self.released {
            return result;
        }
        let result = self.io.free_console();
        self.released = Some(result);
        if let Err(code) = result {
            log::error!("AttachGuard 复位 FreeConsole 失败（0x{code:08X}）→ 附加态不确定");
            self.io.record_release_failure();
            self.io.mark_unsafe_attach_state();
        }
        result
    }
}

impl Drop for AttachGuard<'_> {
    fn drop(&mut self) {
        // 兜底提前返回/panic；正常路径已显式 release，不重复调用。
        if self.released.is_none() {
            let _ = self.release();
        }
    }
}

/// 生产 IO 单例（附加值/屏读路径的 AttachGuard 显式复位用）。
static REAL_CONSOLE_IO: RealConsoleIo = RealConsoleIo;

/// 最终 AttachGuard 复位失败计数（可观测面；生产日志同时记录），测试可清零。
static ATTACH_RELEASE_FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 控制台附加态是否「不确定」：探测复位连续失败或最终 AttachGuard 复位失败后
/// 置位。置位期间目标解析会先做一次恢复释放；恢复失败即拒绝一切新的附加 /
/// 读屏 / 注入——进程全局附加态不明，继续操作不安全。
static ATTACH_STATE_UNCERTAIN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn mark_attach_uncertain() {
    ATTACH_STATE_UNCERTAIN.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn attach_state_is_uncertain() -> bool {
    ATTACH_STATE_UNCERTAIN.load(std::sync::atomic::Ordering::SeqCst)
}

/// 恢复策略：附加态不确定时先做一次显式 FreeConsole；成功即清除标记
/// （进程已不附加任何控制台），失败则拒绝后续操作。属必要清理例外。
fn recover_attach_state(io: &dyn ConsoleIo) -> Result<(), u32> {
    if !io.attach_state_unknown() {
        return Ok(());
    }
    match io.free_console() {
        Ok(()) => {
            io.clear_unsafe_attach_state();
            Ok(())
        }
        Err(code) => Err(code),
    }
}

/// 注入结果统计（跨任务接口契约，Task 4/5 消费）。可见性为 `pub` 仅因
/// `super::e2e_support`（M9R Task 12 实机 E2E 测试支撑面）的 `pub use` re-export
/// 对 `pub(crate)` 项不合法（E0365）——非公开 API 承诺：生产消费方不变（engine /
/// confirm）， crate 内调用一律走 `Injector` 缝与旧薄壳。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InjectStats {
    /// 成功送达的正文字符数（`text.chars().count()`；Ok 即全量送达，不含提交回车）
    pub written: usize,
    /// 本次注入是否走背压节流（§8.1 自适应：慢消费者或长文）
    pub backpressure: bool,
}

/// [`paced_write`] 结果（内部类型，Task 4）：`written` = 实写事件总数（含部分写
/// 续写累计）。判冻不经返回值表达——判冻即 Err 中文状态回执（D8 裁决：不自动
/// 介入；Task 12 E2E 只断言 backpressure，无解冻旗标消费面，字段随之撤除）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PacedOutcome {
    /// 成功写入的事件总数（含部分写续写累计）
    pub written: usize,
}

/// 平铺 KEY_EVENT `INPUT_RECORD`（blittable 20 字节）：EventType u16 + Reserved u16 +
/// bKeyDown i32(BOOL) + wRepeatCount u16 + wVirtualKeyCode u16 + wVirtualScanCode u16 +
/// UnicodeChar u16 + dwControlKeyState u32。
/// M6 教训：windows-rs 的嵌套 union 形态在 FFI 封送报 0x8007007A，必须平铺直传。
#[repr(C)]
struct FlatKeyRecord {
    event_type: u16,
    /// union 对齐填充位（保留 0）
    _reserved: u16,
    /// BOOL
    key_down: i32,
    repeat_count: u16,
    virtual_key_code: u16,
    virtual_scan_code: u16,
    unicode_char: u16,
    control_key_state: u32,
}
const _: () = assert!(std::mem::size_of::<FlatKeyRecord>() == 20);
const _: () = assert!(
    std::mem::size_of::<FlatKeyRecord>() == std::mem::size_of::<INPUT_RECORD>()
        && std::mem::align_of::<FlatKeyRecord>() == std::mem::align_of::<INPUT_RECORD>()
);

impl From<&KeyRecordSpec> for FlatKeyRecord {
    fn from(spec: &KeyRecordSpec) -> Self {
        Self {
            event_type: KEY_EVENT as u16, // 键事件类型 = 1
            _reserved: 0,
            key_down: i32::from(spec.down),
            repeat_count: 1,
            virtual_key_code: spec.vk,
            // M9R：扫描码随规格下发（VK 形态事件必带，B 族 crossterm 以 VK+scan 为准）
            virtual_scan_code: spec.scan,
            unicode_char: spec.ch,
            // T6：修饰位仅在 shift+tab 组合键时置位。该组合的唯一形态是
            // `ch == 0 ∧ vk == VK_TAB`（[`crate::inject::engine::shift_tab_records`]）；
            // 单字符/控制键/方向键记录一律 0，与既有行为逐字节一致。见 SHIFT_PRESSED
            control_key_state: if spec.ch == 0 && spec.vk == 0x09 {
                SHIFT_PRESSED
            } else {
                0
            },
        }
    }
}

/// SHIFT_PRESSED 修饰位（Win32 `dwControlKeyState` 常量；批次丙 T6 shift+tab 用）
const SHIFT_PRESSED: u32 = 0x0010;

/// 真实键位布局（M9R，Windows FFI，供调用点迁移；执行层大重写归 Task 3）。
/// 依据 M6R §8.1 定案：vk = VkKeyScanW(ch) & 0xFF，scan = MapVirtualKeyW(vk)。
pub(crate) struct WinKeyLayout;

impl KeyLayout for WinKeyLayout {
    /// 字符 → 虚拟键码：`'\r'` 直返 VK_RETURN（控制字符的 VkKeyScanW 语义不可靠，
    /// 回车 VK 形态三家统一）；非 ASCII → 0（纯字符流，与现役 ConIn.ps1 口径
    /// 一致）；ASCII → `VkKeyScanW`：返回 i16，-1（不可键入，如部分控制字符）
    /// → 0 走字符流，否则低字节为 VK（高字节为 shift/Ctrl/Alt 修饰位，M9R 事件
    /// 不带修饰态，丢弃）。
    fn vk_of(&self, c: char) -> u16 {
        if c == '\r' {
            return 0x0D; // VK_RETURN
        }
        if !c.is_ascii() {
            return 0;
        }
        // SAFETY: FFI 调用，无特殊前置条件
        let ret = unsafe { VkKeyScanW(c as u16) };
        if ret == -1 {
            0
        } else {
            (ret & 0xFF) as u16
        }
    }

    /// 虚拟键码 → 扫描码（`MAPVK_VK_TO_VSC`；无映射返回 0）。
    fn scan_of(&self, vk: u16) -> u16 {
        // SAFETY: FFI 调用，无特殊前置条件
        unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 }
    }
}

/// 第五轮复审 Important 1/2：截止逻辑的**共享 IO/时钟缝**。生产实现
/// [`RealConsoleIo`] 走真 FFI/`Instant::now`；测试实现用可控时钟 + 调用记录。
/// 两者共用下方的 [`attach_until_with`] / [`read_window_lines_until_with`] /
/// [`resolve_target_until_with`]——测试翻红只能来自生产逻辑被改坏，而不是
/// 「另写一份断言逻辑」假绿。
trait ConsoleIo {
    fn now(&self) -> Instant;
    /// 释放结果显式返回：失败码是「是否需要重试释放」的唯一证据。
    fn free_console(&self) -> Result<(), u32>;
    fn attach_console(&self, pid: u32) -> Result<(), u32>;
    fn screen_info(&self, handle: HANDLE) -> Result<CONSOLE_SCREEN_BUFFER_INFO, u32>;
    fn read_row(&self, handle: HANDLE, start: COORD, buf: &mut [u16]) -> Result<u32, u32>;

    // ===== 附加态故障隔离（第八轮复审 Important 3）=====
    // 生产默认落进程全局；测试实现覆写为**实例内**状态，避免并行用例互相
    // 置位/清零污染（同一 IO 实例内的时序仍由用例自身串行）。
    /// 记录一次最终复位失败（可观测计数）。
    fn record_release_failure(&self) {
        ATTACH_RELEASE_FAILURES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    /// 标记「附加态不确定」。
    fn mark_unsafe_attach_state(&self) {
        mark_attach_uncertain();
    }
    /// 当前是否处于「附加态不确定」。
    fn attach_state_unknown(&self) -> bool {
        attach_state_is_uncertain()
    }
    /// 清除「附加态不确定」（仅在恢复释放成功后调用）。
    fn clear_unsafe_attach_state(&self) {
        ATTACH_STATE_UNCERTAIN.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

struct RealConsoleIo;

impl ConsoleIo for RealConsoleIo {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn free_console(&self) -> Result<(), u32> {
        // SAFETY: FreeConsole 幂等（未附加时也安全，M6 探测实证）
        unsafe { FreeConsole() }.map_err(|e| e.code().0 as u32)
    }
    fn attach_console(&self, pid: u32) -> Result<(), u32> {
        // SAFETY: 无特殊前置条件；失败仅返回错误码，附加态由调用方清理
        if let Err(e) = unsafe { AttachConsole(pid) } {
            log::warn!("AttachConsole(pid={pid}) 失败：0x{:08X}", e.code().0 as u32);
            return Err(e.code().0 as u32);
        }
        Ok(())
    }
    fn screen_info(&self, handle: HANDLE) -> Result<CONSOLE_SCREEN_BUFFER_INFO, u32> {
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        // SAFETY: FFI 调用；info 为本函数栈上缓冲
        unsafe { GetConsoleScreenBufferInfo(handle, &mut info) }
            .map(|_| info)
            .map_err(|e| e.code().0 as u32)
    }
    fn read_row(&self, handle: HANDLE, start: COORD, buf: &mut [u16]) -> Result<u32, u32> {
        let mut read = 0u32;
        // SAFETY: FFI 调用；buf 长度即读取上限
        unsafe { ReadConsoleOutputCharacterW(handle, buf, start, &mut read) }
            .map(|_| read)
            .map_err(|e| e.code().0 as u32)
    }
}

/// 附加结果：成功 / 截止已到（未启动 AttachConsole）/ 附加失败 / 释放失败。
enum AttachOutcome {
    Attached,
    Deadline,
    Failed(u32),
    FreeFailed(u32),
}

/// 附加失败的统一文案（单点构造，避免同一句在多点重复）。
fn attach_failure_message(target: u32, code: u32) -> String {
    format!("AttachConsole(pid={target}) 失败（0x{code:08X}）")
}

fn expired_with(io: &dyn ConsoleIo, deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| io.now() >= d)
}

/// 有时限附加，**统一清理契约**：每次附加尝试只做一次起始 `FreeConsole`；
/// 它成功后、AttachConsole 前检查同一个原始 `Instant`——截止已到就直接返回
/// `Deadline`，**不再做第二次同步释放**（首次已成功且尚未 attach，没有新状态
/// 可清理）。只有起始释放本身失败（明确错误码证据）才重试一次；重试仍失败
/// 则返回 `FreeFailed`，绝不启动 AttachConsole。AttachConsole 失败后进程未
/// 处于附加态，清理由起始那次释放覆盖，不做多余重复调用。
/// 本体探测、祖先探测与最终附加全部走这里。
fn attach_until_with(io: &dyn ConsoleIo, pid: u32, deadline: Option<Instant>) -> AttachOutcome {
    if expired_with(io, deadline) {
        return AttachOutcome::Deadline;
    }
    if let Err(_first_code) = io.free_console() {
        // 明确的释放失败证据（首次错误码）→ 只重试一次；成功则继续，
        // 失败则以重试的错误码放弃本轮附加。连续失败意味着附加态不明，
        // 标记后由后续目标解析先做恢复释放，恢复失败则拒绝新操作。
        if let Err(code) = io.free_console() {
            io.mark_unsafe_attach_state();
            return AttachOutcome::FreeFailed(code);
        }
    }
    if expired_with(io, deadline) {
        return AttachOutcome::Deadline;
    }
    match io.attach_console(pid) {
        Ok(()) => AttachOutcome::Attached,
        Err(code) => AttachOutcome::Failed(code),
    }
}

/// 附加到目标进程控制台（无截止旧缝）：供实机 E2E 探测复用。
#[cfg(test)]
fn attach(pid: u32) -> Result<(), u32> {
    match attach_until_with(&RealConsoleIo, pid, None) {
        AttachOutcome::Attached => Ok(()),
        AttachOutcome::Failed(code) => Err(code),
        AttachOutcome::Deadline => unreachable!("no deadline on this path"),
        AttachOutcome::FreeFailed(_) => unreachable!("no release failure on this path"),
    }
}

/// 严格 PID 注入骨架的**同控制台成员复核**（阻断①的「实际发键验证」落点）：
/// 附加后读 `GetConsoleProcessList`，要求列表含目标 pid 且**不含本进程**（附加后
/// 本进程也会在列表里，值 = 调用方自身，允许）——更关键的是：确认我们读/写的
/// 控制台**确实属于目标进程所在的那个控制台**，而不是意外附加到别处。
/// 语义边界：`GetConsoleProcessList` 返回的是**当前附加控制台**的进程集合；调用方
/// 已在 `attach(pid)` 成功之后才调用，故列表必然含 pid。真正要防的是「pid 是宿主
/// （cmd/conhost）而不是 TUI 本体」——那需要一条**独立于当前附加态**的成员判定，
/// 因此本函数额外接受 `expected_tui_pid` 之外的第二个 pid（宿主 pid）：
/// 若 `session_pid == host_pid`（调用方判定目标是宿主而非 TUI），直接返回 false。
///
/// 生产消费：共享新建在 tracked 路径上**先 attach 再复核**，复核失败即零写入。
pub(crate) fn console_contains_pid(session_pid: u32, host_pid: Option<u32>) -> (bool, Vec<u32>) {
    let mut members = [0u32; 64];
    // SAFETY: FFI 调用；members 为本函数栈上缓冲，长度即容量。
    let count = unsafe { GetConsoleProcessList(&mut members) } as usize;
    let list: Vec<u32> = members[..count.min(members.len())].to_vec();
    let same_as_host =
        host_pid.is_some_and(|host| list.contains(&host) && !list.contains(&session_pid));
    (list.contains(&session_pid) && !same_as_host, list)
}

/// **严格 PID 注入骨架**（共享新建首句，2026-12-09 规格复审阻断①）：只附加
/// `pid` 本体——**不做祖先回退**。语义与 [`inject_via`] 的唯一区别就是
/// [`resolve_target`] 那一层：共享新建的「本请求新窗」在不成立时必须**失败**，
/// 绝不能把首句写进宿主（cmd/conhost）的祖先控制台（那可能是另一个用户窗口）。
/// 附加失败 → 结构化 `INJECT_STRICT_ATTACH_FAILED`，零写入。
///
/// **代际钉住（2026-12-09 二轮复审）**：调用方在入锁前做过的 `confirm_target`
/// 只管到那一刻；等 [`CONSOLE_OP`] 锁期间目标可能退出且 PID 被复用。因此本骨架
/// 在同临界区内：`OpenProcess` 持有候选句柄 → `GetProcessTimes` 比对期望的 OS
/// 创建毫秒并检查未退出 → `AttachConsole` → 成员复核，全程持句柄（防退出后被
/// 复用/句柄回收）；任一环节不符即结构化失败、零写入。
/// **锁纪律同 [`inject_via`]**：调用方须已持 [`CONSOLE_OP`] 锁（本函数无锁内部版）。
fn inject_via_strict<T>(
    pid: u32,
    expected_creation_filetime: u64,
    write: impl FnOnce(HANDLE) -> Result<T, String>,
) -> Result<(T, Result<(), u32>), String> {
    let (mut guard, _process) = attach_strict(pid, expected_creation_filetime)?;
    // SAFETY: FFI 调用；句柄生命周期收敛于本函数（下方无条件 CloseHandle）
    let handle = unsafe { open_conin() }?;
    let result = write(handle);
    // SAFETY: FFI 调用；handle 为本函数刚打开的内核句柄
    unsafe {
        let _ = CloseHandle(handle);
    }
    finish_strict_write(result, &mut guard)
}

fn finish_strict_write<T>(
    result: Result<T, String>,
    guard: &mut AttachGuard<'_>,
) -> Result<(T, Result<(), u32>), String> {
    let release = guard.release();
    result.map(|value| (value, release))
}

/// **严格 PID 屏读骨架**（2026-12-09 复审修正）：与 [`inject_via_strict`] 同一
/// 「只附加目标本体、代际钉住、成员复核、不落祖先」纪律，但打开的是**屏幕缓冲
/// `CONOUT$`**——`CONIN$`（输入缓冲）交给 `GetConsoleScreenBufferInfo` /
/// `ReadConsoleOutputCharacterW` 必读失败。锁纪律同 [`inject_via_strict`]：
/// 调用方须已持 [`CONSOLE_OP`] 锁。
fn read_via_strict<T>(
    pid: u32,
    expected_creation_filetime: u64,
    read: impl FnOnce(HANDLE) -> Result<T, String>,
) -> Result<T, String> {
    let (mut guard, _process) = attach_strict(pid, expected_creation_filetime)?;
    // SAFETY: FFI 调用；句柄生命周期收敛于本函数（下方无条件 CloseHandle）
    let handle = unsafe { open_conout() }?;
    let result = read(handle);
    // SAFETY: FFI 调用；handle 为本函数刚打开的内核句柄
    unsafe {
        let _ = CloseHandle(handle);
    }
    if let Err(code) = guard.release() {
        return Err(format!(
            "{ERR_ZERO_WRITE}INJECT_FREE_CONSOLE_FAILED: 0x{code:08X}"
        ));
    }
    result
}

/// 进程句柄的 RAII 收尾（严格路径**全程持有**：句柄在，PID 即便被系统复用，
/// 本句柄仍绑定原进程，可据其退出态/创建代际拒绝误附加）。
struct ProcessHandle(HANDLE);
impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: FFI 调用；句柄由本结构独占拥有
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// 读取已持有进程句柄的原始 FILETIME 与退出态：`Ok(created)` = 仍在运行
/// 且创建时刻可读；`Err` = 已退出/读不到（不可证）。
fn pinned_creation_filetime(handle: HANDLE) -> Result<u64, String> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: FFI 调用；四个 FILETIME 均为本函数栈上缓冲，handle 由调用方持有
    unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }.map_err(
        |e| {
            format!(
                "INJECT_STRICT_PROCESS_GONE: 读取目标进程时间信息失败（0x{:08X}），进程可能已退出",
                e.code().0 as u32
            )
        },
    )?;
    // exit 非零 = 进程已退出（即便句柄仍可查询）；退出后被复用的 PID 绝不算「同代」
    if exit.dwHighDateTime != 0 || exit.dwLowDateTime != 0 {
        return Err("INJECT_STRICT_PROCESS_GONE: 目标进程已退出，拒绝附加（零写入）".to_string());
    }
    let raw = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    if raw == 0 {
        return Err(
            "INJECT_STRICT_PROCESS_GONE: 目标进程创建时刻不可解析，拒绝附加（零写入）".to_string(),
        );
    }
    Ok(raw)
}

/// 严格附加（注入/屏读共用前缀）：在**同一临界区**内完成
/// `OpenProcess`（持句柄）→ 创建代际比对（原始 FILETIME，调用方已核验的目标代际）
/// → `attach(pid)`（不做祖先回退）→ 附加后成员复核。
///
/// 顺序不可换：句柄先于 `AttachConsole` 打开，保证「核验的那个进程」= 「附加的
/// 那个进程」；等锁期间目标退 + PID 复用 → 句柄指向新进程、代际不符 → 直接
/// 失败，零附加零写入。返回 `(AttachGuard, ProcessHandle)`，读/写全程持有。
/// **锁纪律同 [`inject_via_strict`]**：调用方须已持 [`CONSOLE_OP`] 锁。
fn attach_strict(
    pid: u32,
    expected_creation_filetime: u64,
) -> Result<(AttachGuard<'static>, ProcessHandle), String> {
    // SAFETY: FFI 调用；成功返回本进程拥有的句柄，由 ProcessHandle 兜底 CloseHandle
    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map_err(|e| {
            format!(
                "INJECT_STRICT_PROCESS_GONE: 打开 pid={pid} 失败（0x{:08X}），目标可能已退出",
                e.code().0 as u32
            )
        })?;
    let process = ProcessHandle(process);
    let created = pinned_creation_filetime(process.0)?;
    if created != expected_creation_filetime {
        return Err(format!(
            "INJECT_STRICT_GENERATION_MISMATCH: pid={pid} 的创建代际 {created} ≠ 已核验目标 {expected_creation_filetime}（等锁期间目标已退出且 PID 被复用），拒绝附加（零写入）"
        ));
    }
    recover_attach_state(&REAL_CONSOLE_IO)
        .map_err(|code| format!("INJECT_FREE_CONSOLE_FAILED: 0x{code:08X}"))?;
    match attach_until_with(&REAL_CONSOLE_IO, pid, None) {
        AttachOutcome::Attached => {}
        AttachOutcome::Deadline => return Err("INJECT_DEADLINE_EXPIRED".into()),
        AttachOutcome::FreeFailed(code) => return Err(format!("INJECT_FREE_CONSOLE_FAILED: 0x{code:08X}")),
        AttachOutcome::Failed(code) => return Err(format!("INJECT_STRICT_ATTACH_FAILED: 附加 pid={pid} 的控制台失败（0x{code:08X}）；严格派发不做祖先回退")),
    }
    let guard = AttachGuard::new(&REAL_CONSOLE_IO);
    // 附加后成员复核：当前控制台必须含目标 pid（attach 成功已保证，这里是显式
    // 证据落点——附加态被并发抢走/pid 已换代时列表会缺目标，宁可失败不操作）。
    let (member_ok, members) = console_contains_pid(pid, None);
    if !member_ok {
        return Err(format!(
            "INJECT_STRICT_CONSOLE_MISMATCH: 附加后的控制台成员不含 pid={pid}（成员：{members:?}），拒绝操作"
        ));
    }
    // 附加后再次确认进程未退出（成员复核与附加之间仍有窗口）
    let created_after = pinned_creation_filetime(process.0)?;
    if created_after != expected_creation_filetime {
        return Err(format!(
            "INJECT_STRICT_GENERATION_MISMATCH: 附加后 pid={pid} 的创建代际 {created_after} ≠ 已核验目标 {expected_creation_filetime}，拒绝操作（零写入）"
        ));
    }
    Ok((guard, process))
}

/// 打开目标控制台输入缓冲（`CONIN$`）。M6 修正：不能用 `GetStdHandle`
/// （附加后返回旧控制台陈旧句柄，stdin 为管道时必败）。
/// 需要读+写权（WriteConsoleInput 要求）；共享读写以兼容目标进程自身访问。
///
/// # SAFETY
/// FFI 调用：成功句柄由调用方负责 `CloseHandle` 收尾。
unsafe fn open_conin() -> Result<HANDLE, String> {
    CreateFileW(
        windows::core::w!("CONIN$"),
        GENERIC_READ.0 | GENERIC_WRITE.0,
        FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0),
        None,
        OPEN_EXISTING,
        FILE_FLAGS_AND_ATTRIBUTES(0),
        None,
    )
    .map_err(|e| format!("打开 CONIN$ 失败（0x{:08X}）", e.code().0 as u32))
}

/// 打开目标控制台屏幕缓冲（`CONOUT$`，读+写权，Task 4 屏读层）。读权供
/// `ReadConsoleOutputCharacterW`；共享读写以兼容目标进程自身访问。
///
/// # SAFETY
/// FFI 调用：成功句柄由调用方负责 `CloseHandle` 收尾；须处于目标控制台附加态。
unsafe fn open_conout() -> Result<HANDLE, String> {
    CreateFileW(
        windows::core::w!("CONOUT$"),
        GENERIC_READ.0 | GENERIC_WRITE.0,
        FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0),
        None,
        OPEN_EXISTING,
        FILE_FLAGS_AND_ATTRIBUTES(0),
        None,
    )
    .map_err(|e| format!("打开 CONOUT$ 失败（0x{:08X}）", e.code().0 as u32))
}

/// 单片写入：平铺结构切片按 `INPUT_RECORD` 同构布局指针直传（上方编译期断言锁定
/// 尺寸/对齐一致；windows-rs `WriteConsoleInputW` 内部对切片指针仅 transmute 直通，
/// 无嵌套封马 → 不踩 0x8007007A）。返回 windows Error 以便按错误码分流
/// （122 = 目标读武装期缓冲暂满，可重试）。**返回实写事件数**（M6R 纪律：
/// 实写 < 分片长时调用方从偏移续写）。
///
/// # SAFETY
/// FFI 调用：`handle` 须为有效 CONIN$ 句柄；切片生命周期覆盖调用全程。
unsafe fn write_chunk(handle: HANDLE, chunk: &[FlatKeyRecord]) -> Result<u32, WinError> {
    let records = std::slice::from_raw_parts(chunk.as_ptr() as *const INPUT_RECORD, chunk.len());
    let mut written = 0u32;
    WriteConsoleInputW(handle, records, &mut written).map(|_| written)
}

/// 122 判定：ERROR_INSUFFICIENT_BUFFER(122)（HRESULT 形态 0x8007007A）。
/// 仅在 `write_chunk` 返回 Err 时读错误码（M6R F7：ok=true 时错误码为噪声）。
fn is_insufficient_buffer(e: &WinError) -> bool {
    e.code() == HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0)
}

/// 查询目标输入缓冲占用（未消费事件数）。背压排空（Task 3）与占用监控判冻
/// （Task 4）共用同一查询；两者语义分离：`families::DRAIN_TO` 是背压回落阈值
/// （写停到占用 ≤40 续写，量「落到多少续写」），`families::OCC_ABNORMAL_MS` 是
/// 判冻窗口时长（pending>0 且逐样本无下降持续 ≥5s 才判异常，量「停多久」），
/// 互不复用。
fn query_pending(handle: HANDLE) -> Result<u32, String> {
    let mut pending = 0u32;
    // SAFETY: FFI 调用；handle 为本调用链刚打开的有效 CONIN$ 句柄
    unsafe { GetNumberOfConsoleInputEvents(handle, &mut pending) }.map_err(|e| {
        format!(
            "GetNumberOfConsoleInputEvents 失败（0x{:08X}）",
            e.code().0 as u32
        )
    })?;
    Ok(pending)
}

/// 占用监控判冻窗口（Task 4，§8.1「背压与异常」行）：**判冻条件 = pending>0
/// 且相邻两次采样无下降，连续 ≥ `families::OCC_ABNORMAL_MS`(5s)**——与**上一
/// 采样点**比（逐样本口径，质量评审 C1 定案；旧「历史最低水位基线」口径在背压
/// 锯齿稳态下基线 ratchet 到谷底、pending 永不跌破 → 例行误判冻结，已废弃）。
/// 任何逐样本下降（哪怕 1 事件）= 消费者在消费 → 重置窗口（背压 drain 的 15ms
/// 轮询逐拍下降 → 窗口永不满 5s，健康/慢消费者均不误报）；冻结/选择模式 pending
/// 恒定才累计到阈值触发；`pending == 0` → 完全重置。与 `families::DRAIN_TO`
/// （Task 3 既有背压回落阈值）语义分离，见 [`query_pending`] 注。
struct OccWatch {
    /// 上一采样点占用（逐样本比较基准；每拍更新为当前值）
    last: u32,
    /// pending>0 且无逐样本下降的连续起点（None = 窗口未开/已重置）
    since: Option<Instant>,
}

impl OccWatch {
    fn new() -> Self {
        Self {
            last: 0,
            since: None,
        }
    }

    /// 用既有查询结果推进判冻窗口（[`drain_to`] 轮询处复用同一 pending，
    /// 不重复查询）。判冻触发 → 直接 Err 中文状态回执（[`FREEZE_ERR`]，D8 裁决：
    /// 不自动介入——OccWatch 保留作诊断与错误归因，判冻回执即其产出）。
    fn observe(&mut self, pending: u32) -> Result<(), String> {
        if pending == 0 {
            // 完全重置：无积压（since 与 last 双清）
            self.last = 0;
            self.since = None;
            return Ok(());
        }
        let prev = self.last;
        self.last = pending; // last 恒为上一采样点（逐样本口径，见结构体 doc）
        match self.since {
            None => {
                self.since = Some(Instant::now());
            }
            Some(t0) => {
                if pending < prev {
                    // 逐样本下降 = 消费者存活（哪怕只降 1 事件）→ 重置窗口。
                    // 等待期内无注入 → pending 单调不增，两次采样间的下降量
                    // 即该间隔内的真实消费量——不存在「假下降」。
                    self.since = Some(Instant::now());
                } else if t0.elapsed().as_millis() as u64 >= families::OCC_ABNORMAL_MS {
                    // 判冻（§8.1）：pending>0 且逐样本无下降持续 ≥5s → 本轮注入
                    // 立即终止（D8 裁决：不自动介入）。I1/N1（Task 4 复检）：回执
                    // 在此保持**裸** FREEZE_ERR——防重警示（PARTIAL_WARN）由调用点
                    // 按路径拼接（正文有正文、键路径无正文），源头拼接会让回车路径
                    // 双重警示
                    return Err(FREEZE_ERR.to_string());
                }
            }
        }
        Ok(())
    }

    /// 采样一次占用并推进判冻窗口（块写入后 / 122·Ok(0) 重试睡眠后的独立查询点；
    /// 纯查询不睡眠，不改变既有块间节奏）。
    fn sample(&mut self, handle: HANDLE) -> Result<(), String> {
        let pending = query_pending(handle)?;
        self.observe(pending)
    }
}

fn console_write_failure(error: &WinError) -> String {
    format!("WriteConsoleInput 失败（0x{:08X}）", error.code().0 as u32)
}

/// 背压排空（§8.1）：轮询目标输入缓冲占用直至 ≤ `families::DRAIN_TO`(40) 再继续；
/// 15ms 步距（[`DRAIN_POLL_GAP`]），同样受 `deadline` 约束（P2-1 真总预算）。
/// Task 4：每次轮询顺带喂 [`OccWatch`] 判冻监控（复用同一次占用查询，无额外
/// 系统调用；判冻触发即 Err 中文状态回执终止本轮——回执语义，非节奏改变）。
fn drain_to(handle: HANDLE, deadline: Instant, watch: &mut OccWatch) -> Result<(), String> {
    loop {
        let pending = query_pending(handle)?;
        watch.observe(pending)?;
        if pending <= families::DRAIN_TO {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("INJECT_TIMEOUT: 注入超时（总预算耗尽），请重试".into());
        }
        sleep(DRAIN_POLL_GAP);
    }
}

/// 分片写入主循环（M9R §8.1 配方，取代旧 M6 消费墙保守实现）：
/// - 每块 `families::CHUNK_CHARS * 2` 事件（80 字符 = 160 事件单次写入单元）；
/// - **每轮循环顶部查 deadline**（P2-1 真总预算：写入/回车/122 重试/背压轮询共享）
///   耗尽 → `Err("INJECT_TIMEOUT: 注入超时（总预算耗尽），请重试")`；
/// - M6R 纪律：实写 < 分片长 → **从偏移续写**（续写不睡眠）；`Ok(0)` 不应发生
///   （防御），按 122 同款可重试处理；
/// - Err(122) → 100ms 重试同块（受 deadline）；其他错误 → 带错误码中文错误；
/// - 非背压：块间 `families::CHUNK_GAP_MS`(50ms)；背压：每块后 [`drain_to`]；
/// - Task 4 占用监控：每块写入后 / 背压轮询处（[`drain_to`] 内复用查询）/
///   122·Ok(0) 重试睡眠后采样输入缓冲占用（[`OccWatch`]）——判冻触发 →
///   Err 中文状态回执（[`FREEZE_ERR`]；D8 裁决：不自动介入）。采样为纯查询
///   不睡眠，不改变既有块间节奏。
///
/// 返回 [`PacedOutcome`]（实写事件总数）。
fn paced_write(
    handle: HANDLE,
    records: &[KeyRecordSpec],
    backpressure: bool,
    deadline: Instant,
) -> Result<PacedOutcome, String> {
    paced_write_tracked(
        handle,
        records,
        backpressure,
        deadline,
        &std::cell::Cell::new(false),
        &|| Ok(()),
    )
}

/// round 14：带**重试前复查**的分块写入。`pre_write` 在**每次可能成为首次写入
/// 的尝试之前**执行：进入循环时（首写）以及任何「尚未实写事件」的重试
/// （Ok(0) / 122 缓冲满）之前，都重新校验（如目标 spool）。一旦已有事件实写
/// （`sent > 0` / `attempted`），不再复查后续分片——避免半写入时中途放弃。
fn paced_write_checked(
    handle: HANDLE,
    records: &[KeyRecordSpec],
    backpressure: bool,
    deadline: Instant,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<PacedOutcome, String> {
    paced_write_guarded(handle, records, backpressure, deadline, pre_write, None)
}

fn paced_write_guarded(
    handle: HANDLE,
    records: &[KeyRecordSpec],
    backpressure: bool,
    deadline: Instant,
    pre_write: &dyn Fn() -> Result<(), String>,
    before_first_write: Option<&dyn Fn() -> Result<(), String>>,
) -> Result<PacedOutcome, String> {
    let mut sent = 0usize;
    let chunk_events = families::CHUNK_CHARS * 2;
    let mut watch = OccWatch::new();
    while sent < records.len() {
        if Instant::now() >= deadline {
            return Err(if sent == 0 {
                format!("{ERR_ZERO_WRITE}{INJECT_TIMEOUT_ZERO}")
            } else {
                format!("{ERR_POSSIBLY_DELIVERED}{INJECT_TIMEOUT_AFTER_WRITE}")
            });
        }
        // 【P1】**每块前**都执行 pre_write（首块与中间块同样受代际/Clear 约束）；
        // 零写分类只在尚未实写时使用（已写块后的拒绝不降级）。
        if let Err(error) = pre_write() {
            return Err(if sent == 0 {
                format!("{ERR_ZERO_WRITE}{error}")
            } else {
                format!("{ERR_POSSIBLY_DELIVERED}{error}")
            });
        }
        // pre_write 含文件 I/O，返回后必须按**同一个有效截止**再检查一次。
        if Instant::now() >= deadline {
            return Err(if sent == 0 {
                format!("{ERR_ZERO_WRITE}{INJECT_TIMEOUT_ZERO}")
            } else {
                format!("{ERR_POSSIBLY_DELIVERED}{INJECT_TIMEOUT_ZERO}")
            });
        }
        let end = (sent + chunk_events).min(records.len());
        let chunk: Vec<FlatKeyRecord> =
            records[sent..end].iter().map(FlatKeyRecord::from).collect();
        // 尚未写入任何回车事件时，每次重试都重新确认目标；部分写后只续余事件。
        if sent == 0 {
            if let Some(check) = before_first_write {
                check()?;
                if Instant::now() >= deadline {
                    return Err(format!("{ERR_ZERO_WRITE}{INJECT_TIMEOUT_ZERO}"));
                }
            }
        }
        match unsafe { write_chunk(handle, &chunk) } {
            Ok(written) if written as usize >= chunk.len() => {
                sent = end;
                if backpressure {
                    // round 16：写后 drain 失败同样可能是「已写后失败」→ 必须分类。
                    drain_to(handle, deadline, &mut watch)
                        .map_err(|e| classify_write_error(sent, e))?;
                } else {
                    if sent < records.len() {
                        sleep(Duration::from_millis(families::CHUNK_GAP_MS));
                    }
                    watch
                        .sample(handle)
                        .map_err(|e| classify_write_error(sent, e))?;
                }
            }
            Ok(written) => {
                if written == 0 {
                    // 未写入任何事件 → 视为「仍为零写」，下轮循环会再复查。
                    // round 17：采样失败按**累计** sent 分类（不抹掉先前已写）。
                    sleep(RETRY_GAP);
                    watch
                        .sample(handle)
                        .map_err(|e| classify_write_error(sent, e))?;
                } else {
                    sent += written as usize;
                }
            }
            Err(e) if is_insufficient_buffer(&e) => {
                // 缓冲满 = 本次零写；采样失败仍按**累计** sent 分类。
                sleep(RETRY_GAP);
                watch
                    .sample(handle)
                    .map_err(|e| classify_write_error(sent, e))?;
            }
            Err(e) => {
                let msg = console_write_failure(&e);
                let msg = if sent > 0 {
                    format!("{msg}{PARTIAL_WARN}")
                } else {
                    msg
                };
                // round 17：非 122 的直接错误无法证明本次未写入 → 保守 possibly delivered。
                return Err(classify_direct_write_error(sent, false, msg));
            }
        }
    }
    Ok(PacedOutcome { written: sent })
}

fn paced_write_tracked(
    handle: HANDLE,
    records: &[KeyRecordSpec],
    backpressure: bool,
    deadline: Instant,
    written_or_unknown: &std::cell::Cell<bool>,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<PacedOutcome, String> {
    let chunk_events = families::CHUNK_CHARS * 2; // 80 字符 = 160 事件（§8.1）
    let mut sent = 0usize; // 已实写事件数（部分写续写的游标）
    let mut watch = OccWatch::new();
    while sent < records.len() {
        // P2-1：真总预算检查（写入/重试/轮询全走这里，一处收口）
        if Instant::now() >= deadline {
            return Err(classify_write_error(
                sent,
                "INJECT_TIMEOUT: 注入超时（总预算耗尽），请重试".to_string(),
            ));
        }
        // 【P1】**每块写入前**都复查（不再只在首写前）：中间 chunk 之间也可能有
        // Clear/代际变化。pre_write 只读目录/内存，代价可忽略；已写过的块不回滚。
        pre_write()?;
        let end = (sent + chunk_events).min(records.len());
        let chunk: Vec<FlatKeyRecord> =
            records[sent..end].iter().map(FlatKeyRecord::from).collect();
        // **不在此处置位写入事实**：调用过 FFI ≠ 已写。Ok(0)/122 是明确零写；
        // 只有真写（>0）或未知的非 122 直接错误才推进「可能已写」。
        match unsafe { write_chunk(handle, &chunk) } {
            Ok(written) if written as usize >= chunk.len() => {
                written_or_unknown.set(true);
                sent = end;
                if backpressure {
                    // 背压：每块后排空目标输入缓冲至阈值再继续（含末块，§8.1）——
                    // 轮询处同步喂判冻监控（复用查询）。round 16：写后失败须分类。
                    drain_to(handle, deadline, &mut watch)
                        .map_err(|e| classify_write_error(sent, e))?;
                } else {
                    if sent < records.len() {
                        // 非背压：块间短睡眠，给目标 TUI 留输入缓冲消费窗口
                        sleep(Duration::from_millis(families::CHUNK_GAP_MS));
                    }
                    // 每块写入后采样判冻（Task 4，§8.1；含末块，纯查询不睡眠）
                    watch
                        .sample(handle)
                        .map_err(|e| classify_write_error(sent, e))?;
                }
            }
            Ok(written) => {
                if written == 0 {
                    // Ok(0) 不应发生（防御）：按 122 同款 100ms 重试同块，睡后采样。
                    // round 17：按累计 sent 分类（本次 Ok(0) 不抹掉先前已写）。
                    sleep(RETRY_GAP);
                    watch
                        .sample(handle)
                        .map_err(|e| classify_write_error(sent, e))?;
                } else {
                    // M6R 纪律：实写 < 分片长，从偏移续写（续写不睡眠）
                    written_or_unknown.set(true);
                    sent += written as usize;
                }
            }
            Err(e) if is_insufficient_buffer(&e) => {
                // 122 现语义（M6R 推翻消费墙）：目标读武装期缓冲暂满，可重试——
                // 100ms 后重试同块（§8.1）；deadline 由循环顶部统一把守；
                // 睡后采样判冻（Task 4：重试等待期同步监控消费进展）
                sleep(RETRY_GAP);
                watch
                    .sample(handle)
                    .map_err(|e| classify_write_error(sent, e))?;
            }
            Err(e) => {
                // 非 122 的直接错误无法证明未写入 → 保守推进「可能已写」。
                written_or_unknown.set(true);
                let msg = console_write_failure(&e);
                return Err(classify_direct_write_error(sent, false, msg));
            }
        }
    }
    Ok(PacedOutcome { written: sent })
}

/// **控制台临界区骨架**（T7 抽重：`inject_via` / `read_via` / [`read_verify_send_via`]
/// 共用）：锁外前置检查 → resolve_target → attach → [`AttachGuard`] → 打开句柄 →
/// 闭包 → CloseHandle → guard Drop 复位。三个入口只提供「打开哪个句柄 + 闭包」，
/// 杜绝锁/附加/guard 样板被逐字复制（自然漂移风险）。
/// **锁纪律**：`with_lock=true` 时本函数取锁（公共入口）；`false` 时调用方已持锁，
/// 严禁嵌套取锁（std Mutex 不可重入）。
/// T6/T7 合流后版本：保留 T6 的显式 release 语义（写入结果与复位故障分离），
/// 截止贯穿目标解析/附加/闭包；`with_lock=false` 时调用方已持锁（严禁嵌套取锁）。
fn with_console<T>(
    pid: u32,
    with_lock: bool,
    deadline: Option<Instant>,
    open: unsafe fn() -> Result<HANDLE, String>,
    op: impl FnOnce(HANDLE) -> Result<T, String>,
) -> Result<(T, Option<u32>), String> {
    let _lock = if with_lock {
        Some(console_lock_deadline(deadline)?)
    } else {
        None
    };
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    let target = resolve_target_until(pid, deadline)?;
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    match attach_until_with(&REAL_CONSOLE_IO, target, deadline) {
        AttachOutcome::Attached => {}
        AttachOutcome::Deadline => return Err("INJECT_DEADLINE_EXPIRED".into()),
        AttachOutcome::Failed(code) => return Err(attach_failure_message(target, code)),
        AttachOutcome::FreeFailed(code) => {
            return Err(format!(
                "INJECT_FREE_CONSOLE_FAILED: 起始控制台释放连续失败（0x{code:08X}），附加态不确定"
            ));
        }
    }
    let mut guard = AttachGuard::new(&REAL_CONSOLE_IO);
    // SAFETY: FFI 调用；句柄生命周期收敛于本函数（下方无条件 CloseHandle）。
    // 打开失败走 guard Drop 兜底复位。
    let handle = unsafe { open() }?;
    let result = op(handle);
    // SAFETY: FFI 调用；handle 为本函数刚打开的内核句柄
    unsafe {
        let _ = CloseHandle(handle);
    }
    // 正常返回路径显式复位；复位失败**单独**返回给调用方，写入结果原样保留。
    let release_failure = match guard.release() {
        Ok(()) => None,
        Err(code) => {
            log::error!("注入后控制台复位失败（0x{code:08X}）→ 写入事实保留，复位故障单独上报");
            Some(code)
        }
    };
    result.map(|value| (value, release_failure))
    // _lock（若有）在此释放
}

/// 对 pid 完整注入一条写入闭包（M9R 重写，取代旧 records 直传版）。
/// **锁纪律：调用方须已持 [`CONSOLE_OP`] 锁**（本函数为无锁内部版，doc 即契约：
/// 公共入口各取一次锁、全程单临界区；本函数与 [`resolve_target_until`] 都不再取锁，
/// 杜绝 std Mutex 不可重入导致的嵌套死锁）。
/// 流程：resolve_target_until（锁内探测附加+祖先回退，每步失败即 FreeConsole 复位）
/// → attach(target) → [`AttachGuard`] → open_conin → 写入闭包 → CloseHandle
/// → guard Drop 复位。闭包在 guard 作用域内执行、不早退出；任何错误/panic
/// 路径由 guard Drop 兜底复位（P1-1，CTRL_CLOSE_EVENT 防连带终止）。
/// 泛型 `T`（Task 4 引入）：闭包可携带结果出临界区（现调用方 `T = ()`，泛型
/// 保留以不动注入链结构）。
/// `inject_via` 的**结构化结果**（第八轮复审 Important 1）：写入事实与复位
/// 结果分离，不压成单一 `Err`。
///
/// - `Err(_)`：未附加/未写入或写入失败（写入事实为失败）；
/// - `Ok((value, None))`：写入成功、复位正常；
/// - `Ok((value, Some(code)))`：**写入成功、复位失败**——调用方必须保留
///   派发/提交/防重语义，单独上报复位故障（不得当作未发送失败）。
fn inject_via<T>(
    pid: u32,
    write: impl FnOnce(HANDLE) -> Result<T, String>,
) -> Result<(T, Option<u32>), String> {
    inject_via_checked(pid, &|| Ok(()), write)
}

/// round 13：**目标核验完成、首次写入之前**执行一次只读检查（如目标 spool 复查）。
/// 检查在 `open_conin` 成功之后、`write` 调用之前运行——此时控制台锁已取得、
/// 目标已 attach 并核验，任何「等待锁/附加」窗口都不再位于检查之后。
/// 检查不得获取 DB 或会话锁（调用方已持有会话读锁；DB 锁序禁止反序）。
/// 写入与复位结果分离语义同 [`inject_via`]（T6 第八轮复审 Important 1）。
fn inject_via_checked<T>(
    pid: u32,
    pre_write: &dyn Fn() -> Result<(), String>,
    write: impl FnOnce(HANDLE) -> Result<T, String>,
) -> Result<(T, Option<u32>), String> {
    let target = resolve_target_until(pid, None)?;
    match attach_until_with(&REAL_CONSOLE_IO, target, None) {
        AttachOutcome::Attached => {}
        AttachOutcome::Failed(code) => return Err(attach_failure_message(target, code)),
        AttachOutcome::Deadline => unreachable!("no deadline on this path"),
        AttachOutcome::FreeFailed(code) => {
            return Err(format!(
                "INJECT_FREE_CONSOLE_FAILED: 起始控制台释放连续失败（0x{code:08X}），附加态不确定"
            ));
        }
    }
    let mut guard = AttachGuard::new(&REAL_CONSOLE_IO);
    // SAFETY: FFI 调用；句柄生命周期收敛于本函数（下方无条件 CloseHandle）
    let handle = unsafe { open_conin() }?;
    if let Err(error) = pre_write() {
        // SAFETY: 句柄为本函数刚打开的内核句柄
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Err(error);
    }
    let result = write(handle);
    // SAFETY: FFI 调用；handle 为本函数刚打开的内核句柄
    unsafe {
        let _ = CloseHandle(handle);
    }
    // 正常返回路径显式复位；复位失败**单独**返回给调用方，写入结果原样保留。
    let release_failure = match guard.release() {
        Ok(()) => None,
        Err(code) => {
            log::error!("注入后控制台复位失败（0x{code:08X}）→ 写入事实保留，复位故障单独上报");
            Some(code)
        }
    };
    result.map(|value| (value, release_failure))
}

/// CONOUT$ 屏读的临界区骨架（[`inject_via`] 的读侧同款）：锁 → [`resolve_target_until`]
/// → attach → [`AttachGuard`] → `open_conout` → 读闭包 → CloseHandle → Drop 复位。
/// [`read_input_tail`] 与 [`read_screen_window`] 共用——读侧同样独占附加态
/// （Task 4），两处各写一遍即锁纪律漂移面。
fn read_via<T>(pid: u32, read: impl FnOnce(HANDLE) -> Result<T, String>) -> Result<T, String> {
    read_via_until(pid, read, None)
}

/// 带调用方绝对截止的读侧临界区（scoped review Important 2）：锁等待复用
/// [`console_lock_deadline`]，目标解析 / 附加 / 逐行读取全部共用同一个
/// `deadline`；接受帧前再检查一次，超窗帧保守 Err（端点如实降级未核验），
/// 不后台继续读或写。
fn read_via_until<T>(
    pid: u32,
    read: impl FnOnce(HANDLE) -> Result<T, String>,
    deadline: Option<Instant>,
) -> Result<T, String> {
    let _lock = console_lock_deadline(deadline)?;
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    // 第四轮复审 Important 1：原始绝对截止贯穿目标解析——快照前后 / 每次祖先
    // 探测前 / FreeConsole 与新 attach 之间都检查，超窗即停止，不启动新 FFI。
    let target = resolve_target_until(pid, deadline)?;
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    match attach_until_with(&REAL_CONSOLE_IO, target, deadline) {
        AttachOutcome::Attached => {}
        AttachOutcome::Deadline => return Err("INJECT_DEADLINE_EXPIRED".into()),
        AttachOutcome::Failed(code) => return Err(attach_failure_message(target, code)),
        AttachOutcome::FreeFailed(code) => {
            return Err(format!(
                "INJECT_FREE_CONSOLE_FAILED: 起始控制台释放连续失败（0x{code:08X}），附加态不确定"
            ));
        }
    }
    let mut guard = AttachGuard::new(&REAL_CONSOLE_IO);
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    // SAFETY: FFI 调用；句柄生命周期收敛于本函数（下方无条件 CloseHandle）
    let handle = unsafe { open_conout() }?;
    let result = read(handle);
    // 接受帧前再检查同一个绝对截止：超窗读到的行不得成为有效判据。
    let result = match deadline {
        Some(d) if Instant::now() >= d => Err("INJECT_DEADLINE_EXPIRED".into()),
        _ => result,
    };
    // SAFETY: FFI 调用；handle 为本函数刚打开的内核句柄
    unsafe {
        let _ = CloseHandle(handle);
    }
    // 第七轮复审 Important 1：读侧复位失败时本次读数不可信，保守返回错误；
    // 读本身失败则保留原错误（清理失败已记录并标记不确定态）。
    match guard.release() {
        Ok(()) => result,
        Err(code) => match result {
            Ok(_) => Err(format!(
                "INJECT_ATTACH_RELEASE_FAILED: 屏读完成但终端控制台复位失败（0x{code:08X}），本次读数不可信——请稍后重试或人工核对终端"
            )),
            Err(error) => {
                log::error!("屏读后控制台复位失败（0x{code:08X}），保留原始结果：{error}");
                Err(error)
            }
        },
    }
    // _lock 在此释放
}

/// 模式回读专用：端点传入的绝对截止经线程局部传到本函数，锁 / attach /
/// 逐行读取与接受帧前检查共用同一个 Instant（不重新计算）。
pub(crate) fn read_screen_window_until(pid: u32, deadline: Instant) -> Result<Vec<String>, String> {
    // 第三轮复审 Important 1：把**原始** Instant 传进逐行读取——句柄打开后、
    // 每次 FFI 前后都检查；超窗不再启动下一行。
    read_via_until(
        pid,
        |handle| read_window_lines_until(handle, Some(deadline)),
        Some(deadline),
    )
}

// 当前线程的模式回读绝对截止（端点通过 RAII 作用域设置，整条读屏链共用）。
thread_local! {
    static READBACK_DEADLINE: std::cell::RefCell<Option<Instant>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn readback_deadline() -> Option<Instant> {
    READBACK_DEADLINE.with(|slot| *slot.borrow())
}

/// RAII：在作用域内把端点传入的**原始** Instant 暴露给生产屏读缝；
/// 不重新计算、不缩短也不延长（macOS 同形态）。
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

/// 【Critical 5 / T7】**同一次 `CONSOLE_OP` 锁 + 同一 attach 内的读→验→发**。
///
/// 旧路径 `read_screen_window`（自取锁、读后释放）→ 调用方校验 →
/// `inject_key_spec_deadline`（再取锁、再 attach）之间用户可手动移焦/切勾，
/// space 落到错误行。这里把读屏、逐项重验、写键全部放在同一临界区：
/// 1. `CONOUT$` 读当前可见窗口；
/// 2. `verify(&screen)` —— 前置条件逐项重验，Err 立即返回（**零键**）；
/// 3. 仅验过后打开 `CONIN$` 写键事件。
///
/// 句柄/守卫由 [`with_console`] 统一收尾（同一 attach + 同一锁全程持有，
/// CONOUT$/CONIN$ 两个句柄生命周期在闭包内显式收口）。`verify` 的 Err 文案即
/// 漂移原因，调用方按 StageAbort::screen 语义回报，不补发空格。
///
/// 测试缝：`verify` 是一等参数，纯函数级注入「漂移屏」即可断言零写入——
/// 无需真控制台（macOS 门禁也跑得到同一内核 [`read_verify_send_core`]）。
/// 单锁单附加临界区内的读→验→发**操作体**（`conout` 句柄由 [`with_console`] 打开，
/// 全部三个回调都在同一 attach + 锁作用域内执行；send 回调内自开自关 CONIN$）。
/// 【复审 Important 4】门控键的纯写入结果（区分「确定未写」与「可能已写」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GatedWriteOutcome {
    /// 全部事件写入成功
    Written,
    /// 确定零写入（Ok(0) / 122）——可安全重试（但需重新读屏重验）
    NotWritten,
    /// 部分写入或底层失败——写事实未知，绝不再补发
    MayHaveWritten,
    /// 【复审第三轮 I1】实际 FFI 写入前绝对截止已过——确定零写，原因独立于普通零写
    DeadlineExpired,
}

/// 把单次 `WriteConsoleInput` 的返回值归一为 [`GatedWriteOutcome`]（纯函数，单测可驱动）。
pub(crate) fn classify_gated_write(
    written: u32,
    expected: usize,
    err: Option<u32>,
) -> GatedWriteOutcome {
    if let Some(code) = err {
        // 【复审第二轮 Important 1】windows-rs 的 `e.code().0` 是 HRESULT（0x8007007A），
        // 必须用与 `is_insufficient_buffer` 同源的 HRESULT 判据，不能比较裸 122。
        if code == HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0).0 as u32 {
            return GatedWriteOutcome::NotWritten;
        }
        return GatedWriteOutcome::MayHaveWritten;
    }
    match written as usize {
        0 => GatedWriteOutcome::NotWritten,
        n if n == expected => GatedWriteOutcome::Written,
        _ => GatedWriteOutcome::MayHaveWritten,
    }
}

/// 【复审 Important 4】可替换读写端的读→验→发编排（平台无关，Windows/测试共用）。
/// `read`/`write` 由调用方提供；`write` 返回的写事实决定错误文案，绝不自动重试。
pub(crate) fn read_verify_send_orchestration<R, W>(
    read: R,
    verify: &dyn Fn(&[String]) -> Result<(), String>,
    write: W,
) -> Result<GatedWriteOutcome, String>
where
    R: FnOnce() -> Result<Vec<String>, String>,
    W: FnOnce() -> GatedWriteOutcome,
{
    let screen = read()?;
    verify(&screen)?;
    Ok(write())
}

/// 【复审第二轮 Important 1】实际写键前的绝对截止判定（纯函数，单测可驱动）。
pub(crate) fn gated_write_before_deadline(
    now: Instant,
    deadline: Instant,
    write: impl FnOnce() -> GatedWriteOutcome,
) -> GatedWriteOutcome {
    if now >= deadline {
        GatedWriteOutcome::DeadlineExpired
    } else {
        write()
    }
}

fn read_verify_send_op(
    conout: HANDLE,
    records: &[KeyRecordSpec],
    deadline: std::time::Instant,
    verify: &dyn Fn(&[String]) -> Result<(), String>,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    // 【第十四轮 C1 / T9 合流】把 pre_write 串进「验证」阶段：最终屏 verify 通过后
    // 立即在同一锁/附加内执行 spool Clear + 截止检查；失败即零写（不打开 CONIN$）。
    let verify_then_pre_write = |screen: &[String]| -> Result<(), String> {
        verify(screen)?;
        pre_write()?;
        Ok(())
    };
    let outcome = read_verify_send_orchestration(
        || read_window_lines(conout),
        &verify_then_pre_write,
        || {
            // SAFETY: FFI 调用；conin 句柄在本闭包内无条件 CloseHandle
            // 打开失败 = 确定未写入（无键可发），不基于旧屏重试。
            let conin = match unsafe { open_conin() } {
                Ok(h) => h,
                Err(_) => return GatedWriteOutcome::NotWritten,
            };
            let flat: Vec<FlatKeyRecord> = records.iter().map(FlatKeyRecord::from).collect();
            // 【第四轮 I1】句柄与键事件备齐后、**实际 FFI 写之前**检查绝对截止，
            // 调用与单测同一个 `gated_write_before_deadline`（生产路径不可被旁路）。
            let outcome = gated_write_before_deadline(Instant::now(), deadline, || {
                let (written, err): (u32, Option<u32>) = match unsafe { write_chunk(conin, &flat) }
                {
                    Ok(n) => (n, None),
                    Err(e) => (0, Some(e.code().0 as u32)),
                };
                classify_gated_write(written, flat.len(), err)
            });
            // SAFETY: FFI 调用；conin 为本闭包刚打开的内核句柄
            unsafe {
                let _ = CloseHandle(conin);
            }
            outcome
        },
    )?;
    match outcome {
        GatedWriteOutcome::Written => Ok(()),
        GatedWriteOutcome::NotWritten => Err(
            "INJECT_ZERO_WRITE: 本轮确定未写入任何键，请重新读屏核对后重试（不基于旧屏补发）"
                .into(),
        ),
        GatedWriteOutcome::MayHaveWritten => Err(
            "INJECT_PARTIAL_WRITE: 写入事实未知，可能已发出部分按键——已停住，请人工核对（不补发）"
                .into(),
        ),
        GatedWriteOutcome::DeadlineExpired => {
            // 1A fix：本产生端自带显式零写 sentinel（ERR_ZERO_WRITE）+ 确切机器码，
            // 批量侧据此判确定零写且原因仍为 deadline_exceeded——不再靠裸码/文案回猜。
            Err(format!(
                "{ERR_ZERO_WRITE}{DEADLINE_BEFORE_WRITE_ZERO}，未发任何键"
            ))
        }
    }
}

/// 【Critical 5 / T7】批量 space/数字键的公共入口：先做键域/黑名单/预算检查，
/// 再走单锁单附加的读→验→发。验不过 → 零键 + 原因。
pub(crate) fn read_verify_send_key_spec_deadline(
    pid: u32,
    key: &str,
    spec: &FamilySpec,
    outer_deadline: Option<std::time::Instant>,
    verify: &dyn Fn(&[String]) -> Result<(), String>,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<Option<u32>, String> {
    if let Some(reason) = super::engine::forbidden_key_reason(key) {
        return Err(reason);
    }
    let Some(records) = key_records_for(key, spec) else {
        return Err(format!(
            "INJECT_BAD_KEY: 不支持的按键：{key}（域：enter/esc/tab/backspace/space/shift+tab/单字符字母数字/方向键）"
        ));
    };
    let _lock = console_lock_deadline(outer_deadline)?;
    let local_deadline = Instant::now() + Duration::from_millis(families::BASE_BUDGET_MS);
    let deadline = outer_deadline.map_or(local_deadline, |outer| outer.min(local_deadline));
    // with_console(with_lock=false) 复用调用方已持的锁，避免 std Mutex 嵌套死锁；
    // 附加态一次、锁一次，读/验/发全在同一作用域（T7 Critical 5）。
    // op 的失败已由 with_console 以 Err 直接透传（此处 `?` 已覆盖「写入失败/
    // 验屏失败/零写」）；能走到 release 分支即代表**op 已成功 = 键已写入**。
    let (_, release) = with_console(pid, false, Some(deadline), open_conout, |conout| {
        read_verify_send_op(conout, &records, deadline, verify, pre_write)
    })?;
    // **复位故障必须传播**（P1）：写入已成功而 FreeConsole 失败时，不得静默返回
    // Ok（调用方会把「已发键但附加态不确定」当普通成功）。保留「已发键」事实：
    // 错误前缀用专用码，调用方按「可能已写入且需人工核对」处理，绝不补发。
    Ok(release)
}

/// 文本注入（「打字 + 回车」铁则，M9R spec 感知版）：正文按 [`text_records`]
/// 分流构造（ASCII 走 VK 形态、非 ASCII 走 vk=0 字符流）+ 尾部 VK 形态回车
/// 事件对（固定 [`families::SUBMIT_DELAY_MS`] 后单批提交）。自适应节流与真总
/// 预算由族规格驱动（§8.1 / P2-1）。
/// `text` 已是 compose 后单行（含字面 \n 两字符场景也按字符事件直发）。
/// 可见性 `pub` 仅服务 `super::e2e_support` 测试支撑面（E0365 缘由见
/// [`InjectStats`] 注）；crate 内生产调用一律经 `Injector` 缝（engine.rs）。
pub fn inject_text_spec(pid: u32, text: &str, spec: &FamilySpec) -> Result<InjectStats, String> {
    inject_text_spec_with_evidence(pid, text, spec).map_err(|failure| failure.message)
}

pub(crate) fn inject_text_spec_with_evidence(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
) -> Result<InjectStats, super::engine::InjectFailure> {
    inject_text_spec_core(pid, text, spec).map(|(stats, _)| stats)
}

/// 排队/切档等**需要区分写入事实与复位故障**的调用方使用：返回 `(统计, 复位
/// 故障码)`。写入失败仍为 `Err`（含写入事实），写入成功但复位失败则 `Ok(Some)`。
pub(crate) fn inject_text_spec_release(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
) -> Result<Option<u32>, String> {
    inject_text_spec_release_fact(pid, text, spec).map_err(|failure| failure.message)
}

pub(crate) fn inject_text_spec_release_fact(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
) -> Result<Option<u32>, super::engine::InjectFailure> {
    inject_text_spec_core(pid, text, spec).map(|(_, release)| release)
}

/// 【P1】带**写前检查**的文本注入（含隐式提交回车）：`pre_write` 在控制台锁 +
/// attach 之后、正文首块与**尾部回车块**之前分别执行——覆盖自由文本与隐式 Enter。
pub(crate) fn inject_text_spec_deadline_checked(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<InjectStats, String> {
    inject_text_spec_core_checked(pid, text, spec, pre_write)
        .map(|(stats, _)| stats)
        .map_err(|failure| failure.message)
}

fn inject_text_spec_core_checked(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<(InjectStats, Option<u32>), super::engine::InjectFailure> {
    let _lock = CONSOLE_OP.lock().unwrap_or_else(|e| e.into_inner());
    let chars = text.chars().count();
    let bp = families::use_backpressure(spec, chars);
    let deadline = Instant::now() + Duration::from_millis(families::inject_budget_ms(spec, chars));
    let layout = WinKeyLayout;
    let body = text_records(text, &layout);
    let enter = enter_records(&layout);
    let started_write = std::cell::Cell::new(false);
    inject_via_checked(pid, pre_write, |handle| {
        paced_write_tracked(handle, &body, bp, deadline, &started_write, pre_write)
            .map_err(|e| format!("{e}{PARTIAL_WARN}"))?;
        sleep(Duration::from_millis(families::SUBMIT_DELAY_MS));
        // 尾部隐式提交回车同样受写前闸约束（正文已写则闸门不再阻止，避免半写放弃）。
        pre_write()?;
        paced_write_tracked(handle, &enter, false, deadline, &started_write, pre_write)
            .map_err(|e| format!("{e}{PARTIAL_WARN}"))?;
        Ok(())
    })
    .map_err(|message| super::engine::InjectFailure {
        message,
        fact: if started_write.get() {
            super::engine::InjectWriteFact::MayHaveWritten
        } else {
            super::engine::InjectWriteFact::NotWritten
        },
    })
    .map(|(_, release)| {
        (
            InjectStats {
                written: chars,
                backpressure: bp,
            },
            release,
        )
    })
}

fn inject_text_spec_core(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
) -> Result<(InjectStats, Option<u32>), super::engine::InjectFailure> {
    // P1-2：进程级串行（附加态全局唯一）；毒锁就地恢复（前次 panic 不放大为死锁）
    let _lock = CONSOLE_OP.lock().unwrap_or_else(|e| e.into_inner());
    // 域内路径：锁内 resolve_target_until（探测附加+祖先回退全在锁内，杜绝并发附加竞态）
    let chars = text.chars().count();
    let bp = families::use_backpressure(spec, chars);
    // P2-1：真总预算（背压按斜率放宽）；取锁后起算（预算度量注入而非等锁）
    let deadline = Instant::now() + Duration::from_millis(families::inject_budget_ms(spec, chars));
    let layout = WinKeyLayout;
    let body = text_records(text, &layout);
    let enter = enter_records(&layout);
    let started_write = std::cell::Cell::new(false);
    inject_via(pid, |handle| {
        // N1：正文路径防重警示在调用点拼接（正文已部分写入输入行 → 任何正文错误
        // 皆带防重提示；判冻回执源头为裸 FREEZE_ERR，杜绝双重拼接）
        paced_write_tracked(handle, &body, bp, deadline, &started_write, &|| Ok(()))
            .map_err(|e| format!("{e}{PARTIAL_WARN}"))?;
        // 提交回车：正文写完固定延迟后单批发（回车不进 chunk 计划，§8.1）
        sleep(Duration::from_millis(families::SUBMIT_DELAY_MS));
        paced_write_tracked(handle, &enter, false, deadline, &started_write, &|| Ok(())).map_err(
            |e| {
                // 半成功防重（对齐 macOS tmux「文本已入 pane」先例）：正文已进输入行、
                // 回车未提交，盲目重试会重复正文——追加人工确认提示（PARTIAL_WARN
                // 与正文调用点共用拼接，I1；判冻回执源头裸 FREEZE_ERR，N1）
                format!("{e}{PARTIAL_WARN}")
            },
        )?;
        Ok(())
    })
    .map_err(|message| super::engine::InjectFailure {
        message,
        fact: if started_write.get() {
            super::engine::InjectWriteFact::MayHaveWritten
        } else {
            super::engine::InjectWriteFact::NotWritten
        },
    })
    .map(|(_, release)| {
        (
            InjectStats {
                written: chars, // Ok = 全量送达；written 记正文字符数（不含提交回车）
                backpressure: bp,
            },
            release,
        )
    })
}

/// 草稿注入（批次戊 E1②）：[`inject_text_spec`] 去**尾部提交回车**版——正文进
/// composer 成草稿即止。唯一消费者 = codex 插队键序「打字→Tab 入队→Esc 直插」
/// （[`super::mode::JumpSequence::DraftTabThenEsc`]）的第一步：回车会把草稿当场
/// 提交，Tab 才是 codex 的「入队」键。分块/背压/预算与 [`inject_text_spec`] 全同。
pub fn inject_text_draft_spec(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
) -> Result<InjectStats, String> {
    inject_text_draft_spec_deadline(pid, text, spec, None)
}

fn console_lock_deadline(
    deadline: Option<Instant>,
) -> Result<std::sync::MutexGuard<'static, ()>, String> {
    let Some(deadline) = deadline else {
        return Ok(CONSOLE_OP.lock().unwrap_or_else(|e| e.into_inner()));
    };
    loop {
        if Instant::now() >= deadline {
            return Err("INJECT_DEADLINE_EXPIRED".into());
        }
        match CONSOLE_OP.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(10)),
            ),
        }
    }
}

pub(crate) fn inject_text_draft_spec_deadline(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
    outer_deadline: Option<Instant>,
) -> Result<InjectStats, String> {
    inject_text_draft_spec_deadline_checked(pid, text, spec, outer_deadline, &|| Ok(()))
}

/// round 13：带**底层写前检查**的草稿注入（同上；锁 + attach + 核验之后、首次
/// 写入之前调用，沿用同一绝对截止）。错误前缀由 [`paced_write_checked`] 统一
/// 标注零写/可能已写（T9 回合 15）。
pub(crate) fn inject_text_draft_spec_deadline_checked(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
    outer_deadline: Option<Instant>,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<InjectStats, String> {
    inject_text_draft_spec_core(pid, text, spec, outer_deadline, pre_write).map(|(stats, _)| stats)
}

/// 草稿路径的写入/复位分离版（queue 插队键序消费）。
pub(crate) fn inject_text_draft_spec_release(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
    outer_deadline: Option<Instant>,
) -> Result<Option<u32>, String> {
    inject_text_draft_spec_core(pid, text, spec, outer_deadline, &|| Ok(()))
        .map(|(_, release)| release)
}

fn inject_text_draft_spec_core(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
    outer_deadline: Option<Instant>,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<(InjectStats, Option<u32>), String> {
    let _lock = console_lock_deadline(outer_deadline)?;
    let chars = text.chars().count();
    let bp = families::use_backpressure(spec, chars);
    let local_deadline =
        Instant::now() + Duration::from_millis(families::inject_budget_ms(spec, chars));
    let deadline = outer_deadline.map_or(local_deadline, |outer| outer.min(local_deadline));
    let layout = WinKeyLayout;
    let body = text_records(text, &layout);
    let (_, release) = inject_via_checked(pid, pre_write, move |handle| {
        // round 15：错误已带结构化投递事实前缀（零写/可能已写），不得再无条件下
        // 追加「部分写」警告——零写被 spool 拒绝时更不能伪装成部分写。
        paced_write_checked(handle, &body, bp, deadline, pre_write)
    })?;
    Ok((
        InjectStats {
            written: chars,
            backpressure: bp,
        },
        release,
    ))
}

/// A 族方向键 → VT 序列映射表（本地常量，M6R §8.1 定案：ESC [ + A/B/C/D 字母流，
/// vk=0 字符形态整条单批原子写）。
/// 探针派生脆弱常量——版本复验清单见 `super::families`（宪法横切 6 集中落点），
/// 勿就地改值。
const ARROW_VT_SEQS: [(&str, &str); 4] = [
    ("up", "\x1b[A"),
    ("down", "\x1b[B"),
    ("right", "\x1b[C"),
    ("left", "\x1b[D"),
];

/// 键名 → 键事件序列（域判定纯构造，P2-2）：控制键/单字符字母数字走
/// [`control_records`]；方向键按族分支——A 族 [`vt_seq_records`]（VT 字符流）/
/// B 族 [`vk_arrow_records`]（VK+scan）。域外 → `None`。
fn key_records_for(key: &str, spec: &FamilySpec) -> Option<Vec<KeyRecordSpec>> {
    // 批次丙 T6：shift+tab 组合键（模式切换主键）——不在 control_records 的既有
    // 键域（那是个纯 VK 域，不带修饰位），单独分支；族无关（三家 A 族实测共性，
    // B 族同样以 VK+修饰位表达组合键）
    if key == "shift+tab" {
        return Some(super::engine::shift_tab_records(&WinKeyLayout));
    }
    if let Some(records) = control_records(key, &WinKeyLayout) {
        return Some(records);
    }
    let vt = ARROW_VT_SEQS
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, seq)| *seq);
    match (vt, spec.family) {
        (Some(seq), TuiFamily::RawVt) => Some(vt_seq_records(seq)),
        (Some(_), TuiFamily::Crossterm) => vk_arrow_records(key, &WinKeyLayout),
        (None, _) => None, // 域外
    }
}

/// 单键注入（M9R spec 感知版）：键域内（enter/esc/tab/backspace/space/单字符字母数字/
/// 方向键/shift+tab）→ 按族形态单批写入；域外 → **快速失败报错，不回退文本+回车**
/// （P2-2 闭环）。域校验在取锁/附加之前（假 pid 也不触发任何控制台附加）。可见性
/// `pub` 仅服务 `super::e2e_support` 测试支撑面（缘由同 [`InjectStats`] 注）。
pub fn inject_key_spec(pid: u32, key: &str, spec: &FamilySpec) -> Result<(), String> {
    inject_key_spec_deadline(pid, key, spec, None)
}

pub(crate) fn inject_key_spec_deadline(
    pid: u32,
    key: &str,
    spec: &FamilySpec,
    outer_deadline: Option<Instant>,
) -> Result<(), String> {
    inject_key_spec_deadline_checked(pid, key, spec, outer_deadline, &|| Ok(()))
}

/// round 13：带**底层写前检查**的单键注入（检查在控制台锁 + attach + 目标核验
/// 之后、首次写入之前；沿用同一绝对截止）。
pub(crate) fn inject_key_spec_deadline_checked(
    pid: u32,
    key: &str,
    spec: &FamilySpec,
    outer_deadline: Option<Instant>,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    inject_key_spec_core(
        pid,
        key,
        spec,
        outer_deadline,
        &std::cell::Cell::new(false),
        pre_write,
    )
    .map(|_| ())
}

/// 按键路径的写入/复位分离版（切档端点 catch，避免把「已发键」压成未发送）。
///
/// **结构化写入事实**（P1 复审）：错误路径不靠调用方按错误码白名单猜，而是由本层
/// 直接给出 [`super::engine::InjectWriteFact`]——
/// - `NotWritten`：写键之前失败（域校验/黑名单/取锁超时/目标解析/附加/起始
///   释放/探测复位），或全程只观察到明确零写（`Ok(0)` / 122 缓冲满，含其后的
///   超时/采样失败——`written_or_unknown` 始终未置位）；
/// - `MayHaveWritten`：**实际写入过至少一个事件**（含部分写后失败），或出现
///   无法证明未写的非 122 直接错误（`written_or_unknown` 被置位）。
///
/// 注意：**调用过 FFI ≠ 可能已写**——`Ok(0)`/122 是明确零写，不得仅因
/// `attempted=true` 就把最终键误标成 `FinalUncertain`。
pub(crate) fn inject_key_spec_release(
    pid: u32,
    key: &str,
    spec: &FamilySpec,
    outer_deadline: Option<Instant>,
) -> Result<Option<u32>, super::engine::InjectFailure> {
    let written_or_unknown = std::cell::Cell::new(false);
    let result = inject_key_spec_core(pid, key, spec, outer_deadline, &written_or_unknown, &|| {
        Ok(())
    });
    result.map_err(|message| super::engine::InjectFailure {
        message,
        fact: if written_or_unknown.get() {
            super::engine::InjectWriteFact::MayHaveWritten
        } else {
            super::engine::InjectWriteFact::NotWritten
        },
    })
}

fn inject_key_spec_core(
    pid: u32,
    key: &str,
    spec: &FamilySpec,
    outer_deadline: Option<Instant>,
    written_or_unknown: &std::cell::Cell<bool>,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<Option<u32>, String> {
    // 键黑名单（批次戊 E1⑤，裁19）：先于域校验——ctrl+c 无论域内域外一律拒绝
    // （opencode 按下即退出应用；单点拒绝防日后域扩展回归）。
    // 【#79 上提后本处是**纵深第二道**】：第一道已在 Injector 引擎入口
    // （engine.rs `locate_and_send_key` 默认实现，macOS 三通道同受检）；黑名单
    // 本体单点 = engine::forbidden_key_reason。此处保留防本文件被绕过直调。
    if let Some(reason) = super::engine::forbidden_key_reason(key) {
        return Err(reason);
    }
    // P2-2：域校验先行——必须在取锁/附加之前快速失败（不触任何控制台 API）
    let Some(records) = key_records_for(key, spec) else {
        return Err(format!(
            "INJECT_BAD_KEY: 不支持的按键：{key}（域：enter/esc/tab/backspace/space/shift+tab/单字符字母数字/方向键）"
        ));
    };
    let _lock = console_lock_deadline(outer_deadline)?;
    // 键事件 ≤ 8 条；外层截止早于本地预算时必须采用外层截止。
    let local_deadline = Instant::now() + Duration::from_millis(families::BASE_BUDGET_MS);
    let deadline = outer_deadline.map_or(local_deadline, |outer| outer.min(local_deadline));
    inject_via_checked(pid, pre_write, move |handle| {
        paced_write_tracked(
            handle,
            &records,
            false,
            deadline,
            written_or_unknown,
            pre_write,
        )?;
        Ok(())
    })
    .map(|(_, release)| release)
}

/// 当前 Unix epoch 毫秒（严格首句的提交起点采样）。
fn unix_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 严格 PID 文本注入（「打字 + 回车」）：正文/回车构造与 [`inject_text_spec`]
/// **完全同源**（同一 `text_records`/`enter_records`/背压/预算），唯一差别是
/// [`inject_via_strict`]（附加失败即失败，不落祖先）。消费方 = 共享新建管线经
/// `CreateTaskHub.inject_strict_text` 缝注入**本次新窗**首句。
///
/// **返回值 = 提交回车写入前的 epoch 毫秒**（2026-12-09 证据修正）：发包起点必须
/// 取在「正文已写入、提交 Enter 尚未发出」的时刻——取在入缝之前会把等锁/附加/
/// 正文写入的耗时算进去，可能下界到早于本次派发的桌面旧消息。只有正文与 Enter
/// 都写成功才返回该值；任一失败即 Err（不回传时间戳）。
pub fn inject_text_spec_strict(
    pid: u32,
    expected_creation_filetime: u64,
    text: &str,
    spec: &FamilySpec,
    before_submit: &dyn Fn() -> Result<(), String>,
) -> Result<i64, String> {
    let _lock = CONSOLE_OP.lock().unwrap_or_else(|e| e.into_inner());
    let chars = text.chars().count();
    let bp = families::use_backpressure(spec, chars);
    let deadline = Instant::now() + Duration::from_millis(families::inject_budget_ms(spec, chars));
    let layout = WinKeyLayout;
    let body = text_records(text, &layout);
    let enter = enter_records(&layout);
    inject_via_strict(pid, expected_creation_filetime, move |handle| {
        paced_write(handle, &body, bp, deadline).map_err(|e| format!("{e}{PARTIAL_WARN}"))?;
        sleep(Duration::from_millis(families::SUBMIT_DELAY_MS));
        // 回调不得屏读或重入 CONSOLE_OP；零写重试时重新核验。
        let submit_at_ms = std::cell::Cell::new(0);
        let checked_submit = || {
            before_submit()?;
            submit_at_ms.set(unix_epoch_ms());
            Ok(())
        };
        paced_write_guarded(
            handle,
            &enter,
            false,
            deadline,
            &|| Ok(()),
            Some(&checked_submit),
        )
        .map_err(|e| format!("{e}{PARTIAL_WARN}"))?;
        let submit_at_ms = submit_at_ms.get();
        Ok(submit_at_ms)
    })
    // release 已记录故障并标记附加态不确定。保留回车写入时间，继续只读核对落盘。
    .map(|(submit_at_ms, _release)| submit_at_ms)
}

/// 严格 PID 单键注入：键域/黑名单/族形态与 [`inject_key_spec`] 同源，附加失败
/// 即失败（不落祖先）。消费方 = 共享新建管线经 `CreateTaskHub.inject_strict_key`。
pub fn inject_key_spec_strict(
    pid: u32,
    expected_creation_filetime: u64,
    key: &str,
    spec: &FamilySpec,
) -> Result<(), String> {
    if let Some(reason) = super::engine::forbidden_key_reason(key) {
        return Err(reason);
    }
    let Some(records) = key_records_for(key, spec) else {
        return Err(format!(
            "INJECT_BAD_KEY: 不支持的按键：{key}（域：enter/esc/tab/backspace/space/shift+tab/单字符字母数字/方向键）"
        ));
    };
    let _lock = CONSOLE_OP.lock().unwrap_or_else(|e| e.into_inner());
    let deadline = Instant::now() + Duration::from_millis(families::BASE_BUDGET_MS);
    inject_via_strict(pid, expected_creation_filetime, move |handle| {
        paced_write(handle, &records, false, deadline)?;
        Ok(())
    })?
    .1
    .map_err(|code| format!("{ERR_POSSIBLY_DELIVERED}INJECT_FREE_CONSOLE_FAILED: 0x{code:08X}"))
}

/// 批量退格（2026-10-04 计划反馈通道）：`count` 个 VK_BACK 成对事件按小步进批量
/// 写入。退格是**纯删除键、无逐键重绘耦合**——不等 SUBMIT_DELAY（探测定案
/// 2026-10-04 §S4：claude 2.1.287 composer 上批量 backspace×30 全清实证，日志
/// `evidence/plan-feedback/probe-type-pf-20261004-165110.log`）。分块/背压/预算
/// 沿用长文本口径（事件对数 ≈ 字符数）。crate 内生产可见，唯一消费者 =
/// `remote::api` 的计划反馈编排。
pub(crate) fn inject_backspaces_spec(
    pid: u32,
    count: usize,
    spec: &FamilySpec,
) -> Result<(), String> {
    if count == 0 {
        return Ok(());
    }
    let scan = WinKeyLayout.scan_of(0x08u16); // VK_BACK
    let records: Vec<KeyRecordSpec> = (0..count)
        .flat_map(|_| super::engine::key_pair(0x08u16, scan, 0x08u16))
        .collect();
    let _lock = CONSOLE_OP.lock().unwrap_or_else(|e| e.into_inner());
    let chars = count; // 事件对数 ≈ 字符数（预算/背压同长文口径）
    let bp = families::use_backpressure(spec, chars);
    let deadline = Instant::now() + Duration::from_millis(families::inject_budget_ms(spec, chars));
    let (_, release) = inject_via(pid, move |handle| {
        paced_write(handle, &records, bp, deadline)?;
        Ok(())
    })?;
    if let Some(code) = release {
        log::error!("退格写入后控制台复位失败（0x{code:08X}）→ 已写入事实保留");
    }
    Ok(())
}

/// 输入行尾部屏读（Task 4，M6R/§8.1：注入后读屏可判定「文本滞留输入行」）。
/// 契约签名 `read_input_tail(pid, n)`：CONOUT$ + `ReadConsoleOutputCharacterW`
/// 从光标处**同行向前**读 `min(n, cursor_x+1)` 个 UTF-16 unit，
/// `String::from_utf16_lossy` 返回。**不 trim**——截尾/匹配语义归调用方
/// （直发滞留回查与 Task 5 插队草稿确认用）。已知界限（Task 5 消费方需知）：
/// 「同行向前」以屏幕缓冲**视觉行**为准——输入行逻辑折行时只能读到光标所在的
/// 最后一视觉行，读不到上一视觉行的行首部分。
///
/// 锁纪律：全程与注入共用 [`CONSOLE_OP`] 单临界区（毒锁恢复同既有）——见
/// [`read_via`]（读侧临界区骨架）。
pub(crate) fn read_input_tail(pid: u32, n: usize) -> Result<String, String> {
    read_via(pid, |handle| read_tail_chars(handle, n))
}

/// 屏读实现体（[`read_input_tail`] 已开 CONOUT$ 句柄）：`GetConsoleScreenBufferInfo`
/// 取光标位置 → 同行向前读 `min(n, cursor_x+1)` 个 unit。
fn read_tail_chars(handle: HANDLE, n: usize) -> Result<String, String> {
    // M2：n==0 早退（避免空切片/零宽读取走 FFI 的歧义路径，语义恒空串）
    if n == 0 {
        return Ok(String::new());
    }
    let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
    // SAFETY: FFI 调用；info 为本函数栈上缓冲
    unsafe { GetConsoleScreenBufferInfo(handle, &mut info) }.map_err(|e| {
        format!(
            "GetConsoleScreenBufferInfo 失败（0x{:08X}）",
            e.code().0 as u32
        )
    })?;
    let cursor = info.dwCursorPosition;
    // 同行向前：起点 X = cursor.X - (want-1)，want 封顶 cursor.X+1（到行首）；
    // 再封顶 i16::MAX 防御（cursor.X 理论上界，缓冲宽度实际远小于此）
    let want = n.min(cursor.X.max(0) as usize + 1).min(i16::MAX as usize);
    let mut buf = vec![0u16; want];
    let mut read = 0u32;
    let start = COORD {
        X: cursor.X - (want as i16 - 1),
        Y: cursor.Y,
    };
    // SAFETY: FFI 调用；buf 长度即读取上限（windows-rs 绑定以切片长度为 nLength）
    unsafe { ReadConsoleOutputCharacterW(handle, &mut buf, start, &mut read) }.map_err(|e| {
        format!(
            "ReadConsoleOutputCharacterW 失败（0x{:08X}）",
            e.code().0 as u32
        )
    })?;
    buf.truncate(read as usize);
    Ok(String::from_utf16_lossy(&buf)) // 不 trim（契约：截尾/匹配语义归调用方）
}

/// 屏幕**可见窗口**读取（批次丙 T5：N 选项审批对话框屏读解析的数据源）。
///
/// 与 [`read_input_tail`] 的差异：后者只读光标所在的**同行**（输入行草稿判定用），
/// 本函数读**整个可见窗口区**（`srWindow` 的每一行）——审批/计划批准对话框是
/// 多行块（题干 + `1. xxx` / `2. xxx` 选项列表 + 提示行），只看输入行读不到。
///
/// 返回：按行拆分的字符串（行序 = 屏幕从上到下，**已 trim 行尾**——屏幕行宽用
/// 空格补齐，保留会让解析器把空行当内容；行内前导空白保留，缩进是对话框的层级
/// 信息）。行数上限 = 窗口高度（`srWindow` 高度，典型 ≤ 50）。
///
/// 已知界限（消费方需知）：① 只读**可见窗口**，滚出窗口的历史行读不到（对话框
/// 必然在可见区，可接受）；② 每行读 `srWindow.Right - srWindow.Left + 1` 个 unit
/// （窗口宽度），超宽内容被窗口裁掉（TUI 按窗口宽排版，实际不裁）；③ 与
/// [`read_input_tail`] 同款锁纪律（[`CONSOLE_OP`] 单临界区 + 附加态复位）。
///
/// 失败语义：任何 FFI 失败 → Err（调用方按「屏读失败」降级——T5 红线 3/4：屏读
/// 失败必须降级为二元卡 + 人工核对提示，不猜）。
///
/// 锁纪律：全程与注入共用 [`CONSOLE_OP`] 单临界区（毒锁恢复同既有）——见
/// [`read_via`]（读侧临界区骨架）。
pub(crate) fn read_screen_window(pid: u32) -> Result<Vec<String>, String> {
    read_via(pid, read_window_lines)
}

/// **严格 PID 屏读**（共享新建 tracked 路径，2026-12-09 复审）：附加目标本体，
/// **不做祖先回退**——读不到目标控制台即 Err（调用方按未识别轮计，绝不读宿主
/// 祖先屏当证据）。解析/行格式与 [`read_screen_window`] 完全同源（同一
/// [`read_window_lines`] 实现体）。
pub(crate) fn read_screen_window_strict(
    pid: u32,
    expected_creation_filetime: u64,
) -> Result<Vec<String>, String> {
    let _lock = CONSOLE_OP.lock().unwrap_or_else(|e| e.into_inner());
    read_via_strict(pid, expected_creation_filetime, read_window_lines)
}

/// 可见窗口逐行读取实现体（[`read_screen_window`] 已开 CONOUT$ 句柄）。
fn read_window_lines(handle: HANDLE) -> Result<Vec<String>, String> {
    read_window_lines_until(handle, None)
}

/// 带原始绝对截止的逐行读取（第三轮复审 Important 1）：句柄打开后、每次
/// FFI 前后检查；到点不再启动下一行（超窗帧整体废弃，调用方如实降级）。
///
/// **边界如实申报**：`GetConsoleScreenBufferInfo` / `ReadConsoleOutputCharacterW`
/// 与 `AttachConsole` 都是**同步 FFI**，只能在调用边界检查，无法在调用中途
/// 硬中断；本函数不声称能打断已进入的 FFI，只保证不在截止后发起新的调用。
fn read_window_lines_until(
    handle: HANDLE,
    deadline: Option<Instant>,
) -> Result<Vec<String>, String> {
    read_window_lines_until_with(&RealConsoleIo, handle, deadline)
}

/// 生产与测试共用的逐行读取内核：`io` 提供可控时钟与可记录的 FFI 调用。
/// 句柄打开后、每次 FFI 前后检查同一个原始 `Instant`；到点不再启动下一行
/// （超窗帧整体废弃，调用方如实降级）。
fn read_window_lines_until_with(
    io: &dyn ConsoleIo,
    handle: HANDLE,
    deadline: Option<Instant>,
) -> Result<Vec<String>, String> {
    if expired_with(io, deadline) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    let info = io
        .screen_info(handle)
        .map_err(|code| format!("GetConsoleScreenBufferInfo 失败（0x{code:08X}）"))?;
    if expired_with(io, deadline) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    let win = info.srWindow;
    let width = (win.Right - win.Left + 1).max(0) as usize;
    let height = (win.Bottom - win.Top + 1).max(0) as usize;
    if width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let mut lines = Vec::with_capacity(height);
    let mut buf = vec![0u16; width];
    for row in 0..height {
        // 行间检查：上一行已经读完但预算耗尽 → 不启动下一行的 ReadConsoleOutputCharacterW
        if expired_with(io, deadline) {
            return Err("INJECT_DEADLINE_EXPIRED".into());
        }
        let start = COORD {
            X: win.Left,
            Y: win.Top + row as i16,
        };
        let read = io
            .read_row(handle, start, &mut buf)
            .map_err(|code| format!("ReadConsoleOutputCharacterW 失败（0x{code:08X}）"))?;
        if expired_with(io, deadline) {
            return Err("INJECT_DEADLINE_EXPIRED".into());
        }
        let line = String::from_utf16_lossy(&buf[..read as usize]);
        lines.push(line.trim_end().to_string());
    }
    Ok(lines)
}

/// **字符属性级读取**（2026-10-06 粗体探针专用，#[ignore] 实机消费）：与
/// [`read_screen_window`] 同一视口定位，每行返回属性数组（`FOREGROUND_INTENSITY`
/// 等位——粗体/高亮在属性层，字符层不可见）。仅探针消费，生产不依赖。
#[cfg(windows)]
#[allow(dead_code)] // 粗体探针通道（2026-10-06 定案：属性层可读）——生产消费下批
pub(crate) fn read_screen_window_attrs(pid: u32) -> Result<Vec<Vec<u16>>, String> {
    read_via(pid, |handle| {
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        // SAFETY: FFI 调用；info 为本函数栈上缓冲
        unsafe { GetConsoleScreenBufferInfo(handle, &mut info) }.map_err(|e| {
            format!(
                "GetConsoleScreenBufferInfo 失败（0x{:08X}）",
                e.code().0 as u32
            )
        })?;
        let win = info.srWindow;
        let width = (win.Right - win.Left + 1).max(0) as usize;
        let height = (win.Bottom - win.Top + 1).max(0) as usize;
        let mut rows = Vec::with_capacity(height);
        for row in 0..height {
            let mut buf = vec![0u16; width];
            let mut read = 0u32;
            let start = COORD {
                X: win.Left,
                Y: win.Top + row as i16,
            };
            // SAFETY: FFI 调用；buf 长度即读取上限
            unsafe { ReadConsoleOutputAttribute(handle, &mut buf, start, &mut read) }.map_err(
                |e| {
                    format!(
                        "ReadConsoleOutputAttribute 失败（0x{:08X}）",
                        e.code().0 as u32
                    )
                },
            )?;
            buf.truncate(read as usize);
            rows.push(buf);
        }
        Ok(rows)
    })
}

/// 插队确认排空判定专用（Task 5 / A1 插队语义）：轮询目标输入缓冲占用直至
/// ≤ [`families::DRAIN_TO`]（15ms 步距）或超时。**只读查询**——不写入任何键。
///
/// 返回排空结论与释放故障**分离**（第八轮复审 Important 2）：`Ok((drained,
/// release))`，其中 `drained` 是唯一权威判定（true = 已排空；false = 超时），
/// `release` 仅在控制台复位失败时给出错误码。上层不得因 `release.is_some()`
/// 把 `false`（超时）反转成成功，也不得把 `true` 改成失败：排空语义与清理
/// 语义各由调用方分别处置。
pub(crate) fn wait_input_drained(pid: u32, timeout_ms: u64) -> Result<(bool, Option<u32>), String> {
    let _lock = CONSOLE_OP.lock().unwrap_or_else(|e| e.into_inner());
    let target = resolve_target_until(pid, None)?;
    match attach_until_with(&REAL_CONSOLE_IO, target, None) {
        AttachOutcome::Attached => {}
        AttachOutcome::Failed(code) => return Err(attach_failure_message(target, code)),
        AttachOutcome::Deadline => unreachable!("no deadline on this path"),
        AttachOutcome::FreeFailed(code) => {
            return Err(format!(
                "INJECT_FREE_CONSOLE_FAILED: 起始控制台释放连续失败（0x{code:08X}），附加态不确定"
            ));
        }
    }
    let mut guard = AttachGuard::new(&REAL_CONSOLE_IO);
    // SAFETY: FFI 调用；句柄生命周期收敛于本函数
    let handle = unsafe { open_conin() }?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let drained = drain_pending_until(&REAL_CONSOLE_IO, deadline, || query_pending(handle));
    // SAFETY: FFI 调用；handle 为本函数刚打开的内核句柄
    unsafe {
        let _ = CloseHandle(handle);
    }
    merge_drain_outcome(drained, guard.release())
}

/// 排空结果与复位结果的**生产合并点**（第八轮复审 Critical）：排空结论是唯一
/// 权威——`Ok(false)`（超时）即便复位也失败，仍必须是 `Ok((false, Some(code)))`，
/// 上层据此判投递超时；只有排空查询本身失败才 `Err`。
fn merge_drain_outcome(
    drained: Result<bool, String>,
    release: Result<(), u32>,
) -> Result<(bool, Option<u32>), String> {
    match drained {
        Ok(drained) => Ok((drained, release.err())),
        Err(e) => {
            let _ = release;
            Err(e)
        }
    }
}

/// 排空内核（生产与测试共用）：`query` 每次返回当前输入缓冲占用；达到
/// `DRAIN_TO` → `Ok(true)`；到 `deadline` → `Ok(false)`（**超时是权威结论**）。
/// `query` 本身失败 → `Err`。只读查询，不写入任何键。
fn drain_pending_until(
    io: &dyn ConsoleIo,
    deadline: Instant,
    mut query: impl FnMut() -> Result<u32, String>,
) -> Result<bool, String> {
    loop {
        let pending = query()?;
        if pending <= families::DRAIN_TO {
            return Ok(true);
        }
        if io.now() >= deadline {
            return Ok(false);
        }
        sleep(DRAIN_POLL_GAP);
    }
}

/// 旧薄壳（保留供 trait 默认路径与既有调用编译）：无族回退 [`families::FALLBACK_SPEC`]
/// + 委托 [`inject_text_spec`]（回退常量已归口 families.rs——脆弱常量集中落点）。
pub(crate) fn locate_and_inject(pid: u32, text: &str) -> Result<(), String> {
    inject_text_spec(pid, text, &families::FALLBACK_SPEC).map(|_| ())
}

/// 旧薄壳（单键）：无族回退 [`families::FALLBACK_SPEC`] + 委托 [`inject_key_spec`]。
pub(crate) fn locate_and_send_key(pid: u32, key: &str) -> Result<(), String> {
    inject_key_spec(pid, key, &families::FALLBACK_SPEC)
}

/// 探测附加成功后的复位策略：先释放一次；失败则用同一 IO 显式重试一次。
/// 返回 `(首次成功, 清理结果)`：首次失败即**不得报告成功**（即便重试成功也
/// 不报 Ok）；连续两次失败返回两次错误码，并标记「附加态不确定」，在恢复
/// 释放成功前阻止后续操作。重试是必要清理例外，不受截止限制（已进入的
/// 同步 FFI 仍不可中断）。
fn probe_release(io: &dyn ConsoleIo) -> (bool, Result<(), (u32, u32)>) {
    match io.free_console() {
        Ok(()) => (true, Ok(())),
        Err(first) => match io.free_console() {
            Ok(()) => (false, Ok(())),
            Err(retry) => {
                io.mark_unsafe_attach_state();
                (false, Err((first, retry)))
            }
        },
    }
}

/// PID 策略（M6 裁定）：先试 pid 本体（会话 CLI 原生进程 claude.exe/codex.exe/kimi.exe）；
/// `AttachConsole` 失败 → 祖先链（近→远）第一个附加成功者；全部失败 → 中文错误。
/// M9R 锁纪律：**无锁内部版**——假定调用方已持 CONSOLE_OP 锁（公共入口
/// 各取一次锁、全程单临界区；resolve 与注入不得各自加锁嵌套）。
///
/// 第五轮复审 Important 1/2：本体探测、祖先探测、最终附加都走
/// [`attach_until_with`]——FreeConsole 返回后、AttachConsole 前检查同一个原始
/// Instant；超窗不再启动新的附加，且做幂等 FreeConsole 清理。
fn resolve_target_until(pid: u32, deadline: Option<Instant>) -> Result<u32, String> {
    resolve_target_until_with(&RealConsoleIo, pid, deadline, &|| {
        crate::window::win32::collect_ancestor_pids(&sysinfo::System::new_all(), pid)
    })
}

/// 生产与测试共用的目标解析内核：`io` 提供时钟/附加 FFI，`ancestors` 提供
/// 祖先链（系统快照）。测试可替换两者并在任意调用点推进可控时钟。
fn resolve_target_until_with(
    io: &dyn ConsoleIo,
    pid: u32,
    deadline: Option<Instant>,
    ancestors: &dyn Fn() -> Vec<u32>,
) -> Result<u32, String> {
    if expired_with(io, deadline) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    // 第七轮复审 Important 2：上次探测/最终复位连续失败会留下「附加态不确定」；
    // 先做一次显式恢复释放，成功才允许继续，失败则拒绝后续操作（零快照/零附加）。
    recover_attach_state(io).map_err(|code| {
        format!(
            "INJECT_ATTACH_RELEASE_FAILED: 控制台附加态不确定，恢复释放失败（0x{code:08X}），已拒绝后续操作"
        )
    })?;
    let mut tried: Vec<String> = Vec::new();
    // 探测性附加：命中即复位（后续会重新附加）——任何路径都不滞留附加态
    match attach_until_with(io, pid, deadline) {
        AttachOutcome::Attached => {
            // 探测附加成功后的复位必须成功：失败时先做一次明确清理重试，
            // 无论重试成败都不报告成功（进程可能仍附加在探测目标上）。
            let (first_ok, cleanup) = probe_release(io);
            return if first_ok {
                Ok(pid)
            } else {
                Err(match cleanup {
                    Ok(()) => format!(
                        "INJECT_ATTACH_RELEASE_FAILED: 探测后首次复位失败（pid={pid}），已重试清理，请人工核对终端"
                    ),
                    Err((first, retry)) => format!(
                        "INJECT_ATTACH_RELEASE_FAILED: 探测后复位连续失败（pid={pid}，首次=0x{first:08X}，重试=0x{retry:08X}）→ 附加态不确定，后续操作已阻止"
                    ),
                })
            };
        }
        AttachOutcome::Deadline => return Err("INJECT_DEADLINE_EXPIRED".into()),
        AttachOutcome::Failed(code) => tried.push(format!("pid={pid} 0x{code:08X}")),
        // 释放失败 = AttachConsole 根本没尝试：不得回退祖先（否则可能错选
        // 原本可附加的本体的祖先控制台），立即带错误码退出。
        AttachOutcome::FreeFailed(code) => {
            return Err(format!(
                "INJECT_FREE_CONSOLE_FAILED: 起始控制台释放连续失败（0x{code:08X}）→ 附加态不确定"
            ));
        }
    }
    // 系统快照本身可能很慢：前后各查一次，超窗即不进入祖先回退。
    if expired_with(io, deadline) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    let chain = ancestors();
    if expired_with(io, deadline) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    let mut cursor = 0usize;
    while let Some(ancestor) = next_ancestor_from(&chain, &mut cursor, pid) {
        // 每次祖先探测前与 FreeConsole 返回后均由 attach_until_with 检查截止；
        // 超窗即停止，不会再启动任何新附加。
        match attach_until_with(io, ancestor, deadline) {
            AttachOutcome::Attached => {
                let (first_ok, cleanup) = probe_release(io);
                return if first_ok {
                    Ok(ancestor)
                } else {
                    Err(match cleanup {
                        Ok(()) => format!(
                            "INJECT_ATTACH_RELEASE_FAILED: 探测后首次复位失败（ancestor={ancestor}），已重试清理，请人工核对终端"
                        ),
                        Err((first, retry)) => format!(
                            "INJECT_ATTACH_RELEASE_FAILED: 探测后复位连续失败（ancestor={ancestor}，首次=0x{first:08X}，重试=0x{retry:08X}）→ 附加态不确定，后续操作已阻止"
                        ),
                    })
                };
            }
            AttachOutcome::Deadline => return Err("INJECT_DEADLINE_EXPIRED".into()),
            AttachOutcome::Failed(code) => {
                tried.push(format!("ancestor={ancestor} 0x{code:08X}"));
            }
            AttachOutcome::FreeFailed(code) => {
                return Err(format!(
                    "INJECT_FREE_CONSOLE_FAILED: 起始控制台释放连续失败（0x{code:08X}）→ 附加态不确定"
                ));
            }
        }
    }
    if expired_with(io, deadline) {
        return Err("INJECT_DEADLINE_EXPIRED".into());
    }
    Err(format!(
        "附加目标控制台失败（pid={pid}，尝试：{}）",
        tried.join("；")
    ))
}

/// 祖先游标推进：跳过本体，按近→远返回下一个待试祖先（截止由
/// `resolve_target_until_with` 的 `attach_until_with` 在探测入口统一把守）。
fn next_ancestor_from(chain: &[u32], cursor: &mut usize, pid: u32) -> Option<u32> {
    while *cursor < chain.len() {
        let candidate = chain[*cursor];
        *cursor += 1;
        if candidate != pid {
            return Some(candidate);
        }
    }
    None
}

/// 【第八轮 I3】正文草稿严格分块写入：保留分块/背压，但**首次零写即停止**
/// （不基于旧屏重写同块）。已写入部分块时返回 `INJECT_PARTIAL_WRITE`（可能已写，
/// 不得当作安全重试）；确定零写返回 `INJECT_ZERO_WRITE`（需重读重验再试）。
/// 【P1】带**每块写前检查**的严格正文写入（batch draft 路径消费）：每块写入前执行
/// `pre_write`（首块与中间块同等对待）；已写块后的拒绝返回部分写事实。
fn paced_write_text_strict_checked(
    handle: HANDLE,
    records: &[KeyRecordSpec],
    backpressure: bool,
    deadline: Instant,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    let chunk_events = families::CHUNK_CHARS * 2;
    let mut sent = 0usize;
    let mut watch = OccWatch::new();
    while sent < records.len() {
        if Instant::now() >= deadline {
            return Err(if sent > 0 {
                "INJECT_PARTIAL_WRITE: 正文写入中途截止，可能已写部分字符——不补发，请人工核对"
                    .into()
            } else {
                "INJECT_DEADLINE_EXPIRED: 实际写入前截止已到——零写入，未发任何字符".into()
            });
        }
        // 【P1】每块写前检查（Clear/代际）。
        if let Err(error) = pre_write() {
            // 用常量前缀拼接完整固定文案（不产生 `码: {占位}` 同形插值，避免与
            // 其它域的同形句在门禁归一化后撞车）。
            // 文案全部来自既有码常量与本文件既有报文（不新增裸中文串）。
            return Err(if sent > 0 {
                format!("{ERR_POSSIBLY_DELIVERED}{error}{PARTIAL_WARN}")
            } else {
                format!("{ERR_ZERO_WRITE}{error}")
            });
        }
        let end = (sent + chunk_events).min(records.len());
        let chunk: Vec<FlatKeyRecord> =
            records[sent..end].iter().map(FlatKeyRecord::from).collect();
        match unsafe { write_chunk(handle, &chunk) } {
            Ok(written) if written as usize >= chunk.len() => {
                sent = end;
                // 【第九轮 I1】写后 drain/watch 失败也必须**保留已写事实**：该块已
                // 完整写入，错误只能是 PARTIAL_WRITE（可能已写），绝不能报成零写或原始错误。
                if backpressure {
                    if let Err(e) = drain_to(handle, deadline, &mut watch) {
                        return Err(format!(
                            "INJECT_PARTIAL_WRITE: 正文该块已写入但背压排空失败（{e}）——不补发，请人工核对"
                        ));
                    }
                } else if sent < records.len() {
                    sleep(Duration::from_millis(families::CHUNK_GAP_MS));
                    if let Err(e) = watch.sample(handle) {
                        return Err(format!(
                            "INJECT_PARTIAL_WRITE: 正文该块已写入但判冻采样失败（{e}）——不补发，请人工核对"
                        ));
                    }
                }
            }
            Ok(0) => {
                return Err(if sent > 0 {
                    "INJECT_PARTIAL_WRITE: 正文部分块已写、下一块零写——写入事实不完整，不补发，请人工核对"
                        .into()
                } else {
                    "INJECT_ZERO_WRITE: 正文确定零写入，请重新读屏核对后重试（不用旧屏补发）".into()
                });
            }
            Ok(written) => {
                // 部分写（< chunk）：推进游标继续下一块（保留「已写部分」事实）
                sent += written as usize;
            }
            Err(e) if is_insufficient_buffer(&e) => {
                return Err(if sent > 0 {
                    "INJECT_PARTIAL_WRITE: 正文部分块已写、缓冲满——不盲重发，请人工核对".into()
                } else {
                    "INJECT_ZERO_WRITE: 正文确定零写入（缓冲暂满），请重新读屏核对后重试".into()
                });
            }
            Err(e) => {
                return Err(format!(
                    "INJECT_PARTIAL_WRITE: WriteConsoleInput 失败（0x{:08X}），可能已写部分字符——不补发",
                    e.code().0 as u32
                ));
            }
        }
    }
    Ok(())
}

/// 【第六轮 I2】批量正文草稿的**单锁单附加**读→验→写入口：与
/// [`read_verify_send_key_spec_deadline`] 同一纪律——一次取锁、一次 attach、
/// 同一 `CONOUT$` 读当前可见窗 → `verify(&screen)` → 仅验过后开 `CONIN$` 写正文
/// （不带提交回车）。**绝不使用缓存屏**：验证与写入在同一临界区的同一读屏上完成。
pub(crate) fn verify_and_inject_text_draft_spec_deadline(
    pid: u32,
    text: &str,
    spec: &FamilySpec,
    outer_deadline: Option<std::time::Instant>,
    verify: &dyn Fn(&[String]) -> Result<(), String>,
    pre_write: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    let _lock = console_lock_deadline(outer_deadline)?;
    let chars = text.chars().count();
    let local_deadline =
        Instant::now() + Duration::from_millis(families::inject_budget_ms(spec, chars));
    let deadline = outer_deadline.map_or(local_deadline, |outer| outer.min(local_deadline));
    let bp = families::use_backpressure(spec, chars);
    let body = text_records(text, &WinKeyLayout);
    let (_, release) = with_console(pid, false, Some(deadline), open_conout, |conout| {
        // 1) 同一临界区内重读当前可见窗并验证（零缓存屏）。
        let screen = read_window_lines(conout)?;
        verify(&screen)?;
        // 【第十六轮 C2 / T9 合流】最终屏 verify → pre_write（会话 spool Clear +
        // 有效截止）→ 首块写入，全部同一锁/附加内。
        pre_write()?;
        // pre_write 含文件 I/O：返回后按同一有效截止再查一次（T9 round 15）。
        if Instant::now() >= deadline {
            // 单码前缀：投递事实常量拼接，避免双码字面量（错误码门禁）。
            return Err(format!("{ERR_ZERO_WRITE}{DEADLINE_AFTER_PREWRITE_ZERO}"));
        }
        // 2) 验过后才打开 CONIN$ 写正文；写前紧邻绝对截止检查。
        // SAFETY: FFI 调用；conin 句柄在本闭包内无条件 CloseHandle
        let conin = match unsafe { open_conin() } {
            Ok(handle) => handle,
            Err(_) => {
                return Err("INJECT_ZERO_WRITE: 打开 CONIN$ 失败，确定未写入".into());
            }
        };
        // 【第八轮 I3】保留分块 + 背压，但**首次零写（Ok(0)/122）后不再用旧屏
        // 重写同块**；已写部分块 → 可能已写事实。
        let outcome = if Instant::now() >= deadline {
            Err(format!("{ERR_ZERO_WRITE}{DEADLINE_BEFORE_WRITE_ZERO}"))
        } else {
            paced_write_text_strict_checked(conin, &body, bp, deadline, pre_write)
        };
        // SAFETY: FFI 调用；conin 为本闭包刚打开的内核句柄
        unsafe {
            let _ = CloseHandle(conin);
        }
        outcome
    })?;
    if let Some(code) = release {
        log::error!("批量文本写入后控制台复位失败（0x{code:08X}）→ 写入事实保留，附加态不确定");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 第五轮复审 Important 2：生产/测试共用的可控 IO + 时钟。测试在真实
    /// 调用点推进时钟（读行后、FreeConsole 后），断言生产内核不再启动下一次
    /// FFI——不是只测一个纯判据函数。
    struct TestIo {
        now: std::cell::RefCell<Instant>,
        calls: std::cell::RefCell<Vec<String>>,
        /// 第 n 次 read_row 后把时钟拨到 expire_to（模拟 FFI 耗时超窗）
        expire_after_row: std::cell::Cell<Option<usize>>,
        /// FreeConsole 返回后把时钟拨到 expire_to（模拟清理耗时超窗）
        expire_after_free_nth: std::cell::Cell<Option<usize>>,
        free_calls: std::cell::Cell<usize>,
        expire_to: std::cell::RefCell<Option<Instant>>,
        /// 前 n 次 free_console 返回失败（模拟释放失败证据，驱动一次重试）
        free_fail_count: std::cell::Cell<usize>,
        /// 第 n 次 free_console 返回失败（用于驱动探测后复位失败）
        free_fail_at: std::cell::RefCell<Vec<usize>>,
        /// 前 n 次 attach_console 返回失败（用于驱动祖先回退）
        attach_fail_count: std::cell::Cell<usize>,
        /// **实例内**「附加态不确定」标记（第八轮复审 Important 3）：不落进程全局，
        /// 并行用例互不干扰。
        uncertain: std::cell::Cell<bool>,
        /// **实例内**最终复位失败计数（供断言可观测性）。
        release_failures: std::cell::Cell<u64>,
    }

    impl TestIo {
        fn new(now: Instant) -> Self {
            Self {
                now: std::cell::RefCell::new(now),
                calls: std::cell::RefCell::new(Vec::new()),
                expire_after_row: std::cell::Cell::new(None),
                expire_after_free_nth: std::cell::Cell::new(None),
                free_calls: std::cell::Cell::new(0),
                expire_to: std::cell::RefCell::new(None),
                free_fail_count: std::cell::Cell::new(0),
                free_fail_at: std::cell::RefCell::new(Vec::new()),
                attach_fail_count: std::cell::Cell::new(0),
                uncertain: std::cell::Cell::new(false),
                release_failures: std::cell::Cell::new(0),
            }
        }
        fn call(&self, what: &str) {
            self.calls.borrow_mut().push(what.to_string());
        }
        fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }
        fn expire_after_row(&self, n: usize, at: Instant) {
            self.expire_after_row.set(Some(n));
            *self.expire_to.borrow_mut() = Some(at);
        }
        fn expire_after_free_nth(&self, n: usize, at: Instant) {
            self.expire_after_free_nth.set(Some(n));
            *self.expire_to.borrow_mut() = Some(at);
        }
        fn fail_next_free(&self, n: usize) {
            self.free_fail_count.set(n);
        }
        fn fail_free_at(&self, n: usize) {
            self.free_fail_at.borrow_mut().push(n);
        }
        fn fail_next_attach(&self, n: usize) {
            self.attach_fail_count.set(n);
        }
        fn is_uncertain(&self) -> bool {
            self.uncertain.get()
        }
        fn release_failures(&self) -> u64 {
            self.release_failures.get()
        }
    }

    impl ConsoleIo for TestIo {
        fn now(&self) -> Instant {
            *self.now.borrow()
        }
        fn free_console(&self) -> Result<(), u32> {
            self.call("free");
            self.free_calls.set(self.free_calls.get() + 1);
            if self.free_fail_count.get() > 0 {
                self.free_fail_count.set(self.free_fail_count.get() - 1);
                return Err(0x1234);
            }
            if self.free_fail_at.borrow().contains(&self.free_calls.get()) {
                return Err(0x1234);
            }
            if self.expire_after_free_nth.get() == Some(self.free_calls.get()) {
                if let Some(at) = *self.expire_to.borrow() {
                    *self.now.borrow_mut() = at;
                }
            }
            Ok(())
        }
        fn attach_console(&self, pid: u32) -> Result<(), u32> {
            self.call(&format!("attach:{pid}"));
            if self.attach_fail_count.get() > 0 {
                self.attach_fail_count.set(self.attach_fail_count.get() - 1);
                return Err(0x5678);
            }
            Ok(())
        }
        fn screen_info(&self, _handle: HANDLE) -> Result<CONSOLE_SCREEN_BUFFER_INFO, u32> {
            self.call("screen_info");
            Ok(CONSOLE_SCREEN_BUFFER_INFO {
                srWindow: windows::Win32::System::Console::SMALL_RECT {
                    Left: 0,
                    Top: 0,
                    Right: 3,
                    Bottom: 2, // 3 行，便于验证行间截止
                },
                ..Default::default()
            })
        }
        fn record_release_failure(&self) {
            self.release_failures.set(self.release_failures.get() + 1);
        }
        fn mark_unsafe_attach_state(&self) {
            self.uncertain.set(true);
        }
        fn attach_state_unknown(&self) -> bool {
            self.uncertain.get()
        }
        fn clear_unsafe_attach_state(&self) {
            self.uncertain.set(false);
        }
        fn read_row(&self, _handle: HANDLE, start: COORD, buf: &mut [u16]) -> Result<u32, u32> {
            self.call(&format!("row:{}", start.Y));
            for cell in buf.iter_mut() {
                *cell = b'x' as u16;
            }
            let n = self
                .calls()
                .iter()
                .filter(|c| c.starts_with("row:"))
                .count();
            if self.expire_after_row.get() == Some(n) {
                if let Some(at) = *self.expire_to.borrow() {
                    *self.now.borrow_mut() = at;
                }
            }
            Ok(buf.len() as u32)
        }
    }

    /// 第五轮复审 Important 2（行间截止，接生产共享内核）：第一行读完后时钟
    /// 越过绝对截止 → 内核必须丢弃超窗帧，且**不启动第二行**的 FFI。
    #[test]
    fn read_window_lines_stops_before_next_row_after_deadline() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(30);
        let io = TestIo::new(start);
        io.expire_after_row(1, deadline + Duration::from_nanos(1));
        let handle = HANDLE(std::ptr::null_mut());
        let err = read_window_lines_until_with(&io, handle, Some(deadline)).unwrap_err();
        assert!(
            err.contains("INJECT_DEADLINE_EXPIRED"),
            "超窗帧不得返回：{err}"
        );
        let calls = io.calls();
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("row:")).count(),
            1,
            "第一行之后超窗不得再启动下一行：{calls:?}"
        );
    }

    /// 第五轮复审 Important 1/2（FreeConsole 后过期，接生产共享内核）：
    /// FreeConsole 返回后时钟已越界 → 本体探测不得启动 AttachConsole；
    /// 目标解析立即失败且不取祖先链；首次释放已成功，跨过截止时不再做第二次
    /// 同步释放。最终附加路径走同一契约。
    #[test]
    fn attach_stops_after_free_console_when_deadline_passed() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(30);
        let io = TestIo::new(start);
        io.expire_after_free_nth(1, deadline + Duration::from_nanos(1));
        let chain = || vec![100u32, 200, 300];
        let err = resolve_target_until_with(&io, 100, Some(deadline), &chain).unwrap_err();
        assert!(
            err.contains("INJECT_DEADLINE_EXPIRED"),
            "FreeConsole 后超窗必须停止：{err}"
        );
        assert_eq!(
            io.calls(),
            vec!["free".to_string()],
            "不得启动本体/祖先附加或系统快照，且只做必要清理"
        );

        // 最终附加同缝：超窗后不调用 AttachConsole，并再做一次幂等清理。
        let io2 = TestIo::new(start);
        io2.expire_after_free_nth(1, deadline + Duration::from_nanos(1));
        assert!(matches!(
            attach_until_with(&io2, 100, Some(deadline)),
            AttachOutcome::Deadline
        ));
        assert_eq!(
            io2.calls(),
            vec!["free".to_string()],
            "首次释放已成功且尚未 attach：超窗后不得再做第二次同步释放，也不启动 AttachConsole"
        );
    }

    /// 统一清理契约：只有「首次释放失败」才允许第二次释放（明确错误码证据），
    /// 成功后续一次即可；释放两次都失败则带着 FreeFailed 放弃，绝不 attach。
    #[test]
    fn free_console_retry_only_on_observed_failure() {
        let io = TestIo::new(Instant::now());
        io.fail_next_free(1); // 首次释放失败，重试成功
        assert!(matches!(
            attach_until_with(&io, 100, None),
            AttachOutcome::Attached
        ));
        assert_eq!(
            io.calls(),
            vec![
                "free".to_string(),
                "free".to_string(),
                "attach:100".to_string()
            ],
            "重试仅由释放失败证据驱动"
        );

        let io2 = TestIo::new(Instant::now());
        io2.fail_next_free(2);
        assert!(matches!(
            attach_until_with(&io2, 100, None),
            AttachOutcome::FreeFailed(0x1234)
        ));
        assert_eq!(
            io2.calls(),
            vec!["free".to_string(), "free".to_string()],
            "两次释放均失败时不得启动 attach"
        );
    }

    /// 第六轮复审 Important 1：本体起始释放两次失败 → FreeFailed 立即退出，
    /// 绝不取系统快照、绝不探测祖先（祖先链缝一旦被调用就 panic）。
    #[test]
    fn free_failed_on_self_exits_without_ancestor_fallback() {
        let io = TestIo::new(Instant::now());
        io.fail_next_free(2);
        let err = resolve_target_until_with(&io, 100, None, &|| {
            panic!("释放失败不得触发祖先链快照/回退")
        })
        .unwrap_err();
        assert!(
            err.contains("INJECT_FREE_CONSOLE_FAILED"),
            "释放失败必须带错误码退出：{err}"
        );
        assert_eq!(
            io.calls(),
            vec!["free".to_string(), "free".to_string()],
            "两次释放均失败，零 attach、零快照"
        );
    }

    /// 第六轮复审 Important 1（祖先臂）：祖先起始释放两次失败同样立即退出，
    /// 不再继续探测更远的祖先。
    #[test]
    fn free_failed_on_ancestor_exits_without_further_fallback() {
        let io = TestIo::new(Instant::now());
        io.fail_next_attach(1); // 本体实际附加失败 → 进入祖先回退
        io.fail_free_at(2); // 祖先 probe 的起始释放失败
        io.fail_free_at(3); // 重试释放也失败 → FreeFailed
        let chain = || vec![100u32, 200, 300];
        let err = resolve_target_until_with(&io, 100, None, &chain).unwrap_err();
        assert!(err.contains("INJECT_FREE_CONSOLE_FAILED"), "{err}");
        assert_eq!(
            io.calls(),
            vec![
                "free".to_string(),
                "attach:100".to_string(),
                "free".to_string(),
                "free".to_string()
            ],
            "祖先释放失败后立即退出，不启动 attach:200"
        );
    }

    /// 第六轮复审 Important 2：探测附加成功后的复位首次失败 → 执行显式清理
    /// 重试（必要清理例外），但绝不报告成功；调用记录可验证清理策略。
    #[test]
    fn probe_release_failure_rejects_success_and_cleans_up() {
        let io = TestIo::new(Instant::now());
        io.fail_free_at(2); // 起始释放成功；探测后的复位首次失败
        let err =
            resolve_target_until_with(&io, 100, None, &|| panic!("探测已成功，不应进入祖先链"))
                .unwrap_err();
        assert!(
            err.contains("INJECT_ATTACH_RELEASE_FAILED"),
            "探测后释放失败不得报成功：{err}"
        );
        assert_eq!(
            io.calls(),
            vec![
                "free".to_string(),
                "attach:100".to_string(),
                "free".to_string(),
                "free".to_string(),
            ],
            "复位失败后必须显式重试清理一次"
        );

        // 祖先臂同契约。
        let io2 = TestIo::new(Instant::now());
        io2.fail_next_attach(1);
        io2.fail_free_at(3); // 本体释放成功 / 祖先起始释放成功 / 探测后复位失败
        let err2 =
            resolve_target_until_with(&io2, 100, None, &|| vec![100u32, 200, 300]).unwrap_err();
        assert!(err2.contains("INJECT_ATTACH_RELEASE_FAILED"), "{err2}");
        assert_eq!(
            io2.calls(),
            vec![
                "free".to_string(),
                "attach:100".to_string(),
                "free".to_string(),
                "attach:200".to_string(),
                "free".to_string(),
                "free".to_string(),
            ]
        );
    }

    /// 第八轮复审 Important 2（排空只读语义）：排空内核到点必须给出 `Ok(false)`
    /// （超时权威），`query` 不得被写入；释放故障由上层单独字段承载，不得改变
    /// 排空结论。这里直接驱动生产 `drain_pending_until`。
    #[test]
    fn drain_timeout_stays_false_even_if_release_fails() {
        let start = Instant::now();
        let io = TestIo::new(start);
        let deadline = start + Duration::from_millis(10);
        // 占用恒高于阈值 → 必然超时。**只在第二拍查询里推进假时钟**：第一拍仍
        // 未到截止（真实语义：至少查一次），第二拍越过截止后内核立即返回 false。
        let mut queries = 0usize;
        let drained = drain_pending_until(&io, deadline, || {
            queries += 1;
            if queries >= 2 {
                *io.now.borrow_mut() = deadline + Duration::from_nanos(1);
            }
            Ok(families::DRAIN_TO + 1)
        })
        .unwrap();
        assert!(!drained, "排空超时必须是 false（不得被任何清理结果反转）");
        assert_eq!(queries, 2, "第一拍未到点、第二拍到点→false（恰好两次查询）");

        // 生产合并 + 确认分流：drained=false 且复位失败 → 仍是超时（不得反转）。
        let merged = merge_drain_outcome(Ok(false), Err(0x1234)).unwrap();
        assert_eq!(merged, (false, Some(0x1234)), "超时必须原样保留");
        // 确认分流（生产函数）：false 恒为超时，且文案是投递超时。
        let verdict = super::super::confirm::drain_verdict_for_confirm(merged.0)
            .expect_err("确认分流必须判投递超时（不得因复位失败变成功）");
        assert_eq!(
            verdict,
            super::super::confirm::DELIVERY_TIMEOUT_MSG,
            "{verdict}"
        );

        // 一并验证 merge 的 true 侧：达标 + 复位失败仍为达标（故障独立）。
        let merged_ok = merge_drain_outcome(Ok(true), Err(0x5678)).unwrap();
        assert_eq!(merged_ok, (true, Some(0x5678)));
        assert!(super::super::confirm::drain_verdict_for_confirm(merged_ok.0).is_ok());
    }

    /// 排空达标：占用已低于阈值 → `Ok(true)`，不受复位故障影响（两者独立）。
    #[test]
    fn drain_success_is_true_independent_of_release_state() {
        let start = Instant::now();
        let io = TestIo::new(start);
        let deadline = start + Duration::from_secs(30);
        let drained = drain_pending_until(&io, deadline, || Ok(families::DRAIN_TO)).unwrap();
        assert!(drained, "占用 ≤ DRAIN_TO 必须判达标");
    }

    /// 第八轮复审 Important 3（隔离）：每个 `TestIo` 的不确定标记与复位失败计数
    /// 相互独立——一个实例置位不影响另一个实例。
    #[test]
    fn test_io_attach_state_is_per_instance() {
        let a = TestIo::new(Instant::now());
        let b = TestIo::new(Instant::now());
        assert!(!a.attach_state_unknown() && !b.attach_state_unknown());
        a.mark_unsafe_attach_state();
        a.record_release_failure();
        assert!(a.attach_state_unknown(), "a 置位后 a 应不确定");
        assert!(a.is_uncertain());
        assert_eq!(a.release_failures(), 1);
        assert!(!b.attach_state_unknown(), "b 不得受 a 影响（无全局污染）");
        assert_eq!(b.release_failures(), 0);
        a.clear_unsafe_attach_state();
        assert!(!a.attach_state_unknown());
    }

    /// 第七轮复审 Important 2：探测复位连续两次失败必须标记「附加态不确定」，
    /// 并保留两次错误码；下一次操作先做恢复释放，恢复失败则拒绝且零快照/零附加，
    /// 恢复成功才放行。
    #[test]
    fn probe_release_double_failure_marks_uncertain_and_blocks_until_recovered() {
        let io = TestIo::new(Instant::now());
        io.fail_free_at(2); // 探测后首次复位失败
        io.fail_free_at(3); // 重试释放也失败 → 不确定附加态
        let err =
            resolve_target_until_with(&io, 100, None, &|| panic!("探测已成功，不应进入祖先链"))
                .unwrap_err();
        assert!(err.contains("INJECT_ATTACH_RELEASE_FAILED"), "{err}");
        assert!(err.contains("首次=0x00001234"), "必须保留首次错误码：{err}");
        assert!(err.contains("重试=0x00001234"), "必须保留重试错误码：{err}");
        assert!(io.is_uncertain(), "连续失败必须标记不确定附加态");
        assert_eq!(
            io.calls(),
            vec!["free", "attach:100", "free", "free"]
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        );

        // 后续操作先走恢复释放；恢复也失败 → 拒绝且不取快照/不附加。
        io.fail_free_at(4);
        let err2 = resolve_target_until_with(&io, 100, None, &|| {
            panic!("不确定态未恢复前不得取快照/祖先")
        })
        .unwrap_err();
        assert!(err2.contains("INJECT_ATTACH_RELEASE_FAILED"), "{err2}");
        assert!(io.is_uncertain(), "恢复失败后仍为不确定态");

        // 恢复释放成功 → 清除标记并允许后续正常解析。
        let pid = resolve_target_until_with(&io, 100, None, &|| Vec::<u32>::new()).unwrap();
        assert_eq!(pid, 100);
        assert!(!io.is_uncertain(), "恢复成功后必须清除标记");
    }

    #[test]
    fn strict_write_keeps_submit_time_when_release_fails() {
        let io = TestIo::new(Instant::now());
        io.fail_free_at(1);
        let mut guard = AttachGuard::new(&io);
        assert_eq!(
            finish_strict_write(Ok(42_i64), &mut guard),
            Ok((42, Err(0x1234)))
        );
        assert!(io.is_uncertain());
        assert_eq!(io.release_failures(), 1);
    }

    /// 第七轮复审 Important 1：最终 AttachGuard 的显式复位失败必须可观测
    /// （计数 + 不确定标记），且 Drop 不重复释放。
    #[test]
    fn attach_guard_release_failure_is_observable_and_marks_uncertain() {
        let io = TestIo::new(Instant::now());
        io.fail_free_at(1);
        let mut guard = AttachGuard::new(&io);
        let code = guard.release().unwrap_err();
        assert_eq!(code, 0x1234);
        assert!(io.is_uncertain(), "复位失败必须标记不确定附加态");
        assert_eq!(io.release_failures(), 1, "复位失败计数必须可观测");
        assert_eq!(io.calls(), vec!["free".to_string()]);
        drop(guard); // 已显式释放：Drop 不得重复调用
        assert_eq!(io.calls(), vec!["free".to_string()]);
    }

    /// 真正进入祖先回退后再超时：本体附加失败 → 取祖先链 → 祖先探测的
    /// FreeConsole 返回后越界，必须停手，绝不启动任何祖先 AttachConsole。
    #[test]
    fn ancestor_fallback_stops_after_free_console_deadline() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(30);
        let io = TestIo::new(start);
        io.fail_next_attach(1); // 本体附加失败，进入祖先回退
        io.expire_after_free_nth(2, deadline + Duration::from_nanos(1));
        let chain = || vec![100u32, 200, 300];
        let err = resolve_target_until_with(&io, 100, Some(deadline), &chain).unwrap_err();
        assert!(
            err.contains("INJECT_DEADLINE_EXPIRED"),
            "祖先探测超窗必须停止：{err}"
        );
        assert_eq!(
            io.calls(),
            vec![
                "free".to_string(),
                "attach:100".to_string(),
                "free".to_string()
            ],
            "已尝试本体一次，祖先的 FreeConsole 后超窗即停止：{:?}",
            io.calls()
        );
    }

    /// 祖先游标：跳过本体 100 返回 200 后索引必须为 2；下一次调用返回 300。
    #[test]
    fn ancestor_cursor_advances_past_skipped_pid() {
        let chain = vec![100u32, 200, 300];
        let mut cursor = 0usize;
        assert_eq!(next_ancestor_from(&chain, &mut cursor, 100), Some(200));
        assert_eq!(cursor, 2, "跳过索引 0 的本体后游标应指向 2");
        assert_eq!(next_ancestor_from(&chain, &mut cursor, 100), Some(300));
        assert_eq!(cursor, 3, "第二次推进后游标应到链尾");
        assert_eq!(next_ancestor_from(&chain, &mut cursor, 100), None);
    }

    /// 第三轮复审遗留：逐行读取入口在截止已过时**不发起任何 FFI**。
    #[test]
    fn read_window_lines_until_expired_before_first_ffi() {
        let handle = HANDLE(std::ptr::null_mut());
        let past = Instant::now() - Duration::from_millis(1);
        let err = read_window_lines_until(handle, Some(past)).unwrap_err();
        assert!(
            err.contains("INJECT_DEADLINE_EXPIRED"),
            "截止前不得启动首行 FFI：{err}"
        );
    }

    /// 【复审 Important 4 / Critical 2】Windows 编排的可替换读写端单测：
    /// 漂移屏 + verify 拒绝 → write 闭包一次都不调用（零键）。
    /// 与真实原语共用 `read_verify_send_orchestration`（非内核旁路）。
    #[test]
    fn read_verify_send_orchestration_drifted_screen_writes_nothing() {
        use std::cell::Cell;
        let writes = Cell::new(0usize);
        let drifted = vec!["? Which?".into(), "❯ 1. [x] Alpha".into()];
        let result = read_verify_send_orchestration(
            || Ok(drifted.clone()),
            &|screen| {
                assert_eq!(screen, &drifted);
                Err("focus_drift".into())
            },
            || {
                writes.set(writes.get() + 1);
                GatedWriteOutcome::Written
            },
        );
        assert_eq!(result.unwrap_err(), "focus_drift");
        assert_eq!(writes.get(), 0, "验不过 → 零写入");
    }

    /// 稳定屏：验过后 write 恰好执行一次（防过度拦截），且写事实=Written。
    #[test]
    fn read_verify_send_orchestration_stable_screen_writes_exactly_once() {
        use std::cell::Cell;
        let writes = Cell::new(0usize);
        let result = read_verify_send_orchestration(
            || Ok(vec!["? Which?".into(), "❯ 1. [ ] Alpha".into()]),
            &|_| Ok(()),
            || {
                writes.set(writes.get() + 1);
                GatedWriteOutcome::Written
            },
        );
        assert_eq!(result.unwrap(), GatedWriteOutcome::Written);
        assert_eq!(writes.get(), 1);
    }

    /// 【复审 Critical 2】首次零写 / 122（NotWritten）：编排不自动重试，
    /// 写闭包只执行一次；调用方必须重新读屏重验后才可重试。
    #[test]
    fn read_verify_send_orchestration_zero_write_no_retry() {
        use std::cell::Cell;
        let writes = Cell::new(0usize);
        let result = read_verify_send_orchestration(
            || Ok(vec!["? Which?".into(), "❯ 1. [ ] Alpha".into()]),
            &|_| Ok(()),
            || {
                writes.set(writes.get() + 1);
                GatedWriteOutcome::NotWritten
            },
        );
        assert_eq!(result.unwrap(), GatedWriteOutcome::NotWritten);
        assert_eq!(writes.get(), 1, "零写不自动重试（仅一次尝试）");
    }

    /// 【复审第二轮 Important 1】真实 FFI 的 122 是 HRESULT 0x8007007A，
    /// 必须归为 NotWritten（确定未写），不是裸 122 也不是 MayHaveWritten。
    #[test]
    fn classify_gated_write_real_hresult_122_is_not_written() {
        let hresult = HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0).0 as u32;
        assert_eq!(hresult, 0x8007_007A, "windows-rs 的真实 HRESULT 形态");
        assert_eq!(
            classify_gated_write(0, 2, Some(hresult)),
            GatedWriteOutcome::NotWritten
        );
        assert_eq!(
            classify_gated_write(0, 2, Some(ERROR_INSUFFICIENT_BUFFER.0)),
            GatedWriteOutcome::MayHaveWritten,
            "裸 122 不是 windows-rs FFI 形态——不得据此放行重试语义"
        );
    }

    /// 【复审第二轮 Important 1 / 用户要求】实际写前绝对截止检查：
    /// 暴露为纯函数判定，deadline 已过 → 零写入（write 闭包永不调用）。
    #[test]
    fn deadline_expired_before_write_never_writes() {
        use std::cell::Cell;
        let writes = Cell::new(0usize);
        let now = std::time::Instant::now();
        let expired = now - std::time::Duration::from_secs(1);
        let outcome = gated_write_before_deadline(now, expired, || {
            writes.set(writes.get() + 1);
            GatedWriteOutcome::Written
        });
        assert_eq!(outcome, GatedWriteOutcome::DeadlineExpired);
        assert_eq!(writes.get(), 0, "超时零写");
    }

    /// NotWritten → 重读+重验后第二次写（稳定屏）：恰好两次写，第二次 Written。
    #[test]
    fn read_verify_send_orchestration_retry_after_reread() {
        use std::cell::{Cell, RefCell};
        let writes = Cell::new(0usize);
        let reads: RefCell<Vec<usize>> = RefCell::new(Vec::new());
        let for_attempt = || {
            let n = writes.get();
            let s = vec!["? Which?".into(), format!("❯ 1. [ ] Alpha#{n}")];
            reads.borrow_mut().push(n);
            s
        };
        // 第 1 轮：读→验→zero write；调用方重读→验→写成功（模拟重新读屏重验）。
        let r1 = read_verify_send_orchestration(
            || Ok(for_attempt()),
            &|_| Ok(()),
            || {
                writes.set(writes.get() + 1);
                GatedWriteOutcome::NotWritten
            },
        );
        assert_eq!(r1.unwrap(), GatedWriteOutcome::NotWritten);
        let r2 = read_verify_send_orchestration(
            || Ok(for_attempt()),
            &|_| Ok(()),
            || {
                writes.set(writes.get() + 1);
                GatedWriteOutcome::Written
            },
        );
        assert_eq!(r2.unwrap(), GatedWriteOutcome::Written);
        assert_eq!(writes.get(), 2);
        assert_eq!(reads.borrow().as_slice(), &[0, 1], "每轮都重新读屏");
    }

    /// 【复审 Important 4】写事实分类：全写/零写/部分写/122 各自独立，
    /// MayHaveWritten 绝不退还为 NotWritten（不补发）。
    #[test]
    fn classify_gated_write_distinguishes_write_facts() {
        assert_eq!(classify_gated_write(2, 2, None), GatedWriteOutcome::Written);
        assert_eq!(
            classify_gated_write(0, 2, None),
            GatedWriteOutcome::NotWritten
        );
        assert_eq!(
            classify_gated_write(1, 2, None),
            GatedWriteOutcome::MayHaveWritten
        );
        assert_eq!(
            classify_gated_write(0, 2, Some(ERROR_INSUFFICIENT_BUFFER.0)),
            GatedWriteOutcome::NotWritten
        );
        assert_eq!(
            classify_gated_write(0, 2, Some(5)),
            GatedWriteOutcome::MayHaveWritten
        );
    }

    /// 【Critical 3】Windows 切档命令的「一次提交 Enter」必须**只**来自
    /// `inject_text_spec` 的内嵌提交：正文 records + 恰一组 enter_records。
    /// 调用方若再补发一次 enter（sleep 后盲发），本记录层断言即锁不住——
    /// 因此补一层「一次调用 = 一组提交」的纯函数证据（不碰真控制台）。
    #[test]
    fn submit_command_carries_exactly_one_enter_record_pair() {
        let layout = WinKeyLayout;
        let cmd = "/permissions";
        let body = text_records(cmd, &layout);
        let submit = enter_records(&layout);
        assert!(!body.is_empty(), "正文必须产生键事件");
        assert_eq!(submit.len(), 2, "一次提交 = 一对 down/up 事件");
        assert!(submit.iter().any(|r| r.down), "提交对必须含按下沿");
        assert!(submit.iter().any(|r| !r.down), "提交对必须含抬起沿");
        // 唯一提交 = 正文 + 一组 enter；若调用方再补一次 enter，就会在
        // api 层 recorded_keys 里出现第二个显式 "enter"（由下面的缝测试锁）。
        let mut composed = body;
        composed.extend(submit);
        assert_eq!(
            composed
                .iter()
                .filter(|r| r.vk == layout.vk_of('\r') && r.down)
                .count(),
            1,
            "整个写/提交序列里按下沿的提交键恰好一次（D20：不得双回车）"
        );
        // 草稿路径必须零提交记录（codex /permissions 提交键是 Tab，不是 Enter）。
        let draft = text_records(cmd, &layout);
        assert_eq!(
            draft
                .iter()
                .filter(|r| r.vk == layout.vk_of('\r') && r.down)
                .count(),
            0,
            "草稿注入不含提交回车——Tab 才由屏面判据到达后发一次"
        );
    }

    /// **CJK 文本注入活体探针**（2026-10-10 notes 复活批，实机诊断工具）：
    /// 对 `MAM_PROBE_PID` 指定的 codex 进程用**生产路径** `inject_text_spec` 打一段
    /// 中文（vk=0 字符流形态）+ 尾部回车——配合屏读 dump 验证三件事：①WriteConsoleInput
    /// 层实写数（PS 探针 ConIn.ps1 在 CJK 上封送炸 0x8007007A 写 0，Rust 平铺布局
    /// 是另一条路，须单独实证）；②crossterm 对 vk=0 中文事件收不收；③整链落卷。
    /// 跑法：`MAM_PROBE_PID=<codex pid> cargo test --lib cjk_text_inject_live_probe
    /// -- --ignored --nocapture`（前置：目标面板已开 notes 态——本探针会打字+回车提交）。
    #[ignore = "实机 CJK 注入探针：会向目标面板打字并回车提交（前置=MAM_PROBE_PID=<codex pid>）"]
    #[test]
    fn cjk_text_inject_live_probe() {
        let Some(pid) = std::env::var("MAM_PROBE_PID")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            eprintln!("未设 MAM_PROBE_PID——跳过（红线：只碰显式指定的进程）");
            return;
        };
        let spec = families::family_for("codex").unwrap();
        let stats = inject_text_spec(pid, "中文备注八字实测", &spec)
            .unwrap_or_else(|e| panic!("CJK 注入失败（生产路径）：{e}"));
        println!("CJK inject stats: {stats:?}——请配合 codex_question_live_probe dump 屏面核验");
    }

    /// P2-2 键域校验单测：域外键报错（不回退文本+回车），且**域校验必须在
    /// attach 之前快速失败**——假 pid 424242 不触发任何控制台附加（无真控制台
    /// 也可稳定跑，常规 cargo test 门禁内执行）。
    #[test]
    fn unknown_key_rejected() {
        let err =
            inject_key_spec(424242, "bad!", &families::family_for("codex").unwrap()).unwrap_err();
        assert!(err.contains("不支持的按键"));
    }

    /// E1⑤ Ctrl+C 黑名单（裁19）集成锁：`inject_key_spec("ctrl+c")` 在**域校验与
    /// 附加之前**拒绝（假 pid 不触控制台），报错含「禁注」与 opencode 危害点名。
    /// 还原动作（变异）：把 inject_key_spec 的黑名单前置删掉（等价日后域扩展时
    /// ctrl+c 漏网）→ 本测试先红（报错变成域文案或写入成功）。
    #[test]
    fn ctrl_c_rejected_before_domain_check() {
        let err = inject_key_spec(424242, "ctrl+c", &families::family_for("opencode").unwrap())
            .unwrap_err();
        assert!(err.contains("禁注"), "黑名单文案：{err}");
        assert!(
            err.contains("opencode"),
            "须点名 opencode 退出应用的危害：{err}"
        );
    }

    /// 族分派单测（Minor 4）：同一方向键名按族规格分流——A 族（claude，RawVt）
    /// 走 VT 字符流（vk=0 整条单批原子写），B 族（codex，Crossterm）走 VK+scan
    /// 键形态（VK_UP=0x26）。
    #[test]
    fn key_records_for_family_dispatch() {
        let claude = families::family_for("claude").unwrap();
        let up_vt = key_records_for("up", &claude).unwrap();
        assert!(up_vt.iter().all(|k| k.vk == 0)); // VT 字符流形态
        let codex = families::family_for("codex").unwrap();
        let up_vk = key_records_for("up", &codex).unwrap();
        assert_eq!(up_vk[0].vk, 0x26); // VK_UP 键形态
    }

    /// backspace 键契约（2026-09-23 斜杠命令纯净准则的执行原语）：VK_BACK=0x08
    /// 且 ch 携带 0x08（crossterm 解析 ueChar=0x08 → KeyCode::Backspace）、成对
    /// down/up、无修饰位。消费方 = codex 权限路编排段 0.5 的输入行清理。
    #[test]
    fn backspace_key_record_contract() {
        let codex = families::family_for("codex").unwrap();
        let recs = key_records_for("backspace", &codex).expect("backspace 在键域内");
        assert_eq!(recs.len(), 2, "成对 down/up");
        assert!(recs[0].down && !recs[1].down);
        assert!(
            recs.iter().all(|r| r.vk == 0x08 && r.ch == 0x08),
            "VK_BACK 且字符同码"
        );
        let flat: Vec<FlatKeyRecord> = recs.iter().map(Into::into).collect();
        assert!(
            flat.iter().all(|f| f.control_key_state == 0),
            "backspace 不带修饰位（SHIFT_PRESSED 仅 shift+tab）"
        );
    }

    /// shift+tab 组合键契约（2026-09-23 codex 模式组 toggle 改造的覆盖缺口补锁）：
    /// 键名分派命中 `shift_tab_records`（族无关特例）→ VK_TAB+ch=0 的成对 down/up，
    /// 且 `FlatKeyRecord` 转换携带 SHIFT_PRESSED 修饰位——B 族 crossterm 以
    /// `dwControlKeyState` 表达 Shift（戊探C 实机证据），丢修饰位 = 终端收到裸 Tab
    /// （自动补全而不是切模式）。还原动作：删 `From<&KeyRecordSpec>` 的修饰位置位
    /// 或 `key_records_for` 的特例分支 → 任一断言先红。
    #[test]
    fn shift_tab_records_carry_shift_modifier() {
        let codex = families::family_for("codex").unwrap();
        let recs = key_records_for("shift+tab", &codex).expect("shift+tab 在键域内");
        assert_eq!(recs.len(), 2, "成对 down/up");
        assert!(recs[0].down && !recs[1].down);
        assert!(
            recs.iter().all(|r| r.vk == 0x09 && r.ch == 0),
            "VK_TAB 无字符"
        );
        let flat: Vec<FlatKeyRecord> = recs.iter().map(Into::into).collect();
        assert!(
            flat.iter().all(|f| f.control_key_state == SHIFT_PRESSED),
            "两条记录都带 SHIFT_PRESSED"
        );
        assert_eq!(flat[0].virtual_key_code, 0x09);
        assert!(flat.iter().all(|f| f.unicode_char == 0));
    }

    /// WinKeyLayout 真 FFI 契约单测（无需目标控制台，常规 cargo test 可跑）：
    /// 不硬编码键位（规避键盘布局差异误报）——vk_of('a') 与 `VkKeyScanW('a')`
    /// 低字节直接对拍；另钉三条铁律：'\r' → VK_RETURN 契约、非 ASCII → 0
    /// 字符流口径、扫描码派生非 0。
    #[test]
    fn win_key_layout_ffi_contract() {
        let layout = WinKeyLayout;
        // 字符键：vk_of 与 VkKeyScanW 低字节对拍（非硬编码 0x41，布局无关）
        let vk_scan_a = unsafe { VkKeyScanW('a' as u16) };
        assert_ne!(vk_scan_a, -1); // 'a' 在真实键盘布局必可键入
        assert_eq!(layout.vk_of('a'), (vk_scan_a & 0xFF) as u16);
        // KeyLayout trait 契约：'\r' 必返 VK_RETURN(0x0D)
        assert_eq!(layout.vk_of('\r'), 0x0D);
        // 非 ASCII 一律 0（纯字符流口径，与 ConIn.ps1 一致）
        assert_eq!(layout.vk_of('我'), 0);
        // 扫描码派生：VK_RETURN 对应扫描码非 0
        assert!(layout.scan_of(0x0D) > 0);
    }

    /// Task 12 真 FFI 一跳集成测试（#[ignore]：需要弹真实 conhost 窗口，不在常规门禁跑）。
    /// 运行：`cargo test --lib inject::windows_console -- --ignored --nocapture`
    ///
    /// 拓扑口径（M6 实证 + 本机对照实验 2026-09-18）：测试进程直生 cmd（CREATE_NEW_CONSOLE）
    /// 的 AttachConsole 返回 0x80070005，而 conhost.exe cmd /k（PowerShell Start-Process
    /// 起手）拓扑下 attach cmd.exe 稳定成功——故本测试 shell 出 PowerShell 建立已证拓扑。
    /// 地面真值：向该 cmd 注入 `echo FFI-HOP-OK > hop.txt`，文件落盘 = 送达。
    #[test]
    #[ignore = "需要真实 conhost 窗口与外部进程，实机验证时以 --ignored 运行"]
    fn ffi_hop_injects_into_fresh_console_cmd() {
        use super::locate_and_inject;
        use std::process::Command;

        let work = std::env::temp_dir().join(format!("mam-ffi-hop-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        let hop = work.join("hop.txt");
        let _ = std::fs::remove_file(&hop);

        // 已证拓扑：conhost.exe cmd /k（挂在 work 目录）
        let script = format!(
            "Start-Process conhost.exe -ArgumentList 'cmd.exe','/k' -WorkingDirectory '{}'",
            work.display()
        );
        let st = Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .status()
            .expect("启动 powershell 失败");
        assert!(st.success(), "Start-Process 失败");
        std::thread::sleep(std::time::Duration::from_millis(3000));

        // 目标 pid：最新起的裸 cmd.exe（CommandLine 恰为 "cmd.exe"，排除其它业务进程）。
        // 查询落盘为 .ps1 执行——规避 Rust→PowerShell 的多层引号转义
        let finder = work.parent().unwrap().join("mam-ffi-hop-find.ps1");
        std::fs::write(
            &finder,
            // CommandLine 实为 "cmd.exe /k"（本测试独有形态，Exclude 其它业务进程）
            "(Get-CimInstance Win32_Process -Filter \"Name='cmd.exe'\" | Where-Object { $_.CommandLine -match 'cmd\\.exe /k$' } | Sort-Object CreationDate -Descending | Select-Object -First 1).ProcessId",
        )
        .unwrap();
        let find_pid = Command::new("powershell")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &finder.display().to_string(),
            ])
            .output()
            .expect("枚举 cmd pid 失败");
        let out = String::from_utf8_lossy(&find_pid.stdout).trim().to_string();
        let _ = std::fs::remove_file(&finder);
        println!("ffi-hop: target cmd pid={out}");
        let pid: u32 = out.parse().expect("cmd pid 解析失败");

        // 等 cmd 提示符就绪（读武装）
        std::thread::sleep(std::time::Duration::from_millis(1500));

        // 真 FFI 一跳：打字 + 回车（echo 重定向落盘）
        let result = locate_and_inject(pid, "echo FFI-HOP-OK > hop.txt");
        println!("ffi-hop: inject result={result:?}");

        // 等 cmd 执行落盘
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let content = std::fs::read_to_string(&hop).ok();
        println!("ffi-hop: hop.txt={content:?}");

        // 收尾：关掉探测窗口（按 pid 杀 cmd 与其 conhost 宿主）
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status();

        assert!(result.is_ok(), "注入应成功：{result:?}");
        assert!(
            content.map(|c| c.contains("FFI-HOP-OK")).unwrap_or(false),
            "hop.txt 应含 FFI-HOP-OK（地面真值）"
        );
    }

    // ===== Task 4 实机探测（占用监控 / 判冻回执 / 屏读层）=====
    // 两条测试均涉及真实控制台子进程（弹真实 conhost 窗口），按批次全局约束
    // 一律 #[ignore]——常规门禁只编译；实机真跑归 Task 12。测试只碰 temp 目录
    // 探测会话，结束 taskkill 清场，零接触真实 ~/.tuvis。

    /// 探测会话起手（复用 [`ffi_hop_injects_into_fresh_console_cmd`] 已证拓扑与
    /// pid 查找法，temp 目录）：PowerShell Start-Process conhost.exe cmd /k →
    /// 查找最新起的裸 cmd.exe（CommandLine 恰为 "cmd.exe /k"，本仓探测独有
    /// 形态，Exclude 其它业务进程）。pid 查询落盘 .ps1 执行——规避
    /// Rust→PowerShell 的多层引号转义（ffi_hop 实证做法）。
    fn spawn_probe_cmd(work: &std::path::Path, tag: &str) -> u32 {
        use std::process::Command;
        let script = format!(
            "Start-Process conhost.exe -ArgumentList 'cmd.exe','/k' -WorkingDirectory '{}'",
            work.display()
        );
        let st = Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .status()
            .expect("启动 powershell 失败");
        assert!(st.success(), "Start-Process 失败");
        std::thread::sleep(Duration::from_millis(3000));

        let finder = work.parent().unwrap().join(format!("mam-{tag}-find.ps1"));
        std::fs::write(
            &finder,
            "(Get-CimInstance Win32_Process -Filter \"Name='cmd.exe'\" | Where-Object { $_.CommandLine -match 'cmd\\.exe /k$' } | Sort-Object CreationDate -Descending | Select-Object -First 1).ProcessId",
        )
        .unwrap();
        let out = Command::new("powershell")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &finder.display().to_string(),
            ])
            .output()
            .expect("枚举 cmd pid 失败");
        let _ = std::fs::remove_file(&finder);
        let pid_text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        println!("{tag}: target cmd pid={pid_text}");
        pid_text.parse().expect("cmd pid 解析失败")
    }

    /// 清场：按 pid 连带杀 cmd 与其 conhost 宿主（ffi_hop 同款）。
    fn kill_probe(pid: u32) {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status();
    }

    /// Task 4 判冻回执探测（#[ignore]：需要真实 conhost 子进程，实机真跑归
    /// Task 12）。运行：`cargo test --lib inject::windows_console -- --ignored --nocapture`
    ///
    /// 流程（D8 裁决：不自动介入，判冻只报中文状态回执）：conhost cmd /k 拓扑 →
    /// 内部通道快速连写大批事件制造占用（背压模式块后排空，cmd 消费不及时即
    /// pending>0）→ 独立硬断言：健康消费者（conhost cmd 会正常消费）连写 4000
    /// 字符必须 `outcome.is_ok()`（C1 回归钉）——真冻结态依赖宿主选择
    /// 模式（写入成功 TUI 读不到），本探测无法确定性合成，真值验证归
    /// Task 12（§8.1 / §8.3）。
    #[test]
    #[ignore = "需要真实 conhost 窗口与外部进程，实机验证时以 --ignored 运行"]
    fn occ_stuck_reports_freeze_receipt_probe() {
        let work = std::env::temp_dir().join(format!("mam-occ-probe-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        let pid = spawn_probe_cmd(&work, "occ");
        // 等 cmd 提示符就绪（读武装）
        std::thread::sleep(Duration::from_millis(1500));

        // 单线程测试直调内部通道（无并发，锁纪律不适用）：
        // resolve → attach → guard → open_conin → 背压连写 4000 字符制造占用
        let target = resolve_target_until(pid, None).expect("resolve 目标失败");
        attach(target).expect("attach 目标失败");
        let guard = AttachGuard::new(&REAL_CONSOLE_IO);
        // SAFETY: 测试 FFI；句柄在下方无条件 CloseHandle
        let handle = unsafe { open_conin() }.expect("打开 CONIN$ 失败");
        let text = "x".repeat(4000);
        let records = text_records(&text, &WinKeyLayout);
        let outcome = paced_write(
            handle,
            &records,
            true,
            Instant::now() + Duration::from_secs(120),
        );
        println!("occ-probe: paced_write={outcome:?}");
        let after = query_pending(handle).unwrap_or(0);
        println!("occ-probe: pending after={after}");

        // SAFETY: FFI 收尾
        unsafe {
            let _ = CloseHandle(handle);
        }
        drop(guard); // FreeConsole 复位后再清场
        kill_probe(pid);

        // 独立硬断言：健康消费者（conhost cmd 会正常消费）连写 4000 字符必须 Ok
        // （逐样本下降口径下背压锯齿稳态窗口持续重置，不会误判冻结）。C1 回归钉：
        // 若健康消费者出现『选择模式』/『输入积压』Err = C1 回归（判冻口径破坏），
        // 本断言按设计转红。
        assert!(
            outcome.is_ok(),
            "健康消费者不应被误判冻结（『选择模式』/『输入积压』Err = C1 回归）：after={after} paced_write={outcome:?}"
        );
    }

    /// Task 4 屏读层探测（#[ignore]：需要真实 conhost 子进程，实机真跑归
    /// Task 12）。同拓扑 → 不带回车直发文本（tests 模块可直接调私有
    /// [`paced_write`] / [`text_records`]：attach→guard→open_conin→paced_write
    /// 不发 enter）→ [`read_input_tail`]\(pid, 16) 断言返回串含 "tail123"
    /// （屏读滞留输入行 = Task 5 确认层的确切用例）→ 补发 enter 清行 →
    /// taskkill 清场。
    #[test]
    #[ignore = "需要真实 conhost 窗口与外部进程，实机验证时以 --ignored 运行"]
    fn read_input_tail_returns_recent_chars() {
        let work = std::env::temp_dir().join(format!("mam-tail-probe-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        let pid = spawn_probe_cmd(&work, "tail");
        // 等 cmd 提示符就绪（读武装）
        std::thread::sleep(Duration::from_millis(1500));

        // 阶段①：直发文本，不发 enter（输入行滞留 = 屏读对象）
        {
            let target = resolve_target_until(pid, None).expect("resolve 目标失败");
            attach(target).expect("attach 目标失败");
            let guard = AttachGuard::new(&REAL_CONSOLE_IO);
            // SAFETY: 测试 FFI；句柄在下方无条件 CloseHandle
            let handle = unsafe { open_conin() }.expect("打开 CONIN$ 失败");
            let records = text_records("echo tail123", &WinKeyLayout);
            let outcome = paced_write(
                handle,
                &records,
                false,
                Instant::now() + Duration::from_secs(10),
            )
            .expect("直发文本失败");
            assert_eq!(outcome.written, records.len(), "全文应一次写完");
            // SAFETY: FFI 收尾
            unsafe {
                let _ = CloseHandle(handle);
            }
            drop(guard); // FreeConsole 复位——read_input_tail 需全新附加（单临界区互斥）
        }

        // 命中回显渲染余量
        std::thread::sleep(Duration::from_millis(500));

        // 阶段②：屏读（契约签名：自取 CONSOLE_OP 锁、自附加、CONOUT$ 读尾部）
        let tail = read_input_tail(pid, 16).expect("read_input_tail 失败");
        println!("tail-probe: read_input_tail(16)={tail:?}");
        assert!(
            tail.contains("tail123"),
            "输入行尾部屏读应含 tail123：{tail:?}"
        );

        // 阶段③：补发 enter 清行（提交滞留行，防探测残留挂输入行）
        {
            let target = resolve_target_until(pid, None).expect("resolve 目标失败(清行)");
            attach(target).expect("attach 目标失败(清行)");
            let guard = AttachGuard::new(&REAL_CONSOLE_IO);
            // SAFETY: 测试 FFI；句柄在下方无条件 CloseHandle
            let handle = unsafe { open_conin() }.expect("打开 CONIN$ 失败(清行)");
            let enter = enter_records(&WinKeyLayout);
            paced_write(
                handle,
                &enter,
                false,
                Instant::now() + Duration::from_secs(10),
            )
            .expect("补发 enter 失败");
            // SAFETY: FFI 收尾
            unsafe {
                let _ = CloseHandle(handle);
            }
            drop(guard);
        }

        kill_probe(pid);
    }
}
