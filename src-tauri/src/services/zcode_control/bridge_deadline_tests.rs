//! C01：无守卫订阅 RPC 的绝对预算与迟到 writer 事实。
use super::*;
use futures::future::BoxFuture;
use tokio::sync::Semaphore;

#[path = "bridge_final_binding_tests.rs"]
mod bridge_final_binding_tests;

const BRIDGE: &str = "c01-deadline-bridge";
const BUDGET: Duration = Duration::from_millis(40);
const OUTER: Duration = Duration::from_millis(500);

struct GateRelay {
    frames: Mutex<Vec<Value>>,
    entered: Semaphore,
    release: Semaphore,
}

impl Default for GateRelay {
    fn default() -> Self {
        Self {
            frames: Mutex::new(Vec::new()),
            entered: Semaphore::new(0),
            release: Semaphore::new(0),
        }
    }
}

impl RelaySink for GateRelay {
    fn send_data(&self, _: Value) -> BoxFuture<'_, ZResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn send_sequenced_data(
        &self,
        frame: Value,
        _: Option<u64>,
    ) -> BoxFuture<'_, (bool, ZResult<()>)> {
        Box::pin(async move {
            let first = {
                let mut frames = self.frames.lock().unwrap();
                frames.push(frame);
                frames.len() == 1
            };
            if first {
                self.entered.add_permits(1);
                self.release.acquire().await.unwrap().forget();
            }
            (true, Ok(()))
        })
    }
}

fn shared(relay: Arc<GateRelay>) -> (Arc<Shared>, mpsc::Receiver<Command>) {
    let (commands, receiver) = mpsc::channel(1);
    let mut inner = Inner::default();
    inner
        .bridges
        .insert(BRIDGE.into(), Bridge::new(BRIDGE, Some(1)));
    (
        Arc::new(Shared {
            state: Arc::new(Mutex::new(inner)),
            relay,
            timing: BridgeTiming::default(),
            limits: BridgeLimits::default(),
            commands,
            invalidate_epoch: std::sync::atomic::AtomicU64::new(0),
            write_qualification_hook: Mutex::new(None),
            enum_generation_reset_hook: Mutex::new(None),
        }),
        receiver,
    )
}

#[tokio::test]
async fn c01_unguarded_subscription_full_actor_queue_obeys_budget_and_is_not_written() {
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    shared.commands.try_send(Command::Reset).unwrap();
    let started = Instant::now();
    let (fact, result) = tokio::time::timeout(
        OUTER,
        shared.rpc_call_tracked(
            BRIDGE,
            AGENT_CHANNEL,
            AGENT_SUBSCRIBE_CONVERSATION_METHOD,
            vec![],
            BUDGET,
            None,
        ),
    )
    .await
    .expect("满队列的无守卫订阅必须在原预算内返回");
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "调用超出原预算及调度余量"
    );
    assert_eq!(fact, super::super::types::WriteFact::NotWritten);
    assert!(result.is_err());
    assert!(matches!(receiver.try_recv(), Ok(Command::Reset)));
    assert!(receiver.try_recv().is_err(), "超时请求不得迟到入队");
    assert!(lock(&shared.state).bridges[BRIDGE].pending.is_empty());
}

#[tokio::test]
async fn c01_unguarded_subscription_hung_writer_is_unknown_and_next_sequence_is_unique() {
    let relay = Arc::new(GateRelay::default());
    let (shared, receiver) = shared(relay.clone());
    let actor = tokio::spawn(run_actor(std::sync::Arc::downgrade(&shared), receiver));
    let started = Instant::now();
    let call = {
        let shared = shared.clone();
        tokio::spawn(async move {
            shared
                .rpc_call_tracked(
                    BRIDGE,
                    AGENT_CHANNEL,
                    AGENT_SUBSCRIBE_CONVERSATION_METHOD,
                    vec![],
                    BUDGET,
                    None,
                )
                .await
        })
    };
    tokio::time::timeout(OUTER, relay.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let (fact, result) = tokio::time::timeout(OUTER, call)
        .await
        .expect("writer 挂起时无守卫订阅必须在原预算内返回")
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "调用超出原预算及调度余量"
    );
    assert_eq!(fact, super::super::types::WriteFact::Unknown);
    assert!(result.is_err());
    relay.release.add_permits(1);
    let _ = tokio::time::timeout(
        OUTER,
        shared.rpc_call_tracked(
            BRIDGE,
            AGENT_CHANNEL,
            AGENT_SUBSCRIBE_CONVERSATION_METHOD,
            vec![],
            BUDGET,
            None,
        ),
    )
    .await
    .expect("后续调用必须有界");
    let frames = relay.frames.lock().unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["seq"], 1);
    assert_eq!(frames[0]["messageSeq"], 1);
    assert_eq!(frames[1]["seq"], 2);
    assert_eq!(frames[1]["messageSeq"], 2);
    actor.abort();
}

