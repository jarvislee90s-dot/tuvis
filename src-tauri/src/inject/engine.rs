//! 注入引擎（M7）：构造纯核（跨平台可测）+ macOS 执行层 + [`Injector`] 缝。
//!
//! ## 语义铁则（三通道注入形态，一律「打字+回车」，不用 paste-buffer）
//! - **tmux**：文本一律 `-l` 字面量发送（`send-keys -t <target> -l -- <text>`），
//!   杜绝以 `:` 开头的文本被 tmux 当作键名/命令前缀解析；回车单独一步
//!   `send-keys -t <target> Enter`（键名形态，与文本构成两连发）。
//! - **iTerm2**：`write text` 两步走——先 `tell s to write text "<escaped>" without newline`
//!   （纯文本、不带换行），再 `tell s to write text ""`（补回车）。
//! - **Terminal.app**：`do script "<escaped>" in t`（命中标签页本体，
//!   do script 自带回车；注意反斜杠/双引号转义，见 [`applescript_escape`]）。
//!
//! 构造与执行分离：本文件 `*Args` / `*Script` 纯函数全部跨平台 `pub` 可测
//! （Windows 上必须全过；脚本构造内部完成 AppleScript 转义，调用方传原文，
//! 避免执行层二次转义）；执行层按平台 cfg 装配——macOS 真实现（归回传清单
//! 实测复核）、Windows ConPTY 真实现（M9 Task 14，一跳验证归 Task 15/16）、
//! 其他平台兜底 Err。
//!
//! ## M9R 事件构造纯核（按族分支，M6R §8.1）
//!
//! 键事件统一由 [`KeyRecordSpec`]（vk + scan + UTF-16 字符 + down/up）描述，
//! 按 TUI 族分支构造（族表见 `super::families`）。字符事件构造通用口径（两族
//! 同规，不挂族分支）：正文非 ASCII 字符（CJK/emoji）一律 vk=0 纯字符流（M6R
//! 实证 vk=0 被消费，与现役 ConIn.ps1 口径一致）；族分支只决定控制键/方向键的
//! 事件形态：
//! - **A 族（claude/kimi/opencode，原生 VT 流）**：方向键走 [`vt_seq_records`]
//!   整条 VT 序列字符流（vk=0/scan=0，执行层须单批原子写）；
//! - **B 族（codex，crossterm）**：控制键/回车/方向键必须 VK+scan 键形态
//!   （B 族丢弃 vk=0 控制字符）——[`enter_records`] / [`control_records`] /
//!   [`vk_arrow_records`]。
//!
//! 键位映射走 [`KeyLayout`] 缝：Windows 真 FFI 实现是 `windows_console::WinKeyLayout`
//! （VkKeyScanW/MapVirtualKeyW，M6R §8.1），测试用假实现；纯核零平台 cfg，
//! Windows 上全绿可测。字符事件一律 keydown+keyup 成对构造，keyup 由各家执行层
//! 过滤/忽略（M6R F4 无双写）；回车独立提交（[`enter_records`]），正文不再特判
//! `\n`（上游 normalize 保证正文无裸换行）。

/// 键事件记录规格（纯层自有类型，不引 windows 类型）：`vk` 虚拟键码
/// （0 = 纯字符流形态）；`scan` 扫描码（[`KeyLayout::scan_of`] 派生，VK 形态
/// 事件必带——B 族 crossterm 以 VK+scan 为准）；`ch` UTF-16 code unit
/// （Windows UnicodeChar 口径）；`down` 按下（false 为抬起）。
pub struct KeyRecordSpec {
    pub vk: u16,
    pub scan: u16,
    pub ch: u16,
    pub down: bool,
}

/// 键位布局缝（M9R）：字符 → 虚拟键码、虚拟键码 → 扫描码。
/// Windows 真 FFI 实现 `windows_console::WinKeyLayout`（VkKeyScanW /
/// MapVirtualKeyW）；测试装配假实现。零平台 cfg——纯核跨平台可测。
pub trait KeyLayout {
    /// 字符 → 虚拟键码；真实布局对不可键入字符返回 0（调用方按纯字符流处理）。
    /// 实现必须对 `'\r'` 返回 VK_RETURN(0x0D)——`enter_records` 与
    /// `control_records("enter")` 的 VK 同源性依赖此约定。
    fn vk_of(&self, c: char) -> u16;
    /// 虚拟键码 → 扫描码（Windows：`MapVirtualKeyW(vk, MAPVK_VK_TO_VSC)`）。
    fn scan_of(&self, vk: u16) -> u16;
}

/// 单键 **down/up 成对**事件（M9R 纪律：字符/键事件一律成对构造，keyup 由各家执行层
/// 过滤/忽略——本模块五个构造函数共用的最小拼装单元，成对纪律只此一份）。
pub(crate) fn key_pair(vk: u16, scan: u16, ch: u16) -> [KeyRecordSpec; 2] {
    [
        KeyRecordSpec {
            vk,
            scan,
            ch,
            down: true,
        },
        KeyRecordSpec {
            vk,
            scan,
            ch,
            down: false,
        },
    ]
}

/// 文本 → 键事件序列（一律 keydown+keyup 成对，M9R 按字符分流构造）：
/// - **ASCII 字符** → VK 形态：`vk = layout.vk_of(c)`（真实布局不可键入时为 0）、
///   `scan = layout.scan_of(vk)`、`ch = c`；
/// - **非 ASCII 字符**（CJK/emoji）→ 纯字符流：`vk = 0, scan = 0`，按
///   `encode_utf16()` 逐 code unit 成对（`ch = unit`，代理对天然展开——
///   `ch: u16` 与 UTF-16 口径对齐）。真实布局下非 ASCII 一律走 vk=0 字符流，
///   与现役 ConIn.ps1 口径一致（M6R 实证 vk=0 被消费）。
///
/// 旧实现对 `\n` 特判 VK_RETURN 的逻辑**不再保留**：M9R 新架构回车独立提交
/// （[`enter_records`]），上游 normalize 保证正文无裸换行。
pub fn text_records(text: &str, layout: &dyn KeyLayout) -> Vec<KeyRecordSpec> {
    let mut records = Vec::new();
    for c in text.chars() {
        if c.is_ascii() {
            let vk = layout.vk_of(c);
            let scan = layout.scan_of(vk);
            records.extend(key_pair(vk, scan, c as u16));
        } else {
            // char::encode_utf16 写入栈上缓冲（单字符最长代理对 2 个 code unit）
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                records.extend(key_pair(0, 0, *unit));
            }
        }
    }
    records
}

/// 回车 → VK 形态事件对（三家统一，M6R F3：B 族丢弃 vk=0 控制字符）：
/// `vk = layout.vk_of('\r')`、`scan = layout.scan_of(vk)`、`ch = 0x0D`，
/// 成对 down/up（len = 2）。
pub fn enter_records(layout: &dyn KeyLayout) -> Vec<KeyRecordSpec> {
    let vk = layout.vk_of('\r');
    let scan = layout.scan_of(vk);
    Vec::from(key_pair(vk, scan, 0x0D))
}

/// shift+tab 组合键记录（批次丙 T6：模式切换的主键）。
///
/// **形态**：VK_TAB 键事件带 **SHIFT_PRESSED 修饰位**。Windows 控制台键事件用
/// `dwControlKeyState` 表达修饰键（不是单独的 VK_SHIFT 事件）——因此调用方需把
/// 本函数产出的记录映射到带修饰位的 INPUT_RECORD（见
/// `windows_console::key_records_for` 的 `"shift+tab"` 分支）。
/// `ch = 0`（组合键不产生字符）；成对 down/up。
pub fn shift_tab_records(layout: &dyn KeyLayout) -> Vec<KeyRecordSpec> {
    let vk = 0x09u16; // VK_TAB
    let scan = layout.scan_of(vk);
    Vec::from(key_pair(vk, scan, 0))
}

/// **键注入黑名单**（批次戊 E1⑤，裁19）：禁注键 → `Some(拒绝原因)`；域外/允许键
/// → `None`。独立于 [`control_records`] 的域校验**之前**执行——即使日后 ctrl+c 进了
/// 键域，黑名单仍拒绝（防回归的单点）。
///
/// - **`ctrl+c`**：opencode 一律禁注（实测=直接退出应用，会话全丢——用户 2026-09-22
///   裁决入词典 §6）；codex 的 Ctrl+C 仅「撤回」语义可用且未开放（产品撤回走 DB
///   retract，不经终端键）→ **全工具统一拒绝**。
/// - `ctrl+s`（kimi 立即插队条件项）：未复验前不进键域（维持排队制），未列黑名单
///   ——域校验天然拒绝；复验通过后按词典定案再动。
pub fn forbidden_key_reason(key: &str) -> Option<String> {
    if key == "ctrl+c" {
        Some(
            "Ctrl+C 已禁注（裁19：opencode 按下即退出应用；codex 撤回语义未开放，\
             产品撤回走队列撤回按钮）"
                .to_string(),
        )
    } else {
        None
    }
}

#[cfg(any(test, target_os = "macos"))]
fn codex_notes_after_draft(lines: &[String], text: &str) -> bool {
    lines
        .iter()
        .rposition(|line| {
            let (draft, marked) = crate::inject::dialog::strip_cursor_marker(line);
            marked && draft.trim() == text
        })
        .is_some_and(|draft| {
            lines[draft + 1..].iter().any(|line| {
                line.to_lowercase()
                    .contains(crate::inject::question::CODEX_NOTES_OPEN_FOOTER)
            })
        })
}

/// 确认命令位于当前输入区，而非历史输出或待处理交互。
#[cfg(any(test, target_os = "macos"))]
fn command_draft_matches(
    lines: &[String],
    text: &str,
    family: crate::inject::families::TuiFamily,
) -> bool {
    use crate::inject::families::TuiFamily;
    match family {
        TuiFamily::Crossterm => {
            let lowered = lines
                .iter()
                .map(|line| line.to_lowercase())
                .collect::<Vec<_>>();
            !codex_notes_after_draft(lines, text)
                && !crate::inject::mode::codex_approval_box_present(&lowered)
                && !crate::inject::mode::residual_overlay_present(lines)
                && !crate::inject::mode::screen_has_active_question("codex", lines)
                && crate::inject::mode::codex_composer_text(lines).as_deref() == Some(text)
        }
        TuiFamily::RawVt => {
            let Some(footer) = lines
                .iter()
                .rposition(|line| line.to_lowercase().contains("thinking"))
            else {
                return false;
            };
            if lines[footer + 1..].iter().any(|line| {
                let line = line.trim().to_lowercase();
                !line.is_empty() && !line.starts_with("context:")
            }) || crate::inject::mode::screen_has_active_question("kimi", lines)
            {
                return false;
            }
            let Some(bottom) = lines[..footer]
                .iter()
                .rposition(|line| !line.trim().is_empty())
            else {
                return false;
            };
            let edge = lines[bottom].trim();
            if !(edge.starts_with('╰') && edge.ends_with('╯') && edge.contains('─')) {
                return false;
            }
            let Some(top) = lines[..bottom].iter().rposition(|line| {
                let edge = line.trim();
                edge.starts_with('╭') && edge.ends_with('╮') && edge.contains('─')
            }) else {
                return false;
            };
            let interior = &lines[top + 1..bottom];
            interior.len() == 1
                && interior[0]
                    .trim()
                    .strip_prefix('│')
                    .and_then(|line| line.strip_suffix('│'))
                    .and_then(|line| line.trim().strip_prefix('>'))
                    .is_some_and(|draft| draft.trim() == text)
        }
    }
}

#[cfg(any(test, target_os = "macos"))]
fn wait_command_draft(
    mut read: impl FnMut() -> Option<Vec<String>>,
    mut settle: impl FnMut(),
    text: &str,
    family: crate::inject::families::TuiFamily,
    rounds: u32,
) -> bool {
    for index in 0..rounds.max(1) {
        let Some(lines) = read() else { return false };
        if command_draft_matches(&lines, text, family) {
            return true;
        }
        let lowered = lines
            .iter()
            .map(|line| line.to_lowercase())
            .collect::<Vec<_>>();
        if codex_notes_after_draft(&lines, text)
            || crate::inject::mode::codex_approval_box_present(&lowered)
            || crate::inject::mode::residual_overlay_present(&lines)
            || crate::inject::mode::screen_has_active_question("codex", &lines)
            || crate::inject::mode::screen_has_active_question("kimi", &lines)
            || lowered
                .iter()
                .any(|line| line.contains("run this command?"))
        {
            return false;
        }
        if index + 1 < rounds {
            settle();
        }
    }
    false
}

/// 控制键 → VK 形态事件对；**键域校验（P2-2）**：键域 = `"enter"`/`"esc"`/
/// `"tab"` + 单字符 ASCII 字母数字（审批键位 "y"/"1" 走这里）；域外（空串/
/// 多字符/非 ASCII）→ `None`。构造：enter/esc/tab/backspace → VK_RETURN/
/// VK_ESCAPE/VK_TAB/VK_BACK 且 ch 同码；单字符 → `vk = layout.vk_of(c)`、
/// `ch = c`；scan 一律 `layout.scan_of(vk)` 派生；成对 down/up。
///
/// `"shift+tab"`（批次丙 T6）**不在本函数**——它需要修饰位，走
/// [`shift_tab_records`]（执行层另分支）。本函数保持既有域不变（零回归）。
///
/// `"backspace"`（2026-09-23 新增）：**斜杠命令注入前置纯净准则**的执行原语——
/// 输入行残留逐字符删除（A 族写 `\u{0008}`=BS 字符、B 族 VK_BACK 键事件，
/// 两族语义一致；crossterm 把 ueChar=0x08 解析为 Backspace）。消费方=
/// `mode::run_codex_permission_stages` 段 0.5（屏读判残留→逐字符删→闭环验证）。
///
/// `"space"`（2026-09-24 新增）：claude 多选框切勾键（用户实机取证 2.1.278，见
/// `research/refs/phase2-消息注入/2026-09-24-claude多选多题键序-用户实机取证.md`）。
/// VK_SPACE+字符 0x20，与 enter/esc/tab 同形（跨族安全口径）。**全局键域扩展，
/// 唯一消费方是 `question::run_toggle_stages`**（闭环切勾——发前屏读定位焦点行、
/// 发后屏读校验勾选态翻转，形态不被消费即干净中止）。命名键而非放行裸 `" "`：
/// 空格不属 `is_ascii_alphanumeric`，且与既有控制键命名风格一致。
pub fn control_records(key: &str, layout: &dyn KeyLayout) -> Option<Vec<KeyRecordSpec>> {
    let (vk, ch) = match key {
        "enter" => (0x0Du16, 0x0Du16),     // VK_RETURN
        "esc" => (0x1Bu16, 0x1Bu16),       // VK_ESCAPE
        "tab" => (0x09u16, 0x09u16),       // VK_TAB
        "backspace" => (0x08u16, 0x08u16), // VK_BACK
        "space" => (0x20u16, 0x20u16),     // VK_SPACE（claude 多选切勾，2026-09-24）
        _ => {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphanumeric() => (layout.vk_of(c), c as u16),
                _ => return None, // 域外
            }
        }
    };
    let scan = layout.scan_of(vk);
    Some(Vec::from(key_pair(vk, scan, ch)))
}

/// VT 序列 → 整条字符流事件（A 族方向键等，M6R 定案）：按 `encode_utf16()`
/// 逐 code unit 成对 down/up，全部 `vk = 0, scan = 0, ch = unit`。
/// **执行层须整条单批原子写**（M6R：ESC 拆批会被 B 族当按键吃）。
pub fn vt_seq_records(seq: &str) -> Vec<KeyRecordSpec> {
    seq.encode_utf16()
        .flat_map(|unit| key_pair(0, 0, unit))
        .collect()
}

/// 方向键名 → VK+scan 键形态事件对（B 族方向键，M6R 定案）：`"up"`/`"down"`/
/// `"left"`/`"right"` → VK_UP(0x26)/VK_DOWN(0x28)/VK_LEFT(0x25)/VK_RIGHT(0x27)，
/// `ch = 0`、`scan = layout.scan_of(vk)`，成对 down/up（len = 2）；域外键名
/// → `None`。
pub fn vk_arrow_records(seq: &str, layout: &dyn KeyLayout) -> Option<Vec<KeyRecordSpec>> {
    let vk = match seq {
        "up" => 0x26u16,    // VK_UP
        "down" => 0x28u16,  // VK_DOWN
        "left" => 0x25u16,  // VK_LEFT
        "right" => 0x27u16, // VK_RIGHT
        _ => return None,
    };
    let scan = layout.scan_of(vk);
    Some(Vec::from(key_pair(vk, scan, 0)))
}

