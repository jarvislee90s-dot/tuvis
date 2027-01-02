//! OpenCode 服务桥跨重启持久退役代际表 DAO（WP-3 / B6）。
//!
//! 纪律：
//! * 所有数据库错误（含 `SQLITE_BUSY`）一律原样向上传播，绝不吞掉或返回默认值；
//! * 严禁 LRU 淘汰：记录有效期覆盖对应 OpenCode 服务进程的完整 `(service_pid, service_creation)` 代际；
//! * 清理只接受与 `service_creation` **同源同精度**的三态进程探测结果（macOS 微秒 `PROC_PIDTBSDINFO` /
//!   Windows 原始 100 ns `FILETIME`），`Alive(same)` 与 `ReadFailure` 一律保留，严禁使用 `sysinfo` 秒级比较。

use std::collections::HashMap;

use rusqlite::{params, types::Type, Connection, Transaction, TransactionBehavior};

/// 同源同精度的原生进程存活与创建代际三态结果（与 `macos_process::ProcessFactPrecision` 同构）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
pub(crate) enum NativeCreationState {
    /// 进程确证存活，载荷为同源同精度原生创建时间戳（macOS 微秒 / Windows 100 ns `FILETIME`）。
    Alive(u64),
    /// 进程确证不存在或已退出（含 macOS `SZOMB` 僵尸态）。
    #[cfg(any(not(windows), test))]
    NoSuchProcess,
    /// 读取失败、权限拒绝或无法获取同精度标识；调用方必须保守保留记录。
    ReadFailure,
}

/// 幂等创建持久退役表（供内存 SQLite 测试和旧库冷启动调用）。
pub(crate) fn ensure_retired_table(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS opencode_bridge_retired_incarnations (
            service_pid      INTEGER NOT NULL,
            service_creation INTEGER NOT NULL,
            incarnation      TEXT NOT NULL,
            retired_at_ms    INTEGER NOT NULL,
            PRIMARY KEY (service_pid, service_creation, incarnation)
        );
        CREATE TABLE IF NOT EXISTS opencode_bridge_registrations (
            service_pid      INTEGER NOT NULL,
            service_creation INTEGER NOT NULL,
            confirmed        TEXT,
            revision         TEXT NOT NULL,
            PRIMARY KEY (service_pid, service_creation)
        );",
    )
}

/// 无损编码 `u64` 原生创建时间戳为 SQLite `INTEGER`（补码位保持，覆盖全 `u64` 值域）。
#[inline]
fn encode_creation(creation: u64) -> i64 {
    creation as i64
}

/// 无损解码 SQLite `INTEGER` 为 `u64` 原生创建时间戳。
#[inline]
fn decode_creation(raw: i64) -> u64 {
    raw as u64
}

/// 查询指定 `(service_pid, service_creation, incarnation)` 是否已持久退役。
pub(crate) fn is_incarnation_retired(
    conn: &Connection,
    service_pid: u32,
    service_creation: u64,
    incarnation: &str,
) -> Result<bool, rusqlite::Error> {
    let found: i64 = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM opencode_bridge_retired_incarnations
            WHERE service_pid = ?1 AND service_creation = ?2 AND incarnation = ?3
        )",
        params![
            i64::from(service_pid),
            encode_creation(service_creation),
            incarnation
        ],
        |row| row.get(0),
    )?;
    Ok(found != 0)
}

