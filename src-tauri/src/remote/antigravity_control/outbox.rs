//! 仅维护原生 CLI 待发。所有写入由 dispatch 在接受守卫和同一个 IMMEDIATE 事务内调用。
use super::*;
use crate::services::antigravity_control::{evidence::Target, transport};
use dispatch::ActionError;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub(super) async fn get(
    State(st): State<Arc<RemoteState>>,
    Extension(rt): Extension<Arc<Runtime>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<OutboxQuery>,
) -> Result<Response, StatusCode> {
    if uri.to_string().len() > 2048 {
        return Err(BAD);
    }
    let cookie = device(&headers)?;
    action_response(move || {
        let host = &q.expected_host_id;
        let sid = &q.session_id;
        auth(&st, &rt, &cookie, host, sid)?;
        if parse_session_id(sid).ok_or(BAD)?.0 != ProcessForm::Cli {
            return Err(ActionError::ReadOnly);
        }
        let target = dispatch::outbox_target(&st, &rt, &cookie, host, sid)?;
        let result = match q.action_id {
            Some(action) if id(&action) && q.cursor.is_none() => {
                edit_result(&st, &target, sid, &action)?
            }
            Some(_) => return Err(BAD.into()),
            None => page(&st, &target, sid, q.cursor.as_deref())?,
        };
        if dispatch::outbox_target(&st, &rt, &cookie, host, sid)? != target {
            return Err(STALE.into());
        }
        if auth(&st, &rt, &cookie, host, sid)? != (target.device, target.pairing) {
            return Err(DENIED.into());
        }
        Ok(result)
    })
    .await
}
pub(super) async fn edit(
    State(st): State<Arc<RemoteState>>,
    Extension(rt): Extension<Arc<Runtime>>,
    headers: HeaderMap,
    uri: Uri,
    body: Result<Json<QueueEdit>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, StatusCode> {
    if uri.query().is_some() {
        return Err(BAD);
    }
    let cookie = device(&headers)?;
    let Json(q) = body.map_err(super::json_body_status)?;
    action_response(move || {
        let host = &q.expected_host_id;
        let sid = &q.session_id;
        let identity = verify_origin(&st, &cookie, host, sid)?;
        if parse_session_id(sid).ok_or(BAD)?.0 != ProcessForm::Cli {
            return Err(ActionError::ReadOnly);
        }
        let result = dispatch::request(&st, &rt, &cookie, dispatch::Input::Edit(&q))?;
        if result.state != "applied" {
            return Err(STALE.into());
        }
        // 已确认提交后，身份以外的复核失败均按丢回执处理，避免误清手机取回标记。
        let reread = || -> Result<OutboxView, ActionError> {
            let target = dispatch::outbox_target(&st, &rt, &cookie, host, sid)?;
            let result = edit_result(&st, &target, sid, &q.action_id)?;
            if dispatch::outbox_target(&st, &rt, &cookie, host, sid)? != target {
                return Err(STALE.into());
            }
            if auth(&st, &rt, &cookie, host, sid)? != identity {
                return Err(DENIED.into());
            }
            Ok(result)
        };
        // 即使手机断开或复核失败，已提交的编辑也要唤醒同代监听。
        let result = reread();
        rt.wake();
        let result = result.map_err(|e| match e {
            ActionError::Status(DENIED) => e,
            _ => ActionError::Status(BUSY),
        })?;
        Ok(result)
    })
    .await
}

// 监听令牌和配置代际只用于执行。长期归属由原配对、进程、程序、服务和工作区共同确定。
pub(super) fn stamp(t: &Target) -> String {
    transport::physical(t)
}
pub(super) fn view_id(t: &Target) -> String {
    ledger::digest("queue-view", &[&t.device, &stamp(t)])
}
// 游标在监听代、配对、授权代、原视图和全局修订下有效。只接受本机签发的页尾序号。
fn cursor_tag(t: &Target, sid: &str, revision: &str, seq: i64) -> hmac::Hmac<sha2::Sha256> {
    use hmac::{KeyInit, Mac};
    static KEY: std::sync::LazyLock<[u8; 32]> = std::sync::LazyLock::new(rand::random);
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(KEY.as_ref()).expect("HMAC key");
    mac.update(
        ledger::digest(
            "queue-page",
            &[
                &t.device,
                sid,
                &transport::binding(t, "", &[], true).1,
                revision,
                &seq.to_string(),
            ],
        )
        .as_bytes(),
    );
    mac
}
pub(super) fn stopped_head(c: &Connection, host: &str, scope: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_stopped_queue g JOIN agy_outbox o USING(host,scope)
        WHERE g.host=?1 AND g.scope=?2 AND o.seq<=g.through_seq)",
        (host, scope),
        |r| r.get(0),
    )
}
// 授权展示与认领共用同一队首判定。停前条目存在不代表仍需用户确认。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StopGate {
    Open,
    NeedsGrant,
    Granted,
    Pending,
    Unverified,
}

pub(super) fn stop_gate(c: &Connection, t: &Target, sid: &str) -> rusqlite::Result<StopGate> {
    stop_gate_for(c, t, sid, false)
}

