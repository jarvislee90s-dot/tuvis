//! Windows ordinary-specific orchestration. A Stop ticket is a short-lived,
//! per-device confirmation, NOT a substitute for durable host/device authorization.
//! Only the private WorkerClaim returned by this transaction can reach either writer.
use super::*;
use crate::database::dao::codex_windows_stop_attempt::{
    Attempt, AttemptRef, Begin, EvidenceRoute, Phase, Refusal, Target,
};
use crate::remote::codex_stop_escape::{windows_admission, windows_ledger as ledger};
use crate::remote::ordinary_dev_native_send as ordinary;
use crate::services::{
    codex_desktop_ipc::{adapter::StopWriteDeviceGate, budget::Deadline},
    codex_desktop_stop::windows_uia,
};
use std::{
    task::Poll,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Refusal>;
type Generation = (u64, u64, u64);
// Do not accumulate waiters behind a blocked native worker. A still-entered
// writer owns its slot until physical completion; process exit leaves the
// persistent attempt and its hold for explicit reconciliation.
static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

fn failed(reason: &str) -> Response {
    // In particular, no status code is a proof that a Stop was not sent.
    error_body(StatusCode::CONFLICT, reason, None)
}
fn refusal_code(e: Refusal) -> &'static str {
    match e {
        Refusal::TargetMismatch => "stop_target_unverified",
        Refusal::InvalidEvidence => "stop_formal_target_unverified",
        Refusal::Unavailable => "stop_state_busy",
        Refusal::Stale => "stop_attempt_stale",
        Refusal::Held => "stop_attempt_exists",
        Refusal::NotEligible => "stop_not_eligible",
    }
}
fn refused(e: Refusal) -> Response {
    failed(refusal_code(e))
}

fn time_unknown() -> Response {
    json_no_store(
        StatusCode::ACCEPTED,
        serde_json::json!({"ok":false,"uncertain":true,
        "reasonCode":"stop_dispatch_unconfirmed","queuePaused":true,"queuePauseKnown":false}),
    )
}

async fn blocking<T: Send + 'static>(
    deadline: Instant,
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    if Instant::now() >= deadline {
        return Err(Refusal::Stale);
    }
    tokio::time::timeout_at(deadline.into(), tokio::task::spawn_blocking(f))
        .await
        .map_err(|_| Refusal::Stale)?
        .map_err(|_| Refusal::Unavailable)?
}

async fn view(st: &Arc<RemoteState>, device: &str, attempt: Attempt) -> Response {
    use crate::remote::pairing::device_valid_checked;
    let dto = ledger::StopAttemptDto::from(&attempt);
    let st2 = st.clone();
    let d = device.to_owned();
    let sid = dto.session_id.clone();
    let checked = tokio::task::spawn_blocking(move || {
        st2.store.try_with(|c| {
            if !matches!(device_valid_checked(c, &d, (st2.now_source)()), Ok(true)) {
                return None;
            }
            // Read all reasons, even when some other manual/priority hold is older.
            Some(
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM main.codex_queue_pause WHERE thread_id=?)",
                    [&sid],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(true),
            )
        })
    });
    let paused = match tokio::time::timeout(Duration::from_millis(250), checked).await {
        Ok(Ok(Some(Some(paused)))) => paused,
        Ok(Ok(Some(None))) => return forbidden_defense(),
        _ => return failed("stop_state_busy"),
    };
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "ok":true, "stopAttempt":dto, "queuePaused":paused,
            "uncertain":matches!(attempt.phase(),Phase::Claimed|Phase::Uncertain),
            "reasonCode":attempt.reason_code()
        }),
    )
}

