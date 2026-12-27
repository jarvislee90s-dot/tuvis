//! Task 09/10: receipt readback semantics (`receipt::begin_if` + `receipt::reconcile_observed_evidence`).
//!
//! Uses real SQLite (in-memory `schema::init`) and real transcript files under a tempdir
//! (`brain/<root>/.system_generated/logs/transcript.jsonl`), never touches a live session.

use super::common::{user_row, ActionFixture, ROOT};
use crate::database::dao::antigravity_control as ledger;
use crate::services::antigravity_control::receipt;
use serde_json::json;

const BODY: &str = "wp3-body-unique";

fn reconcile(fx: &ActionFixture, expired: bool) -> receipt::ObservedOutcome {
    let t = fx.target();
    receipt::reconcile_observed_evidence(&fx.conn, fx.key(), &t, &fx.digest(), expired, || true)
        .expect("reconcile_observed_evidence")
}

#[test]
fn agy_r4_t10_partial_tail_after_freeze_stays_checking_then_completes_to_observed() {
    let fx = ActionFixture::new(&[user_row(0, "m0", "baseline-prior")], BODY);

    // Half-written row at EOF (no trailing newline, invalid JSON as-is).
    let full = serde_json::to_vec(&user_row(1, "m1", BODY)).unwrap();
    fx.append_bytes(&full[..full.len() - 5]);

    let out1 = reconcile(&fx, false);
    assert!(
        !out1.confirmed,
        "partial tail alone cannot confirm observed (no complete newline-terminated row)"
    );
    assert_ne!(
        out1.phase, "unknown",
        "partial tail after send is transient (Retryable), must NOT downgrade action to unknown"
    );
    assert_ne!(
        fx.raw_phase(),
        "unknown",
        "ledger phase must remain un-downgraded while tail is still being written"
    );
    assert_eq!(
        fx.reason().as_deref(),
        Some("awaitingSubmit"),
        "partial tail must not overwrite action reason with recordInvalid/referenceConflict"
    );

    // Complete the exact same line with valid JSON + newline.
    let mut rest = full[full.len() - 5..].to_vec();
    rest.push(b'\n');
    fx.append_bytes(&rest);

    let out2 = reconcile(&fx, false);
    assert_eq!(
        out2.phase, "observed",
        "completed formal input must confirm observed"
    );
    assert!(out2.confirmed);
    assert_eq!(fx.raw_phase(), "observed");
    assert_ne!(
        fx.raw_phase(),
        "applied",
        "observed must never masquerade as applied"
    );
    assert!(
        fx.native_ref().is_none(),
        "observed must not forge native_ref"
    );
}

#[test]
fn agy_r4_t10_partial_tail_retryable_even_when_expired_budget_reached() {
    let fx = ActionFixture::new(&[user_row(0, "m0", "baseline")], BODY);
    let full = serde_json::to_vec(&user_row(1, "m1", BODY)).unwrap();
    fx.append_bytes(&full[..12]);

    // Even if the 20s active readback budget elapsed, a half-written file is Retryable,
    // not proof of non-delivery; do not downgrade dispatching -> unknown with ReceiptTimeout.
    let out = reconcile(&fx, true);
    assert!(!out.confirmed);
    assert_ne!(
        out.phase, "unknown",
        "file still mid-write must stay Retryable/checking"
    );
    assert_ne!(fx.raw_phase(), "unknown");
}

#[test]
fn agy_r4_t10_same_text_baseline_not_counted_and_post_baseline_counted_once() {
    // Case A: baseline already contains 1 identical DONE USER_INPUT. No new row -> stays checking.
    let fx = ActionFixture::new(&[user_row(0, "m-same", BODY)], BODY);
    let out = reconcile(&fx, false);
    assert_eq!(
        out.phase, "checking",
        "pre-baseline same-text must not confirm observed"
    );
    assert!(!out.confirmed);
    assert_eq!(fx.raw_phase(), "dispatching");

    // Case B: after freeze, append 1 identical USER_INPUT -> observed (not 2, not conflict).
    let fx2 = ActionFixture::new(&[user_row(0, "m-same", BODY)], BODY);
    fx2.append_bytes(
        &[
            serde_json::to_vec(&user_row(1, "m-new", BODY)).unwrap(),
            b"\n".to_vec(),
        ]
        .concat(),
    );
    let out2 = reconcile(&fx2, false);
    assert_eq!(
        out2.phase, "observed",
        "one post-baseline same-text input must confirm observed"
    );
    assert!(out2.confirmed);
}