fn target() -> BoundTarget {
    BoundTarget {
        session_id: "sess_deadline".into(),
        workspace_path: "/synthetic/deadline".into(),
        workspace_identity: None,
        workspace_key: "/synthetic/deadline".into(),
        generation: 1,
        bridge_generation: None,
        binding_lease: None,
    }
}

#[tokio::test]
async fn c01_recovery_listen_full_actor_queue_obeys_absolute_budget() {
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    shared.commands.try_send(Command::Reset).unwrap();
    let started = Instant::now();
    let result = tokio::time::timeout(
        OUTER,
        shared.subscribe_conversation(&target(), BRIDGE, Some(Instant::now() + BUDGET)),
    )
    .await
    .expect("恢复 EventListen 入队必须受原截止时间约束");
    assert!(result.is_err());
    assert!(started.elapsed() < Duration::from_millis(200));
    assert!(matches!(receiver.try_recv(), Ok(Command::Reset)));
    assert!(receiver.try_recv().is_err(), "过期 listen 不得迟到入队");
}

#[tokio::test]
async fn c01_expired_queued_subscription_is_not_written_after_actor_resumes() {
    let relay = Arc::new(GateRelay::default());
    let (shared, receiver) = shared(relay.clone());
    let (fact, result) = tokio::time::timeout(
        OUTER,
        shared.rpc_call_tracked(
            BRIDGE,
            AGENT_CHANNEL,
            AGENT_SUBSCRIBE_CONVERSATION_METHOD,
            vec![],
            BUDGET,
            None,
        ),
    )
    .await
    .expect("排队请求必须有界返回");
    assert!(result.is_err());
    assert_ne!(fact, super::super::types::WriteFact::Written);
    let actor = tokio::spawn(run_actor(std::sync::Arc::downgrade(&shared), receiver));
    // 等到后续屏障入队，保证 actor 有机会消费过期命令。
    tokio::time::timeout(OUTER, shared.commands.send(Command::Reset))
        .await
        .unwrap()
        .unwrap();
    let written = tokio::time::timeout(Duration::from_millis(100), relay.entered.acquire()).await;
    actor.abort();
    assert!(written.is_err(), "已超时且尚未出队的订阅不得迟到写出");
    assert!(relay.frames.lock().unwrap().is_empty());
}

#[tokio::test]
async fn c01_late_subscribe_ack_releases_abandoned_subscription() {
    use crate::services::zcode_control::codec::encode_response_for_test;
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    let task = {
        let shared = shared.clone();
        tokio::spawn(async move {
            shared
                .rpc_call_tracked(
                    BRIDGE,
                    AGENT_CHANNEL,
                    AGENT_SUBSCRIBE_CONVERSATION_METHOD,
                    vec![],
                    BUDGET,
                    None,
                )
                .await
        })
    };
    let command = tokio::time::timeout(OUTER, receiver.recv())
        .await
        .unwrap()
        .unwrap();
    let id = match command {
        Command::SendRpc { id, reply, .. } => {
            reply
                .send((super::super::types::WriteFact::Written, Ok(())))
                .unwrap();
            id
        }
        _ => panic!("应发送订阅 RPC"),
    };
    let (fact, result) = tokio::time::timeout(OUTER, task).await.unwrap().unwrap();
    assert_eq!(fact, super::super::types::WriteFact::Written);
    assert!(result.is_err());
    let bytes =
        encode_response_for_test(id, serde_json::json!({"ack":{"subscriptionId":"late-sub"}}))
            .unwrap();
    let frame = encode_frame(&RpcIdentity::new(BRIDGE), 1, 1, &bytes).unwrap();
    let (result, _, releases) = lock(&shared.state).handle_data(&frame);
    result.unwrap();
    assert!(releases.iter().any(|command| matches!(command,
        Command::SendRpcNowait { method, args, .. }
            if method == AGENT_UNSUBSCRIBE_CONVERSATION_METHOD && serde_json::to_string(args).unwrap().contains("late-sub")
    )), "迟到订阅 ACK 必须触发该 subscriptionId 的退订");
}

