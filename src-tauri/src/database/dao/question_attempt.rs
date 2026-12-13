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
//! | `native_closed` | **原生成功终态收口**：同会话同原生 `tool_use.id` 的精确成功
//!   `tool_result` 已在原始转写里配对（见 `settle_attempt_native_closed`） | 否（同锚仍不可再提，新卷/新锚可认领） |
//!
//! `superseded` 表示宿主中断后已换卷，旧结果未知，禁止原卷重发。与 `native_closed` 一样只放行新卷。
//! `inflight` 与 `possibly` 都持久阻断——包括进程重启、其他设备、旧客户端（它们都经
//! 同一宿主）。**不设 TTL**：时间流逝不是证据。`native_closed` 不是 `verified`：
//! 它只证明**原生问卷调用已完成**，不代表网页答案送达成功，也不写任何答案副本；
//! 同锚保持不可认领（原客户端仍不得复投），新卷（新锚）才可继续。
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
    /// 原生成功终态收口（同会话同原生 tool_use.id 的精确成功 tool_result 已配对）。
    /// **不等于 `verified`**：只证明原生问卷调用完成，不证明网页答案送达。
    NativeClosed,
    /// 宿主中断后已换卷，旧投递结果仍未知，不可重投。
    Superseded,
}

impl AttemptState {
    fn as_str(self) -> &'static str {
        match self {
            AttemptState::Inflight => "inflight",
            AttemptState::Possibly => "possibly",
            AttemptState::Verified => "verified",
            AttemptState::DefiniteUnsent => "definite_unsent",
            AttemptState::NativeClosed => "native_closed",
            AttemptState::Superseded => "superseded",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "inflight" => Some(AttemptState::Inflight),
            "possibly" => Some(AttemptState::Possibly),
            "verified" => Some(AttemptState::Verified),
            "definite_unsent" => Some(AttemptState::DefiniteUnsent),
            "native_closed" => Some(AttemptState::NativeClosed),
            "superseded" => Some(AttemptState::Superseded),
            // 旧版本写下的 'settled' 无法证明是零写还是已写 → 保守按 possibly。
            "settled" => Some(AttemptState::Possibly),
            _ => None,
        }
    }

    /// 是否阻止新的 attempt 认领（只有「已确证」的终态放行）。
    pub fn blocks_new_attempt(self) -> bool {
        matches!(self, AttemptState::Inflight | AttemptState::Possibly)
    }
}

/// 已在会话互斥锁内证明整个旧问卷序列均已结束。时间只用于排除边界之后的提交，
/// 不用于推断具体答案或成功。保留原时间和 owner，同锚永久不可重新认领。
#[cfg(target_os = "macos")]
pub(crate) fn retire_interrupted_attempt(
    conn: &Connection,
    sid: &str,
    anchor: &str,
    owner: &str,
    legacy_cutoff: Option<i64>,
) -> Result<bool, String> {
    conn.execute(
        "UPDATE question_submit_attempts SET state='superseded'
        WHERE session_id=?1 AND anchor=?2 AND attempt_id=?3 AND (?4 IS NULL OR (ts>0 AND ts<?4))
        AND state IN ('possibly','inflight','settled')",
        params![sid, anchor, owner, legacy_cutoff],
    )
    .map(|n| n == 1)
    .map_err(|e| format!("QUESTION_ATTEMPT_SETTLE_FAIL: 问卷换代核对失败: {e}"))
}

/// **原生成功终态收口**：把**旧认领行**（按 `(session, anchor, attempt_id)` 精确
/// 命中）推进为 `native_closed`。
///
/// 证据纪律（调用方职责，DAO 只做 CAS）：
/// 1. 调用方必须先用**同会话**原生转写里有界尾窗严格配对出「成功 tool_result」的
///    AskUserQuestion 调用，**并重算出与旧行完全一致的 anchor**（tool/sid/原生
///    `tool_use.id`/题面四项全等）——题面相同但原生 id 不同、或只有时间相近，都
///    不算证据；
/// 2. 只允许 `inflight` / `possibly`（以及老库 `settled`）推进；已是
///    `verified` / `definite_unsent` / `native_closed` 的行**不覆盖**（`Ok(false)`）。
///
/// 返回 `Ok(true)` = 本次真正收口。**同锚仍不可再认领**（`claim_attempt` 只对
/// `definite_unsent` 放行同锚覆盖），旧客户端不会因收口而复投。
pub fn settle_attempt_native_closed(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
    attempt_id: &str,
    ts: i64,
) -> Result<bool, String> {
    let updated = conn
        .execute(
            "UPDATE question_submit_attempts SET state='native_closed', ts=?4
             WHERE session_id=?1 AND anchor=?2 AND attempt_id=?3
               AND state IN ('inflight','possibly','settled')",
            params![session_id, anchor, attempt_id, ts],
        )
        .map_err(|e| format!("QUESTION_ATTEMPT_SETTLE_FAIL: 原生终态收口失败: {e}"))?;
    Ok(updated > 0)
}

