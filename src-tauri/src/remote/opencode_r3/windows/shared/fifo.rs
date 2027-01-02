mod controls;
mod interactions;
mod modes;
use super::*;

const SEED: &str = "act_r3_seed";
const A: &str = "act_r3_a";
const B: &str = "act_r3_b";

// 仅输出固定阶段、窗口序号和结构化错误码。请求 URL、凭据、响应正文均不写日志。
async fn read_response(req: reqwest::RequestBuilder, phase: &str, kind: &str, i: usize) -> Value {
    let response = req
        .send()
        .await
        .ok()
        .unwrap_or_else(|| panic!("{phase} {kind} window {i} transport"));
    let status = response.status().as_u16();
    let value = json_body(response).await;
    if status != 200 {
        let code = value["reasonCode"].as_str().filter(|s| {
            s.starts_with("OC_")
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
        });
        let failed: Vec<usize> = value["connectivityStages"]
            .as_array()
            .into_iter()
            .flatten()
            .take(8)
            .enumerate()
            .filter_map(|(n, stage)| (stage["status"] == "fail").then_some(n + 1))
            .collect();
        panic!("{phase} {kind} window {i} HTTP {status} code={code:?} failedStages={failed:?}");
    }
    value
}

async fn detail(scene: &Scene, phone: &Phone, phase: &str, i: usize) -> Value {
    let req = phone
        .client
        .get(phone.api(&format!(
            "opencode/view?session_id={}&windowIdentity={}",
            scene.ids[usize::from(i == 1)],
            scene.members[i].key
        )))
        .header("cookie", &phone.cookie);
    read_response(req, phase, "view", i).await
}

fn body(scene: &Scene, view: &Value, name: &str) -> Value {
    let mut body = send_body(&scene.ids[0], view, name);
    body["operation"]["text"] = json!(name);
    body
}

fn queued(row: &Value, id: &str) -> bool {
    row["actionId"] == id
        && row["owner"] == "tuvis"
        && row["state"] == "queued"
        && row["text"] == id
        && row["attachmentCount"] == 0
        && row["rowRevision"].as_str().is_some_and(|v| !v.is_empty())
}

#[test]
fn r3_product_evidence_fifo_owner() {
    let mut row = json!({"actionId":A,"owner":"tuvis","state":"queued","text":A,"attachmentCount":0,"rowRevision":"r"});
    assert!(queued(&row, A));
    assert!(!queued(&row, B));
    for key in [
        "actionId",
        "owner",
        "state",
        "text",
        "attachmentCount",
        "rowRevision",
    ] {
        let saved = row[key].take();
        assert!(!queued(&row, A));
        row[key] = saved;
    }
}

// 仅从本轮隔离账本读取提交序，网络返回顺序不代表事务顺序。
fn order(listener: &Listener) -> [String; 2] {
    listener.state.store.with(|conn| {
        let mut stmt = conn.prepare("SELECT o.action_id FROM opencode_outbox o JOIN opencode_native_actions a ON a.action_id=o.action_id WHERE a.state='queued' ORDER BY o.seq").unwrap();
        let ids = stmt.query_map([], |r| r.get::<_,String>(0)).unwrap().collect::<Result<Vec<_>,_>>().unwrap();
        assert!(ids==[A,B] || ids==[B,A]);
        ids.try_into().unwrap()
    })
}

