use rusqlite::Connection;
#[cfg(test)]
use rusqlite::OptionalExtension;

/// 列是否存在（**main 限定**，且区分「缺列」与「查询本身失败」）。
///
/// 旧实现用 `SELECT col FROM table LIMIT 0` 的 `is_ok()` 折叠了所有错误：
/// 表不存在、表被同名对象占用、SQLite/IO 故障都被当成「缺列」，会把真实
/// 数据库错误降级成可局部降级的形状结论。现在按 `pragma_table_xinfo` 精确查
/// 列名，并保留 `Err` 供调用方按 Fatal 上抛。
fn column_status(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_xinfo(?1,'main') \
         WHERE name COLLATE NOCASE = ?2",
        rusqlite::params![table, column],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> bool {
    column_status(conn, table, column).unwrap_or(false)
}

/// 校验既有 main 索引的宿主表、unique/partial 与 key 列顺序；表达式列只允许
/// `allow_expression_tail` 指定的尾部。用于“同名索引存在”时不能静默跳过。
fn index_definition_matches(
    tx: &Connection,
    name: &str,
    table: &str,
    unique: bool,
    partial: bool,
    columns: &[&str],
    allow_expression_tail: bool,
) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;
    let host: Option<String> = tx
        .query_row(
            "SELECT tbl_name FROM main.sqlite_schema WHERE type='index' AND name = ?1 COLLATE NOCASE",
            [name],
            |row| row.get(0),
        )
        .optional()?;
    let Some(host) = host else {
        return Ok(false);
    };
    if !host.eq_ignore_ascii_case(table) {
        return Ok(false);
    }
    let (actual_unique, actual_partial): (i64, i64) = tx.query_row(
        "SELECT \"unique\", partial FROM pragma_index_list(?1,'main') WHERE name = ?2 COLLATE NOCASE",
        rusqlite::params![table, name],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if (actual_unique != 0) != unique || (actual_partial != 0) != partial {
        return Ok(false);
    }
    let key_names: Vec<Option<String>> = {
        let mut stmt = tx
            .prepare("SELECT name FROM pragma_index_xinfo(?1,'main') WHERE key=1 ORDER BY seqno")?;
        let rows = stmt.query_map([name], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if key_names.len() < columns.len() {
        return Ok(false);
    }
    for (index, expected) in columns.iter().enumerate() {
        match key_names[index].as_deref() {
            Some(actual) if actual.eq_ignore_ascii_case(expected) => {}
            _ => return Ok(false),
        }
    }
    if allow_expression_tail {
        if key_names[columns.len()..].iter().any(Option::is_some) {
            return Ok(false);
        }
    } else if key_names.len() != columns.len() {
        return Ok(false);
    }
    Ok(true)
}

/// 表是否存在（老库形状探测用；避免对不存在的表做 ALTER）。
fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.prepare(&format!("SELECT 1 FROM {} LIMIT 0", table))
        .is_ok()
}

/// 上传对象引用惰性建表；异常形状只关闭此存储域。
pub(crate) fn ensure_opencode_upload_objects_shape(conn: &Connection) -> rusqlite::Result<()> {
    fn ensure(conn: &Connection) -> rusqlite::Result<()> {
        conn.execute_batch("CREATE TABLE IF NOT EXISTS main.opencode_upload_objects (
            object_id TEXT NOT NULL PRIMARY KEY, device_id TEXT NOT NULL, session_id TEXT NOT NULL,
            window_identity TEXT NOT NULL, window_pid INTEGER NOT NULL, window_creation INTEGER NOT NULL,
            window_boot TEXT NOT NULL, service_id TEXT NOT NULL, runtime_pid INTEGER NOT NULL,
            runtime_started_at_ms INTEGER NOT NULL, service_creation INTEGER NOT NULL, address TEXT NOT NULL,
            directory TEXT NOT NULL, location TEXT NOT NULL, project_id TEXT, copy_path TEXT NOT NULL,
            volume_serial TEXT NOT NULL, file_id TEXT NOT NULL, root_volume_serial TEXT NOT NULL,
            root_file_id TEXT NOT NULL, size_bytes INTEGER NOT NULL, sha256 TEXT NOT NULL,
            created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, consumed_at INTEGER,
            consumed_by_action_id TEXT
        )")?;
        if !is_plain_main_table(conn, "opencode_upload_objects")?
            || table_without_rowid(conn, "opencode_upload_objects")?
        {
            return Err(shape_invalid("invalid upload object table"));
        }
        // 老库幂等升级（P3-1c 项目根锚定）：旧表没有项目根物理身份列时补列。
        // 升级前签发的对象得到空串，消费侧按 fail-closed 拒绝（不得跳过根复核）。
        let existing_columns: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT name FROM pragma_table_xinfo('opencode_upload_objects','main')")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for column in ["root_volume_serial", "root_file_id"] {
            if !existing_columns.iter().any(|name| name == column) {
                conn.execute_batch(&format!(
                    "ALTER TABLE main.opencode_upload_objects ADD COLUMN {column} TEXT NOT NULL DEFAULT ''"
                ))?;
            }
        }
        let expected = [
            ("object_id", "TEXT", 1, 1),
            ("device_id", "TEXT", 1, 0),
            ("session_id", "TEXT", 1, 0),
            ("window_identity", "TEXT", 1, 0),
            ("window_pid", "INTEGER", 1, 0),
            ("window_creation", "INTEGER", 1, 0),
            ("window_boot", "TEXT", 1, 0),
            ("service_id", "TEXT", 1, 0),
            ("runtime_pid", "INTEGER", 1, 0),
            ("runtime_started_at_ms", "INTEGER", 1, 0),
            ("service_creation", "INTEGER", 1, 0),
            ("address", "TEXT", 1, 0),
            ("directory", "TEXT", 1, 0),
            ("location", "TEXT", 1, 0),
            ("project_id", "TEXT", 0, 0),
            ("copy_path", "TEXT", 1, 0),
            ("volume_serial", "TEXT", 1, 0),
            ("file_id", "TEXT", 1, 0),
            ("root_volume_serial", "TEXT", 1, 0),
            ("root_file_id", "TEXT", 1, 0),
            ("size_bytes", "INTEGER", 1, 0),
            ("sha256", "TEXT", 1, 0),
            ("created_at", "INTEGER", 1, 0),
            ("expires_at", "INTEGER", 1, 0),
            ("consumed_at", "INTEGER", 0, 0),
            ("consumed_by_action_id", "TEXT", 0, 0),
        ];
        let columns: Vec<(String, String, i64, i64, i64)> = {
            let mut stmt = conn.prepare("SELECT name,type,\"notnull\",pk,hidden FROM pragma_table_xinfo('opencode_upload_objects','main')")?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if columns.len() != expected.len()
            || expected.iter().any(|(name, ty, nn, pk)| {
                !columns.iter().any(|c| {
                    c.0 == *name
                        && c.1.eq_ignore_ascii_case(ty)
                        && c.2 == *nn
                        && c.3 == *pk
                        && c.4 == 0
                })
            })
        {
            return Err(shape_invalid("invalid upload object columns"));
        }
        let indexes: Vec<(String, String, i64)> = {
            let mut stmt = conn.prepare("SELECT name,origin,partial FROM pragma_index_list('opencode_upload_objects','main') WHERE \"unique\"=1")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if indexes.len() != 1 || indexes[0].1 != "pk" || indexes[0].2 != 0 {
            return Err(shape_invalid("invalid upload object primary key"));
        }
        let keys: Vec<(String, String)> = {
            let mut stmt = conn.prepare(
                "SELECT name,coll FROM pragma_index_xinfo(?1,'main') WHERE key=1 ORDER BY seqno",
            )?;
            let rows = stmt.query_map([&indexes[0].0], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if keys.len() != 1 || keys[0].0 != "object_id" || !keys[0].1.eq_ignore_ascii_case("BINARY")
        {
            return Err(shape_invalid("invalid upload object key collation"));
        }
        conn.execute_batch("CREATE INDEX IF NOT EXISTS main.idx_opencode_upload_objects_expires_at ON opencode_upload_objects(expires_at)")?;
        if !index_definition_matches(
            conn,
            "idx_opencode_upload_objects_expires_at",
            "opencode_upload_objects",
            false,
            false,
            &["expires_at"],
            false,
        )? {
            return Err(shape_invalid("invalid upload object expiry index"));
        }
        Ok(())
    }
    let outcome = (|| {
        conn.execute_batch("SAVEPOINT tuvis_upload_objects_shape")?;
        match ensure(conn) {
            Ok(()) => conn.execute_batch("RELEASE tuvis_upload_objects_shape"),
            Err(err) => {
                conn.execute_batch(
                    "ROLLBACK TO tuvis_upload_objects_shape; RELEASE tuvis_upload_objects_shape",
                )?;
                Err(err)
            }
        }
    })();
    outcome.map_err(|err| {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            Some(format!(
                "OPENCODE_UPLOAD_STORE_UNAVAILABLE: 附件对象存储不可用：{err}"
            )),
        )
    })
}

/// Windows / macOS 逐窗存储惰性迁移：失败只禁用逐窗能力，绝不回退旧 SID 表。
/// 两表在调用方事务中创建；入口必须在使用前调用并传播错误。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn ensure_windows_window_routes_shape(conn: &Connection) -> rusqlite::Result<()> {
    fn ensure(conn: &Connection) -> rusqlite::Result<()> {
        conn.execute_batch("CREATE TABLE IF NOT EXISTS main.opencode_windows_window_routes (
            session_id TEXT NOT NULL, window_identity TEXT NOT NULL, window_pid INTEGER NOT NULL,
            window_creation INTEGER NOT NULL, window_boot TEXT NOT NULL,
            window_started_at_ms INTEGER NOT NULL, anchor_route_version INTEGER NOT NULL,
            service_id TEXT NOT NULL, runtime_pid INTEGER NOT NULL, runtime_started_at_ms INTEGER NOT NULL,
            service_creation INTEGER NOT NULL, directory TEXT NOT NULL, normalized_address TEXT NOT NULL,
            location TEXT NOT NULL, project_id TEXT, route_state TEXT NOT NULL, route_version INTEGER NOT NULL,
            created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
            PRIMARY KEY(session_id, window_identity, window_pid, window_creation, window_boot)
        );
        CREATE TABLE IF NOT EXISTS main.opencode_windows_window_reselections (
            device_id TEXT NOT NULL, session_id TEXT NOT NULL, window_identity TEXT NOT NULL,
            window_pid INTEGER NOT NULL, window_creation INTEGER NOT NULL, window_boot TEXT NOT NULL,
            request_id TEXT NOT NULL, service_id TEXT NOT NULL, runtime_pid INTEGER NOT NULL,
            runtime_started_at_ms INTEGER NOT NULL, service_creation INTEGER NOT NULL, directory TEXT NOT NULL,
            normalized_address TEXT NOT NULL, location TEXT NOT NULL, project_id TEXT,
            candidate_route_version INTEGER NOT NULL, original_route_version INTEGER NOT NULL,
            state TEXT NOT NULL, result TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
            PRIMARY KEY(device_id, session_id, window_identity, window_pid, window_creation, window_boot, request_id)
        );")?;
        let route = [
            ("session_id", "TEXT", 1, 1),
            ("window_identity", "TEXT", 1, 2),
            ("window_pid", "INTEGER", 1, 3),
            ("window_creation", "INTEGER", 1, 4),
            ("window_boot", "TEXT", 1, 5),
            ("window_started_at_ms", "INTEGER", 1, 0),
            ("anchor_route_version", "INTEGER", 1, 0),
            ("service_id", "TEXT", 1, 0),
            ("runtime_pid", "INTEGER", 1, 0),
            ("runtime_started_at_ms", "INTEGER", 1, 0),
            ("service_creation", "INTEGER", 1, 0),
            ("directory", "TEXT", 1, 0),
            ("normalized_address", "TEXT", 1, 0),
            ("location", "TEXT", 1, 0),
            ("project_id", "TEXT", 0, 0),
            ("route_state", "TEXT", 1, 0),
            ("route_version", "INTEGER", 1, 0),
            ("created_at", "INTEGER", 1, 0),
            ("updated_at", "INTEGER", 1, 0),
        ];
        let reselection = [
            ("device_id", "TEXT", 1, 1),
            ("session_id", "TEXT", 1, 2),
            ("window_identity", "TEXT", 1, 3),
            ("window_pid", "INTEGER", 1, 4),
            ("window_creation", "INTEGER", 1, 5),
            ("window_boot", "TEXT", 1, 6),
            ("request_id", "TEXT", 1, 7),
            ("service_id", "TEXT", 1, 0),
            ("runtime_pid", "INTEGER", 1, 0),
            ("runtime_started_at_ms", "INTEGER", 1, 0),
            ("service_creation", "INTEGER", 1, 0),
            ("directory", "TEXT", 1, 0),
            ("normalized_address", "TEXT", 1, 0),
            ("location", "TEXT", 1, 0),
            ("project_id", "TEXT", 0, 0),
            ("candidate_route_version", "INTEGER", 1, 0),
            ("original_route_version", "INTEGER", 1, 0),
            ("state", "TEXT", 1, 0),
            ("result", "TEXT", 0, 0),
            ("created_at", "INTEGER", 1, 0),
            ("updated_at", "INTEGER", 1, 0),
        ];
        for (table, expected) in [
            ("opencode_windows_window_routes", route.as_slice()),
            (
                "opencode_windows_window_reselections",
                reselection.as_slice(),
            ),
        ] {
            if !is_plain_main_table(conn, table)? || table_without_rowid(conn, table)? {
                return Err(shape_invalid("invalid Windows window table"));
            }
            let mut stmt = conn.prepare(
                "SELECT name,type,\"notnull\",pk,hidden FROM pragma_table_xinfo(?1,'main')",
            )?;
            let cols: Vec<(String, String, i64, i64, i64)> = stmt
                .query_map([table], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if cols.len() != expected.len()
                || expected.iter().any(|(name, ty, nn, pk)| {
                    !cols.iter().any(|c| {
                        c.0 == *name
                            && c.1.eq_ignore_ascii_case(ty)
                            && c.2 == *nn
                            && c.3 == *pk
                            && c.4 == 0
                    })
                })
            {
                return Err(shape_invalid("invalid Windows window columns"));
            }
            let indexes: Vec<(String, String, i64)> = conn.prepare("SELECT name,origin,partial FROM pragma_index_list(?1,'main') WHERE \"unique\"=1")?
                .query_map([table], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
            if indexes.len() != 1 || indexes[0].1 != "pk" || indexes[0].2 != 0 {
                return Err(shape_invalid("invalid Windows window unique key"));
            }
            let keys: Vec<(String, String)> = conn.prepare("SELECT name,coll FROM pragma_index_xinfo(?1,'main') WHERE key=1 ORDER BY seqno")?
                .query_map([&indexes[0].0], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            let mut expected_keys: Vec<_> = expected.iter().filter(|c| c.3 > 0).collect();
            expected_keys.sort_by_key(|c| c.3);
            if keys.len() != expected_keys.len()
                || keys.iter().zip(expected_keys).any(|(actual, wanted)| {
                    actual.0 != wanted.0 || !actual.1.eq_ignore_ascii_case("BINARY")
                })
            {
                return Err(shape_invalid("invalid Windows window key collation"));
            }
        }
        Ok(())
    }
    let outcome = (|| {
        // SAVEPOINT 可嵌入调用方事务，任一表失败时撤销本次迁移。
        conn.execute_batch("SAVEPOINT tuvis_windows_window_shape")?;
        match ensure(conn) {
            Ok(()) => conn.execute_batch("RELEASE tuvis_windows_window_shape"),
            Err(err) => {
                conn.execute_batch(
                    "ROLLBACK TO tuvis_windows_window_shape; RELEASE tuvis_windows_window_shape",
                )?;
                Err(err)
            }
        }
    })();
    outcome.map_err(|err| {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            Some(format!(
                "WINDOWS_WINDOW_ROUTE_STORE_UNAVAILABLE: Windows 逐窗路由存储不可用：{err}"
            )),
        )
    })
}

/// 主库对象种类（`pragma_table_list`，含 `virtual`/`view`/`shadow`）。
///
/// 只按 `schema='main'` + 不区分大小写名字定位：`sqlite_schema.type` 把
/// **虚拟表也记成 `table`**，单看它会把同名虚表当成合法普通表放行。返回
/// `Ok(None)` 表示对象不存在；查询失败原样 Err（真实 SQLite 错误不得被归类为形状）。
fn main_object_kind(conn: &Connection, name: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    conn.query_row(
        "SELECT type FROM pragma_table_list() \
         WHERE schema COLLATE NOCASE = 'main' AND name COLLATE NOCASE = ?1",
        [name],
        |row| row.get(0),
    )
    .optional()
}

/// 是否主库普通表（排除视图 / 虚拟表 / 影子表）。
fn is_plain_main_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    Ok(main_object_kind(conn, name)?.is_some_and(|kind| kind.eq_ignore_ascii_case("table")))
}

/// 是否为 WITHOUT ROWID 表（`PRAGMA table_list`，不依赖 rowid prepare）。
///
/// 用**无参** `pragma_table_list()` 再在 SQL 里同时筛 `schema='main' AND
/// type='table' AND name = ?1 COLLATE NOCASE`：无参形态让 `schema` 列必然存在
/// （带参形态在旧 SQLite 上是表值函数调用、也依赖 schema 实参），TEMP 同名对象、
/// 视图、虚拟表都不会被当成目标表。
///
/// **缺行 ≠ rowid 表**：目标表不存在时 `wr` 无行可读。这里返回 `Ok(false)` 会让
/// 调用方误以为「表存在且是 rowid 表」，从而绕过 WITHOUT ROWID 判定。改为：
/// 无行即报 `QueryReturnedNoRows`，由调用方按缺表处理（本模块一律先验证对象
/// 存在再调用本函数）。查询失败原样 Err，不得被误判为形状。
fn table_without_rowid(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    let wr: i64 = conn.query_row(
        "SELECT wr FROM pragma_table_list() \
         WHERE schema COLLATE NOCASE = 'main' \
           AND type COLLATE NOCASE = 'table' \
           AND name COLLATE NOCASE = ?1",
        [table],
        |row| row.get(0),
    )?;
    Ok(wr != 0)
}

/// 列是否 NOT NULL（老库形状探测用）：表或列不存在 → None
fn column_notnull(conn: &Connection, table: &str, column: &str) -> Option<bool> {
    conn.prepare(&format!("PRAGMA table_info({})", table))
        .ok()?
        .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(3)?)))
        .ok()?
        .filter_map(Result::ok)
        .find(|(name, _)| name == column)
        .map(|(_, notnull)| notnull != 0)
}

/// B1 增量结构在单独事务中创建，失败严格回到事务开始时的形态。
fn migrate_b1_hint_schema_with<F>(conn: &Connection, mut checkpoint: F) -> rusqlite::Result<()>
where
    F: FnMut(u8) -> rusqlite::Result<()>,
{
    let tx = conn.unchecked_transaction()?;
    if !table_exists(&tx, "codex_interaction_hints") {
        return tx.commit();
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS codex_hint_writer_state (
            singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
            epoch INTEGER NOT NULL CHECK(epoch >= 0)
        );
        INSERT OR IGNORE INTO codex_hint_writer_state(singleton, epoch) VALUES(1, 0);",
    )?;
    checkpoint(1)?;
    let mut first_added = false;
    for column in ["observation_epoch", "observation_seq"] {
        if !column_exists(&tx, "codex_interaction_hints", column) {
            // 列名仅取自本函数的固定数组，不接受外部输入。
            tx.execute(
                &format!("ALTER TABLE codex_interaction_hints ADD COLUMN {column} INTEGER"),
                [],
            )?;
            if !first_added {
                first_added = true;
                checkpoint(2)?;
            }
        }
    }
    for (column, ty) in [
        ("proof_version", "INTEGER"),
        ("answer_turn_id", "TEXT"),
        ("answer_item_id", "TEXT"),
        ("answer_digest", "TEXT"),
        ("evidence_state", "TEXT"),
    ] {
        if !column_exists(&tx, "codex_interaction_hints", column) {
            tx.execute(
                &format!("ALTER TABLE codex_interaction_hints ADD COLUMN {column} {ty}"),
                [],
            )?;
        }
    }
    checkpoint(3)?;
    tx.commit()
}

fn migrate_b1_hint_schema(conn: &Connection) -> rusqlite::Result<()> {
    migrate_b1_hint_schema_with(conn, |_| Ok(()))
}

/// 精确归因的内部形状标记（2026-12-03 裁决）：只有由 OpenCode 独占对象形状守卫
/// 显式产生的错误才带此前缀；普通 `InvalidQuery`、共享表 SQL 错误、CORRUPT/NOTADB/
/// IO 都不得被误判为可局部降级的形状故障。
const OPENCODE_SHAPE_MARKER: &str = "TUVIS_OPENCODE_SHAPE:";

fn shape_invalid(detail: &'static str) -> rusqlite::Error {
    rusqlite::Error::InvalidParameterName(format!("{OPENCODE_SHAPE_MARKER}{detail}"))
}

/// 是否本模块形状守卫产生的错误（供 DAO 运行时区分 Shape 与真实 SQL 错误）。
pub(crate) fn is_opencode_shape_error(error: &rusqlite::Error) -> bool {
    opencode_shape_detail(error).is_some()
}

fn opencode_shape_detail(error: &rusqlite::Error) -> Option<&str> {
    match error {
        rusqlite::Error::InvalidParameterName(message)
            if message.starts_with(OPENCODE_SHAPE_MARKER) =>
        {
            Some(message.as_str())
        }
        _ => None,
    }
}

/// SQL 形状比较用 token 化：标识符/数字整体成 token，字符串字面量保留引号内容，
/// 空白只作分隔。**不把相邻 token 粘在一起**，因此 `TEXT NOT NULL` 与非法
/// `TEXTNOTNULL` 不会被当成同一形状。
fn sql_tokens(sql: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut chars = sql.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        match ch {
            '\'' => {
                let mut token = String::from("'");
                loop {
                    match chars.next() {
                        Some('\'') => {
                            if chars.peek() == Some(&'\'') {
                                chars.next();
                                token.push('\'');
                            } else {
                                token.push('\'');
                                break;
                            }
                        }
                        Some(inner) => token.push(inner),
                        None => return None,
                    }
                }
                tokens.push(token);
            }
            '"' | '`' | '[' => {
                let close = if ch == '[' { ']' } else { ch };
                let mut token = String::new();
                loop {
                    match chars.next() {
                        Some(inner) if inner == close => break,
                        Some(inner) => token.push(inner),
                        None => return None,
                    }
                }
                tokens.push(token.to_ascii_lowercase());
            }
            _ if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' => {
                let mut token = String::new();
                token.push(ch);
                while let Some(&next) = chars.peek() {
                    if next.is_ascii_alphanumeric() || next == '_' || next == '$' {
                        token.push(next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                tokens.push(token.to_ascii_lowercase());
            }
            _ => tokens.push(ch.to_string()),
        }
    }
    Some(tokens)
}

const ARBITRATION_TRIGGER_NO_IDENTITY_UPDATE: &str =
    "CREATE TRIGGER IF NOT EXISTS main.opencode_arbitration_no_identity_update
 BEFORE UPDATE OF device_id, session_id, action_id, channel, payload_hash, legacy_queue_id
 ON main.opencode_action_arbitration
 WHEN OLD.device_id IS NOT NEW.device_id
   OR OLD.session_id IS NOT NEW.session_id
   OR OLD.action_id IS NOT NEW.action_id
   OR OLD.channel IS NOT NEW.channel
   OR OLD.payload_hash IS NOT NEW.payload_hash
   OR OLD.legacy_queue_id IS NOT NEW.legacy_queue_id
 BEGIN
     SELECT RAISE(ABORT, 'opencode_action_arbitration association identity is immutable');
 END;";
const ARBITRATION_TRIGGER_NO_DELETE: &str =
    "CREATE TRIGGER IF NOT EXISTS main.opencode_arbitration_no_delete
 BEFORE DELETE ON main.opencode_action_arbitration
 BEGIN
     SELECT RAISE(ABORT, 'opencode_action_arbitration rows cannot be deleted');
 END;";
const ARBITRATION_TRIGGER_GUARD_INSERT: &str = "CREATE TRIGGER IF NOT EXISTS main.opencode_arbitration_guard_insert
 BEFORE INSERT ON main.opencode_action_arbitration
 WHEN EXISTS (
         SELECT 1 FROM main.opencode_action_arbitration old
         WHERE old.device_id = NEW.device_id
           AND old.session_id = NEW.session_id
           AND old.action_id = NEW.action_id)
   OR (NEW.channel = 'legacy' AND NEW.legacy_queue_id IS NULL)
   OR (NEW.channel = 'native' AND NEW.legacy_queue_id IS NOT NULL)
   OR (NEW.legacy_queue_id IS NOT NULL AND NOT (
         typeof(NEW.legacy_queue_id) = 'integer'
         AND NEW.legacy_queue_id > 0
         AND EXISTS (
             SELECT 1 FROM main.inject_queue q
             WHERE q.id = NEW.legacy_queue_id
               AND q.agent_type COLLATE BINARY = 'opencode'
               AND q.identity_source COLLATE BINARY = 'managed'
               AND typeof(q.action_id) = 'text' AND q.action_id <> ''
               AND q.action_id COLLATE BINARY = NEW.action_id
               AND q.device_id COLLATE BINARY = NEW.device_id
               AND q.session_id COLLATE BINARY = NEW.session_id
               AND q.sent_at IS NULL AND q.failed_reason IS NULL
               AND q.frozen_reason IS NULL AND q.dispatch_hold IS NULL)))
 BEGIN
     SELECT RAISE(ABORT, 'opencode_action_arbitration insert refused: existing or unbound association');
 END;";

/// 触发器语义体（从 BEFORE/AFTER/INSTEAD 起）token 化；用于校验同名既有触发器
/// 与发布定义一致。SQLite 保存的 SQL 省略 `main.` 前缀、`IF NOT EXISTS` 与
/// 末尾分号，故比较前去掉 `main .` token 对与尾部分号（否则二次 migrate
/// 必然误判定义不符、局部禁用整个 OpenCode 域）。
fn trigger_body_tokens(sql: &str) -> Option<Vec<String>> {
    let tokens = sql_tokens(sql)?;
    let start = tokens
        .iter()
        .position(|token| token == "before" || token == "after" || token == "instead")?;
    let mut body = Vec::with_capacity(tokens.len() - start);
    let mut index = start;
    while index < tokens.len() {
        if tokens[index] == "main" && tokens.get(index + 1).map(String::as_str) == Some(".") {
            index += 2;
            continue;
        }
        body.push(tokens[index].clone());
        index += 1;
    }
    while body.last().map(String::as_str) == Some(";") {
        body.pop();
    }
    Some(body)
}

/// 校验仲裁表上的既有辅助对象（2026-12-03）：
/// - 只允许本实现发布的三条触发器；同名但语义体不一致 → 专属形状异常；
/// - 额外唯一索引/唯一约束 → 专属形状异常（会提供 REPLACE/UPSERT 冲突面）。
///
/// 非唯一索引不参与判定。查询错误原样 Err（共享/DB 错误 fatal）。
fn verify_arbitration_guard_objects(tx: &Connection) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let expected = [
        (
            "opencode_arbitration_no_identity_update",
            ARBITRATION_TRIGGER_NO_IDENTITY_UPDATE,
        ),
        (
            "opencode_arbitration_no_delete",
            ARBITRATION_TRIGGER_NO_DELETE,
        ),
        (
            "opencode_arbitration_guard_insert",
            ARBITRATION_TRIGGER_GUARD_INSERT,
        ),
    ];
    // 全局名称校验：同名触发器若挂在其它表/是其它对象，IF NOT EXISTS 会静默
    // 跳建并让仲裁表失去守卫。这里先按 name 查 type/tbl_name/sql，错误宿主
    // 或定义不符都是专属 Shape，不允许被遮蔽。
    for (name, expected_sql) in expected.iter().copied() {
        let object: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT type, tbl_name, sql FROM main.sqlite_schema WHERE name = ?1 COLLATE NOCASE",
                [name],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((kind, table, sql)) = object else {
            continue;
        };
        if kind != "trigger" || !table.eq_ignore_ascii_case("opencode_action_arbitration") {
            return Err(shape_invalid(
                "arbitration trigger name occupied by wrong host/type",
            ));
        }
        let Some(actual_sql) = sql else {
            return Err(shape_invalid("arbitration trigger has no SQL text"));
        };
        let Some(actual_body) = trigger_body_tokens(&actual_sql) else {
            return Err(shape_invalid("arbitration trigger SQL is unparsable"));
        };
        let Some(expected_body) = trigger_body_tokens(expected_sql) else {
            return Err(shape_invalid(
                "expected arbitration trigger SQL is unparsable",
            ));
        };
        if actual_body != expected_body {
            return Err(shape_invalid("arbitration trigger definition mismatch"));
        }
    }
    let triggers: Vec<(String, Option<String>)> = {
        let mut stmt = tx.prepare(
            "SELECT name, sql FROM main.sqlite_schema WHERE type='trigger' AND tbl_name='opencode_action_arbitration' COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (name, sql) in triggers {
        let Some((_, expected_sql)) = expected
            .iter()
            .find(|(allowed, _)| allowed.eq_ignore_ascii_case(&name))
        else {
            return Err(shape_invalid("unknown trigger on arbitration table"));
        };
        let Some(actual_sql) = sql else {
            return Err(shape_invalid("arbitration trigger has no SQL text"));
        };
        let Some(actual_body) = trigger_body_tokens(&actual_sql) else {
            return Err(shape_invalid("arbitration trigger SQL is unparsable"));
        };
        let Some(expected_body) = trigger_body_tokens(expected_sql) else {
            return Err(shape_invalid(
                "expected arbitration trigger SQL is unparsable",
            ));
        };
        if actual_body != expected_body {
            return Err(shape_invalid("arbitration trigger definition mismatch"));
        }
    }
    let indexes: Vec<(String, i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT name, \"unique\", origin FROM pragma_index_list('opencode_action_arbitration','main')",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (name, unique, origin) in indexes {
        if unique != 0 && origin != "pk" {
            log::error!("OpenCode 仲裁表存在额外唯一索引: {name} (origin={origin})");
            return Err(shape_invalid("extra unique index on arbitration table"));
        }
    }
    Ok(())
}

/// 扩展旧仲裁表的终态约束，表重建及行转存均在同一事务中。
pub fn ensure_opencode_arbitration_terminal_states(conn: &Connection) -> rusqlite::Result<()> {
    use rusqlite::{Transaction, TransactionBehavior};
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    ensure_opencode_arbitration_terminal_states_in_tx(&tx)?;
    tx.commit()
}

/// 同事务内核：仲裁表形状验证/旧三态重建/触发器，由 migrate 的 OpenCode 阶段 1
/// 单独提交；伴表与冻结在阶段 3。
fn ensure_opencode_arbitration_terminal_states_in_tx(tx: &Connection) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let table: Option<(String, String)> = tx.query_row(
        "SELECT name,sql FROM main.sqlite_schema WHERE type='table' AND name='opencode_action_arbitration' COLLATE NOCASE",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    if let Some((table_name, sql)) = table {
        // WITHOUT ROWID 先用 table_list 识别为专属形状异常，不能靠 rowid prepare
        // 先报普通 SQL 错误（那会被误判为 Fatal 而不是可局部降级的 Shape）。
        if table_without_rowid(tx, &table_name)? {
            return Err(shape_invalid("arbitration table is WITHOUT ROWID"));
        }
        // 仅允许项目发布过的精确约束形状；未知附加约束不能通过投影迁移。
        // token 化比较：不在 token 间剥离空白，避免 `TEXT NOT NULL` 与非法
        // `TEXTNOTNULL` 被视为同一形状。
        let tokens = sql_tokens(&sql).ok_or(shape_invalid("opencode shape guard"))?;
        let open = tokens
            .iter()
            .position(|token| token == "(")
            .ok_or(shape_invalid("opencode shape guard"))?;
        let close = tokens
            .iter()
            .rposition(|token| token == ")")
            .ok_or(shape_invalid("opencode shape guard"))?;
        if close <= open {
            return Err(shape_invalid("opencode shape guard"));
        }
        // 发布形状在列清单之后没有 STRICT / WITHOUT ROWID / 其它选项。
        if tokens[close + 1..]
            .iter()
            .any(|token| token.as_str() != ";")
        {
            return Err(shape_invalid("arbitration table has unknown options"));
        }
        let body = &tokens[open..=close];
        let old = sql_tokens(
            "(device_id TEXT NOT NULL, session_id TEXT NOT NULL, action_id TEXT NOT NULL, \
             channel TEXT NOT NULL CHECK(channel IN ('native','legacy')), payload_hash TEXT, \
             state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')), \
             legacy_queue_id INTEGER, created_at INTEGER NOT NULL, \
             PRIMARY KEY(device_id, session_id, action_id))",
        )
        .ok_or(shape_invalid("opencode shape guard"))?;
        let new = sql_tokens(
            "(device_id TEXT NOT NULL, session_id TEXT NOT NULL, action_id TEXT NOT NULL, \
             channel TEXT NOT NULL CHECK(channel IN ('native','legacy')), payload_hash TEXT, \
             state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','sent','submitted','unconfirmed','cancelled')), \
             legacy_queue_id INTEGER, created_at INTEGER NOT NULL, \
             PRIMARY KEY(device_id, session_id, action_id))",
        )
        .ok_or(shape_invalid("opencode shape guard"))?;
        if body != old.as_slice() && body != new.as_slice() {
            return Err(shape_invalid("opencode shape guard"));
        }
        // 关联转换与补列同属事务；无效队列表型不得改变仲裁状态。
        ensure_inject_queue_identity_columns_in_tx(tx)?;
        if body == old {
            // 重建会删除旧表上的触发器；未经明确迁移契约不能静默丢弃。
            let trigger_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM main.sqlite_schema WHERE type='trigger' AND tbl_name=?1 COLLATE NOCASE",
                [&table_name],
                |r| r.get(0),
            )?;
            if trigger_count != 0 {
                return Err(shape_invalid("opencode shape guard"));
            }
            let tables: Vec<String> = {
                let mut stmt =
                    tx.prepare("SELECT name FROM main.sqlite_schema WHERE type='table'")?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for table in tables {
                let incoming: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_list(?1, 'main') WHERE \"table\"=?2 COLLATE NOCASE)", rusqlite::params![table, table_name], |r| r.get(0))?;
                if incoming {
                    return Err(shape_invalid("opencode shape guard"));
                }
            }
            let indexes: Vec<String> = {
                let mut stmt = tx.prepare("SELECT sql FROM main.sqlite_schema WHERE type='index' AND tbl_name=?1 COLLATE NOCASE AND sql IS NOT NULL")?;
                let rows = stmt.query_map([&table_name], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            tx.execute_batch("CREATE TABLE main.opencode_action_arbitration_new (
                device_id TEXT NOT NULL, session_id TEXT NOT NULL, action_id TEXT NOT NULL,
                channel TEXT NOT NULL CHECK(channel IN ('native','legacy')), payload_hash TEXT,
                state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','sent','submitted','unconfirmed','cancelled')),
                legacy_queue_id INTEGER, created_at INTEGER NOT NULL,
                PRIMARY KEY(device_id, session_id, action_id));
                INSERT INTO main.opencode_action_arbitration_new (device_id,session_id,action_id,channel,payload_hash,state,legacy_queue_id,created_at)
                SELECT device_id,session_id,action_id,channel,payload_hash,state,legacy_queue_id,created_at FROM main.opencode_action_arbitration;")?;
            let mismatch: i64 = tx.query_row("SELECT (SELECT count(*) FROM main.opencode_action_arbitration) != (SELECT count(*) FROM main.opencode_action_arbitration_new) OR EXISTS(SELECT device_id,session_id,action_id,channel,payload_hash,state,legacy_queue_id,created_at FROM main.opencode_action_arbitration EXCEPT SELECT device_id,session_id,action_id,channel,payload_hash,state,legacy_queue_id,created_at FROM main.opencode_action_arbitration_new) OR EXISTS(SELECT device_id,session_id,action_id,channel,payload_hash,state,legacy_queue_id,created_at FROM main.opencode_action_arbitration_new EXCEPT SELECT device_id,session_id,action_id,channel,payload_hash,state,legacy_queue_id,created_at FROM main.opencode_action_arbitration)", [], |r| r.get(0))?;
            if mismatch != 0 {
                return Err(shape_invalid("opencode shape guard"));
            }
            // 旧队列没有 action_id：仅唯一归属、工具/属主一致、sent_at 为**正整型**
            // 才回填并映射 submitted。0/负/非整数保持原值，不改 NULL、不重派。
            let queue_exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='inject_queue' COLLATE NOCASE)", [], |r| r.get(0))?;
            if queue_exists {
                // 两次写入共用同一候选谓词（不建 TEMP、不覆盖未知对象）。
                let candidate = "typeof(a.legacy_queue_id)='integer' AND a.legacy_queue_id=q.id AND a.legacy_queue_id>0 \
                    AND typeof(a.action_id)='text' AND a.action_id<>'' AND a.channel='legacy' \
                    AND a.state IN ('reserved','dispatching','unconfirmed') \
                    AND typeof(q.sent_at)='integer' AND q.sent_at>0 \
                    AND q.failed_reason IS NULL AND q.frozen_reason IS NULL \
                    AND (q.dispatch_hold IS NULL OR q.dispatch_hold='legacy_arbitration_ref') \
                    AND q.agent_type COLLATE BINARY='opencode' \
                    AND q.device_id COLLATE BINARY=a.device_id AND q.session_id COLLATE BINARY=a.session_id \
                    AND ((q.identity_source COLLATE BINARY='unknown' AND (q.action_id IS NULL OR (typeof(q.action_id)='text' AND q.action_id COLLATE BINARY=a.action_id))) \
                         OR (q.identity_source COLLATE BINARY='managed' AND typeof(q.action_id)='text' AND q.action_id COLLATE BINARY=a.action_id)) \
                    AND (SELECT COUNT(*) FROM main.opencode_action_arbitration_new a2 WHERE a2.legacy_queue_id=q.id)=1";
                let expected: i64 = tx.query_row(
                    &format!("SELECT COUNT(*) FROM main.inject_queue q WHERE EXISTS (SELECT 1 FROM main.opencode_action_arbitration_new a WHERE {candidate})"),
                    [],
                    |r| r.get(0),
                )?;
                let changed = tx.execute(
                    &format!("UPDATE main.inject_queue AS q SET action_id=(SELECT a.action_id FROM main.opencode_action_arbitration_new a WHERE {candidate}), identity_source='managed', dispatch_hold=NULL WHERE EXISTS (SELECT 1 FROM main.opencode_action_arbitration_new a WHERE {candidate})"),
                    [],
                )?;
                if changed as i64 != expected {
                    // 共享 inject_queue 的写入行数不符：普通迁移错误，不得伪装成
                    // OpenCode 专属形状异常（否则会把共享库问题降级成局部禁用）。
                    return Err(rusqlite::Error::InvalidQuery);
                }
                let changed = tx.execute(
                    "UPDATE main.opencode_action_arbitration_new AS a SET state='submitted'
                     WHERE a.channel='legacy' AND a.state IN ('reserved','dispatching','unconfirmed')
                       AND typeof(a.legacy_queue_id)='integer' AND a.legacy_queue_id>0
                       AND typeof(a.action_id)='text' AND a.action_id<>''
                       AND EXISTS (
                           SELECT 1 FROM main.inject_queue q
                           WHERE q.id=a.legacy_queue_id
                             AND q.identity_source COLLATE BINARY='managed'
                             AND typeof(q.action_id)='text' AND q.action_id COLLATE BINARY=a.action_id
                             AND typeof(q.sent_at)='integer' AND q.sent_at>0
                             AND q.failed_reason IS NULL AND q.frozen_reason IS NULL
                             AND q.dispatch_hold IS NULL
                             AND q.agent_type COLLATE BINARY='opencode'
                             AND q.device_id COLLATE BINARY=a.device_id
                             AND q.session_id COLLATE BINARY=a.session_id
                             AND (SELECT COUNT(*) FROM main.opencode_action_arbitration_new a2 WHERE a2.legacy_queue_id=a.legacy_queue_id)=1)",
                    [],
                )?;
                if changed as i64 != expected {
                    return Err(shape_invalid("opencode shape guard"));
                }
            }
            tx.execute_batch("DROP TABLE main.opencode_action_arbitration; ALTER TABLE main.opencode_action_arbitration_new RENAME TO opencode_action_arbitration;")?;
            for mut index in indexes {
                let at = index
                    .to_ascii_lowercase()
                    .find("index ")
                    .ok_or(shape_invalid("opencode shape guard"))?
                    + "index ".len();
                index.insert_str(at, "main.");
                tx.execute_batch(&index)?;
            }
        } else {
            // 旧版本可能已重建为六态，但因阶段 0 的保护 hold 漏掉已发送行。
            // 仅修复可唯一对位且有正整数发送证据的记录；两次更新同事务提交。
            verify_arbitration_guard_objects(tx)?;
            let queue_exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='inject_queue' COLLATE NOCASE)", [], |r| r.get(0))?;
            if queue_exists {
                let candidate = "typeof(a.legacy_queue_id)='integer' AND a.legacy_queue_id=q.id AND a.legacy_queue_id>0 \
                    AND typeof(a.device_id)='text' AND typeof(a.session_id)='text' \
                    AND typeof(q.device_id)='text' AND typeof(q.session_id)='text' \
                    AND typeof(a.action_id)='text' AND a.action_id<>'' AND a.channel='legacy' \
                    AND a.state IN ('reserved','dispatching','unconfirmed') \
                    AND typeof(q.sent_at)='integer' AND q.sent_at>0 \
                    AND q.failed_reason IS NULL AND q.frozen_reason IS NULL \
                    AND q.dispatch_hold COLLATE BINARY='legacy_arbitration_ref' \
                    AND q.agent_type COLLATE BINARY='opencode' \
                    AND q.device_id COLLATE BINARY=a.device_id AND q.session_id COLLATE BINARY=a.session_id \
                    AND ((q.identity_source COLLATE BINARY='unknown' AND (q.action_id IS NULL OR (typeof(q.action_id)='text' AND q.action_id COLLATE BINARY=a.action_id))) \
                         OR (q.identity_source COLLATE BINARY='managed' AND typeof(q.action_id)='text' AND q.action_id COLLATE BINARY=a.action_id)) \
                    AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a2 WHERE a2.legacy_queue_id=q.id)=1";
                let candidates: Vec<(i64, String, String, String, i64)> = {
                    let mut stmt = tx.prepare(&format!("SELECT q.id,a.device_id,a.session_id,a.action_id,q.sent_at FROM main.inject_queue q JOIN main.opencode_action_arbitration a ON {candidate}"))?;
                    let rows = stmt.query_map([], |r| {
                        let text = |index| -> rusqlite::Result<Option<String>> {
                            Ok(r.get_ref(index)?.as_str().ok().map(str::to_owned))
                        };
                        Ok(match (text(1)?, text(2)?, text(3)?) {
                            (Some(device), Some(session), Some(action)) => {
                                Some((r.get(0)?, device, session, action, r.get(4)?))
                            }
                            _ => None,
                        })
                    })?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                        .into_iter()
                        .flatten()
                        .collect()
                };
                for (id, device, session, action, sent_at) in &candidates {
                    let args = rusqlite::params![id, device, session, action, sent_at];
                    let changed = tx.execute(
                        &format!("UPDATE main.opencode_action_arbitration AS a SET state='submitted' WHERE a.legacy_queue_id=?1 AND a.device_id=?2 AND a.session_id=?3 AND a.action_id=?4 AND EXISTS (SELECT 1 FROM main.inject_queue q WHERE {candidate})"),
                        &args[..4],
                    )?;
                    if changed != 1 {
                        return Err(shape_invalid("arbitration sent recovery mismatch"));
                    }
                    let changed = tx.execute(
                        "UPDATE main.inject_queue SET action_id=?4, identity_source='managed', dispatch_hold=NULL WHERE id=?1 AND device_id=?2 AND session_id=?3 AND sent_at=?5 AND dispatch_hold COLLATE BINARY='legacy_arbitration_ref'",
                        args,
                    )?;
                    if changed != 1 {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                }
                // 触发器可能改写此前的行，全部写完后再逐对核验。
                for (id, device, session, action, sent_at) in &candidates {
                    let intact: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM main.inject_queue q JOIN main.opencode_action_arbitration a ON a.legacy_queue_id=q.id WHERE q.id=?1 AND a.device_id COLLATE BINARY=?2 AND a.session_id COLLATE BINARY=?3 AND a.action_id COLLATE BINARY=?4 AND q.sent_at=?5 AND q.device_id COLLATE BINARY=?2 AND q.session_id COLLATE BINARY=?3 AND q.agent_type COLLATE BINARY='opencode' AND q.action_id COLLATE BINARY=?4 AND q.identity_source COLLATE BINARY='managed' AND q.dispatch_hold IS NULL AND q.failed_reason IS NULL AND q.frozen_reason IS NULL AND a.channel='legacy' AND a.state='submitted' AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a2 WHERE a2.legacy_queue_id=q.id)=1)",
                        rusqlite::params![id, device, session, action, sent_at], |r| r.get(0),
                    )?;
                    if !intact {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                }
            }
        }
    }
    Ok(())
}

/// 老队列行来源未知，不推断为无 ID 兼容入口。
pub fn ensure_inject_queue_identity_columns(conn: &Connection) -> rusqlite::Result<()> {
    use rusqlite::{Transaction, TransactionBehavior};
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    ensure_inject_queue_identity_columns_in_tx(&tx)?;
    tx.commit()
}

fn ensure_inject_queue_identity_columns_in_tx(conn: &Connection) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let object: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT type,sql FROM main.sqlite_schema WHERE name='inject_queue' COLLATE NOCASE",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((kind, sql)) = object else {
        return Ok(());
    };
    if kind != "table"
        || !sql.as_deref().is_some_and(|s| {
            s.trim_start()
                .to_ascii_lowercase()
                .starts_with("create table")
        })
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    // 行主键别名没有单独的 pk 索引；DESC 主键和 WITHOUT ROWID 均有。
    let indexed_pk: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_index_list('inject_queue','main') WHERE origin='pk')",
        [],
        |r| r.get(0),
    )?;
    if indexed_pk {
        return Err(rusqlite::Error::InvalidQuery);
    }
    // 包含生成列及隐藏列，任何未在白名单中的列均不能丢给既有 INSERT。
    let allowed = [
        "id",
        "session_id",
        "agent_type",
        "device_id",
        "device_name",
        "content",
        "enqueued_at",
        "sent_at",
        "failed_reason",
        // 旧库遗留死列（P3 Task 7 后不再写入）：仅在形状安全时容忍存在；
        // 新库不创建该列，所有 INSERT 均显式列名，无需写该列。
        "jumped",
        "action_id",
        "identity_source",
        "frozen_reason",
        "compat_delivery",
        "dispatch_hold",
        "held_reason",
        "dispatch_reserved_at",
        "dispatch_token",
        "recovery_reason",
    ];
    {
        let mut stmt =
            conn.prepare("SELECT name,hidden FROM pragma_table_xinfo('inject_queue','main')")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (name, hidden) = row?;
            if hidden != 0 || !allowed.contains(&name.as_str()) {
                return Err(rusqlite::Error::InvalidQuery);
            }
        }
    }
    let columns: Vec<(String, String, i64, Option<String>, i64)> = {
        let mut stmt = conn.prepare("SELECT name,type,\"notnull\",dflt_value,pk FROM pragma_table_info('inject_queue','main')")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if columns.iter().filter(|c| c.4 != 0).count() != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    for (name, ty, not_null, pk) in [
        ("id", "INTEGER", false, 1),
        ("session_id", "TEXT", true, 0),
        ("agent_type", "TEXT", true, 0),
        ("device_id", "TEXT", true, 0),
        ("device_name", "TEXT", true, 0),
        ("content", "TEXT", true, 0),
        ("enqueued_at", "INTEGER", true, 0),
        ("sent_at", "INTEGER", false, 0),
        ("failed_reason", "TEXT", false, 0),
    ] {
        let col = columns
            .iter()
            .find(|c| c.0 == name)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        if !col.1.eq_ignore_ascii_case(ty)
            || (name != "id" && (col.2 != if not_null { 1 } else { 0 }))
            || col.4 != pk
            || col.3.is_some()
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    for (name, ty, required, default, pk) in [
        ("action_id", "TEXT", false, None, 0),
        ("identity_source", "TEXT", true, Some("'unknown'"), 0),
        ("frozen_reason", "TEXT", false, None, 0),
        ("compat_delivery", "TEXT", false, None, 0),
        ("dispatch_hold", "TEXT", false, None, 0),
        ("held_reason", "TEXT", false, None, 0),
        ("dispatch_reserved_at", "INTEGER", false, None, 0),
        ("dispatch_token", "TEXT", false, None, 0),
        ("recovery_reason", "TEXT", false, None, 0),
        // 旧库遗留死列：存在时必须可被显式列名 INSERT 安全跳过——
        // INTEGER、NOT NULL、DEFAULT 0、非主键；形状不符仍拒绝。
        ("jumped", "INTEGER", true, Some("0"), 0),
    ] {
        if let Some(col) = columns.iter().find(|c| c.0 == name) {
            if !col.1.eq_ignore_ascii_case(ty)
                || col.2 != (if required { 1 } else { 0 })
                || col.3.as_deref() != default
                || col.4 != pk
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
        }
    }
    for (name, definition) in [
        ("action_id", "TEXT"),
        ("identity_source", "TEXT NOT NULL DEFAULT 'unknown'"),
        ("frozen_reason", "TEXT"),
        ("compat_delivery", "TEXT"),
        ("dispatch_hold", "TEXT"),
    ] {
        if !columns.iter().any(|col| col.0 == name) {
            conn.execute_batch(&format!(
                "ALTER TABLE main.inject_queue ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    Ok(())
}

/// Task 7a：旧库 **OpenCode** 兼容行（无 actionId）没有“未出手”证据。
///
/// `compat_delivery` 是本次新增的可空列：新行入队时显式写 `'ready'`，因此
/// 迁移时该列仍为 NULL 的 pending 行只可能是旧版本写入的行。旧版本可能已完成
/// 终端注入但 mark_sent/mark_failed 吞错，无法证明未出手——一律冻结为
/// `legacy_unknown`，保持可核对/计入未决，但绝不作为可派发行。已结算终态行
/// （sent_at / failed_reason 非空）原样保留；managed 行走自己的仲裁/原目标冻结
/// 路径，不在这里处理。
///
/// **跨工具隔离（2026-12-03 裁决）**：冻结只针对 `agent_type='opencode'` 的真实
/// 行。其它 CLI 本任务前没有 actionId/仲裁/兼容投递概念，HEAD 的旧 pending 会按
/// 原选取规则派发；不得因本分支新增的列把它们批量冻结。本分支 guard 已经写下的
/// `frozen_reason`（含 `compat_dispatching:*`/`legacy_unknown`）一律不在这里解冻。
fn freeze_legacy_compat_pending_in_tx(tx: &Connection) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE main.inject_queue
         SET frozen_reason = 'legacy_unknown'
         WHERE id > 0
           AND sent_at IS NULL AND failed_reason IS NULL AND frozen_reason IS NULL
           AND compat_delivery IS NULL
           AND action_id IS NULL
           AND agent_type COLLATE BINARY = 'opencode'
           AND identity_source COLLATE BINARY IN ('unknown','no_id')
           AND NOT EXISTS (
               SELECT 1 FROM main.opencode_action_arbitration a
               WHERE a.legacy_queue_id = main.inject_queue.id)",
        [],
    )
}

/// 升级期物化独立 `dispatch_hold`（2026-12-03 裁决）：
///
/// 仅当 **已验证形状** 的 `main.opencode_action_arbitration` 中存在
/// `typeof(legacy_queue_id)='integer' AND legacy_queue_id > 0` 的精确引用，且被引用的
/// 真实队列行不是该仲裁行对应的合法 managed OpenCode 配对时，才给该行写入
/// `dispatch_hold='legacy_arbitration_ref'`。
///
/// 覆盖：错标普通工具行、身份/动作/设备/会话矛盾、重复引用、reserved/dispatching/
/// unconfirmed 等任何状态指向非合法配对。只加 hold，不改 agent_type/content/
/// identity_source/action_id/frozen_reason/终态；已有 hold 不覆盖（只增不清）。
/// 返回本次新增 hold 的行数。
const ARBITRATION_REF_HOLD_PREDICATE: &str = "q.id > 0 AND q.dispatch_hold IS NULL \
    AND EXISTS ( \
        SELECT 1 FROM main.opencode_action_arbitration a \
        WHERE a.legacy_queue_id = q.id \
          AND typeof(a.legacy_queue_id) = 'integer' \
          AND a.legacy_queue_id > 0 \
          AND NOT ( \
              a.channel = 'legacy' \
              AND q.agent_type COLLATE BINARY = 'opencode' \
              AND q.identity_source COLLATE BINARY = 'managed' \
              AND typeof(q.action_id) = 'text' AND q.action_id <> '' \
              AND q.action_id COLLATE BINARY = a.action_id \
              AND q.device_id COLLATE BINARY = a.device_id \
              AND q.session_id COLLATE BINARY = a.session_id \
              AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a2 \
                   WHERE a2.legacy_queue_id = q.id) = 1 \
          ) \
    )";

fn materialize_arbitration_ref_holds_in_tx(tx: &Connection) -> rusqlite::Result<usize> {
    // 共享 inject_queue 的写不变量：先算应命中行数，再 UPDATE；任何 RAISE(IGNORE)
    // 或触发器导致的少写/多写都按普通迁移错误 Fatal，不得伪装成 OpenCode Shape。
    let expected: i64 = tx.query_row(
        &format!("SELECT COUNT(*) FROM main.inject_queue q WHERE {ARBITRATION_REF_HOLD_PREDICATE}"),
        [],
        |row| row.get(0),
    )?;
    let changed = tx.execute(
        &format!(
            "UPDATE main.inject_queue AS q SET dispatch_hold = 'legacy_arbitration_ref' WHERE {ARBITRATION_REF_HOLD_PREDICATE}"
        ),
        [],
    )?;
    if changed as i64 != expected {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(changed)
}
/// `(device_id, session_id, action_id)` 唯一）。
///
/// 顺序约束：对 `opencode_action_arbitration` 的回指 FK 必须在旧三态仲裁表
/// 重建**之后**创建；`schema::init` 早于 `migration::migrate`，提前建表会让
/// 重建的 incoming-FK 守卫拒绝迁移。本函数因此只在 migrate 中调用。
///
/// 数据纪律：原目标只 INSERT，不 UPDATE/REPLACE；不设级联删除；历史缺目标行
/// 分别冻结（未发 = `legacy_target_missing`，可能已提交 = `legacy_unknown`），
/// 已确认终态保持原样，坏关联只跳过本行且不伤旁行。
pub fn ensure_opencode_legacy_targets(conn: &Connection) -> rusqlite::Result<()> {
    use rusqlite::{Transaction, TransactionBehavior};
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    ensure_opencode_legacy_targets_in_tx(&tx)?;
    tx.commit()
}

/// 同事务内核；migrate 在单个 IMMEDIATE 事务中调用，失败整体回滚。
fn ensure_opencode_legacy_targets_in_tx(tx: &Connection) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let parents: i64 = tx.query_row(
        "SELECT (SELECT COUNT(*) FROM main.sqlite_schema WHERE type='table' AND name='opencode_action_arbitration' COLLATE NOCASE) \
              * (SELECT COUNT(*) FROM main.sqlite_schema WHERE type='table' AND name='inject_queue' COLLATE NOCASE)",
        [],
        |row| row.get(0),
    )?;
    if parents == 0 {
        return Ok(());
    }
    // 上一轮设计挂在父仲裁表上的缺目标通知触发器已废弃：它们引用了可能缺席的
    // 伴表，且会干扰父表 DML。这里按全局名称+对象类型显式清理；同名索引/视图
    // 是 OpenCode 独占形状异常，不能靠 DROP TRIGGER IF EXISTS 变成 Fatal。
    for (name, expected_host) in [
        (
            "opencode_legacy_target_missing_insert",
            "opencode_action_arbitration",
        ),
        (
            "opencode_legacy_target_missing_update",
            "opencode_action_arbitration",
        ),
        (
            "opencode_legacy_targets_immutable",
            "opencode_legacy_targets",
        ),
    ] {
        let object: Option<(String, String)> = tx
            .query_row(
                "SELECT type, tbl_name FROM main.sqlite_schema WHERE name = ?1 COLLATE NOCASE",
                [name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match object
            .as_ref()
            .map(|(kind, table)| (kind.as_str(), table.as_str()))
        {
            Some(("trigger", table)) if table.eq_ignore_ascii_case(expected_host) => {
                tx.execute(&format!("DROP TRIGGER IF EXISTS main.{name}"), [])?;
            }
            Some(_) => {
                return Err(shape_invalid(
                    "legacy target cleanup name occupied by wrong host/type",
                ))
            }
            None => {}
        }
    }
    let target_kind: Option<String> = tx
        .query_row(
            "SELECT type FROM main.sqlite_schema WHERE name = 'opencode_legacy_targets' COLLATE NOCASE",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match target_kind.as_deref() {
        Some("table") => {}
        Some(_) => {
            return Err(shape_invalid(
                "legacy targets name occupied by non-table object",
            ))
        }
        None => {
            tx.execute_batch(
                "CREATE TABLE main.opencode_legacy_targets (
            queue_id INTEGER PRIMARY KEY,
            device_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            action_id TEXT NOT NULL,
            service_id TEXT NOT NULL,
            runtime_pid INTEGER NOT NULL,
            runtime_started_at_ms INTEGER NOT NULL,
            service_creation INTEGER NOT NULL,
            window_pid INTEGER NOT NULL,
            window_started_at_ms INTEGER NOT NULL,
            window_creation INTEGER NOT NULL,
            window_boot TEXT,
            launch_form TEXT NOT NULL,
            topology TEXT NOT NULL,
            directory TEXT NOT NULL,
            project_id TEXT,
            route_state TEXT,
            route_version INTEGER,
            UNIQUE (device_id, session_id, action_id),
            FOREIGN KEY (queue_id) REFERENCES inject_queue(id) ON DELETE RESTRICT,
            FOREIGN KEY (device_id, session_id, action_id)
                REFERENCES opencode_action_arbitration(device_id, session_id, action_id)
                ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED
        )",
            )?;
        }
    }
    ensure_opencode_legacy_targets_shape(tx)?;
    // 唯一安全面放在伴表自身：
    // * BEFORE UPDATE / DELETE 一律 ABORT（不可变、不可删除、REPLACE 的隐式
    //   DELETE 也会被拦）；
    // * BEFORE INSERT 只允许“真实 queue_id + 完整三元组”首次落地，重复
    //   queue_id 或重复三元组直接 ABORT（不依赖 FK/UNIQUE/recursive_triggers）。
    // 引用表显式 main 限定，TEMP 同名对象不能冒充。
    tx.execute_batch(
        "DROP TRIGGER IF EXISTS main.opencode_legacy_targets_no_update;
        CREATE TRIGGER main.opencode_legacy_targets_no_update
        BEFORE UPDATE ON main.opencode_legacy_targets
        BEGIN
            SELECT RAISE(ABORT, 'opencode_legacy_targets is immutable');
        END;
        DROP TRIGGER IF EXISTS main.opencode_legacy_targets_no_delete;
        CREATE TRIGGER main.opencode_legacy_targets_no_delete
        BEFORE DELETE ON main.opencode_legacy_targets
        BEGIN
            SELECT RAISE(ABORT, 'opencode_legacy_targets is immutable');
        END;
        DROP TRIGGER IF EXISTS main.opencode_legacy_targets_guard_insert;
        CREATE TRIGGER main.opencode_legacy_targets_guard_insert
        BEFORE INSERT ON main.opencode_legacy_targets
        WHEN EXISTS (
                SELECT 1 FROM main.opencode_legacy_targets t
                WHERE t.queue_id = NEW.queue_id
                   OR (t.device_id COLLATE BINARY = NEW.device_id
                       AND t.session_id COLLATE BINARY = NEW.session_id
                       AND t.action_id COLLATE BINARY = NEW.action_id))
          OR NOT EXISTS (
                SELECT 1 FROM main.inject_queue q
                WHERE q.id = NEW.queue_id
                  AND q.agent_type COLLATE BINARY = 'opencode'
                  AND q.identity_source COLLATE BINARY = 'managed'
                  AND typeof(q.action_id) = 'text' AND q.action_id <> ''
                  AND q.action_id COLLATE BINARY = NEW.action_id
                  AND q.device_id COLLATE BINARY = NEW.device_id
                  AND q.session_id COLLATE BINARY = NEW.session_id
                  AND q.sent_at IS NULL AND q.failed_reason IS NULL)
          OR NOT EXISTS (
                SELECT 1 FROM main.opencode_action_arbitration a
                WHERE a.device_id COLLATE BINARY = NEW.device_id
                  AND a.session_id COLLATE BINARY = NEW.session_id
                  AND a.action_id COLLATE BINARY = NEW.action_id
                  AND a.channel = 'legacy'
                  AND a.legacy_queue_id = NEW.queue_id
                  AND a.state = 'reserved'
                  AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a2
                       WHERE a2.legacy_queue_id = NEW.queue_id) = 1)
        BEGIN
            SELECT RAISE(ABORT, 'opencode_legacy_targets insert refused');
        END;",
    )?;
    // 待发行回填：阶段 1 只映射已发送行（sent_at>0 → submitted）；仍 pending 且
    // 与 legacy 仲裁 1:1 对位（设备/会话全等、action_id 未冲突）的行在此补齐
    // action_id + managed 身份，使后续缺证冻结与 DAO 认领能按真实身份对位；
    // 坏关联（冲突/重复引用/非整数指针）保持原样，由 hold/冻结面保守处理。
    tx.execute(
        "UPDATE main.inject_queue AS q
         SET action_id = (
             SELECT a.action_id FROM main.opencode_action_arbitration a
             WHERE a.channel = 'legacy'
               AND typeof(a.legacy_queue_id) = 'integer' AND a.legacy_queue_id = q.id
               AND typeof(a.action_id) = 'text' AND a.action_id <> ''
               AND a.device_id COLLATE BINARY = q.device_id
               AND a.session_id COLLATE BINARY = q.session_id),
             identity_source = 'managed'
         WHERE q.id > 0 AND q.sent_at IS NULL AND q.failed_reason IS NULL
           AND q.agent_type COLLATE BINARY = 'opencode'
           AND q.identity_source COLLATE BINARY IN ('unknown', 'managed')
           AND (q.action_id IS NULL OR q.action_id = '')
           AND EXISTS (
               SELECT 1 FROM main.opencode_action_arbitration a
               WHERE a.channel = 'legacy'
                 AND typeof(a.legacy_queue_id) = 'integer' AND a.legacy_queue_id = q.id
                 AND typeof(a.action_id) = 'text' AND a.action_id <> ''
                 AND a.device_id COLLATE BINARY = q.device_id
                 AND a.session_id COLLATE BINARY = q.session_id
                 AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a2
                      WHERE a2.legacy_queue_id = q.id) = 1)",
        [],
    )?;
    // 缺可靠原目标的历史行：可能已提交（dispatching，无发送证据）先降为
    // unconfirmed 并冻结 `legacy_unknown`；未发行（reserved）冻结
    // `legacy_target_missing`。只处理证据/身份可对位的行，坏关联保持原样。
    tx.execute(
        "UPDATE main.opencode_action_arbitration AS a SET state = 'unconfirmed'
         WHERE a.channel = 'legacy' AND a.state = 'dispatching'
           AND typeof(a.legacy_queue_id) = 'integer' AND a.legacy_queue_id > 0
           AND typeof(a.action_id) = 'text' AND a.action_id <> ''
           AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a2
                WHERE a2.legacy_queue_id = a.legacy_queue_id) = 1
           AND NOT EXISTS (
               SELECT 1 FROM main.opencode_legacy_targets t
               WHERE t.queue_id = a.legacy_queue_id
                 AND t.device_id COLLATE BINARY = a.device_id
                 AND t.session_id COLLATE BINARY = a.session_id
                 AND t.action_id COLLATE BINARY = a.action_id)
           AND EXISTS (
               SELECT 1 FROM main.inject_queue q
               WHERE q.id = a.legacy_queue_id
                 AND q.agent_type COLLATE BINARY = 'opencode'
                 AND q.identity_source COLLATE BINARY IN ('unknown','managed')
                 AND q.device_id COLLATE BINARY = a.device_id
                 AND q.session_id COLLATE BINARY = a.session_id
                 AND q.sent_at IS NULL AND q.failed_reason IS NULL
                 AND (q.action_id IS NULL OR (typeof(q.action_id) = 'text' AND q.action_id <> '' AND q.action_id COLLATE BINARY = a.action_id)))",
        [],
    )?;
    tx.execute(
        "UPDATE main.inject_queue AS q SET frozen_reason = 'legacy_unknown'
         WHERE q.frozen_reason IS NULL AND q.sent_at IS NULL AND q.failed_reason IS NULL
           AND q.agent_type COLLATE BINARY = 'opencode'
           AND q.identity_source COLLATE BINARY IN ('unknown','managed')
           AND EXISTS (
               SELECT 1 FROM main.opencode_action_arbitration a
               WHERE a.channel = 'legacy' AND a.state = 'unconfirmed'
                 AND typeof(a.legacy_queue_id) = 'integer' AND a.legacy_queue_id = q.id
                 AND typeof(a.action_id) = 'text' AND a.action_id <> ''
                 AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a2
                      WHERE a2.legacy_queue_id = q.id) = 1
                 AND a.device_id COLLATE BINARY = q.device_id
                 AND a.session_id COLLATE BINARY = q.session_id
                 AND (q.action_id IS NULL OR (typeof(q.action_id) = 'text' AND q.action_id <> '' AND q.action_id COLLATE BINARY = a.action_id))
                 AND NOT EXISTS (
                     SELECT 1 FROM main.opencode_legacy_targets t
                     WHERE t.queue_id = a.legacy_queue_id
                       AND t.device_id COLLATE BINARY = a.device_id
                       AND t.session_id COLLATE BINARY = a.session_id
                       AND t.action_id COLLATE BINARY = a.action_id))",
        [],
    )?;
    tx.execute(
        "UPDATE main.inject_queue AS q SET frozen_reason = 'legacy_target_missing'
         WHERE q.frozen_reason IS NULL AND q.sent_at IS NULL AND q.failed_reason IS NULL
           AND q.agent_type COLLATE BINARY = 'opencode'
           AND q.identity_source COLLATE BINARY IN ('unknown','managed')
           AND EXISTS (
               SELECT 1 FROM main.opencode_action_arbitration a
               WHERE a.channel = 'legacy' AND a.state = 'reserved'
                 AND typeof(a.legacy_queue_id) = 'integer' AND a.legacy_queue_id = q.id
                 AND typeof(a.action_id) = 'text' AND a.action_id <> ''
                 AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a2
                      WHERE a2.legacy_queue_id = q.id) = 1
                 AND a.device_id COLLATE BINARY = q.device_id
                 AND a.session_id COLLATE BINARY = q.session_id
                 AND (q.action_id IS NULL OR (typeof(q.action_id) = 'text' AND q.action_id <> '' AND q.action_id COLLATE BINARY = a.action_id))
                 AND NOT EXISTS (
                     SELECT 1 FROM main.opencode_legacy_targets t
                     WHERE t.queue_id = a.legacy_queue_id
                       AND t.device_id COLLATE BINARY = a.device_id
                       AND t.session_id COLLATE BINARY = a.session_id
                       AND t.action_id COLLATE BINARY = a.action_id))",
        [],
    )?;
    Ok(())
}

