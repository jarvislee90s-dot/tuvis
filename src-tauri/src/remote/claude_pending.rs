//! 从 Claude 原生主会话恢复当前待答证据，不拿消息展示投影替代生命周期。
use crate::inject::question::{parse_questions, BatchAnswer, Question};
use serde_json::Value;

pub(crate) struct ClaudePendingQuestion {
    pub id: String,
    pub timestamp_ms: i64,
    pub questions: Vec<Question>,
    #[cfg(target_os = "macos")]
    pub retired: std::collections::HashSet<String>,
}

/// 原生**已闭合**的 AskUserQuestion 调用：同会话、同原生 `tool_use.id`，且其后
/// 有**精确配对**的成功 `tool_result`（`is_error != true`）。
///
/// 只用于把旧 attempt 收口为 `native_closed`（原生问卷调用已结束）。它**不**产生
/// 任何答案副本，也**不**能当作「网页答案已送达」或 `verified` 的证据。
///
/// 非 macOS 构建里模块仅因测试挂载而存在（生产薄壳是 macOS 专属），无生产调用方；
/// 按库内先例抑制 dead_code（不改变任何行为）。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct ClaudeClosedQuestionCall {
    pub id: String,
    pub questions: Vec<Question>,
    /// 成功 tool_result 同行 `toolUseResult.answers`；缺失/形态不合 → None（闭合不受影响，回执验证不认）。
    pub answers: Option<std::collections::BTreeMap<String, String>>,
}

/// 原生专用 answers 映射（重复 key 拒绝）：`serde_json::Value` 解析会折叠重复
/// 键（后值胜出），故目标结果行必须从**原始行文本**以自定义 Visitor 重解析，
/// 在构造映射前拒绝重复 key；非字符串值/形态不合同样整体不认（→ None）。
/// 仅回执验证消费此映射；旧 NativeClosed 闭合判定不读它（重复 key 不影响闭合）。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct StrictAnswersMap(std::collections::BTreeMap<String, String>);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl<'de> serde::Deserialize<'de> for StrictAnswersMap {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct AnswersVisitor;
        impl<'de> serde::de::Visitor<'de> for AnswersVisitor {
            type Value = StrictAnswersMap;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("toolUseResult.answers object with unique string keys")
            }
            fn visit_map<A>(self, mut access: A) -> Result<StrictAnswersMap, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut map = std::collections::BTreeMap::new();
                while let Some(key) = access.next_key::<String>()? {
                    if map.contains_key(&key) {
                        return Err(serde::de::Error::custom(
                            "duplicate toolUseResult.answers key",
                        ));
                    }
                    let value: String = access.next_value()?;
                    map.insert(key, value);
                }
                Ok(StrictAnswersMap(map))
            }
        }
        deserializer.deserialize_map(AnswersVisitor)
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(serde::Deserialize)]
struct StrictAnswersRow {
    #[serde(rename = "toolUseResult")]
    tool_use_result: Option<StrictAnswersTu>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(serde::Deserialize)]
struct StrictAnswersTu {
    answers: Option<StrictAnswersMap>,
}

/// 从原始行文本严格提取 `toolUseResult.answers`（重复 key/非字符串值/形态不合 → None）。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn strict_row_answers(line: &str) -> Option<std::collections::BTreeMap<String, String>> {
    let row: StrictAnswersRow = serde_json::from_str(line).ok()?;
    row.tool_use_result?.answers.map(|m| m.0)
}