fn stop_gate_for(
    c: &Connection,
    t: &Target,
    sid: &str,
    display_only: bool,
) -> rusqlite::Result<StopGate> {
    let (scope, view, _) = transport::binding(t, "", &[], true);
    if super::dispatch::turn_stop::ready(c, &t.host, &scope)? {
        return Ok(StopGate::Pending);
    }
    if !stopped_head(c, &t.host, &scope)? {
        return Ok(StopGate::Open);
    }
    // 已经进入消息派发链时，队首只能等待原动作，不再提示或接受恢复。
    if ledger::send_in_flight(c, &t.host, &scope)? {
        return Ok(StopGate::Pending);
    }
    // 同窗查看者沿用队首的配对代和当前窗口设置代。另一窗口不代签原窗身份。
    let owner_view = if display_only {
        let paired=c.query_row("SELECT h.pairing FROM agy_outbox o JOIN agy_http_actions h USING(device,host,action)
            WHERE o.host=?1 AND o.scope=?2 ORDER BY o.seq LIMIT 1",(&t.host,&scope),|r|r.get::<_,i64>(0)).optional()?;
        paired.and_then(|n| u64::try_from(n).ok()).map(|pairing| {
            let mut owner = t.clone();
            owner.pairing = pairing;
            transport::binding(&owner, "", &[], true).1
        })
    } else {
        None
    };
    let row = c.query_row(
        "SELECT l.waiting_action IS NOT NULL OR (l.waiting_turn IS NOT NULL AND l.waiting_turn<>?3),
            NOT l.paused AND r.reason IS NULL AND r.resume_turn=?3
            AND (l.waiting_turn=?3 OR (l.waiting_turn IS NULL AND r.resume_seq=o.seq))
            AND g.granted_seq=o.seq AND g.granted_turn=?3 AND g.granted_device=o.device
            AND g.granted_action=o.action AND a.phase='queued'
            AND ((a.session=?4 AND o.device=?5 AND o.view_stamp=?6 AND h.pairing=?7 AND v.view=?8)
              OR (?9 AND a.session<>?4 AND v.view IS NOT NULL)
              OR (?9 AND a.session=?4 AND o.device<>?5 AND v.view=?10))
            AND k.only_seq=o.seq AND k.turn IS l.waiting_turn AND k.device=o.device
            AND k.session=a.session AND k.view_stamp=o.view_stamp AND k.pairing=h.pairing
         FROM agy_stopped_queue g JOIN agy_lanes l USING(host,scope)
         JOIN agy_outbox o USING(host,scope)
         JOIN agy_actions a USING(host,device,action,scope)
         JOIN agy_http_actions h USING(host,device,action)
         LEFT JOIN agy_continuation k USING(host,scope)
         LEFT JOIN agy_relay r USING(host,scope)
         LEFT JOIN agy_reauthorized v ON v.seq=o.seq
         WHERE g.host=?1 AND g.scope=?2 AND o.seq<=g.through_seq
         AND o.seq=(SELECT min(seq) FROM agy_outbox WHERE host=?1 AND scope=?2)",
        params![t.host, scope, t.turn, sid, t.device, stamp(t), t.pairing as i64, view, display_only,owner_view],
        |r| Ok((r.get::<_, bool>(0)?, r.get::<_, Option<bool>>(1)?)),
    ).optional()?;
    Ok(match row {
        Some((true, _)) | None => StopGate::Unverified,
        Some((false, Some(true))) => StopGate::Granted,
        Some(_) => StopGate::NeedsGrant,
    })
}

fn state(c: &Connection, t: &Target, sid: &str) -> rusqlite::Result<OutboxView> {
    let scope = transport::binding(t, "", &[], true).0;
    let (revision,paused,waiting):(i64,bool,bool)=c.query_row(
        "SELECT revision,paused,waiting_action IS NOT NULL OR waiting_turn IS NOT NULL FROM agy_lanes WHERE host=?1 AND scope=?2",
        (&t.host,&scope),|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.unwrap_or_default();
    Ok(OutboxView {
        host_id: t.host.clone(),
        session_id: sid.into(),
        revision: revision.to_string(),
        paused,
        waiting,
        reason: c
            .query_row(
                "SELECT reason FROM agy_relay WHERE host=?1 AND scope=?2",
                (&t.host, &scope),
                |r| r.get(0),
            )
            .optional()?
            .flatten(),
        items: vec![],
        can_resume: false,
        release_only: false,
        view_id: view_id(t),
        action_id: None,
        item_id: None,
        kind: None,
        draft: None,
        next_cursor: None,
    })
}
fn apply_gate(
    tx: &Transaction<'_>,
    t: &Target,
    sid: &str,
    page: &mut OutboxView,
) -> Result<(), StatusCode> {
    let gate = stop_gate(tx, t, sid).map_err(|_| BUSY)?;
    // 跨窗口只展示原队首与正式恢复记录的关系，认领不使用此分支。
    let display = stop_gate_for(tx, t, sid, true).map_err(|_| BUSY)?;
    if display == StopGate::Pending {
        page.waiting = true;
    }
    if page.reason.is_none() && matches!(display, StopGate::NeedsGrant | StopGate::Unverified) {
        let scope = transport::binding(t, "", &[], true).0;
        let guided = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM agy_guided_queue WHERE host=?1 AND scope=?2)",
                (&t.host, &scope),
                |r| r.get::<_, bool>(0),
            )
            .map_err(|_| BUSY)?;
        page.reason = Some(if guided { "guided" } else { "stopped" }.into());
    }
    page.can_resume = match authorize_resume(tx, t, sid, gate) {
        Ok(mode) => {
            page.release_only = matches!(mode, Resume::ReleaseOnly);
            true
        }
        Err(ActionError::Status(STALE)) => false,
        Err(_) => return Err(BUSY),
    };
    Ok(())
}

