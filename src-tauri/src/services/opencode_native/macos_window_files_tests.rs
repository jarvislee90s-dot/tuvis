//! 只在受控合成服务的正式消息投影和临时项目上走真实 Router。
use super::*;
use crate::remote::candidate_read_scope::{CandidatePolicy, CandidateReadScope};
use tokio::sync::Notify;

fn uri(endpoint: &str, query: &str) -> String {
    format!("/m/api/v1/{endpoint}?expected_host_id={HOST_ID}&agent_type=opencode&session_id={SID}&path=note.txt{query}")
}

fn seed(rig: &Rig) {
    fs::write(rig.root.join("project/note.txt"), "private-preview").unwrap();
    fs::write(rig.root.join("mode-page"),json!({"data":[{"id":"msg_files","type":"assistant","time":{"created":20},"sessionID":SID,
        "content":[{"type":"text","text":"before"},{"type":"tool","name":"read","state":{"status":"completed","input":{"filePath":"note.txt"}}}]}],
        "cursor":{"previous":null,"next":null}}).to_string()).unwrap();
}

async fn request(app: &axum::Router, url: &str, tokens: &[&str]) -> (StatusCode, Value) {
    let mut request = Request::builder().uri(url).header("cookie", COOKIE);
    for token in tokens {
        request = request.header("x-opencode-expected-binding", *token);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    if status.is_success() {
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    let body = body_str(response).await;
    if !status.is_success() {
        for secret in ["note.txt", "private-preview", SID] {
            assert!(!body.contains(secret));
        }
    }
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

async fn paused(
    rig: &Rig,
    endpoint: &str,
) -> (
    Arc<(Notify, Notify)>,
    tokio::task::JoinHandle<(StatusCode, Value)>,
) {
    let pair = Arc::new((Notify::new(), Notify::new()));
    let url = uri(endpoint, &format!("&windowIdentity={}", rig.id));
    let app = rig.app.clone();
    let task = tokio::spawn(
        crate::remote::api::FILE_DELIVERY_BARRIER
            .scope(pair.clone(), async move { request(&app, &url, &[]).await }),
    );
    tokio::time::timeout(Duration::from_secs(8), pair.0.notified())
        .await
        .unwrap();
    (pair, task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_original_location_and_shared_binding() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    seed(&rig);
    let (view, other, second) = rig.shared_views().await;
    let token = view["bindingToken"].as_str().unwrap();
    let query = format!("&windowIdentity={}", rig.id);
    let (status, body) = request(&rig.app, &uri("session-files", &query), &[token]).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["truncated"], false);
    assert_eq!(body["files"].as_array().unwrap().len(), 1);
    assert_eq!(body["files"][0]["path"], "note.txt");
    assert_eq!(
        body["files"][0]["fileKey"],
        crate::file_identity::file_identity_key(
            "note.txt",
            rig.root.join("project").to_str(),
            false
        )
    );
    let (status, short) = request(
        &rig.app,
        &uri("session-files", &format!("{query}&limit=1")),
        &[],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(short["truncated"], true);
    let (status, body) = request(&rig.app, &uri("file", &query), &[token]).await;
    assert_eq!(status, 200);
    assert_eq!(body["content"], "private-preview");
    for endpoint in ["session-files", "file"] {
        assert_eq!(
            request(
                &rig.app,
                &uri(endpoint, &query),
                &[second["bindingToken"].as_str().unwrap()]
            )
            .await
            .0,
            409
        );
        assert_eq!(
            request(
                &rig.app,
                &uri(endpoint, &format!("&windowIdentity={other}")),
                &[token]
            )
            .await
            .0,
            409
        );
    }
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_revoke_after_extract() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    seed(&rig);
    let (list, list_task) = paused(&rig, "session-files").await;
    let (file, file_task) = paused(&rig, "file").await;
    rig.hub.store().with(|conn| {
        assert_eq!(
            crate::remote::pairing::revoke_device(conn, DEV_ID).unwrap(),
            1
        )
    });
    list.1.notify_one();
    file.1.notify_one();
    assert_eq!(file_task.await.unwrap().0, 403);
    assert_eq!(list_task.await.unwrap().0, 403);
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_exit_after_read() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    seed(&rig);
    rig.overlap().await;
    let (list, list_task) = paused(&rig, "session-files").await;
    let (file, file_task) = paused(&rig, "file").await;
    rig.a.close();
    list.1.notify_one();
    file.1.notify_one();
    assert_eq!(file_task.await.unwrap().0, 409);
    assert_eq!(list_task.await.unwrap().0, 409);
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_candidate_policy() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    seed(&rig);
    let query = format!("&windowIdentity={}", rig.id);
    for policy in [
        CandidatePolicy::Active(
            CandidateReadScope::new(rig.root.clone(), vec![SID.into()]).unwrap(),
        ),
        CandidatePolicy::Invalid("invalid".into()),
    ] {
        let mut state = crate::remote::server::test_remote_state_with_native_hub(rig.hub.clone());
        state.store = rig.hub.store().clone();
        state.host_source = Box::new(|| json!({"host":{"hostId":HOST_ID}}));
        let app = crate::remote::server::router_with_candidate_scope(
            Arc::new(state),
            Arc::new(|| Ok(vec![])),
            Arc::new(move || policy.clone()),
            Arc::new(|| None),
        );
        for endpoint in ["file", "session-files"] {
            assert_eq!(request(&app, &uri(endpoint, &query), &[]).await.0, 403);
        }
    }
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_declarations_are_unambiguous() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    seed(&rig);
    let view = rig.view().await;
    let token = view["bindingToken"].as_str().unwrap();
    let query = format!("&windowIdentity={}", rig.id);
    for endpoint in ["session-files", "file"] {
        assert_eq!(
            request(&rig.app, &uri(endpoint, ""), &[]).await.0,
            if endpoint == "file" { 404 } else { 200 }
        );
        for suffix in ["", "&windowIdentity=", "&windowIdentity=%20"] {
            assert_eq!(
                request(&rig.app, &uri(endpoint, suffix), &[token]).await.0,
                400
            );
        }
        assert_eq!(
            request(
                &rig.app,
                &uri(endpoint, &format!("&windowIdentity=bad{query}")),
                &[]
            )
            .await
            .0,
            400
        );
        assert_eq!(
            request(&rig.app, &uri(endpoint, &query), &[token, "other"])
                .await
                .0,
            400
        );
        assert_eq!(
            request(&rig.app, &uri(endpoint, &query), &[" "]).await.0,
            400
        );
        assert_eq!(
            request(&rig.app, &uri(endpoint, "&windowIdentity=bad"), &[])
                .await
                .0,
            409
        );
    }
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_device_and_projection_busy_then_recover() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    seed(&rig);
    for projection in [false, true] {
        for endpoint in ["session-files", "file"] {
            let (pair, task) = paused(&rig, endpoint).await;
            let (release, done) = std::sync::mpsc::channel();
            let hub = rig.hub.clone();
            let holder = tokio::task::spawn_blocking(move || {
                let hold = || {
                    pair.1.notify_one();
                    let _ = done.recv_timeout(Duration::from_secs(5));
                };
                if projection {
                    let _guard = hub.inner_state_lock_for_settlement();
                    hold();
                } else {
                    hub.store().with(|_| hold());
                }
            });
            let (status, body) = task.await.unwrap();
            release.send(()).unwrap();
            holder.await.unwrap();
            assert_eq!(status, 503);
            assert_eq!(body["reasonCode"], codes::OC_READ_BUSY);
            let query = format!("&windowIdentity={}", rig.id);
            assert_eq!(request(&rig.app, &uri(endpoint, &query), &[]).await.0, 200);
        }
    }
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_changed_binding_after_read() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    seed(&rig);
    let old = rig.view().await;
    let (list, list_task) = paused(&rig, "session-files").await;
    let (file, file_task) = paused(&rig, "file").await;
    fs::write(rig.root.join("different-project"), "").unwrap();
    assert_ne!(old["bindingToken"], rig.view().await["bindingToken"]);
    list.1.notify_one();
    file.1.notify_one();
    assert_eq!(file_task.await.unwrap().0, 409);
    assert_eq!(list_task.await.unwrap().0, 409);
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_exact_directory_with_trailing_space() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_location(false, true).await;
    let directory = rig.root.join("real-project ");
    fs::create_dir(&directory).unwrap();
    fs::write(rig.root.join("real-project/note.txt"), "decoy").unwrap();
    fs::remove_file(rig.root.join("project")).unwrap();
    std::os::unix::fs::symlink(&directory, rig.root.join("project")).unwrap();
    seed(&rig);
    let query = format!("&windowIdentity={}", rig.id);
    let (status, body) = request(&rig.app, &uri("file", &query), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(body["content"], "private-preview");
    let (status, body) = request(&rig.app, &uri("session-files", &query), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["files"][0]["fileKey"],
        directory.join("note.txt").to_str().unwrap()
    );
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_read_only_and_query_failure() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    seed(&rig);
    fs::write(rig.root.join("fail-contract"), "").unwrap();
    let (status, view) = get_json(
        &rig.app,
        &format!(
            "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
            rig.id
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(view["operationDecisions"]["send"]["allowed"], false);
    assert_eq!(view["operationDecisions"]["read_messages"]["allowed"], true);
    for endpoint in ["session-files", "file"] {
        let query = format!("&windowIdentity={}", rig.id);
        assert_eq!(request(&rig.app, &uri(endpoint, &query), &[]).await.0, 200);
    }
    let (list, list_task) = paused(&rig, "session-files").await;
    let (file, file_task) = paused(&rig, "file").await;
    rig.hub.store().with(|conn| {
        conn.execute("ALTER TABLE remote_devices RENAME TO missing_devices", [])
            .unwrap();
    });
    list.1.notify_one();
    file.1.notify_one();
    for task in [list_task, file_task] {
        let (status, body) = task.await.unwrap();
        assert_eq!(status, 503);
        assert_eq!(body["reasonCode"], codes::OC_READ_BUSY);
    }
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_path_must_not_select_another_file() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    seed(&rig);
    fs::write(rig.root.join("project/note.txt "), "other").unwrap();
    let page = rig.root.join("mode-page");
    let mut data: Value = serde_json::from_slice(&fs::read(&page).unwrap()).unwrap();
    data["data"][0]["content"][1]["state"]["input"]["filePath"] = json!("note.txt ");
    fs::write(page, data.to_string()).unwrap();
    let query = format!("&windowIdentity={}", rig.id);
    let url = uri("file", &query);
    let (status, preview) = request(&rig.app, &url.replace("note.txt", "note.txt%20"), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(preview["content"], "other");
    let (status, missing) = request(&rig.app, &url.replace("note.txt", "%20note.txt"), &[]).await;
    assert_eq!(status, 403);
    assert_eq!(missing["error"], "not_found");
    assert_eq!(
        request(
            &rig.app,
            &url.replace("note.txt", "other.txt&path=note.txt"),
            &[]
        )
        .await
        .0,
        400
    );
    let (status, body) = request(&rig.app, &uri("session-files", &query), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(body["files"][0]["path"], "note.txt ");
    assert_eq!(
        body["files"][0]["fileKey"],
        rig.root.join("project/note.txt ").to_str().unwrap()
    );
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_files_reinstalled_source_does_not_inherit_delivery() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    seed(&rig);
    let old = rig.view().await;
    let (list, list_task) = paused(&rig, "session-files").await;
    let (file, file_task) = paused(&rig, "file").await;
    rig.hub
        .evict_scope_source_for_tests(old["bindingToken"].as_str().unwrap());
    assert_ne!(old["bindingToken"], rig.view().await["bindingToken"]);
    list.1.notify_one();
    file.1.notify_one();
    for task in [list_task, file_task] {
        let (status, body) = task.await.unwrap();
        assert_eq!(status, 409);
        assert_eq!(body["reasonCode"], codes::OC_GENERATION_MISMATCH);
    }
    assert_eq!(rig.writes(), 0);
}

mod fix1 {
    use super::*;
    use std::sync::atomic::AtomicBool;

    async fn alias_rig() -> Option<Rig> {
        if let Some(root) = std::env::var_os(ROOT_ENV) {
            service(root.into()).await;
            return None;
        }
        Some(Rig::setup_location(false, true).await)
    }

    fn alias_to(rig: &Rig, name: &str) -> PathBuf {
        let target = rig.root.join(name);
        fs::create_dir(&target).unwrap();
        fs::remove_file(rig.root.join("project")).unwrap();
        std::os::unix::fs::symlink(&target, rig.root.join("project")).unwrap();
        target
    }

    fn mixed(rig: &Rig, tool: &str) {
        let page = rig.root.join("mode-page");
        let mut data: Value = serde_json::from_slice(&fs::read(&page).unwrap()).unwrap();
        data["data"][0]["content"][0]["text"] = json!("[note](./note.txt)");
        data["data"][0]["content"][1]["state"]["input"]["filePath"] = json!(tool);
        fs::write(page, data.to_string()).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn mixed_sources_distinguish_file_spaces() {
        let _guard = opencode_observation::window_scope_test_lock();
        let Some(rig) = fix1_rig().await else { return };
        seed(&rig);
        fs::write(rig.root.join("project/note.txt "), "second-file").unwrap();
        mixed(&rig, "note.txt ");
        let query = format!("&windowIdentity={}", rig.id);
        let (status, body) = request(&rig.app, &uri("session-files", &query), &[]).await;
        assert_eq!(status, 200);
        let files = body["files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        for (name, path, expected) in [
            ("note.txt ", "note.txt%20", "second-file"),
            ("./note.txt", "./note.txt", "private-preview"),
        ] {
            let entry = files.iter().find(|entry| entry["path"] == name).unwrap();
            assert_eq!(
                entry["fileKey"],
                rig.root
                    .join("project")
                    .join(name.trim_start_matches("./"))
                    .to_str()
                    .unwrap()
            );
            let (status, preview) = request(
                &rig.app,
                &uri("file", &query).replace("note.txt", path),
                &[],
            )
            .await;
            assert_eq!(status, 200);
            assert_eq!(preview["content"], expected);
        }
        assert_eq!(rig.writes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn mixed_sources_unify_exact_directory() {
        let _guard = opencode_observation::window_scope_test_lock();
        let Some(rig) = alias_rig().await else { return };
        let dir = alias_to(&rig, "real-project ");
        seed(&rig);
        let path = dir.join("note.txt");
        mixed(&rig, path.to_str().unwrap());
        let query = format!("&windowIdentity={}", rig.id);
        let (status, body) = request(&rig.app, &uri("session-files", &query), &[]).await;
        assert_eq!(status, 200);
        let files = body["files"].as_array().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["fileKey"], path.to_str().unwrap());
        assert_eq!(files[0]["origin"], "tool_read");
        assert_eq!(files[0]["hits"], 1);
        assert_eq!(rig.writes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn changed_alias_after_io_without_refresh() {
        let _guard = opencode_observation::window_scope_test_lock();
        let Some(rig) = alias_rig().await else { return };
        seed(&rig);
        let query = format!("&windowIdentity={}", rig.id);
        for endpoint in ["session-files", "file"] {
            assert_eq!(request(&rig.app, &uri(endpoint, &query), &[]).await.0, 200);
        }
        let (list, list_task) = paused(&rig, "session-files").await;
        let (file, file_task) = paused(&rig, "file").await;
        let dir = alias_to(&rig, "other-project");
        fs::write(dir.join("note.txt"), "second-file").unwrap();
        list.1.notify_one();
        file.1.notify_one();
        let results = tokio::join!(list_task, file_task);
        for task in [results.0, results.1] {
            let (status, body) = task.unwrap();
            assert_eq!(status, 409);
            assert_eq!(body["reasonCode"], codes::OC_DIRECTORY_MISMATCH);
        }
        assert_eq!(rig.writes(), 0);
    }

    async fn change_during_host_check(endpoint: &str, revoke: bool) {
        let _guard = opencode_observation::window_scope_test_lock();
        let Some(mut rig) = fix1_rig().await else {
            return;
        };
        seed(&rig);
        let armed = Arc::new(AtomicBool::new(false));
        let enabled = armed.clone();
        let reached = Arc::new(Notify::new());
        let ready = reached.clone();
        let (release, done) = std::sync::mpsc::channel();
        let done = StdMutex::new(done);
        let mut state = crate::remote::server::test_remote_state_with_native_hub(rig.hub.clone());
        state.store = rig.hub.store().clone();
        state.host_source = Box::new(move || {
            if enabled.load(Ordering::SeqCst) {
                ready.notify_one();
                let _ = done.lock().unwrap().recv_timeout(Duration::from_secs(5));
            }
            json!({"host":{"hostId":HOST_ID}})
        });
        rig.app = router(Arc::new(state));
        let (pair, task) = paused(&rig, endpoint).await;
        armed.store(true, Ordering::SeqCst);
        pair.1.notify_one();
        tokio::time::timeout(Duration::from_secs(4), reached.notified())
            .await
            .unwrap();
        if revoke {
            rig.hub.store().with(|conn| {
                assert_eq!(
                    crate::remote::pairing::revoke_device(conn, DEV_ID).unwrap(),
                    1
                )
            });
        } else {
            rig.a.close();
        }
        release.send(()).unwrap();
        assert_eq!(task.await.unwrap().0, if revoke { 403 } else { 409 });
        assert_eq!(rig.writes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn list_revoke_during_host_check() {
        change_during_host_check("session-files", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn preview_exit_during_host_check() {
        change_during_host_check("file", false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn no_token_projection_lock_is_bounded() {
        let _guard = opencode_observation::window_scope_test_lock();
        let Some(rig) = fix1_rig().await else { return };
        seed(&rig);
        let query = format!("&windowIdentity={}", rig.id);
        for endpoint in ["session-files", "file"] {
            let url = uri(endpoint, &query);
            let hub = rig.hub.clone();
            let (release, done) = std::sync::mpsc::channel();
            let (acquired, ready) = tokio::sync::oneshot::channel();
            let holder = tokio::task::spawn_blocking(move || {
                let _lock = hub.inner_state_lock_for_settlement();
                let _ = acquired.send(());
                let _ = done.recv_timeout(Duration::from_secs(5));
            });
            ready.await.unwrap();
            let app = rig.app.clone();
            let pending = url.clone();
            let mut task = tokio::spawn(async move { request(&app, &pending, &[]).await });
            let result = tokio::time::timeout(Duration::from_secs(2), &mut task).await;
            let _ = release.send(());
            holder.await.unwrap();
            if result.is_err() {
                let _ = task.await;
            }
            let (status, body) = result.expect("read blocked on projection lock").unwrap();
            assert_eq!(status, 503);
            assert_eq!(body["reasonCode"], codes::OC_READ_BUSY);
            assert_eq!(request(&rig.app, &url, &[]).await.0, 200);
        }
        assert_eq!(rig.writes(), 0);
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn slow_host_is_bounded_before_file_read() {
        let _guard = opencode_observation::window_scope_test_lock();
        let Some(rig) = fix1_rig().await else { return };
        seed(&rig);
        let (release, done) = std::sync::mpsc::channel();
        let done = StdMutex::new(done);
        let waiting = Arc::new(Notify::new());
        let started = waiting.clone();
        let unblocked = Arc::new(Notify::new());
        let complete = unblocked.clone();
        let first = AtomicBool::new(true);
        let mut state = crate::remote::server::test_remote_state_with_native_hub(rig.hub.clone());
        state.store = rig.hub.store().clone();
        state.host_source = Box::new(move || {
            if first.swap(false, Ordering::SeqCst) {
                started.notify_one();
                let _ = done.lock().unwrap().recv_timeout(Duration::from_secs(12));
                complete.notify_one();
            }
            json!({"host":{"hostId":HOST_ID}})
        });
        let app = router(Arc::new(state));
        let url = uri("file", &format!("&windowIdentity={}", rig.id));
        let pending = url.clone();
        let target = app.clone();
        let mut task = tokio::spawn(async move { request(&target, &pending, &[]).await });
        tokio::time::timeout(Duration::from_secs(3), waiting.notified())
            .await
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(7), &mut task).await;
        let _ = release.send(());
        tokio::time::timeout(Duration::from_secs(2), unblocked.notified())
            .await
            .unwrap();
        if result.is_err() {
            let _ = task.await;
        }
        let (status, body) = result
            .expect("blocking host lookup exceeded budget")
            .unwrap();
        assert_eq!(status, 503);
        assert_eq!(body["reasonCode"], codes::OC_READ_BUSY);
        assert_eq!(request(&app, &url, &[]).await.0, 200);
        assert_eq!(rig.writes(), 0);
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn no_token_cold_install_busy_after_discovery() {
        let _guard = opencode_observation::window_scope_test_lock();
        let Some(rig) = fix1_rig().await else { return };
        seed(&rig);
        // 复用夹具契约屏障，令冷启动的首个契约请求在发现完成、安装来源前停住。
        fs::write(rig.root.join("seen-contract"), "").unwrap();
        let gate = rig.root.join("hold-second-contract");
        fs::write(&gate, "").unwrap();
        let url = uri("file", &format!("&windowIdentity={}", rig.id));
        let pending = url.clone();
        let app = rig.app.clone();
        let mut task = tokio::spawn(async move { request(&app, &pending, &[]).await });
        until(|| rig.root.join("second-contract-entered").exists()).await;
        let (release, done) = std::sync::mpsc::channel();
        let (acquired, ready) = tokio::sync::oneshot::channel();
        let hub = rig.hub.clone();
        let holder = tokio::task::spawn_blocking(move || {
            let _lock = hub.inner_state_lock_for_settlement();
            let _ = acquired.send(());
            let _ = done.recv_timeout(Duration::from_secs(5));
        });
        ready.await.unwrap();
        fs::remove_file(gate).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(2), &mut task).await;
        let _ = release.send(());
        holder.await.unwrap();
        if result.is_err() {
            let _ = task.await;
        }
        let (status, body) = result
            .expect("cold install blocked on projection lock")
            .unwrap();
        assert_eq!(status, 503);
        assert_eq!(body["reasonCode"], codes::OC_READ_BUSY);
        assert_eq!(request(&rig.app, &url, &[]).await.0, 200);
        assert_eq!(rig.writes(), 0);
    }
}
