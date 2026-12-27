use super::*;

// 仅模拟外部命令返回值。其余进程、监听和两个方向的 TCP 均保留真实取样。
pub(crate) fn socket_result(pid: u32) -> Option<Option<String>> {
    let s = SHADOW.get()?;
    match FAULT.load(Ordering::SeqCst) {
        71 if pid == s.pid => Some(Some(format!("p{pid}\nf1\ntIPv4\nPTCP\nTST=ESTABLISHED\n"))),
        72 if pid == s.pid => Some(None),
        73 if pid == s.service => Some(None),
        _ => None,
    }
}

fn mode() -> String {
    env::var("R6_CLIENT_CASE").unwrap_or_default()
}

pub(super) fn version_164() -> bool {
    matches!(
        mode().as_str(),
        "g1-magpie" | "g1-magpie-connected" | "g1-ready-164" | "g1-other-file" | "g1-other-model"
    )
}

pub(super) fn unconnected() -> bool {
    matches!(
        mode().as_str(),
        "g1-offline" | "g1-file-alone" | "g1-magpie" | "g1-other-file" | "g1-other-model"
    )
}

pub(super) fn twin_args(cmd: &mut std::process::Command) {
    match mode().as_str() {
        "g1-twin-file" => cmd.args(["--", "--settings", "unused.json"]),
        "g1-twin-both" => cmd.args(["--", "--settings=unused.json", "--model=test"]),
        "g1-twin-model" => cmd.args(["--", "--model=test"]),
        _ => return,
    };
}

fn denied(page: &Value, reason: &str, recovery: &str) {
    let send = &page["operationStatus"]["send"];
    assert_eq!(send["reasonCode"], reason);
    assert_eq!(send["recovery"], recovery);
    assert!(page["binding"].is_null());
    assert!(!page["allowed"].as_array().unwrap().contains(&json!("send")));
}
fn ready(page: &Value) -> &str {
    assert_eq!(page["sendState"], "ready", "{:?}", page["reason"]);
    assert_eq!(page["allowed"], json!(["send"]));
    page["binding"].as_str().unwrap()
}
async fn grant(sid: &str, cookie: &str) {
    commands::set_antigravity_dev_test(
        true,
        sid.into(),
        Some(cookie.strip_prefix("mam_device=").unwrap().into()),
        None,
    )
    .await
    .unwrap();
}