pub(super) fn page(
    st: &RemoteState,
    t: &Target,
    sid: &str,
    cursor: Option<&str>,
) -> Result<OutboxView, StatusCode> {
    st.store.with(|c| page_conn(c, t, sid, cursor))
}

fn page_conn(
    c: &Connection,
    t: &Target,
    sid: &str,
    cursor: Option<&str>,
) -> Result<OutboxView, StatusCode> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use hmac::Mac;
    let tx = c.unchecked_transaction().map_err(|_| BUSY)?;
    let mut page = state(&tx, t, sid).map_err(|_| BUSY)?;
    let scope = transport::binding(t, "", &[], true).0;
    apply_gate(&tx, t, sid, &mut page)?;
    let after = if let Some(cursor) = cursor {
        let (raw, tag) = cursor.split_once('.').ok_or(BAD)?;
        let seq = raw.parse::<i64>().map_err(|_| BAD)?;
        if seq <= 0 || seq.to_string() != raw {
            return Err(BAD);
        }
        cursor_tag(t, sid, &page.revision, seq)
            .verify_slice(&URL_SAFE_NO_PAD.decode(tag).map_err(|_| BAD)?)
            .map_err(|_| STALE)?;
        seq
    } else {
        0
    };
    {
        let mut stmt=tx.prepare("SELECT o.seq,CASE WHEN o.device=?3 AND o.view_stamp=?4 AND a.session=?5 AND h.pairing=?6 AND a.phase='queued' AND NOT EXISTS(SELECT 1 FROM agy_steer j WHERE j.seq=o.seq AND j.stage IN ('interrupt','ready','guiding')) THEN substr(json_extract(o.payload,'$.text'),1,48) END, o.device=?3 AND o.view_stamp=?4 AND a.session=?5 AND h.pairing=?6 AND a.phase='notSent' AND EXISTS(SELECT 1 FROM agy_relay WHERE host=o.host AND scope=o.scope AND reason='notSent')
              FROM agy_outbox o JOIN agy_actions a USING(device,host,action) JOIN agy_http_actions h USING(device,host,action)
              WHERE o.host=?1 AND o.scope=?2 AND o.seq>?7 ORDER BY o.seq LIMIT 101").map_err(|_|BUSY)?;
        let mut rows = stmt
            .query(params![
                t.host,
                scope,
                t.device,
                stamp(t),
                sid,
                t.pairing as i64,
                after
            ])
            .map_err(|_| BUSY)?;
        let mut last = after;
        while let Some(row) = rows.next().map_err(|_| BUSY)? {
            if page.items.len() == 100 {
                let tag = cursor_tag(t, sid, &page.revision, last)
                    .finalize()
                    .into_bytes();
                page.next_cursor = Some(format!("{last}.{}", URL_SAFE_NO_PAD.encode(tag)));
                break;
            }
            last = row.get(0).map_err(|_| BUSY)?;
            let summary: Option<String> = row.get(1).map_err(|_| BUSY)?;
            page.items.push(QueueRow {
                item_id: item_id(&scope, t, last),
                editable: summary.is_some(),
                recoverable: row.get(2).map_err(|_| BUSY)?,
                summary: summary.unwrap_or_default(),
            });
        }
    }
    tx.commit().map_err(|_| BUSY)?;
    Ok(page)
}
pub(super) enum Registered {
    Direct(transport::Fresh),
    Stored,
    Rejected,
}

/// 判定派发方式、校验修订、登记、附加 HTTP 摘要只用一笔写事务。
pub(super) fn reserve(
    c: &Connection,
    row: &ledger::NewAction,
    t: &Target,
    text: &str,
    ids: &[String],
    revision: Option<i64>,
    item: Option<&str>,
    queue_only: bool,
    queue: Option<bool>,
    authorize: impl FnOnce(&Transaction<'_>) -> Result<(), ActionError>,
    register: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()>,
) -> Result<Registered, ActionError> {
    let tx = Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
    // 同键并发（如双击）在授权新消息前先识别已登记原动作，避免把幂等重放误判为
    // 第二个发送或写入拒绝记录。返回 Stored 后请求方仍按原票据/指纹读取回执。
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3)",
        (&row.device, &row.host, &row.action),
        |r| r.get(0),
    )?;
    if exists {
        tx.commit()?;
        return Ok(Registered::Stored);
    }
    authorize(&tx)?;
    let defer = revision.is_some()
        || queue_only
        || queue == Some(true)
        || blocked(&tx, &row.host, &row.scope)?;
    let outcome = if defer {
        let revision_matches = match revision {
            None => true,
            Some(rev) => state(&tx, t, &row.session)?.revision == rev.to_string(),
        };
        if let Some(running) = queue.filter(|_| revision_matches) {
            local(&tx, row, t, text, ids, revision, item, running, register)?;
            Registered::Stored
        } else {
            if !ledger::reject_tx(&tx, row)? {
                return Err(BUSY.into());
            }
            register(&tx)?;
            Registered::Rejected
        }
    } else {
        if !ledger::send_hold_allows_tx(&tx, row, &transport::hold_key(t), &t.peer.root)? {
            return Err(STALE.into());
        }
        let fresh =
            transport::reserve_direct_tx(&tx, row, t, |tx, _| register(tx))?.map_err(|_| STALE)?;
        // 当前是否开放本地队列，不改变这次原生输入的因果边界。
        ledger::claim_uploads_tx(
            &tx,
            row,
            &stamp(t),
            ids,
            chrono::Utc::now().timestamp_millis(),
        )
        .map_err(|_| STALE)?;
        barrier(&tx, row)?;
        Registered::Direct(fresh)
    };
    tx.commit()?;
    Ok(outcome)
}

