//! 原会话动作登记。事务内接口的错误必须上抛，调用者仅可在提交成功后派发。
pub(crate) mod client;
use rusqlite::{params, Connection, OptionalExtension, Result, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};

pub(crate) fn send_in_flight(c: &Connection, host: &str, scope: &str) -> Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_actions WHERE host=?1 AND scope=?2 AND kind='send'
         AND phase IN ('reserved','dispatching','accepted','unknown')
         AND NOT (phase='unknown' AND coalesce(reason,'')='manualNotObserved'))",
        params![host, scope],
        |r| r.get(0),
    )
}

/// 开发实测：仅保存本次动作正文的摘要（不保存正文），供后续只读回读核对。
pub(crate) fn record_dev_body(c: &Connection, key: ActionKey<'_>, digest: &str) -> Result<()> {
    c.execute(
        "INSERT OR REPLACE INTO agy_dev_bodies(device,host,action,body_digest) VALUES(?1,?2,?3,?4)",
        params![key.0, key.1, key.2, digest],
    )?;
    Ok(())
}

pub(crate) fn init_control(c: &Connection) -> Result<()> {
    c.execute_batch(include_str!("actions.sql"))?;
    client::init(c)?;
    // 旧库的 agy_active_send 可能含 observed/unknown 谓词；按当前定义重建。
    // unknown 的阻断由 send_in_flight 查询保证，不占唯一索引，避免 observed 超时降级时
    // 与后续新动作的并发槽冲突。
    c.execute_batch(
        "DROP INDEX IF EXISTS agy_active_send;
         CREATE UNIQUE INDEX agy_active_send ON agy_actions(host,scope) WHERE kind='send'
           AND phase IN ('reserved','dispatching','accepted');",
    )?;
    c.execute_batch(include_str!("antigravity_uploads.sql"))?;
    // 在创建 R6 等待表之前识别 R5 旧布局。ALTER 单句幂等，后续登记显式写本代版本。
    if c.table_exists(None, "agy_delivery_identity")?
        && !c.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('agy_delivery_identity') WHERE name='binding_version')",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        c.execute_batch(if c.table_exists(None, "agy_send_holds")? {
            "ALTER TABLE agy_delivery_identity ADD COLUMN binding_version INTEGER NOT NULL DEFAULT 6"
        } else {
            "ALTER TABLE agy_delivery_identity ADD COLUMN binding_version INTEGER NOT NULL DEFAULT 5"
        })?;
    }
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS agy_authorizations(
          device TEXT PRIMARY KEY, original INTEGER NOT NULL, grant_id INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS agy_pair_hold(device TEXT PRIMARY KEY, transition INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS agy_recovery(slot INTEGER PRIMARY KEY CHECK(slot=1),ready INTEGER NOT NULL);
        INSERT OR IGNORE INTO agy_recovery VALUES(1,1);
        CREATE TABLE IF NOT EXISTS agy_tool_epoch(slot INTEGER PRIMARY KEY CHECK(slot=1),generation INTEGER NOT NULL);
        INSERT OR IGNORE INTO agy_tool_epoch VALUES(1,0);
        CREATE TABLE IF NOT EXISTS agy_delivery_identity(
          device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL, physical TEXT NOT NULL, tool_epoch INTEGER NOT NULL,
          binding_version INTEGER NOT NULL DEFAULT 6,
          PRIMARY KEY(device,host,action),
          FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action) ON DELETE CASCADE);
        CREATE TABLE IF NOT EXISTS agy_listener(
        slot INTEGER PRIMARY KEY CHECK(slot=1), owner TEXT NOT NULL
    ); CREATE TABLE IF NOT EXISTS agy_dev_bodies(
        device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL,
        body_digest TEXT NOT NULL,
        PRIMARY KEY(device,host,action),
        FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action) ON DELETE CASCADE
    ); CREATE TABLE IF NOT EXISTS agy_watermarks(
        device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL,
        identity TEXT NOT NULL, bytes INTEGER NOT NULL, prefix TEXT NOT NULL,
        PRIMARY KEY(device,host,action),
        FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action)
    ); CREATE INDEX IF NOT EXISTS agy_native_lookup ON agy_actions(host,scope,native_ref);
        CREATE TABLE IF NOT EXISTS agy_send_holds(
          host TEXT NOT NULL, root_key TEXT NOT NULL, device TEXT NOT NULL,
          action TEXT NOT NULL, scope TEXT NOT NULL, view TEXT NOT NULL,
          created_ms INTEGER NOT NULL,
          PRIMARY KEY(host, root_key),
          UNIQUE(host, device, action),
          FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action) ON DELETE CASCADE
        );
        CREATE TRIGGER IF NOT EXISTS agy_send_hold_release AFTER UPDATE OF phase, reason ON agy_actions
        WHEN NEW.kind='send' AND (
          NEW.phase IN ('notSent','applied','retracted','takenBack')
          OR (NEW.phase='observed' AND NEW.reason='manualConfirm')
          OR (NEW.phase='unknown' AND NEW.reason='manualNotObserved')
        )
        BEGIN
          DELETE FROM agy_send_holds WHERE host=NEW.host AND device=NEW.device AND action=NEW.action;
        END;",
    )
}

/// 稳定同根等待键：按 AC-09 仅含主机、可信数据根命名空间、CLI 形态与原会话根。
/// 不含设备、窗口 PID/出生、程序/安装指纹、工作区、服务代或事件目录，跨这些变化仍然有效。
pub(crate) fn send_hold_key(
    host: &str,
    config_dir: &std::path::Path,
    cli_form: &str,
    root: &str,
) -> String {
    digest(
        "send-hold",
        &[host, &config_dir.to_string_lossy(), cli_form, root],
    )
}

fn legacy_root_pending(
    c: &Connection,
    host: &str,
    root: &str,
    exclude: Option<(&str, &str)>,
) -> Result<bool> {
    let mut stmt = c.prepare(
        "SELECT device,action,session FROM agy_actions a WHERE host=?1 AND kind='send'
         AND NOT EXISTS(SELECT 1 FROM agy_send_holds h
           WHERE h.device=a.device AND h.host=a.host AND h.action=a.action)
         AND (phase IN ('reserved','dispatching','accepted')
              OR (phase IN ('unknown','observed')
                  AND coalesce(reason,'') NOT IN ('manualNotObserved','manualConfirm')))",
    )?;
    let mut rows = stmt.query([host])?;
    while let Some(row) = rows.next()? {
        let device: String = row.get(0)?;
        let action: String = row.get(1)?;
        if exclude == Some((device.as_str(), action.as_str())) {
            continue;
        }
        let session: String = row.get(2)?;
        match crate::monitor::antigravity::parse_session_id(&session) {
            Some((crate::session::ProcessForm::Cli, _, _, old_root)) if old_root == root => {
                return Ok(true);
            }
            Some(_) => {}
            None => return Ok(true),
        }
    }
    Ok(false)
}

/// 读取同根是否已有业务等待：优先独立等待表；旧库缺行时回查未决原动作，
/// 无法归属根的旧记录保守视为占用。不把已明确 notSent 或人工核销当成等待。
pub(crate) fn root_hold_active(
    c: &Connection,
    host: &str,
    root_key: &str,
    root: &str,
) -> Result<bool> {
    let held: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_send_holds WHERE host=?1 AND root_key=?2)",
        (host, root_key),
        |r| r.get(0),
    )?;
    if held {
        return Ok(true);
    }
    legacy_root_pending(c, host, root, None)
}

/// 同根等待只能由原所有者、原动作、原绑定推进或释放。
pub(crate) fn send_hold_owned(
    c: &Connection,
    host: &str,
    root_key: &str,
    device: &str,
    action: &str,
    scope: &str,
    view: &str,
) -> Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_send_holds
         WHERE host=?1 AND root_key=?2 AND device=?3 AND action=?4 AND scope=?5 AND view=?6)",
        params![host, root_key, device, action, scope, view],
        |r| r.get(0),
    )
}

