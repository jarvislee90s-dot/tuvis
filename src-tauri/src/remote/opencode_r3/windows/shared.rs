mod browser;
mod fifo;
use super::super::restart::{reject, send_body};
use super::*;

fn inbox_ok(view: &Value) -> bool {
    view["operationDecisions"]["read_inbox"]["allowed"] == true
        && view["inboxUnavailable"].is_null()
        && view["inbox"].as_array().is_some_and(Vec::is_empty)
}

#[test]
fn r3_product_evidence_shared_inbox() {
    let mut v = json!({"operationDecisions":{"read_inbox":{"allowed":true}}});
    assert!(!inbox_ok(&v));
    v["inbox"] = json!({});
    assert!(!inbox_ok(&v));
    v["inbox"] = json!([]);
    assert!(inbox_ok(&v));
    v["inboxUnavailable"] = json!("OC_READ_BUSY");
    assert!(!inbox_ok(&v));
    v["inboxUnavailable"] = Value::Null;
    v["operationDecisions"]["read_inbox"]["allowed"] = json!(false);
    assert!(!inbox_ok(&v));
}

impl Scene {
    async fn shared_frame(
        &mut self,
        listener: &Listener,
        phone: &Phone,
        frame: Value,
        phase: &str,
        sent: bool,
        closed: bool,
    ) -> Value {
        assert!(
            frame["phase"] == phase
                && Process::read(&frame, "service", "serviceCreation") == self.service
        );
        assert!(frame["ids"] == json!(self.ids));
        let x = self.ids[0].as_str();
        let y = self.ids[1].as_str();
        let targets: &[(usize, &str)] = if closed {
            &[(1, y), (2, x)]
        } else if phase == "pair" {
            &[(0, x), (1, y)]
        } else {
            &[(0, x), (1, y), (2, x)]
        };
        let rows = frame["windows"].as_array().unwrap();
        assert_eq!(rows.len(), targets.len());
        let mut counts = vec![];
        for (&(i, sid), row) in targets.iter().zip(rows) {
            let process = Process::read(row, "tui", "creation");
            if i == self.members.len() {
                assert!(self.members.iter().all(|m| m.process.pid != process.pid));
                self.members.push(Member::observe(process, sid).await);
            }
            assert!(self.members[i].process == process);
            counts.push(if sent && sid == x { 3 } else { 0 });
        }
        self.a_alive = !closed;
        assert!(
            frame["counts"] == json!(counts)
                && frame["messages"] == json!([if sent { 3 } else { 0 }, 0])
                && frame["model"] == u8::from(sent)
        );
        let mut report = Box::pin(self.board(listener, phone, 0, &frame, targets)).await;
        report["windowMessages"] = json!(counts);
        report["model"] = frame["model"].clone();
        report
    }
    async fn detail(&self, phone: &Phone, i: usize) -> Value {
        phone
            .get(&format!(
                "opencode/view?session_id={}&windowIdentity={}",
                self.ids[usize::from(i == 1)],
                self.members[i].key
            ))
            .await
    }
}

