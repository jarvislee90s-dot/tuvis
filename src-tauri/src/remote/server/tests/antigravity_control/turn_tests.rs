use super::*;

#[test]
fn agy_p4_t27_stop() {
    use crate::services::antigravity_control::turn::can_stop;
    assert!(can_stop("r1", Some("r1"), true));
    assert!(!can_stop("r1", Some("r2"), true));
    assert!(!can_stop("r1", Some("r1"), false));
    assert!(!can_stop("r1", None, true));
}

impl Harness {
    pub(super) async fn stop_request(&self) -> Value {
        self.complete(0);
        self.fixture().progress.lock().unwrap().term = crate::session::TurnTermination::Unknown;
        *self.busy.lock().unwrap() = true;
        *self.fixture().stop.proven.lock().unwrap() = true;
        let v = self.call(VIEW, None, 200).await;
        assert!(
            v["allowed"].as_array().unwrap().contains(&json!("stop")),
            "{v}"
        );
        json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"stop","turn":v["turn"]})
    }
}
#[tokio::test]
async fn agy_p4_t27_routes() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let a = h.stop_request().await;
    for _ in 0..2 {
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "applied"
        );
    }
    assert_eq!(h.fixture().stop.stopped.lock().unwrap().len(), 1);
    use crate::database::dao::antigravity_control::{device_key, digest};
    let expected_turn = a["turn"].as_str().unwrap();
    let object = digest("interrupt-turn", &[expected_turn]);
    // 配对夹具返回 Cookie 请求头，设备身份只取配对库的设备 ID。
    let owner_for = |device: &str| {
        digest(
            "decision-owner",
            &[&device_key(device), TEST_HOST_ID, "a1", &object],
        )
    };
    let owner = owner_for("p4-one");
    let results = h.fixture().stop.results.lock().unwrap();
    assert_eq!(results.len(), 1);
    assert!(!results.contains_key(&owner_for("other-device")));
    assert!(!results.contains_key(&owner_for(&h.cookie)));
    let (link, turn, reason) = results[&owner].evidence();
    assert_eq!(turn, expected_turn);
    assert_eq!(reason, crate::session::TurnTermination::Aborted);
    assert_eq!(link.owner, owner);
    assert_eq!(link.object_key, object);
    assert_eq!(link.kind, "stop");
    assert!(!link.native_ref.is_empty());
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t27_late_and_corrupt_receipts() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for fault in [
        "natural",
        "idle",
        "desktop",
        "owner",
        "object",
        "turn",
        "kind",
        "channel",
        "fingerprint",
        "reference",
        "missing-now",
        "delayed",
    ] {
        let h = Harness::new();
        let a = h.stop_request().await;
        let f = h.fixture();
        *f.stop.fault.lock().unwrap() = Some(fault);
        f.stop.delayed.store(true, Ordering::Release);
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "unknown"
        );
        *h.busy.lock().unwrap() = true;
        f.target.lock().unwrap().turn = "next".into();
        assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
        f.stop.delayed.store(false, Ordering::Release);
        let state = if fault == "delayed" {
            "applied"
        } else {
            "unknown"
        };
        assert_eq!(h.call(GET, None, 200).await["state"], state, "{fault}");
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            state
        );
        assert!(*h.busy.lock().unwrap());
        assert_eq!(f.stop.stopped.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn agy_p4_t27_consumption_races() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for fault in [
        "idle",
        "successor",
        "service",
        "other",
        "child",
        "pending",
        "disconnect",
        "source",
        "disabled",
        "revoked",
        "lost-proof",
        "expired",
        "closed",
    ] {
        let h = Harness::new();
        let a = h.stop_request().await;
        let rt = h.rt.clone();
        let state = h.state.clone();
        let token = a["binding"].as_str().unwrap().to_string();
        *h.fixture().stop.before.lock().unwrap() = Some(Box::new(move || {
            let f = rt.fixture.as_ref().unwrap();
            match fault {
                "idle" => *f.busy.lock().unwrap() = false,
                "successor" => f.target.lock().unwrap().turn = "next".into(),
                "service" => f.target.lock().unwrap().peer.service.born += 1,
                "other" => f.target.lock().unwrap().peer.root = "b".into(),
                "child" => *f.child.lock().unwrap() = true,
                "pending" => f.progress.lock().unwrap().pending = true,
                "disconnect" => f.progress.lock().unwrap().disconnected = true,
                "source" => f.progress.lock().unwrap().source = None,
                "disabled" => {
                    state.store.with(|c| {
                        c.execute(
                            "UPDATE agent_tools SET enabled=0 WHERE id='antigravity'",
                            [],
                        )
                        .unwrap()
                    });
                }
                "revoked" => {
                    state.store.with(|c| {
                        c.execute("UPDATE remote_devices SET last_seen_at=0", [])
                            .unwrap()
                    });
                }
                "lost-proof" => *f.stop.proven.lock().unwrap() = false,
                "expired" => rt.expire_decision_for_test(&token),
                "closed" => rt.close(),
                _ => unreachable!(),
            }
        }));
        let code = match fault {
            "revoked" => 403,
            "closed" => 409,
            _ => 200,
        };
        let r = h.call(POST, Some(&a.to_string()), code).await;
        if code == 200 {
            assert_eq!(r["state"], "notSent", "{fault}");
        }
        if fault == "revoked" {
            h.call(GET, None, 403).await;
        }
        assert!(
            h.fixture().stop.stopped.lock().unwrap().is_empty(),
            "{fault}"
        );
    }
}

#[tokio::test]
async fn agy_p4_t27_queue_fenced_after_stop() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for delayed in [false, true] {
        let h = Harness::new();
        *h.fixture().queue.lock().unwrap() = true;
        let a = h.stop_request().await;
        let v = h.call(VIEW, None, 200).await;
        for id in ["first", "second"] {
            let mut send = send_from(&v);
            send["actionId"] = json!(id);
            send["text"] = json!(id);
            assert_eq!(
                h.call(POST, Some(&send.to_string()), 200).await["state"],
                "queued"
            );
        }
        h.fixture().stop.delayed.store(delayed, Ordering::Release);
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            if delayed { "unknown" } else { "applied" }
        );
        h.complete(0);
        let (listener, w) = h.run_listener();
        h.tick().await;
        drop(listener);
        w.await.unwrap();
        assert_eq!(h.count(), 0);
        let rows = h.state.store.with(|c| {
            c.query_row(
                "SELECT group_concat(action,',') FROM (SELECT action FROM agy_outbox ORDER BY seq)",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
        });
        assert_eq!(rows, "first,second");
    }
}

#[tokio::test]
async fn agy_p4_t27_cross_view_lock_and_expiry() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let mut other = h.fixture().target.lock().unwrap().clone();
    other.peer.view.pid = 18;
    other.peer.view.born += 1;
    h.fixture().extra_views.lock().unwrap().insert(18, other);
    let mut a = h.stop_request().await;
    h.rt.expire_decision_for_test(a["binding"].as_str().unwrap());
    h.call(POST, Some(&a.to_string()), 409).await;
    assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
    let fresh = h.call(VIEW, None, 200).await;
    a["binding"] = fresh["binding"].clone();
    a["actionId"] = json!("fresh");
    let cookie = paired_cookie(&h.state, "other");
    let v = check(&h.app, &VIEW.replace(SID, SID2), Some(&cookie), None, 200).await;
    let mut b = a.clone();
    b["binding"] = v["binding"].clone();
    b["sessionId"] = json!(SID2);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "applied"
    );
    check(&h.app, POST, Some(&cookie), Some(&b.to_string()), 409).await;
    assert_eq!(
        check(
            &h.app,
            &GET.replace(SID, SID2).replace("a1", "fresh"),
            Some(&cookie),
            None,
            200
        )
        .await["state"],
        "notSent"
    );
    assert_eq!(h.fixture().stop.stopped.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn agy_p4_t27_production_closed_and_malformed() {
    let h = Harness::new();
    let a = h.stop_request().await;
    let st = test_state();
    let cookie = paired_cookie(&st, "stop-readonly");
    assert_eq!(
        check(&router(st), POST, Some(&cookie), Some(&a.to_string()), 403).await["error"],
        "antigravity_read_only"
    );
    for (field, value, status) in [
        ("sessionId", "agy:app:100:17:a", 403),
        ("expectedHostId", "wrong", 409),
        ("reason", "aborted", 400),
        ("turn", " ", 400),
    ] {
        let mut b = a.clone();
        b[field] = json!(value);
        h.call(POST, Some(&b.to_string()), status).await;
    }
    assert!(h.fixture().stop.stopped.lock().unwrap().is_empty());
}

#[tokio::test]
async fn agy_p4_t27_send_source_barrier() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for corrupt in [true, false] {
        let h = Harness::new();
        let send = h.action().await;
        assert_eq!(
            h.call(POST, Some(&send.to_string()), 200).await["state"],
            "applied"
        );
        h.complete(1);
        let f = h.fixture();
        f.progress.lock().unwrap().term = crate::session::TurnTermination::Unknown;
        *f.stop.proven.lock().unwrap() = true;
        *h.busy.lock().unwrap() = true;
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["allowed"], json!(["stop"]));
        let a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"stop-source","kind":"stop","turn":v["turn"]});
        if corrupt {
            f.progress.lock().unwrap().owner = Some("other".into());
        }
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            if corrupt { "notSent" } else { "applied" }
        );
        assert_eq!(f.stop.stopped.lock().unwrap().len(), usize::from(!corrupt));
        assert_eq!(h.count(), 1);
    }
}

