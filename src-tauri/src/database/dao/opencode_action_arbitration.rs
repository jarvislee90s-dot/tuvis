//! OpenCode 跨通道（native / legacy）持久仲裁。
//!
//! 身份固定为 `(device_id, session_id, action_id)`；同一身份只允许一个通道获胜。
//! legacy 获胜时仲裁登记与 `inject_queue` 入队必须处于同一事务，任何入队失败都
//! 回滚登记并向调用方传播错误。派发前用持久 claim 把状态推进到 `dispatching`；
//! 重启时未完成的派发只能转 `unconfirmed`（只待核对，绝不自动重发）。

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};

const TABLE: &str = "main.opencode_action_arbitration";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Native,
    Legacy,
}

impl Channel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Legacy => "legacy",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "native" => Some(Self::Native),
            "legacy" => Some(Self::Legacy),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Won,
    Existing(Channel),
    PayloadConflict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyState {
    Queued,
    Dispatching,
    Sent,
    Submitted,
    Unconfirmed,
    Cancelled,
}

/// legacy 获胜时与仲裁登记同事务写入的队列载荷。
pub struct LegacyEnqueue<'a> {
    pub agent_type: &'a str,
    pub device_name: &'a str,
    pub content: &'a str,
    pub enqueued_at: i64,
}

/// 旧路动作的原始目标证据。
///
/// 这些字段只接受上游真实来源（服务/窗口创建代际与路由证据），不得从当前快照
/// 反推、补造或覆盖；其中 `route_state`/`route_version` 必须同时存在或同时缺失。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTarget {
    pub service_id: String,
    pub runtime_pid: i64,
    pub runtime_started_at_ms: i64,
    pub service_creation: i64,
    pub window_pid: i64,
    pub window_started_at_ms: i64,
    pub window_creation: i64,
    pub window_boot: Option<String>,
    pub launch_form: String,
    pub topology: String,
    pub directory: String,
    pub project_id: Option<String>,
    pub route_state: Option<String>,
    pub route_version: Option<i64>,
}

/// 目标证据是否达到可登记的最低完整性。
///
/// 只做“缺证即拒绝”，不补齐、不猜默认值：进程/窗口身份必须为正，文本身份不能为
/// 空白；路由二元组只允许“全无（已证缺失）”或“全有（已证存在）”，半缺一律拒绝。
fn validate_legacy_target(target: &LegacyTarget) -> rusqlite::Result<()> {
    if target.service_id.trim().is_empty()
        || target.runtime_pid <= 0
        || target.runtime_started_at_ms <= 0
        || target.service_creation <= 0
        || target.window_pid <= 0
        || target.window_started_at_ms <= 0
        || target.window_creation <= 0
        || target.launch_form.trim().is_empty()
        || target.topology.trim().is_empty()
        || target.directory.trim().is_empty()
        || target
            .window_boot
            .as_deref()
            .is_some_and(|v| v.trim().is_empty())
        || target
            .project_id
            .as_deref()
            .is_some_and(|v| v.trim().is_empty())
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    match (target.route_state.as_deref(), target.route_version) {
        (None, None) => Ok(()),
        (Some(state), Some(version)) if !state.trim().is_empty() && version > 0 => Ok(()),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn legacy_target_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LegacyTarget> {
    Ok(LegacyTarget {
        service_id: row.get(0)?,
        runtime_pid: row.get(1)?,
        runtime_started_at_ms: row.get(2)?,
        service_creation: row.get(3)?,
        window_pid: row.get(4)?,
        window_started_at_ms: row.get(5)?,
        window_creation: row.get(6)?,
        window_boot: row.get(7)?,
        launch_form: row.get(8)?,
        topology: row.get(9)?,
        directory: row.get(10)?,
        project_id: row.get(11)?,
        route_state: row.get(12)?,
        route_version: row.get(13)?,
    })
}

/// 按真实 `queue_id` 读取原目标，并显式核对队列行、仲裁行与目标行三者身份。
///
/// FK 可能未启用，因此这里不依赖外键作为唯一防线：任何一方缺失、身份漂移或
/// 通道/关联不一致都返回 `Ok(None)`（不返回可信目标），绝不按新快照补猜。
/// 伴表不存在或 SQL 失败原样返回 `Err`，调用方必须按“无证”拒绝，不得降级放行。
fn legacy_target_for_queue_in(
    conn: &Connection,
    queue_id: i64,
) -> rusqlite::Result<Option<LegacyTarget>> {
    if queue_id <= 0 {
        return Ok(None);
    }
    conn.query_row(
        "SELECT t.service_id, t.runtime_pid, t.runtime_started_at_ms, t.service_creation, \
                t.window_pid, t.window_started_at_ms, t.window_creation, t.window_boot, \
                t.launch_form, t.topology, t.directory, t.project_id, t.route_state, t.route_version \
         FROM main.opencode_legacy_targets t \
         JOIN main.inject_queue q ON q.id = t.queue_id \
              AND q.device_id COLLATE BINARY = t.device_id \
              AND q.session_id COLLATE BINARY = t.session_id \
              AND typeof(q.action_id) = 'text' AND q.action_id <> '' \
              AND q.action_id COLLATE BINARY = t.action_id \
              AND q.agent_type COLLATE BINARY = 'opencode' \
              AND q.identity_source COLLATE BINARY = 'managed' \
         JOIN main.opencode_action_arbitration a ON a.device_id = t.device_id \
              AND a.session_id = t.session_id AND a.action_id = t.action_id \
              AND a.channel = 'legacy' AND a.legacy_queue_id = t.queue_id \
         WHERE t.queue_id = ?1 \
           AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a2 \
                WHERE a2.legacy_queue_id = t.queue_id) = 1",
        [queue_id],
        legacy_target_from_row,
    )
    .optional()
}

/// 已登记旧路动作的真实原目标（按实际队列行读取）。
pub fn legacy_target_for_queue(
    conn: &Connection,
    queue_id: i64,
) -> rusqlite::Result<Option<LegacyTarget>> {
    legacy_target_for_queue_in(conn, queue_id)
}

/// 旧路生产登记入口：仲裁、真实 `inject_queue` 行与不可变原目标同一事务写入。
///
/// 同一身份重放只有在 payload 与目标证据都全等时才返回既有归属；任一不同都只
/// 拒绝（不覆盖既有行、不追加队列行）。历史 native 归属（升级前无仲裁行）同样
/// 只返回 `Existing(Native)`，零写入。
pub fn reserve_legacy_with_target(
    conn: &Connection,
    device: &str,
    session: &str,
    action: &str,
    queue: &LegacyEnqueue<'_>,
    target: &LegacyTarget,
) -> rusqlite::Result<Outcome> {
    if device.is_empty()
        || session.is_empty()
        || action.is_empty()
        || queue.agent_type != "opencode"
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    validate_legacy_target(target)?;
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if let Some((owner, stored)) = existing(&tx, device, session, action)? {
        // 载荷冲突优先于通道归属（与 reserve() 同口径）：同 ID 不同载荷恒为
        // PayloadConflict，不因对端通道不同而降级为 Existing 掩盖冲突。
        if stored
            .as_deref()
            .is_some_and(|value| value != payload_hash(queue.content))
        {
            tx.commit()?;
            return Ok(Outcome::PayloadConflict);
        }
        if owner != Channel::Legacy {
            tx.commit()?;
            return Ok(Outcome::Existing(owner));
        }
        let queue_id: Option<i64> = tx
            .query_row(
                &format!(
                    "SELECT legacy_queue_id FROM {TABLE} \
                     WHERE device_id = ?1 AND session_id = ?2 AND action_id = ?3 AND channel = 'legacy'"
                ),
                params![device, session, action],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let same_target = match queue_id {
            Some(id) if id > 0 => legacy_target_for_queue_in(&tx, id)?.as_ref() == Some(target),
            _ => false,
        };
        tx.commit()?;
        return Ok(if same_target {
            Outcome::Existing(Channel::Legacy)
        } else {
            Outcome::PayloadConflict
        });
    }
    // 升级前的原生动作可能尚无仲裁行；只屏蔽完全相同的动作身份，零写入。
    let historical_native: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.opencode_native_actions WHERE device_id COLLATE BINARY=?1 AND session_id COLLATE BINARY=?2 AND action_id COLLATE BINARY=?3)",
        params![device, session, action],
        |row| row.get(0),
    )?;
    if historical_native {
        tx.commit()?;
        return Ok(Outcome::Existing(Channel::Native));
    }
    let now = chrono::Utc::now().timestamp_millis();
    let inserted = tx.execute(
        "INSERT INTO main.inject_queue \
         (session_id, agent_type, device_id, device_name, content, enqueued_at, action_id, identity_source, compat_delivery) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'managed', 'ready')",
        params![
            session,
            queue.agent_type,
            device,
            queue.device_name,
            queue.content,
            queue.enqueued_at,
            action
        ],
    )?;
    if inserted != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let queue_id = tx.last_insert_rowid();
    if queue_id <= 0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    validate_new_legacy_binding(&tx, queue_id, device, session, action)?;
    let inserted = tx.execute(
        &format!(
            "INSERT INTO {TABLE} \
             (device_id, session_id, action_id, channel, payload_hash, state, legacy_queue_id, created_at) \
             VALUES (?1, ?2, ?3, 'legacy', ?4, 'reserved', ?5, ?6)"
        ),
        params![
            device,
            session,
            action,
            payload_hash(queue.content),
            queue_id,
            now
        ],
    )?;
    if inserted != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let inserted = tx.execute(
        "INSERT INTO main.opencode_legacy_targets \
         (queue_id, device_id, session_id, action_id, service_id, runtime_pid, \
          runtime_started_at_ms, service_creation, window_pid, window_started_at_ms, \
          window_creation, window_boot, launch_form, topology, directory, project_id, \
          route_state, route_version) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        params![
            queue_id,
            device,
            session,
            action,
            target.service_id,
            target.runtime_pid,
            target.runtime_started_at_ms,
            target.service_creation,
            target.window_pid,
            target.window_started_at_ms,
            target.window_creation,
            target.window_boot,
            target.launch_form,
            target.topology,
            target.directory,
            target.project_id,
            target.route_state,
            target.route_version
        ],
    )?;
    if inserted != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.commit()?;
    Ok(Outcome::Won)
}

