// 注入队列表 DAO（M7）：每会话 FIFO 待发消息账本
// （jumped 死列已删，P3 Task 7：该表未随任何发布版出库，直接改定义免迁移；
// 插队语义走 flush_given 的 jump 入参 + 审计 action=jump，不需要列）
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// SELECT 列清单（顺序与 row_to_queue 对齐）
const COLS: &str = "id, session_id, agent_type, device_id, device_name, content, enqueued_at, sent_at, failed_reason, held_reason";

/// pending 谓词单源（sent_at / failed_reason 均空且 **held_reason 为空** = 可自动
/// 派发）：flush 循环 / 扫表 / 启动对账共用本常量。F03 起 held 行不是 pending——
/// 自动路径永不领取，直到用户显式重试（清 held）或撤回/编辑。
const PENDING_PREDICATE: &str = "sent_at IS NULL AND failed_reason IS NULL AND held_reason IS NULL";

/// 可见谓词（队列列表/点名操作共用）：未发送未失败 = 仍在队列（**含 held**）。
/// held 行必须持久可见（返回 state=held + reason），并保留撤回/编辑/立即发送入口。
const VISIBLE_PREDICATE: &str = "sent_at IS NULL AND failed_reason IS NULL";

/// 行映射（列序见 COLS）
fn row_to_queue(row: &rusqlite::Row) -> rusqlite::Result<QueueRow> {
    Ok(QueueRow {
        id: row.get(0)?,
        session_id: row.get(1)?,
        agent_type: row.get(2)?,
        device_id: row.get(3)?,
        device_name: row.get(4)?,
        content: row.get(5)?,
        enqueued_at: row.get(6)?,
        sent_at: row.get(7)?,
        failed_reason: row.get(8)?,
        held_reason: row.get(9)?,
    })
}

/// 队列行：sent_at / failed_reason 均为空 = 仍在队列（held_reason 非空 = 已保留
/// 待用户处理，不可自动派发）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueRow {
    pub id: i64,
    pub session_id: String,
    pub agent_type: String,
    pub device_id: String,
    pub device_name: String,
    pub content: String,
    pub enqueued_at: i64,
    pub sent_at: Option<i64>,
    pub failed_reason: Option<String>,
    /// F03：Held 原因码（非 NULL = 该行已被硬门保留，自动路径不得领取）
    pub held_reason: Option<String>,
}

/// 入队：插入一行 pending，返回新 id
pub fn enqueue_conn(
    conn: &Connection,
    session_id: &str,
    agent_type: &str,
    device_id: &str,
    device_name: &str,
    content: &str,
    enqueued_at: i64,
) -> i64 {
    if let Err(e) = conn.execute(
        "INSERT INTO inject_queue (session_id, agent_type, device_id, device_name, content, enqueued_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![session_id, agent_type, device_id, device_name, content, enqueued_at],
    ) {
        // 对齐 sibling 约定（settings.rs）：log 降级不 panic——持 DB 锁 panic 会毒化
        // 全局互斥锁，进程内后续所有 DB 访问瘫痪，代价远大于单条写入丢失
        log::error!("inject_queue 入队失败: {e}");
        return 0;
    }
    conn.last_insert_rowid()
}

