//! Task 23–26 决定类动作（审批 / 题卡 / 模式 / 计划审核）独立调度模块。
//!
//! 红线约束：
//! - 生产路径无任何提供者（`pending_provider` / `mode_provider` 恒返回 `None`），统一返回 `403 antigravity_read_only`。
//! - 严禁借用 CLI `send` 或 `USER_INPUT` 文本水位核销任何决定类动作。
//! - 敏感内容（答案文本、计划退回意见）只进入 SHA-256 指纹摘要，绝不落库或写日志。
//! - 跨设备与相反决定按 `(host, scope, object_key)` 在 `agy_decision_locks` 互斥。

use super::{
    auth,
    dispatch::{can_control, stored, tool_authorized, ActionError},
    id, pending, runtime, verify_host, verify_origin,
    wire::{ActionRequest, ControlView, Pending, Receipt},
    BAD, BUSY, DENIED, STALE,
};
use crate::{
    database::dao::antigravity_control as ledger,
    monitor::antigravity::parse_session_id,
    remote::{pairing, server::RemoteState},
    services::antigravity_control::{admit, mode as mode_rules, Operation},
    session::ProcessForm,
};
#[cfg(test)]
use crate::{remote::api, services::antigravity_control::receipt::Outcome};
use axum::http::StatusCode;
use rusqlite::OptionalExtension;
#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
pub(super) fn has_any_provider(rt: &runtime::Runtime) -> bool {
    rt.pending_fixture.is_some()
        || rt.mode_fixture.is_some()
        || super::dispatch::turn_stop::available(rt)
}

#[cfg(not(test))]
pub(super) fn has_any_provider(_rt: &runtime::Runtime) -> bool {
    false
}

#[cfg(test)]
fn pending_fixture(rt: &runtime::Runtime) -> Option<&Arc<runtime::PendingFixture>> {
    rt.pending_fixture.as_ref()
}

#[cfg(test)]
fn mode_fixture(rt: &runtime::Runtime) -> Option<&Arc<runtime::ModeFixture>> {
    rt.mode_fixture.as_ref()
}

pub(super) fn is_decision_action(req: &ActionRequest) -> bool {
    matches!(
        req,
        ActionRequest::Steer { .. }
            | ActionRequest::Stop { .. }
            | ActionRequest::Approve { .. }
            | ActionRequest::Reject { .. }
            | ActionRequest::Answer { .. }
            | ActionRequest::Mode { .. }
            | ActionRequest::AcceptPlan { .. }
            | ActionRequest::ReturnPlan { .. }
    )
}

pub(super) fn op_wire_name(op: Operation) -> &'static str {
    match op {
        Operation::Approve => "approve",
        Operation::Reject => "reject",
        Operation::Answer => "answer",
        Operation::Mode => "mode",
        Operation::AcceptPlan => "acceptPlan",
        Operation::ReturnPlan => "returnPlan",
        Operation::Send => "send",
        Operation::Queue => "queue",
        Operation::Attach => "attach",
        Operation::Stop => "stop",
        Operation::Steer => "steer",
    }
}

/// 根据当前未决对象与已证明操作列表，计算严格允许的决定操作集合。
/// 绝不开放未列入 `pending.choices` 的选项（例如永久允许），App 形态绝不开放 Mode / Plan。
fn allowed_pending_ops(
    form: ProcessForm,
    pending: &Pending,
    proven_ops: &[Operation],
) -> Vec<Operation> {
    let has = |op: Operation| admit(form, op, true, proven_ops.contains(&op));
    match pending.r#type.as_str() {
        "permission" => {
            let mut out = Vec::new();
            if pending.choices.iter().any(|c| c == "approve") && has(Operation::Approve) {
                out.push(Operation::Approve);
            }
            if pending.choices.iter().any(|c| c == "reject") && has(Operation::Reject) {
                out.push(Operation::Reject);
            }
            out
        }
        "questions" => {
            if pending::valid_questions(&pending.questions) && has(Operation::Answer) {
                vec![Operation::Answer]
            } else {
                vec![]
            }
        }
        "plan" => {
            if form != ProcessForm::Cli
                || pending.plan_full_content != Some(true)
                || pending
                    .plan_text
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
            {
                return vec![];
            }
            let mut out = Vec::new();
            if pending.choices.iter().any(|c| c == "acceptPlan") && has(Operation::AcceptPlan) {
                out.push(Operation::AcceptPlan);
            }
            if pending.choices.iter().any(|c| c == "returnPlan") && has(Operation::ReturnPlan) {
                out.push(Operation::ReturnPlan);
            }
            out
        }
        _ => vec![],
    }
}

#[cfg(test)]
fn pending_digest(p: &Pending) -> Result<String, StatusCode> {
    let content = serde_json::to_string(p).map_err(|_| BUSY)?;
    Ok(ledger::digest("decision-content", &[&content]))
}

fn action_op(req: &ActionRequest) -> Option<Operation> {
    match req {
        ActionRequest::Steer { .. } => Some(Operation::Steer),
        ActionRequest::Stop { .. } => Some(Operation::Stop),
        ActionRequest::Approve { .. } => Some(Operation::Approve),
        ActionRequest::Reject { .. } => Some(Operation::Reject),
        ActionRequest::Answer { .. } => Some(Operation::Answer),
        ActionRequest::Mode { .. } => Some(Operation::Mode),
        ActionRequest::AcceptPlan { .. } => Some(Operation::AcceptPlan),
        ActionRequest::ReturnPlan { .. } => Some(Operation::ReturnPlan),
        _ => None,
    }
}

#[cfg(test)]
fn release_reserved_as_not_sent(st: &RemoteState, key: ledger::ActionKey<'_>, reason: &str) {
    let _ = st.store.with(|c| {
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        let _ = ledger::settle_decision_tx(&tx, key, "reserved", "notSent", None, Some(reason))?;
        tx.commit()
    });
}

