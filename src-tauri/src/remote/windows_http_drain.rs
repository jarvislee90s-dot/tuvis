//! Windows HTTP 与桥的可取消安全排空状态。
//!
//! 每个监听代都在 [`TrackedListener`] 上记录**真实 accepted TCP 连接**的生命周期：
//! accept 驱动退出（`accept_exited`）与在途连接归零（`active == 0`）是两个独立事实。
//! 停服只认这两个事实与装配任务退出，不以全局 body 计数冒充排空完成。

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;

#[cfg(test)]
#[path = "windows_http_drain_tests.rs"]
mod tests;

type HttpFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
type BridgeFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'static>>;
type BridgeRelease = Box<dyn FnMut() -> BridgeFuture + Send>;

/// 停服等待在途 HTTP 响应的上限；超时必须报告未排空，不能假装停服完成。
const CONNECTION_DRAIN_WAIT: Duration = Duration::from_secs(5);

/// 等本代 serve 任务优雅退出的上限；超时后才 abort 兜底。
pub(super) const SERVER_EXIT_WAIT: Duration = Duration::from_secs(10);

/// 进程内在途响应计数。守卫随响应体存活，body 结束或被丢弃时递减。
///
/// 这是既有 SSE/流式响应排空的**全局**兜底计数，不是某个监听代的归属证据；
/// 生产停服以 [`ListenerTracker`] 的 per-listener 事实为准。
#[derive(Default)]
pub(super) struct ConnectionTracker {
    active: AtomicUsize,
    idle: tokio::sync::Notify,
}

pub(super) struct ConnectionGuard {
    tracker: Arc<ConnectionTracker>,
}

impl ConnectionTracker {
    fn enter(self: &Arc<Self>) -> ConnectionGuard {
        self.active.fetch_add(1, Ordering::SeqCst);
        ConnectionGuard {
            tracker: Arc::clone(self),
        }
    }

    pub(super) fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    /// 等到在途响应全部结束。`notify_one` 保留许可，检查与等待之间不会丢唤醒。
    pub(super) async fn wait_idle(&self) {
        loop {
            if self.active.load(Ordering::SeqCst) == 0 {
                return;
            }
            self.idle.notified().await;
        }
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if self.tracker.active.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.tracker.idle.notify_one();
        }
    }
}

static CONNECTIONS: once_cell::sync::Lazy<Arc<ConnectionTracker>> =
    once_cell::sync::Lazy::new(|| Arc::new(ConnectionTracker::default()));

/// 仅测试：取全局在途响应计数器的共享句柄（生产不直接暴露该槽位）。
#[cfg(test)]
pub(super) fn connection_tracker() -> Arc<ConnectionTracker> {
    Arc::clone(&CONNECTIONS)
}

/// 给响应体挂排空守卫：SSE 等流式响应只有 body 结束或断开后才算排空。
struct TrackedBody {
    inner: Body,
    _guard: ConnectionGuard,
}

impl http_body::Body for TrackedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.get_mut().inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

async fn track_connections(req: Request, next: Next) -> Response {
    let guard = CONNECTIONS.enter();
    let mut response = next.run(req).await;
    let body = std::mem::replace(response.body_mut(), Body::empty());
    *response.body_mut() = Body::new(TrackedBody {
        inner: body,
        _guard: guard,
    });
    response
}

/// 包在最终 Router 外层，覆盖 API、控制台与静态响应。
pub(super) fn track_connections_layer(router: axum::Router) -> axum::Router {
    router.layer(axum::middleware::from_fn(track_connections))
}

/// 等待停服前已进入的响应排空；超时返回错误，调用方不得报告停服完成。
pub(super) async fn drain_connections() -> Result<(), String> {
    // 无在途请求时不需要计时器，纯状态机测试可在无运行时上下文安全调用。
    if CONNECTIONS.active() == 0 {
        return Ok(());
    }
    match tokio::time::timeout(CONNECTION_DRAIN_WAIT, CONNECTIONS.wait_idle()).await {
        Ok(()) => Ok(()),
        Err(_) => Err("HTTP_CONNECTIONS_DRAIN_TIMEOUT".into()),
    }
}

