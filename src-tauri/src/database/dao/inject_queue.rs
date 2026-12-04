// 注入队列表 DAO（M7）：每会话 FIFO 待发消息账本
// （jumped 死列已删，P3 Task 7：该表未随任何发布版出库，直接改定义免迁移；
// 插队语义走 flush_given 的 jump 入参 + 审计 action=jump，不需要列）
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// SELECT 列清单（顺序与 row_to_queue 对齐）
const COLS: &str = "id, session_id, agent_type, device_id, device_name, content, enqueued_at, sent_at, failed_reason, held_reason, dispatch_reserved_at, dispatch_token, recovery_reason";

/// pending 谓词单源（sent_at / failed_reason / held_reason / dispatch_reserved_at /
/// recovery_reason 全空 = 可自动派发）：flush 循环 / 扫表 / 启动对账共用本常量。
/// - F03 起 held 行不是 pending——自动路径永不领取，直到用户显式重试（清 held）或撤回/编辑；
/// - R01 起 `dispatch_reserved_at` 非 NULL 的行（正文写入前已占位）也不是 pending
///   ——进程在「占位后、落账前」退出时重启不得把它当未派发重投；
///   `recovery_reason` 非 NULL（可能已发送/待核对）同理。
const PENDING_PREDICATE: &str = "sent_at IS NULL AND failed_reason IS NULL AND held_reason IS NULL AND dispatch_reserved_at IS NULL AND recovery_reason IS NULL";

/// 可见谓词（队列列表/点名操作共用）：未发送未失败 = 仍在队列（**含 held /
/// reserved / recovery**）。这些行必须持久可见（返回 state + reason），并保留
/// 撤回/编辑入口；reserved/recovery 行不得被自动路径领取。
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
        dispatch_reserved_at: row.get(10)?,
        dispatch_token: row.get(11)?,
        recovery_reason: row.get(12)?,
    })
}

/// 队列行：sent_at / failed_reason 均为空 = 仍在队列（held_reason /
/// dispatch_reserved_at / recovery_reason 任一非空 = 已被保留/占位/待核对，
/// 不可自动派发）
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
    /// R01：派发占位时间戳（非 NULL = 正文写入前已持久化占位，自动路径不得重领）
    pub dispatch_reserved_at: Option<i64>,
    /// R01：占位**所有权 token**（与 `dispatch_reserved_at` 同批写入；结算必须带同一
    /// token 才能释放——CAS 输家不得清掉赢家的占位）
    pub dispatch_token: Option<String>,
    /// R01：恢复原因码（非 NULL = 可能已发送/结果待人工核对，如 sent_persist_failed；
    /// 自动路径不得领取，普通 jump 必须被挡住）
    pub recovery_reason: Option<String>,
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

/// **C04 / C-6**：某会话**指定工具**的仍在队列行（pending + held），FIFO。
///
/// 为什么必须带工具：会话 id 只在工具内唯一，队列行本身携带 `agent_type`。跨工具
/// 同 id 时按裸 `session_id` 查询会把两个工具的待发行混在一起——列表混列、位次
/// （`position`）把别人的行也算进来、点名操作（jump/retract）能点到别的工具的队
/// 列项。端点侧一律走本函数；内部投递路径（按 `(session_id, agent_type)` 复核目标）
/// 继续用 [`visible_for_session_conn`]。
pub fn visible_for_session_tool_conn(
    conn: &Connection,
    session_id: &str,
    agent_type: &str,
) -> Vec<QueueRow> {
    let sql = format!(
        "SELECT {COLS} FROM inject_queue WHERE session_id = ?1 AND agent_type = ?2 AND {VISIBLE_PREDICATE} ORDER BY id ASC"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        log::error!("inject_queue 查询 visible（工具范围）失败（prepare）");
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![session_id, agent_type], row_to_queue) else {
        log::error!("inject_queue 查询 visible（工具范围）失败（query）");
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

/// **C04 / C-6**：按 `(session_id, agent_type, item_id)` 取一条仍在队列的行。
///
/// 点名操作（jump / retract）的单行归属核验：同 id 不同工具的队列行不得被点中。
/// `None` = 该会话该工具下没有这条可见行（含「行属于别的工具」）。
pub fn visible_item_scoped_conn(
    conn: &Connection,
    session_id: &str,
    agent_type: &str,
    item_id: i64,
) -> Option<QueueRow> {
    let sql = format!(
        "SELECT {COLS} FROM inject_queue WHERE id = ?1 AND session_id = ?2 AND agent_type = ?3 AND {VISIBLE_PREDICATE}"
    );
    conn.query_row(&sql, params![item_id, session_id, agent_type], row_to_queue)
        .optional()
        .ok()
        .flatten()
}

/// 队首：该会话最小 id 的**仍在队列**行；若它是 held / reserved / recovery 行 →
/// `None`（阻塞）。
///
/// F03 顺序纪律：held 行会阻塞该会话的自动接力，**不得跳过它去派后继 C**（那会
/// 破坏 FIFO 并让「用户还没处理的消息」被后一条绕过）。自动路径拿到 `None` 即
/// Deferred；用户显式重试/撤回/编辑才解除。
///
/// R01 同理：`dispatch_reserved_at` / `recovery_reason` 非 NULL 的行（本进程占位后
/// 崩溃遗留 / 可能已发送待核对）同样阻塞后继——C 必须等 B 被人工处置（撤回/编辑）
/// 或成功认领，绝不越过。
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
        Some(row)
            if row.held_reason.is_none()
                && row.dispatch_reserved_at.is_none()
                && row.recovery_reason.is_none() =>
        {
            Some(row)
        }
        _ => None,
    }
}

