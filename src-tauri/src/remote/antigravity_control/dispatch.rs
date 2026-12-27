#[cfg(test)]
#[path = "dispatch/tests_r4_wp2.rs"]
mod tests_r4_wp2;

pub(super) mod relay;
mod steer;
pub(crate) mod turn_stop;
use crate::services::antigravity_control::queue::Progress;
pub(super) fn has_provider(rt: &Runtime) -> bool {
    provider(rt).is_some()
}

use super::*;
use crate::services::antigravity_cli_setup as setup;
use crate::services::antigravity_control::{evidence::Target, receipt, transport};
use rusqlite::{params, OptionalExtension};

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

use super::wire::SendState;
use crate::services::antigravity_control::trace::{Outcome as TraceOutcome, Span};

struct RegistrationTrace(Option<Span>);
impl RegistrationTrace {
    fn begin(trace: Trace) -> Self {
        Self(Some(trace.begin("C2.01")))
    }
    fn end(&mut self, outcome: TraceOutcome, reason: &str) {
        if let Some(span) = self.0.take() {
            span.end(outcome, reason);
        }
    }
    fn end_error(&mut self, error: &ActionError) {
        match error {
            ActionError::ReadOnly => self.end(TraceOutcome::Blocked, "request_rejected"),
            ActionError::Status(code) => {
                let reason = match *code {
                    StatusCode::CONFLICT => "ticket_stale",
                    StatusCode::FORBIDDEN => "device_unauthorized",
                    StatusCode::GONE => "target_hidden",
                    StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE => "invalid_request",
                    StatusCode::TOO_MANY_REQUESTS => "invalid_request",
                    StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::INTERNAL_SERVER_ERROR
                    | StatusCode::BAD_GATEWAY
                    | StatusCode::GATEWAY_TIMEOUT => {
                        return self.end(TraceOutcome::Unknown, "unavailable")
                    }
                    _ if code.is_client_error() => {
                        return self.end(TraceOutcome::Blocked, "request_rejected")
                    }
                    _ => return self.end(TraceOutcome::Unknown, "unavailable"),
                };
                self.end(TraceOutcome::Blocked, reason);
            }
        }
    }
}
impl Drop for RegistrationTrace {
    fn drop(&mut self) {
        // 任何仍以未提交路径离开的登记尝试都显式落 end，不用 Span 默认 drop/cancelled。
        self.end(TraceOutcome::Blocked, "ledger_unavailable");
    }
}

struct RegistrationTraceSlot(std::cell::RefCell<Option<RegistrationTrace>>);
impl RegistrationTraceSlot {
    fn new() -> Self {
        Self(std::cell::RefCell::new(None))
    }
    fn begin(&self, trace: Trace) {
        let mut slot = self.0.borrow_mut();
        if slot.is_none() {
            *slot = Some(RegistrationTrace::begin(trace));
        }
    }
    fn end(&self, outcome: TraceOutcome, reason: &str) {
        if let Some(mut span) = self.0.borrow_mut().take() {
            span.end(outcome, reason);
        }
    }
    fn end_error(&self, error: &ActionError) {
        if let Some(mut span) = self.0.borrow_mut().take() {
            span.end_error(error);
        }
    }
}

// 暂态存储故障监督重试由 transport/tests 与 flow t11_settle_resume 覆盖。

struct AuthTrace(Option<Span>);
impl AuthTrace {
    fn begin() -> Self {
        Self(Some(Trace::current().begin("C1.04")))
    }
    fn end(&mut self, outcome: TraceOutcome, reason: &str) {
        if let Some(span) = self.0.take() {
            span.end(outcome, reason);
        }
    }
    fn ok(&mut self) {
        self.end(TraceOutcome::Ok, "");
    }
    fn status(&mut self, code: StatusCode) {
        match code {
            StatusCode::CONFLICT => self.end(TraceOutcome::Blocked, "ticket_stale"),
            StatusCode::FORBIDDEN => self.end(TraceOutcome::Blocked, "device_unauthorized"),
            StatusCode::GONE => self.end(TraceOutcome::Blocked, "target_hidden"),
            StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE => {
                self.end(TraceOutcome::Blocked, "invalid_request")
            }
            StatusCode::TOO_MANY_REQUESTS => self.end(TraceOutcome::Blocked, "invalid_request"),
            _ if code.is_server_error() => self.end(TraceOutcome::Unknown, "unavailable"),
            _ => self.end(TraceOutcome::Blocked, "request_rejected"),
        }
    }
}
impl Drop for AuthTrace {
    fn drop(&mut self) {
        // 鉴权/票据阶段未走到显式出口时按受控拒绝结束，不污染后续登记阶段。
        self.end(TraceOutcome::Blocked, "request_rejected");
    }
}
use crate::services::antigravity_control::{
    evidence::operations::{evaluate, Purpose as Qualification, TargetFacts},
    Operation,
};

fn generation() -> String {
    format!("g{:032x}", rand::random::<u128>())
}

// 操作级事实从已核实的窗口/当前操作取得，绝不把只读投影当作票据。
fn message_facts(t: &Target, dev: bool, authorized: bool, ticket: bool) -> TargetFacts {
    let refusal = if dev { send_contract(t).err() } else { None };
    let busy = refusal.filter(|r| matches!(*r, "window_busy" | "decision_pending"));
    TargetFacts {
        paired: true,
        enabled: true,
        config_error: None,
        target_error: refusal.filter(|_| busy.is_none()),
        channel: !dev || setup::dev_test_build_allowed(),
        authorized,
        pending: false,
        busy,
        ticket,
    }
}

/// 只读解释不做服务探测，不签票。正文可独立可信时仍能说明卡在哪一步。
pub(in crate::remote) fn explain(
    st: &RemoteState,
    form: ProcessForm,
    window_error: Option<&'static str>,
) -> OperationStatus {
    let mut status = OperationStatus::new();
    let cli = form == ProcessForm::Cli;
    let intent = st.store.with(setup::read_intent);
    let config = if cli && (window_error.is_some() || intent != Ok(Some(true))) {
        dirs::home_dir().and_then(|home| setup::collect_setup_facts(&home).ok())
    } else {
        None
    };
    let enabled = !cli
        || (can_control(st).unwrap_or(false)
            && match intent {
                Ok(Some(value)) => value,
                Ok(None) => config.as_ref().is_some_and(|c| c.owned && c.complete()),
                Err(_) => false,
            });
    let facts = TargetFacts {
        paired: true,
        enabled,
        config_error: config
            .as_ref()
            .and_then(|c| (!c.complete()).then_some("config_incomplete")),
        target_error: window_error,
        channel: cli && setup::dev_test_build_allowed(),
        authorized: true,
        pending: false,
        busy: None,
        ticket: false,
    };
    status.insert(
        "send",
        evaluate(
            &facts,
            Operation::Send,
            Qualification::Explain,
            &generation(),
        ),
    );
    status
}

/// 签票完成后仅按这个响应的独立授权和对象投影。不存在可信执行器的操作不能借用发送票。
pub(super) fn project(v: &mut ControlView) {
    use SendState::*;
    let generation = generation();
    let state = v.send_state.unwrap_or(BodyOnly);
    let ready = v.binding.is_some();
    let mut facts = TargetFacts {
        paired: state != Unpaired,
        enabled: state != TakeoverDisabled,
        config_error: (state == ConfigIncomplete)
            .then_some(v.reason.unwrap_or("config_incomplete")),
        target_error: (state == WindowUnverified)
            .then_some(v.reason.unwrap_or("window_unverified")),
        channel: state != BodyOnly,
        authorized: state != DeviceUnauthorized,
        pending: state == ActionPending,
        busy: (state == WindowBusy).then_some(match v.reason {
            Some("permit_busy") => "permit_busy",
            Some("decision_pending") => "decision_pending",
            _ if v.pending.is_some() => "decision_pending",
            _ => "window_busy",
        }),
        ticket: ready,
    };
    if state == Ready && (!ready || !v.allowed.contains(&"send")) {
        facts.target_error = Some("window_unverified");
    }
    let decision = evaluate(&facts, Operation::Send, Qualification::Issue, &generation);
    v.send_state = Some(decision.state);
    v.operation_status.insert("send", decision);
    // 旧版只认 root_changed，新版可区分配置目录证据与原会话根。
    if v.reason == Some("config_root_unverified") {
        v.reason = Some("root_changed");
    }
    for op in [
        Operation::Approve,
        Operation::Reject,
        Operation::Answer,
        Operation::Mode,
        Operation::AcceptPlan,
        Operation::ReturnPlan,
        Operation::Stop,
        Operation::Steer,
        Operation::Queue,
        Operation::Attach,
    ] {
        let key = decision_dispatch::op_wire_name(op);
        let facts = TargetFacts {
            paired: true,
            enabled: true,
            config_error: None,
            target_error: None,
            channel: ready && v.allowed.contains(&key),
            authorized: true,
            pending: false,
            busy: None,
            ticket: ready,
        };
        v.operation_status
            .insert(key, evaluate(&facts, op, Qualification::Issue, &generation));
        if op == Operation::Queue {
            let mgmt = TargetFacts {
                channel: ready && v.allowed.contains(&"manageQueue"),
                ..facts
            };
            v.operation_status.insert(
                "manageQueue",
                evaluate(&mgmt, op, Qualification::Issue, &generation),
            );
        }
    }
}

/// 草稿作用域不包含服务出生、发票代、心跳或回合。无精确窗口及实际工作区对象则留空。
#[cfg(any(target_os = "macos", windows))]
pub(in crate::remote) fn draft_scope(
    host: &str,
    device: &str,
    pairing: u64,
    card: &crate::session::Session,
    expected_born: Option<u64>,
) -> Option<String> {
    use crate::monitor::{
        antigravity::statusline::live_sample,
        hook_listener::{cli_root::ConfigRoot, default_events_dir, view},
    };
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let (form, seconds, pid, root) = parse_session_id(&card.id)?;
    if form != ProcessForm::Cli
        || card.pid != pid
        || card.form != form
        || card.agent_type != AgentType::Antigravity
    {
        return None;
    }
    let events = default_events_dir();
    let sample = live_sample(&events, pid, seconds).ok()?;
    let born = sample.view.born;
    let config = ConfigRoot::for_observer(&events)?.fingerprint()?;
    if sample.view.frame.conversation_id != root
        || expected_born.is_some_and(|v| v != born)
        || sample.config_root.as_deref() != Some(&config)
    {
        return None;
    }
    let mut sys = System::new();
    let id = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[id]),
        true,
        ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
    );
    let actual = sys.process(id)?.cwd()?;
    let cwd = std::path::Path::new(&card.project_path);
    if !cwd.is_absolute() || actual.canonicalize().ok()? != cwd.canonicalize().ok()? {
        return None;
    }
    #[cfg(windows)]
    let workspace = {
        use crate::monitor::hook_listener::cli_root::workspace_id;
        let id = workspace_id(actual)?;
        if id != workspace_id(cwd)? {
            return None;
        }
        id.workspace_fingerprint()?
    };
    #[cfg(target_os = "macos")]
    let workspace = {
        use std::os::unix::fs::MetadataExt;
        let dir = cwd.metadata().ok()?;
        if !dir.is_dir() {
            return None;
        }
        format!("{}:{}", dir.dev(), dir.ino())
    };
    let after = live_sample(&events, pid, seconds).ok()?;
    if !sample.view.same_window(&after.view)
        || after.view.order < sample.view.order
        || after.config_root != sample.config_root
        || view::process(pid)?.born != born
    {
        return None;
    }
    Some(ledger::digest(
        "draft-v1",
        &[
            host,
            device,
            &pairing.to_string(),
            "antigravity",
            "cli",
            &config,
            root,
            &pid.to_string(),
            &born.to_string(),
            &workspace,
        ],
    ))
}
#[cfg(not(any(target_os = "macos", windows)))]
pub(in crate::remote) fn draft_scope(
    _: &str,
    _: &str,
    _: u64,
    _: &crate::session::Session,
    _: Option<u64>,
) -> Option<String> {
    None
}

/// 发送资格九态判定输入（纯数据，首个满足条件者胜出）。
#[cfg(test)]
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub(super) struct SendFacts {
    pub paired: bool,
    pub takeover_enabled: bool,
    pub tool_enabled: bool,
    pub config_complete: bool,
    pub window_verified: bool,
    pub body_readable: bool,
    pub send_channel_available: bool,
    pub build_allows_send: bool,
    pub form: ProcessForm,
    pub device_authorized: bool,
    pub dev_test_enabled: bool,
    pub action_pending: bool,
    pub window_busy: bool,
}

#[cfg(test)]
impl Default for SendFacts {
    fn default() -> Self {
        Self {
            paired: true,
            takeover_enabled: true,
            tool_enabled: true,
            config_complete: true,
            window_verified: true,
            body_readable: true,
            send_channel_available: true,
            build_allows_send: true,
            form: ProcessForm::Cli,
            device_authorized: true,
            dev_test_enabled: true,
            action_pending: false,
            window_busy: false,
        }
    }
}

#[cfg(test)]
pub(super) fn classify_send(facts: &SendFacts) -> SendState {
    evaluate(
        &TargetFacts {
            paired: facts.paired,
            enabled: facts.takeover_enabled && facts.tool_enabled,
            config_error: (!facts.config_complete).then_some("config_incomplete"),
            target_error: (!facts.window_verified).then_some("window_unverified"),
            channel: facts.form == ProcessForm::Cli
                && facts.build_allows_send
                && facts.send_channel_available,
            authorized: facts.device_authorized && facts.dev_test_enabled,
            pending: facts.action_pending,
            busy: facts.window_busy.then_some("window_busy"),
            ticket: false,
        },
        Operation::Send,
        Qualification::Issue,
        "",
    )
    .state
}

/// 回执拒绝原因白名单投影（WP3 Task 08）：账本内部 reason 只有命中白名单时才作为
/// `reasonCode` 透传；人工确认、awaitingSubmit、附件标记与未知字符串一律不投影。
pub(crate) fn project_receipt_reason_code(reason: Option<&str>) -> Option<String> {
    const ALLOWED: [&str; 19] = [
        "evidence_conflict",
        "takeover_disabled",
        "config_stale",
        "device_revoked",
        "dev_grant_missing",
        "ticket_stale",
        "cli_unverified",
        "peer_unverified",
        "window_not_connected",
        "magpie_standalone",
        "launch_unverified",
        "window_busy",
        "action_pending",
        "permit_busy",
        "record_binding_failed",
        "watermark_failed",
        "ledger_unavailable",
        "spawn_failed",
        "spawn_uncertain",
    ];
    let code = reason?;
    ALLOWED.contains(&code).then(|| code.to_owned())
}

