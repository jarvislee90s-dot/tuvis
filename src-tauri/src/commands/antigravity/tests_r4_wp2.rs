//! AG-P4-R4 WP2 Task 07 桌面开发实测授权测试（纯内存 SQLite，不写全局 DB）。
use super::*;
use crate::remote::pairing::{persist_device, NewDevice};

fn r4_conn_with_devices() -> rusqlite::Connection {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    crate::database::connection::configure_managed_connection(&c).unwrap();
    crate::database::schema::init(&c).unwrap();
    crate::database::migration::migrate(&c).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    persist_device(
        &c,
        &NewDevice {
            id: "dev-first".into(),
            name: "dev-first".into(),
            ua: "ua-dev-first".into(),
            origin_ip: "127.0.0.1".into(),
            via: "lan".into(),
            paired_at: now,
        },
    )
    .unwrap();
    c
}

#[test]
fn agy_r4_t07_dev_test_state_serializes_device_id_and_device_invalid_fields() {
    let state = AgyDevTestState {
        build_allowed: true,
        enabled: true,
        device_key: Some("k".into()),
        device_id: Some("dev-1".into()),
        device_invalid: false,
        host_id: Some("host".into()),
        session_id: Some("agy:cli:100:17:a".into()),
        host_wide: false,
    };
    let v = serde_json::to_value(&state).unwrap();
    assert!(
        v.get("deviceId").is_some(),
        "AgyDevTestState JSON must include deviceId (null or string): {v}"
    );
    assert!(
        v.get("deviceInvalid").is_some(),
        "AgyDevTestState JSON must include deviceInvalid: {v}"
    );
    assert_eq!(v["deviceInvalid"].as_bool(), Some(false));
    assert!(
        v.get("deviceKey").is_some(),
        "deviceKey must remain for compatibility"
    );
}

#[test]
fn agy_r4_t07_no_default_first_device_and_device_required_preserved() {
    // 契约 §3.1：未选设备且未显式选主机范围时，即使库里只剩一台设备也必须继续 device_required，
    // 绝不自动选第一台；主机范围也不能因设备丢失自动升级。
    let conn = r4_conn_with_devices();
    conn.execute("DELETE FROM remote_devices WHERE id != 'dev-first'", [])
        .unwrap();
    assert_eq!(
        validate_dev_test_scope(true, "", None, false),
        Err("device_required")
    );
    assert_eq!(
        validate_dev_test_scope(true, "", Some(""), false),
        Err("device_required")
    );
    assert_eq!(
        validate_dev_test_scope(true, "", Some("  "), false),
        Err("device_required")
    );
    assert_eq!(validate_dev_test_scope(true, "", None, true), Ok(()));
    assert_eq!(
        validate_dev_test_scope(true, "", Some("dev-first"), false),
        Ok(())
    );
    drop(conn);
}
