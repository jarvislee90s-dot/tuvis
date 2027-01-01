// 同一条已核验的 Windows TCP 连接先认证再派发，关闭后不得重连。

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{json, Value};
use tokio::sync::Notify;

use super::*;

/// 与 `client::tests::descriptor()` 的登记版本一致；`/api/info` 必须通过版本互证。
const INFO_VERSION: &str = "2.0.22";
const BUSINESS_PATH: &str = "/api/session/ses_windows_write_once/prompt";
const PATCH_PATH: &str = "/api/session/ses_windows_patch_once";
const DELETE_PATH: &str = "/api/session/ses_windows_delete_once/inbox/item_windows_delete_once";

/// 用服务端实际收到的 Host 构造最小可核验 `/api/info`（pid / version / urls 三项齐全）。
fn info_body(request: &Recorded, pid: u32) -> String {
    let host = request
        .header("host")
        .expect("checked /api/info must carry the verified Host header");
    json!({
        "pid": pid,
        "version": INFO_VERSION,
        "urls": [format!("http://{host}")],
    })
    .to_string()
}

fn assert_basic(request: &Recorded) {
    let header = request
        .header("authorization")
        .expect("request must carry Basic credentials");
    let encoded = header.strip_prefix("Basic ").expect("Basic scheme");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .expect("base64 credentials");
    assert_eq!(decoded, format!("opencode:{PASSWORD}").into_bytes());
}

/// 同端点 + 真实 PID + 真实 creation 的已核验客户端。
fn checked_client(peer: &Peer, pid: u32) -> (NativeClient, ServiceDescriptor) {
    let creation = process_creation(pid).expect("test process must expose a creation stamp");
    let descriptor = descriptor(peer.port, runtime_key(pid, STARTED_AT_MS));
    let client =
        NativeClient::new_windows_at(descriptor.clone(), verified_peer_for(peer, pid, creation))
            .expect("same endpoint, real PID and real creation must construct");
    (client, descriptor)
}

async fn prepare_ok(
    client: &NativeClient,
    descriptor: &ServiceDescriptor,
) -> WindowsWriteConnection {
    client
        .prepare_windows_write(descriptor)
        .await
        .unwrap_or_else(|err| panic!("prepare must accept the verified generation: {err:?}"))
}

/// `WindowsWriteConnection` 不派生 `Debug`，不能用 `expect_err`。
async fn prepare_err(client: &NativeClient, descriptor: &ServiceDescriptor) -> NativeError {
    match client.prepare_windows_write(descriptor).await {
        Ok(_) => panic!("prepare must reject this generation"),
        Err(err) => err,
    }
}

/// 固定连接夹具：先应答可核验的 `/api/info`，再记录并应答恰好一次业务写。
///
/// 记录顺序固定为 `[GET /api/info, 唯一一次业务写]`。应答后连接保持打开，
/// 任何重连或重放都会让 `connections()` / 记录数变大，由 [`assert_one_prepared_write`]
/// 统一抓出。`reply` 为 `None` 表示无正文状态（如 204），只写状态行与空行。
async fn peer_for_one_prepared_write(status: &'static str, reply: Option<&'static str>) -> Peer {
    Peer::start(move |_index, request, mut stream, log| async move {
        let info = info_body(&request, std::process::id());
        write_json(&mut stream, "200 OK", &info).await;

        let Some(write) = read_request(&mut stream).await else {
            return;
        };
        log.lock().unwrap().push(write);
        match reply {
            Some(reply) => write_json(&mut stream, status, reply).await,
            None => write_raw(&mut stream, &format!("HTTP/1.1 {status}\r\n\r\n")).await,
        }

        // 应答后继续盯住同一条连接：任何重放都会进入记录并让断言从 2 变多。
        while let Some(extra) = read_request(&mut stream).await {
            log.lock().unwrap().push(extra);
        }
    })
    .await
}

/// 服务端证据：唯一一条 TCP 连接上只有 `/api/info` 和一次业务写，无重连、无重放。
///
/// 业务写的方法/路径/凭据必须命中；`expected_body` 为 `Some` 时按 `write_request`
/// 的 `json` 口径核对 Content-Type 与序列化正文，为 `None` 时要求无正文、无 Content-Type。
async fn assert_one_prepared_write(
    peer: &Peer,
    method: &str,
    path: &str,
    expected_body: Option<&Value>,
) {
    // 给任何潜在的重连/重放留出到达服务端的窗口。
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        peer.connections(),
        1,
        "认证 /api/info 与业务写必须共用同一条 TCP 连接"
    );
    let recorded = peer.take();
    assert_eq!(recorded.len(), 2, "只允许一次 /api/info 和一次业务写");
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(recorded[0].target, "/api/info");
    assert_basic(&recorded[0]);

    let write = &recorded[1];
    assert_eq!(write.method, method);
    assert_eq!(write.target, path);
    assert_basic(write);
    match expected_body {
        Some(body) => {
            assert_eq!(
                write.header("content-type"),
                Some("application/json"),
                "带正文的写必须与 write_request 的 json 口径一致"
            );
            assert_eq!(
                write.body,
                serde_json::to_vec(body).expect("serialize expected body"),
                "业务正文必须按共用协议原样上线"
            );
        }
        None => {
            assert!(write.body.is_empty(), "无正文的写不得携带业务正文");
            assert_eq!(
                write.header("content-type"),
                None,
                "无正文的写不得声明 Content-Type"
            );
        }
    }
}

