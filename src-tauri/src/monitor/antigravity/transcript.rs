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

/// 只认正式用户步骤。归一化保留完整原始行，展示和核对各自在归并后读取这份投影。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UserProjection {
    Plain(String),
    Wrapped(String),
    Ambiguous,
    NotUser,
}

const REQUEST: &str = "<USER_REQUEST>";
const END_REQUEST: &str = "</USER_REQUEST>";
const METADATA: &str = "<ADDITIONAL_METADATA>";
const END_METADATA: &str = "</ADDITIONAL_METADATA>";
const SETTINGS: &str = "<USER_SETTINGS_CHANGE>";
const END_SETTINGS: &str = "</USER_SETTINGS_CHANGE>";

/// 标签名要完整匹配，允许结尾的 > 残缺，但不把同前缀的自写 XML 当作系统段。
fn system_tag(s: &str) -> bool {
    [METADATA, END_METADATA, SETTINGS, END_SETTINGS]
        .iter()
        .any(|tag| {
            let name = tag.trim_end_matches('>');
            s.match_indices(name).any(|(offset, _)| {
                s[offset + name.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || matches!(c, '>' | '/' | '<'))
            })
        })
}

fn reserved_tag(s: &str) -> bool {
    s.contains(REQUEST) || s.contains(END_REQUEST) || system_tag(s)
}

/// 只去掉边界的一条结构换行，不对用户内容 trim 或转换行尾。
fn unwrap_request(content: &str) -> Option<&str> {
    let rest = content.strip_prefix(REQUEST)?;
    let newline = if rest.starts_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    // 从尾侧确定候选边界，再排除正文里围栏之外的重复请求。
    let (request, tail) = rest.strip_prefix(newline)?.rsplit_once(END_REQUEST)?;
    let body = request.strip_suffix(newline)?;
    // 开头是 LF 而末尾是 CRLF 时，无法确认 CR 是否属于用户文本。
    if newline == "\n" && body.ends_with('\r') {
        return None;
    }
    let tail = tail.strip_prefix(newline)?.strip_prefix(METADATA)?;
    let (metadata, tail) = tail.split_once(END_METADATA)?;
    if has_unfenced_tag(body, reserved_tag) || reserved_tag(metadata) {
        return None;
    }
    let tail = tail.strip_suffix(newline).unwrap_or(tail);
    if !tail.is_empty() {
        let settings = tail
            .strip_prefix(newline)?
            .strip_prefix(SETTINGS)?
            .strip_suffix(END_SETTINGS)?;
        if reserved_tag(settings) {
            return None;
        }
    }
    Some(body)
}

/// 只把完整闭合的 Markdown 围栏视为用户示例。未闭合的围栏不能掩盖后续系统字段。
fn has_unfenced_tag(content: &str, marker: fn(&str) -> bool) -> bool {
    if !marker(content) {
        return false;
    }
    let mut fence: Option<&str> = None;
    let mut pending = false;
    for line in content.lines().map(str::trim_start) {
        if let Some(open) = fence {
            let delimiter = open.as_bytes()[0] as char;
            if line
                .strip_prefix(open)
                .is_some_and(|rest| rest.trim_start_matches(delimiter).trim().is_empty())
            {
                fence = None;
                pending = false;
            } else {
                pending |= marker(line);
            }
        } else if marker(line) {
            return true;
        } else if line.starts_with("```") || line.starts_with("~~~") {
            let delimiter = line.as_bytes()[0] as char;
            fence = Some(&line[..line.len() - line.trim_start_matches(delimiter).len()]);
        }
    }
    pending
}

