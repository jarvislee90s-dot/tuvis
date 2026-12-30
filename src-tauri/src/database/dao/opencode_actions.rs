// OpenCode 原生动作账本 DAO（计划任务 5）：远程原生写的持久去重、唯一写出权与归属路由。
//
// 状态机（state 列，snake_case 存储）：
//
//   reserve → not_sent → queued（发送持久确认）→ dispatching（同事务 claim）→ confirmed
//                  │                                                  ├──→ acknowledged
//                  │(finish：放弃，绝未派发)                          ├──→ unconfirmed
//                  ▼                                                  ├──→ not_accepted
//              not_sent（终态墓碑，释放占用）                          └──→ settled
//
//   acknowledged ──(finish)──→ confirmed / unconfirmed / settled
//   unconfirmed  ──(finish，只读核对后)──→ acknowledged / confirmed / settled
//
// 硬约束（计划任务 5 逐句）：
// * reserve 与占用登记**同事务**：占用冲突（同一待答表单/审批已有活占用）整体回滚，
//   动作行不落地；同 actionId 同指纹 = 同一次派发，绝不第二次写；
// * claim 是把「可能已发出」持久化的**唯一**入口，也是唯一进入 dispatching 的路径；
//   网络写只允许发生在 claim 提交之后（本层不含任何网络代码）；
// * dispatching 之后绝不回退：重启恢复只把**确证死亡的写进程**遗留的
//   dispatching 改写成 unconfirmed 并标 process_restart，绝不重发；同进程内再建的实例
//   不动在飞行；
// * not_sent 只有在**未被放弃**（reason_code IS NULL）时可 claim；`finish(NotSent, …, Some(reason))`
//   写下的是墓碑（无理由的放弃会被拒）：此后不可派发、不再阻挡路由交出、reserve 回读时凭
//   reason_code 可与「从未尝试」区分；
// * 终态（confirmed/unconfirmed/not_accepted/settled）不可再变；
// * 占用只在「放弃且从未派发」（not_sent）或「not_accepted 且带整份未生效证据」时释放，
//   旧动作仍是终态墓碑，用户重试必须换新 actionId；
// * 只存指纹与结果元数据：不存正文、答案、密码或认证头。
//
// 本层全部为 `*_conn(&Connection, …)` 形态（与 sibling DAO 一致）；调用方
// `services::opencode_native::actions::NativeActionStore` 在 DeviceStore 锁内调用，
// 绝不跨 await 持锁。
use rusqlite::{params, Connection, OptionalExtension};

use crate::services::opencode_native::types::{ActionState, NativeTarget, RuntimeKey};

/// 重启恢复的理由码：结果不明，只能由只读核对收敛。
pub(crate) const RESTART_REASON: &str = "process_restart";

/// `NotAccepted` 的必要证据词：调用方已证明**整份请求未生效**（任务 0 金样规则）。
/// 没有这份证据时只允许记 `Unconfirmed`，占用不释放（不确定不宣称拒绝）。
pub(crate) const NOT_ACCEPTED_EVIDENCE: &str = "whole_request_not_applied";

/// 「代际已不可核对」的作废碑文（评审 Blocker 2）：服务换代后旧行永远无法再用权威回读
/// 收敛。它是**唯一**允许把 `dispatching`/`acknowledged`/`unconfirmed` 回退成 `not_sent`
/// 的证据词，且只由用户显式 `force` 交回触发——自动路径绝不使用。
pub(crate) const UNVERIFIABLE_GENERATION: &str = "unverifiable_generation";

/// 「用户显式确认终态未知」的审计词（patch3 D2，H13 证据 §10-D2）：死代际的
/// `acknowledged`/`unconfirmed` 行没有任何用户可达出口（verify 不可收敛、移动端放弃
/// 仅客户端、显式重选被未决谓词挡住、force 恒 409）——用户确认「该动作的结果最终
/// 未知，本端不再等待」后，行转入 `unknown_confirmed` 归档态。**判定保持未知**：
/// 它不冒充 `not_sent`（未写出）或任何定案；审计字段 = 本词（理由）+ 属主设备列 +
/// `updated_at`（确认时间）。只由用户显式确认触发，自动路径绝不使用。
pub(crate) const USER_CONFIRMED_UNKNOWN: &str = "user_confirmed_unknown";

/// 同设备用户显式「放弃等待」原因词（D25 / B11）：与 `actions::reason_words::USER_ABANDONED`
/// 同源同值；仅解除**同设备**的 `acknowledged`/`unconfirmed` 阻断，异有效设备仍硬阻断。
pub(crate) const USER_ABANDONED: &str = "user_abandoned";

/// 原属主设备已撤权后，由受控恢复出口显式归档解锁的审计词（D25 / B11）。
pub(crate) const REVOKED_OWNER_ARCHIVED: &str = "revoked_owner_archived";

/// 7B 双轨互斥冻结轨道取值：新物理归属链（`libproc`/TCP + 桥 v2 + 同连接终验）。
pub(crate) const ATTRIBUTION_TRACK_PHYSICAL_V2: &str = "physical_v2";
/// 7B 双轨互斥冻结轨道取值：过渡期历史显式 `--server` H02 路径。
pub(crate) const ATTRIBUTION_TRACK_H02_LEGACY: &str = "h02_legacy";

/// 校验归属轨道取值是否属于受控白名单。
pub(crate) fn is_valid_attribution_track(track: &str) -> bool {
    matches!(
        track,
        ATTRIBUTION_TRACK_PHYSICAL_V2 | ATTRIBUTION_TRACK_H02_LEGACY
    )
}

/// 解析动作/队列行的有效归属轨道：
/// - 若已冻结 `attribution_track`：仅合法取值生效（损坏值返回 `None`，fail-closed）；
/// - 若为 `NULL` 且携带旧 Windows v2 `windows_send_binding`：按 `"physical_v2"` 解释；
/// - 若为 `NULL` 且无 `windows_send_binding`：保持 `None`（旧 macOS 无窗遗留区）。
pub(crate) fn effective_attribution_track(
    track: Option<&str>,
    has_windows_send_binding: bool,
) -> Option<&'static str> {
    match track {
        Some(ATTRIBUTION_TRACK_PHYSICAL_V2) => Some(ATTRIBUTION_TRACK_PHYSICAL_V2),
        Some(ATTRIBUTION_TRACK_H02_LEGACY) => Some(ATTRIBUTION_TRACK_H02_LEGACY),
        Some(_) => None,
        None if has_windows_send_binding => Some(ATTRIBUTION_TRACK_PHYSICAL_V2),
        None => None,
    }
}

/// 路由状态：`active` = 本端拥有该会话的原生写入入口；`draining` = 验证开关关闭后
/// 只降级不删除（归属与代际仍可核对，重新启用时原地复活）。
pub(crate) const ROUTE_ACTIVE: &str = "active";
pub(crate) const ROUTE_DRAINING: &str = "draining";

/// 未决动作谓词：这些状态下归属不得交出，也绝不重发（单一来源，路由与关闭共用）。
///
/// `not_sent` **只有在还没被放弃时**才算未决：`finish(NotSent, …, Some(reason))` 是墓碑
/// （写 `reason_code`），碑文一旦落下就不再阻挡路由交出，也不会再被 claim
/// （见 [`claim_action_conn`]）。
///
/// `unknown_confirmed`（patch3 D2）**不在**未决集合：它是用户显式确认「结果最终未知、
/// 本端不再等待」的归档态——账本判定仍未知（不冒充定案），但不再阻挡显式重选/交回，
/// 也绝不可再 claim（不在 claim 的 CAS 状态集合内）。
///
/// ⚠️ 本串含**顶层 `OR`**：任何拼进 `AND …` 的地方都必须自己加括号，否则 SQLite 的
/// 优先级会让后半段逃出 `session_id` 约束（历史缺陷 N-1：一个会话的未决行会挡住全部会话）。
const UNRESOLVED_PREDICATE: &str =
    "state IN ('queued', 'dispatching', 'acknowledged', 'unconfirmed') \
     OR (state = 'not_sent' AND reason_code IS NULL)";

/// SELECT 列清单（顺序与 [`row_action`] 对齐）。`occupancy_key`、`created_at`、
/// `updated_at` 只服务库内约束与诊断，本层不读，故不投影。
const COLS: &str = "action_id, device_id, session_id, service_id, runtime_pid, \
     runtime_started_at_ms, directory, operation, request_key, payload_sha256, state, \
     native_id, reason_code";

const ROUTE_COLS: &str =
    "service_id, runtime_pid, runtime_started_at_ms, directory, route_state, route_version";

// ============================================================
// 枚举 ⇄ 存储串（serde snake_case 同形；手工映射保证坏值显式报错）
// ============================================================

pub(crate) fn state_to_str(s: ActionState) -> &'static str {
    match s {
        ActionState::NotSent => "not_sent",
        ActionState::Queued => "queued",
        ActionState::Dispatching => "dispatching",
        ActionState::Acknowledged => "acknowledged",
        ActionState::Confirmed => "confirmed",
        ActionState::Unconfirmed => "unconfirmed",
        ActionState::NotAccepted => "not_accepted",
        ActionState::Settled => "settled",
        ActionState::UnknownConfirmed => "unknown_confirmed",
    }
}

fn state_from_str(s: &str) -> Option<ActionState> {
    match s {
        "not_sent" => Some(ActionState::NotSent),
        "queued" => Some(ActionState::Queued),
        "dispatching" => Some(ActionState::Dispatching),
        "acknowledged" => Some(ActionState::Acknowledged),
        "confirmed" => Some(ActionState::Confirmed),
        "unconfirmed" => Some(ActionState::Unconfirmed),
        "not_accepted" => Some(ActionState::NotAccepted),
        "settled" => Some(ActionState::Settled),
        "unknown_confirmed" => Some(ActionState::UnknownConfirmed),
        _ => None,
    }
}

// ============================================================
// 行结构与映射
// ============================================================

/// 账本整行（内部读取类型；对外只出 `ActionView`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActionRow {
    pub action_id: String,
    pub device_id: String,
    pub session_id: String,
    pub service_id: String,
    pub runtime_pid: i64,
    pub runtime_started_at_ms: i64,
    pub directory: String,
    pub operation: String,
    pub request_key: Option<String>,
    pub payload_sha256: String,
    pub state: ActionState,
    pub native_id: Option<String>,
    pub reason_code: Option<String>,
}

/// 路由行（归属与代际；`route_state` 见 [`ROUTE_ACTIVE`]/[`ROUTE_DRAINING`]）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RouteRow {
    pub service_id: String,
    pub runtime_pid: i64,
    pub runtime_started_at_ms: i64,
    pub directory: String,
    pub route_state: String,
    pub route_version: i64,
}

impl RouteRow {
    /// 同一服务代际 + 同一（已归一）目录 = 同一条路由（同端口换 PID 不是同一代际）。
    pub(crate) fn same_runtime(&self, target: &NativeTarget) -> bool {
        self.service_id == target.runtime.service_id
            && self.runtime_pid == i64::from(target.runtime.pid)
            && self.runtime_started_at_ms == target.runtime.started_at_ms
            && self.directory == directory_of(target)
    }

    /// 路由行 → 固定目标（只读核对端点用）；字段异常返回 None，不猜。
    pub(crate) fn to_target(&self, session_id: &str) -> Option<NativeTarget> {
        Some(NativeTarget {
            runtime: RuntimeKey {
                service_id: self.service_id.clone(),
                pid: u32::try_from(self.runtime_pid).ok()?,
                started_at_ms: self.runtime_started_at_ms,
            },
            session_id: session_id.to_string(),
            directory: std::path::PathBuf::from(&self.directory),
        })
    }
}

fn row_action(row: &rusqlite::Row) -> rusqlite::Result<ActionRow> {
    let state: String = row.get(10)?;
    Ok(ActionRow {
        action_id: row.get(0)?,
        device_id: row.get(1)?,
        session_id: row.get(2)?,
        service_id: row.get(3)?,
        runtime_pid: row.get(4)?,
        runtime_started_at_ms: row.get(5)?,
        directory: row.get(6)?,
        operation: row.get(7)?,
        request_key: row.get(8)?,
        payload_sha256: row.get(9)?,
        state: state_from_str(&state).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                10,
                rusqlite::types::Type::Text,
                format!("unknown opencode_native_actions.state: {state}").into(),
            )
        })?,
        native_id: row.get(11)?,
        reason_code: row.get(12)?,
    })
}

fn row_route(row: &rusqlite::Row) -> rusqlite::Result<RouteRow> {
    Ok(RouteRow {
        service_id: row.get(0)?,
        runtime_pid: row.get(1)?,
        runtime_started_at_ms: row.get(2)?,
        directory: row.get(3)?,
        route_state: row.get(4)?,
        route_version: row.get(5)?,
    })
}

/// 目标目录的持久形态（绑定前已 realpath 归一，见任务 2/4；这里不做二次猜测）
fn directory_of(target: &NativeTarget) -> String {
    target.directory.to_string_lossy().into_owned()
}

pub(crate) fn get_action_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<ActionRow>> {
    let sql = format!("SELECT {COLS} FROM opencode_native_actions WHERE action_id = ?1");
    conn.query_row(&sql, [action_id], row_action).optional()
}

// ============================================================
// reserve：动作行 + 占用同事务
// ============================================================

pub(crate) fn windows_send_binding_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT windows_send_binding FROM opencode_native_actions WHERE action_id = ?1",
        [action_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .map(Option::flatten)
}

/// 读取动作行上冻结的 `attribution_track` 原始可空值（不存在返回 `None`）。
pub(crate) fn get_attribution_track_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT attribution_track FROM opencode_native_actions WHERE action_id = ?1",
        [action_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .map(Option::flatten)
}

/// 在调用方事务内一次性冻结动作行的 `attribution_track`（只写 `NULL` 行，禁止跨轨覆盖）。
///
/// 非法取值直接返回 `Err(InvalidParameterName)`；已冻结为同一轨道返回 `Ok(true)`，
/// 已冻结为不同轨道或行不存在返回 `Ok(false)`。
pub(crate) fn set_attribution_track_in_transaction(
    conn: &Connection,
    action_id: &str,
    track: &str,
) -> rusqlite::Result<bool> {
    if !is_valid_attribution_track(track) {
        return Err(rusqlite::Error::InvalidParameterName(
            "invalid attribution_track value".to_owned(),
        ));
    }
    let updated = conn.execute(
        "UPDATE opencode_native_actions SET attribution_track = ?2 \
         WHERE action_id = ?1 AND attribution_track IS NULL",
        params![action_id, track],
    )?;
    if updated == 1 {
        return Ok(true);
    }
    let existing = get_attribution_track_conn(conn, action_id)?;
    Ok(existing.as_deref() == Some(track))
}

/// 独立事务一次性冻结动作行的 `attribution_track`（已冻结不同轨道时返回 `Ok(false)`）。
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

