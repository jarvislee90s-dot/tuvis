//! Antigravity 落盘步骤的共同契约。只认每个会话的主 transcript，
//! 复制的 full、chunks、命令汇总和二进制元数据均不能形成第二份调用。
use crate::monitor::hook_listener::{antigravity_form, session_id_allowed};
use crate::session::ProcessForm;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Path, PathBuf};

pub const LOG: &str = ".system_generated/logs/transcript.jsonl";

/// 既要核对具体会话，也要核对根的声明。路径正确并不能覆盖内容中的身份冲突。
pub(crate) fn matches_root(row: &Value, root_id: &str, form: ProcessForm) -> bool {
    [
        "conversation_id",
        "conversationId",
        "origin_conversation_id",
        "originConversationId",
        "session_id",
        "sessionId",
        "root_conversation_id",
        "rootConversationId",
        "parent_conversation_id",
        "parentConversationId",
    ]
    .iter()
    .filter_map(|field| row.get(*field))
    .all(|value| {
        value.is_null()
            || value
                .as_str()
                .is_some_and(|id| id.is_empty() || id == root_id)
    }) && text(row, "execution_form").is_none_or(|value| match form {
        ProcessForm::App => matches!(value, "app" | "antigravity"),
        ProcessForm::Cli => matches!(value, "cli" | "antigravity-cli"),
    }) && text(row, "app_data_dir")
        .and_then(crate::monitor::hook_listener::antigravity_form)
        .is_none_or(|value| {
            value
                == if form == ProcessForm::App {
                    "app"
                } else {
                    "cli"
                }
        })
}

/// 仅接受原生目录树中的普通文件。会话地址不能引入其他目录或绝对路径。
pub fn file(root: &Path, id: &str) -> io::Result<Option<PathBuf>> {
    if !session_id_allowed(id) {
        return Ok(None);
    }
    let mut path = root.to_path_buf();
    for component in [
        "",
        "brain",
        id,
        ".system_generated",
        "logs",
        "transcript.jsonl",
    ] {
        if !component.is_empty() {
            path.push(component);
        }
        let meta = match path.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Ok(None);
            }
        }
        if component == "transcript.jsonl" {
            return Ok(meta.is_file().then_some(path));
        }
        if !meta.is_dir() {
            return Ok(None);
        }
    }
    Ok(None)
}

/// 计量不受看板的 24h 窗口限制。只枚举一层会话目录，绝不递归遍历产物和日志副本。
pub fn files(root: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let brain = root.join("brain");
    for dir in [root, brain.as_path()] {
        match dir.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Ok(Vec::new()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        }
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(brain)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if let Some(path) = file(root, &id)? {
            out.push((id, path));
        }
    }
    out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

pub fn timestamp_ms(v: &Value) -> Option<i64> {
    let ms = if let Some(s) = v.as_str() {
        chrono::DateTime::parse_from_rfc3339(s)
            .ok()?
            .timestamp_millis()
    } else {
        let n = v.as_i64()?;
        if n < 10_000_000_000 {
            n.checked_mul(1000)?
        } else {
            n
        }
    };
    (ms > 0 && chrono::DateTime::from_timestamp_millis(ms).is_some()).then_some(ms)
}

/// 同一原生消息的修订可以更换步骤号。详情与看板按相同的逻辑顺序和替换规则读取。
pub(crate) struct MessageIndex<T> {
    steps: std::collections::BTreeMap<u64, (Option<String>, T)>,
    by_id: std::collections::HashMap<String, u64>,
}
impl<T> MessageIndex<T> {
    pub(crate) fn new() -> Self {
        Self {
            steps: Default::default(),
            by_id: Default::default(),
        }
    }
    pub(crate) fn insert(&mut self, index: u64, row: &Value, value: T, limit: usize) -> bool {
        if let Some((Some(old), _)) = self.steps.remove(&index) {
            self.by_id.remove(&old);
        }
        let id = text(row, "message_id")
            .or_else(|| text(row, "messageId"))
            .map(str::to_owned);
        if let Some(key) = &id {
            if let Some(prior) = self.by_id.insert(key.clone(), index) {
                self.steps.remove(&prior);
            }
        }
        self.steps.insert(index, (id, value));
        if self.steps.len() <= limit {
            return false;
        }
        if let Some((_, (Some(old), _))) = self.steps.pop_first() {
            self.by_id.remove(&old);
        }
        true
    }
    pub(crate) fn into_values(self) -> impl DoubleEndedIterator<Item = T> {
        self.steps.into_values().map(|(_, value)| value)
    }
}

/// 只提取用户可见的文本块。隐藏思考、工具参数、工具输出不进入正文摘要。
pub(crate) fn visible_text(row: &Value) -> Option<String> {
    if row.get("thought").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let value = row.get("content")?;
    let content = if let Some(parts) = value.as_array() {
        parts
            .iter()
            .filter(|part| {
                matches!(
                    part.get("type").and_then(Value::as_str),
                    Some("text") | None
                )
            })
            .filter(|part| part.get("thought").and_then(Value::as_bool) != Some(true))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        value.as_str()?.to_owned()
    };
    (!content.trim().is_empty()).then_some(content)
}

pub fn completed(v: &Value) -> bool {
    v.get("status").and_then(Value::as_str).is_some_and(|s| {
        matches!(
            s.to_ascii_uppercase().as_str(),
            "DONE" | "COMPLETED" | "SUCCESS" | "CORTEX_STEP_STATUS_DONE"
        )
    })
}

pub fn step_type(v: &Value) -> &str {
    let raw = v.get("type").and_then(Value::as_str).unwrap_or("");
    raw.strip_prefix("CORTEX_STEP_TYPE_").unwrap_or(raw)
}

#[derive(Clone, Debug)]
pub struct ModelStep {
    pub call_key: String,
    pub native_key: Option<String>,
    pub legacy_key: String,
    pub replay_key: Option<String>,
    pub conversation_id: String,
    pub model: String,
    pub created_at_ms: i64,
    pub form: Option<ProcessForm>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub thinking_tokens: Option<i64>,
    pub response_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
}

pub fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn counter(v: &Value, key: &str) -> Option<Option<i64>> {
    match v.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(n) => n.as_i64().filter(|n| *n >= 0).map(Some),
    }
}