/// **C04 / C-6**：工具范围队首——该会话**该工具**最小 id 的仍在队列行。
///
/// 为什么需要：`next_pending_conn` 按裸 `session_id` 取队首。同 id 不同工具并存时，
/// 另一个工具的队首会被领走并投递（它的行、它的会话——但由本工具页面的发送动作
/// 触发，属于跨工具错误派发），本工具的消息则被**跨工具队头阻塞**。投递路径知道
/// 来源工具时必须走本函数；`(id, tool)` 下的 held/reserved/recovery 语义与
/// [`next_pending_conn`] 完全一致。
pub fn next_pending_for_tool_conn(
    conn: &Connection,
    session_id: &str,
    agent_type: &str,
) -> Option<QueueRow> {
    let sql = format!(
        "SELECT {COLS} FROM inject_queue WHERE session_id = ?1 AND agent_type = ?2 AND {VISIBLE_PREDICATE} ORDER BY id ASC LIMIT 1"
    );
    let head: Option<QueueRow> = conn
        .query_row(&sql, params![session_id, agent_type], row_to_queue)
        .optional()
        .ok()
        .flatten();
    match head {
        Some(row)
            if row.held_reason.is_none()
                && row.dispatch_reserved_at.is_none()
                && row.recovery_reason.is_none() =>
        {
            Some(row)
        }
        _ => None,
    }
}