/// 同事务执行 `claim` 并冻结 `attribution_track`（若关联 `opencode_outbox` 行也同步冻结）。
///
/// 已冻结不同轨道时回滚并拒绝 `claim`，彻底阻断跨轨重解释。
pub(crate) fn claim_action_with_track_conn(
    conn: &Connection,
    action_id: &str,
    epoch: &str,
    now_ms: i64,
    track: &str,
) -> rusqlite::Result<bool> {
    if !is_valid_attribution_track(track) {
        return Err(rusqlite::Error::InvalidParameterName(
            "invalid attribution_track value".to_owned(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    let pair: Option<(Option<String>, bool)> = tx
        .query_row(
            "SELECT attribution_track, windows_send_binding IS NOT NULL \
             FROM opencode_native_actions WHERE action_id = ?1",
            [action_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((raw_track, has_win_binding)) = pair else {
        return Ok(false);
    };
    if let Some(effective) = effective_attribution_track(raw_track.as_deref(), has_win_binding) {
        if effective != track {
            return Ok(false);
        }
    } else if raw_track.is_some() {
        // 损坏的未知轨道值一律拒写（fail-closed）。
        return Ok(false);
    }
    if !claim_action_in_transaction(&tx, action_id, epoch, now_ms)? {
        return Ok(false);
    }
    if !set_attribution_track_in_transaction(&tx, action_id, track)? {
        return Ok(false);
    }
    let outbox_updated = tx.execute(
        "UPDATE opencode_outbox SET attribution_track = ?2 \
         WHERE action_id = ?1 AND attribution_track IS NULL",
        params![action_id, track],
    )?;
    if outbox_updated == 0 {
        let outbox_existing: Option<Option<String>> = tx
            .query_row(
                "SELECT attribution_track FROM opencode_outbox WHERE action_id = ?1",
                [action_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(Some(existing)) = outbox_existing {
            if existing != track {
                return Ok(false);
            }
        }
    }
    tx.commit()?;
    Ok(true)
}

/// 答题只在取得派发权的同一事务内冻结题组摘要。旧行、其他操作和已冻结证据不可覆盖。
pub(crate) fn freeze_answer_context_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    action_id: &str,
    context: &str,
) -> rusqlite::Result<bool> {
    Ok(tx.execute("UPDATE opencode_native_actions SET answer_context_sha256=?2
        WHERE action_id=?1 AND operation='answer' AND state='dispatching' AND answer_context_sha256 IS NULL",
        params![action_id,context])?==1)
}

pub(crate) fn answer_context_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT answer_context_sha256 FROM opencode_native_actions
        WHERE action_id=?1 AND operation='answer'",
        [action_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .map(Option::flatten)
}

/// `PermissionAlways` 派发前冻结的上游审批规则（规范化 JSON：`{"action":…,"resources":[…]}`）；
/// 行不存在或列为 NULL（旧行 / 非 always 动作）返回 None，不推断、不回填。
pub(crate) fn get_permission_rule_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT permission_rule_json FROM opencode_native_actions WHERE action_id = ?1",
        [action_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .map(Option::flatten)
}

/// 在调用方事务内冻结（或覆盖）永久授权规则；返回是否命中一行。
/// 空串 / JSON 合法性由调用方判断，DAO 不解释内容、不做业务校验。
pub(crate) fn set_permission_rule_in_transaction(
    conn: &Connection,
    action_id: &str,
    rule_json: &str,
) -> rusqlite::Result<bool> {
    let affected = conn.execute(
        "UPDATE opencode_native_actions SET permission_rule_json = ?2 WHERE action_id = ?1",
        params![action_id, rule_json],
    )?;
    Ok(affected > 0)
}

/// 前置拒绝只保存属主与意图摘要，不保存正文。
pub(crate) struct RejectionRow {
    pub device_id: String,
    pub session_id: String,
    pub directory: String,
    pub payload_sha256: String,
    pub reason_code: String,
}

pub(crate) fn rejection_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<RejectionRow>> {
    conn.query_row(
        "SELECT device_id,session_id,directory,payload_sha256,reason_code FROM opencode_native_rejections WHERE action_id=?1",
        [action_id],
        |row| Ok(RejectionRow { device_id: row.get(0)?, session_id: row.get(1)?, directory: row.get(2)?, payload_sha256: row.get(3)?, reason_code: row.get(4)? }),
    ).optional()
}

/// J2（无本地锚发现）：属主设备×会话的动作行清单（created_at 升序）——移动端
/// 「清空本地锚/新标签页」后从服务端找回需要核对的动作；绑定态无关（旧绑定 409
/// 下仍可用）。非属主设备同名会话查询返回空（不泄露存在性，与 read 同口径）。
pub(crate) fn actions_for_session_device(
    conn: &Connection,
    device_id: &str,
    session_id: &str,
) -> rusqlite::Result<Vec<ActionRow>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM opencode_native_actions \
         WHERE device_id=?1 AND session_id=?2 \
         AND state IN ('not_sent','queued','dispatching','acknowledged','unconfirmed') \
         AND (state<>'not_sent' OR reason_code IS NULL) ORDER BY created_at"
    ))?;
    let rows = stmt.query_map([device_id, session_id], row_action)?;
    rows.collect()
}

/// 动作是否归属指定已验证窗口（7a）：队列 scope 冻结的 `$.window_identity`，或
/// Windows Send 冻结 binding 的窗口身份（与观察层 `windows_window_key` 同口径）。
///
/// 指定窗口过滤下，两类证据都没有的行一律排除（fail-closed：宁可少列，也不把
/// 同 SID 另一窗口的动作混进来）。
pub(crate) fn action_belongs_to_window_conn(
    conn: &Connection,
    action_id: &str,
    window_identity: &str,
) -> rusqlite::Result<bool> {
    let queued: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM opencode_windows_queue_actions qa              JOIN opencode_windows_queue_scopes qs ON qs.scope = qa.scope              WHERE qa.action_id = ?1                AND json_extract(qs.identity_json, '$.window_identity') = ?2              LIMIT 1",
            params![action_id, window_identity],
            |row| row.get(0),
        )
        .optional()?;
    if queued.is_some() {
        return Ok(true);
    }
    let binding: Option<String> = conn
        .query_row(
            "SELECT windows_send_binding FROM opencode_native_actions WHERE action_id = ?1",
            params![action_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = binding else {
        return Ok(false);
    };
    Ok(binding_window_identity(&raw).as_deref() == Some(window_identity))
}

#[cfg(any(windows, target_os = "macos"))]
fn binding_window_identity(raw: &str) -> Option<String> {
    use crate::monitor::opencode_observation::windows_window_key;
    use crate::services::opencode_native::binding_gate::LockedWindow;

    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let window: LockedWindow = serde_json::from_value(value.get("window")?.clone()).ok()?;
    let creation = value.get("window_creation")?.as_u64()?;
    Some(windows_window_key(&window, creation))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn binding_window_identity(_raw: &str) -> Option<String> {
    // 非 Windows 没有逐窗身份；绑定 JSON 也不得在非 Windows 被当作归属证据。
    None
}

/// 一次 reserve 的输入（指纹由调用方按客户端原始意图算出）
pub(crate) struct NewAction<'a> {
    pub action_id: &'a str,
    pub device_id: &'a str,
    pub target: &'a NativeTarget,
    /// send / answer / decide / retract
    pub operation: &'a str,
    /// 原请求键（form_id / request_id / item_id；send 为 None）
    pub request_key: Option<&'a str>,
    pub payload_sha256: &'a str,
    /// 未决请求占用键（form/permission 才有；send/retract 为 None）
    pub occupancy_key: Option<&'a str>,
}

/// [`reserve_conn`] 的结果
#[derive(Debug)]
pub(crate) enum ReserveDao {
    /// 本次登记成功（动作处于 not_sent，尚不可派发）
    New,
    /// 同 actionId 同指纹：既有动作（绝不第二次写）
    Existing(Box<ActionRow>),
    /// 其他设备的动作不暴露存在性。
    Hidden,
    /// 同 actionId 异载荷，或该未决请求已被别的动作占用
    Conflict,
}

/// 同 ID 的未认领动作只能由原写进程沿用已有恢复资格。外进程不得借重放
/// 取得预留，也不能在入口拒绝时替它落未发墓碑。缺证旧行只供手动处置。
pub(crate) fn local_reservation_conn(conn: &Connection, action_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.opencode_native_actions
         WHERE action_id=?1 AND state='not_sent' AND reason_code IS NULL
           AND dispatch_epoch IS NULL AND reserve_writer_v1 IS ?2
           AND (operation NOT IN ('send','rebind_outbox','prioritize_outbox','retract_outbox')
             OR reserve_gap_v1=(SELECT validity_gap FROM remote_devices WHERE id=device_id)))",
        params![
            action_id,
            crate::services::opencode_native::actions::process_epoch()
        ],
        |r| r.get(0),
    )
}

/// 登记动作。**一个事务内**完成「动作行 + 占用」，任一冲突整体回滚（零落地）。
///
/// 判定顺序（先读后写，SQLite 单写者下无中间窗口）：
/// 1. 同 actionId 已存在 → 逐字段比对（设备/目标/操作/原请求键/指纹）：全等 = Existing，
///    任一不等 = Conflict（含另一台设备重放同 id：不给它复用别人的写出权）；
/// 2. 不存在 → 插动作行（not_sent）；
/// 3. 有占用键 → 插唯一占用；主键/唯一冲突 = 该表单或审批已有活占用 → 回滚并 Conflict。
#[cfg(test)]
pub(crate) fn reserve_conn(
    conn: &Connection,
    new: &NewAction<'_>,
    now_ms: i64,
) -> rusqlite::Result<ReserveDao> {
    reserve_with_windows_binding_conn(conn, new, now_ms, None)
}

/// 仅新登记时冻结原 Send 目标，既有动作不能补写或换绑。
#[cfg(test)]
pub(crate) fn reserve_with_windows_binding_conn(
    conn: &Connection,
    new: &NewAction<'_>,
    now_ms: i64,
    windows_send_binding: Option<&str>,
) -> rusqlite::Result<ReserveDao> {
    reserve_scoped_conn(conn, new, now_ms, windows_send_binding, None)
}

#[cfg(test)]
pub(crate) fn reserve_scoped_conn(
    conn: &Connection,
    new: &NewAction<'_>,
    now_ms: i64,
    windows_send_binding: Option<&str>,
    scope: Option<super::opencode_outbox::WindowsActionScope<'_>>,
) -> rusqlite::Result<ReserveDao> {
    let tx = conn.unchecked_transaction()?;
    let outcome = reserve_scoped_in_transaction(&tx, new, now_ms, windows_send_binding, scope)?;
    // 只有真正登记成功的 New 才提交；Existing/Hidden/Conflict 保持零写入
    // （沿用本函数既有语义：冲突整体回滚，动作行不落地）。
    if matches!(&outcome, ReserveDao::New) {
        tx.commit()?;
    }
    Ok(outcome)
}

/// **在调用方事务内**登记动作（不自行开启/提交事务）。
///
/// 判定与本模块 [`reserve_scoped_conn`] 完全同源：同 actionId 同指纹 = 既有动作；
/// 异设备 = `Hidden`；异载荷/占用冲突/范围缺席 = `Conflict`。本地控制（离线暂停/
/// 撤回）把它与设备、原窗、目标、路由版本、修订复核及 claim/终态放进同一个
/// SQLite 事务，失败即整体回滚，绝不留下已登记的 `not_sent` 半成品。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn reserve_scoped_in_transaction(
    tx: &Connection,
    new: &NewAction<'_>,
    now_ms: i64,
    windows_send_binding: Option<&str>,
    scope: Option<super::opencode_outbox::WindowsActionScope<'_>>,
) -> rusqlite::Result<ReserveDao> {
    reserve_scoped_with_revisions_in_transaction(
        tx,
        new,
        now_ms,
        windows_send_binding,
        scope,
        None,
        None,
    )
}

/// 仅历史双 NULL 行可沿用原单窗规则。新版缺证、未知格式和摘要不符均不能续派。
#[cfg(target_os = "macos")]
pub(crate) fn window_scope_matches(
    conn: &Connection,
    action_id: &str,
    revision: &str,
) -> rusqlite::Result<bool> {
    conn.query_row("SELECT window_scope_version,window_scope_revision FROM opencode_native_actions WHERE action_id=?1",[action_id],|row|{
        Ok(match (row.get::<_,Option<i64>>(0)?,row.get::<_,Option<String>>(1)?) {
            (None,None)=>true,
            (Some(1),Some(stored))=>stored==revision,
            _=>false,
        })
    })
}

/// F4：与 [`reserve_scoped_in_transaction`] 同一事务，在**新建行**时原子写入
/// 观测到的 `capability_revision` 与 `object_revision`；既有行（含历史 NULL 行）
/// 绝不借新请求的重算修订号补写或覆盖。
#[allow(clippy::too_many_arguments)]
pub(crate) fn reserve_scoped_with_revisions_in_transaction(
    tx: &Connection,
    new: &NewAction<'_>,
    now_ms: i64,
    windows_send_binding: Option<&str>,
    scope: Option<super::opencode_outbox::WindowsActionScope<'_>>,
    capability_revision: Option<&str>,
    object_revision: Option<&str>,
) -> rusqlite::Result<ReserveDao> {
    reserve_with_window_scope_in_transaction(
        tx,
        new,
        now_ms,
        windows_send_binding,
        scope,
        capability_revision,
        object_revision,
        None,
    )
}

/// 共享范围证据只能随新动作 INSERT 一次。重放只返回既有回执，不改原证据。
#[allow(clippy::too_many_arguments)]
pub(crate) fn reserve_with_window_scope_in_transaction(
    tx: &Connection,
    new: &NewAction<'_>,
    now_ms: i64,
    windows_send_binding: Option<&str>,
    scope: Option<super::opencode_outbox::WindowsActionScope<'_>>,
    capability_revision: Option<&str>,
    object_revision: Option<&str>,
    window_scope_revision: Option<&str>,
) -> rusqlite::Result<ReserveDao> {
    if let Some(row) = get_action_conn(tx, new.action_id)? {
        if row.device_id != new.device_id {
            return Ok(ReserveDao::Hidden);
        }
        let same = row.session_id == new.target.session_id
            && row.service_id == new.target.runtime.service_id
            && row.runtime_pid == i64::from(new.target.runtime.pid)
            && row.runtime_started_at_ms == new.target.runtime.started_at_ms
            && row.directory == directory_of(new.target)
            && row.operation == new.operation
            && row.request_key.as_deref() == new.request_key
            && row.payload_sha256 == new.payload_sha256
            && windows_send_binding_conn(tx, new.action_id)?.as_deref() == windows_send_binding
            && match scope {
                Some((scope, version)) => {
                    super::opencode_outbox::windows_action_scope(tx, new.action_id)?
                        .is_some_and(|row| row.0 == scope && row.1 == version)
                }
                None => true,
            };
        return Ok(if same {
            ReserveDao::Existing(Box::new(row))
        } else {
            ReserveDao::Conflict
        });
    }
    // 前置拒绝与动作登记处于同一事务；已定案的 ID 不可再次取得写权。
    if let Some(rejection) = rejection_conn(tx, new.action_id)? {
        return Ok(if rejection.device_id == new.device_id {
            ReserveDao::Conflict
        } else {
            ReserveDao::Hidden
        });
    }
    // 旧版撤权归档会删除 claims。按同一对象键补查既有账本，严禁同题或同审批换 ID 重投。
    // 已有 ID 的幂等回读仍优先，已确定未发及原属主主动确认未知不在此列。
    if let Some(key) = new.occupancy_key {
        let archived: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM opencode_native_actions
               WHERE session_id=?1 AND state='unknown_confirmed' AND reason_code=?2
                 AND operation=?3 AND occupancy_key=?4)",
            params![
                new.target.session_id,
                REVOKED_OWNER_ARCHIVED,
                new.operation,
                key
            ],
            |row| row.get(0),
        )?;
        if archived {
            return Ok(ReserveDao::Conflict);
        }
    }
    let writer = crate::services::opencode_native::actions::process_epoch();
    tx.execute(
        "INSERT INTO opencode_native_actions (action_id, device_id, session_id, service_id, \
         runtime_pid, runtime_started_at_ms, directory, operation, request_key, payload_sha256, \
         occupancy_key, state, created_at, updated_at, windows_send_binding, \
         capability_revision, object_revision, window_scope_revision, window_scope_version, reserve_writer_v1, reserve_gap_v1) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'not_sent', ?12, ?12, ?13, ?14, ?15, ?16, ?17, ?18, (SELECT validity_gap FROM remote_devices WHERE id=?2))",
        params![
            new.action_id,
            new.device_id,
            new.target.session_id,
            new.target.runtime.service_id,
            i64::from(new.target.runtime.pid),
            new.target.runtime.started_at_ms,
            directory_of(new.target),
            new.operation,
            new.request_key,
            new.payload_sha256,
            new.occupancy_key,
            now_ms,
            windows_send_binding,
            capability_revision,
            object_revision,
            window_scope_revision,
            window_scope_revision.map(|_|1),
            writer,
        ],
    )?;
    if let Some((scope, version)) = scope {
        let inserted = tx.execute(
            "INSERT INTO opencode_windows_queue_actions(action_id,scope,route_version)
            SELECT ?1,scope,?3 FROM opencode_windows_queue_scopes WHERE scope=?2",
            params![new.action_id, scope, version],
        )?;
        if inserted != 1 {
            return Ok(ReserveDao::Conflict);
        }
    }
    // 跨通道仲裁：legacy 已占该身份时拒绝原生登记；否则登记 native 归属。
    let arbitration_owner: Option<String> = tx
        .query_row(
            "SELECT channel FROM main.opencode_action_arbitration              WHERE device_id = ?1 AND session_id = ?2 AND action_id = ?3",
            params![new.device_id, new.target.session_id, new.action_id],
            |row| row.get(0),
        )
        .optional()?;
    if arbitration_owner.as_deref() == Some("legacy") {
        return Ok(ReserveDao::Conflict);
    }
    tx.execute(
        "INSERT INTO main.opencode_action_arbitration          (device_id, session_id, action_id, channel, payload_hash, state, created_at)          VALUES (?1, ?2, ?3, 'native', ?4, 'reserved', ?5) ON CONFLICT DO NOTHING",
        params![
            new.device_id,
            new.target.session_id,
            new.action_id,
            new.payload_sha256,
            now_ms
        ],
    )?;
    if let Some(occupancy_key) = new.occupancy_key {
        let inserted = tx.execute(
            "INSERT INTO opencode_native_claims (occupancy_key, action_id, session_id, \
             created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4) ON CONFLICT DO NOTHING",
            params![occupancy_key, new.action_id, new.target.session_id, now_ms],
        )?;
        if inserted == 0 {
            // 该未决请求已有活占用：整事务回滚（动作行不落地）
            return Ok(ReserveDao::Conflict);
        }
    }
    // 在作用域、仲裁及占用写完后复核，触发器抑制或改写不能留下身份不明的新行。
    let intact: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.opencode_native_actions
          WHERE action_id=?1 AND device_id=?2 AND reserve_writer_v1 IS ?3
            AND reserve_gap_v1 IS (SELECT validity_gap FROM remote_devices WHERE id=?2)
            AND state='not_sent' AND dispatch_epoch IS NULL AND reason_code IS NULL)",
        params![new.action_id, new.device_id, writer],
        |r| r.get(0),
    )?;
    if !intact {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(ReserveDao::New)
}

// ============================================================
// claim：把「可能已发出」持久化的唯一入口
// ============================================================

/// CAS not_sent/queued → dispatching（同事务检查暂停、FIFO 并销毁待发载荷）。**必须在任何网络写之前提交**：提交成功
/// 意味着此后无论进程崩溃还是超时，该动作都不能再派发一次。
///
/// 两个额外门槛：
/// * `reason_code IS NULL` —— 已被 `finish(NotSent)` 放弃的动作是**墓碑**，绝不再给写出权
///   （send/retract 没有占用行可依赖，墓碑只能靠这一条表达）；
/// * 带占用的动作还要求占用仍由自己持有（`opencode_native_claims` 同键同行）。
///
/// `epoch` 是本次进程代次，落进 `dispatch_epoch`：重启恢复据此只收敛**上一次进程**的
/// 在飞行，同进程内再构造的 store 不会把在飞动作改成 unconfirmed。
pub(crate) fn claim_action_conn(
    conn: &Connection,
    action_id: &str,
    epoch: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let claimed = claim_action_in_transaction(&tx, action_id, epoch, now_ms)?;
    tx.commit()?;
    Ok(claimed)
}

/// 仅供已有事务的本地控制使用；与网络派发共用唯一 claim 判据。
pub(crate) fn claim_action_in_transaction(
    conn: &Connection,
    action_id: &str,
    epoch: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    claim_action_impl(conn, action_id, epoch, now_ms, None, None, false, false)
}

/// G1 窗口 CAS 期望值（回声验证产物）：派发前验证锁定的窗口身份（pid/boot）+
/// 验证完成时刻的路由版本。最终派发事务里与伴表当前值**全条件**比对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExpectedWindow {
    pub window_pid: i64,
    pub window_boot: Option<String>,
    pub route_version: i64,
}

/// Windows 写权固定为一次选择的完整窗键和目标；旧 SID 守卫继续供非 Windows 使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExpectedWindowsWindow {
    pub key: super::opencode_windows_window_routes::RouteKey,
    pub route_version: i64,
    pub target: crate::services::opencode_native::types::NativeTarget,
    pub service_creation: i64,
    pub address: String,
    pub location: String,
    pub project_id: String,
}

impl ExpectedWindowsWindow {
    pub(crate) fn is_complete(&self) -> bool {
        self.key.session_id == self.target.session_id
            && !self.key.session_id.is_empty()
            && !self.key.window_identity.is_empty()
            && self.key.window_pid > 0
            && self.key.window_creation > 0
            && !self.key.window_boot.is_empty()
            && self.route_version > 0
            && !self.target.runtime.service_id.is_empty()
            && self.target.runtime.pid > 0
            && self.target.runtime.started_at_ms > 0
            && !self.target.directory.as_os_str().is_empty()
            && self.service_creation > 0
            && !self.address.is_empty()
            && !self.location.is_empty()
            && !self.project_id.is_empty()
    }
}

/// 与动作 UPDATE 关联的逐窗谓词。参数从 `first` 起连续排列；调用方必须在同一
/// 事务内传入一次选择的证据，缺证或数据库错误均 fail closed。
pub(crate) fn windows_window_guard_sql(first: usize) -> String {
    let p = |offset: usize| first + offset;
    format!(
        "AND EXISTS (SELECT 1 FROM main.opencode_windows_window_routes w \
         WHERE w.session_id=opencode_native_actions.session_id \
         AND w.directory=opencode_native_actions.directory \
         AND w.service_id=opencode_native_actions.service_id \
         AND w.runtime_pid=opencode_native_actions.runtime_pid \
         AND w.runtime_started_at_ms=opencode_native_actions.runtime_started_at_ms \
         AND w.session_id=?{} AND w.window_identity=?{} AND w.window_pid=?{} \
         AND w.window_creation=?{} AND w.window_boot=?{} AND w.route_version=?{} \
         AND w.route_state='active' AND w.service_id=?{} AND w.runtime_pid=?{} \
         AND w.runtime_started_at_ms=?{} AND w.service_creation=?{} \
         AND w.directory=?{} AND w.normalized_address=?{} AND w.location=?{} \
         AND w.project_id=?{})",
        p(0),
        p(1),
        p(2),
        p(3),
        p(4),
        p(5),
        p(6),
        p(7),
        p(8),
        p(9),
        p(10),
        p(11),
        p(12),
        p(13)
    )
}

/// 参数顺序与 `windows_window_guard_sql` 一致；旧 scope 不重新编码或提升。
pub(crate) fn windows_window_guard_values(
    expected: &ExpectedWindowsWindow,
) -> Vec<rusqlite::types::Value> {
    use rusqlite::types::Value;
    vec![
        Value::Text(expected.key.session_id.clone()),
        Value::Text(expected.key.window_identity.clone()),
        Value::Integer(expected.key.window_pid),
        Value::Integer(expected.key.window_creation),
        Value::Text(expected.key.window_boot.clone()),
        Value::Integer(expected.route_version),
        Value::Text(expected.target.runtime.service_id.clone()),
        Value::Integer(i64::from(expected.target.runtime.pid)),
        Value::Integer(expected.target.runtime.started_at_ms),
        Value::Integer(expected.service_creation),
        Value::Text(expected.target.directory.to_string_lossy().into_owned()),
        Value::Text(expected.address.clone()),
        Value::Text(expected.location.clone()),
        Value::Text(expected.project_id.clone()),
    ]
}

/// UPDATE 落空后的只读归因使用完全相同的窗键、目标和版本。
pub(crate) fn windows_window_identity_matches_conn(
    conn: &Connection,
    action_id: &str,
    expected: &ExpectedWindowsWindow,
) -> rusqlite::Result<bool> {
    if !expected.is_complete() {
        return Ok(false);
    }
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE action_id=?1 {})",
        windows_window_guard_sql(2)
    );
    let mut values = vec![rusqlite::types::Value::Text(action_id.to_owned())];
    values.extend(windows_window_guard_values(expected));
    conn.query_row(&sql, rusqlite::params_from_iter(values), |row| row.get(0))
}

/// H1：窗口 CAS 追加谓词的唯一文本源（G1 最终 claim 与 H1 队列入队事务共用同一份
/// 语义，不建第二套判定）。作用于 `opencode_native_actions` 行上的 UPDATE：路由行
/// 必须仍 `active` 且 `route_version` 全等；伴表行 (session_id, directory) 的窗口
/// 三元组与验证产物全等（`window_boot` 用 IS 比较，NULL 安全）。参数位由调用方
/// 注入（claim 用 4/5/6，入队 UPDATE 用 5/6/7）。伴表缺失/读取失败经 SQL 错误
/// 原样传播（fail-closed：不得把读失败冒充「不匹配」或「无绑定」）。
pub(crate) fn window_guard_sql(
    route_version_param: usize,
    window_pid_param: usize,
    window_boot_param: usize,
) -> String {
    format!(
        "AND EXISTS (SELECT 1 FROM opencode_native_routes r \
         WHERE r.session_id = opencode_native_actions.session_id \
           AND r.route_state = '{ROUTE_ACTIVE}' AND r.route_version = ?{route_version_param}) \
         AND EXISTS (SELECT 1 FROM opencode_native_pinned_windows p \
             WHERE p.session_id = opencode_native_actions.session_id \
               AND p.directory = opencode_native_actions.directory \
               AND p.window_pid = ?{window_pid_param} AND p.window_boot IS ?{window_boot_param})"
    )
}

/// G1/H1 共用的「窗口身份仍与验证产物全等」只读复核（在调用方事务内执行，与同
/// 事务 UPDATE 同快照）：路由行仍 `active` 且版本全等，且伴表行窗口三元组全等。
/// 用途 = claim/入队 UPDATE 落空（rows==0）后的二分——仍全等 ⇒ 输给并发派发者；
/// 不全等 ⇒ 窗口 CAS 拒绝（调用方定 `OC_ROUTE_WINDOW_MISMATCH`）。读失败原样传播。
pub(crate) fn window_identity_matches_conn(
    conn: &Connection,
    session_id: &str,
    expected: &ExpectedWindow,
) -> rusqlite::Result<bool> {
    let route_matches: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM opencode_native_routes \
         WHERE session_id = ?1 AND route_state = ?2 AND route_version = ?3)",
        params![session_id, ROUTE_ACTIVE, expected.route_version],
        |r| r.get(0),
    )?;
    let pin_matches: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM opencode_native_pinned_windows \
         WHERE session_id = ?1 AND window_pid = ?2 AND window_boot IS ?3)",
        params![session_id, expected.window_pid, expected.window_boot],
        |r| r.get(0),
    )?;
    Ok(route_matches && pin_matches)
}

/// G1：带窗口 CAS 的 claim 变体——在既有 claim 判据上追加「伴表窗口身份全条件
/// 匹配」：当前路由行（`active` 且 `route_version` 与验证时全等）与伴表行
/// (session_id, directory) 的 `window_pid`/`window_boot` 与回声验证产物全等；
/// 任一不全等 ⇒ UPDATE 落空（rows==0，零写拒绝，由调用方定拒绝码）。伴表缺失/
/// 读取失败经 SQL 错误原样传播（fail-closed：不得把读失败冒充「不匹配」或
/// 「无绑定」——那正是 F12/P1 复审的授权漏洞面）。
pub(crate) fn claim_action_with_window_in_transaction(
    conn: &Connection,
    action_id: &str,
    epoch: &str,
    now_ms: i64,
    expected: &ExpectedWindow,
) -> rusqlite::Result<bool> {
    claim_action_impl(
        conn,
        action_id,
        epoch,
        now_ms,
        Some(expected),
        None,
        false,
        false,
    )
}

/// 可重试的队列原因只在通过最终派发检查并实际认领时随状态清除。
pub(crate) fn claim_dispatch_in_transaction(
    conn: &Connection,
    action_id: &str,
    epoch: &str,
    now_ms: i64,
    expected: Option<&ExpectedWindow>,
    scoped: bool,
) -> rusqlite::Result<bool> {
    claim_action_impl(conn, action_id, epoch, now_ms, expected, None, scoped, true)
}

/// Windows 使用完整窗键；守卫和 claim 在同一个 UPDATE 中执行。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn claim_dispatch_windows_in_transaction(
    conn: &Connection,
    action_id: &str,
    epoch: &str,
    now_ms: i64,
    expected: &ExpectedWindowsWindow,
) -> rusqlite::Result<bool> {
    if !expected.is_complete() {
        return Ok(false);
    }
    claim_action_impl(
        conn,
        action_id,
        epoch,
        now_ms,
        None,
        Some(expected),
        true,
        true,
    )
}

/// claim 的唯一实现体：`expected_window = None` 与原 [`claim_action_in_transaction`]
/// 逐字同判据；`Some` 时在 WHERE 追加窗口 CAS 子查询（一次语句内完成「窗口比对 +
/// 取得写权」，SQLite 单写者下无中间窗口）。
#[allow(
    clippy::too_many_arguments,
    reason = "授权、目标和事务锚点独立传入，避免在校验前丢失或混用。"
)]
fn claim_action_impl(
    conn: &Connection,
    action_id: &str,
    epoch: &str,
    now_ms: i64,
    expected_window: Option<&ExpectedWindow>,
    expected_windows: Option<&ExpectedWindowsWindow>,
    scoped: bool,
    retry_queued: bool,
) -> rusqlite::Result<bool> {
    let sql = format!(
        "UPDATE opencode_native_actions SET state = 'dispatching', dispatch_epoch = ?3,
         updated_at = ?2, reason_code = NULL
         WHERE {}{}",
        claim_where_fragment(
            scoped,
            retry_queued,
            // 写路径永远不忽略队列节奏：暂停与 FIFO 前序都是 claim 的硬条件。
            false,
            expected_window.map(|_| (4, 5, 6)),
        ),
        expected_windows
            .map(|_| windows_window_guard_sql(4))
            .unwrap_or_default()
    );
    let n = if let Some(expected) = expected_windows {
        use rusqlite::types::Value;
        let mut values = vec![
            Value::Text(action_id.to_owned()),
            Value::Integer(now_ms),
            Value::Text(epoch.to_owned()),
        ];
        values.extend(windows_window_guard_values(expected));
        conn.execute(&sql, rusqlite::params_from_iter(values))?
    } else if let Some(expected) = expected_window {
        conn.execute(
            &sql,
            params![
                action_id,
                now_ms,
                epoch,
                expected.route_version,
                expected.window_pid,
                expected.window_boot
            ],
        )?
    } else {
        conn.execute(&sql, params![action_id, now_ms, epoch])?
    };
    if n > 0 {
        conn.execute(
            "UPDATE opencode_outbox SET command_json=NULL WHERE action_id=?1",
            [action_id],
        )?;
        if !scoped {
            conn.execute("UPDATE opencode_outbox_targets SET revision=revision+1 WHERE EXISTS (SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a ON a.action_id=o.action_id AND a.session_id=o.session_id WHERE o.action_id=?1 AND a.session_id=opencode_outbox_targets.session_id AND a.directory=opencode_outbox_targets.directory)", [action_id])?;
        }
        // 派发前持久认领：同步推进跨通道仲裁，旧路不会再取得同一 actionId。
        conn.execute(
            "UPDATE main.opencode_action_arbitration SET state = 'dispatching'              WHERE action_id = ?1 AND channel = 'native' AND state = 'reserved'",
            [action_id],
        )?;
    }
    Ok(n > 0)
}

