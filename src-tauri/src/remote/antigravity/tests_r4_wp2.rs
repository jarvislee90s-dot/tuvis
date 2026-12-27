//! AG-P4-R4 WP2 Task 06 后端测试：正文/预览/历史接线（当前代码可编译，运行时红灯）。
use super::*;
use crate::remote::pairing::{persist_device, revoke_device, NewDevice};
use crate::session::SessionsResponse;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const ORDERED_MISSING: &[&str] = &[
    "live_process_generation",
    "official_cli_identity",
    "current_root_witness",
    "record_writer_binding",
    "record_path_identity",
    "record_form_binding",
    "unique_live_owner",
    "shared_peer_binding",
];

fn assert_clean_missing(missing: &[String]) {
    for m in missing {
        assert!(
            ORDERED_MISSING.contains(&m.as_str()),
            "missing entry {m:?} not in vocabulary"
        );
    }
    let ranks: Vec<usize> = missing
        .iter()
        .map(|m| ORDERED_MISSING.iter().position(|k| k == m).unwrap())
        .collect();
    let mut sorted = ranks.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        ranks, sorted,
        "missing must be ordered and deduplicated: {missing:?}"
    );
}

fn r4_card(id: &str, cwd: &str, status: &str) -> Session {
    let (form, _, pid, _) = parse_id(id).unwrap();
    serde_json::from_value(json!({
        "id": id, "agentType":"antigravity", "projectName":"fixture", "projectPath":cwd,
        "status":status,"lastMessageSubagentReport":false, "flapFromSubagentActivity":false,
        "lastActivityAt":"2026-12-19T01:00:00Z", "pid":pid,"cpuUsage":0,"activeSubagentCount":0,
        "form":form, "jumpSupported":false, "unread":false
    }))
    .unwrap()
}

struct R4Fixture {
    st: RemoteState,
    sessions: Arc<Mutex<Vec<Session>>>,
    _tmp: tempfile::TempDir,
}

fn r4_fixture(cwd: &Path) -> R4Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let hub = crate::services::opencode_native::NativeHub::new(
        crate::remote::pairing::DeviceStore::memory(),
    );
    let mut st = crate::remote::server::test_remote_state_with_native_hub(Arc::new(hub));
    let cwd_s = cwd.to_string_lossy().into_owned();
    let sessions = Arc::new(Mutex::new(vec![r4_card(
        "agy:cli:100:17:a",
        &cwd_s,
        "idle",
    )]));
    let read = sessions.clone();
    st.fresh_session_snapshot = Box::new(move |_| {
        let list = read.lock().unwrap().clone();
        SessionsResponse {
            total_count: list.len(),
            waiting_count: 0,
            sessions: list,
        }
        .into()
    });
    let path = home.to_string_lossy().into_owned();
    st.home_source = Box::new(move || Some(path.clone()));
    st.store.with(|c| {
        persist_device(
            c,
            &NewDevice {
                id: "paired".into(),
                name: "fixture".into(),
                ua: "test".into(),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .unwrap();
    });
    R4Fixture {
        st,
        sessions,
        _tmp: tmp,
    }
}

fn r4_scope<'a>(st: &'a RemoteState, device: &'a str, host: &'a str, sid: &'a str) -> Scope<'a> {
    Scope {
        state: st,
        device,
        host,
        sid,
    }
}

fn r4_view(pid: u32, root: &str) -> Option<ViewFrame> {
    Some(ViewFrame {
        pid,
        born: 100_000_001,
        order: 101_000_001,
        frame: serde_json::from_value(json!({
            "conversationId": root, "generationTs": 100, "ts": 101, "status": "idle"
        }))
        .unwrap(),
    })
}

fn r4_write_cli_log(home: &Path, root: &str, body: &str) -> std::path::PathBuf {
    let file = home
        .join(".gemini/antigravity-cli/brain")
        .join(root)
        .join(crate::monitor::antigravity::transcript::LOG);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, body).unwrap();
    file
}