/// 只读判定本动作能否取得稳定同根等待（不写入）。用于直发登记在事务内先行拒绝，
/// 避免为冲突动作补写可执行登记；acquire_send_hold_tx 在同事务内复核并插入。
pub(crate) fn send_hold_allows_tx(
    tx: &Transaction<'_>,
    a: &NewAction,
    root_key: &str,
    root: &str,
) -> Result<bool> {
    if a.kind != "send" {
        return Ok(true);
    }
    let existing: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT device,action,scope,view FROM agy_send_holds WHERE host=?1 AND root_key=?2",
            (&a.host, root_key),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    if let Some((device, action, scope, view)) = existing {
        return Ok(device == a.device && action == a.action && scope == a.scope && view == a.view);
    }
    let other: Option<String> = tx
        .query_row(
            "SELECT root_key FROM agy_send_holds WHERE device=?1 AND host=?2 AND action=?3",
            (&a.device, &a.host, &a.action),
            |r| r.get(0),
        )
        .optional()?;
    if other.is_some() || legacy_root_pending(tx, &a.host, root, Some((&a.device, &a.action)))? {
        return Ok(false);
    }
    Ok(true)
}

/// 与原动作、HTTP 映射和审计同一事务写入。已有相符所有者幂等；其他所有者或
/// 旧库同根未决存在时拒绝，返回 false 由调用者回滚事务并按受控拒绝处理。
pub(crate) fn acquire_send_hold_tx(
    tx: &Transaction<'_>,
    a: &NewAction,
    root_key: &str,
    root: &str,
) -> Result<bool> {
    if !send_hold_allows_tx(tx, a, root_key, root)? {
        return Ok(false);
    }
    // 已存在且相符（同一所有者/绑定）时无需重复插入；其余情况在上面的判定中已排除。
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_send_holds WHERE host=?1 AND root_key=?2)",
        (&a.host, root_key),
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(true);
    }
    tx.execute(
        "INSERT INTO agy_send_holds(host,root_key,device,action,scope,view,created_ms)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            a.host,
            root_key,
            a.device,
            a.action,
            a.scope,
            a.view,
            a.created_ms
        ],
    )?;
    Ok(true)
}