/// 单个监听代的真实 accept / 连接生命周期事实。
///
/// * `accepted`：本代 listener 内核 accept 成功的 TCP 连接总数；
/// * `active`：本代仍存活的已接受连接数（`TrackedTcpStream` Drop 递减）；
/// * `accept_exited`：accept 驱动已退出（listener 已丢弃，不再接纳新连接）。
///
/// SSE 是已接受连接上的长响应：连接不结束，`active` 就不会归零，停服因此不能
/// 只靠“父任务结束”判断排空。
pub(super) struct ListenerTracker {
    accepted: AtomicUsize,
    active: AtomicUsize,
    accept_exited: AtomicBool,
    shutdown: AtomicBool,
    shutdown_notify: tokio::sync::Notify,
    idle: tokio::sync::Notify,
    accept_exited_notify: tokio::sync::Notify,
}

impl ListenerTracker {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            accepted: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            accept_exited: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            shutdown_notify: tokio::sync::Notify::new(),
            idle: tokio::sync::Notify::new(),
            accept_exited_notify: tokio::sync::Notify::new(),
        })
    }

    /// 测试接缝：生产停服只等 `wait_accept_exited` / `wait_idle`，不直接读计数。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) fn accept_exited(&self) -> bool {
        self.accept_exited.load(Ordering::SeqCst)
    }

    pub(super) fn shutdown_requested(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    fn on_accepted(self: &Arc<Self>) {
        self.accepted.fetch_add(1, Ordering::SeqCst);
        self.active.fetch_add(1, Ordering::SeqCst);
    }

    fn on_connection_closed(&self) {
        if self.active.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.idle.notify_one();
        }
    }

    fn mark_accept_exited(&self) {
        if !self.accept_exited.swap(true, Ordering::SeqCst) {
            // 同时唤醒已注册等待者并为「先置位后注册」保留许可，避免丢唤醒。
            self.accept_exited_notify.notify_waiters();
            self.accept_exited_notify.notify_one();
        }
    }

    pub(super) fn request_shutdown(&self) {
        if !self.shutdown.swap(true, Ordering::SeqCst) {
            self.shutdown_notify.notify_waiters();
            self.shutdown_notify.notify_one();
        }
    }

    pub(super) async fn wait_shutdown(&self) {
        loop {
            if self.shutdown.load(Ordering::SeqCst) {
                return;
            }
            self.shutdown_notify.notified().await;
        }
    }

    pub(super) async fn wait_accept_exited(&self) {
        loop {
            if self.accept_exited.load(Ordering::SeqCst) {
                return;
            }
            self.accept_exited_notify.notified().await;
        }
    }

    pub(super) async fn wait_idle(&self) {
        loop {
            if self.active.load(Ordering::SeqCst) == 0 {
                return;
            }
            self.idle.notified().await;
        }
    }

    /// 测试接缝：等到至少 `count` 条真实 TCP 已 accept。生产不使用。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) async fn wait_accepted(&self, count: usize) {
        loop {
            if self.accepted() >= count {
                return;
            }
            tokio::task::yield_now().await;
        }
    }
}

/// 持有已 bind 的 listener 起就生效的 accept 退出守卫。
///
/// `TrackedListener` 要等 `serve_on` 才构造；此前若在起桥/装配 await 中被停服或
/// abort，裸 listener 随之析构但 tracker 不会收到 `accept_exited`，等待方只能等超时。
/// 本守卫与真实 listener 同生命周期，早退路径补上退出事实；正常停服时
/// `TrackedListener::drop` 先标记，本守卫再标记为幂等 no-op。
pub(super) struct AcceptExitGuard {
    tracker: Arc<ListenerTracker>,
}

impl AcceptExitGuard {
    pub(super) fn new(tracker: Arc<ListenerTracker>) -> Self {
        Self { tracker }
    }
}

impl Drop for AcceptExitGuard {
    fn drop(&mut self) {
        self.tracker.mark_accept_exited();
    }
}

/// 包装 `axum::serve::Listener`：accept 成功后登记，连接 Drop 时递减。
///
/// 停机信号到达后不再把任何新连接交给 axum；调用方的 `select!` 会看到 graceful
/// 信号并丢弃本 future。`Drop` 只标记 accept 驱动已退出，不关闭仍有响应的连接。
pub(super) struct TrackedListener {
    inner: tokio::net::TcpListener,
    tracker: Arc<ListenerTracker>,
}

impl TrackedListener {
    /// 控制面先建 tracker 再包 listener：两者必须是同一个实例，停止方核对的事实
    /// 才与本代真实 accept/连接一致。
    pub(super) fn wrap(listener: tokio::net::TcpListener, tracker: Arc<ListenerTracker>) -> Self {
        Self {
            inner: listener,
            tracker,
        }
    }
}

