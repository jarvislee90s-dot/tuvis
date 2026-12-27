//! 仅隔离测试宿主能开启。真实配对和读取经过生产路由，拒绝其它写入。
use super::*;
#[path = "whole.rs"]
pub(crate) mod whole;
use crate::adapter::scan_bus;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

pub(crate) fn active() -> bool {
    SHADOW.get().is_some_and(|s| s.case == ShadowCase::TwoRoots)
        && (whole::selected()
            || env::var("R6_BROWSER").as_deref() == Ok("read-only")
                && matches!(
                    env::var("R6_CLIENT_CASE").as_deref(),
                    Ok("b14-read" | "g1-offline" | "g1-magpie")
                ))
}

pub(crate) fn board() -> scan_bus::RemoteSessionSnapshot {
    assert!(active());
    let snap = snapshot().expect("影子快照缺失");
    assert_eq!(snap.window_creations.len(), 2);
    scan_bus::RemoteSessionSnapshot {
        data: snap.data,
        version: snap.version,
        window_creations: snap.window_creations,
    }
}

static PAIRS: AtomicUsize = AtomicUsize::new(0);
static WRITES: AtomicUsize = AtomicUsize::new(0);

async fn gate(req: Request<Body>, next: axum::middleware::Next) -> axum::response::Response {
    use axum::http::Method;
    if req.method() == Method::POST && req.uri().path() == "/m/api/v1/pair/pin" {
        assert_eq!(PAIRS.fetch_add(1, Ordering::SeqCst), 0);
    } else if whole::selected() && req.method() == Method::POST {
        let prior = WRITES.fetch_add(1, Ordering::SeqCst);
        assert!(prior < 4 && prior / 2 == whole::SETTLED.load(Ordering::SeqCst));
        let expected = if prior % 2 == 0 {
            "/m/api/v1/antigravity/actions"
        } else {
            "/m/api/v1/antigravity/confirm"
        };
        assert_eq!(req.uri().path(), expected);
    } else if req.method() != Method::GET && req.method() != Method::HEAD {
        WRITES.fetch_add(1, Ordering::SeqCst);
        panic!("只读浏览器发出了业务写入");
    }
    next.run(req).await
}