async fn outbox(scene: &Scene, phone: &Phone, phase: &str, i: usize, v: &Value) -> Value {
    let sid = &scene.ids[usize::from(i == 1)];
    let path = format!(
        "opencode/outbox?session_id={sid}&windowIdentity={}",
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
    read_response(req, phase, "outbox", i).await
}

async fn queues(scene: &Scene, phone: &Phone, pending: &[String], phase: &str) {
    for (i, id) in [(0, A), (2, B), (1, "")] {
        let v = detail(scene, phone, phase, i).await;
        assert!(inbox_ok(&v), "inbox unavailable window {i}");
        assert_eq!(v["admissionEvidence"]["sharedSession"] == true, i != 1);
        let sid = &scene.ids[usize::from(i == 1)];
        let out = outbox(scene, phone, phase, i, &v).await;
        assert!(out["sessionId"] == *sid && out["paused"] == false && out["revision"].is_u64());
        let items = out["items"].as_array().unwrap();
        let local: Vec<_> = items.iter().filter(|r| r["state"] == "queued").collect();
        if pending.iter().any(|p| p == id) {
            assert!(
                local.len() == 1 && queued(local[0], id),
                "window {i} local row"
            );
        } else {
            assert!(local.is_empty());
        }
        if i == 1 {
            assert!(items.is_empty());
        }
    }
}

fn frame(host: &mut Host, phase: &str, request: &str, model: u64) -> Value {
    let f = host.exchange(request);
    if phase == "buildDone" {
        let shape = &f["inputShape"];
        for key in [
            "parts", "systems", "plan", "build", "exact", "contains", "wrapped",
        ] {
            eprintln!("Build input {key}={:?}", shape[key].as_u64());
        }
        for key in [
            "planFirst",
            "buildLast",
            "once",
            "open",
            "close",
            "prefixLF",
            "suffixLF",
        ] {
            eprintln!("Build input {key}={:?}", shape[key].as_bool());
        }
    }
    assert!(
        f["phase"] == phase && f["model"] == model,
        "phase {phase} model={:?} users={:?} running={:?}",
        f["model"].as_u64(),
        f["users"].as_u64(),
        f["running"].as_bool()
    );
    f
}

// 与生产观察循环、活跃看板同为 2 秒节拍。只读真实登记和本例三窗，
// 收到结束信号后先等正在进行的阻塞扫描退出，再允许撤权与宿主回收。
struct Sampling {
    members: Vec<(Process, String, String, String)>,
    rounds: u32,
    gaps: u32,
}
impl Sampling {
    async fn once(&mut self) {
        let owned: Vec<_> = self
            .members
            .iter()
            .map(|(p, ..)| sysinfo::Pid::from_u32(p.pid))
            .collect();
        assert!(owned.len() == 3 && R3_SCAN_PIDS.lock().unwrap().as_ref() == Some(&owned));
        for (p, ..) in &self.members {
            p.check(true);
        }
        let observation_mask = || {
            self.members
                .iter()
                .enumerate()
                .fold(0u8, |mask, (i, (p, boot, _, _))| {
                    let observed = observer::observation_for_pid_for_tests(p.pid)
                        .is_some_and(|row| row.boot_id == *boot);
                    mask | (u8::from(observed) << i)
                })
        };
        let before = observation_mask();
        observer::collect_once().await;
        let after = observation_mask();
        let snap = tokio::task::spawn_blocking(scan_bus::scan_now_blocking)
            .await
            .unwrap();
        let windows = &snap.opencode_windows;
        let complete = !snap.degraded
            && !windows.unstable
            && windows.active.len() == 3
            && windows.disconnected.is_empty()
            && snap.data.total_count == 3
            && self.members.iter().all(|(p, boot, key, sid)| {
                observer::fresh_opened_window_for_pid(sid, p.pid)
                    .is_some_and(|w| w.boot.as_ref() == Some(boot))
                    && windows.active.iter().any(|w| {
                        w.pid == p.pid
                            && w.process_creation == p.creation
                            && w.boot == *boot
                            && w.identity == *key
                            && w.session_id == *sid
                    })
            });
        self.rounds += 1;
        self.gaps += u32::from(!complete);
        eprintln!("sample={} observations={before}/{after}/{} active={} lost={} total={} degraded={} unstable={}",
            self.rounds, observation_mask(), windows.active.len(), windows.disconnected.len(),
            snap.data.total_count, snap.degraded, windows.unstable);
        if !complete {
            let home = dirs::home_dir().unwrap();
            let view = observer::consistent_view();
            for (i, (p, boot, key, sid)) in self.members.iter().enumerate() {
                let current =
                    observer::production_process_fact(p.pid).is_some_and(|started_at_ms| {
                        observer::windows_registration_current(
                            &home,
                            &crate::services::opencode_native::LockedWindow {
                                pid: p.pid,
                                started_at_ms,
                                boot: Some(boot.clone()),
                            },
                        )
                    });
                let presence =
                    crate::services::opencode_native::platform_target::terminal_candidate(
                        p.pid, p.creation,
                    );
                let fresh = observer::fresh_opened_window_for_pid(sid, p.pid)
                    .is_some_and(|w| w.boot.as_ref() == Some(boot));
                let active = windows
                    .active
                    .iter()
                    .any(|w| w.identity == *key && w.session_id == *sid);
                eprintln!("window={i} presence={presence:?} registration={current} fresh={fresh} identity={active} lost={} unresolved={} claim={}",
                    view.disconnected.contains_key(&p.pid),view.unresolved.contains_key(&p.pid),view.claims.get(&p.pid)==Some(boot));
            }
        }
    }
}

pub(super) async fn exercise(
    listener: &Listener,
    host: &mut Host,
    scene: &Scene,
    phone: &Phone,
    report: Value,
) -> Value {
    use futures::FutureExt;
    let start = observer::scope_counts::snapshot();
    let mut sampling = Sampling {
        members: scene
            .members
            .iter()
            .enumerate()
            .map(|(i, m)| {
                (
                    m.process,
                    m.boot.clone(),
                    m.key.clone(),
                    scene.ids[usize::from(i == 1)].clone(),
                )
            })
            .collect(),
        rounds: 0,
        gaps: 0,
    };
    Box::pin(sampling.once()).await;
    assert_eq!(sampling.gaps, 0);
    let (stop, mut end) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _=&mut end=>break,
                _=sleep(crate::adapter::cadence::Mode::Active.interval())=>sampling.once().await,
            }
        }
        sampling
    });
    let result = std::panic::AssertUnwindSafe(async {
        if matches!(report["kind"].as_str(), Some("form" | "once" | "reject")) {
            Box::pin(interactions::turns(listener, host, scene, phone, report)).await
        } else if report["kind"] == "modes" || report["kind"] == "stop" {
            Box::pin(modes::turns(listener, host, scene, phone, report)).await
        } else if report["kind"] == "controls" || report["kind"] == "rebind" {
            Box::pin(controls::turns(listener, host, scene, phone, report)).await
        } else {
            Box::pin(turns(listener, host, scene, phone, report)).await
        }
    })
    .catch_unwind()
    .await;
    let _ = stop.send(());
    let sampling = task.await.expect("observer and scan worker");
    eprintln!(
        "FIFO sampling rounds={} gaps={} stopped=true",
        sampling.rounds, sampling.gaps
    );
    let end = observer::scope_counts::snapshot();
    let changes: [u64; 5] = std::array::from_fn(|i| end[i].wrapping_sub(start[i]));
    eprintln!("FIFO masterMissing/disconnected/changed/witness/retired={changes:?}");
    let mut report = result.unwrap_or_else(|err| std::panic::resume_unwind(err));
    assert!(sampling.rounds > 1 && sampling.gaps == 0);
    let [master_missing, disconnected, changed, witness, retired] = changes;
    report["sampling"] = json!({
        "rounds": sampling.rounds, "gaps": sampling.gaps, "stopped": true,
        "masterMissing": master_missing, "disconnected": disconnected,
        "membershipChanged": changed, "witnessChanged": witness, "retired": retired
    });
    assert_eq!(
        super::super::super::super::remote_revoke_all_devices()
            .ok()
            .unwrap(),
        1
    );
    report["revoked"] = json!(1);
    report["ownedCollected"] = host.finish_count(4);
    report["installCollected"] = json!(host.install_collected);
    report["installObservation"] = json!(host.install_observation);
    report
}

