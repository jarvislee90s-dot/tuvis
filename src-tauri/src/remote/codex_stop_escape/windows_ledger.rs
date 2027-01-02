//! Windows ordinary Stop ledger: one-use formal reader evidence, an exclusive
//! dispatch capability, and explicit reconciliation/resume on the original
//! scope. Never recreates an attempt's dispatch capability from persisted data.
use super::{StopEscapeChannel, VERIFY_POLL_INTERVAL_MS, VERIFY_TIMEOUT_MS};
use crate::{
    database::dao::codex_windows_stop_attempt::{
        Attempt, AttemptRef, Begin, Commit, DispatchObservation, Dispatcher, EvidenceRoute, Frozen,
        Phase, Refusal, StopReadPurpose, Target, WorkerClaim,
    },
    remote::{
        codex_native_queue_identity::startup_scope_for_approved_paths,
        codex_native_queue_reader::{
            process::StartupScope,
            protocol::{Expected, ReaderSuccess, Roots, RootsArgs},
            reader_client::{
                FreshStopPreProof, ProcessReaderClient, ReaderCall, ReaderCancelFlag,
                ReaderOperation,
            },
        },
        ordinary_dev_native_send,
    },
    services::codex_control::queue::ActionStore,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Refusal>;

pub(crate) use super::windows_attempt_dto::StopAttemptDto;

impl From<&Attempt> for StopAttemptDto {
    fn from(a: &Attempt) -> Self {
        let reference = a.reference();
        let terminal = matches!(a.phase(), Phase::Interrupted | Phase::TerminalVerified);
        Self {
            host_id: reference.target.host_id.clone(),
            session_id: reference.target.session_id.clone(),
            turn_id: reference.target.turn_id.clone(),
            attempt_id: reference.attempt_id.clone(),
            revision: reference.revision,
            channel: match &a.frozen().route {
                EvidenceRoute::Ipc { .. } => StopEscapeChannel::DesktopIpc,
                EvidenceRoute::NarrowUiStop { .. } => StopEscapeChannel::NarrowUiStop,
            },
            phase: match a.phase() {
                Phase::Claimed => "claimed",
                Phase::Accepted => "accepted",
                Phase::Uncertain => "uncertain",
                Phase::Interrupted => "interrupted",
                Phase::TerminalVerified => "terminal_verified",
                Phase::Resumed => "resumed",
            },
            dispatch_done: a.dispatch_done(),
            reason_code: a.reason_code().to_owned(),
            can_reconcile: a.phase() != Phase::Resumed && (!terminal || !a.dispatch_done()),
            can_resume: terminal && a.dispatch_done(),
        }
    }
}

fn startup_for(thread: &str) -> Result<(Roots, StartupScope)> {
    // Source of roots is the currently admitted ordinary runtime, not HTTP,
    // the attempt row or any process-global reader scope.
    let runtime = ordinary_dev_native_send::runtime().ok_or(Refusal::Unavailable)?;
    let roots = Roots {
        data_root: runtime
            .reader_data_root
            .to_str()
            .ok_or(Refusal::InvalidEvidence)?
            .into(),
        codex_home: runtime
            .codex_home
            .to_str()
            .ok_or(Refusal::InvalidEvidence)?
            .into(),
    };
    let startup =
        startup_scope_for_approved_paths(thread, &runtime.reader_data_root, &runtime.codex_home)
            .map_err(|_| Refusal::InvalidEvidence)?;
    Ok((roots, startup))
}

#[cfg(test)]
type TestPre = Arc<
    dyn Fn(
            &str,
            &str,
            Instant,
        ) -> Result<(
            Expected,
            crate::remote::codex_native_queue_reader::protocol::StopPreProof,
        )> + Send
        + Sync,
>;
#[cfg(test)]
type TestPost = Arc<
    dyn Fn(
            &str,
            &Expected,
            &crate::remote::codex_native_queue_reader::protocol::StopPreProof,
            Instant,
        ) -> Result<crate::remote::codex_native_queue_reader::protocol::StopProof>
        + Send
        + Sync,
>;
#[cfg(test)]
static TEST_READER: std::sync::Mutex<Option<(TestPre, TestPost)>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) struct TestStopReaderGuard;