#[tokio::test]
async fn agy_p4_t27_observation_only_has_independent_stop() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let mut rt = super::pending_tests::shared_runtime(&h);
    rt.decisions_only = true;
    let rt = Arc::new(rt);
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), rt.clone());
    let f = rt.fixture.as_ref().unwrap();
    *h.busy.lock().unwrap() = true;
    let t = f.target.lock().unwrap().clone();
    let mut p = crate::services::antigravity_control::queue::Progress::default();
    p.source = Some(crate::services::antigravity_control::queue::Progress::source_for(&t));
    p.turn = t.turn.clone();
    p.order = t.order;
    *f.progress.lock().unwrap() = p;
    let v = check(&app, VIEW, Some(&h.cookie), None, 200).await;
    assert_eq!(v["allowed"], json!([]));
    *f.stop.proven.lock().unwrap() = true;
    let v = check(&app, VIEW, Some(&h.cookie), None, 200).await;
    assert_eq!(v["allowed"], json!(["stop"]));
    let a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"only-stop","kind":"stop","turn":v["turn"]});
    assert_eq!(
        check(&app, POST, Some(&h.cookie), Some(&a.to_string()), 200).await["state"],
        "applied"
    );
    assert_eq!(
        f.stop.stopped.lock().unwrap().as_slice(),
        &[(t.peer.root, t.turn)]
    );
    assert_eq!(f.count.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn agy_p4_t27_r1_same_scope_wrong_source_reference() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let a = h.action().await;
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "applied"
    );
    let (_listener, worker) = h.run_listener();
    h.complete(1);
    h.tick().await;
    assert!(!h.waiting());
    let mut b = h.action().await;
    b["actionId"] = json!("second");
    assert_eq!(
        h.call(POST, Some(&b.to_string()), 200).await["state"],
        "applied"
    );
    let f = h.fixture();
    *h.busy.lock().unwrap() = true;
    h.complete(2);
    f.progress.lock().unwrap().term = crate::session::TurnTermination::Unknown;
    *f.stop.proven.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    assert_eq!(v["allowed"], json!(["stop"]));
    let stop = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"stop-second","kind":"stop","turn":v["turn"]});
    {
        let mut links = f.links.lock().unwrap();
        let first = links
            .values()
            .find(|(_, l)| l.index == 1)
            .unwrap()
            .1
            .reference
            .clone();
        let second = &mut links.values_mut().find(|(_, l)| l.index == 2).unwrap().1;
        assert_ne!(first, second.reference);
        second.reference = first;
    }
    assert_eq!(
        h.call(POST, Some(&stop.to_string()), 200).await["state"],
        "notSent"
    );
    assert!(f.stop.stopped.lock().unwrap().is_empty());
    h.rt.close();
    worker.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t27_r1_stop_releases_only_original_wait() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for delayed in [false, true] {
        let h = Harness::new();
        let send = h.action().await;
        assert_eq!(
            h.call(POST, Some(&send.to_string()), 200).await["state"],
            "applied"
        );
        h.complete(1);
        let f = h.fixture();
        f.progress.lock().unwrap().term = crate::session::TurnTermination::Unknown;
        *f.stop.proven.lock().unwrap() = true;
        *h.busy.lock().unwrap() = true;
        f.stop.delayed.store(delayed, Ordering::Release);
        let v = h.call(VIEW, None, 200).await;
        let a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"stop-original","kind":"stop","turn":v["turn"]});
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            if delayed { "unknown" } else { "applied" }
        );
        if delayed {
            assert!(h.waiting());
            f.stop.delayed.store(false, Ordering::Release);
            assert_eq!(
                h.call(&GET.replace("a1", "stop-original"), None, 200).await["state"],
                "applied"
            );
        }
        let (listener, w) = h.run_listener();
        h.tick().await;
        assert!(!h.waiting());
        let next = h.call(VIEW, None, 200).await;
        assert_eq!(next["allowed"], json!(["send"]));
        assert_eq!(h.count(), 1);
        drop(listener);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t27_r1_queue_requires_explicit_resume() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for paused in [false, true] {
        let h = Harness::new();
        *h.fixture().queue.lock().unwrap() = true;
        let a = h.stop_request().await;
        let v = h.call(VIEW, None, 200).await;
        if paused {
            let pause = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"pause","kind":"pause","revision":"0"});
            h.call(OUT, Some(&pause.to_string()), 200).await;
        }
        for id in ["first", "second"] {
            let mut send = send_from(&v);
            send["actionId"] = json!(id);
            send["text"] = json!(id);
            assert_eq!(
                h.call(POST, Some(&send.to_string()), 200).await["state"],
                "queued"
            );
        }
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "applied"
        );
        let (listener, w) = h.run_listener();
        h.tick().await;
        let next = h.call(VIEW, None, 200).await;
        assert_eq!(next["outbox"]["paused"], paused);
        assert_eq!(next["outbox"]["waiting"], false);
        assert_eq!(next["outbox"]["items"][0]["summary"], "first");
        assert_eq!(next["outbox"]["items"][1]["summary"], "second");
        assert_eq!(h.count(), 0);
        let resume = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":next["binding"],"actionId":"resume","kind":"resume","revision":next["outbox"]["revision"]});
        h.call(OUT, Some(&resume.to_string()), 200).await;
        h.await_count(1).await;
        h.tick().await;
        assert_eq!(h.count(), 1);
        drop(listener);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t27_r1_reference_collision_unknown() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let a = h.stop_request().await;
    *h.fixture().stop.fault.lock().unwrap() = Some("collision");
    h.state.store.with(|c|c.execute_batch("CREATE TEMP TRIGGER occupy_stop AFTER UPDATE OF phase ON agy_actions WHEN NEW.kind='stop' AND NEW.phase='dispatching' BEGIN
 INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms,native_ref) VALUES(NEW.device,NEW.host,'earlier',NEW.session,NEW.scope,'send',NEW.fingerprint,'applied',0,lower(hex(zeroblob(32)))); END;").unwrap());
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "unknown"
    );
    assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
    assert_eq!(h.fixture().stop.stopped.lock().unwrap().len(), 1);
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM write_audit WHERE action='stop' AND result='unknown'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    });
}