impl Drop for TrackedListener {
    fn drop(&mut self) {
        self.tracker.mark_accept_exited();
    }
}

impl axum::serve::Listener for TrackedListener {
    type Io = TrackedTcpStream;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            if self.tracker.shutdown_requested() {
                // 永不再交给 axum 新连接；graceful 循环会在下一轮丢弃本 future。
                std::future::pending::<()>().await;
            }
            match tokio::net::TcpListener::accept(&self.inner).await {
                Ok((stream, addr)) => {
                    self.tracker.on_accepted();
                    return (
                        TrackedTcpStream {
                            inner: stream,
                            tracker: Arc::clone(&self.tracker),
                        },
                        addr,
                    );
                }
                Err(error) => {
                    // 与 axum 自带 Listener 同口径：瞬时 accept 错误不终止服务。
                    log::warn!("远程服务器 accept 失败: {error}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// 已接受的真实 TCP 流；Drop 是该连接退出（含 SSE 断开）的唯一计数点。
pub(super) struct TrackedTcpStream {
    inner: tokio::net::TcpStream,
    tracker: Arc<ListenerTracker>,
}

impl Drop for TrackedTcpStream {
    fn drop(&mut self) {
        self.tracker.on_connection_closed();
    }
}

impl tokio::io::AsyncRead for TrackedTcpStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for TrackedTcpStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// 一个监听代的停服控制面：graceful 信号、真实连接事实和同代装配任务。
///
/// 注册表按监听 token 索引；停止方拿到的就是本代实例，旧任务无法通过全局
/// 槽位影响新代。
enum SetupState {
    Empty,
    Running(tokio::task::JoinHandle<()>),
    Finished(Result<(), String>),
}

pub(crate) struct HttpServeControl {
    /// 本控制面所属监听 token；SSE 请求扩展与停止路径都用它做代际身份。
    listener_token: u64,
    tracker: Arc<ListenerTracker>,
    /// 本代启动装配任务（watcher/queue/outbox）；停服期间等待它退出。
    setup: Mutex<SetupState>,
}

impl HttpServeControl {
    fn new(listener_token: u64, tracker: Arc<ListenerTracker>) -> Arc<Self> {
        Arc::new(Self {
            listener_token,
            tracker,
            setup: Mutex::new(SetupState::Empty),
        })
    }

    pub(super) fn listener_token(&self) -> u64 {
        self.listener_token
    }

    pub(super) fn tracker(&self) -> Arc<ListenerTracker> {
        Arc::clone(&self.tracker)
    }

    /// 与 request_shutdown 互斥。回调仅做短时本地接收，禁止等待 I/O 或重新获取 setup。
    pub(super) fn while_running<T>(&self, accept: impl FnOnce() -> T) -> Option<T> {
        let _setup = self.setup.lock().ok()?;
        (!self.shutdown_requested()).then(accept)
    }

    pub(super) fn request_shutdown(&self) {
        // 与 setup 的检查、spawn、登记共用同一短锁，关闭后不会再登记新装配。
        let _setup = self.setup.lock().unwrap_or_else(|e| e.into_inner());
        self.tracker.request_shutdown();
    }

    pub(super) fn shutdown_requested(&self) -> bool {
        self.tracker.shutdown_requested()
    }

    /// `axum::serve(...).with_graceful_shutdown` 的停止信号。
    pub(super) fn shutdown_signal(&self) -> impl Future<Output = ()> + Send + 'static {
        let tracker = Arc::clone(&self.tracker);
        async move { tracker.wait_shutdown().await }
    }

    pub(super) fn spawn_setup<F>(&self, setup: F) -> bool
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let mut slot = self.setup.lock().unwrap_or_else(|e| e.into_inner());
        if self.tracker.shutdown_requested() || !matches!(*slot, SetupState::Empty) {
            return false;
        }
        *slot = SetupState::Running(tokio::spawn(setup));
        true
    }

    // 当前无调用方（现行装配走 spawn_setup）：保留给 HTTP 装配夹具按测试句柄登记；局部 allow。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    #[allow(dead_code)]
    pub(super) fn attach_setup(&self, handle: tokio::task::JoinHandle<()>) {
        *self.setup.lock().unwrap_or_else(|e| e.into_inner()) = SetupState::Running(handle);
    }

    // 在短锁内轮询一次并立即记账终态；不持锁等待，也不把句柄交给可取消的 future。
    fn setup_result(&self) -> Option<Result<(), String>> {
        let mut slot = self.setup.lock().unwrap_or_else(|e| e.into_inner());
        if let SetupState::Running(task) = &mut *slot {
            let mut cx = Context::from_waker(std::task::Waker::noop());
            if let Poll::Ready(result) = Pin::new(task).poll(&mut cx) {
                let result = result.map_err(|error| {
                    if error.is_cancelled() {
                        "HTTP_ASSEMBLY_CANCELLED".to_string()
                    } else {
                        "HTTP_ASSEMBLY_PANICKED".to_string()
                    }
                });
                *slot = SetupState::Finished(result);
            }
        }
        match &*slot {
            SetupState::Empty => Some(Ok(())),
            SetupState::Running(_) => None,
            SetupState::Finished(result) => Some(result.clone()),
        }
    }

    /// 等 accept 驱动退出、真实连接归零、同代装配任务结束。
    ///
    /// 任一项超时都返回错误：调用方不得据此释放桥或允许重绑。重试会从同一
    /// `DrainWork` 再次进入本检查。
    pub(super) async fn wait_settled(&self, wait: Duration) -> Result<(), String> {
        tokio::time::timeout(wait, self.tracker.wait_accept_exited())
            .await
            .map_err(|_| "HTTP_ACCEPT_DRAIN_TIMEOUT".to_string())?;
        tokio::time::timeout(wait, self.tracker.wait_idle())
            .await
            .map_err(|_| "HTTP_CONNECTIONS_DRAIN_TIMEOUT".to_string())?;
        // 装配可能已经产生副作用，超时或等待者取消都不能 abort 或丢弃句柄；
        // 后续重试继续等待同一个任务实际退出。
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if let Some(result) = self.setup_result() {
                return result;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("HTTP_ASSEMBLY_DRAIN_TIMEOUT".into());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// 测试接缝：只读观察点，不改变生产语义。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) fn accepted(&self) -> usize {
        self.tracker.accepted()
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) fn active(&self) -> usize {
        self.tracker.active()
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) fn accept_exited(&self) -> bool {
        self.tracker.accept_exited()
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) fn setup_attached(&self) -> bool {
        !matches!(
            *self.setup.lock().unwrap_or_else(|e| e.into_inner()),
            SetupState::Empty
        )
    }
}

/// 按监听 token 登记本代控制面。同一 `DrainWork` 与停止方共享该实例。
static SERVE_CONTROLS: once_cell::sync::Lazy<Mutex<HashMap<u64, Arc<HttpServeControl>>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(HashMap::new()));

pub(super) fn register_serve_control(
    token: u64,
    tracker: Arc<ListenerTracker>,
) -> Arc<HttpServeControl> {
    let control = HttpServeControl::new(token, tracker);
    if token != 0 {
        SERVE_CONTROLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token, Arc::clone(&control));
    }
    control
}

pub(super) fn serve_control(token: u64) -> Option<Arc<HttpServeControl>> {
    if token == 0 {
        return None;
    }
    SERVE_CONTROLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&token)
        .cloned()
}