/// 伴表形状守卫：只接受本实现发布过的受控投影。
///
/// 显式固定 main：系统表查 `main.sqlite_schema`，PRAGMA 一律带 `'main'`；TEMP
/// 同名对象不能冒充。校验 rowid 别名、`table_xinfo` 隐藏/生成列、非 partial 的
/// BINARY 三元组唯一索引、两条完整 FK（含列映射与 ON DELETE RESTRICT）以及列名/
/// 类型/NOT NULL/默认值/PK 顺序。FK 是否启用不影响本校验，也不把它当唯一防线。
fn ensure_opencode_legacy_targets_shape(conn: &Connection) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let object_type: Option<String> = conn
        .query_row(
            "SELECT type FROM main.sqlite_schema WHERE name='opencode_legacy_targets' COLLATE NOCASE",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if object_type.as_deref() != Some("table") {
        return Err(shape_invalid("opencode shape guard"));
    }
    // queue_id INTEGER PRIMARY KEY 必须是 rowid 别名：先用 table_list 识别
    // WITHOUT ROWID（专属形状异常），不靠 rowid prepare 先抛普通 SQL 错误；
    // `INTEGER PRIMARY KEY DESC` 会生成独立 pk 索引，必须拒绝。
    if table_without_rowid(conn, "opencode_legacy_targets")? {
        return Err(shape_invalid("legacy targets table is WITHOUT ROWID"));
    }
    conn.prepare("SELECT rowid FROM main.opencode_legacy_targets LIMIT 0")?;
    let pk_indexes: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_index_list('opencode_legacy_targets','main') WHERE origin='pk'",
        [],
        |row| row.get(0),
    )?;
    if pk_indexes != 0 {
        return Err(shape_invalid("opencode shape guard"));
    }
    let columns: Vec<(String, String, i64, Option<String>, i64, i64)> = {
        let mut stmt = conn.prepare("SELECT name,type,\"notnull\",dflt_value,pk,hidden FROM pragma_table_xinfo('opencode_legacy_targets','main')")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let expected = [
        ("queue_id", "INTEGER", 0i64, 1i64),
        ("device_id", "TEXT", 1, 0),
        ("session_id", "TEXT", 1, 0),
        ("action_id", "TEXT", 1, 0),
        ("service_id", "TEXT", 1, 0),
        ("runtime_pid", "INTEGER", 1, 0),
        ("runtime_started_at_ms", "INTEGER", 1, 0),
        ("service_creation", "INTEGER", 1, 0),
        ("window_pid", "INTEGER", 1, 0),
        ("window_started_at_ms", "INTEGER", 1, 0),
        ("window_creation", "INTEGER", 1, 0),
        ("window_boot", "TEXT", 0, 0),
        ("launch_form", "TEXT", 1, 0),
        ("topology", "TEXT", 1, 0),
        ("directory", "TEXT", 1, 0),
        ("project_id", "TEXT", 0, 0),
        ("route_state", "TEXT", 0, 0),
        ("route_version", "INTEGER", 0, 0),
    ];
    if columns.len() != expected.len() || columns.iter().filter(|c| c.4 != 0).count() != 1 {
        return Err(shape_invalid("opencode shape guard"));
    }
    for (index, (name, ty, notnull, pk)) in expected.iter().enumerate() {
        let (actual_name, actual_ty, actual_notnull, actual_default, actual_pk, hidden) =
            &columns[index];
        if actual_name.as_str() != *name
            || !actual_ty.eq_ignore_ascii_case(ty)
            || *actual_notnull != *notnull
            || *actual_pk != *pk
            || *hidden != 0
            || actual_default.is_some()
        {
            return Err(shape_invalid("opencode shape guard"));
        }
    }
    // 唯一索引只允许三元组这一个（含 partial 在内全部计入）：额外唯一键会给
    // REPLACE/UPSERT 提供破坏旧目标的冲突面。
    let unique_indexes: Vec<(String, i64)> = {
        let mut stmt = conn.prepare(
            "SELECT name,partial FROM pragma_index_list('opencode_legacy_targets','main') WHERE \"unique\"=1",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if unique_indexes.len() != 1 || unique_indexes[0].1 != 0 {
        return Err(shape_invalid("opencode shape guard"));
    }
    {
        let name = &unique_indexes[0].0;
        let mut columns = conn.prepare(
            "SELECT name,coll,key FROM pragma_index_xinfo(?1,'main') WHERE key=1 ORDER BY seqno",
        )?;
        let values: Vec<(String, String, i64)> = columns
            .query_map([name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let keys: Vec<(String, String)> = values
            .into_iter()
            .map(|(name, coll, _)| (name, coll))
            .collect();
        let expected_keys = vec![
            ("device_id".to_string(), "BINARY".to_string()),
            ("session_id".to_string(), "BINARY".to_string()),
            ("action_id".to_string(), "BINARY".to_string()),
        ];
        if keys != expected_keys {
            return Err(shape_invalid("opencode shape guard"));
        }
    }
    type ForeignKeyRow = (i64, i64, String, String, String, String, String, String);
    let fks: Vec<ForeignKeyRow> = {
        let mut stmt = conn.prepare("SELECT id,seq,\"table\",\"from\",\"to\",on_update,on_delete,match FROM pragma_foreign_key_list('opencode_legacy_targets','main') ORDER BY id,seq")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    // 只允许两条 FK、共 4 行；任何额外 FK 或其它引用表都拒绝。
    if fks.len() != 4 {
        return Err(shape_invalid("opencode shape guard"));
    }
    let queue_fks: Vec<&ForeignKeyRow> = fks
        .iter()
        .filter(|row| row.2.eq_ignore_ascii_case("inject_queue"))
        .collect();
    let arbitration_fks: Vec<&ForeignKeyRow> = fks
        .iter()
        .filter(|row| row.2.eq_ignore_ascii_case("opencode_action_arbitration"))
        .collect();
    if queue_fks.len() != 1 || arbitration_fks.len() != 3 {
        return Err(shape_invalid("opencode shape guard"));
    }
    let queue_fk = queue_fks[0];
    if queue_fk.3 != "queue_id"
        || queue_fk.4 != "id"
        || !queue_fk.5.eq_ignore_ascii_case("NO ACTION")
        || !queue_fk.6.eq_ignore_ascii_case("RESTRICT")
        || !queue_fk.7.eq_ignore_ascii_case("NONE")
        || queue_fk.0 == arbitration_fks[0].0
    {
        return Err(shape_invalid("opencode shape guard"));
    }
    for (seq, name) in [(0i64, "device_id"), (1, "session_id"), (2, "action_id")] {
        let fk = arbitration_fks
            .iter()
            .find(|row| row.1 == seq)
            .ok_or(shape_invalid("opencode shape guard"))?;
        if fk.3 != name
            || fk.4 != name
            || !fk.5.eq_ignore_ascii_case("NO ACTION")
            || !fk.6.eq_ignore_ascii_case("RESTRICT")
            || !fk.7.eq_ignore_ascii_case("NONE")
        {
            return Err(shape_invalid("opencode shape guard"));
        }
    }
    Ok(())
}

/// OpenCode 独占对象的迁移故障分类（2026-12-03 裁决）：
/// - `Shape`：仅带 [`OPENCODE_SHAPE_MARKER`] 内部标记的显式形状守卫拒绝，可归因到
///   OpenCode 独占对象 → 局部禁用旧路，不删对象、不拖垮共享初始化；
/// - `Fatal`：其它 SQLite 错误（CORRUPT/NOTADB/IO、共享表列缺失、约束故障等）
///   一律上抛，由连接初始化按 `DB_INIT_FATAL` 处理，绝不吞。
enum OpenCodeMigrationFault {
    Shape(String),
    Fatal(String),
}

fn classify_opencode_step<T>(
    step: &'static str,
    result: rusqlite::Result<T>,
) -> Result<T, OpenCodeMigrationFault> {
    result.map_err(|e| match opencode_shape_detail(&e) {
        Some(detail) => OpenCodeMigrationFault::Shape(format!("{step}: {detail}")),
        None => OpenCodeMigrationFault::Fatal(format!("{step}: {e}")),
    })
}

/// OpenCode outbox/native 专属表与索引（2026-12-03）：索引不得在 schema 主批
/// 对未验证表执行。这里先按 main.sqlite_schema type 与索引所需列做专属形状校验，
/// 非表/缺列/索引名被非 index 占用 → 专属 Shape；其它 SQL/IO 错误仍 Fatal。
/// **重绑证据表完整形状校验**（迁移与运行时共用同一实现）。
///
/// 判据（全部按真实 DDL 读回，不凭印象假设）：
/// * 必须是 `main` 的**普通 rowid 表**（排除视图/虚拟表/影表/WITHOUT ROWID）；
/// * 八列按**列名**齐全、无多余可见列、无生成/隐藏列、类型匹配；除主键外
///   全部 `NOT NULL` 且非 PK；主键列 `pk=1`（`TEXT PRIMARY KEY` 不隐含 NOT NULL，
///   故 notnull 接受 0/1）；
/// * 唯一索引恰一个、`origin='pk'`、非 partial、单键 `rebind_action_id`，
///   且该键的 **collation 必须是 BINARY**（NOCASE 会把大小写不同的 id 折叠成
///   同一键，导致证据被覆盖）。
///
/// 形状不符返回带 Shape 标记的错误（可由调用方归类为「局部禁用」）；查询本身
/// 的 SQLite 错误原样传播，不伪装成形状问题。
pub(crate) fn ensure_opencode_rebind_evidence_shape(conn: &Connection) -> rusqlite::Result<()> {
    const EVIDENCE_COLUMNS: [(&str, &str); 8] = [
        ("rebind_action_id", "TEXT"),
        ("source_action_id", "TEXT"),
        ("format_version", "INTEGER"),
        ("source_frozen_json", "TEXT"),
        ("source_frozen_sha256", "TEXT"),
        ("queued_frozen_json", "TEXT"),
        ("queued_frozen_sha256", "TEXT"),
        ("created_at", "INTEGER"),
    ];
    let tx = conn;
    // 表不存在 / 被非普通表占用 → Shape（不是真实 SQL 错误）。这样运行时探针
    // 在缺表时得到「不可用」，而不是把 `QueryReturnedNoRows` 当 Fatal 抛出。
    match main_object_kind(tx, "opencode_rebind_evidence")? {
        Some(kind) if kind.eq_ignore_ascii_case("table") => {}
        Some(_) => {
            return Err(shape_invalid(
                "rebind evidence object name occupied by non-table",
            ))
        }
        None => return Err(shape_invalid("rebind evidence table missing")),
    }
    if table_without_rowid(tx, "opencode_rebind_evidence")? {
        return Err(shape_invalid("rebind evidence table is WITHOUT ROWID"));
    }
    // 按**列名**校验而不是位置：列顺序、内联/表级 PRIMARY KEY、引号风格都属
    // 语义等价的合法写法，不得误拒本实现既可能遇到的合法表。要求：八列齐全、
    // 无多余可见列、无生成/隐藏列、类型匹配；除主键外全部 NOT NULL。
    let columns: Vec<(String, String, i64, i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT name,type,\"notnull\",pk,hidden FROM pragma_table_xinfo('opencode_rebind_evidence','main')",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let visible: Vec<(String, String, i64, i64, i64)> =
        columns.iter().filter(|c| c.4 == 0).cloned().collect();
    if visible.len() != EVIDENCE_COLUMNS.len() || columns.iter().any(|c| c.4 != 0) {
        return Err(shape_invalid(
            "rebind evidence table has unexpected or hidden columns",
        ));
    }
    for (name, ty) in EVIDENCE_COLUMNS {
        let Some((_, actual_ty, actual_notnull, actual_pk, _)) =
            visible.iter().find(|c| c.0.eq_ignore_ascii_case(name))
        else {
            return Err(shape_invalid("rebind evidence table missing column"));
        };
        if !actual_ty.eq_ignore_ascii_case(ty) {
            return Err(shape_invalid("rebind evidence table column type mismatch"));
        }
        if name == "rebind_action_id" {
            // TEXT PRIMARY KEY：pk=1 即可；notnull 由真实 DDL 决定，不假设
            // （普通 rowid 表不隐含 NOT NULL，语义等价合法表可能是 0）。
            if *actual_pk != 1 || !(*actual_notnull == 0 || *actual_notnull == 1) {
                return Err(shape_invalid(
                    "rebind evidence primary key column shape mismatch",
                ));
            }
        } else if *actual_pk != 0 || *actual_notnull != 1 {
            return Err(shape_invalid(
                "rebind evidence required column must be NOT NULL non-key",
            ));
        }
    }
    // 主键必须真实唯一：存在且仅存在一个 origin='pk' 的索引，键列恰为
    // rebind_action_id，且所有唯一索引只有这一个（额外唯一键会提供
    // REPLACE/UPSERT 覆盖面）。
    let unique_indexes: Vec<(String, i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT name,partial,origin FROM pragma_index_list('opencode_rebind_evidence','main') WHERE \"unique\"=1",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if unique_indexes.len() != 1 {
        return Err(shape_invalid(
            "rebind evidence table must have exactly one unique index",
        ));
    }
    let (index_name, partial, origin) = &unique_indexes[0];
    if *partial != 0 || !origin.eq_ignore_ascii_case("pk") {
        return Err(shape_invalid(
            "rebind evidence unique index is not the plain primary key",
        ));
    }
    // **既有表的主键 collation 必须逐项校验**：新建表的 DDL 写 `COLLATE BINARY`
    // 只约束新库；兼容旧表可能被建成 `NOCASE`（或其它 collation），那会把
    // 大小写不同的 action id 折叠成同一键，导致证据被覆盖。这里从
    // `pragma_index_xinfo` 读回真实 collation 并要求为 BINARY。
    let keys: Vec<(String, i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT name,key,coll FROM pragma_index_xinfo(?1,'main') WHERE key=1 ORDER BY seqno",
        )?;
        let rows = stmt.query_map([index_name], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if keys.len() != 1 || !keys[0].0.eq_ignore_ascii_case("rebind_action_id") || keys[0].1 != 1 {
        return Err(shape_invalid(
            "rebind evidence primary key is not the single action id",
        ));
    }
    // `pragma_index_xinfo.coll` 对非表达式列给出列/索引的 collation 名。
    if !keys[0].2.eq_ignore_ascii_case("BINARY") {
        return Err(shape_invalid(
            "rebind evidence primary key collation is not BINARY",
        ));
    }
    Ok(())
}

fn ensure_opencode_native_objects_in_tx(tx: &Connection) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let table_checks: [(&str, &[&str]); 5] = [
        ("opencode_outbox", &["session_id", "seq"]),
        (
            "opencode_native_creates",
            &["session_id", "device_id", "record_json"],
        ),
        (
            "opencode_native_actions",
            &[
                "session_id",
                "state",
                "device_id",
                "action_id",
                "operation",
                "reason_code",
            ],
        ),
        ("opencode_native_claims", &["session_id"]),
        (
            "opencode_native_create_status",
            &[
                "device_id",
                "request_id",
                "state",
                "intent_sha256",
                "session_id",
                "window_identity",
                "detail",
                "updated_at",
            ],
        ),
    ];
    for (table, columns) in table_checks {
        // 虚拟表在 `sqlite_schema.type` 里也写作 `table`；必须用 `pragma_table_list`
        // 的 type 精确区分，否则同名虚表会被当成合法普通表放行。
        match main_object_kind(tx, table)? {
            Some(kind) if kind.eq_ignore_ascii_case("table") => {}
            Some(_) => {
                return Err(shape_invalid(
                    "native/outbox object name occupied by non-table",
                ))
            }
            None => return Err(shape_invalid("native/outbox table missing")),
        }
        for column in columns {
            // 缺列 = 形状问题（Shape）；查询本身失败必须原样上抛（Fatal）。
            if !column_status(tx, table, column)? {
                return Err(shape_invalid("native/outbox table missing index column"));
            }
        }
    }
    // T4（A04）、T6（A09）与 WP-6（7B B12）增量列迁移：仅对 OpenCode 专属表追加可空列，
    // 幂等、不重置暂停态/修订号/占用，且绝不修改 WindowsSendBinding JSON 字节。
    let additive_columns: [(&str, &str, &str); 13] = [
        ("opencode_outbox", "frozen_target_json", "TEXT"),
        ("opencode_outbox", "frozen_scope", "TEXT"),
        ("opencode_outbox", "frozen_route_version", "INTEGER"),
        ("opencode_outbox", "frozen_contract_sha256", "TEXT"),
        ("opencode_outbox", "frozen_object_revision", "TEXT"),
        ("opencode_outbox", "frozen_capability_revision", "TEXT"),
        ("opencode_outbox", "previous_turn_id", "TEXT"),
        ("opencode_outbox", "started_turn_id", "TEXT"),
        ("opencode_outbox", "turn_terminal_evidence", "TEXT"),
        ("opencode_outbox", "attribution_track", "TEXT"),
        ("opencode_native_actions", "capability_revision", "TEXT"),
        ("opencode_native_actions", "object_revision", "TEXT"),
        ("opencode_native_actions", "attribution_track", "TEXT"),
    ];
    for (table, column, sql_type) in additive_columns {
        if !column_status(tx, table, column)? {
            tx.execute_batch(&format!(
                "ALTER TABLE main.{table} ADD COLUMN {column} {sql_type}"
            ))?;
        }
    }
    // D24：旧行没有可信的上游归属或派发次序。只加可空伴随列，不推算或回填。
    for (column, kind) in [
        ("upstream_v1", "TEXT"),
        ("dispatch_seq_v1", "INTEGER"),
        ("dispatch_busy_v1", "INTEGER"),
        ("device_gap_v1", "INTEGER"),
    ] {
        if !column_status(tx, "opencode_outbox", column)? {
            tx.execute_batch(&format!(
                "ALTER TABLE main.opencode_outbox ADD COLUMN {column} {kind}"
            ))?;
            // 仅首次加列时保留已有逐窗队列的升级基线。无逐窗证据、旧预留和
            // 后续缺损的 NULL 不推算。原窗归属、契约、设备和回合门仍须逐项通过。
            if column == "device_gap_v1" {
                tx.execute(
                    "UPDATE main.opencode_outbox SET device_gap_v1=0
                     WHERE frozen_scope IS NOT NULL AND command_json IS NOT NULL
                       AND EXISTS (SELECT 1 FROM main.opencode_native_actions a
                           WHERE a.action_id=opencode_outbox.action_id AND a.state='queued')",
                    [],
                )?;
            }
        }
        let valid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_xinfo('opencode_outbox','main')
             WHERE name=?1 AND upper(type)=?2 AND [notnull]=0 AND pk=0 AND hidden=0 AND dflt_value IS NULL)",
            [column, kind], |r| r.get(0),
        )?;
        if !valid {
            return Err(shape_invalid("invalid OpenCode dispatch evidence column"));
        }
    }
    // 预留代次随动作成员列追加。拒绝同名错误类型或带默认值的列。
    if column_status(tx, "opencode_native_actions", "reserve_gap_v1")? && !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_xinfo('opencode_native_actions','main')
         WHERE name='reserve_gap_v1' AND upper(type)='INTEGER' AND [notnull]=0 AND pk=0 AND hidden=0 AND dflt_value IS NULL)",
        [], |r| r.get::<_,bool>(0),
    )? {
        return Err(shape_invalid("invalid OpenCode reserve gap column"));
    }
    // 旧库的停止目标随动作成员列追加。已有同名异常列须在专属故障域拒绝。
    for name in [
        "stop_target_v1",
        "previous_dispatch_v1",
        "reserve_writer_v1",
    ] {
        if column_status(tx,"opencode_native_actions",name)? && !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_xinfo('opencode_native_actions','main')
         WHERE name=?1 AND upper(type)='TEXT' AND [notnull]=0 AND pk=0 AND hidden=0 AND dflt_value IS NULL)",
        [name],|r|r.get::<_,bool>(0),
    )? {
        return Err(shape_invalid("invalid OpenCode action dispatch column"));
    }
    }
    // T5（A05–A08）增量表迁移：持久反例撤销注册表，幂等创建、不重置任何既有数据。
    match main_object_kind(tx, "opencode_native_revocations")? {
        Some(kind) if kind.eq_ignore_ascii_case("table") => {}
        Some(_) => {
            return Err(shape_invalid(
                "opencode_native_revocations object name occupied by non-table",
            ));
        }
        None => {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS main.opencode_native_revocations (
                    scope_kind      TEXT NOT NULL CHECK (scope_kind IN ('operation', 'identity')),
                    platform        TEXT NOT NULL,
                    launch_form     TEXT NOT NULL,
                    tui_sha256      TEXT NOT NULL,
                    service_sha256  TEXT NOT NULL,
                    contract_sha256 TEXT NOT NULL DEFAULT '',
                    operation       TEXT NOT NULL DEFAULT '',
                    reason_code     TEXT NOT NULL,
                    created_at_ms   INTEGER NOT NULL,
                    PRIMARY KEY (scope_kind, platform, launch_form, tui_sha256, service_sha256, contract_sha256, operation)
                );",
            )?;
        }
    }
    match main_object_kind(tx, "opencode_bridge_registrations")? {
        Some(kind) if kind.eq_ignore_ascii_case("table") => {}
        Some(_) => {
            return Err(shape_invalid(
                "opencode_bridge_registrations object name occupied by non-table",
            ))
        }
        None => tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS main.opencode_bridge_registrations (
            service_pid      INTEGER NOT NULL,
            service_creation INTEGER NOT NULL,
            confirmed        TEXT,
            revision         TEXT NOT NULL,
            PRIMARY KEY (service_pid, service_creation)
        );",
        )?,
    }
    // WP-3（B6）增量表迁移：OpenCode 桥跨重启持久退役代际表，幂等创建。
    match main_object_kind(tx, "opencode_bridge_retired_incarnations")? {
        Some(kind) if kind.eq_ignore_ascii_case("table") => {}
        Some(_) => {
            return Err(shape_invalid(
                "opencode_bridge_retired_incarnations object name occupied by non-table",
            ));
        }
        None => {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS main.opencode_bridge_retired_incarnations (
                    service_pid      INTEGER NOT NULL,
                    service_creation INTEGER NOT NULL,
                    incarnation      TEXT NOT NULL,
                    retired_at_ms    INTEGER NOT NULL,
                    PRIMARY KEY (service_pid, service_creation, incarnation)
                );",
            )?;
        }
    }
    // 图2 单次状态伴表：复合主键必须恰为 (device_id, request_id) 且两列 NOT NULL。
    // 同名对象不是普通表（表检查已挡 view/virtual）或键序不符 → OpenCode Shape，
    // 该域局部禁用；读口只能得到 unknown，绝不据此给重发许可。
    {
        let mut stmt = tx.prepare(
            "SELECT name, pk, \"notnull\" FROM pragma_table_info('opencode_native_create_status','main')
             WHERE pk > 0 ORDER BY pk",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut pk = Vec::new();
        for row in rows {
            pk.push(row?);
        }
        if pk.len() != 2
            || pk[0].0 != "device_id"
            || pk[0].1 != 1
            || pk[1].0 != "request_id"
            || pk[1].1 != 2
            || pk.iter().any(|(_, _, notnull)| *notnull != 1)
        {
            return Err(shape_invalid("create status primary key layout invalid"));
        }
    }
    // 重绑替换的只读证据伴表（Task 5a，2026-12-03 架构裁决）：迁移只加表并做
    // 形状检查，不回填旧行、不推断缺证。表名被非表对象占用、列形状不符、主键
    // 不唯一/可为 NULL 重复，一律归入 OpenCode 专属 Shape（局部禁用），不拖垮
    // 共享初始化。
    //
    // 形状判据以**真实 DDL**为准，不凭印象假设：普通 rowid 表的 `TEXT PRIMARY KEY`
    // 在 SQLite 中**不隐含 NOT NULL**（`pragma_table_xinfo` 的 notnull 为 0，且
    // 历史上允许 NULL 值）。因此这里对主键列接受 notnull ∈ {0,1}，但必须
    // pk=1，并用 `pragma_index_list` 证明存在唯一的主键索引且键列恰为
    // `rebind_action_id`；其余七列一律要求 notnull=1、pk=0。
    {
        // **虚拟表/视图同名一律归 OpenCode Shape**：`sqlite_schema.type` 会把虚拟表
        // 记成 table，必须先用 `pragma_table_list` 的 type 精确区分；缺失才建表。
        // **同名 index/trigger 也不能当缺对象去建表**：`pragma_table_list` 只列
        // schema 对象里的表类，同名索引不在其中——若直接建表会撞名失败并把真实
        // 命名冲突报成 SQL 错误（Fatal）。因此缺失时必须再用 `sqlite_schema` 确认
        // 该名字在 main 里完全没被任何对象占用，才允许 CREATE。
        // 查询本身的真实 SQLite 错误原样上抛（Fatal），不降级成 Shape。
        match main_object_kind(tx, "opencode_rebind_evidence")? {
            None => {
                let occupied: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM main.sqlite_schema \
                     WHERE name COLLATE NOCASE = 'opencode_rebind_evidence'",
                    [],
                    |row| row.get(0),
                )?;
                if occupied != 0 {
                    return Err(shape_invalid(
                        "rebind evidence object name occupied by non-table",
                    ));
                }
                tx.execute_batch(
                    // 主键显式 `COLLATE BINARY`：大小写不同的 action id 是不同键，
                    // 绝不能被 NOCASE 折叠成同一行（否则重复写入会覆盖前一条证据）。
                    "CREATE TABLE IF NOT EXISTS main.opencode_rebind_evidence (
                        rebind_action_id      TEXT PRIMARY KEY COLLATE BINARY,
                        source_action_id      TEXT NOT NULL,
                        format_version        INTEGER NOT NULL,
                        source_frozen_json    TEXT NOT NULL,
                        source_frozen_sha256  TEXT NOT NULL,
                        queued_frozen_json    TEXT NOT NULL,
                        queued_frozen_sha256  TEXT NOT NULL,
                        created_at            INTEGER NOT NULL
                    );",
                )?
            }
            Some(kind) if kind.eq_ignore_ascii_case("table") => {}
            Some(_) => {
                return Err(shape_invalid(
                    "rebind evidence object name occupied by non-table",
                ))
            }
        }
        // 形状校验与运行时复用**同一实现**（列/类型/NOT NULL/主键唯一/BINARY/rowid）。
        ensure_opencode_rebind_evidence_shape(tx)?;
    }
    let indexes: [(&str, &str, &[&str], bool, &str); 7] = [
        (
            "idx_opencode_outbox_dispatch_v1",
            "opencode_outbox",
            &["upstream_v1", "dispatch_seq_v1"],
            false,
            "CREATE INDEX IF NOT EXISTS main.idx_opencode_outbox_dispatch_v1
             ON opencode_outbox(upstream_v1, dispatch_seq_v1);",
        ),
        (
            "idx_opencode_outbox_session",
            "opencode_outbox",
            &["session_id", "seq"],
            false,
            "CREATE INDEX IF NOT EXISTS main.idx_opencode_outbox_session
             ON opencode_outbox(session_id, seq);",
        ),
        (
            "idx_opencode_native_creates_session",
            "opencode_native_creates",
            &["session_id"],
            false,
            "CREATE INDEX IF NOT EXISTS main.idx_opencode_native_creates_session
             ON opencode_native_creates(session_id);",
        ),
        (
            "idx_opencode_native_creates_first_action",
            "opencode_native_creates",
            &["device_id"],
            true,
            "CREATE INDEX IF NOT EXISTS main.idx_opencode_native_creates_first_action
             ON opencode_native_creates(device_id, json_extract(record_json, '$.first_action_id'));",
        ),
        (
            "idx_opencode_native_actions_session",
            "opencode_native_actions",
            &["session_id", "state"],
            false,
            "CREATE INDEX IF NOT EXISTS main.idx_opencode_native_actions_session
             ON opencode_native_actions(session_id, state);",
        ),
        (
            "idx_opencode_native_actions_device",
            "opencode_native_actions",
            &["device_id", "action_id"],
            false,
            "CREATE INDEX IF NOT EXISTS main.idx_opencode_native_actions_device
             ON opencode_native_actions(device_id, action_id);",
        ),
        (
            "idx_opencode_native_claims_session",
            "opencode_native_claims",
            &["session_id"],
            false,
            "CREATE INDEX IF NOT EXISTS main.idx_opencode_native_claims_session
             ON opencode_native_claims(session_id);",
        ),
    ];
    for (name, table, columns, allow_expression_tail, ddl) in indexes {
        let kind: Option<String> = tx
            .query_row(
                "SELECT type FROM main.sqlite_schema WHERE name = ?1 COLLATE NOCASE",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        match kind.as_deref() {
            Some("index") => {
                if !index_definition_matches(
                    tx,
                    name,
                    table,
                    false,
                    false,
                    columns,
                    allow_expression_tail,
                )? {
                    return Err(shape_invalid("native/outbox index definition mismatch"));
                }
            }
            Some(_) => {
                return Err(shape_invalid(
                    "native/outbox index name occupied by non-index",
                ))
            }
            None => tx.execute_batch(ddl)?,
        }
    }
    Ok(())
}

