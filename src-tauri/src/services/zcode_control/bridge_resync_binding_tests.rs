mod resync_binding_tests {
    use super::*;

    #[derive(Clone, Copy)]
    enum Path { Read, Send, Queue }

    async fn setup() -> (Arc<BridgeManager>, Arc<Peer>, BoundTarget, BoundTarget) {
        let config = PeerConfig {
            tasks: vec![task_row(WS_A, SESSION_A, "resync")],
            resync_snapshot: Some(conversation_snapshot(SESSION_A, 11, Vec::new())),
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let current = manager.bind(&key(SESSION_A)).await.expect("新桥绑定成功");
        let mut old = current.clone();
        old.binding_lease = Some("retired-session-bridge".into());
        assert!(!old.same_binding(&current));
        lock(&manager.shared.state).sessions.get_mut(SESSION_A).unwrap().needs_resync = true;
        (manager, peer, old, current)
    }

    fn state(manager: &BridgeManager) -> (String, Option<String>, bool, bool, u32, usize) {
        let inner = lock(&manager.shared.state);
        let entry = &inner.sessions[SESSION_A];
        (entry.bridge_id.clone(), entry.projection.subscription_id().map(str::to_owned),
            entry.projection.is_ready(), entry.needs_resync, entry.resync_attempts, entry.staged.len())
    }

    fn lifecycle_count(peer: &Peer) -> usize {
        channel_frames(peer).iter().filter(|frame| matches!(frame.method.as_deref(),
            Some(AGENT_UNSUBSCRIBE_CONVERSATION_METHOD | AGENT_SUBSCRIBE_CONVERSATION_METHOD | AGENT_SEND_COMMAND_METHOD))).count()
    }

    async fn old_target_must_not_resync(path: Path) {
        let (manager, peer, old, _) = setup().await;
        let before_frames = lifecycle_count(&peer);
        let before_state = state(&manager);
        match path {
            Path::Read => { assert!(manager.session(&old).await.is_err()); }
            Path::Send => {
                assert!(manager.call_with_timeout(&old, AGENT_CHANNEL, AGENT_SEND_COMMAND_METHOD,
                    vec![], Duration::from_millis(300)).await.is_err());
            }
            Path::Queue => {
                let result = manager.call_with_timeout_and_queue_expectation(&old, AGENT_CHANNEL,
                    AGENT_SEND_COMMAND_METHOD, vec![], Duration::from_millis(300), vec![], false,
                    Default::default()).await;
                assert!(matches!(result, crate::services::zcode_control::types::QueueGuardedCall::NotSubmitted(_)));
            }
        }
        assert_eq!(lifecycle_count(&peer), before_frames, "旧目标不得对新桥退订或订阅");
        assert_eq!(state(&manager), before_state, "旧目标不得改变新桥恢复状态");
    }

    #[tokio::test]
    async fn stale_resync_read_never_changes_new_bridge() { old_target_must_not_resync(Path::Read).await; }
    #[tokio::test]
    async fn stale_resync_send_never_changes_new_bridge() { old_target_must_not_resync(Path::Send).await; }
    #[tokio::test]
    async fn stale_resync_queue_never_changes_new_bridge() { old_target_must_not_resync(Path::Queue).await; }

    #[tokio::test]
    async fn stale_resync_waiting_for_gate_never_changes_replacement() {
        let (manager, peer, old, current) = setup().await;
        // 旧桥进入重订阅锁等待时仍是当前绑定；期间由新桥替代。
        {
            let mut inner = lock(&manager.shared.state);
            inner.sessions.get_mut(SESSION_A).unwrap().target = old.clone();
        }
        let gate = manager.resync.lock().await;
        let call = manager.session(&old);
        tokio::pin!(call);
        assert!(futures::poll!(&mut call).is_pending(), "旧调用须已等待重订阅锁");
        {
            let mut inner = lock(&manager.shared.state);
            inner.sessions.get_mut(SESSION_A).unwrap().target = current;
        }
        let before_frames = lifecycle_count(&peer);
        let before_state = state(&manager);
        drop(gate);
        assert!(call.await.is_err());
        assert_eq!(lifecycle_count(&peer), before_frames, "等待期间换桥不得退订或订阅新桥");
        assert_eq!(state(&manager), before_state, "等待期间换桥不得污染新桥");
    }

    #[tokio::test]
    async fn stale_resync_current_target_can_recover() {
        let (manager, peer, _, current) = setup().await;
        let before = lifecycle_count(&peer);
        let view = manager.session(&current).await.expect("当前绑定应可重订阅");
        assert!(view.ready);
        assert_eq!(lifecycle_count(&peer), before + 2, "恢复须退订后重订阅");
        assert!(!state(&manager).3, "恢复后不再需要重订阅");
    }
}
