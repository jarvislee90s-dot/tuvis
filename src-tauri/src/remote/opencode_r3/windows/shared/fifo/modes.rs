use super::*;

fn configured(v: &Value, agent: Option<&str>) -> bool {
    v["unspecified"] == agent.is_none()
        && v.get("current") == Some(&json!(agent))
        && v["options"].as_array().is_some_and(|options| {
            ["plan", "build"]
                .iter()
                .all(|a| options.iter().filter(|o| o["id"] == *a).count() == 1)
        })
}

#[test]
fn r3_product_evidence_agent_options() {
    let mut v = json!({"unspecified":true,"current":null,"options":[{"id":"plan"},{"id":"build"}]});
    assert!(configured(&v, None));
    assert!(!configured(&v, Some("build")));
    v.as_object_mut().unwrap().remove("current");
    assert!(!configured(&v, None));
    v["current"] = json!("plan");
    assert!(!configured(&v, Some("plan")));
    v["unspecified"] = json!(false);
    assert!(configured(&v, Some("plan")));
    v["options"][1]["id"] = json!("plan");
    assert!(!configured(&v, Some("plan")));
}

async fn inspect(
    scene: &Scene,
    phone: &Phone,
    phase: &str,
    agent: Option<&str>,
    pending: bool,
) -> (Value, Value) {
    let mut original = None;
    for i in [0, 2, 1] {
        let sid = &scene.ids[usize::from(i == 1)];
        let v = detail(scene, phone, phase, i).await;
        assert!(
            inbox_ok(&v) && controls::membership(&v["admissionEvidence"], i != 1),
            "{phase} inbox or membership {i}"
        );
        assert!(
            runtime_matches(phase, i, &v["runtimeState"]),
            "{phase} runtime {i}"
        );
        let initial = phase == "plan" && i != 1;
        assert!(
            if initial {
                v.get("initialModeOnly") == Some(&Value::Bool(true))
            } else {
                v.get("initialModeOnly").is_none()
            },
            "{phase} initial mode scope {i}"
        );
        let out = outbox(scene, phone, phase, i, &v).await;
        assert!(
            out["sessionId"] == *sid
                && controls::list(&out, false, (i == 0 && pending).then_some((A, A))),
            "{phase} queue {i}"
        );
        if i != 0 {
            assert!(out["items"] == json!([]));
        }
        let path = format!(
            "opencode/agents?session_id={sid}&windowIdentity={}",
            scene.members[i].key
        );
        let req = phone
            .client
            .get(phone.api(&path))
            .header("cookie", &phone.cookie)
            .header(
                "x-opencode-expected-binding",
                v["bindingToken"].as_str().unwrap(),
            );
        let agents = read_response(req, phase, "agents", i).await;
        assert!(
            configured(&agents, if i == 1 { None } else { agent }),
            "{phase} agent {i}"
        );
        if i == 0 {
            original = Some((v, out));
        } else {
            let first: &(Value, Value) = original.as_ref().unwrap();
            assert!(v["bindingToken"] != first.0["bindingToken"]);
        }
    }
    original.unwrap()
}

async fn send(scene: &Scene, phone: &Phone, v: &Value, id: &str, queued: bool) {
    assert!(v["operationDecisions"]["send"]["allowed"] == true);
    let receipt = read_response(
        phone.action_request(&scene.members[0].key, &body(scene, v, id), v),
        "turn",
        "send",
        0,
    )
    .await;
    assert!(receipt["actionId"] == id);
    if queued {
        assert!(receipt["state"] == "queued" && receipt["nativeId"].is_null());
    } else {
        assert!(receipt["state"] == "confirmed" && receipt["nativeId"] == client_message_id_of(id));
    }
}

