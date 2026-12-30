use super::*;
use crate::services::opencode_native::outbox::{
    arm_worker_callback_hold_for_tests, WorkerCallbackHold,
};

const A: &str = "act_queue_first";
const B: &str = "act_queue_second";
impl Rig {
    fn queue_turn(&self, busy: i64, user: Value, end: Option<&str>) {
        fs::write(self.root.join("busy"), busy.to_string()).unwrap();
        fs::write(self.root.join("sent"), user.to_string()).unwrap();
        if let Some(outcome) = end {
            fs::write(self.root.join("idle"), "").unwrap();
            fs::write(self.root.join("queue-end"),json!([
                {"id":"msg_idle","type":"idle","outcome":outcome,"time":{"created":busy+2}},
                {"id":"msg_assistant","type":"assistant","text":"done","parentID":user["id"],"time":{"created":busy+1}}
            ]).to_string()).unwrap();
        }
    }
    async fn queue_post(&self, id: &str, view: &Value, action: &str) -> Value {
        let body = send_payload(
            action,
            SID,
            view["bindingToken"].as_str().unwrap(),
            action,
            "queue",
            vec![],
        );
        let (status, receipt) = post_action(
            &self.app,
            Some(id),
            body,
            view["capabilityRevision"].as_str(),
            None,
            None,
        )
        .await;
        assert_eq!(status, 200, "{receipt}");
        receipt
    }
    async fn queue_flush(&self, action: &str) -> String {
        let scope = self
            .hub
            .store()
            .with(|conn| crate::database::dao::opencode_outbox::windows_action_scope(conn, action))
            .unwrap()
            .unwrap()
            .0;
        let session = make_session(
            SID,
            &self.root.join("project"),
            if action == B { self.b.pid } else { self.a.pid },
        );
        let epoch = self.hub.outbox_runtime().epoch.load(Ordering::SeqCst);
        format!(
            "{:?}",
            self.hub
                .flush_outbox_scoped(&session, epoch, Some(&scope))
                .await
        )
    }
    fn queue_sent(&self) -> Value {
        serde_json::from_slice(&fs::read(self.root.join("sent")).unwrap()).unwrap()
    }
}
enum Competition {
    Single,
    Busy,
    Later,
}
async fn compete(case: Competition) {
    let shared = !matches!(case, Competition::Single);
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let user = json!({"id":"msg_busy","type":"user","text":"busy","time":{"created":100}});
    rig.queue_turn(100, user.clone(), None);
    let (a, bid, b) = if shared {
        rig.shared_views().await
    } else {
        (rig.view().await, String::new(), Value::Null)
    };
    let hold = Arc::new(WorkerCallbackHold::new());
    arm_worker_callback_hold_for_tests(hold.clone());
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "queued");
    tokio::time::timeout(Duration::from_secs(8), hold.reached.notified())
        .await
        .unwrap();
    if matches!(case, Competition::Busy) {
        assert_eq!(rig.queue_post(&bid, &b, B).await["state"], "queued");
    }
    assert_eq!(rig.writes(), 0);
    rig.queue_turn(100, user, Some("succeeded"));
    if matches!(case, Competition::Later) {
        let (_, _, fresh) = rig.shared_views().await;
        let receipt = rig.queue_post(&bid, &fresh, B).await;
        assert_eq!(receipt["state"], "queued", "{receipt}");
        assert_eq!(rig.writes(), 0, "空闲后到的普通消息不抢已合格队首");
        assert_eq!(rig.queue_view(&bid, &fresh).await["items"][0]["text"], B);
    }
    let results = if shared {
        tokio::join!(rig.queue_flush(B), rig.queue_flush(A))
    } else {
        (String::new(), rig.queue_flush(A).await)
    };
    assert_eq!(rig.writes(), 1, "{results:?}");
    let first = rig.queue_sent();
    assert_eq!(first["text"], A);
    if shared {
        rig.queue_flush(B).await;
        assert_eq!(rig.writes(), 1);
        // 即使当前页已经出现关联的结束段，若忙戳仍停在认领基线，也不能续派。
        rig.queue_turn(100, first.clone(), Some("succeeded"));
        rig.queue_flush(B).await;
        assert_eq!(rig.writes(), 1);
        rig.queue_turn(200, first, Some("succeeded"));
        let result = rig.queue_flush(B).await;
        assert_eq!(rig.writes(), 2, "{result}");
        assert_eq!(rig.queue_sent()["text"], B);
    }
    hold.release.notify_one();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_single() {
    compete(Competition::Single).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_shared() {
    compete(Competition::Busy).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_idle_after_eligible_head() {
    compete(Competition::Later).await
}

impl Rig {
    async fn queue_view(&self, id: &str, v: &Value) -> Value {
        let (status, queue) = get_json_with_binding(
            &self.app,
            &format!("/m/api/v1/opencode/outbox?session_id={SID}&windowIdentity={id}"),
            v["bindingToken"].as_str().unwrap(),
        )
        .await;
        assert_eq!(status, 200, "{queue}");
        queue
    }
    async fn queue_control(
        &self,
        id: &str,
        v: &Value,
        action: &str,
        op: Value,
        row: Option<&str>,
    ) -> Value {
        let (status,value)=post_action(&self.app,Some(id),json!({"actionId":action,"sessionId":SID,"bindingToken":v["bindingToken"],"operation":op}),v["capabilityRevision"].as_str(),v["objectRevision"].as_str(),row).await;
        assert_eq!(status, 200, "{action} {value}");
        value
    }
}

#[derive(PartialEq)]
enum Case {
    Pause,
    Retract,
    Priority,
    Stop,
    StopFault,
    Fault,
}
async fn controls(case: Case) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let user = json!({"id":"msg_busy","type":"user","text":"busy","time":{"created":100}});
    rig.queue_turn(100, user.clone(), None);
    let (a, bid, b) = rig.shared_views().await;
    let hold = Arc::new(WorkerCallbackHold::new());
    arm_worker_callback_hold_for_tests(hold.clone());
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "queued");
    tokio::time::timeout(Duration::from_secs(8), hold.reached.notified())
        .await
        .unwrap();
    assert_eq!(rig.queue_post(&bid, &b, B).await["state"], "queued");
    let (a, _, b) = rig.shared_views().await;
    let qa = rig.queue_view(&rig.id, &a).await;
    let qb = rig.queue_view(&bid, &b).await;
    assert_eq!(qa["items"][0]["text"], A);
    assert_eq!(qb["items"][0]["text"], B);
    match case {
        Case::Pause => {
            let r=rig.queue_control(&rig.id,&a,"act_pause",json!({"kind":"set_outbox_paused","paused":true,"expectedRevision":qa["revision"]}),None).await;
            assert_eq!(r["state"], "settled", "{r}");
        }
        Case::Retract => {
            let r = rig
                .queue_control(
                    &rig.id,
                    &a,
                    "act_retract",
                    json!({"kind":"retract_outbox","targetActionId":A}),
                    qa["items"][0]["rowRevision"].as_str(),
                )
                .await;
            assert_eq!(r["state"], "settled", "{r}");
        }
        Case::Stop | Case::StopFault => {
            if case == Case::StopFault {
                // A 仍在等较早回合，B 等当前回合。停止按钮应同时制动两边。
                rig.hub.store().with(|c|c.execute("UPDATE opencode_outbox SET previous_turn_id='busy:50',turn_terminal_evidence='natural_end' WHERE action_id=?1",[A]).unwrap());
                rig.hub.store().with(|c|c.execute_batch("CREATE TRIGGER fail_terminal BEFORE UPDATE OF turn_terminal_evidence ON opencode_outbox WHEN NEW.turn_terminal_evidence='interrupted' BEGIN SELECT RAISE(ABORT,'simulated stop evidence failure'); END;").unwrap());
            }
            let r = rig
                .queue_control(
                    &rig.id,
                    &a,
                    "act_stop_queue",
                    json!({"kind":"stop_session"}),
                    None,
                )
                .await;
            assert_eq!(r["reasonCode"], "interrupted", "{r}");
        }
        Case::Priority | Case::Fault => {}
    }
    assert_eq!(rig.queue_view(&bid, &b).await["revision"], qb["revision"]);
    if case == Case::StopFault {
        // 延迟读取仍将停止认领后的新排队项归入同一忙戳。
        fs::remove_file(rig.root.join("idle")).unwrap();
        let current = rig.view().await;
        assert_eq!(
            rig.queue_post(&rig.id, &current, "act_late_stop").await["state"],
            "queued"
        );
        let held = rig.hub.store().with(|c| {
            c.query_row(
            "SELECT count(*) FROM opencode_outbox WHERE turn_terminal_evidence='stop_requested'",
            [], |r|r.get::<_,i64>(0)).unwrap()
        });
        assert_eq!(held, 3);
    }
    rig.queue_turn(100, user, Some("succeeded"));
    let before = usize::from(matches!(case, Case::Stop | Case::StopFault));
    assert_eq!(rig.writes(), before);
    if matches!(case, Case::Stop | Case::StopFault) {
        rig.queue_flush(A).await;
        rig.queue_flush(B).await;
        assert_eq!(rig.writes(), before, "停止后陈旧自然结束不得复活任一窗");
    }
    if case == Case::Fault {
        rig.hub.store().with(|c|c.execute_batch("CREATE TRIGGER fail_seq BEFORE UPDATE OF dispatch_seq_v1 ON opencode_outbox BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap());
        rig.queue_flush(A).await;
        rig.queue_flush(B).await;
        assert_eq!(rig.writes(), 0);
        rig.hub.store().with(|c|{
            let n:i64=c.query_row("SELECT count(*) FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id) WHERE a.state='queued' AND o.command_json IS NOT NULL AND o.dispatch_seq_v1 IS NULL",[],|r|r.get(0)).unwrap();
            assert_eq!(n,2);
            c.execute_batch("DROP TRIGGER fail_seq").unwrap();
        });
        rig.queue_flush(A).await;
        assert_eq!(rig.writes(), 1);
        hold.release.notify_one();
        return;
    }
    if matches!(case, Case::Priority | Case::Stop | Case::StopFault) {
        let (_, _, fresh) = rig.shared_views().await;
        let r = rig
            .queue_control(
                &bid,
                &fresh,
                "act_priority",
                json!({"kind":"prioritize_outbox","targetActionId":B,"expectedState":"idle"}),
                qb["items"][0]["rowRevision"].as_str(),
            )
            .await;
        assert!(
            matches!(r["state"].as_str(), Some("settled" | "confirmed")),
            "{r}"
        );
    } else {
        rig.queue_flush(A).await;
        rig.queue_flush(B).await;
    }
    assert_eq!(rig.writes(), before + 1);
    assert_eq!(rig.queue_sent()["text"], B);
    let seq = rig.hub.store().with(|c| {
        c.query_row(
            "SELECT dispatch_seq_v1 FROM opencode_outbox WHERE action_id=?1",
            [B],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    });
    assert_eq!(seq, 1);
    if case == Case::Pause {
        let a = rig.view().await;
        let current = rig.queue_view(&rig.id, &a).await;
        let r=rig.queue_control(&rig.id,&a,"act_resume",json!({"kind":"set_outbox_paused","paused":false,"expectedRevision":current["revision"]}),None).await;
        assert_eq!(r["state"], "settled", "{r}");
    }
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), before + 1);
    if matches!(case, Case::Priority | Case::Pause) {
        rig.queue_turn(200, rig.queue_sent(), Some("succeeded"));
        let result = rig.queue_flush(A).await;
        assert_eq!(rig.writes(), before + 2, "{result}");
        assert_eq!(rig.queue_sent()["text"], A);
    }
    hold.release.notify_one();
}
macro_rules! queue_case {
    ($name:ident,$case:ident) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            controls(Case::$case).await
        }
    };
}
queue_case!(r3_queue_recovery_pause, Pause);
queue_case!(r3_queue_recovery_retract, Retract);
queue_case!(r3_queue_recovery_priority, Priority);
queue_case!(r3_queue_recovery_stop, Stop);
queue_case!(r3_queue_recovery_stop_fault, StopFault);
queue_case!(r3_queue_recovery_fault, Fault);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_direct_membership() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let first = rig.view().await;
    assert_eq!(
        rig.queue_post(&rig.id, &first, A).await["state"],
        "confirmed"
    );
    let (_, bid, b) = rig.shared_views().await;
    let body = send_payload(
        B,
        SID,
        b["bindingToken"].as_str().unwrap(),
        B,
        "queue",
        vec![],
    );
    let (status, r) = post_action(
        &rig.app,
        Some(&bid),
        body,
        b["capabilityRevision"].as_str(),
        None,
        None,
    )
    .await;
    assert_eq!(rig.writes(), 1);
    assert!(status == 409 || r["state"] == "not_sent", "{status} {r}");
    assert!(rig.queue_view(&bid, &b).await["items"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_restart_and_other_sid() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let user = json!({"id":"msg_busy","type":"user","text":"busy","time":{"created":100}});
    rig.queue_turn(100, user.clone(), None);
    let (a, bid, b) = rig.shared_views().await;
    let hold = Arc::new(WorkerCallbackHold::new());
    arm_worker_callback_hold_for_tests(hold.clone());
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "queued");
    tokio::time::timeout(Duration::from_secs(8), hold.reached.notified())
        .await
        .unwrap();
    assert_eq!(rig.queue_post(&bid, &b, B).await["state"], "queued");
    rig.queue_turn(100, user, Some("succeeded"));
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 1);
    let first = rig.queue_sent();
    // 只在隔离夹具中模拟进程在认领后失去回执。关闭库、重新打开并执行旧代恢复。
    let DeviceStore::Owned(lock) = rig.hub.store() else {
        panic!("isolated database required")
    };
    {
        let mut c = lock.lock().unwrap();
        let db = rig.root.join("reopen.db");
        let other = persist_device(
            &c,
            &NewDevice {
                id: "other-device".into(),
                name: "other".into(),
                ua: "second-fixture".into(),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .unwrap();
        assert_eq!(other, "other-device");
        c.execute("UPDATE opencode_native_actions SET state='dispatching',native_id=NULL,dispatch_epoch='previous',device_id='other-device' WHERE action_id=?1",[A]).unwrap();
        c.execute("VACUUM INTO ?1", [db.to_str().unwrap()]).unwrap();
        *c = rusqlite::Connection::open(db).unwrap();
        crate::database::connection::configure_managed_connection(&c).unwrap();
        crate::database::migration::migrate(&c).unwrap();
        assert_eq!(
            crate::database::dao::opencode_actions::recover_dispatching_conn(&c, "new", 5).unwrap(),
            1
        );
    }
    rig.queue_turn(200, first, Some("succeeded"));
    rig.queue_flush(B).await;
    assert_eq!(rig.writes(), 1);
    rig.hub.store().with(|c|{
        let row:(String,i64,Option<String>)=c.query_row("SELECT state,dispatch_seq_v1,command_json FROM opencode_outbox JOIN opencode_native_actions USING(action_id) WHERE action_id=?1",[A],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(row,("unconfirmed".into(),1,None));
    });
    rig.hub.store().with(|c| {
        assert!(crate::remote::pairing::device_valid(
            c,
            "other-device",
            chrono::Utc::now().timestamp_millis()
        ));
        c.execute(
            "UPDATE opencode_native_actions SET reason_code='user_abandoned' WHERE action_id=?1",
            [A],
        )
        .unwrap();
    });
    rig.queue_flush(B).await;
    assert_eq!(rig.writes(), 1, "异端放弃不能让本端自动续派");
    rig.hub.store().with(|c| {
        crate::remote::pairing::revoke_device(c, "other-device").unwrap();
    });
    rig.queue_flush(B).await;
    assert_eq!(rig.writes(), 1, "未审计归档的撤权未知项仍须防重");
    fs::write(rig.root.join("third-session"), "").unwrap();
    let sid = "ses_queue_other";
    let third = Window::new(&rig.root, fixture_ports(&rig.root).0, sid).await;
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let opened = rig.hub.windows_opened_sessions_checked(sid).unwrap();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].pid, third.pid);
    let id = &opened[0].identity;
    let (status, v) = get_json(
        &rig.app,
        &format!("/m/api/v1/opencode/view?session_id={sid}&windowIdentity={id}"),
    )
    .await;
    assert_eq!(status, 200, "{v}");
    let body = send_payload(
        "act_third",
        sid,
        v["bindingToken"].as_str().unwrap(),
        "third",
        "queue",
        vec![],
    );
    let (status, reply) = post_action(
        &rig.app,
        Some(id),
        body,
        v["capabilityRevision"].as_str(),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["state"], "confirmed", "{reply}");
    assert_eq!(rig.writes(), 2);
    assert_eq!(rig.queue_sent()["text"], A);
    assert!(rig.root.join("third-sent").exists());
    hold.release.notify_one();
}

