// Real authenticated Router + file-backed SQLite + existing in-memory IPC peer.
// Only the formal reader response is supplied by a test seam (T3 exercises the
// isolated reader/parser with real synthetic history); never use a live Desktop.
use super::*;
use crate::database::dao::codex_windows_stop_attempt::Refusal;
use crate::remote::codex_ipc::HubEvent;
use crate::remote::codex_native_queue_reader::protocol::{
    BusyBasis, BusyState, Expected, FileId, LocatedObject, MaybeAbsentObject, Nullable, Roots,
    SessionMetaExpectation, StopPending, StopPreProof, StopProof, StopTerminal, StopTurnAnchor,
    Watermark,
};
use crate::remote::codex_stop_escape::windows_ledger::{
    install_test_stop_reader, TestStopReaderGuard,
};
use crate::remote::ordinary_dev_native_send as ordinary;
use crate::services::codex_desktop_ipc::capability::{
    CodexOperation, ObservedOperationsSource, ObservedTarget,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

const HOST: &str = "a123456789abcdef0123456789abcdef";
const DEV2: &str = "dev-stop239-b";
const TURN_ID: &str = "t1";
const GET: &str = "/m/api/v1/codex/stop-escape";
const STOP: &str = "/m/api/v1/codex/turn/interrupt";
const RECONCILE: &str = "/m/api/v1/codex/stop-attempt/reconcile";
const RESUME: &str = "/m/api/v1/codex/stop-attempt/resume";

fn expected_pre(thread: &str, turn: &str) -> (Expected, StopPreProof) {
    let expected = Expected {
        roots: Roots {
            data_root: r"C:\stop-fixture".into(),
            codex_home: r"C:\stop-fixture\.codex".into(),
        },
        root_id: FileId {
            volume: 1,
            index: 1,
        },
        state: LocatedObject {
            path: r"C:\stop-fixture\.codex\state_5.sqlite".into(),
            file_id: FileId {
                volume: 1,
                index: 2,
            },
        },
        history: MaybeAbsentObject {
            path: r"C:\stop-fixture\.codex\history.jsonl".into(),
            file_id: Nullable(None),
        },
        rollout: LocatedObject {
            path: r"C:\stop-fixture\.codex\rollout.jsonl".into(),
            file_id: FileId {
                volume: 1,
                index: 3,
            },
        },
        source: "vscode".into(),
        originator: "Codex Desktop".into(),
        session_meta: SessionMetaExpectation {
            id: thread.into(),
            source: Nullable(Some("vscode".into())),
        },
    };
    let proof = StopPreProof {
        watermark: Watermark {
            file_id: expected.rollout.file_id,
            file_created: 123,
            session_meta_id: thread.into(),
            file_len: 210,
            record_count: 3,
            prefix_sha256: "a".repeat(64),
        },
        anchor: StopTurnAnchor {
            turn_id: turn.into(),
            start_ordinal: 2,
            start_end: 132,
            sql_basis: BusyBasis::History,
            sql_ordinal: 1,
            pending: StopPending::Clear,
        },
        scope_sha256: StopPreProof::scope_digest(&expected).unwrap(),
    };
    (expected, proof)
}

fn post_proof(state: u8, expected: &Expected, pre: &StopPreProof) -> StopProof {
    let mut proof = StopProof {
        target_turn_id: pre.anchor.turn_id.clone(),
        terminal: StopTerminal::None,
        terminal_end: Nullable(None),
        current_turn_id: pre.anchor.turn_id.clone(),
        current_sql_basis: pre.anchor.sql_basis,
        current_sql_ordinal: pre.anchor.sql_ordinal,
        busy_state: BusyState::Busy,
        pending: StopPending::Clear,
        complete: true,
        same_scope: true,
        prefix_verified: true,
        sample_len: 300,
        pre_binding_sha256: pre.binding_digest(expected).unwrap(),
    };
    if state > 0 {
        proof.terminal = if state == 1 {
            StopTerminal::OtherTerminal
        } else {
            StopTerminal::Interrupted
        };
        proof.terminal_end = Nullable(Some(290));
        proof.busy_state = BusyState::Idle;
        if state == 3 {
            proof.current_turn_id = "another-turn".into();
            proof.current_sql_ordinal += 1;
        }
    }
    proof
}

struct Observed;
impl ObservedOperationsSource for Observed {
    fn observed(
        &self,
        _: Option<&ObservedTarget>,
    ) -> std::collections::BTreeMap<CodexOperation, bool> {
        Default::default()
    }
    fn peek_fresh(&self, _: &ObservedTarget, op: CodexOperation) -> Option<bool> {
        (op == CodexOperation::Interrupt).then_some(true)
    }
}

struct RecoveryGuard(ordinary::RecoveryState);
impl RecoveryGuard {
    fn open() -> Self {
        let old = ordinary::recovery_state();
        ordinary::mark_recovered_ready();
        Self(old)
    }
}
impl Drop for RecoveryGuard {
    fn drop(&mut self) {
        match self.0 {
            ordinary::RecoveryState::Ready => ordinary::mark_recovered_ready(),
            ordinary::RecoveryState::Unrecovered => ordinary::mark_recovering(),
            ordinary::RecoveryState::Failed => ordinary::mark_recovery_failed(),
        }
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    app: axum::Router,
    conn: Arc<StdMutex<Connection>>,
    state: Arc<RemoteState>,
    peer: TestPeer,
    scan_mode: Arc<AtomicU8>,
}
fn key() -> ThreadKey {
    ThreadKey {
        host_id: "local".into(),
        thread_id: THREAD.into(),
    }
}
fn sessions() -> SessionsResponse {
    let session: Session = serde_json::from_value(json!({
        "id":THREAD, "agentType":"codex", "form":"app","status":"processing",
        "projectName":"fixture","projectPath":"C:\\stop-fixture",
        "lastActivityAt":"","lastMessageSubagentReport":false,"flapFromSubagentActivity":false,
        "pid":42,"cpuUsage":0.0,"activeSubagentCount":0,"jumpSupported":false,"unread":false
    }))
    .unwrap();
    SessionsResponse {
        sessions: vec![session],
        total_count: 1,
        waiting_count: 0,
    }
}
async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let c = Connection::open(dir.path().join("http.sqlite")).unwrap();
    crate::database::connection::configure_managed_connection(&c).unwrap();
    schema::init(&c).unwrap();
    migration::migrate(&c).unwrap();
    c.execute(
        "INSERT INTO settings(key,value) VALUES('remote.host_id',?)",
        [HOST],
    )
    .unwrap();
    for id in [DEVICE_ID, DEV2] {
        persist_device(
            &c,
            &NewDevice {
                id: id.into(),
                name: id.into(),
                ua: format!("fixture-{id}"),
                origin_ip: "127.0.0.1".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
                via: "lan".into(),
            },
        )
        .unwrap();
    }
    let conn = Arc::new(StdMutex::new(c));
    let store = DeviceStore::Owned(conn.clone());
    let (io, mut peer) = TestPeer::new();
    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(TestConnector::with_ios(vec![io])),
        profile_for("windows", TEST_BUILD).unwrap(),
    ));
    // Simulated fresh per-build interrupt contract; the Windows profile itself is
    // not changed, and no production UIA/Windows contract is enabled by this test.
    let hub = Arc::new(CodexControlHub::with_adapter(
        store.clone(),
        adapter.clone(),
        true,
    ));
    let fixture_key = key();
    let (ready, ()) = tokio::join!(
        adapter.ensure_thread(&fixture_key),
        drive_snapshot_with_turn(&mut peer, vec![], "active", "inProgress")
    );
    assert!(ready.is_ok(), "fake peer loaded active thread");
    adapter.set_auto_adapt_gate(Some(Arc::new(|| true)));
    adapter.set_probe_key_override(Some("stop239-http-fixture".into()));
    adapter.set_package_sha_override(Some("b".repeat(64)));
    adapter.set_observed_operations_source(Some(Arc::new(Observed)));
    let opencode = Arc::new(crate::services::opencode_native::NativeHub::new(
        store.clone(),
    ));
    let mut st = crate::remote::server::test_remote_state_with_native_hub(opencode);
    st.store = store;
    st.codex_control = hub;
    st.session_source = Box::new(sessions);
    let scan_mode = Arc::new(AtomicU8::new(0));
    let scan_control = scan_mode.clone();
    st.fresh_session_snapshot = Box::new(move |_| {
        let mut source = sessions();
        let mode = scan_control.load(Ordering::SeqCst);
        if mode == 2 {
            source.sessions[0].form = crate::session::ProcessForm::Cli;
        }
        let mut snap = crate::adapter::scan_bus::FreshSnapshot::from(source);
        snap.degraded = mode == 1;
        snap
    });
    st.host_source = Box::new(|| json!({"host":{"name":"fixture","hostId":HOST}}));
    st.home_source = Box::new(|| None);
    let state = Arc::new(st);
    let app = router(state.clone());
    Fixture {
        _dir: dir,
        app,
        conn,
        state,
        peer,
        scan_mode,
    }
}
fn count(conn: &Arc<StdMutex<Connection>>, query: &str) -> i64 {
    conn.lock()
        .unwrap()
        .query_row(query, [], |r| r.get(0))
        .unwrap()
}
fn attempts(f: &Fixture) -> i64 {
    count(&f.conn, "SELECT count(*) FROM codex_windows_stop_attempt")
}
fn dedicated(f: &Fixture) -> i64 {
    count(
        &f.conn,
        "SELECT count(*) FROM codex_queue_pause WHERE pause_reason='windows_stop_review'",
    )
}
async fn call(
    app: &axum::Router,
    path: &str,
    device: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_with_previous(app, path, device, body, None).await
}
async fn call_with_previous(
    app: &axum::Router,
    path: &str,
    device: Option<&str>,
    body: Option<Value>,
    previous: Option<&str>,
) -> (StatusCode, Value) {
    call_with_recovery(app, path, device, body, previous, None).await
}
async fn call_with_recovery(
    app: &axum::Router,
    path: &str,
    device: Option<&str>,
    body: Option<Value>,
    previous: Option<&str>,
    recovery: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder =
        Request::builder()
            .uri(path)
            .method(if body.is_some() { "POST" } else { "GET" });
    if let Some(id) = device {
        builder = builder.header("cookie", format!("mam_device={id}"));
    }
    if let Some(previous) = previous {
        builder = builder.header("X-Tuvis-Previous-Stop-Target", previous);
    }
    if let Some(recovery) = recovery {
        builder = builder.header("X-Tuvis-Stop-Recovery", recovery.to_string());
    }
    let req = if let Some(body) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let response = crate::remote::codex_ipc::STOP239_WINDOWS_ORDINARY_FIXTURE
        .scope((), app.clone().oneshot(req))
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
async fn get(app: &axum::Router, device: &str) -> Value {
    let (status, body) = call(
        app,
        &format!("{GET}?sessionId={THREAD}"),
        Some(device),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}
fn stop(target: &Value, budget: u64) -> Value {
    json!({"sessionId":THREAD,"expectedHostId":HOST,"turnId":TURN_ID,
           "stopTargetToken":target["stopEscape"]["target"]["token"],"frontBudgetMs":budget})
}
/// Publish a real peer snapshot with an exact latest completed turn and a
/// benign older failed turn. The latter must not be mistaken for live failure.
async fn publish_idle_latest(f: &mut Fixture, latest: &str) {
    let newest = format!("turn:{latest}");
    let history = json!({"history":{"isComplete":true,
        "islands":[{"entries":[{"key":"turn:historical","value":"turn:historical"},
                               {"key":newest,"value":newest}]}],
        "entitiesByKey":{"turn:historical":{"turnId":"historical","status":"failed","items":[]},
                         (newest):{"turnId":latest,"status":"completed","items":[]}}}});
    f.peer.send(&json!({
        "type":"broadcast","method":"thread-stream-state-changed","version":11,"sourceClientId":"owner-1",
        "params":{"conversationId":THREAD,"hostId":"local","change":{"type":"snapshot","revision":8,
            "conversationState":{"turns":[],"requests":[],"threadRuntimeStatus":{"type":"idle"},"turnHistory":history}}}
    })).await;
    let adapter = &f.state.codex_control.adapter;
    tokio::time::timeout(Duration::from_secs(2), async {
        while adapter.busy_snapshot(&key())
            || adapter.latest_terminal_turn(&key()).as_deref() != Some(latest)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("peer exact latest terminal and Idle update");
}
fn reference(attempt: &Value) -> Value {
    json!({"sessionId":THREAD, "expectedHostId":HOST, "turnId":TURN_ID,
           "attemptId":attempt["attemptId"],"revision":attempt["revision"]})
}
fn assert_resume_not_applied(body: &Value, attempt: &Value) {
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"], "stop_target_unverified");
    assert_eq!(body["resumeDelivery"], "not_applied");
    for field in ["hostId", "sessionId", "turnId", "attemptId", "revision"] {
        assert_eq!(
            body[field], attempt[field],
            "scoped receipt mismatch for {field}"
        );
    }
}

fn reader(terminal: Arc<AtomicU8>, captures: Arc<AtomicUsize>) -> TestStopReaderGuard {
    install_test_stop_reader(
        Arc::new(move |thread, turn, _| {
            if thread != THREAD || turn != TURN_ID {
                return Err(Refusal::InvalidEvidence);
            }
            captures.fetch_add(1, Ordering::SeqCst);
            Ok(expected_pre(thread, turn))
        }),
        Arc::new(move |thread, expected, pre, _| {
            if thread != THREAD || pre.anchor.turn_id != TURN_ID {
                return Err(Refusal::InvalidEvidence);
            }
            Ok(post_proof(terminal.load(Ordering::SeqCst), expected, pre))
        }),
    )
}

#[tokio::test]
async fn stop239_http_verified_ipc_duplicate_devices_and_other_pause() {
    let _serial = ORDINARY_NQ_HANDLER_TEST_LOCK.lock().await;
    let _runtime = install_test_runtime_guard();
    let _recovery = RecoveryGuard::open();
    let terminal = Arc::new(AtomicU8::new(0)); // active until the simulated frame is received.
    let _reader = reader(terminal.clone(), Arc::new(AtomicUsize::new(0)));
    let mut f = fixture().await;
    let store = f.state.codex_control.router.store();
    store
        .set_queue_pause(&key(), "manual", "existing-manual", None)
        .unwrap();

    // W1: both authenticated phones see the same target, holding distinct tokens.
    let a = get(&f.app, DEVICE_ID).await;
    let b = get(&f.app, DEV2).await;
    assert_eq!(a["stopEscape"]["available"], true, "{a}");
    assert_eq!(b["stopEscape"]["target"]["channel"], "desktop_ipc");
    assert_ne!(
        a["stopEscape"]["target"]["token"],
        b["stopEscape"]["target"]["token"]
    );
    assert_eq!(attempts(&f), 0);
    assert_eq!(dedicated(&f), 0);

    // Unauthenticated POST, old client, another device's ticket and zero budget.
    let (s, _) = call(&f.app, STOP, None, Some(stop(&a, 5000))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(
        &f.app,
        STOP,
        Some(DEVICE_ID),
        Some(json!({"sessionId":THREAD,"turnId":TURN_ID})),
    )
    .await;
    assert!(!s.is_success());
    let (s, _) = call(&f.app, STOP, Some(DEV2), Some(stop(&a, 5000))).await;
    assert!(!s.is_success());
    let (s, _) = call(&f.app, STOP, Some(DEVICE_ID), Some(stop(&a, 0))).await;
    assert!(!s.is_success());
    assert_eq!(attempts(&f), 0);
    assert!(
        f.peer.recv_optional(20).await.is_none(),
        "old/wrong/expired request must not write"
    );

    // W5: two devices confirm concurrently; the real writer emits exactly one interrupt.
    // Overlap both authenticated requests while the first peer call is
    // genuinely in flight. This avoids a flaky fixture where simultaneous
    // read locks may fail closed before either claim (also a safe outcome).
    let requests = call(&f.app, STOP, Some(DEVICE_ID), Some(stop(&a, 5000)));
    let observe = async {
        let frame = f.peer.recv().await;
        assert_eq!(frame["method"], "thread-follower-interrupt-turn");
        assert_eq!(frame["params"]["expectedTurnId"], TURN_ID);
        assert_eq!(frame["params"]["conversationId"], THREAD);
        let duplicate = call(&f.app, STOP, Some(DEV2), Some(stop(&b, 1000))).await;
        assert!(duplicate.0.is_success() || duplicate.0 == StatusCode::CONFLICT);
        terminal.store(1, Ordering::SeqCst); // natural terminal; do not infer interruption from receipt
        f.peer
            .send(&json!({"type":"response","requestId":frame["requestId"],
            "resultType":"success","method":"thread-follower-interrupt-turn",
            "handledByClientId":"owner-1","result":{"ok":true,"interruptedTurnId":TURN_ID}}))
            .await;
    };
    let ((_response, _body), ()) = tokio::join!(requests, observe);
    assert_eq!(attempts(&f), 1);
    assert_eq!(dedicated(&f), 1);
    assert!(
        f.peer.recv_optional(30).await.is_none(),
        "no second native interrupt"
    );

    // The separate stop attempt is visible even if the earlier manual hold owns
    // queuePause, and natural completion still isn't proof of interruption.
    let after = get(&f.app, DEVICE_ID).await;
    let attempt = &after["stopAttempt"];
    assert_eq!(after["stopEscape"]["available"], false, "{after}");
    assert_eq!(attempt["phase"], "terminal_verified", "{after}");
    assert_eq!(attempt["canResume"], true);
    assert_eq!(after["queuePaused"], true);
    assert!(after["stopEscape"].get("target").is_none());
    let changes = count(&f.conn, "SELECT total_changes()");
    let _ = get(&f.app, DEVICE_ID).await;
    let _ = get(&f.app, DEV2).await;
    assert_eq!(
        count(&f.conn, "SELECT total_changes()"),
        changes,
        "GET must not write"
    );
    let replay = call(&f.app, STOP, Some(DEVICE_ID), Some(stop(&a, 5000))).await;
    assert!(replay.0.is_success() || replay.0 == StatusCode::CONFLICT);
    assert_eq!(attempts(&f), 1);
    assert!(f.peer.recv_optional(20).await.is_none());

    // A missing/unknown field isn't accepted; stale revision isn't allowed to
    // remove the hold. A new turn in formal data also forbids resume.
    let mut wrong = reference(attempt);
    wrong["revision"] = json!(0);
    let (status, stale) = call(&f.app, RESUME, Some(DEVICE_ID), Some(wrong)).await;
    assert!(!status.is_success());
    assert!(stale["resumeDelivery"].is_null());
    let mut extra = reference(attempt);
    extra["extra"] = json!("unexpected");
    assert!(!call(&f.app, RECONCILE, Some(DEVICE_ID), Some(extra))
        .await
        .0
        .is_success());
    // Every pre-worker transient refusal must explicitly identify this
    // still-held exact original revision, not permanently strand the phone.
    for mode in [1, 2] {
        f.scan_mode.store(mode, Ordering::SeqCst);
        let (status, refusal) =
            call(&f.app, RESUME, Some(DEVICE_ID), Some(reference(attempt))).await;
        assert_eq!(status, StatusCode::CONFLICT);
        if mode == 1 {
            assert_resume_not_applied(&refusal, attempt); // degraded scan
        } else {
            assert!(
                refusal["resumeDelivery"].is_null(),
                "known fresh CLI identity mismatch must not be a scoped receipt"
            );
        }
    }
    f.scan_mode.store(0, Ordering::SeqCst);
    ordinary::mark_recovering();
    assert!(ordinary::stop239_runtime_stamp().is_none());
    let (status, refusal) = call(&f.app, RESUME, Some(DEVICE_ID), Some(reference(attempt))).await;
    ordinary::mark_recovered_ready();
    assert_eq!(status, StatusCode::CONFLICT);
    assert_resume_not_applied(&refusal, attempt);
    assert_eq!(
        count(&f.conn, "SELECT revision FROM codex_windows_stop_attempt"),
        attempt["revision"].as_i64().unwrap()
    );
    assert_eq!(dedicated(&f), 1);
    // Formal terminal+done is persisted, but live mirror has not yet
    // observed Idle. This attempt never enters the resume transaction. The
    // caller must be able to tell it from transport/late commit uncertainty.
    let mut settled = f.state.codex_control.events.subscribe();
    let (status, refused) = call(&f.app, RESUME, Some(DEVICE_ID), Some(reference(attempt))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_resume_not_applied(&refused, attempt);
    assert_eq!(
        count(&f.conn, "SELECT revision FROM codex_windows_stop_attempt"),
        attempt["revision"].as_i64().unwrap()
    );
    assert_eq!(dedicated(&f), 1);
    assert!(matches!(
        settled.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    // Mismatched or unapproved callers receive no receipt tied to this row.
    let mut wrong = reference(attempt);
    wrong["expectedHostId"] = json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    let (_, wrong_host) = call(&f.app, RESUME, Some(DEVICE_ID), Some(wrong)).await;
    assert!(wrong_host["resumeDelivery"].is_null());
    let (_, unapproved) = call(&f.app, RESUME, None, Some(reference(attempt))).await;
    assert!(unapproved["resumeDelivery"].is_null());
    // Resume transaction needs fresh formal idle AND the current live mirror.
    // Native peer reports exact original t1 ended with no pending questions.
    publish_idle_latest(&mut f, TURN_ID).await;
    let adapter = &f.state.codex_control.adapter;
    // Product regression: stopping/reconciling is independent of text Send.
    // This synthetic adapter retains a current owner and clear idle projection,
    // but no Text Send permission. The dedicated resume must still work and
    // must not bypass the pre-existing manual pause.
    adapter.disable_text_send_for_stop239_test().await;
    assert!(
        adapter.send_gate_static().is_err(),
        "Text Send is unavailable"
    );
    terminal.store(3, Ordering::SeqCst); // formal source now sees a different turn
    let (status, refused) = call(&f.app, RESUME, Some(DEVICE_ID), Some(reference(attempt))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_resume_not_applied(&refused, attempt);
    assert_eq!(dedicated(&f), 1);
    terminal.store(1, Ordering::SeqCst);
    // The formal proof expires by its independent 3500ms monotonic bound
    // inside the commit gate while the outer 7s HTTP budget still has time.
    // The wrapper enters, but actual SQLite COMMIT must never be reached.
    adapter.set_stop239_resume_commit_gate_hook_for_test(Some(Arc::new(|| {
        std::thread::sleep(Duration::from_millis(3600));
    })));
    let (status, refused) = call(&f.app, RESUME, Some(DEVICE_ID), Some(reference(attempt))).await;
    adapter.set_stop239_resume_commit_gate_hook_for_test(None);
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_resume_not_applied(&refused, attempt);
    assert_eq!(dedicated(&f), 1);
    assert_eq!(
        count(&f.conn, "SELECT revision FROM codex_windows_stop_attempt"),
        attempt["revision"].as_i64().unwrap()
    );
    // User explicitly tries the exact same revision after fresh evidence.
    let mut settled = f.state.codex_control.events.subscribe();
    let (s, body) = call(&f.app, RESUME, Some(DEVICE_ID), Some(reference(attempt))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["stopAttempt"]["phase"], "resumed");
    let path = format!("{GET}?sessionId={THREAD}");
    let (_, recovered) = call_with_recovery(
        &f.app,
        &path,
        Some(DEVICE_ID),
        None,
        None,
        Some(json!({"hostId":HOST,"turnId":TURN_ID,"attemptId":attempt["attemptId"]})),
    )
    .await;
    assert_eq!(recovered["stopAttempt"], body["stopAttempt"]);
    assert!(recovered["stopEscape"]["target"].is_null());

    assert_eq!(dedicated(&f), 0);
    assert_eq!(
        count(
            &f.conn,
            "SELECT count(*) FROM codex_queue_pause WHERE pause_token='existing-manual'"
        ),
        1
    );
    assert_eq!(body["queuePaused"], true, "unrelated hold survives");
    assert_eq!(attempts(&f), 1, "same-turn tombstone retained");
    assert!(matches!(settled.try_recv(), Ok(HubEvent::ThreadSettled(k)) if k == key()));
    assert!(matches!(
        settled.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
}
#[tokio::test]
async fn stop239_http_timeout_retains_original_attempt_until_explicit_reconcile() {
    let _serial = ORDINARY_NQ_HANDLER_TEST_LOCK.lock().await;
    let _runtime = install_test_runtime_guard();
    let _recovery = RecoveryGuard::open();
    let terminal = Arc::new(AtomicU8::new(0));
    let captures = Arc::new(AtomicUsize::new(0));
    let _reader = reader(terminal.clone(), captures.clone());
    let mut f = fixture().await;
    let view = get(&f.app, DEVICE_ID).await;
    let other_device_view = get(&f.app, DEV2).await;
    assert_eq!(view["stopEscape"]["available"], true, "{view}");

    // One frame is physically received, but its reply is lost. Foreground
    // request timeout is not proof that the Desk did nothing.
    let fire = call(&f.app, STOP, Some(DEVICE_ID), Some(stop(&view, 1500)));
    let lose_reply = async {
        let frame = f.peer.recv().await;
        assert_eq!(frame["method"], "thread-follower-interrupt-turn");
        assert_eq!(frame["params"]["expectedTurnId"], TURN_ID);
        // No response, simulating loss after the write boundary.
    };
    let ((status, _response), ()) = tokio::join!(fire, lose_reply);
    assert!(status.is_success() || status == StatusCode::CONFLICT);
    assert_eq!(attempts(&f), 1);
    assert_eq!(dedicated(&f), 1);

    // The old frozen token from the second device cannot initiate a stop, even
    // after the original HTTP future is gone. Read-only GETs preserve the hold.
    let _retry = call(
        &f.app,
        STOP,
        Some(DEV2),
        Some(stop(&other_device_view, 2000)),
    )
    .await;
    assert!(f.peer.recv_optional(30).await.is_none());
    let after = get(&f.app, DEV2).await;
    assert_eq!(after["stopEscape"]["available"], false, "{after}");
    assert_eq!(after["stopAttempt"]["canResume"], false);
    assert!(after["stopEscape"].get("target").is_none());
    let attempt = &after["stopAttempt"];
    assert!(
        matches!(attempt["phase"].as_str(), Some("claimed" | "uncertain")),
        "{after}"
    );
    let persisted = Connection::open(f._dir.path().join("http.sqlite")).unwrap();
    let (attempt_id, watermark, frozen_turn): (String, String, String) = persisted
        .query_row(
            "SELECT attempt_id, pre_watermark_json, turn_id FROM codex_windows_stop_attempt",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(attempt["attemptId"], attempt_id);
    assert_eq!(frozen_turn, TURN_ID);

    // Read-only page refresh sees possible completion but does not reconcile,
    // dispatch, drop/recreate a baseline, or clear the hold.
    terminal.store(2, Ordering::SeqCst);
    let refreshed = get(&f.app, DEVICE_ID).await;
    assert_eq!(refreshed["stopAttempt"]["canResume"], false);
    assert_eq!(dedicated(&f), 1);
    let _blocked_resume = call(
        &f.app,
        RESUME,
        Some(DEVICE_ID),
        Some(reference(&refreshed["stopAttempt"])),
    )
    .await;
    assert!(!_blocked_resume.0.is_success());

    // Dispatch-finished bookkeeping may race the initial timeout receipt.
    // Re-read the exact revision until it settles; do not blindly reuse a stale
    // revision or request a second interrupt.
    let current = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let current = get(&f.app, DEVICE_ID).await["stopAttempt"].clone();
            if current["dispatchDone"] == true {
                break current;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("physical IPC frame finished");
    let before = captures.load(Ordering::SeqCst);
    let (status, result) = call(&f.app, RECONCILE, Some(DEV2), Some(reference(&current))).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["stopAttempt"]["phase"], "interrupted");
    assert_eq!(
        captures.load(Ordering::SeqCst),
        before,
        "reconcile cannot capture a new baseline"
    );
    let still_watermark: String = persisted
        .query_row(
            "SELECT pre_watermark_json FROM codex_windows_stop_attempt",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(still_watermark, watermark);
    assert_eq!(
        dedicated(&f),
        1,
        "even a verified stop needs explicit resume"
    );
    // R3: formal evidence is still the original t1, while the independently
    // connected Desktop now has a *different* completed latest t2 and Idle.
    // This is not a safe resume: the newest turn changed despite absent pending.
    publish_idle_latest(&mut f, "t2").await;
    let mut settled = f.state.codex_control.events.subscribe();
    let before_resume = count(&f.conn, "SELECT revision FROM codex_windows_stop_attempt");
    let (status, body) = call(
        &f.app,
        RESUME,
        Some(DEV2),
        Some(reference(&result["stopAttempt"])),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(dedicated(&f), 1);
    assert_eq!(
        count(&f.conn, "SELECT revision FROM codex_windows_stop_attempt"),
        before_resume
    );
    assert!(
        matches!(
            settled.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ),
        "no scheduler notification on changed completed turn"
    );
    assert!(f.peer.recv_optional(20).await.is_none());
}

#[tokio::test]
async fn stop239_http_recovery_reference_is_read_only_and_scoped() {
    let _serial = ORDINARY_NQ_HANDLER_TEST_LOCK.lock().await;
    let _runtime = install_test_runtime_guard();
    let _recovery = RecoveryGuard::open();
    let terminal = Arc::new(AtomicU8::new(0));
    let _reader = reader(terminal.clone(), Arc::new(AtomicUsize::new(0)));
    let mut f = fixture().await;
    let old = get(&f.app, DEVICE_ID).await;
    let target = &old["stopEscape"]["target"];
    let previous = target["readReference"]
        .as_str()
        .expect("GET has non-authorizing read reference");
    assert_ne!(target["token"], previous);
    assert_eq!(previous.len(), 64);
    let mut bad = stop(&old, 500);
    bad["stopTargetToken"] = json!(previous);
    assert_eq!(
        call(&f.app, STOP, Some(DEVICE_ID), Some(bad)).await.0,
        StatusCode::CONFLICT
    );
    let path = format!("{GET}?sessionId={THREAD}");
    let (status, live) =
        call_with_previous(&f.app, &path, Some(DEVICE_ID), None, Some(previous)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        live["previousStopTargetNoLongerAdmissible"].is_null(),
        "live confirmation cannot be retired or declared absent"
    );
    let (status, foreign) =
        call_with_previous(&f.app, &path, Some(DEV2), None, Some(previous)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        foreign["previousStopTargetNoLongerAdmissible"].is_null(),
        "other device receives no witness about a live reference"
    );
    // Real DB settings change must never reinterpret a still-known reference
    // as belonging to the new host, even with the same UUID/current turn.
    const OTHER_HOST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    f.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE settings SET value=? WHERE key='remote.host_id'",
            [OTHER_HOST],
        )
        .unwrap();
    let (_, changed_host) =
        call_with_previous(&f.app, &path, Some(DEVICE_ID), None, Some(previous)).await;
    assert!(changed_host["previousStopTargetNoLongerAdmissible"].is_null());
    f.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE settings SET value=? WHERE key='remote.host_id'",
            [HOST],
        )
        .unwrap();
    let (status, _) = call_with_previous(&f.app, &path, None, None, Some(previous)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Advance the same host's real Instant expiry seam. GET neither consumes
    // a live nonce nor changes durable state; the delayed original POST fails.
    crate::remote::codex_stop_escape::windows_admission::expire_reference_for_test(previous);
    let changes = count(&f.conn, "SELECT total_changes()");
    let (status, recovered) =
        call_with_previous(&f.app, &path, Some(DEVICE_ID), None, Some(previous)).await;
    assert_eq!(status, StatusCode::OK, "{recovered}");
    assert_eq!(recovered["previousStopTargetNoLongerAdmissible"], previous);
    assert_eq!(recovered["stopEscape"]["target"]["hostId"], HOST);
    assert_eq!(recovered["stopEscape"]["target"]["turnId"], TURN_ID);
    assert_ne!(recovered["stopEscape"]["target"]["token"], target["token"]);
    assert_ne!(recovered["stopEscape"]["target"]["readReference"], previous);
    assert_eq!(count(&f.conn, "SELECT total_changes()"), changes);
    let recovery = json!({"hostId":HOST,"turnId":TURN_ID});
    let (_, past) = call_with_recovery(
        &f.app,
        &path,
        Some(DEVICE_ID),
        None,
        Some(previous),
        Some(recovery.clone()),
    )
    .await;
    assert_eq!(
        past["pastStopGuard"],
        json!({"hostId":HOST,"sessionId":THREAD,"turnId":TURN_ID,"readReference":previous})
    );
    assert!(past["stopEscape"]["target"].is_null());
    let (_, foreign) = call_with_recovery(
        &f.app,
        &path,
        Some(DEV2),
        None,
        Some(previous),
        Some(recovery),
    )
    .await;
    assert!(foreign["pastStopGuard"].is_null());
    assert_eq!(count(&f.conn, "SELECT total_changes()"), changes);
    let (_, pruned) =
        call_with_previous(&f.app, &path, Some(DEVICE_ID), None, Some(previous)).await;
    assert_eq!(
        pruned["previousStopTargetNoLongerAdmissible"], previous,
        "pruned cache also bars future admission"
    );
    let (_, foreign_pruned) =
        call_with_previous(&f.app, &path, Some(DEV2), None, Some(previous)).await;
    assert!(
        foreign_pruned["previousStopTargetNoLongerAdmissible"].is_null(),
        "pruned foreign ref must never become a scoped witness"
    );
    f.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE settings SET value=? WHERE key='remote.host_id'",
            [OTHER_HOST],
        )
        .unwrap();
    let (_, changed_host_pruned) =
        call_with_previous(&f.app, &path, Some(DEVICE_ID), None, Some(previous)).await;
    assert!(changed_host_pruned["previousStopTargetNoLongerAdmissible"].is_null());
    f.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE settings SET value=? WHERE key='remote.host_id'",
            [HOST],
        )
        .unwrap();
    assert_eq!(
        call(&f.app, STOP, Some(DEVICE_ID), Some(stop(&old, 500)))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert!(
        f.peer.recv_optional(25).await.is_none(),
        "GET and old delayed POST issue zero frames"
    );
    assert_eq!(attempts(&f), 0);
    assert_eq!(dedicated(&f), 0);
    // Actual physical boundary is reached only after a separate explicit new
    // user confirmation. While the worker is outstanding, the expired ref
    // never yields a clear witness; even another phone sees the durable hold.
    let request = call(&f.app, STOP, Some(DEVICE_ID), Some(stop(&recovered, 5000)));
    let observe = async {
        let frame = f.peer.recv().await;
        assert_eq!(frame["method"], "thread-follower-interrupt-turn");
        for device in [DEVICE_ID, DEV2] {
            let (_, held) =
                call_with_previous(&f.app, &path, Some(device), None, Some(previous)).await;
            assert!(
                held["previousStopTargetNoLongerAdmissible"].is_null(),
                "outstanding claim cannot be hidden by expired reference"
            );
            assert_eq!(held["stopEscape"]["available"], false, "{held}");
            assert!(held["stopAttempt"].is_object(), "{held}");
        }
        terminal.store(1, Ordering::SeqCst);
        f.peer
            .send(&json!({"type":"response","requestId":frame["requestId"],
            "resultType":"success","method":"thread-follower-interrupt-turn",
            "handledByClientId":"owner-1","result":{"ok":true,"interruptedTurnId":TURN_ID}}))
            .await;
    };
    let (_response, ()) = tokio::join!(request, observe);
    assert_eq!(attempts(&f), 1);
    assert_eq!(dedicated(&f), 1);
    assert!(
        f.peer.recv_optional(25).await.is_none(),
        "exactly one confirmed frame"
    );
}
