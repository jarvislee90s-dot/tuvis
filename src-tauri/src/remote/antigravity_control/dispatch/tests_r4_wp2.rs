//! AG-P4-R4 WP2 Task 07 后端测试：九态 `classify_send` 与优先级冲突。
use super::*;
use crate::remote::antigravity_control::wire::ControlView;
use serde_json::Value;

/// 全绿事实基线（snake_case JSON，由 `SendFacts: Deserialize` 反序列化）。
fn full_send_facts_json() -> Value {
    serde_json::json!({
        "paired": true,
        "takeover_enabled": true,
        "tool_enabled": true,
        "config_complete": true,
        "window_verified": true,
        "body_readable": true,
        "send_channel_available": true,
        "build_allows_send": true,
        "form": "cli",
        "device_authorized": true,
        "dev_test_enabled": true,
        "action_pending": false,
        "window_busy": false
    })
}

fn facts_with(overrides: Value) -> SendFacts {
    let mut base = full_send_facts_json();
    for (k, v) in overrides.as_object().expect("object overrides") {
        base[k] = v.clone();
    }
    serde_json::from_value::<SendFacts>(base)
        .expect("SendFacts must deserialize from snake_case fields")
}

fn send_state_str(s: SendState) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("SendState must serialize to snake_case string"))
}

#[test]
fn agy_r4_t07_classify_send_covers_all_nine_states() {
    let cases = [
        (serde_json::json!({"paired": false}), "unpaired"),
        (
            serde_json::json!({"takeover_enabled": false}),
            "takeover_disabled",
        ),
        (
            serde_json::json!({"tool_enabled": false}),
            "takeover_disabled",
        ),
        (
            serde_json::json!({"config_complete": false}),
            "config_incomplete",
        ),
        (
            serde_json::json!({"window_verified": false}),
            "window_unverified",
        ),
        (
            serde_json::json!({"send_channel_available": false}),
            "body_only",
        ),
        (serde_json::json!({"build_allows_send": false}), "body_only"),
        (serde_json::json!({"form": "app"}), "body_only"),
        (
            serde_json::json!({"device_authorized": false}),
            "device_unauthorized",
        ),
        (
            serde_json::json!({"dev_test_enabled": false}),
            "device_unauthorized",
        ),
        (
            serde_json::json!({"action_pending": true}),
            "action_pending",
        ),
        (serde_json::json!({"window_busy": true}), "window_busy"),
        (serde_json::json!({}), "ready"),
    ];
    for (overrides, expected) in cases {
        let s = classify_send(&facts_with(overrides.clone()));
        assert_eq!(
            send_state_str(s),
            expected,
            "expected {expected} for facts overrides {overrides}"
        );
    }
}

#[test]
fn agy_r4_t07_classify_send_priority_conflicts() {
    // 1 unpaired beats every other flag.
    for (k, v) in [
        ("takeover_enabled", serde_json::json!(false)),
        ("config_complete", serde_json::json!(false)),
        ("window_verified", serde_json::json!(false)),
        ("device_authorized", serde_json::json!(false)),
        ("action_pending", serde_json::json!(true)),
        ("window_busy", serde_json::json!(true)),
    ] {
        let mut m = serde_json::Map::new();
        m.insert("paired".into(), serde_json::json!(false));
        m.insert(k.into(), v);
        assert_eq!(
            send_state_str(classify_send(&facts_with(Value::Object(m)))),
            "unpaired"
        );
    }

    // 2 takeover_disabled > config_incomplete / body_only / device_unauthorized / pending / busy
    let s = classify_send(&facts_with(serde_json::json!({
        "takeover_enabled": false, "config_complete": false, "send_channel_available": false,
        "device_authorized": false, "action_pending": true, "window_busy": true
    })));
    assert_eq!(send_state_str(s), "takeover_disabled");

    // 3 config_incomplete > window_unverified / body_only / device_unauthorized / pending
    let s = classify_send(&facts_with(serde_json::json!({
        "config_complete": false, "window_verified": false, "send_channel_available": false,
        "device_authorized": false, "action_pending": true, "window_busy": true
    })));
    assert_eq!(send_state_str(s), "config_incomplete");

    // 4 window_unverified > body_only even when body is readable (有正文不抵消身份失败)
    let s = classify_send(&facts_with(serde_json::json!({
        "window_verified": false, "body_readable": true, "send_channel_available": false,
        "device_authorized": false, "action_pending": true, "window_busy": true
    })));
    assert_eq!(send_state_str(s), "window_unverified");

    // 5 body_only > device_unauthorized (App、发布构建或无通道形态下绝不提示给设备授权即可解锁)
    for extra in [
        serde_json::json!({"form": "app"}),
        serde_json::json!({"build_allows_send": false}),
        serde_json::json!({"send_channel_available": false}),
    ] {
        let mut m: serde_json::Map<String, Value> = serde_json::from_value(extra).unwrap();
        m.insert("device_authorized".into(), serde_json::json!(false));
        m.insert("dev_test_enabled".into(), serde_json::json!(false));
        m.insert("action_pending".into(), serde_json::json!(true));
        m.insert("window_busy".into(), serde_json::json!(true));
        assert_eq!(
            send_state_str(classify_send(&facts_with(Value::Object(m)))),
            "body_only"
        );
    }

    // 开发通道存在但未授权 → device_unauthorized 而非 body_only，且优先于 action_pending / window_busy。
    let s = classify_send(&facts_with(serde_json::json!({
        "send_channel_available": true, "build_allows_send": true, "device_authorized": false,
        "action_pending": true, "window_busy": true
    })));
    assert_eq!(send_state_str(s), "device_unauthorized");

    // 7 action_pending > 8 window_busy (保留正确的核对入口)
    let s = classify_send(&facts_with(serde_json::json!({
        "action_pending": true, "window_busy": true
    })));
    assert_eq!(send_state_str(s), "action_pending");
}

