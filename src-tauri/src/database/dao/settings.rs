use rusqlite::{params, Connection};

use crate::database::connection::DB;

/// 读取设置
pub fn get_setting(key: &str) -> Option<String> {
    let conn = DB.lock().unwrap();
    get_setting_conn(&conn, key)
}

/// 写入设置
pub fn set_setting(key: &str, value: &str) {
    let conn = DB.lock().unwrap();
    set_setting_conn(&conn, key, value);
}

/// 读取或持久化一个安装级标识。生成与首次写入在同一把 DB 锁内完成；
/// 写入失败必须上抛，调用方不得把未持久化的随机值冒充跨重启稳定身份。
pub fn get_or_create_persistent_id(
    key: &str,
    generate: impl FnOnce() -> String,
) -> Result<String, String> {
    let conn = DB.lock().unwrap();
    get_or_create_persistent_id_conn(&conn, key, generate)
}

pub(crate) fn get_or_create_persistent_id_conn(
    conn: &Connection,
    key: &str,
    generate: impl FnOnce() -> String,
) -> Result<String, String> {
    if let Some(existing) = try_get_setting_conn(conn, key)
        .map_err(|e| format!("SETTINGS_PERSISTENT_ID_READ_FAIL: 读取持久标识失败（{key}）：{e}"))?
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        return Ok(existing);
    }
    let generated = generate();
    try_set_setting_conn(conn, key, &generated).map_err(|e| {
        format!("SETTINGS_PERSISTENT_ID_WRITE_FAIL: 持久标识写入失败（{key}）：{e}")
    })?;
    Ok(generated)
}

/// 删除设置键（不存在即 no-op）：程序定位「清除为自动」等显式归位语义
pub fn delete_setting(key: &str) {
    let conn = DB.lock().unwrap();
    let _ = conn.execute("DELETE FROM settings WHERE key = ?1", [key]);
}

/// 可失败读取（全局连接版）：区分「缺键 = None」与「读取失败 = Err」。
/// 程序定位等「失败不得当缺键回落」的路径必须用本函数。
pub fn try_get_setting(key: &str) -> rusqlite::Result<Option<String>> {
    let conn = DB.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    try_get_setting_conn(&conn, key)
}

/// 可失败写入（全局连接版）：报成功 = 真的落库。
pub fn try_set_setting(key: &str, value: &str) -> rusqlite::Result<()> {
    let conn = DB.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    try_set_setting_conn(&conn, key, value)
}

/// 可失败删除（全局连接版）：报成功 = 真的删除（缺键不算失败）。
pub fn try_delete_setting(key: &str) -> rusqlite::Result<()> {
    let conn = DB.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    Ok(())
}

/// 连接级实现（供 DeviceStore.with 短临界区与单测直连内存库，与 session.rs 的 *_conn
/// 模式一致）：调用方持锁传入 conn，本函数不自取任何锁
pub(crate) fn get_setting_conn(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM settings WHERE key = ?", [key], |row| {
        row.get(0)
    })
    .ok()
}

/// 连接级可失败写入：需要「报成功 = 真的落库」的调用方必须用本函数并处理错误。
pub(crate) fn try_set_setting_conn(
    conn: &Connection,
    key: &str,
    value: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
        params![key, value],
    )?;
    Ok(())
}

/// 连接级可失败读取：需要区分「缺键」与「读取失败」的调用方必须用本函数。
/// 旧 [`get_setting_conn`] 的 best-effort 语义（失败即 None）保持不变。
// C1 落 checked read；由凭据存储的 OsCredentialStore（恢复禁用标记）消费，
// 其生产装配在 C3 完成。
pub(crate) fn try_get_setting_conn(
    conn: &Connection,
    key: &str,
) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    conn.query_row("SELECT value FROM settings WHERE key = ?", [key], |row| {
        row.get(0)
    })
    .optional()
}

/// 连接级 best-effort 写入（历史调用方语义：失败静默）。新代码若要区分成功/失败，
/// 用 [`try_set_setting_conn`]——切配置这类「失败必须回传」的路径不得走本函数。
pub(crate) fn set_setting_conn(conn: &Connection, key: &str, value: &str) {
    let _ = try_set_setting_conn(conn, key, value);
}

/// **首次插入唯一**（C05/C-7）：键已存在时**不覆盖**原值，返回 `Ok(false)`。
///
/// 用于「原请求账本」这类一旦落库就代表外部副作用已受理的记录：读取失败被误当
/// 缺行时，`INSERT OR REPLACE` 会覆盖重建并再次预留原 ID / 重发首条消息。本函数
/// 提供 `ON CONFLICT(key) DO NOTHING` 语义，冲突方必须回读原记录而不是覆盖。
/// 单条语句自身即原子；需要「插入 + 冲突回读」一次完成时在同一个连接闭包内调用。
pub(crate) fn try_insert_setting_conn(
    conn: &Connection,
    key: &str,
    value: &str,
) -> rusqlite::Result<bool> {
    let inserted = conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO NOTHING",
        params![key, value],
    )?;
    Ok(inserted == 1)
}

