//! T14 仅在已绑定的隔离影子进程中观察故障。不提供手动释放资源的入口。
use super::*;

pub(super) async fn orphaned(app: &Router, sid: &str, host: &str, owner: &str, second: &str) {
    let s = shadow();
    assert_eq!(client::mode(), "decline");
    let (lease, pid, birth) = {
        let c = DB.lock().unwrap();
        let (lease, None, None, false) = ledger::client::current(&c).unwrap().unwrap() else {
            panic!("未命中已消费且无出生的原代")
        };
        let (pid,birth):(u32,i64)=c.query_row("SELECT supervisor,supervisor_birth FROM agy_client_lease WHERE consumed=1 AND phase='launching'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        (lease, pid, birth as u64)
    };
    let until = Instant::now() + Duration::from_secs(4);
    while view::process(pid).is_some_and(|p| p.born == birth) {
        assert!(Instant::now() < until, "原监督者未退出");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stage("cut.i4.owner-lost");
    {
        let mut c = DB.lock().unwrap();
        assert!(!lease.reconcile_owner_exited(&c).unwrap());
        let mut previous = lease.clone();
        previous.generation.push_str("-previous");
        let tx = c.transaction().unwrap();
        assert!(!previous
            .complete(&tx, "exitObserved", None, None, false)
            .unwrap());
        tx.commit().unwrap();
    }
    stage("cut.i4.foreign-rejected");
    let mut b = Twin::join(false);
    WINDOW_B.set((b.child.id(), b.born)).unwrap();
    b.publish("window-b");
    let frame = statusline::live_view(
        &hook_listener::default_events_dir(),
        b.child.id(),
        view::seconds(b.born),
    )
    .unwrap();
    let b_sid = format!(
        "agy:cli:{}:{}:window-b",
        view::seconds(b.born),
        b.child.id()
    );
    let path = s
        .home
        .join(".gemini/antigravity-cli/brain/window-b")
        .join(transcript::LOG);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut row = formal_input(0, frame.order);
    row["conversation_id"] = json!("window-b");
    fs::write(path, format!("{row}\n")).unwrap();
    s.windows.store(2, Ordering::SeqCst);
    for target in [sid, b_sid.as_str()] {
        if target == b_sid {
            commands::set_antigravity_dev_test(true, target.into(), None, Some(true))
                .await
                .unwrap();
        }
        for cookie in [owner, second] {
            let page = get(
                app,
                &format!("antigravity/view?expected_host_id={host}&session_id={target}"),
                cookie,
            )
            .await;
            assert_eq!(
                page["reason"], "permit_busy",
                "未命中原代占位：{:?}",
                page["reason"]
            );
            assert!(
                page["binding"].is_null()
                    && !page["allowed"].as_array().unwrap().contains(&json!("send"))
            );
        }
    }
    let c = DB.lock().unwrap();
    let (current, None, None, false) = ledger::client::current(&c).unwrap().unwrap() else {
        panic!("原代占位已改变")
    };
    assert!(current.generation == lease.generation && current.action == lease.action);
    assert!(!s.home.join("delivery.started").exists());
    stage("cut.i4.blocked");
}

pub(super) async fn stale(app: &Router, receipt: &str, cookie: &str, confirm: Value) {
    use std::io::Write;
    let path = shadow()
        .home
        .join(".gemini/antigravity-cli/brain/window-a")
        .join(transcript::LOG);
    let mut row = formal_input(2, chrono::Utc::now().timestamp_micros() as u64);
    row["content"] = json!("r6-probe");
    writeln!(
        fs::OpenOptions::new().append(true).open(path).unwrap(),
        "{row}"
    )
    .unwrap();
    publish_frame("window-a", "idle");
    assert_eq!(
        request(app, "antigravity/confirm", cookie, Some(confirm))
            .await
            .status(),
        409
    );
    let current = get(app, receipt, cookie).await;
    assert_eq!(current["reasonCode"], "evidence_conflict");
    assert_ne!(current["manualConfirmed"], true);
    stage("cut.stale.rejected");
}

pub(super) async fn other_root(app: &Router, receipt: &str, cookie: &str) {
    let s = shadow();
    let path = s
        .home
        .join(".gemini/antigravity-cli/brain/window-b")
        .join(transcript::LOG);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut row = formal_input(1, chrono::Utc::now().timestamp_micros() as u64);
    row["conversation_id"] = json!("window-b");
    row["content"] = json!("r6-probe");
    fs::write(path, format!("{row}\n")).unwrap();
    publish_frame("window-b", "idle");
    let frame = statusline::live_view(
        &hook_listener::default_events_dir(),
        s.pid,
        view::seconds(s.born),
    )
    .unwrap();
    let current = crate::services::antigravity_control::peer::resolve(&frame, &s.home)
        .await
        .unwrap();
    assert_ne!(current.service.pid, s.service);
    assert_eq!(current.root, "window-b");
    let old = get(app, receipt, cookie).await;
    assert!(matches!(
        old["state"].as_str(),
        Some("checking" | "unknown")
    ));
    assert_ne!(old["manualConfirmed"], true);
    assert_eq!(
        DB.lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM agy_send_holds WHERE action='a11'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    stage("cut.other-root.unsettled");
}
