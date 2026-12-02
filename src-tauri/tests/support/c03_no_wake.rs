//! C03：真实队列与无自唤醒传输的隔离回归。
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[derive(Clone, Copy)]
enum WriteMode {
    NeverFirst,
    OneByteThenNever,
}

#[derive(Default)]
struct Control {
    armed: AtomicBool,
    first_done: AtomicBool,
    bytes: AtomicUsize,
    target_polls: AtomicUsize,
    allow_write: AtomicBool,
    blocked_waker: std::sync::Mutex<Option<std::task::Waker>>,
    entered: tokio::sync::Notify,
    dropped: tokio::sync::Notify,
}

struct NeverWakeIo {
    inner: multi_agents_manager_lib::services::codex_desktop_ipc::transport::BoxIo,
    control: Arc<Control>,
    mode: WriteMode,
    target_action: String,
}

impl Drop for NeverWakeIo {
    fn drop(&mut self) {
        self.control.dropped.notify_one();
    }
}

impl AsyncRead for NeverWakeIo {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut *self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for NeverWakeIo {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let target = self.control.armed.load(Ordering::SeqCst)
            && (self.control.first_done.load(Ordering::SeqCst)
                || buf
                    .windows(self.target_action.len())
                    .any(|w| w == self.target_action.as_bytes()));
        if !target {
            return std::pin::Pin::new(&mut *self.inner).poll_write(cx, buf);
        }
        self.control.target_polls.fetch_add(1, Ordering::SeqCst);
        if self.control.allow_write.load(Ordering::SeqCst) {
            let result = std::pin::Pin::new(&mut *self.inner).poll_write(cx, buf);
            if let std::task::Poll::Ready(Ok(n)) = result {
                self.control.bytes.fetch_add(n, Ordering::SeqCst);
            }
            return result;
        }
        if matches!(self.mode, WriteMode::OneByteThenNever)
            && !self.control.first_done.load(Ordering::SeqCst)
        {
            let result = std::pin::Pin::new(&mut *self.inner).poll_write(cx, &buf[..1]);
            if let std::task::Poll::Ready(Ok(n)) = result {
                self.control.bytes.fetch_add(n, Ordering::SeqCst);
                if n > 0 {
                    self.control.first_done.store(true, Ordering::SeqCst);
                }
                return std::task::Poll::Ready(Ok(n));
            }
            return result;
        }
        // 底层不主动唤醒；仅供测试在裁决后放行并检查旧帧是否仍能写出。
        *self.control.blocked_waker.lock().unwrap() = Some(cx.waker().clone());
        self.control.entered.notify_one();
        std::task::Poll::Pending
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut *self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut *self.inner).poll_shutdown(cx)
    }
}

async fn setup(
    mode: WriteMode,
    head: &str,
    tail: &str,
) -> (Fixture, ScriptedPeer, Arc<Control>, axum::body::Body) {
    setup_with_rpc_timeout(mode, head, tail, None).await
}

async fn setup_with_rpc_timeout(
    mode: WriteMode,
    head: &str,
    tail: &str,
    rpc_timeout: Option<Duration>,
) -> (Fixture, ScriptedPeer, Arc<Control>, axum::body::Body) {
    let (io, peer) = ScriptedPeer::new();
    let control = Arc::new(Control::default());
    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(StaticConnector::new(Box::new(NeverWakeIo {
            inner: io,
            control: control.clone(),
            mode,
            target_action: head.to_owned(),
        }))),
        caps_open_profile(),
    ));
    if let Some(rpc_timeout) = rpc_timeout {
        adapter.set_conn_tuning(S3ConnTuning {
            rpc_timeout,
            ..Default::default()
        });
    }
    let mut f = fixture_with(
        vec![codex_app_session(THREAD)],
        move |store| Arc::new(CodexControlHub::with_adapter(store, adapter, true)),
        Some(peer),
    );
    let mut peer = f.peer.take().unwrap();
    let (sse, _) = sse_hold_ensure(&f, &mut peer, THREAD, vec![], "idle").await;
    push_snapshot(&mut peer, THREAD, 8, "active", vec![]).await;
    wait_snapshot_applied(&f, 8, true).await;
    // 文本含各自动作 ID，使传输层只拦截 B 的帧而不误拦其他 RPC。
    for id in [head, tail] {
        let response = f
            .app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some(COOKIE),
                Some(send_body(id, Some(id), true)),
            ))
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_str(&body_string(response).await).unwrap();
        assert_eq!(body["status"], "codex_queued");
    }
    push_snapshot(&mut peer, THREAD, 9, "idle", vec![]).await;
    wait_snapshot_applied(&f, 9, true).await;
    control.armed.store(true, Ordering::SeqCst);
    (f, peer, control, sse)
}

