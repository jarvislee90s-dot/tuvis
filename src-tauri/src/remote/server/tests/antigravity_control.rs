use super::*;
#[tokio::test]
async fn agy_p4_t14_no_adapter() {
    let st = test_state();
    let cookie = paired_cookie(&st, "p4-disabled");
    let data = serde_json::json!({"expectedHostId":TEST_HOST_ID,
        "sessionId":"agy:cli:100:17:a","binding":"expired",
        "actionId":"p4-sample-01","kind":"send","text":"ping","objectIds":[]});
    let r = router(st)
        .oneshot(req_raw(
            "POST",
            "/m/api/v1/antigravity/actions",
            Some(&cookie),
            Some(&data.to_string()),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert!(body_string(r).await.contains("antigravity_read_only"));
}

use crate::{
    monitor::antigravity::transcript,
    remote::antigravity_control::runtime::{AppBoard, Fixture, Runtime},
    services::antigravity_control::{evidence, transport},
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
#[tokio::test]
async fn agy_r6_t11_07_hold_blocks_view_and_registration() {
    use crate::database::dao::antigravity_control as ledger;
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let ready = h.call(VIEW, None, 200).await;
    assert_eq!(ready["sendState"], "ready");
    let other = paired_cookie(&h.state, "hold-second");
    let other_ready = check(&h.app, VIEW, Some(&other), None, 200).await;
    let mut target = h.fixture().target.lock().unwrap().clone();
    target.host = TEST_HOST_ID.into();
    let root_key = transport::hold_key(&target);
    let owner_cookie = paired_cookie(&h.state, "hold-owner");
    let owner = ledger::device_key("hold-owner");
    let paired: i64 = h
        .state
        .store
        .with(|c| ledger::grant(c, "hold-owner").unwrap());
    let scope = ledger::digest("scope", &["hold-owner"]);
    let view = ledger::digest("view", &["hold-owner"]);
    let fp = ledger::digest("fp", &["hold-owner"]);
    h.state.store.with(|c| {
        c.execute(
            "INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms,device_name,view)
             VALUES(?1,?2,'held-owner','agy:cli:100:17:a',?3,'send',?4,'observed',1,'owner',?5)",
            rusqlite::params![owner, target.host, scope, fp, view],
        )
        .unwrap();
        c.execute(
            "INSERT INTO agy_http_actions(device,host,action,request_digest,token_digest,pairing)
             VALUES(?1,?2,'held-owner',?3,?4,?5)",
            rusqlite::params![
                owner,
                target.host,
                ledger::digest("req", &["hold-owner"]),
                ledger::digest("tok", &["hold-owner"]),
                paired
            ],
        )
        .unwrap();
        c.execute(
            "INSERT INTO agy_send_holds(host,root_key,device,action,scope,view,created_ms)
             VALUES(?1,?2,?3,'held-owner',?4,?5,1)",
            rusqlite::params![target.host, root_key, owner, scope, view],
        )
        .unwrap();
    });
    // 先在原目标成功身份未变时验证：视图被 hold 阻断、旧票 POST 也被 hold 闸拒绝。
    for cookie in [h.cookie.clone(), other.clone()] {
        let blocked = check(&h.app, VIEW, Some(&cookie), None, 200).await;
        assert_eq!(blocked["sendState"], "action_pending");
        assert!(!blocked["allowed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "send"));
    }
    // 旧票在持有等待期间不能登记第二个动作或创建客户端；另一设备同根同样不行。
    let body = send_from(&ready);
    h.call(POST, Some(&body.to_string()), 409).await;
    let mut other_body = send_from(&other_ready);
    other_body["actionId"] = json!("other-send");
    other_body["text"] = json!("blocked");
    check(
        &h.app,
        POST,
        Some(&other),
        Some(&other_body.to_string()),
        409,
    )
    .await;
    let confirm = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"actionId":"held-owner","kind":"observed"});
    check(
        &h.app,
        "/m/api/v1/antigravity/confirm",
        Some(&other),
        Some(&confirm.to_string()),
        409,
    )
    .await;
    // 程序升级与服务换代不改变业务等待键；原根 hold 仍阻断视图签票。
    {
        let mut fixture = h.fixture().target.lock().unwrap();
        fixture.program = [9; 32];
        fixture.workspace = [8; 32];
        fixture.peer.service.pid += 1;
        fixture.peer.service.born += 1;
    }
    for cookie in [h.cookie.clone(), other.clone()] {
        let blocked = check(&h.app, VIEW, Some(&cookie), None, 200).await;
        assert_eq!(blocked["sendState"], "action_pending");
        assert!(!blocked["allowed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "send"));
    }
    assert_eq!(h.count(), 0);
    let held: (String, String) = h.state.store.with(|c| {
        c.query_row(
            "SELECT device,action FROM agy_send_holds WHERE host=?1 AND root_key=?2",
            rusqlite::params![target.host, root_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(held, (owner.clone(), "held-owner".into()));
    // 阳性对照：第二设备不能核销，但原配对主体可按原动作人工确认并释放同根等待。
    let confirmed = check(
        &h.app,
        "/m/api/v1/antigravity/confirm",
        Some(&owner_cookie),
        Some(&confirm.to_string()),
        200,
    )
    .await;
    assert_eq!(confirmed["manualConfirmed"], true);
    assert_eq!(confirmed["state"], "observed");
    let released: (String, Option<String>, i64) = h.state.store.with(|c| {
        c.query_row(
            "SELECT phase, reason,
             (SELECT COUNT(*) FROM agy_send_holds WHERE host=?2 AND root_key=?3)
             FROM agy_actions WHERE device=?1 AND action='held-owner'",
            rusqlite::params![owner, target.host, root_key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    });
    assert_eq!(
        released,
        ("observed".into(), Some("manualConfirm".into()), 0)
    );
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_r6_t11_08_request_bounds() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let base = json!({
        "expectedHostId": TEST_HOST_ID,
        "sessionId": SID,
        "binding": "s-ticket",
        "actionId": "a1",
        "kind": "send",
        "text": "ping",
        "objectIds": []
    })
    .to_string();
    // 带上真实设备凭据让请求到达 JSON 提取层：64 KiB 整仍可解析并由业务校验拒绝（409），
    // 多 1 字节即由路由 body limit 拒绝（413）。
    for (size, expected) in [(65536usize, 409u16), (65537usize, 413u16)] {
        let mut raw = base.clone();
        raw.push_str(&" ".repeat(size - base.len()));
        assert_eq!(raw.len(), size);
        let r = h
            .app
            .clone()
            .oneshot(req_raw("POST", POST, Some(&h.cookie), Some(&raw)))
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), expected, "raw body {size}");
    }
    assert_eq!(h.count(), 0);
    let queued = Harness::new();
    *queued.fixture().queue.lock().unwrap() = true;
    *queued.busy.lock().unwrap() = true;
    let v = queued.call(VIEW, None, 200).await;
    let mut a = send_from(&v);
    a["text"] = json!("x".repeat(32768));
    assert_eq!(
        queued.call(POST, Some(&a.to_string()), 200).await["state"],
        "queued"
    );
    let limit = Harness::new();
    *limit.fixture().queue.lock().unwrap() = true;
    *limit.busy.lock().unwrap() = true;
    let v = limit.call(VIEW, None, 200).await;
    let mut too_long = send_from(&v);
    too_long["text"] = json!("x".repeat(32769));
    limit.call(POST, Some(&too_long.to_string()), 400).await;
    assert_eq!(queued.count(), 0);
    assert_eq!(limit.count(), 0);
}

#[tokio::test]
async fn agy_r6_t11_09_follower_closed_is_stale_not_busy() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.rt.test_probe.reset();
    let host_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let host_count = host_calls.clone();
    let host_store = h.state.store.clone();
    *h.host_hook.lock().unwrap() = Some(Box::new(move || {
        host_count.fetch_add(1, Ordering::SeqCst);
        // 模拟真实 host_source 会借全局设备库锁；follower 等待环不得再次调用它。
        host_store.with(|_| {});
    }));
    let ready = h.call(VIEW, None, 200).await;
    let body = send_from(&ready).to_string();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    *h.fixture().before_guard.lock().unwrap() = Some(Box::new(move || {
        let _ = entered_tx.send(());
        let _ = release_rx.recv_timeout(std::time::Duration::from_secs(5));
    }));
    let app = h.app.clone();
    let cookie = h.cookie.clone();
    let body_leader = body.clone();
    let leader = tokio::spawn(async move {
        let response = app
            .oneshot(req_raw("POST", POST, Some(&cookie), Some(&body_leader)))
            .await
            .unwrap();
        response.status().as_u16()
    });
    tokio::task::spawn_blocking(move || {
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
    })
    .await
    .unwrap();
    let app = h.app.clone();
    let cookie = h.cookie.clone();
    let follower = tokio::spawn(async move {
        let response = app
            .oneshot(req_raw("POST", POST, Some(&cookie), Some(&body)))
            .await
            .unwrap();
        response.status().as_u16()
    });
    let entered = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if h.rt.test_probe.follower_entered() > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(entered.is_ok(), "follower never entered in-flight wait");
    let calls_after_entry = host_calls.load(Ordering::SeqCst);
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    assert_eq!(
        host_calls.load(Ordering::SeqCst),
        calls_after_entry,
        "follower wait loop must not call blocking host_source/DB again"
    );
    h.rt.close();
    let status = tokio::time::timeout(std::time::Duration::from_secs(2), follower)
        .await
        .expect("follower waited instead of observing closed control generation")
        .unwrap();
    assert_eq!(status, 409);
    release_tx.send(()).unwrap();
    let leader_status = tokio::time::timeout(std::time::Duration::from_secs(3), leader)
        .await
        .expect("leader did not finish after close")
        .unwrap();
    assert!(matches!(leader_status, 403 | 409 | 503));
}

#[tokio::test]
async fn agy_r6_t11_10_contended_store_misses_without_effect_then_once() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.rt.test_probe.reset();
    let body = h.action().await.to_string();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let store = h.state.store.clone();
    *h.fixture().before_guard.lock().unwrap() = Some(Box::new(move || {
        let store = store.clone();
        std::thread::spawn(move || {
            store.with(|_| {
                let _ = locked_tx.send(());
                let _ = release_rx.recv_timeout(std::time::Duration::from_secs(5));
            });
        });
        locked_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
    }));
    let app = h.app.clone();
    let cookie = h.cookie.clone();
    let request = tokio::spawn(async move {
        let response = app
            .oneshot(req_raw("POST", POST, Some(&cookie), Some(&body)))
            .await
            .unwrap();
        response.status().as_u16()
    });
    let missed = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if h.rt.test_probe.missed() > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        missed.is_ok(),
        "request did not pass contended store boundary"
    );
    assert_eq!(
        h.rt.test_probe.effect_entered(),
        0,
        "registration callback must not run while store mutex is held"
    );
    release_tx.send(()).unwrap();
    let status = tokio::time::timeout(std::time::Duration::from_secs(3), request)
        .await
        .expect("request did not resume after store contention cleared")
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(h.rt.test_probe.effect_entered(), 1);
    let (actions, mappings): (i64, i64) = h.state.store.with(|c| {
        (
            c.query_row("SELECT COUNT(*) FROM agy_actions", [], |r| r.get(0))
                .unwrap(),
            c.query_row("SELECT COUNT(*) FROM agy_http_actions", [], |r| r.get(0))
                .unwrap(),
        )
    });
    assert_eq!((actions, mappings), (1, 1));
    assert_eq!(h.count(), 1);
}

const SID: &str = "agy:cli:100:17:a";

const VIEW: &str =
    "/m/api/v1/antigravity/view?expected_host_id=test-host-stable&session_id=agy:cli:100:17:a";
const POST: &str = "/m/api/v1/antigravity/actions";
const GET:&str="/m/api/v1/antigravity/receipt?expected_host_id=test-host-stable&session_id=agy:cli:100:17:a&action_id=a1";
type HostHook = Arc<std::sync::Mutex<Option<Box<dyn FnMut() + Send>>>>;
struct Harness {
    current_sid: Arc<std::sync::Mutex<String>>,
    scan_hook: HostHook,
    host_hook: HostHook,
    busy: Arc<std::sync::Mutex<bool>>,
    enabled: Arc<AtomicBool>,
    state: Arc<RemoteState>,
    rt: Arc<Runtime>,
    app: axum::Router,
    cookie: String,
    degraded: Arc<AtomicBool>,
    child: Arc<std::sync::Mutex<bool>>,
    _dir: tempfile::TempDir,
}
impl Harness {
    fn new() -> Self {
        Self::build(false)
    }
    fn with_upload() -> Self {
        Self::build(true)
    }
    fn build(upload: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = if upload {
            dir.path().canonicalize().unwrap()
        } else {
            std::path::PathBuf::from("/project")
        };
        let card_path = project.clone();
        let current_sid = Arc::new(std::sync::Mutex::new(SID.to_owned()));
        let active = current_sid.clone();
        let mut state = test_state();
        let degraded = Arc::new(AtomicBool::new(false));
        let flag = degraded.clone();
        let child = Arc::new(std::sync::Mutex::new(false));
        let child_now = child.clone();
        let busy = Arc::new(std::sync::Mutex::new(false));
        let busy_now = busy.clone();
        let host_hook: HostHook = Default::default();
        let scan_hook: HostHook = Default::default();
        let scan = scan_hook.clone();
        let hook = host_hook.clone();
        let enabled = Arc::new(AtomicBool::new(true));
        let tool = enabled.clone();
        Arc::get_mut(&mut state).unwrap().host_source = Box::new(move || {
            if let Some(f) = hook.lock().unwrap().as_mut() {
                f()
            }
            json!({"host":{"hostId":TEST_HOST_ID},"enabledTools":if tool.load(Ordering::Acquire){vec!["antigravity"]}else{vec![]}})
        });
        Arc::get_mut(&mut state).unwrap().fresh_session_snapshot = Box::new(move |mode| {
            assert_eq!(mode, FreshSessionMode::Forced);
            if let Some(mut f) = scan.lock().unwrap().take() {
                f()
            }
            let card = |id: &str, form: &str| {
                serde_json::from_value(json!({
 "id":id,"agentType":"antigravity","projectName":"fixture","projectPath":card_path,"status":if *busy_now.lock().unwrap(){"processing"}else{"idle"},
 "lastMessageSubagentReport":false,"flapFromSubagentActivity":false,"lastActivityAt":"2026-12-19T01:00:00Z","pid":if id==SID2{18}else{17},"cpuUsage":0,"activeSubagentCount":usize::from(*child_now.lock().unwrap()),
 "form":form,"jumpSupported":false,"unread":false})).unwrap()
            };
            let mut snap =
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![
                        card(&active.lock().unwrap(), "cli"),
                        card(SID2, "cli"),
                        card("agy:app:100:17:a", "app"),
                    ],
                    total_count: 3,
                    waiting_count: 0,
                });
            snap.degraded = flag.load(Ordering::Acquire);
            snap
        });
        state.store.with(|c| c.execute("INSERT OR REPLACE INTO agent_tools (id,name,process_name,base_dir,enabled) VALUES ('antigravity','fixture','fixture','',1)",[]).unwrap());
        let cookie = paired_cookie(&state, "p4-one");
        let path = dir.path().join("brain/a").join(transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"content\":\"ping\"}\n",
        )
        .unwrap();
        let mut rt = Runtime::new();
        let mut t = evidence::fixture_target();
        t.peer.view.pid = 17;
        t.peer.view.born = if cfg!(windows) {
            116_444_737_000_000_001
        } else {
            100_000_001
        };
        t.peer.root = "a".into();
        if upload {
            t.peer.cwd = project;
            t.workspace = crate::remote::attachments::project_key(&t.peer.cwd).unwrap();
        }
        rt.fixture = Some(Fixture {
            stop: Default::default(),
            attach: AtomicBool::new(upload),
            upload_writes: rt.upload_writes.clone(),
            before_issue: Default::default(),
            extra_views: Default::default(),
            closed_views: Default::default(),
            progress: Default::default(),
            sweeps: Default::default(),
            target: std::sync::Mutex::new(t),
            queue: Default::default(),
            busy: busy.clone(),
            child: child.clone(),
            dir: dir.path().into(),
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
        let rt = Arc::new(rt);
        let app = router_with_runtime(state.clone(), Arc::new(|| Ok(vec![])), rt.clone());
        Self {
            current_sid,
            state,
            rt,
            app,
            cookie,
            degraded,
            child,
            busy,
            scan_hook,
            host_hook,
            enabled,
            _dir: dir,
        }
    }
    fn fixture(&self) -> &Fixture {
        self.rt.fixture.as_ref().unwrap()
    }
    fn count(&self) -> u64 {
        self.fixture().count.load(Ordering::Acquire)
    }
    async fn call(&self, path: &str, body: Option<&str>, code: u16) -> Value {
        check(&self.app, path, Some(&self.cookie), body, code).await
    }
    // 需要直发票的测试须先持有 transport::TEST_LOCK，隔离其他用例的全局许可与工具切换。
    async fn action(&self) -> Value {
        let view = self.call(VIEW, None, 200).await;
        assert_eq!(view["allowed"], json!(["send"]));
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":view["binding"],"actionId":"a1","kind":"send","text":"ping","objectIds":[]})
    }
}
async fn check(
    app: &axum::Router,
    path: &str,
    cookie: Option<&str>,
    body: Option<&str>,
    code: u16,
) -> Value {
    let r = app
        .clone()
        .oneshot(req_raw(
            if body.is_some() { "POST" } else { "GET" },
            path,
            cookie,
            body,
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), code, "{path}");
    assert_eq!(r.headers()["cache-control"], "no-store");
    serde_json::from_str(&body_string(r).await).unwrap_or(Value::Null)
}

#[tokio::test]
async fn agy_p4_t14_one_effect() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let mut data = h.action().await;
    let post = data.to_string();
    let response = h.call(POST, Some(&post), 200).await;
    assert_eq!(response["state"], "applied");
    assert_eq!(h.call(POST, Some(&post), 200).await, response);
    assert_eq!(h.call(GET, None, 200).await, response);
    let view = h.call(VIEW, None, 200).await;
    assert_eq!(view["allowed"], json!([]));
    let refreshed = send_from(&view);
    assert_eq!(
        h.call(POST, Some(&refreshed.to_string()), 200).await,
        response
    );
    let other = paired_cookie(&h.state, "p4-other");
    check(&h.app, GET, Some(&other), None, 404).await;
    check(&h.app, POST, Some(&other), Some(&post), 409).await;
    data["text"] = json!("changed");
    h.call(POST, Some(&data.to_string()), 409).await;
    h.fixture().target.lock().unwrap().peer.service.born += 1;
    let changed = h.action().await;
    h.call(POST, Some(&changed.to_string()), 409).await;
    let app = router(h.state.clone());
    check(&app, GET, Some(&h.cookie), None, 200).await;
    check(&app, POST, Some(&h.cookie), Some(&post), 200).await;
    h.state.store.with(|c| {
        c.execute(
            "UPDATE remote_devices SET first_paired_at=first_paired_at+1 WHERE id='p4-one'",
            [],
        )
        .unwrap()
    });
    h.call(GET, None, 403).await;
    assert_eq!(h.call(POST, Some(&post), 403).await, Value::Null);
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_p4_t14_gate_and_target() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let request = h.action().await.to_string();
    check(&h.app, POST, None, Some(&request), 403).await;
    h.call(&format!("{VIEW}&session_id={SID}"), None, 400).await;
    h.call(&format!("{VIEW}&sessionId={SID}"), None, 400).await;
    h.call(&VIEW.replace("test-host-stable", "wrong"), None, 409)
        .await;
    h.call(&VIEW.replace("cli", "app"), None, 409).await;
    h.call("/m/api/v1/antigravity/missing", None, 403).await;
    for raw in [
        "{}",
        &request.replacen('{', "{\"text\":\"duplicate\",", 1),
        &request.replacen('{', "{\"version\":2,", 1),
    ] {
        h.call(POST, Some(raw), 400).await;
    }
    // 超过请求体上限必须返回明确的 413，而不是折叠为形状错误。
    h.call(
        POST,
        Some(&request.replace("ping", &"x".repeat(65536))),
        413,
    )
    .await;
    h.call(
        POST,
        Some(&request.replace("test-host-stable", "wrong")),
        409,
    )
    .await;
    h.call(POST, Some(&request.replace("agy:cli:", "agy:app:")), 409)
        .await;
    h.call(
        POST,
        Some(
            &request
                .replace(r#""a1""#, r#""a1-obj""#)
                .replace(r#""objectIds":[]"#, r#""objectIds":["f"]"#),
        ),
        403,
    )
    .await;
    h.call(
        POST,
        Some(&request.replace(r#""a1""#, r#""a1-queue""#).replacen(
            '{',
            r#"{"queueOnly":true,"#,
            1,
        )),
        403,
    )
    .await;
    h.degraded.store(true, Ordering::Release);
    h.call(POST, Some(&request), 409).await;
    assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
    let request = request.replace(r#""a1""#, r#""a2""#);
    h.degraded.store(false, Ordering::Release);
    h.fixture().target.lock().unwrap().order += 1;
    h.call(POST, Some(&request), 409).await;
    h.rt.close();
    h.call(POST, Some(&request), 409).await;
    h.state
        .store
        .with(|c| crate::remote::pairing::revoke_device(c, "p4-one").unwrap());
    h.call(VIEW, None, 403).await;
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t14_delayed() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let request = h.action().await.to_string();
    h.fixture().delayed.store(true, Ordering::Release);
    assert_eq!(h.call(POST, Some(&request), 200).await["state"], "unknown");
    assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
    h.fixture().delayed.store(false, Ordering::Release);
    let old = h.fixture().target.lock().unwrap().clone();
    for change in [0, 1, 2, 3] {
        let mut new = old.clone();
        match change {
            0 => new.order -= 1,
            1 => new.turn = "contradiction".into(),
            2 => new.peer.service.born += 1,
            _ => new.peer.view.born += 1,
        }
        *h.fixture().target.lock().unwrap() = new;
        assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
    }
    let mut next = old;
    next.order += 1;
    next.turn = "next".into();
    *h.fixture().target.lock().unwrap() = next;
    *h.busy.lock().unwrap() = true;
    let owner = {
        let mut links = h.fixture().links.lock().unwrap();
        let (_, link) = links.values_mut().next().unwrap();
        std::mem::replace(&mut link.owner, "another-action".into())
    };
    assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
    h.fixture()
        .links
        .lock()
        .unwrap()
        .values_mut()
        .next()
        .unwrap()
        .1
        .owner = owner;
    assert_eq!(h.call(GET, None, 200).await["state"], "applied");
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_p4_t14_last_check() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for case in 0..3 {
        let h = Harness::new();
        let request = h.action().await.to_string();
        let rt = Arc::downgrade(&h.rt);
        let st = h.state.clone();
        *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
            let rt = rt.upgrade().unwrap();
            match case {
                0 => rt.close(),
                1 => {
                    st.store
                        .with(|c| crate::remote::pairing::revoke_device(c, "p4-one").unwrap());
                }
                _ => {
                    rt.fixture
                        .as_ref()
                        .unwrap()
                        .target
                        .lock()
                        .unwrap()
                        .peer
                        .view
                        .born += 1
                }
            }
        }));
        let r = h.call(POST, Some(&request), [409, 403, 200][case]).await;
        if case == 1 {
            assert_eq!(r, Value::Null)
        }
        if case == 2 {
            assert_eq!(r["state"], "notSent")
        }
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t14_listener_drop_and_limits() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    let listener = crate::remote::antigravity_control::runtime::Listener(h.rt.clone());
    drop(listener);
    h.call(POST, Some(&body), 409).await;
    let newer = Arc::new(Runtime::new());
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), newer);
    assert_eq!(
        check(&app, GET, Some(&h.cookie), None, 200).await["state"],
        "notSent"
    );
    // 已登记的同键允许回读。换新动作验证无提供者不能凭旧票另行记账。
    let body = body.replace(r#""a1""#, r#""a2""#);
    for _ in 0..20 {
        check(&app, POST, Some(&h.cookie), Some(&body), 403).await;
    }
    check(&app, POST, Some(&h.cookie), Some(&body), 429).await;
    check(&app, &GET.replace("a1", "a2"), Some(&h.cookie), None, 404).await;
    h.state
        .store
        .with(|c| c.execute_batch("DROP TABLE agy_http_actions").unwrap());
    check(&app, GET, Some(&h.cookie), None, 503).await;
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t14_concurrent() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
        tx.send(()).unwrap();
        wait.recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
    }));
    let app = h.app.clone();
    let cookie = h.cookie.clone();
    let original = body.clone();
    let send =
        tokio::spawn(async move { check(&app, POST, Some(&cookie), Some(&original), 200).await });
    tokio::time::timeout(std::time::Duration::from_secs(10), rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h.call(GET, None, 200).await["state"], "checking");
    assert_eq!(h.call(POST, Some(&body), 200).await["state"], "checking");
    assert_eq!(h.count(), 0);
    resume.send(()).unwrap();
    assert_eq!(send.await.unwrap()["state"], "applied");
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_p4_t14_after_clone() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for case in 0..4 {
        let h = Harness::new();
        let body = h.action().await.to_string();
        let hook = h.host_hook.clone();
        let rt = Arc::downgrade(&h.rt);
        *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
            let mut calls = 0;
            *hook.lock().unwrap() = Some(Box::new(move || {
                calls += 1;
                if calls == 2 {
                    let rt = rt.upgrade().unwrap();
                    let mut t = rt.fixture.as_ref().unwrap().target.lock().unwrap();
                    match case {
                        0 => t.peer.view.born += 1,
                        1 => t.turn = "replaced".into(),
                        2 => t.settings += 1,
                        _ => rt.close(),
                    }
                }
            }));
        }));
        let r = h
            .call(POST, Some(&body), if case == 3 { 409 } else { 200 })
            .await;
        assert_eq!(h.count(), 0, "case {case}");
        if case != 3 {
            assert_eq!(r["state"], "notSent")
        }
    }
}