/// 回放键不含执行端、文件位置或 Token 数。原始模型请求号优先，
/// 缺失时以原会话、步骤编号和原始创建时刻定址。仅有相同用量不能证明重复。
pub fn model_step(v: &Value, conversation_id: &str) -> Option<ModelStep> {
    if !completed(v) || !matches!(step_type(v), "PLANNER_RESPONSE" | "CHECKPOINT") {
        return None;
    }
    let cid = text(v, "origin_conversation_id")
        .or_else(|| text(v, "conversation_id"))
        .or_else(|| text(v, "conversationId"))
        .unwrap_or(conversation_id);
    if !session_id_allowed(cid) {
        return None;
    }
    let model = text(v, "model").or_else(|| text(v, "modelName"))?;
    let created_at_ms = timestamp_ms(v.get("created_at").or_else(|| v.get("createdAt"))?)?;
    let native_key = text(v, "model_call_id")
        .or_else(|| text(v, "request_id"))
        .or_else(|| text(v, "call_id"))
        .map(|id| {
            digest(
                serde_json::json!(["antigravity-call-v1", cid, id])
                    .to_string()
                    .as_bytes(),
            )
        });
    // 即使本次拿到了原生 ID，也要能认回升级前只按步骤入账的同一调用。
    let step_key = v.get("step_index").and_then(Value::as_u64).map(|index| {
        digest(
            serde_json::json!(["antigravity-step-v1", cid, index, created_at_ms])
                .to_string()
                .as_bytes(),
        )
    });
    let call_key = native_key.as_ref().or(step_key.as_ref())?.clone();
    let form = match text(v, "execution_form")
        .or_else(|| text(v, "app_data_dir").and_then(antigravity_form))
    {
        Some("app" | "antigravity") => Some(ProcessForm::App),
        Some("cli" | "antigravity-cli") => Some(ProcessForm::Cli),
        _ => None,
    };
    let input_tokens = counter(v, "input_tokens")??;
    let output_tokens = counter(v, "output_tokens")??;
    let cache_read_tokens = counter(v, "cache_read_tokens")?;
    let cache_write_tokens = counter(v, "cache_write_tokens")?;
    let thinking_tokens = counter(v, "thinking_tokens")?;
    let response_tokens = counter(v, "response_tokens")?;
    let total_tokens = counter(v, "total_tokens")?;
    let reported = input_tokens.checked_add(output_tokens)?;
    let measured = reported
        .checked_add(cache_read_tokens.unwrap_or(0))?
        .checked_add(cache_write_tokens.unwrap_or(0))?;
    // P0 的 total 不含另列缓存。冲突记录不截零、不拿分项重造总输出。
    if measured == 0
        || total_tokens.is_some_and(|t| t != reported)
        || thinking_tokens
            .unwrap_or(0)
            .checked_add(response_tokens.unwrap_or(0))?
            > output_tokens
    {
        return None;
    }
    Some(ModelStep {
        legacy_key: step_key.unwrap_or_else(|| call_key.clone()),
        replay_key: None,
        call_key,
        native_key,
        conversation_id: cid.to_owned(),
        model: model.to_owned(),
        created_at_ms,
        form,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        thinking_tokens,
        response_tokens,
        total_tokens,
    })
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 同一时刻的同内容重试按各自原始步骤编号出现的次序区分。压缩后的编号可能变化，
/// 因此编号只用于当前文件内部区分重试，不把它当作跨文件的永久身份。
/// 跨轮只续存当前秒的短摘要和序号，正文不进入水位或账本。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct CallSequence {
    timestamp: i64,
    groups: std::collections::BTreeMap<String, Vec<u64>>,
}

