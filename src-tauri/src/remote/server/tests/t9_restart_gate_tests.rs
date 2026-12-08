//! T9 round 4 Critical 1 的**端点级**回归：重启后仅有旧 DB 行 → GET 不发可写锚、
//! POST 拒绝；本进程用新鲜事件提交代际后才可写。零真实 ~/.tuvis 接触。

use super::*;

/// GET 在闸门未证明时不下发 anchor / batchSupported=false（前端只读），
/// 本进程证明后恢复可写锚（同一份 DB 行，仅闸门状态不同）。
#[tokio::test]
async fn question_get_with_old_db_row_after_restart_is_read_only_until_generation_proven() {
    let sid = "t9-r4-get-restart";
    let (mut state, _fake, _) = stage_rig(vec![screen_fixtures::multi_option_focus()], false);
    Arc::get_mut(&mut state).unwrap().fresh_session_snapshot = Box::new(move |_| {
        let session = inj_sess(
            sid,
            crate::session::AgentType::Claude,
            357,
            crate::session::SessionStatus::Waiting,
        );
        crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
            sessions: vec![session],
            total_count: 1,
            waiting_count: 1,
        })
    });
    // 仅写旧 DB 行，不经 mark_question（它会自动登记证明）——模拟重启后的老库。
    state.store.with(|conn| {
        crate::database::dao::question_wait::mark(
            conn,
            "claude",
            sid,
            1_000,
            "等待回答",
            Some(Q_SINGLE_PAYLOAD),
        )
    });
    crate::monitor::hooks::reset_pending_clear_blocks_for_test();
    assert!(!crate::monitor::hooks::has_generation_proof(sid));

    let app = router(state.clone());
    let get = app
        .clone()
        .oneshot(req(
            "GET",
            "/m/api/v1/session-question?session_id=t9-r4-get-restart",
            Some("mam_device=mm"),
            None,
        ))
        .await
        .unwrap();
    let info: serde_json::Value = serde_json::from_str(&body_string(get).await).unwrap();
    assert!(
        info["questionnaireAnchor"].is_null() && info["questionId"].is_null(),
        "重启后旧行不得签发可写锚，实际: {info}"
    );
    assert_eq!(info["batchSupported"], false);
    assert_eq!(info["available"], true, "卡仍可见，只是只读");

    // 本进程新鲜事件提交 → 绑定证明 → 同一份 DB 行恢复可写锚
    let instance = state.store.with(|conn| {
        crate::database::dao::question_wait::instance_payload_of(conn, "claude", sid)
            .map(|(id, _)| id)
            .unwrap_or_default()
    });
    crate::monitor::hooks::seed_generation_proof("claude", sid, "mark", &instance);
    let get2 = app
        .oneshot(req(
            "GET",
            "/m/api/v1/session-question?session_id=t9-r4-get-restart",
            Some("mam_device=mm"),
            None,
        ))
        .await
        .unwrap();
    let info2: serde_json::Value = serde_json::from_str(&body_string(get2).await).unwrap();
    assert!(info2["questionnaireAnchor"].is_string(), "证明后必须签发锚");
    assert_eq!(info2["batchSupported"], true);
}

/// POST 在闸门未证明时拒绝（generation_unproven），零按键；证明后可发键。
#[tokio::test]
async fn batch_post_with_old_db_row_after_restart_sends_no_key() {
    let sid = "t9-r4-post-restart";
    let (mut state, fake, _) = stage_rig(vec![screen_fixtures::multi_option_focus()], false);
    Arc::get_mut(&mut state).unwrap().fresh_session_snapshot = Box::new(move |_| {
        let session = inj_sess(
            sid,
            crate::session::AgentType::Claude,
            357,
            crate::session::SessionStatus::Waiting,
        );
        crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
            sessions: vec![session],
            total_count: 1,
            waiting_count: 1,
        })
    });
    state.store.with(|conn| {
        crate::database::dao::question_wait::mark(
            conn,
            "claude",
            sid,
            1_000,
            "等待回答",
            Some(Q_SINGLE_PAYLOAD),
        )
    });
    // 先用本进程证明拿一次 GET，**取得重启前真实有效锚**，再重置闸门模拟重启。
    let real_anchor = {
        let inst = state.store.with(|conn| {
            crate::database::dao::question_wait::instance_payload_of(conn, "claude", sid)
                .map(|(id, _)| id)
                .unwrap_or_default()
        });
        crate::monitor::hooks::seed_generation_proof("claude", sid, "mark", &inst);
        let app0 = router(state.clone());
        let r = app0
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=t9-r4-post-restart",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let info: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        info["questionnaireAnchor"].as_str().unwrap().to_string()
    };
    crate::monitor::hooks::reset_pending_clear_blocks_for_test();

    // 直接调 _in 缝（events_dir 为 tempdir，零真实路径）
    let temp = tempfile::tempdir().unwrap();
    let request = crate::inject::question::BatchSubmitRequest {
        session_id: sid.to_string(),
        question_id: real_anchor.clone(),
        questionnaire_anchor: real_anchor,
        answers: vec![crate::inject::question::BatchAnswer {
            question_index: 0,
            selected_index: Some(0),
            selected_indices: vec![],
            free_text: None,
        }],
    };
    let events_dir = temp.path().to_path_buf();
    let app =
        axum::Router::new().route(
            "/m/api/v1/session-question/submit-batch",
            axum::routing::post(
                move |headers: axum::http::HeaderMap,
                      axum::Json(request): axum::Json<
                    crate::inject::question::BatchSubmitRequest,
                >| {
                    let state = state.clone();
                    let events_dir = events_dir.clone();
                    async move {
                        crate::remote::api::session_question_submit_batch_in(
                            state, headers, request, events_dir,
                        )
                        .await
                    }
                },
            ),
        );
    let body = serde_json::to_string(&request).unwrap();
    let response = app
        .oneshot(req(
            "POST",
            "/m/api/v1/session-question/submit-batch",
            Some("mam_device=mm"),
            Some(&body),
        ))
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&body_string(response).await).unwrap();
    assert_eq!(result["status"], "rejected");
    assert_eq!(result["reasonCode"], "generation_unproven");
    assert!(fake.recorded_keys().is_empty() && fake.recorded().is_empty());
}


