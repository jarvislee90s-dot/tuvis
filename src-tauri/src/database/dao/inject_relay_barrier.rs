// 接力屏障 DAO（R02，2026-11-26 第二轮 review 修复；修复轮次 1 加两阶段提交 +
// 进程代际）：每会话至多一行，记录「本会话最近一次自动/显式派发的条目，其开启的
// 回合尚未被观察到自然结束」。
//
// 为什么必须落库：`inject::queue` 的 [`TerminalGate`] 是进程内状态，进程重启即归零。
// 若 B 已派发并落账、但进程还没来得及观察 B 的回合起跑，重启后的启动对账会拿**同一个
// 可输入快照**把 C 也派出去（A 的自然终态被复用成第二次派发）。本表把这个「接力
// 待办」变成跨进程事实：重启后先恢复屏障，再决定能不能派后继。
//
// ## 两阶段提交（修复轮次 1）
//
// 行有两个写点，用 `committed` 区分：
// 1. **占位预写**（`committed = 0`，`claim` 成功、正文写入之前）：写 `item_id` /
//    `agent_type` / `phase = awaiting_turn_start` / `epoch = claim_epoch` /
//    `boot_id = 当前进程代际`。写失败必须**拒绝 claim**（零出站）——否则重启后
//    既没有数量化证据、也没有屏障，C 会被派出去。
// 2. **提交**（`committed = 1`，正文写入成功之后）：同一行 upsert，刷新 epoch 与
//    boot_id。此后的失败处置是 `HeldReserved`（保留 `dispatch_reserved_at`，
//    行不可被后继领取，重启后队首仍是 reserved 行 → 阻塞）。
//
// 为什么不能只写一次：`committed = 0` 的行可能对应「正文压根没写进去」的失败尝试，
// 不能当「回合已起跑」的证据；`committed = 1` 才是「消息确实进了宿主」。
//
// ## 状态机（phase ⊆ `awaiting_turn_start` / `awaiting_terminal`）
// - `awaiting_turn_start`：B 已派发落账（committed=1）或处于占位预写（committed=0），
//   尚未观察到 B 的回合起跑 → 自动路径一律**不得派后继**（即使快照可输入）；
// - `awaiting_terminal`：已观察到 B 回合起跑 → 等 B 的自然终态（当前口径：可输入态 +
//   无编号选项对话框；Waiting 的收紧属 R03）才允许派下一条。
//
// ## 进程代际（`boot_id`）
// 扫描纪元在**每个进程内**从 0 开始计数，跨进程比较无意义。因此推进条件写成：
// `boot_id <> 当前 boot` → 新进程的任意一次扫描都算「提交之后」；同代才严格比较
// `epoch > 屏障 epoch`。旧行的空串 boot 自然落进「异代」分支（保守放行推进），
// 但它同时 `committed = 0`，推进条件要求 `committed = 1`，所以旧行只得停滞——不会
// 提前放行后继。
//
// ## 清除（删除屏障）的合法路径
// 1. **自然终态放行后继**（`claim` 成功后原子替换为新条目的占位预写）；
// 2. 显式派发（send/jump）同样以「旧屏障 → 新条目占位预写 → 提交」覆盖；
// 3. **撤回**（`retract_with_barrier_conn`：行与屏障同一个事务删除——屏障失去对象）；
// 4. `delete_barrier_conn` 仅给单测/诊断面。
use rusqlite::{params, Connection, OptionalExtension};

/// `phase` 取值：B 已派发落账，尚未观察到它的回合起跑。
pub const PHASE_AWAITING_TURN_START: &str = "awaiting_turn_start";
/// `phase` 取值：已观察到 B 的回合起跑，等它的自然终态。
pub const PHASE_AWAITING_TERMINAL: &str = "awaiting_terminal";

/// `committed` 取值：占位预写（正文尚未提交）。
pub const COMMITTED_PLACEHOLDER: i64 = 0;
/// `committed` 取值：正文已提交。
pub const COMMITTED_CONFIRMED: i64 = 1;

/// 屏障行（`session_id` 是主键，调用方通常按会话读）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayBarrier {
    pub session_id: String,
    /// 被屏障保护的条目 id（A 派出的是它；后继必须等它的回合结束）
    pub item_id: i64,
    /// [`PHASE_AWAITING_TURN_START`] / [`PHASE_AWAITING_TERMINAL`]
    pub phase: String,
    /// claim/提交时的扫描纪元边界（F01：同代进程里只有更晚启动的扫描派生的事件
    /// 才算证据）
    pub dispatch_scan_epoch: i64,
    /// 被保护条目的工具标识（事件归属校验：同 session_id 不同工具的事件不得推进）
    pub agent_type: String,
    /// 写入该行的进程代际（`inject::queue::process_boot_id`）
    pub boot_id: String,
    /// [`COMMITTED_PLACEHOLDER`] = 占位预写；[`COMMITTED_CONFIRMED`] = 正文已提交
    pub committed: i64,
    /// 本次派发目标进程 pid（R03-3 / Major 1）。0 = 不可核验 → 推进/放行一律拒绝。
    pub target_pid: i64,
    /// 「正文提交之前」观测到的回合起跑证据（扫描纪元）。提交时决定初始 phase 后清空
    /// （见 [`commit_barrier_conn`]）。`None` = 尚无提交前证据。
    pub pending_turn_epoch: Option<i64>,
    /// 最后写入的墙钟毫秒（只作运维观察）
    pub updated_at: i64,
    /// 放行本条之前所消费的真实前序 turn；缺失时不得自动放行。
    pub previous_turn_id: Option<String>,
    /// 本条实际开启的 turn；只有同源 dispatch 关联能绑定。
    pub target_turn_id: Option<String>,
    /// 正文提交前已观察到的本条 turn，提交时原子消费。
    pub pending_turn_id: Option<String>,
    /// 宿主/接入通道身份；空串表示旧行或不可核验。
    pub source_channel: String,
    /// 宿主回连到本地派发动作的关联 ID，不由 PID/扫描纪元推导。
    pub dispatch_action_id: String,
}