/// 尝试为 `GET /antigravity/view` 补充独立的 pending / mode 视图及决定票据。
/// 若 `view.binding` 已存在（例如 CLI 空闲态 `s-`/`q-` 票据），严禁覆写，改为关联登记同一 token；
/// 不覆写已有 `view_id` / `turn`。
pub(super) fn enrich_view(
    st: &RemoteState,
    rt: &runtime::Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
    form: ProcessForm,
    view: &mut ControlView,
) -> Result<bool, StatusCode> {
    if !has_any_provider(rt) {
        return Ok(false);
    }
    let identity = auth(st, rt, cookie, host, sid)?;
    if !can_control(st)? {
        return Ok(false);
    }
    #[cfg(test)]
    {
        let shared_target = super::dispatch::decision_target(st, rt, cookie, host, sid, false)?;
        let (native_scope, native_view, native_turn) = shared_target.identity();
        if view.view_id.as_ref().is_some_and(|v| v != &native_view)
            || view.turn.as_ref().is_some_and(|v| v != &native_turn)
        {
            return Err(STALE);
        }
        let matches = |scope: &str, id: &str, turn: &str| {
            scope == native_scope && id == native_view && turn == native_turn
        };
        // 只有模式需要原窗目前可输入；忙碌或有待办时保留独立审批资格。
        let mode_candidate = mode_fixture(rt)
            .is_some_and(|m| matches(&m.scope, &m.view_id, &m.turn))
            && super::dispatch::decision_target(st, rt, cookie, host, sid, true).as_ref()
                == Ok(&shared_target);
        // 混合视图沿用首次签发普通票时观察的代际，避免读取期间恰好结算而把旧视图升级。
        let turn_epoch = match view
            .binding
            .as_deref()
            .and_then(|token| rt.turn_epoch(token))
        {
            Some(generation) => generation,
            None => st
                .store
                .with(|c| super::dispatch::turn_stop::generation(c, host, &native_scope))
                .map_err(|_| BUSY)?,
        };
        let stop_ready = super::dispatch::turn_stop::eligible(st, rt, cookie, sid, &shared_target)?;
        let (target_guard, mode_ready) = if mode_candidate {
            match super::dispatch::lock_decision_target(rt, &shared_target, true) {
                Ok(guard) => (guard, true),
                Err(STALE) => (
                    super::dispatch::lock_decision_target(rt, &shared_target, false)?,
                    false,
                ),
                Err(code) => return Err(code),
            }
        } else {
            (
                super::dispatch::lock_decision_target(rt, &shared_target, false)?,
                false,
            )
        };
        let mut enriched = false;
        let mut allowed_ops: Vec<Operation> = Vec::new();
        let mut pending_key: Option<(String, String, String)> = None;
        let mut mode_revision: Option<String> = None;
        let mut scope = String::new();
        let mut view_id = String::new();
        let mut turn = String::new();
        let mut has_live_pending = false;

        if let Some(pf) = pending_fixture(rt) {
            if pf.form == form && pf.scope == native_scope && pf.turn == native_turn {
                let granted = pf.view_id == native_view
                    || pf
                        .extra_views
                        .lock()
                        .map_err(|_| BUSY)?
                        .contains(&native_view);
                scope = pf.scope.clone();
                view_id = native_view.clone();
                turn = pf.turn.clone();
                let maybe_pending = pf.pending.lock().map_err(|_| BUSY)?.clone();
                if let Some(p) = maybe_pending {
                    has_live_pending = true;
                    view.allowed.retain(|x| {
                        !matches!(*x, "send" | "queue" | "manageQueue" | "attach" | "mode")
                    });
                    view.phase = "blocked";
                    if !granted {
                        if let Some(token) = view.binding.as_deref() {
                            rt.revoke_message_ticket(token)?;
                        }
                        view.binding = None;
                        return Ok(true);
                    }
                    let proven = pf.proven_ops.lock().map_err(|_| BUSY)?.clone();
                    let ops = if p.turn == pf.turn && id(&p.id) && id(&p.turn) && id(&p.revision) {
                        allowed_pending_ops(form, &p, &proven)
                    } else {
                        vec![]
                    };
                    pending_key = Some((p.turn.clone(), p.id.clone(), p.revision.clone()));
                    view.pending = Some(p);
                    view.phase = "blocked";
                    view.reason = if ops.is_empty() {
                        Some("antigravity_read_only")
                    } else {
                        None
                    };
                    // 有待办时严格不允许普通 send / queue / attach
                    view.allowed
                        .retain(|x| !matches!(*x, "send" | "queue" | "manageQueue" | "attach"));
                    for op in ops {
                        if !allowed_ops.contains(&op) {
                            allowed_ops.push(op);
                        }
                    }
                    enriched = true;
                }
            }
        }

        if form == ProcessForm::Cli {
            if let Some(mf) = mode_fixture(rt).filter(|m| matches(&m.scope, &m.view_id, &m.turn)) {
                if !has_live_pending {
                    scope = mf.scope.clone();
                    view_id = mf.view_id.clone();
                    turn = mf.turn.clone();
                }
                let current_mode = mf.current_mode.lock().map_err(|_| BUSY)?.clone();
                let raw_modes = mf.modes.lock().map_err(|_| BUSY)?.clone();
                let rev = mf.mode_revision.lock().map_err(|_| BUSY)?.clone();
                let proven = *mf.proven.lock().map_err(|_| BUSY)?;
                let busy = *mf.busy.lock().map_err(|_| BUSY)?;
                let safe_modes: Vec<String> = raw_modes
                    .into_iter()
                    .filter(|m| {
                        mf.safe_options.contains(m)
                            && !m.chars().any(char::is_control)
                            && mode_rules::is_safe_mode_option(m)
                    })
                    .collect();
                view.current_mode = current_mode;
                if mode_ready
                    && admit(ProcessForm::Cli, Operation::Mode, true, proven)
                    && !busy
                    && !has_live_pending
                    && !safe_modes.is_empty()
                    && id(&rev)
                    && view
                        .current_mode
                        .as_deref()
                        .is_some_and(|m| !m.trim().is_empty())
                    && view.phase != "busy"
                {
                    view.modes = Some(safe_modes);
                    view.mode_revision = Some(rev.clone());
                    mode_revision = Some(rev);
                    if !allowed_ops.contains(&Operation::Mode) {
                        allowed_ops.push(Operation::Mode);
                    }
                    if view.phase == "unknown" {
                        view.phase = "idle";
                        view.reason = None;
                    }
                }
                enriched = true;
            }
        }

        if stop_ready && !has_live_pending && view.pending.is_none() && id(&native_turn) {
            scope = native_scope;
            view_id = native_view;
            turn = native_turn;
            view.phase = "busy";
            view.reason = None;
            view.allowed.retain(|op| *op != "send");
            allowed_ops.retain(|op| *op != Operation::Mode);
            let f = &rt.fixture.as_ref().ok_or(STALE)?.stop;
            if *f.proven.lock().map_err(|_| BUSY)? {
                allowed_ops.push(Operation::Stop);
            }
            if view.outbox.as_ref().is_some_and(|p| {
                matches!(p.reason.as_deref(), None | Some("stopped" | "guided"))
                    && p.items.iter().any(|i| i.editable)
            }) {
                view.steer_path = f.path()?;
                if view.steer_path.is_some() {
                    allowed_ops.push(Operation::Steer);
                }
            }
            enriched = true;
        }
        if !enriched {
            return Ok(false);
        }
        // 保留普通票据原有的窗口与回合，不以另一个对象的身份覆盖。
        if view.view_id.is_none() {
            view.view_id = Some(view_id.clone());
        }
        if view.turn.is_none() {
            view.turn = Some(turn.clone());
        }
        for op in &allowed_ops {
            let name = op_wire_name(*op);
            if !view.allowed.contains(&name) {
                view.allowed.push(name);
            }
        }
        if !allowed_ops.is_empty() {
            let effective_view_id = view.view_id.clone().unwrap_or(view_id);
            let effective_turn = view.turn.clone().unwrap_or(turn);
            let ticket = runtime::DecisionTicket {
                host: host.into(),
                device: identity.0.clone(),
                pairing: identity.1,
                listener: rt.epoch,
                form,
                scope,
                view_id: effective_view_id,
                turn: effective_turn,
                turn_epoch,
                steer: view
                    .steer_path
                    .zip(view.outbox.as_ref().map(|o| o.revision.clone())),
                allowed_ops,
                shared_target,
                pending_digest: view.pending.as_ref().map(pending_digest).transpose()?,
                mode_before: view.current_mode.clone(),
                mode_options: view.modes.clone().unwrap_or_default(),
                pending_key,
                mode_revision,
            };
            if let Some(existing) = view.binding.as_deref() {
                if existing.starts_with("s-") || existing.starts_with("q-") {
                    rt.attach_decision_ticket(existing, sid, ticket)?;
                } else {
                    view.binding = Some(rt.issue_decision_view(sid, ticket)?);
                }
            } else {
                view.binding = Some(rt.issue_decision_view(sid, ticket)?);
            }
        }
        if has_live_pending && form == ProcessForm::Cli {
            if let Some(token) = view.binding.as_deref() {
                rt.revoke_message_ticket(token)?;
            }
        }
        drop(target_guard);
        if auth(st, rt, cookie, host, sid)? != identity {
            return Err(DENIED);
        }
        return Ok(true);
    }
    #[cfg(not(test))]
    {
        let _ = (identity, form, view);
        Ok(false)
    }
}

