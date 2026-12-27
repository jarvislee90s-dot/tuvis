//! 看板只读当前根的正文尾部和原生步骤状态。即使关闭用量采集也可独立工作。
//! 步骤状态枚举、时间与工具标识的对应依据见功能证据矩阵 S05–S09、B16。
use super::{
    discovery::TranscriptDigest,
    transcript::{self, text},
    wire::Message,
};
use crate::session::ProcessForm;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::Duration,
};

const HEAD: u64 = 128 * 1024;
const TAIL: u64 = 512 * 1024;
const PREVIEW_CHARS: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Step {
    /// 原生库刚刚核对的当前状态。普通消息修订与旧状态行不能替代它。
    pub native: bool,
    pub user_input: bool,
    pub idx: u64,
    pub ts: i64,
    pub state: State,
    pub call_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Waiting,
    Approval,
    Question,
    Plan,
    Interrupted,
    Cancelled,
    Error,
    Running,
    Done,
    Unknown,
}

impl State {
    pub(crate) fn reason(self) -> Option<&'static str> {
        Some(match self {
            Self::Waiting => "waiting_for_user",
            Self::Approval => "tool_confirmation_pending",
            Self::Question => "question_pending",
            Self::Plan => "plan_reviewing",
            Self::Interrupted => "stop_interrupted",
            Self::Cancelled => "stop_cancelled",
            Self::Error => "stop_error",
            _ => return None,
        })
    }
    pub(crate) fn pending(self) -> bool {
        matches!(
            self,
            Self::Waiting | Self::Approval | Self::Question | Self::Plan
        )
    }
}

/// 只接受结构化枚举。普通工具执行、生成计划文件和长时间静默本身都不说明等待批准。
pub(crate) fn classify(status: &str, kind: &str, tool: Option<&str>) -> State {
    let status = status.trim().to_ascii_uppercase();
    let status = ["CORTEX_STEP_STATUS_", "CASCADE_RUN_STATUS_", "RUN_STATE_"]
        .iter()
        .find_map(|p| status.strip_prefix(p))
        .unwrap_or(&status);
    let kind = kind.trim().trim_start_matches("CORTEX_STEP_TYPE_");
    let asking = matches!(kind, "138" | "ASK_QUESTION") || tool == Some("ask_question");
    match status {
        "9" | "WAITING" | "WAITING_FOR_USER" | "NEEDS_INPUT" | "AWAITING_USER_INPUT" => {
            if asking {
                State::Question
            } else if matches!(kind, "PLAN_REVIEW" | "REVIEW_PLAN")
                || tool == Some("request_plan_review")
            {
                State::Plan
            } else if matches!(
                kind,
                "21" | "RUN_COMMAND" | "5" | "CODE_ACTION" | "38" | "MCP_TOOL"
            ) || tool.is_some()
            {
                State::Approval
            } else {
                State::Waiting
            }
        }
        "AWAITING_APPROVAL" | "WAITING_FOR_APPROVAL" | "PENDING_APPROVAL" | "REQUIRES_APPROVAL" => {
            State::Approval
        }
        "WAITING_FOR_ANSWER" | "AWAITING_ANSWER" => State::Question,
        "WAITING_FOR_PLAN_REVIEW" | "PLAN_REVIEW" => State::Plan,
        "6" | "CANCELED" | "CANCELLED" | "USER_CANCELED" | "USER_CANCELLED" | "ABORTED" => {
            State::Cancelled
        }
        "7" | "ERROR" | "FAILED" => State::Error,
        "12" | "INTERRUPTED" | "BLOCKED" => State::Interrupted,
        "2" | "RUNNING" if asking => State::Question,
        "2" | "8" | "RUNNING" | "GENERATING" | "WORKING" | "TOOL_USE" => State::Running,
        "3" | "DONE" | "COMPLETED" | "SUCCESS" => State::Done,
        _ => State::Unknown,
    }
}

fn object_id(id: &str) -> Option<String> {
    (!id.is_empty() && id.len() <= 256 && id.chars().all(|c| !c.is_control() && !c.is_whitespace()))
        .then(|| id.to_owned())
}