#[tokio::test]
async fn c01_late_controller_ack_uses_controller_unsubscribe() {
    use crate::services::zcode_control::codec::encode_response_for_test;
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    let worker = shared.clone();
    let task = tokio::spawn(async move {
        worker
            .rpc_call_tracked(
                BRIDGE,
                WINDOW_CONTROLLER_CHANNEL,
                CONTROLLER_SUBSCRIBE_METHOD,
                vec![],
                BUDGET,
                None,
            )
            .await
    });
    let id = match receiver.recv().await.unwrap() {
        Command::SendRpc { id, reply, .. } => {
            reply
                .send((super::super::types::WriteFact::Written, Ok(())))
                .unwrap();
            id
        }
        _ => panic!("expected controller subscribe"),
    };
    assert!(task.await.unwrap().1.is_err());
    let bytes = encode_response_for_test(
        id,
        serde_json::json!({"ack":{"subscriptionId":"late-controller"}}),
    )
    .unwrap();
    let frame = encode_frame(&RpcIdentity::new(BRIDGE), 1, 1, &bytes).unwrap();
    let (result, _, releases) = lock(&shared.state).handle_data(&frame);
    result.unwrap();
    assert!(
        releases.iter().any(|command| matches!(command,
            Command::SendRpcNowait { channel, method, args, .. }
                if channel == WINDOW_CONTROLLER_CHANNEL && method == CONTROLLER_UNSUBSCRIBE_METHOD
                    && serde_json::to_string(args).unwrap().contains("late-controller")
        )),
        "迟到 controller ACK 必须经 controller 方法回收"
    );
}

#[tokio::test]
async fn c01_public_guarded_call_writer_wait_obeys_total_budget() {
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    let target = target();
    {
        let mut inner = lock(&shared.state);
        inner.generation = 1;
        let mut entry = SessionEntry::new(target.clone(), BRIDGE.into(), 65536, 65536);
        entry.projection.activate("sub");
        entry
            .projection
            .apply(
                1,
                serde_json::json!({
                    "topic": format!("{}{}", CONVERSATION_TOPIC_PREFIX, target.session_id),
                    "subscriptionId": "sub", "toSeq": 1,
                    "payload": {"kind":"snapshot", "snapshot": {"protocolVersion":1,
                        "sessionId":target.session_id, "logEpoch":"epoch", "seq":1,
                        "revision":1, "control":{"activeWorks":[]}, "pendingInteractions":[]}}
                }),
            )
            .unwrap();
        assert!(entry.projection.is_ready());
        inner.sessions.insert(target.session_id.clone(), entry);
    }
    let manager = BridgeManager {
        shared,
        host_build: super::super::host::default_probe(),
        setup: Arc::new(AsyncMutex::new(())),
        resync: AsyncMutex::new(()),
    };
    let hold = tokio::spawn(async move {
        // 保留 actor 回执，不回复，从而模拟 writer 尚未报告事实。
        let _command = receiver.recv().await.unwrap();
        std::future::pending::<()>().await;
    });
    let started = Instant::now();
    let result = tokio::time::timeout(
        OUTER,
        manager.call_with_timeout(&target, AGENT_CHANNEL, "guardedProbe", vec![], BUDGET),
    )
    .await
    .expect("公开 guarded RPC 必须遵守总预算");
    hold.abort();
    assert!(result.is_err());
    assert!(started.elapsed() < Duration::from_millis(200));
}

