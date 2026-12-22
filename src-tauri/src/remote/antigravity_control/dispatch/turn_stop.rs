//! 只停原回合。消费端能力与观察、发送、排队分开，生产没有注册端口。
use super::*;
use crate::{
    services::antigravity_control::{admit, turn, Operation},
    session::TurnTermination,
};

pub(crate) fn generation(
    c: &rusqlite::Connection,
    host: &str,
    scope: &str,
) -> rusqlite::Result<i64> {
    c.query_row(
        "SELECT COALESCE((SELECT generation FROM agy_turn_epoch WHERE host=?1 AND scope=?2),0)",
        (host, scope),
        |r| r.get(0),
    )
}

pub(crate) fn message_allowed(
    c: &rusqlite::Connection,
    rt: &Runtime,
    token: &str,
    t: &Target,
    running: bool,
) -> rusqlite::Result<bool> {
    let scope = transport::binding(t, "", &[], false).0;
    if rt.turn_epoch(token) != Some(generation(c, &t.host, &scope)?) {
        return Ok(false);
    }
    if !rt.can_add_message(token) {
        return Ok(false);
    }
    can_add(c, t, running, unsettled(c, &t.host, &scope)?)
}

pub(super) fn can_add(
    c: &rusqlite::Connection,
    t: &Target,
    running: bool,
    pending: bool,
) -> rusqlite::Result<bool> {
    if !pending {
        return Ok(true);
    }
    let scope = transport::binding(t, "", &[], false).0;
    // 只允许在不同且确实运行的新回合上按新票留本地，不能把旧直发意图变成排队。
    Ok(running && !ready(c,&t.host,&scope)? && !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_decision_locks WHERE host=?1 AND scope=?2 AND object_key=?3
           AND kind IN ('stop','steer') AND phase!='applied')",
        (&t.host,&scope,turn::object_key(&t.turn)),|r|r.get::<_,bool>(0))?)
}

pub(crate) fn ready(c: &rusqlite::Connection, host: &str, scope: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_steer j JOIN agy_actions a USING(device,host,action)
        WHERE j.host=?1 AND a.scope=?2 AND j.stage='ready')",
        (host, scope),
        |r| r.get(0),
    )
}

pub(super) fn blocks_relay(
    c: &rusqlite::Connection,
    host: &str,
    scope: &str,
    current: &str,
) -> rusqlite::Result<bool> {
    if ready(c, host, scope)? {
        return Ok(true);
    }
    c.query_row("SELECT EXISTS(SELECT 1 FROM agy_decision_locks WHERE host=?1 AND scope=?2 AND kind IN ('stop','steer') AND (phase!='applied' OR (object_key=?3 AND NOT EXISTS(SELECT 1 FROM agy_steer j WHERE j.device=agy_decision_locks.device AND j.host=agy_decision_locks.host AND j.action=agy_decision_locks.action AND j.stage='guided'))))",(host,scope,turn::object_key(current)),|r|r.get(0))
}

