use super::*;
use crate::{
    database::dao::antigravity_control as ledger,
    remote::antigravity_control::{
        runtime::{ModeFixture, PendingFixture, Runtime},
        wire::{Pending, Question},
    },
    services::antigravity_control::Operation,
    session::ProcessForm,
};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

fn enable_antigravity_tool(st: &RemoteState) {
    st.store.with(|c| {
        c.execute(
            "INSERT OR REPLACE INTO agent_tools (id,name,process_name,base_dir,enabled) VALUES ('antigravity','fixture','fixture','',1)",
            [],
        )
        .unwrap();
    });
}

fn setup_state_with_tool() -> Arc<RemoteState> {
    let mut state = test_state();
    Arc::get_mut(&mut state).unwrap().host_source = Box::new(|| {
        json!({
            "host": { "hostId": TEST_HOST_ID },
            "enabledTools": ["antigravity"]
        })
    });
    enable_antigravity_tool(&state);
    state
}

async fn get_json(app: &axum::Router, path: &str, cookie: &str) -> (axum::http::StatusCode, Value) {
    let r = app
        .clone()
        .oneshot(req_raw("GET", path, Some(cookie), None))
        .await
        .unwrap();
    let status = r.status();
    let body = body_string(r).await;
    let val = serde_json::from_str(&body).unwrap_or(Value::Null);
    (status, val)
}

async fn post_json(
    app: &axum::Router,
    path: &str,
    cookie: &str,
    payload: &Value,
) -> (axum::http::StatusCode, Value) {
    let r = app
        .clone()
        .oneshot(req_raw(
            "POST",
            path,
            Some(cookie),
            Some(&payload.to_string()),
        ))
        .await
        .unwrap();
    let status = r.status();
    let body = body_string(r).await;
    let val = serde_json::from_str(&body).unwrap_or(Value::Null);
    (status, val)
}

fn make_pending_permission(turn: &str, id: &str, rev: &str, choices: Vec<&str>) -> Pending {
    Pending {
        id: id.into(),
        revision: rev.into(),
        turn: turn.into(),
        r#type: "permission".into(),
        choices: choices.into_iter().map(String::from).collect(),
        summary: "Write shadow file".into(),
        questions: vec![],
        plan_full_content: None,
        plan_text: None,
    }
}

#[tokio::test]
async fn agy_p4_t23_production_readonly_zero_writes() {
    let st = setup_state_with_tool();
    let cookie = paired_cookie(&st, "t23-prod");
    let app = router(st.clone());
    for payload in [
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":"d-none","actionId":"a-app","kind":"approve","turn":"t1","id":"req-1","revision":"r1"}),
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":"d-none","actionId":"a-rej","kind":"reject","turn":"t1","id":"req-1","revision":"r1"}),
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":"d-none","actionId":"a-ans","kind":"answer","turn":"t1","id":"q-1","revision":"r1","answers":[{"questionId":"q1","values":["a"],"freeText":null,"skip":null}]}),
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":"d-none","actionId":"a-mode","kind":"mode","revision":"m1","value":"plan"}),
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":"d-none","actionId":"a-acc","kind":"acceptPlan","turn":"t1","id":"p-1","revision":"v1","feedback":null}),
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":"d-none","actionId":"a-ret","kind":"returnPlan","turn":"t1","id":"p-1","revision":"v1","feedback":"fix"}),
    ] {
        let (status, body) = post_json(&app, POST, &cookie, &payload).await;
        assert_eq!(status, 403, "expected 403 for {payload}");
        assert_eq!(body["error"], "antigravity_read_only");
    }
    let count: i64 = st.store.with(|c| {
        c.query_row("SELECT COUNT(*) FROM agy_actions", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(count, 0, "production readonly must write zero rows");
}

#[tokio::test]
async fn agy_p4_t23_independent_approval_without_send() {
    let dir = tempfile::tempdir().unwrap();
    let shadow_file = dir.path().join("shadow.txt");
    let h = Harness::new();
    let st = h.state.clone();
    let cookie = paired_cookie(&st, "t23-phone");
    let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;

    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        physical_view,
        "t1".into(),
        vec![Operation::Approve], // 无 Send 且无 Reject 资格！
        Some(make_pending_permission(
            "t1",
            "req-A",
            "r1",
            vec!["approve", "reject", "always_allow"],
        )),
        Some(shadow_file.clone()),
    ));

    rt.pending_fixture = Some(pf.clone());
    let rt = Arc::new(rt);
    let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), rt);

    let (foreign, other) = get_json(&app, &VIEW.replace(":17:a", ":18:b"), &cookie).await;
    assert!(foreign != 200 || other["binding"].is_null());
    let (status, view) = get_json(&app, VIEW, &cookie).await;
    assert_eq!(status, 200);
    assert_eq!(view["phase"], "blocked");
    assert_eq!(view["allowed"], json!(["approve"]));
    assert_eq!(view["pending"]["id"], "req-A");
    let binding = view["binding"].as_str().unwrap().to_owned();
    assert!(binding.starts_with("d-"));

    assert_eq!(view["operationStatus"]["approve"]["availability"], "ready");
    assert_eq!(view["operationStatus"]["reject"]["availability"], "blocked");
    assert_ne!(view["operationStatus"]["send"]["availability"], "ready");
    for (id, revision) in [("another", "r1"), ("req-A", "r2")] {
        let body = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":binding,
            "actionId":format!("wrong-{id}"),"kind":"approve","turn":"t1","id":id,"revision":revision});
        assert_eq!(post_json(&app, POST, &cookie, &body).await.0, 409);
        assert_eq!(pf.write_count.load(Ordering::SeqCst), 0);
    }
    // Reject 未获独立授权 → 拒绝且零效果
    let (rej_status, _) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID,
            "sessionId": SID,
            "binding": binding,
            "actionId": "rej-1",
            "kind": "reject",
            "turn": "t1",
            "id": "req-A",
            "revision": "r1"
        }),
    )
    .await;
    assert_eq!(rej_status, 409);
    assert_eq!(pf.reject_count.load(Ordering::SeqCst), 0);
    assert_eq!(pf.write_count.load(Ordering::SeqCst), 0);

    // Approve 成功且影子文件仅写一次
    let (app_status, receipt) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID,
            "sessionId": SID,
            "binding": binding,
            "actionId": "app-1",
            "kind": "approve",
            "turn": "t1",
            "id": "req-A",
            "revision": "r1"
        }),
    )
    .await;
    assert_eq!(app_status, 200);
    assert_eq!(receipt["state"], "applied");
    assert_eq!(pf.write_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read_to_string(&shadow_file).unwrap(),
        "approved-once"
    );
}

