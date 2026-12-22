pub(super) mod relay;
mod steer;
pub(crate) mod turn_stop;
use crate::services::antigravity_control::queue::Progress;
pub(super) fn has_provider(rt: &Runtime) -> bool {
    provider(rt).is_some()
}
use super::*;
use crate::services::antigravity_control::{evidence::Target, receipt, transport};
use rusqlite::OptionalExtension;

// 控制必须有明确的启用记录，缺行时不能套用旧设置的默认启用规则。
pub(super) fn tool_authorized(c: &rusqlite::Connection) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_tools WHERE id='antigravity' AND enabled=1)",
        [],
        |r| r.get(0),
    )
}
pub(super) fn can_control(st: &RemoteState) -> Result<bool, StatusCode> {
    Ok(api::tool_enabled(st, "antigravity") && st.store.with(tool_authorized).map_err(|_| BUSY)?)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Read,
    Stop,
    // 忙碌但有独立排队资格时，允许查看、追加、暂停等本地操作。
    Local,
    // 认领前的只读核对，临时不可用不能写成持久的目标变化。
    Background,
    // 认领和原生效果前必须可直接输入。
    Effect,
}

fn observe(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
    purpose: Purpose,
) -> Result<Option<Target>, StatusCode> {
    let identity = auth(st, rt, cookie, host, sid)?;
    let (form, generation, pid, root) = parse_session_id(sid).ok_or(BAD)?;
    let snapshot = st.forced_session_snapshot();
    if purpose == Purpose::Background && snapshot.degraded {
        return Err(BUSY);
    }
    if snapshot.degraded || (st.board_hidden_ids)().iter().any(|s| s == sid) {
        return Err(STALE);
    }
    let mut matching = snapshot
        .data
        .sessions
        .iter()
        .filter(|s| s.agent_type == AgentType::Antigravity && s.form == form && s.id == sid);
    let card = matching.next().ok_or(STALE)?;
    if card.id != sid || card.pid != pid || matching.next().is_some() {
        return Err(STALE);
    }
    if let Some(endpoint) = observation_provider(rt) {
        if purpose == Purpose::Background && card.status_uncertain == Some(true) {
            return Err(BUSY);
        }
        let mut t = endpoint.observe(pid)?;
        if t.op != crate::services::antigravity_control::Operation::Send || t.object.is_some() {
            return Err(STALE);
        }
        let idle =
            card.status == crate::session::SessionStatus::Idle && card.active_subagent_count == 0;
        let allowed = match purpose {
            Purpose::Read | Purpose::Background => true,
            Purpose::Stop => {
                card.status == crate::session::SessionStatus::Processing
                    && card.active_subagent_count == 0
            }
            Purpose::Local => {
                idle || (matches!(
                    card.status,
                    crate::session::SessionStatus::Processing | crate::session::SessionStatus::Idle
                ) && endpoint.queue_state(&t)? == Some(true))
            }
            Purpose::Effect => idle,
        };
        if !allowed
            || form != ProcessForm::Cli
            || t.peer.view.pid != pid
            || crate::monitor::hook_listener::view::seconds(t.peer.view.born) != generation
            || t.peer.root != root
            || t.peer.cwd != std::path::Path::new(&card.project_path)
            || card.status_uncertain == Some(true)
            || !t.peer.accepts_order(t.order)
        {
            return Err(STALE);
        }
        t.host = host.into();
        t.device = identity.0.clone();
        t.pairing = identity.1;
        t.listener = rt.epoch;
        t.settings = endpoint.settings(&t);
        if auth(st, rt, cookie, host, sid)? != identity {
            return Err(STALE);
        }
        if matches!(purpose, Purpose::Local | Purpose::Effect) && !can_control(st)? {
            rt.invalidate_tickets(None);
            return Ok(None);
        }
        return Ok(Some(t));
    }
    let live = match form {
        ProcessForm::App => crate::services::antigravity_remote::live_app(pid, generation),
        ProcessForm::Cli => api::antigravity::cli_view(pid, generation).is_some_and(|v| {
            v.pid == pid
                && v.frame.generation_ts == Some(generation as i64)
                && v.frame.conversation_id == root
        }),
    };
    if !live || auth(st, rt, cookie, host, sid)? != identity {
        return Err(STALE);
    }
    Ok(None)
}

pub(super) fn outbox_target(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
) -> Result<Target, ActionError> {
    let endpoint = provider(rt)
        .filter(|e| e.queue_proven())
        .ok_or(ActionError::ReadOnly)?;
    let t = observe(st, rt, cookie, host, sid, Purpose::Local)?.ok_or(ActionError::ReadOnly)?;
    endpoint.queue_state(&t)?.ok_or(ActionError::ReadOnly)?;
    Ok(t)
}

#[cfg(test)]
fn matching_pending<'a>(
    rt: &'a Runtime,
    t: &Target,
) -> Result<Option<std::sync::MutexGuard<'a, Option<wire::Pending>>>, StatusCode> {
    rt.pending_fixture
        .as_ref()
        .filter(|p| {
            p.form == ProcessForm::Cli
                && p.turn == t.turn
                && p.scope == transport::binding(t, "", &[], false).0
        })
        .map(|p| p.pending.lock().map_err(|_| BUSY))
        .transpose()
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DecisionTarget {
    Cli(Target),
    App(crate::services::antigravity_control::app::AppTarget, u64),
}
#[cfg(test)]
impl DecisionTarget {
    pub(super) fn identity(&self) -> (String, String, String) {
        match self {
            Self::Cli(t) => (
                transport::binding(t, "", &[], false).0,
                outbox::view_id(t),
                t.turn.clone(),
            ),
            Self::App(t, _) => (t.scope_key(), t.view_id(), t.turn.clone()),
        }
    }
}

#[cfg(test)]
pub(super) fn decision_target(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
    mode: bool,
) -> Result<DecisionTarget, StatusCode> {
    if parse_session_id(sid).ok_or(BAD)?.0 == ProcessForm::App {
        let f = rt.app_fixture.as_ref().ok_or(STALE)?;
        let revision = f.board.lock().map_err(|_| BUSY)?.revision();
        let (t, _, _) = observe_app(st, rt, cookie, host, sid)?.ok_or(STALE)?;
        if f.board.lock().map_err(|_| BUSY)?.revision() != revision {
            return Err(STALE);
        }
        return Ok(DecisionTarget::App(t, revision));
    }
    if rt.fixture.is_none() {
        return Err(STALE);
    }
    observe(
        st,
        rt,
        cookie,
        host,
        sid,
        if mode { Purpose::Effect } else { Purpose::Read },
    )?
    .ok_or(STALE)
    .map(DecisionTarget::Cli)
}

#[cfg(test)]
pub(super) fn lock_decision_target<'a>(
    rt: &'a Runtime,
    expected: &DecisionTarget,
    mode: bool,
) -> Result<Box<dyn Guard + 'a>, StatusCode> {
    let t = match expected {
        DecisionTarget::Cli(t) => t,
        DecisionTarget::App(t, revision) => {
            let f = rt.app_fixture.as_ref().ok_or(STALE)?;
            let board = f.board.lock().map_err(|_| BUSY)?;
            let target = f.target.lock().map_err(|_| BUSY)?;
            let metadata = f.metadata.lock().map_err(|_| BUSY)?;
            let mut live = target.clone();
            live.device = t.device.clone();
            live.pairing = t.pairing;
            live.listener = t.listener;
            if board.revision() != *revision
                || live != *t
                || !crate::services::antigravity_control::app::verify_metadata(
                    &metadata,
                    &target,
                    &f.original,
                )
            {
                return Err(STALE);
            }
            return Ok(Box::new((board, target, metadata)));
        }
    };
    let f = rt.fixture.as_ref().ok_or(STALE)?;
    let (mut live, views) = f.lock_view(t.peer.view.pid)?;
    live.host = t.host.clone();
    live.device = t.device.clone();
    live.pairing = t.pairing;
    live.listener = t.listener;
    if live != *t {
        return Err(STALE);
    }
    if !mode {
        let progress = f.progress.lock().map_err(|_| BUSY)?;
        if progress.disconnected {
            return Err(STALE);
        }
        return Ok(Box::new((views, progress)));
    }
    let busy = f.busy.lock().map_err(|_| BUSY)?;
    let child = f.child.lock().map_err(|_| BUSY)?;
    let progress = f.progress.lock().map_err(|_| BUSY)?;
    if *busy || *child || progress.pending || progress.running_child || progress.disconnected {
        return Err(STALE);
    }
    Ok(Box::new((views, busy, child, progress)))
}