const COLS: &str = "session_id, item_id, phase, dispatch_scan_epoch, agent_type, boot_id, committed, target_pid, pending_turn_epoch, updated_at, previous_turn_id, target_turn_id, pending_turn_id, source_channel, dispatch_action_id";

fn row_to_barrier(row: &rusqlite::Row) -> rusqlite::Result<RelayBarrier> {
    Ok(RelayBarrier {
        session_id: row.get(0)?,
        item_id: row.get(1)?,
        phase: row.get(2)?,
        dispatch_scan_epoch: row.get(3)?,
        agent_type: row.get(4)?,
        boot_id: row.get(5)?,
        committed: row.get(6)?,
        target_pid: row.get(7)?,
        pending_turn_epoch: row.get(8)?,
        updated_at: row.get(9)?,
        previous_turn_id: row.get(10)?,
        target_turn_id: row.get(11)?,
        pending_turn_id: row.get(12)?,
        source_channel: row.get(13)?,
        dispatch_action_id: row.get(14)?,
    })
}

/// 读某会话的屏障行，**保留 DB 错误**（None = 无在途接力）。
///
/// 生产路径（claim 判定 / 水合）一律用本函数：读失败必须当作「状态未知」而**不是**
/// 「无屏障」——把读失败当无屏障会在重启后放过后继。调用方据此回 Deferred 且不得
/// 置 `hydrated`（下次重试）。
pub fn try_get_barrier_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<Option<RelayBarrier>> {
    let sql = format!("SELECT {COLS} FROM inject_relay_barriers WHERE session_id = ?1");
    conn.query_row(&sql, [session_id], row_to_barrier)
        .optional()
}

/// 读某会话的屏障行（吞掉 DB 错误的便利版本；**只给单测与诊断面**）。
///
/// 生产路径不得用它：读失败被压成 None 等价于「无屏障」，会掩盖重启后的提前派发。
pub fn get_barrier_conn(conn: &Connection, session_id: &str) -> Option<RelayBarrier> {
    try_get_barrier_conn(conn, session_id).ok().flatten()
}

/// 读全部屏障行（启动恢复/运维观察用；按 session_id 排序保证确定性）。
///
/// 两处消费方：① `inject::queue::restore_barriers_from_store`（`spawn_flush_loop`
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

/// 写入/覆盖屏障（upsert）。**测试与诊断面**：生产写点用
/// [`claim_barrier_placeholder_conn`]（占位预写）与 [`commit_barrier_conn`]（提交）。
///
/// 幂等语义：同一会话重复写会覆盖为**最新的派发**。
///
/// `allow(clippy::too_many_arguments)`：一行 8 个业务字段，传结构体会让 DAO 侧多一层
/// 拷贝/校验；测试夹具列要求逐字段显式写出（哪个字段写错要一眼可见），故保持扁平。
#[allow(clippy::too_many_arguments)]
pub fn upsert_barrier_conn(
    conn: &Connection,
    session_id: &str,
    item_id: i64,
    phase: &str,
    dispatch_scan_epoch: i64,
    agent_type: &str,
    boot_id: &str,
    committed: i64,
    target_pid: i64,
    updated_at: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO inject_relay_barriers
             (session_id, item_id, phase, dispatch_scan_epoch, agent_type, boot_id, committed, target_pid, pending_turn_epoch, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9)
         ON CONFLICT(session_id) DO UPDATE SET
             item_id = excluded.item_id,
             phase = excluded.phase,
             dispatch_scan_epoch = excluded.dispatch_scan_epoch,
             agent_type = excluded.agent_type,
             boot_id = excluded.boot_id,
             committed = excluded.committed,
             target_pid = excluded.target_pid,
             updated_at = excluded.updated_at",
        params![
            session_id,
            item_id,
            phase,
            dispatch_scan_epoch,
            agent_type,
            boot_id,
            committed,
            target_pid,
            updated_at
        ],
    )?;
    Ok(())
}

/// **claim 预写（两阶段提交的第一阶段）**：单事务 `DELETE` 该会话旧屏障 + `INSERT`
/// 新条目的 `(awaiting_turn_start, committed = 0)`。
///
/// 原子性要求：放行 C 与「C 的屏障」必须是同一次写。若分两次提交，进程在两步之间
/// 崩溃会留下「无屏障」——重启后 C 的回合起跑还没被观察到，后继 D 又能在同一快照上
/// 被派出去（正是 R02 要消灭的缺陷形态）。
///
/// **写失败 = 拒绝 claim**：调用方必须把本函数的 `Err` 当作「本次不得出站」处理
/// （Deferred），不能退化成「仅进程内闸门生效」——重启后那条记忆就没了。
///
/// `allow(clippy::too_many_arguments)`：与 [`upsert_barrier_conn`] 同口径——一行
/// 业务字段 + 测试夹具列要求逐字段显式写出（哪个字段写错要一眼可见）。
#[allow(clippy::too_many_arguments)]
pub fn claim_barrier_placeholder_conn(
    conn: &Connection,
    session_id: &str,
    item_id: i64,
    agent_type: &str,
    dispatch_scan_epoch: i64,
    boot_id: &str,
    target_pid: i64,
    updated_at: i64,
) -> rusqlite::Result<()> {
    claim_barrier_placeholder_with_relay_conn(
        conn,
        session_id,
        item_id,
        agent_type,
        dispatch_scan_epoch,
        boot_id,
        target_pid,
        updated_at,
        None,
        "",
        "",
    )
}