fn row_step(row: &Value) -> Option<Step> {
    let idx = row.get("step_index")?.as_u64()?;
    let ts =
        transcript::timestamp_ms(row.get("created_at").or_else(|| row.get("createdAt"))?)? / 1000;
    let call = row.get("tool_call").or_else(|| row.get("toolCall"));
    let status = text(row, "status")?;
    let state = classify(
        status,
        transcript::step_type(row),
        call.and_then(|v| text(v, "name")),
    );
    let call_id = call
        .and_then(|v| text(v, "id"))
        .or_else(|| text(row, "tool_call_id"))
        .and_then(object_id);
    Some(Step {
        native: false,
        user_input: matches!(transcript::step_type(row), "USER_INPUT" | "USER_MESSAGE")
            || (transcript::step_type(row) == "MESSAGE" && text(row, "role") == Some("user")),
        idx,
        ts,
        state,
        call_id,
    })
}

/// 同一文件的身份、标题和最后可见消息共用一次内容缓存。只认完整行，末尾半行等下轮。
pub(crate) fn digest(
    home: &Path,
    path: &Path,
    root: &str,
    form: ProcessForm,
) -> Option<TranscriptDigest> {
    let mut handle = crate::monitor::jsonl::open_nofollow_under(home, path).ok()?;
    let size = handle.metadata().ok()?.len();
    let mut first = Vec::new();
    (&mut handle)
        .take(if size <= TAIL { size } else { HEAD })
        .read_to_end(&mut first)
        .ok()?;
    if !first.contains(&b'\n') {
        return None;
    }
    let mut result = TranscriptDigest::default();
    for line in first.split_inclusive(|b| *b == b'\n').take(5) {
        if !line.ends_with(b"\n") {
            break;
        }
        let Ok(row) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if !transcript::matches_root(&row, root, form) {
            return None;
        }
        result.cwd = result.cwd.or_else(|| text(&row, "cwd").map(str::to_owned));
        result.title = result
            .title
            .or_else(|| text(&row, "title").map(str::to_owned));
        if row.get("step_index").is_some() {
            break;
        }
    }
    let tail = if size > TAIL {
        let mut tail = Vec::new();
        handle.seek(SeekFrom::Start(size - TAIL - 1)).ok()?;
        handle.take(TAIL + 1).read_to_end(&mut tail).ok()?;
        let start = tail.iter().position(|b| *b == b'\n')? + 1;
        tail.drain(..start);
        tail
    } else {
        first
    };
    let mut messages = transcript::MessageIndex::new();
    let end = tail.iter().rposition(|b| *b == b'\n')?;
    for line in tail[..end].split(|b| *b == b'\n') {
        let Ok(row) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if !transcript::matches_root(&row, root, form) {
            continue;
        }
        let Some(idx) = row.get("step_index").and_then(Value::as_u64) else {
            continue;
        };
        if row.get("thought").and_then(Value::as_bool) == Some(true)
            || matches!(
                transcript::step_type(&row),
                "SYSTEM_MESSAGE" | "EPHEMERAL_MESSAGE" | "THINKING" | "THOUGHT"
            )
        {
            continue;
        }
        if let Some(step) = row_step(&row) {
            if step.user_input
                && transcript::completed(&row)
                && result.last_user.is_none_or(|(prior, _)| idx >= prior)
            {
                result.last_user = Some((idx, step.ts));
            }
            if result.step.as_ref().is_none_or(|prior| idx >= prior.idx) {
                result.step = Some(step);
            }
        }
        if !transcript::completed(&row) {
            continue;
        }
        let role = match transcript::step_type(&row) {
            "USER_INPUT" | "USER_MESSAGE" => "user",
            "PLANNER_RESPONSE" | "ASSISTANT_MESSAGE" => "assistant",
            "MESSAGE" => match text(&row, "role") {
                Some("assistant") => "assistant",
                Some("user") => "user",
                _ => continue,
            },
            _ => continue,
        };
        // 不可展示的修订也要覆盖同一消息的旧版本。归并完成后再找最后一条可见消息。
        let preview = transcript::visible_text(&row).map(|body| (role, body));
        messages.insert(idx, &row, preview, 4096);
    }
    if let Some((role, body)) = messages.into_values().flatten().next_back() {
        let compact = body.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut chars = compact.chars();
        let mut message: String = chars.by_ref().take(PREVIEW_CHARS).collect();
        if chars.next().is_some() {
            message.push('…')
        }
        result.message = Some((role.to_owned(), message));
    }
    Some(result)
}

fn sql_value(v: rusqlite::types::ValueRef<'_>) -> Option<String> {
    match v {
        rusqlite::types::ValueRef::Integer(n) => Some(n.to_string()),
        rusqlite::types::ValueRef::Text(b) if b.len() < 128 => {
            std::str::from_utf8(b).ok().map(str::to_owned)
        }
        _ => None,
    }
}

