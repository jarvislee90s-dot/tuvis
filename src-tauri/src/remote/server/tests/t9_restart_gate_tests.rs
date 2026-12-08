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