pub(super) fn unregister_serve_control(token: u64) {
    if token != 0 {
        SERVE_CONTROLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&token);
    }
}

/// 排空工作项的来源类别。
///
/// 它参与 owner 相等判定：同一个 `(listener_token, bridge_epoch)` 可能由不同失败
/// 路径各登记一次（例如 bind 失败与发布被拒），来源不同就是两件独立的清理事实，
/// 不能互相去重，否则后一件的受检释放会被前一件顶掉。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DrainKind {
    /// 正常停服：本代 accept 驱动已创建，由停服方推进。
    Served,
    /// bind 失败：本代从未创建 accept 驱动。
    BindFailed,
    /// bind 成功后 `local_addr` 查询失败：socket 已关闭、从未进入 serve。
    LocalAddrFailed,
    /// 发布终验被拒：本代已 bind 但未发布，失败方按 `fail_http_bind_launch` 收尾。
    PublishRejected,
    /// serve 任务自行退出（无停服调用方）：由任务自己登记同代清理项。
    SelfExit,
}

/// 一个排空工作项的完整归属：监听令牌 + 桥启停代际 + 来源。
///
/// 去重与「只推进本 owner」的判定都按整体相等比较：只比令牌会把同一监听的不同
/// 失败路径误并成一项，只比代际会跨监听误并，两者都会丢归属或重复释放。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DrainOwner {
    pub(super) listener_token: u64,
    pub(super) bridge_epoch: u64,
    pub(super) kind: DrainKind,
}

