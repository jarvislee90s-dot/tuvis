//! Codex Desktop IPC 集成测试（本地假 IPC，Tokio duplex ScriptedPeer；不连接真实 Desktop）。
//!
//! 覆盖：RPC 关联（id+method）、未知投递边界（部分写/EOF=Unknown；排队前失败=NotSent）、
//! discovery 必答（旁路容量）、在飞上限、超时=Unknown。
//!
//! 并发模式：`conn.request()` 返回惰性 future；需要「请求在飞 + 同时做对端 IO」的
//! 用例必须把请求放 tokio::task（用克隆句柄拿到 'static），否则 recv 会永远等不到帧。

use multi_agents_manager_lib::services::codex_desktop_ipc::codec::encode_frame;

#[path = "support/codex_fixture.rs"]
mod codex_fixture;
use multi_agents_manager_lib::services::codex_desktop_ipc::connection::{
    spawn, ConnectionEvent, ConnectionHandle, RpcOutcome, RpcRequest, RPC_TIMEOUT,
};
use multi_agents_manager_lib::services::codex_desktop_ipc::owners::{
    discover_and_follow, OwnerRegistry,
};
use multi_agents_manager_lib::services::codex_desktop_ipc::profile::profile_for;
use multi_agents_manager_lib::services::codex_desktop_ipc::types::{Delivery, ThreadKey};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

/// 本地假 Desktop：duplex 一端，帧级收发。
/// 同批读到的多余帧进 backlog（对端可能把多帧合并成一次写出）。
pub struct ScriptedPeer {
    io: DuplexStream,
    backlog: std::collections::VecDeque<serde_json::Value>,
}

impl ScriptedPeer {
    pub fn new() -> (
        Box<dyn multi_agents_manager_lib::services::codex_desktop_ipc::transport::IpcIo>,
        Self,
    ) {
        let (client, server) = tokio::io::duplex(64 * 1024);
        (
            Box::new(client),
            Self {
                io: server,
                backlog: std::collections::VecDeque::new(),
            },
        )
    }

    /// 读取一帧（返回 JSON）。
    pub async fn recv(&mut self) -> serde_json::Value {
        if let Some(f) = self.backlog.pop_front() {
            return f;
        }
        let mut decoder =
            multi_agents_manager_lib::services::codex_desktop_ipc::codec::FrameDecoder::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let n = self.io.read(&mut buf).await.expect("peer read");
            assert!(n > 0, "peer EOF");
            let mut frames = decoder.push(&buf[..n]).expect("decode");
            if frames.is_empty() {
                continue;
            }
            let first = frames.remove(0);
            for f in frames {
                self.backlog.push_back(f);
            }
            return first;
        }
    }

    /// 发送一帧。
    pub async fn send(&mut self, value: &serde_json::Value) {
        let frame = encode_frame(value).expect("encode");
        self.io.write_all(&frame).await.expect("peer write");
    }

    /// 关闭连接（EOF）。
    pub fn close(self) {
        drop(self.io);
    }

    /// 直接写原始字节（半帧/垃圾流用）。
    pub async fn send_raw(&mut self, bytes: &[u8]) {
        self.io.write_all(bytes).await.expect("peer raw write");
    }
}

/// 标准 initialize 握手：读 initialize → 回 clientId。
async fn handshake(peer: &mut ScriptedPeer, client_id: &str) -> serde_json::Value {
    let init = peer.recv().await;
    assert_eq!(init["method"], "initialize");
    let rid = init["requestId"].clone();
    peer.send(&serde_json::json!({
        "type": "response",
        "requestId": rid,
        "resultType": "success",
        "method": "initialize",
        "handledByClientId": client_id,
        "result": { "clientId": client_id }
    }))
    .await;
    init
}

/// 等待 Initialized：先查状态口（广播可能早于订阅发出），兜底听事件。
async fn wait_initialized(conn: &ConnectionHandle) -> String {
    if let Some(id) = conn.initialized_client() {
        return id;
    }
    let mut rx = conn.subscribe();
    loop {
        if let Some(id) = conn.initialized_client() {
            return id;
        }
        match tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
            Ok(Ok(ConnectionEvent::Initialized { client_id, .. })) => return client_id,
            Ok(Ok(ConnectionEvent::Broadcast { .. })) => continue,
            Ok(Ok(ConnectionEvent::Disconnected { .. })) | Ok(Err(_)) => {
                panic!("连接在握手前断开")
            }
            Err(_) => continue, // 状态口轮询
        }
    }
}

fn simple_request(method: &str) -> RpcRequest {
    RpcRequest {
        method: method.into(),
        params: serde_json::json!({ "probe": true }),
        version: None,
        target: None,
        mutating: false,
        validity: None,
        source_client_id: None,
        timeout_ms: None,
        action_id: None,
        compat_licensed: false,
        deadline: None,
        pre_dispatch_turns: Default::default(),
        interaction_recheck: None,
        async_write_recheck: None,
        wire_text: None,
    }
}

/// 在独立任务中发起请求（惰性 future 需要被轮询才会真正出帧）。
fn request_in_task(
    conn: &ConnectionHandle,
    req: RpcRequest,
) -> tokio::task::JoinHandle<RpcOutcome> {
    let c = conn.clone();
    tokio::spawn(async move { c.request(req).await })
}

#[tokio::test]
async fn rpc_matches_id_and_method() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    assert_eq!(wait_initialized(&conn).await, "owner-1");

    let t1 = request_in_task(&conn, simple_request("thread-owner-discovery"));
    let t2 = request_in_task(&conn, simple_request("thread-follower-start-turn"));
    // 两帧到达顺序由任务调度决定：按 method 找帧
    let mut r1 = None;
    let mut r2 = None;
    for _ in 0..2 {
        let f = tokio::time::timeout(Duration::from_secs(5), peer.recv())
            .await
            .expect("帧在 5s 内到达");
        if f["method"] == "thread-owner-discovery" && r1.is_none() {
            r1 = Some(f);
        } else {
            r2 = Some(f);
        }
    }
    let r1 = r1.expect("discovery frame");
    let r2 = r2.expect("start-turn frame");
    // f2 的回执带错 method（r1 的）：不得唤醒 f2
    peer.send(&serde_json::json!({
        "type": "response",
        "requestId": r2["requestId"],
        "resultType": "success",
        "method": "thread-owner-discovery",
        "result": {}
    }))
    .await;
    // 正确回 r1（带 handledByClientId）
    peer.send(&serde_json::json!({
        "type": "response",
        "requestId": r1["requestId"],
        "resultType": "success",
        "method": "thread-owner-discovery",
        "handledByClientId": "owner-1",
        "result": { "supportsUntrustedAppInput": true }
    }))
    .await;
    let o1 = tokio::time::timeout(Duration::from_secs(5), t1)
        .await
        .expect("t1 in time")
        .expect("task ok");
    assert_eq!(o1.delivery, Delivery::Accepted);
    assert_eq!(
        o1.result.unwrap()["supportsUntrustedAppInput"],
        serde_json::json!(true)
    );
    // f2 的迟到正确回执（补发）：此刻才完成
    peer.send(&serde_json::json!({
        "type": "response",
        "requestId": r2["requestId"],
        "resultType": "success",
        "method": "thread-follower-start-turn",
        "result": { "turn": { "id": "t1" } }
    }))
    .await;
    let o2 = tokio::time::timeout(Duration::from_secs(5), t2)
        .await
        .expect("t2 in time")
        .expect("task ok");
    assert_eq!(o2.delivery, Delivery::Accepted);
    conn.shutdown().await;
}

#[tokio::test]
async fn partial_write_is_unknown() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let req = RpcRequest {
        mutating: true,
        ..simple_request("thread-follower-start-turn")
    };
    let task = request_in_task(&conn, req);
    let frame = peer.recv().await;
    // 收到写请求后立即断线（不回执）→ 未知投递
    assert_eq!(frame["method"], "thread-follower-start-turn");
    peer.close();
    let outcome = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("outcome within 5s")
        .expect("task ok");
    assert_eq!(outcome.delivery, Delivery::UnknownDelivery);
    assert!(conn.is_closed());
}

#[tokio::test]
async fn half_frame_then_eof_is_unknown() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;
    let task = request_in_task(&conn, simple_request("thread-owner-discovery"));
    let _frame = peer.recv().await;
    // 模拟对端回了半帧后断线：请求方结果必须未知（不是 NotSent）
    let echo = encode_frame(&serde_json::json!({"half": true})).unwrap();
    peer.send_raw(&echo[..3]).await;
    peer.close();
    let outcome = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("outcome")
        .expect("task ok");
    assert_eq!(outcome.delivery, Delivery::UnknownDelivery);
}

#[tokio::test]
async fn discovery_is_answered_while_write_waits() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    // 发起一个慢 RPC（对端不回执；任务保持在飞）
    let slow = request_in_task(&conn, simple_request("thread-owner-discovery"));
    let frame = peer.recv().await;
    // Desktop 发来 discovery 询问：必须立即回 canHandle:false，不被慢 RPC 堵住
    peer.send(&serde_json::json!({
        "type": "client-discovery-request",
        "requestId": 7,
        "request": { "method": "thread-owner-discovery", "params": {} }
    }))
    .await;
    let reply = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let f = peer.recv().await;
            if f["type"] == "client-discovery-response" {
                return f;
            }
        }
    })
    .await
    .expect("discovery reply within 2s");
    assert_eq!(reply["requestId"], 7);
    assert_eq!(reply["response"]["canHandle"], serde_json::json!(false));
    // 慢 RPC 仍在等待（随后回执完成）
    peer.send(&serde_json::json!({
        "type": "response",
        "requestId": frame["requestId"],
        "resultType": "success",
        "method": "thread-owner-discovery",
        "result": {}
    }))
    .await;
    let outcome = tokio::time::timeout(Duration::from_secs(5), slow)
        .await
        .expect("slow in time")
        .expect("task ok");
    assert_eq!(outcome.delivery, Delivery::Accepted);
    conn.shutdown().await;
}

#[tokio::test]
async fn stale_epoch_or_invalid_owner_is_not_sent_without_write() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    // 连接 epoch=1；lease 记录在 epoch=2 → 直接零投递
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let mut lease = multi_agents_manager_lib::services::codex_desktop_ipc::types::OwnerLease {
        key: multi_agents_manager_lib::services::codex_desktop_ipc::types::ThreadKey {
            host_id: "local".into(),
            thread_id: "t1".into(),
        },
        client_id: "owner-1".into(),
        epoch: 2, // ≠ 连接 epoch
        generation: 1,
    };
    let req = RpcRequest {
        target: Some(lease.clone()),
        ..simple_request("thread-follower-start-turn")
    };
    let outcome = conn.request(req).await;
    assert_eq!(outcome.delivery, Delivery::NotSent);
    assert_eq!(outcome.reason_code.as_deref(), Some("stale_epoch"));

    // validity 已失活 → 零投递
    let (vt, vr) = tokio::sync::watch::channel(false);
    lease.epoch = 1;
    let req = RpcRequest {
        target: Some(lease),
        validity: Some(vr),
        ..simple_request("thread-follower-start-turn")
    };
    let outcome = conn.request(req).await;
    assert_eq!(outcome.delivery, Delivery::NotSent);
    assert_eq!(outcome.reason_code.as_deref(), Some("owner_invalid"));
    let _ = vt; // 保持 sender 存活至断言结束

    // 对端没有收到任何 mutating 帧
    let drain = tokio::time::timeout(Duration::from_millis(200), peer.recv()).await;
    assert!(drain.is_err(), "不应有帧写出");
    conn.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn timeout_is_unknown() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;
    let task = request_in_task(&conn, simple_request("thread-owner-discovery"));
    let _frame = peer.recv().await; // 对端永不回执
                                    // 虚拟时间推进到超时
    let outcome = tokio::time::timeout(RPC_TIMEOUT + Duration::from_secs(1), task)
        .await
        .expect("virtual time fires")
        .expect("task ok");
    assert_eq!(outcome.delivery, Delivery::UnknownDelivery);
    assert_eq!(outcome.reason_code.as_deref(), Some("timeout"));
    conn.shutdown().await;
}

#[tokio::test]
async fn pending_capacity_rejects_before_enqueue() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    // 串行播种 64 个在飞 RPC（每个必达对端后再播下一个）→ 在飞表确定性满 64
    let mut flights = Vec::new();
    let mut seen = Vec::new();
    for i in 0..64 {
        flights.push(request_in_task(
            &conn,
            simple_request(&format!("probe-method-{i}")),
        ));
        let frame = tokio::time::timeout(Duration::from_secs(5), peer.recv())
            .await
            .expect("帧应可达");
        seen.push(frame);
    }
    // 第 65 个：入队前拒绝，且不产生第 65 次写入
    let extra = conn.request(simple_request("probe-method-65")).await;
    assert_eq!(extra.delivery, Delivery::NotSent);
    assert_eq!(extra.reason_code.as_deref(), Some("pending_capacity"));
    let no_extra = tokio::time::timeout(Duration::from_millis(300), peer.recv()).await;
    assert!(no_extra.is_err(), "第 65 个请求不应写出");
    // 全部回执后恢复正常
    for frame in &seen {
        peer.send(&serde_json::json!({
            "type": "response",
            "requestId": frame["requestId"],
            "resultType": "success",
            "method": frame["method"],
            "result": {}
        }))
        .await;
    }
    for f in flights {
        let o = tokio::time::timeout(Duration::from_secs(5), f)
            .await
            .expect("flight in time")
            .expect("task ok");
        assert_eq!(o.delivery, Delivery::Accepted);
    }
    conn.shutdown().await;
}

// ---------------- 连接生命周期回归（PR #165 审查三缺陷） ----------------

/// 缺陷1回归：请求先于握手失败进入握手等待 → 对端回 error 后必须**有限时间**
/// 返回 NotSent。原实现挂在 `init.changed()` 上永不唤醒（握手失败路径从不向
/// init 发值、closed 置位不唤醒 watch 等待者），future 自持 handle 泄漏并拖死
/// 下游 router 派发任务；外层 timeout 断言防回归成挂死。
/// 2026-10-20 复审 P1：写前边界快照 = ensure 后的忙态 + 已存在 Turn 集合，
/// 供 adapter 在真正 start-turn 前拒绝「router 判 idle 后转 active」的竞态。
#[tokio::test]
async fn pre_write_snapshot_reports_busy_and_known_turns() {
    let (io, mut peer) = ScriptedPeer::new();
    let adapter = DesktopIpcAdapter::new(
        std::sync::Arc::new(TestConnector::new(test_endpoint("macos", MACOS_BUILD), io)),
        profile_for("macos", MACOS_BUILD).unwrap(),
    );
    let key = tkey("prewrite-thread");

    // idle 快照：不忙，但 Turn 集合已可用（用于旧 Turn 判定）
    let task = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.ensure_thread(&k).await })
    };
    drive_follow(
        &mut peer,
        "prewrite-thread",
        "owner-1",
        snapshot_change(10, vec![], true),
        true,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("ensure in time")
        .expect("join")
        .expect("fresh");
    let (busy, ids) = adapter.pre_write_snapshot(&key);
    assert!(!busy, "idle 快照不忙");
    assert!(!ids.is_empty(), "已存在 Turn 集合可用：{ids:?}");

    // active 增量（同一 owner）：写前快照必须报忙
    let mut sse = adapter.subscribe();
    let active = serde_json::json!({
        "type": "patches", "baseRevision": 10, "revision": 11,
        "patches": [{ "op": "replace", "path": ["threadRuntimeStatus"], "value": { "type": "active" } }]
    });
    peer.send(&state_frame("prewrite-thread", "owner-1", active))
        .await;
    let _ = wait_projection(&mut sse, "prewrite-thread", false, 5).await;
    assert!(adapter.pre_write_snapshot(&key).0, "active 时必须报忙");
}

#[tokio::test]
async fn followup_latest_terminal_turn_never_skips_actual_newer_unknown() {
    for latest_status in ["inProgress", "futureUnknown"] {
        let (io, mut peer) = ScriptedPeer::new();
        let adapter = DesktopIpcAdapter::new(
            std::sync::Arc::new(TestConnector::new(test_endpoint("macos", MACOS_BUILD), io)),
            profile_for("macos", MACOS_BUILD).unwrap(),
        );
        let key = tkey("followup-latest-turn");
        let task = {
            let adapter = adapter.clone();
            let key = key.clone();
            tokio::spawn(async move { adapter.ensure_thread(&key).await })
        };
        let snapshot = serde_json::json!({
            "type": "snapshot", "revision": 10,
            "conversationState": {
                "turns": [], "requests": [], "threadRuntimeStatus": {"type": "idle"},
                "turnHistory": codex_fixture::canonical_turn_history(
                    serde_json::json!({
                        "t-old": {"id":"t-old","type":"turn","status":"completed","items":["u-old"]},
                        "u-old": {"id":"u-old","type":"user_message","text":"older success"},
                        "t-latest": {"id":"t-latest","type":"turn","status":latest_status,"items":["u-latest"]},
                        "u-latest": {"id":"u-latest","type":"user_message","text":"actual predecessor"}
                    }),
                    serde_json::json!(["t-old", "t-latest"])
                )
            }
        });
        drive_follow(&mut peer, "followup-latest-turn", "owner-1", snapshot, true).await;
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("ensure in time")
            .expect("join")
            .expect("fresh");
        assert_eq!(
            adapter.latest_terminal_turn(&key).as_deref(),
            None,
            "{latest_status}: 不得越过实际最新前序去找 t-old 的 completed"
        );
        adapter.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn request_parked_on_handshake_wakes_when_handshake_fails() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);

    // t=0：请求进入握手等待（此刻 init=None、closed=false、未入队）
    let task = request_in_task(&conn, simple_request("thread-owner-discovery"));
    let init = peer.recv().await;
    assert_eq!(init["method"], "initialize");
    // 对端明确拒绝握手 → initialize_handshake 走失败收尾
    peer.send(&serde_json::json!({
        "type": "response",
        "requestId": init["requestId"],
        "resultType": "error",
        "method": "initialize",
        "error": { "code": "refused", "message": "no" }
    }))
    .await;

    let outcome = tokio::time::timeout(Duration::from_secs(8), task)
        .await
        .expect("握手失败后请求必须被唤醒，不得挂死")
        .expect("task ok");
    assert_eq!(outcome.delivery, Delivery::NotSent);
    assert!(conn.is_closed());
}

/// 缺陷1回归（握手超时路径）：对端收下 initialize 后装聋 → 3s INIT_TIMEOUT
/// 失败收尾 → 等待中的请求必须有限时间返回 NotSent（原实现永久挂起）。
/// 虚拟时钟：start_paused 下运行时空闲时自动推进，无需真实等待 3s。
#[tokio::test(start_paused = true)]
async fn request_parked_on_handshake_wakes_on_init_timeout() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);

    let task = request_in_task(&conn, simple_request("thread-owner-discovery"));
    let init = peer.recv().await;
    assert_eq!(init["method"], "initialize");
    // 对端不回执：虚拟时间自动推进触发 INIT_TIMEOUT（3s）失败收尾

    let outcome = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("握手超时后请求必须被唤醒，不得挂死")
        .expect("task ok");
    assert_eq!(outcome.delivery, Delivery::NotSent);
    assert!(conn.is_closed());
}

/// 缺陷2回归：在飞请求遭遇断线清场时，回执 envelope_id 必须是**原 envelope
/// UUID**（= 写出的 requestId），不得被 "released" 占位串顶替——占位串违反
/// RpcOutcome 契约（envelope_id 恒为本次生成的 UUID）并随持久账本入库。
#[tokio::test]
async fn disconnect_unknown_outcome_keeps_original_envelope_id() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let task = request_in_task(&conn, simple_request("thread-owner-discovery"));
    let frame = peer.recv().await;
    let rid = frame["requestId"]
        .as_str()
        .expect("uuid requestId")
        .to_string();
    // 在飞（帧已写出、回执未达）期间对端断线 → writer 收尾清场
    peer.close();
    let outcome = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("outcome in time")
        .expect("task ok");
    assert_eq!(outcome.delivery, Delivery::UnknownDelivery);
    assert_eq!(
        outcome.envelope_id, rid,
        "断线清场回执必须携带原 envelope UUID"
    );
}

// ---------------- Task 4：Owner Registry / following / 恢复代际（集成） ----------------

/// discovery 响应帧。
fn discovery_response(request_id: &str, owner: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "response",
        "requestId": request_id,
        "resultType": "success",
        "method": "thread-owner-discovery",
        "handledByClientId": owner,
        "result": { "supportsUntrustedAppInput": true }
    })
}

#[tokio::test]
async fn discover_and_follow_declares_and_waits_snapshot() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let owners = OwnerRegistry::default();
    let key = ThreadKey {
        host_id: "local".into(),
        thread_id: "thread-9".into(),
    };
    let task = {
        let c = conn.clone();
        let mut owners = owners;
        let key = key.clone();
        tokio::spawn(async move { discover_and_follow(&c, &mut owners, &key).await })
    };

    // 逐字段断言 discovery params（hostId 放 params；envelope 不发 hostId，version=1 基值）
    let disc = peer.recv().await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    assert_eq!(disc["version"], serde_json::json!(1));
    assert!(disc.get("hostId").is_none(), "envelope 不发 hostId");
    assert_eq!(disc["params"]["hostId"], "local");
    assert_eq!(disc["params"]["conversationId"], "thread-9");
    peer.send(&discovery_response(
        disc["requestId"].as_str().unwrap(),
        "owner-1",
    ))
    .await;

    // following 声明 = broadcast v1，params 带 following:true + hostId
    let follow = peer.recv().await;
    assert_eq!(follow["type"], "broadcast");
    assert_eq!(follow["method"], "thread-stream-following-changed");
    assert_eq!(follow["version"], serde_json::json!(1));
    assert_eq!(follow["params"]["following"], serde_json::json!(true));
    assert_eq!(follow["params"]["conversationId"], "thread-9");
    assert_eq!(follow["params"]["hostId"], "local");

    // 无 following 不允许假装同步完成：snapshot 到达前不返回
    // （此处先回 snapshot，任务随即完成）
    peer.send(&serde_json::json!({
        "type": "broadcast",
        "method": "thread-stream-state-changed",
        "version": 11,
        "sourceClientId": "owner-1",
        "targetClientIds": ["tuvis"],
        "params": {
            "conversationId": "thread-9",
            "hostId": "local",
            "change": { "type": "snapshot", "revision": 1, "conversationState": {} }
        }
    }))
    .await;
    let lease = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("in time")
        .expect("task ok")
        .expect("lease");
    assert_eq!(lease.client_id, "owner-1");
    assert_eq!(lease.key.thread_id, "thread-9");
    assert_eq!(lease.epoch, 1);
    conn.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn no_snapshot_after_following_is_timeout_not_fake_success() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let task = {
        let c = conn.clone();
        tokio::spawn(async move {
            let mut owners = OwnerRegistry::default();
            let key = ThreadKey {
                host_id: "local".into(),
                thread_id: "thread-9".into(),
            };
            discover_and_follow(&c, &mut owners, &key).await
        })
    };
    let disc = peer.recv().await;
    peer.send(&discovery_response(
        disc["requestId"].as_str().unwrap(),
        "owner-1",
    ))
    .await;
    let _follow = peer.recv().await; // 声明后永不回 snapshot
    let result = tokio::time::timeout(RPC_TIMEOUT + Duration::from_secs(1), task)
        .await
        .expect("virtual time fires")
        .expect("task ok");
    assert!(matches!(
        result,
        Err(
            multi_agents_manager_lib::services::codex_desktop_ipc::types::ProtocolError::Timeout(_)
        )
    ));
    conn.shutdown().await;
}

#[tokio::test]
async fn discovery_no_client_found_is_error_not_owner() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let task = {
        let c = conn.clone();
        tokio::spawn(async move {
            let mut owners = OwnerRegistry::default();
            let key = ThreadKey {
                host_id: "local".into(),
                thread_id: "ghost".into(),
            };
            discover_and_follow(&c, &mut owners, &key).await
        })
    };
    let disc = peer.recv().await;
    peer.send(&serde_json::json!({
        "type": "response",
        "requestId": disc["requestId"],
        "resultType": "error",
        "method": "thread-owner-discovery",
        "error": { "code": "no-client-found" }
    }))
    .await;
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("in time")
        .expect("task ok");
    assert!(result.is_err(), "no-client-found 不能伪装成发现成功");
    conn.shutdown().await;
}

/// 死 lease 复查（PR #165 复审 Minor）：registry 已换代到新 epoch 后，旧 epoch 连接
/// 的迟到 discovery 回执会 bind 出 generation=0 的死 lease——`discover_and_follow`
/// 不得把它当成功 Ok 返回，应在 declare 后以 StaleContext 失败（调用方按失败重试）。
#[tokio::test]
async fn discover_and_follow_rejects_dead_lease_from_old_epoch() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let task = {
        let c = conn.clone();
        tokio::spawn(async move {
            let mut owners = OwnerRegistry::default();
            owners.reset(2); // registry 已随新连接（epoch=2）换代：本连接 epoch=1 迟到
            let key = ThreadKey {
                host_id: "local".into(),
                thread_id: "thread-9".into(),
            };
            discover_and_follow(&c, &mut owners, &key).await
        })
    };
    // 旧连接的 discovery 照常得到回执（旧 epoch 迟到回执场景）
    let disc = peer.recv().await;
    peer.send(&discovery_response(
        disc["requestId"].as_str().unwrap(),
        "owner-1",
    ))
    .await;
    let _follow = peer.recv().await; // following 声明照发（wire 已见 true）
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("in time")
        .expect("task ok");
    assert!(
        matches!(
            result,
            Err(multi_agents_manager_lib::services::codex_desktop_ipc::types::ProtocolError::StaleContext(_))
        ),
        "死 lease 必须报错而非 Ok 返回：{result:?}"
    );
    conn.shutdown().await;
}

#[tokio::test]
async fn owner_rebind_invalidates_old_lease_end_to_end() {
    use std::sync::Arc;
    use tokio::sync::Mutex as AsyncMutex;
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let owners = Arc::new(AsyncMutex::new(OwnerRegistry::default()));
    let key = ThreadKey {
        host_id: "local".into(),
        thread_id: "thread-9".into(),
    };
    let follow_once = {
        let c = conn.clone();
        let owners = owners.clone();
        let key = key.clone();
        tokio::spawn(async move {
            let mut g = owners.lock().await;
            discover_and_follow(&c, &mut g, &key).await
        })
    };
    let disc = peer.recv().await;
    peer.send(&discovery_response(
        disc["requestId"].as_str().unwrap(),
        "owner-1",
    ))
    .await;
    let _ = peer.recv().await; // following
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "thread-stream-state-changed", "version": 11,
        "params": { "conversationId": "thread-9", "hostId": "local",
                    "change": { "type": "snapshot", "revision": 1, "conversationState": {} } }
    }))
    .await;
    let lease_a = tokio::time::timeout(Duration::from_secs(5), follow_once)
        .await
        .expect("in time")
        .expect("task ok")
        .expect("lease");

    // owner A → B（Desktop 重启换代语义）：重新 discovery 命中新 owner
    let follow_again = {
        let c = conn.clone();
        let owners = owners.clone();
        let key = key.clone();
        tokio::spawn(async move {
            let mut g = owners.lock().await;
            discover_and_follow(&c, &mut g, &key).await
        })
    };
    let disc2 = peer.recv().await;
    peer.send(&discovery_response(
        disc2["requestId"].as_str().unwrap(),
        "owner-2",
    ))
    .await;
    let _ = peer.recv().await;
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "thread-stream-state-changed", "version": 11,
        "params": { "conversationId": "thread-9", "hostId": "local",
                    "change": { "type": "snapshot", "revision": 2, "conversationState": {} } }
    }))
    .await;
    let lease_b = tokio::time::timeout(Duration::from_secs(5), follow_again)
        .await
        .expect("in time")
        .expect("task ok")
        .expect("lease");

    assert_eq!(lease_b.client_id, "owner-2");
    assert_eq!(
        lease_b.generation,
        lease_a.generation + 1,
        "换代 generation 单调"
    );
    {
        // 旧 lease 在 registry 里已非当前绑定；其真实活性信号为 false
        let g = owners.lock().await;
        assert!(!g.is_current(&lease_a));
        let mut v = g.validity(&lease_a);
        assert!(!*v.borrow_and_update(), "旧 lease validity = false");
    }
    // 旧 lease 的写请求（带真实失活信号）被拒为 NotSent，且不写帧
    let validity = {
        let g = owners.lock().await;
        g.validity(&lease_a)
    };
    let outcome = conn
        .request(RpcRequest {
            method: "thread-follower-start-turn".into(),
            params: serde_json::json!({}),
            version: Some(2),
            target: Some(lease_a.clone()),
            mutating: true,
            validity: Some(validity),
            source_client_id: None,
            timeout_ms: None,
            action_id: None,
            compat_licensed: false,
            deadline: None,
            pre_dispatch_turns: Default::default(),
            interaction_recheck: None,
            async_write_recheck: None,
            wire_text: None,
        })
        .await;
    assert_eq!(outcome.delivery, Delivery::NotSent);
    conn.shutdown().await;
}

// ---------------- Task 6：原生 Start Turn / 两类审批 / 阻塞问答（native_*） ----------------

use multi_agents_manager_lib::services::codex_desktop_ipc::adapter::{
    Connector, DesktopIpcAdapter,
};
use multi_agents_manager_lib::services::codex_desktop_ipc::transport::BoxIo;
use multi_agents_manager_lib::services::codex_desktop_ipc::types::PendingAction;
use std::sync::Mutex as StdMutex;

use std::pin::Pin;

/// 已验证 build（生产 profile 精确匹配键；R3 后能力一律由 resolver 链的 endpoint 派生）。
const MACOS_BUILD: &str = "26.1013.31256";
const WINDOWS_BUILD: &str = "26.1013.3656.0";

fn test_endpoint(
    platform: &str,
    build: &str,
) -> multi_agents_manager_lib::services::codex_desktop_ipc::transport::DesktopEndpoint {
    multi_agents_manager_lib::services::codex_desktop_ipc::transport::DesktopEndpoint {
        platform: platform.into(),
        path: "test-endpoint".into(),
        build: Some(build.into()),
    }
}

/// 测试连接器：endpoint 身份 + 单个 io（R3：连接必须携带 endpoint，能力由
/// 生产 `profile_for(platform, build)` 派生——不注入固定 profile）。
struct TestConnector {
    endpoint: multi_agents_manager_lib::services::codex_desktop_ipc::transport::DesktopEndpoint,
    io: StdMutex<
        Option<Box<dyn multi_agents_manager_lib::services::codex_desktop_ipc::transport::IpcIo>>,
    >,
}

impl TestConnector {
    fn new(
        endpoint: multi_agents_manager_lib::services::codex_desktop_ipc::transport::DesktopEndpoint,
        io: Box<dyn multi_agents_manager_lib::services::codex_desktop_ipc::transport::IpcIo>,
    ) -> Self {
        Self {
            endpoint,
            io: StdMutex::new(Some(io)),
        }
    }
}

impl Connector for TestConnector {
    fn connect_endpoint(
        &self,
    ) -> Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        (
                            BoxIo,
                            multi_agents_manager_lib::services::codex_desktop_ipc::transport::DesktopEndpoint,
                        ),
                        multi_agents_manager_lib::services::codex_desktop_ipc::types::ProtocolError,
                    >,
                > + Send
                + '_,
        >,
    >{
        Box::pin(async move {
            let io = self
                .io
                .lock()
                .expect("lock")
                .take()
                .ok_or_else(|| multi_agents_manager_lib::services::codex_desktop_ipc::types::ProtocolError::Disconnected("no io".into()))?;
            Ok((io, self.endpoint.clone()))
        })
    }
}

/// 建 harness：驱动 ensure_thread 的握手/discovery/following/snapshot，
/// 返回（adapter、peer、快照后的投影）。能力由 endpoint（platform+build）经生产
/// profile 表派生：macos=permissions 开、windows=command/blocking_input 开。
async fn harness_for(
    platform: &str,
    build: &str,
    requests: Vec<serde_json::Value>,
) -> (
    DesktopIpcAdapter,
    ScriptedPeer,
    multi_agents_manager_lib::services::codex_desktop_ipc::types::ThreadProjection,
    ThreadKey,
) {
    let (io, peer) = ScriptedPeer::new();
    let adapter = DesktopIpcAdapter::new(
        std::sync::Arc::new(TestConnector::new(test_endpoint(platform, build), io)),
        // R3 前：构造 profile 即连接期 profile；R3 后：仅为首个连接前的基线，
        // 连接后按 endpoint 重算（同值）。
        profile_for(platform, build).unwrap_or_else(
            multi_agents_manager_lib::services::codex_desktop_ipc::profile::ProtocolProfile::closed,
        ),
    );
    let key = ThreadKey {
        host_id: "local".into(),
        thread_id: "00000000-0000-4000-8000-0000000000m1".into(),
    };
    let task = {
        let a = adapter.clone();
        let key = key.clone();
        tokio::spawn(async move { a.ensure_thread(&key).await })
    };
    let mut peer = peer;
    // 握手
    let init = peer.recv().await;
    assert_eq!(init["method"], "initialize");
    peer.send(&serde_json::json!({
        "type": "response", "requestId": init["requestId"],
        "resultType": "success", "method": "initialize",
        "handledByClientId": "owner-1", "result": { "clientId": "owner-1" }
    }))
    .await;
    // discovery
    let disc = peer.recv().await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    peer.send(&discovery_response(
        disc["requestId"].as_str().unwrap(),
        "owner-1",
    ))
    .await;
    // following
    let follow = peer.recv().await;
    assert_eq!(follow["method"], "thread-stream-following-changed");
    // snapshot（带 pending requests）
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "thread-stream-state-changed", "version": 11,
        "sourceClientId": "owner-1",
        "params": {
            "conversationId": key.thread_id, "hostId": "local",
            "change": {
                "type": "snapshot", "revision": 209,
                "conversationState": {
                    "turns": [], "requests": requests,
                    "threadRuntimeStatus": { "type": "active" },
                    "turnHistory": codex_fixture::canonical_turn_history(serde_json::json!({
                            "t1": { "id": "t1", "type": "turn", "status": "inProgress", "items": ["u1"] },
                            "u1": { "id": "u1", "type": "user_message", "text": "跑测试", "ts": 1 }
                        }), serde_json::json!([{ "entries": ["t1"] }]))
                }
            }
        }
    })).await;
    let projection = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("ensure_thread in time")
        .expect("join")
        .expect("projection");
    (adapter, peer, projection, key)
}