#[cfg(test)]
impl Drop for TestStopReaderGuard {
    fn drop(&mut self) {
        *TEST_READER.lock().unwrap() = None;
    }
}

#[cfg(test)]
pub(crate) fn install_test_stop_reader(pre: TestPre, post: TestPost) -> TestStopReaderGuard {
    let mut slot = TEST_READER.lock().unwrap();
    assert!(slot.is_none(), "stop reader fixture already installed");
    *slot = Some((pre, post));
    TestStopReaderGuard
}

fn fresh_post(
    req: crate::database::dao::codex_windows_stop_attempt::StopReadRequest,
    deadline: Instant,
) -> Result<crate::remote::codex_native_queue_reader::reader_client::FreshStopProof> {
    if Instant::now() >= deadline {
        return Err(Refusal::NotEligible);
    }
    let (thread, expected, _pre) = req.reader_inputs();
    #[cfg(test)]
    {
        let hook = TEST_READER.lock().unwrap().as_ref().map(|(_, f)| f.clone());
        if let Some(hook) = hook {
            let started = Instant::now();
            let proof = hook(thread, expected, _pre, deadline)?;
            return Ok(crate::remote::codex_native_queue_reader::reader_client::FreshStopProof::test_sample_before(proof,started,deadline,req));
        }
    }
    let (roots, startup) = startup_for(thread)?;
    if roots != expected.roots {
        return Err(Refusal::InvalidEvidence);
    }
    let client = ProcessReaderClient::for_current_process().map_err(|_| Refusal::Unavailable)?;
    client
        .read_fresh_stop_proof(req, startup, &ReaderCancelFlag::new(), deadline)
        .map_err(|_| Refusal::InvalidEvidence)
}

pub(crate) async fn capture_active_stop_pre(
    thread: &str,
    turn: &str,
    deadline: Instant,
) -> Result<(Expected, FreshStopPreProof)> {
    let thread = thread.to_owned();
    let turn = turn.to_owned();
    tokio::task::spawn_blocking(move || {
        if Instant::now() >= deadline {
            return Err(Refusal::NotEligible);
        }
        #[cfg(test)]
        {
            let hook = TEST_READER.lock().unwrap().as_ref().map(|(f, _)| f.clone());
            if let Some(hook) = hook {
                let started = Instant::now();
                let (expected, proof) = hook(&thread, &turn, deadline)?;
                let proof = FreshStopPreProof::test_sample_before(proof, started, deadline);
                if !proof.proof().eligible(&expected, &turn) || Instant::now() >= proof.expires_at()
                {
                    return Err(Refusal::InvalidEvidence);
                }
                return Ok((expected, proof));
            }
        }
        let (roots, startup) = startup_for(&thread)?;
        let client =
            ProcessReaderClient::for_current_process().map_err(|_| Refusal::Unavailable)?;
        let cancel = ReaderCancelFlag::new();
        let call = ReaderCall::new(
            &thread,
            ReaderOperation::ResolveApprovedA(RootsArgs {
                roots: roots.clone(),
            }),
        )
        .with_startup(startup.clone());
        let outcome = client
            .run_once_before(&call, &cancel, deadline)
            .map_err(|_| Refusal::InvalidEvidence)?;
        let ReaderSuccess::ResolveApprovedA(expected) = outcome.result else {
            return Err(Refusal::InvalidEvidence);
        };
        if expected.roots != roots
            || expected.validate(&thread).is_err()
            || expected.session_meta.id != thread
        {
            return Err(Refusal::TargetMismatch);
        }
        // CaptureStopProof itself re-verifies the bound files, source, original
        // thread and exclusive live turn, so do not spend a separate reader
        // budget on VerifyBoundA here.
        let proof_call = ReaderCall::new(
            &thread,
            ReaderOperation::CaptureStopProofA {
                expected: expected.clone(),
                target_turn_id: turn.clone(),
            },
        )
        .with_startup(startup);
        let proof = client
            .capture_fresh_stop_proof(&proof_call, &cancel, deadline)
            .map_err(|_| Refusal::InvalidEvidence)?;
        if !proof.proof().eligible(&expected, &turn) {
            return Err(Refusal::InvalidEvidence);
        }
        Ok((expected, proof))
    })
    .await
    .map_err(|_| Refusal::Unavailable)?
}