/// 一个工作项的排空资源形态；登记时定型，之后不再变化。
pub(super) enum DrainResources {
    /// 已证本代没有 accept 驱动、真实连接和装配任务：排空三项天然成立，只等受检释放。
    ///
    /// 生产 `begin_tracked` 的 `control=None` 一律落到本形态（补裁 2026-12-04b Q1）：
    /// `serve_on` 只可能在 `register_serve_control` 成功之后调用，bind 返回至登记之间
    /// 没有 await，停服与发布又都持 `SERVER_HANDLE`，因此控制面缺失 ⇒ 本代从未进入
    /// serve，没有 accept/连接/装配可核对。token==0 的 Lifecycle 项同样落到本形态：
    /// 它只承载 desired/epoch 回收，HTTP 资源归其他带 token 项。
    NeverServed,
    /// 本代已有 serve 控制面：必须按真实 accept/连接/装配事实等待。
    Controlled(Arc<HttpServeControl>),
    /// 没有本代控制面时的兜底：按进程级 body 计数排空。
    ///
    /// 生产**不再构造**本形态（补裁 2026-12-04b Q1 把生产 `control=None` 全部改判为
    /// [`Self::NeverServed`]）；只剩 cfg(test) `begin()` 夹具保留「无控制面也能等
    /// 全局 body」的旧语义，因此非测试构建允许它不被构造。
    #[cfg_attr(not(test), allow(dead_code))]
    LegacyGlobal,
}

impl DrainResources {
    fn control(&self) -> Option<&Arc<HttpServeControl>> {
        let Self::Controlled(control) = self else {
            return None;
        };
        Some(control)
    }
}

/// 工作项推进阶段。`Released` 只在同一工作项锁内短暂存在，随即出队。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrainPhase {
    /// 尚未确认受检释放。
    Pending,
    /// 受检释放已成功：其他推进者不得再次调用释放闭包（否则同一 owner 被释放两次）。
    Released,
}

/// 工作项的可变状态；所有推进者必须先取得这把异步锁。
struct DrainWorkState {
    http: Option<HttpFuture>,
    release: BridgeRelease,
    phase: DrainPhase,
    /// 最近一次失败原因。错误锁定在**同一工作项**上，重试不会用新布尔量覆盖。
    last_error: Option<String>,
}

/// 一项待受检释放的资源归属与状态。
///
/// `owner`/`resources` 是登记时定型的只读事实，放在异步锁外：去重与队列分派只需
/// 一次 `pending` 短锁即可读取，不需要先拿工作项锁（锁序只允许「工作项锁 →
/// pending」用于出队，反向取锁会自锁）。
struct DrainWork {
    owner: DrainOwner,
    resources: DrainResources,
    state: tokio::sync::Mutex<DrainWorkState>,
}

/// [`HttpDrain::stop_failed_bind_only`] 的推进结果。
///
/// 失败登记方本身可能正被某个停服工作项等待（其 http 段等本任务句柄），因此这里
/// 只做**不等待**的判定：要么推进本 owner 的队首项，要么明确告诉调用方把推进权
/// 留给谁。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FailedBindStep {
    /// 本 owner 的队首项（含其后连续同 owner 项）都已确认释放并出队。
    Drained,
    /// 队首是本代 serve 工作项（`Controlled`）或正被停服方持有：已交给同代停服方，
    /// 失败登记方不得等待，否则与停服方的任务等待形成自锁。
    DeferredToStopOwner,
    /// 队首是另一个 owner 的待释放项：按 FIFO 留给它的推进者，本次不越序。
    DeferredToOtherOwner,
    /// 受检释放未确认：同一项保留在队首并记录 `last_error`，重绑继续被拒。
    ReleaseUnconfirmed(String),
}