/// macOS 已验证 build harness（permissions 开；command/blocking_input 关）。
async fn harness(
    requests: Vec<serde_json::Value>,
) -> (
    DesktopIpcAdapter,
    ScriptedPeer,
    multi_agents_manager_lib::services::codex_desktop_ipc::types::ThreadProjection,
    ThreadKey,
) {
    harness_for("macos", MACOS_BUILD, requests).await
}

#[tokio::test]
async fn native_start_turn_targets_original_thread() {
    let (adapter, mut peer, _projection, key) = harness(vec![]).await;
    let client_message_id =
        multi_agents_manager_lib::services::codex_desktop_ipc::types::new_uuid();
    let task = {
        let a = adapter.clone();
        let key = key.clone();
        let cmid = client_message_id.clone();
        tokio::spawn(async move { a.start_turn(&key, "act-1", "帮我跑测试", &cmid).await })
    };
    let frame = peer.recv().await;
    // 逐字段断言：start-turn v2、target=当前 owner、会话自洽、无任何覆盖字段
    assert_eq!(frame["method"], "thread-follower-start-turn");
    assert_eq!(frame["version"], serde_json::json!(2));
    assert_eq!(frame["targetClientId"], "owner-1");
    assert_eq!(frame["params"]["conversationId"], key.thread_id);
    let req = &frame["params"]["turnStart"]["request"];
    assert_eq!(
        req["threadId"], key.thread_id,
        "turnStart.request.threadId == conversationId"
    );
    assert_eq!(req["input"][0]["type"], "text");
    assert_eq!(req["input"][0]["text"], "帮我跑测试");
    assert_eq!(req["input"][0]["text_elements"], serde_json::json!([]));
    assert_eq!(req["clientUserMessageId"], client_message_id);
    assert_eq!(
        frame["params"]["turnStart"]["context"],
        serde_json::json!({}),
        "context 空对象"
    );
    // 严格键集：无 model / 权限 / collaboration 覆盖
    let req_keys: Vec<String> = req.as_object().unwrap().keys().cloned().collect();
    assert_eq!(req_keys, vec!["threadId", "input", "clientUserMessageId"]);
    let ts_keys: Vec<String> = frame["params"]["turnStart"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(ts_keys, vec!["request", "context"]);
    peer.send(&serde_json::json!({
        "type": "response", "requestId": frame["requestId"],
        "resultType": "success", "method": "thread-follower-start-turn",
        "handledByClientId": "owner-1",
        "result": { "turn": { "id": "turn-9", "status": "inProgress" } }
    }))
    .await;
    let outcome = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(outcome.delivery, Delivery::Accepted);
    adapter.shutdown().await;
}

#[tokio::test]
async fn native_command_approval_uses_decision_wire() {
    // R3 后能力由生产 profile 派生：command 已验证 = Windows build（permissions 未验证）
    let (adapter, mut peer, projection, key) = harness_for(
        "windows",
        WINDOWS_BUILD,
        vec![serde_json::json!({
            "id": 18, "method": "item/commandExecution/requestApproval",
            "params": { "command": "pnpm test", "cwd": "/w", "reason": "r" }
        })],
    )
    .await;
    let cmd_key = projection
        .pending
        .iter()
        .find(|p| p.kind == multi_agents_manager_lib::services::codex_desktop_ipc::types::PendingKind::CommandApproval)
        .expect("command pending")
        .clone();

    // command approve：thread-follower-command-approval-decision + decision:"accept"
    let t = {
        let a = adapter.clone();
        let key = key.clone();
        let rk = cmd_key.request_key.clone();
        let tk = cmd_key.context_token.clone();
        tokio::spawn(async move {
            a.respond(&key, &rk, &tk, PendingAction::Approve, "act-test")
                .await
        })
    };
    let frame = peer.recv().await;
    assert_eq!(frame["method"], "thread-follower-command-approval-decision");
    assert_eq!(frame["version"], serde_json::json!(1));
    assert_eq!(
        frame["params"]["requestId"],
        serde_json::json!(18),
        "整数 id 无损"
    );
    assert_eq!(frame["params"]["decision"], "accept");
    assert!(
        frame["params"].get("permissions").is_none(),
        "command 变体绝不带 permissions"
    );
    assert!(
        frame["params"].get("response").is_none(),
        "command 变体绝不用 permissions 回执形态"
    );
    peer.send(&serde_json::json!({
        "type": "response", "requestId": frame["requestId"],
        "resultType": "success", "method": "thread-follower-command-approval-decision",
        "result": { "ok": true }
    }))
    .await;
    let o = tokio::time::timeout(Duration::from_secs(5), t)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(o.delivery, Delivery::Accepted);
    adapter.shutdown().await;
}

/// #172/T7：**文件变更审批**走自己的 decision 方法（不是 command 那个），
/// 证据档（shipped build）下决策词是 `accept` / `decline`。
#[tokio::test]
async fn native_file_change_approval_uses_file_decision_wire() {
    let (adapter, mut peer, projection, key) = harness_for(
        "windows",
        WINDOWS_BUILD,
        vec![serde_json::json!({
            "id": 21, "method": "item/fileChange/requestApproval",
            "params": {
                "cwd": "/w", "reason": "r",
                "changes": [{"path": "a.rs", "kind": "update"}]
            }
        })],
    )
    .await;
    let file_key = projection
        .pending
        .iter()
        .find(|p| {
            p.kind
                == multi_agents_manager_lib::services::codex_desktop_ipc::types::PendingKind::FileChangeApproval
        })
        .expect("file change pending")
        .clone();
    assert_eq!(
        file_key.allowed_decisions,
        vec!["accept", "decline"],
        "证据档：文件审批也给 accept/decline（老行为保留 decline）"
    );

    let t = {
        let a = adapter.clone();
        let key = key.clone();
        let rk = file_key.request_key.clone();
        let tk = file_key.context_token.clone();
        tokio::spawn(async move {
            a.respond(&key, &rk, &tk, PendingAction::Reject, "act-test")
                .await
        })
    };
    let frame = peer.recv().await;
    assert_eq!(
        frame["method"], "thread-follower-file-approval-decision",
        "文件审批必须用自己的 decision 方法"
    );
    assert_eq!(frame["version"], serde_json::json!(1));
    assert_eq!(frame["params"]["requestId"], serde_json::json!(21));
    assert_eq!(
        frame["params"]["decision"], "decline",
        "证据档的拒绝 = decline（回合继续）"
    );
    assert!(frame["params"].get("permissions").is_none());
    peer.send(&serde_json::json!({
        "type": "response", "requestId": frame["requestId"],
        "resultType": "success", "method": "thread-follower-file-approval-decision",
        "result": { "ok": true }
    }))
    .await;
    let o = tokio::time::timeout(Duration::from_secs(5), t)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(o.delivery, Delivery::Accepted);
    adapter.shutdown().await;
}

/// #172/T7：**未知 build**（无真机审批证据）在有 schema 证据时用 `cancel`（终止本轮），
/// 没有 schema 证据时拒绝派发（零帧）——两张卡的行为差一个「是否可应答」。
#[tokio::test]
async fn unknown_build_approval_policy_requires_schema_evidence() {
    use multi_agents_manager_lib::services::codex_desktop_ipc::probe::schema_probe::SchemaEvidence;
    use multi_agents_manager_lib::services::codex_desktop_ipc::profile::ProtocolProfile;

    let adapter = DesktopIpcAdapter::new(
        std::sync::Arc::new(FailingConnector::new()),
        ProtocolProfile::unverified("windows", "26.9999.0"),
    );
    // 无 schema 证据：不开放（卡片「到桌面处理」）
    assert!(
        adapter.approval_policy().is_empty(),
        "未知 build 未取证时不得开放审批决策"
    );
    // 注入真机同形的 schema 证据（accept + cancel）
    adapter.set_schema_evidence(Some(SchemaEvidence {
        fingerprint: "test".into(),
        command_decisions: vec![
            "accept".into(),
            "acceptForSession".into(),
            "decline".into(),
            "cancel".into(),
        ],
        file_decisions: vec!["accept".into(), "cancel".into()],
    }));
    let policy = adapter.approval_policy();
    use multi_agents_manager_lib::services::codex_desktop_ipc::types::PendingKind;
    assert_eq!(
        policy.for_kind(PendingKind::CommandApproval),
        ["accept", "cancel"],
        "schema 档只开 accept + cancel（不含 decline）"
    );
    assert_eq!(
        policy.for_kind(PendingKind::FileChangeApproval),
        ["accept", "cancel"]
    );
    assert!(policy.for_kind(PendingKind::PermissionsApproval).is_empty());
}

#[tokio::test]
async fn native_permissions_approval_echoes_saved_permissions() {
    // R3 后能力由生产 profile 派生：permissions 已验证 = macOS build（command 未验证）
    let (adapter, mut peer, projection, key) = harness_for(
        "macos",
        MACOS_BUILD,
        vec![serde_json::json!({
            "id": 12, "method": "item/permissions/requestApproval",
            "params": { "cwd": "/tmp/x", "permissions": {
                "network": serde_json::Value::Null,
                "fileSystem": { "read": serde_json::Value::Null, "write": ["/tmp/x"], "entries": [] }
            } }
        })],
    )
    .await;
    let perm_key = projection
        .pending
        .iter()
        .find(|p| p.kind == multi_agents_manager_lib::services::codex_desktop_ipc::types::PendingKind::PermissionsApproval)
        .expect("permissions pending")
        .clone();

    // permissions approve：回显服务端保存的原 permissions + scope=turn
    let t = {
        let a = adapter.clone();
        let key = key.clone();
        let rk = perm_key.request_key.clone();
        let tk = perm_key.context_token.clone();
        tokio::spawn(async move {
            a.respond(&key, &rk, &tk, PendingAction::Approve, "act-test")
                .await
        })
    };
    let frame = peer.recv().await;
    assert_eq!(
        frame["method"],
        "thread-follower-permissions-request-approval-response"
    );
    assert_eq!(frame["params"]["requestId"], serde_json::json!(12));
    assert!(
        frame["params"].get("decision").is_none(),
        "permissions 变体不用 decision 词"
    );
    let resp = &frame["params"]["response"];
    assert_eq!(resp["scope"], "turn");
    assert_eq!(
        resp["permissions"],
        serde_json::json!({
            "network": serde_json::Value::Null,
            "fileSystem": { "read": serde_json::Value::Null, "write": ["/tmp/x"], "entries": [] }
        }),
        "原 permissions 对象回显"
    );
    peer.send(&serde_json::json!({
        "type": "response", "requestId": frame["requestId"],
        "resultType": "success", "method": "thread-follower-permissions-request-approval-response",
        "result": { "ok": true }
    }))
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(5), t)
        .await
        .expect("in time")
        .expect("join");

    // permissions reject：permissions = {}
    let t = {
        let a = adapter.clone();
        let key = key.clone();
        let rk = perm_key.request_key.clone();
        let tk = perm_key.context_token.clone();
        tokio::spawn(async move {
            a.respond(&key, &rk, &tk, PendingAction::Reject, "act-test")
                .await
        })
    };
    let frame = peer.recv().await;
    assert_eq!(
        frame["params"]["response"]["permissions"],
        serde_json::json!({})
    );
    assert_eq!(frame["params"]["response"]["scope"], "turn");
    peer.send(&serde_json::json!({
        "type": "response", "requestId": frame["requestId"],
        "resultType": "success", "method": "thread-follower-permissions-request-approval-response",
        "result": { "ok": true }
    }))
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(5), t)
        .await
        .expect("in time")
        .expect("join");
    adapter.shutdown().await;
}

#[tokio::test]
async fn native_answer_binds_current_pending() {
    // user-input 夹具：q-1（isOther）+ q-2（isSecret）
    let ui: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/tests/fixtures/codex-desktop-ipc/user-input.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .expect("fixture json");
    // R3 后能力由生产 profile 派生：blocking_input 已验证 = Windows build
    let (adapter, mut peer, projection, key) =
        harness_for("windows", WINDOWS_BUILD, vec![ui]).await;
    let pending = projection
        .pending
        .iter()
        .find(|p| p.kind == multi_agents_manager_lib::services::codex_desktop_ipc::types::PendingKind::UserInput)
        .expect("user input pending")
        .clone();

    // 未知 qid → 拒绝且零投递
    let bad = PendingAction::Answer(
        [
            ("q-1", vec!["alpha".to_string()]),
            ("q-ghost", vec!["x".to_string()]),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect(),
    );
    let o = adapter
        .respond(
            &key,
            &pending.request_key,
            &pending.context_token,
            bad,
            "act-test",
        )
        .await;
    assert_eq!(o.delivery, Delivery::NotSent);
    assert_eq!(o.reason_code.as_deref(), Some("answers_mismatch"));

    // 漏答 → 拒绝
    let missing = PendingAction::Answer(
        [("q-1", vec!["alpha".to_string()])]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    );
    let o = adapter
        .respond(
            &key,
            &pending.request_key,
            &pending.context_token,
            missing,
            "act-test",
        )
        .await;
    assert_eq!(o.delivery, Delivery::NotSent);

    // token 错 → 拒绝（过期卡）
    let ok_answer = PendingAction::Answer(
        [
            ("q-1", vec!["alpha".to_string()]),
            ("q-2", vec!["口令".to_string()]),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect(),
    );
    let o = adapter
        .respond(
            &key,
            &pending.request_key,
            "wrong-token",
            ok_answer.clone(),
            "act-test",
        )
        .await;
    assert_eq!(o.delivery, Delivery::NotSent);
    assert_eq!(o.reason_code.as_deref(), Some("stale_context"));
    let no_frame = tokio::time::timeout(Duration::from_millis(200), peer.recv()).await;
    assert!(no_frame.is_err(), "被拒动作不得写出帧");

    // 正确作答：原 qid 映射、isSecret 在 wire 上出现但不回显于错误/日志
    let t = {
        let a = adapter.clone();
        let key = key.clone();
        let rk = pending.request_key.clone();
        let tk = pending.context_token.clone();
        let ans = ok_answer.clone();
        tokio::spawn(async move { a.respond(&key, &rk, &tk, ans, "act-test").await })
    };
    let frame = peer.recv().await;
    assert_eq!(frame["method"], "thread-follower-submit-user-input");
    assert_eq!(frame["version"], serde_json::json!(1));
    assert_eq!(
        frame["params"]["requestId"],
        serde_json::json!("req-str-9007199254740993"),
        "字符串 id 无损"
    );
    assert_eq!(
        frame["params"]["response"]["answers"],
        serde_json::json!({
            "q-1": { "answers": ["alpha"] },
            "q-2": { "answers": ["口令"] }
        })
    );
    peer.send(&serde_json::json!({
        "type": "response", "requestId": frame["requestId"],
        "resultType": "success", "method": "thread-follower-submit-user-input",
        "result": { "ok": true }
    }))
    .await;
    let o = tokio::time::timeout(Duration::from_secs(5), t)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(o.delivery, Delivery::Accepted);
    adapter.shutdown().await;
}

#[tokio::test]
async fn native_is_other_false_rejects_free_text() {
    let req = serde_json::json!({
        "id": "req-fixed", "method": "item/tool/requestUserInput",
        "params": { "isBlocking": true, "questions": [
            { "id": "q1", "header": "h", "question": "?", "isOther": false, "isSecret": false,
              "options": [ { "label": "alpha", "description": "" } ] }
        ]}
    });
    // R3 后能力由生产 profile 派生：blocking_input 已验证 = Windows build
    let (adapter, mut peer, projection, key) =
        harness_for("windows", WINDOWS_BUILD, vec![req]).await;
    let pending = projection.pending[0].clone();
    // isOther=false：自由文本拒绝
    let free_text = PendingAction::Answer(
        [("q1", vec!["自拟答案".to_string()])]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    );
    let o = adapter
        .respond(
            &key,
            &pending.request_key,
            &pending.context_token,
            free_text,
            "act-test",
        )
        .await;
    assert_eq!(o.delivery, Delivery::NotSent);
    assert_eq!(o.reason_code.as_deref(), Some("answer_not_option"));
    // 选项 label 接受
    let t = {
        let a = adapter.clone();
        let key = key.clone();
        let rk = pending.request_key.clone();
        let tk = pending.context_token.clone();
        tokio::spawn(async move {
            a.respond(
                &key,
                &rk,
                &tk,
                PendingAction::Answer(
                    [("q1", vec!["alpha".to_string()])]
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), v))
                        .collect(),
                ),
                "act-test",
            )
            .await
        })
    };
    let frame = peer.recv().await;
    peer.send(&serde_json::json!({
        "type": "response", "requestId": frame["requestId"],
        "resultType": "success", "method": "thread-follower-submit-user-input",
        "result": { "ok": true }
    }))
    .await;
    let o = tokio::time::timeout(Duration::from_secs(5), t)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(o.delivery, Delivery::Accepted);
    adapter.shutdown().await;
}

#[tokio::test]
async fn native_capability_gated_and_unsupported_requests_never_send() {
    // macOS 生产 profile（endpoint 派生）：blocking_input=false → user-input 可见但不可答
    let req = serde_json::json!({
        "id": 7, "method": "item/tool/requestUserInput",
        "params": { "isBlocking": true, "questions": [
            { "id": "q1", "header": "h", "question": "?", "isOther": true, "isSecret": false, "options": [] }
        ]}
    });
    let (adapter, mut peer, projection, key) = harness(vec![req]).await;
    let pending = &projection.pending[0];
    assert_eq!(
        pending.kind,
        multi_agents_manager_lib::services::codex_desktop_ipc::types::PendingKind::UserInput
    );
    assert!(!pending.actionable, "能力未验证 → 不可操作");
    // T04 语义细化（明确更新，非删测凑绿）：阻塞问答的可操作性改由**逐操作有效
    // 策略**给出——该方法已知但当前无证据（无 shipped 位、无契约匹配、无真实成功）
    // → `operation_no_evidence`。旧的笼统 `capability_unverified` 不再用于阻塞问答
    // （它仍用于其他能力门的既有路径）。零写出语义不变。
    assert_eq!(
        pending.disabled_reason_code.as_deref(),
        Some("operation_no_evidence")
    );
    let o = adapter
        .respond(
            &key,
            &pending.request_key,
            &pending.context_token,
            PendingAction::Answer(
                [("q1", vec!["x".to_string()])]
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect(),
            ),
            "act-test",
        )
        .await;
    assert_eq!(o.delivery, Delivery::NotSent);
    // T04：投递面 reason_code 与投影同源（逐操作机器码），仍是零写出。
    assert_eq!(o.reason_code.as_deref(), Some("operation_no_evidence"));
    let no_frame = tokio::time::timeout(Duration::from_millis(200), peer.recv()).await;
    assert!(no_frame.is_err(), "能力门拒绝不得写出帧");

    // 未知 method：Unsupported 卡
    let o = adapter
        .respond(&key, "n:1", "t", PendingAction::Approve, "act-test")
        .await;
    assert_eq!(o.delivery, Delivery::NotSent);
    assert_eq!(
        o.reason_code.as_deref(),
        Some("stale_context"),
        "未知 request 无卡可答"
    );
    adapter.shutdown().await;
}

// ================= R1–R5 返工回归（2026-10-17 审计；TDD 先红后绿） =================

use multi_agents_manager_lib::services::codex_desktop_ipc::transport::EndpointResolver;
use multi_agents_manager_lib::services::codex_desktop_ipc::types::ProtocolError;
use tokio::sync::broadcast;

fn tkey(id: &str) -> ThreadKey {
    ThreadKey {
        host_id: "local".into(),
        thread_id: id.into(),
    }
}

/// permissions 审批 pending（整数 id 12；macos verified build 下 actionable）。
fn permissions_request() -> serde_json::Value {
    serde_json::json!({
        "id": 12, "method": "item/permissions/requestApproval",
        "params": { "cwd": "/tmp/x", "permissions": {
            "network": serde_json::Value::Null,
            "fileSystem": { "read": serde_json::Value::Null, "write": ["/tmp/x"], "entries": [] }
        } }
    })
}

/// 标准 snapshot change（单条用户消息 + idle runtime；可带 pending / 历史完整性）。
fn snapshot_change(
    rev: u64,
    requests: Vec<serde_json::Value>,
    history_complete: bool,
) -> serde_json::Value {
    // 2026-10-18 形态适配：isComplete 在 **history 层**（真机金样），实体走
    // canonical 真实形态（合成键 + turnId 字段 + 内联 camelCase items）
    let mut change = serde_json::json!({
        "type": "snapshot", "revision": rev,
        "conversationState": {
            "turns": [], "requests": requests,
            "threadRuntimeStatus": { "type": "idle" },
            "turnHistory": codex_fixture::canonical_turn_history(
                serde_json::json!({
                    "t1": { "id": "t1", "type": "turn", "status": "completed", "items": ["u1"] },
                    "u1": { "id": "u1", "type": "user_message", "text": "hello", "ts": 1 }
                }),
                serde_json::json!(["t1"])
            )
        }
    });
    if !history_complete {
        change["conversationState"]["turnHistory"]["history"]["isComplete"] =
            serde_json::json!(false);
    }
    change
}

fn state_frame(thread_id: &str, source: &str, change: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "type": "broadcast", "method": "thread-stream-state-changed", "version": 11,
        "sourceClientId": source, "targetClientIds": ["tuvis"],
        "params": { "conversationId": thread_id, "hostId": "local", "change": change }
    })
}

/// 限时收帧（防测试悬挂）。
async fn recv_frame(peer: &mut ScriptedPeer, secs: u64) -> serde_json::Value {
    tokio::time::timeout(Duration::from_secs(secs), peer.recv())
        .await
        .expect("帧超时")
}

/// 驱动一次完整 follow（可含 init），并在 following 声明后下发 snapshot。
/// 严格按 discovery→following 顺序（测试自身无并发帧时使用）。
async fn drive_follow(
    peer: &mut ScriptedPeer,
    thread_id: &str,
    owner: &str,
    snapshot: serde_json::Value,
    with_init: bool,
) {
    drive_follow_collecting(peer, thread_id, owner, snapshot, with_init).await;
}

/// 宽容版 follow 驱动：按 method 分拣帧，混入的无关请求帧（如并发 respond）原样
/// 返回给调用方处置；following 声明后下发 snapshot。
async fn drive_follow_collecting(
    peer: &mut ScriptedPeer,
    thread_id: &str,
    owner: &str,
    snapshot: serde_json::Value,
    with_init: bool,
) -> Vec<serde_json::Value> {
    let mut others = Vec::new();
    if with_init {
        let init = recv_frame(peer, 10).await;
        assert_eq!(init["method"], "initialize");
        peer.send(&serde_json::json!({
            "type": "response", "requestId": init["requestId"],
            "resultType": "success", "method": "initialize",
            "handledByClientId": owner, "result": { "clientId": owner }
        }))
        .await;
    }
    loop {
        let frame = recv_frame(peer, 10).await;
        match frame["method"].as_str().unwrap_or("") {
            "thread-owner-discovery" => {
                assert_eq!(frame["params"]["conversationId"], thread_id);
                peer.send(&discovery_response(
                    frame["requestId"].as_str().unwrap(),
                    owner,
                ))
                .await;
            }
            "thread-stream-following-changed" => {
                assert_eq!(frame["params"]["conversationId"], thread_id);
                break;
            }
            _ => others.push(frame),
        }
    }
    peer.send(&state_frame(thread_id, owner, snapshot)).await;
    others
}

/// 等**多个** thread 各自的下一个投影（收集式：非目标帧缓存复用，不丢弃——
/// 双线程失效测试的帧到达顺序随机，逐个过滤会吞掉另一线程的帧，满载下
/// ~50% 假红；R9 复审 P3-1）
async fn wait_projections_multi(
    rx: &mut tokio::sync::broadcast::Receiver<
        multi_agents_manager_lib::services::codex_desktop_ipc::types::ThreadProjection,
    >,
    thread_ids: &[&str],
    stale_only: bool,
    secs: u64,
) -> std::collections::HashMap<
    String,
    multi_agents_manager_lib::services::codex_desktop_ipc::types::ThreadProjection,
> {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    let mut got = std::collections::HashMap::new();
    let mut skipped: Vec<
        multi_agents_manager_lib::services::codex_desktop_ipc::types::ThreadProjection,
    > = Vec::new();
    while got.len() < thread_ids.len() {
        assert!(
            std::time::Instant::now() < deadline,
            "等待 threads {thread_ids:?} 投影超时（已得 {:?}）",
            got.keys().collect::<Vec<_>>()
        );
        let p = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
        let Ok(Ok(p)) = p else { continue };
        if stale_only && !p.stale {
            continue;
        }
        if thread_ids.contains(&p.thread_id.as_str()) {
            got.insert(p.thread_id.clone(), p);
        } else {
            skipped.push(p); // 非目标帧保留回灌，不吞
        }
    }
    got
}

/// 等 SSE 里某 thread 的下一个投影（可选 stale 过滤）。
async fn wait_projection(
    rx: &mut broadcast::Receiver<
        multi_agents_manager_lib::services::codex_desktop_ipc::types::ThreadProjection,
    >,
    thread_id: &str,
    stale_only: bool,
    secs: u64,
) -> multi_agents_manager_lib::services::codex_desktop_ipc::types::ThreadProjection {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "等待 thread {thread_id} 投影超时"
        );
        let p = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
        let Ok(Ok(p)) = p else { continue };
        if p.thread_id == thread_id && (!stale_only || p.stale) {
            return p;
        }
    }
}

/// 轮询直到镜像推进到目标 revision（projection 只读，不触发连接）。
async fn wait_revision(
    adapter: &DesktopIpcAdapter,
    key: &ThreadKey,
    rev: u64,
) -> multi_agents_manager_lib::services::codex_desktop_ipc::types::ThreadProjection {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let p = adapter.projection(key).await;
        if p.revision == Some(rev) {
            return p;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "等待 revision {rev} 超时（当前 {:?}）",
            p.revision
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 帧断言：对端（超时）无新帧。
async fn assert_no_frame(peer: &mut ScriptedPeer, ms: u64) {
    let got = tokio::time::timeout(Duration::from_millis(ms), peer.recv()).await;
    assert!(
        got.is_err(),
        "不应有新帧：{:?}",
        got.ok().map(|f| f["method"].clone())
    );
}

/// R3 resolver 链：endpoint 由 resolver 产（生产 profile_for 消费 build），io 由脚本队列供。
struct FakeResolver(std::sync::Mutex<FakeEndpointState>);

enum FakeEndpointState {
    Absent,
    Endpoint(multi_agents_manager_lib::services::codex_desktop_ipc::transport::DesktopEndpoint),
}

impl FakeResolver {
    fn absent() -> Self {
        Self(std::sync::Mutex::new(FakeEndpointState::Absent))
    }
    fn set_endpoint(
        &self,
        ep: multi_agents_manager_lib::services::codex_desktop_ipc::transport::DesktopEndpoint,
    ) {
        *self.0.lock().expect("lock") = FakeEndpointState::Endpoint(ep);
    }
    /// F4（2026-10-17 复审）：恢复轮失败注入（Desktop 缺席语义）。
    fn set_absent(&self) {
        *self.0.lock().expect("lock") = FakeEndpointState::Absent;
    }
}

impl EndpointResolver for FakeResolver {
    fn resolve(
        &self,
    ) -> Result<
        multi_agents_manager_lib::services::codex_desktop_ipc::transport::DesktopEndpoint,
        ProtocolError,
    > {
        match &*self.0.lock().expect("lock") {
            FakeEndpointState::Absent => Err(ProtocolError::Disconnected(
                "desktop endpoint absent".into(),
            )),
            FakeEndpointState::Endpoint(ep) => Ok(ep.clone()),
        }
    }
}

/// 脚本连接器：每次连接 = resolver.resolve() + 弹出一个预排队的 io（R3 测试 6 用）。
struct ScriptedConnector {
    resolver: std::sync::Arc<FakeResolver>,
    ios: StdMutex<std::collections::VecDeque<BoxIo>>,
}

impl Connector for ScriptedConnector {
    fn connect_endpoint(
        &self,
    ) -> Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<(BoxIo, multi_agents_manager_lib::services::codex_desktop_ipc::transport::DesktopEndpoint), ProtocolError>,
                > + Send
                + '_,
        >,
    >{
        Box::pin(async move {
            let endpoint = self.resolver.resolve()?;
            let io = self
                .ios
                .lock()
                .expect("lock")
                .pop_front()
                .ok_or_else(|| ProtocolError::Disconnected("no scripted io".into()))?;
            Ok((io, endpoint))
        })
    }
}

#[tokio::test]
async fn revision_gap_republishes_stale_and_refollows() {
    let (io, mut peer) = ScriptedPeer::new();
    let adapter = DesktopIpcAdapter::new(
        std::sync::Arc::new(TestConnector::new(test_endpoint("macos", MACOS_BUILD), io)),
        profile_for("macos", MACOS_BUILD).unwrap(),
    );
    let key = tkey("gap-thread");
    let mut sse = adapter.subscribe();
    let task = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.ensure_thread(&k).await })
    };
    drive_follow(
        &mut peer,
        "gap-thread",
        "owner-1",
        snapshot_change(209, vec![permissions_request()], true),
        true,
    )
    .await;
    let proj = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("ensure in time")
        .expect("join")
        .expect("fresh");
    assert!(!proj.stale);
    assert_eq!(proj.pending.len(), 1);

    // 故意 revision 缺口（当前 209；帧声称 base=210/rev=211——中间缺 210，乱序缺口）
    let gap = serde_json::json!({ "type": "patches", "baseRevision": 210, "revision": 211, "patches": [] });
    peer.send(&state_frame("gap-thread", "owner-1", gap)).await;
    // SSE 收到 stale 投影（不能停在旧视图）
    let stale = wait_projection(&mut sse, "gap-thread", true, 5).await;
    assert!(stale.stale);

    // 有界重拉：re-declare following（probe 定案：再声明即得新 snapshot）
    let follow = recv_frame(&mut peer, 5).await;
    assert_eq!(follow["method"], "thread-stream-following-changed");
    assert_eq!(follow["params"]["following"], serde_json::json!(true));
    assert_eq!(follow["params"]["conversationId"], "gap-thread");

    // 新 snapshot 恢复，无重复气泡
    peer.send(&state_frame(
        "gap-thread",
        "owner-1",
        snapshot_change(210, vec![permissions_request()], true),
    ))
    .await;
    let fresh = wait_projection(&mut sse, "gap-thread", false, 5).await;
    assert!(!fresh.stale);
    assert_eq!(fresh.revision, Some(210));
    assert_eq!(
        fresh.messages.len(),
        proj.messages.len(),
        "新 snapshot 恢复后不得产生重复气泡"
    );

    // 恢复成功即停止重试：不再有 following 帧
    assert_no_frame(&mut peer, 900).await;
    adapter.shutdown().await;
}