fn assert_head_unchanged(f: &Fixture, head: &str, tail: &str) {
    let store = f.hub_store();
    let b = store.get_for_device(head, "dev-1").unwrap().unwrap();
    let c = store.get_for_device(tail, "dev-1").unwrap().unwrap();
    assert_eq!(b.state, ActionState::Queued, "B 必须以原动作回队: {b:?}");
    assert!(b.receipt.is_none(), "B 不得有终态回执");
    assert_eq!(
        store
            .next_queued(&f.thread_key())
            .unwrap()
            .unwrap()
            .ctx
            .action_id,
        head
    );
    assert_eq!(c.state, ActionState::Queued, "C 不得越队");
}

async fn no_wake_case(pending_interaction: bool) {
    let (f, mut peer, control, _sse) = setup(WriteMode::NeverFirst, "c03-nw-b", "c03-nw-c").await;
    let hub = f.state.codex_control.clone();
    let key = f.thread_key();
    let flush = tokio::spawn(async move { hub.router.flush_thread(&key).await });
    tokio::time::timeout(Duration::from_secs(10), control.entered.notified())
        .await
        .expect("真实首写必须 Pending");
    assert_eq!(control.bytes.load(Ordering::SeqCst), 0);
    if pending_interaction {
        push_snapshot(&mut peer, THREAD, 10, "idle", vec![serde_json::json!({"id":31,"method":"item/commandExecution/requestApproval","params":{"command":"test","cwd":"/w","reason":"r"}})]).await;
        wait_snapshot_applied(&f, 10, false).await;
        assert!(
            f.state
                .codex_control
                .adapter
                .send_gate_snapshot(&f.thread_key())
                .2
        );
    } else {
        f.hub_store()
            .set_queue_pause(&f.thread_key(), "user_hold", "c03-nw-pause", None)
            .unwrap();
        assert_eq!(f.pause_token().as_deref(), Some("c03-nw-pause"));
    }
    // 小于默认前台预算，不能以截止时间伪装主动唤醒。
    let result = tokio::time::timeout(Duration::from_secs(2), flush).await;
    assert!(result.is_ok(), "状态变化必须主动唤醒无自唤醒的首写");
    result.unwrap().unwrap();
    assert_eq!(control.bytes.load(Ordering::SeqCst), 0);
    assert_head_unchanged(&f, "c03-nw-b", "c03-nw-c");
    f.state.codex_control.stop();
}

