// 纯消息状态判断 — 从消息内容推导会话状态，不依赖 CPU 或文件年龄启发式
// 移植自 agent-sessions session/status.rs

use crate::session::SessionStatus;

/// content 数组是否含指定 type 的块（has_tool_use / has_text_block / has_tool_result
/// 三判定的共用骨架）
fn has_block_of_type(content: &serde_json::Value, ty: &str) -> bool {
    matches!(content, serde_json::Value::Array(arr)
        if arr.iter().any(|item| item.get("type").and_then(|t| t.as_str()) == Some(ty)))
}

/// 检查 content 是否包含 tool_use 块
pub fn has_tool_use(content: &serde_json::Value) -> bool {
    has_block_of_type(content, "tool_use")
}

/// 检查所有 tool_use 是否都是「等用户输入」类工具——这些应算 Waiting
///
/// 工具表（名字级判定，与 claude 官方工具名精确匹配）：
/// - `AskUserQuestion`：问答等待（K1 既有）；
/// - `ExitPlanMode`（2026-10-04 增补）：**计划批准等待**——claude 写出计划后尾挂
///   ExitPlanMode tool_use 且无 tool_result 时，终端停在本机计划批准对话框
///   （"Claude has written up a plan… Would you like to proceed?" 1/2/3 选项）等用户
///   裁决。此前该形态落 Processing（黄），导致：看板不亮红、审批卡 waiting 门
///   （`remote/api.rs` approve_options_scan + 移动端 `approveMounted`）永不打开——
///   **用户在手机上没有任何入口批准计划**（手工验收实测）。落 Waiting 后红灯/
///   提示音/审批卡全链打通；用户在终端批准后 tool_result 落盘，尾部形态解除，
///   状态自然回落。
pub fn is_waiting_for_user_input(content: &serde_json::Value) -> bool {
    let user_input_tools = ["AskUserQuestion", "ExitPlanMode"];
    if let serde_json::Value::Array(arr) = content {
        let tool_use_blocks: Vec<_> = arr
            .iter()
            .filter(|item| {
                item.get("type")
                    .and_then(|t| t.as_str())
                    .map(|t| t == "tool_use")
                    .unwrap_or(false)
            })
            .collect();
        !tool_use_blocks.is_empty()
            && tool_use_blocks.iter().all(|item| {
                item.get("name")
                    .and_then(|n| n.as_str())
                    .map(|name| user_input_tools.contains(&name))
                    .unwrap_or(false)
            })
    } else {
        false
    }
}

/// 检查 content 是否包含 text 块（正文输出；严格按 type=="text" 判定，
/// 不用 extract_text_content 的宽松 "text" 键抓取，避免把 thinking 等块误判为正文）
pub fn has_text_block(content: &serde_json::Value) -> bool {
    has_block_of_type(content, "text")
}

/// 检查 content 是否包含 tool_result 块
pub fn has_tool_result(content: &serde_json::Value) -> bool {
    has_block_of_type(content, "tool_result")
}

fn extract_text_content(content: &serde_json::Value) -> &str {
    match content {
        serde_json::Value::String(s) => s.as_str(),
        serde_json::Value::Array(arr) => arr
            .iter()
            .find_map(|v| v.get("text").and_then(|t| t.as_str()))
            .unwrap_or(""),
        _ => "",
    }
}

/// Claude 原生中断记录。只接受独立文本，不把正文引用当成回合终止。
pub fn is_interrupted_request(content: &serde_json::Value) -> bool {
    let text = match content {
        serde_json::Value::String(text) => Some(text.as_str()),
        serde_json::Value::Array(blocks)
            if blocks.len() == 1
                && blocks[0].get("type").and_then(|kind| kind.as_str()) == Some("text") =>
        {
            blocks[0].get("text").and_then(|text| text.as_str())
        }
        _ => None,
    };
    matches!(
        text.map(str::trim),
        Some("[Request interrupted by user]" | "[Request interrupted by user for tool use]")
    )
}

