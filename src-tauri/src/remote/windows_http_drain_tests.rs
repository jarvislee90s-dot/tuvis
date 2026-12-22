//! Windows HTTP 停服排空契约。由 remote 模块在生产接缝就绪后注册。
//! 使用内存事件和本机回环连接，不访问桥或用户数据。

use super::{DrainKind, DrainOwner, FailedBindStep, HttpDrain};

fn failed_owner(listener_token: u64, bridge_epoch: u64) -> DrainOwner {
    DrainOwner {
        listener_token,
        bridge_epoch,
        kind: DrainKind::BindFailed,
    }
}
use crate::services::opencode_native::{BridgePaths, DiscoveryInput, NativeHub};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use tokio::sync::oneshot;

type BridgeFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'static>>;

struct BridgeResource(Arc<AtomicUsize>);

impl Drop for BridgeResource {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

/// 测试只替换 HTTP 退出和桥释放的外部事件；排空状态由真实 HttpDrain 管理。
struct Fixture {
    drain: HttpDrain,
    http_exit: Option<oneshot::Sender<()>>,
    bridge_results: VecDeque<oneshot::Sender<Result<(), String>>>,
    bridge_calls: Arc<AtomicUsize>,
    bridge_drops: Arc<AtomicUsize>,
}

impl Fixture {
    fn new(token: u64) -> Self {
        let drain = HttpDrain::new();
        let (http_exit, http_wait) = oneshot::channel::<()>();
        let mut bridge_results = VecDeque::new();
        let mut bridge_receivers = VecDeque::new();
        for _ in 0..2 {
            let (sender, receiver) = oneshot::channel::<Result<(), String>>();
            bridge_results.push_back(sender);
            bridge_receivers.push_back(receiver);
        }
        let bridge_receivers = Arc::new(Mutex::new(bridge_receivers));
        let bridge_calls = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&bridge_calls);
        let bridge_drops = Arc::new(AtomicUsize::new(0));
        let drops = Arc::clone(&bridge_drops);
        drain.begin(
            token,
            Box::pin(async move {
                http_wait.await.expect("HTTP 退出信号不可丢失");
            }),
            Box::new(move || -> BridgeFuture {
                calls.fetch_add(1, Ordering::SeqCst);
                let receiver = bridge_receivers
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("桥释放调用次数超过预期");
                let resource = BridgeResource(Arc::clone(&drops));
                Box::pin(async move {
                    let _resource = resource;
                    receiver.await.expect("桥释放信号不可丢失")
                })
            }),
        );
        Self {
            drain,
            http_exit: Some(http_exit),
            bridge_results,
            bridge_calls,
            bridge_drops,
        }
    }

    fn exit_http(&mut self) {
        self.http_exit.take().unwrap().send(()).unwrap();
    }

    fn bridge_calls(&self) -> usize {
        self.bridge_calls.load(Ordering::SeqCst)
    }
}

// 回环与生产夹具共用进程级状态，必须串行。与桥模块共用 `SERVER_GLOBAL_FIXTURE_LOCK`
//（同一组 `SERVER_HANDLE`/意图代/LAN 限制位/回环端口），防止并行运行时互相覆盖。
use super::super::SERVER_GLOBAL_FIXTURE_LOCK as LOOPBACK_LOCK;
const TEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

struct AbortServer(tokio::task::JoinHandle<()>);

impl Drop for AbortServer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn loopback_request(router: axum::Router) -> (tokio::net::TcpStream, AbortServer) {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::time::timeout(TEST_TIMEOUT, tokio::net::TcpListener::bind("127.0.0.1:0"))
        .await
        .expect("绑定监听器超时")
        .expect("绑定监听器失败");
    let address = listener.local_addr().unwrap();
    let server = AbortServer(tokio::spawn(async move {
        axum::serve(listener, super::track_connections_layer(router))
            .await
            .expect("HTTP 服务失败");
    }));
    let mut client = tokio::time::timeout(TEST_TIMEOUT, tokio::net::TcpStream::connect(address))
        .await
        .expect("连接超时")
        .expect("连接失败");
    tokio::time::timeout(
        TEST_TIMEOUT,
        client.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"),
    )
    .await
    .expect("发送请求超时")
    .expect("发送请求失败");
    (client, server)
}

async fn wait_for_active_connection() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        while super::connection_tracker().active() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("等待在途连接超时");
}

#[tokio::test]
async fn drain_waits_for_loopback_handler_to_complete() {
    let _lock = tokio::time::timeout(TEST_TIMEOUT, LOOPBACK_LOCK.lock())
        .await
        .expect("等待测试锁超时");
    let release = Arc::new(tokio::sync::Notify::new());
    let handler_release = Arc::clone(&release);
    let router = axum::Router::new().route(
        "/",
        axum::routing::get(move || async move {
            handler_release.notified().await;
            "done"
        }),
    );
    let (_client, _server) = loopback_request(router).await;
    wait_for_active_connection().await;

    let drain = super::drain_connections();
    tokio::pin!(drain);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut drain)
            .await
            .is_err()
    );
    release.notify_one();
    tokio::time::timeout(TEST_TIMEOUT, &mut drain)
        .await
        .expect("排空超时")
        .expect("排空失败");
}

#[tokio::test]
async fn drain_waits_for_loopback_streaming_body_to_end() {
    use tokio::io::AsyncReadExt;

    let _lock = tokio::time::timeout(TEST_TIMEOUT, LOOPBACK_LOCK.lock())
        .await
        .expect("等待测试锁超时");
    let (sender, receiver) =
        tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::convert::Infallible>>(1);
    sender
        .try_send(Ok(axum::body::Bytes::from_static(b"stream started")))
        .unwrap();
    let receiver = Arc::new(Mutex::new(Some(receiver)));
    let router = axum::Router::new().route(
        "/",
        axum::routing::get(move || {
            let receiver = receiver.lock().unwrap().take().expect("只应收到一次请求");
            async move {
                axum::body::Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(receiver))
            }
        }),
    );
    let (mut client, _server) = loopback_request(router).await;
    let mut buffer = [0u8; 1024];
    let count = tokio::time::timeout(TEST_TIMEOUT, client.read(&mut buffer))
        .await
        .expect("读取响应超时")
        .expect("读取响应失败");
    assert!(count > 0, "服务端未返回响应");
    wait_for_active_connection().await;

    let drain = super::drain_connections();
    tokio::pin!(drain);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut drain)
            .await
            .is_err()
    );
    drop(sender);
    tokio::time::timeout(TEST_TIMEOUT, &mut drain)
        .await
        .expect("排空超时")
        .expect("排空失败");
}

// 以下测试走生产启动任务和停服协调器，与回环测试共用 LOOPBACK_LOCK。
const PRODUCTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

struct ProductionGlobals {
    token: u64,
    previous_intent: u64,
    previous_lan_restricted: bool,
}

impl ProductionGlobals {
    fn take_handle(&self) -> crate::remote::ServerHandleSlot {
        let mut slot = super::super::SERVER_HANDLE.lock().unwrap();
        assert!(
            slot.as_ref().is_some_and(|handle| {
                handle.reserved_listener_token.load(Ordering::SeqCst) == self.token
            }),
            "全局槽必须仍属于本夹具"
        );
        slot.take()
    }
}

impl Drop for ProductionGlobals {
    fn drop(&mut self) {
        let mut slot = super::super::SERVER_HANDLE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|handle| {
            handle.reserved_listener_token.load(Ordering::SeqCst) == self.token
        }) {
            if let Some(handle) = slot.take() {
                handle.abort();
            }
        }
        super::super::SERVER_INTENT_REVISION.store(self.previous_intent, Ordering::SeqCst);
        super::super::LAN_BIND_RESTRICTED.store(self.previous_lan_restricted, Ordering::SeqCst);
    }
}