/// Windows OpenCode 队列专属对象（2026-12-03）：索引/触发器不得在 schema 主批次
/// 对未验证对象执行。这里按 main.sqlite_schema 的 type/tbl_name 与 actions 表已知
/// 形状校验后建索引/触发器；非表同名对象或形状不符 = 专属 Shape，Fatal 不吞。
fn ensure_opencode_windows_queue_objects_in_tx(tx: &Connection) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    for name in [
        "opencode_windows_queue_scopes",
        "opencode_windows_queue_credentials",
        "opencode_windows_queue_actions",
    ] {
        // 同上：虚拟表在 sqlite_schema 里也是 `table`，必须按 `pragma_table_list`
        // 的 type 精确区分（同名虚表 ⇒ OpenCode Shape，局部禁用）。
        match main_object_kind(tx, name)? {
            Some(kind) if kind.eq_ignore_ascii_case("table") => {}
            Some(_) => {
                return Err(shape_invalid(
                    "windows queue object name occupied by non-table",
                ))
            }
            None => return Err(shape_invalid("windows queue table missing")),
        }
    }
    let columns: Vec<(String, String, i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT name, type, \"notnull\", pk FROM pragma_table_info('opencode_windows_queue_actions','main')",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let expected = [
        ("action_id", "TEXT", 0i64, 1i64),
        ("scope", "TEXT", 1, 0),
        ("route_version", "INTEGER", 0, 0),
    ];
    if columns.len() != expected.len() {
        return Err(shape_invalid("windows queue actions column count mismatch"));
    }
    for (index, (name, ty, notnull, pk)) in expected.iter().enumerate() {
        let (actual_name, actual_ty, actual_notnull, actual_pk) = &columns[index];
        if actual_name.as_str() != *name
            || !actual_ty.eq_ignore_ascii_case(ty)
            || *actual_notnull != *notnull
            || *actual_pk != *pk
        {
            return Err(shape_invalid("windows queue actions shape mismatch"));
        }
    }
    let index_kind: Option<String> = tx
        .query_row(
            "SELECT type FROM main.sqlite_schema WHERE name = 'idx_opencode_windows_queue_actions_scope' COLLATE NOCASE",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match index_kind.as_deref() {
        Some("index") => {
            if !index_definition_matches(
                tx,
                "idx_opencode_windows_queue_actions_scope",
                "opencode_windows_queue_actions",
                false,
                false,
                &["scope"],
                false,
            )? {
                return Err(shape_invalid(
                    "windows queue scope index definition mismatch",
                ));
            }
        }
        Some(_) => {
            return Err(shape_invalid(
                "windows queue scope index name occupied by non-index",
            ))
        }
        None => {
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS main.idx_opencode_windows_queue_actions_scope
                 ON opencode_windows_queue_actions(scope);",
            )?;
        }
    }
    let trigger: Option<(String, String)> = tx
        .query_row(
            "SELECT type, tbl_name FROM main.sqlite_schema WHERE name = 'opencode_windows_queue_revision' COLLATE NOCASE",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match trigger
        .as_ref()
        .map(|(kind, table)| (kind.as_str(), table.as_str()))
    {
        Some(("trigger", table)) if table.eq_ignore_ascii_case("opencode_native_actions") => {}
        Some(_) => {
            return Err(shape_invalid(
                "windows queue revision trigger wrong type/host",
            ))
        }
        None => {
            for name in [
                "opencode_native_actions",
                "opencode_outbox",
                "opencode_windows_queue_scopes",
                "opencode_windows_queue_actions",
            ] {
                // 同名虚表/视图不得作为触发器引用目标：按 `pragma_table_list`
                // 的 type 精确判定（真实 SQL 错误上抛 Fatal，不降级为 Shape）。
                if !is_plain_main_table(tx, name)? {
                    return Err(shape_invalid(
                        "windows queue revision trigger referenced table missing",
                    ));
                }
            }
            tx.execute_batch(
                "CREATE TRIGGER main.opencode_windows_queue_revision
                 AFTER UPDATE OF state, reason_code ON opencode_native_actions
                 WHEN (OLD.state IS NOT NEW.state OR OLD.reason_code IS NOT NEW.reason_code)
                   AND (NEW.operation IN ('send','rebind_outbox') OR EXISTS (
                       SELECT 1 FROM opencode_outbox WHERE action_id=NEW.action_id))
                 BEGIN
                     UPDATE opencode_windows_queue_scopes SET revision=revision+1
                     WHERE scope=(SELECT scope FROM opencode_windows_queue_actions WHERE action_id=NEW.action_id);
                 END;",
            )?;
        }
    }
    Ok(())
}

/// 仲裁表守卫（索引/触发器）校验与创建，在精确 hold 独立提交之后执行。
/// 形状/宿主/定义不兼容只局部禁 OpenCode，不回滚已提交 hold。
fn ensure_opencode_arbitration_guards_in_tx(tx: &Connection) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='opencode_action_arbitration' COLLATE NOCASE)",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|value| value != 0)?;
    if !exists {
        return Ok(());
    }
    let index_kind: Option<String> = tx
        .query_row(
            "SELECT type FROM main.sqlite_schema WHERE name = 'idx_opencode_arbitration_queue' COLLATE NOCASE",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match index_kind.as_deref() {
        Some("index") => {
            if !index_definition_matches(
                tx,
                "idx_opencode_arbitration_queue",
                "opencode_action_arbitration",
                false,
                false,
                &["legacy_queue_id"],
                false,
            )? {
                return Err(shape_invalid("arbitration queue index definition mismatch"));
            }
        }
        Some(_) => {
            return Err(shape_invalid(
                "arbitration queue index name occupied by non-index",
            ))
        }
        None => {
            tx.execute_batch("CREATE INDEX IF NOT EXISTS main.idx_opencode_arbitration_queue ON opencode_action_arbitration(legacy_queue_id)")?;
        }
    }
    // 新关联只允许在创建 OpenCode 队列行的同一 IMMEDIATE 事务内写入
    // legacy_queue_id；此后禁止后绑/改指/替换/删除。历史的旧形状重建在这里
    // 完成后再建触发器，避免把触发器带进重建前的 incoming-trigger 守卫。
    // 说明：单条 SQLite 触发器**无法观察队列行的创建时刻**；下列 INSERT 守卫
    // 只表述它实际核到的条件（引用行存在、同身份 managed、未结算、未冻结、
    // 无 hold），"同一事务新建"由 DAO 在 IMMEDIATE 事务内先建队列行再 INSERT
    // 仲裁保证。并发/跨事务证明与测试需求单列，不把结构推断当同事务证明。
    // 触发器不依赖 foreign_keys / recursive_triggers 开关（两者只影响 FK 与
    // 触发器递归，不改变本表触发器是否触发）。
    // 触发器体引用 inject_queue 的 managed 身份/冻结/hold 列；只有这些共享列
    // 已由共享域补齐后才建立（生产 migrate 必满足）。测试夹具手建残缺表时跳过
    // 触发器，不把生产契约伪装成对残缺表的断言。
    //
    // 全部用 `column_status`（Result 形态）：`inject_queue` 属于共享表，读取失败
    // 必须原样上抛，由外层 `classify_opencode_step` 归 Fatal（这里返回
    // `rusqlite::Result`，不得把错误包成 `OpenCodeMigrationFault` 再 `?`）。
    let mut trigger_guard_ready = true;
    for column in [
        "action_id",
        "identity_source",
        "frozen_reason",
        "dispatch_hold",
    ] {
        if !column_status(tx, "inject_queue", column)? {
            trigger_guard_ready = false;
            break;
        }
    }
    if trigger_guard_ready {
        verify_arbitration_guard_objects(tx)?;
        tx.execute_batch(&format!(
            "{ARBITRATION_TRIGGER_NO_IDENTITY_UPDATE}\n{ARBITRATION_TRIGGER_NO_DELETE}\n{ARBITRATION_TRIGGER_GUARD_INSERT}"
        ))?;
    } else {
        log::warn!(
            "OpenCode 仲裁防后绑触发器跳过：inject_queue 缺少 managed/冻结/hold 列（共享域未补齐）"
        );
    }
    Ok(())
}