#[derive(Clone, PartialEq)]
struct Target {
    listener: u64,
    epoch: u64,
    action: String,
    scope: String,
    seq: i64,
}

#[derive(Clone)]
struct Waiting {
    target: Target,
    updated: i64,
    turn_wait: bool,
}

fn rechecked(base: &Waiting, first: &Waiting, second: &Waiting) -> bool {
    base.target == first.target
        && base.target == second.target
        && first.turn_wait
        && second.turn_wait
        && base.updated < first.updated
        && first.updated < second.updated
}

#[test]
fn r3_product_evidence_fifo_consumer_recheck() {
    let base = Waiting {
        target: Target {
            listener: 7,
            epoch: 1,
            action: A.into(),
            scope: "original".into(),
            seq: 3,
        },
        updated: 10,
        turn_wait: false,
    };
    let first = Waiting {
        updated: 11,
        turn_wait: true,
        ..base.clone()
    };
    let next = Waiting {
        updated: 12,
        ..first.clone()
    };
    assert!(rechecked(&base, &first, &next));
    assert!(!rechecked(&base, &base, &base), "no check");
    assert!(
        !rechecked(&base, &first, &first),
        "only an in-flight check completed"
    );
    assert!(!rechecked(&base, &next, &first), "stale read");
    for i in 0..6 {
        let mut bad = next.clone();
        match i {
            0 => bad.target.listener += 1,
            1 => bad.target.epoch += 1,
            2 => bad.target.action = B.into(),
            3 => bad.target.scope = "other".into(),
            4 => bad.target.seq += 1,
            _ => bad.turn_wait = false,
        }
        assert!(!rechecked(&base, &first, &bad));
        bad.updated = first.updated;
        assert!(!rechecked(&base, &bad, &next));
    }
}