/// 某会话全部**可自动派发**的待发行（pending 谓词见 [`PENDING_PREDICATE`] 单源；
/// 不含 held），FIFO（按 id 升序）
pub fn pending_for_session_conn(conn: &Connection, session_id: &str) -> Vec<QueueRow> {
    let sql = format!(
        "SELECT {COLS} FROM inject_queue WHERE session_id = ?1 AND {PENDING_PREDICATE} ORDER BY id ASC"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        log::error!("inject_queue 查询 pending 失败（prepare）");
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([session_id], row_to_queue) else {
        log::error!("inject_queue 查询 pending 失败（query）");
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

/// 某会话全部**仍在队列**的行（pending + held；[`VISIBLE_PREDICATE`]），FIFO。
/// 队列列表、点名操作（jump/retract）与位次计算共用本口径——held 行必须可见。
pub fn visible_for_session_conn(conn: &Connection, session_id: &str) -> Vec<QueueRow> {
    let sql = format!(
        "SELECT {COLS} FROM inject_queue WHERE session_id = ?1 AND {VISIBLE_PREDICATE} ORDER BY id ASC"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        log::error!("inject_queue 查询 visible 失败（prepare）");
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([session_id], row_to_queue) else {
        log::error!("inject_queue 查询 visible 失败（query）");
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

/// 队首：该会话最小 id 的**仍在队列**行；若它是 held 行 → `None`（阻塞）。
///
/// F03 顺序纪律：held 行会阻塞该会话的自动接力，**不得跳过它去派后继 C**（那会
/// 破坏 FIFO 并让「用户还没处理的消息」被后一条绕过）。自动路径拿到 `None` 即
/// Deferred；用户显式重试/撤回/编辑才解除。
pub fn next_pending_conn(conn: &Connection, session_id: &str) -> Option<QueueRow> {
    let sql = format!(
        "SELECT {COLS} FROM inject_queue WHERE session_id = ?1 AND {VISIBLE_PREDICATE} ORDER BY id ASC LIMIT 1"
    );
    let head: Option<QueueRow> = conn
        .query_row(&sql, [session_id], row_to_queue)
        .optional()
        .ok()
        .flatten();
    match head {
        Some(row) if row.held_reason.is_none() => Some(row),
        _ => None,
    }
}

/// 标记保留（F03 硬门）：held_reason 非 NULL。
///
/// **不写 sent_at / failed_reason**——行仍在队列（visible），但不参与任何自动派发
/// （PENDING_PREDICATE 排除 held）。返回错误供 settle 如实上报（禁止把「held 写失败」
/// 回执成「保留成功」）。
pub fn mark_held_conn(conn: &Connection, id: i64, reason: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE inject_queue SET held_reason = ?2 WHERE id = ?1",
        params![id, reason],
    )
    .map(|_| ())
}

/// 清除 held（**仅供测试/显式运维**）：生产显式重试不在入口清 held——held 保持到
/// `mark_sent_conn` 的原子认领（见其注）。自动路径不得调用本函数（否则等于自动
/// 重试/自动解冻）。
pub fn clear_held_conn(conn: &Connection, id: i64) {
    if let Err(e) = conn.execute(
        "UPDATE inject_queue SET held_reason = NULL WHERE id = ?1",
        [id],
    ) {
        log::error!("inject_queue 清除 held 失败: {e}");
    }
}

/// 标记已发送（落 sent_at，行保留作审计痕迹）。
///
/// **F03 repair round 2 认领语义**：`sent_at` 与 `held_reason = NULL` 在同一条
/// UPDATE 原子落定——显式重试的 held 行只有在真正注入成功并落账时才解除 held。
/// 这样「注入成功但进程在 settle 前退出」的窗口里行仍是 held，重启后自动路径
/// 不会把它当 pending 重投（at-least-once 的已知窗口不因清 held 而扩大）。
///
/// F03 repair round 3：返回写入结果——落账失败必须上抛（调用方按未消费/强制保留
/// 处理），不得静默 log 后继续宣称已送达。
pub fn mark_sent_conn(conn: &Connection, id: i64, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE inject_queue SET sent_at = ?2, held_reason = NULL WHERE id = ?1",
        params![id, now],
    )
    .map(|_| ())
}

/// 标记失败（落 failed_reason，行保留作审计痕迹）。
///
/// **failed_reason 单向写，无「清 NULL」路径（M4 复核定案）**：INSERT（只建新行）/
/// `SET sent_at (+ held_reason=NULL)` / `SET failed_reason`（本函数，非 NULL 才算
/// pending 之外）/ `SET held_reason` / `SET held_reason = NULL`（测试/运维缝）/
/// DELETE——没有任何路径把既有行的 failed_reason 写回 NULL，失败行以 failed_reason
/// 非 NULL 永久留在表内，对一切 pending 消费方不可见（含周期兜底 sweep，同
/// [`PENDING_PREDICATE`] 口径），不存在重投。远端重试是**另入一行新行**（新自增 id，
/// failed_reason NULL）——按 content 而非 id 观察库表的快照 diff 会把重试新行误读为
/// 「失败行 failed_reason 被清空」（Mac 验收 §七-5 即此观察假象）。
///
/// F03 repair round 3：返回写入结果——失败状态也写不进去时必须上抛，由调用方把
/// item 加入进程内强制 held 集（否则 pending 行会被自动路径重新领取）。
pub fn mark_failed_conn(conn: &Connection, id: i64, reason: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE inject_queue SET failed_reason = ?2 WHERE id = ?1",
        params![id, reason],
    )
    .map(|_| ())
}

/// 撤回：仅当 id 属于 session_id 才删，返回是否删到
pub fn retract_conn(conn: &Connection, session_id: &str, id: i64) -> bool {
    matches!(
        conn.execute(
            "DELETE FROM inject_queue WHERE session_id = ?1 AND id = ?2",
            params![session_id, id],
        ),
        Ok(n) if n > 0
    )
}

/// 按 id 查单行（测试观察 sent_at / failed_reason 落库）
pub fn get_conn(conn: &Connection, id: i64) -> Option<QueueRow> {
    let sql = format!("SELECT {COLS} FROM inject_queue WHERE id = ?1");
    conn.query_row(&sql, [id], row_to_queue)
        .optional()
        .ok()
        .flatten()
}

/// distinct pending 会话列表（P2-5 启动对账/周期兜底用）。
/// **口径同源**：pending 谓词经 [`PENDING_PREDICATE`] 常量与 [`pending_for_session_conn`]
/// 物理同源（单一字符串常量，漂移不可能）；GROUP BY session_id + ORDER BY MIN(id)：
/// 按各会话最早入队行稳定排序（对账逐会话补投的确定性顺序）
pub fn pending_session_ids_conn(conn: &Connection) -> Vec<String> {
    let sql = format!(
        "SELECT session_id FROM inject_queue WHERE {PENDING_PREDICATE} GROUP BY session_id ORDER BY MIN(id) ASC"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        log::error!("inject_queue 查询 pending 会话列表失败（prepare）");
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
        log::error!("inject_queue 查询 pending 会话列表失败（query）");
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

/// pending 会话计数（P2-5 周期兜底的纯 SQL 门控——0 直接跳过，守宪法扫描预算）。
/// **口径同源**：pending 谓词经 [`PENDING_PREDICATE`] 常量与 [`pending_for_session_conn`]
/// 物理同源
pub fn count_pending_sessions_conn(conn: &Connection) -> i64 {
    let sql =
        format!("SELECT COUNT(DISTINCT session_id) FROM inject_queue WHERE {PENDING_PREDICATE}");
    conn.query_row(&sql, [], |r| r.get(0)).unwrap_or_else(|e| {
        log::error!("inject_queue 统计 pending 会话失败: {e}");
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn);
        conn
    }

    /// 入队返回自增 id，pending FIFO，队首 = 最小 id；跨会话互不可见
    #[test]
    fn enqueue_returns_id_and_pending_lists_in_order() {
        let c = mem();
        let a = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        let b = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-b", 1001);
        assert!(b > a, "自增 id 必须递增");
        let pending = pending_for_session_conn(&c, "s1");
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].content, "msg-a"); // FIFO
        assert_eq!(pending[1].content, "msg-b");
        assert_eq!(next_pending_conn(&c, "s1").unwrap().id, a);
        // 跨会话隔离：s2 看不到 s1 的队列
        assert!(pending_for_session_conn(&c, "s2").is_empty());
        assert_eq!(next_pending_conn(&c, "s2"), None);
    }

    /// mark_sent 后退出 pending，行保留且 sent_at 落库可观察
    #[test]
    fn mark_sent_removes_from_pending() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        mark_sent_conn(&c, id, 2000).unwrap();
        assert!(
            pending_for_session_conn(&c, "s1").is_empty(),
            "已发 行不得再出现在 pending"
        );
        assert_eq!(next_pending_conn(&c, "s1"), None);
        let row = get_conn(&c, id).expect("mark_sent 后行应保留（审计痕迹）");
        assert_eq!(row.sent_at, Some(2000));
        assert_eq!(row.failed_reason, None);
    }

    /// mark_failed 后退出 pending，failed_reason 落库可观察
    #[test]
    fn mark_failed_records_reason() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        mark_failed_conn(&c, id, "device offline").unwrap();
        assert!(
            pending_for_session_conn(&c, "s1").is_empty(),
            "已败 行不得再出现在 pending"
        );
        let row = get_conn(&c, id).expect("mark_failed 后行应保留（审计痕迹）");
        assert_eq!(row.failed_reason.as_deref(), Some("device offline"));
        assert_eq!(row.sent_at, None, "失败行不得带 sent_at");
    }

    /// 撤回只认属主会话：跨会话 id 删不到返回 false，同会话删到返回 true
    #[test]
    fn retract_only_own_session() {
        let c = mem();
        let id1 = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        let id2 = enqueue_conn(&c, "s2", "codex", "d1", "iPhone", "msg-b", 1001);
        // 跨会话撤回：拒绝且不误删
        assert!(!retract_conn(&c, "s2", id1), "s2 不得撤到 s1 的行");
        assert!(get_conn(&c, id1).is_some(), "跨会话撤回不得误删他人队列行");
        // 同会话撤回：删到
        assert!(retract_conn(&c, "s1", id1));
        assert!(get_conn(&c, id1).is_none());
        assert!(get_conn(&c, id2).is_some(), "他人行不受影响");
        // 重复撤回：已不存在，返回 false
        assert!(!retract_conn(&c, "s1", id1));
    }

    /// **F03 repair⑤：held 行持久可见、不参与 pending、阻塞后继队首**。
    /// - `visible_for_session_conn` 含 held（列表/点名操作可见）；
    /// - `pending_for_session_conn` / `next_pending_conn` 排除 held；
    /// - held 行在队首时 `next_pending_conn` 返回 None（**不得跳过它派 C**）；
    /// - `clear_held_conn` 后恢复 pending 与队首资格。
    #[test]
    fn held_row_is_visible_blocks_successor_and_clear_restores_pending() {
        let c = mem();
        let b = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-b", 1000);
        let cc = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-c", 1001);

        mark_held_conn(&c, b, "stop_unconfirmed").unwrap();
        assert!(
            pending_for_session_conn(&c, "s1").iter().all(|r| r.id != b),
            "held 行不属于 pending"
        );
        assert_eq!(
            next_pending_conn(&c, "s1"),
            None,
            "held 队首必须阻塞自动领取（不得跳过它返回 C）"
        );
        let visible = visible_for_session_conn(&c, "s1");
        assert_eq!(visible.len(), 2, "held + C 都必须可见");
        assert_eq!(visible[0].id, b);
        assert_eq!(visible[0].held_reason.as_deref(), Some("stop_unconfirmed"));
        assert_eq!(visible[1].id, cc);
        assert_eq!(visible[1].held_reason, None);

        // 保留不改 sent/failed（行仍在队列）
        let row = get_conn(&c, b).expect("held 行保留");
        assert_eq!(row.sent_at, None);
        assert_eq!(row.failed_reason, None);

        clear_held_conn(&c, b);
        assert_eq!(
            next_pending_conn(&c, "s1").map(|r| r.id),
            Some(b),
            "显式清 held 后恢复队首"
        );
        assert_eq!(
            get_conn(&c, b).and_then(|r| r.held_reason),
            None,
            "held_reason 已清"
        );
    }

    /// **F03 repair round 2②：mark_sent 必须原子清 held**（显式重试成功 = 认领）。
    #[test]
    fn mark_sent_atomically_clears_held() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "held then sent", 1000);
        mark_held_conn(&c, id, "stop_unconfirmed").unwrap();
        assert!(get_conn(&c, id).unwrap().held_reason.is_some());
        mark_sent_conn(&c, id, 2000).unwrap();
        let row = get_conn(&c, id).expect("行保留");
        assert_eq!(row.sent_at, Some(2000));
        assert_eq!(
            row.held_reason, None,
            "mark_sent 必须同一 UPDATE 清 held（认领后不再 held）"
        );
        assert!(
            visible_for_session_conn(&c, "s1").is_empty(),
            "sent 行不再可见"
        );
    }
}
