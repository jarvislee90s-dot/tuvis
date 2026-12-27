//! 已明确授权的开发监听。不安装、不替用户决定。独占连接的任务只接收本次已审阅对象的决定。
use super::{
    auth, dispatch, ensure_visible, id, ledger, parse_session_id, ProcessForm, RemoteState, Runtime,
};
use crate::{
    database::dao::board_hidden,
    services::antigravity_control::{
        approval_bridge::{Delivery, Listener, Pending},
        approval_contract::Choice,
        approval_pending::{FileReview, Observation},
        approval_setup::{self, Grant},
        evidence::{
            operations::{evaluate, Purpose, TargetFacts},
            Target,
        },
        transport, Operation,
    },
    session::{AgentType, SessionStatus},
};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, watch};

type Result<T> = std::result::Result<T, &'static str>;
const STALE: &str = "approval_stale";
const CLOSED: &str = "approval_disconnected";
const BUSY: &str = "approval_busy";
const MISSING: &str = "pre_tool_use_not_waiting";

#[derive(Default)]
pub(in crate::remote) struct Hub {
    started: AtomicBool,
    stop: tokio::sync::Notify,
    slots: Mutex<HashMap<String, Slot>>,
    // 仅保留本代最近一次能归属到原窗的阻断。不含原始请求或参数，不能用于签票或派发。
    refusal: Mutex<Option<Arc<Refusal>>>,
}
struct Refusal {
    grant: Weak<Grant>,
    owner: Owner,
    sid: String,
    target: Target,
    expires_at: Instant,
    reason: &'static str,
}
struct Slot {
    grant: Arc<Grant>,
    connection: u64,
    expires_at: Instant,
    tx: mpsc::Sender<Request>,
}

#[derive(Clone)]
pub(in crate::remote) struct Review {
    pub file: FileReview,
    pub approve: bool,
    pub reject: bool,
    pub expires_at: Instant,
    pub object: String,
    pub revision: String,
    pub scope: String,
    pub view: String,
    pub turn: String,
    pub pairing: u64,
    connection: u64,
}

/// 只接收由远程路由核实的当前请求。原始参数和连接号不反序列化、不作为查询凭据。
pub(in crate::remote) struct Click {
    pub review: Review,
    pub action_id: String,
    pub choice: Choice,
    pub request_digest: String,
    pub token_digest: String,
}
enum Request {
    Read(oneshot::Sender<Result<Review>>),
    Decide(Box<Click>, oneshot::Sender<Result<Delivery>>),
}
impl Request {
    fn refuse(self, reason: &'static str) {
        match self {
            Self::Read(reply) => {
                let _ = reply.send(Err(reason));
            }
            Self::Decide(_, reply) => {
                let _ = reply.send(Err(reason));
            }
        }
    }
}

impl Hub {
    // 复核签票时连接和授权仍在同一代。此处只查当前槽，不向原窗等待或写入。
    pub(super) fn still_waiting(&self, sid: &str, review: &Review) -> bool {
        self.slots.lock().is_ok_and(|slots| {
            slots.get(sid).is_some_and(|slot| {
                slot.connection == review.connection
                    && slot.grant.valid()
                    && slot.expires_at == review.expires_at
                    && Instant::now() < slot.expires_at
            })
        })
    }