/// 严格配对（纯函数）：返回窗口内所有「调用唯一 + 其后有同 id 成功 tool_result」
/// 的 AskUserQuestion 调用。
///
/// 保守口径：
/// - 任一 user/assistant 行的身份不符（sessionId 不等、role 与 type 不符、非预期
///   块形态）→ 空集（整窗不可信）；
/// - **先按原始 `tool_use.id` 查重、再校验题面**：同一 id 出现多次（哪怕某次题面
///   不可解析）即整条调用排除，绝不用「另一份可解析的副本」当证据；
/// - tool_result 的 `is_error` 若**存在但不是 bool**（含 null）→ 该 id 的所有结果
///   作废（不当作成功，也不替他条目认领）；**字段缺省** = 成功（已知省略形态）；
/// - **id 按原值核验**：调用或结果侧的空串/首尾空白都是坏身份 → 该条排除
///   （结果侧坏 id 进作废集合，调用侧坏 id 整窗拒绝），绝不 trim 后配对；
/// - tool_result 缺**合法 content**（非字符串且非数组）→ 该结果作废；
/// - 重复结果 / 错误终态 / 无结果 / 结果先于调用 → 该调用不参与收口。
///
/// 窗口截断只会让我们看不到更早的调用，不会把无证据当证据。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn claude_closed_calls_from_lines(
    lines: &[String],
    sid: &str,
) -> Vec<ClaudeClosedQuestionCall> {
    struct Call {
        index: usize,
        id: String,
        questions: Vec<Question>,
        duplicated: bool,
    }
    let mut calls: Vec<Call> = Vec::new();
    // tool_use_id → (结果行下标, is_error, 同行 toolUseResult.answers)；作废结果不入表。
    // 多结果块行归属不明 → 该行 answers=None（闭合判定不受影响）。
    type ResultEntry = (
        usize,
        bool,
        Option<std::collections::BTreeMap<String, String>>,
    );
    let mut results = std::collections::HashMap::<String, ResultEntry>::new();
    let mut duplicated_results: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    // 形态不可信的结果（is_error 非 bool / content 非字符串或数组）：该 id 一律
    // 不得当成功证据，即使另有一条形态合法的副本。
    let mut poisoned_results: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (index, line) in lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
    {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let Some(kind) = row.get("type").and_then(Value::as_str) else {
            return Vec::new();
        };
        if row.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if kind != "user" && kind != "assistant" {
            continue;
        }
        if row.get("sessionId").and_then(Value::as_str) != Some(sid)
            || row.pointer("/message/role").and_then(Value::as_str) != Some(kind)
        {
            return Vec::new();
        }
        let Some(content) = row.pointer("/message/content") else {
            return Vec::new();
        };
        if kind == "user" {
            let Some(blocks) = content.as_array() else {
                continue;
            };
            // 同行 toolUseResult.answers 仅当本行恰一个 tool_result 块时归属明确；
            // 多块行同一 answers 无法分属哪个 id → None（闭合判定不受影响，回执验证不认）。
            // 映射从原始行文本严格重解析（重复 key 在构造前拒绝，不经 Value 折叠）。
            let row_answers: Option<std::collections::BTreeMap<String, String>> = if blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                .count()
                == 1
            {
                strict_row_answers(line)
            } else {
                None
            };
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                    continue;
                }
                let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else {
                    continue;
                };
                // **按原值核验**：空串或首尾空白（`" toolu_1 "`）是坏身份，绝不 trim
                // 后再配对——否则会把与 `toolu_1` 不同的裸值当成同一 id。
                if id.is_empty() || id != id.trim() {
                    poisoned_results.insert(id.to_owned());
                    continue;
                }
                // is_error：**缺省** = 成功（已知省略形态）；**存在但非 bool**
                // （含 null/数字/字符串）= 结果作废（该 id 的**所有**副本都不得当
                // 成功证据）。
                let is_error = match block.get("is_error") {
                    None => false,
                    Some(Value::Bool(flag)) => *flag,
                    Some(_) => {
                        poisoned_results.insert(id.to_owned());
                        continue;
                    }
                };
                // 合法 content 必须存在且为字符串或数组；否则同样作废该 id。
                let content_ok = matches!(
                    block.get("content"),
                    Some(Value::String(_)) | Some(Value::Array(_))
                );
                if !content_ok {
                    poisoned_results.insert(id.to_owned());
                    continue;
                }
                if results
                    .insert(id.to_owned(), (index, is_error, row_answers.clone()))
                    .is_some()
                {
                    duplicated_results.insert(id.to_owned());
                }
            }
            continue;
        }
        let Some(blocks) = content.as_array() else {
            return Vec::new();
        };
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_use")
                || block.get("name").and_then(Value::as_str) != Some("AskUserQuestion")
            {
                continue;
            }
            // **按原值核验**（与结果侧同口径）：空串或首尾空白即整窗拒绝，绝不
            // trim 后再参与查重/配对。
            let Some(id) = block.get("id").and_then(Value::as_str) else {
                return Vec::new();
            };
            if id.is_empty() || id != id.trim() {
                return Vec::new();
            }
            // **原始 id 查重先于题面校验**：同 id 再次出现即整条排除，即使本次
            // 题面不可解析也不能掩盖重复。
            if let Some(existing) = calls.iter_mut().find(|call| call.id == id) {
                existing.duplicated = true;
                continue;
            }
            // 题面不可解析 → 无法重算锚点：登记为重复（不可用），后续同 id 副本
            // 也会因上面的查重被排除，绝不用「另一份可解析的副本」当证据。
            let Some(questions) = block
                .get("input")
                .and_then(|input| parse_questions(&input.to_string()))
            else {
                calls.push(Call {
                    index,
                    id: id.to_owned(),
                    questions: Vec::new(),
                    duplicated: true,
                });
                continue;
            };
            calls.push(Call {
                index,
                id: id.to_owned(),
                questions,
                duplicated: false,
            });
        }
    }
    calls
        .into_iter()
        .filter(|call| !call.duplicated && !call.questions.is_empty())
        .filter_map(|call| {
            if duplicated_results.contains(&call.id) || poisoned_results.contains(&call.id) {
                return None;
            }
            let (result_index, is_error, answers) = results.get(&call.id)?;
            // 结果必须先于调用之后出现，且必须是成功终态（错误终态不构成收口证据）。
            if *result_index <= call.index || *is_error {
                return None;
            }
            Some(ClaudeClosedQuestionCall {
                id: call.id,
                questions: call.questions,
                answers: answers.clone(),
            })
        })
        .collect()
}

