use super::*;
use crate::{
    adapter::R3_LAUNCH_PIDS,
    inject::resume::{terminal_focus_script, SpawnSpec},
};
use std::sync::Mutex;

fn created(v: &Value, request: &str, sid: &str, key: &str, first: bool) -> bool {
    v["creation"] == "created"
        && v["requestId"] == request
        && v["window"] == "opened"
        && !sid.is_empty()
        && v["sessionId"] == sid
        && !key.is_empty()
        && v["windowIdentity"] == key
        && v.get("reasonCode") == Some(&Value::Null)
        && v.get("firstSentenceStatus")
            == Some(&if first {
                json!("confirmed")
            } else {
                Value::Null
            })
}
#[test]
fn r3_product_evidence_launch_receipt() {
    let mut v = json!({"creation":"created","requestId":"r","window":"opened","sessionId":"s","windowIdentity":"w","firstSentenceStatus":"confirmed","reasonCode":null});
    assert!(created(&v, "r", "s", "w", true));
    for field in [
        "requestId",
        "window",
        "sessionId",
        "windowIdentity",
        "firstSentenceStatus",
        "reasonCode",
    ] {
        let mut bad = v.clone();
        bad[field] = json!("other");
        assert!(!created(&bad, "r", "s", "w", true), "{field}");
        bad.as_object_mut().unwrap().remove(field);
        assert!(!created(&bad, "r", "s", "w", true), "{field}");
    }
    assert!(!created(&v, "r", "s", "w", false));
    v["firstSentenceStatus"] = Value::Null;
    assert!(created(&v, "r", "s", "w", false));
}

struct Lab {
    host: Host,
    prepared: Option<(Process, Process)>,
    delivered: Option<Value>,
    attempts: usize,
}
static LAB: Mutex<Option<Lab>> = Mutex::new(None);
// 独占测试进程一经选定，迟到交付永远不能回落到系统终端。
static ISOLATED: AtomicBool = AtomicBool::new(false);

fn host_frame(cmd: &str) -> Value {
    LAB.lock().unwrap().as_mut().unwrap().host.exchange(cmd)
}

fn scope(service: Process, spectator: Process, target: Option<Process>) {
    let mut pids = vec![];
    let mut owners = vec![];
    for p in [Some(spectator), target, Some(service)]
        .into_iter()
        .flatten()
    {
        p.check(true);
        let pid = sysinfo::Pid::from_u32(p.pid);
        assert!(!pids.contains(&pid));
        pids.push(pid);
        owners.push((pid, p.creation));
    }
    *R3_LAUNCH_PIDS.lock().unwrap() = Some(owners);
    pids.pop();
    *R3_SCAN_PIDS.lock().unwrap() = Some(pids);
}

// 仅接收真实应用交给 Terminal 的一次完整交付。受控宿主拒绝非固定模板及其它程序。
pub(in crate::remote) fn handoff(spec: &SpawnSpec) -> Result<(), String> {
    if !ISOLATED.load(SeqCst) {
        return crate::inject::resume::spawn_terminal(spec);
    }
    let mut guard = LAB.lock().unwrap_or_else(|e| e.into_inner());
    let lab = guard.as_mut().ok_or("isolated launch closed")?;
    lab.attempts += 1;
    let SpawnSpec::MacosApplescript {
        script,
        focus_script: Some(focus),
        env_secret: None,
    } = spec
    else {
        return Err("unexpected terminal".into());
    };
    if lab.attempts != 1 || focus != &terminal_focus_script() {
        return Err("unexpected delivery".into());
    }
    let (svc, other) = lab.prepared.expect("no authorized launch");
    svc.check(true);
    other.check(true);
    let row = lab.host.exchange(&json!({"script":script}).to_string());
    let target = Process::read(&row, "tui", "creation");
    scope(svc, other, Some(target));
    lab.delivered = Some(row);
    crate::adapter::r3_launch_stage("exec-owned");
    Ok(())
}