    pub(super) fn stop(&self) {
        self.stop.notify_one();
        self.refusal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
    fn sender(&self, device: &str, host: &str, sid: &str) -> Result<mpsc::Sender<Request>> {
        let slots = self.slots.lock().map_err(|_| BUSY)?;
        let s = slots.get(sid).ok_or(MISSING)?;
        if !s.grant.valid()
            || s.grant.host_id != host
            || s.grant.device_id != device
            || Instant::now() >= s.expires_at
        {
            return Err(STALE);
        }
        Ok(s.tx.clone())
    }
    async fn reason(&self, device: &str, host: &str, sid: &str) -> Option<&'static str> {
        let saved = self.refusal.lock().ok()?.clone()?;
        let grant = saved.grant.upgrade()?;
        if saved.sid != sid
            || grant.device_id != device
            || grant.host_id != host
            || !grant.valid()
            || Instant::now() >= saved.expires_at
        {
            return None;
        }
        let call = Call {
            grant,
            owner: saved.owner.clone(),
        };
        let current = call.target(saved.target.peer.root.clone()).await;
        let same = current.as_ref().is_ok_and(|(id, t)| {
            id == sid
                && saved.target.same_or_refreshed(t)
                && matches!(
                    t.peer.facts.window.refusal,
                    None | Some("window_busy" | "decision_pending")
                )
        });
        let st = call.owner.state.upgrade()?;
        let rt = call.owner.runtime.upgrade()?;
        let allowed = same
            && rt
                .accept(&st.store, |c| {
                    Ok(
                        (call.grant.authorized(c) && !board_hidden::is_hidden_conn(c, sid)?)
                            .then_some(()),
                    )
                })
                .ok()
                .flatten()
                .is_some();
        let mut latest = self.refusal.lock().ok()?;
        if !latest
            .as_ref()
            .is_some_and(|entry| Arc::ptr_eq(entry, &saved))
        {
            return None;
        }
        if !allowed || !call.grant.valid() || Instant::now() >= saved.expires_at {
            latest.take();
            return None;
        }
        Some(saved.reason)
    }
    /// 已认证的原始 device cookie、host 和 session 来自现有远程配对门。每次读重新核实。
    pub(in crate::remote) async fn review(
        &self,
        device: &str,
        host: &str,
        sid: &str,
    ) -> Result<Review> {
        let (tx, rx) = oneshot::channel();
        let sender = match self.sender(device, host, sid) {
            Err(MISSING) => {
                let reason = self.reason(device, host, sid).await;
                // 慢观察期间已出现新的等待时，以真实连接为准，拒因不能覆盖它。
                self.sender(device, host, sid).map_err(|err| {
                    if err == MISSING {
                        reason.unwrap_or(MISSING)
                    } else {
                        err
                    }
                })?
            }
            other => other?,
        };
        sender.try_send(Request::Read(tx)).map_err(|_| BUSY)?;
        rx.await.map_err(|_| CLOSED)?
    }
    /// 丢失返回值时只能按原 actionId 查询。断开 HTTP 不取消已由原生连接任务接手的动作。
    pub(in crate::remote) async fn decide(
        &self,
        device: &str,
        host: &str,
        sid: &str,
        click: Click,
    ) -> Result<Delivery> {
        if !id(&click.action_id)
            || ![&click.token_digest, &click.request_digest]
                .iter()
                .all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(STALE);
        }
        let (tx, rx) = oneshot::channel();
        self.sender(device, host, sid)?
            .try_send(Request::Decide(Box::new(click), tx))
            .map_err(|_| BUSY)?;
        rx.await.map_err(|_| "approval_unknown")?
    }
}

pub(super) fn start(st: &Arc<RemoteState>, rt: &Arc<Runtime>) {
    if rt.pretool.started.swap(true, Ordering::AcqRel) {
        return;
    }
    let owner = Owner {
        state: Arc::downgrade(st),
        runtime: Arc::downgrade(rt),
    };
    tokio::spawn(async move {
        let mut watch = approval_setup::subscribe();
        while owner.current() {
            let grant = watch.borrow_and_update().clone();
            if let Some(grant) = grant.filter(|g| g.valid()) {
                serve(&owner, &mut watch, grant).await;
            } else {
                tokio::select! {
                    _=owner.closed()=>return,
                    result=watch.changed()=>if result.is_err(){return;}
                }
            }
        }
    });
}
#[derive(Clone)]
struct Owner {
    state: Weak<RemoteState>,
    runtime: Weak<Runtime>,
}
impl Owner {
    fn current(&self) -> bool {
        self.state.strong_count() > 0
            && self
                .runtime
                .upgrade()
                .is_some_and(|rt| rt.current().is_ok())
    }
    async fn closed(&self) {
        while self.current() {
            let Some(rt) = self.runtime.upgrade() else {
                break;
            };
            tokio::select! {
                _=rt.pretool.stop.notified()=>return,
                _=tokio::time::sleep(Duration::from_millis(200))=>()
            }
        }
    }
}
async fn serve(owner: &Owner, watch: &mut watch::Receiver<Option<Arc<Grant>>>, grant: Arc<Grant>) {
    // 同一进程换监听时，等退役一代释放同级程序的唯一端点；不持有服务器槽或数据库。
    static ENDPOINT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let _endpoint = tokio::select! {biased;
        _=owner.closed()=>return,
        _=watch.changed()=>return,
        permit=ENDPOINT.acquire()=>match permit{Ok(p)=>p,Err(_)=>return},
    };
    if !owner.current() || !grant.valid() {
        return;
    }
    let Some(mut listener) = Listener::bind() else {
        approval_setup::invalidate(&grant);
        log::warn!(target:"tuvis::pretool","approval_ipc_unavailable");
        return;
    };
    let mut workers = tokio::task::JoinSet::new();
    let accept = async {
        loop {
            while workers.try_join_next().is_some() {}
            if workers.len() >= 4 {
                workers.join_next().await;
                continue;
            }
            match listener.accept().await {
                Ok(pending) if grant.valid() && owner.current() => {
                    let call = Call {
                        owner: owner.clone(),
                        grant: grant.clone(),
                    };
                    workers.spawn(async move {
                        let deadline = pending.expires_at();
                        let result = tokio::time::timeout_at(deadline.into(), call.wait(pending))
                            .await
                            .unwrap_or(Err("approval_expired"));
                        if let Err(reason) = result {
                            log::info!(target:"tuvis::pretool","{reason}");
                        }
                    });
                }
                Ok(_) => break,
                Err("approval_ipc_unavailable") => {
                    approval_setup::invalidate(&grant);
                    break;
                }
                Err(reason) => log::info!(target:"tuvis::pretool","{reason}"),
            }
        }
    };
    tokio::select! {biased;
        _=owner.closed()=>(),
        _=watch.changed()=>(),
        _=accept=>()
    }
    drop(listener);
    workers.shutdown().await;
}