/// 可信 exact native id 提取（纯函数）：仅认 `claude:tool_use:<id>` 前缀、id 非空且无首尾空白。
///
/// 调用方（生产装配）还必须同时满足 `source == "scan"`——hook mark 的实例 id 不带此前缀，一律不认。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn claude_trusted_native_id(instance_id: &str) -> Option<&str> {
    let id = instance_id.strip_prefix("claude:tool_use:")?;
    (!id.is_empty() && id == id.trim()).then_some(id)
}

/// 严格回执验证（纯函数）：闭合调用须与可信精确 native id、题面全等，且
/// `toolUseResult.answers` 逐题与预设答案严格一致后才返回 true。
///
/// 锁定口径（预设多选排序集合先例同 `batch_review_matches_answers`）：
/// - 只处理预设单选/多选：任一题带自由文本（trim 后非空）→ false；
/// - 多选原生值按 `", "`（逗号+空格）切分后与预设标签做排序后集合全等（顺序不敏感）；
///   错分隔符（如仅逗号）、空 token、首尾空白 token 一律 false；
/// - 标签含逗号或首尾空白、题干为空/重复、索引越界/重复、answers 缺失/多余键 → false；
/// - 不做 trim/大小写折叠：键与值均逐字比较（错分隔符产生的 token 含逗号即被拒）。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn claude_native_receipt_answers_match(
    closed: &ClaudeClosedQuestionCall,
    expected_native_id: &str,
    questions: &[Question],
    answers: &[BatchAnswer],
) -> bool {
    if closed.id != expected_native_id
        || expected_native_id.is_empty()
        || expected_native_id != expected_native_id.trim()
        || closed.questions.as_slice() != questions
        || questions.is_empty()
        || questions.len() != answers.len()
    {
        return false;
    }
    let Some(map) = &closed.answers else {
        return false;
    };
    if map.len() != questions.len() {
        return false;
    }
    let mut stems = std::collections::HashSet::new();
    for question in questions {
        if question.question.is_empty() || !stems.insert(question.question.as_str()) {
            return false;
        }
    }
    for (question, answer) in questions.iter().zip(answers.iter()) {
        if answer
            .free_text
            .as_ref()
            .is_some_and(|text| !text.trim().is_empty())
        {
            return false;
        }
        let expected: Vec<String> = if question.multi_select {
            if answer.selected_index.is_some() || answer.selected_indices.is_empty() {
                return false;
            }
            let mut seen = std::collections::HashSet::new();
            let mut labels = Vec::new();
            for &index in &answer.selected_indices {
                if !seen.insert(index) {
                    return false;
                }
                let Some(option) = question.options.get(index) else {
                    return false;
                };
                labels.push(option.label.clone());
            }
            labels
        } else {
            if !answer.selected_indices.is_empty() {
                return false;
            }
            let Some(index) = answer.selected_index else {
                return false;
            };
            let Some(option) = question.options.get(index) else {
                return false;
            };
            vec![option.label.clone()]
        };
        if expected
            .iter()
            .any(|label| label.is_empty() || label.contains(',') || label.trim() != label.as_str())
        {
            return false;
        }
        let Some(raw) = map.get(&question.question) else {
            return false;
        };
        if raw.is_empty() {
            return false;
        }
        let mut actual: Vec<String> = raw.split(", ").map(str::to_owned).collect();
        if actual
            .iter()
            .any(|token| token.is_empty() || token.trim() != token.as_str() || token.contains(','))
        {
            return false;
        }
        let mut expected = expected;
        actual.sort();
        expected.sort();
        if actual != expected {
            return false;
        }
    }
    true
}