fn payload_hash(payload: &str) -> String {
    let digest = Sha256::digest(payload.as_bytes());
    let mut hex = String::with_capacity(64);
    use std::fmt::Write;
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn existing(
    conn: &Connection,
    device: &str,
    session: &str,
    action: &str,
) -> rusqlite::Result<Option<(Channel, Option<String>)>> {
    let row: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT channel, payload_hash FROM main.opencode_action_arbitration \
             WHERE device_id = ?1 AND session_id = ?2 AND action_id = ?3",
            params![device, session, action],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(channel, hash)| {
        Channel::parse(&channel)
            .map(|channel| (channel, hash))
            .ok_or(rusqlite::Error::InvalidQuery)
    })
    .transpose()
}

/// 原子登记一次动作身份。`payload` 为可选意图指纹：同身份不同指纹返回
/// [`Outcome::PayloadConflict`]，且不改变既有归属、不追加队列行。
/// DAO 控制边界（2026-12-03）：新 legacy 仲裁插入前，必须在**同一连接/事务**内
/// 证明 `legacy_queue_id` 指向的队列行就是本次刚创建、尚未结算、尚未被其它仲裁
/// 引用的 managed OpenCode 行。SQLite 触发器看不到创建时刻；本函数 + 调用点
/// （`last_insert_rowid` 后立即 Insert 仲裁）构成本实现可审查的事务内控制边界。
fn validate_new_legacy_binding(
    tx: &Connection,
    queue_id: i64,
    device: &str,
    session: &str,
    action: &str,
) -> rusqlite::Result<()> {
    if queue_id <= 0 || action.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let ok: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.inject_queue q \
         WHERE q.id = ?1 \
           AND q.agent_type COLLATE BINARY = 'opencode' \
           AND q.identity_source COLLATE BINARY = 'managed' \
           AND typeof(q.action_id) = 'text' AND q.action_id COLLATE BINARY = ?4 \
           AND q.device_id COLLATE BINARY = ?2 \
           AND q.session_id COLLATE BINARY = ?3 \
           AND q.sent_at IS NULL AND q.failed_reason IS NULL \
           AND q.frozen_reason IS NULL AND q.dispatch_hold IS NULL \
           AND NOT EXISTS (SELECT 1 FROM main.opencode_action_arbitration a \
                           WHERE a.legacy_queue_id = q.id))",
        params![queue_id, device, session, action],
        |row| row.get(0),
    )?;
    if !ok {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

pub fn reserve(
    conn: &Connection,
    device: &str,
    session: &str,
    action: &str,
    channel: Channel,
    payload: Option<&str>,
    legacy: Option<&LegacyEnqueue<'_>>,
) -> rusqlite::Result<Outcome> {
    if channel == Channel::Legacy && action.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if let Some((owner, stored)) = existing(&tx, device, session, action)? {
        if let (Some(payload), Some(stored)) = (payload, stored.as_deref()) {
            if payload_hash(payload) != stored {
                tx.commit()?;
                return Ok(Outcome::PayloadConflict);
            }
        }
        tx.commit()?;
        return Ok(Outcome::Existing(owner));
    }
    let hash = payload.map(payload_hash);
    // 2026-12-03：新关联只允许指向**同一 IMMEDIATE 事务内新建**的 OpenCode 行。
    // 先建队列行，再以已知 legacy_queue_id 插入仲裁；不再 INSERT 后 UPDATE 绑定。
    let queue_id = if channel == Channel::Legacy {
        let enqueue = legacy.ok_or(rusqlite::Error::InvalidQuery)?;
        if enqueue.agent_type != "opencode" {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let inserted = tx.execute(
            "INSERT INTO main.inject_queue \
             (session_id, agent_type, device_id, device_name, content, enqueued_at, action_id, identity_source, compat_delivery) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'managed', 'ready')",
            params![
                session,
                enqueue.agent_type,
                device,
                enqueue.device_name,
                enqueue.content,
                enqueue.enqueued_at,
                action
            ],
        )?;
        if inserted != 1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let queue_id = tx.last_insert_rowid();
        if queue_id <= 0 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        validate_new_legacy_binding(&tx, queue_id, device, session, action)?;
        Some(queue_id)
    } else {
        None
    };
    let inserted = tx.execute(
        &format!(
            "INSERT INTO {TABLE} \
             (device_id, session_id, action_id, channel, payload_hash, state, legacy_queue_id, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'reserved', ?6, ?7)"
        ),
        params![
            device,
            session,
            action,
            channel.as_str(),
            hash,
            queue_id,
            chrono::Utc::now().timestamp_millis()
        ],
    )?;
    if inserted != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.commit()?;
    Ok(Outcome::Won)
}

/// 保留既有调用签名中的上下文参数；旧路身份由三元组仲裁记录管理。
///
/// **证据边界**：本结构只有 service/进程/目录证据，没有窗口创建代际与路由
/// 证据，不能据此构造 [`LegacyTarget`]（禁止补造）。只走本入口的旧行会由
/// 目标守卫触发器标为缺目标，并在认领/选取层被拒绝，直到调用方迁移到
/// [`reserve_legacy_with_target`] 的真实目标登记入口。
pub struct LegacyLedger<'a> {
    pub service_id: &'a str,
    pub runtime_pid: i64,
    pub runtime_started_at_ms: i64,
    pub directory: &'a str,
}

/// 旧路兼容登记入口：按设备、会话及动作三元组原子登记仲裁与队列。
///
/// 本入口不写原目标（上游未提供窗口/路由证据），因此其行不可进入派发；
/// 新生产入口必须使用 [`reserve_legacy_with_target`]。
pub fn reserve_legacy_with_ledger(
    conn: &Connection,
    device: &str,
    session: &str,
    action: &str,
    queue: &LegacyEnqueue<'_>,
    _ledger: &LegacyLedger<'_>,
) -> rusqlite::Result<Outcome> {
    if action.is_empty() || queue.agent_type != "opencode" {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if let Some((owner, stored)) = existing(&tx, device, session, action)? {
        if stored
            .as_deref()
            .is_some_and(|value| value != payload_hash(queue.content))
        {
            tx.commit()?;
            return Ok(Outcome::PayloadConflict);
        }
        tx.commit()?;
        return Ok(Outcome::Existing(owner));
    }
    // 升级前的原生动作可能尚无仲裁行；只屏蔽完全相同的动作身份。
    let historical_native: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.opencode_native_actions WHERE device_id COLLATE BINARY=?1 AND session_id COLLATE BINARY=?2 AND action_id COLLATE BINARY=?3)",
        params![device, session, action], |r| r.get(0),
    )?;
    if historical_native {
        tx.commit()?;
        return Ok(Outcome::Existing(Channel::Native));
    }
    let now = chrono::Utc::now().timestamp_millis();
    // 2026-12-03：同事务先建 OpenCode 队列行，再以已知 legacy_queue_id INSERT；
    // 不再先插仲裁后 UPDATE 后绑。
    let inserted = tx.execute(
        "INSERT INTO main.inject_queue (session_id, agent_type, device_id, device_name, content, enqueued_at, action_id, identity_source, compat_delivery) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'managed', 'ready')",
        params![
            session,
            queue.agent_type,
            device,
            queue.device_name,
            queue.content,
            queue.enqueued_at,
            action
        ],
    )?;
    if inserted != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let queue_id = tx.last_insert_rowid();
    if queue_id <= 0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    validate_new_legacy_binding(&tx, queue_id, device, session, action)?;
    let inserted = tx.execute(
        &format!(
            "INSERT INTO {TABLE} \
             (device_id, session_id, action_id, channel, payload_hash, state, legacy_queue_id, created_at) \
             VALUES (?1, ?2, ?3, 'legacy', ?4, 'reserved', ?5, ?6)"
        ),
        params![device, session, action, payload_hash(queue.content), queue_id, now],
    )?;
    if inserted != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.commit()?;
    Ok(Outcome::Won)
}