// 同一条 SQL 同时确认首项正式回执与另一窗原行，避免把前一项尚未完成的派发算作再检查。
fn waiting(listener: &Listener, sid: &str, ids: &[String; 2]) -> Waiting {
    let hub = &listener.state.opencode_native;
    let epoch = hub.outbox_runtime().epoch.load(SeqCst);
    assert_eq!(hub.windows_bound_ready(), Some(listener.token));
    let row = listener.state.store.with(|conn| {
        conn.query_row(
            "SELECT a.action_id, x.scope, o.seq, a.updated_at,
                    coalesce(a.reason_code IN ('waiting_previous_turn_end','turn_end_unconfirmed'),0)
             FROM opencode_native_actions a
             JOIN opencode_outbox o USING(action_id,session_id)
             JOIN opencode_windows_queue_actions x USING(action_id)
             JOIN opencode_native_actions h ON h.action_id=?1 AND h.session_id=a.session_id AND h.device_id=a.device_id
             JOIN opencode_outbox sent ON sent.action_id=h.action_id AND sent.session_id=h.session_id
             WHERE h.state='confirmed' AND h.native_id=?2 AND sent.dispatch_seq_v1 IS NOT NULL
               AND a.session_id=?3 AND a.action_id=?4 AND a.state='queued' AND a.native_id IS NULL
               AND o.dispatch_seq_v1 IS NULL AND o.command_json IS NOT NULL
               AND o.upstream_v1=sent.upstream_v1 AND o.seq>sent.seq AND o.frozen_scope=x.scope
               AND o.frozen_scope<>sent.frozen_scope AND x.route_version=o.frozen_route_version",
            rusqlite::params![ids[0],client_message_id_of(&ids[0]),sid,ids[1]],
            |r|Ok(Waiting {
                target: Target {listener:listener.token, epoch, action:r.get(0)?,scope:r.get(1)?,seq:r.get(2)?},
                updated:r.get(3)?, turn_wait:r.get(4)?,
            }),
        ).expect("need confirmed FIFO head and queued original sibling")
    });
    assert_eq!(hub.windows_bound_ready(), Some(listener.token));
    assert_eq!(hub.outbox_runtime().epoch.load(SeqCst), epoch);
    row
}

