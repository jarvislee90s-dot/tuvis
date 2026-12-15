// 注入队列表 DAO（M7）：每会话 FIFO 待发消息账本
// （jumped 死列已删，P3 Task 7：该表未随任何发布版出库，直接改定义免迁移；
// 插队语义走 flush_given 的 jump 入参 + 审计 action=jump，不需要列）
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// SELECT 列清单（顺序与 row_to_queue 对齐）
const COLS: &str = "id, session_id, agent_type, device_id, device_name, content, enqueued_at, sent_at, failed_reason, held_reason, dispatch_reserved_at, dispatch_token, recovery_reason, action_id, identity_source, frozen_reason";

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
/// 非 OpenCode 候选：**恢复 HEAD 的 pending 选取语义**，只额外排除本分支 guard
/// 已持久记录、可能已写/未知的行。
///
/// - `frozen_reason` 非空（`legacy_unknown` / `legacy_target_missing` /
///   `compat_dispatching:*`）是分支 guard 的记录，绝不重新派发或解冻；
/// - `identity_source='managed'`、`action_id` 非空说明该行曾被按 OpenCode 身份
///   登记，不能当其它 CLI 的普通待发；
/// - `compat_delivery='not_sent'` 是分支写下的“确定未发”墓碑，不再选择。
///
/// 本任务之前的旧行没有 `compat_delivery` 列（迁移后为 NULL），按 HEAD 语义仍然
/// 可选；不得把 NULL 当成“未知已发”而冻结其它 CLI。
///
/// **不得引用 `opencode_action_arbitration`**：OpenCode 旁表缺失/损坏不能阻断
/// 其它 CLI 的普通选取；本谓词只依赖 inject_queue 自身列。独立 hold 也只在行内读。
const NON_OPENCODE_PENDING_PREDICATE: &str = "id > 0 AND frozen_reason IS NULL AND dispatch_hold IS NULL AND agent_type COLLATE BINARY != 'opencode' AND identity_source COLLATE BINARY != 'managed' AND action_id IS NULL AND (compat_delivery IS NULL OR compat_delivery = 'ready')";
/// OpenCode 显式 no_id 兼容候选：必须是本分支写入的 `ready` 行。
/// `not_sent` 是终态墓碑，NULL 是旧行/未知，均不得被选择；`NOT EXISTS` 需要仲裁
/// 表可读，仲裁表缺失/读取失败会让整条 SQL prepare/执行失败，绝不被冒称成“无引用”。
const OPENCODE_COMPAT_PENDING_PREDICATE: &str = "id > 0 AND frozen_reason IS NULL AND dispatch_hold IS NULL AND agent_type COLLATE BINARY = 'opencode' AND identity_source COLLATE BINARY = 'no_id' AND action_id IS NULL AND compat_delivery = 'ready' AND NOT EXISTS(SELECT 1 FROM main.opencode_action_arbitration a WHERE a.legacy_queue_id = main.inject_queue.id)";
/// 托管候选：managed OpenCode 行必须唯一关联 legacy 仲裁且具备真实原目标。
/// 引用 `main.opencode_legacy_targets`，因此只在伴表存在时独立 prepare；
/// 缺伴表只拒绝这一类，不牵连同一条会话里的兼容行。
const MANAGED_PENDING_PREDICATE: &str = "id > 0 AND frozen_reason IS NULL AND dispatch_hold IS NULL AND agent_type COLLATE BINARY = 'opencode' AND identity_source COLLATE BINARY = 'managed' AND typeof(action_id) = 'text' AND action_id <> '' AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a WHERE a.legacy_queue_id = main.inject_queue.id) = 1 AND EXISTS(SELECT 1 FROM main.opencode_action_arbitration a WHERE a.legacy_queue_id = main.inject_queue.id AND a.channel = 'legacy' AND a.state = 'reserved' AND a.action_id COLLATE BINARY = main.inject_queue.action_id AND a.device_id COLLATE BINARY = main.inject_queue.device_id AND a.session_id COLLATE BINARY = main.inject_queue.session_id) AND EXISTS(SELECT 1 FROM main.opencode_legacy_targets t WHERE t.queue_id = main.inject_queue.id AND t.device_id COLLATE BINARY = main.inject_queue.device_id AND t.session_id COLLATE BINARY = main.inject_queue.session_id AND t.action_id COLLATE BINARY = main.inject_queue.action_id)";

/// 伴表是否完成迁移。显式查 `main.sqlite_schema`，TEMP 同名表不能冒充；
/// 查询本身失败原样 Err（fail closed）。
fn companion_ready(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='opencode_legacy_targets' COLLATE NOCASE)",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
}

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
        action_id: row.get(13)?,
        identity_source: row.get(14)?,
        frozen_reason: row.get(15)?,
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
    pub action_id: Option<String>,
    pub identity_source: String,
    pub frozen_reason: Option<String>,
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
    let result = (|| -> rusqlite::Result<i64> {
        conn.execute_batch("SAVEPOINT tuvis_enqueue")?;
        let inserted = conn.execute(
            "INSERT INTO main.inject_queue (session_id, agent_type, device_id, device_name, content, enqueued_at, compat_delivery) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'ready')",
            params![session_id, agent_type, device_id, device_name, content, enqueued_at],
        );
        match inserted {
            Ok(1) if conn.last_insert_rowid() > 0 => {
                let id = conn.last_insert_rowid();
                if let Err(error) = conn.execute_batch("RELEASE tuvis_enqueue") {
                    let _ = conn.execute_batch("ROLLBACK TO tuvis_enqueue; RELEASE tuvis_enqueue");
                    return Err(error);
                }
                Ok(id)
            }
            result => {
                conn.execute_batch("ROLLBACK TO tuvis_enqueue; RELEASE tuvis_enqueue")?;
                Err(result.err().unwrap_or(rusqlite::Error::InvalidQuery))
            }
        }
    })();
    result.unwrap_or_else(|e| {
        log::error!("inject_queue 入队失败: {e}");
        0
    })
}

/// Task 7a：兼容行派发认领 token 前缀。进行中的认领写在
/// `frozen_reason='compat_dispatching:<token>'`，与可空 `compat_delivery` 配套：
/// 新行 `ready`；已发送 `sent`/`submitted`；确定未发 `not_sent`（终态，不重投）；
/// NULL = 旧行或结果未知（不默认 ready）。
const COMPAT_DISPATCH_PREFIX: &str = "compat_dispatching:";

/// 生成一次性 attempt token（128 位随机 hex）。不含冒号/空白，可直接嵌入
/// `frozen_reason` 前缀；每次认领独立，绝不复用旧 token。
pub fn new_compat_attempt_token() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn compat_marker(token: &str) -> rusqlite::Result<String> {
    if token.is_empty()
        || token
            .chars()
            .any(|ch| ch == ':' || ch == '\0' || ch.is_whitespace())
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(format!("{COMPAT_DISPATCH_PREFIX}{token}"))
}

