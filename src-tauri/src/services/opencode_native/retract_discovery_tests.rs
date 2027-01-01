//! 原设备无本地锚时，只按当前原窗实见的待发项找回自己的旧撤回。
use super::*;

const OLD: &str = "act_e2a_lost_anchor";
const ITEM: &str = "ibx-scope";

fn query(identity: &str) -> String {
    format!("sessionId={SID}&windowIdentity={identity}&retractItemId={ITEM}")
}

async fn discover(
    rig: &Rig,
    cookie: &str,
    params: &str,
    view: &Value,
    duplicate: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .uri(format!("/m/api/v1/opencode/actions?{params}"))
        .header("cookie", cookie);
    for (name, value) in [
        ("x-opencode-expected-binding", &view["bindingToken"]),
        (
            "x-opencode-object-revision",
            &view["inbox"][0]["objectRevision"],
        ),
    ] {
        if let Some(value) = value.as_str() {
            req = req.header(name, value);
            if duplicate == Some(name) {
                req = req.header(name, value);
            }
        }
    }
    let response = rig
        .app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = body_str(response).await;
    (
        status,
        serde_json::from_str(&body).unwrap_or(Value::String(body)),
    )
}

fn review(id: Option<&str>) -> Value {
    let items = id
        .into_iter()
        .map(|id| json!({"actionId":id,"state":"unconfirmed"}))
        .collect::<Vec<_>>();
    json!({"kind":"inbox_retract_review","items":items})
}