#[tokio::test]
async fn history_incomplete_triggers_read_only_load() {
    let (io, mut peer) = ScriptedPeer::new();
    let adapter = DesktopIpcAdapter::new(
        std::sync::Arc::new(TestConnector::new(test_endpoint("macos", MACOS_BUILD), io)),
        profile_for("macos", MACOS_BUILD).unwrap(),
    );
    let key = tkey("hist-thread");
    let task = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.ensure_thread(&k).await })
    };
    drive_follow(
        &mut peer,
        "hist-thread",
        "owner-1",
        snapshot_change(100, vec![], false),
        true,
    )
    .await;
    let proj = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("ensure in time")
        .expect("join")
        .expect("fresh");
    assert!(!proj.stale);

    // 快照不完整 → v1 只读 load-complete-history（params 带 conversationId + hostId:"local"；
    // result 带 revision——成功回执核对的面）
    let load = recv_frame(&mut peer, 5).await;
    assert_eq!(load["type"], "request");
    assert_eq!(load["method"], "thread-follower-load-complete-history");
    assert_eq!(load["version"], serde_json::json!(1));
    assert_eq!(load["params"]["conversationId"], "hist-thread");
    assert_eq!(load["params"]["hostId"], "local");
    peer.send(&serde_json::json!({
        "type": "response", "requestId": load["requestId"],
        "resultType": "success", "method": "thread-follower-load-complete-history",
        "result": { "revision": 101 }
    }))
    .await;
    // 结果核对：回执带目标 revision → 等镜像吃到对应 snapshot 才收敛；本测试不发
    // 后续 snapshot → 加载状态停留（允许下一轮重试，见下）

    // 有界重试（2026-10-18 形态适配：不再是「每 follow 至多一次」——失败/未收敛
    // 允许退避重试，上限 3 次）。第一次回执 revision=101 未达成 → 重试发第二发
    // （第一轮回执的 revision 核对窗 5s + 退避 1s → 第二发最晚 ~6s 后到）
    let load2 = recv_frame(&mut peer, 12).await;
    assert_eq!(load2["method"], "thread-follower-load-complete-history");
    peer.send(&serde_json::json!({
        "type": "response", "requestId": load2["requestId"],
        "resultType": "success", "method": "thread-follower-load-complete-history",
        "result": {}
    }))
    .await;
    // 无 revision 载荷 → 直接收敛（snapshot 由事件流推进）；后续仍不完整的
    // snapshot 是**新触发**（attempts=2 < 上限）→ 第三发
    peer.send(&state_frame(
        "hist-thread",
        "owner-1",
        snapshot_change(101, vec![], false),
    ))
    .await;
    let _ = wait_revision(&adapter, &key, 101).await;
    let load3 = recv_frame(&mut peer, 5).await;
    assert_eq!(load3["method"], "thread-follower-load-complete-history");
    peer.send(&serde_json::json!({
        "type": "response", "requestId": load3["requestId"],
        "resultType": "success", "method": "thread-follower-load-complete-history",
        "result": {}
    }))
    .await;

    // 第三发之后（attempt=3 = 上限）不再自动发起：仍不完整的 snapshot 不再触发
    peer.send(&state_frame(
        "hist-thread",
        "owner-1",
        snapshot_change(102, vec![], false),
    ))
    .await;
    let _ = wait_revision(&adapter, &key, 102).await;
    assert_no_frame(&mut peer, 900).await;

    // 完整 snapshot 后同样没有加载帧
    peer.send(&state_frame(
        "hist-thread",
        "owner-1",
        snapshot_change(103, vec![], true),
    ))
    .await;
    let _ = wait_revision(&adapter, &key, 103).await;
    assert_no_frame(&mut peer, 900).await;
    adapter.shutdown().await;
}

/// 2026-10-19 复审 P2-2：Turn 列表完整（isComplete=true）但某 Turn 的 items 分页
/// 未载完 → **生产事件路径**必须发起只读 load-complete-history（旧判据只看列表
/// 完整性 → 恒不发起，产品永远等 Desktop 自己打开才补全）；成功后后续 snapshot
/// 收敛 Ready 且不再发起。target 终态证据不受其他 Turn 正文缺口影响（单测已钉）。
#[tokio::test]
async fn items_incomplete_triggers_read_only_hydrate() {
    fn items_snapshot(rev: u64, loaded_oldest: bool) -> serde_json::Value {
        serde_json::json!({
            "type": "snapshot", "revision": rev,
            "conversationState": {
                "turns": [], "requests": [],
                "threadRuntimeStatus": { "type": "idle" },
                "turnHistory": { "kind": "canonical", "history": {
                    "generation": 0, "isComplete": true,
                    "entitiesByKey": {
                        "turn:ti1": {
                            "turnId": "ti1", "status": "completed",
                            "items": [
                                { "type": "userMessage", "id": "ti1-u",
                                  "content": [ { "type": "text", "text": "正文" } ] }
                            ],
                            "itemsPagination": { "hasLoadedOldest": loaded_oldest,
                                                 "isLoadingOlder": false }
                        }
                    },
                    "islands": [ { "entries": [
                        { "key": "turn:ti1", "value": "turn:ti1" }
                    ] } ]
                } }
            }
        })
    }
    let (io, mut peer) = ScriptedPeer::new();
    let adapter = DesktopIpcAdapter::new(
        std::sync::Arc::new(TestConnector::new(test_endpoint("macos", MACOS_BUILD), io)),
        profile_for("macos", MACOS_BUILD).unwrap(),
    );
    let key = tkey("items-thread");
    let task = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.ensure_thread(&k).await })
    };
    drive_follow(
        &mut peer,
        "items-thread",
        "owner-1",
        items_snapshot(100, false),
        true,
    )
    .await;
    let proj = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("ensure in time")
        .expect("join")
        .expect("fresh");
    assert_eq!(
        proj.content_state,
        multi_agents_manager_lib::services::codex_desktop_ipc::types::ContentState::Partial,
        "列表完整 + items 未载入 = Partial（诚实标记）"
    );
    // 生产事件路径：实际发出只读加载请求
    let load = recv_frame(&mut peer, 5).await;
    assert_eq!(load["type"], "request");
    assert_eq!(load["method"], "thread-follower-load-complete-history");
    assert_eq!(load["params"]["conversationId"], "items-thread");
    peer.send(&serde_json::json!({
        "type": "response", "requestId": load["requestId"],
        "resultType": "success", "method": "thread-follower-load-complete-history",
        "result": {}
    }))
    .await;
    // 后续 snapshot：items 已载完 → Ready 收敛，且不再发起加载
    peer.send(&state_frame(
        "items-thread",
        "owner-1",
        items_snapshot(101, true),
    ))
    .await;
    let p = wait_revision(&adapter, &key, 101).await;
    assert_eq!(
        p.content_state,
        multi_agents_manager_lib::services::codex_desktop_ipc::types::ContentState::Ready
    );
    assert_no_frame(&mut peer, 900).await;
    adapter.shutdown().await;
}

#[tokio::test]
async fn client_status_changed_invalidates_all_threads_of_owner() {
    let (io, mut peer) = ScriptedPeer::new();
    let adapter = DesktopIpcAdapter::new(
        std::sync::Arc::new(TestConnector::new(test_endpoint("macos", MACOS_BUILD), io)),
        profile_for("macos", MACOS_BUILD).unwrap(),
    );
    let mut sse = adapter.subscribe();
    let k1 = tkey("own-t1");
    let k2 = tkey("own-t2");
    // 两 thread 共 owner-1
    let t1 = {
        let a = adapter.clone();
        let k = k1.clone();
        tokio::spawn(async move { a.ensure_thread(&k).await })
    };
    drive_follow(
        &mut peer,
        "own-t1",
        "owner-1",
        snapshot_change(1, vec![permissions_request()], true),
        true,
    )
    .await;
    let p1 = tokio::time::timeout(Duration::from_secs(10), t1)
        .await
        .expect("in time")
        .expect("join")
        .expect("fresh");
    let t2 = {
        let a = adapter.clone();
        let k = k2.clone();
        tokio::spawn(async move { a.ensure_thread(&k).await })
    };
    drive_follow(
        &mut peer,
        "own-t2",
        "owner-1",
        snapshot_change(2, vec![], true),
        false,
    )
    .await;
    let _p2 = tokio::time::timeout(Duration::from_secs(10), t2)
        .await
        .expect("in time")
        .expect("join")
        .expect("fresh");

    // owner 广播 disconnected
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "client-status-changed", "version": 0,
        "sourceClientId": "owner-1",
        "params": { "clientId": "owner-1", "status": "disconnected" }
    }))
    .await;

    // SSE 收到两 thread 的 stale 投影（收集式：帧序随机，不逐个过滤吞帧）
    let got = wait_projections_multi(&mut sse, &["own-t1", "own-t2"], true, 5).await;
    assert!(got["own-t1"].stale);
    assert!(got["own-t2"].stale);

    // 旧卡 respond 零写（旧 lease/token 全失效）
    let rk = p1.pending[0].request_key.clone();
    let tk = p1.pending[0].context_token.clone();
    let o = adapter
        .respond(&k1, &rk, &tk, PendingAction::Approve, "act-test")
        .await;
    assert_eq!(o.delivery, Delivery::NotSent);
    assert_eq!(o.reason_code.as_deref(), Some("stale_context"));
    // C2：owner 失效但 socket 仍活着 → 自动重跟随两 thread（发现顺序不固定，按帧分拣）
    for _ in 0..2 {
        let disc = recv_frame(&mut peer, 5).await;
        assert_eq!(disc["method"], "thread-owner-discovery", "C2 自动重发现");
        let tid = disc["params"]["conversationId"]
            .as_str()
            .unwrap()
            .to_string();
        peer.send(&serde_json::json!({
            "type": "response", "requestId": disc["requestId"],
            "resultType": "success", "method": "thread-owner-discovery",
            "handledByClientId": "owner-1",
            "result": { "supportsUntrustedAppInput": true }
        }))
        .await;
        let follow = recv_frame(&mut peer, 5).await;
        assert_eq!(follow["method"], "thread-stream-following-changed");
        assert_eq!(follow["params"]["conversationId"], serde_json::json!(tid));
        // 新世界 snapshot（换代重理 token；失效卡不复活）
        peer.send(&state_frame(
            &tid,
            "owner-1",
            snapshot_change(50, vec![], true),
        ))
        .await;
    }
    assert_no_frame(&mut peer, 300).await;
    adapter.shutdown().await;
}

#[tokio::test]
async fn late_frame_from_old_owner_is_dropped() {
    let (io, mut peer) = ScriptedPeer::new();
    let adapter = DesktopIpcAdapter::new(
        std::sync::Arc::new(TestConnector::new(test_endpoint("macos", MACOS_BUILD), io)),
        profile_for("macos", MACOS_BUILD).unwrap(),
    );
    let mut sse = adapter.subscribe();
    let key = tkey("late-thread");
    let task = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.ensure_thread(&k).await })
    };
    drive_follow(
        &mut peer,
        "late-thread",
        "owner-1",
        snapshot_change(5, vec![], true),
        true,
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("in time")
        .expect("join")
        .expect("fresh");

    // owner A → B：disconnected + 重新 ensure（新 owner 接管）
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "client-status-changed", "version": 0,
        "sourceClientId": "owner-1",
        "params": { "clientId": "owner-1", "status": "disconnected" }
    }))
    .await;
    let _stale = wait_projection(&mut sse, "late-thread", true, 5).await;
    // C2：owner A→B 接管走**自动重跟随**（生产路径；不再手工 ensure）
    let disc = recv_frame(&mut peer, 5).await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    peer.send(&serde_json::json!({
        "type": "response", "requestId": disc["requestId"],
        "resultType": "success", "method": "thread-owner-discovery",
        "handledByClientId": "owner-2",
        "result": { "supportsUntrustedAppInput": true }
    }))
    .await;
    let follow = recv_frame(&mut peer, 5).await;
    assert_eq!(follow["method"], "thread-stream-following-changed");
    peer.send(&state_frame(
        "late-thread",
        "owner-2",
        snapshot_change(6, vec![], true),
    ))
    .await;
    let now = wait_revision(&adapter, &key, 6).await;
    assert_eq!(now.revision, Some(6));

    // 旧 owner 的迟到帧（rev 7）：必须丢弃——镜像 revision/内容不变
    peer.send(&state_frame(
        "late-thread",
        "owner-1",
        snapshot_change(7, vec![], true),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let now = adapter.projection(&key).await;
    assert_eq!(now.revision, Some(6), "迟到帧不得推进 revision/污染镜像");
    assert_eq!(now.messages[0].text, "hello", "内容不被迟到帧覆盖");

    // 现行 owner 的同一帧：正常应用
    peer.send(&state_frame(
        "late-thread",
        "owner-2",
        snapshot_change(7, vec![], true),
    ))
    .await;
    let p7 = wait_revision(&adapter, &key, 7).await;
    assert_eq!(p7.revision, Some(7));
    assert_eq!(
        p7.messages[0].text, "hello",
        "同一帧换现行 owner 来源后生效"
    );
    adapter.shutdown().await;
}

#[tokio::test]
async fn unknown_build_compat_send_and_verified_reopens() {
    // resolver 链：无 Desktop → verified build → unknown build → verified；
    // 每步断言能力动态变化与零/有 IPC 写（不注入固定 profile）。
    let resolver = std::sync::Arc::new(FakeResolver::absent());
    let (io_b, mut peer_b) = ScriptedPeer::new();
    let (io_c, mut peer_c) = ScriptedPeer::new();
    let (io_d, mut peer_d) = ScriptedPeer::new();
    let adapter = DesktopIpcAdapter::new(
        std::sync::Arc::new(ScriptedConnector {
            resolver: resolver.clone(),
            ios: StdMutex::new([io_b, io_c, io_d].into_iter().collect()),
        }),
        multi_agents_manager_lib::services::codex_desktop_ipc::profile::ProtocolProfile::closed(),
    );
    let key = tkey("dyn-thread");

    // Step A：无 Desktop（resolver 失败）→ closed 投影 + start_turn 零写
    {
        let a = adapter.clone();
        let k = key.clone();
        let joined = tokio::time::timeout(Duration::from_secs(10), a.ensure_thread(&k))
            .await
            .expect("ensure returns in time");
        assert!(joined.is_err(), "无 endpoint 时 ensure 失败");
    }
    assert!(
        !adapter.capabilities().send,
        "无连接/无 endpoint → closed 能力"
    );
    let o = adapter.start_turn(&key, "act-a", "x", "cmid-a").await;
    assert_eq!(o.delivery, Delivery::NotSent);
    assert_eq!(o.reason_code.as_deref(), Some("capability_unavailable"));

    // Step B：verified build → 能力开、可写
    resolver.set_endpoint(test_endpoint("macos", MACOS_BUILD));
    let t = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.ensure_thread(&k).await })
    };
    drive_follow(
        &mut peer_b,
        "dyn-thread",
        "owner-1",
        snapshot_change(1, vec![], true),
        true,
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(10), t)
        .await
        .expect("in time")
        .expect("join")
        .expect("fresh");
    assert!(adapter.capabilities().send, "verified build → 能力开");
    let wt = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.start_turn(&k, "act-b", "帮我", "cmid-b").await })
    };
    let frame = recv_frame(&mut peer_b, 5).await;
    assert_eq!(frame["method"], "thread-follower-start-turn");
    peer_b
        .send(&serde_json::json!({
            "type": "response", "requestId": frame["requestId"],
            "resultType": "success", "method": "thread-follower-start-turn",
            "result": { "turn": { "id": "turn-1", "status": "inProgress" } }
        }))
        .await;
    let o = tokio::time::timeout(Duration::from_secs(5), wt)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(o.delivery, Delivery::Accepted);

    // Step C：unknown build（先切 resolver 再断开）→ 重连后**兼容发送档**（2026-10-22
    // 用户裁决「build 没对上默认开会话通道」）：send/state 开、破坏性能力（interrupt
    // 等）仍证据门控；start_turn 正常出帧（方法版本协商 + 如实回执兜漂移），管道不锁死
    resolver.set_endpoint(test_endpoint("macos", "9.9.9-unknown"));
    peer_b.close();
    drive_follow(
        &mut peer_c,
        "dyn-thread",
        "owner-2",
        snapshot_change(2, vec![], true),
        true,
    )
    .await;
    let _ = wait_revision(&adapter, &key, 2).await;
    assert!(
        adapter.capabilities().send,
        "unknown build → 会话通道默认开（兼容发送档）"
    );
    assert!(
        !adapter.capabilities().interrupt,
        "破坏性能力不随档放开（仍证据门控）"
    );
    let wt = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.start_turn(&k, "act-c", "x", "cmid-c").await })
    };
    let frame = recv_frame(&mut peer_c, 5).await;
    assert_eq!(frame["method"], "thread-follower-start-turn");
    peer_c
        .send(&serde_json::json!({
            "type": "response", "requestId": frame["requestId"],
            "resultType": "success", "method": "thread-follower-start-turn",
            "result": { "turn": { "id": "turn-c", "status": "inProgress" } }
        }))
        .await;
    let o = tokio::time::timeout(Duration::from_secs(5), wt)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(o.delivery, Delivery::Accepted);

    // Step D：verified 重开（无需重启 Tuvis）
    resolver.set_endpoint(test_endpoint("macos", MACOS_BUILD));
    peer_c.close();
    drive_follow(
        &mut peer_d,
        "dyn-thread",
        "owner-3",
        snapshot_change(3, vec![], true),
        true,
    )
    .await;
    let _ = wait_revision(&adapter, &key, 3).await;
    assert!(
        adapter.capabilities().send,
        "verified build 恢复 → 能力重开"
    );
    let wt = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.start_turn(&k, "act-d", "帮我", "cmid-d").await })
    };
    let frame = recv_frame(&mut peer_d, 5).await;
    assert_eq!(frame["method"], "thread-follower-start-turn");
    peer_d
        .send(&serde_json::json!({
            "type": "response", "requestId": frame["requestId"],
            "resultType": "success", "method": "thread-follower-start-turn",
            "result": { "turn": { "id": "turn-2", "status": "inProgress" } }
        }))
        .await;
    let o = tokio::time::timeout(Duration::from_secs(5), wt)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(o.delivery, Delivery::Accepted);
    adapter.shutdown().await;
}

#[tokio::test]
async fn follow_and_respond_do_not_deadlock() {
    let (adapter, mut peer, projection, key1) = harness(vec![permissions_request()]).await;
    let mut sse = adapter.subscribe();
    let key2 = tkey("deadlock-t2");
    let rk = projection.pending[0].request_key.clone();
    let tk = projection.pending[0].context_token.clone();
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));

    // 两条路径同时出发：ensure_thread(t2) 与 respond(t1)（R5 反向锁序死锁回归）
    let t_follow = {
        let a = adapter.clone();
        let k = key2.clone();
        let b = barrier.clone();
        tokio::spawn(async move {
            b.wait().await;
            a.ensure_thread(&k).await
        })
    };
    let t_respond = {
        let a = adapter.clone();
        let k = key1.clone();
        let rk = rk.clone();
        let tk = tk.clone();
        let b = barrier.clone();
        tokio::spawn(async move {
            b.wait().await;
            a.respond(&k, &rk, &tk, PendingAction::Approve, "act-test")
                .await
        })
    };
    // 对端按 method 分拣驱动（两任务的帧任意交错）
    let others = drive_follow_collecting(
        &mut peer,
        "deadlock-t2",
        "owner-1",
        snapshot_change(300, vec![], true),
        false,
    )
    .await;
    // respond 帧（可能与其他帧交错到达）逐一回执
    for frame in others {
        peer.send(&serde_json::json!({
            "type": "response", "requestId": frame["requestId"],
            "resultType": "success", "method": frame["method"],
            "result": { "ok": true }
        }))
        .await;
    }
    let p = tokio::time::timeout(Duration::from_secs(5), t_follow)
        .await
        .expect("follow 必须限时完成（不得互等死锁）")
        .expect("join")
        .expect("fresh");
    assert!(!p.stale);
    let o = tokio::time::timeout(Duration::from_secs(5), t_respond)
        .await
        .expect("respond 必须限时完成（不得互等死锁）")
        .expect("join");
    assert_eq!(o.delivery, Delivery::Accepted);

    // lease/token 最终复核仍在：owner 失效 → C2 自动重跟随两 thread（顺序不按序分拣）
    // → 换代后旧 token 作废，旧卡 respond 零写
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "client-status-changed", "version": 0,
        "sourceClientId": "owner-1",
        "params": { "clientId": "owner-1", "status": "disconnected" }
    }))
    .await;
    let stale = wait_projection(&mut sse, &key1.thread_id, true, 5).await;
    assert!(stale.stale);
    for _ in 0..2 {
        let disc = recv_frame(&mut peer, 5).await;
        assert_eq!(disc["method"], "thread-owner-discovery");
        let tid = disc["params"]["conversationId"]
            .as_str()
            .unwrap()
            .to_string();
        peer.send(&serde_json::json!({
            "type": "response", "requestId": disc["requestId"],
            "resultType": "success", "method": "thread-owner-discovery",
            "handledByClientId": "owner-1",
            "result": { "supportsUntrustedAppInput": true }
        }))
        .await;
        let follow = recv_frame(&mut peer, 5).await;
        assert_eq!(follow["method"], "thread-stream-following-changed");
        // key1 的世界带原 pending（新 token）；key2 空世界——按 tid 区分
        let change = if tid == key1.thread_id {
            snapshot_change(301, vec![permissions_request()], true)
        } else {
            snapshot_change(301, vec![], true)
        };
        peer.send(&state_frame(&tid, "owner-1", change)).await;
    }
    let o2 = adapter
        .respond(&key1, &rk, &tk, PendingAction::Approve, "act-test")
        .await;
    assert_eq!(o2.delivery, Delivery::NotSent);
    assert_eq!(
        o2.reason_code.as_deref(),
        Some("stale_context"),
        "换代后旧 token 作废"
    );
    assert_no_frame(&mut peer, 300).await;
    adapter.shutdown().await;
}

#[tokio::test]
async fn vanished_pending_revokes_token() {
    let (adapter, mut peer, projection, key) = harness(vec![permissions_request()]).await;
    let rk = projection.pending[0].request_key.clone();
    let old_token = projection.pending[0].context_token.clone();
    // [r] → []
    peer.send(&state_frame(
        "00000000-0000-4000-8000-0000000000m1",
        "owner-1",
        serde_json::json!({ "type": "patches", "baseRevision": 209, "revision": 210,
            "patches": [ { "op": "replace", "path": ["requests"], "value": [] } ] }),
    ))
    .await;
    // [] → [r]（重现）
    peer.send(&state_frame(
        "00000000-0000-4000-8000-0000000000m1",
        "owner-1",
        serde_json::json!({ "type": "patches", "baseRevision": 210, "revision": 211,
            "patches": [ { "op": "replace", "path": ["requests"], "value": [permissions_request()] } ] }),
    ))
    .await;
    let now = wait_revision(&adapter, &key, 211).await;
    assert_eq!(now.pending.len(), 1);
    let new_token = now.pending[0].context_token.clone();
    assert_ne!(new_token, old_token, "重现后必须换新 token");

    // 旧 token respond → 409/stale_context 零写
    let o = adapter
        .respond(&key, &rk, &old_token, PendingAction::Approve, "act-test")
        .await;
    assert_eq!(o.delivery, Delivery::NotSent);
    assert_eq!(o.reason_code.as_deref(), Some("stale_context"));
    assert_no_frame(&mut peer, 300).await;

    // 新 token 可用
    let t = {
        let a = adapter.clone();
        let k = key.clone();
        let rk = rk.clone();
        let tk = new_token.clone();
        tokio::spawn(async move {
            a.respond(&k, &rk, &tk, PendingAction::Approve, "act-test")
                .await
        })
    };
    let frame = recv_frame(&mut peer, 5).await;
    assert_eq!(
        frame["method"],
        "thread-follower-permissions-request-approval-response"
    );
    peer.send(&serde_json::json!({
        "type": "response", "requestId": frame["requestId"],
        "resultType": "success", "method": "thread-follower-permissions-request-approval-response",
        "result": { "ok": true }
    }))
    .await;
    let o = tokio::time::timeout(Duration::from_secs(5), t)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(o.delivery, Delivery::Accepted);
    adapter.shutdown().await;
}

#[tokio::test]
async fn stale_mirror_rejects_respond() {
    let (adapter, mut peer, projection, key) = harness(vec![permissions_request()]).await;
    let rk = projection.pending[0].request_key.clone();
    let tk = projection.pending[0].context_token.clone();
    // revision 缺口（当前 209；帧声称 base=210/rev=211——缺口不应用，mirror stale）
    peer.send(&state_frame(
        "00000000-0000-4000-8000-0000000000m1",
        "owner-1",
        serde_json::json!({ "type": "patches", "baseRevision": 210, "revision": 211, "patches": [] }),
    ))
    .await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let p = adapter.projection(&key).await;
        if p.stale {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "缺口后应 stale");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // 缺口后旧卡批准 → stale_context、零写（following 声明属 R1 有界重拉，允许）
    let o = adapter
        .respond(&key, &rk, &tk, PendingAction::Approve, "act-test")
        .await;
    assert_eq!(o.delivery, Delivery::NotSent);
    assert_eq!(o.reason_code.as_deref(), Some("stale_context"));
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "不得有 mutating 帧写出"
        );
        match tokio::time::timeout(Duration::from_millis(200), peer.recv()).await {
            Err(_) => break,
            Ok(frame) => assert!(
                frame["method"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("thread-stream"),
                "缺口后不得有交互写帧：{frame}"
            ),
        }
    }
    adapter.shutdown().await;
}

#[tokio::test]
async fn concurrent_submit_same_pending_writes_once() {
    let (adapter, mut peer, projection, key) = harness(vec![permissions_request()]).await;
    let rk = projection.pending[0].request_key.clone();
    let tk = projection.pending[0].context_token.clone();
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    // 两个不同 actionId（两次 respond）并发提交同一 pending
    let ta = {
        let a = adapter.clone();
        let k = key.clone();
        let rk = rk.clone();
        let tk = tk.clone();
        let b = barrier.clone();
        tokio::spawn(async move {
            b.wait().await;
            a.respond(&k, &rk, &tk, PendingAction::Approve, "act-test")
                .await
        })
    };
    let tb = {
        let a = adapter.clone();
        let k = key.clone();
        let rk = rk.clone();
        let tk = tk.clone();
        let b = barrier.clone();
        tokio::spawn(async move {
            b.wait().await;
            a.respond(&k, &rk, &tk, PendingAction::Approve, "act-test")
                .await
        })
    };
    // 恰一个 wire 帧
    let frame = recv_frame(&mut peer, 5).await;
    peer.send(&serde_json::json!({
        "type": "response", "requestId": frame["requestId"],
        "resultType": "success", "method": frame["method"],
        "result": { "ok": true }
    }))
    .await;
    let oa = tokio::time::timeout(Duration::from_secs(5), ta)
        .await
        .expect("in time")
        .expect("join");
    let ob = tokio::time::timeout(Duration::from_secs(5), tb)
        .await
        .expect("in time")
        .expect("join");
    let outcomes = [oa, ob];
    let accepted = outcomes
        .iter()
        .filter(|o| o.delivery == Delivery::Accepted)
        .count();
    let blocked = outcomes
        .iter()
        .filter(|o| {
            o.delivery == Delivery::NotSent
                && o.reason_code.as_deref() == Some("pending_submit_in_progress")
        })
        .count();
    assert_eq!(accepted, 1, "并发提交恰一次写");
    assert_eq!(blocked, 1, "另一提交被 pending_submit_in_progress 拒绝");
    assert_no_frame(&mut peer, 300).await;
    adapter.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn unknown_delivery_blocks_retry_same_pending() {
    let (adapter, mut peer, projection, key) = harness(vec![permissions_request()]).await;
    let rk = projection.pending[0].request_key.clone();
    let tk = projection.pending[0].context_token.clone();
    // 第一次提交：帧到达后对端不回执 → 虚拟时间推进到 RPC 超时 = UnknownDelivery
    let t1 = {
        let a = adapter.clone();
        let k = key.clone();
        let rk = rk.clone();
        let tk = tk.clone();
        tokio::spawn(async move {
            a.respond(&k, &rk, &tk, PendingAction::Approve, "act-test")
                .await
        })
    };
    let frame = recv_frame(&mut peer, 5).await;
    let _ = frame;
    let o1 = tokio::time::timeout(RPC_TIMEOUT + Duration::from_secs(5), t1)
        .await
        .expect("timeout fires")
        .expect("join");
    assert_eq!(o1.delivery, Delivery::UnknownDelivery);

    // 新 actionId 再 respond 同一 pending → 拒（未知结果不能借新 actionId 重发）
    let o2 = adapter
        .respond(&key, &rk, &tk, PendingAction::Approve, "act-test")
        .await;
    assert_eq!(o2.delivery, Delivery::NotSent);
    assert_eq!(
        o2.reason_code.as_deref(),
        Some("pending_submit_in_progress")
    );
    assert_no_frame(&mut peer, 300).await;

    // pending 消失：**状态应用驱动清理屏障**（2026-10-17 复审 C3——期间没有任何
    // respond 调用，旧实现靠这里的额外 respond 替生产清屏障，遮住常态）
    peer.send(&state_frame(
        "00000000-0000-4000-8000-0000000000m1",
        "owner-1",
        serde_json::json!({ "type": "patches", "baseRevision": 209, "revision": 210,
            "patches": [ { "op": "replace", "path": ["requests"], "value": [] } ] }),
    ))
    .await;
    let _ = wait_revision(&adapter, &key, 210).await;

    // [r] 重现（新 token）：旧 Unknown 不挡新卡——新 token 可提交、旧 token 仍拒
    //（证明屏障按完整上下文分代解除，而非永久卡死）
    peer.send(&state_frame(
        "00000000-0000-4000-8000-0000000000m1",
        "owner-1",
        serde_json::json!({ "type": "patches", "baseRevision": 210, "revision": 211,
            "patches": [ { "op": "replace", "path": ["requests"], "value": [permissions_request()] } ] }),
    ))
    .await;
    let now = wait_revision(&adapter, &key, 211).await;
    let fresh_token = now.pending[0].context_token.clone();
    assert_ne!(fresh_token, tk, "重现必须换 token（新世界）");
    let o_old = adapter
        .respond(&key, &rk, &tk, PendingAction::Approve, "act-test")
        .await;
    assert_eq!(o_old.delivery, Delivery::NotSent);
    assert_eq!(
        o_old.reason_code.as_deref(),
        Some("stale_context"),
        "旧 token 仍被拒（换代上下文不作废提交语义）"
    );
    assert_no_frame(&mut peer, 300).await;
    let t4 = {
        let a = adapter.clone();
        let k = key.clone();
        let rk = rk.clone();
        tokio::spawn(async move {
            a.respond(&k, &rk, &fresh_token, PendingAction::Approve, "act-test")
                .await
        })
    };
    let frame = recv_frame(&mut peer, 5).await;
    assert_eq!(
        frame["method"],
        "thread-follower-permissions-request-approval-response"
    );
    peer.send(&serde_json::json!({
        "type": "response", "requestId": frame["requestId"],
        "resultType": "success", "method": "thread-follower-permissions-request-approval-response",
        "result": { "ok": true }
    }))
    .await;
    let o4 = tokio::time::timeout(Duration::from_secs(5), t4)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(o4.delivery, Delivery::Accepted);
    adapter.shutdown().await;
}

/// 2026-10-17 复审 C2/F4：断线恢复闭环——peer 掉线 → stale 发布 → 恢复循环第一
/// 轮失败（Desktop 缺席）→ 退避后第二轮自动重连 + 重跟随（无 GET/无手工 ensure），
/// 新 snapshot 落进镜像、视图自动复活。
#[tokio::test]
async fn recovery_loop_reconnects_with_backoff_after_peer_drop() {
    let resolver = std::sync::Arc::new(FakeResolver::absent());
    let (io_a, mut peer_a) = ScriptedPeer::new();
    let (io_b, mut peer_b) = ScriptedPeer::new();
    let adapter = DesktopIpcAdapter::new(
        std::sync::Arc::new(ScriptedConnector {
            resolver: resolver.clone(),
            ios: StdMutex::new([io_a, io_b].into_iter().collect()),
        }),
        multi_agents_manager_lib::services::codex_desktop_ipc::profile::ProtocolProfile::closed(),
    );
    let key = tkey("rec-thread");
    let mut sse = adapter.subscribe();
    // 首连成功（io_a）
    resolver.set_endpoint(test_endpoint("macos", MACOS_BUILD));
    let t = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.ensure_thread(&k).await })
    };
    drive_follow(
        &mut peer_a,
        "rec-thread",
        "owner-1",
        snapshot_change(1, vec![], true),
        true,
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(10), t)
        .await
        .expect("in time")
        .expect("join")
        .expect("fresh");

    // 掐断对端 → stale 发布 → 恢复循环启动；第一轮注入失败（Desktop 缺席）
    resolver.set_absent();
    peer_a.close();
    let _ = wait_projection(&mut sse, "rec-thread", true, 5).await;

    // 退避窗口内恢复 endpoint → 第二轮自动重连（io_b）+ 重跟随（无 GET）
    resolver.set_endpoint(test_endpoint("macos", MACOS_BUILD));
    // 新连接先握手（initialize），随后才是恢复性的 discovery/following
    {
        let init = recv_frame(&mut peer_b, 15).await;
        assert_eq!(init["method"], "initialize");
        peer_b
            .send(&serde_json::json!({
                "type": "response", "requestId": init["requestId"],
                "resultType": "success", "method": "initialize",
                "handledByClientId": "owner-1", "result": { "clientId": "owner-1" }
            }))
            .await;
    }
    let disc = recv_frame(&mut peer_b, 15).await;
    assert_eq!(
        disc["method"], "thread-owner-discovery",
        "恢复循环必须自动重发现（无 GET/无手工 ensure）"
    );
    reply_discovery(&mut peer_b, &disc, "owner-1").await;
    let follow = recv_frame(&mut peer_b, 5).await;
    assert_eq!(follow["method"], "thread-stream-following-changed");
    peer_b
        .send(&state_frame(
            "rec-thread",
            "owner-1",
            snapshot_change(2, vec![], true),
        ))
        .await;
    // 新 snapshot 落进镜像：视图自动复活（revision 前进到 2）
    let now = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let p = adapter.projection(&key).await;
            if !p.stale && p.revision == Some(2) {
                return p;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("恢复后视图必须自动复活");
    assert_eq!(now.runtime_status, "idle");
    adapter.shutdown().await;
}