/// **C04 / C-6**：pending 会话的 `(session_id, agent_type)` 对（自动接力作用域）。
///
/// 自动接力按会话串行、但**归属必须落到工具**：只回 id 会让扫表/对账把同 id 另一
/// 工具的队首当成待投对象。每对按该对最小行 id 升序（与原「按会话首次出现序」
/// 同口径）。
pub fn pending_session_targets_conn(conn: &Connection) -> Vec<(String, String)> {
    let sql = format!(
        "SELECT session_id, agent_type FROM inject_queue WHERE {PENDING_PREDICATE} GROUP BY session_id, agent_type ORDER BY MIN(id) ASC"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        log::error!("inject_queue 查询 pending 会话目标失败（prepare）");
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    else {
        log::error!("inject_queue 查询 pending 会话目标失败（query）");
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

/// 释放派发占位（R01）：`dispatch_reserved_at` / `dispatch_token` 归 NULL。
///
/// **只允许在「已证明没有正文写进终端」的收口调用**：Held（全部证据门早退）、
/// Failed（注入返回 Err）、Deferred/Suspended（未投递）。占位释放后该行恢复
/// pending 资格（held_reason 非空时仍被 held 挡住，符合预期）。
///
/// **所有权约束（R01 修复轮 1，Critical）**：必须带**本次认领返回的 token**，
/// UPDATE 上带 `dispatch_token = ?token` 条件。CAS 输家（`Ok(false)`）调用本函数时
/// 条件是「本次 token」而库里是赢家的 token → 受影响 0 行，**不会清掉赢家的占位**
/// （赢家可能已经写入正文；清掉它 = 重启后重发）。返回是否真的释放（false = 不是
/// 本次占位，调用方不得据此改写行状态）。
///
/// Sent / Submitted 不走本函数——`mark_sent_conn` 原子清三列；`mark_recovery_conn`
/// 保留占位时间戳作审计证据（行已被 recovery 挡住，语义不受影响）。
pub fn release_dispatch_reserved_conn(
    conn: &Connection,
    id: i64,
    token: &str,
) -> rusqlite::Result<bool> {
    let affected = conn.execute(
        "UPDATE inject_queue SET dispatch_reserved_at = NULL, dispatch_token = NULL \
         WHERE id = ?1 AND dispatch_token = ?2",
        params![id, token],
    )?;
    if affected == 0 {
        // 不是本次占位（CAS 输家 / 已被他方结算）：保守不动，如实回报
        log::warn!(
            "inject_queue 占位释放被跳过（item={id}）：token 不匹配（非本次认领，不动占位）"
        );
    }
    Ok(affected > 0)
}

/// 标记保留（F03 硬门）：held_reason 非 NULL。
///
/// **不写 sent_at / failed_reason**——行仍在队列（visible），但不参与任何自动派发
/// （PENDING_PREDICATE 排除 held）。返回错误供 settle 如实上报（禁止把「held 写失败」
/// 回执成「保留成功」）。
///
/// **R01**：同一条 UPDATE 原子清**本次**占位（`dispatch_token = ?token`）——Held 的
/// 全部产出路径都在正文写入之前（含 R01 占位失败自身），占位必须随 Held 一起解除，
/// 否则行会永远停在 reserved 而用户无法显式重试。
///
/// **所有权约束（R01 修复轮 1，Critical）**：只有 token 匹配时才清占位；写 held_reason
/// 本身不受 token 限制（held 是「本行状态」而非「本次派发状态」，无 token 的旧调用面
/// ——夹具、F03 早期路径——仍要能标 held）。`token = None` 表示「不涉及占位所有权」。
pub fn mark_held_conn(
    conn: &Connection,
    id: i64,
    reason: &str,
    token: Option<&str>,
) -> rusqlite::Result<()> {
    match token {
        // **原子转换（R01 修复轮 2，Critical）**：held_reason 与占位释放必须在
        // 同一条 UPDATE 里、且带 `dispatch_token = ?token` 条件。
        //
        // 为什么不能拆两步（上一版写法）：先无条件写 held_reason、再按 token 清占位，
        // 若第二条匹配 0 行（token 已被他人结算清掉），held_reason 已经写进了
        // **别人的行**，属于越权改状态。合成一条：要么「本次确实拥有该占位」
        // （reason 与释放一起落定），要么一行都不写。
        //
        // 影响 0 行时返回 `Err(QueryReturnedNoRows)`：调用方（settle）必须据此走
        // 保守兜底，而不是宣称「已保留成功」。
        Some(token) => {
            let affected = conn.execute(
                "UPDATE inject_queue SET held_reason = ?2, dispatch_reserved_at = NULL, \
                 dispatch_token = NULL WHERE id = ?1 AND dispatch_token = ?3",
                params![id, reason, token],
            )?;
            if affected == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            Ok(())
        }
        // **无主版本**：只允许「未占位」的行。无 token 意味着调用方不声明任何占位
        // 所有权（夹具 / 认领前路径），此时若行被别人占着，写 held_reason 就是越权。
        None => {
            let affected = conn.execute(
                "UPDATE inject_queue SET held_reason = ?2, dispatch_reserved_at = NULL, \
                 dispatch_token = NULL WHERE id = ?1 AND dispatch_reserved_at IS NULL",
                params![id, reason],
            )?;
            if affected == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            Ok(())
        }
    }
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

/// **占位即认领（R01）**：`dispatch_reserved_at` 非 NULL。
///
/// **必须在正文写入之前调用并确认落库**（调用方 `inject::queue` 在全部 Held/停止
/// 证据门之后、第一次终端写入之前 reserve）。落库成功后该行退出 pending：
/// - 自动路径（事件臂/扫表/启动对账）不再领取；
/// - 进程若在「占位后、落账前」崩溃/被杀，重启后该行仍是 reserved（不可重发）。
///
/// **CAS 语义（不是幂等 upsert）**：只在 `dispatch_reserved_at IS NULL`（且未发送/
/// 未失败）时写入。返回 `Ok(false)` = 未占到（行已不在、已发送/失败、或已被另一次
/// 派发占位）——调用方**必须零写入停止**并让位：已占位的情形可能是「另一次派发正在
/// 进行」或「上次派发崩溃留下的占位」，两种都必须保留占位证据，绝不能当成
/// 「可以再写一次正文」。
///
/// **谓词必须与 [`PENDING_PREDICATE`] 完全一致（R01 修复轮 1，Important 1）**：
/// 早先版本只查 reserved/sent/failed，于是能认领 **held** 与 **recovery** 行——
/// held 行被自动路径认领 = 绕过用户显式重试；recovery 行被认领 = 对「可能已发送」
/// 的消息再写一次正文（本任务要禁止的双发）。故 CAS 现在是五项全空
/// （sent / failed / held / reserved / recovery）。
///
/// 失败（`Err`）= SQL 层故障 → 调用方按 `reserve_persist_failed` 收口（正文零写入）。
/// 返回 `Ok(Some(token))` = 本次认领成功（token 是占位所有权，结算必须带它）；
/// `Ok(None)` = 未占到（行不满足完整 pending 谓词 / 行不存在）。
pub fn claim_dispatch_reserved_conn(
    conn: &Connection,
    id: i64,
    now: i64,
) -> rusqlite::Result<Option<String>> {
    let token = format!("{}-{:032x}", now, rand::random::<u128>());
    let affected = conn.execute(
        "UPDATE inject_queue SET dispatch_reserved_at = ?2, dispatch_token = ?3 \
         WHERE id = ?1 AND sent_at IS NULL AND failed_reason IS NULL \
         AND held_reason IS NULL AND dispatch_reserved_at IS NULL \
         AND recovery_reason IS NULL",
        params![id, now, token],
    )?;
    Ok(if affected > 0 { Some(token) } else { None })
}

/// **显式重试 held 行的认领（R01 修复轮 1，Important 1）**：把 `held_reason`
/// 从**调用方观察到的那一个值**原子转换为「本次占位 + held 清空」。
///
/// 为什么必须单独一条 SQL：通用 CAS 的谓词是完整 pending 谓词（held 必须为空），
/// 所以它**拒绝** held 行——这正是我们要的（自动路径绝不能认领 held）。但用户显式
/// 重试 held 行必须保留，于是走这条「核对原 held 值 → 原子转换」的路径：
/// - 谓词带 `held_reason = ?expected`（CAS）：期间若他人已改写 held（另一轮重试
///   把原因换成别的）、或行已被发送/失败/占位/置 recovery，转换失败 → 零副作用；
/// - **不先清 held 再占位**（那会把行短暂暴露成 pending，自动路径可能插进来领走）；
/// - recovery 非空的行一律不允许（正文可能已写入，见 [`mark_recovery_conn`]）。
///
/// 返回 `Ok(Some(token))` = 本次认领成功；`Ok(None)` = 未占到（让位，零副作用）。
pub fn claim_dispatch_reserved_from_held_conn(
    conn: &Connection,
    id: i64,
    expected_held_reason: &str,
    now: i64,
) -> rusqlite::Result<Option<String>> {
    let token = format!("{}-{:032x}", now, rand::random::<u128>());
    let affected = conn.execute(
        "UPDATE inject_queue SET held_reason = NULL, dispatch_reserved_at = ?2, \
         dispatch_token = ?3 \
         WHERE id = ?1 AND held_reason = ?4 AND sent_at IS NULL \
         AND failed_reason IS NULL AND dispatch_reserved_at IS NULL \
         AND recovery_reason IS NULL",
        params![id, now, token, expected_held_reason],
    )?;
    Ok(if affected > 0 { Some(token) } else { None })
}

/// 标记恢复（R01）：`recovery_reason` 非 NULL，行保持可见但退出 pending。
///
/// 语义 = **正文可能已写入**（或已投递未确认）但状态落账失败 → 结果待人工核对。
/// 只允许显式撤回/编辑或人工核对后新建；自动路径永不领取，普通 jump 也被挡住
/// （跨重启有效——这是与旧「进程内 forced-held」的关键差别）。
///
/// 与 `mark_held_conn` 分列：held = 未写入正文（可显式重试原硬门）；
/// recovery = 可能已发送（严禁重试）。混用会让前端文案与守卫语义错位。
///
/// **所有权约束（R01 修复轮 1）**：带本次认领 token 时只写自己的占位行
/// （`dispatch_token = ?token`）；`None` = 不校验归属（历史行/夹具）。写入成功返回
/// `true`；返回 `false` 表示「行不是本次占位的」（此时不能谎称 recovery 已落库，
/// 调用方须走进程内兜底）。
pub fn mark_recovery_conn(
    conn: &Connection,
    id: i64,
    reason: &str,
    token: Option<&str>,
) -> rusqlite::Result<bool> {
    let affected = match token {
        Some(token) => conn.execute(
            "UPDATE inject_queue SET recovery_reason = ?2 WHERE id = ?1 AND dispatch_token = ?3",
            params![id, reason, token],
        )?,
        None => conn.execute(
            "UPDATE inject_queue SET recovery_reason = ?2 WHERE id = ?1",
            params![id, reason],
        )?,
    };
    Ok(affected > 0)
}

/// 标记已发送（落 sent_at，行保留作审计痕迹）。
///
/// **F03 repair round 2 认领语义**：`sent_at` 与 `held_reason = NULL` 在同一条
/// UPDATE 原子落定——显式重试的 held 行只有在真正注入成功并落账时才解除 held。
/// 这样「注入成功但进程在 settle 前退出」的窗口里行仍是 held，重启后自动路径
/// 不会把它当 pending 重投（at-least-once 的已知窗口不因清 held 而扩大）。
///
/// **R01 扩展**：同一条 UPDATE 还原子清 `dispatch_reserved_at` 与 `recovery_reason`
/// ——认领成功即三态归一为 sent；任何后续自动路径/对账都不可能再看到该行。
///
/// F03 repair round 3：返回写入结果——落账失败必须上抛（调用方按未消费/强制保留
/// 处理），不得静默 log 后继续宣称已送达。
pub fn mark_sent_conn(conn: &Connection, id: i64, now: i64, token: &str) -> rusqlite::Result<()> {
    // **R01 修复轮 3（Critical）：认领必须带 token**。`sent_at` 是终态，落账成功
    // 会让该行永久退出一切消费面；若允许「按 id 落 sent」，一个没占到占位的调用者
    // 就能把**别人正在派发**（可能已写入正文）的行标成已发送——两种后果都错：
    // 真正该发的那次结果被掩盖、后续核对的证据被抹。
    //
    // 影响 0 行 = 本次不是该行的占位所有者（或行已被他方结算/撤回）→ 返回 Err；
    // 调用方据此走 recovery / 如实失败，**不得**宣称成功，也不得清进程内 forced-held。
    let affected = conn.execute(
        "UPDATE inject_queue SET sent_at = ?2, held_reason = NULL, \
         dispatch_reserved_at = NULL, dispatch_token = NULL, recovery_reason = NULL \
         WHERE id = ?1 AND dispatch_token = ?3",
        params![id, now, token],
    )?;
    if affected == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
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
///
/// **R01**：同一条 UPDATE 原子清 `dispatch_reserved_at`——失败行以 failed_reason
/// 永久退出 pending，占位时间戳不再有语义（留着只是残留）。
pub fn mark_failed_conn(
    conn: &Connection,
    id: i64,
    reason: &str,
    token: &str,
) -> rusqlite::Result<()> {
    let affected = conn.execute(
        "UPDATE inject_queue SET failed_reason = ?2, dispatch_reserved_at = NULL, \
         dispatch_token = NULL WHERE id = ?1 AND dispatch_token = ?3",
        params![id, reason, token],
    )?;
    if affected == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

/// **无主版本**（R01 修复轮 2）：只在**行未被任何人占位**时允许标 failed——即
/// 「这次失败发生在我认领之前」的路径（reserve 自身写不进去，行仍是纯 pending）。
///
/// 若行带着别人的占位，一行不写并报错：把别人正在派发（可能已写正文）的行标成
/// failed 会隐藏掉那条需要人工核对的行。
pub fn mark_failed_unowned_conn(conn: &Connection, id: i64, reason: &str) -> rusqlite::Result<()> {
    let affected = conn.execute(
        "UPDATE inject_queue SET failed_reason = ?2 WHERE id = ?1 AND dispatch_reserved_at IS NULL \
         AND sent_at IS NULL",
        params![id, reason],
    )?;
    if affected == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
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
///
/// **C04 / C-6（2026-12-02）**：生产对账改走工具范围的
/// [`pending_session_targets_conn`]（只回裸 id 会让同 id 另一工具的队首被当成待投
/// 对象）。本函数保留给既有单测的「无工具上下文」断言，因此仅测试构建可见。
#[cfg(test)]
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
        let token = claim_dispatch_reserved_conn(&c, id, 1500)
            .unwrap()
            .expect("夹具占位");
        mark_sent_conn(&c, id, 2000, &token).unwrap();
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
        mark_failed_unowned_conn(&c, id, "device offline").unwrap();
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

        mark_held_conn(&c, b, "stop_unconfirmed", None).unwrap();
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

    /// **R01：dispatch_reserved_at 非空 = 已占位派发，不属于 pending / 不可自动领取；
    /// 行仍可见；同会话后继被阻塞（不得跳过它派 C）。**
    #[test]
    fn reserved_row_is_visible_blocks_successor_and_is_not_pending() {
        let c = mem();
        let b = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-b", 1000);
        let cc = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-c", 1001);

        assert!(claim_dispatch_reserved_conn(&c, b, 1500)
            .expect("reserve 必须可写")
            .is_some());

        assert!(
            pending_for_session_conn(&c, "s1").iter().all(|r| r.id != b),
            "reserved 行不属于 pending（自动路径不得领取）"
        );
        assert_eq!(
            next_pending_conn(&c, "s1"),
            None,
            "reserved 队首必须阻塞自动领取（不得跳过它返回 C）"
        );
        let visible = visible_for_session_conn(&c, "s1");
        assert_eq!(visible.len(), 2, "reserved + C 都必须可见");
        assert_eq!(visible[0].id, b);
        assert_eq!(visible[0].dispatch_reserved_at, Some(1500));
        assert_eq!(visible[0].recovery_reason, None);
        assert_eq!(visible[1].id, cc);
        // reserved 不改 sent/failed/held
        let row = get_conn(&c, b).expect("reserved 行保留");
        assert_eq!(row.sent_at, None);
        assert_eq!(row.failed_reason, None);
        assert_eq!(row.held_reason, None);
        // 扫表/对账会话列表：**只有 reserved 行的会话**不得入选（同会话仍有 C pending
        // 时按 C 入选——拿队首时被 reserved 阻塞，不会越过它派 C）
        let solo = enqueue_conn(&c, "s2", "claude", "d1", "iPhone", "msg-solo", 1002);
        assert!(claim_dispatch_reserved_conn(&c, solo, 1500)
            .expect("reserve 必须可写")
            .is_some());
        assert!(
            !pending_session_ids_conn(&c).contains(&"s2".to_string()),
            "只有 reserved 行的会话不在对账列表"
        );
        assert_eq!(
            pending_session_ids_conn(&c),
            vec!["s1".to_string()],
            "s1 因 C 仍 pending 而入选；s2 仅 reserved 不入选"
        );
        assert_eq!(count_pending_sessions_conn(&c), 1);
    }

    /// **R01：recovery_reason 非空 = 可能已发送/待人工核对，不属于 pending；
    /// 行仍可见；同会话后继被阻塞。**
    #[test]
    fn recovery_row_is_visible_blocks_successor_and_is_not_pending() {
        let c = mem();
        let b = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-b", 1000);
        let cc = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-c", 1001);

        assert!(claim_dispatch_reserved_conn(&c, b, 1500)
            .expect("reserve 必须可写")
            .is_some());
        assert!(mark_recovery_conn(&c, b, "sent_persist_failed", None).expect("recovery 必须可写"));

        assert!(
            pending_for_session_conn(&c, "s1").iter().all(|r| r.id != b),
            "recovery 行不属于 pending"
        );
        assert_eq!(
            next_pending_conn(&c, "s1"),
            None,
            "recovery 队首必须阻塞自动领取（不得跳过它派 C）"
        );
        let visible = visible_for_session_conn(&c, "s1");
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].id, b);
        assert_eq!(
            visible[0].recovery_reason.as_deref(),
            Some("sent_persist_failed")
        );
        assert_eq!(visible[1].id, cc);
        let row = get_conn(&c, b).expect("recovery 行保留");
        assert_eq!(row.sent_at, None, "recovery ≠ sent");
        assert_eq!(row.failed_reason, None, "recovery ≠ failed");
        // 只有 recovery 行的会话不得入选对账列表（同会话 C 仍 pending 时按 C 入选，
        // 拿队首时被 recovery 阻塞）
        let solo = enqueue_conn(&c, "s2", "claude", "d1", "iPhone", "msg-solo", 1002);
        assert!(
            mark_recovery_conn(&c, solo, "sent_persist_failed", None).expect("recovery 必须可写")
        );
        assert!(
            !pending_session_ids_conn(&c).contains(&"s2".to_string()),
            "只有 recovery 行的会话不在对账列表"
        );
        assert_eq!(pending_session_ids_conn(&c), vec!["s1".to_string()]);
        assert_eq!(count_pending_sessions_conn(&c), 1);
    }

    /// **R01：mark_sent 原子清 reserved / recovery / held**（认领后行不再可见）。
    #[test]
    fn mark_sent_clears_reserved_and_recovery() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        let token = claim_dispatch_reserved_conn(&c, id, 1500)
            .unwrap()
            .expect("夹具占位");
        assert!(mark_recovery_conn(&c, id, "sent_persist_failed", None).unwrap());
        mark_sent_conn(&c, id, 2000, &token).unwrap();
        let row = get_conn(&c, id).expect("行保留");
        assert_eq!(row.sent_at, Some(2000));
        assert_eq!(row.dispatch_reserved_at, None, "mark_sent 必须清 reserved");
        assert_eq!(row.recovery_reason, None, "mark_sent 必须清 recovery");
        assert_eq!(row.held_reason, None, "mark_sent 必须清 held");
        assert!(
            visible_for_session_conn(&c, "s1").is_empty(),
            "sent 行不再可见"
        );
    }

    /// **R01：占位是 CAS 不是幂等 upsert**——已占位的行再认领必须 Err（第二次
    /// 派发不得写正文），时间戳保持首次值。
    #[test]
    fn dispatch_reserve_is_cas_not_idempotent() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        assert!(claim_dispatch_reserved_conn(&c, id, 1500)
            .unwrap()
            .is_some());
        assert!(
            claim_dispatch_reserved_conn(&c, id, 9999)
                .unwrap()
                .is_none(),
            "已占位行二次认领必须未占到（否则同一条会写两次正文）"
        );
        assert_eq!(
            get_conn(&c, id).unwrap().dispatch_reserved_at,
            Some(1500),
            "失败的重认领不得改写首次时间戳"
        );
        // 已发送/已失败的行同样不可认领
        let token = get_conn(&c, id)
            .unwrap()
            .dispatch_token
            .expect("占位 token");
        mark_sent_conn(&c, id, 2000, &token).unwrap();
        assert!(
            claim_dispatch_reserved_conn(&c, id, 3000)
                .unwrap()
                .is_none(),
            "sent 行不可认领"
        );
        let id2 = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-b", 1001);
        mark_failed_unowned_conn(&c, id2, "failed").unwrap();
        assert!(
            claim_dispatch_reserved_conn(&c, id2, 3000)
                .unwrap()
                .is_none(),
            "failed 行不可认领"
        );
    }

    /// **R01：Held 结算清占位**——Held 全在正文写入前产出，占位必须随 Held 解除，
    /// 否则行永远停在 reserved，用户连显式重试都无法触发。
    #[test]
    fn mark_held_clears_dispatch_reserved() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        let token = claim_dispatch_reserved_conn(&c, id, 1500)
            .unwrap()
            .expect("夹具占位");
        mark_held_conn(&c, id, "stop_unconfirmed", Some(&token)).unwrap();
        let row = get_conn(&c, id).unwrap();
        assert_eq!(row.held_reason.as_deref(), Some("stop_unconfirmed"));
        assert_eq!(row.dispatch_reserved_at, None, "Held 必须清占位");
        assert_eq!(row.dispatch_token, None, "Held 必须清占位 token");
        // 清 held 后可再次认领（显式重试路径）
        clear_held_conn(&c, id);
        assert!(claim_dispatch_reserved_conn(&c, id, 2000)
            .unwrap()
            .is_some());
        assert_eq!(get_conn(&c, id).unwrap().dispatch_reserved_at, Some(2000));
    }

    /// **R01 修复轮 2（Critical）：Held 结算是原子转换**——token 不匹配时
    /// **一行都不写**（既不写 held_reason，也不动他人占位）。
    ///
    /// 轮次 1 的实现是「held 无条件写 + 占位按 token 清」，看似无害；但若第二条
    /// UPDATE 匹配 0 行，held_reason 已经写进了**别人的行**——越权改状态。原子转换
    /// 让「写 held」与「释放本次占位」成为不可分割的一步。
    #[test]
    fn mark_held_with_foreign_token_writes_nothing() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        let winner = claim_dispatch_reserved_conn(&c, id, 1500)
            .unwrap()
            .expect("夹具占位");
        let before = get_conn(&c, id).unwrap();
        assert!(
            mark_held_conn(&c, id, "stop_unconfirmed", Some("loser-token")).is_err(),
            "token 不匹配必须报错（调用方据此走兜底，不得宣称保留成功）"
        );
        assert_eq!(
            get_conn(&c, id).unwrap(),
            before,
            "整行必须原样：held_reason 不得被输家写入，占位与 token 不得被清"
        );
        assert_eq!(before.dispatch_token.as_deref(), Some(winner.as_str()));
    }

    /// **R01 修复轮 2：无主 Held 只允许未占位的行**（否则越权改他人状态）。
    #[test]
    fn mark_held_unowned_refuses_reserved_row() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        assert!(claim_dispatch_reserved_conn(&c, id, 1500)
            .unwrap()
            .is_some());
        let before = get_conn(&c, id).unwrap();
        assert!(mark_held_conn(&c, id, "stop_unconfirmed", None).is_err());
        assert_eq!(get_conn(&c, id).unwrap(), before);
        // 未占位的行仍然可以无主标 held（夹具/认领前路径）
        let free = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-b", 1001);
        mark_held_conn(&c, free, "stop_unconfirmed", None).unwrap();
        assert_eq!(
            get_conn(&c, free).unwrap().held_reason.as_deref(),
            Some("stop_unconfirmed")
        );
    }

    /// **R01 修复轮 3（Critical）：mark_sent 必须带 token——错 token / 未占位行
    /// 一律不写、不误清、不谎报。**
    ///
    /// 若允许「按 id 落 sent」，一个没占到占位的调用者就能把别人正在派发（可能已
    /// 写入正文）的行标成已发送，抹掉后续核对所需的证据。
    #[test]
    fn mark_sent_requires_own_token() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        let winner = claim_dispatch_reserved_conn(&c, id, 1500)
            .unwrap()
            .expect("夹具占位");
        // 同时放点 recovery 痕迹，验证「不得误清」
        assert!(mark_recovery_conn(&c, id, "sent_persist_failed", None).unwrap());
        let before = get_conn(&c, id).unwrap();

        assert!(
            mark_sent_conn(&c, id, 2000, "foreign-token").is_err(),
            "错 token 必须报错"
        );
        assert_eq!(
            get_conn(&c, id).unwrap(),
            before,
            "错 token 不得写 sent_at，也不得清占位/recovery"
        );

        // 未占位的行（纯 pending）同样不可落 sent：必须先认领
        let free = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-b", 1001);
        let free_before = get_conn(&c, free).unwrap();
        assert!(
            mark_sent_conn(&c, free, 2000, "any-token").is_err(),
            "无占位行不得被任意 token 落 sent"
        );
        assert_eq!(get_conn(&c, free).unwrap(), free_before);

        // 自己的 token：成功并原子清三态
        mark_sent_conn(&c, id, 2000, &winner).unwrap();
        let row = get_conn(&c, id).unwrap();
        assert_eq!(row.sent_at, Some(2000));
        assert_eq!(row.dispatch_reserved_at, None);
        assert_eq!(row.dispatch_token, None);
        assert_eq!(row.recovery_reason, None);
        assert_eq!(row.held_reason, None);
    }

    /// **R01 修复轮 2：mark_failed 带 token 只认自己的占位；无主版本拒绝被占位行。**
    #[test]
    fn mark_failed_token_and_unowned_ownership() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        let token = claim_dispatch_reserved_conn(&c, id, 1500)
            .unwrap()
            .expect("夹具占位");
        // 他人 token：不写
        let before = get_conn(&c, id).unwrap();
        assert!(mark_failed_conn(&c, id, "x", "foreign").is_err());
        assert_eq!(get_conn(&c, id).unwrap(), before);
        // 无主：被占位 → 拒绝
        assert!(mark_failed_unowned_conn(&c, id, "x").is_err());
        assert_eq!(get_conn(&c, id).unwrap(), before);
        // 自己的 token：成功并清占位
        mark_failed_conn(&c, id, "own failure", &token).unwrap();
        let row = get_conn(&c, id).unwrap();
        assert_eq!(row.failed_reason.as_deref(), Some("own failure"));
        assert_eq!(row.dispatch_reserved_at, None);
        assert_eq!(row.dispatch_token, None);
    }

    /// **R01：Failed 结算清占位**（失败行以 failed_reason 永久退出 pending，占位不再
    /// 有语义）。
    #[test]
    fn mark_failed_clears_dispatch_reserved() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        let token = claim_dispatch_reserved_conn(&c, id, 1500)
            .unwrap()
            .expect("夹具占位");
        mark_failed_conn(&c, id, "write failed", &token).unwrap();
        let row = get_conn(&c, id).unwrap();
        assert_eq!(row.failed_reason.as_deref(), Some("write failed"));
        assert_eq!(row.dispatch_reserved_at, None, "Failed 必须清占位");
    }

    /// **R01：release_dispatch_reserved_conn 按 token 释放后恢复 pending 资格**（用于
    /// Deferred/Suspended 这类「未投递但本轮结束」的收口）。
    #[test]
    fn clear_dispatch_reserved_restores_pending() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "msg-a", 1000);
        assert!(claim_dispatch_reserved_conn(&c, id, 1500)
            .unwrap()
            .is_some());
        assert!(next_pending_conn(&c, "s1").is_none());
        // 错误 token：不得释放他人占位（返回 false，行仍 reserved）
        assert!(!release_dispatch_reserved_conn(&c, id, "bogus").unwrap());
        assert_eq!(get_conn(&c, id).unwrap().dispatch_reserved_at, Some(1500));
        assert!(next_pending_conn(&c, "s1").is_none(), "占位仍在，不可领取");
        // 正确 token：释放并恢复 pending
        let token = get_conn(&c, id)
            .unwrap()
            .dispatch_token
            .expect("占位 token");
        assert!(release_dispatch_reserved_conn(&c, id, &token).unwrap());
        assert_eq!(next_pending_conn(&c, "s1").map(|r| r.id), Some(id));
        let row = get_conn(&c, id).unwrap();
        assert_eq!(row.dispatch_reserved_at, None);
        assert_eq!(row.dispatch_token, None);
    }

    /// **F03 repair round 2②：mark_sent 必须原子清 held**（显式重试成功 = 认领）。
    #[test]
    fn mark_sent_atomically_clears_held() {
        let c = mem();
        let id = enqueue_conn(&c, "s1", "claude", "d1", "iPhone", "held then sent", 1000);
        mark_held_conn(&c, id, "stop_unconfirmed", None).unwrap();
        assert!(get_conn(&c, id).unwrap().held_reason.is_some());
        // 显式重试：held 行经 held-CAS 认领后才有资格落 sent
        let token = claim_dispatch_reserved_from_held_conn(&c, id, "stop_unconfirmed", 1600)
            .unwrap()
            .expect("held 行必须可认领");
        mark_sent_conn(&c, id, 2000, &token).unwrap();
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