impl CallSequence {
    pub fn identify(&mut self, v: &Value, step: &mut ModelStep) {
        let Some(index) = v.get("step_index").and_then(Value::as_u64) else {
            return;
        };
        if self.timestamp != step.created_at_ms {
            self.timestamp = step.created_at_ms;
            self.groups.clear();
        }
        let content = v.get("content").and_then(Value::as_str).unwrap_or_default();
        let tools: Vec<_> = v
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| text(t, "id"))
            .collect();
        let signature = digest(
            serde_json::json!([
                "agy-occurrence-v1",
                step.conversation_id,
                step.created_at_ms,
                step_type(v),
                step.model,
                step.input_tokens,
                step.output_tokens,
                digest(content.as_bytes()),
                tools,
            ])
            .to_string()
            .as_bytes(),
        );
        // 保护异常单秒无限记录。溢出部分保留原始身份，不靠截断后的序号合并。
        if self.groups.len() >= 256 && !self.groups.contains_key(&signature) {
            return;
        }
        let indices = self.groups.entry(signature.clone()).or_default();
        let ordinal = match indices.iter().position(|old| *old == index) {
            Some(position) => position,
            None if indices.len() < 256 => {
                indices.push(index);
                indices.len() - 1
            }
            None => return,
        };
        let replay = format!("{signature}-{ordinal}");
        // 原生 ID 的命名空间包含原始会话。不同 ID 永不按内容合并，补 ID 时仅用次键认回旧记录。
        if step.native_key.is_none() {
            step.call_key.clone_from(&replay);
        }
        step.replay_key = Some(replay);
    }
}

/// 0 物理根，1 同轮两根冲突，2 原始执行端，3 原始执行端冲突。
/// 已见调用晚到另一根的弱副本不改归属。明确的迟到证据可以纠偏，绝不重复入账。
pub fn reconcile_owner(old: &str, old_strength: u8, new: &str, new_strength: u8) -> (String, u8) {
    if old_strength == 3
        || new_strength == 3
        || (old_strength == 2 && new_strength == 2 && old != new)
    {
        return ("antigravity-unknown".to_string(), 3);
    }
    if old_strength < 2 && new_strength == 2 {
        (new.to_owned(), 2)
    } else {
        (old.to_owned(), old_strength)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agy_p3_distinct_retry_replay_and_incomplete_records() {
        let mut v = json!({"type":"PLANNER_RESPONSE","status":"DONE","model":"gemini-4-neon-high",
            "step_index":1, "created_at":"2026-12-15T14:19:30Z","input_tokens":13749,"output_tokens":263,
            "cache_read_tokens":9059,"thinking_tokens":196,"total_tokens":14012});
        let step = model_step(&v, "sid").unwrap();
        assert_eq!(step.cache_write_tokens, None);
        v["execution_form"] = json!("cli");
        assert_eq!(step.call_key, model_step(&v, "sid").unwrap().call_key);
        v["step_index"] = json!(2);
        assert_ne!(step.call_key, model_step(&v, "sid").unwrap().call_key);
        for (key, value) in [
            ("input_tokens", json!(-1)),
            ("total_tokens", json!(23071)),
            ("thinking_tokens", json!(264)),
            ("type", json!("TOOL_RESULT")),
            ("status", json!("CANCELED")),
            ("status", json!("RUNNING")),
            ("created_at", json!("unknown")),
        ] {
            let mut invalid = v.clone();
            invalid[key] = value;
            assert!(model_step(&invalid, "sid").is_none(), "{key}");
        }
    }
}