fn desktop(stamp: i64) -> Value {
    json!({"id":format!("desk_{stamp}"),"type":"user","text":"desktop","time":{"created":stamp}})
}
async fn hold_worker(rig: &Rig, view: &Value) -> Arc<WorkerCallbackHold> {
    let hold = Arc::new(WorkerCallbackHold::new());
    arm_worker_callback_hold_for_tests(hold.clone());
    assert_eq!(rig.queue_post(&rig.id, view, A).await["state"], "queued");
    tokio::time::timeout(Duration::from_secs(8), hold.reached.notified())
        .await
        .unwrap();
    hold
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_busy_becomes_idle() {
    initial_wait(false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_unknown_becomes_idle() {
    initial_wait(true).await;
}
async fn initial_wait(unknown: bool) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let view = rig.view().await;
    if unknown {
        fs::write(rig.root.join("unknown-activity"), "").unwrap();
    }
    let gate = rig.hub.arm_dispatch_final_pending_hold_for_tests();
    let post = rig.send(&view, A);
    tokio::time::timeout(Duration::from_secs(8), gate.started.notified())
        .await
        .unwrap();
    if unknown {
        fs::remove_file(rig.root.join("unknown-activity")).unwrap();
        fs::write(rig.root.join("idle"), "").unwrap();
    } else {
        rig.queue_turn(100, desktop(100), Some("interrupted"));
    }
    gate.release.notify_one();
    let (_, r) = post.await.unwrap();
    assert_eq!(rig.writes(), 0, "{r}");
    assert_eq!(r["state"], "queued");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_later_interruption() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let view = rig.view().await;
    let hold = hold_worker(&rig, &view).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.hub.store().with(|c|c.execute_batch("CREATE TRIGGER fail_seq BEFORE UPDATE OF dispatch_seq_v1 ON opencode_outbox BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap());
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0);
    rig.hub.store().with(|c| {
        assert_eq!(
            c.query_row(
                "SELECT turn_terminal_evidence FROM opencode_outbox WHERE action_id=?1",
                [A],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "natural_end"
        );
        c.execute_batch("DROP TRIGGER fail_seq").unwrap();
    });
    rig.queue_turn(200, desktop(200), Some("interrupted"));
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0, "旧自然结束不能越过较新中断");
    hold.release.notify_one();
}

impl Rig {
    async fn blocked_direct(&self, id: &str, v: &Value, action: &str) {
        let body = send_payload(
            action,
            SID,
            v["bindingToken"].as_str().unwrap(),
            action,
            "queue",
            vec![],
        );
        let (status, r) = post_action(
            &self.app,
            Some(id),
            body,
            v["capabilityRevision"].as_str(),
            None,
            None,
        )
        .await;
        assert_eq!(self.writes(), 1, "{r}");
        assert!(status == 409 || r["state"] == "not_sent", "{status} {r}");
    }
    fn record_page(&self, data: Value, partial: bool) {
        fs::write(self.root.join("mode-page"),json!({"data":data,"cursor":{"previous":null,"next":if partial{json!("more")}else{Value::Null}}}).to_string()).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_legacy_verify() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, bid, b) = rig.shared_views().await;
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "confirmed");
    rig.hub.store().with(|c|{
        c.execute("UPDATE opencode_native_actions SET state='unconfirmed',native_id=NULL WHERE action_id=?1",[A]).unwrap();
        c.execute_batch("DROP INDEX idx_opencode_outbox_dispatch_v1;
         ALTER TABLE opencode_outbox DROP COLUMN upstream_v1;
         ALTER TABLE opencode_outbox DROP COLUMN dispatch_seq_v1;
         ALTER TABLE opencode_outbox DROP COLUMN dispatch_busy_v1;").unwrap();
        crate::database::migration::migrate(c).unwrap();
    });
    rig.blocked_direct(&bid, &b, "act_before_verify").await;
    let response = rig
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/m/api/v1/opencode/actions/{A}/verify"))
                .header("cookie", COOKIE)
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let verified: Value = serde_json::from_str(&body_str(response).await).unwrap();
    assert_eq!(verified["state"], "confirmed", "{verified}");
    let (fresh, _, fresh_b) = rig.shared_views().await;
    rig.blocked_direct(&bid, &fresh_b, B).await;
    rig.blocked_direct(&rig.id, &fresh, "act_same").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_conflicting_history() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, bid, _) = rig.shared_views().await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "confirmed");
    let mut user = rig.queue_sent();
    user["turnId"] = json!("a_turn");
    user["time"]["created"] = json!(200);
    for (i, (busy, parent, finish, partial)) in [
        (200, "wrong", "stop", false),
        (100, "same", "aborted", false),
        (200, "same", "aborted", true),
        (200, "wrong", "aborted", false),
    ]
    .into_iter()
    .enumerate()
    {
        rig.queue_turn(busy, user.clone(), Some("succeeded"));
        let parent = if parent == "same" {
            user["id"].clone()
        } else {
            json!("another")
        };
        rig.record_page(json!([user,{"type":"assistant","id":"msg_reply","parentID":parent,"turnID":"a_turn","finish":finish,"text":"result","time":{"created":202}}]),partial);
        let (_, _, view) = rig.shared_views().await;
        rig.blocked_direct(&bid, &view, &format!("act_conflict_{i}"))
            .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_desktop_after_confirmed() {
    desktop_after_confirmed("auto").await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_desktop_direct() {
    desktop_after_confirmed("direct").await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_desktop_priority() {
    desktop_after_confirmed("priority").await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_desktop_stopped_priority() {
    desktop_after_confirmed("stopped").await
}
async fn desktop_after_confirmed(mode: &str) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, bid, _) = rig.shared_views().await;
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "confirmed");
    let mut user = rig.queue_sent();
    user["time"]["created"] = json!(100);
    rig.hub.store().with(|c|c.execute("UPDATE opencode_outbox SET started_turn_id='msg_act_queue_first',turn_terminal_evidence='natural_end' WHERE action_id=?1",[A]).unwrap());
    rig.queue_turn(200, desktop(200), None);
    let hold = Arc::new(WorkerCallbackHold::new());
    if mode != "direct" {
        let (_, _, b) = rig.shared_views().await;
        arm_worker_callback_hold_for_tests(hold.clone());
        assert_eq!(rig.queue_post(&bid, &b, B).await["state"], "queued");
        tokio::time::timeout(Duration::from_secs(8), hold.reached.notified())
            .await
            .unwrap();
    }
    let mut history = json!([user,{"type":"assistant","id":"ans_a","parentID":user["id"],"text":"done","time":{"created":101}},
        {"type":"idle","id":"idle_a","outcome":"succeeded","time":{"created":102}},desktop(200)]);
    if mode == "stopped" {
        rig.record_page(history, false);
        let (v, _, _) = rig.shared_views().await;
        let result = rig
            .queue_control(
                &rig.id,
                &v,
                "act_stop_d",
                json!({"kind":"stop_session"}),
                None,
            )
            .await;
        assert_eq!(result["reasonCode"], "interrupted", "{result}");
        rig.queue_flush(B).await;
        assert_eq!(rig.writes(), 2, "停止后只允许手动选择");
    } else {
        rig.queue_turn(200, desktop(200), Some("succeeded"));
        history.as_array_mut().unwrap().extend([
            json!({"type":"assistant","id":"ans_d","parentID":"desk_200","text":"done","time":{"created":201}}),
            json!({"type":"idle","id":"idle_d","outcome":"succeeded","time":{"created":202}})]);
        rig.record_page(history, false);
    }
    fs::write(rig.root.join("queue-replace-page"), "").unwrap();
    let (_, _, v) = rig.shared_views().await;
    match mode {
        "direct" => assert_eq!(rig.queue_post(&bid, &v, B).await["state"], "confirmed"),
        "priority" | "stopped" => {
            let queue = rig.queue_view(&bid, &v).await;
            let r = rig
                .queue_control(
                    &bid,
                    &v,
                    "act_desktop_priority",
                    json!({"kind":"prioritize_outbox","targetActionId":B,"expectedState":"idle"}),
                    queue["items"][0]["rowRevision"].as_str(),
                )
                .await;
            assert!(
                matches!(r["state"].as_str(), Some("confirmed" | "settled")),
                "{r}"
            );
        }
        _ => {
            rig.queue_flush(B).await;
        }
    }
    assert_eq!(rig.writes(), 2 + usize::from(mode == "stopped"));
    assert_eq!(
        rig.queue_view(&bid, &v).await["items"][0]["state"],
        "confirmed"
    );
    assert_eq!(rig.queue_sent()["text"], B);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_expired_contract() {
    disqualified_head("changed").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_cold_head() {
    disqualified_head("cold").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f1_missing_contract() {
    disqualified_head("missing").await;
}
async fn disqualified_head(scenario: &str) {
    let cold = scenario == "cold";
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let (a, bid, b) = rig.shared_views().await;
    let hold = hold_worker(&rig, &a).await;
    assert_eq!(rig.queue_post(&bid, &b, B).await["state"], "queued");
    if cold {
        rig.hub
            .evict_scope_source_for_tests(a["bindingToken"].as_str().unwrap());
        let (status, v) = get_json(
            &rig.app,
            &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={bid}"),
        )
        .await;
        assert_eq!(status, 200, "{v}");
        assert!(rig
            .hub
            .cached_windows_context_for_binding(SID, a["bindingToken"].as_str().unwrap())
            .is_none());
    } else {
        rig.hub.store().with(|c| {
            c.execute(
                "UPDATE opencode_outbox SET frozen_contract_sha256=?2 WHERE action_id=?1",
                rusqlite::params![A, (scenario == "changed").then_some("old")],
            )
            .unwrap()
        });
    }
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let result = rig.queue_flush(B).await;
    assert_eq!(rig.writes(), 1, "{result}");
    assert_eq!(rig.queue_sent()["text"], B);
    let late = rig.queue_flush(A).await;
    assert!(
        late.contains(if cold {
            "OC_READ_BUSY"
        } else {
            "OC_BINDING_STALE"
        }),
        "{late}"
    );
    assert_eq!(rig.writes(), 1);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f2_mixed_valid() {
    real_turn_spelling("stop", false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f2_interrupted_valid() {
    real_turn_spelling("aborted", false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f2_conflict() {
    real_turn_spelling("stop", true).await;
}
async fn real_turn_spelling(finish: &str, conflict: bool) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, bid, _) = rig.shared_views().await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "confirmed");
    let mut user = rig.queue_sent();
    user["turnId"] = json!("a_turn");
    user["time"]["created"] = json!(200);
    rig.queue_turn(200, user.clone(), Some("succeeded"));
    let mut reply = json!({"type":"assistant","id":"msg_reply","parentID":user["id"],"finish":finish,"text":"result","time":{"created":202}});
    if conflict {
        for (i, fields) in [
            json!({"turnId":"other"}),
            json!({"turnID":"a_turn","info":{"turnId":"other"}}),
            json!({"turnID":"a_turn","turnId":false}),
            json!({"turnID":"a_turn","parent_id":"different"}),
        ]
        .into_iter()
        .enumerate()
        {
            let mut bad = reply.clone();
            bad.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            rig.record_page(json!([user, bad]), false);
            let (_, _, view) = rig.shared_views().await;
            rig.blocked_direct(&bid, &view, &format!("act_bad_turn_{i}"))
                .await;
        }
        reply["turnId"] = json!("a_turn");
    } else {
        reply["turnID"] = json!("a_turn");
    }
    rig.record_page(json!([user, reply]), false);
    fs::write(rig.root.join("queue-replace-page"), "").unwrap();
    let (_, _, view) = rig.shared_views().await;
    let receipt = rig.queue_post(&bid, &view, B).await;
    assert_eq!(receipt["state"], "confirmed", "{receipt}");
    assert_eq!(rig.writes(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_f3_unrelated_history() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, bid, _) = rig.shared_views().await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "confirmed");
    let mut user = rig.queue_sent();
    user["turnId"] = json!("a_turn");
    user["time"]["created"] = json!(200);
    rig.queue_turn(200, user.clone(), Some("succeeded"));
    let older = json!({"id":"old","type":"assistant","parentID":"desk_100","turnID":"d1","turnId":"d2","text":"older","finish":"aborted","time":{"created":101}});
    let reply = json!({"type":"assistant","id":"msg_reply","parentID":user["id"],"turnID":"a_turn","finish":"stop","text":"done","time":{"created":202}});
    for (i, nested) in [json!({"turn_id":"a_turn"}), json!({"replyTo":user["id"]})]
        .into_iter()
        .enumerate()
    {
        let mut conflict = older.clone();
        conflict["info"] = nested;
        rig.record_page(json!([desktop(100), conflict, user, reply]), false);
        let (_, _, v) = rig.shared_views().await;
        rig.blocked_direct(&bid, &v, &format!("act_outside_{i}"))
            .await;
    }
    rig.record_page(json!([desktop(100), older, user, reply]), false);
    fs::write(rig.root.join("queue-replace-page"), "").unwrap();
    let (_, _, v) = rig.shared_views().await;
    assert_eq!(rig.queue_post(&bid, &v, B).await["state"], "confirmed");
    assert_eq!(rig.writes(), 2);
    assert_eq!(rig.queue_sent()["text"], B);
}

impl Rig {
    async fn explicit_post(
        &self,
        id: &str,
        v: &Value,
        action: &str,
        previous: &str,
        target: Option<(&str, &str)>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method("POST")
            .uri(format!("/m/api/v1/opencode/actions?windowIdentity={id}"))
            .header("cookie", COOKIE)
            .header("content-type", "application/json")
            .header(
                "x-opencode-capability-revision",
                v["capabilityRevision"].as_str().unwrap(),
            )
            .header("x-opencode-previous-dispatch-revision", previous);
        let body = if let Some((target, row)) = target {
            request = request.header("x-opencode-outbox-row-revision", row);
            json!({"actionId":action,"sessionId":SID,"bindingToken":v["bindingToken"],"operation":{"kind":"prioritize_outbox","targetActionId":target,"expectedState":"idle"}})
        } else {
            send_payload(
                action,
                SID,
                v["bindingToken"].as_str().unwrap(),
                action,
                "queue",
                vec![],
            )
        };
        let res = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        (
            res.status(),
            serde_json::from_str(&body_str(res).await).unwrap(),
        )
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_once() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let a = rig.view().await;
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "confirmed");
    let v = rig.view().await;
    let revision = v["previousDispatchRevision"]
        .as_str()
        .expect("已确认原消息而回合未证，原设备应能明确提交一次新意图");
    assert_eq!(rig.view().await["previousDispatchRevision"], revision);
    assert_eq!(rig.writes(), 1);
    let (status, r) = rig.explicit_post(&rig.id, &v, B, revision, None).await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["state"], "confirmed");
    assert_eq!(
        rig.explicit_post(&rig.id, &v, B, revision, None).await.1["state"],
        "confirmed"
    );
    assert_eq!(
        rig.explicit_post(&rig.id, &v, "act_late", revision, None)
            .await
            .0,
        409
    );
    assert_eq!(rig.writes(), 2);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_stale_busy() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let v = rig.view().await;
    let (status, r) = rig
        .explicit_post(&rig.id, &v, A, &"0".repeat(64), None)
        .await;
    assert_eq!(status, 409, "{r}");
    assert_eq!(rig.writes(), 0);
    assert_eq!(rig.queue_view(&rig.id, &v).await["items"], json!([]));
}

fn revision(v: &Value) -> &str {
    v["previousDispatchRevision"]
        .as_str()
        .unwrap_or_else(|| panic!("未提供确认修订 {:?}", v["previousDispatchReason"]))
}
impl Rig {
    fn scalar(&self, sql: &str) -> i64 {
        self.hub
            .store()
            .with(|c| c.query_row(sql, [], |r| r.get(0)).unwrap())
    }
    fn exec_queue_sql(&self, sql: &str) {
        self.hub.store().with(|c| c.execute_batch(sql).unwrap());
    }
    fn reopen_queue(&self) {
        let DeviceStore::Owned(lock) = self.hub.store() else {
            panic!("fixture")
        };
        let mut c = lock.lock().unwrap();
        let db = self.root.join("queue_reopened.db");
        c.execute("VACUUM INTO ?1", [db.to_str().unwrap()]).unwrap();
        *c = rusqlite::Connection::open(db).unwrap();
        crate::database::connection::configure_managed_connection(&c).unwrap();
        crate::database::migration::migrate(&c).unwrap();
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_two_windows() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, _, _) = rig.shared_views().await;
    rig.queue_post(&rig.id, &a, A).await;
    let (a, bid, b) = rig.shared_views().await;
    assert_ne!(revision(&a), revision(&b));
    assert_eq!(
        rig.explicit_post(&bid, &b, "act_cross", revision(&a), None)
            .await
            .0,
        409
    );
    let (first, second) = tokio::join!(
        rig.explicit_post(&rig.id, &a, B, revision(&a), None),
        rig.explicit_post(&bid, &b, "act_race", revision(&b), None)
    );
    assert_eq!(
        usize::from(first.1["state"] == "confirmed")
            + usize::from(second.1["state"] == "confirmed"),
        1,
        "{first:?} {second:?}"
    );
    assert_eq!(rig.writes(), 2);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox"), 2);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM write_audit WHERE action='confirm_new_intent'"),
        1
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_aba_after_reopen() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    let original = rig.queue_sent();
    let v = rig.view().await;
    assert_eq!(
        rig.explicit_post(&rig.id, &v, B, revision(&v), None)
            .await
            .1["state"],
        "confirmed"
    );
    rig.exec_queue_sql("UPDATE opencode_native_actions SET state='not_accepted' WHERE action_id='act_queue_second'");
    fs::write(rig.root.join("sent"), original.to_string()).unwrap();
    rig.reopen_queue();
    let fresh = rig.view().await;
    assert_ne!(revision(&fresh), revision(&v));
    assert_eq!(
        rig.explicit_post(&rig.id, &fresh, "act_stale", revision(&v), None)
            .await
            .0,
        409
    );
    rig.queue_turn(200, original, Some("succeeded"));
    let done = rig.view().await;
    assert!(done["previousDispatchRevision"].is_null());
    assert_eq!(
        rig.explicit_post(&rig.id, &done, "act_done", revision(&fresh), None)
            .await
            .0,
        409
    );
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox"), 2);
    assert_eq!(
        rig.queue_post(&rig.id, &done, "act_normal").await["state"],
        "confirmed"
    );
    assert_eq!(rig.writes(), 3);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_priority() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let (a, bid, b) = rig.shared_views().await;
    let hold = hold_worker(&rig, &a).await;
    rig.queue_post(&bid, &b, B).await;
    let (_, _, b) = rig.shared_views().await;
    rig.queue_post(&bid, &b, "act_old").await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 1);
    fs::remove_file(rig.root.join("queue-end")).unwrap();
    let (_, _, v) = rig.shared_views().await;
    let q = rig.queue_view(&bid, &v).await;
    let row = q["items"][0]["rowRevision"].as_str().unwrap();
    let target = Some((B, row));
    rig.exec_queue_sql("CREATE TRIGGER reject_protection BEFORE UPDATE OF turn_terminal_evidence ON opencode_outbox WHEN NEW.turn_terminal_evidence='manual_only' BEGIN SELECT RAISE(IGNORE); END;");
    let rejected = rig
        .explicit_post(&bid, &v, "act_held", revision(&v), target)
        .await;
    assert_eq!(rejected.0, 409, "{rejected:?}");
    assert_eq!(rig.writes(), 1);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_outbox WHERE command_json IS NOT NULL"),
        2
    );
    rig.exec_queue_sql("DROP TRIGGER reject_protection;");
    let (status, r) = rig
        .explicit_post(&bid, &v, "act_now", revision(&v), target)
        .await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(rig.writes(), 2);
    assert_eq!(rig.queue_sent()["text"], B);
    assert_eq!(
        rig.scalar("SELECT max(dispatch_seq_v1) FROM opencode_outbox"),
        2
    );
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox WHERE turn_terminal_evidence='manual_only' AND command_json IS NOT NULL"),1);
    rig.queue_turn(200, rig.queue_sent(), Some("succeeded"));
    rig.queue_flush(B).await;
    assert_eq!(rig.writes(), 2);
    let (_, _, fresh) = rig.shared_views().await;
    let q = rig.queue_view(&bid, &fresh).await;
    assert!(q["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|it| it["text"] == "act_old" && it["reasonCode"] == "previous_dispatch_manual_only"));
    hold.release.notify_one();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_revoked() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    rig.hub.store().with(|c| {
        persist_device(
            c,
            &NewDevice {
                id: "other-fixture".into(),
                name: "owner".into(),
                ua: "fixture".into(),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .unwrap();
        c.execute(
            "UPDATE opencode_native_actions SET device_id='other-fixture' WHERE action_id=?1",
            [A],
        )
        .unwrap();
    });
    let foreign = rig.view().await;
    assert!(foreign["previousDispatchRevision"].is_null());
    assert_eq!(
        foreign["previousDispatchReason"],
        "previous_dispatch_owner_required"
    );
    rig.hub
        .store()
        .with(|c| crate::remote::pairing::revoke_device(c, "other-fixture").unwrap());
    let v = rig.view().await;
    assert_eq!(v["previousDispatchReason"], "previous_dispatch_revoked");
    rig.exec_queue_sql("CREATE TRIGGER fail_audit BEFORE INSERT ON write_audit WHEN NEW.action='confirm_new_intent' BEGIN SELECT RAISE(IGNORE); END;");
    let (status, r) = rig
        .explicit_post(&rig.id, &v, "act_fail", revision(&v), None)
        .await;
    assert_ne!(status, 200, "{r}");
    assert_eq!(rig.writes(), 1);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox"), 1);
    rig.exec_queue_sql("DROP TRIGGER fail_audit");
    assert_eq!(
        rig.explicit_post(&rig.id, &v, B, revision(&v), None)
            .await
            .1["state"],
        "confirmed"
    );
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE device_id='other-fixture' AND state='confirmed'"),1);
    assert_eq!(rig.scalar("SELECT count(*) FROM write_audit WHERE action='confirm_new_intent' AND device_id<>'other-fixture' AND result='previous_dispatch_revoked'"),1);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_abandoned() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    rig.exec_queue_sql("UPDATE opencode_native_actions SET state='unconfirmed',reason_code='user_abandoned',native_id=NULL WHERE action_id='act_queue_first'");
    let v = rig.view().await;
    rig.blocked_direct(&rig.id, &v, "act_late").await;
    assert_eq!(
        rig.explicit_post(&rig.id, &v, B, revision(&v), None)
            .await
            .1["state"],
        "confirmed"
    );
    let sent = rig.queue_sent();
    rig.queue_turn(200, sent.clone(), None);
    let v = rig.view().await;
    let hold = Arc::new(WorkerCallbackHold::new());
    arm_worker_callback_hold_for_tests(hold.clone());
    assert_eq!(
        rig.queue_post(&rig.id, &v, "act_new").await["state"],
        "queued"
    );
    tokio::time::timeout(Duration::from_secs(8), hold.reached.notified())
        .await
        .unwrap();
    rig.queue_turn(200, sent, Some("succeeded"));
    let result = rig.queue_flush("act_new").await;
    assert_eq!(rig.writes(), 3, "{result}");
    hold.release.notify_one();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_archived() {
    use crate::database::dao::opencode_actions as actions;
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    rig.hub.store().with(|c|{
        let actor=actions::get_action_conn(c,A).unwrap().unwrap().device_id;
        c.execute("UPDATE opencode_native_actions SET device_id='old-fixture',state='unconfirmed',native_id=NULL WHERE action_id=?1",[A]).unwrap();
        actions::archive_revoked_owner_action_conn(c,A,&actor,"actor","epoch",chrono::Utc::now().timestamp_millis()).unwrap();
    });
    let v = rig.view().await;
    assert_eq!(v["previousDispatchReason"], "previous_dispatch_revoked");
    let (status, r) = rig.explicit_post(&rig.id, &v, B, revision(&v), None).await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["state"], "confirmed");
    assert_eq!(rig.writes(), 2);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_legacy() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    rig.exec_queue_sql(
        "DROP INDEX idx_opencode_outbox_dispatch_v1;
         ALTER TABLE opencode_outbox DROP COLUMN upstream_v1;
         ALTER TABLE opencode_outbox DROP COLUMN dispatch_seq_v1;
         ALTER TABLE opencode_outbox DROP COLUMN dispatch_busy_v1;",
    );
    rig.reopen_queue();
    let v = rig.view().await;
    rig.blocked_direct(&rig.id, &v, "act_legacy_late").await;
    fs::write(rig.root.join("unknown-activity"), "").unwrap();
    assert!(rig.view().await["previousDispatchRevision"].is_null());
    fs::remove_file(rig.root.join("unknown-activity")).unwrap();
    let fresh = rig.view().await;
    assert_eq!(revision(&fresh), revision(&v));
    let (status, r) = rig
        .explicit_post(&rig.id, &fresh, B, revision(&fresh), None)
        .await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(rig.writes(), 2);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox WHERE upstream_v1 IS NULL AND dispatch_seq_v1 IS NULL"),1);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_interrupted_reserve() {
    interrupted_reserve_exit("abandon-unconfirmed").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_frozen_verify() {
    interrupted_reserve_exit("verify").await;
}

async fn interrupted_reserve_exit(exit: &str) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    let v = rig.view().await;
    let gate = rig.hub.arm_dispatch_final_pending_hold_for_tests();
    {
        let post = rig.explicit_post(&rig.id, &v, B, revision(&v), None);
        tokio::pin!(post);
        tokio::select! {r=&mut post=>panic!("提前返回 {r:?}"),_ = gate.started.notified()=>{}}
    }
    gate.release.notify_one();
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='not_sent' AND reason_code IS NULL"),1);
    rig.reopen_queue();
    rig.queue_turn(200, rig.queue_sent(), Some("succeeded"));
    let fresh = rig.view().await;
    let reply = rig.queue_post(&rig.id, &fresh, B).await;
    assert_eq!(rig.writes(), 1, "{reply}");
    assert_eq!(reply["state"], "not_sent");
    let response = rig
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/m/api/v1/opencode/actions/{B}/{exit}"))
                .header("cookie", COOKIE)
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='not_sent' AND reason_code IS NULL"),0);
    assert_eq!(
        rig.queue_post(&rig.id, &fresh, "act_after_cancel").await["state"],
        "confirmed"
    );
    assert_eq!(rig.writes(), 2);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_same_revision() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    let v = rig.view().await;
    let (left, right) = tokio::join!(
        rig.explicit_post(&rig.id, &v, B, revision(&v), None),
        rig.explicit_post(&rig.id, &v, "act_other", revision(&v), None)
    );
    assert_eq!(
        usize::from(left.1["state"] == "confirmed") + usize::from(right.1["state"] == "confirmed"),
        1,
        "{left:?} {right:?}"
    );
    assert_eq!(rig.writes(), 2);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox"), 2);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_late_evidence() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    let v = rig.view().await;
    let gate = rig.hub.arm_dispatch_final_pending_hold_for_tests();
    let post = rig.explicit_post(&rig.id, &v, B, revision(&v), None);
    tokio::pin!(post);
    tokio::select! {r=&mut post=>panic!("提前返回 {r:?}"),_ = gate.started.notified()=>{}}
    rig.queue_turn(200, rig.queue_sent(), Some("succeeded"));
    gate.release.notify_one();
    assert_eq!(post.await.0, 409);
    assert_eq!(rig.writes(), 1);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox"), 1);
    assert!(rig.view().await["previousDispatchRevision"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_opencode_outbox_attachment_and_header() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, _, _) = rig.shared_views().await;
    rig.queue_post(&rig.id, &a, A).await;
    let (v, _, _) = rig.shared_views().await;
    let cap = v["capabilityRevision"].as_str().unwrap();
    let token = v["bindingToken"].as_str().unwrap();
    let (status, uploaded) = upload_native_attachment(
        &rig.app,
        SID,
        Some(&rig.id),
        "hint.txt",
        b"local",
        token,
        cap,
    )
    .await;
    assert_eq!(status, 200, "{uploaded}");
    let obj = uploaded["objectId"].as_str().unwrap().to_owned();
    let new_request = || {
        Request::builder()
            .method("POST")
            .uri(format!(
                "/m/api/v1/opencode/actions?windowIdentity={}",
                rig.id
            ))
            .header("cookie", COOKIE)
            .header("content-type", "application/json")
            .header("x-opencode-capability-revision", cap)
            .header("x-opencode-previous-dispatch-revision", revision(&v))
    };
    let body = send_payload(B, SID, token, "file", "queue", vec![obj]);
    for (req, payload) in [
        (
            new_request().header("x-opencode-previous-dispatch-revision", revision(&v)),
            body.clone(),
        ),
        (
            new_request(),
            send_payload(B, SID, token, "file", "steer", vec![]),
        ),
        (
            new_request(),
            json!({"actionId":B,"sessionId":SID,"bindingToken":token,"operation":{"kind":"stop_session"}}),
        ),
    ] {
        let res = rig
            .app
            .clone()
            .oneshot(req.body(Body::from(payload.to_string())).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), 400);
        assert_eq!(rig.writes(), 1);
    }
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions"),
        1
    );
    let res = rig
        .app
        .clone()
        .oneshot(new_request().body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let result: Value = serde_json::from_str(&body_str(res).await).unwrap();
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["state"], "confirmed");
    assert_eq!(rig.writes(), 2);
    let files: Value =
        serde_json::from_slice(&fs::read(rig.root.join("sent-files")).unwrap()).unwrap();
    assert_eq!(files[0]["uri"], "data:text/plain;base64,bG9jYWw=");
}

impl Rig {
    async fn recover_request(&self, action: &str, op: &str) -> Value {
        let res = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/m/api/v1/opencode/actions/{action}/{op}"))
                    .header("cookie", COOKIE)
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let r: Value = serde_json::from_str(&body_str(res).await).unwrap();
        assert_eq!(status, 200, "{r}");
        r
    }
    async fn queue_revision(&self, v: &Value, action: &str) -> String {
        self.queue_view(&self.id, v).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["actionId"] == action)
            .unwrap()["rowRevision"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}
async fn intent_cross_resume(archived: bool) {
    use crate::database::dao::opencode_actions as actions;
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, _, _) = rig.shared_views().await;
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "confirmed");
    if archived {
        rig.hub.store().with(|c|{
            let actor=actions::get_action_conn(c,A).unwrap().unwrap().device_id;
            c.execute("UPDATE opencode_native_actions SET device_id='old-fixture',state='unconfirmed',native_id=NULL WHERE action_id=?1",[A]).unwrap();
            actions::archive_revoked_owner_action_conn(c,A,&actor,"actor","epoch",chrono::Utc::now().timestamp_millis()).unwrap();
        });
    }
    let (_, bid, b) = rig.shared_views().await;
    let (status, r) = rig.explicit_post(&bid, &b, B, revision(&b), None).await;
    assert_eq!(status, 200, "{r}");
    let sent = rig.queue_sent();
    rig.queue_turn(200, sent.clone(), None);
    let (a, _, _) = rig.shared_views().await;
    let hold = Arc::new(WorkerCallbackHold::new());
    arm_worker_callback_hold_for_tests(hold.clone());
    assert_eq!(
        rig.queue_post(&rig.id, &a, "act_after").await["state"],
        "queued"
    );
    tokio::time::timeout(Duration::from_secs(8), hold.reached.notified())
        .await
        .unwrap();
    assert_eq!(rig.writes(), 2);
    rig.queue_turn(200, sent, Some("succeeded"));
    let result = rig.queue_flush("act_after").await;
    assert_eq!(rig.writes(), 3, "{result}");
    assert_eq!(rig.queue_sent()["text"], "act_after");
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox WHERE dispatch_seq_v1=1 AND started_turn_id IS NULL"),1);
    hold.release.notify_one();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f1_cross_confirmed() {
    intent_cross_resume(false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f1_cross_archived() {
    intent_cross_resume(true).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f1_lost_stop() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    rig.queue_turn(200, rig.queue_sent(), None);
    fs::write(rig.root.join("lost-stop"), "").unwrap();
    let v = rig.view().await;
    let r = rig
        .queue_control(
            &rig.id,
            &v,
            "act_lost_stop",
            json!({"kind":"stop_session"}),
            None,
        )
        .await;
    assert_eq!(r["state"], "unconfirmed", "{r}");
    assert_eq!(
        rig.recover_request("act_lost_stop", "verify").await["state"],
        "unconfirmed"
    );
    assert!(rig.view().await["previousDispatchRevision"].is_null());
    assert_eq!(
        rig.recover_request("act_lost_stop", "abandon-unconfirmed")
            .await["reasonCode"],
        "user_abandoned"
    );
    let v = rig.view().await;
    assert_eq!(rig.writes(), 2);
    let (status, r) = rig.explicit_post(&rig.id, &v, B, revision(&v), None).await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(rig.writes(), 3);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f1_stale_priority() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let (v, bid, b) = rig.shared_views().await;
    let hold = hold_worker(&rig, &v).await;
    rig.queue_post(&bid, &b, B).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let (v, _, b) = rig.shared_views().await;
    let old = rig.queue_revision(&v, A).await;
    let row = rig.queue_view(&bid, &b).await;
    rig.queue_control(
        &bid,
        &b,
        "act_first_priority",
        json!({"kind":"prioritize_outbox","targetActionId":B,"expectedState":"idle"}),
        row["items"][0]["rowRevision"].as_str(),
    )
    .await;
    fs::remove_file(rig.root.join("queue-end")).unwrap();
    let (_, _, b) = rig.shared_views().await;
    assert_eq!(
        rig.explicit_post(&bid, &b, "act_confirm_one", revision(&b), None)
            .await
            .0,
        200
    );
    let (first, _, b) = rig.shared_views().await;
    let first_rev = rig.queue_revision(&first, A).await;
    assert_eq!(
        rig.explicit_post(&bid, &b, "act_confirm_two", revision(&b), None)
            .await
            .0,
        200
    );
    rig.queue_turn(300, rig.queue_sent(), Some("succeeded"));
    let (fresh, _, _) = rig.shared_views().await;
    let fresh_rev = rig.queue_revision(&fresh, A).await;
    for (act, rev) in [("act_stale_one", &old), ("act_stale_two", &first_rev)] {
        let (status,r)=post_action(&rig.app,Some(&rig.id),json!({"actionId":act,"sessionId":SID,"bindingToken":v["bindingToken"],"operation":{"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}}),v["capabilityRevision"].as_str(),None,Some(rev)).await;
        assert_eq!(status, 409, "{r}");
        assert_eq!(rig.writes(), 3);
    }
    assert_ne!(old, first_rev);
    assert_ne!(first_rev, fresh_rev);
    rig.queue_control(
        &rig.id,
        &fresh,
        "act_fresh",
        json!({"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}),
        Some(&fresh_rev),
    )
    .await;
    assert_eq!(rig.writes(), 4);
    hold.release.notify_one();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f1_attachment_late() {
    attachment_outcome(AttachmentCase::LateEnd).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f1_attachment_cancelled() {
    attachment_outcome(AttachmentCase::Abandon).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f1_opencode_outbox_attachment_late_reader() {
    attachment_outcome(AttachmentCase::LateAbandon).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f2_retract() {
    attachment_outcome(AttachmentCase::Retract).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f2_retract_rollback() {
    attachment_outcome(AttachmentCase::Rollback).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f2_retract_late() {
    attachment_outcome(AttachmentCase::LateRetract).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_verify_attachment() {
    attachment_outcome(AttachmentCase::Verify).await
}
#[derive(PartialEq)]
enum AttachmentCase {
    Verify,
    LateEnd,
    Abandon,
    LateAbandon,
    Retract,
    LateRetract,
    Rollback,
}
impl Rig {
    async fn retract_reserved_attachment(&self, view: &Value, rollback: bool) {
        let row = self.queue_revision(view, B).await;
        let retract = async |action: &str| {
            post_action(&self.app,Some(&self.id),
            json!({"actionId":action,"sessionId":SID,"bindingToken":view["bindingToken"],"operation":{"kind":"retract_outbox","targetActionId":B}}),
            None,None,Some(&row)).await
        };
        let (_, other_id, other_view) = self.shared_views().await;
        let (status, _)=post_action(&self.app,Some(&other_id),
            json!({"actionId":"act_wrong_window","sessionId":SID,"bindingToken":other_view["bindingToken"],"operation":{"kind":"retract_outbox","targetActionId":B}}),
            None,None,Some(&row)).await;
        assert_eq!(status, 409);
        assert_eq!(self.scalar("SELECT count(*) FROM opencode_upload_objects WHERE consumed_by_action_id='act_queue_second'"),1);
        if rollback {
            self.exec_queue_sql("CREATE TRIGGER refuse_attachment_release BEFORE UPDATE OF consumed_at ON opencode_upload_objects WHEN NEW.consumed_at IS NULL BEGIN SELECT RAISE(ABORT,'injected'); END;");
            let (status, r) = retract("act_rollback_retract").await;
            assert_ne!(status, 200, "{r}");
            assert_eq!(r["reasonCode"], "OC_STORE_FAILED", "{r}");
            assert_eq!(self.scalar("SELECT count(*) FROM opencode_native_actions WHERE action_id='act_rollback_retract'"),0);
            assert_eq!(self.scalar("SELECT count(*) FROM opencode_native_actions WHERE action_id='act_queue_second' AND state='not_sent' AND reason_code IS NULL"),1);
            assert_eq!(self.scalar("SELECT count(*) FROM opencode_upload_objects WHERE consumed_by_action_id='act_queue_second'"),1);
            assert_eq!(self.queue_revision(view, B).await, row);
            self.exec_queue_sql("DROP TRIGGER refuse_attachment_release;
                CREATE TRIGGER refuse_control_finish BEFORE UPDATE OF state ON opencode_native_actions
                WHEN NEW.action_id='act_rollback_finish' AND NEW.state='settled'
                BEGIN SELECT RAISE(ABORT,'injected finish failure'); END;");
            let (_, r) = retract("act_rollback_finish").await;
            assert_eq!(r["reasonCode"], "OC_STORE_FAILED", "{r}");
            assert_eq!(self.scalar("SELECT count(*) FROM opencode_native_actions WHERE action_id='act_rollback_finish'"),0);
            assert_eq!(self.scalar("SELECT count(*) FROM opencode_upload_objects WHERE consumed_by_action_id='act_queue_second'"),1);
            assert_eq!(self.queue_revision(view, B).await, row);
            self.exec_queue_sql("DROP TRIGGER refuse_control_finish");
        }
        let (status, r) = retract("act_retract_reserved").await;
        assert_eq!(status, 200, "{r}");
        assert_eq!(r["state"], "settled", "{r}");
        assert_eq!(self.scalar("SELECT count(*) FROM opencode_native_actions WHERE action_id='act_queue_second' AND reason_code='outbox_retracted'"),1);
        assert_eq!(retract("act_retract_reserved").await.1["state"], "settled");
    }
}
async fn attachment_outcome(case: AttachmentCase) {
    let cancel = matches!(
        case,
        AttachmentCase::Verify
            | AttachmentCase::Abandon
            | AttachmentCase::Retract
            | AttachmentCase::Rollback
    );
    let late_reader = matches!(
        case,
        AttachmentCase::LateAbandon | AttachmentCase::LateRetract
    );
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, _, _) = rig.shared_views().await;
    rig.queue_post(&rig.id, &a, A).await;
    let (v, _, _) = rig.shared_views().await;
    let cap = v["capabilityRevision"].as_str().unwrap();
    let token = v["bindingToken"].as_str().unwrap();
    let (status, uploaded) = upload_native_attachment(
        &rig.app,
        SID,
        Some(&rig.id),
        "hint.txt",
        b"local",
        token,
        cap,
    )
    .await;
    assert_eq!(status, 200, "{uploaded}");
    let obj = uploaded["objectId"].as_str().unwrap().to_owned();
    let req = Request::builder()
        .method("POST")
        .uri(format!(
            "/m/api/v1/opencode/actions?windowIdentity={}",
            rig.id
        ))
        .header("cookie", COOKIE)
        .header("content-type", "application/json")
        .header("x-opencode-capability-revision", cap)
        .header("x-opencode-previous-dispatch-revision", revision(&v));
    let gate = if late_reader {
        rig.hub.arm_dispatch_preclaim_hold_for_tests()
    } else {
        rig.hub.arm_dispatch_final_pending_hold_for_tests()
    };
    {
        let post = rig.app.clone().oneshot(
            req.body(Body::from(
                send_payload(B, SID, token, "file", "queue", vec![obj.clone()]).to_string(),
            ))
            .unwrap(),
        );
        tokio::pin!(post);
        tokio::select! {r=&mut post=>panic!("early {r:?}"),_ = gate.started.notified()=>{}}
        assert_eq!(rig.scalar("SELECT count(*) FROM opencode_upload_objects WHERE consumed_by_action_id='act_queue_second'"),1);
        if case == AttachmentCase::Verify {
            let live =
                tokio::time::timeout(Duration::from_secs(2), rig.recover_request(B, "verify"))
                    .await
                    .unwrap();
            assert!(live["reasonCode"].is_null(), "{live}");
            assert_eq!(rig.scalar("SELECT count(*) FROM opencode_upload_objects WHERE consumed_by_action_id='act_queue_second'"),1);
        }
        rig.queue_turn(200, rig.queue_sent(), Some("succeeded"));
        if late_reader {
            if case == AttachmentCase::LateRetract {
                rig.retract_reserved_attachment(&v, false).await;
            } else {
                let abandoned = rig.recover_request(B, "abandon-unconfirmed").await;
                assert_eq!(abandoned["reasonCode"], "user_abandoned");
            }
            assert_eq!(
                rig.scalar(
                    "SELECT count(*) FROM opencode_upload_objects WHERE consumed_at IS NOT NULL"
                ),
                0
            );
        }
        gate.release.notify_one();
        if late_reader {
            let res = post.await.unwrap();
            let r: Value = serde_json::from_str(&body_str(res).await).unwrap();
            assert_eq!(r["state"], "not_sent", "{r}");
            assert_eq!(
                rig.scalar(
                    "SELECT count(*) FROM opencode_upload_objects WHERE consumed_at IS NOT NULL"
                ),
                0,
                "迟到校验不能重新占用已释放的附件"
            );
        } else if !cancel {
            assert_eq!(post.await.unwrap().status(), 409);
        }
    }
    assert_eq!(rig.writes(), 1);
    rig.reopen_queue();
    let (fresh, _, _) = rig.shared_views().await;
    let reuse = async |action: &str| {
        post_action(
            &rig.app,
            Some(&rig.id),
            send_payload(
                action,
                SID,
                fresh["bindingToken"].as_str().unwrap(),
                "send",
                "queue",
                vec![obj.clone()],
            ),
            fresh["capabilityRevision"].as_str(),
            None,
            None,
        )
        .await
    };
    if cancel {
        assert_eq!(reuse("act_before_abandon").await.0, 400);
        assert_eq!(rig.scalar("SELECT count(*) FROM opencode_upload_objects WHERE consumed_by_action_id='act_queue_second'"),1);
        if case == AttachmentCase::Verify {
            rig.exec_queue_sql("CREATE TRIGGER refuse_verify_release BEFORE UPDATE OF consumed_at ON opencode_upload_objects WHEN NEW.consumed_at IS NULL BEGIN SELECT RAISE(ABORT,'injected'); END;");
            let res = rig
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/m/api/v1/opencode/actions/{B}/verify"))
                        .header("cookie", COOKIE)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_ne!(res.status(), 404);
            let err: Value = serde_json::from_str(&body_str(res).await).unwrap();
            assert_eq!(err["reasonCode"], "OC_STORE_FAILED", "{err}");
            assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='not_sent' AND reason_code IS NULL"),1);
            assert_eq!(rig.scalar("SELECT count(*) FROM opencode_upload_objects WHERE consumed_by_action_id='act_queue_second'"),1);
            rig.exec_queue_sql("DROP TRIGGER refuse_verify_release");
            assert_eq!(
                rig.recover_request(B, "verify").await["reasonCode"],
                "precheck_failed"
            );
        } else if case == AttachmentCase::Abandon {
            assert_eq!(
                rig.recover_request(B, "abandon-unconfirmed").await["reasonCode"],
                "user_abandoned"
            );
        } else {
            rig.retract_reserved_attachment(&fresh, case == AttachmentCase::Rollback)
                .await;
        }
    }
    if matches!(
        case,
        AttachmentCase::Retract | AttachmentCase::LateRetract | AttachmentCase::Rollback
    ) {
        let old = post_action(
            &rig.app,
            Some(&rig.id),
            send_payload(B, SID, token, "file", "queue", vec![obj.clone()]),
            None,
            None,
            None,
        )
        .await;
        assert_eq!(old.1["reasonCode"], "outbox_retracted", "{old:?}");
        assert_eq!(rig.writes(), 1);
    }
    let (status, r) = reuse("act_after").await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(rig.writes(), 2);
    assert_eq!(
        rig.scalar(
            "SELECT count(*) FROM opencode_upload_objects WHERE consumed_by_action_id='act_after'"
        ),
        1
    );
    assert_eq!(
        rig.recover_request("act_after", "abandon-unconfirmed")
            .await["state"],
        "confirmed"
    );
    assert_eq!(reuse("act_reuse_confirmed").await.0, 400);
    assert_eq!(rig.writes(), 2);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_intent_f1_upload_header() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (v, _, _) = rig.shared_views().await;
    let cap = v["capabilityRevision"].as_str().unwrap();
    let token = v["bindingToken"].as_str().unwrap();
    let req=Request::builder().method("POST").uri(format!("/m/api/v1/session-attachment?expected_host_id={HOST_ID}&agent_type=opencode&session_id={SID}&name=bad.txt&interaction_route=opencode_native&windowIdentity={}",rig.id)).header("cookie",COOKIE).header("x-opencode-expected-binding",token).header("x-opencode-capability-revision",cap).header("x-opencode-previous-dispatch-revision","stale").body(Body::from("local")).unwrap();
    let res = rig.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), 400);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM sqlite_schema WHERE name='opencode_upload_objects'"),
        0
    );
    assert!(!rig.root.join("project/.tuvis-attachments").exists());
    assert_eq!(
        upload_native_attachment(
            &rig.app,
            SID,
            Some(&rig.id),
            "hint.txt",
            b"local",
            token,
            cap
        )
        .await
        .0,
        200
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_worker_owner_failure() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at='bad'");
    let result = rig.queue_flush(A).await;
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='queued'"),
        1,
        "{result}"
    );
    assert!(result.contains("OC_STORE_FAILED"), "{result}");
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1, revoked=1");
    rig.queue_flush(A).await;
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_outbox WHERE command_json IS NOT NULL"),
        1
    );
    assert_eq!(rig.writes(), 0);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_priority_attachment() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(true).await;
    rig.queue_turn(100, desktop(100), None);
    let view = rig.view().await;
    let cap = view["capabilityRevision"].as_str().unwrap();
    let token = view["bindingToken"].as_str().unwrap();
    let (status, uploaded) = upload_native_attachment(
        &rig.app,
        SID,
        Some(&rig.id),
        "test.txt",
        b"test",
        token,
        cap,
    )
    .await;
    assert_eq!(status, 200, "{uploaded}");
    let obj = uploaded["objectId"].as_str().unwrap().to_owned();
    let hold = Arc::new(WorkerCallbackHold::new());
    arm_worker_callback_hold_for_tests(hold.clone());
    let (status, queued) = post_action(
        &rig.app,
        Some(&rig.id),
        send_payload(A, SID, token, "file", "queue", vec![obj]),
        Some(cap),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{queued}");
    assert_eq!(queued["state"], "queued");
    tokio::time::timeout(Duration::from_secs(8), hold.reached.notified())
        .await
        .unwrap();
    let copy = rig.hub.store().with(|c| {
        c.query_row("SELECT copy_path FROM opencode_upload_objects", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    });
    assert_eq!(fs::read(&copy).unwrap(), b"test");
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let v = rig.view().await;
    let q = rig.queue_view(&rig.id, &v).await;
    let app = rig.app.clone();
    let id = rig.id.clone();
    let task = tokio::spawn(async move {
        post_action(&app,Some(&id),json!({"actionId":B,"sessionId":SID,"bindingToken":v["bindingToken"],"operation":{"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}}),v["capabilityRevision"].as_str(),None,q["items"][0]["rowRevision"].as_str()).await
    });
    tokio::time::timeout(Duration::from_secs(12), rig.hold.started.notified())
        .await
        .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(copy, b"edit").unwrap();
    rig.hold.release.store(true, Ordering::SeqCst);
    let (status, receipt) = task.await.unwrap();
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "unconfirmed", "{receipt}");
    assert_eq!(rig.writes(), 0);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='unconfirmed' AND reason_code='OC_ATTACHMENT_REFUSED'"),2,"{receipt}");
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_foreign_verify_needs_proof() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    let official = rig.queue_sent();
    rig.exec_queue_sql("UPDATE opencode_native_actions SET state='dispatching',dispatch_epoch='legacy',native_id=NULL");
    fs::remove_file(rig.root.join("sent")).unwrap();
    let unknown = rig.recover_request(A, "verify").await;
    assert_eq!(unknown["state"], "dispatching", "{unknown}");
    fs::write(rig.root.join("sent"), official.to_string()).unwrap();
    let verified = rig.recover_request(A, "verify").await;
    assert_eq!(verified["state"], "confirmed", "{verified}");
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_scoped_cannot_use_old_archive() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    rig.exec_queue_sql("UPDATE opencode_native_actions SET state='unconfirmed',device_id='other-fixture',native_id=NULL");
    let response = rig
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/m/api/v1/opencode/actions/{A}/archive-revoked"))
                .header("cookie", COOKIE)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    assert!(rig.hub.archive_revoked_owner_action(None, A).is_err());
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='unconfirmed'"),
        1
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_f1_active_verify() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    let v = rig.view().await;
    let gate = rig.hub.arm_dispatch_final_pending_hold_for_tests();
    let post = rig.explicit_post(&rig.id, &v, B, revision(&v), None);
    tokio::pin!(post);
    tokio::select! {r=&mut post=>panic!("early {r:?}"), _=gate.started.notified()=>{}}
    let raced = tokio::time::timeout(Duration::from_secs(2), rig.recover_request(B, "verify"))
        .await
        .unwrap();
    gate.release.notify_one();
    let posted = post.await;
    assert!(raced["reasonCode"].is_null(), "{raced} {posted:?}");
    assert_eq!(posted.1["state"], "confirmed", "{posted:?}");
    assert_eq!(rig.writes(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_f1_rejection_http() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.hub.store().with(|c|{
        for (id,dev) in [(A,DEV_ID),(B,"not-this-owner")] {
            c.execute("INSERT INTO opencode_native_rejections(action_id,device_id,session_id,directory,payload_sha256,reason_code,created_at) VALUES (?1,?2,?3,'/fixture','sha','OC_BINDING_STALE',1)",rusqlite::params![id,dev,SID]).unwrap();
        }
    });
    rig.reopen_queue();
    let call = async |id: &str, verify: bool| {
        let path = format!(
            "/m/api/v1/opencode/actions/{id}{}",
            if verify { "/verify" } else { "" }
        );
        let res = rig
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(if verify { "POST" } else { "GET" })
                    .uri(path)
                    .header("cookie", COOKIE)
                    .header("content-type", "application/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let code = res.status();
        let body: Value = serde_json::from_str(&body_str(res).await).unwrap();
        (code, body)
    };
    let get = call(A, false).await;
    assert_eq!(get.0, 200, "{get:?}");
    assert_eq!(get.1["reasonCode"], "OC_BINDING_STALE");
    assert_eq!(call(A, true).await, get);
    for id in [B, "missing"] {
        for verify in [true, false] {
            assert_eq!(call(id, verify).await.0, 404);
        }
    }
    rig.exec_queue_sql("ALTER TABLE opencode_native_rejections RENAME TO fault_injected");
    for verify in [true, false] {
        let (code, body) = call(A, verify).await;
        assert_ne!(code, 404, "{body}");
        assert_eq!(body["reasonCode"], "OC_STORE_FAILED", "{body}");
    }
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_f1_restart_rechecks_foreign() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    rig.hub.stop_outbox_for_listener(rig.listener);
    rig.hub.revoke_http_bound_token(rig.listener);
    rig.hub
        .wait_outbox_listener_stopped(rig.listener, Duration::from_secs(2))
        .await
        .unwrap();
    rig.reopen_queue();
    let other = rusqlite::Connection::open(rig.root.join("queue_reopened.db")).unwrap();
    other.execute("UPDATE opencode_native_actions SET state='dispatching',dispatch_epoch='legacy',native_id=NULL",[]).unwrap();
    rig.listener = rig.hub.reserve_http_bound_token();
    assert!(rig.hub.publish_http_listener_once(rig.listener));
    rig.hub
        .start_outbox_for_listener(Arc::new(Vec::new), rig.listener);
    assert!(!rig.hub.outbox_runtime().enabled.load(Ordering::SeqCst));
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='dispatching'"),
        1
    );
    assert_eq!(rig.recover_request(A, "verify").await["state"], "confirmed");
    rig.hub
        .start_outbox_for_listener(Arc::new(Vec::new), rig.listener);
    until(|| rig.hub.windows_bound_ready_for_tests()).await;
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_f1_scoped_pair_rollback() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let v = rig.view().await;
    let row = rig.queue_revision(&v, A).await;
    let receipt = rig
        .queue_control(
            &rig.id,
            &v,
            B,
            json!({"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}),
            Some(&row),
        )
        .await;
    assert_eq!(receipt["state"], "settled", "{receipt}");
    assert_eq!(rig.writes(), 1);
    rig.reopen_queue();
    // 模拟旧写者在认领后失联，两行的真实窗口、请求键和已销毁载荷均保持原样。
    rig.exec_queue_sql("UPDATE opencode_native_actions SET state='dispatching',native_id=NULL,dispatch_epoch='legacy';
       UPDATE opencode_windows_queue_actions SET route_version=route_version+1 WHERE action_id='act_queue_second';");
    assert_eq!(
        rig.recover_request(A, "verify").await["state"],
        "dispatching"
    );
    rig.exec_queue_sql("UPDATE opencode_windows_queue_actions SET route_version=route_version-1 WHERE action_id='act_queue_second';
       UPDATE opencode_native_actions SET dispatch_epoch='different' WHERE action_id='act_queue_second';");
    assert_eq!(
        rig.recover_request(A, "verify").await["state"],
        "dispatching"
    );
    rig.exec_queue_sql("UPDATE opencode_native_actions SET dispatch_epoch='legacy';
       CREATE TRIGGER fail_second BEFORE UPDATE OF state ON opencode_native_actions WHEN NEW.action_id='act_queue_second' AND NEW.state='settled' BEGIN SELECT RAISE(ABORT,'control refused'); END;");
    let res = rig
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/m/api/v1/opencode/actions/{A}/verify"))
                .header("cookie", COOKIE)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let err: Value = serde_json::from_str(&body_str(res).await).unwrap();
    assert_eq!(err["reasonCode"], "OC_STORE_FAILED", "{err}");
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='dispatching'"),
        2
    );
    rig.exec_queue_sql("DROP TRIGGER fail_second");
    assert_eq!(rig.recover_request(B, "verify").await["state"], "settled");
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='confirmed' AND native_id='msg_act_queue_first'"),1);
    assert_eq!(rig.writes(), 1);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1_f2_active_second_hub() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.reopen_queue();
    let conn = rusqlite::Connection::open(rig.root.join("queue_reopened.db")).unwrap();
    crate::database::connection::configure_managed_connection(&conn).unwrap();
    let store = DeviceStore::Owned(Arc::new(std::sync::Mutex::new(conn)));
    let second = Arc::new(NativeHub::with_sources(
        store.clone(),
        DiscoveryInput {
            state_file: rig.root.join("service.json"),
            home: rig.root.clone(),
        },
        Arc::new(process_start_ms_sysinfo),
        Some(Arc::new(|_| false)),
        None,
    ));
    let mut state = crate::remote::server::test_remote_state_with_native_hub(second);
    state.store = store;
    let app = router(Arc::new(state));
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    let v = rig.view().await;
    let gate = rig.hub.arm_dispatch_final_pending_hold_for_tests();
    let post = rig.explicit_post(&rig.id, &v, B, revision(&v), None);
    tokio::pin!(post);
    tokio::select! {r=&mut post=>panic!("early {r:?}"), _=gate.started.notified()=>{}}
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/m/api/v1/opencode/actions/{B}/verify"))
                .header("cookie", COOKIE)
                .body(Body::empty())
                .unwrap(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let status = res.status();
    let raced: Value = serde_json::from_str(&body_str(res).await).unwrap();
    gate.release.notify_one();
    let posted = post.await;
    assert_eq!(status, 200, "{raced}");
    assert!(raced["reasonCode"].is_null(), "{raced} {posted:?}");
    assert_eq!(posted.1["state"], "confirmed", "{posted:?}");
    assert_eq!(rig.writes(), 2);
}

impl Rig {
    async fn archive_request(
        &self,
        id: &str,
        v: &Value,
        revision: Option<&str>,
    ) -> (StatusCode, Value) {
        self.archive_request_as(COOKIE, id, v, revision).await
    }
    async fn archive_request_as(
        &self,
        cookie: &str,
        id: &str,
        v: &Value,
        revision: Option<&str>,
    ) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(if revision.is_some() { "POST" } else { "GET" })
            .uri(format!(
                "/m/api/v1/opencode/revoked-archive?session_id={SID}&windowIdentity={id}"
            ))
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .header(
                "x-opencode-expected-binding",
                v["bindingToken"].as_str().unwrap(),
            )
            .body(revision.map_or_else(Body::empty, |rev| {
                Body::from(json!({"revision":rev}).to_string())
            }))
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        (
            res.status(),
            serde_json::from_str(&body_str(res).await).unwrap_or_default(),
        )
    }
    fn pair_again(&self) {
        self.hub.store().with(|c| {
            let id = persist_device(
                c,
                &NewDevice {
                    id: "new-pairing-request".into(),
                    name: "ignored".into(),
                    ua: "test".into(),
                    origin_ip: "127.0.0.1".into(),
                    via: "lan".into(),
                    paired_at: chrono::Utc::now().timestamp_millis(),
                },
            )
            .unwrap();
            assert_eq!(id, DEV_ID);
        });
    }
    fn restore_fixture_owner(&self, seen: i64) {
        self.hub.store().with(|c| {
            assert_eq!(
                persist_device(
                    c,
                    &NewDevice {
                        id: "other-fixture".into(),
                        name: "owner".into(),
                        ua: "fixture".into(),
                        origin_ip: "127.0.0.1".into(),
                        via: "lan".into(),
                        paired_at: seen
                    }
                )
                .unwrap(),
                "other-fixture"
            )
        });
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_http() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = rig.view().await;
    rig.queue_post(&rig.id, &v, A).await;
    rig.exec_queue_sql("UPDATE opencode_native_actions SET state='unconfirmed',device_id='other-fixture',native_id='secret-native'");
    rig.restore_fixture_owner(1);
    let (status, view) = rig.archive_request(&rig.id, &v, None).await;
    assert_eq!(status, 200, "{view}");
    let rev = view["revision"].as_str().unwrap();
    assert_eq!(view, json!({"status":"unknown","revision":rev}));
    for secret in [A, "other-fixture", "secret-native"] {
        assert!(!view.to_string().contains(secret));
    }
    assert_eq!(rig.archive_request(&rig.id, &v, Some("fake")).await.0, 409);
    rig.restore_fixture_owner(chrono::Utc::now().timestamp_millis());
    assert_eq!(rig.archive_request(&rig.id, &v, Some(rev)).await.0, 409);
    assert!(rig.archive_request(&rig.id, &v, None).await.1["revision"].is_null());
    rig.restore_fixture_owner(2);
    assert_eq!(rig.archive_request(&rig.id, &v, Some(rev)).await.0, 409);
    let offer = rig.archive_request(&rig.id, &v, None).await.1;
    let rev = offer["revision"].as_str().unwrap();
    rig.exec_queue_sql("UPDATE opencode_native_actions SET updated_at=updated_at+1");
    assert_eq!(rig.archive_request(&rig.id, &v, Some(rev)).await.0, 409);
    let offer = rig.archive_request(&rig.id, &v, None).await.1;
    let rev = offer["revision"].as_str().unwrap();
    assert_eq!(
        rig.archive_request(&rig.id, &v, Some(rev)).await,
        (StatusCode::OK, json!({"archived":true}))
    );
    assert_eq!(rig.archive_request(&rig.id, &v, Some(rev)).await.0, 409);
    assert_eq!(
        rig.archive_request(&rig.id, &v, None).await.1,
        json!({"status":"none"})
    );
    assert_eq!(
        rig.scalar("SELECT count(*) FROM write_audit WHERE action='archive_revoked'"),
        1
    );
    assert_eq!(rig.writes(), 1);
    rig.restore_fixture_owner(chrono::Utc::now().timestamp_millis());
    let v = rig.view().await;
    assert_eq!(v["previousDispatchReason"], "previous_dispatch_revoked");
    rig.blocked_direct(&rig.id, &v, "act_late").await;
    assert_eq!(
        rig.explicit_post(&rig.id, &v, B, revision(&v), None)
            .await
            .1["state"],
        "confirmed"
    );
    assert_eq!(rig.writes(), 2);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_expiry() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1");
    rig.queue_flush(A).await;
    rig.pair_again();
    rig.reopen_queue();
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0);
    let v = rig.view().await;
    let q = rig.queue_view(&rig.id, &v).await;
    assert_eq!(q["items"][0]["reasonCode"], "previous_dispatch_manual_only");
    let receipt = rig
        .queue_control(
            &rig.id,
            &v,
            B,
            json!({"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}),
            q["items"][0]["rowRevision"].as_str(),
        )
        .await;
    assert_eq!(receipt["state"], "settled");
    assert_eq!(rig.writes(), 1);
    hold.release.notify_one();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_legacy() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = rig.view().await;
    rig.queue_post(&rig.id, &v, A).await;
    let actor = rig.hub.store().with(|c| {
        crate::database::dao::opencode_actions::get_action_conn(c, A)
            .unwrap()
            .unwrap()
            .device_id
    });
    let path = rig.root.join("project").to_string_lossy().to_string();
    let legacy = || {
        serde_json::to_value(
            rig.hub
                .outbox_view_for_target_for_device(&actor, SID, &path)
                .unwrap(),
        )
        .unwrap()
    };
    assert!(!legacy().to_string().contains(A), "scoped row in legacy");
    rig.exec_queue_sql("DELETE FROM opencode_windows_queue_actions; UPDATE opencode_native_actions SET attribution_track=NULL,windows_send_binding=NULL,state='unconfirmed'");
    assert!(legacy().to_string().contains(A));
    rig.exec_queue_sql("UPDATE opencode_native_actions SET device_id='other-fixture'");
    assert!(!legacy().to_string().contains(A));
    assert!(!rig.queue_view(&rig.id, &v).await.to_string().contains(A));
    assert_eq!(
        rig.archive_request(&rig.id, &v, None).await.1,
        json!({"status":"desktop_required"})
    );
    let refused = rig
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/m/api/v1/opencode/actions/{A}/archive-revoked"))
                .header("cookie", COOKIE)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(refused.status(), 404);
    assert!(!body_str(refused).await.contains(A));
    assert_eq!(
        rig.hub
            .archive_revoked_owner_action(Some(&actor), A)
            .unwrap_err()
            .code,
        "OC_ACTION_NOT_FOUND"
    );
}

impl Rig {
    fn desktop_archive(&self, revision: Option<&str>) -> Result<Value, String> {
        crate::commands::settings::desktop_archive_with(&self.hub, revision)
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_pair_desktop() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let v = rig.view().await;
    let row = rig.queue_revision(&v, A).await;
    let receipt = rig
        .queue_control(
            &rig.id,
            &v,
            B,
            json!({"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}),
            Some(&row),
        )
        .await;
    assert_eq!(receipt["state"], "settled");
    hold.release.notify_one();
    rig.hub.stop_outbox_for_listener(rig.listener);
    rig.hub.revoke_http_bound_token(rig.listener);
    rig.hub
        .wait_outbox_listener_stopped(rig.listener, Duration::from_secs(2))
        .await
        .unwrap();
    rig.reopen_queue();
    rig.exec_queue_sql("UPDATE opencode_native_actions SET state='unconfirmed',device_id='other-fixture',native_id=NULL;
        UPDATE opencode_native_actions SET state='dispatching' WHERE action_id='act_queue_second'");
    let check = || rig.desktop_archive(None).unwrap();
    assert_eq!(check(), json!({"status":"review_required"}));
    rig.exec_queue_sql("UPDATE opencode_native_actions SET state='unconfirmed';
        UPDATE opencode_windows_queue_actions SET route_version=route_version+1 WHERE action_id='act_queue_second'");
    assert_eq!(check(), json!({"status":"review_required"}));
    rig.exec_queue_sql("UPDATE opencode_windows_queue_actions SET route_version=route_version-1 WHERE action_id='act_queue_second'");
    let review = check();
    let rev = review["revision"].as_str().unwrap();
    assert_eq!(review, json!({"status":"unknown","revision":rev}));
    let guard = rig.hub.begin_in_flight(B);
    assert!(rig.desktop_archive(Some(rev)).is_err());
    drop(guard);
    let guard = rig.hub.action_permit(A).try_lock_owned().unwrap();
    assert!(rig.desktop_archive(Some(rev)).is_err());
    drop(guard);
    rig.exec_queue_sql("CREATE TRIGGER fail_archive BEFORE INSERT ON write_audit WHEN NEW.action='archive_revoked' AND (SELECT count(*) FROM write_audit WHERE action='archive_revoked')=1 BEGIN SELECT RAISE(IGNORE); END;");
    assert_eq!(
        rig.desktop_archive(Some(rev)).unwrap_err(),
        "OC_STORE_FAILED"
    );
    assert_eq!(
        rig.scalar("SELECT count(*) FROM write_audit WHERE action='archive_revoked'"),
        0
    );
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='unconfirmed'"),
        2
    );
    rig.exec_queue_sql("DROP TRIGGER fail_archive;
        CREATE TRIGGER fail_archive BEFORE UPDATE OF state ON opencode_native_actions WHEN NEW.action_id='act_queue_second' BEGIN SELECT RAISE(IGNORE); END;");
    assert!(rig.desktop_archive(Some(rev)).is_err());
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='unconfirmed'"),
        2
    );
    rig.exec_queue_sql("DROP TRIGGER fail_archive");
    assert_eq!(
        rig.desktop_archive(Some(rev)).unwrap(),
        json!({"archived":true})
    );
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='unknown_confirmed' AND reason_code='revoked_owner_archived'"),2);
    assert_eq!(rig.scalar("SELECT count(*) FROM write_audit WHERE action='archive_revoked' AND device_id='desktop'"),2);
    assert_eq!(check(), json!({"status":"none"}));
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_scope_and_backlog() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let (v, bid, b) = rig.shared_views().await;
    let hold = hold_worker(&rig, &v).await;
    let v = rig.view().await;
    rig.queue_post(&rig.id, &v, B).await;
    rig.exec_queue_sql("UPDATE opencode_native_actions SET device_id='other-fixture' WHERE action_id='act_queue_first'");
    rig.restore_fixture_owner(chrono::Utc::now().timestamp_millis());
    assert_eq!(
        rig.archive_request(&rig.id, &v, None).await.1,
        json!({"status":"owner_required"})
    );
    rig.hub
        .store()
        .with(|c| crate::remote::pairing::revoke_device(c, "other-fixture").unwrap());
    assert_eq!(
        rig.archive_request(&bid, &b, None).await.1,
        json!({"status":"none"})
    );
    assert_eq!(rig.archive_request(&bid, &v, None).await.0, 409);
    let (status, review) = rig.archive_request(&rig.id, &v, None).await;
    assert_eq!(status, 200, "{review}");
    let rev = review["revision"].as_str().unwrap();
    assert_eq!(review, json!({"status":"unsent","revision":rev}));
    assert_eq!(rig.archive_request(&bid, &b, Some(rev)).await.0, 409);
    assert!(rig.desktop_archive(Some(rev)).is_err());
    rig.exec_queue_sql("CREATE TRIGGER fail_erase BEFORE UPDATE OF command_json ON opencode_outbox BEGIN SELECT RAISE(IGNORE); END;");
    assert_ne!(rig.archive_request(&rig.id, &v, Some(rev)).await.0, 200);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='queued'"),
        2
    );
    rig.exec_queue_sql("DROP TRIGGER fail_erase");
    assert_eq!(
        rig.archive_request(&rig.id, &v, Some(rev)).await.1,
        json!({"archived":true})
    );
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox WHERE command_json IS NOT NULL AND turn_terminal_evidence='manual_only'"),1);
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_shared_dispatched() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (v, bid, b) = rig.shared_views().await;
    rig.queue_post(&rig.id, &v, A).await;
    rig.exec_queue_sql(
        "UPDATE opencode_native_actions SET state='unconfirmed',device_id='other-fixture'",
    );
    let (status, review) = rig.archive_request(&bid, &b, None).await;
    assert_eq!(status, 200, "{review}");
    let rev = review["revision"].as_str().unwrap();
    assert_eq!(rig.archive_request(&rig.id, &v, Some(rev)).await.0, 409);
    rig.restore_fixture_owner(1);
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at='bad' WHERE id='other-fixture'");
    assert!(rig.desktop_archive(None).is_err());
    assert_ne!(rig.archive_request(&bid, &b, Some(rev)).await.0, 200);
    rig.restore_fixture_owner(1);
    let review = rig.archive_request(&bid, &b, None).await.1;
    let rev = review["revision"].as_str().unwrap();
    rig.exec_queue_sql("UPDATE remote_devices SET revoked=1 WHERE id<>'other-fixture'");
    assert_eq!(rig.archive_request(&bid, &b, Some(rev)).await.0, 403);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM write_audit WHERE action='archive_revoked'"),
        0
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_returning_owner() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_post(&rig.id, &rig.view().await, A).await;
    rig.exec_queue_sql("UPDATE opencode_native_actions SET state='unconfirmed',native_id=NULL; UPDATE remote_devices SET last_seen_at=1");
    let offer = rig.desktop_archive(None).unwrap();
    assert_eq!(
        rig.desktop_archive(offer["revision"].as_str()).unwrap(),
        json!({"archived":true})
    );
    rig.pair_again();
    assert_eq!(
        rig.recover_request(A, "verify").await["state"],
        "unknown_confirmed"
    );
    assert_eq!(rig.writes(), 1);
    let view = rig.view().await;
    assert_eq!(view["previousDispatchReason"], "previous_dispatch_revoked");
    let (status, r) = rig
        .explicit_post(&rig.id, &view, B, revision(&view), None)
        .await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["state"], "confirmed");
    assert_eq!(rig.writes(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_f1_legacy_barrier() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.exec_queue_sql("INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at)
        SELECT 'legacy','gone',session_id,'old-service',42,1,directory,'set_agent','old','unconfirmed',1,1 FROM opencode_native_actions WHERE action_id='act_queue_first'");
    rig.reopen_queue();
    rig.hub.store().with(|c| {
        let (scope, _) = crate::database::dao::opencode_outbox::windows_action_scope(c, A)
            .unwrap()
            .unwrap();
        let row = crate::database::dao::opencode_actions::get_action_conn(c, A)
            .unwrap()
            .unwrap();
        assert!(
            crate::database::dao::opencode_actions::has_unresolved_target_barrier_conn(
                c,
                A,
                SID,
                &row.directory,
                Some(&scope),
                DEV_ID,
                chrono::Utc::now().timestamp_millis()
            )
            .unwrap()
        );
    });
    let review = rig.desktop_archive(None).unwrap();
    assert_eq!(review["status"], "unknown");
    assert_eq!(
        rig.desktop_archive(review["revision"].as_str()).unwrap(),
        json!({"archived":true})
    );
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let result = rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0, "{result}");
    let v = rig.view().await;
    let q = rig.queue_view(&rig.id, &v).await;
    assert_eq!(q["items"][0]["reasonCode"], "previous_dispatch_manual_only");
    let receipt = rig
        .queue_control(
            &rig.id,
            &v,
            B,
            json!({"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}),
            q["items"][0]["rowRevision"].as_str(),
        )
        .await;
    assert_eq!(receipt["state"], "settled");
    assert_eq!(rig.writes(), 1);
    hold.release.notify_one();
}

async fn archive_pending_case(op: &str) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    if op == "set_agent" {
        fs::write(rig.root.join("no-send"), "").unwrap()
    } else {
        fs::write(rig.root.join("pending"), "").unwrap()
    }
    let v = rig.view().await;
    let (operation, revision) = if op == "set_agent" {
        assert_eq!(v["operationDecisions"]["send"]["allowed"], false);
        (json!({"kind":"set_agent","agent":"plan"}), None)
    } else {
        let id = if op == "answer" {
            "frm-scope"
        } else {
            "perm-scope"
        };
        let item = v["pending"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .unwrap();
        let object = if op == "answer" {
            json!({"kind":"answer","formId":id,"contextToken":item["context_token"],"answers":{"q":{"kind":"text","value":"red"}}})
        } else {
            json!({"kind":"decide","requestId":id,"contextToken":item["context_token"],"decision":"once"})
        };
        (object, item["objectRevision"].as_str())
    };
    let body = json!({"actionId":A,"sessionId":SID,"bindingToken":v["bindingToken"],"operation":operation});
    let (status, posted) = post_action(
        &rig.app,
        Some(&rig.id),
        body,
        v["capabilityRevision"].as_str(),
        revision,
        None,
    )
    .await;
    assert_eq!(status, 200, "{posted}");
    assert!(
        matches!(
            posted["state"].as_str(),
            Some("acknowledged" | "unconfirmed")
        ),
        "{posted}"
    );
    assert_eq!(rig.writes(), 1);
    // 原设备仍有效时不得归档。第二台设备必须先走自己的真实原窗 GET。
    let cookie = "mam_device=other-fixture";
    rig.restore_fixture_owner(chrono::Utc::now().timestamp_millis());
    let read = rig
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
                    rig.id
                ))
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(read.status(), 200);
    let v: Value = serde_json::from_str(&body_str(read).await).unwrap();
    if op != "set_agent" {
        assert!(!v["pending"].as_array().unwrap().is_empty());
    }
    let owner = rig.archive_request_as(cookie, &rig.id, &v, None).await;
    assert_eq!(owner, (StatusCode::OK, json!({"status":"owner_required"})));
    rig.hub
        .store()
        .with(|c| crate::remote::pairing::revoke_device(c, DEV_ID).unwrap());
    let (status, review) = rig.archive_request_as(cookie, &rig.id, &v, None).await;
    assert_eq!(status, 200, "{review}");
    assert_eq!(review["status"], "unknown");
    let rev = review["revision"].as_str().unwrap();
    assert_eq!(
        rig.archive_request_as(cookie, &rig.id, &v, Some(rev))
            .await
            .1,
        json!({"archived":true})
    );
    if op != "set_agent" {
        assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_claims"), 1);
    }
    assert_eq!(rig.writes(), 1);
    rig.hub.stop_bridge().await;
    assert_ne!(
        rig.archive_request_as(cookie, &rig.id, &v, None).await.0,
        200
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_f1_answer() {
    archive_pending_case("answer").await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_f1_decide() {
    archive_pending_case("decide").await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_f1_send_blocked() {
    archive_pending_case("set_agent").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_f1_worker_second_hub() {
    competing_worker(true).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_f1_worker_official() {
    competing_worker(false).await
}
async fn competing_worker(revoke: bool) {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Arc::new(Rig::setup(true).await);
    rig.reopen_queue();
    let conn = rusqlite::Connection::open(rig.root.join("queue_reopened.db")).unwrap();
    crate::database::connection::configure_managed_connection(&conn).unwrap();
    let store = DeviceStore::Owned(Arc::new(std::sync::Mutex::new(conn)));
    let second = Arc::new(NativeHub::with_sources(
        store.clone(),
        DiscoveryInput {
            state_file: rig.root.join("service.json"),
            home: rig.root.clone(),
        },
        Arc::new(process_start_ms_sysinfo),
        Some(Arc::new(|_| false)),
        None,
    ));
    let mut state = crate::remote::server::test_remote_state_with_native_hub(second.clone());
    state.store = store;
    let app = router(Arc::new(state));
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let worker = rig.clone();
    let task = tokio::spawn(async move { worker.queue_flush(A).await });
    let reached = tokio::time::timeout(Duration::from_secs(10), rig.hold.started.notified()).await;
    if reached.is_err() {
        rig.hold.release.store(true, Ordering::SeqCst);
        panic!("worker missed claim: {:?}", task.await)
    }
    let probe = tokio::spawn(async move {
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/m/api/v1/opencode/actions/{A}/verify"))
                    .header("cookie", COOKIE)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let verified: Value = serde_json::from_str(&body_str(resp).await).unwrap();
        assert_eq!(status, 200, "{verified}");
        if revoke {
            second
                .store()
                .with(|c| crate::remote::pairing::revoke_device(c, DEV_ID).unwrap());
        }
        let offer = second.desktop_archive(None).unwrap();
        let result = second.desktop_archive(Some(offer["revision"].as_str().unwrap_or("no-grant")));
        (verified, offer, result)
    });
    let before = tokio::time::timeout(Duration::from_secs(8), probe).await;
    rig.hold.release.store(true, Ordering::SeqCst);
    let result = task.await.unwrap();
    let (verified, offer, attempt) = before.unwrap().unwrap();
    assert!(
        attempt.is_err(),
        "verify={verified} review={offer} archive={attempt:?} worker={result} writes={}",
        rig.writes()
    );
    assert_eq!(verified["state"], "dispatching", "{verified}");
    if !revoke {
        assert_eq!(offer, json!({"status":"none"}));
        assert_eq!(rig.writes(), 1, "{result}");
        assert_eq!(rig.recover_request(A, "verify").await["state"], "confirmed");
        rig.queue_flush(A).await;
        assert_eq!(rig.writes(), 1);
        hold.release.notify_one();
        return;
    }
    assert_eq!(offer, json!({"status":"review_required"}));
    assert_eq!(
        rig.scalar("SELECT count(*) FROM write_audit WHERE action='archive_revoked'"),
        0
    );
    assert_eq!(rig.writes(), 0, "{result}");
    let review = rig.desktop_archive(None).unwrap();
    assert_eq!(review["status"], "unknown", "{result} {review}");
    assert_eq!(
        rig.desktop_archive(review["revision"].as_str()).unwrap(),
        json!({"archived":true})
    );
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1b_f1_scoped_preserves_sibling() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let (v, bid, b) = rig.shared_views().await;
    let hold = hold_worker(&rig, &v).await;
    assert_eq!(rig.queue_post(&bid, &b, B).await["state"], "queued");
    rig.exec_queue_sql("INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,created_at,updated_at)
        SELECT 'scoped','gone',session_id,service_id,runtime_pid,runtime_started_at_ms,directory,'set_agent','old','acknowledged',1,1 FROM opencode_native_actions WHERE action_id='act_queue_first';
        INSERT INTO opencode_windows_queue_actions(action_id,scope,route_version)
        SELECT 'scoped',scope,route_version FROM opencode_windows_queue_actions WHERE action_id='act_queue_first'");
    let review = rig.desktop_archive(None).unwrap();
    assert_eq!(review["status"], "unknown");
    assert_eq!(
        rig.desktop_archive(review["revision"].as_str()).unwrap(),
        json!({"archived":true})
    );
    assert_eq!(
        rig.scalar(
            "SELECT count(*) FROM opencode_outbox WHERE turn_terminal_evidence='manual_only'"
        ),
        1
    );
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0);
    let result = rig.queue_flush(B).await;
    assert_eq!(rig.writes(), 1, "{result}");
    assert_eq!(rig.queue_sent()["text"], B);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_unseen_expiry() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let v = rig.view().await;
    let hold = hold_worker(&rig, &v).await;
    let old = rig.queue_view(&rig.id, &v).await;
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1");
    rig.pair_again();
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let result = rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0, "{result}");
    let v = rig.view().await;
    let q = rig.queue_view(&rig.id, &v).await;
    assert_eq!(q["items"][0]["reasonCode"], "previous_dispatch_manual_only");
    assert_ne!(q["items"][0]["rowRevision"], old["items"][0]["rowRevision"]);
    let receipt = rig
        .queue_control(
            &rig.id,
            &v,
            B,
            json!({"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}),
            q["items"][0]["rowRevision"].as_str(),
        )
        .await;
    assert_eq!(receipt["state"], "settled");
    assert_eq!(rig.writes(), 1);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_read_only_tail_and_repeated_gap() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let v = rig.view().await;
    let hold = hold_worker(&rig, &v).await;
    let v = rig.view().await;
    assert_eq!(
        rig.queue_post(&rig.id, &v, "act_tail").await["state"],
        "queued"
    );
    let v = rig.view().await;
    let before = rig.queue_view(&rig.id, &v).await;
    rig.pair_again();
    assert_eq!(rig.queue_view(&rig.id, &v).await, before);
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1");
    let offer = rig.desktop_archive(None).unwrap();
    assert_eq!(offer["status"], "unsent");
    assert_eq!(
        rig.scalar(
            "SELECT count(*) FROM opencode_outbox WHERE turn_terminal_evidence='manual_only'"
        ),
        0
    );
    rig.pair_again();
    let once = rig.queue_view(&rig.id, &v).await;
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1");
    assert!(rig.desktop_archive(offer["revision"].as_str()).is_err());
    rig.pair_again();
    let fresh = rig.queue_view(&rig.id, &v).await;
    for i in 0..2 {
        assert_ne!(
            fresh["items"][i]["rowRevision"],
            once["items"][i]["rowRevision"]
        );
        assert_eq!(
            fresh["items"][i]["reasonCode"],
            "previous_dispatch_manual_only"
        );
    }
    for (id, old) in [("act_stale_first", before), ("act_stale_again", once)] {
        let (status,r)=post_action(&rig.app,Some(&rig.id),json!({"actionId":id,"sessionId":SID,"bindingToken":v["bindingToken"],"operation":{"kind":"retract_outbox","targetActionId":A}}),v["capabilityRevision"].as_str(),None,old["items"][0]["rowRevision"].as_str()).await;
        assert_eq!(status, 409, "{r}");
    }
    let r = rig
        .queue_control(
            &rig.id,
            &v,
            "act_current",
            json!({"kind":"retract_outbox","targetActionId":A}),
            fresh["items"][0]["rowRevision"].as_str(),
        )
        .await;
    assert_eq!(r["state"], "settled");
    rig.reopen_queue();
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.queue_flush("act_tail").await;
    assert_eq!(rig.writes(), 0);
    assert!(rig.hub.windows_outbox_worker_scopes().unwrap().is_empty());
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_new_sibling_after_gap() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let (a, bid, b) = rig.shared_views().await;
    let hold = hold_worker(&rig, &a).await;
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1");
    rig.pair_again();
    assert_eq!(rig.queue_post(&bid, &b, B).await["state"], "queued");
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let result = rig.queue_flush(B).await;
    assert_eq!(rig.writes(), 1, "{result}");
    assert_eq!(rig.queue_sent()["text"], B);
    rig.queue_turn(200, rig.queue_sent(), Some("succeeded"));
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 1);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_final_claim_and_read_failure() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.exec_queue_sql("ALTER TABLE remote_devices RENAME COLUMN validity_gap TO missing_gap");
    assert!(rig.hub.windows_outbox_worker_scopes().is_err());
    rig.exec_queue_sql(
        "ALTER TABLE remote_devices RENAME COLUMN missing_gap TO validity_gap;
        UPDATE remote_devices SET validity_gap='bad'",
    );
    assert!(rig.hub.windows_outbox_worker_scopes().unwrap().is_empty());
    assert!(rig.queue_flush(A).await.contains("OC_STORE_FAILED"));
    rig.exec_queue_sql("UPDATE remote_devices SET validity_gap=0;
        CREATE TRIGGER gap_at_claim AFTER UPDATE OF state ON opencode_native_actions WHEN NEW.state='dispatching'
        BEGIN UPDATE remote_devices SET validity_gap=validity_gap+1; END;");
    let result = rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0, "{result}");
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='queued'"),
        1
    );
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_outbox WHERE command_json IS NOT NULL"),
        1
    );
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_interrupted_reservation() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = rig.view().await;
    let lock = rig
        .hub
        .outbox_runtime()
        .session_lock(SID)
        .lock_owned()
        .await;
    {
        let post = rig.queue_post(&rig.id, &v, A);
        tokio::pin!(post);
        tokio::select! {r=&mut post=>panic!("提前返回 {r:?}"),_ = until(||rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='not_sent' AND reserve_gap_v1=0")==1)=>{}}
    }
    drop(lock);
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1");
    rig.pair_again();
    let fresh = rig.view().await;
    let replay = rig.queue_post(&rig.id, &fresh, A).await;
    assert_eq!(replay["state"], "not_sent", "{replay}");
    assert!(replay["reasonCode"].is_null());
    assert_eq!(rig.writes(), 0);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox"), 0);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE reserve_gap_v1=0"),
        1
    );
    let response = rig.recover_request(A, "abandon-unconfirmed").await;
    assert_eq!(response["reasonCode"], "user_abandoned");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_claimed_before_repair() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Arc::new(Rig::setup(true).await);
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let worker = rig.clone();
    let task = tokio::spawn(async move { worker.queue_flush(A).await });
    tokio::time::timeout(Duration::from_secs(10), rig.hold.started.notified())
        .await
        .unwrap();
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1");
    rig.pair_again();
    rig.hold.release.store(true, Ordering::SeqCst);
    let result = task.await.unwrap();
    assert_eq!(rig.writes(), 0, "{result}");
    assert_eq!(
        rig.scalar(
            "SELECT count(*) FROM opencode_outbox WHERE command_json IS NULL AND dispatch_seq_v1=1"
        ),
        1
    );
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_upgraded_scoped_queue() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.exec_queue_sql(
        "ALTER TABLE remote_devices DROP COLUMN validity_gap;
        ALTER TABLE opencode_native_actions DROP COLUMN reserve_gap_v1;
        ALTER TABLE opencode_outbox DROP COLUMN device_gap_v1;",
    );
    rig.reopen_queue();
    rig.pair_again();
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let result = rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 1, "{result}");
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_rebind_requires_immediate_claim() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1");
    rig.pair_again();
    let v = rig.view().await;
    let q = rig.queue_view(&rig.id, &v).await;
    let op = json!({"kind":"rebind_outbox","targetActionId":A});
    let (status,r)=post_action(&rig.app,Some(&rig.id),json!({"actionId":"act_deferred","sessionId":SID,"bindingToken":v["bindingToken"],"operation":op}),v["capabilityRevision"].as_str(),None,q["items"][0]["rowRevision"].as_str()).await;
    assert_eq!(status, 409, "{r}");
    assert_eq!(rig.writes(), 0);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox WHERE command_json IS NOT NULL AND action_id='act_queue_first'"),1);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox"), 1);
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let v = rig.view().await;
    let q = rig.queue_view(&rig.id, &v).await;
    let reply = rig
        .queue_control(&rig.id, &v, B, op, q["items"][0]["rowRevision"].as_str())
        .await;
    assert_eq!(rig.writes(), 1, "{reply}");
    assert_eq!(rig.queue_sent()["text"], A);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_f1_waiting_reservation() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let v = rig.view().await;
    let lock = rig
        .hub
        .outbox_runtime()
        .session_lock(SID)
        .lock_owned()
        .await;
    let post = rig.send(&v, A);
    until(||rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='not_sent' AND reserve_gap_v1=0")==1).await;
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1");
    rig.pair_again();
    drop(lock);
    let result = post.await.unwrap();
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_outbox"),
        0,
        "{result:?}"
    );
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='not_sent' AND reserve_gap_v1=0 AND reason_code IS NULL"),1);
    assert_eq!(
        rig.recover_request(A, "abandon-unconfirmed").await["reasonCode"],
        "user_abandoned"
    );
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_f1_corrupt_owner_isolated() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let (v, bid, b) = rig.shared_views().await;
    let hold = hold_worker(&rig, &v).await;
    assert_eq!(rig.queue_post(&bid, &b, B).await["state"], "queued");
    rig.restore_fixture_owner(chrono::Utc::now().timestamp_millis());
    rig.exec_queue_sql("UPDATE opencode_native_actions SET device_id='other-fixture' WHERE action_id='act_queue_first';
        UPDATE remote_devices SET validity_gap='bad' WHERE id='other-fixture'");
    let scopes = rig.hub.windows_outbox_worker_scopes().unwrap();
    assert_eq!(scopes.len(), 1);
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    assert!(rig.queue_flush(A).await.contains("OC_STORE_FAILED"));
    let result = rig.queue_flush(B).await;
    assert_eq!(rig.writes(), 1, "{result}");
    assert_eq!(rig.queue_sent()["text"], B);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox WHERE action_id='act_queue_first' AND command_json IS NOT NULL AND dispatch_seq_v1 IS NULL"),1);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_f1_previous_intent_revision() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    assert_eq!(
        rig.queue_post(&rig.id, &rig.view().await, A).await["state"],
        "confirmed"
    );
    let old = rig.view().await;
    rig.pair_again();
    assert_eq!(revision(&old), revision(&rig.view().await));
    rig.exec_queue_sql("UPDATE remote_devices SET last_seen_at=1");
    rig.pair_again();
    let (status, r) = rig
        .explicit_post(&rig.id, &old, "act_expired", revision(&old), None)
        .await;
    assert_eq!(status, 409, "{r}");
    assert_eq!(rig.writes(), 1);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_outbox WHERE action_id='act_expired'"),
        0
    );
    let fresh = rig.view().await;
    assert_ne!(revision(&old), revision(&fresh));
    let (status, r) = rig
        .explicit_post(&rig.id, &fresh, B, revision(&fresh), None)
        .await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(rig.writes(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_b1c_f1_missing_frozen_gap() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.exec_queue_sql("UPDATE opencode_outbox SET device_gap_v1=NULL");
    rig.reopen_queue();
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0);
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox WHERE command_json IS NOT NULL AND device_gap_v1 IS NULL"),1);
    let v = rig.view().await;
    let q = rig.queue_view(&rig.id, &v).await;
    assert_eq!(q["items"][0]["reasonCode"], "previous_dispatch_manual_only");
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_9c_f1_scoped_control_first() {
    scoped_inbox_readback(B).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_9c_f1_frozen_target_first() {
    scoped_inbox_readback(A).await;
}
async fn scoped_inbox_readback(first: &str) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let rig = Arc::new(rig);
    rig.reopen_queue();
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let v = rig.view().await;
    let rev = rig.queue_revision(&v, A).await;
    fs::write(rig.root.join("queue-drop-reply"), "").unwrap();
    let receipt = rig
        .queue_control(
            &rig.id,
            &v,
            B,
            json!({"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}),
            Some(&rev),
        )
        .await;
    assert_eq!(receipt["state"], "unconfirmed", "{receipt}");
    assert_eq!(rig.writes(), 1);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='unconfirmed'"),
        2
    );
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE action_id='act_queue_first' AND windows_send_binding IS NOT NULL"), 1);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_windows_queue_actions"),
        2
    );
    let inbox = rig.root.join("queue-inbox-id");
    let original_id = fs::read_to_string(&inbox).unwrap();
    assert_eq!(original_id, format!("msg_{A}"));
    fs::write(&inbox, format!("msg_{B}")).unwrap();
    for id in [first, A, B] {
        assert_eq!(
            rig.recover_request(id, "verify").await["state"],
            "unconfirmed"
        );
    }
    fs::write(&inbox, &original_id).unwrap();
    for id in [first, A, B] {
        let result = rig.recover_request(id, "verify").await;
        assert_eq!(
            result["state"],
            if id == A { "acknowledged" } else { "settled" },
            "{result}"
        );
        assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE action_id='act_queue_first' AND state='acknowledged' AND native_id='msg_act_queue_first'"),1);
        assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE action_id='act_queue_second' AND state='settled' AND native_id IS NULL AND reason_code IS NULL"),1);
    }
    assert_eq!(
        stage_state(&rig.view().await, "S8"),
        ("closed".into(), Some("settled".into()))
    );
    fs::remove_file(inbox).unwrap();
    if first == B {
        // 旧核对已经读完两个列表。用户在它写回前放弃，动作仍是已受理，理由已经更新。
        let entered = Arc::new(tokio::sync::Notify::new());
        let ready = entered.clone();
        let (resume, wait) = std::sync::mpsc::channel();
        let wait = std::sync::Mutex::new(wait);
        rig.hub
            .set_windows_action_before_settle_hook(Arc::new(move || {
                ready.notify_one();
                wait.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
            }));
        let reader = rig.clone();
        // 同步屏障不占用承载假服务 I/O 的 Tokio 工作线程。
        let runtime = tokio::runtime::Handle::current();
        let stale = tokio::task::spawn_blocking(move || {
            runtime.block_on(reader.recover_request(A, "verify"))
        });
        tokio::time::timeout(Duration::from_secs(10), entered.notified())
            .await
            .unwrap();
        let abandoned = rig.recover_request(A, "abandon-unconfirmed").await;
        assert_eq!(abandoned["state"], "acknowledged", "{abandoned}");
        assert_eq!(abandoned["reasonCode"], "user_abandoned");
        resume.send(()).unwrap();
        let latest = stale.await.unwrap();
        assert_eq!(latest["state"], "acknowledged", "{latest}");
        assert_eq!(latest["reasonCode"], "user_abandoned");
        rig.hub
            .set_windows_action_before_settle_hook(Arc::new(|| {}));
    } else {
        assert_eq!(
            rig.recover_request(A, "verify").await["state"],
            "unconfirmed"
        );
    }
    rig.queue_turn(
        200,
        json!({"id":original_id,"type":"user","text":A,"time":{"created":200}}),
        Some("succeeded"),
    );
    assert_eq!(rig.recover_request(A, "verify").await["state"], "confirmed");
    assert_eq!(rig.recover_request(B, "verify").await["state"], "settled");
    assert_eq!(rig.writes(), 1);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_joint_earlier_target_barrier() {
    earlier_target_barrier(false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_joint_earlier_owner_abandoned() {
    earlier_target_barrier(true, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_joint_earlier_other_abandoned() {
    earlier_target_barrier(false, true).await;
}

async fn earlier_target_barrier(same_owner: bool, abandoned: bool) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let (v, bid, b) = rig.shared_views().await;
    let hold = hold_worker(&rig, &v).await;
    assert_eq!(rig.queue_post(&bid, &b, B).await["state"], "queued");
    if !same_owner && abandoned {
        rig.restore_fixture_owner(chrono::Utc::now().timestamp_millis());
    }
    rig.hub.store().with(|c| {
        c.execute("INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at)
            SELECT 'scoped',CASE WHEN ?1 THEN device_id ELSE 'other-fixture' END,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,'set_agent','old','acknowledged',?2,1,1 FROM opencode_native_actions WHERE action_id=?3",
            rusqlite::params![same_owner,abandoned.then_some("user_abandoned"),A]).unwrap();
        c.execute("INSERT INTO opencode_windows_queue_actions(action_id,scope,route_version)
            SELECT 'scoped',scope,route_version FROM opencode_windows_queue_actions WHERE action_id=?1", [A]).unwrap();
    });
    assert_eq!(rig.writes(), 0);
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let result = rig.queue_flush(B).await;
    if same_owner && abandoned {
        assert_eq!(rig.writes(), 0, "{result}");
    }
    let next = rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 1, "{result} {next}");
    assert_eq!(
        rig.queue_sent()["text"],
        if same_owner && abandoned { A } else { B }
    );
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='acknowledged' AND action_id='scoped'"), 1);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM write_audit WHERE action='archive_revoked'"),
        0
    );
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_joint_revoked_head_idle_tail() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.restore_fixture_owner(chrono::Utc::now().timestamp_millis());
    rig.exec_queue_sql("UPDATE opencode_native_actions SET device_id='other-fixture' WHERE action_id='act_queue_first'");
    rig.hub
        .store()
        .with(|c| crate::remote::pairing::revoke_device(c, "other-fixture").unwrap());
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let v = rig.view().await;
    assert!(v["previousDispatchReason"].is_null());
    let receipt = rig.queue_post(&rig.id, &v, "act_tail").await;
    assert_eq!(receipt["state"], "queued", "{receipt}");
    rig.queue_flush(A).await;
    let q = rig.queue_view(&rig.id, &v).await;
    assert_eq!(q["items"].as_array().unwrap().len(), 1);
    assert_eq!(q["items"][0]["actionId"], "act_tail");
    assert!(q["items"][0]["reasonCode"].is_null());
    assert!(!q.to_string().contains(A));
    assert!(!q.to_string().contains("other-fixture"));
    let review = rig.archive_request(&rig.id, &v, None).await.1;
    assert_eq!(review["status"], "unsent");
    assert_eq!(
        rig.archive_request(&rig.id, &v, review["revision"].as_str())
            .await
            .1,
        json!({"archived":true})
    );
    rig.queue_flush("act_tail").await;
    assert_eq!(rig.writes(), 0);
    assert_eq!(
        rig.queue_view(&rig.id, &v).await["items"][0]["reasonCode"],
        "previous_dispatch_manual_only"
    );
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_joint_fifo_own() {
    previous_fifo(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_joint_fifo_other_device() {
    previous_fifo(true).await;
}

async fn previous_fifo(other_device: bool) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let (v, bid, b) = rig.shared_views().await;
    let hold = hold_worker(&rig, &v).await;
    assert_eq!(rig.queue_post(&bid, &b, B).await["state"], "queued");
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 1);
    fs::remove_file(rig.root.join("queue-end")).unwrap();
    if other_device {
        rig.restore_fixture_owner(chrono::Utc::now().timestamp_millis());
        rig.exec_queue_sql("UPDATE opencode_native_actions SET device_id='other-fixture' WHERE action_id='act_queue_second'");
    }
    let (v, _, b) = rig.shared_views().await;
    let q = rig.queue_view(&bid, &b).await;
    let rejected = rig
        .explicit_post(&bid, &b, "act_new", revision(&b), None)
        .await;
    assert_eq!(rejected.0, 409, "{rejected:?}");
    assert_eq!(rejected.1["error"], "OC_OUTBOX_PENDING", "{rejected:?} {q}");
    assert_eq!(q["fifoPending"], true);
    assert_eq!(rig.writes(), 1);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_outbox WHERE action_id='act_new'"),
        0
    );
    assert_eq!(
        rig.scalar("SELECT count(*) FROM write_audit WHERE action='confirm_new_intent'"),
        0
    );
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_outbox WHERE dispatch_seq_v1 IS NOT NULL"),
        1
    );
    if other_device {
        assert_eq!(q["items"], json!([]));
        assert!(!q.to_string().contains("other-fixture"));
        assert!(!q.to_string().contains(B));
        assert_ne!(rig.queue_view(&rig.id, &v).await["fifoPending"], true);
        let sent = rig
            .explicit_post(&rig.id, &v, "act_independent", revision(&v), None)
            .await;
        assert_eq!(sent.0, 200, "{sent:?}");
        assert_eq!(rig.queue_sent()["text"], "act_independent");
    } else {
        let row = q["items"][0]["rowRevision"].as_str().unwrap();
        let sent = rig
            .explicit_post(&bid, &b, "act_chosen", revision(&b), Some((B, row)))
            .await;
        assert_eq!(sent.0, 200, "{sent:?}");
        assert_eq!(rig.queue_sent()["text"], B);
    }
    assert_eq!(rig.writes(), 2);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_recovery_joint_live_acknowledged() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let v = rig.view().await;
    let rev = rig.queue_revision(&v, A).await;
    fs::write(rig.root.join("queue-drop-reply"), "").unwrap();
    let receipt = rig
        .queue_control(
            &rig.id,
            &v,
            B,
            json!({"kind":"prioritize_outbox","targetActionId":A,"expectedState":"idle"}),
            Some(&rev),
        )
        .await;
    assert_eq!(receipt["state"], "unconfirmed", "{receipt}");
    assert_eq!(
        rig.recover_request(A, "verify").await["state"],
        "acknowledged"
    );
    let blocked = rig.view().await;
    assert_eq!(
        stage_state(&blocked, "S8"),
        ("closed".into(), Some("settled".into()))
    );
    assert_eq!(
        blocked["previousDispatchReason"], "previous_dispatch_unverified",
        "{blocked}"
    );
    assert_eq!(blocked["inbox"][0]["id"], format!("msg_{A}"));
    assert!(blocked["previousDispatchRevision"].is_null());
    let abandoned = rig.recover_request(A, "abandon-unconfirmed").await;
    assert_eq!(abandoned["state"], "acknowledged");
    assert_eq!(abandoned["reasonCode"], "user_abandoned");
    let ready = rig.view().await;
    assert_eq!(
        ready["previousDispatchReason"], "previous_dispatch_waiting",
        "{ready}"
    );
    assert!(!revision(&ready).is_empty());
    assert_eq!(rig.writes(), 1);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_mode_paused() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    let view = rig.view().await;
    let q = rig.queue_view(&rig.id, &view).await;
    let r = rig
        .queue_control(
            &rig.id,
            &view,
            "act_mode_pause",
            json!({"kind":"set_outbox_paused","paused":true,"expectedRevision":q["revision"]}),
            None,
        )
        .await;
    assert_eq!(r["state"], "settled", "{r}");
    let v = rig.view().await;
    let receipt = rig.queue_post(&rig.id, &v, A).await;
    assert_eq!(receipt["state"], "queued", "{receipt}");
    let v = rig.view().await;
    let q = rig.queue_view(&rig.id, &v).await;
    let r = rig
        .queue_control(
            &rig.id,
            &v,
            "act_mode_resume",
            json!({"kind":"set_outbox_paused","paused":false,"expectedRevision":q["revision"]}),
            None,
        )
        .await;
    assert_eq!(r["state"], "settled", "{r}");
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0);
    let v = rig.view().await;
    let q = rig.queue_view(&rig.id, &v).await;
    assert_eq!(q["items"][0]["text"], A);
    let r = rig
        .queue_control(
            &rig.id,
            &v,
            "act_mode_take",
            json!({"kind":"retract_outbox","targetActionId":A}),
            q["items"][0]["rowRevision"].as_str(),
        )
        .await;
    assert_eq!(r["state"], "settled", "{r}");
    assert_eq!(rig.writes(), 0);
}

async fn initial_replay(case: &str) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    if case == "blank" {
        fs::remove_file(rig.root.join("payload")).unwrap();
    }
    let (v, _, _) = rig.shared_views().await;
    let send = |v: Value| {
        let body = if case == "agent" {
            json!({"actionId":A,"sessionId":SID,"bindingToken":v["bindingToken"],"operation":{"kind":"set_agent","agent":"build"}})
        } else {
            send_payload(
                A,
                SID,
                v["bindingToken"].as_str().unwrap(),
                A,
                "queue",
                vec![],
            )
        };
        let id = &rig.id;
        let app = &rig.app;
        async move {
            post_action(
                app,
                Some(id),
                body,
                v["capabilityRevision"].as_str(),
                None,
                None,
            )
            .await
        }
    };
    let lock = rig
        .hub
        .outbox_runtime()
        .session_lock(SID)
        .lock_owned()
        .await;
    {
        let post = send(v);
        tokio::pin!(post);
        tokio::select! {r=&mut post=>panic!("提前结束 {r:?}"),_ = until(||rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='not_sent' AND reason_code IS NULL")==1)=>{}}
    }
    drop(lock);
    match case {
        "blank" => fs::write(rig.root.join("payload"), "").unwrap(),
        "turn" => rig.queue_turn(
            200,
            json!({"id":"msg_user","type":"user","text":"other","time":{"created":200}}),
            Some("succeeded"),
        ),
        _ => fs::write(rig.root.join("first-mode"), "aba").unwrap(),
    }
    let fresh = rig.view().await;
    let (_, r) = send(fresh).await;
    assert_eq!(r["state"], "not_sent", "{r}");
    assert!(r["reasonCode"].is_null());
    assert_eq!(rig.writes(), 0, "{r}");
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox"), 0);
    let response = rig.recover_request(A, "abandon-unconfirmed").await;
    assert_eq!(response["reasonCode"], "user_abandoned", "{response}");
}
macro_rules! initial_reservation {
    ($test:ident,$case:literal) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $test() {
            initial_replay($case).await;
        }
    };
}
initial_reservation!(r3_initial_f1_replay_aba, "aba");
initial_reservation!(r3_initial_f1_replay_blank, "blank");
initial_reservation!(r3_initial_f1_replay_turn, "turn");
initial_reservation!(r3_initial_f1_replay_agent, "agent");

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_f1_reserve_faults() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    for (label,sql) in [
        ("ignored","CREATE TRIGGER bad_init BEFORE INSERT ON opencode_native_actions BEGIN SELECT RAISE(IGNORE); END;"),
        ("tampered","CREATE TRIGGER bad_init AFTER INSERT ON opencode_native_actions BEGIN UPDATE opencode_native_actions SET object_revision='initial-mode-v1-forged' WHERE action_id=NEW.action_id; END;"),
    ]{
        let v=rig.view().await;
        rig.exec_queue_sql(sql);
        let (status,r)=rig.send(&v,&format!("act_first_{label}")).await.unwrap();
        assert!(!status.is_success(),"{r}");
        assert_eq!(rig.scalar("SELECT count(*) FROM opencode_native_actions"),0);
        assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox"),0);
        assert_eq!(rig.writes(),0);
        rig.exec_queue_sql("DROP TRIGGER bad_init;");
    }
}

async fn old_queue_conflict(action: bool) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    rig.queue_turn(200, desktop(200), None);
    let view = rig.view().await;
    let hold = hold_worker(&rig, &view).await;
    fs::remove_file(rig.root.join("sent")).unwrap();
    fs::remove_file(rig.root.join("busy")).unwrap();
    let first = rig.view().await;
    fs::write(rig.root.join("first-mode"), "post-project").unwrap();
    if action {
        let (status, r) = rig.send(&first, "act_old_scope").await.unwrap();
        assert_eq!(status, 409, "{r}");
        assert_eq!(r["reasonCode"], "OC_ROUTE_WINDOW_MISMATCH");
    } else {
        let (status, _) = rig.pinned(first["bindingToken"].as_str().unwrap()).await;
        assert!(!status.is_success());
    }
    assert!(rig.root.join("fault-fired").exists());
    rig.queue_turn(200, desktop(200), Some("succeeded"));
    let fresh = rig.view().await;
    assert_ne!(fresh["capabilityRevision"], view["capabilityRevision"]);
    let result = rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 0, "{result}");
    assert_eq!(rig.scalar("SELECT count(*) FROM opencode_outbox WHERE dispatch_seq_v1 IS NULL AND command_json IS NOT NULL"),1);
    hold.release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_f1_old_queue_conflict() {
    old_queue_conflict(false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_f1_old_queue_action() {
    old_queue_conflict(true).await;
}

#[path = "created_queue_tests.rs"]
mod created_queue_tests;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_f2_cold_queue_keeps_internal_publication() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let view = rig.view().await;
    let worker = hold_worker(&rig, &view).await;
    rig.hub
        .evict_scope_source_for_tests(view["bindingToken"].as_str().unwrap());
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let (begin, at_commit) = std::sync::mpsc::channel();
    let (held, locked) = std::sync::mpsc::channel();
    let (release, waiting) = std::sync::mpsc::channel();
    let hub = rig.hub.clone();
    let holder = std::thread::spawn(move || {
        if at_commit.recv_timeout(Duration::from_secs(12)).is_err() {
            return false;
        }
        let _lock = hub.inner_state_lock_for_settlement();
        let _ = held.send(());
        // 旧队首提交须等待本锁释放。若错误地套用 SSE 的 15ms 门，提交会先失败。
        let _ = waiting.recv_timeout(Duration::from_millis(200));
        true
    });
    let result = NativeHub::with_window_commit_probe_for_tests(
        false,
        move |_| {
            begin.send(()).unwrap();
            locked.recv_timeout(Duration::from_secs(3)).unwrap();
        },
        rig.queue_flush(A),
    )
    .await;
    let _ = release.send(());
    let reached = holder.join().unwrap();
    let row = rig.hub.store().with(|c| {
        crate::database::dao::opencode_actions::get_action_conn(c, A)
            .unwrap()
            .unwrap()
    });
    let count = rig.writes();
    worker.release.notify_one();
    assert!(reached, "{result}");
    assert_eq!(count, 1, "{result} {:?}", row.reason_code);
    assert_eq!(
        row.state,
        crate::services::opencode_native::types::ActionState::Confirmed
    );
    assert_ne!(row.reason_code.as_deref(), Some(codes::OC_READ_BUSY));
    assert_eq!(rig.queue_sent()["text"], A);
    rig.queue_flush(A).await;
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_success() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let (a, bid, b) = rig.shared_views().await;
    let hold = hold_worker(&rig, &a).await;
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("queued_busy")
    );
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let result = rig.queue_flush(A).await;
    hold.release.notify_one();
    assert_eq!(rig.writes(), 1, "{result}");
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='confirmed'"),
        1
    );
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("confirmed")
    );
    assert_eq!(
        rig.hub
            .last_s8_stage(SID, Some(&bid), b["bindingToken"].as_str())
            .status,
        "idle"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_verify() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    fs::write(rig.root.join("queue-drop-reply"), "").unwrap();
    let result = rig.queue_flush(A).await;
    hold.release.notify_one();
    assert_eq!(rig.writes(), 1, "{result}");
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='unconfirmed'"),
        1
    );
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("upstream_sent_unconfirmed")
    );
    // 旧监听请求仍可核对账本，不能替当前监听发布结果。
    let old = rig.app.clone().layer(axum::Extension(
        crate::remote::server::OpenCodeLifecycleListener(rig.listener + 1),
    ));
    let response = old
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/m/api/v1/opencode/actions/{A}/verify"))
                .header("cookie", COOKIE)
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("upstream_sent_unconfirmed")
    );
    assert_eq!(
        rig.recover_request(A, "verify").await["state"],
        "acknowledged"
    );
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("acknowledged")
    );
    fs::remove_file(rig.root.join("queue-inbox-id")).unwrap();
    let user = json!({"id":format!("msg_{A}"),"type":"user","text":A,"time":{"created":200}});
    rig.queue_turn(200, user, Some("succeeded"));
    assert_eq!(rig.recover_request(A, "verify").await["state"], "confirmed");
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("confirmed")
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_notification() {
    use crate::services::opencode_native::connectivity::ConnectivityStage;
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    fs::write(rig.root.join("idle-watch"), "").unwrap();
    let (a, _, b) = rig.shared_views().await;
    let watch = |pid, v: &Value| {
        rig.hub
            .windows_readonly_watch(
                &make_session(SID, &rig.root.join("project"), pid),
                v["bindingToken"].as_str().unwrap(),
            )
            .unwrap()
    };
    let (mut rx, pin) = watch(rig.a.pid, &a);
    let (mut other, _pin) = watch(rig.b.pid, &b);
    until(|| rig.root.join("watch-read").exists()).await;
    let (stable, _, _) = rig.shared_views().await;
    let token = stable["bindingToken"].as_str().unwrap();
    let before = *rx.borrow_and_update();
    other.borrow_and_update();
    let ticket = || {
        rig.hub
            .s8_ticket(rig.hub.s8_generation(None), SID, Some(&rig.id), token)
            .unwrap()
    };
    let confirmed = ConnectivityStage {
        id: "S8",
        key: "action_pipeline",
        status: "ok",
        reason_code: Some("confirmed"),
    };
    let stale = ticket();
    let first = ticket();
    assert!(rig.hub.update_s8(first, confirmed, false));
    rig.hub.record_s8_stage(ticket(), confirmed);
    rig.hub.notify_s8(first, confirmed);
    assert!(rx.has_changed().unwrap());
    assert_eq!(*rx.borrow_and_update(), before + 1);
    assert!(!other.has_changed().unwrap());
    assert!(rig.hub.windows_subscription_current(&pin));
    rig.hub.record_s8_stage(ticket(), confirmed);
    rig.hub.record_s8_stage(stale, ConnectivityStage::s8_idle());
    for _ in 0..2 {
        let view = rig.view().await;
        assert_eq!(view["revision"], before + 1);
        assert_eq!(view["capabilityRevision"], stable["capabilityRevision"]);
        assert_eq!(stage_state(&view, "S8").1.as_deref(), Some("confirmed"));
    }
    assert!(!rx.has_changed().unwrap());
    assert!(!other.has_changed().unwrap());
    // 诊断更新短暂错过投影锁，不能等待下一次上游事件或另一个动作救场。
    let late = ticket();
    {
        let _guard = rig.hub.inner_state_lock_for_settlement();
        rig.hub.record_s8_stage(late, ConnectivityStage::s8_idle());
        std::thread::sleep(Duration::from_millis(1050));
    }
    tokio::time::timeout(Duration::from_secs(5), rx.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*rx.borrow_and_update(), before + 2);
    assert!(!other.has_changed().unwrap());
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_log() {
    use crate::services::opencode_native::connectivity::ACTION_LOGS;
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    let logs = ACTION_LOGS
        .scope(Default::default(), async {
            rig.queue_flush(A).await;
            rig.queue_flush(A).await;
            ACTION_LOGS.with(|log| log.take())
        })
        .await;
    hold.release.notify_one();
    assert_eq!(rig.writes(), 1);
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].0, "physical_v2");
    let logged_confirmed = |line: &str| line.split(',').next_back() == Some("S8:ok(confirmed)");
    assert!(logged_confirmed(&logs[0].1));
    assert!(!logged_confirmed("S8:fail(upstream_sent_unconfirmed)"));
    for private in [A, SID, DEV_ID, &rig.id] {
        assert!(!logs[0].1.contains(private));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_sql_failure() {
    use crate::services::opencode_native::connectivity::ACTION_LOGS;
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.queue_turn(100, desktop(100), None);
    let hold = hold_worker(&rig, &rig.view().await).await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    rig.exec_queue_sql("CREATE TRIGGER fail_finish BEFORE UPDATE OF state ON opencode_native_actions WHEN NEW.state='confirmed' BEGIN SELECT RAISE(ABORT,'injected'); END;");
    let logs = ACTION_LOGS
        .scope(Default::default(), async {
            rig.queue_flush(A).await;
            ACTION_LOGS.with(|log| log.take())
        })
        .await;
    hold.release.notify_one();
    assert_eq!(rig.writes(), 1);
    assert_eq!(
        rig.scalar("SELECT count(*) FROM opencode_native_actions WHERE state='dispatching'"),
        1
    );
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("upstream_sent_unconfirmed")
    );
    assert_eq!(logs.len(), 1);
    assert_eq!(
        logs[0].1.split(',').next_back(),
        Some("S8:fail(upstream_sent_unconfirmed)")
    );
    assert!(!logs[0].1.contains("injected"));
    rig.exec_queue_sql("DROP TRIGGER fail_finish");
    assert_eq!(rig.recover_request(A, "verify").await["state"], "confirmed");
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("confirmed")
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_handoff() {
    handoff_ticket(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_missing_ticket() {
    handoff_ticket(false).await;
}

async fn handoff_ticket(has_previous: bool) {
    use crate::services::opencode_native::connectivity::ConnectivityStage;
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    fs::write(rig.root.join("queue-drop-reply"), "").unwrap();
    let v = rig.view().await;
    assert_eq!(rig.queue_post(&rig.id, &v, A).await["state"], "unconfirmed");
    let ticket = || {
        rig.hub
            .s8_ticket(
                rig.hub.s8_generation(None),
                SID,
                Some(&rig.id),
                v["bindingToken"].as_str().unwrap(),
            )
            .unwrap()
    };
    let stage = ConnectivityStage {
        id: "S8",
        key: "action_pipeline",
        status: "fail",
        reason_code: Some("upstream_sent_unconfirmed"),
    };
    if !has_previous {
        rig.hub
            .record_s8_stage(ticket(), ConnectivityStage::s8_idle());
        assert!(rig.hub.current_s8_action(DEV_ID, A).is_none());
    }
    let t = ticket().for_action(DEV_ID, A);
    let hub = rig.hub.clone();
    rig.hub
        .set_windows_action_before_settle_hook(Arc::new(move || hub.record_s8_stage(t, stage)));
    let result = rig.recover_request(A, "verify").await;
    rig.hub
        .set_windows_action_before_settle_hook(Arc::new(|| {}));
    assert_eq!(result["state"], "acknowledged");
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("acknowledged")
    );
    // 后来另一张票据不能被旧动作重复核对改写。
    rig.hub
        .record_s8_stage(ticket().for_action(DEV_ID, B), stage);
    assert_eq!(
        rig.recover_request(A, "verify").await["state"],
        "acknowledged"
    );
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("upstream_sent_unconfirmed")
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_busy() {
    use crate::services::opencode_native::types::{ActionState, ActionView};
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = rig.view().await;
    assert_eq!(rig.queue_post(&rig.id, &v, A).await["state"], "confirmed");
    let ticket = rig
        .hub
        .s8_ticket(
            rig.hub.s8_generation(None),
            SID,
            Some(&rig.id),
            v["bindingToken"].as_str().unwrap(),
        )
        .unwrap();
    let (ready, started) = std::sync::mpsc::channel();
    let (release, waiting) = std::sync::mpsc::channel();
    let hub = rig.hub.clone();
    let guard = std::thread::spawn(move || {
        hub.store().with(|_| {
            ready.send(()).unwrap();
            let _ = waiting.recv_timeout(Duration::from_secs(2));
        })
    });
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    let start = std::time::Instant::now();
    let view = ActionView {
        action_id: A.into(),
        state: ActionState::Unconfirmed,
        reason_code: None,
        native_id: None,
        runtime_dead: None,
    };
    rig.hub
        .record_s8_receipt(ticket, DEV_ID, A, Ok(&view), true);
    let elapsed = start.elapsed();
    let current = || {
        rig.hub
            .last_s8_stage(SID, Some(&rig.id), v["bindingToken"].as_str())
            .reason_code
    };
    let during = current();
    let _ = release.send(());
    guard.join().unwrap();
    assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
    assert_eq!(during, Some("confirmed"));
    assert_eq!(current(), Some("confirmed"));
    assert_eq!(rig.recover_request(A, "verify").await["state"], "confirmed");
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("confirmed")
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_frontend_sql_failure() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let view = rig.view().await;
    rig.exec_queue_sql("CREATE TRIGGER fail_finish BEFORE UPDATE OF state ON opencode_native_actions WHEN NEW.state='confirmed' BEGIN SELECT RAISE(ABORT,'injected'); END;");
    let (status, reply) = rig.send(&view, A).await.unwrap();
    assert!(!status.is_success());
    assert_eq!(rig.writes(), 1);
    assert_eq!(
        stage_state(&reply, "S8").1.as_deref(),
        Some("upstream_sent_unconfirmed")
    );
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("upstream_sent_unconfirmed")
    );
    rig.exec_queue_sql("DROP TRIGGER fail_finish");
    assert_eq!(rig.recover_request(A, "verify").await["state"], "confirmed");
    assert_eq!(
        stage_state(&rig.view().await, "S8").1.as_deref(),
        Some("confirmed")
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_deferred_recovery() {
    use crate::services::opencode_native::connectivity::ConnectivityStage;
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = rig.view().await;
    let token = v["bindingToken"].as_str().unwrap();
    assert_eq!(rig.queue_post(&rig.id, &v, A).await["state"], "confirmed");
    let generation = rig.hub.s8_generation(None);
    let ticket = rig
        .hub
        .s8_ticket(generation, SID, Some(&rig.id), token)
        .unwrap()
        .for_action(DEV_ID, A);
    let unknown = ConnectivityStage {
        id: "S8",
        key: "action_pipeline",
        status: "fail",
        reason_code: Some("upstream_sent_unconfirmed"),
    };
    rig.hub.record_s8_stage(ticket, unknown);
    let current = || {
        rig.hub
            .last_s8_stage(SID, Some(&rig.id), Some(token))
            .reason_code
    };
    {
        let DeviceStore::Owned(lock) = rig.hub.store() else {
            panic!("isolated fixture")
        };
        let _lock = lock.lock().unwrap();
        rig.hub.sync_s8_recovery(generation, DEV_ID, A);
        std::thread::sleep(Duration::from_millis(1250));
        assert_eq!(current(), unknown.reason_code);
    }
    until(|| current() == Some("confirmed")).await;
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_s8_dispatch_deferred_receipt() {
    use crate::services::opencode_native::connectivity::ConnectivityStage;
    use crate::services::opencode_native::types::{ActionState, ActionView};
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = rig.view().await;
    let token = v["bindingToken"].as_str().unwrap();
    assert_eq!(rig.queue_post(&rig.id, &v, A).await["state"], "confirmed");
    let ticket = || {
        rig.hub
            .s8_ticket(rig.hub.s8_generation(None), SID, Some(&rig.id), token)
            .unwrap()
    };
    let read = || rig.hub.last_s8_stage(SID, Some(&rig.id), Some(token));
    let idle = ConnectivityStage::s8_idle();
    rig.hub.record_s8_stage(ticket(), idle);
    let DeviceStore::Owned(lock) = rig.hub.store() else {
        panic!("isolated fixture")
    };
    let old = ActionView {
        action_id: A.into(),
        state: ActionState::Unconfirmed,
        reason_code: None,
        native_id: None,
        runtime_dead: None,
    };
    let receipt = |owner: &str| {
        rig.hub
            .record_s8_receipt(ticket(), owner, A, Ok(&old), true);
    };
    {
        let _lock = lock.lock().unwrap();
        receipt(DEV_ID);
        assert_eq!(read(), idle);
    }
    until(|| read().reason_code == Some("confirmed")).await;
    // 新动作先于补核对生效，旧动作无权再占票。
    {
        let _lock = lock.lock().unwrap();
        receipt(DEV_ID);
        rig.hub
            .record_s8_stage(ticket().for_action(DEV_ID, B), idle);
    }
    rig.hub.refresh_deferred_s8();
    assert_eq!(read(), idle);
    // 不同属主和等锁期间撤权都不能借用这条已确认记录。
    {
        let _lock = lock.lock().unwrap();
        receipt("unrelated");
    }
    rig.hub.refresh_deferred_s8();
    assert_eq!(read(), idle);
    {
        let conn = lock.lock().unwrap();
        receipt(DEV_ID);
        crate::remote::pairing::revoke_device(&conn, DEV_ID).unwrap();
    }
    rig.hub.refresh_deferred_s8();
    assert_eq!(read(), idle);
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_queue_long_history() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, bid, _) = rig.shared_views().await;
    rig.queue_turn(100, desktop(100), Some("succeeded"));
    assert_eq!(rig.queue_post(&rig.id, &a, A).await["state"], "confirmed");
    let mut user = rig.queue_sent();
    user["turnId"] = json!("a_turn");
    user["time"]["created"] = json!(900);
    rig.queue_turn(900, user.clone(), Some("succeeded"));
    let mut rows: Vec<_> = (1..=400).map(desktop).collect();
    rows.push(user.clone());
    rows.push(json!({"type":"assistant","id":"msg_reply","parentID":user["id"],"turnID":"a_turn","finish":"stop","text":"done","time":{"created":902}}));
    let history = rig.root.join("long-history");
    for (i, fault) in ["no-tail", "conflict", "sid", "time", "id", "gap"]
        .into_iter()
        .enumerate()
    {
        let mut bad = rows.clone();
        match fault {
            "no-tail" => fs::write(rig.root.join("no-tail"), "").unwrap(),
            "conflict" => bad[0]["id"] = user["id"].clone(),
            "sid" => bad[400]["sessionID"] = json!("other"),
            "id" => bad[400]["id"] = json!("bad/id"),
            "gap" => bad[399]["time"]["created"] = json!(901),
            _ => bad[400]["time"]["created"] = json!(-1),
        }
        fs::write(&history, serde_json::to_vec(&bad).unwrap()).unwrap();
        let (_, _, v) = rig.shared_views().await;
        rig.blocked_direct(&bid, &v, &format!("act_long_bad_{i}"))
            .await;
        if i == 0 {
            fs::remove_file(rig.root.join("no-tail")).unwrap();
        }
    }
    fs::write(&history, serde_json::to_vec(&rows).unwrap()).unwrap();
    let (_, _, v) = rig.shared_views().await;
    let receipt = rig.queue_post(&bid, &v, B).await;
    assert_eq!(receipt["state"], "confirmed", "{receipt}");
    assert_eq!(rig.writes(), 2);
    assert_eq!(rig.queue_sent()["text"], B);
    assert_eq!(receipt["nativeId"], rig.queue_sent()["id"]);
}
