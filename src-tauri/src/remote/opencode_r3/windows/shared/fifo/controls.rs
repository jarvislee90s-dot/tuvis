use super::*;

pub(super) fn list(out: &Value, paused: bool, expected: Option<(&str, &str)>) -> bool {
    if out["paused"] != paused || !out["revision"].is_u64() || out["legacyItems"] != json!([]) {
        return false;
    }
    let Some(items) = out["items"].as_array() else {
        return false;
    };
    let mut rows = items.iter().filter(|r| r["state"] == "queued");
    match (expected, rows.next(), rows.next()) {
        (None, None, None) => true,
        (Some((id, text)), Some(row), None) => {
            row["actionId"] == id
                && row["text"] == text
                && row["owner"] == "tuvis"
                && row["attachmentCount"] == 0
                && row["rowRevision"].as_str().is_some_and(|s| !s.is_empty())
        }
        _ => false,
    }
}

#[test]
fn r3_product_evidence_controls_list() {
    let mut out = json!({"paused":true,"revision":1,"legacyItems":[],"items":[{"actionId":B,"text":A,"state":"queued","owner":"tuvis","rowRevision":"valid","attachmentCount":0}]});
    assert!(list(&out, true, Some((B, A))));
    assert!(!list(&out, true, Some((A, A))));
    assert!(!list(&out, true, Some((B, B))));
    assert!(!list(&out, false, Some((B, A))));
    assert!(!list(&out, true, None));
    for key in ["legacyItems", "revision", "items", "paused"] {
        let saved = out[key].take();
        assert!(!list(&out, true, Some((B, A))));
        out[key] = saved;
    }
    out["legacyItems"] = json!([{}]);
    assert!(!list(&out, true, Some((B, A))));
}

const EDIT: &str = "act_r3_edit";
const NEW: &str = "act_r3_rebind";
const BLOCKED: &str = "OC_GATE_SEMANTICS_UNPROVEN";
const STALE: &str = "OC_BINDING_STALE";

struct Controls<'a> {
    target: usize,
    listener: &'a Listener,
    scene: &'a Scene,
    phone: &'a Phone,
    host: &'a mut Host,
    report: Value,
    view: Value,
    out: Value,
}

pub(super) fn safe_code(v: &Value) -> Option<&str> {
    v["reasonCode"].as_str().filter(|s| {
        s.starts_with("OC_")
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
    })
}

// 已核实的共享会话只允许指定操作，PromoteInbox 先被逐窗归属门挡住。
// 独立 C 满足归属，继续由 D24 禁用。两种诊断不得互换。
fn promotion_denied(d: &Value, shared: bool) -> bool {
    d["allowed"] == false
        && d["compatibility"] == "unknown"
        && d["reasonCode"]
            == if shared {
                "OC_INSTANCE_OWNERSHIP_UNVERIFIED"
            } else {
                BLOCKED
            }
}

#[test]
fn r3_product_evidence_controls_promotion() {
    for shared in [true, false] {
        let mut d = json!({"allowed":false,"compatibility":"unknown","reasonCode":if shared{"OC_INSTANCE_OWNERSHIP_UNVERIFIED"}else{BLOCKED}});
        assert!(promotion_denied(&d, shared));
        assert!(!promotion_denied(&d, !shared));
        d["compatibility"] = json!("supported");
        assert!(!promotion_denied(&d, shared));
        d["compatibility"] = json!("unknown");
        d["allowed"] = json!(true);
        assert!(!promotion_denied(&d, shared));
    }
}

pub(super) fn membership(evidence: &Value, shared: bool) -> bool {
    evidence["version"] == 1
        && if shared {
            evidence["sharedSession"] == true
        } else {
            evidence.get("sharedSession").is_none()
        }
}

#[test]
fn r3_product_evidence_controls_membership() {
    let single = json!({"version":1});
    let shared = json!({"version":1,"sharedSession":true});
    assert!(membership(&single, false) && membership(&shared, true));
    assert!(!membership(&single, true) && !membership(&shared, false));
    assert!(!membership(&Value::Null, false));
    assert!(!membership(
        &json!({"version":1,"sharedSession":null}),
        false
    ));
}

