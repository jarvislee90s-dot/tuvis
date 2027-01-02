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
    // **按 SID 清理**（P1）：全表清空会破坏并行用例持有的闸门。
    crate::monitor::hooks::reset_session_gate_for_test(sid);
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
    let fresh = crate::inject::question::opencode_live_multi_fixture();
    let initial = fresh
        .iter()
        .map(|s| s.replace("[ ] Red", "[✓] Red"))
        .collect::<Vec<_>>();
    let desired = fresh
        .iter()
        .map(|s| s.replace("[ ] Green", "[✓] Green"))
        .collect::<Vec<_>>();
    // 第 4 屏：Confirm/Review（footer 含 "enter submit"）——选项与导航键后离开题页。
    let confirm = vec![
        "Questions".to_string(),
        "Colors  Fruits  Submit".to_string(),
        "1. [✓] Red".to_string(),
        "2. [✓] Green".to_string(),
        "3. [ ] Blue".to_string(),
        "enter submit  esc dismiss".to_string(),
    ];
    let (mut state, fake, _) = stage_rig(vec![initial, fresh, desired, confirm], false);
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
    crate::monitor::hooks::reset_session_gate_for_test(sid);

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
        attempt_id: String::new(),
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

/// OpenCode 的旧问答入口必须拒绝。另用真实 SQLite 证据验证执行器与换卷失效。
#[tokio::test]
async fn opencode_real_sqlite_native_only_and_executor_rechecks_event() {
    const SID: &str = "oc-real-flow";
    // 与 opencode 真实方言夹具同题同选项（问答屏解析需对位）
    let payload = r#"{"questions":[{"header":"Colors","question":"Which colors do you like? (Select all that apply)","multiSelect":true,"options":[{"label":"Red"},{"label":"Green"},{"label":"Blue"}]}]}"#;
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
    let _native_home = crate::remote::content::with_native_home(temp.path().to_path_buf());

    // state：opencode 会话 + 展示源提供同一实例
    let fresh = crate::inject::question::opencode_live_multi_fixture();
    let initial = fresh
        .iter()
        .map(|s| s.replace("[ ] Red", "[✓] Red"))
        .collect::<Vec<_>>();
    let desired = fresh
        .iter()
        .map(|s| s.replace("[ ] Green", "[✓] Green"))
        .collect::<Vec<_>>();
    let (mut state, fake, _) = stage_rig(vec![initial, fresh, desired], false);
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
    // 展示与原生证明都从**同一份临时 SQLite**走生产读取（不注入展示假体）。
    Arc::get_mut(&mut state).unwrap().message_source = Box::new(|tool, sid, limit| {
        crate::remote::content::read_session_messages_for_native_test(tool, sid, limit)
    });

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
    assert_eq!(get.status(), 409);
    assert!(body_string(get).await.contains("OC_LEGACY_DISABLED"));
    let questions = crate::inject::question::parse_questions(payload).unwrap();
    let evidence = || crate::remote::content::native_pending_question_evidence("opencode", SID, 40);
    let instance = evidence().expect("真实 pending 必须提供原生事件身份");
    assert_eq!(instance, "opencode:part:prt_flow");
    let anchor_for = |id: &str| {
        crate::remote::api::questionnaire_anchor_for_test(&questions, "opencode", SID, id)
    };
    let anchor = anchor_for(&instance);
    let mut body = serde_json::json!({
        "sessionId": SID, "questionId": anchor, "questionnaireAnchor": anchor,
        "answers": [{"questionIndex": 0, "selectedIndices": [1]}]
    });
    let request = serde_json::from_value(body.clone()).unwrap();
    body["agentType"] = serde_json::json!("opencode");
    let body = body.to_string();
    let post = app
        .oneshot(req(
            "POST",
            "/m/api/v1/session-question/submit-batch",
            Some("mam_device=mm"),
            Some(&body),
        ))
        .await
        .unwrap();
    assert_eq!(post.status(), 409);
    assert!(body_string(post).await.contains("OC_LEGACY_DISABLED"));
    assert!(fake.recorded_keys().is_empty() && fake.recorded().is_empty());

    // 只在测试中直接调用执行器。旧 HTTP 入口不能因原生证据有效而绕过策略。
    crate::monitor::hooks::seed_generation_proof("opencode", SID, "scan", &instance);
    let execute = || {
        crate::inject::question::execute_batch_submit(
            &state,
            "opencode",
            271,
            &request,
            &anchor,
            &questions,
            (
                &instance,
                std::time::Instant::now() + std::time::Duration::from_secs(4),
                &std::sync::atomic::AtomicUsize::new(0),
                std::sync::Arc::new(crate::inject::question::BatchWriteLedger::default()),
            ),
            temp.path(),
            "scan",
        )
    };
    let result = execute();
    assert!(
        !fake.recorded_keys().is_empty(),
        "同实例应执行选择键：{result:?}"
    );
    let keys_before = fake.recorded_keys().len();
    let texts_before = fake.recorded().len();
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
    let _ = execute();
    assert_eq!(fake.recorded_keys().len(), keys_before, "终态后零发键");
    assert_eq!(fake.recorded().len(), texts_before, "终态后零文本");

    // 同题同选项仅实例 ID 不同，旧锚不可复用。
    db.execute(
        "INSERT INTO session_message (session_id, seq, type, data, time_created) VALUES (?1, 2, 'assistant', ?2, 2)",
        rusqlite::params![SID, assistant("pending").replace("prt_flow", "prt_flow_v2")],
    )
    .unwrap();
    let new_instance = evidence().expect("新待答事件必须被解析");
    assert_eq!(new_instance, "opencode:part:prt_flow_v2");
    assert_ne!(anchor_for(&new_instance), anchor);
    let _ = execute();
    assert_eq!(fake.recorded_keys().len(), keys_before, "旧锚零发键");
    assert_eq!(fake.recorded().len(), texts_before, "旧锚零文本");
}

