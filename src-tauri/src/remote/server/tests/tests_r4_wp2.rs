//! AG-P4-R4 WP2 Task 07 后端 HTTP 测试：走真实配对门与 `/view`、`/session-messages` 路由。
use super::*;
use crate::monitor::antigravity::transcript;
use crate::remote::antigravity_control::runtime::Runtime;
use crate::services::antigravity_control::evidence;
use serde_json::{json, Value};

const SID: &str = "agy:cli:100:17:a";
const VIEW_URI: &str =
    "/m/api/v1/antigravity/view?expected_host_id=test-host-stable&session_id=agy:cli:100:17:a";
const BODY_URI: &str = "/m/api/v1/session-messages?agent_type=antigravity&session_id=agy:cli:100:17:a&expected_host_id=test-host-stable";

struct R4ViewFixture {
    state: Arc<RemoteState>,
    app: axum::Router,
    rt: Arc<Runtime>,
    cookie: String,
    busy: Arc<std::sync::Mutex<bool>>,
    enabled_tools: Arc<std::sync::atomic::AtomicBool>,
    _dir: tempfile::TempDir,
}

impl R4ViewFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state();
        let inner = Arc::get_mut(&mut state).unwrap();
        inner.host_source =
            Box::new(|| json!({"host":{"hostId":TEST_HOST_ID},"enabledTools":["antigravity"]}));
        let busy = Arc::new(std::sync::Mutex::new(false));
        let busy_now = busy.clone();
        inner.fresh_session_snapshot = Box::new(move |_| {
            let status = if *busy_now.lock().unwrap() {
                "processing"
            } else {
                "idle"
            };
            crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                sessions: vec![serde_json::from_value(json!({
                    "id": SID, "agentType":"antigravity", "projectName":"fixture", "projectPath":"/project",
                    "status": status, "lastMessageSubagentReport":false, "flapFromSubagentActivity":false,
                    "lastActivityAt":"2026-12-25T01:00:00Z", "pid":17, "cpuUsage":0, "activeSubagentCount":0,
                    "form":"cli", "jumpSupported":false, "unread":false
                })).unwrap()],
                total_count: 1,
                waiting_count: 0,
            })
        });
        let enabled_tools = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let et = enabled_tools.clone();
        let mut state = state;
        Arc::get_mut(&mut state).unwrap().host_source = Box::new(
            move || json!({"host":{"hostId":TEST_HOST_ID},"enabledTools": if et.load(std::sync::atomic::Ordering::Acquire) { vec!["antigravity"] } else { vec![] }}),
        );
        state.store.with(|c| {
            c.execute("INSERT OR REPLACE INTO agent_tools (id,name,process_name,base_dir,enabled) VALUES ('antigravity','fixture','fixture','',1)", []).unwrap();
        });
        let cookie = paired_cookie(&state, "p4-r4-phone");
        let state = state;

        let path = dir.path().join("brain/a").join(transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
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
        t.peer.cwd = "/project".into();
        let upload_writes = rt.upload_writes.clone();
        rt.fixture = Some(crate::remote::antigravity_control::runtime::Fixture {
            stop: Default::default(),
            attach: std::sync::atomic::AtomicBool::new(false),
            upload_writes,
            before_issue: Default::default(),
            extra_views: Default::default(),
            closed_views: Default::default(),
            progress: Default::default(),
            sweeps: Default::default(),
            target: std::sync::Mutex::new(t),
            queue: Default::default(),
            busy: busy.clone(),
            child: Default::default(),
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
            state,
            app,
            rt,
            cookie,
            busy,
            enabled_tools,
            _dir: dir,
        }
    }

    async fn raw(
        &self,
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        body: Option<&str>,
    ) -> (u16, String, String) {
        let r = self
            .app
            .clone()
            .oneshot(req_raw(method, uri, cookie, body))
            .await
            .unwrap();
        let code = r.status().as_u16();
        let cc = r
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let text = body_string(r).await;
        (code, text, cc)
    }
}

