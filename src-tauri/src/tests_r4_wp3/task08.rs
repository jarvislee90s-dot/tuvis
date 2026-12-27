//! Task 08: Receipt.reasonCode whitelist, ledger projection, and production provider wiring guards.
//!
//! Tests in `pure_whitelist` compile against the requested pure function signature:
//! `pub(crate) fn project_receipt_reason_code(reason: Option<&str>) -> Option<String>`
//! in `crate::remote::antigravity_control::dispatch`.
//! Tests in `http_routes` exercise the real `/m/api/v1/antigravity/receipt` HTTP route + pairing gate.

use super::common::{dispatch_source, HOST};
use crate::database::dao::antigravity_control as ledger;
use crate::remote::antigravity_control::runtime::Runtime;
use crate::remote::server::router_with_candidate_scope;
use crate::remote::server::tests::test_state;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

mod whitelist_pure;

pub(super) const ALLOWED: [&str; 15] = [
    "takeover_disabled",
    "config_stale",
    "device_revoked",
    "dev_grant_missing",
    "ticket_stale",
    "cli_unverified",
    "peer_unverified",
    "window_busy",
    "action_pending",
    "permit_busy",
    "record_binding_failed",
    "watermark_failed",
    "ledger_unavailable",
    "spawn_failed",
    "spawn_uncertain",
];

#[test]
fn agy_r4_t08_production_provider_wired_in_non_test_build_and_detached() {
    let src = dispatch_source();
    assert!(
        src.contains("static PRODUCTION_PROVIDER: ProductionProvider = ProductionProvider;"),
        "PRODUCTION_PROVIDER static must exist"
    );
    // Locate the ProductionProvider struct/impl block and ensure it is not gated by #[cfg(test)].
    let pos = src
        .find("struct ProductionProvider;")
        .expect("ProductionProvider struct definition");
    let prefix = &src[pos.saturating_sub(120)..pos];
    assert!(
        !prefix.contains("#[cfg(test)]"),
        "ProductionProvider must be available in normal (non-cfg(test)) builds"
    );
    assert!(
        !src.contains("#[cfg(not(test))]")
            || !src
                .contains("fn detached(&self) -> bool {\n        false\n    }\n    fn data_root"),
        "production provider must not be replaced by a fixture-only implementation"
    );

    // `observation_provider` must return ProductionProvider outside the `rt.fixture` cfg(test) block.
    let obs_pos = src
        .find("fn observation_provider(")
        .expect("observation_provider");
    let rest = &src[obs_pos..];
    let end = rest.find("\n}\n").unwrap_or(rest.len());
    let obs_fn = &rest[..end];
    assert!(obs_fn.contains("Some(&PRODUCTION_PROVIDER)"));
    assert!(obs_fn.contains("#[cfg(test)]"));
}

#[test]
fn agy_r4_t08_dev_submit_keeps_before_effect_and_correlated_false() {
    use crate::services::antigravity_control::evidence::{dev_submit, fixture_target, Observation};
    let t = fixture_target();
    let obs = Observation {
        current: &t,
        order: t.order,
        connected: true,
        authorized: true,
        eligible: true,
    };
    let mut ran = false;
    let res = dev_submit(&t, obs, true, || {
        ran = true;
    });
    assert!(
        res.is_ok() && ran,
        "dev_submit must run effect under valid observation"
    );

    // Structural check: the Proof built inside dev_submit keeps before_effect/correlated false
    // so observed business evidence never claims formal `applied` correlation.
    let evidence_src = include_str!("../services/antigravity_control/evidence.rs");
    let start = evidence_src
        .find("pub(crate) fn dev_submit<")
        .expect("dev_submit");
    let body = &evidence_src[start..start + 900];
    assert!(
        body.contains("before_effect: false") && body.contains("correlated: false"),
        "dev_submit Proof must keep before_effect=false and correlated=false"
    );
}