#[tokio::test]
async fn agy_p4_t27_r1_late_stop_preserves_successor_wait_and_authorization() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let stop = h.stop_request().await;
    let mut send = send_from(&h.call(VIEW, None, 200).await);
    send["actionId"] = json!("next");
    assert_eq!(
        h.call(POST, Some(&send.to_string()), 200).await["state"],
        "queued"
    );
    h.fixture().stop.delayed.store(true, Ordering::Release);
    assert_eq!(
        h.call(POST, Some(&stop.to_string()), 200).await["state"],
        "unknown"
    );
    assert_eq!(h.call(VIEW, None, 200).await["outbox"]["canResume"], false);
    h.state.store.with(|c|c.execute_batch("UPDATE agy_lanes SET waiting_turn='successor',paused=1,revision=99;
      INSERT OR REPLACE INTO agy_relay(host,scope,resume_seq,resume_turn) SELECT host,scope,seq,'successor' FROM agy_outbox;").unwrap());
    h.fixture().stop.delayed.store(false, Ordering::Release);
    assert_eq!(h.call(GET, None, 200).await["state"], "applied");
    h.state.store.with(|c|assert!(c.query_row("SELECT waiting_turn='successor' AND paused AND revision=99 AND resume_turn='successor' AND resume_seq IS NOT NULL FROM agy_lanes JOIN agy_relay USING(host,scope)",[],|r|r.get::<_,bool>(0)).unwrap()));
}

impl Harness {
    fn t27_desktop_turn(&self) {
        *self.busy.lock().unwrap() = true;
        {
            let mut t = self.fixture().target.lock().unwrap();
            t.order += 1;
            t.turn = "desktop-t2".into();
        }
        self.idle_proof();
    }
    async fn t27_queue(&self, id: &str) {
        let v = self.call(VIEW, None, 200).await;
        let mut a = send_from(&v);
        a["actionId"] = json!(id);
        a["text"] = json!(id);
        assert_eq!(
            self.call(POST, Some(&a.to_string()), 200).await["state"],
            "queued"
        );
    }
}

#[tokio::test]
async fn agy_p4_t27_r2_old_items_require_resume_across_desktop_turn() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for remove in [false, true] {
        let h = Harness::new();
        *h.fixture().queue.lock().unwrap() = true;
        let stop = h.stop_request().await;
        h.t27_queue("old-a").await;
        h.t27_queue("old-b").await;
        assert_eq!(
            h.call(POST, Some(&stop.to_string()), 200).await["state"],
            "applied"
        );
        if remove {
            let v = h.call(VIEW, None, 200).await;
            h.call(OUT, Some(&item_edit(&v, "retract")), 200).await;
        }
        h.t27_desktop_turn();
        h.t27_queue("new-c").await;
        *h.busy.lock().unwrap() = false;
        h.complete(0);
        let (l, w) = h.run_listener();
        h.tick().await;
        assert_eq!(h.count(), 0);
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["outbox"]["paused"], false);
        assert_eq!(v["outbox"]["reason"], "stopped");
        assert_eq!(v["outbox"]["canResume"], true);
        assert_eq!(
            v["outbox"]["items"][0]["summary"],
            if remove { "old-b" } else { "old-a" }
        );
        h.call(OUT, Some(&relay_edit(&v, "explicit", "resume")), 200)
            .await;
        h.await_count(1).await;
        if !remove {
            h.complete(1);
            h.await_count(2).await;
        }
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t27_r2_pre_stop_resume_rejected_and_queryable() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let empty = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&empty, "pause-before", "pause")), 200)
        .await;
    h.t27_queue("original").await;
    let stop = h.stop_request().await;
    let before = h.call(VIEW, None, 200).await;
    let stale = relay_edit(&before, "stale-resume", "resume");
    assert_eq!(
        h.call(POST, Some(&stop.to_string()), 200).await["state"],
        "applied"
    );
    h.call(OUT, Some(&stale), 409).await;
    assert_eq!(
        h.call(&GET.replace("a1", "stale-resume"), None, 200).await["state"],
        "notSent"
    );
    h.call(OUT, Some(&stale), 409).await;
    let (l, w) = h.run_listener();
    h.tick().await;
    assert_eq!(h.count(), 0);
    let after = h.call(VIEW, None, 200).await;
    assert_ne!(before["outbox"]["revision"], after["outbox"]["revision"]);
    assert_eq!(after["outbox"]["paused"], true);
    let mut swapped = after.clone();
    swapped["binding"] = before["binding"].clone();
    h.call(
        OUT,
        Some(&relay_edit(&swapped, "wrong-ticket", "resume")),
        409,
    )
    .await;
    h.call(OUT, Some(&relay_edit(&after, "confirmed", "resume")), 200)
        .await;
    h.await_count(1).await;
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t27_r2_late_stop_drops_old_action_preserves_new_turn() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let send = h.action().await;
    assert_eq!(
        h.call(POST, Some(&send.to_string()), 200).await["state"],
        "applied"
    );
    h.complete(1);
    let f = h.fixture();
    f.progress.lock().unwrap().term = crate::session::TurnTermination::Unknown;
    *f.stop.proven.lock().unwrap() = true;
    *h.busy.lock().unwrap() = true;
    f.stop.delayed.store(true, Ordering::Release);
    let v = h.call(VIEW, None, 200).await;
    let stop = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"late-stop","kind":"stop","turn":v["turn"]});
    assert_eq!(
        h.call(POST, Some(&stop.to_string()), 200).await["state"],
        "unknown"
    );
    *f.queue.lock().unwrap() = true;
    h.t27_desktop_turn();
    h.t27_queue("new-b").await;
    f.stop.delayed.store(false, Ordering::Release);
    assert_eq!(
        h.call(&GET.replace("a1", "late-stop"), None, 200).await["state"],
        "applied"
    );
    h.state.store.with(|c|assert!(c.query_row("SELECT waiting_action IS NULL AND waiting_device IS NULL AND waiting_turn='desktop-t2' FROM agy_lanes",[],|r|r.get::<_,bool>(0)).unwrap()));
    let (l, w) = h.run_listener();
    h.tick().await;
    assert_eq!(h.count(), 1);
    *h.busy.lock().unwrap() = false;
    h.complete(0);
    h.tick().await;
    assert_eq!(h.count(), 1);
    let new_view = h.call(VIEW, None, 200).await;
    assert_eq!(new_view["outbox"]["reason"], "stopped");
    h.call(
        OUT,
        Some(&relay_edit(&new_view, "late-resume", "resume")),
        200,
    )
    .await;
    h.await_count(2).await;
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t27_r2_no_old_head_new_queue_is_independent() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    let stop = h.stop_request().await;
    assert_eq!(
        h.call(POST, Some(&stop.to_string()), 200).await["state"],
        "applied"
    );
    h.t27_desktop_turn();
    h.t27_queue("new-only").await;
    *h.busy.lock().unwrap() = false;
    h.complete(0);
    let (l, w) = h.run_listener();
    h.await_count(1).await;
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t27_r2_grant_never_transfers_to_different_head() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for kind in ["retract", "takeBack"] {
        let h = Harness::new();
        *h.fixture().queue.lock().unwrap() = true;
        let stop = h.stop_request().await;
        h.t27_queue("first").await;
        h.t27_queue("second").await;
        assert_eq!(
            h.call(POST, Some(&stop.to_string()), 200).await["state"],
            "applied"
        );
        let v = h.call(VIEW, None, 200).await;
        let request = relay_edit(&v, "lost-resume", "resume");
        h.call(OUT, Some(&request), 200).await;
        let refreshed = h.call(VIEW, None, 200).await;
        h.call(OUT, Some(&item_edit(&refreshed, kind)), 200).await;
        let after = h.call(VIEW, None, 200).await;
        let mut replay: Value = serde_json::from_str(&request).unwrap();
        replay["binding"] = after["binding"].clone();
        h.call(OUT, Some(&replay.to_string()), 200).await;
        assert_eq!(
            h.call(&GET.replace("a1", "lost-resume"), None, 200).await["state"],
            "applied"
        );
        let (l, w) = h.run_listener();
        h.tick().await;
        assert_eq!(h.count(), 0);
        assert_eq!(after["outbox"]["paused"], false);
        assert_eq!(after["outbox"]["reason"], "stopped");
        assert_eq!(after["outbox"]["items"][0]["summary"], "second");
        h.call(
            OUT,
            Some(&relay_edit(&after, "second-resume", "resume")),
            200,
        )
        .await;
        h.await_count(1).await;
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t27_r2_restart_stopped_head_requires_owner_and_fresh_confirmation() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let old = Harness::new();
    *old.fixture().queue.lock().unwrap() = true;
    let stop = old.stop_request().await;
    old.t27_queue("before-restart").await;
    assert_eq!(
        old.call(POST, Some(&stop.to_string()), 200).await["state"],
        "applied"
    );
    let old_view = old.call(VIEW, None, 200).await;
    old.rt.close();
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    h.complete(0);
    let app = router_with_runtime(old.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    let listener = crate::remote::antigravity_control::runtime::Listener(h.rt.clone());
    let w = listener.start(old.state.clone()).unwrap();
    h.tick().await;
    let other = paired_cookie(&old.state, "other");
    let foreign = check(&app, VIEW, Some(&other), None, 200).await;
    assert_eq!(foreign["outbox"]["canResume"], false);
    check(
        &app,
        OUT,
        Some(&other),
        Some(&relay_edit(&foreign, "foreign", "resume")),
        409,
    )
    .await;
    check(
        &app,
        OUT,
        Some(&old.cookie),
        Some(&relay_edit(&old_view, "old-listener", "resume")),
        409,
    )
    .await;
    assert_eq!(h.count(), 0);
    let fresh = check(&app, VIEW, Some(&old.cookie), None, 200).await;
    assert_eq!(fresh["outbox"]["canResume"], true);
    check(
        &app,
        OUT,
        Some(&old.cookie),
        Some(&relay_edit(&fresh, "restart", "resume")),
        200,
    )
    .await;
    h.await_count_in(1, &old.state).await;
    drop(listener);
    w.await.unwrap();
}

impl Harness {
    async fn stopped_with_desktop_turn() -> Self {
        let h = Harness::new();
        *h.fixture().queue.lock().unwrap() = true;
        let stop = h.stop_request().await;
        h.t27_queue("old-a").await;
        h.t27_queue("old-b").await;
        assert_eq!(
            h.call(POST, Some(&stop.to_string()), 200).await["state"],
            "applied"
        );
        h.t27_desktop_turn();
        h
    }
}

#[tokio::test]
async fn agy_p4_t27_r3_three_turns_require_actual_middle_completion() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for observed in [true, false] {
        let h = Harness::stopped_with_desktop_turn().await;
        h.t27_queue("new-c").await;
        let (l, w) = h.run_listener();
        if observed {
            *h.busy.lock().unwrap() = false;
            h.complete(0);
        } else {
            h.fixture().progress.lock().unwrap().disconnected = true;
        }
        h.tick().await;
        assert_eq!(h.count(), 0);
        *h.busy.lock().unwrap() = true;
        {
            let mut t = h.fixture().target.lock().unwrap();
            t.order += 1;
            t.turn = "desktop-t3".into();
        }
        h.idle_proof();
        h.tick().await;
        *h.busy.lock().unwrap() = false;
        h.complete(0);
        h.tick().await;
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["outbox"]["items"].as_array().unwrap().len(), 3);
        assert_eq!(v["outbox"]["reason"], "stopped");
        assert_eq!(v["outbox"]["canResume"], observed);
        assert_eq!(h.count(), 0);
        h.call(
            OUT,
            Some(&relay_edit(&v, "third", "resume")),
            if observed { 200 } else { 409 },
        )
        .await;
        if observed {
            h.await_count(1).await;
            assert_eq!(
                h.call(&GET.replace("a1", "old-a"), None, 200).await["state"],
                "applied"
            );
        } else {
            assert_eq!(
                h.call(&GET.replace("a1", "third"), None, 200).await["state"],
                "notSent"
            );
            let back = h.call(OUT, Some(&item_edit(&v, "takeBack")), 200).await;
            assert_eq!(back["draft"]["text"], "old-a");
            let next = h.call(VIEW, None, 200).await;
            assert_eq!(next["outbox"]["items"][0]["summary"], "old-b");
            assert_eq!(next["outbox"]["canResume"], false);
        }
        h.tick().await;
        assert_eq!(h.count(), u64::from(observed));
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t27_r3_busy_grant_matches_edit_readback_and_live_views() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for change in ["none", "pause", "retract", "lost"] {
        let h = Harness::stopped_with_desktop_turn().await;
        let v = h.call(VIEW, None, 200).await;
        let other = paired_cookie(&h.state, "other");
        let foreign = check(&h.app, VIEW, Some(&other), None, 200).await;
        assert_eq!(foreign["outbox"]["canResume"], false);
        check(
            &h.app,
            OUT,
            Some(&other),
            Some(&relay_edit(&foreign, "other-resume", "resume")),
            409,
        )
        .await;
        let result = h
            .call(OUT, Some(&relay_edit(&v, "busy-resume", "resume")), 200)
            .await;
        let url = VIEW.replace("/view", "/outbox");
        let readback = h
            .call(&format!("{url}&action_id=busy-resume"), None, 200)
            .await;
        let now = h.call(VIEW, None, 200).await;
        let page = h.call(&url, None, 200).await;
        for p in [&result, &readback, &now["outbox"], &page] {
            assert_eq!(p["waiting"], true);
            assert_eq!(p["paused"], false);
            assert!(p["reason"].is_null(), "{p}");
            assert_eq!(p["canResume"], false);
        }
        match change {
            "pause" => {
                h.call(OUT, Some(&relay_edit(&now, "pause-again", "pause")), 200)
                    .await;
            }
            "retract" => {
                h.call(OUT, Some(&item_edit(&now, "retract")), 200).await;
            }
            "lost" => {
                h.state
                    .store
                    .with(|c| c.execute("DELETE FROM agy_continuation", []).unwrap());
            }
            _ => {}
        }
        if change != "none" {
            let next = h.call(VIEW, None, 200).await;
            assert_eq!(next["outbox"]["reason"], "stopped");
            assert_eq!(next["outbox"]["canResume"], true);
        }
        *h.busy.lock().unwrap() = false;
        h.complete(0);
        let (l, w) = h.run_listener();
        h.tick().await;
        assert_eq!(h.count(), u64::from(change == "none"));
        if change != "none" {
            let fresh = h.call(VIEW, None, 200).await;
            h.call(OUT, Some(&relay_edit(&fresh, "new-grant", "resume")), 200)
                .await;
            h.await_count(1).await;
        }
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t27_r3_dispatching_head_only_waits_no_second_grant() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::stopped_with_desktop_turn().await;
    let v = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&v, "resume-unknown", "resume")), 200)
        .await;
    h.fixture().delayed.store(true, Ordering::Release);
    *h.busy.lock().unwrap() = false;
    h.complete(0);
    let (l, w) = h.run_listener();
    h.await_count(1).await;
    h.tick().await;
    let now = h.call(VIEW, None, 200).await;
    assert!(now["outbox"]["reason"].is_null());
    assert_eq!(now["outbox"]["waiting"], true);
    assert_eq!(now["outbox"]["canResume"], false);
    assert_eq!(now["outbox"]["items"][0]["editable"], false);
    h.call(OUT, Some(&relay_edit(&now, "no-repeat", "resume")), 409)
        .await;
    h.tick().await;
    assert_eq!(h.count(), 1);
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t28_foreign_waiting_display() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::stopped_with_desktop_turn().await;
    let v = h.call(VIEW, None, 200).await;
    let other = paired_cookie(&h.state, "other");
    h.call(OUT, Some(&relay_edit(&v, "busy-resume", "resume")), 200)
        .await;
    for url in [VIEW.to_string(), VIEW.replace("/view", "/outbox")] {
        let page = check(&h.app, &url, Some(&other), None, 200).await;
        let p = page.get("outbox").unwrap_or(&page);
        assert!(p["reason"].is_null(), "{p}");
        assert_eq!(p["canResume"], false);
        assert!(p["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["editable"] == false && row["summary"] == ""));
    }
}

#[tokio::test]
async fn agy_p4_t28_abc() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for path in ["native", "afterStop"] {
        let h = Harness::new();
        *h.fixture().queue.lock().unwrap() = true;
        h.stop_request().await;
        let v = h.call(VIEW, None, 200).await;
        for id in ["A", "B", "C"] {
            let mut send = send_from(&v);
            send["actionId"] = json!(id);
            send["text"] = json!(id);
            assert_eq!(
                h.call(POST, Some(&send.to_string()), 200).await["state"],
                "queued"
            );
        }
        *h.fixture().stop.native.lock().unwrap() = path == "native";
        *h.fixture().stop.after_stop.lock().unwrap() = true;
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["steerPath"], path, "{v}");
        let a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"jump","kind":"steer","turn":v["turn"],"path":path,"revision":v["outbox"]["revision"],"itemId":v["outbox"]["items"][1]["itemId"]});
        for _ in 0..2 {
            let result = h.call(POST, Some(&a.to_string()), 200).await;
            assert_eq!(result["state"],"applied","{path} {result} {} {:?}",h.count(),h.state.store.with(|c|c.query_row("SELECT group_concat(action||':'||phase||':'||ifnull(reason,'')) FROM agy_actions",[],|r|r.get::<_,String>(0))));
        }
        assert_eq!(
            h.fixture().stop.guided.lock().unwrap().len(),
            usize::from(path == "native")
        );
        assert_eq!(
            h.fixture().stop.stopped.lock().unwrap().len(),
            usize::from(path == "afterStop")
        );
        assert_eq!(h.count(), u64::from(path == "afterStop"));
        h.state.store.with(|c|assert_eq!(c.query_row("SELECT group_concat(action,',') FROM (SELECT action FROM agy_outbox ORDER BY seq)",[],|r|r.get::<_,String>(0)).unwrap(),"A,C"));
    }
}

