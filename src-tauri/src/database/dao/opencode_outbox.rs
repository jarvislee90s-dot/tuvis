//! OpenCode 已确认待发意图的持久队列；不读取旧 inject_queue。

use rusqlite::{params, Connection, OptionalExtension};

#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct WindowsQueueIdentity {
    pub target: crate::services::opencode_native::types::NativeTarget,
    pub window_pid: u32,
    pub window_started_at_ms: i64,
    pub window_boot: String,
    pub window_creation: u64,
    pub service_creation: u64,
    pub service_address: std::net::SocketAddr,
    pub location: String,
    // 旧 JSON 缺字段时保持原序列化与旧 scope；旧凭据只能只读。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

#[cfg(any(windows, target_os = "macos"))]
impl WindowsQueueIdentity {
    pub(crate) fn scope(&self) -> rusqlite::Result<(String, String)> {
        let json = serde_json::to_string(self)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        // 旧 scope 的摘要算法不可改变；完整逐窗身份使用独立的版本化命名空间。
        let scope = if self.window_identity.is_some() && self.project_id.is_some() {
            digest(&format!("windows-window-route-v1:{json}"))
        } else {
            digest(&json)
        };
        Ok((scope, json))
    }

    /// 缺证 fail closed；逐窗路由缺行是明确的尚未认领，不回退 SID。
    pub(crate) fn current_route(&self, conn: &Connection) -> rusqlite::Result<Option<Option<i64>>> {
        use super::opencode_windows_window_routes::{get_window_route, RouteKey};
        let (Some(identity), Some(project)) = (&self.window_identity, &self.project_id) else {
            return Ok(None);
        };
        if identity.is_empty() || project.is_empty() || self.window_boot.is_empty() {
            return Ok(None);
        }
        let Ok(creation) = i64::try_from(self.window_creation) else {
            return Ok(None);
        };
        let Ok(service_creation) = i64::try_from(self.service_creation) else {
            return Ok(None);
        };
        let key = RouteKey {
            session_id: self.target.session_id.clone(),
            window_identity: identity.clone(),
            window_pid: i64::from(self.window_pid),
            window_creation: creation,
            window_boot: self.window_boot.clone(),
        };
        let Some(row) = get_window_route(conn, &key)? else {
            return Ok(Some(None));
        };
        let c = &row.candidate;
        Ok((c.route_state == super::opencode_actions::ROUTE_ACTIVE
            && c.window_started_at_ms == self.window_started_at_ms
            && c.service_id == self.target.runtime.service_id
            && c.runtime_pid == i64::from(self.target.runtime.pid)
            && c.runtime_started_at_ms == self.target.runtime.started_at_ms
            && c.service_creation == service_creation
            && std::path::Path::new(&c.directory) == self.target.directory
            && c.normalized_address == self.service_address.to_string()
            && c.location == self.location
            && c.project_id.as_deref() == Some(project.as_str()))
        .then_some(Some(row.route_version)))
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn digest(value: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowsQueueCredential {
    pub identity: WindowsQueueIdentity,
    pub scope: String,
    pub route_version: Option<i64>,
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn register_windows_credential(
    conn: &Connection,
    device: &str,
    token: &str,
    identity: &WindowsQueueIdentity,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    super::opencode_pinned_windows::ensure_table_conn(&tx)?;
    let Some(route_version) = identity.current_route(&tx)? else {
        return Ok(());
    };
    let (scope, json) = identity.scope()?;
    tx.execute(
        "INSERT OR IGNORE INTO opencode_windows_queue_scopes(scope,identity_json) VALUES(?1,?2)",
        params![scope, json],
    )?;
    tx.execute("INSERT INTO opencode_windows_queue_credentials(device_id,session_id,token_digest,scope,route_version) VALUES(?1,?2,?3,?4,?5)
        ON CONFLICT(device_id,session_id,token_digest) DO UPDATE SET route_version=excluded.route_version
        WHERE scope=excluded.scope", params![device,identity.target.session_id,digest(token),scope,route_version])?;
    tx.commit()
}

/// 逐窗作用域行的唯一创建点（幂等）：`INSERT OR IGNORE` 保留**同一完整窗身份**
/// 既有行的 `paused`/`revision`——暂停态只从同一 scope 继承，绝不按裸
/// `(session_id, directory)` 跨窗猜测（旧 `opencode_outbox_targets` 行不参与）。
/// 返回完整窗身份的摘要（scope）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn ensure_windows_scope_in_transaction(
    conn: &Connection,
    identity: &WindowsQueueIdentity,
) -> rusqlite::Result<String> {
    let (scope, json) = identity.scope()?;
    conn.execute(
        "INSERT OR IGNORE INTO opencode_windows_queue_scopes(scope,identity_json) VALUES(?1,?2)",
        params![scope, json],
    )?;
    Ok(scope)
}

/// 首次逐窗路由已由**本次已核验窗口**在同一事务内认领/复核后，升级或补齐凭据。
///
/// * 既有凭据：只升级 `scope` 与本次完整窗身份**全等**且仍为 `route_version=NULL`
///   的行（不跨窗：scope 不同即不碰；scope 是完整身份的摘要，等值即同一窗）；
/// * 缺失凭据：只为本次**已认证**的 `(设备, 会话, 令牌)` 签发，并同样绑定本
///   scope（不跨设备）；同键已存在但 scope 不同或已有版本时不覆盖（不跨窗、
///   不回退）。
///
/// 旧命名空间凭据（`window_identity`/`project_id` 缺失时代）不会被提升为新身份，
/// 只会被原样保留（其只读语义不变）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn activate_verified_windows_credential(
    conn: &Connection,
    device: &str,
    session: &str,
    token: &str,
    identity: &WindowsQueueIdentity,
    version: i64,
) -> rusqlite::Result<()> {
    let scope = ensure_windows_scope_in_transaction(conn, identity)?;
    // 同一完整窗身份的无路由凭据升级，**只限本次已认证设备**（不跨设备）；
    // 同设备多令牌同 scope 时一并升级（它们指向同一窗身份）。
    conn.execute(
        "UPDATE opencode_windows_queue_credentials SET route_version=?4
        WHERE device_id=?1 AND session_id=?2 AND scope=?3 AND route_version IS NULL",
        params![device, session, scope, version],
    )?;
    // 缺失凭据补齐：只签发给本次已认证的设备+会话+令牌，且只绑定本 scope。
    conn.execute(
        "INSERT INTO opencode_windows_queue_credentials\
         (device_id,session_id,token_digest,scope,route_version) VALUES(?1,?2,?3,?4,?5)
        ON CONFLICT(device_id,session_id,token_digest) DO UPDATE SET route_version=excluded.route_version
        WHERE opencode_windows_queue_credentials.scope=excluded.scope
          AND opencode_windows_queue_credentials.route_version IS NULL",
        params![device, session, digest(token), scope, version],
    )?;
    Ok(())
}

pub(crate) fn frozen_json(conn: &Connection, action_id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT command_json FROM opencode_outbox WHERE action_id=?1",
        [action_id],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// 重绑替换撤回旧行时写入的统一碑文（与 [`retract_impl`] 同一字面量）。
pub(crate) const OUTBOX_RETRACTED: &str = "outbox_retracted";

/// 重绑只读证据的格式版本（Task 5a，2026-12-03 架构裁决）。字段语义变化必须
/// 升版本；读取方只按版本解释，绝不跨版本推断。
pub(crate) const REBIND_EVIDENCE_FORMAT_VERSION: i64 = 1;

/// 证据载荷的脱敏序列化：**只**清空 `binding_token`（凭据），其余字段（正文、
/// 附件引用、投递方式、clientMessageId、关联 id）逐字保留——证据用于复核冻结
/// 意图，不是凭据副本。摘要必须对这里实际产出的 JSON 计算。
fn evidence_frozen_json(
    frozen: &crate::services::opencode_native::outbox::FrozenSend,
) -> rusqlite::Result<String> {
    let mut command = frozen.command.clone();
    command.binding_token.clear();
    serde_json::to_string(&crate::services::opencode_native::outbox::FrozenSend {
        command,
        attachment_paths: frozen.attachment_paths.clone(),
        send: frozen.send.clone(),
    })
    .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

fn sha256_hex(value: &str) -> String {
    crate::services::opencode_native::actions::sha256_text(value)
}

/// **事务内证据期望值**（Task 5a 复审）：在**首次写之前**固定整行内容（含
/// 主键 `rebind_action_id` 与 `created_at`）+ 两份脱敏 JSON 与各自摘要；证据
/// INSERT 与最终的提交前回读都用这一份期望逐字段比对，杜绝「库内自洽但内容
/// 被换掉」。摘要对这里的 JSON 文本计算。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RebindEvidenceExpectation {
    pub rebind_action_id: String,
    pub source_action_id: String,
    pub source_json: String,
    pub source_sha256: String,
    pub queued_json: String,
    pub queued_sha256: String,
    pub created_at: i64,
}

/// 固定证据期望（纯计算，不写库）。调用方必须先调用它，再把结果用于
/// [`record_rebind_evidence_in_transaction`]，最后用它回读比对。
pub(crate) fn rebind_evidence_expectation(
    rebind_action_id: &str,
    source_action_id: &str,
    source_frozen: &crate::services::opencode_native::outbox::FrozenSend,
    queued_frozen: &crate::services::opencode_native::outbox::FrozenSend,
    created_at: i64,
) -> rusqlite::Result<RebindEvidenceExpectation> {
    let source_json = evidence_frozen_json(source_frozen)?;
    let queued_json = evidence_frozen_json(queued_frozen)?;
    Ok(RebindEvidenceExpectation {
        rebind_action_id: rebind_action_id.to_owned(),
        source_action_id: source_action_id.to_owned(),
        source_sha256: sha256_hex(&source_json),
        source_json,
        queued_sha256: sha256_hex(&queued_json),
        queued_json,
        created_at,
    })
}

/// 写库必须与期望值逐字段一致（防御：调用方传入的期望被子句改写即拒绝）。
/// 主键按 SQLite 的 `TEXT` 语义**逐字**比较（不折叠大小写）：本表主键是普通
/// `TEXT PRIMARY KEY`（BINARY 排序），大小写不同即不同键。
fn expected_matches_row(row: &RebindEvidenceRow, expected: &RebindEvidenceExpectation) -> bool {
    row.rebind_action_id == expected.rebind_action_id
        && row.source_action_id == expected.source_action_id
        && row.format_version == REBIND_EVIDENCE_FORMAT_VERSION
        && row.source_frozen_json == expected.source_json
        && row.source_frozen_sha256 == expected.source_sha256
        && row.queued_frozen_json == expected.queued_json
        && row.queued_frozen_sha256 == expected.queued_sha256
        && row.created_at == expected.created_at
}

/// 提交前回读并**逐字段比对期望值**（缺行/不符都返回 false，不区分——调用方
/// 一律整体回滚，不做「库内自洽就算通过」的弱判据）。
pub(crate) fn rebind_evidence_matches_conn(
    conn: &Connection,
    rebind_action_id: &str,
    expected: &RebindEvidenceExpectation,
) -> rusqlite::Result<bool> {
    Ok(rebind_evidence_conn(conn, rebind_action_id)?
        .is_some_and(|row| expected_matches_row(&row, expected)))
}

/// 重绑证据行（只读回读形态；不含任何凭据——写入时已清空 `binding_token`）。
pub(crate) struct RebindEvidenceRow {
    pub rebind_action_id: String,
    pub source_action_id: String,
    pub format_version: i64,
    pub source_frozen_json: String,
    pub source_frozen_sha256: String,
    pub queued_frozen_json: String,
    pub queued_frozen_sha256: String,
    pub created_at: i64,
}

/// **从 `main` 回读证据**（Task 5a 复审阻断项 3）：claim/入队写入后、提交前，
/// 调用方用它逐字段比对事务期望；缺行返回 `Ok(None)`。读取时把主键列一并取回，
/// 便于核对「按主键查到的确实是自己写的那一行」。
///
/// 谓词显式 `COLLATE BINARY`：列/索引的默认 collation 与主键索引可能不同
///（列默认 NOCASE + PK 索引 BINARY 可以并存），依赖默认比较会让
/// `act_A` 与 `act_a` 命中同一行——必须与 DDL/迁移校验同口径。
pub(crate) fn rebind_evidence_conn(
    conn: &Connection,
    rebind_action_id: &str,
) -> rusqlite::Result<Option<RebindEvidenceRow>> {
    use rusqlite::OptionalExtension;
    conn.query_row(
        "SELECT rebind_action_id,source_action_id,format_version,source_frozen_json,\
         source_frozen_sha256,queued_frozen_json,queued_frozen_sha256,created_at \
         FROM main.opencode_rebind_evidence WHERE rebind_action_id=?1 COLLATE BINARY",
        [rebind_action_id],
        |row| {
            Ok(RebindEvidenceRow {
                rebind_action_id: row.get(0)?,
                source_action_id: row.get(1)?,
                format_version: row.get(2)?,
                source_frozen_json: row.get(3)?,
                source_frozen_sha256: row.get(4)?,
                queued_frozen_json: row.get(5)?,
                queued_frozen_sha256: row.get(6)?,
                created_at: row.get(7)?,
            })
        },
    )
    .optional()
}

/// **重绑证据表可用性探针**（fail closed）：直接复用迁移的完整形状检查
///（`ensure_opencode_rebind_evidence_shape`：普通 main rowid 表、八列齐全且类型/
/// NOT NULL 匹配、无隐藏列、主键唯一且单键、collation 为 BINARY）——运行时不另
/// 维护一份简化判据，避免「迁移通过但运行时放宽」的分叉。
///
/// 返回 `Ok(false)` = 形状不兼容（调用方按受控拒绝处理，绝不继续走到「写不进
/// 证据却先撤旧正文」）；形状检查中的 SQLite 错误原样 `Err`（真实错误不当不可用）。
pub(crate) fn rebind_evidence_schema_ready_conn(conn: &Connection) -> rusqlite::Result<bool> {
    match crate::database::migration::ensure_opencode_rebind_evidence_shape(conn) {
        Ok(()) => Ok(true),
        Err(error) => {
            if crate::database::migration::is_opencode_shape_error(&error) {
                Ok(false)
            } else {
                Err(error)
            }
        }
    }
}

/// **重绑源行提交前复核**（Task 5a；B 裁决 2026-12-03）：在同一事务内按新动作行的
/// 属主核对源行——原设备、原会话、原目标目录、`queued`（未认领、未写出）、冻结载荷在案。
///
/// **完整载荷绑定，不只约束 command 指纹**：源冻结载荷会被整份迁入替换行的证据与
/// 后续派发，因此必须逐项绑定到源行自己：
/// * 命令 id = 源 action id，意图指纹 = 行上的 `payload_sha256`，且行上的 operation
///   必须与冻结命令的操作词一致（send / rebind_outbox，载荷与行不得错位）；
/// * `frozen.command.operation` 必须是**发送族**（`Send` 或 `RebindOutbox`）。
///   `Send` 行：`frozen.send` 必须逐字等于命令里的同一份 `SendPayload`，不允许
///   「命令一份、实际派发另一份」；`RebindOutbox` 行：命令只带目标 id、正文只存在
///   于 `frozen.send`，该行就是产品自己按替换语义写入的排队项（UI 对任何 queued 项
///   都开放重绑，链式重绑必须继续可用），绑定由下一条的关联 id 与行/操作词共同承担；
/// * 关联 id 必须正是 `msg_<源 action id>`（源行的派发与回读都按该 id；A 裁决后
///   替换行入队时也已派生为 `msg_<替换 action id>`）；
/// * 投递方式必须是 `Queue`（重绑只处理本地队列意图）；
/// * 两份附件列语义不同但必须一一对应：`send.attachment_paths` 是提交的原始受控路径
///   （原文意图），`frozen.attachment_paths` 是派发时冻结的只读副本路径（每份原始附件
///   对应一份副本）。两者取值不同是合法的，因此绑定方式是**数量相等**，不拿路径字面
///   比较去误伤合法旧行。
///
/// 复核通过返回源冻结载荷（证据写入的唯一来源，绝不使用调用方内存副本）；
/// 任一项不符返回 `None`（调用方必须整体回滚，零提交：不写证据、不撤旧）。
pub(crate) fn rebind_source_ready_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    new_action_id: &str,
    source_action_id: &str,
) -> rusqlite::Result<Option<crate::services::opencode_native::outbox::FrozenSend>> {
    use crate::services::opencode_native::actions::{client_message_id_of, payload_sha256};
    use crate::services::opencode_native::types::{DeliveryKind, NativeOperation};
    if new_action_id == source_action_id {
        return Ok(None);
    }
    // 源必须由新动作行的属主拥有、同会话同目录，且仍处于 queued（未认领）。
    let stored: Option<(String, String, String)> = tx
        .query_row(
            "SELECT src.payload_sha256, src.session_id, src.operation
             FROM opencode_native_actions replacement
             JOIN opencode_native_actions src
             WHERE replacement.action_id=?1 AND src.action_id=?2
               AND src.device_id=replacement.device_id
               AND src.session_id=replacement.session_id
               AND src.directory=replacement.directory
               AND src.state='queued'
               AND NOT EXISTS (SELECT 1 FROM opencode_native_claims c
                               WHERE c.action_id=src.action_id)",
            params![new_action_id, source_action_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((stored_sha256, source_session_id, source_operation)) = stored else {
        return Ok(None);
    };
    // 载荷必须在案（queued 项的唯一可派发正文）。
    let stored: Option<String> = tx
        .query_row(
            "SELECT o.command_json FROM opencode_outbox o
             JOIN opencode_native_actions a
               ON a.action_id=o.action_id AND a.session_id=o.session_id
             WHERE o.action_id=?1",
            [source_action_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let Some(stored) = stored else {
        return Ok(None);
    };
    let frozen: crate::services::opencode_native::outbox::FrozenSend =
        match serde_json::from_str(&stored) {
            Ok(frozen) => frozen,
            Err(_) => return Ok(None),
        };
    // B：载荷必须是一份可派发的发送族意图，且与源行完整绑定（见函数文档）。
    // `Send` 行的命令自带同一份载荷，必须逐字相等；`RebindOutbox` 行（产品按替换
    // 语义写入的排队项）命令只带目标 id，正文只存在于 `send`，因此靠「行/操作词
    // 一致 + 关联 id 按源行派生」绑定，并对被派发的 `send` 做同一组硬判据。
    let expected_operation = match &frozen.command.operation {
        NativeOperation::Send(payload) => {
            if frozen.send != *payload {
                return Ok(None);
            }
            "send"
        }
        NativeOperation::RebindOutbox(_) => "rebind_outbox",
        _ => return Ok(None),
    };
    if frozen.command.action_id != source_action_id
        || payload_sha256(&frozen.command) != stored_sha256
        // 冻结命令必须与源行同会话、同操作词（载荷与行不得错位）。
        || frozen.command.session_id != source_session_id
        || source_operation != expected_operation
        || frozen.send.delivery != DeliveryKind::Queue
        // 关联 id 必须按源 action id 派生（替换行入队时由 A 自己重派生）。
        || frozen.send.client_message_id != client_message_id_of(source_action_id)
        // 原始附件引用与冻结副本必须一一对应（语义不同，只比数量）。
        || frozen.attachment_paths.len() != frozen.send.attachment_paths.len()
    {
        return Ok(None);
    }
    Ok(Some(frozen))
}

/// **重绑替换的只读证据**（Task 5a）：必须在同一事务内、撤旧正文之前调用。
/// 只写伴表，不改变任何派发/认领/预算谓词；两份 JSON 都已清空凭据，摘要对
/// 实际保存的内容计算。重复主键直接失败（不覆盖既有证据）。
///
/// 显式 `main.` 限定表名：TEMP 同名对象不得截获证据写入（否则证据会随连接
/// 关闭消失，而调用方的提交前回读又读不到它）。写入内容只取自调用方在**首次
/// 写之前**固定的 [`RebindEvidenceExpectation`]；写后立即按同一期望回读比对。
pub(crate) fn record_rebind_evidence_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    expected: &RebindEvidenceExpectation,
) -> rusqlite::Result<()> {
    // **必须显式 `INSERT OR ABORT`**：语句级的冲突策略由 SQL 自己决定，不会
    // 继承既有表的 `PRIMARY KEY ... ON CONFLICT REPLACE` 子句。兼容旧表若把主键
    // 声明成 REPLACE，普通 `INSERT` 会**静默覆盖**既有证据行；显式 ABORT 保证
    // 重复主键整体失败（由调用方事务回滚），绝不覆盖。
    let changed = tx.execute(
        "INSERT OR ABORT INTO main.opencode_rebind_evidence \
         (rebind_action_id,source_action_id,format_version,source_frozen_json,\
          source_frozen_sha256,queued_frozen_json,queued_frozen_sha256,created_at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            expected.rebind_action_id,
            expected.source_action_id,
            REBIND_EVIDENCE_FORMAT_VERSION,
            expected.source_json,
            expected.source_sha256,
            expected.queued_json,
            expected.queued_sha256,
            expected.created_at,
        ],
    )?;
    // 证据行必须恰好写入 1 行：主键冲突/触发器吞行都不得被当成成功。
    if changed != 1 {
        return Err(rusqlite::Error::StatementChangedRows(changed));
    }
    // 写后立即按**同一期望**回读比对：内容/摘要/主键/时间被换掉即失败。
    if !rebind_evidence_matches_conn(tx, &expected.rebind_action_id, expected)? {
        return Err(rusqlite::Error::StatementChangedRows(0));
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn windows_credential(
    conn: &Connection,
    device: &str,
    session: &str,
    token: &str,
) -> rusqlite::Result<Option<WindowsQueueCredential>> {
    let row = conn.query_row("SELECT c.scope,c.route_version,s.identity_json FROM opencode_windows_queue_credentials c
        JOIN opencode_windows_queue_scopes s ON s.scope=c.scope WHERE c.device_id=?1 AND c.session_id=?2 AND c.token_digest=?3",
        params![device,session,digest(token)], |r| Ok((r.get::<_,String>(0)?,r.get::<_,Option<i64>>(1)?,r.get::<_,String>(2)?))).optional()?;
    let Some((scope, route_version, json)) = row else {
        return Ok(None);
    };
    let identity: WindowsQueueIdentity = serde_json::from_str(&json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    // scope 必须与**按同一身份算法**重算的摘要全等：完整逐窗身份使用版本化
    // 命名空间（`windows-window-route-v1:`），legacy 身份保持原 digest。只认全等，
    // 不跨窗、不把不同身份当同一 scope，也不放宽 legacy。
    let (expected_scope, _) = identity.scope()?;
    if identity.target.session_id != session || expected_scope != scope {
        return Ok(None);
    }
    Ok(Some(WindowsQueueCredential {
        identity,
        scope,
        route_version,
    }))
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn set_windows_paused(
    conn: &Connection,
    scope: &str,
    paused: bool,
    expected_revision: u64,
) -> rusqlite::Result<bool> {
    let Ok(revision) = i64::try_from(expected_revision) else {
        return Ok(false);
    };
    Ok(conn.execute("UPDATE opencode_windows_queue_scopes SET paused=?2,revision=revision+1 WHERE scope=?1 AND revision=?3",
        params![scope,paused,revision])? == 1)
}

/// 新正文若入队，现存同窗同路由的每一条 queued / dispatching 都比它早。
/// 与 claim_where_fragment 的 FIFO 条件一致。只投影布尔值，不给出其他设备的行。
#[cfg(target_os = "macos")]
pub(crate) fn scoped_fifo_pending(
    conn: &Connection,
    session: &str,
    scope: &str,
    route_version: Option<i64>,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_outbox o
         JOIN opencode_windows_queue_actions x ON x.action_id=o.action_id
         JOIN opencode_native_actions a ON a.action_id=o.action_id AND a.session_id=o.session_id
         WHERE o.session_id=?1 AND x.scope=?2 AND x.route_version IS ?3
           AND a.state IN ('queued','dispatching'))",
        params![session, scope, route_version],
        |row| row.get(0),
    )
}

pub(crate) type WindowsActionScope<'a> = (&'a str, Option<i64>);

pub(crate) fn windows_action_scope(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<(String, Option<i64>)>> {
    conn.query_row(
        "SELECT scope,route_version FROM opencode_windows_queue_actions WHERE action_id=?1",
        [action_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// **写后复核（route / credential / action）**：写入之后，三者必须仍与本次
/// **已证完整窗身份**全等。
///
/// * `Ok(true)` = Current：逐窗路由仍 `active` 且版本全等；动作登记冻结的
///   scope/版本全等；本次令牌的凭据**存在**且 `(scope, route_version)` 与本次
///   已证路由精确全等，同一 scope 不残留无路由凭据；
/// * `Ok(false)` = Invalid：读到明确不符（换代/换窗/凭据漂移/凭据缺失），调用方
///   按现有受控拒绝处理并**整体回滚**；
/// * `Err` = 读不到（锁忙/数据库暂时不可用）：**不是**证据不符——调用方按 Busy
///   保留原回执（`OC_READ_BUSY`），不写墓碑、不重投、不改派，绝不折成
///   `OC_ROUTE_WINDOW_MISMATCH` / `source_changed`。
///
/// 旧命名空间凭据（`window_identity`/`project_id` 缺失时代）不参与本次复核：
/// 它们无法表达逐窗身份，既不冒充本窗证据，也不因历史格式被判成漂移。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn windows_post_write_anchors_current(
    conn: &Connection,
    identity: &WindowsQueueIdentity,
    device: &str,
    session: &str,
    token: &str,
    action_id: &str,
    version: i64,
) -> rusqlite::Result<bool> {
    let (scope, _) = identity.scope()?;
    // ① 逐窗路由：完整窗键 + 服务代 + active + 精确版本。
    if identity.current_route(conn)? != Some(Some(version)) {
        return Ok(false);
    }
    // ② 动作：登记时冻结的 scope/route_version 必须与本次验证全等。
    if windows_action_scope(conn, action_id)? != Some((scope.clone(), Some(version))) {
        return Ok(false);
    }
    // ③ 凭据（D6 根事务凭据锚点）：本次令牌凭据必须**存在**，且 scope 与
    // route_version 必须与本次已证路由精确全等——缺失、跨窗或旧版本一律不是
    // 本事务的授权锚，整体回滚（不得以「既有凭据未覆盖本窗」为由跳过）。
    match windows_credential(conn, device, session, token)? {
        Some(credential)
            if credential.scope == scope && credential.route_version == Some(version) => {}
        _ => return Ok(false),
    }
    // 同一 scope 不得残留无路由凭据（本事务内的升级/补齐必须已覆盖）。
    let pending: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_windows_queue_credentials \
         WHERE device_id=?1 AND session_id=?2 AND scope=?3 AND route_version IS NULL)",
        params![device, session, scope],
        |row| row.get(0),
    )?;
    Ok(!pending)
}

/// T4（A04）：队列行冻结的目标/作用域/路由版本/契约摘要/修订号证据。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OutboxFrozenEvidence {
    pub target_json: Option<String>,
    pub scope: Option<String>,
    pub route_version: Option<i64>,
    pub contract_sha256: Option<String>,
    pub object_revision: Option<String>,
    pub capability_revision: Option<String>,
}

/// T4（A04）：写入队列行的冻结证据（仅填空，不覆盖已有冻结记录）。
pub(crate) fn set_frozen_evidence_conn(
    conn: &Connection,
    action_id: &str,
    evidence: &OutboxFrozenEvidence,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE opencode_outbox SET \
            frozen_target_json = COALESCE(frozen_target_json, ?2), \
            frozen_scope = COALESCE(frozen_scope, ?3), \
            frozen_route_version = COALESCE(frozen_route_version, ?4), \
            frozen_contract_sha256 = COALESCE(frozen_contract_sha256, ?5), \
            frozen_object_revision = COALESCE(frozen_object_revision, ?6), \
            frozen_capability_revision = COALESCE(frozen_capability_revision, ?7) \
         WHERE action_id = ?1",
        params![
            action_id,
            evidence.target_json,
            evidence.scope,
            evidence.route_version,
            evidence.contract_sha256,
            evidence.object_revision,
            evidence.capability_revision,
        ],
    )
}

/// T6（A09）：队列行的逐回合关联与终态证据（全部可空；旧行缺证据一律映射 `Unknown`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OutboxTurnEvidence {
    pub previous_turn_id: Option<String>,
    pub started_turn_id: Option<String>,
    pub turn_terminal_evidence: Option<String>,
}

/// T6（A09）：写入队列行的回合证据。`previous_turn_id` / `started_turn_id` 仅填空不覆盖；
/// `turn_terminal_evidence` 在传入 `Some` 时更新（例如 `natural_end` / `interrupted`）。
pub(crate) fn set_turn_evidence_conn(
    conn: &Connection,
    action_id: &str,
    evidence: &OutboxTurnEvidence,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE opencode_outbox SET \
            previous_turn_id = COALESCE(previous_turn_id, ?2), \
            started_turn_id = COALESCE(started_turn_id, ?3), \
            turn_terminal_evidence = COALESCE(?4, turn_terminal_evidence) \
         WHERE action_id = ?1",
        params![
            action_id,
            evidence.previous_turn_id,
            evidence.started_turn_id,
            evidence.turn_terminal_evidence,
        ],
    )
}

/// F5（A09）：按原目标、原代次、原行绑定实际起跑回合标识（仅填空不覆盖）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn bind_started_turn_for_row_conn(
    conn: &Connection,
    action_id: &str,
    session_id: &str,
    directory: &str,
    service_id: &str,
    runtime_pid: i64,
    runtime_started_at_ms: i64,
    started_turn_id: &str,
    initial_terminal: Option<&str>,
) -> rusqlite::Result<usize> {
    // 首次绑定仅替换入队前遗留的旧回合占位态，不覆盖 interrupted 或其他未知已定终态。
    conn.execute(
        "UPDATE opencode_outbox SET \
            turn_terminal_evidence = CASE \
                WHEN turn_terminal_evidence = 'interrupted' THEN 'interrupted' \
                WHEN started_turn_id IS NULL AND (turn_terminal_evidence IS NULL OR turn_terminal_evidence IN ('active', 'no_previous_proven', 'natural_end')) THEN ?8 \
                WHEN turn_terminal_evidence IS NULL OR turn_terminal_evidence IN ('active', 'no_previous_proven') \
                    THEN COALESCE(?8, turn_terminal_evidence) \
                ELSE turn_terminal_evidence \
            END, \
            started_turn_id = COALESCE(started_turn_id, ?7) \
         WHERE action_id = ?1 \
           AND session_id = ?2 \
           AND (started_turn_id IS NULL OR started_turn_id = ?7) \
           AND EXISTS ( \
               SELECT 1 FROM opencode_native_actions a \
               WHERE a.action_id = opencode_outbox.action_id \
                 AND a.session_id = opencode_outbox.session_id \
                 AND a.directory = ?3 \
                 AND a.service_id = ?4 \
                 AND a.runtime_pid = ?5 \
                 AND a.runtime_started_at_ms = ?6 \
           )",
        params![
            action_id,
            session_id,
            directory,
            service_id,
            runtime_pid,
            runtime_started_at_ms,
            started_turn_id,
            initial_terminal,
        ],
    )
}

/// F5（A09）：按原目标、原代次、原行与已绑定的起跑回合号写入终态证据；
/// 禁止把后续回合或其它代次的事件归属到上一行，也禁止覆盖已定终态。
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_turn_terminal_for_row_conn(
    conn: &Connection,
    action_id: &str,
    session_id: &str,
    directory: &str,
    service_id: &str,
    runtime_pid: i64,
    runtime_started_at_ms: i64,
    expected_turn_id: &str,
    terminal: &str,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE opencode_outbox SET \
            turn_terminal_evidence = ?8 \
         WHERE action_id = ?1 \
           AND session_id = ?2 \
           AND started_turn_id = ?7 \
           AND (turn_terminal_evidence IS NULL OR turn_terminal_evidence IN ('active', 'no_previous_proven')) \
           AND EXISTS ( \
               SELECT 1 FROM opencode_native_actions a \
               WHERE a.action_id = opencode_outbox.action_id \
                 AND a.session_id = opencode_outbox.session_id \
                 AND a.directory = ?3 \
                 AND a.service_id = ?4 \
                 AND a.runtime_pid = ?5 \
                 AND a.runtime_started_at_ms = ?6 \
           )",
        params![
            action_id,
            session_id,
            directory,
            service_id,
            runtime_pid,
            runtime_started_at_ms,
            expected_turn_id,
            terminal,
        ],
    )
}

/// F5（A09）：队列首行在入队时观察到原回合正在执行（previous_turn_id 已记录，
/// started_turn_id 为空），当观察到该原回合自然结束或中断时，更新本行的
/// turn_terminal_evidence；绝不把不同回合号的事件归给它。
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_previous_turn_terminal_for_queued_row_conn(
    conn: &Connection,
    action_id: &str,
    session_id: &str,
    directory: &str,
    service_id: &str,
    runtime_pid: i64,
    runtime_started_at_ms: i64,
    expected_previous_turn_id: &str,
    terminal: &str,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE opencode_outbox SET \
            turn_terminal_evidence = ?8 \
         WHERE action_id = ?1 \
           AND session_id = ?2 \
           AND previous_turn_id = ?7 \
           AND started_turn_id IS NULL \
           AND (turn_terminal_evidence IS NULL OR turn_terminal_evidence = 'active') \
           AND EXISTS ( \
               SELECT 1 FROM opencode_native_actions a \
               WHERE a.action_id = opencode_outbox.action_id \
                 AND a.session_id = opencode_outbox.session_id \
                 AND a.directory = ?3 \
                 AND a.service_id = ?4 \
                 AND a.runtime_pid = ?5 \
                 AND a.runtime_started_at_ms = ?6 \
                 AND a.state = 'queued' \
           )",
        params![
            action_id,
            session_id,
            directory,
            service_id,
            runtime_pid,
            runtime_started_at_ms,
            expected_previous_turn_id,
            terminal,
        ],
    )
}