pub(super) fn view(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
) -> Result<ControlView, StatusCode> {
    let form = parse_session_id(sid).ok_or(BAD)?.0;
    #[cfg(test)]
    if rt.decisions_only && !decision_dispatch::has_any_provider(rt) {
        // 空视图也要核对原卡。decision_target 先要求对应观察夹具，不能回落到真实进程。
        auth(st, rt, cookie, host, sid)?;
        decision_target(st, rt, cookie, host, sid, false)?;
        return Ok(ControlView::readonly(host, sid, form));
    }
    if form == ProcessForm::App {
        return view_app(st, rt, cookie, host, sid);
    }
    let mut v = ControlView::readonly(host, sid, form);
    // 无 Send 提供者但存在独立决定/模式提供者时，仍可独立获取待办/模式视图（无需 Send 资格）。
    #[cfg(test)]
    if rt.decisions_only || (provider(rt).is_none() && decision_dispatch::has_any_provider(rt)) {
        let _ = decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
        return Ok(v);
    }
    let target = match observe(st, rt, cookie, host, sid, Purpose::Local) {
        #[cfg(test)]
        Err(STALE) if turn_stop::available(rt) => {
            decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
            return if v.pending.is_some() || v.allowed.contains(&"stop") {
                Ok(v)
            } else {
                Err(STALE)
            };
        }
        #[cfg(test)]
        Err(STALE) if rt.pending_fixture.is_some() && provider(rt).is_some() => {
            // 无普通输入资格时独立核验原窗，绝不从只读观察签发发送票。
            let t = observe(st, rt, cookie, host, sid, Purpose::Read)?.ok_or(STALE)?;
            if !matching_pending(rt, &t)?.is_some_and(|p| p.is_some()) {
                return Err(STALE);
            }
            v.view_id = Some(outbox::view_id(&t));
            v.turn = Some(t.turn.clone());
            decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
            return if v.pending.is_some() {
                Ok(v)
            } else {
                Err(STALE)
            };
        }
        result => result?,
    };
    if let Some(t) = target {
        v.turn = Some(t.turn.clone());
        let queue = provider(rt).ok_or(STALE)?.queue_state(&t)?;
        let scope = transport::binding(&t, "", &[], false).0;
        let (generation, pending_turn, enqueue) = st
            .store
            .with(|c| {
                let generation = turn_stop::generation(c, host, &scope)?;
                let pending = turn_stop::unsettled(c, host, &scope)?;
                let enqueue = turn_stop::can_add(c, &t, queue == Some(true), pending)?;
                Ok::<_, rusqlite::Error>((generation, pending, enqueue))
            })
            .map_err(|_| BUSY)?;
        let attach = !pending_turn && attachment_allowed(rt);
        let token =
            rt.issue_message_ticket(sid, t.clone(), queue.is_some(), attach, generation, enqueue)?;
        v.binding = Some(token);
        if !pending_turn {
            v.allowed.push("send");
        }
        v.phase = "idle";
        v.reason = None;
        if let Some(running) = queue {
            v.allowed
                .push(if enqueue { "queue" } else { "manageQueue" });
            if running {
                v.phase = "busy";
                v.allowed.retain(|x| *x != "send");
            }
            let page = outbox::page(st, &t, sid, None)?;
            if page.waiting || page.paused || page.reason.is_some() || !page.items.is_empty() {
                v.allowed.retain(|op| *op != "send")
            }
            if page.can_resume && page.reason.is_some() {
                rt.bind_resume(v.binding.as_deref().ok_or(STALE)?, &page.revision)?;
            }
            v.outbox = Some(page);
        } else {
            let scope = transport::binding(&t, "", &[], false).0;
            if st
                .store
                .with(|c| outbox::blocked(c, host, &scope))
                .map_err(|_| BUSY)?
            {
                v.allowed.retain(|op| *op != "send");
            }
        }
        if attach {
            v.allowed.push("attach");
        }
        v.view_id = Some(outbox::view_id(&t));
        if auth(st, rt, cookie, host, sid)? != (t.device.clone(), t.pairing) {
            return Err(DENIED);
        }
    }
    if decision_dispatch::has_any_provider(rt) {
        let _ = decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
    }
    Ok(v)
}

// 查询只读原动作。未过首次提交点的派发者独占结算权。
pub(super) fn stored(
    st: &RemoteState,
    actor: &str,
    host: &str,
    sid: &str,
    action: &str,
    paired: u64,
    request: Option<(&str, &str, Option<String>)>,
) -> Result<Option<Receipt>, StatusCode> {
    // 主动作、首段和源行必须来自同一 SQLite 快照。
    let row=st.store.with(|c|c.query_row(
        "SELECT a.session,a.phase,h.request_digest,h.token_digest,h.pairing,a.fingerprint,a.reason,j.stage,b.phase
         FROM agy_actions a LEFT JOIN agy_http_actions h USING(device,host,action)
         LEFT JOIN agy_steer j ON j.device=a.device AND j.host=a.host AND j.action=a.action AND j.path='afterStop'
         LEFT JOIN agy_actions b ON b.device=j.device AND b.host=j.host AND b.action=j.source_action
         WHERE a.device=?1 AND a.host=?2 AND a.action=?3",
        (actor,host,action),|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,
            r.get::<_,Option<String>>(3)?,r.get::<_,Option<i64>>(4)?,r.get::<_,String>(5)?,r.get::<_,Option<String>>(6)?,
            r.get::<_,Option<String>>(7)?.zip(r.get::<_,Option<String>>(8)?)))).optional()).map_err(|_|BUSY)?;
    let Some((session, phase, digest, original, version, fp, reason, jump)) = row else {
        return Ok(None);
    };
    if version != Some(paired as i64) {
        return Err(DENIED);
    }
    if session != sid
        || request.is_some_and(|(d, token, live_fp)| {
            Some(d) != digest.as_deref()
                || (Some(token) != original.as_deref() && live_fp.as_ref() != Some(&fp))
        })
    {
        return Err(STALE);
    }
    let state = match phase.as_str() {
        "reserved" | "dispatching" => "checking",
        "notSent" | "queued" | "accepted" | "applied" | "unknown" | "takenBack" | "retracted" => {
            phase.as_str()
        }
        _ => "unknown",
    };
    let stop_state = jump.as_ref().map(|_| state.to_owned());
    let state = match jump.as_ref().map(|(stage, p)| (stage.as_str(), p.as_str())) {
        Some(("sending", "reserved" | "dispatching")) | Some(("ready", _)) => "checking",
        Some(("sending", "retracted" | "takenBack")) => "notSent",
        Some(("sending", p)) => p,
        Some(("held", _)) => "notSent",
        _ => state,
    };
    Ok(Some(Receipt {
        host_id: host.into(),
        session_id: sid.into(),
        action_id: action.into(),
        state: state.into(),
        stop_state,
        invalid_attachment: reason
            .as_deref()
            .and_then(|s| s.strip_prefix("attachment:"))
            .and_then(|s| s.parse().ok())
            .filter(|i| state == "notSent" && *i < 32),
    }))
}

pub(crate) enum ActionError {
    ReadOnly,
    Status(StatusCode),
}
impl From<StatusCode> for ActionError {
    fn from(code: StatusCode) -> Self {
        Self::Status(code)
    }
}
impl From<rusqlite::Error> for ActionError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Status(BUSY)
    }
}
struct Context<'a> {
    delivery: &'a uploads::Delivery,
    st: &'a RemoteState,
    rt: &'a Runtime,
    cookie: &'a str,
    token: &'a str,
    relay: Option<(&'a Progress, Option<&'a Witness>)>,
    steer: Option<(&'a str, &'a runtime::DecisionTicket)>,
}

// 提交前必须全等；核销时允许同一原窗发布后续回合，不能倒退或同帧换回合。
fn follows(original: &Target, current: &Target) -> bool {
    let mut prior = original.clone();
    prior.listener = current.listener;
    prior.settings = current.settings;
    let original = &prior;
    if current.order <= original.order {
        return current == original;
    }
    let mut advanced = original.clone();
    advanced.order = current.order;
    advanced.turn = current.turn.clone();
    &advanced == current
}