/// 按 `(session, anchor)` 读出完整行 `(attempt_id, state)`（原生收口比对用）。
/// 与 [`attempt_state`] 同一读取口径（单点实现，避免两套解析漂移）。
pub fn attempt_row(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
) -> Result<Option<(String, AttemptState)>, String> {
    attempt_state(conn, session_id, anchor)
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

/// **会话级**阻断查询：同一会话任意锚上存在 inflight/possibly 即返回
/// `(anchor, attempt_id)`。旧 /answer 无锚点语义，必须按会话排除，防止换锚绕开。
pub fn session_blocking_attempt(
    conn: &Connection,
    session_id: &str,
) -> Result<Option<(String, String)>, String> {
    conn.query_row(
        // **含旧版 'settled'**（无法证明是零写还是已写 → 保守按可能已写阻断）。
        "SELECT anchor, attempt_id FROM question_submit_attempts
         WHERE session_id=?1 AND state IN ('inflight','possibly','settled')
         ORDER BY ts DESC LIMIT 1",
        params![session_id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )
    .optional()
    .map_err(|e| format!("QUESTION_ATTEMPT_READ_FAIL: 读取投递认领失败: {e}"))
}

/// **会话级**阻断行的完整清单 `(anchor, attempt_id)`（原生终态收口用：逐行重算
/// 原生锚并精确比对，命中才收口；不含已确证终态行）。
pub fn session_blocking_attempts(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<(String, String)>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT anchor, attempt_id FROM question_submit_attempts
             WHERE session_id=?1 AND state IN ('inflight','possibly','settled')
             ORDER BY ts DESC",
        )
        .map_err(|e| format!("QUESTION_ATTEMPT_READ_FAIL: 读取投递认领失败: {e}"))?;
    let rows = stmt
        .query_map(params![session_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| format!("QUESTION_ATTEMPT_READ_FAIL: 读取投递认领失败: {e}"))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| format!("QUESTION_ATTEMPT_READ_FAIL: 读取投递认领失败: {e}"))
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

/// **当前锚能否再次认领**（1B fix4 · 任务 2 只读事实）：与 [`claim_attempt`] 的
/// 契约**逐条对齐**，但不写库、不领锁。
///
/// - `Claimable`：本锚无行，或本锚为 `definite_unsent`，且**同会话没有其它锚的
///   阻断行**（会话级排他）→ 下一次 `claim_attempt` 会成功；
/// - `Blocked`：同会话存在 inflight/possibly/settled（本锚或其它锚）；
/// - `AnchorSettled`：本锚已是 `verified` / `native_closed` → 同锚**不得再认领**；
/// - `Unknown`：读失败或状态不可识别（调用方不得据此放行）。
///
/// **不得**从 `submissionPending == null` 推导 `Claimable`——那只是「没查到阻断」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptClaimability {
    Claimable,
    Blocked,
    AnchorSettled,
    Unknown,
}

impl AttemptClaimability {
    pub fn as_str(self) -> &'static str {
        match self {
            AttemptClaimability::Claimable => "claimable",
            AttemptClaimability::Blocked => "blocked",
            AttemptClaimability::AnchorSettled => "anchor_settled",
            AttemptClaimability::Unknown => "unknown",
        }
    }
}

