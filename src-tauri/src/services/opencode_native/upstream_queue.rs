//! D24：逐窗保留 FIFO 和控制，按上游会话串行消费空闲。只加入既有 SQLite 事务，
//! 不持有第二把锁、不发网络请求。所有判断只能收紧原窗写权。
use super::*;
use crate::database::dao::opencode_outbox as queue;
use rusqlite::{params, Connection, OptionalExtension};

fn key(snapshot: &DispatchSnapshot) -> Result<String, NativeError> {
    let peer = snapshot
        .source_client
        .verified_peer()
        .ok_or_else(binding_stale)?;
    let project = snapshot
        .native_project_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(binding_stale)?;
    let location = snapshot
        .native_directory
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(binding_stale)?;
    upstream_key(&snapshot.target, peer.creation, project, location)
}
pub(in crate::services::opencode_native) fn upstream_key(
    target: &NativeTarget,
    creation: u64,
    project: &str,
    location: &str,
) -> Result<String, NativeError> {
    if project.is_empty() || location.is_empty() {
        return Err(binding_stale());
    }
    let bytes =
        serde_json::to_vec(&(target, creation, project, location)).map_err(|_| binding_stale())?;
    Ok(format!(
        "uq1-{}",
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    ))
}

pub(super) fn freeze(
    tx: &Connection,
    snapshot: &DispatchSnapshot,
    id: &str,
) -> Result<(), NativeError> {
    let changed = tx
        .execute(
            "UPDATE opencode_outbox SET upstream_v1=?2,
             turn_terminal_evidence=CASE WHEN EXISTS(
               SELECT 1 FROM opencode_native_actions a WHERE a.session_id=opencode_outbox.session_id
                 AND a.stop_target_v1=?2||':'||opencode_outbox.previous_turn_id
             ) THEN 'stop_requested' ELSE turn_terminal_evidence END
         WHERE action_id=?1 AND upstream_v1 IS NULL AND dispatch_seq_v1 IS NULL",
            params![id, key(snapshot)?],
        )
        .map_err(claim_store_error)?;
    if changed != 1 {
        return Err(binding_stale());
    }
    Ok(())
}

// 同一桌面回合可能被多个窗口同时等待。第一条派发前保存所有匹配项的证据，
// 否则旧用户段被新消息覆盖后，其余窗口再也不能核实入队时的回合。
pub(super) fn observe(
    conn: &Connection,
    snapshot: &DispatchSnapshot,
    turn: &SessionTurnObservation,
) -> Result<(), NativeError> {
    let SessionTurnObservation::Idle {
        busy: Some(busy), ..
    } = turn
    else {
        return Ok(());
    };
    let prev = format!("busy:{busy}");
    let Some(end) =
        previous_turn_terminal_from_records(&snapshot.records, snapshot.complete, &prev, turn)
    else {
        return Ok(());
    };
    conn.execute("UPDATE opencode_outbox SET turn_terminal_evidence=?3
      WHERE upstream_v1=?1 AND previous_turn_id=?2 AND started_turn_id IS NULL
        AND dispatch_seq_v1 IS NULL AND turn_terminal_evidence='active'
        AND trim(frozen_contract_sha256)=?5 AND ?5<>''
        AND EXISTS(SELECT 1 FROM opencode_native_actions a WHERE a.action_id=opencode_outbox.action_id AND a.state='queued' AND a.window_scope_revision=?4)",
        params![key(snapshot)?,prev,end,snapshot.window_scope_revision,snapshot.contract_sha256.trim()]).map_err(store_error)?;
    Ok(())
}