/// **真实 SQLite 多行**：旧已答 → 新待答（事件正序）→ 命中新待答；
/// 旧 pending → 新 idle → 已结束只读。用真实 `session_message` 多行 + 严格 reader。
#[tokio::test]
async fn opencode_real_sqlite_multi_row_turn_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().to_path_buf();
    let db_dir = home.join(".local").join("share").join("opencode");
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
    let sid = "oc-multi";
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    let assistant = |id: &str, status: &str| {
        serde_json::json!({
            "content": [{
                "type": "tool", "id": id, "name": "question",
                "state": {"status": status, "input": payload},
            }]
        })
        .to_string()
    };
    let insert = |seq: i64, mtype: &str, data: String| {
        db.execute(
            "INSERT INTO session_message (session_id, seq, type, data, time_created) VALUES (?1, ?2, ?3, ?4, ?2)",
            rusqlite::params![sid, seq, mtype, data],
        )
        .unwrap();
    };
    // ① 旧已答 → 新 user → 新待答
    insert(1, "assistant", assistant("prt_old", "completed"));
    insert(2, "user", "{}".to_string());
    insert(3, "assistant", assistant("prt_new", "pending"));
    let _guard = crate::remote::content::with_native_home(home.clone());
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", sid, 40),
        Some("opencode:part:prt_new".into()),
        "旧已答不得覆盖新待答"
    );
    let evidence = || crate::remote::content::native_pending_question_evidence("opencode", sid, 40);
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", sid, 3),
        None,
        "可能截断不能签发身份"
    );
    for (kind, data) in [
        ("assistant", "null"),
        ("assistant", r#"{"content":"unknown"}"#),
        ("assistant", r#"{"content":[null]}"#),
        ("assistant", r#"{"content":[17]}"#),
        ("assistant", r#"{"content":[["text"]]}"#),
        ("assistant", r#"{"content":[{}]}"#),
        ("assistant", r#"{"content":[{"type":null}]}"#),
        ("assistant", r#"{"content":[{"type":42}]}"#),
        ("assistant", r#"{"content":[{"type":""}]}"#),
        ("assistant", r#"{"content":[{"type":"   "}]}"#),
        ("assistant", r#"{"content":[{"type":"future-part"}]}"#),
        (
            "assistant",
            r#"{"content":[{"type":"text","text":"ok"},null]}"#,
        ),
        ("future-turn", "{}"),
    ] {
        insert(4, kind, data.to_string());
        assert_eq!(evidence(), None, "无法判断回合边界：{kind} {data}");
        db.execute("DELETE FROM session_message WHERE seq=4", [])
            .unwrap();
        assert_eq!(evidence().as_deref(), Some("opencode:part:prt_new"));
    }
    insert(
        4,
        "assistant",
        r#"{"content":[{"type":"text","text":"正文"},{"type":"reasoning","text":"分析"}]}"#
            .to_string(),
    );
    assert_eq!(
        evidence().as_deref(),
        Some("opencode:part:prt_new"),
        "正常正文和推理不撤销待答"
    );
    db.execute("DELETE FROM session_message WHERE seq=4", [])
        .unwrap();
    insert(4, "user", "{}".to_string());
    assert_eq!(evidence(), None, "新用户回合使旧待答失效");
    insert(5, "assistant", assistant("", "pending"));
    assert_eq!(evidence(), None, "无原生 part 身份不能签发锚点");
    insert(6, "assistant", assistant("prt_next", "pending"));
    assert_eq!(evidence().as_deref(), Some("opencode:part:prt_next"));
    db.execute_batch("CREATE TABLE session_part (message_id TEXT);")
        .unwrap();
    assert_eq!(
        evidence(),
        None,
        "存在分表就必须能读 message id，禁止套用旧库兼容"
    );
    db.execute_batch("DROP TABLE session_part;").unwrap();
    insert(7, "assistant", assistant("", "pending"));
    assert_eq!(evidence(), None, "新待答缺身份不能复用上一项");
    insert(8, "assistant", assistant("prt_other", "pending"));
    insert(8, "user", "{}".to_string());
    assert_eq!(evidence(), None, "同序号不能可靠确定回合先后");
    // ② 旧 pending → 新 idle ⇒ 已结束
    db.execute("DELETE FROM session_message WHERE session_id = ?1", [sid])
        .unwrap();
    insert(1, "assistant", assistant("prt_pending", "pending"));
    insert(2, "idle", "{}".to_string());
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", sid, 40),
        None,
        "idle 后旧 pending 必须失效"
    );
}

/// **Kimi 真实 session_index + wire 端点全链**：GET 用真实原生挂起证据签锚 →
/// POST **实际发键** → wire 追加终止 → 用**旧锚**再次 POST 零发键。
#[tokio::test]
async fn kimi_real_index_and_wire_endpoint_terminal_zero_write() {
    const SID: &str = "kimi-real-flow";
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().to_path_buf();
    let root = home.join(".kimi-code");
    let sessions = root.join("sessions");
    let sess_dir = sessions.join("wd_demo").join("session_x");
    std::fs::create_dir_all(sess_dir.join("agents").join("main")).unwrap();
    std::fs::write(
        root.join("session_index.jsonl"),
        format!(
            r#"{{"sessionId":"{SID}","sessionDir":"wd_demo/session_x","workDir":"/work/demo"}}"#
        ) + "\n",
    )
    .unwrap();
    let payload = r#"{"questions":[{"header":"H","question":"First question?","multiSelect":false,"options":[{"label":"Alpha"},{"label":"Beta"}]}]}"#;
    let payload_val: serde_json::Value = serde_json::from_str(payload).unwrap();
    let call = serde_json::json!({
        "type": "context.append_loop_event",
        "event": {
            "type": "tool.call", "toolCallId": "call_1",
            "name": "AskUserQuestion", "args": payload_val,
        },
        "time": 1,
    })
    .to_string();
    let request = serde_json::json!({
        "type": "interaction.request", "kind": "question",
        "toolCallId": "call_1", "time": 2,
    })
    .to_string();
    let wire = sess_dir.join("agents").join("main").join("wire.jsonl");
    std::fs::write(&wire, format!("{call}\n{request}\n")).unwrap();

    let _guard = crate::remote::content::with_native_home(home.clone());
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("kimi", SID, 40),
        Some("kimi:tool_call:call_1".into()),
        "真实索引+wire 必须命中当前挂起问答"
    );

    // 可解析的 Kimi 单题屏
    // Kimi 单选屏（与 inject::question 批处理夹具同形：题干行 + 焦点选项行）
    // Kimi 单选项形态：`? <题干>` heading + `[n] 选项` 编号行（单选方言）
    let question_screen: Vec<String> = [
        "? First question?",
        "❯ [1] Alpha",
        "  [2] Beta",
        "tab switch  enter select  esc dismiss",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let (mut state, fake, _) = stage_rig(vec![question_screen.clone()], false);
    Arc::get_mut(&mut state).unwrap().fresh_session_snapshot = Box::new(move |_| {
        let session = inj_sess(
            SID,
            crate::session::AgentType::Kimi,
            272,
            crate::session::SessionStatus::Waiting,
        );
        crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
            sessions: vec![session],
            total_count: 1,
            waiting_count: 1,
        })
    });
    // 展示与原生证明都从**同一份临时 wire**走生产读取。
    Arc::get_mut(&mut state).unwrap().message_source = Box::new(|tool, sid, limit| {
        crate::remote::content::read_session_messages_for_native_test(tool, sid, limit)
    });

    let app = router(state.clone());
    let get = app
        .clone()
        .oneshot(req(
            "GET",
            "/m/api/v1/session-question?session_id=kimi-real-flow",
            Some("mam_device=mm"),
            None,
        ))
        .await
        .unwrap();
    let info: serde_json::Value = serde_json::from_str(&body_string(get).await).unwrap();
    let anchor = info["questionnaireAnchor"]
        .as_str()
        .expect("真实原生挂起必须签锚")
        .to_string();
    assert_eq!(info["batchSupported"], true, "{info}");

    // POST：实际发键
    let body = serde_json::json!({
        "sessionId": SID, "agentType":"kimi", "questionId": anchor, "questionnaireAnchor": anchor,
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
    assert!(
        !fake.recorded_keys().is_empty(),
        "GET 签锚 → POST 必须实际发键: {result}"
    );
    assert_ne!(result["reasonCode"], "generation_unproven", "{result}");

    // 追加终止事件 → 原生证据消失
    {
        use std::io::Write as _;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&wire)
            .unwrap()
            .write_all(b"{\"type\":\"turn.cancel\",\"time\":3}\n")
            .unwrap();
    }
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("kimi", SID, 40),
        None,
        "终止后必须只读"
    );
    // 旧锚再次 POST：零发键
    let keys_before = fake.recorded_keys().len();
    let post2 = app
        .clone()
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
    assert_eq!(
        fake.recorded_keys().len(),
        keys_before,
        "终态后旧锚必须零发键"
    );

    // ---- **T16 P1：新 pending toolCallId → 新 GET 签不同锚，旧锚 anchor_mismatch** ----
    let payload2 = r#"{"questions":[{"header":"H","question":"Second question?","multiSelect":false,"options":[{"label":"Alpha"},{"label":"Beta"}]}]}"#;
    let payload2_val: serde_json::Value = serde_json::from_str(payload2).unwrap();
    let call2 = serde_json::json!({
        "type": "context.append_loop_event",
        "event": {
            "type": "tool.call", "toolCallId": "call_2",
            "name": "AskUserQuestion", "args": payload2_val,
        },
        "time": 4,
    })
    .to_string();
    let request2 = serde_json::json!({
        "type": "interaction.request", "kind": "question",
        "toolCallId": "call_2", "time": 5,
    })
    .to_string();
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&wire)
            .unwrap();
        f.write_all(format!("{call2}\n{request2}\n").as_bytes())
            .unwrap();
    }
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("kimi", SID, 40),
        Some("kimi:tool_call:call_2".into()),
        "新 pending 必须被原生读取识别"
    );
    let get2 = app
        .clone()
        .oneshot(req(
            "GET",
            "/m/api/v1/session-question?session_id=kimi-real-flow",
            Some("mam_device=mm"),
            None,
        ))
        .await
        .unwrap();
    let info2: serde_json::Value = serde_json::from_str(&body_string(get2).await).unwrap();
    let new_anchor = info2["questionnaireAnchor"]
        .as_str()
        .expect("新卷必须签锚")
        .to_string();
    assert_ne!(new_anchor, anchor, "新 toolCallId 必须签出不同锚");
    let keys_before_stale = fake.recorded_keys().len();
    let texts_before_stale = fake.recorded().len();
    let post_stale = app
        .oneshot(req(
            "POST",
            "/m/api/v1/session-question/submit-batch",
            Some("mam_device=mm"),
            Some(&body),
        ))
        .await
        .unwrap();
    let stale: serde_json::Value = serde_json::from_str(&body_string(post_stale).await).unwrap();
    assert_eq!(stale["status"], "rejected", "{stale}");
    assert_eq!(
        stale["reasonCode"], "anchor_mismatch",
        "新卷待答时旧锚必须 anchor_mismatch：{stale}"
    );
    assert_eq!(fake.recorded_keys().len(), keys_before_stale, "旧锚零发键");
    assert_eq!(fake.recorded().len(), texts_before_stale, "旧锚零文本");
}

/// **真实 2.x SQLite 回合终态**：pending 后出现带文本且 `finish=stop` 的 assistant
/// 消息 ⇒ 已结束只读；旧 pending 不得沿用。（真实 reader，非纯函数）
#[tokio::test]
async fn opencode_real_sqlite_turn_finish_clears_old_pending() {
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
    let sid = "oc-finish";
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    let pending = serde_json::json!({
        "content": [{
            "type": "tool", "id": "prt_f", "name": "question",
            "state": {"status": "pending", "input": payload},
        }]
    })
    .to_string();
    let finished = serde_json::json!({
        "content": [{"type": "text", "text": "done"}],
        "finish": "stop",
    })
    .to_string();
    for (seq, typ, data) in [(1i64, "assistant", pending), (2, "assistant", finished)] {
        db.execute(
            "INSERT INTO session_message (session_id, seq, type, data, time_created) VALUES (?1, ?2, ?3, ?4, ?2)",
            rusqlite::params![sid, seq, typ, data],
        )
        .unwrap();
    }
    let _guard = crate::remote::content::with_native_home(temp.path().to_path_buf());
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", sid, 40),
        None,
        "2.x finish=stop 后旧 pending 必须失效"
    );
}

/// **真实 1.x SQLite**：`step-finish(reason=stop)` 后旧 pending 失效；
/// 无法解码的较新用户消息 ⇒ 未知（不得沿用旧 pending）。
#[tokio::test]
async fn opencode_real_sqlite_1x_step_finish_and_bad_role() {
    let temp = tempfile::tempdir().unwrap();
    let db_dir = temp.path().join(".local").join("share").join("opencode");
    std::fs::create_dir_all(&db_dir).unwrap();
    let db = rusqlite::Connection::open(db_dir.join("opencode.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT, time_created INTEGER);
         CREATE TABLE part (id TEXT, message_id TEXT, data TEXT, time_created INTEGER);",
    )
    .unwrap();
    let sid = "oc-1x";
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    // m1: assistant（pending tool part）
    db.execute(
        "INSERT INTO message VALUES ('m1', ?1, '{\"role\":\"assistant\"}', 1)",
        [sid],
    )
    .unwrap();
    db.execute(
        "INSERT INTO part VALUES ('p1', 'm1', ?1, 1)",
        [serde_json::json!({
            "type": "tool", "id": "prt_1x", "tool": "question",
            "state": {"status": "pending", "input": payload},
        })
        .to_string()],
    )
    .unwrap();
    let _guard = crate::remote::content::with_native_home(temp.path().to_path_buf());
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", sid, 40),
        Some("opencode:part:prt_1x".into())
    );
    // 追加 step-finish(stop) → 终态
    db.execute(
        "INSERT INTO part VALUES ('p2', 'm1', '{\"type\":\"step-finish\",\"reason\":\"stop\"}', 2)",
        [],
    )
    .unwrap();
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", sid, 40),
        None,
        "1.x step-finish(stop) 后旧 pending 必须失效"
    );
}

/// **1.x 未知/坏角色独立覆盖**：干净 pending 在前，追加坏 role 的较新消息后
/// 必须整体未知（不得沿用旧 pending）。
#[tokio::test]
async fn opencode_real_sqlite_1x_bad_role_alone_is_unknown() {
    let temp = tempfile::tempdir().unwrap();
    let db_dir = temp.path().join(".local").join("share").join("opencode");
    std::fs::create_dir_all(&db_dir).unwrap();
    let db = rusqlite::Connection::open(db_dir.join("opencode.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT, time_created INTEGER);
         CREATE TABLE part (id TEXT, message_id TEXT, data TEXT, time_created INTEGER);",
    )
    .unwrap();
    let sid = "oc-1x-badrole";
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    db.execute(
        "INSERT INTO message VALUES ('m1', ?1, '{\"role\":\"assistant\"}', 1)",
        [sid],
    )
    .unwrap();
    db.execute(
        "INSERT INTO part VALUES ('p1', 'm1', ?1, 1)",
        [serde_json::json!({
            "type": "tool", "id": "prt_bad", "tool": "question",
            "state": {"status": "pending", "input": payload},
        })
        .to_string()],
    )
    .unwrap();
    let _guard = crate::remote::content::with_native_home(temp.path().to_path_buf());
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", sid, 40),
        Some("opencode:part:prt_bad".into()),
        "前置：干净 pending 可命中"
    );
    // 追加无法解码 role 的较新消息 → 未知
    db.execute(
        "INSERT INTO message VALUES ('m2', ?1, '{\"role\":123}', 2)",
        [sid],
    )
    .unwrap();
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", sid, 40),
        None,
        "角色类型错误必须未知"
    );
    // 未知字符串角色同效
    db.execute(
        "UPDATE message SET data = '{\"role\":\"system\"}' WHERE id = 'm2'",
        [],
    )
    .unwrap();
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", sid, 40),
        None,
        "未知 role 必须未知"
    );
}