/// 只读评估「当前锚能否再次认领」。判据与 [`claim_attempt`] 同源：
/// 会话级阻断优先（其它锚也会让认领失败），其次看本锚终态，最后才是可认领。
pub fn attempt_claimability(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
) -> AttemptClaimability {
    // 1) 会话级阻断（含本锚）：认领必定 Busy。
    match session_blocking_attempt(conn, session_id) {
        Ok(Some(_)) => return AttemptClaimability::Blocked,
        Ok(None) => {}
        Err(_) => return AttemptClaimability::Unknown,
    }
    // 2) 本锚终态：verified / native_closed 不得再认领（claim_attempt 也不会覆盖）。
    match attempt_state(conn, session_id, anchor) {
        Ok(Some((
            _,
            AttemptState::Verified | AttemptState::NativeClosed | AttemptState::Superseded,
        ))) => AttemptClaimability::AnchorSettled,
        Ok(Some((_, AttemptState::DefiniteUnsent))) | Ok(None) => AttemptClaimability::Claimable,
        // 理论上已被 1) 覆盖；仍保守按阻断处理。
        Ok(Some((_, AttemptState::Inflight))) | Ok(Some((_, AttemptState::Possibly))) => {
            AttemptClaimability::Blocked
        }
        Err(_) => AttemptClaimability::Unknown,
    }
}

/// 认领结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptClaim {
    /// 认领成功（本 attempt 独占该问卷实例的投递权）。
    Claimed,
    /// 已有阻断态记录（inflight/possibly）→ 拒绝。
    Busy { owner: String, state: AttemptState },
}