/// discovery 帧的应答（C4 测试用）。
async fn reply_discovery(peer: &mut ScriptedPeer, disc: &serde_json::Value, owner: &str) {
    peer.send(&serde_json::json!({
        "type": "response", "requestId": disc["requestId"],
        "resultType": "success", "method": "thread-owner-discovery",
        "handledByClientId": owner,
        "result": { "supportsUntrustedAppInput": true }
    }))
    .await;
}

/// 2026-10-17 复审 C4：unfollow = 真正退场——following:false 必达、owner lease
/// 回收（卸载后的 owner 帧不复活镜像）、幂等重入零副作用。
#[tokio::test]
async fn unfollow_sends_false_releases_lease_and_frames_do_not_revive() {
    let (adapter, mut peer, _projection, key) = harness(vec![permissions_request()]).await;
    adapter.unfollow(&key).await;
    let off = recv_frame(&mut peer, 5).await;
    assert_eq!(off["method"], "thread-stream-following-changed");
    assert_eq!(off["params"]["following"], serde_json::json!(false));
    assert_eq!(
        off["params"]["conversationId"],
        serde_json::json!(key.thread_id)
    );

    // 卸载后的 owner 帧：无 lease 可套、无镜像可落 → 不复活
    peer.send(&state_frame(
        &key.thread_id,
        "owner-1",
        snapshot_change(999, vec![permissions_request()], true),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let p = adapter.projection(&key).await;
    assert!(p.stale && p.revision.is_none(), "卸载后帧不复活镜像");

    // 幂等：再次 unfollow 零副作用（不再发 following:false）
    adapter.unfollow(&key).await;
    assert_no_frame(&mut peer, 300).await;
    adapter.shutdown().await;
}

/// C4：连续 65 次挂载/卸载——逐次 following:false、名额逐次释放，第 65 次照常
/// 完整 follow（名额不因历史挂载耗尽）。
#[tokio::test]
async fn mount_unmount_cycles_never_exhaust_following() {
    let (adapter, mut peer, _p, _k) = harness(vec![]).await;
    for i in 0..65u32 {
        let key = tkey(&format!("cycle-{i}"));
        let a = adapter.clone();
        let k = key.clone();
        let task = tokio::spawn(async move { a.ensure_thread(&k).await });
        let disc = recv_frame(&mut peer, 5).await;
        assert_eq!(disc["method"], "thread-owner-discovery", "第 {i} 次挂载");
        reply_discovery(&mut peer, &disc, "owner-1").await;
        let follow = recv_frame(&mut peer, 5).await;
        assert_eq!(follow["method"], "thread-stream-following-changed");
        peer.send(&state_frame(
            &key.thread_id,
            "owner-1",
            snapshot_change(1, vec![], true),
        ))
        .await;
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("in time")
            .expect("join")
            .expect("fresh");
        // 卸载：following:false 必达
        adapter.unfollow(&key).await;
        let off = recv_frame(&mut peer, 5).await;
        assert_eq!(off["method"], "thread-stream-following-changed");
        assert_eq!(off["params"]["following"], serde_json::json!(false));
    }
    adapter.shutdown().await;
}

/// 2026-10-17 复审 C3：respond 两阶段之间的 owner 换代——旧 A 的镜像载荷不得套
/// 新 B 的有效 lease 写出。测试缝固定「阶段 1 读镜像 → owner 失效/接管 → 阶段 3
/// 取 lease」的交错；阶段 3 同代复核（现行 lease ≠ 阶段 1 镜像 lease）→ 零写入。
#[tokio::test]
async fn respond_rejects_payload_when_owner_changes_between_phases() {
    let (adapter, mut peer, projection, key) = harness(vec![permissions_request()]).await;
    let rk = projection.pending[0].request_key.clone();
    let tk = projection.pending[0].context_token.clone();
    // 注入两阶段等待门；等 respond 抢到提交权（已过阶段 2、停在缝上）
    let gate = std::sync::Arc::new(tokio::sync::Notify::new());
    adapter.set_respond_interphase_gate(gate.clone());
    let t = {
        let a = adapter.clone();
        let k = key.clone();
        let rk = rk.clone();
        let tk = tk.clone();
        tokio::spawn(async move {
            a.respond(&k, &rk, &tk, PendingAction::Approve, "act-test")
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if adapter.inflight_claimed(&key.thread_id, &rk) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("respond 必须在测试缝处就位");

    // 两阶段间 owner 换代：owner-1 失效 → C2 同 socket 恢复自动重跟随 owner-2
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "client-status-changed", "version": 0,
        "sourceClientId": "owner-1",
        "params": { "clientId": "owner-1", "status": "disconnected" }
    }))
    .await;
    let disc = recv_frame(&mut peer, 5).await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    peer.send(&serde_json::json!({
        "type": "response", "requestId": disc["requestId"],
        "resultType": "success", "method": "thread-owner-discovery",
        "handledByClientId": "owner-2",
        "result": { "supportsUntrustedAppInput": true }
    }))
    .await;
    let follow = recv_frame(&mut peer, 5).await;
    assert_eq!(follow["method"], "thread-stream-following-changed");
    peer.send(&state_frame(
        &key.thread_id,
        "owner-2",
        snapshot_change(300, vec![permissions_request()], true),
    ))
    .await;

    // 放行 respond：阶段 3 现行 lease（owner-2）≠ 阶段 1 镜像 lease（owner-1）
    // → 旧 A 载荷零写入
    gate.notify_one();
    let o = tokio::time::timeout(Duration::from_secs(5), t)
        .await
        .expect("in time")
        .expect("join");
    assert_eq!(o.delivery, Delivery::NotSent);
    assert_eq!(
        o.reason_code.as_deref(),
        Some("stale_context"),
        "跨代载荷必须拒绝（阶段 1 镜像属 owner-1，现行 lease 已是 owner-2）"
    );
    assert_no_frame(&mut peer, 300).await;
    adapter.shutdown().await;
}

#[tokio::test]
async fn following_status_request_gets_reply_from_following_set() {
    let (adapter, mut peer, _projection, key) = harness(vec![]).await;
    // owner 问「谁在跟随」：当前关注集内的 thread 立即回 following:true
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "thread-stream-following-status-requested", "version": 1,
        "sourceClientId": "owner-1",
        "params": { "conversationId": key.thread_id }
    }))
    .await;
    let reply = recv_frame(&mut peer, 5).await;
    assert_eq!(reply["method"], "thread-stream-following-changed");
    assert_eq!(reply["version"], serde_json::json!(1));
    assert_eq!(reply["params"]["following"], serde_json::json!(true));
    assert_eq!(reply["params"]["conversationId"], key.thread_id);
    assert_eq!(reply["params"]["hostId"], "local");

    // 非关注 thread 不回
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "thread-stream-following-status-requested", "version": 1,
        "sourceClientId": "owner-1",
        "params": { "conversationId": "ghost-thread" }
    }))
    .await;
    assert_no_frame(&mut peer, 500).await;
    adapter.shutdown().await;
}

#[tokio::test]
async fn connection_reset_marks_all_stale() {
    let (adapter, mut peer, _projection, key) = harness(vec![]).await;
    let mut sse = adapter.subscribe();
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "ipc-connection-reset", "version": 1,
        "sourceClientId": "owner-1", "params": {}
    }))
    .await;
    let s = wait_projection(&mut sse, &key.thread_id, true, 5).await;
    assert!(s.stale, "连接级 reset → 全部 mirror stale 并发布");
    adapter.shutdown().await;
}

/// 第三轮复审 B3 · 窗口 1（复审原文交错）：discovery **在途**时退出最后引用——
/// 回包后不得 bind lease、不得再次 following:true、无镜像复活；推进重试时间仍
/// 不复活。
#[tokio::test]
async fn unfollow_during_discovery_prevents_resubscribe() {
    let (adapter, mut peer, _projection, key) = harness(vec![]).await;
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "client-status-changed", "version": 0,
        "sourceClientId": "owner-1",
        "params": { "clientId": "owner-1", "status": "disconnected" }
    }))
    .await;
    let disc = recv_frame(&mut peer, 5).await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    // discovery 在途（回包未给）→ 退出最后引用。
    // 此刻 lease 未绑定、尚未向现行世界 declare following——按 C4 噪声条款不发
    // following:false（无「释放回包」可期待）；唯一硬要求：回包后不得 bind/declare
    adapter.unfollow(&key).await;
    // 旧 discovery 回包到达：恢复任务必须取消资格（不 bind、不 declare）
    reply_discovery(&mut peer, &disc, "owner-1").await;
    // 推进重试窗口：期间不得出现 following:true（发现 true 即失败）
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), peer.recv()).await {
            Err(_) => continue,
            Ok(frame) => assert_ne!(
                frame.get("method").and_then(|m| m.as_str()),
                Some("thread-stream-following-changed"),
                "卸载后不得重新订阅：{frame}"
            ),
        }
    }
    let p = adapter.projection(&key).await;
    assert!(p.stale && p.revision.is_none(), "镜像不得复活");
    adapter.shutdown().await;
}

/// 第三轮复审 B3 · 窗口 2：following:true 已声明（恢复任务停在 snapshot 等待）
/// 时退出——释放回包后对端不得再收到 true；snapshot 回包/owner 帧/重试推进都
/// 不复活镜像。
#[tokio::test]
async fn unfollow_after_following_declared_stays_dead() {
    let (adapter, mut peer, _projection, key) = harness(vec![]).await;
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "client-status-changed", "version": 0,
        "sourceClientId": "owner-1",
        "params": { "clientId": "owner-1", "status": "disconnected" }
    }))
    .await;
    let disc = recv_frame(&mut peer, 5).await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    reply_discovery(&mut peer, &disc, "owner-1").await;
    let follow = recv_frame(&mut peer, 5).await;
    assert_eq!(follow["method"], "thread-stream-following-changed");
    assert_eq!(follow["params"]["following"], serde_json::json!(true));

    // 任务停在 snapshot 等待时退出最后引用
    adapter.unfollow(&key).await;
    let off = recv_frame(&mut peer, 5).await;
    assert_eq!(off["method"], "thread-stream-following-changed");
    assert_eq!(off["params"]["following"], serde_json::json!(false));

    // snapshot 回包到达：任务不得再次订阅；镜像保持不存在
    peer.send(&state_frame(
        &key.thread_id,
        "owner-1",
        snapshot_change(2, vec![], true),
    ))
    .await;
    let deadline = std::time::Instant::now() + Duration::from_secs(7);
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), peer.recv()).await {
            Err(_) => continue,
            Ok(frame) => assert_ne!(
                frame.get("method").and_then(|m| m.as_str()),
                Some("thread-stream-following-changed"),
                "释放回包后不得再次 following:true（B3）：{frame}"
            ),
        }
    }
    let p = adapter.projection(&key).await;
    assert!(p.stale && p.revision.is_none(), "镜像不得复活");
    // 再推进 + owner 帧也不复活
    tokio::time::sleep(Duration::from_millis(1200)).await;
    peer.send(&state_frame(
        &key.thread_id,
        "owner-1",
        snapshot_change(3, vec![], true),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let p = adapter.projection(&key).await;
    assert!(p.stale && p.revision.is_none(), "owner 帧不复活镜像");
    adapter.shutdown().await;
}

/// 第四轮复审 B3 回归 1：bind 与 declare 之间的卸载（gate 缝固定交错）——
/// unfollow 的 following:false 之后的重试窗口内**不得出现迟到 true**；镜像/
/// lease 无残留；旧实现在此直接 declare（true-after-false，红）。
#[tokio::test]
async fn unfollow_between_bind_and_declare_never_sends_late_true() {
    let (adapter, mut peer, _projection, key) = harness(vec![]).await;
    // 注入 bind/declare 间等待门（恢复任务会停在 bind 之后）
    let gate = std::sync::Arc::new(tokio::sync::Notify::new());
    adapter.set_follow_gate(gate.clone());
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "client-status-changed", "version": 0,
        "sourceClientId": "owner-1",
        "params": { "clientId": "owner-1", "status": "disconnected" }
    }))
    .await;
    let disc = recv_frame(&mut peer, 5).await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    reply_discovery(&mut peer, &disc, "owner-1").await;
    // 等任务到达 gate（lease 已 bind、尚未 declare）
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if adapter.follow_gate_reached() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("任务必须到达 bind/declare 间的 gate");
    // bind/declare 间卸载（lease 已 bind → 释放回包 following:false 必发）
    adapter.unfollow(&key).await;
    let off = recv_frame(&mut peer, 5).await;
    assert_eq!(off["method"], "thread-stream-following-changed");
    assert_eq!(off["params"]["following"], serde_json::json!(false));
    // 放行任务：declare 前核验必须拦下——重试窗口内 following 声明不得再有 true
    gate.notify_one();
    let deadline = std::time::Instant::now() + Duration::from_secs(7);
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), peer.recv()).await {
            Err(_) => continue,
            Ok(frame) => assert_ne!(
                frame.get("method").and_then(|m| m.as_str()),
                Some("thread-stream-following-changed"),
                "false 之后不得出现迟到 true（B3）：{frame}"
            ),
        }
    }
    let p = adapter.projection(&key).await;
    assert!(p.stale && p.revision.is_none(), "镜像不得复活");
    adapter.shutdown().await;
}

/// 第四轮复审 B3 回归 2：bind/declare 间卸载走错误收尾后——推进重试仍不复活，
/// 卸载后的 owner 帧（无 lease 可套）也不复活。
#[tokio::test]
async fn unfollow_between_bind_and_declare_recovery_retry_stays_dead() {
    let (adapter, mut peer, _projection, key) = harness(vec![]).await;
    let gate = std::sync::Arc::new(tokio::sync::Notify::new());
    adapter.set_follow_gate(gate.clone());
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "client-status-changed", "version": 0,
        "sourceClientId": "owner-1",
        "params": { "clientId": "owner-1", "status": "disconnected" }
    }))
    .await;
    let disc = recv_frame(&mut peer, 5).await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    reply_discovery(&mut peer, &disc, "owner-1").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if adapter.follow_gate_reached() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("到 gate");
    adapter.unfollow(&key).await;
    let off = recv_frame(&mut peer, 5).await;
    assert_eq!(off["params"]["following"], serde_json::json!(false));
    gate.notify_one();
    // 错误收尾后：重试轮前置核验跳过——推进超过退避/预算窗口仍无任何订阅声明
    tokio::time::sleep(Duration::from_millis(2200)).await;
    tokio::time::timeout(Duration::from_millis(400), peer.recv())
        .await
        .expect_err("错误收尾后推进重试不得有任何新帧（B3 回归 2）");
    let p = adapter.projection(&key).await;
    assert!(p.stale && p.revision.is_none(), "重试后镜像仍不复活");
    // 卸载后的 owner 帧也不复活（lease 已被收尾回收）
    peer.send(&state_frame(
        &key.thread_id,
        "owner-1",
        snapshot_change(2, vec![], true),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let p = adapter.projection(&key).await;
    assert!(p.stale && p.revision.is_none(), "owner 帧不复活镜像");
    adapter.shutdown().await;
}

// ============================================================
// #172：只读探测执行器（probe::runner）——四场景 + 单飞
// ============================================================

use multi_agents_manager_lib::services::codex_desktop_ipc::probe::runner::{
    probe_read_with_budget, ProbeBudget, ProbeOutcome, ProbeRunner, ProbeStage,
};

/// 收敛后的探测预算（毫秒级）：用例不必真等生产预算（2/3/3s）。
fn probe_budget() -> ProbeBudget {
    ProbeBudget {
        p1: Duration::from_millis(500),
        p2: Duration::from_millis(200),
        p3: Duration::from_millis(150),
    }
}

/// 本线程 snapshot 帧（Windows 4894 实测形态：`change.type=snapshot` + `revision` +
/// `conversationState` 三容器；空线程也通过）。
fn probe_snapshot(thread_id: &str, revision: u64) -> serde_json::Value {
    serde_json::json!({
        "type": "broadcast",
        "method": "thread-stream-state-changed",
        "params": {
            "conversationId": thread_id,
            "change": {
                "type": "snapshot",
                "revision": revision,
                "conversationState": {
                    "id": thread_id,
                    "turns": [],
                    "requests": [],
                    "turnHistory": { "kind": "canonical", "history": { "isComplete": true } }
                }
            }
        }
    })
}

fn probe_thread(thread_id: &str) -> ThreadKey {
    ThreadKey {
        host_id: "local".into(),
        thread_id: thread_id.into(),
    }
}

async fn expect_frame(peer: &mut ScriptedPeer, what: &str) -> serde_json::Value {
    tokio::time::timeout(Duration::from_secs(5), peer.recv())
        .await
        .unwrap_or_else(|_| panic!("{what} 帧未在 5s 内到达"))
}

fn discovery_ok(request_id: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "type": "response", "requestId": request_id,
        "resultType": "success", "method": "thread-owner-discovery",
        "handledByClientId": "owner-1",
        "result": { "supportsUntrustedAppInput": true }
    })
}

/// 场景 1（同构新 build）：P1 discovery（带 sourceClientId/timeoutMs）→ P2 following →
/// P3 snapshot 判据通过 → Probed，并且**探完立即 unfollow**（临时引用，不占名额）。
#[tokio::test]
async fn probe_homomorphic_build_passes_then_unfollows() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let thread = "9f1e2d3c-1111-4222-8333-444455556666";
    let key = probe_thread(thread);
    let c = conn.clone();
    let k = key.clone();
    let probe = tokio::spawn(async move { probe_read_with_budget(&c, &k, probe_budget()).await });

    // P1：`sourceClientId` / `timeoutMs` 在**信封**上（与 Desktop 自己的 sendRequest
    // 同形），不在 params 里
    let disc = expect_frame(&mut peer, "discovery").await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    assert_eq!(disc["sourceClientId"], "owner-1", "信封级 sourceClientId");
    assert_eq!(disc["timeoutMs"], 2000, "信封级 timeoutMs");
    assert!(
        disc["params"].get("sourceClientId").is_none() && disc["params"].get("timeoutMs").is_none(),
        "params 里不得再带这两个字段（那是信封字段）: {disc}"
    );
    peer.send(&discovery_ok(&disc["requestId"])).await;

    // P2：临时 follow（following:true）
    let follow = expect_frame(&mut peer, "following").await;
    assert_eq!(follow["method"], "thread-stream-following-changed");
    assert_eq!(follow["params"]["following"], serde_json::json!(true));
    assert_eq!(
        follow["params"]["conversationId"],
        serde_json::json!(thread)
    );

    // 声明之后到达的 snapshot 才算我方证据
    peer.send(&probe_snapshot(thread, 5)).await;

    let outcome = tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .expect("探测在预算内结束")
        .expect("task ok");
    match outcome {
        ProbeOutcome::Probed {
            stage, revision, ..
        } => {
            assert_eq!(stage, ProbeStage::P3);
            assert_eq!(revision, Some(5));
        }
        other => panic!("同构 build 必须 Probed，got {other:?}"),
    }

    // 探完即放：wire 上必须看到 following:false
    let off = expect_frame(&mut peer, "unfollow").await;
    assert_eq!(off["method"], "thread-stream-following-changed");
    assert_eq!(off["params"]["following"], serde_json::json!(false));
    conn.shutdown().await;
}

/// 场景 2（版本漂移 / 静默）：声明 following 后没有任何 snapshot → 补 status-requested
/// 仍静默 → Inconclusive(P2, protocol_drift_suspected)；**不误判可用**。
#[tokio::test]
async fn probe_silent_after_following_is_inconclusive_drift() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let key = probe_thread("thread-drift");
    let c = conn.clone();
    let k = key.clone();
    let probe = tokio::spawn(async move { probe_read_with_budget(&c, &k, probe_budget()).await });

    let disc = expect_frame(&mut peer, "discovery").await;
    peer.send(&discovery_ok(&disc["requestId"])).await;
    let follow = expect_frame(&mut peer, "following").await;
    assert_eq!(follow["params"]["following"], serde_json::json!(true));
    // P2 静默 → 补 status-requested
    let status = expect_frame(&mut peer, "status-requested").await;
    assert_eq!(
        status["method"], "thread-stream-following-status-requested",
        "静默时按 Desktop 自己的信封补一次状态请求"
    );

    let outcome = tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .expect("探测在预算内结束")
        .expect("task ok");
    match outcome {
        ProbeOutcome::Inconclusive {
            stage, error_code, ..
        } => {
            assert_eq!(stage, ProbeStage::P2);
            assert_eq!(error_code, "protocol_drift_suspected");
        }
        other => panic!("静默必须是 inconclusive（不判死、不判可用），got {other:?}"),
    }
    // 静默路径也要释放临时 follow
    let off = expect_frame(&mut peer, "unfollow").await;
    assert_eq!(off["params"]["following"], serde_json::json!(false));
    conn.shutdown().await;
}

/// 场景 3（字段缺失 / 改名）：snapshot 结构对不上 → Inconclusive(P3, snapshot_unreadable)，
/// **不伪造空会话**，也不判死。
#[tokio::test]
async fn probe_missing_core_fields_is_inconclusive_p3() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let key = probe_thread("thread-fields");
    let c = conn.clone();
    let k = key.clone();
    let probe = tokio::spawn(async move { probe_read_with_budget(&c, &k, probe_budget()).await });

    let disc = expect_frame(&mut peer, "discovery").await;
    peer.send(&discovery_ok(&disc["requestId"])).await;
    let _follow = expect_frame(&mut peer, "following").await;
    // turnHistory 被改名成 turn_history（字段漂移的典型形态）
    let mut frame = probe_snapshot("thread-fields", 7);
    let cs = frame["params"]["change"]["conversationState"]
        .as_object_mut()
        .unwrap();
    cs.insert("turn_history".into(), serde_json::json!({}));
    cs.remove("turnHistory");
    peer.send(&frame).await;

    let outcome = tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .expect("探测在预算内结束")
        .expect("task ok");
    match outcome {
        ProbeOutcome::Inconclusive {
            stage, error_code, ..
        } => {
            assert_eq!(stage, ProbeStage::P3);
            assert_eq!(error_code, "snapshot_unreadable");
        }
        other => panic!("解析不出只能是 inconclusive，got {other:?}"),
    }
    conn.shutdown().await;
}

/// 场景 4（断链）：P2 等待期间连接结束 → **Inconclusive**(P2, disconnected)——链路中断
/// 只说明「没有证据」，不是协议被证伪；到退避点可重试。
#[tokio::test]
async fn probe_disconnect_during_follow_is_inconclusive() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let key = probe_thread("thread-eof");
    let c = conn.clone();
    let k = key.clone();
    let probe = tokio::spawn(async move { probe_read_with_budget(&c, &k, probe_budget()).await });

    let disc = expect_frame(&mut peer, "discovery").await;
    peer.send(&discovery_ok(&disc["requestId"])).await;
    let _follow = expect_frame(&mut peer, "following").await;
    peer.close(); // EOF：探测期间断链

    let outcome = tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .expect("探测在预算内结束")
        .expect("task ok");
    match outcome {
        ProbeOutcome::Inconclusive {
            stage, error_code, ..
        } => {
            assert_eq!(stage, ProbeStage::P2);
            assert_eq!(error_code, "disconnected");
        }
        other => panic!("断链只能记「没有证据」（inconclusive），got {other:?}"),
    }
}

/// 顺序回归：`subscribe → drain_stale → declare_following → wait_snapshot`。
/// 声明之后**立刻**到达的 snapshot 必须留在等待窗口里——旧顺序（declare → drain）会把
/// 它当成「声明前的被动广播」丢掉，白等到预算耗尽。
#[tokio::test]
async fn snapshot_arriving_right_after_declare_is_not_drained() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let thread = "thread-immediate-snapshot";
    let key = probe_thread(thread);
    let c = conn.clone();
    let k = key.clone();
    let probe = tokio::spawn(async move { probe_read_with_budget(&c, &k, probe_budget()).await });

    let disc = expect_frame(&mut peer, "discovery").await;
    peer.send(&discovery_ok(&disc["requestId"])).await;
    let follow = expect_frame(&mut peer, "following").await;
    assert_eq!(follow["params"]["following"], serde_json::json!(true));
    // 收到 following 声明后**不做任何等待**，立刻回 snapshot（模拟「声明即快照」）
    peer.send(&probe_snapshot(thread, 42)).await;

    let outcome = tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .expect("探测在预算内结束")
        .expect("task ok");
    match outcome {
        ProbeOutcome::Probed { revision, .. } => {
            assert_eq!(revision, Some(42), "声明后立刻到达的 snapshot 不得被 drain")
        }
        other => panic!("紧跟在声明后的 snapshot 必须被采信，got {other:?}"),
    }
    let _off = expect_frame(&mut peer, "unfollow").await;
    conn.shutdown().await;
}

/// 场景 5（无 owner）：router 级错误 `no-client-found`（**响应不带 method 字段**）→
/// Inconclusive(P1, no-client-found)——不能当死亡判决（与版本不匹配同形）。
#[tokio::test]
async fn probe_no_client_found_is_inconclusive_not_fatal() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let key = probe_thread("thread-no-owner");
    let c = conn.clone();
    let k = key.clone();
    let probe = tokio::spawn(async move { probe_read_with_budget(&c, &k, probe_budget()).await });

    let disc = expect_frame(&mut peer, "discovery").await;
    peer.send(&serde_json::json!({
        "type": "response", "requestId": disc["requestId"],
        "resultType": "error",
        // 实测形态：router 级错误响应**没有** method 字段（T0 修复的正是它）
        "error": "no-client-found"
    }))
    .await;

    let outcome = tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .expect("探测在预算内结束")
        .expect("task ok");
    match outcome {
        ProbeOutcome::Inconclusive {
            stage, error_code, ..
        } => {
            assert_eq!(stage, ProbeStage::P1);
            assert_eq!(error_code, "no-client-found");
        }
        other => panic!("no-client-found 只能记不确定，got {other:?}"),
    }
    conn.shutdown().await;
}

/// 单飞（wire 级）：同 key 并发两次探测只产生**一条** discovery 帧，两方拿同一结论。
#[tokio::test]
async fn probe_single_flight_emits_one_protocol_run() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let conn = spawn(io, profile, 1);
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    let thread = "thread-single-flight";
    let key = probe_thread(thread);
    let runner = std::sync::Arc::new(ProbeRunner::new());
    let probe_key = "windows|26.1013.9999.0|-|1";

    let c1 = conn.clone();
    let k1 = key.clone();
    let r1 = runner.clone();
    let first = tokio::spawn(async move {
        r1.run(probe_key, probe_read_with_budget(&c1, &k1, probe_budget()))
            .await
    });

    // leader 已在飞（discovery 已出帧），此刻再起第二个触发点
    let disc = expect_frame(&mut peer, "discovery").await;
    peer.send(&discovery_ok(&disc["requestId"])).await;
    let c2 = conn.clone();
    let k2 = key.clone();
    let r2 = runner.clone();
    let second = tokio::spawn(async move {
        r2.run(probe_key, probe_read_with_budget(&c2, &k2, probe_budget()))
            .await
    });

    let follow = expect_frame(&mut peer, "following").await;
    assert_eq!(follow["params"]["following"], serde_json::json!(true));
    peer.send(&probe_snapshot(thread, 9)).await;

    let o1 = tokio::time::timeout(Duration::from_secs(5), first)
        .await
        .expect("leader in time")
        .expect("task ok");
    let o2 = tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .expect("follower in time")
        .expect("task ok");
    assert_eq!(o1, o2, "follower 必须拿到 leader 的同一结论");
    assert!(matches!(o1, ProbeOutcome::Probed { .. }));

    let off = expect_frame(&mut peer, "unfollow").await;
    assert_eq!(off["params"]["following"], serde_json::json!(false));
    // 单飞：不得有第二条探测的任何帧（第二条 discovery / 第二次 follow 都不许出现）
    assert!(
        tokio::time::timeout(Duration::from_millis(300), peer.recv())
            .await
            .is_err(),
        "同一 probe_key 同刻只跑一条探测（不得产生第二条协议流）"
    );
    conn.shutdown().await;
}

// ============================================================
// #172：adapter 探测接入（shipped 不探 / 账本命中零帧 / 断链不伪造）
// ============================================================

use multi_agents_manager_lib::database::dao::codex_ipc_probe::ProbeState;
use multi_agents_manager_lib::services::codex_desktop_ipc::probe::schema_probe::SchemaEvidence;
use multi_agents_manager_lib::services::codex_desktop_ipc::probe::{
    PersistedSchemaEvidence, ProbeLedger, ProbeLedgerEntry, CAP_SCHEMA, CAP_STATE,
};
use multi_agents_manager_lib::services::codex_desktop_ipc::profile::ProtocolProfile;
use std::sync::Arc;

/// 内存账本键：(probe_key, capability)。
type LedgerKey = (String, String);

/// 内存账本行（S1 起 = DAO 同语义的精简镜像）：state 观测 + 成功证据分离。
#[derive(Clone)]
struct LedgerRow {
    state: ProbeState,
    next_retry_at: Option<i64>,
    error_code: Option<String>,
    stage: Option<String>,
    /// 成功证据（与最近观测分离；失败写入时保留）
    evidence_at: Option<i64>,
    last_seen_at: Option<i64>,
}

/// 内存账本（测试用）：记录读写次数，方便断言「零帧复用」「未探测」。
/// S1：另存持久 schema 决策词证据（`load/store_schema_evidence` 的内存实现），
/// 并记录 load/store 次数供「重启恢复零重探」断言。
#[derive(Default)]
struct MemoryLedger {
    rows: StdMutex<std::collections::HashMap<LedgerKey, LedgerRow>>,
    schema_words: StdMutex<std::collections::HashMap<String, (SchemaEvidence, i64)>>,
    gets: std::sync::atomic::AtomicUsize,
    records: std::sync::atomic::AtomicUsize,
    state_records: std::sync::atomic::AtomicUsize,
    schema_loads: std::sync::atomic::AtomicUsize,
    schema_stores: std::sync::atomic::AtomicUsize,
}

impl MemoryLedger {
    fn seed(
        &self,
        probe_key: &str,
        capability: &str,
        state: ProbeState,
        next_retry_at: Option<i64>,
    ) {
        self.seed_detail(probe_key, capability, state, next_retry_at, None, None);
    }