fn source_matches(
    c: &rusqlite::Connection,
    t: &Target,
    p: &Progress,
    source: Option<&str>,
) -> rusqlite::Result<bool> {
    let scope = transport::binding(t, "", &[], false).0;
    let Some(x) = ledger::relay_candidate(c, &t.host, &scope)? else {
        return Ok(p.owner.is_none() && source.is_none());
    };
    if x.turn.as_ref().is_some_and(|v| v != &p.turn) {
        return Ok(false);
    }
    let (device, action, reference, view) = if x.waiting {
        (&x.row.device, &x.row.action, &x.native_ref, &x.row.view)
    } else if let Some(prev) = &x.previous {
        (&prev.device, &prev.action, &prev.reference, &prev.view)
    } else {
        return Ok(p.owner.is_none() && source.is_none());
    };
    let Some(reference) = reference.as_ref().filter(|v| Some(v.as_str()) == source) else {
        return Ok(false);
    };
    let origin = receipt::Target {
        dir: std::path::Path::new(""),
        root: &t.peer.root,
        form: ProcessForm::Cli,
        scope: &scope,
        view,
    };
    let owner = receipt::owner((device, &t.host, action), &origin);
    Ok(p.owner.as_ref() == Some(&owner)
        && Witness {
            owner,
            reference: reference.clone(),
            device: device.clone(),
            action: action.clone(),
        }
        .valid(c, &t.host, &scope)?)
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct StopFixture {
    pub native: std::sync::Mutex<bool>,
    pub after_stop: std::sync::Mutex<bool>,
    pub guided: std::sync::Mutex<Vec<(String, String)>>,
    pub after_read: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub delivery_read: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub interleave_read: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub interleave_decision: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub contend: std::sync::Mutex<Option<Box<dyn FnOnce() -> std::sync::mpsc::Sender<()> + Send>>>,
    pub claim_busy:
        std::sync::Mutex<Option<Box<dyn FnOnce() -> std::sync::mpsc::Sender<()> + Send>>>,
    pub delivery_busy:
        std::sync::Mutex<Option<Box<dyn FnOnce() -> std::sync::mpsc::Sender<()> + Send>>>,
    pub attempts: std::sync::atomic::AtomicUsize,
    pub entries: std::sync::atomic::AtomicUsize,
    pub between: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub proven: std::sync::Mutex<bool>,
    pub delayed: std::sync::atomic::AtomicBool,
    pub fault: std::sync::Mutex<Option<&'static str>>,
    pub before: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub stopped: std::sync::Mutex<Vec<(String, String)>>,
    pub results: std::sync::Mutex<std::collections::HashMap<String, StopRecord>>,
}
#[cfg(test)]
pub(crate) fn available(rt: &Runtime) -> bool {
    rt.fixture.as_ref().is_some_and(|f| {
        f.stop.native.lock().is_ok_and(|v| *v)
            || f.stop.proven.lock().is_ok_and(|v| *v)
            || f.stop.stopped.lock().is_ok_and(|v| !v.is_empty())
    })
}
#[cfg(test)]
pub(crate) fn eligible(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    sid: &str,
    target: &DecisionTarget,
) -> Result<bool, StatusCode> {
    let DecisionTarget::Cli(t) = target else {
        return Ok(false);
    };
    let f = rt.fixture.as_ref().ok_or(STALE)?;
    if !admit(
        ProcessForm::Cli,
        Operation::Stop,
        true,
        *f.stop.proven.lock().map_err(|_| BUSY)? || *f.stop.native.lock().map_err(|_| BUSY)?,
    ) {
        return Ok(false);
    }
    if observe(st, rt, cookie, &t.host, sid, Purpose::Stop)
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        != Some(t)
    {
        return Ok(false);
    }
    let busy = *f.busy.lock().map_err(|_| BUSY)?;
    let child = *f.child.lock().map_err(|_| BUSY)?;
    let p = f.progress.lock().map_err(|_| BUSY)?;
    let links = f.links.lock().map_err(|_| BUSY)?;
    let source = p.owner.as_ref().and_then(|owner| {
        links
            .get(owner)
            .filter(|(before, l)| {
                !f.delayed.load(std::sync::atomic::Ordering::Acquire)
                    && l.owner == *owner
                    && follows(before, t)
                    && t.order > before.order
                    && t.turn != before.turn
            })
            .map(|(_, l)| l.reference.as_str())
    });
    let scope = target.identity().0;
    Ok(turn::running(t, &p, busy, child)
        && st
            .store
            .with(|c| {
                Ok::<bool, rusqlite::Error>(
                    source_matches(c, t, &p, source)?
                        && !blocks_relay(c, &t.host, &scope, &t.turn)?
                        && !c.query_row("SELECT EXISTS(SELECT 1 FROM agy_decision_locks WHERE host=?1 AND scope=?2 AND object_key=?3)",(&t.host,&scope,turn::object_key(&t.turn)),|r|r.get::<_,bool>(0))?,
                )
            })
            .map_err(|_| BUSY)?)
}
#[cfg(test)]
pub(crate) fn read(rt: &Runtime, owner: &str) -> Option<pending::DecisionLink> {
    let f = &rt.fixture.as_ref()?.stop;
    if f.delayed.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    f.results.lock().ok()?.get(owner)?.confirmed().cloned()
}

#[cfg(test)]
pub(crate) fn execute(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    ticket: &runtime::DecisionTicket,
    req: &ActionRequest,
) -> Result<bool, StatusCode> {
    // 仅在配对库被短暂占用且消费回调尚未进入时等待。每次先释放整套守卫，
    // 再对同一个已登记动作从头观察。回调一旦进入，无论结果如何都不能重投。
    let (_, sid, token, _) = req.identity();
    for attempt in 0..=3 {
        let mut missed = false;
        let result = attempt_turn(st, rt, cookie, ticket, req, &mut missed)?;
        if !missed || attempt == 3 {
            return Ok(result);
        }
        rt.wait_for_registration(&st.store)?;
        if rt.lookup_decision(sid, token).as_ref() != Ok(ticket) {
            return Ok(false);
        }
    }
    Ok(false)
}

#[cfg(test)]
fn attempt_turn(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    ticket: &runtime::DecisionTicket,
    req: &ActionRequest,
    missed: &mut bool,
) -> Result<bool, StatusCode> {
    let (host, sid, _, action) = req.identity();
    let key = (ticket.device.as_str(), host, action);
    let f = rt.fixture.as_ref().ok_or(STALE)?;
    if let Some(hook) = f.stop.before.lock().map_err(|_| BUSY)?.take() {
        hook()
    }
    let DecisionTarget::Cli(t) = &ticket.shared_target else {
        return Ok(false);
    };
    if observe(st, rt, cookie, host, sid, Purpose::Stop)
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        != Some(t)
        || !can_control(st)?
        || verify_host(st, host, sid).is_err()
    {
        return Ok(false);
    }
    let selected = match steer::Selected::load(st, rt, t, req) {
        Ok(v) => v,
        Err(_) => return Ok(false),
    };
    let native = selected.as_ref().is_some_and(|x| x.native);
    let hashes = if let Some(x) = &selected {
        if !f.queue_proven() || x.delivery.files.len() > 0 && !attachment_allowed(rt) {
            return Ok(false);
        }
        let Ok(files) = x.delivery.read(t) else {
            return Ok(false);
        };
        files
    } else {
        vec![]
    };
    if selected.is_some() {
        if let Some(hook) = f.stop.after_read.lock().map_err(|_| BUSY)?.take() {
            hook()
        }
    }
    // 文件读取与主机回调均在目标、设备和数据库守卫以外完成。
    if let Some(x) = &selected {
        if x.delivery.read(t).as_ref() != Ok(&hashes)
            || !can_control(st)?
            || verify_host(st, host, sid).is_err()
            || observe(st, rt, cookie, host, sid, Purpose::Stop)
                .ok()
                .flatten()
                .as_ref()
                != Some(t)
        {
            return Ok(false);
        }
    }
    // 先完成观察回调，再按原窗、运行态、子项、进度、待办、端口、监听、设备库加锁。
    let (mut live, _views) = f.lock_view(t.peer.view.pid)?;
    live.host = t.host.clone();
    live.device = t.device.clone();
    live.pairing = t.pairing;
    live.listener = t.listener;
    let mut busy = f.busy.lock().map_err(|_| BUSY)?;
    let child = f.child.lock().map_err(|_| BUSY)?;
    let queue = selected
        .as_ref()
        .map(|_| f.queue.lock().map_err(|_| BUSY))
        .transpose()?;
    if queue.as_ref().is_some_and(|q| !**q) {
        return Ok(false);
    }
    let mut p = f.progress.lock().map_err(|_| BUSY)?;
    let links = f.links.lock().map_err(|_| BUSY)?;
    let pending = matching_pending(rt, t)?;
    let n = f.stop.native.lock().map_err(|_| BUSY)?;
    let after = f.stop.after_stop.lock().map_err(|_| BUSY)?;
    let proven = f.stop.proven.lock().map_err(|_| BUSY)?;
    let mut effects = f.stop.stopped.lock().map_err(|_| BUSY)?;

    if live != *t
        || !turn::running(t, &p, *busy, *child)
        || pending.as_ref().is_some_and(|g| g.is_some())
        || (if native {
            !*n
        } else {
            !*proven || selected.is_some() && (*n || !*after)
        })
    {
        return Ok(false);
    }
    let source = match p.owner.as_ref() {
        Some(owner) => {
            let Some((before, link)) = links.get(owner) else {
                return Ok(false);
            };
            if f.delayed.load(std::sync::atomic::Ordering::Acquire)
                || link.owner != *owner
                || !follows(before, t)
                || t.order <= before.order
                || t.turn == before.turn
            {
                return Ok(false);
            }
            Some(link.reference.as_str())
        }
        None => None,
    };
    let snapshot = p.clone();
    // 与 source_matches 使用的正式引用一致。第二段不得改用后来读取的回合主人。
    let witness = if let (Some(owner), Some(reference)) = (&snapshot.owner, source) {
        st.store.with(|c|c.query_row("SELECT device,action FROM agy_actions WHERE host=?1 AND scope=?2 AND phase='applied' AND native_ref=?3",
            (host,&ticket.scope,reference),|r|Ok(Witness{owner:owner.clone(),reference:reference.into(),device:r.get(0)?,action:r.get(1)?})).optional()).map_err(|_|BUSY)?
    } else {
        None
    };
    if snapshot.owner.is_some() && witness.is_none() {
        return Ok(false);
    }
    let release = f.stop.contend.lock().unwrap().take().map(|start| start());
    f.stop
        .attempts
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let consumed = accept_stop(
        st,
        rt,
        cookie,
        ticket,
        req,
        t,
        &snapshot,
        source,
        selected.as_ref(),
        missed,
        || {
            if native {
                f.stop.guided.lock().unwrap().push((
                    live.turn.clone(),
                    selected.as_ref().unwrap().delivery.body.clone(),
                ));
                if !hashes.is_empty() {
                    f.received.lock().unwrap().push(hashes)
                }
                return;
            }
            effects.push((live.peer.root.clone(), live.turn.clone()));
            *busy = false;
            p.term = TurnTermination::Aborted;
        },
    )?;
    drop(release);
    if !consumed {
        return Ok(false);
    }
    f.stop.record(req, ticket, &live, p.term)?;
    let owner = ledger::digest(
        "decision-owner",
        &[key.0, host, action, &turn::object_key(&live.turn)],
    );
    drop((
        effects, proven, n, after, pending, links, p, queue, child, busy, _views,
    ));
    settle_inner(st, key, read(rt, &owner), true)?;
    if let Some(x) = selected.filter(|x| !x.native) {
        if st
            .store
            .with(|c| steer::owns_ready(c, key))
            .map_err(|_| BUSY)?
        {
            let _ = x.send(st, rt, cookie, t, req, ticket, &snapshot, witness.as_ref());
            st.store
                .with(|c| steer::release_ready(c, key))
                .map_err(|_| BUSY)?;
        }
    }
    Ok(true)
}

// 终止原因和对应原生回合都必须来自独立记录。即时与迟到回执共用此判据。
#[derive(Clone)]
pub(crate) struct StopRecord {
    link: pending::DecisionLink,
    turn: String,
    reason: TurnTermination,
    native: bool,
}
impl StopRecord {
    #[cfg(test)]
    pub(crate) fn evidence(&self) -> (&pending::DecisionLink, &str, TurnTermination) {
        (&self.link, &self.turn, self.reason)
    }

    fn confirmed(&self) -> Option<&pending::DecisionLink> {
        ((self.native && self.reason == TurnTermination::Unknown
            || !self.native && self.reason == TurnTermination::Aborted)
            && matches!(self.link.kind.as_str(), "stop" | "steer")
            && self.link.object_key == turn::object_key(&self.turn))
        .then_some(&self.link)
    }
}

#[cfg(test)]
impl StopFixture {
    pub(crate) fn path(&self) -> Result<Option<&'static str>, StatusCode> {
        Ok(
            match turn::jump(
                true,
                *self.native.lock().map_err(|_| BUSY)?,
                *self.after_stop.lock().map_err(|_| BUSY)?
                    && *self.proven.lock().map_err(|_| BUSY)?,
                false,
            ) {
                turn::Jump::Native => Some("native"),
                turn::Jump::AfterStop => Some("afterStop"),
                _ => None,
            },
        )
    }
    fn record(
        &self,
        req: &ActionRequest,
        ticket: &runtime::DecisionTicket,
        live: &Target,
        term: TurnTermination,
    ) -> Result<(), StatusCode> {
        let fault = *self.fault.lock().map_err(|_| BUSY)?;
        let reason = match fault {
            Some("natural") => TurnTermination::Completed,
            Some("idle" | "desktop") => TurnTermination::Unknown,
            _ => term,
        };
        let turn = if fault == Some("turn") {
            "earlier".into()
        } else {
            live.turn.clone()
        };
        if let Some(mut link) = pending::DecisionLink::observed(req, ticket, &self.fault) {
            if fault == Some("collision") {
                link.native_ref = "0".repeat(64);
            }
            self.results.lock().map_err(|_| BUSY)?.insert(
                link.owner.clone(),
                StopRecord {
                    link,
                    turn,
                    reason,
                    native: matches!(req,ActionRequest::Steer{path,..} if path=="native"),
                },
            );
        }
        Ok(())
    }
}