#[tokio::test]
async fn agy_p4_t14_audit_recovery() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    h.state.store.with(|c|c.execute_batch("CREATE TRIGGER blocked BEFORE INSERT ON write_audit WHEN NEW.result='applied' BEGIN SELECT RAISE(ABORT,'fixture'); END").unwrap());
    h.call(POST, Some(&body), 503).await;
    assert_eq!(h.count(), 1);
    h.state
        .store
        .with(|c| c.execute_batch("DROP TRIGGER blocked").unwrap());
    assert_eq!(h.call(POST, Some(&body), 200).await["state"], "checking");
    assert_eq!(h.call(GET, None, 200).await["state"], "applied");
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_p4_t14_watermark_error() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    h.state.store.with(|c|c.execute_batch("CREATE TRIGGER blocked BEFORE INSERT ON agy_watermarks BEGIN SELECT RAISE(ABORT,'fixture'); END").unwrap());
    h.call(POST, Some(&body), 503).await;
    assert_eq!(h.count(), 0);
    // 水位落库失败发生在任何执行之前，必须结算 notSent 而非永久保留 reserved。
    assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
}

#[tokio::test]
async fn agy_p4_t14_not_sent_error() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    let rt = Arc::downgrade(&h.rt);
    *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
        // 稳定身份变化（原窗口换代）必须使启动前复核失败，走未发送结算路径。
        rt.upgrade()
            .unwrap()
            .fixture
            .as_ref()
            .unwrap()
            .target
            .lock()
            .unwrap()
            .peer
            .view
            .born += 1;
    }));
    h.state.store.with(|c|c.execute_batch("CREATE TRIGGER blocked BEFORE INSERT ON write_audit WHEN NEW.result='notSent' BEGIN SELECT RAISE(ABORT,'fixture'); END").unwrap());
    h.call(POST, Some(&body), 503).await;
    assert_eq!(h.count(), 0);
    assert_eq!(h.call(GET, None, 200).await["state"], "checking");
}

#[tokio::test]
async fn agy_p4_t14_tool_disabled() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    h.enabled.store(false, Ordering::Release);
    let view = h.call(VIEW, None, 200).await;
    assert!(view.get("binding").is_none());
    assert_eq!(view["allowed"], json!([]));
    assert_eq!(
        h.call(POST, Some(&body), 403).await["error"],
        "antigravity_read_only"
    );
    assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
    h.enabled.store(true, Ordering::Release);
    let body = h.action().await.to_string().replace(r#""a1""#, r#""a2""#);
    let enabled = h.enabled.clone();
    *h.fixture().before_submit.lock().unwrap() =
        Some(Box::new(move || enabled.store(false, Ordering::Release)));
    assert_eq!(h.call(POST, Some(&body), 200).await["state"], "notSent");
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t14_same_frame_busy() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    let hook = h.host_hook.clone();
    let busy = h.busy.clone();
    *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
        let mut calls = 0;
        *hook.lock().unwrap() = Some(Box::new(move || {
            calls += 1;
            if calls == 2 {
                *busy.lock().unwrap() = true
            }
        }));
    }));
    let reply = h.call(POST, Some(&body), 200).await;
    assert_eq!(h.count(), 0);
    assert_eq!(reply["state"], "notSent");
}

#[tokio::test]
async fn agy_p4_t14_tool_row_revoked() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    let hook = h.host_hook.clone();
    let st = Arc::downgrade(&h.state);
    *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
        let mut calls = 0;
        *hook.lock().unwrap() = Some(Box::new(move || {
            calls += 1;
            if calls == 4 {
                st.upgrade().unwrap().store.with(|c| {
                    c.execute(
                        "UPDATE agent_tools SET enabled=0 WHERE id='antigravity'",
                        [],
                    )
                    .unwrap()
                });
            }
        }));
    }));
    let reply = h.call(POST, Some(&body), 200).await;
    assert_eq!(h.count(), 0);
    assert_eq!(reply["state"], "notSent");
    h.state.store.with(|c| {
        c.execute("DELETE FROM agent_tools WHERE id='antigravity'", [])
            .unwrap()
    });
    assert!(h.call(VIEW, None, 200).await.get("binding").is_none());
}

#[tokio::test]
async fn agy_p4_t14_busy_device_sealed() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let first = h.action().await.to_string();
    h.fixture().delayed.store(true, Ordering::Release);
    assert_eq!(h.call(POST, Some(&first), 200).await["state"], "unknown");
    let other = paired_cookie(&h.state, "second");
    let view = check(&h.app, VIEW, Some(&other), None, 200).await;
    let mut req: Value = serde_json::from_str(&first).unwrap();
    req["binding"] = view["binding"].clone();
    let body = req.to_string();
    check(&h.app, GET, Some(&other), None, 404).await;
    check(&h.app, POST, Some(&other), Some(&body), 409).await;
    h.fixture().delayed.store(false, Ordering::Release);
    assert_eq!(h.call(GET, None, 200).await["state"], "applied");
    assert_eq!(
        check(&h.app, GET, Some(&other), None, 200).await["state"],
        "notSent"
    );
    assert_eq!(
        check(&h.app, POST, Some(&other), Some(&body), 200).await["state"],
        "notSent"
    );
    check(
        &h.app,
        POST,
        Some(&other),
        Some(&body.replace("ping", "changed")),
        409,
    )
    .await;
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_p4_t14_stale_sealed() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    h.fixture().target.lock().unwrap().order += 1;
    h.call(POST, Some(&body), 409).await;
    assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
    assert_eq!(h.call(POST, Some(&body), 200).await["state"], "notSent");
    let fresh = h.action().await.to_string();
    h.call(POST, Some(&fresh), 409).await;
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t14_rejection_audit_rollback() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    h.fixture().target.lock().unwrap().order += 1;
    h.state.store.with(|c|c.execute_batch("CREATE TRIGGER blocked BEFORE INSERT ON write_audit WHEN NEW.result='notSent' BEGIN SELECT RAISE(ABORT,'fixture'); END").unwrap());
    h.call(POST, Some(&body), 503).await;
    h.call(GET, None, 404).await;
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t14_expired_origin() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    let new = Harness::new();
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), new.rt.clone());
    let other = paired_cookie(&h.state, "other");
    check(&app, POST, Some(&other), Some(&body), 409).await;
    check(&app, GET, Some(&other), None, 404).await;
    let mut forged: Value = serde_json::from_str(&body).unwrap();
    forged["binding"] = json!("not-issued");
    check(&app, POST, Some(&h.cookie), Some(&forged.to_string()), 409).await;
    h.call(GET, None, 404).await;
    check(&app, POST, Some(&h.cookie), Some(&body), 409).await;
    assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
    assert_eq!(h.call(POST, Some(&body), 200).await["state"], "notSent");
    assert_eq!(h.count() + new.count(), 0);
}

#[tokio::test]
async fn agy_p4_t14_expiry_and_repair() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let req = h.action().await;
    h.rt.expire_for_test(req["binding"].as_str().unwrap());
    h.call(POST, Some(&req.to_string()), 409).await;
    assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
    let mut second = h.action().await;
    second["actionId"] = json!("a2");
    h.state.store.with(|c| {
        c.execute(
            "UPDATE remote_devices SET first_paired_at=first_paired_at+1 WHERE id='p4-one'",
            [],
        )
        .unwrap()
    });
    h.call(POST, Some(&second.to_string()), 409).await;
    h.call(&GET.replace("a1", "a2"), None, 404).await;
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t14_gate_close_during_scan() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    let rt = h.rt.clone();
    *h.scan_hook.lock().unwrap() = Some(Box::new(move || rt.close()));
    h.call(POST, Some(&body), 409).await;
    let new = Harness::new();
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), new.rt.clone());
    assert_eq!(
        check(&app, GET, Some(&h.cookie), None, 200).await["state"],
        "notSent"
    );
    assert_eq!(h.count() + new.count(), 0);
}

async fn revoked_at_registration(busy: bool) {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let mut req = h.action().await;
    if busy {
        h.fixture().delayed.store(true, Ordering::Release);
        assert_eq!(
            h.call(POST, Some(&req.to_string()), 200).await["state"],
            "unknown"
        );
    }
    req["actionId"] = json!("a2");
    let hook = h.host_hook.clone();
    let st = Arc::downgrade(&h.state);
    *h.scan_hook.lock().unwrap() = Some(Box::new(move || {
        let mut calls = 0;
        let st = st.clone();
        *hook.lock().unwrap() = Some(Box::new(move || {
            calls += 1;
            // 扫描后先复核身份，随后 can_control 读取工具开关。
            if calls == 2 {
                st.upgrade()
                    .unwrap()
                    .store
                    .with(|c| crate::remote::pairing::revoke_device(c, "p4-one").unwrap());
            }
        }));
    }));
    let r = h
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            POST,
            Some(&h.cookie),
            Some(&req.to_string()),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(r.headers()["cache-control"], "no-store");
    assert!(body_string(r).await.is_empty());
    assert_eq!(h.count(), u64::from(busy));
    h.state.store.with(|c| {
        for table in ["agy_actions", "agy_http_actions"] {
            assert_eq!(
                c.query_row(
                    &format!("SELECT count(*) FROM {table} WHERE action='a2'"),
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
        }
    });
}

#[tokio::test]
async fn agy_p4_t14_gate_revoke_fresh() {
    revoked_at_registration(false).await;
}

#[tokio::test]
async fn agy_p4_t14_gate_revoke_busy() {
    revoked_at_registration(true).await;
}

async fn close_before_observation(at: usize) {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    if at == 0 {
        // 模拟已配对请求排队期间停服，进入阻塞闭包时监听已失效。
        h.rt.close();
    } else {
        let rt = h.rt.clone();
        let mut calls = 0;
        *h.host_hook.lock().unwrap() = Some(Box::new(move || {
            calls += 1;
            if calls == at {
                rt.close()
            }
        }));
    }
    assert_eq!(h.call(POST, Some(&body), 409).await, Value::Null);
    h.call(GET, None, 409).await;
    let new = Harness::new();
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), new.rt.clone());
    assert_eq!(
        check(&app, GET, Some(&h.cookie), None, 200).await["state"],
        "notSent"
    );
    assert_eq!(h.count() + new.count(), 0);
}

#[tokio::test]
async fn agy_p4_t14_origin_queued() {
    close_before_observation(0).await;
}
#[tokio::test]
async fn agy_p4_t14_origin_first_host() {
    close_before_observation(1).await;
}
#[tokio::test]
async fn agy_p4_t14_origin_second_host() {
    close_before_observation(2).await;
}

#[tokio::test]
async fn agy_p4_t14_origin_existing() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for delayed in [true, false] {
        let h = Harness::new();
        h.fixture().delayed.store(delayed, Ordering::Release);
        let body = h.action().await.to_string();
        let old = h.call(POST, Some(&body), 200).await;
        assert_eq!(old["state"], if delayed { "unknown" } else { "applied" });
        let rt = h.rt.clone();
        let mut calls = 0;
        *h.host_hook.lock().unwrap() = Some(Box::new(move || {
            calls += 1;
            if calls == 2 {
                rt.close()
            }
        }));
        assert_eq!(h.call(POST, Some(&body), 409).await, Value::Null);
        let new = Harness::new();
        let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), new.rt.clone());
        assert_eq!(check(&app, GET, Some(&h.cookie), None, 200).await, old);
        assert_eq!(h.count() + new.count(), 1);
    }
}

#[tokio::test]
async fn agy_p4_t14_origin_untrusted() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let mut req = h.action().await;
    let body = req.to_string();
    let other = paired_cookie(&h.state, "other");
    h.rt.close();
    check(&h.app, POST, Some(&other), Some(&body), 409).await;
    req["binding"] = json!("forged");
    h.call(POST, Some(&req.to_string()), 409).await;
    let st = Arc::downgrade(&h.state);
    *h.host_hook.lock().unwrap() = Some(Box::new(move || {
        st.upgrade()
            .unwrap()
            .store
            .with(|c| crate::remote::pairing::revoke_device(c, "p4-one").unwrap());
    }));
    h.call(POST, Some(&body), 403).await;
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row("SELECT count(*) FROM agy_actions", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        )
    });
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t14_origin_before_reserve() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let body = h.action().await.to_string();
    let rt = Arc::downgrade(&h.rt);
    *h.fixture().before_reserve.lock().unwrap() =
        Some(Box::new(move || rt.upgrade().unwrap().close()));
    // 若停服后仍试图取得 Fresh，触发器会把 HTTP 结果变成 503。
    h.state.store.with(|c| c.execute_batch("CREATE TRIGGER blocked BEFORE INSERT ON agy_actions WHEN NEW.phase='reserved' BEGIN SELECT RAISE(ABORT,'fixture'); END").unwrap());
    h.call(POST, Some(&body), 409).await;
    let new = Harness::new();
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), new.rt.clone());
    assert_eq!(
        check(&app, GET, Some(&h.cookie), None, 200).await["state"],
        "notSent"
    );
    assert_eq!(h.count() + new.count(), 0);
}

const OUT: &str = "/m/api/v1/antigravity/outbox";
#[tokio::test]
async fn agy_p4_t16_fifo() {
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    assert_eq!(v["allowed"], json!(["send", "queue"]));
    let mut edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"pause1","kind":"pause","revision":"0"});
    let p = h.call(OUT, Some(&edit.to_string()), 200).await;
    assert_eq!(p["paused"], true);
    let mut a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"send","text":"ping","objectIds":[]});
    for key in ["a1", "a1", "a2"] {
        a["actionId"] = json!(key);
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "queued"
        );
    }
    assert_eq!(h.call(OUT, Some(&edit.to_string()), 200).await, p);
    edit["kind"] = json!("resume");
    edit["actionId"] = json!("resume1");
    h.call(OUT, Some(&edit.to_string()), 409).await;
    edit["revision"] = json!("3");
    edit["actionId"] = json!("resume2");
    let resumed = h.call(OUT, Some(&edit.to_string()), 200).await;
    assert_eq!(resumed["revision"], "4");
    assert_eq!(resumed["items"], json!([]));
    assert_eq!(
        h.call(&VIEW.replace("/view", "/outbox"), None, 200).await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(h.count(), 0);
}