#[tokio::test]
async fn agy_p4_t23_dual_device_opposite_decision_mutex() {
    let h = Harness::new();
    let st = h.state.clone();
    let cookie_a = paired_cookie(&st, "dev-a");
    let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie_a, "t1").await;
    let cookie_b = paired_cookie(&st, "dev-b");

    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        physical_view,
        "t1".into(),
        vec![Operation::Approve, Operation::Reject],
        Some(make_pending_permission(
            "t1",
            "req-M",
            "r1",
            vec!["approve", "reject"],
        )),
        None,
    ));

    pf.extra_views
        .lock()
        .unwrap()
        .push(decision_runtime(&h, &cookie_b, "t1").await.2);
    rt.pending_fixture = Some(pf.clone());
    let rt = Arc::new(rt);
    let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), rt);

    let (_, view_a) = get_json(&app, VIEW, &cookie_a).await;
    let (_, view_b) = get_json(&app, VIEW, &cookie_b).await;
    let bind_a = view_a["binding"].as_str().unwrap().to_owned();
    let bind_b = view_b["binding"].as_str().unwrap().to_owned();

    let (st_a, res_a) = post_json(
        &app,
        POST,
        &cookie_a,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": bind_a,
            "actionId": "act-a", "kind": "approve", "turn": "t1", "id": "req-M", "revision": "r1"
        }),
    )
    .await;
    let (st_b, _) = post_json(
        &app,
        POST,
        &cookie_b,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": bind_b,
            "actionId": "act-b", "kind": "reject", "turn": "t1", "id": "req-M", "revision": "r1"
        }),
    )
    .await;

    assert_eq!(st_a, 200);
    assert_eq!(res_a["state"], "applied");
    assert_eq!(st_b, 409);
    assert_eq!(pf.write_count.load(Ordering::SeqCst), 1);
    assert_eq!(pf.reject_count.load(Ordering::SeqCst), 0);
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn agy_p4_t23_desktop_first_and_lost_receipt_reconcile() {
    // 1) 消费前桌面先处理 → 零补交、结算 notSent
    let h = Harness::new();
    let st = h.state.clone();
    let cookie = paired_cookie(&st, "t23-desktop");
    let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;

    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope.clone(),
        physical_view,
        "t1".into(),
        vec![Operation::Approve],
        Some(make_pending_permission(
            "t1",
            "req-D",
            "r1",
            vec!["approve"],
        )),
        None,
    ));
    let pf_hook = pf.clone();
    *pf.before_accept.lock().unwrap() = Some(Box::new(move || {
        *pf_hook.pending.lock().unwrap() = None; // 桌面抢先处理
    }));

    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));

    let (_, view) = get_json(&app, VIEW, &cookie).await;
    let binding = view["binding"].as_str().unwrap().to_owned();
    let (status, receipt) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "desk-1", "kind": "approve", "turn": "t1", "id": "req-D", "revision": "r1"
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(receipt["state"], "notSent");
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 0);

    // 2) 丢回执后 GET 按独立决定引用核销为 applied
    let h2 = Harness::new();
    let st2 = h2.state.clone();
    let cookie2 = paired_cookie(&st2, "t23-lost");
    let (mut rt2, scope, physical_view) = decision_runtime(&h2, &cookie2, "t2").await;
    let pf2 = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        physical_view,
        "t2".into(),
        vec![Operation::Approve],
        Some(make_pending_permission(
            "t2",
            "req-L",
            "r1",
            vec!["approve"],
        )),
        None,
    ));
    pf2.delayed.store(true, Ordering::Release);

    rt2.pending_fixture = Some(pf2.clone());
    let app2 = router_with_runtime(st2.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt2));

    let (_, v2) = get_json(&app2, VIEW, &cookie2).await;
    let b2 = v2["binding"].as_str().unwrap().to_owned();
    let (s2, r2) = post_json(
        &app2,
        POST,
        &cookie2,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": b2,
            "actionId": "lost-1", "kind": "approve", "turn": "t2", "id": "req-L", "revision": "r1"
        }),
    )
    .await;
    assert_eq!(s2, 200);
    assert_eq!(r2["state"], "unknown");
    assert_eq!(pf2.decide_calls.load(Ordering::SeqCst), 1);

    // 仅解除回执延迟，不重发 POST，只 GET 原 actionId 核销
    pf2.delayed.store(false, Ordering::Release);
    let (gs, gr) = get_json(
        &app2,
        &format!("/m/api/v1/antigravity/receipt?expected_host_id={TEST_HOST_ID}&session_id={SID}&action_id=lost-1"),
        &cookie2,
    )
    .await;
    assert_eq!(gs, 200);
    assert_eq!(gr["state"], "applied");
    assert_eq!(pf2.decide_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn agy_p4_t23_app_independent_and_rejects_mode_plan() {
    let app_sid = "agy:app:100:17:a";
    let app_view =
        format!("/m/api/v1/antigravity/view?expected_host_id={TEST_HOST_ID}&session_id={app_sid}");
    let h = AppHarness::new(true);
    let (_, v) = get_json(&h.app, APP_VIEW, &h.cookie).await;
    let st = h.state.clone();
    drop(h.app);
    let mut rt = Arc::try_unwrap(h.rt).ok().unwrap();
    rt.decisions_only = true;
    let cookie = h.cookie;
    let scope = rt.app_fixture.as_ref().unwrap().original.scope_key();
    let pf = Arc::new(PendingFixture::new(
        ProcessForm::App,
        scope,
        v["viewId"].as_str().unwrap().into(),
        "turn-1".into(),
        vec![
            Operation::Approve,
            Operation::Mode,
            Operation::AcceptPlan,
            Operation::ReturnPlan,
        ],
        Some(make_pending_permission(
            "turn-1",
            "req-app",
            "r1",
            vec!["approve"],
        )),
        None,
    ));

    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));

    let (vs, vv) = get_json(&app, &app_view, &cookie).await;
    assert_eq!(vs, 200);
    assert_eq!(vv["allowed"], json!(["approve"]));
    let binding = vv["binding"].as_str().unwrap().to_owned();

    // App 形态严格拒绝 Mode / AcceptPlan / ReturnPlan
    for payload in [
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":app_sid,"binding":binding,"actionId":"m1","kind":"mode","revision":"r1","value":"plan"}),
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":app_sid,"binding":binding,"actionId":"p1","kind":"acceptPlan","turn":"turn-1","id":"plan-1","revision":"r1","feedback":null}),
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":app_sid,"binding":binding,"actionId":"p2","kind":"returnPlan","turn":"turn-1","id":"plan-1","revision":"r1","feedback":"no"}),
    ] {
        let (st_code, body) = post_json(&app, POST, &cookie, &payload).await;
        assert_eq!(st_code, 403);
        assert_eq!(body["error"], "antigravity_read_only");
    }

    // App 具备独立 Approve 证据可正常审批
    let (ok_st, ok_body) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": app_sid, "binding": binding,
            "actionId": "app-ok", "kind": "approve", "turn": "turn-1", "id": "req-app", "revision": "r1"
        }),
    )
    .await;
    assert_eq!(ok_st, 200);
    assert_eq!(ok_body["state"], "applied");
    assert_eq!(pf.write_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn agy_p4_t24_group_submit_no_plaintext_persisted() {
    let secret = "super-secret-answer-value-9911";
    let h = Harness::new();
    let st = h.state.clone();
    let cookie = paired_cookie(&st, "t24-phone");
    let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;

    let pending = Pending {
        id: "qs-1".into(),
        revision: "rev-1".into(),
        turn: "t1".into(),
        r#type: "questions".into(),
        choices: vec![],
        summary: "Questions".into(),
        questions: vec![Question {
            id: "q1".into(),
            label: "Reason".into(),
            values: vec!["a".into(), "b".into()],
            multiple: false,
            required: true,
            allow_text: true,
            allow_skip: Some(false),
        }],
        plan_full_content: None,
        plan_text: None,
    };
    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        physical_view,
        "t1".into(),
        vec![Operation::Answer],
        Some(pending),
        None,
    ));

    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));

    let (_, view) = get_json(&app, VIEW, &cookie).await;
    let binding = view["binding"].as_str().unwrap().to_owned();
    let (status, receipt) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "ans-1", "kind": "answer", "turn": "t1", "id": "qs-1", "revision": "rev-1",
            "answers": [{"questionId": "q1", "values": [], "freeText": secret, "skip": null}]
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(receipt["state"], "applied");
    assert_eq!(pf.write_count.load(Ordering::SeqCst), 1);

    // 验证答案明文绝不出现在 agy_actions 或 write_audit
    let leaked_actions: i64 = st.store.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM agy_actions WHERE fingerprint LIKE ?1 OR coalesce(reason,'') LIKE ?1",
            [format!("%{secret}%")],
            |r| r.get(0),
        )
        .unwrap()
    });
    let leaked_audit: i64 = st.store.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM write_audit WHERE summary LIKE ?1",
            [format!("%{secret}%")],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(leaked_actions, 0);
    assert_eq!(leaked_audit, 0);
}

