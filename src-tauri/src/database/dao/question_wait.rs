// 问题等待持久标记（批次乙 T8，AskUserQuestion 问答卡）——镜像 approval_wait（批次
// 甲 T3）DAO 形态，**独立分表**承载两类等待的严格隔离（硬约束：问题标记不得触发
// 审批红卡、审批标记不得触发问答卡——分表使隔离在 DAO 层成立，用例锁定见 server.rs
// question 隔离测试与 adapter/mod.rs 叠加层测试）。hook 问答事件写、清除事件删；
// 状态链接入（adapter/mod.rs）据此把会话状态强制 Waiting。payload 列存放事件携带的
// tool_input 原文 JSON（questions 载荷随标记落库，问答端点 GET 据此出卡——避免二次
// 回读 30s TTL 事件文件的竞态）。
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::database::connection::DB;

/// 一次可定序的问答状态事件（T9 单事务事件序）。
///
/// `ts` 必须是**事件自身时间**（hook 事件 ts / clear spool 文件名 ts），不是扫描
/// 时间；只有调用方确实拿不到事件 ts 时才用 now 作保守兜底（见 [`mark`] 注释）。
///
/// Clear 的 DELETE **必须限定 `ts <= clear.ts`**：迟到的旧 Clear 不得删掉已经
/// 落库的较新 Mark（同内容换卷时旧锚失效但新卷必须存续）。水位仍按 max 单调推进。
#[derive(Debug, Clone, Copy)]
pub enum QuestionEvent<'a> {
    /// 清除事件：删除已有标记行 + 把水位推进到该事件 ts（无行也必须推进）。
    Clear { ts: i64 },
    /// 进入事件：仅当 `ts` 严格晚于持久 Clear 水位才允许落库。
    Mark {
        ts: i64,
        summary: &'a str,
        payload: Option<&'a str>,
        /// 有未消费 Clear 时强制换实例（旧 anchor 立即失效）。
        force_new_instance: bool,
    },
}

