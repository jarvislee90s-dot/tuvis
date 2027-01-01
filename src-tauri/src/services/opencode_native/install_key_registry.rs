//! OpenCode 安装级密钥的非秘密注册表。
//!
//! 注册表只保存安装作用域、命名空间与 key_id；密钥本体在系统凭据库。表与触发器
//! 一次建成后不可删改，发布只能从未发布状态写一次。
// WP-6 正式接线前，macOS（含 debug 与 release 非测试态）尚未消费全部注册表入口。
#![cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
use super::binding_key_init::{
    BindingKeyRegistry, KeyError, PublishOutcome, PublishProof, PublishedRecord, RegistryState,
};
use crate::remote::pairing::DeviceStore;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

const TABLE: &str = "opencode_install_key_registry";
pub(super) struct SqliteBindingKeyRegistry {
    store: DeviceStore,
}
impl SqliteBindingKeyRegistry {
    pub(super) fn new(store: DeviceStore) -> Self {
        Self { store }
    }
    #[cfg(test)]
    pub(super) fn bootstrap(&self, scope: &str) -> Result<(), KeyError> {
        self.store.with(|conn| bootstrap_for_test(conn, scope))
    }
}

const TABLE_DDL: &str = "CREATE TABLE IF NOT EXISTS opencode_install_key_registry (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        install_scope TEXT NOT NULL CHECK(length(install_scope)=64 AND install_scope NOT GLOB '*[^0-9a-f]*'),
        vault_namespace TEXT, key_id TEXT,
        CHECK((key_id IS NULL AND vault_namespace IS NULL) OR
              (key_id IS NOT NULL AND vault_namespace IS NOT NULL AND length(vault_namespace)>0
               AND length(key_id)=64 AND key_id NOT GLOB '*[^0-9a-f]*'))
    );
    CREATE TRIGGER IF NOT EXISTS opencode_install_key_registry_no_delete BEFORE DELETE ON opencode_install_key_registry
    BEGIN SELECT RAISE(ABORT, 'immutable registry'); END;
    CREATE TRIGGER IF NOT EXISTS opencode_install_key_registry_no_replace BEFORE INSERT ON opencode_install_key_registry
    WHEN EXISTS(SELECT 1 FROM opencode_install_key_registry WHERE singleton=NEW.singleton)
    BEGIN SELECT RAISE(ABORT, 'immutable registry'); END;
    CREATE TRIGGER IF NOT EXISTS opencode_install_key_registry_write_once BEFORE UPDATE ON opencode_install_key_registry
    WHEN NEW.singleton != OLD.singleton OR NEW.install_scope != OLD.install_scope
         OR OLD.key_id IS NOT NULL OR OLD.vault_namespace IS NOT NULL
         OR NEW.key_id IS NULL OR NEW.vault_namespace IS NULL
    BEGIN SELECT RAISE(ABORT, 'write-once registry'); END;";

/// 生产首次使用：建立注册表并登记本安装作用域；存在无法识别的旧绑定时拒绝初始化。
// 当前无调用方：本函数是待接线的生产入口（非测试代码），不要以 cfg(test) 收紧；
// 接线前局部 allow 避免 -D warnings，函数体逐字不变。
#[allow(dead_code)]
pub(super) fn ensure_registry(conn: &Connection, scope: &str) -> Result<(), KeyError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|_| KeyError::Unavailable)?;
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [TABLE],
            |row| row.get(0),
        )
        .map_err(|_| KeyError::Unavailable)?;
    if !exists {
        if has_nonlegacy_binding(&tx)? {
            return Err(KeyError::NotPristine);
        }
        tx.execute_batch(TABLE_DDL)
            .map_err(|_| KeyError::Unavailable)?;
    }
    let existing: Option<String> = tx
        .query_row(
            "SELECT install_scope FROM opencode_install_key_registry WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| KeyError::Unavailable)?;
    match existing {
        None => {
            tx.execute(
                "INSERT INTO opencode_install_key_registry (singleton, install_scope) VALUES (1, ?1)",
                [scope],
            )
            .map_err(|_| KeyError::Corrupt)?;
        }
        Some(value) if value != scope => return Err(KeyError::Mismatch),
        Some(_) => {}
    }
    tx.commit().map_err(|_| KeyError::CommitUnknown)
}

