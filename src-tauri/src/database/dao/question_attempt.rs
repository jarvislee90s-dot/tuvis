//! **问答批量提交的宿主侧原子 attempt 所有权**（P1：跨标签/跨刷新防重放）。
//!
//! localStorage 的「先读后写」在浏览器里不是原子的，且不同设备/旧客户端不共享它；
//! 唯一可靠的排他点是**宿主**（单进程 SQLite）。本表按 `(session_id, anchor)`
//! 至多一条记录，**三态**：
//!
//! | state | 语义 | 是否阻止新 attempt |
//! |---|---|---|
//! | `inflight` | 已认领、结果未定（含进程崩溃遗留） | **是**（永不自动过期） |
//! | `possibly` | 可能已写入（部分写/未知）——**必须人工或同实例终态证据才能解除** | **是** |
//! | `verified` | 宿主确认已提交（问卷终态） | 否（新卷/新锚才可再提） |
//! | `definite_unsent` | 宿主确证零写 | 否（可安全重试） |
//!
//! 只有 **`verified` / `definite_unsent`** 允许新 attempt 认领；`inflight` 与
//! `possibly` 都持久阻断——包括进程重启、其他设备、旧客户端（它们都经同一宿主）。
//! **不设 TTL**：时间流逝不是证据。
//!
//! **解除唯一路径**（`resolve_attempt`）：
//! 1. **同实例终态证据**：客户端重扫发现该问卷实例已不在待答（已提交）→ 结算
//!    `verified`；
//! 2. **人工核对确认**：用户在终端确认后显式调用带 `confirmed=true` 的恢复入口
//!    （明确零写场景）→ `definite_unsent`；或确认已提交 → `verified`。
//!
//! 两者都必须命中**同一 (session, anchor) 且 attempt_id 相同**，客户端不能通过
//! 「我没写过」自证解除；不确定时一律保持阻断。

use rusqlite::{params, Connection, OptionalExtension};

/// attempt 状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptState {
    /// 已认领、结果未定（含崩溃遗留）。
    Inflight,
    /// 可能已写入（部分写/未知），必须证据解除。
    Possibly,
    /// 宿主确认已提交。
    Verified,
    /// 宿主确证零写。
    DefiniteUnsent,
}

impl AttemptState {
    fn as_str(self) -> &'static str {
        match self {
            AttemptState::Inflight => "inflight",
            AttemptState::Possibly => "possibly",
            AttemptState::Verified => "verified",
            AttemptState::DefiniteUnsent => "definite_unsent",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "inflight" => Some(AttemptState::Inflight),
            "possibly" => Some(AttemptState::Possibly),
            "verified" => Some(AttemptState::Verified),
            "definite_unsent" => Some(AttemptState::DefiniteUnsent),
            // 旧版本写下的 'settled' 无法证明是零写还是已写 → 保守按 possibly。
            "settled" => Some(AttemptState::Possibly),
            _ => None,
        }
    }

    /// 是否阻止新的 attempt 认领（只有两种「已确证」的终态放行）。
    pub fn blocks_new_attempt(self) -> bool {
        matches!(self, AttemptState::Inflight | AttemptState::Possibly)
    }
}

/// 该问卷实例当前的认领记录 `(attempt_id, state)`。无记录 → None。读失败 → Err。
pub fn attempt_state(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
) -> Result<Option<(String, AttemptState)>, String> {
    conn.query_row(
        "SELECT attempt_id, state FROM question_submit_attempts
         WHERE session_id=?1 AND anchor=?2",
        params![session_id, anchor],
        |row| {
            let id: String = row.get(0)?;
            let state: String = row.get(1)?;
            Ok((id, AttemptState::parse(&state)))
        },
    )
    .optional()
    .map_err(|e| format!("QUESTION_ATTEMPT_READ_FAIL: 读取投递认领失败: {e}"))
    .and_then(|row| {
        row.map(|(id, state)| {
            state
                .map(|state| (id, state))
                .ok_or_else(|| "QUESTION_ATTEMPT_UNKNOWN: 未认领状态无法识别，保守阻止".into())
        })
        .transpose()
    })
}

