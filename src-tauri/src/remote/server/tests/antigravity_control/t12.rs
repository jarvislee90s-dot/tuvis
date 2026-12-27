use super::*;
use crate::{
    database::dao::antigravity_control as ledger, services::antigravity_control::receipt,
    session::ProcessForm,
};
use std::io::Write;

const CONFIRM: &str = "/m/api/v1/antigravity/confirm";
fn confirmation(kind: &str) -> String {
    json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"actionId":"a1","kind":kind}).to_string()
}

struct Registered {
    device: String,
    scope: String,
    view: String,
    body: String,
}

impl Registered {
    fn target<'a>(&'a self, h: &'a Harness) -> receipt::Target<'a> {
        receipt::Target {
            dir: h._dir.path(),
            root: "a",
            form: ProcessForm::Cli,
            scope: &self.scope,
            view: &self.view,
        }
    }
    fn key(&self) -> ledger::ActionKey<'_> {
        (&self.device, TEST_HOST_ID, "a1")
    }
    fn new(h: &Harness, legacy: bool, launch: evidence::Topology) -> Self {
        let cookie = h.cookie.trim_start_matches("mam_device=");
        let device = ledger::device_key(cookie);
        if legacy {
            h.fixture().target.lock().unwrap().peer.binding.config =
                h._dir.path().canonicalize().unwrap();
        }
        let mut t = h.fixture().target.lock().unwrap().clone();
        t.device = device.clone();
        t.host = TEST_HOST_ID.into();
        t.pairing = h.state.store.with(|c| ledger::grant(c, cookie).unwrap()) as u64;
        t.listener = h.rt.epoch;
        t.launch = launch;
        let (scope, view, fingerprint) = transport::binding(&t, "ping", &[], false);
        let a = ledger::NewAction {
            device: device.clone(),
            device_name: "owner".into(),
            host: t.host.clone(),
            action: "a1".into(),
            session: SID.into(),
            scope: scope.clone(),
            view: view.clone(),
            kind: "send".into(),
            fingerprint,
            phase: "reserved".into(),
            created_ms: 1,
        };
        let reg = Self {
            device,
            scope,
            view,
            body: ledger::digest("dev-body", &["ping"]),
        };
        h.state.store.with(|c|{
            if legacy {
                // R5 没有根等待表，投递身份只有 physical 与 tool_epoch。先在旧表登记，再走启动迁移。
                c.execute_batch("DROP TRIGGER agy_send_hold_release; DROP TABLE agy_send_holds; DROP TABLE agy_delivery_identity;
                    CREATE TABLE agy_delivery_identity(device TEXT NOT NULL,host TEXT NOT NULL,action TEXT NOT NULL,physical TEXT NOT NULL,tool_epoch INTEGER NOT NULL,
                    PRIMARY KEY(device,host,action), FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action) ON DELETE CASCADE);").unwrap();
                assert_eq!(ledger::reserve(c,&a).unwrap(),ledger::Reservation::Fresh);
                // 按 R5 固定字段顺序独立重算，避免与本代 binding 同步漂移。
                let hex=|bytes:&[u8]|bytes.iter().map(|b|format!("{b:02x}")).collect::<String>();
                let scope=ledger::digest("scope",&[&t.host,"cli",&hex(&t.workspace),&format!("{}:{}",t.peer.service.pid,t.peer.service.born),&t.peer.root]);
                assert_eq!(scope,a.scope);
                let old_view=|listener:u64,settings:u64|ledger::digest("view",&[&scope,&t.peer.view.pid.to_string(),&t.peer.view.born.to_string(),&hex(&t.program),&t.pairing.to_string(),&listener.to_string(),&settings.to_string(),&format!("{:?}",t.launch)]);
                assert_eq!(a.view,old_view(t.listener,t.settings));
                let physical=old_view(0,0);
                c.execute("INSERT INTO agy_delivery_identity VALUES(?1,?2,?3,?4,?5)",rusqlite::params![a.device,a.host,a.action,physical,ledger::tool_epoch(c).unwrap()]).unwrap();
            } else {
                assert!(transport::reserve_direct(c,&a,&t).unwrap().is_ok());
            }
            c.execute("INSERT INTO agy_http_actions(device,host,action,request_digest,token_digest,pairing) VALUES(?1,?2,?3,'r','t',?4)",rusqlite::params![a.device,a.host,a.action,t.pairing as i64]).unwrap();
            ledger::record_dev_body(c,reg.key(),&reg.body).unwrap();
            assert!(receipt::begin(c,reg.key(),&reg.target(h)).unwrap());
            if legacy {
                assert!(ledger::settle(c,reg.key(),"dispatching","unknown",None).unwrap());
                ledger::init_control(c).unwrap();
                ledger::init_control(c).unwrap();
                assert!(ledger::primary_start(c).unwrap());
            }
        });
        reg
    }
}