impl Harness {
    pub(super) async fn jump_request(&self, path: &str) -> (Value, Value) {
        *self.fixture().queue.lock().unwrap() = true;
        self.stop_request().await;
        let v = self.call(VIEW, None, 200).await;
        for id in ["A", "B", "C"] {
            let mut a = send_from(&v);
            a["text"] = json!(id);
            a["actionId"] = json!(id);
            assert_eq!(
                self.call(POST, Some(&a.to_string()), 200).await["state"],
                "queued"
            );
        }
        *self.fixture().stop.native.lock().unwrap() = path == "native";
        *self.fixture().stop.after_stop.lock().unwrap() = true;
        let v = self.call(VIEW, None, 200).await;
        let a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"steer","turn":v["turn"],"path":path,"revision":v["outbox"]["revision"],"itemId":v["outbox"]["items"][1]["itemId"]});
        (v, a)
    }
}
#[tokio::test]
async fn agy_p4_t28_late_results_never_resubmit() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for mode in [
        "native",
        "afterStop",
        "delivery",
        "wrong",
        "revoked",
        "changed",
    ] {
        let h = Harness::new();
        let (_, a) = h
            .jump_request(if mode == "native" {
                "native"
            } else {
                "afterStop"
            })
            .await;
        let f = h.fixture();
        match mode {
            "wrong" => *f.stop.fault.lock().unwrap() = Some("owner"),
            "revoked" => {
                let enabled = h.enabled.clone();
                *f.stop.between.lock().unwrap() =
                    Some(Box::new(move || enabled.store(false, Ordering::Release)));
            }
            "changed" => {
                let busy = h.busy.clone();
                *f.stop.between.lock().unwrap() =
                    Some(Box::new(move || *busy.lock().unwrap() = true));
            }
            "delivery" => f.delayed.store(true, Ordering::Release),
            _ => f.stop.delayed.store(true, Ordering::Release),
        }
        let result = h.call(POST, Some(&a.to_string()), 200).await;
        if mode == "revoked" || mode == "changed" {
            assert_eq!(result["stopState"], "applied");
            assert_eq!(result["state"], "notSent");
            assert_eq!(h.count(), 0);
            continue;
        }
        assert_eq!(result["state"], "unknown", "{mode} {result}");
        f.stop.delayed.store(false, Ordering::Release);
        f.delayed.store(false, Ordering::Release);
        for _ in 0..2 {
            let r = h.call(GET, None, 200).await;
            assert_eq!(
                r["state"],
                match mode {
                    "afterStop" => "notSent",
                    "wrong" => "unknown",
                    _ => "applied",
                },
                "{mode} {r}"
            );
            if mode == "afterStop" {
                assert_eq!(r["stopState"], "applied")
            }
        }
        assert_eq!(h.count(), u64::from(mode == "delivery"));
        assert_eq!(
            f.stop.guided.lock().unwrap().len(),
            usize::from(mode == "native")
        );
        assert_eq!(
            f.stop.stopped.lock().unwrap().len(),
            usize::from(mode != "native")
        );
    }
}
#[tokio::test]
async fn agy_p4_t28_stale_or_mismatched_never_consumes() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for mode in [
        "withdraw",
        "drift",
        "wrongPath",
        "stop",
        "foreign",
        "pause",
        "oldView",
    ] {
        let h = Harness::new();
        let (v, mut a) = h.jump_request("afterStop").await;
        let f = h.fixture();
        match mode {
            "withdraw" => {
                let mut edit: Value = serde_json::from_str(&item_edit(&v, "retract")).unwrap();
                edit["itemId"] = a["itemId"].clone();
                h.call(OUT, Some(&edit.to_string()), 200).await;
            }
            "drift" => *f.stop.native.lock().unwrap() = true,
            "wrongPath" => a["path"] = json!("native"),
            "stop" => {
                let stop = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"s1","kind":"stop","turn":v["turn"]});
                h.call(POST, Some(&stop.to_string()), 200).await;
            }
            "foreign" => {
                let other = paired_cookie(&h.state, "other");
                check(&h.app, POST, Some(&other), Some(&a.to_string()), 409).await;
                continue;
            }
            "pause" => {
                h.call(OUT, Some(&relay_edit(&v, "pause", "pause")), 200)
                    .await;
            }
            _ => f.target.lock().unwrap().turn = "unrelated".into(),
        }
        if matches!(mode, "wrongPath" | "stop") {
            h.call(POST, Some(&a.to_string()), 409).await;
        } else {
            assert_eq!(
                h.call(POST, Some(&a.to_string()), 200).await["state"],
                "notSent",
                "{mode}"
            );
        }
        assert_eq!(h.count(), 0);
        assert!(f.stop.guided.lock().unwrap().is_empty());
        assert_eq!(
            f.stop.stopped.lock().unwrap().len(),
            usize::from(mode == "stop")
        );
    }
}

