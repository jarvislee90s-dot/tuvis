// 会话内容读取层（M3 Task 7，C2 后端）：八工具统一出口（P9）
//
// 每个工具从其原生存储读取消息流尾部，映射为统一的 `SessionMessage`（camelCase，
// 对齐移动端契约）。映射关系逐工具对齐既有 parser（monitor/*_parser.rs）的实测格式：
// - zcode    → ~/.zcode/cli/db/db.sqlite（message/part 表，见 zcode_parser.rs 数据事实）
// - dsh      → ~/.dsh/sessions/<project>/<dir>/session.vN.jsonl.zstd（代际日志，dsh/log.rs）
// - claude   → ~/.claude/projects/*/<session-uuid>.jsonl（role + content[] 块协议）
// - codex    → ~/.codex/sessions/**/rollout-*.jsonl（type+payload 协议）优先，
//              未命中回退 thread_history_*.sqlite 的 thread_items（APP 线路，codex_thread_parser）
// - kimi     → session_index.jsonl 定位 + agents/main/wire.jsonl 事件流
// - workbuddy → ~/.workbuddy/projects/*/<sessionId>.jsonl（OpenAI 风格 type/role/content）
// - opencode → ~/.local/share/opencode/opencode.db（message/part 表）
// - openclaw → ~/.openclaw/state/openclaw.sqlite 的 acp_replay_events（ACP 协议 replay 日志，
//              2026-09-15 实机探测确认）；无该存储 → Err 优雅降级（Task 7 裁决，不阻塞其余七工具）
//
// 预算说明：本层是**按需单会话读取**（移动端点开详情才调用），不是 3 秒轮询路径，
// 不接 monitor::session_scan 的 L2/L3 缓存；但有界防御——文件读取一律走尾部窗口
// （read_recent_lines，512KB 上限），SQLite 查询一律 LIMIT + 参数化（session_id 走 ?1 占位，
// LIMIT 为 usize 格式化无注入面）。
//
// 测试约束（宪法级）：一律 tempdir / tmp sqlite / 黄金夹具，绝不触真实 ~/.zcode ~/.dsh 等；
// 生产薄壳只做 dirs::home_dir() → `*_with(home)` 注入核的转发（zcode_home_with 先例）。

use crate::monitor::app_status::EntryOrigin;
use serde::Serialize;
use std::path::Path;

#[cfg(any(target_os = "macos", test))]
#[path = "claude_pending.rs"]
mod claude_pending;
#[cfg(test)]
use claude_pending::claude_native_pending_from_lines;

#[cfg(target_os = "macos")]
pub(crate) fn claude_live_pending(
    sid: &str,
    pid: u32,
) -> Option<claude_pending::ClaudePendingQuestion> {
    claude_pending::live_pending(sid, pid)
}

/// **mark 来源的写前原生绑定**（1B fix6 · 任务 1 扩展）：把 Hook 通道的实例绑定到
/// 同会话主转写里**唯一**且**题面逐题全等**的未闭合 `AskUserQuestion` 调用，
/// 返回与 scan 同形态的 `claude:tool_use:<id>`。取不到 → None（保持旧语义）。
#[cfg(target_os = "macos")]
pub(crate) fn claude_native_binding_for_mark(
    sid: &str,
    questions: &[crate::inject::question::Question],
) -> Option<String> {
    claude_pending::native_pending_binding_for_mark(sid, questions)
}

/// **原生已闭合的 AskUserQuestion 调用**（有界尾读主会话转写；严格配对同会话同
/// `tool_use.id` 的**成功** tool_result）。只供宿主在持锁路径里重算原生锚做收口，
/// 不产生答案副本、不当作网页送达证据。读失败/截断/身份不符 → 空集（保守）。
#[cfg(target_os = "macos")]
pub(crate) fn claude_closed_question_calls(
    sid: &str,
) -> (
    Vec<claude_pending::ClaudeClosedQuestionCall>,
    Option<claude_pending::Replacement>,
) {
    claude_pending::closed_calls_for_session(sid)
}

/// **1B 严格原生回执**（有界快照尾读，macOS 专属）：同会话主转写里是否存在与可信
/// 精确 native id（`claude:tool_use:<id>`）严格配对的唯一成功 AskUserQuestion
/// 调用，且 `toolUseResult.answers` 与预设答案逐题全等（见
/// `claude_pending::claude_native_receipt_answers_match` 的锁定口径）。
/// 同一绝对 `deadline` 在取信前复核：读期间/读后过期、超窗、读失败/身份不符 → false。
/// 只产出 bool 证据，不存储/不回传任何答案正文。
#[cfg(target_os = "macos")]
pub(crate) fn claude_native_receipt_match(
    sid: &str,
    instance_id: &str,
    questions: &[crate::inject::question::Question],
    answers: &[crate::inject::question::BatchAnswer],
    deadline: std::time::Instant,
) -> bool {
    claude_pending::native_receipt_match_for_session(sid, instance_id, questions, answers, deadline)
}

/// 统一消息条目（camelCase 序列化 = 移动端契约，勿改字段名）。
/// `seq` 是返回数组内的稳定顺序号（0 起文件序递增，前端按 seq 排序稳定）；
/// `collapsed`：thinking 与 tool-call 默认折叠（plan 一等卡片恒展开）。
/// **原生待答实例的可核验生命周期证据**（round 6）。
///
/// 展示投影会跳过 `turn.ended` / `interaction.resolved` 等终止事件；只靠严格读取
/// 展示页会把历史问答当成当前待答。这里对**原始记录**做正向核验：
///
/// - Kimi：最后一条 `tool.call`（question 形态）后不得有 `tool.result`、`turn.end`、
///   `interaction.resolved`、`cancelled`/`rejected`/`aborted` 等终止事件；实例取
///   `toolCallId`；解析失败/空 id/终态在场 → None。
/// - OpenCode：最后一条 question part 必须处于**待答状态**（`state.status == "pending"`
///   或其等价正向字段），且无后续 tool-result；实例取 part id/callID。
///
/// 两个入口都是纯函数，便于用真实 raw 夹具回归；读失败/未知一律 None（只读）。
/// wire 事件流内携带的会话 id 是否与目标会话不符（P1：跨会话日志冒用）。
///
/// Kimi wire 行可能带 `session_id` / `sessionId`（顶层或 `event` 内）；只要出现
/// 任何一个非空且不等于目标 sid 的值即视为不符（拒绝）；未携带则视为无法核对，
/// 由「目录归属 + 无跟链」承担证明（不额外拒绝）。
/// 单行级身份门：非计划审批事件一律通过；`kind=approval` 且
/// `request.display.kind=plan_review` 的事件，必须自带 `request.sessionId` 且等于
/// 目标会话，否则整行丢弃（无法证明 → 不产卡片、不签令牌）。
fn kimi_plan_event_identity_ok(line: &str, sid: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return true; // 非 JSON 行映射层自行跳过；不在此处放大拒绝面
    };
    let is_plan_review = v.get("kind").and_then(|k| k.as_str()) == Some("approval")
        && v.pointer("/request/display/kind").and_then(|k| k.as_str()) == Some("plan_review");
    if !is_plan_review {
        return true;
    }
    v.pointer("/request/sessionId")
        .or_else(|| v.pointer("/request/session_id"))
        .and_then(|x| x.as_str())
        == Some(sid)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KimiWireIdentity {
    /// 每一行都携带身份且全部等于目标 sid（正向证明）。
    Match,
    /// 出现过不等于目标 sid 的身份，或行无法解析（明确不可信）。
    Mismatch,
    /// 未携带任何身份字段 / 空流：位置可信但身份无证 → 只读降级。
    Absent,
}

fn kimi_wire_identity(lines: &[String], sid: &str) -> KimiWireIdentity {
    let mut saw_id = false;
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            // 解析失败 = 未知：保守按不可信处理。
            return KimiWireIdentity::Mismatch;
        };
        // 真实 wire 的审批请求把身份嵌在 `request.sessionId`（黄金夹具同形）；
        // 兼容顶层与 `event` 包裹，三处都要核对。
        let event = v.get("event").unwrap_or(&v);
        let request = v
            .get("request")
            .or_else(|| event.get("request"))
            .unwrap_or(&serde_json::Value::Null);
        for holder in [&v, event, request] {
            for key in ["session_id", "sessionId", "sessionID"] {
                if let Some(id) = holder.get(key).and_then(|x| x.as_str()) {
                    if !id.is_empty() {
                        saw_id = true;
                        if id != sid {
                            return KimiWireIdentity::Mismatch;
                        }
                    }
                }
            }
        }
    }
    if saw_id {
        KimiWireIdentity::Match
    } else {
        KimiWireIdentity::Absent
    }
}

/// 问答证据读口：只拒**明确不一致**。事件流未携带身份字段时（Absent）保持
/// 既有「目录归属 + 全链 nofollow」证明（真实 wire 的问答事件常不带 sessionId，
/// 一律拒绝会把正常问答打死）；计划令牌另有逐事件**正证**（缺字段即丢行）。
fn kimi_lines_session_id_mismatch(lines: &[String], sid: &str) -> bool {
    kimi_wire_identity(lines, sid) == KimiWireIdentity::Mismatch
}

/// Kimi wire.jsonl 的**受限读**（审批展示/令牌与问答证据共用，P1）：
/// 从 sessions 数据根起逐级 O_NOFOLLOW 打开（不允许 wire 或中间目录是 symlink/
/// junction），并核对事件流内的原生会话 id（见 [`kimi_lines_session_id_mismatch`]）。
/// 任何一项无法证明 → Err / None（调用方拒绝，不降级到跟随读）。
pub(crate) fn read_kimi_wire_nofollow(
    sessions_root: &Path,
    wire: &Path,
    size_hint: usize,
) -> Result<(Vec<String>, bool), String> {
    // 严格/展示两条调用方共用同一安全边界：不因调用方 strict=false 而退化为
    // 跟随读（那是「A 的 wire 指向 B 日志」冒用面的来源）。
    let max_bytes = byte_budget(size_hint);
    crate::monitor::jsonl::read_recent_lines_with_budget_under(
        sessions_root,
        wire,
        line_budget(size_hint),
        max_bytes,
    )
    .map_err(|e| format!("CONTENT_KIMI_WIRE_SYMLINK: kimi wire 不可安全打开: {e}"))
}

pub fn kimi_native_pending_from_lines(lines: &[String]) -> Option<String> {
    // 真实 wire 形态（2026-10 实录）：`tool.call` 位于
    // `{"type":"context.append_loop_event","event":{...}}`，`args` 是**对象**，
    // 实例 ID 规范与展示层一致：`kimi:tool_call:<toolCallId>`。
    //
    // round 8 Critical：**发起调用 ≠ 仍在等答案**。必须找到与该 toolCallId 配对的
    // 当前挂起证据 `interaction.request`（并确认其后无 `interaction.resolved`），
    // 且该调用属于**当前回合**（其前最近的回合边界是 `turn.prompt`）。任何新用户
    // 回合 / 终止 / 不完整包装 / 未知结构都会使旧候选失效。
    //
    // 返回值：真正命中当前挂起问答时返回 `kimi:tool_call:<id>`；否则 None。
    let mut pending_call: Option<String> = None;
    let mut pending_requested = false;
    let mut loop_lines_ok = true;
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            return None; // 原始行解析失败 = 未知 → 只读
        };
        // round 11 P1：外层 type 缺失 / null / 非字符串 = 无法判定记录种类 → 未知。
        let outer = v.get("type").and_then(|x| x.as_str())?;
        // round 9：append_loop_event 的结构必须**有效**——事件对象缺失 / null /
        // 非对象 / 事件 type 非字符串，都是「无法重建生命周期」→ 整体未知。
        if outer == "context.append_loop_event" {
            match v.get("event") {
                Some(serde_json::Value::Object(ev)) => match ev.get("type") {
                    Some(serde_json::Value::String(_)) => {}
                    _ => {
                        loop_lines_ok = false;
                        continue;
                    }
                },
                _ => {
                    loop_lines_ok = false;
                    continue;
                }
            }
        }
        let event = v.get("event").unwrap_or(&v);
        let kind = event.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let is_loop = outer == "context.append_loop_event";
        match (is_loop, kind) {
            (true, "tool.call") | (false, "tool.call") | (false, "tool_call") => {
                let args_json: Option<String> = match event.get("args") {
                    Some(serde_json::Value::String(s)) => Some(s.clone()),
                    Some(v) if !v.is_null() => serde_json::to_string(v).ok(),
                    _ => event
                        .get("toolInput")
                        .or_else(|| event.get("arguments"))
                        .or_else(|| event.get("input"))
                        .and_then(|x| x.as_str())
                        .map(str::to_string),
                };
                let is_question = args_json
                    .as_deref()
                    .is_some_and(|a| crate::inject::question::parse_questions(a).is_some());
                if is_question {
                    pending_call = event
                        .get("toolCallId")
                        .or_else(|| event.get("id"))
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    pending_requested = false;
                }
            }
            // 新的用户回合开始：旧调用不再属于当前回合。
            (true, "turn.prompt")
            | (false, "turn.prompt")
            | (true, "turn.steer")
            | (false, "turn.steer") => {
                pending_call = None;
                pending_requested = false;
            }
            (true, "tool.result") | (false, "tool.result") | (false, "tool_result") => {
                pending_call = None;
                pending_requested = false;
            }
            (true, "turn.cancel")
            | (true, "turn.ended")
            | (true, "turn.end")
            | (true, "prompt.aborted")
            | (true, "interaction.cancel")
            | (true, "session.end")
            | (true, "prompt.end")
            | (true, "turn.failed") => {
                pending_call = None;
                pending_requested = false;
            }
            (false, "turn.cancel")
            | (false, "turn.ended")
            | (false, "turn.end")
            | (false, "prompt.aborted")
            | (false, "interaction.cancel")
            | (false, "session.end")
            | (false, "prompt.end")
            | (false, "turn.failed") => {
                pending_call = None;
                pending_requested = false;
            }
            _ => {}
        }
        // 挂起证据：interaction.request 必须与当前 toolCallId 配对。
        if outer == "interaction.request" || kind == "interaction.request" {
            // round 10 Important：**先校验生命周期请求的结构**，再据调用 ID 更新。
            // 字段缺省 = question（兼容旧夹具）；显式 null / 非字符串 / 未知枚举
            // 都是无效值 → 整体未知（不能被当成兼容缺省）。
            let kind_value = v.get("kind");
            let kind_is_valid = match kind_value {
                None => true,
                Some(serde_json::Value::String(k)) => k == "question" || k == "approval",
                Some(_) => false, // 显式 null / 数字 / 对象 → 无效
            };
            if !kind_is_valid {
                loop_lines_ok = false;
                pending_requested = false;
            } else {
                let is_question =
                    kind_value.is_none() || kind_value.and_then(|k| k.as_str()) == Some("question");
                // 调用 ID：缺失或非字符串 = 结构损坏 → 未知。
                let req_id = v
                    .get("toolCallId")
                    .or_else(|| v.pointer("/request/toolCallId"));
                match req_id {
                    None => {
                        // 无 ID 的请求不能改变生命周期（可能是无关/损坏记录）→ 未知。
                        loop_lines_ok = false;
                        pending_requested = false;
                    }
                    Some(serde_json::Value::String(id)) => {
                        if pending_call.as_deref() == Some(id) {
                            pending_requested = is_question;
                        } else if pending_call.is_none() {
                            // 合法请求但当前无待答调用：不影响已有状态。
                        }
                    }
                    Some(_) => {
                        loop_lines_ok = false; // ID 非字符串 → 未知
                        pending_requested = false;
                    }
                }
            }
        }
        // interaction.resolved 关闭挂起证据（无论是否带 id）。
        if (outer == "interaction.resolved" || kind == "interaction.resolved")
            && v.get("toolCallId")
                .and_then(|x| x.as_str())
                .is_none_or(|id| Some(id) == pending_call.as_deref())
        {
            pending_requested = false;
        }
    }
    if !loop_lines_ok {
        return None; // 存在结构不完整的 loop 包装 → 无法重建生命周期
    }
    match (pending_call, pending_requested) {
        (Some(id), true) => Some(format!("kimi:tool_call:{id}")),
        _ => None,
    }
}

/// OpenCode 原始行 → 当前待答 part 原生 id（规范：`opencode:part:<id>`）。
///
/// round 8 Critical：
/// - **顺序 = 事件正序**（调用方必须按真实事件序传入，2.x 需 `seq ASC`）；
/// - 只认**当前回合**内的正向 pending part：遇到 `idle`/`system`/新 `user` 回合
///   或非问答终态，旧候选立即失效；
/// - 行读取/JSON 解析失败、未知消息类型 → None（只读）。
///
/// 输入形态同时覆盖：
/// - 2.x `session_message` 的 `(type, data)` 行（type ∈ user/assistant/idle/…）；
/// - 1.x `part` 表的单 part JSON（type = "part"）。
pub fn opencode_native_pending_from_rows(rows: &[(String, String)]) -> Option<String> {
    let mut pending: Option<String> = None;
    for (mtype, data) in rows {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else {
            return None;
        };
        match mtype.as_str() {
            // 用户新回合：上一条待答不再属于当前回合。
            "user" => pending = None,
            // 回合空闲 / 系统 / 合成：没有当前待答。
            "idle" | "system" | "synthetic" => pending = None,
            "assistant" => {
                // round 9 Critical：2.x 回合终态 = 消息级 `finish == "stop"` 或
                // `outcome == "completed"`。含文本尾巴的旧 pending 必须失效。
                let finished = opencode_message_finished(&v);
                let content = v.get("content").and_then(|c| c.as_array());
                if content.is_none() {
                    if finished {
                        pending = None;
                    }
                    continue;
                }
                for part in content.unwrap_or(&Vec::new()) {
                    let ptype = part.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    if ptype == "text" || ptype == "reasoning" {
                        continue; // 正文/推理本身不改变工具生命周期
                    }
                    if crate::monitor::opencode_parser::pending_question_part_pub(part) {
                        // 较新的待答若没有身份，不得继续签发上一条的锚点。
                        pending = opencode_part_pending_id(part);
                    } else if opencode_part_is_terminal_question(part) {
                        pending = None;
                    }
                }
                if finished {
                    // 回合结束：无论尾巴是什么，旧待答都不再属于当前回合。
                    pending = None;
                }
            }
            // 1.x part 行：data 即 part 对象；`step-finish(reason=stop)` = 回合终态
            "part" | "tool" => {
                if opencode_step_finish_stopped(&v) {
                    pending = None;
                } else if let Some(id) = opencode_part_pending_id(&v) {
                    pending = Some(id);
                } else if opencode_part_is_terminal_question(&v) {
                    pending = None;
                }
            }
            _ => {}
        }
    }
    pending
}

fn opencode_part_pending_id(part: &serde_json::Value) -> Option<String> {
    if !crate::monitor::opencode_parser::pending_question_part_pub(part) {
        return None;
    }
    part.get("id")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            part.get("callID")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
        })
        .map(|id| format!("opencode:part:{id}"))
}

fn opencode_part_is_terminal_question(part: &serde_json::Value) -> bool {
    is_answered_question_part(part)
}

/// 2.x 消息级回合终态：`finish == "stop"` 或 `outcome == "completed"`。
fn opencode_message_finished(msg: &serde_json::Value) -> bool {
    matches!(msg.get("finish").and_then(|f| f.as_str()), Some("stop"))
        || matches!(
            msg.get("outcome").and_then(|o| o.as_str()),
            Some("completed")
        )
}

/// 1.x `step-finish` 部件且 `reason == "stop"` = 回合结束。
fn opencode_step_finish_stopped(part: &serde_json::Value) -> bool {
    part.get("type").and_then(|t| t.as_str()) == Some("step-finish")
        && part.get("reason").and_then(|r| r.as_str()) == Some("stop")
}

/// 测试专用 home 覆写（零真实数据目录接触）：原生读取器用它替代 `dirs::home_dir()`。
#[cfg(test)]
static NATIVE_HOME_OVERRIDE: std::sync::Mutex<Option<std::path::PathBuf>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_native_home_for_test(home: Option<std::path::PathBuf>) {
    *NATIVE_HOME_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = home;
}

#[cfg(test)]
fn native_home() -> Option<std::path::PathBuf> {
    NATIVE_HOME_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .or_else(dirs::home_dir)
}

#[cfg(not(test))]
fn native_home() -> Option<std::path::PathBuf> {
    dirs::home_dir()
}

#[cfg(test)]
type NativeEvidenceFn = dyn Fn(&str, &str, usize) -> Option<String> + Send + Sync;

// 测试执行器会跨线程读取证据，按独占的会话 ID 隔离，避免覆盖其他用例。
#[cfg(test)]
static NATIVE_EVIDENCE_OVERRIDE: std::sync::Mutex<
    std::collections::BTreeMap<String, std::sync::Arc<NativeEvidenceFn>>,
> = std::sync::Mutex::new(std::collections::BTreeMap::new());

#[cfg(test)]
pub(crate) struct NativeEvidenceGuard(String);

#[cfg(test)]
impl Drop for NativeEvidenceGuard {
    fn drop(&mut self) {
        NATIVE_EVIDENCE_OVERRIDE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

#[cfg(test)]
pub(crate) fn with_native_evidence_override(
    sid: &str,
    f: Box<NativeEvidenceFn>,
) -> NativeEvidenceGuard {
    let mut overrides = NATIVE_EVIDENCE_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    assert!(
        !overrides.contains_key(sid),
        "原生证据夹具必须独占会话 {sid}"
    );
    overrides.insert(sid.to_owned(), f.into());
    NativeEvidenceGuard(sid.to_owned())
}

/// 测试作用域守卫：设置原生 home 并在 Drop 时恢复。
///
/// **串行纪律**（P1）：原生 home 是进程级静态覆盖，两个并行用例同时设置会
/// 互相串扰（A 读到 B 的数据根）。该守卫**独占**一把进程级串行锁，直到 Drop
/// 才释放——同一时刻只允许一个用例使用覆盖。
#[cfg(test)]
pub(crate) struct NativeHomeGuard {
    _serial: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
static NATIVE_HOME_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
impl Drop for NativeHomeGuard {
    fn drop(&mut self) {
        set_native_home_for_test(None);
    }
}

#[cfg(test)]
pub(crate) fn with_native_home(home: std::path::PathBuf) -> NativeHomeGuard {
    let serial = NATIVE_HOME_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    set_native_home_for_test(Some(home));
    NativeHomeGuard { _serial: serial }
}

/// 生产严格读：读取原生原始记录并交给上面的纯函数核验；任何读失败 → None。
pub fn native_pending_question_evidence(tool: &str, sid: &str, limit: usize) -> Option<String> {
    #[cfg(test)]
    {
        let evidence = NATIVE_EVIDENCE_OVERRIDE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(sid)
            .cloned();
        if let Some(override_fn) = evidence {
            return override_fn(tool, sid, limit);
        }
    }
    match tool {
        "kimi" => {
            let home = native_home()?;
            let (_, kimi_env) = read_env_homes();
            let root = crate::monitor::kimi_parser::resolve_data_root(kimi_env.as_deref(), &home)?;
            let entry = crate::monitor::kimi_parser::parse_session_index(&root)
                .into_iter()
                .find(|e| e.session_id == sid)?;
            let dir = crate::monitor::kimi_parser::resolve_session_dir(&root, &entry.session_dir);
            let wire = dir.join("agents").join("main").join("wire.jsonl");
            // **无跟链 + 会话身份核对**（P1）：A 的 wire.jsonl 若是指向 B 日志的
            // symlink，跟随读取会把 B 的待答事件当成 A 的证据（并据此为 A 签令牌/
            // 发键）。读取走逐级 O_NOFOLLOW 句柄（不只 pre-stat，避免 TOCTOU），
            // 事件流内原生 session id 与目标不符即拒绝。
            let (lines, truncated) = read_kimi_wire_nofollow(&root.sessions, &wire, limit).ok()?;
            if truncated {
                return None; // 截断可能漏掉终止/新回合 → 不能重建生命周期
            }
            if kimi_lines_session_id_mismatch(&lines, sid) {
                return None;
            }
            kimi_native_pending_from_lines(&lines)
        }
        "opencode" => native_opencode_pending_evidence(sid, limit),
        _ => None,
    }
}

/// OpenCode 原生待答证据（严格）：schema 分派与展示读一致；任何 SQL/JSON 行错误、
/// 截断（可能漏掉终态）或空集 → None（只读）。**不得** filter_map 跳过错误行。
fn native_opencode_pending_evidence(sid: &str, limit: usize) -> Option<String> {
    let home = native_home()?;
    let db = home
        .join(".local")
        .join("share")
        .join("opencode")
        .join("opencode.db");
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(&db)?;
    let mut rows: Vec<(String, String)> = Vec::new();
    if crate::monitor::opencode_parser::schema_is_v2(&conn) {
        // 只在已证实无分表、无消息 id 的早期 v2 上读取纯内联内容。
        // 元数据查询失败不能当成旧库，分表存在则必须能按真实消息 id 关联。
        let (has_session_part, has_id): (bool, bool) = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='session_part' COLLATE NOCASE),
                        EXISTS(SELECT 1 FROM pragma_table_info('session_message') WHERE name='id' COLLATE NOCASE)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok()?;
        let inline_only = !has_session_part && !has_id;
        let id_column = if inline_only { "NULL" } else { "id" };
        // round 8 Critical：**事件正序**（seq ASC）——DESC 会让较新的待答被较早的
        // 已答 part 覆盖，也会漏掉较新 idle 终止。
        let sql = format!(
            "SELECT {id_column}, type, data, seq FROM session_message WHERE session_id = ?1 \
             ORDER BY seq ASC LIMIT {limit}"
        );
        let mut stmt = conn.prepare(&sql).ok()?;
        let mapped = stmt
            .query_map([sid], |r| {
                Ok((
                    sqlite_opt_text(r, 0)?,
                    sqlite_text(r, 1)?,
                    sqlite_text(r, 2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .ok()?;
        let mut count = 0usize;
        let mut last_seq = None;
        for row in mapped {
            let (mid, mtype, mut data, seq) = row.ok()?;
            if last_seq == Some(seq)
                || (!inline_only && mid.as_deref().is_none_or(|id| id.trim().is_empty()))
            {
                return None;
            }
            last_seq = Some(seq);
            count += 1;
            // 只有已知事件才足以判断回合边界。畸形 assistant 不得留下旧待答。
            if !matches!(
                mtype.as_str(),
                "assistant" | "user" | "idle" | "system" | "synthetic"
            ) {
                return None;
            }
            if mtype == "assistant" {
                let mut mv: serde_json::Value = serde_json::from_str(&data).ok()?;
                let obj = mv.as_object()?;
                let content_empty = match obj.get("content") {
                    Some(serde_json::Value::Array(parts)) => parts.is_empty(),
                    Some(_) => return None,
                    None => true,
                };
                if content_empty && !opencode_message_finished(&mv) {
                    if !has_session_part {
                        return None;
                    }
                    let parts = load_v2_session_parts(&conn, sid, mid.as_deref()?, true).ok()?;
                    if parts.is_empty() {
                        return None;
                    }
                    mv.as_object_mut()?
                        .insert("content".to_string(), serde_json::Value::Array(parts));
                    data = serde_json::to_string(&mv).ok()?;
                }
                // 分表回填后再按 v2 AssistantContent 契约校验。任一部件不可判别，
                // 都不能让生命周期归并器跳过它并沿用较早的待答身份。
                if let Some(parts) = mv.get("content").and_then(serde_json::Value::as_array) {
                    for part in parts {
                        if !matches!(part.get("type")?.as_str()?, "text" | "reasoning" | "tool") {
                            return None;
                        }
                    }
                }
            }
            rows.push((mtype, data));
        }
        if count == 0 || count >= limit {
            return None; // 空集或截断都可能隐藏终态 → 只读
        }
    } else {
        // 1.x：message 表按事件正序定位消息，再按 message_id 查 part 表；同时把
        // user 消息作为回合边界传入，避免上一回合的旧 pending 被当成当前待答。
        let sql = format!(
            "SELECT id FROM message WHERE session_id = ?1 ORDER BY time_created ASC LIMIT {limit}"
        );
        let mut stmt = conn.prepare(&sql).ok()?;
        let ids = stmt.query_map([sid], |r| sqlite_text(r, 0)).ok()?;
        let mut message_ids: Vec<String> = Vec::new();
        for row in ids {
            message_ids.push(row.ok()?);
        }
        if message_ids.is_empty() || message_ids.len() >= limit {
            return None;
        }
        for mid in message_ids {
            // round 9 Critical：1.x 消息读取 / role 解码**失败即未知**，不得 .ok() 吞掉
            // （否则无法识别的较新用户回合会从证据里消失，旧 pending 被误判当前）。
            let data: String = conn
                .query_row(
                    "SELECT data FROM message WHERE id = ?1",
                    [mid.as_str()],
                    |r| sqlite_text(r, 0),
                )
                .map_err(|_| ())
                .ok()?;
            let Ok(mv) = serde_json::from_str::<serde_json::Value>(&data) else {
                return None;
            };
            let Some(role) = mv.get("role").and_then(|r| r.as_str()) else {
                return None; // role 缺失/非字符串 → 无法确定回合边界
            };
            // round 10 Important：未知 role = 无法确定回合边界 → 未知。
            if role != "user" && role != "assistant" {
                return None;
            }
            // 先推进本消息的回合边界：user → 清空旧候选。
            if role == "user" {
                rows.push(("user".to_string(), "{}".to_string()));
            }
            // **先消费本消息的全部 parts**，再应用消息级终态——否则同一已终止
            // 消息里的旧 pending part 会在终态之后把候选重新立起来（1.x 顺序反例）。
            let mut pstmt = conn
                .prepare("SELECT data FROM part WHERE message_id = ?1 ORDER BY time_created ASC")
                .ok()?;
            let prows = pstmt.query_map([mid], |r| sqlite_text(r, 0)).ok()?;
            for prow in prows {
                rows.push(("part".to_string(), prow.ok()?));
            }
            if role == "assistant" && opencode_message_finished(&mv) {
                // parts 之后再落消息终态（finish/outcome）。
                rows.push((
                    "assistant".to_string(),
                    serde_json::json!({"finish": "stop"}).to_string(),
                ));
            }
        }
    }
    opencode_native_pending_from_rows(&rows)
}

use crate::services::dsh_control::question_events::SandboxPermission;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMessage {
    pub seq: i64,
    /// user / assistant（thinking、tool-call、tool-result、plan 属 agent 侧工作产物，
    /// 归 assistant）
    pub role: String,
    /// user / assistant / thinking / tool-call / tool-result / plan / system-note
    pub kind: String,
    /// 文本内容或工具摘要（kind = plan 时为计划 markdown 原文）
    pub content: String,
    /// epoch 毫秒（原生存储无时间戳的条目为 None）
    pub ts: Option<i64>,
    /// kind = tool-call / plan 时的工具名（plan 保留原名供前端辨识，不参与折叠标签）
    pub tool_name: Option<String>,
    /// kind = tool-call 时的参数 JSON 字符串（原生存储无参数则 None；plan 恒 None——
    /// 计划正文已升格进 content，参数串不再透传）
    pub tool_args: Option<String>,
    pub collapsed: bool,
    /// 原生事件身份（仅后端内部使用，不序列化）：工具调用/计划事件在各自原生存储
    /// 里的稳定 id（Claude tool_use.id、OpenCode part.id/callID、Kimi toolCallId、
    /// Codex call_id）。问答锚点与计划审批令牌用它区分「同文不同事件」；丢失时
    /// 调用方必须保守降级，不得用行号/序号冒充。
    #[serde(skip)]
    pub event_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<SessionMedia>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<SessionMessageBlock>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMedia {
    pub ref_id: String,
    pub kind: MediaKind,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<bool>,
    #[serde(skip)]
    pub(super) present_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MediaKind {
    Image,
    File,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SessionMessageBlock {
    Text {
        text: String,
    },
    Media {
        ref_id: String,
    },
    /// **正式历史回合证据块**（仅 codex 正式消息投影携带）：取自同一 rollout /
    /// thread_items 记录的 `turn_id`，供移动端把正式消息与 IPC 投影对位到同一回合。
    /// 不属于正文内容，移动端不渲染；旧客户端会忽略未知 kind。
    Turn {
        turn_id: String,
    },
    /// 只读提示。只传已识别的权限范围，不透传原始审批理由或审批标识。
    DshApproval {
        call_id: String,
        sandbox_permission: Option<SandboxPermission>,
        full_access: bool,
    },
}

/// 计划标签（批次丙 T4）：codex 的「计划」是**含 `<proposed_plan>…</proposed_plan>`
/// 标签的 assistant 消息**（非工具调用——这是 T1 工具参数升格接不住的那一类）。
/// 实机形态（本机 rollout 实录 `~/.codex/sessions/2026/08/03/rollout-*.jsonl`）：
/// 标签前可能还有一段自由文本（"未收到选择，按推荐默认：…以下是修复计划。"），
/// 标签内是完整 markdown 计划，标签后无后缀。
/// 升格口径：整段消息剥出标签内容 → `kind="plan"`（一等计划卡，默认展开）；标签**外**
/// 的前导文本若非空，作为普通 assistant 消息保留在计划卡之前（不丢用户可见内容）。
const PROPOSED_PLAN_OPEN: &str = "<proposed_plan>";
const PROPOSED_PLAN_CLOSE: &str = "</proposed_plan>";

/// 从 assistant 文本中剥出 `<proposed_plan>` 段（批次丙 T4 纯函数）。
/// 返回 `(标签前的文本, 标签内计划正文)`：
/// - 无开标签 / 无闭标签 / 标签内为空（trim）→ `None`（不升格，调用方原样出文本）；
/// - 开闭标签顺序颠倒 → `None`（防御：不猜）；
/// - 多个标签段 → 取**第一段**（实机只见一段；多段时第一段即主计划）。
///
/// 标签本身不进入 content（T4 的验收之一：无标签残留）。
pub(crate) fn split_proposed_plan(text: &str) -> Option<(String, String)> {
    let start = text.find(PROPOSED_PLAN_OPEN)?;
    let after_open = start + PROPOSED_PLAN_OPEN.len();
    let rest = &text[after_open..];
    let close_rel = rest.find(PROPOSED_PLAN_CLOSE)?;
    let plan = rest[..close_rel].trim();
    if plan.is_empty() {
        return None;
    }
    let preamble = text[..start].trim();
    Some((preamble.to_string(), plan.to_string()))
}

/// 计划文件引用识别（批次丙 T7）：工具结果/消息正文里出现的**计划文件路径** →
/// 消息流补一张「计划文件卡」（kind="plan-file"，前端渲染文件名 + 可点预览）。
///
/// **为何需要**：kimi 的计划是一等文件（`~/.kimi-code/sessions/…/agents/main/plans/
/// x.md`），写入动作在消息流里只留一行工具结果（"Wrote 4263 bytes to …"）——手机端
/// 因此只见一行而读不到计划全文（图1 诉求）。识别该引用后出卡，卡片经既有文件预览
/// 端点打开，文件读取遵循 D22。
///
/// **识别判据（实测形态，勿凭想象扩面）**：本机 kimi wire 实录的三种引用都含
/// `plans/<name>.md` 路径片段——
///
/// - `Wrote <N> bytes to <path>/plans/x.md`（Write 工具结果，实测原文）
/// - `Plan file: <path>` / `Planning: <path>`（前缀变体，防御性覆盖）
///
/// 判据 = 文本含 `plans` 目录段（`/` 或 `\` 分隔皆可——Windows 反斜杠形态实测存在）
/// 且其后紧跟 `<文件名>.md`，且文件名不含空白/引号（防把整句吞进路径）。命中即
/// 产出——**按形态不按工具名**（claude/codex 的同类引用一并接住）。
///
/// 只取**第一个**命中（一次工具结果通常只写一个计划文件；多个时按出现序取首个，
/// 与「计划」语义一致）。
fn extract_plan_file_ref(text: &str) -> Option<String> {
    // 逐候选扫描 `plans` 目录段（双分隔符）：其后须紧跟 `<文件名>.md`
    let mut search_from = 0usize;
    while search_from < text.len() {
        let fwd = text[search_from..].find("plans/").map(|i| search_from + i);
        let bwd = text[search_from..].find("plans\\").map(|i| search_from + i);
        let plans_at = match (fwd, bwd) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return None,
        };
        let start = plans_at + "plans/".len();
        let rest = &text[start..];
        // 文件名：到 `.md` 为止，字符集排除空白与路径/引号分隔符
        if let Some(name_end) = rest.find(".md") {
            let name = &rest[..name_end];
            let ok = !name.is_empty()
                && !name.contains([' ', '\t', '\n', '\r', '"', '\'', '<', '>', '|'])
                && !name.contains('/')
                && !name.contains('\\');
            if ok {
                // 回取 `plans` 之前的路径部分（到最近的空白/引号/行首为止）——
                // 拼出可直接交给文件预览端点的**完整路径**（端点按会话 cwd 或绝对
                // 路径解析）。注意 `before` 取到 `plans` 之前，`tail` 从 `plans`
                // 开始——两段拼起来才是完整路径（省掉 tail 就会丢 `plans/` 段）
                let before = &text[..plans_at];
                let path_start = before
                    .rfind([' ', '\t', '\n', '\r', '"', '\'', '<', '>'])
                    .map(|i| i + 1)
                    .unwrap_or(0);
                let full = format!(
                    "{}{}",
                    &before[path_start..],
                    &text[plans_at..start + name_end + 3]
                );
                if !full.trim().is_empty() {
                    return Some(full.trim().to_string());
                }
            }
        }
        search_from = start;
    }
    None
}

impl SessionMessage {
    /// 附上来自同一原生记录的**真实回合身份**（`turn_id`）。只接受非空值，缺失即
    /// 不附块——绝不猜测或从正文推导；移动端据此区分「旧同文回合」与本次正式增量。
    fn with_turn_id(mut self, turn_id: Option<&str>) -> Self {
        if let Some(turn_id) = turn_id.map(str::trim).filter(|id| !id.is_empty()) {
            self.blocks.push(SessionMessageBlock::Turn {
                turn_id: turn_id.to_string(),
            });
        }
        self
    }

    /// 文本类条目（user / assistant / thinking / tool-result）。
    /// collapsed 由 kind 推导：thinking 恒折叠
    fn text(kind: &str, content: impl Into<String>, ts: Option<i64>) -> Self {
        let kind = kind.to_string();
        let role = if kind == "user" { "user" } else { "assistant" };
        SessionMessage {
            seq: 0,
            role: role.to_string(),
            collapsed: kind == "thinking",
            media: Vec::new(),
            blocks: Vec::new(),
            kind,
            content: content.into(),
            ts,
            tool_name: None,
            tool_args: None,
            event_id: None,
        }
    }

    /// 一等计划卡构造（`plan` / `plan-file` 共用形态骨架，五处升格点的差异只在
    /// kind / content / tool_name）：role=assistant、collapsed=false（一等卡默认
    /// 展开）、tool_args=None——正文已升格进 content，参数串不再透传
    fn plan_card(kind: &str, content: String, ts: Option<i64>, tool_name: Option<String>) -> Self {
        SessionMessage {
            seq: 0,
            role: "assistant".to_string(),
            kind: kind.to_string(),
            content,
            ts,
            tool_name,
            tool_args: None,
            collapsed: false,
            event_id: None,
            media: Vec::new(),
            blocks: Vec::new(),
        }
    }

    /// assistant 文本条目（批次丙 T4）：含 `<proposed_plan>` 标签时**升格为一等计划卡**
    /// ——剥标签产 `kind="plan"`（与工具参数升格同构，见 [`Self::tool_call`]）。
    /// 返回 `Vec`（可能两条：前导文本 + 计划卡）；无标签 → 单条普通 assistant 消息。
    ///
    /// 收口在构造器侧（而非各工具的映射分支）：codex 走 `"message"` 分支产
    /// assistant 文本，其他工具也可能出现同形标签（形态判据天然通用）。
    fn assistant_text(content: impl Into<String>, ts: Option<i64>) -> Vec<Self> {
        let text: String = content.into();
        match split_proposed_plan(&text) {
            Some((preamble, plan)) => {
                let mut out = Vec::with_capacity(2);
                if !preamble.is_empty() {
                    out.push(Self::text("assistant", preamble, ts));
                }
                out.push(Self::plan_card("plan", plan, ts, None));
                out
            }
            None => vec![Self::text("assistant", text, ts)],
        }
    }

    /// 工具结果条目（批次丙 T7）：正文含**计划文件引用**时，除原 tool-result 外
    /// **追加一张计划文件卡**（kind="plan-file"，content=可预览路径，默认展开）。
    ///
    /// 卡片与 tool-result **并存**（不替换）：工具结果原文（"Wrote 4263 bytes to …"）
    /// 是操作事实，计划文件卡是「去读正文」的入口——两者对不同读者都有价值。
    fn tool_result_with_plan_ref(content: impl Into<String>, ts: Option<i64>) -> Vec<Self> {
        Self::tool_result_with_plan_ref_event(content, ts, None)
    }

    /// 同 [`Self::tool_result_with_plan_ref`]，并给产出的每条消息附着原生事件身份
    /// （Claude `tool_result.tool_use_id` / Kimi `toolCallId`）——计划文件卡与
    /// 工具结果同属一个事件，身份必须一致。
    fn tool_result_with_plan_ref_event(
        content: impl Into<String>,
        ts: Option<i64>,
        event_id: Option<String>,
    ) -> Vec<Self> {
        let text: String = content.into();
        let mut out =
            vec![Self::text("tool-result", text.clone(), ts).with_event_id(event_id.clone())];
        if let Some(path) = extract_plan_file_ref(&text) {
            out.push(Self::plan_card("plan-file", path, ts, None).with_event_id(event_id));
        }
        out
    }

    /// 工具调用条目（collapsed = true）。**计划形态升格收口（T1 一等卡片，按形态
    /// 不按工具名）**：args JSON 顶层 `plan` 字段存在且为非空字符串（trim 口径）→
    /// 改产出 kind="plan" 一等消息——content = 计划 markdown 原文、role=assistant、
    /// tool_name 保留、tool_args=None、collapsed=false（默认展开，正合一等卡片语义）。
    ///
    /// 收口在本构造器的理由：八工具 13 个 tool-call 构造点全部经过此处，args 一律是
    /// 序列化后的 JSON 字符串——codex function_call 的字符串形态 arguments 天然覆盖，
    /// 无需逐点改写。解析失败 / plan 缺失 / plan 非字符串 / plan 空白 → 维持
    /// tool-call 原状（不 panic、不丢条目）。本层是按需单会话读取路径（非 3s
    /// 轮询），逐条 args 解析的开销可接受。
    fn tool_call(
        content: impl Into<String>,
        ts: Option<i64>,
        name: Option<String>,
        args: Option<String>,
    ) -> Self {
        if let Some(args_str) = args.as_deref() {
            let plan = serde_json::from_str::<serde_json::Value>(args_str)
                .ok()
                .and_then(|v| v.get("plan").and_then(|p| p.as_str()).map(String::from));
            if let Some(plan) = plan {
                if !plan.trim().is_empty() {
                    return Self::plan_card("plan", plan, ts, name);
                }
            }
        }
        SessionMessage {
            seq: 0,
            role: "assistant".to_string(),
            kind: "tool-call".to_string(),
            content: content.into(),
            ts,
            tool_name: name,
            tool_args: args,
            collapsed: true,
            event_id: None,
            media: Vec::new(),
            blocks: Vec::new(),
        }
    }

    /// 附着原生事件身份（仅后端内部；不改 JSON 契约）。
    fn with_event_id(mut self, event_id: Option<String>) -> Self {
        self.event_id = event_id;
        self
    }
}

/// 会话内容读取结果：消息页 + 头部截断标记（Bug 1，M3 验收）。
/// truncated 表示存在更早但未在本页的内容，移动端据此显示「加载更早消息」。
/// DSH 整读代际后按可见消息数量计算；SQLite 系沿用各自的查询窗口语义。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagesPage {
    pub messages: Vec<SessionMessage>,
    pub truncated: bool,
    /// 会话工作目录（可选，2026-10-13 会话产物批）：codex rollout（首行
    /// session_meta.payload.cwd）已填；其余工具暂 None——文件面板「会话产物」
    /// 相对路径的存在性校验基准。skip 序列化：/session-messages 载荷零变化
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 受限续页游标（A06 2026-11-15 补强；fix round 审查 Important-2 重定锚；
    /// 2026-11-18 销项批接入子 Agent 详情面）：truncated=true 时 = 下一次请求
    /// 应携带的 `before` 值（语义：**本页最旧消息的起始索引，从最旧数起**；
    /// 0 = 尾窗首页。起始索引在同代际追加下稳定，续页不随尾部增长漂移）；
    /// None = 该读取面不支持续页或已到最旧。真实触发面：**普通 DSH 会话读取
    /// 面**（根会话映射消息最多 12877 条）与 **DSH 子 Agent 详情面**
    /// （/session-subagent-messages，同一 0958dc93 口径——不泄漏 null 键、
    /// 不随尾部漂移）；其余读取面键恒缺席。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_before: Option<i64>,
    /// N06：只读模型摘要（可选键；无证**省略**，不透传官方投影全文或凭据）。
    /// 当前来源未证时回退到**已核验的同会话历史**，且 `source` 明确标
    /// `last_used`——不把历史或目录默认冒充当前选择。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsh_model_summary: Option<DshModelSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_saved_source: Option<CodexSavedSource>,
    /// 任务 11-A：隔离读者从绑定的 rollout 尾部只读提取的待决卡片快照。
    /// 仅在非空时序列化；无写回/审批/提交接口。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_cards: Vec<PendingCardSnapshot>,
}

/// 任务 11-A：待决卡片类别（只读展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingCardKind {
    Question,
    Plan,
    ApprovalNotice,
}

/// 任务 11-A：待决卡片选项（只读展示）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingCardOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// 任务 11-A：隔离读者从 rollout 尾部只读提取的待决卡片快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingCardSnapshot {
    pub id: String,
    pub source: String,
    pub kind: PendingCardKind,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<PendingCardOption>,
    #[serde(default)]
    pub allows_free_input: bool,
}

/// 由实际产出 Codex 消息页的解析分支填写，不反映前端请求偏好。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexSavedSource {
    Rollout,
    ThreadHistory,
}

/// N06：控制台按钮旁展示的只读模型/思考强度摘要。
///
/// 数据来源限定为**该会话自己的转写**（`request/header.header.config`），
/// 按实例与会话归属核验后读取；不读全局模型目录、不读其它会话、不新增写入口。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DshModelSummary {
    /// provider/model 的展示名（如 `deepseek-v4.1-flash`）。
    pub model: String,
    /// 可选的更友好显示名（当前与 model 同源；保留给上游提供 displayName 时使用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// 思考强度档位；缺失就省略（不猜）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// `next` = 官方投影里已证实的下一步选择；`last_used` = 同会话历史最近一次
    /// 实际调用。当前实现只产出 `last_used`（当前值需实时投影，未证不冒报）。
    pub source: String,
}

/// 会话内容源函数形态（RemoteState 注入缝的类型别名，生产 = read_session_messages）
pub type MessageSourceFn = dyn Fn(&str, &str, usize) -> Result<MessagesPage, String> + Send + Sync;

/// env 双参读取（DSH_HOME / KIMI_CODE_HOME）——**生产薄壳专用单一归口**（终审
/// Important 1）：/session-messages 与 /session-files 两条生产薄壳都从这里取值，
/// 禁止在别处复制 std::env::var 逻辑。值一律以参数传入注入核（impl），测试路径
/// 零真实 env 接触（与并行 env 测试互斥锁无交集）
pub(crate) fn read_env_homes() -> (Option<String>, Option<String>) {
    (
        std::env::var("DSH_HOME").ok(),
        std::env::var("KIMI_CODE_HOME").ok(),
    )
}

/// 统一出口（生产薄壳）：真实 home + 环境重定向（DSH_HOME / KIMI_CODE_HOME，
/// 与各工具看板扫描同源——dsh 走 scan_sessions(&dsh_home()) 的 M0 F14 优先级，
/// kimi 走 resolve_data_root 的 env 优先级）→ 注入核。
/// agent_type 与 `AgentType::tool_id()` 的小写形态一致（zcode/dsh/claude/codex/kimi/
/// workbuddy/opencode/openclaw）。
pub fn read_session_messages(
    agent_type: &str,
    session_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    read_session_messages_prod(agent_type, session_id, limit, false)
}

/// 测试用生产读口：与  共用**同一 home 覆写**
/// （），确保展示投影与严格原生证据读同一份临时存储。
#[cfg(test)]
pub(crate) fn read_session_messages_for_native_test(
    tool: &str,
    sid: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    let home = native_home().ok_or_else(|| "no native home".to_string())?;
    let (dsh, kimi) = read_env_homes();
    read_session_messages_impl(
        &home,
        dsh.as_deref(),
        kimi.as_deref(),
        tool,
        sid,
        limit,
        0,
        false,
    )
}

/// **严格读入口**（B2.3 复审 Critical 1）：确认链专用——JSONL 读失败返回
/// `Err`（不得吞成空页）。展示层继续走 [`read_session_messages`] 的空页降级。
pub fn read_session_messages_strict(
    agent_type: &str,
    session_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    read_session_messages_prod(agent_type, session_id, limit, true)
}

fn read_session_messages_prod(
    agent_type: &str,
    session_id: &str,
    limit: usize,
    strict: bool,
) -> Result<MessagesPage, String> {
    let home = dirs::home_dir()
        .ok_or_else(|| "CONTENT_HOME_UNAVAILABLE: 无法确定用户主目录".to_string())?;
    // env 只在生产薄壳读取（fix round 1 Important 1；读取归口 read_env_homes，
    // 终审 Important 1 起 files.rs 生产薄壳同源复用）
    let (dsh_env, kimi_env) = read_env_homes();
    read_session_messages_impl(
        &home,
        dsh_env.as_deref(),
        kimi_env.as_deref(),
        agent_type,
        session_id,
        limit,
        0,
        strict,
    )
}

/// 注入核（测试直调 tempdir home，零真实数据目录接触；env 重定向恒 None）
pub fn read_session_messages_with(
    home: &Path,
    agent_type: &str,
    session_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    read_session_messages_impl(home, None, None, agent_type, session_id, limit, 0, false)
}

/// 派发核（env 双参注入，dsh/kimi 消费；kimi 的 resolve_data_root 双参模式同款）。
/// `pub(crate)`（终审 Important 1）：files.rs 的 env 注入核（extract_file_paths_with_env）
/// 同源复用——文件面板提取与 /session-messages 走同一派发路径。
///
/// `strict`（B2.3 复审）：JSONL 家经严格尾读（I/O 错误 → Err）；SQLite 家查询
/// 失败本就返回 Err，无动态空页降级。
#[allow(clippy::too_many_arguments)]
pub(crate) fn read_session_messages_impl(
    home: &Path,
    dsh_env_home: Option<&str>,
    kimi_env_home: Option<&str>,
    agent_type: &str,
    session_id: &str,
    limit: usize,
    skip: usize,
    strict: bool,
) -> Result<MessagesPage, String> {
    // 防御：空 session_id 直接拒绝（各工具文件名/SQL 均以 id 拼 key，空串会形成
    // ".jsonl" 这类危险形态）；路径分隔符与 ".." 拒绝——claude/workbuddy 的文件
    // 定位是 `目录.join(format!("{sid}.jsonl"))`，穿越字符会逃出项目根（端点在
    // 设备门禁之后，但内容层自身 fail-closed）；limit 夹取 [1, 1000]。
    // skip = 受限续页游标（已展示窗口最旧消息的起始索引，从最旧数起；0 =
    // 尾窗首页）；仅 DSH 整读面消费——其余读取面保持既有窗口语义（游标不
    // 透传，older_before 恒 None、响应键恒缺席）。
    if session_id.trim().is_empty() {
        return Err("CONTENT_SESSION_ID_EMPTY: session_id 为空".to_string());
    }
    if session_id.contains(['/', '\\', '\0']) || session_id.contains("..") {
        return Err(format!(
            "CONTENT_SESSION_ID_INVALID: session_id 含非法字符: {session_id}"
        ));
    }
    let limit = limit.clamp(1, 1000);
    let mut pg = match agent_type {
        "zcode" => read_zcode_messages_with(home, session_id, limit, strict),
        "dsh" => read_dsh_messages_with(home, dsh_env_home, session_id, limit, skip),
        "claude" => read_claude_messages_with(home, session_id, limit, strict),
        "codex" => read_codex_messages_with(home, session_id, limit, strict),
        "kimi" => read_kimi_messages_with(home, kimi_env_home, session_id, limit, strict),
        "workbuddy" => read_workbuddy_messages_with(home, session_id, limit, strict),
        "opencode" => read_opencode_messages_with(home, session_id, limit, strict),
        "openclaw" => read_openclaw_messages_with(home, session_id, limit, strict),
        _ => return Err(format!("CONTENT_UNKNOWN_TOOL: 未知工具: {agent_type}")),
    }?;
    // 修复轮 4：严格模式下「页满 = 可能仍有更早消息」——已分页裁剪，不能证明
    // 历史完整（SQLite 家没有字节窗标记），保守置 truncated（确认层据此 Unknown）。
    if strict && pg.messages.len() >= limit {
        pg.truncated = true;
    }
    Ok(pg)
}

/// 显式声明形态的读链（候选/App 分支用）：`app_form = true` 时对 Codex 使用
/// App 专用选择（元数据空壳回退、可对位投影替换）；`false` 与 [`read_session_messages_with`]
/// 逐字一致（CLI 基线）。其它工具忽略该标志。
pub(crate) fn read_session_messages_with_form(
    home: &Path,
    agent_type: &str,
    session_id: &str,
    limit: usize,
    app_form: bool,
) -> Result<MessagesPage, String> {
    if agent_type == "codex" && app_form {
        if session_id.trim().is_empty() {
            return Err("CONTENT_SESSION_ID_EMPTY: session_id 为空".to_string());
        }
        if session_id.contains(['/', '\\', '\0']) || session_id.contains("..") {
            return Err(format!(
                "CONTENT_SESSION_ID_INVALID: session_id 含非法字符: {session_id}"
            ));
        }
        return read_codex_app_messages_with(home, session_id, limit.clamp(1, 1000));
    }
    read_session_messages_with(home, agent_type, session_id, limit)
}

/// NQ App 正式正文读取的稳定错误类别（T1 第四轮复审 P1）。
///
/// 调用方只按类别映射 HTTP 状态码，日志只记录 [`Self::reason_code`] 固定
/// 类别码；**绝不**把 `session_id`、`threads.source` 或 rollout 内容写进错误
/// 文本/日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum CodexAppFormalReadError {
    /// `session_id` 为空或含非法字符（调用方 404，与既有行为一致）。
    SessionIdInvalid,
    /// 正式索引/正式记录缺失、不可读或损坏（调用方 404）。
    ThreadMissing,
    /// 来源无法正向证明：非 App 白名单、archived、rollout 交叉核验不符，
    /// 或 `payload.source`/`payload.originator` 存在但类型/值非法（调用方 403）。
    SourceUnproven,
}

impl CodexAppFormalReadError {
    /// 脱敏 reason code（只用于日志，不含任何线程/来源标识）。
    #[allow(dead_code)]
    pub(crate) fn reason_code(self) -> &'static str {
        match self {
            Self::SessionIdInvalid => "codex_app_session_id_invalid",
            Self::ThreadMissing => "codex_app_thread_missing",
            Self::SourceUnproven => "codex_app_source_unproven",
        }
    }
}

/// NQ 候选的 Codex App 正式正文读法（复审 P1-4 / R3-P1-1）。
///
/// 只读取已绑定线程的**正式索引**（`state_*.sqlite` 的 `threads` 行）与**正式
/// 记录**（`thread_history_*.sqlite` 的 `thread_items`）；**不进入** rollout
/// 选择器，因此同 ID CLI rollout 的正文永远不可能被返回。索引或记录任一
/// 缺失/不可读 → 错误（调用方 404），绝不猜邻近来源、绝不回落 CLI。
///
/// 正向来源证明（R3-P1-1）：
/// 1. `threads.archived == 0` 且 `threads.source` 通过
///    [`is_codex_app_thread_source`]（仅 `app`/`vscode`）；
/// 2. `rollout_path` 非空时交叉核验其首行 `session_meta`（有界 64 KiB）：
///    `payload.id == session_id`；`payload.source`/`payload.originator` **若存在**
///    必须为字符串并通过白名单（字段存在但类型/值非法一律来源未证，不得跳过）。
///
/// 失败按 [`CodexAppFormalReadError`] 类型化返回：`SourceUnproven` → 403；
/// `ThreadMissing` / `SessionIdInvalid` → 404。
#[allow(dead_code)]
pub(crate) fn read_codex_app_formal_messages_with(
    home: &Path,
    session_id: &str,
    limit: usize,
) -> Result<MessagesPage, CodexAppFormalReadError> {
    use crate::monitor::codex_thread_parser::CodexThreadRoots;
    if session_id.trim().is_empty() {
        return Err(CodexAppFormalReadError::SessionIdInvalid);
    }
    if session_id.contains(['/', '\\', '\0']) || session_id.contains("..") {
        return Err(CodexAppFormalReadError::SessionIdInvalid);
    }
    let roots = CodexThreadRoots::from_home(home);
    let state = crate::monitor::sqlite::open_readonly_with_timeout(&roots.state_db)
        .ok_or(CodexAppFormalReadError::ThreadMissing)?;
    let row = state.query_row(
        "SELECT source, archived, rollout_path FROM threads WHERE id = ?1",
        [session_id],
        |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        },
    );
    let (source, archived, rollout_path) = match row {
        Ok(values) => values,
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            return Err(CodexAppFormalReadError::ThreadMissing)
        }
        // 缺列/损坏/查询错误：按缺失处理（调用方 404）。
        Err(_) => return Err(CodexAppFormalReadError::ThreadMissing),
    };
    let source = source.unwrap_or_default();
    if archived != Some(0)
        || !crate::monitor::codex_thread_parser::is_codex_app_thread_source(&source)
    {
        return Err(CodexAppFormalReadError::SourceUnproven);
    }
    verify_codex_app_rollout_identity(rollout_path.as_deref(), session_id)?;
    read_codex_thread_with(home, session_id, limit.clamp(1, 1000))
        .map_err(|_| CodexAppFormalReadError::ThreadMissing)
}

/// 首行 `session_meta` 的可绑定身份（定位器复核时逐字段对位）。
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct CodexAppRolloutIdentity {
    pub session_meta_id: String,
    pub source: Option<String>,
    pub originator: String,
}

/// 读取并正向核验 rollout 首行的完整身份。
///
/// 与 [`verify_codex_app_rollout_source`] 同一判据，但把 `session_meta.id`、
/// `payload.source`、`payload.originator` 一并返回，供定位器在打开正文前
/// 逐字段绑定；任何字段缺失/类型非法/值不在白名单 → `SourceUnproven`。
#[allow(dead_code)]
pub(crate) fn verify_codex_app_rollout_identity(
    rollout_path: Option<&str>,
    session_id: &str,
) -> Result<CodexAppRolloutIdentity, CodexAppFormalReadError> {
    let Some(path) = rollout_path
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        // 纯 SQLite App 夹具：索引白名单已足够，无首行可绑定。
        return Ok(CodexAppRolloutIdentity {
            session_meta_id: session_id.to_string(),
            source: None,
            originator: String::new(),
        });
    };
    verify_codex_app_rollout_identity_at(Path::new(path), session_id)
}

/// 按**已绑定路径**读取并核验 rollout 首行身份（兼容旧调用）。
///
/// 打开后立即委托 [`verify_codex_app_rollout_identity_from_file`]，与 NQ 绑定
/// 读链共享同一判据。
#[allow(dead_code)]
pub(crate) fn verify_codex_app_rollout_identity_at(
    path: &Path,
    session_id: &str,
) -> Result<CodexAppRolloutIdentity, CodexAppFormalReadError> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Err(CodexAppFormalReadError::SourceUnproven);
    };
    verify_codex_app_rollout_identity_from_file(&mut file, session_id)
}

/// 从**已开句柄**读取并核验 rollout 首行身份（NQ 绑定读取专用）。
///
/// 先 `seek(0)`，从该句柄最多读 64 KiB 首行；解析/校验后（含失败路径）复位
/// `seek(0)`。**绝不再按路径 `File::open`**：同一句柄即同一已绑定对象。
#[allow(dead_code)]
pub(crate) fn verify_codex_app_rollout_identity_from_file(
    file: &mut std::fs::File,
    session_id: &str,
) -> Result<CodexAppRolloutIdentity, CodexAppFormalReadError> {
    use crate::monitor::codex_thread_parser::is_codex_app_thread_source;

    let unproven = || Err(CodexAppFormalReadError::SourceUnproven);
    let Some(first_line) = read_bounded_first_line_from_file(file, 64 * 1024) else {
        return unproven();
    };
    let Ok(meta) = serde_json::from_str::<serde_json::Value>(&first_line) else {
        return unproven();
    };
    if meta.get("type").and_then(|value| value.as_str()) != Some("session_meta") {
        return unproven();
    }
    let Some(payload) = meta.get("payload") else {
        return unproven();
    };
    let Some(id) = payload.get("id").and_then(|value| value.as_str()) else {
        return unproven();
    };
    if id != session_id {
        return unproven();
    }
    let source = match payload.get("source") {
        None => None,
        Some(value) => {
            let Some(source) = value.as_str() else {
                return unproven();
            };
            if !is_codex_app_thread_source(source) {
                return unproven();
            }
            Some(source.to_string())
        }
    };
    // `originator` 必须存在且逐字命中白名单：缺失也是来源未证（不跳过）。
    // `codex_work_desktop` 是 T4-3 真机实测的另一桌面 App originator。
    let Some(originator) = payload
        .get("originator")
        .and_then(|value| value.as_str())
        .filter(|value| *value == "Codex Desktop" || *value == "codex_work_desktop")
    else {
        return unproven();
    };
    Ok(CodexAppRolloutIdentity {
        session_meta_id: id.to_string(),
        source,
        originator: originator.to_string(),
    })
}

/// NQ App 来源的 rollout 交叉核验（只读首行 `session_meta`，有界 64 KiB）。
///
/// `rollout_path` 缺失/空白 = 纯 SQLite App 夹具：索引白名单已足够，直接放行。
/// 非空但首行不可读（文件缺失/损坏/首行非 `session_meta`）视为来源无法证明
/// （fail-closed）——绝不放宽为「跳过核验」。
///
/// `payload.source` 缺失 → 跳过；存在 → 必须是字符串并通过白名单。
/// `payload.originator` **必须存在**且逐字命中白名单（缺失也不可跳过）；
/// 对象、数组、null、数字等非字符串形态一律 `SourceUnproven`。
/// `originator` 采用正向白名单：
/// 只接受逐字的 `Codex Desktop` 与 `codex_work_desktop`（T4-3 真机只读发现：
/// 53 条 `threads.source='vscode'` 的 rollout 中两者各占 5 条，前者是桌面 App
/// 真实 originator 之一，误拒会挡掉真实 A）；`codex_cli_rs` / `codex_vscode` 与
/// 任何未知字符串（含 `source == "app"` 场景）一律来源未证。
#[allow(dead_code)]
pub(crate) fn verify_codex_app_rollout_source(
    rollout_path: Option<&str>,
    session_id: &str,
) -> Result<Option<String>, CodexAppFormalReadError> {
    let identity = verify_codex_app_rollout_identity(rollout_path, session_id)?;
    Ok((!identity.originator.is_empty()).then_some(identity.originator))
}

/// 从**已开句柄**有界读取首行（最多 `cap` 字节）；空文件/读取失败 → `None`。
///
/// 读前 `seek(0)`，读后（成功或失败）复位 `seek(0)`；句柄始终由调用方持有，
/// 绝不按路径重开。单行超过上限时只读到上限前缀，JSON 解析必然失败——调用方
/// 按来源未证拒绝。
#[allow(dead_code)]
fn read_bounded_first_line_from_file(file: &mut std::fs::File, cap: u64) -> Option<String> {
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

    if file.seek(SeekFrom::Start(0)).is_err() {
        return None;
    }
    let line = {
        let mut reader = BufReader::new((&mut *file).take(cap));
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(read) if read > 0 => Some(line),
            _ => None,
        }
    };
    let _ = file.seek(SeekFrom::Start(0));
    line
}

// ============================================================
// 公共小件
// ============================================================

/// 尾部截取 + seq 重排：取**文件序尾部**至多 limit 条（更早的内容由前端以更大
/// limit 重拉——Task 7 裁决：M3 不做 before 游标），seq 用返回数组内全局递增号
fn finalize(mut msgs: Vec<SessionMessage>, limit: usize) -> Vec<SessionMessage> {
    if msgs.len() > limit {
        msgs = msgs.split_off(msgs.len() - limit);
    }
    for (i, m) in msgs.iter_mut().enumerate() {
        m.seq = i as i64;
    }
    msgs
}

/// 组页小件：finalize + 截断标记打包（各工具读取器统一出口）。
/// 修复轮 4：**最终 limit 裁剪也置 truncated**（丢头 = 页面不完整）。
fn page(msgs: Vec<SessionMessage>, limit: usize, truncated: bool) -> MessagesPage {
    let dropped_by_limit = msgs.len() > limit;
    MessagesPage {
        messages: finalize(msgs, limit),
        truncated: truncated || dropped_by_limit,
        cwd: None,
        older_before: None,
        codex_saved_source: None,
        pending_cards: Vec::new(),
        dsh_model_summary: None,
    }
}

/// JSONL 尾读单点（B2.3 复审 Critical 1）：展示模式保持「读失败 = 空页」降级；
/// 严格模式（确认链）把 I/O 错误上抛为 Err——绝不把读失败伪装成「没有新消息」。
fn read_jsonl_lines(
    path: &Path,
    max_lines: usize,
    max_bytes: u64,
    strict: bool,
) -> Result<(Vec<String>, bool), String> {
    if strict {
        crate::monitor::jsonl::read_recent_lines_with_budget_strict(path, max_lines, max_bytes)
            .map_err(|e| format!("CONTENT_READ_FAILED: 读取内容失败: {e}"))
    } else {
        Ok(crate::monitor::jsonl::read_recent_lines_with_budget(
            path, max_lines, max_bytes,
        ))
    }
}

fn collect_sql_rows<T>(
    rows: impl Iterator<Item = rusqlite::Result<T>>,
    strict: bool,
) -> Result<Vec<T>, String> {
    if strict {
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| format!("CONTENT_READ_FAILED: SQL 行解码失败: {e}"))
    } else {
        Ok(rows.filter_map(Result::ok).collect())
    }
}

/// 原始 SQL 行数必须在丢弃无法解码的行或映射前记录。
fn collect_sql_page<T>(
    rows: impl Iterator<Item = rusqlite::Result<T>>,
    strict: bool,
    limit: usize,
) -> Result<(Vec<T>, bool), String> {
    let mut raw_count = 0usize;
    let values = collect_sql_rows(rows.inspect(|_| raw_count += 1), strict)?;
    Ok((values, raw_count >= limit))
}

fn parse_sql_json(data: &str, strict: bool) -> Result<Option<serde_json::Value>, String> {
    match serde_json::from_str(data) {
        Ok(value) => Ok(Some(value)),
        Err(error) if strict => Err(format!("CONTENT_READ_FAILED: SQL JSON 解码失败: {error}")),
        Err(_) => Ok(None),
    }
}

/// JSONL 行读取预算：映射后条数上限 limit 对应的行窗口（assistant 消息会展开为
/// 多条目，按 4 倍预留；下限 500 对齐各 parser 的 RECENT_LINES 口径）
fn line_budget(limit: usize) -> usize {
    (limit.saturating_mul(4)).clamp(500, 4096)
}

/// JSONL 字节窗预算（Bug 1，M3 验收）：512KB 基准按 limit 放大（每 200 条一档），
/// 封顶 4MB——「加载更早消息」以更大 limit 重拉时字节窗必须同放大，否则按钮
/// 拉不到更早内容（死功能根因之一）。limit 在派发核入口已夹 [1,1000]，此处
/// saturating 防御即可；封顶属纵深防御（limit=1000 时 2.5MB 未触顶）
fn byte_budget(limit: usize) -> u64 {
    const BASE: u64 = 512 * 1024;
    const CAP: u64 = 4 * 1024 * 1024;
    BASE.saturating_mul(limit.div_ceil(200) as u64).min(CAP)
}

/// ISO 8601 时间戳 → epoch 毫秒（claude/codex 行内 timestamp 形态）；解析失败 None
fn iso_to_ms(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// 数组内 text 块拼接（content[]: [{type:"text",text:...}, ...] → 单串，空格连接）。
/// 元素不是对象或无 text 字段时跳过该元素
fn join_text_parts(v: &serde_json::Value) -> String {
    v.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|c| c.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

/// `content` 字段的取值归一（三种真实形态）：
///
/// 1. **字符串**（Claude `tool_result.content` 的简写形态）→ 直取；
/// 2. **块数组** → 拼接各块的 `text`（既有形态）；
/// 3. **单个块对象** `{type:"text", text:...}` → 取该块正文。
///
/// 第 3 种是复审抓到的漏读：DSH 的 `tool-result.content` 在部分工具下是一个
/// **裸文本块**而非数组，旧的 `Array` 分支不匹配、`String` 分支也不匹配，于是
/// 整段工具输出被静默丢掉（详情里只剩一个「工具结果」占位）。
fn content_block_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(_) => {
            let t = join_text_parts(v);
            (!t.is_empty()).then_some(t)
        }
        serde_json::Value::Object(_) => v
            .get("text")
            .and_then(|t| t.as_str())
            .filter(|t| !t.is_empty())
            .map(str::to_owned),
        _ => None,
    }
}

/// TEXT/BLOB 双形态防御读取（ZCode/OpenCode 私有库类型不保证；zcode_parser 同款）
fn sqlite_text(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<String> {
    use rusqlite::types::ValueRef;
    match row.get_ref(idx)? {
        ValueRef::Text(t) => Ok(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Ok(String::from_utf8_lossy(b).into_owned()),
        other => Err(rusqlite::Error::FromSqlConversionFailure(
            idx,
            rusqlite::types::Type::Text,
            Box::new(rusqlite::Error::InvalidColumnType(
                idx,
                "text/blob".to_string(),
                other.data_type(),
            )),
        )),
    }
}

/// 可空 TEXT/BLOB 读取（`session_part.call_id` 等在非 tool 行可为 NULL）
fn sqlite_opt_text(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<String>> {
    if matches!(row.get_ref(idx)?, rusqlite::types::ValueRef::Null) {
        Ok(None)
    } else {
        sqlite_text(row, idx).map(Some)
    }
}

/// 工具摘要文案：有名给「调用 <名>」，无名兜底「工具调用」
fn tool_summary(name: Option<&str>) -> String {
    match name {
        Some(n) => format!("调用 {n}"),
        None => "工具调用".to_string(),
    }
}

// ============================================================
// ZCode：~/.zcode/cli/db/db.sqlite（message + part 表）
// ============================================================

/// 在 <tool_dir>/projects/*/ 下按 session_id 定位 .jsonl 文件（claude / workbuddy 共用）
fn find_jsonl_in_projects(
    home: &std::path::Path,
    tool_dir: &str,
    session_id: &str,
) -> Result<std::path::PathBuf, String> {
    let projects = home.join(tool_dir).join("projects");
    let Ok(entries) = std::fs::read_dir(&projects) else {
        return Err(format!(
            "CONTENT_PROJECTS_DIR_MISSING: {tool_dir} projects 目录不存在"
        ));
    };
    for dir in entries.flatten() {
        let candidate = dir.path().join(format!("{session_id}.jsonl"));
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "CONTENT_SESSION_FILE_MISSING: 会话文件不存在: {session_id}"
    ))
}

/// A7 同源锚点（设计 §6 末段）：正文页 + 「数据库 message ID → 最终显示序号」映射。
/// 映射在多 parts 展开、合成过滤、tail 裁剪（finalize）**之后**产出——正文 seq 与
/// 附件引用序号共用同一个有界窗口／finalize 结果，偏移只算一份。
/// 私有类型：数据库 message ID 不上任何公开 wire。
struct ZcodeProjection {
    messages: MessagesPage,
    source_anchors: std::collections::HashMap<String, i64>,
}

/// ZCode 附件引用形态：(投影后显示序号, 路径或 artifact URI, 消息时间戳)
type ZcodeAttachmentRefs = Vec<(i64, String, Option<i64>)>;

/// `finalize` 的带来源变体（A7）：同一「尾部截取 + seq 重排」规则，但条目携带所属
/// 数据库 message ID；裁剪后产出 ID → 最终显示序号映射。一条消息展开多个显示项时
/// 取末项 seq（FileEntry.lastSeq 同语义）；被裁剪掉／零显示项（合成、file-only、
/// 空正文）的 ID 不进映射。
fn finalize_with_sources(
    mut items: Vec<(String, SessionMessage)>,
    limit: usize,
) -> (Vec<SessionMessage>, std::collections::HashMap<String, i64>) {
    if items.len() > limit {
        items = items.split_off(items.len() - limit);
    }
    let mut anchors: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(items.len());
    for (i, (id, mut m)) in items.into_iter().enumerate() {
        m.seq = i as i64;
        anchors.insert(id, m.seq); // 同 ID 后写覆盖 = 末项 seq
        out.push(m);
    }
    (out, anchors)
}

/// ZCode 同源投影（A7 唯一 seq 推导点）：有界窗查询 → 正文投影 → finalize →
/// 同时把窗口内全部 `type=file` parts（任意角色、data 损坏或被过滤的消息也收——
/// 与改造前独立查询的附件面一致）的锚点改写为所属消息的最终显示 seq。
/// 返回 (投影, (显示序号, 路径或 artifact URI, 消息时间戳))。
fn read_zcode_projection_with(
    home: &Path,
    session_id: &str,
    limit: usize,
    strict: bool,
) -> Result<(ZcodeProjection, ZcodeAttachmentRefs), String> {
    use crate::monitor::zcode_parser::ZcodeRoots;
    // limit 夹取 [1,1000] 在投影内自持（派发核同款幂等口径）：附件锚点路径
    // （read_zcode_attachment_refs_with）与正文路径必须落在**同一个有界窗**上，
    // 夹取若只发生在派发核，两条链各算各的窗就不再同源
    let limit = limit.clamp(1, 1000);
    let roots = ZcodeRoots::from_home(home);
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(&roots.cli_db)
        .ok_or_else(|| "ZCode cli db 不可读".to_string())?;

    // 顺序列探测（load_tail_messages 同款）：sequence 存在按流顺序（懒落库时间戳
    // 不可靠、顺序可靠），否则降级 time_created；两列皆无（升级改表）→ Err
    let order_col = if conn.prepare("SELECT sequence FROM message LIMIT 0").is_ok() {
        "sequence"
    } else if conn
        .prepare("SELECT time_created FROM message LIMIT 0")
        .is_ok()
    {
        "time_created"
    } else {
        return Err("CONTENT_ZCODE_ORDER_COLUMN_MISSING: ZCode message 表缺顺序列".to_string());
    };
    // LIMIT 为 usize 格式化（无注入面），session_id 走 ?1 参数化
    let sql = format!(
        "SELECT id, data, time_created FROM message WHERE session_id = ?1 \
         ORDER BY {order_col} DESC LIMIT {limit}"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("CONTENT_ZCODE_QUERY_FAIL: ZCode 查询失败: {e}"))?;
    let rows = stmt
        .query_map([session_id], |row| {
            Ok((
                sqlite_text(row, 0)?,
                sqlite_text(row, 1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })
        .map_err(|e| format!("CONTENT_ZCODE_QUERY_FAIL: ZCode 查询失败: {e}"))?;
    // 查询取「最新在前」，反转为文件序（旧 → 新）
    let (mut messages, raw_truncated): (Vec<(String, String, Option<i64>)>, bool) =
        collect_sql_page(rows, strict, limit)?;
    messages.reverse();
    // 会话不存在（0 行）→ Err（404 语义），与「存在但无消息条目」区分
    if messages.is_empty() {
        return Err(format!(
            "CONTENT_ZCODE_SESSION_MISSING: ZCode 会话不存在: {session_id}"
        ));
    }

    // parts 按 message_id 分组（IN 子句单查询，保序同 load_parts_for_messages）
    let parts = zcode_parts_by_message(&conn, &messages, strict)?;

    // (owner 数据库 message ID, 显示条目)——seq 由 finalize_with_sources 统一重排
    let mut out: Vec<(String, SessionMessage)> = Vec::new();
    // 附件原始引用 (message ID, 路径或 artifact URI, ts)：与旧实现同口径——任意
    // 角色、data 损坏也收（旧实现不解析 message data），故先于损坏跳过收集
    let mut raw_refs: Vec<(String, String, Option<i64>)> = Vec::new();
    for (id, data, ts) in &messages {
        let msg_parts = parts.get(id);
        if let Some(ps) = msg_parts {
            for p in ps {
                let ptype = p.get("type").and_then(|t| t.as_str()).unwrap_or_default();
                if ptype != "file" {
                    continue;
                }
                // 优先原始落盘路径（source.path）；无则 artifact URI（调用方解析磁盘实体）
                let r = p
                    .pointer("/source/path")
                    .and_then(|v| v.as_str())
                    .or_else(|| p.get("url").and_then(|v| v.as_str()));
                if let Some(r) = r {
                    raw_refs.push((id.clone(), r.to_string(), *ts));
                }
            }
        }
        let Some(v) = parse_sql_json(data, strict)? else {
            continue;
        };
        let role = v.get("role").and_then(|r| r.as_str()).unwrap_or_default();
        // 合成注入整条跳过（Z-P2 新口径，2026-10-18 适配追记③同步）：判据单点
        // 复用 zcode_parser::message_origin（标记优先 + kind 兜底）——parser 改
        // 口径后此处必须同批同步，否则看板状态与远程内容视图口径漂移
        // （合成消息从卡片消失但仍出现在内容接口里）
        if role == "user"
            && crate::monitor::zcode_parser::message_origin(&v) == EntryOrigin::Synthetic
        {
            continue;
        }
        match role {
            "user" => {
                // 真实用户消息：text parts 拼接（实测 user 消息带 type=text part）
                let text = msg_parts
                    .map(|ps| zcode_text_of(ps, "text"))
                    .unwrap_or_default();
                if !text.is_empty() {
                    out.push((id.clone(), SessionMessage::text("user", text, *ts)));
                }
            }
            "assistant" => {
                let Some(ps) = msg_parts else { continue };
                for p in ps {
                    let ptype = p.get("type").and_then(|t| t.as_str()).unwrap_or_default();
                    match ptype {
                        "text" => {
                            let t = p
                                .get("text")
                                .and_then(|t| t.as_str())
                                .unwrap_or_default()
                                .trim();
                            if !t.is_empty() {
                                out.push((id.clone(), SessionMessage::text("assistant", t, *ts)));
                            }
                        }
                        "reasoning" => {
                            let t = p
                                .get("text")
                                .and_then(|t| t.as_str())
                                .unwrap_or_default()
                                .trim();
                            if !t.is_empty() {
                                out.push((id.clone(), SessionMessage::text("thinking", t, *ts)));
                            }
                        }
                        "tool" => {
                            // 实测形态 {"type":"tool","tool":"Skill","state":{"input":{...}}}
                            let name = p
                                .get("tool")
                                .and_then(|t| t.as_str())
                                .or_else(|| p.get("name").and_then(|t| t.as_str()));
                            let args = p
                                .pointer("/state/input")
                                .filter(|v| !v.is_null())
                                .and_then(|v| serde_json::to_string(v).ok());
                            out.push((
                                id.clone(),
                                SessionMessage::tool_call(
                                    tool_summary(name),
                                    *ts,
                                    name.map(String::from),
                                    args,
                                ),
                            ));
                        }
                        // step-start / step-finish / timeline / file / compaction 是
                        // 步进边界与记账标记，无内容载荷，不产出条目（接口 kind 集无
                        // turn-start/turn-end 形态——Task 7 修订，见报告）
                        _ => {}
                    }
                }
            }
            _ => {} // 未知角色 → 跳过
        }
    }
    // SQL 原始查询满 LIMIT 时，展示与确认页都必须声明候选集可能不完整。
    let mapped_overflow = out.len() > limit;
    let (messages, source_anchors) = finalize_with_sources(out, limit);
    let proj = ZcodeProjection {
        messages: MessagesPage {
            messages,
            truncated: raw_truncated || mapped_overflow,
            cwd: None,
            // ZCode SQLite 读取面不支持续页游标（键缺席，与同文件其它非 DSH 面一致）
            older_before: None,
            codex_saved_source: None,
            pending_cards: Vec::new(),
            dsh_model_summary: None,
        },
        source_anchors,
    };
    // A7 锚点改写（唯一一处）：所属消息有显示条目 → 其最终显示 seq；没有
    // （file-only／被过滤／被裁剪）→ 项目既有中性 0 口径，仅作排序占位，
    // 不伪造正文条目、不引入负数哨兵
    let refs = raw_refs
        .into_iter()
        .map(|(mid, r#ref, ts)| {
            (
                proj.source_anchors.get(&mid).copied().unwrap_or(0),
                r#ref,
                ts,
            )
        })
        .collect();
    Ok((proj, refs))
}

/// ZCode 正文读取（派发核入口）：投影的唯一正文消费方，附件面见
/// [`read_zcode_attachment_refs_with`]——两者走同一个 `read_zcode_projection_with`
/// （同窗同 finalize，seq 偏移只算一份）
fn read_zcode_messages_with(
    home: &Path,
    session_id: &str,
    limit: usize,
    strict: bool,
) -> Result<MessagesPage, String> {
    read_zcode_projection_with(home, session_id, limit, strict).map(|(proj, _)| proj.messages)
}

/// M5 B2：zcode 用户附件第二抽取源——窗口内消息的 part 表 `type=file` 行
/// （B1 调研：`source.path` = 原始落盘路径；无 source 时 `url` = artifact URI，
/// 由 files.rs 解析到 `~/.zcode/cli/artifacts/` 磁盘实体）。
/// 返回 (显示序号, 路径或 URI, 消息时间戳)。
/// A7 同源锚点（设计 §6 末段）：序号**不是**原始 DB 窗口 ordinal，而是
/// `read_zcode_projection_with` finalize 后所属消息的「最终显示 seq」——与
/// `/session-messages` 载荷里该消息条目的 SessionMessage.seq 同刻度（多 parts
/// 展开、合成过滤、tail 裁剪都影响 seq，只有投影后对齐才稳）；所属消息无显示
/// 条目（file-only／被过滤／被裁剪）时保留文件、序号取中性 0 排序占位。
/// 库不可读 / 会话不存在 / 查询失败 → 空表（附件是增强能力，与提取失败同口径）
pub(crate) fn read_zcode_attachment_refs_with(
    home: &Path,
    session_id: &str,
    limit: usize,
) -> Vec<(i64, String, Option<i64>)> {
    match read_zcode_projection_with(home, session_id, limit, false) {
        Ok((_, refs)) => refs,
        Err(_) => Vec::new(),
    }
}

/// ZCode：一组消息的全部 parts（IN 子句，sequence 列存在则保流顺序，否则 rowid）
fn zcode_parts_by_message(
    conn: &rusqlite::Connection,
    messages: &[(String, String, Option<i64>)],
    strict: bool,
) -> Result<std::collections::HashMap<String, Vec<serde_json::Value>>, String> {
    let mut map: std::collections::HashMap<String, Vec<serde_json::Value>> =
        std::collections::HashMap::new();
    if messages.is_empty() {
        return Ok(map);
    }
    let order_col = if conn.prepare("SELECT sequence FROM part LIMIT 0").is_ok() {
        "sequence"
    } else {
        "rowid"
    };
    let placeholders: Vec<String> = (0..messages.len()).map(|i| format!("?{}", i + 1)).collect();
    let sql = format!(
        "SELECT message_id, data FROM part WHERE message_id IN ({}) ORDER BY {order_col}",
        placeholders.join(",")
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("CONTENT_ZCODE_PARTS_QUERY_FAIL: ZCode parts 查询失败: {e}"))?;
    let ids: Vec<&str> = messages.iter().map(|(id, _, _)| id.as_str()).collect();
    let params: Vec<&dyn rusqlite::types::ToSql> = ids
        .iter()
        .map(|id| id as &dyn rusqlite::types::ToSql)
        .collect();
    let rows = stmt
        .query_map(params.as_slice(), |row| {
            Ok((sqlite_text(row, 0)?, sqlite_text(row, 1)?))
        })
        .map_err(|e| format!("CONTENT_ZCODE_PARTS_QUERY_FAIL: ZCode parts 查询失败: {e}"))?;
    for row in collect_sql_rows(rows, strict)? {
        if let Some(v) = parse_sql_json(&row.1, strict)? {
            map.entry(row.0).or_default().push(v);
        }
    }
    Ok(map)
}

/// ZCode：parts 里指定 type 的 text 字段拼接（user 消息正文）
fn zcode_text_of(parts: &[serde_json::Value], ptype: &str) -> String {
    parts
        .iter()
        .filter(|p| p.get("type").and_then(|t| t.as_str()) == Some(ptype))
        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

// ============================================================
// dsh：~/.dsh/sessions/<project>/<session-dir>/session.vN.jsonl.zstd
// ============================================================

fn read_dsh_messages_with(
    home: &Path,
    env_home: Option<&str>,
    session_id: &str,
    limit: usize,
    skip: usize,
) -> Result<MessagesPage, String> {
    read_dsh_messages_with_reader(
        home,
        env_home,
        session_id,
        limit,
        skip,
        crate::monitor::dsh::log::read_best_generation,
    )
}

/// N06：从该会话**自己的转写**提取只读模型摘要（纯函数，独立可测）。
///
/// 来源 = `request/header` 事件的 `data.header.config`
/// （`{provider, model, reasoningEffort, maxTokens}`），取**最后一次**实际调用——
/// 这些字段已在隔离宿主的两份会话转写中核对。
///
/// 纪律：
/// * 只读；不读全局模型目录、不读其它会话、不新增任何写入口；
/// * 当前选择（`next`）需要实时官方投影，本实现不冒报——`source` 恒为
///   `last_used`，UI 据此标注「上次使用」；
/// * `reasoningEffort` 缺失就**省略**，不猜、不借用其它字段；
/// * 无任何 `request/header` → `None`（UI 不显示，而不是显示未知值）。
fn dsh_model_summary_from_events(
    events: &[crate::monitor::dsh::log::DshEvent],
) -> Option<DshModelSummary> {
    let mut latest: Option<DshModelSummary> = None;
    for event in events {
        if event.kind != "request/header" {
            continue;
        }
        let config = event.data.pointer("/header/config")?;
        let model = config.get("model").and_then(|v| v.as_str())?.trim();
        if model.is_empty() {
            continue;
        }
        let reasoning_effort = config
            .get("reasoningEffort")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        latest = Some(DshModelSummary {
            model: model.to_string(),
            display_name: None,
            reasoning_effort,
            source: "last_used".to_string(),
        });
    }
    latest
}

fn read_dsh_messages_with_reader<F>(
    home: &Path,
    env_home: Option<&str>,
    session_id: &str,
    limit: usize,
    skip: usize,
    read_generation: F,
) -> Result<MessagesPage, String>
where
    F: Fn(&Path) -> Option<crate::monitor::dsh::log::GenerationRead>,
{
    // 数据根（fix round 1 Important 1）：$DSH_HOME 覆盖优先（M0 F14：env 非空 >
    // ~/.dsh），与看板生产扫描 scan_sessions(&dsh_home()) **同源**——否则设了
    // DSH_HOME 的机器上会话卡在板、详情 404。env 值由生产薄壳作参数传入
    // （dsh_home_with 的双参注入同款），测试传 None 走回落分支，零真实 env 接触
    let dsh_root = match env_home {
        Some(v) if !v.trim().is_empty() => std::path::PathBuf::from(v),
        _ => home.join(".dsh"),
    };
    visit_dsh_generations(&dsh_root, session_id, false, |canonical_dir, _, _| {
        use crate::monitor::dsh::log;
        let read = read_generation(canonical_dir)?;
        let header = log::parse_header(&read.text)?;
        if header.id != session_id {
            return None;
        }
        // 命中：事件流映射（纯函数，独立可测）
        let events = log::parse_events(&read.text);
        // 整读后可准确判断本页是否省略了更早的可见消息。
        let messages = map_dsh_events(&events);
        // 受限续页（A06 2026-11-15；fix round 审查 Important-2 重定锚）：
        // skip = **已展示窗口最旧消息的起始索引**（从最旧数起）；0 = 尾窗
        // 首页（最新 limit 条）。起始索引在同代际追加下稳定——两页请求之间
        // 日志增长不会让续页漂移（旧「相对当前尾部的 skip」会随追加重复/
        // 卡页）。窗口 = [skip−limit, skip) ∩ [0, total)；older_before = 本页
        // 起始索引（下一页 skip），到最旧 → None。单页预算不变：limit 已在
        // 派发核入口 clamp [1, 1000]。代际切换（日志重写）属列表整体更换，
        // 起始索引语义不保证跨代——此时按新列表钳制（如实申报）。
        let total = messages.len();
        let end = if skip == 0 { total } else { skip.min(total) };
        let start = end.saturating_sub(limit);
        let truncated = start > 0;
        let mut window = messages;
        if end < window.len() {
            window.truncate(end);
        }
        if start > 0 {
            window.drain(..start.min(window.len()));
        }
        let mut pg = page(window, limit, truncated);
        pg.cwd = header.cwd;
        pg.older_before = if truncated {
            i64::try_from(start).ok()
        } else {
            None
        };
        // N06：只读模型摘要取自**同一份已核验转写**（同会话归属已在
        // `visit_dsh_generations` + header.id 校验中确认）。缺字段/无历史 → 省略。
        pg.dsh_model_summary = dsh_model_summary_from_events(&events);
        Some(pg)
    })
}

pub(crate) fn dsh_open_turn(root: &Path, session_id: &str) -> Result<Option<String>, String> {
    visit_dsh_generations(root, session_id, true, |_, version, path| {
        let facts = crate::monitor::dsh::root_turn_facts(path, session_id)?;
        Some(
            facts
                .last_start
                .filter(|_| facts.has_open_turn())
                .map(|seq| format!("{version}:{seq}")),
        )
    })
}

/// 写入前核对正式日志。日志不产生动作，只能否决已由同一 Peer 收到的实时请求。
pub(crate) fn dsh_approval_pending(
    root: &Path,
    session_id: &str,
    call: &str,
    tool: &str,
    permission: SandboxPermission,
) -> bool {
    use crate::monitor::dsh::log;
    visit_dsh_generations(root, session_id, true, |dir, version, _| {
        let read = log::read_best_generation(dir)?;
        if read.torn_frames != 0
            || read.version != version
            || log::parse_header(&read.text)?.id != session_id
        {
            return Some(false);
        }
        let events = log::parse_events(&read.text);
        if events.len()
            != read
                .text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count()
        {
            return Some(false);
        }
        Some(dsh_matches_pending_approval(
            &events, call, tool, permission,
        ))
    })
    .unwrap_or(false)
}

/// 以本回合唯一的正式 tool/call 为准，不能将只供展示的去重结果当成写入依据。
fn dsh_matches_pending_approval(
    events: &[crate::monitor::dsh::log::DshEvent],
    call: &str,
    tool: &str,
    permission: SandboxPermission,
) -> bool {
    use serde_json::Value;
    let Some(start) = events
        .iter()
        .rposition(|e| matches!(e.kind.as_str(), "turn/start" | "turn/end"))
    else {
        return false;
    };
    if events[start].kind != "turn/start" || call.trim().is_empty() {
        return false;
    }
    let mut official = None;
    let mut embedded = None;
    let mut pending = std::collections::HashMap::new();
    let mut decided = std::collections::HashSet::new();
    let arguments = |block: &Value| -> Option<Value> {
        if block.get("name")?.as_str()? != tool {
            return None;
        }
        let args = match block.get("arguments")? {
            Value::String(text) => serde_json::from_str::<Value>(text).ok()?,
            args => args.clone(),
        };
        if args.get("command")?.as_str()?.trim().is_empty() {
            return None;
        }
        let scope = match permission {
            SandboxPermission::DangerFullAccess => "danger-full-access",
            SandboxPermission::WorkspaceWrite => "workspace-write",
        };
        (args.get("sandbox_permissions")?.as_str()? == scope).then_some(args)
    };
    for event in &events[start + 1..] {
        let data = &event.data;
        let same_call = data.get("callId").and_then(Value::as_str) == Some(call);
        match event.kind.as_str() {
            "tool/call" if same_call => {
                let Some(args) = arguments(data) else {
                    return false;
                };
                if official.replace(args).is_some() {
                    return false;
                }
            }
            "assistant/message" => {
                for block in data
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if block["type"] != "tool-call" || block["id"] != call {
                        continue;
                    }
                    let Some(args) = arguments(block) else {
                        return false;
                    };
                    if embedded.as_ref().is_some_and(|old| old != &args) {
                        return false;
                    }
                    embedded = Some(args);
                }
            }
            "approval/asked" if same_call => {
                let Some(id) = data
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                else {
                    return false;
                };
                if official.is_none() || decided.contains(id) || pending.insert(id, data).is_some()
                {
                    return false;
                }
            }
            "approval/decided" => {
                let Some(id) = data.get("id").and_then(Value::as_str) else {
                    return false;
                };
                pending.remove(id);
                decided.insert(id);
            }
            "tool/result" if same_call => return false,
            _ => {}
        }
    }
    if official.is_none() || (embedded.is_some() && embedded != official) || pending.len() != 1 {
        return false;
    }
    pending.values().any(|data| {
        data["toolName"] == tool
            && data
                .get("reason")
                .and_then(Value::as_str)
                .and_then(SandboxPermission::from_reason)
                == Some(permission)
    })
}

fn visit_dsh_generations<T>(
    root: &Path,
    session_id: &str,
    unique: bool,
    mut visit: impl FnMut(&Path, i64, &Path) -> Option<T>,
) -> Result<T, String> {
    use crate::monitor::dsh::log;
    let sessions_root = root.join("sessions");
    let canonical_root = std::fs::canonicalize(&sessions_root)
        .map_err(|_| "CONTENT_DSH_DIR_MISSING: dsh sessions 目录不存在".to_string())?;
    let Ok(entries) = std::fs::read_dir(&sessions_root) else {
        return Err("CONTENT_DSH_DIR_MISSING: dsh sessions 目录不存在".to_string());
    };
    let mut matched = None;
    // 目录名是转义形态不可反解 id（M0 评审漏项 #3）——必须逐会话读 header 匹配
    for project_dir in entries.flatten() {
        let ppath = project_dir.path();
        if !std::fs::canonicalize(&ppath)
            .is_ok_and(|p| p.is_dir() && p.starts_with(&canonical_root))
        {
            continue;
        }
        let Ok(session_dirs) = std::fs::read_dir(&ppath) else {
            continue;
        };
        for sdir in session_dirs.flatten() {
            let spath = sdir.path();
            let Ok(canonical_dir) = std::fs::canonicalize(&spath) else {
                continue;
            };
            if !canonical_dir.is_dir() || !canonical_dir.starts_with(&canonical_root) {
                continue;
            }
            let Some((version, generation)) = log::generation_logs(&canonical_dir).pop() else {
                continue;
            };
            if !std::fs::canonicalize(&generation).is_ok_and(|p| p.starts_with(&canonical_dir)) {
                continue;
            }
            // 与归属核验共享首行缓存；只完整读取身份匹配的会话。
            if log::readonly_header_identity(&generation)
                .as_ref()
                .as_deref()
                != Some(session_id)
            {
                continue;
            }
            if unique && matched.is_some() {
                return Err("CONTENT_DSH_SESSION_AMBIGUOUS".into());
            }
            if let Some(result) = visit(&canonical_dir, version, &generation) {
                if !unique {
                    return Ok(result);
                }
                matched = Some(result);
            }
        }
    }
    matched.ok_or_else(|| {
        format!("CONTENT_DSH_SESSION_MISSING: dsh 会话不存在或日志不可读: {session_id}")
    })
}

#[path = "dsh_media_index.rs"]
mod dsh_media_index;
pub(super) use dsh_media_index::ResolvedMedia;

// 引用重验必须覆盖已显示的历史页，不使用浏览器路径或对象目录兜底。
pub(super) fn read_dsh_media_reference(
    root: &Path,
    instance_id: &str,
    session_id: &str,
    ref_id: &str,
) -> Result<Option<ResolvedMedia>, String> {
    let scope = dsh_media_index::Scope {
        root,
        instance_id,
        session_id,
    };
    visit_dsh_generations(root, session_id, true, |dir, version, generation| {
        // 匹配会话但不可读或超预算时直接失败，不退回另一个同名会话。
        Some(dsh_media_index::lookup(
            &scope, dir, version, generation, ref_id,
        ))
    })
}

#[cfg(feature = "dsh-test-probes")]
fn media_parse_probe(root: &Path, session_id: &str, increment: bool) -> usize {
    use std::{
        collections::HashMap,
        path::PathBuf,
        sync::{LazyLock, Mutex},
    };
    #[allow(clippy::type_complexity)]
    static COUNTS: LazyLock<Mutex<HashMap<(PathBuf, String), usize>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut counts = COUNTS.lock().unwrap_or_else(|error| error.into_inner());
    let key = (root.to_path_buf(), session_id.to_owned());
    if increment {
        *counts.entry(key).or_default() += 1;
        return 0;
    }
    counts.get(&key).copied().unwrap_or(0)
}

#[cfg(feature = "dsh-test-probes")]
#[doc(hidden)]
pub fn dsh_media_parse_count_for_probe(root: &Path, session_id: &str) -> usize {
    media_parse_probe(root, session_id, false)
}

const MEDIA_LOG_INPUT: u64 = 32 * 1024 * 1024;
const MEDIA_LOG_OUTPUT: u64 = 64 * 1024 * 1024;

fn limited_media_read(input: impl std::io::Read, max_bytes: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    input.take(max_bytes + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= max_bytes).then_some(bytes)
}

fn read_media_transcript(file: std::fs::File, compressed: bool) -> Option<String> {
    let input = limited_media_read(file, MEDIA_LOG_INPUT)?;
    let bytes = if compressed {
        decode_media_prefix(&input, MEDIA_LOG_OUTPUT)?.0
    } else {
        input
    };
    String::from_utf8(bytes).ok()
}

// 宿主追加日志时可暂有不完整尾帧；只消费已完整解码的前缀。
fn decode_media_prefix(input: &[u8], output_limit: u64) -> Option<(Vec<u8>, usize)> {
    const MAX_MEDIA_FRAMES: usize = 16_384;
    let mut end = 0;
    let mut frames = 0;
    while end < input.len() {
        let Ok(size) = zstd::zstd_safe::find_frame_compressed_size(&input[end..]) else {
            break;
        };
        frames += 1;
        if size == 0 || size > input.len() - end || frames > MAX_MEDIA_FRAMES {
            return None;
        }
        end += size;
    }
    if end == 0 {
        return None;
    }
    let mut decoder = zstd::stream::read::Decoder::new(&input[..end]).ok()?;
    decoder
        .window_log_max(crate::monitor::dsh::log::READONLY_ZSTD_WINDOW_LOG)
        .ok()?;
    let bytes = limited_media_read(decoder, output_limit)?;
    Some((bytes, usize::from(end < input.len())))
}

#[cfg(test)]
#[test]
fn media_lookup_rejects_streams_over_the_byte_budget() {
    let input = &b"letters"[..];
    assert_eq!(limited_media_read(input, 7).as_deref(), Some(input));
    assert!(limited_media_read(input, 6).is_none());
    let compressed = zstd::stream::encode_all(input, 1).unwrap();
    let decoder = zstd::stream::read::Decoder::new(compressed.as_slice()).unwrap();
    assert!(limited_media_read(decoder, 6).is_none());
}

#[cfg(test)]
fn media_lookup_two_frame_fixture() -> Vec<u8> {
    let mut input = zstd::stream::encode_all(&b"abc"[..], 1).unwrap();
    input.extend(zstd::stream::encode_all(&b"def"[..], 1).unwrap());
    input
}

#[cfg(test)]
#[test]
fn media_lookup_returns_all_frame_bytes_at_the_output_limit() {
    let input = media_lookup_two_frame_fixture();
    assert_eq!(
        decode_media_prefix(&input, 6),
        Some((b"abcdef".to_vec(), 0))
    );
}

#[cfg(test)]
#[test]
fn media_lookup_rejects_cumulative_frame_output_over_the_limit() {
    let input = media_lookup_two_frame_fixture();
    assert!(decode_media_prefix(&input, 5).is_none());
}

#[cfg(test)]
#[test]
fn media_lookup_rejects_more_than_16384_complete_frames() {
    let mut input = zstd::stream::encode_all(&b"a"[..], 1).unwrap();
    let empty_frame = zstd::stream::encode_all(&b""[..], 1).unwrap();
    input.extend(empty_frame.repeat(16_384));

    // 输出只有一个字节；拒绝必须与输入、输出字节上限无关。
    assert!(input.len() < 256 * 1024);
    assert!(decode_media_prefix(&input, 1).is_none());
}

fn dsh_media_ref(domain: &str, fields: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(domain.as_bytes());
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    let digest: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("dsh-{digest}")
}

fn dsh_display_name(value: &str) -> Option<String> {
    let name = value.rsplit(['/', '\\']).next()?.trim();
    if name.is_empty() || name == "." || name == ".." || name.chars().any(char::is_control) {
        return None;
    }
    Some(name.chars().take(256).collect())
}

fn dsh_present_media(call_id: &str, file: &serde_json::Value) -> Option<SessionMedia> {
    let path = file
        .get("path")?
        .as_str()
        .filter(|value| value.len() <= 4096)?;
    Some(SessionMedia {
        ref_id: dsh_media_ref("present", &[call_id, path]),
        kind: MediaKind::File,
        unavailable: None,
        name: dsh_display_name(path)?,
        present_path: Some(path.to_owned()),
    })
}

fn dsh_image(block: &serde_json::Value) -> Option<SessionMedia> {
    let attachment = block.get("attachment")?;
    let id = attachment.get("attachmentId")?.as_str()?;
    if id.trim().is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
        return None;
    }
    if !attachment.get("mediaType")?.as_str()?.starts_with("image/") {
        return None;
    }
    Some(SessionMedia {
        ref_id: dsh_media_ref("image", &[id]),
        kind: MediaKind::Image,
        unavailable: Some(true),
        present_path: None,
        name: attachment
            .get("name")
            .and_then(|name| name.as_str())
            .and_then(dsh_display_name)
            .unwrap_or_else(|| "image".into()),
    })
}

fn dsh_user_message(content: &serde_json::Value, ts: Option<i64>) -> Option<SessionMessage> {
    let text = join_text_parts(content);
    let mut message = SessionMessage::text("user", text, ts);
    if let Some(parts) = content.as_array() {
        let mut seen = std::collections::HashSet::new();
        for part in parts {
            match part.get("type").and_then(|kind| kind.as_str()) {
                Some("text") => {
                    if let Some(text) = part.get("text").and_then(|text| text.as_str()) {
                        message.blocks.push(SessionMessageBlock::Text {
                            text: text.to_owned(),
                        });
                    }
                }
                Some("image") => {
                    if let Some(media) = dsh_image(part) {
                        if seen.insert(media.ref_id.clone()) {
                            message.blocks.push(SessionMessageBlock::Media {
                                ref_id: media.ref_id.clone(),
                            });
                            message.media.push(media);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if message.media.is_empty() {
        message.blocks.clear();
        if message.content.trim().is_empty() {
            return None;
        }
    }
    Some(message)
}

/// dsh 事件流 → 统一条目（纯函数）。跳过注入与记账事件（M0 F8：user/message 仅
/// source.kind=="user" 是真人；system/message 是插件注入）。
/// 产出映射：assistant/message.content[] 的 text→assistant、reasoning→thinking、
/// tool-call→tool-call；tool/call→tool-call；tool/result→tool-result。
/// 同一调用在事件流里两路呈现（assistant 内嵌块 `id` + 独立 tool/call `callId`，
/// 黄金样本实证同 id）→ 按调用 id 去重保留先出现者；id 缺失保守保留（无键判等，
/// 去重有误杀真实并行调用的风险）（fix round 1 Important 2）
fn map_dsh_events(events: &[crate::monitor::dsh::log::DshEvent]) -> Vec<SessionMessage> {
    let mut out = Vec::new();
    // 已出条的调用 id 集（内嵌块 id 与 tool/call callId 同一 id 空间）
    let mut seen_calls: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut present_calls = std::collections::HashMap::new();
    let mut seen_delivery = std::collections::HashSet::new();
    let mut current_calls: std::collections::HashMap<&str, (usize, Option<&str>)> =
        std::collections::HashMap::new();
    let mut pending = std::collections::HashMap::new();
    let mut active = false;
    for e in events {
        let ts = e.time;
        match e.kind.as_str() {
            "turn/start" | "turn/end" => {
                active = e.kind == "turn/start";
                current_calls.clear();
                pending.clear();
            }
            "approval/asked" if active => {
                let field = |key: &str| e.data.get(key)?.as_str().filter(|v| !v.is_empty());
                let (Some(id), Some(call), Some(tool)) =
                    (field("id"), field("callId"), field("toolName"))
                else {
                    continue;
                };
                if let Some(&(row, Some(name))) = current_calls.get(call) {
                    if name == tool {
                        let permission = field("reason").and_then(SandboxPermission::from_reason);
                        pending.insert(id, (row, call, permission));
                    }
                }
            }
            "approval/decided" => {
                if let Some(id) = e.data.get("id").and_then(|v| v.as_str()) {
                    pending.remove(id);
                }
            }
            "user/message" => {
                if e.data.pointer("/source/kind").and_then(|v| v.as_str()) != Some("user") {
                    continue; // agent-instructions / plugin / skill-catalog 注入，过滤（M0 F8）
                }
                if let Some(message) = e
                    .data
                    .get("content")
                    .and_then(|content| dsh_user_message(content, ts))
                {
                    out.push(message);
                }
            }
            "assistant/message" => {
                let content = e
                    .data
                    .pointer("/message/content")
                    .unwrap_or(&serde_json::Value::Null);
                let Some(arr) = content.as_array() else {
                    continue;
                };
                for c in arr {
                    match c.get("type").and_then(|t| t.as_str()).unwrap_or_default() {
                        "text" => {
                            let t = c.get("text").and_then(|t| t.as_str()).unwrap_or_default();
                            if !t.trim().is_empty() {
                                out.push(SessionMessage::text("assistant", t, ts));
                            }
                        }
                        "reasoning" => {
                            let t = c.get("text").and_then(|t| t.as_str()).unwrap_or_default();
                            if !t.trim().is_empty() {
                                out.push(SessionMessage::text("thinking", t, ts));
                            }
                        }
                        "tool-call" => {
                            let name = c.get("name").and_then(|t| t.as_str());
                            // arguments 已是 JSON 字符串；防御非串形态（序列化兜底）
                            let args = match c.get("arguments") {
                                Some(serde_json::Value::String(s)) => Some(s.clone()),
                                Some(v) if !v.is_null() => serde_json::to_string(v).ok(),
                                _ => None,
                            };
                            // 同 id 去重（保留先出现者）；id 缺失保守保留
                            if let Some(id) = c.get("id").and_then(|i| i.as_str()) {
                                if !seen_calls.insert(id.to_string()) {
                                    continue;
                                }
                                current_calls.insert(id, (out.len(), name));
                                if name == Some("present") {
                                    present_calls.insert(id, out.len());
                                }
                            }
                            let event_id = c
                                .get("id")
                                .and_then(|x| x.as_str())
                                .or_else(|| e.data.get("callId").and_then(|x| x.as_str()))
                                .map(|id| format!("dsh:call:{id}"));
                            out.push(
                                SessionMessage::tool_call(
                                    tool_summary(name),
                                    ts,
                                    name.map(String::from),
                                    args,
                                )
                                .with_event_id(event_id),
                            );
                        }
                        _ => {}
                    }
                }
            }
            "tool/call" => {
                // 独立工具调用事件：data.name + data.arguments（JSON 字符串）
                let name = e.data.get("name").and_then(|t| t.as_str());
                let args = match e.data.get("arguments") {
                    Some(serde_json::Value::String(s)) => Some(s.clone()),
                    Some(v) if !v.is_null() => serde_json::to_string(v).ok(),
                    _ => None,
                };
                // 同 id 去重（保留先出现者）；id 缺失保守保留
                if let Some(id) = e.data.get("callId").and_then(|i| i.as_str()) {
                    if !seen_calls.insert(id.to_string()) {
                        continue;
                    }
                    current_calls.insert(id, (out.len(), name));
                    if name == Some("present") {
                        present_calls.insert(id, out.len());
                    }
                }
                out.push(SessionMessage::tool_call(
                    tool_summary(name),
                    ts,
                    name.map(String::from),
                    args,
                ));
            }
            "deliverables/presented" => {
                let Some(call_id) = e.data.get("callId").and_then(|value| value.as_str()) else {
                    continue;
                };
                let Some(&row) = present_calls.get(call_id) else {
                    continue;
                };
                let files = e.data.get("files").and_then(|value| value.as_array());
                for file in files.into_iter().flatten() {
                    if let Some(media) = dsh_present_media(call_id, file) {
                        if seen_delivery.insert(media.ref_id.clone()) {
                            out[row].media.push(media);
                        }
                    }
                }
            }
            "tool/result" => {
                // 实测形态：data.message.content[] = [{type:"tool-result", content:[{type:"text",...}]}]
                let blocks = e
                    .data
                    .pointer("/message/content")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                let mut texts = Vec::new();
                if let Some(arr) = blocks.as_array() {
                    for b in arr {
                        if let Some(t) = b
                            .get("content")
                            .and_then(content_block_text)
                            .or_else(|| content_block_text(b))
                        {
                            texts.push(t);
                        }
                    }
                }
                let text = texts.join(" ");
                out.push(SessionMessage::text(
                    "tool-result",
                    if text.is_empty() {
                        "工具结果".to_string()
                    } else {
                        text
                    },
                    ts,
                ));
            }
            // session / turn|step 边界 / approval / request / session/title /
            // system/message（插件注入）/ agent/inbox / permission / sandbox → 跳过
            _ => {}
        }
    }
    for (row, call, sandbox_permission) in pending.into_values() {
        out[row].blocks.push(SessionMessageBlock::DshApproval {
            call_id: call.to_owned(),
            full_access: sandbox_permission == Some(SandboxPermission::DangerFullAccess),
            sandbox_permission,
        });
    }
    out
}

// ============================================================
// Claude：~/.claude/projects/<mangled-cwd>/<session-uuid>.jsonl
// ============================================================

#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq)]
pub(crate) enum ClaudeTurn {
    Active(String),
    Ended,
}

/// 只接受当前主会话最近一条真实用户输入的 UUID。工具结果不另起回合，
/// 尾窗越界、记录不完整或宿主已经结算时均不允许发送 ESC。
#[cfg(target_os = "macos")]
pub(crate) fn claude_turn(home: &Path, sid: &str) -> Option<ClaudeTurn> {
    if sid.is_empty()
        || !sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    let path = find_jsonl_in_projects(home, ".claude", sid).ok()?;
    let (lines, _) = read_jsonl_lines(&path, 512, 2 * 1024 * 1024, true).ok()?;
    for line in lines.iter().rev() {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        if v["isSidechain"] == true {
            continue;
        }
        if (v["type"] == "system" && v["subtype"] == "turn_duration")
            || (v["type"] == "assistant" && v["message"]["stop_reason"] == "end_turn")
            || (v["type"] == "user"
                && crate::monitor::status::is_interrupted_request(&v["message"]["content"]))
        {
            return (v["sessionId"] == sid).then_some(ClaudeTurn::Ended);
        }
        if v["type"] != "user" || v["isMeta"] == true {
            continue;
        }
        let body = &v["message"]["content"];
        if body.as_array().is_some_and(|parts| {
            !parts.is_empty() && parts.iter().all(|p| p["type"] == "tool_result")
        }) {
            continue;
        }
        if v["sessionId"] != sid
            || !(body.is_string()
                || body
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(|p| p["type"] == "text")))
        {
            return None;
        }
        return v["uuid"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .map(|id| ClaudeTurn::Active(id.to_owned()));
    }
    None
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn claude_stop_does_not_treat_interrupt_as_new_prompt() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".claude/projects/test");
    std::fs::create_dir_all(&dir).unwrap();
    for content in [
        "[Request interrupted by user]",
        "[Request interrupted by user for tool use]",
    ] {
        let row = serde_json::json!({"sessionId":"sid","uuid":"interrupt","type":"user","message":{"content":content}});
        std::fs::write(dir.join("sid.jsonl"), format!("{row}\n")).unwrap();
        assert_eq!(claude_turn(home.path(), "sid"), Some(ClaudeTurn::Ended));
    }
}

fn read_claude_messages_with(
    home: &Path,
    session_id: &str,
    limit: usize,
    strict: bool,
) -> Result<MessagesPage, String> {
    let path = find_jsonl_in_projects(home, ".claude", session_id)?;
    // Bug 1：字节窗随 limit 放大（byte_budget），头部截断经 truncated 上报
    let (lines, truncated) =
        read_jsonl_lines(&path, line_budget(limit), byte_budget(limit), strict)?;
    Ok(page(map_claude_lines(&lines), limit, truncated))
}

/// Claude JSONL 行 → 统一条目（纯函数）。行协议：type user/assistant +
/// message.content（字符串或块数组：text/thinking/tool_use/tool_result）。
/// isMeta 行是系统注入，跳过；summary/system/file-history-snapshot 等记账行跳过
pub(super) fn map_claude_lines(lines: &[String]) -> Vec<SessionMessage> {
    let mut out = Vec::new();
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("isMeta").and_then(|m| m.as_bool()) == Some(true) {
            continue; // 系统注入（Meta 行）
        }
        let ts = v
            .get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(iso_to_ms);
        let msg_type = v.get("type").and_then(|t| t.as_str()).unwrap_or_default();
        let Some(content) = v.pointer("/message/content") else {
            continue;
        };
        match msg_type {
            "user" => match content {
                serde_json::Value::String(s) => {
                    if !s.trim().is_empty() {
                        out.push(SessionMessage::text("user", s.trim().to_string(), ts));
                    }
                }
                serde_json::Value::Array(blocks) => {
                    for b in blocks {
                        match b.get("type").and_then(|t| t.as_str()).unwrap_or_default() {
                            "text" => {
                                let t = b.get("text").and_then(|t| t.as_str()).unwrap_or_default();
                                if !t.trim().is_empty() {
                                    out.push(SessionMessage::text("user", t, ts));
                                }
                            }
                            "tool_result" => {
                                // content 双形态（字符串 / text 块数组）
                                let text = b
                                    .get("content")
                                    .and_then(content_block_text)
                                    .unwrap_or_else(|| "工具结果".to_string());
                                let event_id = b
                                    .get("tool_use_id")
                                    .and_then(|x| x.as_str())
                                    .map(|id| format!("claude:tool_result:{id}"));
                                // T7：含计划文件引用 → 追加计划文件卡（形态判据跨工具）
                                out.extend(SessionMessage::tool_result_with_plan_ref_event(
                                    text, ts, event_id,
                                ));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            },
            "assistant" => {
                let Some(blocks) = content.as_array() else {
                    continue;
                };
                for b in blocks {
                    match b.get("type").and_then(|t| t.as_str()).unwrap_or_default() {
                        "text" => {
                            let t = b.get("text").and_then(|t| t.as_str()).unwrap_or_default();
                            if !t.trim().is_empty() {
                                out.push(SessionMessage::text("assistant", t, ts));
                            }
                        }
                        "thinking" => {
                            let t = b
                                .get("thinking")
                                .and_then(|t| t.as_str())
                                .unwrap_or_default();
                            if !t.trim().is_empty() {
                                out.push(SessionMessage::text("thinking", t, ts));
                            }
                        }
                        "tool_use" => {
                            let name = b.get("name").and_then(|t| t.as_str());
                            let args = b
                                .get("input")
                                .filter(|v| !v.is_null())
                                .and_then(|v| serde_json::to_string(v).ok());
                            let event_id = b
                                .get("id")
                                .and_then(|x| x.as_str())
                                .or_else(|| v.get("uuid").and_then(|x| x.as_str()))
                                .map(|id| format!("claude:tool_use:{id}"));
                            let card = SessionMessage::tool_call(
                                tool_summary(name),
                                ts,
                                name.map(String::from),
                                args,
                            )
                            .with_event_id(event_id.clone());
                            // ExitPlanMode 的正文和路径来自同一工具调用。审批只认该事件，
                            // 不能用更早 Write 的文件卡替代当前计划。
                            let path = b
                                .pointer("/input/planFilePath")
                                .and_then(|v| v.as_str())
                                .filter(|path| {
                                    !path.trim().is_empty()
                                        && name == Some("ExitPlanMode")
                                        && card.kind == "plan"
                                        && event_id.is_some()
                                });
                            out.push(card);
                            if let Some(path) = path {
                                out.push(
                                    SessionMessage::plan_card(
                                        "plan-file",
                                        path.to_owned(),
                                        ts,
                                        None,
                                    )
                                    .with_event_id(event_id),
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// DSH 子任务详情（H08）：只读父会话根下的子日志。
///
/// 父子关系以子日志自身 `parentSession` 与父会话在同一 home 内存在为准；
/// 外父、孤儿、fork 与不可归属日志一律拒绝——不接受调用方自称的父 ID。
pub fn read_dsh_subagent_messages(
    parent_session_id: &str,
    subagent_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    // `dsh_home()` 已是数据根；直接以 env 覆盖形态传入，不再拼 `.dsh`。
    let home = crate::monitor::dsh::dsh_home();
    let root = home.to_string_lossy().to_string();
    read_dsh_subagent_messages_with(&home, Some(&root), parent_session_id, subagent_id, limit, 0)
}

/// 注入核（测试 tempdir home；不触真实 `~/.dsh`）。可见性用于集成测试复用真实父子核验。
/// `skip` = 受限续页游标（2026-11-18 销项批接入子详情面）：已展示窗口最旧消息
/// 的起始索引（从最旧数起；0 = 尾窗首页），窗口语义与根会话读取面同一口径。
pub fn read_dsh_subagent_messages_with(
    home: &Path,
    env_home: Option<&str>,
    parent_session_id: &str,
    subagent_id: &str,
    limit: usize,
    skip: usize,
) -> Result<MessagesPage, String> {
    use crate::monitor::dsh::log;
    for id in [parent_session_id, subagent_id] {
        if id.trim().is_empty() || id.contains(['/', '\\', '\0']) || id.contains("..") {
            return Err(format!("CONTENT_SESSION_ID_INVALID: {id}"));
        }
    }
    let limit = limit.clamp(1, 1000);
    let dsh_root = match env_home {
        Some(value) if !value.trim().is_empty() => std::path::PathBuf::from(value),
        _ => home.join(".dsh"),
    };
    // 列表与详情共用同一关系核验：完整扫描、父/子/祖先唯一、循环拒绝；
    // 正文只从核验时绑定的实体句柄读取，不再按路径重开。
    // （归属核验先于游标消费：skip 只是窗口参数，不参与也不绕过父子链证明。）
    let (text, header) = crate::monitor::subagents::dsh::read_verified_content(
        &dsh_root,
        parent_session_id,
        subagent_id,
        DSH_SUBAGENT_CONTENT_BUDGET,
    )
    .map_err(str::to_owned)?;
    if header.id != subagent_id {
        return Err("CONTENT_SUBAGENT_CHANGED: 核验后目标身份变化".to_string());
    }
    let events = log::parse_events(&text);
    let messages = map_dsh_events(&events);
    // 受限续页（2026-11-18 销项批）：与根会话读取面（read_dsh_messages_with_
    // reader）同一口径——skip = 已展示窗口最旧消息的起始索引（从最旧数起；
    // 0 = 尾窗首页）。窗口 = [skip−limit, skip) ∩ [0, total)；older_before =
    // 本页起始索引（下一页 skip），到最旧 → None。起始索引在同代际追加下
    // 稳定，续页不随尾部增长漂移（0958dc93 修复口径）；代际切换属列表整体
    // 更换，按新列表钳制（如实申报）。单页预算不变：limit 已在入口 clamp
    // [1, 1000]。
    let total = messages.len();
    let end = if skip == 0 { total } else { skip.min(total) };
    let start = end.saturating_sub(limit);
    let truncated = start > 0;
    let mut window = messages;
    if end < window.len() {
        window.truncate(end);
    }
    if start > 0 {
        window.drain(..start.min(window.len()));
    }
    let mut pg = page(window, limit, truncated);
    pg.older_before = if truncated {
        i64::try_from(start).ok()
    } else {
        None
    };
    Ok(pg)
}

/// 详情正文读取预算（解压后字节）：足够覆盖典型子任务转写，超出如实拒绝。
const DSH_SUBAGENT_CONTENT_BUDGET: u64 = 64 * 1024 * 1024;

/// 生产详情入口：实例 ID 必须给出且归属核验通过；未给出或核验失败一律拒绝，
/// 绝不回落全局 home 或别的实例。
pub fn read_dsh_subagent_messages_for_instance(
    parent_session_id: &str,
    subagent_id: &str,
    limit: usize,
    skip: usize,
    instance_id: Option<&str>,
) -> Result<MessagesPage, String> {
    let Some(instance_id) = instance_id.filter(|id| !id.trim().is_empty()) else {
        return Err("CONTENT_DSH_INSTANCE_REQUIRED: 子任务详情必须携带实例身份".to_string());
    };
    let registry = crate::services::dsh_control::production::production_registry()
        .map_err(|e| format!("{}: {e}", e.code))?;
    let home = crate::remote::dsh_subagent_source::readonly_session_home(
        &registry,
        instance_id,
        parent_session_id,
    )
    .map_err(|e| format!("{}: {e}", e.code))?;
    // `home` 即该实例的 DSH 数据根（`sessions/` 的上级），按 env 覆盖形态传入，
    // 避免注入核再拼一层 `.dsh`。
    let root = home.to_string_lossy().to_string();
    read_dsh_subagent_messages_with(
        &home,
        Some(&root),
        parent_session_id,
        subagent_id,
        limit,
        skip,
    )
}

/// 子 agent 详情（观察台 §三，仅 claude）：会话 subagents/agent-<id>.jsonl 尾窗 →/// `map_claude_lines` 复用（与会话消息同一映射——乙.3.1 实证两机制子转写格式一致，
/// 单一渲染器通吃）。发现层复用 `subagents::claude::locate`（同一 projects 扫描，
/// 不造第二份路径推导）；预算与 session-messages 同口径（line_budget/byte_budget）。
pub fn read_claude_subagent_messages(
    session_id: &str,
    subagent_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    let home = dirs::home_dir()
        .ok_or_else(|| "CONTENT_HOME_UNAVAILABLE: 无法确定用户主目录".to_string())?;
    read_claude_subagent_messages_with(&home, session_id, subagent_id, limit)
}

/// 注入核（测试 tempdir home）。**limit clamp 在本函数入口**（评审 P1-2）：既有
/// clamp 在 read_session_messages_impl（派发核）内，本新路径不经它——不自带的
/// 话 limit=0 会产出空消息表；与派发核同口径 [1,1000]。
pub(crate) fn read_claude_subagent_messages_with(
    home: &Path,
    session_id: &str,
    subagent_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    let limit = limit.clamp(1, 1000);
    let projects = home.join(".claude").join("projects");
    let Some((_parent_jsonl, subagents_dir)) =
        crate::monitor::subagents::claude::locate(&projects, session_id)
    else {
        return Err(format!("CONTENT_SESSION_MISSING: 会话不存在: {session_id}"));
    };
    let path = subagents_dir.join(format!("agent-{subagent_id}.jsonl"));
    if !path.is_file() {
        return Err(format!(
            "CONTENT_SUBAGENT_MISSING: 子 agent 转写不存在: {subagent_id}"
        ));
    }
    let (lines, truncated) = crate::monitor::jsonl::read_recent_lines_with_budget(
        &path,
        line_budget(limit),
        byte_budget(limit),
    );
    Ok(page(map_claude_lines(&lines), limit, truncated))
}

// ============================================================
// Codex：rollout JSONL（CLI 线路）→ 未命中回退 thread_history SQLite（APP 线路）
// ============================================================

/// 确认周期内固定使用的 rollout 文件身份（修复轮 5 Critical 2）：
/// 周期开始打开一次文件句柄并记录 path + (unix) dev/inode + size/mtime；
/// 基线与复查只读该句柄。每次复查校验 dev/inode、size 不得回退（截短）、
/// 同 size 下 mtime 变化（原地替换）→ Err；正常追加允许并刷新 size/mtime。
struct CodexPinFile {
    session_id: String,
    path: std::path::PathBuf,
    file: std::fs::File,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    size: u64,
    mtime: std::time::SystemTime,
}

thread_local! {
    static CODEX_CONFIRM_PIN: std::cell::RefCell<Option<Result<CodexPinFile, String>>> =
        const { std::cell::RefCell::new(None) };
}

/// 确认周期守卫：Drop 时清除线程内 pin（关闭文件句柄）。
pub(crate) struct ConfirmCycleGuard;

impl Drop for ConfirmCycleGuard {
    fn drop(&mut self) {
        CODEX_CONFIRM_PIN.with(|cell| *cell.borrow_mut() = None);
    }
}

/// 开始一个确认周期：codex 先严格定位 rollout 并打开/钉住文件句柄；其余工具空操作。
/// 必须在基线捕获**之前**调用，并在全部复查结束后 Drop。
pub(crate) fn begin_confirm_cycle(tool: &str, session_id: &str) -> ConfirmCycleGuard {
    let state = if tool == "codex" {
        let sessions_dir = dirs::home_dir()
            .map(|home| home.join(".codex").join("sessions"))
            .ok_or_else(|| "CONTENT_HOME_UNAVAILABLE: 无法确定用户主目录".to_string());
        Some(match sessions_dir {
            Ok(dir) => resolve_codex_pin_in(&dir, session_id),
            Err(e) => Err(e),
        })
    } else {
        None
    };
    CODEX_CONFIRM_PIN.with(|cell| *cell.borrow_mut() = state);
    ConfirmCycleGuard
}

#[cfg(test)]
pub(crate) fn begin_confirm_cycle_at(home: &Path, session_id: &str) -> ConfirmCycleGuard {
    let state = Some(resolve_codex_pin_in(
        &home.join(".codex").join("sessions"),
        session_id,
    ));
    CODEX_CONFIRM_PIN.with(|cell| *cell.borrow_mut() = state);
    ConfirmCycleGuard
}

fn resolve_codex_pin_in(sessions_dir: &Path, session_id: &str) -> Result<CodexPinFile, String> {
    let path = locate_codex_rollout(sessions_dir, session_id, true)?;
    let file = std::fs::File::open(&path)
        .map_err(|e| format!("CONTENT_READ_FAILED: rollout pin 打开失败: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("CONTENT_READ_FAILED: rollout pin stat 失败: {e}"))?;
    let size = meta.len();
    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(CodexPinFile {
            session_id: session_id.to_string(),
            path,
            file,
            dev: meta.dev(),
            ino: meta.ino(),
            size,
            mtime,
        })
    }
    #[cfg(not(unix))]
    {
        Ok(CodexPinFile {
            session_id: session_id.to_string(),
            path,
            file,
            size,
            mtime,
        })
    }
}

/// 读 pin 文件（同一句柄；不定位、不枚举）。身份失效/截短/原地替换 → Err。
fn read_codex_pinned(
    pin: &mut CodexPinFile,
    limit: usize,
    session_id: &str,
) -> Result<MessagesPage, String> {
    if pin.session_id != session_id {
        return Err("CONTENT_CODEX_PIN_MISMATCH: 确认周期 pinned 会话不一致".to_string());
    }
    // 身份以**路径的当前 stat** 为准（句柄仍指向旧 inode 时也能发现替换）
    let meta = std::fs::metadata(&pin.path)
        .map_err(|e| format!("CONTENT_READ_FAILED: rollout pin stat 失败: {e}"))?;
    let len = meta.len();
    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.dev() != pin.dev || meta.ino() != pin.ino {
            return Err("CONTENT_CODEX_PIN_CHANGED: rollout 文件身份已变化".to_string());
        }
    }
    // 截短 = 文件被重写/截断；同 size 但 mtime 变化 = 原地替换（追加会增大 size）。
    if len < pin.size {
        return Err("CONTENT_CODEX_PIN_TRUNCATED: rollout 文件被截短".to_string());
    }
    if len == pin.size && mtime != pin.mtime {
        return Err("CONTENT_CODEX_PIN_CHANGED: rollout 内容被原地替换".to_string());
    }
    let (lines, truncated) = crate::monitor::jsonl::read_recent_lines_from_handle(
        &mut pin.file,
        line_budget(limit),
        byte_budget(limit),
    )
    .map_err(|e| format!("CONTENT_READ_FAILED: rollout pin 读取失败: {e}"))?;
    // 正常追加后刷新水位（下一轮以新 size/mtime 为基准）
    if let Ok(latest) = std::fs::metadata(&pin.path) {
        pin.size = latest.len();
        pin.mtime = latest.modified().unwrap_or(std::time::UNIX_EPOCH);
    }
    let mut pg = page(map_codex_lines(&lines), limit, truncated);
    pg.cwd = rollout_session_cwd(&pin.path);
    Ok(pg)
}

fn read_codex_messages_with(
    home: &Path,
    session_id: &str,
    limit: usize,
    strict: bool,
) -> Result<MessagesPage, String> {
    // 严格确认链（修复轮 3/4 Critical）：**单源 + 固定文件身份**。
    // 周期 pin 存在时只读 pin 文件（身份变化 → Err），绝不重新枚举/换源；
    // 无 pin（异常调用序）才做一次严格定位，仍不回退 thread_history。
    if strict {
        let pinned = CODEX_CONFIRM_PIN.with(|cell| {
            let mut borrowed = cell.borrow_mut();
            match borrowed.as_mut() {
                None => None,
                Some(Err(e)) => Some(Err(e.clone())),
                Some(Ok(pin)) => Some(read_codex_pinned(pin, limit, session_id)),
            }
        });
        if let Some(result) = pinned {
            return result;
        }
        return read_codex_rollout_with(home, session_id, limit, false, true).map(|(pg, _)| pg);
    }
    // 路线 1：rollout JSONL（CLI 前端线路；两条线路共享同一会话 id 空间——
    // codex_thread_parser 以 rollout session id 排除 DB 侧重复出卡，即此结论）
    if let Ok((msgs, _)) = read_codex_rollout_with(home, session_id, limit, false, false) {
        return Ok(msgs);
    }
    if let Ok(msgs) = read_codex_thread_with(home, session_id, limit) {
        return Ok(msgs);
    }
    Err(format!(
        "codex 会话不存在（rollout 与 thread history 均未命中）: {session_id}"
    ))
}

/// App 形态专用（P1 新增能力只在此分支生效）：元数据空壳回退独立投影；rollout
/// 成功但正文为空且可完整对位时，用同代际 SQLite 投影替换。CLI 永不走本函数。
fn read_codex_app_messages_with(
    home: &Path,
    session_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    // 路线 1：rollout JSONL（CLI 前端线路；两条线路共享同一会话 id 空间——
    // codex_thread_parser 以 rollout session id 排除 DB 侧重复出卡，即此结论）
    let rollout = read_codex_rollout_with(home, session_id, limit, true, false);
    if let Ok((msgs, false)) = rollout {
        return Ok(msgs);
    }
    // 只有确证 rollout 是合法元数据空壳（或未找到）才使用独立的同线程投影。
    // 已有正文/未知格式绝不靠时间、同文或展示序号换源或拼接。
    if let Ok(mut msgs) = read_codex_thread_with(home, session_id, limit) {
        if let Ok((metadata, true)) = &rollout {
            msgs.cwd = metadata.cwd.clone();
        }
        return Ok(msgs);
    }
    if let Ok((msgs, true)) = rollout {
        return Ok(msgs);
    }
    Err(format!(
        "codex 会话不存在（rollout 与 thread history 均未命中）: {session_id}"
    ))
}

/// 校验可比较的 paginated 代际。仅在两个水位都抵达完整边界且正式条目逐一
/// 对位时使用 SQLite。未知事件、旧格式、缺号或超过预算都不据此换源。
fn verified_codex_projection(
    home: &Path,
    rollout: &Path,
    thread: &str,
    limit: usize,
) -> Option<MessagesPage> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(rollout).ok()?;
    let mut bytes = Vec::new();
    const BUDGET: u64 = 512 * 1024;
    (&mut file).take(BUDGET + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > BUDGET || bytes.last() != Some(&b'\n') {
        return None;
    }
    let lines = bytes.strip_suffix(b"\n")?.split(|byte| *byte == b'\n');
    let mut next_ordinal = 0_i64;
    let mut expected = Vec::new();
    for line in lines {
        let entry: serde_json::Value = serde_json::from_slice(line).ok()?;
        if entry.get("ordinal")?.as_i64()? != next_ordinal {
            return None;
        }
        let tag = entry.get("type")?.as_str()?;
        let payload = entry.get("payload")?;
        match tag {
            "session_meta" if next_ordinal == 0 && payload.get("id")?.as_str()? == thread => {}
            "event_msg" if next_ordinal > 0 => match payload.get("type")?.as_str()? {
                "task_started" | "task_complete" => {}
                "item_completed" if payload.get("thread_id")?.as_str()? == thread => {
                    let item = payload.get("item")?;
                    let kind = item.get("type")?.as_str()?;
                    if !matches!(
                        kind,
                        "userMessage"
                            | "agentMessage"
                            | "commandExecution"
                            | "reasoning"
                            | "fileChange"
                    ) {
                        return None;
                    }
                    expected.push((
                        payload.get("turn_id")?.as_str()?.to_owned(),
                        item.get("id")?.as_str()?.to_owned(),
                        next_ordinal,
                        kind.to_owned(),
                    ));
                }
                _ => return None,
            },
            _ => return None,
        }
        next_ordinal += 1;
    }
    if expected.is_empty() {
        return None;
    }
    let roots = crate::monitor::codex_thread_parser::CodexThreadRoots::from_home(home);
    let state = crate::monitor::sqlite::open_readonly_with_timeout(&roots.state_db)?;
    let indexed: String = state
        .query_row(
            "SELECT rollout_path FROM threads WHERE id = ?1",
            [thread],
            |row| row.get(0),
        )
        .ok()?;
    if std::fs::canonicalize(indexed).ok()? != std::fs::canonicalize(rollout).ok()? {
        return None;
    }
    let mut conn = crate::monitor::sqlite::open_readonly_with_timeout(&roots.history_db)?;
    let tx = conn.transaction().ok()?;
    let watermark: (u64, i64) = tx.query_row(
        "SELECT next_rollout_byte_offset, next_rollout_ordinal FROM thread_history_projection_state WHERE thread_id = ?1",
        [thread], |row| Ok((row.get::<_, i64>(0)?.try_into().unwrap_or(u64::MAX), row.get(1)?)),
    ).ok()?;
    if watermark != (bytes.len() as u64, next_ordinal) {
        return None;
    }
    let actual = {
        let mut stmt = tx.prepare("SELECT turn_id, item_id, updated_at_ordinal, item_type FROM thread_items WHERE thread_id = ?1 ORDER BY updated_at_ordinal LIMIT ?2").ok()?;
        let rows = stmt
            .query_map(
                rusqlite::params![thread, expected.len() as i64 + 1],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .ok()?;
        rows.collect::<rusqlite::Result<Vec<_>>>().ok()?
    };
    if actual != expected || file.metadata().ok()?.len() != bytes.len() as u64 {
        return None;
    }
    let mut page = read_codex_thread_rows(&tx, thread, limit).ok()?;
    page.truncated |= expected.len() > limit;
    Some(page)
}

/// rollout 递归收集（sessions/<y>/<m>/<d>/rollout-*.jsonl；codex_parser
/// is_rollout_file 判据的本地同款——原函数私有，判据三行不值得跨模块提权）。
/// `strict`（修复轮 3 Critical 1）：目录存在但读失败 → Err（确认链不得折叠成
/// 「目录为空」）；展示模式保持静默跳过。
fn collect_rollout_files(
    dir: &Path,
    out: &mut Vec<std::path::PathBuf>,
    strict: bool,
) -> Result<(), String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            // 严格确认链：任何目录枚举失败（含不存在）都 Err → Unknown；
            // 不依赖 exists() 猜测、不静默空集（修复轮 5 Critical 2）。
            if strict {
                return Err(format!("CONTENT_READ_FAILED: rollout 目录读失败: {e}"));
            }
            return Ok(());
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                if strict {
                    return Err(format!("CONTENT_READ_FAILED: rollout 目录项读失败: {e}"));
                }
                continue;
            }
        };
        let p = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(e) => {
                if strict {
                    return Err(format!(
                        "CONTENT_READ_FAILED: rollout 目录项类型读失败: {e}"
                    ));
                }
                continue;
            }
        };
        if file_type.is_dir() {
            collect_rollout_files(&p, out, strict)?;
        } else if file_type.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("rollout") && n.ends_with(".jsonl"))
                .unwrap_or(false)
        {
            out.push(p);
        }
    }
    Ok(())
}

/// rollout 首行 session_meta → 会话 id（payload.id；缺失/损坏 None）。
/// `strict`：首行 I/O 错误 → Err（不得折叠成「未找到」后换源）。
fn rollout_session_id(path: &Path, strict: bool) -> Result<Option<String>, String> {
    let first = if strict {
        match crate::monitor::jsonl::read_first_lines_strict(path, 1) {
            Ok(lines) => lines.into_iter().next(),
            Err(e) => return Err(format!("CONTENT_READ_FAILED: rollout 首行读失败: {e}")),
        }
    } else {
        crate::monitor::jsonl::read_first_lines(path, 1)
            .into_iter()
            .next()
    };
    let Some(first) = first else {
        return Ok(None);
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&first) else {
        return Ok(None);
    };
    Ok(v.pointer("/payload/id")
        .and_then(|i| i.as_str())
        .map(String::from))
}

/// rollout 首行 session_meta → 会话工作目录（payload.cwd；缺失/损坏 None）。
/// 解析口径与 rollout_session_id 同款（同读首行 + 同指针取法）。**代价如实申报**：
/// 本批为最小改动**再读一次首行**（rollout_session_id 已读过一次，两次各自开文件
/// 读 1 行）；每请求 1 次、微秒级，代价可忽略
fn rollout_session_cwd(path: &Path) -> Option<String> {
    let first = crate::monitor::jsonl::read_first_lines(path, 1)
        .into_iter()
        .next()?;
    let v: serde_json::Value = serde_json::from_str(&first).ok()?;
    v.pointer("/payload/cwd")
        .and_then(|c| c.as_str())
        .map(String::from)
        .filter(|s| !s.is_empty())
}

/// rollout 定位单点（#69 提取共享）：文件名快路径 + 全量首行 `payload.id` 校验
/// 兜底（未排序取首个含 id 者——与既有提取链同口径；同 id 多 rollout 的
/// 「提取侧首个 vs monitor 侧 mtime 最新」分叉是 files.rs ⚠ 既有登记问题，
/// 本函数沿用提取侧口径不扩面修）。Err 语义原样保留（目录为空 / 未命中）——
/// `read_codex_rollout_with` 行为不变（既有测试锁定）。
fn locate_codex_rollout(
    sessions_dir: &Path,
    session_id: &str,
    strict: bool,
) -> Result<std::path::PathBuf, String> {
    let mut files = Vec::new();
    collect_rollout_files(sessions_dir, &mut files, strict)?;
    if files.is_empty() {
        return Err("CONTENT_CODEX_ROLLOUT_EMPTY: codex rollout 目录为空".to_string());
    }
    // 快路径：rollout 文件名内嵌 session id（rollout-<ts>-<uuid>.jsonl，实测命名）；
    // 命中后仍读首行校验 payload.id，防同名巧合。快路径未中 → 全量首行匹配兜底
    // （历史会话文件名可能不含 id 的旧形态；单次请求路径，非轮询，可接受）
    let mut hit: Option<std::path::PathBuf> = None;
    if let Some(f) = files.iter().find(|f| {
        f.file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.contains(session_id))
            .unwrap_or(false)
    }) {
        if rollout_session_id(f, strict)?.as_deref() == Some(session_id) {
            hit = Some(f.clone());
        }
    }
    if hit.is_none() {
        for f in &files {
            if rollout_session_id(f, strict)?.as_deref() == Some(session_id) {
                hit = Some(f.clone());
                break;
            }
        }
    }
    hit.ok_or_else(|| format!("CONTENT_CODEX_ROLLOUT_MISSING: codex rollout 未命中: {session_id}"))
}

fn read_codex_rollout_with(
    home: &Path,
    session_id: &str,
    limit: usize,
    allow_projection: bool,
    strict: bool,
) -> Result<(MessagesPage, bool), String> {
    let sessions_dir = home.join(".codex").join("sessions");
    let f = locate_codex_rollout(&sessions_dir, session_id, strict)?;
    // Bug 1：字节窗随 limit 放大，头部截断经 truncated 上报
    let (lines, truncated) = read_jsonl_lines(&f, line_budget(limit), byte_budget(limit), strict)?;
    let metadata_only = !truncated
        && matches!(lines.as_slice(), [line] if
        serde_json::from_str::<serde_json::Value>(line).ok().is_some_and(|v|
            v.get("type").and_then(|s| s.as_str()) == Some("session_meta") &&
            v.pointer("/payload/id").and_then(|s| s.as_str()) == Some(session_id)));
    let mut pg = page(map_codex_lines(&lines), limit, truncated);
    pg.codex_saved_source = Some(CodexSavedSource::Rollout);
    // Task 4B：投影改选只属于 **App 选择器**；CLI 走同一读取器时不得在此改源。
    if allow_projection
        && !metadata_only
        && pg.messages.is_empty()
        && !truncated
        && lines.first().is_some_and(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .is_some_and(|entry| entry.get("ordinal").is_some())
        })
    {
        if let Some(projected) = verified_codex_projection(home, &f, session_id, limit) {
            pg = projected;
        }
    }
    if !metadata_only && pg.pending_cards.is_empty() {
        pg.pending_cards = scan_pending_cards_from_lines(lines.iter().map(String::as_str));
    }
    // 会话产物批（2026-10-13）：cwd 作相对路径产物的解析基准。这里会**再读一次**
    // rollout 首行（rollout_session_id 已读过一次）——每请求 1 次、微秒级，代价可忽略
    pg.cwd = rollout_session_cwd(&f);
    Ok((pg, metadata_only))
}

/// 从 rollout 尾部 JSONL 文本只读提取待决卡片（复用 `codex_parser` 口径）。
/// 供 `read_codex_rollout_with`（常驻编译）与 `codex_native_queue_identity::bound` 共用。
#[allow(dead_code)]
pub(crate) fn scan_pending_cards_from_tail(tail: &str) -> Vec<PendingCardSnapshot> {
    scan_pending_cards_from_lines(tail.lines())
}

fn scan_pending_cards_from_lines<'a>(
    lines: impl IntoIterator<Item = &'a str>,
) -> Vec<PendingCardSnapshot> {
    use crate::monitor::app_status::unpaired_user_input_call_ids;
    use crate::monitor::codex_parser::{
        arguments_have_questions_shape, CODEX_TURN_ABORTED_MARKER, USER_INPUT_TOOL_NAMES,
    };

    struct CallRecord {
        call_id: String,
        prompt: String,
        options: Vec<PendingCardOption>,
        allows_free_input: bool,
    }

    let upsert_approval = |list: &mut Vec<PendingCardSnapshot>, card: PendingCardSnapshot| {
        if let Some(existing) = list.iter_mut().find(|c| c.id == card.id) {
            *existing = card;
        } else {
            list.push(card);
        }
    };

    let mut calls: Vec<CallRecord> = Vec::new();
    let mut outputs: Vec<String> = Vec::new();
    let mut pending_plan: Option<PendingCardSnapshot> = None;
    let mut pending_approvals: Vec<PendingCardSnapshot> = Vec::new();
    let mut turn_idx: u64 = 0;

    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let entry_type = entry
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let Some(payload) = entry.get("payload") else {
            continue;
        };
        let payload_type = payload
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();

        match entry_type {
            "event_msg" => match payload_type {
                "task_started" => {
                    turn_idx += 1;
                    pending_plan = None;
                    pending_approvals.clear();
                }
                "task_complete" | "turn_aborted" => {
                    calls.clear();
                    outputs.clear();
                    pending_plan = None;
                    pending_approvals.clear();
                }
                "exec_approval_request" | "request_approval" | "apply_patch_approval_request" => {
                    let id = payload
                        .get("call_id")
                        .or_else(|| payload.get("id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("approval-pending")
                        .to_string();
                    let prompt = payload
                        .get("command")
                        .or_else(|| payload.get("reason"))
                        .or_else(|| payload.get("message"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("Command approval requested")
                        .to_string();
                    upsert_approval(
                        &mut pending_approvals,
                        PendingCardSnapshot {
                            id,
                            source: "rollout_readonly".to_string(),
                            kind: PendingCardKind::ApprovalNotice,
                            prompt,
                            options: Vec::new(),
                            allows_free_input: false,
                        },
                    );
                }
                _ => {}
            },
            "response_item" => match payload_type {
                "function_call" => {
                    let name = payload
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let args_str = payload
                        .get("arguments")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    if matches!(name, "exec_command" | "shell_command") {
                        let Ok(args) = serde_json::from_str::<serde_json::Value>(args_str) else {
                            continue;
                        };
                        if args.get("sandbox_permissions").and_then(|v| v.as_str())
                            == Some("require_escalated")
                        {
                            let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str())
                            else {
                                continue;
                            };
                            let cmd = args
                                .get("cmd")
                                .or_else(|| args.get("command"))
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("Command approval requested");
                            let justification = args
                                .get("justification")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            let prompt = match justification {
                                Some(j) => format!("{cmd}\n{j}"),
                                None => cmd.to_string(),
                            };
                            upsert_approval(
                                &mut pending_approvals,
                                PendingCardSnapshot {
                                    id: call_id.to_string(),
                                    source: "rollout_readonly".to_string(),
                                    kind: PendingCardKind::ApprovalNotice,
                                    prompt,
                                    options: Vec::new(),
                                    allows_free_input: false,
                                },
                            );
                        }
                        continue;
                    }
                    let by_name = USER_INPUT_TOOL_NAMES.contains(&name);
                    let by_shape = arguments_have_questions_shape(args_str);
                    if !(by_name || by_shape) {
                        continue;
                    }
                    let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let (prompt, options, allows_free_input) = parse_question_card_fields(args_str);
                    calls.push(CallRecord {
                        call_id: call_id.to_string(),
                        prompt,
                        options,
                        allows_free_input,
                    });
                }
                "function_call_output" => {
                    if let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str()) {
                        outputs.push(call_id.to_string());
                        pending_approvals.retain(|card| card.id != call_id);
                    }
                }
                "message" => {
                    let role = payload
                        .get("role")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let text = extract_response_message_text(payload);
                    if role == "user" {
                        if text.starts_with(CODEX_TURN_ABORTED_MARKER) {
                            calls.clear();
                            outputs.clear();
                            pending_plan = None;
                            pending_approvals.clear();
                        } else if !text.trim().is_empty() {
                            pending_plan = None;
                        }
                    } else if role == "assistant" {
                        if let Some((_preamble, plan)) = split_proposed_plan(&text) {
                            pending_plan = Some(PendingCardSnapshot {
                                id: format!("plan-{}", turn_idx),
                                source: "rollout_readonly".to_string(),
                                kind: PendingCardKind::Plan,
                                prompt: plan,
                                options: Vec::new(),
                                allows_free_input: true,
                            });
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    let mut out = Vec::new();
    let unpaired: std::collections::HashSet<String> = {
        let call_refs: Vec<&str> = calls.iter().map(|c| c.call_id.as_str()).collect();
        let output_refs: Vec<&str> = outputs.iter().map(String::as_str).collect();
        unpaired_user_input_call_ids(&call_refs, &output_refs)
            .into_iter()
            .map(String::from)
            .collect()
    };
    for call in calls {
        if unpaired.contains(&call.call_id) {
            out.push(PendingCardSnapshot {
                id: call.call_id,
                source: "rollout_readonly".to_string(),
                kind: PendingCardKind::Question,
                prompt: call.prompt,
                options: call.options,
                allows_free_input: call.allows_free_input,
            });
        }
    }
    out.extend(pending_approvals);
    if let Some(plan) = pending_plan {
        out.push(plan);
    }
    out
}

fn parse_question_card_fields(args_str: &str) -> (String, Vec<PendingCardOption>, bool) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(args_str) else {
        return (String::new(), Vec::new(), true);
    };
    let Some(first) = v
        .get("questions")
        .and_then(|q| q.as_array())
        .and_then(|arr| arr.first())
    else {
        return (String::new(), Vec::new(), true);
    };
    let prompt = first
        .get("question")
        .and_then(|q| q.as_str())
        .unwrap_or_default()
        .to_string();
    let options = first
        .get("options")
        .and_then(|o| o.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let label = item.get("label")?.as_str()?.to_string();
                    let description = item
                        .get("description")
                        .and_then(|d| d.as_str())
                        .map(String::from);
                    Some(PendingCardOption { label, description })
                })
                .collect()
        })
        .unwrap_or_default();
    let allows_free_input = first
        .get("allowFreeInput")
        .or_else(|| first.get("allow_free_input"))
        .and_then(|b| b.as_bool())
        .unwrap_or(true);
    (prompt, options, allows_free_input)
}

fn extract_response_message_text(payload: &serde_json::Value) -> String {
    let Some(content) = payload.get("content") else {
        return String::new();
    };
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    if let Some(arr) = content.as_array() {
        return arr
            .iter()
            .filter_map(|item| item.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("");
    }
    String::new()
}

/// Codex 用户图片附件第二抽取源（#69）：rollout `event_msg` 行的 local_images
/// 字段（实测 2290 行中 2289 承载车道在 rollout；thread_history 投影车道 1 例
/// 不接）。形态照 [`read_zcode_attachment_refs_with`]：同 limit 同窗口刻度
/// （条数窗 + 字节窗与 `read_codex_messages_with` 完全同参；A7 起 zcode 侧锚点
/// 已是投影后显示 seq，codex 面标尺见下方 seq 注释、本任务未动），任何失败返回
/// 空 Vec（附件是增强能力，不阻塞详情页）。判据层级：`payload.local_images`
/// 主判据（与 event_msg 既有消费先例 `monitor::subagents::codex::apply_rollout_line` 的
/// payload 层同构）+ 顶层 `local_images` 兜底（形态漂移容忍，命中任一即收）；
/// 条目双形态：字符串路径 / 对象 `path` 字段。路径卫生前置：URI 判别（冒号
/// 前缀 >1 字符即协议名，Windows 盘符恒单字符不误伤——同 files.rs 内联标记
/// 判别）跳过；非绝对路径 / 不存在跳过（实测 210 条全绝对路径；不可预览条目
/// 无展示价值，照 zcode artifact 解析不到降级先例）。seq 与消息条目同一
/// 标尺（PR #168 评审 I-1 修正）：event_msg 行的 seq = 窗口内其之前已映射的
/// 消息条目数 − finalize 头部丢弃数（详见函数体内注释）。底料档：
/// docs/engineering/specs/2026-10-18-codex-local-images-file-pool-底料.md
pub(crate) fn read_codex_local_images_refs_with(
    home: &Path,
    session_id: &str,
    limit: usize,
) -> Vec<(i64, String, Option<i64>)> {
    let sessions_dir = home.join(".codex").join("sessions");
    let Ok(f) = locate_codex_rollout(&sessions_dir, session_id, false) else {
        return Vec::new();
    };
    let (lines, _truncated) = crate::monitor::jsonl::read_recent_lines_with_budget(
        &f,
        line_budget(limit),
        byte_budget(limit),
    );
    // seq 刻度对齐（PR #168 评审 I-1）：merger 的 finish() 按 last_seq 全局
    // 排序、同路径合并 last-write-wins——行序刻度 [0, line_budget) 与消息条目
    // 刻度（finalize 后 [0, limit)）不同标尺，行号 ≥ limit 的图片会无论时间
    // 先后恒钉面板顶。故每个 event_msg 行取「窗口内其之前已映射的消息条目数」
    // （复用 map_codex_lines 单行分派，判定零复制），再减去 finalize 的头部
    // 丢弃数（total − min(total, limit)），与 pg.messages 的 seq 同一标尺；
    // 落入被丢弃段的图片取 -1 哨兵（严格早于一切保留条目，宁低不高）。
    let mut staged: Vec<(i64, String, Option<i64>)> = Vec::new();
    let mut ordinal: i64 = 0; // 当前行之前已映射的消息条目数（窗口内累计）
    let mut total: i64 = 0;
    for line in &lines {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            if v["type"].as_str() == Some("event_msg") {
                let images = v
                    .pointer("/payload/local_images")
                    .or_else(|| v.get("local_images"))
                    .and_then(|x| x.as_array());
                if let Some(images) = images {
                    let ts = v["timestamp"].as_str().and_then(iso_to_ms);
                    for img in images {
                        let Some(path_str) = img
                            .as_str()
                            .or_else(|| img.get("path").and_then(|p| p.as_str()))
                        else {
                            continue;
                        };
                        if let Some(colon) = path_str.find(':') {
                            if colon > 1 {
                                continue; // URI（协议名 >1 字符）不入池
                            }
                        }
                        let p = std::path::PathBuf::from(path_str);
                        if !p.is_absolute() || !p.exists() {
                            continue;
                        }
                        staged.push((ordinal, path_str.to_string(), ts));
                    }
                }
            }
        }
        let mapped = map_codex_lines(std::slice::from_ref(line)).len() as i64;
        total += mapped;
        ordinal += mapped;
    }
    // 头部丢弃数（有符号 saturating_sub 不截零——2−200=−198 会反向抬高 seq，
    // 评审复测中实际抓获；必须 max(0)）
    let dropped = (total - limit as i64).max(0);
    staged
        .into_iter()
        .map(|(o, path, ts)| (if o - dropped < 0 { -1 } else { o - dropped }, path, ts))
        .collect()
}

/// Codex APP 生成图第二抽取源（2026-10-20 快速接入）：Desktop IPC 的
/// `imageGeneration.savedPath` 落在 `~/.codex/generated_images/<threadId>/`，
/// 文件名 `exec-<uuid>.png`。该目录按会话隔离，故只扫当前 session_id 的直接子文件
/// （不递归、只收图片扩展名）；图片没有消息 seq，调用方传 `start_seq` 把它们排到
/// 当前窗口之后（file 面板按 seq 倒序，最新生成图在上）。
///
/// 安全：session_id 必须是单一路径段（拒绝分隔符 / `..` / NUL），目录固定在
/// home 下的 `.codex/generated_images`，不跟随外部输入拼任意路径。失败一律空表
/// （附件是增强能力，不阻塞详情页）。
pub(crate) fn read_codex_generated_image_refs_with(
    home: &Path,
    session_id: &str,
    limit: usize,
    start_seq: i64,
) -> Vec<(i64, String, Option<i64>)> {
    if session_id.trim().is_empty()
        || session_id.contains(['/', '\\', '\0'])
        || session_id.contains("..")
    {
        return Vec::new();
    }
    let dir = home
        .join(".codex")
        .join("generated_images")
        .join(session_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut rows: Vec<(std::path::PathBuf, Option<i64>, std::time::SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if !matches!(
            ext.as_deref(),
            Some("png" | "jpg" | "jpeg" | "webp" | "gif")
        ) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        let ts = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64);
        rows.push((path, ts, modified));
    }
    // 生成先后按 mtime；同刻用文件名兜底（确定性）
    rows.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
    rows.truncate(limit);
    rows.into_iter()
        .enumerate()
        .map(|(i, (path, ts, _))| (start_seq + i as i64, path.to_string_lossy().to_string(), ts))
        .collect()
}

/// Codex CLI `request_user_input_async` 的只读题文。
///
/// 只认精确工具名和 rollout 实际的字符串 arguments；整组 questions 都必须含非空字符串
/// question，否则保留原 tool-call，绝不把部分参数或选项 JSON 冒充助手正文。返回每条
/// `kind=assistant` 的消息后，现有折叠层不会把它归入过程，也不会生成可答卡。
fn codex_async_question_texts(payload: &serde_json::Value) -> Option<Vec<String>> {
    if payload.get("name").and_then(|name| name.as_str()) != Some("request_user_input_async") {
        return None;
    }
    let arguments = payload.get("arguments")?.as_str()?;
    let arguments: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let questions = arguments.get("questions")?.as_array()?;
    if questions.is_empty() {
        return None;
    }
    questions
        .iter()
        .map(|question| {
            question
                .get("question")?
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(String::from)
        })
        .collect()
}

/// Codex rollout 行 → 统一条目（纯函数；codex_entry_kind 的内容版映射）。
/// response_item 外壳：message(user/assistant)、function_call、function_call_output、
/// reasoning(summary)；session_meta / event_msg / turn_context 记账跳过。
///
/// 回合身份：同一文件内的 `turn_context` / `event_msg(task_started|item_completed)`
/// 记录携带真实 `turn_id`；应答 item 自身若有 `turn_id` 优先采用。缺失即不携带，
/// 绝不由正文或时间猜测。
fn map_codex_lines(lines: &[String]) -> Vec<SessionMessage> {
    let mut out = Vec::new();
    let mut current_turn_id: Option<String> = None;
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let tag = v.get("type").and_then(|t| t.as_str()).unwrap_or_default();
        let Some(payload) = v.get("payload") else {
            continue;
        };
        if let Some(turn_id) = codex_turn_marker(tag, payload) {
            current_turn_id = Some(turn_id.to_string());
        }
        if tag != "response_item" {
            continue;
        }
        let ts = v
            .get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(iso_to_ms);
        let turn_id = codex_item_turn_id(payload).or(current_turn_id.as_deref());
        match payload
            .get("type")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
        {
            "message" => {
                let role = payload
                    .get("role")
                    .and_then(|r| r.as_str())
                    .unwrap_or_default();
                let text =
                    join_text_parts(payload.get("content").unwrap_or(&serde_json::Value::Null));
                // user / assistant 正文（developer 等系统角色跳过）。
                // T4：assistant 侧走 [`SessionMessage::assistant_text`]——含
                // `<proposed_plan>` 标签时升格一等计划卡（剥标签 + 前导文本保留）
                if matches!(role, "user" | "assistant") && !text.trim().is_empty() {
                    if role == "assistant" {
                        let event_id = payload
                            .get("id")
                            .and_then(|x| x.as_str())
                            .map(|id| format!("codex:msg:{id}"));
                        out.extend(SessionMessage::assistant_text(text, ts).into_iter().map(
                            |message| {
                                message
                                    .with_turn_id(turn_id)
                                    .with_event_id(event_id.clone())
                            },
                        ));
                    } else {
                        out.push(SessionMessage::text(role, text, ts).with_turn_id(turn_id));
                    }
                }
            }
            "function_call" => {
                if let Some(questions) = codex_async_question_texts(payload) {
                    // 保持该工具调用在原始 assistant 阅读流中的位置与题序；不带 toolName/
                    // toolArgs，也不构造 pending，因此只是直显题文而不是可答卡或过程行。
                    out.extend(
                        questions
                            .into_iter()
                            .map(|question| SessionMessage::text("assistant", question, ts)),
                    );
                    continue;
                }
                let name = payload.get("name").and_then(|t| t.as_str());
                let args = payload
                    .get("arguments")
                    .and_then(|a| a.as_str())
                    .map(String::from);
                let event_id = payload
                    .get("call_id")
                    .and_then(|x| x.as_str())
                    .map(|id| format!("codex:call:{id}"));
                out.push(
                    SessionMessage::tool_call(tool_summary(name), ts, name.map(String::from), args)
                        .with_event_id(event_id),
                );
            }
            "custom_tool_call" => {
                // T5（手工验收修复批 D5）：apply_patch 补丁调用——从补丁**头行**提取
                // 文件变更（*** Add/Update/Delete File: <path>），args 对齐 APP 线路
                // fileChange 形态（{"changes":[{"op","path"}]}——files.rs PATH_KEYS
                // 的 "path" 键据此吸收入文件面板）。只解析头行、不碰补丁正文；旧
                // function_call+command 串「不收串内路径」防误收规则保持
                let name = payload.get("name").and_then(|t| t.as_str());
                let input = payload
                    .get("input")
                    .and_then(|i| i.as_str())
                    .unwrap_or_default();
                let mut changes: Vec<serde_json::Value> = Vec::new();
                let mut paths: Vec<String> = Vec::new();
                for line in input.lines() {
                    if let Some((op, path)) = parse_patch_header(line) {
                        paths.push(path.clone());
                        changes.push(serde_json::json!({ "op": op, "path": path }));
                    }
                }
                if !paths.is_empty() {
                    out.push(SessionMessage::tool_call(
                        format!("修改 {}", paths.join(", ")),
                        ts,
                        name.map(String::from),
                        serde_json::to_string(&changes).ok(),
                    ));
                }
            }
            "function_call_output" => {
                // output 双形态（字符串 / 对象）
                let text = match payload.get("output") {
                    Some(serde_json::Value::String(s)) => Some(s.clone()),
                    Some(v) if !v.is_null() => serde_json::to_string(v).ok(),
                    _ => None,
                }
                .unwrap_or_else(|| "工具结果".to_string());
                // T7：含计划文件引用 → 追加计划文件卡（codex 亦写 plans/x.md 形态）
                out.extend(SessionMessage::tool_result_with_plan_ref(text, ts));
            }
            "reasoning" => {
                // summary 元素双形态（实测纯字符串；亦容忍 {text} 对象）
                let text = payload
                    .get("summary")
                    .and_then(|s| s.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|i| {
                                i.as_str().map(String::from).or_else(|| {
                                    i.get("text").and_then(|t| t.as_str()).map(String::from)
                                })
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                if !text.trim().is_empty() {
                    out.push(SessionMessage::text("thinking", text, ts));
                }
            }
            _ => {}
        }
    }
    out
}

/// 同文件回合标记：`turn_context` 或 `event_msg` 的 `task_started` / `item_completed`
/// 携带的 `turn_id`。其余记录不改变当前回合（`task_complete` 之后没有本回合 item）。
fn codex_turn_marker<'a>(tag: &str, payload: &'a serde_json::Value) -> Option<&'a str> {
    match tag {
        "turn_context" => payload
            .get("turn_id")
            .and_then(|t| t.as_str())
            .filter(|t| !t.is_empty()),
        "event_msg" => match payload
            .get("type")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
        {
            "task_started" | "item_completed" => payload
                .get("turn_id")
                .and_then(|t| t.as_str())
                .filter(|t| !t.is_empty()),
            _ => None,
        },
        _ => None,
    }
}

/// 单个应答 item 自带的回合身份（合理形态皆可；字段缺失返回 None）。
fn codex_item_turn_id(payload: &serde_json::Value) -> Option<&str> {
    payload
        .get("turn_id")
        .and_then(|t| t.as_str())
        .or_else(|| {
            payload
                .pointer("/internal_chat_message_metadata_passthrough/turn_id")
                .and_then(|t| t.as_str())
        })
        .filter(|t| !t.is_empty())
}

/// 解析 apply_patch 补丁头行：`*** Add File: <path>` / `*** Update File: <path>` /
/// `*** Delete File: <path>` → (op, path)；其余行（含补丁正文 +前缀行）→ None。
/// 只认这三个前缀——T5 防误收边界（路径带空格时取 `: ` 之后整段 trim）
fn parse_patch_header(line: &str) -> Option<(&'static str, String)> {
    let line = line.trim_end();
    for (prefix, op) in [
        ("*** Add File: ", "add"),
        ("*** Update File: ", "update"),
        ("*** Delete File: ", "delete"),
    ] {
        if let Some(path) = line.strip_prefix(prefix) {
            let path = path.trim();
            if !path.is_empty() {
                return Some((op, path.to_string()));
            }
        }
    }
    None
}

/// NQ 定位器专用：从**已绑定**的 history 库读取正式正文。
///
/// 与 [`read_codex_thread_with`] 的区别：后者按 home 重新选最新版本
/// （`thread_history_N.sqlite`），会在核对后漂移；本入口只打开调用方（定位器）
/// 传入的同一个文件，绝不重新发现历史库。非 NQ 的旧 UIA 调用者语义不变。
#[allow(dead_code)]
pub(crate) fn read_codex_thread_from_history_db(
    history_db: &Path,
    session_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(history_db);
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(history_db)
        .ok_or_else(|| "codex bound thread history db 不可读".to_string())?;
    read_codex_thread_rows(&conn, session_id, limit)
}

/// NQ 定位器专用：在**已验证绑定**的 history 连接上读取正式正文。
///
/// 直接复用 [`read_codex_thread_rows`]，绝不再按路径打开 DB：调用方持有钉句柄
/// 与已打开的只读连接，校验与查询消费同一对象。
#[cfg(any(windows, target_os = "macos"))]
#[allow(dead_code)]
pub(crate) fn read_codex_thread_rows_bound(
    conn: &rusqlite::Connection,
    session_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    read_codex_thread_rows(conn, session_id, limit)
}

/// NQ Task 1：把**读者子进程**产出的正文页恢复成既有 [`MessagesPage`] 形状。
///
/// 读者侧已按 R6 §4 的行窗/预算产出条目（`seq`/`role`/`kind`/… 与
/// [`SessionMessage`] 同构），父端只做形状恢复：
/// - 逐字段映射到既有 `SessionMessage` / `SessionMessageBlock` / `SessionMedia`；
/// - `codex_saved_source = Some(ThreadHistory)`（NQ SQLite 页的来源标识，
///   **不**落通用 `message_source` 或 CLI）；
/// - `cwd` / `older_before` / `dsh_model_summary` 一律不填（NQ SQLite 页没有
///   这三项的权威来源，绝不借旧读链补齐）。
///
/// 父端**不重排、不裁剪**正文：读者已经按原文件序与 limit 裁好；这里只保留
/// `seq` 的既有约定（父端重排 seq 以对齐既有 `finalize` 口径）。
///
/// 门控与原生队列家族一致：读者 DTO 只在该家族编入时存在（普通 Windows
/// debug/release、非 Windows 不编入）。
#[cfg(all(
    any(windows, target_os = "macos"),
    any(
        feature = "codex-native-queue-core",
        all(
            debug_assertions,
            any(
                feature = "native-queue-phase1-candidate",
                feature = "native-queue-reader-tests",
                feature = "native-queue-e2e",
                feature = "windows-codex-dev-scope",
                test
            )
        )
    )
))]
pub(crate) fn messages_page_from_reader(
    page: crate::remote::codex_native_queue_reader::protocol::MessagesPage,
) -> MessagesPage {
    use crate::remote::codex_native_queue_reader::protocol as reader_protocol;
    let messages = page
        .messages
        .into_iter()
        .map(|message| SessionMessage {
            seq: message.seq,
            role: message.role,
            kind: message.kind,
            content: message.content,
            ts: message.ts,
            event_id: None,
            tool_name: message.tool_name,
            tool_args: message.tool_args,
            collapsed: message.collapsed,
            media: message
                .media
                .into_iter()
                .map(|media| SessionMedia {
                    ref_id: media.ref_id,
                    kind: match media.kind {
                        reader_protocol::SessionMediaKind::Image => MediaKind::Image,
                        reader_protocol::SessionMediaKind::File => MediaKind::File,
                    },
                    name: media.name,
                    unavailable: media.unavailable,
                    present_path: None,
                })
                .collect(),
            blocks: message
                .blocks
                .into_iter()
                .map(|block| match block {
                    reader_protocol::SessionMessageBlock::Text { text } => {
                        SessionMessageBlock::Text { text }
                    }
                    reader_protocol::SessionMessageBlock::Media { ref_id } => {
                        SessionMessageBlock::Media { ref_id }
                    }
                    reader_protocol::SessionMessageBlock::Turn { turn_id } => {
                        SessionMessageBlock::Turn { turn_id }
                    }
                })
                .collect(),
        })
        .collect();
    let pending_cards = page
        .pending_cards
        .into_iter()
        .map(|card| PendingCardSnapshot {
            id: card.id,
            source: card.source,
            kind: match card.kind {
                reader_protocol::PendingCardKind::Question => PendingCardKind::Question,
                reader_protocol::PendingCardKind::Plan => PendingCardKind::Plan,
                reader_protocol::PendingCardKind::ApprovalNotice => PendingCardKind::ApprovalNotice,
            },
            prompt: card.prompt,
            options: card
                .options
                .into_iter()
                .map(|opt| PendingCardOption {
                    label: opt.label,
                    description: opt.description,
                })
                .collect(),
            allows_free_input: card.allows_free_input,
        })
        .collect();
    MessagesPage {
        messages,
        truncated: page.truncated,
        cwd: None,
        older_before: None,
        codex_saved_source: Some(CodexSavedSource::ThreadHistory),
        dsh_model_summary: None,
        pending_cards,
    }
}

/// Codex APP 线路：thread_history_*.sqlite 的 thread_items（codex_thread_parser
/// 的表/列实测布局；item_type ∈ userMessage/agentMessage/commandExecution/
/// reasoning/fileChange/imageView/plan）
pub(crate) fn read_codex_thread_with(
    home: &Path,
    session_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    use crate::monitor::codex_thread_parser::CodexThreadRoots;
    let roots = CodexThreadRoots::from_home(home);
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(&roots.history_db)
        .ok_or_else(|| "codex thread history db 不可读".to_string())?;
    read_codex_thread_rows(&conn, session_id, limit)
}

fn read_codex_thread_rows(
    conn: &rusqlite::Connection,
    session_id: &str,
    limit: usize,
) -> Result<MessagesPage, String> {
    let sql = format!(
        "SELECT turn_id, item_type, item_json, created_at_ms FROM thread_items \
         WHERE thread_id = ?1 ORDER BY rollout_ordinal DESC LIMIT {}",
        line_budget(limit)
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Err("CONTENT_CODEX_THREAD_ITEMS_FAIL: codex thread_items 表不可查".to_string());
    };
    let rows = stmt.query_map([session_id], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<i64>>(3)?,
        ))
    });
    let Ok(rows) = rows else {
        return Err(format!(
            "CONTENT_CODEX_THREAD_MISSING: codex thread 未命中: {session_id}"
        ));
    };
    type ThreadItemRow = (Option<String>, String, String, Option<i64>);
    let (mut items, raw_truncated): (Vec<ThreadItemRow>, bool) =
        collect_sql_page(rows, false, line_budget(limit))?;
    if items.is_empty() {
        return Err(format!(
            "CONTENT_CODEX_THREAD_MISSING: codex thread 未命中: {session_id}"
        ));
    }
    items.reverse(); // 「最新在前」→ 文件序
    let mut out = Vec::new();
    for (turn_id, item_type, item_json, ts) in &items {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(item_json) else {
            continue;
        };
        match item_type.as_str() {
            "userMessage" => {
                let text = join_text_parts(v.get("content").unwrap_or(&serde_json::Value::Null));
                if !text.trim().is_empty() {
                    out.push(
                        SessionMessage::text("user", text, *ts).with_turn_id(turn_id.as_deref()),
                    );
                }
            }
            "agentMessage" => {
                let t = v.get("text").and_then(|t| t.as_str()).unwrap_or_default();
                if !t.trim().is_empty() {
                    out.push(
                        SessionMessage::text("assistant", t, *ts).with_turn_id(turn_id.as_deref()),
                    );
                }
            }
            "commandExecution" => {
                let cmd = v
                    .get("command")
                    .and_then(|t| t.as_str())
                    .unwrap_or_default();
                let args = serde_json::json!({ "command": cmd }).to_string();
                out.push(SessionMessage::tool_call(
                    if cmd.is_empty() {
                        "工具调用".to_string()
                    } else {
                        cmd.to_string()
                    },
                    *ts,
                    Some("exec".to_string()),
                    Some(args),
                ));
            }
            "reasoning" => {
                let text = v
                    .get("summary")
                    .and_then(|s| s.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|i| {
                                i.as_str().map(String::from).or_else(|| {
                                    i.get("text").and_then(|t| t.as_str()).map(String::from)
                                })
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                if !text.trim().is_empty() {
                    out.push(SessionMessage::text("thinking", text, *ts));
                }
            }
            "fileChange" => {
                let paths: Vec<String> = v
                    .get("changes")
                    .and_then(|c| c.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|c| c.get("path").and_then(|p| p.as_str()))
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                if !paths.is_empty() {
                    let args =
                        serde_json::to_string(&v.get("changes").cloned().unwrap_or_default()).ok();
                    out.push(SessionMessage::tool_call(
                        format!("修改 {}", paths.join(", ")),
                        *ts,
                        Some("file".to_string()),
                        args,
                    ));
                }
            }
            // imageView / plan / 未知类型 → 跳过（codex_thread_parser 记账同口径）
            _ => {}
        }
    }
    // 原始 SQL 行填满查询上限时，展示页亦须报告候选集可能不完整。
    let mut saved = page(out, limit, raw_truncated);
    saved.codex_saved_source = Some(CodexSavedSource::ThreadHistory);
    Ok(saved)
}

// ============================================================
// Kimi：session_index.jsonl 定位 + agents/main/wire.jsonl 事件流
// ============================================================

fn read_kimi_messages_with(
    home: &Path,
    env_home: Option<&str>,
    session_id: &str,
    limit: usize,
    // 严格/展示共用同一安全路径（无跟链读取失败一律拒绝），故 strict 不再
    // 改变 kimi 行为；保留形参以维持调用方签名与调用点一致。
    _strict: bool,
) -> Result<MessagesPage, String> {
    use crate::monitor::kimi_parser::{
        parse_session_index, resolve_data_root, resolve_session_dir,
    };
    // 数据根（fix round 1 Minor①）：KIMI_CODE_HOME env 值以**参数**传入
    // resolve_data_root（双参注入，kimi_parser 自用同款），生产薄壳读 env、
    // 测试传 None——内容层自身不读真实进程 env，与并行 env 测试无互斥交集
    let Some(root) = resolve_data_root(env_home, home) else {
        return Err("CONTENT_KIMI_ROOT_MISSING: kimi 数据根不存在".to_string());
    };
    let Some(entry) = parse_session_index(&root)
        .into_iter()
        .find(|e| e.session_id == session_id)
    else {
        return Err(format!(
            "CONTENT_KIMI_NOT_INDEXED: kimi 会话不在索引中: {session_id}"
        ));
    };
    let session_dir = resolve_session_dir(&root, &entry.session_dir);
    // 信任边界（stat_index_entry 同款）：sessionDir 必须落在 sessions 根之下
    if !session_dir.starts_with(&root.sessions) {
        return Err(format!(
            "CONTENT_KIMI_SESSIONDIR_ESCAPE: kimi sessionDir 越界: {session_id}"
        ));
    }
    let wire = session_dir.join("agents").join("main").join("wire.jsonl");
    // Bug 1：字节窗随 limit 放大，头部截断经 truncated 上报（kimi 实测 854KB 胖
    // 会话头部 39.5% 被旧 512KB 恒定窗切掉）。
    // **审批展示/签令牌同源安全**（P1）：本函数同时供养 GET 审批卡正文与
    // POST resolve_plan_binding（计划文件哈希/令牌），因此与问答证据路径一样
    // 必须逐级无跟链打开，并核对原生会话身份——否则 A 的 wire 指向 B 日志时，
    // B 的计划正文会被当作 A 的计划展示并为 A 签令牌。
    let (lines, truncated) = read_kimi_wire_nofollow(&root.sessions, &wire, limit)?;
    // 三方判定（P1）：Mismatch = 明确不一致 → 拒绝；Match = 事件流携带且全部
    // 等于目标 sid → 可签计划令牌；Absent = 事件流未携带身份字段 → 只读降级
    // （目录归属+无跟链只能证明「位置」，不能证明「身份」）。
    let identity = kimi_wire_identity(&lines, session_id);
    if identity == KimiWireIdentity::Mismatch {
        return Err(format!(
            "CONTENT_KIMI_WIRE_IDENTITY_MISMATCH: kimi wire 会话身份不符: {session_id}"
        ));
    }
    if lines.is_empty() {
        return Err(format!(
            "CONTENT_KIMI_WIRE_UNREADABLE: kimi wire.jsonl 不可读: {session_id}"
        ));
    }
    // **事件级身份正证**（P1）：计划审批令牌只允许绑定「自带匹配 sessionId 的
    // 那个原生 interaction.request」。页面级 Match 不够——某一处匹配的 id 不能
    // 为另一条无 id 的事件借证（跨事件借证）。因此逐行过滤：plan_review 审批
    // 事件的 `request.sessionId` 缺失/不符 → 该行不参与映射（正文卡与令牌来源
    // 一并消失 = 只读降级）。
    // 保留无身份审批事件作为边界，防止前一条 Write 计划文件卡被当作当前审批；
    // 后续新回合仍可正常展示和审批，历史事件不会使整页永久不可读。
    let gated: Vec<String> = lines
        .into_iter()
        .map(|line| {
            if kimi_plan_event_identity_ok(&line, session_id) {
                line
            } else {
                serde_json::json!({"type":"context.append_loop_event", "event":{
                    "type":"tool.result", "toolCallId":"unverified-plan-session", "result":{"output":"CONTENT_KIMI_WIRE_IDENTITY_MISMATCH: 计划审批身份未能核验"}
                }})
                .to_string()
            }
        })
        .collect();
    let msgs = map_kimi_lines(&gated);
    Ok(page(msgs, limit, truncated))
}

/// skill 装载注入标记（Bug 3，M3 验收）：kimi CLI 把 skill 装载全文写成
/// turn.steer 与 append_message(role=user) 两条 user 载荷（真实 wire 取证，内容
/// 全等）——映射前按标记跳过，对齐 claude 跳 isMeta / dsh 过滤 source.kind 注入
/// 的先例。真实用户输入不含此标记不受影响；短 tool.result（loaded inline）留在
/// 折叠块，无信息损失
fn is_kimi_skill_injection(text: &str) -> bool {
    text.contains("Skill tool loaded instructions for this request.")
        || text.contains("<skill-loaded ")
}

/// Kimi wire.jsonl 行 → 统一条目（纯函数；entry_text/entry_status 的内容版映射）。
/// 流式 content.part 事件会碎片化 → 连续同 kind 文本行合并为一条（tool 行为边界）；
/// turn.prompt 与 append_message(user) 是同一输入的两次落笔（实机取证）→ 连续全等去重
pub(crate) fn map_kimi_lines(lines: &[String]) -> Vec<SessionMessage> {
    let mut out: Vec<SessionMessage> = Vec::new();
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let etype = v.get("type").and_then(|t| t.as_str()).unwrap_or_default();
        let ts = v.get("time").and_then(|t| t.as_i64());
        match etype {
            // 用户输入（turn 级事件，input[]: [{type:"text",text}]
            "turn.prompt" | "turn.steer" => {
                let text = v
                    .get("input")
                    .and_then(|i| i.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                if !text.trim().is_empty() && !is_kimi_skill_injection(&text) {
                    push_kimi(&mut out, SessionMessage::text("user", text, ts));
                }
            }
            "context.append_message" => {
                let msg = v.get("message");
                let role = msg
                    .and_then(|m| m.get("role"))
                    .and_then(|r| r.as_str())
                    .unwrap_or_default();
                let text = msg
                    .map(|m| join_text_parts(m.get("content").unwrap_or(&serde_json::Value::Null)))
                    .unwrap_or_default();
                // 注入过滤只作用于 user 侧（assistant 正文是模型输出，不做标记过滤）
                let injected = role == "user" && is_kimi_skill_injection(&text);
                if !text.trim().is_empty() && !injected {
                    let kind = if role == "user" { "user" } else { "assistant" };
                    push_kimi(&mut out, SessionMessage::text(kind, text, ts));
                }
            }
            "context.append_loop_event" => {
                let Some(event) = v.get("event") else {
                    continue;
                };
                match event
                    .get("type")
                    .and_then(|t| t.as_str())
                    .unwrap_or_default()
                {
                    "content.part" => {
                        let Some(part) = event.get("part") else {
                            continue;
                        };
                        match part
                            .get("type")
                            .and_then(|t| t.as_str())
                            .unwrap_or_default()
                        {
                            "text" => {
                                let t = part
                                    .get("text")
                                    .and_then(|t| t.as_str())
                                    .unwrap_or_default();
                                if !t.trim().is_empty() {
                                    push_kimi(&mut out, SessionMessage::text("assistant", t, ts));
                                }
                            }
                            "think" => {
                                // 实测 think 块的字段名是 think（非 text）
                                let t = part
                                    .get("think")
                                    .and_then(|t| t.as_str())
                                    .unwrap_or_default();
                                if !t.trim().is_empty() {
                                    push_kimi(&mut out, SessionMessage::text("thinking", t, ts));
                                }
                            }
                            _ => {}
                        }
                    }
                    "tool.call" => {
                        let name = event.get("name").and_then(|t| t.as_str());
                        // 实测 args 是对象（非 JSON 字符串）→ 序列化
                        let args = match event.get("args") {
                            Some(v) if !v.is_null() => serde_json::to_string(v).ok(),
                            _ => None,
                        };
                        let event_id = event
                            .get("toolCallId")
                            .and_then(|x| x.as_str())
                            .map(|id| format!("kimi:tool_call:{id}"));
                        out.push(
                            SessionMessage::tool_call(
                                tool_summary(name),
                                ts,
                                name.map(String::from),
                                args,
                            )
                            .with_event_id(event_id),
                        );
                    }
                    "tool.result" => {
                        // 实测 result 是对象：{"output": "..."}
                        let text = event
                            .pointer("/result/output")
                            .and_then(|o| o.as_str())
                            .map(String::from)
                            .or_else(|| match event.get("result") {
                                Some(s @ serde_json::Value::String(_)) => {
                                    s.as_str().map(String::from)
                                }
                                Some(v) if !v.is_null() => serde_json::to_string(v).ok(),
                                _ => None,
                            })
                            .unwrap_or_else(|| "工具结果".to_string());
                        // T7：含计划文件引用 → 追加计划文件卡（kimi 计划是一等文件，
                        // 消息流只有 "Wrote N bytes to …/plans/x.md" 一行——图1 诉求）
                        let event_id = event
                            .get("toolCallId")
                            .and_then(|x| x.as_str())
                            .map(|id| format!("kimi:tool_result:{id}"));
                        out.extend(SessionMessage::tool_result_with_plan_ref_event(
                            text, ts, event_id,
                        ));
                    }
                    _ => {} // step.begin/end 等边界 → 跳过
                }
            }
            // ===== 丁T2：kimi 计划审批（`interaction.request`）→ 计划双卡 =====
            //
            // 根因（问题 3 的正文半）：`interaction.*` 原在本 `_ =>` 分支整类跳过，
            // 于是 kimi 的计划**正文**（wire 的 `request.display.plan` 内联全文）从未
            // 进入消息流——终端里看得见、手机上看不见，违反裁1「计划不得以未渲染形态
            // 留在消息流里」。
            //
            // 数据形态（本机 wire 实录，`wd_proj-ki1_89e8318bc1ff`）：
            // ```json
            // {"type":"interaction.request","kind":"approval",
            //  "request":{"toolName":"ExitPlanMode","action":"Presenting plan and exiting plan mode",
            //   "display":{"kind":"plan_review","plan":"# Plan: …","path":"…/agents/main/plans/x.md"}}}
            // ```
            // `display.kind` 实测取值族：plan_review / file_io / command（另见 agent_call /
            // skill_call / todo_list / url_fetch / goal_start）——**只有 plan_review 是计划**
            // （file_io 的 path 是普通业务文件，拿它当计划文件会误出卡）。
            //
            // 产出（裁1 计划双卡矩阵：kimi 正文来源=**文件**，但 wire 已内联全文，
            // 故直接吃内联正文、无需读盘；文件卡给出可预览路径）：
            // - `display.plan` 非空白 → `kind="plan"`（正文卡，markdown 原文）；
            // - `display.path` 非空白 → **追加** `kind="plan-file"`（文件卡，前端「查看
            //   计划」按钮走既有文件预览。下方
            //   agents/main/plans）；
            // - 两者皆缺 → 零产出（不产空卡，§2.8 兜底）。
            "interaction.request" => {
                if let Some((plan, path)) = kimi_plan_review_parts(&v) {
                    let event_id = v
                        .get("id")
                        .and_then(|x| x.as_str())
                        .or_else(|| v.pointer("/request/id").and_then(|x| x.as_str()))
                        .map(|id| format!("kimi:req:{id}"));
                    out.extend(kimi_plan_cards(
                        plan.as_deref(),
                        path.as_deref(),
                        ts,
                        event_id,
                    ));
                }
            }
            // metadata / config.update / usage.record / turn.ended / interaction.resolved
            // 等跳过
            _ => {}
        }
    }
    out
}

/// 从 kimi `interaction.request` 行里抽计划双卡的原料（纯函数；**只认计划审批形态**）。
///
/// 判据（实测形态，勿凭想象扩面）：`kind == "approval"` ∧
/// `request.display.kind == "plan_review"`。命中后取 `display.plan`（内联正文）与
/// `display.path`（落盘路径）两个**可缺省**字段（各自 trim 后非空才算在场）。
///
/// 非计划审批（file_io / command）与问答（kind=question）一律 None——file_io 的
/// `path` 是业务文件，收它会让普通 Write 审批也冒出「计划文件卡」（误报）。
fn kimi_plan_review_parts(v: &serde_json::Value) -> Option<(Option<String>, Option<String>)> {
    if v.get("kind").and_then(|k| k.as_str()) != Some("approval") {
        return None;
    }
    let display = v.pointer("/request/display")?;
    if display.get("kind").and_then(|k| k.as_str()) != Some("plan_review") {
        return None;
    }
    // 在场判据用 trim（空白不算正文），但**下发原文不 trim**——与
    // [`SessionMessage::tool_call`] 的 claude 升格口径逐字一致（那边也是
    // trim 判空、原样下发），两家的正文卡内容口径不得漂移
    let raw = |key: &str| -> Option<String> {
        display
            .get(key)
            .and_then(|x| x.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
    };
    Some((raw("plan"), raw("path")))
}

/// 计划双卡构造（裁1「能上就都上」）：正文卡（`kind="plan"`，markdown 原文）在前、
/// 文件卡（`kind="plan-file"`，路径）在后；任一侧缺失则只出另一侧，两者皆缺零产出。
///
/// 与 claude/codex 的升格口径一致（content=计划原文、role=assistant、collapsed=false
/// ——一等卡默认展开），故前端渲染分支零新增（`SessionDetail.tsx` 的 plan / plan-file
/// 两个 case 直接接住）。
fn kimi_plan_cards(
    plan: Option<&str>,
    path: Option<&str>,
    ts: Option<i64>,
    event_id: Option<String>,
) -> Vec<SessionMessage> {
    let mut out = Vec::with_capacity(2);
    if let Some(plan) = plan {
        out.push(
            SessionMessage::plan_card("plan", plan.to_string(), ts, None)
                .with_event_id(event_id.clone()),
        );
    }
    if let Some(path) = path {
        out.push(
            SessionMessage::plan_card("plan-file", path.to_string(), ts, None)
                .with_event_id(event_id),
        );
    }
    out
}

/// Kimi 追加条目（连续合并 + 全等去重）：
/// - 与上一条同为文本类且同 kind → content 以换行拼接（流式碎片合并）；
/// - 与上一条全等（role+kind+content）→ 丢弃（turn.prompt 与 append_message 双写）。
/// - tool-call / tool-result 恒独立成条（天然是边界）
///
/// 合并只作用于 assistant / thinking（流式碎片）；两条不同内容的 user 消息是两次
/// 独立输入，保持独立条目
fn push_kimi(out: &mut Vec<SessionMessage>, msg: SessionMessage) {
    if let Some(last) = out.last_mut() {
        if last.kind == msg.kind && msg.tool_name.is_none() && last.tool_name.is_none() {
            if last.content == msg.content {
                return; // 全等去重（双写）
            }
            // 流式碎片合并仅限 agent 侧连续正文/思考；user 不合并（两次输入是两条）
            if matches!(msg.kind.as_str(), "assistant" | "thinking") {
                last.content.push('\n');
                last.content.push_str(&msg.content);
                return;
            }
        }
    }
    out.push(msg);
}

// ============================================================
// WorkBuddy：~/.workbuddy/projects/*/<sessionId>.jsonl（OpenAI 风格）
// ============================================================

fn read_workbuddy_messages_with(
    home: &Path,
    session_id: &str,
    limit: usize,
    strict: bool,
) -> Result<MessagesPage, String> {
    let path = find_jsonl_in_projects(home, ".workbuddy", session_id)?;
    // Bug 1：字节窗随 limit 放大，头部截断经 truncated 上报
    let (lines, truncated) =
        read_jsonl_lines(&path, line_budget(limit), byte_budget(limit), strict)?;
    Ok(page(map_workbuddy_lines(&lines), limit, truncated))
}

/// WorkBuddy JSONL 行 → 统一条目（纯函数；workbuddy_entry_kind 的内容版映射）。
/// message(user/assistant) 正文；function_call → tool-call；function_call_result →
/// tool-result；reasoning / file-history-snapshot 等记账行跳过
fn map_workbuddy_lines(lines: &[String]) -> Vec<SessionMessage> {
    let mut out = Vec::new();
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let vtype = v.get("type").and_then(|t| t.as_str()).unwrap_or_default();
        let ts = v
            .get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(iso_to_ms);
        match vtype {
            "message" => {
                let role = v.get("role").and_then(|r| r.as_str()).unwrap_or_default();
                // content 双形态（数组 text 块为主，实测；字符串防御兼容）
                let text = match v.get("content") {
                    Some(c @ serde_json::Value::Array(_)) => join_text_parts(c),
                    Some(serde_json::Value::String(s)) => s.clone(),
                    _ => String::new(),
                };
                if !text.trim().is_empty() {
                    let kind = if role == "user" { "user" } else { "assistant" };
                    out.push(SessionMessage::text(kind, text, ts));
                }
            }
            "function_call" => {
                let name = v.get("name").and_then(|t| t.as_str());
                let args = v
                    .get("arguments")
                    .and_then(|a| a.as_str())
                    .map(String::from);
                out.push(SessionMessage::tool_call(
                    tool_summary(name),
                    ts,
                    name.map(String::from),
                    args,
                ));
            }
            "function_call_result" => {
                let text = match v.get("output") {
                    Some(serde_json::Value::String(s)) => Some(s.clone()),
                    Some(c @ serde_json::Value::Array(_)) => Some(join_text_parts(c)),
                    Some(vv) if !vv.is_null() => serde_json::to_string(vv).ok(),
                    _ => None,
                }
                .unwrap_or_else(|| "工具结果".to_string());
                // T7：含计划文件引用 → 追加计划文件卡（形态判据跨工具）
                out.extend(SessionMessage::tool_result_with_plan_ref(text, ts));
            }
            _ => {}
        }
    }
    out
}

// ============================================================
// OpenCode：~/.local/share/opencode/opencode.db（message + part 表）
// ============================================================

/// opencode 问答类部件的**终态**判定（丁T1 复评 F-3，纯函数可测）：
/// `type=="tool"` 且（`tool=="question"` ∨ `state.input` 满足 T3 问答形态）且
/// `state.status ∈ {"completed","error"}` → true（已答/被拒，销卡信号该补）。
///
/// 与 `monitor::opencode_parser::pending_question_part` 同口径的**互补面**：那边判
/// 「待决」（pending/running 且无 answers → 红灯），这边判「终态」（该补 tool-result
/// 让问答卡销掉）。两处判据必须同源同形——否则会出现「状态链说已答、端点说还在问」
/// 的自相矛盾（F-3 的根因教训）。复评 F-4 后形态分支统一收窄到 T3 口径
/// （`questions[]` 非空 + 元素含 question + options[] 非空 + 每项含 label）。
fn is_answered_question_part(part: &serde_json::Value) -> bool {
    if part.get("type").and_then(|t| t.as_str()) != Some("tool") {
        return false;
    }
    let state = part.get("state").unwrap_or(&serde_json::Value::Null);
    // 工具名双键（适配批评审 I1 同根因）：v1 键 `tool` / v2 content 元素键 `name`
    // （D0-1）——同函数上方的 tool_call 名字提取已双键，这里对齐，否则 v2 下
    // 非标形态问答永不销卡（F-3 回归）
    let tool_name = part
        .get("name")
        .and_then(|t| t.as_str())
        .or_else(|| part.get("tool").and_then(|t| t.as_str()));
    let by_name = tool_name == Some("question");
    let by_shape = state
        .pointer("/input/questions")
        .and_then(|q| q.as_array())
        .map(|arr| {
            !arr.is_empty()
                && arr.iter().all(|q| {
                    q.get("question").and_then(|x| x.as_str()).is_some()
                        && q.get("options")
                            .and_then(|o| o.as_array())
                            .map(|opts| {
                                !opts.is_empty()
                                    && opts
                                        .iter()
                                        .all(|o| o.get("label").and_then(|l| l.as_str()).is_some())
                            })
                            .unwrap_or(false)
                })
        })
        .unwrap_or(false);
    if !(by_name || by_shape) {
        return false;
    }
    matches!(
        state.get("status").and_then(|s| s.as_str()),
        Some("completed") | Some("error")
    )
}

fn read_opencode_messages_with(
    home: &Path,
    session_id: &str,
    limit: usize,
    strict: bool,
) -> Result<MessagesPage, String> {
    let db = home
        .join(".local")
        .join("share")
        .join("opencode")
        .join("opencode.db");
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(&db)
        .ok_or_else(|| "opencode.db 不可读".to_string())?;
    // schema 分派（D1 定案 §D0-4）：2.x 会话/消息表改名 session_v2/session_message
    // 且 part 内联进 data.content[]；`session`/`message`/`part` 三表冻结（新消息只进
    // v2 表）。查旧表会读到迁移前的快照 → 新会话「不存在」/新消息读不到（create 物化
    // stamp 命不中即此）。表不存在则走 1.x 旧路径（零回归）。判据单点 =
    // monitor::opencode_parser::Schema::detect（评审 P2 收口：parser/content 双实现
    // 漂移会让状态与内容走不同 schema）
    if crate::monitor::opencode_parser::schema_is_v2(&conn) {
        return read_opencode_messages_v2(&conn, session_id, limit, strict);
    }
    let sql = format!(
        "SELECT id, data, time_created FROM message WHERE session_id = ?1 \
         ORDER BY time_created DESC LIMIT {limit}"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Err("CONTENT_OPENCODE_MESSAGE_TABLE_FAIL: opencode message 表不可查".to_string());
    };
    let rows = stmt.query_map([session_id], |row| {
        Ok((
            sqlite_text(row, 0)?,
            sqlite_text(row, 1)?,
            row.get::<_, Option<i64>>(2)?,
        ))
    });
    let Ok(rows) = rows else {
        return Err(format!(
            "CONTENT_OPENCODE_QUERY_FAIL: opencode 查询失败: {session_id}"
        ));
    };
    let (mut messages, raw_truncated): (Vec<(String, String, Option<i64>)>, bool) =
        collect_sql_page(rows, strict, limit)?;
    if messages.is_empty() {
        return Err(format!(
            "CONTENT_OPENCODE_SESSION_MISSING: opencode 会话不存在: {session_id}"
        ));
    }
    // 原始 SQL 满 LIMIT 时，展示与确认页都必须声明截断。
    messages.reverse(); // 文件序
    let mut out = Vec::new();
    for (id, data, ts) in &messages {
        let Some(mv) = parse_sql_json(data, strict)? else {
            continue;
        };
        let role = mv.get("role").and_then(|r| r.as_str()).unwrap_or_default();
        if role != "user" && role != "assistant" {
            continue;
        }
        // parts 按消息读取（opencode_parser get_message_text 同款：time_created ASC）
        let Ok(mut pstmt) =
            conn.prepare("SELECT data FROM part WHERE message_id = ?1 ORDER BY time_created ASC")
        else {
            continue;
        };
        let prows = pstmt.query_map([id], |row| sqlite_text(row, 0));
        let Ok(prows) = prows else { continue };
        for pdata in collect_sql_rows(prows, strict)? {
            let Some(pv) = parse_sql_json(&pdata, strict)? else {
                continue;
            };
            match pv.get("type").and_then(|t| t.as_str()).unwrap_or_default() {
                "text" => {
                    let t = pv.get("text").and_then(|t| t.as_str()).unwrap_or_default();
                    if !t.trim().is_empty() {
                        out.push(SessionMessage::text(
                            if role == "user" { "user" } else { "assistant" },
                            t,
                            *ts,
                        ));
                    }
                }
                "reasoning" => {
                    let t = pv.get("text").and_then(|t| t.as_str()).unwrap_or_default();
                    if !t.trim().is_empty() {
                        out.push(SessionMessage::text("thinking", t, *ts));
                    }
                }
                "tool" => {
                    // 实测形态未定（本机库无 tool part 样本）——多字段名防御取值
                    let name = pv
                        .get("tool")
                        .and_then(|t| t.as_str())
                        .or_else(|| pv.get("name").and_then(|t| t.as_str()));
                    let args = pv
                        .pointer("/state/input")
                        .filter(|v| !v.is_null())
                        .and_then(|v| serde_json::to_string(v).ok());
                    let event_id = pv
                        .get("id")
                        .and_then(|x| x.as_str())
                        .or_else(|| pv.get("callID").and_then(|x| x.as_str()))
                        .map(|id| format!("opencode:part:{id}"));
                    out.push(
                        SessionMessage::tool_call(
                            tool_summary(name),
                            *ts,
                            name.map(String::from),
                            args,
                        )
                        .with_event_id(event_id),
                    );
                    // ===== 丁T1 复评 F-3：问答类部件的**销卡信号** =====
                    //
                    // 根因：本 reader 的 tool 分支**只产 tool-call、不产 tool-result**
                    // （其他 reader 都产：codex L1231 / claude / kimi 同款），而问答端点
                    // `question_scan_sync` 的销卡判据是「该 tool-call 之后**存在**
                    // tool-result」——对 opencode 该条件**恒假**，于是已答完的 opencode
                    // 问题仍判 available=true，问答卡永不消失（违反 T1 验收「回答后
                    // 回落 / 正常运行零误报」）。
                    //
                    // **只对问答类部件补**（`tool=="question"` ∨ `state.input` 含非空
                    // `questions[]` 形态——与 monitor::opencode_parser::pending_question_part
                    // 同口径），且只在**终态**（`state.status ∈ {completed, error}`）补：
                    // - 不动其它工具（bash/read/write/…）：它们的 tool-result 缺失是既有
                    //   形态，补上会改变消息流的渲染与 T7 计划文件引用链（超出本任务面）；
                    // - 待决期间（pending/running）**不补**：否则问答卡会在待决窗口内被
                    //   自己误销（这正是 F-3 测试要锁的反面）。
                    // 内容取 `state.output`（缺失给兜底文案）——问答端点的销卡判据只看
                    // 「存在一条 tool-result」，不解析其内容。
                    if is_answered_question_part(&pv) {
                        let text = pv
                            .pointer("/state/output")
                            .map(|o| match o {
                                serde_json::Value::String(s) => s.clone(),
                                v if !v.is_null() => serde_json::to_string(v).unwrap_or_default(),
                                _ => String::new(),
                            })
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| "问题已作答".to_string());
                        out.push(SessionMessage::text("tool-result", text, *ts));
                    }
                }
                // step-start / patch / file / 未知 → 跳过
                _ => {}
            }
        }
    }
    // 原始 SQL 满 LIMIT 时，展示与确认页均标记截断。
    Ok(page(out, limit, raw_truncated))
}

/// 2.x（`session_v2`/`session_message`）消息读取（D1 定案 §D0-1）。
///
/// 与 1.x 路径的形态差异：
/// - 角色来自 `session_message.type` 列（1.x 是 `message.data.role`）；
/// - 内容内联在 `data.content[]`（1.x 分 `part` 表）；元素 type = text/reasoning/tool，
///   **工具名键为 `name`**（1.x 是 `tool`，本函数两键兼容取值）；
/// - `idle`/`system`/`synthetic` 类型消息**无对话内容**，跳过（与 1.x 的
///   role 过滤同效）。
///
/// 产出的 SessionMessage 种类与 1.x 路径逐一同形（text/thinking/tool_call/
/// tool-result）——尤其**问答类 tool 的销卡 tool-result 必须继续产出**（丁T1 复评
/// F-3 根因：该 reader 不产 tool-result 时已答的 opencode 问答卡永不消失）。
/// 读取 OpenCode v2.6.6 `session_part` 拆分表，归一化为与内联 `data.content[]` 同形的 JSON 对象。
/// `strict == true` 时任何 SQL / JSON / 非对象错误立即返回 `Err`（供待答证据和严格读取 fail-closed）。
fn load_v2_session_parts(
    conn: &rusqlite::Connection,
    session_id: &str,
    message_id: &str,
    strict: bool,
) -> Result<Vec<serde_json::Value>, String> {
    let mut stmt = match conn.prepare(
        "SELECT type, call_id, data, session_id FROM session_part WHERE message_id = ?1 ORDER BY ordinal ASC",
    ) {
        Ok(s) => s,
        Err(e) if strict => {
            return Err(format!("CONTENT_READ_FAILED: session_part 表不可查: {e}"));
        }
        Err(_) => return Ok(Vec::new()),
    };
    let rows = match stmt.query_map([message_id], |row| {
        Ok((
            sqlite_opt_text(row, 0)?,
            sqlite_opt_text(row, 1)?,
            sqlite_text(row, 2)?,
            sqlite_text(row, 3)?,
        ))
    }) {
        Ok(r) => r,
        Err(e) if strict => {
            return Err(format!("CONTENT_READ_FAILED: session_part 查询失败: {e}"));
        }
        Err(_) => return Ok(Vec::new()),
    };
    let mut parts = Vec::new();
    for (ptype, call_id, data, owner) in collect_sql_rows(rows, strict)? {
        if owner != session_id {
            if strict {
                return Err("CONTENT_READ_FAILED: session_part 会话身份冲突".to_string());
            }
            continue;
        }
        let Some(mut value) = parse_sql_json(&data, strict)? else {
            continue;
        };
        let Some(obj) = value.as_object_mut() else {
            if strict {
                return Err("CONTENT_READ_FAILED: session_part.data 不是 JSON 对象".to_string());
            }
            continue;
        };
        // data 缺省或为 null 时用表列 type 补全
        if obj.get("type").is_none_or(serde_json::Value::is_null) {
            if let Some(t) = ptype.filter(|s| !s.is_empty()) {
                obj.insert("type".to_string(), serde_json::Value::String(t));
            }
        }
        // callID 与 id 均缺省或为空时用表列 call_id 补全
        let has_call_id = obj
            .get("callID")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty());
        let has_id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty());
        if !has_call_id && !has_id {
            if let Some(cid) = call_id.filter(|s| !s.is_empty()) {
                // 清理 null 或空字符串的 id/callID，防止下游读取时遮蔽回填的 callID
                if obj
                    .get("id")
                    .is_some_and(|v| v.is_null() || v.as_str() == Some(""))
                {
                    obj.remove("id");
                }
                obj.remove("callID");
                obj.insert("callID".to_string(), serde_json::Value::String(cid));
            }
        }
        parts.push(value);
    }
    Ok(parts)
}

/// 将 2.x assistant 部件数组（内联 `data.content[]` 或归一化后的 `session_part`）
/// 统一投影进消息列表。
fn append_opencode_v2_content_items(
    out: &mut Vec<SessionMessage>,
    content: &[serde_json::Value],
    ts: Option<i64>,
) {
    for c in content {
        match c.get("type").and_then(|t| t.as_str()).unwrap_or_default() {
            "text" => {
                let t = c.get("text").and_then(|t| t.as_str()).unwrap_or_default();
                if !t.trim().is_empty() {
                    out.push(SessionMessage::text("assistant", t, ts));
                }
            }
            "reasoning" => {
                let t = c.get("text").and_then(|t| t.as_str()).unwrap_or_default();
                if !t.trim().is_empty() {
                    out.push(SessionMessage::text("thinking", t, ts));
                }
            }
            "tool" => {
                // 2.x 工具名键为 `name`（1.x 为 `tool`）——两键兼容取值
                let name = c
                    .get("name")
                    .and_then(|t| t.as_str())
                    .or_else(|| c.get("tool").and_then(|t| t.as_str()));
                let args = c
                    .pointer("/state/input")
                    .filter(|v| !v.is_null())
                    .and_then(|v| serde_json::to_string(v).ok());
                let event_id = c
                    .get("id")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        c.get("callID")
                            .and_then(|x| x.as_str())
                            .filter(|s| !s.is_empty())
                    })
                    .map(|id| format!("opencode:part:{id}"));
                out.push(
                    SessionMessage::tool_call(tool_summary(name), ts, name.map(String::from), args)
                        .with_event_id(event_id),
                );
                // 问答类终态 → 补 tool-result 销卡（与 1.x 路径同判据、同形）
                if is_answered_question_part(c) {
                    let text = c
                        .pointer("/state/output")
                        .map(|o| match o {
                            serde_json::Value::String(s) => s.clone(),
                            v if !v.is_null() => serde_json::to_string(v).unwrap_or_default(),
                            _ => String::new(),
                        })
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "问题已作答".to_string());
                    out.push(SessionMessage::text("tool-result", text, ts));
                } else if c.pointer("/state/status").and_then(|v| v.as_str()) == Some("completed") {
                    // 仅投影终态输出字段，不展开整个 state/metadata（可能含内部信息）。
                    let output = c
                        .pointer("/state/output")
                        .filter(|v| !v.is_null())
                        .or_else(|| c.pointer("/state/content"));
                    let text = output
                        .and_then(|value| match value {
                            serde_json::Value::String(text) => Some(text.clone()),
                            serde_json::Value::Null => None,
                            other => serde_json::to_string(other).ok(),
                        })
                        .filter(|text| !text.trim().is_empty());
                    if let Some(text) = text {
                        out.push(SessionMessage::text("tool-result", text, ts));
                    }
                }
            }
            _ => {}
        }
    }
}

fn read_opencode_messages_v2(
    conn: &rusqlite::Connection,
    session_id: &str,
    limit: usize,
    strict: bool,
) -> Result<MessagesPage, String> {
    let has_session_part = crate::monitor::opencode_parser::has_session_part_table(conn);
    let sql = format!(
        "SELECT id, type, data, time_created FROM session_message WHERE session_id = ?1 \
         ORDER BY seq DESC LIMIT {limit}"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Err("CONTENT_OPENCODE_MESSAGE_TABLE_FAIL: opencode message 表不可查".to_string());
    };
    let rows = stmt.query_map([session_id], |row| {
        Ok((
            sqlite_text(row, 0)?,
            sqlite_text(row, 1)?,
            sqlite_text(row, 2)?,
            row.get::<_, Option<i64>>(3)?,
        ))
    });
    let Ok(rows) = rows else {
        return Err(format!(
            "CONTENT_OPENCODE_QUERY_FAIL: opencode 查询失败: {session_id}"
        ));
    };
    type OpencodeV2MessageRow = (String, String, String, Option<i64>);
    let (mut messages, raw_truncated): (Vec<OpencodeV2MessageRow>, bool) =
        collect_sql_page(rows, strict, limit)?;
    if messages.is_empty() {
        return Err(format!(
            "CONTENT_OPENCODE_SESSION_MISSING: opencode 会话不存在: {session_id}"
        ));
    }
    // 原始 SQL 满 LIMIT → 截断
    messages.reverse(); // seq 升序（文件序）
    let mut out = Vec::new();
    for (id, mtype, data, ts) in &messages {
        // 只有 user/assistant 承载对话内容（idle/system/synthetic 无 content）
        let role = match mtype.as_str() {
            "user" | "assistant" => mtype.as_str(),
            _ => continue,
        };
        let Some(mv) = parse_sql_json(data, strict)? else {
            continue;
        };
        // user 消息：文本在 data.text（1.x 同）；assistant：内联 content[] 优先，
        // 为空且存在 session_part 表（v2.6.6）时回退读取拆分表。
        if role == "user" {
            if let Some(t) = mv.get("text").and_then(|t| t.as_str()) {
                if !t.trim().is_empty() {
                    out.push(SessionMessage::text("user", t, *ts));
                }
            }
            continue;
        }
        let inline_content = mv.get("content").and_then(|c| c.as_array());
        if let Some(content) = inline_content.filter(|a| !a.is_empty()) {
            append_opencode_v2_content_items(&mut out, content, *ts);
        } else if has_session_part {
            let parts = load_v2_session_parts(conn, session_id, id, strict)?;
            append_opencode_v2_content_items(&mut out, &parts, *ts);
        }
    }
    Ok(page(out, limit, raw_truncated))
}

// ============================================================
// OpenClaw：~/.openclaw/state/openclaw.sqlite 的 acp_replay_events（ACP 协议
// replay 日志，2026-09-15 实机探测：session_id/seq/at/update_json，
// update_json 为 ACP sessionUpdate 结构）。无该存储 → Err 优雅降级（Task 7 裁决）
// ============================================================

const OPENCLAW_NO_HISTORY: &str = "OpenClaw 暂无本地消息历史可读";

fn read_openclaw_messages_with(
    home: &Path,
    session_id: &str,
    limit: usize,
    strict: bool,
) -> Result<MessagesPage, String> {
    let db = home.join(".openclaw").join("state").join("openclaw.sqlite");
    if !db.exists() {
        return Err(OPENCLAW_NO_HISTORY.to_string());
    }
    let Some(conn) = crate::monitor::sqlite::open_readonly_with_timeout(&db) else {
        return Err(OPENCLAW_NO_HISTORY.to_string());
    };
    let sql = format!(
        "SELECT seq, at, update_json FROM acp_replay_events \
         WHERE session_id = ?1 ORDER BY seq ASC LIMIT {}",
        line_budget(limit)
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Err(OPENCLAW_NO_HISTORY.to_string()); // 表缺失（旧版存储布局）
    };
    let rows = stmt.query_map([session_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Option<i64>>(1)?,
            sqlite_text(row, 2)?,
        ))
    });
    let Ok(rows) = rows else {
        return Err(OPENCLAW_NO_HISTORY.to_string());
    };
    let (events, raw_truncated): (Vec<(i64, Option<i64>, String)>, bool) =
        collect_sql_page(rows, strict, line_budget(limit))?;
    if events.is_empty() {
        return Err(OPENCLAW_NO_HISTORY.to_string());
    }
    // 原始事件行满查询 LIMIT → 截断
    let mut out = Vec::new();
    for (_seq, at, update_json) in &events {
        let Some(v) = parse_sql_json(update_json, strict)? else {
            continue;
        };
        let update = v
            .get("sessionUpdate")
            .and_then(|u| u.as_str())
            .unwrap_or_default();
        // ACP ContentBlock 单对象形态 {type:"text",text}；防御数组变体
        let block_text = |v: &serde_json::Value| -> String {
            match v {
                serde_json::Value::Array(_) => join_text_parts(v),
                other => other
                    .get("text")
                    .and_then(|t| t.as_str())
                    .unwrap_or_default()
                    .to_string(),
            }
        };
        match update {
            "user_message_chunk" => {
                let t = v.get("content").map(block_text).unwrap_or_default();
                if !t.trim().is_empty() {
                    out.push(SessionMessage::text("user", t, *at));
                }
            }
            "agent_message_chunk" => {
                let t = v.get("content").map(block_text).unwrap_or_default();
                if !t.trim().is_empty() {
                    out.push(SessionMessage::text("assistant", t, *at));
                }
            }
            "agent_thought_chunk" => {
                let t = v.get("content").map(block_text).unwrap_or_default();
                if !t.trim().is_empty() {
                    out.push(SessionMessage::text("thinking", t, *at));
                }
            }
            "tool_call" | "tool_call_update" => {
                let title = v
                    .get("title")
                    .and_then(|t| t.as_str())
                    .or_else(|| v.get("toolCallId").and_then(|t| t.as_str()));
                let args = v
                    .get("rawInput")
                    .filter(|x| !x.is_null())
                    .and_then(|x| serde_json::to_string(x).ok());
                out.push(SessionMessage::tool_call(
                    tool_summary(title),
                    *at,
                    title.map(String::from),
                    args,
                ));
            }
            // session_info_update / available_commands_update / plan 等会话级
            // 元事件 → 跳过
            _ => {}
        }
    }
    // SQLite 查询自带 LIMIT：无「头部截断」语义（truncated 恒 false，Bug 1 契约）
    Ok(page(out, limit, raw_truncated))
}

// ============================================================
// 测试（Task 7 Step 3）：黄金夹具 / 合成数据，零真实 ~/.zcode ~/.dsh 接触。
// 命名延续各 parser 测试惯例；ZCode/OpenCode/OpenClaw 用 tmp sqlite，
// dsh 用 tests/fixtures/dsh 黄金样本 + tmp home zstd 代际文件，
// JSONL 族（claude/codex/kimi/workbuddy）用合成行直测映射纯函数。
// ============================================================
#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn model_summary_event(
        kind: &str,
        seq: i64,
        config: serde_json::Value,
    ) -> crate::monitor::dsh::log::DshEvent {
        crate::monitor::dsh::log::DshEvent {
            kind: kind.into(),
            seq: Some(seq),
            time: None,
            data: serde_json::json!({ "header": { "config": config } }),
        }
    }

    #[test]
    fn dsh_model_summary_takes_the_last_request_header() {
        let summary = dsh_model_summary_from_events(&[
            model_summary_event(
                "request/header",
                1,
                serde_json::json!({ "model": "A", "reasoningEffort": "low" }),
            ),
            model_summary_event(
                "request/header",
                2,
                serde_json::json!({ "model": "B", "reasoningEffort": "max" }),
            ),
        ])
        .unwrap();
        assert_eq!(summary.model, "B");
        assert_eq!(summary.reasoning_effort.as_deref(), Some("max"));
        assert_eq!(summary.source, "last_used");
    }

    #[test]
    fn dsh_model_summary_labels_history_as_last_used() {
        let event = model_summary_event("request/header", 1, serde_json::json!({ "model": "A" }));
        assert_eq!(
            dsh_model_summary_from_events(&[event]).unwrap().source,
            "last_used"
        );
    }

    #[test]
    fn dsh_model_summary_omits_missing_effort() {
        let event = model_summary_event("request/header", 1, serde_json::json!({ "model": "A" }));
        assert_eq!(
            dsh_model_summary_from_events(&[event])
                .unwrap()
                .reasoning_effort,
            None
        );
    }

    #[test]
    fn dsh_model_summary_is_absent_without_request_header() {
        let config = serde_json::json!({ "model": "A" });
        assert!(dsh_model_summary_from_events(&[
            model_summary_event("user/message", 1, config.clone()),
            model_summary_event("assistant/message", 2, config),
        ])
        .is_none());
    }

    #[test]
    fn dsh_model_summary_ignores_empty_model() {
        for config in [serde_json::json!({ "model": "" }), serde_json::json!({})] {
            let event = model_summary_event("request/header", 1, config.clone());
            assert!(
                dsh_model_summary_from_events(&[event]).is_none(),
                "config: {config}"
            );
        }
    }

    // ==== 公共小件 ====

    const SID: &str = "sess_0f1e2d3c-4b5a-4948-8276-9a0b8c7d6e5f";
    const UUID: &str = "0f1e2d3c-4b5a-4948-8276-9a0b8c7d6e5f";

    #[test]
    fn dispatch_rejects_unknown_tool_and_empty_session_id() {
        let tmp = tempfile::tempdir().unwrap();
        let r = read_session_messages_with(tmp.path(), "not-a-tool", SID, 200);
        assert!(r.unwrap_err().contains("CONTENT_UNKNOWN_TOOL: 未知工具"));
        let r = read_session_messages_with(tmp.path(), "zcode", "  ", 200);
        assert!(r
            .unwrap_err()
            .contains("CONTENT_SESSION_ID_EMPTY: session_id 为空"));
        // 路径穿越防御：claude/workbuddy 文件定位按 id 拼 `.jsonl` 文件名，
        // 分隔符 / .. / NUL 必须在内容层入口 fail-closed
        for evil in ["../../etc/passwd", "a/b", "a\\b", "..", "x\\0y"] {
            let r = read_session_messages_with(tmp.path(), "claude", evil, 200);
            assert!(
                r.unwrap_err().contains("非法字符"),
                "穿越形态 {evil:?} 必须被拒绝"
            );
        }
    }

    /// 受限续页游标（A06 2026-11-15 补强）：DSH 整读面在 truncated 页必须给出
    /// `olderBefore`（= 下一次请求的 before 游标，语义为「已展示窗口最旧消息的
    /// 起始索引，从最旧数起」）。真实触发证据：Desktop home 根会话映射消息最多
    /// 12877 条（远超 1000 clamp）。本用例走既有读取签名（协议面以 serde 键
    /// 存在性判 RED——旧代码无此键）。
    #[test]
    fn dsh_stop_target_tracks_open_turns_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let start = r#"{"type":"turn/start","seq":7,"time":1,"data":{}}"#;
        let end = r#"{"type":"turn/end","seq":8,"time":2,"data":{"reason":{"kind":"cancelled"}}}"#;
        let next = r#"{"type":"turn/start","seq":9,"time":3,"data":{}}"#;
        let sid = "session-stop";
        write_dsh_session_text(tmp.path(), sid, &format!("{start}\n"));
        let first = dsh_open_turn(tmp.path(), sid).unwrap().unwrap();
        assert!(first.ends_with(":7"));
        write_dsh_session_text(tmp.path(), sid, &format!("{start}\n{end}\n"));
        assert_eq!(dsh_open_turn(tmp.path(), sid).unwrap(), None);
        write_dsh_session_text(tmp.path(), sid, &format!("{start}\n{end}\n{next}\n"));
        assert!(dsh_open_turn(tmp.path(), sid)
            .unwrap()
            .unwrap()
            .ends_with(":9"));
    }

    #[test]
    fn dsh_session_messages_page_emits_older_before_cursor() {
        let tmp = tempfile::tempdir().unwrap();
        let dsh_root = tmp.path().join(".dsh");
        let mut events = String::new();
        for i in 0..5 {
            events.push_str(&format!(
                r#"{{"type":"user/message","seq":{i},"time":{i},"data":{{"content":[{{"type":"text","text":"m{i}"}}],"source":{{"kind":"user"}}}}}}"#
            ));
            events.push('\n');
        }
        write_dsh_session_text(&dsh_root, "session-page", &events);
        let page = read_session_messages_with(tmp.path(), "dsh", "session-page", 2).unwrap();
        assert_eq!(page.messages.len(), 2);
        assert!(page.truncated, "5 条取尾 2 条必须报头部截断");
        let v = serde_json::to_value(&page).unwrap();
        assert_eq!(
            v["olderBefore"],
            serde_json::json!(3),
            "truncated 页必须携带续页游标 olderBefore（= 本页最旧消息的起始索引，\
             fix round 审查 Important-2 重定锚）: {v}"
        );
    }

    /// 无漏序无重复：逐页续读拼回全量（文件序）必须与整读一致——分区性质锁。
    /// 页预算恒 limit；最旧页 truncated=false 且 older_before 缺席（到头即停）。
    #[test]
    fn dsh_session_messages_continuation_partitions_without_gap_or_dup() {
        let tmp = tempfile::tempdir().unwrap();
        let dsh_root = tmp.path().join(".dsh");
        let n = 7usize;
        let mut events = String::new();
        for i in 0..n {
            events.push_str(&format!(
                r#"{{"type":"user/message","seq":{i},"time":{i},"data":{{"content":[{{"type":"text","text":"m{i}"}}],"source":{{"kind":"user"}}}}}}"#
            ));
            events.push('\n');
        }
        write_dsh_session_text(&dsh_root, "session-part", &events);
        let limit = 3usize;
        let mut pages: Vec<Vec<String>> = Vec::new();
        let mut skip = 0usize;
        let mut rounds = 0;
        loop {
            let pg = read_session_messages_impl(
                tmp.path(),
                None,
                None,
                "dsh",
                "session-part",
                limit,
                skip,
                false,
            )
            .unwrap();
            assert!(pg.messages.len() <= limit, "单页预算不得超过 limit");
            pages.push(pg.messages.iter().map(|m| m.content.clone()).collect());
            match pg.older_before {
                Some(next) => {
                    assert!(pg.truncated, "带游标的页必须同时报 truncated");
                    assert!(
                        (skip == 0 && next as usize + pg.messages.len() == n)
                            || next as usize == skip.saturating_sub(pg.messages.len()),
                        "游标 = 本页最旧消息的起始索引（首页锚定尾部，其余严格回退）"
                    );
                    assert!(next < skip as i64 || skip == 0, "游标必须单调回退");
                    skip = next as usize;
                }
                None => {
                    assert!(!pg.truncated, "无游标的末页不得再报 truncated");
                    break;
                }
            }
            rounds += 1;
            assert!(rounds < 10, "游标必须收敛，不得死循环");
        }
        // 页序 = 最新页在前；倒页序拼接必须还原完整文件序（无漏序无重复）。
        let mut collected: Vec<String> = Vec::new();
        for page in pages.iter().rev() {
            collected.extend(page.iter().cloned());
        }
        let expect: Vec<String> = (0..n).map(|i| format!("m{i}")).collect();
        assert_eq!(
            collected, expect,
            "倒页序拼接必须还原完整文件序：无漏序无重复"
        );
    }

    /// 真实触发形态的结构锁（**普通 DSH 会话读取面** read_session_messages_impl，
    /// 非 /session-subagent-messages 子详情面——子详情面仍未接游标，继续受原
    /// 单页上限约束，见 Minor-1 收窄申报）：映射条数超过 1000 clamp 时，首页
    /// 吃满预算 1000 条、olderBefore 指向本页起始索引 2，续页取到最旧 2 条。
    /// DSH 根会话实测 12877 条即此形态（结构性覆盖，未在本机真实文件上跑）。
    #[test]
    fn dsh_session_messages_over_thousand_entries_page_within_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let dsh_root = tmp.path().join(".dsh");
        let n = 1002usize;
        let mut events = String::new();
        for i in 0..n {
            events.push_str(&format!(
                r#"{{"type":"user/message","seq":{i},"time":{i},"data":{{"content":[{{"type":"text","text":"m{i}"}}],"source":{{"kind":"user"}}}}}}"#
            ));
            events.push('\n');
        }
        write_dsh_session_text(&dsh_root, "session-big", &events);
        let first = read_session_messages_impl(
            tmp.path(),
            None,
            None,
            "dsh",
            "session-big",
            2000,
            0,
            false,
        )
        .unwrap();
        assert_eq!(
            first.messages.len(),
            1000,
            "limit=2000 请求仍被既有 clamp 封顶 1000（单页预算保持）"
        );
        assert!(first.truncated);
        assert_eq!(
            first.older_before,
            Some(2),
            "游标 = 尾窗起始索引（fix round 重定锚）"
        );
        let older = read_session_messages_impl(
            tmp.path(),
            None,
            None,
            "dsh",
            "session-big",
            1000,
            2,
            false,
        )
        .unwrap();
        assert_eq!(older.messages.len(), 2, "最旧 2 条全量到位");
        assert!(
            !older.truncated && older.older_before.is_none(),
            "到最旧即停"
        );
        // 拼接还原（older=最旧页在前，first=尾窗在后 → 文件序）
        let mut all: Vec<String> = older.messages.iter().map(|m| m.content.clone()).collect();
        all.extend(first.messages.iter().map(|m| m.content.clone()));
        assert_eq!(all.len(), n);
        assert_eq!(all[0], "m0", "续页拿到 clamp 窗口外的最旧内容");
        assert_eq!(all[1], "m1");
        assert_eq!(all[2], "m2", "首尾页边界不重叠（尾窗从 m2 起）");
        assert_eq!(all[1001], "m1001", "最新条目仍在尾窗末位");
    }

    /// 审查 Important-2 fix（2026-11-15）：游标必须绑定**首页读取时的稳定边界**
    /// （已展示窗口的最旧消息起始索引，从最旧数起）——两页请求之间日志追加
    /// 不得引起跨页重复/漏读。回归场景：首页 → 追加 N 条 → 续页，断言无重复、
    /// 无漏、且能继续向最旧推进至 truncated=false。旧行为（游标=相对当前尾部
    /// 的 skip）在「首页后追加」下重复 m3——本用例 RED 于旧行为。
    #[test]
    fn dsh_session_messages_cursor_survives_tail_growth_between_pages() {
        let tmp = tempfile::tempdir().unwrap();
        let dsh_root = tmp.path().join(".dsh");
        let build_events = |n: usize| {
            let mut events = String::new();
            for i in 0..n {
                events.push_str(&format!(
                    r#"{{"type":"user/message","seq":{i},"time":{i},"data":{{"content":[{{"type":"text","text":"m{i}"}}],"source":{{"kind":"user"}}}}}}"#
                ));
                events.push('\n');
            }
            events
        };
        write_dsh_session_text(&dsh_root, "session-grow", &build_events(5));
        let limit = 2usize;
        let first = read_session_messages_impl(
            tmp.path(),
            None,
            None,
            "dsh",
            "session-grow",
            limit,
            0,
            false,
        )
        .unwrap();
        let got0: Vec<String> = first.messages.iter().map(|m| m.content.clone()).collect();
        assert_eq!(got0, ["m3", "m4"], "尾窗首页");
        let cursor = first.older_before.expect("截断首页必须携带游标");
        assert_eq!(
            cursor, 3,
            "游标 = 已展示窗口最旧消息的起始索引（m3 的索引）"
        );

        // 两页请求之间：日志追加 1 条（m5）——同代际追加，起始索引不变。
        write_dsh_session_text(&dsh_root, "session-grow", &build_events(6));
        let second = read_session_messages_impl(
            tmp.path(),
            None,
            None,
            "dsh",
            "session-grow",
            limit,
            cursor as usize,
            false,
        )
        .unwrap();
        let got1: Vec<String> = second.messages.iter().map(|m| m.content.clone()).collect();
        assert!(
            got0.iter().all(|m| !got1.contains(m)),
            "追加后续页不得与首页重复（旧游标语义会重出 m3）: 首页={got0:?} 续页={got1:?}"
        );
        assert_eq!(got1, ["m1", "m2"], "续页必须落在首页紧邻的更早窗口");
        assert_eq!(second.older_before, Some(1));

        // 推进到最旧：truncated=false、游标缺席
        let last = read_session_messages_impl(
            tmp.path(),
            None,
            None,
            "dsh",
            "session-grow",
            limit,
            1,
            false,
        )
        .unwrap();
        let got2: Vec<String> = last.messages.iter().map(|m| m.content.clone()).collect();
        assert_eq!(got2, ["m0"]);
        assert!(!last.truncated && last.older_before.is_none(), "到最旧即停");
        // 三页拼接还原「首页锚定时的全部历史」（文件序）：无漏序无重复。
        // 追加进来的 m5 属于锚定之后的新尾部——续页协议只负责向最旧方向的
        // 完整推进，新尾部由常规刷新面获取（不混入本拼接期望）。
        let mut all = got2.clone();
        all.extend(got1);
        all.extend(got0);
        assert_eq!(all, (0..5).map(|i| format!("m{i}")).collect::<Vec<_>>());
    }

    // ==== DSH 子详情面（/session-subagent-messages）受限续页（2026-11-18 销项批）====

    /// 子详情夹具：父会话 + 直属子任务（origin=subagent + parentSession 指向父），
    /// 子日志正文 = n 条真人 user/message（source.kind=user → 全部映射为可见
    /// 消息）。严格扫描要求全树身份可读——父与子都要有可读日志。未压缩 v4
    /// （与 H08 集成夹具同形态）。
    fn write_dsh_subagent_fixture(home: &Path, n: usize) {
        let dsh_root = home.join(".dsh");
        let sess = dsh_root.join("sessions").join("--proj--");
        let parent_dir = sess.join("parent-dir");
        std::fs::create_dir_all(&parent_dir).unwrap();
        std::fs::write(
            parent_dir.join("session.v4.jsonl"),
            concat!(
                r#"{"type":"session","version":4,"id":"session-parent","cwd":"/tmp/proj","createdAt":1000}"#,
                "\n",
                r#"{"type":"user/message","seq":0,"time":1,"data":{"content":[{"type":"text","text":"parent-task"}],"source":{"kind":"user"}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let child_dir = sess.join("child-dir");
        std::fs::create_dir_all(&child_dir).unwrap();
        let mut text = String::from(
            r#"{"type":"session","version":4,"id":"child-1","cwd":"/tmp/proj","origin":"subagent","delegationDepth":1,"parentSession":"session-parent","createdAt":1000}"#,
        );
        text.push('\n');
        for i in 0..n {
            text.push_str(&format!(
                r#"{{"type":"user/message","seq":{i},"time":{i},"data":{{"content":[{{"type":"text","text":"m{i}"}}],"source":{{"kind":"user"}}}}}}"#
            ));
            text.push('\n');
        }
        std::fs::write(child_dir.join("session.v4.jsonl"), text).unwrap();
    }

    /// 子详情续页分区性质锁：1001 条夹具（>1000 clamp，真实触发形态的结构性
    /// 覆盖——Desktop home 根会话实测 12877 条、子任务最高 951 条，上限只是
    /// 时间问题），首页吃满 1000、次页按游标取余，倒页序拼接必须还原完整
    /// 文件序（无漏序无重复）。窗口语义与根会话读取面同一口径（0958dc93）。
    #[test]
    fn dsh_subagent_messages_continuation_partitions_without_gap_or_dup() {
        let tmp = tempfile::tempdir().unwrap();
        write_dsh_subagent_fixture(tmp.path(), 1001);
        let first =
            read_dsh_subagent_messages_with(tmp.path(), None, "session-parent", "child-1", 1000, 0)
                .unwrap();
        assert_eq!(first.messages.len(), 1000, "首页吃满单页预算 1000");
        assert!(first.truncated);
        assert_eq!(
            first.older_before,
            Some(1),
            "游标 = 本页最旧消息起始索引（1001 取尾 1000 → 1）"
        );
        let rest =
            read_dsh_subagent_messages_with(tmp.path(), None, "session-parent", "child-1", 1000, 1)
                .unwrap();
        assert_eq!(rest.messages.len(), 1, "游标 1 之前的余量恰 1 条");
        assert!(!rest.truncated && rest.older_before.is_none(), "到最旧即停");
        // 倒页序拼接还原完整文件序：无重复、无跳号
        let mut all: Vec<String> = rest.messages.iter().map(|m| m.content.clone()).collect();
        all.extend(first.messages.iter().map(|m| m.content.clone()));
        assert_eq!(all, (0..1001).map(|i| format!("m{i}")).collect::<Vec<_>>());
    }

    /// 超预算 limit 仍被既有 clamp 封顶（单页预算保持——与根会话读取面同款
    /// [1,1000] 夹取，入口在 read_dsh_subagent_messages_with）。
    #[test]
    fn dsh_subagent_messages_limit_stays_clamped() {
        let tmp = tempfile::tempdir().unwrap();
        write_dsh_subagent_fixture(tmp.path(), 1002);
        let first =
            read_dsh_subagent_messages_with(tmp.path(), None, "session-parent", "child-1", 2000, 0)
                .unwrap();
        assert_eq!(
            first.messages.len(),
            1000,
            "limit=2000 请求仍被 clamp 封顶 1000"
        );
        assert_eq!(first.older_before, Some(2), "游标 = 尾窗起始索引");
        let older =
            read_dsh_subagent_messages_with(tmp.path(), None, "session-parent", "child-1", 1000, 2)
                .unwrap();
        assert_eq!(older.messages.len(), 2, "最旧 2 条全量到位");
        assert!(!older.truncated && older.older_before.is_none());
        let mut all: Vec<String> = older.messages.iter().map(|m| m.content.clone()).collect();
        all.extend(first.messages.iter().map(|m| m.content.clone()));
        assert_eq!(all.len(), 1002);
        assert_eq!(all[0], "m0", "续页拿到 clamp 窗口外的最旧内容");
        assert_eq!(all[2], "m2", "首尾页边界不重叠");
        assert_eq!(all[1001], "m1001", "最新条目仍在尾窗末位");
    }

    /// 游标越界钳制：skip 超过 total 时按新列表钳制到末尾（= 尾窗），与根会话
    /// 读取面同一 `skip.min(total)` 语义（代际切换后的如实申报口径）。钳制页
    /// 按窗口位置如实报 truncated 并携带游标——沿游标推进仍收敛到最旧（协议
    /// 不死循环）。
    #[test]
    fn dsh_subagent_messages_overrun_skip_clamps_to_total() {
        let tmp = tempfile::tempdir().unwrap();
        write_dsh_subagent_fixture(tmp.path(), 5);
        let pg =
            read_dsh_subagent_messages_with(tmp.path(), None, "session-parent", "child-1", 3, 99)
                .unwrap();
        let got: Vec<String> = pg.messages.iter().map(|m| m.content.clone()).collect();
        assert_eq!(
            got,
            ["m2", "m3", "m4"],
            "skip 越界 → 钳制到末尾尾窗（与根面同语义）"
        );
        assert!(
            pg.truncated && pg.older_before == Some(2),
            "钳制页按窗口位置如实报截断+游标"
        );
        let last =
            read_dsh_subagent_messages_with(tmp.path(), None, "session-parent", "child-1", 3, 2)
                .unwrap();
        let rest: Vec<String> = last.messages.iter().map(|m| m.content.clone()).collect();
        assert_eq!(rest, ["m0", "m1"], "沿游标推进到最旧");
        assert!(
            !last.truncated && last.older_before.is_none(),
            "收敛即停（不死循环）"
        );
    }

    /// 生产详情入口的实例身份门（确认断言，A06 归属链）：缺实例 / 空白实例
    /// 一律拒绝——绝不回落全局 `~/.dsh` 或猜测实例。既有行为锁定（本批不改）。
    #[test]
    fn dsh_subagent_detail_requires_instance_identity() {
        let err = read_dsh_subagent_messages_for_instance("p", "c", 200, 0, None).unwrap_err();
        assert!(
            err.contains("CONTENT_DSH_INSTANCE_REQUIRED"),
            "缺实例身份必须拒绝: {err}"
        );
        let err =
            read_dsh_subagent_messages_for_instance("p", "c", 200, 0, Some("   ")).unwrap_err();
        assert!(
            err.contains("CONTENT_DSH_INSTANCE_REQUIRED"),
            "空白实例身份必须拒绝: {err}"
        );
    }

    /// camelCase 序列化契约（移动端字段名，勿漂移）：toolName/toolArgs/collapsed
    #[test]
    fn session_message_serializes_camel_case() {
        let m =
            SessionMessage::tool_call("调用 Bash", Some(1), Some("Bash".into()), Some("{}".into()));
        let v = serde_json::to_value(&m).unwrap();
        assert!(v.get("toolName").is_some(), "toolName 字段（camelCase）");
        assert!(v.get("toolArgs").is_some(), "toolArgs 字段（camelCase）");
        assert!(v.get("collapsed").is_some());
        assert!(v.get("seq").is_some() && v.get("role").is_some() && v.get("kind").is_some());
        assert_eq!(
            v["collapsed"],
            serde_json::json!(true),
            "tool-call 默认折叠"
        );
        // thinking 折叠、user/assistant/tool-result 不折叠
        assert!(SessionMessage::text("thinking", "x", None).collapsed);
        assert!(!SessionMessage::text("user", "x", None).collapsed);
        assert!(!SessionMessage::text("assistant", "x", None).collapsed);
        assert!(!SessionMessage::text("tool-result", "x", None).collapsed);
    }

    /// 序列化面锁（2026-10-13 会话产物批）：cwd=None（其余七工具）时 /session-messages
    /// 载荷零变化——不得凭空多出 cwd 键；codex 有基准时按 camelCase 透出
    #[test]
    fn messages_page_serializes_cwd_only_when_present() {
        let none_page = MessagesPage {
            messages: vec![],
            truncated: false,
            cwd: None,
            older_before: None,
            codex_saved_source: None,
            pending_cards: Vec::new(),
            dsh_model_summary: None,
        };
        let obj = serde_json::to_value(&none_page).unwrap();
        let obj = obj.as_object().unwrap();
        assert!(
            !obj.contains_key("cwd"),
            "cwd=None 必须 skip 序列化：{obj:?}"
        );
        assert_eq!(obj.len(), 2, "载荷恒为 messages + truncated 两键");

        let some_page = MessagesPage {
            messages: vec![],
            truncated: false,
            cwd: Some("/w".to_string()),
            older_before: None,
            codex_saved_source: None,
            pending_cards: Vec::new(),
            dsh_model_summary: None,
        };
        let v = serde_json::to_value(&some_page).unwrap();
        assert_eq!(v["cwd"], serde_json::json!("/w"), "cwd 按原样透出");
    }

    // ==== ZCode（tmp sqlite：message + part 表）====

    #[test]
    fn strict_sql_decode_errors_are_not_discarded() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let mut stmt = conn.prepare("SELECT 'not an integer'").unwrap();
        let rows = stmt.query_map([], |row| row.get::<_, i64>(0)).unwrap();
        assert!(collect_sql_rows(rows, true).is_err());
    }

    fn zcode_db(path: &Path) -> Connection {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (
                id TEXT PRIMARY KEY, session_id TEXT, sequence INTEGER,
                time_created INTEGER, data TEXT
             );
             CREATE TABLE part (
                id TEXT PRIMARY KEY, message_id TEXT, sequence INTEGER, data TEXT
             );",
        )
        .unwrap();
        conn
    }

    fn zcode_msg(conn: &Connection, id: &str, seq: i64, ts: i64, role: &str, kind: &str) {
        conn.execute(
            "INSERT INTO message (id, session_id, sequence, time_created, data) VALUES (?1,?2,?3,?4,?5)",
            rusqlite::params![
                id,
                SID,
                seq,
                ts,
                format!(r#"{{"role":"{role}","semantics":{{"kind":"{kind}"}}}}"#)
            ],
        )
        .unwrap();
    }

    fn zcode_part(conn: &Connection, id: &str, mid: &str, seq: i64, data: &str) {
        conn.execute(
            "INSERT INTO part (id, message_id, sequence, data) VALUES (?1,?2,?3,?4)",
            rusqlite::params![id, mid, seq, data],
        )
        .unwrap();
    }

    /// 适配追记③同步点锁（Z-P2，2026-10-18）：synthetic 标记的注入消息
    /// （background_notification 等）整条不进远程内容视图——parser 改口径后
    /// content.rs 必须同批同步，本测试钉住两端口径一致
    #[test]
    fn zcode_synthetic_notifications_skipped_in_content_view() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = zcode_db(&tmp.path().join(".zcode/cli/db/db.sqlite"));
        // 真实用户消息
        zcode_msg(&conn, "m1", 1, 1000, "user", "user_prompt");
        zcode_part(&conn, "p1", "m1", 1, r#"{"type":"text","text":"继续"}"#);
        // synthetic 注入（标记命中，kind 是白名单外的 background_notification）
        conn.execute(
            "INSERT INTO message (id, session_id, sequence, time_created, data) VALUES (?1,?2,?3,?4,?5)",
            rusqlite::params![
                "m2",
                SID,
                2,
                1100,
                r#"{"role":"user","synthetic":true,"semantics":{"kind":"background_notification","uiVisibility":"hidden"}}"#
            ],
        )
        .unwrap();
        zcode_part(
            &conn,
            "p2",
            "m2",
            1,
            r#"{"type":"text","text":"<task-notification>原文</task-notification>"}"#,
        );
        drop(conn);
        let pg = read_session_messages_with(tmp.path(), "zcode", SID, 50).unwrap();
        let texts: Vec<&str> = pg
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(
            texts,
            vec!["继续"],
            "synthetic 注入（标记命中）不得进入内容视图（口径与 parser 同源）"
        );
    }

    /// 全 kind 映射 + 记账消息跳过（todo_reminder / timeline_event 整条丢弃）；
    /// step-start / step-finish 是步进边界，不产出条目
    #[test]
    fn zcode_maps_all_kinds_and_skips_bookkeeping() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = zcode_db(&tmp.path().join(".zcode/cli/db/db.sqlite"));
        // m1: 真实用户消息（user_prompt，text part）
        zcode_msg(&conn, "m1", 1, 1000, "user", "user_prompt");
        zcode_part(&conn, "p1", "m1", 1, r#"{"type":"text","text":"你好"}"#);
        // m2/m3: 记账消息（user 角色注入）——整条跳过，text part 不得泄入
        zcode_msg(&conn, "m2", 2, 1100, "user", "todo_reminder");
        zcode_part(
            &conn,
            "p2",
            "m2",
            1,
            r#"{"type":"text","text":"<todo>…</todo>"}"#,
        );
        zcode_msg(&conn, "m3", 3, 1200, "user", "timeline_event");
        zcode_part(&conn, "p3", "m3", 1, r#"{"type":"text","text":"timeline"}"#);
        // m4: assistant——reasoning → thinking、tool → tool-call（含 name/args）、
        //     text → assistant、step-start/step-finish → 无条目
        zcode_msg(&conn, "m4", 4, 1300, "assistant", "assistant");
        zcode_part(&conn, "q1", "m4", 1, r#"{"type":"step-start"}"#);
        zcode_part(
            &conn,
            "q2",
            "m4",
            2,
            r#"{"type":"reasoning","text":"先想一想"}"#,
        );
        zcode_part(
            &conn,
            "q3",
            "m4",
            3,
            r#"{"type":"tool","tool":"Skill","state":{"status":"completed","input":{"skill":"demo"}}}"#,
        );
        zcode_part(&conn, "q4", "m4", 4, r#"{"type":"text","text":"做完了"}"#);
        zcode_part(
            &conn,
            "q5",
            "m4",
            5,
            r#"{"type":"step-finish","reason":"end_turn"}"#,
        );

        let msgs = read_session_messages_with(tmp.path(), "zcode", SID, 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["user", "thinking", "tool-call", "assistant"],
            "记账消息与步进边界不得产出条目，实得 {kinds:?}"
        );
        assert_eq!(msgs[0].content, "你好");
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].ts, Some(1000));
        assert_eq!(msgs[1].content, "先想一想");
        assert!(msgs[1].collapsed, "thinking 默认折叠");
        assert_eq!(msgs[2].tool_name.as_deref(), Some("Skill"));
        assert!(
            msgs[2]
                .tool_args
                .as_deref()
                .unwrap_or_default()
                .contains("\"skill\":\"demo\""),
            "tool_args 应为 state.input 的 JSON 串"
        );
        assert!(msgs[2].collapsed);
        assert_eq!(msgs[3].content, "做完了");
        // seq 是返回数组内的稳定递增号
        assert_eq!(msgs[3].seq, 3);
    }

    /// limit = 尾部窗口：更早的条目被截去，保留文件序末尾 N 条且 seq 重排 0..n
    #[test]
    fn zcode_limit_takes_tail_in_file_order() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = zcode_db(&tmp.path().join(".zcode/cli/db/db.sqlite"));
        for i in 0..5 {
            zcode_msg(&conn, &format!("m{i}"), i, 1000 + i, "user", "user_prompt");
            zcode_part(
                &conn,
                &format!("p{i}"),
                &format!("m{i}"),
                1,
                &format!(r#"{{"type":"text","text":"msg{i}"}}"#),
            );
        }
        let msgs = read_session_messages_with(tmp.path(), "zcode", SID, 3)
            .unwrap()
            .messages;
        let contents: Vec<&str> = msgs.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["msg2", "msg3", "msg4"], "取尾部且保持文件序");
        assert_eq!(msgs[0].seq, 0, "seq 重排为 0..n");
        assert_eq!(msgs[2].seq, 2);
    }

    #[test]
    fn strict_zcode_reader_rejects_invalid_message_and_part_json() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = zcode_db(&tmp.path().join(".zcode/cli/db/db.sqlite"));
        zcode_msg(&conn, "m1", 1, 1000, "user", "user_prompt");
        zcode_part(&conn, "p1", "m1", 1, "{broken");
        assert!(
            read_session_messages_impl(tmp.path(), None, None, "zcode", SID, 10, 0, true).is_err()
        );
        assert!(
            read_session_messages_impl(tmp.path(), None, None, "zcode", SID, 10, 0, false).is_ok()
        );
        conn.execute("UPDATE part SET data = '{}'", []).unwrap();
        conn.execute("UPDATE message SET data = '{broken'", [])
            .unwrap();
        assert!(
            read_session_messages_impl(tmp.path(), None, None, "zcode", SID, 10, 0, true).is_err()
        );
        assert!(
            read_session_messages_impl(tmp.path(), None, None, "zcode", SID, 10, 0, false).is_ok()
        );
    }

    /// 修复轮 5 Critical 1：SQL 原始行数满 LIMIT → 严格确认链 truncated=true
    /// （floor 不可用）；展示模式保持既有 truncated=false 契约。
    #[test]
    fn zcode_strict_raw_limit_marks_truncated() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = zcode_db(&tmp.path().join(".zcode/cli/db/db.sqlite"));
        for i in 0..5 {
            zcode_msg(&conn, &format!("m{i}"), i, 1000 + i, "user", "user_prompt");
            zcode_part(
                &conn,
                &format!("p{i}"),
                &format!("m{i}"),
                1,
                &format!(r#"{{"type":"text","text":"msg{i}"}}"#),
            );
        }
        let strict_full =
            read_session_messages_impl(tmp.path(), None, None, "zcode", SID, 5, 0, true).unwrap();
        assert!(strict_full.truncated, "原始行数满 LIMIT → 严格模式截断");
        let strict_room =
            read_session_messages_impl(tmp.path(), None, None, "zcode", SID, 6, 0, true).unwrap();
        assert!(!strict_room.truncated, "未满 LIMIT → 完整");
        let display =
            read_session_messages_impl(tmp.path(), None, None, "zcode", SID, 5, 0, false).unwrap();
        assert!(display.truncated, "展示模式也必须暴露原始满页截断");
    }

    /// fix round 1 Minor②：limit 夹取边界——0（未传/坏参路径的 0 值）按 1 生效、
    /// 超大值截回上限 1000（读端在 impl 入口 clamp，此处锁定两端行为）。
    /// 两套独立 tmp home（ZCodeRoots 固定读 .zcode/cli/db/db.sqlite，不能同目录换库）
    #[test]
    fn limit_is_clamped_to_1_1000() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = zcode_db(&tmp.path().join(".zcode/cli/db/db.sqlite"));
        for i in 0..5 {
            zcode_msg(&conn, &format!("m{i}"), i, 1000 + i, "user", "user_prompt");
            zcode_part(
                &conn,
                &format!("p{i}"),
                &format!("m{i}"),
                1,
                &format!(r#"{{"type":"text","text":"msg{i}"}}"#),
            );
        }
        // 下界：0 → 按 1 生效（只出文件序最后 1 条）
        let msgs = read_session_messages_with(tmp.path(), "zcode", SID, 0)
            .unwrap()
            .messages;
        assert_eq!(msgs.len(), 1, "limit=0 必须夹为 1");
        assert_eq!(msgs[0].content, "msg4", "夹取后仍取尾部");
        // 上界：999999 → 截回 1000（1001 条消息夹去 1 条）
        let big = tempfile::tempdir().unwrap();
        let conn = zcode_db(&big.path().join(".zcode/cli/db/db.sqlite"));
        for i in 0..1001 {
            zcode_msg(&conn, &format!("m{i}"), i, 1000 + i, "user", "user_prompt");
            zcode_part(
                &conn,
                &format!("p{i}"),
                &format!("m{i}"),
                1,
                &format!(r#"{{"type":"text","text":"big{i}"}}"#),
            );
        }
        let r = read_session_messages_impl(big.path(), None, None, "zcode", SID, 999_999, 0, false)
            .unwrap()
            .messages;
        assert_eq!(r.len(), 1000, "limit 上限截回 1000");
        assert_eq!(r[0].content, "big1", "截去最旧的 1 条（文件序头部）");
    }

    #[test]
    fn zcode_missing_session_or_db_errs() {
        let tmp = tempfile::tempdir().unwrap();
        // 库不存在
        assert!(read_session_messages_with(tmp.path(), "zcode", SID, 200).is_err());
        // 库在但会话不在
        let conn = zcode_db(&tmp.path().join(".zcode/cli/db/db.sqlite"));
        zcode_msg(&conn, "m1", 1, 1000, "user", "user_prompt");
        zcode_part(&conn, "p1", "m1", 1, r#"{"type":"text","text":"hi"}"#);
        let r = read_session_messages_with(
            tmp.path(),
            "zcode",
            "sess_ffffffff-ffff-ffff-ffff-ffffffffffff",
            200,
        );
        assert!(r.is_err());
    }

    // ==== dsh（黄金夹具 + tmp home zstd 代际文件）====

    fn dsh_fixture(name: &str) -> String {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/dsh")
            .join(name);
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("读取夹具失败 {p:?}: {e}"))
    }

    #[test]
    fn dsh_pending_approval_requires_matching_open_call() {
        let text = dsh_fixture("sample9-v4-approval-pending.sanitized.jsonl");
        let project = |text: &str| {
            map_dsh_events(&crate::monitor::dsh::log::parse_events(text))
                .into_iter()
                .flat_map(|m| m.blocks)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            project(&text),
            vec![SessionMessageBlock::DshApproval {
                call_id: "mock-call-1".into(),
                sandbox_permission: Some(SandboxPermission::DangerFullAccess),
                full_access: true
            }]
        );
        assert!(project(&text.replace("approval/asked", "other")).is_empty());
        assert!(project(&text.replace(r#"toolName": "bash"#, r#"toolName": "other"#)).is_empty());
        for event in ["approval/decided", "turn/end", "turn/start"] {
            let close = serde_json::json!({"type":event,"seq":12,"time":1789312075100_i64,
                "data":{"id":"6513241d-2d17-4104-a25f-ee115140f8e6"}});
            assert!(project(&format!("{text}\n{close}\n")).is_empty());
        }
    }

    /// 黄金样本 sample5 映射：真人输入保留、注入（agent-instructions / plugin /
    /// skill-catalog）过滤；同一调用（内嵌块 id 与 tool/call callId 同 id）去重后
    /// 恰好一条 tool-call（fix round 1 Important 2）
    #[test]
    fn dsh_sanitized_fixture_filters_injection_and_maps_tools() {
        let text = dsh_fixture("sample5-approval-pending.sanitized.jsonl");
        let events = crate::monitor::dsh::log::parse_events(&text);
        let msgs = map_dsh_events(&events);
        // 真人输入在板（M0 F8：source.kind=="user" 才是真人）
        assert!(
            msgs.iter()
                .any(|m| m.kind == "user" && m.content.contains("run a command")),
            "真人输入必须出条目"
        );
        // 注入过滤：agent-instructions / skill-catalog / plugin 的大段注入不得出条目
        let injected = msgs.iter().any(|m| {
            m.kind == "user" && (m.content.contains("chars") || m.content.contains("AGENTS"))
        });
        assert!(!injected, "注入 user/message 必须被过滤");
        // 同一调用两路呈现（assistant content 内嵌块 id == tool/call callId，均 bash）：
        // 按调用 id 去重后恰好 1 条，不得在板上看成两次调用
        let tool_calls: Vec<&SessionMessage> =
            msgs.iter().filter(|m| m.kind == "tool-call").collect();
        assert_eq!(
            tool_calls.len(),
            1,
            "同 id 调用必须去重为一条，实得 {tool_calls:?}"
        );
        assert_eq!(tool_calls[0].tool_name.as_deref(), Some("bash"));
        assert!(
            tool_calls[0]
                .tool_args
                .as_deref()
                .is_some_and(|a| !a.is_empty()),
            "arguments（JSON 字符串）应透传为 toolArgs"
        );
        // 记账事件（session / turn / step / approval / session/title / system/message）不出条目
        assert!(!msgs
            .iter()
            .any(|m| m.kind == "user" && m.content.contains("permission")));
    }

    /// 去重防御：调用 id 缺失（内嵌块无 id / tool/call 无 callId）时保守保留两条——
    /// 无键可判等，去重有误杀真实并行调用的风险
    #[test]
    fn dsh_tool_calls_without_ids_are_kept_separately() {
        let events = vec![
            crate::monitor::dsh::log::DshEvent {
                kind: "assistant/message".into(),
                seq: Some(1),
                time: Some(10),
                data: serde_json::json!({
                    "message": { "content": [
                        { "type": "tool-call", "name": "bash" }
                    ]}
                }),
            },
            crate::monitor::dsh::log::DshEvent {
                kind: "tool/call".into(),
                seq: Some(2),
                time: Some(11),
                data: serde_json::json!({ "name": "bash", "arguments": "{}" }),
            },
        ];
        let msgs = map_dsh_events(&events);
        let tool_calls: Vec<&SessionMessage> =
            msgs.iter().filter(|m| m.kind == "tool-call").collect();
        assert_eq!(
            tool_calls.len(),
            2,
            "id 缺失时不得去重（无键判等，保守保留）"
        );
    }

    /// tool/result 事件 → tool-result 条目（sample2 含 isError 工具失败样本）
    #[test]
    fn dsh_tool_result_maps_from_fixture() {
        let text = dsh_fixture("sample2-tool-error.sanitized.jsonl");
        let events = crate::monitor::dsh::log::parse_events(&text);
        let msgs = map_dsh_events(&events);
        let results: Vec<&SessionMessage> =
            msgs.iter().filter(|m| m.kind == "tool-result").collect();
        assert!(!results.is_empty(), "tool/result 必须映射 tool-result");
        assert!(
            results.iter().any(|m| m.content.contains("Error")),
            "工具结果文本应进入 content"
        );
        assert!(!results[0].collapsed, "tool-result 不折叠");
    }

    /// reasoning 块 → thinking（黄金样本无 reasoning 形态，合成事件补位）
    #[test]
    fn dsh_reasoning_block_maps_to_thinking() {
        let events = vec![crate::monitor::dsh::log::DshEvent {
            kind: "assistant/message".into(),
            seq: Some(1),
            time: Some(42),
            data: serde_json::json!({
                "message": { "content": [
                    { "type": "reasoning", "text": "推理过程" },
                    { "type": "text", "text": "结论" }
                ]}
            }),
        }];
        let msgs = map_dsh_events(&events);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].kind, "thinking");
        assert_eq!(msgs[0].content, "推理过程");
        assert!(msgs[0].collapsed);
        assert_eq!(msgs[1].kind, "assistant");
    }

    /// 在指定 dsh 根下写一个 zstd 代际会话（tmp 夹具共享助手）
    fn write_dsh_generation(dsh_root: &Path, session_id: &str) {
        let header = format!(
            r#"{{"type":"session","version":3,"id":"{session_id}","cwd":"/tmp/proj","createdAt":1000,"isSeeded":false}}"#
        );
        let events = concat!(
            r#"{"type":"turn/start","seq":4,"data":{}}"#,
            "\n",
            r#"{"type":"user/message","seq":8,"time":1111,"data":{"content":[{"type":"text","text":"hi dsh"}],"source":{"kind":"user"}}}"#,
            "\n",
            r#"{"type":"assistant/message","seq":9,"time":1112,"data":{"message":{"content":[{"type":"text","text":"done"}]}}}"#,
            "\n",
        );
        let frame = zstd::stream::encode_all(format!("{header}\n{events}").as_bytes(), 3).unwrap();
        let sess = dsh_root
            .join("sessions")
            .join("--proj--")
            .join("escaped~dir");
        std::fs::create_dir_all(&sess).unwrap();
        std::fs::write(sess.join("session.v3.jsonl.zstd"), &frame).unwrap();
    }

    /// 分页用例共享助手：header + 任意事件文本 → zstd 代际会话（与
    /// `write_dsh_generation` 同落盘形态，事件集可参数化）。
    fn write_dsh_session_text(dsh_root: &Path, session_id: &str, events: &str) {
        let header = format!(
            r#"{{"type":"session","version":3,"id":"{session_id}","cwd":"/tmp/proj","createdAt":1000,"isSeeded":false}}"#
        );
        let frame = zstd::stream::encode_all(format!("{header}\n{events}").as_bytes(), 3).unwrap();
        let sess = dsh_root.join("sessions").join("--proj--").join("paged-dir");
        std::fs::create_dir_all(&sess).unwrap();
        std::fs::write(sess.join("session.v3.jsonl.zstd"), &frame).unwrap();
    }

    #[test]
    fn dsh_pending_approval_checks_current_generation_and_exact_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let text = dsh_fixture("sample9-v4-approval-pending.sanitized.jsonl");
        let events = text.split_once('\n').unwrap().1;
        write_dsh_session_text(root, "session-approval", events);
        let check =
            |call, scope| dsh_approval_pending(root, "session-approval", call, "bash", scope);
        assert!(
            !check("mock-call-1", SandboxPermission::DangerFullAccess),
            "脱敏参数不能写入"
        );
        let make_args = |command: &str, scope: &str| {
            serde_json::to_string(
                &serde_json::json!({"command":command,"sandbox_permissions":scope}).to_string(),
            )
            .unwrap()
        };
        let marker = r#""<redacted text: 141 chars>""#;
        let args = make_args("echo approved", "danger-full-access");
        let events = events.replace(marker, &args);
        let other = serde_json::json!({"type":"approval/asked","seq":12,
            "data":{"id":"other","toolName":"bash","callId":"mock-call-1","reason":"escalate sandbox to danger-full-access: other"}});
        for bad in [
            events.replace(&args, &make_args("   ", "danger-full-access")),
            events.replace(&args, &make_args("echo approved", "workspace-write")),
            events.replacen(&args, &make_args("echo different", "danger-full-access"), 1),
            events.replace("tool/call", "other/call"),
            format!("{events}\n{other}\n"),
        ] {
            write_dsh_session_text(root, "session-approval", &bad);
            assert!(!check("mock-call-1", SandboxPermission::DangerFullAccess));
        }
        write_dsh_session_text(root, "session-approval", &events);
        assert!(check("mock-call-1", SandboxPermission::DangerFullAccess));
        assert!(!check("other-call", SandboxPermission::DangerFullAccess));
        assert!(!check("mock-call-1", SandboxPermission::WorkspaceWrite));
        let decided = serde_json::json!({"type":"approval/decided","seq":12,
            "data":{"id":"6513241d-2d17-4104-a25f-ee115140f8e6","outcome":"rejected"}});
        write_dsh_session_text(root, "session-approval", &format!("{events}\n{decided}\n"));
        assert!(!check("mock-call-1", SandboxPermission::DangerFullAccess));
    }

    #[test]
    fn dsh_content_only_fully_reads_the_matching_session() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".dsh");
        let project = root.join("sessions/--proj--");
        std::fs::create_dir_all(project.join("first")).unwrap();
        std::fs::create_dir_all(project.join("second")).unwrap();
        let dirs: Vec<_> = std::fs::read_dir(&project)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        let other = &dirs[0];
        let target = std::fs::canonicalize(&dirs[1]).unwrap();
        let mut bytes = b"{\"id\":\"session-other\"}\n".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', 4 * 1024 * 1024));
        std::fs::write(
            other.join("session.v3.jsonl.zstd"),
            zstd::stream::encode_all(bytes.as_slice(), 1).unwrap(),
        )
        .unwrap();
        let target_text = concat!("{\"id\":\"session-target\"}\n", "{\"type\":\"user/message\",\"seq\":8,\"data\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}],\"source\":{\"kind\":\"user\"}}}\n");
        std::fs::write(target.join("session.jsonl"), target_text).unwrap();
        let reads = std::sync::Mutex::new(Vec::new());
        for _ in 0..2 {
            let page =
                read_dsh_messages_with_reader(tmp.path(), None, "session-target", 200, 0, |dir| {
                    reads.lock().unwrap().push(dir.to_path_buf());
                    crate::monitor::dsh::log::read_best_generation(dir)
                })
                .unwrap();
            assert!(!page.messages.is_empty());
        }
        let reads = reads.lock().unwrap();
        assert_eq!(reads.len(), 2);
        assert!(reads.iter().all(|p| p == &target));
    }

    /// tmp home 上的代际文件读取：header.id 匹配路由到会话；未知 id → Err。
    /// 默认根 = home/.dsh（home 为 dsh 数据根，与 dsh_home_with 的回落分支同形）
    #[test]
    fn dsh_reads_zstd_generation_by_header_id() {
        let tmp = tempfile::tempdir().unwrap();
        write_dsh_generation(&tmp.path().join(".dsh"), "session-abc");

        let msgs = read_session_messages_with(tmp.path(), "dsh", "session-abc", 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(kinds, vec!["user", "assistant"], "turn/start 不出条目");
        assert_eq!(msgs[0].content, "hi dsh");
        assert_eq!(msgs[0].ts, Some(1111));
        // 未知会话 → Err（404 语义）
        assert!(read_session_messages_with(tmp.path(), "dsh", "session-other", 200).is_err());
    }

    /// fix round 1 Important 1：$DSH_HOME 重定向必须与看板同源（M0 F14：env >
    /// ~/.dsh，生产扫描是 scan_sessions(&dsh_home())）。env 值以**参数**注入
    /// （测试绝不读真实进程 env，杜绝与并行 env 测试互踩）：
    /// Some(env 根) → 命中 env 根下会话；None（env 未设形态）→ 回落 home/.dsh
    #[test]
    fn dsh_env_home_redirects_data_root() {
        let tmp = tempfile::tempdir().unwrap();
        let env_dir = tempfile::tempdir().unwrap();
        // 会话数据在 env 根下；home 下无任何 dsh 数据（旧的「恒 ~/.dsh」实现在此必红）
        write_dsh_generation(env_dir.path(), "session-abc");
        let env = env_dir.path().to_str().unwrap().to_string();

        let msgs = read_dsh_messages_with(tmp.path(), Some(env.as_str()), "session-abc", 200, 0)
            .unwrap()
            .messages;
        assert_eq!(msgs[0].content, "hi dsh", "env 根指向必须生效");
        // env 未设（None）→ 回落 home/.dsh → 找不到（数据只在 env 根下）
        assert!(read_dsh_messages_with(tmp.path(), None, "session-abc", 200, 0).is_err());
    }

    // ==== Claude（合成 JSONL 行）====

    #[test]
    fn claude_maps_blocks_and_skips_meta() {
        let lines = vec![
            // 记账行：summary / file-history-snapshot → 跳过
            r#"{"type":"summary","summary":"标题","leafUuid":"x"}"#.to_string(),
            r#"{"type":"file-history-snapshot","messageId":"m"}"#.to_string(),
            // isMeta 注入行 → 跳过
            r#"{"type":"user","isMeta":true,"timestamp":"2026-09-15T00:00:00.000Z","message":{"role":"user","content":"<系统注入>"}}"#.to_string(),
            // 真实用户消息（content 字符串形态）
            r#"{"type":"user","timestamp":"2026-09-15T00:00:01.000Z","message":{"role":"user","content":"查一下状态"}}"#.to_string(),
            // assistant：thinking + tool_use + text
            r#"{"type":"assistant","timestamp":"2026-09-15T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"想一想"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}},{"type":"text","text":"好了"}]}}"#.to_string(),
            // user 侧 tool_result（块数组形态）
            r#"{"type":"user","timestamp":"2026-09-15T00:00:03.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"total 0"}]}}"#.to_string(),
        ];
        let msgs = map_claude_lines(&lines);
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["user", "thinking", "tool-call", "assistant", "tool-result"]
        );
        assert_eq!(msgs[0].content, "查一下状态");
        // timestamp 是 ISO 8601 → epoch 毫秒（期望值就地解析，不写魔法数字）
        assert_eq!(
            msgs[0].ts,
            chrono::DateTime::parse_from_rfc3339("2026-09-15T00:00:01.000Z")
                .ok()
                .map(|dt| dt.timestamp_millis())
        );
        assert_eq!(msgs[2].tool_name.as_deref(), Some("Bash"));
        assert!(msgs[2]
            .tool_args
            .as_deref()
            .unwrap_or_default()
            .contains("\"command\":\"ls\""));
        assert_eq!(msgs[4].content, "total 0");
    }

    /// Bug 1 修复（M3 验收）：胖 JSONL（>512KB）头部被字节尾窗切掉——内容层必须
    /// 报告 truncated，且放大 limit 时字节窗同放大（512KB×⌈limit/200⌉）、头部行回归。
    /// 这是「加载更早消息」死功能的根因之一：按钮出现后重拉拿不到更早内容
    #[test]
    fn claude_fat_file_reports_truncation_and_grows_window_with_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".claude/projects/-Users-x-demo");
        std::fs::create_dir_all(&dir).unwrap();
        // 头部小行（首条用户指令）+ 600KB 大行 + 尾行：512KB 窗必切进大行
        let big_text = "x".repeat(600 * 1024);
        let head = r#"{"type":"user","timestamp":"2026-09-15T00:00:01.000Z","message":{"role":"user","content":"首条指令"}}"#;
        let fat = format!(
            r#"{{"type":"assistant","timestamp":"2026-09-15T00:00:02.000Z","message":{{"role":"assistant","content":[{{"type":"text","text":"{big_text}"}}]}}}}"#
        );
        let tail = r#"{"type":"assistant","timestamp":"2026-09-15T00:00:03.000Z","message":{"role":"assistant","content":[{"type":"text","text":"尾行"}]}}"#;
        std::fs::write(
            dir.join(format!("{UUID}.jsonl")),
            format!("{head}\n{fat}\n{tail}\n"),
        )
        .unwrap();

        // limit=200：字节窗 512KB → truncated=true，头部行缺席（旧实现的静默截断）
        let page =
            read_session_messages_impl(tmp.path(), None, None, "claude", UUID, 200, 0, false)
                .unwrap();
        assert!(page.truncated, "超窗文件必须报告头部截断");
        assert!(
            !page.messages.iter().any(|m| m.content == "首条指令"),
            "窗外的头部行本页不可见"
        );
        // limit=400：字节窗放大到 1MB → 全文件进窗，头部行回归
        let page =
            read_session_messages_impl(tmp.path(), None, None, "claude", UUID, 400, 0, false)
                .unwrap();
        assert!(!page.truncated, "放大窗后不得再报告截断");
        assert_eq!(page.messages[0].content, "首条指令", "头部行必须可见");
    }

    /// B2.3 复审 Important 2 / Critical 2：真实 JSONL 读取链——目标 user 消息在
    /// 前、150 条大输出在后（总量 < 512KB 字节窗），严格读仍能拿到该 user 的 ts，
    /// 确认证据按 ts 判据命中（不被工具输出挤出）。
    #[test]
    fn claude_large_tool_burst_keeps_target_user_ts() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".claude/projects/-Users-x-demo");
        std::fs::create_dir_all(&dir).unwrap();
        let target = "please run tests [mobile Mac]";
        let mut content = String::new();
        content.push_str(&format!(
            r#"{{"type":"user","timestamp":"2026-09-15T00:00:01.000Z","message":{{"role":"user","content":"{target}"}}}}"#
        ));
        content.push('\n');
        for i in 0..150 {
            let big = "tool-output-line ".repeat(110);
            content.push_str(&format!(
                r#"{{"type":"assistant","timestamp":"2026-09-15T00:00:02.000Z","message":{{"role":"assistant","content":[{{"type":"text","text":"{big} #{i}"}}]}}}}"#
            ));
            content.push('\n');
        }
        std::fs::write(dir.join(format!("{UUID}.jsonl")), content).unwrap();

        let page = read_session_messages_impl(tmp.path(), None, None, "claude", UUID, 200, 0, true)
            .unwrap();
        let target_msg = page
            .messages
            .iter()
            .find(|m| m.role == "user" && m.content == target)
            .unwrap_or_else(|| {
                panic!(
                    "目标 user 消息必须仍在窗口内（count={}, truncated={}, first={:?}）",
                    page.messages.len(),
                    page.truncated,
                    page.messages
                        .first()
                        .map(|m| m.content.chars().take(40).collect::<String>())
                )
            });
        assert!(target_msg.ts.is_some(), "user 消息必须带 ts 才能做位置判定");

        let baseline = crate::inject::confirm::ConfirmBaseline {
            available: true,
            last_user_ts: Some(0),
            user_contents: Vec::new(),
            captured_at_ms: 0,
        };
        assert_eq!(
            crate::inject::confirm::confirm_evidence(&page, &baseline, target),
            crate::inject::confirm::ConfirmEvidence::Hit,
            "大输出不得把目标 user 挤出 ts 判据"
        );
    }

    #[test]
    fn claude_reads_file_by_session_id() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".claude/projects/-Users-x-demo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{UUID}.jsonl")),
            r#"{"type":"user","timestamp":"2026-09-15T00:00:01.000Z","message":{"role":"user","content":"hi claude"}}"#,
        )
        .unwrap();
        let msgs = read_session_messages_with(tmp.path(), "claude", UUID, 200)
            .unwrap()
            .messages;
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "hi claude");
        assert!(read_session_messages_with(
            tmp.path(),
            "claude",
            "ffffffff-ffff-ffff-ffff-ffffffffffff",
            200
        )
        .is_err());
    }

    // ==== 2026-10-09 观察台 T4：claude 子 agent 详情读取 ====

    /// 子转写 → SessionMessage（map_claude_lines 复用：thinking/tool_use/tool_result
    /// 全量映射；attachment 行无 message.content 天然跳过——乙.3.1 噪声过滤免费继承）
    #[test]
    fn claude_subagent_messages_maps_transcript() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp
            .path()
            .join(".claude/projects/-Users-x-demo/s1/subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("agent-abg-test-1111.jsonl"),
            concat!(
                r#"{"type":"user","timestamp":"2026-10-08T14:55:56.488Z","message":{"role":"user","content":"<teammate-message teammate_id=\"team-lead\">设计新方案</teammate-message>"}}"#, "\n",
                r#"{"type":"attachment","timestamp":"2026-10-08T14:55:57Z","attachment":{"path":"x"}} "#, "\n",
                r#"{"type":"assistant","timestamp":"2026-10-08T14:56:10Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"先看目录"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#, "\n",
                r#"{"type":"user","timestamp":"2026-10-08T14:56:12Z","message":{"role":"user","content":[{"type":"tool_result","content":"file-a\nfile-b"}]}}"#, "\n",
            ),
        )
        .unwrap();
        let pg =
            read_claude_subagent_messages_with(tmp.path(), "s1", "abg-test-1111", 200).unwrap();
        let kinds: Vec<&str> = pg.messages.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(kinds, ["user", "thinking", "tool-call", "tool-result"]);
        assert_eq!(
            pg.messages[0].content,
            "<teammate-message teammate_id=\"team-lead\">设计新方案</teammate-message>"
        );
        assert_eq!(pg.messages[2].tool_name.as_deref(), Some("Bash"));
        assert!(!pg.truncated);
    }

    /// 会话/转写不存在 → Err（端点映射 404）；subagent_id 穿越形态由端点 400 拦截
    #[test]
    fn claude_subagent_messages_missing_is_err() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(read_claude_subagent_messages_with(tmp.path(), "nope", "x", 200).is_err());
        let dir = tmp
            .path()
            .join(".claude/projects/-Users-x-demo/s2/subagents");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(
            read_claude_subagent_messages_with(tmp.path(), "s2", "ghost", 200).is_err(),
            "会话在、转写不在 → Err"
        );
    }

    /// 终审修复回归锁：入口 clamp(1,1000)（评审 P1-2）——limit=0 若不夹取，
    /// finalize(·, 0) 会产出空消息表；夹取后返回末 1 条（非空）。clamp 无此测试
    /// 则被删不会红
    #[test]
    fn claude_subagent_messages_limit_zero_is_clamped_to_one() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp
            .path()
            .join(".claude/projects/-Users-x-demo/s1/subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("agent-abg-clamp-1111.jsonl"),
            concat!(
                r#"{"type":"user","timestamp":"2026-10-08T14:55:56.488Z","message":{"role":"user","content":"任务原文"}}"#, "\n",
                r#"{"type":"assistant","timestamp":"2026-10-08T14:56:10Z","message":{"role":"assistant","content":"步骤 1"}}"#, "\n",
                r#"{"type":"assistant","timestamp":"2026-10-08T14:56:40Z","message":{"role":"assistant","content":"步骤 2"}}"#, "\n",
            ),
        )
        .unwrap();
        let pg = read_claude_subagent_messages_with(tmp.path(), "s1", "abg-clamp-1111", 0).unwrap();
        assert_eq!(pg.messages.len(), 1, "limit=0 → 夹取为 1 → 恰返回末 1 条");
        assert_eq!(pg.messages[0].seq, 0, "finalize 重新编 seq（单条恒 0）");
        assert!(!pg.truncated);
    }

    // ==== 计划形态升格（T1 一等卡片，按形态不按工具名）====

    /// ① claude JSONL：tool_use(input.plan=非空 markdown) → kind="plan" 一等消息
    /// （content=计划原文、role=assistant、collapsed=false、tool_name 保留、tool_args 清空）
    #[test]
    fn claude_plan_input_promotes_to_first_class_plan_message() {
        let lines = vec![r##"{"type":"assistant","timestamp":"2026-09-15T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"ExitPlanMode","input":{"plan":"# 执行计划\n\n- 第一步\n- 第二步"}}]}}"##.to_string()];
        let msgs = map_claude_lines(&lines);
        assert_eq!(msgs.len(), 1, "升格后只产 plan 一条，不产 tool-call");
        let m = &msgs[0];
        assert_eq!(m.kind, "plan");
        assert_eq!(m.role, "assistant");
        assert_eq!(
            m.content, "# 执行计划\n\n- 第一步\n- 第二步",
            "计划原文原样"
        );
        assert!(!m.collapsed, "plan 默认展开（一等卡片）");
        assert_eq!(m.tool_name.as_deref(), Some("ExitPlanMode"), "工具名保留");
        assert_eq!(m.tool_args, None, "参数串不透传（正文已升格）");
    }

    /// ② input.plan 空串 / 空白 / 缺失 → 维持 tool-call 原样（不升格、不丢条目）
    #[test]
    fn claude_empty_or_missing_plan_keeps_tool_call() {
        let lines = vec![
            // plan 空串
            r#"{"type":"assistant","timestamp":"2026-09-15T00:00:01.000Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"ExitPlanMode","input":{"plan":""}}]}}"#.to_string(),
            // plan 纯空白（trim 口径视同空）
            r#"{"type":"assistant","timestamp":"2026-09-15T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"ExitPlanMode","input":{"plan":"  \n "}}]}}"#.to_string(),
            // 无 plan 字段（普通工具）
            r#"{"type":"assistant","timestamp":"2026-09-15T00:00:03.000Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t3","name":"Bash","input":{"command":"ls"}}]}}"#.to_string(),
            // args 非 JSON 形态（防御：解析失败维持原状，不 panic）
            r#"{"type":"assistant","timestamp":"2026-09-15T00:00:04.000Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t4","name":"Weird","input":"raw-string"}]}}"#.to_string(),
        ];
        let msgs = map_claude_lines(&lines);
        assert_eq!(msgs.len(), 4, "四条都保留（形态不达标不升格也不丢弃）");
        for (i, m) in msgs.iter().enumerate() {
            assert_eq!(m.kind, "tool-call", "第 {i} 条应维持 tool-call");
            assert!(m.collapsed, "tool-call 默认折叠语义不变");
            assert!(m.tool_args.is_some(), "参数串原样透传");
        }
    }

    /// ③ 非 ExitPlanMode 工具名但 input.plan 非空 → 同样升格（「按形态不按工具名」
    /// 的回归锁——zcode 等工具记录的是显示 title，按名字匹配会漏）
    #[test]
    fn plan_promotion_is_form_based_not_name_based() {
        let msgs = map_claude_lines(vec![r###"{"type":"assistant","timestamp":"2026-09-15T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"SomeCustomPlanner","input":{"plan":"## 方案正文"}}]}}"###.to_string()].as_slice());
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind, "plan", "工具名无关，形态命中即升格");
        assert_eq!(msgs[0].content, "## 方案正文");
        assert_eq!(msgs[0].tool_name.as_deref(), Some("SomeCustomPlanner"));
    }

    // ==== Codex（rollout 合成行 + thread_history tmp sqlite）====

    // ---- 批次丙 T4：`<proposed_plan>` 剥标签升格 ----

    /// T4 纯函数：开闭标签剥出 + 前导文本分离（真实形态取自本机 rollout 实录）
    #[test]
    fn split_proposed_plan_handles_real_shape() {
        // 真机实录形态：前导文本 + 标签 + markdown 计划 + 闭标签
        let real = "未收到选择，按规则采用推荐默认：历史档案保留原样。以下是修复计划。\n\n<proposed_plan>\n# 修复 DM 文档同步遗留风险\n\n## 根因\n1. xxx\n</proposed_plan>";
        let (pre, plan) = split_proposed_plan(real).expect("真实形态必须可剥");
        assert_eq!(
            pre,
            "未收到选择，按规则采用推荐默认：历史档案保留原样。以下是修复计划。"
        );
        assert_eq!(plan, "# 修复 DM 文档同步遗留风险\n\n## 根因\n1. xxx");
        assert!(!plan.contains("proposed_plan"), "剥离后不得有标签残留");

        // 无前导文本（标签在开头）
        let (pre, plan) = split_proposed_plan("<proposed_plan># P</proposed_plan>").unwrap();
        assert!(pre.is_empty());
        assert_eq!(plan, "# P");

        // 退化形态 → None（不升格，不猜）
        for bad in [
            "普通消息，没有标签",
            "<proposed_plan>只有开标签",
            "</proposed_plan>先闭后开<proposed_plan>",
            "<proposed_plan>   </proposed_plan>", // 空白内容
            "<proposed_plan></proposed_plan>",    // 空内容
        ] {
            assert!(
                split_proposed_plan(bad).is_none(),
                "退化形态不得升格: {bad}"
            );
        }
    }

    /// T4：assistant 文本含 `<proposed_plan>` → 产 [前导 assistant 文本, plan 一等卡]
    /// （kind=plan、collapsed=false、content=剥标签后的 markdown）
    #[test]
    fn codex_proposed_plan_promotes_to_plan_card() {
        let text = "说明一句。\n<proposed_plan>\n# 计划标题\n\n- 步骤一\n</proposed_plan>";
        let msgs = SessionMessage::assistant_text(text, Some(123));
        assert_eq!(msgs.len(), 2, "前导文本 + 计划卡两条");
        assert_eq!(msgs[0].kind, "assistant");
        assert_eq!(msgs[0].content, "说明一句。");
        assert_eq!(msgs[1].kind, "plan", "标签内容升格一等计划卡");
        assert_eq!(msgs[1].content, "# 计划标题\n\n- 步骤一");
        assert!(
            !msgs[1].content.contains("proposed_plan"),
            "计划卡不得有标签残留（T4 验收）"
        );
        assert!(!msgs[1].collapsed, "一等卡默认展开");
        assert_eq!(msgs[1].role, "assistant");
        assert_eq!(msgs[1].seq, 0, "seq 由调用方统一编号（构造器恒 0）");
    }

    /// T4 端到端：codex rollout 的 assistant message 行 → 消息流出现 kind=plan
    /// （走 `map_codex_lines` 真实分派路径，非只测纯函数）
    #[test]
    fn codex_rollout_assistant_with_plan_tag_yields_plan_kind() {
        let line = r#"{"timestamp":"2026-08-03T17:16:27.100Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"以下是计划。\n<proposed_plan>\n## 方案\n1. 做 A\n</proposed_plan>"}]}}"#;
        let msgs = map_codex_lines(&[line.to_string()]);
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["assistant", "plan"],
            "升格后两条（前导 + 计划）"
        );
        assert_eq!(msgs[1].content, "## 方案\n1. 做 A");
        assert!(!msgs[1].content.contains("proposed_plan"));
        // 无标签的 assistant 消息不受影响（零回归）
        let plain = r#"{"timestamp":"2026-08-03T17:16:27.100Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"普通回复"}]}}"#;
        let msgs = map_codex_lines(&[plain.to_string()]);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind, "assistant");
    }

    // ---- 批次丙 T7：计划文件引用识别 ----

    /// T7 纯函数：kimi 实测原文形态（"Wrote N bytes to …/plans/x.md"）→ 完整路径
    #[test]
    fn extract_plan_file_ref_handles_real_wire_text() {
        // 本机 kimi wire 实测原文（Write 工具结果）
        let real = "Wrote 4263 bytes to C:/Users/bunny/.kimi-code/sessions/wd_test_72c4040eb71a/session_46b9cd5f-c817-4b84-a7ef-ee1ff8a4c59d/agents/main/plans/miss-martian-she-hulk-beast.md";
        assert_eq!(
            extract_plan_file_ref(real).as_deref(),
            Some("C:/Users/bunny/.kimi-code/sessions/wd_test_72c4040eb71a/session_46b9cd5f-c817-4b84-a7ef-ee1ff8a4c59d/agents/main/plans/miss-martian-she-hulk-beast.md")
        );
        // Windows 反斜杠形态
        let win = r"Wrote 12 bytes to C:\Users\u\.kimi-code\sessions\s\agents\main\plans\p.md";
        assert_eq!(
            extract_plan_file_ref(win).as_deref(),
            Some(r"C:\Users\u\.kimi-code\sessions\s\agents\main\plans\p.md")
        );
        // 前缀变体
        assert!(extract_plan_file_ref("Plan file: /w/plans/a.md").is_some());
        assert!(extract_plan_file_ref("Planning: /w/plans/a.md").is_some());
        // 引号包裹（工具结果里 JSON 转义后的常见形态）
        assert_eq!(
            extract_plan_file_ref(r#""/w/plans/a.md""#).as_deref(),
            Some("/w/plans/a.md")
        );

        // 不命中：无 plans/ / 非 .md / 文件名含空白（防吞整句）
        for bad in [
            "Wrote 5 bytes to /w/other/x.md",
            "plans/note.txt",
            "普通回复，没有路径",
            "plans/ two words.md",
        ] {
            assert!(
                extract_plan_file_ref(bad).is_none(),
                "不得命中: {bad:?} → {:?}",
                extract_plan_file_ref(bad)
            );
        }
    }

    /// T7：工具结果含计划文件引用 → 产 [tool-result 原文, plan-file 卡]（原文不丢）
    #[test]
    fn plan_file_ref_yields_card_alongside_tool_result() {
        let text = "Wrote 99 bytes to /w/plans/round-1.md";
        let msgs = SessionMessage::tool_result_with_plan_ref(text, Some(7));
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].kind, "tool-result", "工具结果原文保留");
        assert_eq!(msgs[0].content, text);
        assert_eq!(msgs[1].kind, "plan-file", "追加计划文件卡");
        assert_eq!(msgs[1].content, "/w/plans/round-1.md");
        assert!(!msgs[1].collapsed, "入口卡默认展开");

        // 无引用 → 只产 tool-result（零回归）
        let plain = SessionMessage::tool_result_with_plan_ref("ok", Some(7));
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].kind, "tool-result");
    }

    // ---- 丁T2：kimi `interaction.request`（计划审批）→ 计划双卡（裁1）----

    /// 真实形态夹具（本机 wire 实录，`wd_proj-ki1_89e8318bc1ff`）——`display.plan`
    /// **内联全文** + `display.path` 落盘路径。缩录正文为最小可辨形态。
    fn kimi_plan_review_line() -> String {
        r##"{"type":"interaction.request","agentId":"main","id":"approval_38a02479","kind":"approval","toolCallId":"call_546f","request":{"id":"approval_38a02479","sessionId":"session_5f4b","agentId":"main","turnId":0,"toolCallId":"call_546f","toolName":"ExitPlanMode","action":"Presenting plan and exiting plan mode","display":{"kind":"plan_review","plan":"# Plan: Create hi.txt\n\n## Goal\nCreate `hi.txt`.\n","path":"C:/Users/u/.kimi-code/sessions/wd_x/session_y/agents/main/plans/rogue-multiple-man-fire.md"}},"time":1789977432472}"##.to_string()
    }

    /// 丁T2 主用例：`interaction.request(kind=approval, display.kind=plan_review)` →
    /// 消息流产**计划双卡**（裁1「能上就都上」）：
    /// - `kind="plan"`（正文卡）= `display.plan` 内联全文（**不读文件**——wire 已给全文）；
    /// - `kind="plan-file"`（文件卡）= `display.path`（前端「查看计划」读文件预览）。
    ///
    /// 修复的根因（问题 3 的正文半）：`interaction.*` 原被 `_ => {}` 整类跳过，kimi 的
    /// 计划正文因此**从未进入消息流**——终端里看得见、手机上看不见。
    #[test]
    fn kimi_plan_review_yields_plan_and_file_cards() {
        let msgs = map_kimi_lines(&[kimi_plan_review_line()]);
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["plan", "plan-file"],
            "计划审批 → 正文卡 + 文件卡（正文在前，文件入口在后）"
        );
        assert_eq!(
            msgs[0].content, "# Plan: Create hi.txt\n\n## Goal\nCreate `hi.txt`.\n",
            "正文卡 = display.plan 内联全文（markdown 原文，不做任何加工）"
        );
        assert!(!msgs[0].collapsed, "正文卡恒展开（一等卡语义）");
        assert_eq!(msgs[0].role, "assistant");
        assert_eq!(
            msgs[1].content,
            "C:/Users/u/.kimi-code/sessions/wd_x/session_y/agents/main/plans/rogue-multiple-man-fire.md",
            "文件卡 = display.path（可预览路径原样）"
        );
        assert!(!msgs[1].collapsed, "文件入口卡恒展开");
        // 裁1 硬要求：计划不得以 JSON/未渲染形态留在消息流里
        assert!(
            !msgs.iter().any(|m| m.content.contains("plan_review")
                || m.content.contains("\"display\"")
                || m.kind == "tool-call"),
            "wire 的 interaction JSON 结构不得泄漏进消息流：{msgs:?}"
        );
        assert_eq!(msgs[0].ts, Some(1789977432472));
    }

    /// 丁T2 降级：`display.plan` 缺失/空白但 `display.path` 在场 → **只出文件卡**
    /// （前端「查看计划」按钮读文件，正文照样可达——§2.8 兜底，不假造正文）。
    #[test]
    fn kimi_plan_review_without_inline_plan_yields_file_card_only() {
        for display in [
            r#"{"kind":"plan_review","path":"C:/u/.kimi-code/sessions/s/agents/main/plans/a.md"}"#,
            r#"{"kind":"plan_review","plan":"   ","path":"C:/u/.kimi-code/sessions/s/agents/main/plans/a.md"}"#,
        ] {
            let line = format!(
                r#"{{"type":"interaction.request","id":"approval_1","kind":"approval","request":{{"toolName":"ExitPlanMode","display":{display}}},"time":5}}"#
            );
            let msgs = map_kimi_lines(&[line]);
            let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
            assert_eq!(kinds, vec!["plan-file"], "正文缺失 → 只出文件卡：{display}");
            assert!(msgs[0].content.ends_with("plans/a.md"));
        }
        // 两者皆缺 → 零产出（不产空卡）
        let line = r#"{"type":"interaction.request","id":"approval_1","kind":"approval","request":{"toolName":"ExitPlanMode","display":{"kind":"plan_review"}},"time":5}"#;
        assert!(map_kimi_lines(&[line.to_string()]).is_empty());
    }

    /// 丁T2 范围守卫：**只有 `kind=approval ∧ display.kind=plan_review`** 产计划卡。
    /// 其余 interaction 形态一律零产出（零回归）：
    /// - `file_io`（Write 审批，display 是 {operation,path,content}——**不是计划**，不能
    ///   拿 `path` 当计划文件：本机 wire 实测 file_io 的 path 常指向普通业务文件）；
    /// - `kind=question`（问答，display 无 plan/path）；
    /// - 缺 display / 缺 request / display.kind 未知。
    #[test]
    fn kimi_non_plan_review_interactions_yield_nothing() {
        for line in [
            // file_io：Write 审批（真实形态，path 是业务文件）
            r#"{"type":"interaction.request","id":"a1","kind":"approval","request":{"toolName":"Write","display":{"kind":"file_io","operation":"write","path":"C:/tmp/hi.txt","content":"hi"}},"time":5}"#,
            // command：Bash 审批
            r#"{"type":"interaction.request","id":"a2","kind":"approval","request":{"toolName":"Bash","display":{"kind":"command","command":"ls"}},"time":5}"#,
            // question：问答（不产计划卡——问答走问答端点）
            r#"{"type":"interaction.request","id":"q1","kind":"question","request":{"questions":[{"question":"q","options":[{"label":"a"}]}]},"time":5}"#,
            // 缺 request / 缺 display / 未知 display.kind
            r#"{"type":"interaction.request","id":"a3","kind":"approval","time":5}"#,
            r#"{"type":"interaction.request","id":"a4","kind":"approval","request":{},"time":5}"#,
            r#"{"type":"interaction.request","id":"a5","kind":"approval","request":{"display":{"kind":"todo_list"}},"time":5}"#,
            // resolved：销卡信号，不产消息
            r#"{"type":"interaction.resolved","id":"a1","response":{"decision":"approved"},"time":6}"#,
        ] {
            assert!(
                map_kimi_lines(&[line.to_string()]).is_empty(),
                "非计划审批形态必须零产出：{line}"
            );
        }
    }

    /// 丁T2 端到端：真实 wire 序列（计划文件写入 → 计划审批 → 批准 → ExitPlanMode 回执）
    /// 走完整映射，消息流末态形状与实机一致（plan 卡在场且其后跟着 tool-call/tool-result
    /// ——后者是审批端点的「待决与否」判据输入，见 `remote::api::kimi_plan_approval_pending`）。
    #[test]
    fn kimi_wire_plan_review_sequence_end_to_end() {
        let lines = vec![
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"plan a change"}],"time":1}"#
                .to_string(),
            r##"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"c1","name":"Write","args":{"path":"p.md","content":"# P"}},"time":2}"##.to_string(),
            r#"{"type":"context.append_loop_event","event":{"type":"tool.result","toolCallId":"c1","result":{"output":"Wrote 400 bytes to C:/u/.kimi-code/sessions/s/agents/main/plans/plan-a.md"}},"time":3}"#.to_string(),
            kimi_plan_review_line(),
            r#"{"type":"interaction.resolved","id":"approval_38a02479","response":{"decision":"approved","selectedLabel":"Approve"},"time":4}"#.to_string(),
            r#"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"c2","name":"ExitPlanMode","args":{}},"time":5}"#.to_string(),
            r#"{"type":"context.append_loop_event","event":{"type":"tool.result","toolCallId":"c2","result":{"output":"Exited plan mode."}},"time":6}"#.to_string(),
        ];
        let msgs = map_kimi_lines(&lines);
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "tool-call",
                "tool-result",
                "plan-file",
                "plan",
                "plan-file",
                "tool-call",
                "tool-result"
            ],
            "实机序列末态形状（Write 计划 → T7 文件卡 → 审批正文卡+文件卡 → ExitPlanMode 回执）"
        );
        // 尾部（审批窗口关闭后）：最后一条 plan 之后存在 tool-call/tool-result
        // → 审批端点的「待决」判据必须为假（本用例锁语义契约，判据单测见 api.rs）
        let last_plan = msgs.iter().rposition(|m| m.kind == "plan").unwrap();
        assert!(
            msgs[last_plan + 1..]
                .iter()
                .any(|m| m.kind == "tool-call" || m.kind == "tool-result"),
            "批准后 plan 之后必有工具事件（审批窗口已关）"
        );
    }

    /// T7 端到端：kimi wire 的 tool.result 行 → 消息流出 plan-file（走真实分派路径）
    #[test]
    fn kimi_wire_plan_write_yields_plan_file_kind() {
        let line = r#"{"type":"context.append_loop_event","agentId":"main","event":{"type":"tool.result","toolCallId":"c1","result":{"output":"Wrote 4263 bytes to C:/Users/u/.kimi-code/sessions/wd_x/session_y/agents/main/plans/plan-a.md"}}}"#;
        let msgs = map_kimi_lines(&[line.to_string()]);
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(kinds, vec!["tool-result", "plan-file"]);
        assert!(msgs[1].content.ends_with("plans/plan-a.md"));
        // 普通工具结果零回归
        let plain = r#"{"type":"context.append_loop_event","agentId":"main","event":{"type":"tool.result","toolCallId":"c2","result":{"output":"done"}}}"#;
        assert_eq!(map_kimi_lines(&[plain.to_string()]).len(), 1);
    }

    #[test]
    fn codex_maps_rollout_lines() {
        let lines = vec![
            // session_meta / event_msg 记账 → 跳过
            r#"{"timestamp":"2026-09-06T05:40:24.228Z","type":"session_meta","payload":{"id":"x","cwd":"/w"}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:24.300Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:30.320Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"检查仓库"}]}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:34.579Z","type":"response_item","payload":{"type":"reasoning","summary":["先看 git 状态"]}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:34.952Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"我看一下"}]}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:34.953Z","type":"response_item","payload":{"type":"function_call","id":"fc_1","name":"exec_command","arguments":"{\"cmd\":\"git status\"}"}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:35.831Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"ok"}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:35.887Z","type":"event_msg","payload":{"type":"token_count","info":{}}}"#.to_string(),
        ];
        let msgs = map_codex_lines(&lines);
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["user", "thinking", "assistant", "tool-call", "tool-result"]
        );
        assert_eq!(msgs[0].content, "检查仓库");
        assert_eq!(msgs[1].content, "先看 git 状态");
        assert_eq!(msgs[3].tool_name.as_deref(), Some("exec_command"));
        assert_eq!(
            msgs[3].tool_args.as_deref(),
            Some(r#"{"cmd":"git status"}"#)
        );
        assert_eq!(msgs[4].content, "ok");
    }

    #[test]
    fn codex_request_user_input_async_projects_readonly_questions_in_reading_order() {
        let assistant = |text: &str| {
            serde_json::json!({
                "timestamp": "2026-12-04T10:00:00.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text}]
                }
            })
            .to_string()
        };
        let arguments = serde_json::json!({
            "questions": [
                {"header": "第一题", "question": "先选择哪个目录？", "options": [{"label": "src"}]},
                {"header": "第二题", "question": "是否继续？", "options": [{"label": "继续"}]}
            ]
        })
        .to_string();
        let call = serde_json::json!({
            "timestamp": "2026-12-04T10:00:01.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "id": "fc_async",
                "call_id": "call_async",
                "name": "request_user_input_async",
                "arguments": arguments
            }
        })
        .to_string();
        let messages = map_codex_lines(&[assistant("提问前"), call, assistant("提问后")]);

        assert_eq!(messages.len(), 4);
        assert_eq!(
            messages.iter().map(|m| m.kind.as_str()).collect::<Vec<_>>(),
            vec!["assistant", "assistant", "assistant", "assistant"]
        );
        assert_eq!(
            messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            vec!["提问前", "先选择哪个目录？", "是否继续？", "提问后"]
        );
        assert!(messages.iter().all(|message| !message.collapsed));
        assert!(messages.iter().all(|message| message.tool_name.is_none()));
        assert!(messages.iter().all(|message| message.tool_args.is_none()));
    }

    #[test]
    fn codex_async_question_projection_is_exact_and_ordinary_request_is_unchanged() {
        let arguments = serde_json::json!({
            "questions": [{"question": "普通问题", "options": [{"label": "继续"}]}]
        })
        .to_string();
        let call = |name: &str, arguments: serde_json::Value| {
            serde_json::json!({
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": name,
                    "arguments": arguments,
                }
            })
            .to_string()
        };

        for line in [
            call(
                "request_user_input",
                serde_json::Value::String(arguments.clone()),
            ),
            call(
                "request_user_input_async_suffix",
                serde_json::Value::String(arguments.clone()),
            ),
            call(
                "request_user_input_async",
                serde_json::Value::String("{}".into()),
            ),
            call(
                "request_user_input_async",
                serde_json::Value::String(
                    serde_json::json!({"questions": [{"question": "可见"}, {"options": []}]})
                        .to_string(),
                ),
            ),
            call(
                "request_user_input_async",
                serde_json::json!({"questions": [{"question": "对象参数"}]}),
            ),
        ] {
            let messages = map_codex_lines(&[line]);
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].kind, "tool-call");
            assert!(messages[0].collapsed);
            assert_ne!(messages[0].content, "普通问题");
            assert_ne!(messages[0].content, "可见");
        }
        let ordinary = map_codex_lines(&[call(
            "request_user_input",
            serde_json::Value::String(arguments),
        )]);
        assert_eq!(ordinary[0].tool_name.as_deref(), Some("request_user_input"));
        assert!(ordinary[0].tool_args.is_some());
    }

    #[test]
    fn codex_custom_tool_call_extracts_files() {
        // T5（D5）：apply_patch（custom_tool_call）从整条丢弃改为头行提取上板——
        // md×3（新增×2 + 更新×1）/svg×1 出路径、PNG 照旧（view_image 结构化引用）、
        // 串内路径不误收。F5③ 夹具补至 md×3（对齐真实 patch 形态：多文件批量变更）
        // patch 用 JSON 转义形态（字面 \n）——拼进 rollout 行后才是合法 JSON 字符串，
        // serde 解析回真实换行（parse_patch_header 走 lines() 逐行吃）
        let patch = "*** Begin Patch\\n*** Add File: notes/a.md\\n+# 计划\\n*** Add File: notes/b.md\\n+## 附录\\n*** Add File: notes/b.svg\\n+<svg/>\\n*** Update File: docs/c.md\\n@@\\n*** End Patch";
        let lines = vec![
            format!(
                r#"{{"timestamp":"2026-09-06T05:41:00.000Z","type":"response_item","payload":{{"type":"custom_tool_call","id":"ctc_1","name":"apply_patch","input":"{patch}"}}}}"#
            ),
            // PNG 照旧：view_image 结构化引用（file_path 键既有收集）
            r#"{"timestamp":"2026-09-06T05:41:10.000Z","type":"response_item","payload":{"type":"function_call","name":"view_image","arguments":"{\"file_path\":\"/w/img.png\"}"}}"#.to_string(),
            // 串内路径不误收：exec_command 的 cmd 串带类路径文本（PATH_KEYS 无 cmd 键）
            r#"{"timestamp":"2026-09-06T05:41:20.000Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cat src/lib.rs\"}"}}"#.to_string(),
        ];
        let msgs = map_codex_lines(&lines);
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].kind, "tool-call");
        assert_eq!(msgs[0].tool_name.as_deref(), Some("apply_patch"));
        for p in ["notes/a.md", "notes/b.md", "notes/b.svg", "docs/c.md"] {
            assert!(msgs[0].content.contains(p), "content 应含 {p}");
        }
        let args = msgs[0]
            .tool_args
            .as_deref()
            .expect("args 应为 changes JSON");
        for p in ["notes/a.md", "notes/b.md", "notes/b.svg", "docs/c.md"] {
            assert!(args.contains(p), "args 应含 {p}");
        }
        // files.rs PATH_KEYS 吸收（origin=tool_write）：纯收集函数对 args 的回收断言
        let v: serde_json::Value = serde_json::from_str(args).unwrap();
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        crate::remote::files::collect_path_values(&v, &mut out, &mut seen);
        assert_eq!(out.len(), 4, "PATH_KEYS 按路径吸收四条变更");
        assert!(out.iter().all(|p| !p.ends_with(".png")));
        // md×3 计数（F5③ 口径锁：三条 md 变更全部上板，无去重误并）
        assert_eq!(
            out.iter().filter(|p| p.ends_with(".md")).count(),
            3,
            "md 变更应为 3 条：{out:?}"
        );
        // PNG 照旧 + 串内不误收
        assert!(msgs[1].tool_args.as_deref().unwrap().contains("img.png"));
        assert!(msgs[2].tool_args.as_deref().unwrap().contains("src/lib.rs"));
    }

    #[test]
    fn codex_history_display_raw_limit_marks_short_mapped_page_truncated() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".codex/thread_history_1.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE thread_items (thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, created_at_ms INTEGER, item_json TEXT NOT NULL, item_type TEXT NOT NULL DEFAULT '');").unwrap();
        for i in 0..500 {
            let (kind, data) = if i == 499 {
                (
                    "userMessage",
                    r#"{"type":"userMessage","content":[{"type":"text","text":"late body"}]}"#,
                )
            } else {
                ("unmapped", "{}")
            };
            conn.execute("INSERT INTO thread_items (thread_id, item_id, rollout_ordinal, created_at_ms, item_json, item_type) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", rusqlite::params![UUID, format!("i{i}"), i, 1000+i, data, kind]).unwrap();
        }
        drop(conn);
        let page = read_session_messages_with(tmp.path(), "codex", UUID, 3).unwrap();
        assert_eq!(page.messages.len(), 1, "仅一条原始记录映射出正文");
        assert_eq!(page.messages[0].content, "late body");
        assert!(
            page.truncated,
            "原始 SQL 行填满 500 行查询上限时必须标记截断"
        );
    }

    #[test]
    fn codex_reads_rollout_by_id_and_falls_back_to_thread_db() {
        let tmp = tempfile::tempdir().unwrap();
        // (a) rollout 快路径：文件名内嵌 session id
        let dir = tmp.path().join(".codex/sessions/2026/09/06");
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-2026-09-06T13-40-16-{UUID}.jsonl"));
        std::fs::write(
            &rollout,
            format!(
                r#"{{"timestamp":"2026-09-06T05:40:24.228Z","type":"session_meta","payload":{{"id":"{UUID}","cwd":"/w"}}}}"#,
            ),
        )
        .unwrap();
        // rollout 只有 meta（无内容条目）→ 应继续落空但不炸
        let pg = read_session_messages_with(tmp.path(), "codex", UUID, 200).unwrap();
        assert!(pg.messages.is_empty(), "仅 meta 的 rollout 映射为空");
        assert_eq!(pg.codex_saved_source, Some(CodexSavedSource::Rollout));
        assert_eq!(
            pg.cwd.as_deref(),
            Some("/w"),
            "rollout 首行 session_meta.payload.cwd 必须透传（会话产物相对路径的解析基准）"
        );

        // (b) Task 4B：CLI 基线**保持 rollout 成功结果**（元数据空壳不换源）；
        // 同 ID 元数据空壳的 SQLite 替代只发生在 App 分支。
        let hist = tmp.path().join(".codex/thread_history_1.sqlite");
        std::fs::create_dir_all(hist.parent().unwrap()).unwrap();
        let conn = Connection::open(&hist).unwrap();
        conn.execute_batch(
            "CREATE TABLE thread_items (
                thread_id TEXT, turn_id TEXT, item_id TEXT,
                rollout_ordinal INTEGER, created_at_ms INTEGER,
                item_json TEXT NOT NULL, item_type TEXT NOT NULL DEFAULT ''
             );",
        )
        .unwrap();
        let ins = |ord: i64, ms: i64, ty: &str, json: &str| {
            conn.execute(
                "INSERT INTO thread_items (thread_id, turn_id, item_id, rollout_ordinal, created_at_ms, item_json, item_type) VALUES (?1,'t',?2,?3,?4,?5,?6)",
                rusqlite::params![UUID, format!("i{ord}"), ord, ms, json, ty],
            )
            .unwrap();
        };
        ins(
            1,
            100,
            "userMessage",
            r#"{"type":"userMessage","content":[{"type":"text","text":"查状态"}]}"#,
        );
        ins(
            2,
            200,
            "reasoning",
            r#"{"type":"reasoning","summary":["想一想","再查"]}"#,
        );
        ins(
            3,
            300,
            "agentMessage",
            r#"{"type":"agentMessage","text":"一切正常"}"#,
        );
        ins(
            4,
            400,
            "commandExecution",
            r#"{"type":"commandExecution","command":"git status","aggregatedOutput":"clean"}"#,
        );
        ins(
            5,
            500,
            "fileChange",
            r#"{"type":"fileChange","changes":[{"path":"/w/a.rs","kind":{"type":"update"}}]}"#,
        );
        let page = read_session_messages_with_form(tmp.path(), "codex", UUID, 200, true).unwrap();
        assert_eq!(
            page.codex_saved_source,
            Some(CodexSavedSource::ThreadHistory)
        );
        let msgs = page.messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            read_session_messages_with_form(tmp.path(), "codex", UUID, 200, true)
                .unwrap()
                .cwd
                .as_deref(),
            Some("/w")
        );
        assert_eq!(
            kinds,
            vec!["user", "thinking", "assistant", "tool-call", "tool-call"]
        );
        assert_eq!(msgs[0].content, "查状态");
        assert_eq!(
            msgs[1].content, "想一想 再查",
            "reasoning.summary 字符串数组拼接"
        );
        assert_eq!(msgs[3].tool_name.as_deref(), Some("exec"));
        assert!(msgs[3]
            .tool_args
            .as_deref()
            .unwrap_or_default()
            .contains("git status"));
        assert!(msgs[4].content.contains("a.rs"), "fileChange 出路径摘要");
        // CLI 仍按 rollout 成功结果返回（元数据空壳），不因共享读取器改选 SQLite
        let cli_page = read_session_messages_with(tmp.path(), "codex", UUID, 200).unwrap();
        assert_eq!(
            cli_page.codex_saved_source,
            Some(CodexSavedSource::Rollout),
            "CLI 基线必须保持 rollout 选择"
        );
        assert!(
            cli_page.messages.is_empty(),
            "CLI 元数据空壳不换源（只有 App 分支才回退投影）"
        );
        // 未知会话 → Err
        assert!(read_session_messages_with(
            tmp.path(),
            "codex",
            "ffffffff-ffff-ffff-ffff-ffffffffffff",
            200
        )
        .is_err());
    }

    /// rollout_session_cwd：payload.cwd 透传；缺失/空串/损坏/文件不存在一律 None
    #[test]
    fn codex_paginated_projection_requires_two_exact_watermarks_and_complete_ids() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".codex");
        let sessions = root.join("sessions/2026/11/25");
        std::fs::create_dir_all(&sessions).unwrap();
        let a = sessions.join(format!("rollout-2026-11-25-{UUID}.jsonl"));
        let other = "ffffffff-ffff-4fff-8fff-ffffffffffff";
        let records = [
            serde_json::json!({"ordinal":0,"type":"session_meta","payload":{"id":UUID,"cwd":"/p1"}}),
            serde_json::json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":UUID,"turn_id":"turn-a","item":{"id":"u1","type":"userMessage"}}}),
            serde_json::json!({"ordinal":2,"type":"event_msg","payload":{"type":"item_completed","thread_id":UUID,"turn_id":"turn-a","item":{"id":"a1","type":"agentMessage"}}}),
        ];
        let data = records
            .iter()
            .map(|item| format!("{item}\n"))
            .collect::<String>();
        std::fs::write(&a, &data).unwrap();
        let state = Connection::open(root.join("state_5.sqlite")).unwrap();
        state
            .execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL);")
            .unwrap();
        state
            .execute(
                "INSERT INTO threads VALUES(?1,?2)",
                rusqlite::params![UUID, a.to_str().unwrap()],
            )
            .unwrap();
        let db = Connection::open(root.join("thread_history_1.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE thread_history_projection_state(thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER);
            CREATE TABLE thread_items(thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, updated_at_ordinal INTEGER, item_type TEXT, item_json TEXT, created_at_ms INTEGER);").unwrap();
        let put = |thread: &str, id: &str, ordinal: i64, kind: &str, body: &str| {
            db.execute(
                "INSERT INTO thread_items VALUES(?1,'turn-a',?2,?3,?3,?4,?5,0)",
                rusqlite::params![thread, id, ordinal, kind, body],
            )
            .unwrap();
        };
        put(
            UUID,
            "u1",
            1,
            "userMessage",
            r#"{"content":[{"type":"text","text":"same"}]}"#,
        );
        put(UUID, "a1", 2, "agentMessage", r#"{"text":"A assistant"}"#);
        put(other, "a1", 2, "agentMessage", r#"{"text":"B assistant"}"#);
        // App 选择器才做投影改选/对位校验（CLI 基线保持 rollout）
        let read = || read_codex_app_messages_with(home.path(), UUID, 50).unwrap();
        db.execute(
            "INSERT INTO thread_history_projection_state VALUES(?1,?2,2)",
            rusqlite::params![UUID, data.len() as i64],
        )
        .unwrap();
        assert!(read().messages.is_empty(), "单一水位不是证据");
        db.execute(
            "UPDATE thread_history_projection_state SET next_rollout_ordinal=3",
            [],
        )
        .unwrap();
        assert_eq!(
            read()
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            vec!["same", "A assistant"]
        );
        assert_eq!(read().messages.len(), 2, "刷新不拼接也不重复");
        assert!(
            read_codex_app_messages_with(home.path(), UUID, 1)
                .unwrap()
                .truncated
        );
        db.execute(
            "DELETE FROM thread_items WHERE thread_id=?1 AND item_id='u1'",
            [UUID],
        )
        .unwrap();
        assert!(read().messages.is_empty(), "投影缺条不能冒充完整页");
        put(
            UUID,
            "u1",
            1,
            "userMessage",
            r#"{"content":[{"type":"text","text":"same"}]}"#,
        );
        std::fs::write(&a, data.trim_end_matches('\n')).unwrap();
        assert!(read().messages.is_empty(), "未完成行不参与水位");
    }

    #[test]
    fn rollout_session_cwd_reads_payload_cwd_and_tolerates_absent_forms() {
        let tmp = tempfile::tempdir().unwrap();
        let write = |name: &str, body: &str| {
            let p = tmp.path().join(name);
            std::fs::write(&p, body).unwrap();
            p
        };
        let with_cwd = write(
            "a.jsonl",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\",\"cwd\":\"/w\"}}\n",
        );
        assert_eq!(rollout_session_cwd(&with_cwd).as_deref(), Some("/w"));
        let no_cwd = write(
            "b.jsonl",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\"}}\n",
        );
        assert_eq!(
            rollout_session_cwd(&no_cwd),
            None,
            "payload.cwd 缺失 → None"
        );
        let empty_cwd = write(
            "c.jsonl",
            "{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"\"}}\n",
        );
        assert_eq!(rollout_session_cwd(&empty_cwd), None, "空串 cwd 视同缺失");
        let garbage = write("d.jsonl", "not json\n");
        assert_eq!(rollout_session_cwd(&garbage), None, "损坏首行 → None");
        assert_eq!(
            rollout_session_cwd(&tmp.path().join("nope.jsonl")),
            None,
            "文件不存在 → None"
        );
    }

    // ==== #69：codex 用户图片附件第二抽取源（rollout event_msg local_images）====

    /// locate_codex_rollout（#69 从 read_codex_rollout_with 提取）命中态锁：快路径
    /// （文件名内嵌 id + 首行校验）/ 首行兜底（文件名未含 id 的旧形态）/ 文件名
    /// 同名巧合（含 id 但首行 payload.id 不符 → 不得误收）。既有
    /// codex_reads_rollout_by_id... 只经消息层间接走快路径（Err 被线程库回退链
    /// 吞掉），定位单点的四态语义此处直测
    #[test]
    fn locate_codex_rollout_fast_path_and_first_line_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".codex/sessions/2026/10/18");
        std::fs::create_dir_all(&dir).unwrap();
        // 快路径命中：文件名内嵌 session id（实测命名 rollout-<ts>-<uuid>.jsonl）
        let fast = dir.join(format!("rollout-2026-10-18T00-00-00-{UUID}.jsonl"));
        std::fs::write(
            &fast,
            format!(
                r#"{{"timestamp":"2026-10-18T00:00:00.000Z","type":"session_meta","payload":{{"id":"{UUID}","cwd":"/w"}}}}"#
            ),
        )
        .unwrap();
        // 兜底命中：文件名未含 id（旧形态），首行 payload.id 命中
        let legacy = dir.join("rollout-2026-06-01T00-00-00-legacy.jsonl");
        std::fs::write(
            &legacy,
            format!(
                r#"{{"timestamp":"2026-06-01T00:00:00.000Z","type":"session_meta","payload":{{"id":"{UUID}","cwd":"/old"}}}}"#
            ),
        )
        .unwrap();
        let sessions = tmp.path().join(".codex/sessions");
        // 两份都在 → 快路径胜（文件名内嵌 id 者命中，与 collect_rollout_files 的
        // readdir 序无关——「未排序取首个含 id」提取侧口径）
        assert_eq!(
            locate_codex_rollout(&sessions, UUID, false).unwrap(),
            fast,
            "快路径确定性命中，不受 readdir 序影响"
        );
        // 快路径文件缺席（只剩旧形态）→ 全量首行兜底命中
        std::fs::remove_file(&fast).unwrap();
        assert_eq!(
            locate_codex_rollout(&sessions, UUID, false).unwrap(),
            legacy,
            "文件名未含 id → 首行 payload.id 兜底"
        );
        // 文件名同名巧合力拒：含 id 但首行校验不符 → 落到全量兜底（无其他命中 →
        // MISSING），不因文件名字面巧合误收
        std::fs::remove_file(&legacy).unwrap();
        std::fs::write(
            dir.join(format!("rollout-2026-10-18T01-00-00-{UUID}.jsonl")),
            r#"{"timestamp":"2026-10-18T01:00:00.000Z","type":"session_meta","payload":{"id":"someone-else","cwd":"/w"}}"#,
        )
        .unwrap();
        assert!(
            locate_codex_rollout(&sessions, UUID, false)
                .unwrap_err()
                .contains("CONTENT_CODEX_ROLLOUT_MISSING"),
            "首行校验不符的文件名巧合不得命中"
        );
    }

    /// locate_codex_rollout 失败态锁：目录为空 → EMPTY；有文件但 id 全不命中 →
    /// MISSING（两语义不得互换——Err 语义自提取链原样保留）
    #[test]
    fn locate_codex_rollout_empty_and_missing_errs() {
        let tmp = tempfile::tempdir().unwrap();
        let sessions = tmp.path().join(".codex/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        assert!(
            locate_codex_rollout(&sessions, UUID, false)
                .unwrap_err()
                .contains("CONTENT_CODEX_ROLLOUT_EMPTY"),
            "目录存在但无 rollout 文件 → EMPTY"
        );
        std::fs::write(
            sessions.join("rollout-2026-10-18T00-00-00-other.jsonl"),
            r#"{"timestamp":"2026-10-18T00:00:00.000Z","type":"session_meta","payload":{"id":"someone-else","cwd":"/w"}}"#,
        )
        .unwrap();
        assert!(
            locate_codex_rollout(&sessions, UUID, false)
                .unwrap_err()
                .contains("CONTENT_CODEX_ROLLOUT_MISSING"),
            "有文件但 id 全不命中 → MISSING（EMPTY 与 MISSING 语义分立）"
        );
    }

    /// 修复轮 5 Critical 2：确认周期固定文件句柄；截短/替换 → Err（Unknown），
    /// 不重新枚举/换源。
    #[test]
    fn codex_confirm_pin_detects_truncation_and_replacement() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".codex/sessions/2026/12/06");
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-2026-12-06T00-00-00-{UUID}.jsonl"));
        let meta_line = format!(
            r#"{{"timestamp":"2026-12-06T00:00:00.000Z","type":"session_meta","payload":{{"id":"{UUID}","cwd":"/w"}}}}"#
        );
        std::fs::write(&rollout, format!("{meta_line}\n")).unwrap();

        let guard = begin_confirm_cycle_at(tmp.path(), UUID);
        let ok = read_session_messages_impl(tmp.path(), None, None, "codex", UUID, 50, 0, true);
        assert!(ok.is_ok(), "pin 首次读取成功: {ok:?}");
        // 截短：同 inode 写短 → size 回退
        std::fs::write(&rollout, "").unwrap();
        let truncated =
            read_session_messages_impl(tmp.path(), None, None, "codex", UUID, 50, 0, true)
                .unwrap_err();
        assert!(
            truncated.contains("PIN_TRUNCATED"),
            "截短必须报 PIN_TRUNCATED：{truncated}"
        );
        drop(guard);

        // 替换：新周期打开后 remove+重建（新 inode）
        std::fs::write(&rollout, format!("{meta_line}\n")).unwrap();
        let guard = begin_confirm_cycle_at(tmp.path(), UUID);
        assert!(
            read_session_messages_impl(tmp.path(), None, None, "codex", UUID, 50, 0, true).is_ok()
        );
        std::fs::remove_file(&rollout).unwrap();
        std::fs::write(&rollout, format!("{meta_line}\n")).unwrap();
        let replaced =
            read_session_messages_impl(tmp.path(), None, None, "codex", UUID, 50, 0, true)
                .unwrap_err();
        #[cfg(unix)]
        assert!(
            replaced.contains("PIN_CHANGED"),
            "替换必须报 PIN_CHANGED：{replaced}"
        );
        // 非 unix：只验证确实报错（保持变量在两平台都被消费，避免 dead_code）。
        #[cfg(not(unix))]
        assert!(!replaced.is_empty());
        drop(guard);
    }

    /// #69 新函数主行为锁：payload 主判据（字符串 + 对象 path 双形态条目都收）、
    /// 顶层 local_images 兜底（无 payload 层形态漂移行）、路径卫生（URI / 相对
    /// 路径 / 绝对但不存在 / 对象无 path 字段全跳过）、非 event_msg 行不收
    /// （type 闸门在字段探测之前——response_item 顶层同名字段是陷阱）、
    /// seq=消息条目刻度、ts=行 timestamp
    #[test]
    fn codex_local_images_refs_collects_both_forms_and_filters_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".codex/sessions/2026/10/18");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(tmp.path().join("shots")).unwrap();
        let shot1 = tmp.path().join("shots/shot1.png");
        let shot2 = tmp.path().join("shots/shot2.png");
        let shot3 = tmp.path().join("shots/shot3.png");
        std::fs::write(&shot1, b"a").unwrap();
        std::fs::write(&shot2, b"b").unwrap();
        std::fs::write(&shot3, b"c").unwrap();
        let (p1, p2, p3) = (
            shot1.to_string_lossy().into_owned(),
            shot2.to_string_lossy().into_owned(),
            shot3.to_string_lossy().into_owned(),
        );
        let ghost = tmp
            .path()
            .join("shots/ghost.png")
            .to_string_lossy()
            .into_owned(); // 不创建
        let lines = [
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:00.000Z",
                "type": "session_meta",
                "payload": { "id": UUID, "cwd": "/w" },
            })
            .to_string(),
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:01.000Z",
                "type": "response_item",
                "payload": { "type": "message", "role": "user",
                    "content": [{ "type": "input_text", "text": "看图" }] },
            })
            .to_string(),
            // payload 主判据：双形态条目 + 卫生跳过集
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:05.000Z",
                "type": "event_msg",
                "payload": {
                    "type": "user_images",
                    "local_images": [
                        p1,                          // 字符串条目（存在）→ 收
                        { "path": p2 },              // 对象 path 条目（存在）→ 收
                        "https://x/y.png",           // URI → 跳过
                        "shots/relative.png",        // 相对路径 → 跳过
                        ghost,                       // 绝对但不存在 → 跳过
                        { "url": "https://x/z.png" },// 对象无 path 字段 → 跳过
                    ],
                },
            })
            .to_string(),
            // 无 local_images 的 event_msg（记账行）→ 不收（形态真实感）
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:05.500Z",
                "type": "event_msg",
                "payload": { "type": "task_started", "turn_id": "t1" },
            })
            .to_string(),
            // 顶层 local_images 兜底：无 payload 层的形态漂移行
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:06.000Z",
                "type": "event_msg",
                "local_images": [p3],
            })
            .to_string(),
            // 陷阱：非 event_msg 行带顶层同名字段 → 不收（type 闸门在前）
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:07.000Z",
                "type": "response_item",
                "payload": { "type": "message", "role": "assistant",
                    "content": [{ "type": "output_text", "text": "收到" }] },
                "local_images": [p1],
            })
            .to_string(),
        ];
        let rollout = dir.join(format!("rollout-2026-10-18T00-00-00-{UUID}.jsonl"));
        std::fs::write(&rollout, format!("{}\n", lines.join("\n"))).unwrap();

        let refs = read_codex_local_images_refs_with(tmp.path(), UUID, 200);
        let t5 = iso_to_ms("2026-10-18T00:00:05.000Z");
        let t6 = iso_to_ms("2026-10-18T00:00:06.000Z");
        assert_eq!(
            refs,
            vec![
                (1, p1.clone(), t5),
                (1, p2.clone(), t5),
                (1, p3.clone(), t6),
            ],
            "仅 event_msg 行的 payload/顶层 local_images 入池；双形态条目都收；\
             URI/相对/不存在/无 path 字段跳过；response_item 顶层同名字段不收；\
             seq = event_msg 前已映射消息条目数（与消息刻度同标尺，评审 I-1）"
        );
    }

    /// seq 刻度（#69 + 评审 I-1）：event_msg 的 seq 与消息条目同一标尺（前驱
    /// 已映射条目数 − finalize 丢弃偏移）；无 timestamp 行 ts=None 逐行透传（不借
    /// 邻行、不臆造时刻）
    #[test]
    fn codex_local_images_refs_seq_monotonic_and_ts_none_propagates() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".codex/sessions/2026/10/18");
        std::fs::create_dir_all(&dir).unwrap();
        let q1 = tmp.path().join("q1.png");
        let q2 = tmp.path().join("q2.png");
        let q3 = tmp.path().join("q3.png");
        std::fs::write(&q1, b"1").unwrap();
        std::fs::write(&q2, b"2").unwrap();
        std::fs::write(&q3, b"3").unwrap();
        let msg = |ts: &str, role: &str| {
            serde_json::json!({
                "timestamp": ts,
                "type": "response_item",
                "payload": { "type": "message", "role": role,
                    "content": [{ "type": "input_text", "text": "话" }] },
            })
            .to_string()
        };
        let lines = [
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:00.000Z",
                "type": "session_meta",
                "payload": { "id": UUID, "cwd": "/w" },
            })
            .to_string(),
            // q1 出现在任何消息条目之前 → seq 0
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:01.000Z",
                "type": "event_msg",
                "payload": { "local_images": [q1.to_string_lossy()] },
            })
            .to_string(),
            msg("2026-10-18T00:00:02.000Z", "user"),
            // 无 timestamp：ts=None 必须原样透传；前有 1 条映射条目 → seq 1
            serde_json::json!({
                "type": "event_msg",
                "payload": { "local_images": [q2.to_string_lossy()] },
            })
            .to_string(),
            msg("2026-10-18T00:00:04.000Z", "assistant"),
            // 前有 2 条映射条目 → seq 2
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:05.000Z",
                "type": "event_msg",
                "payload": { "local_images": [q3.to_string_lossy()] },
            })
            .to_string(),
        ];
        let rollout = dir.join(format!("rollout-2026-10-18T00-00-00-{UUID}.jsonl"));
        std::fs::write(&rollout, format!("{}\n", lines.join("\n"))).unwrap();

        let refs = read_codex_local_images_refs_with(tmp.path(), UUID, 200);
        let seqs: Vec<i64> = refs.iter().map(|(s, _, _)| *s).collect();
        assert_eq!(
            seqs,
            vec![0, 1, 2],
            "seq = 前驱已映射消息条目数（同刻度递增）"
        );
        assert_eq!(
            refs,
            vec![
                (
                    0,
                    q1.to_string_lossy().into_owned(),
                    iso_to_ms("2026-10-18T00:00:01.000Z")
                ),
                (1, q2.to_string_lossy().into_owned(), None),
                (
                    2,
                    q3.to_string_lossy().into_owned(),
                    iso_to_ms("2026-10-18T00:00:05.000Z")
                ),
            ],
            "无 timestamp 行 ts=None（不借邻行时刻）"
        );
        // finalize 丢弃偏移（评审 I-1）：limit=1 → 消息条目只留尾部 1 条（dropped=1），
        // 图片 seq 整体前移 1；落入被丢弃段的 q1 取 -1 哨兵（严格早于一切保留条目）
        let refs1 = read_codex_local_images_refs_with(tmp.path(), UUID, 1);
        let seqs1: Vec<i64> = refs1.iter().map(|(s, _, _)| *s).collect();
        assert_eq!(
            seqs1,
            vec![-1, 0, 1],
            "丢弃偏移 + 头部哨兵（与 finalize 同标尺）"
        );
    }

    /// 失败语义（#69 底料档）：定位不到（目录为空 / 未命中 / home 下无 .codex）
    /// 一律空 Vec——附件是增强能力，不阻塞详情页
    #[test]
    fn codex_local_images_refs_failure_is_empty_vec() {
        let tmp = tempfile::tempdir().unwrap();
        // home 下无 .codex 目录
        assert!(read_codex_local_images_refs_with(tmp.path(), UUID, 200).is_empty());
        // sessions 目录存在但为空（locate Err EMPTY 被吞为空 Vec）
        std::fs::create_dir_all(tmp.path().join(".codex/sessions")).unwrap();
        assert!(read_codex_local_images_refs_with(tmp.path(), UUID, 200).is_empty());
        // 有 rollout 但 id 未命中（locate Err MISSING 同样吞为空 Vec）
        let dir = tmp.path().join(".codex/sessions/2026/10/18");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("rollout-2026-10-18T00-00-00-someone-else.jsonl"),
            r#"{"timestamp":"2026-10-18T00:00:00.000Z","type":"session_meta","payload":{"id":"someone-else","cwd":"/w"}}"#,
        )
        .unwrap();
        assert!(read_codex_local_images_refs_with(tmp.path(), UUID, 200).is_empty());
    }

    /// 字节窗契约（#69 与 read_codex_messages_with 同刻度）：文件头塞超窗旧行
    /// （600KB 大行把头部 local_images 行推出 512KB 窗），窗口外旧行不读；
    /// 放大 limit 扩窗后旧行回归（构造方式照 claude_fat_file 先例）
    #[test]
    fn codex_local_images_refs_respects_byte_window() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".codex/sessions/2026/10/18");
        std::fs::create_dir_all(&dir).unwrap();
        let old_img = tmp.path().join("old.png");
        let new_img = tmp.path().join("new.png");
        std::fs::write(&old_img, b"o").unwrap();
        std::fs::write(&new_img, b"n").unwrap();
        let big_text = "x".repeat(600 * 1024);
        let lines = [
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:00.000Z",
                "type": "session_meta",
                "payload": { "id": UUID, "cwd": "/w" },
            })
            .to_string(),
            // 头部旧行：超窗后其 local_images 不得被读
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:01.000Z",
                "type": "event_msg",
                "payload": { "local_images": [old_img.to_string_lossy()] },
            })
            .to_string(),
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:02.000Z",
                "type": "response_item",
                "payload": { "type": "message", "role": "assistant",
                    "content": [{ "type": "output_text", "text": big_text }] },
            })
            .to_string(),
            serde_json::json!({
                "timestamp": "2026-10-18T00:00:03.000Z",
                "type": "event_msg",
                "payload": { "local_images": [new_img.to_string_lossy()] },
            })
            .to_string(),
        ];
        let rollout = dir.join(format!("rollout-2026-10-18T00-00-00-{UUID}.jsonl"));
        std::fs::write(&rollout, format!("{}\n", lines.join("\n"))).unwrap();

        // limit=200 → 字节窗 512KB：头部旧行出窗，只读尾部新行
        let refs = read_codex_local_images_refs_with(tmp.path(), UUID, 200);
        let paths: Vec<&str> = refs.iter().map(|(_, p, _)| p.as_str()).collect();
        assert!(
            paths.contains(&new_img.to_string_lossy().as_ref()),
            "窗内尾行附件照常入池：{paths:?}"
        );
        assert!(
            !paths.contains(&old_img.to_string_lossy().as_ref()),
            "窗外头部旧行的 local_images 不读（512KB 窗截断）：{paths:?}"
        );
        // limit=1000 → 字节窗 2.5MB：全文件进窗，旧行回归
        let refs = read_codex_local_images_refs_with(tmp.path(), UUID, 1000);
        assert_eq!(refs.len(), 2, "扩窗后新旧两行附件都在：{refs:?}");
    }

    // ==== 2026-10-20：Codex APP 生成图目录抽取 ====

    /// 只扫 `<home>/.codex/generated_images/<session_id>/` 直接子文件；只收图片
    /// 扩展名；seq 从 start_seq 递增；嵌套目录 / 非图片不混入。
    #[test]
    fn codex_generated_image_refs_scans_thread_dir_only() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".codex/generated_images").join(UUID);
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        std::fs::write(dir.join("exec-a.png"), b"a").unwrap();
        std::fs::write(dir.join("exec-b.PNG"), b"b").unwrap();
        std::fs::write(dir.join("notes.txt"), b"no").unwrap();
        std::fs::write(dir.join("nested/exec-c.png"), b"c").unwrap();

        let refs = read_codex_generated_image_refs_with(tmp.path(), UUID, 10, 7);
        assert_eq!(refs.len(), 2, "只收本会话直接子图片：{refs:?}");
        assert_eq!(
            refs.iter().map(|(seq, _, _)| *seq).collect::<Vec<_>>(),
            vec![7, 8]
        );
        assert!(
            refs.iter().all(|(_, _, ts)| ts.is_some()),
            "mtime 作为展示时间"
        );
        let names: Vec<String> = refs
            .iter()
            .map(|(_, p, _)| {
                std::path::Path::new(p)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        assert!(names.contains(&"exec-a.png".to_string()));
        assert!(names.contains(&"exec-b.PNG".to_string()));
        assert!(!names.iter().any(|n| n == "notes.txt" || n == "exec-c.png"));
    }

    /// 路径穿越 / 缺失目录 / limit=0 全部保守空表（附件是增强能力）。
    #[test]
    fn codex_generated_image_refs_reject_traversal_and_missing() {
        let tmp = tempfile::tempdir().unwrap();
        for bad in ["..", "../x", "a/b", "a\\b", "a\0b", ""] {
            assert!(
                read_codex_generated_image_refs_with(tmp.path(), bad, 10, 0).is_empty(),
                "非法 session_id 必须拒绝: {bad:?}"
            );
        }
        assert!(read_codex_generated_image_refs_with(tmp.path(), UUID, 10, 0).is_empty());
        let dir = tmp.path().join(".codex/generated_images").join(UUID);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("exec-a.png"), b"a").unwrap();
        assert!(read_codex_generated_image_refs_with(tmp.path(), UUID, 0, 0).is_empty());
    }

    // ==== Kimi（合成 wire 行 + tmp home session_index）====

    #[test]
    fn kimi_maps_wire_lines_with_merge_and_dedup() {
        let lines = vec![
            // 记账行 → 跳过
            r#"{"type":"metadata","protocol_version":"1.4"}"#.to_string(),
            r#"{"type":"config.update","config":{}}"#.to_string(),
            // 用户输入：turn.prompt 与 append_message(user) 双写 → 全等去重只留一条
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"帮我写个函数"}],"time":1000}"#.to_string(),
            r#"{"type":"context.append_message","message":{"role":"user","content":[{"type":"text","text":"帮我写个函数"}]},"time":1001}"#.to_string(),
            // 流式正文碎片：连续 text part 合并为一条（\n 连接）
            r#"{"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"text","text":"第一段"}},"time":1100}"#.to_string(),
            r#"{"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"text","text":"第二段"}},"time":1101}"#.to_string(),
            // think 块字段名是 think（非 text）
            r#"{"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"think","think":"推理中"}},"time":1200}"#.to_string(),
            // 工具调用（args 是对象）与结果（result.output）
            r#"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"c1","name":"Bash","args":{"command":"ls"}},"time":1300}"#.to_string(),
            r#"{"type":"context.append_loop_event","event":{"type":"tool.result","toolCallId":"c1","result":{"output":"a.rs"}},"time":1400}"#.to_string(),
            // 第二次用户输入：两条不同内容的 user 不合并（独立输入独立条目）
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"再改一下"}],"time":1600}"#.to_string(),
            // 轮尾记账 → 跳过
            r#"{"type":"turn.ended","reason":"completed","time":1700}"#.to_string(),
            r#"{"type":"usage.record","usage":{},"time":1701}"#.to_string(),
        ];
        let msgs = map_kimi_lines(&lines);
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "assistant",
                "thinking",
                "tool-call",
                "tool-result",
                "user"
            ]
        );
        assert_eq!(msgs[0].content, "帮我写个函数", "双写去重只留一条");
        assert_eq!(msgs[1].content, "第一段\n第二段", "连续 text part 合并");
        assert_eq!(msgs[2].content, "推理中");
        assert_eq!(msgs[3].tool_name.as_deref(), Some("Bash"));
        assert!(msgs[3]
            .tool_args
            .as_deref()
            .unwrap_or_default()
            .contains("\"command\":\"ls\""));
        assert_eq!(msgs[4].content, "a.rs");
        assert_eq!(msgs[4].ts, Some(1400));
        assert_eq!(msgs[5].content, "再改一下", "不同内容的两次用户输入不合并");
    }

    /// Bug 3 修复（M3 验收）：kimi skill 装载注入泄漏为 user 正文。
    /// 真实 wire 取证：CLI 把 skill 装载全文写成 turn.steer + append_message(role=user)
    /// 两条同文 user 载荷（与 turn.prompt 双写不同，中间隔 tool-result 时相邻全等
    /// 去重失效 → 同文泄漏两次）。映射前按注入标记过滤：真实用户输入不受影响；
    /// 短 tool.result（loaded inline）留在折叠块，无信息损失
    #[test]
    fn kimi_skill_loaded_injection_never_leaks_as_user_content() {
        // mark 内嵌双引号会破坏合成 JSON（parse 失败被跳过即假绿），故用无引号形态
        let mark =
            "<skill-loaded name=demo>Skill tool loaded instructions for this request.</skill-loaded>";
        let lines = vec![
            // 注入载荷 1：turn.steer（skill 装载全文）
            format!(
                r#"{{"type":"turn.steer","input":[{{"type":"text","text":"{mark}"}}],"time":100}}"#
            ),
            // 工具链路夹在两条注入载荷之间（相邻去重对此失效的真实形态）
            r#"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"c1","name":"Skill","args":{"skill":"demo"}},"time":110}"#.to_string(),
            r#"{"type":"context.append_loop_event","event":{"type":"tool.result","toolCallId":"c1","result":{"output":"Skill \"demo\" loaded inline."}},"time":120}"#.to_string(),
            // 注入载荷 2：append_message(role=user) 同文
            format!(
                r#"{{"type":"context.append_message","message":{{"role":"user","content":[{{"type":"text","text":"{mark}"}}]}},"time":130}}"#
            ),
        ];
        let msgs = map_kimi_lines(&lines);
        let leaked: Vec<&SessionMessage> = msgs.iter().filter(|m| m.kind == "user").collect();
        assert!(
            leaked.is_empty(),
            "skill 装载注入不得泄漏为 user 正文，实得 {leaked:?}"
        );
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["tool-call", "tool-result"],
            "工具链路照常出条目"
        );
    }

    #[test]
    fn kimi_reads_via_session_index() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".kimi-code");
        let session_dir = home
            .join("sessions/wd_demo_0123456789ab")
            .join(format!("session_{UUID}"));
        std::fs::create_dir_all(session_dir.join("agents/main")).unwrap();
        std::fs::write(
            session_dir.join("agents/main/wire.jsonl"),
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi kimi"}],"time":1782300900000}"#,
        )
        .unwrap();
        let index_line = serde_json::json!({
            "sessionId": UUID,
            "sessionDir": session_dir.to_string_lossy(),
            "workDir": "/work/demo",
        })
        .to_string();
        std::fs::write(home.join("session_index.jsonl"), format!("{index_line}\n")).unwrap();

        let msgs = read_session_messages_with(tmp.path(), "kimi", UUID, 200)
            .unwrap()
            .messages;
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "hi kimi");
        // 索引外会话 → Err
        assert!(read_session_messages_with(
            tmp.path(),
            "kimi",
            "ffffffff-ffff-ffff-ffff-ffffffffffff",
            200
        )
        .is_err());
    }

    /// **P1：wire 跨会话冒用**——A 的 wire.jsonl 是指向 B 日志的 symlink 时，
    /// 展示/审批读口必须拒绝（不能把 B 的计划正文/问答当成 A 的），问答原生
    /// 证据读口必须 None（不能给 A 签令牌）。
    #[cfg(unix)]
    #[test]
    fn kimi_wire_symlink_to_other_session_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".kimi-code");
        let sessions = home.join("sessions");
        let dir_a = sessions.join("wd").join("session_a");
        let dir_b = sessions.join("wd").join("session_b");
        std::fs::create_dir_all(dir_a.join("agents/main")).unwrap();
        std::fs::create_dir_all(dir_b.join("agents/main")).unwrap();
        let b_wire = dir_b.join("agents/main/wire.jsonl");
        std::fs::write(
            &b_wire,
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"secret of B"}],"time":1}"#,
        )
        .unwrap();
        // A 的 wire 是指向 B 的 symlink（真实攻击形态）
        std::os::unix::fs::symlink(&b_wire, dir_a.join("agents/main/wire.jsonl")).unwrap();
        let index = [
            serde_json::json!({"sessionId":"sess_a","sessionDir":dir_a.to_string_lossy(),"workDir":"/w"}),
            serde_json::json!({"sessionId":"sess_b","sessionDir":dir_b.to_string_lossy(),"workDir":"/w"}),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(home.join("session_index.jsonl"), format!("{index}\n")).unwrap();

        let err = read_session_messages_with(tmp.path(), "kimi", "sess_a", 200).unwrap_err();
        assert!(
            err.contains("CONTENT_KIMI_WIRE_SYMLINK"),
            "symlink wire 必须拒绝，实际: {err}"
        );
        // B 自己的（常规文件）仍可读
        let ok = read_session_messages_with(tmp.path(), "kimi", "sess_b", 200).unwrap();
        assert_eq!(ok.messages[0].content, "secret of B");
    }

    /// **P1：中间目录 symlink**（agents 或 agents/main 指向别处）同样拒绝。
    #[cfg(unix)]
    #[test]
    fn kimi_wire_symlinked_parent_dir_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".kimi-code");
        let sessions = home.join("sessions");
        let dir_a = sessions.join("wd").join("session_a");
        let dir_b = sessions.join("wd").join("session_b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(dir_b.join("agents/main")).unwrap();
        std::fs::write(
            dir_b.join("agents/main/wire.jsonl"),
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"B only"}],"time":1}"#,
        )
        .unwrap();
        // A/agents -> B/agents（末段文件名仍是真实文件，但父链是 symlink）
        std::os::unix::fs::symlink(dir_b.join("agents"), dir_a.join("agents")).unwrap();
        let index = [
            serde_json::json!({"sessionId":"sess_a","sessionDir":dir_a.to_string_lossy(),"workDir":"/w"}),
            serde_json::json!({"sessionId":"sess_b","sessionDir":dir_b.to_string_lossy(),"workDir":"/w"}),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(home.join("session_index.jsonl"), format!("{index}\n")).unwrap();

        assert!(
            read_session_messages_with(tmp.path(), "kimi", "sess_a", 200)
                .unwrap_err()
                .contains("CONTENT_KIMI_WIRE_SYMLINK"),
            "父链 symlink 必须拒绝"
        );
        let _ = sessions;
    }

    /// **P1：原生会话身份核对**——A 的 wire 是常规文件但内容携带 B 的
    /// `request.sessionId`：展示/审批读口拒绝，问答证据 None（不跨会话签令牌）。
    #[test]
    fn kimi_wire_foreign_session_id_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".kimi-code");
        let dir_a = home.join("sessions/wd/session_a");
        std::fs::create_dir_all(dir_a.join("agents/main")).unwrap();
        std::fs::write(
            dir_a.join("agents/main/wire.jsonl"),
            concat!(
                r#"{"type":"interaction.request","kind":"question","toolCallId":"call_1","#,
                r#""request":{"sessionId":"sess_b","toolCallId":"call_1"},"time":2}"#,
                "\n"
            ),
        )
        .unwrap();
        let index = serde_json::json!({
            "sessionId": "sess_a",
            "sessionDir": dir_a.to_string_lossy(),
            "workDir": "/w",
        })
        .to_string();
        std::fs::write(home.join("session_index.jsonl"), format!("{index}\n")).unwrap();

        let err = read_session_messages_with(tmp.path(), "kimi", "sess_a", 200).unwrap_err();
        assert!(
            err.contains("CONTENT_KIMI_WIRE_IDENTITY_MISMATCH"),
            "外来 sessionId 必须拒绝，实际: {err}"
        );
        let _home_guard = with_native_home(tmp.path().to_path_buf());
        assert_eq!(
            native_pending_question_evidence("kimi", "sess_a", 40),
            None,
            "外来 sessionId 不得为 A 签出待答证据"
        );
    }

    /// **P1：wire 硬链接**——A 的 wire.jsonl 是 B 日志的硬链接时 symlink 判据
    /// 不适用（同一 inode），必须由句柄 nlink==1 拒绝读取。
    #[cfg(unix)]
    #[test]
    fn kimi_wire_hardlink_to_other_session_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".kimi-code");
        let dir_a = home.join("sessions/wd/session_a");
        let dir_b = home.join("sessions/wd/session_b");
        std::fs::create_dir_all(dir_a.join("agents/main")).unwrap();
        std::fs::create_dir_all(dir_b.join("agents/main")).unwrap();
        let b_wire = dir_b.join("agents/main/wire.jsonl");
        std::fs::write(
            &b_wire,
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"B"}],"time":1}"#,
        )
        .unwrap();
        std::fs::hard_link(&b_wire, dir_a.join("agents/main/wire.jsonl")).unwrap();
        let index = [
            serde_json::json!({"sessionId":"sess_a","sessionDir":dir_a.to_string_lossy(),"workDir":"/w"}),
            serde_json::json!({"sessionId":"sess_b","sessionDir":dir_b.to_string_lossy(),"workDir":"/w"}),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(home.join("session_index.jsonl"), format!("{index}\n")).unwrap();
        let err = read_session_messages_with(tmp.path(), "kimi", "sess_a", 200).unwrap_err();
        assert!(
            err.contains("CONTENT_KIMI_WIRE_SYMLINK"),
            "硬链接必须拒绝，实际: {err}"
        );
    }

    /// **P1：计划令牌只认事件级身份**——plan_review 事件缺 request.sessionId 时
    /// 整行丢弃（不产计划卡），即使同一页别处有匹配 id 也不能借证。
    #[test]
    fn kimi_plan_review_without_request_session_id_yields_no_card() {
        let foreign = r#"{"type":"interaction.request","kind":"approval","id":"a1","request":{"id":"a1","sessionId":"sess_other","display":{"kind":"plan_review","plan":"P","path":"p.md"}},"time":1}"#;
        let anonymous = r#"{"type":"interaction.request","kind":"approval","id":"a2","request":{"id":"a2","display":{"kind":"plan_review","plan":"Q","path":"q.md"}},"time":2}"#;
        assert!(!kimi_plan_event_identity_ok(foreign, "sess_a"));
        assert!(!kimi_plan_event_identity_ok(anonymous, "sess_a"));
        // 生产读层按同一门过滤后再映射：缺身份 → 零卡（不是映射层自己丢）
        let gated: Vec<String> = [anonymous.to_string()]
            .into_iter()
            .filter(|l| kimi_plan_event_identity_ok(l, "sess_a"))
            .collect();
        assert_eq!(map_kimi_lines(&gated).len(), 0, "缺身份不产卡");
        let bound = r#"{"type":"interaction.request","kind":"approval","id":"a3","request":{"id":"a3","sessionId":"sess_a","display":{"kind":"plan_review","plan":"R","path":"r.md"}},"time":3}"#;
        assert!(kimi_plan_event_identity_ok(bound, "sess_a"));
        let cards = map_kimi_lines(&[bound.to_string()]);
        assert_eq!(cards.len(), 2, "绑定身份的计划事件照常出双卡");
        assert!(cards[0].event_id.as_deref() == Some("kimi:req:a3"));
    }

    /// fix round 1 Minor①：KIMI_CODE_HOME 重定向以**参数**注入（env 值作参，
    /// 测试不读真实进程 env——与 kimi_parser 的 run_with_home 互斥锁不再有交集）。
    /// Some(env 根) → 命中 env 根下的索引与会话；None → 回落 home/.kimi-code
    #[test]
    fn kimi_env_home_redirects_data_root() {
        let tmp = tempfile::tempdir().unwrap();
        let env_dir = tempfile::tempdir().unwrap();
        let session_dir = env_dir
            .path()
            .join("sessions/wd_demo_0123456789ab")
            .join(format!("session_{UUID}"));
        std::fs::create_dir_all(session_dir.join("agents/main")).unwrap();
        std::fs::write(
            session_dir.join("agents/main/wire.jsonl"),
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"kimi in env"}],"time":1}"#,
        )
        .unwrap();
        let index_line = serde_json::json!({
            "sessionId": UUID,
            "sessionDir": session_dir.to_string_lossy(),
            "workDir": "/work/demo",
        })
        .to_string();
        std::fs::write(
            env_dir.path().join("session_index.jsonl"),
            format!("{index_line}\n"),
        )
        .unwrap();
        let env = env_dir.path().to_str().unwrap().to_string();

        let msgs = read_kimi_messages_with(tmp.path(), Some(env.as_str()), UUID, 200, false)
            .unwrap()
            .messages;
        assert_eq!(msgs[0].content, "kimi in env", "env 根指向必须生效");
        // env 未设（None）→ 回落 home/.kimi-code → 找不到
        assert!(read_kimi_messages_with(tmp.path(), None, UUID, 200, false).is_err());
    }

    // ==== WorkBuddy（合成 JSONL 行 + tmp home projects 扫描）====

    #[test]
    fn workbuddy_maps_lines() {
        let lines = vec![
            r#"{"type":"file-history-snapshot"}"#.to_string(),
            r#"{"type":"reasoning","providerData":{"messageId":"m1"}}"#.to_string(),
            r#"{"type":"message","role":"user","content":[{"type":"text","text":"跑个测试"}]}"#.to_string(),
            r#"{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"pnpm test\"}"}"#.to_string(),
            r#"{"type":"function_call_result","output":"all green"}"#.to_string(),
            r#"{"type":"message","role":"assistant","content":[{"type":"text","text":"测试通过"}]}"#.to_string(),
        ];
        let msgs = map_workbuddy_lines(&lines);
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(kinds, vec!["user", "tool-call", "tool-result", "assistant"]);
        assert_eq!(msgs[0].content, "跑个测试");
        assert_eq!(msgs[1].tool_name.as_deref(), Some("shell"));
        assert_eq!(msgs[2].content, "all green");
        assert_eq!(msgs[3].content, "测试通过");
    }

    #[test]
    fn workbuddy_reads_by_projects_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".workbuddy/projects/Users-jarvis-demo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{UUID}.jsonl")),
            r#"{"type":"message","role":"user","content":[{"type":"text","text":"hi wb"}]}"#,
        )
        .unwrap();
        let msgs = read_session_messages_with(tmp.path(), "workbuddy", UUID, 200)
            .unwrap()
            .messages;
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "hi wb");
        assert!(read_session_messages_with(
            tmp.path(),
            "workbuddy",
            "ffffffff-ffff-ffff-ffff-ffffffffffff",
            200
        )
        .is_err());
    }

    // ==== OpenCode（tmp sqlite）====

    #[test]
    fn opencode_display_raw_full_page_is_truncated_even_when_mapping_is_short() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".local/share/opencode/opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT); CREATE TABLE part (message_id TEXT, data TEXT, time_created INTEGER);").unwrap();
        for i in 0..3 {
            conn.execute(
                "INSERT INTO message VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![format!("m{i}"), SID, 100 + i, r#"{"role":"user"}"#],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO part VALUES ('m2', ?1, 1)",
            [r#"{"type":"text","text":"late body"}"#],
        )
        .unwrap();
        let page = read_session_messages_with(tmp.path(), "opencode", SID, 3).unwrap();
        assert_eq!(page.messages.len(), 1, "仅一条原始记录映射出正文");
        assert_eq!(page.messages[0].content, "late body");
        assert!(
            page.truncated,
            "三条原始记录填满 LIMIT，截断必须传播到展示页"
        );
    }

    #[test]
    fn opencode_maps_message_parts() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".local/share/opencode/opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (message_id TEXT, data TEXT, time_created INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m1', ?1, 100, '{\"role\":\"user\"}')",
            [SID],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('m1', '{\"type\":\"text\",\"text\":\"看下这个\"}', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m2', ?1, 200, '{\"role\":\"assistant\"}')",
            [SID],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('m2', '{\"type\":\"reasoning\",\"text\":\"推演\"}', 2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('m2', '{\"type\":\"tool\",\"tool\":\"bash\",\"state\":{\"input\":{\"cmd\":\"ls\"}}}', 3)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('m2', '{\"type\":\"text\",\"text\":\"结论\"}', 4)",
            [],
        )
        .unwrap();

        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(kinds, vec!["user", "thinking", "tool-call", "assistant"]);
        assert_eq!(msgs[0].content, "看下这个");
        assert_eq!(msgs[2].tool_name.as_deref(), Some("bash"));
        assert!(msgs[2]
            .tool_args
            .as_deref()
            .unwrap_or_default()
            .contains("\"cmd\":\"ls\""));
        // 未知会话 → Err
        assert!(read_session_messages_with(tmp.path(), "opencode", "ses_other", 200).is_err());
    }

    /// 2.x 派发：`session_v2` 在场 → 走 `session_message`（type 列 + 内联 content[]，
    /// 工具名键 `name`）。若仍查冻结的 `message`/`part` 表，新会话报「不存在」而
    /// create 物化 stamp 命不中（D2 E2E 实测根因）
    #[test]
    fn opencode2_maps_session_message_content() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".local/share/opencode/opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT,
                 time_updated INTEGER, version TEXT, time_idle INTEGER, idle_outcome TEXT);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, time_updated INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES ('m1', ?1, 'user', 1, 100, 100,
                '{\"time\":{\"created\":100},\"text\":\"看下这个\",\"files\":[],\"agents\":[]}')",
            [SID],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES ('m2', ?1, 'assistant', 2, 200, 200,
                '{\"time\":{\"created\":200},\"agent\":\"build\",\"finish\":\"tool-calls\",\"content\":[\
                    {\"type\":\"reasoning\",\"text\":\"推演\"},\
                    {\"type\":\"tool\",\"id\":\"c1\",\"name\":\"bash\",\"state\":{\"status\":\"completed\",\"input\":{\"cmd\":\"ls\"}}},\
                    {\"type\":\"text\",\"text\":\"结论\"}]}')",
            [SID],
        )
        .unwrap();
        // 回合收尾的 idle 消息（无 content）——须被跳过，不得产空条
        conn.execute(
            "INSERT INTO session_message VALUES ('m3', ?1, 'idle', 3, 300, 300,
                '{\"time\":{\"created\":300},\"outcome\":\"succeeded\"}')",
            [SID],
        )
        .unwrap();

        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["user", "thinking", "tool-call", "assistant"],
            "v2 content[] 三类元素映射；idle 消息跳过"
        );
        assert_eq!(msgs[0].content, "看下这个");
        assert_eq!(msgs[2].tool_name.as_deref(), Some("bash"), "工具名键 name");
        assert!(msgs[2]
            .tool_args
            .as_deref()
            .unwrap_or_default()
            .contains("\"cmd\":\"ls\""));
        assert_eq!(msgs[3].content, "结论");
    }

    #[test]
    fn opencode2_real_sqlite_tail_preserves_completed_tool_outputs() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".local/share/opencode/opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE session_v2 (id TEXT PRIMARY KEY); CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);").unwrap();
        for n in 0..405 {
            conn.execute(
                "INSERT INTO session_message VALUES (?1, ?2, 'assistant', ?3, ?3, ?3, ?4)",
                rusqlite::params![
                    format!("old_{n}"),
                    SID,
                    n,
                    serde_json::json!({"content":[{"type":"text","text":format!("old-{n}")}]})
                        .to_string()
                ],
            )
            .unwrap();
        }
        let data = serde_json::json!({"content": [
            {"type":"text", "text":"latest-assistant"},
            {"type":"tool","name":"bash","state":{"status":"completed","input":{"command":"pwd"},"output":"latest-bash-output","metadata":{"authorization":"must-not-leak"}}},
            {"type":"tool","name":"read","state":{"status":"completed","content":"latest-read-content"}},
            {"type":"tool","name":"json","state":{"status":"completed","output":{"result":[1,2]}}},
            {"type":"tool","name":"pending","state":{"status":"running","output":"not-final"}},
            {"type":"tool","name":"empty","state":{"status":"completed","output":null}},
            {"type":"tool","name":"whitespace","state":{"status":"completed","output":"  "}}
        ]});
        conn.execute(
            "INSERT INTO session_message VALUES ('tail', ?1, 'assistant', 406, 406, 406, ?2)",
            rusqlite::params![SID, data.to_string()],
        )
        .unwrap();
        let page = read_session_messages_with(tmp.path(), "opencode", SID, 200).unwrap();
        assert!(page
            .messages
            .iter()
            .any(|m| m.content == "latest-assistant"));
        let outputs: Vec<&str> = page
            .messages
            .iter()
            .filter(|m| m.kind == "tool-result")
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(
            outputs,
            vec![
                "latest-bash-output",
                "latest-read-content",
                "{\"result\":[1,2]}"
            ]
        );
        let public = serde_json::to_string(&page).unwrap();
        assert!(!public.contains("must-not-leak"));
        assert!(!public.contains("not-final"));
        assert!(!public.contains("old-0\""), "确实读取尾窗而不是最早前缀");
    }

    /// 2.x 问答类部件终态 → 补 tool-result 销卡（与 1.x 路径同判据；F-3 兼容）
    #[test]
    fn opencode2_question_part_emits_tool_result_when_answered() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".local/share/opencode/opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT,
                 time_updated INTEGER, version TEXT);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, time_updated INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES ('m1', ?1, 'assistant', 1, 100, 100,
                '{\"time\":{\"created\":100},\"finish\":\"tool-calls\",\"content\":[\
                    {\"type\":\"tool\",\"id\":\"c1\",\"name\":\"question\",\"state\":{\
                        \"status\":\"completed\",\
                        \"input\":{\"questions\":[{\"header\":\"h\",\"question\":\"q\",\"options\":[{\"label\":\"a\"}]}]},\
                        \"metadata\":{\"answers\":[[\"a\"]],\"truncated\":false}}}]}')",
            [SID],
        )
        .unwrap();
        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert!(
            kinds.contains(&"tool-call") && kinds.contains(&"tool-result"),
            "已答 question 须补 tool-result 销卡，实际 {kinds:?}"
        );
    }

    /// 评审 I1 同根因（content 侧）：**仅 `name` 键、无 T3 形态**的已答 question
    /// （非标形态问答——v1 证据 13 条里 1 条 multiple 变体）也须补 tool-result
    /// 销卡；单查 v1 `tool` 键在 v2 下该分支恒 false，卡片永不销（F-3 回归锁）
    #[test]
    fn opencode2_question_part_name_key_alone_still_emits_tool_result() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".local/share/opencode/opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT,
                 time_updated INTEGER, version TEXT);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, time_updated INTEGER, data TEXT);",
        )
        .unwrap();
        // name 键 + 终态 + output，但 input 无 T3 形态（非标：options 缺 label 结构）
        conn.execute(
            "INSERT INTO session_message VALUES ('m1', ?1, 'assistant', 1, 100, 100,
                '{\"time\":{\"created\":100},\"finish\":\"tool-calls\",\"content\":[\
                    {\"type\":\"tool\",\"id\":\"c1\",\"name\":\"question\",\"state\":{\
                        \"status\":\"completed\",\
                        \"input\":{},\
                        \"output\":\"{\\\"answers\\\":[[\\\"x\\\"]]}\"}}]}')",
            [SID],
        )
        .unwrap();
        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert!(
            kinds.contains(&"tool-result"),
            "name 键已答 question 须销卡（双键判据），实际 {kinds:?}"
        );
    }

    fn setup_opencode_v266_db(home: &Path, with_session_part: bool) -> Connection {
        let db = home.join(".local/share/opencode/opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT,
                 time_updated INTEGER, version TEXT);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, time_updated INTEGER, data TEXT);",
        )
        .unwrap();
        if with_session_part {
            conn.execute_batch(
                "CREATE TABLE session_part (
                     message_id TEXT NOT NULL,
                     session_id TEXT NOT NULL,
                     ordinal INTEGER NOT NULL,
                     type TEXT,
                     call_id TEXT,
                     time_created INTEGER,
                     time_updated INTEGER,
                     data TEXT NOT NULL
                 );",
            )
            .unwrap();
        }
        conn
    }

    /// v2.6.6 纯 `session_part` 会话：user + assistant(`content: []`) + reasoning / tool(含已答 question) / text
    /// 按 ordinal 升序还原，并覆盖 `type` 列与 `call_id` 列缺省补全及 `call_id = NULL`。
    #[test]
    fn opencode_v266_session_part_maps_all_entries_in_ordinal_order() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = setup_opencode_v266_db(tmp.path(), true);
        conn.execute(
            "INSERT INTO session_message VALUES ('m1', ?1, 'user', 1, 100, 100,
                '{\"time\":{\"created\":100},\"text\":\"请检查目录\"}')",
            [SID],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES ('m2', ?1, 'assistant', 2, 200, 200,
                '{\"time\":{\"created\":200},\"finish\":\"stop\",\"content\":[]}')",
            [SID],
        )
        .unwrap();
        // ordinal 0：reasoning（call_id=NULL，data 省略 type 验证列回填）
        conn.execute(
            "INSERT INTO session_part VALUES ('m2', ?1, 0, 'reasoning', NULL, 201, 201,
                '{\"text\":\"先分析问题\"}')",
            [SID],
        )
        .unwrap();
        // ordinal 1：已答 question tool（data 省略 id/callID 验证 call_id 回填）
        conn.execute(
            "INSERT INTO session_part VALUES ('m2', ?1, 1, 'tool', 'call_q_answered', 202, 202, ?2)",
            rusqlite::params![
                SID,
                serde_json::json!({
                    "name": "question",
                    "state": {
                        "status": "completed",
                        "input": {"questions": [{"question": "目录?", "options": [{"label": "dist"}]}]},
                        "output": "{\"answers\":[[\"dist\"]]}"
                    }
                })
                .to_string()
            ],
        )
        .unwrap();
        // ordinal 2：text（call_id=NULL）
        conn.execute(
            "INSERT INTO session_part VALUES ('m2', ?1, 2, 'text', NULL, 203, 203,
                '{\"type\":\"text\",\"text\":\"检查完成\"}')",
            [SID],
        )
        .unwrap();

        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["user", "thinking", "tool-call", "tool-result", "assistant"]
        );
        assert_eq!(msgs[0].content, "请检查目录");
        assert_eq!(msgs[1].content, "先分析问题");
        assert_eq!(msgs[2].tool_name.as_deref(), Some("question"));
        assert_eq!(
            msgs[2].event_id.as_deref(),
            Some("opencode:part:call_q_answered")
        );
        assert!(msgs[3].content.contains("dist"));
        assert_eq!(msgs[4].content, "检查完成");
    }

    /// 旧版 2.x 无 `session_part` 表时，内联 `data.content[]` 行为保持不变。
    #[test]
    fn opencode_v2_legacy_inline_without_session_part_table_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = setup_opencode_v266_db(tmp.path(), false);
        assert!(!crate::monitor::opencode_parser::has_session_part_table(
            &conn
        ));
        conn.execute(
            "INSERT INTO session_message VALUES ('m1', ?1, 'assistant', 1, 100, 100,
                '{\"content\":[{\"type\":\"text\",\"text\":\"内联回复\"}]}')",
            [SID],
        )
        .unwrap();

        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind, "assistant");
        assert_eq!(msgs[0].content, "内联回复");
    }

    /// 混合共存：msg 1 使用内联 `content[]`（即使存在同 id 的 session_part 行也以内联为准），
    /// msg 2 `content: []` 回退读取 `session_part`。
    #[test]
    fn opencode_v266_mixed_inline_and_session_part_prefers_non_empty_inline() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = setup_opencode_v266_db(tmp.path(), true);
        conn.execute(
            "INSERT INTO session_message VALUES ('m1', ?1, 'assistant', 1, 100, 100,
                '{\"content\":[{\"type\":\"text\",\"text\":\"内联优先\"}]}')",
            [SID],
        )
        .unwrap();
        // 给非空内联消息塞入干扰部件，断言不会被读出。
        conn.execute(
            "INSERT INTO session_part VALUES ('m1', ?1, 0, 'text', NULL, 101, 101,
                '{\"type\":\"text\",\"text\":\"不应覆盖内联\"}')",
            [SID],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES ('m2', ?1, 'assistant', 2, 200, 200,
                '{\"content\":[]}')",
            [SID],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_part VALUES ('m2', ?1, 0, 'text', NULL, 201, 201,
                '{\"type\":\"text\",\"text\":\"拆分表消息\"}')",
            [SID],
        )
        .unwrap();

        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        let contents: Vec<&str> = msgs.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["内联优先", "拆分表消息"]);
    }

    /// `native_opencode_pending_evidence` 适配 v2.6.6 `session_part`：
    /// 1) 待决 question 仅存于 `session_part` 且无 `id`（靠 `call_id` 兜底）→ 返回 `opencode:part:<call_id>`；
    /// 2) `session_part` 含坏 JSON 行或非对象 JSON 行 → 严格 fail-closed 返回 `None`。
    #[test]
    fn native_opencode_pending_evidence_reads_v266_session_part_and_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let _home_guard = with_native_home(tmp.path().to_path_buf());
        let conn = setup_opencode_v266_db(tmp.path(), true);
        conn.execute(
            "INSERT INTO session_message VALUES ('m1', ?1, 'user', 1, 100, 100,
                '{\"text\":\"帮我选\"}')",
            [SID],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES ('m2', ?1, 'assistant', 2, 200, 200,
                '{\"finish\":\"tool-calls\",\"content\":[]}')",
            [SID],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_part VALUES ('m2', ?1, 0, 'tool', 'call_pending_v266', 201, 201, ?2)",
            rusqlite::params![
                SID,
                serde_json::json!({
                    "name": "question",
                    "state": {
                        "status": "pending",
                        "input": {"questions": [{"question": "选哪个?", "options": [{"label": "A"}]}]}
                    }
                })
                .to_string()
            ],
        )
        .unwrap();

        assert_eq!(
            native_opencode_pending_evidence(SID, 200).as_deref(),
            Some("opencode:part:call_pending_v266")
        );

        conn.execute(
            "UPDATE session_part SET session_id='other' WHERE message_id='m2'",
            [],
        )
        .unwrap();
        assert_eq!(
            native_opencode_pending_evidence(SID, 200),
            None,
            "同消息 id 不得借用另一会话的待答"
        );
        conn.execute(
            "UPDATE session_part SET session_id=?1 WHERE message_id='m2'",
            [SID],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_part VALUES ('m2', 'other', 1, 'text', NULL, 202, 202, '{}')",
            [],
        )
        .unwrap();
        assert_eq!(
            native_opencode_pending_evidence(SID, 200),
            None,
            "同消息混入异会话部件即未知，不能过滤冲突行"
        );
        conn.execute("DELETE FROM session_part WHERE session_id='other'", [])
            .unwrap();
        assert_eq!(
            native_opencode_pending_evidence(SID, 200).as_deref(),
            Some("opencode:part:call_pending_v266")
        );
        // data 未带 type 时先用分表列回填，再校验整个消息中的每个部件。
        conn.execute(
            "INSERT INTO session_part VALUES ('m2', ?1, 1, 'text', NULL, 202, 202, '{\"text\":\"ok\"}')",
            [SID],
        ).unwrap();
        assert_eq!(
            native_opencode_pending_evidence(SID, 200).as_deref(),
            Some("opencode:part:call_pending_v266")
        );
        conn.execute("UPDATE session_part SET type='  ' WHERE ordinal=1", [])
            .unwrap();
        assert_eq!(
            native_opencode_pending_evidence(SID, 200),
            None,
            "分表也无法回填有效类型"
        );
        conn.execute("DELETE FROM session_part WHERE ordinal=1", [])
            .unwrap();
        assert_eq!(
            native_opencode_pending_evidence(SID, 200).as_deref(),
            Some("opencode:part:call_pending_v266")
        );

        // 更新的 assistant 缺分表内容时，无法证明前一条仍属当前待答。
        conn.execute(
            "INSERT INTO session_message VALUES ('m3', ?1, 'assistant', 3, 300, 300, '{\"content\":[]}')",
            [SID],
        ).unwrap();
        assert_eq!(native_opencode_pending_evidence(SID, 200), None);
        conn.execute("DELETE FROM session_message WHERE id='m3'", [])
            .unwrap();
        assert_eq!(
            native_opencode_pending_evidence(SID, 200).as_deref(),
            Some("opencode:part:call_pending_v266")
        );

        // 注入坏 JSON 行：严格路径必须返回 None。
        conn.execute(
            "INSERT INTO session_part VALUES ('m2', ?1, 1, 'text', NULL, 202, 202, '{bad-json')",
            [SID],
        )
        .unwrap();
        assert_eq!(native_opencode_pending_evidence(SID, 200), None);

        // 替换为非对象 JSON 行：严格路径同样必须返回 None。
        conn.execute(
            "UPDATE session_part SET data = '[\"not-an-object\"]' WHERE ordinal = 1",
            [],
        )
        .unwrap();
        assert_eq!(native_opencode_pending_evidence(SID, 200), None);
    }

    /// 评审 Important #1 回归锁：`data.id` 为 `null` 或 `""` 时不得遮蔽回填或既有的 `callID`，
    /// 同时独立验证 `load_v2_session_parts` 清理、`append_opencode_v2_content_items` 与
    /// `opencode_part_pending_id` 两条下游读取路径。
    #[test]
    fn opencode_v266_null_or_empty_id_does_not_shadow_call_id() {
        for (idx, bad_id) in [serde_json::Value::Null, serde_json::json!("")]
            .into_iter()
            .enumerate()
        {
            let call_id = format!("call_backfill_{idx}");
            let expected = format!("opencode:part:{call_id}");

            // 1) 直测下游纯函数：未经 load_v2_session_parts 清理时仍须跳过空/null id。
            let raw_part = serde_json::json!({
                "type": "tool",
                "id": bad_id,
                "callID": call_id,
                "name": "question",
                "state": {
                    "status": "pending",
                    "input": {"questions": [{"question": "选哪个?", "options": [{"label": "A"}]}]}
                }
            });
            assert_eq!(
                opencode_part_pending_id(&raw_part).as_deref(),
                Some(expected.as_str())
            );
            let mut out = Vec::new();
            append_opencode_v2_content_items(&mut out, &[raw_part], Some(100));
            assert_eq!(out[0].event_id.as_deref(), Some(expected.as_str()));

            // 2) 经 SQLite `session_part` 回填：data 含 null/"" 的 id 与 callID，列 call_id 兜底。
            let tmp = tempfile::tempdir().unwrap();
            let _home_guard = with_native_home(tmp.path().to_path_buf());
            let conn = setup_opencode_v266_db(tmp.path(), true);
            conn.execute(
                "INSERT INTO session_message VALUES ('m1', ?1, 'assistant', 1, 200, 200,
                    '{\"finish\":\"tool-calls\",\"content\":[]}')",
                [SID],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_part VALUES ('m1', ?1, 0, 'tool', ?2, 201, 201, ?3)",
                rusqlite::params![
                    SID,
                    call_id,
                    serde_json::json!({
                        "id": bad_id,
                        "callID": bad_id,
                        "name": "question",
                        "state": {
                            "status": "pending",
                            "input": {"questions": [{"question": "选哪个?", "options": [{"label": "A"}]}]}
                        }
                    })
                    .to_string()
                ],
            )
            .unwrap();

            let parts = load_v2_session_parts(&conn, SID, "m1", true).unwrap();
            assert_eq!(parts.len(), 1);
            assert!(parts[0].get("id").is_none(), "null/空 id 应被清理");
            assert_eq!(
                parts[0].get("callID").and_then(|v| v.as_str()),
                Some(call_id.as_str())
            );

            let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
                .unwrap()
                .messages;
            assert_eq!(msgs[0].event_id.as_deref(), Some(expected.as_str()));
            assert_eq!(
                native_opencode_pending_evidence(SID, 200).as_deref(),
                Some(expected.as_str())
            );
        }
    }

    /// 丁T1 复评 F-3：opencode 问答类部件在**终态**（completed / error）→ 追加一条
    /// tool-result（销卡信号，问答端点据此判「已答」让卡片消失）；
    /// **待决**（pending/running）→ 不追加（否则卡片在待决窗口内被自己误销）。
    /// 夹具用 2026-09-21 本机 part 表实测形态（state.status / input.questions / output）
    #[test]
    fn opencode_question_part_emits_tool_result_only_when_answered() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".local/share/opencode/opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (message_id TEXT, data TEXT, time_created INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m1', ?1, 100, '{\"role\":\"assistant\"}')",
            [SID],
        )
        .unwrap();
        // 已答（completed + metadata.answers + output）
        conn.execute(
            r#"INSERT INTO part VALUES ('m1', '{"type":"tool","tool":"question","state":{"status":"completed","input":{"questions":[{"question":"Which folder?","options":[{"label":"out"}]}]},"metadata":{"answers":[["out"]],"truncated":false},"output":"{\"answers\":[[\"out\"]]}"}}', 1)"#,
            [],
        )
        .unwrap();
        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["tool-call", "tool-result"],
            "已答的 question 部件必须补一条 tool-result（销卡信号）"
        );
        assert!(
            msgs[1].content.contains("out"),
            "tool-result 取 state.output，实际：{}",
            msgs[1].content
        );

        // 待决（running，无 answers/output）→ **不产** tool-result
        conn.execute("DELETE FROM part", []).unwrap();
        conn.execute(
            r#"INSERT INTO part VALUES ('m1', '{"type":"tool","tool":"question","state":{"status":"running","input":{"questions":[{"question":"Which folder?","options":[{"label":"out"}]}]},"time":{"start":1783326720870}}}', 2)"#,
            [],
        )
        .unwrap();
        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["tool-call"],
            "待决期间不得补 tool-result（否则卡片被自己误销）"
        );

        // 被拒（error，无 output）→ 补 tool-result（终态，兜底文案）
        conn.execute("DELETE FROM part", []).unwrap();
        conn.execute(
            r#"INSERT INTO part VALUES ('m1', '{"type":"tool","tool":"question","state":{"status":"error","error":"The user dismissed this question","input":{"questions":[{"question":"q","options":[{"label":"a"}]}]}}}', 3)"#,
            [],
        )
        .unwrap();
        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["tool-call", "tool-result"],
            "被拒（error）是终态 → 补销卡信号"
        );
        assert_eq!(msgs[1].content, "问题已作答", "缺 output → 兜底文案");

        // 非问答工具（bash，即便 completed）→ **不产** tool-result（零回归锁：
        // 其它工具的消息流形态不动，见上方 opencode_maps_message_parts 的 kinds 断言）
        conn.execute("DELETE FROM part", []).unwrap();
        conn.execute(
            r#"INSERT INTO part VALUES ('m1', '{"type":"tool","tool":"bash","state":{"status":"completed","input":{"cmd":"ls"},"output":"file.txt"}}', 4)"#,
            [],
        )
        .unwrap();
        let msgs = read_session_messages_with(tmp.path(), "opencode", SID, 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(kinds, vec!["tool-call"], "非问答工具仍不产 tool-result");
    }

    /// F-3 纯函数单测：判据本身的三层（名字 / 形态 / 终态），含「名字异但形态同」
    /// 与「名字同但非终态」两个方向
    #[test]
    fn answered_question_part_predicate() {
        let q = |tool: &str, status: &str, with_shape: bool| {
            let input = if with_shape {
                serde_json::json!({"questions": [{"question": "q", "options": [{"label": "a"}]}]})
            } else {
                serde_json::json!({"cmd": "ls"})
            };
            serde_json::json!({
                "type": "tool",
                "tool": tool,
                "state": {"status": status, "input": input}
            })
        };
        // 终态（两种）：名字命中 / 名字异但形态命中
        assert!(is_answered_question_part(&q("question", "completed", true)));
        assert!(is_answered_question_part(&q("question", "error", true)));
        assert!(is_answered_question_part(&q(
            "question_v2",
            "completed",
            true
        )));
        // 非终态 → 不判已答（待决窗口内不销卡）
        assert!(!is_answered_question_part(&q("question", "pending", true)));
        assert!(!is_answered_question_part(&q("question", "running", true)));
        // 非问答工具 / 非 tool 类型 → 不判
        assert!(!is_answered_question_part(&q("bash", "completed", false)));
        assert!(!is_answered_question_part(
            &serde_json::json!({"type": "text", "text": "x"})
        ));
        // 名字命中但形态缺失：仍按名字判（与 monitor 侧 pending_question_part 同口径）
        assert!(is_answered_question_part(&q(
            "question",
            "completed",
            false
        )));
    }

    // ==== OpenClaw（acp_replay tmp sqlite + 优雅降级）====

    fn openclaw_db(path: &Path) -> Connection {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        Connection::open(path).unwrap()
    }

    fn openclaw_event(conn: &Connection, session: &str, seq: i64, at: i64, update: &str) {
        conn.execute(
            "INSERT INTO acp_replay_events (session_id, seq, at, session_key, update_json) VALUES (?1,?2,?3,'k',?4)",
            rusqlite::params![session, seq, at, update],
        )
        .unwrap();
    }

    /// 优雅降级裁决的三态：无 ~/.openclaw、库在但表不在、表在但会话不在 →
    /// 一律 Err("OpenClaw 暂无本地消息历史可读")，不阻塞其余七工具
    #[test]
    fn openclaw_degrades_gracefully_without_history() {
        let tmp = tempfile::tempdir().unwrap();
        // (1) 目录不存在
        let r = read_session_messages_with(tmp.path(), "openclaw", "sess-x", 200);
        assert!(r.unwrap_err().contains("OpenClaw 暂无本地消息历史可读"));
        // (2) 库在但 acp_replay_events 表缺失（旧版存储布局）
        openclaw_db(&tmp.path().join(".openclaw/state/openclaw.sqlite"));
        let r = read_session_messages_with(tmp.path(), "openclaw", "sess-x", 200);
        assert!(r.unwrap_err().contains("OpenClaw 暂无本地消息历史可读"));
        // (3) 表在但会话无事件
        let conn = openclaw_db(&tmp.path().join(".openclaw/state/openclaw.sqlite"));
        conn.execute_batch(
            "CREATE TABLE acp_replay_events (
                session_id TEXT NOT NULL, seq INTEGER NOT NULL, at INTEGER NOT NULL,
                session_key TEXT NOT NULL, run_id TEXT, update_json TEXT NOT NULL,
                PRIMARY KEY (session_id, seq)
             );",
        )
        .unwrap();
        openclaw_event(
            &conn,
            "other-session",
            1,
            100,
            r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}"#,
        );
        let r = read_session_messages_with(tmp.path(), "openclaw", "sess-x", 200);
        assert!(r.unwrap_err().contains("OpenClaw 暂无本地消息历史可读"));
    }

    /// ACP sessionUpdate → 统一条目映射（2026-09-15 实机探测的 update_json 结构）
    #[test]
    fn openclaw_maps_acp_replay_events() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = openclaw_db(&tmp.path().join(".openclaw/state/openclaw.sqlite"));
        conn.execute_batch(
            "CREATE TABLE acp_replay_events (
                session_id TEXT NOT NULL, seq INTEGER NOT NULL, at INTEGER NOT NULL,
                session_key TEXT NOT NULL, run_id TEXT, update_json TEXT NOT NULL,
                PRIMARY KEY (session_id, seq)
             );",
        )
        .unwrap();
        openclaw_event(
            &conn,
            "s1",
            1,
            100,
            r#"{"sessionUpdate":"session_info_update","title":"t"}"#,
        );
        openclaw_event(
            &conn,
            "s1",
            2,
            200,
            r#"{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"帮我看看"}}"#,
        );
        openclaw_event(
            &conn,
            "s1",
            3,
            300,
            r#"{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"思考中"}}"#,
        );
        openclaw_event(
            &conn,
            "s1",
            4,
            400,
            r#"{"sessionUpdate":"tool_call","toolCallId":"c1","title":"Bash","rawInput":{"command":"ls"}}"#,
        );
        openclaw_event(
            &conn,
            "s1",
            5,
            500,
            r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"完成"}}"#,
        );

        let msgs = read_session_messages_with(tmp.path(), "openclaw", "s1", 200)
            .unwrap()
            .messages;
        let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["user", "thinking", "tool-call", "assistant"],
            "会话级元事件不出条目"
        );
        assert_eq!(msgs[0].content, "帮我看看");
        assert_eq!(msgs[0].ts, Some(200));
        assert_eq!(msgs[2].tool_name.as_deref(), Some("Bash"));
        assert!(msgs[2]
            .tool_args
            .as_deref()
            .unwrap_or_default()
            .contains("\"command\":\"ls\""));
        assert_eq!(msgs[3].content, "完成");
    }

    // ==== Claude 原生待答生命周期（严格主 JSONL 纯函数）====

    /// AUQ tool_use 落盘即待答；只有**同一 tool_use_id** 的 tool_result、或真实
    /// 用户文本新回合才关闭；无关 tool_result 不关闭。原生 id/时间戳/问卷透出。
    #[test]
    fn claude_native_pending_lifecycle_tracks_matching_result_and_user_turn() {
        let auq = serde_json::json!({
            "type": "assistant", "sessionId": UUID, "timestamp": "2026-12-09T10:00:01.000Z",
            "message": {"role": "assistant", "content": [{
                "type": "tool_use", "id": "toolu_auq_1", "name": "AskUserQuestion",
                "input": {"questions": [{"header": "水果", "question": "喜欢哪种水果？",
                    "multiSelect": false, "options": [{"label": "Apple", "description": "苹果"}]}]}
            }]}
        })
        .to_string();
        let result = |id: &str| {
            serde_json::json!({
                "type": "user", "sessionId": UUID, "timestamp": "2026-12-09T10:00:02.000Z",
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": id, "content": "answered"}]}
            })
            .to_string()
        };
        let user_turn = serde_json::json!({
            "type": "user", "sessionId": UUID, "timestamp": "2026-12-09T10:00:03.000Z",
            "message": {"role": "user", "content": "不用问了"}
        })
        .to_string();

        // ① 无结果 → 待答，原生身份/时间/问卷透出
        let pending = claude_native_pending_from_lines(std::slice::from_ref(&auq), UUID)
            .expect("AUQ tool_use 在场且无 tool_result 时必须待答");
        assert_eq!(
            (
                pending.id.as_str(),
                pending.timestamp_ms,
                pending.questions.len(),
                pending.questions[0].question.as_str()
            ),
            (
                "toolu_auq_1",
                iso_to_ms("2026-12-09T10:00:01.000Z").unwrap(),
                1,
                "喜欢哪种水果？"
            )
        );
        // ② 无关 tool_result 不关闭
        assert_eq!(
            claude_native_pending_from_lines(&[auq.clone(), result("toolu_other")], UUID)
                .map(|p| p.id),
            Some("toolu_auq_1".to_string()),
            "无关工具结果不结束问答"
        );
        // ③ 匹配 tool_result 关闭；④ 真实用户文本新回合关闭
        assert!(
            claude_native_pending_from_lines(&[auq.clone(), result("toolu_auq_1")], UUID).is_none(),
            "匹配 tool_result 后不得仍待答"
        );
        assert!(
            claude_native_pending_from_lines(&[auq, user_turn], UUID).is_none(),
            "真实用户文本新回合后旧待答必须失效"
        );
    }

    // ==== Claude 原生已闭合调用（旧 attempt 收口的唯一证据面）====

    fn auq_call(id: &str) -> String {
        serde_json::json!({
            "type": "assistant", "sessionId": UUID, "timestamp": "2026-12-09T10:00:01.000Z",
            "message": {"role": "assistant", "content": [{
                "type": "tool_use", "id": id, "name": "AskUserQuestion",
                "input": {"questions": [{"header": "水果", "question": "喜欢哪种水果？",
                    "multiSelect": false, "options": [{"label": "Apple", "description": "苹果"}]}]}
            }]}
        })
        .to_string()
    }

    fn tool_result(id: &str, is_error: bool) -> String {
        serde_json::json!({
            "type": "user", "sessionId": UUID, "timestamp": "2026-12-09T10:00:02.000Z",
            "message": {"role": "user", "content": [{
                "type": "tool_result", "tool_use_id": id, "content": "answered",
                "is_error": is_error
            }]}
        })
        .to_string()
    }

    /// **只有同会话、同 id、其后出现的成功 tool_result** 才算一次闭合调用：
    /// 返回原生 id 与完整题面（供调用方重算旧锚），并且不产生答案副本。
    #[test]
    fn claude_closed_calls_require_matching_successful_result() {
        let closed = super::claude_pending::claude_closed_calls_from_lines(
            &[
                auq_call("toolu_auq_1"),
                tool_result("toolu_other", false),
                tool_result("toolu_auq_1", false),
            ],
            UUID,
        );
        assert_eq!(closed.len(), 1, "只应闭合精确配对的那一次调用");
        assert_eq!(closed[0].id, "toolu_auq_1");
        assert_eq!(closed[0].questions.len(), 1);
        assert_eq!(closed[0].questions[0].question, "喜欢哪种水果？");
        // 结果出现在调用之前 → 不构成闭合证据（时间顺序不可倒置）。
        assert!(super::claude_pending::claude_closed_calls_from_lines(
            &[tool_result("toolu_auq_1", false), auq_call("toolu_auq_1")],
            UUID,
        )
        .is_empty());
    }

    /// 错误终态（`is_error=true`）不放行；id 重复（调用或结果重复）不放行；
    /// 无结果不放行——这些都不能成为旧 A 的收口证据。
    #[test]
    fn claude_closed_calls_reject_error_duplicate_and_unfinished() {
        // 错误终态：调用被拒绝，不是成功闭合。
        assert!(super::claude_pending::claude_closed_calls_from_lines(
            &[auq_call("toolu_auq_1"), tool_result("toolu_auq_1", true)],
            UUID,
        )
        .is_empty());
        // 同 id 的调用重复出现 → 身份多义，保守丢弃。
        assert!(super::claude_pending::claude_closed_calls_from_lines(
            &[
                auq_call("toolu_auq_1"),
                auq_call("toolu_auq_1"),
                tool_result("toolu_auq_1", false),
            ],
            UUID,
        )
        .is_empty());
        // 同 id 的结果重复出现 → 终态多义，保守丢弃（不选其一）。
        assert!(super::claude_pending::claude_closed_calls_from_lines(
            &[
                auq_call("toolu_auq_1"),
                tool_result("toolu_auq_1", false),
                tool_result("toolu_auq_1", false),
            ],
            UUID,
        )
        .is_empty());
        // 未结束：只有调用、无结果。
        assert!(super::claude_pending::claude_closed_calls_from_lines(
            &[auq_call("toolu_auq_1")],
            UUID,
        )
        .is_empty());
    }

    /// 跨会话转写 / 角色身份不符 → 整窗不可信，一律空集；不得把别的会话的
    /// 成功结果当成本会话旧 A 的收口证据。
    #[test]
    fn claude_closed_calls_reject_foreign_or_malformed_identity() {
        let foreign = auq_call("toolu_auq_1").replace(UUID, "11111111-2222-3333-4444-555555555555");
        let foreign_result =
            tool_result("toolu_auq_1", false).replace(UUID, "11111111-2222-3333-4444-555555555555");
        assert!(super::claude_pending::claude_closed_calls_from_lines(
            &[auq_call("toolu_auq_1"), foreign_result],
            UUID,
        )
        .is_empty());
        assert!(super::claude_pending::claude_closed_calls_from_lines(
            &[foreign, tool_result("toolu_auq_1", false)],
            UUID,
        )
        .is_empty());
        // 非 JSON / 缺 role 等未知形态 → 空集（不猜）。
        assert!(super::claude_pending::claude_closed_calls_from_lines(
            &["not-json".to_string()],
            UUID
        )
        .is_empty());
        let no_role = serde_json::json!({
            "type": "assistant", "sessionId": UUID,
            "message": {"content": []}
        })
        .to_string();
        assert!(super::claude_pending::claude_closed_calls_from_lines(&[no_role], UUID).is_empty());
    }

    // ==== Task 1B：严格原生回执（toolUseResult.answers）合成夹具（题面/ID 全合成，不读任何真实文件）====

    fn auq_call_two_questions(id: &str) -> String {
        serde_json::json!({
            "type": "assistant", "sessionId": UUID, "timestamp": "2026-12-09T10:00:01.000Z",
            "message": {"role": "assistant", "content": [{
                "type": "tool_use", "id": id, "name": "AskUserQuestion",
                "input": {"questions": [
                    {"header": "Q1", "question": "Synthetic Q1: pick a primary color?",
                     "multiSelect": false,
                     "options": [{"label": "Red"}, {"label": "Blue"}]},
                    {"header": "Q2", "question": "Synthetic Q2: pick pets?",
                     "multiSelect": true,
                     "options": [{"label": "Cat"}, {"label": "Dog"}, {"label": "Fish"}]}
                ]}
            }]}
        })
        .to_string()
    }

    fn tool_result_with_answers(id: &str, is_error: bool, answers: serde_json::Value) -> String {
        serde_json::json!({
            "type": "user", "sessionId": UUID, "timestamp": "2026-12-09T10:00:02.000Z",
            "message": {"role": "user", "content": [{
                "type": "tool_result", "tool_use_id": id, "content": "answered",
                "is_error": is_error
            }]},
            "toolUseResult": {"answers": answers}
        })
        .to_string()
    }

    fn synthetic_answers_json() -> serde_json::Value {
        serde_json::json!({
            "Synthetic Q1: pick a primary color?": "Red",
            "Synthetic Q2: pick pets?": "Cat, Fish"
        })
    }

    fn synthetic_expected_answers() -> Vec<crate::inject::question::BatchAnswer> {
        vec![
            crate::inject::question::BatchAnswer {
                question_index: 0,
                selected_index: Some(0),
                selected_indices: vec![],
                free_text: None,
            },
            // 多选请求顺序 [2, 0]（Fish, Cat）、原生值 "Cat, Fish"（选项序）：
            // 锁定「排序后集合全等」口径——顺序差异不算错答案，内容差异才算。
            crate::inject::question::BatchAnswer {
                question_index: 1,
                selected_index: None,
                selected_indices: vec![2, 0],
                free_text: None,
            },
        ]
    }

    fn closed_call_by_id(
        lines: &[String],
        id: &str,
    ) -> Option<super::claude_pending::ClaudeClosedQuestionCall> {
        super::claude_pending::claude_closed_calls_from_lines(lines, UUID)
            .into_iter()
            .find(|call| call.id == id)
    }

    fn synthetic_closed(
        answers: serde_json::Value,
    ) -> super::claude_pending::ClaudeClosedQuestionCall {
        closed_call_by_id(
            &[
                auq_call_two_questions("toolu_synth_1"),
                tool_result_with_answers("toolu_synth_1", false, answers),
            ],
            "toolu_synth_1",
        )
        .expect("合成正例必须闭合")
    }

    /// 正例 exact shape：同 SID、唯一 id、成功结果、toolUseResult.answers 逐题严格一致
    /// → 闭合携带 answers 且验证通过；可信 id 只认 `claude:tool_use:` 前缀形态。
    #[test]
    fn claude_native_reply_exact_answers_match() {
        let closed = synthetic_closed(synthetic_answers_json());
        assert_eq!(closed.answers.as_ref().map(|m| m.len()), Some(2));
        assert!(super::claude_pending::claude_native_receipt_answers_match(
            &closed,
            "toolu_synth_1",
            &closed.questions.clone(),
            &synthetic_expected_answers()
        ));
        assert_eq!(
            super::claude_pending::claude_trusted_native_id("claude:tool_use:toolu_synth_1"),
            Some("toolu_synth_1")
        );
        assert_eq!(
            super::claude_pending::claude_trusted_native_id(UUID),
            None,
            "mark 实例 id 不认"
        );
        assert_eq!(
            super::claude_pending::claude_trusted_native_id("claude:tool_use: toolu_synth_1 "),
            None,
            "首尾空白坏身份不认（不 trim 后配对）"
        );
    }

    /// 读后截止（1B fix1）：快照行集本身完全匹配，但取信前 deadline 已过 → 不认；
    /// 同一截止在未来 → 认。锁定「fetch 成功后、采信前再 check deadline」。
    #[test]
    fn claude_native_receipt_deadline_after_read_rejects() {
        let lines = vec![
            auq_call_two_questions("toolu_synth_1"),
            tool_result_with_answers("toolu_synth_1", false, synthetic_answers_json()),
        ];
        let questions = closed_call_by_id(&lines, "toolu_synth_1")
            .expect("合成正例必须闭合")
            .questions;
        let expired = std::time::Instant::now() - std::time::Duration::from_millis(1);
        assert!(
            !super::claude_pending::claude_native_receipt_match_from_lines(
                &lines,
                UUID,
                "claude:tool_use:toolu_synth_1",
                &questions,
                &synthetic_expected_answers(),
                expired,
            )
        );
        let future = std::time::Instant::now() + std::time::Duration::from_secs(30);
        assert!(
            super::claude_pending::claude_native_receipt_match_from_lines(
                &lines,
                UUID,
                "claude:tool_use:toolu_synth_1",
                &questions,
                &synthetic_expected_answers(),
                future,
            )
        );
    }

    /// 原始 JSON 重复 answers key（1B fix1）：Value 折叠会取后值（此处后值恰为
    /// 期望答案），严格专用解析必须在构造映射前拒绝——闭合仍在（旧 NativeClosed
    /// 不受影响），但 answers=None、回执验证不认。
    #[test]
    fn claude_native_reply_rejects_duplicate_raw_answer_keys() {
        let dup_result = format!(
            r#"{{"type":"user","sessionId":"{UUID}","timestamp":"2026-12-09T10:00:02.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_synth_1","content":"answered","is_error":false}}]}},"toolUseResult":{{"answers":{{"Synthetic Q1: pick a primary color?":"Blue","Synthetic Q1: pick a primary color?":"Red","Synthetic Q2: pick pets?":"Cat, Fish"}}}}}}"#
        );
        let lines = vec![auq_call_two_questions("toolu_synth_1"), dup_result];
        let closed = closed_call_by_id(&lines, "toolu_synth_1")
            .expect("重复 key 不影响旧闭合口径（NativeClosed 不带历史答案）");
        assert_eq!(closed.answers, None, "重复原始 key 必须整映射不认");
        assert!(!super::claude_pending::claude_native_receipt_answers_match(
            &closed,
            "toolu_synth_1",
            &closed.questions.clone(),
            &synthetic_expected_answers()
        ));
    }

    /// 错 id / 错答案 / 缺键 / 多键 / 错分隔符 / 题面漂移 / 自由文本 → 一律不认。
    #[test]
    fn claude_native_reply_rejects_wrong_id_wrong_answers_and_freetext() {
        let closed = synthetic_closed(synthetic_answers_json());
        let questions = closed.questions.clone();
        let expected = synthetic_expected_answers();
        // 旧卷 id 已闭合也不得冒充本次可信 id
        assert!(!super::claude_pending::claude_native_receipt_answers_match(
            &closed,
            "toolu_old_9",
            &questions,
            &expected
        ));
        // 结果 id 与调用 id 不配对 → 无闭合调用（验证根本无从谈起）
        assert!(closed_call_by_id(
            &[
                auq_call_two_questions("toolu_synth_1"),
                tool_result_with_answers("toolu_other", false, synthetic_answers_json()),
            ],
            "toolu_synth_1"
        )
        .is_none());
        // 错答案：Blue ≠ Red
        let wrong = synthetic_closed(serde_json::json!({
            "Synthetic Q1: pick a primary color?": "Blue",
            "Synthetic Q2: pick pets?": "Cat, Fish"
        }));
        assert!(!super::claude_pending::claude_native_receipt_answers_match(
            &wrong,
            "toolu_synth_1",
            &questions,
            &expected
        ));
        // 缺键（少 Q2）
        let missing = synthetic_closed(serde_json::json!({
            "Synthetic Q1: pick a primary color?": "Red"
        }));
        assert!(!super::claude_pending::claude_native_receipt_answers_match(
            &missing,
            "toolu_synth_1",
            &questions,
            &expected
        ));
        // 多键（多一题不在卷内）
        let extra = synthetic_closed(serde_json::json!({
            "Synthetic Q1: pick a primary color?": "Red",
            "Synthetic Q2: pick pets?": "Cat, Fish",
            "Synthetic Q3: not in this questionnaire?": "Red"
        }));
        assert!(!super::claude_pending::claude_native_receipt_answers_match(
            &extra,
            "toolu_synth_1",
            &questions,
            &expected
        ));
        // 错分隔符：仅逗号无空格 → token 含逗号，严格拒
        let separator = synthetic_closed(serde_json::json!({
            "Synthetic Q1: pick a primary color?": "Red",
            "Synthetic Q2: pick pets?": "Cat,Fish"
        }));
        assert!(!super::claude_pending::claude_native_receipt_answers_match(
            &separator,
            "toolu_synth_1",
            &questions,
            &expected
        ));
        // 题面漂移（预期题面与闭合调用题面不等）
        let mut drifted = questions.clone();
        drifted[0].options[0].label = "Green".to_string();
        assert!(!super::claude_pending::claude_native_receipt_answers_match(
            &closed,
            "toolu_synth_1",
            &drifted,
            &expected
        ));
        // 自由文本不是预设答案 → 本验证不认（只处理预设单选/多选）
        let mut with_text = expected.clone();
        with_text[0].free_text = Some("custom".to_string());
        assert!(!super::claude_pending::claude_native_receipt_answers_match(
            &closed,
            "toolu_synth_1",
            &questions,
            &with_text
        ));
        // answers 值非字符串 → 携带 None、验证不认（闭合本身不受影响）
        let malformed = synthetic_closed(serde_json::json!({
            "Synthetic Q1: pick a primary color?": 3,
            "Synthetic Q2: pick pets?": "Cat, Fish"
        }));
        assert_eq!(malformed.answers, None);
        assert!(!super::claude_pending::claude_native_receipt_answers_match(
            &malformed,
            "toolu_synth_1",
            &questions,
            &expected
        ));
    }

    /// 严格原生异常 → 无闭合调用（复用既有 parser 严格口径，此处逐条回执照面锁定）。
    #[test]
    fn claude_native_reply_rejects_duplicate_error_and_result_before_call() {
        let auq = auq_call_two_questions("toolu_synth_1");
        let ok = tool_result_with_answers("toolu_synth_1", false, synthetic_answers_json());
        // 重复结果 → 终态多义，无闭合
        assert!(
            closed_call_by_id(&[auq.clone(), ok.clone(), ok.clone()], "toolu_synth_1").is_none()
        );
        // 重复调用（同 id 二次出现）→ 身份多义，无闭合
        assert!(
            closed_call_by_id(&[auq.clone(), auq.clone(), ok.clone()], "toolu_synth_1").is_none()
        );
        // 错误结果 is_error=true → 非成功终态，无闭合
        assert!(closed_call_by_id(
            &[
                auq.clone(),
                tool_result_with_answers("toolu_synth_1", true, synthetic_answers_json())
            ],
            "toolu_synth_1"
        )
        .is_none());
        // 结果先于调用 → 顺序不可倒置，无闭合
        assert!(closed_call_by_id(&[ok, auq], "toolu_synth_1").is_none());
    }

    // 将归档外壳中的原始 header 和工具结果事件投影成临时 JSONL，经过真实内容入口。
    fn dsh_web_child_tool_results() -> Vec<SessionMessage> {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/dsh-native/0.2.1-rc.5/macos/hybrid/web-subagent-child-sanitized.json"
        ))
        .unwrap();
        let results: Vec<_> = fixture["toolCalls"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["type"] == "tool/result")
            .collect();
        assert_eq!(results.len(), 2, "夹具必须保留两条原始工具结果事件");

        let mut lines = vec![serde_json::to_string(&fixture["header"]).unwrap()];
        lines.extend(
            results
                .into_iter()
                .map(|event| serde_json::to_string(event).unwrap()),
        );
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join(".dsh/sessions/project/child");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join("session.jsonl"), lines.join("\n") + "\n").unwrap();

        let messages = read_session_messages_with(tmp.path(), "dsh", "<child-id>", 200)
            .unwrap()
            .messages;
        assert_eq!(messages.len(), 2, "两条工具结果都应进入内容页");
        assert!(messages.iter().all(|message| message.kind == "tool-result"));
        messages
    }

    #[test]
    fn dsh_web_child_glob_result_includes_text_attachment() {
        let messages = dsh_web_child_tool_results();
        assert!(
            messages[0].content.contains("chain-note.txt"),
            "实际正文：{:?}",
            messages[0].content
        );
    }

    #[test]
    fn dsh_web_child_glob_result_includes_image_attachment() {
        let messages = dsh_web_child_tool_results();
        assert!(
            messages[0].content.contains("tuvis-square.png"),
            "实际正文：{:?}",
            messages[0].content
        );
    }

    #[test]
    fn dsh_web_child_send_result_includes_parent_delivery_receipt() {
        let messages = dsh_web_child_tool_results();
        assert!(
            messages[1]
                .content
                .contains("message delivered to agent session-<parent-id>"),
            "实际正文：{:?}",
            messages[1].content
        );
    }

    /// 复审抓到的漏读：DSH `tool-result.content` 是**裸文本块对象**时，正文必须
    /// 保留（旧实现只认字符串与数组，对象形态整段丢掉，详情里只剩占位文案）。
    #[test]
    fn dsh_tool_result_with_a_bare_text_block_keeps_its_body() {
        let raw = concat!(
            r#"{"type":"tool/result","seq":9,"time":1789311270808,"data":{"message":{"content":["#,
            r#"{"type":"tool-result","toolCallId":"c1","content":{"type":"text","text":"写在裸块里的真实工具输出"},"isError":false}"#,
            r#"]}}}"#,
            "\n"
        );
        let events = crate::monitor::dsh::log::parse_events(raw);
        let messages = map_dsh_events(&events);
        let rendered = format!("{messages:?}");
        assert!(
            rendered.contains("写在裸块里的真实工具输出"),
            "裸文本块形态的工具结果正文不得丢失：{rendered}"
        );
    }

    /// **真实夹具**（不是合成输入）覆盖裸文本块形态。
    ///
    /// 为什么必须补夹具：前面的用例是手写 JSON——它能证明分支存在，但不能证明
    /// 「真实宿主写出来的样子」就是这个形状。`sample6` 是按官方 `tool/result`
    /// 帧结构落的样（`content` 为单个 `{type:"text"}` 对象），断言正文进 content。
    #[test]
    fn dsh_sample6_bare_text_block_fixture_reaches_the_message_body() {
        let text = dsh_fixture("sample6-tool-result-text-block.sanitized.jsonl");
        let events = crate::monitor::dsh::log::parse_events(&text);
        let msgs = map_dsh_events(&events);
        let results: Vec<&SessionMessage> =
            msgs.iter().filter(|m| m.kind == "tool-result").collect();
        assert_eq!(results.len(), 1, "夹具应恰有一条工具结果");
        assert!(
            results[0]
                .content
                .contains("hello from the bare text block"),
            "裸文本块形态的工具结果正文必须进 content，实际：{:?}",
            results[0].content
        );
        assert_ne!(results[0].content, "工具结果", "不得退化成占位文案");
    }

    /// 对照：字符串与块数组两种旧形态仍然可用（不得因修复而回退）。
    #[test]
    fn dsh_tool_result_string_and_array_shapes_still_work() {
        for content in [
            r#""字符串形态的工具输出""#,
            r#"[{"type":"text","text":"数组形态的工具输出"}]"#,
        ] {
            let raw = format!(
                concat!(
                    r#"{{"type":"tool/result","seq":9,"time":1789311270808,"data":{{"message":{{"content":["#,
                    r#"{{"type":"tool-result","toolCallId":"c1","content":{},"isError":false}}"#,
                    r#"]}}}}}}"#,
                    "\n"
                ),
                content
            );
            let events = crate::monitor::dsh::log::parse_events(&raw);
            let rendered = format!("{:?}", map_dsh_events(&events));
            assert!(
                rendered.contains("工具输出"),
                "旧形态必须保持可用（content={content}）：{rendered}"
            );
        }
    }
}