/// Re-read the original proof just before the physical dispatch boundary.
/// An ordinary active turn can append generated output between claim and write;
/// equality with a newly captured watermark would spuriously reject legitimate
/// Stop requests. The original prefix and SQL anchor must instead still verify.
pub(crate) async fn verify_active_stop_pre(
    thread: &str,
    expected: &Expected,
    pre: &crate::remote::codex_native_queue_reader::protocol::StopPreProof,
    deadline: Instant,
) -> Result<Instant> {
    let thread = thread.to_owned();
    let expected = expected.clone();
    let pre = pre.clone();
    tokio::task::spawn_blocking(move || {
        let op = ReaderOperation::ReadStopProofA {
            expected: expected.clone(),
            pre: pre.clone(),
        };
        let deadline = deadline.min(Instant::now() + op.budget());
        if Instant::now() >= deadline || expected.session_meta.id != thread {
            return Err(Refusal::NotEligible);
        }
        #[cfg(test)]
        {
            let hook = TEST_READER.lock().unwrap().as_ref().map(|(_, f)| f.clone());
            if let Some(hook) = hook {
                let proof = hook(&thread, &expected, &pre, deadline)?;
                return admit_active_post(&expected, &pre, &proof, deadline);
            }
        }
        let (roots, startup) = startup_for(&thread)?;
        if roots != expected.roots {
            return Err(Refusal::InvalidEvidence);
        }
        let reader =
            ProcessReaderClient::for_current_process().map_err(|_| Refusal::Unavailable)?;
        let call = ReaderCall::new(&thread, op).with_startup(startup);
        let outcome = reader
            .run_once_before(&call, &ReaderCancelFlag::new(), deadline)
            .map_err(|_| Refusal::InvalidEvidence)?;
        let ReaderSuccess::ReadStopProofA(proof) = outcome.result else {
            return Err(Refusal::InvalidEvidence);
        };
        admit_active_post(&expected, &pre, &proof, deadline)
    })
    .await
    .map_err(|_| Refusal::Unavailable)?
}

fn admit_active_post(
    expected: &Expected,
    pre: &crate::remote::codex_native_queue_reader::protocol::StopPreProof,
    proof: &crate::remote::codex_native_queue_reader::protocol::StopProof,
    deadline: Instant,
) -> Result<Instant> {
    if proof.validated_active(expected, pre) && Instant::now() < deadline {
        Ok(deadline)
    } else {
        Err(Refusal::InvalidEvidence)
    }
}