#[tokio::test]
async fn agy_p4_t28_paused_order_and_explicit_resume() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for path in ["native", "afterStop"] {
        let h = Harness::new();
        let (v, mut a) = h.jump_request(path).await;
        h.call(OUT, Some(&relay_edit(&v, "pause", "pause")), 200)
            .await;
        let v = h.call(VIEW, None, 200).await;
        a["binding"] = v["binding"].clone();
        a["revision"] = v["outbox"]["revision"].clone();
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "applied"
        );
        let n = u64::from(path == "afterStop");
        *h.busy.lock().unwrap() = false;
        h.complete(n);
        let (listener, w) = h.run_listener();
        h.tick().await;
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["outbox"]["paused"], true);
        assert_eq!(v["outbox"]["items"][0]["summary"], "A");
        assert_eq!(v["outbox"]["items"][1]["summary"], "C");
        assert_eq!(h.count(), n);
        assert_eq!(v["outbox"]["canResume"], true, "{path} {v}");
        h.call(OUT, Some(&relay_edit(&v, "resume", "resume")), 200)
            .await;
        h.await_count(n + 1).await;
        h.tick().await;
        assert_eq!(h.count(), n + 1);
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["outbox"]["items"][0]["summary"], "C");
        drop(listener);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t28_previous_owner_and_restart() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for mode in [
        "owner",
        "matching",
        "restart",
        "pauseBeforeSend",
        "expired",
        "ownerAfter",
        "linkAfter",
        "linkFinal",
    ] {
        let h = Harness::new();
        let mut send = h.action().await;
        send["actionId"] = json!("original");
        assert_eq!(
            h.call(POST, Some(&send.to_string()), 200).await["state"],
            "applied"
        );
        h.complete(1);
        let f = h.fixture();
        *f.queue.lock().unwrap() = true;
        *f.stop.after_stop.lock().unwrap() = true;
        *f.stop.proven.lock().unwrap() = true;
        f.progress.lock().unwrap().term = crate::session::TurnTermination::Unknown;
        *h.busy.lock().unwrap() = true;
        let v = h.call(VIEW, None, 200).await;
        let mut b = send_from(&v);
        b["actionId"] = json!("B");
        assert_eq!(
            h.call(POST, Some(&b.to_string()), 200).await["state"],
            "queued"
        );
        let v = h.call(VIEW, None, 200).await;
        let a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"steer","turn":v["turn"],"path":"afterStop","revision":v["outbox"]["revision"],"itemId":v["outbox"]["items"][0]["itemId"]});
        let state = h.state.clone();
        match mode {
            "ownerAfter" | "linkAfter" | "linkFinal" => {
                let rt = h.rt.clone();
                let hook = move || {
                    let f = rt.fixture.as_ref().unwrap();
                    if mode == "ownerAfter" {
                        f.progress.lock().unwrap().owner = None
                    } else {
                        f.links.lock().unwrap().clear()
                    }
                };
                if mode == "linkFinal" {
                    *f.before_submit.lock().unwrap() = Some(Box::new(hook))
                } else {
                    *f.stop.between.lock().unwrap() = Some(Box::new(hook))
                }
            }
            "owner" => f.progress.lock().unwrap().owner = Some("unrelated".into()),
            "expired" => {
                h.rt.expire_decision_for_test(v["binding"].as_str().unwrap())
            }
            "restart" => {
                *f.stop.between.lock().unwrap() = Some(Box::new(move || {
                    state.store.with(|c| {
                        crate::database::dao::antigravity_control::recover_interrupted(c, 100)
                            .unwrap();
                    })
                }))
            }
            "pauseBeforeSend" => {
                *f.before_submit.lock().unwrap() = Some(Box::new(move || {
                    state.store.with(|c| {
                        c.execute("UPDATE agy_lanes SET revision=revision+1,paused=1", [])
                            .unwrap();
                    })
                }))
            }
            _ => {}
        }
        let result = h
            .call(
                POST,
                Some(&a.to_string()),
                if mode == "expired" { 409 } else { 200 },
            )
            .await;
        if mode != "expired" {
            assert_eq!(
                result["state"],
                if mode == "matching" {
                    "applied"
                } else {
                    "notSent"
                },
                "{mode} {result}"
            );
        }
        assert_eq!(h.count(), if mode == "matching" { 2 } else { 1 });
        assert_eq!(
            f.stop.stopped.lock().unwrap().len(),
            usize::from(!matches!(mode, "owner" | "expired"))
        );
        if mode == "restart" {
            assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
        }
    }
}