// 放行旧 waker 后仍零字节，验证已经撤销的是写能力，而非仅仅等待者结束。
async fn assert_old_writer_sealed(control: &Control) {
    control.allow_write.store(true, Ordering::SeqCst);
    if let Some(waker) = control.blocked_waker.lock().unwrap().take() {
        waker.wake();
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        control.bytes.load(Ordering::SeqCst),
        0,
        "旧帧不得在回队后首写"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn c03_rpc_waiter_expires_before_pause_without_unknown_or_overtaking() {
    let (f, _peer, control, _sse) = setup_with_rpc_timeout(
        WriteMode::NeverFirst,
        "c03-timeout-pause-b",
        "c03-timeout-pause-c",
        Some(Duration::from_millis(250)),
    )
    .await;
    let hub = f.state.codex_control.clone();
    let key = f.thread_key();
    let mut flush = tokio::spawn(async move { hub.router.flush_thread(&key).await });
    tokio::time::timeout(Duration::from_secs(10), control.entered.notified())
        .await
        .expect("B 的首写必须已经 Pending");
    assert_eq!(control.bytes.load(Ordering::SeqCst), 0);
    // 从首次 poll 起等待超过 RPC 上界；底层不唤醒，尚无零写裁决。
    assert!(
        tokio::time::timeout(Duration::from_millis(600), &mut flush)
            .await
            .is_err(),
        "RPC waiter 到期不能抢先把队首定为 Unknown"
    );
    let b = f
        .hub_store()
        .get_for_device("c03-timeout-pause-b", "dev-1")
        .unwrap()
        .unwrap();
    assert_ne!(
        b.state,
        ActionState::Unknown,
        "零写仍待裁决时不得先落 Unknown"
    );
    f.hub_store()
        .set_queue_pause(&f.thread_key(), "user_hold", "c03-timeout-pause", None)
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), flush)
        .await
        .expect("暂停后必须完成零写裁决")
        .unwrap();
    assert_old_writer_sealed(&control).await;
    assert_head_unchanged(&f, "c03-timeout-pause-b", "c03-timeout-pause-c");
    f.state.codex_control.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn c03_deadline_after_pending_first_poll_preserves_head_without_unknown() {
    let (f, _peer, control, _sse) = setup_with_rpc_timeout(
        WriteMode::NeverFirst,
        "c03-timeout-deadline-b",
        "c03-timeout-deadline-c",
        Some(Duration::from_millis(250)),
    )
    .await;
    f.state.codex_control.set_front_budget_ms(1000);
    f.state.codex_control.set_wrap_up_ms(1000);
    let hub = f.state.codex_control.clone();
    let key = f.thread_key();
    let flush = tokio::spawn(async move { hub.router.flush_thread(&key).await });
    tokio::time::timeout(Duration::from_secs(10), control.entered.notified())
        .await
        .expect("B 的首写必须已经 Pending");
    tokio::time::timeout(Duration::from_secs(5), flush)
        .await
        .expect("截止后必须完成零写裁决")
        .unwrap();
    assert_old_writer_sealed(&control).await;
    assert_head_unchanged(&f, "c03-timeout-deadline-b", "c03-timeout-deadline-c");
    f.state.codex_control.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn c03_peer_close_after_rpc_timeout_preserves_zero_write_head() {
    let (f, peer, control, _sse) = setup_with_rpc_timeout(
        WriteMode::NeverFirst,
        "c03-timeout-close-b",
        "c03-timeout-close-c",
        Some(Duration::from_millis(250)),
    )
    .await;
    let hub = f.state.codex_control.clone();
    let key = f.thread_key();
    let mut flush = tokio::spawn(async move { hub.router.flush_thread(&key).await });
    tokio::time::timeout(Duration::from_secs(10), control.entered.notified())
        .await
        .expect("B 的首写必须已经 Pending");
    assert!(
        tokio::time::timeout(Duration::from_millis(600), &mut flush)
            .await
            .is_err(),
        "断链提供零写证据前不得提前结束裁决"
    );
    drop(peer);
    tokio::time::timeout(Duration::from_secs(5), flush)
        .await
        .expect("断链后必须完成零写裁决")
        .unwrap();
    assert_old_writer_sealed(&control).await;
    assert_head_unchanged(&f, "c03-timeout-close-b", "c03-timeout-close-c");
    f.state.codex_control.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn c03_reader_eof_wakes_pending_first_write_and_seals_queue_head() {
    let (f, peer, control, _sse) =
        setup(WriteMode::NeverFirst, "c03-eof-wake-b", "c03-eof-wake-c").await;
    f.state.codex_control.set_front_budget_ms(30_000);
    f.state.codex_control.set_wrap_up_ms(30_000);
    let hub = f.state.codex_control.clone();
    let key = f.thread_key();
    let flush = tokio::spawn(async move { hub.router.flush_thread(&key).await });
    tokio::time::timeout(Duration::from_secs(10), control.entered.notified())
        .await
        .expect("B 的首写必须已经 Pending");
    assert_eq!(control.bytes.load(Ordering::SeqCst), 0);
    drop(peer);
    tokio::time::timeout(Duration::from_secs(3), flush)
        .await
        .expect("reader EOF 必须主动唤醒首写")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), control.dropped.notified())
        .await
        .expect("连接必须结束以封口旧写入");
    assert_eq!(control.bytes.load(Ordering::SeqCst), 0);
    assert_head_unchanged(&f, "c03-eof-wake-b", "c03-eof-wake-c");
    f.state.codex_control.stop();
}

#[tokio::test]
async fn c03_pause_wakes_never_ready_first_write_and_preserves_head() {
    no_wake_case(false).await;
}

#[tokio::test]
async fn c03_pending_interaction_wakes_never_ready_first_write_and_preserves_head() {
    no_wake_case(true).await;
}

async fn remote_stop_before_poll(reopen: bool) {
    let (f, _peer, control, _sse) = setup(WriteMode::NeverFirst, "c03-stop-b", "c03-stop-c").await;
    let gate = Arc::new(tokio::sync::Notify::new());
    let adapter = f.state.codex_control.adapter.clone();
    adapter
        .set_final_claim_gate_for_tests(Some(gate.clone()))
        .await;
    let _cleanup = C03ClaimGateCleanup(gate.clone());
    let hub = f.state.codex_control.clone();
    let key = f.thread_key();
    let flush = tokio::spawn(async move { hub.router.flush_thread(&key).await });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !adapter.final_claim_gate_reached().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("派发必须到达首次 poll 前的门");
    let old_generation = adapter.remote_generation();
    adapter.begin_remote_shutdown();
    assert_ne!(adapter.remote_generation(), old_generation);
    if reopen {
        adapter.resume();
    }
    gate.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), flush).await;
    assert!(result.is_ok(), "停用后的旧派发必须结束");
    result.unwrap().unwrap();
    assert_eq!(control.bytes.load(Ordering::SeqCst), 0);
    assert_eq!(
        control.target_polls.load(Ordering::SeqCst),
        0,
        "旧派发不得到达底层首写"
    );
    assert_head_unchanged(&f, "c03-stop-b", "c03-stop-c");
    adapter.set_final_claim_gate_for_tests(None).await;
    f.state.codex_control.stop();
}