const SID2: &str = "agy:cli:100:18:a";
fn send_from(view: &Value) -> Value {
    json!({"expectedHostId":TEST_HOST_ID,"sessionId":view["sessionId"],"binding":view["binding"],"actionId":"a1","kind":"send","text":"ping","objectIds":[]})
}
#[tokio::test]
async fn agy_p4_t16_two_windows_two_devices() {
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    *h.busy.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    assert_eq!(v["phase"], "busy");
    assert_eq!(v["allowed"], json!(["queue"]));
    let a = send_from(&v);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "queued"
    );
    let out = VIEW.replace("/view", "/outbox");
    let first = h.call(&out, None, 200).await;
    assert_eq!(first["items"][0]["editable"], true);
    assert_eq!(first["items"][0]["summary"], "ping");
    let other = paired_cookie(&h.state, "second");
    let second = check(&h.app, &out, Some(&other), None, 200).await;
    assert_eq!(second["items"][0]["editable"], false);
    assert_ne!(first["items"][0]["itemId"], second["items"][0]["itemId"]);
    assert!(!second.to_string().contains("ping"));
    h.fixture().target.lock().unwrap().peer.view.pid = 18;
    let view2 = VIEW.replace(SID, SID2);
    let v2 = check(&h.app, &view2, Some(&other), None, 200).await;
    let mut b = send_from(&v2);
    b["text"] = json!("second");
    assert_eq!(
        check(&h.app, POST, Some(&other), Some(&b.to_string()), 200).await["state"],
        "queued"
    );
    let now = check(
        &h.app,
        &view2.replace("/view", "/outbox"),
        Some(&other),
        None,
        200,
    )
    .await;
    assert_eq!(now["revision"], "2");
    assert_eq!(now["items"][0], second["items"][0]);
    assert_eq!(now["items"][1]["editable"], true);
    let turn = h.fixture().target.lock().unwrap().turn.clone();
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row("SELECT waiting_turn FROM agy_lanes", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            turn
        );
        assert_eq!(
            c.query_row("SELECT COUNT(*) FROM agy_lanes", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    });
    assert_eq!(h.count(), 0);
}
#[tokio::test]
async fn agy_p4_t16_applied_barrier() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let mut a = send_from(&h.call(VIEW, None, 200).await);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "applied"
    );
    let blocked = h.call(VIEW, None, 200).await;
    assert_eq!(blocked["phase"], "idle");
    assert_eq!(blocked["allowed"], json!(["queue"]));
    assert_eq!(blocked["outbox"]["waiting"], true);
    a["actionId"] = json!("a2");
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "queued"
    );
    assert_eq!(h.count(), 1);
}
#[tokio::test]
async fn agy_p4_t16_queue_only_and_restart() {
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let mut a = send_from(&h.call(VIEW, None, 200).await);
    a["queueOnly"] = json!(true);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "queued"
    );
    a["queueOnly"] = json!(false);
    h.call(POST, Some(&a.to_string()), 409).await;
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":a["binding"],"actionId":"p1","kind":"pause","revision":"1"});
    let before = h.call(OUT, Some(&edit.to_string()), 200).await;
    h.rt.close();
    let fresh = Harness::new();
    *fresh.fixture().queue.lock().unwrap() = true;
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), fresh.rt.clone());
    let after = check(
        &app,
        &VIEW.replace("/view", "/outbox"),
        Some(&h.cookie),
        None,
        200,
    )
    .await;
    assert_eq!(before["paused"], after["paused"]);
    assert_eq!(before["revision"], after["revision"]);
    assert_eq!(before["items"], json!([]));
    assert_eq!(after["items"][0]["summary"], "ping");
    assert_eq!(
        check(&app, OUT, Some(&h.cookie), Some(&edit.to_string()), 200).await,
        before
    );
    let mut stale = edit.clone();
    stale["actionId"] = json!("a2");
    check(&app, OUT, Some(&h.cookie), Some(&stale.to_string()), 409).await;
    assert_eq!(
        check(&app, &GET.replace("a1", "a2"), Some(&h.cookie), None, 200).await["state"],
        "notSent"
    );
    assert_eq!(h.count() + fresh.count(), 0);
}
#[tokio::test]
async fn agy_p4_t16_app_and_audit_rollback() {
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let mut a = send_from(&h.call(VIEW, None, 200).await);
    a["queueOnly"] = json!(true);
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":a["binding"],"actionId":"p1","kind":"pause","revision":"0"});
    for (path, body) in [(OUT, &edit), (POST, &a)] {
        h.call(
            path,
            Some(&body.to_string().replace("agy:cli:", "agy:app:")),
            403,
        )
        .await;
    }
    h.call(
        &VIEW
            .replace("/view", "/outbox")
            .replace("agy:cli:", "agy:app:"),
        None,
        403,
    )
    .await;
    h.state.store.with(|c|c.execute_batch("CREATE TRIGGER blocked BEFORE INSERT ON write_audit WHEN NEW.result IN ('queued','applied') BEGIN SELECT RAISE(ABORT,'fixture'); END").unwrap());
    h.call(OUT, Some(&edit.to_string()), 503).await;
    h.call(POST, Some(&a.to_string()), 503).await;
    h.state.store.with(|c| {
        for table in [
            "agy_actions",
            "agy_lanes",
            "agy_outbox",
            "agy_http_actions",
            "agy_queue_edits",
            "write_audit",
        ] {
            assert_eq!(
                c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    });
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t16_pages() {
    const MULTIBYTE_CHAR: &str = "待";
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let mut a = send_from(&h.call(VIEW, None, 200).await);
    a["text"] = json!(MULTIBYTE_CHAR.repeat(80));
    a["queueOnly"] = json!(true);
    h.call(POST, Some(&a.to_string()), 200).await;
    h.state.store.with(|c|c.execute_batch("WITH RECURSIVE n(i) AS (VALUES(2) UNION ALL SELECT i+1 FROM n WHERE i<101)
 INSERT INTO agy_actions SELECT device,host,'item'||i,session,scope,kind,fingerprint,phase,created_ms,native_ref,reason,device_name,view FROM agy_actions,n WHERE action='a1';
 INSERT INTO agy_http_actions SELECT a.device,a.host,a.action,h.request_digest,h.token_digest,h.pairing FROM agy_actions a,agy_http_actions h WHERE a.action!='a1' AND h.action='a1';
 INSERT INTO agy_outbox(host,scope,device,action,view_stamp,payload) SELECT a.host,a.scope,a.device,a.action,o.view_stamp,o.payload FROM agy_actions a,agy_outbox o WHERE a.action!='a1' AND o.action='a1';
 UPDATE agy_lanes SET revision=101;").unwrap());
    let out = VIEW.replace("/view", "/outbox");
    let page = h.call(&out, None, 200).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 100);
    assert_eq!(page["items"][0]["summary"], MULTIBYTE_CHAR.repeat(48));
    let url = format!("{out}&cursor={}", page["nextCursor"].as_str().unwrap());
    let next = h.call(&url, None, 200).await;
    assert_eq!(next["items"].as_array().unwrap().len(), 1);
    assert_eq!(next["items"][0]["summary"], MULTIBYTE_CHAR.repeat(48));
    assert!(next.get("nextCursor").is_none());
    let other = paired_cookie(&h.state, "second");
    check(&h.app, &url, Some(&other), None, 409).await;
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":a["binding"],"actionId":"pause1","kind":"pause","revision":"101"});
    let result = h.call(OUT, Some(&edit.to_string()), 200).await;
    assert!(!result.to_string().contains('待'));
    h.call(&url, None, 409).await;
}

#[tokio::test]
async fn agy_p4_t16_revoked_or_stale() {
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    let mut a = send_from(&v);
    a["queueOnly"] = json!(true);
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"pause","kind":"pause","revision":"0"});
    let other = paired_cookie(&h.state, "other");
    check(&h.app, OUT, Some(&other), Some(&edit.to_string()), 409).await;
    h.call(
        OUT,
        Some(&edit.to_string().replace("pause", "takeBack")),
        400,
    )
    .await;
    let mut limit = a.clone();
    limit["text"] = json!("a".repeat(32769));
    h.call(POST, Some(&limit.to_string()), 400).await;
    limit["text"] = json!("\n".repeat(32768));
    h.call(POST, Some(&limit.to_string()), 413).await;
    h.rt.expire_for_test(v["binding"].as_str().unwrap());
    h.call(OUT, Some(&edit.to_string()), 409).await;
    assert_eq!(
        h.call(&GET.replace("a1", "pause"), None, 200).await["state"],
        "notSent"
    );
    let v = h.call(VIEW, None, 200).await;
    a["binding"] = v["binding"].clone();
    let weak = Arc::downgrade(&h.rt);
    *h.fixture().before_reserve.lock().unwrap() = Some(Box::new(move || {
        let rt = weak.upgrade().unwrap();
        rt.fixture
            .as_ref()
            .unwrap()
            .target
            .lock()
            .unwrap()
            .peer
            .view
            .born += 1;
    }));
    h.call(POST, Some(&a.to_string()), 409).await;
    assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
    assert_eq!(h.count(), 0);
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row("SELECT COUNT(*) FROM agy_lanes", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        )
    });
}

#[tokio::test]
async fn agy_p4_t16_gate_activity() {
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let old = chrono::Utc::now().timestamp_millis() - 60_000;
    h.state.store.with(|c| {
        c.execute("UPDATE remote_devices SET last_seen_at=?1", [old])
            .unwrap()
    });
    let seen = || {
        h.state.store.with(|c| {
            c.query_row("SELECT last_seen_at FROM remote_devices", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        })
    };
    let v = h.call(VIEW, None, 200).await;
    let out = VIEW.replace("/view", "/outbox");
    h.call(&out, None, 200).await;
    assert_eq!(seen(), old);
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"pause","kind":"pause","revision":"0"});
    h.call(OUT, Some(&edit.to_string()), 200).await;
    assert!(seen() > old);
    h.state.store.with(|c| {
        c.execute("UPDATE remote_devices SET last_seen_at=0", [])
            .unwrap()
    });
    h.call(&out, None, 403).await;
    h.call(OUT, Some(&edit.to_string()), 403).await;
    assert_eq!(seen(), 0);
}

#[tokio::test]
async fn agy_p4_t16_business_denial() {
    let h = Harness::new();
    let v = h.call(VIEW, None, 200).await;
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"pause","kind":"pause","revision":"0"});
    let out = VIEW.replace("/view", "/outbox");
    for (url, body) in [(out.as_str(), None), (OUT, Some(edit.to_string()))] {
        assert_eq!(
            h.call(url, body.as_deref(), 403).await["error"],
            "antigravity_read_only"
        );
        assert_eq!(
            h.call(
                &url.replace("agy:cli:", "agy:app:"),
                body.map(|b| b.replace("agy:cli:", "agy:app:")).as_deref(),
                403
            )
            .await["error"],
            "antigravity_read_only"
        );
    }
    *h.fixture().queue.lock().unwrap() = true;
    h.enabled.store(false, Ordering::Release);
    assert_eq!(
        h.call(&out, None, 403).await["error"],
        "antigravity_read_only"
    );
    h.state.store.with(|c| {
        c.execute("UPDATE remote_devices SET revoked=1", [])
            .unwrap()
    });
    assert_ne!(
        h.call(&out, None, 403).await["error"],
        "antigravity_read_only"
    );
}

#[tokio::test]
async fn agy_p4_t16_f1_switch_queue() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for delayed in [false, true] {
        let h = Harness::new();
        h.fixture().delayed.store(delayed, Ordering::Release);
        let mut a = h.action().await;
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            if delayed { "unknown" } else { "applied" }
        );
        if delayed {
            h.fixture().delayed.store(false, Ordering::Release);
            assert_eq!(h.call(GET, None, 200).await["state"], "applied");
        }
        assert_eq!(h.call(VIEW, None, 200).await["allowed"], json!([]));
        a["actionId"] = json!("same-frame");
        h.call(POST, Some(&a.to_string()), 409).await;
        *h.fixture().queue.lock().unwrap() = true;
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["allowed"], json!(["queue"]));
        a["binding"] = v["binding"].clone();
        a["actionId"] = json!("queued-next");
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "queued"
        );
        assert_eq!(h.count(), 1);
    }
}

#[tokio::test]
async fn agy_p4_t16_f1_independent_turn() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let body = send_from(&h.call(VIEW, None, 200).await).to_string();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
        tx.send(()).unwrap();
        wait.recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
    }));
    let app = h.app.clone();
    let cookie = h.cookie.clone();
    let send =
        tokio::spawn(async move { check(&app, POST, Some(&cookie), Some(&body), 200).await });
    tokio::time::timeout(std::time::Duration::from_secs(10), rx)
        .await
        .unwrap()
        .unwrap();
    {
        let mut t = h.fixture().target.lock().unwrap();
        t.order += 1;
        t.turn = "independent".into();
    }
    *h.busy.lock().unwrap() = true;
    let mut b = send_from(&h.call(VIEW, None, 200).await);
    b["actionId"] = json!("b");
    assert_eq!(
        h.call(POST, Some(&b.to_string()), 200).await["state"],
        "queued"
    );
    resume.send(()).unwrap();
    assert_eq!(send.await.unwrap()["state"], "notSent");
    assert_eq!(h.call(VIEW, None, 200).await["outbox"]["waiting"], true);
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row(
                "SELECT waiting_action,waiting_turn FROM agy_lanes",
                [],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
            )
            .unwrap(),
            (None, "independent".into())
        )
    });
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t16_f1_contended() {
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"pause","kind":"pause","revision":"0"});
    let state = h.state.clone();
    *h.fixture().before_guard.lock().unwrap() = Some(Box::new(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            state.store.with(|_| {
                tx.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(12));
            })
        });
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    }));
    assert_eq!(
        h.call(OUT, Some(&edit.to_string()), 200).await["revision"],
        "1"
    );
    assert_eq!(h.count(), 0);
}

#[test]
fn agy_p4_t17_relay() {
    use crate::{services::antigravity_control::queue::can_relay, session::TurnTermination::*};
    assert!(can_relay(Completed, true, true, false, false));
    for term in [Aborted, Failed, SessionEnded, Unknown] {
        assert!(!can_relay(term, true, true, false, false));
    }
    assert!(!can_relay(Completed, false, true, false, false));
    assert!(!can_relay(Completed, true, true, false, true));
    assert!(!can_relay(Completed, true, false, false, false));
    assert!(!can_relay(Completed, true, true, true, false));
}

#[tokio::test]
async fn agy_p4_t17_listener_abc() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use crate::remote::antigravity_control::runtime::Listener;
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    *h.busy.lock().unwrap() = true;
    let mut a = send_from(&h.call(VIEW, None, 200).await);
    for key in ["a", "b", "c"] {
        a["actionId"] = json!(key);
        a["text"] = json!(key);
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "queued"
        );
    }
    let listener = Listener(h.rt.clone());
    let worker = listener.start(h.state.clone()).unwrap();
    *h.busy.lock().unwrap() = false;
    for n in 0..3 {
        h.complete(n);
        h.await_count(n + 1).await;
        h.rt.wake();
        h.rt.wake();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert_eq!(h.count(), n + 1);
    }
    drop(listener);
    worker.await.unwrap();
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row("SELECT count(*) FROM agy_outbox", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        )
    });
}