fn insert_receipt_row(
    st: &Arc<crate::remote::server::RemoteState>,
    cookie: &str,
    actor: &str,
    action: &str,
    phase: &str,
    reason: Option<&str>,
) {
    let now = chrono::Utc::now().timestamp_millis();
    let scope = ledger::digest("http-scope", &[action]);
    let view = ledger::digest("http-view", &[action]);
    let fp = ledger::digest("request", &[action]);
    let session = "agy:cli:1:123:root";
    st.store.with(|c| {
        let device_id = cookie.strip_prefix("mam_device=").unwrap_or(cookie);
        let paired = ledger::grant(c, device_id).unwrap();
        c.execute(
            "INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms,device_name,view,reason)
             VALUES(?1,?2,?3,?4,?5,'send',?6,?7,?8,'phone',?9,?10)",
            rusqlite::params![actor, HOST, action, session, scope, fp, phase, now, view, reason],
        )
        .unwrap();
        c.execute(
            "INSERT INTO agy_http_actions(device,host,action,request_digest,token_digest,pairing)
             VALUES(?1,?2,?3,'req-d','tok-d',?4)",
            rusqlite::params![actor, HOST, action, paired],
        )
        .unwrap();
    });
}

async fn call_receipt(app: &axum::Router, cookie: &str, action: &str) -> (u16, Value) {
    let sid = "agy:cli:1:123:root";
    let uri = format!(
        "/m/api/v1/antigravity/receipt?expected_host_id={HOST}&session_id={sid}&action_id={action}"
    );
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("cookie", cookie)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

/// Real HTTP route (`/m/api/v1/antigravity/receipt`) with the real pairing gate and `Runtime`.
/// A stored `notSent` row has no remaining reconcile work, so `query` returns `stored(...)` verbatim.
#[tokio::test]
async fn agy_r4_t08_http_receipt_projects_only_whitelisted_reason_code() {
    let mut state = test_state();
    Arc::get_mut(&mut state).unwrap().host_source =
        Box::new(|| json!({"host":{"hostId":HOST},"enabledTools":["antigravity"]}));
    let device_id = state.store.with(|c| {
        let now = chrono::Utc::now().timestamp_millis();
        crate::remote::pairing::persist_device(
            c,
            &crate::remote::pairing::NewDevice {
                id: "wp3-http-phone".into(),
                name: "phone".into(),
                ua: "ua-wp3-http-phone".into(),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: now,
            },
        )
        .unwrap()
    });
    let cookie = format!("mam_device={device_id}");
    let actor = ledger::device_key(&device_id);

    for (i, code) in ALLOWED.iter().enumerate() {
        let action = format!("a-whitelist-{i}");
        insert_receipt_row(&state, &cookie, &actor, &action, "notSent", Some(code));
    }
    for (i, bad) in [
        "manualConfirm",
        "manualNotObserved",
        "awaitingSubmit",
        "attachment:0",
        "weird_custom",
    ]
    .iter()
    .enumerate()
    {
        let action = format!("a-nonwhite-{i}");
        insert_receipt_row(&state, &cookie, &actor, &action, "notSent", Some(bad));
    }

    let roots: crate::remote::files::ProtectedFileRoots = Arc::new(|| Ok(Vec::new()));
    let app = router_with_candidate_scope(
        state.clone(),
        roots,
        Arc::new(|| crate::remote::candidate_read_scope::policy().clone()),
        Arc::new(|| None),
    );
    let _rt = Runtime::new();

    for (i, code) in ALLOWED.iter().enumerate() {
        let action = format!("a-whitelist-{i}");
        let (status, v) = call_receipt(&app, &cookie, &action).await;
        assert_eq!(status, 200, "GET receipt should return 200, got {v}");
        assert_eq!(
            v.get("reasonCode").and_then(Value::as_str),
            Some(*code),
            "HTTP receipt must project whitelisted reasonCode {code}, got {v}"
        );
        // reasonCode must never replace the legacy `state` field.
        assert_eq!(v.get("state").and_then(Value::as_str), Some("notSent"));
    }

    for i in 0..5 {
        let action = format!("a-nonwhite-{i}");
        let (status, v) = call_receipt(&app, &cookie, &action).await;
        assert_eq!(
            status, 200,
            "non-whitelist reason GET should still return 200: {v}"
        );
        assert!(
            v.get("reasonCode").is_none() || v.get("reasonCode") == Some(&Value::Null),
            "non-whitelist reason must omit reasonCode (or null), got {v}"
        );
        if i < 2 {
            // manualConfirm / manualNotObserved keep their dedicated boolean fields.
            let flag = if i == 0 {
                "manualConfirmed"
            } else {
                "manualNotObserved"
            };
            assert_eq!(v.get(flag).and_then(Value::as_bool), Some(true));
        }
        if i == 3 {
            // attachment:0 keeps its dedicated invalidAttachment field without becoming reasonCode.
            assert_eq!(v.get("invalidAttachment").and_then(Value::as_u64), Some(0));
        }
    }
}

#[tokio::test]
async fn agy_r4_t08_http_receipt_unpaired_stays_empty_403() {
    let mut state = test_state();
    Arc::get_mut(&mut state).unwrap().host_source =
        Box::new(|| json!({"host":{"hostId":HOST},"enabledTools":["antigravity"]}));
    let roots: crate::remote::files::ProtectedFileRoots = Arc::new(|| Ok(Vec::new()));
    let app = router_with_candidate_scope(
        state,
        roots,
        Arc::new(|| crate::remote::candidate_read_scope::policy().clone()),
        Arc::new(|| None),
    );
    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/m/api/v1/antigravity/receipt?expected_host_id={HOST}&session_id=agy:cli:1:123:root&action_id=a1"
        ))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status().as_u16(), 403);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(bytes.is_empty(), "unpaired 403 must keep empty body");
}