pub(super) fn claude_native_pending_from_lines(
    lines: &[String],
    sid: &str,
) -> Option<ClaudePendingQuestion> {
    let mut pending: Option<ClaudePendingQuestion> = None;
    let mut ids = std::collections::HashSet::new();
    for line in lines.iter().filter(|line| !line.trim().is_empty()) {
        let row: Value = serde_json::from_str(line).ok()?;
        let kind = row.get("type")?.as_str()?;
        if row.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if row
            .get("sessionId")
            .and_then(Value::as_str)
            .is_some_and(|s| s != sid)
        {
            return None;
        }
        if kind != "user" && kind != "assistant" {
            continue;
        }
        if row.get("sessionId").and_then(Value::as_str) != Some(sid)
            || row.pointer("/message/role").and_then(Value::as_str) != Some(kind)
        {
            return None;
        }
        let content = row.pointer("/message/content")?;
        if kind == "user" {
            if !row.get("isMeta").and_then(Value::as_bool).unwrap_or(false)
                && content.as_str().is_some_and(|text| !text.trim().is_empty())
            {
                pending = None;
            }
            for block in content.as_array().into_iter().flatten() {
                match block.get("type").and_then(Value::as_str)? {
                    "tool_result" => {
                        let id = block.get("tool_use_id")?.as_str()?;
                        if pending.as_ref().is_some_and(|value| value.id == id) {
                            pending = None;
                        }
                    }
                    "text"
                        if row.get("isMeta").and_then(Value::as_bool) != Some(true)
                            && block
                                .get("text")?
                                .as_str()
                                .is_some_and(|text| !text.trim().is_empty()) =>
                    {
                        pending = None;
                    }
                    _ => {}
                }
            }
            continue;
        }
        for block in content.as_array().into_iter().flatten() {
            if block.get("type").and_then(Value::as_str) != Some("tool_use")
                || block.get("name").and_then(Value::as_str) != Some("AskUserQuestion")
            {
                continue;
            }
            let id = block.get("id")?.as_str()?.trim();
            if id.is_empty() || !ids.insert(id.to_owned()) || pending.is_some() {
                return None;
            }
            let timestamp_ms = super::iso_to_ms(row.get("timestamp")?.as_str()?)?;
            let questions = parse_questions(&block.get("input")?.to_string())?;
            pending = Some(ClaudePendingQuestion {
                id: id.to_owned(),
                timestamp_ms,
                questions,
                #[cfg(target_os = "macos")]
                retired: Default::default(),
            });
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(current) = pending.as_mut() {
        // 读到新调用时上一卷必须已按原生顺序结束，否则解析已拒绝。
        ids.remove(&current.id);
        current.retired = ids;
    }
    pending
}

#[cfg(target_os = "macos")]
fn is_session_uuid(sid: &str) -> bool {
    sid.len() == 36
        && sid.bytes().enumerate().all(|(i, value)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                value == b'-'
            } else {
                value.is_ascii_hexdigit()
            }
        })
}