fn db_step(idx: u64, status: &str, kind: &str, meta: &[u8], root: &str) -> Option<Step> {
    let metadata = Message::parse(meta)?;
    if let Some(origin) = metadata.sub(20) {
        if let Some(bytes) = origin.bytes(4) {
            if !bytes.is_empty() && bytes != root.as_bytes() {
                return None;
            }
        }
    }
    let created = metadata.millis(1)? / 1000;
    let tool = metadata.sub(4);
    let tool_name = tool
        .as_ref()
        .and_then(|m| m.bytes(2))
        .and_then(|v| std::str::from_utf8(v).ok());
    let call_id = tool
        .as_ref()
        .and_then(|m| m.bytes(1))
        .and_then(|v| std::str::from_utf8(v).ok())
        .and_then(object_id);
    let state = classify(status, kind, tool_name);
    let ts = if state.pending() || state == State::Running {
        created
    } else {
        metadata
            .millis(8)
            .map(|ms| ms / 1000)
            .unwrap_or(created)
            .max(created)
    };
    Some(Step {
        native: true,
        user_input: matches!(kind, "14" | "USER_INPUT" | "CORTEX_STEP_TYPE_USER_INPUT"),
        idx,
        state,
        ts,
        call_id,
    })
}

fn open_steps(root_dir: &Path, root: &str) -> Option<Connection> {
    if !crate::monitor::hook_listener::session_id_allowed(root) {
        return None;
    }
    // 只归一化受信根（macOS 的 /tmp 是 /private/tmp 的入口）。会话目录
    // 与数据库本身仍不得为链接，SQLite 继续用 NOFOLLOW 打开。
    if !root_dir.symlink_metadata().ok()?.is_dir()
        || !root_dir.parent()?.symlink_metadata().ok()?.is_dir()
    {
        return None;
    }
    let dir = root_dir.canonicalize().ok()?.join("conversations");
    let path = dir.join(format!("{root}.db"));
    if !dir.symlink_metadata().ok()?.is_dir() || !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .ok()?;
    conn.busy_timeout(Duration::ZERO).ok()?;
    Some(conn)
}

/// 决定需要正在执行的同一步。看板可回看早先待办，这里不跳过后续步骤或回退历史。
#[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
pub(crate) fn active_read_step(
    root_dir: &Path,
    root: &str,
    input: (u64, i64),
) -> Result<Step, &'static str> {
    const MISSING: &str = "approval_step_missing";
    let conn = open_steps(root_dir, root).ok_or(MISSING)?;
    let mut stmt = conn
        .prepare(
            "SELECT idx,step_type,status,CASE WHEN length(metadata)<=65536 THEN metadata END
        FROM steps ORDER BY idx DESC LIMIT 16",
        )
        .map_err(|_| MISSING)?;
    let mut rows = stmt.query([]).map_err(|_| MISSING)?;
    let mut active = None;
    while let Some(row) = rows.next().map_err(|_| MISSING)? {
        let parse = || {
            let kind = sql_value(row.get_ref(1).ok()?)?;
            let idx = u64::try_from(row.get::<_, i64>(0).ok()?).ok()?;
            let status = sql_value(row.get_ref(2).ok()?)?;
            let bytes = row.get_ref(3).ok()?.as_blob().ok()?;
            let metadata = Message::parse(bytes)?;
            if metadata.has(20) {
                let origin = metadata.sub(20)?;
                if origin.has(4) && ![b"".as_slice(), root.as_bytes()].contains(&origin.bytes(4)?) {
                    return None;
                }
            }
            let step = db_step(idx, &status, &kind, bytes, root)?;
            // 工具身份取自独立名称。数字步骤码只作排异，不凭假定编号授予读取资格。
            let kind = kind.strip_prefix("CORTEX_STEP_TYPE_").unwrap_or(&kind);
            let compatible = kind == "READ_FILE"
                || kind
                    .parse::<u32>()
                    .is_ok_and(|n| !matches!(n, 0 | 5 | 14 | 21 | 38 | 90 | 101 | 138));
            let read = compatible
                && metadata.sub(4).and_then(|tool| tool.bytes(2)) == Some(b"read_file".as_slice());
            Some((step, read))
        };
        let (step, read) = parse().ok_or(MISSING)?;
        if step.user_input {
            if step.state != State::Done || (step.idx, step.ts) != input {
                return Err("approval_turn_changed");
            }
            return active.ok_or(MISSING);
        }
        if active.is_none() {
            if step.state != State::Running {
                return Err("approval_step_ended");
            }
            if !read
                || step.call_id.is_none()
                || step.idx <= input.0
                || step.ts < input.1
                || step.ts > chrono::Utc::now().timestamp()
            {
                return Err(MISSING);
            }
            active = Some(step);
        } else if step.idx <= input.0 || step.state != State::Done || step.call_id.is_some() {
            return Err("approval_turn_changed");
        }
    }
    Err(MISSING)
}