#[tokio::test]
async fn agy_p4_t25_mode_switch_and_unsafe_rejected() {
    let h = Harness::new();
    let st = h.state.clone();
    let cookie = paired_cookie(&st, "t25-phone");
    let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;

    let mf = Arc::new(ModeFixture::new(
        scope,
        physical_view,
        "t1".into(),
        true,
        Some("normal".into()),
        vec![
            "normal".into(),
            "plan".into(),
            "auto".into(),
            "unknown-elevated".into(),
        ],
        "m1".into(),
    ));

    rt.mode_fixture = Some(mf.clone());
    let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));

    let (_, view) = get_json(&app, VIEW, &cookie).await;
    assert_eq!(view["currentMode"], "normal");
    // auto 扩权模式必须被过滤掉
    assert_eq!(view["modes"], json!(["normal", "plan"]));
    assert_eq!(view["modeRevision"], "m1");
    let binding = view["binding"].as_str().unwrap().to_owned();

    // 请求扩权模式 auto 必须拒绝
    let (bad_st, bad_body) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "mode-auto", "kind": "mode", "revision": "m1", "value": "auto"
        }),
    )
    .await;
    assert_eq!(bad_st, 403);
    assert_eq!(bad_body["error"], "antigravity_read_only");
    assert_eq!(mf.switch_count.load(Ordering::SeqCst), 0);

    // 切入 plan 成功且下一轮模式同步更新
    let (ok_st, ok_body) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "mode-plan", "kind": "mode", "revision": "m1", "value": "plan"
        }),
    )
    .await;
    assert_eq!(ok_st, 200);
    assert_eq!(ok_body["state"], "applied");
    assert_eq!(mf.switch_count.load(Ordering::SeqCst), 1);
    assert_eq!(mf.current_mode.lock().unwrap().as_deref(), Some("plan"));
    assert_eq!(mf.next_turn_mode.lock().unwrap().as_deref(), Some("plan"));

    // 旧修订 m1 再切回 normal 必须失败
    let (_, view2) = get_json(&app, VIEW, &cookie).await;
    let binding2 = view2["binding"].as_str().unwrap().to_owned();
    let (stale_st, _) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding2,
            "actionId": "mode-stale", "kind": "mode", "revision": "m1", "value": "normal"
        }),
    )
    .await;
    assert_eq!(stale_st, 409);
    assert_eq!(mf.switch_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn agy_p4_t26_plan_guards_and_no_feedback_leak() {
    let secret_fb = "private-plan-feedback-xyz";
    let h = Harness::new();
    let st = h.state.clone();
    let cookie = paired_cookie(&st, "t26-phone");
    let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;

    let plan = Pending {
        id: "plan-1".into(),
        revision: "v1".into(),
        turn: "t1".into(),
        r#type: "plan".into(),
        choices: vec!["acceptPlan".into(), "returnPlan".into()],
        summary: "Plan v1".into(),
        questions: vec![],
        plan_full_content: Some(true),
        plan_text: Some("Full plan text v1".into()),
    };
    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        physical_view,
        "t1".into(),
        vec![Operation::AcceptPlan, Operation::ReturnPlan],
        Some(plan),
        None,
    ));

    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));

    let (_, view) = get_json(&app, VIEW, &cookie).await;
    let binding = view["binding"].as_str().unwrap().to_owned();

    // 批准带 feedback 必须拒绝 (400)
    let (bad1, _) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "p-bad-1", "kind": "acceptPlan", "turn": "t1", "id": "plan-1", "revision": "v1",
            "feedback": "no feedback allowed"
        }),
    )
    .await;
    assert_eq!(bad1, 400);

    // 退回空意见必须拒绝 (400)
    let (bad2, _) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "p-bad-2", "kind": "returnPlan", "turn": "t1", "id": "plan-1", "revision": "v1",
            "feedback": "   "
        }),
    )
    .await;
    assert_eq!(bad2, 400);

    // 退回带非空意见成功，且明文不进 agy_actions / write_audit
    let (ok_st, ok_body) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "p-ret-1", "kind": "returnPlan", "turn": "t1", "id": "plan-1", "revision": "v1",
            "feedback": secret_fb
        }),
    )
    .await;
    assert_eq!(ok_st, 200);
    assert_eq!(ok_body["state"], "applied");
    assert_eq!(pf.reject_count.load(Ordering::SeqCst), 1);

    let mut replacement = view["pending"].clone();
    replacement["planText"] = json!("different body");
    *pf.pending.lock().unwrap() = Some(serde_json::from_value(replacement).unwrap());
    let (_, changed) = get_json(&app, VIEW, &cookie).await;
    let (status, _) = post_json(&app, POST, &cookie, &json!({
        "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": changed["binding"],
        "actionId": "p-ret-1", "kind": "returnPlan", "turn": "t1", "id": "plan-1", "revision": "v1", "feedback":secret_fb
    })).await;
    assert_eq!(status, 409);
    let leaked: i64 = st.store.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM write_audit WHERE summary LIKE ?1",
            [format!("%{secret_fb}%")],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(leaked, 0);
}

#[tokio::test]
async fn agy_p4_t23_recover_interrupted_releases_reserved_lock() {
    let h = Harness::new();
    let st = h.state.clone();
    let cookie = paired_cookie(&st, "t23-recover");
    let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;
    let actor = ledger::device_key(&cookie);

    let obj_key = ledger::object_decision_key("t1", "req-R", "r1");
    let row = ledger::NewAction {
        device: actor.clone(),
        device_name: "recover".into(),
        host: TEST_HOST_ID.into(),
        action: "stuck-reserved".into(),
        session: SID.into(),
        scope: scope.clone(),
        view: ledger::digest("decision-view", &["v1", "t1"]),
        kind: "approve".into(),
        fingerprint: ledger::digest("fp", &["stuck"]),
        phase: "reserved".into(),
        created_ms: 1,
    };
    st.store.with(|c| {
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        assert_eq!(
            ledger::reserve_decision_tx(&tx, &row, &obj_key).unwrap(),
            ledger::Reservation::Fresh
        );
        let inflight = ledger::NewAction {
            action: "stuck-dispatch".into(),
            ..row.clone()
        };
        let other = ledger::object_decision_key("t1", "other", "r1");
        assert_eq!(
            ledger::reserve_decision_tx(&tx, &inflight, &other).unwrap(),
            ledger::Reservation::Fresh
        );
        assert!(ledger::settle_decision_tx(
            &tx,
            (&actor, TEST_HOST_ID, &inflight.action),
            "reserved",
            "dispatching",
            None,
            None
        )
        .unwrap());
        tx.commit().unwrap();
    });
    // 崩溃重启恢复：reserved -> notSent 并同步释放 agy_decision_locks
    let recovered = st
        .store
        .with(|c| ledger::recover_interrupted(c, 2).unwrap());
    assert_eq!(recovered, 2);
    st.store.with(|c| {
        let phase: String = c
            .query_row(
                "SELECT phase FROM agy_decision_locks WHERE action='stuck-dispatch'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(phase, "unknown");
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let retry = ledger::NewAction {
            action: "must-not-retry".into(),
            ..row.clone()
        };
        assert_eq!(
            ledger::reserve_decision_tx(
                &tx,
                &retry,
                &ledger::object_decision_key("t1", "other", "r1")
            )
            .unwrap(),
            ledger::Reservation::Busy
        );
    });
    let lock_count: i64 = st.store.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM agy_decision_locks WHERE host=?1 AND scope=?2 AND object_key=?3",
            (TEST_HOST_ID, &scope, &obj_key),
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(lock_count, 0, "reserved lock must be cleared on recovery");

    // 新 actionId 可正常重新提交成功
    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        physical_view,
        "t1".into(),
        vec![Operation::Approve],
        Some(make_pending_permission(
            "t1",
            "req-R",
            "r1",
            vec!["approve"],
        )),
        None,
    ));

    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
    let (_, view) = get_json(&app, VIEW, &cookie).await;
    let binding = view["binding"].as_str().unwrap().to_owned();
    let (status, receipt) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "retry-after-recover", "kind": "approve", "turn": "t1", "id": "req-R", "revision": "r1"
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(receipt["state"], "applied");
    assert_eq!(pf.write_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn agy_p4_t23_revoke_before_consume_settles_not_sent() {
    let h = Harness::new();
    let st = h.state.clone();
    let cookie = paired_cookie(&st, "t23-revoke");
    let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;

    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        physical_view,
        "t1".into(),
        vec![Operation::Approve],
        Some(make_pending_permission(
            "t1",
            "req-V",
            "r1",
            vec!["approve"],
        )),
        None,
    ));
    let st_hook = st.clone();
    *pf.before_accept.lock().unwrap() = Some(Box::new(move || {
        // 消费前禁用 antigravity 工具开关
        st_hook.store.with(|c| {
            c.execute(
                "UPDATE agent_tools SET enabled=0 WHERE id='antigravity'",
                [],
            )
            .unwrap();
        });
    }));

    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
    let (_, view) = get_json(&app, VIEW, &cookie).await;
    let binding = view["binding"].as_str().unwrap().to_owned();
    let (status, receipt) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "revoked-1", "kind": "approve", "turn": "t1", "id": "req-V", "revision": "r1"
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(receipt["state"], "notSent");
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agy_p4_t23_conflict_on_changed_payload_and_replay_on_new_ticket() {
    let h = Harness::new();
    let st = h.state.clone();
    let cookie = paired_cookie(&st, "t23-replay");
    let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;

    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        physical_view,
        "t1".into(),
        vec![Operation::Approve, Operation::Reject],
        Some(make_pending_permission(
            "t1",
            "req-X",
            "r1",
            vec!["approve", "reject"],
        )),
        None,
    ));

    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
    let (_, view1) = get_json(&app, VIEW, &cookie).await;
    let b1 = view1["binding"].as_str().unwrap().to_owned();
    let (st1, r1) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": b1,
            "actionId": "same-id", "kind": "approve", "turn": "t1", "id": "req-X", "revision": "r1"
        }),
    )
    .await;
    assert_eq!(st1, 200);
    assert_eq!(r1["state"], "applied");

    // 同 actionId 改决定（approve -> reject）必须返回 409
    let (st_conflict, _) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": b1,
            "actionId": "same-id", "kind": "reject", "turn": "t1", "id": "req-X", "revision": "r1"
        }),
    )
    .await;
    assert_eq!(st_conflict, 409);

    // 重新挂回同一对象取新票，同 actionId + 同指纹重放应只读返回 applied 且零二次执行
    *pf.pending.lock().unwrap() = Some(make_pending_permission(
        "t1",
        "req-X",
        "r1",
        vec!["approve", "reject"],
    ));
    let (_, view2) = get_json(&app, VIEW, &cookie).await;
    let b2 = view2["binding"].as_str().unwrap().to_owned();
    assert_ne!(b1, b2);
    let (st_replay, r_replay) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": b2,
            "actionId": "same-id", "kind": "approve", "turn": "t1", "id": "req-X", "revision": "r1"
        }),
    )
    .await;
    assert_eq!(st_replay, 200);
    assert_eq!(r_replay["state"], "applied");
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn agy_p4_t23_rejects_unknown_fields() {
    let st = setup_state_with_tool();
    let cookie = paired_cookie(&st, "t23-unknown-field");
    let app = router(st);
    let (status, _) = post_json(
        &app,
        POST,
        &cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": "d-none",
            "actionId": "unk-1", "kind": "approve", "turn": "t1", "id": "req-1", "revision": "r1",
            "extra": true
        }),
    )
    .await;
    assert_eq!(status, 400);
}