/// 类型化启动前复核（WP3 Task 08）：只能由本函数构造，封装同一 Target 与实时资格结论；裸 true 不得充当准入。
pub(crate) struct DevLaunchCheck {
    pub target: Target,
    // 持有至原连接批准交接；等待监督者必须先释放，后续实际创建由同一跨进程门保护。
    _gate: transport::LaunchGate,
}

fn send_contract(t: &Target) -> Result<(), &'static str> {
    use crate::services::antigravity_control::{evidence, Operation};
    // 其它客户端的归属不明只阻断新发送，保留本窗契约结论与原动作的读取身份。
    let compatibility = evidence::observed_contract(&t.peer, t.launch, Operation::Send);
    let refusal = t.peer.facts.window.refusal;
    if let Some(reason) = refusal.filter(|r| !matches!(*r, "window_busy" | "decision_pending")) {
        return Err(reason);
    }
    if t.peer.facts.window.install_epoch.is_none() || t.peer.facts.window.config_revision.is_none()
    {
        return Err("install_unknown");
    }
    if let Some(reason) = compatibility.refusal().or(refusal) {
        return Err(reason);
    }
    Ok(())
}

fn verify_dev_launch(
    ctx: &Context<'_>,
    job: &transport::LaunchJob<'_>,
) -> Result<DevLaunchCheck, &'static str> {
    let t = job.target;
    let home = dirs::home_dir().ok_or("config_stale")?;
    let facts = setup::collect_setup_facts(&home).map_err(|_| "config_stale")?;
    let check = || {
        ctx.rt.current().map_err(|_| "ticket_stale")?;
        if transport::tool_changing()
            || t.settings != facts.control_epoch
            || t.settings != crate::services::antigravity_control::config::control_epoch()
        {
            return Err("config_stale");
        }
        ctx.st.store.with(|c| {
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            let _held = crate::r6_harness::held("launch.auth.db");
            match pairing::device_valid_checked(
                c,
                ctx.cookie,
                chrono::Utc::now().timestamp_millis(),
            ) {
                Ok(true) => {}
                Ok(false) => return Err("device_revoked"),
                Err(_) => return Err("ledger_unavailable"),
            }
            if crate::database::dao::board_hidden::is_hidden_conn(c, job.session)
                .map_err(|_| "ledger_unavailable")?
            {
                return Err("target_hidden");
            }
            if setup::resolve_intent(setup::read_intent(c), &facts) != setup::Intent::Enabled {
                return Err("takeover_disabled");
            }
            if !setup::dev_authorized(c, &t.device, &t.host, job.session) {
                return Err("dev_grant_missing");
            }
            if !ledger::granted(c, ctx.cookie, t.pairing as i64).unwrap_or(false)
                || !tool_authorized(c).unwrap_or(false)
                || !ctx.rt.tool_granted(c, ctx.token).unwrap_or(false)
                || ctx.rt.ticket_for(job.session, ctx.token, false).as_ref() != Ok(t)
                || !ctx.rt.can_direct_send(ctx.token)
            {
                return Err("ticket_stale");
            }
            Ok(())
        })
    };
    check()?;
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    crate::r6_harness::before_observation();
    let now = observe(
        ctx.st,
        ctx.rt,
        ctx.cookie,
        &t.host,
        job.session,
        Purpose::Effect,
    )
    .map_err(|code| {
        if code == BUSY {
            "peer_unverified"
        } else if code == DENIED {
            "device_revoked"
        } else {
            "cli_unverified"
        }
    })?;
    let now = now.ok_or("cli_unverified")?;
    let eligibility = evaluate(
        &message_facts(&now, true, true, ctx.rt.can_direct_send(ctx.token)),
        Operation::Send,
        Qualification::Effect,
        "",
    );
    if !eligibility.ready() {
        return Err(eligibility.reason_code);
    }
    if !crate::services::antigravity_control::peer::verify_write_root(&now.peer) {
        return Err("root_changed");
    }
    if now.peer.facts.window.record_id != t.peer.facts.window.record_id {
        return Err("watermark_failed");
    }
    if !now.same_identity(t) || now.order < t.order {
        return Err("ticket_stale");
    }
    if !facts.complete() {
        return Err("config_stale");
    }
    // 长观察期间可能改配置、撤权或停止监听。门内只读现有连接和内存代际。
    if setup::collect_setup_facts(&home).as_ref() != Ok(&facts) {
        return Err("config_stale");
    }
    let gate = transport::lock_launch_gate();
    check()?;
    Ok(DevLaunchCheck {
        target: now,
        _gate: gate,
    })
}

#[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
pub(crate) fn verify_shadow_launch(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    sid: &str,
    token: &str,
) -> Result<(), &'static str> {
    let target = rt.ticket_for(sid, token, false).map_err(|_| "ticket")?;
    let (device, pairing) = auth(st, rt, cookie, &target.host, sid).map_err(|_| "auth")?;
    assert!(rt.can_direct_send(token) && target.device == device && target.pairing == pairing);
    assert!(st.store.with(|c| rt.tool_granted(c, token)).unwrap());
    let delivery =
        uploads::Delivery::prepare(rt, st, &target, "probe", &[], None).map_err(|_| "delivery")?;
    let ctx = Context {
        delivery: &delivery,
        st,
        rt,
        cookie,
        token,
        relay: None,
        steer: None,
    };
    let (scope, view, _) = transport::binding(&target, &delivery.body, &[], false);
    let job = transport::LaunchJob {
        target: &target,
        session: sid,
        action: "r6-probe",
        body: &delivery.body,
        queue_only: false,
        receipt: receipt::Target {
            dir: PRODUCTION_PROVIDER.data_root(),
            root: &target.peer.root,
            form: ProcessForm::Cli,
            scope: &scope,
            view: &view,
        },
    };
    verify_dev_launch(&ctx, &job).map(|_| ())
}

/// 仅影子路由用真实签票登记已有动作和水位。没有任何外部命令或发送路径。
#[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
pub(crate) fn shadow_pending(st: &RemoteState, rt: &Runtime, sid: &str, token: &str) {
    assert!(crate::r6_harness::active() && rt.can_direct_send(token));
    let mut target = rt.ticket_for(sid, token, false).unwrap();
    let legacy = crate::r6_harness::flow::is("t11_legacy");
    if legacy {
        assert_eq!(
            target.launch,
            crate::services::antigravity_control::evidence::Topology::ExplicitServer
        );
        target.launch = crate::services::antigravity_control::evidence::Topology::AutoStart;
    }
    let (scope, view, fingerprint) = transport::binding(&target, "probe", &[], false);
    let row = ledger::NewAction {
        device: target.device.clone(),
        device_name: "shadow".into(),
        host: target.host.clone(),
        action: "prior".into(),
        session: sid.into(),
        scope,
        view,
        kind: "send".into(),
        fingerprint,
        phase: "reserved".into(),
        created_ms: chrono::Utc::now().timestamp_millis(),
    };
    let key = (row.device.as_str(), row.host.as_str(), row.action.as_str());
    let register = |tx: &rusqlite::Transaction<'_>| {
        tx.execute("INSERT INTO agy_http_actions(device,host,action,request_digest,token_digest,pairing) VALUES(?1,?2,?3,?4,?5,?6)",(key.0,key.1,key.2,&row.fingerprint,ledger::digest("token",&[token]),target.pairing as i64))?;
        ledger::record_dev_body(tx, key, &ledger::digest("dev-body", &["probe"]))
    };
    if legacy {
        rt.close();
        st.store.with(|c|{
            let tx=c.unchecked_transaction().unwrap();
            tx.execute_batch("DROP TRIGGER agy_send_hold_release; DROP TABLE agy_send_holds; ALTER TABLE agy_delivery_identity DROP COLUMN binding_version;").unwrap();
            assert_eq!(ledger::reserve_tx(&tx,&row).unwrap(),ledger::Reservation::Fresh);
            register(&tx).unwrap();
            tx.execute("INSERT INTO agy_delivery_identity VALUES(?1,?2,?3,?4,?5)",(key.0,key.1,key.2,transport::physical(&target),ledger::tool_epoch(&tx).unwrap())).unwrap();
            tx.commit().unwrap();
        });
    } else {
        let _fresh = st
            .store
            .with(|c| {
                transport::reserve_direct_with::<rusqlite::Error>(c, &row, &target, |tx, _| {
                    register(tx)
                })
            })
            .unwrap()
            .unwrap();
    }
    let record = receipt::Target {
        dir: &target.peer.binding.config,
        root: &target.peer.root,
        form: ProcessForm::Cli,
        scope: &row.scope,
        view: &row.view,
    };
    let mark = receipt::prepare_watermark(&record).unwrap();
    assert!(
        receipt::begin_prepared_if(&st.store, key, &record, &mark, false, |_| Ok(true)).unwrap()
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    nlink: u64,
    #[cfg(unix)]
    ctime: (i64, i64),
    #[cfg(windows)]
    volume: u32,
    #[cfg(windows)]
    index: (u32, u32),
    #[cfg(windows)]
    creation: (u32, u32),
}

#[cfg(unix)]
fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    Some(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        dev: meta.dev(),
        ino: meta.ino(),
        nlink: meta.nlink(),
        ctime: (meta.ctime(), meta.ctime_nsec()),
    })
}

#[cfg(windows)]
fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
            GETFINALPATHNAMEBYHANDLE_FLAGS,
        },
    };
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let info_meta = file.metadata().ok()?;
    if !info_meta.is_file() {
        return None;
    }
    let expected = std::fs::canonicalize(path).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let mut buf = vec![0u16; 32768];
    let n = unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info).ok()?;
        GetFinalPathNameByHandleW(
            HANDLE(file.as_raw_handle()),
            &mut buf,
            GETFINALPATHNAMEBYHANDLE_FLAGS(0),
        )
    } as usize;
    if n == 0
        || n >= buf.len()
        || info.nNumberOfLinks != 1
        || info.dwFileAttributes & 0x410 != 0
        || expected != std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]))
        || (info.nFileIndexHigh, info.nFileIndexLow) == (0, 0)
        || (
            info.ftCreationTime.dwHighDateTime,
            info.ftCreationTime.dwLowDateTime,
        ) == (0, 0)
    {
        return None;
    }
    Some(FileStamp {
        len: info_meta.len(),
        modified: info_meta.modified().ok(),
        volume: info.dwVolumeSerialNumber,
        index: (info.nFileIndexHigh, info.nFileIndexLow),
        creation: (
            info.ftCreationTime.dwHighDateTime,
            info.ftCreationTime.dwLowDateTime,
        ),
    })
}