fn ack(shared: &Shared, id: u32, seq: u64, subscription: &str) -> Vec<Command> {
    use crate::services::zcode_control::codec::encode_response_for_test;
    let bytes = encode_response_for_test(
        id,
        serde_json::json!({"ack":{"subscriptionId":subscription}}),
    )
    .unwrap();
    let frame = encode_frame(&RpcIdentity::new(BRIDGE), seq, seq, &bytes).unwrap();
    let (result, _, releases) = lock(&shared.state).handle_data(&frame);
    result.unwrap();
    releases
}

fn release_count(commands: &[Command], subscription: &str) -> usize {
    commands.iter().filter(|command| matches!(command,
        Command::SendRpcNowait { method, args, .. }
            if method == AGENT_UNSUBSCRIBE_CONVERSATION_METHOD
                && args.iter().any(|arg| arg.get("subscriptionId").and_then(Value::as_str) == Some(subscription))
    )).count()
}

async fn begin_subscription(
    shared: Arc<Shared>,
    receiver: &mut mpsc::Receiver<Command>,
    budget: Duration,
) -> (
    tokio::task::JoinHandle<(super::super::types::WriteFact, ZResult<ChannelMessage>)>,
    u32,
    oneshot::Sender<(super::super::types::WriteFact, ZResult<()>)>,
) {
    let task = tokio::spawn(async move {
        shared
            .rpc_call_tracked(
                BRIDGE,
                AGENT_CHANNEL,
                AGENT_SUBSCRIBE_CONVERSATION_METHOD,
                vec![],
                budget,
                None,
            )
            .await
    });
    let command = tokio::time::timeout(OUTER, receiver.recv())
        .await
        .unwrap()
        .unwrap();
    match command {
        Command::SendRpc { id, reply, .. } => (task, id, reply),
        _ => panic!("应发送订阅 RPC"),
    }
}

#[tokio::test]
async fn c01_ack_before_successful_writer_is_delivered_without_release() {
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    let (task, id, writer) = begin_subscription(shared.clone(), &mut receiver, OUTER).await;
    let releases = ack(&shared, id, 1, "early-ok");
    writer
        .send((super::super::types::WriteFact::Written, Ok(())))
        .unwrap();
    let (fact, result) = tokio::time::timeout(OUTER, task).await.unwrap().unwrap();
    assert_eq!(fact, super::super::types::WriteFact::Written);
    assert_eq!(result.unwrap().body["ack"]["subscriptionId"], "early-ok");
    assert_eq!(release_count(&releases, "early-ok"), 0);
    assert!(receiver.try_recv().is_err());
}

#[tokio::test]
async fn c01_ack_before_writer_timeout_releases_abandoned_subscription_once() {
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    let (task, id, _writer) = begin_subscription(shared.clone(), &mut receiver, BUDGET).await;
    let mut releases = ack(&shared, id, 1, "early-timeout");
    let (fact, result) = tokio::time::timeout(OUTER, task).await.unwrap().unwrap();
    assert_eq!(fact, super::super::types::WriteFact::Unknown);
    assert!(result.is_err());
    while let Ok(command) = receiver.try_recv() {
        releases.push(command);
    }
    assert_eq!(
        release_count(&releases, "early-timeout"),
        1,
        "ACK 早于 writer 超时仍须恰好退订一次"
    );
}

#[tokio::test]
async fn c01_dropped_subscription_future_releases_late_ack() {
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    let (task, id, writer) = begin_subscription(shared.clone(), &mut receiver, OUTER).await;
    writer
        .send((super::super::types::WriteFact::Written, Ok(())))
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let mut releases = ack(&shared, id, 1, "dropped-sub");
    while let Ok(command) = receiver.try_recv() {
        releases.push(command);
    }
    assert_eq!(
        release_count(&releases, "dropped-sub"),
        1,
        "future 被丢弃后迟到 ACK 必须回收"
    );
}