/// 该问卷实例当前阻断性的 attempt（inflight/possibly）的持有者。
pub fn blocking_attempt(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
) -> Result<Option<String>, String> {
    Ok(attempt_state(conn, session_id, anchor)?
        .filter(|(_, state)| state.blocks_new_attempt())
        .map(|(id, _)| id))
}

/// 认领结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptClaim {
    /// 认领成功（本 attempt 独占该问卷实例的投递权）。
    Claimed,
    /// 已有阻断态记录（inflight/possibly）→ 拒绝。
    Busy { owner: String, state: AttemptState },
}

/// 原子认领：单条 upsert。仅当**无记录**或**已有确证终态**（verified/definite_unsent）
/// 时才写入 inflight；inflight/possibly 一律不改写（他人不得覆盖）。
pub fn claim_attempt(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
    attempt_id: &str,
    ts: i64,
) -> Result<AttemptClaim, String> {
    // 单条 upsert 即 CAS：无行 → 插入；有行且为确证终态 → 覆盖为 inflight；
    // 有行且为 inflight/possibly → WHERE 不成立，**不写**（changes=0）。
    let inserted = conn
        .execute(
            "INSERT INTO question_submit_attempts (session_id, anchor, attempt_id, state, ts)
             VALUES (?1, ?2, ?3, 'inflight', ?4)
             ON CONFLICT(session_id, anchor) DO UPDATE SET
                 attempt_id=excluded.attempt_id, state='inflight', ts=excluded.ts
             WHERE question_submit_attempts.state IN ('verified','definite_unsent')",
            params![session_id, anchor, attempt_id, ts],
        )
        .map_err(|e| format!("QUESTION_ATTEMPT_CLAIM_FAIL: 投递认领失败: {e}"))?;
    if inserted > 0 {
        return Ok(AttemptClaim::Claimed);
    }
    let (owner, state) = attempt_state(conn, session_id, anchor)?
        .ok_or_else(|| "QUESTION_ATTEMPT_UNKNOWN: 认领未成功且读不到持有者".to_string())?;
    Ok(AttemptClaim::Busy { owner, state })
}

/// 结算：只有**同一 attempt_id** 且仍为 inflight 的行能推进。
///
/// - `Verified` / `DefiniteUnsent`：确证终态 → 解除阻断；
/// - `Possibly`：未知 → 写入 possibly（继续阻断，需证据解除）。
pub fn settle_attempt(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
    attempt_id: &str,
    state: AttemptState,
    ts: i64,
) -> Result<bool, String> {
    debug_assert!(state != AttemptState::Inflight);
    let updated = conn
        .execute(
            "UPDATE question_submit_attempts SET state=?5, ts=?4
             WHERE session_id=?1 AND anchor=?2 AND attempt_id=?3 AND state='inflight'",
            params![session_id, anchor, attempt_id, ts, state.as_str()],
        )
        .map_err(|e| format!("QUESTION_ATTEMPT_SETTLE_FAIL: 投递结算失败: {e}"))?;
    Ok(updated > 0)
}