/// 所有字段均由服务端按固定顺序提供。每个字段编码 UTF-8 字节数，保留空字段和列表顺序。
pub(crate) fn digest(domain: &str, fields: &[&str]) -> String {
    let mut h = Sha256::new();
    for part in ["tuvis.agy.v1", domain]
        .into_iter()
        .chain(fields.iter().copied())
    {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn device_key(cookie: &str) -> String {
    digest("device", &[cookie])
}
/// 最后一个参数必须是原生会话根 ID，多窗口卡片 ID 仅用于动作定位。
pub(crate) fn scope_key(
    host: &str,
    form: &str,
    workspace: &str,
    service: &str,
    native_root: &str,
) -> String {
    digest("scope", &[host, form, workspace, service, native_root])
}

/// view 覆盖窗口、程序出生、权限代际、原回合。对象和修订按固定结构纳入 payload。
pub(crate) fn request_fingerprint(
    device: &str,
    host: &str,
    scope: &str,
    view: &str,
    kind: &str,
    payload: &str,
    objects: &[String],
) -> String {
    let ids = objects.iter().map(String::as_str).collect::<Vec<_>>();
    digest(
        "request",
        &[
            device,
            host,
            scope,
            view,
            kind,
            payload,
            &digest("objects", &ids),
        ],
    )
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NewAction {
    pub device: String,
    pub device_name: String,
    pub host: String,
    pub action: String,
    pub session: String,
    pub scope: String,
    pub view: String,
    pub kind: String,
    pub fingerprint: String,
    pub phase: String,
    pub created_ms: i64,
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reservation {
    Fresh,
    Replay(String),
    Conflict,
    Busy,
}

pub(crate) fn reserve(c: &Connection, a: &NewAction) -> Result<Reservation> {
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    let result = reserve_tx(&tx, a)?;
    tx.commit()?;
    Ok(result)
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn reserve_tx(tx: &Transaction<'_>, a: &NewAction) -> Result<Reservation> {
    if ![&a.device, &a.scope, &a.view, &a.fingerprint]
        .into_iter()
        .all(|s| valid_hash(s))
        || a.host.is_empty()
        || a.session.is_empty()
        || a.action.is_empty()
        || !matches!(a.phase.as_str(), "reserved" | "queued")
        || !matches!(
            a.kind.as_str(),
            "send"
                | "approve"
                | "reject"
                | "answer"
                | "mode"
                | "acceptPlan"
                | "returnPlan"
                | "stop"
                | "steer"
                | "pause"
                | "resume"
                | "retract"
                | "takeBack"
                | "recover"
                | "discard"
                | "attach"
        )
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    // 先看原动作，防止其他动作已占用发送锁时误把旧终态重放判成忙。
    if let Some(existing) = tx
        .query_row(
            "SELECT session=?4 AND scope=?5 AND view=?6 AND kind=?7 AND fingerprint=?8,phase
 FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",
            params![
                a.device,
                a.host,
                a.action,
                a.session,
                a.scope,
                a.view,
                a.kind,
                a.fingerprint
            ],
            |r| {
                Ok(if r.get::<_, bool>(0)? {
                    Reservation::Replay(r.get(1)?)
                } else {
                    Reservation::Conflict
                })
            },
        )
        .optional()?
    {
        return Ok(existing);
    }
    if a.kind == "send" && a.phase == "reserved" && send_in_flight(tx, &a.host, &a.scope)? {
        return Ok(Reservation::Busy);
    }
    insert_new_tx(tx, a, &a.phase)?;
    Ok(Reservation::Fresh)
}

/// 只允许新增未派发终态。任何已存在的键（包括未知和在途）都不能被覆盖。
pub(crate) fn reject_tx(tx: &Transaction<'_>, a: &NewAction) -> Result<bool> {
    if a.phase != "reserved"
        || !matches!(
            a.kind.as_str(),
            "send"
                | "pause"
                | "resume"
                | "takeBack"
                | "retract"
                | "recover"
                | "discard"
                | "approve"
                | "reject"
                | "answer"
                | "mode"
                | "acceptPlan"
                | "returnPlan"
                | "stop"
                | "steer"
        )
        || a.host.is_empty()
        || a.session.is_empty()
        || a.action.is_empty()
        || ![&a.device, &a.scope, &a.view, &a.fingerprint]
            .iter()
            .all(|v| valid_hash(v))
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3)",
        (&a.device, &a.host, &a.action),
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    insert_new_tx(tx, a, "notSent")?;
    Ok(true)
}

pub(crate) fn is_decision_kind(kind: &str) -> bool {
    matches!(
        kind,
        "stop" | "steer" | "approve" | "reject" | "answer" | "mode" | "acceptPlan" | "returnPlan"
    )
}

pub(crate) fn object_decision_key(turn: &str, id: &str, revision: &str) -> String {
    digest("decision-object", &[turn, id, revision])
}

pub(crate) fn mode_decision_key(revision: &str) -> String {
    digest("mode-object", &[revision])
}

/// 决定类动作事务登记：除常规 action 去重外，按 `(host, scope, object_key)` 互斥，
/// 确保双设备或相反决定（如 Approve vs Reject）对同一对象至多一个胜出。
pub(crate) fn reserve_decision_tx(
    tx: &Transaction<'_>,
    a: &NewAction,
    object_key: &str,
) -> Result<Reservation> {
    if !is_decision_kind(&a.kind) || !valid_hash(object_key) || a.phase != "reserved" {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if ![&a.device, &a.scope, &a.view, &a.fingerprint]
        .into_iter()
        .all(|s| valid_hash(s))
        || a.host.is_empty()
        || a.session.is_empty()
        || a.action.is_empty()
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if let Some(existing) = tx
        .query_row(
            "SELECT session=?4 AND scope=?5 AND view=?6 AND kind=?7 AND fingerprint=?8,phase
 FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",
            params![
                a.device,
                a.host,
                a.action,
                a.session,
                a.scope,
                a.view,
                a.kind,
                a.fingerprint
            ],
            |r| {
                Ok(if r.get::<_, bool>(0)? {
                    Reservation::Replay(r.get(1)?)
                } else {
                    Reservation::Conflict
                })
            },
        )
        .optional()?
    {
        return Ok(existing);
    }
    let locked_by_other: Option<(String, String)> = tx
        .query_row(
            "SELECT device, action FROM agy_decision_locks WHERE host=?1 AND scope=?2 AND object_key=?3",
            params![a.host, a.scope, object_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((owner_dev, owner_act)) = locked_by_other {
        if owner_dev != a.device || owner_act != a.action {
            return Ok(Reservation::Busy);
        }
    }
    insert_new_tx(tx, a, &a.phase)?;
    checked(tx.execute(
        "INSERT INTO agy_decision_locks(host,scope,object_key,device,action,kind,phase)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![a.host, a.scope, object_key, a.device, a.action, a.kind, a.phase],
    )?)?;
    Ok(Reservation::Fresh)
}

/// 结算决定类动作，并同步维护 `agy_decision_locks` 状态；若为明确未发 (`notSent`) 则释放对象锁。
pub(crate) fn settle_decision_tx(
    tx: &Transaction<'_>,
    key: ActionKey<'_>,
    from: &str,
    to: &str,
    native_ref: Option<&str>,
    reason: Option<&str>,
) -> Result<bool> {
    let changed = settle_with_reason(tx, key, from, to, native_ref, reason)?;
    if changed {
        if to == "notSent" {
            tx.execute(
                "DELETE FROM agy_decision_locks WHERE device=?1 AND host=?2 AND action=?3",
                key,
            )?;
        } else {
            tx.execute(
                "UPDATE agy_decision_locks SET phase=?4 WHERE device=?1 AND host=?2 AND action=?3",
                params![key.0, key.1, key.2, to],
            )?;
        }
    }
    Ok(changed)
}

fn insert_new_tx(tx: &Transaction<'_>, a: &NewAction, phase: &str) -> Result<()> {
    let n = tx.execute(
        "INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms,device_name,view)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            a.device,a.host,a.action,a.session,a.scope,a.kind,a.fingerprint,
            phase,a.created_ms,a.device_name,a.view
        ],
    )?;
    if n != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    audit_phase(tx, (&a.device, &a.host, &a.action), phase, a.created_ms)?;
    Ok(())
}

pub(crate) fn audit_phase(
    tx: &Transaction<'_>,
    key: (&str, &str, &str),
    phase: &str,
    now_ms: i64,
) -> Result<()> {
    audit_with_reason(tx, key, phase, now_ms, None)
}

pub(crate) fn audit_with_reason(
    tx: &Transaction<'_>,
    key: (&str, &str, &str),
    phase: &str,
    now_ms: i64,
    reason: Option<&str>,
) -> Result<()> {
    let (name,session,kind,fingerprint):(String,String,String,String)=tx.query_row(
 "SELECT device_name,session,kind,fingerprint FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3 AND phase=?4",
 params![key.0,key.1,key.2,phase],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let action = digest("action", &[key.0, key.1, key.2]);
    let summary = match reason {
        Some(reason) => format!("{action}:{fingerprint}:{reason}"),
        None => format!("{action}:{fingerprint}"),
    };
    super::write_audit::record_conn_checked(
        tx,
        now_ms,
        key.0,
        &name,
        "antigravity",
        &session,
        if matches!(phase, "queued" | "takenBack" | "retracted")
            || matches!(
                kind.as_str(),
                "pause" | "resume" | "takeBack" | "retract" | "recover" | "discard"
            )
        {
            "agy_local"
        } else {
            "agy_native"
        },
        &kind,
        &summary,
        phase,
    )
}

/// 仅真正重启且旧派发器已退出时调用。reserved 尚未越过派发边界。
pub(crate) fn recover_interrupted(c: &Connection, now_ms: i64) -> Result<usize> {
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    let n = recover_tx(&tx, now_ms)?;
    tx.commit()?;
    Ok(n)
}

fn recover_tx(tx: &Transaction<'_>, now_ms: i64) -> Result<usize> {
    // 原栈已退出，正式停止也不能在重启后恢复二段发送资格。
    tx.execute("UPDATE agy_steer SET stage='held' WHERE stage='ready'", [])?;
    let rows = {
        let mut stmt = tx.prepare(
            "SELECT device,host,action,phase FROM agy_actions
             WHERE phase IN ('reserved','dispatching','accepted')",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>>>()?
    };
    let resource = client::current(tx)?;
    if let Some((lease, _, _, true)) = &resource {
        lease.reconcile_declined_tx(tx)?;
    }
    for (device, host, action, old) in &rows {
        let owned = resource.as_ref().filter(|(lease, _, _, _)| {
            &lease.device == device && &lease.host == host && &lease.action == action
        });
        // 旧投递路径/阶段不一致不证明未发；只有与原业务阶段匹配的预占才可作废。
        let releasable=owned.filter(|(_,_,_,safe)|*safe).is_some() && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agy_client_lease WHERE
            (phase='prepared' AND ?1='reserved') OR (phase IN ('launching','declined') AND ?1='dispatching'))",[old],|r|r.get::<_,bool>(0))?;
        let unattempted = if let Some((lease, _, _, true)) = owned.filter(|_| releasable) {
            checked(lease.complete(tx, "notCreated", None, None, false)? as usize)?;
            true
        } else {
            false
        };
        let (phase, reason) = match old.as_str() {
            "reserved" if owned.is_some() && !unattempted => ("unknown", "restartDispatching"),
            "dispatching" if unattempted => ("notSent", "restartReserved"),
            "reserved" => ("notSent", "restartReserved"),
            "dispatching" => ("unknown", "restartDispatching"),
            "accepted" => ("unknown", "restartAccepted"),
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        if tx.execute(
            "UPDATE agy_actions SET phase=?5,reason=?6 WHERE device=?1 AND host=?2 AND action=?3 AND phase=?4",
            params![device,host,action,old,phase,reason],
        )? != 1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if phase == "notSent" {
            tx.execute(
                "DELETE FROM agy_decision_locks WHERE device=?1 AND host=?2 AND action=?3",
                params![device, host, action],
            )?;
        } else {
            tx.execute(
                "UPDATE agy_decision_locks SET phase=?4 WHERE device=?1 AND host=?2 AND action=?3",
                params![device, host, action, phase],
            )?;
        }
        audit_with_reason(&tx, (device, host, action), phase, now_ms, Some(reason))?;
    }
    Ok(rows.len())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::schema;
    use std::sync::{Arc, Barrier};
    fn row() -> NewAction {
        NewAction {
            device: device_key("synthetic-cookie"),
            device_name: "test phone".into(),
            host: "host".into(),
            action: "first".into(),
            session: "sid".into(),
            scope: scope_key("host", "cli", "workspace", "service", "sid"),
            view: digest("view", &["window", "turn"]),
            kind: "send".into(),
            fingerprint: digest("request", &["private-text", "a", "b"]),
            phase: "reserved".into(),
            created_ms: 1,
        }
    }
    #[test]
    fn agy_p4_t16_reopen() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("synthetic.db");
        {
            let c = Connection::open(&file)?;
            init_control(&c)?;
            schema::init(&c)?;
            schema::init(&c)?;
            let tx = c.unchecked_transaction()?;
            let mut a = row();
            a.phase = "queued".into();
            assert_eq!(reserve_tx(&tx, &a)?, Reservation::Fresh);
            enqueue(&tx, &a, r#"{"text":"sample","objectIds":[]}"#)?;
            assert!(set_paused(&tx, &a.host, &a.scope, 1, true)?);
            tx.commit()?;
        }
        let c = Connection::open(&file)?;
        schema::init(&c)?;
        assert_eq!(
            c.query_row(
                "SELECT revision,paused,payload FROM agy_lanes JOIN agy_outbox USING(host,scope)",
                [],
                |r| Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, String>(2)?
                ))
            )?,
            (2, true, r#"{"text":"sample","objectIds":[]}"#.into())
        );
        Ok(())
    }
    #[test]
    fn agy_p4_t11_reject_never_overwrites() -> Result<()> {
        for rejected_first in [true, false] {
            let mut c = Connection::open_in_memory()?;
            schema::init(&c)?;
            let mut a = row();
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if rejected_first {
                assert!(reject_tx(&tx, &a)?);
                assert_eq!(reserve_tx(&tx, &a)?, Reservation::Replay("notSent".into()));
            } else {
                assert_eq!(reserve_tx(&tx, &a)?, Reservation::Fresh);
                tx.execute("UPDATE agy_actions SET phase='unknown'", [])?;
            }
            a.fingerprint = digest("changed", &[]);
            assert!(!reject_tx(&tx, &a)?);
            assert_eq!(reserve_tx(&tx, &a)?, Reservation::Conflict);
            tx.commit()?;
            let phase: String = c.query_row("SELECT phase FROM agy_actions", [], |r| r.get(0))?;
            assert_eq!(phase, if rejected_first { "notSent" } else { "unknown" });
            assert_eq!(
                c.query_row("SELECT COUNT(*) FROM write_audit", [], |r| r
                    .get::<_, i64>(0))?,
                1
            );
        }
        Ok(())
    }
    #[test]
    fn agy_p4_t11_once() -> Result<()> {
        let c = Connection::open_in_memory()?;
        init_control(&c)?;
        init_control(&c)?;
        let sql="INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms)
               VALUES('u','h','x','a','v1','send','m','reserved',1)
               ON CONFLICT(device,host,action) DO NOTHING";
        assert_eq!((c.execute(sql, [])?, c.execute(sql, [])?), (1, 0));
        Ok(())
    }
    #[test]
    fn agy_p4_t11_race_restart() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let c = Connection::open(&path)?;
        schema::init(&c)?;
        drop(c);
        let barrier = Arc::new(Barrier::new(2));
        let threads = [0, 1].map(|_| {
            let c = Connection::open(&path).unwrap();
            let b = barrier.clone();
            std::thread::spawn(move || {
                b.wait();
                reserve(&c, &row()).unwrap()
            })
        });
        let results = threads.map(|t| t.join().unwrap());
        assert!(
            results.contains(&Reservation::Fresh)
                && results.contains(&Reservation::Replay("reserved".into()))
        );
        let c = Connection::open(&path)?;
        assert_eq!(
            c.execute("UPDATE agy_actions SET phase='dispatching'", [])?,
            1
        );
        drop(c);
        let c = Connection::open(&path)?;
        schema::init(&c)?;
        assert_eq!(
            reserve(&c, &row())?,
            Reservation::Replay("dispatching".into())
        );
        assert_eq!(recover_interrupted(&c, 2)?, 1);
        assert_eq!(recover_interrupted(&c, 3)?, 0);
        assert_eq!(reserve(&c, &row())?, Reservation::Replay("unknown".into()));
        assert_eq!(
            reserve(
                &c,
                &NewAction {
                    action: "next".into(),
                    ..row()
                }
            )?,
            Reservation::Busy
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM write_audit", [], |r| r
                .get::<_, i64>(0))?,
            2
        );
        Ok(())
    }
    #[test]
    fn agy_p4_t11_conflict_and_audit() -> Result<()> {
        let c = Connection::open_in_memory()?;
        schema::init(&c)?;
        c.execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON write_audit BEGIN SELECT RAISE(IGNORE); END;",
        )?;
        assert!(reserve(&c, &row()).is_err());
        assert_eq!(
            c.query_row("SELECT count(*) FROM agy_actions", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        c.execute_batch("DROP TRIGGER fail")?;
        assert_eq!(reserve(&c, &row())?, Reservation::Fresh);
        for changed in [
            NewAction {
                session: "other".into(),
                ..row()
            },
            NewAction {
                scope: scope_key("host", "app", "workspace", "service", "sid"),
                ..row()
            },
            NewAction {
                view: digest("view", &["window2", "turn"]),
                ..row()
            },
            NewAction {
                kind: "stop".into(),
                ..row()
            },
            NewAction {
                fingerprint: digest("request", &["new"]),
                ..row()
            },
            NewAction {
                fingerprint: digest("request", &["private-text", "b", "a"]),
                ..row()
            },
        ] {
            assert_eq!(reserve(&c, &changed)?, Reservation::Conflict);
        }
        assert_ne!(digest("test", &["ab", "c"]), digest("test", &["a", "bc"]));
        assert_eq!(
            reserve(
                &c,
                &NewAction {
                    device: device_key("other"),
                    ..row()
                }
            )?,
            Reservation::Busy
        );
        let (device, summary): (String, String) =
            c.query_row("SELECT device_id,summary FROM write_audit", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        assert_eq!(device, row().device);
        assert!(!summary.contains("private-text"));
        assert!(!device.contains("synthetic-cookie"));
        assert_eq!(c.execute("UPDATE agy_actions SET phase='applied'", [])?, 1);
        assert_eq!(
            reserve(
                &c,
                &NewAction {
                    action: "next".into(),
                    ..row()
                }
            )?,
            Reservation::Fresh
        );
        Ok(())
    }

    #[test]
    fn agy_p4_t11_recovery_rollback_and_owner() -> Result<()> {
        let c = Connection::open_in_memory()?;
        schema::init(&c)?;
        let a = row();
        let fp = |ids: &[String]| {
            request_fingerprint(&a.device, &a.host, &a.scope, &a.view, &a.kind, "body", ids)
        };
        assert_ne!(fp(&["a".into(), "b".into()]), fp(&["b".into(), "a".into()]));
        assert_eq!(reserve(&c, &a)?, Reservation::Fresh);
        assert_eq!(c.execute("UPDATE agy_actions SET phase='accepted'", [])?, 1);
        let queued = NewAction {
            action: "waiting".into(),
            phase: "queued".into(),
            ..row()
        };
        assert_eq!(reserve(&c, &queued)?, Reservation::Fresh);
        c.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON write_audit BEGIN SELECT RAISE(ABORT,'audit'); END;")?;
        assert!(recover_interrupted(&c, 2).is_err());
        assert_eq!(reserve(&c, &a)?, Reservation::Replay("accepted".into()));
        c.execute_batch("DROP TRIGGER fail")?;
        assert_eq!(recover_interrupted(&c, 3)?, 1);
        assert_eq!(reserve(&c, &queued)?, Reservation::Replay("queued".into()));
        assert_eq!(reserve(&c, &a)?, Reservation::Replay("unknown".into()));
        let tx = Transaction::new_unchecked(&c, TransactionBehavior::Immediate)?;
        assert!(audit_phase(
            &tx,
            (&device_key("other"), &a.host, &a.action),
            "unknown",
            4
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn agy_p4_t11_recovery_reason() -> Result<()> {
        for (before, after, reason) in [
            ("reserved", "notSent", "restartReserved"),
            ("dispatching", "unknown", "restartDispatching"),
            ("accepted", "unknown", "restartAccepted"),
        ] {
            let c = Connection::open_in_memory()?;
            schema::init(&c)?;
            let a = row();
            assert_eq!(reserve(&c, &a)?, Reservation::Fresh);
            assert_eq!(
                c.execute("UPDATE agy_actions SET phase=?1,reason='prior'", [before])?,
                1
            );
            let state = || {
                c.query_row("SELECT phase,reason FROM agy_actions", [], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
            };
            c.execute_batch(
                "CREATE TRIGGER fail BEFORE INSERT ON write_audit BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            assert!(recover_interrupted(&c, 2).is_err());
            assert_eq!(state()?, (before.into(), "prior".into()));
            c.execute_batch("DROP TRIGGER fail")?;
            assert_eq!(recover_interrupted(&c, 3)?, 1);
            assert_eq!(recover_interrupted(&c, 4)?, 0);
            assert_eq!(state()?, (after.into(), reason.into()));
            let action = digest("action", &[&a.device, &a.host, &a.action]);
            let summary = format!("{action}:{}:{reason}", a.fingerprint);
            assert_eq!(
                c.query_row(
                    "SELECT count(*) FROM write_audit WHERE result=?1 AND summary=?2 AND ts=3",
                    params![after, summary],
                    |r| r.get::<_, i64>(0)
                )?,
                1
            );
            assert_eq!(
                c.query_row("SELECT count(*) FROM write_audit", [], |r| r
                    .get::<_, i64>(0))?,
                2
            );
        }
        Ok(())
    }
    #[test]
    fn agy_p4_t11_same_root_two_views() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("views.db");
        let c = Connection::open(&path)?;
        schema::init(&c)?;
        let barrier = Arc::new(Barrier::new(2));
        let threads = ["left", "right"].map(|window| {
            let c = Connection::open(&path).unwrap();
            let b = barrier.clone();
            std::thread::spawn(move || {
                let a = NewAction {
                    session: format!("card-{window}"),
                    action: window.into(),
                    view: digest("view", &[window, "birth", "turn"]),
                    scope: scope_key("host", "cli", "workspace", "service", "native-root"),
                    ..row()
                };
                b.wait();
                reserve(&c, &a).unwrap()
            })
        });
        let results = threads.map(|t| t.join().unwrap());
        assert!(results.contains(&Reservation::Fresh) && results.contains(&Reservation::Busy));
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM agy_actions WHERE phase='reserved'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        Ok(())
    }

    #[test]
    fn agy_p4_t11_upgrade_preserves_records() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upgrade.db");
        let c = Connection::open(&path)?;
        schema::init(&c)?;
        // 在独立临时库中还原引入动作表之前的布局。
        c.execute_batch("DROP TABLE agy_actions;
            INSERT INTO antigravity_deployments VALUES('extension','cliOnly','target','source','deployed',7);
            INSERT INTO antigravity_operations VALUES('op','extension','pending','{}');
            INSERT INTO usage_antigravity_calls VALUES('call','native','replay','antigravity-cli',2,
            'sid','2026122011','20261220','project','model','provider','local','{}',1234,12,15,2,3,4,11,27);")?;
        let record = serde_json::json!({
            "request_id":"test-id","task_id":1,"host_id":"test-host","tool":"antigravity",
            "project_path":"/test/project","host_path":"/test/project","first_message":"synthetic",
            "has_active_session":false,"phase":"opening_terminal","detail":null,"session_id":null,
            "spawned_pid":null,"uncertain":false,"launch_attribution":null
        });
        assert_eq!(
            c.execute(
                "INSERT INTO settings VALUES('remote.create_request.test-id',?1)",
                [record.to_string()]
            )?,
            1
        );
        let snapshot = |db: &Connection| -> Result<Vec<Vec<rusqlite::types::Value>>> {
            [
                "SELECT * FROM antigravity_deployments WHERE extension_id='extension'",
                "SELECT * FROM antigravity_operations WHERE op_id='op'",
                "SELECT * FROM usage_antigravity_calls WHERE call_key='call'",
                "SELECT * FROM settings WHERE key='remote.create_request.test-id'",
            ]
            .iter()
            .map(|sql| {
                db.query_row(sql, [], |r| {
                    (0..r.as_ref().column_count()).map(|i| r.get(i)).collect()
                })
            })
            .collect()
        };
        let original = snapshot(&c)?;
        drop(c);
        for _ in 0..2 {
            let c = Connection::open(&path)?;
            schema::init(&c)?;
            assert_eq!(snapshot(&c)?, original);
        }
        Ok(())
    }

    #[test]
    fn agy_r6_t11_hold_scope_release_and_legacy() -> Result<()> {
        let c = Connection::open_in_memory()?;
        schema::init(&c)?;
        let key =
            |dir: &str, root: &str| send_hold_key("host", std::path::Path::new(dir), "cli", root);
        let base = key("/trusted", "root");
        assert_ne!(
            base,
            send_hold_key("other", std::path::Path::new("/trusted"), "cli", "root")
        );
        assert_ne!(base, key("/other-dir", "root"));
        assert_ne!(
            base,
            send_hold_key("host", std::path::Path::new("/trusted"), "app", "root")
        );
        assert_ne!(base, key("/trusted", "other-root"));

        let insert = |device: &str,
                      action: &str,
                      session: &str,
                      phase: &str,
                      tag: &str|
         -> Result<()> {
            c.execute(
                "INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms,device_name,view)
                 VALUES(?1,'host',?2,?3,?4,'send',?5,?6,1,'test',?7)",
                params![
                    device,
                    action,
                    session,
                    digest("scope", &[tag]),
                    digest("fp", &[tag]),
                    phase,
                    digest("view", &[tag]),
                ],
            )?;
            Ok(())
        };
        let name = |device: &str, host: &str, action: &str| NewAction {
            device: device_key(device),
            device_name: "test".into(),
            host: host.into(),
            action: action.into(),
            session: "agy:cli:100:17:root".into(),
            scope: digest("scope", &[action]),
            view: digest("view", &[action]),
            kind: "send".into(),
            fingerprint: digest("fp", &[action]),
            phase: "reserved".into(),
            created_ms: 1,
        };
        let try_acquire = |a: &NewAction, k: &str, root: &str| -> Result<bool> {
            let tx = Transaction::new_unchecked(&c, TransactionBehavior::Immediate)?;
            let ok = acquire_send_hold_tx(&tx, a, k, root)?;
            if ok {
                tx.commit()?;
            }
            Ok(ok)
        };

        let a = name("cookie-a", "host", "act-a");
        insert(
            &a.device,
            &a.action,
            "agy:cli:100:17:root",
            "reserved",
            "act-a",
        )?;
        assert!(try_acquire(&a, &base, "root")?);
        assert!(root_hold_active(&c, "host", &base, "root")?);
        assert!(send_hold_owned(
            &c, "host", &base, &a.device, &a.action, &a.scope, &a.view
        )?);
        assert!(!send_hold_owned(
            &c,
            "host",
            &base,
            &device_key("cookie-b"),
            &a.action,
            &a.scope,
            &a.view
        )?);
        assert!(!send_hold_owned(
            &c,
            "host",
            &base,
            &a.device,
            &a.action,
            &a.scope,
            &digest("other-view", &[])
        )?);
        // 同所有者同根幂等；其他设备/动作同根登记被拒且不覆盖等待。
        assert!(try_acquire(&a, &base, "root")?);
        let b = name("cookie-b", "host", "act-b");
        insert(
            &b.device,
            &b.action,
            "agy:cli:100:17:root-2",
            "reserved",
            "act-b",
        )?;
        assert!(!try_acquire(&b, &base, "root")?);
        assert_eq!(
            c.query_row(
                "SELECT device,action FROM agy_send_holds WHERE host='host' AND root_key=?1",
                [&base],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )?,
            (a.device.clone(), a.action.clone())
        );
        // 另一根独立。
        let other_root = key("/trusted", "root-2");
        assert!(try_acquire(&b, &other_root, "root-2")?);
        assert!(root_hold_active(&c, "host", &other_root, "root-2")?);

        // 自动 observed 不清等待；人工确认才释放原动作等待。
        c.execute(
            "UPDATE agy_actions SET phase='observed' WHERE action='act-a'",
            [],
        )?;
        assert!(root_hold_active(&c, "host", &base, "root")?);
        assert_eq!(
            c.query_row(
                "SELECT COUNT(*) FROM agy_send_holds WHERE root_key=?1",
                [&base],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        c.execute(
            "UPDATE agy_actions SET reason='manualConfirm' WHERE action='act-a'",
            [],
        )?;
        assert!(!root_hold_active(&c, "host", &base, "root")?);
        assert_eq!(
            c.query_row(
                "SELECT COUNT(*) FROM agy_send_holds WHERE root_key=?1",
                [&base],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );

        // unknown + manualNotObserved 释放；plain unknown 保持。
        c.execute(
            "UPDATE agy_actions SET phase='unknown',reason=NULL WHERE action='act-b'",
            [],
        )?;
        assert!(root_hold_active(&c, "host", &other_root, "root-2")?);
        c.execute(
            "UPDATE agy_actions SET reason='manualNotObserved' WHERE action='act-b'",
            [],
        )?;
        assert!(!root_hold_active(&c, "host", &other_root, "root-2")?);
        // 明确未发与其他法定终态释放。
        for (tag, phase) in [
            ("not-sent", "notSent"),
            ("applied", "applied"),
            ("retracted", "retracted"),
            ("taken-back", "takenBack"),
        ] {
            let action = format!("act-{tag}");
            let k = key("/trusted", tag);
            let x = name("cookie-a", "host", &action);
            insert(&x.device, &x.action, "agy:cli:100:17:root", "reserved", tag)?;
            assert!(try_acquire(&x, &k, tag)?);
            c.execute(
                "UPDATE agy_actions SET phase=?1 WHERE action=?2",
                params![phase, action],
            )?;
            assert!(!root_hold_active(&c, "host", &k, tag)?);
        }

        // 旧库缺行：同根未决旧动作保守占用；异根不误伤；损坏旧 SID 保守拒绝；
        // 已明确 notSent/人工核销不占用。
        let legacy = key("/trusted", "legacy");
        insert(
            &device_key("cookie-old"),
            "old-observed",
            "agy:cli:100:17:legacy",
            "observed",
            "old-observed",
        )?;
        assert!(root_hold_active(&c, "host", &legacy, "legacy")?);
        assert!(!root_hold_active(
            &c,
            "host",
            &key("/trusted", "other-root"),
            "other-root"
        )?);
        let y = name("cookie-new", "host", "new-send");
        insert(
            &y.device,
            &y.action,
            "agy:cli:100:17:legacy",
            "reserved",
            "new-send",
        )?;
        assert!(!try_acquire(&y, &legacy, "legacy")?);
        assert_eq!(
            c.query_row(
                "SELECT COUNT(*) FROM agy_send_holds WHERE root_key=?1",
                [&legacy],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        c.execute(
            "UPDATE agy_actions SET reason='manualConfirm' WHERE action='old-observed'",
            [],
        )?;
        assert!(try_acquire(&y, &legacy, "legacy")?);
        c.execute(
            "UPDATE agy_actions SET phase='notSent' WHERE action='new-send'",
            [],
        )?;
        assert!(!root_hold_active(&c, "host", &legacy, "legacy")?);

        let broken_root = key("/trusted", "broken");
        insert(
            &device_key("cookie-old"),
            "old-broken",
            "not-a-session-id",
            "reserved",
            "old-broken",
        )?;
        assert!(root_hold_active(&c, "host", &broken_root, "broken")?);
        c.execute(
            "UPDATE agy_actions SET phase='notSent' WHERE action='old-broken'",
            [],
        )?;
        assert!(!root_hold_active(&c, "host", &broken_root, "broken")?);
        // 已有独立 hold 的现代动作即使旧会话根字符串相同，也不作为旧库缺行回查阻断另一键。
        let modern = name("cookie-modern", "host", "modern");
        insert(
            &modern.device,
            &modern.action,
            "agy:cli:100:17:root",
            "reserved",
            "modern",
        )?;
        let modern_key = key("/modern-dir", "root");
        assert!(try_acquire(&modern, &modern_key, "root")?);
        assert!(!root_hold_active(&c, "host", &base, "root")?);
        assert!(root_hold_active(&c, "host", &modern_key, "root")?);
        Ok(())
    }
}

pub(crate) type ActionKey<'a> = (&'a str, &'a str, &'a str);

pub(crate) fn phase(c: &Connection, key: ActionKey<'_>) -> Result<String> {
    c.query_row(
        "SELECT phase FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",
        key,
        |r| r.get(0),
    )
}

pub(crate) fn settle(
    c: &Connection,
    key: ActionKey<'_>,
    from: &str,
    to: &str,
    native_ref: Option<&str>,
) -> Result<bool> {
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    let changed = settle_tx(&tx, key, from, to, native_ref)?;
    tx.commit()?;
    Ok(changed)
}

/// applied 仅限经正式回读确认的摘要。unknown 禁止回到可派发状态。
pub(crate) fn settle_tx(
    tx: &Transaction<'_>,
    key: ActionKey<'_>,
    from: &str,
    to: &str,
    native_ref: Option<&str>,
) -> Result<bool> {
    settle_with_reason(tx, key, from, to, native_ref, None)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReceiptReason {
    ReceiptTimeout,
    TargetInvalid,
    ReferenceConflict,
    RecordInvalid,
    Unconfirmed,
    SpawnUncertain,
}

pub(crate) fn unknown_tx(
    tx: &Transaction<'_>,
    key: ActionKey<'_>,
    from: &str,
    reason: ReceiptReason,
) -> Result<bool> {
    let code = match reason {
        ReceiptReason::ReceiptTimeout => "receiptTimeout",
        ReceiptReason::TargetInvalid => "targetInvalid",
        ReceiptReason::ReferenceConflict => "referenceConflict",
        ReceiptReason::RecordInvalid => "recordInvalid",
        ReceiptReason::Unconfirmed => "unconfirmed",
        ReceiptReason::SpawnUncertain => "spawn_uncertain",
    };
    settle_with_reason(tx, key, from, "unknown", None, Some(code))
}

pub(crate) fn settle_with_reason(
    tx: &Transaction<'_>,
    key: ActionKey<'_>,
    from: &str,
    to: &str,
    native_ref: Option<&str>,
    reason: Option<&str>,
) -> Result<bool> {
    if !matches!(
        (from, to),
        ("reserved", "dispatching" | "notSent")
            | (
                "dispatching",
                "notSent" | "accepted" | "unknown" | "applied" | "observed"
            )
            | ("accepted", "unknown" | "applied" | "observed")
            | ("unknown", "applied" | "observed")
            | ("observed", "applied" | "unknown")
    ) || (to == "applied" && native_ref.is_none())
        || native_ref
            .is_some_and(|r| !valid_hash(r) || !matches!(to, "accepted" | "unknown" | "applied"))
    {
        return Ok(false);
    }
    let count = tx.execute(
        "UPDATE agy_actions AS a SET phase=?5,native_ref=coalesce(native_ref,?6),reason=?7
 WHERE device=?1 AND host=?2 AND action=?3 AND phase=?4
 AND (native_ref IS NULL OR ?6 IS NULL OR native_ref=?6)
 AND NOT EXISTS (SELECT 1 FROM agy_actions b WHERE b.host=a.host AND b.scope=a.scope
 AND b.native_ref=?6 AND (b.device<>a.device OR b.action<>a.action))",
        params![key.0, key.1, key.2, from, to, native_ref, reason],
    )?;
    if count == 0 {
        let _ = phase(tx, key).optional()?;
        return Ok(false);
    }
    if count != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    audit_with_reason(tx, key, to, chrono::Utc::now().timestamp_millis(), reason)?;
    Ok(true)
}

#[test]
fn agy_p4_t16_pause_cas() -> Result<()> {
    let c = Connection::open_in_memory()?;
    init_control(&c)?;
    init_outbox(&c)?;
    c.execute("INSERT INTO agy_lanes(host,scope) VALUES('h','one')", [])?;
    assert!(set_paused(&c, "h", "one", 0, true)?);
    assert!(!set_paused(&c, "h", "one", 0, false)?);
    assert!(set_paused(&c, "h", "one", 1, false)?);
    Ok(())
}

pub(crate) fn init_outbox(c: &Connection) -> Result<()> {
    c.execute_batch(include_str!("outbox.sql"))
}
pub(crate) fn set_paused(
    c: &Connection,
    host: &str,
    scope: &str,
    rev: i64,
    value: bool,
) -> Result<bool> {
    Ok(c.execute("UPDATE agy_lanes SET paused=?1,revision=revision+1 WHERE host=?2 AND scope=?3 AND revision=?4",params![value,host,scope,rev])?==1)
}
pub(crate) fn checked(n: usize) -> Result<()> {
    if n == 1 {
        Ok(())
    } else {
        Err(rusqlite::Error::QueryReturnedNoRows)
    }
}
pub(crate) fn ensure_lane(c: &Connection, a: &NewAction) -> Result<()> {
    c.execute(
        "INSERT INTO agy_lanes(host,scope) VALUES(?1,?2) ON CONFLICT(host,scope) DO NOTHING",
        (&a.host, &a.scope),
    )?;
    if !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_lanes WHERE host=?1 AND scope=?2)",
        (&a.host, &a.scope),
        |r| r.get::<_, bool>(0),
    )? {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}
/// 必须和 queued 登记、授权复核及审计在同一写事务内。
pub(crate) fn enqueue(c: &Connection, a: &NewAction, payload: &str) -> Result<i64> {
    if c.is_autocommit() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    ensure_lane(c, a)?;
    checked(c.execute("INSERT INTO agy_outbox(host,scope,device,action,view_stamp,payload)
 SELECT host,scope,device,action,?5,?6 FROM agy_actions WHERE host=?1 AND scope=?2 AND device=?3 AND action=?4 AND phase='queued' AND kind='send'",
 params![a.host,a.scope,a.device,a.action,a.view,payload])?)?;
    let seq = c.last_insert_rowid();
    checked(c.execute(
        "UPDATE agy_lanes SET revision=revision+1 WHERE host=?1 AND scope=?2",
        (&a.host, &a.scope),
    )?)?;
    Ok(seq)
}

/// 事务外只读预检。进入 IMMEDIATE 事务后须按完整快照再取一次。
#[derive(PartialEq, Eq)]
pub(crate) struct Predecessor {
    pub device: String,
    pub action: String,
    pub view: String,
    pub reference: Option<String>,
}
#[derive(PartialEq, Eq)]
pub(crate) struct RelayCandidate {
    pub native_ref: Option<String>,
    pub previous: Option<Predecessor>,
    pub row: NewAction,
    pub revision: i64,
    pub paused: bool,
    pub waiting: bool,
    pub turn: Option<String>,
    pub paired: i64,
    pub seq: Option<i64>,
    pub stamp: Option<String>,
    pub payload: Option<String>,
    pub digest: String,
}
pub(crate) fn relay_candidate(
    c: &Connection,
    host: &str,
    scope: &str,
) -> Result<Option<RelayCandidate>> {
    c.query_row("SELECT a.device,a.action,a.session,a.view,a.kind,a.fingerprint,a.phase,a.created_ms,a.device_name,
    l.revision,l.paused,l.waiting_action IS NOT NULL,l.waiting_turn,h.pairing,q.seq,q.view_stamp,q.payload,h.request_digest,
    a.native_ref,p.device,p.action,b.view,b.native_ref
    FROM agy_lanes l
    LEFT JOIN agy_predecessor p ON p.host=l.host AND p.scope=l.scope
    LEFT JOIN agy_actions b ON b.host=p.host AND b.scope=p.scope AND b.device=p.device AND b.action=p.action AND b.phase='applied'
    LEFT JOIN agy_outbox q ON q.seq=(SELECT min(seq) FROM agy_outbox WHERE host=l.host AND scope=l.scope)
    JOIN agy_actions a ON a.host=l.host AND a.scope=l.scope AND a.device=coalesce(l.waiting_device,q.device) AND a.action=coalesce(l.waiting_action,q.action)
    JOIN agy_http_actions h ON h.device=a.device AND h.host=a.host AND h.action=a.action
    WHERE l.host=?1 AND l.scope=?2",(host,scope),|r| Ok(RelayCandidate{
        row: NewAction{host:host.into(),scope:scope.into(),device:r.get(0)?,action:r.get(1)?,session:r.get(2)?,view:r.get(3)?,kind:r.get(4)?,fingerprint:r.get(5)?,phase:r.get(6)?,created_ms:r.get(7)?,device_name:r.get(8)?},
        revision:r.get(9)?,paused:r.get(10)?,waiting:r.get(11)?,turn:r.get(12)?,paired:r.get(13)?,seq:r.get(14)?,stamp:r.get(15)?,payload:r.get(16)?,digest:r.get(17)?,native_ref:r.get(18)?,
        previous:match r.get::<_,Option<String>>(19)? {
            Some(device)=>Some(Predecessor{device,action:r.get(20)?,view:r.get(21)?,reference:r.get(22)?}),
            None=>None
        }
    })).optional()
}

pub(crate) struct Upload<'a> {
    pub id: &'a str,
    pub device: &'a str,
    pub host: &'a str,
    pub scope: &'a str,
    pub stamp: &'a str,
    pub folder: &'a str,
    pub path: &'a str,
    pub file: &'a str,
    pub dirs: &'a str,
    pub size: usize,
    pub fingerprint: &'a str,
    pub image: bool,
}

pub(crate) fn issue_upload_tx(
    tx: &Transaction<'_>,
    u: &Upload<'_>,
    sid: &str,
    now: i64,
) -> Result<()> {
    if tx.execute(
        "INSERT INTO agy_uploads(object_id,device,host,scope,view_stamp,folder_key,path,file_key,dir_key,size,fingerprint,is_image,state,expires_ms)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,'ready',?13)",
        params![u.id,u.device,u.host,u.scope,u.stamp,u.folder,u.path,u.file,u.dirs,u.size as i64,u.fingerprint,u.image,now+600_000],
    )? != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    super::write_audit::record_conn_checked(
        tx,
        now,
        u.device,
        "",
        "antigravity",
        sid,
        "agy_local",
        "attachment",
        &digest("attachment", &[u.id]),
        "ok",
    )
}

/// 仅在新动作 reserve_tx 成功后、同一事务 enqueue 之前调用。任何一项失败均回滚整个动作。
pub(crate) fn claim_uploads_tx(
    tx: &Transaction<'_>,
    a: &NewAction,
    stamp: &str,
    ids: &[String],
    now: i64,
) -> Result<()> {
    if ids.len() > 32 || !valid_hash(stamp) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    for id in ids {
        checked(tx.execute(
            "UPDATE agy_uploads SET state='owned', owner_action=?1
             WHERE object_id=?2 AND device=?3 AND host=?4 AND scope=?5 AND view_stamp=?6
             AND expires_ms>?7 AND state='ready' AND owner_action IS NULL
             AND EXISTS(SELECT 1 FROM agy_actions WHERE action=?1 AND device=?3 AND host=?4
               AND scope=?5 AND session=?8 AND kind='send' AND phase IN ('reserved','queued')
               AND view=?9 AND fingerprint=?10)",
            params![
                a.action,
                id,
                a.device,
                a.host,
                a.scope,
                stamp,
                now,
                a.session,
                a.view,
                a.fingerprint
            ],
        )?)?;
    }
    Ok(())
}
/// 失效只收回尚未使用的授权。保留等待关系、正式回执和所有项目文件。
pub(crate) fn retire_tx(tx: &Connection, device: Option<&str>) -> Result<()> {
    tx.execute(
        "UPDATE agy_uploads SET expires_ms=0 WHERE (?1 IS NULL OR device=?1) AND expires_ms>0",
        [device],
    )?;
    tx.execute(
        "UPDATE agy_steer SET stage='held' WHERE stage='ready' AND (?1 IS NULL OR device=?1)",
        [device],
    )?;
    tx.execute("UPDATE agy_lanes SET paused=1,revision=revision+1
        WHERE EXISTS(SELECT 1 FROM agy_outbox o WHERE o.host=agy_lanes.host AND o.scope=agy_lanes.scope
        AND (?1 IS NULL OR o.device=?1) AND o.seq=(SELECT min(seq) FROM agy_outbox WHERE host=o.host AND scope=o.scope))", [device])?;
    tx.execute("UPDATE agy_relay SET resume_seq=NULL,resume_turn=NULL WHERE ?1 IS NULL OR resume_seq IN (SELECT seq FROM agy_outbox WHERE device=?1)", [device])?;
    tx.execute("DELETE FROM agy_reauthorized WHERE ?1 IS NULL OR seq IN (SELECT seq FROM agy_outbox WHERE device=?1)", [device])?;
    tx.execute(
        "DELETE FROM agy_continuation WHERE ?1 IS NULL OR device=?1",
        [device],
    )?;
    tx.execute("UPDATE agy_stopped_queue SET granted_seq=NULL,granted_turn=NULL,granted_device=NULL,granted_action=NULL WHERE ?1 IS NULL OR granted_device=?1", [device])?;
    Ok(())
}

pub(crate) fn owns_listener(c: &Connection, epoch: u64) -> Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_listener WHERE owner=?1)",
        [epoch.to_string()],
        |r| r.get(0),
    )
}

pub(crate) fn listener_change(c: &Connection, epoch: u64, opening: bool) -> Result<()> {
    // 服务槽仍在保护本次交接。其它连接占写锁时直接拒绝，不能消耗整段业务等待预算。
    without_wait(c, || change_now(c, epoch, opening))
}

pub(crate) fn without_wait<T>(c: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let timeout: u32 = c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
    c.busy_timeout(std::time::Duration::ZERO)?;
    let result = f();
    c.busy_timeout(std::time::Duration::from_millis(timeout.into()))?;
    result
}

fn change_now(c: &Connection, epoch: u64, opening: bool) -> Result<()> {
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    if opening {
        if !control_ready(&tx, false)? {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM agy_listener)", [], |r| {
            r.get::<_, bool>(0)
        })? {
            retire_tx(&tx, None)?;
        }
        tx.execute("INSERT INTO agy_listener(slot,owner) VALUES(1,?1) ON CONFLICT(slot) DO UPDATE SET owner=excluded.owner", [epoch.to_string()])?;
    } else if tx.execute(
        "DELETE FROM agy_listener WHERE owner=?1",
        [epoch.to_string()],
    )? == 1
    {
        retire_tx(&tx, None)?;
    }
    tx.commit()
}

// 全局库进入单实例 setup 之前永远不放行。独立库的故障只由该库自己的记录约束。
static GLOBAL_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn start_global(db: &std::sync::Mutex<Connection>) -> Result<bool> {
    use std::sync::atomic::Ordering;
    GLOBAL_READY.store(false, Ordering::Release);
    #[cfg(any(target_os = "macos", windows))]
    let _gate = crate::services::antigravity_control::transport::recovery_gate()?;
    let conn = db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    let ready = primary_start(&conn)?;
    #[cfg(any(target_os = "macos", windows))]
    let pending = client::current(&conn)?;
    drop(conn);
    #[cfg(any(target_os = "macos", windows))]
    {
        drop(_gate);
        if let Some((lease, pid, born, false)) = pending {
            crate::services::antigravity_control::transport::restore_observer(lease, pid, born);
        }
    }
    GLOBAL_READY.store(ready, Ordering::Release);
    Ok(ready)
}

pub(crate) fn control_ready(c: &Connection, global: bool) -> Result<bool> {
    if global && !GLOBAL_READY.load(std::sync::atomic::Ordering::Acquire) {
        return Ok(false);
    }
    c.query_row(
        "SELECT ready=1 AND NOT EXISTS(SELECT 1 FROM sqlite_temp_master
        WHERE type='table' AND name='agy_recovery_pending') FROM agy_recovery WHERE slot=1",
        [],
        |r| r.get(0),
    )
}

/// 先关闭本连接并持久隔离其它连接。屏障失败返回 Err，事务失败且保持隔离返回 Ok(false)。
pub(crate) fn primary_start(c: &Connection) -> Result<bool> {
    c.execute_batch("CREATE TEMP TABLE IF NOT EXISTS agy_recovery_pending(id INTEGER)")?;
    without_wait(c, || {
        let barrier = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        checked(barrier.execute("UPDATE agy_recovery SET ready=0 WHERE slot=1", [])?)?;
        barrier.execute("DELETE FROM agy_listener", [])?;
        barrier.query_row(
            "SELECT 1 FROM agy_recovery WHERE slot=1 AND ready=0",
            [],
            |_| Ok(()),
        )?;
        barrier.commit()?;
        let recover = || -> Result<()> {
            let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
            if let Some((lease, _, _, true)) = client::current(&tx)? {
                lease.reconcile_retired_tx(&tx)?;
            }
            recover_tx(&tx, chrono::Utc::now().timestamp_millis())?;
            change_tool_epoch(&tx)?;
            checked(tx.execute(
                "UPDATE agy_recovery SET ready=1 WHERE slot=1 AND ready=0",
                [],
            )?)?;
            tx.execute_batch("DROP TABLE temp.agy_recovery_pending")?;
            if !control_ready(&tx, false)? {
                return Err(rusqlite::Error::InvalidQuery);
            }
            tx.commit()
        };
        match recover() {
            Ok(()) => Ok(true),
            Err(e) => {
                c.query_row(
                    "SELECT 1 FROM agy_recovery WHERE slot=1 AND ready=0",
                    [],
                    |_| Ok(()),
                )
                .map_err(|_| e)?;
                Ok(false)
            }
        }
    })
}

pub(crate) fn tool_epoch(c: &Connection) -> Result<i64> {
    c.query_row(
        "SELECT generation FROM agy_tool_epoch WHERE slot=1",
        [],
        |r| r.get(0),
    )
}
pub(crate) fn change_tool_epoch(c: &Connection) -> Result<()> {
    checked(c.execute(
        "UPDATE agy_tool_epoch SET generation=generation+1 WHERE slot=1",
        [],
    )?)?;
    retire_tx(c, None)
}

/// 首次配对时间是旧版本的授权代。正式重配后只使用本工具自己的随机代际。
pub(crate) fn grant(c: &Connection, cookie: &str) -> Result<i64> {
    c.query_row("SELECT coalesce(g.grant_id,d.first_paired_at)
        FROM remote_devices d LEFT JOIN agy_authorizations g ON g.device=?2 AND g.original=d.first_paired_at
        WHERE d.id=?1 AND NOT EXISTS(SELECT 1 FROM agy_pair_hold WHERE device=?2)",params![cookie,device_key(cookie)],|r|r.get(0))
}

pub(crate) fn granted(c: &Connection, cookie: &str, expected: i64) -> Result<bool> {
    grant(c, cookie).map(|actual| actual == expected)
}