pub fn owner(conn: &Connection, device: &str, session: &str, action: &str) -> Option<Channel> {
    existing(conn, device, session, action)
        .ok()
        .flatten()
        .map(|(channel, _)| channel)
}

pub fn queue_count(conn: &Connection, device: &str, session: &str) -> usize {
    conn.query_row(
        "SELECT COUNT(*) FROM main.inject_queue WHERE device_id COLLATE BINARY = ?1 AND session_id COLLATE BINARY = ?2",
        params![device, session],
        |row| row.get::<_, i64>(0),
    )
    .unwrap_or(0)
    .max(0) as usize
}

/// 持久认领：只有 legacy 且仍处于 `reserved` 的第一次调用返回 true。
pub fn claim_legacy(
    conn: &Connection,
    device: &str,
    session: &str,
    action: &str,
) -> rusqlite::Result<bool> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let id: Option<Option<i64>> = tx.query_row(
        "SELECT legacy_queue_id FROM main.opencode_action_arbitration WHERE device_id=?1 AND session_id=?2 AND action_id=?3 AND channel='legacy'",
        params![device, session, action],
        |r| r.get(0),
    ).optional()?;
    let id = id.flatten();
    let claimed = match id {
        Some(id) => claim_legacy_for_queue_in_tx(&tx, id)? == QueueClaim::Claimed,
        None => false,
    };
    tx.commit()?;
    Ok(claimed)
}