/// F5（A09）：手动中断目标会话当前回合时，按原目标与原代次将最近的在途队列行
/// 标记为 `interrupted`（已定终态不覆盖），防止后继队列行被自动续派。
pub(crate) fn record_active_turn_interrupted_for_target_conn(
    conn: &Connection,
    session_id: &str,
    directory: &str,
    service_id: &str,
    runtime_pid: i64,
    runtime_started_at_ms: i64,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE opencode_outbox SET turn_terminal_evidence = 'interrupted' \
         WHERE action_id = ( \
             SELECT o.action_id FROM opencode_outbox o \
             JOIN opencode_native_actions a \
               ON a.action_id = o.action_id AND a.session_id = o.session_id \
             WHERE o.session_id = ?1 \
               AND a.directory = ?2 \
               AND a.service_id = ?3 \
               AND a.runtime_pid = ?4 \
               AND a.runtime_started_at_ms = ?5 \
               AND ( \
                   (a.state IN ('acknowledged','confirmed','unconfirmed','settled') \
                       AND (o.turn_terminal_evidence IS NULL OR o.turn_terminal_evidence = 'active')) \
                   OR (a.state = 'queued' AND o.turn_terminal_evidence = 'active') \
               ) \
             ORDER BY o.seq DESC LIMIT 1 \
         )",
        params![
            session_id,
            directory,
            service_id,
            runtime_pid,
            runtime_started_at_ms,
        ],
    )
}

/// T6（A09）：读取队列行的回合证据。
#[cfg(test)]
pub(crate) fn get_turn_evidence_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<OutboxTurnEvidence>> {
    conn.query_row(
        "SELECT previous_turn_id, started_turn_id, turn_terminal_evidence \
         FROM opencode_outbox WHERE action_id = ?1",
        params![action_id],
        |row| {
            Ok(OutboxTurnEvidence {
                previous_turn_id: row.get(0)?,
                started_turn_id: row.get(1)?,
                turn_terminal_evidence: row.get(2)?,
            })
        },
    )
    .optional()
}

/// 逐窗 FIFO 仍优先保留未发和未决项。已实际认领的旧终态若被同上游后续
/// 正式消息接替，则按派发序核对该消息，避免用本窗旧消息卡住另一窗的新回合。
/// 回合取证、自动派发预检和事务内复核共用这个选择，不为旧库猜测次序。
pub(crate) fn scoped_previous_action(
    conn: &Connection,
    id: &str,
    scope: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "WITH prior AS (
            SELECT o.action_id,o.upstream_v1,o.dispatch_seq_v1,a.state
            FROM opencode_outbox cur
            JOIN opencode_native_actions me ON me.action_id=cur.action_id
            JOIN opencode_outbox o ON o.session_id=cur.session_id AND o.seq<cur.seq
            JOIN opencode_native_actions a ON a.action_id=o.action_id AND a.session_id=o.session_id
            JOIN opencode_windows_queue_actions x ON x.action_id=o.action_id
            WHERE cur.action_id=?1 AND a.directory=me.directory AND x.scope=?2
              AND a.state<>'not_sent' AND a.reason_code IS NOT ?3
              AND NOT (a.state IN ('acknowledged','unconfirmed') AND a.device_id=me.device_id AND a.reason_code IS 'user_abandoned')
            ORDER BY o.seq DESC LIMIT 1
        )
        SELECT coalesce((
            SELECT n.action_id FROM opencode_outbox n JOIN opencode_native_actions b USING(action_id,session_id)
            WHERE prior.state IN ('confirmed','unknown_confirmed') AND n.upstream_v1=prior.upstream_v1
              AND n.upstream_v1=(SELECT upstream_v1 FROM opencode_outbox WHERE action_id=?1)
              AND n.dispatch_seq_v1>prior.dispatch_seq_v1 AND n.action_id<>?1
              AND b.state NOT IN ('not_sent','not_accepted')
            ORDER BY n.dispatch_seq_v1 DESC LIMIT 1
        ),prior.action_id) FROM prior",
        params![id,scope,OUTBOX_RETRACTED], |r|r.get(0),
    ).optional()
}

/// T6（A09）：同一事务内读取指定队列行之前的上一回合终态。
///
/// 规则：
/// - 若存在严格更早的非撤回/非 `not_sent` 队列行：
///   - `queued` / `dispatching` => `Active`
///   - `acknowledged` / `unconfirmed` / `settled`：若 `started_turn_id` 为空（已受理但未关联起跑回合）=> `Unknown`；
///     否则按 `turn_terminal_evidence` 映射（仅 `natural_end` 允许自动续派）。
/// - 若不存在更早队列行：仅当本行显式带有 `turn_terminal_evidence`（如新入队首行记录的
///   `no_previous_proven` 或 `natural_end`）才按其映射；旧行全 NULL 一律返回 `Unknown`。
pub(crate) fn previous_turn_state_in_transaction(
    conn: &Connection,
    session_id: &str,
    directory: &str,
    action_id: &str,
    scope: Option<&str>,
) -> rusqlite::Result<crate::services::opencode_native::outbox::PreviousTurn> {
    use crate::services::opencode_native::outbox::PreviousTurn;
    let current: Option<(i64, Option<String>, Option<String>, String)> = conn
        .query_row(
            "SELECT o.seq, o.previous_turn_id, o.turn_terminal_evidence, a_cur.device_id \
             FROM opencode_outbox o \
             JOIN opencode_native_actions a_cur ON a_cur.action_id = o.action_id AND a_cur.session_id = o.session_id \
             WHERE o.action_id = ?1 AND o.session_id = ?2",
            params![action_id, session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((current_seq, own_previous_turn_id, own_terminal, current_device_id)) = current else {
        return Ok(PreviousTurn::Unknown);
    };
    // 原停止请求已经取得写权。即使本行原先没有等待对象，也不能让更早的
    // 自然结束证据代替本次停止结果。手动选择未发项另走独立的原行 CAS。
    if matches!(
        own_terminal.as_deref(),
        Some("stop_requested" | "interrupted" | "manual_only")
    ) {
        return Ok(PreviousTurn::from_evidence(own_terminal.as_deref()));
    }
    let prev: Option<(String, Option<String>, Option<String>)> = if let Some(scope) = scope {
        let previous = scoped_previous_action(conn, action_id, scope)?;
        conn.query_row(
            "SELECT a.state,o.started_turn_id,o.turn_terminal_evidence
            FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
            WHERE o.action_id=?1 AND o.session_id=?2 AND a.directory=?3",
            params![previous, session_id, directory],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
    } else {
        conn.query_row(
            "SELECT a.state, o.started_turn_id, o.turn_terminal_evidence \
             FROM opencode_outbox o \
             JOIN opencode_native_actions a ON a.action_id = o.action_id AND a.session_id = o.session_id \
             WHERE o.session_id = ?1 AND a.directory = ?2 \
               AND o.seq < ?3 \
               AND a.state <> 'not_sent' \
               AND a.reason_code IS NOT ?4 \
               AND NOT (a.state IN ('acknowledged', 'unconfirmed') AND a.device_id = ?5 AND a.reason_code IS 'user_abandoned') \
               AND NOT EXISTS (SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id = o.action_id) \
             ORDER BY o.seq DESC LIMIT 1",
            params![session_id, directory, current_seq, OUTBOX_RETRACTED, &current_device_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
    };
    if let Some((prev_state, prev_started_turn_id, prev_terminal)) = prev {
        let prev_turn = match prev_state.as_str() {
            "queued" | "dispatching" => PreviousTurn::Active,
            "acknowledged" | "unconfirmed" | "settled" | "confirmed" => {
                if prev_started_turn_id.is_none() {
                    PreviousTurn::Unknown
                } else {
                    match prev_terminal.as_deref() {
                        Some("natural_end") => PreviousTurn::NaturalEnd,
                        Some("active") => PreviousTurn::Active,
                        Some("interrupted") => PreviousTurn::Interrupted,
                        _ => PreviousTurn::Unknown,
                    }
                }
            }
            _ => PreviousTurn::Unknown,
        };
        // 前序队列行尚未自然结束（active / interrupted / unknown）时优先阻塞，保持保序与防重。
        if prev_turn != PreviousTurn::NaturalEnd {
            return Ok(prev_turn);
        }
        // 前序队列行已自然结束，但当前行记录了自己正在等待的独立回合（如桌面启动的回合乙）时，
        // 绝不得用更早历史消息的 natural_end 覆盖当前行的等待目标。
        if own_previous_turn_id.is_some() {
            return Ok(match own_terminal.as_deref() {
                Some("natural_end") => PreviousTurn::NaturalEnd,
                Some("active") => PreviousTurn::Active,
                Some("interrupted") => PreviousTurn::Interrupted,
                _ => PreviousTurn::Unknown,
            });
        }
        return Ok(PreviousTurn::NaturalEnd);
    }
    if own_terminal.is_some() {
        Ok(PreviousTurn::from_evidence(own_terminal.as_deref()))
    } else {
        Ok(PreviousTurn::Unknown)
    }
}

/// T4（A04）：读取队列行的冻结证据。旧行全为 `None`，仍可查看/本地放弃，绝不自动重放。
#[allow(dead_code)]
pub(crate) fn get_frozen_evidence_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<OutboxFrozenEvidence>> {
    conn.query_row(
        "SELECT frozen_target_json, frozen_scope, frozen_route_version, \
                frozen_contract_sha256, frozen_object_revision, frozen_capability_revision \
         FROM opencode_outbox WHERE action_id = ?1",
        params![action_id],
        |row| {
            Ok(OutboxFrozenEvidence {
                target_json: row.get(0)?,
                scope: row.get(1)?,
                route_version: row.get(2)?,
                contract_sha256: row.get(3)?,
                object_revision: row.get(4)?,
                capability_revision: row.get(5)?,
            })
        },
    )
    .optional()
}

/// 读取 `opencode_outbox` 行上冻结的 `attribution_track` 可空值（7B / B12）。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn get_attribution_track_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT attribution_track FROM opencode_outbox WHERE action_id = ?1",
        [action_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .map(Option::flatten)
}

/// 在调用方事务内一次性冻结 `opencode_outbox` 行的 `attribution_track`（禁止跨轨覆盖）。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn set_attribution_track_in_transaction(
    conn: &Connection,
    action_id: &str,
    track: &str,
) -> rusqlite::Result<bool> {
    if !super::opencode_actions::is_valid_attribution_track(track) {
        return Err(rusqlite::Error::InvalidParameterName(
            "invalid attribution_track value".to_owned(),
        ));
    }
    let updated = conn.execute(
        "UPDATE opencode_outbox SET attribution_track = ?2 \
         WHERE action_id = ?1 AND attribution_track IS NULL",
        params![action_id, track],
    )?;
    if updated == 1 {
        return Ok(true);
    }
    let existing = get_attribution_track_conn(conn, action_id)?;
    Ok(existing.as_deref() == Some(track))
}

/// 独立事务一次性冻结 `opencode_outbox` 行的 `attribution_track`（已冻结不同轨道时返回 `Ok(false)`）。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn set_attribution_track_conn(
    conn: &Connection,
    action_id: &str,
    track: &str,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let ok = set_attribution_track_in_transaction(&tx, action_id, track)?;
    tx.commit()?;
    Ok(ok)
}

/// 只读；没有会话状态行时默认允许派发，不为 GET 创建修订。仅测试消费；
/// 生产读取走 [`target_state_conn`]（目标级状态）。
#[cfg(test)]
pub(crate) fn session_state_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<(u64, bool)> {
    Ok(conn
        .query_row(
            "SELECT revision,paused FROM opencode_outbox_sessions WHERE session_id=?1",
            [session_id],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((0, false)))
}

/// 目标级状态：缺行仅表示尚未建立本地状态，不授予 queued 派发权。
pub(crate) fn target_state_conn(
    conn: &Connection,
    session_id: &str,
    directory: &str,
) -> rusqlite::Result<(u64, bool)> {
    Ok(conn.query_row(
        "SELECT revision,paused FROM opencode_outbox_targets WHERE session_id=?1 AND directory=?2",
        params![session_id, directory], |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)),
    ).optional()?.unwrap_or((0, false)))
}

pub(crate) fn set_paused_target_in_transaction(
    conn: &Connection,
    session_id: &str,
    directory: &str,
    paused: bool,
    expected_revision: u64,
) -> rusqlite::Result<bool> {
    let Ok(revision) = i64::try_from(expected_revision) else {
        return Ok(false);
    };
    let updated = conn.execute("UPDATE opencode_outbox_targets SET paused=?3,revision=revision+1 WHERE session_id=?1 AND directory=?2 AND revision=?4 AND EXISTS (SELECT 1 FROM settings WHERE key='opencode.outbox_target_schema_version' AND value='1')", params![session_id, directory, paused, revision])?;
    if updated == 1 {
        return Ok(true);
    }
    if revision != 0 {
        return Ok(false);
    }
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO opencode_outbox_targets(session_id,directory,revision,paused)
         SELECT ?1,?2,1,?3 WHERE EXISTS (SELECT 1 FROM settings WHERE key='opencode.outbox_target_schema_version' AND value='1')
         AND (?3=1 OR NOT EXISTS (SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a ON a.action_id=o.action_id AND a.session_id=o.session_id WHERE a.session_id=?1 AND a.directory=?2 AND a.state='queued'))",
        params![session_id, directory, paused],
    )?;
    Ok(inserted == 1)
}

/// 撤回本地未交付项；claim 后不能碰原生受理项。墓碑与正文销毁同事务。
#[cfg(test)]
pub(crate) fn retract_conn(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    action_id: &str,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let applied = retract_in_transaction(&tx, device_id, session_id, action_id)?;
    tx.commit()?;
    Ok(applied)
}

pub(crate) fn retract_in_transaction(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    action_id: &str,
) -> rusqlite::Result<bool> {
    retract_impl(conn, device_id, session_id, action_id, false)
}

/// 逐窗撤回（Windows 原生队列专用）：只清逐窗 scope 行，不回退旧目录队列修订。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn retract_scoped_in_transaction(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    action_id: &str,
) -> rusqlite::Result<bool> {
    retract_impl(conn, device_id, session_id, action_id, true)
}

