//! P4a 只读正文。在调用方确认原实例后只读该根的主 transcript，
//! 不读取登录材料、运行服务、切换窗口，或从其他形态借用同 ID 历史。
use super::{MessagesPage, SessionMessage};
use crate::monitor::antigravity::transcript::{
    completed, file, matches_root, project_user_input, step_type, text, timestamp_ms, visible_text,
    UserProjection,
};
use crate::remote::files::{self, EntryMerger, FileEntry};
use crate::services::antigravity_control::trace::{Outcome, Trace};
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
fn tool_message(tool: &Value, ts: Option<i64>, merger: &EntryMerger) -> Option<SessionMessage> {
    let function = tool.get("function").unwrap_or(tool);
    let name = text(function, "name").filter(|s| s.len() <= 160 && !s.contains(['\n', '\r']))?;
    let raw = function.get("args").or_else(|| function.get("arguments"));
    let decoded = raw
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let arguments = decoded.as_ref().or(raw);
    let paths: Vec<_> = arguments
        .into_iter()
        .flat_map(|args| merger.antigravity_tool_paths(name, args))
        .map(|path| json!({"file_path": path}))
        .collect();
    Some(SessionMessage::tool_call(
        name,
        ts,
        Some(name.to_string()),
        (!paths.is_empty()).then(|| json!({"files": paths}).to_string()),
    ))
}

fn messages(v: &Value, merger: &EntryMerger) -> Vec<SessionMessage> {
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
            if let Some(m) = tool_message(v.get("tool_call").unwrap_or(v), ts, merger) {
                result.push(m);
            }
            return result;
        }
        _ => return result,
    };
    if kind == "user" {
        match project_user_input(v) {
            UserProjection::Plain(body) | UserProjection::Wrapped(body) => {
                result.push(SessionMessage::text(kind, body, ts));
            }
            UserProjection::Ambiguous => result.push(SessionMessage::text(
                "system-note",
                "Antigravity 消息格式未识别 / Unrecognized message format",
                ts,
            )),
            UserProjection::NotUser => {}
        }
        return result;
    }
    if let Some(content) = visible_text(v) {
        result.push(SessionMessage::text(kind, content, ts));
    }
    if kind == "assistant" {
        for call in v
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(msg) = tool_message(call, ts, merger) {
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
/// 预览授权索引（契约 §2）：在消息分页之前从同一有界记录快照收集本会话正式投影与允许会话产物，
/// 使旧分页出现的投影文件与当前页预览权限一致。
pub(crate) fn read_authorized_files(
    home: &Path,
    root_id: &str,
    cwd: Option<&str>,
    form: ProcessForm,
) -> Result<Vec<FileEntry>, &'static str> {
    read_form_inner(home, root_id, cwd, usize::MAX, 0, form, false).map(|r| r.files)
}

pub(crate) fn read_form(
    home: &Path,
    root_id: &str,
    cwd: Option<&str>,
    limit: usize,
    before: usize,
    form: ProcessForm,
) -> Result<Recorded, &'static str> {
    read_form_inner(home, root_id, cwd, limit, before, form, true)
}

/// 打开并验证正式记录句柄（受信任根下逐级 nofollow、普通文件、nlink==1）。
/// 调用方在完成准入核验后把同一句柄交给 [`read_form_from_handle`]，确保核验与读取是同一文件对象。
pub(crate) fn open_form_handle(
    home: &Path,
    root_id: &str,
    form: ProcessForm,
) -> Result<(std::fs::File, std::path::PathBuf), &'static str> {
    let root = home.join(match form {
        ProcessForm::App => ".gemini/antigravity",
        ProcessForm::Cli => ".gemini/antigravity-cli",
    });
    let path = file(&root, root_id).ok().flatten().ok_or("no_transcript")?;
    let handle =
        crate::monitor::jsonl::open_nofollow_under(home, &path).map_err(|_| "no_transcript")?;
    Ok((handle, path))
}

/// 从已核验的同一句柄读取并投影正文。
pub(crate) fn read_form_from_handle(
    home: &Path,
    handle: &mut std::fs::File,
    root_id: &str,
    cwd: Option<&str>,
    limit: usize,
    before: usize,
    form: ProcessForm,
) -> Result<Recorded, &'static str> {
    read_form_inner_handle(home, handle, root_id, cwd, limit, before, form, true)
}

fn read_form_inner(
    home: &Path,
    root_id: &str,
    cwd: Option<&str>,
    limit: usize,
    before: usize,
    form: ProcessForm,
    apply_paging: bool,
) -> Result<Recorded, &'static str> {
    let (mut handle, _) = open_form_handle(home, root_id, form)?;
    read_form_inner_handle(
        home,
        &mut handle,
        root_id,
        cwd,
        limit,
        before,
        form,
        apply_paging,
    )
}

