use super::super::types::{TargetKey, ZResult};
use super::types::*;
use crate::remote::pairing::DeviceStore;

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum StoredDispatchTarget {
    Current(
        (
            super::super::types::BoundTarget,
            Option<u64>,
            Option<String>,
        ),
    ),
    Compatible((serde_json::Value, Option<u64>)),
}

fn encode_dispatch_target(
    target: &super::super::types::BoundTarget,
) -> Result<String, serde_json::Error> {
    let mut value = serde_json::to_value(target)?;
    if let Some(object) = value.as_object_mut() {
        if let Some(lease) = &target.binding_lease {
            object.insert(
                "_tuvisBindingLease".to_owned(),
                serde_json::Value::String(lease.clone()),
            );
        }
    }
    serde_json::to_string(&(value, target.bridge_generation))
}

fn decode_dispatch_target(
    json: &str,
) -> Result<super::super::types::BoundTarget, serde_json::Error> {
    let (mut target, generation, lease) = match serde_json::from_str(json)? {
        StoredDispatchTarget::Current((target, generation, lease)) => (target, generation, lease),
        StoredDispatchTarget::Compatible((value, generation)) => {
            let lease = match value.get("_tuvisBindingLease") {
                Some(value) => serde_json::from_value::<Option<String>>(value.clone())?,
                None => None,
            };
            (serde_json::from_value(value)?, generation, lease)
        }
    };
    target.bridge_generation = generation;
    target.binding_lease = lease;
    Ok(target)
}

/// 存储路径与当前绑定路径的等价比较：macOS `/tmp` → `/private/tmp` 等符号链接
/// 不能因为字符串不同就把同一条目判成别的目标。两端都可 canonicalize 时比真实路径；
/// 不可 canonicalize（测试合成路径/已删除目录）时只接受逐字相等。
fn workspace_matches(stored: &str, target: &str) -> bool {
    if stored == target {
        return true;
    }
    match (
        std::path::Path::new(stored).canonicalize(),
        std::path::Path::new(target).canonicalize(),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn check_operation_identity(
    conn: &rusqlite::Connection,
    request_id: &str,
    device: Option<&str>,
    kind: &str,
) -> ZResult<()> {
    use super::super::types::{codes, ZcodeError};
    use rusqlite::OptionalExtension;
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT kind,device_id FROM zcode_queue_operations WHERE request_id=?1",
            [request_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|_| ZcodeError::of(codes::STORAGE_FAILED))?;
    if let Some((existing, owner)) = row {
        if let Some(device) = device {
            if !owner.is_empty() && owner != device {
                return Err(ZcodeError::of(codes::NO_SESSION));
            }
        }
        if existing != kind {
            return Err(ZcodeError::of(codes::INVALID_ACTION));
        }
    }
    Ok(())
}
/// 升级前只有统一 `_queueTerminal`、没有结果事实的已受理行。
/// `_queueResultReviewed` 只由显式 resume 写入，避免用户知情恢复后下次重启再次被
/// 当成“尚未处理的旧行”；它不把结果改写成 success。
const LEGACY_UNKNOWN_TERMINAL_Q: &str = "(q.state='accepted' AND coalesce(json_extract(q.receipt,'$._queueTerminal'),0)=1 AND q.result_type IS NULL AND coalesce(json_extract(q.receipt,'$._queueResultType'),'')='' AND coalesce(json_extract(q.receipt,'$._queueResultReviewed'),0)=0)";

type PreviousTurnState = (
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn pause_legacy_unknown_terminal_conn(conn: &rusqlite::Connection, now: i64) -> ZResult<()> {
    let err = || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
    let sessions: Vec<String> = {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT DISTINCT q.session_id FROM zcode_send_queue q WHERE {LEGACY_UNKNOWN_TERMINAL_Q}"
            ))
            .map_err(|_| err())?;
        let rows = stmt.query_map([], |row| row.get(0)).map_err(|_| err())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|_| err())?
    };
    for session in sessions {
        let changed = conn.execute(
            "INSERT INTO zcode_queue_state(session_id,version,auto_drain,pause_reason) VALUES (?1,1,0,'previous_turn_unknown') ON CONFLICT(session_id) DO UPDATE SET version=version+1,auto_drain=0,pause_reason='previous_turn_unknown' WHERE auto_drain<>0 OR coalesce(pause_reason,'')<>'previous_turn_unknown'",
            [&session],
        ).map_err(|_| err())?;
        if changed != 0 {
            super::super::audit::record_start_conn(
                conn,
                now,
                "",
                "Tuvis",
                &session,
                "queue_terminal_blocked",
                "previous_turn_unknown",
            )
            .map_err(|_| err())?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn stop_requires_current_claim_even_without_priority_item() {
    let store = SqlLocalQueueStore::new(DeviceStore::memory());
    let actor = QueueActor {
        device_id: "device".into(),
        device_name: "phone".into(),
    };
    let key = TargetKey {
        session_id: "session".into(),
    };
    assert!(store
        .priority_stop_attachments_valid(
            &key,
            &actor.device_id,
            "missing",
            "/synthetic",
            1,
            "execution"
        )
        .is_err());
    let (_, _, action) = store
        .begin_stop(&actor, &key, "stop", "execution", 1)
        .unwrap();
    store.claim_manual_stop(&actor, "stop", 1).unwrap();
    assert!(store
        .priority_stop_attachments_valid(
            &key,
            &actor.device_id,
            &action,
            "/synthetic",
            1,
            "execution"
        )
        .unwrap());
    assert!(store
        .priority_stop_attachments_valid(
            &key,
            &actor.device_id,
            &action,
            "/synthetic",
            2,
            "execution"
        )
        .is_err());
    store.store.with(|conn| {
        conn.execute(
            "UPDATE zcode_queue_operations SET operation_state='unknown' WHERE request_id='stop'",
            [],
        )
        .unwrap()
    });
    assert!(store
        .priority_stop_attachments_valid(
            &key,
            &actor.device_id,
            &action,
            "/synthetic",
            1,
            "execution"
        )
        .is_err());
}
/// 是否仍有**需要人工核对**的投递/停止结果（Task A）。
///
/// 只统计“未核对”的屏障，**不含**正在派发的条目（`dispatching` 是进行中的工作，
/// 不是待核对结果，会自动收口）：旧的 `has_delivery_barrier` 仍负责派发互斥。
///
/// `include_flagged_accepted`：
/// - true（完整口径，`resume` / prioritize 用）：`accepted + startNow` 无终态且
///   带 `_queueRestartUnconfirmed` / `_queueTargetUnconfirmed` 标记才算（重启恢复、
///   执行目标不可证）；**普通运行中的 accepted 不算**，确认后 `_queueUnconfirmed=1`
///   解除；
/// - false（硬口径，`begin_priority` 的新操作入口用）：`unknown` 发送且无
///   `unknown_review`、优先级停止结果 unknown 且已认领、手动停止结果 unknown 且
///   未核对。accepted 项例外，因为同一次 prioritize 的新鲜 `read` 可能带回终态并
///   先收口（见 service）。
fn has_review_barrier_conn(
    conn: &rusqlite::Connection,
    session: &str,
    include_flagged_accepted: bool,
) -> ZResult<bool> {
    let accepted = if include_flagged_accepted {
        // 普通 running accepted（刚受理、回合运行中）不算人工核对屏障：它由
        // has_delivery_barrier 管自动派发互斥，但不得阻止“插队=停当前回合再发”。
        // 只有显式标记过的人工核对项（重启恢复 / 执行目标不可证）才需要先核对。
        " OR (q.state='accepted' AND coalesce(json_extract(q.receipt,'$.sendAdmission.delivery'),'')='startNow' AND coalesce(json_extract(q.receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(q.receipt,'$._queueUnconfirmed'),0)=0 AND (coalesce(json_extract(q.receipt,'$._queueRestartUnconfirmed'),0)=1 OR coalesce(json_extract(q.receipt,'$._queueTargetUnconfirmed'),0)=1))"
    } else {
        // begin_priority 的硬入口：旧统一 terminal 不得借一次插队绕过人工核对。
        // resume 走上面的完整口径，允许显式恢复后由 resume 写入 reviewed 标记。
        " OR (q.state='accepted' AND coalesce(json_extract(q.receipt,'$._queueTerminal'),0)=1 AND q.result_type IS NULL AND coalesce(json_extract(q.receipt,'$._queueResultType'),'')='' AND coalesce(json_extract(q.receipt,'$._queueResultReviewed'),0)=0)"
    };
    let sql = format!(
        "SELECT (SELECT count(*) FROM zcode_send_queue q WHERE q.session_id=?1 AND (q.state='unknown' AND NOT EXISTS (SELECT 1 FROM zcode_queue_operations r WHERE r.kind='unknown_review' AND r.item_id=q.item_id){accepted})) + (SELECT count(*) FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.priority_request=o.request_id WHERE o.kind='priority' AND o.operation_state='unknown' AND o.stop_claimed=1 AND q.state='queued' AND q.session_id=?1) + (SELECT count(*) FROM zcode_queue_operations WHERE kind='stop' AND item_id=?1 AND operation_state='unknown' AND stop_reviewed=0)"
    );
    let count: i64 = conn.query_row(&sql, [session], |r| r.get(0)).map_err(|_| {
        super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED)
    })?;
    Ok(count != 0)
}

fn mark_restart_unconfirmed_conn(conn: &rusqlite::Connection, now: i64) -> ZResult<()> {
    let err = || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
    // 先处理旧统一 terminal：它已离开 accepted 在途查询，若不在恢复时另设
    // 持久暂停，下一次 claim_next 就会把“结果未知”误当成“成功已结束”。
    pause_legacy_unknown_terminal_conn(conn, now)?;
    let filter = "state='accepted' AND coalesce(json_extract(receipt,'$.sendAdmission.delivery'),'')='startNow' AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(receipt,'$._queueUnconfirmed'),0)=0 AND coalesce(json_extract(receipt,'$._queueRestartUnconfirmed'),0)=0";
    let sessions: Vec<String> = {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT DISTINCT session_id FROM zcode_send_queue WHERE {filter}"
            ))
            .map_err(|_| err())?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(|_| err())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|_| err())?
    };
    for session in &sessions {
        conn.execute("INSERT INTO zcode_queue_state(session_id,version,auto_drain,pause_reason) VALUES (?1,1,0,'unconfirmed') ON CONFLICT(session_id) DO UPDATE SET version=version+1,auto_drain=0,pause_reason='unconfirmed'",[session]).map_err(|_| err())?;
        super::super::audit::record_start_conn(
            conn,
            now,
            "",
            "Tuvis",
            session,
            "queue_restart_review",
            "unconfirmed",
        )
        .map_err(|_| err())?;
    }
    conn.execute(&format!("UPDATE zcode_send_queue SET receipt=json_set(receipt,'$._queueRestartUnconfirmed',1) WHERE {filter}"),[]).map_err(|_| err())?;
    Ok(())
}
fn previous_turn_non_success(observation: &ExecutionObservation) -> bool {
    observation.result_type.as_deref().filter(|r| !r.is_empty()) != Some("success")
}

/// 自然成功终态的唯一取值：投影（`projection.rs`）只把
/// `completedSuccess` 映射为 `success`；`completedInterrupted` → `cancelled`、
/// `failed` → `failed`，缺失/取消/失败都不算自然成功。
pub(crate) fn is_natural_success(result_type: Option<&str>) -> bool {
    result_type.filter(|value| !value.is_empty()) == Some("success")
}

/// 持久前序身份 + 水位（`previous_turn_active` / `previous_turn_terminal` 的解码面）。
fn decode_queue_observations(
    conn: &rusqlite::Connection,
    session: &str,
) -> ZResult<(Option<ExecutionObservation>, Option<ExecutionObservation>)> {
    use rusqlite::OptionalExtension;
    let err = || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT previous_turn_active,previous_turn_terminal FROM zcode_queue_state WHERE session_id=?1",
            [session],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|_| err())?;
    let Some((active_raw, terminal_raw)) = row else {
        return Ok((None, None));
    };
    let decode = |raw: Option<String>| {
        raw.map(|json| serde_json::from_str::<ExecutionObservation>(&json).map_err(|_| err()))
            .transpose()
    };
    Ok((decode(active_raw)?, decode(terminal_raw)?))
}

/// 持久标记 → 前序类别。标记是队首自己的原身份；解码只用于判定「是否已释放」，
/// 绝不把标记本身当成新的终态证据。
fn decode_predecessor_marker(marker: Option<&str>) -> PredecessorEvidence {
    match marker {
        Some("none") | Some("attributed_success") | Some("reviewed_unknown") => {
            PredecessorEvidence::None
        }
        Some("deferred") | Some("idle_observed") => PredecessorEvidence::Deferred,
        Some(marker) if marker.starts_with("actual:") => {
            PredecessorEvidence::Actual(ExecutionObservation {
                input_id: marker["actual:".len()..].to_owned(),
                // 身份/水位一律回查持久 active/terminal/accepted 行；这里只承载
                // 「原前序是哪个 input」，不构造任何看似可信的代际或水位。
                execution_id: None,
                terminal: false,
                revision: 0,
                generation: 0,
                result_type: None,
            })
        }
        Some(marker) => PredecessorEvidence::Unknown {
            reason: marker.strip_prefix("unknown:").unwrap_or(marker).to_owned(),
        },
        None => PredecessorEvidence::Unknown {
            reason: "legacy_missing".to_owned(),
        },
    }
}

/// **D24：队首前序证据是否已按原回合释放**（领取与生产 writer 首次接纳共用）。
///
/// 入队时持久化的 `predecessor_evidence` 是队首自己的原身份，不能用会话级后来
/// 事实替换。允许自动派发的只有四类：
/// - `none`：入队时已证无前序（就绪、当前代际、显式空闲、无未决交互）；
/// - `attributed_success`：同一原回合的可归因自然成功已放行（历史标记）；
/// - `reviewed_unknown`：用户显式核对后继续（`resume` 写入）；
/// - `actual:{input}`：该 input 的自然成功终态（同 input + 同 generation），或该
///   回合是本队列自己发出的 accepted 行且已自然成功（`_queueTerminal` + `success`）。
///
/// 其余一律不放行：`NULL`（旧账缺事实）、`deferred`/`idle_observed`（旧版本「待定」、
/// 只凭空闲推断）、`unknown:*`（不可归因/无可信快照）、`actual:*` 的非成功/无终态/
/// 换代同 id。旧标记不得因为「当前宿主 idle」而被提升——idle 不是终态证据。
fn predecessor_released_conn(
    conn: &rusqlite::Connection,
    session: &str,
    marker: Option<&str>,
) -> ZResult<bool> {
    match decode_predecessor_marker(marker) {
        PredecessorEvidence::None => Ok(true),
        PredecessorEvidence::Actual(observation) => {
            actual_predecessor_released(conn, session, &observation.input_id)
        }
        PredecessorEvidence::Deferred | PredecessorEvidence::Unknown { .. } => Ok(false),
    }
}

/// `actual:{input}` 的释放判据：原回合的自然成功（不是任何成功）。
fn actual_predecessor_released(
    conn: &rusqlite::Connection,
    session: &str,
    input_id: &str,
) -> ZResult<bool> {
    use rusqlite::OptionalExtension;
    let err = || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);

    // ① 本队列自己发出的回合：accepted 行是它的持久身份与水位；终态成功同时
    //    必须未被重启/目标/人工核对标记改写成「未确认」。
    let local: Option<(String, String)> = conn
        .query_row(
            "SELECT coalesce(q.result_type,''),coalesce(json_extract(q.receipt,'$.sendAdmission.delivery'),'') FROM zcode_send_queue q WHERE q.session_id=?1 AND q.state='accepted' AND coalesce(json_extract(q.receipt,'$.sendAdmission.inputId'),'')=?2 AND coalesce(json_extract(q.receipt,'$._queueTerminal'),0)=1 AND coalesce(json_extract(q.receipt,'$._queueUnconfirmed'),0)=0 AND coalesce(json_extract(q.receipt,'$._queueRestartUnconfirmed'),0)=0 AND coalesce(json_extract(q.receipt,'$._queueTargetUnconfirmed'),0)=0 ORDER BY q.seq DESC LIMIT 1",
            rusqlite::params![session, input_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|_| err())?;
    if let Some((result_type, delivery)) = local {
        return Ok(delivery == "startNow" && is_natural_success(Some(result_type.as_str())));
    }

    // ② 宿主本地/外部前序：持久 active（原身份）与 terminal（终态事实）必须同时
    //    指向同一 input + 同一 generation 的自然成功。换代后同名 input 不算——
    //    `previous_turn_active.generation` 是入队时绑定原回合的代际锚点。
    let (active, terminal) = decode_queue_observations(conn, session)?;
    let Some(terminal) = terminal.filter(|terminal| {
        terminal.input_id == input_id && is_natural_success(terminal.result_type.as_deref())
    }) else {
        return Ok(false);
    };
    if let Some(active) = active {
        if active.input_id != input_id || active.generation != terminal.generation {
            return Ok(false);
        }
    }
    Ok(true)
}

/// FIFO 队首（`state='queued'` 的最小 seq）的持久前序证据；空队列 = `None`。
/// 只读队首，绝不为了派发跳过它去找下一条（D24 只派 FIFO 一条）。
fn head_predecessor_marker_conn(
    conn: &rusqlite::Connection,
    session: &str,
) -> ZResult<Option<Option<String>>> {
    use rusqlite::OptionalExtension;
    conn.query_row(
        "SELECT predecessor_evidence FROM zcode_send_queue WHERE session_id=?1 AND state='queued' ORDER BY seq LIMIT 1",
        [session],
        |r| r.get(0),
    )
    .optional()
    .map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))
}

/// 非成功终态是否尚未被显式 resume 核对。暂停文案不是权威：普通 pause、
/// external stop、priority 都可覆盖它，但不得清除这条持久事实。
fn has_unresolved_previous_turn_conn(conn: &rusqlite::Connection, session: &str) -> ZResult<bool> {
    use rusqlite::OptionalExtension;
    let err = || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT previous_turn_terminal,previous_turn_reviewed FROM zcode_queue_state WHERE session_id=?1",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| err())?;
    let host_unresolved = if let Some((terminal, reviewed)) = row {
        let terminal = terminal
            .map(|json| serde_json::from_str::<ExecutionObservation>(&json).map_err(|_| err()))
            .transpose()?;
        let reviewed = reviewed
            .map(|json| serde_json::from_str::<ExecutionObservation>(&json).map_err(|_| err()))
            .transpose()?;
        terminal.as_ref().is_some_and(|terminal| {
            previous_turn_non_success(terminal) && reviewed.as_ref() != Some(terminal)
        })
    } else {
        false
    };
    // accepted 行是另一套持久事实，不能因 previous_turn 跳过它就绕过 R04。
    // resume 清 result_type；有 _queueResultType 的旧结果由此不再重复阻塞。
    // 缺结果且未 reviewed 的 terminal 永远按未知处理。
    let accepted: i64 = conn.query_row(
        "SELECT count(*) FROM zcode_send_queue q WHERE q.session_id=?1 AND q.state='accepted' AND coalesce(json_extract(q.receipt,'$._queueTerminal'),0)=1 AND ((coalesce(q.result_type,'')<>'' AND coalesce(q.result_type,'')<>'success') OR (q.result_type IS NULL AND coalesce(json_extract(q.receipt,'$._queueResultType'),'')='' AND coalesce(json_extract(q.receipt,'$._queueResultReviewed'),0)=0))",
        [session],
        |row| row.get(0),
    ).map_err(|_| err())?;
    Ok(host_unresolved || accepted != 0)
}

/// resume 只核对其对应的持久终态；若已有另一个 input 的活动前序，必须保留，
/// 让它的后续 idle/terminal 仍经过同一状态机，而不是被一并清除。
fn review_previous_turn_conn(conn: &rusqlite::Connection, session: &str) -> ZResult<()> {
    use rusqlite::OptionalExtension;
    let err = || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT previous_turn_active,previous_turn_terminal FROM zcode_queue_state WHERE session_id=?1",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| err())?;
    let Some((active_raw, terminal_raw)) = row else {
        return Ok(());
    };
    let Some(terminal_json) = terminal_raw else {
        return Ok(());
    };
    let terminal: ExecutionObservation = serde_json::from_str(&terminal_json).map_err(|_| err())?;
    let active = active_raw
        .map(|json| serde_json::from_str::<ExecutionObservation>(&json).map_err(|_| err()))
        .transpose()?;
    let clear_active = active.as_ref().is_some_and(|active| {
        active.generation == terminal.generation
            && active.input_id == terminal.input_id
            && active.revision <= terminal.revision
    });
    conn.execute(
        "UPDATE zcode_queue_state SET previous_turn_reviewed=?2,previous_turn_active=CASE WHEN ?3 THEN NULL ELSE previous_turn_active END WHERE session_id=?1",
        rusqlite::params![session, terminal_json, clear_active],
    )
    .map_err(|_| err())?;
    Ok(())
}

#[derive(Clone)]
pub(crate) struct SqlLocalQueueStore {
    store: DeviceStore,
    expiry_changed: std::sync::Arc<tokio::sync::Notify>,
}
impl SqlLocalQueueStore {
    fn input_hash(
        actor: &QueueActor,
        session_id: &str,
        draft: &QueueDraft,
        edited_from: Option<&str>,
    ) -> ZResult<String> {
        super::super::action::payload_hash(
            "enqueue_input",
            session_id,
            0,
            &serde_json::json!({"deviceId": actor.device_id, "draft": draft, "editedFrom": edited_from}),
        )
    }