fn durable_gate<R>(
    st: &RemoteState,
    device: &str,
    k: &AttemptRef,
    stamp: Generation,
    deadline: Instant,
    action: impl FnOnce() -> R,
) -> Option<R> {
    if Instant::now() >= deadline {
        return None;
    }
    let lock = st.store.uia_write_permit_gate();
    let _permit = lock.try_read().ok()?;
    st.store.try_with(|c|{
        if !matches!(crate::remote::pairing::device_valid_checked(c,device,(st.now_source)()), Ok(true)){return None;}
        // Same DB lock as revocation, scoped retirement, other in-process
        // writers, and the attempt CAS. A competing terminal observation must
        // not leave an enqueued interrupt eligible to start.
        let exact:bool=c.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.codex_windows_stop_attempt a
             JOIN main.codex_queue_pause q ON q.pause_token=a.pause_token AND q.thread_id=a.thread_id
              AND q.pause_turn_id=a.turn_id AND q.pause_reason='windows_stop_review'
              AND q.linked_pause_token IS NULL AND q.priority_action_id IS NULL
             JOIN main.settings h ON h.key='remote.host_id' AND h.value=a.host_id
             WHERE a.host_id=? AND a.thread_id=? AND a.turn_id=? AND a.attempt_id=?
               AND a.revision=? AND a.phase='claimed' AND a.dispatch_done=0)",
            rusqlite::params![k.target.host_id,k.target.thread_id,k.target.turn_id,k.attempt_id,k.revision],
            |r|r.get(0)).unwrap_or(false);
        if !exact || Instant::now()>=deadline{return None}
        ordinary::with_stop239_runtime(stamp,action)
    }).flatten()
}

pub(super) async fn interrupt(
    st: Arc<RemoteState>,
    device: String,
    session: crate::session::Session,
    req: InterruptTurnReq,
    front: Deadline,
) -> Response {
    let Some(deadline) = front.instant().map(|t| t.into_std()) else {
        return bad_request();
    };
    if Instant::now() >= deadline {
        return failed("front_budget_exhausted");
    }
    let (Some(host), Some(turn), Some(token)) =
        (req.expected_host_id, req.turn_id, req.stop_target_token)
    else {
        return failed("stop_target_token_required");
    };
    if req.session_id != session.id {
        return failed("stop_target_unverified");
    }
    let ticket = match windows_admission::lookup(&token, &device, &host, &session.id, &turn) {
        Ok(t) => t,
        Err(e) => return failed(e),
    };
    let target = Target {
        host_id: host,
        session_id: session.id.clone(),
        thread_id: session.id.clone(),
        turn_id: turn,
    };
    let lookup = st.clone();
    let d = device.clone();
    let t = target.clone();
    let existing = blocking(deadline, move || {
        let scope =
            stop239_read_scope(&lookup, &d, &t.session_id).map_err(|_| Refusal::TargetMismatch)?;
        if scope.host != t.host_id || scope.key.thread_id != t.thread_id {
            return Err(Refusal::TargetMismatch);
        }
        lookup.codex_control.router.store().read_windows_stop(&t)
    })
    .await;
    match existing {
        Ok(Some(a)) if ticket.may_read_attempt(&a.reference().attempt_id) => {
            return view(&st, &device, a).await
        }
        Ok(Some(_)) => return failed("stop_target_token_consumed"),
        Err(e) => return refused(e),
        _ if ticket.was_spent() => return failed("stop_target_token_consumed"),
        _ => {}
    }
    let Ok(slot) = WORKERS.try_acquire() else {
        return failed("stop_state_busy");
    };
    // Detached operation owns claim+worker. Cancelling the HTTP waiter cannot
    // strand a newly committed claim between the database and worker handoff.
    let call = tokio::spawn(run_interrupt(
        st.clone(),
        device.clone(),
        target,
        ticket,
        deadline,
        slot,
    ));
    match tokio::time::timeout_at(deadline.into(), call).await {
        Ok(Ok(Ok(Some(a)))) => view(&st, &device, a).await,
        Ok(Ok(Ok(None))) => json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({"ok":false,"uncertain":false,"reasonCode":"stop_not_sent","delivery":"not_sent"}),
        ),
        Ok(Ok(Err(e))) => refused(e),
        _ => time_unknown(),
    }
}

