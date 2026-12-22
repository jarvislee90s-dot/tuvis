//! P4a 只读正文。在调用方确认原实例后只读该根的主 transcript，
//! 不读取登录材料、运行服务、切换窗口，或从其他形态借用同 ID 历史。
use super::{MessagesPage, SessionMessage};
use crate::monitor::antigravity::transcript::{
    completed, file, matches_root, step_type, text, timestamp_ms,
};
use crate::remote::files::{self, EntryMerger, FileEntry};
use crate::session::ProcessForm;
use serde_json::{json, Value};
use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
};

const BYTE_LIMIT: u64 = 8 * 1024 * 1024;
const STEP_LIMIT: usize = 4096;
const HEADER_LIMIT: u64 = 128 * 1024;

/// 只展示工具名称及其文件引用，不能把命令、环境、完整工具输入或响应附在摘要上。
fn tool_message(tool: &Value, ts: Option<i64>) -> Option<SessionMessage> {
    let function = tool.get("function").unwrap_or(tool);
    let name = text(function, "name").filter(|s| s.len() <= 160 && !s.contains(['\n', '\r']))?;
    let raw = function.get("args").or_else(|| function.get("arguments"));
    let decoded = raw
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let arguments = decoded.as_ref().or(raw);
    let mut paths = Vec::new();
    if let Some(args) = arguments {
        for key in [
            "path",
            "file_path",
            "filePath",
            "file",
            "AbsolutePath",
            "TargetFile",
            "artifact_path",
        ] {
            if let Some(path) = text(args, key).filter(|p| {
                files::is_path_candidate(p)
                    && !p.contains(['?', '#', '@'])
                    && !p.starts_with("//")
                    && !p.to_ascii_lowercase().contains("%3a%2f")
            }) {
                paths.push(json!({"file_path": path}));
            }
        }
    }
    Some(SessionMessage::tool_call(
        name,
        ts,
        Some(name.to_string()),
        (!paths.is_empty()).then(|| json!({"files": paths}).to_string()),
    ))
}

fn messages(v: &Value) -> Vec<SessionMessage> {
    let ts = v
        .get("created_at")
        .or_else(|| v.get("createdAt"))
        .and_then(timestamp_ms);
    let mut result = Vec::new();
    let kind = match step_type(v) {
        "USER_INPUT" | "USER_MESSAGE" => "user",
        "PLANNER_RESPONSE" | "ASSISTANT_MESSAGE" => "assistant",
        "MESSAGE" => match text(v, "role") {
            Some("user") => "user",
            Some("assistant") => "assistant",
            _ => return result,
        },
        "TOOL_CALL" => {
            if let Some(m) = tool_message(v.get("tool_call").unwrap_or(v), ts) {
                result.push(m);
            }
            return result;
        }
        _ => return result,
    };
    if let Some(content) = crate::monitor::antigravity::transcript::visible_text(v) {
        result.push(SessionMessage::text(kind, content, ts));
    }
    if kind == "assistant" {
        for call in v
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(msg) = tool_message(call, ts) {
                result.push(msg);
            }
        }
    }
    result
}

pub(crate) struct Recorded {
    pub page: MessagesPage,
    pub files: Vec<FileEntry>,
}

/// 文件尾取有界快照。只消费完整行，按原始消息标识或步骤位置替换同一条的后续版本。
#[cfg(test)]
fn read(
    home: &Path,
    root_id: &str,
    cwd: &str,
    limit: usize,
    before: usize,
) -> Result<Recorded, &'static str> {
    read_form(home, root_id, Some(cwd), limit, before, ProcessForm::App)
}

