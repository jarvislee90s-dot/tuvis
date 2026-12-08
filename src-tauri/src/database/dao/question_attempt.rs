//! **问答批量提交的宿主侧原子 attempt 认领**（P1：跨标签/跨刷新防重放）。
//!
//! localStorage 的单槽「先读后写」在浏览器里不是原子的：B 读到空后暂停、A 登记
//! 并发起 POST、B 继续写就会覆盖 A 的 possibly 记录，随后 A 部分写后刷新即可重放。
//! 唯一可靠的排他点是**宿主**（单进程 SQLite）。本表按 `(session_id, anchor)`
//! 至多一条未结算记录：
//!
//! - **认领**：`INSERT ... WHERE NOT EXISTS(state='inflight')` 的单条语句 CAS——
//!   并发两个请求只有一个插入成功；
//! - **结算**：`UPDATE ... WHERE attempt_id=?`，只有持同一 attempt 的请求能收敛；
//! - **进程重启**：`inflight` 行仍在 → 视为未结算，调用方必须保守（不得当作已结算
//!   放行重放）；由 GET 报 `submissionPending` 让前端保持锁定。
//!
//! 未知/读错一律返回 `Err`，调用方保守拒绝，不放行。

use rusqlite::{params, Connection, OptionalExtension};

/// 认领结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptClaim {
    /// 认领成功（本 attempt 独占该问卷实例的投递权）。
    Claimed,
    /// 已有未结算 attempt → 拒绝（他人持有）。
    Busy { owner: String },
}

/// 该问卷实例当前的未结算 attempt（None = 空闲 / 无记录）。读失败 → Err（保守）。
pub fn inflight_attempt(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT attempt_id FROM question_submit_attempts
         WHERE session_id=?1 AND anchor=?2 AND state='inflight'",
        params![session_id, anchor],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| format!("QUESTION_ATTEMPT_READ_FAIL: 读取投递认领失败: {e}"))
}

/// 原子认领：单条 `INSERT ... WHERE NOT EXISTS`，并发只有一个成功。
pub fn claim_attempt(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
    attempt_id: &str,
    ts: i64,
) -> Result<AttemptClaim, String> {
    let inserted = conn
        .execute(
            "INSERT INTO question_submit_attempts (session_id, anchor, attempt_id, state, ts)
             SELECT ?1, ?2, ?3, 'inflight', ?4
             WHERE NOT EXISTS (
                 SELECT 1 FROM question_submit_attempts
                 WHERE session_id=?1 AND anchor=?2 AND state='inflight'
             )
             ON CONFLICT(session_id, anchor) DO UPDATE SET
                 attempt_id=excluded.attempt_id, state='inflight', ts=excluded.ts
             WHERE question_submit_attempts.state='settled'",
            params![session_id, anchor, attempt_id, ts],
        )
        .map_err(|e| format!("QUESTION_ATTEMPT_CLAIM_FAIL: 投递认领失败: {e}"))?;
    if inserted > 0 {
        return Ok(AttemptClaim::Claimed);
    }
    let owner = inflight_attempt(conn, session_id, anchor)?
        .ok_or_else(|| "QUESTION_ATTEMPT_UNKNOWN: 认领未成功且读不到持有者".to_string())?;
    Ok(AttemptClaim::Busy { owner })
}

/// 结算：只有同一 attempt_id 能收敛（他人 attempt 不得清我方记录）。
/// 返回 true = 本次确实结算；false = 非持有者（no-op）。
pub fn settle_attempt(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
    attempt_id: &str,
    ts: i64,
) -> Result<bool, String> {
    let updated = conn
        .execute(
            "UPDATE question_submit_attempts SET state='settled', ts=?4
             WHERE session_id=?1 AND anchor=?2 AND attempt_id=?3 AND state='inflight'",
            params![session_id, anchor, attempt_id, ts],
        )
        .map_err(|e| format!("QUESTION_ATTEMPT_SETTLE_FAIL: 投递结算失败: {e}"))?;
    Ok(updated > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn);
        conn
    }

    /// 并发语义：A 认领后 B 必须 Busy（不得覆盖），且只有 A 能结算。
    #[test]
    fn claim_is_exclusive_and_only_owner_settles() {
        let conn = db();
        assert_eq!(
            claim_attempt(&conn, "s1", "a1", "A", 1).unwrap(),
            AttemptClaim::Claimed
        );
        assert_eq!(
            claim_attempt(&conn, "s1", "a1", "B", 2).unwrap(),
            AttemptClaim::Busy { owner: "A".into() }
        );
        // B 不能结算 A 的认领。
        assert!(!settle_attempt(&conn, "s1", "a1", "B", 3).unwrap());
        assert_eq!(
            inflight_attempt(&conn, "s1", "a1").unwrap().as_deref(),
            Some("A")
        );
        // 只有 A 能结算；结算后新 attempt 可认领（同一行 upsert）。
        assert!(settle_attempt(&conn, "s1", "a1", "A", 4).unwrap());
        assert_eq!(inflight_attempt(&conn, "s1", "a1").unwrap(), None);
        assert_eq!(
            claim_attempt(&conn, "s1", "a1", "C", 5).unwrap(),
            AttemptClaim::Claimed
        );
    }

    /// 进程重启等价：未结算行跨连接仍可见（不得当作空闲放行）。
    #[test]
    fn inflight_survives_reopen_and_blocks_replay() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("db.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            crate::database::schema::init(&conn);
            claim_attempt(&conn, "s1", "a1", "A", 1).unwrap();
        }
        let conn = Connection::open(&path).unwrap();
        assert_eq!(
            inflight_attempt(&conn, "s1", "a1").unwrap().as_deref(),
            Some("A"),
            "重启后未结算认领必须仍可见（刷新不得重放）"
        );
        assert_eq!(
            claim_attempt(&conn, "s1", "a1", "B", 2).unwrap(),
            AttemptClaim::Busy { owner: "A".into() }
        );
    }

    /// 不同实例锚互不影响（同内容新卷可继续提交）。
    #[test]
    fn anchors_are_independent() {
        let conn = db();
        claim_attempt(&conn, "s1", "a1", "A", 1).unwrap();
        assert_eq!(
            claim_attempt(&conn, "s1", "a2", "B", 2).unwrap(),
            AttemptClaim::Claimed
        );
    }
}