async fn run_interrupt(
    st: Arc<RemoteState>,
    device: String,
    target: Target,
    ticket: windows_admission::Ticket,
    front: Instant,
    slot: tokio::sync::SemaphorePermit<'static>,
) -> Result<Option<Attempt>> {
    let deadline = front.min(ticket.deadline());
    let PreparedWindowsStop {
        route,
        evidence,
        expected,
        pre,
        thread_key: key,
        runtime_generation: stamp,
        narrow,
        observed_ipc,
    } = observe_windows_stop_route(&st, &device, &target.session_id, deadline)
        .await
        .map_err(|_| Refusal::NotEligible)?;
    if !ticket.matches_route(&route) {
        return Err(Refusal::Stale);
    }
    let stop_deadline = deadline.min(pre.expires_at());
    let write_gen = observed_ipc.write_generation;
    let read_before_claim = observed_ipc.clone();
    let lock = st.codex_control.router.thread_dispatch_lock(&key);
    let thread = tokio::time::timeout_at(stop_deadline.into(), lock.lock_owned())
        .await
        .map_err(|_| Refusal::Stale)?;
    let adapter = st.codex_control.adapter.clone();
    let store = st.codex_control.router.store().clone();
    let (s2, a2, k2, d2, t2, r2) = (
        store.clone(),
        adapter.clone(),
        key.clone(),
        device.clone(),
        target.clone(),
        evidence.clone(),
    );
    // Always join this task in the detached owner even after front expiry. The
    // proof and ticket are rechecked at SQLite COMMIT, not only before lock acquisition.
    let claim_ticket = ticket.clone();
    let begun = tokio::task::spawn_blocking(move || {
        let _thread = thread;
        // A competing device may have committed during the formal read. This
        // read-only fast path doesn't rotate unrelated live-action leases.
        if let Some(a) = s2.read_windows_stop(&t2)? {
            return if claim_ticket.may_read_attempt(&a.reference().attempt_id) {
                Ok(Begin::Existing(a))
            } else {
                Err(Refusal::Stale)
            };
        }
        let frozen = r2.clone();
        let turn = t2.turn_id.clone();
        ledger::claim(&s2, &d2, t2, r2, expected, pre, write_gen, move |commit| {
            ordinary::with_stop239_runtime(stamp, || {
                let guarded = || {
                    if Instant::now() < stop_deadline
                        && claim_ticket.matches_route(&route)
                        && claim_ticket.consume_once()
                    {
                        // Also retires pre-issued confirmations for the same stable
                        // target. Even a proven-zero/rolled-back claim needs a new
                        // explicit confirmation; never restore these spent nonces.
                        commit()
                    } else {
                        Err(Refusal::Stale)
                    }
                };
                match &frozen {
                    EvidenceRoute::Ipc { .. } => {
                        a2.with_stop_claim_gate(&k2, &turn, &frozen, guarded)
                    }
                    EvidenceRoute::NarrowUiStop { .. } => {
                        a2.with_stop_narrow_facts(&k2, &turn, &read_before_claim, guarded)?
                    }
                }
            })
            .ok_or(Refusal::Stale)?
        })
    })
    .await
    .map_err(|_| Refusal::Unavailable)??;
    let claim = match begun {
        Begin::Existing(a) if ticket.may_read_attempt(&a.reference().attempt_id) => {
            return Ok(Some(a))
        }
        Begin::Existing(_) => return Err(Refusal::Stale),
        Begin::Claimed(c) => c,
    };
    let k = claim.record().reference().clone();
    let exp = claim.record().frozen().expected.clone();
    let anchor = claim.record().frozen().pre.clone();
    log::info!("codex_windows_stop attempt={} phase=claimed", k.attempt_id);
    let worker = Arc::new(claim.into_worker());
    // No new baseline for reconciliation. This second read can only *deny* the
    // physical write; it never replaces the claim's original anchor/watermark.
    // Expiry and current target/permission also checked in actual writer.
    let now_proof = if ticket.bind_attempt(&k.attempt_id) {
        ledger::verify_active_stop_pre(&target.thread_id, &exp, &anchor, stop_deadline).await
    } else {
        // Failed/expired binding has no native rights; dispatch cleanup below
        // can release only the newly won, provably never-started capability.
        Err(Refusal::Stale)
    };
    let accepted = match now_proof {
        Ok(fresh_until) if Instant::now() < fresh_until => {
            let until = stop_deadline.min(fresh_until);
            match evidence {
                EvidenceRoute::Ipc { .. } => {
                    let (s, d, r) = (st.clone(), device.clone(), k.clone());
                    let gate: StopWriteDeviceGate = Arc::new(move |io| {
                        durable_gate(&s, &d, &r, stamp, until, io)
                            .unwrap_or_else(|| Poll::Ready(Err("stop_target_unverified".into())))
                    });
                    let rpc = adapter
                        .interrupt_windows_stop_claimed(
                            &key,
                            &target.turn_id,
                            evidence,
                            until,
                            worker.boundary(),
                            gate,
                        )
                        .await;
                    rpc.delivery == Delivery::Accepted
                }
                EvidenceRoute::NarrowUiStop { .. } => {
                    if let Some(c) = narrow {
                        let (s, d, r, t) = (
                            st.clone(),
                            device.clone(),
                            k.clone(),
                            target.turn_id.clone(),
                        );
                        let boundary = worker.boundary();
                        let _ = tokio::task::spawn_blocking(move || {
                            let (permit, _) = windows_uia::StopPermit::from_claim(
                                c.clone(),
                                boundary,
                                move |invoke| {
                                    durable_gate(&s, &d, &r, stamp, until, || {
                                        adapter
                                            .with_stop_narrow_facts(&key, &t, &observed_ipc, invoke)
                                            .is_ok()
                                    }) == Some(true)
                                },
                            );
                            windows_uia::invoke_verified_once(c, permit, until)
                        })
                        .await;
                    }
                    // UIA Invoke cannot certify Desktop acceptance or interruption.
                    false
                }
            }
        }
        _ => false,
    };
    let (s, r, w) = (store.clone(), k.clone(), worker.clone());
    let recorded =
        tokio::task::spawn_blocking(move || ledger::finish_dispatch(&s, &r, &w, accepted))
            .await
            .map_err(|_| Refusal::Unavailable)??;
    let Some(a) = recorded else {
        log::info!(
            "codex_windows_stop attempt={} delivery=not_sent",
            k.attempt_id
        );
        return Ok(None);
    };
    log::info!(
        "codex_windows_stop attempt={} phase={:?} dispatch_done={}",
        k.attempt_id,
        a.phase(),
        a.dispatch_done()
    );
    if !a.dispatch_done() {
        let (s, r, w) = (store.clone(), k, worker);
        tokio::spawn(async move {
            let _slot = slot;
            // One watcher per physical in-flight worker (global bound above).
            // Never release on time alone; subsequent GET doesn't mutate.
            while w.completed().is_err() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            let _ =
                tokio::task::spawn_blocking(move || ledger::finish_dispatch(&s, &r, &w, accepted))
                    .await;
        });
    }
    if Instant::now() < front
        && matches!(
            a.phase(),
            Phase::Claimed | Phase::Accepted | Phase::Uncertain
        )
    {
        if let Ok(verified) =
            ledger::reconcile(store, device, a.reference().clone(), front, true).await
        {
            return Ok(Some(verified));
        }
    }
    Ok(Some(a))
}