fn earlier_head(
    tx: &Connection,
    snapshot: &DispatchSnapshot,
    upstream: &str,
    id: &str,
    hot_members: Option<&std::collections::HashSet<String>>,
) -> rusqlite::Result<bool> {
    let mut stmt = tx.prepare("SELECT o.action_id,x.scope,a.device_id,a.reason_code,
               o.frozen_contract_sha256,t.identity_json,x.route_version
        FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
        JOIN opencode_windows_queue_actions x USING(action_id)
        JOIN opencode_windows_queue_scopes t ON t.scope=x.scope
        WHERE o.upstream_v1=?1 AND o.dispatch_seq_v1 IS NULL AND o.seq<(SELECT seq FROM opencode_outbox WHERE action_id=?2)
          AND a.window_scope_revision=?3 AND a.window_scope_version=1
          AND a.state='queued' AND t.paused=0 AND o.command_json IS NOT NULL
          AND a.windows_send_binding IS NOT NULL AND a.attribution_track='physical_v2'
          AND o.attribution_track='physical_v2'
          AND NOT EXISTS (SELECT 1 FROM opencode_outbox p JOIN opencode_native_actions b USING(action_id,session_id)
              JOIN opencode_windows_queue_actions y USING(action_id)
              WHERE y.scope=x.scope AND p.seq<o.seq AND b.state IN ('queued','dispatching'))
        ORDER BY o.seq")?;
    let mut rows = stmt.query(params![upstream, id, snapshot.window_scope_revision])?;
    while let Some(row) = rows.next()? {
        let candidate: String = row.get(0)?;
        let scope: String = row.get(1)?;
        let device: String = row.get(2)?;
        let reason: Option<String> = row.get(3)?;
        let contract: Option<String> = row.get(4)?;
        let identity_json: String = row.get(5)?;
        let version: Option<i64> = row.get(6)?;
        let Ok(identity) = serde_json::from_str::<queue::WindowsQueueIdentity>(&identity_json)
        else {
            continue;
        };
        if !super::super::outbox::frozen_contract_matches(
            contract.as_deref(),
            &snapshot.contract_sha256,
        ) || identity.scope()?.0 != scope
            || identity.current_route(tx)? != Some(version)
            || hot_members.is_some_and(|members| {
                !identity
                    .window_identity
                    .as_ref()
                    .is_some_and(|id| members.contains(id))
            })
            || permanently_blocked_queued_reason(reason.as_deref())
            || !crate::remote::pairing::device_valid_checked(tx, &device, now_ms())?
        {
            continue;
        }
        // 已派发消息仍由上游历史统一防重。未发候选须能通过它自己原窗的派发屏障，
        // 否则不能占住其他窗本次可消费的自然空闲。
        if dao::has_unresolved_target_barrier_conn(
            tx,
            &candidate,
            &snapshot.target.session_id,
            &snapshot.target.directory.to_string_lossy(),
            Some(&scope),
            &device,
            now_ms(),
        )? {
            continue;
        }
        let previous = queue::candidate_previous_turn(
            tx,
            &snapshot.target.session_id,
            &snapshot.target.directory.to_string_lossy(),
            &candidate,
            &scope,
        )?;
        if super::super::outbox::auto_dispatchable(previous, true, true, false, true) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn waiting() -> NativeError {
    NativeError::new(
        action_codes::CONFLICT,
        "waiting for the original upstream turn",
    )
}

// 上游消息的结束证据只能取自它自己的用户段。无独立 idle 的旧格式仍须
// 明确归属助手响应。只要 parentID、turnID 之一冲突，就不能借另一个字段放行。
struct UserTurn<'a> {
    id: &'a str,
    turn: &'a str,
    segment: &'a [Value],
}

fn record_id(item: &Value) -> Option<&str> {
    item.get("id")
        .or_else(|| item.pointer("/info/id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn terminal_stamp(item: &Value) -> Option<i64> {
    item.pointer("/time/completed")
        .or_else(|| item.pointer("/info/time/completed"))
        .or_else(|| item.pointer("/time/created"))
        .or_else(|| item.pointer("/info/time/created"))
        .and_then(Value::as_i64)
}

impl<'a> UserTurn<'a> {
    fn from_records(records: &'a [Value], index: usize) -> Option<Self> {
        let user = records.get(index)?;
        let id = record_id(user)?;
        if record_role(user) != Some("user")
            || records.iter().filter(|r| record_id(r) == Some(id)).count() != 1
        {
            return None;
        }
        let turn = MessageLinks::parse(user)?.turn.unwrap_or(id);
        let tail = &records[index + 1..];
        let len = tail
            .iter()
            .position(|r| record_role(r) == Some("user"))
            .unwrap_or(tail.len());
        let segment = &tail[..len];
        if !segment_links_match(segment, Some(id), Some(turn)) {
            return None;
        }
        if cross_segment_reference(&records[..index], &tail[len..], Some(id), Some(turn)) {
            return None;
        }
        Some(Self { id, turn, segment })
    }

    fn terminal(
        &self,
        observation: &SessionTurnObservation,
        min_time: i64,
    ) -> Option<&'static str> {
        // 失败也必须属于这个回合。不能让无时间或旧失败记录为新点击提供中断豁免。
        if self
            .segment
            .iter()
            .filter(|r| is_record_interrupted(r))
            .any(|item| terminal_stamp(item).is_none_or(|stamp| stamp < min_time))
        {
            return None;
        }
        if self.segment.iter().any(|r| record_role(r) == Some("idle")) {
            return evaluate_segment_terminal(
                self.segment,
                observation,
                Some(min_time),
                Some(self.id),
                Some(self.turn),
            );
        }
        let reply = self
            .segment
            .iter()
            .rev()
            .find(|r| record_role(r) == Some("assistant"))?;
        if !MessageLinks::parse(reply)?.refers_to(self.id, self.turn) {
            return None;
        }
        let stamp = terminal_stamp(reply)?;
        if stamp < min_time {
            return None;
        }
        if self.segment.iter().any(is_record_interrupted) {
            return Some("interrupted");
        }
        assistant_completed(reply).then_some("natural_end")
    }
}

/// 同窗历史回填也须通过原用户段校验，否则可能在自动仲裁之前把旧模糊记录写成已证。
/// 旧库缺派发基线的前序继续只读核对消息，不借本次观察推算其回合次序。
pub(super) fn prior_evidence(
    conn: &Connection,
    snapshot: &DispatchSnapshot,
    id: &str,
    observation: &SessionTurnObservation,
) -> Result<Option<(String, Option<&'static str>)>, NativeError> {
    let SessionTurnObservation::Idle {
        busy: Some(busy), ..
    } = observation
    else {
        return Ok(None);
    };
    if !snapshot.complete {
        return Ok(None);
    }
    let baseline = conn
        .query_row(
            "SELECT dispatch_busy_v1 FROM opencode_outbox WHERE action_id=?1
         AND upstream_v1=?2 AND dispatch_seq_v1 IS NOT NULL",
            params![id, key(snapshot)?],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()
        .map_err(store_error)?;
    let Some(baseline) = baseline else {
        return Ok(None);
    };
    if baseline.is_some_and(|b| *busy <= b) {
        return Ok(None);
    }
    let native_id = client_message_id_of(id);
    let Some(index) = snapshot
        .records
        .iter()
        .position(|r| record_id(r) == Some(&native_id))
    else {
        return Ok(None);
    };
    let Some(segment) = UserTurn::from_records(&snapshot.records, index) else {
        return Ok(None);
    };
    let latest = index + 1 + segment.segment.len() == snapshot.records.len();
    let min_time = if latest {
        *busy
    } else {
        baseline.unwrap_or_default().saturating_add(1)
    };
    Ok(segment
        .terminal(observation, min_time)
        .map(|end| (segment.turn.to_owned(), Some(end))))
}

// 同一上游的在飞与未知动作不随成员变化消失。旧行缺少 v1 键时只作保守屏障，
// 不用它恢复写权。显式恢复须由单独的前序修订 CAS 证明，普通请求不能越过。
pub(super) fn check_previous(
    tx: &Connection,
    snapshot: &DispatchSnapshot,
    id: &str,
    manual: bool,
    turn: &SessionTurnObservation,
) -> Result<(), NativeError> {
    let device: String = tx
        .query_row(
            "SELECT device_id FROM opencode_native_actions WHERE action_id=?1",
            [id],
            |r| r.get(0),
        )
        .map_err(claim_store_error)?;
    evaluate(
        tx,
        &History::new(snapshot, &device)?,
        id,
        manual,
        turn,
        true,
    )
}

pub(in crate::services::opencode_native) struct History<'a> {
    pub target: &'a NativeTarget,
    pub upstream: String,
    pub device: &'a str,
    pub records: &'a [Value],
    pub complete: bool,
    pub binding: &'a str,
    pub contract: &'a str,
    pub members: &'a str,
}
impl<'a> History<'a> {
    fn new(snapshot: &'a DispatchSnapshot, device: &'a str) -> Result<Self, NativeError> {
        Ok(Self {
            target: &snapshot.target,
            upstream: key(snapshot)?,
            device,
            records: &snapshot.records,
            complete: snapshot.complete,
            binding: &snapshot.binding_token,
            contract: &snapshot.contract_sha256,
            members: snapshot
                .window_scope_revision
                .as_deref()
                .ok_or_else(binding_stale)?,
        })
    }
}

fn evaluate(
    tx: &Connection,
    snapshot: &History<'_>,
    id: &str,
    manual: bool,
    turn: &SessionTurnObservation,
    persist: bool,
) -> Result<(), NativeError> {
    let SessionTurnObservation::Idle { busy, .. } = turn else {
        return Err(waiting());
    };
    let upstream = &snapshot.upstream;
    let target = snapshot.target;
    if !manual {
        if let Some(busy) = busy {
            let stopped:bool=tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE session_id=?1 AND stop_target_v1=?2)",
                params![target.session_id,format!("{upstream}:busy:{busy}")],|r|r.get(0),
            ).map_err(claim_store_error)?;
            if stopped {
                return Err(waiting());
            }
        }
    }
    let unresolved: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_native_actions a JOIN opencode_outbox o USING(action_id,session_id)
         WHERE a.session_id=?3 AND a.action_id<>?1
           AND (o.upstream_v1=?2 OR (o.upstream_v1 IS NULL AND a.service_id=?4 AND a.runtime_pid=?5
              AND a.runtime_started_at_ms=?6 AND a.directory=?7))
           AND (a.state='dispatching' OR (a.state IN ('acknowledged','unconfirmed') AND NOT (
               o.dispatch_seq_v1 IS NOT NULL AND a.reason_code IS 'user_abandoned' AND a.device_id=?8 AND EXISTS(SELECT 1 FROM opencode_outbox n JOIN opencode_native_actions b USING(action_id,session_id)
                 WHERE n.upstream_v1=?2 AND n.dispatch_seq_v1>o.dispatch_seq_v1 AND b.state='confirmed'
                   AND b.native_id='msg_'||b.action_id)
           ))
             OR ((o.upstream_v1 IS NULL OR o.dispatch_seq_v1 IS NULL)
                 AND a.state IN ('confirmed','settled','unknown_confirmed')
                 AND (nullif(trim(o.started_turn_id),'') IS NULL OR o.turn_terminal_evidence IS NOT 'natural_end'
                      OR a.state<>'confirmed' OR a.native_id IS NOT ('msg_'||a.action_id)))))",
        params![id, upstream, target.session_id, target.runtime.service_id, target.runtime.pid,
            target.runtime.started_at_ms, target.directory.to_string_lossy(), snapshot.device],
        |r|r.get(0),
    ).map_err(claim_store_error)?;
    if unresolved {
        return Err(waiting());
    }
    // 认领后被确定为未发的行不再阻断，历史序号依然参与下一次认领的水位计算。
    let last = tx
        .query_row(
            "SELECT o.action_id,o.dispatch_busy_v1,o.turn_terminal_evidence,a.state,a.native_id,o.started_turn_id
         FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
         WHERE o.upstream_v1=?1 AND o.dispatch_seq_v1 IS NOT NULL AND o.action_id<>?2
           AND a.state NOT IN ('not_sent','not_accepted')
         ORDER BY o.dispatch_seq_v1 DESC LIMIT 1",
            params![upstream,id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()
        .map_err(claim_store_error)?;
    // 每次认领重验当前回合。旧项的 natural_end 只证明当时等待的回合，
    // 不能代替最新桌面回合；已排队后丢失 busy 也不能据此恢复。
    let latest_index = snapshot
        .records
        .iter()
        .rposition(|r| record_role(r) == Some("user"));
    let current = latest_index.and_then(|index| UserTurn::from_records(snapshot.records, index));
    if !manual {
        let live_natural = match (busy, &current) {
            (Some(stamp), Some(current)) => current.terminal(turn, *stamp) == Some("natural_end"),
            (None, None) if snapshot.records.is_empty() => tx.query_row(
                "SELECT previous_turn_id IS NULL AND turn_terminal_evidence IS 'no_previous_proven'
                 FROM opencode_outbox WHERE action_id=?1",
                [id],
                |r| r.get::<_,bool>(0),
            ).map_err(claim_store_error)?,
            _ => false,
        };
        if !snapshot.complete || !live_natural {
            return Err(waiting());
        }
    }
    let Some((prev, baseline, terminal, state, native, saved_turn)) = last else {
        return Ok(());
    };
    let native_id = client_message_id_of(&prev);
    if !snapshot.complete || state != "confirmed" || native.as_deref() != Some(&native_id) {
        return Err(waiting());
    }
    let Some(busy) = busy.filter(|b| baseline.is_none_or(|old| *b > old)) else {
        return Err(waiting());
    };
    let current = current.ok_or_else(waiting)?;
    let previous_index = snapshot
        .records
        .iter()
        .position(|r| record_id(r) == Some(&native_id))
        .ok_or_else(waiting)?;
    let original = UserTurn::from_records(snapshot.records, previous_index).ok_or_else(waiting)?;
    let started = original.turn;
    if saved_turn.as_deref().is_some_and(|saved| saved != started) {
        return Err(waiting());
    }
    let latest = original.id == current.id;
    let min_time = if latest {
        busy
    } else {
        baseline.unwrap_or_default().saturating_add(1)
    };
    let observed = original.terminal(turn, min_time);
    let saved_natural = saved_turn.is_some() && terminal.as_deref() == Some("natural_end");
    // 仅有已核实的原停止回执或正式中断记录才能支持手动出口。若被停止的是
    // 后续桌面回合，仍须单独核实先前用户段，不以桌面停止代签原消息。
    let stopped = manual && tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_native_actions
         WHERE session_id=?1 AND stop_target_v1=?2 AND state='settled' AND reason_code='interrupted')",
        params![target.session_id,format!("{upstream}:busy:{busy}")],|r|r.get::<_,bool>(0),
    ).map_err(claim_store_error)?;
    if !latest {
        let desktop = current.terminal(turn, busy);
        if !(desktop == Some("natural_end")
            || stopped
            || (manual && desktop == Some("interrupted")))
        {
            return Err(waiting());
        }
    }
    if latest && stopped {
        return Ok(());
    }
    if terminal.as_deref() == Some("interrupted") || observed == Some("interrupted") {
        return if manual && observed == Some("interrupted") {
            Ok(())
        } else {
            Err(waiting())
        };
    }
    if observed != Some("natural_end") && (latest || !saved_natural || !original.segment.is_empty())
    {
        return Err(waiting());
    }
    if persist
        && queue::bind_started_turn_for_row_conn(
            tx,
            &prev,
            &target.session_id,
            &target.directory.to_string_lossy(),
            &target.runtime.service_id,
            i64::from(target.runtime.pid),
            target.runtime.started_at_ms,
            started,
            Some("natural_end"),
        )
        .map_err(claim_store_error)?
            != 1
    {
        return Err(waiting());
    }
    Ok(())
}

