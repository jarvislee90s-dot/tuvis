//! 最终 writer 在冻结调用目标之后重新核对绑定和桥。
use super::*;
use crate::services::zcode_control::AGENT_SEND_COMMAND_METHOD;
use std::collections::{BTreeMap, BTreeSet};

const OLD: &str = "binding-old";
const NEW: &str = "binding-new";

struct PausedRelay {
    queued: Semaphore,
    release: Arc<Semaphore>,
    frames: Arc<Mutex<Vec<Value>>>,
    writing_before_pause: bool,
}

impl Default for PausedRelay {
    fn default() -> Self {
        Self {
            queued: Semaphore::new(0),
            release: Arc::new(Semaphore::new(0)),
            frames: Arc::new(Mutex::new(Vec::new())),
            writing_before_pause: false,
        }
    }
}

impl RelaySink for PausedRelay {
    fn send_data(&self, _: Value) -> BoxFuture<'_, ZResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn enqueue_guarded_data(
        &self,
        _: Option<u64>,
        frame: Value,
        recheck: Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
    ) -> ZResult<oneshot::Receiver<ZResult<()>>> {
        let (tx, rx) = oneshot::channel();
        let release = self.release.clone();
        let frames = self.frames.clone();
        let writing_before_pause = self.writing_before_pause;
        self.queued.add_permits(1);
        tokio::spawn(async move {
            if writing_before_pause {
                if recheck().is_some() {
                    let _ = tx.send(Err(ZcodeError::of(codes::NOT_READY)));
                    return;
                }
                frames.lock().unwrap().push(frame.clone());
            }
            release.acquire().await.unwrap().forget();
            let result = if writing_before_pause {
                Ok(())
            } else if recheck().is_some() {
                Err(ZcodeError::of(codes::NOT_READY))
            } else {
                frames.lock().unwrap().push(frame);
                Ok(())
            };
            let _ = tx.send(result);
        });
        Ok(rx)
    }
}

fn install(inner: &mut Inner, target: &BoundTarget, bridge_id: &str, stop: bool) {
    let mut bound = target.clone();
    bound.binding_lease = Some(bridge_id.into());
    let mut entry = SessionEntry::new(bound, bridge_id.into(), 65536, 65536);
    entry.projection.activate("sub-binding");
    let active = if stop {
        serde_json::json!([{"kind":"primaryTurn", "foregroundExecutionId":"exec-1"}])
    } else {
        serde_json::json!([])
    };
    entry.projection.apply(1, serde_json::json!({
        "topic":format!("{}{}", CONVERSATION_TOPIC_PREFIX, target.session_id),
        "subscriptionId":"sub-binding", "toSeq":1,
        "payload":{"kind":"snapshot", "snapshot":{
            "protocolVersion":1, "sessionId":target.session_id, "logEpoch":"epoch",
            "seq":1, "revision":1, "control":{"activeWorks":active},
            "pendingInteractions":[], "inputRouting":{"mode":"startNow"},
            "queue":{"items":[{"queueItemId":"q1", "text":"queued", "kind":"sendText",
                "order":{"queuePosition":0}, "dispatch":{"state":"queued"}}], "autoDrain":true}
        }}
    })).unwrap();
    assert!(entry.projection.is_ready());
    let row = TaskRow {
        workspace_path: target.workspace_path.clone(),
        task_id: target.session_id.clone(),
        workspace_identity: target.workspace_identity.clone(),
        source_server_id: None,
        remote_session_id: None,
    };
    let enum_bridge = EnumBridge {
        bridge_id: "binding-enum".into(),
        workspace_path: target.workspace_path.clone(),
        controller_subscription: Some("controller".into()),
        controller_subscribing: false,
        controller_invalid: false,
        controller_attempt: 1,
        controller_epoch: Some("epoch".into()),
        controller_cursor: Some(0),
        retired_controller_subscriptions: Default::default(),
        retired_controller_bytes: 0,
        retired_controller_budget: 65536,
        retired_controller_exhausted: false,
        staged_controller: Vec::new(),
        staged_controller_bytes: 0,
        staged_controller_budget: 65536,
        controller_staging_overflow: false,
        subscribed: true,
        snapshot_seen: true,
        seen_workspace_paths: BTreeSet::from([row.workspace_path.clone()]),
        seen_workspace_paths_overflow: false,
        view_rows: BTreeSet::from([row.clone()]),
        view_serial: 1,
        snapshot_misses: 0,
        next_subscribe_at: None,
    };
    inner.workspaces = Some(WorkspaceCache {
        generation: 1,
        listing_epoch: 1,
        entries: vec![WorkspaceEntry {
            workspace_path: target.workspace_path.clone(),
            workspace_identity: target.workspace_identity.clone(),
            workspace_key: target.workspace_key.clone(),
        }],
        active_key: Some(target.workspace_key.clone()),
        enum_bridges: BTreeMap::from([(target.workspace_key.clone(), enum_bridge)]),
        rows: BTreeMap::from([(
            (target.workspace_path.clone(), target.session_id.clone()),
            row,
        )]),
        rows_rejected: 0,
        quarantined_rows: BTreeMap::new(),
        next_view_serial: 1,
    });
    inner
        .bridges
        .insert(bridge_id.into(), Bridge::new(bridge_id, None));
    inner
        .bridges
        .insert("binding-enum".into(), Bridge::new("binding-enum", None));
    inner.sessions.insert(target.session_id.clone(), entry);
}