async fn decision_runtime(h: &Harness, cookie: &str, turn: &str) -> (Runtime, String, String) {
    let (_, v) = get_json(&h.app, VIEW, cookie).await;
    let mut rt = shared_runtime(h);
    rt.decisions_only = true;
    let scope = {
        let mut target = rt.fixture.as_ref().unwrap().target.lock().unwrap();
        target.turn = turn.into();
        target.host = TEST_HOST_ID.into();
        transport::binding(&target, "", &[], false).0
    };
    (rt, scope, v["viewId"].as_str().unwrap().into())
}

pub(super) fn shared_runtime(h: &Harness) -> Runtime {
    let mut rt = Runtime::new();
    rt.fixture = Some(Fixture {
        stop: Default::default(),
        sweeps: Default::default(),
        progress: Default::default(),
        target: std::sync::Mutex::new(
            h.rt.fixture
                .as_ref()
                .unwrap()
                .target
                .lock()
                .unwrap()
                .clone(),
        ),
        extra_views: Default::default(),
        closed_views: Default::default(),
        queue: std::sync::Mutex::new(false),
        attach: Default::default(),
        upload_writes: Default::default(),
        before_issue: Default::default(),
        busy: h.busy.clone(),
        child: h.child.clone(),
        dir: h.rt.fixture.as_ref().unwrap().dir.clone(),
        reads: Default::default(),
        received: Default::default(),
        count: Default::default(),
        before_claim: Default::default(),
        before_guard: Default::default(),
        before_reserve: Default::default(),
        before_submit: Default::default(),
        delayed: Default::default(),
        links: Default::default(),
    });
    rt
}

#[tokio::test]
async fn agy_p4_t25_cli_coexisting_send_and_mode_same_binding() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let (scope, view_id, turn) = shared_identity(&h).await;
    let mf = Arc::new(ModeFixture::new(
        scope,
        view_id.clone(),
        turn,
        true,
        Some("normal".into()),
        vec!["normal".into(), "plan".into()],
        "m1".into(),
    ));
    // 在已有 Send Fixture 的 Runtime 上叠加 ModeFixture
    let mut rt = shared_runtime(&h);
    rt.mode_fixture = Some(mf.clone());
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));

    let (vs, view) = get_json(&app, VIEW, &h.cookie).await;
    assert_eq!(vs, 200);
    let binding = view["binding"].as_str().unwrap().to_owned();
    assert!(
        binding.starts_with("s-") || binding.starts_with("q-"),
        "existing CLI send/queue binding must not be overwritten, got {binding}"
    );
    assert_eq!(view["viewId"], view_id);
    let allowed = view["allowed"].as_array().unwrap();
    assert!(allowed.iter().any(|v| v == "send"));
    assert!(allowed.iter().any(|v| v == "mode"));

    // 同一 binding 可正常执行 Mode
    let (ms, mr) = post_json(
        &app,
        POST,
        &h.cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "coexist-mode", "kind": "mode", "revision": "m1", "value": "plan"
        }),
    )
    .await;
    assert_eq!(ms, 200);
    assert_eq!(mr["state"], "applied");
    assert_eq!(mf.switch_count.load(Ordering::SeqCst), 1);

    // 同一 binding 仍可正常执行 Send
    let (ss, sr) = post_json(
        &app,
        POST,
        &h.cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": binding,
            "actionId": "coexist-send", "kind": "send", "text": "ping", "objectIds": []
        }),
    )
    .await;
    assert_eq!(ss, 200);
    assert!(matches!(
        sr["state"].as_str(),
        Some("applied") | Some("accepted") | Some("checking")
    ));
}

#[tokio::test]
async fn agy_p4_t25_consumption_rechecks_mode_identity_and_eligibility() {
    for change in [
        "current",
        "busy",
        "proven",
        "options",
        "revision",
        "next-lock",
        "links-lock",
    ] {
        let h = Harness::new();
        let st = h.state.clone();
        let cookie = paired_cookie(&st, "mode-race");
        let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;
        let mf = Arc::new(ModeFixture::new(
            scope,
            physical_view,
            "t1".into(),
            true,
            Some("normal".into()),
            vec!["normal".into(), "plan".into()],
            "m1".into(),
        ));

        rt.mode_fixture = Some(mf.clone());
        let app = router_with_runtime(st, Arc::new(|| Ok(vec![])), Arc::new(rt));
        let (_, view) = get_json(&app, VIEW, &cookie).await;
        let live = mf.clone();
        *mf.before_accept.lock().unwrap() = Some(Box::new(move || match change {
            "current" => *live.current_mode.lock().unwrap() = Some("plan".into()),
            "busy" => *live.busy.lock().unwrap() = true,
            "proven" => *live.proven.lock().unwrap() = false,
            "options" => live.modes.lock().unwrap().clear(),
            "next-lock" | "links-lock" => {
                assert!(std::thread::spawn(move || {
                    if change == "next-lock" {
                        let _guard = live.next_turn_mode.lock().unwrap();
                        panic!("synthetic next lock fault");
                    }
                    let _guard = live.links.lock().unwrap();
                    panic!("synthetic links lock fault");
                })
                .join()
                .is_err());
            }
            _ => *live.mode_revision.lock().unwrap() = "m2".into(),
        }));
        let (_, body) = post_json(
            &app,
            POST,
            &cookie,
            &json!({
                "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": view["binding"],
                "actionId": "mode-race", "kind": "mode", "revision": "m1", "value": "plan"
            }),
        )
        .await;
        assert_eq!(mf.switch_count.load(Ordering::SeqCst), 0, "{change}");
        assert_eq!(body["state"], "notSent", "{change}");
    }
}