fn label(v: &Value) -> &str {
    match v.as_str() {
        Some(
            s @ ("created"
            | "not_sent"
            | "unconfirmed"
            | "pending"
            | "opened"
            | "opening"
            | "confirmed"
            | "failed"
            | "blocked"
            | "host_changed"
            | "blacklisted"
            | "bad_request"
            | "not_found"
            | "OC_RESTORE_PENDING"
            | "OC_COMMAND_UNSUPPORTED"
            | "OC_RUNTIME_UNVERIFIED"
            | "OC_DIRECTORY_MISMATCH"
            | "OC_INSTANCE_AMBIGUOUS"
            | "OC_VERSION_MISMATCH"
            | "OC_GENERATION_MISMATCH"
            | "OC_READ_BUSY"
            | "OC_BINDING_STALE"
            | "OC_UNAUTHORIZED"),
        ) => s,
        None if v.is_null() => "none",
        _ => "other",
    }
}

fn diagnostic(v: &Value) {
    eprintln!(
        "reason={} error={} creation={} window={} first={} status={}",
        label(&v["reasonCode"]),
        label(&v["error"]),
        label(&v["creation"]),
        label(&v["window"]),
        label(&v["firstSentenceStatus"]),
        label(&v["status"])
    );
}

async fn post(phone: &Phone, path: &str, body: &Value, expected: u16) -> Value {
    let res = phone
        .client
        .post(phone.api(path))
        .header("cookie", &phone.cookie)
        .timeout(Duration::from_secs(85))
        .json(body)
        .send()
        .await
        .ok()
        .expect("launch transport");
    let code = res.status().as_u16();
    let v = json_body(res).await;
    eprintln!("launch http={code}");
    diagnostic(&v);
    assert_eq!(code, expected);
    v
}