/// 按**实际队列行**认领旧通道动作（Task 7a）：
/// - `NotManaged`：已证无 ID 且没有任何仲裁关联的兼容行；
/// - `Claimed`：本次把对应 legacy 动作从 `reserved` 推进到 `dispatching`；
/// - `Refused`：已有认领或未知/重启冻结态，本轮不得投递。
#[derive(Debug, PartialEq, Eq)]
pub enum QueueClaim {
    NotManaged,
    Claimed,
    Refused,
}

/// 第一次终端副作用之前调用：按 `legacy_queue_id` 找到实际行的原归属，
/// 在同一事务内完成认领。请求 B 触发队首 A 时，认领的是 A 的队列行，不是 B。
pub fn claim_legacy_for_queue(conn: &Connection, queue_id: i64) -> rusqlite::Result<QueueClaim> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let result = claim_legacy_for_queue_in_tx(&tx, queue_id)?;
    tx.commit()?;
    Ok(result)
}

fn claim_legacy_for_queue_in_tx(tx: &Connection, queue_id: i64) -> rusqlite::Result<QueueClaim> {
    if queue_id <= 0 {
        return Ok(QueueClaim::Refused);
    }
    // 第 1 步：独立基础行核对，不引用伴表。缺伴表不得影响 no_id/其他 CLI。
    let row: Option<(String, Option<String>, String, String)> = tx
        .query_row(
            "SELECT identity_source, action_id, device_id, session_id FROM main.inject_queue \
             WHERE id=?1 AND agent_type COLLATE BINARY='opencode' \
               AND sent_at IS NULL AND failed_reason IS NULL AND frozen_reason IS NULL \
               AND held_reason IS NULL AND dispatch_reserved_at IS NULL \
               AND dispatch_token IS NULL AND recovery_reason IS NULL \
               AND dispatch_hold IS NULL",
            [queue_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((source, action, device, session)) = row else {
        return Ok(QueueClaim::Refused);
    };
    if source == "no_id" && action.is_none() {
        // 明确 no_id + 无任何仲裁引用 → 合法兼容行。仲裁表不可读时 Err（拒绝）。
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM main.opencode_action_arbitration WHERE legacy_queue_id=?1",
            [queue_id],
            |r| r.get(0),
        )?;
        return Ok(if count == 0 {
            QueueClaim::NotManaged
        } else {
            QueueClaim::Refused
        });
    }
    if source != "managed" || action.as_deref().is_none_or(|value| value.is_empty()) {
        return Ok(QueueClaim::Refused);
    }
    // 第 2 步：仅 managed 才 prepare 引用伴表的资格/目标 SQL。
    let eligible: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.inject_queue q \
         WHERE q.id=?1 AND q.identity_source COLLATE BINARY='managed' \
           AND typeof(q.action_id)='text' AND q.action_id<>'' \
           AND (SELECT COUNT(*) FROM main.opencode_action_arbitration a WHERE a.legacy_queue_id=q.id)=1 \
           AND EXISTS(SELECT 1 FROM main.opencode_action_arbitration a \
                      WHERE a.legacy_queue_id=q.id AND a.channel='legacy' AND a.state='reserved' \
                        AND a.action_id COLLATE BINARY=q.action_id \
                        AND a.device_id COLLATE BINARY=q.device_id \
                        AND a.session_id COLLATE BINARY=q.session_id) \
           AND EXISTS(SELECT 1 FROM main.opencode_legacy_targets t \
                      WHERE t.queue_id=q.id \
                        AND t.device_id COLLATE BINARY=q.device_id \
                        AND t.session_id COLLATE BINARY=q.session_id \
                        AND t.action_id COLLATE BINARY=q.action_id))",
        [queue_id],
        |r| r.get(0),
    )?;
    if !eligible {
        return Ok(QueueClaim::Refused);
    }
    let changed = tx.execute("UPDATE main.opencode_action_arbitration SET state='dispatching' WHERE legacy_queue_id=?1 AND channel='legacy' AND state='reserved' AND action_id=?2 AND device_id=?3 AND session_id=?4", params![queue_id, action.unwrap_or_default(), device, session])?;
    Ok(if changed == 1 {
        QueueClaim::Claimed
    } else {
        QueueClaim::Refused
    })
}

pub fn legacy_queue_id(
    conn: &Connection,
    device: &str,
    session: &str,
    action: &str,
) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        &format!(
            "SELECT legacy_queue_id FROM {TABLE} \n             WHERE device_id = ?1 AND session_id = ?2 AND action_id = ?3 AND channel = 'legacy'"
        ),
        params![device, session, action],
        |row| row.get(0),
    )
    .optional()
    .map(|value| value.flatten())
}

pub fn legacy_state(
    conn: &Connection,
    device: &str,
    session: &str,
    action: &str,
) -> rusqlite::Result<Option<LegacyState>> {
    let state: Option<String> = conn
        .query_row(
            &format!(
                "SELECT state FROM {TABLE} \
                 WHERE device_id = ?1 AND session_id = ?2 AND action_id = ?3 AND channel = 'legacy'"
            ),
            params![device, session, action],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match state.as_deref() {
        Some("reserved") => Some(LegacyState::Queued),
        Some("dispatching") => Some(LegacyState::Dispatching),
        Some("sent") => Some(LegacyState::Sent),
        Some("submitted") => Some(LegacyState::Submitted),
        Some("unconfirmed") => Some(LegacyState::Unconfirmed),
        Some("cancelled") => Some(LegacyState::Cancelled),
        _ => None,
    })
}