#[tokio::test]
async fn agy_p4_t23_frozen_content_id_and_consumer_faults() {
    for change in ["wrong-id", "revoked", "poison", "content"] {
        let h = Harness::new();
        let st = h.state.clone();
        let cookie = paired_cookie(&st, "pending-race");
        let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;
        let pf = Arc::new(PendingFixture::new(
            ProcessForm::Cli,
            scope,
            physical_view,
            "t1".into(),
            vec![Operation::Approve],
            Some(make_pending_permission("t1", "A", "r1", vec!["approve"])),
            None,
        ));

        rt.pending_fixture = Some(pf.clone());
        let app = router_with_runtime(st.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
        let (_, view) = get_json(&app, VIEW, &cookie).await;
        let live = pf.clone();
        *pf.before_accept.lock().unwrap() = Some(Box::new(move || match change {
            "content" => live.pending.lock().unwrap().as_mut().unwrap().summary = "Changed".into(),
            "revoked" => live.proven_ops.lock().unwrap().clear(),
            "poison" => {
                assert!(std::thread::spawn(move || {
                    let _guard = live.proven_ops.lock().unwrap();
                    panic!("synthetic lock fault")
                })
                .join()
                .is_err());
            }
            _ => {}
        }));
        let (status, body) = post_json(
            &app,
            POST,
            &cookie,
            &json!({
                "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": view["binding"],
                "actionId": "pending-race", "kind": "approve", "turn":"t1",
                "id": if change == "wrong-id" { "B" } else { "A" }, "revision":"r1"
            }),
        )
        .await;
        assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 0, "{change}");
        match change {
            "wrong-id" => assert_eq!(status, 409),
            "poison" => assert!(status.is_server_error()),
            _ => assert_eq!(body["state"], "notSent"),
        }
        let locks: i64 = st.store.with(|c| {
            c.query_row("SELECT count(*) FROM agy_decision_locks", [], |r| r.get(0))
                .unwrap()
        });
        assert_eq!(locks, 0, "{change}");
    }
}

#[tokio::test]
async fn agy_p4_t23_shadow_failure_keeps_original_unknown_without_retry() {
    let dir = tempfile::tempdir().unwrap();
    let h = Harness::new();
    let st = h.state.clone();
    let cookie = paired_cookie(&st, "shadow-fault");
    let (mut rt, scope, physical_view) = decision_runtime(&h, &cookie, "t1").await;
    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        physical_view,
        "t1".into(),
        vec![Operation::Approve],
        Some(make_pending_permission("t1", "A", "r1", vec!["approve"])),
        Some(dir.path().to_owned()),
    ));

    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(st, Arc::new(|| Ok(vec![])), Arc::new(rt));
    let (_, view) = get_json(&app, VIEW, &cookie).await;
    let req = json!({
        "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": view["binding"],
        "actionId": "a1", "kind": "approve", "turn":"t1", "id":"A", "revision":"r1"
    });
    let _ = post_json(&app, POST, &cookie, &req).await;
    let (_, receipt) = get_json(&app, GET, &cookie).await;
    assert_eq!(receipt["state"], "unknown");
    let (_, replay) = post_json(&app, POST, &cookie, &req).await;
    assert_eq!(replay["state"], "unknown");
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 1);
}

async fn shared_identity(h: &Harness) -> (String, String, String) {
    let (_, v) = get_json(&h.app, VIEW, &h.cookie).await;
    let mut target =
        h.rt.fixture
            .as_ref()
            .unwrap()
            .target
            .lock()
            .unwrap()
            .clone();
    target.host = TEST_HOST_ID.into();
    (
        transport::binding(&target, "", &[], false).0,
        v["viewId"].as_str().unwrap().into(),
        target.turn,
    )
}

#[tokio::test]
async fn agy_p4_t23_shared_busy_pending_without_queue() {
    let h = Harness::new();
    let (scope, view_id, turn) = shared_identity(&h).await;
    let mut rt = shared_runtime(&h);
    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        view_id.clone(),
        turn.clone(),
        vec![Operation::Approve],
        Some(make_pending_permission(&turn, "A", "r1", vec!["approve"])),
        None,
    ));
    rt.pending_fixture = Some(pf.clone());
    *h.busy.lock().unwrap() = true;
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
    let (status, view) = get_json(&app, VIEW, &h.cookie).await;
    assert_eq!(status, 200);
    assert_eq!(view["allowed"], json!(["approve"]));
    assert_eq!(view["viewId"], view_id);
    let (_, receipt) = post_json(
        &app,
        POST,
        &h.cookie,
        &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": view["binding"],
            "actionId":"busy-approval", "kind":"approve", "turn":turn, "id":"A", "revision":"r1"
        }),
    )
    .await;
    assert_eq!(receipt["state"], "applied");
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn agy_p4_t23_shared_pending_blocks_old_send_and_queue() {
    for queue in [false, true] {
        let h = Harness::new();
        let (scope, view_id, turn) = shared_identity(&h).await;
        let mut rt = shared_runtime(&h);
        *rt.fixture.as_ref().unwrap().queue.lock().unwrap() = queue;
        let pf = Arc::new(PendingFixture::new(
            ProcessForm::Cli,
            scope,
            view_id,
            turn.clone(),
            vec![Operation::Approve],
            None,
            None,
        ));
        rt.pending_fixture = Some(pf.clone());
        let rt = Arc::new(rt);
        let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), rt.clone());
        let (_, v) = get_json(&app, VIEW, &h.cookie).await;
        *pf.pending.lock().unwrap() =
            Some(make_pending_permission(&turn, "A", "r1", vec!["approve"]));
        let (status, body) = post_json(&app, POST, &h.cookie, &json!({
            "expectedHostId": TEST_HOST_ID, "sessionId": SID, "binding": v["binding"],
            "actionId":"old-send", "kind":"send", "text":"ping", "objectIds":[], "queueOnly":queue
        })).await;
        assert!(
            status == 409 || body["state"] == "notSent",
            "queue={queue} status={status}"
        );
        assert_eq!(rt.fixture.as_ref().unwrap().count.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn agy_p4_t25_shared_foreign_mode_not_attached() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let (scope, view_id, turn) = shared_identity(&h).await;
    let mut rt = shared_runtime(&h);
    rt.mode_fixture = Some(Arc::new(ModeFixture::new(
        scope,
        format!("{view_id}-other"),
        turn,
        true,
        Some("normal".into()),
        vec!["plan".into()],
        "m1".into(),
    )));
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
    let (_, view) = get_json(&app, VIEW, &h.cookie).await;
    assert_eq!(view["viewId"], view_id);
    assert_eq!(view["allowed"], json!(["send"]));
    assert!(view["currentMode"].is_null());
}

#[tokio::test]
async fn agy_p4_t26_formal_result_is_bound_to_original_plan() {
    use crate::services::antigravity_control::receipt::Outcome;
    for case in [
        "approve",
        "version",
        "content",
        "accepted",
        "unknown",
        "missing",
        "wrong-link",
        "channel",
        "owner",
        "object",
        "kind",
        "fingerprint",
        "reference",
        "missing-now",
        "denied",
    ] {
        let h = Harness::new();
        let (mut rt, scope, view) = decision_runtime(&h, &h.cookie, "t1").await;
        let plan = Pending {
            id: "plan".into(),
            turn: "t1".into(),
            revision: "v1".into(),
            r#type: "plan".into(),
            choices: vec!["acceptPlan".into()],
            summary: "Review".into(),
            questions: vec![],
            plan_full_content: Some(true),
            plan_text: Some("Full text".into()),
        };
        let pf = Arc::new(PendingFixture::new(
            ProcessForm::Cli,
            scope,
            view,
            "t1".into(),
            vec![Operation::AcceptPlan],
            Some(plan),
            None,
        ));
        rt.pending_fixture = Some(pf.clone());
        let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
        let (_, v) = get_json(&app, VIEW, &h.cookie).await;
        let live = pf.clone();
        *pf.before_accept.lock().unwrap() = Some(Box::new(move || match case {
            "content" => {
                live.pending.lock().unwrap().as_mut().unwrap().plan_text = Some("Other".into())
            }
            "version" => live.pending.lock().unwrap().as_mut().unwrap().revision = "v2".into(),
            "denied" => live.proven_ops.lock().unwrap().clear(),
            "accepted" => *live.outcome.lock().unwrap() = Some(Outcome::Accepted),
            "unknown" => *live.outcome.lock().unwrap() = Some(Outcome::Unknown),
            "channel" | "owner" | "object" | "kind" | "fingerprint" | "reference"
            | "missing-now" => *live.result_fault.lock().unwrap() = Some(case),
            "missing" | "wrong-link" => live.delayed.store(true, Ordering::SeqCst),
            _ => {}
        }));
        let request = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"acceptPlan","id":"plan","revision":"v1","turn":"t1"});
        let (_, r) = post_json(&app, POST, &h.cookie, &request).await;
        let state = match case {
            "approve" => "applied",
            "version" | "content" | "denied" => "notSent",
            "accepted" => "accepted",
            _ => "unknown",
        };
        assert_eq!(r["state"], state, "{case}");
        let calls = usize::from(state != "notSent");
        assert_eq!(pf.decide_calls.load(Ordering::SeqCst), calls);
        if matches!(case, "missing" | "wrong-link") {
            let mut links = pf.links.lock().unwrap();
            if case == "missing" {
                links.clear()
            } else {
                links.values_mut().next().unwrap().fingerprint = "unrelated".into();
            }
            pf.delayed.store(false, Ordering::SeqCst);
        }
        let (_, read) = get_json(&app, GET, &h.cookie).await;
        assert_eq!(read["state"], state, "{case}");
        let (_, old) = post_json(&app, POST, &h.cookie, &request).await;
        assert_eq!(old["state"], state);
        assert_eq!(pf.decide_calls.load(Ordering::SeqCst), calls);
    }
}