fn retract_impl(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    action_id: &str,
    scoped: bool,
) -> rusqlite::Result<bool> {
    // D-N5-2（孤儿待发项）：`not_sent` 且无放弃理由的行（客户端在门轮被中止、
    // reserve 已落但 claim 从未发生 = **从未出网**）同样可撤回——撤回 = 写入放弃
    // 理由，零网络写，且使其脱离未决谓词（不再挡显式重选）。可撤回集因此是：
    // ① 常规排队项（queued + 冻结载荷在案）；② 无 outbox 行的 not_sent(NULL) 孤儿。
    // 撤回控制行单独结算，原发送行不经过 apply_finish_conn。先固定原设备
    // 尚未认领的预留，原行墓碑和附件释放共用调用方的逐窗事务。
    #[cfg(target_os = "macos")]
    let reserved = if scoped {
        super::opencode_actions::get_action_conn(conn, action_id)?.filter(|row| {
            row.device_id == device_id
                && row.session_id == session_id
                && row.operation == "send"
                && row.state == crate::services::opencode_native::types::ActionState::NotSent
                && row.reason_code.is_none()
        })
    } else {
        None
    };
    let changed = conn.execute("UPDATE opencode_native_actions SET state='not_sent',reason_code='outbox_retracted',updated_at=?4 WHERE action_id=?1 AND device_id=?2 AND session_id=?3 AND ((state='queued' AND EXISTS (SELECT 1 FROM opencode_outbox o WHERE o.action_id=?1 AND o.command_json IS NOT NULL)) OR (state='not_sent' AND reason_code IS NULL))", params![action_id,device_id,session_id,chrono::Utc::now().timestamp_millis()])?;
    if changed == 1 {
        #[cfg(target_os = "macos")]
        if let Some(row) = reserved.as_ref() {
            super::opencode_upload_objects::release_unsent_intent(conn, row)?;
        }
        conn.execute(
            "UPDATE opencode_outbox SET command_json=NULL WHERE action_id=?1",
            [action_id],
        )?;
        if !scoped {
            conn.execute("UPDATE opencode_outbox_targets SET revision=revision+1 WHERE EXISTS (SELECT 1 FROM opencode_native_actions a WHERE a.action_id=?1 AND a.session_id=opencode_outbox_targets.session_id AND a.directory=opencode_outbox_targets.directory)", [action_id])?;
        }
    }
    Ok(changed == 1)
}

/// 只接收已由动作账本 reserve 的发送意图；重复请求不覆盖 FIFO 序号或正文。
#[cfg(test)]
pub(crate) fn enqueue_conn(
    conn: &Connection,
    command: &crate::services::opencode_native::types::NativeCommand,
) -> rusqlite::Result<bool> {
    let crate::services::opencode_native::types::NativeOperation::Send(send) = &command.operation
    else {
        return Ok(false);
    };
    enqueue_frozen_conn(conn, command, &[], send, None, None)
}

/// 只接收已由动作账本 reserve 的发送意图；重复请求不覆盖 FIFO 序号或正文。
///
/// H1（队列变更窗口 CAS）：`expected_window = Some` 时，`not_sent → queued` 的
/// UPDATE 追加与 G1 最终 claim **同一份**窗口 CAS 谓词（[`super::opencode_actions::
/// window_guard_sql`]）——回声验证后、入队事务提交前伴表窗口身份或路由版本漂移
/// ⇒ UPDATE 落空（rows==0，零写拒绝）：**新项不入队**（outbox 零新行）、重绑
/// 替换的**原项不撤回不替换**（原项撤回在 UPDATE 成功之后才执行，整体早退）。
/// 拒绝原因由调用方留存（`Some` 时不得把 rows==0 冒充「指纹不匹配」）。
/// `None` = 门未装配（既有测试逃逸语义，不加窗条件，与 G1 claim 逐字一致）。
#[cfg(test)]
pub(crate) fn enqueue_frozen_conn(
    conn: &Connection,
    command: &crate::services::opencode_native::types::NativeCommand,
    attachment_paths: &[String],
    send: &crate::services::opencode_native::types::SendPayload,
    source_action_id: Option<&str>,
    expected_window: Option<&super::opencode_actions::ExpectedWindow>,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let enqueued = enqueue_frozen_in_transaction(
        &tx,
        command,
        attachment_paths,
        send,
        source_action_id,
        expected_window,
    )?;
    if enqueued {
        tx.commit()?;
    }
    Ok(enqueued)
}

#[cfg(test)]
pub(crate) fn enqueue_frozen_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    command: &crate::services::opencode_native::types::NativeCommand,
    attachment_paths: &[String],
    send: &crate::services::opencode_native::types::SendPayload,
    source_action_id: Option<&str>,
    expected_window: Option<&super::opencode_actions::ExpectedWindow>,
) -> rusqlite::Result<bool> {
    enqueue_scoped_frozen_in_transaction(
        tx,
        command,
        attachment_paths,
        send,
        source_action_id,
        expected_window,
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn enqueue_scoped_frozen_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    command: &crate::services::opencode_native::types::NativeCommand,
    attachment_paths: &[String],
    send: &crate::services::opencode_native::types::SendPayload,
    source_action_id: Option<&str>,
    expected_window: Option<&super::opencode_actions::ExpectedWindow>,
    scoped: bool,
    contract_sha256: Option<&str>,
) -> rusqlite::Result<bool> {
    enqueue_scoped_frozen_capturing_evidence(
        tx,
        command,
        attachment_paths,
        send,
        source_action_id,
        expected_window,
        scoped,
        contract_sha256,
    )
    .map(|(enqueued, _)| enqueued)
}

/// 与 [`enqueue_scoped_frozen_in_transaction`] 同一实现，但把事务内固定的证据
/// 期望带回调用方：重绑 claim 事务在最后一次写之后、commit 之前，用这份期望
/// 再回读比对一次（而不是只看库内是否自洽）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn enqueue_scoped_frozen_capturing_evidence(
    tx: &rusqlite::Transaction<'_>,
    command: &crate::services::opencode_native::types::NativeCommand,
    attachment_paths: &[String],
    send: &crate::services::opencode_native::types::SendPayload,
    source_action_id: Option<&str>,
    expected_window: Option<&super::opencode_actions::ExpectedWindow>,
    scoped: bool,
    contract_sha256: Option<&str>,
) -> rusqlite::Result<(bool, Option<RebindEvidenceExpectation>)> {
    enqueue_with_window_guards(
        tx,
        command,
        attachment_paths,
        &[],
        send,
        source_action_id,
        expected_window,
        None,
        scoped,
        contract_sha256,
    )
}

/// Windows 使用与最终 claim 相同的一次选择，事务内按同窗同版本入队。
///
/// `attachment_sha256` 是本端已核验的每份冻结副本内容摘要（与 `attachment_paths`
/// 一一对应）：随冻结载荷持久化，供队列重投/冷恢复按同一份内容证据复验。带附件
/// 而证据条数不符时拒绝入队（fail-closed，绝不写「无证据可复验」的排队项）。
#[cfg(any(windows, target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn enqueue_windows_frozen_capturing_evidence(
    tx: &rusqlite::Transaction<'_>,
    command: &crate::services::opencode_native::types::NativeCommand,
    attachment_paths: &[String],
    attachment_sha256: &[String],
    send: &crate::services::opencode_native::types::SendPayload,
    source_action_id: Option<&str>,
    expected: &super::opencode_actions::ExpectedWindowsWindow,
    contract_sha256: Option<&str>,
) -> rusqlite::Result<(bool, Option<RebindEvidenceExpectation>)> {
    if !expected.is_complete() || attachment_paths.len() != attachment_sha256.len() {
        return Ok((false, None));
    }
    enqueue_with_window_guards(
        tx,
        command,
        attachment_paths,
        attachment_sha256,
        send,
        source_action_id,
        None,
        Some(expected),
        true,
        contract_sha256,
    )
}

#[allow(clippy::too_many_arguments)]
fn enqueue_with_window_guards(
    tx: &rusqlite::Transaction<'_>,
    command: &crate::services::opencode_native::types::NativeCommand,
    attachment_paths: &[String],
    attachment_sha256: &[String],
    send: &crate::services::opencode_native::types::SendPayload,
    source_action_id: Option<&str>,
    expected_window: Option<&super::opencode_actions::ExpectedWindow>,
    expected_windows: Option<&super::opencode_actions::ExpectedWindowsWindow>,
    scoped: bool,
    contract_sha256: Option<&str>,
) -> rusqlite::Result<(bool, Option<RebindEvidenceExpectation>)> {
    use crate::services::opencode_native::actions::payload_sha256;
    // 摘要证据只按「逐份对应」解释：非空必与路径等长，否则整体拒绝（绝不部分绑定）。
    if !attachment_sha256.is_empty() && attachment_sha256.len() != attachment_paths.len() {
        return Ok((false, None));
    }
    let mut frozen_command = command.clone();
    if scoped {
        // 冷恢复从原窗证据生成当次绑定，不在冻结正文中保存可用于本地控制的令牌。
        frozen_command.binding_token.clear();
    }
    let queued_frozen = {
        let mut frozen = crate::services::opencode_native::outbox::FrozenSend {
            command: frozen_command,
            attachment_paths: attachment_paths.to_vec(),
            send: send.clone(),
        };
        if source_action_id.is_some() {
            // A（2026-12-03 架构裁决）：重绑替换入队的冻结载荷必须使用**新动作**的
            // 关联 id。实际写入计划（`Plan::Send`）与回读定性都按 `msg_<新 action id>`
            // 出网；若沿用源行的 `send`（其 clientMessageId 是 `msg_<源 action id>`），
            // 入队载荷、证据摘要与真实写出就会各说各话。源行的 id 只属于源行自己的
            // 墓碑记录，不得随替换载荷迁入新行。
            frozen.send.client_message_id =
                crate::services::opencode_native::actions::client_message_id_of(&command.action_id);
        }
        frozen
    };
    // 冻结载荷连同逐份附件摘要证据一起持久化：初始发送与队列重投/冷恢复消费
    // **同一份**内容证据（不是只比路径/名称/大小）。
    let json = crate::services::opencode_native::outbox::frozen_json_with_attachment_digests(
        &queued_frozen,
        attachment_sha256,
    )
    .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let now = chrono::Utc::now().timestamp_millis();
    // **Task 5a：先复核源行 → 首次写前固定证据期望 → 写证据 → 撤旧 → 写新**。
    // 期望值在任何写之前用源行库内载荷 + 本次冻结载荷算出；后续 INSERT、写后回读
    // 与调用方提交前回读都只比对这一份，杜绝「库内自洽但内容被换」。
    let evidence = match source_action_id {
        Some(source) => {
            // **证据表不可用即 fail closed**：缺表 / 同名非表对象 / 缺列时不继续
            // ——继续会先撤旧正文却写不进证据，旧意图永久不可取证。真实 SQL 错误
            // 经 `?` 上抛（不是「不可用」）。
            if !rebind_evidence_schema_ready_conn(tx)? {
                return Ok((false, None));
            }
            match rebind_source_ready_in_transaction(tx, &command.action_id, source)? {
                Some(frozen) => {
                    let expected = rebind_evidence_expectation(
                        &command.action_id,
                        source,
                        &frozen,
                        &queued_frozen,
                        now,
                    )?;
                    record_rebind_evidence_in_transaction(tx, &expected)?;
                    Some(expected)
                }
                None => return Ok((false, None)),
            }
        }
        None => None,
    };
    let enqueue_sql = format!(
        "UPDATE opencode_native_actions SET state='queued',updated_at=?4 \
         WHERE action_id=?1 AND session_id=?2 AND operation IN ('send','rebind_outbox') \
         AND payload_sha256=?3 AND state='not_sent' AND reason_code IS NULL {}{}",
        expected_window
            .map(|_| super::opencode_actions::window_guard_sql(5, 6, 7))
            .unwrap_or_default(),
        expected_windows
            .map(|_| super::opencode_actions::windows_window_guard_sql(5))
            .unwrap_or_default()
    );
    let updated = match (expected_window, expected_windows) {
        (_, Some(expected)) => {
            use rusqlite::types::Value;
            let mut values = vec![
                Value::Text(command.action_id.clone()),
                Value::Text(command.session_id.clone()),
                Value::Text(payload_sha256(command)),
                Value::Integer(now),
            ];
            values.extend(super::opencode_actions::windows_window_guard_values(
                expected,
            ));
            tx.execute(&enqueue_sql, rusqlite::params_from_iter(values))?
        }
        (Some(expected), None) => tx.execute(
            &enqueue_sql,
            params![
                command.action_id,
                command.session_id,
                payload_sha256(command),
                now,
                expected.route_version,
                expected.window_pid,
                expected.window_boot
            ],
        )?,
        (None, None) => tx.execute(
            &enqueue_sql,
            params![
                command.action_id,
                command.session_id,
                payload_sha256(command),
                now
            ],
        )?,
    };
    if updated != 1 {
        return Ok((false, None));
    }
    if let Some(source) = evidence.as_ref() {
        let device_id: String = tx.query_row(
            "SELECT device_id FROM opencode_native_actions WHERE action_id=?1",
            [&command.action_id],
            |r| r.get(0),
        )?;
        // 用**已解包**的期望（`source`）取源 id——`evidence` 本身是 Option，
        // 直接取字段会编译失败。
        let source_id = source.source_action_id.as_str();
        let same_target: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM opencode_native_actions original JOIN opencode_native_actions replacement ON original.session_id=replacement.session_id AND original.directory=replacement.directory AND original.device_id=replacement.device_id WHERE original.action_id=?1 AND replacement.action_id=?2)", params![source_id, command.action_id], |r| r.get(0))?;
        if !same_target || !retract_impl(tx, &device_id, &command.session_id, source_id, scoped)? {
            return Ok((false, None));
        }
    }
    if !scoped {
        tx.execute("INSERT OR IGNORE INTO opencode_outbox_targets(session_id,directory) SELECT a.session_id,a.directory FROM opencode_native_actions a WHERE a.action_id=?1 AND a.directory<>'' AND EXISTS (SELECT 1 FROM settings WHERE key='opencode.outbox_target_schema_version' AND value='1') AND NOT EXISTS (SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions old ON old.action_id=o.action_id AND old.session_id=o.session_id WHERE old.session_id=a.session_id AND old.directory=a.directory AND old.state='queued')", [&command.action_id])?;
        let target_exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM opencode_outbox_targets t JOIN opencode_native_actions a ON a.session_id=t.session_id AND a.directory=t.directory WHERE a.action_id=?1) AND EXISTS (SELECT 1 FROM settings WHERE key='opencode.outbox_target_schema_version' AND value='1')", [&command.action_id], |r| r.get(0))?;
        if !target_exists {
            return Ok((false, None));
        }
    }
    // 只复制预留时的代次。旧预留在重配后继续处理时不得取得本次授权。
    let inserted = tx.execute("INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count,device_gap_v1)
        SELECT ?1,?2,?3,?4,?5,reserve_gap_v1 FROM opencode_native_actions WHERE action_id=?1 AND session_id=?2", params![command.action_id,command.session_id,json,send.text.chars().take(120).collect::<String>(),send.attachment_paths.len() as i64])?;
    // 队列行必须恰好写入 1 行：唯一键冲突/触发器吞行都不得当作成功。
    if inserted != 1 {
        return Err(rusqlite::Error::StatementChangedRows(inserted));
    }
    // T4/F4（A04）：入队时同事务冻结目标/作用域/路由版本/契约摘要/修订号证据（不写空串占位）。
    let (target_json, capability_revision, object_revision): (
        Option<String>,
        Option<String>,
        Option<String>,
    ) = tx
        .query_row(
            "SELECT json_object('serviceId',service_id,'runtimePid',runtime_pid,\
                    'runtimeStartedAtMs',runtime_started_at_ms,'directory',directory),\
                    capability_revision, object_revision \
             FROM opencode_native_actions WHERE action_id=?1",
            [&command.action_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .unwrap_or((None, None, None));
    let (frozen_scope, route_version) = if scoped {
        match windows_action_scope(tx, &command.action_id)? {
            Some((scope, version)) => (Some(scope), version),
            None => (None, None),
        }
    } else {
        let version: Option<i64> = tx
            .query_row(
                "SELECT route_version FROM opencode_native_routes WHERE session_id=?1",
                [&command.session_id],
                |row| row.get(0),
            )
            .optional()?;
        (None, version)
    };
    let frozen_evidence = OutboxFrozenEvidence {
        target_json,
        scope: frozen_scope,
        route_version,
        contract_sha256: contract_sha256
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        object_revision,
        capability_revision,
    };
    set_frozen_evidence_conn(tx, &command.action_id, &frozen_evidence)?;
    // F5（A09）：不再仅凭「无历史队列行」假定 `no_previous_proven`；
    // 回合前序证据必须由调用方在入队事务内依据真实会话观察写入。
    if !scoped {
        tx.execute("UPDATE opencode_outbox_targets SET revision=revision+1 WHERE EXISTS (SELECT 1 FROM opencode_native_actions a WHERE a.action_id=?1 AND a.session_id=opencode_outbox_targets.session_id AND a.directory=opencode_outbox_targets.directory)", [&command.action_id])?;
    }
    // **提交前按库内真实行复核**（Task 5a）：本行必为 queued 且载荷在案并逐字等于
    // 本次写入；重绑还必须在 `main` 中按**首次写前固定的期望**逐字段命中证据行。
    // 任何一项不符 → Err，调用方事务整体回滚（不提交半成品）。
    let queued_ok: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_native_actions a \
         JOIN opencode_outbox o ON o.action_id=a.action_id AND o.session_id=a.session_id \
         WHERE a.action_id=?1 AND a.state='queued' AND o.command_json=?2)",
        params![command.action_id, json],
        |row| row.get(0),
    )?;
    if !queued_ok {
        return Err(rusqlite::Error::StatementChangedRows(0));
    }
    if let Some(expected) = &evidence {
        if !rebind_evidence_matches_conn(tx, &command.action_id, expected)? {
            return Err(rusqlite::Error::StatementChangedRows(0));
        }
    }
    Ok((true, evidence))
}