pub(crate) fn project_user_input(row: &Value) -> UserProjection {
    use UserProjection::*;
    if !(matches!(step_type(row), "USER_INPUT" | "USER_MESSAGE")
        || (step_type(row) == "MESSAGE" && text(row, "role") == Some("user")))
        || row.get("thought").and_then(Value::as_bool) == Some(true)
    {
        return NotUser;
    }
    let explicit = row.get("source").and_then(Value::as_str) == Some("USER_EXPLICIT");
    if (row.get("source").is_some() && !explicit)
        || row.get("role").is_some_and(|v| v.as_str() != Some("user"))
    {
        return Ambiguous;
    }
    let Some(content) = text_blocks(row) else {
        return Ambiguous;
    };
    // 有确凿来源和完整外壳时才能拆包，不能拼接多个块造出边界。
    if explicit && row.get("content").is_some_and(Value::is_string) {
        if let Some(body) = unwrap_request(&content) {
            return Wrapped(body.to_owned());
        }
    }
    if has_unfenced_tag(&content, system_tag) {
        return Ambiguous;
    }
    // 无系统尾段的单个同名标签是用户原文。重复、嵌套或残缺时不能自动核对。
    let Some(request) = content.trim_start().strip_prefix(REQUEST) else {
        return Plain(content);
    };
    match request.split_once(END_REQUEST) {
        Some((body, rest)) if !reserved_tag(body) && !reserved_tag(rest) => Plain(content),
        _ => Ambiguous,
    }
}

/// 只提取用户可见的文本块。隐藏思考、工具参数、工具输出不进入正文摘要。
fn text_blocks(row: &Value) -> Option<String> {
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
    (!content.is_empty()).then_some(content)
}

pub(crate) fn visible_text(row: &Value) -> Option<String> {
    match project_user_input(row) {
        UserProjection::Plain(body) | UserProjection::Wrapped(body) => Some(body),
        UserProjection::Ambiguous => None,
        UserProjection::NotUser => text_blocks(row).filter(|s| !s.trim().is_empty()),
    }
}

pub fn completed(v: &Value) -> bool {
    v.get("status").and_then(Value::as_str).is_some_and(|s| {
        matches!(
            s.to_ascii_uppercase().as_str(),
            "DONE" | "COMPLETED" | "SUCCESS" | "CORTEX_STEP_STATUS_DONE"
        )
    })
}

/// JSONL 规范化范围（WP3 Task 09）：根与形态由调用方已核实，纯解析不依赖磁盘。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RecordScope<'a> {
    pub root: &'a str,
    pub form: ProcessForm,
}

#[derive(Clone, Debug)]
pub(crate) struct ScanLimits {
    pub max_bytes: u64,
    pub max_lines: usize,
    pub max_line_bytes: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_bytes: 8 * 1024 * 1024,
            max_lines: 32768,
            max_line_bytes: 512 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Changed 为契约保留变体（读中变化由 receipt 层三态表达）
pub(crate) enum RecordError {
    Changed,
    BindingConflict,
    InvalidRow,
    RevisionConflict,
    BudgetExceeded,
}

/// 一条逻辑步骤（同 message_id 修订合并后的最新版本；first_start/first_end 为首次出现区间，绝对偏移）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LogicalStep {
    pub key: String,
    pub index: u64,
    pub first_start: u64,
    pub first_end: u64,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NormalizedRecord {
    pub complete_end: u64,
    pub partial_tail: bool,
    pub steps: Vec<LogicalStep>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)] // index/row_offset 供正文与水位测试及未来展示使用
pub(crate) struct CompletedInput<'a> {
    pub index: u64,
    pub row_offset: u64,
    pub content: Option<String>,
    pub _marker: std::marker::PhantomData<&'a ()>,
}