pub(super) fn intent_digest(id: &str, revision: &str) -> String {
    super::super::types::revision_digest("opencode-intent-v1", &[id, revision])
}
pub(super) fn reserved_intent(tx: &Connection, id: &str) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT previous_dispatch_v1 FROM opencode_native_actions WHERE action_id=?1",
        [id],
        |r| r.get(0),
    )
}

// 只读投影和认领 CAS 共用同一判定。摘要覆盖整组无序旧行和实际认领水位，
// 不把状态更新时间当作派发顺序，也不以 GET 修改任何原始证据。
#[derive(Default)]
pub(in crate::services::opencode_native) struct Offer {
    pub revision: Option<String>,
    pub reason: Option<&'static str>,
}
impl Offer {
    fn denied(reason: &'static str) -> Self {
        Self {
            revision: None,
            reason: Some(reason),
        }
    }
}
const REVIEW: &str = "previous_dispatch_unverified";
pub(in crate::services::opencode_native) fn preview(
    hub: &NativeHub,
    h: History<'_>,
    busy: Option<i64>,
    idle: Option<i64>,
) -> Offer {
    let turn = SessionTurnObservation::Idle { busy, idle };
    hub.store()
        .try_with(|c| {
            let tx = c.unchecked_transaction().map_err(store_error)?;
            if !super::super::policy::remote_enabled_conn(hub.store(), &tx) {
                return Ok(Offer::default());
            }
            offer(&tx, &h, "", "", &turn)
        })
        .and_then(Result::ok)
        .unwrap_or_else(|| Offer::denied(REVIEW))
}