    pub(crate) fn enqueue_replay(
        &self,
        actor: &QueueActor,
        request_id: &str,
        session_id: &str,
        draft: &QueueDraft,
        edited_from: Option<&str>,
    ) -> ZResult<Option<EnqueueReceipt>> {
        use rusqlite::OptionalExtension;
        let hash = Self::input_hash(actor, session_id, draft, edited_from)?;
        self.store.with(|conn| {
            let row: Option<(String,String,Option<String>,i64,i64)> = conn.query_row(
                "SELECT item_id,device_id,request_input_hash,receipt_queue_version,receipt_position FROM zcode_send_queue WHERE request_id=?1",
                [request_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))
                .optional().map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))?;
            let Some((item_id, owner, old_hash, version, position)) = row else { return Ok(None); };
            if owner != actor.device_id { return Err(super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION)); }
            let Some(old_hash) = old_hash else { return Ok(None); };
            if old_hash != hash { return Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)); }
            Ok(Some(EnqueueReceipt { item_id, item_version: 1, queue_version: version as u64, position: position as u32 }))
        })
    }
    /// **C07 只读原 ID 核对**：按 requestId + 设备 + 会话精确查询原入队登记。
    ///
    /// 纯读（零写、零派发、零桥）：`zcode_send_queue` 行本身就是 enqueue 已完成
    /// 的登记证据；返回入队时冻结的 item/版本/位置（`item_version` 固定 1），
    /// 不读当前派发态或派发 receipt（那不是入队回执）。
    pub(crate) fn original_enqueue_receipt(
        &self,
        request_id: &str,
        device_id: &str,
        session_id: &str,
    ) -> ZResult<Option<EnqueueReceipt>> {
        use rusqlite::OptionalExtension;
        self.store.with(|conn| {
            let row: Option<(String, String, String, i64, i64)> = conn
                .query_row(
                    "SELECT item_id,device_id,session_id,receipt_queue_version,receipt_position FROM zcode_send_queue WHERE request_id=?1",
                    [request_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()
                .map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))?;
            let Some((item_id, owner, owner_session, version, position)) = row else {
                return Ok(None);
            };
            if owner != device_id || owner_session != session_id {
                return Ok(None);
            }
            Ok(Some(EnqueueReceipt {
                item_id,
                item_version: 1,
                queue_version: version as u64,
                position: position as u32,
            }))
        })
    }

    pub(crate) fn new(store: DeviceStore) -> Self {
        Self {
            store,
            expiry_changed: std::sync::Arc::new(tokio::sync::Notify::new()),
        }
    }
    #[cfg(test)]
    pub(crate) fn with_test_conn<R>(&self, f: impl FnOnce(&rusqlite::Connection) -> R) -> R {
        self.store
            .with(|conn| Ok::<R, rusqlite::Error>(f(conn)))
            .expect("test store")
    }
    pub(crate) fn expiry_changed(&self) -> &tokio::sync::Notify {
        &self.expiry_changed
    }
    #[cfg(test)]
    pub(crate) fn enqueue(&self, cmd: &EnqueueCommand, now: i64) -> ZResult<EnqueueReceipt> {
        self.enqueue_with_predecessor(cmd, now, &PredecessorEvidence::None)
    }

    pub(crate) fn enqueue_with_predecessor(
        &self,
        cmd: &EnqueueCommand,
        now: i64,
        predecessor: &PredecessorEvidence,
    ) -> ZResult<EnqueueReceipt> {
        let input_hash = Self::input_hash(
            &cmd.actor,
            &cmd.session_id,
            &cmd.draft,
            cmd.edited_from.as_deref(),
        )?;
        let hash = super::super::action::payload_hash(
            "enqueue",
            &cmd.session_id,
            0,
            &serde_json::json!({
                "deviceId": cmd.actor.device_id, "deviceName": cmd.actor.device_name,
                "workspacePath": cmd.workspace_path, "workspaceIdentity": cmd.workspace_identity,
                "draft": cmd.draft, "prepared": cmd.prepared.wire_text(), "editedFrom": cmd.edited_from
            }),
        )?;
        let result = self.store.with(|c| {
            use rusqlite::OptionalExtension;
            let err = || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let existing: Option<(String,String,i64,i64,String,Option<String>)> = tx.query_row("SELECT item_id,payload_hash,receipt_queue_version,receipt_position,device_id,request_input_hash FROM zcode_send_queue WHERE request_id=?1", [&cmd.request_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional().map_err(|_| err())?;
            if let Some((item_id, old_hash, queue_version, position, device, old_input_hash)) = existing {
                if device != cmd.actor.device_id { return Err(super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION)); }
                if old_input_hash.as_ref().map_or(old_hash != hash, |old| old != &input_hash) { return Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)); }
                return Ok(EnqueueReceipt { item_id, item_version: 1, queue_version: queue_version as u64, position: position as u32 });
            }
            let operation_owner: Option<String> = tx.query_row("SELECT device_id FROM zcode_queue_operations WHERE request_id=?1",[&cmd.request_id],|r| r.get(0)).optional().map_err(|_| err())?;
            if let Some(owner) = operation_owner { return Err(super::super::types::ZcodeError::of(if owner == cmd.actor.device_id { super::super::types::codes::INVALID_ACTION } else { super::super::types::codes::NO_SESSION })); }
            if let Some(edit_request) = &cmd.edited_from {
                let snapshot: Option<(String,String,Option<String>,i64)> = tx.query_row("SELECT o.device_id,q.session_id,o.draft,o.expires_at FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.request_id=?1 AND o.kind='edit'",[edit_request],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|_| err())?;
                let (owner,session,draft,expiry) = snapshot.ok_or_else(|| super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION))?;
                if owner != cmd.actor.device_id || session != cmd.session_id { return Err(super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION)); }
                if draft.is_none() || expiry <= now { return Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)); }
                let changed = tx.execute("UPDATE zcode_queue_operations SET draft=NULL WHERE request_id=?1 AND kind='edit' AND device_id=?2 AND draft IS NOT NULL AND expires_at>?3 AND item_id IN (SELECT item_id FROM zcode_send_queue WHERE session_id=?4)", rusqlite::params![edit_request,cmd.actor.device_id,now,cmd.session_id]).map_err(|_| err())?;
                if changed != 1 { return Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)); }
            }
            tx.execute("INSERT INTO zcode_queue_state(session_id,version) VALUES (?1,1) ON CONFLICT(session_id) DO UPDATE SET version=version+1", [&cmd.session_id]).map_err(|_| err())?;
            let queue_version: i64 = tx.query_row("SELECT version FROM zcode_queue_state WHERE session_id=?1", [&cmd.session_id], |r| r.get(0)).map_err(|_| err())?;
            let position: i64 = tx.query_row("SELECT count(*)+1 FROM zcode_send_queue WHERE session_id=?1 AND state='queued'", [&cmd.session_id], |r| r.get(0)).map_err(|_| err())?;
            let item_id = super::super::command::new_command_id();
            tx.execute("INSERT INTO zcode_send_queue(request_id,item_id,payload_hash,device_id,session_id,draft,device_name,workspace_path,workspace_identity,prepared,receipt_queue_version,receipt_position,created_at,request_input_hash) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)", rusqlite::params![cmd.request_id,item_id,hash,cmd.actor.device_id,cmd.session_id,serde_json::to_string(&cmd.draft).map_err(|_| err())?,cmd.actor.device_name,cmd.workspace_path,cmd.workspace_identity,cmd.prepared.wire_text(),queue_version,position,now,input_hash]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_send_queue SET predecessor_evidence=?2 WHERE item_id=?1", rusqlite::params![item_id, predecessor.marker()]).map_err(|_| err())?;
            match predecessor {
                PredecessorEvidence::Actual(observation) if !observation.terminal => {
                    let local_accepted: i64 = tx.query_row("SELECT count(*) FROM zcode_send_queue WHERE session_id=?1 AND state='accepted' AND coalesce(json_extract(receipt,'$.sendAdmission.inputId'),'')=?2 AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=0", rusqlite::params![cmd.session_id, observation.input_id], |row| row.get(0)).map_err(|_| err())?;
                    if local_accepted == 0 {
                        let encoded = serde_json::to_string(observation).map_err(|_| err())?;
                        tx.execute("UPDATE zcode_queue_state SET previous_turn_active=COALESCE(previous_turn_active,?2),auto_drain=0,pause_reason=CASE WHEN auto_drain<>0 THEN 'previous_turn_running' ELSE pause_reason END WHERE session_id=?1", rusqlite::params![cmd.session_id, encoded]).map_err(|_| err())?;
                    }
                }
                PredecessorEvidence::Unknown { .. } | PredecessorEvidence::Actual(_) => {
                    tx.execute("UPDATE zcode_queue_state SET auto_drain=0,pause_reason=CASE WHEN auto_drain<>0 THEN 'previous_turn_unknown' ELSE pause_reason END WHERE session_id=?1", [&cmd.session_id]).map_err(|_| err())?;
                }
                PredecessorEvidence::None | PredecessorEvidence::Deferred => {}
            }
            super::super::audit::record_start_conn(&tx, now, &cmd.actor.device_id, &cmd.actor.device_name, &cmd.session_id, "queue", "enqueue").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?;
            Ok(EnqueueReceipt { item_id, item_version: 1, queue_version: queue_version as u64, position: position as u32 })
        });
        if result.is_ok() {
            self.expiry_changed.notify_one();
        }
        result
    }
    pub(crate) fn recover(&self, now: i64) -> ZResult<Vec<RecoveryClaim>> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            mark_restart_unconfirmed_conn(&tx, now)?;
            // 重启不允许把「无证」提升成可派：旧记账缺列、旧版本 `deferred`/
            // `idle_observed`、不可归因 `unknown:*` 一律保持/恢复暂停，等人工核对。
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='previous_turn_unknown' WHERE auto_drain<>0 AND session_id IN (SELECT session_id FROM zcode_send_queue WHERE state='queued' AND (predecessor_evidence IS NULL OR predecessor_evidence IN ('deferred','idle_observed') OR predecessor_evidence LIKE 'unknown:%'))", []).map_err(|_| err())?;
            type RecoveryRow = (String, String, String, String, String, String, String, Option<String>);
            let rows: Vec<RecoveryRow> = {
                let mut stmt = tx.prepare("SELECT q.item_id,q.device_id,q.device_name,q.prepared,q.dispatch_action_id,q.dispatch_target,q.session_id,o.stop_action_id FROM zcode_send_queue q LEFT JOIN zcode_queue_operations o ON o.request_id=q.priority_request AND o.stop_claimed=1 WHERE q.state IN ('dispatching','unknown') AND q.dispatch_action_id IS NOT NULL ORDER BY q.seq").map_err(|_| err())?;
                let iter = stmt.query_map([], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))).map_err(|_| err())?;
                iter.collect::<Result<_,_>>().map_err(|_| err())?
            };
            let mut result = Vec::new();
            for (item_id,device_id,device_name,text,action_id,target,session_id,stop_action_id) in rows {
                let target = decode_dispatch_target(&target).map_err(|_| err())?;
                let prepared = super::super::command::PreparedSend::from_stored(text)?;
                let changed = tx.execute("UPDATE zcode_send_queue SET state='unknown',item_version=item_version+1 WHERE item_id=?1 AND state='dispatching'", [&item_id]).map_err(|_| err())?;
                tx.execute("UPDATE zcode_queue_operations SET operation_state='unknown' WHERE kind='priority' AND send_action_id=?1 AND operation_state='in_flight'", [&action_id]).map_err(|_| err())?;
                if changed == 1 {
                    tx.execute("INSERT INTO zcode_queue_state(session_id,version,auto_drain,pause_reason) VALUES (?1,1,0,'unknown') ON CONFLICT(session_id) DO UPDATE SET version=version+1,auto_drain=0,pause_reason='unknown'", [&session_id]).map_err(|_| err())?;
                }
                result.push(RecoveryClaim { dispatch: DispatchClaim { item_id,ctx: super::super::types::ActionContext { action_id,device_id,device_name },target,prepared },stop_action_id });
            }
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='priority_failed' WHERE session_id IN (SELECT q.session_id FROM zcode_send_queue q JOIN zcode_queue_operations o ON o.request_id=q.priority_request WHERE q.state='queued' AND o.kind='priority' AND o.operation_state='in_flight' AND o.stop_claimed=0)", []).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_operations SET operation_state='failed' WHERE kind='priority' AND operation_state='in_flight' AND stop_claimed=0 AND request_id IN (SELECT priority_request FROM zcode_send_queue WHERE state='queued')", []).map_err(|_| err())?;
            tx.execute("UPDATE zcode_send_queue SET priority_request=NULL WHERE state='queued' AND priority_request IN (SELECT request_id FROM zcode_queue_operations WHERE kind='priority' AND operation_state='failed')", []).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_operations SET operation_state='unknown' WHERE kind='priority' AND stop_claimed=1 AND operation_state='in_flight'", []).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='manual_stop' WHERE session_id IN (SELECT item_id FROM zcode_queue_operations WHERE kind='stop' AND operation_state='in_flight')",[]).map_err(|_|err())?;
            tx.execute("UPDATE zcode_queue_operations SET operation_state=CASE WHEN stop_claimed=1 THEN 'unknown' ELSE 'failed' END WHERE kind='stop' AND operation_state='in_flight'",[]).map_err(|_|err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1 WHERE session_id IN (SELECT q.session_id FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.kind='edit' AND o.draft IS NOT NULL AND o.expires_at<=?1)", [now]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_operations SET draft=NULL WHERE kind='edit' AND expires_at<=?1", [now]).map_err(|_| err())?;
            tx.commit().map_err(|_| err())?;
            Ok(result)
        })
    }
    pub(crate) fn mark_restart_unconfirmed(&self, now: i64) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            mark_restart_unconfirmed_conn(&tx, now)?;
            tx.commit().map_err(|_| err())
        })
    }
    pub(crate) fn unconfirmed_action(
        &self,
        _actor: &QueueActor,
        key: &TargetKey,
    ) -> ZResult<Option<String>> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        // barrier 是**会话级**的：某一设备留下的 unknown 结果会阻塞所有设备的
        // continue/priority；因此核对入口也必须会话级可见，不能按 actor 的
        // device_id 过滤。否则旧设备换机/重配对后，新设备会看到“已暂停”却永远
        // 没有核对按钮，形成死锁（2026-11-03 实机 Travel 即此形态）。
        self.store.with(|c| c.query_row("SELECT dispatch_action_id FROM zcode_send_queue WHERE session_id=?1 AND state='accepted' AND coalesce(json_extract(receipt,'$.sendAdmission.delivery'),'')='startNow' AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(receipt,'$._queueUnconfirmed'),0)=0 AND (coalesce(json_extract(receipt,'$._queueRestartUnconfirmed'),0)=1 OR coalesce(json_extract(receipt,'$._queueTargetUnconfirmed'),0)=1) ORDER BY seq LIMIT 1",[&key.session_id],|r|r.get(0)).optional()).map_err(|_| err())
    }
    pub(crate) fn finish_priority_safe(
        &self,
        actor: &QueueActor,
        request_id: &str,
        end: PriorityEnd,
        now: i64,
    ) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let visible: i64 = tx.query_row("SELECT count(*) FROM zcode_queue_operations WHERE request_id=?1 AND kind='priority' AND device_id=?2",rusqlite::params![request_id,actor.device_id],|r| r.get(0)).map_err(|_| err())?;
            if visible == 0 { return Err(hidden()); }
            if let PriorityEnd::StopBeforeWrite { action_id, generation } = &end {
                let generation = i64::try_from(*generation).map_err(|_| invalid())?;
                let replay: i64 = tx.query_row("SELECT count(*) FROM zcode_queue_operations WHERE request_id=?1 AND kind='priority' AND device_id=?2 AND device_name=?3 AND operation_state='failed' AND stop_claimed=1 AND stop_reviewed=2 AND stop_action_id=?4 AND stop_generation=?5", rusqlite::params![request_id,actor.device_id,actor.device_name,action_id,generation], |r| r.get(0)).map_err(|_| err())?;
                if replay == 1 { return Ok(()); }
            }
            let (item,session,claimed,stop,state,generation): (String,String,i64,String,String,Option<i64>) = tx.query_row("SELECT q.item_id,q.session_id,o.stop_claimed,o.stop_action_id,o.operation_state,o.stop_generation FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.request_id=?1 AND o.kind='priority' AND o.device_id=?2 AND o.device_name=?3 AND q.priority_request=o.request_id AND q.state='queued'",rusqlite::params![request_id,actor.device_id,actor.device_name],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).map_err(|e| if matches!(e,rusqlite::Error::QueryReturnedNoRows) { invalid() } else { err() })?;
            if state != "in_flight" { return Err(invalid()); }
            let failure = match &end { PriorityEnd::StopBeforeWriteFailure { code, .. } | PriorityEnd::BeforeStopFailure { code } => Some(serde_json::json!({"stopFailure":{"phase":"before_write","code":code}}).to_string()), PriorityEnd::StopRejected(receipt) => Some(serde_json::to_string(receipt).map_err(|_|err())?), _ => None };
            let before_write = matches!(&end, PriorityEnd::StopBeforeWrite { .. } | PriorityEnd::StopBeforeWriteFailure { .. });
            match end {
                PriorityEnd::BeforeStop if claimed == 0 => {},
                PriorityEnd::BeforeStopFailure { .. } if claimed == 0 => {},
                PriorityEnd::StopBeforeWrite { action_id, generation: proof_generation } if claimed == 1 && action_id == stop && i64::try_from(proof_generation).ok() == generation => {},
                PriorityEnd::StopBeforeWriteFailure { action_id, generation: proof_generation, .. } if claimed == 1 && action_id == stop && i64::try_from(proof_generation).ok() == generation => {},
                PriorityEnd::StopRejected(receipt) if claimed == 1 && receipt.action_id == stop && receipt.session_id == session && i64::try_from(receipt.generation).ok() == generation && matches!(receipt.state, super::super::types::ActionState::Rejected | super::super::types::ActionState::SendFailed | super::super::types::ActionState::Noop) => {},
                _ => return Err(invalid()),
            }
            tx.execute("UPDATE zcode_queue_operations SET operation_state='failed',stop_reviewed=CASE WHEN ?2 THEN 2 ELSE stop_reviewed END,operation_receipt=?3 WHERE request_id=?1",rusqlite::params![request_id,before_write,failure]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_send_queue SET priority_request=NULL WHERE item_id=?1 AND priority_request=?2",rusqlite::params![item,request_id]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='priority_closed' WHERE session_id=?1",[&session]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx,now,&actor.device_id,&actor.device_name,&session,"queue_priority_end","priority_failed").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?; Ok(())
        })
    }
    pub(crate) fn acknowledge_priority_unknown(
        &self,
        actor: &QueueActor,
        request_id: &str,
        now: i64,
    ) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let visible: i64 = tx.query_row("SELECT count(*) FROM zcode_queue_operations WHERE request_id=?1 AND kind='priority' AND device_id=?2",rusqlite::params![request_id,actor.device_id],|r| r.get(0)).map_err(|_| err())?;
            if visible == 0 { return Err(hidden()); }
            let reviewed: i64 = tx.query_row("SELECT stop_reviewed FROM zcode_queue_operations WHERE request_id=?1 AND device_id=?2 AND device_name=?3 AND kind='priority' AND operation_state='unknown' AND stop_claimed=1",rusqlite::params![request_id,actor.device_id,actor.device_name],|r| r.get(0)).map_err(|e| if matches!(e,rusqlite::Error::QueryReturnedNoRows) { invalid() } else { err() })?;
            if reviewed == 1 { return Ok(()); }
            let (item,session):(String,String) = tx.query_row("SELECT q.item_id,q.session_id FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.priority_request=o.request_id WHERE o.request_id=?1 AND o.kind='priority' AND o.operation_state='unknown' AND o.stop_claimed=1 AND o.device_id=?2 AND o.device_name=?3 AND q.state='queued'",rusqlite::params![request_id,actor.device_id,actor.device_name],|r| Ok((r.get(0)?,r.get(1)?))).map_err(|e| if matches!(e,rusqlite::Error::QueryReturnedNoRows) { invalid() } else { err() })?;
            tx.execute("UPDATE zcode_send_queue SET priority_request=NULL,item_version=item_version+1 WHERE item_id=?1 AND priority_request=?2 AND state='queued'",rusqlite::params![item,request_id]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_operations SET stop_reviewed=1 WHERE request_id=?1",[request_id]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='priority_closed' WHERE session_id=?1",[&session]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx,now,&actor.device_id,&actor.device_name,&session,"queue_priority_reviewed","priority_reviewed").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?; Ok(())
        })
    }
    pub(crate) fn mark_priority_unknown(
        &self,
        actor: &QueueActor,
        request_id: &str,
        now: i64,
    ) -> ZResult<()> {
        self.mark_priority_unknown_with_failure(actor, request_id, None, now)
    }
    pub(crate) fn mark_priority_unknown_with_failure(
        &self,
        actor: &QueueActor,
        request_id: &str,
        failure: Option<StopFailure>,
        now: i64,
    ) -> ZResult<()> {
        let encoded = failure.map(|failure| serde_json::json!({"stopFailure":failure}).to_string());
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let visible: i64 = tx.query_row("SELECT count(*) FROM zcode_queue_operations WHERE request_id=?1 AND kind='priority' AND device_id=?2",rusqlite::params![request_id,actor.device_id],|r| r.get(0)).map_err(|_| err())?;
            if visible == 0 { return Err(super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION)); }
            let session: String = tx.query_row("SELECT q.session_id FROM zcode_send_queue q JOIN zcode_queue_operations o ON q.priority_request=o.request_id WHERE o.request_id=?1 AND o.kind='priority' AND o.device_id=?2 AND o.device_name=?3 AND o.stop_claimed=1 AND o.operation_state='in_flight' AND q.state='queued'",rusqlite::params![request_id,actor.device_id,actor.device_name],|r| r.get(0)).map_err(|e| if matches!(e,rusqlite::Error::QueryReturnedNoRows) { super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION) } else { err() })?;
            tx.execute("UPDATE zcode_queue_operations SET operation_state='unknown',operation_receipt=?2 WHERE request_id=?1",rusqlite::params![request_id,encoded]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='unknown' WHERE session_id=?1",[&session]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx,now,&actor.device_id,&actor.device_name,&session,"queue_priority_unknown","priority_unknown").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?; Ok(())
        })
    }
    /// 插队 send 在**命令层写前**被拒（确证零帧）：把已 claim 的本地项放回
    /// `queued`，操作按 F06 轮 2 口径落 `unknown`（需人工核对），绝不冒充失败/完成。
    ///
    /// 与 [`Self::mark_priority_unknown_with_failure`] 的区别：这里项已由
    /// [`Self::claim_item`] 置为 `dispatching`，必须先原子放回待发态；同时保留
    /// `priority_request` 让 review barrier 生效。
    pub(crate) fn mark_priority_send_unwritten_unknown(
        &self,
        claim: &DispatchClaim,
        failure: Option<StopFailure>,
        now: i64,
    ) -> ZResult<()> {
        let encoded = failure.map(|failure| serde_json::json!({"stopFailure":failure}).to_string());
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            // 只认稳定身份：device_id + 条目 ID + 发送动作 ID + 插队预留关系 +
            // stop_claimed=1。**不比对 device_name**（设备改名后条目行仍留旧名，
            // 按名字匹配会查不到行并把本地项永久卡在 dispatching）。
            let (request_id, session, operation_device_name): (String, String, String) = tx.query_row("SELECT o.request_id,q.session_id,o.device_name FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.kind='priority' AND o.send_action_id=?1 AND o.device_id=?2 AND o.operation_state='in_flight' AND o.stop_claimed=1 AND q.item_id=?3 AND q.device_id=?2 AND q.state='dispatching' AND q.dispatch_action_id=?1 AND q.priority_request=o.request_id", rusqlite::params![claim.ctx.action_id,claim.ctx.device_id,claim.item_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(|e| if matches!(e,rusqlite::Error::QueryReturnedNoRows) { invalid() } else { err() })?;
            let changed = tx.execute("UPDATE zcode_send_queue SET state='queued',item_version=item_version+1 WHERE item_id=?1 AND state='dispatching' AND dispatch_action_id=?2 AND priority_request=?3", rusqlite::params![claim.item_id,claim.ctx.action_id,request_id]).map_err(|_| err())?;
            if changed != 1 { return Err(invalid()); }
            tx.execute("UPDATE zcode_queue_operations SET operation_state='unknown',operation_receipt=?2 WHERE request_id=?1", rusqlite::params![request_id,encoded]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='unknown' WHERE session_id=?1", [&session]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx, now, &claim.ctx.device_id, &operation_device_name, &session, "queue_priority_unknown", "priority_unknown").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?;
            Ok(())
        })
    }
    pub(crate) fn pending_priority_recovery(&self) -> ZResult<Vec<PriorityRecovery>> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let mut stmt = c.prepare("SELECT o.request_id,o.device_id,q.session_id,q.item_id,o.stop_action_id,o.stop_generation,o.expected_execution_id FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.priority_request=o.request_id WHERE o.kind='priority' AND o.operation_state='unknown' AND o.stop_claimed=1 AND q.state='queued'").map_err(|_| err())?;
            let rows = stmt.query_map([], |r| Ok(PriorityRecovery { request_id:r.get(0)?,device_id:r.get(1)?,session_id:r.get(2)?,item_id:r.get(3)?,stop_action_id:r.get(4)?,generation:r.get::<_,i64>(5)? as u64,execution_id:r.get(6)? })).map_err(|_| err())?;
            rows.collect::<Result<Vec<_>,_>>().map_err(|_| err())
        })
    }
    pub(crate) fn edit_snapshot(
        &self,
        actor: &QueueActor,
        key: &TargetKey,
        request_id: &str,
        now: i64,
    ) -> ZResult<Option<EditResult>> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let row: Option<(String,String,i64)> = c.query_row("SELECT o.item_id,o.draft,o.expires_at FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.request_id=?1 AND o.kind='edit' AND o.device_id=?2 AND q.session_id=?3 AND o.draft IS NOT NULL AND o.expires_at>?4",rusqlite::params![request_id,actor.device_id,key.session_id,now],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|_| err())?;
            row.map(|(item_id,draft,expires_at_ms)| Ok(EditResult { request_id:request_id.to_owned(),item_id,draft:serde_json::from_str(&draft).map_err(|_| err())?,expires_at_ms })).transpose()
        })
    }
    pub(crate) fn next_edit_expiry(&self) -> ZResult<Option<i64>> {
        self.store.with(|c| c.query_row("SELECT min(expires_at) FROM zcode_queue_operations WHERE kind='edit' AND draft IS NOT NULL", [], |r| r.get(0))).map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))
    }
    pub(crate) fn cleanup_expired_edits(&self, now: i64) -> ZResult<usize> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1 WHERE session_id IN (SELECT q.session_id FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.kind='edit' AND o.draft IS NOT NULL AND o.expires_at<=?1)",[now]).map_err(|_| err())?;
            let count = tx.execute("UPDATE zcode_queue_operations SET draft=NULL WHERE kind='edit' AND draft IS NOT NULL AND expires_at<=?1",[now]).map_err(|_| err())?;
            tx.commit().map_err(|_| err())?; Ok(count)
        })
    }
    pub(crate) fn blocks_legacy_send(&self, key: &TargetKey) -> ZResult<bool> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let blocked: i64 = c.query_row("SELECT EXISTS(SELECT 1 FROM zcode_queue_state WHERE session_id=?1 AND auto_drain=0) OR EXISTS(SELECT 1 FROM zcode_send_queue WHERE session_id=?1 AND (state IN ('queued','dispatching','unknown') OR (state='accepted' AND coalesce(json_extract(receipt,'$.sendAdmission.delivery'),'startNow')='startNow' AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(receipt,'$._queueUnconfirmed'),0)=0)))", [&key.session_id], |r| r.get(0)).map_err(|_|err())?;
            let legacy: i64 = c.query_row(&format!("SELECT count(*) FROM zcode_send_queue q WHERE q.session_id=?1 AND {LEGACY_UNKNOWN_TERMINAL_Q}"),[&key.session_id],|row|row.get(0)).map_err(|_|err())?;
            let previous = has_unresolved_previous_turn_conn(c, &key.session_id)?;
            Ok(blocked != 0 || legacy != 0 || previous)
        })
    }
    pub(crate) fn head_device(&self, key: &TargetKey) -> ZResult<Option<String>> {
        use rusqlite::OptionalExtension;
        self.store.with(|c| c.query_row("SELECT device_id FROM zcode_send_queue WHERE session_id=?1 AND state='queued' ORDER BY seq LIMIT 1", [&key.session_id], |r| r.get(0)).optional()).map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))
    }
    pub(crate) fn pending_targets(&self) -> ZResult<Vec<TargetKey>> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let mut stmt = c.prepare("SELECT session_id FROM zcode_send_queue WHERE state='queued' GROUP BY session_id ORDER BY min(seq)").map_err(|_| err())?;
            let rows = stmt.query_map([], |r| Ok(TargetKey { session_id: r.get(0)? })).map_err(|_| err())?;
            rows.collect::<Result<Vec<_>,_>>().map_err(|_| err())
        })
    }
    pub(crate) fn operation(
        &self,
        actor: &QueueActor,
        request_id: &str,
    ) -> ZResult<Option<QueueOperationView>> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let row: Option<(String,Option<String>)> = c.query_row("SELECT operation_state,operation_receipt FROM zcode_queue_operations WHERE request_id=?1 AND device_id=?2 AND kind IN ('priority','stop')", rusqlite::params![request_id,actor.device_id], |r| Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_| err())?;
            row.map(|(state,receipt)| {
                let state = match state.as_str() { "in_flight" => QueueOperationState::InFlight, "completed" => QueueOperationState::Completed, "unknown" => QueueOperationState::Unknown, "failed" => QueueOperationState::Failed, _ => return Err(err()) };
                let (receipt,stop_failure) = match receipt { None => (None,None), Some(json) => { let value: serde_json::Value=serde_json::from_str(&json).map_err(|_|err())?; if let Some(failure)=value.get("stopFailure") { (None,Some(serde_json::from_value(failure.clone()).map_err(|_|err())?)) } else { (Some(serde_json::from_value(value).map_err(|_|err())?),None) } } };
                Ok(QueueOperationView { request_id: request_id.to_owned(),state,receipt,stop_failure })
            }).transpose()
        })
    }
    pub(crate) fn operation_key(&self, actor: &QueueActor, request_id: &str) -> ZResult<TargetKey> {
        use rusqlite::OptionalExtension;
        let session: Option<String> = self.store.with(|c| c.query_row(
            "SELECT CASE WHEN o.kind='stop' THEN o.item_id ELSE q.session_id END FROM zcode_queue_operations o LEFT JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.request_id=?1 AND o.device_id=?2 AND o.kind IN ('stop','priority')",
            rusqlite::params![request_id, actor.device_id], |r| r.get(0),
        ).optional()).map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))?;
        Ok(TargetKey {
            session_id: session.ok_or_else(|| {
                super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION)
            })?,
        })
    }
    pub(crate) fn unreviewed_manual_stop(
        &self,
        actor: &QueueActor,
        key: &TargetKey,
    ) -> ZResult<Option<String>> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| c.query_row("SELECT request_id FROM zcode_queue_operations WHERE kind='stop' AND item_id=?1 AND device_id=?2 AND operation_state='unknown' AND stop_reviewed=0 ORDER BY rowid LIMIT 1",rusqlite::params![key.session_id,actor.device_id],|r|r.get(0)).optional()).map_err(|_|err())
    }
    pub(crate) fn priority_key(&self, actor: &QueueActor, request_id: &str) -> ZResult<TargetKey> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
        self.store.with(|c| {
            let session: Option<String> = c.query_row("SELECT q.session_id FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.kind='priority' AND o.request_id=?1 AND o.device_id=?2",rusqlite::params![request_id,actor.device_id],|r|r.get(0)).optional().map_err(|_|err())?;
            Ok(TargetKey { session_id: session.ok_or_else(hidden)? })
        })
    }
    pub(crate) fn unreviewed_dispatch_unknown(
        &self,
        actor: &QueueActor,
        key: &TargetKey,
    ) -> ZResult<Option<String>> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| c.query_row("SELECT q.dispatch_action_id FROM zcode_send_queue q WHERE q.session_id=?1 AND q.device_id=?2 AND q.state='unknown' AND q.dispatch_action_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM zcode_queue_operations r WHERE r.kind='unknown_review' AND r.item_id=q.item_id) ORDER BY q.seq LIMIT 1",rusqlite::params![key.session_id,actor.device_id],|r|r.get(0)).optional()).map_err(|_|err())
    }
    pub(crate) fn acknowledge_dispatched_unknown(
        &self,
        actor: &QueueActor,
        key: &TargetKey,
        action: &str,
        request_id: &str,
        now: i64,
    ) -> ZResult<()> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
        let hash = super::super::action::payload_hash(
            "unknown_review",
            &key.session_id,
            0,
            &serde_json::json!({"device":actor.device_id,"name":actor.device_name,"action":action}),
        )?;
        self.store.with(|c| { let tx = c.unchecked_transaction().map_err(|_|err())?;
            check_operation_identity(&tx,request_id,Some(&actor.device_id),"unknown_review")?;
            let previous: Option<String> = tx.query_row("SELECT payload_hash FROM zcode_queue_operations WHERE request_id=?1",[request_id],|r|r.get(0)).optional().map_err(|_|err())?;
            if let Some(old) = previous { return if old == hash { Ok(()) } else { Err(invalid()) }; }
            let collision: i64 = tx.query_row("SELECT count(*) FROM zcode_send_queue WHERE request_id=?1",[request_id],|r|r.get(0)).map_err(|_|err())?;
            if collision != 0 { return Err(invalid()); }
            let row: Option<String> = tx.query_row("SELECT q.item_id FROM zcode_send_queue q WHERE q.session_id=?1 AND q.device_id=?2 AND q.dispatch_action_id=?3 AND q.state='unknown' AND NOT EXISTS (SELECT 1 FROM zcode_queue_operations r WHERE r.kind='unknown_review' AND r.item_id=q.item_id)",rusqlite::params![key.session_id,actor.device_id,action],|r|r.get(0)).optional().map_err(|_|err())?;
            let item = row.ok_or_else(hidden)?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='unknown_reviewed' WHERE session_id=?1",[&key.session_id]).map_err(|_|err())?;
            tx.execute("INSERT INTO zcode_queue_operations(request_id,kind,payload_hash,device_id,device_name,item_id,expected_version,operation_state,expires_at) VALUES (?1,'unknown_review',?2,?3,?4,?5,0,'completed',9223372036854775807)",rusqlite::params![request_id,hash,actor.device_id,actor.device_name,item]).map_err(|_|err())?;
            super::super::audit::record_start_conn(&tx,now,&actor.device_id,&actor.device_name,&key.session_id,"queue_unknown_review","reviewed").map_err(|_|err())?;
            tx.commit().map_err(|_|err())?; Ok(()) })
    }
    pub(crate) fn has_delivery_barrier(&self, key: &TargetKey) -> ZResult<bool> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let count: i64 = c.query_row("SELECT count(*) FROM zcode_send_queue q WHERE q.session_id=?1 AND (q.state='dispatching' OR (q.state='unknown' AND NOT EXISTS (SELECT 1 FROM zcode_queue_operations r WHERE r.kind='unknown_review' AND r.item_id=q.item_id)) OR (q.state='accepted' AND coalesce(json_extract(q.receipt,'$.sendAdmission.delivery'),'startNow')='startNow' AND coalesce(json_extract(q.receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(q.receipt,'$._queueUnconfirmed'),0)=0))",[&key.session_id],|r|r.get(0)).map_err(|_|err())?;
            Ok(count != 0)
        })
    }
    /// 完整未核对 barrier（resume / prioritize 用；含显式重启/目标核对标记的 accepted）。
    pub(crate) fn has_review_barrier(&self, key: &TargetKey) -> ZResult<bool> {
        self.store
            .with(|c| has_review_barrier_conn(c, &key.session_id, true))
    }
    pub(crate) fn has_unresolved_stop(&self, key: &TargetKey) -> ZResult<bool> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let count: i64 = c.query_row("SELECT (SELECT count(*) FROM zcode_queue_operations WHERE kind='stop' AND item_id=?1 AND (operation_state='in_flight' OR (operation_state='unknown' AND stop_reviewed=0))) + (SELECT count(*) FROM zcode_send_queue q JOIN zcode_queue_operations o ON o.request_id=q.priority_request WHERE q.session_id=?1 AND o.kind='priority' AND o.stop_claimed=1 AND o.operation_state IN ('in_flight','unknown') AND NOT (q.state='unknown' AND EXISTS (SELECT 1 FROM zcode_queue_operations r WHERE r.kind='unknown_review' AND r.item_id=q.item_id)))",[&key.session_id],|r|r.get(0)).map_err(|_|err())?;
            Ok(count != 0)
        })
    }
    pub(crate) fn ensure_stop_paused(
        &self,
        key: &TargetKey,
        device_id: &str,
        device_name: &str,
    ) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_|err())?;
            let changed = tx.execute("INSERT INTO zcode_queue_state(session_id,version,auto_drain,pause_reason) VALUES (?1,1,0,'external_stop') ON CONFLICT(session_id) DO UPDATE SET version=version+1,auto_drain=0,pause_reason='external_stop' WHERE auto_drain!=0",[&key.session_id]).map_err(|_|err())?;
            if changed != 0 { super::super::audit::record_start_conn(&tx,chrono::Utc::now().timestamp_millis(),device_id,device_name,&key.session_id,"queue_pause","external_stop").map_err(|_|err())?; }
            tx.commit().map_err(|_|err())?; Ok(())
        })
    }
    pub(crate) fn pause(&self, key: &TargetKey, reason: &str, request_id: &str) -> ZResult<u64> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let hash = super::super::action::payload_hash(
            "pause",
            &key.session_id,
            0,
            &serde_json::json!({"reason":reason}),
        )?;
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            check_operation_identity(&tx, request_id, None, "pause")?;
            let owner: Option<String> = tx.query_row("SELECT device_id FROM zcode_send_queue WHERE request_id=?1",[request_id],|r| r.get(0)).optional().map_err(|_| err())?;
            if owner.is_some() { return Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)); }
            let existing: Option<(String,String,i64)> = tx.query_row("SELECT kind,payload_hash,result_version FROM zcode_queue_operations WHERE request_id=?1", [request_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|_| err())?;
            if let Some((kind,old_hash,version)) = existing { return if kind == "pause" && old_hash == hash { Ok(version as u64) } else { Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)) }; }
            tx.execute("INSERT INTO zcode_queue_state(session_id,version,auto_drain,pause_reason) VALUES (?1,1,0,?2) ON CONFLICT(session_id) DO UPDATE SET version=version+1,auto_drain=0,pause_reason=?2", rusqlite::params![key.session_id,reason]).map_err(|_| err())?;
            let version: i64 = tx.query_row("SELECT version FROM zcode_queue_state WHERE session_id=?1", [&key.session_id], |r| r.get(0)).map_err(|_| err())?;
            tx.execute("INSERT INTO zcode_queue_operations(request_id,kind,payload_hash,device_id,item_id,expected_version,result_version,expires_at) VALUES (?1,'pause',?2,'',?3,0,?4,9223372036854775807)", rusqlite::params![request_id,hash,key.session_id,version]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx, chrono::Utc::now().timestamp_millis(), "", "Tuvis", &key.session_id, "queue_pause", "pause").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?;
            Ok(version as u64)
        })
    }
    pub(crate) fn resume(
        &self,
        actor: &QueueActor,
        key: &TargetKey,
        request_id: &str,
        expected: u64,
    ) -> ZResult<LocalQueueView> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        let version = i64::try_from(expected).map_err(|_| invalid())?;
        let hash = super::super::action::payload_hash(
            "resume",
            &key.session_id,
            0,
            &serde_json::json!({"device":actor.device_id,"name":actor.device_name,"version":expected}),
        )?;
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            check_operation_identity(&tx, request_id, Some(&actor.device_id), "resume")?;
            let owner: Option<String> = tx.query_row("SELECT device_id FROM zcode_send_queue WHERE request_id=?1",[request_id],|r| r.get(0)).optional().map_err(|_| err())?;
            if let Some(owner) = owner { return Err(super::super::types::ZcodeError::of(if owner == actor.device_id { super::super::types::codes::INVALID_ACTION } else { super::super::types::codes::NO_SESSION })); }
            let existing: Option<(String,String,String)> = tx.query_row("SELECT kind,payload_hash,device_id FROM zcode_queue_operations WHERE request_id=?1", [request_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|_| err())?;
            if let Some((kind,old_hash,device)) = existing {
                if !device.is_empty() && device != actor.device_id { return Err(super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION)); }
                return if kind == "resume" && old_hash == hash { Ok(()) } else { Err(invalid()) };
            }
            // 未核对 barrier：继续队列不得静默成功（不改 version / auto_drain）。
            if has_review_barrier_conn(&tx, &key.session_id, true)? {
                return Err(super::super::types::ZcodeError::of(super::super::types::codes::QUEUE_REVIEW_REQUIRED));
            }
            let changed = tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=1,pause_reason=NULL WHERE session_id=?1 AND version=?2", rusqlite::params![key.session_id,version]).map_err(|_| err())?;
            if changed != 1 { return Err(invalid()); }
            review_previous_turn_conn(&tx, &key.session_id)?;
            // 显式 resume 是用户知情的「继续」：把**尚未按原回合释放**的队首证据
            // 统一标成人工已核对（旧账缺列 / deferred / idle_observed / unknown:* /
            // 未获自然成功的 actual:*）。原队列项与正文保留，只改「是否还挡自动
            // 派发」这一项证据状态——否则 resume 之后队首会因为原证据永久卡死。
            tx.execute("UPDATE zcode_send_queue SET predecessor_evidence='reviewed_unknown' WHERE session_id=?1 AND state='queued' AND (predecessor_evidence IS NULL OR predecessor_evidence NOT IN ('none','attributed_success','reviewed_unknown'))", [&key.session_id]).map_err(|_| err())?;
            // 显式 resume 是对历史结果的知情恢复。旧未知行只写“已人工处理”
            // 标记，不补造 result_type；后续重启不再重复挂同一旧账的暂停。
            tx.execute("UPDATE zcode_send_queue SET receipt=json_set(receipt,'$._queueResultReviewed',1) WHERE session_id=?1 AND state='accepted' AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=1 AND result_type IS NULL AND coalesce(json_extract(receipt,'$._queueResultType'),'')=''", [&key.session_id]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_send_queue SET result_type=NULL WHERE session_id=?1 AND state='accepted'", [&key.session_id]).map_err(|_| err())?;
            tx.execute("INSERT INTO zcode_queue_operations(request_id,kind,payload_hash,device_id,item_id,expected_version,result_version,expires_at) VALUES (?1,'resume',?2,?3,?4,?5,?6,9223372036854775807)", rusqlite::params![request_id,hash,actor.device_id,key.session_id,version,version+1]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx, chrono::Utc::now().timestamp_millis(), &actor.device_id, &actor.device_name, &key.session_id, "queue_resume", "resume").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?;
            Ok(())
        })?;
        self.view(actor, key)
    }
    pub(crate) fn acknowledge_manual_stop_unknown(
        &self,
        actor: &QueueActor,
        key: &TargetKey,
        stop_request: &str,
        review_request: &str,
        now: i64,
    ) -> ZResult<()> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
        let hash = super::super::action::payload_hash(
            "stop_review",
            &key.session_id,
            0,
            &serde_json::json!({"device":actor.device_id,"name":actor.device_name,"stop":stop_request}),
        )?;
        self.store.with(|c| { let tx = c.unchecked_transaction().map_err(|_|err())?;
            check_operation_identity(&tx,review_request,Some(&actor.device_id),"stop_review")?;
            let collision: i64 = tx.query_row("SELECT count(*) FROM zcode_send_queue WHERE request_id=?1",[review_request],|r|r.get(0)).map_err(|_|err())?;
            if collision != 0 { return Err(invalid()); }
            let old: Option<String> = tx.query_row("SELECT payload_hash FROM zcode_queue_operations WHERE request_id=?1",[review_request],|r|r.get(0)).optional().map_err(|_|err())?;
            if let Some(old) = old { return if old == hash { Ok(()) } else { Err(invalid()) }; }
            let visible: i64 = tx.query_row("SELECT count(*) FROM zcode_queue_operations WHERE request_id=?1 AND kind='stop' AND device_id=?2 AND item_id=?3",rusqlite::params![stop_request,actor.device_id,key.session_id],|r|r.get(0)).map_err(|_|err())?;
            if visible == 0 { return Err(hidden()); }
            let changed = tx.execute("UPDATE zcode_queue_operations SET stop_reviewed=1 WHERE request_id=?1 AND kind='stop' AND device_id=?2 AND device_name=?3 AND item_id=?4 AND operation_state='unknown' AND stop_claimed=1 AND stop_reviewed=0",rusqlite::params![stop_request,actor.device_id,actor.device_name,key.session_id]).map_err(|_|err())?;
            if changed != 1 { return Err(invalid()); }
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='manual_stop_reviewed' WHERE session_id=?1",[&key.session_id]).map_err(|_|err())?;
            tx.execute("INSERT INTO zcode_queue_operations(request_id,kind,payload_hash,device_id,device_name,item_id,expected_version,operation_state,expires_at) VALUES (?1,'stop_review',?2,?3,?4,?5,0,'completed',9223372036854775807)",rusqlite::params![review_request,hash,actor.device_id,actor.device_name,key.session_id]).map_err(|_|err())?;
            super::super::audit::record_start_conn(&tx,now,&actor.device_id,&actor.device_name,&key.session_id,"queue_stop_review","reviewed").map_err(|_|err())?;
            tx.commit().map_err(|_|err())?; Ok(()) })
    }
    pub(crate) fn begin_stop(
        &self,
        actor: &QueueActor,
        key: &TargetKey,
        request_id: &str,
        execution: &str,
        now: i64,
    ) -> ZResult<(QueueOperationView, bool, String)> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
        let hash = super::super::action::payload_hash(
            "stop",
            &key.session_id,
            0,
            &serde_json::json!({"device":actor.device_id,"name":actor.device_name,"execution":execution}),
        )?;
        let (owner, action) = self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            check_operation_identity(&tx,request_id,Some(&actor.device_id),"stop")?;
            let existing: Option<(String,String,String)> = tx.query_row("SELECT device_id,payload_hash,stop_action_id FROM zcode_queue_operations WHERE request_id=?1",[request_id],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|_| err())?;
            if let Some((device, old_hash, action)) = existing {
                if device != actor.device_id {
                    return Err(hidden());
                }
                if old_hash != hash {
                    return Err(invalid());
                }
                return Ok((false, action));
            }
            let collision: i64 = tx.query_row("SELECT count(*) FROM zcode_send_queue WHERE request_id=?1",[request_id],|r|r.get(0)).map_err(|_|err())?;
            if collision != 0 { return Err(invalid()); }
            let busy: i64 = tx.query_row("SELECT (SELECT count(*) FROM zcode_queue_operations WHERE kind='stop' AND item_id=?1 AND (operation_state='in_flight' OR (operation_state='unknown' AND stop_reviewed=0))) + (SELECT count(*) FROM zcode_send_queue q JOIN zcode_queue_operations o ON o.request_id=q.priority_request WHERE q.session_id=?1 AND o.operation_state IN ('in_flight','unknown') AND NOT (q.state='unknown' AND EXISTS (SELECT 1 FROM zcode_queue_operations r WHERE r.kind='unknown_review' AND r.item_id=q.item_id)))",[&key.session_id],|r|r.get(0)).map_err(|_|err())?;
            if busy != 0 { return Err(invalid()); }
            let action = super::super::command::new_command_id();
            tx.execute("INSERT INTO zcode_queue_operations(request_id,kind,payload_hash,device_id,device_name,item_id,expected_version,stop_action_id,expected_execution_id,expires_at) VALUES (?1,'stop',?2,?3,?4,?5,0,?6,?7,9223372036854775807)",rusqlite::params![request_id,hash,actor.device_id,actor.device_name,key.session_id,action,execution]).map_err(|_|err())?;
            tx.execute("INSERT INTO zcode_queue_state(session_id,version,auto_drain,pause_reason) VALUES (?1,1,0,'manual_stop') ON CONFLICT(session_id) DO UPDATE SET version=version+1,auto_drain=0,pause_reason='manual_stop'",[&key.session_id]).map_err(|_|err())?;
            super::super::audit::record_start_conn(&tx,now,&actor.device_id,&actor.device_name,&key.session_id,"queue_stop_begin","stop").map_err(|_|err())?;
            tx.commit().map_err(|_|err())?; Ok((true,action))
        })?;
        Ok((
            self.operation(actor, request_id)?.ok_or_else(err)?,
            owner,
            action,
        ))
    }
    pub(crate) fn finish_unclaimed_manual_stop(
        &self,
        actor: &QueueActor,
        request_id: &str,
        failure: Option<&StopFailure>,
    ) -> ZResult<bool> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let encoded = failure.map(|f| serde_json::json!({"stopFailure":f}).to_string());
        self.store.with(|c| { let tx=c.unchecked_transaction().map_err(|_|err())?;
            let changed=tx.execute("UPDATE zcode_queue_operations SET operation_state='failed',operation_receipt=?4 WHERE request_id=?1 AND kind='stop' AND device_id=?2 AND device_name=?3 AND stop_claimed=0 AND operation_state='in_flight'",rusqlite::params![request_id,actor.device_id,actor.device_name,encoded]).map_err(|_|err())?;
            if changed == 0 { return Ok(false); }
            let session:String=tx.query_row("SELECT item_id FROM zcode_queue_operations WHERE request_id=?1",[request_id],|r|r.get(0)).map_err(|_|err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='manual_stop' WHERE session_id=?1",[&session]).map_err(|_|err())?;
            super::super::audit::record_start_conn(&tx,chrono::Utc::now().timestamp_millis(),&actor.device_id,&actor.device_name,&session,"queue_stop_end","failed").map_err(|_|err())?;
            tx.commit().map_err(|_|err())?; Ok(true) })
    }
    pub(crate) fn claim_manual_stop(
        &self,
        actor: &QueueActor,
        request_id: &str,
        generation: u64,
    ) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let generation = i64::try_from(generation).map_err(|_| err())?;
        self.store.with(|c| { let tx = c.unchecked_transaction().map_err(|_|err())?;
            let changed = tx.execute("UPDATE zcode_queue_operations SET stop_claimed=1,stop_generation=?1 WHERE request_id=?2 AND kind='stop' AND device_id=?3 AND device_name=?4 AND stop_claimed=0 AND operation_state='in_flight'",rusqlite::params![generation,request_id,actor.device_id,actor.device_name]).map_err(|_|err())?;
            if changed != 1 { return Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)); }
            let session: String = tx.query_row("SELECT item_id FROM zcode_queue_operations WHERE request_id=?1",[request_id],|r|r.get(0)).map_err(|_|err())?;
            super::super::audit::record_start_conn(&tx,chrono::Utc::now().timestamp_millis(),&actor.device_id,&actor.device_name,&session,"queue_stop_claim","stop").map_err(|_|err())?;
            tx.commit().map_err(|_|err())?; Ok(()) })
    }
    pub(crate) fn finish_manual_stop(
        &self,
        actor: &QueueActor,
        request_id: &str,
        state: QueueOperationState,
        receipt: Option<&super::super::types::ActionReceipt>,
    ) -> ZResult<()> {
        self.finish_manual_stop_with_failure(actor, request_id, state, receipt, None)
    }
    pub(crate) fn finish_manual_stop_with_failure(
        &self,
        actor: &QueueActor,
        request_id: &str,
        state: QueueOperationState,
        receipt: Option<&super::super::types::ActionReceipt>,
        failure: Option<StopFailure>,
    ) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let value = match state {
            QueueOperationState::Completed => "completed",
            QueueOperationState::Failed => "failed",
            QueueOperationState::Unknown => "unknown",
            _ => {
                return Err(super::super::types::ZcodeError::of(
                    super::super::types::codes::INVALID_ACTION,
                ))
            }
        };
        let receipt = match failure {
            Some(failure) => Some(serde_json::json!({"stopFailure":failure}).to_string()),
            None => receipt
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| err())?,
        };
        self.store.with(|c| { let tx = c.unchecked_transaction().map_err(|_|err())?;
            let changed = tx.execute("UPDATE zcode_queue_operations SET operation_state=?1,operation_receipt=?2 WHERE request_id=?3 AND kind='stop' AND device_id=?4 AND device_name=?5 AND operation_state='in_flight'",rusqlite::params![value,receipt,request_id,actor.device_id,actor.device_name]).map_err(|_|err())?;
            if changed != 1 { return Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)); }
            let session: String = tx.query_row("SELECT item_id FROM zcode_queue_operations WHERE request_id=?1",[request_id],|r|r.get(0)).map_err(|_|err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='manual_stop' WHERE session_id=?1",[&session]).map_err(|_|err())?;
            super::super::audit::record_start_conn(&tx,chrono::Utc::now().timestamp_millis(),&actor.device_id,&actor.device_name,&session,"queue_stop_end",value).map_err(|_|err())?;
            tx.commit().map_err(|_|err())?; Ok(()) })
    }
    pub(crate) fn priority_item_matches_target(
        &self,
        actor: &QueueActor,
        cmd: &PriorityCommand,
        target: &super::super::types::BoundTarget,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let row: Option<(String,String,Option<String>)> = c.query_row("SELECT session_id,workspace_path,workspace_identity FROM zcode_send_queue WHERE item_id=?1 AND device_id=?2 AND state='queued' AND priority_request=?3",rusqlite::params![cmd.item_id,actor.device_id,cmd.request_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|_|err())?;
            Ok(row.is_some_and(|(session,path,identity)| session == target.session_id && workspace_matches(&path, &target.workspace_path) && (identity.is_none() || identity == target.workspace_identity)))
        })
    }
    pub(crate) fn item_key(
        &self,
        actor: &QueueActor,
        item_id: &str,
    ) -> ZResult<super::super::types::TargetKey> {
        use rusqlite::OptionalExtension;
        self.store.with(|c| {
            let session: Option<String> = c
                .query_row(
                    "SELECT session_id FROM zcode_send_queue WHERE item_id=?1 AND device_id=?2",
                    rusqlite::params![item_id, actor.device_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|_| {
                    super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED)
                })?;
            Ok(super::super::types::TargetKey {
                session_id: session.ok_or_else(|| {
                    super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION)
                })?,
            })
        })
    }
    pub(crate) fn begin_priority(
        &self,
        actor: &QueueActor,
        cmd: &PriorityCommand,
        now: i64,
    ) -> ZResult<PriorityClaim> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
        let version = i64::try_from(cmd.expected_version).map_err(|_| {
            super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)
        })?;
        let hash = super::super::action::payload_hash(
            "priority",
            &cmd.item_id,
            0,
            &serde_json::json!({"device": actor.device_id, "name": actor.device_name, "command": cmd}),
        )?;
        let mut claim = self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            check_operation_identity(&tx, &cmd.request_id, Some(&actor.device_id), "priority")?;
            let enqueue_owner: Option<String> = tx.query_row("SELECT device_id FROM zcode_send_queue WHERE request_id=?1",[&cmd.request_id],|r| r.get(0)).optional().map_err(|_| err())?;
            if let Some(owner) = enqueue_owner { return Err(if owner == actor.device_id { invalid() } else { hidden() }); }
            let existing: Option<(String,String,String,String)> = tx.query_row("SELECT device_id,payload_hash,stop_action_id,send_action_id FROM zcode_queue_operations WHERE request_id=?1", [&cmd.request_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|_| err())?;
            let (owner, stop_action_id, send_action_id) = if let Some((device, old_hash, stop, send)) = existing {
                if device != actor.device_id {
                    return Err(hidden());
                }
                if old_hash != hash {
                    return Err(invalid());
                }
                (false,stop,send)
            } else {
                let row: Option<(String,String,i64,Option<String>)> = tx.query_row("SELECT session_id,state,item_version,priority_request FROM zcode_send_queue WHERE item_id=?1 AND device_id=?2", rusqlite::params![cmd.item_id,actor.device_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|_| err())?;
                let (session,state,current,reservation)=row.ok_or_else(hidden)?;
                if state != "queued" || current != version || reservation.is_some() { return Err(invalid()); }
                // 硬未核对 barrier（unknown / 优先级停止 / 手动停止）：新插队在创建操作前
                // 明确拒绝，保证零 stop / 零 send；已存在操作的重放仍走上分支原样回放。
                if has_review_barrier_conn(&tx, &session, false)? {
                    return Err(super::super::types::ZcodeError::of(super::super::types::codes::QUEUE_REVIEW_REQUIRED));
                }
                // 非成功事实独立核对；pause_reason 被普通暂停/priority 覆盖
                // 不构成 reviewed，更不能成为 R04 的绕行许可。
                if has_unresolved_previous_turn_conn(&tx, &session)? {
                    return Err(super::super::types::ZcodeError::of(super::super::types::codes::QUEUE_REVIEW_REQUIRED));
                }
                let busy: i64 = tx.query_row("SELECT count(*) FROM zcode_send_queue q LEFT JOIN zcode_queue_operations o ON o.request_id=q.priority_request WHERE q.session_id=?1 AND (q.state='dispatching' OR (o.kind='priority' AND o.operation_state IN ('in_flight','unknown') AND NOT (q.state='unknown' AND EXISTS (SELECT 1 FROM zcode_queue_operations r WHERE r.kind='unknown_review' AND r.item_id=q.item_id))))", [&session], |r| r.get(0)).map_err(|_| err())?;
                if busy != 0 { return Err(invalid()); }
                // 已核对但尚未 resume 的 unknown 暂停仍按 invalid_action 拒绝；
                // 未核对 barrier 由 service 层在 observe_bound 之后判定并返回
                // queue_review_required（同帧的新鲜终态可先解除 accepted 屏障）。
                let blocked: i64 = tx.query_row("SELECT count(*) FROM zcode_queue_state WHERE session_id=?1 AND auto_drain=0 AND pause_reason='unknown_reviewed'",[&session],|r|r.get(0)).map_err(|_|err())?;
                if blocked != 0 { return Err(invalid()); }
                let stopping: i64 = tx.query_row("SELECT count(*) FROM zcode_queue_operations WHERE kind='stop' AND item_id=?1 AND (operation_state='in_flight' OR (operation_state='unknown' AND stop_reviewed=0))",[&session],|r|r.get(0)).map_err(|_|err())?;
                if stopping != 0 { return Err(invalid()); }
                let changed = tx.execute("UPDATE zcode_send_queue SET priority_request=?1 WHERE item_id=?2 AND state='queued' AND item_version=?3 AND priority_request IS NULL", rusqlite::params![cmd.request_id,cmd.item_id,version]).map_err(|_| err())?;
                if changed != 1 { return Err(invalid()); }
                let stop = super::super::command::new_command_id();
                let send = super::super::command::new_command_id();
                tx.execute("INSERT INTO zcode_queue_operations(request_id,kind,payload_hash,device_id,item_id,expected_version,stop_action_id,send_action_id,expected_execution_id,confirm_stop,expires_at,device_name) VALUES (?1,'priority',?2,?3,?4,?5,?6,?7,?8,?9,9223372036854775807,?10)", rusqlite::params![cmd.request_id,hash,actor.device_id,cmd.item_id,version,stop,send,cmd.expected_execution_id,cmd.confirm_stop,actor.device_name]).map_err(|_| err())?;
                tx.execute("INSERT INTO zcode_queue_state(session_id,version,auto_drain,pause_reason) VALUES (?1,1,0,'priority') ON CONFLICT(session_id) DO UPDATE SET version=version+1,auto_drain=0,pause_reason='priority'", [&session]).map_err(|_| err())?;
                super::super::audit::record_start_conn(&tx, now, &actor.device_id, &actor.device_name, &session, "queue_priority", "priority").map_err(|_| err())?;
                (true,stop,send)
            };
            tx.commit().map_err(|_| err())?;
            Ok(PriorityClaim { operation: QueueOperationView { request_id: cmd.request_id.clone(),state: QueueOperationState::InFlight,receipt: None,stop_failure: None },is_owner: owner,stop_action_id,send_action_id })
        })?;
        claim.operation = self.operation(actor, &cmd.request_id)?.ok_or_else(err)?;
        Ok(claim)
    }
    pub(crate) fn mark_stop_claimed(
        &self,
        actor: &QueueActor,
        request_id: &str,
        generation: u64,
        execution: &str,
    ) -> ZResult<bool> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
        let generation = i64::try_from(generation).map_err(|_| err())?;
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let visible: i64 = tx.query_row("SELECT count(*) FROM zcode_queue_operations WHERE request_id=?1 AND kind='priority' AND device_id=?2",rusqlite::params![request_id,actor.device_id],|r| r.get(0)).map_err(|_| err())?;
            if visible == 0 { return Err(hidden()); }
            let changed = tx.execute("UPDATE zcode_queue_operations SET stop_claimed=1,stop_generation=?1 WHERE request_id=?2 AND device_id=?3 AND kind='priority' AND expected_execution_id=?4 AND confirm_stop=1 AND stop_claimed=0 AND device_name=?5 AND operation_state='in_flight' AND EXISTS (SELECT 1 FROM zcode_send_queue q WHERE q.priority_request=zcode_queue_operations.request_id AND q.state='queued')", rusqlite::params![generation,request_id,actor.device_id,execution,actor.device_name]).map_err(|_| err())?;
            if changed == 1 {
                let session: String = tx.query_row("SELECT q.session_id FROM zcode_send_queue q JOIN zcode_queue_operations o ON o.item_id=q.item_id WHERE o.request_id=?1", [request_id], |r| r.get(0)).map_err(|_| err())?;
                super::super::audit::record_start_conn(&tx, chrono::Utc::now().timestamp_millis(), &actor.device_id, &actor.device_name, &session, "queue_stop", "stop").map_err(|_| err())?;
                tx.commit().map_err(|_| err())?;
                return Ok(true);
            }
            let existing: i64 = tx.query_row("SELECT count(*) FROM zcode_queue_operations WHERE request_id=?1 AND device_id=?2 AND kind='priority' AND expected_execution_id=?3 AND confirm_stop=1 AND stop_claimed=1 AND stop_generation=?4 AND device_name=?5", rusqlite::params![request_id,actor.device_id,execution,generation,actor.device_name], |r| r.get(0)).map_err(|_| err())?;
            if existing == 1 { Ok(false) } else { Err(invalid()) }
        })
    }
    pub(crate) fn settle_dispatch(
        &self,
        claim: &DispatchClaim,
        receipt: &super::super::types::ActionReceipt,
        now: i64,
    ) -> ZResult<()> {
        use super::super::types::{ActionState, SendDelivery};
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        if receipt.action_id != claim.ctx.action_id
            || receipt.session_id != claim.target.session_id
            || receipt.generation != claim.target.generation
        {
            return Err(super::super::types::ZcodeError::of(
                super::super::types::codes::INVALID_ACTION,
            ));
        }
        let (state, pause, clear) = match (receipt.state, &receipt.send_admission) {
            (ActionState::SendFailed, _) => (
                "queued",
                Some(receipt.reason_code.as_deref().unwrap_or("send_failed")),
                false,
            ),
            (ActionState::Unknown, _) | (ActionState::Accepted, None) => {
                ("unknown", Some("unknown"), false)
            }
            (ActionState::Rejected | ActionState::Noop, _) => {
                ("failed", Some("send_rejected"), false)
            }
            (ActionState::Accepted, Some(admission)) => (
                "accepted",
                if admission.delivery == SendDelivery::StartNow {
                    None
                } else {
                    Some("official_queue")
                },
                true,
            ),
            _ => {
                return Err(super::super::types::ZcodeError::of(
                    super::super::types::codes::INVALID_ACTION,
                ))
            }
        };
        let json = serde_json::to_string(receipt).map_err(|_| err())?;
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let prior: Option<String> = tx.query_row("SELECT receipt FROM zcode_send_queue WHERE item_id=?1 AND dispatch_action_id=?2", rusqlite::params![claim.item_id,claim.ctx.action_id], |r| r.get(0)).map_err(|_| err())?;
            if prior.as_deref().and_then(|s| serde_json::from_str::<super::super::types::ActionReceipt>(s).ok()).as_ref() == Some(receipt) { return Ok(()); }
            let changed = tx.execute("UPDATE zcode_send_queue SET state=?1,item_version=item_version+1,receipt=?2,draft=CASE WHEN ?3 THEN NULL ELSE draft END,prepared=CASE WHEN ?3 THEN '' ELSE prepared END,priority_request=CASE WHEN ?1='queued' THEN NULL ELSE priority_request END WHERE item_id=?4 AND state IN ('dispatching','unknown') AND dispatch_action_id=?5", rusqlite::params![state,json,clear,claim.item_id,claim.ctx.action_id]).map_err(|_| err())?;
            if changed != 1 { return Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)); }
            let operation_state = if state == "accepted" { "completed" } else if state == "unknown" { "unknown" } else { "failed" };
            tx.execute("UPDATE zcode_queue_operations SET operation_state=?1,operation_receipt=?2 WHERE kind='priority' AND send_action_id=?3 AND device_id=?4", rusqlite::params![operation_state,json,claim.ctx.action_id,claim.ctx.device_id]).map_err(|_| err())?;
            if let Some(reason) = pause {
                tx.execute("INSERT INTO zcode_queue_state(session_id,version,auto_drain,pause_reason) VALUES (?1,1,0,?2) ON CONFLICT(session_id) DO UPDATE SET version=version+1,auto_drain=0,pause_reason=?2", rusqlite::params![claim.target.session_id,reason]).map_err(|_| err())?;
            } else {
                tx.execute("UPDATE zcode_queue_state SET version=version+1 WHERE session_id=?1", [&claim.target.session_id]).map_err(|_| err())?;
            }
            super::super::audit::record_terminal_conn(&tx, now, &claim.ctx.device_id, &claim.ctx.device_name, &claim.target.session_id, "queue_dispatch", "dispatch", receipt.state.as_str()).map_err(|_| err())?;
            tx.commit().map_err(|_| err())?;
            Ok(())
        })
    }
    pub(crate) fn head_matches_target(
        &self,
        key: &TargetKey,
        target: &super::super::types::BoundTarget,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let row: Option<(String,Option<String>)> = c.query_row("SELECT workspace_path,workspace_identity FROM zcode_send_queue WHERE session_id=?1 AND state='queued' ORDER BY seq LIMIT 1",[&key.session_id],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|err())?;
            Ok(row.is_none_or(|(path,identity)| target.session_id == key.session_id && workspace_matches(&path, &target.workspace_path) && (identity.is_none() || identity == target.workspace_identity)))
        })
    }
    pub(crate) fn attachments_valid(
        &self,
        key: &TargetKey,
        item_id: Option<&str>,
        workspace: &str,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self.store.with(|c| {
            let sql = if item_id.is_some() {
                "SELECT draft FROM zcode_send_queue WHERE session_id=?1 AND item_id=?2 AND state IN ('queued','dispatching')"
            } else {
                "SELECT draft FROM zcode_send_queue WHERE session_id=?1 AND state='queued' ORDER BY seq LIMIT 1"
            };
            if let Some(id) = item_id { c.query_row(sql, rusqlite::params![key.session_id,id], |r| r.get(0)).optional() }
            else { c.query_row(sql, [&key.session_id], |r| r.get(0)).optional() }
        }).map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))?;
        let Some(raw) = raw else {
            return Ok(false);
        };
        let draft: QueueDraft = serde_json::from_str(&raw).map_err(|_| {
            super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED)
        })?;
        Ok(draft.attachments.iter().all(|a| {
            crate::remote::attachments::valid_attachment_path(
                std::path::Path::new(workspace),
                &key.session_id,
                &a.path,
            )
        }))
    }
    pub(crate) fn dispatch_attachments_valid(
        &self,
        key: &TargetKey,
        device_id: &str,
        action_id: &str,
        workspace: &str,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let item: Option<String> = self.store.with(|c| c.query_row(
            "SELECT item_id FROM zcode_send_queue WHERE session_id=?1 AND device_id=?2 AND dispatch_action_id=?3 AND state='dispatching'",
            rusqlite::params![key.session_id, device_id, action_id], |r| r.get(0),
        ).optional()).map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))?;
        match item {
            Some(item) => self.attachments_valid(key, Some(&item), workspace),
            None => Ok(false),
        }
    }
    pub(crate) fn priority_stop_attachments_valid(
        &self,
        key: &TargetKey,
        device_id: &str,
        action_id: &str,
        workspace: &str,
        generation: u64,
        execution_id: &str,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let generation = i64::try_from(generation).map_err(|_| {
            super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)
        })?;
        let row: Option<(String,String)> = self.store.with(|c| c.query_row(
            "SELECT o.kind,o.item_id FROM zcode_queue_operations o LEFT JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.stop_action_id=?1 AND o.device_id=?2 AND o.stop_claimed=1 AND o.operation_state='in_flight' AND o.stop_generation=?4 AND o.expected_execution_id=?5 AND ((o.kind='priority' AND q.session_id=?3 AND q.priority_request=o.request_id AND q.state='queued') OR (o.kind='stop' AND o.item_id=?3))",
            rusqlite::params![action_id, device_id, key.session_id, generation, execution_id], |r| Ok((r.get(0)?,r.get(1)?)),
        ).optional()).map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))?;
        match row {
            Some((kind, item)) if kind == "priority" => {
                self.attachments_valid(key, Some(&item), workspace)
            }
            Some((kind, _)) if kind == "stop" => Ok(true),
            _ => Err(super::super::types::ZcodeError::of(
                super::super::types::codes::NO_SESSION,
            )),
        }
    }
    pub(crate) fn pause_attachment_missing(&self, key: &TargetKey, now: i64) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let changed = tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='attachment_missing' WHERE session_id=?1 AND auto_drain<>0", [&key.session_id]).map_err(|_| err())?;
            if changed != 0 { super::super::audit::record_start_conn(&tx, now, "", "Tuvis", &key.session_id, "queue_attachment_missing", "paused").map_err(|_| err())?; }
            tx.commit().map_err(|_| err())
        })
    }
    pub(crate) fn pause_target_mismatch(&self, key: &TargetKey, now: i64) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_|err())?;
            let changed=tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='target_changed' WHERE session_id=?1 AND auto_drain<>0",[&key.session_id]).map_err(|_|err())?;
            if changed != 0 { super::super::audit::record_start_conn(&tx,now,"","Tuvis",&key.session_id,"queue_target_changed","paused").map_err(|_|err())?; }
            tx.commit().map_err(|_|err())
        })
    }
    pub(crate) fn mark_unprovable_execution_target(
        &self,
        key: &TargetKey,
        now: i64,
    ) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx=c.unchecked_transaction().map_err(|_|err())?;
            let changed=tx.execute("UPDATE zcode_send_queue SET receipt=json_set(receipt,'$._queueTargetUnconfirmed',1) WHERE session_id=?1 AND state='accepted' AND coalesce(json_extract(receipt,'$.sendAdmission.delivery'),'')='startNow' AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(receipt,'$._queueUnconfirmed'),0)=0 AND coalesce(json_extract(receipt,'$._queueRestartUnconfirmed'),0)=0 AND coalesce(json_extract(receipt,'$._queueTargetUnconfirmed'),0)=0",[&key.session_id]).map_err(|_|err())?;
            if changed != 0 { tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='target_changed' WHERE session_id=?1",[&key.session_id]).map_err(|_|err())?; super::super::audit::record_start_conn(&tx,now,"","Tuvis",&key.session_id,"queue_target_changed","unconfirmed").map_err(|_|err())?; }
            tx.commit().map_err(|_|err())
        })
    }
    pub(crate) fn mark_changed_execution_target(
        &self,
        key: &TargetKey,
        target: &super::super::types::BoundTarget,
        now: i64,
    ) -> ZResult<()> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx=c.unchecked_transaction().map_err(|_|err())?;
            let row:Option<(String,String)>=tx.query_row("SELECT item_id,dispatch_target FROM zcode_send_queue WHERE session_id=?1 AND state='accepted' AND coalesce(json_extract(receipt,'$.sendAdmission.delivery'),'')='startNow' AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(receipt,'$._queueUnconfirmed'),0)=0 AND coalesce(json_extract(receipt,'$._queueRestartUnconfirmed'),0)=0 AND coalesce(json_extract(receipt,'$._queueTargetUnconfirmed'),0)=0 ORDER BY seq LIMIT 1",[&key.session_id],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|err())?;
            if let Some((item,json))=row {
                let original = decode_dispatch_target(&json).map_err(|_|err())?;
                if original.binding_lease.is_none() || original != *target {
                    tx.execute("UPDATE zcode_send_queue SET receipt=json_set(receipt,'$._queueTargetUnconfirmed',1) WHERE item_id=?1",[item]).map_err(|_|err())?;
                    tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='target_changed' WHERE session_id=?1",[&key.session_id]).map_err(|_|err())?;
                    super::super::audit::record_start_conn(&tx,now,"","Tuvis",&key.session_id,"queue_target_changed","unconfirmed").map_err(|_|err())?;
                }
            }
            tx.commit().map_err(|_|err())
        })
    }
    pub(crate) fn matches_execution_target(
        &self,
        key: &TargetKey,
        target: &super::super::types::BoundTarget,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let json: Option<String> = c.query_row("SELECT dispatch_target FROM zcode_send_queue WHERE session_id=?1 AND state='accepted' AND coalesce(json_extract(receipt,'$.sendAdmission.delivery'),'startNow')='startNow' AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(receipt,'$._queueUnconfirmed'),0)=0 AND coalesce(json_extract(receipt,'$._queueRestartUnconfirmed'),0)=0 AND coalesce(json_extract(receipt,'$._queueTargetUnconfirmed'),0)=0 ORDER BY seq LIMIT 1", [&key.session_id], |r| r.get(0)).optional().map_err(|_| err())?;
            let Some(json) = json else { return Ok(false); };
            let original = decode_dispatch_target(&json).map_err(|_| err())?;
            Ok(original.binding_lease.is_some() && original == *target && target.session_id == key.session_id)
        })
    }
    /// 已确认的 R04 定向停止只消费其明确执行目标；不把停止伪造成自然 success，
    /// 也不清除其他 input 的活动前序或任何非成功终态。
    pub(crate) fn clear_previous_turn_priority_stop(
        &self,
        key: &TargetKey,
        execution_id: &str,
    ) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|conn| {
            conn.execute(
                "UPDATE zcode_queue_state SET previous_turn_active=NULL WHERE session_id=?1 AND coalesce(json_extract(previous_turn_active,'$.executionId'),'')=?2",
                rusqlite::params![key.session_id, execution_id],
            )
            .map_err(|_| err())?;
            Ok(())
        })
    }

    /// C-3 废止：idle（`active_works` 为空）不是「前序已可归因地自然结束」。
    /// 旧实现在宿主一空闲就改写 `unknown:unattributed_active` 并放开
    /// `auto_drain`，会让后续消息越过一个实际仍在跑/结果未知的前序（违反 D24
    /// 排序）。生产释放路径已收敛到 [`Self::observe_previous_turn`] 的 success
    /// 分支（可归因终态才放开），本函数仅保留供历史对照，**不得再被调用**。
    #[allow(dead_code)]
    pub(crate) fn release_unattributed_idle(&self, key: &TargetKey) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|conn| {
            let tx = conn.unchecked_transaction().map_err(|_| err())?;
            let changed = tx.execute("UPDATE zcode_queue_state SET auto_drain=1,pause_reason=NULL,version=version+1 WHERE session_id=?1 AND pause_reason='previous_turn_unknown' AND previous_turn_active IS NULL AND previous_turn_terminal IS NULL AND EXISTS (SELECT 1 FROM zcode_send_queue WHERE session_id=?1 AND state='queued' AND predecessor_evidence='unknown:unattributed_active') AND NOT EXISTS (SELECT 1 FROM zcode_send_queue WHERE session_id=?1 AND state='queued' AND predecessor_evidence IS NULL)", [&key.session_id]).map_err(|_| err())?;
            if changed != 0 {
                tx.execute("UPDATE zcode_send_queue SET predecessor_evidence='idle_observed' WHERE session_id=?1 AND state='queued' AND predecessor_evidence='unknown:unattributed_active'", [&key.session_id]).map_err(|_| err())?;
            }
            tx.commit().map_err(|_| err())?;
            Ok(())
        })
    }

    /// C-3：**守卫语义（非放开路径）**——这里是「纯 Unknown 永不自动释放」的
    /// 显式代码化。本函数在当前 schema 下恒返回 `Ok(false)`：归因条件（要求
    /// `previous_turn_active` 或 `previous_turn_terminal` 之一非空）与幂等 WHERE
    /// （要求两列均为空）互斥。真正的状态迁移由 [`Self::observe_previous_turn`]
    /// 的 success 分支单一持有（`active_match` / `synthetic_match` 且活动前序
    /// 兼容时才清 `previous_turn_active` 并解除 `previous_turn_unknown`）。
    /// 本函数存在的意义：在调用点显式表达「这里**不是**释放点」，并在未来
    /// schema 变化时提供唯一的收口位置——任何"可归因才放开"的扩展都必须先改
    /// 这里的判据，而不是在 flush 路径上另开一个 idle 闸。
    ///
    /// 调用方必须传入同一代际、`terminal=true` 且 `result_type = "success"`
    /// 的观察（见 [`is_natural_success`]；失败/取消/审批都不算）。归因匹配
    /// （满足其一，仅用于判定"该观察确实属于持久前序"）：
    /// - **A**：持久 `previous_turn_active` 的 `input_id`/`generation` 与
    ///   observation 相同，且 `observation.revision` 不早于 active.revision；
    /// - **B**：持久 `previous_turn_terminal` 是 `settle_previous_turn_missing`
    ///   写入的合成 unknown（`result_type = None`），`input_id`/`generation`
    ///   相同，且 `observation.revision` 不早于该终态（同一回合的迟到 success
    ///   精确替换）。
    ///
    /// 纯 Unknown（两列都空，即入队时 activeWork 没有 `sourceCommandId`）**永不
    /// 自动释放**：`ExecutionTerminal` 不携带 `foregroundExecutionId`，宿主后来
    /// 报出的无关 X success 同样具备非空 `input_id`，只有持久绑定能区分二者。
    ///
    /// 本函数只**放开闸门并标记证据**，不写 `previous_turn_terminal`：终态事实
    /// 由紧随其后的 `observe_previous_turn` 单一负责，避免两处写同一列让 success
    /// 分支命中“完全相同的重复事实”去重而漏清 `previous_turn_active`。
    pub(crate) fn release_unattributed_on_attributable_success(
        &self,
        key: &TargetKey,
        input_id: &str,
        generation: u64,
        revision: u64,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|conn| {
            let tx = conn.unchecked_transaction().map_err(|_| err())?;
            let row: Option<(Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT previous_turn_active,previous_turn_terminal FROM zcode_queue_state WHERE session_id=?1",
                    [&key.session_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|_| err())?;
            // 尚无本地队列状态（或状态行缺失）时没有可释放的暂停。
            let Some((active_raw, terminal_raw)) = row else {
                return Ok(false);
            };
            let decode = |raw: Option<String>| {
                raw.map(|json| {
                    serde_json::from_str::<ExecutionObservation>(&json).map_err(|_| err())
                })
                .transpose()
            };
            let active = decode(active_raw)?;
            let terminal = decode(terminal_raw)?;
            let attributed = active.as_ref().is_some_and(|active| {
                active.input_id == input_id
                    && active.generation == generation
                    && active.revision <= revision
            }) || terminal.as_ref().is_some_and(|terminal| {
                terminal.input_id == input_id
                    && terminal.generation == generation
                    && terminal.result_type.is_none()
                    && terminal.revision <= revision
            });
            if !attributed {
                return Ok(false);
            }
            // 幂等条件：只有“已无持久前序列”的窗口才由本函数放开；仍挂着
            // active/terminal 的状态交给 observe_previous_turn 的 success 分支
            // 做原子清理（那里同时核对活动前序兼容性）。
            let changed = tx.execute(
                "UPDATE zcode_queue_state SET auto_drain=1,pause_reason=NULL,version=version+1 WHERE session_id=?1 AND previous_turn_active IS NULL AND previous_turn_terminal IS NULL",
                [&key.session_id],
            ).map_err(|_| err())?;
            if changed == 1 {
                tx.execute(
                    "UPDATE zcode_send_queue SET predecessor_evidence='attributed_success' WHERE session_id=?1 AND state='queued' AND predecessor_evidence='unknown:unattributed_active'",
                    [&key.session_id],
                )
                .map_err(|_| err())?;
            }
            tx.commit().map_err(|_| err())?;
            Ok(changed == 1)
        })
    }

    /// 持久化自动接力所依据的宿主前序。与普通 accepted 行屏障互补：
    /// 宿主本地输入不是本队列写出的，也必须能阻塞后续 FIFO。
    pub(crate) fn observe_previous_turn(
        &self,
        key: &TargetKey,
        observation: &ExecutionObservation,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let encoded = serde_json::to_string(observation).map_err(|_| err())?;
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let state: Option<PreviousTurnState> = tx
                .query_row(
                    "SELECT auto_drain,pause_reason,previous_turn_active,previous_turn_terminal,previous_turn_reviewed FROM zcode_queue_state WHERE session_id=?1",
                    [&key.session_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )
                .optional()
                .map_err(|_| err())?;
            let Some((auto_drain, pause_reason, active_raw, terminal_raw, reviewed_raw)) = state else {
                // 尚无本地待发时不创建全局观察账；入队后到来的新鲜活动/终态
                // 才会成为该队首的前序。
                return Ok(false);
            };
            let decode = |raw: Option<String>| {
                raw.map(|json| serde_json::from_str::<ExecutionObservation>(&json).map_err(|_| err()))
                    .transpose()
            };
            let active = decode(active_raw)?;
            let previous_terminal = decode(terminal_raw)?;
            let reviewed = decode(reviewed_raw)?;

            // 本地 accepted 项已有自己的精确屏障和 result_type 账本，不能再用
            // 宿主前序状态机给它制造第二份未知/成功结论。
            let local_accepted: i64 = tx.query_row(
                "SELECT count(*) FROM zcode_send_queue q WHERE q.session_id=?1 AND q.state='accepted' AND coalesce(json_extract(q.receipt,'$.sendAdmission.delivery'),'')='startNow' AND coalesce(json_extract(q.receipt,'$.sendAdmission.inputId'),'')=?2 AND (coalesce(json_extract(q.receipt,'$._queueTerminal'),0)=0 OR q.result_type IS NOT NULL OR coalesce(json_extract(q.receipt,'$._queueResultType'),'')<>'' OR coalesce(json_extract(q.receipt,'$._queueResultReviewed'),0)=1)",
                rusqlite::params![key.session_id, observation.input_id],
                |row| row.get(0),
            ).map_err(|_| err())?;
            if local_accepted != 0 {
                if active.as_ref().is_some_and(|active| {
                    active.generation == observation.generation
                        && active.input_id == observation.input_id
                }) {
                    tx.execute(
                        "UPDATE zcode_queue_state SET previous_turn_active=NULL WHERE session_id=?1",
                        [&key.session_id],
                    ).map_err(|_| err())?;
                }
                tx.commit().map_err(|_| err())?;
                return Ok(false);
            }

            if !observation.terminal {
                // 终态之后迟到的 running 不得复活旧前序。
                if previous_terminal.as_ref().is_some_and(|terminal| {
                    terminal.generation == observation.generation
                        && terminal.input_id == observation.input_id
                        && terminal.revision >= observation.revision
                }) {
                    return Ok(false);
                }
                // 已绑定前序只能由同一 input 和 generation 推进；不能让后来
                // 回合覆盖，也不能给未知前序补造身份。入队时已证空闲的队首，
                // 则必须记录其后新出现的宿主回合并暂停，直到该回合结算。
                let bound = active.as_ref().filter(|current| {
                    current.generation == observation.generation
                        && current.input_id == observation.input_id
                });
                let may_bind_new = active.is_none()
                    && head_predecessor_marker_conn(&tx, &key.session_id)?
                        .is_some_and(|marker| marker.as_deref() == Some("none"));
                let advanced = may_bind_new || bound.is_some_and(|current| observation.revision > current.revision);
                if advanced {
                    tx.execute(
                        "UPDATE zcode_queue_state SET previous_turn_active=?2 WHERE session_id=?1",
                        rusqlite::params![key.session_id, encoded],
                    )
                    .map_err(|_| err())?;
                }
                // 仍在运行：只要自动排水是开的就停下（发送前还会核空闲输入面），
                // 但暂停本身不构成任何终态证据。
                if auto_drain != 0 && (active.is_some() || may_bind_new) {
                    tx.execute(
                        "UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='previous_turn_running' WHERE session_id=?1",
                        [&key.session_id],
                    )
                    .map_err(|_| err())?;
                }
                tx.commit().map_err(|_| err())?;
                return Ok(advanced || (auto_drain != 0 && active.is_some()));
            }

            // 未核对的**具体**非成功证据不能被新回合 success 或其他终态覆盖。
            // 「缺失终态」合成的 unknown（result_type=None）只是证据不足；同一
            // input+generation 后来到达的具体终态是更强证据，允许替换。
            if previous_terminal.as_ref().is_some_and(|previous| {
                previous.result_type.is_some()
                    && previous_turn_non_success(previous)
                    && reviewed.as_ref() != Some(previous)
            }) {
                return Ok(false);
            }
            // 合成 unknown 只能被同一 input+generation 的具体终态替换。
            if previous_terminal.as_ref().is_some_and(|previous| {
                previous.result_type.is_none()
                    && (previous.input_id != observation.input_id
                        || previous.generation != observation.generation)
            }) {
                return Ok(false);
            }
            if previous_terminal.as_ref().is_some_and(|previous| {
                previous.generation > observation.generation
                    || (previous.generation == observation.generation
                        && previous.revision > observation.revision)
            }) {
                return Ok(false);
            }
            // 只有完全相同的重复事实去重；同键 success -> failed/unknown 必须
            // 继续走下面的保守收口，不能因首次 success 已存在而忽略。
            if previous_terminal.as_ref() == Some(observation) {
                return Ok(false);
            }
            tx.execute(
                "UPDATE zcode_queue_state SET previous_turn_terminal=?2,version=version+1 WHERE session_id=?1",
                rusqlite::params![key.session_id, encoded],
            )
            .map_err(|_| err())?;
            let active_match = active.as_ref().is_some_and(|current| {
                current.generation == observation.generation
                    && current.input_id == observation.input_id
                    && current.revision <= observation.revision
            });
            let result = observation.result_type.as_deref().filter(|result| !result.is_empty());
            if result == Some("success") {
                // 同一 A 的「缺失终态」合成 unknown 被迟到 success 精确替换时，
                // 也要释放它造成的 previous_turn_unknown 暂停。
                let synthetic_match = previous_terminal.as_ref().is_some_and(|previous| {
                    previous.result_type.is_none()
                        && previous.input_id == observation.input_id
                        && previous.generation == observation.generation
                        && previous.revision <= observation.revision
                });
                // C02：释放前必须确认当前活动前序仍是同一回合（或已为空）。
                // 否则 A 的迟到 success 会抹掉之后开始的宿主本地新回合 B2 的
                // previous_turn_active 并释放暂停，让后继越过未证明的前序。
                let active_compatible = active.as_ref().is_none_or(|current| {
                    current.generation == observation.generation
                        && current.input_id == observation.input_id
                });
                // 只有同一 input+generation 的活动前序能释放自动暂停；单独的
                // 旧 success 不能抵消另一个活动回合或人工暂停。
                //
                // **C-3：这是全仓唯一的真实释放路径。** `flush_one_inner` 不再
                // 因 idle 释放，`release_unattributed_on_attributable_success`
                // 只是显式守卫（恒 false）。可归因自然成功在这里完成三件事：
                // 落终态事实、清活动前序、解除 `previous_turn_unknown`。
                if (active_match || synthetic_match) && active_compatible {
                    tx.execute(
                        "UPDATE zcode_queue_state SET previous_turn_active=NULL WHERE session_id=?1",
                        [&key.session_id],
                    )
                    .map_err(|_| err())?;
                    // C-3：可归因自然成功同样要解除 `previous_turn_unknown`
                    // 暂停。该暂停可能来自入队时的纯 Unknown（后来同一回合的
                    // sourceCommandId 才出现），或来自合成 unknown 终态；
                    // 归因成立（active_match / synthetic_match 且 active 兼容）
                    // 才允许放开，纯 Unknown（两列皆空）永远走不到这里。
                    if pause_reason.as_deref() == Some("previous_turn_running")
                        || ((active_match || synthetic_match)
                            && pause_reason.as_deref() == Some("previous_turn_unknown"))
                    {
                        tx.execute(
                            "UPDATE zcode_queue_state SET auto_drain=1,pause_reason=NULL WHERE session_id=?1 AND pause_reason IN ('previous_turn_running','previous_turn_unknown')",
                            [&key.session_id],
                        )
                        .map_err(|_| err())?;
                    }
                }
            } else {
                let reason = match result {
                    Some("cancelled") => "previous_turn_cancelled",
                    Some("failed") => "previous_turn_failed",
                    _ => "previous_turn_unknown",
                };
                if active_match {
                    tx.execute(
                        "UPDATE zcode_queue_state SET previous_turn_active=NULL WHERE session_id=?1",
                        [&key.session_id],
                    )
                    .map_err(|_| err())?;
                }
                let automatic = auto_drain != 0
                    || pause_reason
                        .as_deref()
                        .is_some_and(|pause| pause.starts_with("previous_turn_"));
                let reviewed_match = reviewed.as_ref() == Some(observation);
                if !reviewed_match
                    && automatic
                    && (auto_drain != 0 || pause_reason.as_deref() != Some(reason))
                {
                    tx.execute(
                        "UPDATE zcode_queue_state SET auto_drain=0,pause_reason=?2 WHERE session_id=?1",
                        rusqlite::params![key.session_id, reason],
                    )
                    .map_err(|_| err())?;
                    super::super::audit::record_start_conn(
                        &tx,
                        chrono::Utc::now().timestamp_millis(),
                        "",
                        "Tuvis",
                        &key.session_id,
                        "queue_terminal_blocked",
                        reason,
                    )
                    .map_err(|_| err())?;
                }
            }
            tx.commit().map_err(|_| err())?;
            Ok(true)
        })
    }

    /// 新鲜空闲视图没有给出前序终态时，统一按未知收口；不能把“活动工作
    /// 消失”当成成功。未知也写成独立终态事实，供重启和 R04 最终认领核对。
    pub(crate) fn settle_previous_turn_missing(
        &self,
        key: &TargetKey,
        generation: u64,
        revision: u64,
        idle: bool,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let state: Option<PreviousTurnState> = tx
                .query_row(
                    "SELECT auto_drain,pause_reason,previous_turn_active,previous_turn_terminal,previous_turn_reviewed FROM zcode_queue_state WHERE session_id=?1",
                    [&key.session_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )
                .optional()
                .map_err(|_| err())?;
            let Some((_auto_drain, _pause_reason, active_raw, terminal_raw, reviewed_raw)) = state else {
                return Ok(false);
            };
            // 只有明确 idle 才能结算“消失无终态”；运行中的 priority 不得
            // 被误判。人工暂停不阻止事实落账，queueVersion 也必须前进。
            if !idle {
                return Ok(false);
            }
            let Some(active) = active_raw
                .map(|json| serde_json::from_str::<ExecutionObservation>(&json).map_err(|_| err()))
                .transpose()?
            else {
                return Ok(false);
            };
            let local_accepted: i64 = tx.query_row(
                "SELECT count(*) FROM zcode_send_queue q WHERE q.session_id=?1 AND q.state='accepted' AND coalesce(json_extract(q.receipt,'$.sendAdmission.delivery'),'')='startNow' AND coalesce(json_extract(q.receipt,'$.sendAdmission.inputId'),'')=?2 AND (coalesce(json_extract(q.receipt,'$._queueTerminal'),0)=0 OR q.result_type IS NOT NULL OR coalesce(json_extract(q.receipt,'$._queueResultType'),'')<>'' OR coalesce(json_extract(q.receipt,'$._queueResultReviewed'),0)=1)",
                rusqlite::params![key.session_id, active.input_id],
                |row| row.get(0),
            ).map_err(|_| err())?;
            if local_accepted != 0 {
                tx.execute(
                    "UPDATE zcode_queue_state SET previous_turn_active=NULL WHERE session_id=?1",
                    [&key.session_id],
                ).map_err(|_| err())?;
                tx.commit().map_err(|_| err())?;
                return Ok(false);
            }
            let terminal = terminal_raw
                .map(|json| serde_json::from_str::<ExecutionObservation>(&json).map_err(|_| err()))
                .transpose()?;
            let reviewed = reviewed_raw
                .map(|json| serde_json::from_str::<ExecutionObservation>(&json).map_err(|_| err()))
                .transpose()?;
            let covered = terminal.as_ref().is_some_and(|terminal| {
                terminal.generation == active.generation
                    && terminal.input_id == active.input_id
                    && terminal.revision >= active.revision
            });
            if covered || (active.generation == generation && active.revision > revision) {
                return Ok(false);
            }
            // **换代后的 idle 不能结算旧代际绑定的前序**：此时旧回合的终态已不可
            // 观察，合成一个「新代际 unknown」等于把 A 的终态事实改写成新桥的结论，
            // 后续同 inputId 的新代际回合会被误当成 A（C-3 跨代际负例）。
            if generation != active.generation {
                return Ok(false);
            }
            // 已有其他未核对非成功事实时保留它，不用新的 unknown 覆盖证据。
            if terminal.as_ref().is_some_and(|terminal| {
                previous_turn_non_success(terminal) && reviewed.as_ref() != Some(terminal)
            }) {
                return Ok(false);
            }
            let unknown = ExecutionObservation {
                input_id: active.input_id,
                execution_id: active.execution_id,
                terminal: true,
                revision: revision.max(active.revision),
                // 合成终态必须沿用原前序自己的代际（此处已校验同代），否则
                // `covered`/`synthetic_match` 的身份核对会出现代际错位。
                generation: active.generation,
                result_type: None,
            };
            let encoded = serde_json::to_string(&unknown).map_err(|_| err())?;
            tx.execute(
                "UPDATE zcode_queue_state SET previous_turn_terminal=?2,previous_turn_active=NULL,version=version+1 WHERE session_id=?1",
                rusqlite::params![key.session_id, encoded],
            )
            .map_err(|_| err())?;
            let changed = tx.execute(
                "UPDATE zcode_queue_state SET auto_drain=0,pause_reason='previous_turn_unknown' WHERE session_id=?1 AND (auto_drain<>0 OR pause_reason='previous_turn_running')",
                [&key.session_id],
            )
            .map_err(|_| err())?;
            if changed != 0 {
                super::super::audit::record_start_conn(
                    &tx,
                    chrono::Utc::now().timestamp_millis(),
                    "",
                    "Tuvis",
                    &key.session_id,
                    "queue_terminal_blocked",
                    "previous_turn_unknown",
                )
                .map_err(|_| err())?;
            }
            tx.commit().map_err(|_| err())?;
            Ok(changed != 0)
        })
    }

    pub(crate) fn observe_execution(
        &self,
        key: &TargetKey,
        observation: &ExecutionObservation,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let row: Option<(String, String)> = tx.query_row(
                "SELECT item_id,receipt FROM zcode_send_queue WHERE session_id=?1 AND state='accepted' AND coalesce(json_extract(receipt,'$.sendAdmission.delivery'),'startNow')='startNow' AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(receipt,'$._queueUnconfirmed'),0)=0 AND coalesce(json_extract(receipt,'$._queueRestartUnconfirmed'),0)=0 AND coalesce(json_extract(receipt,'$._queueTargetUnconfirmed'),0)=0 ORDER BY seq LIMIT 1",
                [&key.session_id], |r| Ok((r.get(0)?,r.get(1)?)),
            ).optional().map_err(|_| err())?;
            let Some((item, json)) = row else { return Ok(false); };
            let mut value: serde_json::Value = serde_json::from_str(&json).map_err(|_| err())?;
            let receipt: super::super::types::ActionReceipt = serde_json::from_value(value.clone()).map_err(|_| err())?;
            let matches = receipt.generation == observation.generation && receipt.session_id == key.session_id
                && receipt.send_admission.as_ref().is_some_and(|a| a.delivery == super::super::types::SendDelivery::StartNow && a.input_id == observation.input_id)
                && value.get("_queueRevision").and_then(|v| v.as_u64()).is_none_or(|revision| observation.revision > revision)
                && value.get("_queueExecution").and_then(|v| v.as_str()).is_none_or(|execution| observation.execution_id.as_deref().is_none_or(|id| id == execution));
            if !matches { return Ok(false); }
            let object = value.as_object_mut().ok_or_else(err)?;
            object.insert("_queueRevision".into(), observation.revision.into());
            if let Some(execution) = &observation.execution_id { object.insert("_queueExecution".into(), execution.clone().into()); }
            if observation.terminal { object.insert("_queueTerminal".into(), true.into()); }
            if let Some(result_type) = &observation.result_type {
                object.insert("_queueResultType".into(), result_type.clone().into());
            }
            let result_type = observation.result_type.as_deref().filter(|result| !result.is_empty());
            tx.execute(
                "UPDATE zcode_send_queue SET receipt=?1,result_type=?2 WHERE item_id=?3",
                rusqlite::params![value.to_string(), result_type, item],
            ).map_err(|_| err())?;
            if observation.terminal {
                let reason = match result_type {
                    Some("success") => None,
                    Some("cancelled") => Some("previous_turn_cancelled"),
                    Some("failed") => Some("previous_turn_failed"),
                    _ => Some("previous_turn_unknown"),
                };
                if let Some(reason) = reason {
                    tx.execute(
                        "INSERT INTO zcode_queue_state(session_id,version,auto_drain,pause_reason) VALUES (?1,1,0,?2) ON CONFLICT(session_id) DO UPDATE SET version=version+1,auto_drain=0,pause_reason=?2",
                        rusqlite::params![key.session_id, reason],
                    ).map_err(|_| err())?;
                    super::super::audit::record_start_conn(
                        &tx, chrono::Utc::now().timestamp_millis(), "", "Tuvis",
                        &key.session_id, "queue_terminal_blocked", reason,
                    ).map_err(|_| err())?;
                }
            }
            tx.commit().map_err(|_| err())?;
            Ok(observation.terminal)
        })
    }
    pub(crate) fn acknowledge_unconfirmed(
        &self,
        actor: &QueueActor,
        key: &TargetKey,
        action_id: &str,
        request_id: &str,
        now: i64,
    ) -> ZResult<()> {
        use super::super::types::{codes, ZcodeError};
        use rusqlite::OptionalExtension;
        let err = || ZcodeError::of(codes::STORAGE_FAILED);
        let invalid = || ZcodeError::of(codes::INVALID_ACTION);
        let hidden = || ZcodeError::of(codes::NO_SESSION);
        let hash = super::super::action::payload_hash(
            "barrier_review",
            &key.session_id,
            0,
            &serde_json::json!({"device":actor.device_id,"name":actor.device_name,"actionId":action_id}),
        )?;
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            check_operation_identity(&tx, request_id, Some(&actor.device_id), "barrier_review")?;
            let prior: Option<(String,String)> = tx.query_row("SELECT device_id,payload_hash FROM zcode_queue_operations WHERE request_id=?1", [request_id], |r| Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_| err())?;
            if let Some((owner, old_hash)) = prior { return if owner != actor.device_id { Err(hidden()) } else if old_hash == hash { Ok(()) } else { Err(invalid()) }; }
            let enq_owner: Option<String> = tx.query_row("SELECT device_id FROM zcode_send_queue WHERE request_id=?1", [request_id], |r| r.get(0)).optional().map_err(|_| err())?;
            if let Some(owner) = enq_owner { return Err(if owner == actor.device_id { invalid() } else { hidden() }); }
            // barrier 是会话级，核对也允许当前任意已配对设备执行；这里仍以
            // dispatch_action_id 精确锚定会话内那一条，绝不按“第一条 unknown”猜。
            // 核对动作只清屏障、不重发/不重停，操作者记录在当前 actor 的审计里。
            let row: Option<String> = tx.query_row("SELECT item_id FROM zcode_send_queue WHERE session_id=?1 AND dispatch_action_id=?2 AND state='accepted' AND coalesce(json_extract(receipt,'$.sendAdmission.delivery'),'')='startNow' AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(receipt,'$._queueUnconfirmed'),0)=0 AND (coalesce(json_extract(receipt,'$._queueRestartUnconfirmed'),0)=1 OR coalesce(json_extract(receipt,'$._queueTargetUnconfirmed'),0)=1)", rusqlite::params![key.session_id,action_id], |r| r.get(0)).optional().map_err(|_| err())?;
            let item = row.ok_or_else(hidden)?;
            tx.execute("UPDATE zcode_send_queue SET receipt=json_set(receipt,'$._queueUnconfirmed',1) WHERE item_id=?1", [&item]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='unconfirmed' WHERE session_id=?1", [&key.session_id]).map_err(|_| err())?;
            tx.execute("INSERT INTO zcode_queue_operations(request_id,kind,payload_hash,device_id,device_name,item_id,expected_version,operation_state,expires_at) VALUES (?1,'barrier_review',?2,?3,?4,?5,0,'completed',9223372036854775807)", rusqlite::params![request_id,hash,actor.device_id,actor.device_name,item]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx,now,&actor.device_id,&actor.device_name,&key.session_id,"queue_barrier_review","unconfirmed").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?;
            Ok(())
        })
    }
    pub(crate) fn claim_item(
        &self,
        actor: &QueueActor,
        cmd: &ItemCommand,
        target: &super::super::types::BoundTarget,
        operation_id: &str,
        now: i64,
    ) -> ZResult<DispatchClaim> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
        let version = i64::try_from(cmd.expected_version).map_err(|_| {
            super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)
        })?;
        if operation_id != cmd.request_id {
            return Err(invalid());
        }
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let visible: i64 = tx.query_row("SELECT count(*) FROM zcode_send_queue WHERE item_id=?1 AND device_id=?2",rusqlite::params![cmd.item_id,actor.device_id],|r| r.get(0)).map_err(|_| err())?;
            if visible == 0 { return Err(hidden()); }
            let (session,device_name,text,path,identity,action_id): (String,String,String,String,Option<String>,String) = tx.query_row("SELECT q.session_id,q.device_name,q.prepared,q.workspace_path,q.workspace_identity,o.send_action_id FROM zcode_send_queue q JOIN zcode_queue_operations o ON o.request_id=q.priority_request WHERE q.item_id=?1 AND q.device_id=?2 AND q.item_version=?3 AND q.state='queued' AND q.priority_request=?4 AND o.kind='priority' AND o.device_id=?2 AND o.device_name=?5 AND o.operation_state='in_flight'", rusqlite::params![cmd.item_id,actor.device_id,version,operation_id,actor.device_name], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).map_err(|e| if matches!(e,rusqlite::Error::QueryReturnedNoRows) { invalid() } else { err() })?;
            // 最终认领前再查持久事实，覆盖 begin_priority 后才到达的失败/未知，
            // 以及 pause_reason 已被本次 priority 改写的情形。
            if has_unresolved_previous_turn_conn(&tx, &session)? {
                return Err(super::super::types::ZcodeError::of(super::super::types::codes::QUEUE_REVIEW_REQUIRED));
            }
            let blocked: i64 = tx.query_row("SELECT count(*) FROM zcode_send_queue q WHERE q.session_id=?1 AND (q.state='dispatching' OR (q.state='unknown' AND NOT EXISTS (SELECT 1 FROM zcode_queue_operations r WHERE r.kind='unknown_review' AND r.item_id=q.item_id)) OR (q.state='accepted' AND coalesce(json_extract(q.receipt,'$.sendAdmission.delivery'),'startNow')='startNow' AND coalesce(json_extract(q.receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(q.receipt,'$._queueUnconfirmed'),0)=0))",[&session],|r|r.get(0)).map_err(|_|err())?;
            if blocked != 0 { return Err(invalid()); }
            if session != target.session_id || !workspace_matches(&path, &target.workspace_path) || (identity.is_some() && identity != target.workspace_identity) { return Err(invalid()); }
            if identity.is_none() && target.workspace_identity.is_some() {
                tx.execute("UPDATE zcode_send_queue SET workspace_identity=?1 WHERE item_id=?2 AND workspace_identity IS NULL", rusqlite::params![target.workspace_identity,cmd.item_id]).map_err(|_| err())?;
            }
            let target_json = encode_dispatch_target(target).map_err(|_| err())?;
            let changed = tx.execute("UPDATE zcode_send_queue SET state='dispatching',item_version=item_version+1,dispatch_action_id=?1,dispatch_target=?2 WHERE item_id=?3 AND state='queued' AND priority_request=?4", rusqlite::params![action_id,target_json,cmd.item_id,operation_id]).map_err(|_| err())?;
            if changed != 1 { return Err(invalid()); }
            tx.execute("UPDATE zcode_queue_state SET version=version+1 WHERE session_id=?1", [&session]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx, now, &actor.device_id, &device_name, &session, "queue_dispatch", "dispatch").map_err(|_| err())?;
            let prepared = super::super::command::PreparedSend::from_stored(text)?;
            tx.commit().map_err(|_| err())?;
            Ok(DispatchClaim { item_id: cmd.item_id.clone(), ctx: super::super::types::ActionContext { action_id,device_id: actor.device_id.clone(),device_name },target: target.clone(),prepared })
        })
    }
    pub(crate) fn claim_next(
        &self,
        key: &TargetKey,
        target: &super::super::types::BoundTarget,
        now: i64,
    ) -> ZResult<Option<DispatchClaim>> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        if key.session_id != target.session_id {
            return Err(super::super::types::ZcodeError::of(
                super::super::types::codes::INVALID_ACTION,
            ));
        }
        self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            // 即使启动恢复尚未跑到，也必须在实际领取前补上旧未知终态的持久闸。
            pause_legacy_unknown_terminal_conn(&tx, now)?;
            let legacy: i64 = tx.query_row("SELECT count(*) FROM zcode_send_queue WHERE session_id=?1 AND state='queued' AND predecessor_evidence IS NULL", [&key.session_id], |r| r.get(0)).map_err(|_| err())?;
            if legacy != 0 {
                tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='previous_turn_unknown' WHERE session_id=?1 AND auto_drain<>0", [&key.session_id]).map_err(|_| err())?;
                tx.commit().map_err(|_| err())?;
                return Ok(None);
            }
            let paused: Option<i64> = tx.query_row("SELECT auto_drain FROM zcode_queue_state WHERE session_id=?1", [&key.session_id], |r| r.get(0)).optional().map_err(|_| err())?;
            if paused == Some(0) { return Ok(None); }
            if has_unresolved_previous_turn_conn(&tx, &key.session_id)? {
                return Ok(None);
            }
            let in_flight: i64 = tx.query_row("SELECT count(*) FROM zcode_send_queue WHERE session_id=?1 AND (state='dispatching' OR (state='unknown' AND NOT EXISTS (SELECT 1 FROM zcode_queue_operations r WHERE r.kind='unknown_review' AND r.item_id=zcode_send_queue.item_id)) OR (state='accepted' AND coalesce(json_extract(receipt,'$.sendAdmission.delivery'),'startNow')='startNow' AND coalesce(json_extract(receipt,'$._queueTerminal'),0)=0 AND coalesce(json_extract(receipt,'$._queueUnconfirmed'),0)=0))", [&key.session_id], |r| r.get(0)).map_err(|_| err())?;
            if in_flight != 0 { return Ok(None); }
            let priority: i64 = tx.query_row("SELECT count(*) FROM zcode_send_queue q JOIN zcode_queue_operations o ON o.request_id=q.priority_request WHERE q.session_id=?1 AND o.kind='priority' AND o.operation_state IN ('in_flight','unknown') AND NOT (q.state='unknown' AND EXISTS (SELECT 1 FROM zcode_queue_operations r WHERE r.kind='unknown_review' AND r.item_id=q.item_id))", [&key.session_id], |r| r.get(0)).map_err(|_| err())?;
            if priority != 0 { return Ok(None); }
            let stopping: i64 = tx.query_row("SELECT count(*) FROM zcode_queue_operations WHERE kind='stop' AND item_id=?1 AND (operation_state='in_flight' OR (operation_state='unknown' AND stop_reviewed=0))",[&key.session_id],|r|r.get(0)).map_err(|_|err())?;
            if stopping != 0 { return Ok(None); }
            // **领取前重核队首自己的原证据**：暂停被其他路径放开（旧账 / 旧版本
            // deferred / 人工 resume 之外的状态漂移）也不能让无证队首出站。只核
            // 队首、不跳过它找下一条（D24 一次只派 FIFO 一条）。
            let Some(marker) = head_predecessor_marker_conn(&tx, &key.session_id)? else {
                return Ok(None);
            };
            if !predecessor_released_conn(&tx, &key.session_id, marker.as_deref())? {
                tx.execute("UPDATE zcode_queue_state SET version=version+1,auto_drain=0,pause_reason='previous_turn_unknown' WHERE session_id=?1 AND auto_drain<>0", [&key.session_id]).map_err(|_| err())?;
                tx.commit().map_err(|_| err())?;
                return Ok(None);
            }
            let row: Option<(String,String,String,String,String,Option<String>)> = tx.query_row("SELECT item_id,device_id,device_name,prepared,workspace_path,workspace_identity FROM zcode_send_queue WHERE session_id=?1 AND state='queued' ORDER BY seq LIMIT 1", [&key.session_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional().map_err(|_| err())?;
            let Some((item_id, device_id, device_name, text, path, identity)) = row else { return Ok(None); };
            if !workspace_matches(&path, &target.workspace_path) || (identity.is_some() && identity != target.workspace_identity) { return Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)); }
            if identity.is_none() && target.workspace_identity.is_some() {
                tx.execute("UPDATE zcode_send_queue SET workspace_identity=?1 WHERE item_id=?2 AND workspace_identity IS NULL", rusqlite::params![target.workspace_identity,item_id]).map_err(|_| err())?;
            }
            let action_id = super::super::command::new_command_id();
            let target_json = encode_dispatch_target(target).map_err(|_| err())?;
            // 证据原样保留：领取不是「把待定改成已证」的时机。旧版本曾在这里
            // 把 `deferred → none`，等于用「现在能派」倒推「当时无前序」。
            let changed = tx.execute("UPDATE zcode_send_queue SET state='dispatching',item_version=item_version+1,dispatch_action_id=?1,dispatch_target=?2 WHERE item_id=?3 AND state='queued'", rusqlite::params![action_id,target_json,item_id]).map_err(|_| err())?;
            if changed != 1 { return Err(super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION)); }
            tx.execute("UPDATE zcode_queue_state SET version=version+1 WHERE session_id=?1", [&key.session_id]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx, now, &device_id, &device_name, &key.session_id, "queue_dispatch", "dispatch").map_err(|_| err())?;
            let prepared = super::super::command::PreparedSend::from_stored(text)?;
            tx.commit().map_err(|_| err())?;
            Ok(Some(DispatchClaim { item_id, ctx: super::super::types::ActionContext { action_id,device_id,device_name }, target: target.clone(), prepared }))
        })
    }

    /// **生产 writer 首次接纳前的队列资格**（`ZcodeHub::queue_send_prepared` 用）。
    ///
    /// 需要同时成立：
    /// 1. 本地认领仍属于本次 `action_id` + 设备：行仍是 `dispatching`（未被恢复/
    ///    人工改写/别的动作替换）——只按原认领身份核对，绝不按「最新一条」猜；
    /// 2. 会话没有未核对的非成功前序终态（`previous_turn_terminal` 未 reviewed）；
    /// 3. 队首自己的原前序证据已按原回合释放（见 [`predecessor_released_conn`]）。
    ///
    /// 纯读；任一条不成立都返回 `false`，调用方按**确证零写**结算。
    pub(crate) fn dispatch_predecessor_released(
        &self,
        key: &TargetKey,
        device_id: &str,
        action_id: &str,
    ) -> ZResult<bool> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        self.store.with(|c| {
            let marker: Option<Option<String>> = c
                .query_row(
                    "SELECT predecessor_evidence FROM zcode_send_queue WHERE session_id=?1 AND device_id=?2 AND dispatch_action_id=?3 AND state='dispatching'",
                    rusqlite::params![key.session_id, device_id, action_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|_| err())?;
            let Some(marker) = marker else {
                return Ok(false);
            };
            if has_unresolved_previous_turn_conn(c, &key.session_id)? {
                return Ok(false);
            }
            predecessor_released_conn(c, &key.session_id, marker.as_deref())
        })
    }
    pub(crate) fn retract(&self, actor: &QueueActor, cmd: &ItemCommand) -> ZResult<LocalQueueView> {
        use rusqlite::OptionalExtension;
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let invalid =
            || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
        let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
        let session = self.store.with(|c| {
            let version = i64::try_from(cmd.expected_version).map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION))?;
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            check_operation_identity(&tx, &cmd.request_id, Some(&actor.device_id), "retract")?;
            let enqueue_owner: Option<String> = tx.query_row("SELECT device_id FROM zcode_send_queue WHERE request_id=?1",[&cmd.request_id],|r| r.get(0)).optional().map_err(|_| err())?;
            if let Some(owner) = enqueue_owner { return Err(if owner == actor.device_id { invalid() } else { hidden() }); }
            let existing: Option<(String,String,String,i64,String)> = tx.query_row("SELECT device_id,device_name,item_id,expected_version,kind FROM zcode_queue_operations WHERE request_id=?1", [&cmd.request_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(|_| err())?;
            if let Some((device,name,item,old_version,kind)) = existing {
                if device != actor.device_id { return Err(hidden()); }
                if name != actor.device_name || item != cmd.item_id || version != old_version || kind != "retract" { return Err(invalid()); }
                return tx.query_row("SELECT session_id FROM zcode_send_queue WHERE item_id=?1", [&cmd.item_id], |r| r.get::<_,String>(0)).map_err(|_| err());
            }
            let row: Option<(String,String,i64,Option<String>)> = tx.query_row("SELECT session_id,state,item_version,priority_request FROM zcode_send_queue WHERE item_id=?1 AND device_id=?2", rusqlite::params![cmd.item_id,actor.device_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|_| err())?;
            let (session,state,current,reservation) = row.ok_or_else(hidden)?;
            if state != "queued" || current != version || reservation.is_some() { return Err(invalid()); }
            let changed = tx.execute("UPDATE zcode_send_queue SET state='cancelled',item_version=item_version+1,draft=NULL,prepared='' WHERE item_id=?1 AND device_id=?2 AND state='queued' AND item_version=?3 AND priority_request IS NULL", rusqlite::params![cmd.item_id,actor.device_id,version]).map_err(|_| err())?;
            if changed != 1 { return Err(invalid()); }
            tx.execute("INSERT INTO zcode_queue_operations(request_id,kind,device_id,item_id,expected_version,expires_at,device_name) VALUES (?1,'retract',?2,?3,?4,9223372036854775807,?5)", rusqlite::params![cmd.request_id,actor.device_id,cmd.item_id,version,actor.device_name]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1 WHERE session_id=?1", [&session]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx, chrono::Utc::now().timestamp_millis(), &actor.device_id, &actor.device_name, &session, "queue_retract", "retract").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?;
            Ok(session)
        })?;
        self.view(
            actor,
            &TargetKey {
                session_id: session,
            },
        )
    }
    pub(crate) fn finish_edit(&self, actor: &QueueActor, request_id: &str) -> ZResult<()> {
        let err =
            || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
        let result = self.store.with(|c| {
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            let (session, draft): (String,Option<String>) = tx.query_row("SELECT q.session_id,o.draft FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.request_id=?1 AND o.device_id=?2 AND o.kind='edit'", rusqlite::params![request_id,actor.device_id], |r| Ok((r.get(0)?,r.get(1)?))).map_err(|e| if matches!(e,rusqlite::Error::QueryReturnedNoRows) { super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION) } else { err() })?;
            if draft.is_none() { return Ok(()); }
            tx.execute("UPDATE zcode_queue_operations SET draft=NULL WHERE request_id=?1", [request_id]).map_err(|_| err())?;
            tx.execute("UPDATE zcode_queue_state SET version=version+1 WHERE session_id=?1", [&session]).map_err(|_| err())?;
            super::super::audit::record_start_conn(&tx, chrono::Utc::now().timestamp_millis(), &actor.device_id, &actor.device_name, &session, "queue_edit_finish", "edit_finish").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?;
            Ok(())
        });
        if result.is_ok() {
            self.expiry_changed.notify_one();
        }
        result
    }

    pub(crate) fn edit_request_key(
        &self,
        actor: &QueueActor,
        request_id: &str,
    ) -> ZResult<TargetKey> {
        use rusqlite::OptionalExtension;
        self.store.with(|conn| {
            let session: Option<String> = conn.query_row(
                "SELECT q.session_id FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.request_id=?1 AND o.device_id=?2 AND o.kind='edit'",
                rusqlite::params![request_id, actor.device_id], |row| row.get(0),
            ).optional().map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))?;
            Ok(TargetKey { session_id: session.ok_or_else(|| super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION))? })
        })
    }
    pub(crate) fn edit(
        &self,
        actor: &QueueActor,
        cmd: &ItemCommand,
        now: i64,
    ) -> ZResult<EditResult> {
        let result = self.store.with(|c| {
            use rusqlite::OptionalExtension;
            let err = || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
            let invalid = || super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION);
            let hidden = || super::super::types::ZcodeError::of(super::super::types::codes::NO_SESSION);
            let version = i64::try_from(cmd.expected_version).map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::INVALID_ACTION))?;
            let tx = c.unchecked_transaction().map_err(|_| err())?;
            check_operation_identity(&tx, &cmd.request_id, Some(&actor.device_id), "edit")?;
            let enqueue_owner: Option<String> = tx.query_row("SELECT device_id FROM zcode_send_queue WHERE request_id=?1",[&cmd.request_id],|r| r.get(0)).optional().map_err(|_| err())?;
            if let Some(owner) = enqueue_owner { return Err(if owner == actor.device_id { invalid() } else { hidden() }); }
            let replay: Option<(String,String,String,i64,Option<String>,i64)> = tx.query_row("SELECT device_id,device_name,item_id,expected_version,draft,expires_at FROM zcode_queue_operations WHERE request_id=?1 AND kind='edit'", [&cmd.request_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional().map_err(|_| err())?;
            if let Some((device,name,item,old_version,draft,expiry)) = replay {
                if device != actor.device_id { return Err(hidden()); }
                if name != actor.device_name || item != cmd.item_id || old_version != version || expiry <= now { return Err(invalid()); }
                let draft = draft.ok_or_else(invalid)?;
                return Ok(EditResult { request_id: cmd.request_id.clone(), item_id: cmd.item_id.clone(), expires_at_ms: expiry, draft: serde_json::from_str(&draft).map_err(|_| err())? });
            }
            type EditQueueRow = (Option<String>, String, String, i64, Option<String>);
            let row: Option<EditQueueRow> = tx.query_row("SELECT draft,session_id,state,item_version,priority_request FROM zcode_send_queue WHERE item_id=?1 AND device_id=?2", rusqlite::params![cmd.item_id,actor.device_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(|_| err())?;
            let (draft,session,state,current,reservation) = row.ok_or_else(hidden)?;
            if state != "queued" || current != version || reservation.is_some() { return Err(invalid()); }
            let draft = draft.ok_or_else(err)?;
            let changed = tx.execute("UPDATE zcode_send_queue SET state='cancelled',item_version=item_version+1,draft=NULL,prepared='' WHERE item_id=?1 AND device_id=?2 AND state='queued' AND item_version=?3 AND priority_request IS NULL", rusqlite::params![cmd.item_id,actor.device_id,version]).map_err(|_| err())?;
            if changed != 1 { return Err(invalid()); }
            tx.execute("UPDATE zcode_queue_state SET version=version+1 WHERE session_id=(SELECT session_id FROM zcode_send_queue WHERE item_id=?1)", [&cmd.item_id]).map_err(|_| err())?;
            tx.execute("INSERT INTO zcode_queue_operations(request_id,device_id,item_id,expected_version,draft,expires_at,device_name) VALUES (?1,?2,?3,?4,?5,?6,?7)", rusqlite::params![cmd.request_id,actor.device_id,cmd.item_id,version,draft,now+86_400_000,actor.device_name]).map_err(|_| err())?;
            let result = EditResult { request_id: cmd.request_id.clone(), item_id: cmd.item_id.clone(), expires_at_ms: now+86_400_000, draft: serde_json::from_str(&draft).map_err(|_| err())? };
            super::super::audit::record_start_conn(&tx, now, &actor.device_id, &actor.device_name, &session, "queue_edit", "edit").map_err(|_| err())?;
            tx.commit().map_err(|_| err())?;
            Ok(result)
        });
        if result.is_ok() {
            self.expiry_changed.notify_one();
        }
        result
    }
    pub(crate) fn view(&self, actor: &QueueActor, key: &TargetKey) -> ZResult<LocalQueueView> {
        self.view_at(actor, key, chrono::Utc::now().timestamp_millis())
    }
    fn view_at(&self, actor: &QueueActor, key: &TargetKey, now: i64) -> ZResult<LocalQueueView> {
        self.store.with(|c| {
            let err = || super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED);
            let mut stmt = c.prepare("SELECT device_id,item_id,item_version,draft,state FROM zcode_send_queue WHERE session_id=?1 AND state IN ('queued','dispatching','unknown','failed') ORDER BY seq").map_err(|_| err())?;
            let rows = stmt.query_map([&key.session_id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).map_err(|_| err())?;
            let mut items = vec![];
            let mut position = 0;
            for row in rows {
                let (device,item_id,version,draft,state) = row.map_err(|_| err())?;
                let state = match state.as_str() { "queued" => { position += 1; QueueItemState::Queued }, "dispatching" => QueueItemState::Dispatching, "unknown" => QueueItemState::Unknown, "failed" => QueueItemState::Failed, _ => return Err(err()) };
                let item_position = if state == QueueItemState::Queued { position } else { 0 };
                if device == actor.device_id {
                    let draft: QueueDraft = serde_json::from_str(&draft).map_err(|_| err())?;
                    items.push(LocalQueueItemView { item_id, item_version: version as u64, state, position: item_position, text_preview: draft.text, has_attachments: !draft.attachments.is_empty() });
                }
            }
            let mut snapshots = c.prepare("SELECT o.request_id,o.item_id,o.expires_at FROM zcode_queue_operations o JOIN zcode_send_queue q ON q.item_id=o.item_id WHERE o.kind='edit' AND o.draft IS NOT NULL AND o.device_id=?1 AND q.session_id=?2 AND o.expires_at>?3 ORDER BY o.expires_at").map_err(|_| err())?;
            let recoverable_edits = snapshots.query_map(rusqlite::params![actor.device_id,key.session_id,now], |r| Ok(EditSnapshotRef { request_id: r.get(0)?, item_id: r.get(1)?, expires_at_ms: r.get(2)? })).map_err(|_| err())?.collect::<Result<Vec<_>,_>>().map_err(|_| err())?;
            use rusqlite::OptionalExtension;
            let state: Option<(i64,i64,Option<String>)> = c.query_row("SELECT version,auto_drain,pause_reason FROM zcode_queue_state WHERE session_id=?1", [&key.session_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|_| super::super::types::ZcodeError::of(super::super::types::codes::STORAGE_FAILED))?;
            let (version,auto_drain,pause_reason) = state.unwrap_or((0,1,None));
            Ok(LocalQueueView { session_id: key.session_id.clone(), version: version as u64, auto_drain: auto_drain != 0, pause_reason, items, recoverable_edits })
        })
    }
}
#[cfg(test)]
#[path = "store_dispatch_target_tests.rs"]
mod dispatch_target_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::pairing::DeviceStore;
    use crate::services::zcode_control::command::PreparedSend;
    use crate::services::zcode_control::types::codes;
    use crate::services::zcode_control::types::TargetKey;

    #[test]
    fn busy_enqueue_is_durable_fifo() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: id.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(id.into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&make("first"), 1).unwrap();
        store.enqueue(&make("second"), 2).unwrap();
        let view = store
            .view(
                &actor,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert_eq!(
            view.items.iter().map(|x| x.position).collect::<Vec<_>>(),
            vec![1, 2]
        );
    }
    #[test]
    fn same_request_payload_is_one_item() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "repeat".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "hello".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("hello".into()).unwrap(),
            edited_from: None,
        };
        let first = store.enqueue(&cmd, 1).unwrap();
        let again = store.enqueue(&cmd, 2).unwrap();
        assert_eq!(first.item_id, again.item_id);
        assert_eq!(
            store
                .view(
                    &actor,
                    &TargetKey {
                        session_id: "session".into()
                    }
                )
                .unwrap()
                .items
                .len(),
            1
        );
    }
    #[test]
    fn edit_response_loss_recovers_same_snapshot() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let draft = QueueDraft {
            text: "sample".into(),
            attachments: vec![QueuedAttachment {
                name: "image".into(),
                path: "/synthetic/image".into(),
                is_image: true,
            }],
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: draft.clone(),
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let first = store.enqueue(&cmd, 1).unwrap();
        let edit = ItemCommand {
            request_id: "edit".into(),
            item_id: first.item_id,
            expected_version: 1,
        };
        let original = store.edit(&actor, &edit, 2).unwrap();
        let replayed = store.edit(&actor, &edit, 3).unwrap();
        assert_eq!(original.draft, draft);
        assert_eq!(replayed.draft, draft);
        let material: (Option<String>, String) = store.store.with(|c| {
            c.query_row(
                "SELECT draft,prepared FROM zcode_send_queue WHERE item_id=?1",
                [&edit.item_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        });
        assert_eq!(material, (None, String::new()));
    }
    #[test]
    fn claim_and_edit_have_one_winner() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let claim = store.claim_next(&key, &target, 2).unwrap();
        let edit = store.edit(
            &actor,
            &ItemCommand {
                request_id: "edit".into(),
                item_id: item.item_id,
                expected_version: 1,
            },
            3,
        );
        assert_eq!(usize::from(claim.is_some()) + usize::from(edit.is_ok()), 1);
        assert!(claim.is_some());
    }
    #[test]
    fn dispatching_on_restart_is_unknown() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let mut second = cmd;
        second.request_id = "enq2".into();
        store.enqueue(&second, 1).unwrap();
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let claim = store.claim_next(&key, &target, 2).unwrap().unwrap();
        let recovered = store.recover(3).unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].dispatch.item_id, item.item_id);
        assert_eq!(recovered[0].dispatch.ctx.action_id, claim.ctx.action_id);
        assert!(store.claim_next(&key, &target, 4).unwrap().is_none());
    }
    #[test]
    fn queued_and_edit_snapshot_survive_file_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.sqlite");
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            let _ = crate::database::schema::init(&conn);
            crate::database::migration::migrate(&conn).unwrap();
            SqlLocalQueueStore::new(DeviceStore::Owned(std::sync::Arc::new(
                std::sync::Mutex::new(conn),
            )))
        };
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let draft = QueueDraft {
            text: "sample".into(),
            attachments: vec![QueuedAttachment {
                name: "image".into(),
                path: "/synthetic/image".into(),
                is_image: true,
            }],
        };
        let command = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: draft.clone(),
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let store = open();
        let first = store.enqueue(&command("one"), 1).unwrap();
        store.enqueue(&command("two"), 2).unwrap();
        let edit = ItemCommand {
            request_id: "edit".into(),
            item_id: first.item_id.clone(),
            expected_version: 1,
        };
        store.edit(&actor, &edit, 3).unwrap();
        drop(store);
        let reopened = open();
        assert_eq!(
            reopened.enqueue(&command("one"), 4).unwrap().item_id,
            first.item_id
        );
        assert_eq!(reopened.edit(&actor, &edit, 4).unwrap().draft, draft);
        assert_eq!(
            reopened
                .view(
                    &actor,
                    &TargetKey {
                        session_id: "session".into()
                    }
                )
                .unwrap()
                .items
                .len(),
            1
        );
    }
    #[test]
    fn foreign_device_cannot_read_edit_or_retract() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let foreign = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let key = TargetKey {
            session_id: "session".into(),
        };
        let op = ItemCommand {
            request_id: "retract".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        assert!(store.view(&foreign, &key).unwrap().items.is_empty());
        assert!(store.edit(&foreign, &op, 2).is_err());
        assert!(store.retract(&foreign, &op).is_err());
        assert!(store.retract(&actor, &op).unwrap().items.is_empty());
    }
    #[test]
    fn replayed_edit_with_changed_version_is_rejected() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let mut edit = ItemCommand {
            request_id: "edit".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        store.edit(&actor, &edit, 2).unwrap();
        edit.expected_version = 2;
        assert!(store.edit(&actor, &edit, 3).is_err());
    }
    #[test]
    fn finished_edit_snapshot_is_removed_and_foreign_cannot_delete_it() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let foreign = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let edit = ItemCommand {
            request_id: "edit".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        store.edit(&actor, &edit, 2).unwrap();
        assert!(store.finish_edit(&foreign, "edit").is_err());
        assert!(store.edit(&actor, &edit, 3).is_ok());
        let key = TargetKey {
            session_id: "session".into(),
        };
        let before = store.view(&actor, &key).unwrap().version;
        store.finish_edit(&actor, "edit").unwrap();
        assert_eq!(store.view(&actor, &key).unwrap().version, before + 1);
        assert!(store.edit(&actor, &edit, 4).is_err());
    }
    #[test]
    fn stop_before_write_replay_does_not_alias_rejected_receipt() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let priority = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        let first = store.begin_priority(&actor, &priority, 2).unwrap();
        assert!(store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .unwrap());
        let receipt = super::super::super::types::ActionReceipt {
            action_id: first.stop_action_id.clone(),
            session_id: "session".into(),
            generation: 1,
            state: super::super::super::types::ActionState::Rejected,
            reason_code: None,
            send_admission: None,
        };
        store
            .finish_priority_safe(&actor, "priority", PriorityEnd::StopRejected(receipt), 4)
            .unwrap();
        assert!(store
            .finish_priority_safe(
                &actor,
                "priority",
                PriorityEnd::StopBeforeWrite {
                    action_id: first.stop_action_id,
                    generation: 1
                },
                5
            )
            .is_err());
    }
    #[test]
    fn claimed_stop_before_write_safely_releases_only_matching_attempt() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let priority = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        let first = store.begin_priority(&actor, &priority, 2).unwrap();
        assert!(store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .unwrap());
        assert!(store
            .finish_priority_safe(
                &actor,
                "priority",
                PriorityEnd::StopBeforeWrite {
                    action_id: "wrong".into(),
                    generation: 1
                },
                4
            )
            .is_err());
        assert!(store
            .finish_priority_safe(
                &actor,
                "priority",
                PriorityEnd::StopBeforeWrite {
                    action_id: first.stop_action_id.clone(),
                    generation: 2
                },
                4
            )
            .is_err());
        store
            .finish_priority_safe(
                &actor,
                "priority",
                PriorityEnd::StopBeforeWrite {
                    action_id: first.stop_action_id.clone(),
                    generation: 1,
                },
                4,
            )
            .unwrap();
        store
            .finish_priority_safe(
                &actor,
                "priority",
                PriorityEnd::StopBeforeWrite {
                    action_id: first.stop_action_id,
                    generation: 1,
                },
                5,
            )
            .unwrap();
        let key = TargetKey {
            session_id: "session".into(),
        };
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.items[0].state, QueueItemState::Queued);
        assert_eq!(
            store.operation(&actor, "priority").unwrap().unwrap().state,
            QueueOperationState::Failed
        );
    }
    #[test]
    fn stop_operation_reads_legacy_null_and_formal_rejection() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let priority = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        let first = store.begin_priority(&actor, &priority, 2).unwrap();
        let legacy = store.operation(&actor, "priority").unwrap().unwrap();
        assert!(legacy.receipt.is_none());
        assert!(legacy.stop_failure.is_none());
        assert!(serde_json::to_value(&legacy)
            .unwrap()
            .get("stopFailure")
            .is_none());
        assert!(store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .unwrap());
        let receipt = super::super::super::types::ActionReceipt {
            action_id: first.stop_action_id,
            session_id: "session".into(),
            generation: 1,
            state: super::super::super::types::ActionState::Rejected,
            reason_code: Some("needs_evidence".into()),
            send_admission: None,
        };
        store
            .finish_priority_safe(
                &actor,
                "priority",
                PriorityEnd::StopRejected(receipt.clone()),
                4,
            )
            .unwrap();
        let operation = store.operation(&actor, "priority").unwrap().unwrap();
        assert_eq!(operation.receipt, Some(receipt));
        assert!(operation.stop_failure.is_none());
        let replay = store
            .begin_priority(&actor, &priority, 5)
            .unwrap()
            .operation;
        assert_eq!(
            serde_json::to_value(&operation).unwrap(),
            serde_json::to_value(replay).unwrap()
        );
        let old_json = serde_json::json!({"requestId":"legacy","state":"failed","receipt":null});
        let decoded: QueueOperationView = serde_json::from_value(old_json).unwrap();
        assert!(decoded.stop_failure.is_none());
    }
    #[test]
    fn priority_has_one_owner_and_stop_is_claimed_once() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let priority = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        let first = store.begin_priority(&actor, &priority, 2).unwrap();
        let replay = store.begin_priority(&actor, &priority, 3).unwrap();
        assert!(first.is_owner);
        assert!(!replay.is_owner);
        assert_eq!(first.stop_action_id, replay.stop_action_id);
        let edit = ItemCommand {
            request_id: "edit".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        assert!(store.edit(&actor, &edit, 4).is_err());
        assert!(store.retract(&actor, &edit).is_err());
        let mut changed_actor = actor.clone();
        changed_actor.device_name = "renamed".into();
        assert!(store
            .mark_stop_claimed(&changed_actor, "priority", 1, "execution")
            .is_err());
        assert!(store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .unwrap());
        assert!(!store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .unwrap());
    }
    #[test]
    fn priority_claim_only_sends_selected_item_once() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: id.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(id.into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&make("one"), 1).unwrap();
        let chosen = store.enqueue(&make("two"), 2).unwrap();
        let priority = PriorityCommand {
            request_id: "priority".into(),
            item_id: chosen.item_id.clone(),
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        let owner = store.begin_priority(&actor, &priority, 3).unwrap();
        let item = ItemCommand {
            request_id: "priority".into(),
            item_id: chosen.item_id.clone(),
            expected_version: 1,
        };
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: Some("identity".into()),
            workspace_key: "identity".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        assert!(store
            .claim_item(&actor, &item, &target, "wrong", 4)
            .is_err());
        let mut changed_actor = actor.clone();
        changed_actor.device_name = "renamed".into();
        assert!(store
            .claim_item(&changed_actor, &item, &target, "priority", 4)
            .is_err());
        let claimed = store
            .claim_item(&actor, &item, &target, "priority", 4)
            .unwrap();
        assert_eq!(claimed.item_id, chosen.item_id);
        let pinned: Option<String> = store.store.with(|c| {
            c.query_row(
                "SELECT workspace_identity FROM zcode_send_queue WHERE item_id=?1",
                [&chosen.item_id],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(pinned.as_deref(), Some("identity"));
        assert_eq!(claimed.ctx.action_id, owner.send_action_id);
        assert!(store
            .claim_item(&actor, &item, &target, "priority", 5)
            .is_err());
        assert_eq!(
            store
                .view(
                    &actor,
                    &TargetKey {
                        session_id: "session".into()
                    }
                )
                .unwrap()
                .items
                .iter()
                .filter(|x| x.state == QueueItemState::Queued)
                .count(),
            1
        );
    }
    #[test]
    fn receipts_and_view_keep_queue_versions_and_global_positions() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let a = QueueActor {
            device_id: "a".into(),
            device_name: "a".into(),
        };
        let b = QueueActor {
            device_id: "b".into(),
            device_name: "b".into(),
        };
        let make = |id: &str, actor: QueueActor| EnqueueCommand {
            request_id: id.into(),
            actor,
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: id.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(id.into()).unwrap(),
            edited_from: None,
        };
        let one = store.enqueue(&make("one", a.clone()), 1).unwrap();
        let two = store.enqueue(&make("two", b.clone()), 2).unwrap();
        assert_eq!(
            (one.item_version, one.queue_version, one.position),
            (1, 1, 1)
        );
        assert_eq!(
            (two.item_version, two.queue_version, two.position),
            (1, 2, 2)
        );
        let view = store
            .view(
                &b,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert_eq!(view.version, 2);
        assert_eq!(view.items[0].position, 2);
        let replay = store.enqueue(&make("one", a), 3).unwrap();
        assert_eq!((replay.queue_version, replay.position), (1, 1));
    }
    #[test]
    fn resume_uses_queue_version_and_preserves_fifo() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&cmd, 1).unwrap();
        let version = store.pause(&key, "manual", "pause").unwrap();
        assert_eq!(version, 2);
        assert_eq!(store.pause(&key, "manual", "pause").unwrap(), version);
        assert!(store.resume(&actor, &key, "bad", version - 1).is_err());
        let view = store.resume(&actor, &key, "resume", version).unwrap();
        assert!(view.auto_drain);
        assert_eq!(view.version, 3);
        assert_eq!(view.items[0].position, 1);
        assert_eq!(
            store
                .resume(&actor, &key, "resume", version)
                .unwrap()
                .version,
            3
        );
    }
    #[test]
    fn zero_write_error_keeps_queued() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&cmd, 1).unwrap();
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let claim = store.claim_next(&key, &target, 2).unwrap().unwrap();
        let receipt = super::super::super::types::ActionReceipt {
            action_id: claim.ctx.action_id.clone(),
            session_id: "session".into(),
            generation: 1,
            state: super::super::super::types::ActionState::SendFailed,
            reason_code: None,
            send_admission: None,
        };
        store.settle_dispatch(&claim, &receipt, 3).unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.items.len(), 1);
        assert!(!view.auto_drain);
        assert!(store.claim_next(&key, &target, 4).unwrap().is_none());
    }
    #[test]
    fn unknown_and_accepted_dispatches_are_not_requeued() {
        use super::super::super::types::{ActionReceipt, ActionState, SendAdmission, SendDelivery};
        for (state, admission, expected, paused) in [
            (ActionState::Unknown, None, "unknown", true),
            (ActionState::Accepted, None, "unknown", true),
            (
                ActionState::Accepted,
                Some(SendAdmission {
                    delivery: SendDelivery::StartNow,
                    input_id: "input".into(),
                }),
                "accepted",
                false,
            ),
            (
                ActionState::Accepted,
                Some(SendAdmission {
                    delivery: SendDelivery::Queue,
                    input_id: "input".into(),
                }),
                "accepted",
                true,
            ),
        ] {
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            let actor = QueueActor {
                device_id: "device".into(),
                device_name: "phone".into(),
            };
            let key = TargetKey {
                session_id: "session".into(),
            };
            let cmd = EnqueueCommand {
                request_id: "enq".into(),
                actor: actor.clone(),
                session_id: "session".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "sample".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("sample".into()).unwrap(),
                edited_from: None,
            };
            store.enqueue(&cmd, 1).unwrap();
            let target = super::super::super::types::BoundTarget {
                session_id: "session".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                workspace_key: "/synthetic".into(),
                generation: 1,
                bridge_generation: None,
                binding_lease: None,
            };
            let claim = store.claim_next(&key, &target, 2).unwrap().unwrap();
            let receipt = ActionReceipt {
                action_id: claim.ctx.action_id.clone(),
                session_id: "session".into(),
                generation: 1,
                state,
                reason_code: None,
                send_admission: admission.clone(),
            };
            store.settle_dispatch(&claim, &receipt, 3).unwrap();
            let row: (String, Option<String>, String, String) = store.store.with(|c| {
                c.query_row(
                    "SELECT state,draft,prepared,receipt FROM zcode_send_queue WHERE item_id=?1",
                    [&claim.item_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .unwrap()
            });
            assert_eq!(row.0, expected);
            assert_eq!(
                serde_json::from_str::<ActionReceipt>(&row.3).unwrap(),
                receipt
            );
            if expected == "accepted" {
                assert!(row.1.is_none());
                assert!(row.2.is_empty());
            } else {
                assert!(row.1.is_some());
            }
            let view = store.view(&actor, &key).unwrap();
            assert_eq!(!view.auto_drain, paused);
            if expected == "unknown" {
                assert_eq!(view.items.len(), 1);
                assert_eq!(view.items[0].state, QueueItemState::Unknown);
            }
        }
    }
    #[test]
    fn stop_claimed_before_restart_becomes_unknown_without_send() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let priority = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        store.begin_priority(&actor, &priority, 2).unwrap();
        store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .unwrap();
        store.recover(3).unwrap();
        assert_eq!(
            store.operation(&actor, "priority").unwrap().unwrap().state,
            QueueOperationState::Unknown
        );
        let replay = store.begin_priority(&actor, &priority, 4).unwrap();
        assert!(!replay.is_owner);
        assert_eq!(replay.operation.state, QueueOperationState::Unknown);
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let cmd = ItemCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        assert!(store
            .claim_item(&actor, &cmd, &target, "priority", 5)
            .is_err());
    }
    #[test]
    fn pending_targets_lists_sessions_with_queued_work() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        for id in ["s1", "s2"] {
            let cmd = EnqueueCommand {
                request_id: id.into(),
                actor: actor.clone(),
                session_id: id.into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "sample".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("sample".into()).unwrap(),
                edited_from: None,
            };
            store.enqueue(&cmd, 1).unwrap();
        }
        assert_eq!(
            store
                .pending_targets()
                .unwrap()
                .iter()
                .map(|x| x.session_id.as_str())
                .collect::<Vec<_>>(),
            vec!["s1", "s2"]
        );
    }
    #[test]
    fn owner_view_contains_preview_and_recoverable_snapshot_only_for_owner() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let foreign = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![QueuedAttachment {
                    name: "image".into(),
                    path: "/synthetic/image".into(),
                    is_image: true,
                }],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&make("one"), 1).unwrap();
        store.enqueue(&make("two"), 2).unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.items[0].item_id, item.item_id);
        assert_eq!(view.items[0].text_preview, "sample");
        assert!(view.items[0].has_attachments);
        store
            .edit(
                &actor,
                &ItemCommand {
                    request_id: "edit".into(),
                    item_id: item.item_id,
                    expected_version: 1,
                },
                3,
            )
            .unwrap();
        assert_eq!(
            store
                .view_at(&actor, &key, 4)
                .unwrap()
                .recoverable_edits
                .len(),
            1
        );
        let other = store.view(&foreign, &key).unwrap();
        assert!(other.items.is_empty());
        assert!(other.recoverable_edits.is_empty());
    }
    #[test]
    fn queue_version_advances_on_edit_and_claim() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let first = store.enqueue(&make("one"), 1).unwrap();
        store.enqueue(&make("two"), 2).unwrap();
        store
            .edit(
                &actor,
                &ItemCommand {
                    request_id: "edit".into(),
                    item_id: first.item_id,
                    expected_version: 1,
                },
                3,
            )
            .unwrap();
        assert_eq!(store.view(&actor, &key).unwrap().version, 3);
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        store.claim_next(&key, &target, 4).unwrap().unwrap();
        assert_eq!(store.view(&actor, &key).unwrap().version, 4);
    }
    #[test]
    fn audit_failure_rolls_back_enqueue_and_version() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        store
            .store
            .with(|c| c.execute("DROP TABLE write_audit", []).unwrap());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor,
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        assert!(store.enqueue(&cmd, 1).is_err());
        let counts = store.store.with(|c| {
            (
                c.query_row("SELECT count(*) FROM zcode_send_queue", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap(),
                c.query_row("SELECT count(*) FROM zcode_queue_state", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap(),
            )
        });
        assert_eq!(counts, (0, 0));
    }
    #[test]
    fn concurrent_claim_and_edit_have_one_winner() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let a_store = store.clone();
        let a_barrier = barrier.clone();
        let dispatch = std::thread::spawn(move || {
            let key = TargetKey {
                session_id: "session".into(),
            };
            let target = super::super::super::types::BoundTarget {
                session_id: "session".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                workspace_key: "/synthetic".into(),
                generation: 1,
                bridge_generation: None,
                binding_lease: None,
            };
            a_barrier.wait();
            a_store.claim_next(&key, &target, 2).unwrap().is_some()
        });
        let b_store = store.clone();
        let b_barrier = barrier.clone();
        let edit = std::thread::spawn(move || {
            let edit = ItemCommand {
                request_id: "edit".into(),
                item_id: item.item_id,
                expected_version: 1,
            };
            b_barrier.wait();
            b_store.edit(&actor, &edit, 2).is_ok()
        });
        barrier.wait();
        assert_eq!(
            usize::from(dispatch.join().unwrap()) + usize::from(edit.join().unwrap()),
            1
        );
    }
    #[test]
    fn reenqueuing_edit_clears_only_owned_snapshot_atomically() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let mut cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let edit = ItemCommand {
            request_id: "edit".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        store.edit(&actor, &edit, 2).unwrap();
        cmd.request_id = "new".into();
        cmd.edited_from = Some("edit".into());
        store.enqueue(&cmd, 3).unwrap();
        assert!(store
            .view(&actor, &key)
            .unwrap()
            .recoverable_edits
            .is_empty());
        assert!(store.edit(&actor, &edit, 4).is_err());
    }
    #[test]
    fn expired_edit_snapshot_is_removed_but_request_id_stays_reserved() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let first = store.enqueue(&make("one"), 1).unwrap();
        let second = store.enqueue(&make("two"), 2).unwrap();
        let mut edit = ItemCommand {
            request_id: "edit".into(),
            item_id: first.item_id,
            expected_version: 1,
        };
        store.edit(&actor, &edit, 3).unwrap();
        let key = TargetKey {
            session_id: "session".into(),
        };
        let before = store.view(&actor, &key).unwrap().version;
        store.recover(86_400_003).unwrap();
        assert_eq!(store.view(&actor, &key).unwrap().version, before + 1);
        assert!(store.edit(&actor, &edit, 86_400_004).is_err());
        edit.item_id = second.item_id;
        assert!(store.edit(&actor, &edit, 86_400_005).is_err());
        assert_eq!(
            store
                .view(
                    &actor,
                    &TargetKey {
                        session_id: "session".into()
                    }
                )
                .unwrap()
                .items
                .len(),
            1
        );
    }
    #[test]
    fn audit_failure_rolls_back_edit_and_snapshot() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        store
            .store
            .with(|c| c.execute("DROP TABLE write_audit", []).unwrap());
        assert!(store
            .edit(
                &actor,
                &ItemCommand {
                    request_id: "edit".into(),
                    item_id: item.item_id,
                    expected_version: 1
                },
                2
            )
            .is_err());
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.version, 1);
        assert_eq!(view.items.len(), 1);
        assert!(view.recoverable_edits.is_empty());
    }
    #[test]
    fn dispatching_item_blocks_claim_of_next_item() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        for id in ["one", "two"] {
            let cmd = EnqueueCommand {
                request_id: id.into(),
                actor: actor.clone(),
                session_id: "session".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: id.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(id.into()).unwrap(),
                edited_from: None,
            };
            store.enqueue(&cmd, 1).unwrap();
        }
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        assert!(store.claim_next(&key, &target, 2).unwrap().is_some());
        assert!(store.claim_next(&key, &target, 3).unwrap().is_none());
    }
    #[test]
    fn one_session_cannot_have_two_priority_owners() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: id.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(id.into()).unwrap(),
            edited_from: None,
        };
        let first = store.enqueue(&make("one"), 1).unwrap();
        let second = store.enqueue(&make("two"), 2).unwrap();
        let priority = |request: &str, item: String| PriorityCommand {
            request_id: request.into(),
            item_id: item,
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        assert!(
            store
                .begin_priority(&actor, &priority("p1", first.item_id), 3)
                .unwrap()
                .is_owner
        );
        assert!(store
            .begin_priority(&actor, &priority("p2", second.item_id), 4)
            .is_err());
    }
    #[test]
    fn audit_failure_rolls_back_priority_reservation_and_pause() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        store
            .store
            .with(|c| c.execute("DROP TABLE write_audit", []).unwrap());
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        assert!(store.begin_priority(&actor, &p, 2).is_err());
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.version, 1);
        assert!(view.auto_drain);
        assert_eq!(view.items.len(), 1);
        assert!(store.operation(&actor, "priority").unwrap().is_none());
    }
    #[test]
    fn manual_stop_claim_audit_failure_rolls_back_claim() {
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        store
            .begin_stop(&actor, &key, "stop", "execution", 1)
            .unwrap();
        db.with(|c| c.execute_batch("DROP TABLE write_audit").unwrap());
        assert!(store.claim_manual_stop(&actor, "stop", 1).is_err());
        db.with(|c| {
            let claimed: i64 = c
                .query_row(
                    "SELECT stop_claimed FROM zcode_queue_operations WHERE request_id='stop'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(claimed, 0);
        });
    }
    #[test]
    fn manual_stop_review_keeps_tombstone_and_requires_new_resume() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        store
            .begin_stop(&actor, &key, "stop", "execution", 1)
            .unwrap();
        store.claim_manual_stop(&actor, "stop", 1).unwrap();
        store
            .finish_manual_stop(&actor, "stop", QueueOperationState::Unknown, None)
            .unwrap();
        let version = store.view(&actor, &key).unwrap().version;
        // 未核对手动停止结果：resume 必须明确拒绝（旧行为是静默成功但零派发）。
        assert_eq!(
            store
                .resume(&actor, &key, "early", version)
                .err()
                .unwrap()
                .code,
            codes::QUEUE_REVIEW_REQUIRED
        );
        let other = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        assert!(store
            .acknowledge_manual_stop_unknown(&other, &key, "stop", "review", 2)
            .is_err());
        store
            .acknowledge_manual_stop_unknown(&actor, &key, "stop", "review", 2)
            .unwrap();
        let paused = store.view(&actor, &key).unwrap();
        assert!(!paused.auto_drain);
        assert_eq!(
            store.operation(&actor, "stop").unwrap().unwrap().state,
            QueueOperationState::Unknown
        );
        store
            .resume(&actor, &key, "resume", paused.version)
            .unwrap();
        store
            .acknowledge_manual_stop_unknown(&actor, &key, "stop", "review", 3)
            .unwrap();
        assert!(store.view(&actor, &key).unwrap().auto_drain);
        assert!(store
            .begin_stop(&actor, &key, "new-stop", "execution", 4)
            .is_ok());
    }
    #[test]
    fn claimed_manual_stop_reopen_repauses_after_early_resume() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.sqlite");
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            let _ = crate::database::schema::init(&conn);
            crate::database::migration::migrate(&conn).unwrap();
            SqlLocalQueueStore::new(DeviceStore::Owned(std::sync::Arc::new(
                std::sync::Mutex::new(conn),
            )))
        };
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let action;
        {
            let store = open();
            let (_, owner, id) = store
                .begin_stop(&actor, &key, "stop", "execution", 1)
                .unwrap();
            assert!(owner);
            action = id;
            store.claim_manual_stop(&actor, "stop", 7).unwrap();
            let version = store.view(&actor, &key).unwrap().version;
            assert!(
                store
                    .resume(&actor, &key, "early-resume", version)
                    .unwrap()
                    .auto_drain
            );
        }
        let store = open();
        store.recover(2).unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(
            store.operation(&actor, "stop").unwrap().unwrap().state,
            QueueOperationState::Unknown
        );
        let (operation, owner, replayed_action) = store
            .begin_stop(&actor, &key, "stop", "execution", 3)
            .unwrap();
        assert!(!owner);
        assert_eq!(replayed_action, action);
        assert_eq!(operation.state, QueueOperationState::Unknown);
        assert!(store
            .begin_stop(&actor, &key, "new-stop", "execution", 3)
            .is_err());
    }
    #[test]
    fn dispatching_recovery_survives_file_close() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.sqlite");
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            let _ = crate::database::schema::init(&conn);
            crate::database::migration::migrate(&conn).unwrap();
            SqlLocalQueueStore::new(DeviceStore::Owned(std::sync::Arc::new(
                std::sync::Mutex::new(conn),
            )))
        };
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor,
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let store = open();
        let item = store.enqueue(&cmd, 1).unwrap();
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: Some(99),
            binding_lease: None,
        };
        let original = store.claim_next(&key, &target, 2).unwrap().unwrap();
        drop(store);
        let reopened = open();
        let recovered = reopened.recover(3).unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].dispatch.item_id, item.item_id);
        assert_eq!(recovered[0].dispatch.ctx.action_id, original.ctx.action_id);
        assert_eq!(recovered[0].dispatch.prepared.wire_text(), "sample");
        assert_eq!(recovered[0].dispatch.target.bridge_generation, Some(99));
        drop(reopened);
        let reopened_again = open();
        let second_recovery = reopened_again.recover(4).unwrap();
        assert_eq!(second_recovery.len(), 1);
        assert_eq!(
            second_recovery[0].dispatch.ctx.action_id,
            original.ctx.action_id
        );
        assert!(reopened_again
            .claim_next(&key, &target, 5)
            .unwrap()
            .is_none());
    }
    #[test]
    fn retract_updates_version_and_rolls_back_on_audit_failure() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: id.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(id.into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&make("one"), 1).unwrap();
        let edit = ItemCommand {
            request_id: "retract".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        assert_eq!(store.retract(&actor, &edit).unwrap().version, 2);
        let item = store.enqueue(&make("two"), 3).unwrap();
        store
            .store
            .with(|c| c.execute("DROP TABLE write_audit", []).unwrap());
        let edit = ItemCommand {
            request_id: "retract2".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        assert!(store.retract(&actor, &edit).is_err());
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.version, 3);
        assert_eq!(view.items.len(), 1);
    }
    #[test]
    fn audit_failure_rolls_back_dispatch_claim() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&cmd, 1).unwrap();
        store
            .store
            .with(|c| c.execute("DROP TABLE write_audit", []).unwrap());
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        assert!(store.claim_next(&key, &target, 2).is_err());
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.version, 1);
        assert_eq!(view.items.len(), 1);
    }
    #[test]
    fn priority_operation_records_dispatch_receipt() {
        use super::super::super::types::{ActionReceipt, ActionState, SendAdmission, SendDelivery};
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        store.begin_priority(&actor, &p, 2).unwrap();
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let item = ItemCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        let claim = store
            .claim_item(&actor, &item, &target, "priority", 3)
            .unwrap();
        let receipt = ActionReceipt {
            action_id: claim.ctx.action_id.clone(),
            session_id: "session".into(),
            generation: 1,
            state: ActionState::Accepted,
            reason_code: None,
            send_admission: Some(SendAdmission {
                delivery: SendDelivery::StartNow,
                input_id: "input".into(),
            }),
        };
        store.settle_dispatch(&claim, &receipt, 4).unwrap();
        let operation = store.operation(&actor, "priority").unwrap().unwrap();
        assert_eq!(operation.state, QueueOperationState::Completed);
        assert_eq!(operation.receipt, Some(receipt));
    }
    #[test]
    fn draft_wire_uses_camel_case() {
        let draft = QueueDraft {
            text: "x".into(),
            attachments: vec![QueuedAttachment {
                name: "a".into(),
                path: "/synthetic".into(),
                is_image: true,
            }],
        };
        let value = serde_json::to_value(draft).unwrap();
        assert_eq!(value["attachments"][0]["isImage"], true);
        assert!(value["attachments"][0].get("is_image").is_none());
    }
    #[test]
    fn recovery_keeps_priority_stop_action_id() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        let priority = store.begin_priority(&actor, &p, 2).unwrap();
        store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .unwrap();
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let item = ItemCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        store
            .claim_item(&actor, &item, &target, "priority", 3)
            .unwrap();
        let recovery = store.recover(4).unwrap();
        assert_eq!(recovery.len(), 1);
        assert_eq!(
            recovery[0].stop_action_id.as_deref(),
            Some(priority.stop_action_id.as_str())
        );
        assert_eq!(
            store.operation(&actor, "priority").unwrap().unwrap().state,
            QueueOperationState::Unknown
        );
    }
    #[test]
    fn audit_failure_rolls_back_priority_claim_and_settle() {
        use super::super::super::types::{ActionReceipt, ActionState};
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let priority = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        store.begin_priority(&actor, &priority, 2).unwrap();
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let item = ItemCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        store.store.with(|c| {
            c.execute("ALTER TABLE write_audit RENAME TO audit_backup", [])
                .unwrap()
        });
        assert!(store
            .claim_item(&actor, &item, &target, "priority", 3)
            .is_err());
        assert_eq!(store.view(&actor, &key).unwrap().items.len(), 1);
        store.store.with(|c| {
            c.execute("ALTER TABLE audit_backup RENAME TO write_audit", [])
                .unwrap()
        });
        let claim = store
            .claim_item(&actor, &item, &target, "priority", 4)
            .unwrap();
        let receipt = ActionReceipt {
            action_id: claim.ctx.action_id.clone(),
            session_id: "session".into(),
            generation: 1,
            state: ActionState::Unknown,
            reason_code: None,
            send_admission: None,
        };
        store
            .store
            .with(|c| c.execute("DROP TABLE write_audit", []).unwrap());
        assert!(store.settle_dispatch(&claim, &receipt, 5).is_err());
        assert_eq!(
            store.operation(&actor, "priority").unwrap().unwrap().state,
            QueueOperationState::InFlight
        );
    }
    #[test]
    fn request_id_is_reserved_across_kinds_and_devices() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let other = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        let mut cmd = EnqueueCommand {
            request_id: "same".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let edit = ItemCommand {
            request_id: "same".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        assert_eq!(
            store.edit(&actor, &edit, 2).err().unwrap().code,
            super::super::super::types::codes::INVALID_ACTION
        );
        cmd.actor = other;
        assert_eq!(
            store.enqueue(&cmd, 3).err().unwrap().code,
            super::super::super::types::codes::NO_SESSION
        );
        cmd.actor = actor;
        cmd.draft.text = "different".into();
        assert!(store.enqueue(&cmd, 4).is_err());
    }
    #[test]
    fn enqueue_persists_creation_time() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor,
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&cmd, 123).unwrap();
        let created = store.store.with(|c| {
            c.query_row(
                "SELECT created_at FROM zcode_send_queue WHERE request_id='enq'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        });
        assert_eq!(created, 123);
    }
    #[test]
    fn stop_claim_is_rolled_back_when_audit_fails() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        store.begin_priority(&actor, &p, 2).unwrap();
        store.store.with(|c| {
            c.execute("ALTER TABLE write_audit RENAME TO audit_backup", [])
                .unwrap()
        });
        assert!(store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .is_err());
        store.store.with(|c| {
            c.execute("ALTER TABLE audit_backup RENAME TO write_audit", [])
                .unwrap()
        });
        assert!(store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .unwrap());
    }
    #[test]
    fn offline_workspace_identity_can_be_pinned_on_matching_path() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor,
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&cmd, 1).unwrap();
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: Some("identity".into()),
            workspace_key: "identity".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        assert!(store.claim_next(&key, &target, 2).unwrap().is_some());
        let pinned: Option<String> = store.store.with(|c| {
            c.query_row(
                "SELECT workspace_identity FROM zcode_send_queue WHERE request_id='enq'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(pinned.as_deref(), Some("identity"));
    }
    #[test]
    fn stop_without_confirmation_cannot_be_claimed() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        store.begin_priority(&actor, &p, 2).unwrap();
        assert!(store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .is_err());
    }
    #[test]
    fn edit_replay_rejects_changed_actor_name() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let mut actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let edit = ItemCommand {
            request_id: "edit".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        store.edit(&actor, &edit, 2).unwrap();
        actor.device_name = "renamed".into();
        assert!(store.edit(&actor, &edit, 3).is_err());
    }
    #[test]
    fn idle_priority_dispatch_recovery_marks_operation_unknown() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        store.begin_priority(&actor, &p, 2).unwrap();
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let item = ItemCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        store
            .claim_item(&actor, &item, &target, "priority", 3)
            .unwrap();
        store.recover(4).unwrap();
        assert_eq!(
            store.operation(&actor, "priority").unwrap().unwrap().state,
            QueueOperationState::Unknown
        );
    }
    #[test]
    fn restart_generation_collision_requires_explicit_review() {
        use super::super::super::types::{
            ActionReceipt, ActionState, BoundTarget, SendAdmission, SendDelivery,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.sqlite");
        let open = || {
            let c = rusqlite::Connection::open(&path).unwrap();
            let _ = crate::database::schema::init(&c);
            crate::database::migration::migrate(&c).unwrap();
            DeviceStore::Owned(std::sync::Arc::new(std::sync::Mutex::new(c)))
        };
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = BoundTarget {
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 0,
            bridge_generation: None,
            binding_lease: None,
        };
        let action_id = {
            let store = SqlLocalQueueStore::new(open());
            for text in ["B", "C"] {
                store
                    .enqueue(
                        &EnqueueCommand {
                            request_id: text.into(),
                            actor: actor.clone(),
                            session_id: key.session_id.clone(),
                            workspace_path: "/synthetic".into(),
                            workspace_identity: None,
                            draft: QueueDraft {
                                text: text.into(),
                                attachments: vec![],
                            },
                            prepared: PreparedSend::from_stored(text.into()).unwrap(),
                            edited_from: None,
                        },
                        1,
                    )
                    .unwrap();
            }
            let b = store.claim_next(&key, &target, 2).unwrap().unwrap();
            store
                .settle_dispatch(
                    &b,
                    &ActionReceipt {
                        action_id: b.ctx.action_id.clone(),
                        session_id: key.session_id.clone(),
                        generation: 0,
                        state: ActionState::Accepted,
                        reason_code: None,
                        send_admission: Some(SendAdmission {
                            delivery: SendDelivery::StartNow,
                            input_id: "input".into(),
                        }),
                    },
                    3,
                )
                .unwrap();
            b.ctx.action_id
        };
        let store = SqlLocalQueueStore::new(open());
        store.recover(4).unwrap();
        assert!(
            !store
                .observe_execution(
                    &key,
                    &ExecutionObservation {
                        input_id: "input".into(),
                        execution_id: None,
                        terminal: true,
                        revision: 100,
                        generation: 0,
                        result_type: Some("success".into()),
                    }
                )
                .unwrap(),
            "numeric generation collision must not release the old barrier"
        );
        assert!(store.claim_next(&key, &target, 5).unwrap().is_none());
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(
            store.unconfirmed_action(&actor, &key).unwrap(),
            Some(action_id.clone())
        );
        // barrier 是会话级：另一台已配对设备也能看到并核对（旧设备离线时的唯一出路）。
        let other = QueueActor {
            device_id: "other".into(),
            device_name: "phone".into(),
        };
        assert_eq!(
            store.unconfirmed_action(&other, &key).unwrap(),
            Some(action_id.clone())
        );
        store
            .acknowledge_unconfirmed(&other, &key, &action_id, "review", 6)
            .unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        store.resume(&actor, &key, "resume", view.version).unwrap();
        assert_eq!(
            store
                .claim_next(&key, &target, 7)
                .unwrap()
                .unwrap()
                .prepared
                .wire_text(),
            "C"
        );
    }
    #[test]
    fn explicitly_reviewed_unconfirmed_never_resends_and_stays_paused() {
        use super::super::super::types::{ActionReceipt, ActionState, SendAdmission, SendDelivery};
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = super::super::super::types::BoundTarget {
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        for id in ["B", "C"] {
            store
                .enqueue(
                    &EnqueueCommand {
                        request_id: id.into(),
                        actor: actor.clone(),
                        session_id: key.session_id.clone(),
                        workspace_path: "/synthetic".into(),
                        workspace_identity: None,
                        draft: QueueDraft {
                            text: id.into(),
                            attachments: vec![],
                        },
                        prepared: PreparedSend::from_stored(id.into()).unwrap(),
                        edited_from: None,
                    },
                    1,
                )
                .unwrap();
        }
        let b = store.claim_next(&key, &target, 2).unwrap().unwrap();
        store
            .settle_dispatch(
                &b,
                &ActionReceipt {
                    action_id: b.ctx.action_id.clone(),
                    session_id: key.session_id.clone(),
                    generation: 1,
                    state: ActionState::Accepted,
                    reason_code: None,
                    send_admission: Some(SendAdmission {
                        delivery: SendDelivery::StartNow,
                        input_id: "input".into(),
                    }),
                },
                3,
            )
            .unwrap();
        // 只有显式的人工核对标记（重启恢复）才允许 acknowledge_unconfirmed；
        // 普通运行中的 accepted 不得被“确认”掉（否则会在回合未结束时放行下一条）。
        store.mark_restart_unconfirmed(4).unwrap();
        assert!(store
            .acknowledge_unconfirmed(
                &actor,
                &TargetKey {
                    session_id: "other".into()
                },
                &b.ctx.action_id,
                "review-wrong",
                4
            )
            .is_err());
        let renamed = QueueActor {
            device_id: "device".into(),
            device_name: "renamed phone".into(),
        };
        store
            .acknowledge_unconfirmed(&renamed, &key, &b.ctx.action_id, "review", 4)
            .unwrap();
        let paused = store.view(&actor, &key).unwrap();
        assert!(!paused.auto_drain);
        assert!(store.claim_next(&key, &target, 5).unwrap().is_none());
        store
            .resume(&actor, &key, "resume", paused.version)
            .unwrap();
        store
            .acknowledge_unconfirmed(&renamed, &key, &b.ctx.action_id, "review", 6)
            .unwrap();
        assert!(store.view(&actor, &key).unwrap().auto_drain);
        let c = store.claim_next(&key, &target, 7).unwrap().unwrap();
        assert_ne!(b.item_id, c.item_id);
    }
    #[test]
    fn unexpected_official_queue_admission_never_resends() {
        use super::super::super::types::{ActionReceipt, ActionState, SendAdmission, SendDelivery};
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        for request in ["B", "C"] {
            store
                .enqueue(
                    &EnqueueCommand {
                        request_id: request.into(),
                        actor: actor.clone(),
                        session_id: key.session_id.clone(),
                        workspace_path: "/synthetic".into(),
                        workspace_identity: None,
                        draft: QueueDraft {
                            text: request.into(),
                            attachments: vec![],
                        },
                        prepared: PreparedSend::from_stored(request.into()).unwrap(),
                        edited_from: None,
                    },
                    1,
                )
                .unwrap();
        }
        let b = store.claim_next(&key, &target, 2).unwrap().unwrap();
        store
            .settle_dispatch(
                &b,
                &ActionReceipt {
                    action_id: b.ctx.action_id.clone(),
                    session_id: key.session_id.clone(),
                    generation: 1,
                    state: ActionState::Accepted,
                    reason_code: None,
                    send_admission: Some(SendAdmission {
                        delivery: SendDelivery::Queue,
                        input_id: "B-input".into(),
                    }),
                },
                3,
            )
            .unwrap();
        assert!(store.claim_next(&key, &target, 4).unwrap().is_none());
        let paused = store.view(&actor, &key).unwrap();
        assert!(!paused.auto_drain);
        store
            .resume(&actor, &key, "resume", paused.version)
            .unwrap();
        let c = store
            .claim_next(&key, &target, 5)
            .unwrap()
            .expect("explicit resume permits later queue item");
        assert_ne!(c.item_id, b.item_id);
    }
    #[test]
    fn accepted_before_execution_start_keeps_barrier() {
        use super::super::super::types::{ActionReceipt, ActionState, SendAdmission, SendDelivery};
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        for request in ["B", "C"] {
            store
                .enqueue(
                    &EnqueueCommand {
                        request_id: request.into(),
                        actor: QueueActor {
                            device_id: "device".into(),
                            device_name: "phone".into(),
                        },
                        session_id: "session".into(),
                        workspace_path: "/synthetic".into(),
                        workspace_identity: None,
                        draft: QueueDraft {
                            text: request.into(),
                            attachments: vec![],
                        },
                        prepared: PreparedSend::from_stored(request.into()).unwrap(),
                        edited_from: None,
                    },
                    1,
                )
                .unwrap();
        }
        let claim = store.claim_next(&key, &target, 2).unwrap().unwrap();
        let receipt = ActionReceipt {
            action_id: claim.ctx.action_id.clone(),
            session_id: "session".into(),
            generation: 1,
            state: ActionState::Accepted,
            reason_code: None,
            send_admission: Some(SendAdmission {
                delivery: SendDelivery::StartNow,
                input_id: "input".into(),
            }),
        };
        store.settle_dispatch(&claim, &receipt, 3).unwrap();
        assert!(
            store.claim_next(&key, &target, 4).unwrap().is_none(),
            "ACK alone must not release the next item"
        );
        let wrong = ExecutionObservation {
            input_id: "other".into(),
            execution_id: Some("E-other".into()),
            terminal: true,
            revision: 3,
            generation: 1,
            result_type: Some("success".into()),
        };
        assert!(!store.observe_execution(&key, &wrong).unwrap());
        assert!(store.claim_next(&key, &target, 5).unwrap().is_none());
        let started = ExecutionObservation {
            input_id: "input".into(),
            execution_id: Some("E".into()),
            terminal: false,
            revision: 4,
            generation: 1,
            result_type: None,
        };
        assert!(!store.observe_execution(&key, &started).unwrap());
        let wrong_generation = ExecutionObservation {
            terminal: true,
            result_type: Some("success".into()),
            revision: 5,
            generation: 2,
            ..started.clone()
        };
        assert!(!store.observe_execution(&key, &wrong_generation).unwrap());
        let wrong_execution = ExecutionObservation {
            execution_id: Some("E-other".into()),
            terminal: true,
            result_type: Some("success".into()),
            revision: 5,
            ..started.clone()
        };
        assert!(!store.observe_execution(&key, &wrong_execution).unwrap());
        assert!(store.claim_next(&key, &target, 5).unwrap().is_none());
        let done = ExecutionObservation {
            terminal: true,
            result_type: Some("success".into()),
            revision: 6,
            ..started
        };
        assert!(store.observe_execution(&key, &done).unwrap());
        assert!(store.claim_next(&key, &target, 7).unwrap().is_some());
    }
    #[test]
    fn recovered_dispatch_can_settle_original_receipt_without_resend() {
        use super::super::super::types::{ActionReceipt, ActionState, SendAdmission, SendDelivery};
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&cmd, 1).unwrap();
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        store.claim_next(&key, &target, 2).unwrap().unwrap();
        let recovery = store.recover(3).unwrap();
        let claim = &recovery[0].dispatch;
        let receipt = ActionReceipt {
            action_id: claim.ctx.action_id.clone(),
            session_id: "session".into(),
            generation: 1,
            state: ActionState::Accepted,
            reason_code: None,
            send_admission: Some(SendAdmission {
                delivery: SendDelivery::StartNow,
                input_id: "input".into(),
            }),
        };
        store.settle_dispatch(claim, &receipt, 4).unwrap();
        let version_before = store.view(&actor, &key).unwrap().version;
        store.settle_dispatch(claim, &receipt, 5).unwrap();
        assert_eq!(store.view(&actor, &key).unwrap().version, version_before);
        let state: String = store.store.with(|c| {
            c.query_row(
                "SELECT state FROM zcode_send_queue WHERE item_id=?1",
                [&claim.item_id],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(state, "accepted");
        assert!(store.claim_next(&key, &target, 5).unwrap().is_none());
    }
    #[test]
    fn resume_audit_failure_preserves_pause_and_version() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let version = store.pause(&key, "manual", "pause").unwrap();
        store
            .store
            .with(|c| c.execute("DROP TABLE write_audit", []).unwrap());
        assert!(store.resume(&actor, &key, "resume", version).is_err());
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.version, version);
    }
    #[test]
    fn item_and_priority_commands_deserialize_camel_case() {
        let item: ItemCommand =
            serde_json::from_str(r#"{"requestId":"r","itemId":"i","expectedVersion":1}"#).unwrap();
        assert_eq!(item.item_id, "i");
        let priority: PriorityCommand = serde_json::from_str(r#"{"requestId":"r","itemId":"i","expectedVersion":1,"confirmStop":false,"expectedExecutionId":null,"heldQueue":null}"#).unwrap();
        assert!(!priority.confirm_stop);
    }
    #[test]
    fn pause_audit_failure_rolls_back_state() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        store
            .store
            .with(|c| c.execute("DROP TABLE write_audit", []).unwrap());
        assert!(store.pause(&key, "manual", "pause").is_err());
        let view = store.view(&actor, &key).unwrap();
        assert!(view.auto_drain);
        assert_eq!(view.version, 0);
    }
    #[test]
    fn rejected_dispatch_becomes_failed_and_pauses() {
        use super::super::super::types::{ActionReceipt, ActionState};
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&cmd, 1).unwrap();
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let claim = store.claim_next(&key, &target, 2).unwrap().unwrap();
        let receipt = ActionReceipt {
            action_id: claim.ctx.action_id.clone(),
            session_id: "session".into(),
            generation: 1,
            state: ActionState::Rejected,
            reason_code: Some("synthetic".into()),
            send_admission: None,
        };
        store.settle_dispatch(&claim, &receipt, 3).unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.items[0].state, QueueItemState::Failed);
    }
    #[test]
    fn retract_replay_rejects_changed_actor_name() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let mut actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let op = ItemCommand {
            request_id: "retract".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        store.retract(&actor, &op).unwrap();
        actor.device_name = "renamed".into();
        assert!(store.retract(&actor, &op).is_err());
    }
    #[test]
    fn migration_adds_queue_tables_without_changing_existing_actions() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let _ = crate::database::schema::init(&conn);
        conn.execute_batch("DROP TABLE zcode_queue_operations; DROP TABLE zcode_send_queue; DROP TABLE zcode_queue_state;").unwrap();
        conn.execute("INSERT INTO zcode_actions(action_id,device_id,device_name,session_id,generation,kind,payload_hash,state,summary,created_at,updated_at) VALUES ('a','d','n','s',1,'send','hash','unknown','send',1,1)", []).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        let actions: i64 = conn
            .query_row(
                "SELECT count(*) FROM zcode_actions WHERE action_id='a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let queue: i64 = conn
            .query_row("SELECT count(*) FROM zcode_send_queue", [], |r| r.get(0))
            .unwrap();
        assert_eq!((actions, queue), (1, 0));
        crate::database::migration::migrate(&conn).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM zcode_actions", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn migration_adds_input_hash_without_erasing_legacy_queue() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let _ = crate::database::schema::init(&conn);
        conn.execute_batch("ALTER TABLE zcode_send_queue DROP COLUMN request_input_hash;")
            .unwrap();
        conn.execute("INSERT INTO zcode_send_queue(request_id,item_id,payload_hash,device_id,session_id,device_name,workspace_path,prepared,receipt_queue_version,receipt_position) VALUES ('old','item','hash','device','session','name','/synthetic','synthetic',1,1)", []).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        let row: (String, Option<String>) = conn
            .query_row(
                "SELECT item_id,request_input_hash FROM zcode_send_queue WHERE request_id='old'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, ("item".into(), None));
    }
    #[test]
    fn separate_connections_claim_and_edit_have_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.sqlite");
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.busy_timeout(std::time::Duration::from_secs(3))
                .unwrap();
            let _ = crate::database::schema::init(&conn);
            crate::database::migration::migrate(&conn).unwrap();
            SqlLocalQueueStore::new(DeviceStore::Owned(std::sync::Arc::new(
                std::sync::Mutex::new(conn),
            )))
        };
        let a = open();
        let b = open();
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = a.enqueue(&cmd, 1).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let gate = barrier.clone();
        let claim = std::thread::spawn(move || {
            let key = TargetKey {
                session_id: "session".into(),
            };
            let target = super::super::super::types::BoundTarget {
                session_id: "session".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                workspace_key: "/synthetic".into(),
                generation: 1,
                bridge_generation: None,
                binding_lease: None,
            };
            gate.wait();
            matches!(a.claim_next(&key, &target, 2), Ok(Some(_)))
        });
        let gate = barrier.clone();
        let edit = std::thread::spawn(move || {
            let item = ItemCommand {
                request_id: "edit".into(),
                item_id: item.item_id,
                expected_version: 1,
            };
            gate.wait();
            b.edit(&actor, &item, 2).is_ok()
        });
        barrier.wait();
        assert_eq!(
            usize::from(claim.join().unwrap()) + usize::from(edit.join().unwrap()),
            1
        );
    }
    #[test]
    fn resume_cannot_steal_priority_reserved_item() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        store.begin_priority(&actor, &p, 2).unwrap();
        let version = store.view(&actor, &key).unwrap().version;
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let _ = store.resume(&actor, &key, "resume", version);
        assert!(store.claim_next(&key, &target, 3).unwrap().is_none());
    }
    #[test]
    fn priority_failed_before_stop_releases_item_and_replay_has_no_owner() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let priority = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        store.begin_priority(&actor, &priority, 2).unwrap();
        store
            .finish_priority_safe(&actor, "priority", PriorityEnd::BeforeStop, 3)
            .unwrap();
        assert_eq!(
            store.operation(&actor, "priority").unwrap().unwrap().state,
            QueueOperationState::Failed
        );
        assert!(!store.begin_priority(&actor, &priority, 4).unwrap().is_owner);
        let edit = ItemCommand {
            request_id: "edit".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        assert!(store.edit(&actor, &edit, 5).is_ok());
    }
    #[test]
    fn recovery_closes_unstarted_and_allows_reviewed_unknown_to_continue() {
        for claimed in [false, true] {
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            let actor = QueueActor {
                device_id: "device".into(),
                device_name: "phone".into(),
            };
            let key = TargetKey {
                session_id: "session".into(),
            };
            let make = |id: &str| EnqueueCommand {
                request_id: id.into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: id.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(id.into()).unwrap(),
                edited_from: None,
            };
            store.enqueue(&make("first"), 1).unwrap();
            let chosen = store.enqueue(&make("chosen"), 2).unwrap();
            let p = PriorityCommand {
                request_id: "priority".into(),
                item_id: chosen.item_id.clone(),
                expected_version: 1,
                confirm_stop: true,
                expected_execution_id: Some("execution".into()),
                held_queue: None,
            };
            let owner = store.begin_priority(&actor, &p, 3).unwrap();
            if claimed {
                store
                    .mark_stop_claimed(&actor, "priority", 1, "execution")
                    .unwrap();
            }
            store.recover(4).unwrap();
            let op = store.operation(&actor, "priority").unwrap().unwrap();
            assert_eq!(
                op.state,
                if claimed {
                    QueueOperationState::Unknown
                } else {
                    QueueOperationState::Failed
                }
            );
            if claimed {
                let candidates = store.pending_priority_recovery().unwrap();
                assert_eq!(candidates.len(), 1);
                assert_eq!(candidates[0].stop_action_id, owner.stop_action_id);
                store
                    .acknowledge_priority_unknown(&actor, "priority", 5)
                    .unwrap();
                assert!(!store
                    .mark_stop_claimed(&actor, "priority", 1, "execution")
                    .unwrap());
            }
            assert!(!store.begin_priority(&actor, &p, 6).unwrap().is_owner);
            let version = store.view(&actor, &key).unwrap().version;
            store.resume(&actor, &key, "resume", version).unwrap();
            let target = super::super::super::types::BoundTarget {
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                workspace_key: "/synthetic".into(),
                generation: 1,
                bridge_generation: None,
                binding_lease: None,
            };
            assert_eq!(
                store
                    .claim_next(&key, &target, 7)
                    .unwrap()
                    .unwrap()
                    .prepared
                    .wire_text(),
                "first"
            );
            if claimed {
                assert!(store
                    .view(&actor, &key)
                    .unwrap()
                    .items
                    .iter()
                    .any(|x| x.item_id == chosen.item_id && x.state == QueueItemState::Queued));
            }
        }
    }
    #[test]
    fn priority_timeout_after_stop_allows_explicit_review_and_edit() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        store.begin_priority(&actor, &p, 2).unwrap();
        store
            .mark_stop_claimed(&actor, "priority", 1, "execution")
            .unwrap();
        assert!(store
            .finish_priority_safe(&actor, "priority", PriorityEnd::BeforeStop, 3)
            .is_err());
        store.mark_priority_unknown(&actor, "priority", 3).unwrap();
        store
            .acknowledge_priority_unknown(&actor, "priority", 4)
            .unwrap();
        store
            .acknowledge_priority_unknown(&actor, "priority", 4)
            .unwrap();
        let key = TargetKey {
            session_id: "session".into(),
        };
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.items[0].state, QueueItemState::Queued);
        assert_eq!(
            store.operation(&actor, "priority").unwrap().unwrap().state,
            QueueOperationState::Unknown
        );
        let edit = ItemCommand {
            request_id: "edit".into(),
            item_id: item.item_id,
            expected_version: 2,
        };
        assert_eq!(store.edit(&actor, &edit, 5).unwrap().draft.text, "sample");
        assert!(!store.begin_priority(&actor, &p, 6).unwrap().is_owner);
    }
    #[test]
    fn cleanup_expired_edits_does_not_touch_dispatching() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: id.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(id.into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&make("one"), 1).unwrap();
        store.enqueue(&make("two"), 2).unwrap();
        store
            .edit(
                &actor,
                &ItemCommand {
                    request_id: "edit".into(),
                    item_id: item.item_id,
                    expected_version: 1,
                },
                3,
            )
            .unwrap();
        let target = super::super::super::types::BoundTarget {
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let claim = store.claim_next(&key, &target, 4).unwrap().unwrap();
        let before = store.view(&actor, &key).unwrap().version;
        assert_eq!(store.cleanup_expired_edits(86_400_003).unwrap(), 1);
        let (state, snapshot): (String, Option<String>) = store.store.with(|c| {
            (
                c.query_row(
                    "SELECT state FROM zcode_send_queue WHERE item_id=?1",
                    [&claim.item_id],
                    |r| r.get(0),
                )
                .unwrap(),
                c.query_row(
                    "SELECT draft FROM zcode_queue_operations WHERE request_id='edit'",
                    [],
                    |r| r.get(0),
                )
                .unwrap(),
            )
        });
        assert_eq!(state, "dispatching");
        assert!(snapshot.is_none());
        assert_eq!(store.view(&actor, &key).unwrap().version, before + 1);
    }
    #[test]
    fn edit_snapshot_get_uses_request_id_and_owner_session() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let foreign = QueueActor {
            device_id: "foreign".into(),
            device_name: "other".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let draft = QueueDraft {
            text: "sample".into(),
            attachments: vec![QueuedAttachment {
                name: "a".into(),
                path: "/synthetic/a".into(),
                is_image: true,
            }],
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: draft.clone(),
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        store
            .edit(
                &actor,
                &ItemCommand {
                    request_id: "edit".into(),
                    item_id: item.item_id,
                    expected_version: 1,
                },
                2,
            )
            .unwrap();
        assert_eq!(
            store
                .edit_snapshot(&actor, &key, "edit", 3)
                .unwrap()
                .unwrap()
                .draft,
            draft
        );
        assert!(store
            .edit_snapshot(&foreign, &key, "edit", 3)
            .unwrap()
            .is_none());
        assert!(store
            .edit_snapshot(
                &actor,
                &TargetKey {
                    session_id: "other".into()
                },
                "edit",
                3
            )
            .unwrap()
            .is_none());
        assert!(store
            .edit_snapshot(&actor, &key, "edit", 86_400_002)
            .unwrap()
            .is_none());
    }
    #[test]
    fn view_omits_expired_snapshot_without_restart() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        store
            .edit(
                &actor,
                &ItemCommand {
                    request_id: "edit".into(),
                    item_id: item.item_id,
                    expected_version: 1,
                },
                2,
            )
            .unwrap();
        assert_eq!(
            store
                .view_at(&actor, &key, 3)
                .unwrap()
                .recoverable_edits
                .len(),
            1
        );
        assert!(store
            .view_at(&actor, &key, 86_400_002)
            .unwrap()
            .recoverable_edits
            .is_empty());
    }
    #[test]
    fn edit_errors_distinguish_conflict_owner_and_storage_failure() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let foreign = QueueActor {
            device_id: "foreign".into(),
            device_name: "other".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let mut edit = ItemCommand {
            request_id: "edit".into(),
            item_id: item.item_id,
            expected_version: 2,
        };
        assert_eq!(
            store.edit(&actor, &edit, 2).err().unwrap().code,
            codes::INVALID_ACTION
        );
        assert_eq!(
            store.edit(&foreign, &edit, 2).err().unwrap().code,
            codes::NO_SESSION
        );
        let mut real = ItemCommand {
            request_id: "real".into(),
            item_id: edit.item_id.clone(),
            expected_version: 1,
        };
        store.edit(&actor, &real, 2).unwrap();
        assert_eq!(
            store.edit(&foreign, &real, 3).err().unwrap().code,
            codes::NO_SESSION
        );
        real.expected_version = 2;
        assert_eq!(
            store.edit(&actor, &real, 3).err().unwrap().code,
            codes::INVALID_ACTION
        );
        edit.item_id = "missing".into();
        assert_eq!(
            store.edit(&actor, &edit, 2).err().unwrap().code,
            codes::NO_SESSION
        );
        store
            .store
            .with(|c| c.execute("DROP TABLE zcode_queue_operations", []).unwrap());
        assert_eq!(
            store.edit(&actor, &edit, 2).err().unwrap().code,
            codes::STORAGE_FAILED
        );
    }
    #[test]
    fn queue_commands_return_frozen_conflict_and_owner_codes() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let foreign = QueueActor {
            device_id: "foreign".into(),
            device_name: "other".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let op = ItemCommand {
            request_id: "retract".into(),
            item_id: item.item_id.clone(),
            expected_version: 2,
        };
        assert_eq!(
            store.retract(&actor, &op).err().unwrap().code,
            codes::INVALID_ACTION
        );
        assert_eq!(
            store.retract(&foreign, &op).err().unwrap().code,
            codes::NO_SESSION
        );
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 2,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        assert_eq!(
            store.begin_priority(&actor, &p, 2).err().unwrap().code,
            codes::INVALID_ACTION
        );
        assert_eq!(
            store.begin_priority(&foreign, &p, 2).err().unwrap().code,
            codes::NO_SESSION
        );
        assert_eq!(
            store.resume(&actor, &key, "resume", 0).err().unwrap().code,
            codes::INVALID_ACTION
        );
    }
    #[test]
    fn reviewed_stop_can_resume_but_dispatched_unknown_cannot_reset() {
        for dispatched in [false, true] {
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            let actor = QueueActor {
                device_id: "device".into(),
                device_name: "phone".into(),
            };
            let key = TargetKey {
                session_id: "session".into(),
            };
            let cmd = EnqueueCommand {
                request_id: "enq".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "sample".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("sample".into()).unwrap(),
                edited_from: None,
            };
            let item = store.enqueue(&cmd, 1).unwrap();
            let p = PriorityCommand {
                request_id: "priority".into(),
                item_id: item.item_id.clone(),
                expected_version: 1,
                confirm_stop: true,
                expected_execution_id: Some("execution".into()),
                held_queue: None,
            };
            store.begin_priority(&actor, &p, 2).unwrap();
            store
                .mark_stop_claimed(&actor, "priority", 1, "execution")
                .unwrap();
            let target = super::super::super::types::BoundTarget {
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                workspace_key: "/synthetic".into(),
                generation: 1,
                bridge_generation: None,
                binding_lease: None,
            };
            if dispatched {
                store
                    .claim_item(
                        &actor,
                        &ItemCommand {
                            request_id: "priority".into(),
                            item_id: item.item_id.clone(),
                            expected_version: 1,
                        },
                        &target,
                        "priority",
                        3,
                    )
                    .unwrap();
            }
            store.recover(4).unwrap();
            if dispatched {
                assert!(store
                    .acknowledge_priority_unknown(&actor, "priority", 5)
                    .is_err());
                assert_eq!(
                    store.view(&actor, &key).unwrap().items[0].state,
                    QueueItemState::Unknown
                );
            } else {
                store
                    .acknowledge_priority_unknown(&actor, "priority", 5)
                    .unwrap();
                assert!(!store.view(&actor, &key).unwrap().auto_drain);
                assert!(store.claim_next(&key, &target, 6).unwrap().is_none());
                let version = store.view(&actor, &key).unwrap().version;
                store.resume(&actor, &key, "resume", version).unwrap();
                assert_eq!(
                    store.claim_next(&key, &target, 7).unwrap().unwrap().item_id,
                    item.item_id
                );
                assert_eq!(
                    store.operation(&actor, "priority").unwrap().unwrap().state,
                    QueueOperationState::Unknown
                );
            }
        }
    }
    #[test]
    fn rejected_stop_must_match_claimed_generation_to_release() {
        use super::super::super::types::{ActionReceipt, ActionState};
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "sample".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("sample".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        let claim = store.begin_priority(&actor, &p, 2).unwrap();
        store
            .mark_stop_claimed(&actor, "priority", 7, "execution")
            .unwrap();
        let mut receipt = ActionReceipt {
            action_id: claim.stop_action_id,
            session_id: "session".into(),
            generation: 8,
            state: ActionState::Rejected,
            reason_code: None,
            send_admission: None,
        };
        assert!(store
            .finish_priority_safe(
                &actor,
                "priority",
                PriorityEnd::StopRejected(receipt.clone()),
                3
            )
            .is_err());
        receipt.generation = 7;
        store
            .finish_priority_safe(&actor, "priority", PriorityEnd::StopRejected(receipt), 4)
            .unwrap();
        assert_eq!(
            store.operation(&actor, "priority").unwrap().unwrap().state,
            QueueOperationState::Failed
        );
        assert!(store
            .edit(
                &actor,
                &ItemCommand {
                    request_id: "edit".into(),
                    item_id: item.item_id,
                    expected_version: 1
                },
                5
            )
            .is_ok());
    }
    #[test]
    fn database_failures_are_storage_failed_on_read_and_enqueue() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        store
            .store
            .with(|c| c.execute("DROP TABLE zcode_send_queue", []).unwrap());
        assert_eq!(
            store.view(&actor, &key).err().unwrap().code,
            codes::STORAGE_FAILED
        );
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor,
            session_id: key.session_id,
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "x".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("x".into()).unwrap(),
            edited_from: None,
        };
        assert_eq!(
            store.enqueue(&cmd, 1).err().unwrap().code,
            codes::STORAGE_FAILED
        );
    }
    #[test]
    fn priority_lifecycle_preserves_error_kinds() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let foreign = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "x".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("x".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("execution".into()),
            held_queue: None,
        };
        store.begin_priority(&actor, &p, 2).unwrap();
        assert_eq!(
            store
                .mark_stop_claimed(&foreign, "priority", 1, "execution")
                .err()
                .unwrap()
                .code,
            codes::NO_SESSION
        );
        assert_eq!(
            store
                .mark_stop_claimed(&actor, "priority", 1, "different")
                .err()
                .unwrap()
                .code,
            codes::INVALID_ACTION
        );
        store
            .store
            .with(|c| c.execute("DROP TABLE write_audit", []).unwrap());
        assert_eq!(
            store
                .mark_stop_claimed(&actor, "priority", 1, "execution")
                .err()
                .unwrap()
                .code,
            codes::STORAGE_FAILED
        );
    }
    #[test]
    fn priority_finish_and_claim_distinguish_conflict_and_hidden_owner() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let foreign = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "x".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("x".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        store.begin_priority(&actor, &p, 2).unwrap();
        assert_eq!(
            store
                .finish_priority_safe(&foreign, "priority", PriorityEnd::BeforeStop, 3)
                .err()
                .unwrap()
                .code,
            codes::NO_SESSION
        );
        let target = super::super::super::types::BoundTarget {
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let op = ItemCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
        };
        assert_eq!(
            store
                .claim_item(&foreign, &op, &target, "priority", 3)
                .err()
                .unwrap()
                .code,
            codes::NO_SESSION
        );
        assert_eq!(
            store
                .claim_item(&actor, &op, &target, "wrong", 3)
                .err()
                .unwrap()
                .code,
            codes::INVALID_ACTION
        );
    }
    #[test]
    fn maintenance_and_lookup_preserve_storage_failure() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "n".into(),
        };
        store
            .store
            .with(|c| c.execute("DROP TABLE zcode_queue_operations", []).unwrap());
        assert_eq!(
            store.cleanup_expired_edits(1).err().unwrap().code,
            codes::STORAGE_FAILED
        );
        assert_eq!(
            store.operation(&actor, "r").err().unwrap().code,
            codes::STORAGE_FAILED
        );
        assert_eq!(store.recover(1).err().unwrap().code, codes::STORAGE_FAILED);
    }
    #[test]
    fn review_unknown_rejects_foreign_and_bad_state_with_specific_codes() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let foreign = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "x".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("x".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("exec".into()),
            held_queue: None,
        };
        store.begin_priority(&actor, &p, 2).unwrap();
        assert_eq!(
            store
                .acknowledge_priority_unknown(&foreign, "priority", 3)
                .err()
                .unwrap()
                .code,
            codes::NO_SESSION
        );
        assert_eq!(
            store
                .acknowledge_priority_unknown(&actor, "priority", 3)
                .err()
                .unwrap()
                .code,
            codes::INVALID_ACTION
        );
    }
    #[test]
    fn safely_closed_priority_cannot_claim_stop_later() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "x".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("x".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let p = PriorityCommand {
            request_id: "priority".into(),
            item_id: item.item_id,
            expected_version: 1,
            confirm_stop: true,
            expected_execution_id: Some("exec".into()),
            held_queue: None,
        };
        store.begin_priority(&actor, &p, 2).unwrap();
        store
            .finish_priority_safe(&actor, "priority", PriorityEnd::BeforeStop, 3)
            .unwrap();
        assert!(store
            .mark_stop_claimed(&actor, "priority", 1, "exec")
            .is_err());
    }
    #[test]
    fn cross_kind_request_conflict_is_invalid_action() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "n".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "same".into(),
            actor: actor.clone(),
            session_id: "s".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "x".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("x".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        let op = ItemCommand {
            request_id: "same".into(),
            item_id: item.item_id.clone(),
            expected_version: 1,
        };
        assert_eq!(
            store.retract(&actor, &op).err().unwrap().code,
            codes::INVALID_ACTION
        );
        let p = PriorityCommand {
            request_id: "same".into(),
            item_id: item.item_id,
            expected_version: 1,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        assert_eq!(
            store.begin_priority(&actor, &p, 2).err().unwrap().code,
            codes::INVALID_ACTION
        );
    }
    #[test]
    fn enqueue_request_id_owned_by_edit_is_invalid_action() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "n".into(),
        };
        let mut cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "s".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "x".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("x".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        store
            .edit(
                &actor,
                &ItemCommand {
                    request_id: "edit".into(),
                    item_id: item.item_id,
                    expected_version: 1,
                },
                2,
            )
            .unwrap();
        cmd.request_id = "edit".into();
        assert_eq!(
            store.enqueue(&cmd, 3).err().unwrap().code,
            codes::INVALID_ACTION
        );
    }
    #[test]
    fn reenqueuing_missing_or_expired_edit_reports_owner_or_conflict() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "n".into(),
        };
        let foreign = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        let mut cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: "s".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "x".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("x".into()).unwrap(),
            edited_from: None,
        };
        let item = store.enqueue(&cmd, 1).unwrap();
        store
            .edit(
                &actor,
                &ItemCommand {
                    request_id: "edit".into(),
                    item_id: item.item_id,
                    expected_version: 1,
                },
                2,
            )
            .unwrap();
        cmd.request_id = "new".into();
        cmd.edited_from = Some("edit".into());
        cmd.actor = foreign;
        assert_eq!(
            store.enqueue(&cmd, 3).err().unwrap().code,
            codes::NO_SESSION
        );
        cmd.actor = actor;
        assert_eq!(
            store.enqueue(&cmd, 86_400_002).err().unwrap().code,
            codes::INVALID_ACTION
        );
    }
    #[test]
    fn pause_and_resume_request_conflicts_do_not_become_storage_errors() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "n".into(),
        };
        let key = TargetKey {
            session_id: "s".into(),
        };
        let cmd = EnqueueCommand {
            request_id: "enq".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "x".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("x".into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&cmd, 1).unwrap();
        assert_eq!(
            store.pause(&key, "manual", "enq").err().unwrap().code,
            codes::INVALID_ACTION
        );
        assert_eq!(
            store.resume(&actor, &key, "enq", 1).err().unwrap().code,
            codes::INVALID_ACTION
        );
        let version = store.pause(&key, "manual", "pause").unwrap();
        store.resume(&actor, &key, "resume", version).unwrap();
        let foreign = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        assert_eq!(
            store
                .resume(&foreign, &key, "resume", version)
                .err()
                .unwrap()
                .code,
            codes::NO_SESSION
        );
    }
    #[test]
    fn next_expiry_tracks_earliest_live_snapshot() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "n".into(),
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: "s".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: id.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(id.into()).unwrap(),
            edited_from: None,
        };
        for (id, t) in [("one", 1), ("two", 10)] {
            let item = store.enqueue(&make(id), t).unwrap();
            store
                .edit(
                    &actor,
                    &ItemCommand {
                        request_id: format!("edit-{id}"),
                        item_id: item.item_id,
                        expected_version: 1,
                    },
                    t,
                )
                .unwrap();
        }
        assert_eq!(store.next_edit_expiry().unwrap(), Some(86_400_001));
        store.cleanup_expired_edits(86_400_001).unwrap();
        assert_eq!(store.next_edit_expiry().unwrap(), Some(86_400_010));
        store.cleanup_expired_edits(86_400_010).unwrap();
        assert_eq!(store.next_edit_expiry().unwrap(), None);
    }
    #[test]
    fn resume_before_unconfirmed_review_is_rejected_without_send() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = super::super::super::types::BoundTarget {
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: id.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(id.into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&make("A"), 1).unwrap();
        store.enqueue(&make("B"), 2).unwrap();
        // 重启前 A 已被宿主受理（startNow），但没有终态；B 仍在本地排队。
        let claim = store.claim_next(&key, &target, 3).unwrap().unwrap();
        store
            .settle_dispatch(
                &claim,
                &super::super::super::types::ActionReceipt {
                    action_id: claim.ctx.action_id.clone(),
                    session_id: key.session_id.clone(),
                    generation: 1,
                    state: super::super::super::types::ActionState::Accepted,
                    reason_code: None,
                    send_admission: Some(super::super::super::types::SendAdmission {
                        delivery: super::super::super::types::SendDelivery::StartNow,
                        input_id: "A-input".into(),
                    }),
                },
                4,
            )
            .unwrap();
        store.recover(5).unwrap();
        let before = store.view(&actor, &key).unwrap();
        assert!(!before.auto_drain);
        assert_eq!(before.pause_reason.as_deref(), Some("unconfirmed"));

        let error = store
            .resume(&actor, &key, "resume-before-review", before.version)
            .err()
            .unwrap();
        assert_eq!(error.code, codes::QUEUE_REVIEW_REQUIRED);
        let after = store.view(&actor, &key).unwrap();
        assert_eq!(after.version, before.version);
        assert!(!after.auto_drain);
        assert_eq!(after.pause_reason.as_deref(), Some("unconfirmed"));
        // 零发送：barrier 未核对前 claim_next 不得派发任何条目。
        assert!(store.claim_next(&key, &target, 6).unwrap().is_none());
    }

    #[test]
    fn another_paired_device_can_review_session_barrier() {
        // 真实故障：旧设备留下 accepted/restart-unconfirmed，当前设备重新配对后
        // 队列是会话级暂停，但核对查询按 device_id 过滤 -> 当前设备看不到按钮，
        // resume 又因屏障拒绝，形成无法自愈的死锁。核对必须按会话可见。
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let old = QueueActor {
            device_id: "old-phone".into(),
            device_name: "old".into(),
        };
        let current = QueueActor {
            device_id: "current-phone".into(),
            device_name: "current".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = super::super::super::types::BoundTarget {
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let enqueue = EnqueueCommand {
            request_id: "A".into(),
            actor: old.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "A".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("A".into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&enqueue, 1).unwrap();
        let claim = store.claim_next(&key, &target, 2).unwrap().unwrap();
        store
            .settle_dispatch(
                &claim,
                &super::super::super::types::ActionReceipt {
                    action_id: claim.ctx.action_id.clone(),
                    session_id: key.session_id.clone(),
                    generation: 1,
                    state: super::super::super::types::ActionState::Accepted,
                    reason_code: None,
                    send_admission: Some(super::super::super::types::SendAdmission {
                        delivery: super::super::super::types::SendDelivery::StartNow,
                        input_id: "A-input".into(),
                    }),
                },
                3,
            )
            .unwrap();
        store.recover(4).unwrap();
        let before = store.view(&current, &key).unwrap();
        assert!(!before.auto_drain);
        assert_eq!(before.pause_reason.as_deref(), Some("unconfirmed"));

        // 当前设备（不是条目 owner）必须能看到并核对这条屏障。
        assert_eq!(
            store.unconfirmed_action(&current, &key).unwrap().as_deref(),
            Some(claim.ctx.action_id.as_str())
        );
        store
            .acknowledge_unconfirmed(&current, &key, &claim.ctx.action_id, "review-current", 5)
            .unwrap();
        let resumed = store
            .resume(
                &current,
                &key,
                "resume-current",
                store.view(&current, &key).unwrap().version,
            )
            .unwrap();
        assert!(resumed.auto_drain);
        // 核对 + resume 不重发旧 A；队列没有其它条目，flush 不应产生发送。
        assert!(store.claim_next(&key, &target, 5).unwrap().is_none());
    }

    #[test]
    fn live_accepted_without_review_flag_is_not_a_review_barrier() {
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = super::super::super::types::BoundTarget {
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let make = |id: &str| EnqueueCommand {
            request_id: id.into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: id.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(id.into()).unwrap(),
            edited_from: None,
        };
        store.enqueue(&make("A"), 1).unwrap();
        store.enqueue(&make("B"), 2).unwrap();
        // 正常发送：accepted/startNow、无终态，但**没有**重启/目标核对标记。
        let claim = store.claim_next(&key, &target, 3).unwrap().unwrap();
        store
            .settle_dispatch(
                &claim,
                &super::super::super::types::ActionReceipt {
                    action_id: claim.ctx.action_id.clone(),
                    session_id: key.session_id.clone(),
                    generation: 1,
                    state: super::super::super::types::ActionState::Accepted,
                    reason_code: None,
                    send_admission: Some(super::super::super::types::SendAdmission {
                        delivery: super::super::super::types::SendDelivery::StartNow,
                        input_id: "A-input".into(),
                    }),
                },
                4,
            )
            .unwrap();
        // 运行中的 accepted 不是人工核对项：恢复卡不出现，也不允许被 ack 掉。
        assert_eq!(store.unconfirmed_action(&actor, &key).unwrap(), None);
        assert!(store
            .acknowledge_unconfirmed(&actor, &key, &claim.ctx.action_id, "live-review", 5)
            .is_err());
        // 用户暂停后再继续：resume 不应被误判为“未核对 barrier”。
        store.pause(&key, "manual", "pause").unwrap();
        let paused = store.view(&actor, &key).unwrap();
        let resumed = store
            .resume(&actor, &key, "resume-live", paused.version)
            .unwrap();
        assert!(resumed.auto_drain);
        // 但派发仍由 has_delivery_barrier 管：该发送未收终态前不派发 B。
        assert!(store.claim_next(&key, &target, 6).unwrap().is_none());
    }

    #[test]
    fn resume_before_review_does_not_arm_auto_drain() {
        for restart in [false, true] {
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            let actor = QueueActor {
                device_id: "device".into(),
                device_name: "phone".into(),
            };
            let key = TargetKey {
                session_id: "session".into(),
            };
            let make = |id: &str| EnqueueCommand {
                request_id: id.into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: id.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(id.into()).unwrap(),
                edited_from: None,
            };
            store.enqueue(&make("first"), 1).unwrap();
            let chosen = store.enqueue(&make("chosen"), 2).unwrap();
            let p = PriorityCommand {
                request_id: "priority".into(),
                item_id: chosen.item_id,
                expected_version: 1,
                confirm_stop: true,
                expected_execution_id: Some("exec".into()),
                held_queue: None,
            };
            store.begin_priority(&actor, &p, 3).unwrap();
            store
                .mark_stop_claimed(&actor, "priority", 1, "exec")
                .unwrap();
            if restart {
                store.recover(4).unwrap();
            } else {
                store.mark_priority_unknown(&actor, "priority", 4).unwrap();
            }
            let version = store.view(&actor, &key).unwrap().version;
            assert_eq!(
                store
                    .resume(&actor, &key, "early", version)
                    .err()
                    .unwrap()
                    .code,
                codes::QUEUE_REVIEW_REQUIRED
            );
            let target = super::super::super::types::BoundTarget {
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                workspace_key: "/synthetic".into(),
                generation: 1,
                bridge_generation: None,
                binding_lease: None,
            };
            assert!(store.claim_next(&key, &target, 5).unwrap().is_none());
            store
                .acknowledge_priority_unknown(&actor, "priority", 6)
                .unwrap();
            let view = store.view(&actor, &key).unwrap();
            assert!(!view.auto_drain);
            assert!(store.claim_next(&key, &target, 7).unwrap().is_none());
            store.resume(&actor, &key, "later", view.version).unwrap();
            store
                .acknowledge_priority_unknown(&actor, "priority", 8)
                .unwrap();
            assert!(store.view(&actor, &key).unwrap().auto_drain);
            assert_eq!(
                store
                    .claim_next(&key, &target, 9)
                    .unwrap()
                    .unwrap()
                    .prepared
                    .wire_text(),
                "first"
            );
        }
    }
    #[test]
    fn early_resume_cannot_arm_safe_failure_or_unstarted_recovery() {
        for restart in [false, true] {
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            let actor = QueueActor {
                device_id: "device".into(),
                device_name: "phone".into(),
            };
            let key = TargetKey {
                session_id: "session".into(),
            };
            let cmd = EnqueueCommand {
                request_id: "enq".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "x".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("x".into()).unwrap(),
                edited_from: None,
            };
            let item = store.enqueue(&cmd, 1).unwrap();
            let p = PriorityCommand {
                request_id: "priority".into(),
                item_id: item.item_id,
                expected_version: 1,
                confirm_stop: false,
                expected_execution_id: None,
                held_queue: None,
            };
            store.begin_priority(&actor, &p, 2).unwrap();
            let v = store.view(&actor, &key).unwrap().version;
            store.resume(&actor, &key, "early", v).unwrap();
            if restart {
                store.recover(3).unwrap();
            } else {
                store
                    .finish_priority_safe(&actor, "priority", PriorityEnd::BeforeStop, 3)
                    .unwrap();
            }
            assert!(!store.view(&actor, &key).unwrap().auto_drain);
        }
    }
    #[test]
    fn operation_request_id_cross_kind_matrix_preserves_error_codes() {
        use super::super::super::types::codes;
        for old in ["edit", "retract", "priority", "pause", "resume"] {
            for new in ["edit", "retract", "priority", "pause", "resume"] {
                if old == new {
                    continue;
                }
                for foreign in [false, true] {
                    let store = SqlLocalQueueStore::new(DeviceStore::memory());
                    let owner = QueueActor {
                        device_id: "owner".into(),
                        device_name: "phone".into(),
                    };
                    let other = QueueActor {
                        device_id: "other".into(),
                        device_name: "other".into(),
                    };
                    let actor = if foreign { &other } else { &owner };
                    let key = TargetKey {
                        session_id: "session".into(),
                    };
                    let make = |id: &str, actor: &QueueActor| EnqueueCommand {
                        request_id: id.into(),
                        actor: actor.clone(),
                        session_id: key.session_id.clone(),
                        workspace_path: "/synthetic".into(),
                        workspace_identity: None,
                        draft: QueueDraft {
                            text: id.into(),
                            attachments: vec![],
                        },
                        prepared: PreparedSend::from_stored(id.into()).unwrap(),
                        edited_from: None,
                    };
                    let first = store.enqueue(&make("one", &owner), 1).unwrap();
                    let next = store.enqueue(&make("two", actor), 2).unwrap();
                    let op = ItemCommand {
                        request_id: "same".into(),
                        item_id: first.item_id.clone(),
                        expected_version: 1,
                    };
                    match old {
                        "edit" => {
                            store.edit(&owner, &op, 3).unwrap();
                        }
                        "retract" => {
                            store.retract(&owner, &op).unwrap();
                        }
                        "priority" => {
                            store
                                .begin_priority(
                                    &owner,
                                    &PriorityCommand {
                                        request_id: "same".into(),
                                        item_id: first.item_id,
                                        expected_version: 1,
                                        confirm_stop: false,
                                        expected_execution_id: None,
                                        held_queue: None,
                                    },
                                    3,
                                )
                                .unwrap();
                        }
                        "pause" => {
                            store.pause(&key, "manual", "same").unwrap();
                        }
                        _ => {
                            let v = store.pause(&key, "manual", "other-pause").unwrap();
                            store.resume(&owner, &key, "same", v).unwrap();
                        }
                    }
                    let op = ItemCommand {
                        request_id: "same".into(),
                        item_id: next.item_id.clone(),
                        expected_version: 1,
                    };
                    let code = match new {
                        "edit" => store.edit(actor, &op, 4).err().unwrap().code,
                        "retract" => store.retract(actor, &op).err().unwrap().code,
                        "priority" => {
                            store
                                .begin_priority(
                                    actor,
                                    &PriorityCommand {
                                        request_id: "same".into(),
                                        item_id: next.item_id,
                                        expected_version: 1,
                                        confirm_stop: false,
                                        expected_execution_id: None,
                                        held_queue: None,
                                    },
                                    4,
                                )
                                .err()
                                .unwrap()
                                .code
                        }
                        "pause" => store.pause(&key, "different", "same").err().unwrap().code,
                        _ => store.resume(actor, &key, "same", 0).err().unwrap().code,
                    };
                    let expected = if foreign && new != "pause" && old != "pause" {
                        codes::NO_SESSION
                    } else {
                        codes::INVALID_ACTION
                    };
                    assert_eq!(code, expected, "old={old}, new={new}, foreign={foreign}");
                }
            }
        }
    }
    #[test]
    fn edit_snapshot_tombstones_keep_conflict_and_owner_codes() {
        use super::super::super::types::codes;
        for finish in ["finish", "expiry", "enqueue"] {
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            let actor = QueueActor {
                device_id: "d".into(),
                device_name: "n".into(),
            };
            let foreign = QueueActor {
                device_id: "other".into(),
                device_name: "other".into(),
            };
            let mut cmd = EnqueueCommand {
                request_id: "enq".into(),
                actor: actor.clone(),
                session_id: "s".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "x".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("x".into()).unwrap(),
                edited_from: None,
            };
            let item = store.enqueue(&cmd, 1).unwrap();
            let op = ItemCommand {
                request_id: "edit".into(),
                item_id: item.item_id,
                expected_version: 1,
            };
            store.edit(&actor, &op, 2).unwrap();
            match finish {
                "finish" => store.finish_edit(&actor, "edit").unwrap(),
                "expiry" => {
                    store.cleanup_expired_edits(86_400_002).unwrap();
                }
                _ => {
                    cmd.request_id = "new".into();
                    cmd.edited_from = Some("edit".into());
                    store.enqueue(&cmd, 3).unwrap();
                }
            }
            assert_eq!(
                store.edit(&actor, &op, 4).err().unwrap().code,
                codes::INVALID_ACTION
            );
            assert_eq!(
                store.edit(&foreign, &op, 4).err().unwrap().code,
                codes::NO_SESSION
            );
        }
    }
    #[test]
    fn oversized_versions_are_invalid_not_storage_failure() {
        use super::super::super::types::codes;
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "n".into(),
        };
        let key = TargetKey {
            session_id: "s".into(),
        };
        let op = ItemCommand {
            request_id: "id".into(),
            item_id: "item".into(),
            expected_version: u64::MAX,
        };
        assert_eq!(
            store.edit(&actor, &op, 1).err().unwrap().code,
            codes::INVALID_ACTION
        );
        assert_eq!(
            store.retract(&actor, &op).err().unwrap().code,
            codes::INVALID_ACTION
        );
        assert_eq!(
            store
                .begin_priority(
                    &actor,
                    &PriorityCommand {
                        request_id: "id".into(),
                        item_id: "item".into(),
                        expected_version: u64::MAX,
                        confirm_stop: false,
                        expected_execution_id: None,
                        held_queue: None
                    },
                    1
                )
                .err()
                .unwrap()
                .code,
            codes::INVALID_ACTION
        );
        assert_eq!(
            store
                .resume(&actor, &key, "id", u64::MAX)
                .err()
                .unwrap()
                .code,
            codes::INVALID_ACTION
        );
    }

    // ==== z03 / D24：队首原前序证据、原身份与水位 ====

    fn z03_observation(
        input_id: &str,
        generation: u64,
        revision: u64,
        terminal: bool,
        result_type: Option<&str>,
    ) -> ExecutionObservation {
        ExecutionObservation {
            input_id: input_id.into(),
            execution_id: Some(format!("{input_id}-execution")),
            terminal,
            revision,
            generation,
            result_type: result_type.map(str::to_owned),
        }
    }

    fn z03_command(actor: &QueueActor, session: &str, text: &str) -> EnqueueCommand {
        EnqueueCommand {
            request_id: format!("z03-{text}-{session}"),
            actor: actor.clone(),
            session_id: session.into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: text.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(text.into()).unwrap(),
            edited_from: None,
        }
    }

    fn z03_target(session: &str) -> super::super::super::types::BoundTarget {
        super::super::super::types::BoundTarget {
            session_id: session.into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 7,
            bridge_generation: Some(3),
            binding_lease: Some("z03-lease".into()),
        }
    }

    /// `(previous_turn_active, previous_turn_terminal, auto_drain, pause_reason)`。
    fn z03_previous_turn(
        store: &SqlLocalQueueStore,
        session: &str,
    ) -> (Option<String>, Option<String>, i64, Option<String>) {
        store.store.with(|conn| {
            conn.query_row(
                "SELECT previous_turn_active,previous_turn_terminal,auto_drain,pause_reason FROM zcode_queue_state WHERE session_id=?1",
                [session],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
        })
    }

    /// **z03 / Blocker 1**：领取必须重核队首自己的原证据，不得把「待定」提升为
    /// 「已证无前序」，也不得用会话级其它事实替换它。
    #[test]
    fn z03_claim_gates_on_head_predecessor_evidence_and_keeps_it() {
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "z03-gate".into(),
        };
        let target = z03_target(&key.session_id);
        for (name, marker) in [
            ("legacy-null", None),
            ("legacy-deferred", Some("deferred")),
            ("legacy-idle", Some("idle_observed")),
            ("unattributed", Some("unknown:unattributed_active")),
            ("no-snapshot", Some("unknown:no_trusted_snapshot")),
            ("actual-no-terminal", Some("actual:A-input")),
        ] {
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            store
                .enqueue_with_predecessor(
                    &z03_command(&actor, &key.session_id, "B"),
                    1,
                    &PredecessorEvidence::None,
                )
                .unwrap();
            // 只验证「领取」这道闸：把自动排水强行打开，排除上游暂停的干扰。
            store.with_test_conn(|conn| {
                conn.execute(
                    "UPDATE zcode_send_queue SET predecessor_evidence=?1",
                    rusqlite::params![marker],
                )
                .unwrap();
                conn.execute(
                    "UPDATE zcode_queue_state SET auto_drain=1,pause_reason=NULL",
                    [],
                )
                .unwrap();
            });
            assert!(
                store.claim_next(&key, &target, 2).unwrap().is_none(),
                "{name}: 未释放的前序不得领取"
            );
            let (stored, auto): (Option<String>, i64) = store.with_test_conn(|conn| {
                let stored = conn
                    .query_row(
                        "SELECT predecessor_evidence FROM zcode_send_queue",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                let auto = conn
                    .query_row("SELECT auto_drain FROM zcode_queue_state", [], |r| r.get(0))
                    .unwrap();
                (stored, auto)
            });
            assert_eq!(stored.as_deref(), marker, "{name}: 领取不得改写队首证据");
            assert_eq!(auto, 0, "{name}: 无证领取必须留下如实暂停");
        }

        // 正例①：已证无前序 → 领取成功且证据原样保留（不再改写为另一种）。
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        store
            .enqueue_with_predecessor(
                &z03_command(&actor, &key.session_id, "B"),
                1,
                &PredecessorEvidence::None,
            )
            .unwrap();
        assert!(store.claim_next(&key, &target, 2).unwrap().is_some());
        let stored: Option<String> = store.with_test_conn(|conn| {
            conn.query_row(
                "SELECT predecessor_evidence FROM zcode_send_queue",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(stored.as_deref(), Some("none"), "领取不是改写证据的时机");

        // 正例②：同一原回合的自然成功（同 input + 同 generation）→ 领取成功。
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        store
            .enqueue_with_predecessor(
                &z03_command(&actor, &key.session_id, "B"),
                1,
                &PredecessorEvidence::Actual(z03_observation("A-input", 1, 1, false, None)),
            )
            .unwrap();
        store
            .observe_previous_turn(
                &key,
                &z03_observation("A-input", 1, 2, true, Some("success")),
            )
            .unwrap();
        assert!(store.claim_next(&key, &target, 3).unwrap().is_some());

        // 负例：换代后同 inputId 的成功不是原回合 → 零领取。
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        store
            .enqueue_with_predecessor(
                &z03_command(&actor, &key.session_id, "B"),
                1,
                &PredecessorEvidence::Actual(z03_observation("A-input", 1, 1, false, None)),
            )
            .unwrap();
        store
            .observe_previous_turn(
                &key,
                &z03_observation("A-input", 2, 2, true, Some("success")),
            )
            .unwrap();
        store.with_test_conn(|conn| {
            conn.execute(
                "UPDATE zcode_queue_state SET auto_drain=1,pause_reason=NULL",
                [],
            )
            .unwrap();
        });
        assert!(
            store.claim_next(&key, &target, 3).unwrap().is_none(),
            "换代后同 inputId 的终态不得释放旧前序"
        );

        // 正例③：用户显式核对标记 → 领取成功。
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        store
            .enqueue_with_predecessor(
                &z03_command(&actor, &key.session_id, "B"),
                1,
                &PredecessorEvidence::Unknown {
                    reason: "unattributed_active".into(),
                },
            )
            .unwrap();
        store.with_test_conn(|conn| {
            conn.execute(
                "UPDATE zcode_send_queue SET predecessor_evidence='reviewed_unknown'",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE zcode_queue_state SET auto_drain=1,pause_reason=NULL",
                [],
            )
            .unwrap();
        });
        assert!(store.claim_next(&key, &target, 3).unwrap().is_some());
    }

    /// **z03 / Blocker 2**：后来回合的 running/success 不得顶掉绑定的原前序，
    /// 也不得给纯 unknown 造一个「前序」；只有同一原回合的自然成功才释放。
    #[test]
    fn z03_later_turn_never_becomes_bound_predecessor() {
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "z03-identity".into(),
        };
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        store
            .enqueue_with_predecessor(
                &z03_command(&actor, &key.session_id, "B"),
                1,
                &PredecessorEvidence::Actual(z03_observation("A-input", 1, 1, false, None)),
            )
            .unwrap();
        // X 在 A 之后开始运行：不得顶掉 A 的身份/水位。
        store
            .observe_previous_turn(&key, &z03_observation("X-input", 1, 2, false, None))
            .unwrap();
        let (active, terminal, auto, _) = z03_previous_turn(&store, &key.session_id);
        assert!(
            active.as_deref().is_some_and(|raw| raw.contains("A-input")),
            "后来 running 不得替换已绑定前序：{active:?}"
        );
        assert!(terminal.is_none());
        assert_eq!(auto, 0);

        // X 自然成功：不是原回合 → 不得解除暂停。
        store
            .observe_previous_turn(
                &key,
                &z03_observation("X-input", 1, 3, true, Some("success")),
            )
            .unwrap();
        let (_, terminal, auto, _) = z03_previous_turn(&store, &key.session_id);
        assert!(terminal
            .as_deref()
            .is_some_and(|raw| raw.contains("X-input")));
        assert_eq!(auto, 0, "另一个回合的成功不得解除暂停");

        // 真正的 A 自然成功：唯一释放，且只派队首一条。
        store
            .observe_previous_turn(
                &key,
                &z03_observation("A-input", 1, 4, true, Some("success")),
            )
            .unwrap();
        let (active, terminal, auto, pause) = z03_previous_turn(&store, &key.session_id);
        assert!(active.is_none());
        assert!(terminal
            .as_deref()
            .is_some_and(|raw| raw.contains("\"inputId\":\"A-input\"")));
        assert_eq!(auto, 1);
        assert!(pause.is_none());
        assert!(store
            .claim_next(&key, &z03_target(&key.session_id), 5)
            .unwrap()
            .is_some());

        // 纯 unknown：后来 X 的 running 不得被记成前序，X success 也不得释放。
        let key = TargetKey {
            session_id: "z03-identity-unknown".into(),
        };
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        store
            .enqueue_with_predecessor(
                &z03_command(&actor, &key.session_id, "B"),
                1,
                &PredecessorEvidence::Unknown {
                    reason: "unattributed_active".into(),
                },
            )
            .unwrap();
        store
            .observe_previous_turn(&key, &z03_observation("X-input", 1, 2, false, None))
            .unwrap();
        let (active, _, auto, _) = z03_previous_turn(&store, &key.session_id);
        assert!(
            active.is_none(),
            "纯 unknown 不得凭空得到 active：{active:?}"
        );
        assert_eq!(auto, 0);
        store
            .observe_previous_turn(
                &key,
                &z03_observation("X-input", 1, 3, true, Some("success")),
            )
            .unwrap();
        let (_, _, auto, pause) = z03_previous_turn(&store, &key.session_id);
        assert_eq!(auto, 0, "无关成功不得释放纯 unknown");
        assert_eq!(pause.as_deref(), Some("previous_turn_unknown"));
    }

    /// **z03 / Blocker 2**：换代后的 idle 不得把合成 unknown 写成新代际，
    /// 同代 idle 的合成终态必须沿用原前序自己的代际。
    #[test]
    fn z03_idle_settlement_never_invents_a_new_generation_terminal() {
        let actor = QueueActor {
            device_id: "device".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "z03-settle".into(),
        };
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        store
            .enqueue_with_predecessor(
                &z03_command(&actor, &key.session_id, "B"),
                1,
                &PredecessorEvidence::Actual(z03_observation("A-input", 3, 10, false, None)),
            )
            .unwrap();
        assert!(
            !store
                .settle_previous_turn_missing(&key, 4, 11, true)
                .unwrap(),
            "换代 idle 不得写入新代际合成终态"
        );
        let (active, terminal, auto, pause) = z03_previous_turn(&store, &key.session_id);
        assert!(active.as_deref().is_some_and(|raw| raw.contains("A-input")));
        assert!(terminal.is_none());
        assert_eq!(auto, 0);
        assert_eq!(pause.as_deref(), Some("previous_turn_running"));

        // 同代 idle 才结算；合成终态沿用原代际 3。
        assert!(store
            .settle_previous_turn_missing(&key, 3, 11, true)
            .unwrap());
        let (active, terminal, auto, pause) = z03_previous_turn(&store, &key.session_id);
        assert!(active.is_none());
        let terminal: ExecutionObservation =
            serde_json::from_str(&terminal.expect("合成终态必须落库")).unwrap();
        assert_eq!(terminal.generation, 3);
        assert_eq!(terminal.input_id, "A-input");
        assert!(terminal.terminal);
        assert_eq!(terminal.result_type, None);
        assert_eq!(auto, 0);
        assert_eq!(pause.as_deref(), Some("previous_turn_unknown"));
    }
}