struct ProductionFixture {
    _temp: tempfile::TempDir,
    state: Arc<crate::remote::server::RemoteState>,
    hub: Arc<crate::services::opencode_native::NativeHub>,
    globals: ProductionGlobals,
    control: Arc<super::HttpServeControl>,
    port: u16,
    endpoint: String,
}

/// 装配闭包额外拿到本代静态预留的监听令牌；生产 `start_opencode_outbox` 也由
/// 启动方捕获同一令牌，旧装配不得在执行时重读全局当前令牌。
type SetupWithTokenFn = dyn Fn(Arc<crate::remote::server::RemoteState>, u64) + Send + Sync;

/// `start_with_parts` 的参数包：8 个配置项收成一包，避免夹具核心函数参数膨胀（clippy::too_many_arguments）。
struct ProductionFixtureParts {
    temp: tempfile::TempDir,
    paths: BridgePaths,
    input: DiscoveryInput,
    setup: Arc<SetupWithTokenFn>,
    board_snapshot_version: u64,
    isolated_hub: bool,
    start_bridge_supported: bool,
    wait_bridge: bool,
}

impl ProductionFixture {
    async fn start() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let input = DiscoveryInput {
            state_file: temp.path().join("absent-service.json"),
            home: temp.path().to_path_buf(),
        };
        Self::start_with_parts(ProductionFixtureParts {
            temp,
            paths,
            input,
            setup: Arc::new(|_, _| {}),
            board_snapshot_version: 0,
            isolated_hub: false,
            start_bridge_supported: true,
            wait_bridge: true,
        })
        .await
    }

    async fn start_with_snapshot(board_snapshot_version: u64) -> Self {
        Self::start_with_setup_and_snapshot(Arc::new(|_, _| {}), board_snapshot_version).await
    }

    async fn start_with_setup(setup: Arc<SetupWithTokenFn>) -> Self {
        Self::start_with_setup_and_snapshot(setup, 0).await
    }

    /// SSE 与旧代装配都不需要真实桥：使用私有 ObservationStore 的 isolated hub
    /// 且禁止启动桥，避免共享观察缓存里的真实 PID 查询。
    async fn start_with_setup_and_snapshot(
        setup: Arc<SetupWithTokenFn>,
        board_snapshot_version: u64,
    ) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let input = DiscoveryInput {
            state_file: temp.path().join("absent-service.json"),
            home: temp.path().to_path_buf(),
        };
        Self::start_with_parts(ProductionFixtureParts {
            temp,
            paths,
            input,
            setup,
            board_snapshot_version,
            isolated_hub: true,
            start_bridge_supported: false,
            wait_bridge: false,
        })
        .await
    }

    /// 夹具核心：可选择私有观察 Hub、是否允许起桥，以及是否等待桥发布。
    async fn start_with_parts(parts: ProductionFixtureParts) -> Self {
        let ProductionFixtureParts {
            temp,
            paths,
            input,
            setup,
            board_snapshot_version,
            isolated_hub,
            start_bridge_supported,
            wait_bridge,
        } = parts;
        use std::sync::atomic::AtomicU64;

        assert!(
            !isolated_hub || !start_bridge_supported,
            "isolated hub cannot start a bridge"
        );
        assert!(
            super::super::HTTP_DRAIN.rebind_allowed(),
            "前一测试必须清理全局排空工作"
        );
        let fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> = Arc::new(|_| None);
        let hub = Arc::new(if isolated_hub {
            NativeHub::with_isolated_sources_for_tests(
                crate::remote::pairing::DeviceStore::memory(),
                input.clone(),
                Arc::clone(&fact),
                None,
                None,
            )
        } else {
            NativeHub::with_sources(
                crate::remote::pairing::DeviceStore::memory(),
                input.clone(),
                Arc::clone(&fact),
                None,
                None,
            )
        });
        let mut state = crate::remote::server::test_remote_state_with_native_hub(Arc::clone(&hub));
        // 进程内 ConsoleMount：避免 router_with_static 回落 console_mount::production()
        // 进而初始化生产 STATE / 真实 DeviceStore / Codex IPC 与本机进程枚举。
        state.dsh_console_mount = Some(Arc::new(crate::remote::console_mount::ConsoleMount::new()));
        state.board_snapshot_source = Some(Box::new(move || {
            crate::adapter::scan_bus::RemoteSessionSnapshot {
                data: crate::session::SessionsResponse {
                    sessions: Vec::new(),
                    total_count: 0,
                    waiting_count: 0,
                },
                window_creations: Default::default(),
                version: board_snapshot_version,
            }
        }));
        let state = Arc::new(state);
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let reserved_token = hub.reserve_listener_token_for_tests();
        let task_hub = Arc::clone(&hub);
        let bridge_hub = Arc::clone(&hub);
        let task_state = Arc::clone(&state);
        let globals = {
            let slot = super::super::SERVER_HANDLE.lock().unwrap();
            assert!(slot.is_none(), "生产夹具要求全局句柄槽为空");
            ProductionGlobals {
                token: reserved_token,
                previous_intent: super::super::SERVER_INTENT_REVISION.load(Ordering::SeqCst),
                previous_lan_restricted: super::super::LAN_BIND_RESTRICTED.load(Ordering::SeqCst),
            }
        };
        // clippy await_holding_lock：guard 作用域收进块内，监听就绪 await 前出锁。
        let started = {
            let mut slot = super::super::SERVER_HANDLE.lock().unwrap();
            assert!(slot.is_none(), "安装监听前全局句柄槽必须仍为空");
            super::super::SERVER_INTENT_REVISION
                .store(globals.previous_intent | 1, Ordering::SeqCst);
            super::super::LAN_BIND_RESTRICTED.store(false, Ordering::SeqCst);
            super::super::start_server_core(
                &mut slot,
                || Ok(("127.0.0.1".to_owned(), port)),
                || panic!("回环不读取外网确认"),
                move |bind, port| {
                    let token = Arc::new(AtomicU64::new(0));
                    let reserved = Arc::new(AtomicU64::new(reserved_token));
                    let setup = Arc::clone(&setup);
                    let setup_token = reserved_token;
                    let task = tauri::async_runtime::spawn(super::super::run_server_task(
                        bind,
                        port,
                        task_hub,
                        task_state,
                        start_bridge_supported,
                        move || {
                            Box::pin(async move {
                                bridge_hub.start_bridge_with(paths, input, fact).await
                            })
                        },
                        |_| {},
                        Arc::new(move |state| setup(state, setup_token)),
                        |_| {},
                        Arc::new(std::sync::atomic::AtomicBool::new(false)),
                        Arc::clone(&token),
                        Arc::clone(&reserved),
                    ));
                    (task, token, reserved)
                },
            )
        };
        assert!(started.unwrap());
        let (control, endpoint) = tokio::time::timeout(PRODUCTION_TIMEOUT, async {
            loop {
                if wait_bridge {
                    if let (Some(control), Some(runtime)) =
                        (super::serve_control(reserved_token), hub.bridge_runtime())
                    {
                        break (control, runtime.endpoint_for_tests());
                    }
                } else if let Some(control) = super::serve_control(reserved_token) {
                    if hub.listener_token_for_tests() == reserved_token {
                        break (control, String::new());
                    }
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("真实监听和桥必须就绪");
        assert_eq!(hub.listener_token_for_tests(), reserved_token);
        Self {
            _temp: temp,
            state,
            hub,
            globals,
            control,
            port,
            endpoint,
        }
    }

    async fn stop(&mut self) -> Result<(), String> {
        super::super::stop_server_with_async(
            self.state.as_ref(),
            Some(self.globals.take_handle()),
            false,
            || {},
        )
        .await
    }
}

async fn wait_for_accept(control: &super::HttpServeControl) {
    tokio::time::timeout(PRODUCTION_TIMEOUT, control.tracker().wait_accepted(1))
        .await
        .expect("真实监听必须 accept 客户端");
    assert_eq!(control.active(), 1);
}

/// 隔离 gate 认证成功后的 scan_bus 唤醒：持全局测试锁并把 Action 唤醒接到
/// 一次性测试通道；Drop 时还原 TEST_TX，避免真实扫描线程接手。
struct ScanWakeSinkGuard {
    _serial: std::sync::MutexGuard<'static, ()>,
}

impl ScanWakeSinkGuard {
    fn install() -> (
        Self,
        std::sync::mpsc::Receiver<crate::adapter::scan_bus::ScanReason>,
    ) {
        let serial = crate::adapter::scan_bus::test_guard();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::adapter::scan_bus::set_test_tx_for_test(Some(tx));
        (Self { _serial: serial }, rx)
    }
}

impl Drop for ScanWakeSinkGuard {
    fn drop(&mut self) {
        crate::adapter::scan_bus::set_test_tx_for_test(None);
    }
}

/// 真实回环 SSE 夹具：内存设备库 + 真实 gate/cookie + 真实 handler。
fn persist_loopback_device(state: &crate::remote::server::RemoteState, id: &str) {
    state.store.with(|conn| {
        crate::remote::pairing::persist_device(
            conn,
            &crate::remote::pairing::NewDevice {
                id: id.to_owned(),
                name: String::new(),
                ua: format!("ua-{id}"),
                origin_ip: format!("ip-{id}"),
                via: String::new(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .expect("测试设备必须能持久化到内存库");
    });
}

/// 通过真实 TCP 请求建立 SSE，读到 fixture 固定快照版本才返回。
async fn open_loopback_sse(
    port: u16,
    device: &str,
    expected_snapshot_version: u64,
) -> tokio::net::TcpStream {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut client = tokio::time::timeout(
        PRODUCTION_TIMEOUT,
        tokio::net::TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .expect("connect to loopback listener timed out")
    .expect("connect to loopback listener failed");
    client
        .write_all(
            format!(
                "GET /m/api/v1/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                 Cookie: mam_device={device}\r\nAccept: text/event-stream\r\n\
                 Connection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .expect("failed to send SSE request");
    let mut received = Vec::new();
    let snapshot_marker = format!("\"version\":{expected_snapshot_version}");
    tokio::time::timeout(PRODUCTION_TIMEOUT, async {
        let mut chunk = [0u8; 2048];
        loop {
            let read = client.read(&mut chunk).await.expect("读取 SSE 响应失败");
            assert!(read > 0, "SSE 在首帧快照前关闭");
            received.extend_from_slice(&chunk[..read]);
            let text = String::from_utf8_lossy(&received);
            if let Some(headers_end) = text.find("\r\n\r\n") {
                let headers = &text[..headers_end];
                assert!(
                    headers.starts_with("HTTP/1.1 200"),
                    "SSE 请求未通过真实门禁: {headers}"
                );
                assert!(
                    headers
                        .to_ascii_lowercase()
                        .contains("content-type: text/event-stream"),
                    "SSE 响应缺少 text/event-stream: {headers}"
                );
            }
            if text.contains("event: snapshot") && text.contains(snapshot_marker.as_str()) {
                break;
            }
        }
    })
    .await
    .expect("读取 SSE 固定快照超时");
    client
}

async fn wait_for_loopback_eof(client: &mut tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt;
    tokio::time::timeout(PRODUCTION_TIMEOUT, async {
        let mut chunk = [0u8; 2048];
        loop {
            if client
                .read(&mut chunk)
                .await
                .expect("读取 SSE 关闭状态失败")
                == 0
            {
                return;
            }
        }
    })
    .await
    .expect("同代停服后真实 SSE 连接未关闭");
}

async fn wait_for_outbox_ready(hub: &crate::services::opencode_native::NativeHub, token: u64) {
    tokio::time::timeout(PRODUCTION_TIMEOUT, async {
        loop {
            if hub.outbox_runtime().ready_token.load(Ordering::SeqCst) == token {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("新代 outbox worker 未在限时内就绪");
}

/// 通过控制面等待装配结束，句柄和终态始终由生产代码持有。
async fn join_setup_task(control: &super::HttpServeControl) {
    assert!(control.setup_attached(), "装配任务必须已登记");
    tokio::time::timeout(PRODUCTION_TIMEOUT, async {
        loop {
            let _ = control.setup_result();
            {
                let setup = control.setup.lock().unwrap_or_else(|e| e.into_inner());
                match &*setup {
                    super::SetupState::Finished(result) => return result.clone(),
                    super::SetupState::Running(_) => {}
                    super::SetupState::Empty => panic!("装配任务登记丢失"),
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("装配任务未在限时内结束")
    .expect("装配任务不得 panic");
}

/// 同代停服必须让真实回环 SSE 流结束，而且停服等待的连接归零不是绕过
/// `TrackedListener` 的全局 body 计数。首帧必须来自 fixture 注入的固定快照，
/// 同时 gate 成功后的 scan_bus 唤醒被测试通道截获，不落真实扫描线程。
const LOOPBACK_SSE_SNAPSHOT_VERSION: u64 = 0x5EED_2026;
#[allow(clippy::await_holding_lock)] // test_guard 需覆盖整个真实 gate/SSE/停服窗口
#[tokio::test]
async fn production_same_generation_stop_closes_loopback_sse() {
    // 唤醒是否发生取决于进程级 LAST_API_AT/any_connection，其它 SSE 测试可抑制
    // 上升沿；这里只做结构性隔离：任何 gate Action 都落测试通道，不落真实 worker。
    let (_scan_sink, _scan_wake_rx) = ScanWakeSinkGuard::install();
    let _lock = LOOPBACK_LOCK.lock().await;
    let mut fixture = ProductionFixture::start_with_snapshot(LOOPBACK_SSE_SNAPSHOT_VERSION).await;
    persist_loopback_device(fixture.state.as_ref(), "loopback-sse");
    let mut client =
        open_loopback_sse(fixture.port, "loopback-sse", LOOPBACK_SSE_SNAPSHOT_VERSION).await;
    wait_for_accept(&fixture.control).await;
    assert!(
        fixture.state.sse_registry.has("loopback-sse"),
        "真实 SSE 必须已注册到本代注册表"
    );

    tokio::time::timeout(PRODUCTION_TIMEOUT, fixture.stop())
        .await
        .expect("同代停服超时")
        .expect("同代停服必须确认释放");
    assert!(fixture.control.accept_exited());
    assert_eq!(
        fixture.control.active(),
        0,
        "停服成功时真实 SSE 连接必须归零"
    );
    assert!(fixture.hub.bridge_runtime().is_none());
    tokio::time::timeout(TEST_TIMEOUT, async {
        while fixture.state.sse_registry.has("loopback-sse") {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("同代停服后 SSE 注册必须摘除");
    wait_for_loopback_eof(&mut client).await;
}

/// 旧代装配被扣住、新代已发布并启动 worker 后，放行旧装配只能尝试回收自己
/// 那一代；不得清掉新 worker 的 ready 标记，也不得把它停掉。
///
/// **已知局限**：夹具把预留 token 直接交给 setup 闭包，未覆盖生产
/// `start_server_with_mode` 把 `setup_listener_token.load(...)` 捕获进 setup 的
/// 路径；真实装配取 token 需生产接缝（让 `ServerSetupFn` 接收 bound_token）后才能测。
#[tokio::test]
async fn production_stale_assembly_does_not_stop_new_generation_worker() {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    let _lock = LOOPBACK_LOCK.lock().await;
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    // setup 是 Fn-only 回调；一次性闸门放在 Mutex<Option<..>> 里按引用取用，
    // 避免闭包只能实现 FnOnce。
    let gate = Mutex::new(Some((entered_tx, release_rx)));
    let setup_ran = Arc::new(AtomicBool::new(false));
    let ran = Arc::clone(&setup_ran);
    let fixture_setup = Arc::new(
        move |state: Arc<crate::remote::server::RemoteState>, token: u64| {
            let (entered_tx, release_rx) = gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .expect("旧 setup 只应执行一次");
            ran.store(true, Ordering::SeqCst);
            // 旧装配在自己的 setup 内停住，模拟「新监听已发布、旧装配尚未完成」。
            tokio::task::block_in_place(|| {
                entered_tx.send(()).expect("测试必须等待旧装配进入");
                release_rx.recv().expect("旧装配必须由测试放行");
            });
            assert_ne!(
                state.opencode_native.http_bound_token(),
                token,
                "前置：旧 setup 恢复执行时监听必须已经换代"
            );
            // 生产旧装配用启动时捕获的本代令牌尝试启动 worker；新代已发布时应被拒绝。
            state
                .opencode_native
                .start_outbox_for_listener(Arc::new(Vec::new), token);
        },
    );
    let mut fixture = ProductionFixture::start_with_setup(fixture_setup).await;
    tokio::time::timeout(PRODUCTION_TIMEOUT, entered_rx)
        .await
        .expect("旧装配未在限时内进入 setup")
        .expect("旧装配进入信号丢失");
    assert!(
        setup_ran.load(Ordering::SeqCst),
        "前置：旧 setup 必须已在执行"
    );

    // 新监听代际发布（生产发布入口）并启动自己的 worker。
    let new_token = fixture.hub.reserve_listener_token_for_tests();
    assert_ne!(new_token, 0, "新监听必须能预留令牌");
    assert!(fixture.hub.activate_http_bound(new_token) > 0);
    assert_eq!(fixture.hub.listener_token_for_tests(), new_token);
    fixture
        .hub
        .start_outbox_for_listener(Arc::new(Vec::new), new_token);
    wait_for_outbox_ready(&fixture.hub, new_token).await;

    // 放行旧装配；它必须只复核自己的令牌，不能动新 worker。
    release_tx.send(()).expect("放行旧装配失败");
    join_setup_task(&fixture.control).await;
    assert_eq!(
        fixture
            .hub
            .outbox_runtime()
            .ready_token
            .load(Ordering::SeqCst),
        new_token,
        "旧代装配完成后新 worker ready 标记不得被清除"
    );
    assert!(
        fixture
            .hub
            .wait_outbox_listener_stopped(new_token, std::time::Duration::ZERO)
            .await
            .is_err(),
        "旧代装配收尾不得停止新代 worker"
    );

    // 清理：先停新 worker，再走生产停服回收旧 HTTP/桥。
    fixture.hub.stop_outbox();
    tokio::time::timeout(
        PRODUCTION_TIMEOUT,
        fixture
            .hub
            .wait_outbox_listener_stopped(new_token, PRODUCTION_TIMEOUT),
    )
    .await
    .expect("等待新 worker 退出超时")
    .expect("新 worker 必须退出");
    tokio::time::timeout(PRODUCTION_TIMEOUT, fixture.stop())
        .await
        .expect("previous-generation production drain timed out")
        .expect("旧代生产停服必须确认释放");
    fixture.hub.clear_http_bound(new_token);
    fixture.hub.set_bridge_desired(false);
    fixture.hub.stop_bridge().await;
}

/// 配置失败留下的未发布桥 owner 必须进入真实 HTTP_DRAIN 路径：停服未确认时
/// 同一 DrainWork 保留并拦重绑，重试确认释放同一个 owner 后才允许同端口重绑。
///
/// **隔离审查未放行，禁止默认执行**：该用例依赖真实桥与 `start_server_with`
/// 的生产回归分支；若 Drain 门回归，`start_server_with` 会进入生产启动并初始化
/// 全局 STATE/Codex IPC。共享 ObservationStore 也仍来自 `with_sources`。
#[tokio::test]
async fn production_drain_retains_unpublished_bridge_owner_and_blocks_rebind_until_retry() {
    let _lock = LOOPBACK_LOCK.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let paths = BridgePaths::in_dir(temp.path().join("bridge"));
    let input = DiscoveryInput {
        state_file: temp.path().join("absent-service.json"),
        home: temp.path().to_path_buf(),
    };
    let fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> = Arc::new(|_| None);

    // 先用真实桥写出私有配置并取得确定性管道端点，随后受检关闭。
    let prepared = tokio::time::timeout(
        PRODUCTION_TIMEOUT,
        crate::services::opencode_native::BridgeRuntime::start(
            paths.clone(),
            input.clone(),
            Arc::clone(&fact),
        ),
    )
    .await
    .expect("准备私有桥超时")
    .expect("准备私有桥失败");
    let endpoint = prepared.endpoint_for_tests();
    tokio::time::timeout(PRODUCTION_TIMEOUT, prepared.shutdown())
        .await
        .expect("准备桥停机超时");
    assert!(
        crate::services::opencode_native::bridge::pending_endpoint_for_tests(&endpoint).is_none(),
        "前置：准备桥必须完成受检释放"
    );
    std::fs::write(&paths.config, b"{").expect("写入无效临时配置");

    // 配置失败 + 释放未确认：端点 owner 必须退役保留。
    crate::services::opencode_native::fail_next_release_for_tests(&endpoint);
    let mut fixture = ProductionFixture::start_with_parts(ProductionFixtureParts {
        temp,
        paths,
        input,
        setup: Arc::new(|_, _| {}),
        board_snapshot_version: 0,
        isolated_hub: false,
        start_bridge_supported: true,
        wait_bridge: false,
    })
    .await;
    let retained_owner = tokio::time::timeout(PRODUCTION_TIMEOUT, async {
        loop {
            if let Some(owner) =
                crate::services::opencode_native::bridge::pending_endpoint_for_tests(&endpoint)
            {
                if owner.retired {
                    break owner;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("配置失败必须保留退役的未发布 endpoint owner");
    assert!(fixture.hub.bridge_runtime().is_none());
    assert!(fixture.hub.bridge_status().await.is_none());
    assert_ne!(
        fixture.hub.listener_token_for_tests(),
        0,
        "前置：真实 HTTP 监听必须已发布"
    );

    // 生产停服第一次释放未确认：DrainWork 保留，不得报告完成。
    crate::services::opencode_native::fail_next_release_for_tests(&endpoint);
    let stop_error = tokio::time::timeout(PRODUCTION_TIMEOUT, fixture.stop())
        .await
        .expect("production drain timed out")
        .expect_err("unconfirmed release must not report drain complete");
    assert_eq!(stop_error, "OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED");
    assert_eq!(super::super::HTTP_DRAIN.pending_len(), 1);
    assert!(!super::super::HTTP_DRAIN.rebind_allowed());
    let work = super::super::HTTP_DRAIN
        .pending
        .lock()
        .unwrap()
        .front()
        .unwrap()
        .clone();
    let after_stop =
        crate::services::opencode_native::bridge::pending_endpoint_for_tests(&endpoint)
            .expect("停服失败必须保留同一 owner");
    assert_eq!(after_stop.owner, retained_owner.owner);
    assert!(after_stop.retired);

    // 真实启动入口在待释放期间必须拒绝重绑。
    let mut replacement = None;
    let result = super::super::start_server_with(
        &mut replacement,
        Ok(("127.0.0.1".to_owned(), fixture.port)),
        None,
        false,
    );
    assert!(matches!(result, Err(ref error) if error == "OPENCODE_LISTENER_RELEASE_UNCONFIRMED"));
    assert!(replacement.is_none());
    assert!(std::sync::Arc::ptr_eq(
        &work,
        super::super::HTTP_DRAIN
            .pending
            .lock()
            .unwrap()
            .front()
            .unwrap()
    ));

    // 重试同一 DrainWork：不注入失败，确认释放原 owner 后才允许重绑。
    tokio::time::timeout(PRODUCTION_TIMEOUT, super::super::HTTP_DRAIN.stop())
        .await
        .expect("重试排空超时")
        .expect("重试必须确认释放同一 owner");
    assert!(
        crate::services::opencode_native::bridge::pending_endpoint_for_tests(&endpoint).is_none(),
        "重试必须释放同一个未发布 owner"
    );
    assert!(super::super::HTTP_DRAIN.rebind_allowed());
    let rebound = tokio::net::TcpListener::bind(("127.0.0.1", fixture.port))
        .await
        .expect("释放确认后同端口必须可重绑");
    drop(rebound);
}

#[tokio::test]
async fn production_stop_drains_accepted_connection_without_request() {
    let _lock = LOOPBACK_LOCK.lock().await;
    let mut fixture = ProductionFixture::start().await;
    let client = tokio::net::TcpStream::connect(("127.0.0.1", fixture.port))
        .await
        .unwrap();
    wait_for_accept(&fixture.control).await;
    tokio::time::timeout(PRODUCTION_TIMEOUT, fixture.stop())
        .await
        .unwrap()
        .unwrap();
    assert!(fixture.control.accept_exited());
    assert_eq!(fixture.control.active(), 0, "停服成功时真实连接必须退出");
    assert!(fixture.hub.bridge_runtime().is_none());
    drop(client);
}

#[tokio::test]
async fn production_stop_drains_idle_keepalive_connection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _lock = LOOPBACK_LOCK.lock().await;
    let mut fixture = ProductionFixture::start().await;
    let mut client = tokio::net::TcpStream::connect(("127.0.0.1", fixture.port))
        .await
        .unwrap();
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n")
        .await
        .unwrap();
    wait_for_accept(&fixture.control).await;
    // 读完带 Content-Length 的响应后才是空闲 keepalive；请求目标是产品静态根路由。
    let mut response = Vec::new();
    tokio::time::timeout(PRODUCTION_TIMEOUT, async {
        loop {
            let mut chunk = [0u8; 2048];
            let n = client.read(&mut chunk).await.unwrap();
            assert!(n > 0, "keepalive 响应完成前连接关闭");
            response.extend_from_slice(&chunk[..n]);
            if let Some(end) = response.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = std::str::from_utf8(&response[..end]).unwrap();
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .expect("测试响应必须有明确长度");
                if response.len() >= end + 4 + length {
                    break;
                }
            }
        }
    })
    .await
    .expect("读取完整响应超时");
    assert_eq!(fixture.control.active(), 1, "响应结束后连接仍须存活");
    tokio::time::timeout(PRODUCTION_TIMEOUT, fixture.stop())
        .await
        .unwrap()
        .unwrap();
    assert!(fixture.control.accept_exited());
    assert_eq!(fixture.control.active(), 0, "停服成功时空闲连接必须退出");
    drop(client);
}

#[tokio::test]
async fn aborting_live_serve_revokes_bound_token_and_closes_its_dispatch_generation() {
    let _lock = LOOPBACK_LOCK.lock().await;
    let fixture = ProductionFixture::start_with_snapshot(0).await;
    let token = fixture.globals.token;
    let _client = tokio::net::TcpStream::connect(("127.0.0.1", fixture.port))
        .await
        .expect("connect to loopback listener failed");
    wait_for_accept(&fixture.control).await;
    assert_eq!(fixture.hub.http_bound_token(), token);
    assert!(crate::inject::queue::DispatchExitGuard::enter(token).is_some());

    let handle = fixture.globals.take_handle().expect("全局槽必须属于本夹具");
    handle.abort();
    tokio::time::timeout(PRODUCTION_TIMEOUT, async {
        while fixture.hub.http_bound_token() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("取消 serve 后守卫必须撤销绑定令牌");
    tokio::time::timeout(
        PRODUCTION_TIMEOUT,
        fixture.control.tracker().wait_accept_exited(),
    )
    .await
    .expect("取消 serve 后监听必须退出");
    assert!(crate::inject::queue::DispatchExitGuard::enter(token).is_none());
    super::unregister_serve_control(token);
    let next = fixture.hub.reserve_listener_token_for_tests();
    assert!(next > token);
    assert!(crate::inject::queue::DispatchExitGuard::enter(next).is_some());
}

#[tokio::test]
async fn production_cancelled_drain_keeps_work_and_blocks_rebind() {
    let _lock = LOOPBACK_LOCK.lock().await;
    let hold = Arc::new(super::super::AssemblyStartHold::new());
    super::super::arm_assembly_start_hold_for_tests(Arc::clone(&hold));
    let fixture = ProductionFixture::start().await;
    tokio::time::timeout(PRODUCTION_TIMEOUT, hold.reached.notified())
        .await
        .expect("装配必须到达屏障");
    let state = Arc::clone(&fixture.state);
    let handle = fixture.globals.take_handle();
    let stop = tokio::spawn(async move {
        super::super::stop_server_with_async(state.as_ref(), Some(handle), false, || {}).await
    });
    tokio::time::timeout(PRODUCTION_TIMEOUT, async {
        while super::super::HTTP_DRAIN.pending_len() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("生产停服必须登记排空工作");
    let work = super::super::HTTP_DRAIN
        .pending
        .lock()
        .unwrap()
        .front()
        .unwrap()
        .clone();
    stop.abort();
    assert!(stop.await.unwrap_err().is_cancelled());
    assert!(Arc::ptr_eq(
        &work,
        super::super::HTTP_DRAIN
            .pending
            .lock()
            .unwrap()
            .front()
            .unwrap()
    ));
    assert!(!super::super::HTTP_DRAIN.rebind_allowed());
    let mut replacement = None;
    let result = super::super::start_server_with(
        &mut replacement,
        Ok(("127.0.0.1".to_owned(), fixture.port)),
        None,
        false,
    );
    assert!(matches!(result, Err(ref error) if error == "OPENCODE_LISTENER_RELEASE_UNCONFIRMED"));
    assert!(replacement.is_none());
    hold.release.notify_one();
    tokio::time::timeout(PRODUCTION_TIMEOUT, super::super::HTTP_DRAIN.stop())
        .await
        .unwrap()
        .unwrap();
    assert!(super::super::HTTP_DRAIN.rebind_allowed());
    assert!(fixture.control.accept_exited());
    assert_eq!(fixture.control.active(), 0);
    assert!(fixture.hub.bridge_runtime().is_none());
}

#[tokio::test]
async fn production_checked_bridge_failure_keeps_same_drain_work_until_retry() {
    let _lock = LOOPBACK_LOCK.lock().await;
    let mut fixture = ProductionFixture::start().await;
    let original_bridge = fixture.hub.bridge_runtime().unwrap();
    crate::services::opencode_native::fail_next_release_for_tests(&fixture.endpoint);
    let error = tokio::time::timeout(PRODUCTION_TIMEOUT, fixture.stop())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error, "OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED");
    assert!(fixture.control.accept_exited());
    assert_eq!(fixture.control.active(), 0);
    let work = super::super::HTTP_DRAIN
        .pending
        .lock()
        .unwrap()
        .front()
        .unwrap()
        .clone();
    assert_eq!(
        super::super::HTTP_DRAIN
            .front_last_error_for_tests()
            .await
            .as_deref(),
        Some(error.as_str())
    );
    assert!(Arc::ptr_eq(
        &original_bridge,
        &fixture.hub.bridge_runtime().expect("未确认释放须保留原桥")
    ));
    let mut replacement = None;
    let result = super::super::start_server_with(
        &mut replacement,
        Ok(("127.0.0.1".to_owned(), fixture.port)),
        None,
        false,
    );
    assert!(matches!(result, Err(ref error) if error == "OPENCODE_LISTENER_RELEASE_UNCONFIRMED"));
    assert!(replacement.is_none());
    assert!(Arc::ptr_eq(
        &work,
        super::super::HTTP_DRAIN
            .pending
            .lock()
            .unwrap()
            .front()
            .unwrap()
    ));
    tokio::time::timeout(PRODUCTION_TIMEOUT, super::super::HTTP_DRAIN.stop())
        .await
        .unwrap()
        .unwrap();
    assert!(super::super::HTTP_DRAIN.rebind_allowed());
    assert!(fixture.hub.bridge_runtime().is_none());
}

#[tokio::test]
async fn control_none_is_never_served_not_global_body() {
    let _lock = tokio::time::timeout(TEST_TIMEOUT, LOOPBACK_LOCK.lock())
        .await
        .expect("等待测试锁超时");
    let tracker = super::connection_tracker();
    let _guard = tracker.enter();
    assert!(tracker.active() >= 1);

    let drain = HttpDrain::new();
    let releases = Arc::new(AtomicUsize::new(0));
    let release_calls = Arc::clone(&releases);
    drain.begin_tracked(
        DrainOwner {
            listener_token: u64::MAX - 100,
            bridge_epoch: 0,
            kind: DrainKind::Served,
        },
        Box::pin(async {}),
        Box::new(move || {
            release_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }),
        None,
    );
    tokio::time::timeout(TEST_TIMEOUT, drain.stop())
        .await
        .expect("未启动服务的排空不得等待无关全局连接")
        .expect("排空必须成功");
    assert_eq!(releases.load(Ordering::SeqCst), 1);
    assert_eq!(drain.pending_len(), 0);
    assert!(drain.rebind_allowed());
    assert!(tracker.active() >= 1, "全局连接守卫必须仍然存活");
}

#[tokio::test]
async fn serve_on_rejects_unregistered_control_before_accept() {
    let token = u64::MAX - 101;
    assert!(super::serve_control(token).is_none());
    let listener = tokio::time::timeout(TEST_TIMEOUT, tokio::net::TcpListener::bind("127.0.0.1:0"))
        .await
        .expect("绑定监听器超时")
        .expect("绑定监听器失败");
    let control = super::HttpServeControl::new(token, super::ListenerTracker::new());
    let drain = HttpDrain::new();
    let releases = Arc::new(AtomicUsize::new(0));
    let release_calls = Arc::clone(&releases);
    drain.begin_tracked(
        DrainOwner {
            listener_token: token,
            bridge_epoch: 0,
            kind: DrainKind::Served,
        },
        Box::pin(async {}),
        Box::new(move || {
            release_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }),
        None,
    );

    let result = tokio::time::timeout(
        TEST_TIMEOUT,
        crate::remote::server::serve_on(listener, axum::Router::new(), Arc::clone(&control)),
    )
    .await
    .expect("unregistered control must be rejected before accept");
    assert_eq!(result, Err("HTTP_SERVE_CONTROL_MISSING".to_string()));
    assert_eq!(control.accepted(), 0);
    assert_eq!(control.active(), 0);
    assert_eq!(releases.load(Ordering::SeqCst), 0);
    assert_eq!(drain.pending_len(), 1);
    assert!(super::serve_control(token).is_none());
}

// 只使用内存控制面，避免真实监听、桥和扫描。
fn isolated_setup_drain() -> (
    HttpDrain,
    Arc<super::HttpServeControl>,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let tracker = super::ListenerTracker::new();
    tracker.mark_accept_exited();
    let control = super::HttpServeControl::new(42, tracker);
    let drain = HttpDrain::new();
    let http_exits = Arc::new(AtomicUsize::new(0));
    let bridge_calls = Arc::new(AtomicUsize::new(0));
    let exits = Arc::clone(&http_exits);
    let calls = Arc::clone(&bridge_calls);
    drain.begin_tracked(
        DrainOwner {
            listener_token: 42,
            bridge_epoch: 0,
            kind: DrainKind::Served,
        },
        Box::pin(async move {
            exits.fetch_add(1, Ordering::SeqCst);
        }),
        Box::new(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }),
        Some(Arc::clone(&control)),
    );
    (drain, control, http_exits, bridge_calls)
}

fn running_setup_id(control: &super::HttpServeControl) -> tokio::task::Id {
    let setup = control.setup.lock().unwrap();
    match &*setup {
        super::SetupState::Running(task) => task.id(),
        _ => panic!("装配句柄必须仍在控制面内运行"),
    }
}

#[tokio::test]
async fn setup_timeout_retains_work_and_handle_until_retry_completes() {
    let (drain, control, _http_exits, _bridge_calls) = isolated_setup_drain();
    let (release, wait) = oneshot::channel::<()>();
    assert!(control.spawn_setup(async move { wait.await.unwrap() }));
    let task_id = running_setup_id(&control);
    let work = drain.pending.lock().unwrap().front().unwrap().clone();

    assert_eq!(
        tokio::time::timeout(PRODUCTION_TIMEOUT, drain.stop())
            .await
            .expect("首次排空未在独立上限内返回")
            .unwrap_err(),
        "HTTP_ASSEMBLY_DRAIN_TIMEOUT"
    );
    assert!(Arc::ptr_eq(
        &work,
        drain.pending.lock().unwrap().front().unwrap()
    ));
    assert_eq!(running_setup_id(&control), task_id);
    assert!(!drain.rebind_allowed());

    release.send(()).unwrap();
    tokio::time::timeout(TEST_TIMEOUT, drain.stop())
        .await
        .unwrap()
        .unwrap();
    assert!(drain.rebind_allowed());
}

#[tokio::test]
async fn cancelled_setup_wait_retains_work_and_handle_until_retry_completes() {
    let (drain, control, http_exits, bridge_calls) = isolated_setup_drain();
    let (release, wait) = oneshot::channel::<()>();
    assert!(control.spawn_setup(async move { wait.await.unwrap() }));
    let task_id = running_setup_id(&control);
    let work = drain.pending.lock().unwrap().front().unwrap().clone();

    let mut stop = drain.stop();
    assert!(poll_once(stop.as_mut()).is_pending());
    assert_eq!(http_exits.load(Ordering::SeqCst), 1, "HTTP 阶段必须已结束");
    assert_eq!(
        bridge_calls.load(Ordering::SeqCst),
        0,
        "装配结束前不得释放桥"
    );
    assert_eq!(
        running_setup_id(&control),
        task_id,
        "同一装配句柄必须仍已登记"
    );
    assert!(work.state.try_lock().is_err(), "停服必须仍持有同一排空工作");
    drop(stop);
    assert!(Arc::ptr_eq(
        &work,
        drain.pending.lock().unwrap().front().unwrap()
    ));
    assert_eq!(running_setup_id(&control), task_id);
    assert!(!drain.rebind_allowed());

    release.send(()).unwrap();
    tokio::time::timeout(TEST_TIMEOUT, drain.stop())
        .await
        .unwrap()
        .unwrap();
    assert!(drain.rebind_allowed());
}

#[tokio::test]
async fn setup_panic_remains_the_same_error_on_retry() {
    let (drain, control, _http_exits, _bridge_calls) = isolated_setup_drain();
    assert!(control.spawn_setup(async { panic!("fixture setup panic") }));
    let work = drain.pending.lock().unwrap().front().unwrap().clone();

    let first = tokio::time::timeout(TEST_TIMEOUT, drain.stop())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(first, "HTTP_ASSEMBLY_PANICKED");
    assert!(Arc::ptr_eq(
        &work,
        drain.pending.lock().unwrap().front().unwrap()
    ));
    let second = tokio::time::timeout(TEST_TIMEOUT, drain.stop())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(second, first);
    assert!(Arc::ptr_eq(
        &work,
        drain.pending.lock().unwrap().front().unwrap()
    ));
    assert!(!drain.rebind_allowed());
}

// 低层注册表契约；这些测试不替代经过鉴权和真实路由的竞态测试。
#[test]
fn closed_generation_rejects_a_late_registration() {
    let registry = Arc::new(crate::remote::server::SseRegistry::default());
    assert_eq!(registry.close_generation(7), 0);
    let (_guard, mut closed) =
        crate::remote::server::SseConnGuard::register_for(&registry, "late", 7);
    assert!(closed
        .try_recv()
        .is_err_and(|error| matches!(error, tokio::sync::oneshot::error::TryRecvError::Closed)));
    assert!(!registry.has("late"));
}

#[test]
fn disconnect_all_allows_new_connections_on_the_running_generation() {
    let registry = Arc::new(crate::remote::server::SseRegistry::default());
    let (_old_guard, mut old_closed) =
        crate::remote::server::SseConnGuard::register_for(&registry, "old-device", 7);
    assert_eq!(registry.disconnect_all(), 1);
    assert!(old_closed.try_recv().is_ok());

    let (_new_guard, mut new_closed) =
        crate::remote::server::SseConnGuard::register_for(&registry, "new-device", 7);
    assert!(registry.has("new-device"));
    assert!(matches!(
        new_closed.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
}

#[test]
fn rejected_registration_guard_does_not_remove_first_live_connection() {
    let registry = Arc::new(crate::remote::server::SseRegistry::default());
    let (_live_guard, mut live_closed) =
        crate::remote::server::SseConnGuard::register_for(&registry, "device", 8);
    assert_eq!(registry.close_generation(7), 0);
    let (rejected_guard, mut rejected_closed) =
        crate::remote::server::SseConnGuard::register_for(&registry, "device", 7);
    assert!(matches!(
        rejected_closed.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    ));
    drop(rejected_guard);
    assert!(registry.has("device"));
    assert!(matches!(
        live_closed.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
}

// 失败绑定只在受检释放确认后放行重绑，空队列不得重复释放。
#[tokio::test]
async fn failed_bind_releases_once_before_allowing_rebind() {
    let drain = HttpDrain::new();
    let drain_owner = failed_owner(1, 1);
    let calls = Arc::new(AtomicUsize::new(0));
    let release_calls = Arc::clone(&calls);
    assert!(drain.begin_failed_bind(
        drain_owner,
        Box::new(move || {
            release_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        })
    ));
    assert!(!drain.rebind_allowed());
    assert_eq!(drain.pending_len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        drain.stop_failed_bind_only(drain_owner).await,
        FailedBindStep::Drained
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(drain.pending_len(), 0);
    assert!(drain.rebind_allowed());
    assert_eq!(
        drain.stop_failed_bind_only(drain_owner).await,
        FailedBindStep::Drained
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

// 释放失败保留同一工作项，重试使用同一 owner 和 epoch。
#[tokio::test]
async fn failed_bind_release_error_retries_same_work_and_owner() {
    let drain = HttpDrain::new();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let releases = Arc::clone(&observed);
    let (owner, epoch) = (17_u64, 29_u64);
    let drain_owner = failed_owner(owner, epoch);
    assert!(drain.begin_failed_bind(
        drain_owner,
        Box::new(move || {
            let mut calls = releases.lock().unwrap();
            calls.push((owner, epoch));
            let first = calls.len() == 1;
            Box::pin(async move {
                if first {
                    Err("release failed".to_string())
                } else {
                    Ok(())
                }
            })
        })
    ));
    let work = drain.pending.lock().unwrap().front().unwrap().clone();
    assert_eq!(
        drain.stop_failed_bind_only(drain_owner).await,
        FailedBindStep::ReleaseUnconfirmed("release failed".to_string())
    );
    assert_eq!(*observed.lock().unwrap(), vec![(owner, epoch)]);
    assert!(Arc::ptr_eq(
        &work,
        drain.pending.lock().unwrap().front().unwrap()
    ));
    assert_eq!(drain.pending_len(), 1);
    assert!(!drain.rebind_allowed());
    assert_eq!(
        drain.front_last_error_for_tests().await.as_deref(),
        Some("release failed")
    );
    assert_eq!(
        drain.stop_failed_bind_only(drain_owner).await,
        FailedBindStep::Drained
    );
    assert_eq!(
        *observed.lock().unwrap(),
        vec![(owner, epoch), (owner, epoch)]
    );
    assert_eq!(drain.pending_len(), 0);
    assert!(drain.rebind_allowed());
}

// 释放 panic 后工作项仍阻止重绑，重试保持 owner 和 epoch。
#[tokio::test]
async fn failed_bind_release_panic_retains_same_work_for_retry() {
    let drain = HttpDrain::new();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let releases = Arc::clone(&observed);
    let (owner, epoch) = (31_u64, 47_u64);
    let drain_owner = failed_owner(owner, epoch);
    assert!(drain.begin_failed_bind(
        drain_owner,
        Box::new(move || {
            let first = {
                let mut calls = releases.lock().unwrap();
                calls.push((owner, epoch));
                calls.len() == 1
            };
            Box::pin(async move {
                if first {
                    panic!("injected release panic");
                }
                Ok(())
            })
        })
    ));
    let work = drain.pending.lock().unwrap().front().unwrap().clone();
    let mut stop = drain.stop_failed_bind_only(drain_owner);
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| poll_once(stop.as_mut())));
    assert!(panic.is_err());
    drop(stop);
    assert_eq!(*observed.lock().unwrap(), vec![(owner, epoch)]);
    assert!(Arc::ptr_eq(
        &work,
        drain.pending.lock().unwrap().front().unwrap()
    ));
    assert_eq!(drain.pending_len(), 1);
    assert!(!drain.rebind_allowed());
    assert_eq!(
        drain.stop_failed_bind_only(drain_owner).await,
        FailedBindStep::Drained
    );
    assert_eq!(
        *observed.lock().unwrap(),
        vec![(owner, epoch), (owner, epoch)]
    );
    assert_eq!(drain.pending_len(), 0);
    assert!(drain.rebind_allowed());
}

// 普通监听排空项不能被失败绑定专用路径推进或释放。
#[tokio::test]
async fn failed_bind_only_does_not_advance_served_work() {
    let (drain, _control, http_exits, bridge_calls) = isolated_setup_drain();
    let drain_owner = failed_owner(42, 0);
    let work = drain.pending.lock().unwrap().front().unwrap().clone();
    assert_eq!(
        drain.stop_failed_bind_only(drain_owner).await,
        FailedBindStep::DeferredToStopOwner
    );
    assert_eq!(http_exits.load(Ordering::SeqCst), 0);
    assert_eq!(bridge_calls.load(Ordering::SeqCst), 0);
    assert!(Arc::ptr_eq(
        &work,
        drain.pending.lock().unwrap().front().unwrap()
    ));
    assert_eq!(drain.pending_len(), 1);
    assert!(!drain.rebind_allowed());
}

#[tokio::test]
async fn failed_bind_item_is_owner_scoped() {
    let drain = HttpDrain::new();
    let order = Arc::new(Mutex::new(Vec::new()));
    let a = failed_owner(101, 1);
    let b = failed_owner(102, 2);
    for owner in [a, b] {
        let order = Arc::clone(&order);
        assert!(drain.begin_failed_bind(
            owner,
            Box::new(move || {
                order.lock().unwrap().push(owner.listener_token);
                Box::pin(async { Ok(()) })
            })
        ));
    }
    assert_eq!(
        drain.stop_failed_bind_only(b).await,
        FailedBindStep::DeferredToOtherOwner
    );
    assert!(order.lock().unwrap().is_empty());
    assert_eq!(drain.pending_len(), 2);
    assert!(!drain.rebind_allowed());
    drain.stop().await.unwrap();
    assert_eq!(*order.lock().unwrap(), vec![101, 102]);
    assert_eq!(drain.pending_len(), 0);
    assert!(drain.rebind_allowed());
}

#[tokio::test]
async fn failed_bind_success_and_dequeue_are_atomic() {
    let drain = HttpDrain::new();
    let owner = failed_owner(103, 3);
    let calls = Arc::new(AtomicUsize::new(0));
    let release_calls = Arc::clone(&calls);
    assert!(drain.begin_failed_bind(
        owner,
        Box::new(move || {
            release_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        })
    ));
    let hold = super::ReleaseCompletedHold::new();
    drain.arm_release_completed_hold_for_tests(Arc::clone(&hold));
    let mut first = drain.stop();
    assert!(poll_once(first.as_mut()).is_pending());
    hold.wait_for_reached().await;
    let mut second = drain.stop();
    assert!(poll_once(second.as_mut()).is_pending());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(drain.pending_len(), 1);
    assert!(!drain.rebind_allowed());
    hold.release();
    tokio::time::timeout(TEST_TIMEOUT, first)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(TEST_TIMEOUT, second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(drain.pending_len(), 0);
    assert!(drain.rebind_allowed());

    let failed = failed_owner(104, 4);
    assert!(drain.begin_failed_bind(
        failed,
        Box::new(|| { Box::pin(async { Err("release failed".to_string()) }) })
    ));
    let work = drain.front().unwrap();
    assert_eq!(drain.stop().await.unwrap_err(), "release failed");
    assert!(Arc::ptr_eq(&work, &drain.front().unwrap()));
    assert_eq!(
        drain.front_last_error_for_tests().await.as_deref(),
        Some("release failed")
    );
    assert_eq!(drain.pending_len(), 1);
    assert!(!drain.rebind_allowed());
}

#[tokio::test]
async fn none_resources_are_distinguished() {
    let (drain, control, http_exits, served_calls) = isolated_setup_drain();
    let owner = failed_owner(42, 0);
    let calls = Arc::new(AtomicUsize::new(0));
    let release_calls = Arc::clone(&calls);
    assert!(drain.begin_failed_bind(
        owner,
        Box::new(move || {
            release_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        })
    ));
    let work = drain.front().unwrap();
    assert!(
        matches!(&work.resources, super::DrainResources::Controlled(current) if Arc::ptr_eq(current, &control))
    );
    assert_eq!(
        tokio::time::timeout(TEST_TIMEOUT, drain.stop_failed_bind_only(owner))
            .await
            .unwrap(),
        FailedBindStep::DeferredToStopOwner
    );
    assert!(Arc::ptr_eq(&work, &drain.front().unwrap()));
    assert_eq!(drain.pending_len(), 2);
    assert!(!drain.rebind_allowed());
    assert_eq!(drain.front_last_error_for_tests().await, None);
    assert_eq!(http_exits.load(Ordering::SeqCst), 0);
    assert_eq!(served_calls.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(!control.shutdown_requested());
    drain.stop().await.unwrap();
    assert_eq!(http_exits.load(Ordering::SeqCst), 1);
    assert_eq!(served_calls.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(drain.pending_len(), 0);
    assert!(drain.rebind_allowed());
}

#[tokio::test]
async fn cancellation_retry_waits_for_http_exit_before_bridge_release() {
    let mut fixture = Fixture::new(42);
    {
        let mut stop = fixture.drain.stop();
        assert!(poll_once(stop.as_mut()).is_pending());
    }
    assert!(!fixture.drain.rebind_allowed());
    {
        let mut retry = fixture.drain.stop();
        assert!(poll_once(retry.as_mut()).is_pending());
    }
    assert_eq!(fixture.bridge_calls(), 0);
    fixture.exit_http();
    let mut retry = fixture.drain.stop();
    assert!(poll_once(retry.as_mut()).is_pending());
    assert_eq!(fixture.bridge_calls(), 1);
    assert!(!fixture.drain.rebind_allowed());
    fixture
        .bridge_results
        .pop_front()
        .unwrap()
        .send(Ok(()))
        .unwrap();
    assert!(matches!(poll_once(retry.as_mut()), Poll::Ready(Ok(()))));
    drop(retry);
    assert!(fixture.drain.rebind_allowed());
}

#[tokio::test]
async fn bridge_wait_cancellation_drops_resource_and_retries_before_rebind() {
    let mut fixture = Fixture::new(42);
    fixture.exit_http();
    {
        let mut stop = fixture.drain.stop();
        assert!(poll_once(stop.as_mut()).is_pending());
        assert_eq!(fixture.bridge_calls(), 1);
        assert_eq!(fixture.bridge_drops.load(Ordering::SeqCst), 0);
    }
    assert_eq!(fixture.bridge_drops.load(Ordering::SeqCst), 1);
    assert!(fixture.bridge_results.pop_front().unwrap().is_closed());
    assert!(!fixture.drain.rebind_allowed());
    let mut retry = fixture.drain.stop();
    assert!(poll_once(retry.as_mut()).is_pending());
    assert_eq!(fixture.bridge_calls(), 2);
    assert!(!fixture.drain.rebind_allowed());
    fixture
        .bridge_results
        .pop_front()
        .unwrap()
        .send(Ok(()))
        .unwrap();
    assert!(matches!(poll_once(retry.as_mut()), Poll::Ready(Ok(()))));
    drop(retry);
    assert!(fixture.drain.rebind_allowed());
}

#[tokio::test]
async fn zero_listener_token_does_not_allow_rebind() {
    let fixture = Fixture::new(0);
    {
        let mut stop = fixture.drain.stop();
        assert!(poll_once(stop.as_mut()).is_pending());
    }
    assert!(!fixture.drain.rebind_allowed());
}

#[tokio::test]
async fn bridge_release_failure_can_be_retried() {
    let mut fixture = Fixture::new(42);
    {
        let mut stop = fixture.drain.stop();
        assert!(poll_once(stop.as_mut()).is_pending());
    }
    fixture.exit_http();
    let original_work = fixture
        .drain
        .pending
        .lock()
        .unwrap()
        .front()
        .unwrap()
        .clone();
    let mut stop = fixture.drain.stop();
    assert!(poll_once(stop.as_mut()).is_pending());
    fixture
        .bridge_results
        .pop_front()
        .unwrap()
        .send(Err("bridge release failed".into()))
        .unwrap();
    assert!(matches!(poll_once(stop.as_mut()), Poll::Ready(Err(_))));
    drop(stop);
    assert!(!fixture.drain.rebind_allowed());
    assert!(
        Arc::ptr_eq(
            &original_work,
            fixture.drain.pending.lock().unwrap().front().unwrap()
        ),
        "释放失败必须保留同一个待处理工作项"
    );
    let mut retry = fixture.drain.stop();
    assert!(poll_once(retry.as_mut()).is_pending());
    assert!(!fixture.drain.rebind_allowed(), "重试期间仍不得重绑");
    assert_eq!(fixture.bridge_calls(), 2);
    fixture
        .bridge_results
        .pop_front()
        .unwrap()
        .send(Ok(()))
        .unwrap();
    assert!(matches!(poll_once(retry.as_mut()), Poll::Ready(Ok(()))));
    drop(retry);
    assert!(fixture.drain.rebind_allowed());
}

#[tokio::test]
async fn agy_p4_t29_r1_shutdown_first_poll_already_owns_drain() {
    let _lock = LOOPBACK_LOCK.lock().await;
    for hot in [false, true] {
        let hold = Arc::new(super::super::AssemblyStartHold::new());
        super::super::arm_assembly_start_hold_for_tests(Arc::clone(&hold));
        let fixture = ProductionFixture::start().await;
        tokio::time::timeout(PRODUCTION_TIMEOUT, hold.reached.notified())
            .await
            .unwrap();
        let handle = fixture.globals.take_handle();
        let channels = std::cell::Cell::new(false);
        {
            let mut stop = Box::pin(super::super::stop_server_with_async(
                fixture.state.as_ref(),
                Some(handle),
                false,
                || {
                    if !hot {
                        channels.set(true);
                    }
                },
            ));
            assert!(poll_once(stop.as_mut()).is_pending());
            assert_eq!(super::super::HTTP_DRAIN.pending_len(), 1);
        }
        assert_eq!(channels.get(), !hot);
        assert!(!super::super::HTTP_DRAIN.rebind_allowed());
        hold.release.notify_one();
        tokio::time::timeout(PRODUCTION_TIMEOUT, super::super::HTTP_DRAIN.stop())
            .await
            .unwrap()
            .unwrap();
        assert!(super::super::HTTP_DRAIN.rebind_allowed());
        assert!(fixture.control.accept_exited());
        assert!(fixture.hub.bridge_runtime().is_none());
    }
}