/// 构造 tmux 发送文本参数：`-l` 字面量 + `--` 终止选项解析。
pub fn tmux_send_args(target: &str, text: &str) -> Vec<String> {
    ["send-keys", "-t", target, "-l", "--", text]
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// 构造 tmux 回车参数：Enter 走键名（与文本字面量构成两连发）。
pub fn tmux_enter_args(target: &str) -> Vec<String> {
    ["send-keys", "-t", target, "Enter"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// 构造 tmux 单键参数：已知控制键走键名，其余用 `-l` 发送字面量。
pub fn tmux_key_args(target: &str, key: &str) -> Vec<String> {
    let named = match key {
        "enter" => return tmux_enter_args(target),
        "esc" => "Escape",
        "left" => "Left",
        "right" => "Right",
        "up" => "Up",
        "down" => "Down",
        "space" => "Space",
        "tab" => "Tab",
        "shift+tab" => "BTab",
        // 未知键名（含单字符）一律字面量，避免撞 tmux 键表
        _ => return tmux_send_args(target, key),
    };
    ["send-keys", "-t", target, named]
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// tmux pane 清单解析定位（P2-3 纯函数，跨平台可测）：每行
/// `#{pane_tty} #{session_name}:#{window_index}.#{pane_index}` 按空白切分，
/// **全路径相等**匹配（`pane_tty == tty`，杜绝 contains 前缀撞号——
/// `/dev/ttys100` 撞 `/dev/ttys1000`），命中返回 pane target。
/// 入参 tty 必须是 `/dev/` 全路径形态；裸后缀由执行层薄壳归一
/// （macOS 侧统一走 `crate::window::normalize_dev_tty`）。
pub fn parse_panes_find(lines: &[String], tty: &str) -> Option<String> {
    for line in lines {
        let mut parts = line.split_whitespace();
        if let (Some(pane_tty), Some(target)) = (parts.next(), parts.next()) {
            if pane_tty == tty {
                return Some(target.to_string());
            }
        }
    }
    None
}

/// AppleScript 字符串字面量转义：反斜杠→`\\`、引号→`\"`（先反斜杠后引号，
/// 顺序颠倒会把已转义内容的反斜杠再次转义，产生错误字面量）。裸换行/回车转义为
/// 字面 `\n`/`\r` 两字符——AppleScript 字符串字面量不允许裸换行，且归一后的载荷
/// 本就以字面 `\n` 语义上行（裁决 6），两处语义对齐。
pub fn applescript_escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

/// 运行态守卫（仓内 window/iterm.rs 既有约定）：App 未运行直接返回哨兵，
/// 杜绝 fallback 探测冷启动终端 App 抢焦点。
fn app_running_guard(process: &str) -> String {
    format!(
        r#"
        tell application "System Events"
            if not (exists process "{process}") then
                return "not found"
            end if
        end tell"#
    )
}

/// 构造 iTerm2 写入脚本：遍历窗口/tab/session 定位 TTY，两步写入
/// （文本 `without newline` + 空文本补回车）。`text` 为原文，内部完成转义。
/// tty 匹配为**全路径相等**（P2-3：`tty of s is "/dev/{suffix}"`，参数仍收
/// 后缀、脚本内补 `/dev/` 前缀——contains 有 ttys005 撞 ttys0050 的前缀撞号）。
pub fn iterm_write_script(tty_suffix: &str, text: &str) -> String {
    format!(
        r#"{guard}
        tell application "iTerm2"
            repeat with w in windows
                repeat with t in tabs of w
                    repeat with s in sessions of t
                        if tty of s is "/dev/{suffix}" then
                            tell s to write text "{text}" without newline
                            tell s to write text ""
                            return "found"
                        end if
                    end repeat
                end repeat
            end repeat
        end tell
        return "not found"
    "#,
        guard = app_running_guard("iTerm2"),
        suffix = tty_suffix,
        text = applescript_escape(text)
    )
}

#[cfg(target_os = "macos")]
fn iterm_text_only_script(tty_suffix: &str, text: &str) -> String {
    format!(
        r#"{guard}
        tell application "iTerm2"
            repeat with w in windows
                repeat with t in tabs of w
                    repeat with s in sessions of t
                        if tty of s is "/dev/{suffix}" then
                            tell s to write text "{text}" without newline
                            return "found"
                        end if
                    end repeat
                end repeat
            end repeat
        end tell
        return "not found""#,
        guard = app_running_guard("iTerm2"),
        suffix = tty_suffix,
        text = applescript_escape(text)
    )
}

/// 构造 iTerm2 单键脚本：已知控制键走按键动作，其余发送字面量（内部完成转义）。
/// tty 匹配为**全路径相等**（P2-3，同 [`iterm_write_script`]）。
pub fn iterm_send_key_script(tty_suffix: &str, key: &str) -> String {
    format!(
        r#"{guard}
        tell application "iTerm2"
            repeat with w in windows
                repeat with t in tabs of w
                    repeat with s in sessions of t
                        if tty of s is "/dev/{suffix}" then
                            select s
                            select t
                            set index of w to 1
                            activate
                            set ready to false
                            set sampled to false
                            repeat 20 times
                                set selectedTTY to tty of current session of current tab of current window
                                tell application "System Events" to set isFront to frontmost of process "iTerm2"
                                set sampled to true
                                if selectedTTY is "/dev/{suffix}" and isFront then
                                    set ready to true
                                    exit repeat
                                end if
                                delay 0.02
                            end repeat
                            if not ready then
                                if sampled then
                                    if selectedTTY is "/dev/{suffix}" and not isFront then return "focus mismatch app"
                                    if selectedTTY is not "/dev/{suffix}" and isFront then return "focus mismatch tty"
                                end if
                                return "focus mismatch ambiguous"
                            end if
                            if tty of current session of current tab of current window is not "/dev/{suffix}" then return "focus mismatch tty"
                            tell application "System Events"
                                if frontmost of process "iTerm2" is false then return "focus mismatch app"
                                {action}
                            end tell
                            tell application "System Events" to set isFront to frontmost of process "iTerm2"
                            if not isFront then return "focus drift"
                            if tty of current session of current tab of current window is not "/dev/{suffix}" then return "focus drift"
                            return "found"
                        end if
                    end repeat
                end repeat
            end repeat
        end tell
        return "not found"
    "#,
        guard = app_running_guard("iTerm2"),
        suffix = tty_suffix,
        action = key_action_line(key)
    )
}

/// 构造 Terminal.app 执行脚本：**遍历窗口全部标签页**（P2-4：后台标签页可达，
/// 旧实现只查窗口级 tty 漏掉后台标签），标签级 tty 全路径相等后
/// `do script ... in t` 命中标签页本体（do script 自带回车）。`text` 为原文，
/// 内部完成转义。
pub fn terminal_do_script(tty_suffix: &str, text: &str) -> String {
    format!(
        r#"{guard}
        tell application "Terminal"
            repeat with w in windows
                repeat with t in tabs of w
                    if tty of t is "/dev/{suffix}" then
                        do script "{text}" in t
                        set index of w to 1
                        return "found"
                    end if
                end repeat
            end repeat
        end tell
        return "not found"
    "#,
        guard = app_running_guard("Terminal"),
        suffix = tty_suffix,
        text = applescript_escape(text)
    )
}

/// 写前环境守卫的 awk 程序（`terminal_claude_guard_script` 内嵌，单行）。
///
/// 字段形态与 [`crate::inject::macos_console`] 的 `target_identity_collect` 一致：
/// 首列 TTY，尾部固定三列 `pgid tpgid stat`，第 2 列到 `NF-3` 是**本地化**的
/// `lstart`（英文 5 段、`zh_CN` 下 4 段，如 `五 12月/11 15:21:17 2026`），因此
/// 只能从右侧取后缀、不能写死列号。启动时间逐字比较（不与另一语言的字符串比较），
/// 并要求含 `:`（时刻）以拒绝缺时间的残缺字段。进程组须为正且相等，`stat` 须以
/// 状态字母起头、含 `+` 且不含 `T`/`Z`。
///
/// 契约是「核对可信的 `ps` 输出」而非「任意串都能判否」：因此还要求**恰好一条
/// 记录**（多行 / 空输入都不算核实成功），任一行不合形即整体否决——正常单 PID
/// 的 `ps` 只会产出一行，多行意味着管道被污染或目标已漂移。
#[cfg(target_os = "macos")]
const FOREGROUND_GUARD_AWK: &str = concat!(
    "BEGIN { count = 0 } ",
    "{ count++ } ",
    "NF < 8 { bad = 1; next } ",
    "{ obs = $2; for (i = 3; i <= NF - 3; i++) obs = obs \" \" $i; ",
    "if ($1 == tty && obs == started && obs ~ /:/",
    " && $(NF-2) ~ /^[0-9]+$/ && $(NF-1) ~ /^[0-9]+$/",
    " && $(NF-2) == $(NF-1) && $(NF-2)+0 > 0",
    " && $NF ~ /^[A-Z]/ && $NF ~ /[+]/ && $NF !~ /[TZ]/) ok = 1; else bad = 1 } ",
    "END { if (ok && !bad && count == 1) print \"bound\" }"
);

/// 草稿前和唯一一次提交前都核对原标签、前台进程及完整输入区。
#[cfg(target_os = "macos")]
fn terminal_claude_guard_script(
    pid: u32,
    tty_suffix: &str,
    start: &str,
    host_pid: i32,
    submit: bool,
    tail: &[&str],
) -> String {
    let shell_quote = |value: &str| format!("'{}'", value.replace('\'', "'\"'\"'"));
    let foreground_check = format!(
        "/bin/ps -p {pid} -o tty= -o lstart= -o pgid= -o tpgid= -o stat= | /usr/bin/awk -v tty={} -v started={} '{FOREGROUND_GUARD_AWK}'",
        shell_quote(tty_suffix),
        shell_quote(start),
    );
    let expected = tail
        .iter()
        .map(|line| format!("\"{}\"", applescript_escape(line)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"on verifyForeground()
            return do shell script "{foreground_check}"
        end verifyForeground
        {guard}
        set expectedLines to {{{expected}}}
        tell application "Terminal"
            repeat with w in windows
                set hits to (tabs of w whose tty is "/dev/{suffix}")
                if (count of hits) is 1 then
                    if (my verifyForeground()) is not "bound" then return "focus mismatch"
                    set screenText to get contents of (first tab of w whose tty is "/dev/{suffix}")
                    set observedLines to paragraphs of (screenText as text)
                    set pos to count of observedLines
                    repeat with j from (count of expectedLines) to 1 by -1
                        if j is (count of expectedLines) then
                            ignoring white space
                                repeat while pos > 0
                                    if item pos of observedLines is not "" then exit repeat
                                    set pos to pos - 1
                                end repeat
                            end ignoring
                        end if
                        if pos is 0 then return "focus mismatch"
                        set actualRow to item pos of observedLines
                        set expectedRow to item j of expectedLines
                        considering case, diacriticals, punctuation and white space
                            if actualRow does not start with expectedRow then return "focus mismatch"
                            if (length of actualRow) > (length of expectedRow) then
                                set extraText to text ((length of expectedRow) + 1) thru -1 of actualRow
                                ignoring white space
                                    if extraText is not "" then return "focus mismatch"
                                end ignoring
                            end if
                        end considering
                        set pos to pos - 1
                    end repeat
                    if tty of selected tab of front window is not "/dev/{suffix}" then return "focus mismatch tty"
                    tell application "System Events"
                        if (unix id of process "Terminal") is not {host_pid} or not (frontmost of process "Terminal") then return "focus mismatch app"
                    end tell
                    if tty of selected tab of front window is not "/dev/{suffix}" then return "focus mismatch tty"
                    considering case, diacriticals, punctuation and white space
                        if (contents of selected tab of front window as text) is not (screenText as text) then return "focus mismatch"
                    end considering
                    tell application "System Events"
                        if frontmost of process "Terminal" is false then return "focus mismatch app"
                        {action}
                    end tell
                    return "found"
                end if
            end repeat
        end tell
        return "not found"
    "#,
        guard = app_running_guard("Terminal"),
        suffix = tty_suffix,
        action = if submit { "keystroke return" } else { "" },
        foreground_check = applescript_escape(&foreground_check),
    )
}

/// 只在适配层折叠写入事实，写后漂移和启动后未知均不得重发。
#[cfg(target_os = "macos")]
fn mac_script_write(script: &str) -> Result<(), InjectFailure> {
    let run = crate::window::applescript::execute_key_applescript_with_deadline_observed(
        script,
        std::time::Instant::now() + std::time::Duration::from_secs(30),
    );
    run.result.map_err(|message| InjectFailure {
        message,
        fact: match run.fact {
            crate::inject::delivery_facts::WriteDispatchFact::NotStarted => {
                InjectWriteFact::NotWritten
            }
            _ => InjectWriteFact::MayHaveWritten,
        },
    })
}

#[cfg(target_os = "macos")]
fn mac_gui_write(first: &str, fallback: impl FnOnce() -> String) -> Result<(), InjectFailure> {
    let _guard = gui_key_lock(None).map_err(|message| InjectFailure {
        message,
        fact: InjectWriteFact::NotWritten,
    })?;
    mac_gui_fallback(mac_script_write(first), || mac_script_write(&fallback()))
}

#[cfg(target_os = "macos")]
fn mac_gui_fallback(
    first: Result<(), InjectFailure>,
    fallback: impl FnOnce() -> Result<(), InjectFailure>,
) -> Result<(), InjectFailure> {
    match first {
        Err(e) if e.fact == InjectWriteFact::NotWritten && e.message == "Tab not found" => {
            fallback().map_err(|mut error| {
                if error.fact == InjectWriteFact::NotWritten && error.message == "Tab not found" {
                    error.message = "INJECT_TTY_LOCATE_FAIL: 未找到目标终端，本次未发送".into();
                }
                error
            })
        }
        result => result,
    }
}

/// 只核对输入框内的完整草稿。Terminal.app 折行会去掉行尾空格，
/// 只在实际折行处容许一个被折掉的空格，不匹配历史消息或仅匹配文件名。
#[cfg(target_os = "macos")]
fn claude_draft_tail<'a>(lines: &'a [String], text: &str) -> Option<Vec<&'a str>> {
    let footer = lines.len().checked_sub(1)?;
    let edge = lines.get(footer.checked_sub(1)?)?.trim();
    let bottom = if edge.chars().filter(|c| *c == '─').count() >= 4
        && edge.chars().all(|c| matches!(c, '─' | ' '))
    {
        footer - 1
    } else {
        footer
    };
    let start = lines[..bottom]
        .iter()
        .rposition(|row| row.starts_with('❯') || row.starts_with('>'))?;
    let top = start.checked_sub(1)?;
    let mut frame = vec![lines[top].clone(), "❯".into()];
    frame.extend_from_slice(&lines[bottom..]);
    if !crate::remote::api::macos_claude_approval_dismissed(&frame)
        || !super::confirm::turn_stopped_in_lines(lines)
        || text.is_empty()
    {
        return None;
    }
    let mut remaining = text;
    for (i, row) in lines[start..bottom].iter().enumerate() {
        let body = if i == 0 {
            row.strip_prefix(['❯', '>'])?
                .strip_prefix([' ', '\u{a0}'])?
        } else {
            row.strip_prefix("  ")?
        };
        if body.is_empty() {
            return None;
        }
        remaining = remaining.strip_prefix(body).or_else(|| {
            if i == 0 {
                return None;
            }
            // 仅允许附件标记的结构分隔空格被折行吞掉。路径、正文内部绝不猜。
            let consumed = &text[..text.len() - remaining.len()];
            let between = (consumed.ends_with("<image") || consumed.ends_with("<file"))
                && body.starts_with("path=\"");
            let before = body.starts_with("<image ")
                || body.starts_with("<file ")
                || matches!(body, "<image" | "<file");
            if !between && !before {
                return None;
            }
            remaining.strip_prefix(' ')?.strip_prefix(body)
        })?;
    }
    remaining
        .is_empty()
        .then(|| lines[top..].iter().map(String::as_str).collect())
}

#[cfg(target_os = "macos")]
pub(crate) fn send_after_claude_approval(
    pid: u32,
    text: &str,
    target: &crate::inject::macos_console::ScreenReadTarget,
) -> Result<(), InjectFailure> {
    use crate::inject::macos_console::{MacTerminalHost, ScreenReadTarget};
    use crate::window::applescript::execute_key_applescript_with_deadline as run;
    use std::time::{Duration, Instant};
    let unsent = |message: String| InjectFailure {
        message,
        fact: InjectWriteFact::NotWritten,
    };
    let uncertain = |message: String| InjectFailure {
        message,
        fact: InjectWriteFact::MayHaveWritten,
    };
    let MacTerminalHost::TerminalApp { .. } = &target.host else {
        return Err(unsent(
            "INJECT_TERMINAL_INPUT_REQUIRED: 请在终端手动输入".into(),
        ));
    };
    let deadline = Instant::now() + Duration::from_secs(12);
    let _guard = gui_key_lock(Some(deadline)).map_err(unsent)?;
    let suffix = target.identity.tty.trim_start_matches("/dev/");
    let bound = || ScreenReadTarget::current(pid).as_ref() == Some(target);
    if !bound() {
        return Err(unsent("INJECT_TARGET_DRIFT: 目标终端已变化".into()));
    }
    if !super::macos_draft::can_post() {
        return Err(unsent(
            "INJECT_ACCESSIBILITY_REQUIRED: 无法发送辅助功能事件".into(),
        ));
    }
    let host = super::macos_console::run_status_until(
        "/usr/bin/pgrep",
        &["-a".into(), "-x".into(), "Terminal".into()],
        deadline,
    )
    .map_err(unsent)?;
    let host_pid = host
        .stdout
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|p| host.success && *p > 0)
        .ok_or_else(|| unsent("INJECT_TARGET_DRIFT: Terminal 进程不唯一".into()))?;
    run(&terminal_focus_ready_script(suffix), deadline).map_err(unsent)?;
    let read = || super::macos_console::read_screen_lines_for_pid_until(pid, deadline);
    let lines = read()
        .filter(|lines| crate::remote::api::macos_claude_approval_dismissed(lines) && bound())
        .ok_or_else(|| unsent("INJECT_SCREEN_ABORT: 未确认空输入框".into()))?;
    let start = lines
        .iter()
        .rposition(|row| matches!(row.trim(), "❯" | ">"))
        .and_then(|i| i.checked_sub(1))
        .ok_or_else(|| unsent("INJECT_SCREEN_ABORT: 未找到输入框".into()))?;
    let tail = lines[start..]
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let script = |submit, rows: &[&str]| {
        terminal_claude_guard_script(pid, suffix, &target.identity.start, host_pid, submit, rows)
    };
    run(&script(false, &tail), deadline).map_err(unsent)?;
    // 写一次无回车正文。此后任何不确定都不能重发、回退 do script 或补按键。
    super::macos_draft::post_draft(host_pid, text).map_err(unsent)?;
    let until = (Instant::now() + Duration::from_secs(4)).min(deadline);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
        let Some(screen) = read() else { break };
        if !bound() {
            break;
        }
        if let Some(rows) = claude_draft_tail(&screen, text) {
            return run(&script(true, &rows), deadline).map_err(uncertain);
        }
    }
    Err(uncertain(
        "INJECT_SCREEN_ABORT: 未核实完整草稿，未按回车，请核对终端".into(),
    ))
}

/// 普通 Claude 正文只在已读屏绑定的宿主上走该宿主原有的文本协议。
#[cfg(target_os = "macos")]
pub(crate) fn send_plain_claude_to_bound_host(
    pid: u32,
    text: &str,
    target: &crate::inject::macos_console::ScreenReadTarget,
) -> Result<(), InjectFailure> {
    use crate::inject::macos_console::{MacTerminalHost, ScreenReadTarget};
    if matches!(&target.host, MacTerminalHost::TerminalApp { .. }) {
        return send_after_claude_approval(pid, text, target);
    }
    let _gui = if matches!(&target.host, MacTerminalHost::ITerm2 { .. }) {
        Some(gui_key_lock(None).map_err(|message| InjectFailure {
            message,
            fact: InjectWriteFact::NotWritten,
        })?)
    } else {
        None
    };
    let ready = crate::inject::macos_console::read_screen_lines_for_pid(pid)
        .as_deref()
        .is_some_and(crate::remote::api::macos_claude_approval_dismissed);
    if !ready || ScreenReadTarget::current(pid).as_ref() != Some(target) {
        return Err(InjectFailure {
            message: "INJECT_TARGET_DRIFT: 未确认原终端可输入，本次未发送".into(),
            fact: InjectWriteFact::NotWritten,
        });
    }
    match &target.host {
        MacTerminalHost::Tmux { pane_id } => {
            run_tmux(&tmux_send_args(pane_id, text)).map_err(|e| InjectFailure {
                message: format!("INJECT_TMUX_TEXT_FAIL: tmux 正文写入结果无法确认：{e}"),
                fact: InjectWriteFact::MayHaveWritten,
            })?;
            run_tmux(&tmux_enter_args(pane_id)).map_err(|e| InjectFailure {
                message: format!("INJECT_TMUX_ENTER_FAIL: tmux 提交回车结果无法确认：{e}"),
                fact: InjectWriteFact::MayHaveWritten,
            })
        }
        MacTerminalHost::ITerm2 { .. } => {
            let tty = target.identity.tty.trim_start_matches("/dev/");
            mac_script_write(&iterm_write_script(tty, text))
        }
        MacTerminalHost::TerminalApp { .. } => unreachable!(),
    }
}

/// 构造 Terminal.app 单键脚本（「activate + keystroke」变体，无 do-script
/// 单键等价形态；按键形态归回传清单实测复核）：**遍历窗口全部标签页**
/// （P2-4），命中后**先选后发**——`set selected tab of w to t` 拉起后台标签
/// → `set index` 置前 → activate → System Events keystroke。新版 activate
/// 在命中后才执行、且与 keystroke 零语句间隔——激活沉降存在时序竞争
/// （P2-4 实测项）；实机抖动则降级预案为 activate 后加 `delay 0.2`
/// （回传清单实测裁决，不在构造层预加）。
pub fn terminal_send_key_script(tty_suffix: &str, key: &str) -> String {
    format!(
        r#"{guard}
        tell application "Terminal"
            set found to false
            repeat with w in windows
                repeat with t in tabs of w
                    if tty of t is "/dev/{suffix}" then
                        set selected tab of w to t
                        set index of w to 1
                        set found to true
                        exit repeat
                    end if
                end repeat
                if found then exit repeat
            end repeat
            if found then
                activate
            end if
        end tell
        if found then
            set ready to false
            set sampled to false
            repeat 20 times
                tell application "Terminal" to set selectedTTY to tty of selected tab of front window
                tell application "System Events" to set isFront to frontmost of process "Terminal"
                set sampled to true
                if selectedTTY is "/dev/{suffix}" and isFront then
                    set ready to true
                    exit repeat
                end if
                delay 0.02
            end repeat
            if not ready then
                if sampled then
                    if selectedTTY is "/dev/{suffix}" and not isFront then return "focus mismatch app"
                    if selectedTTY is not "/dev/{suffix}" and isFront then return "focus mismatch tty"
                end if
                return "focus mismatch ambiguous"
            end if
            tell application "Terminal"
                if tty of selected tab of front window is not "/dev/{suffix}" then return "focus mismatch tty"
            end tell
            tell application "System Events"
                if frontmost of process "Terminal" is false then return "focus mismatch app"
                {action}
            end tell
            tell application "System Events" to set isFront to frontmost of process "Terminal"
            if not isFront then return "focus drift"
            tell application "Terminal"
                if tty of selected tab of front window is not "/dev/{suffix}" then return "focus drift"
            end tell
            return "found"
        else
            return "not found"
        end if
    "#,
        guard = app_running_guard("Terminal"),
        suffix = tty_suffix,
        action = key_action_line(key)
    )
}

/// 高影响按键（审批 Enter、模式/菜单确认键 enter/tab/1-9）：绑定路径上必须
/// 走「聚焦就绪 → Rust 侧复核 → 发键」两段式，杜绝单脚本 400ms ready 窗内
/// 接收者切换（CLI 退出、shell 接管同 tty）对发键不可见。
#[cfg(target_os = "macos")]
#[allow(dead_code, reason = "两段式拆分契约谓词，仅测试锁定高影响键集合")]
pub(crate) fn is_high_impact_key(key: &str) -> bool {
    matches!(key, "enter" | "tab")
        || (key.len() == 1 && key.as_bytes()[0].is_ascii_digit() && key != "0")
}

/// iTerm2 聚焦就绪脚本（两段式第一段）：只选 tab/session、activate 并等到
/// tty + 前台一致，**不含任何发键动作**。返回后由 Rust 侧 `current(pid)`
/// 重新校验前台进程组，再调 [`iterm_send_key_final_script`] 发键。
pub fn iterm_focus_ready_script(tty_suffix: &str) -> String {
    format!(
        r#"{guard}
        tell application "iTerm2"
            repeat with w in windows
                repeat with t in tabs of w
                    repeat with s in sessions of t
                        if tty of s is "/dev/{suffix}" then
                            select s
                            select t
                            set index of w to 1
                            activate
                            set ready to false
                            set sampled to false
                            repeat 20 times
                                set selectedTTY to tty of current session of current tab of current window
                                tell application "System Events" to set isFront to frontmost of process "iTerm2"
                                set sampled to true
                                if selectedTTY is "/dev/{suffix}" and isFront then
                                    set ready to true
                                    exit repeat
                                end if
                                delay 0.02
                            end repeat
                            if not ready then
                                if sampled then
                                    if selectedTTY is "/dev/{suffix}" and not isFront then return "focus mismatch app"
                                    if selectedTTY is not "/dev/{suffix}" and isFront then return "focus mismatch tty"
                                end if
                                return "focus mismatch ambiguous"
                            end if
                            if tty of current session of current tab of current window is not "/dev/{suffix}" then return "focus mismatch tty"
                            tell application "System Events"
                                if frontmost of process "iTerm2" is false then return "focus mismatch app"
                            end tell
                            return "found"
                        end if
                    end repeat
                end repeat
            end repeat
        end tell
        return "not found"
    "#,
        guard = app_running_guard("iTerm2"),
        suffix = tty_suffix
    )
}

/// iTerm2 发键脚本（两段式第二段）：保留原有 tty/前台守卫（发键前最后一道），
/// **不含 ready 等待循环**——等待已在 [`iterm_focus_ready_script`] 完成。
pub fn iterm_send_key_final_script(tty_suffix: &str, key: &str) -> String {
    format!(
        r#"{guard}
        tell application "iTerm2"
            repeat with w in windows
                repeat with t in tabs of w
                    repeat with s in sessions of t
                        if tty of s is "/dev/{suffix}" then
                            if tty of current session of current tab of current window is not "/dev/{suffix}" then return "focus mismatch tty"
                            tell application "System Events"
                                if frontmost of process "iTerm2" is false then return "focus mismatch app"
                                {action}
                            end tell
                            tell application "System Events" to set isFront to frontmost of process "iTerm2"
                            if not isFront then return "focus drift"
                            if tty of current session of current tab of current window is not "/dev/{suffix}" then return "focus drift"
                            return "found"
                        end if
                    end repeat
                end repeat
            end repeat
        end tell
        return "not found"
    "#,
        guard = app_running_guard("iTerm2"),
        suffix = tty_suffix,
        action = key_action_line(key)
    )
}

/// Terminal.app 聚焦就绪脚本（两段式第一段）：选 tab / activate / ready 循环，
/// 不含 keystroke；Rust 侧复核后才调 [`terminal_send_key_final_script`]。
pub fn terminal_focus_ready_script(tty_suffix: &str) -> String {
    format!(
        r#"{guard}
        tell application "Terminal"
            set found to false
            repeat with w in windows
                repeat with t in tabs of w
                    if tty of t is "/dev/{suffix}" then
                        set selected tab of w to t
                        set index of w to 1
                        set found to true
                        exit repeat
                    end if
                end repeat
                if found then exit repeat
            end repeat
            if found then
                activate
            end if
        end tell
        if found then
            set ready to false
            set sampled to false
            repeat 20 times
                tell application "Terminal" to set selectedTTY to tty of selected tab of front window
                tell application "System Events" to set isFront to frontmost of process "Terminal"
                set sampled to true
                if selectedTTY is "/dev/{suffix}" and isFront then
                    set ready to true
                    exit repeat
                end if
                delay 0.02
            end repeat
            if not ready then
                if sampled then
                    if selectedTTY is "/dev/{suffix}" and not isFront then return "focus mismatch app"
                    if selectedTTY is not "/dev/{suffix}" and isFront then return "focus mismatch tty"
                end if
                return "focus mismatch ambiguous"
            end if
            tell application "Terminal"
                if tty of selected tab of front window is not "/dev/{suffix}" then return "focus mismatch tty"
            end tell
            tell application "System Events"
                if frontmost of process "Terminal" is false then return "focus mismatch app"
            end tell
            return "found"
        else
            return "not found"
        end if
    "#,
        guard = app_running_guard("Terminal"),
        suffix = tty_suffix
    )
}

/// Terminal.app 发键脚本（两段式第二段）：保留原有 tty/前台守卫 + keystroke，
/// 不含 ready 等待循环。
pub fn terminal_send_key_final_script(tty_suffix: &str, key: &str) -> String {
    format!(
        r#"{guard}
        tell application "Terminal"
            set found to false
            repeat with w in windows
                repeat with t in tabs of w
                    if tty of t is "/dev/{suffix}" then
                        set found to true
                        exit repeat
                    end if
                end repeat
                if found then exit repeat
            end repeat
        end tell
        if found then
            tell application "Terminal"
                if tty of selected tab of front window is not "/dev/{suffix}" then return "focus mismatch tty"
            end tell
            tell application "System Events"
                if frontmost of process "Terminal" is false then return "focus mismatch app"
                {action}
            end tell
            tell application "System Events" to set isFront to frontmost of process "Terminal"
            if not isFront then return "focus drift"
            tell application "Terminal"
                if tty of selected tab of front window is not "/dev/{suffix}" then return "focus drift"
            end tell
            return "found"
        else
            return "not found"
        end if
    "#,
        guard = app_running_guard("Terminal"),
        suffix = tty_suffix,
        action = key_action_line(key)
    )
}

/// 单键动作行（iTerm2/Terminal 通用派发）：回车、Esc 和方向键走控制键；
/// 其余用 `keystroke "<key>"` 发送字面量（内部完成转义）。
fn key_action_line(key: &str) -> String {
    match key {
        "enter" => "keystroke return".to_string(),
        "esc" => "key code 53".to_string(),
        "left" => "key code 123".to_string(),
        "right" => "key code 124".to_string(),
        "up" => "key code 126".to_string(),
        "down" => "key code 125".to_string(),
        "space" => "keystroke \" \"".to_string(),
        "tab" => "key code 48".to_string(),
        "shift+tab" => "key code 48 using shift down".to_string(),
        _ => format!("keystroke \"{}\"", applescript_escape(key)),
    }
}

/// 注入失败时对正文写入的证据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InjectWriteFact {
    NotWritten,
    MayHaveWritten,
}