struct Call {
    owner: Owner,
    grant: Arc<Grant>,
}
struct Published<'a> {
    call: &'a Call,
    sid: String,
    connection: u64,
}
impl Drop for Published<'_> {
    fn drop(&mut self) {
        if let Some(rt) = self.call.owner.runtime.upgrade() {
            if let Ok(mut slots) = rt.pretool.slots.lock() {
                if slots.get(&self.sid).is_some_and(|s| {
                    s.connection == self.connection && Arc::ptr_eq(&s.grant, &self.call.grant)
                }) {
                    slots.remove(&self.sid);
                }
            }
        }
    }
}
impl Call {
    async fn observe(&self, pending: &Pending) -> Result<(String, Observation)> {
        if !self.grant.valid() || !pending.connected() {
            return Err(CLOSED);
        }
        if pending.request().workspace.as_os_str() != self.grant.workspace.as_os_str()
            || pending.request().data_dir.as_os_str() != self.grant.data_dir.as_os_str()
            || std::ffi::OsStr::new(&pending.request().args.path) != self.grant.file.as_os_str()
        {
            return Err("approval_file");
        }
        let (sid, target) = self.target(pending.request().root.clone()).await?;
        match Observation::collect(target.clone(), &self.grant, pending).await {
            Ok(obs) => Ok((sid, obs)),
            Err(reason) => {
                // 仅在已核实父链、授权根、唯一原窗和正式输入后，才可将少数可恢复拒因关联给该设备。
                let public = match reason {
                    "approval_test_restart_required" => Some(reason),
                    "approval_step_missing" | "approval_plan_missing" => {
                        Some("approval_record_missing")
                    }
                    _ => None,
                };
                if let (Some(code), Some(rt)) = (public, self.owner.runtime.upgrade()) {
                    if self.grant.valid() && pending.connected() && rt.current().is_ok() {
                        let mut saved = rt.pretool.refusal.lock().map_err(|_| BUSY)?;
                        if !rt
                            .pretool
                            .slots
                            .lock()
                            .map_err(|_| BUSY)?
                            .contains_key(&sid)
                        {
                            *saved = Some(Arc::new(Refusal {
                                grant: Arc::downgrade(&self.grant),
                                owner: self.owner.clone(),
                                sid,
                                target,
                                expires_at: pending.expires_at(),
                                reason: code,
                            }));
                        }
                    }
                }
                Err(reason)
            }
        }
    }