/// 严格校验决定类请求字段上限、结构与敏感字段，只输出受控摘要。
pub(super) fn prepare_decision(
    req: &ActionRequest,
    form: ProcessForm,
    actor: &str,
    paired: u64,
    host: &str,
    sid: &str,
) -> Result<(Operation, String, String, String), ActionError> {
    let op = action_op(req).ok_or(ActionError::ReadOnly)?;
    // App 形态严格禁止 Mode / AcceptPlan / ReturnPlan
    if form == ProcessForm::App
        && matches!(
            op,
            Operation::Steer
                | Operation::Stop
                | Operation::Mode
                | Operation::AcceptPlan
                | Operation::ReturnPlan
        )
    {
        return Err(ActionError::ReadOnly);
    }
    let kind = op_wire_name(op);
    let (object_key, payload_digest) = match req {
        ActionRequest::Steer {
            turn,
            item_id,
            revision,
            path,
            ..
        } => {
            if !id(turn)
                || item_id.len() > 85
                || !matches!(path.as_str(), "native" | "afterStop")
                || !revision
                    .parse::<i64>()
                    .is_ok_and(|n| n >= 0 && n.to_string() == *revision)
            {
                return Err(BAD.into());
            }
            (
                crate::services::antigravity_control::turn::object_key(turn),
                ledger::digest("steer-payload", &[turn, item_id, revision, path]),
            )
        }
        ActionRequest::Stop { turn, .. } => {
            if !id(turn) {
                return Err(BAD.into());
            }
            (
                crate::services::antigravity_control::turn::object_key(turn),
                ledger::digest("stop-payload", &[turn]),
            )
        }
        ActionRequest::Approve {
            turn,
            id: oid,
            revision,
            ..
        }
        | ActionRequest::Reject {
            turn,
            id: oid,
            revision,
            ..
        } => {
            if !id(turn) || !id(oid) || !id(revision) {
                return Err(BAD.into());
            }
            (
                ledger::object_decision_key(turn, oid, revision),
                ledger::digest("decision-payload", &[kind, turn, oid, revision]),
            )
        }
        ActionRequest::Answer {
            turn,
            id: oid,
            revision,
            answers,
            ..
        } => {
            if !id(turn)
                || !id(oid)
                || !id(revision)
                || answers.is_empty()
                || answers.len() > pending::MAX_QUESTIONS
            {
                return Err(BAD.into());
            }
            // 答案原文绝不入库/日志，只计算确定性摘要
            let mut parts: Vec<String> =
                vec![kind.into(), turn.clone(), oid.clone(), revision.clone()];
            for a in answers {
                if a.question_id.is_empty()
                    || a.question_id.len() > 256
                    || a.values.len() > pending::MAX_OPTIONS
                {
                    return Err(BAD.into());
                }
                if let Some(ft) = a.free_text.as_deref() {
                    if ft.len() > pending::MAX_FREE_TEXT_BYTES || ft.contains('\0') {
                        return Err(BAD.into());
                    }
                }
                parts.push(a.question_id.clone());
                parts.push(if a.skip == Some(true) {
                    "1".into()
                } else {
                    "0".into()
                });
                parts.push(serde_json::to_string(&a.values).map_err(|_| BAD)?);
                parts.push(a.free_text.clone().unwrap_or_default());
            }
            let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
            (
                ledger::object_decision_key(turn, oid, revision),
                ledger::digest("answer-payload", &refs),
            )
        }
        ActionRequest::Mode {
            revision, value, ..
        } => {
            if !id(revision) || value.is_empty() || value.len() > 64 || value.contains('\0') {
                return Err(BAD.into());
            }
            if !mode_rules::is_safe_mode_option(value) {
                return Err(ActionError::ReadOnly);
            }
            (
                ledger::mode_decision_key(revision),
                ledger::digest("mode-payload", &[kind, revision, value]),
            )
        }
        ActionRequest::AcceptPlan {
            turn,
            id: oid,
            revision,
            feedback,
            ..
        } => {
            if !id(turn) || !id(oid) || !id(revision) {
                return Err(BAD.into());
            }
            if !pending::plan_valid(true, true, feedback.as_deref()) {
                return Err(BAD.into());
            }
            (
                ledger::object_decision_key(turn, oid, revision),
                ledger::digest("plan-accept", &[kind, turn, oid, revision]),
            )
        }
        ActionRequest::ReturnPlan {
            turn,
            id: oid,
            revision,
            feedback,
            ..
        } => {
            if !id(turn) || !id(oid) || !id(revision) {
                return Err(BAD.into());
            }
            if !pending::plan_valid(true, false, feedback.as_deref()) {
                return Err(BAD.into());
            }
            let fb = feedback.as_deref().unwrap_or_default();
            (
                ledger::object_decision_key(turn, oid, revision),
                ledger::digest("plan-return", &[kind, turn, oid, revision, fb]),
            )
        }
        _ => return Err(ActionError::ReadOnly),
    };
    let request_digest = ledger::digest(
        &format!("http-{kind}"),
        &[
            actor,
            &paired.to_string(),
            host,
            sid,
            &object_key,
            &payload_digest,
        ],
    );
    Ok((op, object_key, payload_digest, request_digest))
}