/// 定位同会话主转写路径（有界目录枚举 + 唯一普通文件；多份/非普通文件 → None）。
#[cfg(target_os = "macos")]
fn find_session_transcript(home: &std::path::Path, sid: &str) -> Option<std::path::PathBuf> {
    let projects = home.join(".claude").join("projects");
    let entries = std::fs::read_dir(&projects).ok()?;
    let mut transcript = None;
    for (index, entry) in entries.enumerate() {
        if index >= 1024 {
            return None;
        }
        let entry = entry.ok()?;
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let candidate = entry.path().join(format!("{sid}.jsonl"));
        match std::fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.is_file() && transcript.is_none() => transcript = Some(candidate),
            // 同名多份或非普通文件 → 位置不可信，不读。
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    transcript
}

/// 重开后的分界证据。仅用于隔离旧卷，不参与答案成功验证。
#[cfg(target_os = "macos")]
pub(crate) struct Replacement {
    pub current: ClaudePendingQuestion,
    pub interrupted_at: i64,
    pub interrupted: Vec<(String, Vec<Question>)>,
}

/// 完整主转写中，旧卷必须全部有配对的成功结果或宿主明确的会话中断。
/// 当前卷必须在中断之后新建。普通错误、截断、同编号重用都不能解除阻断。
#[cfg(target_os = "macos")]
fn replacement_from_lines(
    lines: &[String],
    sid: &str,
    closed: &[ClaudeClosedQuestionCall],
) -> Option<Replacement> {
    let current = claude_native_pending_from_lines(lines, sid)?;
    let mut retired = current.retired.clone();
    for call in closed {
        retired.remove(&call.id);
    }
    let mut calls = std::collections::HashMap::new();
    let mut seen = std::collections::HashSet::new();
    let mut interrupted_at = None;
    let mut interrupted = Vec::new();
    let mut new_call_seen = false;
    for line in lines.iter().filter(|line| !line.trim().is_empty()) {
        let row: Value = serde_json::from_str(line).ok()?;
        if row["isSidechain"] == true {
            continue;
        }
        let Some(blocks) = row.pointer("/message/content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            if block["type"] == "tool_use" && block["name"] == "AskUserQuestion" {
                let id = block["id"].as_str()?;
                if id.trim() != id || new_call_seen {
                    return None;
                }
                if id == current.id {
                    new_call_seen = true;
                    if !retired.is_empty() {
                        return None;
                    }
                }
                if retired.contains(id) {
                    let source = row["uuid"].as_str()?;
                    let questions = parse_questions(&block["input"].to_string())?;
                    calls.insert(id.to_owned(), (source.to_owned(), questions));
                }
            }
            if block["type"] != "tool_result" {
                continue;
            }
            let id = block["tool_use_id"].as_str()?;
            if !seen.insert(id.to_owned()) && calls.contains_key(id) {
                return None;
            }
            if !retired.contains(id) {
                continue;
            }
            let (source, questions) = calls.remove(id)?;
            if source.is_empty() || row["type"]!="user" || blocks.len()!=1
                || row["toolDenialKind"]!="interrupted" || row["sourceToolAssistantUUID"]!=source
                || block["is_error"]!=true || block["content"]!=row["toolUseResult"]
                || !block["content"].as_str()?.starts_with("[Tool call interrupted: the session ended before this call's result was recorded,") {
                return None;
            }
            let at = super::iso_to_ms(row["timestamp"].as_str()?)?;
            if at >= current.timestamp_ms {
                return None;
            }
            interrupted.push((id.to_owned(), questions));
            interrupted_at = Some(at);
            retired.remove(id);
        }
    }
    Some(Replacement {
        current,
        interrupted_at: interrupted_at?,
        interrupted,
    })
}

#[cfg(target_os = "macos")]
pub(super) fn closed_calls_for_session(
    sid: &str,
) -> (Vec<ClaudeClosedQuestionCall>, Option<Replacement>) {
    use crate::monitor::jsonl::read_recent_lines_with_budget_under as read_under;
    let load = || {
        if !is_session_uuid(sid) {
            return None;
        }
        let home = super::native_home()?;
        let path = find_session_transcript(&home, sid)?;
        read_under(&home, &path, 4096, 4 * 1024 * 1024).ok()
    };
    let Some((lines, truncated)) = load() else {
        return (Vec::new(), None);
    };
    let closed = claude_closed_calls_from_lines(&lines, sid);
    let replacement = if truncated {
        None
    } else {
        replacement_from_lines(&lines, sid, &closed)
    };
    (closed, replacement)
}