#[derive(Clone, Copy)]
enum Operation {
    Send,
    Stop,
    Queue,
}
#[derive(Clone, Copy)]
enum Change {
    None,
    Bridge,
    Binding,
}

async fn exercise(operation: Operation, change: Change) {
    let relay = Arc::new(PausedRelay::default());
    let (commands, receiver) = mpsc::channel(8);
    let mut inner = Inner {
        generation: 1,
        ..Default::default()
    };
    let target = BoundTarget {
        session_id: "sess_binding".into(),
        workspace_path: "/old".into(),
        workspace_identity: None,
        workspace_key: "/old".into(),
        generation: 1,
        bridge_generation: None,
        binding_lease: Some(OLD.into()),
    };
    install(
        &mut inner,
        &target,
        OLD,
        matches!(operation, Operation::Stop),
    );
    let shared = Arc::new(Shared {
        state: Arc::new(Mutex::new(inner)),
        relay: relay.clone(),
        timing: BridgeTiming::default(),
        limits: BridgeLimits::default(),
        commands,
        invalidate_epoch: std::sync::atomic::AtomicU64::new(0),
        write_qualification_hook: Mutex::new(None),
        enum_generation_reset_hook: Mutex::new(None),
    });
    let manager = Arc::new(BridgeManager {
        shared: shared.clone(),
        host_build: super::super::super::host::default_probe(),
        setup: Arc::new(AsyncMutex::new(())),
        resync: AsyncMutex::new(()),
    });
    let actor = tokio::spawn(run_actor(std::sync::Arc::downgrade(&shared), receiver));
    let task = tokio::spawn(async move {
        match operation {
            Operation::Queue => {
                let _ = manager
                    .call_with_timeout_and_queue_expectation(
                        &target,
                        AGENT_CHANNEL,
                        AGENT_SEND_COMMAND_METHOD,
                        vec![],
                        Duration::from_millis(300),
                        vec!["q1".into()],
                        false,
                        Default::default(),
                    )
                    .await;
            }
            _ => {
                let body = match operation {
                    Operation::Stop => serde_json::json!({"type":"stop", "executionId":"exec-1"}),
                    _ => serde_json::json!({"type":"sendText", "text":"hello"}),
                };
                let _ = manager
                    .call_with_timeout(
                        &target,
                        AGENT_CHANNEL,
                        AGENT_SEND_COMMAND_METHOD,
                        vec![body],
                        Duration::from_millis(300),
                    )
                    .await;
            }
        }
    });
    tokio::time::timeout(Duration::from_secs(2), relay.queued.acquire())
        .await
        .expect("调用须到达 writer 闩")
        .unwrap()
        .forget();
    {
        let mut inner = lock(&shared.state);
        if !matches!(change, Change::None) {
            let mut replacement = inner.sessions["sess_binding"].target.clone();
            if matches!(change, Change::Binding) {
                replacement.workspace_path = "/new".into();
                replacement.workspace_key = "/new".into();
            }
            install(
                &mut inner,
                &replacement,
                NEW,
                matches!(operation, Operation::Stop),
            );
        }
    }
    relay.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    actor.abort();
    let count = relay.frames.lock().unwrap().len();
    assert_eq!(
        count,
        usize::from(matches!(change, Change::None)),
        "冻结目标后替换同代绑定或桥不得实际出站"
    );
}

