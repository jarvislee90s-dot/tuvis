// 会话桥重订阅期间的物理缺序必须使在途 ACK 失效。
async fn c01_conversation_gap_before_ack() -> (Arc<BridgeManager>, Arc<Peer>, BoundTarget, String) {
    let config = PeerConfig {
        silent_methods_from_call: vec![(AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned(), 2)],
        tasks: vec![task_row(WS_A, SESSION_A, "gap")],
        ..single_workspace_config()
    };
    let (manager, peer) = manager_with(config).await;
    let target = manager.bind(&key(SESSION_A)).await.expect("初始绑定");
    let bridge = peer.session_bridge_id(SESSION_A);
    lock(&manager.shared.state).sessions.get_mut(SESSION_A).unwrap().needs_resync = true;
    let worker = manager.clone();
    let task_target = target.clone();
    let task = tokio::spawn(async move { worker.shared.resync(&task_target, &worker.resync).await });
    wait_until(|| peer.request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD).len() == 2, "会话重订阅在途").await;
    let request = peer.last_request_id(AGENT_SUBSCRIBE_CONVERSATION_METHOD).unwrap();
    let topic = format!("{CONVERSATION_TOPIC_PREFIX}{SESSION_A}");
    let listen = peer.listen_id(&bridge);
    let snapshot = test_wire(&topic, "gap-conversation", json!({
        "kind": "snapshot", "snapshot": conversation_snapshot(SESSION_A, 42, Vec::new())
    }));
    peer.inject_frame(&bridge, channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &snapshot)).await;
    assert_eq!(lock(&manager.shared.state).sessions[SESSION_A].staged.len(), 1, "快照已在 ACK 前暂存");
    *peer.inner.lock().unwrap().seq.get_mut(&bridge).unwrap() += 1;
    peer.inject_frame(&bridge, channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &snapshot)).await;
    peer.inject_response(&bridge, request, &json!({"ack": {
        "subscriptionId": "gap-conversation", "mode": "snapshot", "logEpoch": "synthetic-epoch"
    }})).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), task).await.expect("旧重订阅有界结束").unwrap();
    (manager, peer, target, bridge)
}

#[tokio::test(flavor = "current_thread")]
async fn c01_conversation_gap_late_ack_does_not_restore_ready_or_write() {
    let (manager, peer, target, _) = c01_conversation_gap_before_ack().await;
    let ready = manager.peek_view(SESSION_A).unwrap().ready;
    let writes = || channel_frames(&peer).iter().filter(|frame| frame.method.as_deref() == Some("c01GapWrite")).count();
    let before = writes();
    let result = manager.call(&target, AGENT_CHANNEL, "c01GapWrite", vec![]).await;
    let written = writes() - before;
    assert!(!ready && result.is_err() && written == 0,
        "物理缺序后的迟到 ACK 不得激活快照或放行写：ready={ready}, result={result:?}, written={written}");
}

#[tokio::test(flavor = "current_thread")]
async fn c01_conversation_fresh_resubscribe_after_gap_restores_write() {
    let (manager, peer, target, bridge) = c01_conversation_gap_before_ack().await;
    // 缺序后立即发起一个新的重订阅，等待测试用退避结束。
    tokio::time::sleep(BridgeTiming::test().resync_backoff + Duration::from_millis(30)).await;
    let worker = manager.clone();
    let task_target = target.clone();
    let retry = tokio::spawn(async move { worker.shared.resync(&task_target, &worker.resync).await });
    wait_until(|| peer.request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD).len() == 3, "新的会话重订阅").await;
    assert_eq!(peer.session_bridge_id(SESSION_A), bridge, "恢复使用同一桥");
    let request = peer.last_request_id(AGENT_SUBSCRIBE_CONVERSATION_METHOD).unwrap();
    let topic = format!("{CONVERSATION_TOPIC_PREFIX}{SESSION_A}");
    let snapshot = test_wire(&topic, "fresh-conversation", json!({
        "kind": "snapshot", "snapshot": conversation_snapshot(SESSION_A, 43, Vec::new())
    }));
    peer.inject_frame(&bridge, channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, peer.listen_id(&bridge)]), &snapshot)).await;
    peer.inject_response(&bridge, request, &json!({"ack": {
        "subscriptionId": "fresh-conversation", "mode": "snapshot", "logEpoch": "synthetic-epoch"
    }})).await;
    tokio::time::timeout(Duration::from_secs(3), retry).await.expect("重试有界结束").unwrap().expect("新订阅恢复");
    assert!(manager.peek_view(SESSION_A).unwrap().ready);
    manager.call(&target, AGENT_CHANNEL, "c01GapWrite", vec![]).await.expect("新订阅可写");
    assert_eq!(channel_frames(&peer).iter().filter(|frame| frame.method.as_deref() == Some("c01GapWrite")).count(), 1);
}