/// **真实 OpenCode SQLite 全链**：GET 用真实原生 pending 证据签锚 → POST 走批量发键 →
/// 把同一 part 置为终态 → 再次 POST 零发键（anchor 不再签发 / 严格原生判据拒绝）。
#[tokio::test]
async fn opencode_real_sqlite_get_anchor_post_keys_then_terminal_zero_write() {
    const SID: &str = "oc-real-flow";
    let payload = r#"{"questions":[{"header":"H","question":"Q?","options":[{"label":"A"},{"label":"B"}]}]}"#;
    // 真实临时 home + opencode.db（v2 schema）
    let temp = tempfile::tempdir().unwrap();
    let db_dir = temp.path().join(".local").join("share").join("opencode");
    std::fs::create_dir_all(&db_dir).unwrap();
    let db = rusqlite::Connection::open(db_dir.join("opencode.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY);
         CREATE TABLE session_message (
             session_id TEXT NOT NULL, seq INTEGER NOT NULL,
             type TEXT NOT NULL, data TEXT NOT NULL, time_created INTEGER
         );",
    )
    .unwrap();
    let assistant = |status: &str| {
        serde_json::json!({
            "content": [{
                "type": "tool", "id": "prt_flow", "name": "question",
                "state": {"status": status, "input": serde_json::from_str::<serde_json::Value>(payload).unwrap()},
            }]
        })
        .to_string()
    };
    db.execute(
        "INSERT INTO session_message (session_id, seq, type, data, time_created) VALUES (?1, 1, 'assistant', ?2, 1)",
        rusqlite::params![SID, assistant("pending")],
    )
    .unwrap();
    let _native_home = scopeguard_set_native_home(temp.path().to_path_buf());

    // state：opencode 会话 + 展示源提供同一实例
    let (mut state, fake, _) = stage_rig(vec![screen_fixtures::multi_option_focus()], false);
    Arc::get_mut(&mut state).unwrap().fresh_session_snapshot = Box::new(move |_| {
        let session = inj_sess(
            SID,
            crate::session::AgentType::OpenCode,
            271,
            crate::session::SessionStatus::Waiting,
        );
        crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
            sessions: vec![session],
            total_count: 1,
            waiting_count: 1,
        })
    });
    attach_native_question_display_only(&mut state, SID, payload, "opencode:part:prt_flow");

    let app = router(state.clone());
    let get = app
        .clone()
        .oneshot(req(
            "GET",
            "/m/api/v1/session-question?session_id=oc-real-flow",
            Some("mam_device=mm"),
            None,
        ))
        .await
        .unwrap();
    let info: serde_json::Value = serde_json::from_str(&body_string(get).await).unwrap();
    let anchor = info["questionnaireAnchor"]
        .as_str()
        .expect("真实原生 pending 必须签锚")
        .to_string();
    assert_eq!(info["batchSupported"], true, "{info}");

    // 批量 POST：发键（fake 终端按脚本推屏）
    let body = serde_json::json!({
        "sessionId": SID, "questionId": anchor, "questionnaireAnchor": anchor,
        "answers": [{"questionIndex": 0, "selectedIndex": 0}]
    })
    .to_string();
    let post = app
        .clone()
        .oneshot(req(
            "POST",
            "/m/api/v1/session-question/submit-batch",
            Some("mam_device=mm"),
            Some(&body),
        ))
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&body_string(post).await).unwrap();
    // 发键路径要么提交成功、要么因展示屏不可用停住；两者都不得是四元组/原生误放行
    assert!(
        matches!(result["status"].as_str(), Some("submitted") | Some("stopped")),
        "{result}"
    );

    // 终态：同一 part → completed
    db.execute(
        "UPDATE session_message SET data = ?1 WHERE session_id = ?2",
        rusqlite::params![assistant("completed"), SID],
    )
    .unwrap();
    // 严格原生证据必须消失
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", SID, 40),
        None,
        "终态必须只读"
    );
    // 终态后再次 POST：零发键（generation_unproven / anchor_unverifiable）
    let keys_before = fake.recorded_keys().len();
    let post2 = app
        .oneshot(req(
            "POST",
            "/m/api/v1/session-question/submit-batch",
            Some("mam_device=mm"),
            Some(&body),
        ))
        .await
        .unwrap();
    let result2: serde_json::Value = serde_json::from_str(&body_string(post2).await).unwrap();
    assert_eq!(result2["status"], "rejected", "{result2}");
    assert_eq!(fake.recorded_keys().len(), keys_before, "终态后零发键");
}

/// 测试作用域内设置/恢复原生 home 覆写与证据覆盖（Drop 时恢复，避免跨用例泄漏）。
fn scopeguard_set_native_home(home: std::path::PathBuf) -> impl Drop {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            crate::remote::content::set_native_home_for_test(None);
            crate::remote::content::set_native_evidence_override_for_test(None);
        }
    }
    crate::remote::content::set_native_home_for_test(Some(home));
    crate::remote::content::set_native_evidence_override_for_test(None);
    Guard
}