/// 读取某行当前的兼容派发 token（只认本实现写入的完整前缀；畸形 token 返回 Err）。
/// 结算方按此 token 做 CAS——token 从原行读回，再以同一 token 作为更新条件，
/// 避免把另一轮认领的结果算到本 attempt 头上。
pub fn compat_attempt_token_conn(
    conn: &Connection,
    queue_id: i64,
) -> rusqlite::Result<Option<String>> {
    if queue_id <= 0 {
        return Ok(None);
    }
    let raw: Option<String> = conn
        .query_row(
            "SELECT frozen_reason FROM main.inject_queue WHERE id = ?1",
            [queue_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    match raw {
        None => Ok(None),
        Some(value) => match value.strip_prefix(COMPAT_DISPATCH_PREFIX) {
            Some(token) if !token.is_empty() => Ok(Some(token.to_string())),
            Some(_) => Err(rusqlite::Error::InvalidQuery),
            None => Ok(None),
        },
    }
}

/// Task 7a：**OpenCode 显式 no_id 兼容行**在首个终端副作用之前的持久认领。
/// 短 IMMEDIATE 事务内按**实际 queue id** 做一次 CAS：
/// `compat_delivery='ready'` + 未冻结未结算 + 原 device/session/tool/content
/// + `agent_type='opencode'` 且 `identity_source='no_id'` + 仲裁表可读且零引用。
///
/// 恰好更新一行并确认 commit 才返回 true；否则 false/Err，调用方不得注入。
/// 认领把 token 写进 `frozen_reason`，让该行在结算前不可被再次选取。
///
/// 跨工具隔离：其它 CLI 不进入本认领协议（HEAD 的 mark_sent/mark_failed 直接
/// 结算），谓词里的 OpenCode 身份是硬条件，防止通用队列把别的工具行套进 token。
pub fn claim_compat_dispatch_conn(
    conn: &Connection,
    item: &QueueRow,
    token: &str,
) -> rusqlite::Result<bool> {
    if item.id <= 0 {
        return Ok(false);
    }
    let marker = compat_marker(token)?;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        "UPDATE main.inject_queue \
         SET frozen_reason = ?1 \
         WHERE id = ?2 AND id > 0 \
           AND sent_at IS NULL AND failed_reason IS NULL AND frozen_reason IS NULL \
           AND held_reason IS NULL AND dispatch_reserved_at IS NULL AND recovery_reason IS NULL \
           AND device_id COLLATE BINARY = ?3 \
           AND session_id COLLATE BINARY = ?4 \
           AND agent_type COLLATE BINARY = ?5 \
           AND content COLLATE BINARY = ?6 \
           AND action_id IS NULL \
           AND compat_delivery = 'ready' \
           AND dispatch_hold IS NULL \
           AND agent_type COLLATE BINARY = 'opencode' \
           AND identity_source COLLATE BINARY = 'no_id' \
           AND NOT EXISTS (SELECT 1 FROM main.opencode_action_arbitration a \
                           WHERE a.legacy_queue_id = main.inject_queue.id)",
        params![
            marker,
            item.id,
            item.device_id,
            item.session_id,
            item.agent_type,
            item.content
        ],
    )?;
    if changed != 1 {
        tx.commit()?;
        return Ok(false);
    }
    tx.commit()?;
    Ok(true)
}

/// 兼容行结算结论（按原行 + token CAS）：
/// - `Sent` / `Submitted`：落 sent_at，退出 pending；
/// - `NotSent`：确定未发（终态墓碑，不重投）——落 failed_reason，退出 pending；
/// - `Unknown`：可能已出手/结果不可判定——保留 token 使行不可派发，
///   `compat_delivery` 置 NULL（不默认 ready），重启冻结为 legacy_unknown。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompatSettle {
    Sent,
    Submitted,
    NotSent,
    Unknown,
}

const COMPAT_SETTLE_WHERE: &str = "id = ?2 AND id > 0 \
     AND frozen_reason COLLATE BINARY = ?1 \
     AND device_id COLLATE BINARY = ?3 \
     AND session_id COLLATE BINARY = ?4 \
     AND agent_type COLLATE BINARY = ?5 \
     AND content COLLATE BINARY = ?6 \
     AND action_id IS NULL \
     AND agent_type COLLATE BINARY = 'opencode' \
     AND identity_source COLLATE BINARY = 'no_id' \
     AND compat_delivery = 'ready' \
     AND dispatch_hold IS NULL \
     AND sent_at IS NULL AND failed_reason IS NULL \
     AND NOT EXISTS (SELECT 1 FROM main.opencode_action_arbitration a \
                     WHERE a.legacy_queue_id = main.inject_queue.id)";

/// 按原行 + token 结算兼容行。任何零行/错误都返回 Err——调用方不得报告成功，
/// 也不得写成功审计；行保留 dispatching token，保持不可派发。
/// 与兼容结算同事务写入的审计载荷（Task 7a：成功 CAS 与成功审计必须同生共死）。
pub struct SettlementAudit<'a> {
    pub ts: i64,
    pub device_id: &'a str,
    pub device_name: &'a str,
    pub agent_type: &'a str,
    pub session_id: &'a str,
    pub channel: &'a str,
    pub action: &'a str,
    pub summary: &'a str,
    pub result: &'a str,
}

pub fn settle_compat_dispatch_conn(
    conn: &Connection,
    item: &QueueRow,
    token: &str,
    outcome: CompatSettle,
    reason: Option<&str>,
) -> rusqlite::Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    settle_compat_dispatch_in_tx(&tx, item, token, outcome, reason)?;
    tx.commit()
}

/// 结算 + 审计**同一事务**：任一写失败整体回滚，行保留认领 token（不可派发，
/// 重启冻结为 unknown），绝不出现“队列已终态但成功审计缺失/相反”。
pub fn settle_compat_dispatch_with_audit_conn(
    conn: &Connection,
    item: &QueueRow,
    token: &str,
    outcome: CompatSettle,
    reason: Option<&str>,
    audit: &SettlementAudit<'_>,
) -> rusqlite::Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    settle_compat_dispatch_in_tx(&tx, item, token, outcome, reason)?;
    crate::database::dao::write_audit::record_conn_checked(
        &tx,
        audit.ts,
        audit.device_id,
        audit.device_name,
        audit.agent_type,
        audit.session_id,
        audit.channel,
        audit.action,
        audit.summary,
        audit.result,
    )?;
    tx.commit()
}