#[cfg(not(any(unix, windows)))]
fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    Some(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

#[derive(Clone)]
struct LightIdentity {
    home: std::path::PathBuf,
    config_path: std::path::PathBuf,
    config_stamp: FileStamp,
    helper_path: std::path::PathBuf,
    helper_stamp: FileStamp,
}

impl LightIdentity {
    fn capture(home: &std::path::Path) -> Option<Self> {
        let config_path = crate::monitor::antigravity::statusline::statusline_config_path(home);
        let helper_path = setup::installed_helper_for_home(home);
        Some(Self {
            home: home.to_path_buf(),
            config_path: config_path.clone(),
            config_stamp: file_stamp(&config_path)?,
            helper_path: helper_path.clone(),
            helper_stamp: file_stamp(&helper_path)?,
        })
    }

    // 只读文件身份，不再查询数据库或辅助路径解析（此检查位于写事务内，不能重入 DB 锁）。
    fn current(&self, home: &std::path::Path) -> bool {
        self.home == home
            && file_stamp(&self.config_path).as_ref() == Some(&self.config_stamp)
            && file_stamp(&self.helper_path).as_ref() == Some(&self.helper_stamp)
    }
}

/// 缺键时按受管配置派生的接管资格证据；携带采集时的配置代际、配置事实与轻量文件身份，
/// 写入前在数据库锁外复核仍与实际配置一致，否则保守零写拒绝。
#[derive(Clone)]
struct DerivedTakeover {
    enabled: bool,
    epoch: u64,
    /// `None` 仅用于测试夹具注入；真实派生必须带实际采集的配置事实与文件身份。
    facts: Option<std::sync::Arc<setup::SetupFacts>>,
    light: Option<LightIdentity>,
}

impl DerivedTakeover {
    fn still_current(&self) -> bool {
        if self.epoch != crate::services::antigravity_control::config::control_epoch() {
            return false;
        }
        let Some(old) = &self.facts else {
            return true;
        };
        let Some(home) = dirs::home_dir() else {
            return false;
        };
        match setup::collect_setup_facts(&home) {
            Ok(now) => {
                now.control_epoch == self.epoch
                    && now == **old
                    && now.complete() == old.complete()
                    && setup::resolve_intent(Ok(None), &now)
                        == if self.enabled {
                            setup::Intent::Enabled
                        } else {
                            setup::Intent::Disabled
                        }
            }
            Err(_) => false,
        }
    }

    fn light_current(&self) -> bool {
        if self.epoch != crate::services::antigravity_control::config::control_epoch() {
            return false;
        }
        let Some(old) = &self.light else {
            return self.facts.is_none();
        };
        let Some(home) = dirs::home_dir() else {
            return false;
        };
        old.current(&home)
    }
}

/// 仅缺键时采集受管配置。显式关、损坏及数据库失败都不能借配置推导开启。
fn takeover_fallback(st: &RemoteState, _rt: &Runtime) -> Option<DerivedTakeover> {
    if !matches!(st.store.with(setup::read_intent), Ok(None)) {
        return None;
    }
    #[cfg(test)]
    if _rt.fixture.is_some() || _rt.decisions_only || _rt.pending_fixture.is_some() {
        return Some(DerivedTakeover {
            enabled: true,
            epoch: crate::services::antigravity_control::config::control_epoch(),
            facts: None,
            light: None,
        });
    }
    let home = dirs::home_dir()?;
    let facts = setup::collect_setup_facts(&home).ok()?;
    if facts.control_epoch != crate::services::antigravity_control::config::control_epoch() {
        return None;
    }
    let light = LightIdentity::capture(&home)?;
    Some(DerivedTakeover {
        enabled: setup::resolve_intent(Ok(None), &facts) == setup::Intent::Enabled,
        epoch: facts.control_epoch,
        facts: Some(std::sync::Arc::new(facts)),
        light: Some(light),
    })
}

/// 事务内有效接管意愿：显式键优先；缺键只接受已复核仍匹配当前配置事实的派生证据。
fn takeover_enabled_with(conn: &rusqlite::Connection, derived: Option<&DerivedTakeover>) -> bool {
    match setup::read_intent(conn) {
        Ok(Some(enabled)) => enabled,
        Ok(None) => derived.is_some_and(|d| {
            d.enabled && d.epoch == crate::services::antigravity_control::config::control_epoch()
        }),
        Err(_) => false,
    }
}

fn takeover_enabled_now(st: &RemoteState, rt: &Runtime) -> bool {
    let fallback = takeover_fallback(st, rt);
    st.store
        .with(|c| takeover_enabled_with(c, fallback.as_ref()))
}

/// 配置完整性：与桌面 `status_full_in` / 诊断共用 `local_preflight`（共享档位 + 托管状态行 + 监听器随包版本/权限）。
fn cli_config_complete(_rt: &Runtime) -> bool {
    #[cfg(test)]
    if _rt.fixture.is_some() {
        return true;
    }
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    crate::services::antigravity_remote::local_preflight(&home).is_ok()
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
    observe_detailed(st, rt, cookie, host, sid, purpose, &mut None)
}

fn observe_detailed(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
    purpose: Purpose,
    refusal: &mut Option<&'static str>,
) -> Result<Option<Target>, StatusCode> {
    let identity = auth(st, rt, cookie, host, sid)?;
    let (form, generation, pid, root) = parse_session_id(sid).ok_or(BAD)?;
    let snapshot = st.forced_session_snapshot();
    if purpose == Purpose::Background && snapshot.degraded {
        return Err(BUSY);
    }
    if snapshot.degraded {
        return Err(if purpose == Purpose::Read {
            BUSY
        } else {
            STALE
        });
    }
    ensure_visible(st, sid)?;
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
        #[cfg(any(target_os = "macos", windows))]
        let mut t = if endpoint.requires_dev_authorization() {
            observe_target(card).map_err(|reason| {
                *refusal = Some(reason);
                STALE
            })?
        } else {
            endpoint.observe_card(card)?
        };
        #[cfg(not(any(target_os = "macos", windows)))]
        let mut t = endpoint.observe_card(card)?;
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
        let settings = endpoint.settings(&t);
        if endpoint.requires_dev_authorization() && t.settings != settings {
            return Err(STALE);
        }
        t.settings = settings;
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
    transport::resume_settle_queue();
    let form = parse_session_id(sid).ok_or(BAD)?.0;
    #[cfg(test)]
    if rt.decisions_only && !decision_dispatch::has_any_provider(rt) {
        auth(st, rt, cookie, host, sid)?;
        decision_target(st, rt, cookie, host, sid, false)?;
        return Ok(ControlView::readonly(host, sid, form));
    }
    if form == ProcessForm::App {
        let mut app_v = view_app(st, rt, cookie, host, sid)?;
        app_v.send_state = Some(SendState::BodyOnly);
        return Ok(app_v);
    }
    let mut v = ControlView::readonly(host, sid, form);
    #[cfg(test)]
    if rt.decisions_only || (provider(rt).is_none() && decision_dispatch::has_any_provider(rt)) {
        let _ = decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
        v.send_state = Some(classify_send(&SendFacts {
            tool_enabled: can_control(st)?,
            takeover_enabled: takeover_enabled_now(st, rt),
            form: ProcessForm::App, // 无 CLI 发送提供者：按 body_only 诊断
            ..Default::default()
        }));
        return Ok(v);
    }

    // 第 2 态：工具/接管意愿关闭 → takeover_disabled（200，不签发新票）。
    let tool_ok = can_control(st)?;
    let takeover_ok = takeover_enabled_now(st, rt);
    if !tool_ok || !takeover_ok {
        auth(st, rt, cookie, host, sid)?;
        if !tool_ok {
            rt.invalidate_tickets(None);
        }
        if decision_dispatch::has_any_provider(rt) {
            let _ = decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
        }
        v.send_state = Some(SendState::TakeoverDisabled);
        v.reason = Some("takeover_disabled");
        return Ok(v);
    }
    // 第 3 态：配置不完整 → config_incomplete。
    if !cli_config_complete(rt) {
        auth(st, rt, cookie, host, sid)?;
        if decision_dispatch::has_any_provider(rt) {
            let _ = decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
        }
        v.send_state = Some(SendState::ConfigIncomplete);
        v.reason = Some("config_incomplete");
        return Ok(v);
    }

    // 第 5 态前置（契约优先级 5 body_only 高于 6 device_unauthorized）：
    // 发布构建无开发发送通道或非 macOS/Windows 平台无发送通道时，必须先于 device_unauthorized 判 body_only。
    let provider_ref = provider(rt);
    let build_ok = cfg!(any(target_os = "macos", windows))
        && (!provider_ref.is_some_and(|p| p.requires_dev_authorization())
            || crate::services::antigravity_cli_setup::dev_test_build_allowed());
    let mut refusal = None;
    let target = match observe_detailed(st, rt, cookie, host, sid, Purpose::Read, &mut refusal) {
        Ok(t) => t,
        Err(BUSY) => return Err(BUSY),
        #[cfg(test)]
        Err(STALE) if turn_stop::available(rt) => {
            decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
            v.send_state = Some(if v.pending.is_some() {
                SendState::ActionPending
            } else {
                SendState::WindowUnverified
            });
            return if v.pending.is_some() || v.allowed.contains(&"stop") {
                Ok(v)
            } else {
                Err(STALE)
            };
        }
        #[cfg(test)]
        Err(STALE) if rt.pending_fixture.is_some() && provider(rt).is_some() => {
            let t = observe(st, rt, cookie, host, sid, Purpose::Read)?.ok_or(STALE)?;
            if !matching_pending(rt, &t)?.is_some_and(|p| p.is_some()) {
                return Err(STALE);
            }
            v.view_id = Some(outbox::view_id(&t));
            v.turn = Some(t.turn.clone());
            decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
            v.send_state = Some(SendState::ActionPending);
            return if v.pending.is_some() {
                Ok(v)
            } else {
                Err(STALE)
            };
        }
        Err(STALE) => {
            // 第 4 态：原窗口身份未核实 → 200 + sendState=window_unverified（未配对/撤权已在 auth 返回空体 403）。
            if decision_dispatch::has_any_provider(rt) {
                // 若 decision 原窗目标本身已换代/断开（enrich_view 返回 409），保留旧 409 契约。
                let _ = decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
                if v.pending.is_some() || !v.allowed.is_empty() {
                    v.send_state = Some(SendState::ActionPending);
                    return Ok(v);
                }
            }
            auth(st, rt, cookie, host, sid)?;
            v.send_state = Some(SendState::WindowUnverified);
            v.reason = Some(refusal.unwrap_or("window_unverified"));
            return Ok(v);
        }
        Err(code) => return Err(code),
    };

    if let Some(t) = target.clone() {
        v.turn = Some(t.turn.clone());
        v.view_id = Some(outbox::view_id(&t));
        let provider = provider(rt).ok_or(STALE)?;
        let queue = provider.queue_state(&t)?;
        let scope = transport::binding(&t, "", &[], false).0;
        // 非降级快照统一判定忙闲与根冲突；快照降级视为暂时不可用（503），不冒充不忙。
        let snap = st.forced_session_snapshot();
        if snap.degraded {
            return Err(BUSY);
        }
        let card_busy = snap
            .data
            .sessions
            .iter()
            .find(|s| s.id == sid && s.pid == t.peer.view.pid)
            .map(|s| {
                // 所有非空闲状态（含 Thinking/Compacting/Finished 等）都按忙处理；
                // 只有明确 Idle 且无活跃子 Agent 才允许普通直发，与 Effect 准入同一判据。
                s.status != crate::session::SessionStatus::Idle || s.active_subagent_count > 0
            })
            .unwrap_or(true);
        let root_conflict = matches!(
            t.peer.facts.window.refusal,
            Some("multiple_owners" | "root_changed" | "birth_changed" | "scan_incomplete")
        );
        // 门外采集慢证据：接管意愿推导会取设置锁，不能在持启动门时等待（防与恢复配置 ABBA）。
        #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
        crate::r6_harness::flow::view_before_takeover_fallback();
        let dev_derived = takeover_fallback(st, rt);
        let transcript_exists = if provider.requires_dev_authorization() {
            t.peer.facts.window.record_id.is_some() && t.peer.facts.record == Some(true)
        } else {
            dirs::home_dir()
                .and_then(|h| {
                    crate::monitor::antigravity::transcript::file(
                        &h.join(".gemini/antigravity-cli"),
                        &t.peer.root,
                    )
                    .ok()
                    .flatten()
                })
                .is_some()
        };

        let issue_gate = transport::lock_launch_gate();
        let registration = rt.registration_boundary()?;
        let hold_key = transport::hold_key(&t);
        let memory_busy = transport::tool_changing() || transport::permit_busy_for_root(&hold_key);
        let (generation, pending_turn, enqueue, action_pending, resource_busy) = st
            .store
            .with(|c| {
                let generation = turn_stop::generation(c, host, &scope)?;
                let pending_turn = turn_stop::unsettled(c, host, &scope)?;
                let root_held = ledger::root_hold_active(c, host, &hold_key, &t.peer.root)?;
                let enqueue = turn_stop::can_add(c, &t, queue == Some(true), pending_turn)?;
                let blocked = outbox::blocked(c, host, &scope)?;
                Ok::<_, rusqlite::Error>((
                    generation,
                    pending_turn,
                    enqueue,
                    blocked || pending_turn || root_held,
                    memory_busy || ledger::client::busy(c)?,
                ))
            })
            .map_err(|_| BUSY)?;

        // 契约优先级：6 device_unauthorized > 7 action_pending > 8 window_busy > 9 ready。
        v.read_level = Some(
            if transcript_exists && !root_conflict && t.peer.facts.window.refusal.is_none() {
                "verified_live_target"
            } else if transcript_exists {
                "verified_record"
            } else {
                "summary"
            },
        );

        let mut facts = message_facts(&t, provider.requires_dev_authorization(), false, false);
        facts.channel &= build_ok;
        facts.pending = action_pending;
        if resource_busy {
            facts.busy.get_or_insert("permit_busy");
        }
        if card_busy || queue == Some(true) {
            facts.busy.get_or_insert("window_busy");
        }
        let dev_ok = !provider.requires_dev_authorization()
            || st.store.with(|c| {
                crate::services::antigravity_cli_setup::dev_authorized(c, &t.device, &t.host, sid)
                    && takeover_enabled_with(c, dev_derived.as_ref())
            });
        facts.authorized = dev_ok;
        let decision = evaluate(&facts, Operation::Send, Qualification::Issue, "");
        let availability = Trace::current().begin("D2.03");
        if decision.ready() {
            availability.ok()
        } else {
            availability.end(
                Outcome::Blocked,
                if resource_busy {
                    "permit_busy"
                } else {
                    "waiting_response"
                },
            );
        }
        let send_state = decision.state;
        v.send_state = Some(send_state);
        let window_busy = send_state == SendState::WindowBusy;
        if !decision.ready()
            && (provider.requires_dev_authorization()
                || !matches!(send_state, SendState::ActionPending | SendState::WindowBusy))
        {
            drop(registration);
            drop(issue_gate);
            v.reason = Some(decision.reason_code);
            v.phase = if facts.busy.is_some() {
                "busy"
            } else {
                "unknown"
            };
            if decision_dispatch::has_any_provider(rt) {
                decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
            }
            return Ok(v);
        }
        // 仅在窗口确实空闲、无待核对/根冲突（即 ready）时签发带 `send` 的普通消息票；
        // 其余情形保留 viewId/turn 供诊断，非 ready 时不签发 `send` 票据（也不因 busy 销毁已有 queue 能力）。
        let want_send = send_state == SendState::Ready;
        {
            // binding 仅作为当前窗口视图身份票据；是否允许发送完全由 `allowed` 与 POST 复核决定。
            // 非 ready 时绝不向 `allowed` 写入 `send`。
            let attach = !pending_turn && attachment_allowed(rt);
            let token = rt.issue_scoped_message_ticket(
                sid,
                t.clone(),
                queue.is_some(),
                attach,
                generation,
                enqueue,
                want_send,
            )?;
            v.binding = Some(token);
            if want_send {
                v.allowed.push("send");
            }
            v.phase = "idle";
            v.reason = None;
            if let Some(running) = queue {
                if !root_conflict {
                    v.allowed
                        .push(if enqueue { "queue" } else { "manageQueue" });
                }
                if running {
                    v.phase = "busy";
                }
                let page = outbox::page(st, &t, sid, None)?;
                if page.waiting || page.paused || page.reason.is_some() || !page.items.is_empty() {
                    v.allowed.retain(|op| *op != "send")
                }
                if page.can_resume && page.reason.is_some() {
                    if let Some(b) = v.binding.as_deref() {
                        rt.bind_resume(b, &page.revision)?;
                    }
                }
                v.outbox = Some(page);
            }
            if attach && !root_conflict {
                v.allowed.push("attach");
            }
        }
        if !want_send {
            // 非 ready：即使 binding 存在，也绝不携带 send 资格，界面不显示输入框。
            v.allowed.retain(|op| *op != "send");
            v.phase = if window_busy { "busy" } else { "idle" };
            if send_state == SendState::WindowBusy || send_state == SendState::ActionPending {
                v.reason = Some(if send_state == SendState::WindowBusy {
                    "busy"
                } else {
                    "action_pending"
                });
            }
        }
        drop(issue_gate);
        if auth(st, rt, cookie, host, sid)? != (t.device.clone(), t.pairing) {
            return Err(DENIED);
        }
    } else {
        v.send_state = Some(SendState::WindowUnverified);
    }
    if decision_dispatch::has_any_provider(rt) {
        let _ = decision_dispatch::enrich_view(st, rt, cookie, host, sid, form, &mut v)?;
    }
    // ready 必须与最终 allowed 含 send 一致；若后续 enrich/outbox 移除了 send，收回直发标记与票据直发资格。
    if v.send_state == Some(SendState::Ready) && !v.allowed.contains(&"send") {
        v.send_state = Some(if v.reason == Some("action_pending") {
            SendState::ActionPending
        } else {
            SendState::WindowBusy
        });
        if let Some(b) = v.binding.as_deref() {
            rt.deny_direct_send(b);
        }
    }
    Ok(v)
}

fn stored_on(
    c: &rusqlite::Connection,
    actor: &str,
    host: &str,
    sid: &str,
    action: &str,
    paired: u64,
    request: Option<(&str, &str, Option<String>)>,
) -> Result<Option<Receipt>, StatusCode> {
    let row = c
        .query_row(
            "SELECT a.session,a.phase,h.request_digest,h.token_digest,h.pairing,a.fingerprint,a.reason,j.stage,b.phase
         FROM agy_actions a LEFT JOIN agy_http_actions h USING(device,host,action)
         LEFT JOIN agy_steer j ON j.device=a.device AND j.host=a.host AND j.action=a.action AND j.path='afterStop'
         LEFT JOIN agy_actions b ON b.device=j.device AND b.host=j.host AND b.action=j.source_action
         WHERE a.device=?1 AND a.host=?2 AND a.action=?3",
            (actor, host, action),
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?.zip(r.get::<_, Option<String>>(8)?),
                ))
            },
        )
        .optional()
        .map_err(|_| BUSY)?;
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
        "notSent" | "queued" | "accepted" | "applied" | "observed" | "unknown" | "takenBack"
        | "retracted" => phase.as_str(),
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
        manual_confirmed: reason.as_deref() == Some("manualConfirm"),
        manual_not_observed: reason.as_deref() == Some("manualNotObserved"),
        reason_code: project_receipt_reason_code(reason.as_deref()),
    }))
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
    st.store
        .with(|c| stored_on(c, actor, host, sid, action, paired, request))
}