    async fn target(&self, root: String) -> Result<(String, Target)> {
        let grant = self.grant.clone();
        let owner = self.owner.clone();
        tokio::task::spawn_blocking(move || {
            let st = owner.state.upgrade().ok_or(CLOSED)?;
            let rt = owner.runtime.upgrade().ok_or(CLOSED)?;
            let snapshot = st.forced_session_snapshot();
            if snapshot.degraded {
                return Err("scan_incomplete");
            }
            let mut cards = snapshot.data.sessions.iter().filter(|s| {
                s.agent_type == AgentType::Antigravity
                    && s.form == ProcessForm::Cli
                    && parse_session_id(&s.id).is_some_and(|(form, _, pid, r)| {
                        form == ProcessForm::Cli && pid == s.pid && r == root
                    })
            });
            let card = cards.next().ok_or("root_changed")?;
            if cards.next().is_some() {
                return Err("multiple_owners");
            }
            if card.active_subagent_count != 0
                || card.pending_object_id.is_some()
                || !matches!(
                    card.status,
                    SessionStatus::Thinking | SessionStatus::Processing | SessionStatus::Waiting
                )
                || std::path::Path::new(&card.project_path).as_os_str()
                    != grant.workspace.as_os_str()
            {
                return Err("approval_turn_changed");
            }
            let sid = &card.id;
            let (device, pairing) =
                auth(&st, &rt, &grant.device_id, &grant.host_id, sid).map_err(|_| STALE)?;
            ensure_visible(&st, sid).map_err(|_| STALE)?;
            if device != grant.device_key || !st.store.with(|c| grant.authorized(c)) {
                return Err(STALE);
            }
            let mut t = dispatch::observe_target(card)?;
            if t.peer.view.pid != card.pid
                || t.peer.root != root
                || !parse_session_id(sid).is_some_and(|(_, generation, _, _)| {
                    generation == crate::monitor::hook_listener::view::seconds(t.peer.view.born)
                })
            {
                return Err("root_changed");
            }
            t.host = grant.host_id.clone();
            t.device = device;
            t.pairing = pairing;
            t.listener = rt.epoch;
            Ok((sid.clone(), t))
        })
        .await
        .map_err(|_| "worker_failed")?
    }