pub(crate) fn blocked(c: &Connection, host: &str, scope: &str) -> rusqlite::Result<bool> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM agy_lanes WHERE host=?1 AND scope=?2 AND (paused OR waiting_action IS NOT NULL OR waiting_turn IS NOT NULL))
 OR EXISTS(SELECT 1 FROM agy_outbox WHERE host=?1 AND scope=?2)
 OR EXISTS(SELECT 1 FROM agy_relay WHERE host=?1 AND scope=?2 AND reason IS NOT NULL)
 OR EXISTS(SELECT 1 FROM agy_actions WHERE host=?1 AND scope=?2 AND kind='send' AND phase IN ('reserved','dispatching','accepted','unknown')
   AND NOT (phase='unknown' AND coalesce(reason,'')='manualNotObserved'))",(host,scope),|r|r.get(0))
}
fn barrier(tx: &Transaction<'_>, a: &ledger::NewAction) -> rusqlite::Result<()> {
    ledger::ensure_lane(tx, a)?;
    ledger::checked(tx.execute("UPDATE agy_lanes SET waiting_device=?3,waiting_action=?4,revision=revision+1 WHERE host=?1 AND scope=?2 AND waiting_action IS NULL AND waiting_turn IS NULL",params![a.host,a.scope,a.device,a.action])?)
}