/// 只供隔离测试建立一份全新注册表；已有表绝不补种缺失行。
#[cfg(test)]
pub(super) fn bootstrap_for_test(conn: &Connection, scope: &str) -> Result<(), KeyError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|_| KeyError::Unavailable)?;
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [TABLE],
            |row| row.get(0),
        )
        .map_err(|_| KeyError::Unavailable)?;
    if exists || has_nonlegacy_binding(&tx)? {
        return Err(KeyError::NotPristine);
    }
    tx.execute_batch(TABLE_DDL)
        .map_err(|_| KeyError::Unavailable)?;
    tx.execute(
        "INSERT INTO opencode_install_key_registry (singleton, install_scope) VALUES (1, ?1)",
        [scope],
    )
    .map_err(|_| KeyError::Corrupt)?;
    tx.commit().map_err(|_| KeyError::CommitUnknown)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
#[allow(dead_code)]
struct LegacyRuntime {
    service_id: String,
    pid: u32,
    started_at_ms: i64,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
#[allow(dead_code)]
struct LegacyTarget {
    runtime: LegacyRuntime,
    session_id: String,
    directory: String,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
#[allow(dead_code)]
struct LegacyWindow {
    pid: u32,
    started_at_ms: i64,
    boot: Option<String>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LegacyBinding {
    version: u8,
    target: LegacyTarget,
    window: LegacyWindow,
    window_creation: u64,
    service_creation: u64,
    service_address: std::net::SocketAddr,
    explicit: bool,
    location: String,
    route_version: i64,
    #[serde(default)]
    credential: Option<String>,
}

/// 只有完整已知 v1 可作为旧格式；其他绑定均保守阻断初始化。
fn has_nonlegacy_binding(conn: &Connection) -> Result<bool, KeyError> {
    let mut statement = conn.prepare(
        "SELECT windows_send_binding FROM opencode_native_actions WHERE windows_send_binding IS NOT NULL"
    ).map_err(|_| KeyError::Unavailable)?;
    let mut rows = statement.query([]).map_err(|_| KeyError::Unavailable)?;
    while let Some(row) = rows.next().map_err(|_| KeyError::Unavailable)? {
        let value = row.get_ref(0).map_err(|_| KeyError::Unavailable)?;
        let legacy = value
            .as_bytes()
            .ok()
            .and_then(|bytes| serde_json::from_slice::<LegacyBinding>(bytes).ok());
        if !legacy.is_some_and(|binding| binding.version == 1) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn read_state(conn: &Connection) -> Result<RegistryState, KeyError> {
    let row = conn.query_row(
        "SELECT install_scope, vault_namespace, key_id FROM opencode_install_key_registry WHERE singleton=1",
        [], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?))
    ).optional().map_err(|_| KeyError::Unavailable)?.ok_or(KeyError::Unavailable)?;
    let published = match (row.1, row.2) {
        (None, None) => None,
        (Some(vault_namespace), Some(key_id)) => Some(PublishedRecord {
            key_id,
            vault_namespace,
        }),
        _ => return Err(KeyError::Corrupt),
    };
    Ok(RegistryState {
        install_scope: row.0,
        published,
        has_bound_rows: has_nonlegacy_binding(conn)?,
    })
}

impl BindingKeyRegistry for SqliteBindingKeyRegistry {
    fn inspect(&self) -> Result<RegistryState, KeyError> {
        self.store.with(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)
                .map_err(|_| KeyError::Unavailable)?;
            let state = read_state(&tx)?;
            tx.commit().map_err(|_| KeyError::Unavailable)?;
            Ok(state)
        })
    }

    fn publish_if_pristine(&self, proof: PublishProof) -> Result<PublishOutcome, KeyError> {
        self.store.with(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(|_| KeyError::Unavailable)?;
            let state = read_state(&tx)?;
            if state.install_scope != proof.install_scope() { return Err(KeyError::Mismatch); }
            if let Some(existing) = state.published { return Ok(PublishOutcome::Lost(existing)); }
            if state.has_bound_rows { return Ok(PublishOutcome::NotPristine); }
            let changed = tx.execute(
                "UPDATE opencode_install_key_registry SET vault_namespace=?1, key_id=?2 WHERE singleton=1 AND install_scope=?3 AND key_id IS NULL",
                (proof.vault_namespace(), proof.key_id(), proof.install_scope()),
            ).map_err(|_| KeyError::Unavailable)?;
            if changed != 1 { return Err(KeyError::Unavailable); }
            tx.commit().map_err(|_| KeyError::CommitUnknown)?;
            Ok(PublishOutcome::Won)
        })
    }
}