fn verify_follower_host(host: &str, sid: &str) -> Result<(), StatusCode> {
    // 稳定主机身份已在进入等待前由 verify_host 核实（安装级身份运行期不变）；
    // 跟随者循环只重查会话范围与请求形状，不再调用 host_source 借库阻塞预算。
    if !api::candidate_scope_allows_session("antigravity", sid) {
        return Err(DENIED);
    }
    if !id(host) || sid.len() > 512 || parse_session_id(sid).is_none() {
        return Err(BAD);
    }
    Ok(())
}

enum StoreRead {
    Receipt(Option<Receipt>),
    Rejected(StatusCode),
    Busy,
}

enum PollRead {
    Found(Receipt),
    Empty,
    Busy,
}

struct ReadAuth<'a> {
    actor: &'a str,
    host: &'a str,
    sid: &'a str,
    action: &'a str,
    paired: u64,
    cookie: &'a str,
    digest: &'a str,
    token_digest: &'a str,
    global: bool,
    board_hidden: bool,
}

/// 单次短读不等待：SQLite busy/锁占用归为暂忙由调用者有界重读，明确拒绝单独返回。
fn read_authorized(
    c: &rusqlite::Connection,
    a: &ReadAuth<'_>,
    live_fp: Option<String>,
) -> rusqlite::Result<StoreRead> {
    if crate::database::dao::board_hidden::is_hidden_conn(c, a.sid)? || a.board_hidden {
        return Ok(StoreRead::Rejected(StatusCode::GONE));
    }
    if !ledger::control_ready(c, a.global)? {
        return Ok(StoreRead::Busy);
    }
    if !pairing::device_valid_checked(c, a.cookie, chrono::Utc::now().timestamp_millis())? {
        return Ok(StoreRead::Rejected(DENIED));
    }
    let paired_now: i64 = ledger::grant(c, a.cookie)?;
    if paired_now as u64 != a.paired || ledger::device_key(a.cookie) != a.actor {
        return Ok(StoreRead::Rejected(DENIED));
    }
    match stored_on(
        c,
        a.actor,
        a.host,
        a.sid,
        a.action,
        a.paired,
        Some((a.digest, a.token_digest, live_fp)),
    ) {
        Ok(receipt) => Ok(StoreRead::Receipt(receipt)),
        // stored_on 仅把 SQLite 读取失败折叠为 BUSY；其余为明确拒绝。
        Err(BUSY) => Ok(StoreRead::Busy),
        Err(code) => Ok(StoreRead::Rejected(code)),
    }
}