    fn gate<T>(
        &self,
        sid: &str,
        obs: &Observation,
        apply: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<Option<T>>,
    ) -> Result<T> {
        let st = self.owner.state.upgrade().ok_or(CLOSED)?;
        let rt = self.owner.runtime.upgrade().ok_or(CLOSED)?;
        let _gate = transport::lock_launch_gate();
        rt.accept(&st.store, |c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            if !self.grant.authorized(&tx)
                || board_hidden::is_hidden_conn(&tx, sid)?
                || obs.target.host != self.grant.host_id
                || obs.target.device != self.grant.device_key
                || obs.target.listener != rt.epoch
                || !ledger::granted(&tx, &self.grant.device_id, obs.target.pairing as i64)?
                || Instant::now() >= obs.expires_at
            {
                return Ok(None);
            }
            let value = apply(&tx)?;
            if value.is_some() && Instant::now() < obs.expires_at {
                tx.commit()?;
                Ok(value)
            } else {
                Ok(None)
            }
        })
        .map_err(|_| BUSY)?
        .ok_or(STALE)
    }

    fn issue(
        &self,
        sid: &str,
        first: &Observation,
        now: &Observation,
        pending: &Pending,
    ) -> Result<Review> {
        let allow = |choice| {
            let op = match choice {
                Choice::ApproveOnce => Operation::Approve,
                Choice::RejectOnce => Operation::Reject,
            };
            let proof = now.assess(first, &self.grant, pending, choice);
            let facts = TargetFacts {
                paired: now.target.pairing > 0,
                enabled: self.grant.valid(),
                config_error: None,
                target_error: proof.err(),
                channel: pending.connected(),
                authorized: now.target.device == self.grant.device_key,
                pending: false,
                busy: None,
                ticket: false,
            };
            evaluate(&facts, op, Purpose::Issue, &now.object).ready()
        };
        let approve = allow(Choice::ApproveOnce);
        let reject = allow(Choice::RejectOnce);
        if !approve && !reject {
            return Err("contract_unknown");
        }
        self.gate(sid, now, |tx| {
            let locked: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agy_decision_locks
                 WHERE host=?1 AND scope=?2 AND object_key=?3)",
                (&now.target.host, &now.scope, &now.object),
                |r| r.get(0),
            )?;
            Ok((!locked).then_some(()))
        })?;
        Ok(Review {
            file: now.review.clone(),
            object: now.object.clone(),
            revision: now.revision.clone(),
            scope: now.scope.clone(),
            turn: now.target.turn.clone(),
            pairing: now.target.pairing,
            connection: now.connection,
            expires_at: now.expires_at,
            approve,
            reject,
            view: ledger::digest(
                "pretool-view",
                &[
                    &now.object,
                    &now.scope,
                    &now.revision,
                    &self.grant.revision,
                    &now.connection.to_string(),
                    sid,
                ],
            ),
        })
    }

    async fn wait(&self, pending: Pending) -> Result<()> {
        let (sid, first) = self.observe(&pending).await?;
        let review = self.issue(&sid, &first, &first, &pending)?;
        let (tx, mut rx) = mpsc::channel(2);
        {
            let rt = self.owner.runtime.upgrade().ok_or(CLOSED)?;
            let mut saved = rt.pretool.refusal.lock().map_err(|_| BUSY)?;
            let mut slots = rt.pretool.slots.lock().map_err(|_| BUSY)?;
            if slots.contains_key(&sid) {
                return Err("approval_duplicate");
            }
            saved.take();
            slots.insert(
                sid.clone(),
                Slot {
                    grant: self.grant.clone(),
                    connection: first.connection,
                    expires_at: first.expires_at,
                    tx,
                },
            );
        }
        let _published = Published {
            call: self,
            sid: sid.clone(),
            connection: first.connection,
        };
        loop {
            let request = tokio::select! {
                _=tokio::time::sleep(Duration::from_millis(200))=>{
                    if !self.grant.valid() || !pending.connected(){return Err(CLOSED);}
                    continue;
                }
                msg=rx.recv()=>msg.ok_or(CLOSED)?,
            };
            if let Request::Decide(click, _) = &request {
                if click.review.connection != first.connection
                    || click.review.view != review.view
                    || click.review.expires_at != review.expires_at
                    || click.review.revision != review.revision
                    || click.review.object != review.object
                    || click.review.scope != review.scope
                    || click.review.turn != review.turn
                    || click.review.pairing != review.pairing
                    || click.review.approve != review.approve
                    || click.review.reject != review.reject
                {
                    request.refuse(STALE);
                    continue;
                }
            }
            let now = match self.observe(&pending).await {
                Ok((session, now)) if session == sid => now,
                otherwise => {
                    let reason = otherwise.err().unwrap_or(STALE);
                    request.refuse(reason);
                    return Err(reason);
                }
            };
            match request {
                Request::Read(reply) => {
                    let result = self.issue(&sid, &first, &now, &pending);
                    let status = result.as_ref().map(|_| ()).map_err(|reason| *reason);
                    let _ = reply.send(result);
                    status?;
                }
                Request::Decide(click, reply) => {
                    let choice = click.choice;
                    let admission =
                        now.assess(&first, &self.grant, &pending, choice)
                            .and_then(|n3| {
                                self.register(&sid, &now, *click).map(|row| {
                                    (
                                        n3,
                                        Registration {
                                            row: Some(row),
                                            attempted: false,
                                        },
                                    )
                                })
                            });
                    let (n3, mut registration) = match admission {
                        Ok(admitted) => admitted,
                        Err(reason) => {
                            let _ = reply.send(Err(reason));
                            return Err(reason);
                        }
                    };
                    // 事务提交后，本任务不再接收任何新命令。应答丢失时依原动作核对。
                    #[cfg(all(feature = "agy-r6-harness", target_os = "macos"))]
                    crate::r6_harness::pretool::registered().await;
                    let result = if self.grant.valid() && self.owner.current() {
                        // 从这里起可能写出。只有实际传输返回 NotSent 才能撤去对象锁。
                        registration.attempted = true;
                        now.deliver(&self.grant, pending, choice, n3).await
                    } else {
                        Delivery::NotSent
                    };
                    #[cfg(all(feature = "agy-r6-harness", target_os = "macos"))]
                    crate::r6_harness::pretool::before_settlement().await;
                    let settled = registration.finish(result).await;
                    let _ = reply.send(settled);
                    return Ok(());
                }
            }
        }
    }

    fn register(&self, sid: &str, obs: &Observation, click: Click) -> Result<ledger::NewAction> {
        let (kind, op, allowed) = match click.choice {
            Choice::ApproveOnce => ("approve", Operation::Approve, click.review.approve),
            Choice::RejectOnce => ("reject", Operation::Reject, click.review.reject),
        };
        let facts = TargetFacts {
            paired: obs.target.pairing > 0,
            enabled: self.grant.valid(),
            config_error: None,
            target_error: None,
            channel: allowed,
            authorized: obs.target.device == self.grant.device_key,
            pending: false,
            busy: None,
            ticket: click.review.connection == obs.connection,
        };
        for p in [Purpose::Register, Purpose::Effect] {
            let result = evaluate(&facts, op, p, &click.review.view);
            if !result.ready() {
                return Err(result.reason_code);
            }
        }
        let row = ledger::NewAction {
            device: obs.target.device.clone(),
            device_name: String::new(),
            host: obs.target.host.clone(),
            action: click.action_id,
            session: sid.to_owned(),
            scope: obs.scope.clone(),
            view: click.review.view,
            kind: kind.to_owned(),
            fingerprint: click.request_digest,
            phase: "reserved".into(),
            created_ms: chrono::Utc::now().timestamp_millis(),
        };
        self.gate(sid, obs, |tx| {
            if ledger::reserve_decision_tx(tx,&row,&obs.object)? != ledger::Reservation::Fresh{
                return Ok(None);
            }
            let key=(row.device.as_str(),row.host.as_str(),row.action.as_str());
            ledger::checked(tx.execute(
                "INSERT INTO agy_http_actions(device,host,action,request_digest,token_digest,pairing)
                 VALUES(?1,?2,?3,?4,?5,?6)",
                (key.0,key.1,key.2,&row.fingerprint,&click.token_digest,obs.target.pairing as i64),
            )?)?;
            Ok(ledger::settle_decision_tx(tx,key,"reserved","dispatching",None,None)?.then_some(()))
        })?;
        Ok(row)
    }
}