// 调用者已冻结原生窗口及回合。只允许在提交派发标记后同步移交一次，禁止在锁内做外部 I/O。
#[allow(clippy::too_many_arguments)]
fn accept_stop(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    ticket: &runtime::DecisionTicket,
    req: &ActionRequest,
    t: &Target,
    p: &Progress,
    source: Option<&str>,
    selected: Option<&steer::Selected>,
    missed: &mut bool,
    consume: impl FnOnce(),
) -> Result<bool, StatusCode> {
    let (host, sid, token, action) = req.identity();
    let key = (ticket.device.as_str(), host, action);
    let (requested, op, kind) = match req {
        ActionRequest::Stop { turn, .. } => (turn, Operation::Stop, "stop"),
        ActionRequest::Steer { turn, .. } if selected.is_some() => {
            (turn, Operation::Steer, "steer")
        }
        _ => return Ok(false),
    };
    if !admit(
        ticket.form,
        op,
        ticket.scope == transport::binding(t, "", &[], false).0,
        ticket.allowed_ops.contains(&op),
    ) || !turn::can_stop(requested, Some(&t.turn), ticket.turn == t.turn)
        || t.host != host
        || t.device != ticket.device
        || t.listener != rt.epoch
        || t.pairing != ticket.pairing
        || ticket.view_id != outbox::view_id(t)
    {
        return Ok(false);
    }
    let consumed = rt
        .accept_turn(&st.store, missed, |c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            #[cfg(test)]
            rt.fixture.as_ref().unwrap().stop.entries.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
            if generation(&tx,host,&ticket.scope)?!=ticket.turn_epoch || !source_matches(&tx, t, p,source)? {
                return Ok(None);
            }
            let owns_lock = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agy_decision_locks WHERE device=?1 AND host=?2
             AND action=?3 AND scope=?4 AND object_key=?5 AND phase='reserved' AND kind=?6)",
                (
                    key.0,
                    host,
                    action,
                    &ticket.scope,
                    turn::object_key(requested),kind,
                ),
                |r| r.get::<_, bool>(0),
            )?;
            if !owns_lock
                || !pairing::device_valid_checked(
                    &tx,
                    cookie,
                    chrono::Utc::now().timestamp_millis(),
                )?
                || !tool_authorized(&tx)? || !rt.tool_granted(&tx,token)?
                || !ledger::granted(&tx,cookie,ticket.pairing as i64)?
                || rt.decision_ticket(sid, token).as_ref() != Ok(ticket)
                || !ledger::settle_decision_tx(&tx, key, "reserved", "dispatching", None, None)?
            {
                return Ok(None);
            }
            if let Some(x)=selected {
                if (!x.delivery.files.is_empty() && !attachment_allowed(rt)) || !x.freeze(&tx,t,action)? {return Ok(None)}
                if x.native {
                    tx.execute("UPDATE agy_lanes SET revision=revision+1 WHERE host=?1 AND scope=?2",(host,&ticket.scope))?;
                    tx.commit()?;
                    consume();
                    return Ok(Some(true))
                }
            }
            tx.execute(
                "INSERT INTO agy_stop_wait(device,host,action,scope,waiting_device,waiting_action,waiting_turn)
                 SELECT ?1,host,?3,scope,waiting_device,waiting_action,waiting_turn FROM agy_lanes
                 WHERE host=?2 AND scope=?4 AND (waiting_action IS NOT NULL OR waiting_turn IS NOT NULL)",
                (key.0,host,action,&ticket.scope),
            )?;
            // 包括原本已暂停、尚无等待回合的队列，停前签发的修订不可用于停后恢复。
            tx.execute("UPDATE agy_lanes SET revision=revision+1 WHERE host=?1 AND scope=?2 AND EXISTS(
                SELECT 1 FROM agy_outbox WHERE host=?1 AND scope=?2)",(host,&ticket.scope))?;
            // 停止前的空闲队首许可不能当成停止后的新确认，迟到 GET 也不得修改新许可。
            tx.execute(
                "UPDATE agy_relay SET resume_seq=NULL,resume_turn=NULL WHERE host=?1 AND scope=?2",
                (host,&ticket.scope),
            )?;
            tx.commit()?;
            consume();
            Ok(Some(true))
        })
        .map_err(|_| BUSY)?;
    Ok(consumed == Some(true))
}