/// 【Critical 5 / T7】「读屏 → 逐项重验 → 发键」的平台无关内核。
///
/// Windows 的 [`crate::inject::windows_console::read_verify_send_key_spec_deadline`]
/// 把三个回调都装在**同一次 `CONSOLE_OP` 锁 + 同一 attach**里；此处把它们拆成
/// 可注入缝，使「验不过 → 零发键」在 macOS 门禁里也能单测（不靠实机 Windows）。
/// 契约：`verify` 返回 Err 时 `send` 闭包**从未被调用**（零键）。
#[cfg(test)]
pub(crate) fn read_verify_send_core<R, V, S>(read: R, verify: V, send: S) -> Result<(), String>
where
    R: FnOnce() -> Result<Vec<String>, String>,
    V: FnOnce(&[String]) -> Result<(), String>,
    S: FnOnce() -> Result<(), String>,
{
    let screen = read()?;
    verify(&screen)?;
    send()
}

/// 注入失败及执行层的写入事实。
#[derive(Debug)]
pub struct InjectFailure {
    pub message: String,
    pub fact: InjectWriteFact,
}

#[cfg(target_os = "macos")]
type ScreenVerifier<'a> = dyn Fn(&[String]) -> Result<(), String> + 'a;

/// 兼容 OpenCode 队列既有接口，所有通道共用同一写入事实。
pub type WriteEvidence = InjectWriteFact;
impl InjectWriteFact {
    #[allow(non_upper_case_globals)]
    pub const None: Self = Self::NotWritten;
    pub fn merge(self, other: Self) -> Self {
        if self == Self::MayHaveWritten || other == Self::MayHaveWritten {
            Self::MayHaveWritten
        } else {
            Self::None
        }
    }
}

/// 注入失败 + 结构化的写入证据（避免上层用错误子串猜测零写）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InjectError {
    pub message: String,
    pub write_evidence: WriteEvidence,
}

impl From<InjectFailure> for InjectError {
    fn from(failure: InjectFailure) -> Self {
        Self {
            message: failure.message,
            write_evidence: failure.fact,
        }
    }
}

impl InjectError {
    pub fn before_write(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            write_evidence: WriteEvidence::None,
        }
    }

    pub fn unknown(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            write_evidence: WriteEvidence::MayHaveWritten,
        }
    }
}

/// 注入动作（供 [`Injector::inject_action_evidence`] 统一分派）。
pub enum InjectAction<'a> {
    Text {
        text: &'a str,
        spec: &'a crate::inject::families::FamilySpec,
    },
    Draft {
        text: &'a str,
        spec: &'a crate::inject::families::FamilySpec,
    },
    Key {
        key: &'a str,
        spec: &'a crate::inject::families::FamilySpec,
    },
}

