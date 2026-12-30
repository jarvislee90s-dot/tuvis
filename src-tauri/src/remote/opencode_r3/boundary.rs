use super::*;
use crate::services::opencode_native::platform_target::{
    established_service_peer_detailed, PeerRejectReason, PeerSelectionOutcome,
};

const CHANGED: &str = "OC_GENERATION_MISMATCH";
const UNVERIFIED: &str = "OC_INSTANCE_OWNERSHIP_UNVERIFIED";

fn peer(row: &Value, ambiguous: bool) {
    let tui = u32::try_from(row["tui"].as_u64().unwrap()).unwrap();
    let service = u32::try_from(row["service"].as_u64().unwrap()).unwrap();
    let stamp = row["creation"].as_u64().unwrap();
    let endpoint = restart::endpoint(row);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], endpoint.0));
    assert_eq!(process_creation(tui), Some(stamp));
    match established_service_peer_detailed(tui, Some((addr, service)), None) {
        PeerSelectionOutcome::Unique {
            peer,
            proxy_exempted: true,
        } if !ambiguous => {
            assert!(peer.pid == service && peer.endpoint == addr);
        }
        PeerSelectionOutcome::Rejected(PeerRejectReason::ProxyForwardsToOpenCode) if ambiguous => {}
        _ => panic!("unexpected physical peer outcome ambiguous={ambiguous}"),
    }
    assert_eq!(process_creation(tui), Some(stamp));
    assert_eq!(restart::endpoint(row), endpoint);
}

fn diagnostic(status: u16, body: &Value) -> bool {
    status == 409
        && body
            == &json!({
                "error":UNVERIFIED,"reasonCode":UNVERIFIED,
                "reason":"tcp_peer_rejected:proxy_forwards_to_opencode",
                "connectivityStages":[
                    {"id":"S1","key":"observer","status":"ok"},
                    {"id":"S2","key":"launch_form","status":"ok"},
                    {"id":"S3","key":"tcp_peer","status":"fail","reasonCode":"proxy_forwards_to_opencode"},
                    {"id":"S4","key":"service_discovery","status":"skipped"},
                    {"id":"S5","key":"service_bridge","status":"skipped"},
                    {"id":"S6","key":"key_and_contract","status":"skipped"},
                    {"id":"S7","key":"remote_view_sse","status":"skipped"},
                    {"id":"S8","key":"action_pipeline","status":"fail","reasonCode":"preflight_blocked"}
                ]
            })
}

// 点击携带上一次的绑定，先核对该绑定所指来源。新 GET 则从头发现物理对端。
fn blocked_action(status: u16, body: &Value) -> bool {
    status == 409
        && body
            == &json!({
                "error":CHANGED,"reasonCode":CHANGED,
                "reason":"native source changed during projection",
                "connectivityStages":[
                    {"id":"S1","key":"observer","status":"skipped"},
                    {"id":"S2","key":"launch_form","status":"skipped"},
                    {"id":"S3","key":"tcp_peer","status":"skipped"},
                    {"id":"S4","key":"service_discovery","status":"skipped"},
                    {"id":"S5","key":"service_bridge","status":"skipped"},
                    {"id":"S6","key":"key_and_contract","status":"skipped"},
                    {"id":"S7","key":"remote_view_sse","status":"skipped"},
                    {"id":"S8","key":"action_pipeline","status":"fail","reasonCode":"preflight_blocked"}
                ]
            })
}

fn check_failure(status: u16, body: &Value, action: bool) {
    let valid = if action {
        blocked_action(status, body)
    } else {
        diagnostic(status, body)
    };
    if !valid {
        let code = body["reasonCode"].as_str().filter(|s| {
            s.len() <= 64
                && s.starts_with("OC_")
                && s.bytes()
                    .all(|c| c.is_ascii_uppercase() || c == b'_' || c.is_ascii_digit())
        });
        let stages = body["connectivityStages"].as_array();
        panic!("boundary action={action} status={status} code={code:?} fields={:?} stages={:?} s3Blocked={} s8Blocked={}",
            body.as_object().map(|m|m.len()),stages.map(Vec::len),
            body["connectivityStages"][2]["reasonCode"]=="proxy_forwards_to_opencode",
            body["connectivityStages"][7]["reasonCode"]=="preflight_blocked");
    }
}