async fn exercise(listener: &Listener, mode: &str, project: &str) -> Value {
    let mut phone = listener.ready().await;
    let history = mode == "restore";
    let first = mode == "sentence";
    let start = host_frame(mode);
    let service = Process::read(&start, "service", "serviceCreation");
    let spectator = Process::read(&start, "tui", "creation");
    scope(service, spectator, None);
    phone.pair(&listener.state).await;
    let mut frame = start.clone();
    let mut archive_intervals = Vec::new();
    if history {
        let original = original_window(listener, &start, "history seed").await;
        timeout(Duration::from_secs(28), async {
            loop {
                let rows = tokio::task::spawn_blocking(crate::database::query_archive_all)
                    .await
                    .unwrap();
                if let [row] = rows.as_slice() {
                    assert!(
                        row.agent_type == "opencode"
                            && row.session_id == start["sid"]
                            && row.project_path == project
                    );
                    break;
                }
                assert!(rows.is_empty());
                let interval = crate::adapter::cadence::Mode::Idle.interval();
                let before = std::time::Instant::now();
                tokio::time::sleep(interval).await;
                let elapsed = before.elapsed();
                assert!(elapsed >= interval);
                archive_intervals.push(elapsed.as_secs());
                assert!(
                    observe_window_until_ready(listener, &start, "archive seed", true, true).await
                        == original
                );
            }
        })
        .await
        .expect("visible original window was not archived by production scan");
        frame = host_frame("leave");
        assert!(
            frame["saved"] == start["sid"] && Process::read(&frame, "tui", "creation") == spectator
        );
    }
    assert!(Process::read(&frame, "service", "serviceCreation") == service);
    let other = frame["sid"].as_str().unwrap();
    let saved = frame["saved"].as_str().unwrap();
    assert_ne!(other, saved);
    let initial = original_window(listener, &frame, "spectator").await;
    let board = phone.get("sessions").await;
    assert!(only_window(&board, other) == Some(&initial));
    let host = board["hostId"].as_str().filter(|h| !h.is_empty()).unwrap();
    let request = "da".repeat(16);
    let create = "opencode/create-native";
    let open = "session-open/guarded";
    let mut payload = json!({"agentType":"opencode","sessionId":saved,"restoreAttemptId":request});
    for wrong in [None, Some("different-host")] {
        if let Some(wrong) = wrong {
            payload["expectedHostId"] = json!(wrong);
        }
        let rejected = post(&phone, open, &payload, 409).await;
        assert!(rejected["error"] == "host_changed" && rejected["reasonCode"] == "host_changed");
    }
    let cwd = std::env::current_dir().unwrap();
    for (id, path) in [("a1", cwd.clone()), ("a2", cwd.join("absent"))] {
        let denied = post(
            &phone,
            create,
            &json!({"requestId":id.repeat(16),"directory":path}),
            400,
        )
        .await;
        assert!(denied["error"] == "bad_request" && denied["reasonCode"] == "blacklisted");
    }
    assert!(!cwd.join("absent").exists());
    assert!(host_frame("before")["untouched"] == true);
    let path = if history {
        let archive = phone.get("sessions-archived?days=1").await;
        assert!(archive["hostId"] == host);
        let [row] = archive["archived"].as_array().unwrap().as_slice() else {
            panic!("missing unique archived session")
        };
        assert!(
            row["sessionId"] == saved
                && row["agentType"] == "opencode"
                && row["projectPath"] == project
                && row["hiddenAlive"] == false
        );
        payload["expectedHostId"] = json!(host);
        open
    } else {
        payload = json!({"requestId":request,"directory":project});
        if first {
            payload["firstSentence"] = json!("R3 synthetic only");
        }
        create
    };
    {
        let mut guard = LAB.lock().unwrap();
        let lab = guard.as_mut().unwrap();
        assert_eq!(lab.attempts, 0);
        lab.prepared = Some((service, spectator));
    }
    crate::adapter::R3_LAUNCH_CLOCK
        .set(std::time::Instant::now())
        .unwrap();
    let posted = Box::pin(post(&phone, path, &payload, 200)).await;
    let delivered = LAB
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .delivered
        .clone()
        .expect("missing terminal delivery");
    let sid = delivered["sid"].as_str().unwrap();
    assert!(sid != other && (sid == saved) == history);
    let target = Process::read(&delivered, "tui", "creation");
    let scene = Scene {
        service,
        members: vec![
            Member::observe(spectator, other).await,
            Member::observe(target, sid).await,
        ],
        ids: [other.to_owned(), sid.to_owned()],
        a_alive: true,
    };
    assert!(scene.members[0].key == initial);
    let key = &scene.members[1].key;
    let mut report = Box::pin(scene.board(
        listener,
        &phone,
        0,
        &json!({"phase":"delivery"}),
        &[(0, other), (1, sid)],
    ))
    .await;
    let query = if history {
        assert!(
            posted["restoreAttemptId"] == request
                && matches!(posted["status"].as_str(), Some("opening" | "pending"))
        );
        format!("session-open/status?sessionId={sid}&restoreAttemptId={request}")
    } else {
        assert!(
            posted["requestId"] == request
                && posted["sessionId"] == sid
                && posted["directory"] == project
                && posted["creation"] == "created"
        );
        format!("{create}?requestId={request}")
    };
    let status = phone.get(&query).await;
    diagnostic(&status);
    if history {
        assert!(
            status["restoreAttemptId"] == request
                && status["status"] == "confirmed"
                && status["windowIdentity"] == *key
        );
    } else {
        assert!(created(&status, &request, sid, key, first) && status["directory"] == project);
    }
    let mut proof = host_frame("proof");
    assert!(
        proof["messages"] == if first { 3 } else { 0 }
            && proof["model"] == u8::from(first)
            && proof["spectator"] == 0
            && proof["sessions"] == if history { 2 } else { 3 }
    );
    if !history {
        use crate::database::dao::{opencode_actions, opencode_creates};
        let device = phone.cookie.split_once('=').unwrap().1;
        listener.state.store.with(|conn| {
            let record = opencode_creates::get(conn, device, &request)
                .unwrap()
                .unwrap();
            assert!(record.runtime.pid == service.pid && record.session_id.as_deref() == Some(sid));
            let action = opencode_actions::get_action_conn(conn, &record.first_action_id).unwrap();
            if first {
                let row = action.expect("missing original sentence action");
                let mid = client_message_id_of(&record.first_action_id);
                assert!(
                    row.device_id == device
                        && row.session_id == sid
                        && row.runtime_pid == i64::from(service.pid)
                        && row.directory == project
                        && row.operation == "send"
                        && row.native_id.as_ref() == Some(&mid)
                        && proof["user"] == mid
                        && opencode_actions::state_to_str(row.state) == "confirmed"
                );
            } else {
                assert!(action.is_none());
            }
        });
        let replay = post(&phone, path, &payload, 200).await;
        assert!(created(&replay, &request, sid, key, first) && replay["directory"] == project);
    }
    assert!(phone.get(&query).await == status && host_frame("proof") == proof);
    scene.check(0);
    assert_eq!(LAB.lock().unwrap().as_ref().unwrap().attempts, 1);
    assert_eq!(super::super::super::remote_revoke_all_devices().unwrap(), 1);
    assert!(host_frame("proof") == proof);
    proof.as_object_mut().unwrap().remove("user");
    report["evidence"] = proof;
    report["mode"] = json!(mode);
    if history {
        report["archiveSamples"] = json!(1 + archive_intervals.len());
        report["archiveIntervalsSecs"] = json!(archive_intervals);
    }
    report["revoked"] = json!(1);
    report["deliveries"] = json!(1);
    report["replay"] = json!(!history);
    report
}