impl Harness {
    fn complete(&self, n: u64) {
        use crate::services::antigravity_control::queue::Progress;
        let f = self.fixture();
        let mut t = f.target.lock().unwrap();
        let owner = if n == 0 {
            None
        } else {
            let links = f.links.lock().unwrap();
            let key = links
                .iter()
                .find(|(_, (_, l))| l.index == n)
                .unwrap()
                .0
                .clone();
            t.turn = format!("turn-{n}");
            t.order += 1;
            Some(key)
        };
        for view in f.extra_views.lock().unwrap().values_mut() {
            if Progress::source_for(view) == Progress::source_for(&t) {
                view.turn = t.turn.clone();
                view.order = t.order;
            }
        }
        *f.progress.lock().unwrap() = Progress {
            source: Some(Progress::source_for(&t)),
            turn: t.turn.clone(),
            order: t.order,
            owner,
            term: crate::session::TurnTermination::Completed,
            ..Default::default()
        };
        drop(t);
        self.rt.wake();
    }
    async fn await_count(&self, n: u64) {
        self.await_count_in(n, &self.state).await;
    }
    async fn await_count_in(&self, n: u64, state: &RemoteState) {
        for _ in 0..150 {
            if self.count() == n && self.fixture().links.lock().unwrap().len() == n as usize {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let diagnostic=state.store.with(|c|{
            c.query_row("SELECT json_object('revision',l.revision,'paused',l.paused,'waiting_action',l.waiting_action IS NOT NULL,
            'waiting_turn',l.waiting_turn IS NOT NULL,'head',min(o.seq),'resume_seq',r.resume_seq,'reason',r.reason,
            'phases',(SELECT group_concat(phase) FROM agy_actions WHERE kind='send'))
            FROM agy_lanes l LEFT JOIN agy_relay r USING(host,scope) LEFT JOIN agy_outbox o USING(host,scope)",[],|r|r.get::<_,String>(0))
        });
        panic!(
            "expected {n}, got {}, sweeps={}, lane={diagnostic:?}",
            self.count(),
            self.fixture().sweeps.load(Ordering::Acquire)
        );
    }
}

impl Harness {
    async fn enqueue_busy(&self) {
        *self.fixture().queue.lock().unwrap() = true;
        *self.busy.lock().unwrap() = true;
        let a = send_from(&self.call(VIEW, None, 200).await);
        assert_eq!(
            self.call(POST, Some(&a.to_string()), 200).await["state"],
            "queued"
        );
        *self.busy.lock().unwrap() = false;
    }
    fn run_listener(
        &self,
    ) -> (
        crate::remote::antigravity_control::runtime::Listener,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = crate::remote::antigravity_control::runtime::Listener(self.rt.clone());
        let worker = listener.start(self.state.clone()).unwrap();
        (listener, worker)
    }
    async fn tick(&self) {
        let before = self.fixture().sweeps.load(Ordering::Acquire);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while self.fixture().sweeps.load(Ordering::Acquire) < before + 2 {
                self.rt.wake();
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
    fn waiting(&self) -> bool {
        self.state.store.with(|c| {
            c.query_row(
                "SELECT waiting_action IS NOT NULL OR waiting_turn IS NOT NULL FROM agy_lanes",
                [],
                |r| r.get(0),
            )
            .unwrap()
        })
    }
}

fn insert_confirm_row(
    h: &Harness,
    device: &str,
    paired: i64,
    action: &str,
    kind: &str,
    phase: &str,
    scope: &str,
) {
    h.state.store.with(|c| {
        c.execute(
            "INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms,view) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,1,?9)",
            rusqlite::params![device, TEST_HOST_ID, action, SID, scope, kind, ledger_digest(action), phase, ledger_digest(&format!("view-{action}"))],
        )
        .unwrap();
        c.execute(
            "INSERT INTO agy_http_actions(device,host,action,request_digest,token_digest,pairing) VALUES(?1,?2,?3,'r','t',?4)",
            rusqlite::params![device, TEST_HOST_ID, action, paired],
        )
        .unwrap();
    });
}

fn ledger_digest(tag: &str) -> String {
    crate::database::dao::antigravity_control::digest("fp", &[tag])
}

fn set_confirm_lane(h: &Harness, scope: &str, device: &str, waiting: Option<&str>) {
    h.state.store.with(|c| {
        c.execute(
            "INSERT INTO agy_lanes(host,scope,waiting_device,waiting_action) VALUES(?1,?2,?3,?4)
             ON CONFLICT(host,scope) DO UPDATE SET waiting_device=excluded.waiting_device, waiting_action=excluded.waiting_action",
            rusqlite::params![TEST_HOST_ID, scope, device, waiting],
        )
        .unwrap();
    });
}

fn confirm_audit_count(h: &Harness) -> i64 {
    h.state.store.with(|c| {
        c.query_row("SELECT count(*) FROM write_audit", [], |r| r.get(0))
            .unwrap()
    })
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn agy_r3_confirm_route_observed_and_not_observed_release_only_own_action() {
    use crate::database::dao::antigravity_control as ledger;
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let confirm = "/m/api/v1/antigravity/confirm";
    let raw_cookie = h.cookie.trim_start_matches("mam_device=");
    let device = ledger::device_key(raw_cookie);
    let scope = ledger::digest("scope", &["confirm-test"]);
    let paired: i64 = h
        .state
        .store
        .with(|c| ledger::grant(c, raw_cookie).unwrap());
    for (action, phase) in [("obs-1", "observed"), ("unk-1", "unknown")] {
        insert_confirm_row(&h, &device, paired, action, "send", phase, &scope);
    }
    set_confirm_lane(&h, &scope, &device, Some("obs-1"));
    let body = |action: &str, kind: &str| {
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"actionId":action,"kind":kind})
            .to_string()
    };
    // 未经人工核对的 unknown（reason 为 NULL）仍阻断新发送，防止可能已提交的动作被并发重投。
    let in_flight_before: bool = h
        .state
        .store
        .with(|c| ledger::send_in_flight(c, TEST_HOST_ID, &scope).unwrap());
    assert!(
        in_flight_before,
        "unverified unknown action must block new sends"
    );
    // observed 人工确认：记录 manualConfirm、保持 observed、只释放本动作等待闸、零投递。
    let r = h.call(confirm, Some(&body("obs-1", "observed")), 200).await;
    assert_eq!(r["state"], "observed");
    assert_eq!(r["manualConfirmed"], true);
    assert_eq!(h.count(), 0, "manual confirm must not dispatch");
    let (phase, reason): (String, String) = h.state.store.with(|c| {
        c.query_row(
            "SELECT phase,reason FROM agy_actions WHERE action='obs-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(
        (phase.as_str(), reason.as_str()),
        ("observed", "manualConfirm")
    );
    assert!(!h.waiting(), "own lane gate must be released");
    // 同 scope 另一动作的等待闸不得被本动作确认解除（用独立 lane scope 模拟另一动作/会话）。
    let other_scope = ledger::digest("scope", &["confirm-other"]);
    set_confirm_lane(&h, &other_scope, &device, Some("obs-other"));
    // 重复确认幂等，不重复写审计。
    let audits_before: i64 = h.state.store.with(|c| {
        c.query_row(
            "SELECT count(*) FROM write_audit WHERE summary LIKE '%manualConfirm%'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    h.call(confirm, Some(&body("obs-1", "observed")), 200).await;
    let audits_after: i64 = h.state.store.with(|c| {
        c.query_row(
            "SELECT count(*) FROM write_audit WHERE summary LIKE '%manualConfirm%'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        audits_before, 1,
        "first observed confirm writes exactly one audit"
    );
    assert_eq!(
        audits_after, audits_before,
        "duplicate confirm must not add audit"
    );

    // unknown 异常处理：全程不调用 VIEW / 不刷新视图 / 不读正文，直接对已登记 unknown 调用 notObserved。
    set_confirm_lane(&h, &scope, &device, Some("unk-1"));
    let r = h
        .call(confirm, Some(&body("unk-1", "notObserved")), 200)
        .await;
    assert_eq!(r["state"], "unknown");
    assert_eq!(r["manualNotObserved"], true);
    assert_eq!(h.count(), 0, "notObserved must never dispatch");
    let (phase, reason): (String, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT phase,reason FROM agy_actions WHERE action='unk-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(phase, "unknown");
    assert_eq!(reason.as_deref(), Some("manualNotObserved"));
    assert!(!h.waiting(), "own waiting gate must be released");
    // GET 回执对已人工核对的 unknown 正常返回，不抛 503。
    let receipt_path = format!(
        "/m/api/v1/antigravity/receipt?expected_host_id={TEST_HOST_ID}&session_id={SID}&action_id=unk-1"
    );
    let receipt = h.call(&receipt_path, None, 200).await;
    assert_eq!(receipt["state"], "unknown");
    assert_eq!(receipt["manualNotObserved"], true);
    // 其他动作的等待闸保持原样（不解除其他动作/会话的锁）。
    let other_waiting: Option<String> = h.state.store.with(|c| {
        c.query_row(
            "SELECT waiting_action FROM agy_lanes WHERE host=?1 AND scope=?2",
            rusqlite::params![TEST_HOST_ID, other_scope],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(other_waiting.as_deref(), Some("obs-other"));
    // notObserved 重复确认幂等，不重复写审计。
    let not_obs_audits: i64 = h.state.store.with(|c| {
        c.query_row(
            "SELECT count(*) FROM write_audit WHERE summary LIKE '%manualNotObserved%'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    h.call(confirm, Some(&body("unk-1", "notObserved")), 200)
        .await;
    let not_obs_audits_after: i64 = h.state.store.with(|c| {
        c.query_row(
            "SELECT count(*) FROM write_audit WHERE summary LIKE '%manualNotObserved%'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        not_obs_audits, 1,
        "first notObserved confirm writes exactly one audit"
    );
    assert_eq!(
        not_obs_audits_after, not_obs_audits,
        "duplicate notObserved confirm must not add audit"
    );
    // 已人工核对未观察到的 unknown 不再阻断新发送资格。
    let send_in_flight: bool = h
        .state
        .store
        .with(|c| ledger::send_in_flight(c, TEST_HOST_ID, &scope).unwrap());
    assert!(!send_in_flight);
    let outbox_blocked: bool = h.state.store.with(|c| {
        crate::remote::antigravity_control::outbox::blocked(c, TEST_HOST_ID, &scope).unwrap()
    });
    assert!(!outbox_blocked);
    // 非发送决策动作不得走消息人工核对：不改状态、不写审计、不放闸。
    let decision_scope = ledger::digest("scope", &["confirm-decision"]);
    insert_confirm_row(
        &h,
        &device,
        paired,
        "stop-1",
        "stop",
        "unknown",
        &decision_scope,
    );
    let stop_audits_before: i64 = h.state.store.with(|c| {
        c.query_row(
            "SELECT count(*) FROM write_audit WHERE action='stop'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    h.call(confirm, Some(&body("stop-1", "notObserved")), 409)
        .await;
    let (stop_phase, stop_reason): (String, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT phase,reason FROM agy_actions WHERE action='stop-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(stop_phase, "unknown");
    assert_eq!(stop_reason, None);
    let stop_audits_after: i64 = h.state.store.with(|c| {
        c.query_row(
            "SELECT count(*) FROM write_audit WHERE action='stop'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(stop_audits_after, stop_audits_before);
    // 跨会话 sessionId 不匹配返回 409，不改状态、不写审计。
    let cross_session = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID2,"actionId":"obs-1","kind":"observed"}).to_string();
    h.call(confirm, Some(&cross_session), 409).await;
    assert_eq!(
        confirm_audit_count(&h),
        2,
        "rejected confirms must not write audits"
    );
    // 其他阶段（notSent 等）不可确认；不匹配阶段返回 409。
    let bad_kind = h
        .call(confirm, Some(&body("obs-1", "notObserved")), 409)
        .await;
    assert!(bad_kind.is_null(), "409 rejection must have empty body");
    assert_eq!(h.count(), 0, "confirm route must never deliver messages");
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn agy_r3_confirm_unregistered_action_never_writes_tombstone() {
    use crate::database::dao::antigravity_control as ledger;
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let confirm = "/m/api/v1/antigravity/confirm";
    let raw_cookie = h.cookie.trim_start_matches("mam_device=");
    let device = ledger::device_key(raw_cookie);
    let paired: i64 = h
        .state
        .store
        .with(|c| ledger::grant(c, raw_cookie).unwrap());
    // 本 scope 已有在途未知动作的等待闸：确认未登记动作不得顺带放闸。
    let busy_scope = ledger::digest("scope", &["unregistered-busy-lane"]);
    insert_confirm_row(
        &h,
        &device,
        paired,
        "inflight-1",
        "send",
        "unknown",
        &busy_scope,
    );
    // AC-09 起同根未决动作本身会阻断新发送资格；本用例只验证其他作用域等待闸
    // 不被未登记确认顺带释放，故让该在途未知动作属于另一原会话根。
    h.state.store.with(|c| {
        c.execute(
            "UPDATE agy_actions SET session='agy:cli:100:18:other-root' WHERE action='inflight-1'",
            [],
        )
        .unwrap();
    });
    set_confirm_lane(&h, &busy_scope, &device, Some("inflight-1"));
    let body = |action: &str, kind: &str| {
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"actionId":action,"kind":kind})
            .to_string()
    };
    // 无 /view 发送资格证明时同样拒绝。
    let unregistered_id = "11111111-2222-4333-8444-555555555555";
    h.call(confirm, Some(&body(unregistered_id, "notObserved")), 409)
        .await;
    // 即使持有真实签发的 /view 票据，未登记动作仍一律 409（不再写 notSent 墓碑）。
    let issued_view = h.call(VIEW, None, 200).await;
    assert_eq!(issued_view["allowed"], json!(["send"]));
    let actions_before: i64 = h.state.store.with(|c| {
        c.query_row("SELECT count(*) FROM agy_actions", [], |r| r.get(0))
            .unwrap()
    });
    let http_actions_before: i64 = h.state.store.with(|c| {
        c.query_row("SELECT count(*) FROM agy_http_actions", [], |r| r.get(0))
            .unwrap()
    });
    let audits_before = confirm_audit_count(&h);
    let other_uuid = "22222222-3333-4444-8555-555555555555";
    for id in [unregistered_id, other_uuid] {
        h.call(confirm, Some(&body(id, "notObserved")), 409).await;
        h.call(confirm, Some(&body(id, "observed")), 409).await;
    }
    // 非 UUID 短 ID（字符均在 id() 允许集内，不触发 400）未登记时同样 409 且零落库。
    h.call(confirm, Some(&body("short-1", "notObserved")), 409)
        .await;
    h.call(confirm, Some(&body("short-1", "observed")), 409)
        .await;
    // 重复未登记确认仍然 409。
    h.call(confirm, Some(&body(unregistered_id, "notObserved")), 409)
        .await;

    for id in [unregistered_id, other_uuid, "short-1"] {
        let count: i64 = h.state.store.with(|c| {
            c.query_row(
                "SELECT count(*) FROM agy_actions WHERE action=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            count, 0,
            "unregistered confirm must not insert agy_actions rows"
        );
    }
    let actions_after: i64 = h.state.store.with(|c| {
        c.query_row("SELECT count(*) FROM agy_actions", [], |r| r.get(0))
            .unwrap()
    });
    let http_actions_after: i64 = h.state.store.with(|c| {
        c.query_row("SELECT count(*) FROM agy_http_actions", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(
        actions_after, actions_before,
        "agy_actions row count unchanged"
    );
    assert_eq!(
        http_actions_after, http_actions_before,
        "agy_http_actions row count unchanged"
    );
    assert_eq!(
        confirm_audit_count(&h),
        audits_before,
        "unregistered confirm must not write write_audit"
    );
    let lane_waiting: (Option<String>, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT waiting_device, waiting_action FROM agy_lanes WHERE host=?1 AND scope=?2",
            rusqlite::params![TEST_HOST_ID, busy_scope],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(lane_waiting.0.as_deref(), Some(device.as_str()));
    assert_eq!(lane_waiting.1.as_deref(), Some("inflight-1"));
    assert_eq!(h.count(), 0, "unregistered confirm must not dispatch");
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn agy_r3_confirm_unregistered_action_late_post_registers_at_most_once() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let confirm = "/m/api/v1/antigravity/confirm";
    let action_id = "11111111-2222-4333-8444-555555555555";
    let confirm_body =
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"actionId":action_id,"kind":"notObserved"})
            .to_string();
    let view = h.call(VIEW, None, 200).await;
    assert_eq!(view["allowed"], json!(["send"]));
    let post_body = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":view["binding"],"actionId":action_id,"kind":"send","text":"ping","objectIds":[]}).to_string();

    // 未登记动作 GET 回执返回 404，且不影响后续同 ID 正常登记。
    let unregistered_receipt_path = format!(
        "/m/api/v1/antigravity/receipt?expected_host_id={TEST_HOST_ID}&session_id={SID}&action_id={action_id}"
    );
    h.call(&unregistered_receipt_path, None, 404).await;
    // 先收到未登记的 notObserved：409 且不落墓碑，不占住动作 ID。
    h.call(confirm, Some(&confirm_body), 409).await;
    let pre_post_rows: i64 = h.state.store.with(|c| {
        c.query_row(
            "SELECT count(*) FROM agy_actions WHERE action=?1",
            [action_id],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        pre_post_rows, 0,
        "unregistered notObserved confirm must not persist any row"
    );
    // 迟到原 POST（凭真实 /view binding）正常登记并派发，而非墓碑 notSent。
    let first = h.call(POST, Some(&post_body), 200).await;
    assert_ne!(
        first["state"], "notSent",
        "late POST must not hit a tombstone"
    );
    assert_ne!(first["manualNotObserved"], true);
    assert_eq!(h.count(), 1, "late POST must be delivered once");
    let row: (String, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT phase,reason FROM agy_actions WHERE action=?1",
            [action_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_ne!(row.0, "notSent", "stored phase must be a normal phase");
    assert_ne!(row.1.as_deref(), Some("manualNotObserved"));

    // 重复 POST 同 ID 幂等返回原回执，不重复投递、不重复建行。
    let repeat = h.call(POST, Some(&post_body), 200).await;
    assert_eq!(repeat, first, "duplicate POST returns the same receipt");
    assert_eq!(h.count(), 1, "duplicate POST must not deliver again");
    let action_rows: i64 = h.state.store.with(|c| {
        c.query_row(
            "SELECT count(*) FROM agy_actions WHERE action=?1",
            [action_id],
            |r| r.get(0),
        )
        .unwrap()
    });
    let http_rows: i64 = h.state.store.with(|c| {
        c.query_row(
            "SELECT count(*) FROM agy_http_actions WHERE action=?1",
            [action_id],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(action_rows, 1, "exactly one agy_actions row for action id");
    assert_eq!(
        http_rows, 1,
        "exactly one agy_http_actions row for action id"
    );
    let receipt_path = format!(
        "/m/api/v1/antigravity/receipt?expected_host_id={TEST_HOST_ID}&session_id={SID}&action_id={action_id}"
    );
    let receipt = h.call(&receipt_path, None, 200).await;
    assert_ne!(receipt["manualNotObserved"], true);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn agy_r3_confirm_unknown_not_observed_survives_store_busy_without_releasing_gate() {
    use crate::database::dao::antigravity_control as ledger;
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let confirm = "/m/api/v1/antigravity/confirm";
    let raw_cookie = h.cookie.trim_start_matches("mam_device=");
    let device = ledger::device_key(raw_cookie);
    let paired: i64 = h
        .state
        .store
        .with(|c| ledger::grant(c, raw_cookie).unwrap());
    let scope = ledger::digest("scope", &["confirm-store-busy"]);
    insert_confirm_row(&h, &device, paired, "unk-busy", "send", "unknown", &scope);
    set_confirm_lane(&h, &scope, &device, Some("unk-busy"));
    let body = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"actionId":"unk-busy","kind":"notObserved"}).to_string();
    let audits_before = confirm_audit_count(&h);

    // 不调用 VIEW，直接触发 SQLite UPDATE 失败使确认事务回滚。
    h.state.store.with(|c| {
        c.execute_batch(
            "CREATE TRIGGER block_confirm_update BEFORE UPDATE ON agy_actions BEGIN SELECT RAISE(ABORT,'fixture'); END",
        )
        .unwrap();
    });
    h.call(confirm, Some(&body), 503).await;
    let (phase, reason): (String, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT phase,reason FROM agy_actions WHERE action='unk-busy'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(phase, "unknown", "failed confirm must keep phase unknown");
    assert_eq!(
        reason, None,
        "failed confirm must not persist manualNotObserved"
    );
    let lane_waiting: (Option<String>, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT waiting_device, waiting_action FROM agy_lanes WHERE host=?1 AND scope=?2",
            rusqlite::params![TEST_HOST_ID, scope],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(lane_waiting.0.as_deref(), Some(device.as_str()));
    assert_eq!(
        lane_waiting.1.as_deref(),
        Some("unk-busy"),
        "failed confirm must not release waiting gate"
    );
    assert_eq!(
        confirm_audit_count(&h),
        audits_before,
        "failed confirm must not write audit"
    );
    let still_in_flight: bool = h
        .state
        .store
        .with(|c| ledger::send_in_flight(c, TEST_HOST_ID, &scope).unwrap());
    assert!(still_in_flight, "unresolved unknown must still block sends");
    assert_eq!(h.count(), 0, "failed confirm must not dispatch");

    // 移除存储故障后恢复可写：同动作正常 200 结算并放闸。
    h.state.store.with(|c| {
        c.execute_batch("DROP TRIGGER block_confirm_update")
            .unwrap();
    });
    let ok = h.call(confirm, Some(&body), 200).await;
    assert_eq!(ok["state"], "unknown");
    assert_eq!(ok["manualNotObserved"], true);
    let after: (String, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT phase,reason FROM agy_actions WHERE action='unk-busy'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(after.0, "unknown");
    assert_eq!(after.1.as_deref(), Some("manualNotObserved"));
    let lane_after: (Option<String>, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT waiting_device, waiting_action FROM agy_lanes WHERE host=?1 AND scope=?2",
            rusqlite::params![TEST_HOST_ID, scope],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(lane_after.0, None);
    assert_eq!(lane_after.1, None);
    assert_eq!(confirm_audit_count(&h), audits_before + 1);
    h.call(confirm, Some(&body), 200).await;
    assert_eq!(
        confirm_audit_count(&h),
        audits_before + 1,
        "repeated confirm after recovery must stay idempotent"
    );
    assert_eq!(h.count(), 0);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn agy_r3_confirm_db_lock_contention_does_not_settle_or_release_gate() {
    use crate::database::dao::antigravity_control as ledger;
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let confirm = "/m/api/v1/antigravity/confirm";
    let raw_cookie = h.cookie.trim_start_matches("mam_device=");
    let device = ledger::device_key(raw_cookie);
    let paired: i64 = h
        .state
        .store
        .with(|c| ledger::grant(c, raw_cookie).unwrap());
    let scope = ledger::digest("scope", &["confirm-db-lock-contention"]);
    insert_confirm_row(&h, &device, paired, "unk-lock", "send", "unknown", &scope);
    set_confirm_lane(&h, &scope, &device, Some("unk-lock"));
    let body = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"actionId":"unk-lock","kind":"notObserved"}).to_string();
    let audits_before = confirm_audit_count(&h);

    // 在独立 OS 线程持有 DB 连接锁：gate 与 verify_origin 都走阻塞 with()，若直接在
    // 单线程 tokio 测试线程上发请求会把测试线程本身卡在锁上；因此请求也放到独立 OS 线程
    // 的 runtime 中发出。release_tx 在 panic 时也会随作用域 drop，recv 出错即释放锁。
    let store = h.state.store.clone();
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let lock_handle = std::thread::spawn(move || {
        let crate::remote::pairing::DeviceStore::Owned(arc) = &store else {
            panic!("expected Owned in-memory store");
        };
        let _guard = arc.lock().unwrap_or_else(|e| e.into_inner());
        let _ = held_tx.send(());
        let _ = release_rx.recv();
    });
    held_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("DB lock holder must acquire the lock");
    assert!(
        h.state.store.try_available(|_| ()).unwrap().is_none(),
        "DB connection lock must be contended while held"
    );

    let app = h.app.clone();
    let cookie = h.cookie.clone();
    let req_body = body.clone();
    let (req_start_tx, req_start_rx) = std::sync::mpsc::channel::<()>();
    let req_handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("request runtime");
        let _ = req_start_tx.send(());
        rt.block_on(app.oneshot(req_raw("POST", confirm, Some(&cookie), Some(&req_body))))
            .expect("confirm request must produce a response")
            .status()
    });
    req_start_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("request thread must start");
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        !req_handle.is_finished(),
        "confirm must not complete while DB connection lock is held"
    );
    assert!(
        h.state.store.try_available(|_| ()).unwrap().is_none(),
        "DB lock must still be held before release"
    );

    // 释放 DB 锁（drop sender 兜底）：排队的确认随后正常结算且只生效一次。
    drop(release_tx);
    lock_handle
        .join()
        .expect("DB lock holder thread must finish cleanly");
    let status = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::task::spawn_blocking(move || req_handle.join()),
    )
    .await
    .expect("queued confirm must complete after DB lock release")
    .expect("join task must not panic")
    .expect("request thread must not panic");
    assert_eq!(
        status, 200,
        "queued confirm must succeed after lock release"
    );

    let (phase, reason): (String, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT phase,reason FROM agy_actions WHERE action='unk-lock'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(phase, "unknown");
    assert_eq!(reason.as_deref(), Some("manualNotObserved"));
    let lane_after: (Option<String>, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT waiting_device, waiting_action FROM agy_lanes WHERE host=?1 AND scope=?2",
            rusqlite::params![TEST_HOST_ID, scope],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(
        lane_after,
        (None, None),
        "gate released once after settlement"
    );
    assert_eq!(
        confirm_audit_count(&h),
        audits_before + 1,
        "exactly one manualNotObserved audit entry after contention"
    );
    h.call(confirm, Some(&body), 200).await;
    assert_eq!(
        confirm_audit_count(&h),
        audits_before + 1,
        "repeated confirm after lock release stays idempotent"
    );

    // 监听已关闭（open=false）：accept_turn 返回 Ok(None) 且 missed=false → 409，
    // 不写审计、不放闸、不结算，行仍为 unknown。
    let scope_closed = ledger::digest("scope", &["confirm-closed-listener"]);
    insert_confirm_row(
        &h,
        &device,
        paired,
        "unk-closed",
        "send",
        "unknown",
        &scope_closed,
    );
    set_confirm_lane(&h, &scope_closed, &device, Some("unk-closed"));
    let closed_rt = Arc::new(Runtime::new());
    closed_rt.close();
    let closed_app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), closed_rt);
    let closed_body = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"actionId":"unk-closed","kind":"notObserved"}).to_string();
    check(
        &closed_app,
        confirm,
        Some(&h.cookie),
        Some(&closed_body),
        409,
    )
    .await;
    let closed_row: (String, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT phase,reason FROM agy_actions WHERE action='unk-closed'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(
        closed_row.0, "unknown",
        "closed runtime confirm must not settle row"
    );
    assert_eq!(
        closed_row.1, None,
        "closed runtime confirm must not write manualNotObserved"
    );
    let closed_lane: (Option<String>, Option<String>) = h.state.store.with(|c| {
        c.query_row(
            "SELECT waiting_device, waiting_action FROM agy_lanes WHERE host=?1 AND scope=?2",
            rusqlite::params![TEST_HOST_ID, scope_closed],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(
        closed_lane.0.as_deref(),
        Some(device.as_str()),
        "closed runtime confirm must not release lane device"
    );
    assert_eq!(
        closed_lane.1.as_deref(),
        Some("unk-closed"),
        "closed runtime confirm must not release waiting gate"
    );
    assert_eq!(
        confirm_audit_count(&h),
        audits_before + 1,
        "closed runtime confirm must not write audit"
    );
    assert_eq!(h.count(), 0, "confirm must never dispatch new deliveries");
}

#[tokio::test]
async fn agy_r3_host_level_official_entry_survives_no_instance_and_ambiguous() {
    let h = Harness::new();
    // 主机已保存合法官方地址（即使没有存活 App 实例）。
    h.state.store.with(|c| {
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS antigravity_remote(slot INTEGER PRIMARY KEY CHECK(slot=1), pid INTEGER NOT NULL, generation INTEGER NOT NULL, instance_id TEXT NOT NULL);
             INSERT OR REPLACE INTO antigravity_remote VALUES(1, 0, 0, 'fixture-id');",
        )
        .unwrap();
    });
    let path = format!("/m/api/v1/antigravity/official?expected_host_id={TEST_HOST_ID}");
    let body = h.call(&path, None, 200).await;
    assert_eq!(body["hostId"], TEST_HOST_ID);
    assert_eq!(
        body["officialUrl"],
        "https://antigravity.google.com/r/fixture-id"
    );
    // 换主机或未授权设备不得读取上一主机地址。
    h.call(&path.replace(TEST_HOST_ID, "other-host"), None, 409)
        .await;
    let r = h
        .app
        .clone()
        .oneshot(req_raw("GET", &path, None, None))
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    // 删除地址后入口消失。
    h.state.store.with(|c| {
        c.execute("DELETE FROM antigravity_remote WHERE slot=1", [])
            .unwrap();
    });
    let gone = h.call(&path, None, 200).await;
    assert!(gone.get("officialUrl").is_none());
}

#[tokio::test]
async fn agy_p4_t17_direct_delayed_no_queue() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.fixture().delayed.store(true, Ordering::Release);
    let a = h.action().await;
    h.call(POST, Some(&a.to_string()), 200).await;
    let (_l, w) = h.run_listener();
    h.complete(1);
    h.tick().await;
    assert!(h.waiting());
    h.fixture().delayed.store(false, Ordering::Release);
    for _ in 0..10 {
        h.tick().await;
        if !h.waiting() {
            break;
        }
    }
    assert!(!h.waiting());
    assert_eq!(h.count(), 1);
    h.rt.close();
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t17_terminal_blockers() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use crate::session::TurnTermination::*;
    let h = Harness::new();
    h.enqueue_busy().await;
    let (_l, w) = h.run_listener();
    for i in 0..9 {
        {
            let t = h.fixture().target.lock().unwrap();
            let mut p = h.fixture().progress.lock().unwrap();
            p.source = Some(crate::services::antigravity_control::queue::Progress::source_for(&t));
            p.turn = t.turn.clone();
            p.order = t.order;
            p.term = match i {
                0 => Aborted,
                1 => Failed,
                2 => SessionEnded,
                3 => Unknown,
                _ => Completed,
            };
            p.pending = i == 4;
            p.running_child = i == 5;
            p.disconnected = i == 6;
            if i == 7 {
                p.turn = "late".into()
            }
            if i == 8 {
                p.order += 1
            }
        }
        h.tick().await;
        assert_eq!(h.count(), 0);
    }
    h.complete(0);
    h.await_count(1).await;
    h.rt.close();
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t17_before_accept_revoke() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.enqueue_busy().await;
    let st = h.state.clone();
    *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
        st.store.with(|c| {
            c.execute("UPDATE remote_devices SET last_seen_at=0", [])
                .unwrap()
        });
    }));
    h.complete(0);
    let (_l, w) = h.run_listener();
    h.tick().await;
    h.rt.close();
    w.await.unwrap();
    assert_eq!(h.count(), 0);
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row(
                "SELECT a.phase FROM agy_outbox o JOIN agy_actions a USING(device,host,action)",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "notSent"
        )
    });
}

#[tokio::test]
async fn agy_p4_t17_old_listener_and_stale_head() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.enqueue_busy().await;
    h.rt.close();
    h.complete(0);
    let (_l, w) = h.run_listener();
    w.await.unwrap();
    let next = Harness::new();
    *next.fixture().queue.lock().unwrap() = true;
    next.complete(0);
    let l = crate::remote::antigravity_control::runtime::Listener(next.rt.clone());
    let w = l.start(h.state.clone()).unwrap();
    next.tick().await;
    drop(l);
    w.await.unwrap();
    assert_eq!(next.count() + h.count(), 0);
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row("SELECT reason FROM agy_relay", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "targetChanged"
        )
    });
}

#[tokio::test]
async fn agy_p4_t17_idle_resume_two_wakers() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    let mut edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"pause","kind":"pause","revision":"0"});
    h.call(OUT, Some(&edit.to_string()), 200).await;
    let mut a = send_from(&v);
    for key in ["first", "second"] {
        a["actionId"] = json!(key);
        h.call(POST, Some(&a.to_string()), 200).await;
    }
    let (l, w) = h.run_listener();
    let w2 = l.start(h.state.clone()).unwrap();
    h.idle_proof();
    h.tick().await;
    assert_eq!(h.count(), 0);
    edit["actionId"] = json!("resume");
    edit["kind"] = json!("resume");
    edit["revision"] = json!("3");
    h.call(OUT, Some(&edit.to_string()), 200).await;
    h.await_count(1).await;
    h.complete(0);
    h.tick().await;
    assert_eq!(h.count(), 1);
    h.complete(1);
    h.await_count(2).await;
    drop(l);
    w.await.unwrap();
    w2.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t17_permit_missing_attachment_and_revoke() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for i in 0..3 {
        let h = Harness::new();
        h.enqueue_busy().await;
        let permit = if i == 0 {
            Some(transport::Permit::take().unwrap())
        } else {
            None
        };
        if i == 1 {
            h.state.store.with(|c|c.execute("UPDATE agy_outbox SET payload=json_set(payload,'$.objectIds',json_array('missing'))",[]).unwrap());
        } else if i == 2 {
            h.state.store.with(|c| {
                c.execute("UPDATE remote_devices SET last_seen_at=0", [])
                    .unwrap()
            });
        }
        h.complete(0);
        let (l, w) = h.run_listener();
        h.tick().await;
        assert_eq!(h.count(), 0);
        h.state.store.with(|c| {
            assert_eq!(
                c.query_row("SELECT phase FROM agy_actions", [], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                "queued"
            )
        });
        if i == 0 {
            drop(permit);
            h.rt.wake();
            h.await_count(1).await;
        }
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t17_restart_requires_original_resume() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let old = Harness::new();
    old.enqueue_busy().await;
    old.rt.close();
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    h.complete(0);
    let listener = crate::remote::antigravity_control::runtime::Listener(h.rt.clone());
    let worker = listener.start(old.state.clone()).unwrap();
    let app = router_with_runtime(old.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    h.tick().await;
    let v = check(&app, VIEW, Some(&old.cookie), None, 200).await;
    assert_eq!(v["outbox"]["reason"], "targetChanged");
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"resume","kind":"resume","revision":v["outbox"]["revision"]});
    check(&app, OUT, Some(&old.cookie), Some(&edit.to_string()), 200).await;
    h.await_count(1).await;
    drop(listener);
    worker.await.unwrap();
    assert_eq!(old.count(), 0);
}

#[tokio::test]
async fn agy_p4_t17_unknown_no_retry() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.enqueue_busy().await;
    h.fixture().delayed.store(true, Ordering::Release);
    h.complete(0);
    let (l, w) = h.run_listener();
    h.await_count(1).await;
    h.complete(1);
    h.tick().await;
    h.tick().await;
    assert!(h.waiting());
    let v = h.call(VIEW, None, 200).await;
    assert_eq!(v["outbox"]["items"][0]["editable"], false);
    assert_eq!(v["outbox"]["items"][0]["recoverable"], false);
    h.fixture().delayed.store(false, Ordering::Release);
    for _ in 0..8 {
        h.tick().await;
        if !h.waiting() {
            break;
        }
    }
    assert!(!h.waiting());
    assert_eq!(h.count(), 1);
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t17_close_after_claim() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.enqueue_busy().await;
    let rt = Arc::downgrade(&h.rt);
    *h.fixture().before_submit.lock().unwrap() =
        Some(Box::new(move || rt.upgrade().unwrap().close()));
    h.complete(0);
    let (_l, w) = h.run_listener();
    tokio::time::timeout(std::time::Duration::from_secs(3), w)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h.count(), 0);
    let next = Harness::new();
    *next.fixture().queue.lock().unwrap() = true;
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), next.rt.clone());
    let v = check(&app, VIEW, Some(&h.cookie), None, 200).await;
    assert_eq!(v["outbox"]["reason"], "notSent");
    assert_eq!(v["outbox"]["items"][0]["recoverable"], true);
    assert_eq!(v["outbox"]["items"][0]["editable"], false);
}

fn relay_edit(v: &Value, key: &str, kind: &str) -> String {
    json!({"expectedHostId":TEST_HOST_ID,"sessionId":v["sessionId"],"binding":v["binding"],"actionId":key,"kind":kind,"revision":v["outbox"]["revision"]}).to_string()
}

impl Harness {
    async fn paused_head(&self) {
        *self.fixture().queue.lock().unwrap() = true;
        let v = self.call(VIEW, None, 200).await;
        self.call(OUT, Some(&relay_edit(&v, "p", "pause")), 200)
            .await;
        self.call(POST, Some(&send_from(&v).to_string()), 200).await;
    }
    fn idle_proof(&self) {
        let f = self.fixture();
        let t = f.target.lock().unwrap();
        *f.progress.lock().unwrap() = crate::services::antigravity_control::queue::Progress {
            source: Some(crate::services::antigravity_control::queue::Progress::source_for(&t)),
            turn: t.turn.clone(),
            order: t.order,
            ..Default::default()
        };
    }
}

#[tokio::test]
async fn agy_p4_t17_f1_scan_recovery() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.call(POST, Some(&h.action().await.to_string()), 200).await;
    h.degraded.store(true, Ordering::Release);
    let (l, w) = h.run_listener();
    h.tick().await;
    assert!(h.waiting());
    h.degraded.store(false, Ordering::Release);
    h.complete(1);
    h.tick().await;
    h.tick().await;
    drop(l);
    w.await.unwrap();
    assert!(!h.waiting());
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_p4_t17_f1_stale_progress() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.paused_head().await;
    let v = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&v, "r", "resume")), 200).await;
    let (l, w) = h.run_listener();
    h.tick().await;
    assert_eq!(h.count(), 0);
    h.idle_proof();
    h.fixture().progress.lock().unwrap().order += 1;
    h.tick().await;
    assert_eq!(h.count(), 0);
    h.idle_proof();
    h.rt.wake();
    h.await_count(1).await;
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t17_f1_conflicting_reference() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let mut a = send_from(&h.call(VIEW, None, 200).await);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "applied"
    );
    a["actionId"] = json!("second");
    h.call(POST, Some(&a.to_string()), 200).await;
    h.fixture()
        .links
        .lock()
        .unwrap()
        .values_mut()
        .next()
        .unwrap()
        .1
        .reference = "different".into();
    h.complete(1);
    let (l, w) = h.run_listener();
    h.tick().await;
    h.tick().await;
    drop(l);
    w.await.unwrap();
    assert_eq!(h.count(), 1);
    assert!(h.waiting());
}

#[tokio::test]
async fn agy_p4_t17_f1_child_local_management() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.child.lock().unwrap() = true;
    *h.fixture().queue.lock().unwrap() = true;
    *h.busy.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    assert_eq!(v["allowed"], json!(["queue"]));
    h.call(POST, Some(&send_from(&v).to_string()), 200).await;
    let v = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&v, "pause", "pause")), 200)
        .await;
    let v = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&v, "resume", "resume")), 200)
        .await;
    *h.busy.lock().unwrap() = false;
    h.complete(0);
    let (l, w) = h.run_listener();
    h.tick().await;
    assert_eq!(h.count(), 0);
    *h.child.lock().unwrap() = false;
    h.rt.wake();
    h.await_count(1).await;
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t17_f1_two_active_windows() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for closed in [false, true] {
        let h = Harness::new();
        let other = paired_cookie(&h.state, "other");
        let mut second = h.fixture().target.lock().unwrap().clone();
        second.peer.view.pid = 18;
        second.peer.view.born += 1;
        h.fixture().extra_views.lock().unwrap().insert(18, second);
        h.enqueue_busy().await;
        *h.busy.lock().unwrap() = true;
        let v = check(&h.app, &VIEW.replace(SID, SID2), Some(&other), None, 200).await;
        check(
            &h.app,
            POST,
            Some(&other),
            Some(&send_from(&v).to_string()),
            200,
        )
        .await;
        *h.busy.lock().unwrap() = false;
        if closed {
            h.fixture().closed_views.lock().unwrap().insert(17);
        }
        h.complete(0);
        let (l, w) = h.run_listener();
        if closed {
            h.tick().await;
            assert_eq!(h.count(), 0);
        } else {
            h.await_count(1).await;
            h.complete(1);
            h.await_count(2).await;
            let links = h.fixture().links.lock().unwrap();
            for (t, link) in links.values() {
                assert_eq!(t.peer.view.pid, 16 + link.index as u32)
            }
        }
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t17_f1_foreign_resume() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for revoked in [false, true] {
        let h = Harness::new();
        let other = paired_cookie(&h.state, "other");
        h.paused_head().await;
        h.idle_proof();
        if revoked {
            h.state
                .store
                .with(|c| crate::remote::pairing::revoke_device(c, "p4-one").unwrap());
        }
        let (l, w) = h.run_listener();
        h.tick().await;
        let v = check(&h.app, VIEW, Some(&other), None, 200).await;
        check(
            &h.app,
            OUT,
            Some(&other),
            Some(&relay_edit(&v, "foreign", "resume")),
            409,
        )
        .await;
        h.tick().await;
        let after = check(&h.app, VIEW, Some(&other), None, 200).await;
        assert_eq!(after["outbox"], v["outbox"]);
        assert_eq!(h.count(), 0);
        if !revoked {
            let v = h.call(VIEW, None, 200).await;
            h.call(OUT, Some(&relay_edit(&v, "own", "resume")), 200)
                .await;
            h.await_count(1).await;
        } else {
            assert_eq!(v["outbox"]["reason"], "deviceRevoked")
        }
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t17_f1_reference_change_before_effect() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let mut a = send_from(&h.call(VIEW, None, 200).await);
    h.call(POST, Some(&a.to_string()), 200).await;
    a["actionId"] = json!("second");
    h.call(POST, Some(&a.to_string()), 200).await;
    let weak = Arc::downgrade(&h.rt);
    *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
        weak.upgrade()
            .unwrap()
            .fixture
            .as_ref()
            .unwrap()
            .links
            .lock()
            .unwrap()
            .values_mut()
            .next()
            .unwrap()
            .1
            .reference = "replaced".into();
    }));
    h.complete(1);
    let (l, w) = h.run_listener();
    h.tick().await;
    h.tick().await;
    drop(l);
    w.await.unwrap();
    assert_eq!(h.count(), 1);
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row(
                "SELECT phase FROM agy_actions WHERE action='second'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "notSent"
        )
    });
}

#[tokio::test]
async fn agy_p4_t17_f1_cross_root_and_same_device_wrong_window() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.paused_head().await;
    let mut second = h.fixture().target.lock().unwrap().clone();
    second.peer.view.pid = 18;
    h.fixture().extra_views.lock().unwrap().insert(18, second);
    let v = h.call(&VIEW.replace(SID, SID2), None, 200).await;
    h.call(OUT, Some(&relay_edit(&v, "wrong", "resume")), 409)
        .await;
    let v = h.call(VIEW, None, 200).await;
    h.idle_proof();
    h.fixture()
        .progress
        .lock()
        .unwrap()
        .source
        .as_mut()
        .unwrap()
        .1 = "different-root".into();
    h.call(OUT, Some(&relay_edit(&v, "right", "resume")), 200)
        .await;
    let (l, w) = h.run_listener();
    h.tick().await;
    assert_eq!(h.count(), 0);
    h.idle_proof();
    h.rt.wake();
    h.await_count(1).await;
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t17_f2_degraded_after_claim() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.enqueue_busy().await;
    let degraded = h.degraded.clone();
    *h.fixture().before_submit.lock().unwrap() =
        Some(Box::new(move || degraded.store(true, Ordering::Release)));
    h.complete(0);
    let (l, w) = h.run_listener();
    h.tick().await;
    assert!(h.degraded.load(Ordering::Acquire));
    h.degraded.store(false, Ordering::Release);
    h.tick().await;
    drop(l);
    w.await.unwrap();
    assert_eq!(h.count(), 0);
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row("SELECT phase FROM agy_actions WHERE action='a1'", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "notSent"
        )
    });
    let h2 = Harness::new();
    *h2.fixture().queue.lock().unwrap() = true;
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h2.rt.clone());
    let v = check(&app, VIEW, Some(&h.cookie), None, 200).await;
    assert_eq!(v["outbox"]["items"][0]["recoverable"], true);
    assert_eq!(v["outbox"]["items"][0]["editable"], false);
}