// 结算仅撤销旧回合的自动接力资格。队首、暂停位和既有故障原因原样保留。
// 新回合等待或其他设备后来建立的等待不能被旧动作清除。
pub(super) fn release_wait(
    tx: &rusqlite::Transaction<'_>,
    key: ledger::ActionKey<'_>,
) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM agy_guided_queue WHERE (host,scope) IN (SELECT host,scope FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3)",key)?;
    // 事务内一次截取已存在的队列，含结果不明期间追加的项。确认之后的新项不在其中。
    tx.execute(
        "INSERT INTO agy_stopped_queue(host,scope,through_seq)
         SELECT a.host,a.scope,max(o.seq) FROM agy_actions a JOIN agy_outbox o USING(host,scope)
         WHERE a.device=?1 AND a.host=?2 AND a.action=?3 GROUP BY a.host,a.scope
         ON CONFLICT(host,scope) DO UPDATE SET through_seq=excluded.through_seq,
         granted_seq=NULL,granted_turn=NULL,granted_device=NULL,granted_action=NULL",
        key,
    )?;
    // A 的消息等待和用户后来启动的 T2 回合等待可以同时存在。只解除仍属 A 的部分。
    tx.execute(
        "UPDATE agy_lanes AS l SET waiting_device=NULL,waiting_action=NULL,revision=revision+1
         WHERE EXISTS(SELECT 1 FROM agy_stop_wait w WHERE w.device=?1 AND w.host=?2 AND w.action=?3
         AND w.host=l.host AND w.scope=l.scope AND w.waiting_device=l.waiting_device
         AND w.waiting_action=l.waiting_action)",
        key,
    )?;
    tx.execute(
        "DELETE FROM agy_predecessor AS p WHERE EXISTS(
         SELECT 1 FROM agy_stop_wait w JOIN agy_lanes l USING(host,scope)
         WHERE w.device=?1 AND w.host=?2 AND w.action=?3 AND w.host=p.host AND w.scope=p.scope
         AND w.waiting_turn=l.waiting_turn AND l.waiting_action IS NULL)",
        key,
    )?;
    tx.execute(
        "UPDATE agy_lanes AS l SET waiting_turn=NULL,revision=revision+1
         WHERE waiting_action IS NULL AND EXISTS(
         SELECT 1 FROM agy_stop_wait w WHERE w.device=?1 AND w.host=?2 AND w.action=?3
         AND w.host=l.host AND w.scope=l.scope AND w.waiting_turn=l.waiting_turn)",
        key,
    )?;
    tx.execute(
        "DELETE FROM agy_stop_wait WHERE device=?1 AND host=?2 AND action=?3",
        key,
    )?;
    Ok(())
}