/// Only issue a retryable no-mutation receipt after a known pre-commit
/// refusal (or joined rollback before commit was entered), AND after a fresh
/// caller/host/attempt/hold read under the same DeviceStore lock. No receipt
/// on stale revision, changed host, missing/invalid hold, revoked device or
/// unavailable evidence. This is not a new resume permission or a dispatch.
async fn resume_not_applied(
    st: &Arc<RemoteState>,
    device: &str,
    reference: &AttemptRef,
    deadline: Instant,
    fallback_code: &'static str,
) -> Response {
    use crate::database::dao::codex_windows_stop_attempt as stop;
    let (s, d, r) = (st.clone(), device.to_owned(), reference.clone());
    let checked = blocking(deadline, move || {
        s.store
            .try_with(|c| {
                if !matches!(
                    crate::remote::pairing::device_valid_checked(c, &d, (s.now_source)()),
                    Ok(true)
                ) {
                    return Err(Refusal::TargetMismatch);
                }
                // read_attempt verifies persisted host/settings and the exact
                // owned windows_stop_review marker, not just a row or pause count.
                let a = stop::read_attempt(c, &r.target)?.ok_or(Refusal::Stale)?;
                if a.reference() != &r
                    || !matches!(a.phase(), Phase::Interrupted | Phase::TerminalVerified)
                    || !a.dispatch_done()
                {
                    return Err(Refusal::Stale);
                }
                Ok(())
            })
            .ok_or(Refusal::Unavailable)?
    })
    .await;
    if checked.is_err() {
        return failed(fallback_code);
    }
    json_no_store(
        StatusCode::CONFLICT,
        serde_json::json!({
            "ok": false,
            "error": "stop_target_unverified",
            "resumeDelivery": "not_applied",
            "hostId": reference.target.host_id,
            "sessionId": reference.target.session_id,
            "turnId": reference.target.turn_id,
            "attemptId": reference.attempt_id,
            "revision": reference.revision,
        }),
    )
}