/// 只读：按实际 `legacy_queue_id` 取原归属状态（撤回前判断该项是否可能已派发）。
pub fn legacy_state_for_queue(
    conn: &Connection,
    queue_id: i64,
) -> rusqlite::Result<Option<LegacyState>> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?;
    let (source, action, device, session, agent): (String, Option<String>, String, String, String) = tx.query_row(
        "SELECT identity_source,action_id,device_id,session_id,agent_type FROM main.inject_queue WHERE id=?1", [queue_id],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM main.opencode_action_arbitration WHERE legacy_queue_id=?1",
        [queue_id],
        |r| r.get(0),
    )?;
    if source == "no_id" && action.is_none() && count == 0 && agent == "opencode" {
        tx.commit()?;
        return Ok(None);
    }
    let action = action
        .filter(|a| !a.is_empty())
        .ok_or(rusqlite::Error::InvalidQuery)?;
    if source != "managed" || agent != "opencode" || count != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let replay = legacy_replay_state(&tx, &device, &session, &action)?
        .ok_or(rusqlite::Error::InvalidQuery)?;
    if replay.queue_id != Some(queue_id) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.commit()?;
    Ok(Some(replay.state))
}

/// 第一条可能改变外部终端的动作之前调用：把获胜动作推进到 `dispatching`。
pub fn mark_dispatching(
    conn: &Connection,
    device: &str,
    session: &str,
    action: &str,
) -> rusqlite::Result<()> {
    let changed = conn.execute(
        &format!(
            "UPDATE {TABLE} SET state = 'dispatching' \
             WHERE device_id = ?1 AND session_id = ?2 AND action_id = ?3 AND channel = 'native' AND state = 'reserved'"
        ),
        params![device, session, action],
    )?;
    if changed != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacySettle {
    Sent,
    Submitted,
    Unknown,
    Cancelled,
}

/// 同一事务结算实际队列行及唯一仲裁记录；重复结算拒绝。
pub fn settle_legacy_for_queue(
    conn: &Connection,
    queue_id: i64,
    outcome: LegacySettle,
) -> rusqlite::Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    settle_legacy_for_queue_in_tx(&tx, queue_id, outcome)?;
    tx.commit()
}

/// 结算 + 成功/失败审计**同一事务**：任一写失败整体回滚，仲裁仍为 dispatching、
/// 队列行仍持原状态，绝无“业务已终态但审计缺失”。
pub fn settle_legacy_for_queue_with_audit(
    conn: &Connection,
    queue_id: i64,
    outcome: LegacySettle,
    audit: &crate::database::dao::inject_queue::SettlementAudit<'_>,
) -> rusqlite::Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    settle_legacy_for_queue_in_tx(&tx, queue_id, outcome)?;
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

fn settle_legacy_for_queue_in_tx(
    tx: &Connection,
    queue_id: i64,
    outcome: LegacySettle,
) -> rusqlite::Result<()> {
    let (device, session, action): (String, String, String) = tx.query_row(
        "SELECT a.device_id,a.session_id,a.action_id FROM main.opencode_action_arbitration a JOIN main.inject_queue q ON q.id=a.legacy_queue_id AND q.device_id COLLATE BINARY=a.device_id AND q.session_id COLLATE BINARY=a.session_id AND q.action_id COLLATE BINARY=a.action_id AND q.identity_source COLLATE BINARY='managed' AND q.agent_type COLLATE BINARY='opencode' WHERE a.legacy_queue_id=?1 AND a.channel='legacy' AND a.state='dispatching' AND a.action_id<>'' AND (SELECT COUNT(*) FROM main.opencode_action_arbitration WHERE legacy_queue_id=?1)=1", [queue_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let (state, set) = match outcome {
        LegacySettle::Sent => ("sent", "sent_at=?5"),
        LegacySettle::Submitted => ("submitted", "sent_at=?5"),
        LegacySettle::Unknown => ("unconfirmed", "frozen_reason='legacy_unknown'"),
        LegacySettle::Cancelled => ("cancelled", "failed_reason='legacy_cancelled', content=''"),
    };
    let sql = format!("UPDATE main.inject_queue SET {set} WHERE id=?1 AND device_id COLLATE BINARY=?2 AND session_id COLLATE BINARY=?3 AND action_id COLLATE BINARY=?4 AND identity_source COLLATE BINARY='managed' AND agent_type COLLATE BINARY='opencode' AND sent_at IS NULL AND failed_reason IS NULL AND frozen_reason IS NULL AND dispatch_hold IS NULL AND ?5 IS NOT NULL");
    let changed = tx.execute(
        &sql,
        params![
            queue_id,
            device,
            session,
            action,
            chrono::Utc::now().timestamp_millis()
        ],
    )?;
    let updated = tx.execute("UPDATE main.opencode_action_arbitration SET state=?5 WHERE legacy_queue_id=?1 AND device_id=?2 AND session_id=?3 AND action_id=?4 AND channel='legacy' AND state='dispatching'", params![queue_id, device, session, action, state])?;
    if changed != 1 || updated != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

/// 冻结所有未知的旧路未决行；已结算队列行保留原样。
pub fn freeze_legacy_after_restart(conn: &Connection) -> rusqlite::Result<usize> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let invalid: i64 = tx.query_row("SELECT COUNT(*) FROM main.opencode_action_arbitration WHERE channel='legacy' AND state IN ('dispatching','unconfirmed') AND legacy_queue_id IS NOT NULL AND typeof(legacy_queue_id) != 'integer'", [], |r| r.get(0))?;
    if invalid != 0 {
        log::error!("OpenCode 旧路冻结发现 {invalid} 条非整数队列 ID");
    }
    // 逐行以原始 ValueRef 解析：任何一行出现畸形 BLOB/非文本/空 action_id 时只跳过
    // 该行并记日志，不让单行解析错误拖垮整轮冻结（健康 no_id 不因此被阻断）。
    // 写失败仍按原语义整体回滚（TEMP 触发器故障等必须上报）。
    let mut changed = 0;
    {
        use rusqlite::types::ValueRef;
        let mut stmt = tx.prepare("SELECT legacy_queue_id,device_id,session_id,action_id,state FROM main.opencode_action_arbitration WHERE channel='legacy' AND state IN ('dispatching','unconfirmed') AND typeof(legacy_queue_id)='integer'")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id = match row.get_ref(0)? {
                ValueRef::Integer(value) => value,
                _ => {
                    log::error!("OpenCode 旧路冻结跳过非整数队列 ID 行");
                    continue;
                }
            };
            let text = |index: usize| -> Option<String> {
                match row.get_ref(index) {
                    Ok(ValueRef::Text(bytes)) => std::str::from_utf8(bytes).ok().map(str::to_owned),
                    _ => None,
                }
            };
            let (Some(device), Some(session), Some(action), Some(state)) =
                (text(1), text(2), text(3), text(4))
            else {
                log::error!("OpenCode 旧路冻结跳过畸形行: queue_id={id}");
                continue;
            };
            if action.is_empty() {
                log::error!("OpenCode 旧路冻结跳过空 action_id: queue_id={id}");
                continue;
            }
            let valid: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM main.inject_queue q WHERE q.id=?1 AND q.device_id COLLATE BINARY=?2 AND q.session_id COLLATE BINARY=?3 AND q.action_id COLLATE BINARY=?4 AND q.action_id<>'' AND q.identity_source COLLATE BINARY='managed' AND q.agent_type COLLATE BINARY='opencode' AND (SELECT COUNT(*) FROM main.opencode_action_arbitration WHERE legacy_queue_id=?1)=1 AND q.sent_at IS NULL AND q.failed_reason IS NULL AND q.dispatch_hold IS NULL AND (q.frozen_reason IS NULL OR q.frozen_reason='legacy_unknown'))", params![id,device,session,action], |r| r.get(0))?;
            if !valid {
                log::error!("OpenCode 旧路冻结关联无效: queue_id={id}");
                continue;
            }
            let affected = tx.execute("UPDATE main.inject_queue SET frozen_reason='legacy_unknown' WHERE id=?1 AND device_id COLLATE BINARY=?2 AND session_id COLLATE BINARY=?3 AND action_id COLLATE BINARY=?4 AND identity_source COLLATE BINARY='managed' AND agent_type COLLATE BINARY='opencode' AND sent_at IS NULL AND failed_reason IS NULL AND frozen_reason IS NULL AND dispatch_hold IS NULL", params![id,device,session,action])?;
            if affected == 0 {
                let safe: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM main.inject_queue WHERE id=?1 AND sent_at IS NULL AND failed_reason IS NULL AND frozen_reason='legacy_unknown')", [id], |r| r.get(0))?;
                if !safe {
                    log::error!("OpenCode 旧路队列冻结失败: queue_id={id}");
                    return Err(rusqlite::Error::InvalidQuery);
                }
            }
            if state == "dispatching" {
                let n = tx.execute("UPDATE main.opencode_action_arbitration SET state='unconfirmed' WHERE legacy_queue_id=?1 AND device_id=?2 AND session_id=?3 AND action_id=?4 AND channel='legacy' AND state='dispatching'", params![id,device,session,action])?;
                if n != 1 {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                changed += n;
            }
        }
    }
    tx.commit()?;
    Ok(changed)
}

