//! 看板按时间窗选取摘要，历史导入保留全量读取。
use super::discovery::{extract_project_path_from_workspace_uris, in_board_window, SummaryRecord};
use crate::{monitor::session_scan::SCAN_FRESH_SECS, session::ProcessForm};
use rusqlite::{types::ValueRef, Connection, OpenFlags};
use std::{path::Path, time::Duration};

/// 安全解析 SQLite `numeric` 布尔列（兼容 integer `0/1`、float `0.0/1.0`、text `"true"/"false"`/`"0"/"1"` 与 `NULL`）。
fn parse_sqlite_bool(val: ValueRef<'_>) -> Option<bool> {
    match val {
        ValueRef::Null => None,
        ValueRef::Integer(n) => Some(n != 0),
        ValueRef::Real(f) => Some(f != 0.0),
        ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?.trim().to_ascii_lowercase();
            match s.as_str() {
                "true" | "1" | "yes" => Some(true),
                "false" | "0" | "no" | "" => Some(false),
                _ => None,
            }
        }
        ValueRef::Blob(_) => None,
    }
}

/// 安全解析 SQLite `datetime` 时间列（兼容 `YYYY-MM-DD HH:MM:SS(.f)?+00:00`、RFC3339、
/// Go 零值 `0001-01-01 00:00:00+00:00` → `None`、integer unix 秒/毫秒/微秒/纳秒与 `NULL`）。
fn parse_sqlite_datetime(val: ValueRef<'_>) -> Option<i64> {
    let normalize_epoch = |n: i64| -> Option<i64> {
        if n <= 0 {
            None
        } else if n > 10_000_000_000 {
            Some(if n >= 10_000_000_000_000_000 {
                n / 1_000_000_000
            } else if n >= 10_000_000_000_000 {
                n / 1_000_000
            } else {
                n / 1000
            })
        } else {
            Some(n)
        }
    };
    match val {
        ValueRef::Null | ValueRef::Blob(_) => None,
        ValueRef::Integer(n) => normalize_epoch(n),
        ValueRef::Real(f) => {
            if !f.is_finite() || f <= 0.0 {
                None
            } else {
                normalize_epoch(f as i64)
            }
        }
        ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?.trim();
            if s.is_empty() || s.starts_with("0001-01-01") {
                return None;
            }
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
                let ts = dt.timestamp();
                return (ts > 0).then_some(ts);
            }
            // SQLite/Go 常见格式：`2026-12-19 03:30:22.656223+00:00`（空格分隔日期与时间）
            let rfc_candidate = if s.len() > 10 && s.as_bytes()[10] == b' ' {
                let mut owned = s.to_string();
                owned.replace_range(10..11, "T");
                owned
            } else {
                s.to_string()
            };
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&rfc_candidate) {
                let ts = dt.timestamp();
                return (ts > 0).then_some(ts);
            }
            if let Ok(dt) = chrono::DateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f%z") {
                let ts = dt.timestamp();
                return (ts > 0).then_some(ts);
            }
            // Go Time.String() 的时区缩写只作展示，以数值偏移为准。
            if let Some((date, zone)) = s.rsplit_once(' ') {
                if zone.bytes().all(|b| b.is_ascii_alphabetic()) {
                    if let Ok(dt) =
                        chrono::DateTime::parse_from_str(date, "%Y-%m-%d %H:%M:%S%.f %z")
                    {
                        return (dt.timestamp() > 0).then_some(dt.timestamp());
                    }
                }
            }
            if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f") {
                let ts = naive.and_utc().timestamp();
                return (ts > 0).then_some(ts);
            }
            s.parse::<i64>().ok().and_then(normalize_epoch)
        }
    }
}

