// 注入队列表 DAO（M7）：每会话 FIFO 待发消息账本
// （jumped 死列已删，P3 Task 7：该表未随任何发布版出库，直接改定义免迁移；
// 插队语义走 flush_given 的 jump 入参 + 审计 action=jump，不需要列）
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// SELECT 列清单（顺序与 row_to_queue 对齐）
const COLS: &str = "id, session_id, agent_type, device_id, device_name, content, enqueued_at, sent_at, failed_reason, action_id, identity_source, frozen_reason";

/// pending 谓词单源（sent_at / failed_reason 均空 = 待发）：全部 pending 查询共用本
/// 常量——口径漂移在源头不可能（改谓词必动此一处，四处查询同步生效；评审 Minor 7）
const PENDING_PREDICATE: &str = "sent_at IS NULL AND failed_reason IS NULL";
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
        action_id: row.get(9)?,
        identity_source: row.get(10)?,
        frozen_reason: row.get(11)?,
    })
}

/// 队列行：sent_at / failed_reason 均为空 = 待发（pending）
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
    let non_opencode = format!("SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND {PENDING_PREDICATE} AND {NON_OPENCODE_PENDING_PREDICATE} ORDER BY id ASC LIMIT 1");
    let non_opencode_row = conn
        .query_row(&non_opencode, [session_id], row_to_queue)
        .optional()?;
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
    let sql = format!(
        "SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND agent_type COLLATE BINARY = ?2 AND {PENDING_PREDICATE} AND {NON_OPENCODE_PENDING_PREDICATE} ORDER BY id ASC LIMIT 1"
    );
    conn.query_row(&sql, params![session_id, agent_type], row_to_queue)
        .optional()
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

/// 某会话全部待发消息（pending 谓词见 [`PENDING_PREDICATE`] 单源），FIFO（按 id 升序）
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

/// 队首：该会话最小 id 的待发行（pending 谓词见 [`PENDING_PREDICATE`] 单源）
pub fn next_pending_conn(conn: &Connection, session_id: &str) -> Option<QueueRow> {
    let sql = format!(
        "SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND {PENDING_PREDICATE} ORDER BY id ASC LIMIT 1"
    );
    conn.query_row(&sql, [session_id], row_to_queue)
        .optional()
        .ok()
        .flatten()
}

pub(crate) fn next_non_opencode_pending_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<Option<QueueRow>> {
    // 只用非 OpenCode 谓词：本函数不返回 OpenCode 行，也不引用伴表。
    let sql = format!(
        "SELECT {COLS} FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND {PENDING_PREDICATE} AND {NON_OPENCODE_PENDING_PREDICATE} ORDER BY id ASC LIMIT 1"
    );
    conn.query_row(&sql, [session_id], row_to_queue).optional()
}

