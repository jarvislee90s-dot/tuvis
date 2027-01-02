use super::*;

fn projected(item: &Value, kind: &str, obj: &str) -> bool {
    if item["id"] != obj
        || !item["context_token"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    {
        return false;
    }
    if kind != "form" {
        return item["kind"] == "permission"
            && item["title"] == "tuvis-synthetic-choice synthetic-only"
            && item["decisions"] == json!(["once", "reject"])
            && item["savePatterns"] == json!([]);
    }
    let fields = &item["fields"];
    item["kind"] == "form"
        && item["title"] == "Synthetic group"
        && item["state"] == "unknown"
        && fields.as_array().is_some_and(|f| f.len() == 3)
        && [
            (
                "a",
                "First choice",
                "text",
                vec![("x", "First"), ("y", "Second")],
            ),
            (
                "b",
                "Ordered colors",
                "multi",
                vec![("green", "green"), ("orange", "orange"), ("blue", "blue")],
            ),
            ("c", "Free text", "text", vec![]),
        ]
        .into_iter()
        .enumerate()
        .all(|(i, (key, title, ty, options))| {
            let f = &fields[i];
            f["key"] == key
                && f["title"] == title
                && f["required"] == true
                && f["kind"]["kind"] == ty
                && f["kind"]["options"].as_array().is_some_and(|a| {
                    a.len() == options.len()
                        && a.iter()
                            .zip(options)
                            .all(|(v, (id, label))| v["value"] == id && v["label"] == label)
                })
        })
}

#[test]
fn r3_product_evidence_interaction_projection() {
    let mut v = json!({"kind":"permission","title":"tuvis-synthetic-choice synthetic-only","id":"one","context_token":"t","decisions":["once","reject"],"savePatterns":[]});
    assert!(projected(&v, "once", "one"));
    assert!(!projected(&v, "form", "one"));
    assert!(!projected(&v, "reject", "other"));
    v["decisions"] = json!(["once", "reject", "always"]);
    assert!(!projected(&v, "once", "one"));
}

fn empty_history(v: &Value, sid: &str) -> bool {
    v["sessionId"] == sid && v["complete"] == true && v["messages"] == json!([])
}

#[test]
fn r3_product_evidence_interaction_history() {
    let v = json!({"sessionId":"x","complete":true,"messages":[]});
    assert!(empty_history(&v, "x"));
    assert!(!empty_history(&v, "y"));
    for bad in [
        json!({"sessionId":"x","complete":false,"messages":[]}),
        json!({"sessionId":"x","messages":[]}),
        json!({"complete":true,"messages":[]}),
    ] {
        assert!(!empty_history(&bad, "x"));
    }
}

async fn inspect(
    scene: &Scene,
    phone: &Phone,
    phase: &str,
    kind: &str,
    obj: Option<&str>,
) -> Vec<Value> {
    let mut views = vec![];
    for i in [0, 1, 2] {
        let v = detail(scene, phone, phase, i).await;
        assert!(
            inbox_ok(&v)
                && controls::membership(&v["admissionEvidence"], i != 1)
                && v["operationDecisions"]["read_pending"]["allowed"] == true
                && [
                    "pendingUnavailable",
                    "formsUnavailable",
                    "permissionsUnavailable",
                    "messagesUnavailable"
                ]
                .iter()
                .all(|k| v.get(k).is_none())
                && empty_history(&v, &scene.ids[usize::from(i == 1)]),
            "{phase} read {i}"
        );
        if let Some(id) = obj.filter(|_| i != 1) {
            let gate = match kind {
                "form" => "answer_group",
                "once" => "permission_once",
                "reject" => "permission_reject",
                _ => unreachable!(),
            };
            assert!(
                v["operationDecisions"][gate]["allowed"] == true,
                "{phase} {gate} {i}"
            );
            assert!(
                v["pending"]
                    .as_array()
                    .is_some_and(|a| a.len() == 1 && projected(&a[0], kind, id)),
                "{phase} projection {i}"
            );
        } else {
            assert!(v["pending"] == json!([]), "{phase} empty {i}");
        }
        assert!(
            v["bindingToken"].as_str().is_some_and(|s| !s.is_empty())
                && views
                    .iter()
                    .all(|p: &Value| p["bindingToken"] != v["bindingToken"])
        );
        views.push(v);
    }
    views
}

fn submit(
    scene: &Scene,
    phone: &Phone,
    view: &Value,
    kind: &str,
    late: bool,
) -> reqwest::RequestBuilder {
    let i = if late { 2 } else { 0 };
    let id = if late {
        "act_r3_late"
    } else {
        "act_r3_primary"
    };
    let mut cmd = send_body(&scene.ids[0], view, id);
    let item = &view["pending"][0];
    cmd["operation"] = if kind == "form" {
        json!({"kind":"answer","formId":item["id"],"contextToken":item["context_token"],"answers":{
            "a":{"kind":"text","value":if late{"x"}else{"y"}},
            "b":{"kind":"multi","value":["blue","green"]},
            "c":{"kind":"text","value":"synthetic answer"}
        }})
    } else {
        let choice = if (kind == "once") ^ late {
            "once"
        } else {
            "reject"
        };
        json!({"kind":"decide","requestId":item["id"],"contextToken":item["context_token"],"decision":choice})
    };
    phone.action_request(&scene.members[i].key, &cmd, view)
}

pub(super) async fn turns(
    listener: &Listener,
    host: &mut Host,
    scene: &Scene,
    phone: &Phone,
    mut report: Value,
) -> Value {
    let kind = report["kind"].as_str().unwrap().to_owned();
    report["initial"] = frame(host, "initial", "initial", 0);
    let initial = inspect(scene, phone, "initial", &kind, None).await;
    let mut asked = frame(host, "asked", "asked", 0);
    let obj = asked["obj"]
        .take()
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap()
        .to_owned();
    report["asked"] = asked;
    let views = inspect(scene, phone, "asked", &kind, Some(&obj)).await;
    let same = |later: &[Value]| {
        initial
            .iter()
            .zip(later)
            .all(|(a, b)| a["bindingToken"] == b["bindingToken"])
    };
    assert!(same(&views));
    let receipt = read_response(
        submit(scene, phone, &views[0], &kind, false),
        "primary",
        &kind,
        0,
    )
    .await;
    assert!(
        receipt["actionId"] == "act_r3_primary"
            && receipt["state"] == "confirmed"
            && receipt["nativeId"] == obj,
        "primary not confirmed"
    );
    report["primary"] = json!({"status":200,"confirmed":1});
    for phase in ["done", "late"] {
        if phase == "late" {
            let r = submit(scene, phone, &views[2], &kind, true)
                .send()
                .await
                .ok()
                .expect("late transport");
            let status = r.status().as_u16();
            let v = json_body(r).await;
            let reason = if kind == "form" {
                "already_answered"
            } else {
                "already_settled"
            };
            let closed = status == 200
                && v["actionId"] == "act_r3_late"
                && v["state"] == "settled"
                && v["reasonCode"] == reason;
            let conflict = status == 409
                && v["reasonCode"] == "OC_ACTION_CONFLICT"
                && controls::failed_at_s8(&v, "claim_conflict");
            assert!(
                closed || conflict,
                "late HTTP {status} code={:?}",
                controls::safe_code(&v)
            );
            report["lateResult"] = json!({"status":status,"reason":v["reasonCode"]});
        }
        let mut evidence = frame(host, phase, phase, 0);
        assert!(evidence["obj"].take() == obj && evidence["events"] == json!([1, 0, 1]));
        report[phase] = evidence;
        assert!(same(&inspect(scene, phone, phase, &kind, None).await));
    }
    let (op, key) = if kind == "form" {
        ("answer", obj)
    } else {
        ("decide", format!("{obj}|{kind}"))
    };
    listener.state.store.with(|c|{
        let valid:bool=c.query_row("SELECT count(*)=1 AND min(action_id='act_r3_primary' AND session_id=?1 AND operation=?2 AND request_key=?3 AND native_id=?4 AND window_scope_revision IS NOT NULL) FROM opencode_native_actions WHERE state='confirmed'", rusqlite::params![scene.ids[0],op,key,receipt["nativeId"].as_str().unwrap()],|r|r.get(0)).unwrap();
        assert!(valid);
    });
    report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的隔离三窗合成问答单例"]
async fn r3_product_lifecycle_shared_form() {
    Box::pin(run("form")).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的隔离三窗惰性允许单例"]
async fn r3_product_lifecycle_shared_once() {
    Box::pin(run("once")).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的隔离三窗惰性拒绝单例"]
async fn r3_product_lifecycle_shared_reject() {
    Box::pin(run("reject")).await;
}