/// 只判断主仲裁表的**列/约束形状**是否为已发布 old/new 形状；不检查触发器、
/// incoming FK、索引等重建安全性。用于在危险重建之前，先从可信历史引用物化 hold。
fn arbitration_table_shape_known(conn: &Connection) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;
    // 同名虚拟表/视图不是「形状已知」的普通表：直接返回 false（不进入重建/ hold）。
    if !is_plain_main_table(conn, "opencode_action_arbitration")? {
        return Ok(false);
    }
    let table: Option<(String, String)> = conn
        .query_row(
            "SELECT name, sql FROM main.sqlite_schema WHERE type='table' AND name='opencode_action_arbitration' COLLATE NOCASE",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((table_name, sql)) = table else {
        return Ok(false);
    };
    if table_without_rowid(conn, &table_name)? {
        return Ok(false);
    }
    let Some(tokens) = sql_tokens(&sql) else {
        return Ok(false);
    };
    let Some(open) = tokens.iter().position(|token| token == "(") else {
        return Ok(false);
    };
    let Some(close) = tokens.iter().rposition(|token| token == ")") else {
        return Ok(false);
    };
    if close <= open
        || tokens[close + 1..]
            .iter()
            .any(|token| token.as_str() != ";")
    {
        return Ok(false);
    }
    let body = &tokens[open..=close];
    let old = sql_tokens(
        "(device_id TEXT NOT NULL, session_id TEXT NOT NULL, action_id TEXT NOT NULL, \
         channel TEXT NOT NULL CHECK(channel IN ('native','legacy')), payload_hash TEXT, \
         state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')), \
         legacy_queue_id INTEGER, created_at INTEGER NOT NULL, \
         PRIMARY KEY(device_id, session_id, action_id))",
    );
    let new = sql_tokens(
        "(device_id TEXT NOT NULL, session_id TEXT NOT NULL, action_id TEXT NOT NULL, \
         channel TEXT NOT NULL CHECK(channel IN ('native','legacy')), payload_hash TEXT, \
         state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','sent','submitted','unconfirmed','cancelled')), \
         legacy_queue_id INTEGER, created_at INTEGER NOT NULL, \
         PRIMARY KEY(device_id, session_id, action_id))",
    );
    Ok(matches!(
        (old, new),
        (Some(old), Some(new)) if body == old.as_slice() || body == new.as_slice()
    ))
}

/// 独立提交“精确仲裁引用 hold”：写锁 → IMMEDIATE 事务 → 写不变量 → commit →
/// 提交后回读。任何失败按 Fatal 上抛；不依赖后续仲裁重建/guard/伴表成败。
fn commit_arbitration_ref_holds(conn: &Connection) -> Result<usize, OpenCodeMigrationFault> {
    use rusqlite::{Transaction, TransactionBehavior};
    let _hold_write = crate::database::DISPATCH_HOLD_BARRIER
        .write()
        .unwrap_or_else(|e| e.into_inner());
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(|e| {
        OpenCodeMigrationFault::Fatal(format!(
            "MIGRATE_OPENCODE_HOLD_TX_FAIL: 打开旧队列冻结事务失败：{e}"
        ))
    })?;
    let held = materialize_arbitration_ref_holds_in_tx(&tx).map_err(|e| {
        OpenCodeMigrationFault::Fatal(format!(
            "MIGRATE_ARBITRATION_REF_HOLD_FAIL: 冻结旧仲裁引用失败：{e}"
        ))
    })?;
    tx.commit().map_err(|e| {
        OpenCodeMigrationFault::Fatal(format!(
            "MIGRATE_OPENCODE_HOLD_COMMIT_FAIL: 提交旧队列冻结事务失败：{e}"
        ))
    })?;
    let remaining: i64 = conn
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM main.inject_queue q WHERE {ARBITRATION_REF_HOLD_PREDICATE}"
            ),
            [],
            |row| row.get(0),
        )
        .map_err(|e| {
            OpenCodeMigrationFault::Fatal(format!(
                "MIGRATE_ARBITRATION_REF_HOLD_READBACK_FAIL: 核对旧仲裁引用冻结结果失败：{e}"
            ))
        })?;
    if remaining != 0 {
        return Err(OpenCodeMigrationFault::Fatal(format!(
            "MIGRATE_ARBITRATION_REF_HOLD_READBACK_MISMATCH: {remaining} rows still match hold predicate"
        )));
    }
    Ok(held)
}

/// OpenCode 独占迁移，分三次独立提交（2026-12-03 裁决）：
///
/// 1. 仲裁表形状验证/旧三态重建 + 防后绑触发器。Shape 故障 → 局部禁用旧路；
///    其它 SQLite 错误 → fatal。此阶段不触碰伴表。
/// 2. **已验证主仲裁表**上的精确引用 hold 扫描，独立提交。必须在伴表校验之前
///    落地，避免后续伴表 Shape 故障把已证保护回滚。任何错误 fatal（共享表写入）。
/// 3. 伴表、旧 OpenCode 兼容冻结。Shape 故障只局部禁用旧路，不回滚已提交的
///    仲裁迁移与 hold。
fn migrate_opencode_legacy(conn: &Connection) -> Result<(), OpenCodeMigrationFault> {
    use rusqlite::{Transaction, TransactionBehavior};
    // **同名虚拟表必须在任何 DDL/hold 之前归 Shape**：`sqlite_schema.type` 会把
    // 虚拟表也记成 `table`，单看那一列会把 `CREATE VIRTUAL TABLE ... AS
    // opencode_action_arbitration` 当成合法普通表，后续 `pragma_table_xinfo`/
    // 触发器等操作都会落到虚表上。这里先按 `pragma_table_list` 精确区分：虚拟表/
    // 视图/影子表 = Shape（局部禁用旧路），真正缺表 = Shape（不存在），只有普通表
    // 继续。查询本身的 SQL 错误按 Fatal 上抛。
    match main_object_kind(conn, "opencode_action_arbitration")
        .map_err(|e| OpenCodeMigrationFault::Fatal(format!("MIGRATE_OPENCODE_EXISTS_FAIL: 查询 OpenCode 迁移对象失败：{e}")))?
    {
        Some(kind) if kind.eq_ignore_ascii_case("table") => {}
        Some(_) => {
            return Err(OpenCodeMigrationFault::Shape(
                "MIGRATE_OPENCODE_SHAPE_READ_FAIL: opencode_action_arbitration 被非普通表对象占用（虚拟表/视图）".to_string(),
            ))
        }
        None => {
            return Err(OpenCodeMigrationFault::Shape(
                "MIGRATE_OPENCODE_SHAPE_READ_FAIL: opencode_action_arbitration 不存在".to_string(),
            ))
        }
    }

    // 阶段 0（可信历史引用先保护）：主表列/约束形状已是发布 old/new 形状时，
    // 不等待危险重建/incoming FK/trigger 判定，先把精确正整数 legacy_queue_id
    // 引用的独立 hold 落库并独立提交。后续重建若 Shape 降级，hold 不回滚。
    let shape_known = arbitration_table_shape_known(conn).map_err(|e| {
        OpenCodeMigrationFault::Fatal(format!(
            "MIGRATE_OPENCODE_SHAPE_READ_FAIL: 读取 OpenCode 数据库结构失败：{e}"
        ))
    })?;
    if shape_known {
        let held = commit_arbitration_ref_holds(conn)?;
        if held > 0 {
            log::warn!(
                "2026-12-03（重建前）：{held} 条队列行按可信历史仲裁引用写 dispatch_hold=legacy_arbitration_ref"
            );
        }
    } else {
        log::warn!("OpenCode 仲裁主表列/约束形状不可信：跳过重建前 hold 物化");
    }

    // 阶段 1：验证/重建主仲裁表并建立不可改指触发器。
    {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(|e| {
            OpenCodeMigrationFault::Fatal(format!(
                "MIGRATE_OPENCODE_TX_FAIL: 打开 OpenCode 迁移事务失败：{e}"
            ))
        })?;
        classify_opencode_step(
            "MIGRATE_OPENCODE_ARBITRATION_FAIL",
            ensure_opencode_arbitration_terminal_states_in_tx(&tx),
        )?;
        tx.commit().map_err(|e| {
            OpenCodeMigrationFault::Fatal(format!(
                "MIGRATE_OPENCODE_COMMIT_FAIL: 提交 OpenCode 迁移事务失败：{e}"
            ))
        })?;
    }

    // 阶段 2：重建后再做一次精确 hold（幂等；覆盖重建后新可对位的引用）。
    // 独立提交，后续伴表/guard 故障不得回滚。
    {
        let held = commit_arbitration_ref_holds(conn)?;
        if held > 0 {
            log::warn!(
                "2026-12-03：{held} 条队列行被已验证仲裁的正整数 legacy_queue_id 精确引用且非合法 managed 配对，已写 dispatch_hold=legacy_arbitration_ref（只拒绝普通派发/结算/撤回）"
            );
        }
    }

    // 阶段 3：其它 OpenCode 专属对象（仲裁守卫、Windows 队列、outbox/native
    // 索引/触发器）、伴表与旧 OpenCode 兼容冻结。hold 已在阶段 2 独立提交，
    // 这里任何 Shape 故障只局部禁用 OpenCode，不回滚已证保护。
    {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(|e| {
            OpenCodeMigrationFault::Fatal(format!(
                "MIGRATE_OPENCODE_TX_FAIL: 打开 OpenCode 迁移事务失败：{e}"
            ))
        })?;
        classify_opencode_step(
            "MIGRATE_OPENCODE_ARBITRATION_GUARDS_FAIL",
            ensure_opencode_arbitration_guards_in_tx(&tx),
        )?;
        classify_opencode_step(
            "MIGRATE_OPENCODE_WINDOWS_QUEUE_FAIL",
            ensure_opencode_windows_queue_objects_in_tx(&tx),
        )?;
        classify_opencode_step(
            "MIGRATE_OPENCODE_NATIVE_OBJECTS_FAIL",
            ensure_opencode_native_objects_in_tx(&tx),
        )?;
        classify_opencode_step(
            "MIGRATE_OPENCODE_LEGACY_TARGETS_FAIL",
            ensure_opencode_legacy_targets_in_tx(&tx),
        )?;
        // Task 7a：旧 OpenCode 兼容 pending 行没有“未出手”证据，迁移时冻结
        // （终态保留）。只处理 OpenCode 真实行；其它 CLI 不批量冻结。
        let frozen_compat = freeze_legacy_compat_pending_in_tx(&tx).map_err(|e| {
            OpenCodeMigrationFault::Fatal(format!(
                "MIGRATE_COMPAT_PENDING_FREEZE_FAIL: 冻结兼容队列待处理项失败：{e}"
            ))
        })?;
        tx.commit().map_err(|e| {
            OpenCodeMigrationFault::Fatal(format!(
                "MIGRATE_OPENCODE_COMMIT_FAIL: 提交 OpenCode 迁移事务失败：{e}"
            ))
        })?;
        if frozen_compat > 0 {
            log::warn!(
                "Task 7a：{frozen_compat} 条旧 OpenCode 兼容 pending 行缺少未出手证据，已冻结 legacy_unknown（不自动重发）"
            );
        }
    }
    Ok(())
}