#[tokio::test]
async fn agy_p4_t28_r1_ready_is_not_resume() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for index in [0, 1] {
        let h = Harness::new();
        let (v, mut a) = h.jump_request("afterStop").await;
        a["itemId"] = v["outbox"]["items"][index]["itemId"].clone();
        let app = h.app.clone();
        let cookie = h.cookie.clone();
        *h.fixture().stop.between.lock().unwrap() = Some(Box::new(move || {
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        let v = check(&app, VIEW, Some(&cookie), None, 200).await;
                        let page = check(
                            &app,
                            &VIEW.replace("/view", "/outbox"),
                            Some(&cookie),
                            None,
                            200,
                        )
                        .await;
                        check(
                            &app,
                            OUT,
                            Some(&cookie),
                            Some(&relay_edit(&v, "early", "resume")),
                            409,
                        )
                        .await;
                        for p in [&page, &v["outbox"]] {
                            assert_eq!(p["canResume"], false);
                            assert!(p["reason"].is_null());
                        }
                    })
            })
            .join()
            .unwrap();
        }));
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "applied"
        );
        assert_eq!(h.count(), 1);
    }
}
#[tokio::test]
async fn agy_p4_t28_r1_hold_prevents_selection() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for path in ["native", "afterStop"] {
        let h = Harness::new();
        let (_, a) = h.jump_request(path).await;
        h.enabled.store(false, Ordering::Release);
        let (l, w) = h.run_listener();
        h.tick().await;
        h.enabled.store(true, Ordering::Release);
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["outbox"]["reason"], "disabled");
        assert!(v["steerPath"].is_null(), "{v}");
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "notSent"
        );
        assert!(h.fixture().stop.stopped.lock().unwrap().is_empty());
        assert!(h.fixture().stop.guided.lock().unwrap().is_empty());
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["outbox"]["reason"], "disabled");
        h.call(OUT, Some(&relay_edit(&v, "restore", "resume")), 200)
            .await;
        drop(l);
        w.await.unwrap();
    }
}
#[tokio::test]
async fn agy_p4_t28_r1_second_window_display() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::stopped_with_desktop_turn().await;
    let v = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&v, "grant", "resume")), 200)
        .await;
    let other = paired_cookie(&h.state, "second");
    h.fixture().target.lock().unwrap().peer.view.pid = 18;
    let v = check(&h.app, &VIEW.replace(SID, SID2), Some(&other), None, 200).await;
    assert!(v["outbox"]["reason"].is_null(), "{v}");
    assert_eq!(v["outbox"]["canResume"], false);
    assert_eq!(v["outbox"]["items"][0]["editable"], false);
}

#[tokio::test]
async fn agy_p4_t28_r1_concurrent_late_snapshot_only() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let (_, a) = h.jump_request("afterStop").await;
    h.fixture().stop.delayed.store(true, Ordering::Release);
    let first = h.call(POST, Some(&a.to_string()), 200).await;
    assert_eq!(first["state"], "unknown");
    h.fixture().stop.delayed.store(false, Ordering::Release);
    let (one, two) = tokio::join!(h.call(GET, None, 200), h.call(GET, None, 200));
    for r in [one, two] {
        assert_eq!(r["stopState"], "applied");
        assert_eq!(r["state"], "notSent");
    }
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t28_r1_target_hold_cannot_be_bypassed() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for index in [0, 1] {
        let h = Harness::new();
        let (original, mut a) = h.jump_request("afterStop").await;
        a["itemId"] = original["outbox"]["items"][index]["itemId"].clone();
        let f = h.fixture();
        f.target.lock().unwrap().settings += 1;
        let (l, w) = h.run_listener();
        h.tick().await;
        f.target.lock().unwrap().settings -= 1;
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["outbox"]["reason"], "targetChanged");
        assert!(v["steerPath"].is_null());
        let other = paired_cookie(&h.state, "second");
        let foreign = check(&h.app, VIEW, Some(&other), None, 200).await;
        assert_eq!(foreign["outbox"]["canResume"], false);
        assert!(foreign["steerPath"].is_null());
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "notSent"
        );
        assert_eq!(h.count(), 0);
        assert!(f.stop.stopped.lock().unwrap().is_empty());
        h.call(OUT, Some(&relay_edit(&v, "restore", "resume")), 200)
            .await;
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t28_r2_one_owner() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for stop_first in [true, false] {
        for delayed in [true, false] {
            let h = Harness::new();
            let (v, jump) = h.jump_request("afterStop").await;
            h.fixture().stop.delayed.store(delayed, Ordering::Release);
            let stop = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"only-stop","kind":"stop","turn":v["turn"]});
            let post = |a: &Value| {
                h.app
                    .clone()
                    .oneshot(req_raw("POST", POST, Some(&h.cookie), Some(&a.to_string())))
            };
            let (a, b) = if stop_first {
                (&stop, &jump)
            } else {
                (&jump, &stop)
            };
            let (x, y) = tokio::join!(post(a), post(b));
            let mut codes = [x.unwrap().status().as_u16(), y.unwrap().status().as_u16()];
            codes.sort();
            let f = &h.fixture().stop;
            let states = [
                h.call(GET, None, 200).await,
                h.call(&GET.replace("a1", "only-stop"), None, 200).await,
            ];
            assert_eq!(codes, [200, 409], "{states:?}");
            let winner = if delayed { "unknown" } else { "applied" };
            assert_eq!(
                states.iter().filter(|s| s["state"] == winner).count(),
                1,
                "{states:?} attempts={} entries={}",
                f.attempts.load(Ordering::SeqCst),
                f.entries.load(Ordering::SeqCst)
            );
            assert_eq!(states.iter().filter(|s| s["state"] == "notSent").count(), 1);
            for (req, receipt) in [(&jump, &states[0]), (&stop, &states[1])] {
                assert_eq!(
                    h.call(POST, Some(&req.to_string()), 200).await["state"],
                    receipt["state"]
                );
            }
            assert_eq!(f.stopped.lock().unwrap().len(), 1);
            assert_eq!(f.entries.load(Ordering::SeqCst), 1);
            assert!(f.guided.lock().unwrap().is_empty());
            assert_eq!(h.count(), u64::from(states[0]["state"] == "applied"));
        }
    }
}

#[tokio::test]
async fn agy_p4_t28_r2_controlled_connection_contention() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for mode in ["direct", "jump", "disabled", "expired", "closed", "revoked"] {
        let h = Harness::new();
        let (v, mut a) = h.jump_request("afterStop").await;
        if mode == "direct" {
            a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"stop","turn":v["turn"]})
        }
        let st = h.state.clone();
        let rt = h.rt.clone();
        let token = v["binding"].as_str().unwrap().to_string();
        let enabled = h.enabled.clone();
        let f = &h.fixture().stop;
        *f.contend.lock().unwrap() = Some(Box::new(move || {
            let (ready, locked) = std::sync::mpsc::channel();
            let (release, wait) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                st.store.with(|c| {
                    ready.send(()).unwrap();
                    // 首次 try_with 返回后释放。测试线程只持合成配对库，不依赖定时抢占。
                    let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
                    match mode {
                        "disabled" => enabled.store(false, Ordering::Release),
                        "expired" => rt.expire_decision_for_test(&token),
                        "closed" => rt.close(),
                        "revoked" => {
                            c.execute("UPDATE remote_devices SET last_seen_at=0", [])
                                .unwrap();
                        }
                        _ => {}
                    }
                })
            });
            locked.recv().unwrap();
            release
        }));
        let response = h
            .app
            .clone()
            .oneshot(req_raw("POST", POST, Some(&h.cookie), Some(&a.to_string())))
            .await
            .unwrap();
        let body = body_string(response).await;
        let success = matches!(mode, "direct" | "jump");
        assert_eq!(
            f.stopped.lock().unwrap().len(),
            usize::from(success),
            "{mode} {body} attempts={} entries={}",
            f.attempts.load(Ordering::SeqCst),
            f.entries.load(Ordering::SeqCst)
        );
        assert_eq!(h.count(), u64::from(mode == "jump"));
        assert!(f.entries.load(Ordering::SeqCst) <= 1);
        if success {
            assert!(f.attempts.load(Ordering::SeqCst) >= 2);
            assert_eq!(h.call(GET, None, 200).await["state"], "applied");
        }
    }
}