/// **仅更新既有行**（C05/C-7）：键不存在时**不插入**，返回 `Ok(false)`。
///
/// 与 [`try_insert_setting_conn`] 配对：首次写入走唯一插入，后续相位/终态推进只
/// 更新已存在的原记录。值为空也照写（不把缺行与空值混为一谈）。
pub(crate) fn try_update_setting_conn(
    conn: &Connection,
    key: &str,
    value: &str,
) -> rusqlite::Result<bool> {
    let updated = conn.execute(
        "UPDATE settings SET value = ?2 WHERE key = ?1",
        params![key, value],
    )?;
    Ok(updated == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn
    }

    /// 主题 SSOT（issue #3）：settings KV 读写往返，INSERT OR REPLACE 覆盖旧值
    #[test]
    fn settings_kv_roundtrip_and_overwrite() {
        let conn = mem();
        assert_eq!(get_setting_conn(&conn, "ui_theme"), None, "未写入时读不到");
        set_setting_conn(&conn, "ui_theme", "dark");
        assert_eq!(get_setting_conn(&conn, "ui_theme").as_deref(), Some("dark"));
        set_setting_conn(&conn, "ui_theme", "light");
        assert_eq!(
            get_setting_conn(&conn, "ui_theme").as_deref(),
            Some("light"),
            "同 key 覆盖写"
        );
    }

    #[test]
    fn r05_persistent_id_reuses_same_database_value_and_checks_writes() {
        let conn = mem();
        let mut generated = 0;
        let first = get_or_create_persistent_id_conn(&conn, "remote.host_id", || {
            generated += 1;
            "host-stable-a".to_string()
        })
        .unwrap();
        let second = get_or_create_persistent_id_conn(&conn, "remote.host_id", || {
            generated += 1;
            "host-stable-b".to_string()
        })
        .unwrap();
        assert_eq!(first, "host-stable-a");
        assert_eq!(second, first, "同一持久库不得重新生成主机身份");
        assert_eq!(generated, 1);

        let broken = Connection::open_in_memory().unwrap();
        assert!(
            get_or_create_persistent_id_conn(&broken, "remote.host_id", || "unstable".into())
                .is_err(),
            "settings 不可用必须 fail-closed，不能暴露未持久化身份"
        );
    }

    /// 可失败读取：表缺失/DB 错误必须回传 Err，不能伪装成「缺键 = None」
    #[test]
    fn checked_get_does_not_treat_broken_db_as_missing() {
        // 真实标记键按构建命名空间选择（debug 为 `.dev` 键）；这里不手抄键名，
        // 避免测试把某一构建的键固化成共享键。
        let marker_key = crate::services::zcode_control::credential_store::restore_allowed_key_for(
            cfg!(debug_assertions),
        );
        assert!(
            try_get_setting_conn(&Connection::open_in_memory().unwrap(), marker_key).is_err(),
            "无 settings 表时读取必须报错"
        );

        let conn = mem();
        assert_eq!(
            try_get_setting_conn(&conn, marker_key).unwrap(),
            None,
            "表存在但缺键才是 None"
        );
        set_setting_conn(&conn, marker_key, "false");
        assert_eq!(
            try_get_setting_conn(&conn, marker_key).unwrap().as_deref(),
            Some("false")
        );
    }

    /// **C05/C-7**：首次插入唯一——已存在的键绝不被覆盖（原请求记录一旦落库就
    /// 代表外部副作用已受理，覆盖重建等于允许重复起窗/重发首句）。
    #[test]
    fn unique_insert_never_overwrites_existing_value() {
        let conn = mem();
        assert!(
            try_insert_setting_conn(&conn, "remote.create_request.req-1", "first").unwrap(),
            "缺键时首次插入必须成功"
        );
        assert_eq!(
            try_get_setting_conn(&conn, "remote.create_request.req-1")
                .unwrap()
                .as_deref(),
            Some("first")
        );
        assert!(
            !try_insert_setting_conn(&conn, "remote.create_request.req-1", "second").unwrap(),
            "已存在时唯一插入必须报告未写入"
        );
        assert_eq!(
            try_get_setting_conn(&conn, "remote.create_request.req-1")
                .unwrap()
                .as_deref(),
            Some("first"),
            "冲突时原值必须保留（禁止 INSERT OR REPLACE 覆盖）"
        );
        // 无 settings 表：唯一插入必须报错，不得伪装成功。
        assert!(
            try_insert_setting_conn(
                &Connection::open_in_memory().unwrap(),
                "remote.create_request.req-1",
                "x"
            )
            .is_err(),
            "无表时写入必须报错"
        );
    }

    /// **C05/C-7**：仅更新既有行——缺键时不插入（相位推进不得凭空造出记录）。
    #[test]
    fn update_only_never_creates_missing_row() {
        let conn = mem();
        assert!(
            !try_update_setting_conn(&conn, "remote.create_request.req-2", "value").unwrap(),
            "缺键时仅更新必须报告未写入"
        );
        assert_eq!(
            try_get_setting_conn(&conn, "remote.create_request.req-2").unwrap(),
            None,
            "仅更新不得造出新行"
        );
        set_setting_conn(&conn, "remote.create_request.req-2", "old");
        assert!(try_update_setting_conn(&conn, "remote.create_request.req-2", "new").unwrap());
        assert_eq!(
            try_get_setting_conn(&conn, "remote.create_request.req-2")
                .unwrap()
                .as_deref(),
            Some("new")
        );
    }
}