pub fn migrate(conn: &Connection) -> Result<(), String> {
    // 共享域：inject_queue 补列等共享对象。错误（含共享表形状/IO/CORRUPT）
    // 一律 fatal，不归 OpenCode 局部故障。
    {
        use rusqlite::{Transaction, TransactionBehavior};
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
            .map_err(|e| format!("MIGRATE_SHARED_TX_FAIL: 打开共享迁移事务失败：{e}"))?;
        ensure_inject_queue_identity_columns_in_tx(&tx).map_err(|e| {
            format!("MIGRATE_INJECT_QUEUE_IDENTITY_FAIL: 迁移待发队列身份失败：{e}")
        })?;
        tx.commit()
            .map_err(|e| format!("MIGRATE_SHARED_COMMIT_FAIL: 提交共享迁移事务失败：{e}"))?;
    }
    // OpenCode 独占域：形状不兼容只局部禁用；其它 SQLite 错误 fatal。
    let opencode_legacy_ready = match migrate_opencode_legacy(conn) {
        Ok(()) => true,
        Err(OpenCodeMigrationFault::Shape(reason)) => {
            log::error!(
                "OpenCode 旧路独占 schema 形状不兼容，已局部禁用旧路（保留对象不删）: {reason}"
            );
            crate::database::mark_legacy_recovery_failed(&reason);
            false
        }
        Err(OpenCodeMigrationFault::Fatal(reason)) => return Err(reason),
    };
    // ---- 用量账本（计划①）①：预览版明细表**形状不可就地迁移** ----
    // 主键要加 project_key（记录级归属，GC 18-R2）、user_est 要从 NOT NULL DEFAULT 0 改成可空（R1）
    // ——SQLite 改不了主键、也去不掉 NOT NULL。处理：整表重建（明细本就是「源文件还在、可重采」的
    // 增量账，且账本从未随版本发布过），四张表数据一并清空——**否则**「明细被删但游标已推进」会留下
    // 永久缺口、日聚合还会被重采的同一批记录二次累加。
    //
    // ⚠️ 本段**必须**在下面 `schema::init` **之前**执行：schema.rs 会在 usage_detail 上建
    // `idx_usage_detail_project(project_key, day_key)`，而预览版明细表没有 project_key 列，
    // 那时建索引会以 `no such column: project_key` 让 `schema::init`（内部 `.expect`）直接 panic。
    // （任务书 Step 4 把本段放在 migrate 末尾 → 永远不可达，实测见报告「偏差申报」。）
    let preview_detail = column_exists(conn, "usage_detail", "hour_key")
        && (!column_exists(conn, "usage_detail", "project_key")
            || column_notnull(conn, "usage_detail", "user_est") == Some(true));
    if preview_detail {
        // DROP 而非 DELETE 其余三表：预览版四表由同一条 DDL 批量建立，形状同样可能不合规
        // （缺列同样会让 init 建索引/后续读列失败）；DROP 后由紧随的 init 按新 DDL 重建，
        // 语义与「四表清空」完全一致（数据一律不保留）
        conn.execute_batch(
            "DROP TABLE IF EXISTS usage_detail;
             DROP TABLE IF EXISTS usage_daily;
             DROP TABLE IF EXISTS usage_cursor;
             DROP TABLE IF EXISTS usage_session;",
        )
        .map_err(|e| format!("MIGRATE_PREVIEW_LEDGER_FAIL: 重建预览版用量账本失败: {}", e))?;
        log::warn!("usage: 检测到预览版账本形状，已重建（四表清空，下次采集重算）");
    }

    // ---- 未读池/已读墓碑（H07 最终批 I5）：主键补 instance_key（实例限定） ----
    // 复审 I5：同 ID 跨实例（DSH A/B）的未读行与已读墓碑此前按 (tool_id, session_id)
    // 冲突——互相覆盖、互相清除。SQLite 改不了主键，整表重建转存：
    //   * 仅在表存在且缺 instance_key 列时触发（新库由 schema.rs 直接建新形状，跳过）；
    //   * 旧行 instance_key 一律 ''（非 DSH 语义逐字保留；DSH 旧行身份未知 → 空串
    //     保守保留，不自动归给当前实例）。
    //   * schema::init 若已建过旧形状表，migrate 在其后运行照样触发重建。
    // 终审 I5 残留：重建必须**可续跑**——事务包裹（rename/建表/转存/删旧表原子），
    // 并先清理上次中断遗留的 `_legacy_nokey` 中间态（事务失败自动回滚后旧表仍在，
    // 下次进入本分支重跑；若 rename 已提交而进程死在中途，旧行在 `_legacy_nokey`
    // 里，这里完成收尾转存后再重建）。
    for table in ["unread_sessions", "unread_read_tombstones"] {
        let legacy = format!("{table}_legacy_nokey");
        if table_exists(conn, &legacy) {
            // 中间态：旧行还在 legacy 表里 → 转存进现行表（若现行表也是旧形状，
            // 随后的常规重建分支会补 instance_key；先原样并入，不丢行）。
            let recover = if table == "unread_read_tombstones" {
                format!(
                    "INSERT OR IGNORE INTO {table} (tool_id, session_id, read_at)
                     SELECT tool_id, session_id, read_at FROM {legacy};
                     DROP TABLE {legacy};"
                )
            } else {
                format!(
                    "INSERT OR IGNORE INTO {table}
                         (tool_id, session_id, project_name, title, last_message, turned_green_at, expires_at)
                     SELECT tool_id, session_id, project_name, title, last_message, turned_green_at, expires_at
                     FROM {legacy};
                     DROP TABLE {legacy};"
                )
            };
            if table_exists(conn, table) {
                conn.execute_batch(&recover).map_err(|e| {
                    format!(
                        "MIGRATE_UNREAD_INSTANCE_KEY_FAIL: {table} 中间态收尾失败: {}",
                        e
                    )
                })?;
            } else {
                // 现行表不存在（rename 后才死）→ 把 legacy 改回原名，走常规重建
                conn.execute_batch(&format!("ALTER TABLE {legacy} RENAME TO {table};"))
                    .map_err(|e| {
                        format!(
                            "MIGRATE_UNREAD_INSTANCE_KEY_FAIL: {table} 复原名失败: {}",
                            e
                        )
                    })?;
            }
        }
        if table_exists(conn, table) && !column_exists(conn, table, "instance_key") {
            let tx = conn.unchecked_transaction().map_err(|e| {
                format!(
                    "MIGRATE_UNREAD_INSTANCE_KEY_FAIL: {table} 开事务失败: {}",
                    e
                )
            })?;
            let sql = if table == "unread_read_tombstones" {
                format!(
                    "ALTER TABLE {table} RENAME TO {table}_legacy_nokey;
                     CREATE TABLE {table} (
                         tool_id       TEXT NOT NULL,
                         session_id    TEXT NOT NULL,
                         instance_key  TEXT NOT NULL DEFAULT '',
                         read_at       INTEGER NOT NULL,
                         PRIMARY KEY (tool_id, session_id, instance_key)
                     );
                     INSERT INTO {table}
                         (tool_id, session_id, instance_key, read_at)
                     SELECT tool_id, session_id, '', read_at
                     FROM {table}_legacy_nokey;
                     DROP TABLE {table}_legacy_nokey;"
                )
            } else {
                format!(
                    "ALTER TABLE {table} RENAME TO {table}_legacy_nokey;
                     CREATE TABLE {table} (
                         tool_id          TEXT NOT NULL,
                         session_id       TEXT NOT NULL,
                         instance_key     TEXT NOT NULL DEFAULT '',
                         project_name     TEXT NOT NULL DEFAULT '',
                         title            TEXT,
                         last_message     TEXT,
                         turned_green_at  INTEGER NOT NULL,
                         expires_at       INTEGER NOT NULL,
                         PRIMARY KEY (tool_id, session_id, instance_key)
                     );
                     INSERT INTO {table}
                         (tool_id, session_id, instance_key, project_name, title, last_message, turned_green_at, expires_at)
                     SELECT tool_id, session_id, '', project_name, title, last_message, turned_green_at, expires_at
                     FROM {table}_legacy_nokey;
                     DROP TABLE {table}_legacy_nokey;"
                )
            };
            tx.execute_batch(&sql).map_err(|e| {
                format!("MIGRATE_UNREAD_INSTANCE_KEY_FAIL: {table} 重建失败: {}", e)
            })?;
            tx.commit().map_err(|e| {
                format!("MIGRATE_UNREAD_INSTANCE_KEY_FAIL: {table} 提交失败: {}", e)
            })?;
            log::warn!("unread: {table} 已重建并补 instance_key（旧行归空串实例键）");
        }
    }

    // DSH 归档按实例分开。旧行保留空键，不能据此推测其原实例。
    // P3-1e（2026-12-06）：本段重建直接落**最终主键**（session_id, instance_key,
    // agent_type）——旧形状（缺 instance_key）经一次重建即到新形状，紧随其后的
    // 主键复核不再二次重建。
    let archive_agent_type_column = column_exists(conn, "session_archive", "agent_type");
    if table_exists(conn, "session_archive")
        && !column_exists(conn, "session_archive", "instance_key")
    {
        // agent_type 自 session_archive 建表（017e8264）起即为 NOT NULL，写入恒取
        // AgentType::tool_id()；缺失/空值只可能来自未知或外部改写的形状——防御值取
        // 空串 = 未知工具（B2 恢复经 agent_type_from_tool_id("") = None 保守拒绝，
        // 绝不冒充某工具复活，故不存在可正确回填的既有默认约定）。
        let agent_expr = if archive_agent_type_column {
            "COALESCE(NULLIF(agent_type, ''), '')"
        } else {
            "''"
        };
        let rebuild = || -> rusqlite::Result<()> {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(&format!(
                "ALTER TABLE session_archive RENAME TO session_archive_legacy;
                 CREATE TABLE session_archive (
                     session_id TEXT NOT NULL,
                     instance_key TEXT NOT NULL DEFAULT '',
                     agent_type TEXT NOT NULL,
                     project_path TEXT NOT NULL,
                     project_name TEXT NOT NULL,
                     title TEXT,
                     last_status TEXT NOT NULL,
                     first_seen TEXT NOT NULL,
                     last_seen TEXT NOT NULL,
                     updated_at TEXT NOT NULL,
                     PRIMARY KEY (session_id, instance_key, agent_type)
                 );
                 INSERT INTO session_archive
                   (session_id, instance_key, agent_type, project_path, project_name, title,
                    last_status, first_seen, last_seen, updated_at)
                 SELECT session_id, '', {agent_expr}, project_path, project_name, title,
                        last_status, first_seen, last_seen, updated_at
                 FROM session_archive_legacy;
                 DROP TABLE session_archive_legacy;"
            ))?;
            tx.commit()
        };
        rebuild().map_err(|e| {
            format!("MIGRATE_DSH_ARCHIVE_INSTANCE_KEY_FAIL: 迁移历史归档实例键失败: {e}")
        })?;
    }

    // ---- P3-1e（2026-12-06）：归档主键补 agent_type（B2 历史恢复跨工具消歧） ----
    // 旧形状 PRIMARY KEY (session_id, instance_key)：同 session_id、空 instance_key 的
    // opencode 与 claude 归档会互相覆盖（register 先按 (session_id, instance_key) 命中
    // 旧行再 UPDATE，连 agent_type 一起改写）→ B2 历史恢复可能拿到错工具/错目录/错 ID，
    // 也违背「零新建」口径。新形状允许同 ID 跨工具共存两行。
    // 判定：PRAGMA table_info 的 pk 序号（0 = 不在主键）——agent_type 不在主键即旧形状。
    // 重建：单事务 rename→建新表→转存→删旧表；SQLite 的 DDL 参与事务，失败整体回滚，
    // 不会留下半截。重复执行时新形状直接跳过（幂等、零丢行）。
    // 历史中间态 `session_archive_legacy_pk` 防御收尾（本迁移始终事务化，理论不残留；
    // 对齐上方 unread `_legacy` 的可续跑纪律）。
    if table_exists(conn, "session_archive_legacy_pk") {
        if table_exists(conn, "session_archive") {
            let legacy_agent = if column_exists(conn, "session_archive_legacy_pk", "agent_type") {
                "COALESCE(NULLIF(agent_type, ''), '')"
            } else {
                "''"
            };
            let legacy_instance =
                if column_exists(conn, "session_archive_legacy_pk", "instance_key") {
                    "instance_key"
                } else {
                    "''"
                };
            conn.execute_batch(&format!(
                "INSERT OR IGNORE INTO session_archive
                   (session_id, instance_key, agent_type, project_path, project_name, title,
                    last_status, first_seen, last_seen, updated_at)
                 SELECT session_id, {legacy_instance}, {legacy_agent}, project_path, project_name,
                        title, last_status, first_seen, last_seen, updated_at
                 FROM session_archive_legacy_pk;
                 DROP TABLE session_archive_legacy_pk;"
            ))
            .map_err(|e| {
                format!(
                    "MIGRATE_ARCHIVE_AGENT_TYPE_PK_RECOVER_FAIL: 归档主键重建中间态收尾失败: {e}"
                )
            })?;
            log::warn!("archive: 已收尾上次中断的 session_archive 主键重建（legacy 行并入后删除）");
        } else {
            // rename 后才死（现行表不存在）→ 把 legacy 改回原名，走下方常规重建
            conn.execute_batch("ALTER TABLE session_archive_legacy_pk RENAME TO session_archive;")
                .map_err(|e| {
                    format!(
                        "MIGRATE_ARCHIVE_AGENT_TYPE_PK_RECOVER_FAIL: 归档主键重建中间态复原名失败: {e}"
                    )
                })?;
        }
    }
    if table_exists(conn, "session_archive") {
        let pk_columns: Vec<String> = conn
            .prepare(
                "SELECT name FROM pragma_table_info('session_archive','main') \
                 WHERE pk > 0 ORDER BY pk",
            )
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                rows.collect()
            })
            .map_err(|e| {
                format!("MIGRATE_ARCHIVE_AGENT_TYPE_PK_READ_FAIL: 读取历史归档主键失败: {e}")
            })?;
        let pk_has = |name: &str| pk_columns.iter().any(|c| c.eq_ignore_ascii_case(name));
        if !(pk_has("session_id") && pk_has("instance_key") && pk_has("agent_type")) {
            let agent_expr = if column_exists(conn, "session_archive", "agent_type") {
                "COALESCE(NULLIF(agent_type, ''), '')"
            } else {
                "''"
            };
            let instance_expr = if column_exists(conn, "session_archive", "instance_key") {
                "instance_key"
            } else {
                "''"
            };
            let tx = conn.unchecked_transaction().map_err(|e| {
                format!("MIGRATE_ARCHIVE_AGENT_TYPE_PK_TX_FAIL: 归档主键重建开事务失败: {e}")
            })?;
            tx.execute_batch(&format!(
                "ALTER TABLE session_archive RENAME TO session_archive_legacy_pk;
                 CREATE TABLE session_archive (
                     session_id TEXT NOT NULL,
                     instance_key TEXT NOT NULL DEFAULT '',
                     agent_type TEXT NOT NULL,
                     project_path TEXT NOT NULL,
                     project_name TEXT NOT NULL,
                     title TEXT,
                     last_status TEXT NOT NULL,
                     first_seen TEXT NOT NULL,
                     last_seen TEXT NOT NULL,
                     updated_at TEXT NOT NULL,
                     PRIMARY KEY (session_id, instance_key, agent_type)
                 );
                 INSERT INTO session_archive
                   (session_id, instance_key, agent_type, project_path, project_name, title,
                    last_status, first_seen, last_seen, updated_at)
                 SELECT session_id, {instance_expr}, {agent_expr}, project_path, project_name,
                        title, last_status, first_seen, last_seen, updated_at
                 FROM session_archive_legacy_pk;
                 DROP TABLE session_archive_legacy_pk;"
            ))
            .map_err(|e| {
                format!(
                    "MIGRATE_ARCHIVE_AGENT_TYPE_PK_REBUILD_FAIL: 归档主键补 agent_type 重建失败: {e}"
                )
            })?;
            tx.commit().map_err(|e| {
                format!("MIGRATE_ARCHIVE_AGENT_TYPE_PK_COMMIT_FAIL: 归档主键重建提交失败: {e}")
            })?;
            log::warn!("archive: session_archive 主键已补 agent_type（历史行原样保留）");
        }
    }

    // D-011：旧记录无宿主形态证据，禁止按工具名伪造；下次扫描按真实进程补齐。
    if table_exists(conn, "session_archive")
        && !column_exists(conn, "session_archive", "process_form")
    {
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| format!("archive form migration: {e}"))?;
        if !column_exists(&tx, "session_archive", "process_form") {
            tx.execute(
                "ALTER TABLE session_archive ADD COLUMN process_form TEXT",
                [],
            )
            .map_err(|e| format!("archive form migration: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("archive form migration: {e}"))?;
    }

    // ---- DSH 动作账本（T09）：epoch/revision 由 INTEGER 改 TEXT ----
    // 复审 Ma3：`CREATE TABLE IF NOT EXISTS` 不会改动已存在的表。早期原型（5e1b1e46
    // ~ 273ea403 之间建过表的开发/狗粮机）的 `dsh_actions.epoch` 是 INTEGER——
    // 写入超过 i64::MAX 的 u64 会被 SQLite 存成 REAL，随后按 TEXT 读会
    // `InvalidColumnType` 让整行不可读。这里做形状探测 + 重建转存：
    //   * 只在该表存在且 `epoch` 列声明类型不是 TEXT 时触发；
    //   * 旧 INTEGER 值按十进制无损转成 TEXT（i64 范围内原值保真）；
    //   * 表为空时直接重建（无数据风险）。
    if column_exists(conn, "dsh_actions", "epoch") {
        let needs_rebuild = conn
            .prepare("PRAGMA table_info(dsh_actions)")
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                })?;
                let mut epoch_is_text = true;
                for row in rows {
                    let (name, decl) = row?;
                    if name == "epoch" {
                        epoch_is_text = decl.eq_ignore_ascii_case("TEXT");
                    }
                }
                Ok(!epoch_is_text)
            })
            .unwrap_or(false);
        if needs_rebuild {
            conn.execute_batch(
                "ALTER TABLE dsh_actions RENAME TO dsh_actions_legacy_epoch;
                 CREATE TABLE dsh_actions (
                     seq            INTEGER PRIMARY KEY AUTOINCREMENT,
                     action_id      TEXT NOT NULL UNIQUE,
                     device_id      TEXT NOT NULL,
                     device_name    TEXT NOT NULL,
                     host_id        TEXT NOT NULL,
                     epoch          TEXT NOT NULL,
                     session_id     TEXT NOT NULL,
                     operation      TEXT NOT NULL,
                     payload_hash   TEXT NOT NULL,
                     state          TEXT NOT NULL,
                     native_id      TEXT,
                     reason_code    TEXT,
                     evidence_json  TEXT,
                     created_at_ms  INTEGER NOT NULL,
                     updated_at_ms  INTEGER NOT NULL
                 );
                 INSERT INTO dsh_actions (seq, action_id, device_id, device_name, host_id,
                     epoch, session_id, operation, payload_hash, state, native_id,
                     reason_code, evidence_json, created_at_ms, updated_at_ms)
                 SELECT seq, action_id, device_id, device_name, host_id,
                     CAST(epoch AS TEXT), session_id, operation, payload_hash, state,
                     native_id, reason_code, evidence_json, created_at_ms, updated_at_ms
                 FROM dsh_actions_legacy_epoch;
                 DROP TABLE dsh_actions_legacy_epoch;
                 CREATE INDEX IF NOT EXISTS idx_dsh_actions_device_seq
                     ON dsh_actions (device_id, seq DESC);
                 CREATE INDEX IF NOT EXISTS idx_dsh_actions_state_seq
                     ON dsh_actions (state, seq);",
            )
            .map_err(|e| {
                format!("MIGRATE_DSH_EPOCH_TEXT_FAIL: 重建 dsh_actions 为 TEXT epoch 失败: {e}")
            })?;
            log::warn!("dsh: dsh_actions.epoch 由 INTEGER 迁移为 TEXT（u64 可逆存储）");
        }
    }
    // T10：payload 本体列（排队消息自动推进的前提）。IF NOT EXISTS 幂等补列。
    if column_exists(conn, "dsh_actions", "operation")
        && !column_exists(conn, "dsh_actions", "payload_json")
    {
        conn.execute_batch("ALTER TABLE dsh_actions ADD COLUMN payload_json TEXT;")
            .map_err(|e| format!("MIGRATE_DSH_PAYLOAD_JSON_FAIL: 补 payload_json 列失败: {e}"))?;
    }
    // P1-a/P2（第六轮复审）：载荷身份列——**事务化迁移**：ALTER 与回填同一事务，
    // 中途失败整体回滚（列消失 → 下次启动重跑，不存在「列已存在但回填未完」的
    // 悬挂态）；回填以「存在 NULL 行」为条件（幂等、可续跑）。
    if column_exists(conn, "dsh_actions", "operation")
        && column_exists(conn, "dsh_actions", "payload_json")
    {
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("MIGRATE_DSH_PAYLOAD_IDENTITY_FAIL: 开事务失败: {e}"))?;
        let column_present = column_exists(&tx, "dsh_actions", "payload_identity");
        if !column_present {
            tx.execute_batch("ALTER TABLE dsh_actions ADD COLUMN payload_identity TEXT;")
                .map_err(|e| {
                    format!("MIGRATE_DSH_PAYLOAD_IDENTITY_FAIL: 补 payload_identity 列失败: {e}")
                })?;
        }
        // 回填：Rust 侧算摘要（SQL 无 sha256）；以 NULL 行为驱动（幂等可续跑）。
        let rows: Vec<(String, String)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT action_id, payload_json FROM dsh_actions \
                     WHERE payload_identity IS NULL AND payload_json IS NOT NULL",
                )
                .map_err(|e| format!("MIGRATE_DSH_PAYLOAD_IDENTITY_FAIL: 读回填行失败: {e}"))?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|e| format!("MIGRATE_DSH_PAYLOAD_IDENTITY_FAIL: 映射回填行失败: {e}"))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("MIGRATE_DSH_PAYLOAD_IDENTITY_FAIL: 遍历回填行失败: {e}"))?
        };
        for (action_id, payload_json) in rows {
            let identity =
                crate::services::dsh_control::store::payload_identity_digest(&payload_json);
            tx.execute(
                "UPDATE dsh_actions SET payload_identity = ?1 WHERE action_id = ?2",
                rusqlite::params![identity, action_id],
            )
            .map_err(|e| {
                format!("MIGRATE_DSH_PAYLOAD_IDENTITY_FAIL: 回填 {action_id} 失败: {e}")
            })?;
        }
        tx.commit()
            .map_err(|e| format!("MIGRATE_DSH_PAYLOAD_IDENTITY_FAIL: 提交失败: {e}"))?;
    }
    // 复合过滤索引（复审 m3）：占用/队序查询按 (host, epoch, session, state) 命中，
    // 旧库没有该索引——IF NOT EXISTS 幂等补建。
    if column_exists(conn, "dsh_actions", "operation")
        && !column_exists(conn, "dsh_actions", "send_acceptance")
    {
        conn.execute_batch("ALTER TABLE dsh_actions ADD COLUMN send_acceptance TEXT;")
            .map_err(|e| {
                format!("MIGRATE_DSH_SEND_ACCEPTANCE_FAIL: 添加 DSH 发送受理证据列失败: {e}")
            })?;
    }

    if column_exists(conn, "dsh_actions", "session_id") {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_dsh_actions_session_state \
             ON dsh_actions (host_id, epoch, session_id, state);",
        )
        .map_err(|e| format!("MIGRATE_DSH_SESSION_INDEX_FAIL: 建占用索引失败: {e}"))?;
    }
    // `dsh_claims.epoch/revision` 同批改 TEXT；claims 是短期占用记录，旧形状无保留价值。
    if column_exists(conn, "dsh_claims", "epoch") {
        let claims_epoch_is_text = conn
            .prepare("PRAGMA table_info(dsh_claims)")
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                })?;
                let mut is_text = true;
                for row in rows {
                    let (name, decl) = row?;
                    if name == "epoch" {
                        is_text = decl.eq_ignore_ascii_case("TEXT");
                    }
                }
                Ok(is_text)
            })
            .unwrap_or(true);
        if !claims_epoch_is_text {
            conn.execute_batch(
                "DROP TABLE dsh_claims;
                 CREATE TABLE dsh_claims (
                     claim_id      TEXT PRIMARY KEY,
                     action_id     TEXT NOT NULL UNIQUE,
                     epoch         TEXT NOT NULL,
                     client_id     TEXT NOT NULL,
                     event_id      TEXT NOT NULL,
                     revision      TEXT NOT NULL,
                     claimed_at_ms INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS idx_dsh_claims_event
                     ON dsh_claims (epoch, event_id);",
            )
            .map_err(|e| format!("MIGRATE_DSH_CLAIMS_TEXT_FAIL: 重建 dsh_claims 失败: {e}"))?;
            log::warn!("dsh: dsh_claims epoch/revision 迁移为 TEXT");
        }
    }
    let claims_exists = conn
        .prepare("SELECT 1 FROM codex_interaction_claims LIMIT 0")
        .is_ok();
    // B05：旧库的 action_id 唯一索引会阻止同组多题共享一个动作，必须撤掉。
    if claims_exists {
        conn.execute(
            "DROP INDEX IF EXISTS idx_codex_interaction_claims_action",
            [],
        )
        .map_err(|e| format!("MIGRATE_CLAIM_GROUP_FAIL: 迁移同组占用索引失败: {e}"))?;
    }
    if claims_exists && !column_exists(conn, "codex_interaction_claims", "claim_owner") {
        conn.execute(
            "ALTER TABLE codex_interaction_claims ADD COLUMN claim_owner TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|e| format!("MIGRATE_CLAIM_OWNER_TOKEN_FAIL: 迁移占用调用令牌失败: {e}"))?;
    }
    if claims_exists && !column_exists(conn, "codex_interaction_claims", "claimed_owner") {
        conn.execute(
            "ALTER TABLE codex_interaction_claims ADD COLUMN claimed_owner TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|e| format!("MIGRATE_CLAIM_OWNER_FAIL: 迁移同题占用世系列失败: {e}"))?;
    }
    if claims_exists && !column_exists(conn, "codex_interaction_claims", "claimed_epoch") {
        conn.execute(
            "ALTER TABLE codex_interaction_claims ADD COLUMN claimed_epoch INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| format!("MIGRATE_CLAIM_EPOCH_FAIL: 迁移同题占用代际列失败: {e}"))?;
    }

    // H01：旧成功表缺包内容身份（无 package_sha256）→ 重建（成功证据是派生数据，
    // 旧行本就无归因，不能猜归属）。重建后由紧随的 init 按新 DDL 建表。
    if !column_exists(conn, "codex_operation_success", "package_sha256") {
        conn.execute_batch(
            "DROP TABLE IF EXISTS codex_operation_success;
             CREATE TABLE codex_operation_success (
                 probe_key       TEXT NOT NULL,
                 package_sha256  TEXT NOT NULL,
                 operation       TEXT NOT NULL,
                 rule_version    INTEGER NOT NULL,
                 evidence_at     INTEGER NOT NULL,
                 PRIMARY KEY (probe_key, package_sha256, operation, rule_version)
             );",
        )
        .map_err(|e| format!("MIGRATE_OPERATION_SUCCESS_REBUILD_FAIL: 重建成功证据表失败: {e}"))?;
    }

    // 先幂等重放 schema.rs 全量 DDL（全部 IF NOT EXISTS）：老库/裸连接补建新表，
    // 已存在的表保持原样（缺列由下方 ALTER 迁移补齐），与生产启动顺序（schema::init → migrate）一致。
    // 上面 DROP 掉的预览版账本四表，由这次 init 按新 DDL 重建为空表。
    crate::database::schema::init(conn)
        .map_err(|e| format!("MIGRATE_SCHEMA_REPLAY_FAIL: 幂等重放全量 DDL 失败: {e}"))?;
    if !column_exists(conn, "question_wait_marks", "instance_id") {
        conn.execute(
            "ALTER TABLE question_wait_marks ADD COLUMN instance_id TEXT",
            [],
        )
        .map_err(|e| format!("MIGRATE_QUESTION_INSTANCE_FAIL: 添加问答实例标识失败: {e}"))?;
    }
    conn.execute("UPDATE question_wait_marks SET instance_id = lower(hex(randomblob(4))) || '-' || lower(hex(randomblob(2))) || '-4' || substr(lower(hex(randomblob(2))), 2) || '-a' || substr(lower(hex(randomblob(2))), 2) || '-' || lower(hex(randomblob(6))) WHERE instance_id IS NULL OR instance_id = ''", [])
        .map_err(|e| format!("MIGRATE_QUESTION_INSTANCE_FILL_FAIL: 回填问答实例标识失败: {e}"))?;
    // T9 fix round 2：代际起点列。老行 NULL = 未知代际，**不回填成 0**（0 会被
    // 误读成「任意 Clear 之前」之外的伪事实）；DAO 对 NULL 采取保守轮换策略。
    // 新行由 mark 写入时带上事件 ts。幂等：已有列直接短路。
    if !column_exists(conn, "question_wait_marks", "generation_ts") {
        conn.execute(
            "ALTER TABLE question_wait_marks ADD COLUMN generation_ts INTEGER",
            [],
        )
        .map_err(|e| format!("MIGRATE_QUESTION_GENERATION_FAIL: 添加问答代际起点列失败: {e}"))?;
    }
    // T9：Clear 水位表（无行 Clear 也要跨扫描/重启生效）。schema::init 已按新 DDL
    // 建好本表，本段只为老库补建（幂等）。**不回填任何默认行**：缺行/NULL = 从未
    // Clear，绝不能落成 ts=0（否则 0 会吞掉事件 ts>=0 的正常 Mark——AGENTS.md
    // 采集域「老游标语义变更=迁移」纪律的直接类比）。
    if !table_exists(conn, "question_wait_clear_watermarks") {
        conn.execute(
            "CREATE TABLE question_wait_clear_watermarks (
                session_id TEXT PRIMARY KEY,
                ts INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| {
            format!("MIGRATE_QUESTION_CLEAR_WATERMARK_FAIL: 补建问答 Clear 水位表失败: {e}")
        })?;
    }
    migrate_b1_hint_schema(conn)
        .map_err(|e| format!("MIGRATE_B1_HINT_SCHEMA_FAIL: 迁移 Codex 答题提示表失败: {e}"))?;

    // ===== 单题 skip 展示域（codex_question_skip）=====
    // 旧库的 codex_question_display 缺 source_snapshot_json（原题快照列，此前的
    // 8 列形状）→ ALTER 幂等补**可空**列（旧行 NULL = 升级前无快照，读侧保守按
    // 无快照 fallback；DAO 只允许 NULL 行在下次 prepare 时补写一次，绝不覆盖非
    // NULL 存量）。新库已由 schema.rs 建表 DDL 直接带上（column_exists 短路）；
    // 表整体缺失时由上方 schema::init 补建（含全列），本分支自然短路，幂等可重入。
    if !column_exists(conn, "codex_question_display", "source_snapshot_json") {
        conn.execute(
            "ALTER TABLE codex_question_display ADD COLUMN source_snapshot_json TEXT",
            [],
        )
        .map_err(|e| {
            format!(
                "MIGRATE_QUESTION_DISPLAY_SNAPSHOT_FAIL: 旧库补列 codex_question_display.source_snapshot_json 失败: {e}"
            )
        })?;
    }
    // codex_question_skip_actions 无历史形状（首版即全列 DDL，动作账本不删行）：
    // 老库缺表由 schema::init 直接补建，无 ALTER 需求，不在此重复。

    // C03（2026-12-03）：reserve 时冻结原载荷（queued_text/签名事实）与持久零写
    // 证据列。老库缺列 → ALTER 补可空列（存量行 NULL = 升级前无冻结副本/无零写
    // 证据，读侧保守：不得据此自动恢复待发）。新库已由 schema::init 建表带全列。
    for (column, ddl) in [
        (
            "frozen_text",
            "ALTER TABLE codex_actions ADD COLUMN frozen_text TEXT",
        ),
        (
            "frozen_signature_applied",
            "ALTER TABLE codex_actions ADD COLUMN frozen_signature_applied INTEGER",
        ),
        (
            "zero_write_at",
            "ALTER TABLE codex_actions ADD COLUMN zero_write_at INTEGER",
        ),
        (
            "zero_write_reason",
            "ALTER TABLE codex_actions ADD COLUMN zero_write_reason TEXT",
        ),
    ] {
        if !column_exists(conn, "codex_actions", column) {
            conn.execute(ddl, []).map_err(|e| {
                format!("MIGRATE_CODEX_FROZEN_FAIL: alter codex_actions failed: {e}")
            })?;
        }
    }
    if !column_exists(conn, "zcode_actions", "send_admission") {
        conn.execute(
            "ALTER TABLE zcode_actions ADD COLUMN send_admission TEXT",
            [],
        )
        .map_err(|e| format!("MIGRATE_FAIL: ddl failed: {}", e))?;
    }
    if !column_exists(conn, "zcode_send_queue", "request_input_hash") {
        conn.execute(
            "ALTER TABLE zcode_send_queue ADD COLUMN request_input_hash TEXT",
            [],
        )
        .map_err(|e| format!("MIGRATE_FAIL: ddl failed: {}", e))?;
    }
    // R03 第 7 修轮：官方回合终态结果必须跨重启保留。旧行 NULL = 升级前
    // 未记录结果，由读取侧保守暂停，不得把「统一 terminal」猜成 success。
    if !column_exists(conn, "zcode_send_queue", "result_type") {
        conn.execute(
            "ALTER TABLE zcode_send_queue ADD COLUMN result_type TEXT",
            [],
        )
        .map_err(|e| {
            format!("MIGRATE_ZCODE_QUEUE_RESULT_TYPE_FAIL: 旧库补列 zcode_send_queue.result_type 失败: {e}")
        })?;
    }
    if !column_exists(conn, "zcode_send_queue", "predecessor_evidence") {
        conn.execute(
            "ALTER TABLE zcode_send_queue ADD COLUMN predecessor_evidence TEXT",
            [],
        )
        .map_err(|e| format!("MIGRATE_FAIL: ddl failed: {e}"))?;
    }
    // §12.2：宿主本地回合也可成为 FIFO 的实际前序。两列仅存最小关联事实；
    // 旧行 NULL = 无前序记录，绝不据 `_queueTerminal` 回填成功。幂等补列后由
    // recover/claim 读取既有 receipt；缺 result_type 的旧终态在领取前保守暂停。
    for column in [
        "previous_turn_active",
        "previous_turn_terminal",
        "previous_turn_reviewed",
    ] {
        if !column_exists(conn, "zcode_queue_state", column) {
            conn.execute(
                &format!("ALTER TABLE zcode_queue_state ADD COLUMN {column} TEXT"),
                [],
            )
            .map_err(|e| {
                format!(
                    "MIGRATE_ZCODE_QUEUE_PREDECESSOR_FAIL: 旧库补列 zcode_queue_state.{column} 失败: {e}"
                )
            })?;
        }
    }

    // ===== OpenCode 原生：路由版本与旧队列迁移（我方新增）=====
    // 仅在专属故障域已验证通过后执行；任意专属 Shape 降级后跳过，避免对畸形/缺失
    // 的 OpenCode 表无条件 ALTER/回填导致 DB_INIT_FATAL。真实共享/IO 错误仍 fatal。
    if opencode_legacy_ready {
        if !column_exists(conn, "opencode_native_routes", "route_version") {
            conn.execute("ALTER TABLE opencode_native_routes ADD COLUMN route_version INTEGER NOT NULL DEFAULT 1", [])
                .map_err(|e| format!("MIGRATE_OPENCODE_ROUTE_VERSION: 迁移 OpenCode 路由版本失败: {e}"))?;
        }

        // 旧队列只从匹配动作行提取目录；无法证明归属的旧状态保留但不猜测。
        // 迁移完成前 queued 不可 claim；迁入的待发项默认暂停，须显式恢复。
        {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| format!("MIGRATE_OPENCODE_OUTBOX: 迁移 OpenCode 待发表失败: {e}"))?;
            let ready: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE key='opencode.outbox_target_schema_version' AND value='1')",
                [], |row| row.get(0),
            ).map_err(|e| format!("MIGRATE_OPENCODE_OUTBOX: 迁移 OpenCode 待发表失败: {e}"))?;
            if !ready {
                tx.execute(
                    "INSERT INTO opencode_outbox_targets(session_id,directory,revision,paused)
                     SELECT a.session_id,a.directory,COALESCE(MAX(s.revision),0)+1,1
                     FROM opencode_outbox o JOIN opencode_native_actions a ON a.action_id=o.action_id AND a.session_id=o.session_id
                     LEFT JOIN opencode_outbox_sessions s ON s.session_id=a.session_id
                     WHERE a.state='queued' AND o.command_json IS NOT NULL AND a.directory<>''
                     GROUP BY a.session_id,a.directory
                     ON CONFLICT(session_id,directory) DO NOTHING", [],
                ).map_err(|e| format!("MIGRATE_OPENCODE_OUTBOX: 迁移 OpenCode 待发表失败: {e}"))?;
                tx.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('opencode.outbox_target_schema_version','1')", [])
                    .map_err(|e| format!("MIGRATE_OPENCODE_OUTBOX: 迁移 OpenCode 待发表失败: {e}"))?;
            }
            tx.commit()
                .map_err(|e| format!("MIGRATE_OPENCODE_OUTBOX: 迁移 OpenCode 待发表失败: {e}"))?;
        }
    } else {
        log::warn!("OpenCode 专属形状已局部禁用：跳过路由版本补列与旧 outbox 回填");
    }

    // tps_point.cadence_ms（独立复核 R11）：老库的点表无此列 → 补加可空列（旧行 NULL = 无节奏信息，
    // 前端不据此断线）；schema::init 的 CREATE IF NOT EXISTS 对已存在表不生效，须 ALTER 补齐
    if !column_exists(conn, "tps_point", "cadence_ms") {
        conn.execute("ALTER TABLE tps_point ADD COLUMN cadence_ms INTEGER", [])
            .map_err(|e| format!("MIGRATE_FAIL: 迁移失败: {}", e))?;
    }

    // tps_observation.response_elapsed_ms（V2 Task 1）：老库的事实表无此列 → 补加可空列
    // （旧行 NULL = 旧记录无显式响应窗，读取层走旧流式有效性的兼容路径，不回填不猜测）；
    // 同上须 ALTER 幂等补齐。**只动 TPS 域三表，绝不触碰旧 usage_* 账本与游标**
    if !column_exists(conn, "tps_observation", "response_elapsed_ms") {
        conn.execute(
            "ALTER TABLE tps_observation ADD COLUMN response_elapsed_ms INTEGER",
            [],
        )
        .map_err(|e| format!("MIGRATE_FAIL: 迁移失败: {}", e))?;
    }

    // 检查 extension 表是否有 manifest_path 列
    if !column_exists(conn, "extensions", "manifest_path") {
        conn.execute("ALTER TABLE extensions ADD COLUMN manifest_path TEXT", [])
            .map_err(|e| format!("MIGRATE_FAIL: 迁移失败: {}", e))?;
    }
    if !column_exists(conn, "extensions", "permissions") {
        conn.execute("ALTER TABLE extensions ADD COLUMN permissions TEXT", [])
            .map_err(|e| format!("MIGRATE_FAIL: 迁移失败: {}", e))?;
    }
    if !column_exists(conn, "extensions", "min_runtime") {
        conn.execute("ALTER TABLE extensions ADD COLUMN min_runtime TEXT", [])
            .map_err(|e| format!("MIGRATE_FAIL: 迁移失败: {}", e))?;
    }

    // 旧版 extensions 表没有 suite/source_tool/is_native，会导致资源列表和补链读不到历史数据
    if !column_exists(conn, "extensions", "suite") {
        conn.execute("ALTER TABLE extensions ADD COLUMN suite TEXT", [])
            .map_err(|e| format!("MIGRATE_EXT_FIELDS_FAIL: 迁移扩展资源字段失败: {}", e))?;
    }
    if !column_exists(conn, "extensions", "source_tool") {
        conn.execute("ALTER TABLE extensions ADD COLUMN source_tool TEXT", [])
            .map_err(|e| format!("MIGRATE_EXT_FIELDS_FAIL: 迁移扩展资源字段失败: {}", e))?;
    }
    if !column_exists(conn, "extensions", "is_native") {
        conn.execute(
            "ALTER TABLE extensions ADD COLUMN is_native INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| format!("MIGRATE_EXT_FIELDS_FAIL: 迁移扩展资源字段失败: {}", e))?;
    }

    // #172：Codex Desktop IPC 能力账本补 fingerprint 列（官方 schema 探针的内容指纹，
    // 只对 capability='schema' 的行有意义）。新库由 schema.rs 的建表 DDL 直接带上；
    // 老库（表已存在、缺列）在此幂等补列——**不加会读列失败**（no such column）。
    if !column_exists(conn, "codex_ipc_probe", "fingerprint") {
        conn.execute(
            "ALTER TABLE codex_ipc_probe ADD COLUMN fingerprint TEXT",
            [],
        )
        .map_err(|e| format!("MIGRATE_FAIL: 迁移失败: {}", e))?;
    }
    // F03（2026-11-26 review 修复轮次 1）：通用注入队列的「保留待处理」原因列。
    // held 行不是 pending（自动派发/对账永不领取），但必须持久可见（/session-queue
    // 返回 state=held + reason）且阻塞同会话后继，直到用户显式重试/撤回/编辑。
    // 新库由 schema.rs 建表 DDL 直接带上；老库（表已存在、缺列）在此幂等补列——
    // 不加会读列失败（no such column）。
    if table_exists(conn, "inject_queue") && !column_exists(conn, "inject_queue", "held_reason") {
        conn.execute("ALTER TABLE inject_queue ADD COLUMN held_reason TEXT", [])
            .map_err(|e| format!("MIGRATE_INJECT_QUEUE_HELD_FAIL: 补 held_reason 列失败: {e}"))?;
    }
    // R01（2026-11-26 第二轮 review 修复）：持久化派发状态两列（R01–R03 共用）。
    // dispatch_reserved_at 非 NULL = 正文写入前已占位（自动路径不得重领）；
    // recovery_reason 非 NULL = 正文可能已写入但落账失败，重启后按「待人工核对」
    // 处理。新库由 schema.rs 建表 DDL 直接带上；老库在此幂等补列——不加会读列失败
    // （no such column）。**老行两列 NULL = 旧语义（未占位/无待核对），仍可自动派发**
    // （语义迁移纪律：新列缺省值必须等于旧语义，否则升级后历史排队行全部卡死）。
    if table_exists(conn, "inject_queue")
        && !column_exists(conn, "inject_queue", "dispatch_reserved_at")
    {
        conn.execute(
            "ALTER TABLE inject_queue ADD COLUMN dispatch_reserved_at INTEGER",
            [],
        )
        .map_err(|e| {
            format!("MIGRATE_INJECT_QUEUE_DISPATCH_FAIL: 补 dispatch_reserved_at 列失败: {e}")
        })?;
    }
    if table_exists(conn, "inject_queue") && !column_exists(conn, "inject_queue", "recovery_reason")
    {
        conn.execute(
            "ALTER TABLE inject_queue ADD COLUMN recovery_reason TEXT",
            [],
        )
        .map_err(|e| {
            format!("MIGRATE_INJECT_QUEUE_RECOVERY_FAIL: 补 recovery_reason 列失败: {e}")
        })?;
    }
    // R01 修复轮 1：占位**所有权 token**（与 dispatch_reserved_at 同批写入）。
    // 为什么必须单独一列：CAS 输家（没占到）在结算时不得清掉赢家的占位——只靠
    // 「按 id 清」会把赢家已写入正文的那条打回 pending，重启即重发。
    // 老行 NULL = 无占位（旧语义，仍可自动派发）。
    if table_exists(conn, "inject_queue") && !column_exists(conn, "inject_queue", "dispatch_token")
    {
        conn.execute(
            "ALTER TABLE inject_queue ADD COLUMN dispatch_token TEXT",
            [],
        )
        .map_err(|e| {
            format!("MIGRATE_INJECT_QUEUE_DISPATCH_TOKEN_FAIL: 补 dispatch_token 列失败: {e}")
        })?;
    }
    // R02（2026-11-26 第二轮 review 修复）：**跨进程接力屏障表**。老库完全没有这张表
    // ——建表必须幂等可重入（`IF NOT EXISTS`），且不依赖 inject_queue 是否存在
    // （两表相互独立；缺队列表时屏障无行可指，但建空表无害）。
    // 老库升级后屏障表为空 = 「无在途接力」——与旧语义一致：下一个可输入态由启动
    // 对账按当时快照重新判定（本任务**不放宽**这一行为，只是不再把已派出但未观测
    // 回合的记录丢在重启里）。
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS inject_relay_barriers (
             session_id          TEXT PRIMARY KEY,
             item_id             INTEGER NOT NULL,
             phase               TEXT NOT NULL CHECK(phase IN ('awaiting_turn_start','awaiting_terminal')),
             dispatch_scan_epoch INTEGER NOT NULL,
             agent_type          TEXT NOT NULL,
             boot_id             TEXT NOT NULL,
             committed           INTEGER NOT NULL DEFAULT 0,
             target_pid          INTEGER NOT NULL DEFAULT 0,
             pending_turn_epoch   INTEGER,
             updated_at          INTEGER NOT NULL,
             previous_turn_id    TEXT,
             target_turn_id      TEXT,
             pending_turn_id     TEXT,
             source_channel      TEXT NOT NULL DEFAULT '',
             dispatch_action_id  TEXT NOT NULL DEFAULT ''
         );",
    )
    .map_err(|e| format!("MIGRATE_INJECT_RELAY_BARRIERS_FAIL: 建接力屏障表失败: {e}"))?;
    // R02 修复轮次 1（2026-11-27）：屏障表补三列——agent_type（事件归属）/ boot_id
    // （进程代际）/ committed（0=占位预写、1=正文已提交）。上一版建出的表只有前五列，
    // 这里逐列幂等补；新表由上面的 `CREATE TABLE` 直接带齐，`column_exists` 早退。
    //
    // **老库（含上一版建出的屏障表）的旧行**：`agent_type` / `boot_id` 用空串填充、
    // `committed` 用 DEFAULT 0（= 占位预写）。语义保守：空 boot_id 与任何真实 boot
    // 都不同 → 视为「上一个进程代际」，事件可直接推进；committed=0 要求先经提交
    // 落账，最坏情形是该会话停滞到下一次真实跃迁/显式动作，绝不提前放行后继。
    if table_exists(conn, "inject_relay_barriers") {
        for (column, ddl) in [
            (
                "agent_type",
                "ALTER TABLE inject_relay_barriers ADD COLUMN agent_type TEXT NOT NULL DEFAULT ''",
            ),
            (
                "boot_id",
                "ALTER TABLE inject_relay_barriers ADD COLUMN boot_id TEXT NOT NULL DEFAULT ''",
            ),
            (
                "committed",
                "ALTER TABLE inject_relay_barriers ADD COLUMN committed INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "pending_turn_epoch",
                "ALTER TABLE inject_relay_barriers ADD COLUMN pending_turn_epoch INTEGER",
            ),
            // R03-3（Major 1）：屏障绑定派发目标 pid。老行 DEFAULT 0 = 不可核验 →
            // 推进条件与放行条件一律拒绝（保守：宁可停用自动接力，也不让改绑后的
            // 会话借旧进程的证据放行后继）。幂等：`column_exists` 早退。
            (
                "target_pid",
                "ALTER TABLE inject_relay_barriers ADD COLUMN target_pid INTEGER NOT NULL DEFAULT 0",
            ),
            // Follow-up R02：旧行 NULL/空串 = 无真实 turn 归属，读取侧一律保持阻塞。
            (
                "previous_turn_id",
                "ALTER TABLE inject_relay_barriers ADD COLUMN previous_turn_id TEXT",
            ),
            (
                "target_turn_id",
                "ALTER TABLE inject_relay_barriers ADD COLUMN target_turn_id TEXT",
            ),
            (
                "pending_turn_id",
                "ALTER TABLE inject_relay_barriers ADD COLUMN pending_turn_id TEXT",
            ),
            (
                "source_channel",
                "ALTER TABLE inject_relay_barriers ADD COLUMN source_channel TEXT NOT NULL DEFAULT ''",
            ),
            (
                "dispatch_action_id",
                "ALTER TABLE inject_relay_barriers ADD COLUMN dispatch_action_id TEXT NOT NULL DEFAULT ''",
            ),
        ] {
            if !column_exists(conn, "inject_relay_barriers", column) {
                conn.execute(ddl, []).map_err(|e| {
                    format!("MIGRATE_INJECT_RELAY_BARRIERS_FAIL: 补 {column} 列失败: {e}")
                })?;
            }
        }
    }
    // S1（2026-10-23 设计 §3.2）：成功证据与最近失败观测分离——补两列成功证据列。
    // 幂等可重入；**不改任何旧行的既有列值**（「老数据」由读侧 has_evidence 按
    // state∈probed|verified 兼容识别，写侧失败观测落账时按旧值提升，见 DAO）。
    // 先补暂停归属列，旧行在下方复合主键重建完成后逐行补令牌。
    if !column_exists(conn, "codex_queue_pause", "pause_token") {
        conn.execute(
            "ALTER TABLE codex_queue_pause ADD COLUMN pause_token TEXT",
            [],
        )
        .map_err(|e| {
            format!(
                "MIGRATE_QUEUE_PAUSE_TOKEN_FAIL: 老库补列 codex_queue_pause.pause_token 失败: {e}"
            )
        })?;
    }
    // P3（2026-10-30）：停止类暂停绑定其等待的回合（打断/取消端点的 expectedTurnId
    // 安全阀）——settle 路径按该 Turn 的终态证据自动清除停止类暂停行；旧行 NULL =
    // 未绑定，保守保留（仅显式 resume 可清）。幂等可重入；必须在下方 R-T2 整表
    // 重建之前执行（重建的 SELECT 携带本列）。
    if !column_exists(conn, "codex_queue_pause", "pause_turn_id") {
        conn.execute(
            "ALTER TABLE codex_queue_pause ADD COLUMN pause_turn_id TEXT",
            [],
        )
        .map_err(|e| {
            format!(
                "MIGRATE_QUEUE_PAUSE_TURN_FAIL: 老库补列 codex_queue_pause.pause_turn_id 失败: {e}"
            )
        })?;
    }
    // 合并发送：批次成员需冻结各自的签名状态（回队时按原样恢复正文，不能二次
    // 签名/换正文）。schema 建表已含该列，但**早期建出的库只有 3 列**——补列幂等，
    // 老行按 0（未签名）回填，命中时与旧行为一致。
    if table_exists(conn, "codex_send_batch_members")
        && !column_exists(conn, "codex_send_batch_members", "signature_applied")
    {
        conn.execute(
            "ALTER TABLE codex_send_batch_members ADD COLUMN signature_applied INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| {
            format!(
                "MIGRATE_BATCH_SIGNATURE_FAIL: 老库补列 codex_send_batch_members.signature_applied 失败: {e}"
            )
        })?;
    }
    // R05：优先处理「停止尝试未知结果」幂等归属列（旧行 NULL = 未做过停止尝试；
    // 非 NULL = 同 actionId 重放先读本记录，不得再次发停止帧）。与动作行同生命周期，
    // 重启不丢。
    if !column_exists(conn, "codex_actions", "stop_attempt_reason") {
        conn.execute(
            "ALTER TABLE codex_actions ADD COLUMN stop_attempt_reason TEXT",
            [],
        )
        .map_err(|e| {
            format!(
                "MIGRATE_CODEX_STOP_ATTEMPT_FAIL: 老库补列 codex_actions.stop_attempt_reason 失败: {e}"
            )
        })?;
    }
    // C02（R05 残留收口）：停止尝试的持久占有状态列——占有在首次可能写出 interrupt
    // 之前 CAS 落库（'claimed'），覆盖「writer 已写出帧后 handler 被取消/服务退出」
    // 的事后记录盲窗；首写前明确零投递才释放（'released'，允许显式新尝试）。
    // 老库行恒 NULL：读侧兼容识别——NULL + stop_attempt_reason 非 NULL = C02 前已
    // 记录的未知结果（重放同样不再发停止帧），NULL + NULL = 未占有（行为不变）。
    if !column_exists(conn, "codex_actions", "stop_attempt_state") {
        conn.execute(
            "ALTER TABLE codex_actions ADD COLUMN stop_attempt_state TEXT",
            [],
        )
        .map_err(|e| {
            format!(
                "MIGRATE_CODEX_STOP_ATTEMPT_STATE_FAIL: 老库补列 codex_actions.stop_attempt_state 失败: {e}"
            )
        })?;
    }
    // R06：越队授权补尝试代际列（旧行 = attempt 1，行为不变）。优先处理路径在
    // 「上次明确零投递回队、动作仍 queued」时把已消费授权重铸为下一 attempt
    //（下一次用户授权独立可 CAS）；老库行恒可被重铸，语义与旧行为兼容。
    if !column_exists(conn, "codex_bypass_grant", "attempt") {
        conn.execute(
            "ALTER TABLE codex_bypass_grant ADD COLUMN attempt INTEGER NOT NULL DEFAULT 1",
            [],
        )
        .map_err(|e| {
            format!(
                "MIGRATE_CODEX_BYPASS_ATTEMPT_FAIL: 老库补列 codex_bypass_grant.attempt 失败: {e}"
            )
        })?;
    }
    // R17：契约证据缓存必须能核对**当前包内容**（同 build/CLI 但包被替换时，旧结论
    // 不得安装）。新增两列记录取证时的包文件大小与 mtime；老行 NULL = 未记录 →
    // 读侧按"未能核对"处理（重新识别，不猜）。
    for (column, ddl) in [
        (
            "package_size",
            "ALTER TABLE codex_ipc_contract_evidence ADD COLUMN package_size INTEGER",
        ),
        (
            "package_mtime_ms",
            "ALTER TABLE codex_ipc_contract_evidence ADD COLUMN package_mtime_ms INTEGER",
        ),
    ] {
        if !column_exists(conn, "codex_ipc_contract_evidence", column) {
            conn.execute(ddl, []).map_err(|e| {
                format!("MIGRATE_CONTRACT_EVIDENCE_PKG_FAIL: 老库补契约证据包指纹列失败: {e}")
            })?;
        }
    }
    if !column_exists(conn, "codex_ipc_probe", "evidence_at") {
        conn.execute(
            "ALTER TABLE codex_ipc_probe ADD COLUMN evidence_at INTEGER",
            [],
        )
        .map_err(|e| format!("MIGRATE_FAIL: 迁移失败: {}", e))?;
    }
    if !column_exists(conn, "codex_ipc_probe", "evidence_stage") {
        conn.execute(
            "ALTER TABLE codex_ipc_probe ADD COLUMN evidence_stage TEXT",
            [],
        )
        .map_err(|e| format!("MIGRATE_FAIL: 迁移失败: {}", e))?;
    }
    // 复审 R-T1：`codex_write_revoke` 升级为**两态行**（revoked_at 可空 + 新增
    // claimed_at 列）——旧表 `revoked_at NOT NULL` 且无 claimed_at，SQLite 无法
    // ALTER 列约束，只能整表重建。旧行全部是撤销行（revoked_at 原样保留，语义
    // 不变）；重建幂等（新形状已有 claimed_at → 跳过）。无该表（全新库）时由
    // schema::init 直接建新形状，本块跳过。
    if !column_exists(conn, "codex_write_revoke", "claimed_at")
        && conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='codex_write_revoke'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0
    {
        conn.execute_batch(
            "BEGIN IMMEDIATE;
             CREATE TABLE codex_write_revoke_migrated (
                 action_id  TEXT PRIMARY KEY,
                 revoked_at INTEGER,
                 reason     TEXT,
                 claimed_at INTEGER
             );
             INSERT INTO codex_write_revoke_migrated (action_id, revoked_at, reason)
                 SELECT action_id, revoked_at, reason FROM codex_write_revoke;
             DROP TABLE codex_write_revoke;
             ALTER TABLE codex_write_revoke_migrated RENAME TO codex_write_revoke;
             COMMIT;",
        )
        .map_err(|e| {
            format!("MIGRATE_WRITE_REVOKE_TWO_STATE_FAIL: codex_write_revoke 两态行重建失败: {e}")
        })?;
    }
    // 复审 R-T2：`codex_queue_pause` 升级为**按 token 多行共存**（复合主键
    // thread_id+pause_token）——旧表 `thread_id` 单列主键只容一行，第二个打断的
    // 前置保护落不进（ON CONFLICT DO NOTHING），首个打断失败撤回后后受理打断
    // 的暂停保护随之丢失（R-T2 反向定序）。SQLite 无法改主键，整表重建；旧行
    // 原样保留（NULL token 行与 token 行共存，NULL 在复合主键中互异）。幂等：
    // 新形状（pause_token 在主键中）跳过；全新库由 schema::init 直接建新形状。
    // 顺序：必须在上方 pause_token 补列之后（最老库先补列再重建）。
    {
        let composite_pk = conn
            .prepare("PRAGMA table_info(codex_queue_pause)")
            .ok()
            .map(|mut stmt| {
                stmt.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(5)?)))
                    .ok()
                    .map(|rows| {
                        rows.filter_map(Result::ok)
                            .any(|(name, pk)| name == "pause_token" && pk > 0)
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        let table_present = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='codex_queue_pause'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0;
        if table_present && !composite_pk {
            conn.execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE codex_queue_pause_migrated (
                     thread_id    TEXT NOT NULL,
                     paused_at    INTEGER NOT NULL,
                     pause_reason TEXT NOT NULL,
                     pause_token  TEXT,
                     pause_turn_id TEXT,
                     PRIMARY KEY (thread_id, pause_token)
                 );
                 INSERT INTO codex_queue_pause_migrated (thread_id, paused_at, pause_reason, pause_token, pause_turn_id)
                     SELECT thread_id, paused_at, pause_reason, pause_token, pause_turn_id FROM codex_queue_pause;
                 DROP TABLE codex_queue_pause;
                 ALTER TABLE codex_queue_pause_migrated RENAME TO codex_queue_pause;
                 COMMIT;",
            )
            .map_err(|e| {
                format!("MIGRATE_QUEUE_PAUSE_MULTI_TOKEN_FAIL: codex_queue_pause 多行共存重建失败: {e}")
            })?;
        }
    }
    // 在多行表重建后补列。旧暂停只补稳定身份，不从时间或行序猜测组合关系。
    for column in ["priority_action_id", "linked_pause_token"] {
        if !column_exists(conn, "codex_queue_pause", column) {
            conn.execute(
                &format!("ALTER TABLE codex_queue_pause ADD COLUMN {column} TEXT"),
                [],
            )
            .map_err(|e| format!("MIGRATE_QUEUE_PAUSE_TOKEN_FAIL: 迁移 Codex 暂停归属失败: {e}"))?;
        }
    }
    conn.execute(
        "UPDATE codex_queue_pause SET pause_token='legacy:' || lower(hex(randomblob(16)))
         WHERE pause_token IS NULL OR trim(pause_token)=''",
        [],
    )
    .map_err(|e| format!("MIGRATE_QUEUE_PAUSE_TOKEN_FAIL: 补齐 Codex 暂停身份失败: {e}"))?;
    // 终审 F1 + Gate C 裁决（方向 b）+ 复审 R1（一次性化）：清除 bug 时代的假
    // 成功证据——**只跑一次**，持久完成标记与清理**同一事务原子执行**。
    // 背景：S1 的 INSERT 臂曾无条件把 now/stage 写进证据列——首次 failed/inconclusive
    // 的行带上「从未成功」的证据（复用门与 DTO 据此误报已取证、跳过重试）。bug 写出
    // 的假证据经 ON CONFLICT 的 COALESCE 保留臂**跨重试/跨重启累积**（attempts 推到
    // ≥2），行级与真「成功后失败」不可判别——裁决：清除全部 failed|inconclusive 行
    // 的证据列（表未发版，代价 = 少数真「成功后失败」行重探一次，可接受）。
    // R1（P1）：无版本的 UPDATE 会在**每次启动**重复执行——历史修复完成后，新产生
    // 的真「成功→暂时失败」证据也会被清，直接违反成功跨重启保留。修法：专用完成
    // 标记表（`codex_ipc_probe_fake_evidence_purge_done`）为持久凭据——标记表缺席时
    // 进入本块：清理 UPDATE、建标记表、落标记行在**同一事务**内提交（原子；无待清
    // 行也落标记）；标记在位则永久跳过（后续新增的真证据绝不复发被清）。
    // 不触其他表。
    {
        let already_done = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' \
                 AND name='codex_ipc_probe_fake_evidence_purge_done'",
                [],
                |_| Ok(()),
            )
            .is_ok();
        if !already_done {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| format!("MIGRATE_FAIL: 清理事务开启失败: {}", e))?;
            let cleaned = tx
                .execute(
                    "UPDATE codex_ipc_probe
                         SET evidence_at = NULL, evidence_stage = NULL
                     WHERE state IN ('failed', 'inconclusive')
                       AND evidence_at IS NOT NULL",
                    [],
                )
                .map_err(|e| format!("MIGRATE_FAIL: 清除假证据失败: {}", e))?;
            tx.execute(
                "CREATE TABLE codex_ipc_probe_fake_evidence_purge_done (
                     done_at INTEGER NOT NULL
                 )",
                [],
            )
            .map_err(|e| format!("MIGRATE_FAIL: 建清理标记表失败: {}", e))?;
            tx.execute(
                "INSERT INTO codex_ipc_probe_fake_evidence_purge_done (done_at) \
                 VALUES (strftime('%s','now') * 1000)",
                [],
            )
            .map_err(|e| format!("MIGRATE_FAIL: 落清理标记失败: {}", e))?;
            tx.commit()
                .map_err(|e| format!("MIGRATE_FAIL: 清理事务提交失败: {}", e))?;
            if cleaned > 0 {
                log::warn!(
                    "codex_ipc: 已一次性清除 {cleaned} 行 bug 时代的假成功证据（表未发版；\
                     含真「成功后失败」行的代价重探；完成标记已落，此后不再执行）"
                );
            }
        }
    }

    // 预设 v2（spec §4）：presets 补描述/类型/绑定工具三列（新表由 schema.rs IF NOT EXISTS 覆盖）
    for (col, ddl) in [
        (
            "description",
            "ALTER TABLE presets ADD COLUMN description TEXT NOT NULL DEFAULT ''",
        ),
        (
            "scope",
            "ALTER TABLE presets ADD COLUMN scope TEXT NOT NULL DEFAULT 'universal'",
        ),
        (
            "bound_tool",
            "ALTER TABLE presets ADD COLUMN bound_tool TEXT",
        ),
    ] {
        if !column_exists(conn, "presets", col) {
            conn.execute(ddl, []).map_err(|e| {
                format!("MIGRATE_PRESET_COL_FAIL: 迁移 presets.{} 失败: {}", col, e)
            })?;
        }
    }

    // 根据旧表记录回填来源工具
    conn.execute_batch(
        "UPDATE extensions SET source_tool = 'claude'
            WHERE kind = 'skill' AND source_tool IS NULL
              AND (source_path LIKE '%/.claude/skills/%' OR tags = 'claude');
         UPDATE extensions SET source_tool = 'codex'
            WHERE kind = 'skill' AND source_tool IS NULL
              AND (source_path LIKE '%/.codex/skills/%'
                   OR source_path LIKE '%/.agents/skills/%'
                   OR tags = 'codex');
         UPDATE extensions SET source_tool = 'opencode'
            WHERE kind = 'skill' AND source_tool IS NULL
              AND (source_path LIKE '%/.config/opencode/skills/%' OR tags = 'opencode');
         UPDATE extensions SET source_tool = 'openclaw'
            WHERE kind = 'skill' AND source_tool IS NULL
              AND (source_path LIKE '%/.openclaw/skills/%' OR tags = 'openclaw');",
    )
    .map_err(|e| format!("MIGRATE_SOURCE_TOOL_FAIL: 回填来源工具失败: {}", e))?;

    // 015：native_extensions 表从未被业务写入，移除（历史库中 DROP）
    conn.execute_batch("DROP TABLE IF EXISTS native_extensions;")
        .map_err(|e| {
            format!(
                "MIGRATE_DROP_NATIVE_EXT_FAIL: 移除 native_extensions 失败: {}",
                e
            )
        })?;

    // M2（远程接入）：已配对设备表（cookie deviceId 跨重启持久）
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS remote_devices (
             id TEXT PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             ua TEXT NOT NULL DEFAULT '',
             origin_ip TEXT NOT NULL DEFAULT '',
             fingerprint TEXT NOT NULL DEFAULT '',
             via TEXT NOT NULL DEFAULT '',
             first_paired_at INTEGER NOT NULL DEFAULT 0,
             last_seen_at INTEGER NOT NULL DEFAULT 0,
             revoked INTEGER NOT NULL DEFAULT 0,
             validity_gap INTEGER NOT NULL DEFAULT 0
         );",
    )
    .map_err(|e| format!("MIGRATE_REMOTE_DEVICES_FAIL: 建 remote_devices 失败: {}", e))?;

    // M5 A1：设备指纹（sha256(UA|"|"|origin_ip) hex 小写，同浏览器重绑 upsert 的去重键）
    // 与接入通道（ASCII 枚举 "local"|"lan"|"quick"|"named"）两列——
    // 存量库走 ALTER（新库已由上方建表语句直建，column_exists 短路）。
    // SQLite 加 NOT NULL 列必须带 DEFAULT。存量行取 DEFAULT 空串：指纹算法在 Rust 侧
    // 无法在 SQL 内回填，空串也永不与真实指纹撞键（只影响首次重连多一行，可接受）
    if !column_exists(conn, "remote_devices", "fingerprint") {
        conn.execute(
            "ALTER TABLE remote_devices ADD COLUMN fingerprint TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|e| format!("MIGRATE_DEVICE_FINGERPRINT_FAIL: 迁移设备指纹列失败: {}", e))?;
    }
    if !column_exists(conn, "remote_devices", "via") {
        conn.execute(
            "ALTER TABLE remote_devices ADD COLUMN via TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|e| format!("MIGRATE_DEVICE_VIA_FAIL: 迁移设备 via 列失败: {}", e))?;
    }

    // 0 只表示升级以来未记录过有效期中断。配对不依赖任何工具的表。
    if !column_exists(conn, "remote_devices", "validity_gap") {
        conn.execute(
            "ALTER TABLE remote_devices ADD COLUMN validity_gap INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| format!("MIGRATE_DEVICE_VALIDITY_FAIL: 迁移设备有效期中断计数失败: {e}"))?;
    }

    // ---- 用量账本（计划①）②：其余列逐列补齐 ----
    // 新库已由 schema.rs 直建，column_exists 全部短路。**幂等**是硬要求（重复调用不得重复加列）。
    // 注：usage_detail 的 day_key 那条已被上面的重建分支覆盖（且它是索引引用列，缺失时 init 会先
    // panic → 实际不可达，仅作纵深防御保留）；tool_stats 不进任何索引，是本循环里唯一可达的
    // usage_detail 补列路径。
    for (table, col, ddl) in [
        (
            "codex_actions",
            "async_answer_route",
            "ALTER TABLE codex_actions ADD COLUMN async_answer_route TEXT",
        ),
        (
            "usage_detail",
            "day_key",
            "ALTER TABLE usage_detail ADD COLUMN day_key TEXT NOT NULL DEFAULT ''",
        ),
        (
            "usage_detail",
            "tool_stats",
            "ALTER TABLE usage_detail ADD COLUMN tool_stats TEXT NOT NULL DEFAULT ''",
        ),
        (
            "usage_daily",
            "user_est",
            // 可空、无默认（R1）：老库补列后该列全为 NULL = 「不可得」，与语义一致
            "ALTER TABLE usage_daily ADD COLUMN user_est INTEGER",
        ),
        (
            "usage_cursor",
            "mtime_ms",
            "ALTER TABLE usage_cursor ADD COLUMN mtime_ms INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "usage_cursor",
            "file_size",
            "ALTER TABLE usage_cursor ADD COLUMN file_size INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "usage_cursor",
            "state_json",
            "ALTER TABLE usage_cursor ADD COLUMN state_json TEXT NOT NULL DEFAULT ''",
        ),
        (
            "usage_session",
            "originator",
            "ALTER TABLE usage_session ADD COLUMN originator TEXT",
        ),
        (
            "usage_session",
            "project_path_raw",
            "ALTER TABLE usage_session ADD COLUMN project_path_raw TEXT NOT NULL DEFAULT ''",
        ),
        (
            "usage_session",
            "project_realpath",
            "ALTER TABLE usage_session ADD COLUMN project_realpath TEXT NOT NULL DEFAULT ''",
        ),
    ] {
        if !column_exists(conn, table, col) {
            conn.execute(ddl, []).map_err(|e| {
                format!("MIGRATE_TABLE_COL_FAIL: 迁移 {}.{} 失败: {}", table, col, e)
            })?;
        }
    }
    // Codex 动作账本：人工解除屏障标记列——additive 幂等迁移；可空、无默认
    // （存量行全 NULL = 从未人工解除，无回填需求）。
    if !column_exists(conn, "codex_actions", "barrier_force_released_at") {
        conn.execute(
            "ALTER TABLE codex_actions ADD COLUMN barrier_force_released_at INTEGER",
            [],
        )
        .map_err(|e| {
            format!(
                "MIGRATE_CODEX_BARRIER_RELEASE_FAIL: 迁移 codex_actions.barrier_force_released_at 失败: {}",
                e
            )
        })?;
    }
    // 签名开关冻结值（2026-10-20 复审）：登记时固定该动作的签名形态，排队期间
    // 改设置/重启/同 actionId 重试都不改变既定正文。旧行补列后保持 NULL = 升级前
    // 语义（恒带签名），不误改已完成动作。
    if !column_exists(conn, "codex_actions", "effect_probe_key") {
        conn.execute_batch(
            "ALTER TABLE codex_actions ADD COLUMN effect_probe_key TEXT;
             ALTER TABLE codex_actions ADD COLUMN effect_package_sha256 TEXT;
             ALTER TABLE codex_actions ADD COLUMN effect_rule_version INTEGER;",
        )
        .map_err(|e| format!("MIGRATE_EFFECT_TARGET_FAIL: 迁移效果归属列失败: {e}"))?;
    }
    if !column_exists(conn, "codex_actions", "signature_applied") {
        conn.execute(
            "ALTER TABLE codex_actions ADD COLUMN signature_applied INTEGER",
            [],
        )
        .map_err(|e| {
            format!(
                "MIGRATE_SIGNATURE_APPLIED_FAIL: 迁移 codex_actions.signature_applied 失败: {}",
                e
            )
        })?;
    }

    // W4 用途行绑定冻结时的原票摘要（2026-12-04 复审 P1-C）：同一 action 重新
    // 签发的另一张票不得结案本用途行。可空、无默认——存量行为 NULL = 未绑定，
    // 结案事务按“旧行不可结案”fail-closed 处理，绝不回填猜测值。
    if table_exists(conn, "codex_uia_w4_purpose")
        && !column_exists(conn, "codex_uia_w4_purpose", "ticket_digest")
    {
        conn.execute(
            "ALTER TABLE codex_uia_w4_purpose ADD COLUMN ticket_digest TEXT",
            [],
        )
        .map_err(|e| {
            format!(
                "MIGRATE_UIA_W4_PURPOSE_TICKET_FAIL: 迁移 codex_uia_w4_purpose.ticket_digest 失败: {e}"
            )
        })?;
    }

    // T6 P1-1（2026-12-08）：手机 bind 登记的原草稿元组。可空、无默认——存量
    // 用途行全部保持 NULL = 旧行：继续占用动作、不反推、不可再认领/走普通路由/
    // 授权 prepare/clear；既存终态仍按原有同主体/同正文/原票权限纯 SELECT 回放。
    for (column, ddl) in [
        (
            "draft_generation",
            "ALTER TABLE codex_uia_w4_purpose ADD COLUMN draft_generation TEXT",
        ),
        (
            "draft_revision",
            "ALTER TABLE codex_uia_w4_purpose ADD COLUMN draft_revision INTEGER",
        ),
        (
            "purpose_revision",
            "ALTER TABLE codex_uia_w4_purpose ADD COLUMN purpose_revision INTEGER",
        ),
    ] {
        if table_exists(conn, "codex_uia_w4_purpose")
            && !column_exists(conn, "codex_uia_w4_purpose", column)
        {
            conn.execute(ddl, []).map_err(|e| {
                format!(
                    "MIGRATE_UIA_W4_PURPOSE_BINDING_FAIL: 迁移 codex_uia_w4_purpose.{column} 失败: {e}"
                )
            })?;
        }
    }

    // 老库 day_key 空串回填（派生列口径：strftime 不可用于 'YYYY-MM-DDTHH' 形态，用 substr）
    conn.execute(
        "UPDATE usage_detail SET day_key = substr(hour_key, 1, 10) WHERE day_key = ''",
        [],
    )
    .map_err(|e| {
        format!(
            "MIGRATE_USAGE_DAYKEY_FAIL: 回填 usage_detail.day_key 失败: {}",
            e
        )
    })?;

    // 手动覆盖价币种（2026-10-20）：存量行一律 USD（旧语义），新行由 UI 选择 USD/CNY。
    if !column_exists(conn, "usage_price_override", "currency") {
        conn.execute(
            "ALTER TABLE usage_price_override ADD COLUMN currency TEXT NOT NULL DEFAULT 'USD' CHECK(currency IN ('USD','CNY'))",
            [],
        )
        .map_err(|e| format!("MIGRATE_OVERRIDE_CURRENCY_FAIL: 迁移覆盖价币种失败: {}", e))?;
    }

    // 分时价格（2026-10-21）：存量规则一律固定价（time_enabled=0），分时列补空。
    for (column, ddl) in [
        (
            "time_enabled",
            "ALTER TABLE usage_price_override ADD COLUMN time_enabled INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "time_timezone",
            "ALTER TABLE usage_price_override ADD COLUMN time_timezone TEXT NOT NULL DEFAULT 'asiaShanghai'",
        ),
        (
            "time_windows",
            "ALTER TABLE usage_price_override ADD COLUMN time_windows TEXT",
        ),
        (
            "offpeak_input_scaled",
            "ALTER TABLE usage_price_override ADD COLUMN offpeak_input_scaled INTEGER",
        ),
        (
            "offpeak_cache_read_scaled",
            "ALTER TABLE usage_price_override ADD COLUMN offpeak_cache_read_scaled INTEGER",
        ),
        (
            "offpeak_cache_write_scaled",
            "ALTER TABLE usage_price_override ADD COLUMN offpeak_cache_write_scaled INTEGER",
        ),
        (
            "offpeak_output_scaled",
            "ALTER TABLE usage_price_override ADD COLUMN offpeak_output_scaled INTEGER",
        ),
    ] {
        if !column_exists(conn, "usage_price_override", column) {
            conn.execute(ddl, []).map_err(|e| {
                format!(
                    "MIGRATE_OVERRIDE_TIME_FAIL: 迁移 usage_price_override.{column} 失败: {}",
                    e
                )
            })?;
        }
    }

    // 计划任务 5 修订 R1（I-3）：动作账本需要「进程代次」列，只用来判定遗留 dispatching
    // 行是否属于**当前进程**。本表只在本计划内出现过（未随任何发布版出库），故对已有库
    // 只做一次幂等补列；新库由 schema::init 直接带列建立。
    // 2026-12-06 修复：下面三段补列**不依赖** `opencode_legacy_ready`——旧路形状告警
    // （legacy_ready=false）时只要动作表还在，也必须补出 permission_rule_json，
    // 否则「永久允许」的 claim 冻结写入会缺列失败，审批卡被永久锁死。守卫只保留
    // 「动作表存在 action_id 列」这一前提（表不在/形状根本不认识则自然跳过，不 ALTER）。
    if !opencode_legacy_ready {
        log::warn!(
            "OpenCode 专属形状已局部禁用：native actions 专属补列仍无条件执行（旧路形状告警）"
        );
    }
    if column_exists(conn, "opencode_native_actions", "action_id")
        && !column_exists(conn, "opencode_native_actions", "dispatch_epoch")
    {
        let migration_error = |e| format!("MIGRATE_OPENCODE_ACTION_EPOCH_FAIL: 补列失败: {e}");
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(migration_error)?;
        // 同一旧库并发启动时，必须在取得写锁后重查。
        if !column_exists(&tx, "opencode_native_actions", "dispatch_epoch") {
            tx.execute(
                "ALTER TABLE opencode_native_actions ADD COLUMN dispatch_epoch TEXT",
                [],
            )
            .map_err(migration_error)?;
        }
        tx.commit().map_err(migration_error)?;
    }
    if column_exists(conn, "opencode_native_actions", "action_id")
        && !column_exists(conn, "opencode_native_actions", "windows_send_binding")
    {
        let migration_error =
            |e| format!("MIGRATE_OPENCODE_WINDOWS_BINDING_FAIL: 补齐 Windows 绑定列失败：{e}");
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(migration_error)?;
        // 同一旧库并发启动时，必须在取得写锁后重查。
        if !column_exists(&tx, "opencode_native_actions", "windows_send_binding") {
            tx.execute(
                "ALTER TABLE opencode_native_actions ADD COLUMN windows_send_binding TEXT",
                [],
            )
            .map_err(migration_error)?;
        }
        tx.commit().map_err(migration_error)?;
    }
    // PermissionAlways 丢回执核对所需的冻结规则列（2026-12-06 架构裁决）：
    // 派发前在 claim 事务内写入规范化 `{"action","resources"}`（含 projectID，见下方）；
    // 旧库幂等补列，历史行保持 NULL（非 always / 升级前动作没有该证据，不推断、不回填）。
    if column_exists(conn, "opencode_native_actions", "action_id")
        && !column_exists(conn, "opencode_native_actions", "permission_rule_json")
    {
        let migration_error = |e| {
            format!("MIGRATE_OPENCODE_PERMISSION_RULE_FAIL: 补齐 OpenCode 永久审批规则列失败：{e}")
        };
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(migration_error)?;
        // 同一旧库并发启动时，必须在取得写锁后重查。
        if !column_exists(&tx, "opencode_native_actions", "permission_rule_json") {
            tx.execute(
                "ALTER TABLE opencode_native_actions ADD COLUMN permission_rule_json TEXT",
                [],
            )
            .map_err(migration_error)?;
        }
        tx.commit().map_err(migration_error)?;
    }

    // 题组摘要独立于旧路形状。旧行保持 NULL，不能用当前页面补写历史证据。
    if column_exists(conn, "opencode_native_actions", "action_id")
        && !column_exists(conn, "opencode_native_actions", "answer_context_sha256")
    {
        let error =
            |e| format!("MIGRATE_OPENCODE_ANSWER_CONTEXT_FAIL: 补齐答题上下文摘要失败：{e}");
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(error)?;
        if !column_exists(&tx, "opencode_native_actions", "answer_context_sha256") {
            tx.execute(
                "ALTER TABLE opencode_native_actions ADD COLUMN answer_context_sha256 TEXT",
                [],
            )
            .map_err(error)?;
        }
        tx.commit().map_err(error)?;
    }

    // 在答题列之后追加，保持新库与升级库的列顺序。旧行不回填。
    let table = "opencode_native_actions";
    let columns = [
        ("window_scope_revision", "TEXT"),
        ("window_scope_version", "INTEGER"),
        ("stop_target_v1", "TEXT"),
        ("previous_dispatch_v1", "TEXT"),
        ("reserve_writer_v1", "TEXT"),
        ("reserve_gap_v1", "INTEGER"),
    ];
    if column_exists(conn, table, "action_id")
        && columns
            .iter()
            .any(|(name, _)| !column_exists(conn, table, name))
    {
        let error = |e| format!("MIGRATE_OPENCODE_WINDOW_SCOPE_FAIL: 补齐原窗成员修订失败：{e}");
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(error)?;
        for (name, kind) in columns {
            if !column_exists(&tx, table, name) {
                tx.execute_batch(&format!(
                    "ALTER TABLE main.{table} ADD COLUMN {name} {kind}"
                ))
                .map_err(error)?;
            }
        }
        tx.commit().map_err(error)?;
    }

    // #239：新增独占账本由 schema::init 幂等安装；既有同名对象不重建。
    // 在完整迁移后也只核验，不把专属域不兼容升级为共享数据库启动失败。
    if crate::database::schema::verify_windows_stop_attempt_schema(conn).is_err() {
        log::warn!("Windows Stop 账本迁移未获形状资格，专属操作保持禁用");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r3_queue_recovery_b1c_upgrade_preserves_only_queue_baseline() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        migrate(&c).unwrap();
        c.execute_batch("ALTER TABLE remote_devices DROP COLUMN validity_gap;
            ALTER TABLE opencode_native_actions DROP COLUMN reserve_gap_v1;
            ALTER TABLE opencode_outbox DROP COLUMN device_gap_v1;
            INSERT INTO remote_devices(id,last_seen_at) VALUES('owner',42);
            INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at,windows_send_binding)
            VALUES ('old','owner','s','svc',42,1,'d','send','hash','queued',1,2,'{  }'),
                   ('reserved','owner','s','svc',42,1,'d','send','hash','not_sent',1,2,NULL);
            INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count,frozen_scope)
            VALUES('old','s','{  }','text',0,'window');").unwrap();
        migrate(&c).unwrap();
        assert!(c
            .query_row(
                "SELECT validity_gap=0 AND last_seen_at=42 FROM remote_devices",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        assert!(c.query_row("SELECT device_gap_v1=0 AND command_json='{  }' AND windows_send_binding='{  }' FROM opencode_outbox JOIN opencode_native_actions USING(action_id)",[],|r|r.get::<_,bool>(0)).unwrap());
        c.execute_batch("UPDATE remote_devices SET validity_gap=2; UPDATE opencode_outbox SET device_gap_v1=NULL;").unwrap();
        migrate(&c).unwrap();
        assert!(c
            .query_row("SELECT validity_gap=2 FROM remote_devices", [], |r| r
                .get::<_, bool>(0))
            .unwrap());
        assert!(c
            .query_row(
                "SELECT device_gap_v1 IS NULL FROM opencode_outbox",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        assert!(c.query_row("SELECT reserve_gap_v1 IS NULL FROM opencode_native_actions WHERE action_id='reserved'", [], |r|r.get::<_,bool>(0)).unwrap());
    }

    #[test]
    fn r3_queue_recovery_migration_and_shape_fault() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn.execute_batch(
            "ALTER TABLE opencode_outbox DROP COLUMN upstream_v1;
             ALTER TABLE opencode_outbox DROP COLUMN dispatch_seq_v1;
             ALTER TABLE opencode_outbox DROP COLUMN dispatch_busy_v1;
             INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count)
             VALUES('old','s','{  }','old',0);",
        ).unwrap();
        for _ in 0..2 {
            migrate(&conn).unwrap();
            let untouched: bool = conn
                .query_row(
                    "SELECT command_json='{  }' AND upstream_v1 IS NULL AND dispatch_seq_v1 IS NULL
                   AND dispatch_busy_v1 IS NULL FROM opencode_outbox WHERE action_id='old'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(untouched);
        }
        conn.execute_batch(
            "DROP INDEX idx_opencode_outbox_dispatch_v1;
            ALTER TABLE opencode_outbox DROP COLUMN dispatch_seq_v1;
            ALTER TABLE opencode_outbox ADD COLUMN dispatch_seq_v1 TEXT;",
        )
        .unwrap();
        assert!(is_opencode_shape_error(
            &ensure_opencode_native_objects_in_tx(&conn).unwrap_err()
        ));
        migrate(&conn).unwrap();
        assert!(column_status(&conn, "settings", "key").unwrap());
    }

    #[test]
    fn r3_queue_recovery_intent_migration_invalid() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn.execute_batch("ALTER TABLE opencode_native_actions DROP COLUMN previous_dispatch_v1; ALTER TABLE opencode_native_actions ADD COLUMN previous_dispatch_v1 INTEGER DEFAULT 0;").unwrap();
        assert!(is_opencode_shape_error(
            &ensure_opencode_native_objects_in_tx(&conn).unwrap_err()
        ));
    }

    #[test]
    fn fresh_inject_queue_schema_passes_full_column_allowlist() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 直接校验建表 DDL 的所有列，避免迁移重建掩盖白名单遗漏。
        let tx = conn.unchecked_transaction().unwrap();
        ensure_inject_queue_identity_columns_in_tx(&tx).unwrap();
        tx.commit().unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
    }

    #[test]
    fn inject_queue_v069_upgrade_survives_second_start() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn.execute_batch(
            "ALTER TABLE inject_queue DROP COLUMN held_reason;
             ALTER TABLE inject_queue DROP COLUMN dispatch_reserved_at;
             ALTER TABLE inject_queue DROP COLUMN dispatch_token;
             ALTER TABLE inject_queue DROP COLUMN recovery_reason;
             INSERT INTO inject_queue
                (session_id, agent_type, device_id, device_name, content, enqueued_at, frozen_reason)
             VALUES ('s','opencode','d','phone','old',1,'legacy_unknown');",
        ).unwrap();
        for _ in 0..2 {
            crate::database::schema::init(&conn).unwrap();
            migrate(&conn).unwrap();
            let preserved: bool = conn
                .query_row(
                    "SELECT frozen_reason='legacy_unknown' AND held_reason IS NULL
                    AND dispatch_reserved_at IS NULL AND dispatch_token IS NULL
                    AND recovery_reason IS NULL FROM inject_queue WHERE content='old'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(preserved);
        }
    }

    #[test]
    fn question_instance_migration_backfills_legacy_row_and_is_idempotent() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        c.execute_batch("ALTER TABLE question_wait_marks DROP COLUMN instance_id; INSERT INTO question_wait_marks(tool_id,session_id,ts,payload) VALUES ('claude','legacy-instance',1,'{}')").unwrap();
        migrate(&c).unwrap();
        let id: String = c
            .query_row(
                "SELECT instance_id FROM question_wait_marks WHERE session_id='legacy-instance'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(id.len(), 36);
        migrate(&c).unwrap();
        let again: String = c
            .query_row(
                "SELECT instance_id FROM question_wait_marks WHERE session_id='legacy-instance'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(id, again);
    }

    /// T9：老库（无水位表）迁移后缺行 = 从未 Clear，绝不能被当成
    /// 水位 0；幂等重入不得把 NULL 改写成 0。
    #[test]
    fn question_clear_watermark_migration_keeps_legacy_null_as_never_cleared() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        c.execute_batch("DROP TABLE question_wait_clear_watermarks; INSERT INTO question_wait_marks(tool_id,session_id,ts,payload) VALUES ('claude','legacy-clear',1,'{}')").unwrap();
        migrate(&c).unwrap();
        let watermark: Option<i64> = c
            .query_row(
                "SELECT ts FROM question_wait_clear_watermarks WHERE session_id='legacy-clear'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(
            watermark, None,
            "老行水位为 NULL = 从未 Clear，不能读成 0 吞掉新 Mark"
        );
        assert_eq!(
            crate::database::dao::question_wait::clear_watermark_ts_of(&c, "legacy-clear").unwrap(),
            None
        );
        assert!(crate::database::dao::question_wait::mark_with_ts(
            &c,
            "claude",
            "legacy-clear",
            1,
            "x",
            None,
            false
        ));
        migrate(&c).unwrap();
        let again: Option<i64> = c
            .query_row(
                "SELECT ts FROM question_wait_clear_watermarks WHERE session_id='legacy-clear'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(again, None, "迁移重入不得改变老行 NULL 语义");
    }

    /// T9 fix round 2：老库缺 generation_ts 列迁移后保持 NULL（未知代际），
    /// 不被回填成 0/事件 ts——DAO 对 NULL 采取保守轮换策略。
    #[test]
    fn question_generation_column_migration_keeps_legacy_null() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        c.execute_batch("ALTER TABLE question_wait_marks DROP COLUMN generation_ts; INSERT INTO question_wait_marks(tool_id,session_id,ts,payload,instance_id) VALUES ('claude','legacy-gen',1,'{}','id');").unwrap();
        migrate(&c).unwrap();
        let generation: Option<i64> = c
            .query_row(
                "SELECT generation_ts FROM question_wait_marks WHERE session_id='legacy-gen'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(generation, None, "老行代际未知，不能伪造任何时间戳");
        migrate(&c).unwrap();
        let again: Option<i64> = c
            .query_row(
                "SELECT generation_ts FROM question_wait_marks WHERE session_id='legacy-gen'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(again, None, "迁移重入不得改写 NULL 语义");
    }

    #[test]
    fn r3_shared_session_migration() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let columns = || {
            conn.prepare(
                "SELECT name FROM pragma_table_xinfo('opencode_native_actions') ORDER BY cid",
            )
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
        };
        let fresh = columns();
        assert!(fresh.ends_with(&[
            "window_scope_revision".to_string(),
            "window_scope_version".to_string(),
            "stop_target_v1".to_string(),
            "previous_dispatch_v1".to_string(),
            "reserve_writer_v1".to_string(),
            "reserve_gap_v1".to_string()
        ]));
        conn.execute_batch("ALTER TABLE opencode_native_actions DROP COLUMN reserve_gap_v1;
            ALTER TABLE opencode_native_actions DROP COLUMN reserve_writer_v1;
            ALTER TABLE opencode_native_actions DROP COLUMN previous_dispatch_v1;
            ALTER TABLE opencode_native_actions DROP COLUMN stop_target_v1;
            ALTER TABLE opencode_native_actions DROP COLUMN window_scope_version;
            ALTER TABLE opencode_native_actions DROP COLUMN window_scope_revision;
            INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at,windows_send_binding)
            VALUES ('old-scope','device','session','service',42,100,'dir','send','hash','queued',1,2,'{  }');").unwrap();
        for _ in 0..2 {
            migrate(&conn).unwrap();
            assert_eq!(columns(), fresh);
            let unchanged:bool=conn.query_row("SELECT window_scope_revision IS NULL AND window_scope_version IS NULL AND stop_target_v1 IS NULL AND previous_dispatch_v1 IS NULL AND reserve_writer_v1 IS NULL AND windows_send_binding='{  }' AND state='queued' FROM opencode_native_actions WHERE action_id='old-scope'",[],|r|r.get(0)).unwrap();
            assert!(unchanged);
        }
    }

    #[test]
    fn opencode_native_answer_evidence_migration_preserves_old_rows() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let read_columns = || {
            conn.prepare("SELECT name,type,[notnull],dflt_value,pk,hidden FROM pragma_table_xinfo('opencode_native_actions') ORDER BY cid").unwrap()
            .query_map([],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,i64>(2)?,row.get::<_,Option<String>>(3)?,row.get::<_,i64>(4)?,row.get::<_,i64>(5)?))).unwrap()
            .collect::<rusqlite::Result<Vec<_>>>().unwrap()
        };
        let fresh = read_columns();
        assert!(fresh.contains(&("answer_context_sha256".into(), "TEXT".into(), 0, None, 0, 0)));
        conn.execute_batch("ALTER TABLE opencode_native_actions DROP COLUMN reserve_gap_v1;
            ALTER TABLE opencode_native_actions DROP COLUMN reserve_writer_v1;
            ALTER TABLE opencode_native_actions DROP COLUMN previous_dispatch_v1;
            ALTER TABLE opencode_native_actions DROP COLUMN stop_target_v1;
            ALTER TABLE opencode_native_actions DROP COLUMN window_scope_version;
            ALTER TABLE opencode_native_actions DROP COLUMN window_scope_revision;
            ALTER TABLE opencode_native_actions DROP COLUMN answer_context_sha256;
            INSERT INTO opencode_native_actions (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms,
              directory, operation, payload_sha256, state, created_at, updated_at)
            VALUES ('old-answer','device','session','service',42,100,'dir','answer','original','unconfirmed',1,2);").unwrap();
        for _ in 0..2 {
            migrate(&conn).unwrap();
            assert_eq!(read_columns(), fresh);
            let unchanged:bool=conn.query_row("SELECT payload_sha256='original' AND state='unconfirmed' AND answer_context_sha256 IS NULL AND updated_at=2
                FROM opencode_native_actions WHERE action_id='old-answer'",[],|r|r.get(0)).unwrap();
            assert!(unchanged);
        }
    }

    #[test]
    fn legacy_shape_warning_does_not_block_native_action_columns_or_backfill_history() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        c.execute_batch(
            "DROP TABLE opencode_action_arbitration;
            ALTER TABLE opencode_native_actions DROP COLUMN permission_rule_json;
            ALTER TABLE opencode_native_actions DROP COLUMN answer_context_sha256;
            ALTER TABLE opencode_native_actions DROP COLUMN dispatch_epoch;
            ALTER TABLE opencode_native_actions DROP COLUMN windows_send_binding;
            INSERT INTO opencode_native_actions
              (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms,
               directory, operation, payload_sha256, state, created_at, updated_at)
            VALUES ('historical', 'device', 'session', 'service', 42, 100,
                    'directory', 'send', 'hash', 'not_sent', 0, 0);",
        )
        .unwrap();
        assert!(matches!(
            migrate_opencode_legacy(&c),
            Err(OpenCodeMigrationFault::Shape(_))
        ));
        for column in [
            "permission_rule_json",
            "answer_context_sha256",
            "dispatch_epoch",
            "windows_send_binding",
        ] {
            assert!(!column_exists(&c, "opencode_native_actions", column));
        }
        for _ in 0..2 {
            migrate(&c).unwrap();
            for column in [
                "permission_rule_json",
                "answer_context_sha256",
                "dispatch_epoch",
                "windows_send_binding",
            ] {
                assert!(
                    column_exists(&c, "opencode_native_actions", column),
                    "{column}"
                );
            }
            let rule: Option<String> = c.query_row(
                "SELECT permission_rule_json FROM opencode_native_actions WHERE action_id='historical'",
                [], |row| row.get(0),
            ).unwrap();
            assert_eq!(rule, None);
        }
    }

    #[test]
    fn legacy_non_opencode_pending_rows_remain_unfrozen_after_migration() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        c.execute_batch("ALTER TABLE inject_queue DROP COLUMN compat_delivery;
            ALTER TABLE inject_queue DROP COLUMN frozen_reason;
            ALTER TABLE inject_queue DROP COLUMN identity_source;
            ALTER TABLE inject_queue DROP COLUMN action_id;
            INSERT INTO inject_queue(id,session_id,agent_type,device_id,device_name,content,enqueued_at)
            VALUES (1,'same','claude','d','n','claude pending',1),
                   (2,'same','codex','d','n','codex pending',2),
                   (3,'same','kimi','d','n','kimi pending',3);").unwrap();
        migrate(&c).unwrap();
        migrate(&c).unwrap();
        let mut stmt = c.prepare("SELECT agent_type,frozen_reason,sent_at,failed_reason FROM inject_queue ORDER BY id").unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("claude".into(), None, None, None),
                ("codex".into(), None, None, None),
                ("kimi".into(), None, None, None)
            ]
        );
    }

    #[test]
    fn legacy_non_opencode_known_terminal_rows_survive_migration() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        c.execute_batch("ALTER TABLE inject_queue DROP COLUMN compat_delivery;
            ALTER TABLE inject_queue DROP COLUMN frozen_reason;
            ALTER TABLE inject_queue DROP COLUMN identity_source;
            ALTER TABLE inject_queue DROP COLUMN action_id;
            INSERT INTO inject_queue(id,session_id,agent_type,device_id,device_name,content,enqueued_at,sent_at,failed_reason)
            VALUES (1,'same','claude','d','n','sent',1,42,NULL),
                   (2,'same','codex','d','n','failed',2,NULL,'original failure');").unwrap();
        migrate(&c).unwrap();
        migrate(&c).unwrap();
        let mut stmt = c
            .prepare("SELECT sent_at,failed_reason,frozen_reason FROM inject_queue ORDER BY id")
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, Option<i64>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (Some(42), None, None),
                (None, Some("original failure".into()), None)
            ]
        );
    }

    #[test]
    fn async_active_store_fresh_schema_has_one_nullable_route_column() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        let columns: Vec<(String, String, i64, Option<String>)> = c
            .prepare("PRAGMA table_info(codex_actions)")
            .unwrap()
            .query_map([], |r| Ok((r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let route: Vec<_> = columns
            .iter()
            .filter(|col| col.0 == "async_answer_route")
            .collect();
        assert_eq!(route.len(), 1, "新库必须直接建持久路由列");
        assert_eq!(
            (route[0].1.as_str(), route[0].2, route[0].3.as_deref()),
            ("TEXT", 0, None)
        );
        migrate(&c).unwrap();
        migrate(&c).unwrap();
    }

    #[test]
    fn async_active_store_legacy_migration_preserves_null_and_facts_idempotently() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        let exists: i64 = c.query_row("SELECT count(*) FROM pragma_table_info('codex_actions') WHERE name='async_answer_route'", [], |r| r.get(0)).unwrap();
        if exists != 0 {
            c.execute_batch("ALTER TABLE codex_actions DROP COLUMN async_answer_route")
                .unwrap();
        }
        c.execute_batch("INSERT INTO codex_actions (action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at,compat_outstanding,compat_turn_id) VALUES ('old-a','d','n','t','async_question','h','cm','unknown','desktop_ipc',1,2,1,'turn-a')").unwrap();
        migrate(&c).unwrap();
        migrate(&c).unwrap();
        let count: i64 = c.query_row("SELECT count(*) FROM pragma_table_info('codex_actions') WHERE name='async_answer_route' AND type='TEXT' AND [notnull]=0 AND dflt_value IS NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 1, "旧库必须恰好补一列可空路由");
        let row: (Option<String>, String, String, i64, Option<String>) = c.query_row("SELECT async_answer_route,state,route,compat_outstanding,compat_turn_id FROM codex_actions WHERE action_id='old-a'", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
        assert_eq!(
            row,
            (
                None,
                "unknown".into(),
                "desktop_ipc".into(),
                1,
                Some("turn-a".into())
            )
        );
    }

    #[test]
    fn r03r7_zcode_queue_result_type_migration_is_idempotent_and_preserves_facts() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn.execute_batch("ALTER TABLE zcode_send_queue DROP COLUMN result_type")
            .unwrap();
        conn.execute_batch(
            "INSERT INTO zcode_send_queue \
             (request_id,item_id,payload_hash,device_id,session_id,device_name,workspace_path,prepared,receipt_queue_version,receipt_position,created_at,state,item_version,receipt) \
             VALUES ('r03r7-old','r03r7-old-item','hash','r03r7-device','r03r7-migration-session','phone','/synthetic','body',1,1,1,'accepted',2,'{\"sendAdmission\":{\"delivery\":\"startNow\",\"inputId\":\"r03r7-input\"},\"_queueTerminal\":true}')",
        )
        .unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let columns: i64 = conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('zcode_send_queue') WHERE name='result_type' AND type='TEXT' AND [notnull]=0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(columns, 1, "旧库与新库都必须恰好一列可空 result_type");
        let row: (Option<String>, String, String) = conn
            .query_row(
                "SELECT result_type,state,receipt FROM zcode_send_queue WHERE item_id='r03r7-old-item'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row.0, None, "旧统一 terminal 不得被猜成 success");
        assert_eq!(row.1, "accepted");
        assert!(row.2.contains("\"_queueTerminal\":true"));
    }

    #[test]
    fn migrate_adds_skill_source_columns() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE extensions (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                name TEXT NOT NULL,
                description TEXT,
                source_path TEXT NOT NULL,
                source_url TEXT,
                version TEXT,
                tags TEXT,
                installed_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );",
        )
        .unwrap();
        migrate(&conn).unwrap();
        assert!(conn
            .prepare("SELECT source_tool FROM extensions LIMIT 0")
            .is_ok());
        assert!(conn
            .prepare("SELECT is_native FROM extensions LIMIT 0")
            .is_ok());
    }

    #[test]
    fn migrate_backfills_source_tool_from_path() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE extensions (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                name TEXT NOT NULL,
                description TEXT,
                source_path TEXT NOT NULL,
                source_url TEXT,
                version TEXT,
                tags TEXT,
                installed_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            INSERT INTO extensions (id, kind, name, source_path, tags, installed_at, updated_at)
            VALUES ('skill-old', 'skill', 'old', '/Users/test/.agents/skills/old', 'codex', 'now', 'now');"
        ).unwrap();

        migrate(&conn).unwrap();

        let source_tool: Option<String> = conn
            .query_row(
                "SELECT source_tool FROM extensions WHERE id = 'skill-old'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(source_tool.as_deref(), Some("codex"));
    }

    /// M5 A1：旧结构 remote_devices（M4，无 fingerprint/via）经迁移后两列存在，
    /// 存量行取 DEFAULT 空串（无法回填指纹——算法在 Rust 侧，且空串永不与真实指纹撞键）
    #[test]
    fn migrate_adds_remote_device_fingerprint_and_via_columns() {
        let conn = Connection::open_in_memory().unwrap();
        // migrate 首段是 ALTER TABLE extensions——沿用本文件既有测试做法先建 extensions
        conn.execute_batch(
            "CREATE TABLE extensions (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                name TEXT NOT NULL,
                description TEXT,
                source_path TEXT NOT NULL,
                source_url TEXT,
                version TEXT,
                tags TEXT,
                installed_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );",
        )
        .unwrap();
        // 旧结构表：M4 原始形状（故意不含两新列），并预置一行存量数据
        conn.execute_batch(
            "CREATE TABLE remote_devices (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL DEFAULT '',
                ua TEXT NOT NULL DEFAULT '',
                origin_ip TEXT NOT NULL DEFAULT '',
                first_paired_at INTEGER NOT NULL DEFAULT 0,
                last_seen_at INTEGER NOT NULL DEFAULT 0,
                revoked INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO remote_devices (id, name) VALUES ('legacy', '旧设备');",
        )
        .unwrap();
        migrate(&conn).unwrap();
        assert!(conn
            .prepare("SELECT fingerprint FROM remote_devices LIMIT 0")
            .is_ok());
        assert!(conn
            .prepare("SELECT via FROM remote_devices LIMIT 0")
            .is_ok());
        // 幂等：迁移两遍不报错（column_exists 短路 ALTER）
        migrate(&conn).unwrap();
        // 存量行新列为 DEFAULT 空串
        let (fp, via): (String, String) = conn
            .query_row(
                "SELECT fingerprint, via FROM remote_devices WHERE id = 'legacy'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((fp.as_str(), via.as_str()), ("", ""));
    }

    /// M5 A1：全新库（schema::init → migrate）建出的 remote_devices 直含两列，
    /// 无需走 ALTER 路径
    #[test]
    fn fresh_remote_devices_table_includes_fingerprint_and_via() {
        let conn = Connection::open_in_memory().unwrap();
        // 真机调用序：schema::init 建全部表 → migration::migrate 增量迁移
        crate::database::schema::init(&conn).unwrap();
        migrate(&conn).unwrap();
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(remote_devices)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            cols.contains(&"fingerprint".to_string()),
            "缺 fingerprint 列: {cols:?}"
        );
        assert!(cols.contains(&"via".to_string()), "缺 via 列: {cols:?}");
    }

    #[test]
    fn migrate_drops_native_extensions() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE extensions (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                name TEXT NOT NULL,
                description TEXT,
                source_path TEXT NOT NULL,
                source_url TEXT,
                version TEXT,
                tags TEXT,
                installed_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE native_extensions (id TEXT PRIMARY KEY);",
        )
        .unwrap();
        migrate(&conn).unwrap();
        let exists: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='native_extensions'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!exists);
    }

    /// 预设 v2（spec §4）：老库迁移补 presets 3 列 + 5 张新表
    #[test]
    fn migrate_adds_preset_v2_columns_and_tables() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE extensions (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, name TEXT NOT NULL,
                description TEXT, source_path TEXT NOT NULL, source_url TEXT,
                version TEXT, tags TEXT, installed_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE presets (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at TEXT NOT NULL
            );
            CREATE TABLE preset_items (
                id TEXT PRIMARY KEY, preset_id TEXT NOT NULL,
                extension_id TEXT NOT NULL, kind TEXT NOT NULL
            );",
        )
        .unwrap();

        migrate(&conn).unwrap();

        for col in ["description", "scope", "bound_tool"] {
            assert!(
                conn.prepare(&format!("SELECT {} FROM presets LIMIT 0", col))
                    .is_ok(),
                "presets 缺列 {}",
                col
            );
        }
        for table in [
            "resource_bindings",
            "tool_residents",
            "tool_base_snapshots",
            "tool_base_snapshot_items",
            "stash_journal",
        ] {
            let exists: bool = conn
                .query_row(
                    &format!(
                        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='{}'",
                        table
                    ),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(exists, "缺表 {}", table);
        }
    }

    /// 列是否 NOT NULL（形状断言用）：表或列不存在 → panic（不静默当成 false）
    fn notnull(conn: &Connection, table: &str, col: &str) -> bool {
        conn.prepare(&format!("PRAGMA table_info({})", table))
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(3)?)))
            .unwrap()
            .filter_map(Result::ok)
            .find(|(name, _)| name == col)
            .map(|(_, nn)| nn != 0)
            .unwrap_or_else(|| panic!("{table} 缺列 {col}"))
    }

    /// 用量账本 4 张表：全新库（schema::init → migrate）建齐全部列，且 migrate 幂等
    #[test]
    fn usage_tables_created_with_expected_columns() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap(); // 幂等：跑两遍不报错

        let cols = |table: &str| -> Vec<String> {
            conn.prepare(&format!("PRAGMA table_info({})", table))
                .unwrap()
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        for t in [
            "usage_detail",
            "usage_daily",
            "usage_cursor",
            "usage_session",
        ] {
            // 注意：任务书此处写的是 assert_eq!(…, true)；clippy 的 bool_assert_comparison 在
            // 本任务门禁 `--all-targets -- -D warnings` 下会直接报 error（实测 migration.rs:486），
            // 故等价改写为 assert!（期望值未变：仍要求该查询为 true）
            assert!(
                conn.query_row(
                    "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name=?1",
                    [t],
                    |r| r.get::<_, bool>(0)
                )
                .unwrap(),
                "缺表 {t}"
            );
        }
        // 明细表：**project_key 为第三列（记录级，进主键，D21 规则④）**、小时桶第四列，
        // 列序与主键列序同契约 §4；day_key 为派生冗余列（见计划 Global Constraints 15/18-R2）
        assert_eq!(
            cols("usage_detail"),
            vec![
                "source_id",
                "session_id",
                "project_key",
                "hour_key",
                "day_key",
                "model",
                "provider",
                "provider_kind",
                "input_fresh",
                "cache_read",
                "cache_write",
                "output",
                "request_total",
                "requests",
                "user_est",
                "cache_semantics",
                "turns",
                "error_model",
                "error_turn",
                "error_tool",
                "interrupted",
                "tool_calls",
                "tool_ms",
                "turn_ms",
                "tool_stats",
                "first_seen_at",
                "updated_at"
            ]
        );
        // R1：`user_est` 在**明细表与日聚合表**都必须可空（拿不到就是 NULL，绝不 NOT NULL DEFAULT 0）
        assert!(
            !notnull(&conn, "usage_detail", "user_est"),
            "R1：明细 user_est 必须可空"
        );
        // 日聚合表：永久保留，按（日 × 源 × 项目 × 供应商 × 模型）折叠
        assert!(cols("usage_daily").contains(&"project_key".to_string()));
        assert!(cols("usage_daily").contains(&"request_total".to_string()));
        assert!(
            cols("usage_daily").contains(&"provider_kind".to_string()),
            "三态标记随日聚合保留"
        );
        assert!(
            cols("usage_daily").contains(&"user_est".to_string()),
            "R1：日聚合必须有 user_est 列"
        );
        assert!(
            !notnull(&conn, "usage_daily", "user_est"),
            "R1：日聚合 user_est 必须可空"
        );
        // 日聚合**刻意不带**的源能力相关列（逐条说明，见 Step 3 的 DDL 注释）：
        // provider_kind 已在（三态）；计数类（turns/error_*/interrupted/tool_*/turn_ms）与
        // cache_semantics 不入日聚合——它们的口径是「只在明细保留期内可得」（遗留点 10 已登记取舍）
        for c in [
            "turns",
            "error_model",
            "tool_calls",
            "cache_semantics",
            "turn_ms",
        ] {
            assert!(
                !cols("usage_daily").contains(&c.to_string()),
                "usage_daily 不应有 {c}（口径见 DDL 注释）"
            );
        }
        // 游标表：字节双水位 + 尾指纹 + 文件代际（mtime/size，未变即跳过读取）+ 续读状态
        for c in [
            "fingerprint",
            "byte_offset",
            "ordinal",
            "last_cumulative",
            "mtime_ms",
            "file_size",
            "state_json",
        ] {
            assert!(
                cols("usage_cursor").contains(&c.to_string()),
                "usage_cursor 缺列 {c}"
            );
        }
        // 会话维度表：D17 分层所需字段 + D21 项目四列 + Codex originator（§5.2 CLI/APP 拆分留档）
        for c in [
            "project_key",
            "project_label",
            "project_path_raw",
            "project_realpath",
            "title",
            "is_subagent",
            "parent_session_id",
            "originator",
        ] {
            assert!(
                cols("usage_session").contains(&c.to_string()),
                "usage_session 缺列 {c}"
            );
        }
    }

    /// 明细表唯一键：同一 (源,会话,小时,**项目**,模型,供应商) 只允许一行；不同小时 / 不同项目各行独立
    #[test]
    fn usage_detail_unique_key_is_hourly() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let ins = |hour: &str, project: &str| {
            conn.execute(
                "INSERT INTO usage_detail
                 (source_id, session_id, hour_key, project_key, day_key, model, provider,
                  input_fresh, cache_read, cache_write, output, request_total, requests, user_est,
                  cache_semantics, first_seen_at, updated_at)
                 VALUES ('claude','s1',?1,?2,substr(?1,1,10),'m','p',1,0,0,1,2,1,NULL,
                         'exclusive',0,0)",
                rusqlite::params![hour, project],
            )
        };
        assert!(ins("2026-10-03T09", "a").is_ok());
        assert!(ins("2026-10-03T10", "a").is_ok(), "不同小时桶必须各行独立");
        assert!(
            ins("2026-10-03T09", "a").is_err(),
            "同一小时桶重复插入必须撞主键"
        );
        // R2：同一会话同一小时里的**两个 cwd** 必须是两行（否则记录级归属会被折叠掉）
        assert!(
            ins("2026-10-03T09", "b").is_ok(),
            "同一会话同一小时的两个项目必须各行独立"
        );
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_detail", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 3);
        // R1：无值写入就是 NULL，不是 0
        let nulls: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM usage_detail WHERE user_est IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(nulls, 3, "拿不到 userEst 时必须落 NULL");
    }

    /// R1/R2 迁移：预览版明细表（无 project_key、user_est NOT NULL DEFAULT 0）→ **整表重建**成新形状，
    /// 且四张表数据一并清空（否则「明细被删但游标已推进」会留永久缺口、日聚合会被重采记录二次累加）
    #[test]
    fn migrate_rebuilds_preview_ledger_shape() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 造一个预览版形状（旧 DDL：无 project_key、user_est NOT NULL DEFAULT 0），并塞入残留数据
        conn.execute_batch(
            "DROP TABLE usage_detail;
             CREATE TABLE usage_detail (
                 source_id TEXT NOT NULL, session_id TEXT NOT NULL, hour_key TEXT NOT NULL,
                 day_key TEXT NOT NULL, model TEXT NOT NULL DEFAULT '',
                 provider TEXT NOT NULL DEFAULT '', user_est INTEGER NOT NULL DEFAULT 0,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (source_id, session_id, hour_key, model, provider));
             INSERT INTO usage_detail VALUES
                 ('claude','s1','2026-10-03T09','2026-10-03','m','p',0,1);
             INSERT INTO usage_daily (day_key, source_id, project_key, provider, model, updated_at)
                 VALUES ('2026-10-03','claude','a','p','m',1);
             INSERT INTO usage_cursor (source_id, session_id, updated_at) VALUES ('claude','f1',1);
             INSERT INTO usage_session (source_id, session_id, first_seen_at, last_seen_at)
                 VALUES ('claude','s1',1,1);",
        )
        .unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap(); // 幂等：第二次不再重建（形状已合规）
                                 // R2：project_key 已进主键（同会话同小时两个项目可并存）
        conn.execute(
            "INSERT INTO usage_detail
             (source_id, session_id, hour_key, project_key, day_key, model, provider,
              first_seen_at, updated_at)
             VALUES ('claude','s1','2026-10-03T09','a','2026-10-03','m','p',0,0),
                    ('claude','s1','2026-10-03T09','b','2026-10-03','m','p',0,0)",
            [],
        )
        .unwrap();
        assert!(
            !notnull(&conn, "usage_detail", "user_est"),
            "R1：重建后 user_est 必须可空"
        );
        assert!(
            !notnull(&conn, "usage_daily", "user_est"),
            "R1：日聚合 user_est 必须可空"
        );
        // 四表清空（重建的语义完整性，不只清明细）
        for t in [
            "usage_detail",
            "usage_daily",
            "usage_cursor",
            "usage_session",
        ] {
            // 明细已被上面两条新插入占位 → 单独判
            if t == "usage_detail" {
                let n: i64 = conn
                    .query_row("SELECT COUNT(*) FROM usage_detail", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(n, 2, "重建后只应有测试新插入的两行");
                continue;
            }
            let n: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {}", t), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "预览版残留必须清空: {t}");
        }
    }

    /// 老库补列路径（形状已是新主键、但缺若干列）：migrate 逐列补齐、**不丢已有数据**、重复调用幂等。
    /// 任务书的两条用例分别锁「全新库」与「预览版整表重建」；本用例补第三条路径——上面 9 条 ALTER
    /// 若不在此走到，语句写错也没有任何用例会发现（全新库全部短路、预览版整表 DROP 后由 init 重建）。
    /// 私有内存库，不碰 tests/support.rs 的共享库（GC 19）。
    #[test]
    fn migrate_adds_missing_ledger_columns_without_data_loss() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 造「新形状但缺列」的老库：SQLite 3.35+ 支持 DROP COLUMN，但**被索引引用的列删不掉**
        // （day_key / project_key 都进了索引），故这里只删不进任何索引的列
        conn.execute_batch(
            "ALTER TABLE usage_detail DROP COLUMN tool_stats;
             ALTER TABLE usage_daily DROP COLUMN user_est;
             ALTER TABLE usage_cursor DROP COLUMN mtime_ms;
             ALTER TABLE usage_cursor DROP COLUMN file_size;
             ALTER TABLE usage_cursor DROP COLUMN state_json;
             ALTER TABLE usage_session DROP COLUMN originator;
             ALTER TABLE usage_session DROP COLUMN project_path_raw;
             ALTER TABLE usage_session DROP COLUMN project_realpath;
             INSERT INTO usage_detail
                 (source_id, session_id, project_key, hour_key, day_key, model, provider,
                  input_fresh, user_est, first_seen_at, updated_at)
                 VALUES ('claude','s1','a','2026-10-03T09','2026-10-03','m','p',7,42,0,0);
             INSERT INTO usage_cursor (source_id, session_id, updated_at) VALUES ('claude','f1',0);
             INSERT INTO usage_session (source_id, session_id, first_seen_at, last_seen_at)
                 VALUES ('claude','s1',0,0);",
        )
        .unwrap();
        // 前提断言（防止假绿）：这些列在迁移前**确实**不在，否则后面的「已补齐」断言什么都没锁住
        for (t, c) in [
            ("usage_detail", "tool_stats"),
            ("usage_daily", "user_est"),
            ("usage_cursor", "state_json"),
            ("usage_session", "originator"),
        ] {
            assert!(
                !column_exists(&conn, t, c),
                "前提不成立：{t}.{c} 本应已被删除"
            );
        }
        migrate(&conn).unwrap();
        // 幂等：再跑一遍（补过的列不再 ALTER——重复 ADD COLUMN 会报 duplicate column name）
        migrate(&conn).unwrap();
        assert!(
            notnull(&conn, "usage_detail", "tool_stats"),
            "补列后 tool_stats 应存在"
        );
        // R1：补列路径也必须让 user_est 可空（ADD COLUMN 时不给 DEFAULT，老行落 NULL = 不可得）
        assert!(
            !notnull(&conn, "usage_daily", "user_est"),
            "R1：补列后日聚合 user_est 必须仍可空"
        );
        // notnull() 在表/列缺失时 panic → 这几条同时锁「列已补齐」
        for (t, c) in [
            ("usage_cursor", "mtime_ms"),
            ("usage_cursor", "file_size"),
            ("usage_cursor", "state_json"),
            ("usage_session", "originator"),
            ("usage_session", "project_path_raw"),
            ("usage_session", "project_realpath"),
        ] {
            let _ = notnull(&conn, t, c);
        }
        // 与「预览版重建」路径的分野：补列路径**不得**清掉存量数据
        let (fresh, est): (i64, Option<i64>) = conn
            .query_row(
                "SELECT input_fresh, user_est FROM usage_detail
                 WHERE source_id='claude' AND session_id='s1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((fresh, est), (7, Some(42)), "补列不得丢存量明细行");
        let cursors: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_cursor", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            cursors, 1,
            "补列不得清空游标（清了会重采，与重建路径的取舍不同）"
        );
    }

    /// Task 3/8 + V2 Task 2/3 + 2026-10-20 计划 Task 2：**当前形状**的旧账本（尚未有
    /// billing/pricing/provider-alias/price-override/model-config 七张新表）连续迁移两次，
    /// 旧四表逐行 / 桶 / 游标逐值不变，且新表被幂等补齐。
    ///
    /// 该形状不满足 `preview_detail` 判定（有 hour_key/project_key 且 user_est 可空），
    /// 因此**不得**触发预览版重建分支（那会清空四表）。
    #[test]
    fn migrate_twice_preserves_current_ledger_and_creates_v2_tables() {
        use rusqlite::types::ValueRef;

        fn render(value: ValueRef<'_>) -> String {
            match value {
                ValueRef::Null => "NULL".to_string(),
                ValueRef::Integer(v) => v.to_string(),
                ValueRef::Real(v) => format!("{v:?}"),
                ValueRef::Text(v) => String::from_utf8_lossy(v).into_owned(),
                ValueRef::Blob(v) => v.iter().map(|b| format!("{b:02x}")).collect(),
            }
        }

        fn snapshot(conn: &Connection, sql: &str) -> Vec<Vec<String>> {
            let mut stmt = conn.prepare(sql).unwrap();
            stmt.query_map([], |row| {
                let mut values = Vec::new();
                for index in 0..row.as_ref().column_count() {
                    values.push(render(row.get_ref(index)?));
                }
                Ok(values)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
        }

        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 模拟“当前形状的旧库”：用量四表已是新形状，但 billing/pricing/alias/override/
        // model-config 七张新表尚未出现。
        conn.execute_batch(
            "DROP TABLE usage_billing_state;
             DROP TABLE usage_billing_revision;
             DROP TABLE usage_pricing_state;
             DROP TABLE usage_pricing_snapshot;
             DROP TABLE usage_provider_alias;
             DROP TABLE usage_price_override;
             DROP TABLE usage_model_config;",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO usage_detail
                 (source_id, session_id, project_key, hour_key, day_key, model, provider,
                  provider_kind, input_fresh, cache_read, cache_write, output,
                  request_total, requests, user_est, first_seen_at, updated_at)
                 VALUES ('codex','s1','proj','2026-10-17T10','2026-10-17','gpt-5','openai',
                         'measured',10,2,3,4,12,1,5,100,200);
             INSERT INTO usage_daily
                 (day_key, source_id, project_key, provider, provider_kind, model,
                  input_fresh, cache_read, cache_write, output, request_total, requests,
                  user_est, updated_at)
                 VALUES ('2026-10-17','codex','proj','openai','measured','gpt-5',
                         10,2,3,4,12,1,5,200);
             INSERT INTO usage_cursor
                 (source_id, session_id, fingerprint, byte_offset, ordinal, last_cumulative,
                  mtime_ms, file_size, state_json, updated_at)
                 VALUES ('codex','s1','fp',42,3,99,123,456,'{\"k\":1}',789);
             INSERT INTO usage_session
                 (source_id, session_id, project_key, project_label, project_path_raw,
                  project_realpath, title, is_subagent, parent_session_id, first_seen_at,
                  last_seen_at)
                 VALUES ('codex','s1','proj','Proj','/tmp/p','/tmp/p','T',0,NULL,100,200);",
        )
        .unwrap();

        let detail_sql = "SELECT * FROM usage_detail
             ORDER BY source_id, session_id, project_key, hour_key, model, provider";
        let daily_sql = "SELECT * FROM usage_daily
             ORDER BY day_key, source_id, project_key, provider, model";
        let cursor_sql = "SELECT * FROM usage_cursor ORDER BY source_id, session_id";
        let session_sql = "SELECT * FROM usage_session ORDER BY source_id, session_id";

        let before = [
            snapshot(&conn, detail_sql),
            snapshot(&conn, daily_sql),
            snapshot(&conn, cursor_sql),
            snapshot(&conn, session_sql),
        ];
        assert!(
            before.iter().all(|table| !table.is_empty()),
            "前提：四张旧表都必须有数据"
        );

        migrate(&conn).unwrap();
        migrate(&conn).unwrap();

        let after = [
            snapshot(&conn, detail_sql),
            snapshot(&conn, daily_sql),
            snapshot(&conn, cursor_sql),
            snapshot(&conn, session_sql),
        ];
        assert_eq!(before, after, "连续迁移两次不得改动旧账本任何行或游标");

        for table in [
            "usage_billing_state",
            "usage_billing_revision",
            "usage_pricing_state",
            "usage_pricing_snapshot",
            "usage_provider_alias",
            "usage_price_override",
            "usage_model_config",
        ] {
            assert!(
                conn.prepare(&format!("SELECT * FROM {table} LIMIT 0"))
                    .is_ok(),
                "迁移后必须存在新表 {table}"
            );
        }
    }

    /// TPS 三表（2026-10-24 计划 Task 2）：老库形状（无三表）经 migrate 幂等补齐；
    /// 重复迁移不报错、形状逐列与 spec §6 对齐（主键 tick_id+series_key / 三元组事实主键 /
    /// window_ms 钉 120000）。新库由 schema.rs 直建，migrate 重放 init 全部短路。
    #[test]
    fn migrate_creates_tps_tables_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        // 老库形状：先建 extensions（migrate 前段 ALTER 依赖），不建 TPS 三表
        conn.execute_batch(
            "CREATE TABLE extensions (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, name TEXT NOT NULL,
                description TEXT, source_path TEXT NOT NULL, source_url TEXT,
                version TEXT, tags TEXT, installed_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );",
        )
        .unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap(); // 幂等：跑两遍不报错（IF NOT EXISTS 全部短路）
        let cols = |table: &str| -> Vec<String> {
            conn.prepare(&format!("PRAGMA table_info({})", table))
                .unwrap()
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        // 事实表：主键三元组逐字在场（spec §6：source+host_instance+stable_call_key）；
        // V2 Task 1 补列 response_elapsed_ms（原先漏登记的本完备性清单，Task 6 补上）
        let obs_cols = cols("tps_observation");
        for c in [
            "source",
            "host_instance",
            "stable_call_key",
            "started_at_ms",
            "first_token_at_ms",
            "ended_at_ms",
            "native_duration_ms",
            "generation_ms",
            "response_elapsed_ms",
            "output_tokens",
            "output_scope",
            "tool_ms",
            "model",
            "channel",
            "session_key",
            "turn_key",
            "purpose",
            "outcome",
            "method",
            "failure_reason",
        ] {
            assert!(
                obs_cols.contains(&c.to_string()),
                "tps_observation 缺列 {c}"
            );
        }
        // 点表：spec §6 点列清单（n/sum_output/sum_generation_ms/ttft_sum/count/
        // latest_ended_at/quality/sampled_keys）+ window_ms 逐字钉 120000
        let point_cols = cols("tps_point");
        for c in [
            "tick_id",
            "series_key",
            "sampled_at",
            "window_ms",
            "run_id",
            "trigger_kind",
            "status",
            "quality",
            "n",
            "sum_output_tokens",
            "sum_generation_ms",
            "ttft_sum_ms",
            "ttft_count",
            "latest_ended_at",
            "sampled_keys",
            "cadence_ms",
        ] {
            assert!(point_cols.contains(&c.to_string()), "tps_point 缺列 {c}");
        }
        // 状态表：key+JSON
        assert_eq!(
            cols("tps_state"),
            vec!["key", "value_json", "updated_at"],
            "tps_state 列序 = key+JSON"
        );
        // V2 Task 6：dashboard 复合索引由 migrate 重放 init 幂等补齐（老库也拿到）
        let idx: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' \
                 AND name='idx_tps_observation_series_ended'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx, 1, "migrate 必须带出 idx_tps_observation_series_ended");
    }

    /// Codex 动作账本：旧结构（**两列都不存在**）经迁移补列（barrier + signature）——
    /// `barrier_force_released_at` 与 `signature_applied` 都可空、存量行保留 NULL；
    /// 幂等两遍不报错。
    #[test]
    fn migrate_adds_codex_barrier_and_signature_columns() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE codex_actions (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                action_id TEXT UNIQUE NOT NULL,
                device_id TEXT NOT NULL,
                device_name TEXT NOT NULL,
                thread_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                request_key TEXT,
                context_token TEXT,
                payload_hash TEXT NOT NULL,
                client_message_id TEXT NOT NULL,
                state TEXT NOT NULL,
                route TEXT NOT NULL DEFAULT 'none',
                queued_text TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                receipt_json TEXT,
                compat_outstanding INTEGER NOT NULL DEFAULT 0,
                compat_message_id TEXT,
                compat_turn_id TEXT,
                compat_rollout_path TEXT,
                compat_rollout_baseline INTEGER,
                compat_wire_hash TEXT
            );
            INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind,
                 payload_hash, client_message_id, state, created_at, updated_at, compat_outstanding)
             VALUES ('legacy-a', 'd', 'iPhone', 't', 'send', 'h', 'cm', 'unknown', 1, 1, 1);",
        )
        .unwrap();
        migrate(&conn).unwrap();
        let (flag, ts, signed): (i64, Option<i64>, Option<i64>) = conn
            .query_row(
                "SELECT compat_outstanding, barrier_force_released_at, signature_applied \
                 FROM codex_actions WHERE action_id = 'legacy-a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (flag, ts, signed),
            (1, None, None),
            "存量行保留，两列均为 NULL（旧行签名语义 = 升级前恒签名）"
        );
        // 幂等：迁移两遍不报错
        migrate(&conn).unwrap();
    }

    /// 独立复核 R11：老库 tps_point 无 cadence_ms 列 → migrate 以 ALTER 补加可空列（旧行 NULL），
    /// 补后可按新列写读；重放幂等
    #[test]
    fn migrate_adds_cadence_ms_to_existing_tps_point() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE extensions (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, name TEXT NOT NULL,
                description TEXT, source_path TEXT NOT NULL, source_url TEXT,
                version TEXT, tags TEXT, installed_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            -- 修复前形状的点表（无 cadence_ms）
            CREATE TABLE tps_point (
                tick_id TEXT NOT NULL, series_key TEXT NOT NULL, sampled_at INTEGER NOT NULL,
                window_ms INTEGER NOT NULL CHECK(window_ms = 120000), run_id TEXT NOT NULL,
                trigger_kind TEXT NOT NULL, status TEXT NOT NULL CHECK(status IN ('value','gap')),
                method TEXT NOT NULL, output_scope TEXT NOT NULL, quality TEXT NOT NULL,
                n INTEGER NOT NULL DEFAULT 0, sum_output_tokens INTEGER NOT NULL DEFAULT 0,
                sum_generation_ms INTEGER NOT NULL DEFAULT 0, ttft_sum_ms INTEGER,
                ttft_count INTEGER NOT NULL DEFAULT 0, model_ms INTEGER, tool_ms INTEGER,
                avg_first_token_ms INTEGER, tps REAL, candidate_count INTEGER NOT NULL DEFAULT 0,
                timed_model_count INTEGER NOT NULL DEFAULT 0, timed_tool_count INTEGER NOT NULL DEFAULT 0,
                failed_count INTEGER NOT NULL DEFAULT 0, cancelled_count INTEGER NOT NULL DEFAULT 0,
                missing_timing_count INTEGER NOT NULL DEFAULT 0, latest_ended_at INTEGER,
                sampled_keys TEXT NOT NULL DEFAULT '[]',
                PRIMARY KEY (tick_id, series_key)
            );
            INSERT INTO tps_point (tick_id, series_key, sampled_at, window_ms, run_id, trigger_kind,
                status, method, output_scope, quality)
            VALUES ('t1', 's1', 1, 120000, 'run', 'scheduled', 'gap', 'client-native', 'unknown', 'normal');",
        )
        .unwrap();
        let cols = |t: &str| -> Vec<String> {
            let mut st = conn.prepare(&format!("PRAGMA table_info({t})")).unwrap();
            st.query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert!(!cols("tps_point").contains(&"cadence_ms".to_string()));
        migrate(&conn).unwrap();
        assert!(
            cols("tps_point").contains(&"cadence_ms".to_string()),
            "ALTER 补列"
        );
        // 旧行 NULL；新行可写读
        let old: Option<i64> = conn
            .query_row(
                "SELECT cadence_ms FROM tps_point WHERE tick_id='t1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(old, None);
        conn.execute(
            "UPDATE tps_point SET cadence_ms = 60000 WHERE tick_id='t1'",
            [],
        )
        .unwrap();
        let now: Option<i64> = conn
            .query_row(
                "SELECT cadence_ms FROM tps_point WHERE tick_id='t1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(now, Some(60000));
        migrate(&conn).unwrap(); // 幂等
    }

    /// S1：`codex_ipc_probe` 老库（无证据列）迁移补 `evidence_at` / `evidence_stage`
    /// 两列 + 建 `codex_ipc_schema_evidence` 决策词表。**不改旧行**：存量行两列为
    /// NULL（旧成功由读侧 has_evidence 按旧值兼容识别，见 DAO 老数据回归）；
    /// 幂等两遍不报错。
    #[test]
    fn migrate_codex_ipc_probe_adds_evidence_columns_keeps_legacy_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE codex_ipc_probe (
                probe_key        TEXT NOT NULL,
                capability       TEXT NOT NULL,
                state            TEXT NOT NULL,
                probe_stage      TEXT,
                error_code       TEXT,
                attempts         INTEGER NOT NULL DEFAULT 1,
                first_seen_at    INTEGER NOT NULL,
                last_seen_at     INTEGER NOT NULL,
                next_retry_at    INTEGER,
                last_duration_ms INTEGER,
                PRIMARY KEY (probe_key, capability)
            );
            INSERT INTO codex_ipc_probe
                (probe_key, capability, state, probe_stage, attempts, first_seen_at, last_seen_at)
             VALUES ('windows|old|-|1', 'state', 'probed', 'P3', 2, 500, 900);",
        )
        .unwrap();
        migrate(&conn).unwrap();
        // 两列就位 + 决策词表就位
        assert!(conn
            .prepare("SELECT evidence_at, evidence_stage FROM codex_ipc_probe LIMIT 0")
            .is_ok());
        assert!(conn
            .prepare("SELECT probe_key FROM codex_ipc_schema_evidence LIMIT 0")
            .is_ok());
        // 旧行原样保留（不删不改），证据列取 NULL 缺省
        let (state, evidence_at): (String, Option<i64>) = conn
            .query_row(
                "SELECT state, evidence_at FROM codex_ipc_probe WHERE probe_key = 'windows|old|-|1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((state.as_str(), evidence_at), ("probed", None));
        // 幂等：迁移两遍不报错
        migrate(&conn).unwrap();
    }

    /// 终审 F1 + Gate C 裁决（方向 b）：bug 时代的假证据（含**重试累积形态**）被
    /// 迁移清除；真成功证据保留；**「成功后失败」行按裁决一并清据、承担一次性
    /// 重探代价**（表未发版；写路径的保留语义由 ON CONFLICT 臂继续保证）。
    /// 形态覆盖：①首次失败假证据（attempts=1）；②假证据经退避重试累积到
    /// attempts=2（COALESCE 保留臂——初版 attempts=1 判据漏掉的形态）；③真首次
    /// 成功（保留）；④真成功后失败（清据 + 注明代价）。幂等两遍。
    #[test]
    fn migrate_codex_ipc_probe_clears_fake_evidence_keeps_real() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE codex_ipc_probe (
                probe_key        TEXT NOT NULL,
                capability       TEXT NOT NULL,
                state            TEXT NOT NULL,
                probe_stage      TEXT,
                error_code       TEXT,
                attempts         INTEGER NOT NULL DEFAULT 1,
                first_seen_at    INTEGER NOT NULL,
                last_seen_at     INTEGER NOT NULL,
                next_retry_at    INTEGER,
                last_duration_ms INTEGER,
                fingerprint      TEXT,
                evidence_at      INTEGER,
                evidence_stage   TEXT,
                PRIMARY KEY (probe_key, capability)
            );
            -- 假证据①：首次 inconclusive（bug INSERT 臂写的 now=1000）
            INSERT INTO codex_ipc_probe
                (probe_key, capability, state, probe_stage, error_code, attempts,
                 first_seen_at, last_seen_at, evidence_at, evidence_stage)
             VALUES ('windows|fake|-|1', 'state', 'inconclusive', 'P1', 'timeout', 1,
                     1000, 1000, 1000, 'P1');
            -- 假证据②：首次 failed
            INSERT INTO codex_ipc_probe
                (probe_key, capability, state, probe_stage, error_code, attempts,
                 first_seen_at, last_seen_at, evidence_at, evidence_stage)
             VALUES ('windows|fake|-|1', 'send', 'failed', NULL, 'method_not_found', 1,
                     2000, 2000, 2000, NULL);
            -- 真证据①：首次成功（attempts=1 ∧ probed）
            INSERT INTO codex_ipc_probe
                (probe_key, capability, state, probe_stage, attempts,
                 first_seen_at, last_seen_at, evidence_at, evidence_stage)
             VALUES ('windows|real|-|1', 'state', 'probed', 'P3', 1,
                     3000, 3000, 3000, 'P3');
            -- 假证据③（Gate C 补充形态）：假证据经退避重试累积（attempts=2）——
            -- ON CONFLICT 的 COALESCE 保留臂把首写假证据带到 attempts≥2，
            -- 行级与真「成功后失败」不可判别（evidence_at 都=首写时间）
            INSERT INTO codex_ipc_probe
                (probe_key, capability, state, probe_stage, error_code, attempts,
                 first_seen_at, last_seen_at, evidence_at, evidence_stage)
             VALUES ('windows|fake|-|2', 'state', 'inconclusive', 'P1', 'timeout', 2,
                     1500, 6000, 1500, 'P1');
            -- 真证据②：成功后失败（attempts=2）——**Gate C 裁决：一并清据**，
            -- 承担一次性重探代价（表未发版；新数据的保留语义由写路径继续保证）
            INSERT INTO codex_ipc_probe
                (probe_key, capability, state, probe_stage, error_code, attempts,
                 first_seen_at, last_seen_at, evidence_at, evidence_stage)
             VALUES ('windows|real|-|1', 'send', 'failed', 'P1', 'cli_missing', 2,
                     4000, 5000, 4000, 'P1');",
        )
        .unwrap();
        migrate(&conn).unwrap();
        // 假证据被清（含 Gate C 补充的重试累积形态）——读侧 has_evidence 随之
        // 回落 false → 重探不再被短路
        for (key, cap) in [
            ("windows|fake|-|1", "state"),
            ("windows|fake|-|1", "send"),
            ("windows|fake|-|2", "state"),
        ] {
            let (evidence_at, evidence_stage): (Option<i64>, Option<String>) = conn
                .query_row(
                    "SELECT evidence_at, evidence_stage FROM codex_ipc_probe \
                     WHERE probe_key = ?1 AND capability = ?2",
                    [key, cap],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(
                (evidence_at, evidence_stage),
                (None, None),
                "假证据（首写 + 重试累积形态）必须被清除：{key}/{cap}"
            );
        }
        // 真首次成功保留
        let real_state: Option<i64> = conn
            .query_row(
                "SELECT evidence_at FROM codex_ipc_probe \
                 WHERE probe_key = 'windows|real|-|1' AND capability = 'state'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(real_state, Some(3000), "首次成功的真证据保留");
        // Gate C 裁决：「成功后失败」行在修复后证据为空（一次性代价——下次触发
        // 重探一次；写路径的保留语义由 ON CONFLICT 臂继续保证，新数据不受影响）
        let real_send: Option<i64> = conn
            .query_row(
                "SELECT evidence_at FROM codex_ipc_probe \
                 WHERE probe_key = 'windows|real|-|1' AND capability = 'send'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            real_send, None,
            "成功后失败行按裁决清据（一次性重探代价，表未发版）"
        );
        // 幂等：迁移两遍不再清任何行（真成功证据不被二遍误清）
        migrate(&conn).unwrap();
        let real_state2: Option<i64> = conn
            .query_row(
                "SELECT evidence_at FROM codex_ipc_probe \
                 WHERE probe_key = 'windows|real|-|1' AND capability = 'state'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(real_state2, Some(3000), "幂等：真成功证据不被二遍迁移误清");
        // 完成标记已落（一次性清理的持久凭据；首跑无待清行也要落——见下方空表用例）
        assert!(
            conn.query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' \
                 AND name='codex_ipc_probe_fake_evidence_purge_done'",
                [],
                |_| Ok(()),
            )
            .is_ok(),
            "一次性清理必须留持久完成标记"
        );
    }

    /// 复审 R1（P1）：一次性清理必须**真的只跑一次**——标记后新增的真「成功→
    /// 失败」证据不得被后续迁移清除。序列 = 复审原文：migrate（清一次）→ 写真
    /// 成功证据 → 记失败（证据保留）→ 再 migrate → **断言证据保留**（红 = 被清）。
    #[test]
    fn fake_evidence_purge_is_one_shot_new_evidence_survives_later_migrations() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE codex_ipc_probe (
                probe_key        TEXT NOT NULL,
                capability       TEXT NOT NULL,
                state            TEXT NOT NULL,
                probe_stage      TEXT,
                error_code       TEXT,
                attempts         INTEGER NOT NULL DEFAULT 1,
                first_seen_at    INTEGER NOT NULL,
                last_seen_at     INTEGER NOT NULL,
                next_retry_at    INTEGER,
                last_duration_ms INTEGER,
                fingerprint      TEXT,
                evidence_at      INTEGER,
                evidence_stage   TEXT,
                PRIMARY KEY (probe_key, capability)
            );",
        )
        .unwrap();
        // 第一次 migrate：无待清行也必须落完成标记
        migrate(&conn).unwrap();
        assert!(
            conn.query_row(
                "SELECT 1 FROM codex_ipc_probe_fake_evidence_purge_done",
                [],
                |_| Ok(()),
            )
            .is_ok(),
            "无待清行也要记录完成"
        );
        // 修复后写路径：真成功证据 → 随后失败（证据由 ON CONFLICT 保留）
        crate::database::dao::codex_ipc_probe::upsert_ok_conn(
            &conn,
            "windows|fresh|-|1",
            "state",
            Some("P3"),
            None,
            Some(100),
            1_000,
        )
        .unwrap();
        crate::database::dao::codex_ipc_probe::upsert_fail_conn(
            &conn,
            "windows|fresh|-|1",
            "state",
            Some("P1"),
            "cli_missing",
            None,
            Some(80),
            2_000,
        )
        .unwrap();
        let before: (Option<i64>, String, i64) = conn
            .query_row(
                "SELECT evidence_at, state, attempts FROM codex_ipc_probe \
                 WHERE probe_key = 'windows|fresh|-|1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            before,
            (Some(1_000), "failed".into(), 2),
            "前置：成功后失败保留证据（既有契约）"
        );
        // 再 migrate：**不得**清除标记之后新增的真证据（红 = 被清成 NULL）
        migrate(&conn).unwrap();
        let after: (Option<i64>, Option<String>) = conn
            .query_row(
                "SELECT evidence_at, evidence_stage FROM codex_ipc_probe \
                 WHERE probe_key = 'windows|fresh|-|1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            after,
            (Some(1_000), Some("P3".into())),
            "一次性清理完成后，新增真「成功→失败」证据必须跨迁移保留（R1 红 = 被清）"
        );
    }
}

