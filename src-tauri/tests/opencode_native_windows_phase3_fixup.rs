#![cfg(target_os = "windows")]

use axum::http::StatusCode;
use http_body_util::BodyExt as _;
use multi_agents_manager_lib::inject::engine::RealInjector;
use multi_agents_manager_lib::remote::pairing::{persist_device, DeviceStore, NewDevice};
use multi_agents_manager_lib::remote::server::{router, CreateTaskHub, RemoteState, SseRegistry};
use multi_agents_manager_lib::services::opencode_native::{DiscoveryInput, NativeHub};
use multi_agents_manager_lib::session::SessionsResponse;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tower::ServiceExt as _;

#[path = "support/opencode_http.rs"]
mod opencode_http;

fn fixture() -> axum::Router {
    let store = DeviceStore::memory();
    store.with(|conn| {
        for id in ["device-a", "device-b"] {
            persist_device(conn, &NewDevice {
                id: id.into(), name: id.into(), ua: "fixture".into(),
                origin_ip: format!("127.0.0.1#{id}"), via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            }).unwrap();
        }
        for (id, state) in [("settled-action", "settled"), ("unknown-action", "unconfirmed")] {
            conn.execute("INSERT INTO opencode_native_actions (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms, directory, operation, payload_sha256, state, created_at, updated_at) VALUES (?1, 'device-a', 'same-session', 'service', 42, 100, 'directory', 'decide', 'hash', ?2, 0, 0)", [id, state]).unwrap();
        }
    });
    let hub = NativeHub::with_sources(
        store.clone(),
        DiscoveryInput {
            home: Default::default(),
            state_file: Default::default(),
        },
        Arc::new(|_| None),
        None,
        None,
    );
    let sessions = || SessionsResponse {
        sessions: vec![],
        total_count: 0,
        waiting_count: 0,
    };
    let state = Arc::new(RemoteState {
        confirm_source: Box::new(|_, _, _| Err("测试未配置严格确认源".into())),

        dsh_control: multi_agents_manager_lib::services::dsh_control::disabled_arc(),
        dsh_auto_adapt_source: Arc::new(|| true),
        dsh_console_mount: None,
        dsh_console_upstream_source: None,
        ui_config_source: Box::new(|| None),
        subagent_source: Default::default(),
        subagent_message_source: Default::default(),
        capability_table: multi_agents_manager_lib::inject::capability::new_table(),
        session_source: Box::new(sessions),
        board_snapshot_source: None,
        fresh_session_snapshot: {
            Box::new(
                move |_| multi_agents_manager_lib::adapter::scan_bus::FreshSnapshot {
                    data: sessions(),
                    window_creations: Default::default(),
                    version: 1,
                    epoch: 1,
                    degraded: false,
                    scanned_at: std::time::Instant::now(),
                    relay_observations: Vec::new(),
                },
            )
        },
        pairing_counter: Box::new(Vec::new),
        board_hidden_ids: Box::new(Vec::new),
        board_hidden_hide: Arc::new(|_| 0),
        board_hidden_unhide: Arc::new(|_| 0),
        unread_mark_read: Arc::new(|_, _, _| ()),
        session_close: Arc::new(|_| Ok(())),
        store,
        host_source: Box::new(|| serde_json::json!({})),
        message_source: Box::new(|_, _, _| Err("fixture".into())),
        path_source: Box::new(|_, _, _| (Vec::new(), false)),
        watcher_tx: tokio::sync::broadcast::channel(64).0,
        sse_registry: Arc::new(SseRegistry::default()),
        max_devices_source: Box::new(|| 3),
        pin_limiter: Mutex::new(multi_agents_manager_lib::remote::pin::PinRateLimiter::new()),
        global_pin_limiter: Mutex::new(
            multi_agents_manager_lib::remote::pin::PinRateLimiter::global(),
        ),
        pin_source: Box::new(|| Some("1234".into())),
        now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
        via_hosts_source: Box::new(|| None),
        rate_bucket_channels_source: Box::new(Vec::new),
        home_source: Box::new(|| None),
        injector: Arc::new(RealInjector),
        resume_spawner: Arc::new(|_: &multi_agents_manager_lib::inject::resume::SpawnSpec| Ok(())),
        create_hub: Arc::new(CreateTaskHub::stub()),
        archive_source: Box::new(Vec::new),
        archive_delete: Arc::new(|_| 0),
        confirm_probe: Arc::new(|_, _, _| true),
        dialog_probe: Arc::new(|_, _| None),
        screen_probe: Arc::new(|_, _| None),
        codex_control: multi_agents_manager_lib::remote::codex_ipc::CodexControlHub::disabled_arc(),
        desktop_language: Default::default(),
        opencode_native: Arc::new(hub),
    });
    router(state)
}

async fn call(app: &axum::Router, method: &str, uri: &str, device: &str) -> (StatusCode, Value) {
    let cookie = format!("mam_device={device}");
    let response = app
        .clone()
        .oneshot(opencode_http::req(method, uri, Some(&cookie), None))
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    println!("{method} {uri} {device}: {status} {body}");
    (status, body)
}

#[tokio::test]
async fn action_list_only_returns_owners_rows() {
    let app = fixture();
    let uri = "/m/api/v1/opencode/actions?sessionId=same-session";
    let (status, body) = call(&app, "GET", uri, "device-a").await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(body["error"], "OC_PLATFORM_UNVERIFIED");
    assert!(body
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row.to_string().contains("unknown-action")));
    let (status, body) = call(&app, "GET", uri, "device-b").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn verify_and_confirm_unknown_are_available_only_to_owner() {
    let app = fixture();
    for (id, suffix) in [
        ("settled-action", "verify"),
        ("unknown-action", "confirm-unknown"),
    ] {
        let uri = format!("/m/api/v1/opencode/actions/{id}/{suffix}");
        let (status, body) = call(&app, "POST", &uri, "device-a").await;
        // 受控状态错误也证明 Windows 平台硬闸已移除。
        assert_ne!(body["error"], "OC_PLATFORM_UNVERIFIED");
        assert!(
            status == StatusCode::OK
                || status == StatusCode::CONFLICT
                || status == StatusCode::SERVICE_UNAVAILABLE,
            "{status}: {body}"
        );
        let (foreign_status, foreign) = call(&app, "POST", &uri, "device-b").await;
        let missing_uri = format!("/m/api/v1/opencode/actions/missing-action/{suffix}");
        let (missing_status, missing) = call(&app, "POST", &missing_uri, "device-a").await;
        assert_eq!(foreign_status, StatusCode::NOT_FOUND);
        assert_eq!(missing_status, StatusCode::NOT_FOUND);
        assert_eq!(foreign["error"], "OC_ACTION_NOT_FOUND");
        assert_eq!(missing["error"], "OC_ACTION_NOT_FOUND");
    }
}