pub(crate) fn frozen_opencode_pending_metadata(
    conn: &Connection,
    session_id: &str,
    device_id: &str,
) -> rusqlite::Result<Vec<(i64, i64)>> {
    let sql = format!(
        "SELECT id, enqueued_at FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND device_id COLLATE BINARY = ?2 AND agent_type COLLATE BINARY = 'opencode' AND {PENDING_PREDICATE} ORDER BY id ASC"
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(params![session_id, device_id], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    rows.collect()
}

/// 标记已发送（落 sent_at，行保留作审计痕迹）。
///
/// 托管边界：managed 行不得经此旁路改 sent_at——它们只能由
/// `opencode_action_arbitration::settle_legacy_for_queue` 在同一事务结算。
/// 非 OpenCode 行沿用 HEAD 的按 id 结算，SQL **不引用 OpenCode 仲裁表**：
/// 旁表缺失/损坏不得让其它 CLI 的已发送行留在 pending 造成重投。
///
/// **结算失败 ⇒ 冻结防重投（安全不变量）**：本函数只在注入**已经发生**后由
/// `inject::queue` 调用。若 `SET sent_at` 返回 Err（如测试用 trigger 让
/// `UPDATE OF sent_at` 失败、真实环境磁盘/约束故障），该行仍满足 pending
/// 谓词（`sent_at/failed_reason/frozen_reason/dispatch_hold` 全空），重开库后
/// 的下一轮 sweep / `flush_one` 会再次选中同一行 → **真实重复投递**。因此
/// 失败分支必须做一次最小 fallback 冻结：把该行写成 `frozen_reason =
/// 'legacy_unknown'`（结果未知、不可再投），候选谓词（`frozen_reason IS NULL`）
/// 随即排除它，绝不自动重发；处置只能走只读核对/人工。
///
/// fallback 的 WHERE 与上面的正常结算**逐项一致**（仍 pending、未冻结/未 hold、
/// `identity_source <> 'managed'` 且 `action_id IS NULL`），只在该行确为普通
/// 未结算 pending 时落冻结——managed/原生/已 hold 行不被放宽写入。
/// fallback 本身失败时保留原错误日志并单独 error 告警（不 panic、不静默），
/// 该行会退化为现状（仍 pending，需人工核对）。
pub fn mark_sent_conn(conn: &Connection, id: i64, now: i64) {
    if let Err(e) = conn.execute(
        "UPDATE main.inject_queue SET sent_at = ?2 \
         WHERE id = ?1 AND sent_at IS NULL AND failed_reason IS NULL \
           AND frozen_reason IS NULL \
           AND dispatch_hold IS NULL \
           AND identity_source COLLATE BINARY <> 'managed' \
           AND action_id IS NULL",
        params![id, now],
    ) {
        log::error!("inject_queue 标记已发失败: {e}");
        // 注入已发生但 sent_at 没落上 ⇒ 冻结为结果未知，阻止下一轮再投。
        match conn.execute(
            "UPDATE main.inject_queue SET frozen_reason = 'legacy_unknown' \
             WHERE id = ?1 AND sent_at IS NULL AND failed_reason IS NULL \
               AND frozen_reason IS NULL \
               AND dispatch_hold IS NULL \
               AND identity_source COLLATE BINARY <> 'managed' \
               AND action_id IS NULL",
            params![id],
        ) {
            Ok(0) => log::warn!(
                "inject_queue 标记已发失败后的冻结未命中（行 {id} 已结算或被 guard 排除）"
            ),
            Ok(_) => log::warn!(
                "inject_queue 标记已发失败，已将行 {id} 冻结为 legacy_unknown（防重复投递）"
            ),
            Err(freeze_err) => log::error!(
                "inject_queue 标记已发失败后的冻结也失败（行 {id} 可能仍 pending，需人工核对）: {freeze_err}"
            ),
        }
    }
}

/// 标记失败（落 failed_reason，行保留作审计痕迹）。
///
/// **failed_reason 单向写，无「清 NULL」路径（M4 复核定案）**：全代码库对本表仅有的
/// 四条写语句 = INSERT（只建新行）/ `SET sent_at` / `SET failed_reason`（本函数，非 NULL
/// 才算 pending 之外）/ DELETE——没有任何路径把既有行的 failed_reason 写回 NULL，失败行
/// 以 failed_reason 非 NULL 永久留在表内，对一切 pending 消费方不可见（含周期兜底
/// sweep，同 [`PENDING_PREDICATE`] 口径），不存在重投。远端重试是**另入一行新行**
/// （新自增 id，failed_reason NULL）——按 content 而非 id 观察库表的快照 diff 会把
/// 重试新行误读为「失败行 failed_reason 被清空」（Mac 验收 §七-5 即此观察假象）
///
/// 托管边界同 [`mark_sent_conn`]：managed 行不得经旁路落失败；SQL 不引用
/// OpenCode 仲裁表，旁表缺失/损坏不得阻断其它 CLI 的失败结算。
pub fn mark_failed_conn(conn: &Connection, id: i64, reason: &str) {
    if let Err(e) = conn.execute(
        "UPDATE main.inject_queue SET failed_reason = ?2 \
         WHERE id = ?1 AND sent_at IS NULL AND failed_reason IS NULL \
           AND frozen_reason IS NULL \
           AND dispatch_hold IS NULL \
           AND identity_source COLLATE BINARY <> 'managed' \
           AND action_id IS NULL",
        params![id, reason],
    ) {
        log::error!("inject_queue 标记失败失败: {e}");
    }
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

/// 某会话未决行数（native 路由切换屏障用）。**口径同源**：谓词仍是
/// [`PENDING_PREDICATE`]。与上面几个消费方不同，这里**把错误交还调用方**：查询失败
/// 不能被当成「没有未决」（空 pending 是「无阻塞」的证据，不是失败的默认值）。
pub(crate) fn count_opencode_pending_for_session_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) FROM main.inject_queue WHERE session_id COLLATE BINARY = ?1 AND agent_type COLLATE BINARY = 'opencode' AND {PENDING_PREDICATE}"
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
        mark_sent_conn(&c, valid, 10);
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
        c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT COLLATE NOCASE NOT NULL,agent_type TEXT NOT NULL,device_id TEXT COLLATE NOCASE NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT,action_id TEXT,identity_source TEXT NOT NULL DEFAULT 'unknown',frozen_reason TEXT); INSERT INTO inject_queue VALUES(1,'session','opencode','device','p','a',1,NULL,NULL,NULL,'unknown',NULL),(2,'Session','opencode','Device','p','b',2,NULL,NULL,NULL,'unknown',NULL);").unwrap();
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
        c.execute_batch("INSERT INTO inject_queue VALUES(3,'Session','opencode','device','p','c',3,NULL,NULL,NULL,'unknown',NULL),(4,'session','opencode','Device','p','d',4,NULL,NULL,NULL,'unknown',NULL);").unwrap();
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
        mark_sent_conn(&c, id, 2000);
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
        mark_failed_conn(&c, id, "device offline");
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
}