/// 按所有者释放直发动作在 lane 上设置的等待闸。只清除与本人、原动作匹配的行，
/// 不清除新动作的等待。结算事务内调用（与 action 状态更新同事务）。
pub(crate) fn release_waiting(
    tx: &Connection,
    device: &str,
    host: &str,
    action: &str,
) -> rusqlite::Result<()> {
    // 零命中表示该等待已被清理或不存在：幂等成功；真实存储错误仍原样返回。
    tx.execute(
        "UPDATE agy_lanes SET waiting_device=NULL, waiting_action=NULL, revision=revision+1
         WHERE host=?1 AND waiting_device=?2 AND waiting_action=?3",
        params![host, device, action],
    )?;
    Ok(())
}
fn local(
    tx: &Transaction<'_>,
    row: &ledger::NewAction,
    t: &Target,
    text: &str,
    ids: &[String],
    rev: Option<i64>,
    item: Option<&str>,
    running: bool,
    register: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()>,
) -> Result<(), ActionError> {
    let mut a = row.clone();
    let mut draft = None;
    if let Some(rev) = rev {
        if let Some(item) = item {
            draft = remove_item(tx, &a, t, item, rev)?;
        } else {
            ledger::ensure_lane(tx, &a)?;
            if !ledger::set_paused(tx, &a.host, &a.scope, rev, a.kind == "pause")? {
                return Err(STALE.into());
            }
        }
    } else {
        a.phase = "queued".into()
    }
    if ledger::reserve_tx(tx, &a)? != ledger::Reservation::Fresh {
        return Err(STALE.into());
    }
    register(tx)?;
    if rev.is_some() {
        if a.kind == "pause" {
            tx.execute(
                "UPDATE agy_stopped_queue SET granted_seq=NULL,granted_device=NULL,
                granted_action=NULL,granted_turn=NULL WHERE host=?1 AND scope=?2",
                (&a.host, &a.scope),
            )?;
        }
        if a.kind == "resume" {
            if matches!(
                authorize_resume(tx, t, &a.session, stop_gate(tx, t, &a.session)?)?,
                Resume::ReleaseOnly
            ) {
                // 原阻断解除与新队首派发是两个主体的操作，后者必须再次明确恢复。
                ledger::checked(tx.execute(
                    "UPDATE agy_lanes SET paused=1 WHERE host=?1 AND scope=?2",
                    (&a.host, &a.scope),
                )?)?;
                ledger::checked(tx.execute("UPDATE agy_relay SET reason=NULL,resume_seq=NULL,resume_turn=NULL WHERE host=?1 AND scope=?2 AND reason IS NOT NULL",(&a.host,&a.scope))?)?;
            } else {
                if stopped_head(tx, &a.host, &a.scope)? {
                    ledger::checked(tx.execute(
                        "UPDATE agy_stopped_queue SET (granted_seq,granted_device,granted_action,granted_turn)=
                         (SELECT seq,device,action,?3 FROM agy_outbox WHERE host=?1 AND scope=?2 ORDER BY seq LIMIT 1)
                         WHERE host=?1 AND scope=?2",params![a.host,a.scope,t.turn])?)?;
                }
                if running {
                    tx.execute("UPDATE agy_lanes SET waiting_turn=coalesce(waiting_turn,?3)
                  WHERE host=?1 AND scope=?2 AND EXISTS(SELECT 1 FROM agy_outbox WHERE host=?1 AND scope=?2)",
                  params![a.host,a.scope,t.turn])?;
                }
                tx.execute(
                    "INSERT INTO agy_continuation(host,scope,turn,device,pairing,view_stamp,session,only_seq)
                     SELECT l.host,l.scope,l.waiting_turn,?3,?4,?5,?6,o.seq
                     FROM agy_lanes l JOIN agy_outbox o USING(host,scope)
                     WHERE l.host=?1 AND l.scope=?2 AND l.waiting_action IS NULL
                     ORDER BY o.seq LIMIT 1
                     ON CONFLICT(host,scope) DO UPDATE SET turn=excluded.turn,device=excluded.device,
                        pairing=excluded.pairing,view_stamp=excluded.view_stamp,session=excluded.session,only_seq=excluded.only_seq",
                    params![
                        a.host,
                        a.scope,
                        a.device,
                        t.pairing as i64,
                        stamp(t),
                        a.session
                    ],
                )?;
                // 显式恢复只重新确认本设备本窗口的未发项。旧凭证不覆盖其他主体。
                tx.execute("INSERT OR REPLACE INTO agy_reauthorized(seq,view)
            SELECT o.seq,?1 FROM agy_outbox o JOIN agy_actions a USING(device,host,action)
            JOIN agy_http_actions h USING(device,host,action)
            WHERE o.host=?2 AND o.scope=?3 AND o.device=?4 AND o.view_stamp=?5 AND a.session=?6 AND h.pairing=?7 AND a.phase='queued'",
            params![a.view,a.host,a.scope,a.device,stamp(t),a.session,t.pairing as i64])?;
                tx.execute(
                "INSERT INTO agy_relay(host,scope,resume_seq,resume_turn)
            SELECT ?1,?2,CASE WHEN NOT ?3 AND waiting_action IS NULL AND waiting_turn IS NULL
              THEN (SELECT min(seq) FROM agy_outbox WHERE host=?1 AND scope=?2) END,?4
            FROM agy_lanes WHERE host=?1 AND scope=?2
            ON CONFLICT(host,scope) DO UPDATE SET resume_seq=excluded.resume_seq,resume_turn=excluded.resume_turn,
            reason=CASE WHEN reason='notSent' THEN reason END",
                params![a.host, a.scope, running,t.turn],
            )?;
            }
        }
        let key = (&a.device[..], &a.host[..], &a.action[..]);
        ledger::checked(tx.execute("UPDATE agy_actions SET phase='applied',view=?4 WHERE device=?1 AND host=?2 AND action=?3 AND phase='reserved'",params![a.device,a.host,a.action,stamp(t)])?)?;
        ledger::audit_phase(tx, key, "applied", a.created_ms)?;
        // 编辑回放不留他项摘要。仅原设备取回时保存目标原稿。
        let mut result = state(tx, t, &a.session)?;
        if stopped_head(tx, &a.host, &a.scope)? {
            apply_gate(tx, t, &a.session, &mut result)?;
        }
        result.action_id = Some(a.action.clone());
        result.kind = Some(a.kind.clone());
        result.item_id = item.map(str::to_owned);
        result.draft = draft;
        let result = serde_json::to_string(&result).map_err(|_| BUSY)?;
        ledger::checked(tx.execute(
            "INSERT INTO agy_queue_edits VALUES(?1,?2,?3,?4)",
            params![a.device, a.host, a.action, result],
        )?)?;
    } else {
        ledger::claim_uploads_tx(
            tx,
            &a,
            &stamp(t),
            ids,
            chrono::Utc::now().timestamp_millis(),
        )
        .map_err(|_| STALE)?;
        a.view = stamp(t);
        let payload = serde_json::json!({"text":text,"objectIds":ids}).to_string();
        ledger::enqueue(tx, &a, &payload)?;
        // 当前观察到的原生回合可能独立于尚未提交的前一动作。
        // notSent 的触发器只释放该动作，不能一并丢掉这条回合证据。
        if running {
            ledger::checked(tx.execute("UPDATE agy_lanes SET waiting_turn=COALESCE(waiting_turn,?3) WHERE host=?1 AND scope=?2",(&a.host,&a.scope,&t.turn))?)?;
            // 输入空闲时的单次许可不能因追加忙时消息自动变成新回合的接续许可。
            if !continuation_allowed(tx, &a.host, &a.scope)? {
                ledger::checked(tx.execute(
                    "UPDATE agy_lanes SET paused=1 WHERE host=?1 AND scope=?2",
                    (&a.host, &a.scope),
                )?)?;
            }
        }
    }
    Ok(())
}

enum Resume {
    Queue,
    ReleaseOnly,
}
/// 全局暂停不要求拥有队首。恢复必须由原始条目设备在精确原窗执行。
fn authorize_resume(
    tx: &Transaction<'_>,
    t: &Target,
    sid: &str,
    gate: StopGate,
) -> Result<Resume, ActionError> {
    let scope = transport::binding(t, "", &[], true).0;
    if matches!(
        gate,
        StopGate::Granted | StopGate::Pending | StopGate::Unverified
    ) || super::dispatch::turn_stop::unsettled(tx, &t.host, &scope)?
    {
        return Err(STALE.into());
    }
    let owns_head:Option<bool>=tx.query_row(
        "SELECT o.device=?3 AND o.view_stamp=?4 AND x.session=?5 AND h.pairing=?6 AND x.phase='queued'
         FROM agy_outbox o JOIN agy_actions x USING(device,host,action)
         JOIN agy_http_actions h USING(device,host,action)
         WHERE o.host=?1 AND o.scope=?2 ORDER BY o.seq LIMIT 1",
        params![t.host,scope,t.device,stamp(t),sid,t.pairing as i64],|r|r.get(0)).optional()?;
    let blocked: Option<String> = tx
        .query_row(
            "SELECT reason FROM agy_relay WHERE host=?1 AND scope=?2",
            (&t.host, &scope),
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if owns_head == Some(false) && blocked.is_none() {
        return Err(STALE.into());
    }
    // 等待原生动作时，解除本地暂停也要核对原配对、原窗口和原动作。
    // 缺失对应记录、脱离 lane 的在途动作或无来源的等待均不得由同 scope 代签。
    let live_view = transport::binding(t, "", &[], true).1;
    let unsafe_wait:bool=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_lanes l WHERE l.host=?1 AND l.scope=?2 AND (
          (l.waiting_action IS NOT NULL AND NOT EXISTS(
            SELECT 1 FROM agy_actions a JOIN agy_http_actions h USING(device,host,action)
            WHERE a.host=l.host AND a.scope=l.scope AND a.device=l.waiting_device AND a.action=l.waiting_action
              AND a.device=?3 AND a.view=?4 AND a.session=?5 AND h.pairing=?6 AND a.kind='send'))
          OR (?7 AND l.waiting_turn IS NOT NULL AND l.waiting_action IS NULL)))
        OR EXISTS(SELECT 1 FROM agy_actions a WHERE a.host=?1 AND a.scope=?2 AND a.kind='send'
            AND a.phase IN ('reserved','dispatching','accepted','unknown')
            AND NOT (a.phase='unknown' AND coalesce(a.reason,'')='manualNotObserved')
            AND NOT EXISTS(SELECT 1 FROM agy_lanes l WHERE l.host=a.host AND l.scope=a.scope
              AND l.waiting_device=a.device AND l.waiting_action=a.action))",
        params![t.host,scope,t.device,live_view,sid,t.pairing as i64,owns_head.is_none()],|r|r.get(0))?;
    if unsafe_wait {
        return Err(STALE.into());
    }
    if let Some(reason) = blocked {
        // 仅能解除来自本人原窗口的可恢复阻断，绝不凭范围相同认领无主旧记录。
        let owns_reason:bool=tx.query_row(
          "SELECT EXISTS(SELECT 1 FROM agy_hold_owner o JOIN agy_actions a USING(device,host,action)
           JOIN agy_http_actions h USING(device,host,action) JOIN agy_lanes l ON l.host=o.host AND l.scope=o.scope
           WHERE o.host=?1 AND o.scope=?2 AND o.device=?3 AND o.view_stamp=?4 AND a.session=?5
             AND a.scope=o.scope AND h.pairing=?6 AND l.waiting_action IS NULL
             AND (a.phase IN ('retracted','takenBack') OR (?7 AND a.phase='queued' AND o.action=(
               SELECT action FROM agy_outbox WHERE host=o.host AND scope=o.scope ORDER BY seq LIMIT 1))))",
          params![t.host,scope,t.device,stamp(t),sid,t.pairing as i64,owns_head==Some(true)],|r|r.get(0))?;
        if !owns_reason
            || !matches!(
                reason.as_str(),
                "targetChanged" | "disabled" | "deviceRevoked" | "queueUnavailable"
            )
        {
            return Err(STALE.into());
        }
    }
    Ok(if owns_head == Some(false) {
        Resume::ReleaseOnly
    } else {
        Resume::Queue
    })
}