fn offer(
    tx: &Connection,
    h: &History<'_>,
    id: &str,
    control: &str,
    turn: &SessionTurnObservation,
) -> Result<Offer, NativeError> {
    let SessionTurnObservation::Idle {
        busy,
        idle: Some(idle),
    } = turn
    else {
        return Err(waiting());
    };
    if session_busy_from_times(*busy, Some(*idle))
        || h.members.is_empty()
        || h.contract.is_empty()
        || !crate::remote::pairing::device_valid_checked(tx, h.device, now_ms())
            .map_err(claim_store_error)?
    {
        return Err(waiting());
    }
    match evaluate(tx, h, id, true, turn, false) {
        Ok(()) => return Ok(Offer::default()),
        Err(e) if e.code == action_codes::CONFLICT => {}
        Err(e) => return Err(e),
    }
    if !h.complete {
        return Ok(Offer::denied(REVIEW));
    }
    let t = h.target;
    // 非消息操作没有 outbox，跨窗也不能绕过同一目标正在核对的写操作。
    let guard = dao::unresolved_barrier_sql("a.", "?7", "?8", "?9", false);
    let blocked:bool=tx.query_row(&format!("SELECT EXISTS(SELECT 1 FROM opencode_native_actions a
        WHERE a.session_id=?1 AND a.service_id=?2 AND a.runtime_pid=?3 AND a.runtime_started_at_ms=?4 AND a.directory=?5
        AND a.action_id<>?6 AND {guard} AND NOT EXISTS(SELECT 1 FROM opencode_outbox o WHERE o.action_id=a.action_id))"),
        params![t.session_id,t.runtime.service_id,t.runtime.pid,t.runtime.started_at_ms,t.directory.to_string_lossy(),control,h.device,now_ms(),crate::remote::pairing::DEVICE_TTL_MS],|r|r.get(0)).map_err(claim_store_error)?;
    if blocked {
        return Ok(Offer::denied(REVIEW));
    }
    let high:i64=tx.query_row("SELECT coalesce(max(dispatch_seq_v1),0) FROM opencode_outbox WHERE upstream_v1=?1 AND action_id<>?2",params![h.upstream,id],|r|r.get(0)).map_err(claim_store_error)?;
    let mut stmt=tx.prepare(
        "SELECT a.action_id,a.device_id,a.state,a.reason_code,a.native_id,o.dispatch_seq_v1,
                o.dispatch_busy_v1,o.started_turn_id,o.turn_terminal_evidence,o.upstream_v1,a.updated_at,
                (SELECT d.validity_gap FROM remote_devices d WHERE d.id=a.device_id)
         FROM opencode_native_actions a JOIN opencode_outbox o USING(action_id,session_id)
         WHERE a.session_id=?1 AND a.action_id<>?2
           AND (o.upstream_v1=?3 OR (o.upstream_v1 IS NULL AND a.service_id=?4 AND a.runtime_pid=?5
              AND a.runtime_started_at_ms=?6 AND a.directory=?7))
           AND (a.state IN ('dispatching','acknowledged','unconfirmed')
                OR (a.state IN ('confirmed','settled','unknown_confirmed') AND
                  (o.upstream_v1 IS NULL OR o.dispatch_seq_v1 IS NULL OR o.dispatch_seq_v1=(
                   SELECT max(n.dispatch_seq_v1) FROM opencode_outbox n JOIN opencode_native_actions b USING(action_id,session_id)
                   WHERE n.upstream_v1=?3 AND n.action_id<>?2 AND b.state NOT IN ('not_sent','not_accepted')))))
         ORDER BY a.action_id").map_err(claim_store_error)?;
    let rows = stmt
        .query_map(
            params![
                t.session_id,
                id,
                h.upstream,
                t.runtime.service_id,
                t.runtime.pid,
                t.runtime.started_at_ms,
                t.directory.to_string_lossy()
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, Option<i64>>(11)?,
                ))
            },
        )
        .map_err(claim_store_error)?;
    let mut facts = Vec::new();
    let mut revoked = false;
    for row in rows {
        let row = row.map_err(claim_store_error)?;
        let (prev, owner, state, reason, native, _, _, started, ..) = &row;
        let other = owner != h.device;
        // 失效归档是已审计终态。原 ID 重新配对不会使未决屏障复活。
        let archived =
            state == "unknown_confirmed" && reason.as_deref() == Some(dao::REVOKED_OWNER_ARCHIVED);
        if other
            && !archived
            && crate::remote::pairing::device_valid_checked(tx, owner, now_ms())
                .map_err(claim_store_error)?
        {
            return Ok(Offer::denied("previous_dispatch_owner_required"));
        }
        revoked |= other || archived;
        match state.as_str() {
            "confirmed" if native.as_deref() == Some(client_message_id_of(prev).as_str()) => {
                let Some(original) = h
                    .records
                    .iter()
                    .position(|r| record_id(r) == native.as_deref())
                    .and_then(|i| UserTurn::from_records(h.records, i))
                else {
                    return Ok(Offer::denied(REVIEW));
                };
                if started.as_deref().is_some_and(|s| s != original.turn) {
                    return Ok(Offer::denied(REVIEW));
                }
            }
            "unconfirmed" | "acknowledged"
                if !other && reason.as_deref() == Some(dao::USER_ABANDONED) => {}
            "unknown_confirmed" if archived => {}
            _ => return Ok(Offer::denied(REVIEW)),
        }
        facts.push(row);
    }
    if facts.is_empty() {
        return Ok(Offer::denied(REVIEW));
    }
    // 在飞、未知和跨设备放弃已由上方未决屏障核对。这里仍绑定停止事实，
    // 仅允许同设备明确放弃后的新意图，原停止及其自动接力制动保持不变。
    let mut statement = tx
        .prepare(
            "SELECT action_id,state,reason_code,stop_target_v1,device_id
         FROM opencode_native_actions WHERE session_id=?1 AND stop_target_v1=?2 ORDER BY action_id",
        )
        .map_err(claim_store_error)?;
    let stops = statement
        .query_map(
            params![
                t.session_id,
                busy.map(|b| format!("{}:busy:{b}", h.upstream))
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .map_err(claim_store_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(claim_store_error)?;
    if stops.iter().any(|(_, state, reason, _, owner)| {
        state == "dispatching"
            || (matches!(state.as_str(), "unconfirmed" | "acknowledged")
                && !(owner == h.device && reason.as_deref() == Some(dao::USER_ABANDONED)))
    }) {
        return Ok(Offer::denied(REVIEW));
    }
    let gap: i64 = tx
        .query_row(
            "SELECT validity_gap FROM remote_devices WHERE id=?1",
            [h.device],
            |row| row.get(0),
        )
        .map_err(claim_store_error)?;
    let bytes = serde_json::to_vec(&(
        "opencode-previous-dispatch-v1",
        gap,
        &h.upstream,
        h.binding,
        h.contract,
        h.members,
        h.device,
        busy,
        idle,
        high,
        facts,
        stops,
        h.records,
    ))
    .map_err(|_| waiting())?;
    let revision = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(Offer {
        revision: Some(revision),
        reason: Some(if revoked {
            "previous_dispatch_revoked"
        } else {
            "previous_dispatch_waiting"
        }),
    })
}

// 停止与消息共用会话串行区。先在停止认领事务内冻结目标并阻断原有积压，
// 包括仍等待旧回合或暂停的行。随后才到达、仍观察到同一 busy 的行由 freeze 拦住。
// 这是用户对自动接力的制动意图，不把请求受理当作正式中断。
pub(super) fn claim_stop(
    tx: &Connection,
    snapshot: &DispatchSnapshot,
    action_id: &str,
    busy: i64,
) -> Result<(), NativeError> {
    let upstream = key(snapshot)?;
    let marker = format!("{upstream}:busy:{busy}");
    let changed=tx.execute(
        "UPDATE opencode_native_actions SET stop_target_v1=?2
         WHERE action_id=?1 AND operation='stop_session' AND state='dispatching' AND stop_target_v1 IS NULL",
        params![action_id,marker],
    ).map_err(claim_store_error)?;
    if changed != 1 {
        return Err(binding_stale());
    }
    tx.execute(
        "UPDATE opencode_outbox SET turn_terminal_evidence='stop_requested'
         WHERE upstream_v1=?1 AND dispatch_seq_v1 IS NULL AND turn_terminal_evidence IS NOT 'interrupted' AND turn_terminal_evidence IS NOT 'manual_only'
           AND EXISTS(SELECT 1 FROM opencode_native_actions a
                      WHERE a.action_id=opencode_outbox.action_id AND a.state='queued')",
        [&upstream],
    ).map_err(claim_store_error)?;
    let valid:bool=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE action_id=?1 AND stop_target_v1=?2 AND state='dispatching')
           AND NOT EXISTS(SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
                  WHERE o.upstream_v1=?3 AND a.state='queued' AND o.turn_terminal_evidence IS NOT 'stop_requested'
                    AND o.turn_terminal_evidence IS NOT 'interrupted' AND o.turn_terminal_evidence IS NOT 'manual_only')",
        params![action_id,marker,upstream],|r|r.get(0),
    ).map_err(claim_store_error)?;
    if !valid {
        return Err(binding_stale());
    }
    Ok(())
}