fn settle_compat_dispatch_in_tx(
    conn: &Connection,
    item: &QueueRow,
    token: &str,
    outcome: CompatSettle,
    reason: Option<&str>,
) -> rusqlite::Result<()> {
    if item.id <= 0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let marker = compat_marker(token)?;
    let now = chrono::Utc::now().timestamp_millis();
    let changed = match outcome {
        CompatSettle::Sent | CompatSettle::Submitted => {
            let delivery = if outcome == CompatSettle::Sent {
                "sent"
            } else {
                "submitted"
            };
            let sql = format!(
                "UPDATE main.inject_queue SET sent_at = ?7, frozen_reason = NULL, \
                 compat_delivery = '{delivery}' WHERE {COMPAT_SETTLE_WHERE}"
            );
            conn.execute(
                &sql,
                params![
                    marker,
                    item.id,
                    item.device_id,
                    item.session_id,
                    item.agent_type,
                    item.content,
                    now
                ],
            )?
        }
        CompatSettle::NotSent => {
            let reason = reason
                .filter(|value| !value.is_empty())
                .ok_or(rusqlite::Error::InvalidQuery)?;
            let sql = format!(
                "UPDATE main.inject_queue SET failed_reason = ?7, frozen_reason = NULL, \
                 compat_delivery = 'not_sent' WHERE {COMPAT_SETTLE_WHERE}"
            );
            conn.execute(
                &sql,
                params![
                    marker,
                    item.id,
                    item.device_id,
                    item.session_id,
                    item.agent_type,
                    item.content,
                    reason
                ],
            )?
        }
        CompatSettle::Unknown => {
            let sql = format!(
                "UPDATE main.inject_queue SET compat_delivery = NULL \
                 WHERE {COMPAT_SETTLE_WHERE}"
            );
            conn.execute(
                &sql,
                params![
                    marker,
                    item.id,
                    item.device_id,
                    item.session_id,
                    item.agent_type,
                    item.content
                ],
            )?
        }
    };
    if changed != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

/// 仅在**可证明零终端副作用**且仍持同一 token 时，把行放回 ready（同一 CAS）。
/// 生产路径目前不自动调用；保留为安全出口，禁止用它处理可能已出手的失败。
pub fn release_compat_dispatch_conn(
    conn: &Connection,
    item: &QueueRow,
    token: &str,
) -> rusqlite::Result<()> {
    if item.id <= 0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let marker = compat_marker(token)?;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let sql = format!(
        "UPDATE main.inject_queue SET frozen_reason = NULL, compat_delivery = 'ready' \
         WHERE {COMPAT_SETTLE_WHERE}"
    );
    let changed = tx.execute(
        &sql,
        params![
            marker,
            item.id,
            item.device_id,
            item.session_id,
            item.agent_type,
            item.content
        ],
    )?;
    if changed != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.commit()
}

/// 启动恢复：上一进程遗留的兼容认领一律冻结为 legacy_unknown，绝不自动重发。
/// 终态行（sent_at / failed_reason 非空）原样保留。
pub fn freeze_compat_dispatching_after_restart(conn: &Connection) -> rusqlite::Result<usize> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        "UPDATE main.inject_queue \
         SET frozen_reason = 'legacy_unknown', compat_delivery = NULL \
         WHERE id > 0 AND sent_at IS NULL AND failed_reason IS NULL \
           AND frozen_reason LIKE 'compat_dispatching:%'",
        [],
    )?;
    tx.commit()?;
    Ok(changed)
}

/// 单行是否仍待发（B 触发队首 A 后判断 B 是否仍在队列）。
pub fn is_pending_conn(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM main.inject_queue WHERE id = ?1 AND {PENDING_PREDICATE})"
    );
    conn.query_row(&sql, [id], |row| row.get::<_, i64>(0))
        .map(|value| value != 0)
}

/// 显式重试允许 held，仍须核验当前行归属与终态。
pub(crate) fn non_opencode_visible_for_dispatch_conn(
    conn: &Connection,
    id: i64,
) -> rusqlite::Result<Option<QueueRow>> {
    let sql = format!(
        "SELECT {COLS} FROM main.inject_queue WHERE id = ?1 AND {VISIBLE_PREDICATE} AND {NON_OPENCODE_PENDING_PREDICATE}"
    );
    conn.query_row(&sql, [id], row_to_queue).optional()
}

pub fn is_dispatchable_conn(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    // ① 非 OpenCode：独立 SQL，不引用任何 OpenCode 旁表。旁表缺失/损坏不得把这
    //    一类判死。
    let non_opencode = format!(
        "SELECT EXISTS(SELECT 1 FROM main.inject_queue WHERE id = ?1 AND {PENDING_PREDICATE} AND {NON_OPENCODE_PENDING_PREDICATE})"
    );
    if conn.query_row(&non_opencode, [id], |row| row.get::<_, i64>(0))? != 0 {
        return Ok(true);
    }
    // ② OpenCode no_id 兼容：需要仲裁表可读；读取失败只拒绝这一类。
    let opencode_compat = format!(
        "SELECT EXISTS(SELECT 1 FROM main.inject_queue WHERE id = ?1 AND {PENDING_PREDICATE} AND {OPENCODE_COMPAT_PENDING_PREDICATE})"
    );
    match conn.query_row(&opencode_compat, [id], |row| row.get::<_, i64>(0)) {
        Ok(value) if value != 0 => return Ok(true),
        Ok(_) => {}
        Err(e) => {
            log::warn!("OpenCode 兼容候选判定读取失败（只拒绝 OpenCode 类）：{e}");
            return Ok(false);
        }
    }
    // ③ managed OpenCode：缺伴表/旁表读取失败只拒绝这一类，不影响上面的判定。
    let companion = match companion_ready(conn) {
        Ok(value) => value,
        Err(e) => {
            log::warn!("OpenCode 原目标伴表读取失败（只拒绝 managed 类）：{e}");
            return Ok(false);
        }
    };
    if !companion {
        return Ok(false);
    }
    let managed = format!(
        "SELECT EXISTS(SELECT 1 FROM main.inject_queue WHERE id = ?1 AND {PENDING_PREDICATE} AND {MANAGED_PENDING_PREDICATE})"
    );
    match conn.query_row(&managed, [id], |row| row.get::<_, i64>(0)) {
        Ok(value) => Ok(value != 0),
        Err(e) => {
            log::warn!("OpenCode managed 候选判定读取失败（只拒绝该类）：{e}");
            Ok(false)
        }
    }
}