/// 本地斜杠命令（不触发 Claude 回复）
pub fn is_local_slash_command(content: &serde_json::Value) -> bool {
    let text = extract_text_content(content);
    let trimmed = text.trim();
    let local_commands = [
        "/clear",
        "/compact",
        "/help",
        "/config",
        "/cost",
        "/doctor",
        "/init",
        "/login",
        "/logout",
        "/memory",
        "/model",
        "/permissions",
        "/pr-comments",
        "/review",
        "/status",
        "/terminal-setup",
        "/vim",
    ];
    if local_commands
        .iter()
        .any(|cmd| trimmed == *cmd || trimmed.starts_with(&format!("{} ", cmd)))
    {
        return true;
    }
    if let Some(start) = trimmed.find("<command-name>") {
        let after = &trimmed[start + "<command-name>".len()..];
        if let Some(end) = after.find("</command-name>") {
            let cmd_name = after[..end].trim();
            return local_commands
                .iter()
                .any(|cmd| cmd_name == *cmd || cmd_name.starts_with(&format!("{} ", cmd)));
        }
    }
    false
}

/// 根据最后一条消息推导会话状态
///
/// `last_has_text`：assistant 行是否含 text（正文）块。thinking-only 行（只有
/// thinking 块、无正文无工具调用）是轮中产物，不算完成信号——否则长思考期间
/// 每落一条 thinking 行就会瞬绿一次（2026-09-19 实测 5 分钟误报 6 次）
///
/// **R03（2026-11-27）只读约束**：本函数的输出语义**不得**为自动接力而改。自动接
/// 力（`inject::queue`）只在 `Idle` / `Finished` 且对话框不在场时放行后继；`Waiting`
/// 在三处产生完全不同的现实（自然结束交回输入框 / 停在审批问答计划批准框 / 用户
/// 主动中断或工具失败后的停摆），状态串无法区分，故一律不当自然终态（见
/// `queue::natural_terminal_evidence`）。若要给某分支换色，那是产品语义变更，
/// 必须走 MASTER-PLAN，不得在这里为了「让自动接力能跑」而伪造完成态。
#[allow(clippy::too_many_arguments)] // 标志位族全参数透传（同 codex_thread_parser 先例）
pub fn determine_status(
    last_msg_type: Option<&str>,
    has_tool_use: bool,
    last_has_text: bool,
    _has_tool_result: bool,
    is_local_command: bool,
    is_interrupted: bool,
    is_user_input_tool: bool,
    file_recently_modified: bool,
) -> SessionStatus {
    match last_msg_type {
        Some("assistant") => {
            if has_tool_use && is_user_input_tool {
                SessionStatus::Waiting
            } else if has_tool_use {
                SessionStatus::Processing
            } else if last_has_text {
                // Assistant finished responding, no pending tool calls → idle
                SessionStatus::Idle
            } else {
                // 只有 thinking/redacted_thinking 等非正文块：轮中思考产物 → 黄
                SessionStatus::Thinking
            }
        }
        Some("user") => {
            if is_local_command || is_interrupted {
                SessionStatus::Waiting
            } else {
                SessionStatus::Thinking
            }
        }
        _ => {
            if file_recently_modified {
                SessionStatus::Processing
            } else {
                SessionStatus::Waiting
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_text_is_idle_even_if_file_recent() {
        // 明确完成信号优先：assistant 正文 + 文件仍在年龄窗口内 → Idle（不再被拉回 Processing）
        assert_eq!(
            determine_status(
                Some("assistant"),
                false,
                true,
                false,
                false,
                false,
                false,
                true
            ),
            SessionStatus::Idle
        );
        assert_eq!(
            determine_status(
                Some("assistant"),
                false,
                true,
                false,
                false,
                false,
                false,
                false
            ),
            SessionStatus::Idle
        );
    }

    #[test]
    fn thinking_only_assistant_is_not_idle() {
        // thinking-only 行（无正文无工具调用）是轮中思考产物 → Thinking，不得瞬绿；
        // 文件新旧两种情况都不得判 Idle
        assert_eq!(
            determine_status(
                Some("assistant"),
                false,
                false,
                false,
                false,
                false,
                false,
                true
            ),
            SessionStatus::Thinking
        );
        assert_eq!(
            determine_status(
                Some("assistant"),
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            SessionStatus::Thinking
        );
    }

    #[test]
    fn has_text_block_ignores_thinking_blocks() {
        // has_text_block 严格认 type=="text"，thinking/redacted_thinking 不算正文
        let thinking_only = serde_json::json!([{ "type": "thinking", "thinking": "hmm" }]);
        assert!(!has_text_block(&thinking_only));
        let with_text = serde_json::json!([
            { "type": "thinking", "thinking": "hmm" },
            { "type": "text", "text": "done" }
        ]);
        assert!(has_text_block(&with_text));
    }

    #[test]
    fn assistant_tool_use_is_processing() {
        assert_eq!(
            determine_status(
                Some("assistant"),
                true,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            SessionStatus::Processing
        );
        // 用户输入类工具（AskUserQuestion）→ Waiting
        assert_eq!(
            determine_status(
                Some("assistant"),
                true,
                false,
                false,
                false,
                false,
                true,
                false
            ),
            SessionStatus::Waiting
        );
    }

    #[test]
    fn fallback_branch_still_uses_file_age() {
        // 兜底分支保留 file_recently_modified 语义
        assert_eq!(
            determine_status(None, false, false, false, false, false, false, true),
            SessionStatus::Processing
        );
        assert_eq!(
            determine_status(None, false, false, false, false, false, false, false),
            SessionStatus::Waiting
        );
    }

    #[test]
    fn exit_plan_mode_pending_is_waiting_for_user_input() {
        // 2026-10-04：计划批准等待（尾挂 ExitPlanMode 无 tool_result）→ Waiting——
        // 修复「手机上没有任何入口批准计划」（手工验收实测：此前落 Processing 黄）
        let plan_pending = serde_json::json!([
            {
                "type": "tool_use",
                "id": "t1",
                "name": "ExitPlanMode",
                "input": { "plan": "# 计划\n\n- 第一步" }
            }
        ]);
        assert!(is_waiting_for_user_input(&plan_pending));
        assert_eq!(
            determine_status(
                Some("assistant"),
                true,  // has_tool_use
                false, // last_has_text
                false, // last_has_tool_result
                false,
                false,
                true, // is_user_input_tool（claude_parser 传 is_waiting_for_user_input 的结果）
                false
            ),
            SessionStatus::Waiting
        );
    }

    #[test]
    fn exit_plan_mode_mixed_with_other_tools_is_not_waiting() {
        // 保守条件不动：ExitPlanMode 与其他 pending 工具混在同一条 assistant →
        // 不算「等用户输入」（全块均 user-input 才 Waiting）
        let mixed = serde_json::json!([
            { "type": "tool_use", "id": "t1", "name": "Bash", "input": {} },
            { "type": "tool_use", "id": "t2", "name": "ExitPlanMode", "input": { "plan": "x" } }
        ]);
        assert!(!is_waiting_for_user_input(&mixed));
    }

    #[test]
    fn ask_user_question_still_waiting_and_other_tools_not() {
        // 既有语义回归锁：AskUserQuestion 单挂 → Waiting；普通工具单挂 → 不 Waiting
        let auq = serde_json::json!([
            { "type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {} }
        ]);
        assert!(is_waiting_for_user_input(&auq));
        let bash = serde_json::json!([
            { "type": "tool_use", "id": "t1", "name": "Bash", "input": {} }
        ]);
        assert!(!is_waiting_for_user_input(&bash));
    }

    #[test]
    fn interrupted_marker_accepts_ordinary_and_tool_use_as_whole_text() {
        // 2026-12-09 实机序列：普通 Esc 落 `[Request interrupted by user]`；
        // 工具调用被拒后中断落 `[Request interrupted by user for tool use]`。
        // 两种标记都必须整段命中（字符串形态与 text 块形态）。
        assert!(is_interrupted_request(&serde_json::json!(
            "[Request interrupted by user]"
        )));
        assert!(is_interrupted_request(&serde_json::json!(
            "[Request interrupted by user for tool use]"
        )));
        assert!(is_interrupted_request(&serde_json::json!([
            { "type": "text", "text": "[Request interrupted by user for tool use]" }
        ])));
        // 抄屏落盘可能带行尾空白：整段判定应容忍首尾空白
        assert!(is_interrupted_request(&serde_json::json!(
            "  [Request interrupted by user for tool use]\n"
        )));
    }

    #[test]
    fn interrupted_marker_rejects_prose_and_quoted_marker() {
        // 标记必须是整段文本本身：正文提及、引用/转述、标记后接正文都不算中断，
        // 否则助手复述中断文案就会把整轮误判为 Waiting。
        for text in [
            "发生错误 [Request interrupted by user for tool use] 请重试",
            "用户说：[Request interrupted by user]",
            "> [Request interrupted by user for tool use]\n后续解释",
            "[Request interrupted by user for tool use] 然后继续",
        ] {
            assert!(
                !is_interrupted_request(&serde_json::json!(text)),
                "整段非纯标记（正文/引用）不得判中断: {text}"
            );
        }
        // text 块形态同样按整段判定（引用助手原文不得命中）
        assert!(!is_interrupted_request(&serde_json::json!([
            {
                "type": "text",
                "text": "助手原文引用：\"[Request interrupted by user for tool use]\""
            }
        ])));
    }
}