/// A caller must supply the route's final in-memory commit gate. The gate runs
/// UNDER the ActionStore stop -> permit -> DeviceStore -> SQLite ordering, never
/// reads another store, and holds current route evidence through the commit.
#[allow(clippy::too_many_arguments)]
pub(crate) fn claim(
    store: &ActionStore,
    device_id: &str,
    target: Target,
    route: EvidenceRoute,
    expected: Expected,
    pre: FreshStopPreProof,
    permit_generation: u64,
    gate: impl FnOnce(Commit<'_>) -> Result<()>,
) -> Result<Begin> {
    let dispatcher = Dispatcher::for_current(permit_generation).ok_or(Refusal::InvalidEvidence)?;
    let frozen = Frozen {
        target,
        route,
        expected,
        pre: pre.proof().clone(),
        dispatcher,
    };
    store.begin_windows_stop_authenticated(device_id, &frozen, pre, gate)
}

/// Refresh ONLY the same persisted attempt. A deleted/replaced attempt never
/// permits a stale worker's CAS to touch a replacement.
fn current(store: &ActionStore, reference: &AttemptRef) -> Result<Attempt> {
    store
        .read_windows_stop(&reference.target)?
        .filter(|a| a.reference().attempt_id == reference.attempt_id)
        .ok_or(Refusal::Stale)
}

/// Internal worker observation after dispatch returns (including timeout):
/// only the actual boundary can prove no write or no possible late write.
/// Do not infer either from a transport/HTTP outcome.
pub(crate) fn finish_dispatch(
    store: &ActionStore,
    reference: &AttemptRef,
    worker: &WorkerClaim,
    accepted: bool,
) -> Result<Option<Attempt>> {
    for _ in 0..4 {
        let attempt = current(store, reference)?;
        let k = attempt.reference();
        if attempt.dispatch_done() || attempt.phase() == Phase::Resumed {
            return Ok(Some(attempt));
        }
        // An affirmative transport result without a matching writer-boundary
        // receipt is contradictory evidence, not a reason to allow another
        // Stop. Keep the hold even if a broken provider reports "accepted"
        // before entering its boundary.
        let cancellation = (!accepted && attempt.phase() != Phase::Accepted)
            .then(|| worker.cancel_before_write(k));
        if let Some(Ok(cancelled)) = cancellation {
            match store.release_windows_stop_not_sent(cancelled) {
                Ok(()) => {
                    // Terminal won the race: retain its hold and report the
                    // terminal row instead of "not sent".
                    return Ok(store
                        .read_windows_stop(&k.target)?
                        .filter(|a| a.reference().attempt_id == k.attempt_id));
                }
                Err(Refusal::Stale) => continue,
                Err(e) => return Err(e),
            }
        }
        if attempt.phase() == Phase::Claimed {
            let observation = if accepted {
                DispatchObservation::Accepted
            } else {
                DispatchObservation::MayHaveActed
            };
            match store.record_windows_stop_dispatch(k, worker, observation) {
                Ok(_) | Err(Refusal::Stale) => continue,
                Err(Refusal::NotEligible) if accepted => {
                    // Only the physical boundary may substantiate Accepted.
                    // If it doesn't, preserve uncertainty rather than clear.
                    match store.record_windows_stop_dispatch(
                        k,
                        worker,
                        DispatchObservation::MayHaveActed,
                    ) {
                        Ok(_) | Err(Refusal::Stale) => continue,
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        }
        if let Ok(completed) = worker.completed() {
            match store.finish_windows_stop_dispatch(k, &completed) {
                Ok(a) => return Ok(Some(a)),
                Err(Refusal::Stale) => continue,
                Err(e) => return Err(e),
            }
        }
        // Worker may still be in its actual first-write boundary.
        return Ok(Some(attempt));
    }
    Err(Refusal::Stale)
}

fn exact(store: &ActionStore, reference: &AttemptRef) -> Result<Attempt> {
    let a = current(store, reference)?;
    if a.reference() != reference {
        Err(Refusal::Stale)
    } else {
        Ok(a)
    }
}

fn read_terminal(
    store: &ActionStore,
    device_id: &str,
    attempt: &Attempt,
    deadline: Instant,
) -> Result<Attempt> {
    let req = attempt.stop_read_request(StopReadPurpose::ObserveTerminal)?;
    let proof = fresh_post(req, deadline)?;
    store.record_windows_stop_terminal_authenticated(device_id, attempt.reference(), proof)
}

/// The clock is passed in so proof-read timings can be exercised without real
/// sleeps. This child window is computed once; a poll may never extend it.
struct VerificationWindow {
    end: Instant,
}
impl VerificationWindow {
    fn within(front: Instant, now: Instant) -> Self {
        Self {
            end: front.min(now + Duration::from_millis(VERIFY_TIMEOUT_MS)),
        }
    }
    fn next_wake(&self, now: Instant) -> Instant {
        self.end
            .min(now + Duration::from_millis(VERIFY_POLL_INTERVAL_MS))
    }
}
#[cfg(test)]
#[test]
fn stop239_verification_polls_share_one_clock_window() {
    use crate::services::codex_desktop_ipc::budget::FRONT_BUDGET_MS;
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let front = at(FRONT_BUDGET_MS);
    assert_eq!(front, at(30_000));
    let v = VerificationWindow::within(front, start);
    assert_eq!(v.end, at(7_000));
    assert_eq!(v.next_wake(at(0)), at(250));
    assert_eq!(v.next_wake(at(3_500)), at(3_750));
    assert_eq!(v.next_wake(at(6_925)), at(7_000));
    // Slow front work has already spent 29.9s: one shortened final poll,
    // never a new 7s nor even a fresh 250ms.
    let late = VerificationWindow::within(front, at(29_900));
    assert_eq!(late.next_wake(at(29_950)), front);
    assert_eq!(VerificationWindow::within(at(0), at(5)).end, at(0));
}
pub(crate) async fn reconcile(
    store: Arc<ActionStore>,
    device_id: String,
    reference: AttemptRef,
    deadline: Instant,
    poll: bool,
) -> Result<Attempt> {
    let window = VerificationWindow::within(deadline, Instant::now());
    let deadline = window.end;
    let mut reference = reference;
    loop {
        let s = store.clone();
        let d = device_id.clone();
        let k = reference.clone();
        let attempt = tokio::task::spawn_blocking(move || {
            let mut a = exact(&s, &k)?;
            if Instant::now() >= deadline {
                return Ok(a);
            }
            if let Some(exited) = a.prove_dispatcher_exited() {
                a = s.finish_windows_stop_authenticated(&d, a.reference(), &exited, deadline)?;
            }
            if matches!(
                a.phase(),
                Phase::Claimed | Phase::Accepted | Phase::Uncertain
            ) {
                match read_terminal(&s, &d, &a, deadline) {
                    Ok(found) => return Ok(found),
                    Err(Refusal::InvalidEvidence | Refusal::NotEligible | Refusal::Unavailable) => {
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(a)
        })
        .await
        .map_err(|_| Refusal::Unavailable)??;
        if !poll
            || !matches!(
                attempt.phase(),
                Phase::Claimed | Phase::Accepted | Phase::Uncertain
            )
            || Instant::now() >= deadline
        {
            return Ok(attempt);
        }
        reference = attempt.reference().clone();
        tokio::time::sleep_until(tokio::time::Instant::from_std(
            window.next_wake(Instant::now()),
        ))
        .await;
    }
}

/// A joined resume worker can distinguish a failure before SQLite COMMIT
/// was even entered from an unknown failure. Cancellation/panic or an entered
/// commit can never produce proof that there was no durable mutation.
pub(crate) enum ResumeFailure {
    NotApplied(Refusal),
    Unknown(Refusal),
}

pub(crate) async fn resume(
    store: Arc<ActionStore>,
    device_id: String,
    reference: AttemptRef,
    deadline: Instant,
    final_gate: impl FnOnce(Commit<'_>) -> Result<()> + Send + 'static,
    notify: impl FnOnce() + Send + 'static,
) -> std::result::Result<Attempt, ResumeFailure> {
    tokio::task::spawn_blocking(move || {
        let attempt = current(&store, &reference).map_err(ResumeFailure::NotApplied)?;
        if attempt.phase() == Phase::Resumed
            && reference.revision.checked_add(1) == Some(attempt.reference().revision)
        {
            return Ok(attempt);
        }
        if attempt.reference() != &reference || Instant::now() >= deadline {
            return Err(ResumeFailure::NotApplied(Refusal::Stale));
        }
        let req = attempt
            .stop_read_request(StopReadPurpose::Resume)
            .map_err(ResumeFailure::NotApplied)?;
        let proof = fresh_post(req, deadline).map_err(ResumeFailure::NotApplied)?;
        // Only the transaction owner that commits may notify. The DAO's
        // duplicate-resume path doesn't invoke this gate. Track whether the
        // commit closure was entered at all; after entry, even a reported
        // failure may be ambiguous. Do not treat its error as a zero mutation.
        let mut committed = false;
        // The DAO sets the flag immediately before its actual SQLite COMMIT,
        // after the auth and monotonic proof-deadline wrappers finish. An outer
        // final gate may call a wrapper that refuses without reaching COMMIT.
        let commit_entered = std::cell::Cell::new(false);
        let result = store.resume_windows_stop_authenticated(
            &device_id,
            &reference,
            proof,
            &commit_entered,
            |commit| {
                final_gate(commit)?;
                committed = true;
                Ok(())
            },
        );
        let result = match result {
            Ok(result) => result,
            // The joined transaction owner has returned; if COMMIT was never
            // entered, any uncommitted SQL changes were dropped/rolled back.
            Err(reason) if !commit_entered.get() => return Err(ResumeFailure::NotApplied(reason)),
            Err(reason) => return Err(ResumeFailure::Unknown(reason)),
        };
        if committed {
            // Even if HTTP dropped, the detached blocking task completes its
            // post-commit notification. FIFO reevaluates other holds normally.
            notify();
        }
        Ok(result)
    })
    .await
    .map_err(|_| ResumeFailure::Unknown(Refusal::Unavailable))?
}
