use super::*;

fn replaced(before: (u16, u64), after: (u16, u64)) -> bool {
    before.0 != 0 && before.0 == after.0 && before.1 != 0 && after.1 != 0 && before.1 != after.1
}

fn refused(status: u16, body: &Value, reason: &str) -> bool {
    status == 409 && !reason.is_empty() && body["error"] == reason && body["reasonCode"] == reason
}

#[test]
fn r3_product_evidence_restart() {
    assert!(replaced((3010, 4), (3010, 5)));
    for pair in [
        ((3010, 4), (3011, 5)),
        ((0, 4), (0, 5)),
        ((3010, 0), (3010, 5)),
        ((3010, 4), (3010, 0)),
        ((3010, 4), (3010, 4)),
    ] {
        assert!(!replaced(pair.0, pair.1));
    }
}
#[test]
fn r3_product_evidence_refusal() {
    let code = "OC_REMOTE_DISABLED";
    let ok = json!({"reasonCode":code,"error":code});
    assert!(refused(409, &ok, code));
    assert!(!refused(403, &ok, code));
    assert!(!refused(409, &ok, "OC_GATE_SEMANTICS_UNPROVEN"));
    assert!(!refused(409, &json!({"reasonCode":code}), code));
}

pub(super) fn send_body(sid: &str, view: &Value, id: &str) -> Value {
    let token = view["bindingToken"]
        .as_str()
        .filter(|s| !s.is_empty())
        .expect("original binding");
    json!({"actionId":id,"sessionId":sid,"bindingToken":token,"operation":{
        "kind":"send","delivery":"queue","text":"R3 synthetic only","clientMessageId":client_message_id_of(id),"attachmentPaths":[]
    }})
}

fn empty(host: &mut Host) -> Value {
    let proof = host.exchange("empty");
    assert!(proof == json!({"counts":[0,0],"model":0}));
    proof
}

pub(super) async fn reject(
    phone: &Phone,
    wid: &str,
    body: &Value,
    view: &Value,
    code: &str,
) -> Value {
    let res = phone
        .action_request(wid, body, view)
        .send()
        .await
        .ok()
        .expect("reject transport");
    let status = res.status().as_u16();
    let result = json_body(res).await;
    let actual = result["reasonCode"].as_str().filter(|s| {
        s.starts_with("OC_")
            && s.chars()
                .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
    });
    assert!(
        refused(status, &result, code),
        "expected {code} got {status} {actual:?}"
    );
    if body["actionId"] == "act_r3_disconnected" || body["actionId"] == "act_r3_join_old" {
        assert!(result["reason"] == "the capability revision changed");
    }
    json!({"status":status,"reasonCode":actual})
}

async fn set_control(enabled: bool) {
    let status = crate::commands::settings::opencode_remote_set_enabled(enabled)
        .await
        .ok()
        .expect("setting");
    let v = serde_json::to_value(status).unwrap();
    assert!(
        v["enabled"] == enabled
            && v["issues"] == json!([])
            && v["bridge"]["install"]["integrity"] == "current"
    );
}

fn read_stages(v: &Value, bridge: bool) -> Value {
    let stages = v["connectivityStages"].as_array().unwrap();
    assert_eq!(stages.len(), 8);
    for (n, stage) in stages.iter().enumerate() {
        assert!(stage["id"] == format!("S{}", n + 1));
        if n == 4 && !bridge {
            assert!(stage["status"] == "fail" && stage["reasonCode"] == "bridge_not_started");
        } else if n < 7 {
            assert!(
                stage["status"] == "ok",
                "S{} status={:?} reason={:?}",
                n + 1,
                stage["status"],
                stage["reasonCode"]
            );
        }
    }
    assert!(stages[5]["reasonCode"] == "ready");
    if bridge {
        assert!(stages[4]["reasonCode"] == "bridge_confirmed");
    }
    json!({"s5":stages[4]["status"],"s5Reason":stages[4]["reasonCode"],"s6":stages[5]["status"],"s6Reason":stages[5]["reasonCode"],"s8":stages[7]["status"],"send":v["operationDecisions"]["send"]["allowed"]})
}