#[tokio::test]
async fn agy_p4_t28_r2_same_window_new_settings() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::stopped_with_desktop_turn().await;
    let v = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&v, "grant", "resume")), 200)
        .await;
    let other = paired_cookie(&h.state, "other");
    h.fixture().target.lock().unwrap().settings += 1;
    for who in [&h.cookie, &other] {
        for url in [VIEW.to_string(), VIEW.replace("/view", "/outbox")] {
            let v = check(&h.app, &url, Some(who), None, 200).await;
            let page = v.get("outbox").unwrap_or(&v);
            assert_eq!(page["reason"], "stopped", "{page}");
            assert_eq!(page["canResume"], who == &h.cookie);
        }
    }
}

#[tokio::test]
async fn agy_p4_t28_r2_wrong_host_cannot_take_turn_lock() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let (v, jump) = h.jump_request("afterStop").await;
    let wrong=json!({"expectedHostId":"different-host","sessionId":SID,"binding":v["binding"],"actionId":"bad-host","kind":"stop","turn":v["turn"]}).to_string();
    let right = jump.to_string();
    let (_, result) = tokio::join!(
        h.call(POST, Some(&wrong), 409),
        h.call(POST, Some(&right), 200)
    );
    assert_eq!(result["state"], "applied");
    assert_eq!(h.fixture().stop.stopped.lock().unwrap().len(), 1);
    assert_eq!(h.count(), 1);
    h.call(&GET.replace("a1", "bad-host"), None, 404).await;
}

#[tokio::test]
async fn agy_p4_t28_r3_guidance_requires_new_confirmed_view() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for delayed in [true, false] {
        let h = Harness::new();
        let (old, jump) = h.jump_request("native").await;
        let other = paired_cookie(&h.state, "other");
        let foreign = check(&h.app, VIEW, Some(&other), None, 200).await;
        let stop = |v: &Value, id: &str| {
            json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":id,"kind":"stop","turn":v["turn"]}).to_string()
        };
        let f = h.fixture();
        f.stop.delayed.store(delayed, Ordering::Release);
        let r = h.call(POST, Some(&jump.to_string()), 200).await;
        if delayed {
            assert_eq!(r["state"], "unknown");
            let pending = h.call(VIEW, None, 200).await;
            assert!(!pending["allowed"]
                .as_array()
                .unwrap()
                .contains(&json!("stop")));
            h.call(POST, Some(&stop(&old, "premature")), 409).await;
            f.stop.delayed.store(false, Ordering::Release);
        }
        assert_eq!(h.call(GET, None, 200).await["state"], "applied");
        h.call(POST, Some(&stop(&old, "old-stop")), 409).await;
        check(
            &h.app,
            POST,
            Some(&other),
            Some(&stop(&foreign, "foreign")),
            409,
        )
        .await;
        let fresh = h.call(VIEW, None, 200).await;
        assert!(
            fresh["allowed"]
                .as_array()
                .unwrap()
                .contains(&json!("stop")),
            "{fresh}"
        );
        assert_eq!(fresh["steerPath"], "native");
        let mut next = jump.clone();
        next["actionId"] = json!("next");
        next["binding"] = fresh["binding"].clone();
        next["itemId"] = fresh["outbox"]["items"][0]["itemId"].clone();
        next["revision"] = fresh["outbox"]["revision"].clone();
        assert_eq!(
            h.call(POST, Some(&next.to_string()), 200).await["state"],
            "applied"
        );
        h.call(POST, Some(&stop(&fresh, "old-after-two")), 409)
            .await;
        let live = h.call(VIEW, None, 200).await;
        assert_eq!(
            h.call(POST, Some(&stop(&live, "now")), 200).await["state"],
            "applied"
        );
        assert_eq!(
            h.call(POST, Some(&jump.to_string()), 200).await["state"],
            "applied"
        );
        assert_eq!(h.call(GET, None, 200).await["state"], "applied");
        assert_eq!(f.stop.guided.lock().unwrap().len(), 2);
        assert_eq!(f.stop.stopped.lock().unwrap().len(), 1);
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t28_r3_completed_b_before_desktop_t3() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for observed in [true, false] {
        let h = Harness::new();
        let (v, mut a) = h.jump_request("afterStop").await;
        h.call(OUT, Some(&relay_edit(&v, "pause", "pause")), 200)
            .await;
        let v = h.call(VIEW, None, 200).await;
        a["binding"] = v["binding"].clone();
        a["revision"] = v["outbox"]["revision"].clone();
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "applied"
        );
        let (l, w) = h.run_listener();
        if observed {
            h.complete(1);
        } else {
            h.fixture().progress.lock().unwrap().disconnected = true;
        }
        h.tick().await;
        h.t27_desktop_turn();
        h.tick().await;
        *h.busy.lock().unwrap() = false;
        h.complete(0);
        h.tick().await;
        let next = h.call(VIEW, None, 200).await;
        assert_eq!(next["outbox"]["canResume"], observed, "{next}");
        assert_eq!(next["outbox"]["paused"], true);
        assert_eq!(next["outbox"]["items"][0]["summary"], "A");
        assert_eq!(next["outbox"]["items"][1]["summary"], "C");
        assert_eq!(h.count(), 1);
        h.call(
            OUT,
            Some(&relay_edit(&next, "resume", "resume")),
            if observed { 200 } else { 409 },
        )
        .await;
        if observed {
            h.await_count(2).await;
        }
        assert_eq!(h.count(), if observed { 2 } else { 1 });
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t28_r3_stop_unknown_cannot_authorize_direct_send() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for queue in [false, true] {
        let h = Harness::with_upload();
        *h.fixture().queue.lock().unwrap() = queue;
        let prior = h.call(VIEW, None, 200).await;
        let stop = h.stop_request().await;
        h.fixture().stop.delayed.store(true, Ordering::Release);
        assert_eq!(
            h.call(POST, Some(&stop.to_string()), 200).await["state"],
            "unknown"
        );
        let during = h.call(VIEW, None, 200).await;
        let mut old = send_from(&prior);
        old["actionId"] = json!("forbidden");
        h.call(POST, Some(&old.to_string()), 409).await;
        assert_eq!(h.count(), 0);
        for op in ["send", "attach"] {
            assert!(!during["allowed"].as_array().unwrap().contains(&json!(op)))
        }
        let mut upload=req_raw("POST","/m/api/v1/session-attachment?agent_type=antigravity&interaction_route=antigravity_cli&session_id=agy:cli:100:17:a&expected_host_id=test-host-stable&name=test.txt",Some(&h.cookie),Some("body"));
        upload.headers_mut().insert(
            "x-antigravity-expected-binding",
            prior["binding"].as_str().unwrap().parse().unwrap(),
        );
        assert_eq!(h.app.clone().oneshot(upload).await.unwrap().status(), 409);
        assert_eq!(h.fixture().upload_writes.load(Ordering::Acquire), 0);
        assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
        h.fixture().stop.delayed.store(false, Ordering::Release);
        assert_eq!(h.call(GET, None, 200).await["state"], "applied");
        assert_eq!(
            h.call(POST, Some(&old.to_string()), 200).await["state"],
            "notSent"
        );
        let latest = h.call(VIEW, None, 200).await;
        for (id, source) in [("before", &prior), ("during", &during)] {
            let mut stale = send_from(source);
            stale["actionId"] = json!(id);
            h.call(POST, Some(&stale.to_string()), 409).await;
        }
        old["binding"] = latest["binding"].clone();
        h.call(POST, Some(&old.to_string()), 409).await;
        assert_eq!(h.count(), 0);
        let mut fresh = send_from(&latest);
        fresh["actionId"] = json!("confirmed");
        assert_eq!(
            h.call(POST, Some(&fresh.to_string()), 200).await["state"],
            "applied"
        );
        assert_eq!(h.count(), 1);
    }
}

