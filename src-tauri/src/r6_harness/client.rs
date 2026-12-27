//! 真实影子应用的故障屏障。仅限当前隔离二进制、空白合成配对和同一临时目录。
use super::*;

pub(crate) fn mode() -> String {
    if !SHADOW.get().is_some_and(|s| s.case == ShadowCase::Flow) {
        return String::new();
    }
    env::var("R6_CLIENT_CASE").unwrap_or_default()
}
pub(super) static SOCKET: OnceLock<TcpStream> = OnceLock::new();
pub(super) static PAIR: OnceLock<Router> = OnceLock::new();
static OTHER: std::sync::Mutex<Option<Twin>> = std::sync::Mutex::new(None);
pub(crate) fn armed() {
    match mode().as_str() {
        "before" => {
            stage("client.crash");
            std::thread::sleep(Duration::from_secs(12));
        }
        "repair" | "hold" | "different" => {
            let c = DB.lock().unwrap();
            let id: String = c
                .query_row("SELECT id FROM remote_devices", [], |r| r.get(0))
                .unwrap();
            let prev = ledger::grant(&c, &id).unwrap();
            if mode() == "hold" {
                c.execute_batch("CREATE TEMP TRIGGER stay BEFORE INSERT ON agy_authorizations BEGIN SELECT RAISE(ABORT,'hold'); END;").unwrap();
            }
            drop(c);
            std::thread::spawn(|| {
                tauri::async_runtime::block_on(async {
                    let app = PAIR.get().unwrap();
                    let pin = pin::generate_pin();
                    pin::set_pin(&pin);
                    let mut req = Request::builder()
                        .method("POST")
                        .uri("/m/api/v1/pair/pin")
                        .header("content-type", "application/json")
                        .extension(ConnectInfo(
                            "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
                        ));
                    if mode() == "different" {
                        req = req.header("user-agent", "t13-other");
                    }
                    let response = app
                        .clone()
                        .oneshot(
                            req.body(Body::from(json!({"pin":pin}).to_string()))
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(response.status(), 200);
                })
            })
            .join()
            .unwrap();
            let c = DB.lock().unwrap();
            if mode() == "hold" {
                assert!(ledger::grant(&c, &id).is_err());
            } else {
                assert_eq!(
                    ledger::grant(&c, &id).unwrap() == prev,
                    mode() == "different"
                );
            }
        }
        "disconnect" => SOCKET
            .get()
            .unwrap()
            .shutdown(std::net::Shutdown::Both)
            .unwrap(),
        "same-root" | "other-root" => {
            let mut twin = Twin::join(false);
            twin.publish(if mode() == "same-root" {
                "window-a"
            } else {
                "window-b"
            });
            *OTHER.lock().unwrap() = Some(twin);
        }
        "root" => publish_frame("window-z", "idle"),
        "busy" => publish_frame("window-a", "working"),
        "record" => {
            use std::io::Write;
            let path = shadow().home.join(
                ".gemini/antigravity-cli/brain/window-a/.system_generated/logs/transcript.jsonl",
            );
            let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
            writeln!(f, "{{}}").unwrap();
        }
        "grant" => {
            let grant = setup::read_dev_grant(&DB.lock().unwrap()).unwrap();
            commands::clear_dev_test_authorization().unwrap();
            setup::write_dev_grant(&DB.lock().unwrap(), &grant).unwrap();
        }
        "listener" => crate::remote::antigravity_control::runtime::invalidate(None),
        _ => return,
    }
    stage("client.drift")
}
pub(crate) fn sent() {
    let mode = mode();
    if mode.starts_with("gate-") {
        let home = &shadow().home;
        let wait = |file: &str| {
            let end = Instant::now() + Duration::from_secs(3);
            while !home.join(file).exists() {
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        wait("snapshot.saved");
        let _gate = transport::lock_launch_gate();
        fs::write(home.join("gate.held"), []).unwrap();
        wait("gate.contended");
        stage("gate.contended");
        if mode == "gate-disconnect" {
            SOCKET
                .get()
                .unwrap()
                .shutdown(std::net::Shutdown::Both)
                .unwrap();
        } else {
            let mut twin = Twin::join(false);
            twin.publish(if mode == "gate-same" {
                "window-a"
            } else {
                "window-b"
            });
            *OTHER.lock().unwrap() = Some(twin);
        }
        stage("gate.changed");
        return;
    }
    if matches!(mode.as_str(), "launching" | "running" | "decline") {
        stage("client.crash");
        std::thread::sleep(Duration::from_secs(12));
    }
}
pub(super) async fn restored(app: &Router, sid: &str) {
    let (owner,host,old_sid,phase):(String,String,String,String)=DB.lock().unwrap().query_row(
        "SELECT d.id,a.host,a.session,a.phase FROM agy_actions a CROSS JOIN remote_devices d WHERE a.action='a11'",[],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    let cookie = format!("mam_device={owner}");
    let second = flow::second_device(app, sid).await;
    assert_ne!(cookie, second);
    let path = format!("antigravity/view?expected_host_id={host}&session_id={sid}");
    let home = &shadow().home;
    if mode() == "before" {
        assert_eq!(phase, "notSent");
        assert!(!home.join("delivery.started").exists());
        assert!(!ledger::client::busy(&DB.lock().unwrap()).unwrap());
    } else {
        assert_eq!(phase, "unknown");
        assert!(ledger::client::busy(&DB.lock().unwrap()).unwrap());
        let body = json!({"expectedHostId":host,"sessionId":old_sid,"actionId":"a11","kind":"notObserved"});
        assert_ne!(
            request(app, "antigravity/confirm", &second, Some(body.clone()))
                .await
                .status(),
            200
        );
        let confirm = request(app, "antigravity/confirm", &cookie, Some(body)).await;
        assert_eq!(confirm.status(), 200);
        assert!(ledger::client::busy(&DB.lock().unwrap()).unwrap());
        for who in [&cookie, &second] {
            let view = get(app, &path, who).await;
            assert!(view["binding"].is_null());
            assert_ne!(view["sendState"], "ready");
        }
        stage("restart.both.blocked");
        if mode() == "decline" {
            assert!(!home.join("delivery.started").exists())
        } else {
            assert_eq!(
                fs::read_to_string(home.join("delivery.started"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
        }
        fs::write(home.join("continue.birth"), []).unwrap();
        if mode() == "decline" && home.join("cut.drop-proof").is_file() {
            return super::cuts::orphaned(app, sid, &host, &cookie, &second).await;
        }
        fs::write(home.join("delivery.release"), []).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while ledger::client::busy(&DB.lock().unwrap()).unwrap() {
            assert!(Instant::now() < end, "original handle did not settle");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
    publish_frame("window-a", "idle");
    for who in [&cookie, &second] {
        let view = get(app, &path, who).await;
        assert_eq!(
            view["sendState"], "ready",
            "after recovery: {:?}",
            view["reason"]
        );
        assert!(view["binding"].is_string());
    }
    stage("restart.both.ready");
}

/// 仅供 T07 在最后一次观察时隐藏已登记的卡片。没有任何实际创建资格。
pub(crate) fn prepare_only(action: &str, root: &str, body: &str) -> bool {
    SHADOW
        .get()
        .is_some_and(|s| s.case == ShadowCase::HideRegistered)
        && env::var("R6_CHILD").as_deref() == Ok("f1_hide_registered")
        && (action, root, body) == ("drift", "window-a", "probe")
}

/// 静态槽不运行析构；父测试退出之前先关闭写端、读完 libtest 尾包并确认子测试成功。
pub(super) fn finish_twin() {
    use std::io::Read;
    let Some(mut twin) = OTHER.lock().unwrap().take() else {
        return;
    };
    drop(twin.child.stdin.take());
    let mut tail = String::new();
    twin.output.read_to_string(&mut tail).unwrap();
    assert!(twin.child.wait().unwrap().success());
    assert!(tail.contains("test result: ok."));
    stage("twin.reaped");
}