pub(crate) fn settle(
    st: &RemoteState,
    key: ledger::ActionKey<'_>,
    link: Option<pending::DecisionLink>,
) -> Result<(), StatusCode> {
    settle_inner(st, key, link, false)
}
fn settle_inner(
    st: &RemoteState,
    key: ledger::ActionKey<'_>,
    link: Option<pending::DecisionLink>,
    immediate: bool,
) -> Result<(), StatusCode> {
    st.store
        .with(|c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            let phase = ledger::phase(&tx, key)?;
            if !matches!(phase.as_str(), "dispatching" | "accepted" | "unknown") {
                return Ok(());
            }
            let verified = link
                .as_ref()
                .map(|l| l.matches(&tx, key))
                .transpose()?
                .unwrap_or(false);
            if verified
                && ledger::settle_decision_tx(
                    &tx,
                    key,
                    &phase,
                    "applied",
                    link.as_ref().map(|l| l.native_ref.as_str()),
                    None,
                )?
            {
                tx.execute(
                    "INSERT INTO agy_turn_epoch(host,scope,generation)
                    SELECT host,scope,1 FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3
                    ON CONFLICT(host,scope) DO UPDATE SET generation=generation+1",
                    key,
                )?;
                if !steer::finish(&tx, key, immediate, &link.as_ref().unwrap().native_ref)? {
                    release_wait(&tx, key)?;
                }
            } else if phase != "unknown" {
                ledger::settle_decision_tx(
                    &tx,
                    key,
                    &phase,
                    "unknown",
                    None,
                    Some(if verified {
                        "referenceConflict"
                    } else {
                        "receiptDelayed"
                    }),
                )?;
            }
            tx.commit()
        })
        .map_err(|_| BUSY)
}

pub(crate) fn unsettled(
    c: &rusqlite::Connection,
    host: &str,
    scope: &str,
) -> rusqlite::Result<bool> {
    if ready(c, host, scope)? {
        return Ok(true);
    }
    c.query_row("SELECT EXISTS(SELECT 1 FROM agy_decision_locks WHERE host=?1 AND scope=?2 AND kind IN ('stop','steer') AND phase!='applied')",(host,scope),|r|r.get(0))
}