#[tokio::test]
async fn agy_p4_t17_f2_direct_child_busy_then_idle() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let a = send_from(&h.call(VIEW, None, 200).await);
    let hook = h.host_hook.clone();
    let busy = h.busy.clone();
    let child = h.child.clone();
    *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
        *child.lock().unwrap() = true;
        *busy.lock().unwrap() = true;
        let mut calls = 0;
        *hook.lock().unwrap() = Some(Box::new(move || {
            calls += 1;
            if calls == 2 {
                *busy.lock().unwrap() = false;
            }
        }));
    }));
    let result = h.call(POST, Some(&a.to_string()), 200).await;
    assert_eq!(h.count(), 0);
    assert_eq!(result["state"], "notSent");
}

#[tokio::test]
async fn agy_p4_t17_f2_late_blocker() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for relay in [false, true] {
        for pending in [false, true] {
            let h = Harness::new();
            *h.fixture().queue.lock().unwrap() = true;
            let a = send_from(&h.call(VIEW, None, 200).await);
            if relay {
                h.enqueue_busy().await;
                h.complete(0);
            }
            let hook = h.host_hook.clone();
            let child = h.child.clone();
            let weak = Arc::downgrade(&h.rt);
            *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
                let mut calls = 0;
                *hook.lock().unwrap() = Some(Box::new(move || {
                    calls += 1;
                    if calls == 4 {
                        if pending {
                            weak.upgrade()
                                .unwrap()
                                .fixture
                                .as_ref()
                                .unwrap()
                                .progress
                                .lock()
                                .unwrap()
                                .pending = true;
                        } else {
                            *child.lock().unwrap() = true
                        }
                    }
                }));
            }));
            if relay {
                let (l, w) = h.run_listener();
                h.tick().await;
                drop(l);
                w.await.unwrap();
            } else {
                h.call(POST, Some(&a.to_string()), 200).await;
            }
            assert_eq!(h.count(), 0, "relay={relay}, pending={pending}");
            h.state.store.with(|c| {
                assert_eq!(
                    c.query_row("SELECT phase FROM agy_actions WHERE action='a1'", [], |r| r
                        .get::<_, String>(0))
                        .unwrap(),
                    "notSent"
                )
            });
        }
    }
}