pub(crate) fn dispatch(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    request: ActionRequest,
) -> Result<Receipt, ActionError> {
    self::request(st, rt, cookie, Input::Action(&request))
}
pub(super) enum Input<'a> {
    Action(&'a ActionRequest),
    Edit(&'a QueueEdit),
}
pub(super) fn request(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    input: Input<'_>,
) -> Result<Receipt, ActionError> {
    let (host, sid, token, action) = match input {
        Input::Action(a) => a.identity(),
        Input::Edit(e) => (
            e.expected_host_id.as_str(),
            e.session_id.as_str(),
            e.binding.as_str(),
            e.action_id.as_str(),
        ),
    };
    if !id(action) || !id(token) {
        return Err(BAD.into());
    }
    let (actor, paired) = verify_origin(st, cookie, host, sid)?;
    if let Input::Action(a) = input {
        if decision_dispatch::is_decision_action(a) {
            return decision_dispatch::dispatch_decision(st, rt, cookie, a);
        }
    }
    rt.throttle(&actor)?;
    if parse_session_id(sid).ok_or(BAD)?.0 == ProcessForm::App {
        return dispatch_app(st, rt, cookie, &actor, paired, input);
    }
    let edit_item = match input {
        Input::Edit(e) => match (e.kind, e.item_id.as_deref()) {
            (EditKind::Pause | EditKind::Resume, None) => None,
            (EditKind::Pause | EditKind::Resume, _) => return Err(BAD.into()),
            (_, Some(item)) if id(item) => Some(item),
            _ => return Err(BAD.into()),
        },
        _ => None,
    };
    let (kind, text, object_ids, queue_only, revision): (&str, &str, &[String], bool, Option<i64>) =
        match input {
            Input::Action(ActionRequest::Send {
                text,
                object_ids,
                queue_only,
                ..
            }) => {
                if text.len() > 32768
                    || text.contains('\0')
                    || (text.trim().is_empty() && object_ids.is_empty())
                    || uploads::markup(text)
                    || object_ids.len() > 32
                    || object_ids.iter().any(|s| !id(s))
                {
                    return Err(BAD.into());
                }
                ("send", text, object_ids, queue_only.unwrap_or(false), None)
            }
            Input::Edit(e) => {
                let rev = e.revision.parse::<i64>().map_err(|_| BAD)?;
                if rev < 0 || rev.to_string() != e.revision {
                    return Err(BAD.into());
                }
                (
                    match e.kind {
                        EditKind::Pause => "pause",
                        EditKind::Resume => "resume",
                        EditKind::TakeBack => "takeBack",
                        EditKind::Retract => "retract",
                        EditKind::Recover => "recover",
                        EditKind::Discard => "discard",
                    },
                    &e.revision,
                    &[],
                    false,
                    Some(rev),
                )
            }
            _ => {
                rt.current()?;
                if stored(st, &actor, host, sid, action, paired, None)?.is_some() {
                    return Err(STALE.into());
                }
                return Err(ActionError::ReadOnly);
            }
        };
    let edit_identity = edit_item.map(|item| ledger::digest("queue-edit", &[text, item]));
    let text = edit_identity.as_deref().unwrap_or(text);
    let objects = object_ids.iter().map(String::as_str).collect::<Vec<_>>();
    let digest = ledger::digest(
        &format!("http-{kind}"),
        &[
            &actor,
            &paired.to_string(),
            host,
            sid,
            text,
            &ledger::digest("objects", &objects),
            if queue_only { "queue" } else { "direct" },
        ],
    );
    let binding = |t: &Target| {
        let (scope, view, mut fp) = transport::binding(t, text, object_ids, queue_only);
        if revision.is_some() {
            fp = ledger::request_fingerprint(&actor, host, &scope, &view, kind, text, &[])
        }
        (scope, view, fp)
    };
    let token_digest = ledger::digest("token", &[token]);
    let read = || {
        if auth(st, rt, cookie, host, sid)? != (actor.clone(), paired) {
            return Err(DENIED);
        }
        let result = stored(
            st,
            &actor,
            host,
            sid,
            action,
            paired,
            Some((
                &digest,
                &token_digest,
                rt.lookup(sid, token).ok().map(|t| binding(&t).2),
            )),
        );
        rt.current()?;
        result
    };
    // 旧监听不能返回历史内容。仅在确认停服时继续核验签发归属，普通冲突照常返回。
    let closed = match read() {
        Ok(Some(old)) => return Ok(old),
        Ok(None) => false,
        Err(STALE) if rt.current() == Err(STALE) => true,
        Err(code) => return Err(code.into()),
    };
    // 真实平台尚无通过审查的条件提交提供者，不因收到格式正确的请求而启动客户端。
    if observation_provider(rt).is_none() {
        return Err(ActionError::ReadOnly);
    }
    if (queue_only || revision.is_some())
        && (!token.starts_with("q-") || parse_session_id(sid).ok_or(BAD)?.0 != ProcessForm::Cli)
    {
        return Err(ActionError::ReadOnly);
    }
    // 决定票也有同源签名，不能用来登记普通发送。
    if !(token.starts_with("s-") || token.starts_with("q-"))
        || !runtime::issued_for(token, &actor, host, sid, paired)
    {
        return Err(STALE.into());
    }
    let register = |tx: &rusqlite::Transaction<'_>| -> rusqlite::Result<()> {
        if tx.execute("INSERT INTO agy_http_actions(device,host,action,request_digest,token_digest,pairing) VALUES(?1,?2,?3,?4,?5,?6)",(&actor,host,action,&digest,&token_digest,paired as i64))?!=1{return Err(rusqlite::Error::QueryReturnedNoRows)}
        Ok(())
    };
    let authorized = |tx: &rusqlite::Transaction<'_>| -> rusqlite::Result<bool> {
        Ok(
            pairing::device_valid_checked(tx, cookie, chrono::Utc::now().timestamp_millis())?
                && ledger::granted(&tx, cookie, paired as i64)?,
        )
    };
    // 不可信的旧视图只记拒绝域摘要，不能参与真实 scope 的发送锁或生成 Fresh。
    let invalid_attachment = std::cell::Cell::<Option<usize>>::new(None);
    let reject = |error: ActionError| -> Result<Receipt, ActionError> {
        // 已验证签发归属。旧监听关闭后仅可登记拒绝，设备与配对代在事务中复核。
        verify_host(st, host, sid)?;
        let inserted = st
            .store
            .with(|c| -> rusqlite::Result<Option<bool>> {
                let tx = rusqlite::Transaction::new_unchecked(
                    c,
                    rusqlite::TransactionBehavior::Immediate,
                )?;
                if !authorized(&tx)? {
                    return Ok(None);
                }
                let denied = ledger::NewAction {
                    device: actor.clone(),
                    device_name: tx.query_row(
                        "SELECT name FROM remote_devices WHERE id=?1",
                        [cookie],
                        |r| r.get(0),
                    )?,
                    host: host.into(),
                    action: action.into(),
                    session: sid.into(),
                    scope: ledger::digest("unbound-scope", &[host, sid, &actor]),
                    view: ledger::digest("unbound-view", &[&token_digest]),
                    fingerprint: ledger::digest("unbound-request", &[&digest, &token_digest]),
                    kind: kind.into(),
                    phase: "reserved".into(),
                    created_ms: chrono::Utc::now().timestamp_millis(),
                };
                let fresh = ledger::reject_tx(&tx, &denied)?;
                if fresh {
                    register(&tx)?;
                    if let Some(index)=invalid_attachment.get(){
                        ledger::checked(tx.execute("UPDATE agy_actions SET reason=?4 WHERE device=?1 AND host=?2 AND action=?3 AND phase='notSent'",(&actor,host,action,format!("attachment:{index}")))?)?;
                    }
                }
                tx.commit()?;
                Ok(Some(fresh))
            })
            .map_err(|_| BUSY)?;
        match inserted {
            Some(true) => Err(error),
            Some(false) => Ok(read()?.ok_or(STALE)?),
            None => Err(DENIED.into()),
        }
    };
    if closed {
        return reject(STALE.into());
    }
    let Some(provider) = provider(rt) else {
        return reject(ActionError::ReadOnly);
    };
    if !can_control(st)?
        || ((queue_only || revision.is_some()) && !provider.queue_proven())
        || (!objects.is_empty() && !attachment_allowed(rt))
    {
        return reject(ActionError::ReadOnly);
    }
    let target = match rt.lookup(sid, token) {
        Ok(t) => t,
        Err(STALE) => return reject(STALE.into()),
        Err(code) => return Err(code.into()),
    };
    if revision.is_none() && !rt.can_add_message(token) {
        return reject(STALE.into());
    }
    let current = |purpose| -> Result<Target, StatusCode> {
        let observed = observe(st, rt, cookie, host, sid, purpose)?.ok_or(STALE)?;
        if observed != target || rt.lookup(sid, token)? != target {
            return Err(STALE.into());
        }
        Ok(observed)
    };
    match current(Purpose::Local) {
        Ok(_) => (),
        Err(STALE) => return reject(STALE.into()),
        Err(code) => return Err(code.into()),
    }
    let (scope, view, fingerprint) = binding(&target);
    let row = ledger::NewAction {
        device: actor.clone(),
        device_name: st
            .store
            .with(|c| {
                c.query_row(
                    "SELECT name FROM remote_devices WHERE id=?1",
                    [cookie],
                    |r| r.get(0),
                )
            })
            .map_err(|_| BUSY)?,
        host: host.into(),
        action: action.into(),
        session: sid.into(),
        scope,
        view,
        kind: kind.into(),
        fingerprint,
        phase: "reserved".into(),
        created_ms: chrono::Utc::now().timestamp_millis(),
    };
    #[cfg(test)]
    if let Some(f) = rt
        .fixture
        .as_ref()
        .and_then(|f| f.before_reserve.lock().unwrap().take())
    {
        f();
    }
    if !objects.is_empty() && rt.ticket_for(sid, token, true).as_ref() != Ok(&target) {
        return reject(STALE.into());
    }
    let mut retries = 0;
    let (reservation, delivery) = loop {
        // Fresh 的签发与停服串行，沿用首次接受的锁顺序，设备库只尝试非阻塞获取。
        let queue = match provider.queue_state(&target) {
            Ok(v) => v,
            Err(STALE) => return reject(STALE.into()),
            Err(code) => return Err(code.into()),
        };
        if queue.is_some() != token.starts_with("q-") {
            return reject(STALE.into());
        }
        if queue.is_some() && (!can_control(st)? || verify_host(st, host, sid).is_err()) {
            return reject(STALE.into());
        }
        #[cfg(test)]
        if let Some(f) = rt
            .fixture
            .as_ref()
            .and_then(|f| f.before_guard.lock().unwrap().take())
        {
            f()
        }
        let delivery = match uploads::Delivery::prepare(rt, st, &target, text, object_ids, None) {
            Ok(d) => d,
            Err((code, index)) => {
                invalid_attachment.set(index);
                return reject(code.into());
            }
        };
        let attempt = {
            // 先锁宿主证明再取得监听和设备库，顺序与直接接受一致。
            let guard = match provider.guard(&target, queue) {
                Ok(g) => g,
                Err(STALE) => return reject(STALE.into()),
                Err(code) => return Err(code.into()),
            };
            #[cfg(test)]
            let _pending = matching_pending(rt, &target)?;
            #[cfg(test)]
            if _pending.as_ref().is_some_and(|p| p.is_some()) {
                drop(_pending);
                drop(guard);
                return reject(STALE.into());
            }
            let result = rt.accept(&st.store, |c| {
                let result = outbox::reserve(
                    c,
                    &row,
                    &target,
                    text,
                    object_ids,
                    revision,
                    edit_item,
                    queue_only,
                    queue,
                    |tx| {
                        if !authorized(tx)? {
                            return Err(DENIED.into());
                        }
                        if revision.is_none()
                            && !turn_stop::message_allowed(
                                tx,
                                rt,
                                token,
                                &target,
                                queue == Some(true),
                            )?
                        {
                            return Err(STALE.into());
                        }
                        if kind == "resume"
                            && outbox::stopped_head(tx, host, &row.scope)?
                            && rt.resume_revision(token) != revision
                        {
                            return Err(STALE.into());
                        }
                        if !rt.tool_granted(tx, token)?
                            || !tool_authorized(tx)?
                            || rt.ticket_for(sid, token, !objects.is_empty()).as_ref()
                                != Ok(&target)
                            || (!objects.is_empty() && !attachment_allowed(rt))
                            || !delivery.matches(tx, &target, None)
                        {
                            return Err(STALE.into());
                        }
                        Ok(())
                    },
                    register,
                );
                Ok(Some(result))
            });
            drop(guard);
            result?
        };
        // 回调总是包装 Some，即使 SQL、审计、CAS 或权限检查失败也绝不再次登记。
        if attempt.is_some() || queue.is_none() || retries >= 3 {
            break (attempt, delivery);
        }
        retries += 1;
        if let Err(code) = rt.wait_for_registration(&st.store) {
            return reject(code.into());
        }
        match current(Purpose::Local) {
            Ok(_) => (),
            Err(STALE) => return reject(STALE.into()),
            Err(code) => return Err(code.into()),
        }
    };
    let mut fresh = match reservation {
        Some(Ok(outbox::Registered::Direct(f))) => f,
        Some(Ok(outbox::Registered::Stored)) => {
            // 先读原登记，避免接力认领与本次 POST 的只读复核争用配对库。
            // 已提交编辑由 outbox 在最后一次复核后唤醒。这里读失败也必须唤醒。
            let result = read();
            if revision.is_none() || !matches!(&result,Ok(Some(r)) if r.state=="applied") {
                rt.wake();
            }
            if revision.is_some() {
                return Ok(result
                    .map_err(|code| if code == STALE { BUSY } else { code })?
                    .ok_or(BUSY)?);
            }
            return Ok(result?.ok_or(STALE)?);
        }
        Some(Err(ActionError::Status(STALE))) => return reject(STALE.into()),
        Some(Ok(outbox::Registered::Rejected)) => return Err(STALE.into()),
        Some(Err(e)) => return Err(e),
        None => return reject(rt.current().err().unwrap_or(BUSY).into()),
    };
    fresh.seal_render(text, object_ids, &delivery.body)?;
    let job = transport::LaunchJob {
        target: &target,
        session: sid,
        action,
        body: &delivery.body,
        queue_only: false,
        receipt: receipt::Target {
            dir: provider.data_root(),
            root: &target.peer.root,
            form: ProcessForm::Cli,
            scope: &row.scope,
            view: &row.view,
        },
    };
    provider
        .execute(
            &Context {
                delivery: &delivery,
                st,
                rt,
                cookie,
                token,
                relay: None,
                steer: None,
            },
            None,
            fresh,
            &job,
            &|| current(Purpose::Effect),
        )
        .map_err(|_| BUSY)?;
    rt.wake();
    Ok(read()?.ok_or(BUSY)?)
}

