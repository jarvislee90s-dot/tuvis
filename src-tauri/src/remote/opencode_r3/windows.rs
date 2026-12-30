pub(in crate::remote) mod launch;
use super::*;

fn matches_rows(payload: &Value, expected: &[(&str, &str)]) -> bool {
    let Some(rows) = payload["sessions"].as_array() else {
        return false;
    };
    rows.len() == expected.len()
        && expected.iter().enumerate().all(|(i, &(wid, sid))| {
            !wid.trim().is_empty()
                && !sid.trim().is_empty()
                && !expected[..i].iter().any(|(w, _)| *w == wid)
                && rows
                    .iter()
                    .filter(|r| {
                        r["windowIdentity"] == wid
                            && r["id"] == sid
                            && r["windowDisconnected"] != true
                    })
                    .count()
                    == 1
        })
}

#[test]
fn r3_product_evidence_same_sid_members() {
    let a = json!({"id":"y","windowIdentity":"a"});
    let b = json!({"id":"y","windowIdentity":"b"});
    let both = [("a", "y"), ("b", "y")];
    assert!(matches_rows(&json!({"sessions":[b,a]}), &both));
    for rows in [
        json!([a, a]),
        json!([b,{"id":"x","windowIdentity":"a"}]),
        json!([a,{"id":"y"}]),
        json!([a, b, b]),
    ] {
        assert!(!matches_rows(&json!({"sessions":rows}), &both));
    }
}

#[test]
fn r3_product_evidence_departed_member() {
    assert!(!matches_rows(
        &json!({"sessions":[{"id":"y","windowIdentity":"a"}]}),
        &[("b", "y")]
    ));
    assert!(matches_rows(&json!({"sessions":[]}), &[]));
    assert!(!matches_rows(&json!({}), &[]));
}

use crate::{
    adapter::{scan_bus, R3_SCAN_PIDS},
    monitor::opencode_observation as observer,
};

#[derive(Clone, Copy, PartialEq)]
struct Process {
    pid: u32,
    creation: u64,
}

impl Process {
    fn read(row: &Value, pid: &str, creation: &str) -> Self {
        let pid = u32::try_from(row[pid].as_u64().unwrap()).unwrap();
        let creation = row[creation].as_u64().unwrap();
        assert!(pid > 1 && creation > 0 && process_creation(pid) == Some(creation));
        Self { pid, creation }
    }

    fn check(self, live: bool) {
        if live {
            assert!(
                process_creation(self.pid) == Some(self.creation),
                "live generation changed"
            );
        } else {
            // 仅探测是否确已退出，禁止把未知或复用 PID 加入定向扫描。
            assert!(
                unsafe { libc::kill(self.pid as i32, 0) } == -1
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
                "departed PID still present"
            );
        }
    }
}

struct Member {
    process: Process,
    boot: String,
    key: String,
}

impl Member {
    async fn observe(process: Process, sid: &str) -> Self {
        timeout(Duration::from_secs(15), async {
            loop {
                process.check(true);
                observer::collect_once().await;
                if let Some(w) = observer::fresh_opened_window_for_pid(sid, process.pid) {
                    let key = observer::windows_window_key(&w, process.creation);
                    let boot = w.boot.filter(|v| !v.is_empty()).unwrap();
                    return Self { process, boot, key };
                }
                sleep(Duration::from_millis(160)).await;
            }
        })
        .await
        .expect("initial observer identity")
    }
}

struct Scene {
    service: Process,
    members: Vec<Member>,
    ids: [String; 2],
    a_alive: bool,
}

impl Scene {
    fn check(&self, index: usize) {
        self.service.check(true);
        for (i, m) in self.members.iter().enumerate() {
            m.process
                .check(if i == 0 { self.a_alive } else { index < 4 });
        }
    }
    async fn stage(
        &mut self,
        listener: &Listener,
        phone: &Phone,
        index: usize,
        frame: &Value,
    ) -> Value {
        let phase = ["W1", "W2", "W3", "W4", "W5"][index];
        assert!(frame["phase"] == phase && frame["messages"] == json!([0, 0]));
        assert!(Process::read(frame, "service", "serviceCreation") == self.service);
        let x = self.ids[0].as_str();
        let y = self.ids[1].as_str();
        let targets: &[(usize, &str)] = match index {
            0 => &[(0, x)],
            1 => &[(0, x), (1, y)],
            2 => &[(0, y), (1, y)],
            3 => {
                self.a_alive = frame["alive"].as_bool().unwrap();
                assert!(frame["advanced"].is_boolean());
                &[(1, y)]
            }
            _ => {
                assert!(frame["exited"] == true);
                &[]
            }
        };
        let live = frame["windows"].as_array().unwrap();
        assert_eq!(live.len(), targets.len());
        if index == 1 {
            let b = Process::read(&live[1], "tui", "creation");
            assert_ne!(b.pid, self.members[0].process.pid);
            self.members.push(Member::observe(b, y).await);
            assert!(self.members[0].key != self.members[1].key);
        }
        for (&(i, _), row) in targets.iter().zip(live) {
            assert!(Process::read(row, "tui", "creation") == self.members[i].process);
        }
        self.board(listener, phone, index, frame, targets).await
    }