fn read_form_inner_handle(
    home: &Path,
    handle: &mut std::fs::File,
    root_id: &str,
    cwd: Option<&str>,
    limit: usize,
    before: usize,
    form: ProcessForm,
    apply_paging: bool,
) -> Result<Recorded, &'static str> {
    let root = home.join(match form {
        ProcessForm::App => ".gemini/antigravity",
        ProcessForm::Cli => ".gemini/antigravity-cli",
    });
    handle
        .seek(SeekFrom::Start(0))
        .map_err(|_| "no_transcript")?;
    let size = handle.metadata().map_err(|_| "no_transcript")?.len();
    let start = size.saturating_sub(BYTE_LIMIT);
    if start > 0 {
        // 尾窗可能完全不含文件级声明。用同一文件句柄核对开头，避免把另一会话
        // 的无标识后续步骤显示给当前卡片。
        let mut header = Vec::new();
        (&mut *handle)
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
    (&mut *handle)
        .take(size - start)
        .read_to_end(&mut data)
        .map_err(|_| "no_transcript")?;
    let full_end = data
        .iter()
        .rposition(|b| *b == b'\n')
        .ok_or("no_completed_steps")?;
    let tail_skip = if start > 0 {
        data[..full_end]
            .iter()
            .position(|b| *b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(full_end)
    } else {
        0
    };
    let normalized = crate::monitor::antigravity::transcript::normalize_jsonl(
        &data[tail_skip..=full_end],
        start + tail_skip as u64,
        crate::monitor::antigravity::transcript::RecordScope {
            root: root_id,
            form,
        },
        crate::monitor::antigravity::transcript::ScanLimits {
            max_bytes: BYTE_LIMIT,
            max_lines: 32768,
            max_line_bytes: 512 * 1024,
        },
    );
    // 工具参数的别名判定与最终文件表共享同一会话目录和平台身份规则。
    let mut merger = EntryMerger::new(cfg!(windows)).with_cwd(cwd);
    // 一次有界投影只汇总一次信封判定。此投影仅歧义输入会生成 system-note。
    let trace = Trace::current();
    let envelopes = trace.begin("A4.03");
    let (mut msgs, truncated) = match normalized {
        Ok(rec) => {
            // 正文展示顺序沿用旧 MessageIndex 语义（最终步骤索引序）；首次出现只用于水位成员判定。
            // 先按可投影性过滤（与 legacy 的 projected.is_empty() 跳过一致），再按最终索引序保留窗口。
            let mut displayable: Vec<(u64, Vec<SessionMessage>)> = rec
                .steps
                .iter()
                .filter(|step| {
                    completed(&step.value)
                        && step.value.get("thought").and_then(Value::as_bool) != Some(true)
                })
                .map(|step| (step.index, messages(&step.value, &merger)))
                .filter(|(_, projected)| !projected.is_empty())
                .collect();
            displayable.sort_by_key(|(index, _)| *index);
            let mut trunc = start > 0;
            if displayable.len() > STEP_LIMIT {
                trunc = true;
                displayable.drain(..displayable.len() - STEP_LIMIT);
            }
            let mut all: Vec<SessionMessage> = Vec::new();
            for (_, projected) in displayable {
                all.extend(projected);
            }
            (all, trunc)
        }
        Err(_) => {
            let mut lines_legacy = data[..full_end].split(|b| *b == b'\n');
            if start > 0 {
                lines_legacy.next();
            }
            let mut steps = crate::monitor::antigravity::transcript::MessageIndex::new();
            let mut truncated_legacy = start > 0;
            let mut first = start == 0;
            for line in lines_legacy {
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
                let projected = messages(&v, &merger);
                if projected.is_empty() {
                    continue;
                }
                truncated_legacy |= steps.insert(index, &v, projected, STEP_LIMIT);
            }
            let msgs_legacy: Vec<_> = steps.into_values().flatten().collect();
            (msgs_legacy, truncated_legacy)
        }
    };

    if msgs.iter().any(|m| m.kind == "system-note") {
        envelopes.end(Outcome::Blocked, "envelope_ambiguous");
    } else if msgs.iter().any(|m| m.kind == "user") {
        envelopes.ok();
    } else {
        envelopes.end(Outcome::Unknown, "no_observation");
    }
    if msgs.is_empty() {
        return Err("no_completed_steps");
    }
    let (begin, end) = if apply_paging {
        let end = msgs.len().saturating_sub(before);
        (end.saturating_sub(limit.clamp(1, 1000)), end)
    } else {
        (0, msgs.len())
    };
    msgs.truncate(end);
    let mut msgs = msgs.split_off(begin);
    if apply_paging {
        // 当前页可以有历史回答。缺少本次回合关联时，不能据此签收原动作。
        let response = trace.begin("D2.01");
        if msgs.iter().any(|m| m.kind == "assistant") {
            response.end(Outcome::Unknown, "no_observation");
        } else {
            response.end(Outcome::Unknown, "waiting_response");
        }
    }
    for (i, m) in msgs.iter_mut().enumerate() {
        m.seq = (begin + i) as i64;
    }
    let page = MessagesPage {
        messages: msgs,
        truncated: truncated || begin > 0,
        cwd: None,
        older_before: (apply_paging && begin > 0).then_some((before + end - begin) as i64),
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
    let cwd = (!cwd.is_empty()).then_some(cwd);
    merger = merger.with_read_only(|name| {
        files::is_antigravity_read_only_tool(name)
            || name.is_some_and(|n| {
                let lower = n.to_lowercase();
                // 通用只读名单仍生效（通过一次临时合并判断）：仅当通用名单命中时复用。
                files::is_common_read_only_tool(&lower)
            })
    });
    merger.absorb_messages(msgs);
    let mut artifacts = files::extract_artifact_candidates(msgs);
    // 产物仅从当前会话目录直达。预览仍走既有 /file 与内容隔离，不传本地文件内容。
    for name in ["implementation_plan.md", "walkthrough.md", "task.md"] {
        let artifact = root.join("brain").join(root_id).join(name);
        if artifact.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            artifacts.push((artifact.to_string_lossy().into_owned(), 0, None));
        }
    }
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
    // 产物兜底后再次按身份键去重（工具相对/绝对路径与正文/会话产物同键时
    // merge_with_key 已合并；此处仅防御极端 cwd 缺失下的字面差异）。
    let mut seen_keys = std::collections::HashSet::new();
    files.retain(|entry| match &entry.file_key {
        Some(key) => seen_keys.insert(key.clone()),
        None => true,
    });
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
    fn agy_r6_t09_02_literal_xml_revision_drops_stale_and_internal_files() {
        use crate::monitor::antigravity::transcript;
        let home = tempfile::tempdir().unwrap();
        let old = json!({"step_index":1,"message_id":"same","type":"USER_INPUT",
            "status":"DONE","content":"stale <image path=\"/demo/stale.png\">"});
        let system = json!({"step_index":2,"message_id":"same","type":"USER_INPUT",
            "source":"SYSTEM","status":"DONE","content":"hidden"});
        write(home.path(), "root", &format!("{old}\n"));
        assert!(read(home.path(), "root", "", 20, 0)
            .unwrap()
            .files
            .iter()
            .any(|e| e.path.ends_with("stale.png")));
        for (case, new) in
            std::iter::once(("system", system)).chain(transcript::malformed_user_rows())
        {
            for suffix in ["", "invalid\n"] {
                write(home.path(), "root", &format!("{old}\n{new}\n{suffix}"));
                let recorded = read(home.path(), "root", "", 20, 0).unwrap();
                assert_eq!(recorded.page.messages.len(), 1, "{case}");
                assert_eq!(recorded.page.messages[0].kind, "system-note", "{case}");
                assert!(recorded.files.is_empty(), "{case}");
                let paths =
                    read_authorized_files(home.path(), "root", Some(""), ProcessForm::App).unwrap();
                assert!(paths.is_empty(), "{case}");
            }
        }
    }

    #[test]
    fn agy_r6_t09_01_envelope() {
        use crate::monitor::antigravity::{current, transcript};
        use sha2::{Digest, Sha256};

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let cwd = home.to_str();
        for (form, dir) in [
            (ProcessForm::Cli, "antigravity-cli"),
            (ProcessForm::App, "antigravity"),
        ] {
            let path = home
                .join(".gemini")
                .join(dir)
                .join("brain/root")
                .join(transcript::LOG);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let rows = [
                json!({"step_index":1,"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
                    "content":"<image path=\"/demo/own.png\">"}),
                json!({"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","content":"answer",
                    "tool_calls":[{"name":"read_file","args":{"AbsolutePath":"/demo/read.rs"}}]}),
                json!({"step_index":3,"type":"TOOL_CALL","status":"DONE",
                    "tool_call":{"name":"edit_file","args":{"AbsolutePath":"/demo/edit.rs"}}}),
                json!({"step_index":4,"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
                    "created_at":"2026-12-26T01:00:00Z","content":concat!(
                        "<USER_REQUEST>\nhi\n</USER_REQUEST>\n",
                        "<ADDITIONAL_METADATA>\n<image path=\"/demo/hidden.png\">\n</ADDITIONAL_METADATA>\n",
                        "<USER_SETTINGS_CHANGE>hidden-setting</USER_SETTINGS_CHANGE>\n")}),
            ];
            let raw: String = rows.iter().map(|row| format!("{row}\r\n")).collect();
            fs::write(&path, &raw).unwrap();
            let (mut handle, _) = open_form_handle(home, "root", form).unwrap();
            let active =
                read_form_from_handle(home, &mut handle, "root", cwd, 50, 0, form).unwrap();
            let archived = read_form(home, "root", cwd, 50, 0, form).unwrap();
            let authorized = read_authorized_files(home, "root", cwd, form).unwrap();
            for data in [&active, &archived] {
                let msgs = &data.page.messages;
                assert_eq!(msgs.len(), 5);
                assert_eq!(msgs[4].content, "hi", "{form:?}");
                assert_eq!(msgs[4].kind, "user");
                assert_eq!(msgs[1].content, "answer");
                assert!(msgs[2..4]
                    .iter()
                    .all(|m| m.kind == "tool-call" && m.collapsed));
                assert!(!serde_json::to_string(&data.page)
                    .unwrap()
                    .contains("hidden"));
            }
            for files in [&active.files, &archived.files, &authorized] {
                assert!(files.iter().any(|e| e.path.ends_with("own.png")));
                assert!(files.iter().any(|e| e.path.ends_with("read.rs")));
                assert!(files.iter().any(|e| e.path.ends_with("edit.rs")));
                assert!(!files.iter().any(|e| e.path.contains("hidden")));
            }
            let board = current::digest(home, &path, "root", form).unwrap();
            assert_eq!(board.message, Some(("user".into(), "hi".into())));
            assert_eq!(
                Sha256::digest(fs::read(&path).unwrap()),
                Sha256::digest(raw.as_bytes())
            );
        }
    }

    #[test]
    fn agy_r6_t09_02_literal_xml_missing_source_does_not_leak_to_files() {
        let tmp = tempfile::tempdir().unwrap();
        let v = json!({"step_index":1,"type":"USER_INPUT","status":"DONE","content":
            "<USER_REQUEST>\nhi\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n<image path=\"/demo/hidden.png\">\n</ADDITIONAL_METADATA>"});
        // 正常归一化和带坏行的兼容读取均禁止回退原文。
        for suffix in ["", "invalid\n"] {
            write(tmp.path(), "root", &format!("{v}\n{suffix}"));
            let recorded = read(tmp.path(), "root", "", 20, 0).unwrap();
            assert_eq!(recorded.page.messages[0].kind, "system-note");
            assert!(!recorded.page.messages[0].content.contains("hidden"));
            assert!(recorded.files.is_empty());
        }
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

    #[test]
    fn agy_r6_t10_04_files_fix2_unix_aliases_and_distinct_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let cwd = home.to_str();
        let absolute = home.join("real.rs");
        let rows = [
            json!({"step_index":0,"type":"TOOL_CALL","status":"DONE","name":"read_file",
                "args":{"AbsolutePath":absolute,"path":"./real.rs"}}),
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[
                {"name":"view_file","args":{"AbsolutePath":absolute,"path":"other.rs"}}
            ]}),
        ];
        for (form, dir) in [
            (ProcessForm::App, "antigravity"),
            (ProcessForm::Cli, "antigravity-cli"),
        ] {
            let log = home
                .join(".gemini")
                .join(dir)
                .join("brain/a")
                .join(crate::monitor::antigravity::transcript::LOG);
            fs::create_dir_all(log.parent().unwrap()).unwrap();
            let raw: String = rows.iter().map(|row| format!("{row}\n")).collect();
            for suffix in ["", "invalid\n"] {
                fs::write(&log, format!("{raw}{suffix}")).unwrap();
                let page = read_form(home, "a", cwd, 200, 0, form).unwrap();
                let index = read_authorized_files(home, "a", cwd, form).unwrap();
                assert_eq!(page.files.len(), 1, "{form:?}");
                assert_eq!(page.files, index);
                assert_eq!(page.files[0].path, absolute.to_str().unwrap());
                assert_eq!(page.files[0].hits, 1);
                assert_eq!(page.files[0].origin, files::FileOrigin::ToolRead);
                assert!(page.page.messages[0].tool_args.is_some());
                assert!(page.page.messages[1].tool_args.is_none());
            }
        }
    }

    #[test]
    fn agy_r6_t10_04_files_fix2_windows_aliases_and_distinct_targets() {
        let row = json!({"type":"PLANNER_RESPONSE","tool_calls":[
            {"name":"read_file","args":{"AbsolutePath":r"C:\Demo\real.rs","path":"c:/demo/REAL.rs"}},
            {"name":"write_to_file","args":{"TargetFile":r"C:\Demo\real.rs","path":"c:/demo/OTHER.rs"}}
        ]});
        let mut merger = EntryMerger::new(true).with_cwd(Some("C:/demo"));
        let msgs = messages(&row, &merger);
        merger.absorb_messages(&msgs);
        let files = merger.finish();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].hits, 1);
        assert_eq!(files[0].origin, files::FileOrigin::ToolRead);
        assert!(msgs[1].tool_args.is_none());
    }

    #[test]
    fn agy_r6_t10_04_files_fix2_multi_edit_and_command_ignore_nested_content() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        for name in ["sample.md", "second.md", "extra.md"] {
            fs::write(home.join(name), "fixture").unwrap();
        }
        let multi = json!({"files":[
            {"path":"sample.md","Content":{"path":"extra.md"}},
            [{"file_path":"second.md","Replacement":[{"TargetFile":"extra.md"}],
                "output":{"files":[{"path":"extra.md"}]},"_meta":{"file_path":"extra.md"}}],
            {"path":"./sample.md","metadata":{"AbsolutePath":"extra.md"}},
            {"path":"file:/invalid.md"}
        ]});
        let rows = [
            json!({"step_index":0,"type":"TOOL_CALL","status":"DONE","name":"multi_edit","args":multi}),
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[
                {"name":"run_command","args":{"Content":{"path":"extra.md"}}},
                {"name":"run_command","args":{"files":[{"file_path":"extra.md"}]}},
                {"name":"multi_edit","args":{"files":[{"path":"extra.md","AbsolutePath":"conflict.md"}]}},
                {"name":"run_command","args":json!({"Result":[{"files":[{"path":"extra.md"}]}]}).to_string()},
                {"name":"multi_edit","args":{"files":[{"new_text":[{"path":"extra.md"}]}]}},
                {"name":"multi_edit","args":{"arbitrary":[{"path":"extra.md"}]}}
            ]}),
        ];
        let raw: String = rows.iter().map(|row| format!("{row}\n")).collect();
        let mut failures = Vec::new();
        for (form, dir) in [
            (ProcessForm::App, "antigravity"),
            (ProcessForm::Cli, "antigravity-cli"),
        ] {
            let log = home
                .join(".gemini")
                .join(dir)
                .join("brain/a")
                .join(crate::monitor::antigravity::transcript::LOG);
            fs::create_dir_all(log.parent().unwrap()).unwrap();
            fs::write(&log, &raw).unwrap();
            let (mut handle, _) = open_form_handle(home, "a", form).unwrap();
            let data =
                read_form_from_handle(home, &mut handle, "a", home.to_str(), 200, 0, form).unwrap();
            let index = read_authorized_files(home, "a", home.to_str(), form).unwrap();
            let args: Vec<_> = data
                .page
                .messages
                .iter()
                .filter_map(|m| m.tool_args.as_deref())
                .collect();
            let paths: Vec<_> = data.files.iter().map(|f| f.path.clone()).collect();
            if paths != ["sample.md", "second.md"]
                || data.files != index
                || args.len() != 1
                || serde_json::from_str::<Value>(args[0]).unwrap()
                    != json!({"files":[
                        {"file_path":"sample.md"}, {"file_path":"second.md"}
                    ]})
            {
                failures.push((form, paths, args.join(",")));
                continue;
            }
            assert!(index
                .iter()
                .all(|f| f.hits == 1 && f.origin == files::FileOrigin::ToolWrite));
        }
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[test]
    fn agy_r6_t10_04_files_legacy_single_file_ignores_payload_in_app_and_cli() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["real.rs", "extra.rs", "other.rs", "output.rs"] {
            fs::write(tmp.path().join(name), "sample").unwrap();
        }
        let args = json!({"path":"real.rs","Content":{"path":"extra.rs"},"_meta":{"file_path":"other.rs"}});
        let rows = [
            json!({"step_index":0,"type":"TOOL_CALL","status":"DONE","name":"write_file","args":args}),
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[
                {"name":"read_file","args":json!({"AbsolutePath":"read.rs","metadata":{"path":"other.rs"},"output":[{"TargetFile":"output.rs"}]}).to_string()},
                {"name":"edit_file","args":{"TargetFile":"edit.rs","Replacement":{"path":"extra.rs"}}},
                {"name":"read_file","args":{"path":"file:/demo/rejected.rs"}},
                {"name":"write_file","args":{"Content":[{"file_path":"extra.rs"}]}},
                {"name":"edit_file","args":{"path":{"file_path":"other.rs"}}}
            ]}),
        ];
        let raw: String = rows.iter().map(|v| format!("{v}\n")).collect();
        let mut failures = Vec::new();
        for (form, dir) in [
            (ProcessForm::App, "antigravity"),
            (ProcessForm::Cli, "antigravity-cli"),
        ] {
            let home = tmp.path();
            let log = home
                .join(".gemini")
                .join(dir)
                .join("brain/a")
                .join(crate::monitor::antigravity::transcript::LOG);
            fs::create_dir_all(log.parent().unwrap()).unwrap();
            fs::write(&log, &raw).unwrap();
            let (mut handle, _) = open_form_handle(home, "a", form).unwrap();
            let data =
                read_form_from_handle(home, &mut handle, "a", home.to_str(), 200, 0, form).unwrap();
            let index = read_authorized_files(home, "a", home.to_str(), form).unwrap();
            let projected: Vec<_> = data
                .page
                .messages
                .iter()
                .map(|m| {
                    m.tool_args
                        .as_deref()
                        .map(|s| serde_json::from_str::<Value>(s).unwrap())
                })
                .collect();
            let expected = ["real.rs", "read.rs", "edit.rs"]
                .map(|path| Some(json!({"files":[{"file_path":path}]})));
            let labels =
                |files: &[FileEntry]| files.iter().map(|f| f.path.clone()).collect::<Vec<_>>();
            let paths = labels(&data.files);
            let authorized = labels(&index);
            if projected != [expected.to_vec(), vec![None, None, None]].concat()
                || paths != ["edit.rs", "read.rs", "real.rs"]
                || authorized != paths
            {
                failures.push((form, projected, paths, authorized));
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[test]
    fn agy_r6_t10_04_files_legacy_single_file_has_one_unambiguous_local_target() {
        let merger = EntryMerger::new(false);
        for name in [
            "read_file",
            "edit_file",
            "write_file",
            "view_file",
            "write_to_file",
            "replace_file_content",
            "read_image",
        ] {
            for key in [
                "AbsolutePath",
                "TargetFile",
                "artifact_path",
                "file_path",
                "filePath",
                "path",
                "filename",
                "file",
                "abs_path",
            ] {
                let args = json!({(key):"real.rs","_meta":{"path":"extra.rs"}});
                assert_eq!(
                    merger.antigravity_tool_paths(name, &args),
                    ["real.rs"],
                    "{name}/{key}"
                );
            }
            for invalid in [
                json!({"path":"first.rs","file_path":"second.rs"}),
                json!({"path":"file:/demo/secret.rs"}),
                json!({"path":"data:text/plain,secret.rs"}),
                json!({"path":"@/demo/secret.rs"}),
                json!({"path":"https://example.invalid/secret.rs"}),
                json!({"path":r"\\server\share\secret.rs"}),
                json!({"path":"bad.rs\n"}),
                json!([{"path":"array.rs"}]),
                json!({"files":[{"path":"nested.rs"}]}),
            ] {
                assert!(
                    merger.antigravity_tool_paths(name, &invalid).is_empty(),
                    "{name}/{invalid}"
                );
            }
            let same = json!({"path":"real.rs","file_path":"real.rs"});
            assert_eq!(merger.antigravity_tool_paths(name, &same), ["real.rs"]);
        }
    }

    #[test]
    fn agy_r6_t10_04_files_official_path_in_app_and_cli() {
        use files::FileOrigin::{ToolRead, ToolWrite};
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let project = home.join("project");
        fs::create_dir(&project).unwrap();
        let cwd = project.to_str();
        for (form, dir) in [
            (ProcessForm::App, "antigravity"),
            (ProcessForm::Cli, "antigravity-cli"),
        ] {
            let external = home.join(format!("{dir} 外部.txt"));
            fs::write(&external, "outside project").unwrap();
            let edited = project.join("edited.rs");
            let log = home
                .join(".gemini")
                .join(dir)
                .join("brain/a")
                .join(crate::monitor::antigravity::transcript::LOG);
            fs::create_dir_all(log.parent().unwrap()).unwrap();
            let rows = [
                json!({"step_index":0,"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[
                    {"name":"read_file","args":{"Path":external, "StartLine":1}},
                    {"function":{"name":"write_file","arguments":json!({"Path":"new.rs","Content":"PRIVATE_PAYLOAD"}).to_string()}},
                    {"name":"read_file","args":{"Path":edited}}
                ]}),
                json!({"step_index":1,"type":"TOOL_CALL","status":"DONE","tool_call":{
                    "name":"edit_file","args":json!({"Path":"edited.rs","Target":"PRIVATE_TEXT","Replacement":"PRIVATE_CHANGE"}).to_string()
                }}),
                json!({"step_index":2,"type":"TOOL_CALL","status":"DONE","name":"read_file","args":{"Path":external}}),
            ];
            let raw: String = rows.iter().map(|v| format!("{v}\n")).collect();
            fs::write(&log, raw).unwrap();
            let (mut handle, _) = open_form_handle(home, "a", form).unwrap();
            let data = read_form_from_handle(home, &mut handle, "a", cwd, 200, 0, form).unwrap();
            let index = read_authorized_files(home, "a", cwd, form).unwrap();
            for entries in [&data.files, &index] {
                assert_eq!(entries.len(), 3, "{form:?}");
                let by = |path: &Path| entries.iter().find(|e| Path::new(&e.path) == path).unwrap();
                let read = by(&external);
                assert_eq!(
                    (read.origin, read.modified, read.hits),
                    (ToolRead, false, 2)
                );
                let edit = by(Path::new("edited.rs"));
                assert_eq!(
                    (edit.origin, edit.modified, edit.hits),
                    (ToolWrite, true, 2)
                );
                assert_eq!(by(Path::new("new.rs")).origin, ToolWrite);
            }
            assert!(!serde_json::to_string(&data.page)
                .unwrap()
                .contains("PRIVATE"));
            let (bytes, _) = files::read_file_exact_preview(&external, home.to_str()).unwrap();
            assert_eq!(bytes, b"outside project");
            assert!(files::read_file_exact_preview(&project, home.to_str()).is_err());
            fs::remove_file(&external).unwrap();
            assert!(files::read_file_exact_preview(&external, home.to_str()).is_err());
            assert!(read_form(home, "a", None, 200, 0, form)
                .unwrap()
                .files
                .is_empty());
        }
    }

    #[test]
    fn agy_r6_t10_04_files_no_promoted_metadata_or_text() {
        let tmp = tempfile::tempdir().unwrap();
        let rows = [
            json!({"step_index":0,"type":"USER_INPUT","status":"DONE","content":"@/demo/bare.txt {\"Path\":\"/demo/body.rs\"} <file path=\"https://example.invalid/no.png\">",
                   "tool_calls":[{"name":"read_file","args":{"Path":"/demo/injected.rs"}}]}),
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","content":"read_file Path=/demo/plain.rs","tool_calls":[
                {"name":"write_file","args":{"ArtifactMetadata":{"path":"/demo/forged.rs","Path":"/demo/forged2.rs"}}},
                {"name":"read_file","args":{"metadata":{"AbsolutePath":"/demo/forged3.rs"}}},
                {"name":"edit_file","args":{"Path":{"path":"/demo/forged4.rs"}}},
                {"name":"run_command","args":{"Path":"/demo/forged5.rs","metadata":{"path":"/demo/forged-command.rs"}}},
                {"name":"read_file","args":{"nested":{"Path":"/demo/forged6.rs"}}},
                {"name":"read_file","args":"not JSON /demo/bad.rs"},
                {"name":"read_file","args":{"Path":"@/demo/unverified.rs"}},
                {"name":"edit_file","args":{"Path":"https://example.invalid/untrusted","path":"/demo/forged-fallback.rs"}},
                {"name":"read_file","args":{"Path":"file:/demo/forged7.rs"}}
            ]}),
            json!({"step_index":2,"type":"TOOL_CALL","status":"RUNNING","name":"read_file","args":{"Path":"/demo/pending.rs"}}),
        ];
        write(
            tmp.path(),
            "a",
            &rows.iter().map(|v| format!("{v}\n")).collect::<String>(),
        );
        let data = read(tmp.path(), "a", "/demo", 200, 0).unwrap();
        assert!(data.files.is_empty(), "{:?}", data.files);
        assert!(data.page.messages.iter().all(|m| m.tool_args.is_none()));
        assert!(
            read_authorized_files(tmp.path(), "a", Some("/demo"), ProcessForm::App)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn agy_r6_t10_04_files_windows_identity_and_path_validation() {
        let msgs = messages(
            &json!({"type":"PLANNER_RESPONSE","tool_calls":[
                {"name":"read_file","args":{"Path":r"C:\proj\file.rs"}},
                {"name":"edit_file","args":{"Path":"c:/proj/FILE.rs"}}
            ]}),
            &EntryMerger::new(true),
        );
        let win = files::extract_paths_from_messages_with(&msgs, true);
        assert_eq!(win.len(), 1);
        assert_eq!(win[0].hits, 2);
        assert_eq!(win[0].origin, files::FileOrigin::ToolWrite);
        for path in [
            "",
            "word",
            "https://example.invalid/a.rs",
            "//example.invalid/a.rs",
            "file:/demo/a.rs",
            "data:text/plain,hello.rs",
            "https%3A%2F%2Fexample.invalid/a.rs",
            "/tmp/invalid\nname.rs",
            "/tmp/invalid.rs\n",
            "/tmp/invalid.rs?x=1",
            "/tmp/invalid.rs#x",
            r"\\server\share\hidden.rs",
            "@/demo/a.rs",
        ] {
            let call = json!({"name":"read_file","args":{"Path":path}});
            assert!(
                tool_message(&call, None, &EntryMerger::new(false))
                    .unwrap()
                    .tool_args
                    .is_none(),
                "{path:?}"
            );
        }
        // 通用参数收集不新增大写键。
        let plain = SessionMessage::tool_call(
            "read_file",
            None,
            Some("read_file".into()),
            Some(json!({"Path":"/demo/other.rs"}).to_string()),
        );
        assert!(files::extract_paths_from_messages(&[plain]).is_empty());
    }

    #[test]
    fn agy_r2_file_extraction_read_write_multi_and_string_args() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let cwd = "/demo";
        fs::create_dir_all(tmp.path().join("proj")).unwrap();
        let body = [
            json!({"step_index":0,"type":"USER_INPUT","status":"DONE","content":"<image path=\"/demo/upload.png\"> look"}),
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","content":"ok","tool_calls":[
                {"name":"read_file","args":{"AbsolutePath":"/demo/read.rs"}},
                {"name":"edit_file","args":"{\"TargetFile\":\"/demo/edit.rs\"}"},
                {"name":"write_file","args":{"path":"/demo/new.rs"}},
                {"name":"multi_edit","args":{"files":[{"path":"/demo/a.rs"},{"file_path":"/demo/b.rs"}]}},
                {"name":"read_image","args":{"path":"/demo/img.png"}}
            ]}),
            json!({"step_index":2,"type":"TOOL_CALL","status":"DONE","tool_call":{"name":"edit_file","args":{"AbsolutePath":"/demo/edit.rs"}}}),
        ]
        .into_iter()
        .map(|v| format!("{v}\n"))
        .collect::<String>();
        write(home, "a", &body);
        let r = read(home, "a", cwd, 200, 0).unwrap();
        let by = |p: &str| {
            r.files
                .iter()
                .find(|e| e.path == p)
                .unwrap_or_else(|| panic!("missing {p}"))
        };
        assert_eq!(by("/demo/upload.png").origin, files::FileOrigin::User);
        let read = by("/demo/read.rs");
        assert_eq!(read.origin, files::FileOrigin::ToolRead);
        assert!(!read.modified);
        let edit = by("/demo/edit.rs");
        assert_eq!(edit.origin, files::FileOrigin::ToolWrite);
        assert!(edit.modified);
        assert_eq!(edit.hits, 2);
        let new = by("/demo/new.rs");
        assert_eq!(new.origin, files::FileOrigin::ToolWrite);
        assert!(by("/demo/a.rs").modified);
        assert!(by("/demo/b.rs").modified);
        let img = by("/demo/img.png");
        assert_eq!(img.origin, files::FileOrigin::ToolRead);
        assert!(!img.modified);
        // 同一文件不重复产生多条记录；排序 lastSeq 降序。
        assert_eq!(
            r.files.iter().filter(|e| e.path == "/demo/edit.rs").count(),
            1
        );
        for pair in r.files.windows(2) {
            assert!(pair[0].last_seq >= pair[1].last_seq);
        }
        for e in &r.files {
            assert!(e.file_key.is_some());
        }
        // 正文链接/反引号路径走通用产物规则；围栏内路径不收。
        let report = tmp.path().join("proj").join("report.md");
        fs::write(&report, "x").unwrap();
        let report_str = report.to_string_lossy().into_owned();
        let body2 = json!({"step_index":0,"type":"ASSISTANT_MESSAGE","status":"DONE","content":format!("see [report]({report_str}) and `notes.txt`\n```\ncode.rs\n```")});
        write(home, "b", &format!("{body2}\n"));
        let real_cwd = tmp.path().join("proj").to_string_lossy().into_owned();
        let r2 = read_form(home, "b", Some(&real_cwd), 200, 0, ProcessForm::App).unwrap();
        let arts: Vec<&str> = r2.files.iter().map(|e| e.path.as_str()).collect();
        assert!(arts.contains(&report_str.as_str()), "artifacts={arts:?}");
        assert!(!arts.iter().any(|p| p.ends_with("code.rs")));
    }

    #[test]
    fn agy_r2_file_extraction_matches_generic_layer_and_windows_paths() {
        // 通用层与 Antigravity 适配层对同一输入得到一致的 path/origin/modified/hits。
        let tool = json!({"name":"edit_file","args":{"AbsolutePath":"C:\\proj\\a.rs"}});
        let msg = tool_message(&tool, None, &EntryMerger::new(true)).unwrap();
        let generic = files::extract_paths_from_messages_with(std::slice::from_ref(&msg), true);
        assert_eq!(generic.len(), 1);
        assert_eq!(generic[0].origin, files::FileOrigin::ToolWrite);
        assert!(generic[0].modified);
        assert_eq!(generic[0].hits, 1);
        // Windows 路径大小写/分隔符归一：同一文件只一行。
        let tmp = tempfile::tempdir().unwrap();
        let body = [
            json!({"step_index":0,"type":"PLANNER_RESPONSE","status":"DONE","content":"a","tool_calls":[
                {"name":"edit_file","args":{"AbsolutePath":"C:\\proj\\a.rs"}},
                {"name":"read_file","args":{"path":"c:/proj/A.rs"}}
            ]}),
        ]
        .into_iter()
        .map(|v| format!("{v}\n"))
        .collect::<String>();
        write(tmp.path(), "a", &body);
        // 本机 cfg(windows)=false，但 EntryMerger::new(true) 验证 Windows 语义。
        let msgs = messages(
            &json!({"step_index":0,"type":"PLANNER_RESPONSE","status":"DONE","content":"a","tool_calls":[
                {"name":"edit_file","args":{"AbsolutePath":"C:\\proj\\a.rs"}},
                {"name":"read_file","args":{"path":"c:/proj/A.rs"}}
            ]}),
            &EntryMerger::new(true),
        );
        let mut merger = EntryMerger::new(true);
        merger.absorb_messages(&msgs);
        let merged = merger.finish();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].origin, files::FileOrigin::ToolWrite);
        assert!(merged[0].modified);
        assert_eq!(merged[0].hits, 2);
    }

    #[test]
    fn agy_r2_t06_app_and_cli_same_root_use_own_file_roots() {
        // 同一 root id 的 App 与 CLI 会话各读自己的文件根；同名文件经正式预览入口不串字节。
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let cwd = home.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let shared = cwd.join("shared.md");
        std::fs::write(&shared, "app-bytes").unwrap();
        let rel = crate::monitor::antigravity::transcript::LOG;
        let app_log = home.join(".gemini/antigravity/brain/a").join(rel);
        let cli_log = home.join(".gemini/antigravity-cli/brain/a").join(rel);
        std::fs::create_dir_all(app_log.parent().unwrap()).unwrap();
        std::fs::create_dir_all(cli_log.parent().unwrap()).unwrap();
        let row = |path: &str| {
            format!(
                "{}\n",
                json!({"step_index":0,"type":"PLANNER_RESPONSE","status":"DONE","content":"ok","tool_calls":[
                    {"name":"read_file","args":{"path":path}}
                ]})
            )
        };
        let path_str = shared.to_string_lossy().into_owned();
        std::fs::write(&app_log, row(&path_str)).unwrap();
        std::fs::write(&cli_log, row(&path_str)).unwrap();
        let cwd_str = cwd.to_string_lossy().into_owned();
        let app = read_form(home, "a", Some(&cwd_str), 200, 0, ProcessForm::App).unwrap();
        let cli = read_form(home, "a", Some(&cwd_str), 200, 0, ProcessForm::Cli).unwrap();
        assert_eq!(app.files.len(), 1);
        assert_eq!(cli.files.len(), 1);
        assert_eq!(app.files[0].path, path_str);
        assert_eq!(cli.files[0].path, path_str);
        // 仅 App 根存在的文件不进入 CLI 文件池，反之亦然。
        std::fs::write(&app_log, row("/project/app-only.md")).unwrap();
        let app = read_form(home, "a", Some(&cwd_str), 200, 0, ProcessForm::App).unwrap();
        let cli = read_form(home, "a", Some(&cwd_str), 200, 0, ProcessForm::Cli).unwrap();
        assert!(app.files.iter().any(|f| f.path == "/project/app-only.md"));
        assert!(!cli.files.iter().any(|f| f.path == "/project/app-only.md"));
        // 两个会话的同名文件预览分别按各自 cwd 解析；文件内容变更后读取结果对应各自根。
        std::fs::write(&shared, "cli-bytes").unwrap();
        let cli_bytes =
            files::read_file_safe_with_roots(&cwd_str, &path_str, Some(&cwd_str), &[]).unwrap();
        assert_eq!(cli_bytes.0, b"cli-bytes");
        // 恢复到 App 根写入，确认读取跟随当前文件内容而非缓存旧字节。
        std::fs::write(&shared, "app-bytes").unwrap();
        let app_bytes =
            files::read_file_safe_with_roots(&cwd_str, &path_str, Some(&cwd_str), &[]).unwrap();
        assert_eq!(app_bytes.0, b"app-bytes");
    }

    #[test]
    fn agy_r2_file_extraction_rejects_urls_and_other_session_artifacts() {
        let tmp = tempfile::tempdir().unwrap();
        let body = [
            json!({"step_index":0,"type":"PLANNER_RESPONSE","status":"DONE","content":"x","tool_calls":[
                {"name":"read_file","args":{"path":"https://example.invalid/a.rs"}},
                {"name":"edit_file","args":{"path":"/demo/../../etc/passwd"}}
            ]}),
        ]
        .into_iter()
        .map(|v| format!("{v}\n"))
        .collect::<String>();
        write(tmp.path(), "a", &body);
        let r = read_form(tmp.path(), "a", Some("/demo"), 200, 0, ProcessForm::App).unwrap();
        assert!(!r.files.iter().any(|e| e.path.contains("example.invalid")));
        // 其他会话的专有产物不进入当前文件池。
        let other = tmp
            .path()
            .join(".gemini/antigravity/brain/other/walkthrough.md");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&other, "x").unwrap();
        let r = read_form(tmp.path(), "a", Some("/demo"), 200, 0, ProcessForm::App).unwrap();
        assert!(!r.files.iter().any(|e| e.path.contains("other")));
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

#[cfg(test)]
mod r5_tests;