// 仅由桌面内建已审核的消费端。入口不接受客户端提供的数据目录或通道参数。
pub(super) trait Guard {}
impl<T> Guard for T {}
struct Witness {
    owner: String,
    reference: String,
    device: String,
    action: String,
}
impl Witness {
    fn valid(&self, c: &rusqlite::Connection, host: &str, scope: &str) -> rusqlite::Result<bool> {
        c.query_row("SELECT EXISTS(SELECT 1 FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3 AND scope=?4 AND phase='applied' AND native_ref=?5)",rusqlite::params![self.device,host,self.action,scope,self.reference],|r|r.get(0))
    }
}
trait Provider {
    fn successor(&self, owner: &str, t: &Target) -> bool;
    fn progress(&self) -> Result<Progress, StatusCode>;
    fn progress_guard(
        &self,
        p: &Progress,
        witness: Option<&Witness>,
    ) -> Result<Box<dyn Guard + '_>, StatusCode>;
    fn attach_proven(&self) -> bool;
    fn queue_proven(&self) -> bool;
    fn queue_state(&self, t: &Target) -> Result<Option<bool>, StatusCode>;
    fn guard(&self, t: &Target, queue: Option<bool>) -> Result<Box<dyn Guard + '_>, StatusCode>;

    fn settings(&self, _: &Target) -> u64 {
        crate::services::antigravity_control::config::control_epoch()
    }
    fn observe(&self, pid: u32) -> Result<Target, StatusCode>;
    fn link(&self, owner: &str, target: &Target) -> Result<Option<receipt::Link>, StatusCode>;
    fn data_root(&self) -> &std::path::Path;
    fn execute(
        &self,
        ctx: &Context<'_>,
        permit: Option<transport::Permit>,
        fresh: transport::Fresh,
        job: &transport::LaunchJob<'_>,
        current: &dyn Fn() -> Result<Target, StatusCode>,
    ) -> rusqlite::Result<()>;
}
// 读取原窗身份不授予发送、编辑队列、上传或后台派发资格。
fn provider(rt: &Runtime) -> Option<&dyn Provider> {
    #[cfg(test)]
    if rt.decisions_only {
        return None;
    }
    observation_provider(rt)
}

fn observation_provider(_rt: &Runtime) -> Option<&dyn Provider> {
    #[cfg(test)]
    if let Some(f) = &_rt.fixture {
        return Some(f);
    }
    None
}

#[cfg(test)]
impl Provider for runtime::Fixture {
    fn successor(&self, owner: &str, t: &Target) -> bool {
        self.links.lock().is_ok_and(|links| {
            links.get(owner).is_some_and(|(before, link)| {
                link.owner == owner
                    && follows(before, t)
                    && t.order > before.order
                    && t.turn != before.turn
            })
        })
    }
    fn progress(&self) -> Result<Progress, StatusCode> {
        Ok(self.progress.lock().map_err(|_| BUSY)?.clone())
    }
    fn progress_guard(
        &self,
        p: &Progress,
        witness: Option<&Witness>,
    ) -> Result<Box<dyn Guard + '_>, StatusCode> {
        let state = self.progress.lock().map_err(|_| BUSY)?;
        if *state != *p {
            return Err(STALE);
        }
        let links = if let Some(w) = witness {
            let links = self.links.lock().map_err(|_| BUSY)?;
            if self.delayed.load(std::sync::atomic::Ordering::Acquire)
                || p.owner.as_ref() != Some(&w.owner)
                || !links
                    .get(&w.owner)
                    .is_some_and(|(_, l)| l.owner == w.owner && l.reference == w.reference)
            {
                return Err(STALE);
            }
            Some(links)
        } else {
            None
        };
        Ok(Box::new((state, links)))
    }
    fn attach_proven(&self) -> bool {
        self.attach.load(std::sync::atomic::Ordering::Acquire)
    }
    fn queue_proven(&self) -> bool {
        self.queue.lock().is_ok_and(|q| *q)
    }
    fn queue_state(&self, t: &Target) -> Result<Option<bool>, StatusCode> {
        use crate::services::antigravity_control::{admit, Operation};
        if !admit(
            ProcessForm::Cli,
            Operation::Queue,
            true,
            self.queue_proven(),
        ) {
            return Ok(None);
        }
        if t.turn.trim().is_empty() {
            return Err(STALE);
        }
        Ok(Some(*self.busy.lock().map_err(|_| BUSY)?))
    }
    fn guard(&self, t: &Target, queue: Option<bool>) -> Result<Box<dyn Guard + '_>, StatusCode> {
        let (locked, views) = self.lock_view(t.peer.view.pid)?;
        let busy = self.busy.lock().map_err(|_| BUSY)?;
        let proof = self.queue.lock().map_err(|_| BUSY)?;
        let mut actual = locked.clone();
        actual.host = t.host.clone();
        actual.device = t.device.clone();
        actual.pairing = t.pairing;
        actual.listener = t.listener;
        if actual != *t || proof.then_some(*busy) != queue || (*busy && !*proof) {
            return Err(STALE);
        }
        Ok(Box::new((views, busy, proof)))
    }

    // 合成配置代际和原窗在同一把锁内，避免与其他测试的进程级设置相互影响。
    fn settings(&self, t: &Target) -> u64 {
        t.settings
    }
    fn observe(&self, pid: u32) -> Result<Target, StatusCode> {
        let (target, _views) = self.lock_view(pid)?;
        if target.launch != crate::services::antigravity_control::evidence::Topology::AutoStart {
            return Err(STALE);
        }
        Ok(target)
    }

    fn link(&self, owner: &str, target: &Target) -> Result<Option<receipt::Link>, StatusCode> {
        if self.delayed.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(None);
        }
        let links = self.links.lock().map_err(|_| BUSY)?;
        Ok(links
            .get(owner)
            .filter(|(original, link)| follows(original, target) && link.owner == owner)
            .map(|(_, link)| link.clone()))
    }
    fn data_root(&self) -> &std::path::Path {
        &self.dir
    }
    fn execute(
        &self,
        ctx: &Context<'_>,
        permit: Option<transport::Permit>,
        fresh: transport::Fresh,
        job: &transport::LaunchJob<'_>,
        current: &dyn Fn() -> Result<Target, StatusCode>,
    ) -> rusqlite::Result<()> {
        let invalid = std::cell::Cell::new(None);
        transport::simulate(
            permit,
            &ctx.st.store,
            fresh,
            job,
            || {
                if let Some(hook) = self.before_submit.lock().ok().and_then(|mut h| h.take()) {
                    hook();
                }
                match current() {
                    Ok(_) => Ok(true),
                    Err(BUSY) => Err(rusqlite::Error::InvalidQuery),
                    Err(_) => Ok(false),
                }
            },
            |fresh| {
                // 原 Fresh 只进入一次 simulate。仅连接未取得时，退出全部现场守卫后重验。
                for attempt in 0..=3 {
                    let mut missed = false;
                    let result = self.accept(ctx, job, fresh, &invalid, &mut missed)?;
                    if !missed || ctx.steer.is_none() || attempt == 3 {
                        return Ok(result);
                    }
                    if ctx.rt.wait_for_registration(&ctx.st.store).is_err() || current().is_err() {
                        return Ok(None);
                    }
                }
                unreachable!()
            },
            || invalid.get().map(|i| format!("attachment:{i}")),
            |index| self.record(job, index),
            || {
                observe(
                    ctx.st,
                    ctx.rt,
                    ctx.cookie,
                    &job.target.host,
                    job.session,
                    Purpose::Read,
                )
                .ok()
                .flatten()
                .is_some_and(|now| follows(job.target, &now))
            },
        )
    }
}

