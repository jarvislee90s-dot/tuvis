//! 走真实配对门和所有通用写路由。拒绝必须发生在扫描、交互探针、入队或文件落盘前。
use super::*;
use crate::session::{AgentType, SessionStatus};
use serde_json::json;

async fn assert_readonly_denial(
    response: axum::response::Response,
    path: &str,
    form: &str,
    revoked: bool,
) {
    let case = format!("{path} {form} revoked={revoked}");
    assert_eq!(response.status(), 403, "{case}");
    assert_eq!(response.headers()["cache-control"], "no-store", "{case}");
    let body = body_string(response).await;
    if revoked && path != "session-attachment" {
        assert!(body.is_empty(), "{case} 应由配对门直接拒绝");
    } else {
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        if revoked {
            assert_eq!(value, json!({"error": "forbidden"}), "{case}");
        } else {
            assert_eq!(value["error"], "antigravity_read_only", "{case}");
        }
    }
}

#[tokio::test]
async fn agy_p4a_server_rejects_all_control_surfaces_before_side_effects() {
    let mut state = test_state();
    let inner = Arc::get_mut(&mut state).unwrap();
    let fake = FakeInjector::ok();
    inner.injector = fake.clone();
    use crate::session::{ProcessForm, SessionsResponse};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let workspace = tempfile::tempdir().unwrap();
    let scans = Arc::new(AtomicUsize::new(0));
    let scan = {
        let scans = scans.clone();
        let project = workspace.path().to_string_lossy().into_owned();
        move || {
            scans.fetch_add(1, Ordering::SeqCst);
            let sessions = [("cli", ProcessForm::Cli), ("app", ProcessForm::App)]
                .into_iter()
                .map(|(name, form)| {
                    let mut session = inj_sess(
                        &format!("agy:{name}:100:17:a"),
                        AgentType::Antigravity,
                        17,
                        SessionStatus::Processing,
                    );
                    session.form = form;
                    session.project_path = project.clone();
                    session
                })
                .collect();
            SessionsResponse {
                sessions,
                total_count: 2,
                waiting_count: 0,
            }
        }
    };
    inner.session_source = Box::new(scan.clone());
    inner.fresh_session_snapshot = Box::new(move |_| scan().into());
    inner.resume_spawner = Arc::new(|_| panic!("不可启动恢复进程"));
    Arc::get_mut(&mut inner.create_hub).unwrap().launcher = Box::new(|_| panic!("不可启动新进程"));
    inner.confirm_probe = Arc::new(|_, _, _| panic!("不可探测审批"));
    inner.dialog_probe = Arc::new(|_, _| panic!("不可探测对话框"));
    inner.screen_probe = Arc::new(|_, _| panic!("不可读取屏幕"));
    inner.session_close = Arc::new(|_| panic!("不可停止宿主"));
    inner.archive_delete = Arc::new(|_| panic!("不允许删除归档"));
    inner.board_hidden_hide = Arc::new(|_| panic!("不允许隐藏"));
    inner.board_hidden_unhide = Arc::new(|_| panic!("不允许恢复"));
    inner.message_source = Box::new(|_, _, _| panic!("不允许从通用内容源猜工作目标"));
    // 即使请求在同一事务内入队后又删除，也会留下插入记录。
    inner.store.with(|c| {
        c.execute_batch(
            "
        CREATE TEMP TABLE queue_inserts (item_id INTEGER);
        CREATE TEMP TRIGGER observe_enqueue AFTER INSERT ON main.inject_queue
        BEGIN INSERT INTO queue_inserts VALUES (NEW.id); END;
    ",
        )
        .unwrap()
    });
    let cookie = paired_cookie(&state, "agy-readonly");
    let runtime = Arc::new(crate::remote::antigravity_control::runtime::Runtime::new());
    let app = router_with_runtime(state.clone(), Arc::new(|| Ok(vec![])), runtime.clone());
    for revoked in [false, true] {
        if revoked {
            state.store.with(|c| {
                assert_eq!(
                    crate::remote::pairing::revoke_device(c, "agy-readonly").unwrap(),
                    1
                )
            });
        }
        for form in ["cli", "app"] {
            let mut denied = 0;
            let sid = format!("agy:{form}:100:17:a");
            let mut payload = json!({"agentType":"antigravity","sessionId":sid,"expectedHostId":TEST_HOST_ID,
            "text":"inert", "itemId":1,"tool":"antigravity","target":"test","questionId":"q",
            "questionnaireAnchor":"v","answers":[]});
            for path in [
                "session-send",
                "session-send/guarded",
                "session-queue/jump",
                "session-queue/retract",
                "session-queue/jump/guarded",
                "session-queue/retract/guarded",
                "session-approve",
                "session-plan-feedback",
                "session-question/submit-batch",
                "session-question/submit-batch/resolve",
                "session-question/answer",
                "session-mode/switch",
                "session-mode/menu",
                "session-create",
                "session-create/guarded",
                "session-open",
                "session-open/guarded",
                "session-close",
                "session-close/guarded",
                "session-hide",
                "session-hide/guarded",
                "session-unhide",
                "session-unhide/guarded",
                "session-stop",
                "session-stop/preview",
            ] {
                let body = if path.starts_with("session-stop") {
                    json!({"agentType":"antigravity","sessionId":sid,"expectedHostId":TEST_HOST_ID,"pid":17})
                } else {
                    payload.clone()
                };
                let response = app
                    .clone()
                    .oneshot(req_raw(
                        "POST",
                        &format!("/m/api/v1/{path}"),
                        Some(&cookie),
                        Some(&body.to_string()),
                    ))
                    .await
                    .unwrap();
                assert_readonly_denial(response, path, form, revoked).await;
                denied += 1;
            }
            payload["agentType"] = json!("claude");
            let spoof = app
                .clone()
                .oneshot(req_raw(
                    "POST",
                    "/m/api/v1/session-send",
                    Some(&cookie),
                    Some(&payload.to_string()),
                ))
                .await
                .unwrap();
            assert_readonly_denial(spoof, "session-send (spoof)", form, revoked).await;
            denied += 1;
            for (method, path) in [
                ("POST", "session-attachment"),
                ("DELETE", "sessions-archived"),
                ("DELETE", "sessions-archived/guarded"),
                ("GET", "session-queue/guarded"),
                ("GET", "session-send-info"),
                ("GET", "session-question"),
                ("GET", "session-approve-options"),
                ("GET", "session-mode"),
                ("GET", "session-mode/menu"),
            ] {
                let url = format!("/m/api/v1/{path}?session_id={sid}&agent_type=antigravity&expected_host_id={TEST_HOST_ID}&name=test.md");
                let mut request = req_raw(method, &url, Some(&cookie), None);
                let reads = Arc::new(AtomicUsize::new(0));
                if path == "session-attachment" {
                    let body_reads = reads.clone();
                    *request.body_mut() = Body::from_stream(futures::stream::once(async move {
                        body_reads.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, std::convert::Infallible>(axum::body::Bytes::from_static(b"inert"))
                    }));
                }
                let response = app.clone().oneshot(request).await.unwrap();
                assert_readonly_denial(response, path, form, revoked).await;
                assert_eq!(
                    reads.load(Ordering::SeqCst),
                    0,
                    "{path} {form} revoked={revoked}"
                );
                denied += 1;
            }
            assert_eq!(denied, 35, "{form} revoked={revoked}");
            assert_eq!(runtime.upload_writes.load(Ordering::SeqCst), 0);
            assert_eq!(scans.load(Ordering::SeqCst), 0);
            assert_eq!(workspace.path().read_dir().unwrap().count(), 0);
            assert!(
                fake.recorded().is_empty()
                    && fake.recorded_keys().is_empty()
                    && fake.recorded_key_specs().is_empty()
            );
            state.store.with(|c| {
                let count: i64 = c
                    .query_row("SELECT COUNT(*) FROM inject_queue", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(count, 0);
                let inserts: i64 = c
                    .query_row("SELECT COUNT(*) FROM queue_inserts", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(inserts, 0);
            });
        }
    }
}

#[tokio::test]
async fn agy_p4a_out_of_window_archive_still_disables_bulk_clear() {
    let mut state = test_state();
    let inner = Arc::get_mut(&mut state).unwrap();
    inner.archive_source = Box::new(|| {
        vec![crate::database::SessionArchiveRow {
            form: Some(crate::session::ProcessForm::App),
            session_id: "agy:app:100:17:root".into(),
            dsh_instance_id: None,
            agent_type: "antigravity".into(),
            project_path: "/demo".into(),
            project_name: "demo".into(),
            title: None,
            last_status: "idle".into(),
            first_seen: "2020-01-01T00:00:00Z".into(),
            last_seen: "2020-01-01T00:00:00Z".into(),
            updated_at: "2020-01-01T00:00:00Z".into(),
        }]
    });
    inner.archive_delete = Arc::new(|_| panic!("清空不得触达写操作"));
    let cookie = paired_cookie(&state, "agy-history");
    let app = router(state);
    let response = app
        .clone()
        .oneshot(req_raw(
            "GET",
            "/m/api/v1/sessions-archived?days=7",
            Some(&cookie),
            None,
        ))
        .await
        .unwrap();
    let data: serde_json::Value = serde_json::from_str(&body_string(response).await).unwrap();
    assert_eq!(data["canClearAll"], false);
    assert_eq!(data["archived"], json!([]));
    let path = format!(
        "/m/api/v1/sessions-archived/guarded?agent_type=all&all=1&expectedHostId={TEST_HOST_ID}"
    );
    let response = app
        .oneshot(req_raw("DELETE", &path, Some(&cookie), None))
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert!(body_string(response)
        .await
        .contains("antigravity_read_only"));
}

#[tokio::test]
async fn agy_p4a_pairing_host_and_revocation_apply_to_both_read_routes() {
    let mut st = test_state();
    let row = inj_sess(
        "agy:cli:100:17:root",
        AgentType::Antigravity,
        17,
        SessionStatus::Processing,
    );
    Arc::get_mut(&mut st).unwrap().fresh_session_snapshot =
        fixture_snapshot(move || crate::session::SessionsResponse {
            sessions: vec![row.clone()],
            total_count: 1,
            waiting_count: 0,
        });
    let cookie = paired_cookie(&st, "agy-reader");
    let app = router(st.clone());
    for endpoint in [
        "session-messages",
        "session-messages/guarded",
        "session-files",
        "session-files/guarded",
    ] {
        let url = format!("/m/api/v1/{endpoint}?agent_type=antigravity&session_id=agy:cli:100:17:root&expected_host_id={TEST_HOST_ID}");
        let response = app
            .clone()
            .oneshot(req_raw("GET", &url, None, None))
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
        let response = app
            .clone()
            .oneshot(req_raw(
                "GET",
                &url.replace(TEST_HOST_ID, "stale"),
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 409);
        let response = app
            .clone()
            .oneshot(req_raw("GET", &url, Some(&cookie), None))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert!(body_string(response).await.contains("cli_unavailable"));
    }
    st.store
        .with(|c| crate::remote::pairing::revoke_device(c, "agy-reader").unwrap());
    let url = format!("/m/api/v1/session-messages/guarded?agent_type=antigravity&session_id=agy:cli:100:17:root&expected_host_id={TEST_HOST_ID}");
    let response = app
        .oneshot(req_raw("GET", &url, Some(&cookie), None))
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
}

#[tokio::test]
async fn agy_history_requires_exact_archived_form_version_and_root_without_live_pid() {
    use crate::session::ProcessForm;
    let home = tempfile::tempdir().unwrap();
    let mut state = test_state();
    let inner = Arc::get_mut(&mut state).unwrap();
    let path = home.path().to_string_lossy().into_owned();
    inner.home_source = Box::new(move || Some(path.clone()));
    let active = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let resumed = active.clone();
    inner.fresh_session_snapshot = fixture_snapshot(move || {
        let mut row = inj_sess(
            "agy:cli:200:22:a",
            AgentType::Antigravity,
            22,
            SessionStatus::Processing,
        );
        row.form = ProcessForm::Cli;
        let sessions: Vec<_> = resumed
            .load(std::sync::atomic::Ordering::SeqCst)
            .then_some(row)
            .into_iter()
            .collect();
        crate::session::SessionsResponse {
            total_count: sessions.len(),
            sessions,
            waiting_count: 0,
        }
    });
    let seen = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let saved = seen.clone();
    inner.archive_source = Box::new(move || {
        [
            ("agy:app:100:a", ProcessForm::App),
            ("agy:cli:100:17:a", ProcessForm::Cli),
            ("agy:cli:90:a", ProcessForm::Cli),
        ]
        .into_iter()
        .map(|(sid, form)| crate::database::SessionArchiveRow {
            form: Some(form),
            session_id: sid.into(),
            dsh_instance_id: None,
            agent_type: "antigravity".into(),
            project_path: "/demo".into(),
            project_name: "demo".into(),
            title: None,
            last_status: "idle".into(),
            first_seen: "first".into(),
            last_seen: saved.clone(),
            updated_at: "version".into(),
        })
        .collect()
    });
    let cookie = paired_cookie(&state, "agy-history-read");
    let app = router(state);
    let list = || {
        app.clone().oneshot(req_raw(
            "GET",
            "/m/api/v1/sessions-archived?days=1",
            Some(&cookie),
            None,
        ))
    };
    let initial = body_string(list().await.unwrap()).await;
    assert!(initial.contains("agy:app:100:a") && initial.contains("agy:cli:100:17:a"));
    assert!(!initial.contains("agy:cli:90:a"));
    for (form, sid, dir) in [
        ("app", "agy:app:100:a", "antigravity"),
        ("cli", "agy:cli:100:17:a", "antigravity-cli"),
    ] {
        let file = home
            .path()
            .join(".gemini")
            .join(dir)
            .join("brain/a")
            .join(crate::monitor::antigravity::transcript::LOG);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let url = format!("/m/api/v1/session-messages/guarded?agent_type=antigravity&session_id={sid}&form={form}&history=1&expected_host_id={TEST_HOST_ID}&archive_version=version&last_seen_at={seen}&project_path=%2Fdemo&limit=1");
        let read = |url: &str| {
            app.clone()
                .oneshot(req_raw("GET", url, Some(&cookie), None))
        };
        let message = |id: &str, index: u64| {
            format!(
                "{}\n",
                json!({"conversation_id":id,"execution_form":form,"step_index":index,"type":"USER_INPUT","status":"DONE","content":format!("{form}-{index}")})
            )
        };
        std::fs::write(&file, "").unwrap();
        let empty = read(&url).await.unwrap();
        assert_eq!(empty.status(), 200);
        assert!(body_string(empty).await.contains("no_completed_steps"));
        std::fs::write(&file, message("a", 1) + &message("a", 2)).unwrap();
        let response = read(&url).await.unwrap();
        assert_eq!(response.status(), 200);
        let data: serde_json::Value = serde_json::from_str(&body_string(response).await).unwrap();
        assert_eq!(data["messages"][0]["content"], format!("{form}-2"));
        assert_eq!(data["truncated"], true);
        for key in ["officialUrl", "binding", "control"] {
            assert!(data.get(key).is_none());
            assert!(data["antigravity"].get(key).is_none());
        }
        let caps = data["antigravity"]["capabilities"].as_object().unwrap();
        assert_eq!(caps.get("read"), Some(&json!(true)));
        for (key, value) in caps {
            if key != "read" {
                assert_eq!(value, false, "{form}: {key}");
            }
        }
        assert!(body_string(read(&format!("{url}&before=1")).await.unwrap())
            .await
            .contains(&format!("{form}-1")));
        for bad in [
            url.replace("version=version", "version=wrong"),
            url.replace("demo", "other"),
            url.replace(":a&form", ":b&form"),
            url.replace(&format!("form={form}"), "form=unknown"),
        ] {
            assert_eq!(read(&bad).await.unwrap().status(), 409);
        }
        if form == "cli" {
            active.store(true, std::sync::atomic::Ordering::SeqCst);
            let visible = body_string(list().await.unwrap()).await;
            assert!(visible.contains("agy:app:100:a"));
            assert!(!visible.contains("agy:cli:"));
            assert_eq!(read(&url).await.unwrap().status(), 409);
            active.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        std::fs::write(&file, message("other", 1)).unwrap();
        assert_eq!(read(&url).await.unwrap().status(), 409);
    }
}

fn agy_new_request() -> serde_json::Value {
    json!({"tool":"antigravity","projectPath":"C:\\fixture","firstMessage":"hello",
        "expectedHostId":TEST_HOST_ID,"requestId":"request-new-agy"})
}

#[tokio::test]
async fn agy_p4_t09_existing_not_create() {
    let mut state = test_state();
    Arc::get_mut(&mut state).unwrap().fresh_session_snapshot =
        Box::new(|_| panic!("existing targets must not trigger creation"));
    let cookie = paired_cookie(&state, "p4-old");
    let app = router(state.clone());
    let sid = "agy:cli:100:17:a";
    for extra in [
        json!({"sessionId":sid}),
        json!({"session_id":sid}),
        json!({"binding":"old"}),
        json!({"sessionId":sid,"binding":"old"}),
        json!({"resume":sid}),
        json!({"args":["--resume",sid]}),
    ] {
        let mut body = agy_new_request();
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let response = app
            .clone()
            .oneshot(req_raw(
                "POST",
                "/m/api/v1/session-create/guarded",
                Some(&cookie),
                Some(&body.to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{extra}");
        assert!(state.create_hub.tasks.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn agy_d21_only_guarded_fixed_new_requests_and_idempotent_replay() {
    let mut state = test_state();
    let s = Arc::get_mut(&mut state).unwrap();
    s.host_source = Box::new(
        || json!({"host":{"hostId":TEST_HOST_ID,"platform":"windows"},"enabledTools":[],"installedTools":[]}),
    );
    s.fresh_session_snapshot =
        Box::new(|_| panic!("a rejected or replayed request must never scan for a new terminal"));
    let cookie = paired_cookie(&state, "agy-creator");
    let app = router(state.clone());
    let call = |api: &str, body: serde_json::Value| {
        let req = req_raw(
            "POST",
            &format!("/m/api/v1/{api}"),
            Some(&cookie),
            Some(&body.to_string()),
        );
        app.clone().oneshot(req)
    };
    let body = agy_new_request();
    let guarded = "session-create/guarded";
    assert_eq!(
        call("session-create", body.clone()).await.unwrap().status(),
        403
    );
    for extra in [
        "sessionId",
        "agentType",
        "args",
        "command",
        "form",
        "resume",
        "cwd",
    ] {
        let mut bad = body.clone();
        bad[extra] = json!("x");
        assert_eq!(call(guarded, bad).await.unwrap().status(), 403);
    }
    let mut stale = body.clone();
    stale["expectedHostId"] = json!("other");
    assert_eq!(call(guarded, stale).await.unwrap().status(), 409);
    let denied = call(guarded, body.clone()).await.unwrap();
    assert_eq!(denied.status(), 400);
    assert!(body_string(denied).await.contains("tool_unavailable"));
    let previous = json!({"request_id":"request-new-agy","tool":"antigravity","project_path":"C:\\fixture",
        "host_id":TEST_HOST_ID,"first_message":"hello","task_id":852,"phase":"failed","uncertain":true,
        "has_active_session":false,"session_id":null,"detail":null,"spawned_pid":null});
    state.store.with(|c| {
        crate::database::dao::settings::try_set_setting_conn(
            c,
            "remote.create_request.request-new-agy",
            &previous.to_string(),
        )
        .unwrap()
    });
    let replay = call(guarded, body.clone()).await.unwrap();
    assert_eq!(replay.status(), 200);
    assert!(body_string(replay).await.contains("852"));
    let mut conflict = body;
    conflict["firstMessage"] = json!("different");
    assert_eq!(call(guarded, conflict).await.unwrap().status(), 409);
    assert!(state.create_hub.tasks.lock().unwrap().is_empty());
}
