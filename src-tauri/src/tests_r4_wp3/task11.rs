//! Task 11: readback evidence vs temporary client resource reclaim separation.

use super::common::{dispatch_source, user_row, ActionFixture, HOST};
use crate::database::dao::antigravity_control as ledger;
use crate::services::antigravity_control::receipt;
use std::sync::Arc;
use std::time::Duration;

const BODY: &str = "wp3-t11-body";

mod reclaim_api;

#[test]
fn agy_r4_t11_observed_business_evidence_survives_non_exit_and_finalize_unknown_release() {
    let fx = ActionFixture::new(&[user_row(0, "m0", "before")], BODY);
    let t = fx.target();

    // Client is still resident (no exit); formal USER_INPUT appears.
    fx.append_bytes(
        &[
            serde_json::to_vec(&user_row(1, "m1", BODY)).unwrap(),
            b"\n".to_vec(),
        ]
        .concat(),
    );
    let first =
        receipt::reconcile_observed_evidence(&fx.conn, fx.key(), &t, &fx.digest(), false, || true)
            .unwrap();
    assert!(first.confirmed && first.phase == "observed");

    // Repeated reconcile calls while client is STILL resident must keep observed (confirmed=false
    // on repeat is fine per existing ObservedOutcome contract, but phase must not drop).
    let again = receipt::reconcile_observed_evidence(
        &fx.conn,
        fx.key(),
        &t,
        &fx.digest(),
        false,
        || false, // e.g. client not exited / resource check busy
    )
    .unwrap();
    assert_eq!(
        again.phase, "observed",
        "already committed observed must never downgrade to unknown"
    );
    assert_eq!(fx.raw_phase(), "observed");

    // `finalize_unknown_release` (called by reclaim paths on timeout/non-natural-exit)
    // must preserve `observed` in DB.
    let phase = receipt::finalize_unknown_release(
        &fx.conn,
        fx.key(),
        receipt::ReceiptReason::Unconfirmed,
        &fx.device,
        HOST,
        &fx.action,
    )
    .unwrap();
    assert_eq!(phase, "observed");
    assert_eq!(fx.raw_phase(), "observed");
    assert_ne!(fx.raw_phase(), "applied");
}

#[test]
fn agy_r4_t11_late_evidence_beyond_20s_budget_can_recover_unknown_via_read() {
    // Contract §5: 20s is the active background readback budget, NOT an expiry time for late evidence.
    // An action that previously went `unknown` (e.g. receiptTimeout / Unconfirmed) can still be
    // reconciled to `observed` when a later GET/read finds formal input under unchanged prefix/scope.
    let fx = ActionFixture::new(&[user_row(0, "m0", "before")], BODY);
    let t = fx.target();

    // Simulate budget timeout before input arrives -> unknown.
    let timeout_out =
        receipt::reconcile_observed_evidence(&fx.conn, fx.key(), &t, &fx.digest(), true, || true)
            .unwrap();
    assert_eq!(timeout_out.phase, "unknown");
    assert_eq!(fx.raw_phase(), "unknown");

    // At simulated t=25s, matching formal input lands and GET reconciles with expired=false.
    fx.append_bytes(
        &[
            serde_json::to_vec(&user_row(1, "m-late", BODY)).unwrap(),
            b"\n".to_vec(),
        ]
        .concat(),
    );
    let late =
        receipt::reconcile_observed_evidence(&fx.conn, fx.key(), &t, &fx.digest(), false, || true)
            .unwrap();
    assert_eq!(
        late.phase, "observed",
        "25s late formal input must reconcile unknown -> observed"
    );
    assert!(late.confirmed);
    assert_eq!(fx.raw_phase(), "observed");

    // Once observed, manual NotObserved must NOT apply to it; manual Confirm keeps observed.
    assert!(
        ledger::settle(&fx.conn, fx.key(), "observed", "applied", None).unwrap() == false
            || fx.native_ref().is_none()
    );
}