/// claim UPDATE 的 **WHERE 判据唯一文本源**：[`claim_action_impl`]（写权）与
/// [`rebind_claim_block_in_transaction`]（claim 落空后的只读归因）共用，杜绝两处
/// 判据分叉。
///
/// `ignore_queue_pacing` = true 时把「队列暂停」与「FIFO 前序」两个分句换成不作
/// 队列节奏限制的等价形态（载荷在案、目标行/作用域行存在、迁移标记仍在）——
/// **只允许只读归因使用**；写路径永远传 false。
///
/// `window_params` = 窗口 CAS 三个参数的占位序号（写路径 4/5/6；只读归因从 ?2
/// 起编号，避免为未使用的 ?2/?3 造洞）。
fn claim_where_fragment(
    scoped: bool,
    retry_queued: bool,
    ignore_queue_pacing: bool,
    window_params: Option<(usize, usize, usize)>,
) -> String {
    let queue_gate = match (scoped, ignore_queue_pacing) {
        (true, false) => {
            "AND EXISTS (SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id=?1)
         AND (state <> 'queued' OR EXISTS (
             SELECT 1 FROM opencode_outbox o JOIN opencode_windows_queue_actions x ON x.action_id=o.action_id
             JOIN opencode_windows_queue_scopes t ON t.scope=x.scope
             WHERE o.action_id=?1 AND o.session_id=opencode_native_actions.session_id
               AND o.command_json IS NOT NULL AND t.paused=0
               AND NOT EXISTS (SELECT 1 FROM opencode_outbox earlier
                 JOIN opencode_windows_queue_actions ex ON ex.action_id=earlier.action_id AND ex.scope=x.scope AND ex.route_version IS x.route_version
                 JOIN opencode_native_actions a ON a.action_id=earlier.action_id AND a.session_id=earlier.session_id
                 WHERE earlier.session_id=o.session_id AND earlier.seq<o.seq AND a.state IN ('queued','dispatching'))))"
        }
        // 只读归因形态：保留作用域行与载荷在场，去掉暂停与 FIFO 前序。
        (true, true) => {
            "AND EXISTS (SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id=?1)
         AND (state <> 'queued' OR EXISTS (
             SELECT 1 FROM opencode_outbox o JOIN opencode_windows_queue_actions x ON x.action_id=o.action_id
             JOIN opencode_windows_queue_scopes t ON t.scope=x.scope
             WHERE o.action_id=?1 AND o.session_id=opencode_native_actions.session_id
               AND o.command_json IS NOT NULL))"
        }
        (false, false) => {
            "         AND (state <> 'queued' OR (
             EXISTS (SELECT 1 FROM settings WHERE key='opencode.outbox_target_schema_version' AND value='1')
             AND EXISTS (SELECT 1 FROM opencode_outbox o
                 JOIN opencode_outbox_targets t ON t.session_id=o.session_id AND t.directory=opencode_native_actions.directory
                 WHERE o.action_id=?1 AND o.session_id=opencode_native_actions.session_id
                   AND o.command_json IS NOT NULL AND t.paused=0)))
         AND NOT EXISTS (SELECT 1 FROM opencode_outbox current
             JOIN opencode_outbox earlier ON earlier.session_id=current.session_id AND earlier.seq<current.seq
             JOIN opencode_native_actions a ON a.action_id=earlier.action_id AND a.session_id=earlier.session_id
             WHERE current.action_id=?1 AND a.directory=opencode_native_actions.directory
               AND a.state IN ('queued','dispatching'))"
        }
        // 只读归因形态：保留迁移标记、目标行与载荷在场，去掉暂停与 FIFO 前序。
        (false, true) => {
            "         AND (state <> 'queued' OR (
             EXISTS (SELECT 1 FROM settings WHERE key='opencode.outbox_target_schema_version' AND value='1')
             AND EXISTS (SELECT 1 FROM opencode_outbox o
                 JOIN opencode_outbox_targets t ON t.session_id=o.session_id AND t.directory=opencode_native_actions.directory
                 WHERE o.action_id=?1 AND o.session_id=opencode_native_actions.session_id
                   AND o.command_json IS NOT NULL)))"
        }
    };
    let reason_gate = if retry_queued {
        use crate::services::opencode_native::types::codes::{
            OC_ROUTE_WINDOW_MISMATCH, OC_WINDOW_SCOPE_SHARED,
        };
        format!("AND (reason_code IS NULL OR (state='queued' AND reason_code NOT IN ('{OC_ROUTE_WINDOW_MISMATCH}', '{OC_WINDOW_SCOPE_SHARED}')))")
    } else {
        "AND reason_code IS NULL".to_owned()
    };
    format!(
        "action_id = ?1 AND state IN ('not_sent','queued') {reason_gate}
         {queue_gate}
         AND (occupancy_key IS NULL OR EXISTS (SELECT 1 FROM opencode_native_claims c
              WHERE c.occupancy_key = opencode_native_actions.occupancy_key
              AND c.action_id = opencode_native_actions.action_id)){}",
        window_params
            .map(|(version, pid, boot)| window_guard_sql(version, pid, boot))
            .unwrap_or_default()
    )
}

/// 重绑替换的 `claim` 未成立时的只读归因（C 裁决 2026-12-03）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RebindClaimBlock {
    /// **只**因队列节奏未放行：前有 FIFO 未空的排队/在飞行，或队列（目标/作用域）
    /// 处于暂停。两者都不是拒绝面——替换行照常提交为 `queued` 落队尾，旧行墓碑化，
    /// 由后台按 seq 顺序先送前序（先 B 后 R）。
    QueuePacing,
    /// 窗口 CAS 不匹配（路由非 active / 版本不符 / 完整窗 pin 不符）：真实拒绝面，
    /// 调用方必须整体回滚并按换窗拒绝报码。
    WindowMismatch,
    /// 其它真实拒绝面：行已被并发认领或已成终态、原因门、占用、载荷或迁移形态
    /// 缺失、以及**谓词成立但 UPDATE 未生效**（触发器抑制/未知写入面）等。调用方
    /// 必须整体回滚。
    Other,
}

/// **claim 落空归因的直接节奏证据**（只读、零写）：把「队列节奏放行条件」当数据
/// 读取，而不是只凭谓词命中推断——
/// * claim 目标行确为 `queued`（非 queued 行根本走不到节奏门）；
/// * 该行的队列作用域处于暂停（scoped：`opencode_windows_queue_scopes`；
///   非 scoped：`opencode_outbox_targets` 的 `paused`），或同作用域存在 `seq`
///   更小且 `state IN ('queued','dispatching')` 的前序行（scoped 还要求同
///   `route_version`）——关联口径与 [`claim_where_fragment`] 的节奏分句逐字一致。
///
/// **调用时机是正确性的一部分**（复审 Major 3）：归因用证据必须由调用方在
/// [`claim_dispatch_in_transaction`]（claim UPDATE）**之前**、**同一事务内**
/// 捕获并保存布尔值。claim UPDATE 可能被 BEFORE UPDATE 触发器抑制（`rows==0`）
/// 而触发器在该次写入期间先改动了暂停/前序状态；失败后再重读会把这些触发器
/// 副作用当成「只输在队列节奏」，从而把替换行错误提交为 `queued`。UPDATE 之前
/// 的读取不会看到该次 UPDATE 自身的副作用。
pub(crate) fn claim_pacing_evidence_conn(
    conn: &Connection,
    action_id: &str,
    scoped: bool,
) -> rusqlite::Result<bool> {
    let sql = if scoped {
        "SELECT EXISTS(
             SELECT 1 FROM opencode_native_actions r
             JOIN opencode_outbox o ON o.action_id=r.action_id AND o.session_id=r.session_id
             JOIN opencode_windows_queue_actions x ON x.action_id=o.action_id
             JOIN opencode_windows_queue_scopes t ON t.scope=x.scope
             WHERE r.action_id=?1 AND r.state='queued' AND o.command_json IS NOT NULL
               AND (t.paused=1 OR EXISTS (
                 SELECT 1 FROM opencode_outbox earlier
                 JOIN opencode_windows_queue_actions ex ON ex.action_id=earlier.action_id
                   AND ex.scope=x.scope AND ex.route_version IS x.route_version
                 JOIN opencode_native_actions a ON a.action_id=earlier.action_id
                   AND a.session_id=earlier.session_id
                 WHERE earlier.session_id=o.session_id AND earlier.seq<o.seq
                   AND a.state IN ('queued','dispatching'))))"
    } else {
        "SELECT EXISTS(
             SELECT 1 FROM opencode_native_actions r
             JOIN opencode_outbox o ON o.action_id=r.action_id AND o.session_id=r.session_id
             WHERE r.action_id=?1 AND r.state='queued' AND o.command_json IS NOT NULL
               AND (EXISTS (SELECT 1 FROM opencode_outbox_targets t
                     WHERE t.session_id=o.session_id AND t.directory=r.directory
                       AND t.paused=1)
                 OR EXISTS (
                   SELECT 1 FROM opencode_outbox earlier
                   JOIN opencode_native_actions a ON a.action_id=earlier.action_id
                     AND a.session_id=earlier.session_id
                   WHERE earlier.session_id=o.session_id AND earlier.seq<o.seq
                     AND a.directory=r.directory
                     AND a.state IN ('queued','dispatching'))))"
    };
    conn.query_row(sql, params![action_id], |row| row.get::<_, bool>(0))
}

/// **重绑替换 claim 落空后的只读归因**：判据与 claim UPDATE 共用
/// [`claim_where_fragment`]，不另建第二套授权判定。
///
/// 判据分层（与 claim UPDATE 同一 `claim_where_fragment`，只做**收窄**不做放宽）：
/// 1. 去掉队列节奏（暂停/FIFO 前序）、保留窗口守卫 ⇒ 命中 = 其余条件全成立；
///    **再**并入调用方在 claim UPDATE **之前**、同一事务内捕获的节奏证据
///    （`pacing_evidence_before`，见 [`claim_pacing_evidence_conn`] 的调用时机
///    纪律）⇒ 两者同时成立才归为队列节奏。谓词成立但预捕获证据为假（如触发器
///    抑制 UPDATE 并顺手改了暂停状态）归 `Other`——不得把「其余条件在案」冒充
///    「只输在节奏」，也不得拿 claim 失败后重读到的状态当证据；
/// 2. 第 1 步未命中时整个去掉窗口守卫 ⇒ 命中 = 窗口 CAS 是唯一未成立的其余条件，
///    归为换窗拒绝；
/// 3. 都不命中 ⇒ 其它真实拒绝面（并发认领/终态/原因门/占用/载荷或迁移形态缺失）。
///
/// 第 2 步的命中同样可能是「窗口 + 队列节奏之外还有别的失败项」的组合形态，但它
/// 与 `WindowMismatch` 走同一条整体回滚，只影响对外报码，不影响授权面。
///
/// 只读、零写；只允许在 claim 已确认落空（`claim_dispatch_in_transaction` 返回
/// `false`）之后调用，**绝不参与授权**。`pacing_evidence_before` 必须早于该次
/// claim UPDATE 捕获（不得在此函数内重读）。
pub(crate) fn rebind_claim_block_in_transaction(
    conn: &Connection,
    action_id: &str,
    expected: Option<&ExpectedWindow>,
    scoped: bool,
    pacing_evidence_before: bool,
) -> rusqlite::Result<RebindClaimBlock> {
    // 去掉队列节奏后的同一判据：命中 = 其余条件全部成立；但**不等于** claim 的落空
    // 原因就是节奏——UPDATE 被触发器抑制时完整谓词同样成立。
    let pacing_ignored = claim_where_fragment(scoped, true, true, expected.map(|_| (2, 3, 4)));
    let sql =
        format!("SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE {pacing_ignored})");
    let rest_holds = match expected {
        Some(expected) => conn.query_row(
            &sql,
            params![
                action_id,
                expected.route_version,
                expected.window_pid,
                expected.window_boot
            ],
            |row| row.get::<_, bool>(0),
        )?,
        None => conn.query_row(&sql, params![action_id], |row| row.get::<_, bool>(0))?,
    };
    if rest_holds {
        // 只有**UPDATE 前捕获的**直接节奏证据与其余条件同时成立，才允许按「只输在
        // 队列节奏」提交替换行；否则是「谓词成立但写入未生效」的真实拒绝面
        //（触发器抑制/未知），必须整体回滚，不得冒充 QueuePacing。
        return Ok(if pacing_evidence_before {
            RebindClaimBlock::QueuePacing
        } else {
            RebindClaimBlock::Other
        });
    }
    // 未带窗口 CAS 的派发没有窗口条件，剩余失败即其它真实拒绝面。
    if expected.is_none() {
        return Ok(RebindClaimBlock::Other);
    }
    // 再忽略窗口守卫二分：命中 ⇒ 窗口是唯一未成立的其余条件。
    let no_window = claim_where_fragment(scoped, true, true, None);
    let sql = format!("SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE {no_window})");
    let without_window_holds =
        conn.query_row(&sql, params![action_id], |row| row.get::<_, bool>(0))?;
    Ok(if without_window_holds {
        RebindClaimBlock::WindowMismatch
    } else {
        RebindClaimBlock::Other
    })
}

/// **Windows 重绑替换 claim 落空后的只读归因**：与
/// [`rebind_claim_block_in_transaction`] 同一分层，只把窗口守卫换成逐窗完整键 +
/// 版本 + active + 目标范围（[`windows_window_guard_sql`]），与
/// [`claim_dispatch_windows_in_transaction`] 共用同一份判据文本。
///
/// 只读、零写；只允许在 claim 已确认落空之后调用，**绝不参与授权**。
/// `pacing_evidence_before` 必须早于该次 claim UPDATE 捕获（不得在此函数内重读）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn rebind_claim_block_windows_in_transaction(
    conn: &Connection,
    action_id: &str,
    expected: &ExpectedWindowsWindow,
    pacing_evidence_before: bool,
) -> rusqlite::Result<RebindClaimBlock> {
    if !expected.is_complete() {
        return Ok(RebindClaimBlock::Other);
    }
    // 去掉队列节奏、保留逐窗守卫：命中 = 其余条件全部成立（不等于是节奏原因）。
    let pacing_ignored = format!(
        "{} {}",
        claim_where_fragment(true, true, true, None),
        windows_window_guard_sql(2)
    );
    let sql =
        format!("SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE {pacing_ignored})");
    let mut values = vec![rusqlite::types::Value::Text(action_id.to_owned())];
    values.extend(windows_window_guard_values(expected));
    let rest_holds: bool =
        conn.query_row(&sql, rusqlite::params_from_iter(values), |row| row.get(0))?;
    if rest_holds {
        // 只有 UPDATE 前捕获的直接节奏证据与其余条件同时成立，才允许按「只输在
        // 队列节奏」提交替换行；否则是「谓词成立但写入未生效」的真实拒绝面。
        return Ok(if pacing_evidence_before {
            RebindClaimBlock::QueuePacing
        } else {
            RebindClaimBlock::Other
        });
    }
    // 再整个去掉逐窗守卫二分：命中 ⇒ 窗口 CAS 是唯一未成立的其余条件。
    let no_window = claim_where_fragment(true, true, true, None);
    let sql = format!("SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE {no_window})");
    let without_window_holds: bool = conn.query_row(&sql, params![action_id], |row| row.get(0))?;
    Ok(if without_window_holds {
        RebindClaimBlock::WindowMismatch
    } else {
        RebindClaimBlock::Other
    })
}

// ============================================================
// finish：终态落账 + 占用结算
// ============================================================

/// [`finish_action_conn`] 的结果
#[derive(Debug)]
pub(crate) enum FinishDao {
    NotFound,
    /// 非法转移（终态改写、未取得写出权、Confirmed 缺原生 id、NotAccepted 缺证据）
    Illegal,
    /// 结论已落账，或已持有完全相同的未知结论（幂等成功，不写入）。
    Applied,
}

/// 状态机唯一裁决处（`reason` 参与判定：`NotSent` 必须有放弃理由，`NotAccepted` 必须携带
/// 整份未生效证据）
fn transition_allowed(
    from: ActionState,
    to: ActionState,
    native_id: Option<&str>,
    reason: Option<&str>,
) -> bool {
    use ActionState::*;
    match (from, to) {
        // 放弃：只在从未派发时成立（dispatching 之后不得回退成「未发出」），且**必须带理由**——
        // 没有理由就写不下墓碑，行会永远既「可 claim」又「算未决」（等于没放弃）。
        (NotSent | Queued, NotSent) => reason.is_some(),
        // 显式运维作废（评审 Blocker 2）：只认证据词 `UNVERIFIABLE_GENERATION`——
        // 换代后旧行永远无法再核对，只能由用户显式决定放弃并留下专用碑文；
        // 自动路径（崩溃恢复、只读核对、派发前复核）一律走不到这一臂。
        (Dispatching | Acknowledged | Unconfirmed, NotSent) => {
            reason == Some(UNVERIFIABLE_GENERATION)
        }
        // 用户显式确认终态未知（patch3 D2）：死代际的 acknowledged/unconfirmed 行没有
        // 任何用户可达出口时，允许用户显式确认「结果最终未知、本端不再等待」——账本
        // 判定保持未知（unknown_confirmed 不冒充 not_sent/任何定案）。只认审计词
        // `USER_CONFIRMED_UNKNOWN`（属主设备 + updated_at 由调用方与行自身提供），
        // 自动路径绝不使用；`dispatching` 不在此臂（在飞行有自己的恢复/核对收敛）。
        (Acknowledged | Unconfirmed, UnknownConfirmed) => reason == Some(USER_CONFIRMED_UNKNOWN),
        // 派发后的一次落账
        (Dispatching, Acknowledged | Unconfirmed | Settled) => true,
        // 强关联证据成立（原生 message/请求 id）才允许 Confirmed
        (Dispatching | Acknowledged | Unconfirmed, Confirmed) => native_id.is_some(),
        (Acknowledged, Unconfirmed | Settled) => true,
        // 丢回执后只读核对读到「已在 inbox」：Unknown 可以收敛为 Acknowledged（R3 建议项），
        // 但那只是「已入队」不是「已投递」，必须带原生 id、且不释放占用/未决保护。
        (Unconfirmed, Acknowledged) => native_id.is_some(),
        // 只读核对后收敛未知结果
        (Unconfirmed, Settled) => true,
        // 只读核对重读同一结论：允许用最新理由刷新 `Unconfirmed`（状态不变、占用不动）。
        // 必须带理由，避免把已有理由擦成 NULL；`Dispatching` 的收敛走上一个臂。
        (Unconfirmed, Unconfirmed) => reason.is_some(),
        // 明确拒绝：必须证明整份请求未生效（400 + 金样），否则只能记 Unconfirmed。
        // Unconfirmed 也允许走这一条，**但同样只认证据词**：崩溃后占用不会永远锁死一个
        // 仍在 pending 的表单；没有证据就只能保持 Unconfirmed（占用不释放、不可重发）。
        (Dispatching | Unconfirmed, NotAccepted) => reason == Some(NOT_ACCEPTED_EVIDENCE),
        _ => false,
    }
}

/// T4（A04）：写入动作行观测到的修订号（仅填空或同值写入，绝不改写状态/占用）。
#[cfg(test)]
pub(crate) fn record_revisions_conn(
    conn: &Connection,
    action_id: &str,
    capability_revision: Option<&str>,
    object_revision: Option<&str>,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE opencode_native_actions \
         SET capability_revision = COALESCE(capability_revision, ?2), \
             object_revision = COALESCE(object_revision, ?3) \
         WHERE action_id = ?1",
        params![action_id, capability_revision, object_revision],
    )
}

