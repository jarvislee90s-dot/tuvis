use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_f1_usage() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    for kind in ["post-output", "cost", "output"] {
        fs::remove_file(rig.root.join("fault-fired")).ok();
        fs::write(rig.root.join("first-mode"), kind).unwrap();
        let v = rig.view().await;
        assert!(v["initialModeOnly"].is_null(), "{kind}");
        assert_ne!(v["runtimeState"], "idle");
    }
}

async fn seal(kind: &str, mode: bool) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    let v = rig.view().await;
    assert_eq!(v["initialModeOnly"], true);
    fs::write(rig.root.join("hold"), "").unwrap();
    let task = if mode {
        let app = rig.app.clone();
        let id = rig.id.clone();
        tokio::spawn(async move {
            post_action(&app,Some(&id),json!({"actionId":"act_initial_build","sessionId":SID,"bindingToken":v["bindingToken"],"operation":{"kind":"set_agent","agent":"build"}}),v["capabilityRevision"].as_str(),None,None).await
        })
    } else {
        rig.send(&v, "act_initial_busy")
    };
    until(|| rig.root.join("entered").exists() || task.is_finished()).await;
    assert!(!task.is_finished(), "未到密封点");
    fs::write(rig.root.join("first-mode"), kind).unwrap();
    fs::remove_file(rig.root.join("hold")).unwrap();
    let (status, r) = task.await.unwrap();
    if kind == "valid" {
        assert_eq!(status, 200, "{r}");
        assert_eq!(r["reasonCode"], "agent_configured", "{r}");
        assert!(rig.root.join("switched-build").exists());
        assert_eq!(rig.writes(), 1);
    } else {
        assert_eq!(rig.writes(), 0, "{r}");
        if !mode {
            assert_eq!(r["state"], "queued", "{r}");
            let saved:bool=rig.hub.store().with(|c|c.query_row("SELECT previous_turn_id='busy:150' AND turn_terminal_evidence='active' AND dispatch_seq_v1 IS NULL FROM opencode_outbox WHERE action_id='act_initial_busy'",[],|r|r.get(0)).unwrap());
            assert!(saved);
        }
    }
}
macro_rules! sealed {
    ($name:ident,$kind:literal,$mode:literal) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            seal($kind, $mode).await;
        }
    };
}
sealed!(r3_initial_f1_busy, "during-read", false);
sealed!(r3_initial_f1_busy_new_page, "during-page", false);
sealed!(r3_initial_f1_target_ok, "valid", true);
sealed!(r3_initial_f1_target_hidden, "hidden", true);
sealed!(r3_initial_f1_target_deleted, "deleted", true);
sealed!(r3_initial_f1_target_subagent, "subagent", true);

async fn post_conflict(kind: &str, operation: &str) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    fs::write(rig.root.join("idle-watch"), "").unwrap();
    let v = rig.view().await;
    let token = v["bindingToken"].as_str().unwrap();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    let (mut rx, pin) = rig.hub.windows_readonly_watch(&session, token).unwrap();
    until(|| rig.root.join("watch-read").exists()).await;
    let stable = rig.view().await;
    rx.borrow_and_update();
    fs::write(rig.root.join("first-mode"), kind).unwrap();
    match operation {
        "get" => {
            let (status, _) = rig.pinned(token).await;
            assert!(!status.is_success());
        }
        "action" => {
            let (status, r) = rig.send(&stable, "act_conflict_mode").await.unwrap();
            assert_eq!(status, 409, "{r}");
            assert_eq!(r["reasonCode"], "OC_ROUTE_WINDOW_MISMATCH");
        }
        "watch" => {
            fs::remove_file(rig.root.join("watch-read")).unwrap();
            fs::write(rig.root.join("event-once"), "").unwrap();
            until(|| rig.root.join("watch-read").exists()).await;
            let changed = tokio::time::timeout(Duration::from_secs(3), rx.changed()).await;
            if kind == "same" {
                assert!(changed.is_err(), "无关事件不应改变初始配置修订 {changed:?}");
                assert_eq!(rig.view().await["revision"], stable["revision"]);
                return;
            }
            assert!(matches!(changed, Ok(Err(_))), "{changed:?}");
        }
        _ => unreachable!(),
    }
    assert!(rig.root.join("fault-fired").exists());
    // 写路径只撤旧成员的写修订。唯有持原快照的 GET 和订阅可以关闭读槽。
    if operation != "action" {
        assert!(!rig.hub.windows_subscription_current(&pin));
    }
    let fresh = rig.view().await;
    assert_ne!(fresh["capabilityRevision"], stable["capabilityRevision"]);
    let (status, rejected) = rig.send(&stable, "act_mode_after_restore").await.unwrap();
    assert_eq!(status, 409, "{rejected}");
    assert_eq!(rejected["reasonCode"], "OC_BINDING_STALE");
    assert_eq!(rig.writes(), 0);
}
macro_rules! conflict {
    ($name:ident,$kind:literal,$op:literal) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            post_conflict($kind, $op).await;
        }
    };
}
conflict!(r3_initial_f1_project_get, "post-project", "get");
conflict!(r3_initial_f1_directory_action, "post-directory", "action");
conflict!(r3_initial_f1_project_watch, "post-project", "watch");
conflict!(r3_initial_f1_stable, "same", "watch");

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_f1_transient_read() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    let v = rig.view().await;
    fs::write(rig.root.join("first-mode"), "post-fail").unwrap();
    let weak = rig.view().await;
    assert!(weak["initialModeOnly"].is_null());
    assert_eq!(weak["runtimeState"], "unknown");
    let current = rig.view().await;
    assert_eq!(current["capabilityRevision"], v["capabilityRevision"]);
    assert_eq!(rig.writes(), 0);
}