#[cfg(test)]
mod batch_migration_tests {
    use super::*;

    #[test]
    fn legacy_queue_pause_gets_stable_identity_without_inferred_links() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE codex_queue_pause (
            thread_id TEXT PRIMARY KEY, paused_at INTEGER NOT NULL, pause_reason TEXT NOT NULL
        );
        INSERT INTO codex_queue_pause VALUES ('t', 1, 'interrupt_pending');",
        )
        .unwrap();
        let token = || {
            conn.query_row(
            "SELECT pause_token FROM codex_queue_pause WHERE thread_id='t' AND linked_pause_token IS NULL",
            [], |row| row.get::<_, String>(0)).unwrap()
        };
        migrate(&conn).unwrap();
        let first = token();
        assert!(first.starts_with("legacy:"));
        migrate(&conn).unwrap();
        assert_eq!(token(), first);
    }

    /// 2026-10-31 实机：早期建出的 `codex_send_batch_members` 只有 3 列，
    /// 而查询按 `member_id, wire_text, signature_applied` 取值 →
    /// `no such column: signature_applied`，合并发送的回队路径直接失败。
    /// 迁移必须把这一列补上（幂等、可重入、老行有确定默认值）。
    #[test]
    fn migrate_adds_batch_signature_column_to_legacy_table() {
        let conn = Connection::open_in_memory().unwrap();
        // 老库形状：只有 3 列
        conn.execute_batch(
            "CREATE TABLE codex_send_batch_members (
                member_id TEXT PRIMARY KEY,
                leader_id TEXT NOT NULL,
                wire_text TEXT NOT NULL
            );
            INSERT INTO codex_send_batch_members (member_id, leader_id, wire_text)
            VALUES ('m1', 'l1', '旧批次正文');",
        )
        .unwrap();
        migrate(&conn).unwrap();
        assert!(
            conn.prepare("SELECT signature_applied FROM codex_send_batch_members LIMIT 0")
                .is_ok(),
            "迁移后必须有 signature_applied 列"
        );
        // 老行有确定默认值（未签名 = 0，与旧的行为一致）
        let v: i64 = conn
            .query_row(
                "SELECT signature_applied FROM codex_send_batch_members WHERE member_id='m1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v, 0, "老行回填 0（未签名）");
        // 幂等：再跑一遍不报错
        migrate(&conn).unwrap();
    }
}