// 只影响同一上游、等待对应回合的所有队列行及能关联到本次停止的原消息。
// 把中断事实写在所有窗口的等待项上，避免一个窗口的旧自然结束回读唤醒另一个。
pub(super) fn interrupt(
    conn: &Connection,
    snapshot: &DispatchSnapshot,
    busy: i64,
) -> rusqlite::Result<usize> {
    let upstream = key(snapshot).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let last_user = snapshot
        .records
        .iter()
        .rev()
        .find(|r| record_role(r) == Some("user"))
        .and_then(|r| r.get("id").or_else(|| r.pointer("/info/id")))
        .and_then(Value::as_str);
    conn.execute("UPDATE opencode_outbox SET turn_terminal_evidence='interrupted'
        WHERE upstream_v1=?1 AND turn_terminal_evidence IS NOT 'manual_only' AND (
         (dispatch_seq_v1 IS NULL AND previous_turn_id=?2 AND started_turn_id IS NULL
          AND EXISTS(SELECT 1 FROM opencode_native_actions a WHERE a.action_id=opencode_outbox.action_id AND a.state='queued'))
         OR (dispatch_seq_v1 IS NOT NULL AND (dispatch_busy_v1 IS NULL OR dispatch_busy_v1<?3) AND 'msg_'||action_id=?4))",
         params![upstream,format!("busy:{busy}"),busy,last_user])
}