#[derive(Debug, PartialEq, Eq)]
pub struct LegacyReplay {
    pub state: LegacyState,
    pub queue_id: Option<i64>,
    pub queue_sent: bool,
    pub queue_failed_reason: Option<String>,
    pub frozen_reason: Option<String>,
}

struct LegacyReplayRow {
    state: String,
    queue_id: Option<i64>,
    found_id: Option<i64>,
    queue_sent: Option<bool>,
    queue_failed_reason: Option<String>,
    frozen_reason: Option<String>,
    associations: i64,
}

pub fn legacy_replay_state(
    conn: &Connection,
    device: &str,
    session: &str,
    action: &str,
) -> rusqlite::Result<Option<LegacyReplay>> {
    if action.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let row: Option<LegacyReplayRow> = conn.query_row(
        "SELECT a.state,a.legacy_queue_id,q.id,CASE WHEN q.sent_at IS NULL THEN 0 WHEN typeof(q.sent_at)='integer' AND q.sent_at>0 THEN 1 ELSE NULL END,q.failed_reason,q.frozen_reason,(SELECT COUNT(*) FROM main.opencode_action_arbitration WHERE legacy_queue_id=a.legacy_queue_id) FROM main.opencode_action_arbitration a LEFT JOIN main.inject_queue q ON q.id=a.legacy_queue_id AND q.device_id COLLATE BINARY=a.device_id AND q.session_id COLLATE BINARY=a.session_id AND q.action_id COLLATE BINARY=a.action_id AND q.identity_source COLLATE BINARY='managed' AND q.agent_type COLLATE BINARY='opencode' WHERE a.device_id=?1 AND a.session_id=?2 AND a.action_id=?3 AND a.channel='legacy'", params![device, session, action], |r| Ok(LegacyReplayRow { state: r.get(0)?, queue_id: r.get(1)?, found_id: r.get(2)?, queue_sent: r.get(3)?, queue_failed_reason: r.get(4)?, frozen_reason: r.get(5)?, associations: r.get(6)? })).optional()?;
    let Some(LegacyReplayRow {
        state,
        queue_id,
        found_id,
        queue_sent,
        queue_failed_reason,
        frozen_reason,
        associations,
    }) = row
    else {
        return Ok(None);
    };
    if associations != 1 || queue_id.is_none() || found_id != queue_id {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    let state = match state.as_str() {
        "reserved" => LegacyState::Queued,
        "dispatching" => LegacyState::Dispatching,
        "sent" => LegacyState::Sent,
        "submitted" => LegacyState::Submitted,
        "unconfirmed" => LegacyState::Unconfirmed,
        "cancelled" => LegacyState::Cancelled,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let queue_sent = queue_sent.ok_or(rusqlite::Error::InvalidQuery)?;
    let coherent = match state {
        LegacyState::Queued | LegacyState::Dispatching => {
            !queue_sent && queue_failed_reason.is_none() && frozen_reason.is_none()
        }
        LegacyState::Sent | LegacyState::Submitted => {
            queue_sent && queue_failed_reason.is_none() && frozen_reason.is_none()
        }
        LegacyState::Unconfirmed => {
            !queue_sent
                && (queue_failed_reason.is_none()
                    || queue_failed_reason.as_deref() == Some("legacy_unknown"))
                && (frozen_reason.is_none() || frozen_reason.as_deref() == Some("legacy_unknown"))
        }
        LegacyState::Cancelled => {
            !queue_sent
                && queue_failed_reason.as_deref() == Some("legacy_cancelled")
                && frozen_reason.is_none()
        }
    };
    if !coherent {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(Some(LegacyReplay {
        state,
        queue_id,
        queue_sent,
        queue_failed_reason,
        frozen_reason,
    }))
}

pub fn cancel_legacy_reserved_for_queue(
    conn: &Connection,
    device: &str,
    session: &str,
    action: &str,
    queue_id: i64,
) -> rusqlite::Result<bool> {
    if device.is_empty() || session.is_empty() || action.is_empty() {
        return Ok(false);
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM main.opencode_action_arbitration WHERE legacy_queue_id=?1",
        [queue_id],
        |r| r.get(0),
    )?;
    if count != 1 {
        return Ok(false);
    }
    let changed = tx.execute("UPDATE main.inject_queue SET failed_reason='legacy_cancelled', content='' WHERE id=?1 AND device_id COLLATE BINARY=?2 AND session_id COLLATE BINARY=?3 AND action_id COLLATE BINARY=?4 AND identity_source COLLATE BINARY='managed' AND agent_type COLLATE BINARY='opencode' AND sent_at IS NULL AND failed_reason IS NULL AND frozen_reason IS NULL AND dispatch_hold IS NULL AND EXISTS(SELECT 1 FROM main.opencode_action_arbitration WHERE legacy_queue_id=?1 AND device_id=?2 AND session_id=?3 AND action_id=?4 AND channel='legacy' AND state='reserved')", params![queue_id, device, session, action])?;
    if changed != 1 {
        return Ok(false);
    }
    let updated = tx.execute("UPDATE main.opencode_action_arbitration SET state='cancelled' WHERE legacy_queue_id=?1 AND device_id=?2 AND session_id=?3 AND action_id=?4 AND channel='legacy' AND state='reserved'", params![queue_id, device, session, action])?;
    if updated != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.commit()?;
    Ok(true)
}

/// 启动恢复：任何已进入派发但未确认完成的动作只能转 `unconfirmed`，
/// 后续只允许原 ID 只读核对，不回到可重发状态。
pub fn recover_after_restart(conn: &Connection) -> rusqlite::Result<usize> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        &format!("UPDATE {TABLE} SET state = 'unconfirmed' WHERE state = 'dispatching'"),
        [],
    )?;
    tx.commit()?;
    Ok(changed)
}

/// B2 无 action_id：沿用既有入队路径，不产生仲裁登记。
pub fn enqueue_without_id(
    conn: &Connection,
    device: &str,
    session: &str,
    agent_type: &str,
    device_name: &str,
    content: &str,
) -> rusqlite::Result<i64> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let inserted = tx.execute(
        "INSERT INTO main.inject_queue \
         (session_id, agent_type, device_id, device_name, content, enqueued_at, identity_source, compat_delivery) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'no_id', 'ready')",
        params![
            session,
            agent_type,
            device,
            device_name,
            content,
            chrono::Utc::now().timestamp_millis()
        ],
    )?;
    if inserted != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let id = tx.last_insert_rowid();
    if id <= 0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.commit()?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 与生产启动顺序一致（init → migrate）：伴表/守卫触发器由 migrate 专属域建齐，
        // claim 的伴表 SQL 才能 prepare（init-only 库缺伴表会 Err 而非 Refused）。
        crate::database::migration::migrate(&conn).unwrap();
        conn
    }

    fn legacy<'a>(content: &'a str) -> LegacyEnqueue<'a> {
        LegacyEnqueue {
            agent_type: "opencode",
            device_name: "fixture",
            content,
            enqueued_at: 1,
        }
    }

    /// 为已 reserve 的 managed 行补伴表原目标：claim 资格 SQL 要求目标行存在
    /// （无目标的旧行按设计拒认领），期望 Claimed 的用例须先播种真实目标行。
    fn seed_target(conn: &Connection, device: &str, session: &str, action: &str) {
        let queue_id = legacy_queue_id(conn, device, session, action)
            .unwrap()
            .unwrap();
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

    /// 旧路获胜：仲裁登记与入队同事务，且只执行一次。
    #[test]
    fn legacy_win_enqueues_in_same_transaction_once() {
        let conn = mem();
        let enqueue = legacy("hello");
        assert_eq!(
            reserve(&conn, "d", "s", "a", Channel::Legacy, None, Some(&enqueue)).unwrap(),
            Outcome::Won
        );
        assert_eq!(queue_count(&conn, "d", "s"), 1);
        assert_eq!(owner(&conn, "d", "s", "a"), Some(Channel::Legacy));
        assert_eq!(
            reserve(&conn, "d", "s", "a", Channel::Legacy, None, Some(&enqueue)).unwrap(),
            Outcome::Existing(Channel::Legacy)
        );
        assert_eq!(queue_count(&conn, "d", "s"), 1);
    }

    /// 入队失败必须回滚仲裁登记，且错误传播到调用方。
    #[test]
    fn queue_failure_rolls_back_registration() {
        let conn = mem();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_enqueue BEFORE INSERT ON main.inject_queue \
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
        let enqueue = legacy("hello");
        assert!(reserve(&conn, "d", "s", "a", Channel::Legacy, None, Some(&enqueue)).is_err());
        assert_eq!(owner(&conn, "d", "s", "a"), None);
        assert_eq!(queue_count(&conn, "d", "s"), 0);
    }

    /// 已登记动作的队列行丢失仲裁关联后不可作为无 ID 兼容行投递。
    #[test]
    fn winclose_task_7a_missing_arbitration_refuses_delivery() {
        let conn = mem();
        reserve(
            &conn,
            "d",
            "s",
            "a",
            Channel::Legacy,
            None,
            Some(&legacy("hello")),
        )
        .unwrap();
        let id = legacy_queue_id(&conn, "d", "s", "a").unwrap().unwrap();
        // 模拟守卫触发器引入前的存量损坏（关联行丢失）：先卸 no_delete 守卫再删行，
        // 否则生产守卫会正确拒绝本次篡改、测不到 claim 的缺关联拒绝面。
        conn.execute_batch("DROP TRIGGER IF EXISTS main.opencode_arbitration_no_delete;")
            .unwrap();
        conn.execute("DELETE FROM opencode_action_arbitration", [])
            .unwrap();
        assert_eq!(
            claim_legacy_for_queue(&conn, id).unwrap(),
            QueueClaim::Refused
        );
    }

    /// 队列行与仲裁记录的设备身份不一致时必须拒绝认领。
    #[test]
    fn winclose_task_7a_mismatched_queue_identity_refuses_delivery() {
        let conn = mem();
        reserve(
            &conn,
            "d",
            "s",
            "a",
            Channel::Legacy,
            None,
            Some(&legacy("hello")),
        )
        .unwrap();
        let id = legacy_queue_id(&conn, "d", "s", "a").unwrap().unwrap();
        conn.execute(
            "UPDATE inject_queue SET device_id = 'other' WHERE id = ?1",
            [id],
        )
        .unwrap();
        assert_eq!(
            claim_legacy_for_queue(&conn, id).unwrap(),
            QueueClaim::Refused
        );
    }

    /// 恢复必须同时保留并冻结已认领队列行，不能继续作为待发行选择或撤回。
    #[test]
    fn winclose_task_7a_restart_freezes_claimed_queue_row() {
        let conn = mem();
        reserve(
            &conn,
            "d",
            "s",
            "a",
            Channel::Legacy,
            None,
            Some(&legacy("hello")),
        )
        .unwrap();
        let id = legacy_queue_id(&conn, "d", "s", "a").unwrap().unwrap();
        seed_target(&conn, "d", "s", "a");
        assert_eq!(
            claim_legacy_for_queue(&conn, id).unwrap(),
            QueueClaim::Claimed
        );
        assert_eq!(freeze_legacy_after_restart(&conn).unwrap(), 1);
        assert_eq!(
            legacy_state(&conn, "d", "s", "a").unwrap(),
            Some(LegacyState::Unconfirmed)
        );
        assert!(crate::database::dao::inject_queue::get_conn(&conn, id).is_some());
        assert!(crate::database::dao::inject_queue::is_pending_conn(&conn, id).unwrap());
        assert!(!crate::database::dao::inject_queue::is_dispatchable_conn(&conn, id).unwrap());
    }

    /// 恢复第二次写失败时不得留下半完成的仲裁状态或丢失原行。
    #[test]
    fn winclose_task_7a_restart_freeze_failure_rolls_back() {
        let conn = mem();
        reserve(
            &conn,
            "d",
            "s",
            "a",
            Channel::Legacy,
            None,
            Some(&legacy("hello")),
        )
        .unwrap();
        let id = legacy_queue_id(&conn, "d", "s", "a").unwrap().unwrap();
        seed_target(&conn, "d", "s", "a");
        assert_eq!(
            claim_legacy_for_queue(&conn, id).unwrap(),
            QueueClaim::Claimed
        );
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_queue_freeze BEFORE UPDATE ON main.inject_queue \
             BEGIN SELECT RAISE(ABORT, 'queue freeze failed'); END;",
        )
        .unwrap();
        assert!(freeze_legacy_after_restart(&conn).is_err());
        assert_eq!(
            legacy_state(&conn, "d", "s", "a").unwrap(),
            Some(LegacyState::Dispatching)
        );
        assert!(crate::database::dao::inject_queue::get_conn(&conn, id).is_some());
        assert_eq!(
            claim_legacy_for_queue(&conn, id).unwrap(),
            QueueClaim::Refused
        );
    }

    #[test]
    fn winclose_task_7a_restart_freeze_ignored_update_rolls_back() {
        let conn = mem();
        reserve(
            &conn,
            "d",
            "s",
            "a",
            Channel::Legacy,
            None,
            Some(&legacy("hello")),
        )
        .unwrap();
        let id = legacy_queue_id(&conn, "d", "s", "a").unwrap().unwrap();
        seed_target(&conn, "d", "s", "a");
        assert_eq!(
            claim_legacy_for_queue(&conn, id).unwrap(),
            QueueClaim::Claimed
        );
        conn.execute_batch("CREATE TEMP TRIGGER ignore_queue_freeze BEFORE UPDATE ON main.inject_queue BEGIN SELECT RAISE(IGNORE); END;").unwrap();
        assert!(freeze_legacy_after_restart(&conn).is_err());
        assert_eq!(
            legacy_state(&conn, "d", "s", "a").unwrap(),
            Some(LegacyState::Dispatching)
        );
        assert_eq!(
            crate::database::dao::inject_queue::get_conn(&conn, id)
                .unwrap()
                .frozen_reason,
            None
        );
    }

    #[test]
    fn freeze_arbitration_update_failure_rolls_back_queue_freeze() {
        let conn = mem();
        reserve(
            &conn,
            "d",
            "s",
            "a",
            Channel::Legacy,
            None,
            Some(&legacy("hello")),
        )
        .unwrap();
        let id = legacy_queue_id(&conn, "d", "s", "a").unwrap().unwrap();
        seed_target(&conn, "d", "s", "a");
        assert_eq!(
            claim_legacy_for_queue(&conn, id).unwrap(),
            QueueClaim::Claimed
        );
        conn.execute_batch("CREATE TEMP TRIGGER fail_arbitration_freeze BEFORE UPDATE ON main.opencode_action_arbitration BEGIN SELECT RAISE(ABORT, 'arbitration freeze failed'); END;").unwrap();
        assert!(freeze_legacy_after_restart(&conn).is_err());
        assert_eq!(
            legacy_state(&conn, "d", "s", "a").unwrap(),
            Some(LegacyState::Dispatching)
        );
        assert_eq!(
            crate::database::dao::inject_queue::get_conn(&conn, id)
                .unwrap()
                .frozen_reason,
            None
        );
        assert!(crate::database::dao::inject_queue::is_pending_conn(&conn, id).unwrap());
    }

    /// 派发 claim 只有第一次成功；重启后未确认状态不得再次认领。
    #[test]
    fn managed_claim_refuses_local_queue_holds_and_reservations() {
        for field in [
            "held_reason",
            "dispatch_reserved_at",
            "dispatch_token",
            "recovery_reason",
        ] {
            let conn = mem();
            let enqueue = legacy("hello");
            reserve(&conn, "d", "s", "a", Channel::Legacy, None, Some(&enqueue)).unwrap();
            seed_target(&conn, "d", "s", "a");
            conn.execute(&format!("UPDATE inject_queue SET {field} = 1"), [])
                .unwrap();
            assert!(!claim_legacy(&conn, "d", "s", "a").unwrap(), "{field}");
            conn.execute(&format!("UPDATE inject_queue SET {field} = NULL"), [])
                .unwrap();
            assert!(claim_legacy(&conn, "d", "s", "a").unwrap(), "{field}");
        }
    }

    #[test]
    fn claim_once_and_restart_degrades_to_unconfirmed() {
        let conn = mem();
        let enqueue = legacy("hello");
        reserve(&conn, "d", "s", "a", Channel::Legacy, None, Some(&enqueue)).unwrap();
        seed_target(&conn, "d", "s", "a");
        assert!(claim_legacy(&conn, "d", "s", "a").unwrap());
        assert!(!claim_legacy(&conn, "d", "s", "a").unwrap());
        assert_eq!(recover_after_restart(&conn).unwrap(), 1);
        assert_eq!(
            legacy_state(&conn, "d", "s", "a").unwrap(),
            Some(LegacyState::Unconfirmed)
        );
        assert!(!claim_legacy(&conn, "d", "s", "a").unwrap());
    }
}