/// 注入器缝（M7）：定位会话进程所在终端并注入文本/按键。
/// 生产装配 [`RealInjector`]；测试可替换实现。
pub trait Injector: Send + Sync {
    fn name(&self) -> &'static str {
        "real"
    }
    fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String>;
    #[cfg(target_os = "macos")]
    fn requires_bound_target(&self) -> bool {
        false
    }
    /// 测试时允许脚本屏按读取次数推进，真实等待和绝对截止仍由生产轮询内核管理。
    #[cfg(test)]
    fn settle_mode_readback_for_test(&self, delay: std::time::Duration) {
        std::thread::sleep(delay);
    }

    /// **测试面缝**（B2.3 复审）：注入器已写入该 pid 的正文序（尝试序）。
    /// queue 测试的 `message_source` 假体用它模拟「会话文件随注入增长」——
    /// 使基线确认链在内存夹具里可驱动；生产实现不覆写（恒空，零行为）。
    #[cfg(test)]
    fn injected_bodies_for_test(&self, _pid: u32) -> Vec<String> {
        Vec::new()
    }
    /// **原始通道派发**（不带黑名单）：macOS 三通道 / Windows ConPTY / 测试假体。
    /// 生产与测试一律经 [`Injector::locate_and_send_key`] 入口进入，不直接调本方法。
    fn locate_and_send_key_inner(&self, pid: u32, key: &str) -> Result<(), String>;

    /// 单键注入**引擎入口**（#79 上提，2026-10-14）：键黑名单先于一切通道派发。
    /// 此前黑名单只在 Windows `inject_key_spec` 生效，macOS 传统 locate 链
    /// （tmux/iTerm2/Terminal）不经过它——裁19 的纵深缺口；上提后两平台与全部
    /// 测试假体同受检，黑名单**本体仍单点** = [`forbidden_key_reason`]
    /// （Windows 通道内的那次调用保留为纵深第二道，不承担唯一性）。
    fn locate_and_send_key(&self, pid: u32, key: &str) -> Result<(), String> {
        if let Some(reason) = forbidden_key_reason(key) {
            return Err(reason);
        }
        self.locate_and_send_key_inner(pid, key)
    }

    /// spec 感知注入（M9R，跨任务接口契约）：queue 驱动的 flush 必须能把
    /// opencode 等慢消费者族规格送达引擎。默认实现忽略 spec、委托旧方法
    /// （macOS 三通道按自身节奏、假注入器不受影响）；Windows [`RealInjector`]
    /// 覆写两者把 spec 直送 `windows_console::inject_*_spec`。
    fn locate_and_inject_spec(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        let _ = spec;
        self.locate_and_inject(pid, text)
    }

    /// 无写入证据时保守视作可能已写入。
    fn locate_and_inject_spec_with_evidence(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), InjectFailure> {
        self.locate_and_inject_spec(pid, text, spec)
            .map_err(|message| InjectFailure {
                message,
                fact: InjectWriteFact::MayHaveWritten,
            })
    }

    /// **写入/复位分离版**（第八轮复审 Important 1）：`Ok(None)` = 写入成功且
    /// 复位正常；`Ok(Some(code))` = **写入已成功**、但控制台复位失败——调用方
    /// 必须保留派发/提交/防重语义并单独上报复位故障。`Err` = 未写入或写入失败。
    /// 默认实现（无平台复位概念的通道）直接把旧方法映射为 `Ok(None)`。
    fn locate_and_inject_spec_release(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, String> {
        self.locate_and_inject_spec(pid, text, spec).map(|()| None)
    }

    /// 同时保留正文写入事实与控制台复位结果。
    fn locate_and_inject_spec_release_fact(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, InjectFailure> {
        self.locate_and_inject_spec_release(pid, text, spec)
            .map_err(|message| InjectFailure {
                message,
                fact: InjectWriteFact::MayHaveWritten,
            })
    }

    /// 草稿路径的写入/复位分离版（默认同旧语义）。
    fn locate_and_inject_draft_spec_release(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, String> {
        self.locate_and_inject_draft_spec(pid, text, spec)
            .map(|()| None)
    }

    /// 按键路径的写入/复位分离版（默认同旧语义）。
    fn locate_and_send_key_spec_release(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, String> {
        self.locate_and_send_key_spec(pid, key, spec).map(|()| None)
    }

    /// **带结构化写入事实的按键路径**（P1 复审）：失败时返回
    /// [`InjectFailure`]，由平台层给出 `NotWritten` / `MayHaveWritten`——
    /// 调用方**不得**再按错误文案/错误码白名单推断是否已写。
    ///
    /// 默认实现（无平台结构化证据的通道）：保守按「可能已写」上报。
    /// Windows ConPTY 覆写为真实证据（写键前的探测复位失败 = `NotWritten`）。
    fn locate_and_send_key_spec_release_fact(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, InjectFailure> {
        self.locate_and_send_key_spec_release(pid, key, spec)
            .map_err(|message| InjectFailure {
                message,
                fact: InjectWriteFact::MayHaveWritten,
            })
    }

    /// **草稿注入能力**（B4 批量自由文本前置判据）：平台是否提供「打字入输入区但
    /// 不带提交回车」的通道。默认 false（macOS 三通道文本/回车绑定，无此原语）；
    /// Windows ConPTY 覆写 true。批量提交在**发任何键之前**据此明确停住，不得把
    /// 「平台无此通道」误报成 DEADLINE。
    fn supports_draft_injection(&self) -> bool {
        false
    }

    /// **草稿注入**（批次戊 E1② codex 插队键序第一步：打字入 composer 成草稿，
    /// **不带提交回车**——回车会把草稿直接提交，Tab 才是「入队」）。仅
    /// [`JumpSequence::DraftTabThenEsc`] 消费。默认实现报错（平台未提供无回车
    /// 形态：macOS 三通道里 tmux/iTerm 的文本/回车是绑定的两步，无法只做前半）；
    /// Windows ConPTY 通道覆写（[`crate::inject::windows_console::inject_text_draft_spec`]）。
    fn locate_and_inject_draft_spec(
        &self,
        _pid: u32,
        _text: &str,
        _spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        Err(
            "INJECT_WINDOWS_ONLY_DRAFT: 草稿注入（无提交回车）仅 Windows ConPTY 通道支持"
                .to_string(),
        )
    }

    /// **批量退格**（2026-10-04 计划反馈通道）：`count` 个 VK_BACK 一次通道
    /// 往返批量写入（纯删除键无逐键重绘耦合，探针见 windows_console 模块文档）。
    /// 默认实现报错（macOS 三通道无批量原语；唯一消费者 = 计划反馈编排的
    /// 清空草稿）；Windows ConPTY 通道覆写
    /// （[`crate::inject::windows_console::inject_backspaces_spec`]）。
    fn locate_and_send_backspaces_spec(
        &self,
        _pid: u32,
        _count: usize,
        _spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        Err("INJECT_WINDOWS_ONLY_BACKSPACE: 批量退格仅 Windows ConPTY 通道支持".to_string())
    }
    /// round 13：带**底层写前检查**的按键（检查在控制台/GUI 锁 + 目标核验之后、
    /// 首次写入之前；沿用同一绝对截止；不得取 DB 或会话锁）。默认实现丢弃检查。
    fn locate_and_send_key_spec_deadline_checked(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        let _ = pre_write;
        self.locate_and_send_key_spec_deadline(pid, key, spec, deadline)
    }
    /// 【P1】带**写前检查的文本注入（含隐式提交回车）**：`pre_write` 在平台锁 /
    /// 附加之后、正文首块与尾部回车块之前执行。默认实现保守拒绝（调用方不得
    /// 静默降级为无闸文本写入）。
    fn locate_and_inject_spec_checked(
        &self,
        _pid: u32,
        _text: &str,
        _spec: &crate::inject::families::FamilySpec,
        _pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        Err("INJECT_TEXT_CHECK_UNSUPPORTED: 该平台不支持带写前检查的文本注入".into())
    }

    /// round 13：带底层写前检查的草稿文本（同上）。
    fn locate_and_inject_draft_spec_deadline_checked(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        let _ = pre_write;
        self.locate_and_inject_draft_spec_deadline(pid, text, spec, deadline)
    }
    /// 带外层截止的按键；未实现的平台保守拒绝。
    fn locate_and_send_key_spec_deadline(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
    ) -> Result<(), String> {
        if deadline.is_some() {
            return Err("INJECT_DEADLINE_UNSUPPORTED".into());
        }
        self.locate_and_send_key_spec(pid, key, spec)
    }
    /// 【Critical 5 / T7】Windows 批量 space/数字键的「同锁读→验→发」原语。
    /// 默认实现保持保守拒绝（非 Windows / 测试假体不实现），调用方在拒绝时
    /// 必须零发键停住并回报原因——不得回退到「缓存屏判据 + 独立发键」旧路径。
    fn locate_and_send_key_verified_read(
        &self,
        _pid: u32,
        _key: &str,
        _spec: &crate::inject::families::FamilySpec,
        _deadline: Option<std::time::Instant>,
        _verify: &dyn Fn(&[String]) -> Result<(), String>,
        _pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        Err("INJECT_WINDOWS_ONLY_VERIFIED_KEY".into())
    }

    /// 成功表示按键已写入，复位失败单独携带；错误不能证明写入成功。
    fn locate_and_send_key_verified_read_release(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        verify: &dyn Fn(&[String]) -> Result<(), String>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<Option<u32>, String> {
        self.locate_and_send_key_verified_read(pid, key, spec, deadline, verify, pre_write)
            .map(|()| None)
    }

    #[cfg(target_os = "macos")]
    fn supports_bound_question_draft(
        &self,
        _target: &crate::inject::macos_console::ScreenReadTarget,
    ) -> bool {
        false
    }

    #[cfg(target_os = "macos")]
    fn locate_and_inject_bound_question_draft(
        &self,
        _pid: u32,
        _text: &str,
        _deadline: std::time::Instant,
        _target: &crate::inject::macos_console::ScreenReadTarget,
        _verify: &ScreenVerifier<'_>,
        _pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        Err("INJECT_ZERO_WRITE: terminal_input_required".into())
    }

    /// 【第六轮 I2】Windows 批量正文草稿的「同锁读→验→写」原语：读当前可见窗
    /// 验证活动编辑器与空草稿后，**在同一 attach+锁**内写入正文。默认保守拒绝；
    /// 调用方不得回退到「缓存屏判据 + 独立文本注入」旧路径。
    fn locate_and_inject_text_draft_verified_read(
        &self,
        _pid: u32,
        _text: &str,
        _spec: &crate::inject::families::FamilySpec,
        _deadline: Option<std::time::Instant>,
        _verify: &dyn Fn(&[String]) -> Result<(), String>,
        _pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        Err("INJECT_WINDOWS_ONLY_VERIFIED_TEXT".into())
    }

    #[cfg(target_os = "macos")]
    fn locate_and_send_key_bound_deadline(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        target: Option<&crate::inject::macos_console::ScreenReadTarget>,
    ) -> Result<(), String> {
        let _ = target;
        self.locate_and_send_key_spec_deadline(pid, key, spec, deadline)
    }

    /// 【第十四轮 C1 / 第十五轮 C3】**带写前检查的绑定目标发键**（macOS）：
    /// `pre_write` 必须在**目标核验 + GUI 锁 + 焦点就绪之后、实际发键脚本之前**
    /// 执行；命中即零写（未发任何键）。默认实现给测试假体用：**先检查再委托**
    /// （等价保守，绝不静默丢弃检查）；`RealInjector` 覆写为真实顺序。
    #[cfg(target_os = "macos")]
    #[expect(clippy::too_many_arguments, reason = "保留既有平台注入接口与校验边界")]
    fn locate_and_send_key_bound_deadline_checked(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        target: Option<&crate::inject::macos_console::ScreenReadTarget>,
        verify: Option<&ScreenVerifier<'_>>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        // 默认（测试假体）：无锁内屏读能力——显式丢弃 verify 并只做 pre_write
        // （绝不静默丢检查：pre_write 一定执行）。
        let _ = verify;
        pre_write()?;
        self.locate_and_send_key_bound_deadline(pid, key, spec, deadline, target)
    }

    /// **1A 窄桥**（trait 入口）：与 [`Self::locate_and_send_key_bound_deadline_checked`]
    /// 同一执行路径，额外把投递事实与请求内阶段上报给 `observer`。默认实现给测试
    /// 假体：先执行写前检查（写前拒绝 = `NotStarted`），再委托旧入口；结果事实按
    /// 「成功=Dispatched / 失败=UnknownAfterStart」保守上报——绝不按错误文本猜。
    #[cfg(target_os = "macos")]
    #[allow(
        private_interfaces,
        reason = "观察者 trait 仅 crate 内实现，方法仍经 pub Injector 分发"
    )]
    #[expect(clippy::too_many_arguments, reason = "保留既有平台注入接口与校验边界")]
    fn locate_and_send_key_bound_deadline_observed(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        target: Option<&crate::inject::macos_console::ScreenReadTarget>,
        verify: Option<&ScreenVerifier<'_>>,
        pre_write: &dyn Fn() -> Result<(), String>,
        observer: &dyn crate::inject::delivery_facts::DeliveryObserver,
    ) -> Result<(), String> {
        use crate::inject::delivery_facts::{DeliveryStage, StageOutcome, WriteDispatchFact};
        let _ = verify;
        // 当次 FinalScript 阶段先重置为未进入（不用前一键结果；spawn 前不冒充
        // ZeroWrite），随后由当次 spawn/事实覆写。
        observer.stage(DeliveryStage::FinalScript, StageOutcome::NotEntered);
        if let Err(error) = pre_write() {
            observer.fact(WriteDispatchFact::NotStarted);
            return Err(error);
        }
        // 默认实现没有真实 spawn 位置：不起始报 Started（无真实 spawn 不冒充
        // 已调用）；终局仍由当次 fact 收口（失败保守 Unknown），阶段由
        // NotEntered 直接覆写为终局值。
        let result = self.locate_and_send_key_bound_deadline(pid, key, spec, deadline, target);
        let fact = match result {
            Ok(()) => WriteDispatchFact::Dispatched,
            Err(_) => WriteDispatchFact::UnknownAfterStart,
        };
        observer.stage(
            DeliveryStage::FinalScript,
            match fact {
                WriteDispatchFact::Dispatched => StageOutcome::Written,
                _ => StageOutcome::Unknown,
            },
        );
        observer.fact(fact);
        result
    }

    /// 【第十五轮 C3】绑定发键真实实现缝（可选写前检查）：`RealInjector` 覆写。
    /// 默认实现保守拒绝（测试假体不得静默绕过检查）。
    #[cfg(target_os = "macos")]
    #[doc(hidden)]
    #[expect(clippy::too_many_arguments, reason = "保留既有平台注入接口与校验边界")]
    fn bound_send_with_pre_write(
        &self,
        _pid: u32,
        _key: &str,
        _spec: &crate::inject::families::FamilySpec,
        _deadline: Option<std::time::Instant>,
        _target: Option<&crate::inject::macos_console::ScreenReadTarget>,
        _verify: Option<&ScreenVerifier<'_>>,
        _pre_write: Option<&dyn Fn() -> Result<(), String>>,
    ) -> Result<(), String> {
        Err("INJECT_TARGET_DRIFT: 绑定发键实现缺失".into())
    }

    #[cfg(target_os = "macos")]
    fn locate_and_inject_bound(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
        target: Option<&crate::inject::macos_console::ScreenReadTarget>,
    ) -> Result<(), String> {
        let _ = target;
        self.locate_and_inject_spec(pid, text, spec)
    }

    /// 带外层截止的无回车文本；未实现的平台保守拒绝。
    fn locate_and_inject_draft_spec_deadline(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
    ) -> Result<(), String> {
        if deadline.is_some() {
            return Err("INJECT_DEADLINE_UNSUPPORTED".into());
        }
        self.locate_and_inject_draft_spec(pid, text, spec)
    }
    fn locate_and_send_key_spec(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        let _ = spec;
        self.locate_and_send_key(pid, key)
    }

    /// **结构化写入证据入口**（Task 7a）：队列只按本方法的返回值判断是否存在
    /// 终端副作用，不再从错误字符串猜测。默认实现把既有方法错误保守标为
    /// `MayHaveWritten`；生产 [`RealInjector`] 按平台执行链覆盖。
    fn inject_action_evidence(
        &self,
        pid: u32,
        action: InjectAction<'_>,
    ) -> Result<(), InjectError> {
        match action {
            InjectAction::Text { text, spec } => self
                .locate_and_inject_spec_with_evidence(pid, text, spec)
                .map_err(InjectError::from),
            InjectAction::Draft { text, spec } => self
                .locate_and_inject_draft_spec(pid, text, spec)
                .map_err(InjectError::unknown),
            InjectAction::Key { key, spec } => self
                .locate_and_send_key_spec(pid, key, spec)
                .map_err(InjectError::unknown),
        }
    }
}

pub struct RealInjector;

// System Events 发键依赖全局焦点，仅串行化 GUI 按键；tmux 不经过此锁。
#[cfg(target_os = "macos")]
fn gui_key_lock(
    deadline: Option<std::time::Instant>,
) -> Result<std::sync::MutexGuard<'static, ()>, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if deadline.is_some_and(|end| std::time::Instant::now() >= end) {
        return Err("INJECT_SEND_NOT_STARTED: 按键进程未启动，本次未发送".into());
    }
    match LOCK.try_lock() {
        Ok(guard) => Ok(guard),
        Err(std::sync::TryLockError::Poisoned(error)) => Ok(error.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => {
            Err("INJECT_GUI_BUSY: 终端操作正忙，本次按键未发送".into())
        }
    }
}

/// macOS 执行层：tmux → iTerm2 → Terminal.app 三通道链式降级（HEAD 原顺序）。
///
/// 跨工具安全底线（2026-12-03 裁决）：只有前一通道**可证明零写入**（tmux 未命中
/// pane、AppleScript 明确返回 `Tab not found`）才允许换下一通道；一旦某通道执行了
/// 写语句而结果未知（tmux 命令失败、AppleScript 其它错误），立即返回
/// `MayHaveWritten`，禁止同次跨通道重发。HEAD 在 iTerm2 非 `Tab not found` 错误时
/// 会继续 Terminal.app；这里保守停止并如实报未知（不引入二次注入）。
#[cfg(target_os = "macos")]
impl Injector for RealInjector {
    fn requires_bound_target(&self) -> bool {
        true
    }

    fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
        self.locate_and_inject_spec_with_evidence(
            pid,
            text,
            &crate::inject::families::FALLBACK_SPEC,
        )
        .map_err(|failure| failure.message)
    }

    fn locate_and_inject_spec_with_evidence(
        &self,
        pid: u32,
        text: &str,
        _spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), InjectFailure> {
        let tty = crate::window::get_tty_for_pid(pid).map_err(|e| InjectFailure {
            message: format!("INJECT_TTY_LOCATE_FAIL: 定位终端失败：{}", e),
            fact: InjectWriteFact::NotWritten,
        })?;
        // tty 形如 /dev/ttys005（ps 也可能返回裸后缀）；iTerm2/Terminal 脚本
        // 收后缀、内部补 /dev/ 全路径相等匹配（P2-3）
        let suffix = tty.rsplit('/').next().unwrap_or(&tty);
        // ① tmux：命中 pane 则文本字面量 + 回车键名两连发。
        // 文本已发出而回车失败 = 半成功态：pane 输入行挂着无回车文本，不可再让
        // fallback 通道对同一会话重复注入（也不该诱导用户重试叠加）——立即返回 Err。
        if let Some(target) = find_tmux_pane(&tty) {
            match run_tmux(&tmux_send_args(&target, text)) {
                Ok(()) => {
                    return match run_tmux(&tmux_enter_args(&target)) {
                        Ok(()) => Ok(()),
                        Err(e) => Err(InjectFailure {
                            message: format!(
                            "INJECT_TMUX_ENTER_FAIL: tmux 回车失败（文本已入 pane，勿重试）：{}",
                            e
                        ),
                            fact: InjectWriteFact::MayHaveWritten,
                        }),
                    };
                }
                Err(e) => {
                    return Err(InjectFailure {
                        message: format!("INJECT_TMUX_TEXT_FAIL: tmux 文本注入失败：{}", e),
                        fact: InjectWriteFact::MayHaveWritten,
                    })
                }
            }
        }

        mac_gui_write(&iterm_write_script(suffix, text), || {
            terminal_do_script(suffix, text)
        })
    }

    fn locate_and_inject_spec_release_fact(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, InjectFailure> {
        self.locate_and_inject_spec_with_evidence(pid, text, spec)
            .map(|()| None)
    }

    fn supports_bound_question_draft(
        &self,
        target: &crate::inject::macos_console::ScreenReadTarget,
    ) -> bool {
        // 只验证了底层无回车输入。进程级事件不能锁定 tab，整卷回执也未验收。
        // GET、POST 和最终写入共用此闸门，不能把已有系统权限当成交付证据。
        const TERMINAL_APP_BATCH_DRAFT_VERIFIED: bool = false;
        if !TERMINAL_APP_BATCH_DRAFT_VERIFIED {
            return false;
        }
        matches!(
            target.host,
            crate::inject::macos_console::MacTerminalHost::TerminalApp { .. }
        ) && crate::inject::macos_draft::can_post()
    }

    fn locate_and_inject_bound_question_draft(
        &self,
        pid: u32,
        text: &str,
        deadline: std::time::Instant,
        target: &crate::inject::macos_console::ScreenReadTarget,
        verify: &ScreenVerifier<'_>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        use crate::inject::macos_console::ScreenReadTarget;
        let fail = |error: String| format!("INJECT_ZERO_WRITE: 写入前检查失败：{error}");
        if !self.supports_bound_question_draft(target) || text.chars().any(char::is_control) {
            return Err(fail("terminal_input_required".into()));
        }
        let _lock = gui_key_lock(Some(deadline)).map_err(fail)?;
        if ScreenReadTarget::current(pid).as_ref() != Some(target) {
            return Err(fail("target_changed".into()));
        }
        let suffix = target.identity.tty.trim_start_matches("/dev/");
        crate::window::applescript::execute_key_applescript_with_deadline(
            &terminal_focus_ready_script(suffix),
            deadline,
        )
        .map_err(fail)?;
        let frame = crate::inject::macos_console::read_screen_lines_for_pid_until(pid, deadline)
            .ok_or_else(|| fail("screen_unavailable".into()))?;
        verify(&frame).map_err(fail)?;
        let host = crate::inject::macos_console::run_status_until(
            "/usr/bin/pgrep",
            &["-a".into(), "-x".into(), "Terminal".into()],
            deadline,
        )
        .map_err(fail)?;
        let host_pid = host
            .stdout
            .trim()
            .parse::<libc::pid_t>()
            .ok()
            .filter(|pid| host.success && *pid > 0)
            .ok_or_else(|| fail("terminal_host_ambiguous".into()))?;
        let focus_check = format!(
            r#"
            tell application "Terminal"
                if tty of selected tab of front window is not "/dev/{suffix}" then return "focus mismatch tty"
            end tell
            tell application "System Events"
                if (unix id of process "Terminal") is not {host_pid} or not (frontmost of process "Terminal") then return "focus mismatch app"
            end tell
            return "found"
        "#
        );
        crate::window::applescript::execute_key_applescript_with_deadline(&focus_check, deadline)
            .map_err(fail)?;
        if ScreenReadTarget::current(pid).as_ref() != Some(target) {
            return Err(fail("target_changed".into()));
        }
        pre_write()?;
        crate::inject::macos_draft::post_draft(host_pid, text)
    }

    fn locate_and_send_key_spec_deadline_checked(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(deadline) = deadline else {
            return Err(
                "INJECT_TEXT_CHECK_UNSUPPORTED: 该通道无截止，无法保证写前检查在发键脚本之前执行——已拒绝发送"
                    .into(),
            );
        };
        // 单题问答的屏读已经绑定宿主。AppleScript 会先编译整个脚本，不能用
        // 运行时 not found 守卫规避未安装的 iTerm2 字典。
        let target = crate::inject::macos_console::ScreenReadTarget::current(pid);
        self.bound_send_with_pre_write(
            pid,
            key,
            spec,
            Some(deadline),
            target.as_ref(),
            None,
            Some(pre_write),
        )
    }

    fn locate_and_send_key_spec_deadline(
        &self,
        pid: u32,
        key: &str,
        _spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
    ) -> Result<(), String> {
        let Some(deadline) = deadline else {
            return self.locate_and_send_key(pid, key);
        };
        if let Some(reason) = forbidden_key_reason(key) {
            return Err(reason);
        }
        let mut ps = std::process::Command::new("ps");
        ps.args(["-p", &pid.to_string(), "-o", "tty="]);
        let output = crate::window::applescript::command_with_deadline(&mut ps, deadline)?;
        if !output.success {
            return Err("INJECT_TTY_LOCATE_FAIL".into());
        }
        let tty = output.stdout.trim().to_string();
        if tty.is_empty() || tty == "??" {
            return Err("INJECT_TTY_LOCATE_FAIL".into());
        }
        let mut list = std::process::Command::new("tmux");
        list.args(["list-panes", "-a", "-F", "#{pane_tty} #{pane_id}"]);
        let panes = crate::window::applescript::command_with_deadline(&mut list, deadline);
        if let Ok(output) = panes {
            if output.success {
                let lines = output
                    .stdout
                    .lines()
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                if let Some(target) =
                    parse_panes_find(&lines, &crate::window::normalize_dev_tty(&tty))
                {
                    let mut command = std::process::Command::new("tmux");
                    command.args(tmux_key_args(&target, key));
                    let output =
                        crate::window::applescript::command_with_deadline(&mut command, deadline)?;
                    return if output.success {
                        Ok(())
                    } else {
                        Err("INJECT_TMUX_KEY_FAIL".into())
                    };
                }
            }
        } else if std::time::Instant::now() >= deadline {
            return Err("INJECT_SEND_NOT_STARTED: 本次按键未发送（截止时间已到）".into());
        }
        let suffix = tty.rsplit('/').next().unwrap_or(&tty);
        let _guard = gui_key_lock(Some(deadline))?;
        match crate::window::applescript::execute_key_applescript_with_deadline(
            &iterm_send_key_script(suffix, key),
            deadline,
        ) {
            Ok(()) => Ok(()),
            Err(e) if e == "Tab not found" => {
                crate::window::applescript::execute_key_applescript_with_deadline(
                    &terminal_send_key_script(suffix, key),
                    deadline,
                )
            }
            Err(e) => Err(e),
        }
    }

    fn locate_and_send_key_bound_deadline(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        target: Option<&crate::inject::macos_console::ScreenReadTarget>,
    ) -> Result<(), String> {
        self.bound_send_with_pre_write(pid, key, spec, deadline, target, None, None)
    }

    fn locate_and_send_key_bound_deadline_checked(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        target: Option<&crate::inject::macos_console::ScreenReadTarget>,
        verify: Option<&ScreenVerifier<'_>>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        self.bound_send_with_pre_write(pid, key, spec, deadline, target, verify, Some(pre_write))
    }

    /// **1A 窄桥**：与 [`Self::locate_and_send_key_bound_deadline_checked`] 同一执行
    /// 路径，额外把投递事实与请求内阶段上报给 `observer`（生产 = 批量账本桥）。
    /// 旧入口保留并转调本方法（observer 为空），调用方 API 不变。
    #[cfg(target_os = "macos")]
    #[allow(
        private_interfaces,
        reason = "观察者 trait 仅 crate 内实现，方法仍经 pub Injector 分发"
    )]
    fn locate_and_send_key_bound_deadline_observed(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        target: Option<&crate::inject::macos_console::ScreenReadTarget>,
        verify: Option<&ScreenVerifier<'_>>,
        pre_write: &dyn Fn() -> Result<(), String>,
        observer: &dyn crate::inject::delivery_facts::DeliveryObserver,
    ) -> Result<(), String> {
        macos_bound_send_key_inner(
            pid,
            key,
            spec,
            deadline,
            target,
            verify,
            pre_write,
            Some(observer),
        )
    }

    /// 【第十五轮 C3】绑定发键真实实现：macOS GUI 先锁 + 焦点就绪 + 原目标复核，
    /// 之后才执行可选的写前检查（会话/实例 + Clear proof → spool 复查 + 截止），
    /// 最后发出**不等待/不换焦**的 final 按键脚本。既有 `Ok(())` 去重逻辑保留。
    fn bound_send_with_pre_write(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        target: Option<&crate::inject::macos_console::ScreenReadTarget>,
        verify: Option<&ScreenVerifier<'_>>,
        pre_write: Option<&dyn Fn() -> Result<(), String>>,
    ) -> Result<(), String> {
        macos_bound_send_key_inner(
            pid,
            key,
            spec,
            deadline,
            target,
            verify,
            &|| match pre_write {
                Some(pw) => pw(),
                None => Ok(()),
            },
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    /// 【P1】macOS 无「文本写入并可在脚本前插检查」的无锁通道：绑定路径由
    /// `locate_and_inject_bound`（自带 pre_write）承担；此 checked 入口保守拒绝，
    /// 调用方必须停住（不得降级为无闸文本注入）。
    fn locate_and_inject_spec_checked(
        &self,
        _pid: u32,
        _text: &str,
        _spec: &crate::inject::families::FamilySpec,
        _pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        Err(
            "INJECT_TEXT_CHECK_UNSUPPORTED: macOS 无带写前检查的无绑定文本通道——请走绑定目标路径或到终端输入"
                .into(),
        )
    }
    fn locate_and_inject_bound(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
        target: Option<&crate::inject::macos_console::ScreenReadTarget>,
    ) -> Result<(), String> {
        use crate::inject::macos_console::{MacTerminalHost, ScreenReadTarget};
        let target = target.ok_or("INJECT_TARGET_DRIFT: 终端目标不可核验，本次未发送")?;
        if ScreenReadTarget::current(pid).as_ref() != Some(target) {
            return Err("INJECT_TARGET_DRIFT: 终端目标已变化，本次未发送".into());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let draft_ready = || {
            wait_command_draft(
                || {
                    if std::time::Instant::now() >= deadline {
                        None
                    } else {
                        crate::inject::macos_console::read_screen_lines_for_pid(pid)
                    }
                },
                || {
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::timing::POLL_STEP_MS,
                    ))
                },
                text,
                spec.family,
                crate::inject::timing::poll_rounds(crate::inject::timing::MENU_POLL_TOTAL_MS),
            )
        };
        match &target.host {
            MacTerminalHost::Tmux { pane_id } => {
                let run = |args: &[String]| {
                    let mut command = std::process::Command::new("tmux");
                    command.args(args);
                    let output =
                        crate::window::applescript::command_with_deadline(&mut command, deadline)?;
                    if output.success {
                        Ok(())
                    } else {
                        Err("tmux send failed".to_string())
                    }
                };
                run(&tmux_send_args(pane_id, text)).map_err(|error| {
                    format!("INJECT_FOCUS_DRIFT_UNCERTAIN: 文本可能已送达，请核对终端：{error}")
                })?;
                if !draft_ready() {
                    return Err("INJECT_FOCUS_DRIFT_UNCERTAIN: 文本可能已输入，未确认输入区，未提交，请核对终端".into());
                }
                if ScreenReadTarget::current(pid).as_ref() != Some(target) {
                    return Err(
                        "INJECT_FOCUS_DRIFT_UNCERTAIN: 文本已发送但目标变化，请核对终端".into(),
                    );
                }
                run(&tmux_enter_args(pane_id)).map_err(|error| {
                    format!(
                        "INJECT_FOCUS_DRIFT_UNCERTAIN: 文本已发送但提交不确定，请核对终端：{error}"
                    )
                })
            }
            host => {
                let _guard = gui_key_lock(None)?;
                if ScreenReadTarget::current(pid).as_ref() != Some(target) {
                    return Err("INJECT_TARGET_DRIFT: 终端目标已变化，本次未发送".into());
                }
                let suffix = target
                    .identity
                    .tty
                    .rsplit('/')
                    .next()
                    .unwrap_or(&target.identity.tty);
                match host {
                    MacTerminalHost::ITerm2 { .. } => {
                        crate::window::applescript::execute_key_applescript_with_deadline(
                            &iterm_text_only_script(suffix, text),
                            deadline,
                        )?;
                        if !draft_ready() {
                            return Err("INJECT_FOCUS_DRIFT_UNCERTAIN: 文本可能已输入，未确认输入区，未提交，请核对终端".into());
                        }
                        if ScreenReadTarget::current(pid).as_ref() != Some(target) {
                            return Err(
                                "INJECT_FOCUS_DRIFT_UNCERTAIN: 文本已发送但目标变化，请核对终端"
                                    .into(),
                            );
                        }
                        crate::window::applescript::execute_key_applescript_with_deadline(&iterm_write_script(suffix, ""), deadline)
                            .map_err(|error| format!("INJECT_FOCUS_DRIFT_UNCERTAIN: 文本已发送但提交不确定，请核对终端：{error}"))
                    }
                    MacTerminalHost::TerminalApp { .. } => Err(
                        "INJECT_TERMINAL_INPUT_REQUIRED: 请在终端手动输入并提交命令，本次未发送"
                            .into(),
                    ),
                    MacTerminalHost::Tmux { .. } => unreachable!(),
                }
            }
        }
    }

    fn locate_and_send_key_inner(&self, pid: u32, key: &str) -> Result<(), String> {
        mac_send_key_evidence(pid, key).map_err(|e| e.message)
    }

    fn inject_action_evidence(
        &self,
        pid: u32,
        action: InjectAction<'_>,
    ) -> Result<(), InjectError> {
        match action {
            InjectAction::Text { text, spec } => self
                .locate_and_inject_spec_with_evidence(pid, text, spec)
                .map_err(InjectError::from),
            InjectAction::Draft { .. } => Err(InjectError::before_write(
                "INJECT_WINDOWS_ONLY_DRAFT: 草稿注入（无提交回车）仅 Windows ConPTY 通道支持",
            )),
            InjectAction::Key { key, .. } => {
                if let Some(reason) = forbidden_key_reason(key) {
                    return Err(InjectError::before_write(reason));
                }
                mac_send_key_evidence(pid, key)
            }
        }
    }
}

/// 定位 tty 与脚本用的后缀；定位失败 = 尚未触碰任何终端写入。
#[cfg(target_os = "macos")]
fn mac_tty_suffix(pid: u32) -> Result<(String, String), InjectError> {
    let tty = crate::window::get_tty_for_pid(pid).map_err(|e| {
        InjectError::before_write(format!("INJECT_TTY_LOCATE_FAIL: 定位终端失败：{e}"))
    })?;
    let suffix = tty.rsplit('/').next().unwrap_or(&tty).to_string();
    Ok((tty, suffix))
}

#[cfg(target_os = "macos")]
fn mac_send_key_evidence(pid: u32, key: &str) -> Result<(), InjectError> {
    let (tty, suffix) = mac_tty_suffix(pid)?;
    if let Some(target) = find_tmux_pane(&tty) {
        return match run_tmux(&tmux_key_args(&target, key)) {
            Ok(()) => Ok(()),
            Err(e) => Err(InjectError::unknown(format!(
                "INJECT_TMUX_KEY_FAIL: tmux 按键失败（结果未知，禁止换通道）：{e}"
            ))),
        };
    }
    mac_gui_write(&iterm_send_key_script(&suffix, key), || {
        terminal_send_key_script(&suffix, key)
    })
    .map_err(InjectError::from)
}

/// 在 tmux 全局 pane 列表中按 tty 定位 pane target（`session:win.pane`）。
/// tmux 不存在/无命中 → None。执行层薄壳（cfg macos）：清单获取复用
/// [`crate::window::tmux::list_panes_lines`]（P3 Task 7），匹配委托跨平台
/// 纯函数 [`parse_panes_find`]（P2-3 Task 9：全路径相等；ps 返回的裸后缀
/// 先归一为 `/dev/` 全路径——归一属执行层，纯函数只认全路径）。
#[cfg(target_os = "macos")]
fn find_tmux_pane(tty: &str) -> Option<String> {
    let lines = crate::window::tmux::list_panes_lines()?;
    parse_panes_find(&lines, &crate::window::normalize_dev_tty(tty))
}

/// 执行 tmux 子命令：status.success() 判定，失败携带 stderr。
#[cfg(target_os = "macos")]
fn run_tmux(args: &[String]) -> Result<(), String> {
    let output = std::process::Command::new("tmux")
        .args(args)
        .output()
        .map_err(|e| format!("INJECT_TMUX_SPAWN_FAIL: tmux 执行失败：{}", e))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "tmux 退出码 {:?}：{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Windows 执行层（M9R，Task 3 重写）：ConPTY 通道——进程级互斥 + RAII 复位 +
/// 自适应节流 + 真总预算（P1-1/P1-2/P2-1/P2-2），实现见
/// [`crate::inject::windows_console`]；真实一跳验证归 Task 12。
#[cfg(windows)]
impl Injector for RealInjector {
    fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
        crate::inject::windows_console::locate_and_inject(pid, text)
    }
    fn locate_and_send_key_inner(&self, pid: u32, key: &str) -> Result<(), String> {
        crate::inject::windows_console::locate_and_send_key(pid, key)
    }
    fn locate_and_inject_spec(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        // stats 本层不消费（Task 5 确认子集才读）；族规格送达执行层即达成本方法使命
        crate::inject::windows_console::inject_text_spec(pid, text, spec).map(|_| ())
    }
    fn locate_and_inject_spec_with_evidence(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), InjectFailure> {
        crate::inject::windows_console::inject_text_spec_with_evidence(pid, text, spec).map(|_| ())
    }
    fn locate_and_inject_spec_release(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, String> {
        crate::inject::windows_console::inject_text_spec_release(pid, text, spec)
    }
    fn locate_and_inject_spec_release_fact(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, InjectFailure> {
        crate::inject::windows_console::inject_text_spec_release_fact(pid, text, spec)
    }
    fn locate_and_inject_draft_spec_release(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, String> {
        crate::inject::windows_console::inject_text_draft_spec_release(pid, text, spec, None)
    }
    fn locate_and_send_key_spec_release(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, String> {
        crate::inject::windows_console::inject_key_spec_release(pid, key, spec, None)
            .map_err(|failure| failure.message)
    }
    fn locate_and_send_key_spec_release_fact(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, InjectFailure> {
        crate::inject::windows_console::inject_key_spec_release(pid, key, spec, None)
    }
    fn locate_and_inject_draft_spec(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        crate::inject::windows_console::inject_text_draft_spec(pid, text, spec).map(|_| ())
    }
    fn supports_draft_injection(&self) -> bool {
        true
    }
    fn locate_and_inject_draft_spec_deadline(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
    ) -> Result<(), String> {
        crate::inject::windows_console::inject_text_draft_spec_deadline(pid, text, spec, deadline)
            .map(|_| ())
    }
    fn locate_and_send_key_spec_deadline(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
    ) -> Result<(), String> {
        crate::inject::windows_console::inject_key_spec_deadline(pid, key, spec, deadline)
    }
    fn locate_and_send_key_spec_deadline_checked(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        crate::inject::windows_console::inject_key_spec_deadline_checked(
            pid, key, spec, deadline, pre_write,
        )
    }
    fn locate_and_inject_draft_spec_deadline_checked(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        crate::inject::windows_console::inject_text_draft_spec_deadline_checked(
            pid, text, spec, deadline, pre_write,
        )
        .map(|_| ())
    }
    fn locate_and_inject_spec_checked(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        crate::inject::windows_console::inject_text_spec_deadline_checked(
            pid, text, spec, pre_write,
        )
        .map(|_| ())
    }
    fn locate_and_send_key_spec(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        crate::inject::windows_console::inject_key_spec(pid, key, spec)
    }
    fn locate_and_send_backspaces_spec(
        &self,
        pid: u32,
        count: usize,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        crate::inject::windows_console::inject_backspaces_spec(pid, count, spec)
    }

    /// 【Critical 5 / T7】同一 `CONSOLE_OP` 锁 + 同一 attach 内
    /// 「读屏 → 逐项重验 → 发键」；验证不过 → 零键 + 明确漂移原因。
    fn locate_and_send_key_verified_read(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        verify: &dyn Fn(&[String]) -> Result<(), String>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        match self.locate_and_send_key_verified_read_release(pid, key, spec, deadline, verify, pre_write)? {
            None => Ok(()),
            Some(code) => Err(format!("INJECT_ATTACH_RELEASE_FAILED: 按键已写入但控制台复位失败（0x{code:08X}），请勿重发")),
        }
    }

    fn locate_and_send_key_verified_read_release(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        verify: &dyn Fn(&[String]) -> Result<(), String>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<Option<u32>, String> {
        crate::inject::windows_console::read_verify_send_key_spec_deadline(
            pid, key, spec, deadline, verify, pre_write,
        )
    }

    fn locate_and_inject_text_draft_verified_read(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
        verify: &dyn Fn(&[String]) -> Result<(), String>,
        pre_write: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        crate::inject::windows_console::verify_and_inject_text_draft_spec_deadline(
            pid, text, spec, deadline, verify, pre_write,
        )
    }
}

/// 其他平台兜底。
#[cfg(not(any(target_os = "macos", windows)))]
impl Injector for RealInjector {
    fn locate_and_inject(&self, _pid: u32, _text: &str) -> Result<(), String> {
        Err("INJECT_PLATFORM_UNSUPPORTED: 平台不支持".into())
    }
    fn locate_and_inject_spec_with_evidence(
        &self,
        _: u32,
        _: &str,
        _: &crate::inject::families::FamilySpec,
    ) -> Result<(), InjectFailure> {
        Err(InjectFailure {
            message: "INJECT_PLATFORM_UNSUPPORTED: 平台不支持".into(),
            fact: InjectWriteFact::NotWritten,
        })
    }
    fn locate_and_inject_spec_release_fact(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<Option<u32>, InjectFailure> {
        self.locate_and_inject_spec_with_evidence(pid, text, spec)
            .map(|()| None)
    }
    fn locate_and_send_key_inner(&self, _pid: u32, _key: &str) -> Result<(), String> {
        Err("INJECT_PLATFORM_UNSUPPORTED: 平台不支持".into())
    }
}

#[cfg(all(test, not(any(target_os = "macos", windows))))]
#[test]
fn unsupported_platform_release_proves_zero_write() {
    let failure = RealInjector
        .locate_and_inject_spec_release_fact(0, "test", &crate::inject::families::FALLBACK_SPEC)
        .unwrap_err();
    assert_eq!(failure.fact, InjectWriteFact::NotWritten);
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
/// 【T7 P1】**锁内新屏复核**：在已持有 GUI 锁、且调用方已复核目标未漂移之后，
/// 用生产屏读重读**同一目标**当前屏并执行不可变 BoundAction 的 verify。
///
/// 只读、不取 DB、不取会话锁（发键方已持会话读锁）。`verify=None`（非批量调用方）
/// 跳过；`verify=Some` 时屏读失败或 verify 拒绝 → 零写错误（绝不发旧屏键）。
fn verify_locked_screen(
    pid: u32,
    verify: Option<&ScreenVerifier<'_>>,
    observer: Option<&dyn crate::inject::delivery_facts::DeliveryObserver>,
) -> Result<(), String> {
    let Some(verify) = verify else {
        return Ok(());
    };
    use crate::inject::delivery_facts::{DeliveryStage, StageOutcome};
    let Some(lines) = crate::inject::macos_console::read_screen_lines_for_pid(pid) else {
        // **实际写入前**的明确零写：question.rs 的 batch_send_reason 把该前缀
        // 映射为 definitely_unsent（不发、不升 possibly），账本据此回落。
        if let Some(observer) = observer {
            observer.stage(DeliveryStage::LockedScreenClear, StageOutcome::ZeroWrite);
            // 1A 窄桥：锁内屏不可用发生在任何写入之前 —— typed fact 同步上报，
            // 批量账本只认此事实，不再靠错误文案回退分类。
            observer.fact(crate::inject::delivery_facts::WriteDispatchFact::NotStarted);
        }
        return Err("INJECT_SCREEN_ABORT: 锁内屏读不可用——未发任何键".into());
    };
    verify(&lines).map_err(|reason| {
        if let Some(observer) = observer {
            observer.stage(DeliveryStage::LockedScreenClear, StageOutcome::ZeroWrite);
            observer.fact(crate::inject::delivery_facts::WriteDispatchFact::NotStarted);
        }
        format!("INJECT_SCREEN_ABORT: 锁内最终屏漂移（{reason}）——未发任何键")
    })?;
    if let Some(observer) = observer {
        observer.stage(DeliveryStage::LockedScreenClear, StageOutcome::Ok);
    }
    Ok(())
}

/// 1A：聚焦就绪脚本失败（**脚本内无任何发键语句**）→ 零写 + 细分阶段。
#[cfg(target_os = "macos")]
fn report_focus_ready_failure(
    observer: Option<&dyn crate::inject::delivery_facts::DeliveryObserver>,
    run: &crate::window::applescript::KeyScriptRun,
) -> String {
    use crate::inject::delivery_facts::{DeliveryStage, FocusDenial, StageOutcome};
    if let Some(observer) = observer {
        let outcome = match run.focus_denial {
            Some(FocusDenial::TtyMismatch) => StageOutcome::TtyMismatch,
            Some(FocusDenial::AppNotFrontmost) => StageOutcome::AppNotFrontmost,
            Some(FocusDenial::Ambiguous) => StageOutcome::Ambiguous,
            None => StageOutcome::ZeroWrite,
        };
        observer.stage(DeliveryStage::TerminalTarget, outcome);
        observer.fact(crate::inject::delivery_facts::WriteDispatchFact::NotStarted);
    }
    match &run.result {
        Err(error) => format!("INJECT_FOCUS_UNVERIFIED: 终端聚焦就绪失败，本次按键未发送：{error}"),
        Ok(()) => {
            // 就绪脚本输出 found 也不代表已写；调用方随后会用锁内屏/目标复核继续。
            String::new()
        }
    }
}

/// 1A：final 发键脚本的结构化结果 → 阶段与事实 + 原错误。
#[cfg(target_os = "macos")]
fn report_final_script(
    observer: Option<&dyn crate::inject::delivery_facts::DeliveryObserver>,
    run: crate::window::applescript::KeyScriptRun,
) -> Result<(), String> {
    use crate::inject::delivery_facts::{DeliveryStage, StageOutcome, WriteDispatchFact};
    if let Some(observer) = observer {
        observer.fact(run.fact);
        let outcome = match run.fact {
            WriteDispatchFact::NotStarted => StageOutcome::ZeroWrite,
            WriteDispatchFact::Dispatched => StageOutcome::Written,
            WriteDispatchFact::UnknownAfterStart => StageOutcome::Unknown,
        };
        observer.stage(DeliveryStage::FinalScript, outcome);
    }
    run.result
}

/// 1A：写前闸（锁内 Clear/实例/截止）拒绝 → 零写阶段 + 事实。
#[cfg(target_os = "macos")]
fn report_pre_write(
    observer: Option<&dyn crate::inject::delivery_facts::DeliveryObserver>,
    result: Result<(), String>,
) -> Result<(), String> {
    use crate::inject::delivery_facts::{DeliveryStage, StageOutcome, WriteDispatchFact};
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            if let Some(observer) = observer {
                observer.stage(DeliveryStage::LockedScreenClear, StageOutcome::ZeroWrite);
                observer.fact(WriteDispatchFact::NotStarted);
            }
            Err(error)
        }
    }
}

#[cfg(target_os = "macos")]
#[expect(clippy::too_many_arguments, reason = "保留既有平台注入接口与校验边界")]
fn macos_bound_send_key_inner(
    pid: u32,
    key: &str,
    _spec: &crate::inject::families::FamilySpec,
    deadline: Option<std::time::Instant>,
    target: Option<&crate::inject::macos_console::ScreenReadTarget>,
    verify: Option<&ScreenVerifier<'_>>,
    pre_write: &dyn Fn() -> Result<(), String>,
    observer: Option<&dyn crate::inject::delivery_facts::DeliveryObserver>,
) -> Result<(), String> {
    use crate::inject::delivery_facts::{DeliveryStage, StageOutcome, WriteDispatchFact};
    use crate::inject::macos_console::{MacTerminalHost, ScreenReadTarget};
    let zero_write = |error: String| {
        if let Some(observer) = observer {
            observer.stage(DeliveryStage::TerminalTarget, StageOutcome::ZeroWrite);
            observer.fact(WriteDispatchFact::NotStarted);
        }
        error
    };
    // 1A fix2：本键一开始即把 FinalScript 阶段重置为未进入（NotEntered），
    // final 真实 spawn 时由进程边界回调记 Started，终局再由当次事实覆写——
    // 快照永不显示**前一键**结果冒充本键，本键在 final 前停住时如实为 NotEntered
    // （不冒充 ZeroWrite；确定零写只在 final 边界未启动时成立）。
    if let Some(observer) = observer {
        observer.stage(DeliveryStage::FinalScript, StageOutcome::NotEntered);
    }
    if let Some(reason) = forbidden_key_reason(key) {
        return Err(zero_write(reason));
    }
    let deadline =
        deadline.unwrap_or_else(|| std::time::Instant::now() + std::time::Duration::from_secs(30));
    let Some(target) = target else {
        return Err(zero_write(
            "INJECT_TARGET_DRIFT: 终端目标不可核验，本次按键未发送".into(),
        ));
    };
    if ScreenReadTarget::current(pid).as_ref() != Some(target) {
        if let Some(observer) = observer {
            observer.stage(DeliveryStage::TerminalTarget, StageOutcome::TtyMismatch);
            observer.fact(WriteDispatchFact::NotStarted);
        }
        return Err("INJECT_TARGET_DRIFT: 终端目标已变化，本次按键未发送".into());
    }
    match &target.host {
        MacTerminalHost::Tmux { pane_id } => {
            // 发键前复核 pane 绑定：入口 current(pid) 之后若有别的动作
            // （此处虽无，仍保留纵深）复制模式/死亡/漂移都必须零发键，
            // 明确回报目标变化原因，不回退其他宿主。
            if ScreenReadTarget::current(pid).as_ref() != Some(target) {
                if let Some(observer) = observer {
                    observer.stage(DeliveryStage::TerminalTarget, StageOutcome::TtyMismatch);
                    observer.fact(WriteDispatchFact::NotStarted);
                }
                return Err("INJECT_TARGET_DRIFT: 终端 pane 状态已变化，本次按键未发送".into());
            }
            // 【T7 P1】GUI/宿主锁内**新屏**复核（同目标）：锁外缓存屏不得作为
            // 最终验证依据——等待期间用户可能已切题/改选项。读失败或 verify 漂移
            // 一律零写。
            verify_locked_screen(pid, verify, observer)?;
            // round 13：底层写前检查（目标核验完成之后、首次写入之前）。
            report_pre_write(observer, pre_write())?;
            let mut command = std::process::Command::new("tmux");
            command.args(tmux_key_args(pane_id, key));
            // 1A fix：共用进程边界的结构化启动事实（command_with_deadline_observed）
            // 直接定本键阶段/事实——deadline 先于 spawn 时边界保留 NotStarted，
            // 不再被外层 INJECT_SEND_NOT_STARTED 文案包装后按内层码回猜。
            let output = match crate::window::applescript::command_with_deadline_observed(
                &mut command,
                deadline,
                &mut || {
                    // 真实 spawn 成功点：记当次运行中阶段（仅诊断，不改变投递事实）。
                    if let Some(observer) = observer {
                        observer.stage(DeliveryStage::FinalScript, StageOutcome::Started);
                    }
                },
            ) {
                run @ crate::window::applescript::CommandWithDeadlineRun {
                    result: Ok(_), ..
                } => run.result.expect("Ok 分支已由模式保证"),
                run => {
                    let error = run.result.expect_err("Err 分支已由模式保证");
                    let fact = run.fact;
                    // Dispatched 只在 Ok 时产生；Err 分支的 Dispatched 不可能出现，
                    // 保守按启动后未知处置（绝不当零写）。
                    let fact = if fact == WriteDispatchFact::Dispatched {
                        WriteDispatchFact::UnknownAfterStart
                    } else {
                        fact
                    };
                    if let Some(observer) = observer {
                        observer.stage(
                            DeliveryStage::FinalScript,
                            match fact {
                                WriteDispatchFact::NotStarted => StageOutcome::ZeroWrite,
                                _ => StageOutcome::Unknown,
                            },
                        );
                        observer.fact(fact);
                    }
                    return Err(match fact {
                        WriteDispatchFact::NotStarted => {
                            format!("INJECT_SEND_NOT_STARTED: 本次按键未发送：{error}")
                        }
                        _ => format!(
                            "INJECT_FOCUS_DRIFT_UNCERTAIN: 按键可能已送达，请先核对终端：{error}"
                        ),
                    });
                }
            };
            if output.success {
                if let Some(observer) = observer {
                    observer.stage(DeliveryStage::FinalScript, StageOutcome::Written);
                    observer.fact(WriteDispatchFact::Dispatched);
                }
                Ok(())
            } else {
                if let Some(observer) = observer {
                    observer.stage(DeliveryStage::FinalScript, StageOutcome::Unknown);
                    observer.fact(WriteDispatchFact::UnknownAfterStart);
                }
                Err("INJECT_TMUX_KEY_FAIL: tmux 按键结果不确定，请核对终端".into())
            }
        }
        host => {
            let _guard = match gui_key_lock(Some(deadline)) {
                Ok(guard) => guard,
                Err(error) => {
                    if let Some(observer) = observer {
                        observer.stage(DeliveryStage::TerminalTarget, StageOutcome::ZeroWrite);
                        observer.fact(WriteDispatchFact::NotStarted);
                    }
                    return Err(error);
                }
            };
            if ScreenReadTarget::current(pid).as_ref() != Some(target) {
                if let Some(observer) = observer {
                    observer.stage(DeliveryStage::TerminalTarget, StageOutcome::TtyMismatch);
                    observer.fact(WriteDispatchFact::NotStarted);
                }
                return Err("INJECT_TARGET_DRIFT: 终端前台进程组已变化，本次按键未发送".into());
            }
            let suffix = target
                .identity
                .tty
                .rsplit('/')
                .next()
                .unwrap_or(&target.identity.tty);
            let focus_script = match host {
                MacTerminalHost::ITerm2 { .. } => iterm_focus_ready_script(suffix),
                MacTerminalHost::TerminalApp { .. } => terminal_focus_ready_script(suffix),
                MacTerminalHost::Tmux { .. } => unreachable!(),
            };
            // 设计 A：聚焦就绪（≤400ms ready 循环）在第一段脚本内完成，返回后
            // 立即在 Rust 侧重跑 current(pid)（含 ps foreground），才把发键脚本
            // 交出去——就绪窗内 shell 接管 tty/tpgid 可以拦截。就绪段不含任何
            // 发键动作：任何失败都证明零发送（事实 = NotStarted）。
            let ready_run =
                crate::window::applescript::execute_key_applescript_with_deadline_observed(
                    &focus_script,
                    deadline,
                );
            if ready_run.result.is_err() {
                return Err(report_focus_ready_failure(observer, &ready_run));
            }
            if ScreenReadTarget::current(pid).as_ref() != Some(target) {
                if let Some(observer) = observer {
                    observer.stage(DeliveryStage::TerminalTarget, StageOutcome::TtyMismatch);
                    observer.fact(WriteDispatchFact::NotStarted);
                }
                return Err("INJECT_TARGET_DRIFT: 终端前台进程组已变化，本次按键未发送".into());
            }
            if let Some(observer) = observer {
                observer.stage(DeliveryStage::TerminalTarget, StageOutcome::Ok);
            }
            // 【T7 P1】GUI 锁 + 聚焦就绪 + 原目标复核之后，用**锁内新屏**验证
            // 不可变 BoundAction；屏不可用/漂移 → 零写（不得凭锁前缓存屏发键）。
            verify_locked_screen(pid, verify, observer)?;
            // round 13/14：首次写前检查（Clear/实例/截止）。
            report_pre_write(observer, pre_write())?;
            // final 脚本只做「焦点/会话仍是目标」的守卫 + 发键，不再 select/activate。
            let script = match host {
                MacTerminalHost::ITerm2 { .. } => iterm_send_key_final_script(suffix, key),
                MacTerminalHost::TerminalApp { .. } => terminal_send_key_final_script(suffix, key),
                MacTerminalHost::Tmux { .. } => unreachable!(),
            };
            let run =
                crate::window::applescript::execute_key_applescript_with_deadline_observed_started(
                    &script,
                    deadline,
                    &mut || {
                        // final 子进程真实 spawn 成功点：记当次运行中阶段（仅诊断）。
                        if let Some(observer) = observer {
                            observer.stage(DeliveryStage::FinalScript, StageOutcome::Started);
                        }
                    },
                );
            report_final_script(observer, run)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_test_screens(
        screens: Vec<Option<Vec<String>>>,
        family: crate::inject::families::TuiFamily,
        rounds: u32,
    ) -> (bool, usize, usize) {
        let mut screens = std::collections::VecDeque::from(screens);
        let reads = std::cell::Cell::new(0);
        let settles = std::cell::Cell::new(0);
        let ready = wait_command_draft(
            || {
                reads.set(reads.get() + 1);
                screens.pop_front().expect("不应读取额外画面")
            },
            || settles.set(settles.get() + 1),
            "/status",
            family,
            rounds,
        );
        (ready, reads.get(), settles.get())
    }

    fn codex_status_draft() -> Vec<String> {
        draft_screen(&["› /status", "  gpt-5.3-codex medium · ~/project"])
    }

    #[test]
    fn wait_command_draft_stops_at_approval_before_later_matching_screen() {
        let approval = draft_screen(&[
            "   ▶ Run this command?",
            "   $ /status",
            "   ▶ 1. Approve once",
            "     2. Reject",
            "   ↑/↓ select · ↵ confirm",
            " Model thinking                         @: mention files",
        ]);
        assert_eq!(
            wait_test_screens(
                vec![Some(approval), Some(codex_status_draft())],
                crate::inject::families::TuiFamily::RawVt,
                2,
            ),
            (false, 1, 0)
        );
    }

    #[test]
    fn wait_command_draft_stops_at_active_question_before_later_matching_screen() {
        let question = crate::inject::question::live_fixtures::codex_s1_q1();
        assert_eq!(
            wait_test_screens(
                vec![Some(question), Some(codex_status_draft())],
                crate::inject::families::TuiFamily::Crossterm,
                2,
            ),
            (false, 1, 0)
        );
    }

    #[test]
    fn wait_command_draft_stops_when_screen_is_unavailable() {
        assert_eq!(
            wait_test_screens(
                vec![None, Some(codex_status_draft())],
                crate::inject::families::TuiFamily::Crossterm,
                2,
            ),
            (false, 1, 0)
        );
    }

    #[test]
    fn wait_command_draft_allows_submission_only_after_exact_redraw() {
        let old = draft_screen(&[
            "› /status",
            "• Earlier response",
            "› Ask Codex to do anything",
            "  gpt-5.3-codex medium · ~/project",
        ]);
        let partial = draft_screen(&["› /stat", "  gpt-5.3-codex medium · ~/project"]);
        assert_eq!(
            wait_test_screens(
                vec![Some(old), Some(partial), Some(codex_status_draft())],
                crate::inject::families::TuiFamily::Crossterm,
                3,
            ),
            (true, 3, 2)
        );
    }

    #[test]
    fn wait_command_draft_rejects_when_redraw_never_contains_exact_command() {
        let partial = draft_screen(&["› /stat", "  gpt-5.3-codex medium · ~/project"]);
        let different =
            draft_screen(&["› /status --verbose", "  gpt-5.3-codex medium · ~/project"]);
        assert_eq!(
            wait_test_screens(
                vec![Some(partial), Some(different)],
                crate::inject::families::TuiFamily::Crossterm,
                2,
            ),
            (false, 2, 1)
        );
    }

    // 画面布局参考现有 macOS 屏读样本；正文和路径均为虚构内容。
    fn draft_screen(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| (*line).to_string()).collect()
    }

    #[test]
    fn codex_composer_with_exact_command_matches() {
        let screen = draft_screen(&[
            "• Earlier response",
            "› /status",
            "  gpt-5.3-codex medium · ~/project",
        ]);
        assert!(command_draft_matches(
            &screen,
            "/status",
            crate::inject::families::TuiFamily::Crossterm
        ));
    }

    #[test]
    fn codex_command_in_history_does_not_match_empty_composer() {
        let screen = draft_screen(&[
            "› /status",
            "• Earlier response",
            "› Ask Codex to do anything",
            "  gpt-5.3-codex medium · ~/project",
        ]);
        assert!(!command_draft_matches(
            &screen,
            "/status",
            crate::inject::families::TuiFamily::Crossterm
        ));
    }

    #[test]
    fn codex_approval_screen_rejects_command_even_with_composer_visible() {
        let screen = draft_screen(&[
            "› /status",
            "Would you like to run the following command?",
            "  $ /status",
            "› 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "  gpt-5.3-codex medium · ~/project",
        ]);
        assert!(!command_draft_matches(
            &screen,
            "/status",
            crate::inject::families::TuiFamily::Crossterm
        ));
    }

    #[test]
    fn codex_question_screen_rejects_command_in_note() {
        let screen = draft_screen(&[
            "  1/1  Which option do you prefer?",
            "  › 1. First option",
            "    2. Second option",
            "  › /status",
            "  Enter to select · Tab to add notes",
            "  gpt-5.3-codex medium · ~/project",
        ]);
        assert!(!command_draft_matches(
            &screen,
            "/status",
            crate::inject::families::TuiFamily::Crossterm
        ));
    }

    #[test]
    fn codex_composer_with_different_text_does_not_match() {
        let screen = draft_screen(&["› /status --verbose", "  gpt-5.3-codex medium · ~/project"]);
        assert!(!command_draft_matches(
            &screen,
            "/status",
            crate::inject::families::TuiFamily::Crossterm
        ));
    }

    #[test]
    fn codex_missing_screen_does_not_match() {
        assert!(!command_draft_matches(
            &[],
            "/status",
            crate::inject::families::TuiFamily::Crossterm
        ));
    }

    #[test]
    fn kimi_composer_with_exact_command_matches() {
        let screen = draft_screen(&[
            " ❯ earlier message",
            " ● Earlier response",
            " ╭────────────────────────────────────────────────────╮",
            " │ > /status                                          │",
            " ╰────────────────────────────────────────────────────╯",
            " Model thinking                         @: mention files",
            " context: 3%",
        ]);
        assert!(command_draft_matches(
            &screen,
            "/status",
            crate::inject::families::TuiFamily::RawVt
        ));
    }

    #[test]
    fn kimi_command_in_history_does_not_match_empty_composer() {
        let screen = draft_screen(&[
            " ❯ /status",
            " ● Earlier response",
            " ╭────────────────────────────────────────────────────╮",
            " │ >                                                  │",
            " ╰────────────────────────────────────────────────────╯",
            " Model thinking                         @: mention files",
            " context: 3%",
        ]);
        assert!(!command_draft_matches(
            &screen,
            "/status",
            crate::inject::families::TuiFamily::RawVt
        ));
    }

    #[test]
    fn kimi_approval_screen_does_not_match_command() {
        let screen = draft_screen(&[
            " ❯ earlier message",
            " ──────────────────────────────────────────────────────",
            "   ▶ Run this command?",
            "   cwd: /example/project",
            "   $ /status",
            "   ▶ 1. Approve once",
            "     2. Approve for this session",
            "     3. Reject",
            "   ↑/↓ select · 1/2/3 choose · ↵ confirm",
            " ──────────────────────────────────────────────────────",
            " Model thinking                         @: mention files",
            " context: 3%",
        ]);
        assert!(!command_draft_matches(
            &screen,
            "/status",
            crate::inject::families::TuiFamily::RawVt
        ));
    }

    #[test]
    fn kimi_composer_with_different_text_does_not_match() {
        let screen = draft_screen(&[
            " ╭────────────────────────────────────────────────────╮",
            " │ > /status --verbose                                │",
            " ╰────────────────────────────────────────────────────╯",
            " Model thinking                         @: mention files",
            " context: 3%",
        ]);
        assert!(!command_draft_matches(
            &screen,
            "/status",
            crate::inject::families::TuiFamily::RawVt
        ));
    }

    // 假 tmux 在文本投递后切屏；屏读仍走生产只读路径。
    #[cfg(target_os = "macos")]
    fn bound_text_screen_child(case: &str, test_name: &str) {
        use crate::inject::macos_console::{
            read_screen_lines_for_pid, ScopedScreenTarget, ScreenReadTarget,
        };
        use std::os::unix::fs::PermissionsExt;

        if std::env::var("TUVIS_BOUND_TEXT_CASE").as_deref() == Ok(case) {
            let _scope = ScopedScreenTarget::begin();
            assert!(read_screen_lines_for_pid(12345).is_some());
            let target = ScreenReadTarget::current(12345).expect("屏读应绑定目标");
            let spec = crate::inject::families::family_for("codex").unwrap();
            let result =
                RealInjector.locate_and_inject_bound(12345, "/status", &spec, Some(&target));
            if case == "composer" {
                assert!(result.is_ok(), "精确输入区应提交：{result:?}");
            } else {
                assert!(result.is_err(), "切屏后不得提交：{case}");
            }
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let screen = match case {
            "approval" => draft_screen(&[
                "› /status",
                "Would you like to run the following command?",
                "  $ /status",
                "› 1. Yes, proceed (y)",
                "  2. No, and tell Codex what to do differently (esc)",
                "  gpt-5.3-codex medium · ~/project",
            ]),
            "question" => crate::inject::question::live_fixtures::codex_s1_q1(),
            "composer" => codex_status_draft(),
            "missing" => Vec::new(),
            _ => panic!("未知场景"),
        };
        std::fs::write(
            dir.path().join("screen"),
            format!("{}\n", screen.join("\n")),
        )
        .unwrap();
        for (name, script) in [
            ("ps", "#!/bin/sh\nprintf 'ttys987 Mon Jan  1 00:00:00 2024 1234 1234 S+\\n'\n"),
            // 生产探测已是 `pgrep -a -x <name>`（macos_console），进程名在 $3。
            ("pgrep", "#!/bin/sh\n[ \"$3\" = tmux ]\n"),
            ("tmux", "#!/bin/sh\ncase \"$1\" in\n list-panes) printf '%%42 /dev/ttys987 0 0\\n' ;;\n capture-pane)\n  printf '%s\\n' \"$4\" >> \"$TUVIS_BOUND_TEXT_DIR/captures\"\n  if [ ! -e \"$TUVIS_BOUND_TEXT_DIR/text\" ]; then printf 'initial screen\\n'; exit 0; fi\n  if [ \"$TUVIS_BOUND_TEXT_CASE\" = missing ]; then exit 1; fi\n  while IFS= read -r line; do printf '%s\\n' \"$line\"; done < \"$TUVIS_BOUND_TEXT_DIR/screen\" ;;\n send-keys)\n  if [ \"$4\" = -l ]; then printf '%s %s\\n' \"$3\" \"$6\" >> \"$TUVIS_BOUND_TEXT_DIR/text\"; else printf '%s %s\\n' \"$3\" \"$4\" >> \"$TUVIS_BOUND_TEXT_DIR/keys\"; fi ;;\n *) exit 2 ;;\nesac\n"),
            ("osascript", "#!/bin/sh\nprintf 'called\\n' >> \"$TUVIS_BOUND_TEXT_DIR/osascript-called\"\nexit 1\n"),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("PATH", dir.path())
            .env("HOME", dir.path())
            .env("TUVIS_HOME", dir.path())
            .env("TUVIS_BOUND_TEXT_CASE", case)
            .env("TUVIS_BOUND_TEXT_DIR", dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{case} 子进程失败：{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let text = std::fs::read_to_string(dir.path().join("text")).unwrap_or_default();
        assert_eq!(text.lines().collect::<Vec<_>>(), vec!["%42 /status"]);
        let keys = std::fs::read_to_string(dir.path().join("keys")).unwrap_or_default();
        let expected = if case == "composer" {
            vec!["%42 Enter"]
        } else {
            vec![]
        };
        assert_eq!(keys.lines().collect::<Vec<_>>(), expected);
        let captures = std::fs::read_to_string(dir.path().join("captures")).unwrap();
        assert!(captures.lines().count() >= 2, "必须在投递前后屏读");
        assert!(captures.lines().all(|target| target == "%42"));
        assert!(
            !dir.path().join("osascript-called").exists(),
            "不得切换宿主"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bound_text_does_not_submit_on_approval() {
        bound_text_screen_child(
            "approval",
            "inject::engine::tests::bound_text_does_not_submit_on_approval",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bound_text_does_not_submit_on_question() {
        bound_text_screen_child(
            "question",
            "inject::engine::tests::bound_text_does_not_submit_on_question",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bound_text_does_not_submit_when_screen_disappears() {
        bound_text_screen_child(
            "missing",
            "inject::engine::tests::bound_text_does_not_submit_when_screen_disappears",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bound_text_submits_once_when_composer_matches() {
        bound_text_screen_child(
            "composer",
            "inject::engine::tests::bound_text_submits_once_when_composer_matches",
        );
    }

    // 绑定屏读与发键在同一子进程和线程内完成，PATH/HOME 不污染并行测试。
    // 反例时序纪律：tty/lstart/pane_id/pane_tty 在入口检查前漂移；foreground 与
    // pane_mode 必须在入口检查健康之后、最终发键之前才漂移——否则测不到本任务新增的
    // 发键前复核。foreground 由 fake 聚焦脚本翻转 tpgid；pane_mode 由 fake tmux
    // 在发键前那次 4 字段 list-panes 翻转 in_mode。
    #[cfg(target_os = "macos")]
    #[test]
    fn bound_key_rejects_identity_and_pane_drift_without_host_fallback() {
        use crate::inject::macos_console::{
            read_screen_lines_for_pid, ScopedScreenTarget, ScreenReadTarget,
        };
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};

        if let Ok(case) = std::env::var("TUVIS_BOUND_KEY_CASE") {
            let dir = std::path::PathBuf::from(std::env::var_os("TUVIS_BOUND_KEY_DIR").unwrap());
            let _scope = ScopedScreenTarget::begin();
            assert!(
                read_screen_lines_for_pid(12345).is_some(),
                "屏读应先绑定目标"
            );
            let target = ScreenReadTarget::current(12345).expect("绑定目标应可复核");
            match case.as_str() {
                "foreground" | "consistent_gui" | "pane_mode" | "ready_fail" => {}
                _ => std::fs::write(dir.join("dispatch"), "").unwrap(),
            }
            let result = RealInjector.locate_and_send_key_bound_deadline(
                12345,
                "enter",
                &crate::inject::families::FALLBACK_SPEC,
                Some(Instant::now() + Duration::from_secs(10)),
                Some(&target),
            );
            if case.starts_with("consistent") {
                assert!(result.is_ok(), "一致目标应发键成功：{result:?}");
            } else {
                assert!(result.is_err(), "漂移目标必须拒绝发键：{case}");
            }
            if let Err(error) = &result {
                std::fs::write(dir.join("error"), error).unwrap();
            }
            return;
        }

        const PS: &str = r#"#!/bin/sh
d="$TUVIS_BOUND_KEY_DIR"
n=0
[ -f "$d/ps-count" ] && read n < "$d/ps-count"
n=$((n+1))
printf '%s\n' "$n" > "$d/ps-count"
if [ -e "$d/dispatch" ]; then
  case "$TUVIS_BOUND_KEY_CASE" in
    tty) printf 'ttys988 Mon Jan  1 00:00:00 2024 1234 1234 S+\n'; exit 0;;
    lstart) printf 'ttys987 Tue Jan  2 00:00:00 2024 1234 1234 S+\n'; exit 0;;
    foreground)
      printf '%s\n' "$n" > "$d/ps-drift-at"
      printf 'ttys987 Mon Jan  1 00:00:00 2024 1234 4321 S+\n'; exit 0;;
  esac
fi
printf 'ttys987 Mon Jan  1 00:00:00 2024 1234 1234 S+\n'
"#;
        const PGREP: &str = r#"#!/bin/sh
case "$TUVIS_BOUND_KEY_CASE" in
  foreground|consistent_gui|ready_fail) [ "$3" = Terminal ];;
  *) [ "$3" = tmux ];;
esac
"#;
        const TMUX: &str = r#"#!/bin/sh
d="$TUVIS_BOUND_KEY_DIR"
case "$1" in
  list-panes)
    if [ "$4" != '#{pane_id} #{pane_tty} #{pane_in_mode} #{pane_dead}' ]; then
      printf '%%42 /dev/ttys987\n'; exit 0
    fi
    n=0
    [ -f "$d/lp-count" ] && read n < "$d/lp-count"
    n=$((n+1))
    printf '%s\n' "$n" > "$d/lp-count"
    if [ "$TUVIS_BOUND_KEY_CASE" = pane_mode ] && [ "$n" -ge 3 ]; then
      printf '%%42 /dev/ttys987 1 0\n'; exit 0
    fi
    if [ -e "$d/dispatch" ]; then
      case "$TUVIS_BOUND_KEY_CASE" in
        pane_id) printf '%%43 /dev/ttys987 0 0\n'; exit 0;;
        pane_tty) printf '%%42 /dev/ttys988 0 0\n'; exit 0;;
      esac
    fi
    printf '%%42 /dev/ttys987 0 0\n';;
  capture-pane) printf 'screen\n';;
  send-keys) printf '%s\n' "$3" >> "$d/sent";;
  *) exit 2;;
esac
"#;
        const OSASCRIPT: &str = r#"#!/bin/sh
d="$TUVIS_BOUND_KEY_DIR"
case "$2" in
  *'keystroke return'*)
    printf 'call\n' >> "$d/osascript-called"
    printf 'found\n'; exit 0;;
  *'repeat 20 times'*)
    : > "$d/focus-ready"
    if [ "$TUVIS_BOUND_KEY_CASE" = foreground ]; then : > "$d/dispatch"; fi
    if [ "$TUVIS_BOUND_KEY_CASE" = ready_fail ]; then
      printf 'AppleScript error: ready failed\n' >&2
      exit 1
    fi
    printf 'found\n'; exit 0;;
  *) printf 'stub screen\n'; exit 0;;
esac
"#;

        let only = std::env::var("TUVIS_BOUND_KEY_ONLY").unwrap_or_default();
        for case in [
            "tty",
            "lstart",
            "foreground",
            "pane_id",
            "pane_tty",
            "pane_mode",
            "ready_fail",
            "consistent",
            "consistent_gui",
        ] {
            if !only.is_empty() && only != case {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            for (name, script) in [
                ("ps", PS),
                ("pgrep", PGREP),
                ("tmux", TMUX),
                ("osascript", OSASCRIPT),
            ] {
                let path = dir.path().join(name);
                std::fs::write(&path, script).unwrap();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "inject::engine::tests::bound_key_rejects_identity_and_pane_drift_without_host_fallback", "--nocapture"])
                .env("PATH", dir.path())
                .env("HOME", dir.path())
                .env("TUVIS_HOME", dir.path())
                .env("TUVIS_BOUND_KEY_CASE", case)
                .env("TUVIS_BOUND_KEY_DIR", dir.path())
                .env("TUVIS_BOUND_KEY_ONLY", &only)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{case} 子进程失败：{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let sent = std::fs::read_to_string(dir.path().join("sent")).unwrap_or_default();
            let calls =
                std::fs::read_to_string(dir.path().join("osascript-called")).unwrap_or_default();
            match case {
                "consistent" => {
                    assert_eq!(sent.lines().collect::<Vec<_>>(), vec!["%42"]);
                    assert!(calls.is_empty());
                }
                "consistent_gui" => {
                    assert!(sent.is_empty());
                    assert_eq!(calls.lines().count(), 1, "一致 GUI 目标应恰好发键一次");
                    assert!(dir.path().join("focus-ready").exists());
                }
                "foreground" => {
                    assert!(sent.is_empty(), "tpgid 漂移后不得 tmux 发键：{sent}");
                    assert!(
                        calls.is_empty(),
                        "tpgid 漂移后 keystroke 脚本不得被调用：{calls}"
                    );
                    let drift_at = std::fs::read_to_string(dir.path().join("ps-drift-at"))
                        .expect("必须记录漂移发生在第几次 ps");
                    let at: u32 = drift_at.trim().parse().unwrap();
                    assert!(
                        at >= 5,
                        "tpgid 漂移必须发生在入口检查之后（ps#{at}），不能提前污染绑定"
                    );
                }
                "pane_mode" => {
                    assert!(sent.is_empty(), "pane in_mode 时不得发键：{sent}");
                    assert!(calls.is_empty());
                    let lp = std::fs::read_to_string(dir.path().join("lp-count"))
                        .expect("必须记录 list-panes 复核");
                    let lp: u32 = lp.trim().parse().unwrap();
                    assert!(lp >= 3, "发键前必须有一次额外 list-panes 复核（{lp}）");
                }
                "ready_fail" => {
                    // 就绪段不含发键动作：启动失败/超时必须归为确定零发送，
                    // 否则上层（api.rs::key_definitely_unsent）会把审批动作标成
                    // 「可能已送达」并留下未消费的菜单屏面。
                    assert!(sent.is_empty(), "ready 失败不得投递按键：{sent}");
                    assert!(
                        calls.is_empty(),
                        "ready 失败后 keystroke 脚本不得被调用：{calls}"
                    );
                    let error = std::fs::read_to_string(dir.path().join("error"))
                        .expect("子进程必须记录错误文本");
                    assert!(
                        error.starts_with("INJECT_FOCUS_UNVERIFIED"),
                        "ready 失败必须是确定零发键码：{error}"
                    );
                }
                _ => {
                    assert!(sent.is_empty(), "{case} 不得投递按键：{sent}");
                    assert!(calls.is_empty(), "{case} 不得调用 GUI 发键：{calls}");
                }
            }
        }
    }

    // Terminal.app 的绑定文本没有已验证的「无回车写入 + 读屏」通道：斜杠命令
    // 必须在文本和 Enter 任何投递之前返回明确的终端手动处理错误，不得改走
    // iTerm2 / tmux 或退回 do script；同一目标的审批单键仍走既有按键通道
    // （文本受限不得升级成平台总锁）。子进程独占假命令和 HOME，避免并行测试、
    // 真实终端与真实 ~/.tuvis 数据参与。
    #[cfg(target_os = "macos")]
    fn terminal_app_bound_child(case: &str, test_name: &str) {
        use crate::inject::macos_console::{
            read_screen_lines_for_pid, MacTerminalHost, ScopedScreenTarget, ScreenReadTarget,
        };
        use std::os::unix::fs::PermissionsExt;

        if std::env::var("TUVIS_TERMINAL_APP_BOUND_CASE").as_deref() == Ok(case) {
            let dir =
                std::path::PathBuf::from(std::env::var_os("TUVIS_TERMINAL_APP_BOUND_DIR").unwrap());
            let _scope = ScopedScreenTarget::begin();
            assert!(
                read_screen_lines_for_pid(12345).is_some(),
                "fake 屏读应先绑定 Terminal.app 目标"
            );
            let target = ScreenReadTarget::current(12345).expect("目标应可复核");
            assert!(
                matches!(&target.host, MacTerminalHost::TerminalApp { .. }),
                "用例必须绑定 Terminal.app 宿主"
            );
            // 标记之后 fake osascript 只记录投递脚本；目标复核本身只走 fake ps。
            std::fs::write(dir.join("dispatch"), "").unwrap();
            let spec = crate::inject::families::family_for("codex").unwrap();
            if case == "text" {
                let result = RealInjector.locate_and_inject_bound(
                    12345,
                    "/permissions",
                    &spec,
                    Some(&target),
                );
                let error = result.expect_err("Terminal.app 绑定文本必须在投递前拒绝");
                assert!(
                    error.starts_with("INJECT_TERMINAL_INPUT_REQUIRED"),
                    "必须返回明确的终端手动处理错误：{error}"
                );
                assert!(error.contains("终端"), "错误须指向终端手动处理：{error}");
            } else {
                let result = RealInjector.locate_and_send_key_bound_deadline(
                    12345,
                    "enter",
                    &crate::inject::families::FALLBACK_SPEC,
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(10)),
                    Some(&target),
                );
                assert!(result.is_ok(), "Terminal.app 审批单键仍应允许：{result:?}");
            }
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        for (name, script) in [
            ("ps", "#!/bin/sh\nprintf 'ttys987 Mon Jan  1 00:00:00 2024 1234 1234 S+\\n'\n"),
            ("pgrep", "#!/bin/sh\n[ \"$3\" = Terminal ]\n"),
            (
                "tmux",
                "#!/bin/sh\nif [ -e \"$TUVIS_TERMINAL_APP_BOUND_DIR/dispatch\" ]; then printf '%s\\n' \"$*\" >> \"$TUVIS_TERMINAL_APP_BOUND_DIR/tmux-called\"; exit 0; fi\nexit 1\n",
            ),
            (
                "osascript",
                "#!/bin/sh\nif [ -e \"$TUVIS_TERMINAL_APP_BOUND_DIR/dispatch\" ]; then printf 'call\\n' >> \"$TUVIS_TERMINAL_APP_BOUND_DIR/calls\"; printf '%s\\n' \"$2\" >> \"$TUVIS_TERMINAL_APP_BOUND_DIR/scripts\"; printf 'found\\n'; exit 0; fi\nprintf 'stub screen\\n'\n",
            ),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("PATH", dir.path())
            .env("HOME", dir.path())
            .env("TUVIS_HOME", dir.path())
            .env("TUVIS_TERMINAL_APP_BOUND_CASE", case)
            .env("TUVIS_TERMINAL_APP_BOUND_DIR", dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{case} 子进程失败：{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !dir.path().join("tmux-called").exists(),
            "{case} 不得降级 tmux 宿主"
        );
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap_or_default();
        let scripts = std::fs::read_to_string(dir.path().join("scripts")).unwrap_or_default();
        match case {
            "text" => {
                assert!(
                    calls.is_empty(),
                    "Terminal.app 绑定文本不得调用任何投递脚本：{calls}"
                );
                assert!(
                    scripts.is_empty(),
                    "拒绝必须发生在文本/回车/宿主降级之前：{scripts}"
                );
            }
            "key" => {
                // 高影响键走两段式：focus-ready 脚本后还有 keystroke 脚本，
                // 两次 osascript 调用均属同一次审批单键的绑定投递（focus 不含按键）。
                assert_eq!(calls.lines().count(), 2, "审批单键应先聚焦后发键");
                assert!(
                    scripts.contains("tell application \"Terminal\""),
                    "审批单键必须留在 Terminal.app：{scripts}"
                );
                assert!(
                    scripts.contains("keystroke return"),
                    "审批确认键应为回车：{scripts}"
                );
                assert!(
                    !scripts.contains("tell application \"iTerm2\""),
                    "不得回退 iTerm2：{scripts}"
                );
                assert!(
                    !scripts.contains("do script"),
                    "按键不得走文本脚本：{scripts}"
                );
            }
            _ => panic!("未知测试场景"),
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn terminal_app_bound_text_requires_manual_terminal_input_before_delivery() {
        terminal_app_bound_child(
            "text",
            "inject::engine::tests::terminal_app_bound_text_requires_manual_terminal_input_before_delivery",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn terminal_app_bound_approval_key_remains_allowed() {
        terminal_app_bound_child(
            "key",
            "inject::engine::tests::terminal_app_bound_approval_key_remains_allowed",
        );
    }

    // 在独立测试进程设置 PATH，避免并行测试看到假的系统命令。
    #[cfg(target_os = "macos")]
    fn deadline_tmux_child(case: &str) {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};

        if std::env::var("TUVIS_ENGINE_DEADLINE_CHILD").as_deref() == Ok(case) {
            let result = RealInjector.locate_and_send_key_spec_deadline(
                12345,
                "enter",
                &crate::inject::families::FALLBACK_SPEC,
                Some(Instant::now() + Duration::from_secs(10)),
            );
            if case == "reordered" {
                assert!(result.is_ok(), "{result:?}");
            } else {
                assert!(result.is_err(), "不确定的发键结果不能报告成功");
            }
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        for (name, script) in [
            ("ps", "#!/bin/sh\nprintf 'ttys987\\n'\n"),
            ("tmux", "#!/bin/sh\ncase \"$1\" in\n  list-panes)\n    case \"$4\" in\n      *'#{pane_id}'*) printf '/dev/ttys987 %%42\\n' ;;\n      *) printf '/dev/ttys987 work:0.0\\n' ;;\n    esac ;;\n  send-keys)\n    printf '%s\\n' \"$3\" >> \"$TUVIS_ENGINE_TEST_DIR/targets\"\n    if [ \"$TUVIS_ENGINE_DEADLINE_CHILD\" = uncertain ]; then exit 1; fi ;;\n  *) exit 2 ;;\nesac\n"),
            ("osascript", "#!/bin/sh\nprintf 'called\\n' >> \"$TUVIS_ENGINE_TEST_DIR/osascript-called\"\nexit 0\n"),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let test_name = if case == "reordered" {
            "inject::engine::tests::deadline_tmux_uses_stable_pane_after_reorder"
        } else {
            "inject::engine::tests::deadline_tmux_uncertain_send_does_not_retry_another_host"
        };
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("PATH", dir.path())
            .env("TUVIS_ENGINE_DEADLINE_CHILD", case)
            .env("TUVIS_ENGINE_TEST_DIR", dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "子进程失败：{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let targets = std::fs::read_to_string(dir.path().join("targets")).unwrap();
        if case == "reordered" {
            // 列表返回后 work:0.0 已指向别的 pane；只有 %42 仍指向原 pane。
            assert_eq!(targets.lines().collect::<Vec<_>>(), vec!["%42"]);
        } else {
            assert_eq!(targets.lines().count(), 1);
        }
        assert!(!dir.path().join("osascript-called").exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn deadline_tmux_uses_stable_pane_after_reorder() {
        deadline_tmux_child("reordered");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn deadline_tmux_uncertain_send_does_not_retry_another_host() {
        deadline_tmux_child("uncertain");
    }

    // 子进程独享 PATH 和数据目录，避免并行测试及真实终端受到影响。
    #[cfg(target_os = "macos")]
    fn ordinary_key_child(case: &str, test_name: &str) {
        use std::os::unix::fs::PermissionsExt;

        if std::env::var("TUVIS_ENGINE_ORDINARY_CHILD").as_deref() == Ok(case) {
            let result = RealInjector.locate_and_send_key(12345, "enter");
            match case {
                "reordered" => assert!(result.is_ok(), "{result:?}"),
                "send_failure" => assert!(
                    result.unwrap_err().contains("INJECT_TMUX_KEY_FAIL"),
                    "tmux 发键失败必须原样报错"
                ),
                "focus_mismatch" => {
                    let error = result.unwrap_err();
                    assert!(
                        error == "INJECT_FOCUS_UNVERIFIED"
                            || error.starts_with("INJECT_FOCUS_UNVERIFIED:"),
                        "{error}"
                    );
                }
                _ => panic!("未知测试场景"),
            }
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        for (name, script) in [
            ("ps", "#!/bin/sh\nprintf 'ttys987\\n'\n"),
            ("tmux", "#!/bin/sh\ncase \"$1\" in\n  list-panes)\n    if [ \"$TUVIS_ENGINE_ORDINARY_CHILD\" = focus_mismatch ]; then exit 0; fi\n    case \"$4\" in\n      *'#{pane_id}'*) printf '/dev/ttys987 %%42\\n' ;;\n      *) printf '/dev/ttys987 work:0.0\\n' ;;\n    esac ;;\n  send-keys)\n    printf '%s\\n' \"$3\" >> \"$TUVIS_ENGINE_TEST_DIR/targets\"\n    if [ \"$TUVIS_ENGINE_ORDINARY_CHILD\" = send_failure ]; then exit 1; fi\n    if [ \"$3\" != '%42' ]; then exit 1; fi ;;\n  *) exit 2 ;;\nesac\n"),
            ("osascript", "#!/bin/sh\nprintf '%s\\n' \"$2\" >> \"$TUVIS_ENGINE_TEST_DIR/scripts\"\ncase \"$2\" in\n  *'iTerm'*) printf 'focus mismatch\\n' ;;\n  *) printf 'unexpected Terminal fallback\\n' ;;\nesac\n"),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("PATH", dir.path())
            .env("HOME", dir.path())
            .env("TUVIS_HOME", dir.path())
            .env("TUVIS_ENGINE_ORDINARY_CHILD", case)
            .env("TUVIS_ENGINE_TEST_DIR", dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "子进程失败：{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if case == "focus_mismatch" {
            assert!(!dir.path().join("targets").exists());
            let scripts = std::fs::read_to_string(dir.path().join("scripts")).unwrap();
            assert_eq!(scripts.matches("tell application \"iTerm2\"").count(), 1);
            assert!(!scripts.contains("tell application \"Terminal\""));
        } else {
            let targets = std::fs::read_to_string(dir.path().join("targets")).unwrap();
            // 重排后 work:0.0 指向其他 pane，只有 %42 仍指向原 pane。
            assert_eq!(targets.lines().collect::<Vec<_>>(), vec!["%42"]);
            assert!(!dir.path().join("scripts").exists());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ordinary_tmux_uses_stable_pane_after_reorder() {
        ordinary_key_child(
            "reordered",
            "inject::engine::tests::ordinary_tmux_uses_stable_pane_after_reorder",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ordinary_tmux_send_failure_does_not_try_another_host() {
        ordinary_key_child(
            "send_failure",
            "inject::engine::tests::ordinary_tmux_send_failure_does_not_try_another_host",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ordinary_iterm_focus_mismatch_does_not_try_terminal() {
        ordinary_key_child(
            "focus_mismatch",
            "inject::engine::tests::ordinary_iterm_focus_mismatch_does_not_try_terminal",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn deadline_focus_drift_does_not_retry_or_switch_host() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};

        if std::env::var_os("TUVIS_FOCUS_DRIFT_CHILD").is_some() {
            let result = RealInjector.locate_and_send_key_spec_deadline(
                12345,
                "enter",
                &crate::inject::families::FALLBACK_SPEC,
                Some(Instant::now() + Duration::from_secs(10)),
            );
            let error = result.unwrap_err();
            assert!(error.starts_with("INJECT_FOCUS_DRIFT_UNCERTAIN"), "{error}");
            assert!(error.contains("按键可能已送达"), "{error}");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for (name, script) in [
            ("ps", "#!/bin/sh\nprintf 'ttys987\\n'\n"),
            ("tmux", "#!/bin/sh\nexit 0\n"),
            ("osascript", "#!/bin/sh\nprintf 'called\\n' >> \"$TUVIS_ENGINE_TEST_DIR/calls\"\nprintf '%s\\n' \"$2\" >> \"$TUVIS_ENGINE_TEST_DIR/scripts\"\nprintf 'focus drift\\n'\n"),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "inject::engine::tests::deadline_focus_drift_does_not_retry_or_switch_host",
                "--nocapture",
            ])
            .env("PATH", dir.path())
            .env("HOME", dir.path())
            .env("TUVIS_HOME", dir.path())
            .env("TUVIS_FOCUS_DRIFT_CHILD", "1")
            .env("TUVIS_ENGINE_TEST_DIR", dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "子进程失败：{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        assert_eq!(calls.lines().count(), 1);
        let scripts = std::fs::read_to_string(dir.path().join("scripts")).unwrap();
        assert_eq!(scripts.matches("tell application \"iTerm2\"").count(), 1);
        assert!(!scripts.contains("tell application \"Terminal\""));
    }

    // 子进程独占假命令和 HOME；文件握手让第一个 GUI 脚本保持执行中。
    #[cfg(target_os = "macos")]
    fn gui_concurrency_child(case: &str, test_name: &str) {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};

        fn wait_for(path: &std::path::Path) {
            let limit = Instant::now() + Duration::from_secs(10);
            while !path.exists() {
                assert!(Instant::now() < limit, "等待握手超时: {}", path.display());
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        if std::env::var("TUVIS_GUI_TEST_CHILD").as_deref() == Ok(case) {
            let dir = std::path::PathBuf::from(std::env::var_os("TUVIS_ENGINE_TEST_DIR").unwrap());
            let first = std::thread::spawn(|| {
                RealInjector.locate_and_send_key_spec_deadline(
                    111,
                    "enter",
                    &crate::inject::families::FALLBACK_SPEC,
                    Some(Instant::now() + Duration::from_secs(10)),
                )
            });
            wait_for(&dir.join("first-started"));
            let is_tmux = case == "tmux";
            let (sender, receiver) = std::sync::mpsc::channel();
            let second = std::thread::spawn(move || {
                let result = RealInjector.locate_and_send_key_spec_deadline(
                    if is_tmux { 333 } else { 222 },
                    "enter",
                    &crate::inject::families::FALLBACK_SPEC,
                    Some(Instant::now() + Duration::from_secs(8)),
                );
                sender.send(result).unwrap();
            });
            // 第一个脚本仍在执行时，第二个请求必须在远早于 deadline 的期限内返回。
            let result = receiver.recv_timeout(Duration::from_secs(2));
            let delivered = dir.join("second-started").exists();
            let tmux_sent = dir.join("tmux-sent").exists();
            std::fs::write(dir.join("release"), "").unwrap();
            assert!(first.join().unwrap().is_ok());
            let result = result.expect("第二个请求不得等待 GUI 锁或 deadline");
            second.join().unwrap();
            if is_tmux {
                assert!(result.is_ok(), "tmux 不应等待 GUI 锁: {result:?}");
                assert!(tmux_sent);
            } else {
                let error = result.unwrap_err();
                assert!(
                    error == "INJECT_GUI_BUSY" || error.starts_with("INJECT_GUI_BUSY:"),
                    "{error}"
                );
                assert!(!delivered, "锁争用时不得投递 GUI 按键");
                assert!(
                    !dir.join("second-started").exists(),
                    "返回 busy 后不得延迟投递"
                );
            }
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        for (name, script) in [
            ("ps", "#!/bin/sh\nprintf 'ttys%s\\n' \"$2\"\n"),
            ("tmux", "#!/bin/sh\ncase \"$1\" in\n list-panes)\n  case \"$TUVIS_GUI_TEST_CHILD\" in tmux) printf '/dev/ttys333 %%42\\n';; esac\n  if [ -e \"$TUVIS_ENGINE_TEST_DIR/first-started\" ]; then : > \"$TUVIS_ENGINE_TEST_DIR/second-listed\"; fi ;;\n send-keys) : > \"$TUVIS_ENGINE_TEST_DIR/tmux-sent\" ;;\n *) exit 1 ;;\nesac\n"),
            ("osascript", "#!/bin/sh\ncase \"$2\" in\n *ttys111*) : > \"$TUVIS_ENGINE_TEST_DIR/first-started\"; while [ ! -e \"$TUVIS_ENGINE_TEST_DIR/release\" ]; do /bin/sleep 0.01; done ;;\n *ttys222*) : > \"$TUVIS_ENGINE_TEST_DIR/second-started\" ;;\n *) exit 1 ;;\nesac\nprintf 'found\\n'\n"),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("PATH", dir.path())
            .env("HOME", dir.path())
            .env("TUVIS_HOME", dir.path())
            .env("TUVIS_GUI_TEST_CHILD", case)
            .env("TUVIS_ENGINE_TEST_DIR", dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "子进程失败：{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn competing_gui_key_returns_busy_without_delivery() {
        gui_concurrency_child(
            "busy",
            "inject::engine::tests::competing_gui_key_returns_busy_without_delivery",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn tmux_key_proceeds_while_gui_script_is_running() {
        gui_concurrency_child(
            "tmux",
            "inject::engine::tests::tmux_key_proceeds_while_gui_script_is_running",
        );
    }

    #[test]
    fn tmux_literal_and_enter() {
        // -l 字面量杜绝 ":开头被当键名"（参考实现铁则）
        assert_eq!(
            tmux_send_args("ses:0.1", "hi"),
            vec!["send-keys", "-t", "ses:0.1", "-l", "--", "hi"]
        );
        assert_eq!(
            tmux_enter_args("ses:0.1"),
            vec!["send-keys", "-t", "ses:0.1", "Enter"]
        );
    }

    #[test]
    fn tmux_key_args_literal_vs_named() {
        assert_eq!(
            tmux_key_args("t", "1"),
            vec!["send-keys", "-t", "t", "-l", "--", "1"]
        );
        assert_eq!(
            tmux_key_args("t", "esc"),
            vec!["send-keys", "-t", "t", "Escape"]
        );
        assert_eq!(
            tmux_key_args("t", "enter"),
            vec!["send-keys", "-t", "t", "Enter"]
        );
        assert_eq!(
            tmux_key_args("t", "shift+tab"),
            vec!["send-keys", "-t", "t", "BTab"]
        );
        // 未知一律字面
        assert_eq!(
            tmux_key_args("t", "bad!"),
            vec!["send-keys", "-t", "t", "-l", "--", "bad!"]
        );
    }

    #[test]
    fn batch_control_keys_map_to_native_actions_on_macos() {
        for (key, tmux, action) in [
            ("space", "Space", "keystroke \" \""),
            ("tab", "Tab", "key code 48"),
            ("up", "Up", "key code 126"),
            ("down", "Down", "key code 125"),
        ] {
            assert_eq!(tmux_key_args("t", key), vec!["send-keys", "-t", "t", tmux]);
            assert!(iterm_send_key_script("ttys005", key).contains(action));
            assert!(terminal_send_key_script("ttys005", key).contains(action));
        }
    }

    #[test]
    fn shift_tab_uses_backtab_on_macos_channels() {
        let tmux = tmux_key_args("t", "shift+tab");
        let iterm = iterm_send_key_script("ttys005", "shift+tab");
        let terminal = terminal_send_key_script("ttys005", "shift+tab");
        let action = "key code 48 using shift down";
        assert!(
            tmux == ["send-keys", "-t", "t", "BTab"]
                && iterm.contains(action)
                && terminal.contains(action)
                && !iterm.contains("keystroke \"shift+tab\"")
                && !terminal.contains("keystroke \"shift+tab\""),
            "tmux: {tmux:?}\niTerm2: {iterm}\nTerminal: {terminal}"
        );
    }

    #[test]
    fn tmux_arrow_keys_use_named_keys_without_literal_mode() {
        for (key, named) in [("left", "Left"), ("right", "Right")] {
            assert_eq!(tmux_key_args("t", key), vec!["send-keys", "-t", "t", named]);
        }
    }

    #[test]
    fn iterm_arrow_keys_use_key_codes_without_typing_names() {
        for (key, code) in [("left", 123), ("right", 124)] {
            let script = iterm_send_key_script("ttys005", key);
            assert!(
                script.contains(&format!("key code {code}")),
                "{key}: {script}"
            );
            assert!(!script.contains(&format!("keystroke \"{key}\"")));
        }
    }

    #[test]
    fn terminal_arrow_keys_use_key_codes_without_typing_names() {
        for (key, code) in [("left", 123), ("right", 124)] {
            let script = terminal_send_key_script("ttys005", key);
            assert!(
                script.contains(&format!("key code {code}")),
                "{key}: {script}"
            );
            assert!(!script.contains(&format!("keystroke \"{key}\"")));
        }
    }

    #[test]
    fn iterm_enter_remains_a_return_keystroke() {
        assert!(iterm_send_key_script("ttys005", "enter").contains("keystroke return"));
    }

    #[test]
    fn applescript_escape_backslash_and_quotes() {
        assert_eq!(applescript_escape(r#"a"b\c"#), r#"a\"b\\c"#);
    }

    #[test]
    fn iterm_script_finds_tty_and_writes_without_newline() {
        let s = iterm_write_script("ttys005", r#"say "hi""#);
        assert!(s.contains(r#"tty of s is "/dev/ttys005""#));
        // 先文本后回车两步（可校验）
        assert!(s.contains(r#"tell s to write text "say \"hi\"" without newline"#));
        assert!(s.contains(r#"tell s to write text """#)); // 补回车
    }

    // AppleScript 会先编译整个脚本，再执行运行态守卫。只编译，绝不向宿主发送。
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_text_scripts_compile_with_installed_dictionaries() {
        let dir = tempfile::tempdir().unwrap();
        let mut scripts = vec![terminal_do_script("ttys005", "test")];
        if std::path::Path::new("/Applications/iTerm.app").is_dir() {
            scripts.push(iterm_write_script("ttys005", "test"));
            scripts.push(iterm_text_only_script("ttys005", "test"));
        }
        for (index, script) in scripts.iter().enumerate() {
            let result = std::process::Command::new("/usr/bin/osacompile")
                .arg("-o")
                .arg(dir.path().join(format!("{index}.scpt")))
                .arg("-e")
                .arg(script)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }

    #[test]
    fn iterm_send_key_script_dispatch() {
        let s = iterm_send_key_script("ttys005", "1");
        assert!(s.contains(r#"tty of s is "/dev/ttys005""#));
        assert!(s.contains(r#"keystroke "1""#));
        // esc 键码
        assert!(iterm_send_key_script("ttys005", "esc").contains("key code 53"));
        let shift_tab = iterm_send_key_script("ttys005", "shift+tab");
        assert!(shift_tab.contains("key code 48 using shift down"));
        assert!(!shift_tab.contains(r#"keystroke "shift+tab""#));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_gui_fallback_requires_both_zero_write_and_tab_miss() {
        for (fact, message, allowed) in [
            (InjectWriteFact::MayHaveWritten, "Tab not found", false),
            (
                InjectWriteFact::NotWritten,
                "INJECT_FOCUS_UNVERIFIED",
                false,
            ),
            (InjectWriteFact::NotWritten, "Tab not found", true),
        ] {
            let first = Err(InjectFailure {
                fact,
                message: message.into(),
            });
            let mut attempted = false;
            let result = mac_gui_fallback(first, || {
                attempted = true;
                Ok(())
            });
            assert_eq!(attempted, allowed);
            assert_eq!(result.is_ok(), allowed);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn terminal_foreground_guard_bound_claude_enters_locked_approval_path() {
        use crate::inject::macos_console::{MacTerminalHost, ScreenReadTarget, TargetIdentity};
        let tty = "/dev/ttys001".to_string();
        let target = ScreenReadTarget {
            identity: TargetIdentity {
                tty: tty.clone(),
                start: "test".into(),
                foreground: true,
            },
            host: MacTerminalHost::TerminalApp { tty },
        };
        // 占住 GUI 锁，验证生产入口在任何读屏、写入之前进入审批守卫。
        let _guard = gui_key_lock(None).unwrap();
        let failure = send_plain_claude_to_bound_host(0, "test", &target).unwrap_err();
        assert_eq!(failure.fact, InjectWriteFact::NotWritten);
        assert!(failure.message.starts_with("INJECT_GUI_BUSY"));
    }

    #[test]
    fn terminal_script_uses_do_script() {
        let s = terminal_do_script("ttys005", "hi");
        assert!(s.contains(r#"tty of t is "/dev/ttys005""#));
        assert!(s.contains(r#"do script "hi" in t"#));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn claude_draft_requires_complete_wrapped_attachment_in_current_input() {
        let text = r#"看图 <image path="/tmp/example/0117_D.JPG">"#;
        let lines = [
            "──── example ─",
            "❯\u{a0}看图 <image",
            r#"  path="/tmp/exam"#,
            r#"  ple/0117_D.JPG">"#,
            "────",
            "⏸ plan mode on (shift+tab to cycle)",
        ]
        .map(str::to_owned);
        assert!(claude_draft_tail(&lines, text).is_some());
        for bad in [
            text.replace("0117", "0118"),
            text.replace("看图", ""),
            text.replace("example", "elsewhere"),
            text.replace("example", "exam ple"),
        ] {
            assert!(claude_draft_tail(&lines, &bad).is_none());
        }
        let single = ["────", "❯ hi", "⏸ manual mode on · ? for shortcuts"].map(str::to_owned);
        assert!(claude_draft_tail(&single, "hi").is_some());
        assert!(claude_draft_tail(&single, "hi!").is_none());
        let mut extra = lines.to_vec();
        extra.insert(4, "  ".into());
        assert!(claude_draft_tail(&extra, text).is_none());
        let mut history = lines.to_vec();
        history
            .extend(["────", "❯", "────", "⏸ manual mode on · ? for shortcuts"].map(str::to_owned));
        assert!(claude_draft_tail(&history, text).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn terminal_manual_send_rechecks_frame_before_single_enter() {
        let script = terminal_claude_guard_script(
            123,
            "ttys001",
            "Wed Dec 9 08:01:02 2026",
            77,
            true,
            &["────", "❯ hi", "────", "⏸ manual mode on"],
        );
        let bound = script.find("/dev/ttys001").unwrap();
        let compare = script
            .find("actualRow does not start with expectedRow")
            .unwrap();
        assert!(!script.contains("do script"));
        assert_eq!(script.matches("keystroke return").count(), 1);
        assert!(script.contains(r#"(unix id of process "Terminal") is not 77"#));
        assert!(!script.contains(r#"process "Terminal" whose"#));
        assert!(
            !terminal_claude_guard_script(123, "ttys001", "start", 77, false, &["❯"])
                .contains("keystroke")
        );
        let write = script.find("keystroke return").unwrap();
        let foreground = script.find("my verifyForeground()").unwrap();
        assert!(bound < foreground && foreground < compare && compare < write);
        assert!(script.contains("/bin/ps -p 123"));
        assert!(script.contains("Wed Dec 9 08:01:02 2026"));
        assert!(script[compare..write].contains("return \"focus mismatch\""));
    }

    /// 用**生产脚本内的写前守卫**（`do shell script` 实参里的整条管道）跑合成
    /// `ps` 行：只把管道左侧的 `/bin/ps` 换成 `printf`，`/usr/bin/awk` 及其程序
    /// 保持逐字节生产原样。返回值是守卫的真实 stdout（trim 后）。
    #[cfg(target_os = "macos")]
    fn run_production_foreground_guard(bound_start: &str, ps_line: &str) -> String {
        run_production_foreground_guard_raw(bound_start, &format!("printf '%s\\n' '{ps_line}'"))
    }

    /// 同 [`run_production_foreground_guard`]，但管道左侧由调用方给出完整命令——
    /// 用于构造零字节输入、多行污染、上游非零退出等 `printf` 表达不了的情形。
    #[cfg(target_os = "macos")]
    fn run_production_foreground_guard_raw(bound_start: &str, ps_producer: &str) -> String {
        let script = terminal_claude_guard_script(123, "ttys001", bound_start, 77, false, &["❯"]);
        // AppleScript 字符串字面量里的 `\"` / `\\` 在编译后还原为 `"` / `\`；
        // 这里做同样的还原，保证执行的就是运行时那条 shell 管道。
        let shell_line = script
            .lines()
            .find_map(|line| line.trim().strip_prefix("return do shell script \""))
            .and_then(|rest| {
                rest.strip_suffix('"')
                    .map(|inner| inner.replace("\\\"", "\"").replace("\\\\", "\\"))
            })
            .expect("生产脚本必须含写前环境守卫");
        let awk = shell_line
            .split_once(" | /usr/bin/awk")
            .map(|(_, rest)| rest)
            .unwrap_or_else(|| panic!("守卫必须经 /usr/bin/awk：{shell_line}"));
        assert!(
            shell_line.starts_with("/bin/ps -p 123 "),
            "守卫必须绑定本次 pid：{shell_line}"
        );
        let command = format!("{ps_producer} | /usr/bin/awk{awk}");
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&command)
            .output()
            .expect("应能执行生产守卫");
        if !output.status.success() {
            panic!("生产守卫必须正常退出：{command}");
        }
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// 中文 `lstart` 只有 4 段（整行 8 列），英文 5 段（9 列）。生产守卫必须
    /// 按右侧固定后缀解析，两种语言各自与已绑定启动时间逐字比较后都只输出
    /// `bound`——修复前写死 `$2..$6` 会让中文行错位并拒绝写入。
    #[cfg(target_os = "macos")]
    #[test]
    fn terminal_foreground_guard_accepts_en_and_localized_start() {
        assert_eq!(
            run_production_foreground_guard(
                "Fri Dec 11 15:21:17 2026",
                "ttys001 Fri Dec 11 15:21:17 2026 91401 91401 S+"
            ),
            "bound"
        );
        assert_eq!(
            run_production_foreground_guard(
                "五 12月/11 15:21:17 2026",
                "ttys001 五 12月/11 15:21:17 2026 91401 91401 S+"
            ),
            "bound"
        );
    }

    /// 写前守卫的拒绝面：错 TTY / 启动时间不符（含跨语言比较）/ 进程组不等或
    /// 非正 / 非法进程组 / 无 `+` / `T` `Z` 状态 / 截断 / 空输入，一律不输出
    /// `bound`（脚本据此 `focus mismatch`，停在写前）。
    #[cfg(target_os = "macos")]
    #[test]
    fn terminal_foreground_guard_rejects_unbound_identities() {
        let start = "五 12月/11 15:21:17 2026";
        for (name, line) in [
            ("错 TTY", "ttys002 五 12月/11 15:21:17 2026 91401 91401 S+"),
            (
                "启动时间不符",
                "ttys001 五 12月/11 15:22:00 2026 91401 91401 S+",
            ),
            (
                "跨语言启动时间",
                "ttys001 Fri Dec 11 15:21:17 2026 91401 91401 S+",
            ),
            (
                "非前台进程组",
                "ttys001 五 12月/11 15:21:17 2026 91401 91402 S+",
            ),
            ("零进程组", "ttys001 五 12月/11 15:21:17 2026 0 0 S+"),
            (
                "pgid 非数字",
                "ttys001 五 12月/11 15:21:17 2026 abc 91401 S+",
            ),
            (
                "tpgid 非数字",
                "ttys001 五 12月/11 15:21:17 2026 91401 abc S+",
            ),
            ("无 +", "ttys001 五 12月/11 15:21:17 2026 91401 91401 S"),
            ("T 状态", "ttys001 五 12月/11 15:21:17 2026 91401 91401 T+"),
            ("Z 状态", "ttys001 五 12月/11 15:21:17 2026 91401 91401 Z+"),
            (
                "状态列非状态字母",
                "ttys001 五 12月/11 15:21:17 2026 91401 91401 ++",
            ),
            (
                "截断缺状态列",
                "ttys001 五 12月/11 15:21:17 2026 91401 91401",
            ),
            ("日期无时刻", "ttys001 五 12月/11 2026 91401 91401 S+"),
        ] {
            assert_eq!(
                run_production_foreground_guard(start, line),
                "",
                "{name} 必须停在写前：{line}"
            );
        }
    }

    /// 契约边界：守卫核对的是**可信的单行 `ps` 输出**。零字节输入、恰好 8 列但
    /// 绑定串也畸形、以及多行污染（哪怕其中一行完全合法）都不算核实成功。
    /// `ps` 真正失败时 stdout 为空（不产出任何行）→ 守卫无输出，脚本停在写前。
    #[cfg(target_os = "macos")]
    #[test]
    fn terminal_foreground_guard_requires_one_trusted_ps_row() {
        let start = "五 12月/11 15:21:17 2026";
        let good = "ttys001 五 12月/11 15:21:17 2026 91401 91401 S+";
        // 零字节输入（不是「一个空行」）
        assert_eq!(
            run_production_foreground_guard_raw(start, "printf ''"),
            "",
            "零字节输入必须停在写前"
        );
        // 恰好 8 列、但启动时间缺时刻（`Fri Dec 11 2026` 也是 4 段）：
        // 两侧同形也必须被冒号判据拒绝——这条真正走到 `obs ~ /:/` 那一支。
        assert_eq!(
            run_production_foreground_guard(
                "Fri Dec 11 2026",
                "ttys001 Fri Dec 11 2026 91401 91401 S+"
            ),
            "",
            "绑定串缺时刻必须停在写前"
        );
        assert_eq!(
            run_production_foreground_guard(
                "五 12月/11 2026",
                "ttys001 五 12月/11 2026 91401 91401 S+"
            ),
            "",
            "中文绑定串缺时刻必须停在写前"
        );
        // 多行污染：合法行 + 非法行 / 两条合法行
        assert_eq!(
            run_production_foreground_guard_raw(
                start,
                &format!("printf '%s\\n%s\\n' '{good}' 'ttys001 五 12月/11 15:21:17 2026 91401 91402 S+'")
            ),
            "",
            "混入非法行必须停在写前"
        );
        assert_eq!(
            run_production_foreground_guard_raw(
                start,
                &format!("printf '%s\\n%s\\n' '{good}' '{good}'")
            ),
            "",
            "多行输出不得计为核实成功"
        );
        // `ps -p <不存在 pid>` 的真实形状：退出码 1，stdout 与 stderr 都为空
        // → 守卫无输出。这里按同一形状注入（无任何行）。
        assert_eq!(
            run_production_foreground_guard_raw(start, "false"),
            "",
            "上游无输出时守卫必须停在写前"
        );
    }

    #[test]
    fn terminal_send_key_script_activate_and_keystroke() {
        // Terminal.app 单键走「activate + keystroke」变体，标签级 tty 精确匹配
        let s = terminal_send_key_script("ttys005", "1");
        assert!(s.contains(r#"tty of t is "/dev/ttys005""#));
        assert!(s.contains(r#"keystroke "1""#));
        assert!(terminal_send_key_script("ttys005", "enter").contains("keystroke return"));
        assert!(terminal_send_key_script("ttys005", "esc").contains("key code 53"));
        let shift_tab = terminal_send_key_script("ttys005", "shift+tab");
        assert!(shift_tab.contains("key code 48 using shift down"));
        assert!(!shift_tab.contains(r#"keystroke "shift+tab""#));
    }

    // 这里只检查生成的脚本，不执行 AppleScript，不能证明焦点检查与发键的原子性。
    fn assert_key_guards_precede_action(script: &str, tty_guard: &str, process: &str) {
        let normalized = script.split_whitespace().collect::<Vec<_>>().join(" ");
        let action = normalized.find("keystroke return").expect("缺少按键动作");
        let before_action = &normalized[..action];
        let tty = before_action
            .rfind(tty_guard)
            .expect("缺少发键前最终 TTY 失配终止守卫");
        let focus_guard = format!(
            "if frontmost of process \"{process}\" is false then return \"focus mismatch app\""
        );
        let focus = before_action
            .rfind(&focus_guard)
            .expect("缺少发键前前台失配终止守卫");
        assert!(tty < focus, "最终 TTY 守卫必须先于前台守卫和发键：{script}");
    }

    #[test]
    fn iterm_key_script_stops_on_focus_mismatch_before_key() {
        let script = iterm_send_key_script("ttys005", "enter");
        assert_key_guards_precede_action(
            &script,
            r#"if tty of current session of current tab of current window is not "/dev/ttys005" then return "focus mismatch tty""#,
            "iTerm2",
        );
    }

    #[test]
    fn terminal_key_script_stops_on_focus_mismatch_before_key() {
        let script = terminal_send_key_script("ttys005", "enter");
        assert_key_guards_precede_action(
            &script,
            r#"if tty of selected tab of front window is not "/dev/ttys005" then return "focus mismatch tty""#,
            "Terminal",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn high_impact_keys_use_split_ready_then_key_scripts() {
        // 设计 A 结构锁：高影响键必须拆成 ready 脚本 + final 脚本——ready 段
        // 只聚焦不按键（含 ready 循环）；final 段不等待、守卫仍先于 keystroke。
        for key in ["enter", "tab", "1", "9"] {
            assert!(is_high_impact_key(key), "{key} 应为高影响键");
            for (ready, final_script, tty_guard, process) in [
                (
                    iterm_focus_ready_script("ttys005"),
                    iterm_send_key_final_script("ttys005", key),
                    r#"if tty of current session of current tab of current window is not "/dev/ttys005" then return "focus mismatch tty""#,
                    "iTerm2",
                ),
                (
                    terminal_focus_ready_script("ttys005"),
                    terminal_send_key_final_script("ttys005", key),
                    r#"if tty of selected tab of front window is not "/dev/ttys005" then return "focus mismatch tty""#,
                    "Terminal",
                ),
            ] {
                assert!(ready.contains("repeat 20 times"), "ready 段须等待聚焦");
                assert!(
                    !ready.contains("keystroke") && !ready.contains("key code"),
                    "ready 段不得发键：{key}"
                );
                assert!(
                    !final_script.contains("repeat 20 times"),
                    "final 段不得重跑 ready 等待窗"
                );
                if key == "enter" {
                    assert_key_guards_precede_action(&final_script, tty_guard, process);
                }
            }
        }
        for key in ["esc", "left", "up", "0", "shift+tab"] {
            assert!(!is_high_impact_key(key), "{key} 不应拆成两段式");
        }
    }

    #[test]
    fn iterm_scripts_use_exact_tty() {
        // P2-3 回归锁：iTerm2 两脚本 tty 一律全路径相等匹配（contains 会
        // ttys005 撞 ttys0050——前缀撞号），脚本内补 /dev/ 前缀
        let w = iterm_write_script("ttys005", "hi");
        assert!(w.contains(r#"tty of s is "/dev/ttys005""#));
        assert!(!w.contains(r#"tty of s contains"#));
        let k = iterm_send_key_script("ttys005", "1");
        assert!(k.contains(r#"tty of s is "/dev/ttys005""#));
        assert!(!k.contains(r#"tty of s contains"#));
    }

    #[test]
    fn tmux_pane_match_is_full_path() {
        // P2-3 回归锁：parse_panes_find 全路径相等——构造清单含 /dev/ttys100
        // 与 /dev/ttys1000，喂 /dev/ttys100 只命中前者（旧 contains 实现会先
        // 撞上 ttys1000 那行——前缀撞号）
        let lines: Vec<String> = ["/dev/ttys1000 main:0.0", "/dev/ttys100 work:1.2"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            parse_panes_find(&lines, "/dev/ttys100").as_deref(),
            Some("work:1.2")
        );
        assert_eq!(
            parse_panes_find(&lines, "/dev/ttys1000").as_deref(),
            Some("main:0.0")
        );
        // 裸后缀不命中：/dev/ 归一是执行层薄壳职责，纯函数只认全路径
        assert_eq!(parse_panes_find(&lines, "ttys100"), None);
        // 无命中 / 畸形行（只有 tty 无 target）→ None
        assert_eq!(parse_panes_find(&lines, "/dev/ttys7"), None);
        let malformed = vec!["/dev/ttys100".to_string()];
        assert_eq!(parse_panes_find(&malformed, "/dev/ttys100"), None);
    }

    #[test]
    fn terminal_scripts_traverse_tabs() {
        // P2-4 回归锁：Terminal 两脚本遍历窗口全部标签页（后台标签可达），
        // tty 按标签级全路径相等匹配
        let d = terminal_do_script("ttys005", "hi");
        assert!(d.contains("repeat with t in tabs of w"));
        assert!(d.contains(r#"tty of t is "/dev/ttys005""#));
        assert!(d.contains(r#"do script "hi" in t"#)); // 命中标签页本体
        assert!(d.contains("set index of w to 1")); // 既有纪律不回退

        let k = terminal_send_key_script("ttys005", "1");
        assert!(k.contains("repeat with t in tabs of w"));
        assert!(k.contains(r#"tty of t is "/dev/ttys005""#));
        // 先选后发：set selected tab 前置于 keystroke（后台标签先拉前台再发键）
        let select = k
            .find(r#"set selected tab of w to t"#)
            .expect("selected tab 前置");
        let stroke = k.find(r#"keystroke "1""#).expect("keystroke 后置");
        assert!(select < stroke);
        // 负断言：activate 首次出现必须在 set selected tab 之后——旧缺陷形态
        // 「未命中也抢焦点（activate 置顶，没找到目标照样把 App 拉前台）」不得回归
        let activate = k.find("activate").expect("activate 后置");
        assert!(select < activate);

        // 组合断言：applescript_escape 载荷穿过标签循环后仍以转义形态落在
        // 标签级 do script 里（转义在构造层完成，标签遍历不改写载荷）
        let e = terminal_do_script("ttys005", r#"say "hi""#);
        assert!(e.contains(r#"do script "say \"hi\"" in t"#));
    }

    /// 假布局（测试缝）：vk_of 恒等映射、scan_of = vk+1——不触任何平台 FFI，
    /// 跨平台确定可测（真实键位映射归 WinKeyLayout，实机验证归 Task 12）。
    struct FakeLayout;

    impl KeyLayout for FakeLayout {
        fn vk_of(&self, c: char) -> u16 {
            c as u16
        }
        fn scan_of(&self, vk: u16) -> u16 {
            vk + 1
        }
    }

    #[test]
    fn text_records_pair_with_vk_scan() {
        let r = text_records("ab", &FakeLayout);
        assert_eq!(r.len(), 4);
        assert_eq!(
            (r[0].vk, r[0].scan, r[0].ch, r[0].down),
            (b'a' as u16, b'a' as u16 + 1, b'a' as u16, true)
        );
        assert!(!r[1].down); // 成对；keyup 由各家过滤/忽略（M6R F4 无双写）
    }

    #[test]
    fn enter_is_vk_form() {
        // 三家统一 VK 回车（B 族丢 vk=0 控制字符，M6R F3）
        let r = enter_records(&FakeLayout);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].vk, 0x0D); // VK_RETURN 钉值
        assert_eq!(r[0].ch, 0x0D);
        assert!(r[0].scan > 0);
    }

    #[test]
    fn control_keys_and_domain() {
        assert!(control_records("esc", &FakeLayout).is_some());
        assert!(control_records("tab", &FakeLayout).is_some());
        assert!(control_records("我们", &FakeLayout).is_none()); // 域外 None——域校验（P2-2）
    }

    /// space 入域（2026-09-24，claude 多选切勾）：VK_SPACE+字符 0x20，与 enter/esc/
    /// tab/backspace 同形（vk 与 ch 同值、成对 down/up）；裸 " " 仍域外（命名键
    /// 单一口径，防调用方两种写法漂移）
    #[test]
    fn space_key_records_are_vk_form() {
        let r = control_records("space", &FakeLayout).unwrap();
        assert_eq!(r.len(), 2, "成对 down/up");
        assert_eq!((r[0].vk, r[0].ch, r[0].down), (0x20, 0x20, true));
        assert!(!r[1].down);
        assert!(
            control_records(" ", &FakeLayout).is_none(),
            "裸空格仍域外——只认命名键 \"space\""
        );
    }

    #[test]
    fn vt_seq_is_char_stream() {
        // A 族方向键：整条单批原子写的字符流
        let r = vt_seq_records("\x1b[A");
        assert!(r.iter().all(|k| k.vk == 0 && k.scan == 0));
        assert_eq!(r[0].ch, 0x1B_u16);
    }

    #[test]
    fn vk_arrow_for_crossterm() {
        // B 族方向键：VK+scan、char=0
        let r = vk_arrow_records("up", &FakeLayout).unwrap();
        assert_eq!(r[0].ch, 0);
        assert!(r[0].vk > 0 && r[0].scan > 0);
    }

    #[test]
    fn text_records_non_ascii_char_stream() {
        // 非 ASCII 一律 vk=0/scan=0 纯字符流（M6R 实证 vk=0 被消费，ConIn.ps1 口径）
        let r = text_records("我😀", &FakeLayout);
        assert_eq!(r.len(), 6); // 我 2 事件 + 😀（代理对 2 unit 各成对）4 事件
        assert!(r.iter().all(|k| k.vk == 0 && k.scan == 0));
        // '我'（U+6211）：单 BMP code unit 成对 down/up
        assert_eq!(
            (r[0].vk, r[0].scan, r[0].ch, r[0].down),
            (0, 0, 0x6211, true)
        );
        assert!(!r[1].down);
        // '😀'（U+1F600）：两个代理 code unit（高 U+D83D / 低 U+DE00）各成对
        // （0xD83D/0xDE38 是 😸 U+1F638 的代理对——评审原文数值笔误，此处按
        // U+1F600 数学真值钉死）
        assert_eq!((r[2].ch, r[2].down), (0xD83D, true));
        assert_eq!((r[3].ch, r[3].down), (0xD83D, false));
        assert_eq!((r[4].ch, r[4].down), (0xDE00, true));
        assert_eq!((r[5].ch, r[5].down), (0xDE00, false));
    }

    #[test]
    fn control_records_single_char_domain() {
        // 生产审批键路径："y"/"1" 单字符域内（FakeLayout 下 vk = c as u16），成对 down/up
        let y = control_records("y", &FakeLayout).unwrap();
        assert_eq!(y.len(), 2);
        assert_eq!(
            (y[0].vk, y[0].ch, y[0].down),
            (b'y' as u16, b'y' as u16, true)
        );
        assert!(!y[1].down);
        let one = control_records("1", &FakeLayout).unwrap();
        assert_eq!((one[0].vk, one[0].ch), (b'1' as u16, b'1' as u16));
        // 域内边界钉值：esc/tab
        assert_eq!(control_records("esc", &FakeLayout).unwrap()[0].vk, 0x1B);
        assert_eq!(control_records("tab", &FakeLayout).unwrap()[0].vk, 0x09);
        // 域外（空串/多字符/单字符标点）→ None
        assert!(control_records("", &FakeLayout).is_none());
        assert!(control_records("ok", &FakeLayout).is_none());
        assert!(control_records("!", &FakeLayout).is_none());
        // 大写 "Y" → Some：实现域 = is_ascii_alphanumeric（含 A-Z），较计划文字
        // 「a-z 0-9」取宽——良性偏离，保持旧 key_to_windows_vk 行为（VK 大写位
        // 大小写同键），此处钉值申报
        assert!(control_records("Y", &FakeLayout).is_some());
        // F7⑨ 大写键 ch 原码差异补申报：与旧实现差异——大写键 ch = c as u16
        // （0x59 'Y'），而旧 key_to_windows_vk 路径 ch 取小写 0x79——VK 位相同
        // （VkKeyScanW 大小写同键位），UnicodeChar 字面更忠实于输入；Task 2 评审
        // 已申报，此处补测试侧留痕
    }

    /// E1⑤ Ctrl+C 黑名单（裁19）：唯一禁注键=ctrl+c，原因文案点名 opencode 退出
    /// 应用；其余键（域内域外皆然）不归黑名单管（域外由域校验拒绝）。
    /// 还原动作（变异）：把黑名单改成恒 None → 本测试先红。
    #[test]
    fn forbidden_key_blacklists_ctrl_c() {
        let reason = forbidden_key_reason("ctrl+c").expect("ctrl+c 必须被禁注");
        assert!(
            reason.contains("opencode"),
            "原因文案必须点名危害（opencode 退出应用）：{reason}"
        );
        assert!(
            forbidden_key_reason("ctrl+s").is_none(),
            "ctrl+s 未列黑名单（未复验前由域校验拒绝）"
        );
        for k in ["enter", "esc", "tab", "y", "1", "ctrl+z", ""] {
            assert!(forbidden_key_reason(k).is_none(), "{k:?} 不在黑名单");
        }
    }

    /// 探针假体（#79 上提验收）：只记通道派发是否发生，不真注入——用来断言
    /// **引擎入口**的黑名单在通道派发之前生效（macOS 传统 locate 链曾从这里漏过，
    /// 本测试在任意平台跑都能锁住这个口子，不依赖 mac 宿主）。
    struct ProbeInjector {
        dispatched: std::sync::Mutex<Vec<String>>,
    }
    impl Injector for ProbeInjector {
        fn locate_and_inject(&self, _pid: u32, _text: &str) -> Result<(), String> {
            unreachable!("本测试只打单键口")
        }
        fn locate_and_send_key_inner(&self, _pid: u32, key: &str) -> Result<(), String> {
            self.dispatched.lock().unwrap().push(key.to_string());
            Ok(())
        }
    }

    /// #79 上提的主验收：黑名单在 [`Injector::locate_and_send_key`] 入口生效——
    /// 禁注键拿 Err 且**通道派发零发生**；放行键照常到达通道；`_spec` 默认路径
    /// （macOS 走的就是它）经入口转发，同受检。
    /// 还原动作（变异）：删掉入口守卫、trait 直接透传 → 前两段断言红。
    #[test]
    fn engine_entry_blacklist_guards_all_channels() {
        let probe = ProbeInjector {
            dispatched: std::sync::Mutex::new(Vec::new()),
        };
        // 禁注键：入口拒绝，且没有任何通道派发被触发
        let err = probe
            .locate_and_send_key(42, "ctrl+c")
            .expect_err("ctrl+c 必须在引擎入口被拒（与平台无关）");
        assert!(err.contains("opencode"), "拒绝原因点名危害：{err}");
        assert!(
            probe.dispatched.lock().unwrap().is_empty(),
            "禁注键不得触达任何通道派发"
        );
        // 放行键：照常到达通道
        probe.locate_and_send_key(42, "enter").expect("enter 放行");
        assert_eq!(*probe.dispatched.lock().unwrap(), vec!["enter".to_string()]);
        // spec 默认路径（macOS 生产路径）经入口转发 → 同受检
        let err = probe
            .locate_and_send_key_spec(42, "ctrl+c", &crate::inject::families::FALLBACK_SPEC)
            .expect_err("spec 路径同样必须被入口黑名单拦下");
        assert!(err.contains("opencode"));
        assert_eq!(
            *probe.dispatched.lock().unwrap(),
            vec!["enter".to_string()],
            "spec 路径的禁注键同样零通道派发"
        );
    }

    #[test]
    fn vk_arrow_records_pins_and_domain() {
        // B 族方向键四键钉值（VK_UP/VK_DOWN/VK_LEFT/VK_RIGHT）；ch=0、scan=vk+1（FakeLayout）
        let pins = [
            ("up", 0x26u16),
            ("down", 0x28),
            ("left", 0x25),
            ("right", 0x27),
        ];
        for (name, vk) in pins {
            let r = vk_arrow_records(name, &FakeLayout).unwrap();
            assert_eq!(r.len(), 2); // 成对 down/up
            assert_eq!(
                (r[0].vk, r[0].scan, r[0].ch, r[0].down),
                (vk, vk + 1, 0, true)
            );
            assert!(!r[1].down);
        }
        // 域外：未知键名 + 大小写敏感（"Up" ≠ "up"）→ None
        assert!(vk_arrow_records("bad", &FakeLayout).is_none());
        assert!(vk_arrow_records("Up", &FakeLayout).is_none());
    }
}