#[allow(clippy::too_many_arguments)]
pub(super) fn claim(
    actor: &NativeActor,
    revision: Option<&str>,
    hub: &NativeHub,
    tx: &Connection,
    snapshot: &DispatchSnapshot,
    command: &NativeCommand,
    manual: bool,
    turn: Option<&SessionTurnObservation>,
) -> Result<(), NativeError> {
    let Some(turn @ SessionTurnObservation::Idle { busy, .. }) = turn else {
        return Err(waiting());
    };
    let upstream = key(snapshot)?;
    let target = prioritize_target_action_id(&command.operation);
    let id = target.unwrap_or(&command.action_id);
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
        WHERE o.action_id=?1 AND o.upstream_v1=?2 AND o.dispatch_seq_v1 IS NULL AND a.state='dispatching'
          AND a.window_scope_version=1 AND a.window_scope_revision=?3)",
        params![id, upstream, snapshot.window_scope_revision], |r| r.get(0),
    ).map_err(claim_store_error)?;
    if !valid {
        return Err(binding_stale());
    }
    if let Some(revision) = revision {
        if !manual || !snapshot_pending_clear(snapshot) {
            return Err(waiting());
        }
        let digest = intent_digest(&command.action_id, revision);
        if reserved_intent(tx, &command.action_id)
            .map_err(claim_store_error)?
            .as_ref()
            != Some(&digest)
        {
            return Err(waiting());
        }
        let history = History::new(snapshot, &actor.device_id)?;
        let current = offer(tx, &history, id, &command.action_id, turn)?;
        if current.revision.as_deref() != Some(revision) {
            return Err(waiting());
        }
        // 旧队列仍可手动选择或取稿；新意图不能使旧积压自动恢复。
        tx.execute("UPDATE opencode_outbox SET turn_terminal_evidence='manual_only'
         WHERE upstream_v1=?1 AND dispatch_seq_v1 IS NULL
         AND EXISTS(SELECT 1 FROM opencode_native_actions a WHERE a.action_id=opencode_outbox.action_id AND a.state='queued')",
         [&upstream]).map_err(claim_store_error)?;
        crate::database::dao::write_audit::record_conn_checked(
            tx,
            now_ms(),
            &actor.device_id,
            &actor.device_name,
            "opencode",
            &snapshot.target.session_id,
            "opencode_native",
            "confirm_new_intent",
            &format!("action_id={id} intent_digest={digest}"),
            current.reason.ok_or_else(waiting)?,
        )
        .map_err(claim_store_error)?;
    } else {
        check_previous(tx, snapshot, id, manual, turn)?;
        observe(tx, snapshot, turn)?;
    }
    if target.is_none() && revision.is_none() {
        let hot = snapshot
            .shared_session
            .then(|| hub.shared_queue_hot_members(snapshot))
            .transpose()?;
        if earlier_head(tx, snapshot, &upstream, id, hot.as_ref()).map_err(claim_store_error)? {
            return Err(waiting());
        }
    }
    // 派发序号和动作写权同生共死。暂停或人工优先可以令派发顺序不同于 seq。
    let last: i64 = tx
        .query_row(
            "SELECT coalesce(max(dispatch_seq_v1),0) FROM opencode_outbox WHERE upstream_v1=?1",
            [&upstream],
            |r| r.get(0),
        )
        .map_err(claim_store_error)?;
    let next = last.checked_add(1).ok_or_else(waiting)?;
    let changed=tx.execute(
        "UPDATE opencode_outbox SET dispatch_seq_v1=?4,dispatch_busy_v1=?3,turn_terminal_evidence=NULL
         WHERE action_id=?1 AND upstream_v1=?2 AND dispatch_seq_v1 IS NULL",
        params![id,upstream,busy,next],
    ).map_err(claim_store_error)?;
    let intact:bool=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
         WHERE o.action_id=?1 AND o.upstream_v1=?2 AND o.dispatch_busy_v1 IS ?3 AND o.dispatch_seq_v1=?4
           AND o.command_json IS NULL AND a.state='dispatching')",
        params![id,upstream,busy,next], |r|r.get(0),
    ).map_err(claim_store_error)?;
    if changed != 1 || !intact {
        return Err(waiting());
    }
    if let Some(revision) = revision {
        // 最后一次写后排除本次认领重算前序。触发器改写属主、序号或吞掉旧队列保护均整体回滚。
        let history = History::new(snapshot, &actor.device_id)?;
        let protected:bool=tx.query_row("SELECT NOT EXISTS(
            SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
            WHERE o.upstream_v1=?1 AND a.state='queued' AND o.turn_terminal_evidence IS NOT 'manual_only')",
            [&upstream],|r|r.get(0)).map_err(claim_store_error)?;
        if !protected
            || offer(tx, &history, id, &command.action_id, turn)?
                .revision
                .as_deref()
                != Some(revision)
            || reserved_intent(tx, &command.action_id).map_err(claim_store_error)?
                != Some(intent_digest(&command.action_id, revision))
        {
            return Err(waiting());
        }
    }
    Ok(())
}