/// 在独立写事务（若调用方已在事务中则使用嵌套 `SAVEPOINT`）内持久化退役记录（`INSERT OR IGNORE`）。
///
/// 只有在返回 `Ok(())`（确认提交成功）后，调用方才能发布新代写资格。
pub(crate) fn retire_incarnation_tx(
    conn: &Connection,
    service_pid: u32,
    service_creation: u64,
    incarnation: &str,
    retired_at_ms: i64,
) -> Result<(), rusqlite::Error> {
    let insert_sql = "INSERT OR IGNORE INTO opencode_bridge_retired_incarnations
        (service_pid, service_creation, incarnation, retired_at_ms)
        VALUES (?1, ?2, ?3, ?4)";
    let values = params![
        i64::from(service_pid),
        encode_creation(service_creation),
        incarnation,
        retired_at_ms
    ];
    if conn.is_autocommit() {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        tx.execute(insert_sql, values)?;
        tx.commit()?;
    } else {
        conn.execute_batch("SAVEPOINT tuvis_bridge_retire_incarnation")?;
        let outcome = conn.execute(insert_sql, values);
        match outcome {
            Ok(_) => conn.execute_batch("RELEASE tuvis_bridge_retire_incarnation")?,
            Err(error) => {
                let _ = conn.execute_batch(
                    "ROLLBACK TO tuvis_bridge_retire_incarnation; RELEASE tuvis_bridge_retire_incarnation",
                );
                return Err(error);
            }
        }
    }
    Ok(())
}

/// 登记前先提交旧代退役，修订仅代表在途交接。新候选即使丢回执，也不算已登记。
/// 禁止嵌套事务，只有真正 COMMIT 才能允许下一步发 registered。
pub(crate) fn prepare_registration(
    conn: &Connection,
    pid: u32,
    creation: u64,
    previous: Option<&str>,
    candidate: &str,
    revision: &str,
    now: i64,
) -> rusqlite::Result<Option<bool>> {
    use rusqlite::OptionalExtension;
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if is_incarnation_retired(&tx, pid, creation, candidate)? {
        return Ok(None);
    }
    let confirmed: Option<String> = tx.query_row(
        "SELECT confirmed FROM opencode_bridge_registrations WHERE service_pid=?1 AND service_creation=?2",
        params![pid, encode_creation(creation)], |row| row.get::<_, Option<String>>(0),
    ).optional()?.flatten();
    let mut retired = false;
    for old in [confirmed.as_deref(), previous].into_iter().flatten() {
        if old != candidate && !is_incarnation_retired(&tx, pid, creation, old)? {
            retire_incarnation_tx(&tx, pid, creation, old, now)?;
            retired = true;
        }
    }
    tx.execute(
        "INSERT INTO opencode_bridge_registrations(service_pid, service_creation, revision)
         VALUES (?1, ?2, ?3) ON CONFLICT(service_pid, service_creation)
         DO UPDATE SET revision=excluded.revision",
        params![pid, encode_creation(creation), revision],
    )?;
    tx.commit()?;
    Ok(Some(retired))
}

pub(crate) fn confirm_registration(
    conn: &Connection,
    pid: u32,
    creation: u64,
    candidate: &str,
    revision: &str,
) -> rusqlite::Result<bool> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if is_incarnation_retired(&tx, pid, creation, candidate)? {
        return Ok(false);
    }
    let changed = tx.execute(
        "UPDATE opencode_bridge_registrations SET confirmed=?3, revision=''
         WHERE service_pid=?1 AND service_creation=?2 AND revision=?4 AND revision<>''",
        params![pid, encode_creation(creation), candidate, revision],
    )?;
    tx.commit()?;
    Ok(changed == 1)
}

pub(crate) fn has_registered_v2(
    conn: &Connection,
    pid: u32,
    creation: u64,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_bridge_registrations
         WHERE service_pid=?1 AND service_creation=?2 AND confirmed IS NOT NULL)",
        params![pid, encode_creation(creation)],
        |row| row.get(0),
    )
}

/// 列出全部去重后的 `(service_pid, service_creation)` 服务代际。
pub(crate) fn list_retired_services(conn: &Connection) -> Result<Vec<(u32, u64)>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT service_pid, service_creation
         FROM opencode_bridge_retired_incarnations
         UNION SELECT service_pid, service_creation FROM opencode_bridge_registrations
         ORDER BY service_pid, service_creation",
    )?;
    let rows = stmt.query_map([], |row| {
        let pid_raw: i64 = row.get(0)?;
        let pid = u32::try_from(pid_raw).map_err(|_| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                Type::Integer,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("service_pid out of u32 range: {pid_raw}"),
                )),
            )
        })?;
        let creation_raw: i64 = row.get(1)?;
        Ok((pid, decode_creation(creation_raw)))
    })?;
    rows.collect()
}