/// T4（A04）：读取动作行记录的修订号证据。
pub(crate) fn get_revisions_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<(Option<String>, Option<String>)>> {
    conn.query_row(
        "SELECT capability_revision, object_revision FROM opencode_native_actions WHERE action_id = ?1",
        params![action_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

/// 落账结论 + 同事务结算占用。
///
/// `(Unconfirmed, Unconfirmed)` 同态刷新保留占用；原因与有效原生 ID 均未变时，
/// 幂等返回成功，不推进时间戳或队列修订。
///
/// 占用只在三种情形释放（其余结论保留占用行：原请求的结论未确定或已定案，都不允许
/// 第二个动作挤进同一个待答表单/审批）：
///
/// * 目标状态 `NotSent`：放弃且从未派发（零请求，占用不该继续堵住用户重试）。
///   该状态是**墓碑**：`reason_code` 落库后本行动作永久不可再 claim；**因此
///   `finish(NotSent, None, None)` 一律拒绝**（`OC_ACTION_STATE`）——没写碑就不算放弃，
///   否则行会一直既「可 claim」又「算未决」；
/// * 目标状态 `NotAccepted`：[`transition_allowed`] 已要求整份未生效证据。
/// * 目标状态 `UnknownConfirmed`（patch3 D2）：用户显式确认「结果最终未知、本端不再
///   等待」的归档态——与墓碑同理由释放占用（新动作可以重新进入同一待答请求），但
///   **账本判定保持未知**（不冒充 not_sent / 任何定案）。
///
/// **`reason` 同时是两种语义的唯一载体**（计划固定了本函数签名，没有独立证据参数）：
/// 对 `NotSent` 它是墓碑碑文（证明「这是被放弃的旧动作，用户新尝试必须换新 actionId」）；
/// 对 `NotAccepted` 它必须是 [`NOT_ACCEPTED_EVIDENCE`]，即调用方已用权威回读证明整份
/// 请求未生效（任务 0 金样式 400）。传这个标记却没有那份回读，等于在账本里写入一个
/// **伪造终态**——它会让一个仍在 pending 的待答项被后来的动作占用，并把真实结果掩盖成
/// 「已拒绝」。任务 7 只允许从金样式证明过的 400 走到这里，其余一律 `Unconfirmed`。
pub(crate) fn finish_action_conn(
    conn: &Connection,
    action_id: &str,
    target: ActionState,
    native_id: Option<&str>,
    reason: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<FinishDao> {
    let tx = conn.unchecked_transaction()?;
    let outcome = apply_finish_conn(&tx, action_id, target, native_id, reason, now_ms)?;
    if matches!(outcome, FinishDao::Applied) {
        tx.commit()?;
    }
    // NotFound/Illegal 时零写入；不提交即等价于回滚。
    Ok(outcome)
}

/// 核对与撤权归档共用，缺失、冲突与唯一共同认领分开处理。
pub(crate) enum PriorityAssociation {
    Invalid,
    Pair {
        original: String,
        control: String,
        key: String,
        both_dispatching: bool,
    },
}
pub(crate) fn priority_association(
    tx: &Connection,
    action_id: &str,
    include_terminal_peer: bool,
) -> rusqlite::Result<Option<PriorityAssociation>> {
    priority_association_inner(tx, action_id, include_terminal_peer, false)
}

/// 仅供 S8 复核同一事务已结算的两行。复用共同认领的全部关联条件，不给写入放宽状态门。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn settled_priority_peer(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<String>> {
    let Some(PriorityAssociation::Pair {
        original, control, ..
    }) = priority_association_inner(conn, action_id, true, true)?
    else {
        return Ok(None);
    };
    Ok(Some(if action_id == original {
        control
    } else {
        original
    }))
}

fn priority_association_inner(
    tx: &Connection,
    action_id: &str,
    include_terminal_peer: bool,
    diagnostic: bool,
) -> rusqlite::Result<Option<PriorityAssociation>> {
    use crate::services::opencode_native::actions::prioritize_request_key;
    let Some(row) = get_action_conn(tx, action_id)? else {
        return Ok(None);
    };
    let eligible = matches!(
        row.state,
        ActionState::Dispatching | ActionState::Unconfirmed | ActionState::Acknowledged
    ) || (diagnostic
        && matches!(row.state, ActionState::Confirmed | ActionState::Settled));
    if !eligible {
        return Ok(None);
    }
    let original_id = match (row.operation.as_str(), row.request_key.as_deref()) {
        ("send" | "rebind_outbox", _) => action_id,
        ("prioritize_outbox", Some(key)) => prioritize_request_key(key).0,
        _ => return Ok(None),
    };
    let mut stmt = tx.prepare(
        "SELECT t.action_id,c.action_id,c.request_key,
                (t.device_id=c.device_id AND t.session_id=c.session_id AND t.directory=c.directory
                 AND t.service_id=c.service_id AND t.runtime_pid=c.runtime_pid
                 AND t.runtime_started_at_ms=c.runtime_started_at_ms
                 AND t.dispatch_epoch IS NOT NULL AND t.dispatch_epoch<>'' AND t.dispatch_epoch IS c.dispatch_epoch
                 AND ((x.scope IS NULL AND y.scope IS NULL AND t.windows_send_binding IS NULL AND c.windows_send_binding IS NULL)
                     OR (x.scope=y.scope AND x.route_version=y.route_version))
                 AND EXISTS(SELECT 1 FROM opencode_outbox o WHERE o.action_id=t.action_id
                     AND o.session_id=t.session_id AND o.command_json IS NULL)),
                t.state='dispatching' AND c.state='dispatching'
         FROM opencode_native_actions t
         JOIN opencode_native_actions c ON c.request_key IN (t.action_id,t.action_id||'|idle',t.action_id||'|busy')
         LEFT JOIN opencode_windows_queue_actions x ON x.action_id=t.action_id
         LEFT JOIN opencode_windows_queue_actions y ON y.action_id=c.action_id
         WHERE t.action_id=?1
           AND t.operation IN ('send','rebind_outbox') AND c.operation='prioritize_outbox'
           AND (t.state IN ('dispatching','unconfirmed','acknowledged')
                OR (?2 AND t.state IN ('confirmed','unknown_confirmed')))
           AND (c.state IN ('dispatching','unconfirmed','acknowledged')
                OR (?2 AND c.state IN ('settled','unknown_confirmed'))) LIMIT 2")?;
    let mut rows = stmt.query(params![original_id, include_terminal_peer])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let original: String = row.get(0)?;
    let control: String = row.get(1)?;
    let key: String = row.get(2)?;
    let valid = row.get::<_, Option<bool>>(3)? == Some(true);
    let both_dispatching = row.get::<_, bool>(4)?;
    if !valid || rows.next()?.is_some() || (action_id != original && action_id != control) {
        return Ok(Some(PriorityAssociation::Invalid));
    }
    Ok(Some(PriorityAssociation::Pair {
        original,
        control,
        key,
        both_dispatching,
    }))
}

fn finish_verified_priority_pair(
    tx: &Connection,
    action_id: &str,
    target: ActionState,
    native_id: Option<&str>,
    reason: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<Option<FinishDao>> {
    use crate::services::opencode_native::actions::{
        client_message_id_of, prioritize_request_key, reason_words,
    };
    let (original, control, key, both_dispatching) =
        match priority_association(tx, action_id, false)? {
            // 控制行带来的原消息受理或正式 ID 必须由唯一共同认领消费。
            // 锁外回读期间若关系消失，不能将原消息 ID 落到残余控制行。
            None if (target == ActionState::Acknowledged
                || (target == ActionState::Settled && native_id.is_some()))
                && get_action_conn(tx, action_id)?
                    .is_some_and(|row| row.operation == "prioritize_outbox") =>
            {
                return Ok(Some(FinishDao::Illegal));
            }
            None => return Ok(None),
            Some(PriorityAssociation::Invalid) => return Ok(Some(FinishDao::Illegal)),
            Some(PriorityAssociation::Pair {
                original,
                control,
                key,
                both_dispatching,
            }) => (original, control, key, both_dispatching),
        };
    let message = client_message_id_of(&original);
    // 缺证只收敛同代取消的双派发行。空闲立即发送的迟到收件箱证据
    // 还允许双未知行受理，混合在飞状态、历史 steer 和冲突 ID 不走此路径。
    if matches!(target, ActionState::Unconfirmed | ActionState::Acknowledged) {
        if crate::services::opencode_native::projection::ledger_pair_in_flight(
            tx, &original, &control,
        ) {
            return Ok(Some(FinishDao::Illegal));
        }
        if !both_dispatching {
            let late_idle_ack = target == ActionState::Acknowledged
                && !prioritize_request_key(&key).1
                && tx.query_row(
                    "SELECT count(*)=2 FROM opencode_native_actions
                     WHERE action_id IN (?1,?2) AND state='unconfirmed'
                       AND (native_id IS NULL OR (action_id=?1 AND native_id=?3))",
                    params![original, control, message],
                    |r| r.get::<_, bool>(0),
                )?;
            if !late_idle_ack {
                return Ok(Some(FinishDao::Illegal));
            }
        }
    }
    let steering = prioritize_request_key(&key)
        .1
        .then_some(reason_words::STEERED_INTERRUPT);
    let (original_state, original_native, control_state, control_reason) = match target {
        ActionState::Confirmed | ActionState::Acknowledged
            if (original == action_id
                || (target == ActionState::Acknowledged
                    && control == action_id
                    && steering.is_none()))
                && native_id == Some(message.as_str()) =>
        {
            (
                target,
                Some(message.as_str()),
                ActionState::Settled,
                steering,
            )
        }
        ActionState::Settled
            if control == action_id && native_id.is_none_or(|id| id == message) =>
        {
            (
                ActionState::Confirmed,
                Some(message.as_str()),
                ActionState::Settled,
                steering,
            )
        }
        ActionState::Unconfirmed => (
            ActionState::Unconfirmed,
            None,
            ActionState::Unconfirmed,
            reason.or(Some(reason_words::READBACK_FAILED)),
        ),
        _ => return Ok(Some(FinishDao::Illegal)),
    };
    let original_reason = if original_state == ActionState::Unconfirmed {
        control_reason
    } else {
        None
    };
    for (id, state, native, reason) in [
        (&original, original_state, original_native, original_reason),
        (&control, control_state, None, control_reason),
    ] {
        if !matches!(
            apply_finish_conn(tx, id, state, native, reason, now_ms)?,
            FinishDao::Applied
        ) {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(Some(FinishDao::Applied))
}

/// 核对缺证不能把另一进程可能仍在飞的写变成可归档的未知。
/// 正式结果仍按原证据收敛。本进程取消后可沿用原核对出口。
pub(crate) fn finish_verification_conn(
    conn: &Connection,
    observed: &ActionRow,
    target: ActionState,
    native_id: Option<&str>,
    reason: Option<&str>,
    now_ms: i64,
    live_epoch: &str,
) -> rusqlite::Result<FinishDao> {
    let tx = conn.unchecked_transaction()?;
    let action_id = &observed.action_id;
    // 同一进程不同 Hub 共享 epoch。缺证或仅受理时还须检查原写者许可。
    // 已有正式原对象的终态证据继续走下方核对和双行结算。
    let _permit = if matches!(target, ActionState::Unconfirmed | ActionState::Acknowledged) {
        // 核对依据必须在写回事务内重读。另一连接已受理、放弃或更正关联 ID
        // 时，即使状态名不变，也只回读最新视图，避免旧结果覆盖新证据。
        if get_action_conn(&tx, action_id)?.as_ref() != Some(observed) {
            return Ok(FinishDao::Illegal);
        }
        let Ok(guard) =
            crate::services::opencode_native::NativeHub::action_permit_conn(conn, action_id)
                .try_lock_owned()
        else {
            return Ok(FinishDao::Illegal);
        };
        let foreign: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM opencode_native_actions
             WHERE action_id=?1 AND state='dispatching' AND dispatch_epoch IS NOT ?2)",
            params![action_id, live_epoch],
            |r| r.get(0),
        )?;
        if foreign {
            return Ok(FinishDao::Illegal);
        }
        Some(guard)
    } else {
        None
    };
    let outcome =
        match finish_verified_priority_pair(&tx, action_id, target, native_id, reason, now_ms)? {
            Some(pair) => pair,
            None => apply_finish_conn(&tx, action_id, target, native_id, reason, now_ms)?,
        };
    if matches!(outcome, FinishDao::Applied) {
        tx.commit()?;
    }
    Ok(outcome)
}

/// **在调用方事务内**落一次结论 + 占用结算。状态机裁决仍只由 [`transition_allowed`] 做
/// ——`finish` 与原子强制交回共用这条路径，禁止绕过它直写状态。
///
/// 不开始/不提交事务：调用方决定事务边界（`finish` 单次提交；强制交回把整批墓碑与路由
/// 降级放进同一事务）。`NotFound`/`Illegal` 时零写入。
pub(crate) fn apply_finish_conn(
    conn: &Connection,
    action_id: &str,
    target: ActionState,
    native_id: Option<&str>,
    reason: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<FinishDao> {
    let Some(row) = get_action_conn(conn, action_id)? else {
        return Ok(FinishDao::NotFound);
    };
    if !transition_allowed(row.state, target, native_id, reason) {
        return Ok(FinishDao::Illegal);
    }
    // 同端已放弃等待后，迟到的未知/受理仍可补原生 ID，不能复活等待屏障。
    // 正式结果和明确未受理的证据仍走原状态机。
    let reason = if row.reason_code.as_deref() == Some(USER_ABANDONED)
        && matches!(target, ActionState::Acknowledged | ActionState::Unconfirmed)
    {
        Some(USER_ABANDONED)
    } else {
        reason
    };
    // 与下方 COALESCE 一致：未传新 ID 表示保留原 ID，不构成结论变化。
    let stored_native_id = row.native_id.as_deref();
    if row.state == ActionState::Unconfirmed
        && target == ActionState::Unconfirmed
        && row.reason_code.as_deref() == reason
        && native_id.or(stored_native_id) == stored_native_id
    {
        return Ok(FinishDao::Applied);
    }
    let n = conn.execute(
        "UPDATE opencode_native_actions SET state = ?2, native_id = COALESCE(?3, native_id), \
         reason_code = ?4, updated_at = ?5 WHERE action_id = ?1 AND state = ?6",
        params![
            action_id,
            state_to_str(target),
            native_id,
            reason,
            now_ms,
            state_to_str(row.state)
        ],
    )?;
    if n == 0 {
        // 同事务内已复核过状态，理论上不可达；按非法转移处理（零写入）
        return Ok(FinishDao::Illegal);
    }
    #[cfg(target_os = "macos")]
    if row.state == ActionState::NotSent
        && row.reason_code.is_none()
        && target == ActionState::NotSent
        && row.operation == "send"
    {
        super::opencode_upload_objects::release_unsent_intent(conn, &row)?;
    }
    if row.state == ActionState::Queued {
        conn.execute(
            "UPDATE opencode_outbox SET command_json=NULL WHERE action_id=?1",
            [action_id],
        )?;
    }
    // 有逐窗归属的行已由状态/原因触发器推进自身 scope，不推进旧目录队列。
    conn.execute(
        "UPDATE opencode_outbox_targets SET revision=revision+1 WHERE EXISTS (
         SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a
           ON a.action_id=o.action_id AND a.session_id=o.session_id
         WHERE o.action_id=?1 AND a.session_id=opencode_outbox_targets.session_id
           AND a.directory=opencode_outbox_targets.directory
           AND NOT EXISTS (SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id=a.action_id))",
        [action_id],
    )?;
    if matches!(
        target,
        ActionState::NotSent | ActionState::NotAccepted | ActionState::UnknownConfirmed
    ) {
        conn.execute(
            "DELETE FROM opencode_native_claims WHERE action_id = ?1",
            [action_id],
        )?;
    }
    Ok(FinishDao::Applied)
}

// ============================================================
// T5（A05–A08）持久反例撤销注册表（仅存受控词与构建摘要，不存答案/令牌/凭据）
// ============================================================

/// 撤销作用域：
/// * `Operation`：逐操作语义反例（仅失效匹配的五元组 + 操作）；
/// * `Identity`：更高优先级的身份反例（失效匹配的四元组下全部新远程写）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RevocationScope {
    Operation,
    Identity,
}

impl RevocationScope {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Operation => "operation",
            Self::Identity => "identity",
        }
    }
}

/// 已命中的持久撤销记录（不含任何敏感载荷）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RevocationHit {
    pub scope: RevocationScope,
    pub reason_code: String,
    pub created_at_ms: i64,
}

/// 写入（或幂等更新）一条已确认的反例撤销记录。
/// * `Identity` 强制将 `contract_sha256` 与 `operation` 归一化为空串，确保覆盖该构建组合下的全部操作与契约。
/// * 内置瞬态错误守卫与必填字段校验：拒绝空 `reason_code`、`OC_TRANSPORT_TIMEOUT`、
///   `OC_READ_BUSY`、`OC_TRANSPORT_FAILED` 及缺必填键（返回 `Ok(false)`、零写入）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_revocation_conn(
    conn: &Connection,
    scope: RevocationScope,
    platform: &str,
    launch_form: &str,
    tui_sha256: &str,
    service_sha256: &str,
    contract_sha256: &str,
    operation: &str,
    reason_code: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    use crate::services::opencode_native::types::codes;
    if reason_code.is_empty()
        || matches!(
            reason_code,
            codes::OC_TRANSPORT_TIMEOUT | codes::OC_READ_BUSY | codes::OC_TRANSPORT_FAILED
        )
    {
        return Ok(false);
    }
    if platform.is_empty()
        || launch_form.is_empty()
        || tui_sha256.is_empty()
        || service_sha256.is_empty()
    {
        return Ok(false);
    }
    let (contract, op) = match scope {
        RevocationScope::Identity => ("", ""),
        RevocationScope::Operation => {
            if contract_sha256.is_empty() || operation.is_empty() {
                return Ok(false);
            }
            (contract_sha256, operation)
        }
    };
    conn.execute(
        "INSERT INTO opencode_native_revocations \
         (scope_kind, platform, launch_form, tui_sha256, service_sha256, contract_sha256, operation, reason_code, created_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
         ON CONFLICT(scope_kind, platform, launch_form, tui_sha256, service_sha256, contract_sha256, operation) \
         DO UPDATE SET reason_code = excluded.reason_code",
        params![
            scope.as_str(),
            platform,
            launch_form,
            tui_sha256,
            service_sha256,
            contract,
            op,
            reason_code,
            now_ms,
        ],
    )?;
    Ok(true)
}

/// 查询身份级反例撤销（高优先级）。
pub(crate) fn identity_revoked_conn(
    conn: &Connection,
    platform: &str,
    launch_form: &str,
    tui_sha256: &str,
    service_sha256: &str,
) -> rusqlite::Result<Option<RevocationHit>> {
    conn.query_row(
        "SELECT reason_code, created_at_ms FROM opencode_native_revocations \
         WHERE scope_kind = 'identity' \
           AND platform = ?1 AND launch_form = ?2 \
           AND tui_sha256 = ?3 AND service_sha256 = ?4 \
           AND contract_sha256 = '' AND operation = ''",
        params![platform, launch_form, tui_sha256, service_sha256],
        |row| {
            Ok(RevocationHit {
                scope: RevocationScope::Identity,
                reason_code: row.get(0)?,
                created_at_ms: row.get(1)?,
            })
        },
    )
    .optional()
}

/// 同批一致的持久撤销快照：单次锁内同时读取身份级（更高优先级）与该契约下的所有操作级记录，
/// 避免逐操作重复加锁或同批视图出现前后不一致。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RevocationSnapshot {
    pub identity: Option<RevocationHit>,
    pub operations: std::collections::BTreeMap<String, RevocationHit>,
}

impl RevocationSnapshot {
    pub(crate) fn hit_for(&self, operation: &str) -> Option<&RevocationHit> {
        self.identity
            .as_ref()
            .or_else(|| self.operations.get(operation))
    }
}

/// 在已持有的数据库连接上一次性读取匹配的身份级与操作级持久撤销。
pub(crate) fn lookup_revocations_batch_conn(
    conn: &Connection,
    platform: &str,
    launch_form: &str,
    tui_sha256: &str,
    service_sha256: &str,
    contract_sha256: &str,
) -> rusqlite::Result<RevocationSnapshot> {
    let identity = identity_revoked_conn(conn, platform, launch_form, tui_sha256, service_sha256)?;
    let mut operations = std::collections::BTreeMap::new();
    let mut stmt = conn.prepare(
        "SELECT operation, reason_code, created_at_ms FROM opencode_native_revocations \
         WHERE scope_kind = 'operation' \
           AND platform = ?1 AND launch_form = ?2 \
           AND tui_sha256 = ?3 AND service_sha256 = ?4 \
           AND contract_sha256 = ?5",
    )?;
    let rows = stmt.query_map(
        params![
            platform,
            launch_form,
            tui_sha256,
            service_sha256,
            contract_sha256
        ],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                RevocationHit {
                    scope: RevocationScope::Operation,
                    reason_code: row.get(1)?,
                    created_at_ms: row.get(2)?,
                },
            ))
        },
    )?;
    for row in rows {
        let (op, hit) = row?;
        operations.insert(op, hit);
    }
    Ok(RevocationSnapshot {
        identity,
        operations,
    })
}

/// 查询指定操作的持久撤销：先查身份级（更高优先级），再查操作级。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn lookup_revocation_conn(
    conn: &Connection,
    platform: &str,
    launch_form: &str,
    tui_sha256: &str,
    service_sha256: &str,
    contract_sha256: &str,
    operation: &str,
) -> rusqlite::Result<Option<RevocationHit>> {
    if let Some(hit) =
        identity_revoked_conn(conn, platform, launch_form, tui_sha256, service_sha256)?
    {
        return Ok(Some(hit));
    }
    conn.query_row(
        "SELECT reason_code, created_at_ms FROM opencode_native_revocations \
         WHERE scope_kind = 'operation' \
           AND platform = ?1 AND launch_form = ?2 \
           AND tui_sha256 = ?3 AND service_sha256 = ?4 \
           AND contract_sha256 = ?5 AND operation = ?6",
        params![
            platform,
            launch_form,
            tui_sha256,
            service_sha256,
            contract_sha256,
            operation
        ],
        |row| {
            Ok(RevocationHit {
                scope: RevocationScope::Operation,
                reason_code: row.get(0)?,
                created_at_ms: row.get(1)?,
            })
        },
    )
    .optional()
}

// ============================================================
// 重启恢复：遗留 dispatching → unconfirmed，绝不回 not_sent
// ============================================================

/// 只供取得监听所有权且已核实写进程死亡的恢复入口调用。控制行、目标行同事务，
/// 不修改其它进程的在飞写。任一行写回被拒时由调用方整体回滚。
pub(crate) fn recover_dead_writer_in_transaction(
    tx: &Connection,
    epoch: &str,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let ids = {
        let mut stmt = tx.prepare(
            "SELECT action_id FROM opencode_native_actions
             WHERE state='dispatching' AND dispatch_epoch=?1",
        )?;
        let rows = stmt.query_map([epoch], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for id in ids {
        if !matches!(
            apply_finish_conn(
                tx,
                &id,
                ActionState::Unconfirmed,
                None,
                Some(RESTART_REASON),
                now_ms
            )?,
            FinishDao::Applied
        ) {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(())
}

/// 仅用于模拟进程重启的测试。把**上一次进程**留下的 `dispatching`
/// 改写成 `unconfirmed` 并标 [`RESTART_REASON`]。行不会回到可派发状态，
/// 因此「已可能发出」的动作在重启后绝不被重发；结论只能由只读核对收敛。
///
/// 只收敛 `dispatch_epoch` 不等于当前代次的行（`NULL` 视为上一个进程写的）：同进程内
/// 另建的 store 实例带着同一代次，不会篡改仍在飞的 `dispatching`。
#[cfg(test)]
pub(crate) fn recover_dispatching_conn(
    conn: &Connection,
    epoch: &str,
    now_ms: i64,
) -> rusqlite::Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let changed = recover_dispatching_in_transaction(&tx, epoch, now_ms)?;
    tx.commit()?;
    Ok(changed)
}

/// 崩溃恢复的**事务内**形态：调用方持有事务，本函数不开新事务（避免嵌套）。
/// 语义与 [`recover_dispatching_conn`] 逐字一致。
#[cfg(test)]
pub(crate) fn recover_dispatching_in_transaction(
    tx: &Connection,
    epoch: &str,
    now_ms: i64,
) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE opencode_outbox_targets SET revision=revision+1 WHERE EXISTS (
         SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a
           ON a.action_id=o.action_id AND a.session_id=o.session_id
         WHERE a.session_id=opencode_outbox_targets.session_id AND a.directory=opencode_outbox_targets.directory
           AND a.state='dispatching' AND (a.dispatch_epoch IS NULL OR a.dispatch_epoch<>?1)
           AND NOT EXISTS (SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id=a.action_id))",
        [epoch],
    )?;
    let changed = tx.execute(
        "UPDATE opencode_native_actions SET state = 'unconfirmed', reason_code = ?1,
         updated_at = ?2 WHERE state = 'dispatching'
         AND (dispatch_epoch IS NULL OR dispatch_epoch <> ?3)",
        params![RESTART_REASON, now_ms, epoch],
    )?;
    Ok(changed)
}

// ============================================================
// 归属路由：认领、关闭与未决判定
// ============================================================

/// 未决 native 动作数（dispatching/acknowledged/unconfirmed，以及尚未放弃的 not_sent）。
///
/// 括号不可省：谓词含顶层 `OR`，`session_id = ?1 AND {谓词}` 会被解析成
/// `(session_id=?1 AND A) OR B`，B 段逃出会话作用域，一个会话的未决行就会挡住所有会话。
pub(crate) fn unresolved_for_session_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<i64> {
    conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM opencode_native_actions WHERE session_id = ?1 \
             AND ({UNRESOLVED_PREDICATE})"
        ),
        [session_id],
        |r| r.get(0),
    )
}

/// 按**窗口归属**过滤的未决 native 动作数：同 SID 的兄弟窗不再互相误阻断重选。
///
/// 统一未决屏障 SQL 判据（B11 / D25，三处同源：重选预检 / 事务内重选 / 派发屏障）。
///
/// * `alias`：表别名前缀（如 `"a."` / `"a_other."` / `""`）；
/// * `actor_param` / `now_param` / `ttl_param`：请求设备 ID、当前毫秒时间戳、`DEVICE_TTL_MS` 占位符；
/// * `include_queued_and_orphan`：重选屏障传 `true`（含 `queued` 与裸 `not_sent(reason=NULL)`），
///   派发屏障传 `false`（`queued` 另由 FIFO/节奏门约束）。
///
/// 判据不变量：
/// 1. `dispatching` 恒阻断（绝不绕过在飞写）；
/// 2. 同设备 `acknowledged`/`unconfirmed` 且 `reason_code IS 'user_abandoned'` → 豁免解锁；
/// 3. 异设备且属主仍在有效配对设备集（`remote_devices` 未吊销且 TTL 内，与
///    `crate::remote::pairing::device_valid` 同表同判据）→ 即使对方单端放弃仍硬阻断；
/// 4. 异设备已撤权但尚未经 [`archive_revoked_owner_action_conn`] 显式归档 → 保守阻断。
pub(crate) fn unresolved_barrier_sql(
    alias: &str,
    actor_param: &str,
    now_param: &str,
    ttl_param: &str,
    include_queued_and_orphan: bool,
) -> String {
    let head = if include_queued_and_orphan {
        format!(
            "{alias}state IN ('queued', 'dispatching') \
             OR ({alias}state = 'not_sent' AND {alias}reason_code IS NULL) OR "
        )
    } else {
        format!("{alias}state = 'dispatching' OR ")
    };
    format!(
        "({head}({alias}state IN ('acknowledged', 'unconfirmed') \
          AND ( \
            ({alias}device_id = {actor_param} AND {alias}reason_code IS NOT '{USER_ABANDONED}') \
            OR ( \
              {alias}device_id <> {actor_param} \
              AND ( \
                EXISTS ( \
                  SELECT 1 FROM remote_devices rd \
                  WHERE rd.id = {alias}device_id \
                    AND rd.revoked = 0 \
                    AND ({now_param} - rd.last_seen_at) <= {ttl_param} \
                ) \
                OR {alias}reason_code IS NOT '{REVOKED_OWNER_ARCHIVED}' \
              ) \
            ) \
          )))"
    )
}