/// 契约必须在业务写之前由同一已核验连接读取，不能借用另一连接的结果。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_checks_openapi_on_same_connection_before_matching_post() {
    let peer = Peer::start(|_index, request, mut stream, log| async move {
        let info = info_body(&request, std::process::id());
        write_json(&mut stream, "200 OK", &info).await;
        while let Some(request) = read_request(&mut stream).await {
            let is_openapi = request.method == "GET" && request.target == "/openapi.json";
            log.lock().unwrap().push(request);
            if is_openapi {
                let contract = include_str!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/opencode-native/openapi.contract.json"
                ));
                write_json(&mut stream, "200 OK", contract).await;
            } else {
                write_json(&mut stream, "200 OK", "{\"ok\":true}").await;
            }
        }
    })
    .await;

    let (client, descriptor) = checked_client(&peer, std::process::id());
    let (connection, _) = client
        .prepare_windows_write_with_contract(&descriptor)
        .await
        .unwrap_or_else(|err| panic!("contract preparation must succeed: {err:?}"));
    let body = json!({ "id": "msg_contract_checked", "text": "hello" });
    let reply = client
        .write_once_prepared(connection, BUSINESS_PATH, &body)
        .await;
    assert!(reply.is_ok(), "匹配契约的业务写应成功：{reply:?}");

    assert_eq!(peer.connections(), 1, "认证、契约核验和业务写必须共用连接");
    let recorded = peer.take();
    let requests: Vec<_> = recorded
        .iter()
        .map(|r| (r.method.as_str(), r.target.as_str()))
        .collect();
    assert_eq!(
        requests,
        [
            ("GET", "/api/info"),
            ("GET", "/openapi.json"),
            ("POST", BUSINESS_PATH),
        ]
    );
    for request in &recorded {
        assert_basic(request);
    }
    assert_eq!(recorded[2].body, serde_json::to_vec(&body).unwrap());
}

/// 可控扣住契约响应，供预算与取消场景复用；放行后继续记录同连接请求直到关闭。
#[cfg(windows)]
async fn held_openapi_peer(
    entered: Arc<Notify>,
    release: Arc<Notify>,
    closed: Arc<Notify>,
) -> Peer {
    Peer::start(move |_index, request, mut stream, log| {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        let closed = Arc::clone(&closed);
        async move {
            let info = info_body(&request, std::process::id());
            write_json(&mut stream, "200 OK", &info).await;
            while let Some(request) = read_request(&mut stream).await {
                let is_openapi = request.method == "GET" && request.target == "/openapi.json";
                log.lock().unwrap().push(request);
                if is_openapi {
                    entered.notify_one();
                    release.notified().await;
                }
            }
            closed.notify_one();
        }
    })
    .await
}

/// 传输层取消验证：测试超时仅用于模拟调用方撤销，不代表产品预算错误码。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_cancelled_while_openapi_is_held_sends_no_post() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let closed = Arc::new(Notify::new());
    let peer = held_openapi_peer(
        Arc::clone(&entered),
        Arc::clone(&release),
        Arc::clone(&closed),
    )
    .await;
    let (client, descriptor) = checked_client(&peer, std::process::id());
    {
        let operation = async {
            let (connection, _) = client
                .prepare_windows_write_with_contract(&descriptor)
                .await?;
            client
                .write_once_prepared(connection, BUSINESS_PATH, &json!({}))
                .await?;
            Ok::<(), NativeError>(())
        };
        tokio::pin!(operation);
        tokio::select! {
            result = tokio::time::timeout(Duration::from_secs(5), entered.notified()) => {
                result.expect("必须到达被扣住的 OpenAPI 请求");
            }
            result = &mut operation => panic!("契约响应尚未放行，操作不得结束: {result:?}"),
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut operation)
                .await
                .is_err(),
            "被扣住的契约读取必须在模拟的剩余时间内保持挂起"
        );
    }
    // 作用域结束丢弃 future；放行服务端后等待连接关闭，避免依赖调度时序。
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), closed.notified())
        .await
        .expect("取消后固定连接必须关闭");
    assert_only_contract_reads(&peer);
}