// 归档不查询实时文件列表，也不解析会话正文中的本机预览目标。
pub(crate) fn read_form(
    home: &Path,
    root_id: &str,
    cwd: Option<&str>,
    limit: usize,
    before: usize,
    form: ProcessForm,
) -> Result<Recorded, &'static str> {
    let root = home.join(match form {
        ProcessForm::App => ".gemini/antigravity",
        ProcessForm::Cli => ".gemini/antigravity-cli",
    });
    let path = file(&root, root_id).ok().flatten().ok_or("no_transcript")?;
    let mut handle =
        crate::monitor::jsonl::open_nofollow_under(home, &path).map_err(|_| "no_transcript")?;
    let size = handle.metadata().map_err(|_| "no_transcript")?.len();
    let start = size.saturating_sub(BYTE_LIMIT);
    if start > 0 {
        // 尾窗可能完全不含文件级声明。用同一文件句柄核对开头，避免把另一会话
        // 的无标识后续步骤显示给当前卡片。
        let mut header = Vec::new();
        (&mut handle)
            .take(HEADER_LIMIT)
            .read_to_end(&mut header)
            .map_err(|_| "no_transcript")?;
        let end = header
            .iter()
            .rposition(|b| *b == b'\n')
            .ok_or("ambiguous_instance")?;
        for line in header[..end]
            .split(|b| *b == b'\n')
            .filter(|s| !s.is_empty())
        {
            let Ok(value) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if !matches_root(&value, root_id, form) {
                return Err("ambiguous_instance");
            }
            if value.get("step_index").is_some() {
                break;
            }
        }
    }
    handle
        .seek(SeekFrom::Start(start))
        .map_err(|_| "no_transcript")?;
    let mut data = Vec::new();
    handle
        .take(size - start)
        .read_to_end(&mut data)
        .map_err(|_| "no_transcript")?;
    let full_end = data
        .iter()
        .rposition(|b| *b == b'\n')
        .ok_or("no_completed_steps")?;
    let mut lines = data[..full_end].split(|b| *b == b'\n');
    if start > 0 {
        lines.next();
    }
    let mut steps = crate::monitor::antigravity::transcript::MessageIndex::new();
    let mut truncated = start > 0;
    let mut first = start == 0;
    for line in lines {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let file_declaration = first || v.get("step_index").is_none();
        first = false;
        if !matches_root(&v, root_id, form) {
            if file_declaration || cwd.is_none() {
                return Err("ambiguous_instance");
            }
            continue;
        }
        if !completed(&v) || v.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(index) = v.get("step_index").and_then(Value::as_u64) else {
            continue;
        };
        let projected = messages(&v);
        if projected.is_empty() {
            continue;
        }
        truncated |= steps.insert(index, &v, projected, STEP_LIMIT);
    }
    let mut msgs: Vec<_> = steps.into_values().flatten().collect();
    if msgs.is_empty() {
        return Err("no_completed_steps");
    }
    let end = msgs.len().saturating_sub(before);
    let begin = end.saturating_sub(limit.clamp(1, 1000));
    msgs.truncate(end);
    let mut msgs = msgs.split_off(begin);
    for (i, m) in msgs.iter_mut().enumerate() {
        m.seq = (begin + i) as i64;
    }
    let page = MessagesPage {
        messages: msgs,
        truncated: truncated || begin > 0,
        cwd: None,
        older_before: (begin > 0).then_some((before + end - begin) as i64),
        dsh_model_summary: None,
        codex_saved_source: None,
        pending_cards: Vec::new(),
    };
    let Some(cwd) = cwd else {
        return Ok(Recorded {
            page,
            files: Vec::new(),
        });
    };
    let msgs = &page.messages;
    let mut merger = EntryMerger::new(cfg!(windows));
    merger.absorb_messages(msgs);
    let mut artifacts = files::extract_artifact_candidates(msgs);
    // 产物仅从当前会话目录直达。预览仍走既有 /file 与内容隔离，不传本地文件内容。
    for name in ["implementation_plan.md", "walkthrough.md", "task.md"] {
        let artifact = root.join("brain").join(root_id).join(name);
        if artifact.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            artifacts.push((artifact.to_string_lossy().into_owned(), 0, None));
        }
    }
    let cwd = (!cwd.is_empty()).then_some(cwd);
    merger.merge_artifact_fallback(&artifacts, cwd);
    let mut files = merger.finish();
    files::filter_artifacts_by_existence(&mut files, cwd, &|p| p.is_file());
    for entry in &mut files {
        entry.file_key = Some(crate::file_identity::file_identity_key(
            &entry.path,
            cwd,
            cfg!(windows),
        ));
    }
    Ok(Recorded { page, files })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(home: &Path, id: &str, body: &str) {
        let path = home
            .join(".gemini/antigravity/brain")
            .join(id)
            .join(crate::monitor::antigravity::transcript::LOG);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    #[test]
    fn agy_p4a_message_projection_replaces_native_id_filters_unfinished_and_isolates_app() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let mut body = String::new();
        for value in [
            json!({"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-15T14:19:30Z","content":"hello"}),
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","message_id":"m","content":"draft"}),
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","message_id":"m","content":"final",
                "tool_calls":[{"name":"read_file","args":{"AbsolutePath":"/demo/file.rs","token":"PRIVATE","path":"https://example.invalid/x?a=PRIVATE","file":"PRIVATE"}}],"thinking":"PRIVATE"}),
            json!({"step_index":2,"type":"PLANNER_RESPONSE","status":"RUNNING","content":"PRIVATE"}),
            json!({"step_index":7,"type":"PLANNER_RESPONSE","status":"DONE","content":"PRIVATE","thought":true}),
            json!({"step_index":8,"type":"PLANNER_RESPONSE","status":"DONE","content":[{"text":"PRIVATE","thought":true}]}),
            json!({"step_index":3,"type":"PLANNER_RESPONSE","status":"DONE","conversation_id":"other","content":"PRIVATE"}),
        ] {
            body.push_str(&format!("{value}\n"));
        }
        body.push_str(
            r#"{"step_index":4,"type":"PLANNER_RESPONSE","status":"DONE","content":"PRIVATE"}"#,
        );
        write(home, "a", &body);
        let artifact = home.join(".gemini/antigravity/brain/a/walkthrough.md");
        fs::write(&artifact, "PRIVATE").unwrap();
        let all = read(home, "a", "/demo", 200, 0).unwrap();
        assert_eq!(all.page.messages.len(), 3);
        assert_eq!(all.page.messages[0].role, "user");
        assert!(all.page.messages[0].ts.is_some());
        assert_eq!(all.page.messages[1].content, "final");
        assert_eq!(all.page.messages[2].kind, "tool-call");
        assert!(!serde_json::to_string(&all.page)
            .unwrap()
            .contains("PRIVATE"));
        assert!(all.files.iter().any(|e| e.path.ends_with("walkthrough.md")));
        assert!(all
            .files
            .iter()
            .any(|e| e.path.ends_with("file.rs") && !e.modified));
        let tail = read(home, "a", "", 1, 0).unwrap();
        assert!(tail.page.truncated);
        assert_eq!(tail.page.older_before, Some(1));
        assert_eq!(
            read(home, "a", "", 2, 1).unwrap().page.messages[0].content,
            "hello"
        );
        assert!(read(home, "../a", "", 100, 0).is_err());
        write(home, "b", "{}\n");
        assert_eq!(read(home, "b", "", 2, 0).err(), Some("no_completed_steps"));
        assert_eq!(read(home, "absent", "", 2, 0).err(), Some("no_transcript"));
        assert_eq!(
            fs::read_to_string(
                home.join(".gemini/antigravity/brain/a")
                    .join(crate::monitor::antigravity::transcript::LOG)
            )
            .unwrap(),
            body
        );
    }

    #[cfg(unix)]
    #[test]
    fn agy_p4a_transcript_cannot_follow_another_session_link() {
        let temp = tempfile::tempdir().unwrap();
        write(temp.path(), "b", "private\n");
        let base = temp.path().join(".gemini/antigravity/brain");
        std::os::unix::fs::symlink(base.join("b"), base.join("a")).unwrap();
        assert_eq!(
            read(temp.path(), "a", "", 100, 0).err(),
            Some("no_transcript")
        );
    }

    #[test]
    fn agy_p4a_conflicting_headers_and_foreign_root_steps_do_not_project() {
        let tmp = tempfile::tempdir().unwrap();
        let valid = json!({"step_index":0,"type":"USER_INPUT","status":"DONE","content":"local"});
        for field in [
            "session_id",
            "rootConversationId",
            "root_conversation_id",
            "parent_conversation_id",
            "conversationId",
        ] {
            let declaration = json!({(field):"foreign"});
            write(tmp.path(), "a", &format!("{declaration}\n{valid}\n"));
            assert_eq!(
                read(tmp.path(), "a", "", 10, 0).err(),
                Some("ambiguous_instance")
            );
            let mut other =
                json!({"step_index":1,"type":"USER_INPUT","status":"DONE","content":"foreign"});
            other[field] = json!("foreign");
            write(tmp.path(), "a", &format!("{valid}\n{other}\n"));
            let page = read(tmp.path(), "a", "", 10, 0).unwrap().page;
            assert_eq!(page.messages.len(), 1);
            assert_eq!(page.messages[0].content, "local");
        }
        let padding = " ".repeat(BYTE_LIMIT as usize);
        write(
            tmp.path(),
            "a",
            &format!("{{\"sessionId\":\"foreign\"}}\n{padding}\n{valid}\n"),
        );
        assert_eq!(
            read(tmp.path(), "a", "", 10, 0).err(),
            Some("ambiguous_instance")
        );
    }

    #[test]
    fn agy_p4a_reusing_an_index_does_not_erase_another_message() {
        let temp = tempfile::tempdir().unwrap();
        let rows: String = [(1, "A", "old"), (1, "B", "preserve"), (2, "A", "updated")]
            .into_iter()
            .map(|(step, id, content)| {
                format!(
                    "{}\n",
                    json!({"step_index":step,"type":"PLANNER_RESPONSE",
                "status":"DONE","message_id":id,"content":content})
                )
            })
            .collect();
        write(temp.path(), "a", &rows);
        let result = read(temp.path(), "a", "", 200, 0).unwrap();
        assert_eq!(
            result
                .page
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            ["preserve", "updated"]
        );
    }
}