    /// 带级次与错误码的种行（#172/T9a：探测只读事实要读这两个字段）。
    fn seed_detail(
        &self,
        probe_key: &str,
        capability: &str,
        state: ProbeState,
        next_retry_at: Option<i64>,
        stage: Option<&str>,
        error_code: Option<&str>,
    ) {
        self.rows.lock().unwrap().insert(
            (probe_key.to_string(), capability.to_string()),
            LedgerRow {
                state,
                next_retry_at,
                error_code: error_code.map(str::to_string),
                stage: stage.map(str::to_string),
                evidence_at: None,
                last_seen_at: None,
            },
        );
    }
    fn gets(&self) -> usize {
        self.gets.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn records(&self) -> usize {
        self.records.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn schema_loads(&self) -> usize {
        self.schema_loads.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn schema_stores(&self) -> usize {
        self.schema_stores.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn row(&self, probe_key: &str, capability: &str) -> Option<LedgerRow> {
        self.rows
            .lock()
            .unwrap()
            .get(&(probe_key.to_string(), capability.to_string()))
            .cloned()
    }
}

impl ProbeLedger for MemoryLedger {
    fn get(&self, probe_key: &str, capability: &str) -> Option<ProbeLedgerEntry> {
        self.gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.row(probe_key, capability).map(|row| ProbeLedgerEntry {
            evidenced: row.evidence_at.is_some()
                || matches!(row.state, ProbeState::Probed | ProbeState::Verified),
            evidenced_at: row.evidence_at,
            last_seen_at: row.last_seen_at,
            state: row.state,
            next_retry_at: row.next_retry_at,
            error_code: row.error_code,
            stage: row.stage,
            // 内存替身不存指纹（只对 capability='schema' 有意义）
            fingerprint: None,
        })
    }

    fn record(
        &self,
        probe_key: &str,
        capability: &str,
        outcome: &ProbeOutcome,
        _fingerprint: Option<&str>,
    ) {
        self.records
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if capability == CAP_STATE {
            self.state_records
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        // 与 DAO 同语义：inconclusive 带退避窗口（首探 30s），其余清空
        let now = chrono::Utc::now().timestamp_millis();
        let next_retry_at = (outcome.as_state() == ProbeState::Inconclusive).then(|| {
            now + multi_agents_manager_lib::database::dao::codex_ipc_probe::retry_backoff_ms(1)
        });
        let mut rows = self.rows.lock().unwrap();
        let key = (probe_key.to_string(), capability.to_string());
        // S1（与 DAO 契约同源）：失败观测写入**保留既有成功证据**（老数据兼容同 DAO：
        // 旧行 state∈probed|verified 且无证据列 → 按旧值提升）。
        let evidence_at = match rows.get(&key) {
            Some(old) => old.evidence_at.or_else(|| {
                matches!(old.state, ProbeState::Probed | ProbeState::Verified).then_some(now)
            }),
            None => None,
        };
        let evidenced_now = matches!(outcome.as_state(), ProbeState::Probed);
        rows.insert(
            key,
            LedgerRow {
                state: outcome.as_state(),
                next_retry_at,
                error_code: outcome.error_code().map(str::to_string),
                stage: Some(outcome.stage().as_str().to_string()),
                evidence_at: if evidenced_now {
                    Some(now)
                } else {
                    evidence_at
                },
                last_seen_at: Some(now),
            },
        );
    }

    fn load_schema_evidence(&self, probe_key: &str) -> Option<PersistedSchemaEvidence> {
        self.schema_loads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.schema_words
            .lock()
            .unwrap()
            .get(probe_key)
            .map(|(ev, at)| PersistedSchemaEvidence {
                fingerprint: ev.fingerprint.clone(),
                command_decisions: ev.command_decisions.clone(),
                file_decisions: ev.file_decisions.clone(),
                evidenced_at: *at,
            })
    }

    fn store_schema_evidence(&self, probe_key: &str, evidence: &SchemaEvidence, at_ms: i64) {
        self.schema_stores
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.schema_words
            .lock()
            .unwrap()
            .insert(probe_key.to_string(), (evidence.clone(), at_ms));
    }
}

/// 恒败连接器（记录尝试次数）：证明「账本命中不建连 → 零帧」。
struct FailingConnector {
    attempts: std::sync::atomic::AtomicUsize,
}

impl FailingConnector {
    fn new() -> Self {
        Self {
            attempts: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    fn attempts(&self) -> usize {
        self.attempts.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Connector for FailingConnector {
    fn connect(
        &self,
    ) -> Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        BoxIo,
                        multi_agents_manager_lib::services::codex_desktop_ipc::types::ProtocolError,
                    >,
                > + Send
                + '_,
        >,
    > {
        self.attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async {
            Err(
                multi_agents_manager_lib::services::codex_desktop_ipc::types::ProtocolError::Disconnected(
                    "fixture: no desktop".into(),
                ),
            )
        })
    }
}

/// 期望的账本键（与 adapter 内部同一函数算，避免测试重写键格式）。
fn expected_probe_key(platform: &str, build: &str) -> String {
    multi_agents_manager_lib::services::codex_desktop_ipc::probe::fingerprint::probe_key(
        platform,
        Some(build),
    )
    .to_key()
}

/// shipped build **不探测**：证据级别不是「尚无证据」档，连账本都不查。
#[tokio::test]
async fn shipped_build_never_probes() {
    let connector = Arc::new(FailingConnector::new());
    let adapter = Arc::new(DesktopIpcAdapter::new(
        connector.clone(),
        profile_for("windows", WINDOWS_BUILD).unwrap(),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());
    assert!(!adapter.probe_eligible(), "shipped 档不可探测");
    adapter
        .ensure_read_evidence(&probe_thread("t-shipped"))
        .await;
    assert_eq!(ledger.gets(), 0, "shipped 不查账本（不探测）");
    assert_eq!(ledger.records(), 0, "shipped 不写账本");
    assert_eq!(connector.attempts(), 0, "shipped 不建连");
    assert!(adapter.capabilities().state, "shipped 读能力本来就开");
}

/// 账本命中 → **零帧**提升 `state`（同 build 不重探；连连接都不建）。
#[tokio::test]
async fn ledger_hit_upgrades_state_with_zero_frames() {
    let connector = Arc::new(FailingConnector::new());
    let adapter = Arc::new(DesktopIpcAdapter::new(
        connector.clone(),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    ledger.seed(
        &expected_probe_key("macos", "26.9999.0"),
        CAP_STATE,
        ProbeState::Probed,
        None,
    );
    adapter.set_probe_ledger(ledger.clone());
    assert!(!adapter.capabilities().state, "未复用前能力关");
    adapter
        .ensure_read_evidence(&probe_thread("t-ledger"))
        .await;
    assert!(adapter.capabilities().state, "账本命中的结论直接生效");
    assert_eq!(ledger.gets(), 1);
    assert_eq!(ledger.records(), 0, "命中不重写账本");
    assert_eq!(connector.attempts(), 0, "账本命中零帧（不建连、不探测）");
}

/// 账本 `failed`（明确协议错）= 本 build 已判死 → 本轮**不探**（不建连、不重写账本）。
#[tokio::test]
async fn ledger_failed_state_suppresses_probe() {
    let connector = Arc::new(FailingConnector::new());
    let adapter = Arc::new(DesktopIpcAdapter::new(
        connector.clone(),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    ledger.seed(
        &expected_probe_key("macos", "26.9999.0"),
        CAP_STATE,
        ProbeState::Failed,
        None,
    );
    adapter.set_probe_ledger(ledger.clone());
    adapter
        .ensure_read_evidence(&probe_thread("t-failed"))
        .await;
    assert!(!adapter.capabilities().state, "判死的 build 不提升能力");
    assert_eq!(connector.attempts(), 0, "failed 账本不得再触发探测");
    assert_eq!(ledger.records(), 0, "failed 账本不得被重写");
    assert_eq!(ledger.gets(), 1);
}
/// P0 不可达（Desktop 没起）→ 记 **inconclusive**（不是 failed）：没证据 ≠ 判死。
#[tokio::test]
async fn p0_unreachable_records_inconclusive() {
    let connector = Arc::new(FailingConnector::new());
    let adapter = Arc::new(DesktopIpcAdapter::new(
        connector.clone(),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());
    adapter.ensure_read_evidence(&probe_thread("t-p0")).await;
    assert_eq!(connector.attempts(), 1, "应尝试建连一次");
    assert!(!adapter.capabilities().state);
    let row = ledger
        .row(&expected_probe_key("macos", "26.9999.0"), CAP_STATE)
        .expect("P0 失败也要落账");
    assert_eq!(
        row.state,
        ProbeState::Inconclusive,
        "不可达只能记「没有证据」（Desktop 可能只是没起）"
    );
    assert!(row.next_retry_at.is_some(), "带退避窗口");
}

/// 未知 build 首次 state 访问 → 探测通过 → 内存 profile 提升 `state` + 账本落 probed。
#[tokio::test]
async fn unknown_build_probe_upgrades_state_and_records() {
    let (io, mut peer) = ScriptedPeer::new();
    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(TestConnector::new(test_endpoint("macos", "26.9999.0"), io)),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());
    adapter.set_probe_budget(probe_budget());

    let thread = "thread-unknown";
    let key = probe_thread(thread);
    let key_in_task = key.clone();
    let a = adapter.clone();
    let probe = tokio::spawn(async move { a.ensure_read_evidence(&key_in_task).await });

    handshake(&mut peer, "owner-1").await;
    let disc = expect_frame(&mut peer, "discovery").await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    peer.send(&discovery_ok(&disc["requestId"])).await;
    let follow = expect_frame(&mut peer, "following").await;
    assert_eq!(follow["params"]["following"], serde_json::json!(true));
    peer.send(&probe_snapshot(thread, 3)).await;

    tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .expect("探测在预算内结束")
        .expect("task ok");
    assert!(
        adapter.capabilities().state,
        "探测通过 → 内存 profile 的 state 必须提升（投影转只读档）"
    );
    let row = ledger
        .row(&expected_probe_key("macos", "26.9999.0"), CAP_STATE)
        .expect("账本必须落一行");
    assert_eq!(row.state, ProbeState::Probed);
    assert_eq!(
        ledger
            .state_records
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    // 探完即放
    let off = expect_frame(&mut peer, "unfollow").await;
    assert_eq!(off["params"]["following"], serde_json::json!(false));

    // 二次触发：已有证据 → 零帧零账本访问
    adapter.ensure_read_evidence(&key).await;
    assert_eq!(ledger.gets(), 1, "二次触发不再查账本");
    assert_eq!(
        ledger
            .state_records
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    adapter.shutdown().await;
}

/// 未知 build 探测不确定（静默）→ 账本如实记 inconclusive（可退避重试）；兼容档的
/// state/send 由 2026-10-22 用户裁决默认开（main 合并），探测不确定**不回撤**裁决
/// 能力（main 侧 5801bdba 同款重钉：send stays up，证据门控的结论落在账本里）。
#[tokio::test]
async fn unknown_build_probe_failure_does_not_fake_state() {
    let (io, mut peer) = ScriptedPeer::new();
    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(TestConnector::new(test_endpoint("macos", "26.9999.0"), io)),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());
    adapter.set_probe_budget(probe_budget());

    let key = probe_thread("thread-unknown-fail");
    let key_in_task = key.clone();
    let a = adapter.clone();
    let probe = tokio::spawn(async move { a.ensure_read_evidence(&key_in_task).await });

    handshake(&mut peer, "owner-1").await;
    let disc = expect_frame(&mut peer, "discovery").await;
    peer.send(&discovery_ok(&disc["requestId"])).await;
    let _follow = expect_frame(&mut peer, "following").await;
    // 之后保持静默：P2 静默 → status-requested → 仍静默 → inconclusive
    let _status = expect_frame(&mut peer, "status-requested").await;

    tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .expect("探测在预算内结束")
        .expect("task ok");
    assert!(
        adapter.capabilities().state,
        "兼容档 state 由裁决默认开；探测不确定不回撤（不伪造的是账本结论，不是能力位）"
    );
    assert!(!adapter.probe_in_progress(), "探测结束后不得留在飞");
    let row = ledger
        .row(&expected_probe_key("macos", "26.9999.0"), CAP_STATE)
        .expect("账本必须如实落一行");
    assert_eq!(row.state, ProbeState::Inconclusive);
    assert!(row.next_retry_at.is_some(), "inconclusive 必须带退避窗口");
    // 失败路径同样释放临时 follow
    let off = expect_frame(&mut peer, "unfollow").await;
    assert_eq!(off["params"]["following"], serde_json::json!(false));

    // 退避窗口内再触发：查账本但**不再探测**（不产生新帧、不重写账本）
    adapter.ensure_read_evidence(&key).await;
    assert_eq!(
        ledger
            .state_records
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "窗口内不得重写读链账本（schema 独立取证不计入）"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(300), peer.recv())
            .await
            .is_err(),
        "退避窗口内不得再发探测帧"
    );
    adapter.shutdown().await;
}

// ============================================================
// #172/T7-R4：schema 探针结论落进探测账本（capability = "schema"）
// ============================================================

/// schema 探针取证成功 → 账本 `schema` 行 = `probed`，且审批策略切到 schema 档。
///
/// 用例**注入**探针结论（测试缝）：绝不 spawn 本机 `codex.exe`
/// （真跑会执行 `app-server generate-json-schema`，不受控）。
#[tokio::test]
async fn schema_evidence_is_recorded_in_ledger() {
    use multi_agents_manager_lib::services::codex_desktop_ipc::probe::schema_probe::{
        SchemaEvidence, SchemaProbeOutcome,
    };
    use multi_agents_manager_lib::services::codex_desktop_ipc::types::PendingKind;

    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(FailingConnector::new()),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());
    adapter.set_schema_probe_override(Some(SchemaProbeOutcome::Known(SchemaEvidence {
        fingerprint: "fp-fixture".into(),
        command_decisions: vec![
            "accept".into(),
            "acceptForSession".into(),
            "decline".into(),
            "cancel".into(),
        ],
        file_decisions: vec!["accept".into(), "cancel".into()],
    })));
    assert!(
        adapter.approval_policy().is_empty(),
        "取证前：未知 build 不开放审批决策"
    );

    adapter.ensure_schema_evidence().await;

    let row = ledger
        .row(&expected_probe_key("macos", "26.9999.0"), CAP_SCHEMA)
        .expect("schema 结论必须落账（capability = \"schema\"）");
    assert_eq!(row.state, ProbeState::Probed, "取到 decision 枚举 = probed");
    assert_eq!(row.error_code, None, "成功没有错误码");
    assert_eq!(ledger.records(), 1, "只落一行（state 行不在本次范围）");

    // 取证后：审批策略切到 schema 档（accept + cancel；非空）
    let policy = adapter.approval_policy();
    assert!(!policy.is_empty(), "schema 已取证 → 审批策略非空");
    assert_eq!(
        policy.for_kind(PendingKind::CommandApproval),
        ["accept", "cancel"],
        "schema 档只开 accept + cancel"
    );
    assert_eq!(
        policy.for_kind(PendingKind::FileChangeApproval),
        ["accept", "cancel"]
    );

    // 幂等：已有证据 → 不再探、不再记账
    adapter.ensure_schema_evidence().await;
    assert_eq!(ledger.records(), 1, "幂等：不得重复记账");
}

/// schema 探针失败（`Unknown`）→ 账本 `schema` 行 = `inconclusive`（带错误码），
/// 且**审批保持关闭**（未取证不开放）。
#[tokio::test]
async fn schema_probe_failure_is_recorded_as_inconclusive() {
    use multi_agents_manager_lib::services::codex_desktop_ipc::probe::schema_probe::SchemaProbeOutcome;

    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(FailingConnector::new()),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());
    adapter.set_schema_probe_override(Some(SchemaProbeOutcome::Unknown {
        error_code: "cli_not_found".into(),
    }));

    adapter.ensure_schema_evidence().await;

    let row = ledger
        .row(&expected_probe_key("macos", "26.9999.0"), CAP_SCHEMA)
        .expect("失败也必须如实落账");
    assert_eq!(
        row.state,
        ProbeState::Inconclusive,
        "取不到 schema = 没有证据（不是 failed：不是协议被证伪）"
    );
    assert_eq!(
        row.error_code.as_deref(),
        Some("cli_not_found"),
        "错误码必须带进账本（供人工排查）"
    );
    assert!(row.next_retry_at.is_some(), "inconclusive 必须带退避窗口");
    assert_eq!(ledger.records(), 1);
    assert!(
        adapter.approval_policy().is_empty(),
        "未取证不得开放审批决策（卡片走「到桌面处理」）"
    );
}

// ============================================================
// #172/T9a：探测只读事实（probe_status）——只读、机器码落地、camelCase 序列化
// ============================================================

use multi_agents_manager_lib::services::codex_desktop_ipc::reason_code::{
    probe_failed_code, DESKTOP_BUILD_UNVERIFIED, PROBE_INCONCLUSIVE, PROTOCOL_DRIFT_SUSPECTED,
};
use multi_agents_manager_lib::services::codex_desktop_ipc::types::{ProbeStatus, ProbeStatusState};

/// 造一个「账本里已有一行给定结论」的 adapter，取它的探测只读事实。
///
/// 每个结论一份独立 adapter：探测事实的结论来自账本，缓存按 adapter 隔离，
/// 这样三行结论互不干扰（也如实反映「一行 = 一个结论」）。
async fn probe_status_of_ledger_row(
    state: ProbeState,
    stage: Option<&str>,
    error_code: Option<&str>,
) -> ProbeStatus {
    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(FailingConnector::new()),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    ledger.seed_detail(
        &expected_probe_key("macos", "26.9999.0"),
        CAP_STATE,
        state,
        None,
        stage,
        error_code,
    );
    adapter.set_probe_ledger(ledger);
    adapter.probe_status().await
}

/// 该 build **尚无任何探测记录** → `idle` + `desktop_build_unverified`。
#[tokio::test]
async fn probe_status_reports_unverified_build_before_any_probe() {
    let connector = Arc::new(FailingConnector::new());
    let adapter = Arc::new(DesktopIpcAdapter::new(
        connector.clone(),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());

    let status = adapter.probe_status().await;
    assert_eq!(status.state, ProbeStatusState::Idle);
    assert_eq!(
        status.reason_code.as_deref(),
        Some(DESKTOP_BUILD_UNVERIFIED),
        "没有探测记录 = 这台 build 未经真机验证"
    );
    assert_eq!(status.stage, None, "没有记录就没有级次");
    // 只读：查账本不写账本、不建连、不发帧
    assert_eq!(ledger.records(), 0, "只读事实不得写账本");
    assert_eq!(connector.attempts(), 0, "只读事实不得建连");
}

/// 账本三态 → 状态与 reasonCode 逐一对上。
#[tokio::test]
async fn probe_status_maps_ledger_states() {
    // probed：探测通过 → 无失败码
    let probed = probe_status_of_ledger_row(ProbeState::Probed, Some("P3"), None).await;
    assert_eq!(probed.state, ProbeStatusState::Probed);
    assert_eq!(probed.stage.as_deref(), Some("P3"));
    assert_eq!(probed.reason_code, None, "通过没有失败码");

    // inconclusive：不确定（非判死）→ probe_inconclusive
    let inconclusive = probe_status_of_ledger_row(
        ProbeState::Inconclusive,
        Some("P1"),
        Some("no-client-found"),
    )
    .await;
    assert_eq!(inconclusive.state, ProbeStatusState::Inconclusive);
    assert_eq!(
        inconclusive.reason_code.as_deref(),
        Some(PROBE_INCONCLUSIVE)
    );
    assert_eq!(inconclusive.stage.as_deref(), Some("P1"));

    // inconclusive + 漂移疑似 → 保留漂移码（比通用不确定码更可行动）
    let drift = probe_status_of_ledger_row(
        ProbeState::Inconclusive,
        Some("P2"),
        Some(PROTOCOL_DRIFT_SUSPECTED),
    )
    .await;
    assert_eq!(drift.state, ProbeStatusState::Inconclusive);
    assert_eq!(drift.reason_code.as_deref(), Some(PROTOCOL_DRIFT_SUSPECTED));

    // failed：明确失败 → probe_failed:<stage>（动态码由常量前缀拼）
    let failed =
        probe_status_of_ledger_row(ProbeState::Failed, Some("P2"), Some("method_not_found")).await;
    assert_eq!(failed.state, ProbeStatusState::Failed);
    assert_eq!(
        failed.reason_code.as_deref(),
        Some(probe_failed_code("P2").as_str())
    );
    assert_eq!(failed.stage.as_deref(), Some("P2"));

    // failed 但级次取不到 → 退回账本里的错误码（不猜级次）
    let failed_no_stage =
        probe_status_of_ledger_row(ProbeState::Failed, None, Some("method_not_found")).await;
    assert_eq!(failed_no_stage.state, ProbeStatusState::Failed);
    assert_eq!(
        failed_no_stage.reason_code.as_deref(),
        Some("method_not_found")
    );
}

/// 只读 + camelCase 序列化；既有字段语义一字不动。
#[tokio::test]
async fn probe_status_is_readonly_and_serializes_camel_case() {
    // 序列化：camelCase（`reasonCode` / `state` / `stage`）
    let status = ProbeStatus {
        state: ProbeStatusState::Inconclusive,
        stage: Some("P2".into()),
        reason_code: Some(PROBE_INCONCLUSIVE.into()),
    };
    let v = serde_json::to_value(&status).unwrap();
    assert_eq!(v["state"], serde_json::json!("inconclusive"));
    assert_eq!(v["stage"], serde_json::json!("P2"));
    assert_eq!(v["reasonCode"], serde_json::json!(PROBE_INCONCLUSIVE));
    assert!(
        v.get("reason_code").is_none(),
        "键名必须是 camelCase（与既有 DTO 一致）"
    );
    // 空态也要有键（前端不必判缺省）
    let empty = serde_json::to_value(ProbeStatus::idle()).unwrap();
    assert_eq!(empty["state"], serde_json::json!("idle"));
    assert!(empty["stage"].is_null());
    assert!(empty["reasonCode"].is_null());

    // 只读：取事实不写账本、不建连
    let connector = Arc::new(FailingConnector::new());
    let adapter = Arc::new(DesktopIpcAdapter::new(
        connector.clone(),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());
    let _ = adapter.probe_status().await;
    assert_eq!(ledger.records(), 0, "只读事实不得写账本");
    assert_eq!(connector.attempts(), 0, "只读事实不得建连");

    // 投影里带上这个事实，且**不改动既有字段的语义**
    let p = adapter.projection(&probe_thread("t-readonly")).await;
    assert_eq!(p.probe_status.state, ProbeStatusState::Idle);
    assert_eq!(
        p.availability,
        multi_agents_manager_lib::services::codex_desktop_ipc::types::ControlAvailability::CompatOnly,
        "只读事实不得改变可用性档位"
    );
    assert!(!p.capabilities.state, "未取证不得声称读能力可用");
}

/// 探测**在飞** → `probing`（单飞器既有能力；不新写并发结构）。
#[tokio::test]
async fn probe_status_reports_probing_while_probe_in_flight() {
    let (io, mut peer) = ScriptedPeer::new();
    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(TestConnector::new(test_endpoint("macos", "26.9999.0"), io)),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());
    adapter.set_probe_budget(probe_budget());

    let key = probe_thread("thread-probing");
    let key_in_task = key.clone();
    let a = adapter.clone();
    let probe = tokio::spawn(async move { a.ensure_read_evidence(&key_in_task).await });

    // 重连后须重新确认指纹；discovery 到达才证明单飞探测已进入 P1。
    handshake(&mut peer, "owner-1").await;
    let disc = expect_frame(&mut peer, "discovery").await;
    let status = adapter.probe_status().await;
    assert_eq!(
        status.state,
        ProbeStatusState::Probing,
        "探测在飞必须如实报 probing（前端据此渲染骨架态）"
    );
    assert_eq!(status.reason_code, None, "在飞不是失败，没有失败码");

    // 探测结束 → 结论落账，事实随之更新
    peer.send(&discovery_ok(&disc["requestId"])).await;
    let _follow = expect_frame(&mut peer, "following").await;
    peer.send(&probe_snapshot("thread-probing", 3)).await;
    tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .expect("探测在预算内结束")
        .expect("task ok");
    let after = adapter.probe_status().await;
    assert_eq!(after.state, ProbeStatusState::Probed);
    adapter.shutdown().await;
}

/// T10 真机闭环金样（build 26.1016.6573.0）：**pending → 决策请求 → 回执**三段的形态
/// 与语义钉死——决策参数形状 = `{conversationId, requestId, decision}`、版本 1、回执
/// `{"ok":true}`；同时证明脱敏到位（无真实命令正文/标识符）。
#[test]
fn observed_6573_command_approval_closure_is_pinned() {
    use multi_agents_manager_lib::services::codex_desktop_ipc::pending::{
        DecisionPolicy, PendingProjector,
    };
    use multi_agents_manager_lib::services::codex_desktop_ipc::types::CapabilitySet;

    let raw = std::fs::read_to_string(format!(
        "{}/tests/fixtures/codex-desktop-ipc/observed/windows-6573-command-approval-accept.sanitized.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("闭环夹具必须存在");
    let v: serde_json::Value = serde_json::from_str(&raw).expect("夹具必须是合法 JSON");

    // ① pending 段：命令审批 + 整数 id
    let pending = &v["pendingRequest"];
    assert_eq!(pending["method"], "item/commandExecution/requestApproval");
    assert!(pending["id"].is_number(), "6573 的 pending id 是整数");

    // ② 决策帧段：方法 / 版本 / 参数形状
    let request = &v["request"];
    assert_eq!(
        request["method"],
        "thread-follower-command-approval-decision"
    );
    assert_eq!(request["version"], serde_json::json!(1));
    let params = request["params"].as_object().expect("params 是对象");
    let mut keys: Vec<&str> = params.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec!["conversationId", "decision", "requestId"],
        "官方决策参数形状 = {{conversationId, requestId, decision}}"
    );
    assert_eq!(params["decision"], "accept");

    // ③ 回执段：受理 + ok
    assert_eq!(v["response"]["resultType"], "success");
    assert_eq!(v["response"]["result"]["ok"], serde_json::json!(true));

    // ④ 脱敏护栏：不得含真实命令正文 / 真实标识符
    assert_eq!(pending["params"]["command"], "<synthetic command>");
    assert_eq!(pending["params"]["cwd"], "<synthetic cwd>");
    assert!(
        !raw.contains("01a153d7") && !raw.contains("exec-e52b86f6"),
        "夹具不得含真实 thread/item 标识符"
    );

    // ⑤ 投影层：这条 pending 在未知 build（schema 档）下应给出 accept + cancel
    let projector = PendingProjector::new();
    let caps = CapabilitySet {
        send: false,
        state: true,
        command: false,
        permissions: false,
        blocking_input: false,
        interrupt: false,
    };
    let views = projector.project_with_policy(
        std::slice::from_ref(pending),
        &caps,
        &DecisionPolicy::schema(true, true),
    );
    assert_eq!(views.len(), 1);
    assert_eq!(
        views[0].allowed_decisions,
        vec!["accept", "cancel"],
        "pending 自带 availableDecisions 的字符串词 = accept + cancel（对象形态不发）"
    );
    assert!(views[0].actionable);
}

// 以下附件组合均为合成回归输入，字段证据见 artifacts/cases.synthetic.json。
// 测试只证明投影契约，不证明 Desktop 的运行时状态枚举。
fn artifact_projection(turn: serde_json::Value) -> serde_json::Value {
    artifact_projection_turns(vec![("turn", turn)])
}

/// 多回合投影：`entitiesByKey` 按给定顺序建引用链，用于验证回合间编号隔离。
fn artifact_projection_turns(turns: Vec<(&str, serde_json::Value)>) -> serde_json::Value {
    use multi_agents_manager_lib::services::codex_desktop_ipc::{
        mirror::ThreadMirror,
        types::{CapabilitySet, OwnerLease},
    };
    let key = ThreadKey {
        host_id: "local".into(),
        thread_id: "artifacts".into(),
    };
    let lease = OwnerLease {
        key: key.clone(),
        client_id: "owner".into(),
        epoch: 1,
        generation: 1,
    };
    let mut entities = serde_json::Map::new();
    let mut entries = Vec::new();
    for (entity_key, turn) in turns {
        entities.insert(entity_key.to_owned(), turn);
        entries.push(serde_json::json!({"key": entity_key, "value": entity_key}));
    }
    let mut mirror = ThreadMirror::new(key);
    mirror
        .apply(
            &lease,
            &serde_json::json!({
                "type": "snapshot", "revision": 1,
                "conversationState": { "cwd": "/project", "turns": [], "requests": [],
                    "turnHistory": { "kind": "canonical", "history": { "isComplete": true,
                        "entitiesByKey": serde_json::Value::Object(entities),
                        "islands": [{ "entries": entries }]
                    }}
                }
            }),
        )
        .unwrap();
    serde_json::to_value(mirror.project(CapabilitySet {
        send: true,
        state: true,
        command: false,
        permissions: false,
        blocking_input: false,
        interrupt: false,
    }))
    .unwrap()
}

/// 附件对象字段集合（任务 1 契约）：序列化后应恰好是这 12 个键。
const ARTIFACT_KEYS: [&str; 12] = [
    "artifactId",
    "kind",
    "source",
    "path",
    "url",
    "fileKey",
    "ordinal",
    "imageIndexInTurn",
    "summary",
    "sourceStatus",
    "changeKind",
    "unavailableReason",
];

/// 从夹具记录的用户输入 / item 独立反推应产出的来源顺序。夹具是已评审证据，
/// 期望由它推导，不维护一份与记录位置对齐的硬编码清单（避免错位后静默通过）。
fn fixture_expected_sources(case: &serde_json::Value) -> Vec<&'static str> {
    fn push_blocks(blocks: &serde_json::Value, out: &mut Vec<&'static str>) {
        for block in blocks.as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("localImage") => out.push("local_image"),
                Some("mention") => out.push("mention"),
                Some("image") => out.push("image_url"),
                _ => {}
            }
        }
    }
    let turn = &case["turn"];
    let items = turn["items"].as_array().cloned().unwrap_or_default();
    let has_formal_user = items.iter().any(|item| {
        item["type"] == "userMessage"
            && item["content"].as_array().is_some_and(|blocks| {
                blocks.iter().any(|block| {
                    matches!(
                        block["type"].as_str(),
                        Some("text" | "localImage" | "mention" | "image")
                    )
                })
            })
    });
    let mut out = Vec::new();
    for item in &items {
        match item["type"].as_str() {
            Some("userMessage") => push_blocks(&item["content"], &mut out),
            Some("imageGeneration") => out.push("image_generation"),
            Some("imageView") => out.push("image_view"),
            Some("fileChange") => out.extend(std::iter::repeat_n(
                "file_change",
                item["changes"].as_array().map_or(0, Vec::len),
            )),
            _ => {}
        }
    }
    if !has_formal_user {
        push_blocks(&turn["params"]["input"], &mut out);
    }
    out
}

#[test]
fn artifacts_extract_all_documented_sources_without_inventing_success() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "fixtures/codex-desktop-ipc/artifacts/cases.synthetic.json"
    ))
    .unwrap();
    let cases = fixture["cases"].as_array().expect("fixture cases");
    assert_eq!(
        cases.len(),
        6,
        "Task 1 夹具固定六个回归组合；增删须先评审证据本身"
    );
    let expected: Vec<(&str, Vec<&str>)> = cases
        .iter()
        .map(|case| {
            (
                case["id"].as_str().expect("case id"),
                fixture_expected_sources(case),
            )
        })
        .collect();
    // 六类来源都必须被夹具覆盖（image_url 是用户 image.url 的独立分支）。
    let covered: std::collections::HashSet<&str> = expected
        .iter()
        .flat_map(|(_, sources)| sources.iter().copied())
        .collect();
    for source in [
        "image_generation",
        "local_image",
        "mention",
        "file_change",
        "image_view",
        "image_url",
    ] {
        assert!(covered.contains(source), "夹具未覆盖来源 {source}");
    }
    for (id, wanted) in &expected {
        let case = cases
            .iter()
            .find(|case| case["id"] == *id)
            .expect("fixture case");
        let p = artifact_projection(case["turn"].clone());
        let artifacts: Vec<&serde_json::Value> = p["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .flat_map(|message| message["artifacts"].as_array().into_iter().flatten())
            .collect();
        let actual: Vec<&str> = artifacts
            .iter()
            .map(|artifact| artifact["source"].as_str().expect("source"))
            .collect();
        assert_eq!(actual, *wanted, "case {id} 的来源顺序与夹具记录不一致");
        for artifact in &artifacts {
            let object = artifact.as_object().expect("artifact object");
            assert_eq!(
                object.len(),
                ARTIFACT_KEYS.len(),
                "case {id} 附件字段集合应与任务 1 契约一致"
            );
            for key in ARTIFACT_KEYS {
                assert!(object.contains_key(key), "case {id} 缺字段 {key}");
            }
            assert!(
                matches!(
                    artifact["kind"].as_str(),
                    Some("image" | "document" | "external_image")
                ),
                "case {id} kind 越界: {artifact}"
            );
        }
    }
    // 夹具未覆盖的组合：同一回合内五类引用 + fileChange 并存；`skill` 必须排除。
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":[
        {"id":"u", "type":"userMessage", "content":[
            {"type":"localImage", "path":"upload.png"},
            {"type":"mention", "name":"notes.md", "path":"notes.md"},
            {"type":"image", "url":"https://example.invalid/figure.png"},
            {"type":"image", "fileId":"secret"},
            {"type":"skill", "path":"ignored/SKILL.md"}]},
        {"id":"gen", "type":"imageGeneration", "savedPath":"generated.png", "revisedPrompt":"prompt"},
        {"id":"change", "type":"fileChange", "status":"invented-status", "changes":[
            {"path":"src/a.ts", "kind":"invented-add"}, {"path":null, "kind":"invented-modify"}]},
        {"id":"view", "type":"imageView", "path":"viewed.png"}]}));
    let artifacts: Vec<&serde_json::Value> = p["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .flat_map(|message| message["artifacts"].as_array().into_iter().flatten())
        .collect();
    let sources: Vec<&str> = artifacts
        .iter()
        .map(|artifact| artifact["source"].as_str().expect("source"))
        .collect();
    assert_eq!(
        sources,
        [
            "local_image",
            "mention",
            "image_url",
            "image_url",
            "image_generation",
            "file_change",
            "file_change",
            "image_view"
        ],
        "同一回合混合来源的投影顺序"
    );
    assert_eq!(
        artifacts[2]["url"], "https://example.invalid/figure.png",
        "HTTP(S) 外链原样保留，不代理下载"
    );
    assert_eq!(artifacts[3]["unavailableReason"], "unresolved_file_id");
    assert!(
        artifacts[3]["path"].is_null() && artifacts[3]["url"].is_null(),
        "纯 fileId 不推测本地路径"
    );
    // 无完成语义证据的状态/变更类型只保留原标量，fileChange 仍是文件 chip；
    // 可预览引用不因“完成度未验证”被标成不可用。
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":[
        {"id":"change", "type":"fileChange", "status":"invented-status", "changes":[
            {"path":"a.png", "kind":"invented-kind"}]},
        {"id":"unknown", "type":"newTool", "output":"/secret/guess.png"}
    ]}));
    let change = &p["messages"][0]["artifacts"][0];
    assert_eq!(change["kind"], "document", "fileChange 图片仍是文件 chip");
    assert_eq!(change["sourceStatus"], "invented-status");
    assert_eq!(change["changeKind"], "invented-kind");
    assert_eq!(change["path"], "a.png");
    assert_eq!(change["fileKey"], "/project/a.png");
    assert_eq!(change["imageIndexInTurn"], serde_json::Value::Null);
    assert_eq!(
        change["unavailableReason"],
        serde_json::Value::Null,
        "可预览引用不因完成度未验证而不可用"
    );
    assert_eq!(p["messages"][1]["text"], "[unsupported item: newTool]");
    assert_eq!(p["messages"][1]["artifacts"], serde_json::json!([]));
    // 原始状态/变更类型同样有界：超限丢弃原文，不截断伪造标量，也不写不可用原因。
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":[
        {"id":"change", "type":"fileChange", "status":"s".repeat(1025),
         "changes":[{"path":"a.ts", "kind":"k".repeat(1025)}]}]}));
    let change = &p["messages"][0]["artifacts"][0];
    assert_eq!(change["kind"], "document");
    assert!(
        change["sourceStatus"].is_null() && change["changeKind"].is_null(),
        "超限原始标量不截断、不猜测语义"
    );
    assert_eq!(change["path"], "a.ts");
    assert_eq!(change["fileKey"], "/project/a.ts");
    assert_eq!(
        change["unavailableReason"],
        serde_json::Value::Null,
        "元数据超限不是预览不可用"
    );
}