#[test]
fn agy_r4_t10_revised_same_id_after_freeze_counts_once_not_two_conflicts() {
    // After freeze, m-new appears at step 2 then is revised to step 4 with the same text.
    // Current `observed_rows` counts raw lines (2 matches) and falls into None -> unknown.
    // Logical normalization must merge by message_id so it counts exactly 1 -> observed.
    let fx = ActionFixture::new(&[user_row(0, "m0", "baseline")], BODY);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&serde_json::to_vec(&user_row(2, "m-new", BODY)).unwrap());
    bytes.push(b'\n');
    bytes.extend_from_slice(&serde_json::to_vec(&user_row(4, "m-new", BODY)).unwrap());
    bytes.push(b'\n');
    fx.append_bytes(&bytes);

    let out = reconcile(&fx, false);
    assert_eq!(
        out.phase, "observed",
        "revised rows sharing message_id must collapse to one logical input, got {out:?}"
    );
    assert!(out.confirmed);
    assert_eq!(fx.raw_phase(), "observed");
}

#[test]
fn agy_r4_t10_non_monotonic_step_arrival_without_conflict_still_confirms_once() {
    let fx = ActionFixture::new(&[user_row(10, "m10", "baseline")], BODY);
    // Planner/internal rows with non-index or non-monotonic indices interleave with user input.
    let planner = json!({
        "step_index": 5, "type": "PLANNER_RESPONSE", "status": "DONE",
        "conversation_id": ROOT, "execution_form": "cli", "content": "thinking-out-loud"
    });
    let mut bytes = Vec::new();
    for v in [user_row(12, "m12", BODY), planner] {
        bytes.extend_from_slice(&serde_json::to_vec(&v).unwrap());
        bytes.push(b'\n');
    }
    fx.append_bytes(&bytes);

    let out = reconcile(&fx, false);
    assert_eq!(
        out.phase, "observed",
        "non-monotonic step_index (12 then 5) must not fail watermark validation, got {out:?}"
    );
    assert!(out.confirmed);
}

#[test]
fn agy_r4_t10_prefix_rewrite_before_watermark_never_confirms_observed() {
    let fx = ActionFixture::new(&[user_row(0, "m0", "prior-content")], BODY);

    // Append a valid matching user input, but ALSO tamper with the baseline prefix.
    let mut tampered_baseline = user_row(0, "m0", "prior-content-TAMPERED");
    tampered_baseline["step_index"] = json!(99);
    let mut all = Vec::new();
    for v in [tampered_baseline, user_row(1, "m1", BODY)] {
        all.extend_from_slice(&serde_json::to_vec(&v).unwrap());
        all.push(b'\n');
    }
    fx.write_rows_raw(&all);

    let out = reconcile(&fx, false);
    assert!(
        !out.confirmed,
        "rewritten baseline prefix must invalidate evidence"
    );
    assert_ne!(
        out.phase, "observed",
        "prefix mismatch must never settle observed"
    );

    // A brand-new action / clean baseline would still work — DB connection is healthy.
    assert_ne!(fx.raw_phase(), "applied");
}

#[test]
fn agy_r4_t10_cross_root_input_after_baseline_never_confirms_observed() {
    let fx = ActionFixture::new(&[user_row(0, "m0", "baseline")], BODY);
    let mut foreign = user_row(1, "m-foreign", BODY);
    foreign["conversation_id"] = json!("other-conversation-root");
    let mut bytes = serde_json::to_vec(&foreign).unwrap();
    bytes.push(b'\n');
    fx.append_bytes(&bytes);

    let out = reconcile(&fx, false);
    assert!(!out.confirmed);
    assert_ne!(
        out.phase, "observed",
        "other root's input must not confirm this action"
    );
}

#[test]
fn agy_r4_t10_begin_if_fails_without_spawning_on_partial_baseline_tail() {
    // If the pre-send baseline itself ends in a partial line, `begin_if` must refuse to freeze
    // a watermark (`Ok(false)`) and keep phase='reserved' so no client is spawned.
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("brain")
        .join(ROOT)
        .join(".system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = serde_json::to_vec(&user_row(0, "m0", "half")).unwrap();
    bytes.truncate(bytes.len() - 4); // no newline, truncated JSON
    std::fs::write(&path, &bytes).unwrap();

    let conn = super::common::open_db();
    let device = ledger::device_key("wp3-partial-baseline");
    let scope = super::common::scope_digest();
    let view = super::common::view_digest();
    let row = ledger::NewAction {
        device: device.clone(),
        device_name: "p".into(),
        host: super::common::HOST.into(),
        action: "act-partial-base".into(),
        session: "s".into(),
        scope: scope.clone(),
        view: view.clone(),
        kind: "send".into(),
        fingerprint: ledger::digest("request", &["partial-base"]),
        phase: "reserved".into(),
        created_ms: 1,
    };
    assert_eq!(
        ledger::reserve(&conn, &row).unwrap(),
        ledger::Reservation::Fresh
    );
    let key = (device.as_str(), super::common::HOST, "act-partial-base");
    let t = receipt::Target {
        dir: dir.path(),
        root: ROOT,
        form: crate::session::ProcessForm::Cli,
        scope: &scope,
        view: &view,
    };
    let ok = receipt::begin_if(&conn, key, &t, true, |_| Ok(true)).unwrap();
    assert!(!ok, "partial baseline must not freeze a watermark");
    assert_eq!(ledger::phase(&conn, key).unwrap(), "reserved");
}