/// 生产专用：占位同时持久化前序 turn、通道与本次 dispatch 关联。
#[allow(clippy::too_many_arguments)]
pub fn claim_barrier_placeholder_with_relay_conn(
    conn: &Connection,
    session_id: &str,
    item_id: i64,
    agent_type: &str,
    dispatch_scan_epoch: i64,
    boot_id: &str,
    target_pid: i64,
    updated_at: i64,
    previous_turn_id: Option<&str>,
    source_channel: &str,
    dispatch_action_id: &str,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM inject_relay_barriers WHERE session_id = ?1",
        [session_id],
    )?;
    tx.execute(
        "INSERT INTO inject_relay_barriers
             (session_id, item_id, phase, dispatch_scan_epoch, agent_type, boot_id, committed, target_pid, pending_turn_epoch, updated_at, previous_turn_id, target_turn_id, pending_turn_id, source_channel, dispatch_action_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10, NULL, NULL, ?11, ?12)",
        params![
            session_id,
            item_id,
            PHASE_AWAITING_TURN_START,
            dispatch_scan_epoch,
            agent_type,
            boot_id,
            COMMITTED_PLACEHOLDER,
            target_pid,
            updated_at,
            previous_turn_id,
            source_channel,
            dispatch_action_id,
        ],
    )?;
    tx.commit()
}