async fn upload(phone: &Phone, scene: &Scene, view: &Value, kind: &str) -> Value {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let bytes=match kind{
        "txt"=>b"R3_ATTACHMENT_01".to_vec(),
        "png"=>base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR4nGMAAQAABQABDQottAAAAABJRU5ErkJggg==").unwrap(),
        _=>unreachable!()
    };
    let board = phone.get("sessions").await;
    let name = format!("r3.{kind}");
    let req = phone
        .client
        .post(phone.api("session-attachment"))
        .query(&[
            ("session_id", scene.ids[0].as_str()),
            ("name", &name),
            ("agent_type", "opencode"),
            ("expected_host_id", board["hostId"].as_str().unwrap()),
            ("interaction_route", "opencode_native"),
            ("windowIdentity", &scene.members[0].key),
        ])
        .header("cookie", &phone.cookie)
        .header("content-type", "application/octet-stream")
        .header(
            "x-opencode-expected-binding",
            view["bindingToken"].as_str().unwrap(),
        )
        .header(
            "x-opencode-capability-revision",
            view["capabilityRevision"].as_str().unwrap(),
        )
        .body(bytes.clone());
    let result = json_body(checked(req, 200).await).await;
    assert!(
        result["size"] == bytes.len()
            && result["sha256"]
                == Sha256::digest(&bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
    );
    assert!(
        result["objectId"].as_str().is_some_and(|s| !s.is_empty())
            && result["objectId"] != result["path"]
    );
    result
}

async fn exercise_shared(listener: &Listener, host: &mut Host, kind: &str) -> Value {
    let mut phone = listener.ready().await;
    let first = host.exchange(kind);
    let mut scene = Scene {
        service: Process::read(&first, "service", "serviceCreation"),
        members: vec![],
        ids: serde_json::from_value(first["ids"].clone()).unwrap(),
        a_alive: true,
    };
    assert!(scene.ids[0] != scene.ids[1]);
    phone.pair(&listener.state).await;
    let mut report = json!({"kind":kind,"paired":1});
    report["pair"] =
        Box::pin(scene.shared_frame(listener, &phone, first, "pair", false, false)).await;
    let old = scene.detail(&phone, 0).await;
    stages(&old, false);
    assert!(old["admissionEvidence"]["sharedSession"] != true);
    let sid = scene.ids[0].clone();
    let wid = scene.members[0].key.clone();
    let frozen = send_body(&sid, &old, "act_r3_join_old");
    macro_rules! sample {
        ($phase:literal,$sent:literal,$closed:literal) => {
            report[$phase] = Box::pin(scene.shared_frame(
                listener,
                &phone,
                host.exchange($phase),
                $phase,
                $sent,
                $closed,
            ))
            .await;
        };
    }
    sample!("join", false, false);
    if kind == "browser" {
        return Box::pin(browser::exercise(
            listener, host, &mut scene, &phone, report,
        ))
        .await;
    }
    if matches!(
        kind,
        "fifo" | "controls" | "rebind" | "modes" | "stop" | "form" | "once" | "reject"
    ) {
        return Box::pin(fifo::exercise(listener, host, &scene, &phone, report)).await;
    }
    let shared = scene.detail(&phone, 0).await;
    assert!(
        shared["bindingToken"] == old["bindingToken"]
            && shared["capabilityRevision"] != old["capabilityRevision"]
    );
    assert!(shared["admissionEvidence"]["sharedSession"] == true);
    report["staleDenied"] = reject(&phone, &wid, &frozen, &old, "OC_BINDING_STALE").await;
    sample!("stale", false, false);
    let b = scene.detail(&phone, 2).await;
    let c = scene.detail(&phone, 1).await;
    let a = scene.detail(&phone, 0).await;
    for v in [&a, &b, &c] {
        assert!(
            v["attributionTrack"] == "physical_v2"
                && v["operationDecisions"]["send"]["allowed"] == true
        );
        assert!(inbox_ok(v), "initial ReadInbox");
    }
    assert!(
        a["admissionEvidence"]["sharedSession"] == true
            && b["admissionEvidence"]["sharedSession"] == true
            && c["admissionEvidence"]["sharedSession"] != true
    );
    assert!(
        a["bindingToken"] != b["bindingToken"]
            && a["capabilityRevision"] != b["capabilityRevision"]
    );
    let action = format!("act_r3_{kind}");
    let mut body = send_body(&sid, &a, &action);
    if kind != "plain" {
        let object = Box::pin(upload(&phone, &scene, &a, kind)).await;
        body["operation"]["attachmentPaths"] = json!([object["objectId"]]);
        report["uploadedBytes"] = object["size"].clone();
    }
    sample!("upload", false, false);
    let mid = client_message_id_of(&action);
    for phase in ["sent", "replay"] {
        let current = scene.detail(&phone, 0).await;
        assert!(
            current["bindingToken"] == a["bindingToken"]
                && current["admissionEvidence"]["sharedSession"] == true
        );
        if phase == "sent" {
            assert!(current["capabilityRevision"] == a["capabilityRevision"]);
        }
        // 只在原请求已确认后改变查询提示，正文与身份仍属 A。
        let query_window = if kind == "plain" && phase == "replay" {
            &scene.members[2].key
        } else {
            &wid
        };
        let receipt = phone.action(query_window, &body, &current).await;
        assert!(
            receipt["state"] == "confirmed" && receipt["nativeId"] == mid,
            "unconfirmed, stop"
        );
        report[phase] = Box::pin(scene.shared_frame(
            listener,
            &phone,
            host.exchange(phase),
            phase,
            true,
            false,
        ))
        .await;
        let original = scene.detail(&phone, 0).await;
        stages(&original, true);
        if kind == "plain" {
            let sibling = scene.detail(&phone, 2).await;
            let observer = scene.detail(&phone, 1).await;
            stages(&sibling, false);
            stages(&observer, false);
            report["s8"][phase] = json!({
                "a":original["connectivityStages"][7]["reasonCode"],
                "b":sibling["connectivityStages"][7]["status"],
                "c":observer["connectivityStages"][7]["status"]
            });
        }
    }
    for i in 0..3 {
        assert!(
            inbox_ok(&scene.detail(&phone, i).await),
            "final ReadInbox {i}"
        );
    }
    sample!("inbox", true, false);
    let last = scene.detail(&phone, 0).await;
    let closed = send_body(&sid, &last, "act_r3_departed");
    sample!("close", true, true);
    report["closedDenied"] = reject(&phone, &wid, &closed, &last, "OC_GENERATION_MISMATCH").await;
    sample!("departed", true, true);
    assert_eq!(
        super::super::super::remote_revoke_all_devices()
            .ok()
            .unwrap(),
        1
    );
    let res = checked(
        phone
            .client
            .get(phone.api("pair/status"))
            .header("cookie", &phone.cookie),
        403,
    )
    .await;
    assert!(denial(403, &json_body(res).await, "pairing_invalid"));
    let final_frame = host.exchange("revoked");
    assert!(
        final_frame["messages"] == json!([3, 0])
            && final_frame["counts"] == json!([0, 3])
            && final_frame["model"] == 1
    );
    scene.check(0);
    report["revoked"] = json!(1);
    report["ownedCollected"] = host.finish_count(4);
    report["installCollected"] = json!(host.install_collected);
    report["installObservation"] = json!(host.install_observation);
    report
}

async fn run(kind: &str) {
    use futures::FutureExt;
    let root = preflight();
    let mut host = Host::launch();
    assert!(host.exchange("")["prepared"] == true);
    let state = Box::pin(initialize(&root)).await;
    let listener = Listener::start(state);
    let result =
        std::panic::AssertUnwindSafe(Box::pin(exercise_shared(&listener, &mut host, kind)))
            .catch_unwind()
            .await;
    *R3_SCAN_PIDS.lock().unwrap() = Some(vec![]);
    let cleanup = listener.state.store.with(pairing::device_count) == 0
        || super::super::super::remote_revoke_all_devices().is_ok();
    drop(host);
    listener.stop().await;
    assert!(cleanup);
    let report = result.unwrap_or_else(|err| std::panic::resume_unwind(err));
    std::fs::write(root.join(".r3-proof.json"), report.to_string()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的隔离三窗文字单例"]
async fn r3_product_lifecycle_shared_plain() {
    Box::pin(run("plain")).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的隔离三窗文本附件单例"]
async fn r3_product_lifecycle_shared_txt() {
    Box::pin(run("txt")).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的隔离三窗 PNG 单例"]
async fn r3_product_lifecycle_shared_png() {
    Box::pin(run("png")).await;
}