#[test]
fn artifacts_mention_kind_follows_allowed_image_extensions() {
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":[
        {"id":"u", "type":"userMessage", "content":[
            {"type":"mention", "name":"photo.PNG", "path":"photo.PNG"},
            {"type":"mention", "name":"report.pdf", "path":"report.pdf"},
            {"type":"mention", "name":"no-path.png"}]}]}));
    let artifacts = p["messages"][0]["artifacts"].as_array().expect("artifacts");
    assert_eq!(
        artifacts[0]["kind"], "image",
        "图片扩展名（大小写不敏感）→ 图片卡"
    );
    assert_eq!(
        artifacts[0]["summary"], "photo.PNG",
        "mention 摘要取 name 原文"
    );
    assert_eq!(artifacts[0]["imageIndexInTurn"], 1);
    assert_eq!(artifacts[1]["kind"], "document");
    assert!(artifacts[1]["imageIndexInTurn"].is_null());
    assert_eq!(artifacts[1]["fileKey"], "/project/report.pdf");
    // 缺路径的图片名不产生本地路径 / 图片编号，仍保留不可用引用。
    assert_eq!(artifacts[2]["kind"], "image");
    assert_eq!(artifacts[2]["unavailableReason"], "missing_path");
    assert!(artifacts[2]["path"].is_null() && artifacts[2]["imageIndexInTurn"].is_null());
    assert_eq!(p["messages"][0]["turnImageCount"], 1);
}

#[test]
fn artifacts_attachment_only_formal_replaces_opening_with_same_identity() {
    let mut turn = serde_json::json!({"turnId":"t", "params":{
        "clientUserMessageId":"client", "input":[{"type":"localImage", "path":"./a.png"}]}, "items":[]});
    let before = artifact_projection(turn.clone());
    let before_messages = before["messages"].as_array().expect("messages");
    assert_eq!(before_messages.len(), 1, "纯附件开场后备必须可见");
    assert_eq!(before_messages[0]["role"], "user");
    assert_eq!(before_messages[0]["text"], "");
    assert_eq!(before_messages[0]["turnId"], "t", "后备也有稳定回合身份");
    assert_eq!(before_messages[0]["artifacts"][0]["source"], "local_image");
    assert_eq!(before_messages[0]["turnImageCount"], 1);
    turn["items"] = serde_json::json!([{"id":"formal", "clientId":"client", "type":"userMessage",
        "content":[{"type":"localImage", "path":"./a.png"}]}]);
    let after = artifact_projection(turn);
    let after_messages = after["messages"].as_array().expect("messages");
    assert_eq!(
        after_messages.len(),
        1,
        "正式项替换后备，不得叠成两条用户消息"
    );
    assert_eq!(
        after_messages[0]["id"], before_messages[0]["id"],
        "同一逻辑消息身份不变"
    );
    assert_eq!(
        after_messages[0]["artifacts"], before_messages[0]["artifacts"],
        "替换后附件身份与内容不变"
    );
    assert_eq!(
        after_messages[0]["artifacts"][0]["fileKey"],
        "/project/a.png"
    );
    assert_eq!(after_messages[0]["text"], "");
}

#[test]
fn artifacts_number_before_tail_window_and_separate_source_ordinals() {
    let mut items = vec![
        serde_json::json!({"id":"u", "type":"userMessage", "content":[
        {"type":"localImage", "path":"upload.png"},
        {"type":"image", "url":"https://example.invalid/a.png"}]}),
        serde_json::json!({"id":"f", "type":"fileChange", "changes":[{"path":"f.png"}]}),
    ];
    for i in 0..501 {
        items.push(serde_json::json!({"id":format!("g{i}"), "type":"imageGeneration", "savedPath":format!("g{i}.png")}));
    }
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":items}));
    let messages = p["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 500, "尾窗最多 500 条");
    assert_eq!(messages[0]["id"], "g1", "丢弃更早三条，保留最新 500 条");
    // 编号在完整 canonical 顺序上统计：g0 被裁掉仍占第 1 个生成图序号 / 第 2 张图。
    assert_eq!(messages[0]["artifacts"][0]["source"], "image_generation");
    assert_eq!(
        messages[0]["artifacts"][0]["artifactId"], "g1/artifact/0",
        "尾窗裁剪不改变附件身份"
    );
    assert_eq!(
        messages[0]["artifacts"][0]["ordinal"], 2,
        "来源序号按生成图自身计数"
    );
    assert_eq!(
        messages[0]["artifacts"][0]["imageIndexInTurn"], 3,
        "回合图片索引与来源序号互不混用"
    );
    assert_eq!(messages[0]["turnImageCount"], 502);
    assert_eq!(messages[499]["artifacts"][0]["imageIndexInTurn"], 502);
    assert_eq!(p["truncated"], true);
}

#[test]
fn artifacts_missing_and_unsupported_references_have_bounded_reasons() {
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":[
        {"id":"u", "type":"userMessage", "content":[
            {"type":"localImage", "path":"  "}, {"type":"mention", "name":"missing.pdf"},
            {"type":"image", "fileId":"secret-id"},
            {"type":"image"},
            {"type":"image", "url":format!("data:image/png;base64,{}", "A".repeat(2_000_000))},
            {"type":"image", "url":"file:///secret.png"},
            {"type":"image", "url":"https://example.invalid/a.png"},
            {"type":"image", "url":format!("https://example.invalid/{}", "a".repeat(16 * 1024))},
            {"type":"skill", "path":"not-a-mention.md"}]}]}));
    let message = &p["messages"][0];
    let a = message["artifacts"].as_array().expect("artifacts");
    assert_eq!(a.len(), 8, "skill 不因与 mention 共用字段而扩张为附件");
    for (i, reason) in [
        (0, "missing_path"),
        (1, "missing_path"),
        (2, "unresolved_file_id"),
        (3, "missing_url"),
        (4, "data_url"),
        (5, "unsupported_url_scheme"),
        (7, "url_too_long"),
    ] {
        assert_eq!(a[i]["unavailableReason"], reason, "artifact {i}");
        assert!(a[i]["path"].is_null() && a[i]["url"].is_null() && a[i]["fileKey"].is_null());
        assert!(
            a[i]["imageIndexInTurn"].is_null(),
            "不可用图片不占回合图片索引"
        );
    }
    assert_eq!(a[6]["kind"], "external_image");
    assert_eq!(a[6]["url"], "https://example.invalid/a.png");
    assert_eq!(a[6]["unavailableReason"], serde_json::Value::Null);
    assert!(a[6]["imageIndexInTurn"].is_null(), "外链不占图片卡限额");
    assert_eq!(message["turnImageCount"], 0, "不可用引用不算图片卡");
    // data URL 原文（2 MB 的 A）与超长 URL 不进入 DTO；纯 fileId 也不复制。
    let serialized = serde_json::to_string(&p).unwrap();
    assert!(serialized.len() < 10_000, "投影体积与输入 base64/URL 无关");
    assert!(!serialized.contains("data:image/png;base64"));
    assert!(!serialized.contains("secret-id"));
}

#[test]
fn artifacts_bound_fields_counts_and_preserve_full_turn_image_count() {
    let mut content = vec![
        serde_json::json!({"type":"mention", "name":"图".repeat(1100), "path":"ok.md"}),
        serde_json::json!({"type":"localImage", "path":"x".repeat(16 * 1024 + 1)}),
        serde_json::json!({"type":"localImage", "path":"p".repeat(16 * 1024)}),
    ];
    for i in 0..130 {
        content.push(serde_json::json!({"type":"localImage", "path":format!("{i}.png")}));
    }
    let p = artifact_projection(
        serde_json::json!({"turnId":"t", "items":[{"id":"u", "type":"userMessage", "content":content}]}),
    );
    let m = &p["messages"][0];
    assert_eq!(
        m["artifacts"].as_array().unwrap().len(),
        128,
        "每消息最多 128 个附件"
    );
    assert_eq!(m["omittedArtifactCount"], 5, "溢出只计数，不复制字段");
    assert_eq!(
        m["turnImageCount"], 131,
        "总数按完整回合的可展示图片统计（不含超长路径那条）"
    );
    assert_eq!(
        m["artifacts"][0]["summary"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        1024,
        "摘要按 Unicode 字符截到 1024"
    );
    assert_eq!(
        m["artifacts"][0]["unavailableReason"],
        serde_json::Value::Null,
        "摘要截断不是预览不可用，路径/身份键可用的引用保持可渲染"
    );
    assert_eq!(m["artifacts"][0]["path"], "ok.md");
    assert_eq!(m["artifacts"][0]["fileKey"], "/project/ok.md");
    assert_eq!(m["artifacts"][1]["unavailableReason"], "path_too_long");
    assert!(m["artifacts"][1]["path"].is_null());
    assert!(
        m["artifacts"][1]["imageIndexInTurn"].is_null(),
        "路径不可用的图片不占回合图片索引"
    );
    assert_eq!(m["artifacts"][2]["unavailableReason"], "file_key_too_long");
    assert!(m["artifacts"][2]["fileKey"].is_null());
    assert_eq!(
        m["artifacts"][2]["imageIndexInTurn"], 1,
        "路径可用但身份键超限仍可作为图片卡显示"
    );
    assert_eq!(m["artifacts"][127]["imageIndexInTurn"], 126);
    assert_eq!(
        p["truncated"], false,
        "128 条/消息是服务端附件预算，不能冒充尾窗截断"
    );
}

#[test]
fn artifacts_serialized_budget_counts_escaping_and_latest_metadata() {
    // 引号在 JSON 里转义为 2 字节：按 text.len() 累计会低估一半，尾窗按实际
    // 序列化字节计。
    let items: Vec<_> = (0..4).map(|i| serde_json::json!({"type":"agentMessage", "id":format!("a{i}"), "text":"\"".repeat(200_000)})).collect();
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":items}));
    let messages = p["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 2, "4×400 KB（转义后）只容得下最新 2 条");
    assert_eq!(messages[1]["id"], "a3");
    assert!(serde_json::to_vec(messages).unwrap().len() <= 1024 * 1024);
    assert_eq!(p["truncated"], true, "丢弃更早消息必须显式标记");
    // 最新条 128 个超大路径附件自身 > 1 MiB：保底保留最新条，超限附件按服务端
    // 预算省略并计数；较早消息因预算被丢弃。不能把省略说成 UI 的 12 图限额。
    let content: Vec<_> = (0..128).map(|_| serde_json::json!({"type":"localImage", "path":format!("/{}.png", "x".repeat(12_000))})).collect();
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":[
        {"id":"old", "type":"agentMessage", "text":"o".repeat(100_000)},
        {"id":"latest", "type":"userMessage", "content":content}]}));
    let messages = p["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1, "较早条被字节预算丢弃，最新条保底保留");
    assert_eq!(messages[0]["id"], "latest");
    assert!(
        messages[0]["omittedArtifactCount"].as_u64().unwrap() > 0,
        "被预算裁掉的附件必须计数"
    );
    assert_eq!(p["truncated"], true);
    assert!(
        serde_json::to_vec(messages).unwrap().len() <= 1024 * 1024,
        "按实际序列化字节守 1 MiB 预算"
    );
}

#[test]
fn artifacts_long_summary_keeps_image_cards_renderable() {
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":[
        {"id":"u", "type":"userMessage", "content":[
            {"type":"text", "text":"长".repeat(1100)},
            {"type":"localImage", "path":"upload.png"}]},
        {"id":"gen", "type":"imageGeneration", "savedPath":"generated.png",
         "revisedPrompt":"p".repeat(1100), "status":"synthetic-complete"}]}));
    let messages = p["messages"].as_array().expect("messages");
    let artifacts: Vec<&serde_json::Value> = messages
        .iter()
        .flat_map(|message| message["artifacts"].as_array().into_iter().flatten())
        .collect();
    assert_eq!(artifacts.len(), 2);
    for artifact in &artifacts {
        assert_eq!(
            artifact["summary"].as_str().unwrap().chars().count(),
            1024,
            "摘要按 Unicode 字符有界"
        );
        assert_eq!(
            artifact["unavailableReason"],
            serde_json::Value::Null,
            "摘要/状态有界截断不得把可预览引用标成不可用"
        );
        assert!(
            artifact["path"].as_str().is_some() && artifact["fileKey"].as_str().is_some(),
            "可预览引用必须保留路径与身份键"
        );
    }
    assert_eq!(artifacts[0]["kind"], "image");
    assert_eq!(artifacts[0]["path"], "upload.png");
    assert_eq!(artifacts[0]["fileKey"], "/project/upload.png");
    assert_eq!(artifacts[0]["imageIndexInTurn"], 1);
    assert_eq!(artifacts[1]["path"], "generated.png");
    assert_eq!(artifacts[1]["fileKey"], "/project/generated.png");
    assert_eq!(artifacts[1]["sourceStatus"], "synthetic-complete");
    assert_eq!(artifacts[1]["imageIndexInTurn"], 2);
}

#[test]
fn artifacts_opening_fallback_survives_empty_formal_user_content() {
    let p = artifact_projection(serde_json::json!({"turnId":"t", "params":{
        "clientUserMessageId":"client",
        "input":[{"type":"text", "text":"开场正文"}]},
        "items":[{"id":"formal", "type":"userMessage", "content":[]}]}));
    let messages = p["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1, "空 content 的正式项不得压掉开场后备");
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["text"], "开场正文");
    assert_eq!(messages[0]["id"], "t/opening/client");
}

#[test]
fn artifacts_opening_fallback_survives_skill_only_formal_user_content() {
    let p = artifact_projection(serde_json::json!({"turnId":"t", "params":{
        "clientUserMessageId":"client",
        "input":[{"type":"text", "text":"开场正文"}]},
        "items":[{"id":"formal", "clientId":"client", "type":"userMessage",
                  "content":[{"type":"skill", "name":"x", "path":"SKILL.md"}]}]}));
    let messages = p["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1, "skill-only 正式项不得压掉开场后备");
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["text"], "开场正文");
    assert_eq!(messages[0]["id"], "t/opening/client");
}

#[test]
fn artifacts_popping_newest_artifacts_does_not_mark_window_truncated() {
    let content: Vec<_> = (0..128)
        .map(|_| {
            serde_json::json!({"type":"localImage", "path":format!("/{}.png", "x".repeat(12_000))})
        })
        .collect();
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":[
        {"id":"latest", "type":"userMessage", "content":content}]}));
    let messages = p["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1);
    let artifacts = messages[0]["artifacts"].as_array().expect("artifacts");
    assert!(artifacts.len() < 128, "单条超预算时必须裁掉附件元数据");
    assert!(
        messages[0]["omittedArtifactCount"].as_u64().unwrap() > 0,
        "被裁附件必须计数"
    );
    assert_eq!(
        p["truncated"], false,
        "只省略消息内附件不是消息窗口截断，横幅不得误报"
    );
}

#[test]
fn artifacts_turn_numbering_and_omitted_counts_are_isolated_per_turn() {
    let p = artifact_projection_turns(vec![
        (
            "turnA",
            serde_json::json!({"turnId":"turnA", "items":[
                {"id":"ua", "type":"userMessage", "content":[
                    {"type":"localImage", "path":"a1.png"},
                    {"type":"localImage", "path":"a2.png"}]},
                {"id":"fa", "type":"fileChange", "changes":[
                    {"path":"a.ts"}, {"path":"b.ts"}]}]}),
        ),
        (
            "turnB",
            serde_json::json!({"turnId":"turnB", "items":[
                {"id":"ub", "type":"userMessage", "content":[
                    {"type":"localImage", "path":"b1.png"}]},
                {"id":"fb", "type":"fileChange", "changes":[{"path":"c.ts"}]}]}),
        ),
    ]);
    let messages = p["messages"].as_array().expect("messages");
    let turn_artifacts = |turn_id: &str| -> Vec<&serde_json::Value> {
        messages
            .iter()
            .filter(|message| message["turnId"] == turn_id)
            .flat_map(|message| message["artifacts"].as_array().into_iter().flatten())
            .collect()
    };
    let a = turn_artifacts("turnA");
    let b = turn_artifacts("turnB");
    assert_eq!(a.len(), 4);
    assert_eq!(b.len(), 2);
    // 每个回合的来源序号从 1 独立开始，不跨回合串号。
    assert_eq!(a[0]["ordinal"], 1);
    assert_eq!(a[1]["ordinal"], 2);
    assert_eq!(a[2]["ordinal"], 1);
    assert_eq!(a[3]["ordinal"], 2);
    assert_eq!(b[0]["ordinal"], 1);
    assert_eq!(b[1]["ordinal"], 1);
    // 图片索引与总数按回合各自统计。
    assert_eq!(a[0]["imageIndexInTurn"], 1);
    assert_eq!(a[1]["imageIndexInTurn"], 2);
    assert_eq!(b[0]["imageIndexInTurn"], 1);
    for (turn_id, expected_images) in [("turnA", 2), ("turnB", 1)] {
        for message in messages.iter().filter(|m| m["turnId"] == turn_id) {
            assert_eq!(message["turnImageCount"], expected_images, "{turn_id}");
            assert_eq!(message["omittedArtifactCount"], 0, "{turn_id}");
        }
    }
}