async fn install_shared_pending(h: &mut Harness) -> Arc<PendingFixture> {
    let (scope, view, turn) = shared_identity(h).await;
    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        view,
        turn,
        vec![Operation::Approve],
        None,
        None,
    ));
    let mut rt = shared_runtime(h);
    rt.fixture.as_ref().unwrap().attach.store(
        h.fixture().attach.load(Ordering::Acquire),
        Ordering::Release,
    );
    rt.pending_fixture = Some(pf.clone());
    h.rt = Arc::new(rt);
    h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    pf
}

#[tokio::test]
async fn agy_p4_t23_pending_blocks_other_device_and_upload_at_issue() {
    for late in [false, true] {
        let mut h = Harness::with_upload();
        let pf = install_shared_pending(&mut h).await;
        let other = paired_cookie(&h.state, "second-phone");
        let (_, v) = get_json(&h.app, VIEW, &other).await;
        assert_eq!(v["allowed"], json!(["send", "attach"]));
        let issue = move || {
            *pf.pending.lock().unwrap() =
                Some(make_pending_permission(&pf.turn, "r", "v", vec!["approve"]))
        };
        if late {
            *h.fixture().before_issue.lock().unwrap() = Some(Box::new(move |_| issue()));
        } else {
            issue();
        }
        let mut req=req_raw("POST","/m/api/v1/session-attachment?agent_type=antigravity&interaction_route=antigravity_cli&session_id=agy:cli:100:17:a&expected_host_id=test-host-stable&name=test.txt",Some(&other),Some("body"));
        req.headers_mut().insert(
            "x-antigravity-expected-binding",
            v["binding"].as_str().unwrap().parse().unwrap(),
        );
        let r = h.app.clone().oneshot(req).await.unwrap();
        assert_eq!(r.status(), 409);
        let (_, other_view) = get_json(&h.app, VIEW, &other).await;
        assert_eq!(other_view["allowed"], json!([]));
        assert!(other_view["pending"].is_null());
        assert_eq!(
            h.state.store.with(|c| c
                .query_row("SELECT count(*) FROM agy_uploads", [], |r| r
                    .get::<_, i64>(0))
                .unwrap()),
            0
        );
    }
}

#[tokio::test]
async fn agy_p4_t23_pending_at_claim_keeps_queue_and_completion() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new();
    let pf = install_shared_pending(&mut h).await;
    h.enqueue_busy().await;
    h.complete(0);
    let live = pf.clone();
    *h.fixture().before_claim.lock().unwrap() = Some(Box::new(move || {
        *live.pending.lock().unwrap() = Some(make_pending_permission(
            &live.turn,
            "r",
            "v",
            vec!["approve"],
        ))
    }));
    let (_listener, worker) = h.run_listener();
    h.tick().await;
    assert_eq!(h.count(), 0);
    assert_eq!(
        h.state.store.with(|c| c
            .query_row("SELECT count(*) FROM agy_outbox", [], |r| r
                .get::<_, i64>(0))
            .unwrap()),
        1
    );
    *pf.pending.lock().unwrap() = None;
    h.rt.wake();
    h.await_count(1).await;
    h.rt.close();
    worker.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t23_app_pending_blocks_second_device_and_rechecks_board() {
    let h = AppHarness::new(true);
    let (_, v) = get_json(&h.app, APP_VIEW, &h.cookie).await;
    drop(h.app);
    let mut rt = Arc::try_unwrap(h.rt).ok().unwrap();
    let target = &rt.app_fixture.as_ref().unwrap().original;
    let pf = Arc::new(PendingFixture::new(
        ProcessForm::App,
        target.scope_key(),
        v["viewId"].as_str().unwrap().into(),
        target.turn.clone(),
        vec![Operation::Approve],
        None,
        None,
    ));
    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
    let other = paired_cookie(&h.state, "app-two");
    let (_, old) = get_json(&app, APP_VIEW, &other).await;
    *pf.pending.lock().unwrap() = Some(make_pending_permission(
        &pf.turn,
        "req",
        "v",
        vec!["approve"],
    ));
    let (_, fresh) = get_json(&app, APP_VIEW, &other).await;
    assert_eq!(fresh["allowed"], json!([]));
    let (_, r) = post_json(
        &app,
        POST,
        &other,
        &serde_json::from_str(&app_race_send(&old)).unwrap(),
    )
    .await;
    assert_ne!(r["state"], "applied");
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
    let (_, p) = get_json(&app, APP_VIEW, &h.cookie).await;
    assert_eq!(p["allowed"], json!(["approve"]));
    let board = h.drift.clone();
    *pf.before_accept.lock().unwrap() = Some(Box::new(move || board.lock().unwrap().set("second")));
    let (_,r)=post_json(&app,POST,&h.cookie,&json!({"expectedHostId":TEST_HOST_ID,"sessionId":APP_SID,"binding":p["binding"],"actionId":"a1","kind":"approve","turn":pf.turn,"id":"req","revision":"v"})).await;
    assert_eq!(r["state"], "notSent");
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agy_p4_t23_decision_throttled_once_and_consumption_rechecks_window() {
    let h = Harness::new();
    let (mut rt, scope, view) = decision_runtime(&h, &h.cookie, "t").await;
    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        view,
        "t".into(),
        vec![Operation::Approve],
        Some(make_pending_permission("t", "A", "r", vec!["approve"])),
        None,
    ));
    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
    let (_, v) = get_json(&app, VIEW, &h.cookie).await;
    let sid = h.current_sid.clone();
    *pf.before_accept.lock().unwrap() = Some(Box::new(move || {
        *sid.lock().unwrap() = "agy:cli:101:17:a".into()
    }));
    let req = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"approve","id":"A","turn":"t","revision":"r"});
    for _ in 0..20 {
        let (status, r) = post_json(&app, POST, &h.cookie, &req).await;
        assert_eq!(status, 200);
        assert_eq!(r["state"], "notSent");
    }
    assert_eq!(post_json(&app, POST, &h.cookie, &req).await.0, 429);
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agy_p4_t25_proven_exit_and_frozen_options() {
    let h = Harness::new();
    let (mut rt, scope, view) = decision_runtime(&h, &h.cookie, "t").await;
    let mut fixture = ModeFixture::new(
        scope,
        view,
        "t".into(),
        true,
        Some("plan".into()),
        vec![
            "review".into(),
            "auto".into(),
            "unverified".into(),
            "review\n".into(),
        ],
        "m".into(),
    );
    fixture.safe_options.push("review".into());
    let mf = Arc::new(fixture);
    rt.mode_fixture = Some(mf.clone());
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
    let (_, v) = get_json(&app, VIEW, &h.cookie).await;
    assert_eq!(v["modes"], json!(["review"]));
    mf.modes.lock().unwrap().push("normal".into());
    let mut req = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"new-option","kind":"mode","revision":"m","value":"normal"});
    assert_eq!(post_json(&app, POST, &h.cookie, &req).await.0, 409);
    req["actionId"] = json!("old-choice");
    req["value"] = json!("review");
    assert_eq!(
        post_json(&app, POST, &h.cookie, &req).await.1["state"],
        "notSent"
    );
    let (_, fresh) = get_json(&app, VIEW, &h.cookie).await;
    req["binding"] = fresh["binding"].clone();
    req["actionId"] = json!("exit");
    assert_eq!(
        post_json(&app, POST, &h.cookie, &req).await.1["state"],
        "applied"
    );
    assert_eq!(mf.switch_count.load(Ordering::SeqCst), 1);
    assert_eq!(mf.next_turn_mode.lock().unwrap().as_deref(), Some("review"));
}