pub(super) async fn exercise(app: Router) {
    let s = shadow();
    assert!(active());
    assert!(!flow::client_allowed());
    let mut b = Twin::join(false);
    WINDOW_B.set((b.child.id(), b.born)).unwrap();
    b.publish("window-b");
    let frame = statusline::live_view(
        &hook_listener::default_events_dir(),
        b.child.id(),
        view::seconds(b.born),
    )
    .unwrap();
    assert_eq!(frame.frame.conversation_id, "window-b");
    let a = statusline::live_view(
        &hook_listener::default_events_dir(),
        s.pid,
        view::seconds(s.born),
    )
    .unwrap();
    assert_eq!(a.frame.conversation_id, "window-a");
    for (root, tag, order) in [("window-a", "A", a.order), ("window-b", "B", frame.order)] {
        let path = s
            .home
            .join(".gemini/antigravity-cli/brain")
            .join(root)
            .join(transcript::LOG);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut row = formal_input(0, order);
        row["conversation_id"] = json!(root);
        row["content"] = json!(format!("<USER_REQUEST>\nr6-{tag}-question\n</USER_REQUEST>\n<ADDITIONAL_METADATA>synthetic</ADDITIONAL_METADATA>"));
        let answer = json!({"conversation_id":root,"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":row["created_at"],"content":format!("r6-{tag}-answer")});
        fs::write(path, format!("{row}\n{answer}\n")).unwrap();
    }
    let a_sid = format!("agy:cli:{}:{}:window-a", view::seconds(s.born), s.pid);
    let b_sid = format!(
        "agy:cli:{}:{}:window-b",
        view::seconds(b.born),
        b.child.id()
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let mut proof = whole::selected().then(whole::Proof::new);
    let app = app.layer(axum::middleware::from_fn(gate));
    let task = tokio::spawn(async move {
        axum::serve(
            socket,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let pin = pin::generate_pin();
    pin::set_pin(&pin);
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("tests/browser/agy-r6-read.mjs");
    let mut child = tokio::process::Command::new("node")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let host = commands::current_host_id().unwrap();
    let init = json!({"host":host,"mode":env::var("R6_CLIENT_CASE").unwrap(),"origin":format!("http://{addr}"),"pin":pin,"a":a_sid,"b":b_sid});
    input
        .write_all(format!("{init}\n").as_bytes())
        .await
        .unwrap();
    let cycle = env::var("R6_CLIENT_CASE").as_deref() == Ok("g1-offline");
    let service_birth = view::process(s.service).unwrap().born;
    let same_processes = || {
        for (pid, born) in [
            (s.pid, s.born),
            (s.service, service_birth),
            *WINDOW_B.get().unwrap(),
        ] {
            assert_eq!(view::process(pid).unwrap().born, born);
        }
    };
    let mut link = None;
    let mut order = a.order;
    let mut joins = 0;
    let mut device: Option<String> = None;
    let mut done = false;
    while let Some(line) = output.next_line().await.unwrap() {
        if line.starts_with("release:") || line.starts_with("settled:") {
            same_processes();
            let result = proof
                .as_mut()
                .unwrap()
                .exchange(&line, &a_sid, &host, device.as_ref().unwrap())
                .await;
            input
                .write_all(format!("{result}\n").as_bytes())
                .await
                .unwrap();
            continue;
        }
        match line.as_str() {
            "paired" => {
                assert!(device.is_none());
                let db = DB.lock().unwrap();
                assert_eq!(pairing::device_count(&db), 1);
                let id: String = db
                    .query_row("SELECT id FROM remote_devices WHERE revoked=0", [], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert!(pairing::device_valid(
                    &db,
                    &id,
                    chrono::Utc::now().timestamp_millis()
                ));
                device = Some(id);
            }
            "grantA" | "grantB" | "revoke" => {
                assert!(proof.is_none() || line == "grantA");
                let id = device.as_ref().unwrap();
                let enabled = line != "revoke";
                let sid = if line == "grantB" { &b_sid } else { &a_sid };
                commands::set_antigravity_dev_test(
                    enabled,
                    if enabled { sid.clone() } else { String::new() },
                    enabled.then(|| id.clone()),
                    None,
                )
                .await
                .unwrap();
                let db = DB.lock().unwrap();
                for target in [&a_sid, &b_sid] {
                    assert_eq!(
                        setup::dev_authorized(&db, &ledger::device_key(id), &host, target),
                        enabled && target == sid
                    );
                }
            }
            "healthy" | "offline" if cycle => {
                use std::io::Read;
                same_processes();
                assert_eq!(FAULT.load(Ordering::SeqCst), 0);
                if line == "healthy" {
                    assert!(link.is_none() && joins < 2);
                    let mut socket =
                        TcpStream::connect_timeout(&s.addr, Duration::from_secs(3)).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let mut ack = [0];
                    socket.read_exact(&mut ack).unwrap();
                    joins += 1;
                    assert_eq!(ack, [joins]);
                    link = Some(socket);
                    stage("b14.peer.joined");
                } else {
                    let mut socket = link.take().unwrap();
                    socket.shutdown(std::net::Shutdown::Write).unwrap();
                    assert_eq!(socket.read(&mut [0]).unwrap(), 0);
                    drop(socket);
                    stage("b14.peer.disconnected");
                }
                publish_frame("window-a", "idle");
                let next = statusline::live_view(
                    &hook_listener::default_events_dir(),
                    s.pid,
                    view::seconds(s.born),
                )
                .unwrap();
                assert_eq!(next.frame.conversation_id, "window-a");
                assert!(next.order > order);
                order = next.order;
                same_processes();
                stage("b14.peer.same-processes.new-frame");
            }
            "missing" => FAULT.store(31, Ordering::SeqCst),
            "offline" => FAULT.store(3, Ordering::SeqCst),
            "healthy" => {
                FAULT.store(0, Ordering::SeqCst);
                publish_frame("window-a", "idle");
                b.publish("window-b");
            }
            "done" => {
                done = true;
                break;
            }
            _ => {
                assert!(
                    line.starts_with("evidence.")
                        && line.len() < 200
                        && line
                            .bytes()
                            .all(|x| x.is_ascii_alphanumeric() || b"._-".contains(&x))
                );
                println!("R6|b14.{line}");
                continue;
            }
        }
        println!("R6|b14.{line}");
        input.write_all(b"ok\n").await.unwrap();
    }
    drop(input);
    let success = child.wait().await.unwrap().success();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
    if cycle && done {
        same_processes();
        assert!(joins == 2 && link.is_some());
        stage("b14.peer.same-processes.two-joins");
    }
    if proof.is_some() {
        same_processes();
        assert_eq!(scan_bus::scan_total(), 0);
        assert_eq!(PAIRS.load(Ordering::SeqCst), 1);
        println!(
            "R6|b14.whole.writes.{}.settled.{}",
            WRITES.load(Ordering::SeqCst),
            whole::SETTLED.load(Ordering::SeqCst)
        );
        assert!(
            success
                && done
                && whole::SETTLED.load(Ordering::SeqCst) == 2
                && WRITES.load(Ordering::SeqCst) == 4
        );
        drop(b);
        stage("b14.closed");
        return;
    }
    drop(b);
    assert_eq!(WRITES.load(Ordering::SeqCst), 0);
    assert_eq!(scan_bus::scan_total(), 0);
    let db = DB.lock().unwrap();
    for table in ["agy_actions", "agy_http_actions"] {
        assert_eq!(
            db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    assert!(!s.home.join("delivery.started").exists());
    stage("b14.scan0.post0.actions0.delivery0");
    assert!(success && done, "浏览器未完成只读断言");
    assert_eq!(PAIRS.load(Ordering::SeqCst), 1);
    stage("b14.closed");
}