#[tokio::test]
async fn agy_p4_t28_r3_guidance_epoch_is_shared_between_windows() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for changed in [false, true] {
        let h = Harness::new();
        let (_, jump) = h.jump_request("native").await;
        let f = h.fixture();
        let mut t = f.target.lock().unwrap().clone();
        t.peer.view.pid = 18;
        t.peer.view.born += 1;
        f.extra_views.lock().unwrap().insert(18, t);
        let cookie = paired_cookie(&h.state, "other-window");
        let url = VIEW.replace(SID, SID2);
        let old = check(&h.app, &url, Some(&cookie), None, 200).await;
        let stop = |v: &Value, id: &str| {
            json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID2,"binding":v["binding"],"actionId":id,"kind":"stop","turn":v["turn"]}).to_string()
        };
        assert_eq!(
            h.call(POST, Some(&jump.to_string()), 200).await["state"],
            "applied"
        );
        check(
            &h.app,
            POST,
            Some(&cookie),
            Some(&stop(&old, "old-window")),
            409,
        )
        .await;
        let fresh = check(&h.app, &url, Some(&cookie), None, 200).await;
        if changed {
            f.extra_views.lock().unwrap().get_mut(&18).unwrap().turn = "later".into();
        }
        let r = check(
            &h.app,
            POST,
            Some(&cookie),
            Some(&stop(&fresh, "fresh-window")),
            200,
        )
        .await;
        assert_eq!(r["state"], if changed { "notSent" } else { "applied" });
        assert_eq!(f.stop.stopped.lock().unwrap().len(), usize::from(!changed));
        assert_eq!(f.stop.guided.lock().unwrap().len(), 1);
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t28_r3_settle_during_phase_read() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for stage in ["phase", "decision"] {
        let h = Harness::new();
        let (_, jump) = h.jump_request("native").await;
        let f = &h.fixture().stop;
        f.delayed.store(true, Ordering::Release);
        assert_eq!(
            h.call(POST, Some(&jump.to_string()), 200).await["state"],
            "unknown"
        );
        f.delayed.store(false, Ordering::Release);
        let app = h.app.clone();
        let cookie = h.cookie.clone();
        let hook = move || {
            std::thread::spawn(move||tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async{
                assert_eq!(check(&app,GET,Some(&cookie),None,200).await["state"],"applied");
                let v=check(&app,VIEW,Some(&cookie),None,200).await;
                let stop=json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"next-stop","kind":"stop","turn":v["turn"]});
                assert_eq!(check(&app,POST,Some(&cookie),Some(&stop.to_string()),200).await["state"],"applied");
            })).join().unwrap();
        };
        let at = if stage == "phase" {
            &f.interleave_read
        } else {
            &f.interleave_decision
        };
        *at.lock().unwrap() = Some(Box::new(hook));
        let result = h.call(GET, None, 200).await;
        assert_eq!(result["actionId"], "a1");
        assert_eq!(result["state"], "applied", "{stage}");
        assert_eq!(
            h.call(POST, Some(&jump.to_string()), 200).await["state"],
            "applied"
        );
        assert_eq!(f.guided.lock().unwrap().len(), 1);
        assert_eq!(f.stopped.lock().unwrap().len(), 1);
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t28_r3_confirmed_b_does_not_block_fresh_t3_stop() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let (_, a) = h.jump_request("afterStop").await;
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "applied"
    );
    h.complete(1);
    let (l, w) = h.run_listener();
    h.tick().await;
    h.t27_desktop_turn();
    let v = h.call(VIEW, None, 200).await;
    assert!(
        v["allowed"].as_array().unwrap().contains(&json!("stop")),
        "{v}"
    );
    let stop = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"stop-t3","kind":"stop","turn":v["turn"]});
    assert_eq!(
        h.call(POST, Some(&stop.to_string()), 200).await["state"],
        "applied"
    );
    assert_eq!(h.fixture().stop.stopped.lock().unwrap().len(), 2);
    assert_eq!(h.count(), 1);
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t28_r4_fresh_successors() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    *h.fixture().queue.lock().unwrap() = true;
    h.stop_request().await;
    h.t27_queue("B").await;
    *h.fixture().stop.after_stop.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    let a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"a1","kind":"steer","turn":v["turn"],"path":"afterStop","revision":v["outbox"]["revision"],"itemId":v["outbox"]["items"][0]["itemId"]});
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "applied"
    );
    *h.busy.lock().unwrap() = true;
    h.complete(1);
    h.fixture().progress.lock().unwrap().term = crate::session::TurnTermination::Unknown;
    h.t27_queue("D").await;
    h.t27_queue("E").await;
    *h.busy.lock().unwrap() = false;
    h.fixture().progress.lock().unwrap().term = crate::session::TurnTermination::Completed;
    let (l, w) = h.run_listener();
    h.tick().await;
    h.tick().await;
    assert_eq!(h.count(), 2);
    let v = h.call(VIEW, None, 200).await;
    assert_eq!(v["outbox"]["items"][0]["summary"], "E");
    assert_eq!(v["outbox"]["items"].as_array().unwrap().len(), 1);
    drop(l);
    w.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t28_r4_management_only() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let (_, a) = h.jump_request("afterStop").await;
    h.fixture().stop.delayed.store(true, Ordering::Release);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "unknown"
    );
    let v = h.call(VIEW, None, 200).await;
    assert!(
        v["allowed"]
            .as_array()
            .unwrap()
            .contains(&json!("manageQueue")),
        "{v}"
    );
    assert!(!v["allowed"].as_array().unwrap().contains(&json!("queue")));
}

#[tokio::test]
async fn agy_p4_t28_r4_delivery_contention() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (claim, mode) in [
        (false, "ok"),
        (true, "ok"),
        (false, "revoked"),
        (false, "expired"),
        (false, "closed"),
        (false, "disabled"),
        (true, "expired"),
        (false, "path"),
        (false, "claimLost"),
    ] {
        let h = Harness::new();
        let (v, a) = h.jump_request("afterStop").await;
        let (l, w) = h.run_listener();
        let st = h.state.clone();
        let rt = h.rt.clone();
        let enabled = h.enabled.clone();
        let token = v["binding"].as_str().unwrap().to_owned();
        let f = &h.fixture().stop;
        let slot = if claim {
            &f.claim_busy
        } else {
            &f.delivery_busy
        };
        *slot.lock().unwrap() = Some(Box::new(move || {
            let (ready, locked) = std::sync::mpsc::channel();
            let (release, wait) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                st.store.with(|c| {
                    ready.send(()).unwrap();
                    let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
                    match mode {
                        "path" => *rt.fixture.as_ref().unwrap().stop.native.lock().unwrap() = true,
                        "claimLost" => {
                            assert_eq!(
                                c.execute("DELETE FROM temp.agy_claims WHERE action='B'", [])
                                    .unwrap(),
                                1
                            );
                        }
                        "expired" => rt.expire_decision_for_test(&token),
                        "closed" => rt.close(),
                        "disabled" => enabled.store(false, Ordering::Release),
                        "revoked" => {
                            c.execute("UPDATE remote_devices SET last_seen_at=0", [])
                                .unwrap();
                        }
                        _ => {}
                    }
                })
            });
            locked.recv().unwrap();
            release
        }));
        let response = h
            .app
            .clone()
            .oneshot(req_raw("POST", POST, Some(&h.cookie), Some(&a.to_string())))
            .await
            .unwrap();
        let body = body_string(response).await;
        assert_eq!(f.stopped.lock().unwrap().len(), 1);
        assert_eq!(
            h.count(),
            u64::from(mode == "ok"),
            "claim={claim} {mode} {body}"
        );
        if mode == "ok" {
            assert_eq!(
                serde_json::from_str::<Value>(&body).unwrap()["state"],
                "applied"
            );
        }
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t28_r5_ready_ticket_never_enqueues() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for explicit in [true, false] {
        let h = Harness::with_upload();
        let (_, a) = h.jump_request("afterStop").await;
        let app = h.app.clone();
        let cookie = h.cookie.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        *h.fixture().stop.between.lock().unwrap() = Some(Box::new(move || {
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        tx.send(check(&app, VIEW, Some(&cookie), None, 200).await)
                            .unwrap();
                    });
            })
            .join()
            .unwrap();
        }));
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "applied"
        );
        let old = rx.try_recv().unwrap();
        assert!(
            old["allowed"]
                .as_array()
                .unwrap()
                .contains(&json!("manageQueue")),
            "{old}"
        );
        let fresh = h.call(VIEW, None, 200).await;
        assert_eq!(old["turn"], fresh["turn"]);
        assert!(
            fresh["allowed"]
                .as_array()
                .unwrap()
                .contains(&json!("queue")),
            "{fresh}"
        );
        let mut d = send_from(&old);
        d["actionId"] = json!("D");
        d["queueOnly"] = json!(explicit);
        h.call(POST, Some(&d.to_string()), 409).await;
        assert_eq!(
            h.call(&GET.replace("a1", "D"), None, 200).await["state"],
            "notSent"
        );
        assert_eq!(
            h.call(POST, Some(&d.to_string()), 200).await["state"],
            "notSent"
        );
        assert_eq!(
            h.call(VIEW, None, 200).await["outbox"]["revision"],
            fresh["outbox"]["revision"]
        );
        d["binding"] = fresh["binding"].clone();
        h.call(POST, Some(&d.to_string()), 409).await;
        d["actionId"] = json!("E");
        assert_eq!(
            h.call(POST, Some(&d.to_string()), 200).await["state"],
            "queued"
        );
        assert_eq!(h.count(), 1);
    }
}