/// 用合成宿主实际写入的记录回放原 CLI 读页、文件池和有界预览，不在读取端再拼标签。
#[cfg(test)]
pub(crate) fn assert_issued_files(root: &Path, expected: &str, files: &[(&str, &[u8])]) {
    let home = tempfile::tempdir().unwrap();
    let log = Path::new("brain/a").join(crate::monitor::antigravity::transcript::LOG);
    let dest = home.path().join(".gemini/antigravity-cli").join(&log);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::copy(root.join(&log), dest).unwrap();
    let cwd = root.to_str().unwrap();
    let result = read_form(home.path(), "a", Some(cwd), 200, 0, ProcessForm::Cli).unwrap();
    assert_eq!(result.page.messages.last().unwrap().content, expected);
    assert_eq!(result.files.len(), files.len());
    for &(path, bytes) in files {
        let f = result.files.iter().find(|f| f.path == path).unwrap();
        assert_eq!(f.hits, 1);
        assert_eq!(f.origin, files::FileOrigin::User);
        assert!(f.file_key.is_some());
        assert_eq!(files::read_file_safe(cwd, &f.path, None).unwrap().0, bytes);
    }
    assert!(read_form(home.path(), "a", None, 200, 0, ProcessForm::Cli)
        .unwrap()
        .files
        .is_empty());
}