fn queued_baseline(view: &Value) -> bool {
    view["connectivityStages"].as_array().is_some_and(|stages| {
        stages.len() == 8
            && stages
                .iter()
                .enumerate()
                .all(|(i, s)| s["id"] == format!("S{}", i + 1))
            && stages[7]["key"] == "action_pipeline"
            && stages[7]["status"] == "pending"
            && stages[7]["reasonCode"] == "queued_busy"
    })
}

#[test]
fn r3_product_evidence_s8_queued_baseline() {
    let stages: Vec<_> = (1..=8).map(|i| json!({"id":format!("S{i}")})).collect();
    let mut good = json!({"connectivityStages": stages});
    good["connectivityStages"][7] = json!({
        "id":"S8","key":"action_pipeline","status":"pending","reasonCode":"queued_busy"
    });
    assert!(queued_baseline(&good));
    assert!(!queued_baseline(&json!({})));
    for (index, key, value) in [
        (7, "status", "idle"),
        (7, "status", "ok"),
        (7, "reasonCode", "confirmed"),
        (7, "id", "S7"),
        (7, "key", "observer"),
        (2, "id", "S4"),
    ] {
        let mut bad = good.clone();
        bad["connectivityStages"][index][key] = json!(value);
        assert!(!queued_baseline(&bad), "{index} {key} {value}");
        bad["connectivityStages"][index]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(!queued_baseline(&bad));
    }
    good["connectivityStages"].as_array_mut().unwrap().pop();
    assert!(!queued_baseline(&good));
}

fn rejection_stage(phase: &str) -> &'static str {
    match phase {
        "blocked" => "claim_conflict",
        "priority" | "implicit" | "steer" => "d24_blocked",
        "sharedRebind" | "promote" | "missing" => "preflight_blocked",
        _ => panic!("unknown rejection phase"),
    }
}

pub(super) fn failed_at_s8(v: &Value, reason: &str) -> bool {
    v["connectivityStages"].as_array().is_some_and(|stages| {
        stages.len() == 8
            && stages
                .iter()
                .enumerate()
                .all(|(i, s)| s["id"] == format!("S{}", i + 1))
            && stages[7]["status"] == "fail"
            && stages[7]["reasonCode"] == reason
    })
}