pub(super) fn decision_fp(
    actor: &str,
    host: &str,
    ticket: &runtime::DecisionTicket,
    kind: &str,
    payload_digest: &str,
) -> String {
    let options = ledger::digest(
        "mode-options",
        &ticket
            .mode_options
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    let view_hash = ledger::digest(
        "decision-view",
        &[
            &ticket.view_id,
            &ticket.turn,
            ticket.pending_digest.as_deref().unwrap_or(""),
            ticket.mode_before.as_deref().unwrap_or(""),
            &options,
        ],
    );
    ledger::request_fingerprint(
        actor,
        host,
        &ticket.scope,
        &view_hash,
        kind,
        payload_digest,
        &[],
    )
}

fn ticket_matches_request(ticket: &runtime::DecisionTicket, req: &ActionRequest) -> bool {
    match req {
        ActionRequest::Steer {
            turn,
            revision,
            path,
            ..
        } => {
            ticket.turn == *turn
                && ticket
                    .steer
                    .as_ref()
                    .is_some_and(|(p, r)| *p == path && r == revision)
        }
        ActionRequest::Stop { turn, .. } => ticket.turn == *turn,
        ActionRequest::Approve {
            turn,
            id: oid,
            revision,
            ..
        }
        | ActionRequest::Reject {
            turn,
            id: oid,
            revision,
            ..
        }
        | ActionRequest::Answer {
            turn,
            id: oid,
            revision,
            ..
        }
        | ActionRequest::AcceptPlan {
            turn,
            id: oid,
            revision,
            ..
        }
        | ActionRequest::ReturnPlan {
            turn,
            id: oid,
            revision,
            ..
        } => ticket.pending_key.as_ref().is_some_and(|(t, i, r)| {
            ticket.turn == *turn && t == turn && i == oid && r == revision
        }),
        ActionRequest::Mode {
            revision, value, ..
        } => {
            ticket.mode_options.contains(value)
                && ticket.mode_revision.as_deref() == Some(revision.as_str())
        }
        _ => false,
    }
}

#[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
fn pretool_turn(review: &super::pretool::Review) -> String {
    ledger::digest("pretool-turn", &[&review.scope, &review.turn])
}

#[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
pub(super) fn project_pretool(
    st: &RemoteState,
    rt: &runtime::Runtime,
    actor: &str,
    paired: u64,
    view: &mut ControlView,
    review: Result<super::pretool::Review, &'static str>,
) -> Result<(), StatusCode> {
    let review = match review {
        Ok(r) => r,
        Err(reason) => {
            if matches!(
                reason,
                "approval_record_missing" | "approval_test_restart_required"
            ) {
                view.pre_tool_reason = Some(reason);
            }
            return Ok(());
        }
    };
    if view.form != ProcessForm::Cli
        || paired != review.pairing
        || !can_control(st)?
        || !rt.pretool.still_waiting(&view.session_id, &review)
    {
        return Err(STALE);
    }
    if let Some(token) = view.binding.as_deref() {
        rt.revoke_message_ticket(token)?;
    }
    view.allowed.clear();
    if review.approve {
        view.allowed.push("approve");
    }
    if review.reject {
        view.allowed.push("reject");
    }
    if view.allowed.is_empty() {
        return Err(STALE);
    }
    view.outbox = None;
    view.phase = "blocked";
    view.send_state = Some(super::wire::SendState::WindowBusy);
    view.reason = Some("decision_pending");
    let turn = pretool_turn(&review);
    view.turn = Some(turn.clone());
    view.view_id = Some(review.view.clone());
    let remaining = review
        .expires_at
        .saturating_duration_since(std::time::Instant::now())
        .as_millis()
        .min(90_000) as u64;
    if remaining == 0 {
        return Err(STALE);
    }
    view.pre_tool_remaining_ms = Some(remaining);
    view.pre_tool_file = Some(review.file.clone());
    view.pending = Some(Pending {
        id: review.object.clone(),
        revision: review.revision.clone(),
        turn,
        r#type: "preToolReadFile".into(),
        choices: view.allowed.iter().map(|s| s.to_string()).collect(),
        summary: "read_file".into(),
        questions: vec![],
        plan_full_content: None,
        plan_text: None,
    });
    view.binding = Some(rt.issue_pretool(actor, &view.host_id, &view.session_id, review)?);
    Ok(())
}

/// 决定类动作统一入口。
pub(super) fn dispatch_decision(
    st: &RemoteState,
    rt: &runtime::Runtime,
    cookie: &str,
    req: &ActionRequest,
) -> Result<Receipt, ActionError> {
    let (host, sid, token, action) = req.identity();
    if !id(action) || !id(token) {
        return Err(BAD.into());
    }
    let form = parse_session_id(sid).ok_or(BAD)?.0;
    let (actor, paired) = verify_origin(st, cookie, host, sid)?;
    rt.throttle(&actor)?;

    let (op, object_key, payload_digest, request_digest) =
        prepare_decision(req, form, &actor, paired, host, sid)?;
    let kind = op_wire_name(op);
    let token_digest = ledger::digest("token", &[token]);

    let read = || {
        if auth(st, rt, cookie, host, sid)? != (actor.clone(), paired) {
            return Err(DENIED);
        }
        let live_fp = rt
            .lookup_decision(sid, token)
            .ok()
            .filter(|t| t.allowed_ops.contains(&op) && ticket_matches_request(t, req))
            .map(|t| decision_fp(&actor, host, &t, kind, &payload_digest));
        let res = stored(
            st,
            &actor,
            host,
            sid,
            action,
            paired,
            Some((&request_digest, &token_digest, live_fp)),
        );
        rt.current()?;
        res
    };

    let closed = match read() {
        Ok(Some(old)) => return Ok(old),
        Ok(None) => false,
        Err(STALE) if rt.current() == Err(STALE) => true,
        Err(code) => return Err(code.into()),
    };

    // 生产环境无提供者：零登记直接返回 403 {"error":"antigravity_read_only"}
    let pretool = cfg!(all(debug_assertions, any(target_os = "macos", windows)))
        && token.starts_with("d-pretool-");
    if !has_any_provider(rt) && !pretool {
        return Err(ActionError::ReadOnly);
    }
    let valid_prefix =
        token.starts_with("d-") || token.starts_with("s-") || token.starts_with("q-");
    if !valid_prefix || !runtime::issued_for(token, &actor, host, sid, paired) {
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
            (&actor, host, action, &request_digest, &token_digest, paired as i64),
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
                    fingerprint: ledger::digest(
                        "unbound-decision",
                        &[&request_digest, &token_digest],
                    ),
                    kind: kind.into(),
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
    if !can_control(st)? {
        return reject(ActionError::ReadOnly);
    }
    #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
    if pretool {
        use crate::services::antigravity_control::approval_contract::Choice;
        let Some(review) = rt.pretool_review(token)? else {
            return reject(STALE.into());
        };
        let (turn, object, revision, choice) = match req {
            ActionRequest::Approve {
                turn, id, revision, ..
            } if review.approve => (turn, id, revision, Choice::ApproveOnce),
            ActionRequest::Reject {
                turn, id, revision, ..
            } if review.reject => (turn, id, revision, Choice::RejectOnce),
            _ => return reject(STALE.into()),
        };
        if form != ProcessForm::Cli
            || paired != review.pairing
            || *turn != pretool_turn(&review)
            || *object != review.object
            || *revision != review.revision
            || !st
                .store
                .with(|c| rt.tool_granted(c, token))
                .map_err(|_| BUSY)?
        {
            return reject(STALE.into());
        }
        let click = super::pretool::Click {
            review,
            action_id: action.into(),
            choice,
            request_digest: request_digest.clone(),
            token_digest: token_digest.clone(),
        };
        // /actions 已在阻塞工作线程内。交接后即使 HTTP 取消也只按原 ID 读账本。
        let result =
            tokio::runtime::Handle::current().block_on(rt.pretool.decide(cookie, host, sid, click));
        if let Some(saved) = read()? {
            return Ok(saved);
        }
        return match result {
            Ok(_) | Err("approval_unknown") => Err(BUSY.into()),
            Err(_) => reject(STALE.into()),
        };
    }
    let ticket = match rt.lookup_decision(sid, token) {
        Ok(t) => t,
        Err(STALE) => return reject(STALE.into()),
        Err(code) => return Err(code.into()),
    };
    if ticket.form != form
        || ticket.host != host
        || ticket.device != actor
        || ticket.pairing != paired
        || ticket.listener != rt.epoch
        || !ticket.allowed_ops.contains(&op)
        || !ticket_matches_request(&ticket, req)
    {
        return reject(STALE.into());
    }

    {
        let scope = ticket.scope.clone();
        let view_hash = ledger::digest("decision-view", &[&ticket.view_id, &ticket.turn]);
        let fp = decision_fp(&actor, host, &ticket, kind, &payload_digest);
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
            device: actor.clone(),
            device_name,
            host: host.into(),
            action: action.into(),
            session: sid.into(),
            scope,
            view: view_hash,
            kind: kind.into(),
            fingerprint: fp,
            phase: "reserved".into(),
            created_ms: chrono::Utc::now().timestamp_millis(),
        };

        // 事务登记 + 按 (host, scope, object_key) 跨设备/跨相反决定互斥
        // 对象锁尚未登记且 try_with 未进入时，释放监听保护再有界等库。
        // 任一登记事务开始后均直接使用其结果，不能据错误重试。
        let mut misses = 0;
        let reserved = loop {
            let mut missed = false;
            let outcome = rt
                .accept_turn(&st.store, &mut missed, |c| {
                    let tx = rusqlite::Transaction::new_unchecked(
                        c,
                        rusqlite::TransactionBehavior::Immediate,
                    )?;
                    if !authorized(&tx)? {
                        return Ok(Some(Err(DENIED)));
                    }
                    if !tool_authorized(&tx)? || !rt.tool_granted(&tx, token)? {
                        return Ok(Some(Err(STALE)));
                    }
                    if matches!(op, Operation::Stop | Operation::Steer)
                        && ticket.turn_epoch
                            != super::dispatch::turn_stop::generation(&tx, host, &row.scope)?
                    {
                        return Ok(Some(Err(STALE)));
                    }
                    match ledger::reserve_decision_tx(&tx, &row, &object_key)? {
                        ledger::Reservation::Fresh => {
                            register(&tx)?;
                            tx.commit()?;
                            Ok(Some(Ok(true)))
                        }
                        ledger::Reservation::Replay(_) => {
                            tx.commit()?;
                            Ok(Some(Ok(false)))
                        }
                        ledger::Reservation::Conflict | ledger::Reservation::Busy => {
                            tx.commit()?;
                            Ok(Some(Err(STALE)))
                        }
                    }
                })
                .map_err(|_| BUSY)?;
            if !missed || !matches!(op, Operation::Stop | Operation::Steer) || misses == 3 {
                break outcome;
            }
            misses += 1;
            if let Err(code) = rt.wait_for_registration(&st.store) {
                return reject(code.into());
            }
            if auth(st, rt, cookie, host, sid)? != (actor.clone(), paired)
                || !can_control(st)?
                || rt.lookup_decision(sid, token).as_ref() != Ok(&ticket)
            {
                return reject(STALE.into());
            }
        };
        match reserved {
            Some(Ok(true)) => {}
            Some(Ok(false)) => return Ok(read()?.ok_or(STALE)?),
            Some(Err(DENIED)) => return Err(DENIED.into()),
            Some(Err(STALE)) => return reject(STALE.into()),
            Some(Err(code)) => return Err(code.into()),
            None => return reject(rt.current().err().unwrap_or(BUSY).into()),
        }

        #[cfg(test)]
        {
            let key = (actor.as_str(), host, action);
            if matches!(op, Operation::Stop | Operation::Steer) {
                let result = super::dispatch::turn_stop::execute(st, rt, cookie, &ticket, req);
                if !matches!(result, Ok(true)) {
                    release_reserved_as_not_sent(st, key, "staleOrDenied");
                }
                result?;
            } else if op == Operation::Mode {
                execute_mode(st, rt, cookie, token, paired, key, &ticket, req)?;
            } else {
                execute_pending(st, rt, cookie, token, paired, key, &ticket, op, req)?;
            }
        }
        Ok(read()?.ok_or(BUSY)?)
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn execute_pending(
    st: &RemoteState,
    rt: &runtime::Runtime,
    cookie: &str,
    token: &str,
    paired: u64,
    key: ledger::ActionKey<'_>,
    ticket: &runtime::DecisionTicket,
    op: Operation,
    req: &ActionRequest,
) -> Result<(), ActionError> {
    let Some(pf) = pending_fixture(rt) else {
        release_reserved_as_not_sent(st, key, "noProvider");
        return Err(ActionError::ReadOnly);
    };
    if let Some(hook) = pf.before_accept.lock().ok().and_then(|mut h| h.take()) {
        hook();
    }
    let expected_key = match req {
        ActionRequest::Approve {
            turn,
            id: oid,
            revision,
            ..
        }
        | ActionRequest::Reject {
            turn,
            id: oid,
            revision,
            ..
        }
        | ActionRequest::Answer {
            turn,
            id: oid,
            revision,
            ..
        }
        | ActionRequest::AcceptPlan {
            turn,
            id: oid,
            revision,
            ..
        }
        | ActionRequest::ReturnPlan {
            turn,
            id: oid,
            revision,
            ..
        } => (turn.as_str(), oid.as_str(), revision.as_str()),
        _ => {
            release_reserved_as_not_sent(st, key, "invalidRequest");
            return Err(BAD.into());
        }
    };

    let host_payload = (st.host_source)();
    let host_ok = api::host_id_from_payload(&host_payload).as_str() == Some(ticket.host.as_str())
        && host_payload["enabledTools"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|t| t == "antigravity"));

    let observed =
        super::dispatch::decision_target(st, rt, cookie, &ticket.host, req.identity().1, false);
    let target_guard = match observed {
        Ok(ref t) if t == &ticket.shared_target => {
            super::dispatch::lock_decision_target(rt, t, false)
        }
        _ => Err(STALE),
    };
    let Ok(_target_guard) = target_guard else {
        release_reserved_as_not_sent(st, key, "staleOrDenied");
        return Ok(());
    };
    // 额外视图授权可被单独撤销。按目标、视图授权、对象、操作资格的顺序持锁至首次消费。
    let Ok(extra_views) = pf.extra_views.lock() else {
        release_reserved_as_not_sent(st, key, "lockUnavailable");
        return Err(BUSY.into());
    };
    let granted = pf.view_id == ticket.view_id || extra_views.contains(&ticket.view_id);
    // 固定顺序持锁：pending -> proven_ops -> rt.accept（原子复核并执行一次，绝不在锁内做文件 I/O）
    let mut live_pending = match pf.pending.lock() {
        Ok(g) => g,
        Err(_) => {
            release_reserved_as_not_sent(st, key, "lockUnavailable");
            return Err(BUSY.into());
        }
    };
    let proven = match pf.proven_ops.lock() {
        Ok(g) => g,
        Err(_) => {
            drop(live_pending);
            release_reserved_as_not_sent(st, key, "lockUnavailable");
            return Err(BUSY.into());
        }
    };

    let mut shadow_to_write: Option<std::path::PathBuf> = None;
    let accept_res = rt.accept(&st.store, |c| {
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        let now = chrono::Utc::now().timestamp_millis();
        let device_ok = pairing::device_valid_checked(&tx, cookie, now)?;
        let pairing_ok: bool = ledger::granted(&tx, cookie, paired as i64).unwrap_or(false);
        let tool_ok = tool_authorized(&tx)? && rt.tool_granted(&tx, token)?;
        let ticket_session = match req {
            ActionRequest::Approve { session_id, .. }
            | ActionRequest::Reject { session_id, .. }
            | ActionRequest::Answer { session_id, .. }
            | ActionRequest::AcceptPlan { session_id, .. }
            | ActionRequest::ReturnPlan { session_id, .. } => session_id.as_str(),
            _ => "",
        };
        let ticket_ok = rt.decision_ticket(ticket_session, token).as_ref() == Ok(ticket);
        let live_ok = live_pending.as_ref().is_some_and(|p| {
            let ops = allowed_pending_ops(ticket.form, p, &proven);
            ops.contains(&op)
                && ticket.pending_digest.is_some()
                && pending_digest(p).ok() == ticket.pending_digest
                && pending::same_pending(
                    expected_key,
                    Some((p.turn.as_str(), p.id.as_str(), p.revision.as_str())),
                )
                && match req {
                    ActionRequest::Answer { answers, .. } => {
                        p.r#type == "questions" && pending::valid_group(&p.questions, answers)
                    }
                    ActionRequest::AcceptPlan { feedback, .. } => {
                        p.r#type == "plan"
                            && p.plan_full_content == Some(true)
                            && p.plan_text.as_deref().is_some_and(|s| !s.trim().is_empty())
                            && pending::plan_valid(true, true, feedback.as_deref())
                    }
                    ActionRequest::ReturnPlan { feedback, .. } => {
                        p.r#type == "plan"
                            && p.plan_full_content == Some(true)
                            && p.plan_text.as_deref().is_some_and(|s| !s.trim().is_empty())
                            && pending::plan_valid(true, false, feedback.as_deref())
                    }
                    ActionRequest::Approve { .. } | ActionRequest::Reject { .. } => {
                        p.r#type == "permission"
                    }
                    _ => false,
                }
        });
        if !(granted && host_ok && device_ok && pairing_ok && tool_ok && ticket_ok && live_ok) {
            let _ = ledger::settle_decision_tx(
                &tx,
                key,
                "reserved",
                "notSent",
                None,
                Some("staleOrDenied"),
            )?;
            tx.commit()?;
            return Ok(Some(None));
        }
        if !ledger::settle_decision_tx(&tx, key, "reserved", "dispatching", None, None)? {
            tx.commit()?;
            return Ok(Some(None));
        }
        // 持久化越过派发边界后才允许模拟端消费。后续故障不再退回 reserved。
        tx.commit()?;
        let (outcome, link) = pending::PendingPort::decide(pf.as_ref(), req, ticket);
        let verified = match &link {
            Some(l) => l.matches(c, key)?,
            None => false,
        };
        if outcome != Outcome::Applied || !verified {
            if outcome == Outcome::Applied {
                *live_pending = None;
            }
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            ledger::settle_decision_tx(
                &tx,
                key,
                "dispatching",
                match outcome {
                    Outcome::NotSent => "notSent",
                    Outcome::Accepted => "accepted",
                    _ => "unknown",
                },
                None,
                Some("portOutcome"),
            )?;
            tx.commit()?;
            return Ok(Some(None));
        }
        *live_pending = None;
        if op == Operation::Approve {
            shadow_to_write = pf.shadow_file.clone();
        }
        Ok(Some(link))
    });
    drop(proven);
    drop(live_pending);
    drop(extra_views);
    drop(_target_guard);

    let accepted = match accept_res {
        Ok(v) => v,
        Err(_) => {
            release_reserved_as_not_sent(st, key, "acceptError");
            return Err(BUSY.into());
        }
    };
    if accepted.is_none() {
        release_reserved_as_not_sent(st, key, "listenerClosed");
    }
    let Some(Some(link)) = accepted else {
        return Ok(());
    };
    // 文件效果与回执发布必须按序，失败时锁和原动作均保留，绝不补写。
    let written = shadow_to_write.is_none_or(|path| std::fs::write(path, "approved-once").is_ok());
    let native_ref = link.native_ref.clone();
    let linked = written
        && pf.links.lock().is_ok_and(|mut links| {
            links.insert(link.owner.clone(), link);
            true
        });
    let applied = linked && !pf.delayed.load(std::sync::atomic::Ordering::Acquire);
    st.store
        .with(|c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            if applied {
                ledger::settle_decision_tx(
                    &tx,
                    key,
                    "dispatching",
                    "applied",
                    Some(&native_ref),
                    None,
                )?;
            } else {
                ledger::settle_decision_tx(
                    &tx,
                    key,
                    "dispatching",
                    "unknown",
                    None,
                    Some("receiptDelayed"),
                )?;
            }
            tx.commit()
        })
        .map_err(|_| BUSY)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn execute_mode(
    st: &RemoteState,
    rt: &runtime::Runtime,
    cookie: &str,
    token: &str,
    paired: u64,
    key: ledger::ActionKey<'_>,
    ticket: &runtime::DecisionTicket,
    req: &ActionRequest,
) -> Result<(), ActionError> {
    let Some(mf) = mode_fixture(rt) else {
        release_reserved_as_not_sent(st, key, "noProvider");
        return Err(ActionError::ReadOnly);
    };
    if let Some(hook) = mf.before_accept.lock().ok().and_then(|mut h| h.take()) {
        hook();
    }
    let (session_id, expected_rev, chosen) = match req {
        ActionRequest::Mode {
            session_id,
            revision,
            value,
            ..
        } => (session_id.as_str(), revision.as_str(), value.as_str()),
        _ => {
            release_reserved_as_not_sent(st, key, "invalidRequest");
            return Err(BAD.into());
        }
    };
    let host_payload = (st.host_source)();
    let host_ok = api::host_id_from_payload(&host_payload).as_str() == Some(ticket.host.as_str())
        && host_payload["enabledTools"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|t| t == "antigravity"));

    let observed =
        super::dispatch::decision_target(st, rt, cookie, &ticket.host, req.identity().1, true);
    let target_guard = match observed {
        Ok(ref t) if t == &ticket.shared_target => {
            super::dispatch::lock_decision_target(rt, t, true)
        }
        _ => Err(STALE),
    };
    let Ok(_target_guard) = target_guard else {
        release_reserved_as_not_sent(st, key, "staleOrDenied");
        return Ok(());
    };
    // 固定锁顺序：pf.pending -> mf(current_mode, modes, mode_revision) -> rt.accept，消除 TOCTOU
    let pending_guard = match pending_fixture(rt)
        .filter(|p| p.form == ticket.form && p.scope == ticket.scope && p.turn == ticket.turn)
    {
        Some(pf) => match pf.pending.lock() {
            Ok(g) => Some(g),
            Err(_) => {
                release_reserved_as_not_sent(st, key, "lockUnavailable");
                return Err(BUSY.into());
            }
        },
        None => None,
    };
    let mut current_mode = match mf.current_mode.lock() {
        Ok(g) => g,
        Err(_) => {
            drop(pending_guard);
            release_reserved_as_not_sent(st, key, "lockUnavailable");
            return Err(BUSY.into());
        }
    };
    let modes = match mf.modes.lock() {
        Ok(g) => g,
        Err(_) => {
            drop(current_mode);
            drop(pending_guard);
            release_reserved_as_not_sent(st, key, "lockUnavailable");
            return Err(BUSY.into());
        }
    };
    let mut mode_rev = match mf.mode_revision.lock() {
        Ok(g) => g,
        Err(_) => {
            drop(modes);
            drop(current_mode);
            drop(pending_guard);
            release_reserved_as_not_sent(st, key, "lockUnavailable");
            return Err(BUSY.into());
        }
    };

    let (Ok(mut next), Ok(mut links)) = (mf.next_turn_mode.lock(), mf.links.lock()) else {
        release_reserved_as_not_sent(st, key, "lockUnavailable");
        return Ok(());
    };
    let (Ok(proven), Ok(busy)) = (mf.proven.lock(), mf.busy.lock()) else {
        release_reserved_as_not_sent(st, key, "lockUnavailable");
        return Ok(());
    };
    let accept_res = rt.accept(&st.store, |c| {
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        let now = chrono::Utc::now().timestamp_millis();
        let device_ok = pairing::device_valid_checked(&tx, cookie, now)?;
        let pairing_ok: bool = ledger::granted(&tx, cookie, paired as i64).unwrap_or(false);
        let tool_ok = tool_authorized(&tx)? && rt.tool_granted(&tx, token)?;
        let ticket_ok = rt.decision_ticket(session_id, token).as_ref() == Ok(ticket);
        // 在临界区内重新读取 proven、busy 与待办状态，彻底消除 TOCTOU
        let has_pending = pending_guard.as_ref().is_some_and(|g| g.is_some());
        let allowed = admit(ProcessForm::Cli, Operation::Mode, true, *proven)
            && modes
                .iter()
                .filter(|m| mf.safe_options.contains(m) && mode_rules::is_safe_mode_option(m))
                .eq(ticket.mode_options.iter())
            && !has_pending
            && ticket.mode_before.as_ref() == current_mode.as_ref()
            && current_mode.as_deref() != Some(chosen)
            && mode_rules::mode_allowed(!*busy, expected_rev, &mode_rev, &modes, chosen);
        if !(host_ok && device_ok && pairing_ok && tool_ok && ticket_ok && allowed) {
            let _ = ledger::settle_decision_tx(
                &tx,
                key,
                "reserved",
                "notSent",
                None,
                Some("staleOrDenied"),
            )?;
            tx.commit()?;
            return Ok(Some(false));
        }
        if !ledger::settle_decision_tx(&tx, key, "reserved", "dispatching", None, None)? {
            tx.commit()?;
            return Ok(Some(false));
        }
        tx.commit()?;
        *current_mode = Some(chosen.to_string());
        *next = Some(chosen.to_string());
        let next_rev = format!("{expected_rev}.next");
        *mode_rev = next_rev;
        mf.switch_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let link = pending::DecisionLink::observed(req, ticket, &mf.result_fault);
        let verified = match &link {
            Some(l) => l.matches(c, key)?,
            None => false,
        };
        let native_ref = link.as_ref().map(|l| l.native_ref.clone());
        if let Some(link) = link.filter(|_| verified) {
            links.insert(link.owner.clone(), link);
        }
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        let delayed = mf.delayed.load(std::sync::atomic::Ordering::Acquire);
        if delayed || !verified {
            let _ = ledger::settle_decision_tx(
                &tx,
                key,
                "dispatching",
                "unknown",
                None,
                Some("receiptDelayed"),
            )?;
        } else {
            let _ = ledger::settle_decision_tx(
                &tx,
                key,
                "dispatching",
                "applied",
                native_ref.as_deref(),
                None,
            )?;
        }
        tx.commit()?;
        Ok(Some(true))
    });
    drop(links);
    drop(next);
    drop(mode_rev);
    drop(modes);
    drop(current_mode);
    drop(pending_guard);

    let accepted = match accept_res {
        Ok(v) => v,
        Err(_) => {
            release_reserved_as_not_sent(st, key, "acceptError");
            return Err(BUSY.into());
        }
    };
    if accepted.is_none() {
        release_reserved_as_not_sent(st, key, "listenerClosed");
    }
    Ok(())
}

/// 决定类动作只读核对（GET /antigravity/receipt）。
/// 绝不走消息 `USER_INPUT` 水位；只查独立原生决定引用。
pub(super) fn query_decision(
    st: &RemoteState,
    rt: &runtime::Runtime,
    actor: &str,
    paired: u64,
    host: &str,
    sid: &str,
    action: &str,
    kind: &str,
) -> Result<Receipt, StatusCode> {
    {
        // 并发查询可能已正式结算并释放引导锁。缺锁或缺引用都不能回传首读旧值。
        let read =
            || stored(st, actor, host, sid, action, paired, None)?.ok_or(StatusCode::NOT_FOUND);
        let key = (actor, host, action);
        #[cfg(test)]
        if let Some(hook) = rt
            .fixture
            .as_ref()
            .and_then(|f| f.stop.interleave_decision.lock().unwrap().take())
        {
            hook()
        }
        let object_key: Option<String> = st
            .store
            .with(|c| {
                c.query_row(
                    "SELECT object_key FROM agy_decision_locks WHERE device=?1 AND host=?2 AND action=?3",
                    key,
                    |r| r.get(0),
                )
                .optional()
            })
            .map_err(|_| BUSY)?;
        let Some(object_key) = object_key else {
            return read();
        };
        let owner = ledger::digest("decision-owner", &[actor, host, action, &object_key]);
        #[cfg(not(test))]
        let link: Option<pending::DecisionLink> = {
            let _ = (rt, kind, owner);
            None
        };
        #[cfg(test)]
        let link = if matches!(kind, "stop" | "steer") {
            super::dispatch::turn_stop::read(rt, &owner)
        } else if kind == "mode" {
            mode_fixture(rt).and_then(|mf| {
                if mf.delayed.load(std::sync::atomic::Ordering::Acquire) {
                    None
                } else {
                    mf.links.lock().ok()?.get(&owner).cloned()
                }
            })
        } else {
            pending_fixture(rt).and_then(|pf| {
                if pf.delayed.load(std::sync::atomic::Ordering::Acquire) {
                    None
                } else {
                    pf.links.lock().ok()?.get(&owner).cloned()
                }
            })
        };
        let Some(link) = link else {
            return read();
        };
        if matches!(kind, "stop" | "steer") {
            super::dispatch::turn_stop::settle(st, key, Some(link))?;
            return read();
        }
        st.store
            .with(|c| {
                let tx = rusqlite::Transaction::new_unchecked(
                    c,
                    rusqlite::TransactionBehavior::Immediate,
                )?;
                if !link.matches(&tx, key)? {
                    return Ok(());
                }
                let phase = ledger::phase(&tx, key)?;
                if matches!(phase.as_str(), "dispatching" | "accepted" | "unknown") {
                    let _ = ledger::settle_decision_tx(
                        &tx,
                        key,
                        &phase,
                        "applied",
                        Some(&link.native_ref),
                        None,
                    )?;
                }
                tx.commit()
            })
            .map_err(|_| BUSY)?;
        return read();
    }
}