pub(super) async fn exercise(
    app: &Router,
    path: &str,
    cookie: &str,
    sid: &str,
    host: &str,
    store: &pairing::DeviceStore,
) -> bool {
    let mode = mode();
    if !mode.starts_with("g1-") {
        return false;
    }
    stage("ready");
    trace_capture_start();
    let messages = format!(
        "session-messages/guarded?agent_type=antigravity&expected_host_id={host}&session_id={sid}"
    );
    assert_eq!(
        get(app, &messages, cookie).await["antigravity"]["readLevel"],
        "verified_record"
    );
    let count = || {
        store
            .with(|c| {
                c.query_row("SELECT count(*) FROM agy_actions", [], |r| {
                    r.get::<_, i64>(0)
                })
            })
            .unwrap()
    };
    let first = get(app, path, cookie).await;
    match mode.as_str() {
        "g1-uncertain" => {
            ready(&first);
            for n in [71, 72, 73] {
                FAULT.store(n, Ordering::SeqCst);
                denied(&get(app, path, cookie).await, "peer_unverified", "recheck");
                let (diag, health) = antigravity_remote::diagnose_with_health(sid.into()).await;
                assert_eq!(
                    diag.status(),
                    antigravity_remote::CliDiagnosticStatus::PeerUnverified
                );
                let health = health.unwrap();
                assert_eq!(health.observation.client_connected, None);
                assert!(!health.recovery.window_rejoined);
            }
            FAULT.store(0, Ordering::SeqCst);
            ready(&get(app, path, cookie).await);
        }
        "g1-offline" | "g1-file-alone" | "g1-magpie" | "g1-other-file" | "g1-other-model" => {
            let (diag, health) = antigravity_remote::diagnose_with_health(sid.into()).await;
            assert_eq!(
                diag.status(),
                antigravity_remote::CliDiagnosticStatus::WindowNotConnected
            );
            assert_eq!(health.unwrap().observation.client_connected, Some(false));
            assert!(trace_events().iter().any(|e| e["node"] == "A3.04"
                && e["event"] == "end"
                && e["reason"] == first["operationStatus"]["send"]["reasonCode"]));
            if mode == "g1-magpie" {
                denied(&first, "magpie_standalone", "original_tool");
            } else {
                denied(&first, "window_not_connected", "setup");
            }
            for (fault, reason) in [
                (3, "service_not_started"),
                (1, "service_unverified"),
                (31, "service_unverified"),
            ] {
                FAULT.store(fault, Ordering::SeqCst);
                let page = get(app, path, cookie).await;
                if mode == "g1-magpie" {
                    denied(&page, "magpie_standalone", "original_tool");
                } else {
                    denied(&page, reason, "recheck");
                }
            }
            FAULT.store(0, Ordering::SeqCst);
            let _socket = TcpStream::connect(shadow().addr).unwrap();
            publish_frame("window-a", "idle");
            let page = get(app, path, cookie).await;
            if mode == "g1-offline" {
                ready(&page);
            } else {
                denied(&page, "launch_unverified", "original_tool");
            }
        }
        "g1-magpie-connected" => {
            denied(&first, "launch_unverified", "original_tool");
            FAULT.store(3, Ordering::SeqCst);
            denied(
                &get(app, path, cookie).await,
                "service_not_started",
                "recheck",
            );
        }
        "g1-model" | "g1-ready-164" => {
            ready(&first);
        }
        "g1-file" | "g1-both" => {
            denied(&first, "launch_unverified", "original_tool");
            fs::write(shadow().home.join("unused.json"), "{}").unwrap();
            denied(
                &get(app, path, cookie).await,
                "launch_unverified",
                "original_tool",
            );
        }
        "g1-unknown" => denied(&first, "scan_incomplete", "recheck"),
        "g1-twin-file" | "g1-twin-both" | "g1-twin-model" => {
            ready(&first);
            let mut b = Twin::join(false);
            WINDOW_B.set((b.child.id(), b.born)).unwrap();
            b.publish("window-b");
            let page = get(app, path, cookie).await;
            ready(&page);
            assert_eq!(page["viewId"], first["viewId"]);
            b.publish("window-a");
            denied(&get(app, path, cookie).await, "multiple_owners", "recheck");
            let dir = hook_listener::default_events_dir();
            let slot = dir.join(view::view_slot(b.child.id(), b.born).unwrap());
            fs::remove_file(&slot).unwrap();
            denied(&get(app, path, cookie).await, "root_changed", "recheck");
            b.publish("window-b");
            let mut bad = view::read(&slot).unwrap();
            bad.as_object_mut().unwrap().remove("configRootIdentity");
            fs::write(&slot, bad.to_string()).unwrap();
            denied(&get(app, path, cookie).await, "scan_incomplete", "recheck");
            b.publish("window-b");
            ready(&get(app, path, cookie).await);
            let frame = statusline::live_view(&dir, b.child.id(), view::seconds(b.born)).unwrap();
            let file = shadow()
                .home
                .join(".gemini/antigravity-cli/brain/window-b")
                .join(transcript::LOG);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let mut input = formal_input(0, frame.order);
            input["conversation_id"] = json!("window-b");
            fs::write(file, format!("{input}\n")).unwrap();
            let bsid = format!(
                "agy:cli:{}:{}:window-b",
                view::seconds(b.born),
                b.child.id()
            );
            grant(&bsid, cookie).await;
            let target = get(
                app,
                &format!("antigravity/view?expected_host_id={host}&session_id={bsid}"),
                cookie,
            )
            .await;
            if mode == "g1-twin-model" {
                ready(&target);
            } else {
                denied(&target, "launch_unverified", "original_tool");
            }
        }
        "g1-repair" => {
            let old = ready(&first);
            let device = cookie.strip_prefix("mam_device=").unwrap();
            let before = store.with(|c| ledger::grant(c, device)).unwrap();
            let pin = pin::generate_pin();
            pin::set_pin(&pin);
            let pair = request(app, "pair/pin", "", Some(json!({"pin":pin}))).await;
            assert_eq!(pair.status(), 200);
            assert!(
                pair.headers()["set-cookie"]
                    .to_str()
                    .unwrap()
                    .split(';')
                    .next()
                    == Some(cookie)
            );
            assert!(!store.with(|c| ledger::granted(c, device, before)).unwrap());
            let page = get(app, path, cookie).await;
            assert_ne!(page["draftScope"], first["draftScope"]);
            assert!(page["binding"].as_str() != Some(old));
        }
        "g1-device" | "g1-old" => {
            let old = ready(&first);
            let pin = pin::generate_pin();
            pin::set_pin(&pin);
            let pair = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/m/api/v1/pair/pin")
                        .header("content-type", "application/json")
                        .header("user-agent", "shadow-g1")
                        .extension(ConnectInfo(
                            "127.0.0.1:12346".parse::<SocketAddr>().unwrap(),
                        ))
                        .body(Body::from(json!({"pin":pin}).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(pair.status(), 200);
            let b = pair.headers()["set-cookie"]
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap();
            assert_ne!(b, cookie);
            for c in [cookie, b] {
                assert!(store
                    .with(|db| pairing::rename_device(
                        db,
                        c.strip_prefix("mam_device=").unwrap(),
                        "same"
                    ))
                    .unwrap());
            }
            let other = get(app, path, b).await;
            denied(&other, "dev_test_required", "authorize");
            assert_ne!(other["draftScope"], first["draftScope"]);
            grant(sid, b).await;
            let issued = get(app, path, b).await;
            assert_ne!(ready(&issued), old);
            denied(
                &get(app, path, cookie).await,
                "dev_test_required",
                "authorize",
            );
            grant(sid, cookie).await;
            assert_ne!(ready(&get(app, path, cookie).await), old);
            denied(&get(app, path, b).await, "dev_test_required", "authorize");
            assert_eq!(count(), 0);
            if mode == "g1-old" {
                let body = json!({"expectedHostId":host,"sessionId":sid,"binding":old,"actionId":"g1old","kind":"send","text":"probe","objectIds":[]});
                assert_eq!(
                    request(app, "antigravity/actions", cookie, Some(body))
                        .await
                        .status(),
                    409
                );
                assert_eq!(count(), 1);
                let receipt=get(app,&format!("antigravity/receipt?expected_host_id={host}&session_id={sid}&action_id=g1old"),cookie).await;
                assert_eq!(receipt["state"], "notSent");
            } else {
                assert_eq!(crate::database::board_hidden_hide(sid), 1);
                let hidden = request(app, path, cookie, None).await;
                assert_eq!(hidden.status(), 403);
                let data: Value = serde_json::from_slice(
                    &axum::body::to_bytes(hidden.into_body(), 1024)
                        .await
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(data["reasonCode"], "target_hidden");
                assert_eq!(crate::database::board_hidden_unhide(sid), 1);
                store
                    .revoke_device_gated(b.strip_prefix("mam_device=").unwrap())
                    .unwrap();
                let revoked = request(app, path, b, None).await;
                assert_eq!(revoked.status(), 403);
                assert!(axum::body::to_bytes(revoked.into_body(), 1024)
                    .await
                    .unwrap()
                    .is_empty());
            }
        }
        _ => panic!("unknown G1 case"),
    }
    assert_eq!(count(), i64::from(mode == "g1-old"));
    assert_eq!(
        store
            .with(
                |c| c.query_row("SELECT (SELECT count(*) FROM agy_client_history) + (SELECT count(*) FROM agy_client_lease)", [], |r| r
                    .get::<_, i64>(0))
            )
            .unwrap(),
        0
    );
    let trace = serde_json::to_string(&trace_events()).unwrap();
    assert!(
        !trace.contains("magpie-settings.json")
            && !trace.contains("unused.json")
            && !trace.contains("magpie/test")
            && !trace.contains(cookie)
    );
    stage("g1.done");
    true
}