#[test]
fn r3_product_evidence_extra_loopback() {
    use crate::services::opencode_native::connectivity::{
        build_stages_for_error, ConnectivityStage,
    };
    let chain = build_stages_for_error(
        UNVERIFIED,
        Some("tcp_peer_rejected:proxy_forwards_to_opencode"),
        Some(ConnectivityStage {
            id: "S8",
            key: "action_pipeline",
            status: "fail",
            reason_code: Some("preflight_blocked"),
        }),
    );
    let ok = json!({"error":UNVERIFIED,"reasonCode":UNVERIFIED,"reason":"tcp_peer_rejected:proxy_forwards_to_opencode","connectivityStages":chain});
    assert!(diagnostic(409, &ok));
    assert!(!blocked_action(409, &ok));
    let action_chain =
        crate::services::opencode_native::connectivity::build_stages_for_action_error(
            CHANGED,
            Some("native source changed during projection"),
            chain[7],
        );
    let mut action = json!({"error":CHANGED,"reasonCode":CHANGED,"reason":"native source changed during projection","connectivityStages":action_chain});
    assert!(blocked_action(409, &action));
    assert!(!diagnostic(409, &action));
    assert!(!blocked_action(403, &action));
    action["connectivityStages"][2]["status"] = json!("ok");
    assert!(!blocked_action(409, &action));
    action["connectivityStages"][2]["status"] = json!("skipped");
    action["reason"] = json!("different");
    assert!(!blocked_action(409, &action));
    assert!(!diagnostic(200, &ok));
    for field in ["reason", "reasonCode", "connectivityStages"] {
        let mut bad = ok.clone();
        bad.as_object_mut().unwrap().remove(field);
        assert!(!diagnostic(409, &bad), "missing {field}");
    }
    for index in [2, 3, 6, 7] {
        let mut bad = ok.clone();
        bad["connectivityStages"][index]["status"] = json!("ok");
        assert!(!diagnostic(409, &bad));
    }
    let mut reason = ok.clone();
    reason["connectivityStages"][2]["reasonCode"] = json!("generation_drifted");
    assert!(!diagnostic(409, &reason));
    let mut bad = ok;
    bad["bindingToken"] = json!("unexpected");
    assert!(!diagnostic(409, &bad));
}

pub(super) async fn exercise(listener: &Listener, host: &mut Host) -> Value {
    let mut phone = listener.ready().await;
    let row = host.exchange("boundary");
    let sid = row["sid"].as_str().unwrap();
    let wid = original_window(listener, &row, "extra loopback").await;
    phone.pair(&listener.state).await;
    for rows in [phone.get("sessions").await, phone.first_event().await] {
        assert!(only_window(&rows, sid) == Some(&wid));
    }
    let query = format!("opencode/view?session_id={sid}&windowIdentity={wid}");
    peer(&row, false);
    let view = phone.get(&query).await;
    stages(&view, false);
    assert!(view["connectivityStages"][2]["reasonCode"] == "peer_matched_with_proxy_exempt");
    let body = restart::send_body(sid, &view, "act_r3_plain");
    let receipt = phone.action(&wid, &body, &view).await;
    assert!(
        receipt["state"] == "confirmed"
            && receipt["nativeId"] == client_message_id_of("act_r3_plain")
    );
    let sent = host.exchange("sent");
    assert!(sent == json!({"phase":"sent","users":1,"replies":1,"model":1,"otherMessages":0}));
    assert!(original_window(listener, &row, "confirmed").await == wid);
    let current = phone.get(&query).await;
    stages(&current, true);
    peer(&row, false);
    let denied = restart::send_body(sid, &current, "act_r3_extra_denied");
    assert!(host.exchange("hold") == json!({"held":true,"secondaryEmpty":true}));
    peer(&row, true);
    let response = phone
        .action_request(&wid, &denied, &current)
        .send()
        .await
        .ok()
        .expect("blocked action transport");
    let write_status = response.status().as_u16();
    let rejected = json_body(response).await;
    check_failure(write_status, &rejected, true);
    let rejection = json!({"status":write_status,"reasonCode":rejected["reasonCode"]});
    let response = phone
        .client
        .get(phone.api(&query))
        .header("cookie", &phone.cookie)
        .send()
        .await
        .ok()
        .expect("diagnostic transport");
    let status = response.status().as_u16();
    let fresh = json_body(response).await;
    peer(&row, true);
    let after = host.exchange("replay");
    assert!(after == json!({"phase":"replay","users":1,"replies":1,"model":1,"otherMessages":0}));
    check_failure(status, &fresh, false);
    let collected = host.finish_count(3);
    json!({"sent":sent,"afterDenied":after,"denied":rejection,"secondarySessions":0,"s3Exempt":true,"s3Blocked":true,
        "s4":"skipped","s7":"skipped","s8":"preflight_blocked","collected":collected,"installCollected":host.install_collected,"installObservation":host.install_observation})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "隔离原窗与两个自有回环服务，精确单例"]
async fn r3_product_lifecycle_extra_loopback() {
    restart::run(restart::Scenario::Boundary).await;
}