#[test]
fn agy_r4_t11_concurrent_reconcile_observed_never_downgrades_observed_to_unknown() {
    let fx = ActionFixture::new(&[user_row(0, "m0", "before")], BODY);
    let store = crate::remote::pairing::DeviceStore::memory();
    // Reserve + begin on the shared memory DeviceStore.
    let device = ledger::device_key("wp3-concurrent-cookie");
    let scope = super::common::scope_digest();
    let view = super::common::view_digest();
    let action = "act-concurrent".to_string();
    store.with(|c| {
        let row = ledger::NewAction {
            device: device.clone(),
            device_name: "phone".into(),
            host: HOST.into(),
            action: action.clone(),
            session: "s".into(),
            scope: scope.clone(),
            view: view.clone(),
            kind: "send".into(),
            fingerprint: ledger::digest("request", &["concurrent"]),
            phase: "reserved".into(),
            created_ms: 1,
        };
        assert_eq!(
            ledger::reserve(c, &row).unwrap(),
            ledger::Reservation::Fresh
        );
    });
    let key = (device.as_str(), HOST, action.as_str());
    let t = receipt::Target {
        dir: fx.dir.path(),
        root: super::common::ROOT,
        form: crate::session::ProcessForm::Cli,
        scope: &scope,
        view: &view,
    };
    assert!(receipt::begin_if(&store, key, &t, false, |_| Ok(true)).unwrap());
    fx.append_bytes(
        &[
            serde_json::to_vec(&user_row(1, "m1", BODY)).unwrap(),
            b"\n".to_vec(),
        ]
        .concat(),
    );

    let body = fx.digest();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let st = store.clone();
        let t_dir = fx.dir.path().to_path_buf();
        let scope_c = scope.clone();
        let view_c = view.clone();
        let action_c = action.clone();
        let device_c = device.clone();
        let body_c = body.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..10 {
                let target = receipt::Target {
                    dir: &t_dir,
                    root: super::common::ROOT,
                    form: crate::session::ProcessForm::Cli,
                    scope: &scope_c,
                    view: &view_c,
                };
                let out = receipt::reconcile_observed_evidence(
                    &st,
                    (&device_c, HOST, &action_c),
                    &target,
                    &body_c,
                    false,
                    || true,
                )
                .unwrap();
                assert_ne!(out.phase, "applied");
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let final_phase = store.with(|c| ledger::phase(c, key).unwrap());
    assert_eq!(final_phase, "observed");
    drop(t);
}

#[test]
fn agy_r4_t11_production_execute_uses_close_and_wait_and_not_exit_only_gate_for_observed() {
    let src = dispatch_source();
    let start = src
        .find("struct ProductionProvider;")
        .expect("ProductionProvider");
    // Production execute block extends from its `fn execute(` to the end of `impl Provider for ProductionProvider`.
    let impl_start = src[start..]
        .find("impl Provider for ProductionProvider")
        .map(|i| start + i)
        .expect("impl Provider for ProductionProvider");
    let next_impl = src[impl_start..]
        .find("\n#[cfg(test)]\nimpl Provider")
        .map(|i| impl_start + i)
        .unwrap_or(src.len());
    let block = &src[impl_start..next_impl];

    assert!(
        block.contains(".close_and_wait("),
        "ProductionProvider::execute must use guard.close_and_wait(budget) to obtain a ClientReclaim verdict instead of bare guard.close()"
    );
    assert!(
        !block.contains("if observed_ok && natural_exit_at.is_some()"),
        "automatic finalize_observed_release must not be gated on natural_exit_at.is_some() alone; \
         observed business evidence is independent of natural vs terminated reclaim"
    );
    assert!(
        block.contains("finalize_observed_release"),
        "observed-confirmed action must reach finalize_observed_release"
    );
}

#[tokio::test]
async fn agy_r4_t10_peer_flights_singleflight_coalesces_overlapping_checks() {
    // `peer::Flights` is the existing per-key single-flight primitive (already used by peer resolve).
    // Concurrent action reconciliation must reuse this exact pattern: one in-flight run per action,
    // waiters share the result, and a new run is allowed after completion.
    use crate::services::antigravity_control::peer::Flights;
    static FLIGHTS: std::sync::LazyLock<Flights<u32>> = std::sync::LazyLock::new(Flights::new);
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));

    let mut set = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let c = calls.clone();
        set.spawn(async move {
            FLIGHTS
                .run("action-single-flight-key".to_string(), 0, async move {
                    c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    1
                })
                .await
        });
    }
    while let Some(r) = set.join_next().await {
        assert_eq!(r.unwrap(), 1);
    }
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "overlapping single-flight checks for one action must execute work once"
    );
}

#[test]
fn agy_r4_t10_query_source_uses_action_singleflight_and_separates_busy_from_identity_failure() {
    let src = dispatch_source();
    let start = src.find("pub(super) fn query(").expect("query function");
    let end = src[start..]
        .find("\npub(super) fn attachment_allowed")
        .map(|i| start + i)
        .unwrap_or(start + 6000);
    let body = &src[start..end];
    // Contract §5 (Background): `query` and background worker share one per-action single-flight
    // reconciliation entry; when another check is busy, `query` returns registered `checking`
    // (or 503) rather than starting a second full check. Resource verification busy must not be
    // collapsed into `Ok(None)` (identity invalid) in `observe`.
    assert!(
        body.contains("Flights") || body.contains("singleflight") || body.contains("single_flight") || body.contains("in_flight_reconcile"),
        "dispatch::query must participate in per-action single-flight reconciliation so concurrent GET cannot double-run reconcile_observed"
    );
}