#[tokio::test]
async fn agy_p4_t25_missing_or_wrong_mode_result_stays_unknown() {
    for fault in [
        "channel",
        "owner",
        "object",
        "kind",
        "fingerprint",
        "reference",
        "missing-now",
    ] {
        let h = Harness::new();
        let (mut rt, scope, view) = decision_runtime(&h, &h.cookie, "t").await;
        let mf = Arc::new(ModeFixture::new(
            scope,
            view,
            "t".into(),
            true,
            Some("normal".into()),
            vec!["plan".into()],
            "m1".into(),
        ));
        *mf.result_fault.lock().unwrap() = Some(fault);
        rt.mode_fixture = Some(mf.clone());
        let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
        let (_, v) = get_json(&app, VIEW, &h.cookie).await;
        let req = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"mode","revision":"m1","value":"plan"});
        assert_eq!(
            post_json(&app, POST, &h.cookie, &req).await.1["state"],
            "unknown",
            "{fault}"
        );
        assert_eq!(
            get_json(&app, GET, &h.cookie).await.1["state"],
            "unknown",
            "{fault}"
        );
        assert_eq!(mf.switch_count.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn agy_p4_t23_f3_revoked_view() {
    let h = Harness::new();
    let (mut rt, scope, view) = decision_runtime(&h, &h.cookie, "t").await;
    let b = paired_cookie(&h.state, "extra");
    let pf = Arc::new(PendingFixture::new(
        ProcessForm::Cli,
        scope,
        view,
        "t".into(),
        vec![Operation::Approve],
        Some(make_pending_permission("t", "r", "v", vec!["approve"])),
        None,
    ));
    pf.extra_views
        .lock()
        .unwrap()
        .push(decision_runtime(&h, &b, "t").await.2);
    rt.pending_fixture = Some(pf.clone());
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
    let (_, v) = get_json(&app, VIEW, &b).await;
    assert_eq!(v["allowed"], json!(["approve"]));
    let live = pf.clone();
    *pf.before_accept.lock().unwrap() =
        Some(Box::new(move || live.extra_views.lock().unwrap().clear()));
    let (_,r)=post_json(&app,POST,&b,&json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"approve","turn":"t","id":"r","revision":"v"})).await;
    assert_eq!(r["state"], "notSent");
    assert_eq!(get_json(&app, GET, &b).await.1["state"], "notSent");
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agy_p4_t23_f3_disconnect() {
    let mut h = Harness::new();
    let pf = install_shared_pending(&mut h).await;
    *pf.pending.lock().unwrap() =
        Some(make_pending_permission(&pf.turn, "r", "v", vec!["approve"]));
    let (_, v) = get_json(&h.app, VIEW, &h.cookie).await;
    assert_eq!(v["allowed"], json!(["approve"]));
    h.fixture().progress.lock().unwrap().disconnected = true;
    let (_,r)=post_json(&h.app,POST,&h.cookie,&json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"approve","turn":pf.turn,"id":"r","revision":"v"})).await;
    assert_eq!(r["state"], "notSent");
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 0);
    assert_eq!(get_json(&h.app, VIEW, &h.cookie).await.0, 409);
}

#[tokio::test]
async fn agy_p4_t25_f3_busy_before_issue() {
    for condition in ["busy", "child", "pending", "disconnected"] {
        let h = Harness::new();
        let (mut rt, scope, view) = decision_runtime(&h, &h.cookie, "t").await;
        rt.mode_fixture = Some(Arc::new(ModeFixture::new(
            scope,
            view,
            "t".into(),
            true,
            Some("normal".into()),
            vec!["plan".into()],
            "m".into(),
        )));
        let f = rt.fixture.as_ref().unwrap();
        match condition {
            "busy" => *h.busy.lock().unwrap() = true,
            "child" => *h.child.lock().unwrap() = true,
            "pending" => f.progress.lock().unwrap().pending = true,
            _ => f.progress.lock().unwrap().disconnected = true,
        }
        let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), Arc::new(rt));
        let (s, v) = get_json(&app, VIEW, &h.cookie).await;
        assert!(
            s == 409
                || (v["allowed"] == json!([]) && v["binding"].is_null() && v["modes"].is_null()),
            "{condition}"
        );
    }
}