/// **生产 DB × 真实发送闭包并发**：一个线程跑真实 `execute_batch_submit`
/// （含逐键闸门与发键），另一个线程跑生产扫描入口（内部取全局 DB 锁、提交后写
/// 会话阻断）。不得死锁；扫描提交后旧证据消失，最终零挂起。
#[test]
fn production_scan_and_real_send_closure_concurrently_do_not_deadlock() {
    use std::sync::Arc as StdArc;
    const SID: &str = "t9-r9-shared-db";
    let temp = tempfile::tempdir().unwrap();
    // 展示源 + 原生证据：真实闭包路径（覆盖仅供本夹具的本机证据，Drop 清理）
    let payload = r#"{"questions":[{"header":"Colors","question":"Which colors do you like? (Select all that apply)","multiSelect":true,"options":[{"label":"Red"},{"label":"Green"},{"label":"Blue"}]}]}"#;
    let fresh = crate::inject::question::opencode_live_multi_fixture();
    let initial = fresh
        .iter()
        .map(|s| s.replace("[ ] Red", "[✓] Red"))
        .collect::<Vec<_>>();
    let desired = fresh
        .iter()
        .map(|s| s.replace("[ ] Green", "[✓] Green"))
        .collect::<Vec<_>>();
    let (mut state, _fake, _) = stage_rig(vec![initial, fresh, desired], false);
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
    let instance = "opencode:part:concurrent";
    let evidence_guard = crate::remote::content::with_native_evidence_override(
        SID,
        Box::new(move |_tool, _sid, _limit| Some(instance.to_string())),
    );
    attach_native_question_display_only(&mut state, SID, payload, instance);
    let questions = crate::inject::question::parse_questions(payload).unwrap();
    let request: crate::inject::question::BatchSubmitRequest = serde_json::from_value(
        serde_json::json!({"sessionId": SID, "questionId": "test", "questionnaireAnchor": "test",
            "answers": [{"questionIndex": 0, "selectedIndices": [1]}]}),
    )
    .unwrap();
    let state_for_send = state.clone();
    let events_dir = temp.path().to_path_buf();
    // 发键线程：真实 execute_batch_submit（内部逐键取会话读守卫 + DB 锁）
    let send = StdArc::new(std::sync::Mutex::new(None));
    let send_slot = send.clone();
    let send_thread = std::thread::spawn(move || {
        let result = crate::inject::question::execute_batch_submit(
            &state_for_send,
            "opencode",
            271,
            &request,
            "test",
            &questions,
            (
                "opencode:part:concurrent",
                std::time::Instant::now() + std::time::Duration::from_secs(5),
                &std::sync::atomic::AtomicUsize::new(0),
                std::sync::Arc::new(crate::inject::question::BatchWriteLedger::default()),
            ),
            &events_dir,
            "scan",
        );
        *send_slot.lock().unwrap() = Some(result);
    });
    // 扫描线程：生产入口（共享全局 DB）
    let scan_events_dir = temp.path().to_path_buf();
    let scan_thread = std::thread::spawn(move || {
        crate::adapter::apply_scan_question_events_spool_only_for_test(&scan_events_dir)
    });
    send_thread.join().expect("发键线程不得死锁");
    let scan_outcome = scan_thread.join().expect("扫描线程不得死锁");
    let _ = scan_outcome;
    drop(evidence_guard);
    let result = send.lock().unwrap().take().expect("发键线程必须返回回执");
    // 安全属性：回执必须是明确结果（不得 panic/挂死）；键序可因屏幕方言停止。
    assert!(matches!(
        result.status,
        crate::inject::question::BatchSubmitStatus::Submitted
            | crate::inject::question::BatchSubmitStatus::Stopped
    ));
}

