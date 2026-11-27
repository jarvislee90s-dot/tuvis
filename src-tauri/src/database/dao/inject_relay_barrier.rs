// 接力屏障 DAO（R02，2026-11-26 第二轮 review 修复）：每会话至多一行，
// 记录「本会话最近一次自动/显式派发的条目，其开启的回合尚未被观察到自然结束」。
//
// 为什么必须落库：`inject::queue` 的 [`TerminalGate`] 是进程内状态，进程重启即归零。
// 若 B 已派发并落账、但进程还没来得及观察 B 的回合起跑，重启后的启动对账会拿**同一个
// 可输入快照**把 C 也派出去（A 的自然终态被复用成第二次派发）。本表把这个「接力
// 待办」变成跨进程事实：重启后先恢复屏障，再决定能不能派后继。
//
// 状态机（phase ⊆ `awaiting_turn_start` / `awaiting_terminal`）：
// - `awaiting_turn_start`：B 已派发落账，尚未观察到 B 的回合起跑 → 自动路径一律
//   **不得派后继**（即使快照可输入）；
// - `awaiting_terminal`：已观察到 B 回合起跑（派发提交之后启动的扫描派生的运行
//   事件）→ 等 B 的自然终态（当前口径：可输入态 + 无编号选项对话框；Waiting 的
//   收紧属 R03）才允许派下一条。
//
// 清除（删除屏障）只有两条合法路径：
// 1. **自然终态放行后继**（`claim_terminal_for_auto` 成功 claim 后，原子地把旧屏障
//    改写为新条目 B' 的 `awaiting_turn_start`）；
// 2. 显式派发（send/jump）同样以「旧屏障 → 新条目 awaiting_turn_start」覆盖（不是
//    删除——用户显式动作也消费当前终态）。
//
// 因此本模块**不提供**公开的「按 id 删除」；`delete_barrier_conn` 只给单元测试与
// 「行已被撤回/删除」的对账清理用（见 `inject::queue` 的清理点）。
use rusqlite::{params, Connection, OptionalExtension};

/// `phase` 取值：B 已派发落账，尚未观察到它的回合起跑。
pub const PHASE_AWAITING_TURN_START: &str = "awaiting_turn_start";
/// `phase` 取值：已观察到 B 的回合起跑，等它的自然终态。
pub const PHASE_AWAITING_TERMINAL: &str = "awaiting_terminal";

/// 屏障行（`session_id` 是主键，调用方通常按会话读）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayBarrier {
    pub session_id: String,
    /// 被屏障保护的条目 id（A 派出的是它；后继必须等它的回合结束）
    pub item_id: i64,
    /// [`PHASE_AWAITING_TURN_START`] / [`PHASE_AWAITING_TERMINAL`]
    pub phase: String,
    /// 派发提交时的扫描纪元边界（F01：只有更晚启动的扫描派生的事件才算证据）
    pub dispatch_scan_epoch: i64,
    /// 最后写入的墙钟毫秒（只作运维观察）
    pub updated_at: i64,
}

const COLS: &str = "session_id, item_id, phase, dispatch_scan_epoch, updated_at";