/// **证据式解除**（唯一允许跳过 owner 结算的路径，专供恢复入口）：
/// 必须同时命中同一 (session, anchor) 与**原 attempt_id**，且提供明确证据：
/// - `submitted = true`：已确认问卷已提交 → `verified`；
/// - `confirmed_zero_write = true`：人工核对确认零写 → `definite_unsent`。
/// 两者都为 false（客户端「应该没事」自证）→ 拒绝。
pub fn resolve_attempt(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
    attempt_id: &str,
    submitted: bool,
    confirmed_zero_write: bool,
    ts: i64,
) -> Result<AttemptState, String> {
    let state = if submitted {
        AttemptState::Verified
    } else if confirmed_zero_write {
        AttemptState::DefiniteUnsent
    } else {
        return Err(
            "QUESTION_ATTEMPT_UNKNOWN: 未提供可核验的结算证据，保持阻断（不自动解除）".into(),
        );
    };
    let updated = conn
        .execute(
            "UPDATE question_submit_attempts SET state=?4, ts=?5
             WHERE session_id=?1 AND anchor=?2 AND attempt_id=?3
               AND state IN ('inflight','possibly')",
            params![session_id, anchor, attempt_id, state.as_str(), ts],
        )
        .map_err(|e| format!("QUESTION_ATTEMPT_SETTLE_FAIL: 恢复结算失败: {e}"))?;
    if updated == 0 {
        return Err(
            "QUESTION_ATTEMPT_UNKNOWN: 无匹配的未结算认领（attempt 不属本实例），保持阻断".into(),
        );
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn);
        conn
    }

    #[test]
    fn claim_is_exclusive_and_only_owner_settles() {
        let conn = db();
        assert_eq!(
            claim_attempt(&conn, "s1", "a1", "A", 1).unwrap(),
            AttemptClaim::Claimed
        );
        assert!(matches!(
            claim_attempt(&conn, "s1", "a1", "B", 2).unwrap(),
            AttemptClaim::Busy {
                state: AttemptState::Inflight,
                ..
            }
        ));
        assert!(!settle_attempt(&conn, "s1", "a1", "B", AttemptState::Verified, 3).unwrap());
        assert!(settle_attempt(&conn, "s1", "a1", "A", AttemptState::Verified, 4).unwrap());
        assert!(blocking_attempt(&conn, "s1", "a1").unwrap().is_none());
        assert_eq!(
            claim_attempt(&conn, "s1", "a1", "C", 5).unwrap(),
            AttemptClaim::Claimed
        );
    }

    /// **P1 核心**：A 部分写 → possibly 必须**阻止**新 attempt（含跨重启、旧客户端），
    /// 不得被新 attempt 覆盖。
    #[test]
    fn possibly_blocks_new_attempt_until_evidence() {
        let conn = db();
        claim_attempt(&conn, "s1", "a1", "A", 1).unwrap();
        settle_attempt(&conn, "s1", "a1", "A", AttemptState::Possibly, 2).unwrap();
        assert!(matches!(
            claim_attempt(&conn, "s1", "a1", "B", 3).unwrap(),
            AttemptClaim::Busy {
                state: AttemptState::Possibly,
                ..
            }
        ));
        // 无证据的恢复被拒（客户端自证不算）。
        assert!(resolve_attempt(&conn, "s1", "a1", "A", false, false, 4).is_err());
        assert!(blocking_attempt(&conn, "s1", "a1").unwrap().is_some());
        // 同实例终态证据 → verified → 放行。
        assert_eq!(
            resolve_attempt(&conn, "s1", "a1", "A", true, false, 5).unwrap(),
            AttemptState::Verified
        );
        assert_eq!(
            claim_attempt(&conn, "s1", "a1", "C", 6).unwrap(),
            AttemptClaim::Claimed
        );
    }

    /// 人工确认零写（带明确 confirmed 标志）→ definite_unsent → 可重试。
    #[test]
    fn manual_confirmed_zero_write_releases() {
        let conn = db();
        claim_attempt(&conn, "s1", "a1", "A", 1).unwrap();
        settle_attempt(&conn, "s1", "a1", "A", AttemptState::Possibly, 2).unwrap();
        assert_eq!(
            resolve_attempt(&conn, "s1", "a1", "A", false, true, 3).unwrap(),
            AttemptState::DefiniteUnsent
        );
        assert_eq!(
            claim_attempt(&conn, "s1", "a1", "B", 4).unwrap(),
            AttemptClaim::Claimed
        );
    }

    /// 恢复必须命中**原 attempt_id**——别的 attempt 不能借证据清场。
    #[test]
    fn resolve_requires_matching_attempt_id() {
        let conn = db();
        claim_attempt(&conn, "s1", "a1", "A", 1).unwrap();
        settle_attempt(&conn, "s1", "a1", "A", AttemptState::Possibly, 2).unwrap();
        assert!(resolve_attempt(&conn, "s1", "a1", "B", true, false, 3).is_err());
        assert!(blocking_attempt(&conn, "s1", "a1").unwrap().is_some());
    }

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
            blocking_attempt(&conn, "s1", "a1").unwrap().as_deref(),
            Some("A"),
            "重启后未结算认领必须仍阻断（刷新不得重放）"
        );
        assert!(matches!(
            claim_attempt(&conn, "s1", "a1", "B", 2).unwrap(),
            AttemptClaim::Busy { .. }
        ));
    }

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