#[cfg(test)]
mod b1_hint_migration_tests {
    use super::*;

    #[test]
    fn b1_legacy_hint_migration() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE codex_interaction_hints (
                thread_id TEXT NOT NULL, source_turn_id TEXT NOT NULL,
                source_item_id TEXT NOT NULL, question_index INTEGER NOT NULL,
                last_fact TEXT NOT NULL, updated_at INTEGER NOT NULL,
                PRIMARY KEY (thread_id, source_turn_id, source_item_id, question_index)
            );
            INSERT INTO codex_interaction_hints VALUES ('th','turn','item',0,'answered',1);",
        )
        .unwrap();
        crate::database::schema::init(&conn).unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        for column in [
            "observation_epoch",
            "observation_seq",
            "proof_version",
            "answer_turn_id",
            "answer_item_id",
            "answer_digest",
            "evidence_state",
        ] {
            assert!(
                column_exists(&conn, "codex_interaction_hints", column),
                "missing {column}"
            );
        }
        let row: (String, Option<i64>, Option<i64>) = conn.query_row(
            "SELECT last_fact, observation_epoch, observation_seq FROM codex_interaction_hints WHERE thread_id='th'",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap();
        assert_eq!(row, ("answered".into(), None, None));
        type WitnessColumns = (
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let evidence: WitnessColumns = conn.query_row(
            "SELECT proof_version, answer_turn_id, answer_item_id, answer_digest, evidence_state FROM codex_interaction_hints WHERE thread_id='th'", [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ).unwrap();
        assert_eq!(evidence, (None, None, None, None, None));
    }

    type B1Column = (i64, String, String, i64, Option<String>, i64);
    #[derive(Debug, PartialEq, Eq)]
    struct B1Shape {
        tables: Vec<(String, String)>,
        columns: Vec<B1Column>,
        writer: Vec<(i64, i64)>,
        hints: Vec<(String, i64)>,
    }

    fn b1_shape(conn: &Connection) -> B1Shape {
        let mut tables = conn.prepare("SELECT name,sql FROM sqlite_master WHERE type='table' AND name IN ('codex_interaction_hints','codex_hint_writer_state') ORDER BY name").unwrap();
        let tables = tables
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let mut cols = conn
            .prepare("PRAGMA table_info(codex_interaction_hints)")
            .unwrap();
        let cols = cols
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let writer = if table_exists(conn, "codex_hint_writer_state") {
            let mut q = conn
                .prepare("SELECT singleton, epoch FROM codex_hint_writer_state ORDER BY singleton")
                .unwrap();
            let rows = q
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            rows
        } else {
            vec![]
        };
        let hints = if table_exists(conn, "codex_interaction_hints") {
            let mut q = conn
                .prepare(
                    "SELECT last_fact,updated_at FROM codex_interaction_hints ORDER BY thread_id",
                )
                .unwrap();
            let rows = q
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            rows
        } else {
            vec![]
        };
        B1Shape {
            tables,
            columns: cols,
            writer,
            hints,
        }
    }

    fn run_b1_injected(conn: &Connection, fault: Option<u8>) -> rusqlite::Result<()> {
        migrate_b1_hint_schema_with(conn, |step| {
            if Some(step) == fault {
                Err(rusqlite::Error::InvalidQuery)
            } else {
                Ok(())
            }
        })
    }

    #[test]
    fn b1_migration_rolls_back_partial_schema() {
        for shape in 0..3 {
            for fault in 1..=3 {
                let conn = Connection::open_in_memory().unwrap();
                crate::database::schema::init(&conn).unwrap();
                conn.execute("INSERT INTO codex_interaction_hints VALUES ('th','turn','item',0,'answered',7)", []).unwrap();
                if shape == 1 {
                    conn.execute_batch("CREATE TABLE codex_hint_writer_state (singleton INTEGER PRIMARY KEY CHECK(singleton=1), epoch INTEGER NOT NULL CHECK(epoch>=0)); INSERT INTO codex_hint_writer_state VALUES(1,7);").unwrap();
                }
                if shape == 2 {
                    conn.execute(
                        "ALTER TABLE codex_interaction_hints ADD COLUMN observation_epoch INTEGER",
                        [],
                    )
                    .unwrap();
                }
                let before = b1_shape(&conn);
                assert!(
                    run_b1_injected(&conn, Some(fault)).is_err(),
                    "shape={shape} fault={fault}"
                );
                assert_eq!(
                    b1_shape(&conn),
                    before,
                    "事务失败必须恢复原有形态 shape={shape} fault={fault}"
                );
                run_b1_injected(&conn, None).unwrap();
                run_b1_injected(&conn, None).unwrap();
                assert!(column_exists(
                    &conn,
                    "codex_interaction_hints",
                    "observation_epoch"
                ));
                assert!(column_exists(
                    &conn,
                    "codex_interaction_hints",
                    "observation_seq"
                ));
                assert_eq!(
                    b1_shape(&conn).writer,
                    vec![(1, if shape == 1 { 7 } else { 0 })]
                );
                assert_eq!(b1_shape(&conn).hints, vec![("answered".into(), 7)]);
            }
        }
    }

    #[test]
    fn b1_fresh_database_uses_atomic_migration() {
        for fault in 1..=3 {
            let conn = Connection::open_in_memory().unwrap();
            crate::database::schema::init(&conn).unwrap();
            let before = b1_shape(&conn);
            assert!(!table_exists(&conn, "codex_hint_writer_state"));
            assert!(!column_exists(
                &conn,
                "codex_interaction_hints",
                "observation_epoch"
            ));
            assert!(run_b1_injected(&conn, Some(fault)).is_err());
            assert_eq!(b1_shape(&conn), before);
            migrate(&conn).unwrap();
            assert!(table_exists(&conn, "codex_hint_writer_state"));
            assert!(column_exists(
                &conn,
                "codex_interaction_hints",
                "observation_seq"
            ));
        }
    }

    #[test]
    fn b1_migration_without_hint_base_creates_no_writer() {
        let conn = Connection::open_in_memory().unwrap();
        run_b1_injected(&conn, None).unwrap();
        assert!(!table_exists(&conn, "codex_hint_writer_state"));
    }

    /// **F03 repair⑤：老库 inject_queue 缺 held_reason → migrate 幂等补列**。
    /// 新库由 schema.rs 直接带上（column_exists 短路）；本测模拟老库形状（表存在、
    /// 缺列），migrate 后补列且已有行保持可用。
    #[test]
    fn inject_queue_held_reason_migration_adds_column() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 重建为 F03 前的旧形状（无 held_reason）
        conn.execute_batch(
            "DROP TABLE inject_queue;
             CREATE TABLE inject_queue (
                 id            INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id    TEXT NOT NULL,
                 agent_type    TEXT NOT NULL,
                 device_id     TEXT NOT NULL,
                 device_name   TEXT NOT NULL,
                 content       TEXT NOT NULL,
                 enqueued_at   INTEGER NOT NULL,
                 sent_at       INTEGER,
                 failed_reason TEXT
             );
             INSERT INTO inject_queue
                 (session_id, agent_type, device_id, device_name, content, enqueued_at)
             VALUES ('s1','claude','d1','iPhone','old-row',1000);",
        )
        .unwrap();
        assert!(!column_exists(&conn, "inject_queue", "held_reason"));
        migrate(&conn).unwrap();
        assert!(
            column_exists(&conn, "inject_queue", "held_reason"),
            "migrate 必须补 held_reason 列"
        );
        let v: Option<String> = conn
            .query_row(
                "SELECT held_reason FROM inject_queue WHERE content='old-row'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v, None, "老行 held_reason 为 NULL（仍可派发）");
        // 幂等：再跑一次不报错
        migrate(&conn).unwrap();
    }

    /// **R01：老库 inject_queue 缺 dispatch_reserved_at / recovery_reason → migrate
    /// 幂等补两列；老行两列均为 NULL（= 未占位、无 recovery，语义同旧版 pending）。**
    ///
    /// 老行的 NULL 不得被读成「已占位/待核对」——否则升级后所有历史排队行都会
    /// 永久不可自动派发（语义迁移纪律：新列缺省值必须等于旧语义）。
    #[test]
    fn inject_queue_dispatch_state_migration_adds_columns() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 重建为 R01 前的旧形状（无 dispatch_reserved_at / recovery_reason）
        conn.execute_batch(
            "DROP TABLE inject_queue;
             CREATE TABLE inject_queue (
                 id            INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id    TEXT NOT NULL,
                 agent_type    TEXT NOT NULL,
                 device_id     TEXT NOT NULL,
                 device_name   TEXT NOT NULL,
                 content       TEXT NOT NULL,
                 enqueued_at   INTEGER NOT NULL,
                 sent_at       INTEGER,
                 failed_reason TEXT,
                 held_reason   TEXT
             );
             INSERT INTO inject_queue
                 (session_id, agent_type, device_id, device_name, content, enqueued_at)
             VALUES ('s1','claude','d1','iPhone','old-row',1000);",
        )
        .unwrap();
        assert!(!column_exists(
            &conn,
            "inject_queue",
            "dispatch_reserved_at"
        ));
        assert!(!column_exists(&conn, "inject_queue", "recovery_reason"));
        migrate(&conn).unwrap();
        assert!(
            column_exists(&conn, "inject_queue", "dispatch_reserved_at"),
            "migrate 必须补 dispatch_reserved_at 列"
        );
        assert!(
            column_exists(&conn, "inject_queue", "recovery_reason"),
            "migrate 必须补 recovery_reason 列"
        );
        let (reserved, recovery): (Option<i64>, Option<String>) = conn
            .query_row(
                "SELECT dispatch_reserved_at, recovery_reason FROM inject_queue WHERE content='old-row'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            reserved, None,
            "老行 dispatch_reserved_at 为 NULL（未占位）"
        );
        assert_eq!(recovery, None, "老行 recovery_reason 为 NULL（无待核对）");
        // 老行仍是 pending（新列缺省值 = 旧语义）
        let pending: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM inject_queue WHERE content='old-row' AND sent_at IS NULL \
                 AND failed_reason IS NULL AND held_reason IS NULL \
                 AND dispatch_reserved_at IS NULL AND recovery_reason IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pending, 1, "迁移后老行必须仍是可自动派发的 pending");
        // 幂等：再跑一次不报错
        migrate(&conn).unwrap();
    }

    /// **R02：老库完全没有 `inject_relay_barriers` → migrate 幂等建表；新表为空
    /// （= 无在途接力，旧语义：下一个可输入态由启动对账重新判定）。**
    ///
    /// 为什么必须用 `IF NOT EXISTS` 而不是 `ALTER`：这是**新表**而非补列。老库升级后
    /// 空表完全等价于旧行为（屏障只影响「已派出但未观测回合」的窗口），不会卡住任何
    /// 历史排队行。
    #[test]
    fn inject_relay_barriers_migration_creates_table_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn.execute_batch("DROP TABLE inject_relay_barriers;")
            .unwrap();
        assert!(
            !table_exists(&conn, "inject_relay_barriers"),
            "夹具必须先退回老库形状（无屏障表）"
        );
        migrate(&conn).unwrap();
        assert!(
            table_exists(&conn, "inject_relay_barriers"),
            "migrate 必须给老库建出接力屏障表"
        );
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM inject_relay_barriers", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0, "新表初始为空（无在途接力）");
        // phase 约束在建表时就生效（不是靠调用方自觉）
        assert!(
            conn.execute(
                "INSERT INTO inject_relay_barriers
                     (session_id, item_id, phase, dispatch_scan_epoch, updated_at)
                 VALUES ('s1', 1, 'bogus_phase', 0, 0)",
                [],
            )
            .is_err(),
            "非法 phase 必须被 CHECK 拒绝"
        );
        // 幂等：再跑一次不报错
        migrate(&conn).unwrap();
        assert!(table_exists(&conn, "inject_relay_barriers"));
    }

    /// **R03-3（Major 1）：老库（上一版屏障表无 `target_pid`）补列幂等**。
    ///
    /// 语义：老行的 `target_pid` 取 DEFAULT 0 = 不可核验 → 推进/放行一律拒绝
    /// （保守：宁可停用自动接力，也不让改绑后的会话借旧证据放行后继）。
    #[test]
    fn inject_relay_barriers_migration_adds_target_pid_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 退回上一版形状：无 target_pid 列的表 + 一条已提交屏障老行
        conn.execute_batch(
            "DROP TABLE inject_relay_barriers;
             CREATE TABLE inject_relay_barriers (
                 session_id          TEXT PRIMARY KEY,
                 item_id             INTEGER NOT NULL,
                 phase               TEXT NOT NULL CHECK(phase IN ('awaiting_turn_start','awaiting_terminal')),
                 dispatch_scan_epoch INTEGER NOT NULL,
                 agent_type          TEXT NOT NULL,
                 boot_id             TEXT NOT NULL,
                 committed           INTEGER NOT NULL DEFAULT 0,
                 pending_turn_epoch   INTEGER,
                 updated_at          INTEGER NOT NULL
             );
             INSERT INTO inject_relay_barriers
                 (session_id, item_id, phase, dispatch_scan_epoch, agent_type, boot_id,
                  committed, pending_turn_epoch, updated_at)
             VALUES ('s-old', 7, 'awaiting_terminal', 10, 'claude', 'boot-A', 1, NULL, 1000);",
        )
        .unwrap();
        assert!(!column_exists(&conn, "inject_relay_barriers", "target_pid"));

        migrate(&conn).unwrap();
        assert!(
            column_exists(&conn, "inject_relay_barriers", "target_pid"),
            "migrate 必须给老库补出 target_pid 列"
        );
        let pid: i64 = conn
            .query_row(
                "SELECT target_pid FROM inject_relay_barriers WHERE session_id = 's-old'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pid, 0, "老行 target_pid = 0（不可核验，保守拒绝推进）");

        // 幂等：再跑一次不报错、值不变
        migrate(&conn).unwrap();
        let pid2: i64 = conn
            .query_row(
                "SELECT target_pid FROM inject_relay_barriers WHERE session_id = 's-old'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pid2, 0);
    }

    #[test]
    fn r02_followup_relay_identity_migration_is_idempotent_and_keeps_legacy_unverified() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        for column in [
            "previous_turn_id",
            "target_turn_id",
            "pending_turn_id",
            "source_channel",
            "dispatch_action_id",
        ] {
            conn.execute(
                &format!("ALTER TABLE inject_relay_barriers DROP COLUMN {column}"),
                [],
            )
            .unwrap();
        }
        crate::database::dao::inject_relay_barrier::upsert_barrier_conn(
            &conn,
            "s-legacy-relay",
            7,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL,
            10,
            "claude",
            "boot-A",
            1,
            4242,
            1000,
        )
        .unwrap();

        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let barrier =
            crate::database::dao::inject_relay_barrier::get_barrier_conn(&conn, "s-legacy-relay")
                .expect("迁移不得删除历史屏障");
        assert_eq!(barrier.previous_turn_id, None);
        assert_eq!(barrier.target_turn_id, None);
        assert_eq!(barrier.pending_turn_id, None);
        assert_eq!(barrier.source_channel, "");
        assert_eq!(barrier.dispatch_action_id, "");
        assert_eq!(barrier.target_pid, 4242, "既有辅助事实原样保留");
    }

    // ===== P3-1e（B2 归档主键补 agent_type）：老库重建 + 幂等 =====

    fn archive_pk(conn: &Connection) -> Vec<String> {
        conn.prepare(
            "SELECT name FROM pragma_table_info('session_archive','main') WHERE pk > 0 ORDER BY pk",
        )
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    }

    fn archive_rows(conn: &Connection) -> Vec<(String, String, String, String, String)> {
        conn.prepare(
            "SELECT session_id, instance_key, agent_type, project_path, COALESCE(title,'')
             FROM session_archive ORDER BY session_id, agent_type",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    }

    /// 线上旧形状：主键 (session_id, instance_key)、agent_type 为普通列。重建后
    /// 主键必须含 agent_type，全部历史行原样保留；重复执行幂等。
    #[test]
    fn archive_pk_upgrade_adds_agent_type_and_preserves_history_idempotently() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        // 原生表 agent_type 为 NOT NULL；此处放宽为可空，顺带验证防御默认值分支
        // （NULL → 空串 = 未知工具，B2 经 agent_type_from_tool_id("") 保守拒绝）。
        c.execute_batch(
            "DROP TABLE session_archive;
             CREATE TABLE session_archive (
                 session_id TEXT NOT NULL,
                 instance_key TEXT NOT NULL DEFAULT '',
                 agent_type TEXT,
                 project_path TEXT NOT NULL,
                 project_name TEXT NOT NULL,
                 title TEXT,
                 last_status TEXT NOT NULL,
                 first_seen TEXT NOT NULL,
                 last_seen TEXT NOT NULL,
                 updated_at TEXT NOT NULL,
                 PRIMARY KEY (session_id, instance_key)
             );
             INSERT INTO session_archive VALUES
               ('s-claude','','claude','/p/claude','claude','t','idle','a','b','c'),
               ('s-codex','','codex','/p/codex','codex',NULL,'waiting','d','e','f'),
               ('s-dsh','inst-a','dsh','/p/dsh','dsh','x','processing','g','h','i'),
               ('s-unknown','',NULL,'/p/unknown','unknown','u','idle','j','k','l');",
        )
        .unwrap();

        migrate(&c).unwrap();

        assert_eq!(
            archive_pk(&c),
            vec!["session_id", "instance_key", "agent_type"]
        );
        assert_eq!(
            archive_rows(&c),
            vec![
                (
                    "s-claude".into(),
                    "".into(),
                    "claude".into(),
                    "/p/claude".into(),
                    "t".into()
                ),
                (
                    "s-codex".into(),
                    "".into(),
                    "codex".into(),
                    "/p/codex".into(),
                    "".into()
                ),
                (
                    "s-dsh".into(),
                    "inst-a".into(),
                    "dsh".into(),
                    "/p/dsh".into(),
                    "x".into()
                ),
                (
                    "s-unknown".into(),
                    "".into(),
                    "".into(),
                    "/p/unknown".into(),
                    "u".into()
                ),
            ]
        );

        // 幂等：重复执行 migrate 零改动、零丢行、无 legacy 残留
        migrate(&c).unwrap();
        assert_eq!(
            archive_pk(&c),
            vec!["session_id", "instance_key", "agent_type"]
        );
        assert_eq!(archive_rows(&c).len(), 4);
        assert!(!table_exists(&c, "session_archive_legacy_pk"));
    }

    /// 最老形状（017e8264）：session_id 单列主键、无 instance_key 列——经一次重建
    /// 直达最终主键（不再二次重建），旧行补空实例键且 agent_type 原样保留。
    #[test]
    fn archive_very_legacy_without_instance_key_upgrades_to_agent_type_pk_idempotently() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        c.execute_batch(
            "DROP TABLE session_archive;
             CREATE TABLE session_archive (
                 session_id TEXT PRIMARY KEY,
                 agent_type TEXT NOT NULL,
                 project_path TEXT NOT NULL,
                 project_name TEXT NOT NULL,
                 title TEXT,
                 last_status TEXT NOT NULL,
                 first_seen TEXT NOT NULL,
                 last_seen TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             );
             INSERT INTO session_archive VALUES
               ('old-1','claude','/p/one','one','标题','idle','a','b','c'),
               ('old-2','opencode','/p/two','two',NULL,'waiting','d','e','f');",
        )
        .unwrap();

        migrate(&c).unwrap();

        assert_eq!(
            archive_pk(&c),
            vec!["session_id", "instance_key", "agent_type"]
        );
        assert_eq!(
            archive_rows(&c),
            vec![
                (
                    "old-1".into(),
                    "".into(),
                    "claude".into(),
                    "/p/one".into(),
                    "标题".into()
                ),
                (
                    "old-2".into(),
                    "".into(),
                    "opencode".into(),
                    "/p/two".into(),
                    "".into()
                ),
            ]
        );

        migrate(&c).unwrap();
        assert_eq!(archive_rows(&c).len(), 2);
        assert!(!table_exists(&c, "session_archive_legacy"));
        assert!(!table_exists(&c, "session_archive_legacy_pk"));
    }
}