#[tokio::test]
async fn c01_ack_at_timeout_is_released_once_even_if_replayed() {
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    let (task, id, writer) = begin_subscription(shared.clone(), &mut receiver, BUDGET).await;
    writer
        .send((super::super::types::WriteFact::Written, Ok(())))
        .unwrap();
    // 先完成超时，再用两次独立物理帧重放同一 ACK，避免依赖调度顺序。
    assert!(tokio::time::timeout(OUTER, task)
        .await
        .unwrap()
        .unwrap()
        .1
        .is_err());
    let mut releases = ack(&shared, id, 1, "race-sub");
    releases.extend(ack(&shared, id, 2, "race-sub"));
    while let Ok(command) = receiver.try_recv() {
        releases.push(command);
    }
    assert_eq!(
        release_count(&releases, "race-sub"),
        1,
        "超时与重复 ACK 必须只退订一次"
    );
}

#[tokio::test]
async fn c01_old_ack_does_not_release_active_subscription() {
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    let (task, old_id, writer) = begin_subscription(shared.clone(), &mut receiver, BUDGET).await;
    writer
        .send((super::super::types::WriteFact::Written, Ok(())))
        .unwrap();
    assert!(tokio::time::timeout(OUTER, task)
        .await
        .unwrap()
        .unwrap()
        .1
        .is_err());
    let (other_task, other_id, other_writer) =
        begin_subscription(shared.clone(), &mut receiver, BUDGET).await;
    other_writer
        .send((super::super::types::WriteFact::Written, Ok(())))
        .unwrap();
    assert!(tokio::time::timeout(OUTER, other_task)
        .await
        .unwrap()
        .unwrap()
        .1
        .is_err());
    let target = target();
    {
        let mut inner = lock(&shared.state);
        let mut entry = SessionEntry::new(target.clone(), BRIDGE.into(), 65536, 65536);
        entry.projection.activate("active-sub");
        inner.sessions.insert(target.session_id, entry);
    }
    let mut releases = ack(&shared, old_id, 1, "active-sub");
    releases.extend(ack(&shared, other_id, 2, "old-sub"));
    while let Ok(command) = receiver.try_recv() {
        releases.push(command);
    }
    assert_eq!(
        release_count(&releases, "active-sub"),
        0,
        "迟到 ACK 不得撤销当前活动订阅"
    );
    assert_eq!(
        release_count(&releases, "old-sub"),
        1,
        "正例：不同的废弃订阅仍须回收"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c01_concurrent_ack_and_timeout_have_one_owner() {
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    let (task, id, writer) = begin_subscription(shared.clone(), &mut receiver, BUDGET).await;
    writer
        .send((super::super::types::WriteFact::Written, Ok(())))
        .unwrap();
    let ack_task = tokio::spawn(async move {
        tokio::time::sleep(BUDGET).await;
        ack(&shared, id, 1, "concurrent-sub")
    });
    let (_, result) = tokio::time::timeout(OUTER, task).await.unwrap().unwrap();
    let mut releases = tokio::time::timeout(OUTER, ack_task)
        .await
        .unwrap()
        .unwrap();
    while let Ok(command) = receiver.try_recv() {
        releases.push(command);
    }
    let expected = usize::from(result.is_err());
    assert_eq!(
        release_count(&releases, "concurrent-sub"),
        expected,
        "调用成功由调用方持有订阅；调用超时则必须恰好回收一次"
    );
}

#[tokio::test]
async fn c01_repeated_missing_acks_leave_bounded_pending_waiters() {
    let (shared, mut receiver) = shared(Arc::new(GateRelay::default()));
    for _ in 0..128 {
        let (task, _, writer) =
            begin_subscription(shared.clone(), &mut receiver, Duration::from_millis(1)).await;
        writer
            .send((super::super::types::WriteFact::Written, Ok(())))
            .unwrap();
        assert!(tokio::time::timeout(OUTER, task)
            .await
            .unwrap()
            .unwrap()
            .1
            .is_err());
    }
    assert!(
        lock(&shared.state).bridges[BRIDGE].pending.len() <= 64,
        "128 次无 ACK 调用不得留下超过 64 个 pending"
    );
}