async fn unresolved(rig: &Rig) -> Value {
    let mut other = inbox_attachment_item();
    other["id"] = json!("ibx-second");
    rig.inbox_rows(json!([inbox_attachment_item(), other]));
    fs::write(rig.root.join("inbox-refused"), "").unwrap();
    let v = rig.view().await;
    let rev = v["inbox"][0]["objectRevision"].as_str().unwrap();
    let (status, result) = rig.inbox_action(&v, OLD, "retract", &[rev]).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["state"], "unconfirmed");
    rig.view().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_scoped_owner_only_and_recovery() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.hub.store().with(|c| {
        persist_device(
            c,
            &NewDevice {
                id: "dev-e1-other".into(),
                name: "other".into(),
                ua: "other-browser".into(),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .unwrap()
    });
    let v = unresolved(&rig).await;
    assert_eq!(v["inbox"][0]["retractBlock"], "own_pending");
    assert!(v["inbox"][1].get("retractBlock").is_none());
    let q = query(&rig.id);
    assert_eq!(
        discover(&rig, COOKIE, &q, &v, None).await,
        (StatusCode::OK, review(Some(OLD)))
    );
    // 即使复制同一窗的公开字段，未在本设备观察过的原项也不构成找回凭据。
    assert_eq!(
        discover(&rig, INBOX_OTHER_COOKIE, &q, &v, None).await.0,
        409
    );
    let other = inbox_other_view(&rig).await;
    assert_eq!(other["inbox"][0]["retractBlock"], "other_pending");
    for forbidden in [OLD, DEV_ID, "dev-e1-other"] {
        assert!(!other["inbox"].to_string().contains(forbidden));
    }
    assert_eq!(
        discover(&rig, INBOX_OTHER_COOKIE, &q, &other, None).await,
        (StatusCode::OK, review(None))
    );
    assert_eq!(rig.view().await["inbox"][0]["retractBlock"], "own_pending");
    rig.hub.abandon_unconfirmed(DEV_ID, OLD).await.unwrap();
    assert_eq!(
        discover(&rig, COOKIE, &q, &v, None).await,
        (StatusCode::OK, review(None))
    );
    let current = rig.view().await;
    assert!(current["inbox"][0].get("retractBlock").is_none());
    assert_eq!(
        inbox_other_view(&rig).await["inbox"][0]["retractBlock"],
        "other_pending"
    );
    let new_id = "act_e2a_new";
    let rev = current["inbox"][0]["objectRevision"].as_str().unwrap();
    assert_eq!(
        rig.inbox_action(&current, new_id, "retract", &[rev])
            .await
            .1["state"],
        "unconfirmed"
    );
    assert_eq!(
        discover(&rig, COOKIE, &q, &current, None).await,
        (StatusCode::OK, review(Some(new_id)))
    );
    rig.hub
        .store()
        .with(|conn| crate::remote::pairing::revoke_device(conn, DEV_ID).unwrap());
    assert_eq!(discover(&rig, COOKIE, &q, &v, None).await.0, 403);
    assert_eq!(
        inbox_other_view(&rig).await["inbox"][0]["retractBlock"],
        "revoked_pending"
    );
    assert_eq!(
        discover(&rig, INBOX_OTHER_COOKIE, &q, &other, None).await,
        (StatusCode::OK, review(None))
    );
    assert_eq!(rig.writes(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_old_window_no_anchor_no_migration() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let a = unresolved(&rig).await;
    rig.overlap().await;
    let b = rig
        .hub
        .windows_opened_sessions_checked(SID)
        .unwrap()
        .into_iter()
        .find(|w| w.pid == rig.b.pid)
        .unwrap()
        .identity;
    let q = query(&b);
    assert_eq!(discover(&rig, COOKIE, &q, &a, None).await.0, 409);
    let (status, dual) = get_json(
        &rig.app,
        &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={b}"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(dual["inbox"][0]["retractBlock"], "own_pending");
    assert!(!dual.to_string().contains(OLD));
    assert_eq!(
        discover(&rig, COOKIE, &q, &dual, None).await,
        (StatusCode::OK, review(Some(OLD)))
    );
    rig.a.close();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let (status, v) = get_json(
        &rig.app,
        &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={b}"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(v["inbox"][0]["retractBlock"], "own_pending");
    assert!(!v.to_string().contains(OLD));
    let list = format!("/m/api/v1/opencode/actions?sessionId={SID}&windowIdentity={b}");
    for _ in 0..2 {
        assert_eq!(get_json(&rig.app, &list).await, (StatusCode::OK, json!([])));
        assert_eq!(
            discover(&rig, COOKIE, &q, &v, None).await,
            (StatusCode::OK, review(Some(OLD)))
        );
    }
    assert_eq!(rig.e2_verify(OLD).await["state"], "unconfirmed");
    rig.hub.abandon_unconfirmed(DEV_ID, OLD).await.unwrap();
    assert_eq!(
        discover(&rig, COOKIE, &q, &v, None).await,
        (StatusCode::OK, review(None))
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_reject_ambiguous_or_stale_discovery() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = unresolved(&rig).await;
    let q = query(&rig.id);
    for bad in [
        format!("{q}&session_id={SID}"),
        format!("{q}&windowIdentity=bad"),
        format!("{q}&retractItemId=bad"),
        format!("{q}&deviceId=not-mine"),
        format!("{q}&actionId={OLD}"),
        format!("sessionId={SID}&retractItemId={ITEM}"),
        q.replace(ITEM, ""),
        q.replace(ITEM, "..%2Fprivate"),
        q.replace(ITEM, "item%00"),
    ] {
        let (status, body) = discover(&rig, COOKIE, &bad, &v, None).await;
        assert_eq!(status, 400, "{bad}");
        assert!(!body.to_string().contains(OLD));
    }
    for (path, header) in [
        ("/bindingToken", "x-opencode-expected-binding"),
        ("/inbox/0/objectRevision", "x-opencode-object-revision"),
    ] {
        assert_eq!(discover(&rig, COOKIE, &q, &v, Some(header)).await.0, 400);
        let mut wrong = v.clone();
        *wrong.pointer_mut(path).unwrap() = Value::Null;
        assert_eq!(discover(&rig, COOKIE, &q, &wrong, None).await.0, 400);
        *wrong.pointer_mut(path).unwrap() = json!("stale");
        assert_eq!(discover(&rig, COOKIE, &q, &wrong, None).await.0, 409);
    }
    assert_eq!(
        discover(&rig, COOKIE, &q.replace(ITEM, "ibx-second"), &v, None)
            .await
            .0,
        409
    );
    let mut changed = inbox_attachment_item();
    changed["payload"]["text"] = json!("new item");
    rig.inbox_rows(json!([changed]));
    assert_eq!(discover(&rig, COOKIE, &q, &v, None).await.0, 409);
    rig.inbox_rows(json!([]));
    assert_eq!(discover(&rig, COOKIE, &q, &v, None).await.0, 409);
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_revocation_while_reading() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = unresolved(&rig).await;
    let q = query(&rig.id);
    let hold = rig.root.join("hold-second-contract");
    fs::write(&hold, "").unwrap();
    let read = discover(&rig, COOKIE, &q, &v, None);
    tokio::pin!(read);
    tokio::select! {
        response = &mut read => panic!("必须先核对当前原项，实际 {response:?}"),
        _ = until(|| rig.root.join("second-contract-entered").exists()) => {}
    }
    rig.hub
        .store()
        .with(|c| crate::remote::pairing::revoke_device(c, DEV_ID).unwrap());
    fs::remove_file(hold).unwrap();
    let (status, body) = read.await;
    assert_eq!(status, 403);
    assert!(!body.to_string().contains(OLD));
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_receipt_hint_tracks_contract_not_write_permission() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.inbox_rows(json!([e2_item()]));
    let original = rig.view().await;
    assert_eq!(original["operationDecisions"]["retract"]["allowed"], true);
    assert_eq!(original["inbox"][0]["retractReceiptAvailable"], false);
    rig.e2_setup("current");
    assert_eq!(
        rig.view().await["inbox"][0]["retractReceiptAvailable"],
        true
    );
    let path = rig.root.join("contract");
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    doc["components"]["schemas"]
        .as_object_mut()
        .unwrap()
        .remove("Event.Seq")
        .unwrap();
    fs::write(path, doc.to_string()).unwrap();
    let changed = rig.view().await;
    assert_eq!(changed["operationDecisions"]["retract"]["allowed"], true);
    assert_eq!(changed["inbox"][0]["retractReceiptAvailable"], false);
    assert!(!rig.root.join("watch-open").exists() && !rig.root.join("before-log").exists());
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_barrier_scope_and_missing_evidence() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = unresolved(&rig).await;
    let q = query(&rig.id);
    let store = rig.hub.store();
    for column in [
        "session_id",
        "service_id",
        "runtime_pid",
        "runtime_started_at_ms",
        "operation",
        "request_key",
        "state",
    ] {
        let original: rusqlite::types::Value = store.with(|c| {
            c.query_row(
                &format!("SELECT {column} FROM opencode_native_actions WHERE action_id=?1"),
                [OLD],
                |row| row.get(0),
            )
            .unwrap()
        });
        let alter = match column {
            "runtime_pid" | "runtime_started_at_ms" => format!("{column}+1"),
            "state" => "'not_sent'".into(),
            "operation" => "'retract_outbox'".into(),
            _ => "'different'".into(),
        };
        store.with(|c| {
            c.execute(
                &format!("UPDATE opencode_native_actions SET {column}={alter} WHERE action_id=?1"),
                [OLD],
            )
            .unwrap()
        });
        assert_eq!(
            discover(&rig, COOKIE, &q, &v, None).await,
            (StatusCode::OK, review(None)),
            "{column}"
        );
        assert!(
            rig.view().await["inbox"][0].get("retractBlock").is_none(),
            "{column}"
        );
        store.with(|c| {
            c.execute(
                &format!("UPDATE opencode_native_actions SET {column}=?2 WHERE action_id=?1"),
                rusqlite::params![OLD, original],
            )
            .unwrap()
        });
    }
    assert_eq!(
        discover(&rig, COOKIE, &q, &v, None).await,
        (StatusCode::OK, review(Some(OLD)))
    );
    fs::write(rig.root.join("inbox-session-error"), "envelope").unwrap();
    let broken = rig.view().await;
    assert!(broken["inbox"][0].get("objectRevision").is_none());
    assert_eq!(broken["inbox"][0]["retractBlock"], "unavailable");
    assert_eq!(discover(&rig, COOKIE, &q, &v, None).await.0, 409);
    fs::remove_file(rig.root.join("inbox-session-error")).unwrap();
    let restored = rig.view().await;
    assert_eq!(restored["inbox"][0]["retractBlock"], "own_pending");
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_busy_during_read_never_returns_empty() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = unresolved(&rig).await;
    let q = query(&rig.id);
    let hold = rig.root.join("hold-second-contract");
    fs::write(&hold, "").unwrap();
    let read = discover(&rig, COOKIE, &q, &v, None);
    tokio::pin!(read);
    tokio::select! {
        response = &mut read => panic!("unexpected early result {response:?}"),
        _ = until(|| rig.root.join("second-contract-entered").exists()) => {}
    }
    let store = rig.hub.store().clone();
    assert_busy_before_release(
        &rig,
        &q,
        &v,
        move |wait| store.with(|_| wait()),
        || fs::remove_file(hold).unwrap(),
        read,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_busy_projection_before_pin() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = unresolved(&rig).await;
    let q = query(&rig.id);
    let hub = rig.hub.clone();
    assert_busy_before_release(
        &rig,
        &q,
        &v,
        move |wait| {
            let _guard = hub.inner_state_lock_for_settlement();
            wait()
        },
        || {},
        discover(&rig, COOKIE, &q, &v, None),
    )
    .await;
}

async fn assert_busy_before_release(
    rig: &Rig,
    query: &str,
    view: &Value,
    hold: impl FnOnce(Box<dyn FnOnce() -> bool>) -> bool + Send + 'static,
    resume: impl FnOnce(),
    read: impl std::future::Future<Output = (StatusCode, Value)>,
) {
    let before = rig.hub.delivery_membership(SID);
    let (status, body) = while_held(hold, resume, read).await;
    assert_eq!(rig.hub.delivery_membership(SID), before);
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["reasonCode"], "OC_READ_BUSY");
    assert!(!body.to_string().contains(OLD));
    assert_eq!(
        discover(rig, COOKIE, query, view, None).await,
        (StatusCode::OK, review(Some(OLD)))
    );
    assert_eq!(rig.writes(), 1);
}

async fn while_held<T>(
    hold: impl FnOnce(Box<dyn FnOnce() -> bool>) -> bool + Send + 'static,
    resume: impl FnOnce(),
    read: impl std::future::Future<Output = T>,
) -> T {
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, locked) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        hold(Box::new(move || {
            // 先退出持锁区，再断言失败。即使读错误地等待完整解锁也不能污染测试锁。
            let _ = entered.send(());
            locked
                .recv_timeout(std::time::Duration::from_secs(3))
                .is_ok()
        }))
    });
    waiting.await.unwrap();
    resume();
    let result = read.await;
    let _ = release.send(());
    let released_after_response = holder.join().unwrap();
    assert!(released_after_response, "read waited for the lock");
    result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_busy_during_pin_recheck() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = unresolved(&rig).await;
    let q = query(&rig.id);
    let hold = rig.root.join("hold-confirm");
    fs::write(&hold, "").unwrap();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    let token = v["bindingToken"].as_str().unwrap();
    let rev = v["inbox"][0]["objectRevision"].as_str().unwrap();
    // 直接看投影返回的错误，避免 HTTP 最后设备复核的 503 掩盖更早的错误归因。
    let read = rig
        .hub
        .review_inbox_retract(&session, DEV_ID, &rig.id, token, ITEM, rev);
    tokio::pin!(read);
    tokio::select! {
        _ = &mut read => panic!("unexpected early result"),
        _ = until(|| rig.root.join("confirm-entered").exists()) => {}
    }
    let store = rig.hub.store().clone();
    let before = rig.hub.delivery_membership(SID);
    let result = while_held(
        move |wait| store.with(|_| wait()),
        || fs::remove_file(hold).unwrap(),
        read,
    )
    .await;
    assert_eq!(result.err().unwrap().code, "OC_READ_BUSY");
    assert_eq!(before, rig.hub.delivery_membership(SID));
    assert_eq!(
        discover(&rig, COOKIE, &q, &v, None).await,
        (StatusCode::OK, review(Some(OLD)))
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_busy_sse_preserves_active_scope() {
    busy_sse(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_busy_sse_unsubscribe_clears_deferred_read() {
    busy_sse(true).await;
}

async fn busy_sse(unsubscribe: bool) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let v = unresolved(&rig).await;
    let token = v["bindingToken"].as_str().unwrap();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    fs::write(rig.root.join("idle-watch"), "").unwrap();
    let (mut rx, old) = rig.hub.windows_readonly_watch(&session, token).unwrap();
    until(|| rig.root.join("watch-read").exists()).await;
    let view = rig.view().await;
    rx.borrow_and_update();
    let before = rig.hub.delivery_membership(SID);
    let permit = rig
        .hub
        .windows_lock_window_permit_for_tests(SID, rig.a.pid)
        .unwrap();
    let hold = rig.root.join("hold-confirm");
    fs::write(&hold, "").unwrap();
    // 只发送一次上游通知，去掉第二条，第一条的修订应保持不变。
    rig.inbox_rows(json!([inbox_attachment_item()]));
    fs::write(rig.root.join("event-once"), "").unwrap();
    until(|| rig.root.join("confirm-entered").exists()).await;
    assert!(permit.try_lock().is_err());
    let store = rig.hub.store().clone();
    let _permit = while_held(
        move |wait| store.with(|_| wait()),
        || fs::remove_file(hold).unwrap(),
        permit.lock(),
    )
    .await;
    assert_eq!(rig.hub.delivery_membership(SID), before);
    assert!(!rx.has_changed().unwrap());
    assert!(rig.hub.windows_subscription_current(&old));
    if unsubscribe {
        drop(rx);
        fs::remove_file(rig.root.join("watch-read")).unwrap();
        drop(_permit);
        tokio::time::sleep(Duration::from_millis(2300)).await;
        assert!(!rig.root.join("watch-read").exists());
        assert_eq!(rig.writes(), 1);
        return;
    }
    drop(_permit);
    tokio::time::timeout(Duration::from_secs(8), rx.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        *rx.borrow_and_update(),
        view["revision"].as_u64().unwrap() + 1
    );
    assert!(rig.hub.windows_subscription_current(&old));
    fs::remove_file(rig.root.join("watch-read")).unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(2300), rx.changed())
            .await
            .is_err()
    );
    assert!(!rig.root.join("watch-read").exists());
    let q = query(&rig.id);
    assert_eq!(
        discover(&rig, COOKIE, &q, &view, None).await,
        (StatusCode::OK, review(Some(OLD)))
    );
    let restored = rig.view().await;
    assert_eq!(restored["inbox"].as_array().unwrap().len(), 1);
    assert_eq!(restored["capabilityRevision"], view["capabilityRevision"]);
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_f2_before_publication_busy_has_no_effect() {
    check_publication(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2a_f2_after_publication_busy_rejects_delivery() {
    check_publication(true).await;
}

async fn check_publication(after: bool) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.inbox_rows(json!([inbox_attachment_item()]));
    let path = format!(
        "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
        rig.id
    );
    async fn inject(rig: &Rig, path: &str, after: bool) -> String {
        let store = rig.hub.store().clone();
        let (sent, token) = std::sync::mpsc::channel();
        let read = NativeHub::with_window_commit_probe_for_tests(
            after,
            move |binding| {
                // 仅将此用例专属内存库的退役表变为不可读。设备与凭据表保持可用，
                // 避免设备查询先拒绝，从而看不见发布前后的区别。
                store.with(|c| c.execute("ALTER TABLE opencode_bridge_retired_incarnations RENAME TO unavailable_retirements",[]).unwrap());
                sent.send(binding.to_owned()).unwrap();
            },
            get_json(&rig.app, path),
        );
        let (status, body) = read.await;
        let token = token.try_recv().expect("must reach the publication probe");
        rig.hub.store().with(|c| c.execute("ALTER TABLE unavailable_retirements RENAME TO opencode_bridge_retired_incarnations",[]).unwrap());
        assert_eq!(status, 503, "{body}");
        assert_eq!(body["reasonCode"], "OC_READ_BUSY");
        assert!(body.get("inbox").is_none() && body.get("messages").is_none());
        token
    }
    let token = inject(&rig, &path, after).await;
    let expected = usize::from(after);
    assert_eq!(rig.hub.windows_binding_count_for_tests(SID), expected);
    assert_eq!(
        rig.hub
            .windows_seen_windows_for_tests()
            .contains_key(&(SID.into(), rig.a.pid)),
        after
    );
    assert_eq!(
        rig.hub.windows_read_revision_for_tests(SID, &token),
        after.then_some(1)
    );
    let credential = rig.hub.store().with(|c| {
        crate::database::dao::opencode_outbox::windows_credential(c, DEV_ID, SID, &token).unwrap()
    });
    assert_eq!(credential.is_some(), after);
    assert!(rig
        .hub
        .observed_revisions_for(DEV_ID, SID, &token)
        .is_none());
    let restored = rig.view().await;
    assert_eq!(restored["bindingToken"], token);
    assert_eq!(restored["revision"], 1);
    fs::write(rig.root.join("idle-watch"), "").unwrap();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    let (mut rx, _pin) = rig.hub.windows_readonly_watch(&session, &token).unwrap();
    until(|| rig.root.join("watch-read").exists()).await;
    rig.view().await;
    let old = *rx.borrow_and_update();
    let old_observation = rig.hub.observed_revisions_for(DEV_ID, SID, &token).unwrap();
    let mut changed = inbox_attachment_item();
    changed["payload"]["text"] = json!("changed");
    rig.inbox_rows(json!([changed]));
    assert_eq!(inject(&rig, &path, after).await, token);
    assert_eq!(rx.has_changed().unwrap(), after);
    assert_eq!(*rx.borrow_and_update(), old + u64::from(after));
    assert_eq!(
        rig.hub.observed_revisions_for(DEV_ID, SID, &token).unwrap(),
        old_observation
    );
    let fresh = rig.view().await;
    assert_eq!(fresh["revision"], old + 1);
    assert_eq!(fresh["inbox"][0]["text"], "changed");
    assert_eq!(rx.has_changed().unwrap(), !after);
    rx.borrow_and_update();
    rig.view().await;
    assert!(!rx.has_changed().unwrap());
    assert_eq!(rig.writes(), 0);
}