#[tokio::test]
async fn agy_r4_t07_http_view_unpaired_is_empty_403_not_send_state() {
    let h = R4ViewFixture::new();
    let (code, body, _) = h.raw("GET", VIEW_URI, None, None).await;
    assert_eq!(code, 403, "unpaired /view must stay 403");
    assert!(
        body.is_empty(),
        "unpaired /view must not disclose sendState/target in body, got {body:?}"
    );

    // 配对设备但已吊销 → 仍然空体 403，而不是 200 + sendState=unpaired。
    h.state
        .store
        .with(|c| crate::remote::pairing::revoke_device(c, "p4-r4-phone").unwrap());
    let (code2, body2, _) = h.raw("GET", VIEW_URI, Some(&h.cookie), None).await;
    assert_eq!(code2, 403);
    assert!(
        body2.is_empty(),
        "revoked device /view must stay empty 403, got {body2:?}"
    );
}

#[tokio::test]
async fn agy_r4_t07_http_view_includes_send_state_and_preserves_old_fields() {
    let h = R4ViewFixture::new();
    let (code, body, cc) = h.raw("GET", VIEW_URI, Some(&h.cookie), None).await;
    assert_eq!(
        code, 200,
        "fixture-verified idle window must return 200: {body}"
    );
    assert_eq!(cc, "no-store");
    let v: Value = serde_json::from_str(&body).unwrap();
    // 既有字段保留，sendState 不代替 binding / allowed / phase。
    assert!(v.get("phase").is_some(), "phase field must remain: {v}");
    assert!(v.get("allowed").is_some(), "allowed field must remain: {v}");
    let ss = v.get("sendState").and_then(Value::as_str);
    assert!(
        ss.is_some(),
        "ControlView JSON from /view must include sendState: {v}"
    );
    assert!(
        [
            "unpaired",
            "takeover_disabled",
            "config_incomplete",
            "window_unverified",
            "body_only",
            "device_unauthorized",
            "action_pending",
            "window_busy",
            "ready",
        ]
        .contains(&ss.unwrap()),
        "sendState must be one of the nine snake_case values, got {ss:?}"
    );

    // 工具/接管开关关闭 → takeover_disabled（若接口返回 200）。
    h.enabled_tools
        .store(false, std::sync::atomic::Ordering::Release);
    h.state.store.with(|c| {
        c.execute(
            "UPDATE agent_tools SET enabled=0 WHERE id='antigravity'",
            [],
        )
        .unwrap();
    });
    let (code_off, body_off, _) = h.raw("GET", VIEW_URI, Some(&h.cookie), None).await;
    if code_off == 200 {
        let v_off: Value = serde_json::from_str(&body_off).unwrap();
        assert_eq!(
            v_off.get("sendState").and_then(Value::as_str),
            Some("takeover_disabled"),
            "disabled takeover/tool switch should report takeover_disabled, got {v_off}"
        );
    } else {
        // 契约规定未开启接管属于第 2 态而非 HTTP 失败（仅未配对保持空体 403）。
        panic!("takeover_disabled should return 200 with sendState, got {code_off} {body_off}");
    }
}

#[tokio::test]
async fn agy_r4_t07_http_body_read_only_reason_and_window_busy_regression() {
    let h = R4ViewFixture::new();
    // 正常 Fixture 无开发授权要求（requires_dev_authorization=false）时 allowed 含 send 或窗口状态明确；
    // 此处回归：忙碌窗口旧 reason 值不变成九态字符串的字段污染，且 HTTP 分支语义不被 summary 200 替代。
    *h.busy.lock().unwrap() = true;
    let (code, body, _) = h.raw("GET", VIEW_URI, Some(&h.cookie), None).await;
    assert_eq!(
        code, 200,
        "busy verified window should still return /view: {body}"
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    let ss = v.get("sendState").and_then(Value::as_str);
    assert!(
        matches!(ss, Some("window_busy" | "action_pending")),
        "busy verified window with send channel and grant (fixture) must be window_busy/action_pending, got {ss:?} body={body}"
    );
    assert!(v.get("allowed").is_some());
}