// GET 和 POST 都在当前原设备、原视图下读取同一已完成的编辑结果。
fn edit_result(
    st: &RemoteState,
    t: &Target,
    sid: &str,
    action: &str,
) -> Result<OutboxView, ActionError> {
    let scope = transport::binding(t, "", &[], true).0;
    let raw:String=st.store.with(|c|c.query_row("SELECT e.result FROM agy_queue_edits e JOIN agy_actions a USING(device,host,action) JOIN agy_http_actions h USING(device,host,action)
 WHERE e.device=?1 AND e.host=?2 AND e.action=?3 AND a.session=?4 AND a.scope=?5 AND a.view=?6 AND h.pairing=?7 AND a.phase='applied'",
 params![t.device,t.host,action,sid,scope,stamp(t),t.pairing as i64],|r|r.get(0)).optional())?.ok_or(StatusCode::NOT_FOUND)?;
    let mut result: OutboxView = serde_json::from_str(&raw).map_err(|_| BUSY)?;
    if let Some(d) = &mut result.draft {
        d.files.clear();
        let mut any = false;
        for id in &d.object_ids {
            let f = st
                .store
                .with(|c| uploads::refs(c, t, std::slice::from_ref(id), None))
                .ok()
                .and_then(|mut v| v.pop());
            if let Some(f) = f {
                any = true;
                let valid = f.read(t).is_some();
                d.files.push(serde_json::json!({"objectId":id,"path":f.path,"isImage":f.image,"size":f.size,"valid":valid,"remainingMs":f.remaining_ms()}));
            } else {
                d.files
                    .push(serde_json::json!({"objectId":id,"valid":false}));
            }
        }
        if !any {
            d.files.clear()
        }
    }
    Ok(result)
}