pub fn next_dispatchable_pending_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<Option<QueueRow>> {
    // 非 OpenCode 候选：独立 prepare，不引用 OpenCode 旁表；失败是真实 DB 错误。
    let non_opencode_row = next_non_opencode_pending_conn(conn, session_id)?;
    // OpenCode no_id 兼容候选：旁表不可读只让本类候选缺席，不阻断其它 CLI。
    let opencode_compat = format!("SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND {PENDING_PREDICATE} AND {OPENCODE_COMPAT_PENDING_PREDICATE} ORDER BY id ASC LIMIT 1");
    let opencode_row = match conn.query_row(&opencode_compat, [session_id], row_to_queue) {
        Ok(row) => Some(row),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => {
            log::warn!("OpenCode 兼容候选读取失败（仅本类缺席）：{e}");
            None
        }
    };
    // 托管候选同样只在本类内部 fail closed。
    let managed_row = match companion_ready(conn) {
        Ok(true) => {
            let managed = format!("SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND {PENDING_PREDICATE} AND {MANAGED_PENDING_PREDICATE} ORDER BY id ASC LIMIT 1");
            match conn.query_row(&managed, [session_id], row_to_queue) {
                Ok(row) => Some(row),
                Err(rusqlite::Error::QueryReturnedNoRows) => None,
                Err(e) => {
                    log::warn!("OpenCode managed 候选读取失败（仅本类缺席）：{e}");
                    None
                }
            }
        }
        Ok(false) => None,
        Err(e) => {
            log::warn!("OpenCode 原目标伴表读取失败（仅 managed 类缺席）：{e}");
            None
        }
    };
    // 各类候选各自按 id 升序，合并时取更小者，保持原 FIFO 顺序。
    Ok(match (non_opencode_row, opencode_row, managed_row) {
        (Some(a), Some(b), Some(c)) => Some(
            [a, b, c]
                .into_iter()
                .min_by_key(|row| row.id)
                .expect("三候选非空"),
        ),
        (Some(a), Some(b), None) => Some(if a.id <= b.id { a } else { b }),
        (Some(a), None, Some(c)) => Some(if a.id <= c.id { a } else { c }),
        (None, Some(b), Some(c)) => Some(if b.id <= c.id { b } else { c }),
        (Some(a), None, None) => Some(a),
        (None, Some(b), None) => Some(b),
        (None, None, Some(c)) => Some(c),
        (None, None, None) => None,
    })
}