/// 同一份 JSONL 纯解析与逻辑归并（正文与水位共用）：只消费完整行（含 CRLF），
/// 尾部半行记 partial_tail 不报错；同 message_id 换号/重复只成一条逻辑步骤；
/// 异 id 抢同 index、message_id/messageId 别名不一致 -> RevisionConflict；
/// 显式根/形态冲突 -> BindingConflict；完整坏行 -> InvalidRow；超预算 -> BudgetExceeded。
pub(crate) fn normalize_jsonl(
    bytes: &[u8],
    base: u64,
    scope: RecordScope<'_>,
    limits: ScanLimits,
) -> Result<NormalizedRecord, RecordError> {
    if bytes.len() as u64 > limits.max_bytes {
        return Err(RecordError::BudgetExceeded);
    }
    let (complete, partial_tail) = match bytes.iter().rposition(|b| *b == b'\n') {
        Some(i) => (&bytes[..=i], !bytes[i + 1..].is_empty()),
        None => (&bytes[..0], !bytes.is_empty()),
    };
    let complete_end = base + complete.len() as u64;
    let mut steps: Vec<LogicalStep> = Vec::new();
    let mut by_key: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    // 索引历史归属永不删除：A@1 换号到 A@2 后，B 再占用 @1 仍是冲突（I1）。
    let mut index_history: std::collections::HashMap<u64, String> =
        std::collections::HashMap::new();
    let mut pos = 0usize;
    let mut line_no = 0usize;
    for chunk in complete.split_inclusive(|b| *b == b'\n') {
        line_no += 1;
        if line_no > limits.max_lines || chunk.len() > limits.max_line_bytes {
            return Err(RecordError::BudgetExceeded);
        }
        let line_start = pos;
        pos += chunk.len();
        let raw = chunk.strip_suffix(b"\n").unwrap_or(chunk);
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        if raw.is_empty() {
            continue;
        }
        let v: Value = serde_json::from_slice(raw).map_err(|_| RecordError::InvalidRow)?;
        if !v.is_object() {
            return Err(RecordError::InvalidRow);
        }
        if !matches_root(&v, scope.root, scope.form) {
            return Err(RecordError::BindingConflict);
        }
        let Some(index) = v.get("step_index").and_then(Value::as_u64) else {
            // 无索引行：正式用户行缺索引是坏行；已知声明/内部类型校验归属后跳过。
            if matches!(step_type(&v), "USER_INPUT" | "USER_MESSAGE") {
                return Err(RecordError::InvalidRow);
            }
            continue;
        };
        let snake = text(&v, "message_id");
        let camel = text(&v, "messageId");
        if matches!((snake, camel), (Some(a), Some(b)) if a != b) {
            return Err(RecordError::RevisionConflict);
        }
        // 原生 ID 与索引身份分开命名空间，避免 `idx:N` 与原生字符串 ID 碰撞（I1）。
        let key = match snake.or(camel) {
            Some(id) => format!("msg:{id}"),
            None => format!("idx:{index}"),
        };
        if let Some(owner) = index_history.get(&index) {
            if *owner != key {
                return Err(RecordError::RevisionConflict);
            }
        }
        if let Some(&si) = by_key.get(&key) {
            // 无 ID 行同索引不同内容属于无法判明的修订，按冲突处理（不静默覆盖）。
            if key.starts_with("idx:") && steps[si].value != v {
                return Err(RecordError::RevisionConflict);
            }
            // 同 ID 被异类型行覆盖且涉及正式用户步时不能静默改写逻辑步归属。
            if step_type(&steps[si].value) != step_type(&v)
                && (step_type(&steps[si].value) == "USER_INPUT" || step_type(&v) == "USER_INPUT")
            {
                return Err(RecordError::RevisionConflict);
            }
            steps[si].index = index;
            steps[si].value = v;
            index_history.insert(index, key.clone());
        } else {
            let si = steps.len();
            steps.push(LogicalStep {
                key: key.clone(),
                index,
                first_start: base + line_start as u64,
                first_end: base + pos as u64,
                value: v,
            });
            by_key.insert(key.clone(), si);
            index_history.insert(index, key);
        }
    }
    Ok(NormalizedRecord {
        complete_end,
        partial_tail,
        steps,
    })
}