/// 在同一事务内按事件序应用 Clear/Mark（T9 核心不变量）。
///
/// 调用方负责排序（本函数按传入顺序逐条执行）：同 ts 的 Clear 必须先于 Mark，
/// 无法证明顺序时以 Clear 优先——保守抑制 Mark。
/// 返回与**输入 Mark 事件同序**的落库标志：true = 已写/幂等命中，false = 被 Clear
/// 水位抑制（不得进内存镜像）。任一步失败 → Err，调用方必须回滚并**保留 spool
/// 证据**（保守降级）。
pub fn apply_events_in_transaction(
    tx: &Transaction<'_>,
    tool_id: &str,
    session_id: &str,
    events: &[QuestionEvent<'_>],
) -> rusqlite::Result<Vec<bool>> {
    // 逐输入事件应用：调用方（adapter 批处理器）负责先 Clear 后 Mark 的事件序。
    let mut applied = Vec::with_capacity(events.len());
    for event in events {
        match *event {
            QuestionEvent::Clear { ts } => {
                // T9 fix round 2：**先轮换跨越代际边界的幸存行实例**，再有界删除。
                // 新 Mark 在 Clear 不可见时先落库，会沿用旧 instance_id（只刷新 ts /
                // payload）；迟到的 Clear 跨过 generation_ts 但较新行（ts > clear.ts）
                // 被保留时，必须让旧 anchor 失效——同事务换新 instance_id，并把
                // 代际起点推到幸存行的 ts，避免同一 Clear 重复轮换。
                // NULL generation_ts（老库）= 未知代际 → 保守轮换。
                tx.execute(
                    "UPDATE question_wait_marks
                     SET instance_id = lower(hex(randomblob(4))) || '-' || lower(hex(randomblob(2))) || '-4' || substr(lower(hex(randomblob(2))), 2) || '-a' || substr(lower(hex(randomblob(2))), 2) || '-' || lower(hex(randomblob(6))),
                         generation_ts = ts
                     WHERE tool_id = ?1 AND session_id = ?2 AND ts > ?3
                       AND (generation_ts IS NULL OR generation_ts <= ?3)",
                    params![tool_id, session_id, ts],
                )?;
                // 只读 `ts <= clear.ts` 的旧行：迟到的旧 Clear 不能删掉较新 Mark。
                // water mark 按 max 单调推进（即使本次 DELETE 0 行，也要防后续旧 Mark 复活）。
                tx.execute(
                    "DELETE FROM question_wait_marks
                     WHERE tool_id = ?1 AND session_id = ?2 AND ts <= ?3",
                    params![tool_id, session_id, ts],
                )?;
                advance_clear_watermark(tx, session_id, ts)?;
            }
            QuestionEvent::Mark {
                ts,
                summary,
                payload,
                force_new_instance,
            } => {
                // 水位读取失败 = 事件序不可证 → Err（保守拒绝 Mark、整批回滚）。
                // 早于/等于 Clear 水位的 Mark 是**可定序的合法抑制**（不是写库失败），
                // 只跳过本事件，不回滚整批 Clear——否则 Clear 永远无法提交。
                if clear_watermark_ts_of(tx, session_id)?.is_some_and(|watermark| ts <= watermark) {
                    applied.push(false);
                    continue;
                }
                mark_with_ts_checked(
                    tx,
                    tool_id,
                    session_id,
                    ts,
                    summary,
                    payload,
                    force_new_instance,
                )?;
                applied.push(true);
            }
        }
    }
    Ok(applied)
}

/// 与 [`apply_events_in_transaction`] 同事务的 Mark 专用入口，但返回**代际新鲜度**：
///
/// - `None`：被水位抑制、幂等重放（同 ts 旧事件）、或写库失败 → 不得产生代际证明；
/// - `Some(instance_id)`：本事务**真正建立或轮换**了实例（新行 / force_new_instance）。
///
/// round 5 Critical 1：Claude 的旧 hook 文件在 30s TTL 内被重启后重放时，DAO 走
/// 「同 ts 幂等空操作」，`Some` 不会返回，因此不会把旧行变成新的可写代际。
#[derive(Debug, Clone)]
pub struct MarkApplied {
    /// 本事件是否真正写入/刷新了标记行（被 Clear 水位抑制时为 false）。
    pub applied: bool,
    /// 仅当本事务建立/轮换新代际时非空；幂等重放恒 None。
    pub fresh_instance: Option<String>,
}

pub fn apply_mark_in_transaction(
    tx: &Transaction<'_>,
    tool_id: &str,
    session_id: &str,
    ts: i64,
    summary: &str,
    payload: Option<&str>,
    force_new_instance: bool,
) -> rusqlite::Result<MarkApplied> {
    let noop = || MarkApplied {
        applied: false,
        fresh_instance: None,
    };
    if clear_watermark_ts_of(tx, session_id)?.is_some_and(|watermark| ts <= watermark) {
        return Ok(noop());
    }
    let existing = mark_ts_of(tx, tool_id, session_id)?;
    let before_instance = tx
        .query_row(
            "SELECT instance_id FROM question_wait_marks WHERE tool_id=?1 AND session_id=?2",
            params![tool_id, session_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    // 同事件重放（含 force_new 意图）：既有行 ts 相同 ⇒ DAO 内层是幂等空操作，
    // 实例不会改变，**绝不**把意图当成实际换代。
    if existing == Some(ts) {
        return Ok(noop());
    }
    let new_instance = force_new_instance || existing.is_none();
    // 真正执行写入后再读回**实际落库**的实例；不根据 force_new 意图推断。
    mark_with_ts_checked(
        tx,
        tool_id,
        session_id,
        ts,
        summary,
        payload,
        force_new_instance,
    )?;
    let after_instance = instance_payload_of(tx, tool_id, session_id)
        .map(|(id, _)| id)
        .unwrap_or_default();
    Ok(MarkApplied {
        applied: true,
        fresh_instance: if new_instance && after_instance != before_instance.unwrap_or_default() {
            Some(after_instance)
        } else {
            None
        },
    })
}

/// 推进持久 Clear 水位（max 语义，幂等）。水位表独立于标记行，**无行 Clear 也
/// 必须写入**；老库缺行 = 从未 Clear（NULL 语义），绝不填 0。
fn advance_clear_watermark(conn: &Connection, session_id: &str, ts: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO question_wait_clear_watermarks (session_id, ts) VALUES (?1, ?2)
         ON CONFLICT(session_id) DO UPDATE SET ts = max(ts, excluded.ts)",
        params![session_id, ts],
    )?;
    Ok(())
}

/// 读取持久 Clear 水位；`Ok(None)` = 从未 Clear（老库无表/无行同义），**不是 0**。
///
/// 读失败必须作为 `Err` 传播：水位未知 ⇒ 事件序不可证 ⇒ 调用方保守拒绝 Mark /
/// 保留 spool，绝不能吞成 `None` 当成「从未 Clear」而放行旧 Mark。
pub fn clear_watermark_ts_of(conn: &Connection, session_id: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT ts FROM question_wait_clear_watermarks WHERE session_id = ?1",
        params![session_id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
}

/// 带显式事件 ts 的 Clear：删行 + 写持久水位（供单事务路径调用）。
pub fn clear_with_ts(conn: &Connection, tool_id: &str, session_id: &str, ts: i64) -> bool {
    let tx = match conn.unchecked_transaction() {
        Ok(tx) => tx,
        Err(error) => {
            log::warn!("Clear 事务开启失败: {error}");
            return false;
        }
    };
    if apply_events_in_transaction(&tx, tool_id, session_id, &[QuestionEvent::Clear { ts }])
        .is_err()
    {
        return false;
    }
    // 提交失败必须如实返回 false（spool / 调用方据此保留证据重试）：
    // 过去 `let _ = tx.commit()` 会把半应用状态误报为成功。
    tx.commit().is_ok()
}

/// 带显式事件 ts 的 Mark：写**事件自身时间**（不是扫描 now）；同事件重复扫描
/// 幂等（ts 与实例不变）；早于/等于 Clear 水位则保守拒绝（返回 false）。
pub fn mark_with_ts(
    conn: &Connection,
    tool_id: &str,
    session_id: &str,
    event_ts: i64,
    summary: &str,
    payload: Option<&str>,
    force_new_instance: bool,
) -> bool {
    mark_with_ts_checked(
        conn,
        tool_id,
        session_id,
        event_ts,
        summary,
        payload,
        force_new_instance,
    )
    .is_ok()
}

/// 可传播错误的事件序 Mark 内核（单事务路径用）；被 Clear 水位抑制时以
/// `InvalidQuery` 以外的 rusqlite 错误返回会造成“降级保留 spool”——这里用一个
/// 确定的错误码表达「事件序不可证」，与写库失败一样走保守分支。
fn mark_with_ts_checked(
    conn: &Connection,
    tool_id: &str,
    session_id: &str,
    event_ts: i64,
    summary: &str,
    payload: Option<&str>,
    force_new_instance: bool,
) -> rusqlite::Result<()> {
    // NULL 水位 = 从未 Clear：不得当成 0 吞掉正常 Mark（老库回归锁见 migration.rs）。
    // 水位读失败直接传播——未知水位不可降级为「从未 Clear」，否则旧 Mark 会被放行。
    if clear_watermark_ts_of(conn, session_id)?.is_some_and(|watermark| event_ts <= watermark) {
        return Err(rusqlite::Error::InvalidParameterName(
            "question mark is not after clear watermark".into(),
        ));
    }
    // 同 ts 重复事件（普通扫描重放）不得续期，也不得换实例——否则旧 anchor 失效。
    let existing_ts = mark_ts_of(conn, tool_id, session_id).unwrap_or(None);
    if existing_ts == Some(event_ts) {
        return Ok(());
    }
    let new_instance = force_new_instance || existing_ts.is_none();
    if new_instance {
        // 新实例：代际起点 = 本次事件 ts（不是扫描 now）。
        conn.execute(
            "INSERT INTO question_wait_marks (tool_id, session_id, ts, summary, payload, instance_id, generation_ts)
             VALUES (?1, ?2, ?3, ?4, ?5, lower(hex(randomblob(4))) || '-' || lower(hex(randomblob(2))) || '-4' || substr(lower(hex(randomblob(2))), 2) || '-a' || substr(lower(hex(randomblob(2))), 2) || '-' || lower(hex(randomblob(6))), ?3)
             ON CONFLICT(tool_id, session_id) DO UPDATE SET ts = excluded.ts, summary = excluded.summary, payload = excluded.payload, instance_id = excluded.instance_id, generation_ts = excluded.generation_ts",
            params![tool_id, session_id, event_ts, summary, payload],
        )?;
    } else {
        // 同实例刷新：ts/payload 更新，**generation_ts 不动**（代际起点是实例身份
        // 的一部分；迟到 Clear 靠它判断是否跨代，见 Clear 分支）。
        conn.execute(
            "INSERT INTO question_wait_marks (tool_id, session_id, ts, summary, payload, instance_id, generation_ts)
             VALUES (?1, ?2, ?3, ?4, ?5, lower(hex(randomblob(4))) || '-' || lower(hex(randomblob(2))) || '-4' || substr(lower(hex(randomblob(2))), 2) || '-a' || substr(lower(hex(randomblob(2))), 2) || '-' || lower(hex(randomblob(6))), ?3)
             ON CONFLICT(tool_id, session_id) DO UPDATE SET ts = excluded.ts, summary = excluded.summary, payload = excluded.payload",
            params![tool_id, session_id, event_ts, summary, payload],
        )?;
    }
    Ok(())
}

/// 写入/覆盖标记（同 tool_id + session_id 幂等，刷新 ts / 摘要 / payload）。
/// `payload` = tool_input 原文 JSON（None = 无载荷，标记仍有效——出卡回落通道 B）
///
/// T9：`ts` 必须由调用方传**事件自身时间**；只有确实拿不到事件 ts 的老调用点
/// 才把扫描 now 当保守兜底（普通扫描路径已改为事件 ts，见 adapter/mod.rs）。
pub fn mark(
    conn: &Connection,
    tool_id: &str,
    session_id: &str,
    ts: i64,
    summary: &str,
    payload: Option<&str>,
) {
    mark_with_ts(conn, tool_id, session_id, ts, summary, payload, false);
}

/// 写入/覆盖标记，并**强制生成新实例**（B4 Clear/Mark 竞态修复：旧实例的 Clear
/// 尚未落库时，同内容新 Mark 不得续用旧 instance_id——否则 Clear 重试删不掉旧行
/// 后，旧 anchor 可再次通过）。除 instance_id 外的覆盖语义与 [`mark`] 相同。
pub fn mark_new_instance(
    conn: &Connection,
    tool_id: &str,
    session_id: &str,
    ts: i64,
    summary: &str,
    payload: Option<&str>,
) {
    mark_with_ts(conn, tool_id, session_id, ts, summary, payload, true);
}

/// 清除标记（清除事件 / 会话消失）。**只清本表**——与 approval_wait 分表互不相干。
///
/// T9：本入口没有事件 ts，无法参与事件定序 → 只删已知行、**不写水位**（写了
/// 就等于把未知时刻当成 Clear 时刻，会误伤后续 Mark）。带 ts 的 spool 路径必须
/// 走 [`clear_with_ts`] / [`apply_events_in_transaction`]。
pub fn clear(conn: &Connection, tool_id: &str, session_id: &str) {
    let _ = clear_checked(conn, tool_id, session_id);
}

/// 清除并**报告是否落库成功**（B4 Clear spool 消费：失败时不得删除 spool 证据）。
/// 无事件 ts 的老兼容口，语义同 [`clear`]：只删行、不动水位。
pub fn clear_checked(conn: &Connection, tool_id: &str, session_id: &str) -> bool {
    conn.execute(
        "DELETE FROM question_wait_marks WHERE tool_id = ?1 AND session_id = ?2",
        params![tool_id, session_id],
    )
    .is_ok()
}

/// 标记时间戳（B4 Clear spool 消费：clear 与标记按 ts 定序——clear 早于标记
/// 说明标记是更新实例，不得被过时 Clear 误清）。
pub fn mark_ts_of(
    conn: &Connection,
    tool_id: &str,
    session_id: &str,
) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT ts FROM question_wait_marks WHERE tool_id = ?1 AND session_id = ?2",
        params![tool_id, session_id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
}

/// 点查（问答端点 Waiting-or-mark 判定用；经 st.store.with 传入连接——
/// 测试内存库零接触真实 ~/.tuvis，生产 DeviceStore::Global 与状态链写侧同库）
pub fn has(conn: &Connection, tool_id: &str, session_id: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM question_wait_marks WHERE tool_id = ?1 AND session_id = ?2",
        params![tool_id, session_id],
        |_| Ok(()),
    )
    .is_ok()
}

/// 载荷点查（问答端点 GET 的标记路径数据源）：标记在场时返回 payload（可能 None）
pub fn payload_of(conn: &Connection, tool_id: &str, session_id: &str) -> Option<String> {
    conn.query_row(
        "SELECT payload FROM question_wait_marks WHERE tool_id = ?1 AND session_id = ?2",
        params![tool_id, session_id],
        |r| r.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
}

/// 原子读取待答实例和载荷；缺失任一字段时不可用于批量写入。
pub fn instance_payload_of(
    conn: &Connection,
    tool_id: &str,
    session_id: &str,
) -> Option<(String, String)> {
    conn.query_row(
        "SELECT instance_id, payload FROM question_wait_marks WHERE tool_id = ?1 AND session_id = ?2 AND instance_id IS NOT NULL AND instance_id != '' AND payload IS NOT NULL",
        params![tool_id, session_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).ok()
}

/// 全量加载（状态链每轮扫描一次：表只含「正在等待回答」的会话，行数天然有界）
/// 返回 (tool_id, session_id, ts) 三元组。
pub fn list_all(conn: &Connection) -> Vec<(String, String, i64)> {
    let mut stmt =
        match conn.prepare("SELECT tool_id, session_id, ts FROM question_wait_marks ORDER BY ts") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    });
    match rows {
        Ok(rows) => rows.collect::<Result<Vec<_>, _>>().unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// 内部锁便捷写口（调用点在 adapter/mod.rs 状态装配——与 approval_wait::mark_wait
/// 同款自取锁形态）
pub fn mark_wait(tool_id: &str, session_id: &str, ts: i64, summary: &str, payload: Option<&str>) {
    let conn = DB.lock().unwrap_or_else(|e| e.into_inner());
    mark(&conn, tool_id, session_id, ts, summary, payload);
}

/// 内部锁便捷清口
pub fn clear_wait(tool_id: &str, session_id: &str) {
    let conn = DB.lock().unwrap_or_else(|e| e.into_inner());
    clear(&conn, tool_id, session_id);
}

/// 内部锁便捷全量读口
pub fn list_all_wait() -> Vec<(String, String, i64)> {
    let conn = DB.lock().unwrap_or_else(|e| e.into_inner());
    list_all(&conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn
    }

    #[test]
    fn question_instance_lifecycle_keeps_refresh_and_changes_after_clear() {
        let c = mem();
        let has_column = c
            .prepare("SELECT instance_id FROM question_wait_marks LIMIT 0")
            .is_ok();
        assert!(has_column, "问卷实例必须有持久身份列");
        let instance = || {
            c.query_row("SELECT instance_id FROM question_wait_marks WHERE tool_id='claude' AND session_id='instance-test'", [], |r| r.get::<_, String>(0)).unwrap()
        };
        mark(&c, "claude", "instance-test", 1000, "x", Some("same"));
        let first = instance();
        assert!(!first.is_empty());
        mark(&c, "claude", "instance-test", 2000, "x", Some("same"));
        assert_eq!(first, instance());
        clear(&c, "claude", "instance-test");
        mark(&c, "claude", "instance-test", 3000, "x", Some("same"));
        assert_ne!(first, instance());
    }

    #[test]
    fn mark_payload_roundtrip() {
        let c = mem();
        let payload = r#"{"questions":[{"header":"Next step","multiSelect":false,"options":[{"description":"d","label":"Tool demo"}],"question":"q"}]}"#;
        mark(&c, "claude", "s1", 1000, "等待回答", Some(payload));
        assert!(has(&c, "claude", "s1"));
        assert_eq!(payload_of(&c, "claude", "s1").as_deref(), Some(payload));
        // 另一会话不受影响
        assert!(!has(&c, "claude", "s2"));
        assert_eq!(payload_of(&c, "claude", "s2"), None);
    }

    #[test]
    fn mark_is_idempotent_and_refreshes_payload() {
        let c = mem();
        mark(&c, "claude", "s1", 1000, "旧", Some(r#"{"questions":[]}"#));
        mark(&c, "claude", "s1", 2000, "等待回答", None);
        let all = list_all(&c);
        assert_eq!(all.len(), 1, "同 (tool, session) 覆盖不新增行");
        assert_eq!(all[0].2, 2000, "ts 刷新为最新");
        assert_eq!(
            payload_of(&c, "claude", "s1"),
            None,
            "payload 随覆盖刷新（None 覆盖旧载荷）"
        );
    }

    #[test]
    fn clear_removes_only_target_row() {
        let c = mem();
        mark(&c, "claude", "s1", 1000, "x", None);
        mark(&c, "claude", "s2", 2000, "x", None);
        clear(&c, "claude", "s1");
        assert_eq!(list_all(&c).len(), 1);
        assert_eq!(list_all(&c)[0].1, "s2", "只清目标行");
        // 重复清零命中：无害
        clear(&c, "claude", "s1");
        assert_eq!(list_all(&c).len(), 1);
    }

    /// 硬约束的 DAO 面回归锁：本表与 approval_wait_marks 完全分表——写本表不动
    /// 审批表（反向亦然由 approval_wait 既有测试锁定）
    /// T9 RED：无行 Clear 必须持久化为水位（不依赖内存一轮）；后续同 ts 的 Mark
    /// 不得复活旧锚点，更晚的 Mark（新实例）才允许落库。
    #[test]
    fn no_row_clear_watermark_persists_and_blocks_later_stale_mark() {
        let c = mem();
        let applied = clear_with_ts(&c, "claude", "t9-no-row", 5_000);
        assert!(applied, "无行 Clear 也必须成功写入水位");
        assert_eq!(
            clear_watermark_ts_of(&c, "t9-no-row").unwrap(),
            Some(5_000),
            "老库无水位 → 读到刚写入的 Clear 事件时间"
        );
        // 与 Clear 同秒（无法证明晚于 Clear）的 Mark 必须被保守拒绝
        assert!(!mark_with_ts(
            &c,
            "claude",
            "t9-no-row",
            5_000,
            "x",
            None,
            false
        ));
        assert!(!has(&c, "claude", "t9-no-row"));
        // 明确晚于 Clear 的新 Mark 才允许落库
        assert!(mark_with_ts(
            &c,
            "claude",
            "t9-no-row",
            5_001,
            "x",
            None,
            false
        ));
        assert!(has(&c, "claude", "t9-no-row"));
    }

    /// T9 RED：老库 NULL 水位 = 从未 Clear（绝不能读成水位 0 而吞掉正常 Mark）。
    #[test]
    fn legacy_null_watermark_means_never_cleared() {
        let c = mem();
        assert_eq!(
            clear_watermark_ts_of(&c, "never-cleared").unwrap(),
            None,
            "从未 Clear 的会话水位必须是 NULL，不是 0"
        );
        assert!(
            mark_with_ts(&c, "claude", "never-cleared", 1, "x", None, false),
            "NULL 水位不得阻止正常 Mark"
        );
    }

    /// T9 RED：Clear/Mark 在同一事务里按事件序原子应用；注入失败（DELETE 触发器）
    /// 时 Mark 也不得落库——半应用状态会让旧锚点复活。
    #[test]
    fn clear_and_mark_are_atomic_under_injected_delete_failure() {
        let c = mem();
        mark_with_ts(&c, "claude", "t9-tx", 1_000, "old", None, false);
        c.execute_batch("CREATE TRIGGER reject_clear BEFORE DELETE ON question_wait_marks BEGIN SELECT RAISE(FAIL, 'blocked'); END;").unwrap();
        let tx = c.unchecked_transaction().unwrap();
        let result = apply_events_in_transaction(
            &tx,
            "claude",
            "t9-tx",
            &[QuestionEvent::Clear { ts: 2_000 }],
        );
        drop(tx);
        assert!(result.is_err(), "DELETE 失败必须使整批事件回滚");
        assert!(
            has(&c, "claude", "t9-tx"),
            "事务失败后旧行必须仍在（保守降级）"
        );
        assert_eq!(
            mark_ts_of(&c, "claude", "t9-tx").unwrap(),
            Some(1_000),
            "旧实例时间戳不得被失败事务改写"
        );
    }

    /// 复审 Critical：迟到的旧 Clear（ts 小于已落库 Mark）不得删掉较新行；
    /// 水位仍按 max 推进，旧锚失效而新卷存续。
    #[test]
    fn bounded_clear_delete_preserves_newer_mark() {
        let c = mem();
        assert!(mark_with_ts(
            &c,
            "claude",
            "t9-bounded",
            3_000,
            "new",
            Some("p"),
            false
        ));
        let newer = instance_payload_of(&c, "claude", "t9-bounded").unwrap().0;
        assert!(clear_with_ts(&c, "claude", "t9-bounded", 2_000));
        assert_eq!(
            clear_watermark_ts_of(&c, "t9-bounded").unwrap(),
            Some(2_000)
        );
        assert_eq!(
            instance_payload_of(&c, "claude", "t9-bounded").unwrap().0,
            newer,
            "较新 Mark 必须存续"
        );
        // 水位不可回退：更小的 Clear 不得把水位拉低
        assert!(clear_with_ts(&c, "claude", "t9-bounded", 1_000));
        assert_eq!(
            clear_watermark_ts_of(&c, "t9-bounded").unwrap(),
            Some(2_000)
        );
    }

    /// 复审 fix round 2：代际起点与最近 Mark 时间分离——迟到 Clear 跨过
    /// generation_ts 时轮换 instance，但保留较新 Mark 的载荷。
    #[test]
    fn cross_generation_clear_rotates_instance_but_keeps_newer_mark() {
        let c = mem();
        let payload = Some("new-volume");
        mark_with_ts(
            &c,
            "claude",
            "t9-gen",
            1_000,
            "old",
            Some("old-volume"),
            false,
        );
        let old = instance_payload_of(&c, "claude", "t9-gen").unwrap().0;
        // 新 Mark 在 Clear 不可见时先落库：沿用旧实例，但 ts 更新
        mark_with_ts(&c, "claude", "t9-gen", 3_000, "new", payload, false);
        assert_eq!(instance_payload_of(&c, "claude", "t9-gen").unwrap().0, old);
        // 迟到 Clear（ts=2_000）跨过代际边界（generation_ts=1_000）
        assert!(clear_with_ts(&c, "claude", "t9-gen", 2_000));
        let after = instance_payload_of(&c, "claude", "t9-gen").unwrap();
        assert_ne!(after.0, old, "旧锚必须失效");
        assert_eq!(after.1, "new-volume", "较新载荷必须保留");
        // 同一 Clear 重放不得再次轮换（generation_ts 已推进到幸存行 ts）
        assert!(clear_with_ts(&c, "claude", "t9-gen", 2_000));
        assert_eq!(
            instance_payload_of(&c, "claude", "t9-gen").unwrap().0,
            after.0
        );
    }

    /// 老库 generation_ts NULL = 未知代际：迟到 Clear 必须保守轮换旧锚。
    #[test]
    fn legacy_null_generation_is_conservatively_rotated() {
        let c = mem();
        mark_with_ts(
            &c,
            "claude",
            "t9-legacy-gen",
            3_000,
            "new",
            Some("p"),
            false,
        );
        let old = instance_payload_of(&c, "claude", "t9-legacy-gen")
            .unwrap()
            .0;
        c.execute_batch(
            "UPDATE question_wait_marks SET generation_ts = NULL WHERE session_id='t9-legacy-gen';",
        )
        .unwrap();
        assert!(clear_with_ts(&c, "claude", "t9-legacy-gen", 2_000));
        assert_ne!(
            instance_payload_of(&c, "claude", "t9-legacy-gen")
                .unwrap()
                .0,
            old
        );
    }

    /// 复审 Important：`clear_with_ts` 必须如实传播 commit 失败，不得把半应用
    /// 状态报成成功（spool 消费方据此决定是否删证据）。
    #[test]
    fn clear_with_ts_reports_commit_failure() {
        let c = mem();
        // 提交阶段失败注入：延迟外键在 COMMIT 时校验失败（SQLite 无 COMMIT 触发器）。
        // Clear 的水位 UPSERT 触发器写入一条悬空外键子行，事务提交必然失败。
        c.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE fk_parent(id INTEGER PRIMARY KEY);
             CREATE TABLE fk_child(pid INTEGER REFERENCES fk_parent(id) DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER inject_commit_failure AFTER INSERT ON question_wait_clear_watermarks
             BEGIN INSERT INTO fk_child(pid) VALUES (999); END;",
        )
        .unwrap();
        let applied = clear_with_ts(&c, "claude", "t9-commit-fail", 5_000);
        assert!(!applied, "commit 失败必须如实返回 false");
    }

    /// 复审 Important：水位表不可读时 `clear_watermark_ts_of` 必须 Err；
    /// `mark_with_ts` 必须保守拒绝，绝不吞成「从未 Clear」放行旧 Mark。
    #[test]
    fn watermark_read_error_is_not_treated_as_never_cleared() {
        let c = mem();
        c.execute_batch("ALTER TABLE question_wait_clear_watermarks RENAME TO watermark_hidden;")
            .unwrap();
        assert!(clear_watermark_ts_of(&c, "t9-read-fail").is_err());
        assert!(
            !mark_with_ts(&c, "claude", "t9-read-fail", 1_000, "x", None, false),
            "水位未知 ⇒ 事件序不可证 ⇒ 保守拒绝 Mark"
        );
        assert!(!has(&c, "claude", "t9-read-fail"));
    }

    /// T9 RED：同一 Mark 事件跨两轮扫描不得续期数据库 ts。
    #[test]
    fn repeated_mark_of_same_event_does_not_renew_ts() {
        let c = mem();
        assert!(mark_with_ts(
            &c,
            "claude",
            "t9-renew",
            1_000,
            "x",
            Some("payload"),
            false
        ));
        let instance = instance_payload_of(&c, "claude", "t9-renew").unwrap().0;
        // 同一事件在下一轮扫描重放：传入的仍是**事件 ts**（而非扫描 now）
        assert!(
            mark_with_ts(&c, "claude", "t9-renew", 1_000, "x", Some("payload"), false),
            "同 ts 重复事件视为成功幂等写入"
        );
        assert_eq!(
            mark_ts_of(&c, "claude", "t9-renew").unwrap(),
            Some(1_000),
            "普通扫描不得用 now_ts 刷新事件 ts"
        );
        assert_eq!(
            instance_payload_of(&c, "claude", "t9-renew").unwrap().0,
            instance,
            "代际不变"
        );
    }

    #[test]
    fn question_table_is_isolated_from_approval_table() {
        let c = mem();
        mark(&c, "claude", "s1", 1000, "等待回答", None);
        assert!(
            !crate::database::dao::approval_wait::has(&c, "claude", "s1"),
            "问题标记绝不得出现在审批标记表（隔离硬约束）"
        );
        crate::database::dao::approval_wait::mark(&c, "claude", "s1", 2000, "等待审批");
        assert_eq!(list_all(&c).len(), 1, "审批标记不得写进问题表");
    }
}