#[cfg(test)]
impl runtime::Fixture {
    // 共享服务有多个同时存活的原窗。按已解析卡片的 pid 选择，完整出生时间仍由绑定比对。
    fn lock_view(&self, pid: u32) -> Result<(Target, Box<dyn Guard + '_>), StatusCode> {
        let primary = self.target.lock().map_err(|_| BUSY)?;
        let extra = self.extra_views.lock().map_err(|_| BUSY)?;
        let closed = self.closed_views.lock().map_err(|_| BUSY)?;
        if closed.contains(&pid) {
            return Err(STALE);
        }
        let selected = match (primary.peer.view.pid == pid, extra.get(&pid)) {
            (true, None) => primary.clone(),
            (false, Some(t))
                if t.peer.view.pid == pid
                    && Progress::source_for(t) == Progress::source_for(&primary) =>
            {
                t.clone()
            }
            _ => return Err(STALE),
        };
        Ok((selected, Box::new((primary, extra, closed))))
    }
    // 计数即首次接受。原窗、配置、停服及配对记录同处临界区，文件 I/O 在退出后完成。
    fn accept(
        &self,
        ctx: &Context<'_>,
        job: &transport::LaunchJob<'_>,
        fresh: &transport::Fresh,
        invalid: &std::cell::Cell<Option<usize>>,
        missed: &mut bool,
    ) -> rusqlite::Result<Option<u64>> {
        use crate::services::antigravity_control::evidence::{fixture_effect, Observation};
        let expected = job.target;
        if !has_provider(ctx.rt) || ctx.delivery.body != job.body {
            return Ok(None);
        }
        let hashes = match ctx.delivery.read(expected) {
            Ok(h) => h,
            Err(index) => {
                invalid.set(Some(index));
                return Ok(None);
            }
        };
        if ctx.steer.is_some() {
            if let Some(hook) = self.stop.delivery_read.lock().unwrap().take() {
                hook()
            }
            if ctx.delivery.read(expected).as_ref() != Ok(&hashes)
                || observe(
                    ctx.st,
                    ctx.rt,
                    ctx.cookie,
                    &expected.host,
                    job.session,
                    Purpose::Effect,
                )
                .ok()
                .flatten()
                .as_ref()
                    != Some(expected)
            {
                return Ok(None);
            }
        }
        let host = (ctx.st.host_source)();
        if api::host_id_from_payload(&host).as_str() != Some(&expected.host)
            || !host["enabledTools"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|t| t == "antigravity"))
        {
            return Ok(None);
        }
        let Ok((locked, _views)) = self.lock_view(expected.peer.view.pid) else {
            return Ok(None);
        };
        let busy = self
            .busy
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let child = self
            .child
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        if *busy || *child {
            return Ok(None);
        }
        // 与接力使用同一原生待办源，按目标、忙碌、子任务、队列、进度、监听和设备库顺序持锁。
        let _guard: Box<dyn Guard + '_> = if let Some((p, witness)) = ctx.relay {
            let queue = self
                .queue
                .lock()
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            let Ok(progress) = self.progress_guard(p, witness) else {
                return Ok(None);
            };
            if !*queue {
                return Ok(None);
            }
            if p.pending || p.running_child || p.disconnected {
                return Ok(None);
            }
            Box::new((queue, progress))
        } else {
            let p = self
                .progress
                .lock()
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            if p.pending || p.running_child || p.disconnected {
                return Ok(None);
            }
            Box::new(p)
        };
        let _pending =
            matching_pending(ctx.rt, expected).map_err(|_| rusqlite::Error::InvalidQuery)?;
        if _pending.as_ref().is_some_and(|p| p.is_some()) {
            return Ok(None);
        }
        let _proof = if ctx.steer.is_some() {
            let native = self
                .stop
                .native
                .lock()
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            let after = self
                .stop
                .after_stop
                .lock()
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            let stop = self
                .stop
                .proven
                .lock()
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            if *native || !*after || !*stop {
                return Ok(None);
            }
            Some((native, after, stop))
        } else {
            None
        };
        #[cfg(test)]
        let _release = self
            .stop
            .delivery_busy
            .lock()
            .unwrap()
            .take()
            .map(|start| start());
        ctx.rt.accept_turn(&ctx.st.store, missed, |c| {
            if !fresh.awaiting_submit(c)? {
                return Ok(None);
            }
            if let Some((binding, ticket)) = ctx.steer {
                if ctx.rt.decision_ticket(job.session, binding).as_ref() != Ok(ticket)
                    || Some(turn_stop::generation(c, &expected.host, job.receipt.scope)?)
                        != ticket.turn_epoch.checked_add(1)
                {
                    return Ok(None);
                }
            }
            if let Some((_, Some(w))) = ctx.relay {
                if !w.valid(c, &expected.host, job.receipt.scope)? {
                    return Ok(None);
                }
            }
            if turn_stop::unsettled(c, &expected.host, job.receipt.scope)?
                || (ctx.relay.is_none()
                    && !turn_stop::message_allowed(c, ctx.rt, ctx.token, expected, false)?)
                || !steer::delivery_current(c, expected, job.action)?
            {
                return Ok(None);
            }
            if !tool_authorized(c)? {
                return Ok(None);
            }
            if !pairing::device_valid_checked(c, ctx.cookie, chrono::Utc::now().timestamp_millis())?
            {
                return Ok(None);
            }
            let paired: i64 = ledger::grant(c, ctx.cookie)?;
            let attached = !hashes.is_empty();
            if attached && !attachment_allowed(ctx.rt)
                || !ctx.delivery.matches(c, expected, Some(job.action))
                || ctx.rt.ticket_for(job.session, ctx.token, attached).as_ref() != Ok(expected)
            {
                return Ok(None);
            }
            let mut actual = locked.clone();
            actual.host = expected.host.clone();
            actual.device = ledger::device_key(ctx.cookie);
            actual.pairing = paired as u64;
            actual.listener = ctx.rt.epoch;
            Ok(fixture_effect(
                expected,
                Observation {
                    current: &actual,
                    order: actual.order,
                    connected: true,
                    authorized: true,
                    eligible: !*busy,
                },
                || {
                    if attached {
                        self.received.lock().unwrap().push(hashes);
                    }
                    self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
                },
            )
            .ok())
        })
    }

    fn record(&self, job: &transport::LaunchJob<'_>, index: u64) -> Option<receipt::Link> {
        use crate::monitor::antigravity::transcript;
        use std::io::Write;
        let t = job.target;
        let reference = ledger::digest("native", &[&rand::random::<u128>().to_string()]);
        let row=serde_json::json!({"step_index":index,"type":"USER_INPUT","status":"DONE","message_id":reference,"content":job.body}).to_string();
        let path = self
            .dir
            .join("brain")
            .join(&t.peer.root)
            .join(transcript::LOG);
        let mut file = std::fs::OpenOptions::new().append(true).open(path).ok()?;
        writeln!(file, "{row}").ok()?;
        let link = receipt::Link {
            owner: receipt::owner((&t.device, &t.host, job.action), &job.receipt),
            reference,
            index,
            row_digest: ledger::digest("row", &[&row]),
        };
        self.links
            .lock()
            .ok()?
            .insert(link.owner.clone(), (t.clone(), link.clone()));
        (!self.delayed.load(std::sync::atomic::Ordering::SeqCst)).then_some(link)
    }
}

pub(super) fn query(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    actor: &str,
    paired: u64,
    host: &str,
    sid: &str,
    action: &str,
) -> Result<Receipt, StatusCode> {
    let read = || stored(st, actor, host, sid, action, paired, None)?.ok_or(StatusCode::NOT_FOUND);
    let receipt = read()?;
    #[cfg(test)]
    if let Some(hook) = rt
        .fixture
        .as_ref()
        .and_then(|f| f.stop.interleave_read.lock().unwrap().take())
    {
        hook()
    }
    if receipt.stop_state.as_deref() == Some("applied") {
        let source=st.store.with(|c|c.query_row("SELECT source_action FROM agy_steer WHERE device=?1 AND host=?2 AND action=?3 AND stage='sending'",(actor,host,action),|r|r.get::<_,String>(0)).optional()).map_err(|_|BUSY)?;
        if let Some(source) = source {
            query(st, rt, cookie, actor, paired, host, sid, &source)?;
        }
        return read();
    }
    let (phase, action_kind): (String, String) = st
        .store
        .with(|c| {
            let phase = receipt::readable_phase(c, (actor, host, action))?;
            let kind: String = c.query_row(
                "SELECT kind FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",
                (actor, host, action),
                |r| r.get(0),
            )?;
            Ok::<_, rusqlite::Error>((phase, kind))
        })
        .map_err(|_| BUSY)?;
    // 首读后另一路可能已结算，结束时只读该配对下的原动作快照。
    if !matches!(phase.as_str(), "unknown" | "accepted" | "dispatching") {
        return read();
    }
    if ledger::is_decision_kind(&action_kind) {
        return decision_dispatch::query_decision(
            st,
            rt,
            actor,
            paired,
            host,
            sid,
            action,
            &action_kind,
        );
    }
    if parse_session_id(sid).ok_or(BAD)?.0 == ProcessForm::App {
        return query_app(st, rt, cookie, actor, paired, host, sid, action, receipt);
    }
    let Some(endpoint) = observation_provider(rt) else {
        return read();
    };
    let t = match observe(st, rt, cookie, host, sid, Purpose::Read) {
        Ok(Some(t)) => t,
        Ok(None) | Err(STALE) => return read(),
        Err(code) => return Err(code),
    };
    let (scope, current_view, _) = transport::binding(&t, "", &[], false);
    let key = (actor, host, action);
    let original=st.store.with(|c| c.query_row(
        "SELECT a.view FROM agy_actions a LEFT JOIN agy_delivery_identity d USING(device,host,action)
         WHERE a.device=?1 AND a.host=?2 AND a.action=?3 AND a.scope=?4 AND a.session=?5
         AND (a.view=?6 OR d.physical=?7)",
        rusqlite::params![actor,host,action,scope,sid,current_view,transport::physical(&t)],|r|r.get::<_,String>(0)).optional()).map_err(|_|BUSY)?;
    let Some(view) = original else { return read() };
    let target = receipt::Target {
        dir: endpoint.data_root(),
        root: &t.peer.root,
        form: ProcessForm::Cli,
        scope: &scope,
        view: &view,
    };
    let owner = receipt::owner(key, &target);
    let Some(link) = endpoint.link(&owner, &t)? else {
        return read();
    };
    receipt::reconcile(&st.store, key, &target, false, false, &[link], || {
        observe(st, rt, cookie, host, sid, Purpose::Read)
            .ok()
            .flatten()
            .is_some_and(|now| follows(&t, &now))
    })
    .map_err(|_| BUSY)?;
    read()
}