#[tokio::test]
async fn agy_p4_t17_f2_storage_failure_boundaries() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for inside in [false, true] {
        let h = Harness::new();
        let a = h.action().await;
        let st = Arc::downgrade(&h.state);
        let hook = h.host_hook.clone();
        *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
            let mut calls = 0;
            *hook.lock().unwrap() = Some(Box::new(move || {
                calls += 1;
                if calls == if inside { 4 } else { 1 } {
                    st.upgrade().unwrap().store.with(|c| {
                        c.execute_batch("ALTER TABLE agent_tools RENAME TO unavailable_tools")
                            .unwrap()
                    });
                }
            }));
        }));
        h.call(POST, Some(&a.to_string()), 503).await;
        assert_eq!(h.count(), 0);
        h.state.store.with(|c| {
            assert_eq!(
                c.query_row("SELECT phase FROM agy_actions WHERE action='a1'", [], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                if inside { "dispatching" } else { "notSent" }
            )
        });
    }
}

#[tokio::test]
async fn agy_p4_t17_f2_track_running_without_dispatch() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let mut a = send_from(&h.call(VIEW, None, 200).await);
    h.call(POST, Some(&a.to_string()), 200).await;
    a["actionId"] = json!("b");
    h.call(POST, Some(&a.to_string()), 200).await;
    *h.busy.lock().unwrap() = true;
    h.complete(1);
    h.fixture().progress.lock().unwrap().term = crate::session::TurnTermination::Unknown;
    let (l, w) = h.run_listener();
    h.tick().await;
    assert_eq!(h.count(), 1);
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row("SELECT waiting_turn FROM agy_lanes", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "turn-1"
        )
    });
    *h.busy.lock().unwrap() = false;
    h.fixture().progress.lock().unwrap().term = crate::session::TurnTermination::Completed;
    h.rt.wake();
    h.await_count(2).await;
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t18_take_back() {
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    *h.busy.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    h.call(POST, Some(&send_from(&v).to_string()), 200).await;
    let p = h.call(VIEW, None, 200).await;
    let edit = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":p["binding"],"actionId":"edit","kind":"takeBack","revision":"1","itemId":p["outbox"]["items"][0]["itemId"]});
    let result = h.call(OUT, Some(&edit.to_string()), 200).await;
    assert_eq!(result["draft"], json!({"text":"ping","objectIds":[]}));
    assert_eq!(result["waiting"], false);
    let url = GET.replace("/receipt", "/outbox").replace("=a1", "=edit");
    assert_eq!(h.call(&url, None, 200).await, result);
    assert_eq!(h.call(GET, None, 200).await["state"], "takenBack");
    let other = paired_cookie(&h.state, "other");
    check(&h.app, &url, Some(&other), None, 404).await;
}

fn item_edit(v: &Value, kind: &str) -> String {
    json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"edit","kind":kind,"revision":v["outbox"]["revision"],"itemId":v["outbox"]["items"][0]["itemId"]}).to_string()
}
#[tokio::test]
async fn agy_p4_t18_two_connections() {
    use crate::remote::{antigravity_control::runtime::Listener, pairing::DeviceStore};
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.enqueue_busy().await;
    let other = Harness::new();
    let path = h._dir.path().join("race.db");
    h.state.store.with(|c| {
        c.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
            .unwrap()
    });
    for store in [&h.state.store, &other.state.store] {
        let DeviceStore::Owned(lock) = store else {
            panic!()
        };
        let conn = rusqlite::Connection::open(&path).unwrap();
        crate::database::connection::configure_managed_connection(&conn).unwrap();
        *lock.lock().unwrap() = conn;
    }
    let view = h.call(VIEW, None, 200).await;
    let edit = item_edit(&view, "takeBack");
    h.complete(0);
    let listener = Listener(h.rt.clone());
    let worker = listener.start(other.state.clone()).unwrap();
    let response = h
        .app
        .clone()
        .oneshot(req_raw("POST", OUT, Some(&h.cookie), Some(&edit)))
        .await
        .unwrap();
    assert!(matches!(response.status().as_u16(), 200 | 409));
    let taken = response.status().is_success();
    h.tick().await;
    let claimed = h.count() == 1;
    assert_eq!(usize::from(taken) + usize::from(claimed), 1);
    drop(listener);
    worker.await.unwrap();
}
#[tokio::test]
async fn agy_p4_t18_head_no_heartbeat() {
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let old = chrono::Utc::now().timestamp_millis() - 60_000;
    h.state.store.with(|c| {
        c.execute("UPDATE remote_devices SET last_seen_at=?1", [old])
            .unwrap()
    });
    for method in ["HEAD", "GET"] {
        let r = h
            .app
            .clone()
            .oneshot(req_raw(
                method,
                &VIEW.replace("/view", "/outbox"),
                Some(&h.cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            h.state.store.with(|c| c
                .query_row("SELECT last_seen_at FROM remote_devices", [], |r| r
                    .get::<_, i64>(0))
                .unwrap()),
            old
        );
    }
}
#[tokio::test]
async fn agy_p4_t18_retract_and_copy() {
    for kind in ["retract", "recover", "discard"] {
        let h = Harness::new();
        h.enqueue_busy().await;
        if kind != "retract" {
            h.state.store.with(|c| {
                c.execute(
                    "UPDATE agy_actions SET phase='notSent' WHERE action='a1'",
                    [],
                )
                .unwrap()
            });
        }
        let v = h.call(VIEW, None, 200).await;
        let body = item_edit(&v, kind);
        let p = h.call(OUT, Some(&body), 200).await;
        assert_eq!(p["draft"].is_object(), kind == "recover");
        assert_eq!(h.call(OUT, Some(&body), 200).await, p);
        assert_eq!(
            h.call(GET, None, 200).await["state"],
            if kind == "retract" {
                "retracted"
            } else {
                "notSent"
            }
        );
        let fresh = h.call(VIEW, None, 200).await;
        assert_eq!(fresh["outbox"]["items"], json!([]));
        assert_eq!(fresh["outbox"]["waiting"], false);
        assert!(fresh["outbox"]["reason"].is_null());
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t18_resume_authority() {
    for mode in ["empty", "queued", "blocked"] {
        let h = Harness::new();
        *h.fixture().queue.lock().unwrap() = true;
        let v = h.call(VIEW, None, 200).await;
        h.call(OUT, Some(&relay_edit(&v, "pause", "pause")), 200)
            .await;
        if mode == "queued" {
            h.call(POST, Some(&send_from(&v).to_string()), 200).await;
        }
        if mode == "blocked" {
            h.state.store.with(|c|c.execute("INSERT INTO agy_relay(host,scope,reason) SELECT host,scope,'turnConflict' FROM agy_lanes",[]).unwrap());
        }
        let other = paired_cookie(&h.state, "other");
        let own = h.call(VIEW, None, 200).await;
        let foreign = check(&h.app, VIEW, Some(&other), None, 200).await;
        assert_eq!(own["outbox"]["canResume"], mode != "blocked");
        assert_eq!(foreign["outbox"]["canResume"], mode == "empty");
        check(
            &h.app,
            OUT,
            Some(&other),
            Some(&relay_edit(&foreign, "resume", "resume")),
            if mode == "empty" { 200 } else { 409 },
        )
        .await;
        let now = h.call(VIEW, None, 200).await;
        assert_eq!(now["outbox"]["paused"], mode != "empty");
        if mode == "blocked" {
            assert_eq!(now["outbox"]["reason"], "turnConflict");
        }
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t18_stale_and_audit() {
    let h = Harness::new();
    h.enqueue_busy().await;
    let view = h.call(VIEW, None, 200).await;
    let edit = item_edit(&view, "takeBack");
    let other = paired_cookie(&h.state, "other");
    let foreign = check(&h.app, VIEW, Some(&other), None, 200).await;
    check(
        &h.app,
        OUT,
        Some(&other),
        Some(&item_edit(&foreign, "takeBack")),
        409,
    )
    .await;
    h.state.store.with(|c|c.execute_batch("CREATE TRIGGER fail_edit BEFORE INSERT ON agy_queue_edits WHEN NEW.action='edit' BEGIN SELECT RAISE(ABORT,'fixture');END").unwrap());
    h.call(OUT, Some(&edit), 503).await;
    assert_eq!(h.call(GET, None, 200).await["state"], "queued");
    assert_eq!(h.call(VIEW, None, 200).await["outbox"], view["outbox"]);
    h.call(OUT, Some(&relay_edit(&view, "p", "pause")), 200)
        .await;
    h.call(OUT, Some(&edit), 409).await;
    assert_eq!(h.call(GET, None, 200).await["state"], "queued");
}

#[tokio::test]
async fn agy_p4_t18_ordered_objects_and_isolation() {
    use crate::database::dao::antigravity_control::digest;
    let h = Harness::new();
    h.enqueue_busy().await;
    let original = json!({"text":"  ping\n","objectIds":["b","a"]});
    h.state.store.with(|c| {
        let (device, paired): (String, i64) = c
            .query_row("SELECT device,pairing FROM agy_http_actions", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        let fp = digest(
            "http-send",
            &[
                &device,
                &paired.to_string(),
                TEST_HOST_ID,
                SID,
                "  ping\n",
                &digest("objects", &["b", "a"]),
                "direct",
            ],
        );
        c.execute("UPDATE agy_outbox SET payload=?1", [original.to_string()])
            .unwrap();
        c.execute("UPDATE agy_http_actions SET request_digest=?1", [fp])
            .unwrap();
    });
    let view = h.call(VIEW, None, 200).await;
    let edit = item_edit(&view, "takeBack");
    let p = h.call(OUT, Some(&edit), 200).await;
    assert_eq!(p["draft"], original);
    assert_eq!(p["viewId"], view["outbox"]["viewId"]);
    let generic = GET.replace("=a1", "=edit");
    assert!(h.call(&generic, None, 200).await["draft"].is_null());
    let url = generic.replace("/receipt", "/outbox");
    h.call(&format!("{url}&cursor=wrong"), None, 400).await;
    h.call(&format!("{url}&action_id=edit"), None, 400).await;
    h.fixture().target.lock().unwrap().peer.service.born += 1;
    h.call(&url, None, 404).await;
}

#[tokio::test]
async fn agy_p4_t18_f1_broken_head() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.enqueue_busy().await;
    let mut second = send_from(&h.call(VIEW, None, 200).await);
    second["actionId"] = json!("second");
    h.call(POST, Some(&second.to_string()), 200).await;
    h.state.store.with(|c|c.execute("UPDATE agy_outbox SET payload=json_set(payload,'$.objectIds',json_array('missing')) WHERE action='a1'",[]).unwrap());
    h.complete(0);
    let (l, w) = h.run_listener();
    h.tick().await;
    let v = h.call(VIEW, None, 200).await;
    assert_eq!(v["outbox"]["reason"], "draftUnavailable");
    h.call(OUT, Some(&item_edit(&v, "retract")), 200).await;
    h.await_count(1).await;
    assert_eq!(h.call(GET, None, 200).await["state"], "retracted");
    drop(l);
    w.await.unwrap();
}
#[tokio::test]
async fn agy_p4_t18_f1_empty_safety() {
    for reason in ["turnConflict", "targetChanged"] {
        let h = Harness::new();
        *h.fixture().queue.lock().unwrap() = true;
        let v = h.call(VIEW, None, 200).await;
        h.call(OUT, Some(&relay_edit(&v, "pause", "pause")), 200)
            .await;
        h.state.store.with(|c|c.execute_batch(&format!("UPDATE agy_lanes SET paused=0;INSERT INTO agy_relay(host,scope,reason) SELECT host,scope,'{reason}' FROM agy_lanes")).unwrap());
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["allowed"], json!(["queue"]));
        assert_eq!(v["outbox"]["canResume"], false);
        h.call(OUT, Some(&relay_edit(&v, "resume", "resume")), 409)
            .await;
        if reason == "turnConflict" {
            assert_eq!(
                h.call(POST, Some(&send_from(&v).to_string()), 200).await["state"],
                "queued"
            );
        }
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t18_f2_origin_after_retract() {
    let old = Harness::new();
    old.enqueue_busy().await;
    old.rt.close();
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    h.complete(0);
    let l = crate::remote::antigravity_control::runtime::Listener(h.rt.clone());
    let w = l.start(old.state.clone()).unwrap();
    let app = router_with_runtime(old.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    h.tick().await;
    let v = check(&app, VIEW, Some(&old.cookie), None, 200).await;
    assert_eq!(v["outbox"]["reason"], "targetChanged");
    check(
        &app,
        OUT,
        Some(&old.cookie),
        Some(&item_edit(&v, "retract")),
        200,
    )
    .await;
    let owner = check(&app, VIEW, Some(&old.cookie), None, 200).await;
    assert_eq!(owner["outbox"]["canResume"], true);
    assert_eq!(owner["outbox"]["reason"], "targetChanged");
    let other = paired_cookie(&old.state, "other");
    for (device, pid, sid) in [(&other, 17, SID), (&old.cookie, 18, SID2)] {
        h.fixture().target.lock().unwrap().peer.view.pid = pid;
        let url = VIEW.replace(SID, sid);
        let v = check(&app, &url, Some(device), None, 200).await;
        assert_eq!(v["outbox"]["canResume"], false);
        check(
            &app,
            OUT,
            Some(device),
            Some(&relay_edit(&v, "wrong", "resume")),
            409,
        )
        .await;
        assert_eq!(
            check(&app, &url, Some(device), None, 200).await["outbox"],
            v["outbox"]
        );
    }
    h.fixture().target.lock().unwrap().peer.view.pid = 17;
    let result = check(
        &app,
        OUT,
        Some(&old.cookie),
        Some(&relay_edit(&owner, "right", "resume")),
        200,
    )
    .await;
    assert!(result["reason"].is_null());
    assert_eq!(h.count(), 0);
    drop(l);
    w.await.unwrap();
}
#[tokio::test]
async fn agy_p4_t18_f2_waiting_owner() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    h.call(POST, Some(&send_from(&v).to_string()), 200).await;
    let v = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&v, "p", "pause")), 200).await;
    let other = paired_cookie(&h.state, "other");
    let v = check(&h.app, VIEW, Some(&other), None, 200).await;
    assert_eq!(v["outbox"]["waiting"], true);
    assert_eq!(v["outbox"]["canResume"], false);
    check(
        &h.app,
        OUT,
        Some(&other),
        Some(&relay_edit(&v, "wrong", "resume")),
        409,
    )
    .await;
    assert_eq!(
        check(&h.app, VIEW, Some(&other), None, 200).await["outbox"],
        v["outbox"]
    );
    let own = h.call(VIEW, None, 200).await;
    let result = h
        .call(OUT, Some(&relay_edit(&own, "right", "resume")), 200)
        .await;
    assert_eq!(result["waiting"], true);
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_p4_t18_f2_foreign_successor() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let old = Harness::new();
    old.enqueue_busy().await;
    old.rt.close();
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    h.complete(0);
    let listener = crate::remote::antigravity_control::runtime::Listener(h.rt.clone());
    let worker = listener.start(old.state.clone()).unwrap();
    let app = router_with_runtime(old.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    h.tick().await;
    let v = check(&app, VIEW, Some(&old.cookie), None, 200).await;
    check(
        &app,
        OUT,
        Some(&old.cookie),
        Some(&item_edit(&v, "retract")),
        200,
    )
    .await;
    let other = paired_cookie(&old.state, "other");
    let next = check(&app, VIEW, Some(&other), None, 200).await;
    let mut b = send_from(&next);
    b["actionId"] = json!("next");
    assert_eq!(
        check(&app, POST, Some(&other), Some(&b.to_string()), 200).await["state"],
        "queued"
    );
    let v = check(&app, VIEW, Some(&other), None, 200).await;
    assert_eq!(v["outbox"]["canResume"], false);
    check(
        &app,
        OUT,
        Some(&other),
        Some(&relay_edit(&v, "wrong", "resume")),
        409,
    )
    .await;
    let own = check(&app, VIEW, Some(&old.cookie), None, 200).await;
    assert_eq!(own["outbox"]["reason"], "targetChanged");
    assert_eq!(own["outbox"]["canResume"], true);
    assert_eq!(own["outbox"]["releaseOnly"], true);
    let released = check(
        &app,
        OUT,
        Some(&old.cookie),
        Some(&relay_edit(&own, "release", "resume")),
        200,
    )
    .await;
    assert!(released["reason"].is_null());
    assert_eq!(released["paused"], true);
    h.tick().await;
    assert_eq!(h.count(), 0);
    let fresh = check(&app, VIEW, Some(&other), None, 200).await;
    assert_eq!(fresh["outbox"]["canResume"], true);
    check(
        &app,
        OUT,
        Some(&other),
        Some(&relay_edit(&fresh, "go", "resume")),
        200,
    )
    .await;
    h.await_count_in(1, &old.state).await;
    drop(listener);
    worker.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t18_f3_enqueue_before_release() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let old = Harness::new();
    old.enqueue_busy().await;
    old.rt.close();
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    h.complete(0);
    let listener = crate::remote::antigravity_control::runtime::Listener(h.rt.clone());
    let worker = listener.start(old.state.clone()).unwrap();
    let app = router_with_runtime(old.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    h.tick().await;
    let other = paired_cookie(&old.state, "other");
    let v = check(&app, VIEW, Some(&other), None, 200).await;
    assert_eq!(v["outbox"]["reason"], "targetChanged");
    let mut b = send_from(&v);
    b["actionId"] = json!("b");
    check(&app, POST, Some(&other), Some(&b.to_string()), 200).await;
    let own = check(&app, VIEW, Some(&old.cookie), None, 200).await;
    let result = check(
        &app,
        OUT,
        Some(&old.cookie),
        Some(&item_edit(&own, "retract")),
        200,
    )
    .await;
    h.tick().await;
    assert_eq!(h.count(), 0);
    assert_eq!(result["paused"], true);
    let next = check(&app, VIEW, Some(&other), None, 200).await;
    check(
        &app,
        OUT,
        Some(&other),
        Some(&relay_edit(&next, "go", "resume")),
        200,
    )
    .await;
    h.await_count_in(1, &old.state).await;
    drop(listener);
    worker.await.unwrap();
}
#[tokio::test]
async fn agy_p4_t18_f3_paused_settles_predecessor() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    h.call(POST, Some(&send_from(&v).to_string()), 200).await;
    let v = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&v, "pause", "pause")), 200)
        .await;
    let other = paired_cookie(&h.state, "other");
    let v = check(&h.app, VIEW, Some(&other), None, 200).await;
    let mut b = send_from(&v);
    b["actionId"] = json!("b");
    check(&h.app, POST, Some(&other), Some(&b.to_string()), 200).await;
    let (l, w) = h.run_listener();
    h.complete(1);
    h.tick().await;
    h.tick().await;
    let next = check(&h.app, VIEW, Some(&other), None, 200).await;
    assert_eq!(h.count(), 1);
    assert_eq!(next["outbox"]["paused"], true);
    assert_eq!(next["outbox"]["canResume"], true);
    check(
        &h.app,
        OUT,
        Some(&other),
        Some(&relay_edit(&next, "go", "resume")),
        200,
    )
    .await;
    h.await_count(2).await;
    h.tick().await;
    assert_eq!(h.count(), 2);
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row("SELECT count(*) FROM agy_consumed", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        )
    });
    drop(l);
    w.await.unwrap();
}
#[tokio::test]
async fn agy_p4_t18_f3_legacy_draft_hold() {
    let h = Harness::new();
    h.enqueue_busy().await;
    h.state.store.with(|c|c.execute("INSERT INTO agy_relay(host,scope,reason) SELECT host,scope,'draftUnavailable' FROM agy_lanes",[]).unwrap());
    let v = h.call(VIEW, None, 200).await;
    let result = h.call(OUT, Some(&item_edit(&v, "retract")), 200).await;
    assert_eq!(result["reason"], "draftUnavailable");
    assert_eq!(h.call(VIEW, None, 200).await["allowed"], json!(["queue"]));
}