#[cfg(test)]
mod spelling_tests {
    use super::*;
    fn end(rows: &[Value]) -> Option<&'static str> {
        UserTurn::from_records(rows, 0)?.terminal(
            &SessionTurnObservation::Idle {
                busy: Some(100),
                idle: Some(110),
            },
            100,
        )
    }
    fn records() -> Vec<Value> {
        vec![
            json!({"id":"u","type":"user","turnId":"t"}),
            json!({"id":"a","type":"assistant","parentID":"u","turnID":"t","finish":"stop","time":{"created":105}}),
            json!({"id":"i","type":"idle","turn_id":"t","outcome":"succeeded","time":{"created":110}}),
        ]
    }
    #[test]
    fn r3_queue_recovery_f2_turn_spellings() {
        let mut r = records();
        for nested in [false, true] {
            for key in ["turnId", "turnID", "turn_id"] {
                for i in 0..3 {
                    let mut sample = r.clone();
                    for old in ["turnId", "turnID", "turn_id"] {
                        sample[i].as_object_mut().unwrap().remove(old);
                    }
                    if nested {
                        sample[i]["info"][key] = json!("t");
                    } else {
                        sample[i][key] = json!("t");
                    }
                    assert_eq!(end(&sample), Some("natural_end"), "{sample:?}");
                    let other = if nested {
                        &mut sample[i][key]
                    } else {
                        &mut sample[i]["info"][key]
                    };
                    *other = json!("foreign");
                    assert_eq!(end(&sample), None, "{sample:?}");
                }
            }
        }
        r.pop();
        assert_eq!(end(&r), Some("natural_end"));
        r[1]["finish"] = json!("aborted");
        assert_eq!(end(&r), Some("interrupted"));
        r[1]["turnId"] = json!("other");
        assert_eq!(end(&r), None);
    }
    #[test]
    fn r3_queue_recovery_f2_invalid_link() {
        let mut r = records();
        r[0]["turnID"] = json!("t");
        r[1]["parent_id"] = json!("u");
        assert_eq!(end(&r), Some("natural_end"));
        for invalid in [
            Value::Null,
            json!(false),
            json!(42),
            json!(""),
            json!(" "),
            json!(["t"]),
            json!({"id":"t"}),
            json!("other"),
        ] {
            for i in 0..3 {
                let mut bad = r.clone();
                bad[i]["info"]["turnId"] = invalid.clone();
                assert_eq!(end(&bad), None, "{bad:?}");
            }
            let mut bad = r.clone();
            bad[1]["info"]["parentID"] = invalid;
            assert_eq!(end(&bad), None, "{bad:?}");
        }
        r[1]["turnID"] = json!("u");
        assert_eq!(end(&r), None);
    }
    #[test]
    fn r3_queue_recovery_f2_terminal_paths_agree() {
        let tick = SessionTurnObservation::Idle {
            busy: Some(100),
            idle: Some(110),
        };
        for outcome in ["succeeded", "failed"] {
            let expected = if outcome == "succeeded" {
                "natural_end"
            } else {
                "interrupted"
            };
            let mut rows = records();
            rows[2]["outcome"] = json!(outcome);
            rows[1]["info"]["replyTo"] = json!("u");
            rows[2]["info"]["turnId"] = json!("t");
            assert_eq!(end(&rows), Some(expected));
            assert_eq!(
                previous_turn_terminal_from_records(&rows, true, "busy:100", &tick),
                Some(expected)
            );
            assert_eq!(
                turn_evidence_for_record(&rows, "u", &tick, true),
                Some(("t".to_string(), Some(expected)))
            );
            rows[2]["info"]["turnId"] = json!("foreign");
            assert_eq!(end(&rows), None);
            assert_eq!(
                previous_turn_terminal_from_records(&rows, true, "busy:100", &tick),
                None
            );
            assert_eq!(
                turn_evidence_for_record(&rows, "u", &tick, true),
                Some(("t".to_string(), None))
            );
        }
        let mut rows = records();
        rows.pop();
        assert_eq!(
            turn_evidence_for_record(&rows, "u", &tick, true),
            Some(("t".to_string(), Some("natural_end")))
        );
        rows[1]["info"]["parentID"] = json!("another");
        assert_eq!(
            turn_evidence_for_record(&rows, "u", &tick, true),
            Some(("t".to_string(), None))
        );
        let mut rows = records();
        rows.push(
            json!({"type":"error","turnId":"another","error":"failed","time":{"created":108}}),
        );
        assert_eq!(end(&rows), None);
        assert_eq!(
            previous_turn_terminal_from_records(&rows, true, "busy:100", &tick),
            None
        );
    }
    fn verify_history(rows: &[Value], index: usize, expected: Option<&'static str>) {
        let tick = SessionTurnObservation::Idle {
            busy: Some(100),
            idle: Some(110),
        };
        assert_eq!(
            UserTurn::from_records(rows, index).and_then(|r| r.terminal(&tick, 100)),
            expected,
            "{rows:?}"
        );
        assert_eq!(
            turn_evidence_for_record(rows, "u", &tick, true),
            Some(("t".into(), expected)),
            "{rows:?}"
        );
        if index > 0 && rows.last().is_some_and(|r| record_role(r) == Some("idle")) {
            assert_eq!(
                previous_turn_terminal_from_records(rows, true, "busy:100", &tick),
                expected,
                "{rows:?}"
            );
        }
    }
    #[test]
    fn r3_queue_recovery_f3_ambiguous_old_segment() {
        for outcome in ["stop", "aborted"] {
            let mut rows = vec![
                json!({"type":"user","id":"desk"}),
                json!({"type":"assistant","parentID":"desk","turnID":"d1","turnId":"d2","finish":outcome,"time":{"created":25}}),
            ];
            rows.extend(records());
            verify_history(&rows, 2, Some("natural_end"));
            for (key, value) in [
                ("parentID", "u"),
                ("parentId", "u"),
                ("parent_id", "u"),
                ("replyTo", "u"),
                ("turnID", "t"),
                ("turnId", "t"),
                ("turn_id", "t"),
            ] {
                for nested in [false, true] {
                    let mut cross = rows.clone();
                    if nested {
                        cross[1]["info"][key] = json!(value)
                    } else {
                        cross[1][key] = json!(value)
                    }
                    verify_history(&cross, 2, None);
                }
            }
            rows.pop();
            verify_history(&rows, 2, Some("natural_end"));
        }
    }
    #[test]
    fn r3_queue_recovery_f3_no_cross_segment_terminal() {
        for finish in ["stop", "aborted"] {
            let rows = vec![
                json!({"type":"user","id":"u","turnID":"t"}),
                json!({"type":"user","id":"desk"}),
                json!({"type":"assistant","parentID":"u","turnId":"t","finish":finish,"time":{"created":110}}),
            ];
            verify_history(&rows, 0, None);
        }
    }
}