#[test]
fn agy_r4_t06_summary_level_returns_no_body_tools_or_file_permission() {
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_path_buf();
    let f = r4_fixture(&cwd_path);
    let home = f._tmp.path();
    r4_write_cli_log(
        home,
        "a",
        &format!(
            "{}\n{}\n",
            json!({"step_index":1,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-25T10:00:00Z","content":"test message"}),
            json!({"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-25T10:00:05Z","content":"Hello! Connection OK, ready anytime.","tool_calls":[{"name":"read_file","args":{"AbsolutePath":"/p/secret-target.rs"}}]})
        ),
    );

    // R5 Task 07：无本窗帧但存在独立可信原生记录归属时，允许读取已完成正文（verification_record），
    // 写资格不足不影响只读；不可信/不匹配归属时仍只给摘要（见下方反例）。
    let scope = r4_scope(&f.st, "paired", "test-host-stable", "agy:cli:100:17:a");
    let body = scope
        .payload(200, 0, false, |_, _| true, |_, _| None)
        .unwrap();
    assert_eq!(
        body["antigravity"]["readLevel"],
        json!("verified_record"),
        "independent trusted record must allow completed body: {body}"
    );
    assert_eq!(body["antigravity"]["capabilities"]["read"], json!(true));
    assert!(body.to_string().contains("Connection OK"));

    // 归属不可信（记录根声明与目标不一致）时不得扩权：仍 summary 且不返回正文/文件。
    r4_write_cli_log(
        home,
        "a",
        &format!(
            "{}\n",
            json!({"step_index":1,"type":"USER_INPUT","status":"DONE","conversation_id":"other-root","execution_form":"cli","content":"test message"})
        ),
    );
    let untrusted = scope
        .payload(200, 0, false, |_, _| true, |_, _| None)
        .unwrap();
    assert_eq!(
        untrusted["antigravity"]["readLevel"],
        json!("summary"),
        "mismatched root declaration must stay summary: {untrusted}"
    );
    assert_eq!(untrusted["messages"], json!([]));
    assert_eq!(untrusted["files"], json!([]));
    assert!(!untrusted.to_string().contains("test message"));
    assert_clean_missing(
        &untrusted["antigravity"]["missingEvidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
    );

    // Summary 级预览文件同样被拒绝。
    std::fs::write(cwd_path.join("unrelated.txt"), "unrelated-secret").unwrap();
    let prev = scope.read_preview("unrelated.txt", Arc::new(|| Ok(vec![])), |_, _| None);
    assert!(prev.is_err() || !matches!(prev.unwrap(), FileReadOutcome::Found(_, _)));
}

#[test]
fn agy_r4_t06_verified_record_shows_complete_turn_and_hides_thought_unfinished_and_args() {
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().canonicalize().unwrap();
    let f = r4_fixture(&cwd_path);
    let home = f._tmp.path();
    let target_file = cwd_path.join("read.rs");
    std::fs::write(&target_file, "fn main() {}").unwrap();
    let target_str = target_file.to_string_lossy().into_owned();
    let mut log = String::new();
    for row in [
        json!({"step_index":1,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-25T10:00:00Z","content":"test message","conversation_id":"a","execution_form":"cli"}),
        json!({"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-25T10:00:05Z","content":"Hello! Connection OK, ready anytime.","conversation_id":"a","execution_form":"cli",
            "thinking":"PRIVATE_THOUGHT","tool_calls":[{"name":"read_file","args":{"AbsolutePath":target_str,"command":"PRIVATE_ARG_TOKEN"}}]}),
        json!({"step_index":3,"type":"TOOL_CALL","status":"DONE","created_at":"2026-12-25T10:00:06Z","name":"read_file","args":{"AbsolutePath":target_str},"output":"PRIVATE_RAW_OUTPUT"}),
        json!({"step_index":4,"type":"PLANNER_RESPONSE","status":"RUNNING","created_at":"2026-12-25T10:00:07Z","content":"PRIVATE_UNFINISHED"}),
        json!({"step_index":5,"type":"PLANNER_RESPONSE","status":"DONE","thought":true,"created_at":"2026-12-25T10:00:08Z","content":"PRIVATE_THOUGHT_ROW"}),
    ] {
        log.push_str(&format!("{row}\n"));
    }
    r4_write_cli_log(home, "a", &log);
    // 业务卡正忙（Processing）且没有发送资格，也应能在已核实本窗帧下读取完整已完成正文。
    f.sessions.lock().unwrap()[0].status = crate::session::SessionStatus::Processing;

    let scope = r4_scope(&f.st, "paired", "test-host-stable", "agy:cli:100:17:a");
    let body = scope
        .payload(200, 0, false, |_, _| true, |_, _| r4_view(17, "a"))
        .unwrap();
    assert_eq!(body["antigravity"]["reason"], "recorded", "{body}");
    assert_eq!(
        body["antigravity"]["readLevel"],
        json!("verified_record"),
        "body payload with verified window frame must report verified_record: {body}"
    );
    assert_eq!(body["antigravity"]["capabilities"]["read"], json!(true));
    assert_eq!(body["antigravity"]["capabilities"]["send"], json!(false));

    let msgs = body["messages"].as_array().expect("messages array");
    let texts: Vec<(&str, &str)> = msgs
        .iter()
        .filter(|m| m["role"] == "user" || m["role"] == "assistant")
        .map(|m| {
            (
                m["role"].as_str().unwrap_or(""),
                m["content"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert!(
        texts.contains(&("user", "test message")),
        "user bubble missing: {body}"
    );
    assert!(
        texts.contains(&("assistant", "Hello! Connection OK, ready anytime.")),
        "assistant reply missing: {body}"
    );
    let u_idx = msgs
        .iter()
        .position(|m| m["content"] == "test message")
        .unwrap();
    let a_idx = msgs
        .iter()
        .position(|m| m["content"] == "Hello! Connection OK, ready anytime.")
        .unwrap();
    assert!(u_idx < a_idx, "user message must precede assistant reply");
    assert!(
        msgs[u_idx]["ts"].is_i64() && msgs[a_idx]["ts"].is_i64(),
        "each message must carry its own timestamp"
    );
    assert!(
        msgs.windows(2)
            .all(|w| w[0]["seq"].as_i64() < w[1]["seq"].as_i64()),
        "seq must be strictly ordered"
    );

    let raw = body.to_string();
    for secret in [
        "PRIVATE_THOUGHT",
        "PRIVATE_ARG_TOKEN",
        "PRIVATE_RAW_OUTPUT",
        "PRIVATE_UNFINISHED",
        "PRIVATE_THOUGHT_ROW",
    ] {
        assert!(!raw.contains(secret), "must not leak {secret}: {raw}");
    }
    assert!(
        raw.contains("read_file"),
        "completed tool name must be kept: {raw}"
    );
}

#[test]
fn agy_r4_t06_cross_host_revoked_degraded_and_form_impersonation_never_fall_back_to_summary_ok() {
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_path_buf();
    let f = r4_fixture(&cwd_path);
    r4_write_cli_log(
        f._tmp.path(),
        "a",
        &format!(
            "{}\n",
            json!({"step_index":1,"type":"USER_INPUT","status":"DONE","content":"cli-body"})
        ),
    );

    // 错主机 → 409，不是 200 summary。
    let wrong_host = r4_scope(&f.st, "paired", "wrong-host", "agy:cli:100:17:a");
    assert_eq!(
        wrong_host.payload(200, 0, false, |_, _| true, |_, _| r4_view(17, "a")),
        Err(StatusCode::CONFLICT)
    );

    // 快照降级（瞬时不可用）→ 503，不是 200 summary。
    let mut degraded_st = r4_fixture(&cwd_path);
    degraded_st.st.fresh_session_snapshot = Box::new(|_| {
        let mut snap = crate::adapter::scan_bus::FreshSnapshot::from(SessionsResponse {
            sessions: vec![],
            total_count: 0,
            waiting_count: 0,
        });
        snap.degraded = true;
        snap
    });
    let d_scope = r4_scope(
        &degraded_st.st,
        "paired",
        "test-host-stable",
        "agy:cli:100:17:a",
    );
    assert_eq!(
        d_scope.payload(200, 0, false, |_, _| true, |_, _| r4_view(17, "a")),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );

    // 撤权 → 403，不是 200 summary。
    f.st.store.with(|c| revoke_device(c, "paired").unwrap());
    let revoked = r4_scope(&f.st, "paired", "test-host-stable", "agy:cli:100:17:a");
    assert_eq!(
        revoked.payload(200, 0, false, |_, _| true, |_, _| r4_view(17, "a")),
        Err(StatusCode::FORBIDDEN)
    );

    // App 冒充 CLI（同 SID 同 root，但落在 App 数据根、声明 App 形态）→ CLI 读取不能拿到 App 正文。
    let f2 = r4_fixture(&cwd_path);
    let app_log = f2
        ._tmp
        .path()
        .join(".gemini/antigravity/brain/a")
        .join(crate::monitor::antigravity::transcript::LOG);
    std::fs::create_dir_all(app_log.parent().unwrap()).unwrap();
    std::fs::write(&app_log, format!(
        "{}\n",
        json!({"step_index":1,"type":"USER_INPUT","status":"DONE","content":"app-only-secret","conversation_id":"a","execution_form":"app"})
    )).unwrap();
    let cli_scope = r4_scope(&f2.st, "paired", "test-host-stable", "agy:cli:100:17:a");
    let body = cli_scope
        .payload(200, 0, false, |_, _| true, |_, _| r4_view(17, "a"))
        .unwrap();
    assert!(
        body["messages"].as_array().unwrap().is_empty(),
        "App body must never be projected into CLI session"
    );
    assert_eq!(body["antigravity"]["capabilities"]["read"], json!(false));
    assert!(!body.to_string().contains("app-only-secret"));
}

#[cfg(unix)]
#[test]
fn agy_r4_t06_symlink_and_hardlink_transcript_do_not_unlock_verified_record() {
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_path_buf();
    for hardlink in [false, true] {
        let f = r4_fixture(&cwd_path);
        let home = f._tmp.path();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().join("foreign.jsonl");
        std::fs::write(&outside, format!("{}\n", json!({
            "step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","content":"LINKED_SECRET"
        }))).unwrap();
        let link_path = home
            .join(".gemini/antigravity-cli/brain/a")
            .join(crate::monitor::antigravity::transcript::LOG);
        std::fs::create_dir_all(link_path.parent().unwrap()).unwrap();
        if hardlink {
            std::fs::hard_link(&outside, &link_path).unwrap();
        } else {
            std::os::unix::fs::symlink(&outside, &link_path).unwrap();
        }
        let scope = r4_scope(&f.st, "paired", "test-host-stable", "agy:cli:100:17:a");
        let body = scope
            .payload(200, 0, false, |_, _| true, |_, _| r4_view(17, "a"))
            .unwrap();
        assert_eq!(
            body["messages"],
            json!([]),
            "symlink/hardlink transcript must not be read"
        );
        assert_eq!(body["antigravity"]["capabilities"]["read"], json!(false));
        assert_ne!(body["antigravity"]["readLevel"], json!("verified_record"));
        assert!(!body.to_string().contains("LINKED_SECRET"));
    }
}

#[test]
fn agy_r4_t06_late_frame_or_root_change_during_read_is_conflict() {
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_path_buf();
    let f = r4_fixture(&cwd_path);
    r4_write_cli_log(
        f._tmp.path(),
        "a",
        &format!(
            "{}\n",
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","content":"body"})
        ),
    );
    let scope = r4_scope(&f.st, "paired", "test-host-stable", "agy:cli:100:17:a");
    let calls = std::cell::Cell::new(0);
    let observe = |_, _| {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            r4_view(17, "a")
        } else {
            // 第二次观察窗口根已切走 → 前后复核不符，拒绝返回正文。
            r4_view(17, "other-root")
        }
    };
    assert_eq!(
        scope.payload(200, 0, false, |_, _| true, observe),
        Err(StatusCode::CONFLICT)
    );
}

#[test]
fn agy_r4_t06_preview_not_expanded_to_arbitrary_cwd_files() {
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().canonicalize().unwrap();
    let allowed = cwd_path.join("allowed.md");
    std::fs::write(&allowed, "allowed-body").unwrap();
    let unrelated = cwd_path.join("unrelated.txt");
    std::fs::write(&unrelated, "unrelated-body").unwrap();
    let f = r4_fixture(&cwd_path);
    let target = allowed.to_string_lossy().into_owned();
    r4_write_cli_log(
        f._tmp.path(),
        "a",
        &format!(
            "{}\n",
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","content":"see file","tool_calls":[{"name":"read_file","args":{"AbsolutePath":target}}]})
        ),
    );
    let scope = r4_scope(&f.st, "paired", "test-host-stable", "agy:cli:100:17:a");
    let observe = |_, _| r4_view(17, "a");

    // 已在该会话正式投影中出现的文件允许预览。
    let ok = scope.read_preview(&target, Arc::new(|| Ok(vec![])), observe);
    assert!(
        matches!(ok, Ok(FileReadOutcome::Found(ref b, _)) if b == b"allowed-body"),
        "projected file should be previewable, got Err status {:?}",
        ok.as_ref().err()
    );

    // 仅因为位于 cwd 下、但不属于本会话正式投影或已允许会话产物的文件不得预览。
    let bad = scope.read_preview("unrelated.txt", Arc::new(|| Ok(vec![])), observe);
    assert!(
        !matches!(bad, Ok(FileReadOutcome::Found(_, _))),
        "unprojected cwd file must not be previewable just because it sits in cwd (err={:?})",
        bad.as_ref().err()
    );
}

#[test]
fn agy_r4_t06_history_archive_never_reattaches_via_live_record_level() {
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_path_buf();
    let mut f = r4_fixture(&cwd_path);
    r4_write_cli_log(
        f._tmp.path(),
        "a",
        &format!(
            "{}\n",
            json!({"step_index":1,"type":"USER_INPUT","status":"DONE","content":"archive-body"})
        ),
    );
    f.sessions.lock().unwrap().clear();
    let cwd_for_archive = cwd_path.clone();
    f.st.archive_source = Box::new(move || {
        vec![crate::database::SessionArchiveRow {
            form: Some(ProcessForm::Cli),
            session_id: "agy:cli:100:a".into(),
            agent_type: "antigravity".into(),
            dsh_instance_id: None,
            project_path: cwd_for_archive.to_string_lossy().into_owned(),
            project_name: "fixture".into(),
            title: None,
            last_status: "idle".into(),
            first_seen: "first".into(),
            last_seen: "2026-12-25T00:00:00Z".into(),
            updated_at: "v1".into(),
        }]
    });
    let params: HashMap<String, String> = [
        ("form", "cli"),
        ("last_seen_at", "2026-12-25T00:00:00Z"),
        ("archive_version", "v1"),
        ("project_path", cwd_path.to_str().unwrap()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let scope = r4_scope(&f.st, "paired", "test-host-stable", "agy:cli:100:a");
    let body = scope.history(&params).unwrap();
    assert_eq!(body["antigravity"]["capabilities"]["send"], json!(false));
    assert!(body["antigravity"].get("control").is_none());
    assert_ne!(
        body["antigravity"]["readLevel"],
        json!("verified_live_target")
    );
    assert_ne!(body["antigravity"]["readLevel"], json!("verified_record"));
}