impl Controls<'_> {
    async fn inspect(
        &mut self,
        phase: &str,
        paused: bool,
        pending: Option<(&str, &str)>,
        calls: u64,
    ) {
        // first / done 会放行对应回合，必须先让原生记录收敛再取本机列表。
        let proof = (phase != "initial").then(|| frame(self.host, phase, phase, calls));
        for i in [self.target, 2, 1 - self.target] {
            let v = detail(self.scene, self.phone, phase, i).await;
            assert!(inbox_ok(&v), "{phase} inbox {i}");
            assert!(
                membership(&v["admissionEvidence"], i != 1),
                "{phase} membership {i}"
            );
            let decisions = &v["operationDecisions"];
            let rebind = &decisions["rebind_outbox"];
            assert!(
                rebind["compatibility"] == "supported"
                    && rebind["allowed"] == (i == 1)
                    && if i == 1 {
                        rebind["reasonCode"].is_null()
                    } else {
                        rebind["reasonCode"] == "OC_INSTANCE_OWNERSHIP_UNVERIFIED"
                    },
                "{phase} window {i} rebind allowed={:?} code={:?}",
                rebind["allowed"].as_bool(),
                safe_code(rebind)
            );
            let promote = &decisions["promote_inbox"];
            assert!(
                promotion_denied(promote, i != 1),
                "{phase} window {i} promote allowed={:?} code={:?}",
                promote["allowed"].as_bool(),
                safe_code(promote)
            );
            for key in ["steer", "prioritize_outbox"] {
                let decision = &decisions[key];
                assert!(
                    decision["allowed"] == false
                        && matches!(
                            decision["compatibility"].as_str(),
                            Some("unknown" | "unsupported")
                        ),
                    "{phase} window {i} {key} code={:?}",
                    safe_code(decision)
                );
            }
            if self.target == 0 && i == 2 && matches!(phase, "draft" | "blocked") {
                stages(&v, false);
                self.report["claimS8"][phase]["sibling"] =
                    v["connectivityStages"][7]["status"].clone();
            }
            let out = outbox(self.scene, self.phone, phase, i, &v).await;
            assert!(out["sessionId"] == self.scene.ids[usize::from(i == 1)]);
            if i == self.target {
                assert!(list(&out, paused, pending), "{phase} original queue");
                if !self.view.is_null() {
                    assert!(
                        self.view["bindingToken"] == v["bindingToken"],
                        "{phase} binding"
                    );
                }
                self.view = v;
                self.out = out;
            } else {
                assert!(
                    list(&out, false, None) && out["items"] == json!([]),
                    "{phase} sibling queue {i}"
                );
                assert!(
                    self.view["bindingToken"] != v["bindingToken"]
                        && self.view["capabilityRevision"] != v["capabilityRevision"]
                );
            }
        }
        self.scene.check(0);
        assert!(
            self.listener.state.opencode_native.windows_bound_ready() == Some(self.listener.token)
        );
        if let Some(mut proof) = proof {
            proof["paused"] = json!(paused);
            proof["queued"] = json!(usize::from(pending.is_some()));
            proof["legacy"] = json!(0);
            proof["inbox"] = json!([0, 0, 0]);
            self.report[phase] = proof;
        }
    }

    fn row(&self, id: &str) -> &Value {
        self.out["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["actionId"] == id)
            .expect("original row")
    }

    fn request(&self, id: &str, op: Value) -> reqwest::RequestBuilder {
        let mut cmd = send_body(&self.scene.ids[self.target], &self.view, id);
        cmd["operation"] = op;
        let mut req =
            self.phone
                .action_request(&self.scene.members[self.target].key, &cmd, &self.view);
        if let Some(target) = cmd["operation"]["targetActionId"]
            .as_str()
            .filter(|id| *id == A || *id == B)
        {
            req = req.header(
                "x-opencode-outbox-row-revision",
                self.row(target)["rowRevision"].as_str().unwrap(),
            );
        }
        if cmd["operation"]["kind"] == "prioritize_outbox"
            && cmd["operation"]["expectedState"] != "idle"
        {
            req = req.header(
                "x-opencode-object-revision",
                self.view["objectRevision"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .expect("busy turn revision"),
            );
        }
        req
    }

    async fn post(&self, id: &str, op: Value, state: &str) {
        let r = read_response(self.request(id, op), "controls", state, self.target).await;
        assert!(
            r["actionId"] == id && r["state"] == state,
            "expected {state}"
        );
        if state == "confirmed" {
            assert!(r["nativeId"] == client_message_id_of(id));
        }
    }

    async fn pause(&self, id: &str, paused: bool) {
        self.post(id,json!({"kind":"set_outbox_paused","paused":paused,"expectedRevision":self.out["revision"]}),"settled").await;
    }

    async fn refused(&mut self, phase: &str, op: Value, code: &str, reason: Option<&str>) {
        let id = format!("act_r3_reject_{phase}");
        let r = self
            .request(&id, op)
            .send()
            .await
            .ok()
            .expect("reject transport");
        let status = r.status().as_u16();
        let v = json_body(r).await;
        assert!(
            status == 409 && v["reasonCode"] == code && v["error"] == code,
            "{phase} expected {code}, HTTP {status} code={:?}",
            safe_code(&v)
        );
        if let Some(reason) = reason {
            assert!(v["reason"] == reason, "{phase} reject location");
        }
        assert!(failed_at_s8(&v, rejection_stage(phase)), "{phase} S8");
        let stages = v["connectivityStages"].as_array().unwrap();
        if matches!(phase, "promote" | "missing") {
            assert!(stages[..7].iter().all(|s| s["status"] == "skipped"));
        }
        let stage = stages[7]["reasonCode"].as_str();
        if phase == "sharedRebind" {
            self.listener.state.store.with(|c|{
                let valid:bool=c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM opencode_native_rejections WHERE action_id=?1 AND reason_code=?2)
                     AND NOT EXISTS(SELECT 1 FROM opencode_native_actions WHERE action_id=?1)
                     AND NOT EXISTS(SELECT 1 FROM opencode_rebind_evidence)
                     AND EXISTS(SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
                                WHERE a.action_id=?3 AND a.state='queued' AND a.native_id IS NULL AND o.command_json IS NOT NULL AND o.dispatch_seq_v1 IS NULL)",
                    [&id[..],code,B],|r|r.get(0)).unwrap();
                assert!(valid);
            });
        } else if phase != "blocked" {
            self.listener.state.store.with(|c| {
                let n: i64 = c
                    .query_row(
                        "SELECT (SELECT COUNT(*) FROM opencode_native_actions WHERE action_id=?1) + (SELECT COUNT(*) FROM opencode_native_action_timings WHERE action_id=?1)",
                        [&id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(n, 0);
            });
        }
        self.report["rejections"][phase] =
            json!({"status":status,"reasonCode":code,"d24":stage==Some("d24_blocked"),"s8":stage});
    }

    fn withdrawn(&self, id: &str) {
        let r = self.row(id);
        assert!(
            r["state"] == "not_sent"
                && r["reasonCode"] == "outbox_retracted"
                && r["text"].is_null()
        );
        self.listener.state.store.with(|c|{
            let ok:bool=c.query_row("SELECT o.command_json IS NULL AND o.dispatch_seq_v1 IS NULL AND a.native_id IS NULL AND a.state='not_sent' AND a.reason_code='outbox_retracted' FROM opencode_native_actions a JOIN opencode_outbox o USING(action_id,session_id) WHERE a.action_id=?1",[id],|r|r.get(0)).unwrap();
            assert!(ok);
        });
    }

    async fn draft(&mut self) {
        self.inspect("initial", false, None, 0).await;
        stages(&self.view, false);
        self.pause("act_r3_pause", true).await;
        self.inspect("paused", true, None, 0).await;
        self.post(
            A,
            body(self.scene, &self.view, A)["operation"].take(),
            "queued",
        )
        .await;
        self.inspect("draft", true, Some((A, A)), 0).await;
        assert!(queued_baseline(&self.view), "paused draft S8");
        self.report["claimS8"]["draft"]["original"] =
            self.view["connectivityStages"][7]["reasonCode"].clone();
        let text = self.row(A)["text"].as_str().unwrap().to_owned();
        self.refused(
            "blocked",
            json!({"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}),
            "OC_ACTION_CONFLICT",
            Some("native action conflicts with a live one"),
        )
        .await;
        self.inspect("blocked", true, Some((A, A)), 0).await;
        assert!(
            failed_at_s8(&self.view, "claim_conflict"),
            "blocked view S8"
        );
        self.report["claimS8"]["blocked"]["original"] =
            self.view["connectivityStages"][7]["reasonCode"].clone();
        self.post(
            "act_r3_retract",
            json!({"kind":"retract_outbox","targetActionId":A}),
            "settled",
        )
        .await;
        self.inspect("retracted", true, None, 0).await;
        self.withdrawn(A);
        self.pause("act_r3_resume", false).await;
        self.inspect("resumed", false, None, 0).await;
        let mut edit = body(self.scene, &self.view, EDIT)["operation"].take();
        edit["text"] = json!(format!("{text}_edited"));
        self.post(EDIT, edit, "confirmed").await;
        self.inspect("busy", false, None, 1).await;
    }

    async fn negatives(&mut self) {
        self.pause("act_r3_hold", true).await;
        self.post(
            B,
            body(self.scene, &self.view, B)["operation"].take(),
            "queued",
        )
        .await;
        self.inspect("pending", true, Some((B, B)), 1).await;
        assert!(queued_baseline(&self.view), "original queue S8");
        let prior = self.view["connectivityStages"][7].clone();
        self.report["pending"]["initialS8"] = json!({
            "id": prior["id"], "key": prior["key"],
            "status": prior["status"], "reasonCode": prior["reasonCode"]
        });
        let turn = self.view["objectRevision"].clone();
        let mut steer = body(self.scene, &self.view, "act_r3_reject_steer")["operation"].take();
        steer["delivery"] = json!("steer");
        for (phase, op, code, reason) in [
            (
                "promote",
                json!({"kind":"promote_inbox","itemId":"msg_nonexistent"}),
                STALE,
                Some("the native inbox item revision changed"),
            ),
            (
                "missing",
                json!({"kind":"prioritize_outbox","targetActionId":"act_r3_missing","expectedState":"busy"}),
                STALE,
                Some("the outbox row revision changed"),
            ),
            (
                "priority",
                json!({"kind":"prioritize_outbox","targetActionId":B,"expectedState":"busy"}),
                BLOCKED,
                None,
            ),
            (
                "implicit",
                json!({"kind":"prioritize_outbox","targetActionId":B}),
                BLOCKED,
                None,
            ),
            ("steer", steer, BLOCKED, None),
        ] {
            self.refused(phase, op, code, reason).await;
            self.inspect(phase, true, Some((B, B)), 1).await;
            assert!(self.view["objectRevision"] == turn);
            if matches!(phase, "promote" | "missing") {
                assert_eq!(self.view["connectivityStages"][7], prior);
                self.report["rejections"][phase]["viewUnchanged"] =
                    json!(self.view["connectivityStages"][7] == prior);
            } else {
                assert!(
                    failed_at_s8(&self.view, rejection_stage(phase)),
                    "{phase} view S8"
                );
            }
        }
    }
}

pub(super) async fn turns(
    listener: &Listener,
    host: &mut Host,
    scene: &Scene,
    phone: &Phone,
    report: Value,
) -> Value {
    let target = usize::from(report["kind"] == "rebind");
    let mut c = Controls {
        target,
        listener,
        host,
        scene,
        phone,
        report,
        view: Value::Null,
        out: Value::Null,
    };
    if target == 1 {
        Box::pin(single(&mut c)).await;
        return c.report;
    }
    Box::pin(c.draft()).await;
    Box::pin(c.negatives()).await;
    c.refused(
        "sharedRebind",
        json!({"kind":"rebind_outbox","targetActionId":B}),
        BLOCKED,
        None,
    )
    .await;
    c.inspect("sharedRebind", true, Some((B, B)), 1).await;
    assert!(failed_at_s8(&c.view, "preflight_blocked"));
    c.pause("act_r3_release", false).await;
    c.inspect("released", false, Some((B, B)), 1).await;
    c.inspect("first", false, None, 2).await;
    c.inspect("done", false, None, 2).await;
    c.withdrawn(A);
    listener.state.store.with(|conn|{
        let valid:bool=conn.query_row("SELECT COUNT(*)=2 AND COUNT(DISTINCT a.device_id)=1 AND COUNT(DISTINCT x.scope)=1 AND COUNT(DISTINCT x.route_version)=1 AND COUNT(DISTINCT o.dispatch_seq_v1)=2 FROM opencode_native_actions a JOIN opencode_outbox o USING(action_id,session_id) JOIN opencode_windows_queue_actions x USING(action_id) WHERE a.session_id=?1 AND a.state='confirmed' AND o.frozen_scope=x.scope AND o.frozen_route_version=x.route_version AND ((a.action_id=?2 AND a.native_id=?3) OR (a.action_id=?4 AND a.native_id=?5))",rusqlite::params![scene.ids[0],EDIT,client_message_id_of(EDIT),B,client_message_id_of(B)],|r|r.get(0)).unwrap();
        assert!(valid);
    });
    c.report["confirmed"] = json!(2);
    c.report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的隔离三窗本地队列控制单例"]
async fn r3_product_lifecycle_shared_controls() {
    Box::pin(run("controls")).await;
}

async fn single(c: &mut Controls<'_>) {
    c.inspect("initial", false, None, 0).await;
    stages(&c.view, false);
    c.pause("act_r3_hold", true).await;
    c.inspect("paused", true, None, 0).await;
    let mut send = send_body(&c.scene.ids[1], &c.view, B);
    send["operation"]["text"] = json!(B);
    c.post(B, send["operation"].take(), "queued").await;
    c.inspect("draft", true, Some((B, B)), 0).await;
    c.post(
        NEW,
        json!({"kind":"rebind_outbox","targetActionId":B}),
        "queued",
    )
    .await;
    c.inspect("rebound", true, Some((NEW, B)), 0).await;
    c.withdrawn(B);
    // 一次只读快照核对重绑伴表、撤旧、同属主原窗同代和新行冻结正文。
    c.listener.state.store.with(|conn| {
        let valid:bool=conn.query_row(
            "SELECT old.state='not_sent' AND old.reason_code='outbox_retracted'
             AND src.command_json IS NULL AND src.dispatch_seq_v1 IS NULL
             AND replacement.state='queued' AND dst.dispatch_seq_v1 IS NULL
             AND dst.command_json=e.queued_frozen_json AND length(e.source_frozen_json)>0
             AND src.frozen_scope=dst.frozen_scope AND src.frozen_route_version=dst.frozen_route_version
             AND src.upstream_v1=dst.upstream_v1 AND old.device_id=replacement.device_id
             AND old.session_id=replacement.session_id
             FROM opencode_rebind_evidence e
             JOIN opencode_native_actions old ON old.action_id=e.source_action_id
             JOIN opencode_native_actions replacement ON replacement.action_id=e.rebind_action_id
             JOIN opencode_outbox src ON src.action_id=old.action_id
             JOIN opencode_outbox dst ON dst.action_id=replacement.action_id
             WHERE e.source_action_id=?1 AND e.rebind_action_id=?2",
            [B,NEW], |r|r.get(0)).unwrap();
        assert!(valid);
    });
    c.report["rebound"]["originalRetracted"] = json!(true);

    c.pause("act_r3_release", false).await;
    c.inspect("busy", false, None, 1).await;
    c.inspect("done", false, None, 1).await;
    c.withdrawn(B);
    c.listener.state.store.with(|conn| {
        let valid: bool = conn
            .query_row(
                "SELECT a.state='confirmed' AND a.native_id=?2 AND o.dispatch_seq_v1 IS NOT NULL
             AND o.command_json IS NULL AND a.session_id=?3
             FROM opencode_native_actions a JOIN opencode_outbox o USING(action_id,session_id)
             WHERE a.action_id=?1",
                rusqlite::params![NEW, client_message_id_of(NEW), c.scene.ids[1]],
                |r| r.get(0),
            )
            .unwrap();
        assert!(valid);
    });
    c.report["confirmed"] = json!(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的三窗中独立会话原窗重绑单例"]
async fn r3_product_lifecycle_single_rebind() {
    Box::pin(run("rebind")).await;
}

#[test]
fn r3_product_evidence_s8_conflict() {
    let stages: Vec<_> = (1..=8)
        .map(|i| json!({"id":format!("S{i}"),"status":if i==8{"fail"}else{"pass"}}))
        .collect();
    let mut v = json!({"connectivityStages":stages});
    v["connectivityStages"][7]["reasonCode"] = json!("claim_conflict");
    assert!(failed_at_s8(&v, "claim_conflict"));
    assert!(!failed_at_s8(&v, "d24_blocked"));
    v["connectivityStages"][7]["reasonCode"] = json!("d24_blocked");
    assert!(failed_at_s8(&v, rejection_stage("steer")));
    assert!(!failed_at_s8(&v, rejection_stage("sharedRebind")));
    v["connectivityStages"][7]["reasonCode"] = json!("claim_conflict");
    for (i, key, value) in [(7, "status", "pass"), (7, "id", "S7"), (2, "id", "S1")] {
        let mut bad = v.clone();
        bad["connectivityStages"][i][key] = json!(value);
        assert!(!failed_at_s8(&bad, "claim_conflict"));
    }
}