async fn transitions(listener: &mut Listener, host: &mut Host) -> Value {
    let mut phone = listener.ready().await;
    let started = host.exchange("start");
    let sid = started["sid"].as_str().unwrap();
    let wid = original_window(listener, &started, "initial").await;
    phone.pair(&listener.state).await;
    for rows in [phone.get("sessions").await, phone.first_event().await] {
        assert!(only_window(&rows, sid) == Some(&wid));
    }
    let query = format!("opencode/view?session_id={sid}&windowIdentity={wid}");
    let initial = phone.get(&query).await;
    stages(&initial, false);
    let hub = listener.state.opencode_native.clone();
    let original = hub.bridge_runtime().unwrap();
    let incarnation = hub.bridge_status().await.unwrap().incarnation.unwrap();
    let mut report = json!({"before":empty(host)});
    set_control(false).await;
    assert!(hub.windows_bound_ready().is_none());
    assert!(Arc::ptr_eq(&original, &hub.bridge_runtime().unwrap()));
    assert!(hub.http_bound_token() == listener.token);
    assert!(observed_window(listener, &started, "off", false).await == wid);
    assert!(only_window(&phone.get("sessions").await, sid) == Some(&wid));
    report["off"] = read_stages(&phone.get(&query).await, true);
    assert!(report["off"]["send"] == false);
    report["offDenied"] = reject(
        &phone,
        &wid,
        &send_body(sid, &initial, "act_r3_off"),
        &initial,
        "OC_REMOTE_DISABLED",
    )
    .await;
    report["afterOff"] = empty(host);
    set_control(true).await;
    assert!(original_window(listener, &started, "on").await == wid);
    let on = phone.get(&query).await;
    report["on"] = read_stages(&on, true);
    assert!(report["on"]["send"] == true);
    let (owner, close) = hub.begin_bridge_command(false).unwrap();
    assert_eq!(owner, listener.token);
    hub.stop_bridge_at_checked(close).await.unwrap();
    assert!(original.is_stopped() && hub.bridge_runtime().is_none());
    assert_eq!(hub.windows_bound_ready(), Some(owner));
    assert_eq!(phone.assets().await, listener.port);
    report["beforeRefreshDenied"] = reject(
        &phone,
        &wid,
        &send_body(sid, &on, "act_r3_bridge_old"),
        &on,
        "OC_GATE_SEMANTICS_UNPROVEN",
    )
    .await;
    report["beforeRefresh"] = empty(host);
    let disconnected = phone.get(&query).await;
    assert!(disconnected["bindingToken"] == on["bindingToken"]);
    assert!(disconnected["capabilityRevision"] != on["capabilityRevision"]);
    report["disconnected"] = read_stages(&disconnected, false);
    assert!(report["disconnected"]["send"] == false);
    report["bridgeDenied"] = reject(
        &phone,
        &wid,
        &send_body(sid, &on, "act_r3_disconnected"),
        &on,
        "OC_BINDING_STALE",
    )
    .await;
    report["afterDisconnect"] = empty(host);
    let reopen = hub.reopen_bridge_for_listener(close, owner).unwrap();
    hub.start_production_bridge_for_listener(owner, reopen)
        .await
        .unwrap();
    assert!(original_window(listener, &started, "reconnected").await == wid);
    let reconnected = hub.bridge_runtime().unwrap();
    assert!(!Arc::ptr_eq(&original, &reconnected));
    assert!(hub.bridge_status().await.unwrap().incarnation.as_ref() == Some(&incarnation));
    report["reconnected"] = read_stages(&phone.get(&query).await, true);
    assert!(report["reconnected"]["send"] == true);
    let before = (phone.assets().await, owner);
    let mut old_socket = idle_connection(before.0, &phone).await;
    let late = listener.pause().await;
    let closure = stopped(before.0, &mut old_socket, Duration::from_secs(5))
        .await
        .expect("old HTTP socket not released before rebinding");
    report["oldHttp"] = json!({"completed":2,"closure":closure});
    drop(old_socket);
    assert!(reconnected.is_stopped());
    *listener = Listener::at_port(
        listener.state.clone(),
        super::super::production_start_bridge_supported(),
        before.0,
    );
    let mut next = listener.ready().await;
    let after = (next.assets().await, listener.token);
    assert!(replaced(before, after));
    report["http"] = json!({"portEqual":before.0==after.0,"nonZero":before.0!=0 && before.1!=0 && after.1!=0,"tokenChanged":before.1!=after.1});
    late.run().await.unwrap();
    next.cookie = phone.cookie;
    assert!(next.get("pair/status").await["approved"] == true);
    assert!(original_window(listener, &started, "rebound").await == wid);
    assert!(hub.bridge_status().await.unwrap().incarnation.as_ref() == Some(&incarnation));
    let current = next.get(&query).await;
    report["rebound"] = read_stages(&current, true);
    assert!(report["rebound"]["send"] == true);
    report["beforeSend"] = empty(host);
    let result = next
        .action(&wid, &send_body(sid, &current, "act_r3_plain"), &current)
        .await;
    assert!(
        result["state"] == "confirmed"
            && result["nativeId"] == client_message_id_of("act_r3_plain")
    );
    let sent = host.exchange("sent");
    assert!(sent == json!({"phase":"sent","users":1,"replies":1,"model":1,"otherMessages":0}));
    report["sent"] = sent;
    assert!(original_window(listener, &started, "sent").await == wid);
    stages(&next.get(&query).await, true);
    report["collected"] = host.finish();
    report["installCollected"] = json!(host.install_collected);
    report["installObservation"] = json!(host.install_observation);
    report
}