/// 按**实际持久行工具**取某会话该工具的队首（同 SID 不同工具各自 FIFO）。
/// 非 OpenCode 只读 inject_queue 本行/本工具谓词；OpenCode 才读自身旁表。
pub fn next_dispatchable_pending_for_tool_conn(
    conn: &Connection,
    session_id: &str,
    agent_type: &str,
) -> rusqlite::Result<Option<QueueRow>> {
    if agent_type == "opencode" {
        let compat = format!(
            "SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND {PENDING_PREDICATE} AND {OPENCODE_COMPAT_PENDING_PREDICATE} ORDER BY id ASC LIMIT 1"
        );
        let compat_row = match conn.query_row(&compat, [session_id], row_to_queue) {
            Ok(row) => Some(row),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => {
                log::warn!("OpenCode 兼容候选读取失败（仅本类缺席）：{e}");
                None
            }
        };
        let managed_row = match companion_ready(conn) {
            Ok(true) => {
                let managed = format!(
                    "SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND {PENDING_PREDICATE} AND {MANAGED_PENDING_PREDICATE} ORDER BY id ASC LIMIT 1"
                );
                match conn.query_row(&managed, [session_id], row_to_queue) {
                    Ok(row) => Some(row),
                    Err(rusqlite::Error::QueryReturnedNoRows) => None,
                    Err(e) => {
                        log::warn!("OpenCode managed 候选读取失败（仅本类缺席）：{e}");
                        None
                    }
                }
            }
            Ok(false) => None,
            Err(e) => {
                log::warn!("OpenCode 原目标伴表读取失败（仅 managed 类缺席）：{e}");
                None
            }
        };
        return Ok(match (compat_row, managed_row) {
            (Some(a), Some(b)) => Some(if a.id <= b.id { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        });
    }
    non_opencode_head(conn, session_id, Some(agent_type))
}

/// 先选本工具首条未冻结的可见行，再判断占位，避免跳过挂起或待核对的队首。
fn non_opencode_head(
    conn: &Connection,
    session_id: &str,
    agent_type: Option<&str>,
) -> rusqlite::Result<Option<QueueRow>> {
    let sql = format!(
        "SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND (?2 IS NULL OR agent_type COLLATE BINARY = ?2) AND {VISIBLE_PREDICATE} AND {NON_OPENCODE_PENDING_PREDICATE} ORDER BY id ASC LIMIT 1"
    );
    let head = conn
        .query_row(&sql, params![session_id, agent_type], row_to_queue)
        .optional()?;
    Ok(head.filter(|row| {
        row.held_reason.is_none()
            && row.dispatch_reserved_at.is_none()
            && row.recovery_reason.is_none()
    }))
}

/// 全部 pending 的 `(session_id, agent_type)` 对；按各对最早入队 id 稳定排序。
pub fn pending_session_tool_pairs_conn(conn: &Connection) -> Vec<(String, String)> {
    let sql = format!(
        "SELECT session_id, agent_type FROM main.inject_queue WHERE {PENDING_PREDICATE} GROUP BY session_id, agent_type ORDER BY MIN(id) ASC"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        log::error!("inject_queue 查询 pending 会话工具对失败（prepare）");
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        log::error!("inject_queue 查询 pending 会话工具对失败（query）");
        return Vec::new();
    };
    rows.filter_map(|row| row.ok()).collect()
}

/// 某会话全部**可自动派发**的待发行（pending 谓词见 [`PENDING_PREDICATE`] 单源；
/// 不含 held），FIFO（按 id 升序）
pub fn pending_for_session_conn(conn: &Connection, session_id: &str) -> Vec<QueueRow> {
    let sql = format!(
        "SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND {PENDING_PREDICATE} ORDER BY id ASC"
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
        "SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND {VISIBLE_PREDICATE} ORDER BY id ASC"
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
        "SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND agent_type COLLATE BINARY = ?2 AND {VISIBLE_PREDICATE} ORDER BY id ASC"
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
        "SELECT {COLS} FROM main.inject_queue WHERE id = ?1 AND session_id COLLATE BINARY = ?2 AND agent_type COLLATE BINARY = ?3 AND {VISIBLE_PREDICATE}"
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
    next_dispatchable_pending_conn(conn, session_id)
        .ok()
        .flatten()
}

pub(crate) fn next_non_opencode_pending_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<Option<QueueRow>> {
    non_opencode_head(conn, session_id, None)
}

pub(crate) fn frozen_opencode_pending_metadata(
    conn: &Connection,
    session_id: &str,
    device_id: &str,
) -> rusqlite::Result<Vec<(i64, i64)>> {
    let sql = format!(
        "SELECT id, enqueued_at FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND device_id COLLATE BINARY = ?2 AND agent_type COLLATE BINARY = 'opencode' AND {VISIBLE_PREDICATE} ORDER BY id ASC"
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(params![session_id, device_id], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    rows.collect()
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
    next_dispatchable_pending_for_tool_conn(conn, session_id, agent_type)
        .ok()
        .flatten()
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
                &format!(
                    "UPDATE main.inject_queue SET held_reason = ?2, dispatch_token = NULL
                    WHERE id = ?1 AND dispatch_reserved_at IS NULL AND recovery_reason IS NULL
                    AND {VISIBLE_PREDICATE} AND {NON_OPENCODE_PENDING_PREDICATE}"
                ),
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
        &format!(
            "UPDATE main.inject_queue SET dispatch_reserved_at = ?2, dispatch_token = ?3 \
         WHERE id = ?1 AND sent_at IS NULL AND failed_reason IS NULL \
         AND held_reason IS NULL AND dispatch_reserved_at IS NULL \
         AND recovery_reason IS NULL AND {NON_OPENCODE_PENDING_PREDICATE}"
        ),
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
        &format!(
            "UPDATE main.inject_queue SET held_reason = NULL, dispatch_reserved_at = ?2, \
         dispatch_token = ?3 \
         WHERE id = ?1 AND held_reason = ?4 AND sent_at IS NULL \
         AND failed_reason IS NULL AND dispatch_reserved_at IS NULL \
         AND recovery_reason IS NULL AND {NON_OPENCODE_PENDING_PREDICATE}"
        ),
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
            // 历史占位也可能已写入正文，允许追加核对标记，保留占位及 token。
            &format!(
                "UPDATE main.inject_queue SET recovery_reason = ?2 WHERE id = ?1
                AND {VISIBLE_PREDICATE} AND {NON_OPENCODE_PENDING_PREDICATE}"
            ),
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
        &format!(
            "UPDATE main.inject_queue SET failed_reason = ?2 WHERE id = ?1
         AND {PENDING_PREDICATE} AND {NON_OPENCODE_PENDING_PREDICATE}"
        ),
        params![id, reason],
    )?;
    if affected == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

/// 撤回：仅当 id 属于 session_id、且不是 managed、且**未冻结/hold**时才删。
/// managed 行的撤回必须走仲裁取消路径。Task 7a：compat_dispatching/
/// legacy_unknown/legacy_target_missing 等冻结/未知行都可能已出手，不得当普通
/// 待发行删除——只能走只读核对/显式处置。SQL 不引用 OpenCode 仲裁表：旁表缺失/
/// 损坏不得让其它 CLI 的普通撤回失效。
///
/// 兼容口：保留 bool 语义（旧测试/旧调用不变），错误（含伴表 FK RESTRICT）折叠为
/// false。需要区分“不存在”和“被 FK 限制”的新调用方用 [`retract_checked_conn`]。
pub fn retract_conn(conn: &Connection, session_id: &str, id: i64) -> bool {
    matches!(retract_checked_conn(conn, session_id, id), Ok(true))
}

/// 撤回的可区分错误版本：`Ok(false)` = 目标不存在/不满足行内 guard；
/// `Err` 原样上抛（含 `SQLITE_CONSTRAINT_FOREIGNKEY`，调用方可用
/// [`is_foreign_key_constraint`] 归因为 OpenCode 伴表限制，而不是 not_found）。
pub fn retract_checked_conn(
    conn: &Connection,
    session_id: &str,
    id: i64,
) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "DELETE FROM main.inject_queue \
         WHERE session_id COLLATE BINARY = ?1 AND id = ?2 \
           AND identity_source COLLATE BINARY <> 'managed' \
           AND action_id IS NULL \
           AND frozen_reason IS NULL \
           AND dispatch_hold IS NULL",
        params![session_id, id],
    )?;
    Ok(changed > 0)
}

/// 是否为外键 RESTRICT 触发的约束错误（伴表 `opencode_legacy_targets.queue_id`
/// 指向该队列行时，普通 DELETE 会被真实 FK 挡住；不得误报 not_found）。
pub fn is_foreign_key_constraint(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(inner, _)
            if inner.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
    )
}

/// 按 id 查单行（测试观察 sent_at / failed_reason 落库）
pub fn get_conn(conn: &Connection, id: i64) -> Option<QueueRow> {
    let sql = format!("SELECT {COLS} FROM main.inject_queue WHERE id = ?1");
    conn.query_row(&sql, [id], row_to_queue)
        .optional()
        .ok()
        .flatten()
}

/// 单行独立 hold（只读 inject_queue 本行，不查 OpenCode 旁表）。端点据此把
/// “被 hold 拒绝”回成可归因冲突，而不是静默 not_found。
pub fn dispatch_hold_conn(conn: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    if id <= 0 {
        return Ok(None);
    }
    conn.query_row(
        "SELECT dispatch_hold FROM main.inject_queue WHERE id = ?1",
        [id],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .map(|value| value.flatten())
}

/// 端点回执用的权威持久状态（Task 7a）：只按**原 queue id**读取实际行，
/// 不借用其它轮次的 FlushOutcome。`PendingUnknown` 覆盖 compat 认领中、旧冻结、
/// 未知/畸形状态；`Failed` 只用于已有 failed_reason 的终态墓碑。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueItemState {
    Missing,
    PendingReady,
    PendingUnknown,
    Sent,
    Submitted,
    Failed(String),
}

pub fn queue_item_state_conn(
    conn: &Connection,
    session_id: &str,
    id: i64,
) -> rusqlite::Result<QueueItemState> {
    if id <= 0 {
        return Ok(QueueItemState::Missing);
    }
    let row = conn
        .query_row(
            "SELECT sent_at, failed_reason, frozen_reason, compat_delivery, \
                    identity_source, action_id, agent_type, device_id, session_id, \
                    dispatch_hold \
             FROM main.inject_queue \
             WHERE id = ?1 AND session_id COLLATE BINARY = ?2",
            params![id, session_id],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, Option<String>>(9)?,
                ))
            },
        )
        .optional()?;
    let Some((
        sent_at,
        failed_reason,
        frozen_reason,
        compat_delivery,
        identity_source,
        action_id,
        agent_type,
        _row_device_id,
        _row_session_id,
        dispatch_hold,
    )) = row
    else {
        return Ok(QueueItemState::Missing);
    };
    if sent_at.is_some() {
        // sent_at 终态必须与仲裁/兼容投递证据一致；矛盾（managed 非 sent/submitted，
        // 或 compat_delivery 不是 sent/submitted）一律投影 unknown，绝不默认 Sent。
        if agent_type == "opencode"
            && identity_source == "managed"
            && action_id.as_deref().is_some_and(|value| !value.is_empty())
        {
            let state: Option<String> = conn
                .query_row(
                    "SELECT state FROM main.opencode_action_arbitration \
                     WHERE legacy_queue_id = ?1 AND channel = 'legacy'",
                    [id],
                    |row| row.get(0),
                )
                .optional()?;
            return Ok(match state.as_deref() {
                Some("sent") => QueueItemState::Sent,
                Some("submitted") => QueueItemState::Submitted,
                _ => QueueItemState::PendingUnknown,
            });
        }
        return Ok(match compat_delivery.as_deref() {
            Some("sent") => QueueItemState::Sent,
            Some("submitted") => QueueItemState::Submitted,
            // 非 OpenCode：HEAD 只有 sent_at 一个成功终态，没有 sent/submitted 二分；
            // 回归原入口后 mark_sent 不会写 compat_delivery，仍应按已发送回执。
            _ if agent_type != "opencode" => QueueItemState::Sent,
            _ => QueueItemState::PendingUnknown,
        });
    }
    if let Some(reason) = failed_reason {
        if reason == "legacy_cancelled"
            || frozen_reason
                .as_deref()
                .is_some_and(|value| value.starts_with(COMPAT_DISPATCH_PREFIX))
        {
            return Ok(QueueItemState::PendingUnknown);
        }
        return Ok(QueueItemState::Failed(reason));
    }
    if frozen_reason.is_some() || dispatch_hold.is_some() {
        return Ok(QueueItemState::PendingUnknown);
    }
    // Task 7a：ready 必须与真实派发选择**同一持久证据**（COMPAT/MANAGED 谓词、
    // 仲裁关联、原目标、身份/action 全量核对）。缺关联/查询失败一律 unknown，
    // 绝不因裸 queue id 或单一 compat_delivery 字段放行。
    Ok(if is_dispatchable_conn(conn, id)? {
        QueueItemState::PendingReady
    } else {
        QueueItemState::PendingUnknown
    })
}