#[tokio::test]
async fn agy_p4_t23_f3_no_send_relay() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new();
    let _pf = install_shared_pending(&mut h).await;
    h.enqueue_busy().await;
    h.complete(0);
    drop(h.app);
    Arc::get_mut(&mut h.rt).unwrap().decisions_only = true;
    h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    let mut listener = crate::remote::antigravity_control::runtime::Listener(h.rt.clone());
    if let Some(worker) = listener.start(h.state.clone()) {
        h.tick().await;
        h.rt.close();
        worker.await.unwrap();
    }
    assert_eq!(h.count(), 0);
    assert_eq!(
        h.state.store.with(|c| c
            .query_row("SELECT count(*) FROM agy_outbox", [], |r| r
                .get::<_, i64>(0))
            .unwrap()),
        1
    );
    drop(h.app);
    // Listener::drop 会关停本代，保留原监听，仅恢复同一目标的 Send 资格作对照。
    drop(h.rt);
    Arc::get_mut(&mut listener.0).unwrap().decisions_only = false;
    h.rt = listener.0.clone();
    h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    let worker = listener.start(h.state.clone()).unwrap();
    h.await_count(1).await;
    h.rt.close();
    worker.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t23_f3_decision_only_rejects_old_message_queue_and_upload_tickets() {
    let mut h = Harness::with_upload();
    let pf = install_shared_pending(&mut h).await;
    *h.fixture().queue.lock().unwrap() = true;
    let old = h.call(VIEW, None, 200).await;
    assert_eq!(old["allowed"], json!(["send", "queue", "attach"]));
    drop(h.app);
    Arc::get_mut(&mut h.rt).unwrap().decisions_only = true;
    h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    for queue in [false, true] {
        let mut send = send_from(&old);
        send["queueOnly"] = json!(queue);
        if queue {
            assert_eq!(post_json(&h.app, POST, &h.cookie, &send).await.0, 409);
            send["actionId"] = json!("queued");
        }
        assert_eq!(post_json(&h.app, POST, &h.cookie, &send).await.0, 403);
    }
    assert_eq!(
        get_json(&h.app, &VIEW.replace("/view?", "/outbox?"), &h.cookie)
            .await
            .0,
        403
    );
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":old["binding"],"actionId":"edit","kind":"pause","revision":"0"});
    assert_eq!(
        post_json(&h.app, "/m/api/v1/antigravity/outbox", &h.cookie, &edit)
            .await
            .0,
        403
    );
    let mut req=req_raw("POST","/m/api/v1/session-attachment?agent_type=antigravity&interaction_route=antigravity_cli&session_id=agy:cli:100:17:a&expected_host_id=test-host-stable&name=test.txt",Some(&h.cookie),Some("body"));
    req.headers_mut().insert(
        "x-antigravity-expected-binding",
        old["binding"].as_str().unwrap().parse().unwrap(),
    );
    assert_eq!(h.app.clone().oneshot(req).await.unwrap().status(), 403);
    assert_eq!(h.fixture().upload_writes.load(Ordering::Acquire), 0);
    assert_eq!(h.count(), 0);
    *pf.pending.lock().unwrap() =
        Some(make_pending_permission(&pf.turn, "r", "v", vec!["approve"]));
    let v = h.call(VIEW, None, 200).await;
    assert_eq!(v["allowed"], json!(["approve"]));
    let (_,r)=post_json(&h.app,POST,&h.cookie,&json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"approval","kind":"approve","turn":pf.turn,"id":"r","revision":"v"})).await;
    assert_eq!(r["state"], "applied");
    assert_eq!(pf.decide_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn agy_p4_t23_f4_cli_denials_survive_restore() {
    let mut h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let old = h.call(VIEW, None, 200).await;
    let send = send_from(&old);
    let mut queue = send.clone();
    queue["queueOnly"] = json!(true);
    queue["actionId"] = json!("queued");
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":old["binding"],"actionId":"edit","kind":"pause","revision":"0"});
    for restricted in [true, false] {
        drop(h.app);
        Arc::get_mut(&mut h.rt).unwrap().decisions_only = restricted;
        h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
        for (path, body) in [
            (POST, &send),
            (POST, &queue),
            ("/m/api/v1/antigravity/outbox", &edit),
        ] {
            let (status, _) = post_json(&h.app, path, &h.cookie, body).await;
            assert_eq!(
                status,
                if restricted {
                    403
                } else if path == POST {
                    200
                } else {
                    409
                }
            );
            let get = GET.replace("a1", body["actionId"].as_str().unwrap());
            assert_eq!(h.call(&get, None, 200).await["state"], "notSent");
        }
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t23_f4_app_denial_survives_restore() {
    let mut h = AppHarness::new(true);
    let old = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
    let mut send = send_from(&old);
    send["actionId"] = json!("app1");
    for restricted in [true, false] {
        drop(h.app);
        Arc::get_mut(&mut h.rt).unwrap().decisions_only = restricted;
        h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
        let (status, _) = post_json(&h.app, POST, &h.cookie, &send).await;
        assert_eq!(status, if restricted { 403 } else { 200 });
        assert_eq!(
            check(&h.app, APP_GET, Some(&h.cookie), None, 200).await["state"],
            "notSent"
        );
        assert_eq!(h.calls.load(Ordering::Acquire), 0);
    }
}

#[tokio::test]
async fn agy_p4_t23_f4_empty_view_checks_identity() {
    let mut h = Harness::new();
    drop(h.app);
    Arc::get_mut(&mut h.rt).unwrap().decisions_only = true;
    h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    for path in [VIEW, APP_VIEW] {
        h.call(&path.replace(TEST_HOST_ID, "other"), None, 409)
            .await;
    }
    h.rt.close();
    for path in [VIEW, APP_VIEW] {
        h.call(path, None, 409).await;
    }
}

#[tokio::test]
async fn agy_p4_t23_f4_unknown_is_preserved() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new();
    let request = h.action().await.to_string();
    h.fixture().delayed.store(true, Ordering::Release);
    assert_eq!(h.call(POST, Some(&request), 200).await["state"], "unknown");
    drop(h.app);
    Arc::get_mut(&mut h.rt).unwrap().decisions_only = true;
    h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    assert_eq!(h.call(POST, Some(&request), 200).await["state"], "unknown");
    assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_p4_t23_f4_unowned_or_unobserved_ticket_is_not_registered() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new();
    let send = h.action().await;
    let other = paired_cookie(&h.state, "other-f4");
    drop(h.app);
    Arc::get_mut(&mut h.rt).unwrap().decisions_only = true;
    h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    let mut forged = send.clone();
    forged["binding"] = json!("s-forged");
    assert_eq!(post_json(&h.app, POST, &h.cookie, &forged).await.0, 409);
    assert_eq!(post_json(&h.app, POST, &other, &send).await.0, 409);
    let empty = router(h.state.clone());
    assert_eq!(post_json(&empty, POST, &h.cookie, &send).await.0, 403);
    assert_eq!(
        h.state.store.with(|c| c
            .query_row("SELECT count(*) FROM agy_actions", [], |r| r
                .get::<_, i64>(0))
            .unwrap()),
        0
    );
}

#[tokio::test]
async fn agy_p4_t23_f4_missing_card_without_decisions() {
    let mut h = Harness::new();
    drop(h.app);
    Arc::get_mut(&mut h.rt).unwrap().decisions_only = true;
    h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    let readonly = h.call(VIEW, None, 200).await;
    assert_eq!(readonly["allowed"], json!([]));
    *h.current_sid.lock().unwrap() = "agy:cli:100:17:b".into();
    h.call(VIEW, None, 409).await;
    h.call(&VIEW.replace(SID, "agy:cli:100:17:b"), None, 409)
        .await;
    let mut a = AppHarness::new(true);
    drop(a.app);
    Arc::get_mut(&mut a.rt).unwrap().decisions_only = true;
    Arc::get_mut(&mut a.state).unwrap().fresh_session_snapshot = Box::new(|_| {
        crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
            sessions: vec![],
            total_count: 0,
            waiting_count: 0,
        })
    });
    a.app = router_with_runtime(a.state.clone(), Arc::new(|| Ok(vec![])), a.rt.clone());
    assert_eq!(get_json(&a.app, APP_VIEW, &a.cookie).await.0, 409);
    assert_eq!(a.calls.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn agy_p4_t28_r3_pending_ticket_is_not_an_outbox_permit() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for approval in [true, false] {
        let mut h = Harness::with_upload();
        let pf = install_shared_pending(&mut h).await;
        h.paused_head().await;
        let old = h.call(VIEW, None, 200).await;
        *pf.pending.lock().unwrap() =
            Some(make_pending_permission(&pf.turn, "r", "v", vec!["approve"]));
        if !approval {
            pf.proven_ops.lock().unwrap().clear();
        }
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["viewId"], old["viewId"]);
        assert_eq!(
            v["allowed"],
            if approval {
                json!(["approve"])
            } else {
                json!([])
            }
        );
        let unused = h.call(VIEW, None, 200).await;
        let edit = relay_edit(&v, "denied-resume", "resume");
        h.call(OUT, Some(&edit), 409).await;
        h.call(OUT, Some(&relay_edit(&old, "old-resume", "resume")), 409)
            .await;
        h.call(OUT, Some(&relay_edit(&old, "old-pause", "pause")), 409)
            .await;
        for kind in ["retract", "takeBack"] {
            let mut edit: Value = serde_json::from_str(&item_edit(&old, kind)).unwrap();
            edit["actionId"] = json!(format!("old-{kind}"));
            h.call(OUT, Some(&edit.to_string()), 409).await;
        }
        assert_eq!(
            h.call(&GET.replace("a1", "denied-resume"), None, 200).await["state"],
            "notSent"
        );
        assert_eq!(
            h.call(VIEW, None, 200).await["outbox"]["revision"],
            old["outbox"]["revision"]
        );
        if approval {
            let req = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"approval","kind":"approve","turn":pf.turn,"id":"r","revision":"v"});
            assert_eq!(
                h.call(POST, Some(&req.to_string()), 200).await["state"],
                "applied"
            );
        }
        *pf.pending.lock().unwrap() = None;
        h.call(OUT, Some(&edit), 409).await;
        h.call(OUT, Some(&relay_edit(&unused, "never-used", "resume")), 409)
            .await;
        h.call(OUT, Some(&item_edit(&v, "retract")), 409).await;
        let mut msg = send_from(&v);
        msg["actionId"] = json!("new-send");
        h.call(POST, Some(&msg.to_string()), 409).await;
        let mut upload=req_raw("POST","/m/api/v1/session-attachment?agent_type=antigravity&interaction_route=antigravity_cli&session_id=agy:cli:100:17:a&expected_host_id=test-host-stable&name=test.txt",Some(&h.cookie),Some("body"));
        upload.headers_mut().insert(
            "x-antigravity-expected-binding",
            v["binding"].as_str().unwrap().parse().unwrap(),
        );
        assert_ne!(h.app.clone().oneshot(upload).await.unwrap().status(), 200);
        assert_eq!(h.fixture().upload_writes.load(Ordering::Acquire), 0);
        let fresh = h.call(VIEW, None, 200).await;
        assert_eq!(fresh["outbox"]["paused"], true);
        assert_eq!(fresh["outbox"]["revision"], old["outbox"]["revision"]);
        let mut take: Value = serde_json::from_str(&item_edit(&fresh, "takeBack")).unwrap();
        take["actionId"] = json!("take-fresh");
        assert_eq!(
            h.call(OUT, Some(&take.to_string()), 200).await["draft"]["text"],
            "ping"
        );
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t28_r5_pending_hides_management() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new();
    let pf = install_shared_pending(&mut h).await;
    let (_, a) = h.jump_request("native").await;
    h.fixture().stop.delayed.store(true, Ordering::Release);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "unknown"
    );
    let v = h.call(VIEW, None, 200).await;
    assert!(
        v["allowed"]
            .as_array()
            .unwrap()
            .contains(&json!("manageQueue")),
        "{v}"
    );
    *pf.pending.lock().unwrap() =
        Some(make_pending_permission(&pf.turn, "r", "v", vec!["approve"]));
    let v = h.call(VIEW, None, 200).await;
    assert_eq!(v["allowed"], json!(["approve"]), "{v}");
}

#[tokio::test]
async fn agy_r6_t07_04_queue_ticket_cannot_become_direct() {
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    *h.busy.lock().unwrap() = true;
    let busy = h.call(VIEW, None, 200).await;
    assert_eq!(busy["allowed"], json!(["queue"]));
    assert!(busy["binding"].as_str().unwrap().starts_with("q-"));
    assert_eq!(busy["operationStatus"]["queue"]["availability"], "ready");
    assert_ne!(busy["operationStatus"]["send"]["availability"], "ready");
    *h.busy.lock().unwrap() = false;
    let body = send_from(&busy);
    h.call(POST, Some(&body.to_string()), 409).await;
    assert_eq!(h.count(), 0);
    assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
}