/// 负向夹具只在本机监听，记录同一连接上的所有请求；契约内容由测试指定。
#[cfg(windows)]
async fn contract_peer(contract: String) -> Peer {
    Peer::start(move |_index, request, mut stream, log| {
        let contract = contract.clone();
        async move {
            let info = info_body(&request, std::process::id());
            write_json(&mut stream, "200 OK", &info).await;
            while let Some(request) = read_request(&mut stream).await {
                let is_openapi = request.method == "GET" && request.target == "/openapi.json";
                log.lock().unwrap().push(request);
                if is_openapi {
                    write_json(&mut stream, "200 OK", &contract).await;
                } else {
                    write_json(&mut stream, "200 OK", "{\"ok\":true}").await;
                }
            }
        }
    })
    .await
}

#[cfg(windows)]
fn contract_fixture() -> Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/opencode-native/openapi.contract.json"
    )))
    .expect("valid isolated OpenAPI fixture")
}

#[cfg(windows)]
fn assert_only_contract_reads(peer: &Peer) {
    assert_eq!(peer.connections(), 1, "核验与拒绝必须在同一连接完成");
    let recorded = peer.take();
    let requests: Vec<_> = recorded
        .iter()
        .map(|request| (request.method.as_str(), request.target.as_str()))
        .collect();
    assert_eq!(
        requests,
        [("GET", "/api/info"), ("GET", "/openapi.json")],
        "拒绝时只允许认证与契约读取，业务写必须为零"
    );
}

/// 构造一份与给定契约绑定的写计划（负例与正例共用同一构造）。
#[cfg(windows)]
fn write_plan(
    contract: &Value,
    method: http::Method,
    path: &str,
    body: Option<Value>,
) -> WindowsWritePlan {
    WindowsWritePlan {
        operation: "send".to_string(),
        method,
        path: path.to_string(),
        native_scope: "ses_windows_write_once\0scope".to_string(),
        body,
        contract_sha256: contract_sha256(contract),
    }
}

/// 契约哈希变化：准备连接时读到的契约与计划封存的契约不一致 ⇒ 零业务写。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_rejects_changed_contract_without_business_write() {
    let expected = contract_fixture();
    let mut changed = expected.clone();
    changed["x-isolated-hash-change"] = json!(true);
    let peer = contract_peer(changed.to_string()).await;
    let (client, descriptor) = checked_client(&peer, std::process::id());
    let plan = write_plan(
        &expected,
        http::Method::POST,
        BUSINESS_PATH,
        Some(json!({"id":"msg_contract_checked", "text":"hello"})),
    );
    let result = client
        .prepare_windows_write_with_plan(&descriptor, plan)
        .await;
    assert_only_contract_reads(&peer);
    assert!(result.is_err(), "契约哈希变更必须拒绝业务写");
}

/// 受控 peer：等每条已接受连接真正关闭，再停止 accept 并收齐处理任务。
/// 停止信号与待接受连接同时就绪时优先接受连接，避免仅凭客户端返回时的快照断言。
#[cfg(windows)]
struct FinishedContractPeer {
    peer: Peer,
    closed: Arc<Notify>,
    stop: tokio::sync::oneshot::Sender<()>,
    server: tokio::task::JoinHandle<()>,
}

#[cfg(windows)]
impl FinishedContractPeer {
    async fn start(contract: String, detail: Value) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind isolated contract peer");
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let closed = Arc::new(Notify::new());
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        let server_requests = Arc::clone(&requests);
        let server_connections = Arc::clone(&connections);
        let server_closed = Arc::clone(&closed);
        let server = tokio::spawn(async move {
            let mut handlers = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    accepted = listener.accept() => {
                        let (mut stream, _) = accepted.expect("accept isolated connection");
                        server_connections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let log = Arc::clone(&server_requests);
                        let closed = Arc::clone(&server_closed);
                        let contract = contract.clone();
                        let detail = detail.to_string();
                        handlers.spawn(async move {
                            while let Some(request) = read_request(&mut stream).await {
                                let is_info = request.method == "GET" && request.target == "/api/info";
                                let is_contract = request.method == "GET" && request.target == "/openapi.json";
                                let is_detail = request.method == "GET" && request.target == "/api/session/ses_windows_write_once";
                                let info = is_info.then(|| info_body(&request, std::process::id()));
                                log.lock().unwrap().push(request);
                                if let Some(info) = info {
                                    write_json(&mut stream, "200 OK", &info).await;
                                } else if is_contract {
                                    write_json(&mut stream, "200 OK", &contract).await;
                                } else if is_detail {
                                    write_json(&mut stream, "200 OK", &detail).await;
                                } else {
                                    write_json(&mut stream, "404 Not Found", "{}").await;
                                }
                            }
                            closed.notify_one();
                        });
                    }
                    _ = &mut stopped => break,
                }
            }
            drop(listener);
            while let Some(result) = handlers.join_next().await {
                result.expect("isolated peer handler must finish");
            }
        });
        Self {
            peer: Peer {
                port,
                requests,
                connections,
            },
            closed,
            stop,
            server,
        }
    }

    async fn finish(self) -> Peer {
        tokio::time::timeout(Duration::from_secs(5), self.closed.notified())
            .await
            .expect("prepared connection must actually close");
        self.stop.send(()).expect("peer accept loop must still run");
        tokio::time::timeout(Duration::from_secs(5), self.server)
            .await
            .expect("peer handlers must terminate")
            .expect("peer accept loop must not panic");
        self.peer
    }
}