fn row_to_barrier(row: &rusqlite::Row) -> rusqlite::Result<RelayBarrier> {
    Ok(RelayBarrier {
        session_id: row.get(0)?,
        item_id: row.get(1)?,
        phase: row.get(2)?,
        dispatch_scan_epoch: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

/// 读某会话的屏障行（None = 无在途接力，正常放行首条终态）。
pub fn get_barrier_conn(conn: &Connection, session_id: &str) -> Option<RelayBarrier> {
    let sql = format!("SELECT {COLS} FROM inject_relay_barriers WHERE session_id = ?1");
    conn.query_row(&sql, [session_id], row_to_barrier)
        .optional()
        .ok()
        .flatten()
}

/// 读全部屏障行（启动恢复/运维观察用；按 session_id 排序保证确定性）。
///
/// **两处消费方**：① `inject::queue::restore_barriers_from_store`（`spawn_flush_loop`
/// 启动对账前的批量恢复——重启后必须在首个 reconcile 之前把屏障灌进内存闸门，否则
/// 对账会在同一个可输入快照上把后继派出去）；② 测试与诊断面。
pub fn all_barriers_conn(conn: &Connection) -> Vec<RelayBarrier> {
    let sql = format!("SELECT {COLS} FROM inject_relay_barriers ORDER BY session_id ASC");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        log::error!("inject_relay_barriers 查询失败（prepare）");
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], row_to_barrier) else {
        log::error!("inject_relay_barriers 查询失败（query）");
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

/// 写入/覆盖屏障（upsert）：一次派发落账后 → `(item_id, awaiting_turn_start)`。
///
/// 幂等语义：同一会话重复写会覆盖为**最新的派发**（这正是我们要的——每次派发都
/// 重新建立对「该条回合」的等待；旧屏障若还在，说明旧条目已被显式动作越过）。
pub fn upsert_barrier_conn(
    conn: &Connection,
    session_id: &str,
    item_id: i64,
    phase: &str,
    dispatch_scan_epoch: i64,
    updated_at: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO inject_relay_barriers
             (session_id, item_id, phase, dispatch_scan_epoch, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(session_id) DO UPDATE SET
             item_id = excluded.item_id,
             phase = excluded.phase,
             dispatch_scan_epoch = excluded.dispatch_scan_epoch,
             updated_at = excluded.updated_at",
        params![session_id, item_id, phase, dispatch_scan_epoch, updated_at],
    )?;
    Ok(())
}

/// **条件推进**：仅当该会话存在 `phase = awaiting_turn_start` 的屏障，且事件所属扫描
/// 的纪元**严格晚于**屏障记录的派发提交边界时，把 phase 改为 `awaiting_terminal`。
/// 否则一行不写。
///
/// 为什么带纪元条件（F01 语义下沉到存储层）：运行事件只有在「派发提交之后启动的扫描」
/// 里看到才成立。注入前/注入中启动的扫描（纪元 ≤ 边界）派生的事件不得把屏障提前推进
/// 到 `awaiting_terminal`——那会让后继在该条回合尚未起跑时被放过（同一自然终态被复用
/// 成第二次派发）。此条件同时天然满足「同一 item」：下一次派发有自己的（更晚的）边界。
///
/// 返回是否真的推进（false = 没有匹配行，调用方无需处理）。
pub fn mark_barrier_turn_started_conn(
    conn: &Connection,
    session_id: &str,
    event_scan_epoch: i64,
    updated_at: i64,
) -> rusqlite::Result<bool> {
    let affected = conn.execute(
        "UPDATE inject_relay_barriers
            SET phase = ?3, updated_at = ?4
          WHERE session_id = ?1 AND phase = ?2 AND dispatch_scan_epoch < ?5",
        params![
            session_id,
            PHASE_AWAITING_TURN_START,
            PHASE_AWAITING_TERMINAL,
            updated_at,
            event_scan_epoch
        ],
    )?;
    Ok(affected > 0)
}

/// 删除屏障（**只在「被屏障保护的行已不存在」的对账清理，以及单测**中使用）。
///
/// 生产放行后继**不走删除**：`claim_terminal_for_auto` 成功后会立刻 upsert 新屏障
/// （旧屏障被覆盖成新条目的 `awaiting_turn_start`），这样「放行 C」与「C 的屏障」
/// 是同一次写，不存在「删了但新屏障没落」的窗口。
pub fn delete_barrier_conn(conn: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    let affected = conn.execute(
        "DELETE FROM inject_relay_barriers WHERE session_id = ?1",
        [session_id],
    )?;
    Ok(affected > 0)
}

/// 删除**指向某条已不存在行**的屏障（撤回/编辑/失败结算后的对账清理）。
///
/// 只删 `item_id` 匹配的那一行：若期间已建立指向新条目的屏障，不能被这次清理误删。
pub fn delete_barrier_for_item_conn(
    conn: &Connection,
    session_id: &str,
    item_id: i64,
) -> rusqlite::Result<bool> {
    let affected = conn.execute(
        "DELETE FROM inject_relay_barriers WHERE session_id = ?1 AND item_id = ?2",
        params![session_id, item_id],
    )?;
    Ok(affected > 0)
}

/// **自然终态放行后继的原子替换**：一次事务内 `DELETE` 该会话旧屏障 + `INSERT`
/// 新条目的屏障（通常 `phase = awaiting_turn_start`）。
///
/// 为什么必须原子：放行 C 与「C 的屏障」是**同一次写**。若分成「先删旧屏障、再写新
/// 屏障」两次提交，进程在两步之间崩溃就会留下「无屏障」——重启后 C 的回合起跑还没
/// 被观察到，后继 D 又能在同一快照上被派出去（正是 R02 要消灭的缺陷形态）。
///
/// 用 `unchecked_transaction`（`&Connection` 而非 `&mut Connection`）：调用方在
/// `DeviceStore::with` 的短临界区内只做 SQL，事务自提交/回滚，无嵌套事务。失败时
/// 事务整体回滚（旧屏障保留在原状），调用方按「仍按进程内闸门放行」处置——行已有
/// R01 的 `dispatch_reserved_at` 占位保护，不会双投。
pub fn replace_barrier_for_terminal_claim_conn(
    conn: &Connection,
    session_id: &str,
    new_item_id: i64,
    phase: &str,
    dispatch_scan_epoch: i64,
    updated_at: i64,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM inject_relay_barriers WHERE session_id = ?1",
        [session_id],
    )?;
    tx.execute(
        "INSERT INTO inject_relay_barriers
             (session_id, item_id, phase, dispatch_scan_epoch, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            session_id,
            new_item_id,
            phase,
            dispatch_scan_epoch,
            updated_at
        ],
    )?;
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn);
        conn
    }

    /// 新库建表即存在；无行时读到 None
    #[test]
    fn missing_barrier_is_none() {
        let c = mem();
        assert_eq!(get_barrier_conn(&c, "s1"), None);
        assert!(all_barriers_conn(&c).is_empty());
    }

    /// upsert 建立屏障；重复 upsert 覆盖为最新派发（item/phase/epoch 全部刷新）
    #[test]
    fn upsert_overwrites_with_latest_dispatch() {
        let c = mem();
        upsert_barrier_conn(&c, "s1", 7, PHASE_AWAITING_TURN_START, 10, 1000).unwrap();
        let b = get_barrier_conn(&c, "s1").expect("屏障已写入");
        assert_eq!(b.item_id, 7);
        assert_eq!(b.phase, PHASE_AWAITING_TURN_START);
        assert_eq!(b.dispatch_scan_epoch, 10);
        assert_eq!(b.updated_at, 1000);

        // 下一次派发（显式动作越过旧屏障）覆盖为新条目
        upsert_barrier_conn(&c, "s1", 9, PHASE_AWAITING_TURN_START, 20, 2000).unwrap();
        let b = get_barrier_conn(&c, "s1").unwrap();
        assert_eq!(b.item_id, 9);
        assert_eq!(b.phase, PHASE_AWAITING_TURN_START);
        assert_eq!(b.dispatch_scan_epoch, 20);
        assert_eq!(b.updated_at, 2000);
        assert_eq!(all_barriers_conn(&c).len(), 1, "每会话至多一行");
    }

    /// 条件推进：phase 必须为 awaiting_turn_start，且事件纪元必须**严格大于**屏障
    /// 记录的派发提交边界；任一条不满足都一行不改（防旧事件推进、防重复推进）。
    #[test]
    fn advance_requires_phase_and_epoch_after_boundary() {
        let c = mem();
        upsert_barrier_conn(&c, "s1", 7, PHASE_AWAITING_TURN_START, 10, 1000).unwrap();

        // 旧事件（纪元 10 == 边界，注入完成前启动的扫描）→ 不推进
        assert!(!mark_barrier_turn_started_conn(&c, "s1", 10, 1500).unwrap());
        // 更旧的事件同理
        assert!(!mark_barrier_turn_started_conn(&c, "s1", 9, 1500).unwrap());
        assert_eq!(
            get_barrier_conn(&c, "s1").unwrap().phase,
            PHASE_AWAITING_TURN_START
        );

        // 严格晚于边界 → 推进（边界保持派发提交当时的原值，后续判定继续用它）
        assert!(mark_barrier_turn_started_conn(&c, "s1", 11, 1500).unwrap());
        let b = get_barrier_conn(&c, "s1").unwrap();
        assert_eq!(b.phase, PHASE_AWAITING_TERMINAL);
        assert_eq!(b.dispatch_scan_epoch, 10, "边界不得被推进事件改写");
        assert_eq!(b.updated_at, 1500);

        // 已是 awaiting_terminal → 再次推进（from=awaiting_turn_start）不生效
        assert!(!mark_barrier_turn_started_conn(&c, "s1", 12, 1600).unwrap());
        assert_eq!(get_barrier_conn(&c, "s1").unwrap().updated_at, 1500);
        // 无屏障的会话 → 不建行（不得凭空造屏障）
        assert!(!mark_barrier_turn_started_conn(&c, "s-other", 99, 1700).unwrap());
        assert_eq!(get_barrier_conn(&c, "s-other"), None);
    }

    /// 删除只认 (session_id, item_id)：已改指新条目的屏障不得被旧清理误删
    #[test]
    fn delete_requires_item_match() {
        let c = mem();
        upsert_barrier_conn(&c, "s1", 7, PHASE_AWAITING_TERMINAL, 10, 1000).unwrap();
        assert!(!delete_barrier_for_item_conn(&c, "s1", 8).unwrap());
        assert!(get_barrier_conn(&c, "s1").is_some(), "不匹配不得删");
        assert!(delete_barrier_for_item_conn(&c, "s1", 7).unwrap());
        assert_eq!(get_barrier_conn(&c, "s1"), None);
        // 全删（会话级清理）幂等
        assert!(!delete_barrier_conn(&c, "s1").unwrap());
    }

    /// CHECK 约束挡住非法 phase（schema 防线）
    #[test]
    fn illegal_phase_is_rejected() {
        let c = mem();
        assert!(
            upsert_barrier_conn(&c, "s1", 7, "bogus_phase", 10, 1000).is_err(),
            "未知 phase 必须被 CHECK 拒绝"
        );
        assert_eq!(get_barrier_conn(&c, "s1"), None);
    }

    /// 自然终态放行：一次事务内把旧屏障替换为新条目的 awaiting_turn_start。
    /// 语义 = 「放行 C」与「C 的屏障」同一次写（没有「删了但新屏障没落」的窗口）。
    #[test]
    fn replace_barrier_is_delete_plus_insert() {
        let c = mem();
        // 无旧屏障的会话同样可用（等价 upsert）
        replace_barrier_for_terminal_claim_conn(&c, "s1", 9, PHASE_AWAITING_TURN_START, 12, 2000)
            .unwrap();
        let b = get_barrier_conn(&c, "s1").unwrap();
        assert_eq!(b.item_id, 9);
        assert_eq!(b.phase, PHASE_AWAITING_TURN_START);
        assert_eq!(b.dispatch_scan_epoch, 12);

        // 有旧屏障：被完整替换（item/phase/epoch/updated_at 全刷新）
        upsert_barrier_conn(&c, "s1", 7, PHASE_AWAITING_TERMINAL, 10, 1000).unwrap();
        replace_barrier_for_terminal_claim_conn(&c, "s1", 11, PHASE_AWAITING_TURN_START, 20, 3000)
            .unwrap();
        let b = get_barrier_conn(&c, "s1").unwrap();
        assert_eq!(b.item_id, 11);
        assert_eq!(b.phase, PHASE_AWAITING_TURN_START);
        assert_eq!(b.dispatch_scan_epoch, 20);
        assert_eq!(b.updated_at, 3000);
        assert_eq!(all_barriers_conn(&c).len(), 1, "每会话仍至多一行");

        // 非法 phase 必须连同删除一起回滚（旧屏障不得丢）
        assert!(
            replace_barrier_for_terminal_claim_conn(&c, "s1", 13, "bogus_phase", 30, 4000).is_err(),
            "非法 phase 必须被 CHECK 拒绝"
        );
        let b = get_barrier_conn(&c, "s1").expect("失败必须整体回滚（旧屏障仍在）");
        assert_eq!(b.item_id, 11, "回滚后旧屏障原样保留");
        assert_eq!(b.updated_at, 3000);
    }
}
