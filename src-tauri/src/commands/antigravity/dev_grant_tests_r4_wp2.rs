//! AG-P4-R4 WP2 Task 07 桌面开发实测授权纯函数内核测试（编译红灯：函数尚未实现）。
use super::*;
use crate::database::dao::antigravity_control::device_key;
use crate::remote::pairing::{persist_device, revoke_device, NewDevice, DEVICE_TTL_MS};
use crate::services::antigravity_cli_setup::{write_dev_grant, DevTestGrant, DEV_TEST_KEY};

fn r4_conn_with_devices() -> rusqlite::Connection {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    crate::database::connection::configure_managed_connection(&c).unwrap();
    crate::database::schema::init(&c).unwrap();
    crate::database::migration::migrate(&c).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    for id in ["dev-first", "dev-second"] {
        persist_device(
            &c,
            &NewDevice {
                id: id.into(),
                name: id.into(),
                ua: format!("ua-{id}"),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: now,
            },
        )
        .unwrap();
    }
    c
}

fn dev_grant_for(id: &str, now: i64) -> DevTestGrant {
    DevTestGrant {
        device_key: device_key(id),
        host_id: "host-r4".into(),
        session_id: String::new(),
        enabled: true,
        updated_ms: now,
        host_wide: false,
    }
}

/// 契约 §3.2 要求的两个纯 DB 只读内核（`commands/antigravity.rs` 的 `pub(crate) fn`，供 `read_antigravity_dev_test` 在 `spawn_blocking` 中调用）：
/// - `resolve_dev_test_device(conn: &rusqlite::Connection, grant: &DevTestGrant, now_ms: i64) -> rusqlite::Result<(Option<String>, bool)>`
///   返回 `(device_id, device_invalid)`；空 `device_key` 返回 `(None, false)`；`remote_devices` 行按 `device_key(id)` 匹配后过 `device_valid_checked`。
/// - `dev_test_state_for_conn(conn: &rusqlite::Connection, build_allowed: bool, now_ms: i64) -> Result<AgyDevTestState, String>`
///   读取当前 grant 并组装状态；DB 读取失败必须返回 `Err(...)`，绝不冒充吊销。
#[test]
fn agy_r4_t07_restores_matching_device_and_flags_removed_revoked_expired_without_writing_db() {
    let conn = r4_conn_with_devices();
    let now = chrono::Utc::now().timestamp_millis();
    let grant = dev_grant_for("dev-second", now);
    write_dev_grant(&conn, &grant).unwrap();

    // 1. 恢复原授权设备：`device_key` 匹配到 `remote_devices.id`，不是第一台 `dev-first`。
    let st = dev_test_state_for_conn(&conn, true, now).unwrap();
    let v = serde_json::to_value(&st).unwrap();
    assert_eq!(
        st.device_key.as_deref(),
        Some(device_key("dev-second").as_str())
    );
    assert_eq!(
        v["deviceId"],
        serde_json::json!("dev-second"),
        "must restore matching remote_devices id: {v}"
    );
    assert_eq!(v["deviceInvalid"], serde_json::json!(false));
    assert!(st.enabled);

    // 2. 设备被移除：deviceInvalid=true, enabled=false，且读命令不写库（settings 里的 grant 原样保留）。
    conn.execute("DELETE FROM remote_devices WHERE id='dev-second'", [])
        .unwrap();
    let before_row: String = conn
        .query_row(
            "SELECT value FROM settings WHERE key=?1",
            [DEV_TEST_KEY],
            |r| r.get(0),
        )
        .unwrap();
    let removed = dev_test_state_for_conn(&conn, true, now).unwrap();
    let removed_v = serde_json::to_value(&removed).unwrap();
    assert_eq!(
        removed_v["deviceInvalid"],
        serde_json::json!(true),
        "removed device must mark deviceInvalid=true: {removed_v}"
    );
    assert!(
        !removed.enabled,
        "removed device must report enabled=false: {removed_v}"
    );
    assert_eq!(
        removed_v["hostWide"],
        serde_json::json!(false),
        "host_wide must not auto-upgrade after device loss"
    );
    let after_row: String = conn
        .query_row(
            "SELECT value FROM settings WHERE key=?1",
            [DEV_TEST_KEY],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        before_row, after_row,
        "read command must not write dev grant row in DB"
    );

    // 3. 设备被撤销（revoked=1）→ deviceInvalid=true, enabled=false。
    write_dev_grant(&conn, &grant).unwrap();
    persist_device(
        &conn,
        &NewDevice {
            id: "dev-second".into(),
            name: "dev-second".into(),
            ua: "ua-dev-second".into(),
            origin_ip: "127.0.0.1".into(),
            via: "lan".into(),
            paired_at: now,
        },
    )
    .unwrap();
    assert!(revoke_device(&conn, "dev-second").is_ok());
    let revoked = dev_test_state_for_conn(&conn, true, now).unwrap();
    assert_eq!(
        serde_json::to_value(&revoked).unwrap()["deviceInvalid"],
        serde_json::json!(true)
    );
    assert!(!revoked.enabled);

    // 4. TTL 过期 → deviceInvalid=true, enabled=false。
    let expired_conn = r4_conn_with_devices();
    write_dev_grant(&expired_conn, &grant).unwrap();
    let old_seen = now - DEVICE_TTL_MS - 10_000;
    expired_conn
        .execute(
            "UPDATE remote_devices SET last_seen_at=?1 WHERE id='dev-second'",
            [old_seen],
        )
        .unwrap();
    let expired = dev_test_state_for_conn(&expired_conn, true, now).unwrap();
    assert_eq!(
        serde_json::to_value(&expired).unwrap()["deviceInvalid"],
        serde_json::json!(true),
        "TTL-expired device must be deviceInvalid=true"
    );
    assert!(!expired.enabled);

    // 5. DB 读取失败不冒充吊销：dev_test_state_for_conn 返回 Err，resolve_dev_test_device 返回 Err。
    let broken = r4_conn_with_devices();
    write_dev_grant(&broken, &grant).unwrap();
    broken.execute_batch("DROP TABLE remote_devices").unwrap();
    assert!(
        dev_test_state_for_conn(&broken, true, now).is_err(),
        "DB error must be Err, not deviceInvalid:true"
    );
    assert!(resolve_dev_test_device(&broken, &grant, now).is_err());
}