    async fn board(
        &self,
        listener: &Listener,
        phone: &Phone,
        index: usize,
        frame: &Value,
        targets: &[(usize, &str)],
    ) -> Value {
        let phase = frame["phase"].as_str().unwrap();
        self.check(index);
        *R3_SCAN_PIDS.lock().unwrap() = Some(
            self.members
                .iter()
                .map(|m| sysinfo::Pid::from_u32(m.process.pid))
                .collect(),
        );
        let expected: Vec<_> = targets
            .iter()
            .map(|&(i, sid)| (self.members[i].key.as_str(), sid))
            .collect();
        let hub = &listener.state.opencode_native;
        let mut samples = 0;
        let mut last = (0, 0, 0, false);
        let snap = timeout(Duration::from_secs(18), async {
            loop {
                self.check(index);
                observer::collect_once().await;
                let snap = tokio::task::spawn_blocking(scan_bus::scan_now_blocking)
                    .await
                    .unwrap();
                self.check(index);
                let (bridge, ready) = hub.bridge_diagnostics().await;
                let windows = &snap.opencode_windows;
                let matched = targets.iter().all(|&(i, sid)| {
                    let m = &self.members[i];
                    let pid = m.process.pid;
                    observer::fresh_opened_window_for_pid(sid, pid)
                        .is_some_and(|w| w.boot.as_ref() == Some(&m.boot))
                        && windows.active.iter().any(|w| {
                            w.pid == pid
                                && w.process_creation == m.process.creation
                                && w.boot == m.boot
                                && w.identity == m.key
                                && w.session_id == sid
                        })
                });
                let peer = ready
                    && bridge.is_some_and(|b| {
                        b.attested && b.peer_pid == Some(self.service.pid) && b.live_peer_count == 1
                    });
                samples += 1;
                last = (
                    windows.active.len(),
                    windows.disconnected.len(),
                    snap.data.total_count,
                    peer,
                );
                if peer
                    && matched
                    && !snap.degraded
                    && !windows.unstable
                    && windows.active.len() == targets.len()
                    && windows.disconnected.is_empty()
                    && snap.data.total_count == targets.len()
                    && snap.data.sessions.len() == targets.len()
                {
                    break snap;
                }
                sleep(Duration::from_millis(220)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!("{phase} samples={samples} active/disconnected/total/peer={last:?}")
        });
        assert!(hub.windows_bound_ready() == Some(listener.token));
        let desktop = scan_bus::current_snapshot_read();
        assert_eq!(desktop.version, snap.version);
        let desktop = serde_json::to_value(desktop).unwrap();
        let get = phone.get("sessions").await;
        let sse = phone.first_event().await;
        for (source, payload) in [("desktop", &desktop["data"]), ("GET", &get), ("SSE", &sse)] {
            assert!(
                matches_rows(payload, &expected),
                "{phase} {source} membership"
            );
            for &(i, _) in targets {
                let m = &self.members[i];
                let row = payload["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["windowIdentity"] == m.key)
                    .unwrap();
                assert!(
                    row["windowCreationKey"] == m.process.creation.to_string(),
                    "{phase} {source} creation"
                );
            }
        }
        self.check(index);
        json!({"samples":samples,"peer":last.3,"active":last.0,"desktop":desktop["data"]["sessions"].as_array().unwrap().len(),
            "get":get["sessions"].as_array().unwrap().len(),"sse":sse["sessions"].as_array().unwrap().len(),"messages":frame["messages"]})
    }
}

async fn lifecycle(listener: &Listener, host: &mut Host, mut scene: Scene, first: Value) -> Value {
    let mut phone = listener.ready().await;
    phone.pair(&listener.state).await;
    let mut proof = json!({"paired":listener.state.store.with(pairing::device_count)});
    for (index, phase) in ["W1", "W2", "W3", "W4", "W5"].into_iter().enumerate() {
        let frame = if index == 0 {
            first.clone()
        } else {
            host.exchange(phase)
        };
        proof[phase] = Box::pin(scene.stage(listener, &phone, index, &frame)).await;
        if index == 3 {
            proof[phase]["tuiAlive"] = frame["alive"].clone();
            proof[phase]["selectorAdvanced"] = frame["advanced"].clone();
        }
        if index == 4 {
            proof[phase]["exited"] = frame["exited"].clone();
        }
    }
    proof["ownedCollected"] = host.finish_count(3);
    proof["installCollected"] = json!(host.install_collected);
    proof["installObservation"] = json!(host.install_observation);
    let revoked = super::super::remote_revoke_all_devices().ok().unwrap();
    assert_eq!(revoked, 1);
    proof["revoked"] = json!(revoked);
    proof
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限独占临时根、回环沙箱、审核过的精确单例"]
async fn r3_product_lifecycle_cold_windows() {
    use futures::FutureExt;
    let root = preflight();
    assert!(!root.join("h/.local/share/opencode/opencode.db").exists());
    let mut host = Host::launch();
    assert!(host.exchange("")["prepared"] == true);
    let state = Box::pin(initialize(&root)).await;
    let first = host.exchange("cold");
    let ids: [String; 2] = serde_json::from_value(first["ids"].clone()).unwrap();
    assert!(ids[0] != ids[1] && ids.iter().all(|s| s.starts_with("ses_")));
    let service = Process::read(&first, "service", "serviceCreation");
    let a = Process::read(&first["windows"][0], "tui", "creation");
    let member = Member::observe(a, &ids[0]).await;
    let scene = Scene {
        service,
        members: vec![member],
        ids,
        a_alive: true,
    };
    let listener = Listener::start(state);
    let result =
        std::panic::AssertUnwindSafe(Box::pin(lifecycle(&listener, &mut host, scene, first)))
            .catch_unwind()
            .await;
    *R3_SCAN_PIDS.lock().unwrap() = Some(vec![]);
    let cleanup = listener.state.store.with(pairing::device_count) == 0
        || super::super::remote_revoke_all_devices().is_ok();
    drop(host);
    listener.stop().await;
    assert!(cleanup);
    let report = result.unwrap_or_else(|err| std::panic::resume_unwind(err));
    std::fs::write(root.join(".r3-proof.json"), report.to_string()).unwrap();
}

mod shared;