#[tokio::test]
async fn c03_remote_stop_before_first_poll_writes_no_bytes() {
    remote_stop_before_poll(false).await;
}

#[tokio::test]
async fn c03_remote_restart_does_not_replace_old_dispatch_ticket() {
    remote_stop_before_poll(true).await;
}

async fn remote_stop_during_pending_with_estimate(reopen: bool) {
    use multi_agents_manager_lib::services::codex_desktop_ipc::owners::FollowPurpose;

    let (f, _peer, control, _sse) =
        setup(WriteMode::NeverFirst, "c03-watch-b", "c03-watch-c").await;
    let adapter = f.state.codex_control.adapter.clone();
    let key = f.thread_key();
    // 已有远程关注的同一线程再获取测速关注，使远程停用不会关闭连接或撤销 owner。
    let estimate = tokio::time::timeout(
        Duration::from_secs(5),
        adapter.acquire_following(&key, FollowPurpose::TokenizerEstimate),
    )
    .await
    .expect("测速关注必须有界取得")
    .expect("测速关注必须成功");
    assert!(estimate.is_current().await, "测速关注必须有效");
    let before = adapter.auto_relay_gate_snapshot(&key, Some("t1"));
    assert!(
        before.known && before.mirror_lease.is_some(),
        "写前必须持有有效镜像和 owner: {before:?}"
    );
    assert!(
        !before.busy && !before.pending,
        "写前镜像必须可输入: {before:?}"
    );

    let hub = f.state.codex_control.clone();
    let dispatch_key = key.clone();
    let flush = tokio::spawn(async move { hub.router.flush_thread(&dispatch_key).await });
    tokio::time::timeout(Duration::from_secs(10), control.entered.notified())
        .await
        .expect("真实首写必须已经返回 Pending");
    assert!(control.target_polls.load(Ordering::SeqCst) >= 1);
    assert_eq!(control.bytes.load(Ordering::SeqCst), 0);

    let old_generation = adapter.remote_generation();
    assert!(
        !adapter.begin_remote_shutdown(),
        "测速关注必须使停用保留连接"
    );
    let stopped_generation = adapter.remote_generation();
    assert_ne!(old_generation, stopped_generation);
    // 当前线程 runtime 下两个同步调用之间没有 await，确保 writer 尚未消费停用通知。
    if reopen {
        adapter.resume();
        assert_ne!(
            adapter.remote_generation(),
            old_generation,
            "重启不能复活旧代次"
        );
    }
    assert!(estimate.is_current().await, "停用后测速关注仍有效");
    let after = adapter.auto_relay_gate_snapshot(&key, Some("t1"));
    assert_eq!(after, before, "owner 和镜像必须保持原位，不能借失效唤醒");

    let result = tokio::time::timeout(Duration::from_secs(2), flush).await;
    assert!(
        result.is_ok(),
        "远程代次变化必须主动唤醒永久 Pending 的旧派发"
    );
    result.unwrap().unwrap();
    assert_eq!(
        control.bytes.load(Ordering::SeqCst),
        0,
        "旧派发不得写入字节"
    );
    assert_head_unchanged(&f, "c03-watch-b", "c03-watch-c");
    assert!(estimate.is_current().await, "旧派发收尾后测速关注仍有效");
    assert_eq!(adapter.auto_relay_gate_snapshot(&key, Some("t1")), before);
    estimate.release().await;
    f.state.codex_control.stop();
}