/// 合法 SID A 与仅替换 SID 的 B 使用相同操作、方法、正文、范围和契约。
// 当前无调用方（现行用例走 prompt_intent/write_plan）：保留供 SID 对照用例接入，局部 allow。
#[cfg(windows)]
#[allow(dead_code)]
fn prompt_plan(contract: &Value, path: &str) -> WindowsWritePlan {
    write_plan(
        contract,
        http::Method::POST,
        path,
        Some(json!({"id":"msg_contract_checked", "text":"hello"})),
    )
}

/// 这里只模拟上游已绑定的目标；真正的窗口、桥和准入仍由生产投影负责。
#[cfg(windows)]
fn prompt_intent(
    descriptor: &ServiceDescriptor,
    directory: &std::path::Path,
    contract: &Value,
    path: &str,
) -> WindowsWriteIntent {
    use crate::services::opencode_native::types::{NativeOperationId, NativeTarget};
    use sha2::{Digest, Sha256};
    let body = serde_json::to_vec(&json!({
        "id": "msg_contract_checked", "text": "hello", "delivery": "queue"
    }))
    .unwrap();
    WindowsWriteIntent {
        operation: NativeOperationId::Send,
        target: NativeTarget {
            runtime: descriptor.runtime.clone(),
            session_id: "ses_windows_write_once".to_string(),
            directory: directory.to_path_buf(),
        },
        object_id: None,
        message_id: Some("msg_contract_checked".to_string()),
        method: http::Method::POST,
        path: path.to_string(),
        body_sha256: Some(Sha256::digest(&body).into()),
        body: Some(body),
        contract_sha256: contract_sha256(contract),
    }
}

/// A 可封存且读取同连接详情；只改路径 SID 为 B 时，生产封存入口在详情读取前拒绝。
/// 这不是授权或 Router/worker 的正例，测试不发送被封存的写。
#[cfg(windows)]
#[tokio::test]
async fn windows_seal_rejects_other_session_on_declared_prompt_path() {
    let contract = contract_fixture();
    let temp = tempfile::tempdir().expect("isolated native project");
    let directory = temp
        .path()
        .canonicalize()
        .expect("canonical isolated project");
    let location = directory.to_str().expect("UTF-8 isolated project path");
    let project_id = "project_isolated_windows";
    let detail = json!({
        "id": "ses_windows_write_once",
        "projectID": project_id,
        "location": { "directory": location }
    });
    let other_path = "/api/session/ses_windows_other/prompt";
    assert!(NativeClient::contract_declares(
        &contract,
        "POST",
        BUSINESS_PATH
    ));
    assert!(NativeClient::contract_declares(
        &contract, "POST", other_path
    ));

    let fixture_a = FinishedContractPeer::start(contract.to_string(), detail.clone()).await;
    let (client_a, descriptor_a) = checked_client(&fixture_a.peer, std::process::id());
    let intent_a = prompt_intent(&descriptor_a, &directory, &contract, BUSINESS_PATH);
    let baseline = prompt_intent(&descriptor_a, &directory, &contract, BUSINESS_PATH);
    let (connection_a, contract_a) = client_a
        .prepare_windows_write_with_contract(&descriptor_a)
        .await
        .unwrap_or_else(|err| panic!("A connection preparation failed: {err:?}"));
    let sealed_a = client_a
        .seal_windows_action(
            connection_a,
            &contract_a,
            intent_a,
            location,
            project_id,
            |_, _| {},
        )
        .await
        .unwrap_or_else(|err| panic!("matching A intent must seal: {err:?}"));
    drop(sealed_a);
    let peer_a = fixture_a.finish().await;
    assert_eq!(peer_a.connections(), 1, "A 不得额外建连");
    let requests_a = peer_a.take();
    let targets_a: Vec<_> = requests_a
        .iter()
        .map(|r| (r.method.as_str(), r.target.as_str()))
        .collect();
    assert_eq!(
        targets_a,
        [
            ("GET", "/api/info"),
            ("GET", "/openapi.json"),
            ("GET", "/api/session/ses_windows_write_once")
        ]
    );
    for request in &requests_a {
        assert_basic(request);
    }

    let fixture_b = FinishedContractPeer::start(contract.to_string(), detail).await;
    let (client_b, descriptor_b) = checked_client(&fixture_b.peer, std::process::id());
    assert_eq!(descriptor_a.runtime, descriptor_b.runtime);
    let intent_b = prompt_intent(&descriptor_b, &directory, &contract, other_path);
    assert!(intent_b.operation == baseline.operation);
    assert_eq!(intent_b.target, baseline.target);
    assert_eq!(intent_b.object_id, baseline.object_id);
    assert_eq!(intent_b.message_id, baseline.message_id);
    assert_eq!(intent_b.method, baseline.method);
    assert_eq!(intent_b.body, baseline.body);
    assert_eq!(intent_b.body_sha256, baseline.body_sha256);
    assert_eq!(intent_b.contract_sha256, baseline.contract_sha256);
    assert_ne!(intent_b.path, baseline.path);
    let (connection_b, contract_b) = client_b
        .prepare_windows_write_with_contract(&descriptor_b)
        .await
        .unwrap_or_else(|err| panic!("B connection preparation failed: {err:?}"));
    let result = client_b
        .seal_windows_action(
            connection_b,
            &contract_b,
            intent_b,
            location,
            project_id,
            |_, _| {},
        )
        .await;
    let error = match result {
        Ok(sealed) => {
            drop(sealed);
            panic!("wrong SID for the same template must not be sealed");
        }
        Err(error) => error,
    };
    let peer_b = fixture_b.finish().await;
    assert_only_contract_reads(&peer_b);
    assert_eq!(
        error.code,
        codes::OC_PATH_INVALID,
        "must be rejected because path and original SID disagree"
    );
    for request in peer_b.take() {
        assert_basic(&request);
    }
}