/// **mark 来源的写前原生绑定**（1B fix6 · 任务 1 扩展，2026-12-11 实机驱动）。
///
/// Hook(mark) 通道的实例 id 是 DAO 随机 UUID，不带原生 `tool_use.id`，因此
/// `native_armed` 的 `source == "scan"` 前置会把这条最常用的路径排除在
/// 「同目标 + 可靠离场 + 严格原生回执」门禁之外（2026-12-11 专用卷实测：
/// 答案已送达、终端与原生都确认，网页仍报 `verify_timeout`）。
///
/// 本函数在**写前**用同会话主转写做一次**可独立验证**的绑定：
/// - 题面必须与本次请求**逐题全等**（`parse_questions` 同一形态，不接受近似）；
/// - 该调用必须是**唯一**的未闭合 `AskUserQuestion`（`claude_native_pending_from_lines`
///   已在解析层拒绝多义：第二个待答调用或重复 id 一律 `None`）；
/// - 返回 `Some("claude:tool_use:<id>")`，与 scan 来源产出的实例 id **同形态**，
///   因此回执侧的 `claude_trusted_native_id` / 严格匹配无需任何改动即可复用。
///
/// 读失败/截断/身份不符/题面不等 → `None`（调用方保持旧的 mark 只读语义）。
/// **不做时间近似、不按题干相似度猜配**。
#[cfg(target_os = "macos")]
pub(super) fn native_pending_binding_for_mark(
    sid: &str,
    questions: &[crate::inject::question::Question],
) -> Option<String> {
    use crate::monitor::jsonl::read_recent_lines_with_budget_under as read_under;

    if questions.is_empty() || !is_session_uuid(sid) {
        return None;
    }
    let home = super::native_home()?;
    let path = find_session_transcript(&home, sid)?;
    let (lines, _) = read_under(&home, &path, 4096, 4 * 1024 * 1024).ok()?;
    let pending = claude_native_pending_from_lines(&lines, sid)?;
    // 题面必须逐题全等（同序、同选项、同 multiSelect）。
    if pending.questions.as_slice() != questions {
        return None;
    }
    Some(format!("claude:tool_use:{}", pending.id))
}