#[tokio::test]
async fn agy_p4_t18_f3_claim_contention() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    h.paused_head().await;
    h.idle_proof();
    let (l, w) = h.run_listener();
    h.tick().await;
    let state = h.state.clone();
    *h.fixture().before_claim.lock().unwrap() = Some(Box::new(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            state.store.with(|_| {
                tx.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(12));
            })
        });
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    }));
    let v = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&v, "resume", "resume")), 200)
        .await;
    h.await_count(1).await;
    h.tick().await;
    assert_eq!(h.count(), 1);
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t18_f4_repeated_removal() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for case in ["foreign", "window", "late", "same", "empty", "single"] {
        let h = Harness::new();
        h.enqueue_busy().await;
        let mut second = send_from(&h.call(VIEW, None, 200).await);
        second["actionId"] = json!("second");
        h.call(POST, Some(&second.to_string()), 200).await;
        let other = if matches!(case, "window" | "same" | "empty") {
            h.cookie.clone()
        } else {
            paired_cookie(&h.state, "other")
        };
        let path = if case == "window" {
            let mut view = h.fixture().target.lock().unwrap().clone();
            view.peer.view.pid = 18;
            view.peer.view.born += 1;
            h.fixture().extra_views.lock().unwrap().insert(18, view);
            VIEW.replace(SID, SID2)
        } else {
            VIEW.to_string()
        };
        if !matches!(case, "late" | "empty") {
            let mut b = send_from(&check(&h.app, &path, Some(&other), None, 200).await);
            b["actionId"] = json!("b");
            check(&h.app, POST, Some(&other), Some(&b.to_string()), 200).await;
            if case == "single" {
                let mut c = send_from(&check(&h.app, &path, Some(&other), None, 200).await);
                c["actionId"] = json!("c");
                check(&h.app, POST, Some(&other), Some(&c.to_string()), 200).await;
            }
        }
        h.state.store.with(|c| {
            c.execute("UPDATE agy_outbox SET payload='{}' WHERE action='a1'", [])
                .unwrap()
        });
        h.complete(0);
        let (l, w) = h.run_listener();
        h.tick().await;
        let permit = transport::Permit::take().unwrap();
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["outbox"]["reason"], "draftUnavailable");
        h.call(OUT, Some(&item_edit(&v, "retract")), 200).await;
        if case == "late" {
            let mut b = send_from(&check(&h.app, &path, Some(&other), None, 200).await);
            b["actionId"] = json!("b");
            check(&h.app, POST, Some(&other), Some(&b.to_string()), 200).await;
        }
        let v = h.call(VIEW, None, 200).await;
        h.call(
            OUT,
            Some(&item_edit(&v, "retract").replace("\"edit\"", "\"edit2\"")),
            200,
        )
        .await;
        if case == "single" {
            let v = check(&h.app, &path, Some(&other), None, 200).await;
            check(
                &h.app,
                OUT,
                Some(&other),
                Some(&relay_edit(&v, "go1", "resume")),
                200,
            )
            .await;
            let v = check(&h.app, &path, Some(&other), None, 200).await;
            check(
                &h.app,
                OUT,
                Some(&other),
                Some(&item_edit(&v, "retract")),
                200,
            )
            .await;
        }
        drop(permit);
        if !matches!(case, "same" | "empty") {
            h.tick().await;
            assert_eq!(h.count(), 0);
            let v = check(&h.app, &path, Some(&other), None, 200).await;
            assert_eq!(v["outbox"]["paused"], true);
            check(
                &h.app,
                OUT,
                Some(&other),
                Some(&relay_edit(&v, "go", "resume")),
                200,
            )
            .await;
        }
        if case == "empty" {
            assert!(!h.waiting());
        } else {
            h.await_count(1).await;
        }
        h.state.store.with(|c| {
            assert_eq!(
                c.query_row("SELECT count(*) FROM agy_continuation", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            )
        });
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t18_f4_resume_pins_head() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for case in ["foreign", "same", "ordinary", "predecessor", "idle"] {
        let h = Harness::new();
        if case == "predecessor" {
            *h.fixture().queue.lock().unwrap() = true;
            let mut first = send_from(&h.call(VIEW, None, 200).await);
            first["actionId"] = json!("first");
            h.call(POST, Some(&first.to_string()), 200).await;
        }
        if matches!(case, "idle" | "predecessor") {
            // 前序尚未落到新回合时只暂停入队，不能把旧回合伪造为它的后继。
            h.paused_head().await;
            if case == "idle" {
                h.idle_proof();
            }
        } else {
            h.enqueue_busy().await;
            if case != "ordinary" {
                let v = h.call(VIEW, None, 200).await;
                h.call(OUT, Some(&relay_edit(&v, "pause", "pause")), 200)
                    .await;
            }
        }
        let other = if case == "same" {
            h.cookie.clone()
        } else {
            paired_cookie(&h.state, "other")
        };
        let mut b = send_from(&check(&h.app, VIEW, Some(&other), None, 200).await);
        b["actionId"] = json!("b");
        check(&h.app, POST, Some(&other), Some(&b.to_string()), 200).await;
        let n = u64::from(case == "predecessor");
        let permit = transport::Permit::take().unwrap();
        if case != "idle" {
            h.complete(n);
        }
        let (l, w) = h.run_listener();
        if case == "predecessor" {
            h.tick().await;
            h.tick().await;
        }
        if case != "ordinary" {
            let v = h.call(VIEW, None, 200).await;
            assert_eq!(
                v["outbox"]["canResume"], true,
                "{case} {:?}",
                v["outbox"]["reason"]
            );
            h.call(OUT, Some(&relay_edit(&v, "go", "resume")), 200)
                .await;
        }
        let v = h.call(VIEW, None, 200).await;
        h.call(OUT, Some(&item_edit(&v, "retract")), 200).await;
        if case != "ordinary" {
            let v = check(&h.app, VIEW, Some(&other), None, 200).await;
            assert_eq!(v["outbox"]["paused"], true, "{case}");
            check(
                &h.app,
                OUT,
                Some(&other),
                Some(&relay_edit(&v, "go2", "resume")),
                200,
            )
            .await;
        }
        drop(permit);
        h.await_count(n + 1).await;
        drop(l);
        w.await.unwrap();
    }
}

const APP_SID: &str = "agy:app:100:17:a";
const APP_VIEW: &str =
    "/m/api/v1/antigravity/view?expected_host_id=test-host-stable&session_id=agy:app:100:17:a";
const APP_GET: &str =
    "/m/api/v1/antigravity/receipt?expected_host_id=test-host-stable&session_id=agy:app:100:17:a&action_id=app1";

struct AppHarness {
    drift: Arc<std::sync::Mutex<AppBoard>>,
    state: Arc<RemoteState>,
    rt: Arc<Runtime>,
    app: axum::Router,
    cookie: String,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    busy: Arc<std::sync::Mutex<bool>>,
    pending: Arc<std::sync::Mutex<bool>>,
    supported: Arc<AtomicBool>,
    _dir: tempfile::TempDir,
}

impl AppHarness {
    fn new(with_provider: bool) -> Self {
        use crate::services::antigravity_control::{app::AppTarget, peer::ProcessKey};
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state();
        let busy = Arc::new(std::sync::Mutex::new(false));
        let drift = Arc::new(std::sync::Mutex::new(AppBoard::default()));
        let hidden = drift.clone();
        Arc::get_mut(&mut state).unwrap().board_hidden_ids = Box::new(move || {
            if hidden.lock().unwrap().state() == "hidden" {
                vec![APP_SID.to_owned()]
            } else {
                vec![]
            }
        });
        let card_drift = drift.clone();
        let pending = Arc::new(std::sync::Mutex::new(false));
        let supported = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Arc::get_mut(&mut state).unwrap().host_source =
            Box::new(|| json!({"host":{"hostId":TEST_HOST_ID},"enabledTools":["antigravity"]}));
        Arc::get_mut(&mut state).unwrap().fresh_session_snapshot = Box::new(move |mode| {
            assert_eq!(mode, FreshSessionMode::Forced);
            let change = card_drift.lock().unwrap().state();
            let status = if change == "thinking" {
                "thinking"
            } else {
                "idle"
            };
            let card: crate::session::Session = serde_json::from_value(json!({
                "id": APP_SID,
                "agentType": "antigravity",
                "projectName": "fixture",
                "projectPath": "/project",
                "status": status,
                "statusReason": match change {
                    "error" => Some("stop_error"),
                    "unknown" => None,
                    _ => Some("app_confirmed_idle"),
                },
                "pendingObjectId": (change == "object").then_some("synthetic"),
                "lastMessageSubagentReport": false,
                "flapFromSubagentActivity": false,
                "lastActivityAt": "2026-12-19T01:00:00Z",
                "pid": 17,
                "cpuUsage": 0,
                "activeSubagentCount": usize::from(change == "child"),
                "form": "app",
                "jumpSupported": false,
                "unread": false
            }))
            .unwrap();
            crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                sessions: if change == "second" {
                    let mut other = card.clone();
                    other.id = "agy:app:101:18:a".into();
                    other.pid = 18;
                    vec![card, other]
                } else {
                    vec![card]
                },
                total_count: 1,
                waiting_count: usize::from(status == "waiting"),
            })
        });
        state.store.with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO agent_tools (id,name,process_name,base_dir,enabled) VALUES ('antigravity','fixture','fixture','',1)",
                [],
            )
            .unwrap();
        });
        let cookie = paired_cookie(&state, "p4-app-one");
        let path = dir.path().join("brain/a").join(transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"content\":\"init\"}\n",
        )
        .unwrap();
        let mut rt = Runtime::new();
        if with_provider {
            let target = AppTarget {
                app: ProcessKey {
                    pid: 17,
                    born: 100_000_001,
                },
                service: ProcessKey {
                    pid: 27,
                    born: 100_000_002,
                },
                workspace: [7; 32],
                workspace_uri: "file:///project".into(),
                root_conversation_id: "a".into(),
                project_id: "proj-1".into(),
                host: TEST_HOST_ID.into(),
                device: String::new(),
                pairing: 1,
                listener: rt.epoch,
                settings: 1,
                turn: "turn-1".into(),
                order: 100_000_003,
            };
            rt.app_fixture = Some(crate::remote::antigravity_control::runtime::AppFixture {
                board: drift.clone(),
                after_observe: Default::default(),
                before_reserve: Default::default(),
                original: target.clone(),
                metadata: std::sync::Mutex::new(br#"{"response":{"conversationMetadata":{"rootConversationId":"a","projectId":"proj-1","workspaceUris":["file:///project"]}}}"#.to_vec()),
                calls: calls.clone(),
                target: std::sync::Mutex::new(target),
                busy: busy.clone(),
                pending: pending.clone(),
                supported: supported.clone(),
                delayed: AtomicBool::new(false),
                dir: dir.path().to_path_buf(),
                links: Default::default(),
                before_submit: Default::default(),
            });
        }
        let rt = Arc::new(rt);
        let app = router_with_runtime(state.clone(), Arc::new(|| Ok(vec![])), rt.clone());
        Self {
            drift,
            state,
            rt,
            app,
            cookie,
            calls,
            busy,
            pending,
            supported,
            _dir: dir,
        }
    }

    fn outbox_rows(&self) -> i64 {
        self.state.store.with(|c| {
            c.query_row("SELECT count(*) FROM agy_outbox", [], |r| r.get(0))
                .unwrap()
        })
    }
}

#[tokio::test]
async fn agy_p4_t22_app_rejects_invalid_and_disabled_without_calls() {
    use std::sync::atomic::Ordering;
    let h = AppHarness::new(true);
    let v = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
    assert_eq!(v["form"], "app");
    assert_eq!(v["phase"], "idle");
    assert_eq!(v["allowed"], json!(["send"]));
    assert!(v.get("outbox").is_none());
    let view_id = v["viewId"].as_str().unwrap().to_owned();
    let binding = v["binding"].as_str().unwrap().to_owned();

    // 非空 objectIds 拒绝且零调用
    let r = h
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            POST,
            Some(&h.cookie),
            Some(
                &json!({
                    "expectedHostId": TEST_HOST_ID,
                    "sessionId": APP_SID,
                    "binding": binding,
                    "actionId": "app-obj",
                    "kind": "send",
                    "text": "hi",
                    "objectIds": ["obj-1"]
                })
                .to_string(),
            ),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);

    // queueOnly: true 拒绝且零调用、零 outbox
    let r = h
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            POST,
            Some(&h.cookie),
            Some(
                &json!({
                    "expectedHostId": TEST_HOST_ID,
                    "sessionId": APP_SID,
                    "binding": binding,
                    "actionId": "app-q",
                    "kind": "send",
                    "text": "hi",
                    "objectIds": [],
                    "queueOnly": true
                })
                .to_string(),
            ),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
    assert_eq!(h.outbox_rows(), 0);

    // busy 状态：view 仍保留同代 viewId 但 allowed 为 []，提交被拒绝且零调用
    *h.busy.lock().unwrap() = true;
    let vb = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
    assert_eq!(vb["phase"], "busy");
    assert_eq!(vb["allowed"], json!([]));
    assert_eq!(vb["viewId"].as_str().unwrap(), view_id);
    assert!(vb.get("outbox").is_none());
    let r = h
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            POST,
            Some(&h.cookie),
            Some(
                &json!({
                    "expectedHostId": TEST_HOST_ID,
                    "sessionId": APP_SID,
                    "binding": binding,
                    "actionId": "app-busy",
                    "kind": "send",
                    "text": "hi",
                    "objectIds": []
                })
                .to_string(),
            ),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);

    // stale binding 拒绝且零调用
    *h.busy.lock().unwrap() = false;
    let r = h
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            POST,
            Some(&h.cookie),
            Some(
                &json!({
                    "expectedHostId": TEST_HOST_ID,
                    "sessionId": APP_SID,
                    "binding": "stale-binding",
                    "actionId": "app-stale",
                    "kind": "send",
                    "text": "hi",
                    "objectIds": []
                })
                .to_string(),
            ),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);

    // App 仍拒绝 /antigravity/outbox 和 /session-attachment
    let r = h
        .app
        .clone()
        .oneshot(req_raw(
            "GET",
            &format!(
                "/m/api/v1/antigravity/outbox?expected_host_id={TEST_HOST_ID}&session_id={APP_SID}"
            ),
            Some(&h.cookie),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let r = h
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            &format!("/m/api/v1/session-attachment?expected_host_id={TEST_HOST_ID}&session_id={APP_SID}&agent_type=antigravity&name=a.md"),
            Some(&h.cookie),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(h.outbox_rows(), 0);

    // 关闭 AppPort（无提供者）时只读 403 且零调用
    let off = AppHarness::new(false);
    let r = off
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            POST,
            Some(&off.cookie),
            Some(
                &json!({
                    "expectedHostId": TEST_HOST_ID,
                    "sessionId": APP_SID,
                    "binding": "expired",
                    "actionId": "app-off",
                    "kind": "send",
                    "text": "hi",
                    "objectIds": []
                })
                .to_string(),
            ),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert!(body_string(r).await.contains("antigravity_read_only"));
    assert_eq!(off.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agy_p4_t22_app_send_idempotent_receipt_and_isolation() {
    use std::sync::atomic::Ordering;
    let h = AppHarness::new(true);
    let v = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
    let binding = v["binding"].as_str().unwrap().to_owned();
    let payload = json!({
        "expectedHostId": TEST_HOST_ID,
        "sessionId": APP_SID,
        "binding": binding,
        "actionId": "app1",
        "kind": "send",
        "text": "short reply",
        "objectIds": []
    })
    .to_string();

    // 正常空闲提交恰好调用 1 次 AppPort 并 applied
    let r1 = check(&h.app, POST, Some(&h.cookie), Some(&payload), 200).await;
    assert_eq!(r1["state"], "applied");
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);
    assert_eq!(h.outbox_rows(), 0);

    // 同 actionId 重放幂等零额外调用
    let r2 = check(&h.app, POST, Some(&h.cookie), Some(&payload), 200).await;
    assert_eq!(r2["state"], "applied");
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);

    // GET /antigravity/receipt 可只读核对
    let got = check(&h.app, APP_GET, Some(&h.cookie), None, 200).await;
    assert_eq!(got["state"], "applied");

    // 另一设备不能读取或复用原动作
    let other_cookie = paired_cookie(&h.state, "p4-app-other");
    let r = h
        .app
        .clone()
        .oneshot(req_raw("GET", APP_GET, Some(&other_cookie), None))
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let r = h
        .app
        .clone()
        .oneshot(req_raw("POST", POST, Some(&other_cookie), Some(&payload)))
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);

    // 撤权后拒绝且零调用
    h.state.store.with(|c| {
        crate::remote::pairing::revoke_device(c, "p4-app-one").unwrap();
    });
    let r = h
        .app
        .clone()
        .oneshot(req_raw("POST", POST, Some(&h.cookie), Some(&payload)))
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn agy_p4_t22_app_lost_receipt_reconciles_via_get() {
    use std::sync::atomic::Ordering;
    let h = AppHarness::new(true);
    let v = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
    let binding = v["binding"].as_str().unwrap().to_owned();
    let f = h.rt.app_fixture.as_ref().unwrap();
    f.delayed.store(true, Ordering::SeqCst);
    let payload = json!({
        "expectedHostId": TEST_HOST_ID,
        "sessionId": APP_SID,
        "binding": binding,
        "actionId": "app1",
        "kind": "send",
        "text": "delayed reply",
        "objectIds": []
    })
    .to_string();

    let b = paired_cookie(&h.state, "p4-app-two");
    let bv = check(&h.app, APP_VIEW, Some(&b), None, 200).await;
    let for_b = |view: &Value| {
        let mut body: Value = serde_json::from_str(&payload).unwrap();
        body["binding"] = view["binding"].clone();
        body["actionId"] = json!("app2");
        body.to_string()
    };
    let other = for_b(&bv);
    let get_b = APP_GET.replace("app1", "app2");
    let r1 = check(&h.app, POST, Some(&h.cookie), Some(&payload), 200).await;
    assert_eq!(r1["state"], "unknown");
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);

    check(&h.app, POST, Some(&b), Some(&other), 409).await;
    let held = check(&h.app, APP_VIEW, Some(&b), None, 200).await;
    assert_eq!(held["viewId"], bv["viewId"]);
    assert!(held["binding"].is_null());
    assert_eq!(held["allowed"], json!([]));
    assert_eq!(
        check(&h.app, &get_b, Some(&b), None, 200).await["state"],
        "notSent"
    );
    check(&h.app, &get_b, Some(&h.cookie), None, 404).await;
    // 延迟解除后 GET /antigravity/receipt 核销为 applied，零额外调用
    f.delayed.store(false, Ordering::SeqCst);
    let got = check(&h.app, APP_GET, Some(&h.cookie), None, 200).await;
    assert_eq!(
        check(&h.app, POST, Some(&b), Some(&other), 200).await["state"],
        "notSent"
    );
    assert_eq!(got["state"], "applied");
    let fresh = check(&h.app, APP_VIEW, Some(&b), None, 200).await;
    assert_eq!(fresh["allowed"], json!(["send"]));
    assert_eq!(
        check(&h.app, POST, Some(&b), Some(&for_b(&fresh)), 200).await["state"],
        "notSent"
    );
    assert_eq!(h.outbox_rows(), 0);
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);
}

fn app_race_send(view: &Value) -> String {
    json!({
        "expectedHostId": TEST_HOST_ID, "sessionId": APP_SID,
        "binding": view["binding"], "actionId": "app1", "kind": "send",
        "text": "synthetic race", "objectIds": []
    })
    .to_string()
}