/// **插队接管**（Task C）：把一条**既有** `queued` 行从队列里提升为 `dispatching`。
///
/// 判据与 [`super::opencode_actions::claim_action_impl`] 的写权判据**同源**（本设备 +
/// 本会话 + 本目录 + `queued` + 冻结载荷在案），只在一点上放宽——这正是「插队」的
/// 定义：**不要求 FIFO 前序为空**（越队是插队的目的，否则只能逐个等前面排完）。
///
/// 暂停仍然生效（`t.paused=0` 是硬条件）：`set_outbox_paused` 表达的是「本地派发整体
/// 停止」，插队是本地派发的一种，暂停期间用户应先恢复再插队——否则「暂停」这个开关
/// 就形同虚设，且恢复时整队会一起涌出，与用户「先只发这一条」的意图相反。
///
/// 返回 `false` = 该行已不可接管（并发派发赢者 / 已终态 / 永久换窗阻断 / 属主或队列不符 / 载荷缺席）。
/// 调用方必须把整个事务回滚：本函数与「本次插队动作自己的 claim」在**同一事务**里，
/// 任一失败即零写出。成功才清除可重试原因和冻结载荷（与 claim 同纪律：`dispatching`
/// 即「可能已发出」，此后不会再有第二次派发）。
#[cfg(test)]
#[allow(
    clippy::too_many_arguments,
    reason = "授权、目标和事务锚点独立传入，避免在校验前丢失或混用。"
)]
pub(crate) fn claim_scoped_prioritized_in_transaction(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    directory: &str,
    action_id: &str,
    epoch: &str,
    now_ms: i64,
    scoped: bool,
) -> rusqlite::Result<bool> {
    claim_scoped_prioritized_checked_in_transaction(
        conn, device_id, session_id, directory, action_id, epoch, now_ms, scoped, None, None, false,
    )
}

/// 只读核对。取原行的属主和保存代次，不依赖状态、正文或是否已取得 claim。
/// 普通续期不会改变行修订，重复断档即使同为手动处理也必须换修订。
pub(crate) struct QueueContinuity {
    pub interrupted: bool,
    pub manual_only: bool,
    current: Option<i64>,
    saved: Option<i64>,
}

pub(crate) fn queue_continuity(conn: &Connection, id: &str) -> rusqlite::Result<QueueContinuity> {
    conn.query_row(
        "SELECT d.validity_gap, CASE WHEN o.action_id IS NULL THEN a.reserve_gap_v1 ELSE o.device_gap_v1 END AS saved_gap,
                o.turn_terminal_evidence IS 'manual_only'
         FROM opencode_native_actions a LEFT JOIN opencode_outbox o USING(action_id,session_id)
         LEFT JOIN remote_devices d ON d.id=a.device_id WHERE a.action_id=?1",
        [id], |row| {
            let current: Option<i64> = row.get(0)?;
            let saved: Option<i64> = row.get(1)?;
            let interrupted = current.is_none_or(|gap| gap < 0) || current != saved;
            Ok(QueueContinuity { interrupted, manual_only: interrupted || row.get::<_,bool>(2)?, current, saved })
        },
    )
}

/// 历史回合证据本身不因重配而改变。所有自动候选（含跨窗）先过原属主连续性门。
pub(crate) fn automatic_previous_turn(
    conn: &Connection,
    session_id: &str,
    directory: &str,
    action_id: &str,
    scope: Option<&str>,
) -> rusqlite::Result<crate::services::opencode_native::outbox::PreviousTurn> {
    if queue_continuity(conn, action_id)?.interrupted {
        return Ok(crate::services::opencode_native::outbox::PreviousTurn::Interrupted);
    }
    previous_turn_state_in_transaction(conn, session_id, directory, action_id, scope)
}

/// 枚举候选只隔离能明确归因于当前行的代次类型错误。数据库故障原样上抛，
/// 单项核对与实际派发仍走严格读取，保留 OC_STORE_FAILED，绝不视为撤权。
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn candidate_previous_turn(
    conn: &Connection,
    session_id: &str,
    directory: &str,
    action_id: &str,
    scope: &str,
) -> rusqlite::Result<crate::services::opencode_native::outbox::PreviousTurn> {
    match automatic_previous_turn(conn, session_id, directory, action_id, Some(scope)) {
        Err(rusqlite::Error::InvalidColumnType(_, name, _))
            if matches!(name.as_str(), "validity_gap" | "saved_gap") =>
        {
            log::debug!("OpenCode queue candidate retained: invalid device continuity evidence");
            Ok(crate::services::opencode_native::outbox::PreviousTurn::Interrupted)
        }
        result => result,
    }
}

/// 按与 `outbox_view_for_target` / `windows_outbox_view` 完全相同的规则重算某条 outbox 行的 `rowRevision`。
pub(crate) fn compute_current_outbox_row_revision_conn(
    conn: &Connection,
    action_id: &str,
    scoped: bool,
) -> rusqlite::Result<Option<String>> {
    use crate::services::opencode_native::types::{compute_outbox_row_revision, ActionState};
    let Some(action) = crate::database::dao::opencode_actions::get_action_conn(conn, action_id)?
    else {
        return Ok(None);
    };
    let command_json: Option<String> = conn
        .query_row(
            "SELECT command_json FROM opencode_outbox WHERE action_id=?1 AND session_id=?2",
            params![action_id, action.session_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let owner = if matches!(action.state, ActionState::Queued | ActionState::NotSent) {
        "tuvis"
    } else {
        "native"
    };
    let payload_digest = command_json.as_deref().unwrap_or(&action.payload_sha256);
    let mut target_route = format!(
        "{}:{}:{}:{}",
        action.service_id, action.runtime_pid, action.runtime_started_at_ms, action.directory
    );
    let scope = if scoped {
        let Some((scope, route_version)) = windows_action_scope(conn, action_id)? else {
            return Ok(None);
        };
        target_route.push(':');
        target_route.push_str(&route_version.map(|v| v.to_string()).unwrap_or_default());
        scope
    } else {
        format!("{}:{}", action.session_id, action.directory)
    };
    if owner == "tuvis" {
        let continuity = queue_continuity(conn, action_id)?;
        if continuity.interrupted {
            target_route.push_str(&format!(
                ":validity:{:?}:{:?}",
                continuity.saved, continuity.current
            ));
        }
        if scoped && continuity.manual_only {
            let watermark: i64 = conn.query_row(
                "SELECT coalesce(max(dispatch_seq_v1),0) FROM opencode_outbox
                 WHERE upstream_v1=(SELECT upstream_v1 FROM opencode_outbox WHERE action_id=?1)",
                [action_id],
                |row| row.get(0),
            )?;
            target_route.push_str(&format!(":manual_only:{watermark}"));
        }
    }
    Ok(Some(compute_outbox_row_revision(
        owner,
        &scope,
        action_id,
        &target_route,
        &format!("{:?}", action.state),
        payload_digest,
    )))
}

/// F4：插队认领事务内同时复核当前设备有效性及目标行的冻结修订证据。
/// - `require_device_valid = true` 时，设备被吊销或过期直接返回 `Ok(false)`；
/// - `expected_capability_revision` / `expected_object_revision` 为 `Some(rev)` 时，
///   目标队列行（`opencode_outbox.frozen_*`）必须非空且与 `rev` 逐字全等；
///   旧行缺失冻结证据时一律拒绝提升，不自动派发。
#[allow(
    clippy::too_many_arguments,
    reason = "授权、目标、事务锚点与冻结修订独立传入，避免在校验前丢失或混用。"
)]
#[cfg(test)]
pub(crate) fn claim_scoped_prioritized_checked_in_transaction(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    directory: &str,
    action_id: &str,
    epoch: &str,
    now_ms: i64,
    scoped: bool,
    expected_capability_revision: Option<&str>,
    expected_object_revision: Option<&str>,
    require_device_valid: bool,
) -> rusqlite::Result<bool> {
    claim_scoped_prioritized_with_row_revision_in_transaction(
        conn,
        device_id,
        session_id,
        directory,
        action_id,
        epoch,
        now_ms,
        scoped,
        expected_capability_revision,
        expected_object_revision,
        None,
        require_device_valid,
    )
}

/// G3：在插队/空闲立即发送认领事务内按与视图/API 完全相同的规则重算目标行 `rowRevision`
/// 并逐字比对，与 `capability_revision` 及（忙时）观察回合 `object_revision` 各自独立校验。
#[allow(
    clippy::too_many_arguments,
    reason = "授权、目标、事务锚点与三种独立修订分别传入，避免混用。"
)]
pub(crate) fn claim_scoped_prioritized_with_row_revision_in_transaction(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    directory: &str,
    action_id: &str,
    epoch: &str,
    now_ms: i64,
    scoped: bool,
    expected_capability_revision: Option<&str>,
    expected_object_revision: Option<&str>,
    expected_row_revision: Option<&str>,
    require_device_valid: bool,
) -> rusqlite::Result<bool> {
    use crate::services::opencode_native::types::codes::{
        OC_ATTACHMENT_REFUSED, OC_ROUTE_WINDOW_MISMATCH, OC_WINDOW_SCOPE_SHARED,
    };
    if require_device_valid
        && !crate::remote::pairing::device_valid_checked(conn, device_id, now_ms)?
    {
        log::warn!(
            "claim_scoped_prioritized rejected action_id={} reason=device_invalid",
            action_id
        );
        return Ok(false);
    }
    // F4：绝不因 `(expected_cap, expected_obj)` 同时为 `None` 而跳过冻结修订核验；
    // 缺少非空 `expected_capability_revision` 或目标行缺失冻结证据时一律 fail closed。
    let Some(expected_cap) = expected_capability_revision.filter(|s| !s.is_empty()) else {
        log::warn!(
            "claim_scoped_prioritized rejected action_id={} reason=missing_expected_cap",
            action_id
        );
        return Ok(false);
    };
    let Some(frozen) = get_frozen_evidence_conn(conn, action_id)? else {
        log::warn!(
            "claim_scoped_prioritized rejected action_id={} reason=missing_frozen_evidence",
            action_id
        );
        return Ok(false);
    };
    if !crate::services::opencode_native::types::same_revision(
        Some(expected_cap),
        frozen.capability_revision.as_deref(),
    ) {
        log::warn!(
            "claim_scoped_prioritized rejected action_id={} reason=cap_revision_mismatch",
            action_id
        );
        return Ok(false);
    }
    if let Some(expected_obj) = expected_object_revision {
        if expected_obj.is_empty()
            || !crate::services::opencode_native::types::same_revision(
                Some(expected_obj),
                frozen.object_revision.as_deref(),
            )
        {
            log::warn!(
                "claim_scoped_prioritized rejected action_id={} reason=object_revision_mismatch",
                action_id
            );
            return Ok(false);
        }
    }
    if expected_row_revision.is_none()
        && require_device_valid
        && queue_continuity(conn, action_id)?.interrupted
    {
        return Ok(false);
    }
    if let Some(expected_row) = expected_row_revision {
        let current_row = compute_current_outbox_row_revision_conn(conn, action_id, scoped)?;
        if expected_row.is_empty()
            || !crate::services::opencode_native::types::same_revision(
                Some(expected_row),
                current_row.as_deref(),
            )
        {
            log::warn!(
                "claim_scoped_prioritized rejected action_id={} reason=row_revision_mismatch",
                action_id
            );
            return Ok(false);
        }
    }
    // F4：逐窗队列（scoped == true）在认领事务内复核目标行的冻结 scope / route_version，
    // 并在 Windows 上重验 opencode_windows_window_routes 为 active 且 route_version 精确匹配。
    let verified_scope: Option<String> = if scoped {
        let Some((scope, Some(version))) = windows_action_scope(conn, action_id)? else {
            log::warn!(
                "claim_scoped_prioritized rejected action_id={} reason=missing_windows_scope",
                action_id
            );
            return Ok(false);
        };
        if frozen.scope.as_deref() != Some(scope.as_str()) || frozen.route_version != Some(version)
        {
            log::warn!(
                "claim_scoped_prioritized rejected action_id={} reason=frozen_scope_route_mismatch",
                action_id
            );
            return Ok(false);
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            let identity_json: Option<String> = conn
                .query_row(
                    "SELECT identity_json FROM opencode_windows_queue_scopes WHERE scope=?1",
                    [&scope],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(identity_json) = identity_json else {
                log::warn!(
                    "claim_scoped_prioritized rejected action_id={} reason=missing_scope_identity",
                    action_id
                );
                return Ok(false);
            };
            let Ok(identity) = serde_json::from_str::<WindowsQueueIdentity>(&identity_json) else {
                log::warn!(
                    "claim_scoped_prioritized rejected action_id={} reason=invalid_scope_identity",
                    action_id
                );
                return Ok(false);
            };
            if identity.current_route(conn)? != Some(Some(version)) {
                log::warn!(
                    "claim_scoped_prioritized rejected action_id={} reason=route_version_stale",
                    action_id
                );
                return Ok(false);
            }
        }
        Some(scope)
    } else {
        None
    };
    let pause_gate = if scoped {
        "AND EXISTS (SELECT 1 FROM opencode_windows_queue_actions x
            JOIN opencode_windows_queue_scopes t ON t.scope=x.scope WHERE x.action_id=?1 AND t.paused=0)"
    } else {
        "AND NOT EXISTS (SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id=?1)
         AND EXISTS (SELECT 1 FROM opencode_outbox_targets t WHERE t.session_id=?3 AND t.directory=?4 AND t.paused=0)"
    };
    // 永久阻断原因（换窗 CAS 拒绝 / 附件内容证据拒绝）不得被插队越过：null-safe
    // `IS NOT` 逐码排除（`NOT IN` 遇 NULL 会判成 NULL，不能用于此处）。
    // 用户显式 `PrioritizeOutbox` 会主动中断当前回合，且入口已由 `objectRevision`、
    // `outbox_row_revision` 与 `pending_write_guard` 锁定，因此这里只拦截「前序行已受理
    // 但尚无 `started_turn_id` 关联」的歧义窗口（以及活跃 claim 冲突）。
    // D25：同设备已显式放弃（`user_abandoned`）的 `acknowledged` / `unconfirmed`
    // 行不再永久阻断本设备后续「立即发送」；异设备或未放弃项仍严格拦截。
    let (prev_scope_join, prev_scope_filter) = if verified_scope.is_some() {
        (
            "JOIN opencode_windows_queue_actions x_prev \
             ON x_prev.action_id=o_prev.action_id AND x_prev.scope=?11",
            "",
        )
    } else {
        (
            "",
            "AND NOT EXISTS (SELECT 1 FROM opencode_windows_queue_actions x_prev WHERE x_prev.action_id=o_prev.action_id)",
        )
    };
    let promote_sql = format!(
        "UPDATE opencode_native_actions SET state='dispatching', dispatch_epoch=?5, updated_at=?6, reason_code=NULL \
         WHERE action_id=?1 AND device_id=?2 AND session_id=?3 AND directory=?4 AND state='queued' \
           AND reason_code IS NOT ?7 \
           AND reason_code IS NOT ?8 AND reason_code IS NOT '{OC_WINDOW_SCOPE_SHARED}' \
           AND NOT EXISTS (SELECT 1 FROM opencode_native_claims c WHERE c.action_id=?1) \
           AND NOT EXISTS (SELECT 1 FROM opencode_outbox o_prev \
                           JOIN opencode_native_actions a_prev \
                             ON a_prev.action_id=o_prev.action_id AND a_prev.session_id=o_prev.session_id \
                           {prev_scope_join} \
                           WHERE o_prev.session_id=?3 AND a_prev.directory=?4 \
                             AND o_prev.seq < (SELECT seq FROM opencode_outbox WHERE action_id=?1) \
                             AND a_prev.state IN ('acknowledged','unconfirmed','settled') \
                             AND o_prev.started_turn_id IS NULL \
                             AND a_prev.reason_code IS NOT ?9 \
                             {prev_scope_filter} \
                             AND (a_prev.state NOT IN ('acknowledged','unconfirmed') \
                                  OR a_prev.device_id<>?2 \
                                  OR a_prev.reason_code IS NOT ?10)) \
           AND EXISTS (SELECT 1 FROM opencode_outbox o WHERE o.action_id=?1 AND o.session_id=?3 \
                        AND o.command_json IS NOT NULL) \
           {pause_gate}"
    );
    let promoted = if let Some(ref scope) = verified_scope {
        conn.execute(
            &promote_sql,
            params![
                action_id,
                device_id,
                session_id,
                directory,
                epoch,
                now_ms,
                OC_ROUTE_WINDOW_MISMATCH,
                OC_ATTACHMENT_REFUSED,
                OUTBOX_RETRACTED,
                "user_abandoned",
                scope
            ],
        )?
    } else {
        conn.execute(
            &promote_sql,
            params![
                action_id,
                device_id,
                session_id,
                directory,
                epoch,
                now_ms,
                OC_ROUTE_WINDOW_MISMATCH,
                OC_ATTACHMENT_REFUSED,
                OUTBOX_RETRACTED,
                "user_abandoned"
            ],
        )?
    };
    if promoted == 1 {
        conn.execute(
            "UPDATE opencode_outbox SET command_json=NULL WHERE action_id=?1",
            [action_id],
        )?;
        if !scoped {
            conn.execute("UPDATE opencode_outbox_targets SET revision=revision+1 WHERE EXISTS (SELECT 1 FROM opencode_native_actions a WHERE a.action_id=?1 AND a.session_id=opencode_outbox_targets.session_id AND a.directory=opencode_outbox_targets.directory)", [action_id])?;
        }
    } else {
        log::warn!(
            "claim_scoped_prioritized rejected action_id={} reason=update_affected_zero scoped={}",
            action_id,
            scoped
        );
    }
    Ok(promoted == 1)
}

/// 未派发项的保留原因；不能把读取失败写成已经派发或不可逆终态。
///
/// I1（永久拒绝不可被后台覆盖）：带**永久拒绝原因**（换窗 CAS 拒绝 / 附件内容
/// 证据拒绝）的排队行是用户显式处理前的阻断态——本函数对这类行**零写入**（记因/
/// 清因/改因都不得落上）；清除的唯一合法路径是用户显式 rebind_outbox 的替换撤回
///（[`retract_in_transaction`]，不经过本函数）。
pub(crate) fn set_queued_reason_conn(
    conn: &Connection,
    action_id: &str,
    reason: Option<&str>,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    set_queued_reason_in_transaction(
        &tx,
        action_id,
        reason,
        chrono::Utc::now().timestamp_millis(),
    )?;
    tx.commit()
}

pub(crate) fn set_queued_reason_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    action_id: &str,
    reason: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<()> {
    use crate::services::opencode_native::types::codes::{
        OC_ATTACHMENT_REFUSED, OC_ROUTE_WINDOW_MISMATCH, OC_WINDOW_SCOPE_SHARED,
    };
    // 永久阻断原因（换窗 / 附件证据）不可被后台记因、清因或改因覆盖：只允许用户
    // 显式 rebind_outbox 的替换撤回清除（`retract_in_transaction`，不走本函数）。
    // `reason_code IS NOT ?` 是 null-safe 比较（NULL 行照常可写）。
    let changed = tx.execute(
        "UPDATE opencode_native_actions SET reason_code=?2,updated_at=?3
        WHERE action_id=?1 AND state='queued' AND reason_code IS NOT ?2 AND reason_code IS NOT ?4 AND reason_code IS NOT ?5 AND reason_code IS NOT ?6",
        params![action_id, reason, now_ms, OC_ROUTE_WINDOW_MISMATCH, OC_ATTACHMENT_REFUSED, OC_WINDOW_SCOPE_SHARED],
    )?;
    // 逐窗行已由状态/原因触发器推进所属 scope，不可再改旧目录队列修订。
    if changed != 0 && windows_action_scope(tx, action_id)?.is_none() {
        tx.execute("UPDATE opencode_outbox_targets SET revision=revision+1 WHERE EXISTS (
            SELECT 1 FROM opencode_native_actions a WHERE a.action_id=?1
            AND a.session_id=opencode_outbox_targets.session_id AND a.directory=opencode_outbox_targets.directory)", [action_id])?;
    }
    Ok(())
}

/// 旧无逐窗绑定队列项（B9 / B10）：供「旧版遗留待处理」可见区同源展示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LegacyUnscopedItem {
    pub action_id: String,
    pub state: crate::services::opencode_native::types::ActionState,
    pub operation: String,
    pub text_summary: String,
    pub attachment_count: u64,
    pub reason_code: Option<String>,
    pub paused: bool,
    pub is_owner: bool,
    pub owner_revoked: bool,
    pub live_dispatching: bool,
    pub can_withdraw_to_draft: bool,
    pub can_archive_revoked: bool,
}