#[cfg(windows)]
async fn assert_invalid_seal_rejected(mutate: impl FnOnce(&mut WindowsWriteIntent)) {
    let contract = contract_fixture();
    let temp = tempfile::tempdir().expect("isolated native project");
    let directory = temp
        .path()
        .canonicalize()
        .expect("canonical isolated project");
    let location = directory.to_str().expect("UTF-8 isolated project path");
    let project_id = "project_isolated_windows";
    let detail = json!({
        "id": "ses_windows_write_once",
        "projectID": project_id,
        "location": { "directory": location }
    });
    let fixture = FinishedContractPeer::start(contract.to_string(), detail).await;
    let (client, descriptor) = checked_client(&fixture.peer, std::process::id());
    let mut intent = prompt_intent(&descriptor, &directory, &contract, BUSINESS_PATH);
    mutate(&mut intent);
    let (connection, verified_contract) = client
        .prepare_windows_write_with_contract(&descriptor)
        .await
        .expect("contract preparation must succeed");
    let result = client
        .seal_windows_action(
            connection,
            &verified_contract,
            intent,
            location,
            project_id,
            |_, _| {},
        )
        .await;
    assert!(result.is_err(), "invalid intent must be rejected");
    drop(result);
    let peer = fixture.finish().await;
    assert_only_contract_reads(&peer);
}

/// 独立保留未声明路径负例，不以它代替同模板错 SID。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_rejects_unmatched_path_without_business_write() {
    assert_invalid_seal_rejected(|intent| {
        intent.path = "/api/session/other/not-declared".to_string();
    })
    .await;
}

/// 替换正文但保留原摘要：生产封存前拒绝，零业务写。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_rejects_unmatched_body_without_business_write() {
    assert_invalid_seal_rejected(|intent| {
        intent.body = Some(br#"{"id":"msg_different","text":"changed"}"#.to_vec());
    })
    .await;
}

/// 与操作不匹配的 method 在生产封存时拒绝，零业务写。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_rejects_unmatched_method_without_business_write() {
    assert_invalid_seal_rejected(|intent| {
        intent.method = http::Method::PATCH;
    })
    .await;
}

/// 新入口返回同一连接读取的契约，随后该连接只发送一次 POST。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_with_contract_returns_contract_and_posts_once_on_same_connection() {
    let expected = contract_fixture();
    let peer = contract_peer(expected.to_string()).await;
    let (client, descriptor) = checked_client(&peer, std::process::id());
    let (connection, contract) = match client
        .prepare_windows_write_with_contract(&descriptor)
        .await
    {
        Ok(prepared) => prepared,
        Err(err) => panic!("valid contract must prepare a connection: {err:?}"),
    };
    assert_eq!(contract, expected);

    let body = json!({ "id": "msg_contract_checked", "text": "hello" });
    let reply = client
        .write_once_prepared(connection, BUSINESS_PATH, &body)
        .await;
    assert!(reply.is_ok(), "prepared POST must succeed: {reply:?}");

    assert_eq!(peer.connections(), 1);
    let recorded = peer.take();
    let requests: Vec<_> = recorded
        .iter()
        .map(|request| (request.method.as_str(), request.target.as_str()))
        .collect();
    assert_eq!(
        requests,
        [
            ("GET", "/api/info"),
            ("GET", "/openapi.json"),
            ("POST", BUSINESS_PATH),
        ]
    );
    for request in &recorded {
        assert_basic(request);
    }
    assert_eq!(recorded[2].body, serde_json::to_vec(&body).unwrap());
}