// 进程内取消可区分「已登记、还未调用传输」与「已可能写出」。崩溃恢复一律按账本保守核对。
struct Registration {
    row: Option<ledger::NewAction>,
    attempted: bool,
}
impl Registration {
    async fn finish(mut self, delivery: Delivery) -> Result<Delivery> {
        let row = self.row.take().ok_or("approval_unknown")?;
        tokio::task::spawn_blocking(move || settle(&row, delivery))
            .await
            .map_err(|_| "approval_unknown")?
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(row) = self.row.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let delivery = if self.attempted {
                    Delivery::Unknown
                } else {
                    Delivery::NotSent
                };
                handle.spawn_blocking(move || settle(&row, delivery));
            }
        }
    }
}

fn settle(row: &ledger::NewAction, delivery: Delivery) -> Result<Delivery> {
    let (phase, reason) = match delivery {
        Delivery::Forwarded => ("accepted", "approvalForwarded"),
        Delivery::NotSent => ("notSent", "approvalNotSent"),
        Delivery::Unknown => ("unknown", "approvalUnknown"),
    };
    let c = crate::database::connection::DB
        .lock()
        .map_err(|_| "approval_unknown")?;
    let tx = c.unchecked_transaction().map_err(|_| "approval_unknown")?;
    let key = (row.device.as_str(), row.host.as_str(), row.action.as_str());
    if !ledger::settle_decision_tx(&tx, key, "dispatching", phase, None, Some(reason))
        .map_err(|_| "approval_unknown")?
    {
        return Err("approval_unknown");
    }
    tx.commit().map_err(|_| "approval_unknown")?;
    Ok(delivery)
}

// 复用 PC 的原请求核对分支，业务层故障实验不构造 HTTP 票或替换授权。
#[cfg(all(feature = "agy-r6-harness", target_os = "macos"))]
pub(in crate::remote) fn shadow_read(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
    click: &Click,
) -> Result<String> {
    let (device, pairing) = auth(st, rt, cookie, host, sid).map_err(|_| STALE)?;
    ensure_visible(st, sid).map_err(|_| STALE)?;
    dispatch::stored(
        st,
        &device,
        host,
        sid,
        &click.action_id,
        pairing,
        Some((&click.request_digest, &click.token_digest, None)),
    )
    .map_err(|_| STALE)?
    .map(|receipt| receipt.state)
    .ok_or(MISSING)
}