/// 仅测试：`release` 已成功、置 `Released` 与出队之前的一次性闸门。
///
/// 用来证明「成功确认」与「出队」在同一工作项锁内完成：停在这里时第二位停止者
/// 必须仍被同一把工作项锁挡住，不能重跑释放。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub(super) struct ReleaseCompletedHold {
    armed: AtomicBool,
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
    reached_flag: AtomicBool,
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
impl ReleaseCompletedHold {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            armed: AtomicBool::new(true),
            reached: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            reached_flag: AtomicBool::new(false),
        })
    }

    /// 测试侧等待「已停在释放成功之后」；`notify_waiters` 丢唤醒，故用原子位兜底。
    pub(super) async fn wait_for_reached(&self) {
        if self.reached_flag.load(Ordering::SeqCst) {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), self.reached.notified()).await;
    }

    pub(super) fn release(&self) {
        self.release.notify_one();
    }

    /// 推进线程（持工作项锁）进入闸门：先登记唤醒兴趣再通知测试，避免丢唤醒。
    async fn pass(&self) {
        if !self.armed.swap(false, Ordering::SeqCst) {
            return;
        }
        let released = self.release.notified();
        self.reached_flag.store(true, Ordering::SeqCst);
        self.reached.notify_one();
        released.await;
    }
}

/// 在两个阶段都确认完成前保留 future；丢弃等待者不会丢失待排空状态。
pub(super) struct HttpDrain {
    pending: Mutex<VecDeque<Arc<DrainWork>>>,
    /// 仅测试：下一次「释放成功」处的一次性闸门。放在 drain 上而不是工作项里，
    /// 测试可以在登记后、推进前武装，且不改变生产结构。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    release_completed_hold: Mutex<Option<Arc<ReleaseCompletedHold>>>,
}

impl HttpDrain {
    pub(super) fn new() -> Self {
        Self {
            pending: Mutex::new(VecDeque::new()),
            #[cfg(any(test, feature = "opencode-coordinator-tests"))]
            release_completed_hold: Mutex::new(None),
        }
    }

    /// 调用方须在持有启动/停服协调锁时登记；并发登记逐项保留，绝不覆盖。
    ///
    /// 仅测试夹具使用（不含本代监听控制面）。
    ///
    /// 生产一律走 [`Self::begin_tracked`] 或 [`Self::begin_failed_bind`]，因此只在测试
    /// 构建里保留，避免死代码。夹具沿用 [`DrainResources::LegacyGlobal`] 形态：没有本代
    /// 控制面时按进程级 body 计数兜底（生产已不再构造该形态，见补裁 2026-12-04b Q1）。
    #[cfg(test)]
    pub(super) fn begin(&self, token: u64, http: HttpFuture, release_bridge: BridgeRelease) {
        self.push_work(
            DrainOwner {
                listener_token: token,
                bridge_epoch: 0,
                kind: DrainKind::Served,
            },
            http,
            release_bridge,
            DrainResources::LegacyGlobal,
        );
    }

    /// 生产入口：额外绑定本代监听事实（真实 accepted 连接/装配任务）。
    ///
    /// `owner` 由调用方在同一启动/停服协调临界区内给出。`control=None` 一律映射
    /// [`DrainResources::NeverServed`]（补裁 2026-12-04b Q1）：`serve_on` 只可能在
    /// `register_serve_control` 成功后调用（bind 返回至登记之间没有 await），停服与
    /// 发布又都持 `SERVER_HANDLE`，缺控制面就意味着本代从未进入 serve；token==0 的
    /// Lifecycle 项同理。生产路径因此不再回落到进程级 body 计数。
    pub(super) fn begin_tracked(
        &self,
        owner: DrainOwner,
        http: HttpFuture,
        release_bridge: BridgeRelease,
        control: Option<Arc<HttpServeControl>>,
    ) {
        let resources = match control {
            Some(control) => DrainResources::Controlled(control),
            None => DrainResources::NeverServed,
        };
        self.push_work(owner, http, release_bridge, resources);
    }