#[test]
fn agy_r4_t07_control_view_send_state_serde_snake_case_and_optional_omission() {
    // 未设置时旧客户端兼容：字段可省略或为 null，绝不能是非空字符串。
    let unset = ControlView::readonly("host", "agy:cli:100:17:a", ProcessForm::Cli);
    let unset_json = serde_json::to_value(&unset).unwrap();
    if let Some(v) = unset_json.get("sendState") {
        assert!(v.is_null(), "unset send_state must be null or omitted: {v}");
    }
    assert_eq!(
        unset_json["reason"],
        serde_json::json!("antigravity_read_only")
    );
    assert_eq!(unset_json["allowed"], serde_json::json!([]));

    for name in [
        "unpaired",
        "takeover_disabled",
        "config_incomplete",
        "window_unverified",
        "body_only",
        "device_unauthorized",
        "action_pending",
        "window_busy",
        "ready",
    ] {
        let mut v = ControlView::readonly("host", "agy:cli:100:17:a", ProcessForm::Cli);
        v.send_state = Some(
            serde_json::from_value::<SendState>(serde_json::json!(name))
                .unwrap_or_else(|e| panic!("SendState must deserialize snake_case {name:?}: {e}")),
        );
        let raw = serde_json::to_value(&v).unwrap();
        assert_eq!(
            raw["sendState"],
            serde_json::json!(name),
            "field name must be sendState and enum value snake_case"
        );
        assert_eq!(raw["reason"], serde_json::json!("antigravity_read_only"));
        assert_eq!(raw["phase"], serde_json::json!("unknown"));
    }
}

#[test]
fn agy_r6_t11_read_no_wait_treats_sqlite_busy_as_transient() {
    use crate::database::{
        connection::configure_managed_connection, dao::antigravity_control as ledger, schema,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("read-busy.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    configure_managed_connection(&conn).unwrap();
    schema::init(&conn).unwrap();
    crate::database::migration::migrate(&conn).unwrap();
    ledger::init_control(&conn).unwrap();
    let auth = ReadAuth {
        actor: "device",
        host: "host",
        sid: "agy:cli:100:17:a",
        action: "a11",
        paired: 1,
        cookie: "mam_device=test",
        digest: "digest",
        token_digest: "token",
        global: false,
        board_hidden: false,
    };
    let external = rusqlite::Connection::open(&path).unwrap();
    external.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert!(
        matches!(read_no_wait(&conn, &auth, None), StoreRead::Busy),
        "read-side SQLite busy must be reported as retryable Busy"
    );
    external.execute_batch("COMMIT").unwrap();
    assert!(
        matches!(
            read_no_wait(&conn, &auth, None),
            StoreRead::Rejected(StatusCode::FORBIDDEN)
        ),
        "after lock release the same read reaches the explicit device rejection"
    );
}

#[test]
fn agy_r6_t11_derived_takeover_requires_matching_config_epoch() {
    use crate::services::antigravity_cli_setup as setup;
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    crate::database::schema::init(&conn).unwrap();
    let epoch = crate::services::antigravity_control::config::control_epoch();
    let fresh = DerivedTakeover {
        enabled: true,
        epoch,
        facts: None,
        light: None,
    };
    let stale = DerivedTakeover {
        enabled: true,
        epoch: epoch.wrapping_sub(1),
        facts: None,
        light: None,
    };
    assert!(takeover_enabled_with(&conn, Some(&fresh)));
    assert!(!takeover_enabled_with(&conn, Some(&stale)));
    assert!(!takeover_enabled_with(
        &conn,
        Some(&DerivedTakeover {
            enabled: false,
            epoch,
            facts: None,
            light: None,
        })
    ));
    setup::write_takeover_enabled(&conn, false).unwrap();
    assert!(!takeover_enabled_with(&conn, Some(&fresh)));
    setup::write_takeover_enabled(&conn, true).unwrap();
    assert!(takeover_enabled_with(&conn, Some(&stale)));
}

#[cfg(windows)]
#[test]
fn agy_r6_t11_windows_file_identity_detects_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.json");
    let b = dir.path().join("b.json");
    std::fs::write(&a, br#"{"sharedServer":"auto-start"}"#).unwrap();
    std::fs::write(&b, br#"{"sharedServer":"auto-start"}"#).unwrap();
    let modified = std::fs::metadata(&a).unwrap().modified().unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&b).unwrap();
    file.set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    drop(file);
    let first = file_stamp(&a).unwrap();
    let second = file_stamp(&b).unwrap();
    assert_eq!(first.len, second.len);
    assert_eq!(first.modified, second.modified);
    assert_ne!(first.index, second.index);
    assert_ne!(first, second);
    std::fs::remove_file(&a).unwrap();
    assert!(file_stamp(&a).is_none());
}