async fn wait_for_recheck(listener: &Listener, sid: &str, ids: &[String; 2]) -> Value {
    let base = waiting(listener, sid, ids);
    // 单一真实消费者串行处理各作用域。第一次更新可能来自已在飞的检查；
    // 再观察到同一行下一次回合等待落账，才证明基线后有新检查。退避最长为 8s。
    let mut first = None;
    let checked = timeout(Duration::from_secs(24), async {
        loop {
            sleep(Duration::from_millis(120)).await;
            let current = waiting(listener, sid, ids);
            assert!(
                current.target == base.target,
                "consumer or queued target changed"
            );
            if let Some(previous) = first.as_ref() {
                if rechecked(&base, previous, &current) {
                    break current;
                }
            } else if current.turn_wait && current.updated > base.updated {
                first = Some(current);
            }
        }
    })
    .await
    .expect("no new consumer check on the queued sibling during the held turn");
    let first = first.unwrap();
    json!({"headConfirmed":true,
           "sameGeneration":checked.target.listener==base.target.listener && checked.target.epoch==base.target.epoch,
           "sameQueuedTarget":checked.target==base.target,
           "turnWaitAdvances":u8::from(first.updated>base.updated)+u8::from(checked.updated>first.updated)})
}

async fn turns(
    listener: &Listener,
    host: &mut Host,
    scene: &Scene,
    phone: &Phone,
    mut report: Value,
) -> Value {
    let start = detail(scene, phone, "seed", 0).await;
    stages(&start, false);
    let receipt = read_response(
        phone.action_request(&scene.members[0].key, &body(scene, &start, SEED), &start),
        "seed",
        "send",
        0,
    )
    .await;
    assert!(
        receipt["state"] == "confirmed" && receipt["nativeId"] == client_message_id_of(SEED),
        "seed not confirmed"
    );
    report["busy"] = frame(host, "busy", "busy", 1);
    let a = detail(scene, phone, "busy", 0).await;
    let b = detail(scene, phone, "busy", 2).await;
    assert!(
        a["bindingToken"] != b["bindingToken"]
            && a["capabilityRevision"] != b["capabilityRevision"]
    );
    for v in [&a, &b] {
        assert!(
            v["admissionEvidence"]["sharedSession"] == true
                && v["operationDecisions"]["send"]["allowed"] == true
        );
    }
    let (ra, rb) = (body(scene, &a, A), body(scene, &b, B));
    let (one, two) = tokio::join!(
        read_response(
            phone.action_request(&scene.members[0].key, &ra, &a),
            "busy",
            "send",
            0
        ),
        read_response(
            phone.action_request(&scene.members[2].key, &rb, &b),
            "busy",
            "send",
            2
        )
    );
    assert!(
        one["state"] == "queued" && two["state"] == "queued",
        "concurrent queue receipts"
    );
    let ids = order(listener);
    report["aFirst"] = json!(ids[0] == A);
    Box::pin(queues(scene, phone, &ids, "queued")).await;
    report["queued"] = frame(host, "queued", &format!("queued {} {}", ids[0], ids[1]), 1);
    for (phase, n) in [("first", 2), ("held", 2), ("second", 3), ("done", 3)] {
        if phase == "held" {
            let (proof, ()) = tokio::join!(
                wait_for_recheck(listener, &scene.ids[0], &ids),
                sleep(Duration::from_millis(2200))
            );
            report["consumerRecheck"] = proof;
        }
        report[phase] = frame(host, phase, phase, n);
        scene.check(0);
        assert!(listener.state.opencode_native.windows_bound_ready() == Some(listener.token));
        Box::pin(queues(scene, phone, &ids[(n - 1) as usize..], phase)).await;
    }
    listener.state.store.with(|conn| {
        let mut prev=0;
        for id in [SEED,&ids[0],&ids[1]] {
            let (seq,confirmed):(i64,bool)=conn.query_row("SELECT o.dispatch_seq_v1,a.state='confirmed' AND a.native_id=?2 FROM opencode_outbox o JOIN opencode_native_actions a ON a.action_id=o.action_id WHERE o.action_id=?1",[id,&client_message_id_of(id)],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert!(confirmed && seq>prev);
            prev=seq;
        }
    });
    report["confirmed"] = json!(3);
    report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的隔离三窗共享上游 FIFO 单例"]
async fn r3_product_lifecycle_shared_fifo() {
    Box::pin(run("fifo")).await;
}