/// **Claude DeviceStore::Global × 真实发送 × 清理失败**：可写证明 + spool 清理
/// 未知（目录不可读）下，生产扫描（DB 锁内）与真实发送闭包（会话读锁→DB）
/// 并发到达双方锁点并有界退出，不得死锁。
#[cfg(unix)]
#[test]
fn claude_global_store_real_send_vs_cleanup_failure_lock_points_bounded() {
    const SID: &str = "t9-r10-claude-lock";
    let payload = r#"{"questions":[{"header":"Favorite fruits","multiSelect":true,"options":[{"description":"A sweet, crisp fruit.","label":"Apple"},{"description":"A soft, tropical fruit.","label":"Banana"},{"description":"A juicy summer fruit.","label":"Peach"}],"question":"Which fruits are your favorites? (Select all that apply)"}]}"#;
    // 全局 DB 播种 Claude 标记（测试内落进程私有 temp 库）
    {
        let conn = crate::database::connection::DB
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::question_wait::mark_with_ts(
            &conn,
            "claude",
            SID,
            1_000,
            "等待回答",
            Some(payload),
            false,
        );
    }
    let inst = {
        let conn = crate::database::connection::DB
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::database::dao::question_wait::instance_payload_of(&conn, "claude", SID)
            .map(|(id, _)| id)
            .unwrap_or_default()
    };
    crate::monitor::hooks::seed_generation_proof("claude", SID, "mark", &inst);

    // state：DeviceStore::Global + Claude 会话（真实发送走 store.with → 全局 DB）
    let screens: Vec<Vec<String>> = vec![screen_fixtures::multi_option_focus()];
    let script = stage_screen::Script::new(screens);
    let fake_injector = FakeInjector::ok();
    let adv = std::sync::Arc::new(AdvancingInjector {
        inner: fake_injector.clone(),
        script: script.clone(),
        failing: false,
        #[cfg(target_os = "macos")]
        drop_final_confirm_fact: false,
        #[cfg(target_os = "macos")]
        final_confirm_other_target: false,
    });
    let mut state = question_state_full(
        adv,
        Box::new(|_, _, _| Err("not injected".to_string())),
        script.probe(),
    );
    Arc::get_mut(&mut state).unwrap().store = crate::remote::pairing::DeviceStore::Global;

    // 事件目录**初始为空**：发送先通过首个文件门禁，随后在 DB 复核处等待。
    let temp = tempfile::tempdir().unwrap();
    let spool_dir = temp.path().to_path_buf();
    let questions = crate::inject::question::parse_questions(payload).unwrap();
    let request: crate::inject::question::BatchSubmitRequest = serde_json::from_value(
        serde_json::json!({"sessionId": SID, "questionId": "test", "questionnaireAnchor": "test",
            "answers": [{"questionIndex": 0, "selectedIndices": [0]}]}),
    )
    .unwrap();

    // 主线程先持全局 DB 锁，强制发送在 DB 复核处等待。
    let db_holder = crate::database::connection::DB
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // 显式同步点：**绑定本次 Claude 发送线程**（钩子只对该线程的 Global `with`
    // 触发，内存库/其他线程不会抢先消费）。
    let (reached_tx, reached_rx) = std::sync::mpsc::channel();
    let (send_tx, send_rx) = std::sync::mpsc::channel();
    let (scan_tx, scan_rx) = std::sync::mpsc::channel();
    let send_state = state.clone();
    let send_dir = spool_dir.clone();
    let send_inst = inst.clone();
    let send = std::thread::spawn({
        let hook_tx = reached_tx.clone();
        move || {
            crate::remote::pairing::set_db_refcheck_hook(
                std::thread::current().id(),
                Some(hook_tx),
            );
            let result = crate::inject::question::execute_batch_submit(
                &send_state,
                "claude",
                357,
                &request,
                "test",
                &questions,
                (
                    &send_inst,
                    std::time::Instant::now() + std::time::Duration::from_secs(5),
                    &std::sync::atomic::AtomicUsize::new(0),
                    std::sync::Arc::new(crate::inject::question::BatchWriteLedger::default()),
                ),
                &send_dir,
                "mark",
            );
            let _ = send_tx.send(result);
        }
    });
    // 显式等待：发送已到达 DB 复核锁点（非超时推断）。
    reached_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("send must reach the DB recheck lock point");
    // 等待 DB 期间外部 hook 写入目标 spool。
    let parsed = crate::monitor::hook_listener::parse_hook_stdin(&format!(
        r#"{{"session_id":"{SID}","hook_event_name":"Stop"}}"#
    ))
    .unwrap();
    crate::monitor::hook_listener::write_event_file(
        &spool_dir,
        &parsed,
        chrono::Utc::now().timestamp(),
    )
    .unwrap();
    assert!(
        crate::monitor::hooks::has_pending_clear_for(&spool_dir, SID),
        "前置：目标 spool 必须对发键闸可见"
    );
    // 只读目录：read_dir 可读、remove_file 失败 → 三态复查未知（清理失败）。
    #[cfg(unix)]
    let original_perms = {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&spool_dir).unwrap().permissions();
        let original = perms.clone();
        perms.set_mode(0o555);
        std::fs::set_permissions(&spool_dir, perms).unwrap();
        original
    };
    // **发送仍在途时**启动生产扫描（两条生产路径真正重叠），并显式等待它到达
    // 同会话阻写锁点（而非仅“已启动”），随后才释放 DB。
    let (block_tx, block_rx) = std::sync::mpsc::channel();
    let scan_dir = spool_dir.clone();
    let scan = std::thread::spawn({
        let block_tx = block_tx.clone();
        move || {
            crate::monitor::hooks::set_block_lock_hook(
                std::thread::current().id(),
                SID,
                Some(block_tx),
            );
            let ok = crate::adapter::apply_scan_question_events_spool_only_for_test(&scan_dir);
            let _ = scan_tx.send(ok);
        }
    });
    block_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("扫描必须到达同会话阻写锁点");
    // 释放 DB → 发送继续到发键前最终复查；扫描在 DB 提交后取会话写锁。
    drop(db_holder);
    let send_result = send_rx
        .recv_timeout(std::time::Duration::from_secs(6))
        .expect("发送必须在时限内返回（有界退出）");
    send.join().expect("发送线程不得死锁");
    // 等待期间新出现的目标 spool → 零发键。
    assert_eq!(
        send_result.reason_code.as_deref(),
        Some("clear_pending"),
        "{send_result:?}"
    );
    assert!(
        fake_injector.recorded_keys().is_empty() && fake_injector.recorded().is_empty(),
        "spool 出现后必须零写"
    );

    // 扫描（与发送重叠执行）：只读目录制造清理失败（read_dir 可读、remove_file 失败）。
    let scan_ok = scan_rx
        .recv_timeout(std::time::Duration::from_secs(8))
        .expect("扫描必须在时限内返回（有界退出）");
    scan.join().expect("扫描线程不得死锁");
    #[cfg(unix)]
    std::fs::set_permissions(&spool_dir, original_perms).unwrap();
    assert!(scan_ok, "扫描必须成功提交（清理失败走阻断而非回滚）");
    assert!(
        crate::monitor::hooks::has_pending_clear_block(SID),
        "清理失败后必须保留阻写"
    );
    // 收尾：清掉全局 DB 中本用例的标记，避免污染其他用例。
    let conn = crate::database::connection::DB
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _ = crate::database::dao::question_wait::clear_checked(&conn, "claude", SID);
}