pub(super) fn attachment_allowed(rt: &Runtime) -> bool {
    use crate::services::antigravity_control::{admit, Operation};
    admit(
        ProcessForm::Cli,
        Operation::Attach,
        true,
        provider(rt).is_some_and(|p| p.attach_proven()),
    )
}

pub(super) fn upload_target(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
    token: &str,
) -> Result<Target, StatusCode> {
    verify_host(st, host, sid)?;
    if !attachment_allowed(rt) {
        return Err(DENIED);
    }
    if !st
        .store
        .with(|c| rt.tool_granted(c, token))
        .map_err(|_| BUSY)?
    {
        return Err(STALE);
    }
    let expected = rt.ticket_for(sid, token, true)?;
    let actual = observe(st, rt, cookie, host, sid, Purpose::Local)?.ok_or(DENIED)?;
    #[cfg(test)]
    if matching_pending(rt, &actual)?.is_some_and(|p| p.is_some()) {
        return Err(STALE);
    }
    if actual != expected
        || !attachment_allowed(rt)
        || !st
            .store
            .with(|c| turn_stop::message_allowed(c, rt, token, &actual, false))
            .map_err(|_| BUSY)?
    {
        return Err(STALE);
    }
    Ok(actual)
}

pub(super) fn issue_upload(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    sid: &str,
    token: &str,
    t: &Target,
    object: &ledger::Upload<'_>,
    cancelled: &tokio::sync::oneshot::Sender<()>,
) -> Result<(), StatusCode> {
    let verified = std::time::Instant::now();
    let endpoint = provider(rt).ok_or(DENIED)?;
    let _guard = endpoint.guard(t, endpoint.queue_state(t)?)?;
    #[cfg(test)]
    let _pending = matching_pending(rt, t)?;
    #[cfg(test)]
    if _pending.as_ref().is_some_and(|p| p.is_some()) {
        return Err(STALE);
    }
    let current = || {
        !cancelled.is_closed()
            && verified.elapsed() < std::time::Duration::from_millis(100)
            && attachment_allowed(rt)
            && rt.ticket_for(sid, token, true).as_ref() == Ok(t)
    };
    rt.accept(&st.store, |c| {
        // 先用设备表建立读快照。SQLite 在读事务升级时遇到另一写者立即 BUSY，
        // 不沿用文件核验前的授权排队等待，也不改变共享连接的 busy handler。
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Deferred)?;
        let now = chrono::Utc::now().timestamp_millis();
        if !turn_stop::message_allowed(&tx, rt, token, t, false)?
            || !pairing::device_valid_checked(&tx, cookie, now)?
            || !rt.tool_granted(&tx, token)?
            || !tool_authorized(&tx)?
            || !ledger::granted(&tx, cookie, t.pairing as i64)?
            || !current()
        {
            return Ok(None);
        }
        ledger::issue_upload_tx(&tx, object, sid, now)?;
        if !current() {
            return Ok(None);
        }
        tx.commit()?;
        Ok(Some(()))
    })
    .map_err(|_| BUSY)?
    .ok_or(STALE)
}

// ---------- Task 22: App 简短回复独立分支（严禁借用 CLI 通道或写 agy_outbox） ----------

trait AppProvider: crate::services::antigravity_control::app::AppPort {
    fn observe(
        &self,
        pid: u32,
    ) -> Result<crate::services::antigravity_control::app::AppTarget, StatusCode>;
    fn supported(&self) -> bool;
    fn busy(&self) -> bool;
    fn pending(&self) -> bool;
    /// 仅受控测试适配器可返回合成 Proof；生产路径无实现，永远不可构造有效 Proof。
    fn proof(&self) -> Option<crate::services::antigravity_control::evidence::Proof>;
    fn data_root(&self) -> &std::path::Path;
    fn link(
        &self,
        owner: &str,
        target: &crate::services::antigravity_control::app::AppTarget,
    ) -> Option<receipt::Link>;
    /// 在固定锁顺序（target -> busy -> pending -> rt.accept）内原子复核并决定是否执行提交。
    /// 返回 `Ok(true)` 表示已通过全部复核并执行了提交效果；`Ok(false)` 表示提交前复核失败且已在事务内结算 `notSent`。
    fn accept_submit(
        &self,
        st: &RemoteState,
        rt: &Runtime,
        cookie: &str,
        token: &str,
        paired: u64,
        key: ledger::ActionKey<'_>,
        ticket: &crate::services::antigravity_control::app::AppTicket,
        text: &str,
    ) -> rusqlite::Result<bool>;
    /// 在数据库锁外完成模拟 transcript 记录追加并计算 `step_index`。
    fn record_after_submit(
        &self,
        ticket: &crate::services::antigravity_control::app::AppTicket,
        text: &str,
        receipt_target: &receipt::Target<'_>,
    ) -> Option<receipt::Link>;
}

fn app_provider(_rt: &Runtime) -> Option<&dyn AppProvider> {
    #[cfg(test)]
    if let Some(f) = &_rt.app_fixture {
        return Some(f);
    }
    None
}

#[cfg(test)]
impl crate::services::antigravity_control::app::AppPort for runtime::AppFixture {
    fn submit(
        &self,
        ticket: &crate::services::antigravity_control::app::AppTicket,
        text: &str,
    ) -> receipt::Outcome {
        if crate::services::antigravity_control::app::agentapi_send_args(
            &ticket.target.root_conversation_id,
            text,
        )
        .is_none()
        {
            return receipt::Outcome::NotSent;
        }
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        receipt::Outcome::Accepted
    }
}