/// 独立「撤回并取回草稿」的结果（B10：绝不放宽 `rebind_outbox`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LegacyWithdrawResult {
    pub action_id: String,
    pub state: crate::services::opencode_native::types::ActionState,
    pub reason_code: String,
    pub draft_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LegacyWithdrawOutcome {
    Withdrawn(LegacyWithdrawResult),
    NotFound,
    NotEligible,
}

fn legacy_command_draft_text(raw: Option<&str>) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(raw?).ok()?;
    let text = value
        .pointer("/send/text")
        .or_else(|| value.pointer("/command/operation/text"))
        .or_else(|| value.pointer("/operation/text"))?
        .as_str()?;
    Some(text.to_owned())
}

/// 列出缺失逐窗 `scope` 与 `windows_send_binding` 的全部非终态旧项（B9）。
#[allow(dead_code)]
pub(crate) fn list_legacy_unscoped_items_conn(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
) -> rusqlite::Result<Vec<LegacyUnscopedItem>> {
    list_legacy_unscoped_items_with_epoch_conn(
        conn,
        device_id,
        session_id,
        None,
        chrono::Utc::now().timestamp_millis(),
    )
}

/// 可指定时间戳与当前运行代次的 [`list_legacy_unscoped_items_conn`]（确定性单测 / 事务内同刻查询）。
#[cfg(test)]
pub(crate) fn list_legacy_unscoped_items_at_conn(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    now_ms: i64,
) -> rusqlite::Result<Vec<LegacyUnscopedItem>> {
    list_legacy_unscoped_items_with_epoch_conn(conn, device_id, session_id, None, now_ms)
}