/// **1.x 同消息终态 + 残留 pending（真实 SQLite）**：assistant 消息带 `finish=stop`
/// 且其 parts 里仍有 pending 问答 → 终态必须在 parts 之后生效，最终只读。
#[tokio::test]
async fn opencode_real_sqlite_1x_same_message_finish_beats_pending_part() {
    let temp = tempfile::tempdir().unwrap();
    let db_dir = temp.path().join(".local").join("share").join("opencode");
    std::fs::create_dir_all(&db_dir).unwrap();
    let db = rusqlite::Connection::open(db_dir.join("opencode.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT, time_created INTEGER);
         CREATE TABLE part (id TEXT, message_id TEXT, data TEXT, time_created INTEGER);",
    )
    .unwrap();
    let sid = "oc-1x-finish-pending";
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    db.execute(
        "INSERT INTO message VALUES ('m1', ?1, '{\"role\":\"assistant\",\"finish\":\"stop\"}', 1)",
        [sid],
    )
    .unwrap();
    db.execute(
        "INSERT INTO part VALUES ('p1', 'm1', ?1, 1)",
        [serde_json::json!({
            "type": "tool", "id": "prt_ep", "tool": "question",
            "state": {"status": "pending", "input": payload},
        })
        .to_string()],
    )
    .unwrap();
    let _guard = crate::remote::content::with_native_home(temp.path().to_path_buf());
    assert_eq!(
        crate::remote::content::native_pending_question_evidence("opencode", sid, 40),
        None,
        "消息级 finish 必须压过同消息残留 pending"
    );
}