pub(super) fn item_id(scope: &str, t: &Target, seq: i64) -> String {
    let digest = ledger::digest(
        "queue-item",
        &[scope, &t.device, &t.pairing.to_string(), &seq.to_string()],
    );
    format!("{seq}.{digest}")
}

// 撤回和认领都在各自事务内检查实际队首。scope 已绑定服务代际和原生根。
pub(super) fn continuation_allowed(
    tx: &Transaction<'_>,
    host: &str,
    scope: &str,
) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT NOT EXISTS(
      SELECT 1 FROM agy_continuation g JOIN agy_lanes l USING(host,scope)
      WHERE g.host=?1 AND g.scope=?2 AND NOT EXISTS(
        SELECT 1 FROM agy_outbox o JOIN agy_actions a USING(device,host,action)
        JOIN agy_http_actions h USING(device,host,action)
        WHERE o.seq=(SELECT min(seq) FROM agy_outbox WHERE host=?1 AND scope=?2)
        AND o.device=g.device AND o.view_stamp=g.view_stamp AND a.session=g.session
        AND h.pairing=g.pairing AND g.turn IS l.waiting_turn
        AND (g.only_seq IS NULL OR g.only_seq=o.seq)))",
        (host, scope),
        |r| r.get(0),
    )
}

fn remove_item(
    tx: &Transaction<'_>,
    a: &ledger::NewAction,
    t: &Target,
    item: &str,
    rev: i64,
) -> Result<Option<ReturnedDraft>, ActionError> {
    let seq = item
        .split_once('.')
        .and_then(|(s, _)| s.parse::<i64>().ok())
        .filter(|n| *n > 0 && item_id(&a.scope, t, *n) == item)
        .ok_or(STALE)?;
    let copy = matches!(a.kind.as_str(), "recover" | "discard");
    let phase = if copy { "notSent" } else { "queued" };
    let (action,payload,digest):(String,String,String)=tx.query_row(
 "SELECT o.action,o.payload,h.request_digest FROM agy_outbox o JOIN agy_actions x USING(device,host,action)
 JOIN agy_http_actions h USING(device,host,action) JOIN agy_lanes l ON l.host=o.host AND l.scope=o.scope
 WHERE o.seq=?1 AND o.device=?2 AND o.host=?3 AND o.scope=?4 AND o.view_stamp=?5 AND x.session=?6 AND h.pairing=?7 AND x.scope=o.scope AND x.phase=?8 AND x.kind='send' AND l.revision=?9 AND NOT EXISTS(SELECT 1 FROM agy_steer j WHERE j.seq=o.seq AND j.stage IN ('interrupt','ready','guiding'))",
 params![seq,a.device,a.host,a.scope,stamp(t),a.session,t.pairing as i64,phase,rev],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.ok_or(STALE)?;
    let draft = if matches!(a.kind.as_str(), "takeBack" | "recover") {
        let d: ReturnedDraft = serde_json::from_str(&payload).map_err(|_| STALE)?;
        let ids = d.object_ids.iter().map(String::as_str).collect::<Vec<_>>();
        if d.text.len() > 32768
            || !["queue", "direct"].iter().any(|mode| {
                ledger::digest(
                    "http-send",
                    &[
                        &a.device,
                        &t.pairing.to_string(),
                        &a.host,
                        &a.session,
                        &d.text,
                        &ledger::digest("objects", &ids),
                        mode,
                    ],
                ) == digest
            })
        {
            return Err(STALE.into());
        }
        for id in &d.object_ids {
            // 历史草稿可以缺签发记录。保留原文和占位，绝不据此创建可投递对象。
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agy_uploads WHERE object_id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
            ledger::checked(tx.execute("UPDATE agy_uploads SET state='ready',owner_action=NULL WHERE object_id=?1 AND device=?2 AND host=?3 AND scope=?4 AND view_stamp=?5 AND state='owned' AND owner_action=?6",params![id,t.device,t.host,a.scope,stamp(t),action])?)?;
        }
        Some(d)
    } else {
        None
    };
    if copy {
        if tx.execute("UPDATE agy_relay SET reason=NULL,resume_seq=NULL,resume_turn=NULL WHERE host=?1 AND scope=?2 AND reason='notSent'",(&a.host,&a.scope))?!=1{return Err(STALE.into())}
    } else {
        let next = if draft.is_some() {
            "takenBack"
        } else {
            "retracted"
        };
        ledger::checked(tx.execute("UPDATE agy_actions SET phase=?4 WHERE device=?1 AND host=?2 AND action=?3 AND phase='queued' AND scope=?5 AND EXISTS(SELECT 1 FROM agy_lanes WHERE host=?2 AND scope=?5 AND revision=?6)",params![a.device,a.host,action,next,a.scope,rev])?)?;
        ledger::audit_phase(tx, (&a.device, &a.host, &action), next, a.created_ms)?;
    }
    // 旧库的无归属阻断不能由现队首接管。只解除与本人、原动作和原窗口全部对上的队首原因。
    let reason: Option<String> = tx
        .query_row(
            "SELECT r.reason FROM agy_hold_owner o JOIN agy_relay r USING(host,scope)
         JOIN agy_lanes l USING(host,scope)
         WHERE o.host=?1 AND o.scope=?2 AND o.device=?3 AND o.action=?4 AND o.view_stamp=?5
           AND l.waiting_action IS NULL AND r.reason IS NOT NULL
           AND ?6=(SELECT min(seq) FROM agy_outbox WHERE host=?1 AND scope=?2)",
            params![a.host, a.scope, a.device, action, stamp(t), seq],
            |r| r.get(0),
        )
        .optional()?;
    if copy
        || matches!(
            reason.as_deref(),
            Some(
                "draftUnavailable"
                    | "targetChanged"
                    | "deviceRevoked"
                    | "disabled"
                    | "queueUnavailable"
            )
        )
    {
        let more: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agy_outbox WHERE host=?1 AND scope=?2 AND seq>?3)",
            params![a.host, a.scope, seq],
            |r| r.get(0),
        )?;
        if !copy && (more || reason.as_deref() == Some("draftUnavailable")) {
            ledger::checked(tx.execute("UPDATE agy_relay SET reason=NULL,resume_seq=NULL,resume_turn=NULL WHERE host=?1 AND scope=?2 AND reason=?3",params![a.host,a.scope,reason])?)?;
        }
        if more {
            tx.execute(
                "INSERT INTO agy_continuation(host,scope,turn,device,pairing,view_stamp,session)
                SELECT host,scope,waiting_turn,?3,?4,?5,?6 FROM agy_lanes WHERE host=?1 AND scope=?2
                ON CONFLICT(host,scope) DO NOTHING",
                params![
                    a.host,
                    a.scope,
                    a.device,
                    t.pairing as i64,
                    stamp(t),
                    a.session
                ],
            )?;
        }
    }
    ledger::checked(tx.execute(
        "DELETE FROM agy_outbox WHERE seq=?1 AND device=?2 AND host=?3 AND action=?4",
        params![seq, a.device, a.host, action],
    )?)?;
    // 已授权的队首在认领前消失，恢复许可与旧项一起作废。下一项须重新确认，
    // 不能沿用普通 continuation 的“暂停”分支伪造用户的暂停操作。
    if tx.execute(
        "UPDATE agy_stopped_queue SET granted_seq=NULL,granted_turn=NULL,
         granted_device=NULL,granted_action=NULL,through_seq=max(through_seq,
         coalesce((SELECT min(seq) FROM agy_outbox WHERE host=?1 AND scope=?2),through_seq))
         WHERE host=?1 AND scope=?2 AND granted_seq=?3",
        params![a.host, a.scope, seq],
    )? == 1
    {
        tx.execute(
            "DELETE FROM agy_continuation WHERE host=?1 AND scope=?2 AND only_seq=?3",
            params![a.host, a.scope, seq],
        )?;
        tx.execute(
            "UPDATE agy_relay SET resume_seq=NULL,resume_turn=NULL
            WHERE host=?1 AND scope=?2 AND resume_seq=?3",
            params![a.host, a.scope, seq],
        )?;
    }
    tx.execute(
        "DELETE FROM agy_stopped_queue WHERE host=?1 AND scope=?2 AND NOT EXISTS(
         SELECT 1 FROM agy_outbox WHERE host=?1 AND scope=?2 AND seq<=through_seq)",
        (&a.host, &a.scope),
    )?;
    let empty:bool=tx.query_row("SELECT waiting_action IS NULL AND NOT EXISTS(SELECT 1 FROM agy_outbox WHERE host=?1 AND scope=?2) FROM agy_lanes WHERE host=?1 AND scope=?2",(&a.host,&a.scope),|r|r.get(0))?;
    ledger::checked(tx.execute("UPDATE agy_lanes SET revision=revision+1,waiting_turn=CASE WHEN ?4 THEN NULL ELSE waiting_turn END WHERE host=?1 AND scope=?2 AND revision=?3",params![a.host,a.scope,rev,empty])?)?;
    if empty {
        for sql in [
            "DELETE FROM agy_continuation WHERE host=?1 AND scope=?2",
            "DELETE FROM agy_predecessor WHERE host=?1 AND scope=?2",
            "DELETE FROM agy_relay WHERE host=?1 AND scope=?2 AND reason IS NULL",
        ] {
            let count = tx.execute(sql, (&a.host, &a.scope))?;
            if count > 1 {
                return Err(BUSY.into());
            }
        }
    } else if !continuation_allowed(tx, &a.host, &a.scope)? {
        ledger::checked(tx.execute(
            "UPDATE agy_lanes SET paused=1 WHERE host=?1 AND scope=?2",
            (&a.host, &a.scope),
        )?)?;
    }
    Ok(draft)
}