fn read_no_wait(c: &rusqlite::Connection, a: &ReadAuth<'_>, live_fp: Option<String>) -> StoreRead {
    match ledger::without_wait(c, || read_authorized(c, a, live_fp)) {
        Ok(state) => state,
        Err(_) => StoreRead::Busy,
    }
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

// 稳定身份必须一致；状态行普通刷新只推进观察顺序（order），不改变目标归属。
// 运行条件/身份字段（程序、工作区、会话根、服务代际、设备/主机/配对等）必须完全相等。
fn receipt_ownership(original: &Target, current: Option<Target>) -> receipt::Ownership {
    use receipt::Ownership;
    let Some(now) = current.filter(|now| follows(original, now)) else {
        return Ownership::Invalid;
    };
    // 另一窗口缺帧会使新票被拒；独立观察的原窗、服务和正式记录身份仍可用于旧动作。
    match (
        original.peer.facts.window.refusal,
        now.peer.facts.window.refusal,
    ) {
        (Some("multiple_owners"), _) | (_, Some("multiple_owners")) => Ownership::Competing,
        (Some("config_root_unverified"), _) | (_, Some("config_root_unverified")) => {
            Ownership::Invalid
        }
        _ => Ownership::Valid,
    }
}

fn follows(original: &Target, current: &Target) -> bool {
    if current.order < original.order {
        return false;
    }
    let mut prior = original.clone();
    prior.listener = current.listener;
    prior.settings = current.settings;
    if current.order == original.order {
        // 同一观察顺序内只允许普通状态刷新；回合号变化必须有更新的观察顺序佐证。
        return current.turn == original.turn && &prior == current;
    }
    // 投递后同一原窗进入真实新回合（order 与 turn 一起推进）属于正常推进。
    prior.order = current.order;
    prior.turn = current.turn.clone();
    &prior == current
}

fn spawn_worker(
    work: impl FnOnce() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if crate::r6_harness::flow::fail_spawn() {
        return Err(std::io::Error::other("shadow"));
    }
    std::thread::Builder::new()
        .name("agy-send".into())
        .spawn(work)
}

pub(crate) fn dispatch(
    st: &Arc<RemoteState>,
    rt: &Arc<Runtime>,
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
    st: &Arc<RemoteState>,
    rt: &Arc<Runtime>,
    cookie: &str,
    input: Input<'_>,
) -> Result<Receipt, ActionError> {
    transport::resume_settle_queue();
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
    let mut auth_span = AuthTrace::begin();
    let (actor, paired) = match verify_origin(st, cookie, host, sid) {
        Ok(identity) => identity,
        Err(code) => {
            auth_span.status(code);
            return Err(code.into());
        }
    };
    if let Err(code) = ensure_visible(st, sid) {
        auth_span.status(code);
        return Err(code.into());
    }
    // R3 Task 09：每个阶段都有明确内部结果（脱敏：仅阶段名，不含正文/完整 ID）。
    log::debug!("antigravity stage=request_received kind=action");
    if let Input::Action(a) = input {
        if decision_dispatch::is_decision_action(a) {
            auth_span.ok();
            return decision_dispatch::dispatch_decision(st, rt, cookie, a);
        }
    }
    if let Err(code) = rt.throttle(&actor) {
        auth_span.status(code);
        return Err(code.into());
    }
    if parse_session_id(sid).ok_or(BAD)?.0 == ProcessForm::App {
        auth_span.ok();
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
    let read_auth = || ReadAuth {
        actor: actor.as_str(),
        host,
        sid,
        action,
        paired,
        cookie,
        digest: &digest,
        token_digest: &token_digest,
        global: matches!(st.store, pairing::DeviceStore::Global),
        board_hidden: !matches!(st.store, pairing::DeviceStore::Global)
            && (st.board_hidden_ids)().iter().any(|s| s == sid),
    };
    let read = || {
        rt.current()?;
        verify_host(st, host, sid)?;
        let live_fp = rt.lookup(sid, token).ok().map(|t| binding(&t).2);
        let auth = read_auth();
        let result = st.store.with(|c| match read_authorized(c, &auth, live_fp) {
            Ok(StoreRead::Receipt(receipt)) => Ok(receipt),
            Ok(StoreRead::Rejected(code)) => Err(code),
            Ok(StoreRead::Busy) => Err(BUSY),
            Err(_) => Err(BUSY),
        });
        rt.current()?;
        result
    };
    let bounded_read = |deadline: std::time::Instant,
                        follower: bool|
     -> Result<Option<Receipt>, StatusCode> {
        loop {
            if std::time::Instant::now() >= deadline {
                return Err(BUSY);
            }
            rt.current()?;
            if follower {
                verify_follower_host(host, sid)?;
            } else {
                verify_host(st, host, sid)?;
            }
            let live_fp = rt.lookup(sid, token).ok().map(|t| binding(&t).2);
            let auth = read_auth();
            match st.store.try_available(|c| read_no_wait(c, &auth, live_fp)) {
                Ok(Some(StoreRead::Receipt(receipt))) => {
                    rt.current()?;
                    return Ok(receipt);
                }
                Ok(Some(StoreRead::Rejected(code))) => {
                    rt.current()?;
                    return Err(code);
                }
                Ok(Some(StoreRead::Busy)) | Ok(None) => {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        return Err(BUSY);
                    }
                    std::thread::sleep(remaining.min(std::time::Duration::from_millis(2)));
                }
                Err(()) => return Err(BUSY),
            }
        }
    };
    // 仅在明确无行或找到回执时结束；SQLite 暂忙在剩余预算内重试。
    let read_settled = |deadline: std::time::Instant| -> Result<Option<Receipt>, StatusCode> {
        loop {
            if std::time::Instant::now() >= deadline {
                return Err(BUSY);
            }
            rt.current()?;
            verify_follower_host(host, sid)?;
            let live_fp = rt.lookup(sid, token).ok().map(|t| binding(&t).2);
            let auth = read_auth();
            match st.store.try_available(|c| read_no_wait(c, &auth, live_fp)) {
                Ok(Some(StoreRead::Receipt(receipt))) => {
                    rt.current()?;
                    return Ok(receipt);
                }
                Ok(Some(StoreRead::Rejected(code))) => {
                    rt.current()?;
                    return Err(code);
                }
                Ok(Some(StoreRead::Busy)) | Ok(None) => {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        return Err(BUSY);
                    }
                    std::thread::sleep(remaining.min(std::time::Duration::from_millis(2)));
                }
                Err(()) => return Err(BUSY),
            }
        }
    };
    let try_read_once = |deadline: std::time::Instant| -> Result<PollRead, StatusCode> {
        if std::time::Instant::now() >= deadline {
            return Ok(PollRead::Busy);
        }
        rt.current()?;
        verify_follower_host(host, sid)?;
        let live_fp = rt.lookup(sid, token).ok().map(|t| binding(&t).2);
        let auth = read_auth();
        match st.store.try_available(|c| read_no_wait(c, &auth, live_fp)) {
            Ok(Some(StoreRead::Receipt(Some(receipt)))) => {
                rt.current()?;
                Ok(PollRead::Found(receipt))
            }
            Ok(Some(StoreRead::Receipt(None))) => Ok(PollRead::Empty),
            Ok(Some(StoreRead::Busy)) | Ok(None) => Ok(PollRead::Busy),
            Ok(Some(StoreRead::Rejected(code))) => {
                rt.current()?;
                Err(code)
            }
            Err(()) => Err(BUSY),
        }
    };
    // 已登记原动作先按原请求与当前授权读取（旧监听停服也保留读取核对能力）。
    let closed = match read() {
        Ok(Some(old)) => {
            auth_span.ok();
            return Ok(old);
        }
        Ok(None) => false,
        Err(STALE) if rt.current() == Err(STALE) => true,
        Err(code) => {
            auth_span.status(code);
            return Err(code.into());
        }
    };
    // 无提供者，或生产提供者尚未取得本设备/主机/会话的开发实测授权时，
    // 不因收到格式正确的请求而启动客户端，也不写入动作账本。
    let Some(provider_now) = observation_provider(rt) else {
        auth_span.end(TraceOutcome::Blocked, "request_rejected");
        return Err(ActionError::ReadOnly);
    };
    let fallback = provider_now
        .requires_dev_authorization()
        .then(|| takeover_fallback(st, rt))
        .flatten();
    let requires_dev = provider_now.requires_dev_authorization();
    if requires_dev
        && !st.store.with(|c| {
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            let _held = crate::r6_harness::held("post.auth.db");
            crate::services::antigravity_cli_setup::dev_authorized(c, &actor, host, sid)
                && takeover_enabled_with(c, fallback.as_ref())
        })
    {
        log::info!("antigravity stage=qualification_denied reason=dev_test_required");
        auth_span.end(TraceOutcome::Blocked, "device_unauthorized");
        return Err(ActionError::ReadOnly);
    }
    log::debug!("antigravity stage=qualification_granted");
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    crate::r6_harness::flow::after_post_authorization();
    if (queue_only || revision.is_some())
        && (!token.starts_with("q-") || parse_session_id(sid).ok_or(BAD)?.0 != ProcessForm::Cli)
    {
        auth_span.end(TraceOutcome::Blocked, "request_rejected");
        return Err(ActionError::ReadOnly);
    }
    // 决定票也有同源签名，不能用来登记普通发送。
    if !(token.starts_with("s-") || token.starts_with("q-"))
        || !runtime::issued_for(token, &actor, host, sid, paired)
    {
        auth_span.end(TraceOutcome::Blocked, "ticket_stale");
        return Err(STALE.into());
    }
    // 鉴权与票据在此边界结束；后续登记/派发失败由各自节点记录，不污染 C1.04。
    auth_span.ok();
    // 同设备/主机/动作 ID 的并发登记在签发归属核实后、任何拒绝写入前归并：
    // 首个请求独占登记权，跟随者只按原请求/授权读取原动作，不晋升为执行者。
    let flight_deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let action_flight =
        match runtime::enter_action(rt, (actor.clone(), host.to_owned(), action.to_owned())) {
            runtime::ActionFlightEntry::Leader(guard) => {
                #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
                if crate::r6_harness::flow::flight_leader_wait() {
                    return Err(BUSY.into());
                }
                guard
            }
            runtime::ActionFlightEntry::Follower(follower) => {
                #[cfg(test)]
                rt.test_probe.note_follower();
                // 等待方不持数据库/启动门；每次短等前后仅非阻塞复核当前授权、撤权、隐藏、
                // 控制代际与既有原动作回执。首个请求登记即止等；未登记失败不晋升执行。
                loop {
                    match try_read_once(flight_deadline) {
                        Ok(PollRead::Found(existing)) => return Ok(existing),
                        Ok(PollRead::Empty) | Ok(PollRead::Busy) => {}
                        Err(code) => return Err(code.into()),
                    }
                    if std::time::Instant::now() >= flight_deadline {
                        return match bounded_read(flight_deadline, true) {
                            Ok(Some(existing)) => Ok(existing),
                            Ok(None) => Err(BUSY.into()),
                            Err(code) => Err(code.into()),
                        };
                    }
                    let remaining =
                        flight_deadline.saturating_duration_since(std::time::Instant::now());
                    match follower.poll(remaining.min(std::time::Duration::from_millis(25))) {
                        runtime::FollowerState::Pending => {}
                        runtime::FollowerState::Registered => {
                            return match bounded_read(flight_deadline, true) {
                                Ok(Some(existing)) => Ok(existing),
                                Ok(None) => Err(BUSY.into()),
                                Err(code) => Err(code.into()),
                            };
                        }
                        runtime::FollowerState::Waited => {
                            // 首个请求未登记已结束：同截止时间只读核对，SQLite 暂忙继续在预算内重试，
                            // 只在明确无行/明确拒绝时结束，绝不晋升执行或写拒绝行。
                            return match read_settled(flight_deadline) {
                                Ok(Some(existing)) => Ok(existing),
                                Ok(None) => Err(BUSY.into()),
                                Err(code) => Err(code.into()),
                            };
                        }
                    }
                }
            }
        };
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
    let registration = RegistrationTraceSlot::new();
    let reject = |error: ActionError| -> Result<Receipt, ActionError> {
        registration.begin(Trace::current());
        let outcome = (|| -> Result<Receipt, ActionError> {
            // 已验证签发归属。旧监听关闭后仅可登记拒绝，设备与配对代在事务中复核。
            // 先完成可能阻塞的 host_source/主机核实，再做配置事实与文件身份复核。
            verify_host(st, host, sid)?;
            let current_fallback = fallback.clone().filter(|d| d.still_current());
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            crate::r6_harness::flow::after_still_current();
            let inserted = st
                .store
                .with(|c| -> Result<bool, ActionError> {
                    let tx = rusqlite::Transaction::new_unchecked(
                        c,
                        rusqlite::TransactionBehavior::Immediate,
                    )?;
                    // 写事务取得后再做轻量文件身份复核：等待借库/取锁期间的漂移也会零写失败。
                    let current_fallback = current_fallback.filter(|d| d.light_current());
                    if !authorized(&tx)? {
                        return Err(DENIED.into());
                    }
                    if crate::database::dao::board_hidden::is_hidden_conn(&tx, sid)? {
                        return Err(StatusCode::GONE.into());
                    }
                    // 拒绝登记同样要求当前操作资格仍有效；配对尚在但开发授权/接管已撤销时不写拒绝账。
                    if requires_dev
                        && (!setup::dev_authorized(&tx, &actor, host, sid)
                            || !takeover_enabled_with(&tx, current_fallback.as_ref()))
                    {
                        return Err(ActionError::ReadOnly);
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
                        if let Some(index) = invalid_attachment.get() {
                            ledger::checked(tx.execute("UPDATE agy_actions SET reason=?4 WHERE device=?1 AND host=?2 AND action=?3 AND phase='notSent'", (&actor, host, action, format!("attachment:{index}")))?)?;
                        }
                    }
                    tx.commit()?;
                    Ok(fresh)
                })?;
            if inserted {
                Err(error)
            } else {
                Ok(read()?.ok_or(STALE)?)
            }
        })();
        match &outcome {
            Ok(_) => registration.end(TraceOutcome::Ok, ""),
            Err(e) => registration.end_error(e),
        }
        outcome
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
        if provider.requires_dev_authorization()
            && kind == "send"
            && (!evaluate(
                &message_facts(&observed, true, true, rt.can_direct_send(token)),
                Operation::Send,
                Qualification::Register,
                "",
            )
            .ready()
                || !crate::services::antigravity_control::peer::verify_write_root(&observed.peer))
        {
            return Err(STALE);
        }
        if !observed.same_identity(&target) || observed.order < target.order {
            return Err(STALE.into());
        }
        let ticket_target = rt.lookup(sid, token)?;
        if !ticket_target.same_identity(&target) {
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
    registration.begin(Trace::current());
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
        if kind == "send" && !queue_only && revision.is_none() && queue != Some(true) {
            // 只有确实会进入普通直发分支时才要求直发资格；q- 票在队列忙/阻塞时走入队分支。
            let blocked_now = st
                .store
                .with(|c| outbox::blocked(c, host, &row.scope).unwrap_or(true));
            if !blocked_now && !rt.can_direct_send(token) {
                return reject(STALE.into());
            }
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
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            crate::r6_harness::before_registration();
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            crate::r6_harness::flow::before_stored_conflict(&actor, host, sid, action);
            let loop_fallback = fallback.clone().filter(|d| d.still_current());
            let mut missed = false;
            let result = rt.accept_turn(&st.store, &mut missed, |c| {
                #[cfg(test)]
                rt.test_probe.note_effect();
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
                        if crate::database::dao::board_hidden::is_hidden_conn(tx, sid)? {
                            return Err(StatusCode::GONE.into());
                        }
                        if provider.requires_dev_authorization()
                            && (!setup::dev_authorized(tx, &actor, host, sid)
                                || !takeover_enabled_with(
                                    tx,
                                    loop_fallback.as_ref().filter(|d| d.light_current()),
                                ))
                        {
                            return Err(ActionError::ReadOnly);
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
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            if result.as_ref().is_ok_and(|v| v.is_none()) {
                crate::r6_harness::flow::missed();
            }
            if missed && result.as_ref().is_ok_and(|v| v.is_none()) {
                #[cfg(test)]
                rt.test_probe.note_missed();
                // 设备库短暂被占用时 effect 尚未调用；退出全部守卫后再只读核对原动作，
                // 不把真实忙碌结算成拒绝记录，也不在未持有连接时强行登记第二份。
                retries += 1;
                if retries > 3 {
                    return Err(BUSY.into());
                }
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                match bounded_read(deadline, false) {
                    Ok(Some(existing)) => return Ok(existing),
                    Ok(None) => {}
                    Err(STALE) => return Err(STALE.into()),
                    Err(code) => return Err(code.into()),
                }
                if std::time::Instant::now() >= deadline {
                    return Err(BUSY.into());
                }
                match current(Purpose::Local) {
                    Ok(_) => (),
                    Err(STALE) => return reject(STALE.into()),
                    Err(code) => return Err(code.into()),
                }
                continue;
            }
            result?
        };
        // 回调总是包装 Some，即使 SQL、审计、CAS 或权限检查失败也绝不再次登记。
        if attempt.is_some() || queue.is_none() || retries >= 3 {
            break (attempt, delivery);
        }
        retries += 1;
        if let Err(code) = rt.wait_for_registration(&st.store) {
            return Err(code.into());
        }
        match current(Purpose::Local) {
            Ok(_) => (),
            Err(STALE) => return reject(STALE.into()),
            Err(code) => return Err(code.into()),
        }
    };
    if matches!(&reservation, Some(Ok(_))) {
        // 原动作已登记（或已在），不必等后续派发/执行结束才让同键请求核对回执。
        action_flight.registered();
    }
    let mut fresh = match reservation {
        Some(Ok(outbox::Registered::Direct(f))) => {
            registration.end(TraceOutcome::Ok, "");
            f
        }
        Some(Ok(outbox::Registered::Stored)) => {
            // 先读原登记，避免接力认领与本次 POST 的只读复核争用配对库。
            // 已提交编辑由 outbox 在最后一次复核后唤醒。这里读失败也必须唤醒。
            let result = read();
            if revision.is_none() || !matches!(&result, Ok(Some(r)) if r.state == "applied") {
                rt.wake();
            }
            let outcome = if revision.is_some() {
                result
                    .map_err(|code| {
                        if code == STALE {
                            ActionError::Status(BUSY)
                        } else {
                            ActionError::Status(code)
                        }
                    })
                    .and_then(|receipt| receipt.ok_or(ActionError::Status(BUSY)))
            } else {
                result
                    .map_err(ActionError::Status)
                    .and_then(|receipt| receipt.ok_or(ActionError::Status(STALE)))
            };
            match outcome {
                Ok(receipt) => {
                    registration.end(TraceOutcome::Ok, "");
                    return Ok(receipt);
                }
                Err(error) => {
                    registration.end_error(&error);
                    return Err(error);
                }
            }
        }
        Some(Err(ActionError::Status(STALE))) => return reject(STALE.into()),
        Some(Ok(outbox::Registered::Rejected)) => {
            registration.end(TraceOutcome::Blocked, "request_rejected");
            return Err(STALE.into());
        }
        Some(Err(e)) => {
            registration.end_error(&e);
            return Err(e);
        }
        None => {
            if rt.current().is_err() {
                return reject(STALE.into());
            }
            // 控制库暂未就绪或接受未进入回调是暂忙，不得借拒绝路径写业务行。
            registration.end(TraceOutcome::Unknown, "unavailable");
            return Err(BUSY.into());
        }
    };
    log::debug!("antigravity stage=action_registered phase=reserved");
    if fresh.seal_render(text, object_ids, &delivery.body).is_err() {
        // 尚未进入执行器：用原 Fresh 结算未发，避免留在 reserved（reject 只处理新键）。
        transport::abort_not_sent(&st.store, fresh, "reserved", None)?;
        return Err(STALE.into());
    }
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
    // 生产开发实测：投递后允许同一原窗正常推进回合（follows），夹具保持原 Effect 语义。
    let post = |purpose: Purpose| -> Result<Target, StatusCode> {
        if provider.requires_dev_authorization() {
            let now = observe(st, rt, cookie, host, sid, Purpose::Read)?.ok_or(STALE)?;
            if follows(&target, &now) {
                return Ok(now);
            }
            return Err(STALE.into());
        }
        current(purpose)
    };
    if provider.detached() {
        // R3 Task 10：动作已可靠登记（Fresh），立即返回动作 ID；官方客户端调用在后台
        // 执行，手机按动作 ID 查询结果。网络中断不取消已登记动作，重复查询不创建第二个任务。
        let st_bg = Arc::clone(st);
        let rt_bg = Arc::clone(rt);
        let cookie_bg = cookie.to_owned();
        let host_bg = host.to_owned();
        let sid_bg = sid.to_owned();
        let token_bg = token.to_owned();
        let action_bg = action.to_owned();
        let target_bg = target.clone();
        let body_bg = delivery.body.clone();
        let delivery_bg = delivery.clone();
        let dir_bg = provider.data_root().to_path_buf();
        let root_bg = target.peer.root.clone();
        let scope_bg = row.scope.clone();
        let view_bg = row.view.clone();
        // 先捕获登记时回执再启线程，保证 Fresh POST 返回登记时的 checking（不被后台快速结算改写）。
        let read_first = || {
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            if crate::r6_harness::flow::read_first_failure() {
                return Err(BUSY);
            }
            read()
        };
        let first_receipt = match read_first() {
            Ok(Some(r)) => r,
            _ => {
                // 首包读取失败：尚未创建任何客户端，必须结算本动作避免无人负责的 reserved。
                // 未发生后台交接，C2.02 明确 skip，不冒充交接失败。
                Trace::current().skip("C2.02", "ledger_unavailable");
                let settled = transport::abort_not_sent(
                    &st.store,
                    fresh,
                    "reserved",
                    Some("ledger_unavailable"),
                );
                if let Err(e) = settled {
                    log::warn!("Antigravity 首包失败后结算 notSent 也失败，保留恢复路径: {e}");
                }
                return Err(BUSY.into());
            }
        };
        let handoff_span = Trace::current().begin("C2.02");
        let fresh_slot = std::sync::Arc::new(std::sync::Mutex::new(Some(fresh)));
        let fresh_slot_bg = fresh_slot.clone();
        let worker_trace = handoff_span
            .context()
            .on(crate::services::antigravity_control::trace::Side::Worker);
        let spawn_result = spawn_worker(move || {
            worker_trace.scope(|| {
                #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
                crate::r6_harness::flow::worker(sid_bg.as_str());
                let fresh = fresh_slot_bg
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .expect("fresh slot occupied");
                let Some(provider) = observation_provider(&rt_bg) else {
                    if let Err(e) = receipt::finalize_unknown_release(
                        &st_bg.store,
                        (&target_bg.device, &target_bg.host, &action_bg),
                        receipt::ReceiptReason::Unconfirmed,
                        &target_bg.device,
                        &target_bg.host,
                        &action_bg,
                    ) {
                        log::warn!("Antigravity 后台执行缺少提供者，结算失败: {e}");
                    }
                    return;
                };
                let job = transport::LaunchJob {
                    target: &target_bg,
                    session: &sid_bg,
                    action: &action_bg,
                    body: &body_bg,
                    queue_only: false,
                    receipt: receipt::Target {
                        dir: &dir_bg,
                        root: &root_bg,
                        form: ProcessForm::Cli,
                        scope: &scope_bg,
                        view: &view_bg,
                    },
                };
                let post = |purpose: Purpose| -> Result<Target, StatusCode> {
                    if provider.requires_dev_authorization() {
                        let now =
                            observe(&st_bg, &rt_bg, &cookie_bg, &host_bg, &sid_bg, Purpose::Read)?
                                .ok_or(STALE)?;
                        if follows(&target_bg, &now) {
                            return Ok(now);
                        }
                        return Err(STALE.into());
                    }
                    let observed = observe(&st_bg, &rt_bg, &cookie_bg, &host_bg, &sid_bg, purpose)?
                        .ok_or(STALE)?;
                    if !observed.same_identity(&target_bg) || observed.order < target_bg.order {
                        return Err(STALE.into());
                    }
                    Ok(observed)
                };
                let ctx = Context {
                    delivery: &delivery_bg,
                    st: &st_bg,
                    rt: &rt_bg,
                    cookie: &cookie_bg,
                    token: &token_bg,
                    relay: None,
                    steer: None,
                };
                let executed = provider.execute(&ctx, None, fresh, &job, &|| post(Purpose::Effect));
                if let Err(e) = executed {
                    log::warn!("Antigravity 后台发送执行失败: {e}");
                }
                #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
                crate::r6_harness::flow::worker_finished();
                rt_bg.wake();
            });
        });
        if let Err(e) = spawn_result {
            handoff_span.end(Outcome::Blocked, "spawn_uncertain");
            log::warn!("Antigravity 后台线程创建失败，按未发结算: {e}");
            let mut settled = true;
            if let Some(f) = fresh_slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                if let Err(e) =
                    transport::abort_not_sent(&st.store, f, "reserved", Some("spawn_failed"))
                {
                    settled = false;
                    // 结算失败已由原 Fresh 持有者排队重试；未创建客户端时返回暂忙而非
                    // 假 checking，也不在本路径重复写未知（临时端尚未创建）。
                    log::warn!("Antigravity 调度失败结算 notSent 失败，等待重试: {e}");
                }
            }
            if !settled {
                return Err(BUSY.into());
            }
            return Ok(read()?.ok_or(BUSY)?);
        }
        handoff_span.ok();
        rt.wake();
        return Ok(first_receipt);
    }
    let handoff_span = Trace::current().begin("C2.02");
    let sync_result = provider.execute(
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
        &|| post(Purpose::Effect),
    );
    match &sync_result {
        Ok(()) => handoff_span.ok(),
        Err(_) => handoff_span.end(Outcome::Failed, "worker_failed"),
    }
    sync_result.map_err(|_| BUSY)?;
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
    /// 生产观察需要会话卡的项目目录；默认退回按 pid 观察。
    fn observe_card(&self, card: &crate::session::Session) -> Result<Target, StatusCode> {
        self.observe(card.pid)
    }
    fn link(&self, owner: &str, target: &Target) -> Result<Option<receipt::Link>, StatusCode>;
    fn data_root(&self) -> &std::path::Path;
    /// 生产真实发送需要桌面显式启用的开发实测授权；测试夹具不要求。
    fn requires_dev_authorization(&self) -> bool {
        false
    }
    /// 真实生产提供者：可靠登记后立即返回动作 ID，官方客户端调用在后台执行，
    /// 手机以动作 ID 查询结果（R3 Task 10）。测试夹具保持同步语义。
    fn detached(&self) -> bool {
        false
    }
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
    Some(&PRODUCTION_PROVIDER)
}

/// 原窗、正式输入和最近 Hook 同次观察。摘要只能否决旧帧，不能创建写入回合。
#[cfg(any(target_os = "macos", windows))]
pub(super) fn observe_target(card: &crate::session::Session) -> Result<Target, &'static str> {
    use crate::monitor::{
        antigravity::{legacy_events::EventDirectory, statusline::live_sample},
        hook_listener::default_events_dir,
    };
    use crate::services::antigravity_control::{evidence, peer};
    let (form, generation, pid, root) = parse_session_id(&card.id).ok_or("root_changed")?;
    if form != ProcessForm::Cli || card.status_uncertain == Some(true) || card.pid != pid {
        return Err("turn_unknown");
    }
    let home = dirs::home_dir().ok_or("config_stale")?;
    let dir = default_events_dir();
    let root_config = peer::ConfigRoot::for_observer(&dir).ok_or("root_changed")?;
    let initial = live_sample(&dir, pid, generation).map_err(|_| "frame_invalid")?;
    if initial.view.frame.conversation_id != root {
        return Err("root_changed");
    }
    let cwd = std::path::PathBuf::from(&card.project_path);
    let cli = block_on(crate::services::antigravity_quota::signed_program())
        .map_err(|_| "worker_failed")?
        .map_err(|_| "image_unverified")?;
    let mut peer = block_on(peer::resolve(&initial.view, &cwd)).map_err(|_| "worker_failed")??;
    if peer.binding.config_identity.as_ref() != Some(&root_config) {
        return Err("root_changed");
    }
    if peer.binding.installed != cli.stamp {
        return Err("image_unverified");
    }
    let (program, workspace) = transport::identities(&cli, &cwd).ok_or("image_unverified")?;
    let mut refusal = peer
        .binding
        .service_lock
        .is_none()
        .then_some("root_changed");
    let (sample, kind) = match block_on(peer::unique_owner(&peer, &initial))
        .map_err(|_| "worker_failed")?
    {
        Ok(current) => current,
        Err(reason) => {
            refusal = Some(reason);
            // 竞争窗失证时仍独立核实当前原窗，不能把 AutoStart 等实际形态改成未知，
            // 否则此前已登记的 physical 与 viewId 也会被无关窗口改变。
            let actual = live_sample(&dir, pid, generation).map_err(|_| "frame_invalid")?;
            if !initial.view.same_window(&actual.view) || actual.view.order < initial.view.order {
                return Err("root_changed");
            }
            let kind = crate::adapter::antigravity::launch::connected_launch(pid, actual.view.born)
                .ok_or("scan_incomplete")?;
            (actual, kind)
        }
    };
    let facts = setup::collect_setup_facts(&home).map_err(|_| "config_stale")?;
    // 原动作以实际 argv 和共享形态定位。默认界面设置只能否决新写入，不能改写原动作的物理归属。
    match crate::services::antigravity_control::config::launch_settings(&home) {
        Ok((mode, multi, revision)) if revision == facts.revision && mode == facts.shared => {
            let checked = crate::adapter::antigravity::launch::launch_with_start_mode(
                pid,
                sample.view.born,
                multi,
            );
            if checked.as_ref() != Some(&kind) {
                refusal.get_or_insert("contract_unknown");
            }
        }
        _ => {
            refusal.get_or_insert("config_stale");
        }
    }
    if matches!(
        kind,
        crate::adapter::antigravity::launch::Launch::Settings { .. }
    ) {
        refusal.get_or_insert("launch_unverified");
    }
    let launch = evidence::launch_topology(kind, &facts.shared);
    let expected_root = peer
        .binding
        .config_identity
        .as_ref()
        .filter(|r| r.is_current())
        .and_then(|r| r.fingerprint());
    if !facts.complete()
        || facts.install_epoch.is_none()
        || facts.install_epoch != sample.install_epoch
    {
        refusal.get_or_insert("install_unknown");
    } else if expected_root.is_none() || expected_root != sample.config_root {
        refusal.get_or_insert("config_root_unverified");
    }
    let frame = &sample.view.frame;
    let now = chrono::Utc::now().timestamp();
    if frame.ts > now || frame.status.is_none() {
        refusal.get_or_insert("turn_unknown");
    }
    let busy = if frame.tool_confirmation_pending == Some(true) || card.pending_object_id.is_some()
    {
        Some("decision_pending")
    } else if frame.status.as_deref() != Some("idle")
        || frame.task_count.is_some_and(|n| n > 0)
        || frame.has_running_subagent == Some(true)
        || card.active_subagent_count > 0
        || card.status != crate::session::SessionStatus::Idle
    {
        Some("window_busy")
    } else {
        None
    };
    let (index, ts) = peer.facts.current_input.unwrap_or_default();
    let hook_path = dir.join(format!("ag-cli-{root}.json"));
    let hooks = EventDirectory::open(&dir).ok_or("root_changed")?;
    let hook = match hooks.read(&hook_path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => {
            refusal.get_or_insert("turn_unknown");
            None
        }
    }
    .and_then(|raw| serde_json::from_slice::<crate::monitor::hooks::HookEvent>(&raw).ok())
    .filter(|ev| {
        ev.conversation_id.as_deref().unwrap_or(&ev.session_id) == root
            && ev.ts >= ts.max(generation as i64)
            && ev.ts <= now
    });
    let exec = hook.as_ref().and_then(|ev| ev.execution_num).unwrap_or(0);
    if hook.is_some_and(|ev| {
        ev.ts > frame.ts
            || ev.fully_idle == Some(false)
            || crate::monitor::antigravity::status::abnormal_reason(
                ev.termination_reason.as_deref(),
            )
            .is_some()
    }) {
        refusal.get_or_insert("turn_unknown");
    }
    // order 可能为同一 sourceOrder 的单调重发布，不允许用它跨过新输入或服务切换。
    if !sample
        .source_order
        .is_some_and(|order| peer.accepts_order(order) && peer::record_still_current(&peer, order))
    {
        refusal.get_or_insert("turn_unknown");
    }
    let turn = format!("{root}:{index}:{ts}:{exec}");
    peer.facts.window.install_epoch = sample.install_epoch;
    peer.facts.window.config_revision = Some(facts.revision);
    peer.facts.window.refusal = refusal.or(busy);

    Ok(Target {
        peer,
        order: sample.view.order,
        program,
        workspace,
        host: String::new(),
        device: String::new(),
        pairing: 0,
        listener: 0,
        settings: facts.control_epoch,
        turn,
        object: None,
        launch,
        op: crate::services::antigravity_control::Operation::Send,
    })
}

/// 生产 CLI 发送提供者（macOS/Windows）。真实官方交互客户端由 `transport::launch_dev` 启动，
/// 只对桌面显式启用开发实测授权的设备/主机/会话生效；不伪造宿主条件提交或唯一动作关联。
struct ProductionProvider;
static PRODUCTION_PROVIDER: ProductionProvider = ProductionProvider;

fn block_on<F: std::future::Future>(f: F) -> Result<F::Output, StatusCode> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| BUSY)?;
    Ok(rt.block_on(f))
}