/// 删除指定 `(service_pid, service_creation)` 的全部退役记录，返回删除行数。
pub(crate) fn delete_retired_for_service(
    conn: &Connection,
    service_pid: u32,
    service_creation: u64,
) -> Result<usize, rusqlite::Error> {
    conn.execute(
        "DELETE FROM opencode_bridge_registrations WHERE service_pid=?1 AND service_creation=?2",
        params![i64::from(service_pid), encode_creation(service_creation)],
    )?;
    conn.execute(
        "DELETE FROM opencode_bridge_retired_incarnations
         WHERE service_pid = ?1 AND service_creation = ?2",
        params![i64::from(service_pid), encode_creation(service_creation)],
    )
}

/// 按同源同精度三态探针安全清理已确证死亡或换代的服务退役记录。
///
/// * `NoSuchProcess` -> 删除；
/// * `Alive(current)` 且 `current != service_creation` -> 删除；
/// * `Alive(same)` -> 保留；
/// * `ReadFailure` -> 一律保留（严禁因瞬态失败或精度降级误删）。
pub(crate) fn prune_dead_retired_services(
    conn: &Connection,
    probe: impl Fn(u32) -> NativeCreationState,
) -> Result<usize, rusqlite::Error> {
    let services = list_retired_services(conn)?;
    if services.is_empty() {
        return Ok(0);
    }
    let mut cache: HashMap<u32, NativeCreationState> = HashMap::new();
    let mut to_delete: Vec<(u32, u64)> = Vec::new();
    for (pid, creation) in services {
        let state = *cache.entry(pid).or_insert_with(|| probe(pid));
        let should_delete = match state {
            #[cfg(any(not(windows), test))]
            NativeCreationState::NoSuchProcess => true,
            NativeCreationState::Alive(current) => current != creation,
            NativeCreationState::ReadFailure => false,
        };
        if should_delete {
            to_delete.push((pid, creation));
        }
    }
    if to_delete.is_empty() {
        return Ok(0);
    }
    let mut deleted = 0usize;
    if conn.is_autocommit() {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        for (pid, creation) in to_delete {
            deleted += delete_retired_for_service(&tx, pid, creation)?;
        }
        tx.commit()?;
    } else {
        conn.execute_batch("SAVEPOINT tuvis_bridge_prune_retired")?;
        for (pid, creation) in to_delete {
            match delete_retired_for_service(conn, pid, creation) {
                Ok(n) => deleted += n,
                Err(error) => {
                    let _ = conn.execute_batch(
                        "ROLLBACK TO tuvis_bridge_prune_retired; RELEASE tuvis_bridge_prune_retired",
                    );
                    return Err(error);
                }
            }
        }
        conn.execute_batch("RELEASE tuvis_bridge_prune_retired")?;
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn mem_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        ensure_retired_table(&conn).unwrap();
        conn
    }

    #[test]
    fn r3_listener_lifecycle_registration_migration_prune_and_no_nested_commit() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn.execute_batch("DROP TABLE opencode_bridge_registrations")
            .unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        let register = || prepare_registration(&conn, 1, u64::MAX, None, "first", "revision", 1);
        conn.execute_batch("BEGIN").unwrap();
        assert!(register().is_err());
        conn.execute_batch("ROLLBACK").unwrap();
        assert_eq!(register().unwrap(), Some(false));
        assert!(confirm_registration(&conn, 1, u64::MAX, "first", "revision").unwrap());
        conn.execute_batch(
            "CREATE TRIGGER fail_prepare BEFORE UPDATE ON opencode_bridge_registrations
            BEGIN SELECT RAISE(ABORT, 'rollback registration'); END;",
        )
        .unwrap();
        assert!(prepare_registration(&conn, 1, u64::MAX, None, "new", "second", 2).is_err());
        assert!(!is_incarnation_retired(&conn, 1, u64::MAX, "first").unwrap());
        conn.execute_batch("DROP TRIGGER fail_prepare").unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        for state in [
            NativeCreationState::ReadFailure,
            NativeCreationState::Alive(u64::MAX),
        ] {
            prune_dead_retired_services(&conn, |_| state).unwrap();
            assert!(has_registered_v2(&conn, 1, u64::MAX).unwrap());
        }
        prune_dead_retired_services(&conn, |_| NativeCreationState::Alive(1)).unwrap();
        assert!(!has_registered_v2(&conn, 1, u64::MAX).unwrap());
    }

    #[test]
    fn retired_table_crud_and_full_u64_roundtrip() {
        let conn = mem_conn();
        ensure_retired_table(&conn).unwrap();
        let pid = 42_100u32;
        // 覆盖高于 i64::MAX 的 u64 值，验证补码无损往返。
        let high_creation = u64::MAX - 7;
        let filetime_creation = 134_000_000_000_000_000u64;

        assert!(!is_incarnation_retired(&conn, pid, high_creation, "inc-1").unwrap());
        retire_incarnation_tx(&conn, pid, high_creation, "inc-1", 1_000).unwrap();
        // INSERT OR IGNORE 幂等重复写入不报错且不覆盖。
        retire_incarnation_tx(&conn, pid, high_creation, "inc-1", 2_000).unwrap();
        retire_incarnation_tx(&conn, pid, high_creation, "inc-2", 2_100).unwrap();
        retire_incarnation_tx(&conn, pid, filetime_creation, "inc-ft", 2_200).unwrap();

        assert!(is_incarnation_retired(&conn, pid, high_creation, "inc-1").unwrap());
        assert!(is_incarnation_retired(&conn, pid, high_creation, "inc-2").unwrap());
        assert!(is_incarnation_retired(&conn, pid, filetime_creation, "inc-ft").unwrap());
        assert!(!is_incarnation_retired(&conn, pid, high_creation, "inc-3").unwrap());
        assert!(!is_incarnation_retired(&conn, pid + 1, high_creation, "inc-1").unwrap());

        let mut services = list_retired_services(&conn).unwrap();
        services.sort();
        assert_eq!(
            services,
            vec![(pid, filetime_creation), (pid, high_creation)]
        );

        let removed = delete_retired_for_service(&conn, pid, high_creation).unwrap();
        assert_eq!(removed, 2);
        assert!(!is_incarnation_retired(&conn, pid, high_creation, "inc-1").unwrap());
        assert!(is_incarnation_retired(&conn, pid, filetime_creation, "inc-ft").unwrap());
    }

    #[test]
    fn prune_dead_retired_services_respects_three_state_precision() {
        let conn = mem_conn();
        // 同源同精度：alive same 保留、read failure 保留、no such process 删除、alive diff 删除。
        retire_incarnation_tx(&conn, 101, 1_700_000_000_123_456, "same", 1).unwrap();
        retire_incarnation_tx(&conn, 102, 1_700_000_000_654_321, "fail", 1).unwrap();
        retire_incarnation_tx(&conn, 103, 1_700_000_000_111_111, "dead", 1).unwrap();
        retire_incarnation_tx(&conn, 104, 1_700_000_000_222_222, "reused", 1).unwrap();
        retire_incarnation_tx(&conn, 104, 1_700_000_000_333_333, "current", 1).unwrap();

        let deleted = prune_dead_retired_services(&conn, |pid| match pid {
            101 => NativeCreationState::Alive(1_700_000_000_123_456),
            102 => NativeCreationState::ReadFailure,
            103 => NativeCreationState::NoSuchProcess,
            104 => NativeCreationState::Alive(1_700_000_000_333_333),
            _ => NativeCreationState::ReadFailure,
        })
        .unwrap();

        assert_eq!(deleted, 2);
        assert!(is_incarnation_retired(&conn, 101, 1_700_000_000_123_456, "same").unwrap());
        assert!(is_incarnation_retired(&conn, 102, 1_700_000_000_654_321, "fail").unwrap());
        assert!(!is_incarnation_retired(&conn, 103, 1_700_000_000_111_111, "dead").unwrap());
        assert!(!is_incarnation_retired(&conn, 104, 1_700_000_000_222_222, "reused").unwrap());
        assert!(is_incarnation_retired(&conn, 104, 1_700_000_000_333_333, "current").unwrap());
    }

    #[test]
    fn prune_does_not_delete_same_alive_process_when_mixed_time_units_exist() {
        // 回归：模拟同一存活进程在系统中既有 sysinfo 秒级毫秒值、又有原生微秒/FILETIME 值；
        // 清理探针只认原生同精度标识（或无法取得同精度标识时返回 ReadFailure），绝不误删。
        let conn = mem_conn();
        let pid = 50_001u32;
        let native_us = 1_766_648_000_987_654u64;
        let sysinfo_ms = 1_766_648_000_000u64; // 不同时间表示（秒级转毫秒，不等值）
        let filetime_100ns = 134_111_222_333_444_555u64;

        retire_incarnation_tx(&conn, pid, native_us, "inc-us", 1).unwrap();
        retire_incarnation_tx(&conn, pid + 1, filetime_100ns, "inc-ft", 1).unwrap();

        // 1) 若无法取得同精度标识（例如只有 sysinfo 秒级值），探针必须返回 ReadFailure -> 全部保留。
        let _ = sysinfo_ms;
        assert_eq!(
            prune_dead_retired_services(&conn, |_| NativeCreationState::ReadFailure).unwrap(),
            0
        );
        // 2) 原生同精度探针返回同值 -> 保留；不得拿 sysinfo_ms 传入比较。
        assert_eq!(
            prune_dead_retired_services(&conn, |p| match p {
                50_001 => NativeCreationState::Alive(native_us),
                50_002 => NativeCreationState::Alive(filetime_100ns),
                _ => NativeCreationState::ReadFailure,
            })
            .unwrap(),
            0
        );
        assert!(is_incarnation_retired(&conn, pid, native_us, "inc-us").unwrap());
        assert!(is_incarnation_retired(&conn, pid + 1, filetime_100ns, "inc-ft").unwrap());
    }

    #[test]
    fn retire_incarnation_tx_propagates_sqlite_busy_on_file_db() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("busy.sqlite");
        let writer = Connection::open(&db_path).unwrap();
        ensure_retired_table(&writer).unwrap();
        let locker = Connection::open(&db_path).unwrap();
        writer.busy_timeout(Duration::from_millis(50)).unwrap();
        locker.busy_timeout(Duration::from_millis(50)).unwrap();

        locker.execute_batch("BEGIN IMMEDIATE").unwrap();
        let err = retire_incarnation_tx(&writer, 200, 999_001, "inc-busy", 123)
            .expect_err("SQLITE_BUSY 必须向上传播，严禁吞掉");
        assert_eq!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy),
            "unexpected error: {err:?}"
        );
        locker.execute_batch("ROLLBACK").unwrap();
        assert!(!is_incarnation_retired(&writer, 200, 999_001, "inc-busy").unwrap());
    }

    #[test]
    fn no_lru_eviction_keeps_more_than_64_retired_incarnations() {
        let conn = mem_conn();
        for i in 0..120u32 {
            retire_incarnation_tx(&conn, 777, 888_000, &format!("inc-{i}"), i64::from(i)).unwrap();
        }
        assert!(is_incarnation_retired(&conn, 777, 888_000, "inc-0").unwrap());
        assert!(is_incarnation_retired(&conn, 777, 888_000, "inc-64").unwrap());
        assert!(is_incarnation_retired(&conn, 777, 888_000, "inc-119").unwrap());
    }
}