pub(crate) fn list_legacy_unscoped_items_with_epoch_conn(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    live_epoch: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<Vec<LegacyUnscopedItem>> {
    use crate::services::opencode_native::types::ActionState;
    struct LegacyRow {
        action_id: String,
        row_device_id: String,
        state_str: String,
        operation: String,
        reason_code: Option<String>,
        text_summary: String,
        attachment_count: i64,
        command_json: Option<String>,
        target_paused: Option<i64>,
        owner_valid: bool,
        dispatch_epoch: Option<String>,
    }
    let mut stmt = conn.prepare(
        "SELECT a.action_id, a.device_id, a.state, a.operation, a.reason_code, \
                COALESCE(o.text_summary, ''), COALESCE(o.attachment_count, 0), \
                o.command_json, t.paused, \
                EXISTS ( \
                  SELECT 1 FROM remote_devices rd \
                  WHERE rd.id = a.device_id \
                    AND rd.revoked = 0 \
                    AND (?2 - rd.last_seen_at) <= ?3 \
                ) AS owner_valid, \
                a.dispatch_epoch \
         FROM opencode_native_actions a \
         LEFT JOIN opencode_outbox o \
           ON o.action_id = a.action_id AND o.session_id = a.session_id \
         LEFT JOIN opencode_outbox_targets t \
           ON t.session_id = a.session_id AND t.directory = a.directory \
         WHERE a.session_id = ?1 \
           AND a.windows_send_binding IS NULL \
           AND NOT EXISTS ( \
             SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id = a.action_id \
           ) \
           AND NOT ( \
             COALESCE(a.attribution_track, '') = 'physical_v2' \
             AND (a.windows_send_binding IS NOT NULL \
                  OR EXISTS (SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id = a.action_id)) \
           ) \
           AND ( \
             a.state IN ('queued', 'dispatching', 'acknowledged', 'unconfirmed') \
             OR (a.state = 'not_sent' AND a.reason_code IS NULL) \
           ) \
         ORDER BY o.seq IS NULL, o.seq, a.created_at, a.action_id",
    )?;
    let _ = device_id;
    let rows = stmt.query_map(
        params![session_id, now_ms, crate::remote::pairing::DEVICE_TTL_MS],
        |r| {
            Ok(LegacyRow {
                action_id: r.get(0)?,
                row_device_id: r.get(1)?,
                state_str: r.get(2)?,
                operation: r.get(3)?,
                reason_code: r.get(4)?,
                text_summary: r.get(5)?,
                attachment_count: r.get(6)?,
                command_json: r.get(7)?,
                target_paused: r.get(8)?,
                owner_valid: r.get(9)?,
                dispatch_epoch: r.get(10)?,
            })
        },
    )?;
    let mut items = Vec::new();
    for row in rows {
        let row = row?;
        let state = match row.state_str.as_str() {
            "not_sent" => ActionState::NotSent,
            "queued" => ActionState::Queued,
            "dispatching" => ActionState::Dispatching,
            "acknowledged" => ActionState::Acknowledged,
            "unconfirmed" => ActionState::Unconfirmed,
            _ => continue,
        };
        let is_owner = row.row_device_id == device_id;
        let owner_revoked = !row.owner_valid;
        let paused = if state == ActionState::Queued {
            row.target_paused.unwrap_or(1) != 0
        } else {
            false
        };
        let live_dispatching = state == ActionState::Dispatching
            && live_epoch.is_some_and(|ep| row.dispatch_epoch.as_deref() == Some(ep));
        let can_withdraw_to_draft = is_owner
            && state == ActionState::Queued
            && row.operation == "send"
            && row.command_json.is_some();
        let can_archive_revoked = owner_revoked
            && state != ActionState::Dispatching
            && row.operation != "prioritize_outbox";
        items.push(LegacyUnscopedItem {
            action_id: row.action_id,
            state,
            operation: row.operation,
            text_summary: if is_owner {
                row.text_summary
            } else {
                String::new()
            },
            attachment_count: if is_owner {
                row.attachment_count.max(0) as u64
            } else {
                0
            },
            reason_code: row.reason_code,
            paused,
            is_owner,
            owner_revoked,
            live_dispatching,
            can_withdraw_to_draft,
            can_archive_revoked,
        });
    }
    Ok(items)
}

/// 事务内执行独立「撤回并取回草稿」（B10）：
/// 仅限属主设备 + 同会话 + 旧无逐窗 `scope` / `windows_send_binding` +
/// `operation = 'send'` + `state = 'queued'` + 冻结载荷在案。
/// 绝不放宽 `rebind_outbox` 的任何校验。
pub(crate) fn withdraw_legacy_queued_to_draft_in_transaction(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    action_id: &str,
    now_ms: i64,
) -> rusqlite::Result<LegacyWithdrawOutcome> {
    use crate::services::opencode_native::types::ActionState;
    struct LegacyWithdrawCandidate {
        device_id: String,
        session_id: String,
        state: String,
        operation: String,
        binding: Option<String>,
        command_json: Option<String>,
        has_scope: bool,
    }
    let row = conn
        .query_row(
            "SELECT a.device_id, a.session_id, a.state, a.operation, a.windows_send_binding, \
                    o.command_json, \
                    EXISTS ( \
                      SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id = a.action_id \
                    ) AS has_scope \
             FROM opencode_native_actions a \
             LEFT JOIN opencode_outbox o \
               ON o.action_id = a.action_id AND o.session_id = a.session_id \
             WHERE a.action_id = ?1",
            [action_id],
            |r| {
                Ok(LegacyWithdrawCandidate {
                    device_id: r.get(0)?,
                    session_id: r.get(1)?,
                    state: r.get(2)?,
                    operation: r.get(3)?,
                    binding: r.get(4)?,
                    command_json: r.get(5)?,
                    has_scope: r.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(candidate) = row else {
        return Ok(LegacyWithdrawOutcome::NotFound);
    };
    if candidate.device_id != device_id || candidate.session_id != session_id {
        return Ok(LegacyWithdrawOutcome::NotFound);
    }
    if candidate.state != "queued"
        || candidate.operation != "send"
        || candidate.binding.is_some()
        || candidate.has_scope
    {
        return Ok(LegacyWithdrawOutcome::NotEligible);
    }
    let Some(draft_text) = legacy_command_draft_text(candidate.command_json.as_deref()) else {
        return Ok(LegacyWithdrawOutcome::NotEligible);
    };
    let changed = conn.execute(
        "UPDATE opencode_native_actions \
         SET state = 'not_sent', reason_code = ?4, updated_at = ?5 \
         WHERE action_id = ?1 AND device_id = ?2 AND session_id = ?3 \
           AND state = 'queued' AND operation = 'send' AND windows_send_binding IS NULL \
           AND NOT EXISTS ( \
             SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id = ?1 \
           ) \
           AND NOT ( \
             COALESCE(attribution_track, '') = 'physical_v2' \
             AND (windows_send_binding IS NOT NULL \
                  OR EXISTS (SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id = ?1)) \
           )",
        params![action_id, device_id, session_id, OUTBOX_RETRACTED, now_ms],
    )?;
    if changed != 1 {
        return Ok(LegacyWithdrawOutcome::NotEligible);
    }
    conn.execute(
        "UPDATE opencode_outbox SET command_json = NULL WHERE action_id = ?1",
        [action_id],
    )?;
    conn.execute(
        "UPDATE opencode_outbox_targets SET revision = revision + 1 WHERE EXISTS ( \
           SELECT 1 FROM opencode_native_actions a \
           WHERE a.action_id = ?1 \
             AND a.session_id = opencode_outbox_targets.session_id \
             AND a.directory = opencode_outbox_targets.directory \
         )",
        [action_id],
    )?;
    conn.execute(
        "DELETE FROM opencode_native_claims WHERE action_id = ?1",
        [action_id],
    )?;
    let device_name = crate::remote::pairing::device_name(conn, device_id);
    crate::database::dao::write_audit::record_conn_checked(
        conn,
        now_ms,
        device_id,
        &device_name,
        "opencode",
        session_id,
        "opencode_native",
        "withdraw_legacy",
        &format!("action_id={action_id}"),
        OUTBOX_RETRACTED,
    )?;
    Ok(LegacyWithdrawOutcome::Withdrawn(LegacyWithdrawResult {
        action_id: action_id.to_owned(),
        state: ActionState::NotSent,
        reason_code: OUTBOX_RETRACTED.to_owned(),
        draft_text,
    }))
}

#[cfg(test)]
pub(crate) fn withdraw_legacy_queued_to_draft_conn(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
    action_id: &str,
    now_ms: i64,
) -> rusqlite::Result<LegacyWithdrawOutcome> {
    let tx = conn.unchecked_transaction()?;
    let outcome = withdraw_legacy_queued_to_draft_in_transaction(
        &tx, device_id, session_id, action_id, now_ms,
    )?;
    if matches!(outcome, LegacyWithdrawOutcome::Withdrawn(_)) {
        tx.commit()?;
    }
    Ok(outcome)
}

#[cfg(test)]
#[path = "opencode_outbox_target_tests.rs"]
mod target_tests;

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    #[cfg(windows)]
    #[test]
    fn windows_post_write_anchors_require_matching_credential_scope_and_version() {
        use super::*;
        use crate::database::dao::opencode_windows_window_routes::{
            reserve_window_route, RouteCandidate, RouteKey,
        };
        use crate::services::opencode_native::types::{NativeTarget, RuntimeKey};
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        let identity = WindowsQueueIdentity {
            target: NativeTarget {
                runtime: RuntimeKey {
                    service_id: "service".into(),
                    pid: 10,
                    started_at_ms: 11,
                },
                session_id: "session".into(),
                directory: "C:\\test".into(),
            },
            window_pid: 12,
            window_started_at_ms: 13,
            window_boot: "boot".into(),
            window_creation: 14,
            service_creation: 15,
            service_address: "127.0.0.1:1234".parse().unwrap(),
            location: "location".into(),
            window_identity: Some("window".into()),
            project_id: Some("project".into()),
        };
        let key = RouteKey {
            session_id: "session".into(),
            window_identity: "window".into(),
            window_pid: 12,
            window_creation: 14,
            window_boot: "boot".into(),
        };
        let candidate = RouteCandidate {
            window_started_at_ms: 13,
            anchor_route_version: 1,
            service_id: "service".into(),
            runtime_pid: 10,
            runtime_started_at_ms: 11,
            service_creation: 15,
            directory: "C:\\test".into(),
            normalized_address: "127.0.0.1:1234".into(),
            location: "location".into(),
            project_id: Some("project".into()),
            route_state: "active".into(),
            expected_version: None,
            now: 1,
        };
        let tx = conn.unchecked_transaction().unwrap();
        assert!(reserve_window_route(&tx, &key, &candidate).unwrap());
        tx.commit().unwrap();
        let (scope, _) = identity.scope().unwrap();
        ensure_windows_scope_in_transaction(&conn, &identity).unwrap();
        conn.execute("INSERT INTO opencode_windows_queue_actions(action_id,scope,route_version) VALUES('action',?1,1)", [&scope]).unwrap();
        let current = || {
            windows_post_write_anchors_current(
                &conn, &identity, "device", "session", "token", "action", 1,
            )
            .unwrap()
        };
        assert!(!current(), "缺失凭据必须拒绝");
        register_windows_credential(&conn, "device", "token", &identity).unwrap();
        assert!(current(), "匹配 scope 和版本必须通过");
        conn.execute(
            "UPDATE opencode_windows_queue_credentials SET route_version=0",
            [],
        )
        .unwrap();
        assert!(!current(), "旧版本凭据必须拒绝");
        let mut other = identity.clone();
        other.window_identity = Some("other-window".into());
        let other_scope = ensure_windows_scope_in_transaction(&conn, &other).unwrap();
        conn.execute(
            "UPDATE opencode_windows_queue_credentials SET scope=?1, route_version=1",
            [&other_scope],
        )
        .unwrap();
        assert!(!current(), "异 scope 凭据必须拒绝");
    }

    // 旧库数据行：先按生产启动顺序 schema::init 建齐专属对象（仲裁/窗口队列等
    // 迁移前置表），再写入旧行。仅手写 CREATE 会让 migrate 的 OpenCode 专属域
    // 因前置表缺失判 Shape 降级、跳过 outbox 回填（目标数恒 0）。
    fn legacy_target_fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn.execute_batch(
            r#"
            INSERT INTO opencode_outbox_sessions VALUES ('s', 41, 0), ('only', 9, 0);
            INSERT INTO opencode_native_actions
                (action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,
                 directory,operation,payload_sha256,state,created_at,updated_at)
            VALUES ('a','d','s','svc',1,1,'/a','send','hash-a','queued',0,0),
                   ('b','d','s','svc',1,1,'/b','send','hash-b','queued',0,0),
                   ('c','d','s','svc',1,1,'/a','send','hash-c','queued',0,0);
            INSERT INTO opencode_outbox (seq, action_id, session_id, command_json, text_summary, attachment_count) VALUES
                (1,'a','s','payload-a','first',0), (2,'b','s','payload-b','second',1),
                (3,'c','s','payload-c','third',0), (4,'orphan','s','orphan','unknown',0);
        "#,
        )
        .unwrap();
        conn
    }

    #[test]
    fn legacy_outbox_migration_creates_paused_targets_per_action_directory() {
        let conn = legacy_target_fixture();
        crate::database::migration::migrate(&conn).unwrap();
        let mut stmt = conn.prepare("SELECT session_id,directory,revision,paused FROM opencode_outbox_targets ORDER BY directory").unwrap();
        let targets: Vec<(String, String, i64, bool)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(targets.len(), 2, "仅能从匹配的动作行推导目标");
        assert_eq!((&*targets[0].0, &*targets[0].1), ("s", "/a"));
        assert_eq!((&*targets[1].0, &*targets[1].1), ("s", "/b"));
        assert!(
            targets.iter().all(|t| t.2 > 41 && t.3),
            "新修订须大于旧值且默认暂停"
        );
        let mut stmt = conn
            .prepare("SELECT seq,action_id,command_json FROM opencode_outbox ORDER BY seq")
            .unwrap();
        let queue: Vec<(i64, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            queue,
            vec![
                (1, "a".into(), "payload-a".into()),
                (2, "b".into(), "payload-b".into()),
                (3, "c".into(), "payload-c".into()),
                (4, "orphan".into(), "orphan".into())
            ]
        );
    }

    #[test]
    fn legacy_outbox_migration_is_once_only_after_target_resume() {
        let conn = legacy_target_fixture();
        crate::database::migration::migrate(&conn).unwrap();
        assert_eq!(conn.execute("UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/a'", []).unwrap(), 1);
        let before: i64 = conn.query_row("SELECT revision FROM opencode_outbox_targets WHERE session_id='s' AND directory='/a'", [], |r| r.get(0)).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        let after: (i64, bool) = conn.query_row("SELECT revision,paused FROM opencode_outbox_targets WHERE session_id='s' AND directory='/a'", [], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(after, (before, false), "重复迁移不能重置已恢复的目标");
        let marker_count: i64 = conn
            .query_row(
                "SELECT count(*) FROM settings WHERE lower(key) LIKE '%outbox%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(marker_count > 0, "迁移须在 settings 中持久化版本标记");
    }

    #[test]
    fn legacy_outbox_migration_failure_rolls_back_targets_and_version_marker() {
        let conn = legacy_target_fixture();
        crate::database::schema::init(&conn).unwrap();
        conn.execute_batch("CREATE TRIGGER fail_target AFTER INSERT ON opencode_outbox_targets WHEN (SELECT count(*) FROM opencode_outbox_targets)=2 BEGIN SELECT RAISE(ABORT, 'injected target failure'); END;").unwrap();
        assert!(
            crate::database::migration::migrate(&conn).is_err(),
            "注入故障须传给调用方"
        );
        let targets: i64 = conn
            .query_row("SELECT count(*) FROM opencode_outbox_targets", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(targets, 0, "已写入的目标须回滚");
        let markers: i64 = conn
            .query_row(
                "SELECT count(*) FROM settings WHERE lower(key) LIKE '%outbox%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(markers, 0, "失败不能写入完成标记");
        let queue: i64 = conn
            .query_row(
                "SELECT count(*) FROM opencode_outbox WHERE command_json IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(queue, 4, "失败不能丢弃旧队列正文");
        assert!(
            !super::super::opencode_actions::claim_action_conn(&conn, "a", "epoch", 1).unwrap(),
            "迁移未就绪不能 claim"
        );
        conn.execute_batch("DROP TRIGGER fail_target").unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        let targets: i64 = conn
            .query_row("SELECT count(*) FROM opencode_outbox_targets", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(targets, 2, "故障解除后应可重试迁移");
    }

    #[test]
    fn legacy_outbox_cannot_claim_before_migration_is_ready() {
        let conn = legacy_target_fixture();
        crate::database::schema::init(&conn).unwrap();
        assert!(
            !super::super::opencode_actions::claim_action_conn(&conn, "a", "epoch", 1).unwrap(),
            "无迁移完成标记不能派发旧队列"
        );
        let row: (String, String) = conn.query_row("SELECT a.state,o.command_json FROM opencode_native_actions a JOIN opencode_outbox o USING(action_id) WHERE a.action_id='a'", [], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(row, ("queued".into(), "payload-a".into()));
    }

    #[test]
    fn opencode_outbox_schema_is_created_and_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::schema::init(&conn).unwrap();
        let count: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('opencode_outbox','opencode_outbox_sessions','opencode_outbox_targets')",
            [], |r| r.get(0)).unwrap();
        assert_eq!(count, 3, "队列、新旧暂停状态表必须持久化");
    }

    fn queued_fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        conn.execute("INSERT INTO opencode_native_actions (action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at) VALUES ('a','d','s','svc',1,1,'/project','send','hash','queued',0,0)", []).unwrap();
        conn.execute("INSERT INTO opencode_outbox_targets(session_id,directory,revision,paused) VALUES ('s','/project',0,1)", [])
            .unwrap();
        conn.execute("INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES ('a','s','secret payload','summary',0)", []).unwrap();
        conn
    }

    // 仅构造账本关系以测试修订隔离，不构造窗口身份或认证凭据。
    fn add_scoped_row(conn: &Connection, id: &str, state: &str, reason: Option<&str>) {
        conn.execute("INSERT OR IGNORE INTO opencode_windows_queue_scopes(scope,identity_json) VALUES ('scope-test','{}')", []).unwrap();
        conn.execute("INSERT INTO opencode_native_actions (action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,dispatch_epoch,created_at,updated_at) VALUES (?1,'d','s','svc',1,1,'/project','send','hash',?2,?3,'old',0,10)", rusqlite::params![id, state, reason]).unwrap();
        conn.execute(
            "INSERT INTO opencode_windows_queue_actions(action_id,scope) VALUES (?1,'scope-test')",
            [id],
        )
        .unwrap();
        conn.execute("INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES (?1,'s','payload','summary',0)", [id]).unwrap();
    }

    fn scope_revision(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT revision FROM opencode_windows_queue_scopes WHERE scope='scope-test'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn action_snapshot(
        conn: &Connection,
        id: &str,
    ) -> (String, Option<String>, Option<String>, i64, Option<String>) {
        conn.query_row("SELECT a.state,a.reason_code,a.dispatch_epoch,a.updated_at,o.command_json FROM opencode_native_actions a JOIN opencode_outbox o USING(action_id) WHERE a.action_id=?1", [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap()
    }

    #[test]
    fn scoped_settlement_advances_only_its_scope_revision() {
        use super::super::opencode_actions as actions;
        use crate::services::opencode_native::types::ActionState;
        let conn = queued_fixture();
        add_scoped_row(&conn, "scoped", "dispatching", None);
        let legacy = super::target_state_conn(&conn, "s", "/project").unwrap();
        let scope = scope_revision(&conn);
        assert!(matches!(
            actions::finish_action_conn(
                &conn,
                "scoped",
                ActionState::Acknowledged,
                Some("native"),
                None,
                20
            )
            .unwrap(),
            actions::FinishDao::Applied
        ));
        assert_eq!(
            super::target_state_conn(&conn, "s", "/project").unwrap(),
            legacy
        );
        assert_eq!(scope_revision(&conn), scope + 1);
    }

    #[test]
    fn restart_recovers_mixed_rows_into_their_own_revisions() {
        use super::super::opencode_actions as actions;
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_native_actions SET state='dispatching',dispatch_epoch='old' WHERE action_id='a'", []).unwrap();
        add_scoped_row(&conn, "scoped", "dispatching", None);
        let legacy = super::target_state_conn(&conn, "s", "/project").unwrap().0;
        let scope = scope_revision(&conn);
        assert_eq!(
            actions::recover_dispatching_conn(&conn, "new", 20).unwrap(),
            2
        );
        assert_eq!(
            super::target_state_conn(&conn, "s", "/project").unwrap().0,
            legacy + 1
        );
        assert_eq!(scope_revision(&conn), scope + 1);
        for id in ["a", "scoped"] {
            let row = action_snapshot(&conn, id);
            assert_eq!(
                (row.0.as_str(), row.1.as_deref()),
                ("unconfirmed", Some(actions::RESTART_REASON))
            );
        }
        assert_eq!(
            actions::recover_dispatching_conn(&conn, "new", 21).unwrap(),
            0
        );
        assert_eq!(
            super::target_state_conn(&conn, "s", "/project").unwrap().0,
            legacy + 1
        );
        assert_eq!(scope_revision(&conn), scope + 1);
    }

    #[test]
    fn scoped_restart_alone_does_not_advance_legacy_revision() {
        use super::super::opencode_actions as actions;
        let conn = queued_fixture();
        add_scoped_row(&conn, "scoped", "dispatching", None);
        let legacy = super::target_state_conn(&conn, "s", "/project").unwrap();
        let scope = scope_revision(&conn);
        assert_eq!(
            actions::recover_dispatching_conn(&conn, "new", 20).unwrap(),
            1
        );
        assert_eq!(
            super::target_state_conn(&conn, "s", "/project").unwrap(),
            legacy
        );
        assert_eq!(scope_revision(&conn), scope + 1);
    }

    #[test]
    fn repeated_queued_reason_preserves_timestamp_and_both_revisions() {
        let conn = queued_fixture();
        add_scoped_row(&conn, "scoped", "queued", None);
        for id in ["a", "scoped"] {
            let tx = conn.unchecked_transaction().unwrap();
            super::set_queued_reason_in_transaction(&tx, id, Some("retry"), 20).unwrap();
            tx.commit().unwrap();
            let row = action_snapshot(&conn, id);
            let legacy = super::target_state_conn(&conn, "s", "/project").unwrap();
            let scope = scope_revision(&conn);
            let tx = conn.unchecked_transaction().unwrap();
            super::set_queued_reason_in_transaction(&tx, id, Some("retry"), 30).unwrap();
            tx.commit().unwrap();
            assert_eq!(action_snapshot(&conn, id), row);
            assert_eq!(
                super::target_state_conn(&conn, "s", "/project").unwrap(),
                legacy
            );
            assert_eq!(scope_revision(&conn), scope);
        }
    }

    #[test]
    fn repeated_unconfirmed_settlement_preserves_timestamp_and_revisions() {
        use super::super::opencode_actions as actions;
        use crate::services::opencode_native::types::ActionState;
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_native_actions SET state='unconfirmed',reason_code='retry',updated_at=20 WHERE action_id='a'", []).unwrap();
        add_scoped_row(&conn, "scoped", "unconfirmed", Some("retry"));
        for id in ["a", "scoped"] {
            let row = action_snapshot(&conn, id);
            let legacy = super::target_state_conn(&conn, "s", "/project").unwrap();
            let scope = scope_revision(&conn);
            assert!(matches!(
                actions::finish_action_conn(
                    &conn,
                    id,
                    ActionState::Unconfirmed,
                    None,
                    Some("retry"),
                    30
                )
                .unwrap(),
                actions::FinishDao::Applied
            ));
            assert_eq!(action_snapshot(&conn, id), row);
            assert_eq!(
                super::target_state_conn(&conn, "s", "/project").unwrap(),
                legacy
            );
            assert_eq!(scope_revision(&conn), scope);
        }
    }

    #[test]
    fn prioritized_retry_claims_original_queued_row_once_and_clears_reason() {
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'", []).unwrap();
        conn.execute("INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at) SELECT 'later',device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,'queued','retry',0,0 FROM opencode_native_actions WHERE action_id='a'", []).unwrap();
        conn.execute("INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES ('later','s','later payload','summary',0)", []).unwrap();
        add_scoped_row(&conn, "scoped", "queued", Some("retry"));
        super::set_frozen_evidence_conn(
            &conn,
            "later",
            &super::OutboxFrozenEvidence {
                target_json: Some("{}".to_owned()),
                scope: None,
                route_version: Some(1),
                contract_sha256: Some("ctr-v1".to_owned()),
                object_revision: Some("obj-v1".to_owned()),
                capability_revision: Some("cap-v1".to_owned()),
            },
        )
        .unwrap();
        #[cfg(any(windows, target_os = "macos"))]
        {
            let identity = super::WindowsQueueIdentity {
                target: crate::services::opencode_native::types::NativeTarget {
                    runtime: crate::services::opencode_native::types::RuntimeKey {
                        service_id: "svc".to_owned(),
                        pid: 1,
                        started_at_ms: 1,
                    },
                    session_id: "s".to_owned(),
                    directory: std::path::PathBuf::from("/project"),
                },
                window_pid: 1,
                window_started_at_ms: 1,
                window_boot: "boot-1".to_owned(),
                window_creation: 1,
                service_creation: 1,
                service_address: std::net::SocketAddr::from(([127, 0, 0, 1], 4096)),
                location: "/project".to_owned(),
                window_identity: Some("win-1".to_owned()),
                project_id: Some("proj-1".to_owned()),
            };
            let identity_json = serde_json::to_string(&identity).unwrap();
            conn.execute(
                "UPDATE opencode_windows_queue_scopes SET identity_json=?1 WHERE scope='scope-test'",
                [identity_json],
            )
            .unwrap();
            crate::database::migration::ensure_windows_window_routes_shape(&conn).unwrap();
            conn.execute(
                "INSERT INTO opencode_windows_window_routes(session_id,window_identity,window_pid,window_creation,window_boot,window_started_at_ms,anchor_route_version,service_id,runtime_pid,runtime_started_at_ms,service_creation,directory,normalized_address,location,project_id,route_state,route_version,created_at,updated_at) \
                 VALUES ('s','win-1',1,1,'boot-1',1,1,'svc',1,1,1,'/project','127.0.0.1:4096','/project','proj-1','active',1,0,0)",
                [],
            )
            .unwrap();
        }
        conn.execute(
            "UPDATE opencode_windows_queue_actions SET route_version=1 WHERE action_id='scoped'",
            [],
        )
        .unwrap();
        super::set_frozen_evidence_conn(
            &conn,
            "scoped",
            &super::OutboxFrozenEvidence {
                target_json: Some("{}".to_owned()),
                scope: Some("scope-test".to_owned()),
                route_version: Some(1),
                contract_sha256: Some("ctr-v1".to_owned()),
                object_revision: Some("obj-v1".to_owned()),
                capability_revision: Some("cap-v1".to_owned()),
            },
        )
        .unwrap();
        for (id, scoped) in [("later", false), ("scoped", true)] {
            assert!(super::claim_scoped_prioritized_checked_in_transaction(
                &conn,
                "d",
                "s",
                "/project",
                id,
                "new",
                20,
                scoped,
                Some("cap-v1"),
                Some("obj-v1"),
                false,
            )
            .unwrap());
            let row = action_snapshot(&conn, id);
            assert_eq!(
                row,
                ("dispatching".into(), None, Some("new".into()), 20, None)
            );
            assert!(!super::claim_scoped_prioritized_checked_in_transaction(
                &conn,
                "d",
                "s",
                "/project",
                id,
                "other",
                30,
                scoped,
                Some("cap-v1"),
                Some("obj-v1"),
                false,
            )
            .unwrap());
            assert_eq!(action_snapshot(&conn, id), row);
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_window_write_scope_shared_queue_retains_draft_and_retracts_only_original_row() {
        use crate::services::opencode_native::types::codes::OC_WINDOW_SCOPE_SHARED;
        let mut conn = queued_fixture();
        add_scoped_row(&conn, "scoped", "queued", None);
        let legacy = action_snapshot(&conn, "a");
        let tx = conn.transaction().unwrap();
        super::set_queued_reason_in_transaction(&tx, "scoped", Some(OC_WINDOW_SCOPE_SHARED), 10)
            .unwrap();
        super::set_queued_reason_in_transaction(&tx, "scoped", None, 11).unwrap();
        let before = action_snapshot(&tx, "scoped");
        assert_eq!(
            super::frozen_json(&tx, "scoped").unwrap().as_deref(),
            Some("payload")
        );
        assert_eq!(
            tx.query_row(
                "SELECT reason_code FROM opencode_native_actions WHERE action_id='scoped'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            OC_WINDOW_SCOPE_SHARED
        );
        assert!(!super::claim_scoped_prioritized_in_transaction(
            &tx, "d", "s", "/project", "scoped", "new", 30, true
        )
        .unwrap());
        assert!(!super::retract_scoped_in_transaction(&tx, "other", "s", "scoped").unwrap());
        assert_eq!(action_snapshot(&tx, "scoped"), before);
        assert!(super::retract_scoped_in_transaction(&tx, "d", "s", "scoped").unwrap());
        assert_eq!(super::frozen_json(&tx, "scoped").unwrap(), None);
        assert_eq!(action_snapshot(&tx, "a"), legacy);
        tx.commit().unwrap();
    }

    #[test]
    fn prioritized_claim_rejects_permanent_window_mismatch_and_finalized_rows_unchanged() {
        use crate::services::opencode_native::types::codes::OC_ROUTE_WINDOW_MISMATCH;
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'", []).unwrap();
        add_scoped_row(&conn, "scoped", "queued", Some(OC_ROUTE_WINDOW_MISMATCH));
        for (id, scoped, state, reason) in [
            ("a", false, "queued", Some(OC_ROUTE_WINDOW_MISMATCH)),
            ("scoped", true, "queued", Some(OC_ROUTE_WINDOW_MISMATCH)),
            ("a", false, "settled", Some("retry")),
            ("scoped", true, "settled", Some("retry")),
            ("a", false, "not_sent", Some("retry")),
            ("scoped", true, "not_sent", Some("retry")),
        ] {
            conn.execute(
                "UPDATE opencode_native_actions SET state=?2,reason_code=?3 WHERE action_id=?1",
                rusqlite::params![id, state, reason],
            )
            .unwrap();
            let row = action_snapshot(&conn, id);
            let legacy = super::target_state_conn(&conn, "s", "/project").unwrap();
            let scope = scope_revision(&conn);
            assert!(!super::claim_scoped_prioritized_in_transaction(
                &conn, "d", "s", "/project", id, "new", 30, scoped
            )
            .unwrap());
            assert_eq!(action_snapshot(&conn, id), row);
            assert_eq!(
                super::target_state_conn(&conn, "s", "/project").unwrap(),
                legacy
            );
            assert_eq!(scope_revision(&conn), scope);
        }
    }

    #[test]
    fn opencode_outbox_pause_blocks_existing_action_claim() {
        let conn = queued_fixture();
        assert!(
            !super::super::opencode_actions::claim_action_conn(&conn, "a", "epoch", 1).unwrap(),
            "暂停必须在 claim 原子判断"
        );
    }

    #[test]
    fn opencode_outbox_claim_destroys_replay_payload() {
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'", [])
            .unwrap();
        assert!(super::super::opencode_actions::claim_action_conn(&conn, "a", "epoch", 1).unwrap());
        let payload: Option<String> = conn
            .query_row(
                "SELECT command_json FROM opencode_outbox WHERE action_id='a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(payload.is_none(), "claim 与载荷清除必须同事务");
        assert!(
            !super::super::opencode_actions::claim_action_conn(&conn, "a", "epoch", 2).unwrap()
        );
    }

    #[test]
    fn opencode_outbox_pause_revision_is_compare_and_swap() {
        let conn = queued_fixture();
        assert!(super::set_paused_target_in_transaction(&conn, "s", "/project", false, 0).unwrap());
        assert!(!super::set_paused_target_in_transaction(&conn, "s", "/project", true, 0).unwrap());
        assert_eq!(
            super::target_state_conn(&conn, "s", "/project").unwrap(),
            (1, false)
        );
    }

    #[test]
    fn opencode_outbox_retract_is_local_and_cannot_retract_claimed() {
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_native_actions SET state='queued'", [])
            .unwrap();
        assert!(!super::retract_conn(&conn, "other-device", "s", "a").unwrap());
        assert!(super::retract_conn(&conn, "d", "s", "a").unwrap());
        assert!(
            !super::super::opencode_actions::claim_action_conn(&conn, "a", "epoch", 1).unwrap()
        );
        let payload: Option<String> = conn
            .query_row("SELECT command_json FROM opencode_outbox", [], |r| r.get(0))
            .unwrap();
        assert!(payload.is_none());
        assert!(!super::retract_conn(&conn, "d", "s", "a").unwrap());
    }

    #[test]
    fn opencode_outbox_enqueue_preserves_fingerprint_and_fifo_identity() {
        use crate::services::opencode_native::{actions::payload_sha256, types::*};
        let conn = queued_fixture();
        conn.execute("DELETE FROM opencode_outbox", []).unwrap();
        conn.execute("UPDATE opencode_native_actions SET state='not_sent'", [])
            .unwrap();
        let command = NativeCommand {
            action_id: "a".into(),
            session_id: "s".into(),
            binding_token: "binding".into(),
            operation: NativeOperation::Send(SendPayload {
                text: "secret message".into(),
                attachment_paths: vec![],
                delivery: DeliveryKind::Queue,
                client_message_id: "msg_a".into(),
            }),
        };
        assert!(
            !super::enqueue_conn(&conn, &command).unwrap(),
            "载荷指纹不匹配不得入队"
        );
        conn.execute(
            "UPDATE opencode_native_actions SET payload_sha256=?1",
            [payload_sha256(&command)],
        )
        .unwrap();
        assert!(super::enqueue_conn(&conn, &command).unwrap());
        assert!(
            !super::enqueue_conn(&conn, &command).unwrap(),
            "重放不能覆盖队列行"
        );
        let state: String = conn
            .query_row("SELECT state FROM opencode_native_actions", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(state, "queued");
    }

    #[test]
    fn opencode_outbox_abandon_clears_payload_in_same_transaction() {
        use crate::services::opencode_native::types::ActionState;
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_native_actions SET state='queued'", [])
            .unwrap();
        let result = super::super::opencode_actions::finish_action_conn(
            &conn,
            "a",
            ActionState::NotSent,
            None,
            Some("binding_stale"),
            1,
        )
        .unwrap();
        assert!(matches!(
            result,
            super::super::opencode_actions::FinishDao::Applied
        ));
        let payload: Option<String> = conn
            .query_row("SELECT command_json FROM opencode_outbox", [], |r| r.get(0))
            .unwrap();
        assert!(payload.is_none(), "放弃后没有可重投正文");
    }
    #[test]
    fn opencode_outbox_claim_rollback_keeps_queued_payload() {
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'", [])
            .unwrap();
        conn.execute("UPDATE opencode_native_actions SET state='queued'", [])
            .unwrap();
        conn.execute_batch("CREATE TRIGGER fail_clear BEFORE UPDATE OF command_json ON opencode_outbox BEGIN SELECT RAISE(ABORT, 'disk failure'); END;").unwrap();
        assert!(super::super::opencode_actions::claim_action_conn(&conn, "a", "epoch", 1).is_err());
        let state: String = conn
            .query_row("SELECT state FROM opencode_native_actions", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(state, "queued");
    }

    #[test]
    fn opencode_outbox_restart_does_not_requeue_claimed() {
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'", [])
            .unwrap();
        conn.execute("UPDATE opencode_native_actions SET state='queued'", [])
            .unwrap();
        crate::database::schema::init(&conn).unwrap();
        assert_eq!(
            super::target_state_conn(&conn, "s", "/project").unwrap(),
            (0, false)
        );
        assert!(super::super::opencode_actions::claim_action_conn(&conn, "a", "old", 1).unwrap());
        super::super::opencode_actions::recover_dispatching_conn(&conn, "new", 2).unwrap();
        assert!(!super::super::opencode_actions::claim_action_conn(&conn, "a", "new", 3).unwrap());
        assert!(!super::retract_conn(&conn, "d", "s", "a").unwrap());
        let row = super::super::opencode_actions::get_action_conn(&conn, "a")
            .unwrap()
            .unwrap();
        assert_eq!(
            row.state,
            crate::services::opencode_native::types::ActionState::Unconfirmed
        );
    }

    #[test]
    fn opencode_outbox_pause_claim_race_has_single_owner() {
        use std::sync::{Arc, Barrier, Mutex};
        for _ in 0..20 {
            let conn = queued_fixture();
            conn.execute("UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'", [])
                .unwrap();
            conn.execute("UPDATE opencode_native_actions SET state='queued'", [])
                .unwrap();
            let shared = Arc::new(Mutex::new(conn));
            let barrier = Arc::new(Barrier::new(2));
            let peer = shared.clone();
            let ready = barrier.clone();
            let claim = std::thread::spawn(move || {
                ready.wait();
                super::super::opencode_actions::claim_action_conn(
                    &peer.lock().unwrap(),
                    "a",
                    "epoch",
                    1,
                )
                .unwrap()
            });
            barrier.wait();
            {
                let conn = shared.lock().unwrap();
                let revision = super::target_state_conn(&conn, "s", "/project").unwrap().0;
                assert!(super::set_paused_target_in_transaction(
                    &conn, "s", "/project", true, revision
                )
                .unwrap());
            }
            let claimed = claim.join().unwrap();
            let conn = shared.lock().unwrap();
            let (state,payload):(String,Option<String>)=conn.query_row("SELECT a.state,o.command_json FROM opencode_native_actions a JOIN opencode_outbox o USING(action_id)",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(state, if claimed { "dispatching" } else { "queued" });
            assert_eq!(payload.is_none(), claimed);
        }
    }

    #[test]
    fn opencode_outbox_fifo_waits_for_in_flight_owner() {
        use super::super::opencode_actions as actions;
        use crate::services::opencode_native::types::ActionState;
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'", [])
            .unwrap();
        conn.execute("UPDATE opencode_native_actions SET state='queued'", [])
            .unwrap();
        conn.execute("INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at) SELECT 'b',device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at FROM opencode_native_actions WHERE action_id='a'",[]).unwrap();
        conn.execute("INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES ('b','s','second','summary',0)",[]).unwrap();
        actions::recover_dispatching_conn(&conn, "restarted", 1).unwrap();
        assert_eq!(actions::unresolved_for_session_conn(&conn, "s").unwrap(), 2);
        assert!(!actions::claim_action_conn(&conn, "b", "restarted", 2).unwrap());
        assert!(actions::claim_action_conn(&conn, "a", "restarted", 2).unwrap());
        assert!(!actions::claim_action_conn(&conn, "b", "restarted", 2).unwrap());
        actions::finish_action_conn(
            &conn,
            "a",
            ActionState::Acknowledged,
            Some("native_a"),
            None,
            3,
        )
        .unwrap();
        assert!(actions::claim_action_conn(&conn, "b", "restarted", 4).unwrap());
        assert_eq!(
            actions::get_action_conn(&conn, "a").unwrap().unwrap().state,
            ActionState::Acknowledged
        );
    }

    #[test]
    fn opencode_outbox_migration_preserves_old_ledger_and_queue() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn.execute("INSERT INTO opencode_native_actions (action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at) VALUES ('a','d','s','svc',1,1,'/project','send','hash','queued',0,0)", []).unwrap();
        conn.execute("INSERT INTO opencode_outbox_sessions VALUES ('s',0,1)", [])
            .unwrap();
        conn.execute("INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES ('a','s','secret payload','summary',0)", []).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        assert_eq!(super::session_state_conn(&conn, "s").unwrap(), (0, true));
        assert_eq!(
            super::target_state_conn(&conn, "s", "/project").unwrap(),
            (1, true)
        );
        assert_eq!(
            super::super::opencode_actions::get_action_conn(&conn, "a")
                .unwrap()
                .unwrap()
                .payload_sha256,
            "hash"
        );
        let payload: String = conn
            .query_row("SELECT command_json FROM opencode_outbox", [], |r| r.get(0))
            .unwrap();
        assert_eq!(payload, "secret payload");
    }

    #[test]
    fn opencode_outbox_revision_tracks_native_settlement_and_restart() {
        use super::super::opencode_actions as actions;
        use crate::services::opencode_native::types::ActionState;
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'", [])
            .unwrap();
        actions::claim_action_conn(&conn, "a", "old", 1).unwrap();
        let revision = super::target_state_conn(&conn, "s", "/project").unwrap().0;
        actions::finish_action_conn(
            &conn,
            "a",
            ActionState::Acknowledged,
            Some("native"),
            None,
            2,
        )
        .unwrap();
        assert!(super::target_state_conn(&conn, "s", "/project").unwrap().0 > revision);
    }

    #[test]
    fn opencode_outbox_recovery_advances_snapshot_revision() {
        let conn = queued_fixture();
        conn.execute("UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'", [])
            .unwrap();
        super::super::opencode_actions::claim_action_conn(&conn, "a", "old", 1).unwrap();
        let before = super::target_state_conn(&conn, "s", "/project").unwrap().0;
        super::super::opencode_actions::recover_dispatching_conn(&conn, "new", 2).unwrap();
        assert!(super::target_state_conn(&conn, "s", "/project").unwrap().0 > before);
    }

    #[test]
    fn opencode_outbox_upgrade_from_pre_outbox_schema_preserves_action() {
        let conn = queued_fixture();
        conn.execute_batch("DROP TABLE opencode_outbox; DROP TABLE opencode_outbox_sessions; DROP TABLE opencode_outbox_targets; DELETE FROM settings WHERE key='opencode.outbox_target_schema_version';")
            .unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        assert_eq!(
            super::target_state_conn(&conn, "s", "/project").unwrap(),
            (0, false)
        );
        assert_eq!(
            super::super::opencode_actions::get_action_conn(&conn, "a")
                .unwrap()
                .unwrap()
                .payload_sha256,
            "hash"
        );
    }

    /// I1（换窗拒绝不可被后台覆盖）：带换窗拒绝原因的排队行是用户显式处理前的
    /// 阻断态——后台记因/清因/改因都不得落在此类行上；清除唯一合法路径是用户
    /// 显式 rebind_outbox 的替换撤回（retract_in_transaction，不走本函数）。
    #[test]
    fn queued_window_rejection_reason_cannot_be_cleared_or_overwritten() {
        let conn = queued_fixture();
        const WINDOW: &str =
            crate::services::opencode_native::types::codes::OC_ROUTE_WINDOW_MISMATCH;
        super::set_queued_reason_conn(&conn, "a", Some(WINDOW)).unwrap();
        // 后台清因（None）：不得落在换窗拒绝行上。
        super::set_queued_reason_conn(&conn, "a", None).unwrap();
        // 后台改因（其他码）：同样不得覆盖。
        super::set_queued_reason_conn(&conn, "a", Some("OC_TRYAGAIN")).unwrap();
        let reason: String = conn
            .query_row(
                "SELECT reason_code FROM opencode_native_actions WHERE action_id='a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reason, WINDOW, "换窗拒绝原因不可被后台清除或覆盖");
        // 干净行不受影响：瞬时原因仍可正常记录（既有重试语义保留）。
        conn.execute(
            "UPDATE opencode_native_actions SET state='queued', reason_code=NULL WHERE action_id='a'",
            [],
        )
        .unwrap();
        super::set_queued_reason_conn(&conn, "a", Some("OC_TRYAGAIN")).unwrap();
        let reason: String = conn
            .query_row(
                "SELECT reason_code FROM opencode_native_actions WHERE action_id='a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reason, "OC_TRYAGAIN", "干净行的瞬时原因照常记录");
    }

    #[test]
    fn turn_evidence_roundtrip_and_missing_maps_to_unknown() {
        use crate::services::opencode_native::outbox::PreviousTurn;
        let conn = queued_fixture();
        // 旧行缺三列证据时，读取必须为全 None 且上一回合状态为 Unknown（绝不当成 NoPreviousProven）。
        let empty = super::get_turn_evidence_conn(&conn, "a").unwrap().unwrap();
        assert_eq!(empty, super::OutboxTurnEvidence::default());
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "a", None).unwrap(),
            PreviousTurn::Unknown
        );
        // 显式写入证据后可回读；previous/started 仅填空不覆盖。
        super::set_turn_evidence_conn(
            &conn,
            "a",
            &super::OutboxTurnEvidence {
                previous_turn_id: Some("turn-0".into()),
                started_turn_id: Some("turn-1".into()),
                turn_terminal_evidence: Some("natural_end".into()),
            },
        )
        .unwrap();
        super::set_turn_evidence_conn(
            &conn,
            "a",
            &super::OutboxTurnEvidence {
                previous_turn_id: Some("turn-override".into()),
                started_turn_id: Some("turn-override".into()),
                turn_terminal_evidence: Some("interrupted".into()),
            },
        )
        .unwrap();
        let saved = super::get_turn_evidence_conn(&conn, "a").unwrap().unwrap();
        assert_eq!(saved.previous_turn_id.as_deref(), Some("turn-0"));
        assert_eq!(saved.started_turn_id.as_deref(), Some("turn-1"));
        assert_eq!(saved.turn_terminal_evidence.as_deref(), Some("interrupted"));
    }

    #[test]
    fn previous_row_accepted_without_started_turn_blocks_next_row_and_prioritize() {
        use crate::services::opencode_native::outbox::PreviousTurn;
        let conn = queued_fixture();
        conn.execute(
            "UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE opencode_native_actions SET state='acknowledged' WHERE action_id='a'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at) \
             SELECT 'b',device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,'queued',NULL,1,1 FROM opencode_native_actions WHERE action_id='a'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES ('b','s','payload-b','summary',0)",
            [],
        )
        .unwrap();
        // 前序行已受理但未关联 started_turn_id：不可自动派发，不可插队认领。
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", None).unwrap(),
            PreviousTurn::Unknown
        );
        assert!(!super::claim_scoped_prioritized_in_transaction(
            &conn, "d", "s", "/project", "b", "ep", 20, false
        )
        .unwrap());
        // 前序行若滞留 `no_previous_proven`，不得被当作可续派终态，必须映射为 Unknown。
        super::set_turn_evidence_conn(
            &conn,
            "a",
            &super::OutboxTurnEvidence {
                previous_turn_id: None,
                started_turn_id: Some("turn-a".into()),
                turn_terminal_evidence: Some("no_previous_proven".into()),
            },
        )
        .unwrap();
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", None).unwrap(),
            PreviousTurn::Unknown
        );
        // 补上 started_turn_id 但中断：仍不可自动派发。
        super::set_turn_evidence_conn(
            &conn,
            "a",
            &super::OutboxTurnEvidence {
                previous_turn_id: None,
                started_turn_id: Some("turn-a".into()),
                turn_terminal_evidence: Some("interrupted".into()),
            },
        )
        .unwrap();
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", None).unwrap(),
            PreviousTurn::Interrupted
        );
        // 只有明确 natural_end 才返回 NaturalEnd 允许续派。
        super::set_turn_evidence_conn(
            &conn,
            "a",
            &super::OutboxTurnEvidence {
                previous_turn_id: None,
                started_turn_id: None,
                turn_terminal_evidence: Some("natural_end".into()),
            },
        )
        .unwrap();
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", None).unwrap(),
            PreviousTurn::NaturalEnd
        );
    }

    #[test]
    fn turn_evidence_migration_is_idempotent_and_preserves_pause_revision() {
        let conn = queued_fixture();
        conn.execute(
            "UPDATE opencode_outbox_targets SET paused=1, revision=7 WHERE session_id='s' AND directory='/project'",
            [],
        )
        .unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        assert_eq!(
            super::target_state_conn(&conn, "s", "/project").unwrap(),
            (7, true)
        );
    }

    #[test]
    fn rework_claim_scoped_prioritized_rejects_revision_and_missing_legacy_evidence() {
        let conn = queued_fixture();
        conn.execute(
            "UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'",
            [],
        )
        .unwrap();
        // 插入冻结证据为 cap-v1 / obj-v1
        super::set_frozen_evidence_conn(
            &conn,
            "a",
            &super::OutboxFrozenEvidence {
                target_json: Some("{}".to_owned()),
                scope: None,
                route_version: Some(1),
                contract_sha256: Some("ctr-v1".to_owned()),
                object_revision: Some("obj-v1".to_owned()),
                capability_revision: Some("cap-v1".to_owned()),
            },
        )
        .unwrap();
        // 修订不符 -> 拒绝提升，状态保持 queued
        let tx = conn.unchecked_transaction().unwrap();
        assert!(!super::claim_scoped_prioritized_checked_in_transaction(
            &tx,
            "d",
            "s",
            "/project",
            "a",
            "ep-1",
            1000,
            false,
            Some("cap-v2"),
            Some("obj-v1"),
            false,
        )
        .unwrap());
        tx.commit().unwrap();
        let state: String = conn
            .query_row(
                "SELECT state FROM opencode_native_actions WHERE action_id='a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "queued");

        // 修订完全匹配 -> 提升成功
        let tx = conn.unchecked_transaction().unwrap();
        assert!(super::claim_scoped_prioritized_checked_in_transaction(
            &tx,
            "d",
            "s",
            "/project",
            "a",
            "ep-1",
            1000,
            false,
            Some("cap-v1"),
            Some("obj-v1"),
            false,
        )
        .unwrap());
        tx.commit().unwrap();
        let state: String = conn
            .query_row(
                "SELECT state FROM opencode_native_actions WHERE action_id='a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "dispatching");
    }

    #[test]
    fn rework_claim_scoped_prioritized_rejects_legacy_null_revision() {
        let conn = queued_fixture();
        conn.execute(
            "UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'",
            [],
        )
        .unwrap();
        // (Some, None) against legacy NULL row -> rejected
        let tx = conn.unchecked_transaction().unwrap();
        assert!(!super::claim_scoped_prioritized_checked_in_transaction(
            &tx,
            "d",
            "s",
            "/project",
            "a",
            "ep-1",
            1000,
            false,
            Some("cap-v1"),
            None,
            false,
        )
        .unwrap());
        tx.commit().unwrap();
        let state: String = conn
            .query_row(
                "SELECT state FROM opencode_native_actions WHERE action_id='a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "queued");

        // (None, None) against legacy NULL row -> MUST fail closed (not skip revision check!)
        let tx = conn.unchecked_transaction().unwrap();
        assert!(!super::claim_scoped_prioritized_checked_in_transaction(
            &tx, "d", "s", "/project", "a", "ep-1", 1000, false, None, None, false,
        )
        .unwrap());
        tx.commit().unwrap();
        let state: String = conn
            .query_row(
                "SELECT state FROM opencode_native_actions WHERE action_id='a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "queued");
    }

    #[test]
    fn rework_claim_scoped_prioritized_rejects_revoked_and_expired_device() {
        let conn = queued_fixture();
        conn.execute(
            "UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'",
            [],
        )
        .unwrap();
        super::set_frozen_evidence_conn(
            &conn,
            "a",
            &super::OutboxFrozenEvidence {
                target_json: Some("{}".to_owned()),
                scope: None,
                route_version: Some(1),
                contract_sha256: Some("ctr-v1".to_owned()),
                object_revision: Some("obj-v1".to_owned()),
                capability_revision: Some("cap-v1".to_owned()),
            },
        )
        .unwrap();

        // 本例单独核验设备有效性，提供与当前设备一致的逐行冻结代次。
        conn.execute(
            "UPDATE opencode_outbox SET device_gap_v1=0 WHERE action_id='a'",
            [],
        )
        .unwrap();
        // Insert expired device 'd'
        let expired_seen = 1_000_i64 - crate::remote::pairing::DEVICE_TTL_MS - 1;
        let now = 1_000_i64;
        conn.execute(
            "INSERT INTO remote_devices(id, name, ua, origin_ip, fingerprint, via, first_paired_at, last_seen_at, revoked) \
             VALUES ('d', 'test', '', '', '', '', 0, ?1, 0)",
            [expired_seen],
        )
        .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        assert!(!super::claim_scoped_prioritized_checked_in_transaction(
            &tx,
            "d",
            "s",
            "/project",
            "a",
            "ep-1",
            now,
            false,
            Some("cap-v1"),
            Some("obj-v1"),
            true,
        )
        .unwrap());
        tx.commit().unwrap();

        // Make device unexpired but revoked
        conn.execute(
            "UPDATE remote_devices SET last_seen_at=?1, revoked=1 WHERE id='d'",
            [now],
        )
        .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        assert!(!super::claim_scoped_prioritized_checked_in_transaction(
            &tx,
            "d",
            "s",
            "/project",
            "a",
            "ep-1",
            now,
            false,
            Some("cap-v1"),
            Some("obj-v1"),
            true,
        )
        .unwrap());
        tx.commit().unwrap();

        // Unrevoke device -> claim succeeds
        conn.execute("UPDATE remote_devices SET revoked=0 WHERE id='d'", [])
            .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        assert!(super::claim_scoped_prioritized_checked_in_transaction(
            &tx,
            "d",
            "s",
            "/project",
            "a",
            "ep-1",
            now,
            false,
            Some("cap-v1"),
            Some("obj-v1"),
            true,
        )
        .unwrap());
        tx.commit().unwrap();
    }

    #[test]
    fn rework_enqueue_first_row_does_not_assume_no_previous_proven() {
        use crate::services::opencode_native::outbox::PreviousTurn;
        use crate::services::opencode_native::types::{
            DeliveryKind, NativeCommand, NativeOperation, SendPayload,
        };
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES ('opencode.outbox_target_schema_version','1')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at) \
             VALUES (?1,'d','s','svc',1,1,'/project','send',?2,'not_sent',NULL,0,0)",
            rusqlite::params!["a", crate::services::opencode_native::actions::payload_sha256(&NativeCommand {
                action_id: "a".into(),
                session_id: "s".into(),
                binding_token: "b".into(),
                operation: NativeOperation::Send(SendPayload {
                    text: "hello".into(),
                    client_message_id: "msg_a".into(),
                    attachment_paths: vec![],
                    delivery: DeliveryKind::Queue,
                }),
            })],
        )
        .unwrap();
        let command = NativeCommand {
            action_id: "a".into(),
            session_id: "s".into(),
            binding_token: "b".into(),
            operation: NativeOperation::Send(SendPayload {
                text: "hello".into(),
                client_message_id: "msg_a".into(),
                attachment_paths: vec![],
                delivery: DeliveryKind::Queue,
            }),
        };
        let send = SendPayload {
            text: "hello".into(),
            client_message_id: "msg_a".into(),
            attachment_paths: vec![],
            delivery: DeliveryKind::Queue,
        };
        let tx = conn.unchecked_transaction().unwrap();
        let enqueued = super::enqueue_scoped_frozen_in_transaction(
            &tx,
            &command,
            &[],
            &send,
            None,
            None,
            false,
            Some("sha256-openapi-contract"),
        )
        .unwrap();
        assert!(enqueued);
        tx.commit().unwrap();
        let frozen = super::get_frozen_evidence_conn(&conn, "a")
            .unwrap()
            .unwrap();
        assert_eq!(
            frozen.contract_sha256.as_deref(),
            Some("sha256-openapi-contract"),
            "入队时必须持久化已核验的规范化契约摘要"
        );
        let evidence = super::get_turn_evidence_conn(&conn, "a").unwrap().unwrap();
        assert_eq!(
            evidence.turn_terminal_evidence, None,
            "无历史队列行本身不能证明会话无在途原回合"
        );
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "a", None).unwrap(),
            PreviousTurn::Unknown
        );
    }

    #[test]
    fn rework_confirmed_without_natural_end_blocks_successor_and_releases_only_after_natural_end() {
        use crate::services::opencode_native::outbox::PreviousTurn;
        let conn = queued_fixture();
        conn.execute(
            "UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE opencode_native_actions SET state='confirmed' WHERE action_id='a'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at) \
             SELECT 'b',device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,'queued',NULL,1,1 FROM opencode_native_actions WHERE action_id='a'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES ('b','s','payload-b','summary',0)",
            [],
        )
        .unwrap();
        // confirmed 只证明消息送达，未关联 started_turn_id 时绝不放行 b。
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", None).unwrap(),
            PreviousTurn::Unknown
        );
        // 关联 started_turn_id 但尚无终态：仍阻断 b。
        super::set_turn_evidence_conn(
            &conn,
            "a",
            &super::OutboxTurnEvidence {
                previous_turn_id: None,
                started_turn_id: Some("msg_a".into()),
                turn_terminal_evidence: Some("active".into()),
            },
        )
        .unwrap();
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", None).unwrap(),
            PreviousTurn::Active
        );
        // 只有明确 natural_end 才允许释放 b。
        super::set_turn_evidence_conn(
            &conn,
            "a",
            &super::OutboxTurnEvidence {
                previous_turn_id: None,
                started_turn_id: None,
                turn_terminal_evidence: Some("natural_end".into()),
            },
        )
        .unwrap();
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", None).unwrap(),
            PreviousTurn::NaturalEnd
        );
    }

    #[test]
    fn rework_bind_started_turn_preserves_interrupted_and_rejects_mismatch() {
        let conn = queued_fixture();
        // 先将 turn_terminal_evidence 置为 interrupted（此时 started_turn_id 仍为 NULL）。
        super::set_turn_evidence_conn(
            &conn,
            "a",
            &super::OutboxTurnEvidence {
                previous_turn_id: None,
                started_turn_id: None,
                turn_terminal_evidence: Some("interrupted".into()),
            },
        )
        .unwrap();
        // 绑定 started_turn_id 时传入 natural_end / active / None 都绝不得覆盖已有的 interrupted。
        let updated = super::bind_started_turn_for_row_conn(
            &conn,
            "a",
            "s",
            "/project",
            "svc",
            1,
            1,
            "turn-1",
            Some("natural_end"),
        )
        .unwrap();
        assert_eq!(updated, 1);
        let evidence = super::get_turn_evidence_conn(&conn, "a").unwrap().unwrap();
        assert_eq!(evidence.started_turn_id.as_deref(), Some("turn-1"));
        assert_eq!(
            evidence.turn_terminal_evidence.as_deref(),
            Some("interrupted"),
            "started_turn_id 为空时绑定也不得覆盖已有的 interrupted"
        );
        // 传入不同的 started_turn_id 必须拒绝更新（返回 0 行）。
        let mismatched = super::bind_started_turn_for_row_conn(
            &conn,
            "a",
            "s",
            "/project",
            "svc",
            1,
            1,
            "turn-2",
            Some("natural_end"),
        )
        .unwrap();
        assert_eq!(
            mismatched, 0,
            "started_turn_id 已绑定为 turn-1 时必须拒绝 turn-2"
        );
        let after = super::get_turn_evidence_conn(&conn, "a").unwrap().unwrap();
        assert_eq!(after.started_turn_id.as_deref(), Some("turn-1"));
        assert_eq!(after.turn_terminal_evidence.as_deref(), Some("interrupted"));
    }

    #[test]
    fn r1_prior_natural_end_row_never_overrides_current_rows_own_previous_turn() {
        use crate::services::opencode_native::outbox::PreviousTurn;
        let conn = queued_fixture();
        // 行 a（历史消息甲）已完成且 natural_end。
        conn.execute(
            "UPDATE opencode_native_actions SET state='confirmed' WHERE action_id='a'",
            [],
        )
        .unwrap();
        super::set_turn_evidence_conn(
            &conn,
            "a",
            &super::OutboxTurnEvidence {
                previous_turn_id: None,
                started_turn_id: Some("turn-a".into()),
                turn_terminal_evidence: Some("natural_end".into()),
            },
        )
        .unwrap();
        // 行 c（暂停期间入队，等待桌面新启动的独立回合 busy:2000）。
        conn.execute(
            "INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at) \
             SELECT 'c',device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,'queued',NULL,2,2 FROM opencode_native_actions WHERE action_id='a'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES ('c','s','payload-c','summary-c',0)",
            [],
        )
        .unwrap();
        // 情形 1：own_terminal = active（回合乙仍在进行）→ 必须是 Active。
        super::set_turn_evidence_conn(
            &conn,
            "c",
            &super::OutboxTurnEvidence {
                previous_turn_id: Some("busy:2000".into()),
                started_turn_id: None,
                turn_terminal_evidence: Some("active".into()),
            },
        )
        .unwrap();
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "c", None).unwrap(),
            PreviousTurn::Active
        );
        // 情形 2：own_terminal = interrupted（回合乙被打断）→ 必须是 Interrupted。
        super::record_previous_turn_terminal_for_queued_row_conn(
            &conn,
            "c",
            "s",
            "/project",
            "svc",
            1,
            1,
            "busy:2000",
            "interrupted",
        )
        .unwrap();
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "c", None).unwrap(),
            PreviousTurn::Interrupted
        );
        // 情形 3：若另有行 d 等待 busy:3000 且 own_terminal 为 NULL → 必须是 Unknown（不借用 a 的 natural_end）。
        conn.execute(
            "INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at) \
             SELECT 'd',device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,'queued',NULL,3,3 FROM opencode_native_actions WHERE action_id='a'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES ('d','s','payload-d','summary-d',0)",
            [],
        )
        .unwrap();
        super::set_turn_evidence_conn(
            &conn,
            "d",
            &super::OutboxTurnEvidence {
                previous_turn_id: Some("busy:3000".into()),
                started_turn_id: None,
                turn_terminal_evidence: None,
            },
        )
        .unwrap();
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "d", None).unwrap(),
            PreviousTurn::Active,
            "前面还有 queued 行 c，应优先受 c 阻塞"
        );
        conn.execute(
            "UPDATE opencode_native_actions SET state='not_sent', reason_code='outbox_retracted' WHERE action_id='c'",
            [],
        )
        .unwrap();
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "d", None).unwrap(),
            PreviousTurn::Unknown,
            "撤回 c 后，d 等待的 busy:3000 无终态证据时必须保持 Unknown，不得借用历史 a 的 natural_end"
        );
        // 情形 4：own_terminal 明确记录为 natural_end → 允许返回 NaturalEnd。
        super::record_previous_turn_terminal_for_queued_row_conn(
            &conn,
            "d",
            "s",
            "/project",
            "svc",
            1,
            1,
            "busy:3000",
            "natural_end",
        )
        .unwrap();
        assert_eq!(
            super::previous_turn_state_in_transaction(&conn, "s", "/project", "d", None).unwrap(),
            PreviousTurn::NaturalEnd
        );
    }

    #[test]
    fn claim_scoped_prioritized_exempts_same_device_user_abandoned_only() {
        let conn = queued_fixture();
        conn.execute(
            "UPDATE opencode_outbox_targets SET paused=0 WHERE session_id='s' AND directory='/project'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_native_actions (action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at) \
             VALUES ('b','d','s','svc',1,1,'/project','send','hash-b','queued',2,2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES ('b','s','payload-b','summary-b',0)",
            [],
        )
        .unwrap();
        super::set_frozen_evidence_conn(
            &conn,
            "b",
            &super::OutboxFrozenEvidence {
                capability_revision: Some("cap-1".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let try_claim = |conn: &Connection, epoch: &str| {
            super::claim_scoped_prioritized_with_row_revision_in_transaction(
                conn,
                "d",
                "s",
                "/project",
                "b",
                epoch,
                100,
                false,
                Some("cap-1"),
                None,
                None,
                false,
            )
            .unwrap()
        };
        let reset_b = |conn: &Connection| {
            conn.execute(
                "UPDATE opencode_native_actions SET state='queued', dispatch_epoch=NULL, reason_code=NULL WHERE action_id='b'",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE opencode_outbox SET command_json='payload-b' WHERE action_id='b'",
                [],
            )
            .unwrap();
        };

        // 1. 同设备未放弃的 acknowledged 阻断
        conn.execute(
            "UPDATE opencode_native_actions SET state='acknowledged', device_id='d', reason_code=NULL WHERE action_id='a'",
            [],
        )
        .unwrap();
        assert!(
            !try_claim(&conn, "ep1"),
            "non-abandoned acknowledged must still block"
        );

        // 2. 同设备 user_abandoned 的 acknowledged 豁免
        conn.execute(
            "UPDATE opencode_native_actions SET state='acknowledged', device_id='d', reason_code='user_abandoned' WHERE action_id='a'",
            [],
        )
        .unwrap();
        assert!(
            try_claim(&conn, "ep2"),
            "same-device user_abandoned acknowledged must allow prioritize"
        );

        // 3. 同设备 user_abandoned 的 unconfirmed 豁免
        reset_b(&conn);
        conn.execute(
            "UPDATE opencode_native_actions SET state='unconfirmed', device_id='d', reason_code='user_abandoned' WHERE action_id='a'",
            [],
        )
        .unwrap();
        assert!(
            try_claim(&conn, "ep3"),
            "same-device user_abandoned unconfirmed must allow prioritize"
        );

        // 4. 异设备 user_abandoned 的 acknowledged 仍硬阻断
        reset_b(&conn);
        conn.execute(
            "UPDATE opencode_native_actions SET state='acknowledged', device_id='other', reason_code='user_abandoned' WHERE action_id='a'",
            [],
        )
        .unwrap();
        assert!(
            !try_claim(&conn, "ep4"),
            "cross-device user_abandoned acknowledged must still block"
        );

        // 5. 异设备 user_abandoned 的 unconfirmed 仍硬阻断
        conn.execute(
            "UPDATE opencode_native_actions SET state='unconfirmed', device_id='other', reason_code='user_abandoned' WHERE action_id='a'",
            [],
        )
        .unwrap();
        assert!(
            !try_claim(&conn, "ep5"),
            "cross-device user_abandoned unconfirmed must still block"
        );
    }

    #[test]
    fn previous_turn_state_exempts_same_device_user_abandoned_only() {
        use crate::services::opencode_native::outbox::PreviousTurn;

        let setup = |scoped: bool| {
            let conn = queued_fixture();
            conn.execute(
                "INSERT INTO opencode_native_actions (action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at) \
                 VALUES ('b','d','s','svc',1,1,'/project','send','hash-b','queued',2,2)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count,turn_terminal_evidence) \
                 VALUES ('b','s','payload-b','summary-b',0,'natural_end')",
                [],
            )
            .unwrap();
            if scoped {
                conn.execute(
                    "INSERT INTO opencode_windows_queue_actions(action_id,scope) VALUES ('a','scope-1'),('b','scope-1')",
                    [],
                )
                .unwrap();
            }
            conn
        };

        for (scoped, scope_opt) in [(false, None), (true, Some("scope-1"))] {
            let conn = setup(scoped);
            // 1. 同设备未放弃（reason_code=NULL）acknowledged -> 仍 Unknown（阻断）
            conn.execute(
                "UPDATE opencode_native_actions SET state='acknowledged', device_id='d', reason_code=NULL WHERE action_id='a'",
                [],
            )
            .unwrap();
            assert_eq!(
                super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", scope_opt)
                    .unwrap(),
                PreviousTurn::Unknown,
                "scoped={scoped}: NULL reason_code must NOT be exempted"
            );
            // 2. 同设备 user_abandoned acknowledged -> 跳过前序，读到自身 natural_end
            conn.execute(
                "UPDATE opencode_native_actions SET state='acknowledged', device_id='d', reason_code='user_abandoned' WHERE action_id='a'",
                [],
            )
            .unwrap();
            assert_eq!(
                super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", scope_opt)
                    .unwrap(),
                PreviousTurn::NaturalEnd,
                "scoped={scoped}: same-device user_abandoned acknowledged must be exempted"
            );
            // 3. 同设备 user_abandoned unconfirmed -> 跳过前序，读到自身 natural_end
            conn.execute(
                "UPDATE opencode_native_actions SET state='unconfirmed', device_id='d', reason_code='user_abandoned' WHERE action_id='a'",
                [],
            )
            .unwrap();
            assert_eq!(
                super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", scope_opt)
                    .unwrap(),
                PreviousTurn::NaturalEnd,
                "scoped={scoped}: same-device user_abandoned unconfirmed must be exempted"
            );
            // 4. 异设备 user_abandoned acknowledged -> 仍 Unknown（硬阻断）
            conn.execute(
                "UPDATE opencode_native_actions SET state='acknowledged', device_id='other', reason_code='user_abandoned' WHERE action_id='a'",
                [],
            )
            .unwrap();
            assert_eq!(
                super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", scope_opt)
                    .unwrap(),
                PreviousTurn::Unknown,
                "scoped={scoped}: cross-device user_abandoned acknowledged must still return Unknown"
            );
            // 5. 异设备 user_abandoned unconfirmed -> 仍 Unknown（硬阻断）
            conn.execute(
                "UPDATE opencode_native_actions SET state='unconfirmed', device_id='other', reason_code='user_abandoned' WHERE action_id='a'",
                [],
            )
            .unwrap();
            assert_eq!(
                super::previous_turn_state_in_transaction(&conn, "s", "/project", "b", scope_opt)
                    .unwrap(),
                PreviousTurn::Unknown,
                "scoped={scoped}: cross-device user_abandoned unconfirmed must still return Unknown"
            );
        }
    }

    #[test]
    fn claim_scoped_prioritized_isolates_other_scope_prev_row() {
        let conn = queued_fixture();
        // 前序行 a 落在 scope_old（未放弃的 unconfirmed，且无 started_turn_id）
        conn.execute(
            "UPDATE opencode_native_actions SET state='unconfirmed', device_id='d', reason_code=NULL WHERE action_id='a'",
            [],
        )
        .unwrap();
        let make_identity = |svc: &str, pid: u32, started: i64, win: &str| {
            #[cfg(any(windows, target_os = "macos"))]
            {
                let id = super::WindowsQueueIdentity {
                    target: crate::services::opencode_native::types::NativeTarget {
                        runtime: crate::services::opencode_native::types::RuntimeKey {
                            service_id: svc.to_owned(),
                            pid,
                            started_at_ms: started,
                        },
                        session_id: "s".to_owned(),
                        directory: std::path::PathBuf::from("/project"),
                    },
                    window_pid: pid,
                    window_started_at_ms: started,
                    window_boot: "boot-1".to_owned(),
                    window_creation: 1,
                    service_creation: 1,
                    service_address: std::net::SocketAddr::from(([127, 0, 0, 1], 4096)),
                    location: "/project".to_owned(),
                    window_identity: Some(win.to_owned()),
                    project_id: Some("proj-1".to_owned()),
                };
                serde_json::to_string(&id).unwrap()
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                serde_json::json!({
                    "serviceId": svc,
                    "runtimePid": pid,
                    "runtimeStartedAtMs": started,
                    "windowId": win,
                    "sessionId": "s",
                    "directory": "/project"
                })
                .to_string()
            }
        };
        let identity_old = make_identity("svc-old", 10, 100, "win-old");
        let identity_new = make_identity("svc-new", 20, 200, "win-new");
        conn.execute(
            "INSERT INTO opencode_windows_queue_scopes(scope, identity_json, paused, revision) VALUES ('scope_old', ?1, 0, 1), ('scope_new', ?2, 0, 1)",
            rusqlite::params![identity_old, identity_new],
        )
        .unwrap();
        #[cfg(any(windows, target_os = "macos"))]
        {
            crate::database::migration::ensure_windows_window_routes_shape(&conn).unwrap();
            conn.execute(
                "INSERT INTO opencode_windows_window_routes(session_id,window_identity,window_pid,window_creation,window_boot,window_started_at_ms,anchor_route_version,service_id,runtime_pid,runtime_started_at_ms,service_creation,directory,normalized_address,location,project_id,route_state,route_version,created_at,updated_at) \
                 VALUES ('s','win-old',10,1,'boot-1',100,1,'svc-old',10,100,1,'/project','127.0.0.1:4096','/project','proj-1','active',1,0,0), \
                        ('s','win-new',20,1,'boot-1',200,2,'svc-new',20,200,1,'/project','127.0.0.1:4096','/project','proj-1','active',2,0,0)",
                [],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO opencode_windows_queue_actions(action_id, scope, route_version) VALUES ('a','scope_old',1)",
            [],
        )
        .unwrap();

        // 目标行 b 落在 scope_new
        conn.execute(
            "INSERT INTO opencode_native_actions (action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at) \
             VALUES ('b','d','s','svc-new',20,200,'/project','send','hash-b','queued',2,2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count) VALUES ('b','s','payload-b','summary-b',0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_windows_queue_actions(action_id, scope, route_version) VALUES ('b','scope_new',2)",
            [],
        )
        .unwrap();
        super::set_frozen_evidence_conn(
            &conn,
            "b",
            &super::OutboxFrozenEvidence {
                scope: Some("scope_new".into()),
                route_version: Some(2),
                capability_revision: Some("cap-1".into()),
                ..Default::default()
            },
        )
        .unwrap();

        // scope_old 的未放弃前序行不得阻断 scope_new 的立即发送
        assert!(
            super::claim_scoped_prioritized_with_row_revision_in_transaction(
                &conn,
                "d",
                "s",
                "/project",
                "b",
                "ep1",
                100,
                true,
                Some("cap-1"),
                None,
                None,
                false,
            )
            .unwrap(),
            "other-scope un-abandoned row must NOT block scope_new prioritize"
        );

        // 将 a 移入 scope_new 并重置 b：同 scope 未放弃前序行仍必须阻断
        conn.execute(
            "UPDATE opencode_native_actions SET state='queued', dispatch_epoch=NULL, reason_code=NULL WHERE action_id='b'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE opencode_outbox SET command_json='payload-b' WHERE action_id='b'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE opencode_windows_queue_actions SET scope='scope_new', route_version=2 WHERE action_id='a'",
            [],
        )
        .unwrap();
        assert!(
            !super::claim_scoped_prioritized_with_row_revision_in_transaction(
                &conn,
                "d",
                "s",
                "/project",
                "b",
                "ep2",
                100,
                true,
                Some("cap-1"),
                None,
                None,
                false,
            )
            .unwrap(),
            "same-scope un-abandoned row must still block scope_new prioritize"
        );
    }

    #[test]
    fn wp5_legacy_unscoped_listing_and_withdraw_to_draft_strict_guards() {
        use super::*;
        use crate::database::dao::opencode_actions as actions;
        use crate::services::opencode_native::types::ActionState;

        let now = 1_700_000_000_000i64;
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        for (id, revoked) in [("dev-owner", 0), ("dev-other", 0), ("dev-rev", 1)] {
            conn.execute(
                "INSERT INTO remote_devices(id, name, ua, origin_ip, fingerprint, via, first_paired_at, last_seen_at, revoked) \
                 VALUES (?1, ?1, 'ua', '127.0.0.1', ?1, 'lan', ?2, ?2, ?3)",
                params![id, now, revoked],
            )
            .unwrap();
        }
        let seed = |action_id: &str,
                    device: &str,
                    op: &str,
                    state: &str,
                    reason: Option<&str>,
                    binding: Option<&str>,
                    cmd_json: Option<&str>,
                    with_scope: bool| {
            conn.execute(
                "INSERT INTO opencode_native_actions \
                 (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms, \
                  directory, operation, payload_sha256, state, reason_code, windows_send_binding, \
                  created_at, updated_at) \
                 VALUES (?1, ?2, 's', 'svc', 1, 100, '/proj', ?3, 'sha', ?4, ?5, ?6, 1, 1)",
                params![action_id, device, op, state, reason, binding],
            )
            .unwrap();
            if cmd_json.is_some() || state == "queued" {
                conn.execute(
                    "INSERT INTO opencode_outbox(action_id, session_id, command_json, text_summary, attachment_count) \
                     VALUES (?1, 's', ?2, 'legacy summary', 0)",
                    params![action_id, cmd_json],
                )
                .unwrap();
            }
            if with_scope {
                conn.execute(
                    "INSERT OR IGNORE INTO opencode_windows_queue_scopes(scope, identity_json, revision, paused) \
                     VALUES ('sc-1', '{\"window_identity\":\"win-1\"}', 1, 0)",
                    [],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO opencode_windows_queue_actions(action_id, scope, route_version) \
                     VALUES (?1, 'sc-1', 1)",
                    [action_id],
                )
                .unwrap();
            }
        };
        let payload = serde_json::json!({
            "command": {
                "operation": { "kind": "send", "text": "完整旧草稿正文内容" }
            },
            "attachment_paths": [],
            "send": { "text": "完整旧草稿正文内容" }
        })
        .to_string();
        seed(
            "leg-queued",
            "dev-owner",
            "send",
            "queued",
            None,
            None,
            Some(&payload),
            false,
        );
        seed(
            "leg-rebind",
            "dev-owner",
            "rebind_outbox",
            "queued",
            None,
            None,
            Some(&payload),
            false,
        );
        seed(
            "leg-orphan",
            "dev-owner",
            "send",
            "not_sent",
            None,
            None,
            None,
            false,
        );
        seed(
            "rev-unc",
            "dev-rev",
            "send",
            "unconfirmed",
            Some("timeout"),
            None,
            None,
            false,
        );
        seed(
            "new-scoped",
            "dev-owner",
            "send",
            "queued",
            None,
            None,
            Some(&payload),
            true,
        );
        seed(
            "new-bound",
            "dev-owner",
            "send",
            "queued",
            None,
            Some("{}"),
            Some(&payload),
            false,
        );
        seed(
            "term-retracted",
            "dev-owner",
            "send",
            "not_sent",
            Some(OUTBOX_RETRACTED),
            None,
            None,
            false,
        );

        let items = list_legacy_unscoped_items_at_conn(&conn, "dev-owner", "s", now).unwrap();
        let ids: Vec<&str> = items.iter().map(|i| i.action_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["leg-queued", "leg-rebind", "leg-orphan", "rev-unc"]
        );
        assert!(items[0].can_withdraw_to_draft);
        assert!(items[0].paused);
        assert!(!items[1].can_withdraw_to_draft);
        assert!(!items[2].can_withdraw_to_draft);
        assert!(items[3].owner_revoked);
        assert!(items[3].can_archive_revoked);
        assert_eq!(items[3].text_summary, "");

        // 非属主拒绝且不泄露存在性
        assert_eq!(
            withdraw_legacy_queued_to_draft_conn(&conn, "dev-other", "s", "leg-queued", now)
                .unwrap(),
            LegacyWithdrawOutcome::NotFound
        );
        // 新 scoped 行、windows_send_binding 行、rebind_outbox 行一律拒绝
        for rejected in ["new-scoped", "new-bound", "leg-rebind", "leg-orphan"] {
            assert_eq!(
                withdraw_legacy_queued_to_draft_conn(&conn, "dev-owner", "s", rejected, now)
                    .unwrap(),
                LegacyWithdrawOutcome::NotEligible,
                "must reject {rejected}"
            );
        }
        // 合法旧 queued 行撤回并取回完整原文、清空 command_json、落 outbox_retracted、解除重选屏障
        let withdrawn =
            withdraw_legacy_queued_to_draft_conn(&conn, "dev-owner", "s", "leg-queued", now)
                .unwrap();
        match withdrawn {
            LegacyWithdrawOutcome::Withdrawn(res) => {
                assert_eq!(res.action_id, "leg-queued");
                assert_eq!(res.state, ActionState::NotSent);
                assert_eq!(res.reason_code, OUTBOX_RETRACTED);
                assert_eq!(res.draft_text, "完整旧草稿正文内容");
            }
            other => panic!("expected Withdrawn, got {other:?}"),
        }
        let stored_cmd: Option<String> = conn
            .query_row(
                "SELECT command_json FROM opencode_outbox WHERE action_id='leg-queued'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored_cmd, None);
        let row = actions::get_action_conn(&conn, "leg-queued")
            .unwrap()
            .unwrap();
        assert_eq!(row.state, ActionState::NotSent);
        assert_eq!(row.reason_code.as_deref(), Some(OUTBOX_RETRACTED));
        // 重选屏障不再包含已撤回的 leg-queued
        let remaining_after =
            list_legacy_unscoped_items_at_conn(&conn, "dev-owner", "s", now).unwrap();
        assert!(remaining_after.iter().all(|i| i.action_id != "leg-queued"));

        // 活代际 dispatching 的已撤权旧行必须标记 live_dispatching 且禁止归档
        conn.execute(
            "INSERT INTO opencode_native_actions \
             (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms, \
              directory, operation, payload_sha256, state, reason_code, dispatch_epoch, \
              windows_send_binding, created_at, updated_at) \
             VALUES ('rev-live-disp', 'dev-rev', 's', 'svc', 1, 100, '/proj', 'send', 'sha', \
                     'dispatching', NULL, 'ep-live', NULL, 2, 2)",
            [],
        )
        .unwrap();
        let with_ep = list_legacy_unscoped_items_with_epoch_conn(
            &conn,
            "dev-owner",
            "s",
            Some("ep-live"),
            now,
        )
        .unwrap();
        let live_item = with_ep
            .iter()
            .find(|i| i.action_id == "rev-live-disp")
            .expect("rev-live-disp must be visible");
        assert!(live_item.owner_revoked);
        assert!(live_item.live_dispatching);
        assert!(!live_item.can_archive_revoked);
    }

    #[test]
    fn b12_outbox_attribution_track_freezes_without_cross_track_overwrite() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        conn.execute(
            "INSERT INTO opencode_outbox (action_id, session_id, command_json, text_summary, attachment_count) \
             VALUES ('ob-b12', 's', '{}', 'hi', 0)",
            [],
        )
        .unwrap();
        assert_eq!(
            super::get_attribution_track_conn(&conn, "ob-b12").unwrap(),
            None
        );
        assert!(super::set_attribution_track_conn(&conn, "ob-b12", "invalid").is_err());
        assert!(super::set_attribution_track_conn(
            &conn,
            "ob-b12",
            super::super::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2
        )
        .unwrap());
        assert_eq!(
            super::get_attribution_track_conn(&conn, "ob-b12")
                .unwrap()
                .as_deref(),
            Some(super::super::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2)
        );
        assert!(!super::set_attribution_track_conn(
            &conn,
            "ob-b12",
            super::super::opencode_actions::ATTRIBUTION_TRACK_H02_LEGACY
        )
        .unwrap());
        assert_eq!(
            super::get_attribution_track_conn(&conn, "ob-b12")
                .unwrap()
                .as_deref(),
            Some(super::super::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2)
        );
    }

    #[test]
    fn c4_list_legacy_unscoped_excludes_scoped_and_binds_params() {
        use super::*;
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        conn.execute(
            "INSERT INTO remote_devices (id, name, first_paired_at, last_seen_at, revoked) \
             VALUES ('dev-1', 'Phone', 1000, 1000, 0)",
            [],
        )
        .unwrap();
        // 1) 未带作用域的旧队列行：应出现在 legacyItems，且参数绑定 ?2/?3 正常生效。
        conn.execute(
            "INSERT INTO opencode_native_actions \
             (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms, \
              directory, operation, payload_sha256, state, created_at, updated_at, dispatch_epoch) \
             VALUES ('act-legacy', 'dev-1', 'ses-c4', 'svc', 1, 1, '/p', 'send', 'h1', 'queued', 10, 10, 'ep1')",
            [],
        )
        .unwrap();
        // 2) 带 windows_send_binding 的逐窗行：不得出现在 legacyItems。
        conn.execute(
            "INSERT INTO opencode_native_actions \
             (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms, \
              directory, operation, payload_sha256, state, created_at, updated_at, windows_send_binding, attribution_track) \
             VALUES ('act-scoped-binding', 'dev-1', 'ses-c4', 'svc', 1, 1, '/p', 'send', 'h2', 'queued', 11, 11, '{\"version\":2}', 'physical_v2')",
            [],
        )
        .unwrap();
        // 3) 仅在 opencode_windows_queue_actions 注册的逐窗行：同样不得出现在 legacyItems。
        conn.execute(
            "INSERT INTO opencode_native_actions \
             (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms, \
              directory, operation, payload_sha256, state, created_at, updated_at, attribution_track) \
             VALUES ('act-scoped-row', 'dev-1', 'ses-c4', 'svc', 1, 1, '/p', 'send', 'h3', 'queued', 12, 12, 'physical_v2')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_windows_queue_scopes (scope, identity_json, paused, revision) \
             VALUES ('scope-1', '{}', 0, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_windows_queue_actions (action_id, scope, route_version) \
             VALUES ('act-scoped-row', 'scope-1', 1)",
            [],
        )
        .unwrap();

        let items =
            list_legacy_unscoped_items_with_epoch_conn(&conn, "dev-1", "ses-c4", Some("ep1"), 1500)
                .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].action_id, "act-legacy");
        assert!(items[0].is_owner);
        assert!(!items[0].owner_revoked);
    }
}