#[cfg(test)]
impl AppProvider for runtime::AppFixture {
    fn observe(
        &self,
        pid: u32,
    ) -> Result<crate::services::antigravity_control::app::AppTarget, StatusCode> {
        let t = self.target.lock().map_err(|_| BUSY)?.clone();
        let metadata = self.metadata.lock().map_err(|_| BUSY)?;
        if t.app.pid != pid
            || !crate::services::antigravity_control::app::verify_metadata(
                &metadata,
                &t,
                &self.original,
            )
        {
            return Err(STALE);
        }
        Ok(t)
    }
    fn supported(&self) -> bool {
        self.supported.load(std::sync::atomic::Ordering::Acquire)
    }
    fn busy(&self) -> bool {
        self.busy.lock().map(|g| *g).unwrap_or(true)
    }
    fn pending(&self) -> bool {
        self.pending.lock().map(|g| *g).unwrap_or(true)
    }
    fn proof(&self) -> Option<crate::services::antigravity_control::evidence::Proof> {
        self.supported().then(|| {
            crate::services::antigravity_control::evidence::Proof::for_test(
                true, true, true, true, true,
            )
        })
    }
    fn data_root(&self) -> &std::path::Path {
        &self.dir
    }
    fn link(
        &self,
        owner: &str,
        target: &crate::services::antigravity_control::app::AppTarget,
    ) -> Option<receipt::Link> {
        if self.delayed.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        let links = self.links.lock().ok()?;
        links
            .get(owner)
            .filter(|(orig, l)| orig.follows(target) && l.owner == owner)
            .map(|(_, l)| l.clone())
    }
    fn accept_submit(
        &self,
        st: &RemoteState,
        rt: &Runtime,
        cookie: &str,
        token: &str,
        paired: u64,
        key: ledger::ActionKey<'_>,
        ticket: &crate::services::antigravity_control::app::AppTicket,
        text: &str,
    ) -> rusqlite::Result<bool> {
        use crate::services::antigravity_control::app::{agentapi_send_args, AppPort};
        // 锁序为卡片、目标、忙态、待办、元数据、接受事务。
        if let Some(hook) = self.before_submit.lock().ok().and_then(|mut h| h.take()) {
            hook();
        }
        let expected = &ticket.target;
        // 强制刷新会访问数据库和适配器，必须先于任何夹具锁和接受事务。
        // 强制快照和隐藏列表读取同一个带版本的卡片源。观察期间即便恢复原值也拒绝。
        let lock_board = || self.board.lock().map_err(|_| rusqlite::Error::InvalidQuery);
        let revision = lock_board()?.revision();
        let ready = matches!(
            observe_app(st, rt, cookie, &expected.host, &ticket.session),
            Ok(Some((ref current, false, false))) if current == expected
        );
        if let Some(hook) = self.after_observe.lock().ok().and_then(|mut h| h.take()) {
            hook();
        }
        let host_payload = (st.host_source)();
        let host_ok = api::host_id_from_payload(&host_payload).as_str() == Some(&expected.host)
            && host_payload["enabledTools"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|t| t == "antigravity"));
        let board = lock_board()?;
        let locked = self
            .target
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let busy = self
            .busy
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let pending = self
            .pending
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let metadata = self
            .metadata
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let decision = rt
            .pending_fixture
            .as_ref()
            .filter(|p| {
                p.form == ProcessForm::App
                    && p.scope == expected.scope_key()
                    && p.turn == expected.turn
            })
            .map(|p| p.pending.lock().map_err(|_| rusqlite::Error::InvalidQuery))
            .transpose()?;
        let args_ok = agentapi_send_args(&expected.root_conversation_id, text).is_some();
        let accepted = rt.accept(&st.store, |c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            let now = chrono::Utc::now().timestamp_millis();
            let device_ok = pairing::device_valid_checked(&tx, cookie, now)?;
            let pairing_ok: bool = ledger::granted(&tx,cookie,paired as i64).unwrap_or(false);
            let tool_ok = tool_authorized(&tx)? && rt.tool_granted(&tx,token)?;
            let ticket_ok = rt.app_ticket(ticket.session.as_str(), token).as_ref() == Ok(expected);
            let mut actual = locked.clone();
            actual.device = ledger::device_key(cookie);
            actual.pairing = paired;
            actual.listener = rt.epoch;
            let state_ok = ready
                && board.revision() == revision
                && host_ok
                && crate::services::antigravity_control::app::verify_metadata(&metadata, &locked, &self.original)
                && ticket.view == expected.view_id()
                && ticket.scope == expected.scope_key()
                && device_ok
                && pairing_ok
                && tool_ok
                && ticket_ok
                && args_ok
                && self.supported()
                && !*busy
                && !*pending
                && !decision.as_ref().is_some_and(|p| p.is_some())
                && actual == *expected;
            if !state_ok {
                // 提交前原子复核失败：清除 awaitingSubmit 并结算为 notSent，零调用
                let _ = tx.execute(
                    "UPDATE agy_actions SET reason=NULL WHERE device=?1 AND host=?2 AND action=?3 AND phase='dispatching' AND reason='awaitingSubmit'",
                    key,
                )?;
                let _ = ledger::settle_tx(&tx, key, "dispatching", "notSent", None)?;
                tx.commit()?;
                return Ok(Some(false));
            }
            if self.submit(ticket, text) != receipt::Outcome::Accepted {
                let _ = tx.execute(
                    "UPDATE agy_actions SET reason=NULL WHERE device=?1 AND host=?2 AND action=?3 AND phase='dispatching' AND reason='awaitingSubmit'",
                    key,
                )?;
                let _ = ledger::settle_tx(&tx, key, "dispatching", "notSent", None)?;
                tx.commit()?;
                return Ok(Some(false));
            }
            // 提交已进入执行：清除 awaitingSubmit，保持 dispatching 供退出 DB 锁后文件追加与核销
            tx.execute(
                "UPDATE agy_actions SET reason=NULL WHERE device=?1 AND host=?2 AND action=?3 AND phase='dispatching' AND reason='awaitingSubmit'",
                key,
            )?;
            tx.commit()?;
            Ok(Some(true))
        })?;
        drop(board);
        drop(metadata);
        match accepted {
            Some(true) => Ok(true),
            Some(false) => Ok(false),
            // rt.accept 返回 None（监听已关闭或连接被占用）：在锁外尝试将 awaitingSubmit 结算为 notSent
            None => {
                drop(pending);
                drop(busy);
                drop(locked);
                let _ = st.store.with(|c| {
                    let tx = rusqlite::Transaction::new_unchecked(
                        c,
                        rusqlite::TransactionBehavior::Immediate,
                    )?;
                    tx.execute(
                        "UPDATE agy_actions SET reason=NULL WHERE device=?1 AND host=?2 AND action=?3 AND phase='dispatching' AND reason='awaitingSubmit'",
                        key,
                    )?;
                    let _ = ledger::settle_tx(&tx, key, "dispatching", "notSent", None)?;
                    tx.commit()?;
                    Ok::<(), rusqlite::Error>(())
                });
                Ok(false)
            }
        }
    }
    fn record_after_submit(
        &self,
        ticket: &crate::services::antigravity_control::app::AppTicket,
        text: &str,
        receipt_target: &receipt::Target<'_>,
    ) -> Option<receipt::Link> {
        use crate::monitor::antigravity::transcript;
        use std::io::Write;
        let t = &ticket.target;
        let path = self
            .dir
            .join("brain")
            .join(&t.root_conversation_id)
            .join(transcript::LOG);
        let content = std::fs::read_to_string(&path).ok()?;
        let index = content
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| v.get("step_index").and_then(|i| i.as_u64()))
            .max()
            .map_or(0, |m| m + 1);
        let reference = ledger::digest("app-native", &[&rand::random::<u128>().to_string()]);
        let row = serde_json::json!({
            "step_index": index,
            "type": "USER_INPUT",
            "status": "DONE",
            "message_id": reference,
            "content": text,
        })
        .to_string();
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).ok()?;
        writeln!(file, "{row}").ok()?;
        let link = receipt::Link {
            owner: receipt::owner((&t.device, &t.host, ticket.action.as_str()), receipt_target),
            reference,
            index,
            row_digest: ledger::digest("row", &[&row]),
        };
        self.links
            .lock()
            .ok()?
            .insert(link.owner.clone(), (t.clone(), link.clone()));
        (!self.delayed.load(std::sync::atomic::Ordering::SeqCst)).then_some(link)
    }
}

pub(super) fn observe_app(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
) -> Result<
    Option<(
        crate::services::antigravity_control::app::AppTarget,
        bool,
        bool,
    )>,
    StatusCode,
> {
    let identity = auth(st, rt, cookie, host, sid)?;
    let (form, generation, pid, root) = parse_session_id(sid).ok_or(BAD)?;
    if form != ProcessForm::App {
        return Err(BAD);
    }
    let snapshot = st.forced_session_snapshot();
    if snapshot.degraded || (st.board_hidden_ids)().iter().any(|s| s == sid) {
        return Err(STALE);
    }
    let mut matching = snapshot.data.sessions.iter().filter(|s| {
        s.agent_type == AgentType::Antigravity && s.form == ProcessForm::App && s.id == sid
    });
    let card = matching.next().ok_or(STALE)?;
    if card.id != sid || card.pid != pid || matching.next().is_some() {
        return Err(STALE);
    }
    // 同 root 存在其他 App 实例（歧义实例）时拒绝
    let ambiguous = snapshot.data.sessions.iter().any(|s| {
        s.agent_type == AgentType::Antigravity
            && s.form == ProcessForm::App
            && s.id != sid
            && parse_session_id(&s.id).is_some_and(|(_, _, _, r)| r == root)
    });
    if ambiguous {
        return Err(STALE);
    }
    let Some(endpoint) = app_provider(rt) else {
        if !crate::services::antigravity_remote::live_app(pid, generation)
            || auth(st, rt, cookie, host, sid)? != identity
        {
            return Err(STALE);
        }
        return Ok(None);
    };
    let mut t = endpoint.observe(pid)?;
    if t.app.pid != pid
        || t.host != host
        || crate::monitor::hook_listener::view::seconds(t.app.born) != generation
        || t.root_conversation_id != root
        || !t.workspace_matches(&card.project_path)
        || card.status_uncertain == Some(true)
    {
        return Err(STALE);
    }
    t.host = host.into();
    t.device = identity.0.clone();
    t.pairing = identity.1;
    t.listener = rt.epoch;
    if auth(st, rt, cookie, host, sid)? != identity {
        return Err(STALE);
    }
    if !can_control(st)? {
        rt.invalidate_tickets(None);
        return Ok(None);
    }
    let busy = endpoint.busy()
        || card.status != crate::session::SessionStatus::Idle
        || card.active_subagent_count > 0
        || !matches!(
            card.status_reason.as_deref(),
            Some("app_confirmed_idle" | "app_completed")
        );
    let pending = endpoint.pending()
        || card.pending_object_id.is_some()
        || card.status == crate::session::SessionStatus::Waiting;
    Ok(Some((t, busy, pending)))
}

fn view_app(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
) -> Result<ControlView, StatusCode> {
    let mut v = ControlView::readonly(host, sid, ProcessForm::App);
    #[cfg(test)]
    if rt.decisions_only || (app_provider(rt).is_none() && decision_dispatch::has_any_provider(rt))
    {
        let _ =
            decision_dispatch::enrich_view(st, rt, cookie, host, sid, ProcessForm::App, &mut v)?;
        return Ok(v);
    }
    let observed = observe_app(st, rt, cookie, host, sid)?;
    if let Some((t, busy, pending)) = observed {
        let Some(endpoint) = app_provider(rt) else {
            return Ok(v);
        };
        let busy = busy
            || st
                .store
                .with(|c| ledger::send_in_flight(c, host, &t.scope_key()))
                .map_err(|_| BUSY)?;
        let can_send = endpoint.proof().is_some_and(|proof| {
            crate::services::antigravity_control::app::app_can_send(
                true,
                endpoint.supported(),
                !busy && !pending,
                &proof,
            )
        });
        v.view_id = Some(t.view_id());
        v.turn = Some(t.turn.clone());
        v.outbox = None;
        if pending || !endpoint.supported() {
            v.phase = "blocked";
            v.allowed = vec![];
            v.reason = Some("antigravity_read_only");
        } else if busy {
            v.phase = "busy";
            v.allowed = vec![];
            v.reason = None;
        } else if can_send {
            v.phase = "idle";
            v.allowed = vec!["send"];
            v.reason = None;
            v.binding = Some(rt.issue_app_view(sid, t.clone())?);
        }
        if auth(st, rt, cookie, host, sid)? != (t.device.clone(), t.pairing) {
            return Err(DENIED);
        }
    }
    if decision_dispatch::has_any_provider(rt) {
        let _ =
            decision_dispatch::enrich_view(st, rt, cookie, host, sid, ProcessForm::App, &mut v)?;
    }
    Ok(v)
}