#[test]
fn artifacts_serialized_window_counts_commas_for_retained_non_newest_message() {
    use multi_agents_manager_lib::services::codex_desktop_ipc::types::ProjectedMessage;
    // 先量出 agentMessage 的固定序列化开销（id "old" 与 "new" 等长，文本为 ASCII
    // 单字节、无转义），再把非最新条长度精确放到“含逗号刚好等于 1 MiB”的边界。
    let base = serde_json::to_vec(&ProjectedMessage {
        id: "old".into(),
        role: "assistant".into(),
        kind: "agentMessage".into(),
        text: String::new(),
        ts: None,
        turn_id: Some("t".into()),
        turn_status: None,
        command_execution: None,
        artifacts: Vec::new(),
        turn_image_count: 0,
        omitted_artifact_count: 0,
        interaction_answer: None,
        interaction_answers: Vec::new(),
    })
    .unwrap()
    .len();
    let newest_text = 1_000;
    let newest_bytes = base + newest_text;
    // 2（数组括号）+ 最新条 + 1（逗号）+ 非最新条 == 1 MiB。
    let older_text = 1024 * 1024 - 2 - newest_bytes - 1 - base;

    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":[
        {"id":"old", "type":"agentMessage", "text":"y".repeat(older_text)},
        {"id":"new", "type":"agentMessage", "text":"z".repeat(newest_text)}]}));
    let messages = p["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 2, "含逗号刚好落在预算内的非最新条必须保留");
    assert_eq!(messages[0]["id"], "old");
    assert_eq!(messages[1]["id"], "new");
    let byte_len = serde_json::to_vec(messages).unwrap().len();
    assert_eq!(
        byte_len,
        1024 * 1024,
        "尾窗按含数组逗号的真实序列化字节精确计数"
    );
    assert_eq!(p["truncated"], false);

    // 非最新条再多 1 字节：含逗号后越过预算，必须丢弃它并标 truncated。
    let p = artifact_projection(serde_json::json!({"turnId":"t", "items":[
        {"id":"old", "type":"agentMessage", "text":"y".repeat(older_text + 1)},
        {"id":"new", "type":"agentMessage", "text":"z".repeat(newest_text)}]}));
    let messages = p["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1, "逗号参与预算后，超 1 字节即丢旧条");
    assert_eq!(messages[0]["id"], "new");
    assert_eq!(p["truncated"], true);
}

#[test]
fn artifacts_old_message_payload_defaults_new_fields() {
    use multi_agents_manager_lib::services::codex_desktop_ipc::types::ProjectedMessage;
    let m: ProjectedMessage = serde_json::from_value(serde_json::json!({"id":"old", "role":"user", "kind":"userMessage", "text":"old text", "ts":null})).unwrap();
    let m = serde_json::to_value(m).unwrap();
    assert_eq!(m["artifacts"], serde_json::json!([]));
    assert_eq!(m["turnId"], serde_json::Value::Null);
    assert_eq!(
        m.get("turnStatus"),
        None,
        "T15：缺省状态整个字段省略，保持旧载荷形状"
    );
    assert_eq!(m["turnImageCount"], 0);
    assert_eq!(m["omittedArtifactCount"], 0);
}

/// T15 兼容性：旧客户端（不认识 `turnStatus`）仍能反序列化新载荷；旧载荷缺
/// `turnStatus` 得到 None（不猜测）。两个方向都在此钉死。
#[test]
fn turn_status_field_is_backward_compatible_in_both_directions() {
    use multi_agents_manager_lib::services::codex_desktop_ipc::types::ProjectedMessage;
    // 旧载荷（服务端升级前）→ 新客户端：None。
    let old_payload = serde_json::json!({
        "id": "m-old", "role": "assistant", "kind": "agentMessage",
        "text": "old", "ts": null, "turnId": "t1"
    });
    let old: ProjectedMessage = serde_json::from_value(old_payload).unwrap();
    assert_eq!(old.turn_status, None);
    // 新载荷（含 turnStatus）→ 旧客户端结构体（无该字段）：serde 默认忽略未知字段，
    // 旧端不崩、不臆造终态。
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OldClientMessage {
        id: String,
        role: String,
        kind: String,
        text: String,
        #[serde(default)]
        turn_id: Option<String>,
    }
    let new_payload = serde_json::json!({
        "id": "m-new", "role": "assistant", "kind": "agentMessage",
        "text": "new", "ts": null, "turnId": "t2", "turnStatus": "interrupted"
    });
    let new: ProjectedMessage = serde_json::from_value(new_payload.clone()).unwrap();
    assert_eq!(new.turn_status.as_deref(), Some("interrupted"));
    let old_view: OldClientMessage = serde_json::from_value(serde_json::to_value(&new).unwrap())
        .expect("旧客户端必须忽略未知 turnStatus");
    assert_eq!(old_view.id, "m-new");
    assert_eq!(old_view.role, "assistant");
    assert_eq!(old_view.kind, "agentMessage");
    assert_eq!(old_view.text, "new");
    assert_eq!(old_view.turn_id.as_deref(), Some("t2"));
    // 旧客户端看不到任何终态结论（结构体里没有该字段）——不会把未知当成功。
}

// ============================================================
// 任务 4：同代只读消息分页（ThreadMirror::messages_page）
//
// 夹具全部合成，只证明分页契约（游标/代际/预算/状态），不冒充 Desktop 实机字段证据。
// ============================================================

mod messages_page {
    use multi_agents_manager_lib::services::codex_desktop_ipc::{
        mirror::{
            MirrorLedger, ThreadMirror, MESSAGES_PAGE_BYTES, MESSAGES_PAGE_LIMIT,
            PROJECTION_TAIL_BYTES,
        },
        types::{
            CapabilitySet, MessagesPage, MessagesPageStatus, OwnerLease, ProjectedMessage,
            ThreadKey, ThreadProjection,
        },
    };
    use std::sync::{Arc, Mutex as StdMutex};

    fn key() -> ThreadKey {
        ThreadKey {
            host_id: "local".into(),
            thread_id: "page-thread".into(),
        }
    }

    fn lease(epoch: u64, generation: u64) -> OwnerLease {
        OwnerLease {
            key: key(),
            client_id: "owner-1".into(),
            epoch,
            generation,
        }
    }

    fn caps() -> CapabilitySet {
        CapabilitySet {
            send: true,
            state: true,
            command: false,
            permissions: false,
            blocking_input: false,
            interrupt: false,
        }
    }

    fn snapshot(rev: u64, state: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "type": "snapshot", "revision": rev, "conversationState": state
        })
    }

    fn state_of_items(items: serde_json::Value) -> serde_json::Value {
        state_of_items_with_status(items, "completed")
    }

    /// 单 Turn 夹具，可指定该 Turn 的状态（活动 Turn 用 `inProgress`）。
    fn state_of_items_with_status(items: serde_json::Value, status: &str) -> serde_json::Value {
        serde_json::json!({
            "turns": [], "requests": [],
            "threadRuntimeStatus": { "type": "idle" },
            "turnHistory": { "kind": "canonical", "history": {
                "isComplete": true,
                "entitiesByKey": {
                    "turn:t1": { "turnId": "t1", "status": status, "items": items }
                },
                "islands": [{ "entries": [{ "key": "turn:t1", "value": "turn:t1" }] }]
            }}
        })
    }

    fn state_with_ids(ids: &[&str]) -> serde_json::Value {
        state_with_ids_status(ids, "completed")
    }

    /// 单 Turn 夹具（可指定状态）：活动 Turn 用 `inProgress`。
    fn state_with_ids_status(ids: &[&str], status: &str) -> serde_json::Value {
        let items: Vec<serde_json::Value> = ids
            .iter()
            .map(|id| serde_json::json!({ "type": "agentMessage", "id": id, "text": format!("text-{id}") }))
            .collect();
        state_of_items_with_status(serde_json::json!(items), status)
    }

    fn mirror_with_ids_status(ids: &[&str], status: &str) -> ThreadMirror {
        let mut m = ThreadMirror::new(key());
        m.apply(
            &lease(1, 1),
            &snapshot(1, state_with_ids_status(ids, status)),
        )
        .expect("snapshot");
        m
    }

    fn mirror_with_ids(ids: &[&str]) -> ThreadMirror {
        let mut m = ThreadMirror::new(key());
        m.apply(&lease(1, 1), &snapshot(1, state_with_ids(ids)))
            .expect("snapshot");
        m
    }

    fn message_ids(messages: &[ProjectedMessage]) -> Vec<String> {
        messages.iter().map(|m| m.id.clone()).collect()
    }

    fn page(mirror: &ThreadMirror, cursor: Option<&str>, token: &str) -> MessagesPage {
        mirror.messages_page(cursor, token, MESSAGES_PAGE_LIMIT)
    }

    fn projection(mirror: &ThreadMirror) -> ThreadProjection {
        mirror.project(caps())
    }

    /// 多 Turn 夹具：一个 island 里按 t1..tN 顺序引用实体（canonical 旧 → 新）。
    fn state_of_turns(turns: &[(String, Vec<serde_json::Value>)]) -> serde_json::Value {
        let mut entities = serde_json::Map::new();
        let mut entries = Vec::new();
        for (turn_id, items) in turns {
            let key = format!("turn:{turn_id}");
            entities.insert(
                key.clone(),
                serde_json::json!({ "turnId": turn_id, "status": "completed", "items": items }),
            );
            entries.push(serde_json::json!({ "key": key, "value": key }));
        }
        serde_json::json!({
            "turns": [], "requests": [],
            "threadRuntimeStatus": { "type": "idle" },
            "turnHistory": { "kind": "canonical", "history": {
                "isComplete": true,
                "entitiesByKey": entities,
                "islands": [{ "entries": entries }]
            }}
        })
    }

    fn turn(id: &str, items: Vec<serde_json::Value>) -> (String, Vec<serde_json::Value>) {
        (id.to_string(), items)
    }

    /// 多 Turn 夹具：把**最后一个** Turn 标成 `inProgress`——活动 Turn 的真实形态
    /// （流式补全只发生在活动 Turn 的末条消息上）。
    fn state_of_turns_last_active(turns: &[(String, Vec<serde_json::Value>)]) -> serde_json::Value {
        let mut state = state_of_turns(turns);
        let key = format!("turn:{}", turns.last().expect("至少一个 Turn").0);
        state["turnHistory"]["history"]["entitiesByKey"][key.as_str()]["status"] =
            serde_json::json!("inProgress");
        state
    }

    /// 覆盖若干 Turn 的状态（`None` = 删掉 status 字段，模拟未知/旧载荷）。
    fn override_turn_status(state: &mut serde_json::Value, overrides: &[(&str, Option<&str>)]) {
        for (turn_id, status) in overrides {
            let key = format!("turn:{turn_id}");
            let entity = state["turnHistory"]["history"]["entitiesByKey"]
                .get_mut(key.as_str())
                .and_then(serde_json::Value::as_object_mut)
                .unwrap_or_else(|| panic!("夹具缺少 Turn {turn_id}"));
            match status {
                Some(value) => {
                    entity.insert("status".to_string(), serde_json::json!(value));
                }
                None => {
                    entity.remove("status");
                }
            }
        }
    }

    fn agent(id: &str, text: &str) -> serde_json::Value {
        serde_json::json!({ "type": "agentMessage", "id": id, "text": text })
    }

    fn user(id: &str, text: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "userMessage", "id": id,
            "content": [{ "type": "text", "text": text }]
        })
    }

    fn mirror_of(state: serde_json::Value) -> ThreadMirror {
        let mut mirror = ThreadMirror::new(key());
        mirror
            .apply(&lease(1, 1), &snapshot(1, state))
            .expect("snapshot");
        mirror
    }

    fn patch(
        mirror: &mut ThreadMirror,
        base_revision: u64,
        revision: u64,
        patches: serde_json::Value,
    ) {
        mirror
            .apply(
                &lease(1, 1),
                &serde_json::json!({
                    "type": "patches",
                    "baseRevision": base_revision,
                    "revision": revision,
                    "patches": patches
                }),
            )
            .expect("patch");
    }

    /// 600 条 / 60 个 Turn（每 Turn 10 条）：尾窗 500 条饱和，dropped = 100。
    fn turns_000_to_599() -> Vec<(String, Vec<serde_json::Value>)> {
        (0..60)
            .map(|turn_index| {
                let items: Vec<serde_json::Value> = (0..10)
                    .map(|offset| {
                        let index = turn_index * 10 + offset;
                        agent(&format!("m{index:03}"), &format!("text-m{index:03}"))
                    })
                    .collect();
                (format!("t{}", turn_index + 1), items)
            })
            .collect()
    }

    /// T15 红灯（投影缺失）：Desktop canonical Turn 实有 `status`，而 Web 投影此前
    /// 只下发 `turnId`——外层折叠无法区分 completed / failed / interrupted /
    /// inProgress。本用例先按 wire JSON 断言（字段尚未存在时以 Null 失败），
    /// 实现后转绿；缺状态/状态冲突必须是 Null，不得猜成 completed。
    #[test]
    fn turn_status_is_projected_per_message_and_never_guessed() {
        let mut state = state_of_turns(&[
            turn("t-ok", vec![user("u-ok", "hi"), agent("a-ok", "done")]),
            turn("t-run", vec![agent("a-run", "working")]),
            turn("t-fail", vec![agent("a-fail", "failed")]),
            turn("t-stop", vec![agent("a-stop", "interrupted")]),
            turn("t-cancel", vec![agent("a-cancel", "cancelled")]),
            turn("t-missing", vec![agent("a-missing", "unknown")]),
            turn("t-dup", vec![agent("a-dup-a", "copy a")]),
        ]);
        override_turn_status(
            &mut state,
            &[
                ("t-ok", Some("completed")),
                ("t-run", Some("inProgress")),
                ("t-fail", Some("failed")),
                ("t-stop", Some("interrupted")),
                ("t-cancel", Some("cancelled")),
                ("t-missing", None),
                ("t-dup", Some("completed")),
            ],
        );
        // 键迁移双引用窗口：同一 turnId 两个被引用副本状态冲突 → 不得猜任一状态。
        {
            let entities = state["turnHistory"]["history"]["entitiesByKey"]
                .as_object_mut()
                .expect("entities");
            entities.insert(
                "tail:0:local:t-dup".to_string(),
                serde_json::json!({
                    "turnId": "t-dup", "status": "failed",
                    "items": [{ "type": "agentMessage", "id": "a-dup-b", "text": "copy b" }]
                }),
            );
            let entries = state["turnHistory"]["history"]["islands"][0]["entries"]
                .as_array_mut()
                .expect("entries");
            entries.push(serde_json::json!({
                "key": "tail:0:local:t-dup", "value": "tail:0:local:t-dup"
            }));
        }
        let mirror = mirror_of(state);
        let v = serde_json::to_value(projection(&mirror)).expect("projection json");
        let messages = v["messages"].as_array().expect("messages");
        let status = |id: &str| {
            messages
                .iter()
                .find(|m| m["id"] == id)
                .unwrap_or_else(|| panic!("缺少消息 {id}"))["turnStatus"]
                .clone()
        };
        assert_eq!(status("u-ok"), serde_json::json!("completed"));
        assert_eq!(status("a-ok"), serde_json::json!("completed"));
        assert_eq!(status("a-run"), serde_json::json!("inProgress"));
        assert_eq!(status("a-fail"), serde_json::json!("failed"));
        assert_eq!(status("a-stop"), serde_json::json!("interrupted"));
        assert_eq!(
            status("a-cancel"),
            serde_json::json!("cancelled"),
            "原始状态标量原样透出（不映射为成功/失败）"
        );
        assert_eq!(
            status("a-missing"),
            serde_json::Value::Null,
            "缺 status 不得猜成 completed"
        );
        assert_eq!(
            status("a-dup-a"),
            serde_json::Value::Null,
            "同 turnId 状态冲突不得任选其一"
        );
        assert_eq!(status("a-dup-b"), serde_json::Value::Null);
    }

    /// T15：同一回合在实时尾窗与历史页上的身份/状态必须一致（两路共用同一
    /// canonical 投影器）；重复取页不重复、不换身份。
    #[test]
    fn turn_identity_and_status_agree_between_tail_and_history_page() {
        let mut state = state_of_turns(&[
            turn("t1", vec![user("u1", "a"), agent("a1", "b")]),
            turn("t2", vec![user("u2", "c"), agent("a2", "d")]),
        ]);
        override_turn_status(
            &mut state,
            &[("t1", Some("completed")), ("t2", Some("inProgress"))],
        );
        let mirror = mirror_of(state);
        let tail = projection(&mirror);
        let tail_status = |id: &str| {
            tail.messages
                .iter()
                .find(|m| m.id == id)
                .unwrap_or_else(|| panic!("尾窗缺少 {id}"))
                .clone()
        };
        // 页严格在 u2 之前 = t1 的两条（ready，非空）。
        let first = page(&mirror, Some("u2"), &tail.history_token);
        assert_eq!(first.status, MessagesPageStatus::Ready);
        assert_eq!(message_ids(&first.messages), ["u1", "a1"]);
        for message in &first.messages {
            let live = tail_status(&message.id);
            assert_eq!(message.turn_id, live.turn_id, "历史/实时回合身份一致");
            assert_eq!(message.turn_status, live.turn_status, "历史/实时状态一致");
            assert_eq!(message.turn_status.as_deref(), Some("completed"));
        }
        // 重复取同一页：id/顺序/回合事实完全一致（不重复归组、不漂移）。
        let again = page(&mirror, Some("u2"), &tail.history_token);
        assert_eq!(message_ids(&again.messages), message_ids(&first.messages));
        assert_eq!(again.messages, first.messages);
    }

    /// T15：回合从 inProgress 转终态只改变状态事实，**不得**使已翻出的历史页 token
    /// 失效（状态不进入内容指纹）；新页仍可用旧 token 读取且状态已更新。
    #[test]
    fn turn_status_transition_does_not_invalidate_history_pages() {
        let mut mirror = mirror_of(state_of_turns_last_active(&[turn(
            "t1",
            vec![user("u1", "a"), agent("a1", "b")],
        )]));
        let before = projection(&mirror);
        assert_eq!(
            before.messages[0].turn_status.as_deref(),
            Some("inProgress")
        );
        let token = before.history_token.clone();
        let first = page(&mirror, Some("a1"), &token);
        assert_eq!(first.status, MessagesPageStatus::Ready);
        assert_eq!(first.messages[0].turn_status.as_deref(), Some("inProgress"));

        // 活动 Turn 结算：只改 status。
        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([{
                "op": "replace",
                "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "status"],
                "value": "completed"
            }]),
        );
        let after = projection(&mirror);
        assert_eq!(
            after.history_token, token,
            "状态迁移不得改写历史代际（旧页仍有效）"
        );
        let second = page(&mirror, Some("a1"), &token);
        assert_eq!(
            second.status,
            MessagesPageStatus::Ready,
            "旧 token 仍可读同一页"
        );
        assert_eq!(message_ids(&second.messages), ["u1"]);
        assert_eq!(
            second.messages[0].turn_status.as_deref(),
            Some("completed"),
            "同一身份的消息读到新终态，不重复出新消息"
        );
    }

    /// 页边界：不含游标自身、canonical 顺序、连续翻页不重复不跳过；空历史与真正
    /// 到头返回 end。
    #[test]
    fn page_boundaries_are_contiguous_and_exclude_cursor() {
        let ids: Vec<String> = (0..600).map(|i| format!("m{i:03}")).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mirror = mirror_with_ids(&refs);
        let p1 = projection(&mirror);
        assert_eq!(p1.messages.len(), 500, "尾窗最多 500 条");
        assert_eq!(p1.messages[0].id, "m100");
        assert!(p1.truncated);
        assert!(!p1.history_token.is_empty(), "投影必须带历史代际 token");

        let cursor = p1.messages[0].id.clone();
        let first = page(&mirror, Some(cursor.as_str()), &p1.history_token);
        assert_eq!(first.status, MessagesPageStatus::Ready);
        assert_eq!(first.revision, Some(1));
        assert_eq!(first.reason_code, None);
        assert_eq!(
            message_ids(&first.messages),
            (50..100).map(|i| format!("m{i:03}")).collect::<Vec<_>>()
        );
        assert!(
            first.messages.iter().all(|m| m.id != cursor),
            "页不含游标自身"
        );
        assert_eq!(
            first.next_before.as_deref(),
            Some("m050"),
            "nextBefore 是页内最早条"
        );
        assert!(
            first.messages.windows(2).all(|w| w[0].id < w[1].id),
            "canonical 顺序（旧 → 新）"
        );

        // 连续翻页：直到 end；各页倒序拼接后必须与完整 canonical 历史逐条一致。
        let mut pages = vec![message_ids(&p1.messages), message_ids(&first.messages)];
        let (mut cursor, mut token) = (
            first.next_before.clone().expect("nextBefore"),
            first.history_token.clone(),
        );
        let mut ended = false;
        for _ in 0..16 {
            let next = page(&mirror, Some(cursor.as_str()), &token);
            if next.status == MessagesPageStatus::End {
                assert!(next.messages.is_empty(), "end 不带消息");
                assert_eq!(next.next_before, None);
                ended = true;
                break;
            }
            assert_eq!(next.status, MessagesPageStatus::Ready);
            assert!(!next.messages.is_empty());
            assert!(next.messages.iter().all(|m| m.id != cursor));
            assert_eq!(
                next.next_before.as_deref(),
                Some(next.messages[0].id.as_str())
            );
            pages.push(message_ids(&next.messages));
            cursor = next.next_before.clone().expect("nextBefore");
            token = next.history_token.clone();
        }
        assert!(ended, "600 条 / 每页 50 必然走到 end");
        let mut flattened = Vec::new();
        for page_ids in pages.iter().rev() {
            flattened.extend(page_ids.iter().cloned());
        }
        assert_eq!(
            flattened, ids,
            "连续翻页不重复、不跳过，覆盖完整 canonical 历史"
        );
    }

    /// 超 1 MiB 的单条：不得丢弃、不得伪装成完整页；截头 + 显式标记，且后续仍可翻页。
    #[test]
    fn page_single_oversized_message_is_trimmed_and_still_pages() {
        let original_chars = PROJECTION_TAIL_BYTES / 3 + 1000; // 3 B/char → > 1 MiB
        let big = "汉".repeat(original_chars);
        let state = state_of_items(serde_json::json!([
            { "type": "agentMessage", "id": "m0", "text": "small" },
            { "type": "agentMessage", "id": "big1", "text": big },
            { "type": "agentMessage", "id": "m2", "text": "after" },
            { "type": "agentMessage", "id": "m3", "text": "newest" }
        ]));
        let mut mirror = ThreadMirror::new(key());
        mirror.apply(&lease(1, 1), &snapshot(1, state)).unwrap();
        let p = projection(&mirror);
        // 尾窗只留得下最新两条（big1 自身超 1 MiB 被尾窗丢弃）——分页必须能取回它。
        assert_eq!(message_ids(&p.messages), ["m2", "m3"]);

        let first = page(&mirror, Some("m2"), &p.history_token);
        assert_eq!(first.status, MessagesPageStatus::Ready);
        assert_eq!(
            message_ids(&first.messages),
            ["big1"],
            "超大单条不得静默丢弃，也不得把旧条混进来冒充"
        );
        assert_eq!(
            first.reason_code.as_deref(),
            Some("page_truncated"),
            "内容被裁剪必须显式上报（不能假装完整）"
        );
        let text = &first.messages[0].text;
        assert!(
            text.starts_with("DISPLAY_TRUNCATED: "),
            "沿用展示截断标记: {text}"
        );
        assert!(text.ends_with(&format!("…已截断，原文共 {original_chars} 字符")));
        assert!(text.len() < big.len());
        assert!(
            serde_json::to_vec(&first.messages).unwrap().len() <= MESSAGES_PAGE_BYTES,
            "页 messages 序列化体积必须 ≤ 1 MiB"
        );
        assert_eq!(first.next_before.as_deref(), Some("big1"));

        // 仍能继续往前翻（省略只影响该条正文，不切断游标链）。
        let second = page(&mirror, Some("big1"), &first.history_token);
        assert_eq!(second.status, MessagesPageStatus::Ready);
        assert_eq!(message_ids(&second.messages), ["m0"]);
        assert_eq!(second.reason_code, None);
        let third = page(&mirror, Some("m0"), &second.history_token);
        assert_eq!(third.status, MessagesPageStatus::End);
    }

    /// 缺游标 / 游标不存在 / 部分历史 / 坏 token / 无镜像 / 镜像预算拒绝：都不是 end。
    #[test]
    fn page_statuses_cover_missing_cursor_partial_history_and_bad_token() {
        // 空历史（真实 0 条）+ 合法 token → end
        let empty = mirror_with_ids(&[]);
        let empty_token = projection(&empty).history_token;
        let end = page(&empty, None, &empty_token);
        assert_eq!(end.status, MessagesPageStatus::End);
        assert!(end.messages.is_empty());
        assert_eq!(end.next_before, None);

        // 非空历史 + 缺游标 → cursor_invalid/cursor_required（不猜最新页）
        let m = mirror_with_ids(&["m0", "m1"]);
        let token = projection(&m).history_token;
        let missing = page(&m, None, &token);
        assert_eq!(missing.status, MessagesPageStatus::CursorInvalid);
        assert_eq!(missing.reason_code.as_deref(), Some("cursor_required"));
        assert!(missing.messages.is_empty(), "非正常状态不能当完整空页");

        // 游标不存在 → cursor_not_found（不能解释为 end）
        let unknown = page(&m, Some("does-not-exist"), &token);
        assert_eq!(unknown.status, MessagesPageStatus::CursorInvalid);
        assert_eq!(unknown.reason_code.as_deref(), Some("cursor_not_found"));

        // 畸形 token → invalid_history_token
        let malformed = page(&m, Some("m1"), "not-a-token");
        assert_eq!(malformed.status, MessagesPageStatus::CursorInvalid);
        assert_eq!(
            malformed.reason_code.as_deref(),
            Some("invalid_history_token")
        );

        // 部分历史（turn 列表不完整）→ loading/history_incomplete，先不返回半页
        let mut partial_state = state_with_ids(&["m0", "m1"]);
        partial_state["turnHistory"]["history"]["isComplete"] = serde_json::json!(false);
        let mut partial = ThreadMirror::new(key());
        partial
            .apply(&lease(1, 1), &snapshot(1, partial_state))
            .unwrap();
        let loading = page(&partial, Some("m1"), &projection(&partial).history_token);
        assert_eq!(loading.status, MessagesPageStatus::Loading);
        assert_eq!(loading.reason_code.as_deref(), Some("history_incomplete"));
        assert!(loading.messages.is_empty());
        assert_eq!(loading.next_before, None);

        // 列表完整但 items 分页未载完 → 同样 loading（不拿残缺 items 当到头）
        let mut items_state = state_with_ids(&["m0", "m1"]);
        items_state["turnHistory"]["history"]["entitiesByKey"]["turn:t1"]["itemsPagination"] =
            serde_json::json!({ "hasLoadedOldest": false });
        let mut items = ThreadMirror::new(key());
        items
            .apply(&lease(1, 1), &snapshot(1, items_state))
            .unwrap();
        let loading = page(&items, Some("m1"), &projection(&items).history_token);
        assert_eq!(loading.status, MessagesPageStatus::Loading);
        assert_eq!(loading.reason_code.as_deref(), Some("history_incomplete"));

        // 无镜像（未跟随/已清态）→ unavailable/mirror_unavailable
        let bare = ThreadMirror::new(key());
        let unavailable = page(&bare, Some("m1"), "v1-x");
        assert_eq!(unavailable.status, MessagesPageStatus::Unavailable);
        assert_eq!(
            unavailable.reason_code.as_deref(),
            Some("mirror_unavailable")
        );
        assert_eq!(unavailable.revision, None);

        // 镜像字节预算拒绝 → unavailable/mirror_capacity，不得伪装成 end
        let mut budgeted =
            ThreadMirror::with_ledger(key(), Arc::new(StdMutex::new(MirrorLedger::with_cap(0))));
        assert!(budgeted
            .apply(&lease(1, 1), &snapshot(1, state_with_ids(&["m0"])))
            .is_err());
        let refused = page(&budgeted, None, "v1-x");
        assert_eq!(refused.status, MessagesPageStatus::Unavailable);
        assert_eq!(refused.reason_code.as_deref(), Some("mirror_capacity"));
    }

    /// token 隔离 owner/镜像重建与历史改写；普通尾部追加与流式补全不得使历史页失效。
    #[test]
    fn page_token_isolates_generations_and_rewrites_but_not_appends() {
        let ids: Vec<String> = (0..600).map(|i| format!("m{i:03}")).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut mirror = mirror_with_ids_status(&refs, "inProgress");
        let p = projection(&mirror);
        let cursor = p.messages[0].id.clone();
        let token = p.history_token.clone();
        let baseline = page(&mirror, Some(cursor.as_str()), &token);
        assert_eq!(baseline.status, MessagesPageStatus::Ready);

        // 1) 普通尾部追加（patch add 一条 agentMessage）→ 前缀 id 序不变 → 页仍有效
        let append = serde_json::json!({
            "type": "patches", "baseRevision": 1, "revision": 2, "patches": [
                { "op": "add", "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "items", 600],
                  "value": { "type": "agentMessage", "id": "m600", "text": "tail" } }
            ]
        });
        mirror.apply(&lease(1, 1), &append).unwrap();
        let after_append = page(&mirror, Some(cursor.as_str()), &token);
        assert_eq!(
            after_append.status,
            MessagesPageStatus::Ready,
            "尾部追加不得使历史页无故失效"
        );
        assert_eq!(
            message_ids(&after_append.messages),
            message_ids(&baseline.messages)
        );

        // 2) 活动消息流式补全（同 id 文本原位变长，且必须是**当前末条** m600——
        //    活动豁免只覆盖末条；改写倒数第二条属于历史改写，必须失效）→ 页仍有效
        let stream = serde_json::json!({
            "type": "patches", "baseRevision": 2, "revision": 3, "patches": [
                { "op": "replace", "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "items", 600, "text"],
                  "value": "streaming completion".repeat(1000) }
            ]
        });
        mirror.apply(&lease(1, 1), &stream).unwrap();
        let after_stream = page(&mirror, Some(cursor.as_str()), &token);
        assert_eq!(
            after_stream.status,
            MessagesPageStatus::Ready,
            "活动消息流式补全不得使历史页无故失效"
        );
        assert_eq!(
            message_ids(&after_stream.messages),
            message_ids(&baseline.messages)
        );

        // 3) 已分页区域被改写（m050 换成新身份）→ 绑定该前缀的页 token 不能继续用。
        //    投影 token 是「首屏锚点」（v2 root），不绑 dropped 前缀；先取一页更近的
        //    历史，拿到绑定「m100 之前前缀」的页 token，再用它续翻。
        let seed = page(&mirror, Some("m150"), &token);
        assert_eq!(seed.status, MessagesPageStatus::Ready);
        assert_eq!(seed.next_before.as_deref(), Some("m100"));
        let prefix_token = seed.history_token.clone();
        let rewrite = serde_json::json!({
            "type": "patches", "baseRevision": 3, "revision": 4, "patches": [
                { "op": "replace", "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "items", 50, "id"],
                  "value": "m050-rewritten" }
            ]
        });
        mirror.apply(&lease(1, 1), &rewrite).unwrap();
        let stale = page(&mirror, Some(cursor.as_str()), &prefix_token);
        assert_eq!(stale.status, MessagesPageStatus::CursorInvalid);
        assert_eq!(stale.reason_code.as_deref(), Some("history_rewritten"));
        assert!(stale.messages.is_empty());

        // 4) owner 换代（epoch 2）→ 旧 token 的 generation 不再可用；新投影 token 可用
        let fresh_state = state_with_ids(&refs);
        mirror
            .apply(&lease(2, 1), &snapshot(5, fresh_state))
            .unwrap();
        let old = page(&mirror, Some(cursor.as_str()), &token);
        assert_eq!(old.status, MessagesPageStatus::Unavailable);
        assert_eq!(old.reason_code.as_deref(), Some("generation_mismatch"));
        let fresh = projection(&mirror);
        let fresh_page = page(
            &mirror,
            Some(fresh.messages[0].id.as_str()),
            &fresh.history_token,
        );
        assert_eq!(fresh_page.status, MessagesPageStatus::Ready);

        // 5) 镜像重建（同 lease 再次快照）→ 旧 token 同样失效
        let rebuilt = state_with_ids(&refs);
        mirror.apply(&lease(2, 1), &snapshot(6, rebuilt)).unwrap();
        let stale = page(
            &mirror,
            Some(fresh.messages[0].id.as_str()),
            &fresh.history_token,
        );
        assert_eq!(stale.status, MessagesPageStatus::Unavailable);
        assert_eq!(stale.reason_code.as_deref(), Some("generation_mismatch"));
    }

    // ---- P1/P2（token v2）：已结算内容的观察与尾窗前移解耦 ----

    /// 已结算 Turn 内**同 id** 文本原位改写（落在已取回的页里）：投影 token 必须换，
    /// 绑定该页前缀的页 token 不能继续。
    /// BASE 红：v1 token 只绑 id 前缀——同 id 文本改写既不换投影 token，也放行旧页。
    #[test]
    fn same_id_text_rewrite_in_settled_turn_invalidates_tokens() {
        let turns = turns_000_to_599();
        let mut mirror = mirror_of(state_of_turns(&turns));
        let before = projection(&mirror);
        assert_eq!(before.messages[0].id, "m100");
        let first = page(&mirror, Some("m100"), &before.history_token);
        assert_eq!(first.status, MessagesPageStatus::Ready);
        assert_eq!(first.next_before.as_deref(), Some("m050"));
        let page_token = first.history_token.clone();

        // t7（m060..m069）是已结算 Turn，且落在刚取回的页里；只改文本、id 不变。
        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t7", "items", 0, "text"],
                  "value": "m060-rewritten" }
            ]),
        );

        // m060 不在 page_token 绑定的前缀 [m000..m049) 里——只有内容观察代能拦住它。
        // 先只走分页路径：分页本身必须观察到已结算内容变化（不依赖先调 project）。
        let stale = page(&mirror, first.next_before.as_deref(), &page_token);
        assert_eq!(stale.status, MessagesPageStatus::CursorInvalid);
        assert_eq!(stale.reason_code.as_deref(), Some("history_rewritten"));
        assert!(stale.messages.is_empty());

        let after = projection(&mirror);
        assert_ne!(
            after.history_token, before.history_token,
            "已结算 Turn 的同 id 文本改写必须换投影 token"
        );
    }

    /// 已结算 Turn 内同 id 附件变化（imageGeneration.savedPath）：投影 token 必须换，
    /// 已取回的页 token 不能继续。
    /// BASE 红：id 序不变 → 投影 token 不变、旧页照常续翻。
    #[test]
    fn same_id_artifact_change_in_settled_turn_invalidates_tokens() {
        let mut turns = turns_000_to_599();
        // t7 的第 6 条（全局 index 65，落在已取回的页里）改为图片生成卡。
        turns[6].1[5] = serde_json::json!({
            "type": "imageGeneration", "id": "img65",
            "savedPath": "/tmp/one.png", "status": "completed"
        });
        let mut mirror = mirror_of(state_of_turns(&turns));
        let before = projection(&mirror);
        let first = page(&mirror, Some("m100"), &before.history_token);
        assert_eq!(first.status, MessagesPageStatus::Ready);
        assert_eq!(first.next_before.as_deref(), Some("m050"));
        let page_token = first.history_token.clone();
        let paged = first
            .messages
            .iter()
            .find(|m| m.id == "img65")
            .expect("图片生成卡必须出现在已取回的页里");
        assert_eq!(
            paged.artifacts[0].path.as_deref(),
            Some("/tmp/one.png"),
            "夹具必须真的把 savedPath 投到 path"
        );

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t7", "items", 5, "savedPath"],
                  "value": "/tmp/two.png" }
            ]),
        );

        // img65 不在 page_token 绑定的前缀 [m000..m049) 里——只有内容观察代能拦住它。
        // 先只走分页路径：分页本身必须观察到已结算内容变化（不依赖先调 project）。
        let stale = page(&mirror, first.next_before.as_deref(), &page_token);
        assert_eq!(stale.status, MessagesPageStatus::CursorInvalid);
        assert_eq!(stale.reason_code.as_deref(), Some("history_rewritten"));
        assert!(stale.messages.is_empty());

        let after = projection(&mirror);
        assert_ne!(
            after.history_token, before.history_token,
            "已结算 Turn 的附件变化必须换投影 token"
        );
    }

    /// 删除已结算 Turn：投影 token 必须换。
    /// BASE 红：小夹具 dropped = 0，v1 token 只由 id 前缀决定，删除不换 token。
    #[test]
    fn deletion_of_settled_turn_changes_projection_token() {
        let mut mirror = mirror_of(state_of_turns(&[
            turn("t1", vec![user("m0", "q0"), agent("m1", "a0")]),
            turn("t2", vec![user("m2", "q1")]),
            turn("t3", vec![agent("m3", "a2")]),
        ]));
        let before = projection(&mirror);
        assert_eq!(message_ids(&before.messages), ["m0", "m1", "m2", "m3"]);

        // 删除 t1 的 canonical 引用（实体表孤儿不影响可见历史，引用链决定顺序）。
        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "remove",
                  "path": ["turnHistory", "history", "islands", 0, "entries", 0] }
            ]),
        );

        let after = projection(&mirror);
        assert_eq!(
            message_ids(&after.messages),
            ["m2", "m3"],
            "删除的 Turn 不得继续出现在投影里"
        );
        assert_ne!(
            after.history_token, before.history_token,
            "删除已结算 Turn 必须换投影 token"
        );
    }

    /// 尾窗饱和后普通追加一个**新 Turn**：投影 token 不变，追加前的页 token 仍可
    /// 继续翻到更早一页。BASE 红：尾窗前移使 dropped 增大 → 投影 token 换。
    #[test]
    fn append_of_new_turn_after_tail_saturation_keeps_tokens() {
        let turns = turns_000_to_599();
        let mut mirror = mirror_of(state_of_turns(&turns));
        let before = projection(&mirror);
        assert_eq!(before.messages.len(), 500);
        assert_eq!(before.messages[0].id, "m100");
        let first = page(&mirror, Some("m100"), &before.history_token);
        assert_eq!(first.status, MessagesPageStatus::Ready);
        assert_eq!(first.next_before.as_deref(), Some("m050"));
        let page_token = first.history_token.clone();

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "add",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t61"],
                  "value": { "turnId": "t61", "status": "inProgress",
                             "items": [{ "type": "agentMessage", "id": "m600", "text": "tail" }] } },
                { "op": "add",
                  "path": ["turnHistory", "history", "islands", 0, "entries", 60],
                  "value": { "key": "turn:t61", "value": "turn:t61" } }
            ]),
        );

        let after = projection(&mirror);
        assert_eq!(after.messages.len(), 500);
        assert_eq!(after.messages[0].id, "m101", "尾窗前移一条");
        assert_eq!(
            after.history_token, before.history_token,
            "普通新 Turn 追加（尾窗前移）不得换投影 token"
        );
        let next = page(&mirror, first.next_before.as_deref(), &page_token);
        assert_eq!(
            next.status,
            MessagesPageStatus::Ready,
            "追加前的页 token 必须仍可继续"
        );
        assert_eq!(
            message_ids(&next.messages),
            (0..50).map(|i| format!("m{i:03}")).collect::<Vec<_>>()
        );
    }

    /// 最新（**活动**，status = inProgress）Turn 的 agent 消息流式补全（同 id 文本
    /// 从空占位到有正文）不得换投影 token。活动身份是这条用例的前提：已结算 Turn
    /// 的末条改写必须换 token（见 `same_id_text_rewrite_in_completed_latest_turn...`）。
    /// BASE 红：消息变为可投影后 dropped +1 → 投影 token 换。
    #[test]
    fn streaming_growth_of_newest_agent_message_keeps_projection_token() {
        let turns = turns_000_to_599();
        let mut mirror = mirror_of(state_of_turns_last_active(&turns));
        let before = projection(&mirror);
        assert_eq!(before.messages[0].id, "m100");

        // 空文本占位不投影（既有语义），随后同 id 原位补全才出现。
        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "add",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t60", "items", 10],
                  "value": { "type": "agentMessage", "id": "stream", "text": "" } }
            ]),
        );
        let placeholder = projection(&mirror);
        assert!(!placeholder.messages.iter().any(|m| m.id == "stream"));
        assert_eq!(placeholder.history_token, before.history_token);

        patch(
            &mut mirror,
            2,
            3,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t60", "items", 10, "text"],
                  "value": "流式补全的正文" }
            ]),
        );
        let after = projection(&mirror);
        assert!(after.messages.iter().any(|m| m.id == "stream"));
        assert_eq!(
            after.history_token, before.history_token,
            "活动 Turn 流式补全不得换投影 token"
        );
    }

    /// 仅尾窗前移（已结算内容不变，窗口从 500/100 变 500/150）：投影 token 逐字
    /// 相同。BASE 红：token 直接绑 dropped 前缀。
    #[test]
    fn tail_window_rollover_alone_keeps_projection_token() {
        let turns = turns_000_to_599();
        let mut mirror = mirror_of(state_of_turns(&turns));
        let before = projection(&mirror);
        assert_eq!(before.messages[0].id, "m100");
        assert!(before.truncated);

        let patches: Vec<serde_json::Value> = (0..50)
            .map(|offset| {
                serde_json::json!({
                    "op": "add",
                    "path": ["turnHistory", "history", "entitiesByKey", "turn:t60", "items", 10 + offset],
                    "value": { "type": "agentMessage", "id": format!("tail{offset:02}"), "text": "tail" }
                })
            })
            .collect();
        patch(&mut mirror, 1, 2, serde_json::Value::Array(patches));

        let after = projection(&mirror);
        assert_eq!(after.messages.len(), 500);
        assert_eq!(after.messages[0].id, "m150", "尾窗前移 50 条（内容未变）");
        assert_eq!(
            after.history_token, before.history_token,
            "仅尾窗前移不得换投影 token"
        );
    }

    // ---- 复核 F1/F4：最新 Turn 不再整体豁免；跨 Turn 顺序进入观察 ----

    /// 复核 F1：单 Turn 600 条、仍在产出时，**已分页**的 m050—m099 不是无人看守的
    /// 可变区——m099 同 id 正文改写必须换投影 token，并让绑定 m050 游标的页失效。
    /// BASE 红：整体排除最新 Turn → 内容代不动，旧页照常续翻并展示旧正文。
    #[test]
    fn same_id_text_rewrite_in_long_active_turn_invalidates_paged_history() {
        let ids: Vec<String> = (0..600).map(|i| format!("m{i:03}")).collect();
        let items: Vec<serde_json::Value> = ids
            .iter()
            .map(|id| agent(id, &format!("text-{id}")))
            .collect();
        let mut mirror = mirror_of(state_of_items_with_status(
            serde_json::json!(items),
            "inProgress",
        ));
        let before = projection(&mirror);
        assert_eq!(before.messages[0].id, "m100", "尾窗只保留最新 500 条");
        let first = page(&mirror, Some("m100"), &before.history_token);
        assert_eq!(first.status, MessagesPageStatus::Ready);
        assert_eq!(first.next_before.as_deref(), Some("m050"));
        assert_eq!(first.messages.last().map(|m| m.id.as_str()), Some("m099"));
        let page_token = first.history_token.clone();

        // m099 是该 Turn 的倒数第二条（末条是 m599），不在「活动末条」豁免内。
        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "items", 99, "text"],
                  "value": "m099-rewritten" }
            ]),
        );

        let after = projection(&mirror);
        assert_ne!(
            after.history_token, before.history_token,
            "单 Turn 内已分页内容被改写必须换投影 token"
        );
        let stale = page(&mirror, first.next_before.as_deref(), &page_token);
        assert_eq!(stale.status, MessagesPageStatus::CursorInvalid);
        assert_eq!(stale.reason_code.as_deref(), Some("history_rewritten"));
    }

    /// 复核 F1（附件面）：单 Turn 600 条、仍在产出时，已分页的图片生成卡
    /// `savedPath` 变化同样必须换 token（附件序列化进指纹）。
    /// BASE 红：整体排除最新 Turn → 附件改写观察不到。
    #[test]
    fn same_id_artifact_change_in_long_active_turn_invalidates_paged_history() {
        let ids: Vec<String> = (0..600).map(|i| format!("m{i:03}")).collect();
        let mut items: Vec<serde_json::Value> = ids
            .iter()
            .map(|id| agent(id, &format!("text-{id}")))
            .collect();
        items[99] = serde_json::json!({
            "type": "imageGeneration", "id": "m099",
            "savedPath": "/tmp/one.png", "status": "failed"
        });
        let mut mirror = mirror_of(state_of_items_with_status(
            serde_json::json!(items),
            "inProgress",
        ));
        let before = projection(&mirror);
        let first = page(&mirror, Some("m100"), &before.history_token);
        assert_eq!(first.status, MessagesPageStatus::Ready);
        let page_token = first.history_token.clone();
        let paged = first
            .messages
            .iter()
            .find(|m| m.id == "m099")
            .expect("图片生成卡必须在已取回的页里");
        assert_eq!(paged.artifacts[0].path.as_deref(), Some("/tmp/one.png"));

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "items", 99, "savedPath"],
                  "value": "/tmp/two.png" }
            ]),
        );

        let after = projection(&mirror);
        assert_ne!(
            after.history_token, before.history_token,
            "单 Turn 内已分页附件的 savedPath 变化必须换投影 token"
        );
        let stale = page(&mirror, first.next_before.as_deref(), &page_token);
        assert_eq!(stale.status, MessagesPageStatus::CursorInvalid);
        assert_eq!(stale.reason_code.as_deref(), Some("history_rewritten"));
    }

    /// 复核 F1：**最新 Turn 已结算**时，其末条消息的同 id 改写也必须换 token——
    /// 流式豁免只该给仍在产出的 Turn。
    /// BASE 红：最新 Turn 整体不登记 → 末条改写观察不到。
    #[test]
    fn same_id_text_rewrite_in_completed_latest_turn_invalidates() {
        let turns = turns_000_to_599();
        let mut mirror = mirror_of(state_of_turns(&turns));
        let before = projection(&mirror);

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t60", "items", 9, "text"],
                  "value": "m599-rewritten" }
            ]),
        );

        let after = projection(&mirror);
        assert_ne!(
            after.history_token, before.history_token,
            "已结算的最新 Turn 末条改写必须换投影 token"
        );
        // 基线已跟上：再投影不得继续抖动（一次改写只推进一次内容代）。
        let again = projection(&mirror);
        assert_eq!(again.history_token, after.history_token);
    }

    /// 复核 F4：两个已结算 Turn 整体互换（各自内容与内部顺序都不变）必须换 token。
    /// BASE 红：`HashMap<turn, fingerprint>` 保不住顺序 → 观察集合相等，token 不变。
    #[test]
    fn reorder_of_settled_turns_changes_projection_token() {
        let mut mirror = mirror_of(state_of_turns(&[
            turn("t1", vec![user("m0", "q0")]),
            turn("t2", vec![agent("m1", "a0")]),
            turn("t3", vec![agent("m2", "a1")]),
        ]));
        let before = projection(&mirror);
        assert_eq!(message_ids(&before.messages), ["m0", "m1", "m2"]);

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "islands", 0, "entries", 0],
                  "value": { "key": "turn:t2", "value": "turn:t2" } },
                { "op": "replace",
                  "path": ["turnHistory", "history", "islands", 0, "entries", 1],
                  "value": { "key": "turn:t1", "value": "turn:t1" } }
            ]),
        );

        let after = projection(&mirror);
        assert_eq!(message_ids(&after.messages), ["m1", "m0", "m2"]);
        assert_ne!(
            after.history_token, before.history_token,
            "已结算 Turn 整体换序必须换投影 token"
        );
    }

    /// 复核 G2：最新的 Turn **已失败**时，它的末条消息不是流式可变区——同 id 改写
    /// 必须换 token。「不是 completed」不等于「仍在输出」。
    /// BASE 红：非 completed 一律 active → 末条被豁免，改写观察不到。
    #[test]
    fn rewrite_of_failed_latest_turn_tail_invalidates_tokens() {
        let mut state = state_of_turns(&[
            turn("t1", vec![user("m0", "q0")]),
            turn("t2", vec![agent("m1", "a0")]),
        ]);
        override_turn_status(&mut state, &[("t2", Some("failed"))]);
        let mut mirror = mirror_of(state);
        let before = projection(&mirror);

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t2", "items", 0, "text"],
                  "value": "a0-rewritten" }
            ]),
        );

        let after = projection(&mirror);
        assert_ne!(
            after.history_token, before.history_token,
            "已失败的最新 Turn 末条改写必须换投影 token"
        );
    }

    /// 复核 G2：状态缺失的末条同样不得豁免（未知状态 ≠ 正在输出）。
    #[test]
    fn rewrite_of_statusless_latest_turn_tail_invalidates_tokens() {
        let mut state = state_of_turns(&[
            turn("t1", vec![user("m0", "q0")]),
            turn("t2", vec![agent("m1", "a0")]),
        ]);
        override_turn_status(&mut state, &[("t2", None)]);
        let mut mirror = mirror_of(state);
        let before = projection(&mirror);

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t2", "items", 0, "text"],
                  "value": "a0-rewritten" }
            ]),
        );

        let after = projection(&mirror);
        assert_ne!(
            after.history_token, before.history_token,
            "缺状态的最新 Turn 末条改写必须换投影 token"
        );
    }

    /// 复核 G3：末次增量与「追加下一条」同批到达时不得换 token（旧末条只豁免一次）。
    /// BASE 红：新末条是 m2 → m1 被纳入比对 → 正常结算增量触发换代、清空旧页。
    #[test]
    fn final_delta_with_appended_item_keeps_projection_token() {
        let mut mirror = mirror_of(state_of_items_with_status(
            serde_json::json!([
                { "type": "userMessage", "id": "m0",
                  "content": [{ "type": "text", "text": "q" }] },
                { "type": "agentMessage", "id": "m1", "text": "partial" }
            ]),
            "inProgress",
        ));
        let before = projection(&mirror);

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "items", 1, "text"],
                  "value": "final text" },
                { "op": "add",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "items", 2],
                  "value": { "type": "agentMessage", "id": "m2", "text": "next" } }
            ]),
        );

        let after = projection(&mirror);
        assert_eq!(message_ids(&after.messages), ["m0", "m1", "m2"]);
        assert_eq!(
            after.history_token, before.history_token,
            "末次增量 + 追加下一条不得换投影 token"
        );
        assert_eq!(
            projection(&mirror).history_token,
            after.history_token,
            "基线必须跟上"
        );
    }

    /// 复核 G3：末次增量与 turn 结算同批到达时同样不得换 token。
    #[test]
    fn final_delta_with_turn_completion_keeps_projection_token() {
        let mut mirror = mirror_of(state_of_items_with_status(
            serde_json::json!([
                { "type": "userMessage", "id": "m0",
                  "content": [{ "type": "text", "text": "q" }] },
                { "type": "agentMessage", "id": "m1", "text": "partial" }
            ]),
            "inProgress",
        ));
        let before = projection(&mirror);

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "status"],
                  "value": "completed" },
                { "op": "replace",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "items", 1, "text"],
                  "value": "final text" }
            ]),
        );

        let after = projection(&mirror);
        assert_eq!(
            after.history_token, before.history_token,
            "末次增量 + turn 结算不得换投影 token"
        );
        assert_eq!(
            projection(&mirror).history_token,
            after.history_token,
            "基线必须跟上"
        );
    }

    /// 复核 F1 补例：活动 Turn 内**删除**一条非末条消息必须换 token（id 序变短）。
    #[test]
    fn deletion_of_message_in_active_turn_changes_projection_token() {
        let mut mirror = mirror_of(state_of_items_with_status(
            serde_json::json!([
                { "type": "userMessage", "id": "m0",
                  "content": [{ "type": "text", "text": "q" }] },
                { "type": "agentMessage", "id": "m1", "text": "a1" },
                { "type": "agentMessage", "id": "m2", "text": "a2" }
            ]),
            "inProgress",
        ));
        let before = projection(&mirror);
        assert_eq!(message_ids(&before.messages), ["m0", "m1", "m2"]);

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "remove",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "items", 1] }
            ]),
        );

        let after = projection(&mirror);
        assert_eq!(message_ids(&after.messages), ["m0", "m2"]);
        assert_ne!(
            after.history_token, before.history_token,
            "活动 Turn 内删除消息必须换投影 token"
        );
    }

    /// 复核 F1 的反向守卫：活动 Turn 内**追加**一条新消息不得换 token（否则每个
    /// 新 item 都会清空用户刚翻出来的历史页）。
    #[test]
    fn append_within_active_turn_keeps_projection_token() {
        let mut mirror = mirror_of(state_of_items_with_status(
            serde_json::json!([
                { "type": "userMessage", "id": "m0",
                  "content": [{ "type": "text", "text": "q" }] },
                { "type": "agentMessage", "id": "m1", "text": "a1" }
            ]),
            "inProgress",
        ));
        let before = projection(&mirror);

        patch(
            &mut mirror,
            1,
            2,
            serde_json::json!([
                { "op": "add",
                  "path": ["turnHistory", "history", "entitiesByKey", "turn:t1", "items", 2],
                  "value": { "type": "agentMessage", "id": "m2", "text": "a2" } }
            ]),
        );

        let after = projection(&mirror);
        assert_eq!(message_ids(&after.messages), ["m0", "m1", "m2"]);
        assert_eq!(
            after.history_token, before.history_token,
            "活动 Turn 内追加新消息不得换投影 token"
        );
    }
}