/// **提交（两阶段提交的第二阶段）**：正文写入成功后把同一行置 `committed = 1`，
/// 并刷新 epoch / boot / updated_at。
///
/// 若行已不存在（被撤回等），`INSERT` 会重建它——这是有意的：正文已经进了宿主，
/// 屏障必须存在，否则后继会被提前派出。写失败必须被调用方当作真失败
/// （`HeldReserved`），不能只记日志。
///
/// `allow(clippy::too_many_arguments)`：同 [`upsert_barrier_conn`]（逐字段显式写出）。
#[allow(clippy::too_many_arguments)]
pub fn commit_barrier_conn(
    conn: &Connection,
    session_id: &str,
    item_id: i64,
    agent_type: &str,
    dispatch_scan_epoch: i64,
    boot_id: &str,
    target_pid: i64,
    updated_at: i64,
) -> rusqlite::Result<()> {
    // **修复轮次 5（Important 1）：同一事务里读「提交前起跑证据」→ 决定初始 phase。**
    //
    // `pending_turn_epoch > commit_epoch` 表示该条回合在正文提交**之前**就已经起跑
    // （提交前观测到、且比提交时刻的扫描边界更晚）→ 直接落 `awaiting_terminal`
    // （不必再等一个「提交之后」的运行事件，否则可能永远等不到 → 卡死）。
    // 随后清空 `pending_turn_epoch`（证据已消费）。
    let tx = conn.unchecked_transaction()?;
    let pending: Option<(Option<i64>, Option<String>)> = tx
        .query_row(
            "SELECT pending_turn_epoch, pending_turn_id FROM inject_relay_barriers WHERE session_id = ?1",
            [session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (pending_epoch, pending_turn_id) = pending.unwrap_or((None, None));
    let phase = if pending_turn_id.is_some() || pending_epoch.unwrap_or(0) > dispatch_scan_epoch {
        PHASE_AWAITING_TERMINAL
    } else {
        PHASE_AWAITING_TURN_START
    };
    tx.execute(
        "INSERT INTO inject_relay_barriers
             (session_id, item_id, phase, dispatch_scan_epoch, agent_type, boot_id, committed, target_pid, pending_turn_epoch, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9)
         ON CONFLICT(session_id) DO UPDATE SET
             item_id = excluded.item_id,
             phase = excluded.phase,
             dispatch_scan_epoch = excluded.dispatch_scan_epoch,
             agent_type = excluded.agent_type,
             boot_id = excluded.boot_id,
             committed = excluded.committed,
             target_pid = excluded.target_pid,
             target_turn_id = COALESCE(pending_turn_id, target_turn_id),
             pending_turn_epoch = NULL,
             pending_turn_id = NULL,
             updated_at = excluded.updated_at",
        params![
            session_id,
            item_id,
            phase,
            dispatch_scan_epoch,
            agent_type,
            boot_id,
            COMMITTED_CONFIRMED,
            target_pid,
            updated_at
        ],
    )?;
    tx.commit()
}

/// 用同源 dispatch + turn + channel 绑定本条真实回合。PID/epoch 只作辅助校验，
/// 绝不能替代 `origin_action_id`。首张可核对帧（运行或终态）都可完成绑定。
#[allow(clippy::too_many_arguments)]
pub fn bind_relay_turn_conn(
    conn: &Connection,
    session_id: &str,
    agent_type: &str,
    turn_id: &str,
    source_channel: &str,
    origin_action_id: &str,
    event_scan_epoch: i64,
    _current_boot_id: &str,
    current_pid: i64,
    updated_at: i64,
) -> rusqlite::Result<bool> {
    if turn_id.is_empty()
        || source_channel.is_empty()
        || origin_action_id.is_empty()
        || current_pid <= 0
    {
        return Ok(false);
    }
    let placeholder = conn.execute(
        "UPDATE inject_relay_barriers
            SET pending_turn_id = ?2,
                pending_turn_epoch = MAX(COALESCE(pending_turn_epoch, 0), ?3),
                updated_at = ?4
          WHERE session_id = ?1
            AND agent_type = ?5
            AND committed = ?6
            AND phase = ?7
            AND target_turn_id IS NULL
            AND (previous_turn_id IS NULL OR previous_turn_id <> ?2)
            AND source_channel = ?8
            AND dispatch_action_id = ?9
            AND target_pid = ?10",
        params![
            session_id,
            turn_id,
            event_scan_epoch,
            updated_at,
            agent_type,
            COMMITTED_PLACEHOLDER,
            PHASE_AWAITING_TURN_START,
            source_channel,
            origin_action_id,
            current_pid,
        ],
    )?;
    let confirmed = conn.execute(
        "UPDATE inject_relay_barriers
            SET phase = ?2, target_turn_id = ?3, pending_turn_id = NULL,
                pending_turn_epoch = NULL, updated_at = ?4
          WHERE session_id = ?1
            AND agent_type = ?5
            AND committed = ?6
            AND phase = ?7
            AND target_turn_id IS NULL
            AND (previous_turn_id IS NULL OR previous_turn_id <> ?3)
            AND source_channel = ?8
            AND dispatch_action_id = ?9
            AND target_pid = ?10",
        params![
            session_id,
            PHASE_AWAITING_TERMINAL,
            turn_id,
            updated_at,
            agent_type,
            COMMITTED_CONFIRMED,
            PHASE_AWAITING_TURN_START,
            source_channel,
            origin_action_id,
            current_pid,
        ],
    )?;
    Ok(placeholder > 0 || confirmed > 0)
}

/// **条件推进**：把 `awaiting_turn_start`（且 `committed = 1`、`agent_type` 匹配）的
/// 屏障推进到 `awaiting_terminal`。否则一行不写。
///
/// 推进条件（两个分支都要 `committed = 1`）：
/// - **异代**（`boot_id <> 当前 boot`）：新进程的任意一次扫描都启动于旧进程写屏障
///   之后 → 直接可推进（`epoch` 跨进程不可比）；
/// - **同代**：仍要求 `epoch > 屏障 epoch`（F01 语义：注入前/注入中启动的扫描派生
///   的事件不得把屏障提前推进）。
///
/// 返回是否真的推进（false = 没有匹配行，调用方无需处理）。
#[cfg(test)]
pub fn mark_barrier_turn_started_conn(
    conn: &Connection,
    session_id: &str,
    agent_type: &str,
    event_scan_epoch: i64,
    current_boot_id: &str,
    current_pid: i64,
    updated_at: i64,
) -> rusqlite::Result<bool> {
    // **修复轮次 5（Important 1）：`committed = 0` 时只记证据，不推进 phase。**
    //
    // 形态：正文写入可能耗时（Esc + 等停 + 注入），期间新扫描已看到该条回合起跑。
    // 若不记下来，提交后屏障只知道「提交时刻」，这条真实起跑证据就丢了 → 屏障停在
    // awaiting_turn_start，后继永久卡死（评审 Important 1）。
    // 记进 `pending_turn_epoch`（取最大值），由 `commit_barrier_conn` 在**同一事务**
    // 里读出来决定初始 phase，随即清空。
    // **R03-3（Major 1）**：`current_pid <= 0`（事件路径拿不到当前快照 pid）= 不可
    // 核验；与屏障 `target_pid` 不符（宿主改绑/重连）= 旧进程证据——两者都
    // **不写、不推进**（保守：宁可停用自动接力）。
    if current_pid <= 0 {
        return Ok(false);
    }
    let placeholder = conn.execute(
        "UPDATE inject_relay_barriers
            SET pending_turn_epoch = MAX(COALESCE(pending_turn_epoch, 0), ?2), updated_at = ?3
          WHERE session_id = ?1
            AND agent_type = ?4
            AND committed = ?5
            AND target_pid = ?6
            AND ?2 > 0",
        params![
            session_id,
            event_scan_epoch,
            updated_at,
            agent_type,
            COMMITTED_PLACEHOLDER,
            current_pid
        ],
    )?;
    let affected = conn.execute(
        "UPDATE inject_relay_barriers
            SET phase = ?2, updated_at = ?3
          WHERE session_id = ?1
            AND agent_type = ?4
            AND phase = ?5
            AND committed = ?6
            AND target_pid = ?7
            AND (boot_id <> ?8 OR dispatch_scan_epoch < ?9)",
        params![
            session_id,
            PHASE_AWAITING_TERMINAL,
            updated_at,
            agent_type,
            PHASE_AWAITING_TURN_START,
            COMMITTED_CONFIRMED,
            current_pid,
            current_boot_id,
            event_scan_epoch
        ],
    )?;
    // 返回「本次是否有实质推进或记录」——两段任一命中即为 true（调用方只看日志）。
    Ok(affected > 0 || placeholder > 0)
}

/// **把本次 claim 的占位提升为「已消费」**（修复轮次 3）：`committed: 0 → 1`，
/// 同时把 `dispatch_scan_epoch` 写成**提升时刻**的扫描纪元、`boot_id` 刷新为当前
/// 进程代际。
///
/// 用于两条「正文确定未写入」的收口：
/// - `settle` 的 `Failed` 分支（注入失败/确认失败）；
/// - `note_dispatch_aborted`（中止）——若那次写失败，由 settle 补做（本条幂等）。
///
/// 为什么不删除：这次尝试已消费当前自然终态（D24 语义），屏障必须继续挡住后继，
/// 直到观察到**下一次**真实回合起跑。若删掉，重启后的启动对账会拿同一个可输入
/// 快照把后继派出去。
///
/// 为什么必须同时改 epoch：若沿用 claim 时的旧边界，注入期间启动的扫描
/// （epoch 在 claim 与结算之间）满足 `epoch > claim_epoch` → 会把这个「正文未写入」
/// 的占位推进到 `awaiting_terminal`，随后后继被放出去。用结算时刻的 epoch 后，
/// 那些旧扫描一律 `≤ 边界` 被拒，只有结算之后才启动的扫描（真正观测到下一回合）
/// 才能推进——**可恢复，不永久停滞**。
///
/// 条件 `item_id = ?2 AND committed = 0`：已提交的屏障（正文已在宿主里）与指向其它
/// 条目的屏障一律不动。返回是否真的写到了那一行。
pub fn promote_own_placeholder_conn(
    conn: &Connection,
    session_id: &str,
    item_id: i64,
    dispatch_scan_epoch: i64,
    current_boot_id: &str,
    updated_at: i64,
) -> rusqlite::Result<bool> {
    let affected = conn.execute(
        "UPDATE inject_relay_barriers
            SET committed = ?3,
                dispatch_scan_epoch = ?4,
                boot_id = ?5,
                updated_at = ?6
          WHERE session_id = ?1 AND item_id = ?2 AND committed = ?7",
        params![
            session_id,
            item_id,
            COMMITTED_CONFIRMED,
            dispatch_scan_epoch,
            current_boot_id,
            updated_at,
            COMMITTED_PLACEHOLDER
        ],
    )?;
    Ok(affected > 0)
}

/// 删除屏障（**只在「被屏障保护的行已不存在」的对账清理，以及单测**中使用）。
///
/// 生产放行后继**不走删除**：claim 成功后会立刻原子替换为新条目的占位预写，这样
/// 「放行 C」与「C 的屏障」是同一次写，不存在「删了但新屏障没落」的窗口。撤回走
/// [`retract_with_barrier_conn`]（同事务删行 + 删屏障）。
pub fn delete_barrier_conn(conn: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    let affected = conn.execute(
        "DELETE FROM inject_relay_barriers WHERE session_id = ?1",
        [session_id],
    )?;
    Ok(affected > 0)
}

/// 删除**指向某条已不存在行**的屏障（对账清理用）。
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

/// **撤回 = 删队列行 + 删屏障，同一事务**。
///
/// 为什么必须原子：屏障指向被撤回的行时，它永远无法被推进（那条回合不会起跑）——
/// 该会话的自动接力会永久停滞。分成两次写则留下「行没了但屏障还在」的窗口（崩溃
/// 即永久停滞）。只删 `item_id` 匹配的屏障：期间若屏障已改指新条目，不得误删。
///
/// 返回 false = 队列行不存在（前查后竞态被他人删走），此时不动屏障。
pub fn retract_with_barrier_conn(
    conn: &Connection,
    session_id: &str,
    item_id: i64,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    // 预检后可能发生认领；在删除屏障的同一事务里再次检查冻结与托管身份。
    if !super::inject_queue::retract_checked_conn(&tx, session_id, item_id)? {
        // 行已不在：不提交任何屏障变更（回滚是个空操作）
        drop(tx);
        return Ok(false);
    }
    tx.execute(
        "DELETE FROM inject_relay_barriers WHERE session_id = ?1 AND item_id = ?2",
        params![session_id, item_id],
    )?;
    tx.commit()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn
    }

    /// 夹具：写一条已提交屏障
    fn seed(c: &Connection, sid: &str, item_id: i64, boot: &str, epoch: i64) {
        claim_barrier_placeholder_conn(c, sid, item_id, "claude", epoch, boot, 4242, 1000).unwrap();
        commit_barrier_conn(c, sid, item_id, "claude", epoch, boot, 4242, 1100).unwrap();
    }

    /// 新库建表即存在；无行时读到 None
    #[test]
    fn missing_barrier_is_none() {
        let c = mem();
        assert_eq!(get_barrier_conn(&c, "s1"), None);
        assert!(try_get_barrier_conn(&c, "s1").unwrap().is_none());
        assert!(all_barriers_conn(&c).is_empty());
    }

    /// claim 预写：committed=0、phase=awaiting_turn_start、带 agent_type/boot_id
    #[test]
    fn claim_writes_placeholder() {
        let c = mem();
        claim_barrier_placeholder_conn(&c, "s1", 7, "claude", 10, "boot-A", 4242, 1000).unwrap();
        let b = try_get_barrier_conn(&c, "s1")
            .unwrap()
            .expect("预写必须落库");
        assert_eq!(b.item_id, 7);
        assert_eq!(b.phase, PHASE_AWAITING_TURN_START);
        assert_eq!(b.dispatch_scan_epoch, 10);
        assert_eq!(b.agent_type, "claude");
        assert_eq!(b.boot_id, "boot-A");
        assert_eq!(b.committed, COMMITTED_PLACEHOLDER);
    }

    /// claim 预写替换旧屏障（DELETE + INSERT 同事务），且失败时整体回滚
    #[test]
    fn claim_replaces_previous_barrier_atomically() {
        let c = mem();
        seed(&c, "s1", 7, "boot-A", 5);
        claim_barrier_placeholder_conn(&c, "s1", 9, "codex", 6, "boot-A", 4242, 1200).unwrap();
        let b = try_get_barrier_conn(&c, "s1").unwrap().unwrap();
        assert_eq!(b.item_id, 9, "旧屏障被替换");
        assert_eq!(b.agent_type, "codex");
        assert_eq!(b.committed, COMMITTED_PLACEHOLDER);
        assert_eq!(all_barriers_conn(&c).len(), 1, "每会话至多一行");

        // 非法 phase 不在参数里（预写恒 awaiting_turn_start），改用 CHECK 之外的失败：
        // 用 boot_id NOT NULL 约束验证事务回滚（agent_type 传 NULL 不可行——参数是 &str），
        // 这里直接验证「替换成功即旧行消失」，回滚语义由 retract 用例覆盖。
    }

    /// 推进：必须 committed=1 + agent_type 匹配 + （异代 或 同代 epoch 更大）
    #[test]
    fn advance_requires_committed_agent_match_and_epoch() {
        let c = mem();
        // 占位预写（committed=0）**不得推进 phase**（任何 boot 都不行）；修复轮次 5 起
        // 该事件会被记进 `pending_turn_epoch`（返回值 true = 记录了证据），故这里断言
        // 的是「phase 未变」而不是返回值。
        claim_barrier_placeholder_conn(&c, "s1", 7, "claude", 10, "boot-A", 4242, 1000).unwrap();
        mark_barrier_turn_started_conn(&c, "s1", "claude", 11, "boot-A", 4242, 1500).unwrap();
        mark_barrier_turn_started_conn(&c, "s1", "claude", 11, "boot-B", 4242, 1500).unwrap();
        let placeholder = try_get_barrier_conn(&c, "s1").unwrap().unwrap();
        assert_eq!(
            placeholder.phase, PHASE_AWAITING_TURN_START,
            "占位阶段永不推进 phase（只记 pending 证据）"
        );
        assert_eq!(placeholder.committed, COMMITTED_PLACEHOLDER);

        // 提交后可推进；同代仍需 epoch 严格更大。
        // 换一个**没有提交前证据**的会话（s1 已有 pending=11，提交会直接落
        // awaiting_terminal——见 `commit_uses_pending_epoch_to_choose_initial_phase`）。
        claim_barrier_placeholder_conn(&c, "s2", 8, "claude", 10, "boot-A", 4242, 1000).unwrap();
        commit_barrier_conn(&c, "s2", 8, "claude", 10, "boot-A", 4242, 1100).unwrap();
        assert!(
            !mark_barrier_turn_started_conn(&c, "s2", "claude", 10, "boot-A", 4242, 1500).unwrap()
        );
        assert!(
            !mark_barrier_turn_started_conn(&c, "s2", "claude", 9, "boot-A", 4242, 1500).unwrap()
        );
        // 工具不匹配 → 不推进（同 session_id 不同工具的事件）
        assert!(
            !mark_barrier_turn_started_conn(&c, "s2", "codex", 99, "boot-A", 4242, 1500).unwrap()
        );
        assert!(
            mark_barrier_turn_started_conn(&c, "s2", "claude", 11, "boot-A", 4242, 1500).unwrap()
        );
        let b = try_get_barrier_conn(&c, "s2").unwrap().unwrap();
        assert_eq!(b.phase, PHASE_AWAITING_TERMINAL);
        assert_eq!(b.dispatch_scan_epoch, 10, "边界不得被推进事件改写");
        assert_eq!(b.updated_at, 1500);

        // 已是 awaiting_terminal → 再次推进不生效
        assert!(
            !mark_barrier_turn_started_conn(&c, "s2", "claude", 12, "boot-A", 4242, 1600).unwrap()
        );
        assert_eq!(
            try_get_barrier_conn(&c, "s2").unwrap().unwrap().updated_at,
            1500
        );
        // 无屏障的会话 → 不建行
        assert!(
            !mark_barrier_turn_started_conn(&c, "s-other", "claude", 99, "boot-A", 4242, 1700)
                .unwrap()
        );
        assert!(try_get_barrier_conn(&c, "s-other").unwrap().is_none());
    }

    /// 异代：新进程的任意一次扫描（哪怕 epoch 更小/为 0）都可推进
    #[test]
    fn advance_on_different_boot_ignores_epoch() {
        let c = mem();
        seed(&c, "s1", 7, "boot-A", 50);
        assert!(
            mark_barrier_turn_started_conn(&c, "s1", "claude", 0, "boot-B", 4242, 1500).unwrap()
        );
        assert_eq!(
            try_get_barrier_conn(&c, "s1").unwrap().unwrap().phase,
            PHASE_AWAITING_TERMINAL
        );
    }

    /// 删除只认 (session_id, item_id)：已改指新条目的屏障不得被旧清理误删
    #[test]
    fn delete_requires_item_match() {
        let c = mem();
        seed(&c, "s1", 7, "boot-A", 10);
        assert!(!delete_barrier_for_item_conn(&c, "s1", 8).unwrap());
        assert!(get_barrier_conn(&c, "s1").is_some(), "不匹配不得删");
        assert!(delete_barrier_for_item_conn(&c, "s1", 7).unwrap());
        assert_eq!(get_barrier_conn(&c, "s1"), None);
        // 全删（会话级清理）幂等
        assert!(!delete_barrier_conn(&c, "s1").unwrap());
    }

    #[test]
    fn retract_rechecks_hold_before_deleting_barrier() {
        let c = mem();
        let id = crate::database::dao::inject_queue::enqueue_conn(
            &c, "s1", "claude", "d", "dev", "pending", 1000,
        );
        seed(&c, "s1", id, "boot-A", 10);
        c.execute(
            "UPDATE inject_queue SET dispatch_hold = 'unknown' WHERE id = ?1",
            [id],
        )
        .unwrap();
        assert!(!retract_with_barrier_conn(&c, "s1", id).unwrap());
        assert!(crate::database::dao::inject_queue::get_conn(&c, id).is_some());
        assert!(get_barrier_conn(&c, "s1").is_some());
    }

    /// 撤回：删行 + 删屏障同一事务；只删 item_id 匹配的屏障；行不存在时不动屏障
    #[test]
    fn retract_deletes_row_and_matching_barrier() {
        let c = mem();
        crate::database::schema::init(&c).unwrap();
        let id = crate::database::dao::inject_queue::enqueue_conn(
            &c,
            "s1",
            "claude",
            "d",
            "dev",
            "被保护",
            1000,
        );
        seed(&c, "s1", id, "boot-A", 10);
        assert!(retract_with_barrier_conn(&c, "s1", id).unwrap());
        assert!(crate::database::dao::inject_queue::get_conn(&c, id).is_none());
        assert!(get_barrier_conn(&c, "s1").is_none(), "屏障随行一起删");

        // 屏障指向别的 item → 撤回该行不得删那条屏障
        let other = crate::database::dao::inject_queue::enqueue_conn(
            &c,
            "s1",
            "claude",
            "d",
            "dev",
            "另一条",
            1000,
        );
        seed(&c, "s1", 999, "boot-A", 10);
        assert!(retract_with_barrier_conn(&c, "s1", other).unwrap());
        assert!(
            get_barrier_conn(&c, "s1").is_some(),
            "屏障指向 999，不得被撤回另一条时误删"
        );

        // 行不存在 → false，屏障不动
        assert!(!retract_with_barrier_conn(&c, "s1", 123456).unwrap());
        assert!(get_barrier_conn(&c, "s1").is_some());
    }

    /// **修复轮次 5（Important 1）：`committed=0` 时推进只记 `pending_turn_epoch`**，
    /// 不改 phase；取最大值（重复/更旧的事件不倒退）。
    #[test]
    fn advance_on_placeholder_records_pending_epoch_only() {
        let c = mem();
        claim_barrier_placeholder_conn(&c, "s1", 7, "claude", 10, "boot-A", 4242, 1000).unwrap();
        assert!(
            mark_barrier_turn_started_conn(&c, "s1", "claude", 11, "boot-A", 4242, 1500).unwrap()
        );
        let b = try_get_barrier_conn(&c, "s1").unwrap().unwrap();
        assert_eq!(b.pending_turn_epoch, Some(11), "证据必须记入 pending");
        assert_eq!(b.phase, PHASE_AWAITING_TURN_START, "占位阶段不得推进 phase");
        assert_eq!(b.committed, COMMITTED_PLACEHOLDER);

        // 更旧的证据不倒退
        assert!(
            mark_barrier_turn_started_conn(&c, "s1", "claude", 9, "boot-A", 4242, 1600).unwrap()
        );
        assert_eq!(
            try_get_barrier_conn(&c, "s1")
                .unwrap()
                .unwrap()
                .pending_turn_epoch,
            Some(11),
            "pending 取最大值"
        );
        // 工具不匹配 → 不记录
        assert!(
            !mark_barrier_turn_started_conn(&c, "s1", "codex", 20, "boot-A", 4242, 1700).unwrap()
        );
        assert_eq!(
            try_get_barrier_conn(&c, "s1")
                .unwrap()
                .unwrap()
                .pending_turn_epoch,
            Some(11)
        );
    }

    /// **修复轮次 5：提交时若 `pending_turn_epoch > commit_epoch` → 初始 phase 直接
    /// `awaiting_terminal`，并清空 pending**；否则仍 `awaiting_turn_start`。
    #[test]
    fn commit_uses_pending_epoch_to_choose_initial_phase() {
        // ① pending(11) > commit(10) → awaiting_terminal
        let c = mem();
        claim_barrier_placeholder_conn(&c, "s1", 7, "claude", 10, "boot-A", 4242, 1000).unwrap();
        mark_barrier_turn_started_conn(&c, "s1", "claude", 11, "boot-A", 4242, 1100).unwrap();
        commit_barrier_conn(&c, "s1", 7, "claude", 10, "boot-A", 4242, 1200).unwrap();
        let b = try_get_barrier_conn(&c, "s1").unwrap().unwrap();
        assert_eq!(
            b.phase, PHASE_AWAITING_TERMINAL,
            "提交前到达的起跑证据必须让初始 phase 直接是 awaiting_terminal"
        );
        assert_eq!(b.pending_turn_epoch, None, "证据消费后必须清空");
        assert_eq!(b.committed, COMMITTED_CONFIRMED);
        assert_eq!(b.dispatch_scan_epoch, 10, "边界仍是提交采样值");

        // ② 无 pending → awaiting_turn_start
        let c2 = mem();
        claim_barrier_placeholder_conn(&c2, "s2", 9, "claude", 10, "boot-A", 4242, 1000).unwrap();
        commit_barrier_conn(&c2, "s2", 9, "claude", 10, "boot-A", 4242, 1200).unwrap();
        assert_eq!(
            try_get_barrier_conn(&c2, "s2").unwrap().unwrap().phase,
            PHASE_AWAITING_TURN_START
        );

        // ③ pending(10) 不 > commit(10) → awaiting_turn_start（严格大于才提前）
        let c3 = mem();
        claim_barrier_placeholder_conn(&c3, "s3", 11, "claude", 10, "boot-A", 4242, 1000).unwrap();
        mark_barrier_turn_started_conn(&c3, "s3", "claude", 10, "boot-A", 4242, 1100).unwrap();
        commit_barrier_conn(&c3, "s3", 11, "claude", 10, "boot-A", 4242, 1200).unwrap();
        assert_eq!(
            try_get_barrier_conn(&c3, "s3").unwrap().unwrap().phase,
            PHASE_AWAITING_TURN_START,
            "pending == commit 不提前（严格大于）"
        );
    }

    /// **修复轮次 5：claim 预写会清空上一轮的 `pending_turn_epoch`**（新派发不继承旧证据）。
    #[test]
    fn claim_clears_stale_pending_epoch() {
        let c = mem();
        claim_barrier_placeholder_conn(&c, "s1", 7, "claude", 10, "boot-A", 4242, 1000).unwrap();
        mark_barrier_turn_started_conn(&c, "s1", "claude", 11, "boot-A", 4242, 1100).unwrap();
        assert_eq!(
            try_get_barrier_conn(&c, "s1")
                .unwrap()
                .unwrap()
                .pending_turn_epoch,
            Some(11)
        );
        claim_barrier_placeholder_conn(&c, "s1", 9, "claude", 20, "boot-A", 4242, 1300).unwrap();
        let b = try_get_barrier_conn(&c, "s1").unwrap().unwrap();
        assert_eq!(b.item_id, 9);
        assert_eq!(b.pending_turn_epoch, None, "新派发不得继承旧证据");
    }

    #[test]
    fn r02_followup_binding_requires_same_origin_and_survives_commit() {
        let conn = mem();
        claim_barrier_placeholder_with_relay_conn(
            &conn,
            "s-relay-origin",
            9,
            "claude",
            10,
            "boot-A",
            4242,
            1000,
            Some("turn-A"),
            "fixture-cli",
            "dispatch-B",
        )
        .unwrap();
        assert!(bind_relay_turn_conn(
            &conn,
            "s-relay-origin",
            "claude",
            "turn-B",
            "fixture-cli",
            "dispatch-B",
            11,
            "boot-A",
            4242,
            1100,
        )
        .unwrap());
        let pending = get_barrier_conn(&conn, "s-relay-origin").unwrap();
        assert_eq!(pending.phase, PHASE_AWAITING_TURN_START);
        assert_eq!(pending.pending_turn_id.as_deref(), Some("turn-B"));
        commit_barrier_conn(
            &conn,
            "s-relay-origin",
            9,
            "claude",
            10,
            "boot-A",
            4242,
            1200,
        )
        .unwrap();
        let bound = get_barrier_conn(&conn, "s-relay-origin").unwrap();
        assert_eq!(bound.phase, PHASE_AWAITING_TERMINAL);
        assert_eq!(bound.target_turn_id.as_deref(), Some("turn-B"));
        assert_eq!(bound.pending_turn_id, None);

        assert!(!bind_relay_turn_conn(
            &conn,
            "s-relay-origin",
            "claude",
            "turn-X",
            "fixture-cli",
            "dispatch-B",
            12,
            "boot-A",
            4242,
            1300,
        )
        .unwrap());
        assert_eq!(
            get_barrier_conn(&conn, "s-relay-origin").unwrap(),
            bound,
            "已绑定 B 后不得被同通道 X 重绑"
        );
        assert!(!bind_relay_turn_conn(
            &conn,
            "s-relay-origin",
            "claude",
            "turn-other",
            "fixture-cli",
            "somebody-else",
            12,
            "boot-A",
            4242,
            1300,
        )
        .unwrap());
    }

    /// CHECK 约束挡住非法 phase（schema 防线）
    #[test]
    fn illegal_phase_is_rejected() {
        let c = mem();
        assert!(
            upsert_barrier_conn(
                &c,
                "s1",
                7,
                "bogus_phase",
                10,
                "claude",
                "boot-A",
                COMMITTED_CONFIRMED,
                4242,
                1000
            )
            .is_err(),
            "未知 phase 必须被 CHECK 拒绝"
        );
        assert_eq!(get_barrier_conn(&c, "s1"), None);
    }

    /// commit 在行不存在时会重建（正文已进宿主，屏障必须存在）
    #[test]
    fn commit_recreates_missing_row() {
        let c = mem();
        commit_barrier_conn(&c, "s1", 7, "claude", 10, "boot-A", 4242, 1100).unwrap();
        let b = try_get_barrier_conn(&c, "s1").unwrap().unwrap();
        assert_eq!(b.committed, COMMITTED_CONFIRMED);
        assert_eq!(b.phase, PHASE_AWAITING_TURN_START);
    }
}