impl Provider for ProductionProvider {
    fn successor(&self, _owner: &str, _t: &Target) -> bool {
        false
    }
    fn progress(&self) -> Result<Progress, StatusCode> {
        Ok(Progress::default())
    }
    fn progress_guard(
        &self,
        _p: &Progress,
        _witness: Option<&Witness>,
    ) -> Result<Box<dyn Guard + '_>, StatusCode> {
        Err(STALE)
    }
    fn attach_proven(&self) -> bool {
        false
    }
    fn queue_proven(&self) -> bool {
        false
    }
    fn queue_state(&self, _t: &Target) -> Result<Option<bool>, StatusCode> {
        Ok(None)
    }
    fn guard(&self, _t: &Target, _queue: Option<bool>) -> Result<Box<dyn Guard + '_>, StatusCode> {
        // 生产路径不持有进程级锁；真正的目标复核在启动客户端前的 dev_submit 观察中完成。
        Ok(Box::new(()))
    }
    fn settings(&self, _: &Target) -> u64 {
        crate::services::antigravity_control::config::control_epoch()
    }
    fn observe(&self, _pid: u32) -> Result<Target, StatusCode> {
        Err(STALE)
    }
    fn observe_card(&self, card: &crate::session::Session) -> Result<Target, StatusCode> {
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = card;
            return Err(STALE);
        }
        #[cfg(any(target_os = "macos", windows))]
        {
            observe_target(card).map_err(|_| STALE)
        }
    }
    fn link(&self, _owner: &str, _target: &Target) -> Result<Option<receipt::Link>, StatusCode> {
        Ok(None)
    }
    fn requires_dev_authorization(&self) -> bool {
        true
    }
    fn detached(&self) -> bool {
        true
    }
    fn data_root(&self) -> &std::path::Path {
        static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        ROOT.get_or_init(|| {
            dirs::home_dir()
                .unwrap_or_default()
                .join(".gemini")
                .join("antigravity-cli")
        })
    }
    fn execute(
        &self,
        ctx: &Context<'_>,
        permit: Option<transport::Permit>,
        fresh: transport::Fresh,
        job: &transport::LaunchJob<'_>,
        _current: &dyn Fn() -> Result<Target, StatusCode>,
    ) -> rusqlite::Result<()> {
        let t = job.target;
        let key = (t.device.as_str(), t.host.as_str(), job.action);
        let digest = ledger::digest("dev-body", &[job.body]);
        // C2.04 最终检查：在真实拒绝/启动边界记录事实，成功前保持打开，避免把未发拒绝记成 ok。
        let mut final_span = Some(Trace::current().begin("C2.04"));
        let record = ctx
            .st
            .store
            .with(|c| ledger::record_dev_body(c, key, &digest));
        if record.is_err() {
            let settled = transport::abort_not_sent(
                &ctx.st.store,
                fresh,
                "reserved",
                Some("ledger_unavailable"),
            );
            if let Some(span) = final_span.take() {
                span.end(Outcome::Blocked, "ledger_unavailable");
            }
            settled?;
            return Ok(());
        }
        // 投递端在两平台独立核实签名、共享档位与交互参数。
        #[cfg(any(target_os = "macos", windows))]
        let cli = block_on(crate::services::antigravity_quota::trusted_delivery_program())
            .ok()
            .and_then(|r| r.ok());
        #[cfg(not(any(target_os = "macos", windows)))]
        let cli: Option<crate::services::antigravity_quota::VerifiedCli> = None;
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = (&ctx, &fresh, job, _current);
        let Some(cli) = cli else {
            let settled =
                transport::abort_not_sent(&ctx.st.store, fresh, "reserved", Some("spawn_failed"));
            if let Some(span) = final_span.take() {
                span.end(Outcome::Blocked, "worker_failed");
            }
            settled?;
            return Ok(());
        };
        let permit = permit.or_else(transport::Permit::take);
        if permit.is_none() {
            // 已有临时客户端在途：按未发结算，不重发。
            let settled =
                transport::abort_not_sent(&ctx.st.store, fresh, "reserved", Some("permit_busy"));
            if let Some(span) = final_span.take() {
                span.end(Outcome::Blocked, "permit_busy");
            }
            settled?;
            return Ok(());
        }
        // 启动前复核（类型化）：授权/设备/对端/配置/同根冲突统一在此判定，拒绝码可区分。
        let _initial = match verify_dev_launch(ctx, job) {
            Ok(check) => check.target,
            Err(reason_code) => {
                let reason_code = reason_code.to_owned();
                let settled =
                    transport::abort_not_sent(&ctx.st.store, fresh, "reserved", Some(&reason_code));
                if let Some(span) = final_span.take() {
                    span.end(Outcome::Blocked, &reason_code);
                }
                settled?;
                return Ok(());
            }
        };
        // 半行仅在门外有界重读。预读后固定文件句柄，门内只做短复核和 CAS。
        let dl = std::time::Instant::now() + std::time::Duration::from_millis(750);
        let watermark = loop {
            if let Some(value) = receipt::prepare_watermark(&job.receipt) {
                break value;
            }
            if std::time::Instant::now() >= dl {
                let settled = transport::abort_not_sent(
                    &ctx.st.store,
                    fresh,
                    "reserved",
                    Some("watermark_failed"),
                );
                if let Some(span) = final_span.take() {
                    span.end(Outcome::Blocked, "target_changed");
                }
                settled?;
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        // 最终启动与撤权串行：持启动门复核授权与目标后再创建客户端（可重入）。
        #[cfg(any(target_os = "macos", windows))]
        if !watermark.current(&job.receipt) {
            let settled = transport::abort_not_sent(
                &ctx.st.store,
                fresh,
                "reserved",
                Some("watermark_failed"),
            );
            if let Some(span) = final_span.take() {
                span.end(Outcome::Blocked, "target_changed");
            }
            settled?;
            return Ok(());
        }
        #[cfg(any(target_os = "macos", windows))]
        let row = ctx
            .st
            .store
            .with(|c| {
                c.query_row(
                    "SELECT rowid FROM remote_devices WHERE id=?1",
                    [ctx.cookie],
                    |r| r.get::<_, i64>(0),
                )
            })
            .ok();
        #[cfg(any(target_os = "macos", windows))]
        let Some(prepared) =
            transport::prepare_supervisor(&fresh, job, &cli, ctx.rt.launch_expiry(ctx.token), row)
        else {
            let settled =
                transport::abort_not_sent(&ctx.st.store, fresh, "reserved", Some("spawn_failed"));
            if let Some(span) = final_span.take() {
                span.end(Outcome::Blocked, "worker_failed");
            }
            settled?;
            return Ok(());
        };
        let recheck = verify_dev_launch(ctx, job);
        let result = match recheck {
            Ok(check) => {
                let grant = crate::services::antigravity_control::evidence::LaunchGrant::verified(
                    check.target,
                );
                transport::launch_dev(
                    transport::DevLaunchContext {
                        store: &ctx.st.store,
                        job,
                        cli: &cli,
                        watermark: &watermark,
                        final_span: &mut final_span,
                    },
                    fresh,
                    permit,
                    grant,
                    #[cfg(any(target_os = "macos", windows))]
                    prepared,
                    #[cfg(any(target_os = "macos", windows))]
                    check._gate,
                    #[cfg(any(target_os = "macos", windows))]
                    || verify_dev_launch(ctx, job).is_ok(),
                )
            }
            Err(reason) => {
                // 已预读的正式文件被替换时保留水位失败原因，不把它折叠为旧票。
                let code = if reason == "watermark_failed" {
                    "watermark_failed"
                } else {
                    "ticket_stale"
                };
                let settled =
                    transport::abort_not_sent(&ctx.st.store, fresh, "reserved", Some(code));
                if let Some(span) = final_span.take() {
                    span.end(
                        Outcome::Blocked,
                        if code == "watermark_failed" {
                            "target_changed"
                        } else {
                            "ticket_stale"
                        },
                    );
                }
                settled?;
                return Ok(());
            }
        };
        if matches!(
            result,
            Err(receipt::Outcome::NotSent) | Err(receipt::Outcome::Settling)
        ) {
            // 严格区分“确定未创建（含已排队重试结算）”与“可能已创建”：不得将前者写 unknown。
            if let Some(span) = final_span.take() {
                span.end(Outcome::Blocked, "worker_failed");
            }
            return Ok(());
        }
        match result {
            Ok(guard) => {
                if let Some(span) = final_span.take() {
                    span.ok();
                }
                log::debug!("antigravity stage=client_launched");

                let started = guard.started_at();

                // 等待正式输入在原会话出现（有界），再回收自有临时客户端。
                let deadline = started + std::time::Duration::from_secs(20);

                let mut observed_ok = false;
                let post_ok = || {
                    receipt_ownership(
                        t,
                        observe(
                            ctx.st,
                            ctx.rt,
                            ctx.cookie,
                            &t.host,
                            job.session,
                            Purpose::Read,
                        )
                        .ok()
                        .flatten(),
                    )
                };
                loop {
                    let phase = receipt::reconcile_observed(
                        &ctx.st.store,
                        key,
                        &job.receipt,
                        &digest,
                        false,
                        &post_ok,
                    )
                    .unwrap_or_else(|_| "unknown".into());
                    if matches!(phase.as_str(), "observed" | "applied") {
                        log::debug!("antigravity stage=input_observed phase={phase}");
                        if let Some(capture) = &guard.capture {
                            capture.input(started.elapsed().as_millis() as u64);
                        }
                        observed_ok = true;
                        break;
                    }
                    if matches!(phase.as_str(), "unknown" | "notSent") {
                        break;
                    }
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
                // 业务证据与资源回收分离：回读确认 observed 后立即提交，再等待资源归还（有界）。
                // 统一整体生命周期预算：close_and_wait 的预算同时覆盖自然等待与终止收尾。
                // 已观察到正式输入时全局上限为 started_at+30s；未观察时只给 5s 主动终止窗口。
                let reclaim_budget = if observed_ok {
                    std::time::Duration::from_secs(30).saturating_sub(started.elapsed())
                } else {
                    std::time::Duration::from_secs(5)
                };
                let reclaim = guard.close_and_wait(reclaim_budget);
                let reclaim_confirmed = !matches!(reclaim, transport::ClientReclaim::Pending);
                match &reclaim {
                    transport::ClientReclaim::Pending => {
                        log::warn!("Antigravity 临时客户端回收未在预算内确认，常驻回收器继续持有句柄与许可");
                    }
                    _ => {}
                }
                if reclaim_confirmed {
                    log::debug!("antigravity stage=resource_reclaimed");
                }
                if observed_ok {
                    // 最终回读只处理队列 lane，稳定同根等待仍须人工核销。
                    match receipt::reconcile_observed_evidence(
                        &ctx.st.store,
                        key,
                        &job.receipt,
                        &digest,
                        false,
                        &post_ok,
                    ) {
                        Ok(outcome) if outcome.confirmed && !reclaim_confirmed => {
                            log::warn!("Antigravity 临时客户端回收未确认，保留等待闸待人工核对");
                        }
                        Ok(outcome) if outcome.confirmed => {
                            match receipt::finalize_observed_release(
                                &ctx.st.store,
                                key,
                                &t.device,
                                &t.host,
                                job.action,
                            ) {
                                Ok(true) => {}
                                Ok(false) => {
                                    log::warn!("Antigravity 原动作阶段已变化，保留等待闸")
                                }
                                Err(e) => {
                                    log::warn!("Antigravity lane 等待闸释放失败，等待恢复核对: {e}")
                                }
                            }
                        }
                        Ok(outcome) => {
                            if !reclaim_confirmed {
                                log::warn!(
                                    "Antigravity 临时客户端回收未确认，保留等待闸待人工核对: {}",
                                    outcome.phase
                                );
                            } else if let Err(e) = receipt::finalize_unknown_release(
                                &ctx.st.store,
                                key,
                                receipt::ReceiptReason::Unconfirmed,
                                &t.device,
                                &t.host,
                                job.action,
                            ) {
                                log::warn!("Antigravity 最终回执结算失败，保留待恢复核对: {e}");
                            }
                            log::warn!("Antigravity 最终回读未确认，按未知结算: {}", outcome.phase);
                        }
                        Err(e) => {
                            log::warn!("Antigravity 最终回读失败，保留待恢复核对: {e}");
                        }
                    }
                } else {
                    if let Err(e) = receipt::finalize_unknown_release(
                        &ctx.st.store,
                        key,
                        receipt::ReceiptReason::Unconfirmed,
                        &t.device,
                        &t.host,
                        job.action,
                    ) {
                        log::warn!("Antigravity 最终回执结算失败，保留待恢复核对: {e}");
                    }
                }
                Ok(())
            }
            Err(_) => {
                if let Some(span) = final_span.take() {
                    span.end(Outcome::Unknown, "spawn_uncertain");
                }
                // 启动后错误：真实阶段结算 unknown 与释放等待闸同事务；失败保留阻断。
                if let Err(e) = receipt::finalize_unknown_release(
                    &ctx.st.store,
                    key,
                    receipt::ReceiptReason::SpawnUncertain,
                    &t.device,
                    &t.host,
                    job.action,
                ) {
                    log::warn!("Antigravity 启动后回执结算失败，保留待恢复核对: {e}");
                }
                Ok(())
            }
        }
    }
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
        // 合成原窗允许回读 --server / AgentView，写入仍走独立的 fixture_effect 资格。
        use crate::services::antigravity_control::evidence::Topology;
        if !matches!(
            target.launch,
            Topology::AutoStart | Topology::ExplicitServer | Topology::AgentView
        ) {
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

/// 人工核对保留 observed 或 unknown 原阶段，仅写本动作标志和审计、释放本动作等待。
#[allow(clippy::too_many_arguments)]
pub(super) fn confirm_observed(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    actor: &str,
    paired: u64,
    host: &str,
    sid: &str,
    action: &str,
    kind: ConfirmKind,
) -> Result<Receipt, ActionError> {
    transport::resume_settle_queue();
    // 历史 App 动作也使用 send 种类。保留原 GET，不允许人工核销写审计或释放等待槽。
    if parse_session_id(sid).ok_or(BAD)?.0 != ProcessForm::Cli {
        return Err(ActionError::ReadOnly);
    }
    let key = (actor, host, action);
    // 确认与 GET/后台共用同一动作令牌，持有到事务完成。避免旧卡绕过刚追加的第二条输入。
    let flight_key = (actor.to_owned(), host.to_owned(), action.to_owned());
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    let flight = loop {
        if let Some(guard) = receipt::reconcile_singleflight_claim(&flight_key) {
            break guard;
        }
        if std::time::Instant::now() >= deadline {
            return Err(BUSY.into());
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    if kind == ConfirmKind::Observed {
        let prior = stored(st, actor, host, sid, action, paired, None)?.ok_or(STALE)?;
        if prior.state == "observed" && !prior.manual_confirmed {
            query_cli_locked(
                st,
                rt,
                CliQuery {
                    cookie,
                    actor,
                    paired,
                    host,
                    sid,
                    action,
                },
                "observed",
                &flight,
            )?;
        }
    }
    // 与监听器生命周期共用接纳门：监听代复核、设备/配对/会话校验、确认写入、审计与放闸
    // 在同一同步边界内完成，停服/撤权不能落在检查与提交之间。
    let allowed = |tx: &rusqlite::Transaction<'_>| -> rusqlite::Result<bool> {
        Ok(
            pairing::device_valid_checked(tx, cookie, chrono::Utc::now().timestamp_millis())?
                && ledger::granted(tx, cookie, paired as i64)?,
        )
    };
    let mut missed = false;
    let outcome = rt
        .accept_turn(&st.store, &mut missed, |c| {
            let tx = rusqlite::Transaction::new_unchecked(
                c,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            if !allowed(&tx)? {
                tx.commit()?;
                return Ok(Some(false));
            }
            let existing: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT a.phase, a.kind, a.session FROM agy_actions a WHERE a.device=?1 AND a.host=?2 AND a.action=?3",
                    key,
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match kind {
                ConfirmKind::Observed => {
                    let Some((actual, action_kind, action_session)) = existing else {
                        // 未登记动作不提供 observed 确认。
                        tx.commit()?;
                        return Ok(Some(false));
                    };
                    if action_kind != "send"
                        || action_session != sid
                        || !confirm_scope_ok(&tx, key, sid, paired)?
                    {
                        tx.commit()?;
                        return Ok(Some(false));
                    }
                    if actual == "observed" {
                        // 只记录人工确认（不伪造官方回执、不改成 applied），并仅释放本动作等待闸。
                        // 重复确认幂等：已记录过确认时不重复写审计。
                        let already: bool = tx.query_row(
                            "SELECT coalesce(reason='manualConfirm', 0) FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",
                            key,
                            |r| r.get(0),
                        )?;
                        if !already {
                            ledger::checked(tx.execute(
                                "UPDATE agy_actions SET reason='manualConfirm' WHERE device=?1 AND host=?2 AND action=?3 AND phase='observed'",
                                params![actor, host, action],
                            )?)?;
                            ledger::audit_with_reason(
                                &tx,
                                key,
                                "observed",
                                chrono::Utc::now().timestamp_millis(),
                                Some("manualConfirm"),
                            )?;
                        }
                        crate::remote::antigravity_control::outbox::release_waiting(
                            &tx, actor, host, action,
                        )?;
                    } else if actual != "applied" {
                        // 仅 observed 可确认送达；其他阶段（未知/未发/进行中）不提供伪造确认。
                        tx.commit()?;
                        return Ok(Some(false));
                    }
                }
                ConfirmKind::NotObserved => {
                    // 只结算服务端已登记的原动作（凭账本归属，不依赖正文/发送票有效期）；
                    // 从未登记的动作不写墓碑、不落库、不审计、不放闸，返回 409。
                    let Some((actual, action_kind, action_session)) = existing else {
                        tx.commit()?;
                        return Ok(Some(false));
                    };
                    if action_kind != "send"
                        || action_session != sid
                        || !confirm_scope_ok(&tx, key, sid, paired)?
                    {
                        tx.commit()?;
                        return Ok(Some(false));
                    }
                    if actual == "notSent" {
                        // 仅兼容历史已写入的人工核对行：重复确认幂等返回原回执（不新写、不改审计）。
                        let confirmed: bool = tx.query_row(
                            "SELECT coalesce(reason='manualNotObserved', 0) FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",
                            key,
                            |r| r.get(0),
                        )?;
                        tx.commit()?;
                        return Ok(confirmed.then_some(true));
                    }
                    if actual != "unknown" {
                        tx.commit()?;
                        return Ok(Some(false));
                    }
                    // 未观察到正式输入的未知动作：只记录人工核对结果并释放本动作等待闸，
                    // 保持未知阶段与原因，不标为已送达、不重发、不解除其他动作锁。
                    let already: bool = tx.query_row(
                        "SELECT coalesce(reason='manualNotObserved', 0) FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",
                        key,
                        |r| r.get(0),
                    )?;
                    if !already {
                        ledger::checked(tx.execute(
                            "UPDATE agy_actions SET reason='manualNotObserved' WHERE device=?1 AND host=?2 AND action=?3 AND phase='unknown'",
                            params![actor, host, action],
                        )?)?;
                        ledger::audit_with_reason(
                            &tx,
                            key,
                            "unknown",
                            chrono::Utc::now().timestamp_millis(),
                            Some("manualNotObserved"),
                        )?;
                    }
                    crate::remote::antigravity_control::outbox::release_waiting(
                        &tx, actor, host, action,
                    )?;
                }
            }
            tx.commit()?;
            Ok(Some(true))
        })
        .map_err(|_| ActionError::Status(BUSY))?;
    if outcome != Some(true) {
        // 连接锁争用/DB 暂不可用（回调未执行）返回 503 而非 409；监听关闭仍属目标失效 409。
        return Err(ActionError::Status(if missed { BUSY } else { STALE }));
    }
    stored(st, actor, host, sid, action, paired, None)?.ok_or(ActionError::Status(STALE))
}

/// 人工核对确认前校验原动作属于当前会话与配对代，避免跨会话误改。
fn confirm_scope_ok(
    tx: &rusqlite::Transaction<'_>,
    key: (&str, &str, &str),
    sid: &str,
    paired: u64,
) -> rusqlite::Result<bool> {
    let row: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT a.session, a.kind, h.pairing FROM agy_actions a LEFT JOIN agy_http_actions h USING(device,host,action)
             WHERE a.device=?1 AND a.host=?2 AND a.action=?3",
            key,
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<i64>>(2)?.unwrap_or(-1))),
        )
        .optional()?;
    Ok(row.is_some_and(|(session, kind, pairing)| {
        // 人工核对仅适用于消息发送动作；非发送决策不写消息人工核对原因、不放闸。
        session == sid && kind == "send" && pairing == paired as i64
    }))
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
    transport::resume_settle_queue();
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
    if receipt.manual_confirmed
        || receipt.manual_not_observed
        || receipt.reason_code.as_deref() == Some("evidence_conflict")
    {
        return read();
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
    if !matches!(
        phase.as_str(),
        "unknown" | "accepted" | "dispatching" | "observed"
    ) {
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
    // 单飞覆盖完整目标复核（observe + 回读 + Link）：忙时返回已登记回执，panic 时 RAII 释放。
    let flight_key = (actor.to_owned(), host.to_owned(), action.to_owned());
    let flight_guard = match receipt::reconcile_singleflight_claim(&flight_key) {
        Some(guard) => guard,
        None => {
            // 同一动作的完整核对已在途：不重复提交、不把暂时忙碌当作目标失效；
            // 短暂等待在途结果收敛，超时后返回当前已登记回执（仍为原动作）。
            let wait_deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            loop {
                if let Some(guard) = receipt::reconcile_singleflight_claim(&flight_key) {
                    break guard;
                }
                if std::time::Instant::now() >= wait_deadline {
                    return read();
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
                let now = read()?;
                if matches!(
                    now.state.as_str(),
                    "observed" | "applied" | "unknown" | "notSent" | "queued"
                ) {
                    return Ok(now);
                }
            }
        }
    };
    query_cli_locked(
        st,
        rt,
        CliQuery {
            cookie,
            actor,
            paired,
            host,
            sid,
            action,
        },
        &phase,
        &flight_guard,
    )
}

struct CliQuery<'a> {
    cookie: &'a str,
    actor: &'a str,
    paired: u64,
    host: &'a str,
    sid: &'a str,
    action: &'a str,
}

fn query_cli_locked(
    st: &RemoteState,
    rt: &Runtime,
    query: CliQuery<'_>,
    phase: &str,
    flight_guard: &receipt::ReconcileFlightGuard,
) -> Result<Receipt, StatusCode> {
    let CliQuery {
        cookie,
        actor,
        paired,
        host,
        sid,
        action,
    } = query;
    let read = || stored(st, actor, host, sid, action, paired, None)?.ok_or(StatusCode::NOT_FOUND);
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
    // 旧版只凭当时的共享模式记启动形态。仅对迁移确认的 R5 身份比较完整物理摘要，
    // 并且必须从这条原登记同时取到正文摘要和水位，不能借另一动作的正式关联。
    let original = st.store.with(|c| {
        c.query_row(
            "SELECT a.view,d.physical,d.binding_version,
                    w.identity IS NOT NULL, b.body_digest
             FROM agy_actions a LEFT JOIN agy_delivery_identity d USING(device,host,action)
             LEFT JOIN agy_watermarks w USING(device,host,action)
             LEFT JOIN agy_dev_bodies b USING(device,host,action)
             WHERE a.device=?1 AND a.host=?2 AND a.action=?3 AND a.scope=?4 AND a.session=?5 AND a.kind='send'",
            rusqlite::params![actor, host, action, scope, sid],
            |r| Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, Option<String>>(4)?,
            )),
        ).optional()
    }).map_err(|_| BUSY)?;
    let Some((view, physical, version, has_watermark, body)) = original else {
        return read();
    };
    if version == Some(5) {
        use crate::services::antigravity_control::evidence::Topology;
        if !has_watermark
            || body.is_none()
            || endpoint.data_root().canonicalize().ok().as_ref() != Some(&t.peer.binding.config)
            || ![
                Topology::AutoStart,
                Topology::AttachConnected,
                Topology::ExplicitServer,
            ]
            .iter()
            .any(|launch| {
                let mut prior = t.clone();
                prior.launch = *launch;
                Some(transport::physical(&prior)) == physical
            })
        {
            return read();
        }
    } else if view != current_view && physical != Some(transport::physical(&t)) {
        return read();
    }
    let target = receipt::Target {
        dir: endpoint.data_root(),
        root: &t.peer.root,
        form: ProcessForm::Cli,
        scope: &scope,
        view: &view,
    };
    let owner = receipt::owner(key, &target);
    if let Some(body) = body {
        receipt::reconcile_in_flight(flight_guard, &st.store, &target, &body, false, || {
            receipt_ownership(
                &t,
                observe(st, rt, cookie, host, sid, Purpose::Read)
                    .ok()
                    .flatten(),
            )
        })
        .map_err(|_| BUSY)?;
        return read();
    }
    if phase == "observed" {
        return read();
    }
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
    if snapshot.degraded {
        return Err(STALE);
    }
    if (st.board_hidden_ids)().iter().any(|s| s == sid) {
        return Err(StatusCode::GONE);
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

#[cfg(test)]
mod r2_provider_gate_tests {
    use super::*;

    #[test]
    fn agy_r3_production_provider_is_detached_and_keeps_identity_across_refresh() {
        let rt = Runtime::new();
        let p = provider(&rt).expect("production provider");
        assert!(
            p.detached(),
            "production sends must return action id before official client completes"
        );
        // 普通状态行刷新（order 前进）保持稳定目标身份；身份/回合变化才使目标失效。
        let t = |order: u64, turn: &str| Target {
            peer: crate::services::antigravity_control::peer::Peer {
                facts: Default::default(),
                binding: crate::services::antigravity_control::peer::PeerBinding::fixture(),
                view: crate::services::antigravity_control::peer::ProcessKey { pid: 2, born: 11 },
                service: crate::services::antigravity_control::peer::ProcessKey {
                    pid: 1,
                    born: 10,
                },
                root: "A".into(),
                cwd: "/project".into(),
            },
            order,
            program: [1; 32],
            workspace: [2; 32],
            host: "host".into(),
            device: "device".into(),
            pairing: 1,
            listener: 1,
            settings: 1,
            turn: turn.into(),
            object: None,
            launch: crate::services::antigravity_control::evidence::Topology::AutoStart,
            op: crate::services::antigravity_control::Operation::Send,
        };
        assert!(follows(&t(20, "turn"), &t(21, "turn")));
        assert!(follows(&t(20, "turn"), &t(21, "turn-next")));
        assert!(!follows(&t(20, "turn"), &t(19, "turn")));
        assert!(!follows(&t(20, "turn"), &t(20, "turn-next")));
    }

    #[test]
    fn agy_r2_t17_production_provider_requires_dev_grant_and_never_fakes_proof() {
        let rt = Runtime::new();
        let p = provider(&rt).expect("production provider");
        assert!(p.requires_dev_authorization());
        assert!(!p.queue_proven());
        assert!(!p.attach_proven());
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .unwrap();
        assert!(!crate::services::antigravity_cli_setup::dev_authorized(
            &c, "d", "h", "s"
        ));
        if crate::services::antigravity_cli_setup::dev_test_build_allowed() {
            let grant = crate::services::antigravity_cli_setup::DevTestGrant {
                device_key: "d".into(),
                host_id: "h".into(),
                session_id: "s".into(),
                enabled: true,
                updated_ms: 1,
                host_wide: false,
            };
            crate::services::antigravity_cli_setup::write_dev_grant(&c, &grant).unwrap();
            assert!(crate::services::antigravity_cli_setup::dev_authorized(
                &c, "d", "h", "s"
            ));
            assert!(!crate::services::antigravity_cli_setup::dev_authorized(
                &c, "d", "h", "other"
            ));
        }
    }

    #[test]
    fn agy_r2_t17_stale_target_and_replay_never_launch_second_effect() {
        use crate::services::antigravity_control::evidence::{dev_submit, Target};
        use crate::services::antigravity_control::peer::{Peer, ProcessKey};
        use crate::services::antigravity_control::Operation;
        let target = |born: u64| Target {
            peer: Peer {
                facts: Default::default(),
                binding: crate::services::antigravity_control::peer::PeerBinding::fixture(),
                view: ProcessKey { pid: 2, born },
                service: ProcessKey { pid: 1, born: 10 },
                root: "A".into(),
                cwd: "/project".into(),
            },
            order: 20,
            program: [1; 32],
            workspace: [2; 32],
            host: "host".into(),
            device: "device".into(),
            pairing: 1,
            listener: 1,
            settings: 1,
            turn: "turn".into(),
            object: None,
            launch: crate::services::antigravity_control::evidence::Topology::AutoStart,
            op: Operation::Send,
        };
        let t = target(11);
        fn obs(
            current: &Target,
        ) -> crate::services::antigravity_control::evidence::Observation<'_> {
            crate::services::antigravity_control::evidence::Observation {
                current,
                order: current.order,
                connected: true,
                authorized: true,
                eligible: true,
            }
        }
        // 目标变化（原窗关闭/换根/服务换代）→ 拒绝。
        let changed = target(12);
        assert!(dev_submit(&t, obs(&changed), true, || ()).is_err());
        // 设备撤权 → 拒绝。
        let revoked = crate::services::antigravity_control::evidence::Observation {
            current: &t,
            order: t.order,
            connected: true,
            authorized: false,
            eligible: true,
        };
        assert!(dev_submit(&t, revoked, true, || ()).is_err());
        // 忙碌 → 拒绝。
        let busy = crate::services::antigravity_control::evidence::Observation {
            current: &t,
            order: t.order,
            connected: true,
            authorized: true,
            eligible: false,
        };
        assert!(dev_submit(&t, busy, true, || ()).is_err());
        // 未授权开发实测 → 拒绝。
        assert!(dev_submit(&t, obs(&t), false, || ()).is_err());
    }
}

#[cfg(test)]
mod r3_runtime_tests {
    use super::*;

    fn mk_target(order: u64, turn: &str) -> Target {
        Target {
            peer: crate::services::antigravity_control::peer::Peer {
                facts: Default::default(),
                binding: crate::services::antigravity_control::peer::PeerBinding::fixture(),
                view: crate::services::antigravity_control::peer::ProcessKey { pid: 2, born: 11 },
                service: crate::services::antigravity_control::peer::ProcessKey {
                    pid: 1,
                    born: 10,
                },
                root: "root".into(),
                cwd: "/project".into(),
            },
            order,
            program: [1; 32],
            workspace: [2; 32],
            host: "host".into(),
            device: "device".into(),
            pairing: 1,
            listener: 1,
            settings: 1,
            turn: turn.into(),
            object: None,
            launch: crate::services::antigravity_control::evidence::Topology::AutoStart,
            op: crate::services::antigravity_control::Operation::Send,
        }
    }

    #[test]
    fn agy_r3_normal_statusline_refresh_keeps_target_and_new_turn_changes_it() {
        let a = mk_target(100, "root:1:1000:0");
        let refreshed = mk_target(101, "root:1:1000:0");
        let new_turn = mk_target(102, "root:2:2000:0");
        assert!(a.same_identity(&refreshed));
        assert!(a.same_or_refreshed(&refreshed));
        assert!(follows(&a, &refreshed));
        assert!(!a.same_identity(&new_turn));
        assert!(follows(&a, &new_turn));
        // 旧帧迟到（order 倒退）不覆盖当前可信状态。
        assert!(!a.same_or_refreshed(&mk_target(99, "root:1:1000:0")));
        assert!(!follows(&a, &mk_target(99, "root:1:1000:0")));
    }

    #[tokio::test]
    async fn agy_r3_concurrent_readonly_peer_checks_share_one_flight_without_busy() {
        use crate::services::antigravity_control::peer::Flights;
        let flights: Flights<u32> = Flights::new();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let gate = std::sync::Arc::new(tokio::sync::Mutex::new(Some(rx)));
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawn = |flights: &'static Flights<u32>,
                     gate: std::sync::Arc<
            tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
        >,
                     runs: std::sync::Arc<std::sync::atomic::AtomicUsize>| async move {
            flights
                .run("same".into(), 0, async move {
                    runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if let Some(rx) = gate.lock().await.take() {
                        let _ = rx.await;
                    }
                    7
                })
                .await
        };
        let static_flights: &'static Flights<u32> = Box::leak(Box::new(flights));
        let a = spawn(static_flights, gate.clone(), runs.clone());
        let b = spawn(static_flights, gate.clone(), runs.clone());
        let c = spawn(static_flights, gate.clone(), runs.clone());
        tokio::task::yield_now().await;
        let _ = tx.send(());
        let (a, b, c) = tokio::join!(a, b, c);
        assert_eq!((a, b, c), (7, 7, 7));
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