// ============================================================
// S1（2026-10-23）：默认开启、成功证据持久复用与即时投影
//
// 六类失败用例中的四个集成面（T1 在 DAO 单测、T4 在 adapter 单测）：
// * 重启恢复 state/schema 无完整重探（T2）；
// * 新 CLI 指纹必须重探（T3）；
// * schema 比首快照晚到仍原地更新（T5）；
// * 关闭后迟到结果不擅自恢复未知版本操作（T6）。
// 「可尝试 ≠ 已取证」是全部用例的共同口径（S0 §3.1 用户裁决）。
// ============================================================

use multi_agents_manager_lib::services::codex_desktop_ipc::adapt_status::CodexAdaptStatus;
use multi_agents_manager_lib::services::codex_desktop_ipc::probe::schema_probe::SchemaProbeOutcome;
use multi_agents_manager_lib::services::codex_desktop_ipc::profile::compat_send_profile;
use multi_agents_manager_lib::services::codex_desktop_ipc::types::{PendingKind, ThreadProjection};

/// 驱动 ensure_thread 的握手/discovery/following/snapshot（自定义 adapter 构造；
/// 与 harness_for 同一脚本，但档位/账本/开关由用例自定）。
/// 返回快照后的投影。
async fn ensure_thread_with(
    adapter: Arc<DesktopIpcAdapter>,
    mut peer: ScriptedPeer,
    key: &ThreadKey,
    requests: Vec<serde_json::Value>,
) -> ThreadProjection {
    let task = {
        let a = adapter.clone();
        let k = key.clone();
        tokio::spawn(async move { a.ensure_thread(&k).await })
    };
    // 有界等待纪律（总计划 S3 同款）：每一帧都套 5s 超时——适配器侧任何意外挂起
    // 都会响亮失败，而不是把整个测试进程吊死。
    let init = expect_frame(&mut peer, "initialize").await;
    assert_eq!(init["method"], "initialize");
    peer.send(&serde_json::json!({
        "type": "response", "requestId": init["requestId"],
        "resultType": "success", "method": "initialize",
        "handledByClientId": "owner-1", "result": { "clientId": "owner-1" }
    }))
    .await;
    let disc = expect_frame(&mut peer, "discovery").await;
    assert_eq!(disc["method"], "thread-owner-discovery");
    peer.send(&discovery_response(
        disc["requestId"].as_str().unwrap(),
        "owner-1",
    ))
    .await;
    let follow = expect_frame(&mut peer, "following").await;
    assert_eq!(follow["method"], "thread-stream-following-changed");
    peer.send(&serde_json::json!({
        "type": "broadcast", "method": "thread-stream-state-changed", "version": 11,
        "sourceClientId": "owner-1",
        "params": {
            "conversationId": key.thread_id, "hostId": "local",
            "change": {
                "type": "snapshot", "revision": 300,
                "conversationState": {
                    "turns": [], "requests": requests,
                    "threadRuntimeStatus": { "type": "active" },
                    "turnHistory": codex_fixture::canonical_turn_history(
                        serde_json::json!({
                            "t1": { "id": "t1", "type": "turn", "status": "inProgress", "items": ["u1"] },
                            "u1": { "id": "u1", "type": "user_message", "text": "hi", "ts": 1 }
                        }),
                        serde_json::json!([{ "entries": ["t1"] }])
                    )
                }
            }
        }
    }))
    .await;
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("ensure_thread in time")
        .expect("join")
        .expect("projection")
}

fn schema_known_evidence() -> SchemaProbeOutcome {
    SchemaProbeOutcome::Known(SchemaEvidence {
        fingerprint: "fp-s1".into(),
        command_decisions: vec!["accept".into(), "cancel".into()],
        file_decisions: vec!["accept".into(), "cancel".into()],
    })
}

/// T2：**重启恢复 state/schema 无完整重探**——同一持久账本（= 磁盘库）下，新进程
/// （全新 adapter）命中成功证据：读链零帧复用、schema 决策词从持久证据装载
/// （零 CLI 重跑、零重记账），审批档立即可用（冷启动审批无需重新进入才解锁）。
#[tokio::test]
async fn restart_restores_state_and_schema_without_reprobe() {
    let key = probe_thread("thread-restart");
    let probe_key = expected_probe_key("macos", "26.9999.0");
    let ledger = Arc::new(MemoryLedger::default());

    // —— 「重启前」进程 A：真探测一次（P0–P3 走 ScriptedPeer）+ schema 取证一次 ——
    let (io, mut peer) = ScriptedPeer::new();
    let a = Arc::new(DesktopIpcAdapter::new(
        Arc::new(TestConnector::new(test_endpoint("macos", "26.9999.0"), io)),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    a.set_probe_ledger(ledger.clone());
    a.set_probe_budget(probe_budget());
    a.set_probe_key_override(Some(probe_key.clone()));
    a.set_schema_probe_override(Some(schema_known_evidence()));
    let a2 = a.clone();
    let key_a = key.clone();
    let probe = tokio::spawn(async move { a2.ensure_read_evidence(&key_a).await });
    handshake(&mut peer, "owner-1").await;
    let disc = expect_frame(&mut peer, "discovery").await;
    peer.send(&discovery_ok(&disc["requestId"])).await;
    let _follow = expect_frame(&mut peer, "following").await;
    peer.send(&probe_snapshot(&key.thread_id, 3)).await;
    tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .expect("探测在预算内结束")
        .expect("task ok");
    let _off = expect_frame(&mut peer, "unfollow").await;
    a.ensure_schema_evidence().await;
    assert_eq!(ledger.schema_stores(), 1, "A 取证后决策词落持久证据");
    let records_after_a = ledger.records();
    assert_eq!(records_after_a, 2, "A 共两行：state + schema");

    // —— 「重启后」进程 B：全新 adapter + 同一持久账本；生产重启后按 endpoint 重算
    //    = 兼容发送档（可尝试），证据是否成立只看账本 ——
    let connector_b = Arc::new(FailingConnector::new());
    let b = Arc::new(DesktopIpcAdapter::new(
        connector_b.clone(),
        compat_send_profile("macos", "26.9999.0"),
    ));
    b.set_probe_ledger(ledger.clone());
    b.set_probe_key_override(Some(probe_key.clone()));
    // 注入探针结论只为「若被消费即说明重跑了取证」的可观察性；恢复路径不得消费它
    b.set_schema_probe_override(Some(schema_known_evidence()));

    // 读链证据恢复：账本命中 → 零帧（不建连、不探测、不重写）
    b.ensure_read_evidence(&key).await;
    assert_eq!(connector_b.attempts(), 0, "重启后命中成功证据不得重探");
    let status = b.adapt_status(None).await;
    assert!(status.evidenced.state, "读链已取证（跨重启复用）");
    assert!(
        status.attemptable.send && status.attemptable.state,
        "兼容档可尝试（两维度分列，不混同）"
    );

    // schema 证据恢复：决策词从持久证据装载——无 CLI 重跑、无重记账。
    //（store 只在首次成功取证发生；A 连接期 spawn 的取证任务与显式调用的先后
    // 次序不定，故 loads 不做精确计数——「证据来自装回而非重探」由下面的
    // 不变量组钉死：stores 恒 1 ∧ records 不增 ∧ 审批档非空。）
    b.ensure_schema_evidence().await;
    assert!(
        ledger.schema_loads() >= 1,
        "恢复路径被查询过（装回先于 CLI 重跑）"
    );
    assert_eq!(ledger.schema_stores(), 1, "B 不得重写决策词证据");
    assert_eq!(
        ledger.records(),
        records_after_a,
        "重启恢复是零记账复用，不是重探"
    );
    let policy = b.approval_policy();
    assert!(
        !policy.is_empty(),
        "冷启动审批档立即可用（无需重新进入会话才解锁）"
    );
    let status = b.adapt_status(None).await;
    assert!(status.evidenced.schema, "DTO：schema 已取证");
    let se = status.schema_evidence.expect("决策词证据随身携带");
    assert_eq!(se.command_decisions, vec!["accept", "cancel"]);

    // 同指纹再次触发：仍是零帧零记账（同指纹成功后探测帧/次数不增加）
    b.ensure_read_evidence(&key).await;
    assert_eq!(connector_b.attempts(), 0);
    assert_eq!(ledger.records(), records_after_a);
}

/// T3：**新 CLI 指纹必须重探**——证据键含 `cli_id` 段；同 build 换了随包 CLI
/// （键换）＝ 新身份，旧键的成功证据不跨身份复用（可尝试 ≠ 已取证）。
#[tokio::test]
async fn new_cli_fingerprint_requires_reprobe() {
    let connector = Arc::new(FailingConnector::new());
    let adapter = Arc::new(DesktopIpcAdapter::new(
        connector.clone(),
        // 生产重启后的可尝试档（send/state=true）——可尝试不妨碍「需要重新取证」
        compat_send_profile("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    // 旧 CLI 指纹（cli-a）已有成功证据
    ledger.seed(
        "macos|26.9999.0|cli-a|1",
        CAP_STATE,
        ProbeState::Probed,
        None,
    );
    adapter.set_probe_ledger(ledger.clone());
    // 本机归因到**新的** CLI 指纹（cli 换代 → 键换）
    adapter.set_probe_key_override(Some("macos|26.9999.0|cli-b|1".into()));

    adapter
        .ensure_read_evidence(&probe_thread("t-new-cli"))
        .await;
    assert_eq!(
        connector.attempts(),
        1,
        "新 CLI 指纹必须重探（旧键证据不跨身份复用）"
    );
    let new_row = ledger
        .row("macos|26.9999.0|cli-b|1", CAP_STATE)
        .expect("新键必须落账（不可达 = inconclusive 如实）");
    assert_eq!(new_row.state, ProbeState::Inconclusive);
    // 旧键证据原样（不删不改）
    let old_row = ledger
        .row("macos|26.9999.0|cli-a|1", CAP_STATE)
        .expect("旧键保留");
    assert_eq!(old_row.state, ProbeState::Probed);
    // DTO 口径：新指纹尚无成功证据
    let status = adapter.adapt_status(None).await;
    assert!(!status.evidenced.state, "新指纹尚未取证");
    // 退避窗口内再触发：不再尝试建连
    adapter
        .ensure_read_evidence(&probe_thread("t-new-cli"))
        .await;
    assert_eq!(connector.attempts(), 1, "退避窗口内不重探");
}

/// T5：**schema 比首快照晚到仍原地更新**——卡已随首快照投出（策略空 = 不可操作），
/// schema 异步取证完成后必须**原地**重发布已跟随线程：同一 request 同一 token，
/// 决策词出现；L4（权限/问答）不被顺带解锁。
#[tokio::test]
async fn late_schema_evidence_unlocks_open_cards_in_place() {
    let (io, peer) = ScriptedPeer::new();
    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(TestConnector::new(test_endpoint("macos", "26.9999.0"), io)),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());
    let probe_key = expected_probe_key("macos", "26.9999.0");
    adapter.set_probe_key_override(Some(probe_key.clone()));
    // 读链证据已在前次取证（seed）→ ensure_thread 零探测帧、直接跟随
    ledger.seed(&probe_key, CAP_STATE, ProbeState::Probed, None);
    // schema 结论注入为「未取证」：连接期自动跑的那次（ensure_connection spawn）
    // 确定性落 Unknown（绝不 spawn 本机 CLI），首快照阶段策略必为空——无论它与
    // 跟随的相对时序如何，首投影的「不可操作」都成立（不受调度竞态影响）。
    adapter.set_schema_probe_override(Some(SchemaProbeOutcome::Unknown {
        error_code: "cli_not_found".into(),
    }));

    let key = probe_thread("00000000-0000-4000-8000-0000000000s5");
    let first = ensure_thread_with(
        adapter.clone(),
        peer,
        &key,
        vec![
            serde_json::json!({
                "id": 18, "method": "item/commandExecution/requestApproval",
                "params": { "command": "pnpm test", "cwd": "/w",
                            "availableDecisions": ["accept", "cancel"] }
            }),
            serde_json::json!({
                "id": 19, "method": "item/permissions/requestApproval",
                "params": { "cwd": "/w", "permissions": {} }
            }),
        ],
    )
    .await;
    let cmd = first
        .pending
        .iter()
        .find(|p| p.kind == PendingKind::CommandApproval)
        .expect("command pending")
        .clone();
    assert!(
        !cmd.actionable && cmd.allowed_decisions.is_empty(),
        "首快照时 schema 未到：卡不可操作（不猜）"
    );

    let mut rx = adapter.subscribe();
    // schema 证据**晚于**首快照到达：决策词持久证据先落库（等价于另一个进程/
    // 上一轮取证写下的持久行），再触发取证入口——按「装回先于单飞」的次序，
    // 即便本轮 epoch 已跑过一次未取证的探针，持久成功证据依然原地装回。
    ledger.store_schema_evidence(
        &probe_key,
        &SchemaEvidence {
            fingerprint: "fp-late".into(),
            command_decisions: vec!["accept".into(), "cancel".into()],
            file_decisions: vec!["accept".into(), "cancel".into()],
        },
        chrono::Utc::now().timestamp_millis(),
    );
    adapter.ensure_schema_evidence().await;
    assert!(ledger.schema_loads() >= 1, "恢复路径必须查询持久决策词证据");

    // 原地更新：SSE 通道推来新投影（不需要重新进入会话）
    let updated = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("schema 到达后必须原地重发布已跟随线程")
        .expect("broadcast ok");
    let cmd2 = updated
        .pending
        .iter()
        .find(|p| p.kind == PendingKind::CommandApproval)
        .expect("command pending 仍在场");
    assert!(
        cmd2.actionable,
        "schema 到达后卡片原地解锁（不要求重新进入）"
    );
    assert_eq!(
        cmd2.allowed_decisions,
        vec!["accept", "cancel"],
        "决策词 = schema 档（与请求词交集）"
    );
    assert_eq!(
        cmd2.context_token, cmd.context_token,
        "同内容同 token：卡片原地更新，不换上下文"
    );
    // L4 不被顺带解锁
    let perms2 = updated
        .pending
        .iter()
        .find(|p| p.kind == PendingKind::PermissionsApproval)
        .expect("permissions pending 仍在场");
    assert!(
        !perms2.actionable && perms2.allowed_decisions.is_empty(),
        "schema 档不解锁权限审批（未解锁 L4）"
    );
    adapter.shutdown().await;
}

/// T6：**关闭后迟到结果不擅自恢复未知版本操作**——新设置显式关闭（活值门）：
/// 未知 build 连接装「只读可尝试」档（发送关）；晚到的 schema 结论不安装、不记账、
/// 不解锁兼容审批；DTO 两维度如实分列。
#[tokio::test]
async fn disable_blocks_late_results_and_unknown_version_ops() {
    let (io, peer) = ScriptedPeer::new();
    let adapter = Arc::new(DesktopIpcAdapter::new(
        Arc::new(TestConnector::new(test_endpoint("macos", "26.9999.0"), io)),
        ProtocolProfile::unverified("macos", "26.9999.0"),
    ));
    // 新设置显式关闭（活值：翻转即刻约束新的探测/安装/装档）
    adapter.set_auto_adapt_gate(Some(Arc::new(|| false)));
    let ledger = Arc::new(MemoryLedger::default());
    adapter.set_probe_ledger(ledger.clone());
    adapter.set_probe_key_override(Some(expected_probe_key("macos", "26.9999.0")));
    // 迟到的 schema 结论（关闭后才完成）
    adapter.set_schema_probe_override(Some(schema_known_evidence()));

    let key = probe_thread("00000000-0000-4000-8000-0000000000s6");
    let _projection = ensure_thread_with(
        adapter.clone(),
        peer,
        &key,
        vec![serde_json::json!({
            "id": 21, "method": "item/commandExecution/requestApproval",
            "params": { "command": "echo hi", "availableDecisions": ["accept", "cancel"] }
        })],
    )
    .await;
    assert!(
        !adapter.capabilities().send,
        "关闭自动适配：未知 build 不得尝试发送（已验证 build 不受影响）"
    );
    assert!(
        adapter.capabilities().state,
        "只读不回撤（已发动作仍可收尾核对，设计 §3.3）"
    );

    // 迟到结果到达安装点：不安装、不记账、不解锁
    adapter.ensure_schema_evidence().await;
    assert!(
        adapter.approval_policy().is_empty(),
        "关闭后迟到结果不得恢复兼容审批决策"
    );
    assert_eq!(
        ledger.records(),
        0,
        "关闭期间不探不记账（迟到结论也不落账本）"
    );

    let status: CodexAdaptStatus = adapter.adapt_status(Some(false)).await;
    assert!(!status.auto_adapt_enabled, "生效值 = 显式关");
    assert_eq!(status.auto_adapt_explicit, Some(false));
    assert!(!status.attemptable.send, "DTO：发送不可尝试");
    assert!(status.attemptable.state, "DTO：只读仍可尝试");
    assert!(!status.evidenced.schema, "DTO：schema 未取证（未安装）");
    adapter.shutdown().await;
}

// ============================================================
// S3：迟到结果槽位——容量不足写前拒绝（设计 §5.3「超出容量应在投递前明确拒绝」）
// ============================================================

/// 槽位容量满时，携带 actionId 的 mutation 必须**写前**拒绝（`late_slot_capacity`，
/// 零投递零写帧）；且被拒帧的 outbound 字节预算必须退回（Gate B Critical #2：
/// 原实现漏退，容量占满期间每次拒绝永久泄漏一帧字节，累计耗尽 1 MiB 后该连接
/// 所有请求恒 `outbound_capacity` 拒绝——本用例以「批量拒绝后读 RPC 仍可写出」
/// 盖住）；无 actionId 的读 RPC 不占槽位、照常写出。
/// 旧路径对照：旧实现没有槽位概念，任何 mutation 都直接写出（超时后丢失关联）。
/// 【Gate B 修复轮补写】本用例在开发期真实跑过 RED/GREEN，但被临时探针清理脚本
/// 一并误删、未进入 a5963568——报告曾失实声称已提交（详见 task-S3-report 修复轮）。
#[tokio::test]
async fn late_slot_capacity_refuses_mutation_before_write() {
    let (io, mut peer) = ScriptedPeer::new();
    let profile = profile_for("macos", "26.1013.31256").unwrap();
    let registry = std::sync::Arc::new(
        multi_agents_manager_lib::services::codex_desktop_ipc::late::LateSlotRegistry::new(
            1,
            Duration::from_secs(60),
        ),
    );
    let conn = multi_agents_manager_lib::services::codex_desktop_ipc::connection::spawn_with_tuning(
        io,
        profile,
        1,
        multi_agents_manager_lib::services::codex_desktop_ipc::connection::ConnTuning {
            rpc_timeout: Duration::from_millis(150),
            ..Default::default()
        },
        registry.clone(),
    );
    handshake(&mut peer, "owner-1").await;
    let _ = wait_initialized(&conn).await;

    // 第一个 mutation（带 actionId）：写出但不回执 → RPC 超时后槽位持有
    let mut req1 = simple_request("thread-follower-start-turn");
    req1.mutating = true;
    req1.action_id = Some("act-cap-1".into());
    let t1 = request_in_task(&conn, req1);
    let f1 = tokio::time::timeout(Duration::from_secs(5), peer.recv())
        .await
        .expect("第一个 mutation 必须写出");
    assert_eq!(f1["method"], "thread-follower-start-turn");
    let o1 = tokio::time::timeout(Duration::from_secs(3), t1)
        .await
        .expect("超时必须有界返回")
        .expect("任务自身不 panic");
    assert_eq!(o1.delivery, Delivery::UnknownDelivery, "超时 = 可能已写出");
    assert_eq!(o1.reason_code.as_deref(), Some("timeout"));
    assert_eq!(registry.len(), 1, "超时后槽位必须持有（迟到关联不删）");

    // 第二个 mutation：槽位容量不足 → **写前**明确拒绝
    let mut req2 = simple_request("thread-follower-start-turn");
    req2.mutating = true;
    req2.action_id = Some("act-cap-2".into());
    let o2 = tokio::time::timeout(Duration::from_secs(2), conn.request(req2))
        .await
        .expect("写前拒绝必须有界返回");
    assert_eq!(o2.delivery, Delivery::NotSent, "容量不足 = 零投递");
    assert_eq!(
        o2.reason_code.as_deref(),
        Some("late_slot_capacity"),
        "容量不足的机器原因码"
    );
    // 写前拒绝：wire 上不得出现第二帧
    let more = tokio::time::timeout(Duration::from_millis(300), peer.recv()).await;
    assert!(more.is_err(), "容量不足必须写前拒绝（不得写帧）");

    // Gate B Critical #2 回归：被拒帧的字节预算必须退回。容量 1 已被占满，此后
    // 每个 actionId mutation 都走拒绝臂——批量放大泄漏（约 1.4 MiB > 1 MiB
    // OUTBOUND_BYTES），泄漏存在时预算耗尽、拒绝臂自身的 try_reserve 都会失败。
    let blob = "x".repeat(2048);
    for i in 0..700 {
        let mut req = simple_request("thread-follower-start-turn");
        req.mutating = true;
        req.action_id = Some(format!("act-cap-flood-{i}"));
        req.params = serde_json::json!({ "blob": blob });
        let o = tokio::time::timeout(Duration::from_secs(2), conn.request(req))
            .await
            .expect("拒绝臂必须有界返回");
        assert_eq!(
            o.reason_code.as_deref(),
            Some("late_slot_capacity"),
            "第 {i} 次拒绝：若变成 outbound_capacity 即预算泄漏"
        );
    }

    // 读 RPC（无 actionId）不占槽位、不因泄漏耗尽预算：照常写出
    let t3 = request_in_task(&conn, simple_request("thread-owner-discovery"));
    let f3 = tokio::time::timeout(Duration::from_secs(2), peer.recv())
        .await
        .expect("读 RPC 不受槽位容量约束（预算泄漏会在此以 outbound_capacity 暴露）");
    assert_eq!(f3["method"], "thread-owner-discovery");
    let _ = tokio::time::timeout(Duration::from_secs(2), t3).await;
    conn.shutdown().await;
}

// ============================================================
// UI-A：canonical 执行项 / 插话 / pending 归属（生产 ThreadMirror 同源）
// ============================================================

mod ui_a_projection {
    use multi_agents_manager_lib::services::codex_desktop_ipc::{
        mirror::ThreadMirror,
        types::{CapabilitySet, OwnerLease, ThreadKey},
    };
    use serde_json::{json, Value};

    fn key() -> ThreadKey {
        ThreadKey {
            host_id: "local".into(),
            thread_id: "ui-a".into(),
        }
    }

    fn lease() -> OwnerLease {
        OwnerLease {
            key: key(),
            client_id: "owner".into(),
            epoch: 1,
            generation: 1,
        }
    }

    fn caps() -> CapabilitySet {
        CapabilitySet {
            send: true,
            state: true,
            command: true,
            permissions: true,
            blocking_input: true,
            interrupt: true,
        }
    }

    fn state(turn: Value, requests: Vec<Value>) -> Value {
        json!({
            "turns": [], "requests": requests,
            "threadRuntimeStatus": {"type": "idle"},
            "turnHistory": {"kind": "canonical", "history": {
                "isComplete": true,
                "entitiesByKey": {"turn:t1": turn},
                "islands": [{"entries": [{"key": "turn:t1", "value": "turn:t1"}]}]
            }}
        })
    }

    fn mirror_of(change: Value) -> ThreadMirror {
        let mut mirror = ThreadMirror::new(key());
        mirror.apply(&lease(), &change).expect("snapshot");
        mirror
    }

    fn turn(items: Vec<Value>, status: &str) -> Value {
        json!({"turnId": "t1", "status": status, "items": items})
    }

    fn command(output: Value, status: &str) -> Value {
        json!({
            "type": "commandExecution", "id": "exec1",
            "command": "pnpm test", "cwd": "/workspace", "processId": "1234",
            "source": "unifiedExecStartup", "status": status,
            "aggregatedOutput": output, "exitCode": if status == "completed" { 0 } else { 1 },
            "durationMs": 123
        })
    }

    #[test]
    fn command_steering_pending_share_identity_across_tail_page_and_reconnect() {
        let change = json!({"type": "snapshot", "revision": 7, "conversationState": state(
            turn(vec![
                json!({"type":"userMessage","id":"u1","content":[{"type":"text","text":"开始"}]}),
                command(json!(" assertion failed "), "failed"),
                json!({"type":"steeringUserMessage","id":"steer1","status":"accepted",
                       "input":[{"type":"text","text":"补充约束","text_elements":[]}]}),
                json!({"type":"agentMessage","id":"a1","text":"最终交付"}),
            ], "failed"),
            vec![json!({"id":7,"method":"item/commandExecution/requestApproval","params":{
                "turnId":"t1","itemId":"exec1","command":"pnpm test","cwd":"/workspace"
            }})]
        )});
        let mut mirror = mirror_of(change.clone());
        let tail = mirror.project(caps());
        assert_eq!(
            tail.messages.len(),
            4,
            "执行项与插话都不得再落 unsupported 占位"
        );
        assert_eq!(tail.messages[1].kind, "commandExecution");
        assert_eq!(tail.messages[2].kind, "steeringUserMessage");
        assert_eq!(tail.messages[2].role, "user");
        assert_eq!(tail.messages[2].text, "补充约束");
        let execution = tail.messages[1]
            .command_execution
            .as_ref()
            .expect("结构化执行项");
        assert_eq!(execution.command.as_deref(), Some("pnpm test"));
        assert_eq!(execution.cwd.as_deref(), Some("/workspace"));
        assert_eq!(execution.output.as_deref(), Some(" assertion failed "));
        assert_eq!(execution.status.as_deref(), Some("failed"));
        assert_eq!(execution.exit_code, Some(1));
        assert!(!execution.redacted);
        assert!(!execution.truncated);
        let wire = serde_json::to_string(&tail).unwrap();
        assert!(!wire.contains("processId"));
        assert!(!wire.contains("unifiedExecStartup"));
        assert!(
            !wire.contains("durationMs"),
            "item/turn 时长语义未验，不下发"
        );
        assert_eq!(tail.pending[0].turn_id.as_deref(), Some("t1"));
        assert_eq!(tail.pending[0].item_id.as_deref(), Some("exec1"));
        assert_eq!(tail.pending[0].turn_status.as_deref(), Some("failed"));

        let page = mirror.messages_page(Some("a1"), &tail.history_token, 50);
        assert_eq!(page.messages.len(), 3);
        for projected in page.messages.iter().chain(tail.messages.iter()) {
            let original = tail.messages.iter().find(|m| m.id == projected.id).unwrap();
            assert_eq!(projected.turn_id, original.turn_id);
            assert_eq!(projected.turn_status, original.turn_status);
            assert_eq!(projected.command_execution, original.command_execution);
        }
        mirror.apply(&lease(), &change).expect("同帧重放");
        let reconnected = mirror.project(caps());
        assert_eq!(reconnected.messages, tail.messages);
        assert_eq!(reconnected.pending, tail.pending);
    }

    #[test]
    fn command_projection_redacts_secrets_and_bounds_output_without_success_guess() {
        let long = "x".repeat(80 * 1024);
        let output = format!("Authorization: Bearer super-secret\nTOKEN=another-secret\n{long}");
        let mirror = mirror_of(
            json!({"type":"snapshot","revision":1,"conversationState":state(
                turn(vec![command(json!(output), "failed")], "failed"), vec![]
            )}),
        );
        let projected = mirror.project(caps());
        let execution = projected.messages[0].command_execution.as_ref().unwrap();
        let serialized = serde_json::to_string(execution).unwrap();
        assert!(!serialized.contains("super-secret"));
        assert!(!serialized.contains("another-secret"));
        assert!(execution.redacted);
        assert!(execution.truncated);
        assert!(execution.output.as_deref().unwrap().len() <= 32 * 1024 + 256);
        assert_eq!(execution.status.as_deref(), Some("failed"));
        assert_eq!(projected.messages[0].turn_status.as_deref(), Some("failed"));
    }

    #[test]
    fn observed_windows_command_execution_golden_projects_safe_structure() {
        // OBSERVED（仓内脱敏实机夹具）：Windows 26.1013.4894.0，不是本次真机重抓。
        let change: Value = serde_json::from_str(include_str!(
            "fixtures/codex-desktop-ipc/observed/windows-4894-snapshot.sanitized.json"
        ))
        .unwrap();
        let mirror = mirror_of(change);
        let projected = mirror.project(caps());
        let commands: Vec<_> = projected
            .messages
            .iter()
            .filter(|message| message.kind == "commandExecution")
            .collect();
        assert_eq!(commands.len(), 4, "OBSERVED 金样的四个执行项全部保留");
        assert!(commands.iter().all(|message| {
            message.command_execution.as_ref().is_some_and(|execution| {
                execution.command.as_deref() == Some("<synthetic command>")
                    && execution.cwd.as_deref() == Some("C:\\Temp\\probe-project")
            })
        }));
        assert!(commands.iter().any(|message| {
            message.command_execution.as_ref().is_some_and(|execution| {
                execution.status.as_deref() == Some("failed") && execution.exit_code == Some(1)
            })
        }));
        let wire = serde_json::to_string(&projected).unwrap();
        assert!(!wire.contains("processId"));
        assert!(!wire.contains("unifiedExecStartup"));
    }
}