#[tokio::test]
async fn c01_priority_deadline_expiring_in_relay_queue_confirms_zero_write() {
    priority_deadline_relay_case(false).await;
}

#[tokio::test]
async fn c01_priority_deadline_after_write_started_is_not_zero_write() {
    priority_deadline_relay_case(true).await;
}

async fn priority_deadline_relay_case(writing_before_pause: bool) {
    let relay = Arc::new(PausedRelay {
        writing_before_pause,
        ..Default::default()
    });
    let (commands, receiver) = mpsc::channel(8);
    let mut inner = Inner {
        generation: 1,
        ..Default::default()
    };
    let target = BoundTarget {
        session_id: "sess_binding".into(),
        workspace_path: "/old".into(),
        workspace_identity: None,
        workspace_key: "/old".into(),
        generation: 1,
        bridge_generation: None,
        binding_lease: Some(OLD.into()),
    };
    install(&mut inner, &target, OLD, false);
    let shared = Arc::new(Shared {
        state: Arc::new(Mutex::new(inner)),
        relay: relay.clone(),
        timing: BridgeTiming::default(),
        limits: BridgeLimits::default(),
        commands,
        invalidate_epoch: std::sync::atomic::AtomicU64::new(0),
        write_qualification_hook: Mutex::new(None),
        enum_generation_reset_hook: Mutex::new(None),
    });
    let manager = Arc::new(BridgeManager {
        shared: shared.clone(),
        host_build: super::super::super::host::default_probe(),
        setup: Arc::new(AsyncMutex::new(())),
        resync: AsyncMutex::new(()),
    });
    let actor = tokio::spawn(run_actor(std::sync::Arc::downgrade(&shared), receiver));
    let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
    let task = tokio::spawn(async move {
        manager
            .call_with_timeout_and_queue_expectation(
                &target,
                AGENT_CHANNEL,
                AGENT_SEND_COMMAND_METHOD,
                vec![],
                Duration::from_secs(2),
                vec!["q1".into()],
                false,
                super::super::super::types::WriteEligibility {
                    expected_foreground_execution_id: None,
                    requires_idle_input: true,
                    deadline: Some(deadline),
                },
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(1), relay.queued.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    tokio::time::sleep_until(deadline + Duration::from_millis(10)).await;
    relay.release.add_permits(1);
    let result = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    actor.abort();
    if writing_before_pause {
        assert!(
            matches!(
                result,
                super::super::super::types::QueueGuardedCall::Written(_)
                    | super::super::super::types::QueueGuardedCall::Unknown(_)
            ),
            "已开始写入不得判零写: {result:?}"
        );
        assert_eq!(relay.frames.lock().unwrap().len(), 1);
    } else {
        assert!(
            matches!(
                result,
                super::super::super::types::QueueGuardedCall::NotSubmitted(_)
            ),
            "过期且尚未写入必须确证零写: {result:?}"
        );
        assert!(relay.frames.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn final_binding_send_rejects_replaced_binding() {
    exercise(Operation::Send, Change::Binding).await;
}
#[tokio::test]
async fn final_binding_send_rejects_replaced_bridge() {
    exercise(Operation::Send, Change::Bridge).await;
}
#[tokio::test]
async fn final_binding_stop_rejects_replaced_binding() {
    exercise(Operation::Stop, Change::Binding).await;
}
#[tokio::test]
async fn final_binding_stop_rejects_replaced_bridge() {
    exercise(Operation::Stop, Change::Bridge).await;
}
#[tokio::test]
async fn final_binding_queue_rejects_replaced_binding() {
    exercise(Operation::Queue, Change::Binding).await;
}
#[tokio::test]
async fn final_binding_queue_rejects_replaced_bridge() {
    exercise(Operation::Queue, Change::Bridge).await;
}
#[tokio::test]
async fn final_binding_send_same_target_writes() {
    exercise(Operation::Send, Change::None).await;
}
#[tokio::test]
async fn final_binding_stop_same_target_writes() {
    exercise(Operation::Stop, Change::None).await;
}
#[tokio::test]
async fn final_binding_queue_same_target_writes() {
    exercise(Operation::Queue, Change::None).await;
}

// 重建先于调用：调用方持有的旧绑定必须与新桥重新取得的绑定区分开。
async fn call_after_same_session_bridge_rebuilt(use_old_target: bool) {
    let relay = Arc::new(PausedRelay::default());
    relay.release.add_permits(1);
    let (commands, receiver) = mpsc::channel(8);
    let mut inner = Inner {
        generation: 1,
        ..Default::default()
    };
    let initial = BoundTarget {
        session_id: "sess_binding".into(),
        workspace_path: "/same".into(),
        workspace_identity: Some("same-workspace".into()),
        workspace_key: "same-workspace".into(),
        generation: 1,
        bridge_generation: None,
        binding_lease: Some(OLD.into()),
    };
    install(&mut inner, &initial, OLD, false);
    let shared = Arc::new(Shared {
        state: Arc::new(Mutex::new(inner)),
        relay: relay.clone(),
        timing: BridgeTiming::default(),
        limits: BridgeLimits::default(),
        commands,
        invalidate_epoch: std::sync::atomic::AtomicU64::new(0),
        write_qualification_hook: Mutex::new(None),
        enum_generation_reset_hook: Mutex::new(None),
    });
    let manager = BridgeManager {
        shared: shared.clone(),
        host_build: super::super::super::host::default_probe(),
        setup: Arc::new(AsyncMutex::new(())),
        resync: AsyncMutex::new(()),
    };
    let key = TargetKey {
        session_id: initial.session_id.clone(),
    };
    let old_target = manager.cached_target(&key).expect("旧桥须已绑定");
    {
        let mut inner = lock(&shared.state);
        install(&mut inner, &initial, NEW, false);
        inner.bridges.remove(OLD);
    }
    let new_target = manager.cached_target(&key).expect("新桥须已绑定");
    assert_eq!(old_target.session_id, new_target.session_id);
    assert_eq!(old_target.workspace_path, new_target.workspace_path);
    assert_eq!(old_target.workspace_identity, new_target.workspace_identity);
    assert_eq!(
        old_target.bridge_generation(),
        new_target.bridge_generation()
    );
    let actor = tokio::spawn(run_actor(std::sync::Arc::downgrade(&shared), receiver));
    let selected = if use_old_target {
        &old_target
    } else {
        &new_target
    };
    let _ = manager
        .call_with_timeout(
            selected,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![serde_json::json!({"type":"sendText", "text":"hello"})],
            Duration::from_millis(300),
        )
        .await;
    actor.abort();
    let written = relay.frames.lock().unwrap().len();
    assert_eq!(
        written,
        usize::from(!use_old_target),
        "重建后旧目标须零写，新目标须可写"
    );
}

#[tokio::test]
async fn rebuilt_bridge_rejects_previously_saved_target_before_call() {
    call_after_same_session_bridge_rebuilt(true).await;
}

#[tokio::test]
async fn rebuilt_bridge_accepts_newly_saved_target_before_call() {
    call_after_same_session_bridge_rebuilt(false).await;
}