/// Task 08 special check: real HTTP routes (`GET /receipt`, `POST /confirm`) + pairing gate +
/// SQLite + `reconcile_observed_evidence` sequence:
/// GET -> checking; (formal input appended + evidence reconcile) -> GET observed -> POST /confirm
/// manualConfirmed -> GET manualConfirmed; state stays observed (never applied).
#[tokio::test]
async fn agy_r4_t08_http_async_tracking_checking_observed_manual_confirm_sequence() {
    use super::common::{user_row, ActionFixture, ROOT};
    use crate::services::antigravity_control::receipt;
    // Seed the real on-disk transcript and watermark via ActionFixture; copy its frozen state
    // into the paired HTTP DeviceStore so the real HTTP handlers read/mutate real SQLite rows.
    let fx = ActionFixture::new(&[user_row(0, "m-base", "prior")], "hello-sequence");

    let mut state = test_state();
    Arc::get_mut(&mut state).unwrap().host_source =
        Box::new(|| json!({"host":{"hostId":HOST},"enabledTools":["antigravity"]}));
    let now = chrono::Utc::now().timestamp_millis();
    let device_id = state.store.with(|c| {
        crate::remote::pairing::persist_device(
            c,
            &crate::remote::pairing::NewDevice {
                id: "wp3-seq-phone".into(),
                name: "phone".into(),
                ua: "ua-wp3-seq".into(),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: now,
            },
        )
        .unwrap()
    });
    let cookie = format!("mam_device={device_id}");
    let actor = ledger::device_key(&device_id);
    let sid = format!("agy:cli:1700000000:43210:{ROOT}");
    let scope = super::common::scope_digest();
    let view = super::common::view_digest();
    let action = "act-seq-1";
    let key = (actor.as_str(), HOST, action);

    state.store.with(|c| {
        let paired = ledger::grant(c, &device_id).unwrap();
        c.execute(
            "INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms,device_name,view,reason)
             VALUES(?1,?2,?3,?4,?5,'send',?6,'reserved',1,'phone',?7,NULL)",
            rusqlite::params![actor, HOST, action, sid, scope, ledger::digest("request", &[action]), view],
        ).unwrap();
        c.execute(
            "INSERT INTO agy_http_actions(device,host,action,request_digest,token_digest,pairing) VALUES(?1,?2,?3,'r','t',?4)",
            rusqlite::params![actor, HOST, action, paired],
        ).unwrap();
    });
    let target = receipt::Target {
        dir: fx.dir.path(),
        root: ROOT,
        form: crate::session::ProcessForm::Cli,
        scope: &scope,
        view: &view,
    };
    assert!(receipt::begin_if(&state.store, key, &target, true, |_| Ok(true)).unwrap());
    state.store.with(|c| {
        ledger::record_dev_body(c, key, &ledger::digest("dev-body", &["hello-sequence"])).unwrap();
    });

    let app = crate::remote::antigravity_control::routes()
        .layer(axum::Extension(std::sync::Arc::new(Runtime::new())))
        .with_state(state.clone());

    async fn get_receipt(
        app: axum::Router,
        cookie: String,
        sid: String,
        action: &str,
    ) -> (u16, Value) {
        let uri = format!(
            "/antigravity/receipt?expected_host_id={HOST}&session_id={sid}&action_id={action}"
        );
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .header("cookie", cookie)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
        )
    }

    // 1) GET -> checking (awaitingSubmit / dispatching maps to checking; no new input yet).
    let (code1, r1) = get_receipt(app.clone(), cookie.clone(), sid.clone(), action).await;
    assert_eq!(code1, 200, "GET receipt 1 must return 200: {r1}");
    assert_eq!(
        r1.get("state").and_then(Value::as_str),
        Some("checking"),
        "expected checking, got {r1}"
    );
    assert!(r1.get("reasonCode").is_none());

    // 2) Formal USER_INPUT appears; evidence reconciliation commits observed in DB.
    fx.append_bytes(
        &[
            serde_json::to_vec(&user_row(1, "m-seq-1", "hello-sequence")).unwrap(),
            b"\n".to_vec(),
        ]
        .concat(),
    );
    let (code2, r2) = {
        // Reconcile against the HTTP DeviceStore (which holds the frozen watermark for this action).
        let out = receipt::reconcile_observed_evidence(
            &state.store,
            key,
            &target,
            &ledger::digest("dev-body", &["hello-sequence"]),
            false,
            || true,
        )
        .unwrap();
        assert!(
            out.confirmed,
            "reconcile on HTTP store must confirm observed, got {out:?}"
        );
        get_receipt(app.clone(), cookie.clone(), sid.clone(), action).await
    };
    assert_eq!(code2, 200);
    assert_eq!(
        r2.get("state").and_then(Value::as_str),
        Some("observed"),
        "GET after formal input must return observed via real HTTP route: {r2}"
    );
    assert_ne!(
        r2.get("manualConfirmed").and_then(Value::as_bool),
        Some(true)
    );

    // 3) POST /confirm -> manualConfirmed=true, state stays observed.
    let confirm_body =
        json!({"expectedHostId": HOST, "sessionId": sid, "actionId": action, "kind": "observed"});
    let req = Request::builder()
        .method("POST")
        .uri("/antigravity/confirm")
        .header("content-type", "application/json")
        .header("cookie", &cookie)
        .body(Body::from(confirm_body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);

    let (_, r3) = get_receipt(app.clone(), cookie.clone(), sid.clone(), action).await;
    assert_eq!(r3.get("state").and_then(Value::as_str), Some("observed"));
    assert_eq!(
        r3.get("manualConfirmed").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(r3.get("reasonCode").and_then(Value::as_str), None);
    assert_eq!(
        state.store.with(|c| ledger::phase(c, key).unwrap()),
        "observed",
        "manual confirm must never promote observed to applied"
    );
}