fn append(h: &Harness, chunk: &str) {
    std::fs::OpenOptions::new()
        .append(true)
        .open(h._dir.path().join("brain/a").join(transcript::LOG))
        .unwrap()
        .write_all(chunk.as_bytes())
        .unwrap();
}
fn row(index: u64, body: &str) -> String {
    format!(
        "{}\n",
        json!({"step_index":index,"type":"USER_INPUT","status":"DONE","content":body,"source":"USER_EXPLICIT","created_at":"2026-12-26T05:30:27Z"})
    )
}

#[tokio::test]
async fn agy_r6_t12_01_match() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let wrapped="<USER_REQUEST>\nping\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-26T13:30:27+08:00.\n</ADDITIONAL_METADATA>";
    // 原无 ID 行被同索引不同内容覆盖是冲突，带同一原生 ID 的换号修订另验。
    for (suffix, want) in [
        (row(1, "ping"), "observed"),
        (row(1, wrapped), "observed"),
        (row(0, "ping"), "unknown"),
        (format!("{}{}", row(1, "ping"), row(2, wrapped)), "unknown"),
        (format!("{}{{bad}}\n", row(1, "ping")), "unknown"),
    ] {
        let h = Harness::new();
        let _reg = Registered::new(&h, false, evidence::Topology::AutoStart);
        append(&h, suffix.trim_end());
        assert_eq!(h.call(GET, None, 200).await["state"], "checking");
        append(&h, "\n");
        assert_eq!(h.call(GET, None, 200).await["state"], want, "{suffix}");
        assert_eq!(h.count(), 0);
    }
    let h = Harness::new();
    let before = row(1, "before").replace("{", r#"{"message_id":"old","#);
    append(&h, &before);
    let _reg = Registered::new(&h, false, evidence::Topology::AutoStart);
    append(&h, &row(2, "ping").replace("{", r#"{"message_id":"old","#));
    assert_eq!(h.call(GET, None, 200).await["state"], "checking");
    // 另一个同根窗口同样可能输入该内容，不能以唯一同文行认定归属。
    h.fixture().target.lock().unwrap().peer.facts.window.refusal = Some("multiple_owners");
    append(&h, &row(3, "ping"));
    assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
    h.fixture().target.lock().unwrap().peer.facts.window.refusal = None;
    let conflict = h.call(GET, None, 200).await;
    assert_eq!(conflict["state"], "unknown");
    assert_eq!(conflict["reasonCode"], "evidence_conflict");
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_r6_t12_02_confirm_duplicate() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for get_first in [true, false] {
        let h = Harness::new();
        let reg = Registered::new(&h, false, evidence::Topology::AutoStart);
        append(&h, &row(1, "ping"));
        assert_eq!(h.call(GET, None, 200).await["state"], "observed");
        h.degraded.store(true, Ordering::Release);
        h.call(GET, None, 503).await;
        h.degraded.store(false, Ordering::Release);
        assert_eq!(h.call(GET, None, 200).await["state"], "observed");
        append(&h, &row(2, "ping"));
        if get_first {
            assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
        }
        h.call(CONFIRM, Some(&confirmation("observed")), 409).await;
        let conflict = h.call(GET, None, 200).await;
        assert_eq!(conflict["reasonCode"], "evidence_conflict");
        assert_eq!(
            h.state.store.with(|c| ledger::phase(c, reg.key()).unwrap()),
            "unknown"
        );
        assert_eq!(h.call(VIEW, None, 200).await["sendState"], "action_pending");
        assert_eq!(
            h.call(CONFIRM, Some(&confirmation("notObserved")), 200)
                .await["manualNotObserved"],
            true
        );
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_r6_t12_02_confirm() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (state, kind, flag) in [
        ("observed", "observed", "manualConfirmed"),
        ("unknown", "notObserved", "manualNotObserved"),
    ] {
        let h = Harness::new();
        let reg = Registered::new(&h, false, evidence::Topology::AutoStart);
        h.state
            .store
            .with(|c| assert!(ledger::settle(c, reg.key(), "dispatching", state, None).unwrap()));
        set_confirm_lane(&h, &reg.scope, &reg.device, Some("a1"));
        let body = confirmation(kind);
        let before = confirm_audit_count(&h);
        // SQLite 临时视图只遮蔽查询，不删除真实登记、等待和审计。模拟已登记后的异常 404。
        assert_eq!(h.call(GET, None, 200).await["state"], state);
        h.state.store.with(|c| {
            c.execute_batch(
                "CREATE TEMP VIEW agy_actions AS SELECT * FROM main.agy_actions WHERE 0",
            )
            .unwrap()
        });
        h.call(GET, None, 404).await;
        h.call(CONFIRM, Some(&body), 409).await;
        h.state
            .store
            .with(|c| c.execute_batch("DROP VIEW temp.agy_actions").unwrap());
        assert_eq!(before, confirm_audit_count(&h));
        assert!(h.waiting());
        h.state.store.with(|c|c.execute_batch("CREATE TRIGGER ignore_confirm BEFORE UPDATE OF reason ON agy_actions BEGIN SELECT RAISE(IGNORE); END;").unwrap());
        h.call(CONFIRM, Some(&body), 503).await;
        assert_eq!(before, confirm_audit_count(&h));
        assert!(h.waiting());
        h.state
            .store
            .with(|c| c.execute_batch("DROP TRIGGER ignore_confirm;").unwrap());
        let confirmed = h.call(CONFIRM, Some(&body), 200).await;
        assert_eq!(confirmed["state"], state);
        assert_eq!(confirmed[flag], true);
        append(&h, &row(1, "ping"));
        assert_eq!(h.call(GET, None, 200).await, confirmed);
        assert!(!h.waiting());
        assert_eq!(h.count(), 0);
    }
    let h = Harness::new();
    let post = h.action().await.to_string();
    h.call(GET, None, 404).await;
    h.call(CONFIRM, Some(&confirmation("notObserved")), 409)
        .await;
    let original = h.call(POST, Some(&post), 200).await;
    assert_eq!(h.call(POST, Some(&post), 200).await, original);
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_r6_t12_04_race() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new();
    let reg = Registered::new(&h, false, evidence::Topology::AutoStart);
    let (started, ready) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let store = h.state.store.clone();
    let path = h._dir.path().to_owned();
    let device = reg.device.clone();
    let scope = reg.scope.clone();
    let view = reg.view.clone();
    let body = reg.body.clone();
    let worker = std::thread::spawn(move || {
        let target = receipt::Target {
            dir: &path,
            root: "a",
            form: ProcessForm::Cli,
            scope: &scope,
            view: &view,
        };
        let mut first = true;
        receipt::reconcile_observed(
            &store,
            (&device, TEST_HOST_ID, "a1"),
            &target,
            &body,
            false,
            || {
                if first {
                    first = false;
                    started.send(()).unwrap();
                    wait.recv_timeout(std::time::Duration::from_secs(8))
                        .unwrap();
                }
                true
            },
        )
        .unwrap()
    });
    ready
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    append(&h, &row(1, "ping"));
    let snapshot = h.call(GET, None, 200).await;
    let mut reads = 0;
    let final_read = receipt::reconcile_observed_evidence(
        &h.state.store,
        reg.key(),
        &reg.target(&h),
        &reg.body,
        false,
        || {
            reads += 1;
            true
        },
    )
    .unwrap();
    release.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), "observed");
    assert_eq!(snapshot["state"], "checking");
    assert_eq!(reads, 0);
    assert!(!final_read.confirmed);
    h.rt = Arc::new(pending_tests::shared_runtime(&h));
    h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    assert_eq!(h.call(GET, None, 200).await["state"], "observed");
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_r6_t12_06_two_gates() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for exit_first in [true, false] {
        let h = Harness::new();
        let other = paired_cookie(&h.state, "other");
        let ticket = check(&h.app, VIEW, Some(&other), None, 200).await;
        let mut post = send_from(&ticket);
        post["actionId"] = json!("second");
        let reg = Registered::new(&h, false, evidence::Topology::AutoStart);
        append(&h, &row(1, "ping"));
        assert_eq!(h.call(GET, None, 200).await["state"], "observed");
        let mut permit = Some(transport::Permit::take().unwrap());
        // 内存接受端没有外部子进程。显式结清本代预占，单独 drop 内存许可不能移除持久保护。
        let prepared = h
            .state
            .store
            .with(|c| ledger::client::current(c).unwrap().unwrap().0);
        let release = || {
            h.state.store.with(|c| {
                let tx = c.unchecked_transaction().unwrap();
                assert!(ledger::client::busy(&tx).unwrap());
                assert!(prepared
                    .complete(&tx, "notCreated", None, None, false)
                    .unwrap());
                assert!(!prepared
                    .complete(&tx, "notCreated", None, None, false)
                    .unwrap());
                assert!(!ledger::client::busy(&tx).unwrap());
                tx.commit().unwrap();
            })
        };
        let body = confirmation("observed");
        check(&h.app, CONFIRM, Some(&other), Some(&body), 409).await;
        if exit_first {
            drop(permit.take());
            release();
        } else {
            h.call(CONFIRM, Some(&body), 200).await;
        }
        for cookie in [&h.cookie, &other] {
            let view = check(&h.app, VIEW, Some(cookie), None, 200).await;
            assert_ne!(view["sendState"], "ready");
            assert!(!view["allowed"].as_array().unwrap().contains(&json!("send")));
        }
        let response = h
            .app
            .clone()
            .oneshot(req_raw("POST", POST, Some(&other), Some(&post.to_string())))
            .await
            .unwrap();
        match response.status().as_u16() {
            409 => {}
            200 => {
                let rejected: Value = serde_json::from_str(&body_string(response).await).unwrap();
                assert_eq!(rejected["state"], "notSent");
                let phase = h.state.store.with(|c| {
                    c.query_row(
                        "SELECT phase FROM agy_actions WHERE action='second'",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .unwrap()
                });
                assert_eq!(phase, "notSent");
            }
            other => panic!("unexpected status {other}"),
        }
        assert_eq!(h.count(), 0);
        if exit_first {
            h.call(CONFIRM, Some(&body), 200).await;
        } else {
            drop(permit.take());
            release();
        }
        assert_eq!(h.call(GET, None, 200).await["manualConfirmed"], true);
        assert_eq!(
            h.state.store.with(|c| ledger::phase(c, reg.key()).unwrap()),
            "observed"
        );
        let ready = check(&h.app, VIEW, Some(&other), None, 200).await;
        assert_eq!(ready["sendState"], "ready");
        let mut next = send_from(&ready);
        next["actionId"] = json!("fresh");
        check(&h.app, POST, Some(&other), Some(&next.to_string()), 200).await;
        assert_eq!(h.count(), 1);
    }
}

#[tokio::test]
async fn agy_r6_t12_07_legacy_owner() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (old, actual) in [
        (
            evidence::Topology::AutoStart,
            evidence::Topology::ExplicitServer,
        ),
        (
            evidence::Topology::AttachConnected,
            evidence::Topology::AgentView,
        ),
    ] {
        let h = Harness::new();
        let _reg = Registered::new(&h, true, old);
        h.fixture().target.lock().unwrap().launch = actual;
        let other = paired_cookie(&h.state, "other");
        append(&h, &row(1, "ping"));
        check(&h.app, GET, Some(&other), None, 404).await;
        check(
            &h.app,
            CONFIRM,
            Some(&other),
            Some(&confirmation("notObserved")),
            409,
        )
        .await;
        let original = h.fixture().target.lock().unwrap().clone();
        for n in 0..6 {
            let mut changed = original.clone();
            match n {
                0 => changed.peer.view.born += 1,
                1 => changed.peer.service.born += 1,
                2 => changed.peer.root.push('b'),
                3 => changed.program = [42; 32],
                4 => changed.peer.binding.config.push("moved"),
                _ => changed.workspace = [42; 32],
            }
            *h.fixture().target.lock().unwrap() = changed;
            assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
        }
        *h.fixture().target.lock().unwrap() = original;
        assert_eq!(h.call(GET, None, 200).await["state"], "observed");
        assert_eq!(h.count(), 0);
    }
    for legacy in [true, false] {
        let h = Harness::new();
        let _reg = Registered::new(&h, legacy, evidence::Topology::AutoStart);
        {
            let mut target = h.fixture().target.lock().unwrap();
            target.launch = evidence::Topology::ExplicitServer;
            target.peer.binding.config = h._dir.path().canonicalize().unwrap();
        }
        if legacy {
            h.state
                .store
                .with(|c| c.execute_batch("DELETE FROM agy_watermarks").unwrap());
        }
        append(&h, &row(1, "ping"));
        assert_ne!(h.call(GET, None, 200).await["state"], "observed");
    }
}

fn assert_unconfirmed_hold(h: &Harness) {
    h.state.store.with(|c| {
        let (held, confirmed): (i64, bool) = c
            .query_row(
                "SELECT (SELECT count(*) FROM agy_send_holds WHERE action='a1'),
                    coalesce(reason='manualConfirm',0) FROM agy_actions WHERE action='a1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((held, confirmed), (1, false));
    });
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_r6_t12_01_partial_competition() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let _reg = Registered::new(&h, false, evidence::Topology::AutoStart);
    h.fixture().target.lock().unwrap().peer.facts.window.refusal = Some("multiple_owners");
    let other = row(2, "other");
    append(&h, &format!("{}{{", row(1, "ping")));
    let conflict = h.call(GET, None, 200).await;
    assert_eq!(conflict["state"], "unknown");
    assert_eq!(conflict["reasonCode"], "evidence_conflict");
    h.fixture().target.lock().unwrap().peer.facts.window.refusal = None;
    append(&h, &other[1..]);
    assert_eq!(h.call(GET, None, 200).await, conflict);
    h.call(CONFIRM, Some(&confirmation("observed")), 409).await;
    assert_unconfirmed_hold(&h);
}

#[tokio::test]
async fn agy_r6_t12_02_partial_duplicate() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for get_first in [false, true] {
        let h = Harness::new();
        let _reg = Registered::new(&h, false, evidence::Topology::AutoStart);
        append(&h, &row(1, "ping"));
        assert_eq!(h.call(GET, None, 200).await["state"], "observed");
        append(&h, &format!("{}{{", row(2, "ping")));
        if get_first {
            assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
        }
        h.call(CONFIRM, Some(&confirmation("observed")), 409).await;
        let now = h.call(GET, None, 200).await;
        assert_eq!(now["state"], "unknown");
        assert_eq!(now["reasonCode"], "evidence_conflict");
        assert_ne!(now["manualConfirmed"], true);
        assert_unconfirmed_hold(&h);
    }
}

#[tokio::test]
async fn agy_r6_t12_02_partial_busy_and_conflict_write_failure() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let reg = Registered::new(&h, false, evidence::Topology::AutoStart);
    append(&h, &row(1, "ping"));
    assert_eq!(h.call(GET, None, 200).await["state"], "observed");
    append(&h, &format!("{}{{", row(2, "ping")));
    let body = confirmation("observed");
    let lock = receipt::reconcile_singleflight_claim(&(
        reg.device.clone(),
        TEST_HOST_ID.into(),
        "a1".into(),
    ))
    .unwrap();
    h.call(CONFIRM, Some(&body), 503).await;
    assert_unconfirmed_hold(&h);
    drop(lock);
    h.state.store.with(|c|c.execute_batch("CREATE TRIGGER ignore_conflict BEFORE UPDATE OF reason ON agy_actions WHEN NEW.reason='evidence_conflict' BEGIN SELECT RAISE(IGNORE); END").unwrap());
    h.call(CONFIRM, Some(&body), 503).await;
    assert_unconfirmed_hold(&h);
    h.state
        .store
        .with(|c| c.execute_batch("DROP TRIGGER ignore_conflict").unwrap());
    h.call(CONFIRM, Some(&body), 409).await;
    assert_unconfirmed_hold(&h);
}