/// 当前步骤在 transcript 完整落盘前可能已经进入等待。按已绑定根直达单会话库，
/// 查询最近 16 步，到最近一次用户输入为止。绝不解析参数、错误正文或工具返回。
pub(crate) fn latest_step(root_dir: &Path, root: &str, start: i64, now: i64) -> Option<Step> {
    latest_step_for_root(root_dir, root, start, now, false)
}

pub(crate) fn latest_step_for_root(
    root_dir: &Path,
    root: &str,
    start: i64,
    now: i64,
    live_view: bool,
) -> Option<Step> {
    let conn = open_steps(root_dir, root)?;
    let mut stmt = conn
        .prepare(
            "SELECT idx,step_type,status,CASE WHEN length(metadata)<=65536 THEN metadata END
        FROM steps ORDER BY idx DESC LIMIT 16",
        )
        .ok()?;
    let mut rows = stmt.query([]).ok()?;
    let mut latest = None;
    while let Some(row) = rows.next().ok()? {
        let kind = sql_value(row.get_ref(1).ok()?)?;
        if matches!(
            kind.as_str(),
            "90" | "101" | "SYSTEM_MESSAGE" | "EPHEMERAL_MESSAGE"
        ) {
            continue;
        }
        let idx = u64::try_from(row.get::<_, i64>(0).ok()?).ok()?;
        let status = sql_value(row.get_ref(2).ok()?)?;
        let step = db_step(
            idx,
            &status,
            &kind,
            row.get_ref(3).ok()?.as_blob().ok()?,
            root,
        )?;
        if step.ts < start
            || step.ts > now
            || (!live_view && !super::discovery::in_board_window(step.ts, now))
        {
            break;
        }
        if step.state.pending() {
            return Some(step);
        }
        if latest.is_none() {
            latest = Some(step)
        }
        if matches!(
            kind.as_str(),
            "14" | "USER_INPUT" | "CORTEX_STEP_TYPE_USER_INPUT"
        ) {
            break;
        }
    }
    latest
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn meta(ts: u8) -> Vec<u8> {
        vec![10, 2, 8, ts]
    }

    #[test]
    fn agy_r6_t09_02_literal_xml_revision_hides_stale_preview() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("transcript.jsonl");
        let earlier =
            json!({"step_index":0,"type":"PLANNER_RESPONSE","status":"DONE","content":"safe"});
        let old = json!({"step_index":1,"message_id":"same","type":"USER_INPUT",
            "status":"DONE","content":"stale <image path=\"/demo/stale.png\">"});
        let system = json!({"step_index":2,"message_id":"same","type":"USER_INPUT",
            "source":"SYSTEM","status":"DONE","content":"hidden"});
        for (case, new) in
            std::iter::once(("system", system)).chain(transcript::malformed_user_rows())
        {
            fs::write(&path, format!("{old}\n{new}\n")).unwrap();
            let read = || {
                digest(home.path(), &path, "r", ProcessForm::App)
                    .unwrap()
                    .message
            };
            assert_eq!(read(), None, "{case}");
            fs::write(&path, format!("{earlier}\n{old}\n{new}\n")).unwrap();
            assert_eq!(read(), Some(("assistant".into(), "safe".into())), "{case}");
        }
    }

    #[test]
    fn agy_p2_native_waiting_beats_running_and_resolves_with_the_step() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".gemini/antigravity");
        fs::create_dir_all(root.join("conversations")).unwrap();
        let conn = Connection::open(root.join("conversations/r.db")).unwrap();
        conn.execute_batch("CREATE TABLE steps(idx INTEGER PRIMARY KEY,step_type INTEGER,status INTEGER,metadata BLOB);").unwrap();
        let mut record = meta(110);
        record.extend_from_slice(&[34, 6, 10, 4, b'i', b'd', b'-', b'1']);
        conn.execute("INSERT INTO steps VALUES (8,21,9,?1)", [&record])
            .unwrap();
        let latest = || latest_step(&root, "r", 100, 120);
        let first = latest().unwrap();
        assert_eq!(first.state, State::Approval);
        assert_eq!(first.call_id.as_deref(), Some("id-1"));
        assert_eq!(latest_step(&root, "r", 111, 125), None, "旧代不可认领");
        assert_eq!(latest_step(&root, "r", 50, 109), None, "未来记录不提前投影");
        conn.execute("UPDATE steps SET step_type=138,status=2", [])
            .unwrap();
        assert_eq!(latest().unwrap().state, State::Question);
        conn.execute("UPDATE steps SET status=3", []).unwrap();
        assert_eq!(latest().unwrap().state, State::Done);
        for (code, state) in [
            (6, State::Cancelled),
            (7, State::Error),
            (12, State::Interrupted),
            (9, State::Question),
        ] {
            conn.execute("UPDATE steps SET status=?1", [code]).unwrap();
            assert_eq!(latest().unwrap().state, state);
        }
        conn.execute("INSERT INTO steps VALUES(9,14,3,?1)", [meta(115)])
            .unwrap();
        assert_eq!(latest().unwrap().state, State::Done, "不得回放旧轮的等待");
        conn.execute(
            "INSERT INTO steps VALUES(10,21,9,?1)",
            [vec![10u8, 2, 8, 118, 162, 1, 3, 34, 1, b'z']],
        )
        .unwrap();
        assert_eq!(latest(), None, "其他根会话的步骤不得移入本卡");
        assert_eq!(latest_step(&root, "missing", 100, 120), None);
        assert!(!root.join("conversations/missing.db").exists());
    }

    #[test]
    fn agy_p2_preview_uses_logical_message_order_and_excludes_system_or_thought_steps() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("transcript.jsonl");
        let body:String=[
            json!({"step_index":1,"type":"USER_INPUT","status":"DONE","message_id":"a","content":"old","created_at":101}),
            json!({"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","message_id":"b","content":"latest","created_at":102}),
            json!({"step_index":1,"type":"USER_INPUT","status":"DONE","message_id":"a","content":"old edited","created_at":104}),
            json!({"step_index":3,"type":"SYSTEM_MESSAGE","status":"DONE","content":"secret","created_at":106}),
            json!({"step_index":4,"type":"PLANNER_RESPONSE","status":"DONE","thought":true,"content":"private","created_at":107})
        ].into_iter().map(|row|format!("{row}\n")).collect();
        fs::write(&path, body).unwrap();
        let result = digest(home.path(), &path, "r", ProcessForm::App).unwrap();
        assert_eq!(result.message.unwrap().1, "latest");
        assert_eq!(result.step.unwrap().idx, 2);
    }

    #[test]
    fn agy_p2_board_preview_is_the_last_visible_complete_message() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        let read = || digest(tmp.path(), &path, "r", ProcessForm::App);
        let mut body = String::new();
        for row in [
            json!({"conversationId":"r","title":"Coding","cwd":"/demo"}),
            json!({"step_index":1,"type":"USER_INPUT","status":"DONE","content":"first"}),
            json!({"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","content":[
              {"type":"thinking","text":"secret"},{"thought":true,"text":"private"},{"type":"text","text":"  这里\n 是回答 "}] }),
            json!({"step_index":3,"type":"TOOL_CALL","status":"DONE","content":"hidden"}),
            json!({"step_index":4,"type":"USER_INPUT","conversationId":"foreign","status":"DONE","content":"foreign"}),
        ] {
            body.push_str(&format!("{row}\n"));
        }
        fs::write(&path, format!("{body}{{\"step_index\":5")).unwrap();
        let meta = read().unwrap();
        assert_eq!(meta.title.as_deref(), Some("Coding"));
        assert_eq!(
            meta.message,
            Some(("assistant".into(), "这里 是回答".into()))
        );
        let long = "兔".repeat(600);
        let row = json!({"step_index":5,"type":"USER_INPUT","status":"DONE","content":long});
        fs::write(&path, format!("{body}{row}\n")).unwrap();
        let (role, user) = read().unwrap().message.unwrap();
        assert_eq!(role, "user");
        assert_eq!(user.chars().count(), 501);
        assert!(user.ends_with('…'));
        fs::write(&path, format!("{{\"conversationId\":\"other\"}}\n{body}")).unwrap();
        assert!(read().is_none());
        let wide = "a".repeat(TAIL as usize + 15);
        fs::write(&path, format!("{body}{wide}\n{row}\n")).unwrap();
        assert_eq!(read().unwrap().message.unwrap().1, user);
    }
}