/// 只在本次派发内存中保存同一上游条目的认领记录。按不可重用的动作 ID 和结论比较，
/// 避免两次检查之间另一设备已经认领并结案。未认领预留不互相阻塞。
#[derive(PartialEq, Eq)]
pub(crate) struct RetractHistory(Vec<(String, String, Option<String>)>);

/// None 表示同对象有已认领、未解除的动作。与 D25 共享本人放弃、异端和撤权边界。
/// 上游删除按同服务代际、SID 和条目 ID 定位，不能按页面修订、目录、设备或窗口分裂。
pub(crate) fn retract_history_conn(
    conn: &Connection,
    target: &NativeTarget,
    item_id: &str,
    action_id: &str,
    device_id: &str,
    now_ms: i64,
) -> rusqlite::Result<Option<RetractHistory>> {
    let blocked = unresolved_barrier_sql("a.", "?7", "?8", "?9", false);
    let mut statement = conn.prepare_cached(&format!(
        "SELECT a.action_id,a.state,a.reason_code,{blocked}
         FROM opencode_native_actions a
         WHERE a.session_id=?1 AND a.service_id=?2 AND a.runtime_pid=?3 AND a.runtime_started_at_ms=?4
           AND a.operation='retract' AND a.request_key=?5
           AND (a.action_id<>?6 OR a.device_id<>?7)
           AND (a.state NOT IN ('not_sent','queued') OR a.dispatch_epoch IS NOT NULL)
         ORDER BY a.action_id"
    ))?;
    let mut rows = statement.query(params![
        target.session_id,
        target.runtime.service_id,
        i64::from(target.runtime.pid),
        target.runtime.started_at_ms,
        item_id,
        action_id,
        device_id,
        now_ms,
        crate::remote::pairing::DEVICE_TTL_MS
    ])?;
    let mut prior = Vec::new();
    while let Some(row) = rows.next()? {
        if row.get::<_, bool>(3)? {
            return Ok(None);
        }
        prior.push((row.get(0)?, row.get(1)?, row.get(2)?));
    }
    Ok(Some(RetractHistory(prior)))
}

/// 与 retract_history_conn 同一目标和已认领屏障，读面没有要排除的本次动作。
#[cfg(any(windows, target_os = "macos"))]
fn pending_retract_sql() -> String {
    let blocked = unresolved_barrier_sql("a.", "?5", "?6", "?7", false);
    format!(
        "a.session_id=?1 AND a.service_id=?2 AND a.runtime_pid=?3 AND a.runtime_started_at_ms=?4
             AND a.operation='retract' AND a.request_key IS NOT NULL AND {blocked}"
    )
}

/// 一次读取同代会话的匿名阻断原因。多行时先保留本人出口，再提示有效异端。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn retract_blocks_conn(
    conn: &Connection,
    target: &NativeTarget,
    device: &str,
    now: i64,
) -> rusqlite::Result<
    std::collections::HashMap<String, crate::services::opencode_native::types::RetractBlock>,
> {
    use crate::services::opencode_native::types::RetractBlock;
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT a.request_key, MIN(CASE WHEN a.device_id=?5 THEN 0
            WHEN d.revoked=0 AND (?6-d.last_seen_at)<=?7 THEN 1 ELSE 2 END)
         FROM opencode_native_actions a LEFT JOIN remote_devices d ON d.id=a.device_id
         WHERE {} GROUP BY a.request_key",
        pending_retract_sql()
    ))?;
    let rows = stmt.query_map(
        params![
            target.session_id,
            target.runtime.service_id,
            i64::from(target.runtime.pid),
            target.runtime.started_at_ms,
            device,
            now,
            crate::remote::pairing::DEVICE_TTL_MS
        ],
        |row| {
            let block = match row.get::<_, i64>(1)? {
                0 => RetractBlock::OwnPending,
                1 => RetractBlock::OtherPending,
                _ => RetractBlock::RevokedPending,
            };
            Ok((row.get(0)?, block))
        },
    )?;
    rows.collect()
}

/// 只按已授权的原设备与当前可见的单条原项取号，绝不从别的设备读取动作 ID。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn own_pending_retracts_conn(
    conn: &Connection,
    target: &NativeTarget,
    device: &str,
    now: i64,
    item: &str,
) -> rusqlite::Result<Vec<crate::services::opencode_native::types::RetractReviewItem>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT a.action_id,a.state FROM opencode_native_actions a
         WHERE {} AND a.device_id=?5 AND a.request_key=?8 ORDER BY a.action_id",
        pending_retract_sql()
    ))?;
    let rows = stmt.query_map(
        params![
            target.session_id,
            target.runtime.service_id,
            i64::from(target.runtime.pid),
            target.runtime.started_at_ms,
            device,
            now,
            crate::remote::pairing::DEVICE_TTL_MS,
            item
        ],
        |row| {
            Ok(crate::services::opencode_native::types::RetractReviewItem {
                action_id: row.get(0)?,
                state: state_from_str(&row.get::<_, String>(1)?)
                    .ok_or(rusqlite::Error::InvalidQuery)?,
            })
        },
    )?;
    rows.collect()
}

/// 按请求设备与当前时刻过滤的会话级未决动作数（同源 [`unresolved_barrier_sql`]）。
pub(crate) fn unresolved_for_session_for_actor_conn(
    conn: &Connection,
    session_id: &str,
    actor_device_id: &str,
    now_ms: i64,
) -> rusqlite::Result<i64> {
    let predicate = unresolved_barrier_sql("a.", "?2", "?3", "?4", true);
    conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM opencode_native_actions AS a \
             WHERE a.session_id = ?1 AND {predicate}"
        ),
        params![
            session_id,
            actor_device_id,
            now_ms,
            crate::remote::pairing::DEVICE_TTL_MS
        ],
        |r| r.get(0),
    )
}

/// 缺逐窗归属且未冻结原窗绑定的旧行，在同会话、同目录阻断所有逐窗队首。
/// 归档时只制动该屏障真正覆盖的积压。别名取自调用处的静态 SQL。
pub(crate) fn unscoped_target_sql(alias: &str) -> String {
    format!("({alias}.windows_send_binding IS NULL AND NOT EXISTS (
        SELECT 1 FROM opencode_windows_queue_actions x_any WHERE x_any.action_id={alias}.action_id))")
}

/// 同目标派发屏障（重选之外的第三处统一屏障，B11 / D25）：与 [`unresolved_for_window_conn`]
/// 共用 [`unresolved_barrier_sql`]，仅排除 `queued` 与裸 `not_sent`（派发期由 FIFO/节奏门处理）。
pub(crate) fn has_unresolved_target_barrier_conn(
    conn: &Connection,
    exclude_action_id: &str,
    session_id: &str,
    directory: &str,
    outbox_scope: Option<&str>,
    actor_device_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let predicate = unresolved_barrier_sql("a_other.", "?4", "?5", "?6", false);
    if let Some(scope) = outbox_scope {
        let unscoped = unscoped_target_sql("a_other");
        conn.query_row(
            &format!(
                "SELECT EXISTS( \
                   SELECT 1 FROM opencode_native_actions AS a_other \
                   WHERE a_other.action_id <> ?1 \
                     AND a_other.session_id = ?2 \
                     AND a_other.directory = ?3 \
                     AND {predicate} \
                     AND ( \
                       EXISTS ( \
                         SELECT 1 FROM opencode_windows_queue_actions AS x_other \
                         WHERE x_other.action_id = a_other.action_id AND x_other.scope = ?7 \
                       ) \
                       OR {unscoped} \
                     ) \
                 )"
            ),
            params![
                exclude_action_id,
                session_id,
                directory,
                actor_device_id,
                now_ms,
                crate::remote::pairing::DEVICE_TTL_MS,
                scope
            ],
            |r| r.get(0),
        )
    } else {
        conn.query_row(
            &format!(
                "SELECT EXISTS( \
                   SELECT 1 FROM opencode_native_actions AS a_other \
                   WHERE a_other.action_id <> ?1 \
                     AND a_other.session_id = ?2 \
                     AND a_other.directory = ?3 \
                     AND {predicate} \
                     AND NOT EXISTS ( \
                       SELECT 1 FROM opencode_windows_queue_actions AS x \
                       WHERE x.action_id = a_other.action_id \
                     ) \
                 )"
            ),
            params![
                exclude_action_id,
                session_id,
                directory,
                actor_device_id,
                now_ms,
                crate::remote::pairing::DEVICE_TTL_MS
            ],
            |r| r.get(0),
        )
    }
}

/// 按**窗口归属**与**请求设备**过滤的未决 native 动作数：
/// 1. 同 SID 兄弟窗互不误阻断；
/// 2. 缺失 `opencode_windows_queue_actions` 且 `windows_send_binding IS NULL` 的旧行保守计入；
/// 3. 与事务内重选及派发屏障共用 [`unresolved_barrier_sql`]（同设备 `user_abandoned` 解锁、
///    跨有效设备仍硬阻断、撤权属主须经显式归档解锁）。
#[cfg(any(windows, target_os = "macos", test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn unresolved_for_window_conn(
    conn: &Connection,
    session_id: &str,
    window_identity: &str,
    actor_device_id: &str,
    now_ms: i64,
) -> rusqlite::Result<i64> {
    let predicate = unresolved_barrier_sql("a.", "?3", "?4", "?5", true);
    conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM opencode_native_actions AS a \
             WHERE a.session_id = ?1 AND {predicate} \
             AND ( \
               EXISTS ( \
                 SELECT 1 FROM opencode_windows_queue_actions AS qa \
                 JOIN opencode_windows_queue_scopes AS qs ON qs.scope = qa.scope \
                 WHERE qa.action_id = a.action_id \
                   AND json_extract(qs.identity_json, '$.window_identity') = ?2 \
               ) \
               OR ( \
                 NOT EXISTS ( \
                   SELECT 1 FROM opencode_windows_queue_actions AS qa2 \
                   WHERE qa2.action_id = a.action_id \
                 ) \
                 AND a.windows_send_binding IS NULL \
               ) \
             )"
        ),
        rusqlite::params![
            session_id,
            window_identity,
            actor_device_id,
            now_ms,
            crate::remote::pairing::DEVICE_TTL_MS
        ],
        |r| r.get(0),
    )
}

/// 原属主已撤权动作的受控归档结果（B11 / D25）。
#[derive(Debug, Clone)]
pub(crate) enum ArchiveRevokedOutcome {
    Archived(Box<ActionRow>),
    AlreadyTerminal,
    OwnerStillValid,
    LiveDispatching,
    NotFound,
}