// 待接入的 debug-only 测试缝，见下方调用约定。生产代码尚无该缝，
// 暂不编译此用例；现有 final_claim 门位于派发之后，不能替代调度前门。
#[cfg(debug_assertions)]
#[tokio::test(flavor = "current_thread")]
async fn c03_old_unpolled_settle_cannot_adopt_restarted_generation() {
    let (f, _peer, control, _sse) = setup(
        WriteMode::NeverFirst,
        "c03-old-settle-b",
        "c03-old-settle-c",
    )
    .await;
    let hub = f.state.codex_control.clone();
    let key = f.thread_key();
    // 测速关注保持连接与镜像，排除 stop 异步关连接影响重启正例。
    let estimate = hub.adapter.acquire_following(
        &key,
        multi_agents_manager_lib::services::codex_desktop_ipc::owners::FollowPurpose::TokenizerEstimate,
    ).await.expect("测速关注必须成功");
    assert!(estimate.is_current().await);

    // 同时阻挡 start 自建的 scheduler，避免新代竞争掩盖旧代的写入。
    let scheduler_gate = hub.pause_scheduler_for_tests();
    hub.start(f.state.clone());
    let old_generation = hub.adapter.remote_generation();
    // 工厂必须在同步创建时绑定代次，返回尚未 poll 的真实 settle future。
    let old_settle = hub.make_settle_for_tests(key.clone());
    hub.stop();
    hub.start(f.state.clone());
    assert_ne!(hub.adapter.remote_generation(), old_generation);

    tokio::time::timeout(Duration::from_secs(5), old_settle)
        .await
        .expect("旧代 settle 必须结束");
    assert_eq!(
        control.target_polls.load(Ordering::SeqCst),
        0,
        "旧代不得到达首写"
    );
    assert_eq!(control.bytes.load(Ordering::SeqCst), 0);
    assert_head_unchanged(&f, "c03-old-settle-b", "c03-old-settle-c");

    // 新代从真实队列重新接力，同一队首必须到达受控首写。
    scheduler_gate.release();
    tokio::time::timeout(Duration::from_secs(10), control.entered.notified())
        .await
        .expect("新代 scheduler 必须重新派发原队首");
    assert!(control.target_polls.load(Ordering::SeqCst) >= 1);
    assert_eq!(control.bytes.load(Ordering::SeqCst), 0);
    control.allow_write.store(true, Ordering::SeqCst);
    if let Some(waker) = control.blocked_waker.lock().unwrap().take() {
        waker.wake();
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while control.bytes.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("新代派发必须实际写出首字节");
    hub.stop();
    estimate.release().await;
}

#[tokio::test(flavor = "current_thread")]
async fn c03_remote_stop_wakes_pending_writer_with_live_estimate_and_owner() {
    remote_stop_during_pending_with_estimate(false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn c03_remote_restart_does_not_revive_pending_writer_with_live_estimate() {
    remote_stop_during_pending_with_estimate(true).await;
}

#[tokio::test]
async fn c03_one_byte_then_never_ready_closes_connection_and_preserves_unknown() {
    let (f, _peer, control, _sse) =
        setup(WriteMode::OneByteThenNever, "c03-stall-b", "c03-stall-c").await;
    let hub = f.state.codex_control.clone();
    let key = f.thread_key();
    let flush = tokio::spawn(async move { hub.router.flush_thread(&key).await });
    tokio::time::timeout(Duration::from_secs(10), control.entered.notified())
        .await
        .expect("余帧必须进入永久 Pending");
    assert_eq!(
        control.bytes.load(Ordering::SeqCst),
        1,
        "必须真实写出首字节"
    );
    let closed = tokio::time::timeout(Duration::from_secs(10), control.dropped.notified()).await;
    assert!(closed.is_ok(), "余帧永久 Pending 时连接必须有界终止");
    let result = tokio::time::timeout(Duration::from_secs(5), flush).await;
    assert!(result.is_ok(), "连接关闭后派发必须结束");
    result.unwrap().unwrap();
    let b = f
        .hub_store()
        .get_for_device("c03-stall-b", "dev-1")
        .unwrap()
        .unwrap();
    assert_eq!(b.state, ActionState::Unknown);
    assert_eq!(
        b.receipt.as_ref().unwrap().delivery,
        Delivery::UnknownDelivery
    );
    assert_eq!(
        f.hub_store()
            .get_for_device("c03-stall-c", "dev-1")
            .unwrap()
            .unwrap()
            .state,
        ActionState::Queued
    );
    assert_eq!(
        control.bytes.load(Ordering::SeqCst),
        1,
        "后续动作不得越队写出"
    );
    f.state.codex_control.stop();
}