pub(super) fn endpoint(row: &Value) -> (u16, u64) {
    let pid = u32::try_from(row["service"].as_u64().unwrap()).unwrap();
    let stamp = row["serviceCreation"].as_u64().unwrap();
    assert!(process_creation(pid) == Some(stamp));
    (u16::try_from(row["port"].as_u64().unwrap()).unwrap(), stamp)
}

// 注册和真实桥证明服务身份，独立核对原窗此时确实连接了这一代。
async fn direct_peer(row: &Value) -> usize {
    use crate::services::opencode_native::{peer_target::PeerSelectionOutcome, platform_target};
    let pid = u32::try_from(row["service"].as_u64().unwrap()).unwrap();
    let tui = u32::try_from(row["tui"].as_u64().unwrap()).unwrap();
    let creation = row["creation"].as_u64().unwrap();
    let expected = endpoint(row);
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], expected.0));
    let mut samples = 0;
    let mut last = None;
    timeout(Duration::from_secs(15), async {
        loop {
            samples += 1;
            assert!(process_creation(tui) == Some(creation) && endpoint(row) == expected);
            match platform_target::established_service_peer_detailed(
                tui,
                Some((address, pid)),
                None,
            ) {
                PeerSelectionOutcome::Unique { peer, .. } => {
                    assert!(peer.pid == pid && peer.endpoint == address);
                    assert!(process_creation(tui) == Some(creation) && endpoint(row) == expected);
                    return samples;
                }
                PeerSelectionOutcome::Rejected(reason) => last = Some(reason),
            }
            sleep(Duration::from_millis(220)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("original TCP peer unavailable samples={samples} last={last:?}"))
}

async fn native_replacement(listener: &mut Listener, host: &mut Host) -> Value {
    let mut phone = listener.ready().await;
    let first = host.exchange("start");
    let before = endpoint(&first);
    let initial_peer = direct_peer(&first).await;
    let sid = first["sid"].as_str().unwrap();
    let wid = original_window(listener, &first, "initial").await;
    phone.pair(&listener.state).await;
    for rows in [phone.get("sessions").await, phone.first_event().await] {
        assert!(only_window(&rows, sid) == Some(&wid));
    }
    let query = format!("opencode/view?session_id={sid}&windowIdentity={wid}");
    let view = phone.get(&query).await;
    stages(&view, false);
    let body = send_body(sid, &view, "act_r3_old_service");
    let hub = &listener.state.opencode_native;
    let old = hub.bridge_status().await.unwrap();
    assert!(old.incarnation.is_some() && old.runtime.is_some());
    let second = host.exchange("replace");
    let after = endpoint(&second);
    assert!(replaced(before, after) && second["service"] != first["service"]);
    assert!(
        second["tui"] == first["tui"]
            && second["creation"] == first["creation"]
            && second["sid"] == first["sid"]
    );
    assert!(original_window(listener, &second, "service replacement").await == wid);
    let replacement_peer = direct_peer(&second).await;
    let new = hub.bridge_status().await.unwrap();
    assert!(new.incarnation.is_some() && new.incarnation != old.incarnation);
    assert!(new.runtime.is_some() && new.runtime != old.runtime);
    let mut report = json!({"samePort":before.0==after.0,"nonzero":before.0!=0&&before.1!=0&&after.1!=0,
        "newPid":first["service"]!=second["service"],"newBirth":before.1!=after.1,"newHandshake":new.incarnation!=old.incarnation,
        "sameWindow":true,"tcpSamples":[initial_peer,replacement_peer],"before":empty(host)});
    report["denied"] = reject(&phone, &wid, &body, &view, "OC_GENERATION_MISMATCH").await;
    report["after"] = empty(host);
    assert!(original_window(listener, &second, "old refused").await == wid);
    // 旧窗已发布快照的对端换代。首次无固定令牌的 GET 也要退休旧来源，禁止借给新服务。
    let response = phone
        .client
        .get(phone.api(&query))
        .header("cookie", &phone.cookie)
        .send()
        .await
        .ok()
        .expect("replacement view transport");
    let status = response.status().as_u16();
    let fresh = json_body(response).await;
    report["afterView"] = empty(host);
    let actual = fresh["reasonCode"].as_str().filter(|s| {
        s.starts_with("OC_")
            && s.chars()
                .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
    });
    assert!(
        refused(status, &fresh, "OC_RUNTIME_UNVERIFIED"),
        "replacement view {status} {actual:?}"
    );
    assert!(fresh["reason"] == "tcp_peer_rejected:generation_drifted");
    // 只允许原生诊断错误结构，不得夹带视图正文、令牌或写权限。
    assert_eq!(fresh.as_object().unwrap().len(), 4);
    let chain = fresh["connectivityStages"].as_array().unwrap();
    assert_eq!(chain.len(), 8);
    let keys = [
        "observer",
        "launch_form",
        "tcp_peer",
        "service_discovery",
        "service_bridge",
        "key_and_contract",
        "remote_view_sse",
        "action_pipeline",
    ];
    for (i, stage) in chain.iter().enumerate() {
        let expected = match i {
            0 | 1 => json!({"id":format!("S{}",i+1),"key":keys[i],"status":"ok"}),
            2 => json!({"id":"S3","key":keys[i],"status":"fail","reasonCode":"generation_drifted"}),
            7 => json!({"id":"S8","key":keys[i],"status":"fail","reasonCode":"preflight_blocked"}),
            _ => json!({"id":format!("S{}",i+1),"key":keys[i],"status":"skipped"}),
        };
        assert!(
            stage == &expected,
            "replacement view stage S{} status={:?} reason={:?}",
            i + 1,
            stage["status"],
            stage["reasonCode"]
        );
    }
    report["fresh"] = json!({"status":status,"reasonCode":actual,"s1":chain[0]["status"],"s2":chain[1]["status"],"s3":chain[2]["reasonCode"],"s8":chain[7]["reasonCode"],"binding":false,"content":false});
    report["collected"] = host.finish_count(3);
    report["installCollected"] = json!(host.install_collected);
    report["installObservation"] = json!(host.install_observation);
    report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "独占隔离根，真实 OpenCode 原生服务同端口换代"]
async fn r3_product_lifecycle_native_service_restart() {
    run(Scenario::Replacement).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "独占隔离根，真实开关、断桥、HTTP 同端口换代"]
async fn r3_product_lifecycle_control_bridge_http() {
    run(Scenario::Control).await;
}

pub(super) enum Scenario {
    Replacement,
    Control,
    Boundary,
}

pub(super) async fn run(scenario: Scenario) {
    use futures::FutureExt;
    let root = preflight();
    let mut host = Host::launch();
    assert!(host.exchange("")["prepared"] == true);
    let state = Box::pin(initialize(&root)).await;
    let mut listener = Listener::start(state.clone());
    let result = std::panic::AssertUnwindSafe(async {
        match scenario {
            Scenario::Replacement => Box::pin(native_replacement(&mut listener, &mut host)).await,
            Scenario::Control => Box::pin(transitions(&mut listener, &mut host)).await,
            Scenario::Boundary => Box::pin(super::boundary::exercise(&listener, &mut host)).await,
        }
    })
    .catch_unwind()
    .await;
    *crate::adapter::R3_SCAN_PIDS.lock().unwrap() = Some(vec![]);
    let revoked = super::super::remote_revoke_all_devices();
    drop(host);
    if !listener.task.is_finished() {
        listener.stop().await;
    }
    let mut report = result.unwrap_or_else(|e| std::panic::resume_unwind(e));
    assert!(revoked.ok() == Some(1));
    report["revoked"] = json!(1);
    std::fs::write(root.join(".r3-proof.json"), report.to_string()).unwrap();
}

// 只接受本路由实际使用的 HTTP/1.1 Content-Length 响应；逐字读取头部，
// 不把缓冲中未消费的正文或下一个响应误判为连接已关闭。
async fn idle_connection(port: u16, phone: &Phone) -> tokio::net::TcpStream {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let handshake = async {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        assert!(stream.peer_addr().unwrap() == addr);
        let request=format!("GET /m/api/v1/pair/status HTTP/1.1\r\nHost: {addr}\r\nCookie: {}\r\nConnection: keep-alive\r\n\r\n",phone.cookie);
        for _ in 0..2 {
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                assert!(head.len() < 16384);
                head.push(stream.read_u8().await.unwrap());
            }
            let headers = std::str::from_utf8(&head).unwrap().to_ascii_lowercase();
            assert!(headers.starts_with("http/1.1 200 "));
            let mut size = None;
            for line in headers.lines().skip(1).filter(|l| !l.is_empty()) {
                let (name, value) = line.split_once(':').unwrap();
                match name {
                    "content-length" => assert!(size
                        .replace(value.trim().parse::<usize>().unwrap())
                        .is_none()),
                    "connection" => assert!(!value.contains("close")),
                    "transfer-encoding" => panic!("unexpected HTTP framing"),
                    _ => {}
                }
            }
            let length = size.unwrap();
            assert!((1..=4096).contains(&length));
            let mut bytes = vec![0; length];
            stream.read_exact(&mut bytes).await.unwrap();
            let state: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(state["paired"] == true && state["approved"] == true);
        }
        assert!(
            timeout(Duration::from_millis(80), stream.peek(&mut [0]))
                .await
                .is_err(),
            "old connection not idle before pause"
        );
        stream
    };
    timeout(Duration::from_secs(5), handshake)
        .await
        .expect("keep-alive validation timed out")
}

async fn stopped(
    port: u16,
    stream: &mut tokio::net::TcpStream,
    budget: Duration,
) -> Option<&'static str> {
    use std::io::ErrorKind;
    use tokio::io::AsyncReadExt;
    let inspect = async {
        let attempt = tokio::net::TcpStream::connect(("127.0.0.1", port)).await;
        if !matches!(attempt,Err(e) if e.kind()==ErrorKind::ConnectionRefused) {
            return None;
        }
        match stream.read(&mut [0]).await {
            Ok(0) => Some("eof"),
            Err(e) if e.kind() == ErrorKind::ConnectionReset => Some("reset"),
            _ => None,
        }
    };
    timeout(budget, inspect).await.ok().flatten()
}

#[tokio::test]
async fn r3_product_evidence_keep_alive() {
    use tokio::net::{TcpListener, TcpStream};
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(addr).await.unwrap();
    let (server, _) = listener.accept().await.unwrap();
    drop(listener);
    assert!(
        stopped(addr.port(), &mut client, Duration::from_millis(80))
            .await
            .is_none(),
        "LISTEN gone but accepted socket still open"
    );
    drop(server);
    assert_eq!(
        stopped(addr.port(), &mut client, Duration::from_secs(1)).await,
        Some("eof")
    );
}