fn dispatch_app(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    actor: &str,
    paired: u64,
    input: Input<'_>,
) -> Result<Receipt, ActionError> {
    let (host, sid, token, action, text, object_ids, queue_only) = match input {
        Input::Action(ActionRequest::Send {
            expected_host_id,
            session_id,
            binding,
            action_id,
            text,
            object_ids,
            queue_only,
        }) => (
            expected_host_id.as_str(),
            session_id.as_str(),
            binding.as_str(),
            action_id.as_str(),
            text.as_str(),
            object_ids.as_slice(),
            queue_only.unwrap_or(false),
        ),
        _ => return Err(ActionError::ReadOnly),
    };
    if text.len() > 32768 || text.contains('\0') || text.trim().is_empty() {
        return Err(BAD.into());
    }
    // App 严禁附件和本地队列
    if !object_ids.is_empty() || queue_only {
        return Err(ActionError::ReadOnly);
    }
    let digest = ledger::digest(
        "http-app-send",
        &[actor, &paired.to_string(), host, sid, text],
    );
    let token_digest = ledger::digest("token", &[token]);
    let read = || {
        if auth(st, rt, cookie, host, sid)? != (actor.to_owned(), paired) {
            return Err(DENIED);
        }
        let result = stored(
            st,
            actor,
            host,
            sid,
            action,
            paired,
            Some((
                &digest,
                &token_digest,
                rt.lookup_app(sid, token).ok().map(|t| t.binding(text).2),
            )),
        );
        rt.current()?;
        result
    };
    let closed = match read() {
        Ok(Some(old)) => return Ok(old),
        Ok(None) => false,
        Err(STALE) if rt.current() == Err(STALE) => true,
        Err(code) => return Err(code.into()),
    };
    // 跨形态伪造（拿着 CLI 票据改写成 app sessionId）直接按 409 STALE 拒绝。
    if token.starts_with("s-") || token.starts_with("q-") {
        return Err(STALE.into());
    }
    let Some(endpoint) = app_provider(rt) else {
        return Err(ActionError::ReadOnly);
    };
    if !token.starts_with("a-") || !runtime::issued_for(token, actor, host, sid, paired) {
        return Err(STALE.into());
    }
    let authorized = |tx: &rusqlite::Transaction<'_>| -> rusqlite::Result<bool> {
        Ok(
            pairing::device_valid_checked(tx, cookie, chrono::Utc::now().timestamp_millis())?
                && ledger::granted(&tx, cookie, paired as i64)?,
        )
    };
    let register = |tx: &rusqlite::Transaction<'_>| -> rusqlite::Result<()> {
        if tx.execute(
            "INSERT INTO agy_http_actions(device,host,action,request_digest,token_digest,pairing) VALUES(?1,?2,?3,?4,?5,?6)",
            (actor, host, action, &digest, &token_digest, paired as i64),
        )? != 1
        {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(())
    };
    let reject = |error: ActionError| -> Result<Receipt, ActionError> {
        verify_host(st, host, sid)?;
        let inserted = st
            .store
            .with(|c| -> rusqlite::Result<Option<bool>> {
                let tx = rusqlite::Transaction::new_unchecked(
                    c,
                    rusqlite::TransactionBehavior::Immediate,
                )?;
                if !authorized(&tx)? {
                    return Ok(None);
                }
                let denied = ledger::NewAction {
                    device: actor.to_owned(),
                    device_name: tx.query_row(
                        "SELECT name FROM remote_devices WHERE id=?1",
                        [cookie],
                        |r| r.get(0),
                    )?,
                    host: host.into(),
                    action: action.into(),
                    session: sid.into(),
                    scope: ledger::digest("unbound-scope", &[host, sid, actor]),
                    view: ledger::digest("unbound-view", &[&token_digest]),
                    fingerprint: ledger::digest("unbound-request", &[&digest, &token_digest]),
                    kind: "send".into(),
                    phase: "reserved".into(),
                    created_ms: chrono::Utc::now().timestamp_millis(),
                };
                let fresh = ledger::reject_tx(&tx, &denied)?;
                if fresh {
                    register(&tx)?;
                }
                tx.commit()?;
                Ok(Some(fresh))
            })
            .map_err(|_| BUSY)?;
        match inserted {
            Some(true) => Err(error),
            Some(false) => Ok(read()?.ok_or(STALE)?),
            None => Err(DENIED.into()),
        }
    };
    if closed {
        return reject(STALE.into());
    }
    #[cfg(test)]
    if rt.decisions_only {
        return reject(ActionError::ReadOnly);
    }
    if !can_control(st)? || !endpoint.supported() {
        return reject(ActionError::ReadOnly);
    }
    let target = match rt.lookup_app(sid, token) {
        Ok(t) => t,
        Err(STALE) => return reject(STALE.into()),
        Err(code) => return Err(code.into()),
    };
    let observed = match observe_app(st, rt, cookie, host, sid) {
        Ok(Some(v)) => v,
        Ok(None) => return reject(ActionError::ReadOnly),
        Err(STALE) => return reject(STALE.into()),
        Err(code) => return Err(code.into()),
    };
    if observed.0 != target || observed.1 || observed.2 {
        return reject(STALE.into());
    }
    let (scope, view, fingerprint) = target.binding(text);
    let device_name: String = st
        .store
        .with(|c| {
            c.query_row(
                "SELECT name FROM remote_devices WHERE id=?1",
                [cookie],
                |r| r.get(0),
            )
        })
        .map_err(|_| BUSY)?;
    let row = ledger::NewAction {
        device: actor.to_owned(),
        device_name,
        host: host.into(),
        action: action.into(),
        session: sid.into(),
        scope: scope.clone(),
        view: view.clone(),
        kind: "send".into(),
        fingerprint,
        phase: "reserved".into(),
        created_ms: chrono::Utc::now().timestamp_millis(),
    };
    #[cfg(test)]
    if let Some(hook) = rt
        .app_fixture
        .as_ref()
        .and_then(|f| f.before_reserve.lock().ok()?.take())
    {
        hook();
    }
    let reserved = rt
        .accept(&st.store, |c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            if !authorized(&tx)? {
                return Ok(Some(Err(DENIED)));
            }
            // 原票仍可证明请求归属。工具停用、抢占失败和票据到期均在本事务登记终态。
            let deny = |tx: rusqlite::Transaction<'_>| {
                let fresh = ledger::reject_tx(&tx, &row)?;
                if fresh {
                    register(&tx)?;
                }
                tx.commit()?;
                Ok::<_, rusqlite::Error>(Some(if fresh { Err(STALE) } else { Ok(false) }))
            };
            if !tool_authorized(&tx)?
                || !rt.tool_granted(&tx, token)?
                || rt.app_ticket(sid, token).as_ref() != Ok(&target)
            {
                return deny(tx);
            }
            match ledger::reserve_tx(&tx, &row)? {
                ledger::Reservation::Fresh => {
                    register(&tx)?;
                    tx.commit()?;
                    Ok(Some(Ok(true)))
                }
                ledger::Reservation::Replay(_) => {
                    tx.commit()?;
                    Ok(Some(Ok(false)))
                }
                ledger::Reservation::Conflict => Ok(Some(Err(STALE))),
                ledger::Reservation::Busy => deny(tx),
            }
        })
        .map_err(|_| BUSY)?;
    match reserved {
        Some(Ok(true)) => (),
        Some(Ok(false)) => return Ok(read()?.ok_or(STALE)?),
        Some(Err(code)) => return Err(code.into()),
        None => return reject(rt.current().err().unwrap_or(BUSY).into()),
    }
    let key = (actor, host, action);
    let receipt_target = receipt::Target {
        dir: endpoint.data_root(),
        root: &target.root_conversation_id,
        form: ProcessForm::App,
        scope: &scope,
        view: &view,
    };
    let begun =
        receipt::begin_if(&st.store, key, &receipt_target, true, |_| Ok(true)).map_err(|_| BUSY)?;
    if !begun {
        let _ = st.store.with(|c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            let _ = ledger::settle_tx(&tx, key, "reserved", "notSent", None)?;
            tx.commit()?;
            Ok::<(), rusqlite::Error>(())
        });
        return Ok(read()?.ok_or(BUSY)?);
    }
    let ticket = crate::services::antigravity_control::app::AppTicket {
        target: target.clone(),
        session: sid.into(),
        action: action.into(),
        scope: scope.clone(),
        view: view.clone(),
    };
    let submitted = endpoint
        .accept_submit(st, rt, cookie, token, paired, key, &ticket, text)
        .map_err(|_| BUSY)?;
    if !submitted {
        return Ok(read()?.ok_or(BUSY)?);
    }
    let link = endpoint.record_after_submit(&ticket, text, &receipt_target);
    let links: Vec<receipt::Link> = link.into_iter().collect();
    receipt::reconcile(
        &st.store,
        key,
        &receipt_target,
        false,
        false,
        &links,
        || {
            observe_app(st, rt, cookie, host, sid)
                .ok()
                .flatten()
                .is_some_and(|(now, _, _)| target.follows(&now))
        },
    )
    .map_err(|_| BUSY)?;
    Ok(read()?.ok_or(BUSY)?)
}

#[allow(clippy::too_many_arguments)]
fn query_app(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    actor: &str,
    paired: u64,
    host: &str,
    sid: &str,
    action: &str,
    receipt: Receipt,
) -> Result<Receipt, StatusCode> {
    let Some(endpoint) = app_provider(rt) else {
        return Ok(receipt);
    };
    let Some((t, _, _)) = (match observe_app(st, rt, cookie, host, sid) {
        Ok(v) => v,
        Err(STALE) => return Ok(receipt),
        Err(code) => return Err(code),
    }) else {
        return Ok(receipt);
    };
    let (scope, view, _) = t.binding("");
    let key = (actor, host, action);
    let target = receipt::Target {
        dir: endpoint.data_root(),
        root: &t.root_conversation_id,
        form: ProcessForm::App,
        scope: &scope,
        view: &view,
    };
    let owner = receipt::owner(key, &target);
    let Some(link) = endpoint.link(&owner, &t) else {
        return Ok(receipt);
    };
    receipt::reconcile(&st.store, key, &target, false, false, &[link], || {
        observe_app(st, rt, cookie, host, sid)
            .ok()
            .flatten()
            .is_some_and(|(now, _, _)| t.follows(&now))
    })
    .map_err(|_| BUSY)?;
    stored(st, actor, host, sid, action, paired, None)?.ok_or(StatusCode::NOT_FOUND)
}