pub(super) async fn operate(
    st: Arc<RemoteState>,
    device: String,
    req: WindowsStopAttemptReq,
    resume: bool,
) -> Response {
    let deadline = Instant::now() + Duration::from_secs(7);
    let reference = AttemptRef {
        target: Target {
            host_id: req.expected_host_id,
            thread_id: req.session_id.clone(),
            session_id: req.session_id,
            turn_id: req.turn_id,
        },
        attempt_id: req.attempt_id,
        revision: req.revision,
    };
    let (s, d, r) = (st.clone(), device.clone(), reference.clone());
    let scope = blocking(deadline, move || {
        let scope = stop239_read_scope_detail(&s, &d, &r.target.session_id).map_err(|e| {
            if resume && e.transient() {
                Refusal::Unavailable
            } else {
                Refusal::TargetMismatch
            }
        })?;
        if scope.host != r.target.host_id || scope.key.thread_id != r.target.thread_id {
            return Err(Refusal::TargetMismatch);
        }
        if !windows_ordinary_stop_assembled() || !s.codex_control.capable {
            return Err(if resume {
                Refusal::NotEligible
            } else {
                Refusal::TargetMismatch
            });
        }
        Ok(scope)
    })
    .await;
    let scope = match scope {
        Ok(s) => s,
        // Scope lookup is read-only, and no resume worker has been started.
        // Proven identity/access mismatches never expose a scoped receipt;
        // transient observation failures may if the exact durable readback is
        // now possible, within the original deadline and current device auth.
        Err(e) if resume && e != Refusal::TargetMismatch => {
            return resume_not_applied(&st, &device, &reference, deadline, refusal_code(e)).await;
        }
        Err(e) => return refused(e),
    };
    let Some(stamp) = scope.runtime_generation else {
        if resume {
            return resume_not_applied(&st, &device, &reference, deadline, "stop_writes_disabled")
                .await;
        }
        return failed("stop_writes_disabled");
    };
    let store = st.codex_control.router.store().clone();
    if !resume {
        return match ledger::reconcile(store, device.clone(), reference, deadline, true).await {
            Ok(a) => view(&st, &device, a).await,
            Err(e) => refused(e),
        };
    }
    // A read-back of a previously committed resume is allowed; it grants no
    // permission and can neither clear a subsequent hold nor notify again.
    let (ss, t) = (store.clone(), reference.target.clone());
    match blocking(deadline, move || ss.read_windows_stop(&t)).await {
        Ok(Some(a))
            if a.reference().attempt_id == reference.attempt_id
                && a.phase() == Phase::Resumed
                && reference.revision.checked_add(1) == Some(a.reference().revision) =>
        {
            return view(&st, &device, a).await
        }
        Ok(Some(a))
            if a.reference() == &reference
                && matches!(a.phase(), Phase::Interrupted | Phase::TerminalVerified)
                && a.dispatch_done() => {}
        // Also no resume worker yet. A transient read can be rechecked; a
        // missing/wrong/replaced attempt will fail the exact second read.
        _ => {
            return resume_not_applied(
                &st,
                &device,
                &reference,
                deadline,
                "stop_resume_not_verified",
            )
            .await
        }
    }
    let key = scope.key;
    let adapter = st.codex_control.adapter.clone();
    let clear = tokio::time::timeout_at(
        deadline.into(),
        adapter.capture_stop_resume_clear_expectation(
            &key,
            &reference.target.turn_id,
            adapter.capture_write_generation(),
            adapter.static_gate_version(),
        ),
    )
    .await;
    let Ok(Some(clear)) = clear else {
        return resume_not_applied(&st, &device, &reference, deadline, "stop_target_unverified")
            .await;
    };
    let (hub, notify_key) = (st.codex_control.clone(), key.clone());
    match ledger::resume(
        store,
        device.clone(),
        reference.clone(),
        deadline,
        move |commit| {
            ordinary::with_stop239_runtime(stamp, || {
                adapter
                    .with_stop_resume_commit_gate(&key, clear, commit)
                    .map_err(|_| Refusal::Stale)?
            })
            .ok_or(Refusal::Stale)?
        },
        move || hub.notify_settled(&notify_key),
    )
    .await
    {
        Ok(a) => view(&st, &device, a).await,
        Err(ledger::ResumeFailure::NotApplied(e)) => {
            resume_not_applied(&st, &device, &reference, deadline, refusal_code(e)).await
        }
        Err(ledger::ResumeFailure::Unknown(e)) => refused(e),
    }
}