    /// 工作项入队的唯一实现：资源形态由调用方定型，入队顺序与锁纪律保持不变。
    fn push_work(
        &self,
        owner: DrainOwner,
        http: HttpFuture,
        release_bridge: BridgeRelease,
        resources: DrainResources,
    ) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(Arc::new(DrainWork {
                owner,
                resources,
                state: tokio::sync::Mutex::new(DrainWorkState {
                    http: Some(http),
                    release: release_bridge,
                    phase: DrainPhase::Pending,
                    last_error: None,
                }),
            }));
    }

    /// bind 失败 / local_addr 失败 / 发布被拒的失败收尾入口：本代**从未**创建
    /// accept 驱动，因此排空判定的「accept 退出 + 在途连接归零 + 装配结束」三项
    /// 天然成立，只等受检桥释放。调用方必须在任何 await/回执之前同步登记，失败或
    /// 取消时本项留在队首，后续启动因 [`Self::rebind_allowed`] 为 false 被拒绝，
    /// 重试走同一项。
    ///
    /// 同一个 owner（令牌 + 桥代际 + 来源全等）只登记一次：并发或重复的失败登记
    /// 返回 `false`，不新增等价队列项，避免同一 owner 被释放两次。
    pub(super) fn begin_failed_bind(
        &self,
        owner: DrainOwner,
        release_bridge: BridgeRelease,
    ) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        // owner 是工作项上的只读字段，读取无需工作项异步锁：登记方永远不持工作项
        // 锁进队列表，因此这里不会与「持工作项锁出队」构成反向取锁。
        if pending.iter().any(|work| work.owner == owner) {
            return false;
        }
        pending.push_back(Arc::new(DrainWork {
            owner,
            resources: DrainResources::NeverServed,
            state: tokio::sync::Mutex::new(DrainWorkState {
                http: None,
                release: release_bridge,
                phase: DrainPhase::Pending,
                last_error: None,
            }),
        }));
        true
    }

    pub(super) fn stop(&self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(self.stop_inner())
    }

    /// 只推进「owner 完全等于 `expect_owner` 的队首失败项」，遇到其它工作项立即
    /// 返回而非排队等待。
    ///
    /// 失败收尾的调用点（bind/local_addr/发布失败）本身可能就是某个 stop 工作项
    /// http 段正在等待的任务；若这里对队首的 serve 项 await，就会自锁。因此只在
    /// 队首是本 owner 的 `NeverServed` 项时推进，其余情况把推进权交还对应方。
    pub(super) fn stop_failed_bind_only(
        &self,
        expect_owner: DrainOwner,
    ) -> Pin<Box<dyn Future<Output = FailedBindStep> + Send + '_>> {
        Box::pin(self.stop_failed_bind_only_inner(expect_owner))
    }

    async fn stop_failed_bind_only_inner(&self, expect_owner: DrainOwner) -> FailedBindStep {
        loop {
            let Some(work) = self.front() else {
                // 队列已空：本 owner 的失败项已经全部确认释放。
                return FailedBindStep::Drained;
            };
            // 有本代 serve 事实的队首项归同代停服方推进：在失败登记方这里等待它的
            // http/装配段，会等一个正等本任务句柄的停服方（自锁），必须立即返回。
            if matches!(&work.resources, DrainResources::Controlled(_)) {
                return FailedBindStep::DeferredToStopOwner;
            }
            if work.owner != expect_owner {
                return FailedBindStep::DeferredToOtherOwner;
            }
            // 只有「已证从未 serve」的失败项可以由失败登记方直接释放；其它资源形态
            // （测试夹具的 `LegacyGlobal` 等）归其停服方推进，失败登记方不得越权跳过排空。
            if !matches!(&work.resources, DrainResources::NeverServed) {
                return FailedBindStep::DeferredToStopOwner;
            }
            // 只 try_lock：队首若正被普通 stop 推进（其 http 段可能正等本任务句柄），
            // 在这里 await 工作项锁会自锁；把推进权明确交还该停服方。
            let mut state = match work.state.try_lock() {
                Ok(state) => state,
                Err(_) => return FailedBindStep::DeferredToStopOwner,
            };
            // 持工作项锁复核队首：这之间可能已被别的推进者摘掉/替换。
            if !self.front_is(&work) {
                continue;
            }
            if state.phase == DrainPhase::Released {
                // 上一次推进已确认释放、只差出队（如被取消在两步之间）：不得重跑释放。
                self.pop_front_if(&work);
                continue;
            }
            // 本项没有 accept 驱动/装配任务，排空事实天然成立；直接受检释放。
            if let Err(error) = (state.release)().await {
                state.last_error = Some(error.clone());
                // 同一项保留队首（同一释放闭包、同一 owner），重绑继续被拒。
                return FailedBindStep::ReleaseUnconfirmed(error);
            }
            self.pass_release_completed_hold().await;
            state.phase = DrainPhase::Released;
            // 仍持工作项锁出队：成功与出队之间没有让其他推进者重跑释放的窗口。
            self.pop_front_if(&work);
        }
    }

    async fn stop_inner(&self) -> Result<(), String> {
        loop {
            let Some(work) = self.front() else {
                return Ok(());
            };
            let mut state = work.state.lock().await;
            // 持工作项锁复核队首：普通 stop 之间同样只能有一个推进者。
            if !self.front_is(&work) {
                continue;
            }
            if state.phase == DrainPhase::Released {
                // 释放已确认、只差出队（如被取消在两步之间）：不得重跑释放。
                self.pop_front_if(&work);
                continue;
            }
            // 先停止**接纳**：本代 accept 驱动看到信号后不再交出新连接。
            if let Some(control) = work.resources.control() {
                control.request_shutdown();
            }
            if let Some(http) = state.http.as_mut() {
                // 只借用存于工作项内的 future；超时或调用者取消都保留原句柄和进度。
                if tokio::time::timeout(SERVER_EXIT_WAIT * 2, http.as_mut())
                    .await
                    .is_err()
                {
                    let error = "HTTP_SERVER_DRAIN_TIMEOUT".to_string();
                    state.last_error = Some(error.clone());
                    return Err(error);
                }
                state.http = None;
            }
            let settled = match &work.resources {
                // 生产：只认本代真实 accept/连接/装配事实，不用全局 body 计数。
                DrainResources::Controlled(control) => {
                    control.wait_settled(CONNECTION_DRAIN_WAIT).await
                }
                // 失败收尾项：本代从未创建 accept 驱动，三项排空事实天然成立；
                // 不得回落到进程级 body 计数（会等无关旧 SSE）。
                DrainResources::NeverServed => Ok(()),
                // 仅 cfg(test) `begin()` 夹具会构造本形态：没有本代控制面可核对，
                // 只能按进程级 body 计数保守排空。生产 `control=None` 已改判
                // `NeverServed`，不会再等无关旧 SSE。
                DrainResources::LegacyGlobal => drain_connections().await,
            };
            if let Err(error) = settled {
                state.last_error = Some(error.clone());
                return Err(error);
            }
            // 不把持有桥生命周期锁的 future 留在无人轮询的记录中。
            // checked 回收取消后保留原实例，下一位等待者可重新确认释放。
            if let Err(error) = (state.release)().await {
                state.last_error = Some(error.clone());
                return Err(error);
            }
            self.pass_release_completed_hold().await;
            state.phase = DrainPhase::Released;
            if let Some(control) = work.resources.control() {
                unregister_serve_control(control.listener_token());
            }
            self.pop_front_if(&work);
        }
    }

    pub(super) fn rebind_allowed(&self) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// 队首快照（`pending` 短锁内克隆 Arc，随即放锁）。
    fn front(&self) -> Option<Arc<DrainWork>> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .front()
            .cloned()
    }

    /// 持工作项锁时复核队首仍是同一实例；`pending` 只作同步短锁，不跨 await。
    fn front_is(&self, work: &Arc<DrainWork>) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .front()
            .is_some_and(|current| Arc::ptr_eq(current, work))
    }

    /// 持工作项锁出队（锁序：工作项锁 → `pending`）：成功确认与出队之间没有窗口。
    fn pop_front_if(&self, work: &Arc<DrainWork>) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending
            .front()
            .is_some_and(|current| Arc::ptr_eq(current, work))
        {
            pending.pop_front();
        }
    }

    /// 仅测试：武装下一次「释放成功」处的闸门。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) fn arm_release_completed_hold_for_tests(&self, hold: Arc<ReleaseCompletedHold>) {
        *self
            .release_completed_hold
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hold);
    }

    /// 释放已成功、置 `Released` 之前的一次性测试闸门；生产恒直通。
    async fn pass_release_completed_hold(&self) {
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        {
            let hold = self
                .release_completed_hold
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
    }

    /// 测试接缝：当前待排空工作项数量（只读）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) fn pending_len(&self) -> usize {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// 测试接缝：队首工作项最近一次失败原因（同一 DrainWork 上的错误凭据）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(super) async fn front_last_error_for_tests(&self) -> Option<String> {
        let work = self.front()?;
        let state = work.state.lock().await;
        state.last_error.clone()
    }
}

#[cfg(test)]
#[test]
fn agy_p4_t14_shutdown_guard() {
    let control = HttpServeControl::new(1, ListenerTracker::new());
    assert_eq!(
        control.while_running(|| {
            assert!(control.setup.try_lock().is_err());
            42
        }),
        Some(42)
    );
    control.request_shutdown();
    assert_eq!(control.while_running(|| unreachable!()), None::<()>);
}