/// 某条目在会话 pending 列表中的 1-based 位次；不在 pending → 0。查询失败原样
/// 返回 Err（端点不得把读取失败当成“位次 0/仍在排队”）。
pub fn pending_position_conn(
    conn: &Connection,
    session_id: &str,
    id: i64,
) -> rusqlite::Result<i64> {
    if id <= 0 {
        return Ok(0);
    }
    let exists: bool = conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM main.inject_queue WHERE id = ?1 \
             AND session_id COLLATE BINARY = ?2 AND {PENDING_PREDICATE})"
        ),
        params![id, session_id],
        |row| row.get::<_, i64>(0),
    )? != 0;
    if !exists {
        return Ok(0);
    }
    conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 \
             AND agent_type COLLATE BINARY = (SELECT agent_type FROM main.inject_queue WHERE id = ?2) \
             AND {PENDING_PREDICATE} AND id <= ?2"
        ),
        params![session_id, id],
        |row| row.get::<_, i64>(0),
    )
}

/// 同一只读事务内取某条目的持久状态与 pending 位次（端点回执必须同快照，不能
/// 先读状态再另开一次查询拿位次）。状态/位次任一读取失败原样 Err（调用方回 unknown）。
pub fn queue_item_view_conn(
    conn: &Connection,
    session_id: &str,
    id: i64,
) -> rusqlite::Result<(QueueItemState, i64)> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Deferred)?;
    let state = queue_item_state_conn(&tx, session_id, id)?;
    let position = if state == QueueItemState::PendingReady {
        pending_position_conn(&tx, session_id, id)?
    } else {
        0
    };
    tx.commit()?;
    Ok((state, position))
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
        "SELECT session_id FROM main.inject_queue WHERE {PENDING_PREDICATE} GROUP BY session_id COLLATE BINARY ORDER BY MIN(id) ASC"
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
        format!("SELECT COUNT(DISTINCT session_id COLLATE BINARY) FROM main.inject_queue WHERE {PENDING_PREDICATE}");
    conn.query_row(&sql, [], |r| r.get(0)).unwrap_or_else(|e| {
        log::error!("inject_queue 统计 pending 会话失败: {e}");
        0
    })
}

