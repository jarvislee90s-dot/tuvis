use super::{IpcListener, WinPipeListener};

#[tokio::test]
async fn foreign_plan_is_rejected_before_binding_even_for_same_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let first = WinPipeListener::new(dir.path().to_path_buf(), Some("isolation".into()));
    let second = WinPipeListener::new(dir.path().to_path_buf(), Some("isolation".into()));
    let first_plan = first.prepare_bind().unwrap();
    let second_plan = second.prepare_bind().unwrap();
    assert_eq!(first_plan.endpoint(), second_plan.endpoint());

    assert!(second.bind_prepared(&first_plan).await.is_err());
    assert!(second.endpoint().is_none());
    assert_eq!(
        second.bind_prepared(&second_plan).await.unwrap(),
        second_plan.endpoint()
    );
    second.stop();
}

#[tokio::test]
async fn bound_listener_rejects_foreign_plan_even_for_same_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let first = WinPipeListener::new(dir.path().to_path_buf(), Some("repeat".into()));
    let second = WinPipeListener::new(dir.path().to_path_buf(), Some("repeat".into()));
    let own_plan = first.prepare_bind().unwrap();
    let foreign_plan = second.prepare_bind().unwrap();
    assert_eq!(own_plan.endpoint(), foreign_plan.endpoint());
    assert_eq!(
        first.bind_prepared(&own_plan).await.unwrap(),
        own_plan.endpoint()
    );

    assert!(first.bind_prepared(&foreign_plan).await.is_err());
    assert_eq!(first.endpoint().as_deref(), Some(own_plan.endpoint()));
    first.stop();
}

#[tokio::test]
async fn stop_invalidates_plan_prepared_before_binding() {
    let dir = tempfile::tempdir().unwrap();
    let listener = WinPipeListener::new(dir.path().to_path_buf(), Some("stale".into()));
    let plan = listener.prepare_bind().unwrap();
    listener.stop();

    assert!(listener.bind_prepared(&plan).await.is_err());
    assert!(listener.endpoint().is_none());
}

#[tokio::test]
async fn plan_prepared_after_stop_can_bind() {
    let dir = tempfile::tempdir().unwrap();
    let listener = WinPipeListener::new(dir.path().to_path_buf(), Some("restart".into()));
    let old_plan = listener.prepare_bind().unwrap();
    listener.stop();
    let new_plan = listener.prepare_bind().unwrap();
    assert_eq!(old_plan.endpoint(), new_plan.endpoint());

    assert_eq!(
        listener.bind_prepared(&new_plan).await.unwrap(),
        new_plan.endpoint()
    );
    listener.stop();
}

#[tokio::test]
async fn bound_listener_accepts_its_own_plan_again() {
    let dir = tempfile::tempdir().unwrap();
    let listener = WinPipeListener::new(dir.path().to_path_buf(), Some("own".into()));
    let plan = listener.prepare_bind().unwrap();
    let address = listener.bind_prepared(&plan).await.unwrap();

    assert_eq!(listener.bind_prepared(&plan).await.unwrap(), address);
    listener.stop();
}

#[tokio::test]
async fn accept_created_before_stop_rejects_client_after_rebind() {
    let dir = tempfile::tempdir().unwrap();
    let listener = WinPipeListener::new(dir.path().to_path_buf(), Some("accept-rebind".into()));
    let old_plan = listener.prepare_bind().unwrap();
    listener.bind_prepared(&old_plan).await.unwrap();
    let old_accept = listener.accept();

    listener.stop();
    let new_plan = listener.prepare_bind().unwrap();
    assert_eq!(old_plan.endpoint(), new_plan.endpoint());
    let endpoint = listener.bind_prepared(&new_plan).await.unwrap();
    let _client = tokio::net::windows::named_pipe::ClientOptions::new()
        .open(&endpoint)
        .unwrap();

    let old_result = tokio::time::timeout(std::time::Duration::from_secs(5), old_accept)
        .await
        .expect("old accept did not finish");
    assert!(old_result.is_err());
    let new_result = tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
        .await
        .expect("new accept did not finish");
    assert!(new_result.is_ok());
    listener.stop();
}

#[tokio::test]
async fn stop_wakes_pending_accept_and_clears_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let listener = WinPipeListener::new(dir.path().to_path_buf(), Some("accept-stop".into()));
    let plan = listener.prepare_bind().unwrap();
    listener.bind_prepared(&plan).await.unwrap();
    let mut accept = listener.accept();

    struct WakeFlag(std::sync::atomic::AtomicBool);
    impl std::task::Wake for WakeFlag {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        fn wake_by_ref(self: &std::sync::Arc<Self>) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let wake_flag = std::sync::Arc::new(WakeFlag(std::sync::atomic::AtomicBool::new(false)));
    let waker = std::task::Waker::from(wake_flag.clone());
    let mut context = std::task::Context::from_waker(&waker);
    assert!(accept.as_mut().poll(&mut context).is_pending());

    listener.stop();
    assert!(wake_flag.0.load(std::sync::atomic::Ordering::SeqCst));
    assert!(listener.endpoint().is_none());
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), accept)
        .await
        .expect("stop did not wake pending accept");
    assert!(result.is_err());
}