/// 原子认领：单条 upsert。仅当**无记录**或**宿主确证零写**
/// （`definite_unsent`）时才写入 inflight。
///
/// - `inflight` / `possibly`：在途或可能已写 → 拒绝（不得覆盖）；
/// - `verified`：原实例已确认提交 → **同锚不得重试**（终结但不再认领）；
/// - 新问卷实例产生新锚 → 无记录 → 可正常认领。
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
             SELECT ?1, ?2, ?3, 'inflight', ?4
             WHERE NOT EXISTS (
                 SELECT 1 FROM question_submit_attempts AS o
                 WHERE o.session_id=?1
                   AND o.state IN ('inflight','possibly','settled')
             )
             ON CONFLICT(session_id, anchor) DO UPDATE SET
                 attempt_id=excluded.attempt_id, state='inflight', ts=excluded.ts
             WHERE question_submit_attempts.state='definite_unsent'
               AND NOT EXISTS (
                   SELECT 1 FROM question_submit_attempts AS o
                   WHERE o.session_id=?1
                     AND o.state IN ('inflight','possibly','settled')
                     AND NOT (o.session_id=?1 AND o.anchor=?2)
               )",
            params![session_id, anchor, attempt_id, ts],
        )
        .map_err(|e| format!("QUESTION_ATTEMPT_CLAIM_FAIL: 投递认领失败: {e}"))?;
    if inserted > 0 {
        return Ok(AttemptClaim::Claimed);
    }
    // 本锚无行但插入被拒 → 是**同会话其它锚**的阻断行（会话级排他）。
    if let Some((other_anchor, owner)) = session_blocking_attempt(conn, session_id)? {
        let state = attempt_state(conn, session_id, &other_anchor)?
            .map(|(_, state)| state)
            .unwrap_or(AttemptState::Inflight);
        return Ok(AttemptClaim::Busy { owner, state });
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

/// **宿主证据式解除**——**仅测试用**：生产端点已改为只读查询，不再修改状态
///（无可信证据证明原按键未生效）。保留本函数只为验证「resolve 后在途结算 CAS
/// 必须失败」这条交错不变量。
///
/// 只有调用方（服务端自己）用**同实例重扫**证实「该问卷实例已不再待答」时，
/// 才把 inflight/possibly 收敛为 `verified`。客户端无从证明自己写过还是没写过，
/// 因此**不存在**「客户端说零写就放行」的路径；无法证明时保持阻断。
#[cfg(test)]
pub fn resolve_attempt_submitted(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
    attempt_id: &str,
    ts: i64,
) -> Result<AttemptState, String> {
    let updated = conn
        .execute(
            "UPDATE question_submit_attempts SET state='verified', ts=?4
             WHERE session_id=?1 AND anchor=?2 AND attempt_id=?3
               AND state IN ('inflight','possibly')",
            params![session_id, anchor, attempt_id, ts],
        )
        .map_err(|e| format!("QUESTION_ATTEMPT_SETTLE_FAIL: 恢复结算失败: {e}"))?;
    if updated == 0 {
        // CAS 失败：状态已被他人推进（或 attempt 不匹配）——不覆盖，读回真实状态。
        return Err(
            "QUESTION_ATTEMPT_UNKNOWN: 恢复未命中在途/可能态（attempt 不属本实例或已结算），保持现状"
                .into(),
        );
    }
    Ok(AttemptState::Verified)
}

/// 按**原 attempt** 只读查询权威结算状态（供丢失回执的客户端安全恢复）：
/// 返回 None = 该实例无记录；Some(state) = 宿主记录的状态。
/// **只读**：不结算、不放行；客户端只能据此决定「可安全重试（definite_unsent）
/// 还是必须继续等待/人工核对」。
pub fn attempt_state_by_id(
    conn: &Connection,
    session_id: &str,
    anchor: &str,
    attempt_id: &str,
) -> Result<Option<AttemptState>, String> {
    conn.query_row(
        "SELECT state FROM question_submit_attempts
         WHERE session_id=?1 AND anchor=?2 AND attempt_id=?3",
        params![session_id, anchor, attempt_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| format!("QUESTION_ATTEMPT_READ_FAIL: 读取投递认领失败: {e}"))
    .and_then(|raw| match raw {
        None => Ok(None),
        Some(raw) => AttemptState::parse(&raw)
            .map(Some)
            .ok_or_else(|| "QUESTION_ATTEMPT_UNKNOWN: 未认领状态无法识别，保守阻止".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn
    }

    /// **1B fix4 · 任务 2**：`attempt_claimability` 四态与 `claim_attempt` 契约一致。
    #[test]
    fn attempt_claimability_matches_claim_contract() {
        let conn = db();
        // 1) 无行 → 可认领。
        assert_eq!(
            attempt_claimability(&conn, "s", "a1"),
            AttemptClaimability::Claimable
        );
        // 2) 本锚 inflight → 阻断。
        claim_attempt(&conn, "s", "a1", "A", 1).unwrap();
        assert_eq!(
            attempt_claimability(&conn, "s", "a1"),
            AttemptClaimability::Blocked
        );
        // 3) 同锚 verified → anchor_settled（不得再认领）。
        resolve_attempt_submitted(&conn, "s", "a1", "A", 2).unwrap();
        assert_eq!(
            attempt_claimability(&conn, "s", "a1"),
            AttemptClaimability::AnchorSettled
        );
        // 4) 本锚 definite_unsent → 可认领。
        let conn2 = db();
        claim_attempt(&conn2, "s", "a1", "A", 1).unwrap();
        settle_attempt(&conn2, "s", "a1", "A", AttemptState::DefiniteUnsent, 2).unwrap();
        assert_eq!(
            attempt_claimability(&conn2, "s", "a1"),
            AttemptClaimability::Claimable
        );
        // 5) 其它锚阻断 → 本锚也不可认领（会话级排他）。
        let conn3 = db();
        claim_attempt(&conn3, "s", "other", "O", 1).unwrap();
        assert_eq!(
            attempt_claimability(&conn3, "s", "a1"),
            AttemptClaimability::Blocked
        );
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
        // **verified = 终结但同锚不重试**：仍拒绝新认领。
        assert!(matches!(
            claim_attempt(&conn, "s1", "a1", "C", 5).unwrap(),
            AttemptClaim::Busy {
                state: AttemptState::Verified,
                ..
            }
        ));
        // 宿主确证零写才允许同锚重试。
        let conn2 = db();
        claim_attempt(&conn2, "s1", "a1", "A", 1).unwrap();
        settle_attempt(&conn2, "s1", "a1", "A", AttemptState::DefiniteUnsent, 2).unwrap();
        assert_eq!(
            claim_attempt(&conn2, "s1", "a1", "C", 3).unwrap(),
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
        // 宿主同实例终态证据 → verified → 放行。
        assert!(blocking_attempt(&conn, "s1", "a1").unwrap().is_some());
        assert_eq!(
            resolve_attempt_submitted(&conn, "s1", "a1", "A", 5).unwrap(),
            AttemptState::Verified
        );
        // verified 终结原锚但不允许重试。
        assert!(matches!(
            claim_attempt(&conn, "s1", "a1", "C", 6).unwrap(),
            AttemptClaim::Busy { .. }
        ));
    }

    /// 客户端布尔声明**不能**解除：DAO 层根本没有该入口；无宿主证据时阻断保持。
    #[test]
    fn client_declared_resolution_is_impossible_and_block_persists() {
        let conn = db();
        claim_attempt(&conn, "s1", "a1", "A", 1).unwrap();
        settle_attempt(&conn, "s1", "a1", "A", AttemptState::Possibly, 2).unwrap();
        // 只有宿主证据入口存在；且不存在的 attempt 也拒绝。
        assert!(resolve_attempt_submitted(&conn, "s1", "a1", "B", 3).is_err());
        assert!(blocking_attempt(&conn, "s1", "a1").unwrap().is_some());
        // 只读查询按原 attempt 返回权威状态（不结算）。
        assert_eq!(
            attempt_state_by_id(&conn, "s1", "a1", "A").unwrap(),
            Some(AttemptState::Possibly)
        );
        assert_eq!(attempt_state_by_id(&conn, "s1", "a1", "B").unwrap(), None);
        assert!(blocking_attempt(&conn, "s1", "a1").unwrap().is_some());
    }

    /// 在途写持续期间，resolve 命中会把 inflight 推进为 verified；随后正在执行
    /// 的写结算 CAS 必须失败（不覆盖已收敛状态）——调用方据此告警而非重放。
    #[test]
    fn late_settlement_after_resolve_loses_cas() {
        let conn = db();
        claim_attempt(&conn, "s1", "a1", "A", 1).unwrap();
        resolve_attempt_submitted(&conn, "s1", "a1", "A", 2).unwrap();
        // 正在执行的写回来结算（仍持 attempt A）→ CAS 失败。
        assert!(!settle_attempt(&conn, "s1", "a1", "A", AttemptState::Possibly, 3).unwrap());
        assert_eq!(
            attempt_state_by_id(&conn, "s1", "a1", "A").unwrap(),
            Some(AttemptState::Verified)
        );
    }

    /// 恢复必须命中**原 attempt_id**——别的 attempt 不能清场。
    #[test]
    fn resolve_requires_matching_attempt_id() {
        let conn = db();
        claim_attempt(&conn, "s1", "a1", "A", 1).unwrap();
        settle_attempt(&conn, "s1", "a1", "A", AttemptState::Possibly, 2).unwrap();
        assert!(resolve_attempt_submitted(&conn, "s1", "a1", "B", 3).is_err());
        assert!(blocking_attempt(&conn, "s1", "a1").unwrap().is_some());
    }

    #[test]
    fn inflight_survives_reopen_and_blocks_replay() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("db.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            crate::database::schema::init(&conn).unwrap();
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

    /// **会话级阻断**：不同锚也不得绕开在途/可能态（旧 /answer 无锚点语义）。
    #[test]
    fn session_blocking_spans_anchors() {
        let conn = db();
        claim_attempt(&conn, "s1", "a1", "A", 1).unwrap();
        assert!(matches!(
            claim_attempt(&conn, "s1", "a2", "B", 2).unwrap(),
            AttemptClaim::Busy { .. }
        ));
        // 结算为零写后才允许（同一会话）新锚认领。
        settle_attempt(&conn, "s1", "a1", "A", AttemptState::DefiniteUnsent, 3).unwrap();
        assert_eq!(
            claim_attempt(&conn, "s1", "a2", "B", 4).unwrap(),
            AttemptClaim::Claimed
        );
        // 不同会话互不影响。
        assert_eq!(
            claim_attempt(&conn, "s2", "a1", "C", 5).unwrap(),
            AttemptClaim::Claimed
        );
        assert!(session_blocking_attempt(&conn, "s1").unwrap().is_some());
        assert!(session_blocking_attempt(&conn, "s3").unwrap().is_none());
    }

    /// **目标 2 · 旧 A 只有精确原生成功终态才能放行新锚 B**：同会话旧 A（possibly）
    /// 阻断新锚；错 attempt_id / 错锚 / 无记录都不是收口证据；精确命中只推进为
    /// `native_closed`（**不得**冒充网页 `verified`）。收口后新锚 B 可领取，但
    /// **旧锚 A 仍不可重新领取**（同锚不得复投）。
    #[test]
    fn native_closed_settlement_releases_new_anchor_but_never_old_anchor() {
        let conn = db();
        claim_attempt(&conn, "s1", "a1", "A", 1).unwrap();
        settle_attempt(&conn, "s1", "a1", "A", AttemptState::Possibly, 2).unwrap();
        // 旧 A 未结算：同会话新锚 B 被会话级阻断。
        assert!(matches!(
            claim_attempt(&conn, "s1", "a2", "B", 3).unwrap(),
            AttemptClaim::Busy { .. }
        ));
        // 错 attempt_id / 错锚 / 无记录 → 都不收口。
        assert!(!settle_attempt_native_closed(&conn, "s1", "a1", "B", 4).unwrap());
        assert!(!settle_attempt_native_closed(&conn, "s1", "a2", "A", 5).unwrap());
        assert!(!settle_attempt_native_closed(&conn, "s1", "missing", "A", 6).unwrap());
        assert_eq!(
            attempt_row(&conn, "s1", "a1").unwrap(),
            Some(("A".to_string(), AttemptState::Possibly)),
            "无精确证据时旧行必须保持阻断态"
        );
        // 精确命中 → native_closed，且不是 verified。
        assert!(settle_attempt_native_closed(&conn, "s1", "a1", "A", 7).unwrap());
        assert_eq!(
            attempt_row(&conn, "s1", "a1").unwrap(),
            Some(("A".to_string(), AttemptState::NativeClosed)),
            "原生终态只证明问卷调用结束，不得冒充网页送达"
        );
        // 新锚 B 可领取；旧锚 A 仍不可重新领取；重复收口不覆盖。
        assert_eq!(
            claim_attempt(&conn, "s1", "a2", "B", 8).unwrap(),
            AttemptClaim::Claimed
        );
        assert!(matches!(
            claim_attempt(&conn, "s1", "a1", "C", 9).unwrap(),
            AttemptClaim::Busy { .. }
        ));
        assert!(!settle_attempt_native_closed(&conn, "s1", "a1", "A", 10).unwrap());
        assert_eq!(
            attempt_row(&conn, "s1", "a1")
                .unwrap()
                .map(|(_, state)| state),
            Some(AttemptState::NativeClosed)
        );
    }

    /// 老库 `settled` 行按 possibly 口径阻断、但可由原生终态证据收口；
    /// 已确证终态（verified）不被收口覆盖；阻断清单只列未决行。
    #[test]
    fn native_closed_handles_legacy_settled_and_never_overwrites_confirmed_rows() {
        let conn = db();
        conn.execute(
            "INSERT INTO question_submit_attempts (session_id, anchor, attempt_id, state, ts)
             VALUES ('s1', 'legacy', 'L', 'settled', 1)",
            [],
        )
        .unwrap();
        assert_eq!(
            attempt_row(&conn, "s1", "legacy").unwrap(),
            Some(("L".to_string(), AttemptState::Possibly))
        );
        assert_eq!(
            session_blocking_attempts(&conn, "s1").unwrap(),
            vec![("legacy".to_string(), "L".to_string())],
            "旧 settled 行必须进入阻断清单供逐行锚比对"
        );
        assert!(settle_attempt_native_closed(&conn, "s1", "legacy", "L", 2).unwrap());
        assert_eq!(
            attempt_row(&conn, "s1", "legacy")
                .unwrap()
                .map(|(_, state)| state),
            Some(AttemptState::NativeClosed)
        );
        // 已 verified 的行不是收口对象（不覆盖、不复投）。
        claim_attempt(&conn, "s2", "a1", "A", 1).unwrap();
        resolve_attempt_submitted(&conn, "s2", "a1", "A", 2).unwrap();
        assert!(!settle_attempt_native_closed(&conn, "s2", "a1", "A", 3).unwrap());
        assert_eq!(
            attempt_row(&conn, "s2", "a1")
                .unwrap()
                .map(|(_, state)| state),
            Some(AttemptState::Verified)
        );
        assert!(session_blocking_attempts(&conn, "s2").unwrap().is_empty());
    }
}