/// 1B 原生回执专用**快照读**：先固定起始文件长度（无跟链开句柄的 metadata），
/// 只读尾部 4MiB 窗内、快照长度以内的字节（`take` 硬上限——并发 append 的字节
/// 不在快照内、不会被读入）；返回最近 4096 行（丢截断残行）。读失败 → None。
#[cfg(target_os = "macos")]
fn snapshot_transcript_lines(
    home: &std::path::Path,
    path: &std::path::Path,
) -> Option<Vec<String>> {
    use std::io::{Read, Seek, SeekFrom};
    const MAX_BYTES: u64 = 4 * 1024 * 1024;
    const MAX_LINES: usize = 4096;
    let mut file = crate::monitor::jsonl::open_nofollow_under(home, path).ok()?;
    let snapshot_len = file.metadata().ok()?.len();
    let start = snapshot_len.saturating_sub(MAX_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.by_ref()
        .take(snapshot_len - start)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > snapshot_len - start {
        return None;
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = text
        .lines()
        .map(|l| l.trim_end_matches(['\n', '\r']).to_string())
        .collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let line_start = lines.len().saturating_sub(MAX_LINES);
    Some(lines[line_start..].to_vec())
}

/// 从已取快照的行集验证原生回执（纯函数 + 截止复核）：**取信前**再次核对同一
/// 绝对 deadline——读/解析期间已过期（含读后过期）一律 false，绝不产出 Verified。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn claude_native_receipt_match_from_lines(
    lines: &[String],
    sid: &str,
    instance_id: &str,
    questions: &[Question],
    answers: &[BatchAnswer],
    deadline: std::time::Instant,
) -> bool {
    if std::time::Instant::now() >= deadline {
        return false;
    }
    let Some(native_id) = claude_trusted_native_id(instance_id) else {
        return false;
    };
    let matched = claude_closed_calls_from_lines(lines, sid)
        .iter()
        .any(|closed| claude_native_receipt_answers_match(closed, native_id, questions, answers));
    // 最终采信前再核 deadline：解析/比对本身耗时也可能越过截止，过期恒 false。
    matched && std::time::Instant::now() < deadline
}

/// 1B 原生回执生产入口（有界快照读 + 同一绝对 deadline 前后双检）。
/// 读不明/超时/超窗一律 false（本次不得进入 Verified）。
#[cfg(target_os = "macos")]
pub(super) fn native_receipt_match_for_session(
    sid: &str,
    instance_id: &str,
    questions: &[Question],
    answers: &[BatchAnswer],
    deadline: std::time::Instant,
) -> bool {
    if std::time::Instant::now() >= deadline || !is_session_uuid(sid) {
        return false;
    }
    let Some(home) = super::native_home() else {
        return false;
    };
    let Some(path) = find_session_transcript(&home, sid) else {
        return false;
    };
    // 目录定位后再核 deadline：定位本身耗时也计入同一绝对截止，过期不进入快照读。
    if std::time::Instant::now() >= deadline {
        return false;
    }
    let Some(lines) = snapshot_transcript_lines(&home, &path) else {
        return false;
    };
    claude_native_receipt_match_from_lines(
        lines.as_slice(),
        sid,
        instance_id,
        questions,
        answers,
        deadline,
    )
}

#[cfg(target_os = "macos")]
pub(super) fn live_pending(sid: &str, pid: u32) -> Option<ClaudePendingQuestion> {
    use crate::monitor::jsonl::read_recent_lines_with_budget_under as read_under;
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    if !is_session_uuid(sid) {
        return None;
    }
    let home = super::native_home()?;
    let root = home.join(".claude");
    let native_pid = Pid::from_u32(pid);
    let mut processes = System::new();
    processes.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[native_pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    let process = processes.process(native_pid)?;
    let started = i64::try_from(process.start_time())
        .ok()?
        .checked_mul(1000)?;
    let metadata_path = root.join("sessions").join(format!("{pid}.json"));
    let read_metadata = || {
        let (lines, truncated) = read_under(&home, &metadata_path, 64, 64 * 1024).ok()?;
        if truncated {
            return None;
        }
        serde_json::from_str::<Value>(&lines.join("\n")).ok()
    };
    let metadata = read_metadata()?;
    if metadata.get("pid")?.as_u64()? != u64::from(pid)
        || metadata.get("sessionId")?.as_str()? != sid
        || metadata.get("kind")?.as_str()? != "interactive"
        || metadata.get("status")?.as_str()? != "waiting"
        || metadata.get("startedAt")?.as_i64()?.abs_diff(started) > 2_000
    {
        return None;
    }
    let projects = root.join("projects");
    let mut transcript = None;
    for dir in std::fs::read_dir(projects).ok()?.take(1025).enumerate() {
        let (index, dir) = dir;
        if index == 1024 {
            return None;
        }
        let dir = dir.ok()?;
        if !dir.file_type().ok()?.is_dir() {
            continue;
        }
        let candidate = dir.path().join(format!("{sid}.jsonl"));
        match std::fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.is_file() && transcript.is_none() => transcript = Some(candidate),
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    // 有界尾读只会裁掉前缀。要求当前调用和之后的生命周期完整可解析，
    // 并和原生 waiting 的时间对位。若窗口里没有这个调用则保持只读。
    let (lines, _) = read_under(&home, &transcript?, 4096, 4 * 1024 * 1024).ok()?;
    let pending = claude_native_pending_from_lines(&lines, sid)?;
    let waiting_at = metadata.get("statusUpdatedAt")?.as_i64()?;
    if pending.timestamp_ms < started || waiting_at.abs_diff(pending.timestamp_ms) > 2_000 {
        return None;
    }
    let metadata_after = read_metadata()?;
    for key in ["pid", "sessionId", "startedAt", "status", "statusUpdatedAt"] {
        if metadata.get(key) != metadata_after.get(key) {
            return None;
        }
    }
    Some(pending)
}