/// 契约读取失败时不可取得可写连接，也不可发送业务请求。
#[cfg(windows)]
async fn assert_contract_prepare_rejected(status: &'static str, body: String) {
    let peer = Peer::start(move |_index, request, mut stream, log| {
        let body = body.clone();
        async move {
            let info = info_body(&request, std::process::id());
            write_json(&mut stream, "200 OK", &info).await;
            while let Some(request) = read_request(&mut stream).await {
                let is_openapi = request.method == "GET" && request.target == "/openapi.json";
                log.lock().unwrap().push(request);
                if is_openapi {
                    write_json(&mut stream, status, &body).await;
                } else {
                    write_json(&mut stream, "200 OK", "{\"ok\":true}").await;
                }
            }
        }
    })
    .await;
    let (client, descriptor) = checked_client(&peer, std::process::id());
    assert!(
        client
            .prepare_windows_write_with_contract(&descriptor)
            .await
            .is_err(),
        "invalid contract response must be rejected"
    );
    assert_only_contract_reads(&peer);
}

#[cfg(windows)]
#[tokio::test]
async fn windows_write_with_contract_rejects_invalid_json_without_post() {
    assert_contract_prepare_rejected("200 OK", "{invalid json".to_owned()).await;
}

#[cfg(windows)]
#[tokio::test]
async fn windows_write_with_contract_rejects_non_success_status_without_post() {
    assert_contract_prepare_rejected("503 Service Unavailable", contract_fixture().to_string())
        .await;
}

/// 正向：同一个已核验 TCP 连接先认证 `/api/info`，再承载恰好一个业务 POST。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_prepared_uses_one_checked_connection_for_info_then_one_post() {
    let peer = peer_for_one_prepared_write("200 OK", Some("{\"ok\":true}")).await;

    let pid = std::process::id();
    let (client, descriptor) = checked_client(&peer, pid);
    let connection = prepare_ok(&client, &descriptor).await;
    let body = json!({
        "messageID": "msg_windows_write_once",
        "parts": [{ "type": "text", "text": "hello" }],
    });

    let reply = client
        .write_once_prepared(connection, BUSINESS_PATH, &body)
        .await
        .expect("prepared connection must carry the business POST");
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, Some(json!({ "ok": true })));

    assert_one_prepared_write(&peer, "POST", BUSINESS_PATH, Some(&body)).await;
}

/// 正向：同一个已核验 TCP 连接先认证 `/api/info`，再承载恰好一个业务 PATCH；
/// 正文序列化口径与生产 `patch_once` 相同（JSON + application/json）。
#[cfg(windows)]
#[tokio::test]
async fn windows_patch_prepared_uses_one_checked_connection_for_info_then_one_patch() {
    let peer = peer_for_one_prepared_write("204 No Content", None).await;

    let pid = std::process::id();
    let (client, descriptor) = checked_client(&peer, pid);
    let connection = prepare_ok(&client, &descriptor).await;
    let body = json!({ "title": "renamed by tuvis" });

    let reply = client
        .patch_once_prepared(connection, PATCH_PATH, &body)
        .await
        .expect("prepared connection must carry the business PATCH");
    assert_eq!(reply.status, 204);
    assert_eq!(reply.body, None);

    assert_one_prepared_write(&peer, "PATCH", PATCH_PATH, Some(&body)).await;
}

/// 正向：同一个已核验 TCP 连接先认证 `/api/info`，再承载恰好一个业务 DELETE；
/// DELETE 与生产 `delete_once` 同口径：无正文、无 Content-Type。
#[cfg(windows)]
#[tokio::test]
async fn windows_delete_prepared_uses_one_checked_connection_for_info_then_one_delete() {
    let peer = peer_for_one_prepared_write("204 No Content", None).await;

    let pid = std::process::id();
    let (client, descriptor) = checked_client(&peer, pid);
    let connection = prepare_ok(&client, &descriptor).await;

    let reply = client
        .delete_once_prepared(connection, DELETE_PATH)
        .await
        .expect("prepared connection must carry the business DELETE");
    assert_eq!(reply.status, 204);
    assert_eq!(reply.body, None);

    assert_one_prepared_write(&peer, "DELETE", DELETE_PATH, None).await;
}