fn record(form: ProcessForm, row: &rusqlite::Row<'_>) -> rusqlite::Result<SummaryRecord> {
    let conversation_id: String = row.get(0)?;
    let parent_conversation_id: Option<String> = row.get(1)?;
    let title: Option<String> = row.get(2)?;
    let workspace_uris: Option<String> = row.get(3)?;
    let status: Option<String> = row.get(4)?;
    let not_fully_idle = parse_sqlite_bool(row.get_ref(5)?);
    let killed = parse_sqlite_bool(row.get_ref(6)?);
    let app_data_dir: Option<String> = row.get(7)?;
    let updated_at = parse_sqlite_datetime(row.get_ref(8)?);
    Ok(SummaryRecord {
        form,
        conversation_id,
        root_conversation_id: parent_conversation_id.filter(|s| !s.is_empty()),
        title: title.filter(|s| !s.is_empty()),
        project_path: extract_project_path_from_workspace_uris(workspace_uris),
        run_state: status.filter(|s| !s.is_empty()),
        not_fully_idle,
        killed,
        app_data_dir: app_data_dir.filter(|s| !s.is_empty()),
        artifact_count: None,
        updated_at,
        last_user_input_ts: row.get_ref(9).ok().and_then(parse_sqlite_datetime),
    })
}

const SELECT: &str = "SELECT conversation_id, parent_conversation_id, title, workspace_uris, status,
                not_fully_idle, killed, app_data_dir, last_modified_time FROM conversation_summaries";

pub fn read_summary_db_readonly(form: ProcessForm, db_path: &Path) -> Vec<SummaryRecord> {
    read(form, db_path, None)
}

pub(crate) fn read_board_summaries(
    form: ProcessForm,
    db_path: &Path,
    now_ts: i64,
) -> Vec<SummaryRecord> {
    read(form, db_path, Some((now_ts, &[])))
}

pub(crate) fn read_board_summaries_with_ids(
    form: ProcessForm,
    db_path: &Path,
    now_ts: i64,
    ids: &[String],
) -> Vec<SummaryRecord> {
    if ids.is_empty() {
        return read_board_summaries(form, db_path, now_ts);
    }
    read(form, db_path, Some((now_ts, ids)))
}

fn read(form: ProcessForm, path: &Path, board: Option<(i64, &[String])>) -> Vec<SummaryRecord> {
    if !path.is_file() {
        return vec![];
    }
    query(form, path, board).unwrap_or_else(|e| {
        log::warn!("antigravity: 只读查询摘要库失败 ({}): {e}", path.display());
        vec![]
    })
}