#[cfg(test)]
mod stop239_schema_tests {
    use super::*;

    #[test]
    fn stop239_upgrade_keeps_manual_pending_and_native_ledger() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!(
            "../../tests/fixtures/codex_stop239_pre_attempt.sql"
        ))
        .unwrap();
        // 三张表来自上一版已提交真实 DDL，未用候选 init 预建其他表或新账本。
        c.execute_batch(
            "INSERT INTO codex_queue_pause(thread_id, paused_at, pause_reason, pause_token, pause_turn_id)
                 VALUES ('t',10,'manual','manual-token',NULL), ('t',20,'interrupt_pending','pending-token','turn-old');
             INSERT INTO codex_actions(action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at,compat_outstanding,compat_turn_id)
                 VALUES ('nq','phone','phone','t','send','hash','cm','accepted','desktop_native_queue',1,2,1,'turn-old');
             INSERT INTO codex_native_queue_actions(action_id,ticket_digest,host_generation,package_version,cli_version,cli_path_digest,rollout_path_digest,watermark_json,phase,might_have_submitted,observed_turn_id,created_at,updated_at)
                 VALUES ('nq','ticket','gen','v','v','cli','rollout','{\"v\":1}','observed_in_thread',1,'turn-old',1,2);"
        ).unwrap();
        let snapshot = || {
            let mut stmt = c.prepare("SELECT pause_reason,pause_token,pause_turn_id,paused_at FROM codex_queue_pause ORDER BY paused_at").unwrap();
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            let ledger = c.query_row("SELECT a.state,a.compat_outstanding,a.compat_turn_id,n.phase,n.might_have_submitted,n.observed_turn_id,n.watermark_json FROM codex_actions a JOIN codex_native_queue_actions n USING(action_id) WHERE action_id='nq'",[],|r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,String>(5)?,r.get::<_,String>(6)?))).unwrap();
            (rows, ledger)
        };
        let before = snapshot();
        assert_eq!(before.0[0].1, "manual-token");
        assert_eq!(before.1 .3, "observed_in_thread");
        for _ in 0..2 {
            // 与安装升级的实际启动顺序一致；其它域在这个最小旧库夹具中尚未创建。
            crate::database::schema::init(&c).unwrap();
            migrate(&c).unwrap();
            // 首次升级与重复启动必须拥有窄域表。
            let ddl: String = c.query_row("SELECT sql FROM main.sqlite_schema WHERE type='table' AND name='codex_windows_stop_attempt'", [], |r| r.get(0)).unwrap();
            assert!(ddl.contains("PRIMARY KEY (host_id, thread_id, turn_id)"));
            assert_eq!(
                snapshot(),
                before,
                "旧人工暂停、interrupt_pending 与原生账本应逐字段保留"
            );
        }
    }
}