/// 回归：prepared POST 已到达服务端、2xx 尚未读回时连接被作废——
/// 读回应答后必须按已作废失败，不能把旧代际的 2xx 当成成功回执发布；
/// 同时已出网的写不得重连、重发，服务端只能看到一次 GET 和一次 POST。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_prepared_invalidated_after_post_is_not_published_or_replayed() {
    let post_received = Arc::new(Notify::new());
    let release_reply = Arc::new(Notify::new());
    let peer = {
        let post_received = Arc::clone(&post_received);
        let release_reply = Arc::clone(&release_reply);
        Peer::start(move |_index, request, mut stream, log| {
            let post_received = Arc::clone(&post_received);
            let release_reply = Arc::clone(&release_reply);
            async move {
                let info = info_body(&request, std::process::id());
                write_json(&mut stream, "200 OK", &info).await;

                let Some(write) = read_request(&mut stream).await else {
                    return;
                };
                log.lock().unwrap().push(write);
                // POST 已到达服务端：扣住 2xx，等测试在客户端一侧作废连接后再放行。
                post_received.notify_one();
                release_reply.notified().await;
                write_json(&mut stream, "200 OK", "{\"ok\":true}").await;

                // 应答后继续盯住同一条连接：任何重放都会进入记录并让断言从 2 变多。
                while let Some(extra) = read_request(&mut stream).await {
                    log.lock().unwrap().push(extra);
                }
            }
        })
        .await
    };

    let pid = std::process::id();
    let (client, descriptor) = checked_client(&peer, pid);
    let connection = prepare_ok(&client, &descriptor).await;
    let body = json!({
        "messageID": "msg_windows_write_invalidated_before_reply",
        "parts": [{ "type": "text", "text": "must not be replayed" }],
    });

    let write = client.write_once_prepared(connection, BUSINESS_PATH, &body);
    tokio::pin!(write);
    let post_arrived = tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(5), post_received.notified()) => result,
        result = &mut write => {
            panic!("2xx 尚未放行，prepared 写不得提前结束：{result:?}")
        }
    };
    // 等到 POST 真正到达服务端，证明请求已出网、应答仍被扣住。
    post_arrived.expect("peer must receive the prepared POST before invalidate");

    // 请求已出网、2xx 未读回：此时作废连接，再放行服务端应答。
    client.invalidate();
    release_reply.notify_one();

    let err = write
        .await
        .expect_err("invalidated client must not publish the held 2xx as success");
    assert_eq!(err.code, codes::OC_UNAUTHORIZED);
    assert!(!err.message.contains(PASSWORD), "{}", err.message);
    assert!(client.is_invalidated());

    assert_one_prepared_write(&peer, "POST", BUSINESS_PATH, Some(&body)).await;
}

/// 认证响应尚未放行时撤销，后续契约读取和业务写均不能出网。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_invalidated_while_info_response_is_held_sends_no_more_requests() {
    let info_received = Arc::new(Notify::new());
    let release_info = Arc::new(Notify::new());
    let peer = {
        let info_received = Arc::clone(&info_received);
        let release_info = Arc::clone(&release_info);
        Peer::start(move |_index, request, mut stream, log| {
            let info_received = Arc::clone(&info_received);
            let release_info = Arc::clone(&release_info);
            async move {
                let info = info_body(&request, std::process::id());
                info_received.notify_one();
                release_info.notified().await;
                write_json(&mut stream, "200 OK", &info).await;
                while let Some(extra) = read_request(&mut stream).await {
                    log.lock().unwrap().push(extra);
                    let contract = include_str!(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/tests/fixtures/opencode-native/openapi.contract.json"
                    ));
                    write_json(&mut stream, "200 OK", contract).await;
                }
            }
        })
        .await
    };
    let (client, descriptor) = checked_client(&peer, std::process::id());
    let operation = async {
        let connection = client.prepare_windows_write(&descriptor).await?;
        client
            .write_once_prepared(connection, BUSINESS_PATH, &json!({}))
            .await?;
        Ok::<(), NativeError>(())
    };
    tokio::pin!(operation);
    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(5), info_received.notified()) => {
            result.expect("peer must receive /api/info");
        }
        _ = &mut operation => panic!("operation ended before the held response was released"),
    }
    client.invalidate();
    release_info.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), &mut operation)
        .await
        .expect("invalidated operation must finish");
    assert!(result.is_err(), "invalidated operation must fail");
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(peer.connections(), 1);
    let requests = peer.take();
    assert_eq!(requests.len(), 1, "不得读取契约或发送业务写");
    assert_eq!(
        (requests[0].method.as_str(), requests[0].target.as_str()),
        ("GET", "/api/info")
    );
    assert_basic(&requests[0]);
}