/// 基线之后首次出现的已完成用户输入（按逻辑步骤首次出现区间判定水位成员）。
pub(crate) fn new_completed_inputs(
    record: &NormalizedRecord,
    baseline_end: u64,
) -> Result<Vec<CompletedInput<'_>>, RecordError> {
    let mut out = Vec::new();
    for step in &record.steps {
        if step.first_start < baseline_end {
            continue;
        }
        if step_type(&step.value) != "USER_INPUT" {
            continue;
        }
        if !completed(&step.value) {
            continue;
        }
        // 多块间的展示换行是本地插入的，不能证明用户输入过相同字节。
        if step
            .value
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|parts| parts.len() != 1)
        {
            return Err(RecordError::InvalidRow);
        }
        // 只要水位后还有一条无法判明的输入，就不能把另一条同文认成唯一候选。
        let content = match project_user_input(&step.value) {
            UserProjection::Plain(body) | UserProjection::Wrapped(body) => body,
            UserProjection::Ambiguous | UserProjection::NotUser => {
                return Err(RecordError::InvalidRow)
            }
        };
        out.push(CompletedInput {
            index: step.index,
            row_offset: step.first_start,
            content: Some(content),
            _marker: std::marker::PhantomData,
        });
    }
    Ok(out)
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
pub(crate) fn malformed_user_rows() -> Vec<(&'static str, Value)> {
    use serde_json::json;
    let meta = concat!(
        "<ADDITIONAL_METADATA>\n<image path=\"/demo/hidden.png\">\n</ADDITIONAL_METADATA>\n",
        "<USER_SETTINGS_CHANGE>hidden-setting</USER_SETTINGS_CHANGE>"
    );
    let request = "<USER_REQUEST>\nhi\n</USER_REQUEST>";
    [
        ("bom", json!(format!("\u{feff}{request}\n{meta}"))),
        ("two broken tags", json!(format!("<USER_REQUEST\nhi\n</USER_REQUEST\n{meta}"))),
        ("missing request", json!(format!("hi\n{meta}"))),
        ("broken metadata", json!("hi\n</USER_REQUEST>\n<ADDITIONAL_METADATA\n<image path=\"/demo/hidden.png\">\n</ADDITIONAL_METADATA>")),
        ("settings only", json!("hi\n<USER_SETTINGS_CHANGE>hidden-setting</USER_SETTINGS_CHANGE>")),
        ("separate blocks", json!([{"type":"text","text":"hi"}, {"type":"text","text":meta}])),
        ("mixed separators", json!(format!("<USER_REQUEST>\nhi\r\n</USER_REQUEST>\n{meta}"))),
        ("unclosed fence", json!(format!("hi\n```xml\n{meta}"))),
        ("metadata after fence", json!(format!("hi\n```txt\nhello\n```\n{meta}"))),
    ].into_iter().map(|(case, content)| (case, json!({
        "step_index":2,"message_id":"same","type":"USER_INPUT","source":"USER_EXPLICIT",
        "status":"DONE","content":content
    }))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agy_r6_t09_02_literal_xml_malformed_tail_is_never_a_candidate() {
        let mut failures = Vec::new();
        for (case, row) in malformed_user_rows() {
            let bytes = format!("{row}\n");
            let scope = RecordScope {
                root: "r",
                form: ProcessForm::Cli,
            };
            let rec = normalize_jsonl(bytes.as_bytes(), 0, scope, ScanLimits::default()).unwrap();
            let visible = visible_text(&row);
            let eligible = new_completed_inputs(&rec, 0).is_ok();
            if visible.is_some()
                || eligible
                || project_user_input(&row) != UserProjection::Ambiguous
            {
                failures.push((case, visible, eligible));
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[test]
    fn agy_r6_t09_02_literal_xml_preserves_fenced_examples() {
        let sample = "<USER_REQUEST>\nhi\n</USER_REQUEST>\n<ADDITIONAL_METADATA>example</ADDITIONAL_METADATA>";
        for text in [
            format!("demo\n```xml\n{sample}\n```"),
            format!("demo\n~~~~xml\n{sample}\n~~~~\n尾部"),
        ] {
            let row = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":text});
            assert_eq!(
                project_user_input(&row),
                UserProjection::Plain(text.clone())
            );
            let wrapped = format!("<USER_REQUEST>\n{text}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>hidden</ADDITIONAL_METADATA>");
            let row = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":wrapped});
            assert_eq!(project_user_input(&row), UserProjection::Wrapped(text));
        }
    }

    #[test]
    fn agy_r6_t09_02_literal_xml() {
        let row = |s: &str| json!({"step_index":1,"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","content":s});
        let plain = [
            "  hello 😀\n\n  ",
            "  \n\n  ",
            "<USER_REQUEST>\n自写\n</USER_REQUEST>",
            "<ADDITIONAL_METADATA_EXAMPLE>示例</ADDITIONAL_METADATA_EXAMPLE>",
            "示例\n```xml\n<USER_REQUEST>\nhi\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>\n```",
        ];
        for s in plain {
            assert_eq!(visible_text(&row(s)).as_deref(), Some(s));
        }
        let body = "  😀\n\n```xml\n<tag>\n```\n ";
        for newline in ["\n", "\r\n"] {
            let wrapped = format!("<USER_REQUEST>{newline}{body}{newline}</USER_REQUEST>{newline}<ADDITIONAL_METADATA>meta</ADDITIONAL_METADATA>");
            assert_eq!(visible_text(&row(&wrapped)).as_deref(), Some(body));
        }
    }

    #[test]
    fn agy_r6_t09_02_literal_xml_ambiguous() {
        let row = |s: &str| json!({"step_index":1,"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","content":s});
        let valid =
            "<USER_REQUEST>\nhi\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>";
        for s in [
            format!("{valid}\n{valid}"),
            "<USER_REQUEST>\na\n</USER_REQUEST>\n<USER_REQUEST>\nb\n</USER_REQUEST>".into(),
            "<USER_REQUEST>\nhi\n</USER_REQUEST>\n<USER_SETTINGS_CHANGE>hidden</USER_SETTINGS_CHANGE>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>".into(),
            format!("{valid}\n<USER_SETTINGS_CHANGE>hidden"),
            format!("{valid}\n<ADDITIONAL_METADATA>hidden</ADDITIONAL_METADATA>"),
            format!("{valid}\n<UNEXPECTED>hidden</UNEXPECTED>"),
            format!("<USER_REQUEST>\n{valid}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>hidden</ADDITIONAL_METADATA>"),
            "<USER_REQUEST>\nhi\n<ADDITIONAL_METADATA>hidden</ADDITIONAL_METADATA>".into(),
        ] {
            let v = row(&s);
            let raw = format!("{v}\n");
            let scope = RecordScope { root: "root", form: ProcessForm::Cli };
            let rec = normalize_jsonl(raw.as_bytes(), 23, scope, ScanLimits::default()).unwrap();
            assert_eq!(rec.complete_end, 23 + raw.len() as u64);
            assert_eq!(rec.steps[0].value, v);
            assert_eq!(visible_text(&v), None);
            assert!(new_completed_inputs(&rec, 23).is_err());
        }
    }

    #[test]
    fn agy_r6_t09_02_literal_xml_partial_request_and_structured_text() {
        let row = |content: Value| {
            json!({
                "type":"USER_INPUT", "source":"USER_EXPLICIT", "status":"DONE",
                "step_index":0, "content":content
            })
        };
        for raw in [
            "hi\n</USER_REQUEST>\n<ADDITIONAL_METADATA>hidden</ADDITIONAL_METADATA>",
            "<USER_REQUEST\nhi\n</USER_REQUEST>\n<ADDITIONAL_METADATA>hidden</ADDITIONAL_METADATA>",
        ] {
            assert_eq!(
                project_user_input(&row(json!(raw))),
                UserProjection::Ambiguous
            );
        }
        let parts = row(json!([{"type":"text","text":"first"}, {"type":"text","text":"second"}]));
        assert_eq!(visible_text(&parts).as_deref(), Some("first\nsecond"));
        let raw = format!("{parts}\n");
        let rec = normalize_jsonl(
            raw.as_bytes(),
            0,
            RecordScope {
                root: "root",
                form: ProcessForm::Cli,
            },
            ScanLimits::default(),
        )
        .unwrap();
        assert!(
            new_completed_inputs(&rec, 0).is_err(),
            "展示拼接的换行不能用于自动匹配"
        );
    }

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

#[cfg(test)]
#[path = "transcript/tests_r4_wp3.rs"]
mod tests_r4_wp3;