/// 某会话未决行数（native 路由切换屏障用）。保留、占位、待核对均阻塞切换，使用
/// [`VISIBLE_PREDICATE`]。与上面几个消费方不同，这里**把错误交还调用方**：查询失败
/// 不能被当成「没有未决」（空 pending 是「无阻塞」的证据，不是失败的默认值）。
pub(crate) fn count_opencode_pending_for_session_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND agent_type COLLATE BINARY = 'opencode' AND {VISIBLE_PREDICATE}"
    );
    conn.query_row(&sql, [session_id], |r| r.get(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 与生产启动顺序一致（init → migrate）：伴表/守卫触发器由 migrate 专属域建齐。
        crate::database::migration::migrate(&conn).unwrap();
        conn
    }

    /// claim 资格要求伴表原目标行存在（无目标旧行拒认领）；期望 Claimed 的
    /// 用例经 plain reserve 入队后须补播种目标行（与生产 reserve_legacy_with_target 同形）。
    fn seed_legacy_target(
        conn: &Connection,
        queue_id: i64,
        device: &str,
        session: &str,
        action: &str,
    ) {
        conn.execute(
            "INSERT INTO main.opencode_legacy_targets \
             (queue_id, device_id, session_id, action_id, service_id, runtime_pid, \
              runtime_started_at_ms, service_creation, window_pid, window_started_at_ms, \
              window_creation, window_boot, launch_form, topology, directory, project_id, \
              route_state, route_version) \
             VALUES (?1, ?2, ?3, ?4, 'svc', 1, 1, 1, 1, 1, 1, 'boot', 'tui', 'single', '/a', NULL, NULL, NULL)",
            rusqlite::params![queue_id, device, session, action],
        )
        .unwrap();
    }

    #[test]
    fn unowned_writes_and_explicit_preflight_reject_other_tracks_and_terminal_rows() {
        let c = mem();
        for guard in [
            "sent_at=3",
            "failed_reason='failed'",
            "identity_source='managed'",
            "agent_type='opencode'",
            "action_id='foreign'",
            "compat_delivery='not_sent'",
            "frozen_reason='legacy_unknown'",
            "dispatch_hold='legacy_arbitration_ref'",
        ] {
            let id = enqueue_conn(&c, "s", "claude", "d", "p", "msg", 1);
            c.execute(
                &format!("UPDATE inject_queue SET {guard} WHERE id=?1"),
                [id],
            )
            .unwrap();
            let before = get_conn(&c, id).unwrap();
            assert!(
                non_opencode_visible_for_dispatch_conn(&c, id)
                    .unwrap()
                    .is_none(),
                "{guard}"
            );
            assert!(
                mark_failed_unowned_conn(&c, id, "failed").is_err(),
                "{guard}"
            );
            assert!(mark_held_conn(&c, id, "held", None).is_err(), "{guard}");
            assert!(
                !mark_recovery_conn(&c, id, "unknown", None).unwrap(),
                "{guard}"
            );
            assert_eq!(get_conn(&c, id).unwrap(), before, "{guard}");
        }
    }

    #[test]
    fn unowned_failure_cannot_hide_unresolved_delivery() {
        let c = mem();
        for guard in [
            "recovery_reason='unknown'",
            "held_reason='held'",
            "dispatch_reserved_at=2",
        ] {
            let id = enqueue_conn(&c, "s", "claude", "d", "p", "msg", 1);
            c.execute(
                &format!("UPDATE inject_queue SET {guard} WHERE id=?1"),
                [id],
            )
            .unwrap();
            let before = get_conn(&c, id).unwrap();
            assert!(mark_failed_unowned_conn(&c, id, "failed").is_err());
            assert_eq!(get_conn(&c, id).unwrap(), before);
        }
    }

    #[test]
    fn dispatch_claims_respect_other_track_and_fifo() {
        use crate::database::dao::opencode_action_arbitration::enqueue_without_id;
        let c = mem();
        let id = enqueue_conn(&c, "s", "claude", "d", "p", "head", 1);
        let next = enqueue_conn(&c, "s", "claude", "d", "p", "next", 2);
        for guard in [
            "frozen_reason='legacy_unknown'",
            "dispatch_hold='legacy_arbitration_ref'",
        ] {
            c.execute(
                &format!("UPDATE inject_queue SET {guard} WHERE id=?1"),
                [id],
            )
            .unwrap();
            assert!(claim_dispatch_reserved_conn(&c, id, 3).unwrap().is_none());
            assert_eq!(
                next_pending_for_tool_conn(&c, "s", "claude").unwrap().id,
                next
            );
            assert!(mark_held_conn(&c, id, "held", None).is_err());
            assert!(!mark_recovery_conn(&c, id, "unknown", None).unwrap());
            c.execute(
                "UPDATE inject_queue SET held_reason='held' WHERE id=?1",
                [id],
            )
            .unwrap();
            assert!(claim_dispatch_reserved_from_held_conn(&c, id, "held", 3)
                .unwrap()
                .is_none());
            c.execute("UPDATE inject_queue SET frozen_reason=NULL,dispatch_hold=NULL,held_reason=NULL WHERE id=?1",[id]).unwrap();
        }
        let oc = enqueue_without_id(&c, "d", "s", "opencode", "p", "compat").unwrap();
        let row = get_conn(&c, oc).unwrap();
        assert!(claim_dispatch_reserved_conn(&c, oc, 3).unwrap().is_none());
        for state in [
            "held_reason='held'",
            "dispatch_reserved_at=3",
            "recovery_reason='unknown'",
        ] {
            c.execute(
                &format!("UPDATE inject_queue SET {state} WHERE id IN (?1,?2)"),
                params![id, oc],
            )
            .unwrap();
            assert!(next_pending_for_tool_conn(&c, "s", "claude").is_none());
            assert!(next_pending_for_tool_conn(&c, "s", "opencode").is_none());
            assert_eq!(count_opencode_pending_for_session_conn(&c, "s").unwrap(), 1);
            assert_eq!(
                frozen_opencode_pending_metadata(&c, "s", "d").unwrap(),
                vec![(oc, row.enqueued_at)]
            );
            assert!(!claim_compat_dispatch_conn(&c, &row, &new_compat_attempt_token()).unwrap());
            c.execute("UPDATE inject_queue SET held_reason=NULL,dispatch_reserved_at=NULL,recovery_reason=NULL",[]).unwrap();
        }
        assert!(claim_compat_dispatch_conn(&c, &row, &new_compat_attempt_token()).unwrap());
    }

    #[test]
    fn frozen_open_code_stays_in_pending_barrier_but_not_dispatch() {
        let c = mem();
        let id = enqueue_conn(&c, "s", "opencode", "d", "phone", "message", 1);
        c.execute(
            "UPDATE inject_queue SET frozen_reason='legacy_unknown' WHERE id=?1",
            [id],
        )
        .unwrap();
        assert_eq!(pending_for_session_conn(&c, "s").len(), 1);
        assert_eq!(count_opencode_pending_for_session_conn(&c, "s").unwrap(), 1);
        assert!(next_dispatchable_pending_conn(&c, "s").unwrap().is_none());
    }

    #[test]
    fn undispatchable_opencode_rows_do_not_block_valid_fifo() {
        use crate::database::dao::opencode_action_arbitration as a;
        let c = mem();
        let unknown = enqueue_conn(&c, "s", "opencode", "d", "phone", "unknown", 1);
        let frozen = a::enqueue_without_id(&c, "d", "s", "opencode", "phone", "frozen").unwrap();
        c.execute(
            "UPDATE inject_queue SET frozen_reason='legacy_unknown' WHERE id=?1",
            [frozen],
        )
        .unwrap();
        let missing = enqueue_conn(&c, "s", "opencode", "d", "phone", "missing", 3);
        c.execute(
            "UPDATE inject_queue SET identity_source='managed',action_id='missing' WHERE id=?1",
            [missing],
        )
        .unwrap();
        let payload = a::LegacyEnqueue {
            agent_type: "opencode",
            device_name: "phone",
            content: "claimed",
            enqueued_at: 4,
        };
        a::reserve(
            &c,
            "d",
            "s",
            "claimed",
            a::Channel::Legacy,
            None,
            Some(&payload),
        )
        .unwrap();
        let claimed = a::legacy_queue_id(&c, "d", "s", "claimed")
            .unwrap()
            .unwrap();
        seed_legacy_target(&c, claimed, "d", "s", "claimed");
        assert_eq!(
            a::claim_legacy_for_queue(&c, claimed).unwrap(),
            a::QueueClaim::Claimed
        );
        let valid = a::enqueue_without_id(&c, "d", "s", "opencode", "phone", "valid").unwrap();
        for id in [unknown, frozen, missing, claimed] {
            assert!(is_pending_conn(&c, id).unwrap());
            assert!(!is_dispatchable_conn(&c, id).unwrap());
        }
        assert_eq!(pending_for_session_conn(&c, "s").len(), 5);
        assert_eq!(count_opencode_pending_for_session_conn(&c, "s").unwrap(), 5);
        assert_eq!(
            next_dispatchable_pending_conn(&c, "s").unwrap().unwrap().id,
            valid
        );
        a::reserve(
            &c,
            "d",
            "s",
            "managed",
            a::Channel::Legacy,
            None,
            Some(&payload),
        )
        .unwrap();
        let managed = a::legacy_queue_id(&c, "d", "s", "managed")
            .unwrap()
            .unwrap();
        seed_legacy_target(&c, managed, "d", "s", "managed");
        let row = get_conn(&c, valid).unwrap();
        let token = new_compat_attempt_token();
        assert!(claim_compat_dispatch_conn(&c, &row, &token).unwrap());
        settle_compat_dispatch_conn(&c, &row, &token, CompatSettle::Sent, None).unwrap();
        assert_eq!(
            next_dispatchable_pending_conn(&c, "s").unwrap().unwrap().id,
            managed
        );
        assert_eq!(
            a::claim_legacy_for_queue(&c, managed).unwrap(),
            a::QueueClaim::Claimed
        );
    }

    #[test]
    fn other_cli_queue_skips_managed_conflicts_and_keeps_valid_rows() {
        use crate::database::dao::opencode_action_arbitration as a;
        let c = mem();
        let payload = a::LegacyEnqueue {
            agent_type: "opencode",
            device_name: "p",
            content: "x",
            enqueued_at: 1,
        };
        a::reserve(
            &c,
            "d",
            "s",
            "managed",
            a::Channel::Legacy,
            None,
            Some(&payload),
        )
        .unwrap();
        let bad = a::legacy_queue_id(&c, "d", "s", "managed")
            .unwrap()
            .unwrap();
        c.execute(
            "UPDATE inject_queue SET agent_type='claude' WHERE id=?1",
            [bad],
        )
        .unwrap();
        let managed_no_link = enqueue_conn(&c, "s", "codex", "d", "p", "bad", 2);
        c.execute(
            "UPDATE inject_queue SET identity_source='managed',action_id='missing' WHERE id=?1",
            [managed_no_link],
        )
        .unwrap();
        let disguised = enqueue_conn(&c, "s", "codex", "d", "p", "linked", 3);
        // 伪装行须带 managed 身份标记（identity_source/action_id）才构成「托管冲突」：
        // 非 OpenCode 谓词按设计不引用仲裁旁表（旁表缺失不得阻断其它 CLI 选取），
        // 仅靠仲裁链接不足以让本行退出普通候选——与 bad/managed_no_link 同口径。
        c.execute(
            "UPDATE inject_queue SET identity_source='managed',action_id='linked' WHERE id=?1",
            [disguised],
        )
        .unwrap();
        // codex 行挂 legacy 仲裁是守卫引入前的损坏形态：先卸 guard_insert 再播种
        // （守卫在生产路径正确拒绝此类伪装登记，本例测的是选取层对存量行的跳过）。
        c.execute_batch("DROP TRIGGER IF EXISTS main.opencode_arbitration_guard_insert;")
            .unwrap();
        c.execute("INSERT INTO opencode_action_arbitration(device_id,session_id,action_id,channel,state,legacy_queue_id,created_at) VALUES('d','s','linked','legacy','reserved',?1,1)",[disguised]).unwrap();
        let frozen = enqueue_conn(&c, "s", "claude", "d", "p", "frozen", 4);
        c.execute(
            "UPDATE inject_queue SET frozen_reason='legacy_unknown' WHERE id=?1",
            [frozen],
        )
        .unwrap();
        let good = enqueue_conn(&c, "s", "claude", "d", "p", "valid", 5);
        assert_eq!(
            a::claim_legacy_for_queue(&c, bad).unwrap(),
            a::QueueClaim::Refused
        );
        for id in [bad, managed_no_link, disguised, frozen] {
            assert!(!is_dispatchable_conn(&c, id).unwrap());
        }
        assert_eq!(
            next_dispatchable_pending_conn(&c, "s").unwrap().unwrap().id,
            good
        );
        assert_eq!(
            next_non_opencode_pending_conn(&c, "s").unwrap().unwrap().id,
            good
        );
        assert_eq!(pending_for_session_conn(&c, "s").len(), 5);
    }

    #[test]
    fn existing_nonpositive_ids_cannot_be_selected_or_claimed() {
        use crate::database::dao::opencode_action_arbitration as a;
        let c = mem();
        // 负 id 仲裁行是守卫触发器引入前的存量损坏形态：先卸 guard_insert 再播种，
        // 否则生产守卫会正确拒绝负指针插入、测不到选取/认领的拒绝面。
        c.execute_batch("DROP TRIGGER IF EXISTS main.opencode_arbitration_guard_insert;")
            .unwrap();
        c.execute_batch("INSERT INTO inject_queue(id,session_id,agent_type,device_id,device_name,content,enqueued_at,identity_source,action_id) VALUES(-2,'s','opencode','d','p','managed',1,'managed','a'),(0,'s','opencode','d','p','no-id',2,'no_id',NULL),(-1,'s','claude','d','p','other',3,'unknown',NULL),(1,'s','claude','d','p','good',4,'unknown',NULL); INSERT INTO opencode_action_arbitration(device_id,session_id,action_id,channel,state,legacy_queue_id,created_at) VALUES('d','s','a','legacy','reserved',-2,1);").unwrap();
        assert_eq!(
            a::claim_legacy_for_queue(&c, 0).unwrap(),
            a::QueueClaim::Refused
        );
        assert_eq!(
            a::claim_legacy_for_queue(&c, -2).unwrap(),
            a::QueueClaim::Refused
        );
        assert!(!a::claim_legacy(&c, "d", "s", "a").unwrap());
        for id in [-2, -1, 0] {
            assert!(!is_dispatchable_conn(&c, id).unwrap());
        }
        assert_eq!(
            next_dispatchable_pending_conn(&c, "s").unwrap().unwrap().id,
            1
        );
        assert_eq!(
            next_non_opencode_pending_conn(&c, "s").unwrap().unwrap().id,
            1
        );
        assert_eq!(pending_for_session_conn(&c, "s").len(), 4);
    }

    #[test]
    fn owner_queries_use_binary_identity_with_nocase_columns() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT COLLATE NOCASE NOT NULL,agent_type TEXT NOT NULL,device_id TEXT COLLATE NOCASE NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT,action_id TEXT,identity_source TEXT NOT NULL DEFAULT 'unknown',frozen_reason TEXT,held_reason TEXT,dispatch_reserved_at INTEGER,dispatch_token TEXT,recovery_reason TEXT); INSERT INTO inject_queue VALUES(1,'session','opencode','device','p','a',1,NULL,NULL,NULL,'unknown',NULL,NULL,NULL,NULL,NULL),(2,'Session','opencode','Device','p','b',2,NULL,NULL,NULL,'unknown',NULL,NULL,NULL,NULL,NULL);").unwrap();
        crate::database::schema::init(&c).unwrap();
        assert_eq!(pending_for_session_conn(&c, "session").len(), 1);
        assert_eq!(
            count_opencode_pending_for_session_conn(&c, "session").unwrap(),
            1
        );
        assert_eq!(
            frozen_opencode_pending_metadata(&c, "session", "device")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            crate::database::dao::opencode_action_arbitration::queue_count(&c, "device", "session"),
            1
        );
        assert_eq!(count_pending_sessions_conn(&c), 2);
        c.execute_batch("INSERT INTO inject_queue VALUES(3,'Session','opencode','device','p','c',3,NULL,NULL,NULL,'unknown',NULL,NULL,NULL,NULL,NULL),(4,'session','opencode','Device','p','d',4,NULL,NULL,NULL,'unknown',NULL,NULL,NULL,NULL,NULL);").unwrap();
        assert_eq!(pending_for_session_conn(&c, "session").len(), 2);
        assert_eq!(
            count_opencode_pending_for_session_conn(&c, "session").unwrap(),
            2
        );
        assert_eq!(
            frozen_opencode_pending_metadata(&c, "session", "device").unwrap(),
            vec![(1, 1)]
        );
        assert_eq!(
            frozen_opencode_pending_metadata(&c, "Session", "device").unwrap(),
            vec![(3, 3)]
        );
        assert_eq!(
            frozen_opencode_pending_metadata(&c, "session", "Device").unwrap(),
            vec![(4, 4)]
        );
        assert_eq!(
            crate::database::dao::opencode_action_arbitration::queue_count(&c, "device", "session"),
            1
        );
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
