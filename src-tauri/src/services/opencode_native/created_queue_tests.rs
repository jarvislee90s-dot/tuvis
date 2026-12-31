//! 合成服务、原窗口与已交付的托管首句。先忙时排队，再让原服务只改变创建关联。
use super::*;
use crate::database::dao::opencode_creates::{CreateRecord, CreateWindow};
use crate::services::opencode_native::types::{ActionState, NativeActor, ObservedRevisions};

async fn queued(manual: bool, change: Option<&str>) {
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_primary(false, false, CREATED_SID).await;
    let project = rig.root.join("project");
    let card = make_session(CREATED_SID, &project, rig.a.pid);
    let user = json!({"id":"msg_busy","type":"user","text":"busy","time":{"created":100}});
    rig.queue_turn(100, user.clone(), None);
    let service = rig.hub.discover_create_service(&project).unwrap();
    let mut record = CreateRecord::new(
        DEV_ID,
        crate::remote::random_hex_16(),
        crate::inject::create_path::validate_existing(project.to_str().unwrap()).unwrap(),
        &service,
        Some("synthetic first".into()),
    );
    record.correlation_key = Some(CREATED_SID.strip_prefix("ses_tuvis_").unwrap().into());
    record.session_id = record.expected_session_id();
    record.window_attempted = true;
    record.window = CreateWindow::Opened;
    record.confirmed_window =
        opencode_observation::fresh_opened_window_for_pid(CREATED_SID, rig.a.pid);
    let _receipt = crate::inject::restore_pending::seed_queue_delivery(
        &rig.hub,
        &service,
        DEV_ID,
        &mut record,
        Arc::new(true.into()),
        Arc::new(|_| {}),
    );
    let cap = rig
        .hub
        .created_first_view(
            &card,
            &rig.id,
            DEV_ID,
            &service,
            process_creation(service.runtime.pid).unwrap(),
        )
        .await
        .unwrap();
    let hold = Arc::new(WorkerCallbackHold::new());
    arm_worker_callback_hold_for_tests(hold.clone());
    let actor = NativeActor {
        device_id: DEV_ID.into(),
        device_name: "scope".into(),
        signature_enabled: false,
    };
    let observed = ObservedRevisions {
        capability_revision: cap.capability_revision,
        ..Default::default()
    };
    let command = record.first_command(cap.binding_token).unwrap();
    let id = command.action_id.clone();
    let posted = Box::pin(rig.hub.execute_windows_native_action_with_revisions(
        &actor,
        command,
        Some(&observed),
    ))
    .await
    .unwrap();
    assert_eq!(posted.state, ActionState::Queued);
    tokio::time::timeout(Duration::from_secs(8), hold.reached.notified())
        .await
        .unwrap();
    assert_eq!(rig.writes(), 0);
    rig.queue_turn(100, user, Some("succeeded"));
    let view = rig.view().await;
    let (status, q) = get_json_with_binding(
        &rig.app,
        &format!(
            "/m/api/v1/opencode/outbox?session_id={CREATED_SID}&windowIdentity={}",
            rig.id
        ),
        view["bindingToken"].as_str().unwrap(),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(q["items"][0]["text"], "synthetic first");
    let store_fault = matches!(change, Some("store-busy" | "store-error"));
    if store_fault {
        use crate::database::dao::{opencode_actions as actions, opencode_outbox as queue};
        let frozen = || {
            rig.hub.store().with(|conn| {
                (
                    actions::get_action_conn(conn, &id).unwrap().unwrap(),
                    queue::frozen_json(conn, &id).unwrap().unwrap(),
                    actions::windows_send_binding_conn(conn, &id)
                        .unwrap()
                        .unwrap(),
                )
            })
        };
        let (mut row, payload, binding) = frozen();
        let pin = || rig.hub.queued_creation_pin(&row, false);
        let original = pin().unwrap().unwrap();
        if change == Some("store-busy") {
            let blocked = rig.hub.store().with(|_| pin());
            assert_eq!(blocked.err().unwrap().code, codes::OC_READ_BUSY);
        } else {
            let scope = rig.hub.store().with(|conn| {
                conn.execute_batch(
                    "ALTER TABLE opencode_native_creates RENAME TO unavailable_creates",
                )
                .unwrap();
                queue::windows_action_scope(conn, &id).unwrap().unwrap().0
            });
            let epoch = rig.hub.outbox_runtime().epoch.load(Ordering::SeqCst);
            let result = Box::pin(rig.hub.flush_outbox_scoped(&card, epoch, Some(&scope))).await;
            assert_eq!(result.err().unwrap().code, codes::OC_READ_BUSY);
            rig.hub.store().with(|conn| {
                conn.execute_batch(
                    "ALTER TABLE unavailable_creates RENAME TO opencode_native_creates",
                )
                .unwrap();
            });
            row.reason_code = Some(codes::OC_READ_BUSY.into());
        }
        assert_eq!(rig.writes(), 0);
        assert!(frozen() == (row.clone(), payload, binding));
        assert!(Arc::ptr_eq(
            &original,
            &rig.hub.queued_creation_pin(&row, false).unwrap().unwrap()
        ));
        let mut foreign = row.clone();
        foreign.session_id.push_str("_other");
        assert_eq!(
            rig.hub
                .queued_creation_pin(&foreign, false)
                .err()
                .unwrap()
                .code,
            codes::OC_GENERATION_MISMATCH
        );
        row.action_id.push_str("_unknown");
        assert_eq!(
            rig.hub.queued_creation_pin(&row, false).err().unwrap().code,
            codes::OC_GENERATION_MISMATCH
        );
        assert!(matches!(rig.hub.queued_creation_pin(&row, true), Ok(None)));
        row.action_id = "act_ordinary".into();
        assert!(matches!(rig.hub.queued_creation_pin(&row, false), Ok(None)));
    }
    // 故障解除后只对原冻结行执行下方既有的同代派发校验。
    let change = if store_fault { None } else { change };
    if change == Some("joint") {
        let snapshot = rig
            .hub
            .windows_send_snapshot(CREATED_SID, view["bindingToken"].as_str().unwrap())
            .await
            .unwrap();
        let proof =
            crate::inject::restore_pending::first_sentence_proof(&rig.hub, DEV_ID, &id, &service)
                .unwrap();
        assert!(proof.check_creation(&snapshot.creation));
        let before = rig.hub.delivery_membership(CREATED_SID);
        let conflict = json!({"data":{"id":CREATED_SID,"projectID":"different","location":{"directory":project},"metadata":{"tuvisCreateRequest":"different"}}});
        assert!(rig
            .hub
            .verify_action_session_scope(&snapshot, &conflict)
            .is_err());
        assert!(!proof.check_creation(&snapshot.creation));
        assert!(
            before != rig.hub.delivery_membership(CREATED_SID),
            "original window scope must also be retired"
        );
        let scope = rig
            .hub
            .store()
            .with(|conn| crate::database::dao::opencode_outbox::windows_action_scope(conn, &id))
            .unwrap()
            .unwrap()
            .0;
        let epoch = rig.hub.outbox_runtime().epoch.load(Ordering::SeqCst);
        let _ = Box::pin(rig.hub.flush_outbox_scoped(&card, epoch, Some(&scope))).await;
        assert_eq!(rig.writes(), 0);
        hold.release.notify_one();
        return;
    }
    let late = if change == Some("late") {
        let gate = rig.hub.arm_dispatch_final_pending_hold_for_tests();
        let root = rig.root.clone();
        Some(tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(8), gate.started.notified())
                .await
                .unwrap();
            fs::write(root.join("change-link-once"), "").unwrap();
            gate.release.notify_one();
        }))
    } else {
        match change {
            Some("unavailable") => fs::write(rig.root.join("no-read-once"), "").unwrap(),
            Some("first-changed") => fs::write(rig.root.join("change-link-once"), "").unwrap(),
            Some("first-missing") => fs::write(rig.root.join("remove-link-once"), "").unwrap(),
            Some(value) => fs::write(rig.root.join("created-session"), value).unwrap(),
            None => {}
        }
        None
    };
    if manual {
        let body = json!({"actionId":"act_manual_first","sessionId":CREATED_SID,"bindingToken":view["bindingToken"],"operation":{"kind":"prioritize_outbox","targetActionId":id,"expectedState":"idle"}});
        let (_, result) = post_action(
            &rig.app,
            Some(&rig.id),
            body,
            view["capabilityRevision"].as_str(),
            view["objectRevision"].as_str(),
            q["items"][0]["rowRevision"].as_str(),
        )
        .await;
        if change.is_none() {
            assert!(
                matches!(result["state"].as_str(), Some("settled" | "confirmed")),
                "{result}"
            );
        }
    } else {
        let scope = rig
            .hub
            .store()
            .with(|conn| crate::database::dao::opencode_outbox::windows_action_scope(conn, &id))
            .unwrap()
            .unwrap()
            .0;
        let epoch = rig.hub.outbox_runtime().epoch.load(Ordering::SeqCst);
        let _ = Box::pin(rig.hub.flush_outbox_scoped(&card, epoch, Some(&scope))).await;
    }
    if let Some(task) = late {
        task.await.unwrap();
        assert!(rig.root.join("changed-link").exists());
    }
    if matches!(change, Some("first-changed" | "first-missing")) {
        assert!(rig.root.join("changed-link").exists());
        assert_eq!(
            fs::read_to_string(rig.root.join("created-session")).unwrap(),
            record.correlation_key.as_deref().unwrap()
        );
    }
    // 暂态读错由测试显式复核。先放开后台会与复核争用同一动作许可，
    // 必须在放行前确认本次复核恰好写入原消息。
    if !store_fault && change != Some("unavailable") {
        hold.release.notify_one();
    }
    assert_eq!(
        rig.writes(),
        usize::from(change.is_none()),
        "upstream writes after queue"
    );
    if change.is_none() {
        assert_eq!(rig.queue_sent()["id"], format!("msg_{id}"));
        if store_fault {
            hold.release.notify_one();
        }
    } else {
        use crate::database::dao::{opencode_actions as actions, opencode_outbox as queue};
        // 已读到明确冲突，恢复原值也不允许原行继续派发；用户仍可取回原文。
        fs::write(
            rig.root.join("created-session"),
            record.correlation_key.as_deref().unwrap(),
        )
        .unwrap();
        let scope = rig.hub.store().with(|conn| {
            let original = actions::get_action_conn(conn, &id).unwrap().unwrap();
            assert_eq!(original.state, ActionState::Queued);
            assert!(queue::frozen_json(conn, &id).unwrap().is_some());
            if manual {
                if let Some(control) = actions::get_action_conn(conn, "act_manual_first").unwrap() {
                    assert!(control.state == ActionState::NotSent && control.reason_code.is_some());
                }
            }
            queue::windows_action_scope(conn, &id).unwrap().unwrap().0
        });
        let epoch = rig.hub.outbox_runtime().epoch.load(Ordering::SeqCst);
        let _ = Box::pin(rig.hub.flush_outbox_scoped(&card, epoch, Some(&scope))).await;
        if change == Some("unavailable") {
            assert!(rig.root.join("unavailable-first").exists());
            assert_eq!(rig.writes(), 1);
            assert_eq!(rig.queue_sent()["id"], format!("msg_{id}"));
            hold.release.notify_one();
            return;
        }
        assert_eq!(
            rig.writes(),
            0,
            "recovered metadata must not revive the original"
        );
        let current = rig.view().await;
        let (code, queue) = get_json_with_binding(
            &rig.app,
            &format!(
                "/m/api/v1/opencode/outbox?session_id={CREATED_SID}&windowIdentity={}",
                rig.id
            ),
            current["bindingToken"].as_str().unwrap(),
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(queue["items"][0]["text"], "synthetic first");
    }
}
macro_rules! case {
    ($name:ident,$manual:literal,$value:expr) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            Box::pin(queued($manual, $value)).await
        }
    };
}
case!(r3_d1f1_auto_changed, false, Some("other"));
case!(r3_d1f1_manual_changed, true, Some("other"));
case!(r3_d1f1_auto_deleted, false, Some("missing"));
case!(r3_d1f1_manual_deleted, true, Some("missing"));
case!(r3_d1f1_auto_original, false, None);
case!(r3_d1f1_manual_original, true, None);