struct LabGuard;
impl Drop for LabGuard {
    fn drop(&mut self) {
        let lab = LAB.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(lab);
        *R3_LAUNCH_PIDS.lock().unwrap() = None;
        *R3_SCAN_PIDS.lock().unwrap() = None;
    }
}

async fn run(mode: &str) {
    use futures::FutureExt;
    assert!(!ISOLATED.swap(true, SeqCst));
    let root = preflight();
    let project = std::env::var("R3_LIVE_PROJECT").unwrap();
    let p = Path::new(&project);
    assert!(
        p.is_absolute() && p.canonicalize().unwrap() == p && p.read_dir().unwrap().next().is_none()
    );
    *R3_LAUNCH_PIDS.lock().unwrap() = Some(vec![]);
    let _guard = LabGuard;
    let mut host = Host::launch();
    assert!(host.exchange("")["prepared"] == true);
    *LAB.lock().unwrap() = Some(Lab {
        host,
        prepared: None,
        delivered: None,
        attempts: 0,
    });
    let state = Box::pin(initialize(&root)).await;
    let listener = Listener::start(state);
    let observer = tokio::spawn(async {
        loop {
            observer::collect_once().await;
            crate::adapter::r3_launch_stage("collected");
            sleep(Duration::from_millis(observer::COLLECT_CADENCE_MS)).await;
        }
    });
    let result = std::panic::AssertUnwindSafe(Box::pin(exercise(&listener, mode, &project)))
        .catch_unwind()
        .await;
    observer.abort();
    assert!(observer.await.unwrap_err().is_cancelled());
    *R3_SCAN_PIDS.lock().unwrap() = Some(vec![]);
    *R3_LAUNCH_PIDS.lock().unwrap() = Some(vec![]);
    let cleanup = listener.state.store.with(pairing::device_count) == 0
        || super::super::super::remote_revoke_all_devices().is_ok();
    listener.stop().await;
    let mut lab = LAB
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap();
    assert!(cleanup);
    let mut report = result.unwrap_or_else(|err| std::panic::resume_unwind(err));
    report["ownedCollected"] = lab.host.finish_count(3);
    report["installCollected"] = json!(lab.host.install_collected);
    report["installObservation"] = json!(lab.host.install_observation);
    std::fs::write(root.join(".r3-proof.json"), report.to_string()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限经预审的独占临时根、受控项目与 PTY"]
async fn r3_product_lifecycle_create_empty() {
    Box::pin(run("create")).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限经预审的独占临时根、受控项目与 PTY"]
async fn r3_product_lifecycle_create_sentence() {
    Box::pin(run("sentence")).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限经预审的独占临时根、受控项目与 PTY"]
async fn r3_product_lifecycle_restore_archived() {
    Box::pin(run("restore")).await;
}