/// 已完成一次读取后撤销，第二次读取不得携带旧凭据出网。
#[cfg(windows)]
#[tokio::test]
async fn windows_read_invalidated_before_second_get_sends_no_old_credentials() {
    let peer = Peer::start(|_index, _request, mut stream, log| async move {
        write_json(&mut stream, "200 OK", "{} ").await;
        while let Some(request) = read_request(&mut stream).await {
            log.lock().unwrap().push(request);
            write_json(&mut stream, "200 OK", "{} ").await;
        }
    })
    .await;
    let (client, _) = checked_client(&peer, std::process::id());
    client
        .read_json("/api/info", &[])
        .await
        .expect("first GET succeeds");
    client.invalidate();
    let err = client
        .read_json("/api/info", &[])
        .await
        .expect_err("second GET must be rejected");
    assert_eq!(err.code, codes::OC_UNAUTHORIZED);
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(peer.connections(), 1, "撤销后不得重新建连");
    let requests = peer.take();
    assert_eq!(requests.len(), 1, "撤销后不得发送第二个 GET");
    assert_eq!(
        (requests[0].method.as_str(), requests[0].target.as_str()),
        ("GET", "/api/info")
    );
    assert_basic(&requests[0]);
}

/// 负向：`/api/info` 之后对端关闭已固定连接，业务写必须拒绝；
/// 不得重新建连（第二个 TCP），也不得发出业务 POST。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_prepared_refuses_connection_closed_after_info_without_reconnect() {
    let close = Arc::new(Notify::new());
    let closed = Arc::new(Notify::new());
    let peer = {
        let close = Arc::clone(&close);
        let closed = Arc::clone(&closed);
        Peer::start(move |_index, request, mut stream, _log| {
            let close = Arc::clone(&close);
            let closed = Arc::clone(&closed);
            async move {
                let info = info_body(&request, std::process::id());
                write_json(&mut stream, "200 OK", &info).await;
                // 让 prepare 先拿到并核验 /api/info，再在测试控制下关闭这条固定连接。
                close.notified().await;
                drop(stream);
                closed.notify_one();
            }
        })
        .await
    };

    let pid = std::process::id();
    let (client, descriptor) = checked_client(&peer, pid);
    let connection = prepare_ok(&client, &descriptor).await;

    close.notify_one();
    closed.notified().await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }

    let err = tokio::time::timeout(
        Duration::from_secs(5),
        client.write_once_prepared(
            connection,
            BUSINESS_PATH,
            &json!({ "parts": [{ "type": "text", "text": "must not be written" }] }),
        ),
    )
    .await
    .expect("closed prepared connection must fail promptly")
    .expect_err("closed prepared connection must refuse the business write");
    assert_eq!(err.code, codes::OC_TRANSPORT_FAILED);
    assert!(!err.message.contains(PASSWORD), "{}", err.message);

    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(peer.connections(), 1, "已固定连接关闭后不得重新建连");
    let recorded = peer.take();
    assert_eq!(recorded.len(), 1, "只允许 /api/info 到达服务端");
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(recorded[0].target, "/api/info");
}

/// 负向：过期 peer 代际（真实 PID + 错误 creation）必须在 Basic `/api/info` 之前拒绝。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_prepare_rejects_stale_peer_generation_before_basic_auth() {
    let peer = Peer::start(|_index, request, mut stream, _log| async move {
        let info = info_body(&request, std::process::id());
        write_json(&mut stream, "200 OK", &info).await;
        hold_forever().await;
    })
    .await;

    let pid = std::process::id();
    let creation = process_creation(pid).expect("test process must expose a creation stamp");
    let descriptor = descriptor(peer.port, runtime_key(pid, STARTED_AT_MS));
    let client = NativeClient::new_windows_at(
        descriptor.clone(),
        verified_peer_for(&peer, pid, creation ^ 1),
    )
    .expect("construction checks endpoint/PID; creation is verified on the actual connection");

    let err = prepare_err(&client, &descriptor).await;
    assert_eq!(err.code, codes::OC_GENERATION_MISMATCH);
    assert!(!err.message.contains(PASSWORD), "{}", err.message);

    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(peer.count(), 0, "过期代际不得发出 Basic 认证的 /api/info");
    assert!(peer.take().is_empty());
    assert!(peer.connections() <= 1, "拒绝不得触发重连");
}

/// 负向：连接本身已核验，但 `/api/info` 自报另一服务 PID（另一代际）时，
/// prepare 必须在返回可写连接之前失败，且业务写为零。
#[cfg(windows)]
#[tokio::test]
async fn windows_write_prepare_rejects_info_from_another_generation_before_write() {
    let peer = Peer::start(|_index, request, mut stream, _log| async move {
        let info = info_body(&request, std::process::id() + 1);
        write_json(&mut stream, "200 OK", &info).await;
        hold_forever().await;
    })
    .await;

    let pid = std::process::id();
    let (client, descriptor) = checked_client(&peer, pid);
    let err = prepare_err(&client, &descriptor).await;
    assert_eq!(err.code, codes::OC_GENERATION_MISMATCH);
    assert!(!err.message.contains(PASSWORD), "{}", err.message);

    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(peer.connections(), 1, "核验失败不得重试连接");
    let recorded = peer.take();
    assert_eq!(recorded.len(), 1, "只有 /api/info 可以到达，业务写必须为零");
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(recorded[0].target, "/api/info");
}