#[tokio::test]
async fn agy_p4_t22_app_card_changes_after_observation() {
    for case in ["child", "second", "hidden", "object", "aba"] {
        let h = AppHarness::new(true);
        let v = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
        let drift = h.drift.clone();
        *h.rt
            .app_fixture
            .as_ref()
            .unwrap()
            .after_observe
            .lock()
            .unwrap() = Some(Box::new(move || {
            let mut card = drift.lock().unwrap();
            if case == "aba" {
                card.set("child");
                card.set("");
            } else {
                card.set(case);
            }
        }));
        let body = app_race_send(&v);
        let result = check(&h.app, POST, Some(&h.cookie), Some(&body), 200).await;
        assert_eq!(
            h.calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{case}"
        );
        assert_eq!(result["state"], "notSent");
        assert_eq!(
            check(&h.app, APP_GET, Some(&h.cookie), None, 200).await["state"],
            "notSent"
        );
    }
}

#[tokio::test]
async fn agy_p4_t22_app_disabled_before_reservation_is_terminal() {
    let h = AppHarness::new(true);
    let v = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
    let store = h.state.store.clone();
    *h.rt
        .app_fixture
        .as_ref()
        .unwrap()
        .before_reserve
        .lock()
        .unwrap() = Some(Box::new(move || {
        store.with(|c| {
            c.execute(
                "UPDATE agent_tools SET enabled=0 WHERE id='antigravity'",
                [],
            )
            .unwrap()
        });
    }));
    let body = app_race_send(&v);
    check(&h.app, POST, Some(&h.cookie), Some(&body), 409).await;
    assert_eq!(
        check(&h.app, APP_GET, Some(&h.cookie), None, 200).await["state"],
        "notSent"
    );
    h.state.store.with(|c| {
        c.execute(
            "UPDATE agent_tools SET enabled=1 WHERE id='antigravity'",
            [],
        )
        .unwrap()
    });
    assert_eq!(
        check(&h.app, POST, Some(&h.cookie), Some(&body), 200).await["state"],
        "notSent"
    );
    assert_eq!(h.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agy_p4_t22_app_ticket_expiry_and_revocation_before_reservation() {
    for revoked in [true, false] {
        let h = AppHarness::new(true);
        let v = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
        let store = h.state.store.clone();
        let rt = h.rt.clone();
        let ticket = v["binding"].as_str().unwrap().to_owned();
        *h.rt
            .app_fixture
            .as_ref()
            .unwrap()
            .before_reserve
            .lock()
            .unwrap() = Some(Box::new(move || {
            if revoked {
                store.with(|c| {
                    crate::remote::pairing::revoke_device(c, "p4-app-one").unwrap();
                });
            } else {
                rt.expire_app_ticket(&ticket);
            }
        }));
        let body = app_race_send(&v);
        check(
            &h.app,
            POST,
            Some(&h.cookie),
            Some(&body),
            if revoked { 403 } else { 409 },
        )
        .await;
        if revoked {
            let count: i64 = h.state.store.with(|c| {
                c.query_row("SELECT count(*) FROM agy_actions", [], |r| r.get(0))
                    .unwrap()
            });
            assert_eq!(count, 0);
        } else {
            assert_eq!(
                check(&h.app, APP_GET, Some(&h.cookie), None, 200).await["state"],
                "notSent"
            );
        }
        assert_eq!(h.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn agy_p4_t22_app_before_submit_barrier_rejects_and_settles_not_sent() {
    use std::sync::atomic::Ordering;
    for case in [
        "revoke", "repair", "close", "busy", "target", "child", "hidden", "second", "thinking",
        "error", "unknown", "object", "pending", "disabled",
    ] {
        let h = AppHarness::new(true);
        let v = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
        let binding = v["binding"].as_str().unwrap().to_owned();
        let store = h.state.store.clone();
        let rt = h.rt.clone();
        let drift = h.drift.clone();
        let busy = h.busy.clone();
        let pending = h.pending.clone();
        *h.rt
            .app_fixture
            .as_ref()
            .unwrap()
            .before_submit
            .lock()
            .unwrap() = Some(Box::new(move || match case {
            "revoke" => {
                store.with(|c| {
                    crate::remote::pairing::revoke_device(c, "p4-app-one").unwrap();
                });
            }
            "repair" => {
                store.with(|c| {
                        c.execute(
                            "UPDATE remote_devices SET first_paired_at=first_paired_at+1 WHERE id='p4-app-one'",
                            [],
                        )
                        .unwrap();
                    });
            }
            "child" | "hidden" | "second" | "thinking" | "error" | "unknown" | "object" => {
                drift.lock().unwrap().set(case)
            }
            "pending" => *pending.lock().unwrap() = true,
            "disabled" => store.with(|c| {
                c.execute(
                    "UPDATE agent_tools SET enabled=0 WHERE id='antigravity'",
                    [],
                )
                .unwrap();
            }),
            "close" => rt.close(),
            "busy" => *busy.lock().unwrap() = true,
            "target" => {
                rt.app_fixture
                    .as_ref()
                    .unwrap()
                    .target
                    .lock()
                    .unwrap()
                    .service
                    .born += 1;
            }
            _ => unreachable!(),
        }));
        let payload = json!({
            "expectedHostId": TEST_HOST_ID,
            "sessionId": APP_SID,
            "binding": binding,
            "actionId": "app1",
            "kind": "send",
            "text": "barrier test",
            "objectIds": []
        })
        .to_string();
        let r = h
            .app
            .clone()
            .oneshot(req_raw("POST", POST, Some(&h.cookie), Some(&payload)))
            .await
            .unwrap();
        // 并发撤权/换代/停服时可能返回 403/409，busy/target 返回 200(notSent) 或 409
        assert!(
            matches!(r.status().as_u16(), 200 | 403 | 409 | 503),
            "{case}: unexpected status {}",
            r.status()
        );
        assert_eq!(h.calls.load(Ordering::SeqCst), 0, "{case}: calls must be 0");
        let phase: String = h.state.store.with(|c| {
            c.query_row(
                "SELECT phase FROM agy_actions WHERE action='app1'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(phase, "notSent", "{case}: action must settle as notSent");
    }
}

#[tokio::test]
async fn agy_p4_t22_app_rejected_actions_are_auditable_via_get() {
    use std::sync::atomic::Ordering;
    let h = AppHarness::new(true);
    let v = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
    let binding = v["binding"].as_str().unwrap().to_owned();

    // busy 409 后 GET 返回 notSent
    *h.busy.lock().unwrap() = true;
    let r = h
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            POST,
            Some(&h.cookie),
            Some(
                &json!({
                    "expectedHostId": TEST_HOST_ID,
                    "sessionId": APP_SID,
                    "binding": binding,
                    "actionId": "rej-busy",
                    "kind": "send",
                    "text": "hi",
                    "objectIds": []
                })
                .to_string(),
            ),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    let got = check(
        &h.app,
        &format!("/m/api/v1/antigravity/receipt?expected_host_id={TEST_HOST_ID}&session_id={APP_SID}&action_id=rej-busy"),
        Some(&h.cookie),
        None,
        200,
    )
    .await;
    assert_eq!(got["state"], "notSent");

    // supported=false 403 后 GET 返回 notSent
    *h.busy.lock().unwrap() = false;
    h.supported.store(false, Ordering::Release);
    let r = h
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            POST,
            Some(&h.cookie),
            Some(
                &json!({
                    "expectedHostId": TEST_HOST_ID,
                    "sessionId": APP_SID,
                    "binding": binding,
                    "actionId": "rej-sup",
                    "kind": "send",
                    "text": "hi",
                    "objectIds": []
                })
                .to_string(),
            ),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let got = check(
        &h.app,
        &format!("/m/api/v1/antigravity/receipt?expected_host_id={TEST_HOST_ID}&session_id={APP_SID}&action_id=rej-sup"),
        Some(&h.cookie),
        None,
        200,
    )
    .await;
    assert_eq!(got["state"], "notSent");
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agy_p4_t22_app_rejects_ambiguous_root_and_workspace_mismatch() {
    use std::sync::atomic::Ordering;
    let h = AppHarness::new(true);
    // workspace_uri 与 card.project_path 不一致 -> view 返回 409
    h.rt.app_fixture
        .as_ref()
        .unwrap()
        .target
        .lock()
        .unwrap()
        .workspace_uri = "file:///different-workspace".into();
    let r = h
        .app
        .clone()
        .oneshot(req_raw("GET", APP_VIEW, Some(&h.cookie), None))
        .await
        .unwrap();
    assert_eq!(r.status(), 409);

    // 恢复 workspace_uri，验证同 root 第二 App 实例被拒为 409
    let mut state = test_state();
    Arc::get_mut(&mut state).unwrap().host_source =
        Box::new(|| json!({"host":{"hostId":TEST_HOST_ID},"enabledTools":["antigravity"]}));
    Arc::get_mut(&mut state).unwrap().fresh_session_snapshot = Box::new(|_| {
        let make = |id: &str, pid: u32| -> crate::session::Session {
            serde_json::from_value(json!({
                "id": id,
                "agentType": "antigravity",
                "projectName": "fixture",
                "projectPath": "/project",
                "status": "idle",
                "lastMessageSubagentReport": false,
                "flapFromSubagentActivity": false,
                "lastActivityAt": "2026-12-19T01:00:00Z",
                "pid": pid,
                "cpuUsage": 0,
                "activeSubagentCount": 0,
                "form": "app",
                "jumpSupported": false,
                "unread": false
            }))
            .unwrap()
        };
        crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
            sessions: vec![make(APP_SID, 17), make("agy:app:101:18:a", 18)],
            total_count: 2,
            waiting_count: 0,
        })
    });
    let cookie = paired_cookie(&state, "p4-app-ambig");
    let app = router_with_runtime(state, Arc::new(|| Ok(vec![])), h.rt.clone());
    let r = app
        .oneshot(req_raw("GET", APP_VIEW, Some(&cookie), None))
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
}

mod pending_tests;
mod uploads;

#[tokio::test]
async fn agy_p4_t21_missing_project_blocks_ticket() {
    let h = AppHarness::new(true);
    h.rt.app_fixture
        .as_ref()
        .unwrap()
        .target
        .lock()
        .unwrap()
        .project_id
        .clear();
    check(&h.app, APP_VIEW, Some(&h.cookie), None, 409).await;
}

#[tokio::test]
async fn agy_p4_t21_metadata_drift_blocks_acceptance() {
    let h = AppHarness::new(true);
    let v = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
    let rt = h.rt.clone();
    *h.rt
        .app_fixture
        .as_ref()
        .unwrap()
        .before_submit
        .lock()
        .unwrap() = Some(Box::new(move || {
        rt.app_fixture
            .as_ref()
            .unwrap()
            .metadata
            .lock()
            .unwrap()
            .clear();
    }));
    let payload = json!({"expectedHostId":TEST_HOST_ID,"sessionId":APP_SID,"binding":v["binding"],
        "actionId":"app1","kind":"send","text":"hi","objectIds":[]})
    .to_string();
    let r = check(&h.app, POST, Some(&h.cookie), Some(&payload), 200).await;
    assert_eq!(h.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(r["state"], "notSent");
}

#[tokio::test]
async fn agy_p4_t21_verify_metadata_nested_fields() {
    let h = AppHarness::new(true);
    let f = h.rt.app_fixture.as_ref().unwrap();
    let valid = String::from_utf8(f.metadata.lock().unwrap().clone()).unwrap();
    for invalid in [
        valid.replace("proj-1", "wrong"),
        valid.replace("proj-1", ""),
        valid.replace(r#""projectId":"proj-1","#, ""),
        valid.replace(r#""a""#, r#""b""#),
        valid.replace("file:///project", "file:///other"),
        valid.replace("file:///project", r#"file:///project","file:///other"#),
        valid.replace(r#""projectId""#, r#""projectId":"wrong","projectId""#),
        valid.replace("response", "body"),
        format!(r#"{{"body":{valid}}}"#),
        r#"{"rootConversationId":"a"}"#.to_string(),
        r#"{"title":"same title","officialUrl":"https://antigravity.google.com/r/x","source":"cli_history"}"#.to_string(),
        valid.replace(r#""proj-1""#, r#"["proj-1","proj-2"]"#),
        valid.replace("response", "cliHistory"),
        r#"[[["a","proj-1",["file:///project"]]]]"#.to_string(),
        format!("{valid}{}", " ".repeat(524288)),
    ] {
        *f.metadata.lock().unwrap() = invalid.into_bytes();
        check(&h.app, APP_VIEW, Some(&h.cookie), None, 409).await;
    }
    *f.metadata.lock().unwrap() = valid.into_bytes();
    for case in [
        "host",
        "service",
        "app",
        "workspace",
        "project",
        "order",
        "turn",
        "same-turn",
    ] {
        {
            let mut t = f.target.lock().unwrap();
            *t = f.original.clone();
            match case {
                "host" => t.host = "different-host".into(),
                "service" => t.service.born += 1,
                "app" => t.app.born += 1,
                "workspace" => t.workspace = [8; 32],
                "order" => t.order = 0,
                "turn" => {
                    t.order += 1;
                    t.turn.clear();
                }
                "same-turn" => t.order += 1,
                _ => t.project_id = "wrong".into(),
            }
        }
        check(&h.app, APP_VIEW, Some(&h.cookie), None, 409).await;
    }
}

#[tokio::test]
async fn agy_p4_t21_metadata_drift_blocks_consumption_and_readback() {
    use std::sync::atomic::Ordering;
    for submitted in [false, true] {
        let h = AppHarness::new(true);
        let f = h.rt.app_fixture.as_ref().unwrap();
        let v = check(&h.app, APP_VIEW, Some(&h.cookie), None, 200).await;
        let payload =
            json!({"expectedHostId":TEST_HOST_ID,"sessionId":APP_SID,"binding":v["binding"],
            "actionId":"app1","kind":"send","text":"hi","objectIds":[]})
            .to_string();
        if submitted {
            f.delayed.store(true, Ordering::SeqCst);
            let r = check(&h.app, POST, Some(&h.cookie), Some(&payload), 200).await;
            assert_eq!(r["state"], "unknown");
            f.delayed.store(false, Ordering::SeqCst);
        }
        let raw = std::mem::take(&mut *f.metadata.lock().unwrap());
        if submitted {
            let got = check(&h.app, APP_GET, Some(&h.cookie), None, 200).await;
            assert_eq!(got["state"], "unknown");
            *f.metadata.lock().unwrap() = raw;
            let got = check(&h.app, APP_GET, Some(&h.cookie), None, 200).await;
            assert_eq!(got["state"], "applied");
        } else {
            check(&h.app, POST, Some(&h.cookie), Some(&payload), 409).await;
        }
        assert_eq!(h.calls.load(Ordering::SeqCst), usize::from(submitted));
    }
}

mod turn_tests;

#[tokio::test]
async fn agy_r5_t09_real_post_route_single_effect_idempotent_and_receipt() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let view = h.call(VIEW, None, 200).await;
    assert_eq!(view["allowed"], json!(["send"]));
    let body = json!({
        "expectedHostId": TEST_HOST_ID,
        "sessionId": SID,
        "binding": view["binding"],
        "actionId": "r5-a1",
        "kind": "send",
        "text": "r5 ping",
        "objectIds": []
    })
    .to_string();
    let first = h.call(POST, Some(&body), 200).await;
    assert!(matches!(
        first["state"].as_str(),
        Some("applied") | Some("checking") | Some("observed")
    ));
    // 重复相同动作 ID：返回原回执，不重复执行。
    let second = h.call(POST, Some(&body), 200).await;
    assert_eq!(second, first);
    assert_eq!(h.count(), 1, "same action id must execute once");
    let receipt_uri = GET.replace("action_id=a1", "action_id=r5-a1");
    let receipt = check(&h.app, &receipt_uri, Some(&h.cookie), None, 200).await;
    assert_eq!(receipt["actionId"], "r5-a1");
    assert_eq!(receipt["state"], first["state"]);
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_r5_t09_rapid_double_click_same_action_not_duplicated() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let view = h.call(VIEW, None, 200).await;
    let body = json!({
        "expectedHostId": TEST_HOST_ID,
        "sessionId": SID,
        "binding": view["binding"],
        "actionId": "r5-a2",
        "kind": "send",
        "text": "double click",
        "objectIds": []
    })
    .to_string();
    let app1 = h.app.clone();
    let app2 = h.app.clone();
    let cookie1 = h.cookie.clone();
    let cookie2 = h.cookie.clone();
    let b1 = body.clone();
    let b2 = body.clone();
    let (r1, r2) = tokio::join!(
        async move { check(&app1, POST, Some(&cookie1), Some(&b1), 200).await },
        async move { check(&app2, POST, Some(&cookie2), Some(&b2), 200).await }
    );
    // 并发双击可能分别看到登记时 checking 与快速结算后的 applied，
    // 但必须属于同一动作且效果只执行一次。
    for r in [&r1, &r2] {
        assert_eq!(r["actionId"], "r5-a2");
        assert!(matches!(
            r["state"].as_str(),
            Some("checking") | Some("applied") | Some("observed")
        ));
    }
    assert_eq!(
        h.count(),
        1,
        "rapid duplicate clicks must not duplicate delivery"
    );
}

#[tokio::test]
async fn agy_r5_t09_window_switch_or_service_generation_change_before_start_rejected() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for case in ["switch_session", "service_generation"] {
        let h = Harness::new();
        let view = h.call(VIEW, None, 200).await;
        let body = json!({
            "expectedHostId": TEST_HOST_ID,
            "sessionId": SID,
            "binding": view["binding"],
            "actionId": "r5-a3",
            "kind": "send",
            "text": "target changed",
            "objectIds": []
        })
        .to_string();
        if case == "switch_session" {
            *h.current_sid.lock().unwrap() = SID2.to_owned();
        } else {
            h.fixture().target.lock().unwrap().peer.service.born += 1;
        }
        check(&h.app, POST, Some(&h.cookie), Some(&body), 409).await;
        assert_eq!(h.count(), 0, "target change before start must not dispatch");
    }
}

#[tokio::test]
async fn agy_r5_t09_revoked_device_keeps_empty_403_and_zero_effect() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let view = h.call(VIEW, None, 200).await;
    let body = json!({
        "expectedHostId": TEST_HOST_ID,
        "sessionId": SID,
        "binding": view["binding"],
        "actionId": "r5-a4",
        "kind": "send",
        "text": "revoked",
        "objectIds": []
    })
    .to_string();
    h.state
        .store
        .with(|c| crate::remote::pairing::revoke_device(c, "p4-one").unwrap());
    check(&h.app, POST, Some(&h.cookie), Some(&body), 403).await;
    assert_eq!(h.count(), 0);
}

mod t12;

#[cfg(all(
    debug_assertions,
    feature = "agy-r6-windows-flow",
    any(windows, target_os = "macos")
))]
mod windows_flow;

#[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
#[tokio::test]
async fn agy_r6_trace14f1_view_outcome() {
    // 日志记录器在独立测试进程中注册，避免覆盖其他测试的日志出口。
    const CHILD: &str = "TUVIS_TRACE14F1_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .env(CHILD, "1")
            .args([
                "agy_r6_trace14f1_view_outcome",
                "--test-threads=1",
                "--nocapture",
            ])
            .status()
            .unwrap();
        assert!(result.success());
        return;
    }
    use crate::r6_harness::{trace_capture_start, trace_events};
    trace_capture_start();
    let h = Harness::new();
    let ready = h.call(VIEW, None, 200).await;
    assert_eq!(ready["sendState"], "ready");
    *h.busy.lock().unwrap() = true;
    let busy = h.call(VIEW, None, 200).await;
    assert_eq!(busy["operationStatus"]["send"]["reasonCode"], "window_busy");
    h.degraded.store(true, Ordering::Release);
    h.call(VIEW, None, 503).await;
    let events = trace_events();
    let exits: Vec<_> = events
        .iter()
        .filter(|e| e["node"] == "B3.04" && e["event"] == "end")
        .collect();
    assert_eq!(exits.len(), 3);
    assert_eq!(exits[0]["outcome"], "ok");
    assert_eq!(exits[2]["reason"], "unavailable");
    assert_eq!(exits[1]["outcome"], "blocked");
    assert_eq!(exits[1]["reason"], "window_busy");
    assert_eq!(h.count(), 0);
}