fn query(
    form: ProcessForm,
    path: &Path,
    board: Option<(i64, &[String])>,
) -> rusqlite::Result<Vec<SummaryRecord>> {
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(30))?;
    let tx = conn.transaction()?;
    // 老库缺少该列时仍能读取其余摘要，不能将最近文件更新时间当成用户输入时间。
    let select = if board.is_some()
        && tx
            .prepare("SELECT * FROM conversation_summaries LIMIT 0")?
            .column_names()
            .any(|column| column == "last_user_input_time")
    {
        SELECT.replace(
            " FROM conversation_summaries",
            ", last_user_input_time FROM conversation_summaries",
        )
    } else {
        SELECT.to_owned()
    };
    let mut args = Vec::new();
    let sql = if let Some((now, known)) = board {
        let mut ids = known.to_vec();
        // 原列范围可用时间索引。无索引时 SQLite 只需在库内筛选，历史正文不进入 Rust。
        // 日期字符串按时区偏移放宽一天，再用同一解析器精确复核，避免小数秒舍入。
        let start = now.saturating_sub(SCAN_FRESH_SECS as i64);
        let mut times=tx.prepare("SELECT conversation_id,last_modified_time FROM conversation_summaries
            WHERE last_modified_time BETWEEN date(?1,'unixepoch','-1 day') AND date(?2,'unixepoch','+2 days')
            OR last_modified_time BETWEEN ?1 AND ?2
            OR last_modified_time BETWEEN ?1*1000 AND (?2+1)*1000
            OR last_modified_time BETWEEN ?1*1000000 AND (?2+1)*1000000
            OR last_modified_time BETWEEN ?1*1000000000 AND (?2+1)*1000000000
            OR last_modified_time BETWEEN CAST(?1 AS TEXT) AND CAST(?2 AS TEXT)
            OR last_modified_time BETWEEN CAST(?1*1000 AS TEXT) AND CAST((?2+1)*1000 AS TEXT)
            OR last_modified_time BETWEEN CAST(?1*1000000 AS TEXT) AND CAST((?2+1)*1000000 AS TEXT)
            OR last_modified_time BETWEEN CAST(?1*1000000000 AS TEXT) AND CAST((?2+1)*1000000000 AS TEXT)")?;
        let mut rows = times.query([start, now])?;
        while let Some(row) = rows.next()? {
            if parse_sqlite_datetime(row.get_ref(1)?).is_some_and(|ts| in_board_window(ts, now)) {
                if let Ok(id) = row.get::<_, String>(0) {
                    ids.push(id);
                }
            }
        }
        if ids.is_empty() {
            return Ok(vec![]);
        }
        args.push(serde_json::Value::from(ids).to_string());
        // UNION 按 ID 去重并终止循环父链。一次绑定避免参数数量上限。
        format!(
            "WITH RECURSIVE wanted(id) AS (
            SELECT value FROM json_each(?1) WHERE value <> ''
            UNION SELECT s.parent_conversation_id FROM wanted w
            JOIN conversation_summaries s ON s.conversation_id=w.id
            WHERE s.parent_conversation_id <> ''
        ) {select} WHERE conversation_id IN (SELECT id FROM wanted)"
        )
    } else {
        select
    };
    let mut stmt = tx.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(args))?;
    let mut out = vec![];
    while let Some(row) = rows.next()? {
        match record(form, row) {
            Ok(rec) => out.push(rec),
            Err(e) => log::warn!(
                "antigravity: 跳过无法解析的摘要行 ({}): {e}",
                path.display()
            ),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    const NOW: i64 = 1_700_000_000;
    #[test]
    fn board_window_preserves_ancestors_known_ids_and_unbounded_history() {
        for ty in ["datetime", "TEXT", ""] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("test.db");
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(&format!("CREATE TABLE conversation_summaries (
              conversation_id TEXT,parent_conversation_id TEXT,last_modified_time {ty},title,workspace_uris,status,not_fully_idle,killed,app_data_dir);
              INSERT INTO conversation_summaries(conversation_id,parent_conversation_id,last_modified_time) VALUES
              ('s','mid',1699913600),('ms',NULL,1700000000999),('us',NULL,1700000000999999),('ns',NULL,1700000000999999999),
              ('go',NULL,'2023-11-15 06:13:20.999999999+08:00'),('sql',NULL,'2023-11-14 22:13:20'),('gmt',NULL,'2023-11-14 22:13:20.123 +0000 UTC'),
              ('old',NULL,1699913599),('future',NULL,1700000001),('mid','root',1),('root',NULL,NULL),
              ('known','cycle',1),('cycle','known',1);")).unwrap();
            let form = ProcessForm::App;
            let mut ids = read_board_summaries(form, &path, NOW)
                .into_iter()
                .map(|r| r.conversation_id)
                .collect::<Vec<_>>();
            ids.sort();
            assert_eq!(
                ids,
                ["gmt", "go", "mid", "ms", "ns", "root", "s", "sql", "us"],
                "{ty}"
            );
            assert_eq!(
                read_board_summaries_with_ids(form, &path, NOW, &["known".into()]).len(),
                11
            );
            assert_eq!(read_summary_db_readonly(form, &path).len(), 13);
            conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
            let start = std::time::Instant::now();
            assert!(read_board_summaries(form, &path, NOW).is_empty());
            assert!(start.elapsed() < Duration::from_secs(1));
        }
    }
}