async fn recovery(window: CreateWindow, conflict: bool) {
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_primary(false, false, CREATED_SID).await;
    let project = rig.root.join("project");
    let service = rig.hub.discover_create_service(&project).unwrap();
    let mut record = CreateRecord::new(
        DEV_ID,
        crate::remote::random_hex_16(),
        crate::inject::create_path::validate_existing(project.to_str().unwrap()).unwrap(),
        &service,
        None,
    );
    record.correlation_key = Some(CREATED_SID.strip_prefix("ses_tuvis_").unwrap().into());
    record.session_id = record.expected_session_id();
    record.window_attempted = true;
    record.window = window;
    let cold = window == CreateWindow::Opening;
    let _receipt = if cold {
        record.creation_verified = true;
        rig.hub.store().with(|conn| {
            assert!(crate::database::dao::opencode_creates::reserve(conn, DEV_ID, &record).unwrap())
        });
        None
    } else {
        record.confirmed_window =
            opencode_observation::fresh_opened_window_for_pid(CREATED_SID, rig.a.pid);
        Some(crate::inject::restore_pending::seed_queue_delivery(
            &rig.hub,
            &service,
            DEV_ID,
            &mut record,
            Arc::new(true.into()),
            Arc::new(|_| {}),
        ))
    };
    if conflict {
        fs::write(rig.root.join("change-project-once"), "").unwrap();
    }
    for attempt in 0..2 {
        let request = Request::builder()
            .method("POST")
            .uri("/m/api/v1/opencode/create-native/recover")
            .header("cookie", COOKIE)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"requestId":record.request_id,"verifyOnly":false}).to_string(),
            ))
            .unwrap();
        let response = rig.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let value: Value = serde_json::from_str(&body_str(response).await).unwrap();
        assert!(
            rig.root.join("changed-project").exists() == conflict,
            "unexpected project read status {status}"
        );
        assert!(
            value["window"]
                == if conflict || cold {
                    "pending"
                } else {
                    "opened"
                },
            "unexpected recovery state at {status}; attempt={attempt} window={:?} reason={:?}",
            value["window"],
            value["reasonCode"]
        );
        if cold || conflict {
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(value["reasonCode"], codes::OC_RUNTIME_UNVERIFIED);
            let persisted = rig.hub.store().with(|conn| {
                crate::database::dao::opencode_creates::get(conn, DEV_ID, &record.request_id)
                    .unwrap()
                    .unwrap()
            });
            assert!(persisted.window_attempted);
            assert!(persisted.window == CreateWindow::Pending);
            assert_eq!(
                persisted.reason_code.as_deref(),
                Some(codes::OC_RUNTIME_UNVERIFIED)
            );
        } else {
            assert_eq!(status, StatusCode::OK);
        }
        assert_eq!(rig.writes(), 0);
        assert!(!rig.root.join("unexpected-launch").exists());
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_created_scope_fixture_preserves_real_sealed_client_and_hub_isolation() {
    use crate::services::opencode_native::{
        discovery::verify_service_info, lifecycle, macos_process::process_creation,
    };
    let _guard = opencode_observation::window_scope_test_lock();
    let mut rig = Rig::setup_primary(false, false, CREATED_SID).await;
    let service = rig
        .hub
        .discover_create_service(&rig.root.join("project"))
        .unwrap();
    let pinned = lifecycle::client_for_hub(&rig.hub, &service).unwrap();
    let peer = pinned
        .verified_peer()
        .expect("synthetic created scope uses a real sealed receiver");
    assert_eq!(peer.pid, rig._svc.0.id());
    assert_eq!(Some(peer.creation), process_creation(peer.pid));
    assert_eq!(peer.address, endpoint_socket_addr(&service.endpoint));
    // 两次真实读数都必须经实际接收者校验，而不是仅构造一个含 PID 的对象。
    for _ in 0..2 {
        let info = pinned.read_json("/api/info", &[]).await.unwrap();
        verify_service_info(&info, &service).unwrap();
    }

    // 相同服务描述交给未装配接缝的另一个 Hub，不能继承该夹具的授权。
    let other = NativeHub::with_sources(
        DeviceStore::memory(),
        DiscoveryInput {
            state_file: rig.root.join("service.json"),
            home: rig.root.clone(),
        },
        Arc::new(process_start_ms_sysinfo),
        Some(Arc::new(|_| false)),
        None,
    );
    let ordinary = lifecycle::client_for_hub(&other, &service).unwrap();
    let unmodified = lifecycle::client(&service).unwrap();
    assert_eq!(ordinary.verified_peer(), unmodified.verified_peer());
    #[cfg(not(target_arch = "aarch64"))]
    assert!(ordinary.verified_peer().is_none());

    let rejected = |changed: &crate::services::opencode_native::types::ServiceDescriptor| {
        assert_eq!(
            lifecycle::client_for_hub(&rig.hub, changed)
                .err()
                .unwrap()
                .code,
            codes::OC_RUNTIME_UNVERIFIED
        );
    };
    let mut wrong = service.clone();
    wrong.runtime.pid = rig.b.pid;
    rejected(&wrong);
    wrong = service.clone();
    wrong.runtime.started_at_ms += 1000;
    rejected(&wrong);
    wrong = service.clone();
    wrong.runtime.service_id.push_str("-changed");
    rejected(&wrong);
    wrong = service.clone();
    wrong.endpoint.set_path("/other");
    rejected(&wrong);
    wrong = service.clone();
    let alternate = fs::read_to_string(rig.root.join("alternate-port"))
        .unwrap()
        .parse::<u16>()
        .unwrap();
    wrong.endpoint.set_port(Some(alternate)).unwrap();
    rejected(&wrong);
    wrong = service.clone();
    wrong.password.push_str("-changed");
    rejected(&wrong);
    wrong = service.clone();
    wrong.version.push_str("-changed");
    rejected(&wrong);
    wrong = service.clone();
    wrong.explicit = true;
    rejected(&wrong);
    assert_eq!(rig.writes(), 0);

    // 冻结同一描述也不能证明已经退出的内核进程仍存活。
    rig._svc.0.kill().unwrap();
    rig._svc.0.wait().unwrap();
    assert_eq!(
        lifecycle::client_for_hub(&rig.hub, &service)
            .err()
            .unwrap()
            .code,
        codes::OC_RUNTIME_UNVERIFIED
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_d1f1_recovery_opened() {
    Box::pin(recovery(CreateWindow::Opened, true)).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_d1f1_recovery_pending() {
    Box::pin(recovery(CreateWindow::Pending, true)).await;
}

case!(r3_d1f1_auto_late, false, Some("late"));
case!(r3_d1f1_manual_late, true, Some("late"));

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_d1f1_recovery_original() {
    Box::pin(recovery(CreateWindow::Opened, false)).await;
}

case!(r3_d1f1_joint_conflict, false, Some("joint"));

case!(r3_queued_creation_pin_busy, false, Some("store-busy"));
case!(r3_queued_creation_pin_sql_error, false, Some("store-error"));
case!(r3_d1f2_first_changed, false, Some("first-changed"));
case!(r3_d1f2_first_missing, false, Some("first-missing"));

async fn opening(after_insert: bool, concurrent: bool) {
    use crate::database::dao::opencode_creates;
    use crate::inject::restore_pending::opening_tests::{Cleanup, OpeningProbe};
    use std::sync::atomic::AtomicUsize;
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_primary(false, false, CREATED_SID).await;
    let project = rig.root.join("project");
    let service = rig.hub.discover_create_service(&project).unwrap();
    let mut record = CreateRecord::new(
        DEV_ID,
        crate::remote::random_hex_16(),
        crate::inject::create_path::validate_existing(project.to_str().unwrap()).unwrap(),
        &service,
        Some("synthetic first".into()),
    );
    record.correlation_key = Some(CREATED_SID.strip_prefix("ses_tuvis_").unwrap().into());
    record.session_id = record.expected_session_id();
    record.window = CreateWindow::Created;
    let window = opencode_observation::fresh_opened_window_for_pid(CREATED_SID, rig.a.pid).unwrap();
    let witness = crate::services::opencode_native::lifecycle::delivery::queue_delivery_fixture(
        &rig.hub,
        &service,
        &mut record,
        window,
        Arc::new(|_| {}),
    );
    rig.hub
        .store()
        .with(|c| assert!(opencode_creates::reserve(c, DEV_ID, &record).unwrap()));
    let id = record.request_id.clone();
    let action = record.first_action_id.clone();
    let attempt = format!("create:{id}");
    let _cleanup = Cleanup(attempt.clone());
    let reached = Arc::new(tokio::sync::Notify::new());
    let (go, release) = std::sync::mpsc::channel();
    let probe = Box::new(OpeningProbe {
        witness,
        after_insert,
        reached: reached.clone(),
        release,
        attempt,
    });
    let mut state = crate::remote::server::test_remote_state_with_native_hub(rig.hub.clone());
    state.store = rig.hub.store().clone();
    let launches = Arc::new(AtomicUsize::new(0));
    let counter = launches.clone();
    state.resume_spawner = Arc::new(move |spec| {
        assert!(
            matches!(spec,crate::inject::resume::SpawnSpec::MacosApplescript{script,..} if script=="controlled-queue-fixture")
        );
        assert_eq!(counter.fetch_add(1, Ordering::SeqCst), 0);
        Ok(())
    });
    fs::write(rig.root.join("idle"), "").unwrap();
    let owner = tokio::spawn(Box::pin(
        crate::remote::opencode_native::resume_created_for_opening_test(
            Arc::new(state),
            DEV_ID.into(),
            record,
            service,
            probe,
        ),
    ));
    tokio::time::timeout(Duration::from_secs(8), reached.notified())
        .await
        .unwrap();
    let get = || {
        rig.hub
            .store()
            .with(|c| opencode_creates::get(c, DEV_ID, &id).unwrap().unwrap())
    };
    let before = get();
    assert!(before.window == CreateWindow::Opening && before.window_attempted);
    assert_eq!(launches.load(Ordering::SeqCst), usize::from(after_insert));
    let response = if concurrent {
        let request = Request::builder()
            .method("POST")
            .uri("/m/api/v1/opencode/create-native/recover")
            .header("cookie", COOKIE)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"requestId":id,"verifyOnly":false}).to_string(),
            ))
            .unwrap();
        let res = rig.app.clone().oneshot(request).await.unwrap();
        let status = res.status();
        let data: Value = serde_json::from_str(&body_str(res).await).unwrap();
        Some((status, data))
    } else {
        None
    };
    let unchanged = serde_json::to_value(get()).unwrap() == serde_json::to_value(&before).unwrap();
    go.send(()).unwrap();
    let result = owner.await.unwrap();
    let original: Value = serde_json::from_str(&body_str(result).await).unwrap();
    assert_eq!(launches.load(Ordering::SeqCst), 1);
    assert!(!rig.root.join("unexpected-launch").exists());
    assert!(
        unchanged,
        "recovery overwrote Opening; owner confirmed={} writes={}",
        original["window"] == "opened",
        rig.writes()
    );
    if let Some((status, data)) = response {
        assert!(status == 200 && data["window"] == "opening" && data["requestId"] == id);
    }
    assert!(
        original["window"] == "opened" && original["firstSentenceStatus"] == "confirmed",
        "owner result {:?} {:?} {:?}",
        original["window"],
        original["firstSentenceStatus"],
        original["reasonCode"]
    );
    assert_eq!(rig.writes(), 1);
    assert_eq!(rig.queue_sent()["id"], format!("msg_{action}"));
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_d1f2_opening_before_receipt() {
    Box::pin(opening(false, true)).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_d1f2_opening_after_receipt() {
    Box::pin(opening(true, true)).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_d1f2_opening_original() {
    Box::pin(opening(false, false)).await;
}

case!(r3_d1f2_first_unavailable, false, Some("unavailable"));

#[tokio::test]
async fn r3_d1f2_opening_lifetime_and_scope() {
    use crate::services::opencode_native::projection::OpeningGuard;
    let one = rusqlite::Connection::open_in_memory().unwrap();
    let two = rusqlite::Connection::open_in_memory().unwrap();
    let owner = Arc::new(OpeningGuard::acquire(&one, "original").unwrap());
    assert!(OpeningGuard::acquire(&one, "original").is_none());
    assert!(OpeningGuard::active(&one, "original"));
    assert!(!OpeningGuard::active(&two, "original"));
    assert!(!OpeningGuard::active(&one, "other"));
    let worker = owner.clone();
    let task = tokio::spawn(async move {
        let _owner = owner;
        std::future::pending::<()>().await;
    });
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(OpeningGuard::active(&one, "original"));
    drop(worker);
    assert!(!OpeningGuard::active(&one, "original"));
    let failure: Result<(), ()> = {
        let _owner = OpeningGuard::acquire(&one, "original").unwrap();
        Err(())
    };
    assert!(failure.is_err() && !OpeningGuard::active(&one, "original"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_d1f2_opening_cold_missing_receipt() {
    Box::pin(recovery(CreateWindow::Opening, false)).await;
}