/// 事务内归档一条**原属主已撤权**的未决动作（带 `write_audit` 同事务审计）。
///
/// 前置硬约束：
/// 1. 原属主 `row.device_id` 必须已不在有效配对设备集（`!device_valid_checked`）；
/// 2. 所有 `dispatching` 严格拒绝，须先经确证写进程死亡的冷恢复；
/// 3. `queued` / `not_sent(reason=NULL)` 归档为 `not_sent` + `revoked_owner_archived`
///    （若原为 `queued`，同步清空冻结载荷 `command_json` 并推进非 scoped 目标修订）；
///    `acknowledged` / `unconfirmed` 归档为 `unknown_confirmed`
///    + `revoked_owner_archived`；
/// 4. 已可能发出的问答、审批保留原对象占用，绝不自动重投。
#[allow(clippy::too_many_arguments)]
pub(crate) fn archive_revoked_owner_action_in_transaction(
    conn: &Connection,
    action_id: &str,
    actor_device_id: &str,
    actor_device_name: &str,
    _live_epoch: &str,
    now_ms: i64,
) -> rusqlite::Result<ArchiveRevokedOutcome> {
    let Some(row) = get_action_conn(conn, action_id)? else {
        return Ok(ArchiveRevokedOutcome::NotFound);
    };
    if crate::remote::pairing::device_valid_checked(conn, &row.device_id, now_ms)? {
        return Ok(ArchiveRevokedOutcome::OwnerStillValid);
    }
    let target = match row.state {
        ActionState::Queued => ActionState::NotSent,
        ActionState::NotSent if row.reason_code.is_none() => ActionState::NotSent,
        ActionState::Acknowledged | ActionState::Unconfirmed => ActionState::UnknownConfirmed,
        // 仅生产恢复入口能凭写进程死亡证据转入 unconfirmed。
        ActionState::Dispatching => return Ok(ArchiveRevokedOutcome::LiveDispatching),
        _ => return Ok(ArchiveRevokedOutcome::AlreadyTerminal),
    };
    let from_state = state_to_str(row.state);
    let to_state = state_to_str(target);
    let changed = conn.execute(
        "UPDATE opencode_native_actions \
         SET state = ?2, reason_code = ?3, updated_at = ?4 \
         WHERE action_id = ?1 AND state = ?5 \
           AND (?5 <> 'not_sent' OR reason_code IS NULL) \
           AND state <> 'dispatching' ",
        params![
            action_id,
            to_state,
            REVOKED_OWNER_ARCHIVED,
            now_ms,
            from_state
        ],
    )?;
    if changed != 1 {
        let latest = get_action_conn(conn, action_id)?;
        return Ok(match latest {
            Some(_) => ArchiveRevokedOutcome::AlreadyTerminal,
            None => ArchiveRevokedOutcome::NotFound,
        });
    }
    if row.state == ActionState::Queued {
        conn.execute(
            "UPDATE opencode_outbox SET command_json = NULL WHERE action_id = ?1",
            [action_id],
        )?;
        conn.execute(
            "UPDATE opencode_outbox_targets SET revision = revision + 1 WHERE EXISTS ( \
               SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a \
                 ON a.action_id = o.action_id AND a.session_id = o.session_id \
               WHERE o.action_id = ?1 AND a.session_id = opencode_outbox_targets.session_id \
                 AND a.directory = opencode_outbox_targets.directory \
                 AND NOT EXISTS ( \
                   SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id = a.action_id \
                 ) \
             )",
            [action_id],
        )?;
    }
    #[cfg(target_os = "macos")]
    if row.state == ActionState::NotSent && row.operation == "send" {
        super::opencode_upload_objects::release_unsent_intent(conn, &row)?;
    }
    if target == ActionState::NotSent || !matches!(row.operation.as_str(), "answer" | "decide") {
        conn.execute(
            "DELETE FROM opencode_native_claims WHERE action_id = ?1",
            [action_id],
        )?;
    }
    let summary = format!(
        "action_id={action_id} owner_device_id={} from_state={from_state} to_state={to_state}",
        row.device_id
    );
    crate::database::dao::write_audit::record_conn_checked(
        conn,
        now_ms,
        actor_device_id,
        actor_device_name,
        "opencode",
        &row.session_id,
        "opencode_native",
        "archive_revoked",
        &summary,
        REVOKED_OWNER_ARCHIVED,
    )?;
    // 触发器可能吞掉清载荷或释占用的 UPDATE/DELETE。成功必须与实际落盘结果一致。
    let released: bool = conn.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM opencode_outbox WHERE action_id=?1 AND command_json IS NOT NULL)
            AND (?2 OR NOT EXISTS(SELECT 1 FROM opencode_native_claims WHERE action_id=?1))",
        params![action_id, target == ActionState::UnknownConfirmed && matches!(row.operation.as_str(), "answer" | "decide")],
        |r|r.get(0),
    )?;
    if !released {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let updated = get_action_conn(conn, action_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    Ok(ArchiveRevokedOutcome::Archived(Box::new(updated)))
}

/// 独立连接形态：内部自建事务原子提交归档与审计记录。
#[cfg(test)]
pub(crate) fn archive_revoked_owner_action_conn(
    conn: &Connection,
    action_id: &str,
    actor_device_id: &str,
    actor_device_name: &str,
    live_epoch: &str,
    now_ms: i64,
) -> rusqlite::Result<ArchiveRevokedOutcome> {
    let tx = conn.unchecked_transaction()?;
    let outcome = archive_revoked_owner_action_in_transaction(
        &tx,
        action_id,
        actor_device_id,
        actor_device_name,
        live_epoch,
        now_ms,
    )?;
    if matches!(outcome, ArchiveRevokedOutcome::Archived(_)) {
        tx.commit()?;
    }
    Ok(outcome)
}

/// 路由状态词（`None` = 从未接入原生）。调用方据此区分「没进过」与「显式退回」。
pub(crate) fn route_state_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<Option<String>> {
    Ok(route_conn(conn, session_id)?.map(|route| route.route_state))
}

/// 该会话**全部**未决动作 id（不按代际过滤）。
///
/// 用途（评审 R-1）：当前服务代际不可证（服务被卸载 / 进程事实读不出）时，没有任何
/// 代际可比——此时每一条未终态的行都**无法再核对**，强制交回必须能把它们一并作废。
///
/// 所有 `dispatching` 均排除。即便代次不同，写请求也可能仍在飞，把它作废会让
/// 「可能已写出」的写变成账本上的 `not_sent`、并释放占用（同一表单可被二次作答）。
/// 这种行只能等原写者落账、正式证据核对或确证写者死亡后冷恢复。
pub(crate) fn unresolved_ids_for_session_conn(
    conn: &Connection,
    session_id: &str,
    _live_epoch: &str,
) -> rusqlite::Result<Vec<String>> {
    let sql = format!(
        "SELECT action_id FROM opencode_native_actions WHERE session_id = ?1 \
         AND ({UNRESOLVED_PREDICATE}) \
         AND state <> 'dispatching' \
         ORDER BY created_at ASC, action_id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([session_id], |row| row.get::<_, String>(0))?;
    rows.collect()
}

/// 该会话中「代际已不可核对」的未决动作（评审 Blocker 2 的作废候选集）。
///
/// 判据 = 未决（与 [`unresolved_for_session_conn`] 同一份谓词）+ 存储代际与当前代际
/// 不同（service_id / pid / started_at_ms 任一不等）+ **不在派发中**。
///
/// 服务换代时本进程或其它进程仍可能有一条 `dispatching` 写在飞。把它作废会让
/// 「可能已写出」变成账本上的 `not_sent` 并释放占用，因此与
/// [`unresolved_ids_for_session_conn`] 用同一条排除条件。
pub(crate) fn unverifiable_for_session_conn(
    conn: &Connection,
    session_id: &str,
    current: &RuntimeKey,
    _live_epoch: &str,
) -> rusqlite::Result<Vec<String>> {
    let sql = format!(
        "SELECT action_id FROM opencode_native_actions WHERE session_id = ?1 \
         AND ({UNRESOLVED_PREDICATE}) \
         AND (service_id <> ?2 OR runtime_pid <> ?3 OR runtime_started_at_ms <> ?4) \
         AND state <> 'dispatching' \
         ORDER BY created_at ASC, action_id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        params![
            session_id,
            current.service_id,
            i64::from(current.pid),
            current.started_at_ms,
        ],
        |row| row.get::<_, String>(0),
    )?;
    rows.collect()
}

/// 强制交回：**同一事务**内完成「候选集复核 → 逐条按状态机落 `not_sent` 墓碑 +
/// 释放占用 → 若已无剩余未决则把路由降级为 `draining`」。
///
/// 墓碑走与 [`finish_action_conn`] 共用的 [`apply_finish_conn`]（`NotSent` +
/// `UNVERIFIABLE_GENERATION` 臂），不绕过 [`transition_allowed`] 直写状态。
///
/// 两个失败面都不得留下部分结果：
/// * 任一墓碑转移/占用释放失败 ⇒ 传播 `Err`（调用方拿到 `OC_STORE_FAILED`），事务回滚；
/// * 作废后仍有剩余未决（当前代际的行 / 本进程在飞的行）⇒ 路由交不出去，返回
///   `(false, 0)` 并回滚已写的墓碑——绝不能留下「已作废但仍归原生」的中间态。
///
/// 返回 `(是否已交回, 作废条数)`；无路由行时与 [`disengage_route_conn`] 的幂等语义一致
/// （「现在归旧路径」成立即成功，`UPDATE` 影响 0 行）。
pub(crate) fn force_candidates_conn(
    conn: &Connection,
    session_id: &str,
    current: Option<&RuntimeKey>,
    live_epoch: &str,
    in_flight: &[String],
    target: Option<&NativeTarget>,
) -> rusqlite::Result<Vec<String>> {
    let mut ids = match current {
        Some(runtime) => unverifiable_for_session_conn(conn, session_id, runtime, live_epoch)?,
        None => unresolved_ids_for_session_conn(conn, session_id, live_epoch)?,
    };
    ids.retain(|id| !in_flight.iter().any(|active| active == id));
    if let Some(target) = target {
        let mut matching = Vec::new();
        for id in ids {
            if get_action_conn(conn, &id)?.is_some_and(|row| {
                row.session_id == target.session_id
                    && row.directory == directory_of(target)
                    && row.service_id == target.runtime.service_id
                    && row.runtime_pid == i64::from(target.runtime.pid)
                    && row.runtime_started_at_ms == target.runtime.started_at_ms
            }) {
                matching.push(id);
            }
        }
        ids = matching;
    }
    ids.sort();
    Ok(ids)
}

pub(crate) fn abandon_and_return_conn(
    conn: &Connection,
    session_id: &str,
    current: Option<&RuntimeKey>,
    live_epoch: &str,
    in_flight: &[String],
    now_ms: i64,
) -> rusqlite::Result<(bool, usize)> {
    abandon_and_return_checked_conn(
        conn, session_id, current, live_epoch, in_flight, now_ms, None, None, None,
    )
}

#[allow(clippy::too_many_arguments)] // 事务 CAS 需要完整前置快照、目标与精确确认集
pub(crate) fn abandon_and_return_checked_conn(
    conn: &Connection,
    session_id: &str,
    current: Option<&RuntimeKey>,
    live_epoch: &str,
    in_flight: &[String],
    now_ms: i64,
    expected: Option<&NativeTarget>,
    expected_route: Option<&RouteRow>,
    confirmed_ids: Option<&[String]>,
) -> rusqlite::Result<(bool, usize)> {
    let tx = conn.unchecked_transaction()?;
    if let Some(expected) = expected_route {
        if route_conn(&tx, session_id)?.as_ref() != Some(expected) {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
    }
    if let Some(target) = expected {
        if !route_conn(&tx, session_id)?.is_some_and(|route| route.same_runtime(target)) {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
    }
    let ids = force_candidates_conn(&tx, session_id, current, live_epoch, in_flight, expected)?;
    if expected.is_some() {
        let Some(confirmed) = confirmed_ids else {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        };
        let mut confirmed = confirmed.to_vec();
        confirmed.sort();
        if confirmed != ids {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
    }
    for id in &ids {
        // 与 `finish` 共用同一条状态机路径（墓碑臂 = `NotSent` + `UNVERIFIABLE_GENERATION`），
        // 不绕过 `transition_allowed` 直写状态。
        let outcome = apply_finish_conn(
            &tx,
            id,
            ActionState::NotSent,
            None,
            Some(UNVERIFIABLE_GENERATION),
            now_ms,
        )?;
        if !matches!(outcome, FinishDao::Applied) {
            // 候选在同一事务里不再成立（理论上不可达）：报错并整事务回滚，绝不部分作废。
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
    }
    // 交回前提：作废后该会话不得再有任何未决动作。不成立 ⇒ `tx` 未提交即整体回滚。
    if unresolved_for_session_conn(&tx, session_id)? > 0 {
        return Ok((false, 0));
    }
    tx.execute(
        "UPDATE opencode_native_routes SET route_version = route_version + CASE WHEN route_state <> ?2 THEN 1 ELSE 0 END, route_state = ?2, updated_at = ?3 \
         WHERE session_id = ?1",
        params![session_id, ROUTE_DRAINING, now_ms],
    )?;
    tx.commit()?;
    Ok((true, ids.len()))
}

pub(crate) fn route_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<Option<RouteRow>> {
    let sql = format!("SELECT {ROUTE_COLS} FROM opencode_native_routes WHERE session_id = ?1");
    conn.query_row(&sql, [session_id], row_route).optional()
}

/// 连接级归属判定（任务 8 旧路径写屏障专用）：路由 `active` 即「已归 Native」。
///
/// 与 [`crate::services::opencode_native::NativeActionStore::owns_session`] 同源，但
/// **不取自取锁的 store**——`DeviceStore::with` 不可重入（同线程嵌套即自锁死），旧写
/// 入口必须把「查归属 + 入旧队列」合并进**同一个** `with` 闭包，故这里提供连接级形态。
///
/// Windows 原生路径零双写后，逐窗路由表才是归属权威：任一 `active` 逐窗行同样
/// 表示本端已归原生，旧写入口不得投递（只读屏障语义与 SID 路由行一致）。
pub(crate) fn owns_session_conn(conn: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    let sid_route_active =
        route_conn(conn, session_id)?.is_some_and(|route| route.route_state == ROUTE_ACTIVE);
    // Windows 原生路径零双写后，逐窗路由行同样是归属权威；其它平台没有逐窗表，
    // 只认 SID 路由行（上面的同源判据）。
    #[cfg(any(windows, target_os = "macos"))]
    {
        Ok(sid_route_active
            || super::opencode_windows_window_routes::has_active_session_route_conn(
                conn, session_id,
            )?)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    Ok(sid_route_active)
}

/// 认领路由（单个事务内复核三件事，任一不能证明就返回 false）：
/// 1. 旧 `inject_queue` 该会话**已无未决行**（口径与 sibling DAO 同源）；
/// 2. 调用方断言 `legacy_quiescent`（无法自证的「旧动作已静止」不接受）；
/// 3. 若换绑代际：该会话**没有未决 native 动作**——不迁移未知旧动作，不凭年龄猜测。
///
/// 同代际重入幂等（只把 draining 拉回 active）；路由行从不删除。
pub(crate) fn claim_route_conn(
    conn: &Connection,
    target: &NativeTarget,
    legacy_quiescent: bool,
    now_ms: i64,
    allow_reactivate: bool,
) -> rusqlite::Result<bool> {
    claim_route_checked_conn(
        conn,
        target,
        legacy_quiescent,
        now_ms,
        allow_reactivate,
        None,
    )
}

/// 认领时复核投影前的路由；不一致则拒绝，避免旧投影覆盖新路由。
#[allow(clippy::too_many_arguments)] // 事务 CAS 需要完整前置快照与全部开关
pub(crate) fn claim_route_checked_conn(
    conn: &Connection,
    target: &NativeTarget,
    legacy_quiescent: bool,
    now_ms: i64,
    allow_reactivate: bool,
    expected: Option<&Option<RouteRow>>,
) -> rusqlite::Result<bool> {
    claim_route_and_pin_checked_conn(
        conn,
        target,
        legacy_quiescent,
        now_ms,
        allow_reactivate,
        expected,
        None,
    )
}

/// 认领 + 固定窗口绑定落库（F12 项 1）：**同一 SQLite 连接、同一事务**内写
/// 「路由 CAS + `opencode_native_pinned_windows` 行」——绑定行写不进（约束冲突/
/// 注入错误）则路由 CAS 一并回滚，绝不留下「路由已换代、绑定记录缺失」的半提交态。
///
/// 版本语义（F12 项 1.1）：换窗时 `route_version+1`、同窗重选不变版本——既有规则
/// （换代际 / draining→active 递增）之外，若路由 CAS 本次未递增而**窗口三元组相对
/// 既有绑定行发生变化**（含从无绑定到有绑定），追加递增一次（同代际换窗也是路由
/// 身份变更）。`pinned = None`（不落绑定）时版本语义与原 [`claim_route_checked_conn`]
/// 逐字一致。
#[allow(clippy::too_many_arguments)] // 事务 CAS + 绑定行需要完整前置快照与全部开关
pub(crate) fn claim_route_and_pin_checked_conn(
    conn: &Connection,
    target: &NativeTarget,
    legacy_quiescent: bool,
    now_ms: i64,
    allow_reactivate: bool,
    expected: Option<&Option<RouteRow>>,
    pinned: Option<&crate::database::dao::opencode_pinned_windows::PinnedWindowRow>,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let claimed = claim_route_and_pin_in_transaction(
        &tx,
        target,
        legacy_quiescent,
        now_ms,
        allow_reactivate,
        expected,
        pinned,
    )?;
    if claimed {
        tx.commit()?;
    }
    Ok(claimed)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn claim_route_and_pin_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    target: &NativeTarget,
    legacy_quiescent: bool,
    now_ms: i64,
    allow_reactivate: bool,
    expected: Option<&Option<RouteRow>>,
    pinned: Option<&crate::database::dao::opencode_pinned_windows::PinnedWindowRow>,
) -> rusqlite::Result<bool> {
    claim_route_and_pin_for_actor_in_transaction(
        tx,
        target,
        legacy_quiescent,
        now_ms,
        allow_reactivate,
        expected,
        pinned,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn claim_route_and_pin_for_actor_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    target: &NativeTarget,
    legacy_quiescent: bool,
    now_ms: i64,
    allow_reactivate: bool,
    expected: Option<&Option<RouteRow>>,
    pinned: Option<&crate::database::dao::opencode_pinned_windows::PinnedWindowRow>,
    actor_device_id: Option<&str>,
) -> rusqlite::Result<bool> {
    if let Some(expected) = expected {
        if route_conn(tx, &target.session_id)?.as_ref() != expected.as_ref() {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
    }
    // 旧 inject_queue 未决计数：谓词与 sibling DAO 物理同源，且**错误可传播**——
    // 查询失败绝不能当成「没有未决」（失败 open 会让空 pending 冒充无阻塞）。
    if crate::database::dao::inject_queue::count_opencode_pending_for_session_conn(
        tx,
        &target.session_id,
    )? > 0
    {
        return Ok(false);
    }
    if !legacy_quiescent {
        return Ok(false);
    }
    let current = route_conn(tx, &target.session_id)?;
    // **隐式认领不得复活 draining**（评审 R-2）：退回旧路径是用户的显式决定，重新进入
    // 也必须显式（`POST /opencode/route/native` → `allow_reactivate=true`）。
    //
    // 这条守卫必须放在**分支之前**：同代际的刷新会复活它，换代际（服务重启后
    // `same_runtime` 因 pid/started_at 不等而走下面的换代分支）**同样**会复活它——
    // 「重启一次就把用户的退回撤销」与「刷新一次就撤销」是同一种错误。
    if !allow_reactivate
        && current
            .as_ref()
            .is_some_and(|route| route.route_state == ROUTE_DRAINING)
    {
        return Ok(false);
    }
    // 本事务要写入的绑定行相对既有绑定行是否构成「换窗」：既有行不存在（从无绑定
    // 到有绑定）或任一身份字段（服务代际/目录/窗口三元组）不全等 ⇒ 换窗。只在路由
    // CAS 本次**没有**因换代/复活而递增时才据此补一次递增（一次认领至多递增一次）。
    let window_changed = pinned.is_some_and(|pinned| {
        crate::database::dao::opencode_pinned_windows::pinned_window_conn(tx, &target.session_id)
            .map(|prior| {
                prior.as_ref().is_none_or(|prior| {
                    prior.service_id != pinned.service_id
                        || prior.runtime_pid != pinned.runtime_pid
                        || prior.runtime_started_at_ms != pinned.runtime_started_at_ms
                        || prior.directory != pinned.directory
                        || prior.window_pid != pinned.window_pid
                        || prior.window_started_at_ms != pinned.window_started_at_ms
                        || prior.window_boot != pinned.window_boot
                })
            })
            .unwrap_or(false)
    });
    if current
        .as_ref()
        .is_some_and(|route| route.same_runtime(target))
    {
        let n = tx.execute(
            "UPDATE opencode_native_routes SET route_version = route_version + CASE WHEN route_state <> ?2 THEN 1 ELSE 0 END, route_state = ?2, updated_at = ?3 \
             WHERE session_id = ?1",
            params![target.session_id, ROUTE_ACTIVE, now_ms],
        )?;
        // draining→active 的复活递增由上面的 CASE 承担；同代际活跃路由重选时若
        // 换窗（含从无绑定到有绑定），在此补一次递增。
        if n > 0
            && window_changed
            && current
                .as_ref()
                .is_some_and(|route| route.route_state == ROUTE_ACTIVE)
        {
            tx.execute(
                "UPDATE opencode_native_routes SET route_version = route_version + 1, updated_at = ?2 \
                 WHERE session_id = ?1",
                params![target.session_id, now_ms],
            )?;
        }
        if let Some(pinned) = pinned {
            // 惰性建表幂等（M1 形态）：同事务内确保伴表在场，旧库首遇即迁移。
            crate::database::dao::opencode_pinned_windows::ensure_table_conn(tx)?;
            crate::database::dao::opencode_pinned_windows::pin_conn(
                tx,
                &target.session_id,
                pinned,
                now_ms,
            )?;
        }
        return Ok(true);
    }
    // 首次绑定或换代际：旧动作还有任何未决结论 → 拒绝（既不换绑也不迁移）
    let unresolved = match actor_device_id {
        Some(actor) => {
            unresolved_for_session_for_actor_conn(tx, &target.session_id, actor, now_ms)?
        }
        None => unresolved_for_session_conn(tx, &target.session_id)?,
    };
    if unresolved > 0 {
        return Ok(false);
    }
    match current {
        Some(_) => {
            tx.execute(
                "UPDATE opencode_native_routes SET service_id = ?2, runtime_pid = ?3, \
                 runtime_started_at_ms = ?4, directory = ?5, route_state = ?6, \
                 route_version = route_version + 1, claimed_at = ?7, updated_at = ?7 WHERE session_id = ?1",
                params![
                    target.session_id,
                    target.runtime.service_id,
                    i64::from(target.runtime.pid),
                    target.runtime.started_at_ms,
                    directory_of(target),
                    ROUTE_ACTIVE,
                    now_ms
                ],
            )?;
        }
        None => {
            tx.execute(
                "INSERT INTO opencode_native_routes (session_id, service_id, runtime_pid, \
                 runtime_started_at_ms, directory, route_state, claimed_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                params![
                    target.session_id,
                    target.runtime.service_id,
                    i64::from(target.runtime.pid),
                    target.runtime.started_at_ms,
                    directory_of(target),
                    ROUTE_ACTIVE,
                    now_ms
                ],
            )?;
        }
    }
    if let Some(pinned) = pinned {
        // 惰性建表幂等（M1 形态）：同事务内确保伴表在场，旧库首遇即迁移。
        crate::database::dao::opencode_pinned_windows::ensure_table_conn(tx)?;
        crate::database::dao::opencode_pinned_windows::pin_conn(
            tx,
            &target.session_id,
            pinned,
            now_ms,
        )?;
    }
    Ok(true)
}

/// 验证开关关闭时交出写入入口：仅当该会话**没有未决 native 动作**才降级为
/// `draining`；否则返回 false 并原样保留归属（关闭开关不得删掉仍有未决动作的路由）。
/// 无路由行 = 无归属可交（false）。
pub(crate) fn disengage_route_conn(
    conn: &Connection,
    session_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    disengage_route_checked_conn(conn, session_id, now_ms, None, None)
}

pub(crate) fn disengage_route_checked_conn(
    conn: &Connection,
    session_id: &str,
    now_ms: i64,
    expected: Option<&NativeTarget>,
    expected_route: Option<&RouteRow>,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    if let Some(expected) = expected_route {
        if route_conn(&tx, session_id)?.as_ref() != Some(expected) {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
    }
    if let Some(target) = expected {
        if !route_conn(&tx, session_id)?.is_some_and(|route| route.same_runtime(target)) {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
    }
    if unresolved_for_session_conn(&tx, session_id)? > 0 {
        return Ok(false);
    }
    // 每次显式交回操作都递增版本（含 draining→draining 的幂等重回）：客户端回执
    // 契约是「返回 sent+1」，若不递增会把未发生的版本号谎报给客户端；单调递增
    // 不引入 ABA 风险（版本只用于变更检测）。
    let n = tx.execute(
        "UPDATE opencode_native_routes SET route_version = route_version + 1, route_state = ?2, updated_at = ?3 \
         WHERE session_id = ?1",
        params![session_id, ROUTE_DRAINING, now_ms],
    )?;
    tx.commit()?;
    Ok(n > 0)
}

#[cfg(test)]
#[path = "opencode_route_migration_tests.rs"]
mod opencode_route_migration_tests;

#[cfg(test)]
#[path = "opencode_window_cas_tests.rs"]
mod opencode_window_cas_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::opencode_native::types::{ActionState, NativeTarget, RuntimeKey};
    use rusqlite::Connection;
    use std::path::Path;

    /// 测试进程代次：claim 必须显式带上，恢复按代次判定
    const EPOCH: &str = "epoch-test";

    fn mem() -> Connection {
        mem_with_migration()
    }

    fn target() -> NativeTarget {
        NativeTarget {
            runtime: RuntimeKey {
                service_id: "svc-1".into(),
                pid: 4242,
                started_at_ms: 1_700_000_000_000,
            },
            session_id: "ses_1".into(),
            directory: Path::new("/tmp/oc/项目").to_path_buf(),
        }
    }

    /// J2（无本地锚发现）：属主×会话清单按设备隔离——同会话两设备各见自己的行；
    /// 前置拒绝行以 NotSent 视图入清单（operation=unknown 占位，SQL 用字面量补
    /// 齐不在拒绝表中的列——裸列名会在 prepare 时静默空表，本测钉住）。
    #[test]
    fn j2_actions_and_rejections_for_session_device_scope_by_owner() {
        let conn = mem();
        let t = target();
        reserve_conn(&conn, &answer_action("act-1", &t), 1_000).unwrap();
        // dev-2 同会话另一动作（不同 action_id 避开 occupancy）
        let mut new2 = answer_action("act-2b", &t);
        new2.device_id = "dev-2";
        new2.occupancy_key = None;
        reserve_conn(&conn, &new2, 1_001).unwrap();

        let rows = actions_for_session_device(&conn, "dev-1", "ses_1").unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r.action_id.as_str()).collect();
        assert_eq!(ids, vec!["act-1"], "属主见自己的待核对行（拒绝表不入清单）");
        let rows2 = actions_for_session_device(&conn, "dev-2", "ses_1").unwrap();
        let ids2: Vec<&str> = rows2.iter().map(|r| r.action_id.as_str()).collect();
        assert_eq!(ids2, vec!["act-2b"], "非属主只见自己的行");
        assert!(
            actions_for_session_device(&conn, "dev-3", "ses_1")
                .unwrap()
                .is_empty(),
            "无行设备=空（不泄露存在性）"
        );
    }

    /// J2/JB-2：清单只含**待核对三态**（queued/acknowledged/unconfirmed）——
    /// 大量已完成（settled）历史不得挤掉较早的未决项（用户复审 JB-2：
    /// 「超过 20 条已完成记录 + 仍有旧未决项」）。
    #[test]
    fn j2_list_filters_to_pending_and_keeps_old_pending() {
        let conn = mem();
        let t = target();
        // 25 条已放弃（not_sent 墓碑，带理由=「已拒绝」族）+ 1 条最早的未决
        // （无墓碑 not_sent，created_at 更早）
        for i in 0..25 {
            let id = format!("act-done-{i:02}");
            let mut done = answer_action(&id, &t);
            done.occupancy_key = None;
            reserve_conn(&conn, &done, 2_000 + i).unwrap();
            finish_action_conn(
                &conn,
                &id,
                ActionState::NotSent,
                None,
                Some("binding_stale"),
                3_000 + i,
            )
            .unwrap();
        }
        let mut old_pending = answer_action("act-old-pending", &t);
        old_pending.occupancy_key = None;
        reserve_conn(&conn, &old_pending, 1_000).unwrap();

        let rows = actions_for_session_device(&conn, "dev-1", "ses_1").unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r.action_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["act-old-pending"],
            "已完成历史不入清单，旧未决保留"
        );
    }

    fn answer_action<'a>(action_id: &'a str, target: &'a NativeTarget) -> NewAction<'a> {
        NewAction {
            action_id,
            device_id: "dev-1",
            target,
            operation: "answer",
            request_key: Some("form-1"),
            payload_sha256: "sha-a",
            occupancy_key: Some("form:ses_1:form-1"),
        }
    }

    /// `codex_actions` 的**逐列**形状（硬编码）：`schema::init` 的共享 `execute_batch`
    /// 一旦被误改（加列/删列/改名），本用例立刻红——这是「不修改既有 Codex 表」的门。
    const CODEX_ACTION_COLUMNS: [&str; 34] = [
        "seq",
        "action_id",
        "device_id",
        "device_name",
        "thread_id",
        "kind",
        "request_key",
        "context_token",
        "payload_hash",
        "client_message_id",
        "state",
        "route",
        "async_answer_route",
        "queued_text",
        "created_at",
        "updated_at",
        "receipt_json",
        "compat_outstanding",
        "compat_message_id",
        "compat_turn_id",
        "compat_rollout_path",
        "compat_rollout_baseline",
        "compat_wire_hash",
        "barrier_force_released_at",
        "effect_probe_key",
        "effect_package_sha256",
        "effect_rule_version",
        "signature_applied",
        "frozen_text",
        "frozen_signature_applied",
        "zero_write_at",
        "zero_write_reason",
        "stop_attempt_state",
        "stop_attempt_reason",
    ];

    /// `codex_actions` 上的索引名（硬编码，按名排序）
    const CODEX_ACTION_INDEXES: [&str; 5] = [
        "idx_codex_actions_compat_outstanding",
        "idx_codex_actions_queued_send",
        "idx_codex_actions_terminal_retention",
        "idx_codex_actions_thread_state_seq",
        "idx_codex_actions_turn_binding",
    ];

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    /// 建表幂等：二次 init 不改变任何既有 Codex 表结构（对硬编码形状比对），也不清空既有动作行
    #[test]
    fn schema_init_twice_is_idempotent() {
        let c = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        assert_eq!(
            table_columns(&c, "codex_actions"),
            names(&CODEX_ACTION_COLUMNS),
            "既有 Codex 表列清单被改动"
        );
        assert_eq!(
            index_names(&c, "codex_actions"),
            names(&CODEX_ACTION_INDEXES),
            "既有 Codex 表索引被改动"
        );
        c.execute(
            "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
             payload_hash, client_message_id, state, created_at, updated_at) \
             VALUES ('a', 'd', 'n', 't', 'send', 'h', 'cm', 'queued', 1, 1)",
            [],
        )
        .unwrap();
        crate::database::schema::init(&c).unwrap();
        assert_eq!(
            table_columns(&c, "codex_actions"),
            names(&CODEX_ACTION_COLUMNS),
            "二次建表不得改动既有 Codex 表结构"
        );
        assert_eq!(
            index_names(&c, "codex_actions"),
            names(&CODEX_ACTION_INDEXES),
            "二次建表不得改动既有 Codex 索引"
        );
        let rows: i64 = c
            .query_row("SELECT COUNT(*) FROM codex_actions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1, "二次建表不得清空既有动作行");
        for table in [
            "opencode_native_actions",
            "opencode_native_claims",
            "opencode_native_routes",
        ] {
            let n: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "{table} 必须存在");
        }
    }

    fn index_names(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = ?1 \
                 AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap();
        let rows = stmt.query_map([table], |r| r.get::<_, String>(0)).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    fn table_columns(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    /// 占用冲突整事务回滚：冲突动作行不得留下（唯一占用由主键在库内强制）
    #[test]
    fn reserve_rolls_back_when_occupancy_is_taken() {
        let c = mem();
        let t = target();
        assert!(matches!(
            reserve_conn(&c, &answer_action("act-a", &t), 1).unwrap(),
            ReserveDao::New
        ));
        assert!(matches!(
            reserve_conn(&c, &answer_action("act-b", &t), 2).unwrap(),
            ReserveDao::Conflict
        ));
        assert!(
            get_action_conn(&c, "act-b").unwrap().is_none(),
            "占用冲突必须整体回滚：动作行不得落地"
        );
        let claims: i64 = c
            .query_row("SELECT COUNT(*) FROM opencode_native_claims", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(claims, 1, "同一待答表单只能有一个活占用");
    }

    #[test]
    fn opencode_native_answer_evidence_is_atomic_and_immutable() {
        let conn = mem();
        let id = "answer-frozen";
        let t = target();
        let first = "a".repeat(64);
        let other = "b".repeat(64);
        reserve_conn(&conn, &answer_action(id, &t), 1).unwrap();
        for rollback in [true, false] {
            let tx = conn.unchecked_transaction().unwrap();
            assert!(!freeze_answer_context_in_transaction(&tx, id, &first).unwrap());
            assert!(claim_action_in_transaction(&tx, id, EPOCH, 2).unwrap());
            assert!(freeze_answer_context_in_transaction(&tx, id, &first).unwrap());
            assert!(!freeze_answer_context_in_transaction(&tx, id, &other).unwrap());
            assert_eq!(answer_context_conn(&tx, id).unwrap().as_ref(), Some(&first));
            if rollback {
                tx.rollback().unwrap();
                assert_eq!(answer_context_conn(&conn, id).unwrap(), None);
            } else {
                tx.commit().unwrap();
                assert_eq!(answer_context_conn(&conn, id).unwrap(), Some(first.clone()));
            }
        }
        let row = get_action_conn(&conn, id).unwrap().unwrap();
        assert_eq!(row.payload_sha256, "sha-a");
        assert_eq!(row.request_key.as_deref(), Some("form-1"));
        assert_eq!(get_permission_rule_conn(&conn, id).unwrap(), None);
    }

    /// claim 是进入 dispatching 的唯一路径，且只能成功一次
    #[test]
    fn claim_is_the_only_gate_into_dispatching() {
        let c = mem();
        let t = target();
        assert!(
            !claim_action_conn(&c, "act-a", EPOCH, 1).unwrap(),
            "不存在的动作不给写出权"
        );
        reserve_conn(&c, &answer_action("act-a", &t), 2).unwrap();
        assert!(claim_action_conn(&c, "act-a", EPOCH, 3).unwrap());
        let state: String = c
            .query_row(
                "SELECT state FROM opencode_native_actions WHERE action_id = 'act-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "dispatching", "「可能已发出」必须先落库");
        assert!(
            !claim_action_conn(&c, "act-a", EPOCH, 4).unwrap(),
            "同一动作只能取得一次写出权"
        );
    }

    /// 重启恢复：遗留 dispatching → unconfirmed（带 process_restart），not_sent 不动，
    /// 且恢复后绝不再给写出权
    #[test]
    fn recover_marks_dispatching_unconfirmed() {
        let c = mem();
        let t = target();
        reserve_conn(&c, &answer_action("act-a", &t), 1).unwrap();
        reserve_conn(
            &c,
            &NewAction {
                action_id: "act-idle",
                device_id: "dev-1",
                target: &t,
                operation: "send",
                request_key: None,
                payload_sha256: "sha-send",
                occupancy_key: None,
            },
            2,
        )
        .unwrap();
        assert!(claim_action_conn(&c, "act-a", EPOCH, 3).unwrap());
        // 同代次（同进程内另建的实例）恢复：不得触碰在飞行
        assert_eq!(
            recover_dispatching_conn(&c, EPOCH, 9).unwrap(),
            0,
            "同进程代次的实例不得篡改在飞动作"
        );
        assert_eq!(
            get_action_conn(&c, "act-a").unwrap().unwrap().state,
            ActionState::Dispatching
        );
        // 换代次 = 上一次进程留下的行
        assert_eq!(recover_dispatching_conn(&c, "next", 10).unwrap(), 1);
        let row = get_action_conn(&c, "act-a").unwrap().unwrap();
        assert_eq!(row.state, ActionState::Unconfirmed);
        assert_eq!(row.reason_code.as_deref(), Some(RESTART_REASON));
        let idle = get_action_conn(&c, "act-idle").unwrap().unwrap();
        assert_eq!(
            idle.state,
            ActionState::NotSent,
            "从未派发的动作不受恢复影响"
        );
        assert_eq!(recover_dispatching_conn(&c, "next", 11).unwrap(), 0);
        assert!(
            !claim_action_conn(&c, "act-a", "next", 12).unwrap(),
            "恢复成 unconfirmed 的动作绝不重发"
        );
    }

    /// NotAccepted 缺「整份未生效」证据 = 非法转移：不改状态也不释放占用
    #[test]
    fn not_accepted_requires_evidence_at_dao_level() {
        let c = mem();
        let t = target();
        reserve_conn(&c, &answer_action("act-a", &t), 1).unwrap();
        claim_action_conn(&c, "act-a", EPOCH, 2).unwrap();
        let finish = finish_action_conn(
            &c,
            "act-a",
            ActionState::NotAccepted,
            None,
            Some("http_400"),
            3,
        )
        .unwrap();
        assert!(matches!(finish, FinishDao::Illegal));
        assert_eq!(
            get_action_conn(&c, "act-a").unwrap().unwrap().state,
            ActionState::Dispatching
        );
        let claims: i64 = c
            .query_row("SELECT COUNT(*) FROM opencode_native_claims", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(claims, 1, "没有证据就不得释放占用");
    }

    /// 只读核对允许在 `Unconfirmed` 同态上刷新理由（带理由才放行），状态与占用不动。
    #[test]
    fn unconfirmed_may_refresh_reason_only_with_a_reason() {
        let c = mem();
        let t = target();
        reserve_conn(&c, &answer_action("act-a", &t), 1).unwrap();
        claim_action_conn(&c, "act-a", EPOCH, 2).unwrap();
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::Unconfirmed,
                None,
                Some("timeout"),
                3
            )
            .unwrap(),
            FinishDao::Applied
        ));

        // 同态但无理由 = 非法转移：状态与既有理由都不得被改写。
        assert!(matches!(
            finish_action_conn(&c, "act-a", ActionState::Unconfirmed, None, None, 4).unwrap(),
            FinishDao::Illegal
        ));
        let row = get_action_conn(&c, "act-a").unwrap().unwrap();
        assert_eq!(row.state, ActionState::Unconfirmed);
        assert_eq!(row.reason_code.as_deref(), Some("timeout"));

        // 带理由的同态刷新生效，状态仍是 Unconfirmed、占用仍由本动作持有。
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::Unconfirmed,
                None,
                Some("readback_failed"),
                5
            )
            .unwrap(),
            FinishDao::Applied
        ));
        let row = get_action_conn(&c, "act-a").unwrap().unwrap();
        assert_eq!(row.state, ActionState::Unconfirmed);
        assert_eq!(row.reason_code.as_deref(), Some("readback_failed"));
        let claims: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM opencode_native_claims WHERE action_id = 'act-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(claims, 1, "同态刷新不得触碰占用");
        assert!(matches!(
            reserve_conn(&c, &answer_action("act-b", &t), 6).unwrap(),
            ReserveDao::Conflict
        ));
    }

    /// R3：丢失回执但回读只在 inbox 时，`Unconfirmed` 允许凭原生 id 收敛为
    /// `Acknowledged`（不释放占用、不重发）；缺原生 id 仍是非法转移。
    #[test]
    fn unconfirmed_may_become_acknowledged_only_with_native_id() {
        let c = mem();
        let t = target();
        reserve_conn(&c, &answer_action("act-a", &t), 1).unwrap();
        claim_action_conn(&c, "act-a", EPOCH, 2).unwrap();
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::Unconfirmed,
                None,
                Some("readback_failed"),
                3
            )
            .unwrap(),
            FinishDao::Applied
        ));

        // 没有原生 id 就没有「已入队」证据：非法转移，状态不动。
        assert!(matches!(
            finish_action_conn(&c, "act-a", ActionState::Acknowledged, None, None, 4).unwrap(),
            FinishDao::Illegal
        ));
        assert_eq!(
            get_action_conn(&c, "act-a").unwrap().unwrap().state,
            ActionState::Unconfirmed
        );

        // 有原生 id 才允许 Unknown → Acknowledged。
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::Acknowledged,
                Some("msg_act-a"),
                None,
                5
            )
            .unwrap(),
            FinishDao::Applied
        ));
        let row = get_action_conn(&c, "act-a").unwrap().unwrap();
        assert_eq!(row.state, ActionState::Acknowledged);
        assert_eq!(row.native_id.as_deref(), Some("msg_act-a"));
        assert_eq!(
            unresolved_for_session_conn(&c, "ses_1").unwrap(),
            1,
            "Acknowledged 仍是未决动作（不释放交出屏障）"
        );
        let claims: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM opencode_native_claims WHERE action_id = 'act-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(claims, 1, "收敛 Acknowledged 不释放占用");
    }

    // ==================== patch3 D2：用户显式确认终态未知 ====================

    /// Acknowledged → UnknownConfirmed 只认审计词 `USER_CONFIRMED_UNKNOWN`；
    /// 无理由 / 其它理由一律非法转移（零写入）。
    #[test]
    fn acknowledged_confirmed_unknown_requires_the_exact_audit_word() {
        let c = mem();
        let t = target();
        reserve_conn(&c, &answer_action("act-a", &t), 1).unwrap();
        claim_action_conn(&c, "act-a", EPOCH, 2).unwrap();
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::Acknowledged,
                Some("msg_act-a"),
                None,
                3
            )
            .unwrap(),
            FinishDao::Applied
        ));
        // 无理由：非法
        assert!(matches!(
            finish_action_conn(&c, "act-a", ActionState::UnknownConfirmed, None, None, 4).unwrap(),
            FinishDao::Illegal
        ));
        // 其它理由（含墓碑词）：非法
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::UnknownConfirmed,
                None,
                Some(UNVERIFIABLE_GENERATION),
                5
            )
            .unwrap(),
            FinishDao::Illegal
        ));
        assert_eq!(
            get_action_conn(&c, "act-a").unwrap().unwrap().state,
            ActionState::Acknowledged,
            "非法转移零写入"
        );
        // 审计词在场才放行
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::UnknownConfirmed,
                None,
                Some(USER_CONFIRMED_UNKNOWN),
                6
            )
            .unwrap(),
            FinishDao::Applied
        ));
        let row = get_action_conn(&c, "act-a").unwrap().unwrap();
        assert_eq!(row.state, ActionState::UnknownConfirmed);
        assert_eq!(row.reason_code.as_deref(), Some(USER_CONFIRMED_UNKNOWN));
        // 原生 id（已受理证据）保留：归档态不抹掉既有事实
        assert_eq!(row.native_id.as_deref(), Some("msg_act-a"));
    }

    /// Unconfirmed → UnknownConfirmed 同样只认审计词；确认后：
    /// 未决屏障解除（unresolved == 0）、占用释放（同待答请求可再次登记）、
    /// 绝不可再 claim（永不重发）。
    #[test]
    fn unknown_confirmed_lifts_the_reselect_barrier_and_releases_occupancy() {
        let c = mem();
        let t = target();
        reserve_conn(&c, &answer_action("act-a", &t), 1).unwrap();
        claim_action_conn(&c, "act-a", EPOCH, 2).unwrap();
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::Unconfirmed,
                None,
                Some("timeout"),
                3
            )
            .unwrap(),
            FinishDao::Applied
        ));
        assert_eq!(unresolved_for_session_conn(&c, "ses_1").unwrap(), 1);
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::UnknownConfirmed,
                None,
                Some(USER_CONFIRMED_UNKNOWN),
                4
            )
            .unwrap(),
            FinishDao::Applied
        ));
        assert_eq!(
            unresolved_for_session_conn(&c, "ses_1").unwrap(),
            0,
            "归档态不再阻挡显式重选"
        );
        let claims: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM opencode_native_claims WHERE action_id = 'act-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(claims, 0, "归档态释放待答占用");
        assert!(
            !claim_action_conn(&c, "act-a", EPOCH, 5).unwrap(),
            "归档态绝不可再派发"
        );
        // 同一待答请求可以被新动作登记（旧动作已归档，不再占用）
        assert!(
            matches!(
                reserve_conn(&c, &answer_action("act-b", &t), 6).unwrap(),
                ReserveDao::New
            ),
            "归档后同一待答请求可重新登记"
        );
    }

    /// 归档态被排除在「代际已不可核对」候选集之外：force 交回不再把它当候选
    /// （用户已单独处置过的行，交回路径一条都不许再碰）。
    #[test]
    fn unknown_confirmed_is_excluded_from_force_candidates() {
        let c = mem();
        let t = target();
        reserve_conn(&c, &answer_action("act-a", &t), 1).unwrap();
        claim_action_conn(&c, "act-a", EPOCH, 2).unwrap();
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::Acknowledged,
                Some("msg_act-a"),
                None,
                3
            )
            .unwrap(),
            FinishDao::Applied
        ));
        // 行代际与「当前代际」不同（换代场景）→ 属于作废候选
        let current = RuntimeKey {
            service_id: "svc-2".into(),
            pid: 4243,
            started_at_ms: 1_700_000_000_001,
        };
        assert_eq!(
            unverifiable_for_session_conn(&c, "ses_1", &current, EPOCH)
                .unwrap()
                .len(),
            1,
            "换代后未决行属于作废候选"
        );
        assert!(matches!(
            finish_action_conn(
                &c,
                "act-a",
                ActionState::UnknownConfirmed,
                None,
                Some(USER_CONFIRMED_UNKNOWN),
                4
            )
            .unwrap(),
            FinishDao::Applied
        ));
        assert_eq!(
            unverifiable_for_session_conn(&c, "ses_1", &current, EPOCH)
                .unwrap()
                .len(),
            0,
            "已归档的行不再进入作废候选"
        );
        assert_eq!(
            unresolved_ids_for_session_conn(&c, "ses_1", EPOCH)
                .unwrap()
                .len(),
            0,
            "已归档的行不再是未决动作"
        );
    }

    // ==================== G2 Windows 文本 Send 原动作绑定 ====================
    //
    // 生产迁移 RED 已观测；schema/migration/DAO 接入后保留两条生产回归：
    // 1. 旧库迁移必须补出可空 TEXT 列 `windows_send_binding`，旧行保持 NULL，
    //    且不得按当前选窗回填。
    // 2. 生产 reserve 首次登记 queued send 时冻结绑定；同 ID 同 blob 幂等，
    //    异 blob 冲突，既有 NULL 行绝不被补写。

    /// 回归：旧库必须由真实 `migration::migrate` 补列；
    /// 旧行保持 NULL，且不按 `opencode_native_pinned_windows` 的当前选窗回填。
    #[test]
    fn g2_windows_send_binding_production_migration_adds_nullable_column_without_backfill() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 若当前 schema 已带候选列，先删掉，模拟 G2 之前的旧库。
        let has_column: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('opencode_native_actions') \
                 WHERE name = 'windows_send_binding')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        if has_column {
            conn.execute(
                "ALTER TABLE opencode_native_actions DROP COLUMN windows_send_binding",
                [],
            )
            .unwrap();
        }
        // 旧动作行：只写现阶段已存在的列；候选列必须在 migrate 后仍为 NULL。
        conn.execute(
            "INSERT INTO opencode_native_actions (action_id, device_id, session_id, service_id, \
             runtime_pid, runtime_started_at_ms, directory, operation, request_key, payload_sha256, \
             occupancy_key, state, created_at, updated_at) \
             VALUES ('act-g2-migration', 'dev-1', 'ses_1', 'svc-1', 4242, 1700000000000, \
             '/tmp/oc/项目', 'send', NULL, 'sha-windows-send', NULL, 'not_sent', 1000, 1000)",
            [],
        )
        .unwrap();
        // 当前选窗在场：迁移不得把它回填给旧动作。
        crate::database::dao::opencode_pinned_windows::ensure_table_conn(&conn).unwrap();
        conn.execute(
            "INSERT INTO opencode_native_pinned_windows (session_id, service_id, runtime_pid, \
             runtime_started_at_ms, directory, window_pid, window_started_at_ms, window_boot, updated_at) \
             VALUES ('ses_1', 'svc-1', 4242, 1700000000000, '/tmp/oc/项目', 5150, 2000, \
             'boot-current', 3000)",
            [],
        )
        .unwrap();

        crate::database::migration::migrate(&conn).unwrap();

        let column: (String, i64, Option<String>) = conn
            .query_row(
                "SELECT type, [notnull], dflt_value FROM \
                 pragma_table_info('opencode_native_actions') \
                 WHERE name = 'windows_send_binding'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("生产迁移必须补 windows_send_binding 列");
        assert_eq!(column.0.as_str(), "TEXT", "绑定列必须是 TEXT");
        assert_eq!(column.1, 0, "绑定列必须可空");
        assert!(
            column.2.is_none() || column.2.as_deref() == Some("NULL"),
            "绑定列不得带非 NULL DEFAULT（旧行必须保持 NULL）"
        );
        let binding: Option<String> = conn
            .query_row(
                "SELECT windows_send_binding FROM opencode_native_actions \
                 WHERE action_id = 'act-g2-migration'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(binding, None, "旧行必须是 NULL，不得按当前选窗回填");
        let pinned_pid: i64 = conn
            .query_row(
                "SELECT window_pid FROM opencode_native_pinned_windows \
                 WHERE session_id = 'ses_1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(pinned_pid, 5150, "迁移不得改写当前选窗来源");
    }

    fn send_action<'a>(action_id: &'a str, target: &'a NativeTarget) -> NewAction<'a> {
        NewAction {
            action_id,
            device_id: "dev-1",
            target,
            operation: "send",
            request_key: None,
            payload_sha256: "sha-windows-send",
            occupancy_key: None,
        }
    }

    fn action_count_and_updated_at(conn: &Connection, action_id: &str) -> (i64, i64) {
        conn.query_row(
            "SELECT COUNT(*), MAX(updated_at) FROM opencode_native_actions WHERE action_id = ?1",
            [action_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    /// 生产 reserve 绑定：首次登记 queued send 才写入；同 ID 同 blob 幂等 Existing，
    /// 异 blob Conflict；既有 NULL 行绝不被补写。
    #[test]
    fn g2_reserve_with_windows_binding_freezes_binding_on_first_reservation_only() {
        let conn = mem();
        let target = target();
        let bound = send_action("act-g2-bound", &target);
        let blob = "window:5150:boot-current";

        assert!(
            matches!(
                reserve_with_windows_binding_conn(&conn, &bound, 1_000, Some(blob)).unwrap(),
                ReserveDao::New
            ),
            "首次登记必须 New"
        );
        assert_eq!(
            windows_send_binding_conn(&conn, "act-g2-bound")
                .unwrap()
                .as_deref(),
            Some(blob),
            "首次登记必须写入绑定"
        );

        // 同 blob 重放：Existing。
        assert!(
            matches!(
                reserve_with_windows_binding_conn(&conn, &bound, 2_000, Some(blob)).unwrap(),
                ReserveDao::Existing(_)
            ),
            "同 ID 同 blob 必须 Existing"
        );

        // 异 blob：Conflict；绑定、行数与 updated_at 都保持首次登记值。
        assert!(
            matches!(
                reserve_with_windows_binding_conn(
                    &conn,
                    &bound,
                    3_000,
                    Some("window:9999:boot-other")
                )
                .unwrap(),
                ReserveDao::Conflict
            ),
            "同 ID 异 blob 必须 Conflict"
        );
        assert_eq!(
            windows_send_binding_conn(&conn, "act-g2-bound")
                .unwrap()
                .as_deref(),
            Some(blob)
        );
        assert_eq!(
            action_count_and_updated_at(&conn, "act-g2-bound"),
            (1, 1_000)
        );

        // 旧 NULL 行：无绑定 reserve 造出后，带 blob 重放只能 Conflict，绝不补写。
        let old = send_action("act-g2-old-null", &target);
        assert!(matches!(
            reserve_conn(&conn, &old, 4_000).unwrap(),
            ReserveDao::New
        ));
        assert_eq!(
            windows_send_binding_conn(&conn, "act-g2-old-null").unwrap(),
            None,
            "旧行必须保持 NULL"
        );
        assert!(
            matches!(
                reserve_with_windows_binding_conn(&conn, &old, 5_000, Some(blob)).unwrap(),
                ReserveDao::Conflict
            ),
            "旧 NULL 行带绑定重放必须 Conflict"
        );
        assert_eq!(
            windows_send_binding_conn(&conn, "act-g2-old-null").unwrap(),
            None,
            "旧 NULL 行绝不能被补写"
        );
        assert_eq!(
            action_count_and_updated_at(&conn, "act-g2-old-null"),
            (1, 4_000)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_shared_session_new_evidence_cannot_be_repaired_by_replay() {
        let conn = mem();
        let target = target();
        let new = send_action("act-cohort", &target);
        let tx = conn.unchecked_transaction().unwrap();
        let reserve = |value| {
            reserve_with_window_scope_in_transaction(
                &tx,
                &new,
                100,
                None,
                None,
                None,
                None,
                Some(value),
            )
            .unwrap()
        };
        assert!(matches!(reserve("first"), ReserveDao::New));
        assert!(matches!(reserve("next"), ReserveDao::Existing(_)));
        assert!(window_scope_matches(&tx, new.action_id, "first").unwrap());
        assert!(!window_scope_matches(&tx, new.action_id, "next").unwrap());
        tx.execute(
            "UPDATE opencode_native_actions SET window_scope_revision=NULL",
            [],
        )
        .unwrap();
        assert!(matches!(reserve("next"), ReserveDao::Existing(_)));
        assert!(!window_scope_matches(&tx, new.action_id, "next").unwrap());
        tx.execute("UPDATE opencode_native_actions SET window_scope_revision='first',window_scope_version=2",[]).unwrap();
        assert!(!window_scope_matches(&tx, new.action_id, "first").unwrap());
        let old = send_action("act-legacy", &target);
        assert!(matches!(
            reserve_scoped_in_transaction(&tx, &old, 100, None, None).unwrap(),
            ReserveDao::New
        ));
        assert!(matches!(
            reserve_with_window_scope_in_transaction(
                &tx,
                &old,
                200,
                None,
                None,
                None,
                None,
                Some("replacement")
            )
            .unwrap(),
            ReserveDao::Existing(_)
        ));
        let unchanged:bool=tx.query_row("SELECT window_scope_revision IS NULL AND window_scope_version IS NULL FROM opencode_native_actions WHERE action_id=?1",[old.action_id],|row|row.get(0)).unwrap();
        assert!(unchanged);
    }

    #[test]
    fn rework_reserve_persists_revisions_atomically_and_never_overwrites_legacy() {
        let conn = mem();
        let target = target();
        let new = send_action("act-f4-new", &target);
        let tx = conn.unchecked_transaction().unwrap();
        let reserved = reserve_scoped_with_revisions_in_transaction(
            &tx,
            &new,
            1_000,
            None,
            None,
            Some("cap-v1"),
            Some("obj-v1"),
        )
        .unwrap();
        assert!(matches!(reserved, ReserveDao::New));
        tx.commit().unwrap();
        assert_eq!(
            get_revisions_conn(&conn, "act-f4-new").unwrap(),
            Some((Some("cap-v1".to_owned()), Some("obj-v1".to_owned())))
        );

        // 重放同动作带不同修订号：返回 Existing，原修订绝不被覆盖。
        let tx = conn.unchecked_transaction().unwrap();
        let replayed = reserve_scoped_with_revisions_in_transaction(
            &tx,
            &new,
            2_000,
            None,
            None,
            Some("cap-v2"),
            Some("obj-v2"),
        )
        .unwrap();
        assert!(matches!(replayed, ReserveDao::Existing(_)));
        tx.commit().unwrap();
        assert_eq!(
            get_revisions_conn(&conn, "act-f4-new").unwrap(),
            Some((Some("cap-v1".to_owned()), Some("obj-v1".to_owned())))
        );

        // 历史 NULL 修订行：重放带新修订号时保持 NULL，不补写伪造依据。
        let legacy = send_action("act-f4-legacy", &target);
        assert!(matches!(
            reserve_conn(&conn, &legacy, 3_000).unwrap(),
            ReserveDao::New
        ));
        assert_eq!(
            get_revisions_conn(&conn, "act-f4-legacy").unwrap(),
            Some((None, None))
        );
        let tx = conn.unchecked_transaction().unwrap();
        let replayed_legacy = reserve_scoped_with_revisions_in_transaction(
            &tx,
            &legacy,
            4_000,
            None,
            None,
            Some("cap-recomputed"),
            Some("obj-recomputed"),
        )
        .unwrap();
        assert!(matches!(replayed_legacy, ReserveDao::Existing(_)));
        tx.commit().unwrap();
        assert_eq!(
            get_revisions_conn(&conn, "act-f4-legacy").unwrap(),
            Some((None, None))
        );
    }

    fn mem_with_migration() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        conn
    }

    fn seed_device(conn: &Connection, id: &str, revoked: i64, last_seen_at: i64) {
        conn.execute(
            "INSERT INTO remote_devices(id, name, ua, origin_ip, fingerprint, via, first_paired_at, last_seen_at, revoked) \
             VALUES (?1, ?1, 'ua', '127.0.0.1', ?1, 'lan', ?2, ?2, ?3)",
            params![id, last_seen_at, revoked],
        )
        .unwrap();
    }

    fn seed_legacy_action(
        conn: &Connection,
        action_id: &str,
        device_id: &str,
        session_id: &str,
        directory: &str,
        state: &str,
        reason_code: Option<&str>,
        dispatch_epoch: Option<&str>,
    ) {
        conn.execute(
            "INSERT INTO opencode_native_actions \
             (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms, \
              directory, operation, payload_sha256, state, reason_code, dispatch_epoch, \
              windows_send_binding, created_at, updated_at) \
             VALUES (?1, ?2, ?3, 'svc-1', 4242, 1000, ?4, 'send', 'sha', ?5, ?6, ?7, NULL, 10, 10)",
            params![
                action_id,
                device_id,
                session_id,
                directory,
                state,
                reason_code,
                dispatch_epoch
            ],
        )
        .unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_inbox_e2a_mixed_blocks_match_retract_history() {
        use crate::services::opencode_native::types::RetractBlock;
        let conn = mem_with_migration();
        let now = 1_700_000_000_000;
        let mut t = target();
        t.runtime.started_at_ms = 1000;
        for (id, device, state) in [
            ("mine", "dev-a", "acknowledged"),
            ("other", "dev-b", "unconfirmed"),
            ("expired", "dev-c", "dispatching"),
        ] {
            seed_device(&conn, device, 0, if device == "dev-c" { 0 } else { now });
            seed_legacy_action(
                &conn,
                id,
                device,
                "ses_1",
                "/another/location",
                state,
                None,
                None,
            );
        }
        conn.execute(
            "UPDATE opencode_native_actions SET operation='retract',request_key='item'",
            [],
        )
        .unwrap();
        let check = |expected: Option<RetractBlock>| {
            let blocks = retract_blocks_conn(&conn, &t, "dev-a", now).unwrap();
            assert_eq!(blocks.get("item").copied(), expected);
            let actions = own_pending_retracts_conn(&conn, &t, "dev-a", now, "item").unwrap();
            if expected == Some(RetractBlock::OwnPending) {
                assert_eq!(actions.len(), 1);
                assert_eq!(actions[0].action_id, "mine");
                assert_eq!(actions[0].state, ActionState::Acknowledged);
            } else {
                assert!(actions.is_empty());
            }
            assert_eq!(
                retract_history_conn(&conn, &t, "item", "next", "dev-a", now)
                    .unwrap()
                    .is_none(),
                expected.is_some()
            );
        };
        check(Some(RetractBlock::OwnPending));
        conn.execute("UPDATE opencode_native_actions SET reason_code='user_abandoned' WHERE action_id IN ('mine','other')",[]).unwrap();
        check(Some(RetractBlock::OtherPending));
        conn.execute(
            "UPDATE opencode_native_actions SET state='settled' WHERE action_id='other'",
            [],
        )
        .unwrap();
        check(Some(RetractBlock::RevokedPending));
        assert!(matches!(
            archive_revoked_owner_action_conn(&conn, "expired", "dev-a", "actor", EPOCH, now)
                .unwrap(),
            ArchiveRevokedOutcome::LiveDispatching
        ));
        check(Some(RetractBlock::RevokedPending));
        conn.execute(
            "UPDATE opencode_native_actions SET state='unconfirmed' WHERE action_id='expired'",
            [],
        )
        .unwrap();
        assert!(matches!(
            archive_revoked_owner_action_conn(&conn, "expired", "dev-a", "actor", EPOCH, now)
                .unwrap(),
            ArchiveRevokedOutcome::Archived(_)
        ));
        check(None);
    }

    #[test]
    fn r3_inbox_e1_f1_claim_evidence_and_recovery_boundaries() {
        let conn = mem_with_migration();
        let now = 1_700_000_000_000;
        seed_device(&conn, "dev-a", 0, now);
        seed_device(&conn, "dev-b", 0, now);
        let mut t = target();
        t.runtime.started_at_ms = 1000;
        let check = |target: &NativeTarget, device: &str| {
            retract_history_conn(&conn, target, "item", "next", device, now).unwrap()
        };
        let clean = check(&t, "dev-b").unwrap();
        seed_legacy_action(
            &conn,
            "old",
            "dev-a",
            "ses_1",
            "/another/location",
            "not_sent",
            None,
            None,
        );
        conn.execute("UPDATE opencode_native_actions SET operation='retract',request_key='item' WHERE action_id='old'",[]).unwrap();
        assert!(check(&t, "dev-b").as_ref() == Some(&clean));
        conn.execute("UPDATE opencode_native_actions SET state='dispatching',reason_code='user_abandoned' WHERE action_id='old'",[]).unwrap();
        assert!(check(&t, "dev-a").is_none());
        assert!(check(&t, "dev-b").is_none());
        // 认领事务只排除本设备自己的行动，提交与另一设备相同的 ID 不得绕过或暴露它。
        {
            let tx = conn.unchecked_transaction().unwrap();
            assert!(
                retract_history_conn(&tx, &t, "item", "old", "dev-a", now)
                    .unwrap()
                    .as_ref()
                    == Some(&clean)
            );
            assert!(retract_history_conn(&tx, &t, "item", "old", "dev-b", now)
                .unwrap()
                .is_none());
            tx.commit().unwrap();
        }
        for change in ["service", "pid", "start", "sid"] {
            let mut other = t.clone();
            match change {
                "service" => other.runtime.service_id.push('2'),
                "pid" => other.runtime.pid += 1,
                "start" => other.runtime.started_at_ms += 1,
                "sid" => other.session_id.push('2'),
                _ => unreachable!(),
            }
            assert!(check(&other, "dev-b").as_ref() == Some(&clean));
        }
        for state in ["acknowledged", "unconfirmed"] {
            conn.execute("UPDATE opencode_native_actions SET state=?1,reason_code=NULL WHERE action_id='old'",[state]).unwrap();
            assert!(check(&t, "dev-a").is_none());
            assert!(check(&t, "dev-b").is_none());
            conn.execute("UPDATE opencode_native_actions SET reason_code='user_abandoned' WHERE action_id='old'",[]).unwrap();
            assert!(check(&t, "dev-a").is_some());
            assert!(check(&t, "dev-b").is_none());
        }
        conn.execute("UPDATE remote_devices SET revoked=1 WHERE id='dev-a'", [])
            .unwrap();
        assert!(check(&t, "dev-b").is_none());
        let outcome =
            archive_revoked_owner_action_conn(&conn, "old", "dev-b", "actor", EPOCH, now).unwrap();
        assert!(matches!(outcome, ArchiveRevokedOutcome::Archived(_)));
        assert!(check(&t, "dev-b").is_some_and(|history| history != clean));
    }

    #[test]
    fn r3_queue_recovery_b1_late_unknown() {
        let conn = mem_with_migration();
        for op in [
            "send",
            "set_agent",
            "stop_session",
            "answer",
            "decide",
            "retract",
            "promote_inbox",
            "prioritize_outbox",
            "rebind_outbox",
        ] {
            seed_legacy_action(
                &conn,
                op,
                "device",
                "sid",
                "/",
                "unconfirmed",
                Some(USER_ABANDONED),
                None,
            );
            conn.execute(
                "UPDATE opencode_native_actions SET operation=?1 WHERE action_id=?1",
                [op],
            )
            .unwrap();
            for (state, native, reason) in [
                (ActionState::Unconfirmed, None, Some("late")),
                (ActionState::Acknowledged, Some("inbox"), None),
                (ActionState::Unconfirmed, None, Some("unknown")),
            ] {
                assert!(matches!(
                    finish_action_conn(&conn, op, state, native, reason, 20).unwrap(),
                    FinishDao::Applied
                ));
                let row = get_action_conn(&conn, op).unwrap().unwrap();
                assert_eq!(row.reason_code.as_deref(), Some(USER_ABANDONED), "{op}");
            }
            assert!(matches!(
                finish_action_conn(
                    &conn,
                    op,
                    ActionState::Confirmed,
                    Some("official"),
                    None,
                    30
                )
                .unwrap(),
                FinishDao::Applied
            ));
            assert_eq!(
                get_action_conn(&conn, op).unwrap().unwrap().state,
                ActionState::Confirmed
            );
        }
    }

    #[test]
    fn r3_queue_recovery_b1_archive_no_proof() {
        let conn = mem_with_migration();
        for epoch in [
            None,
            Some("legacy"),
            Some("writer1:unknown:42:42:00000000000000000000000000000000"),
        ] {
            seed_legacy_action(
                &conn,
                "old",
                "revoked",
                "sid",
                "/",
                "dispatching",
                None,
                epoch,
            );
            assert!(matches!(
                archive_revoked_owner_action_conn(&conn, "old", "desktop", "desktop", "live", 100)
                    .unwrap(),
                ArchiveRevokedOutcome::LiveDispatching
            ));
            conn.execute("DELETE FROM opencode_native_actions", [])
                .unwrap();
        }
    }

    #[test]
    fn r3_queue_recovery_b1_f2_writer_column_atomic() {
        let c = mem_with_migration();
        let t = target();
        let new = answer_action("id", &t);
        let column:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_xinfo('opencode_native_actions') WHERE name='reserve_writer_v1' AND upper(type)='TEXT' AND dflt_value IS NULL AND [notnull]=0)",[],|r|r.get(0)).unwrap();
        assert!(column);
        c.execute_batch("CREATE TRIGGER strip_writer AFTER INSERT ON opencode_native_claims BEGIN UPDATE opencode_native_actions SET reserve_writer_v1=NULL WHERE action_id=NEW.action_id; END;").unwrap();
        assert!(reserve_conn(&c, &new, 1).is_err());
        assert!(get_action_conn(&c, "id").unwrap().is_none());
        c.execute_batch("DROP TRIGGER strip_writer; ALTER TABLE opencode_native_actions DROP COLUMN reserve_writer_v1;").unwrap();
        assert!(reserve_conn(&c, &new, 1).is_err());
        c.execute_batch("INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at) VALUES ('old','owner','s','svc',1,1,'/','send','hash','not_sent',1,1);").unwrap();
        for _ in 0..2 {
            crate::database::migration::migrate(&c).unwrap();
        }
        assert!(matches!(
            reserve_conn(&c, &new, 2).unwrap(),
            ReserveDao::New
        ));
        let epoch = |id: &str| {
            c.query_row(
                "SELECT reserve_writer_v1 FROM opencode_native_actions WHERE action_id=?1",
                [id],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
        };
        assert!(epoch("old").is_none());
        assert!(epoch("id").is_some_and(|s| !s.is_empty()));
        c.execute(
            "UPDATE opencode_native_actions SET reserve_writer_v1=NULL WHERE action_id='id'",
            [],
        )
        .unwrap();
        assert!(matches!(
            reserve_conn(&c, &new, 3).unwrap(),
            ReserveDao::Existing(_)
        ));
        assert!(epoch("id").is_none());
    }

    #[test]
    fn r3_queue_recovery_b1_archive_claims() {
        let conn = mem_with_migration();
        for op in ["answer", "decide"] {
            seed_legacy_action(&conn, op, "revoked", "sid", "/", "unconfirmed", None, None);
            conn.execute(
                "UPDATE opencode_native_actions SET operation=?1 WHERE action_id=?1",
                [op],
            )
            .unwrap();
            conn.execute("INSERT INTO opencode_native_claims(occupancy_key,action_id,session_id,created_at,updated_at) VALUES (?1,?1,'sid',1,1)",[op]).unwrap();
            assert!(matches!(
                archive_revoked_owner_action_conn(&conn, op, "desktop", "desktop", "live", 100)
                    .unwrap(),
                ArchiveRevokedOutcome::Archived(_)
            ));
            assert_eq!(
                conn.query_row(
                    "SELECT count(*) FROM opencode_native_claims WHERE action_id=?1",
                    [op],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                1,
                "{op}"
            );
        }
    }

    #[test]
    fn r3_queue_recovery_b1_historical_archive_without_claim() {
        for (op, key, request) in [
            ("answer", "form:ses_1:form-1", "form-1"),
            ("decide", "permission:ses_1:request-1", "request-1|once"),
        ] {
            let conn = mem_with_migration();
            let t = target();
            let mut original = answer_action("old", &t);
            original.operation = op;
            original.request_key = Some(request);
            original.occupancy_key = Some(key);
            assert!(matches!(
                reserve_conn(&conn, &original, 1).unwrap(),
                ReserveDao::New
            ));
            assert!(claim_action_conn(&conn, "old", "writer", 2).unwrap());
            finish_action_conn(
                &conn,
                "old",
                ActionState::Unconfirmed,
                None,
                Some("unknown"),
                3,
            )
            .unwrap();
            assert!(matches!(
                archive_revoked_owner_action_conn(&conn, "old", "desktop", "desktop", "live", 4)
                    .unwrap(),
                ArchiveRevokedOutcome::Archived(_)
            ));
            assert!(matches!(
                reserve_conn(&conn, &original, 5).unwrap(),
                ReserveDao::Existing(_)
            ));
            let mut next = original;
            next.device_id = "other";
            next.action_id = "retry";
            if op == "decide" {
                next.request_key = Some("request-1|reject");
            }
            assert!(matches!(
                reserve_conn(&conn, &next, 5).unwrap(),
                ReserveDao::Conflict
            ));
            // 旧库在失效端归档时已删除占用，历史 action 上仍有原对象键。
            conn.execute("DELETE FROM opencode_native_claims", [])
                .unwrap();
            assert!(
                matches!(reserve_conn(&conn, &next, 6).unwrap(), ReserveDao::Conflict),
                "{op}"
            );
            assert!(get_action_conn(&conn, "retry").unwrap().is_none());
            next.occupancy_key = Some(if op == "answer" {
                "form:ses_1:different"
            } else {
                "permission:ses_1:different"
            });
            next.request_key = Some("different");
            assert!(matches!(
                reserve_conn(&conn, &next, 7).unwrap(),
                ReserveDao::New
            ));
        }
    }
    /// WP-5 未决屏障矩阵：
    /// 1. 同设备 unconfirmed + user_abandoned -> 不阻断同设备重选与派发；
    /// 2. 同设备 acknowledged + user_abandoned -> 不阻断同设备重选与派发；
    /// 3. 跨有效设备 unconfirmed/acknowledged + user_abandoned -> 仍硬阻断另一有效设备；
    /// 4. 原属主已撤权 + 无在飞 dispatching -> 显式归档解锁后解除阻断（并落 write_audit）；
    /// 5. 原属主已撤权 + 活代际 dispatching -> 严格拒绝归档。
    #[test]
    fn wp5_unified_barrier_matrix_and_revoked_owner_archive() {
        let now = 1_700_000_000_000i64;
        let conn = mem_with_migration();
        seed_device(&conn, "dev-a", 0, now);
        seed_device(&conn, "dev-b", 0, now);
        seed_device(&conn, "dev-revoked", 1, now);

        // 1. 同设备 unconfirmed + user_abandoned
        seed_legacy_action(
            &conn,
            "a-unc-abn",
            "dev-a",
            "ses-1",
            "/proj",
            "unconfirmed",
            Some(USER_ABANDONED),
            None,
        );
        assert_eq!(
            unresolved_for_window_conn(&conn, "ses-1", "win-1", "dev-a", now).unwrap(),
            0
        );
        assert_eq!(
            unresolved_for_session_for_actor_conn(&conn, "ses-1", "dev-a", now).unwrap(),
            0
        );
        assert!(!has_unresolved_target_barrier_conn(
            &conn, "next", "ses-1", "/proj", None, "dev-a", now
        )
        .unwrap());
        // 3. 跨有效设备 dev-b 仍硬阻断
        assert_eq!(
            unresolved_for_window_conn(&conn, "ses-1", "win-1", "dev-b", now).unwrap(),
            1
        );
        assert_eq!(
            unresolved_for_session_for_actor_conn(&conn, "ses-1", "dev-b", now).unwrap(),
            1
        );
        assert!(has_unresolved_target_barrier_conn(
            &conn, "next", "ses-1", "/proj", None, "dev-b", now
        )
        .unwrap());

        // 2. 同设备 acknowledged + user_abandoned
        conn.execute("DELETE FROM opencode_native_actions", [])
            .unwrap();
        seed_legacy_action(
            &conn,
            "a-ack-abn",
            "dev-a",
            "ses-1",
            "/proj",
            "acknowledged",
            Some(USER_ABANDONED),
            None,
        );
        assert_eq!(
            unresolved_for_window_conn(&conn, "ses-1", "win-1", "dev-a", now).unwrap(),
            0
        );
        assert_eq!(
            unresolved_for_session_for_actor_conn(&conn, "ses-1", "dev-a", now).unwrap(),
            0
        );
        assert!(!has_unresolved_target_barrier_conn(
            &conn, "next", "ses-1", "/proj", None, "dev-a", now
        )
        .unwrap());
        assert_eq!(
            unresolved_for_window_conn(&conn, "ses-1", "win-1", "dev-b", now).unwrap(),
            1
        );
        assert!(has_unresolved_target_barrier_conn(
            &conn, "next", "ses-1", "/proj", None, "dev-b", now
        )
        .unwrap());

        // 2b. scoped 派发屏障同样必须拦住同 (session_id, directory) 的旧无窗未决行
        //     （同时对同设备已放弃行保持豁免）
        assert!(!has_unresolved_target_barrier_conn(
            &conn,
            "next",
            "ses-1",
            "/proj",
            Some("scope-1"),
            "dev-a",
            now
        )
        .unwrap());
        assert!(has_unresolved_target_barrier_conn(
            &conn,
            "next",
            "ses-1",
            "/proj",
            Some("scope-1"),
            "dev-b",
            now
        )
        .unwrap());
        seed_legacy_action(
            &conn,
            "leg-live-unc",
            "dev-a",
            "ses-1",
            "/proj",
            "unconfirmed",
            None,
            None,
        );
        assert!(has_unresolved_target_barrier_conn(
            &conn,
            "next",
            "ses-1",
            "/proj",
            Some("scope-1"),
            "dev-a",
            now
        )
        .unwrap());
        conn.execute(
            "DELETE FROM opencode_native_actions WHERE action_id = 'leg-live-unc'",
            [],
        )
        .unwrap();

        // 4. 有效设备仍拒绝归档
        assert!(matches!(
            archive_revoked_owner_action_conn(&conn, "a-ack-abn", "dev-b", "B", "live-ep", now)
                .unwrap(),
            ArchiveRevokedOutcome::OwnerStillValid
        ));

        // 5. 原属主已撤权 + 活代际 dispatching 必须严格拒绝归档
        conn.execute("DELETE FROM opencode_native_actions", [])
            .unwrap();
        seed_legacy_action(
            &conn,
            "rev-live-disp",
            "dev-revoked",
            "ses-1",
            "/proj",
            "dispatching",
            None,
            Some("live-ep"),
        );
        assert!(matches!(
            archive_revoked_owner_action_conn(&conn, "rev-live-disp", "dev-a", "A", "live-ep", now)
                .unwrap(),
            ArchiveRevokedOutcome::LiveDispatching
        ));
        assert_eq!(
            unresolved_for_window_conn(&conn, "ses-1", "win-1", "dev-a", now).unwrap(),
            1
        );

        // 6. 原属主已撤权 + unconfirmed（无在飞 dispatching）-> 归档解锁 + 写审计
        conn.execute("DELETE FROM opencode_native_actions", [])
            .unwrap();
        seed_legacy_action(
            &conn,
            "rev-unc",
            "dev-revoked",
            "ses-1",
            "/proj",
            "unconfirmed",
            Some(USER_ABANDONED),
            Some("old-ep"),
        );
        conn.execute(
            "INSERT INTO opencode_native_claims(occupancy_key, action_id, session_id, created_at, updated_at) \
             VALUES ('occ-rev', 'rev-unc', 'ses-1', 1, 1)",
            [],
        )
        .unwrap();
        // 归档前保守阻断
        assert_eq!(
            unresolved_for_window_conn(&conn, "ses-1", "win-1", "dev-a", now).unwrap(),
            1
        );
        let outcome = archive_revoked_owner_action_conn(
            &conn,
            "rev-unc",
            "dev-a",
            "Device A",
            "live-ep",
            now + 10,
        )
        .unwrap();
        match outcome {
            ArchiveRevokedOutcome::Archived(row) => {
                assert_eq!(row.state, ActionState::UnknownConfirmed);
                assert_eq!(row.reason_code.as_deref(), Some(REVOKED_OWNER_ARCHIVED));
            }
            other => panic!("expected Archived, got {other:?}"),
        }
        assert_eq!(
            unresolved_for_window_conn(&conn, "ses-1", "win-1", "dev-a", now + 10).unwrap(),
            0
        );
        assert!(!has_unresolved_target_barrier_conn(
            &conn,
            "next",
            "ses-1",
            "/proj",
            None,
            "dev-a",
            now + 10
        )
        .unwrap());
        let claims: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM opencode_native_claims WHERE action_id='rev-unc'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(claims, 0);
        let audits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM write_audit WHERE action='archive_revoked' AND result=?1",
                [REVOKED_OWNER_ARCHIVED],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audits, 1);
    }

    #[test]
    fn b12_attribution_track_effective_freeze_and_claim_guard() {
        let conn = mem_with_migration();
        // 旧 Windows v2 行（attribution_track = NULL + windows_send_binding 非空）按 physical_v2 解释。
        assert_eq!(
            effective_attribution_track(None, true),
            Some(ATTRIBUTION_TRACK_PHYSICAL_V2)
        );
        // 旧 macOS 无窗行保持 None。
        assert_eq!(effective_attribution_track(None, false), None);
        assert_eq!(
            effective_attribution_track(Some("h02_legacy"), true),
            Some(ATTRIBUTION_TRACK_H02_LEGACY)
        );
        assert_eq!(
            effective_attribution_track(Some("physical_v2"), false),
            Some(ATTRIBUTION_TRACK_PHYSICAL_V2)
        );
        assert_eq!(
            effective_attribution_track(Some("unknown_track"), true),
            None
        );

        // 非法取值被拒。
        assert!(set_attribution_track_conn(&conn, "a-1", "bad").is_err());

        // 插入 not_sent 动作并验证首次冻结后不可跨轨覆盖。
        let target = crate::services::opencode_native::types::NativeTarget {
            session_id: "ses-b12".into(),
            runtime: crate::services::opencode_native::types::RuntimeKey {
                service_id: "svc-1".into(),
                pid: 100,
                started_at_ms: 1000,
            },
            directory: std::path::PathBuf::from("/proj"),
        };
        let action = NewAction {
            action_id: "act-b12-freeze",
            device_id: "dev-1",
            target: &target,
            operation: "send",
            request_key: None,
            payload_sha256: "sha-b12",
            occupancy_key: None,
        };
        assert!(matches!(
            reserve_conn(&conn, &action, 10).unwrap(),
            ReserveDao::New
        ));
        assert!(
            set_attribution_track_conn(&conn, "act-b12-freeze", ATTRIBUTION_TRACK_PHYSICAL_V2)
                .unwrap()
        );
        assert_eq!(
            get_attribution_track_conn(&conn, "act-b12-freeze")
                .unwrap()
                .as_deref(),
            Some(ATTRIBUTION_TRACK_PHYSICAL_V2)
        );
        // 同轨幂等，跨轨拒绝。
        assert!(
            set_attribution_track_conn(&conn, "act-b12-freeze", ATTRIBUTION_TRACK_PHYSICAL_V2)
                .unwrap()
        );
        assert!(
            !set_attribution_track_conn(&conn, "act-b12-freeze", ATTRIBUTION_TRACK_H02_LEGACY)
                .unwrap()
        );
        assert_eq!(
            get_attribution_track_conn(&conn, "act-b12-freeze")
                .unwrap()
                .as_deref(),
            Some(ATTRIBUTION_TRACK_PHYSICAL_V2)
        );

        // claim_action_with_track_conn 拒绝跨轨认领且不改状态。
        assert!(!claim_action_with_track_conn(
            &conn,
            "act-b12-freeze",
            "ep-1",
            20,
            ATTRIBUTION_TRACK_H02_LEGACY
        )
        .unwrap());
        assert_eq!(
            get_action_conn(&conn, "act-b12-freeze")
                .unwrap()
                .unwrap()
                .state,
            ActionState::NotSent
        );
        assert!(claim_action_with_track_conn(
            &conn,
            "act-b12-freeze",
            "ep-1",
            21,
            ATTRIBUTION_TRACK_PHYSICAL_V2
        )
        .unwrap());
        assert_eq!(
            get_action_conn(&conn, "act-b12-freeze")
                .unwrap()
                .unwrap()
                .state,
            ActionState::Dispatching
        );
    }

    #[test]
    fn b12_migration_adds_nullable_attribution_track_without_altering_windows_binding() {
        let conn = mem_with_migration();
        let has_actions_col: i64 = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('opencode_native_actions') WHERE name='attribution_track')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let has_outbox_col: i64 = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('opencode_outbox') WHERE name='attribution_track')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_actions_col, 1);
        assert_eq!(has_outbox_col, 1);

        let raw_binding = r#"{"version":2,"sentinel":"unchanged"}"#;
        conn.execute(
            "INSERT INTO opencode_native_actions \
             (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms, \
              directory, operation, payload_sha256, state, windows_send_binding, created_at, updated_at) \
             VALUES ('legacy-win-b12', 'dev-w', 's', 'svc', 1, 100, '/p', 'send', 'sha', 'queued', ?1, 1, 1)",
            [raw_binding],
        )
        .unwrap();
        assert_eq!(
            get_attribution_track_conn(&conn, "legacy-win-b12").unwrap(),
            None
        );
        assert_eq!(
            windows_send_binding_conn(&conn, "legacy-win-b12")
                .unwrap()
                .as_deref(),
            Some(raw_binding)
        );
        assert_eq!(
            effective_attribution_track(None, true),
            Some(ATTRIBUTION_TRACK_PHYSICAL_V2)
        );
    }
}