pub(super) async fn turns(
    listener: &Listener,
    host: &mut Host,
    scene: &Scene,
    phone: &Phone,
    mut report: Value,
) -> Value {
    if report["kind"] == "stop" {
        return Box::pin(stop(listener, host, scene, phone, report)).await;
    }
    report["initial"] = frame(host, "initial", "initial", 0);
    let (mut view, _) = inspect(scene, phone, "initial", None, false).await;
    let binding = view["bindingToken"].clone();
    for (agent, count) in [("plan", 0), ("build", 1)] {
        assert!(view["operationDecisions"]["set_agent"]["allowed"] == true);
        let id = format!("act_r3_set_{agent}");
        let mut cmd = send_body(&scene.ids[0], &view, &id);
        cmd["operation"] = json!({"kind":"set_agent","agent":agent});
        let r = read_response(
            phone.action_request(&scene.members[0].key, &cmd, &view),
            agent,
            "set_agent",
            0,
        )
        .await;
        assert!(
            r["actionId"] == id && r["state"] == "settled" && r["reasonCode"] == "agent_configured",
            "{agent} config receipt"
        );
        report[agent] = frame(host, agent, agent, count);
        if agent == "plan" {
            let shape = &report[agent]["shape"];
            for key in [
                "agentMatches",
                "validTimes",
                "ordered",
                "previousAbsent",
                "messageId",
                "onlyKnownFields",
                "timeOnly",
                "unstarted",
            ] {
                eprintln!("first Plan shape {key}={:?}", shape[key].as_bool());
            }
        }
        (view, _) = inspect(scene, phone, agent, Some(agent), false).await;
        assert!(view["bindingToken"] == binding);
        send(scene, phone, &view, &format!("act_r3_{agent}"), false).await;
        let done = format!("{agent}Done");
        report[&done] = frame(host, &done, &done, count + 1);
        (view, _) = inspect(scene, phone, &done, Some(agent), false).await;
        assert!(view["bindingToken"] == binding);
    }
    listener.state.store.with(|c|{
        let ok:bool=c.query_row("SELECT count(*)=4 AND count(DISTINCT device_id)=1 AND sum(operation='set_agent' AND state='settled' AND reason_code='agent_configured')=2 AND sum(operation='send' AND state='confirmed' AND native_id='msg_'||action_id)=2 FROM opencode_native_actions WHERE session_id=?1",[&scene.ids[0]],|r|r.get(0)).unwrap();
        assert!(ok);
    });
    report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的隔离三窗模式切换单例"]
async fn r3_product_lifecycle_shared_modes() {
    Box::pin(run("modes")).await;
}

const STOP: &str = "act_r3_stop";
const MANUAL: &str = "act_r3_manual";

fn frozen(listener: &Listener, sid: &str, stopped: bool) -> (String, String, i64) {
    listener.state.store.with(|c|{
        c.query_row("SELECT o.frozen_scope,o.command_json,o.seq
         FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
         JOIN opencode_windows_queue_actions x USING(action_id)
         JOIN opencode_outbox h ON h.action_id=?3 AND h.session_id=a.session_id
         JOIN opencode_native_actions seed ON seed.action_id=h.action_id
         WHERE a.action_id=?1 AND a.session_id=?2 AND a.state='queued' AND a.native_id IS NULL
           AND o.dispatch_seq_v1 IS NULL AND o.frozen_scope=x.scope AND o.frozen_route_version=x.route_version
           AND h.frozen_scope=o.frozen_scope AND h.frozen_route_version=o.frozen_route_version
           AND h.upstream_v1=o.upstream_v1 AND h.dispatch_seq_v1 IS NOT NULL
           AND seed.device_id=a.device_id AND seed.state='confirmed' AND seed.native_id='msg_'||seed.action_id
           AND o.previous_turn_id LIKE 'busy:%'
           AND (NOT ?4 OR (o.turn_terminal_evidence='interrupted' AND EXISTS(
             SELECT 1 FROM opencode_native_actions s WHERE s.action_id=?5 AND s.operation='stop_session'
             AND s.state='settled' AND s.reason_code='interrupted' AND s.device_id=a.device_id
             AND s.session_id=a.session_id AND s.stop_target_v1=o.upstream_v1||':'||o.previous_turn_id)))",
           rusqlite::params![A,sid,SEED,stopped,STOP],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).expect("original pending turn evidence")
    })
}

async fn stop(
    listener: &Listener,
    host: &mut Host,
    scene: &Scene,
    phone: &Phone,
    mut report: Value,
) -> Value {
    use crate::services::opencode_native::outbox::skip_probe::Probe;
    let hub = &listener.state.opencode_native;
    let epoch = hub.outbox_runtime().epoch.load(SeqCst);
    let sid = &scene.ids[0];
    let wid = &scene.members[0].key;
    let (start, _) = inspect(scene, phone, "initial", None, false).await;
    let same = |v: &Value| {
        assert!(
            v["bindingToken"] == start["bindingToken"]
                && hub.windows_bound_ready() == Some(listener.token)
                && hub.outbox_runtime().epoch.load(SeqCst) == epoch
        );
    };
    send(scene, phone, &start, SEED, false).await;
    report["busy"] = frame(host, "busy", "busy", 1);
    let (busy, _) = inspect(scene, phone, "busy", None, false).await;
    same(&busy);
    send(scene, phone, &busy, A, true).await;
    report["pending"] = frame(host, "pending", "pending", 1);
    let (v, _) = inspect(scene, phone, "pending", None, true).await;
    same(&v);
    assert!(
        v["operationDecisions"]["stop_session"]["allowed"] == true
            && v["objectRevision"] == busy["objectRevision"]
    );
    let original = frozen(listener, sid, false);
    let mut cmd = send_body(sid, &v, STOP);
    cmd["operation"] = json!({"kind":"stop_session"});
    let req = phone.action_request(wid, &cmd, &v).header(
        "x-opencode-object-revision",
        v["objectRevision"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap(),
    );
    let r = read_response(req, "stop", "stop_session", 0).await;
    assert!(
        r["actionId"] == STOP && r["state"] == "settled" && r["reasonCode"] == "interrupted",
        "expected settled interrupted"
    );
    report["stopped"] = frame(host, "stopped", "stopped", 1);
    let (stopped, _) = inspect(scene, phone, "stopped", None, true).await;
    same(&stopped);
    assert!(frozen(listener, sid, true) == original);
    let probe = Probe::start(listener.token, epoch, A, original.0.clone());
    timeout(Duration::from_secs(8), async {
        while probe.count() < 2 {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("same worker did not skip the interrupted queue twice");
    report["consumerRecheck"] =
        json!({"interruptedSkips":probe.count(),"sameGeneration":true,"sameQueuedTarget":true});
    drop(probe);
    report["skipped"] = frame(host, "skipped", "skipped", 1);
    let (v, out) = inspect(scene, phone, "skipped", None, true).await;
    same(&v);
    assert!(frozen(listener, sid, true) == original);
    let row = out["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| queued(r, A))
        .unwrap();
    let mut cmd = send_body(sid, &v, MANUAL);
    cmd["operation"] =
        json!({"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"});
    let req = phone.action_request(wid, &cmd, &v).header(
        "x-opencode-outbox-row-revision",
        row["rowRevision"].as_str().unwrap(),
    );
    let r = read_response(req, "manual", "prioritize_outbox", 0).await;
    assert!(r["actionId"] == MANUAL && r["state"] == "settled" && r["reasonCode"].is_null());
    report["manual"] = frame(host, "manual", "manual", 2);
    let (end, _) = inspect(scene, phone, "manual", None, false).await;
    same(&end);
    listener.state.store.with(|c|{
        let ok:bool=c.query_row("SELECT count(*)=4 AND count(DISTINCT a.device_id)=1
          AND sum(a.operation='stop_session' AND a.action_id=?2 AND a.state='settled' AND a.reason_code='interrupted')=1
          AND sum(a.operation='send' AND a.state='confirmed' AND a.native_id='msg_'||a.action_id
             AND o.dispatch_seq_v1 IS NOT NULL AND o.command_json IS NULL AND o.frozen_scope=?3)=2
          AND sum(a.action_id=?4 AND a.operation='prioritize_outbox' AND a.state='settled' AND a.request_key=?5||'|idle'
              AND a.dispatch_epoch=(SELECT dispatch_epoch FROM opencode_native_actions WHERE action_id=?5))=1
          AND sum(a.action_id=?5 AND o.seq=?6)=1
         FROM opencode_native_actions a LEFT JOIN opencode_outbox o USING(action_id,session_id) WHERE a.session_id=?1",
         rusqlite::params![sid,STOP,original.0,MANUAL,A,original.2],|r|r.get(0)).unwrap();
        assert!(ok,"manual action pair");
    });
    report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的隔离三窗停止与原行立即发送单例"]
async fn r3_product_lifecycle_shared_stop() {
    Box::pin(run("stop")).await;
}

fn runtime_matches(phase: &str, i: usize, runtime: &Value) -> bool {
    let expected = match (phase, i) {
        (_, 1) | ("initial" | "plan", _) => "idle",
        ("busy" | "pending", _) => "running",
        ("stopped" | "skipped", _) => "idle:interrupted",
        ("manual" | "planDone" | "build" | "buildDone", _) => "idle:succeeded",
        _ => return false,
    };
    runtime == expected
}

#[test]
fn r3_product_evidence_stop_runtime() {
    for phase in ["stopped", "skipped"] {
        for i in [0, 2] {
            assert!(runtime_matches(phase, i, &json!("idle:interrupted")));
            for bad in [
                "idle",
                "idle:succeeded",
                "idle:failed",
                "unknown",
                "running",
            ] {
                assert!(!runtime_matches(phase, i, &json!(bad)));
            }
        }
        assert!(runtime_matches(phase, 1, &json!("idle")));
        assert!(!runtime_matches(phase, 1, &json!("idle:interrupted")));
    }
    assert!(runtime_matches("manual", 0, &json!("idle:succeeded")));
    assert!(!runtime_matches("manual", 0, &json!("idle:interrupted")));
}
