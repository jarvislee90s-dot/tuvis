//! 有界本地 HTTP 传输（计划任务 3）：本批次唯一直接与 OpenCode 本地服务说话的模块。
//!
//! 只负责「一次受控请求」和「一条可重连的事件流」，不做投影、不做动作账本、不暴露
//! 手机路由。纪律：
//!
//! * **路径只由后端拼装**：`read_json` / `write_once` 收的是绝对路径而不是 URL；
//!   绝对 URL、相对路径、控制字符（含 CR/LF）、穿越段一律在发请求前拒绝——手机不能
//!   自带 URL 或 method。
//! * **不新增运行时依赖**：复用已配置的 `reqwest` 0.12；`.no_proxy()` 关掉系统代理
//!   （`system-proxy` feature 默认会读系统代理，本机回环请求不能绕出去），
//!   `redirect::Policy::none()` 关掉重定向（Basic 头不能被搬到别的端口/主机）。
//! * **预算是本计划的有界工程预算，不是性能承诺**：读 5s、写 10s、事件流建连 5s、
//!   事件流 60s 无任何字节即重连、响应 JSON 上限 32 MiB。**写超时不重试**——此时服务端
//!   是否已收到不可知，重试会制造重复动作。
//! * **401 表示凭据代际已消失**：作废本连接（[`NativeClient::invalidate`]），由调用方
//!   安排下一次**只读**重新发现；绝不因此重放写。
//! * **代际隔离**：`read_events` 只输出产生该事件的代际 [`RuntimeKey`]，连接一旦作废
//!   就停止转发——传输层没有把陈旧代际的事件改标成当前代际的能力。

use std::sync::atomic::{AtomicBool, Ordering};
#[path = "permission_receipt.rs"]
mod permission_receipt;
pub(super) use permission_receipt::{DecisionEvidence, DecisionStream};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{mpsc, watch};

use super::types::{codes, NativeError, RuntimeKey, ServiceDescriptor};

/// 只读调用的整体预算（连接 + 响应头 + 响应体）。
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// 写调用的整体预算。超时即失败，**不重试**。
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// 事件流建连预算。
const SSE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// 事件流静默预算：60s 内没有任何字节即重连（这是重连，不是错误）。
const SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// 对端主动断开后的重连间隔：只用来避免「连上就断」打成忙等，不改变静默预算。
const RECONNECT_DELAY: Duration = Duration::from_secs(1);
/// 单个原生响应体上限（32 MiB，R3）：消息读回里的附件按 base64 约 1.33× 膨胀，
/// 单条 16 MiB 附件的分页读回约 22.4 MB，旧的 4 MiB 上限会让合法附件消息永远读不回。
/// 声明长度与分块累计两条路径共用同一个值。
pub(crate) const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// 事件流端点。与路径一样是受控常量，调用方（更不是手机）不能替换。
const EVENT_PATH: &str = "/api/event";
/// OpenCode 的 HTTP Basic 用户名固定为 `opencode`，凭据是登记文件里的 password。
const BASIC_USER: &str = "opencode";
/// 全局 pending 集合端点：必须带 `location[directory]`（任务 0 回填第 6 条）。
const SCOPED_COLLECTION_PATHS: [&str; 2] = ["/api/form", "/api/permission/request"];
/// 作用域参数是 deepObject，裸 `location=` 任务 0 已证为 400。
const SCOPE_QUERY_KEY: &str = "location[directory]";

fn path_invalid() -> NativeError {
    NativeError::new(codes::OC_PATH_INVALID, "native path is not accepted")
}

fn scope_missing() -> NativeError {
    NativeError::new(
        codes::OC_SCOPE_MISSING,
        "global pending read requires location scope",
    )
}

fn transport_timeout() -> NativeError {
    NativeError::new(codes::OC_TRANSPORT_TIMEOUT, "native transport timed out")
}

pub(crate) fn transport_failed() -> NativeError {
    NativeError::new(codes::OC_TRANSPORT_FAILED, "native transport failed")
}

pub(crate) fn response_too_large() -> NativeError {
    NativeError::new(
        codes::OC_RESPONSE_TOO_LARGE,
        "native response exceeds size cap",
    )
}

fn response_invalid() -> NativeError {
    NativeError::new(
        codes::OC_RESPONSE_INVALID,
        "native response is not valid json",
    )
}

fn unauthorized() -> NativeError {
    NativeError::new(
        codes::OC_UNAUTHORIZED,
        "native service credential is no longer valid",
    )
}

fn http_status() -> NativeError {
    NativeError::new(
        codes::OC_HTTP_STATUS,
        "native service returned an unexpected status",
    )
}

fn not_loopback() -> NativeError {
    NativeError::new(
        codes::OC_ENDPOINT_NOT_LOOPBACK,
        "opencode service endpoint is not loopback",
    )
}

fn invalid_endpoint() -> NativeError {
    NativeError::new(
        codes::OC_ENDPOINT_INVALID,
        "opencode service endpoint is malformed",
    )
}

#[cfg(any(windows, target_os = "macos"))]
#[path = "retract_receipt.rs"]
pub(super) mod retract_receipt;

/// 一次写调用的应答。`status` **必须**由调用方检查：只有 2xx 才算服务端受理；
/// 400/409 之类的语义（缺答、已定案）留给动作层判定，传输层不代判。
#[derive(Debug, Clone, PartialEq)]
pub struct NativeWriteReply {
    pub status: u16,
    pub body: Option<Value>,
}

/// 旧显式创建/恢复客户端只能建立第一条 HTTP/1.1 连接。
/// hyper-util 在完整响应后异步归还 idle sender，并令 checkout 与新的 connect 竞争。
/// 直接拒绝 speculative connect 会让拒绝抢赢仍在归还的原连接（并非对端关闭）。
/// 后续 connector 只等待本次请求结束/取消（由既有读写总预算约束），永不调用底层
/// connect；若原 sender 就绪，checkout 获胜。即使 speculative future 被放到后台，
/// 请求 guard 一释放，等待随即结束，不留下长命 connector。
#[derive(Default)]
struct CreateConnectorState {
    connected: AtomicBool,
    closed: AtomicBool,
    requests: tokio::sync::Mutex<()>,
    completion: std::sync::Mutex<Option<watch::Receiver<()>>>,
    #[cfg(test)]
    speculative_started: tokio::sync::Notify,
}

struct CreateRequestCompletion<'a> {
    _done: watch::Sender<()>,
    closed: &'a AtomicBool,
    received_headers: bool,
}

impl Drop for CreateRequestCompletion<'_> {
    fn drop(&mut self) {
        // 响应头前超时、断链或取消后不再复用此一次性创建客户端。不重置首连许可。
        // 响应头后的正文仍按原有预算读取/取消；任何后续请求永不拨第二条连接。
        if !self.received_headers {
            self.closed.store(true, Ordering::SeqCst);
        }
    }
}

impl CreateConnectorState {
    async fn admit_connect(&self) -> std::io::Result<()> {
        let connection_closed =
            || std::io::Error::other("the verified OpenCode connection was closed");
        if self.closed.load(Ordering::SeqCst) {
            return Err(connection_closed());
        }
        if !self.connected.swap(true, Ordering::SeqCst) {
            return if self.closed.load(Ordering::SeqCst) {
                Err(connection_closed())
            } else {
                Ok(())
            };
        }
        // 读取 receiver 后即释放同步锁；只等这个请求的 sender 被 drop。
        let completion = self
            .completion
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        #[cfg(test)]
        self.speculative_started.notify_one();
        if let Some(mut completion) = completion {
            let _ = completion.changed().await;
        }
        Err(connection_closed())
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<reqwest::Response, NativeError> {
        let _serialized = self.requests.lock().await;
        check()?;
        if self.closed.load(Ordering::SeqCst) {
            return Err(transport_failed());
        }
        let (done, completion) = watch::channel(());
        *self.completion.lock().unwrap_or_else(|e| e.into_inner()) = Some(completion);
        let mut guard = CreateRequestCompletion {
            _done: done,
            closed: &self.closed,
            received_headers: false,
        };
        let response = request.send().await.map_err(|_| transport_failed())?;
        // 显式告知关闭仍立即拒绝后续请求，不等 timeout，更不拨新连接。
        if response
            .headers()
            .get_all(reqwest::header::CONNECTION)
            .iter()
            .any(|value| {
                value.to_str().is_ok_and(|header| {
                    header
                        .split(',')
                        .any(|token| token.trim().eq_ignore_ascii_case("close"))
                })
            })
        {
            self.closed.store(true, Ordering::SeqCst);
        }
        guard.received_headers = true;
        Ok(response)
    }
}

/// 单代际的本机原生客户端。持有凭据，**不派生** `Debug`/`Serialize`（手写 Debug 打码）。
pub struct NativeClient {
    runtime: RuntimeKey,
    endpoint: reqwest::Url,
    password: String,
    http: reqwest::Client,
    /// 仅生命周期的旧式同一 TCP 连接客户端；普通读、SSE 与物理 peer 门保持原路径。
    create_connector: Option<std::sync::Arc<CreateConnectorState>>,
    invalidated: AtomicBool,
    #[cfg(any(windows, target_os = "macos"))]
    retract_proofs: std::sync::Mutex<Vec<retract_receipt::Proof>>,
    #[cfg(any(windows, target_os = "macos"))]
    verified_peer: Option<super::peer_target::VerifiedPeer>,
    #[cfg(any(windows, target_os = "macos"))]
    verified_revision: std::sync::Arc<()>,
    /// 仅原生创建后的立即回读持有已验证连接，断开后永不换连。
    #[cfg(target_os = "macos")]
    create_readback: Option<tokio::sync::Mutex<VerifiedHttpConnection>>,
}

impl std::fmt::Debug for NativeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeClient")
            .field("runtime", &self.runtime)
            .field("endpoint", &self.endpoint)
            .field("password", &"<redacted>")
            .field("invalidated", &self.is_invalidated())
            .finish()
    }
}

impl NativeClient {
    /// 建立一条代际内连接：只校验端点形态，不发 IO。
    pub fn new(descriptor: ServiceDescriptor) -> Result<Self, NativeError> {
        Self::with_builder(descriptor, Self::local_http_builder())
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn new_windows_at(
        descriptor: ServiceDescriptor,
        peer: super::peer_target::VerifiedPeer,
    ) -> Result<Self, NativeError> {
        let host_matches = descriptor.endpoint.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>()
                    == Ok(peer.address.ip())
        });
        if !host_matches
            || descriptor.runtime.pid != peer.pid
            || descriptor.endpoint.scheme() != "http"
            || descriptor.endpoint.port_or_known_default() != Some(peer.address.port())
            || !peer.address.ip().is_loopback()
        {
            return Err(invalid_endpoint());
        }
        let mut client = Self::new(descriptor)?;
        client.verified_peer = Some(peer);
        Ok(client)
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn verified_peer(&self) -> Option<super::peer_target::VerifiedPeer> {
        self.verified_peer
    }

    /// 创建会话时 `/api/info`、POST 和立即回读必须共用已核验的 TCP 连接。
    /// 关闭连接后即使同地址出现新监听者，也不允许这个客户端发起新连接。
    pub(crate) fn for_create(descriptor: ServiceDescriptor) -> Result<Self, NativeError> {
        let state = std::sync::Arc::new(CreateConnectorState::default());
        let connector_state = state.clone();
        let connect_once = tower::ServiceBuilder::new().filter_async(move |request| {
            let state = connector_state.clone();
            async move {
                state.admit_connect().await?;
                Ok::<_, std::io::Error>(request)
            }
        });
        let mut client = Self::with_builder(
            descriptor,
            Self::local_http_builder()
                .http1_only()
                .retry(reqwest::retry::never())
                .connector_layer(connect_once),
        )?;
        client.create_connector = Some(state);
        Ok(client)
    }

    fn local_http_builder() -> reqwest::ClientBuilder {
        // 本机回环请求和凭据均不经过代理或重定向。
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
    }

    fn with_builder(
        descriptor: ServiceDescriptor,
        builder: reqwest::ClientBuilder,
    ) -> Result<Self, NativeError> {
        validate_endpoint(&descriptor.endpoint)?;
        let http = builder.build().map_err(|_| transport_failed())?;
        Ok(Self {
            runtime: descriptor.runtime,
            endpoint: descriptor.endpoint,
            password: descriptor.password,
            http,
            create_connector: None,
            invalidated: AtomicBool::new(false),
            #[cfg(any(windows, target_os = "macos"))]
            retract_proofs: Default::default(),
            #[cfg(any(windows, target_os = "macos"))]
            verified_peer: None,
            #[cfg(any(windows, target_os = "macos"))]
            verified_revision: std::sync::Arc::new(()),
            #[cfg(target_os = "macos")]
            create_readback: None,
        })
    }

    /// 本连接所属代际。调用方用它给读结果与事件归类，代际变化后丢弃旧结果。
    pub fn runtime(&self) -> &RuntimeKey {
        &self.runtime
    }

    /// 作废本连接：401（凭据代际已消失）或调用方已发现新代际时调用。
    /// 作废后所有调用都不再触碰网络，等待调用方以新描述符重建客户端。
    pub fn invalidate(&self) {
        self.invalidated.store(true, Ordering::SeqCst);
    }

    pub fn is_invalidated(&self) -> bool {
        self.invalidated.load(Ordering::SeqCst)
    }

    /// 受控只读调用：`path` 是后端拼装的绝对路径，`query` 是已编码好的键值对。
    pub async fn read_json(
        &self,
        path: &str,
        query: &[(String, String)],
    ) -> Result<Value, NativeError> {
        self.read_json_within(path, query, MAX_RESPONSE_BYTES).await
    }

    /// 受控只读调用（保留状态码）：echo-challenge 探针通道用。
    ///
    /// 与 [`NativeClient::read_json`] 同一套纪律（预算/路径校验/401 作废连接），差别
    /// 只在**非 2xx 不折叠**：404（探针明确删除）必须与其他状态分开，调用方据此决定
    /// 是否受控重建。2xx + 解析失败仍按 `OC_RESPONSE_INVALID` 报错（内容不可作证据）。
    pub(crate) async fn read_json_statused(
        &self,
        path: &str,
    ) -> Result<(u16, Option<Value>), NativeError> {
        self.ensure_live()?;
        let path = validate_path(path)?;
        let url = self.url_for(path, &[]);
        let request = self
            .http
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .basic_auth(BASIC_USER, Some(&self.password));
        let exchange =
            tokio::time::timeout(READ_TIMEOUT, self.exchange(request, MAX_RESPONSE_BYTES))
                .await
                .map_err(|_| transport_timeout())?;
        let (status, body) = exchange?;
        if !(200..300).contains(&status) {
            // 非 2xx 的内容不能当证据：原样交状态码，由调用方分诊（404=删除）。
            return Ok((status, None));
        }
        let value = serde_json::from_slice(&body)
            .map_err(|_| response_invalid())
            .map(Some)?;
        Ok((status, value))
    }

    /// 同 [`NativeClient::read_json`]，但允许调用方给出更小的响应体预算。
    ///
    /// 生产读路径只走 [`NativeClient::read_json`]（32 MiB 整包）；分页降档需要一个能在
    /// 小夹具上触发 `OC_RESPONSE_TOO_LARGE` 的 seam，这个入口只对 crate 内开放。
    pub(crate) async fn read_json_within(
        &self,
        path: &str,
        query: &[(String, String)],
        max_bytes: usize,
    ) -> Result<Value, NativeError> {
        self.read_json_within_impl(path, query, max_bytes, false)
            .await?
            .1
            .ok_or_else(http_status)
    }

    /// 看板需区分拒绝读取和临时服务故障。复用原请求、响应预算和 401 作废规则，
    /// 非成功状态只交付状态码，其他读取者仍由 read_json_within 返回 OC_HTTP_STATUS。
    #[cfg(any(windows, target_os = "macos", test))]
    pub(super) async fn read_json_within_statused(
        &self,
        path: &str,
        query: &[(String, String)],
        max_bytes: usize,
    ) -> Result<(u16, Option<Value>), NativeError> {
        self.read_json_within_impl(path, query, max_bytes, true)
            .await
            .map(|(status, value, _)| (status, value))
    }

    /// 原窗连续补页按实际读取的响应体字节扣减共享预算，不以重新序列化后的长度估算。
    #[cfg(target_os = "macos")]
    pub(super) async fn read_json_charged(
        &self,
        path: &str,
        query: &[(String, String)],
        remaining: &mut usize,
    ) -> Result<Value, NativeError> {
        let (_, value, bytes) = self
            .read_json_within_impl(path, query, *remaining, false)
            .await?;
        *remaining = remaining.saturating_sub(bytes);
        value.ok_or_else(http_status)
    }

    async fn read_json_within_impl(
        &self,
        path: &str,
        query: &[(String, String)],
        max_bytes: usize,
        display: bool,
    ) -> Result<(u16, Option<Value>, usize), NativeError> {
        self.ensure_live()?;
        let path = validate_path(path)?;
        Self::ensure_scope(path, query)?;
        let url = self.url_for(path, query);
        let request = self
            .http
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .basic_auth(BASIC_USER, Some(&self.password));

        let exchange = tokio::time::timeout(READ_TIMEOUT, async {
            let (response, _connection) = self.send_request(request).await?;
            // 拒读从响应头起生效。错误正文过大、断流或迟迟不结束都不能让看板续用旧正文。
            if display && response.status() == reqwest::StatusCode::FORBIDDEN {
                return Ok((403, Vec::new()));
            }
            self.read_exchange_response(response, max_bytes).await
        })
        .await
        .map_err(|_| transport_timeout())?;
        let (status, body) = exchange?;
        if !(200..300).contains(&status) {
            // 非 2xx 的内容不能当证据：错误状态一律不往上报成「读到了空」。
            return Ok((status, None, body.len()));
        }
        let value = serde_json::from_slice(&body).map_err(|_| response_invalid())?;
        Ok((status, Some(value), body.len()))
    }

    /// 已核验连接的只读请求：在实际发包前复核调用方的设备与窗口绑定。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) async fn read_json_checked(
        &self,
        path: &str,
        query: &[(String, String)],
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<Value, NativeError> {
        self.ensure_live()?;
        let path = validate_path(path)?;
        Self::ensure_scope(path, query)?;
        let peer = self.verified_peer.ok_or_else(unauthorized)?;
        let request = self
            .http
            .get(self.url_for(path, query))
            .header(reqwest::header::ACCEPT, "application/json")
            .basic_auth(BASIC_USER, Some(&self.password))
            .build()
            .map_err(|_| invalid_endpoint())?;
        let exchange = async {
            let mut connection = VerifiedHttpConnection::connect(peer).await?;
            let response = connection
                .send_checked(request, || {
                    self.ensure_live()?;
                    check()
                })
                .await?;
            self.read_exchange_response(response, MAX_RESPONSE_BYTES)
                .await
        };
        let (status, body) = tokio::time::timeout(READ_TIMEOUT, exchange)
            .await
            .map_err(|_| transport_timeout())??;
        if !(200..300).contains(&status) {
            return Err(http_status());
        }
        self.ensure_live()?;
        serde_json::from_slice(&body).map_err(|_| response_invalid())
    }

    /// 受控写调用：只提交一次。重定向不跟随，超时不重试，401 不重放。
    ///
    /// 非 2xx 也按 [`NativeWriteReply`] 原样返回，状态由调用方判定；401 例外——那说明
    /// 凭据代际已消失，连接随之作废。
    pub async fn write_once(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<NativeWriteReply, NativeError> {
        let request = self.write_request(http::Method::POST, path, Some(body))?;
        self.send_write(request).await
    }

    /// 受控撤回调用（任务 7）：`DELETE /api/session/{id}/inbox/{item}`。
    ///
    /// 与 [`NativeClient::write_once`] 共用同一套纪律（只发一次、不重试、401 不重放），
    /// 只是方法为 DELETE。任务 0 已证：DELETE 对未知/已投递 id 都返回 **204**，
    /// 204 不是撤回证据——调用方必须回读 inbox 与消息列表才能定性。
    pub async fn delete_once(&self, path: &str) -> Result<NativeWriteReply, NativeError> {
        let request = self.write_request(http::Method::DELETE, path, None)?;
        self.send_write(request).await
    }

    /// 受控标题写（H03 echo-challenge 归属门）：`PATCH /api/session/{id}` 改会话标题。
    ///
    /// 与 [`NativeClient::write_once`] / [`NativeClient::delete_once`] 完全同一套纪律
    /// （只发一次、超时不重试、不跟随重定向、401 作废连接）。b1/H02 实证：改标题返回
    /// **204 无 body**——调用方按状态判定受理。
    pub async fn patch_once(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<NativeWriteReply, NativeError> {
        let request = self.write_request(http::Method::PATCH, path, Some(body))?;
        self.send_write(request).await
    }

    fn write_request(
        &self,
        method: http::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<reqwest::RequestBuilder, NativeError> {
        self.ensure_live()?;
        let request = self
            .http
            .request(method, self.url_for(validate_path(path)?, &[]))
            .header(reqwest::header::ACCEPT, "application/json")
            .basic_auth(BASIC_USER, Some(&self.password));
        Ok(match body {
            Some(body) => request.json(body),
            None => request,
        })
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) async fn prepare_windows_write(
        &self,
        descriptor: &ServiceDescriptor,
    ) -> Result<WindowsWriteConnection, NativeError> {
        self.ensure_live()?;
        if descriptor.runtime != self.runtime
            || descriptor.endpoint != self.endpoint
            || descriptor.password != self.password
        {
            return Err(wrong_tcp_acceptor());
        }
        let peer = self.verified_peer.ok_or_else(unauthorized)?;
        let verify = async {
            let mut connection = VerifiedHttpConnection::connect(peer).await?;
            let request = self
                .http
                .get(self.url_for("/api/info", &[]))
                .basic_auth(BASIC_USER, Some(&self.password))
                .header(reqwest::header::ACCEPT, "application/json")
                .build()
                .map_err(|_| invalid_endpoint())?;
            let response = connection
                .send_checked(request, || self.ensure_live())
                .await?;
            let (status, body) = self
                .read_exchange_response(response, MAX_RESPONSE_BYTES)
                .await?;
            if !(200..300).contains(&status) {
                return Err(http_status());
            }
            let info = serde_json::from_slice(&body).map_err(|_| response_invalid())?;
            super::discovery::verify_service_info(&info, descriptor)?;
            if info.get("version").and_then(Value::as_str) != Some(descriptor.version.as_str()) {
                return Err(NativeError::new(
                    codes::OC_VERSION_MISMATCH,
                    "native service version changed",
                ));
            }
            Ok(WindowsWriteConnection {
                connection,
                revision: self.verified_revision.clone(),
                contract_sha256: String::new(),
                #[cfg(all(windows, test))]
                sealed: None,
            })
        };
        tokio::time::timeout(READ_TIMEOUT, verify)
            .await
            .map_err(|_| transport_timeout())?
    }

    /// 在已核验的业务连接上读取契约，避免使用其他连接的契约证明本次写入。
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) async fn prepare_windows_write_with_contract(
        &self,
        descriptor: &ServiceDescriptor,
    ) -> Result<(WindowsWriteConnection, Value), NativeError> {
        let mut prepared = self.prepare_windows_write(descriptor).await?;
        let read = async {
            let request = self
                .http
                .get(self.url_for("/openapi.json", &[]))
                .basic_auth(BASIC_USER, Some(&self.password))
                .header(reqwest::header::ACCEPT, "application/json")
                .build()
                .map_err(|_| invalid_endpoint())?;
            let response = prepared
                .connection
                .send_checked(request, || self.ensure_live())
                .await?;
            let (status, body) = self
                .read_exchange_response(response, MAX_RESPONSE_BYTES)
                .await?;
            if !(200..300).contains(&status) {
                return Err(http_status());
            }
            let contract: Value = serde_json::from_slice(&body).map_err(|_| response_invalid())?;
            if !contract.is_object() {
                return Err(response_invalid());
            }
            prepared.contract_sha256 = contract_sha256(&contract);
            self.ensure_live()?;
            Ok((prepared, contract))
        };
        tokio::time::timeout(READ_TIMEOUT, read)
            .await
            .map_err(|_| transport_timeout())?
    }

    /// 契约路径是 `{param}` 模板；计划里是具体路径。逐段匹配模板后才能确认
    /// 本次 method/path 确实属于已核验契约（不是拿任意具体路径硬塞）。
    #[cfg(any(windows, target_os = "macos"))]
    #[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
    pub(super) fn contract_declares(contract: &Value, method: &str, path: &str) -> bool {
        let Some(paths) = contract.get("paths").and_then(Value::as_object) else {
            return false;
        };
        let method = method.to_ascii_lowercase();
        let actual: Vec<&str> = path.trim_matches('/').split('/').collect();
        paths.iter().any(|(template, operations)| {
            if operations.get(&method).is_none() {
                return false;
            }
            let expected: Vec<&str> = template.trim_matches('/').split('/').collect();
            expected.len() == actual.len()
                && expected
                    .iter()
                    .zip(actual.iter())
                    .all(|(template, actual)| {
                        (template.starts_with('{') && template.ends_with('}') && !actual.is_empty())
                            || template == actual
                    })
        })
    }

    /// 准备一条**已封存**的写连接：连接读到的契约哈希必须与计划里的契约哈希一致，
    /// method/path 必须在契约声明内；计划封条把操作、method、path、原生范围、契约
    /// 哈希与序列化载荷绑定在一起，发送时只消费这份一次性计划。
    #[cfg(all(windows, test))]
    pub(super) async fn prepare_windows_write_with_plan(
        &self,
        descriptor: &ServiceDescriptor,
        plan: WindowsWritePlan,
    ) -> Result<WindowsWriteConnection, NativeError> {
        let (mut prepared, contract) = self.prepare_windows_write_with_contract(descriptor).await?;
        if contract_sha256(&contract) != plan.contract_sha256 {
            return Err(NativeError::new(
                codes::OC_VERSION_MISMATCH,
                "the native contract changed before the sealed write",
            ));
        }
        if !Self::contract_declares(&contract, plan.method.as_str(), &plan.path) {
            return Err(NativeError::new(
                codes::OC_COMMAND_UNSUPPORTED,
                "the sealed write is not part of the verified native contract",
            ));
        }
        prepared.sealed = Some((plan.clone(), plan.seal()));
        Ok(prepared)
    }

    #[cfg(all(windows, test))]
    pub(super) async fn write_once_prepared(
        &self,
        prepared: WindowsWriteConnection,
        path: &str,
        body: &Value,
    ) -> Result<NativeWriteReply, NativeError> {
        self.send_prepared_write(prepared, http::Method::POST, path, Some(body))
            .await
    }

    #[cfg(all(windows, test))]
    pub(super) async fn patch_once_prepared(
        &self,
        prepared: WindowsWriteConnection,
        path: &str,
        body: &Value,
    ) -> Result<NativeWriteReply, NativeError> {
        self.send_prepared_write(prepared, http::Method::PATCH, path, Some(body))
            .await
    }

    #[cfg(all(windows, test))]
    pub(super) async fn delete_once_prepared(
        &self,
        prepared: WindowsWriteConnection,
        path: &str,
    ) -> Result<NativeWriteReply, NativeError> {
        self.send_prepared_write(prepared, http::Method::DELETE, path, None)
            .await
    }

    #[cfg(all(windows, test))]
    async fn send_prepared_write(
        &self,
        prepared: WindowsWriteConnection,
        method: http::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<NativeWriteReply, NativeError> {
        self.send_prepared_write_checked(prepared, method, path, body, || Ok(()))
            .await
    }

    #[cfg(target_os = "macos")]
    pub(super) async fn create_and_retain_connection(
        &mut self,
        mut prepared: WindowsWriteConnection,
        body: &Value,
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<NativeWriteReply, NativeError> {
        let reply = self
            .write_on_prepared(
                &mut prepared,
                http::Method::POST,
                "/api/session",
                Some(body),
                check,
            )
            .await?;
        self.create_readback = Some(tokio::sync::Mutex::new(prepared.connection));
        Ok(reply)
    }

    #[cfg(all(windows, test))]
    async fn send_prepared_write_checked(
        &self,
        mut prepared: WindowsWriteConnection,
        method: http::Method,
        path: &str,
        body: Option<&Value>,
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<NativeWriteReply, NativeError> {
        self.write_on_prepared(&mut prepared, method, path, body, check)
            .await
    }

    #[cfg(any(target_os = "macos", all(windows, test)))]
    async fn write_on_prepared(
        &self,
        prepared: &mut WindowsWriteConnection,
        method: http::Method,
        path: &str,
        body: Option<&Value>,
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<NativeWriteReply, NativeError> {
        if !std::sync::Arc::ptr_eq(&prepared.revision, &self.verified_revision)
            || self.verified_peer != Some(prepared.connection.peer)
        {
            return Err(wrong_tcp_acceptor());
        }
        let request = self
            .write_request(method, path, body)?
            .build()
            .map_err(|_| invalid_endpoint())?;
        let exchange = async {
            let response = prepared
                .connection
                .send_checked(request, || {
                    self.ensure_live()?;
                    check()
                })
                .await?;
            self.read_exchange_response(response, MAX_RESPONSE_BYTES)
                .await
        };
        let (status, raw) = tokio::time::timeout(WRITE_TIMEOUT, exchange)
            .await
            .map_err(|_| transport_timeout())??;
        // 已出网后若凭据修订撤销，只能由账本按原动作核对，不能发布旧成功回执。
        self.ensure_live()?;
        Self::decode_write_reply(status, &raw)
    }

    /// 保留旧隔离用例的入口，但未封存连接不能补造计划。
    /// 当前无调用方（旧隔离用例已迁移至 seal_windows_action 路径）：保留入口待复用，局部 allow。
    #[cfg(all(windows, test))]
    #[allow(dead_code)]
    pub(super) async fn send_sealed_write_checked(
        &self,
        mut prepared: WindowsWriteConnection,
        _plan: WindowsWritePlan,
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<NativeWriteReply, NativeError> {
        let (effective, seal) = prepared.sealed.take().ok_or_else(unauthorized)?;
        if effective.seal() != seal {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the sealed write plan was modified after preparation",
            ));
        }
        self.send_prepared_write_checked(
            prepared,
            effective.method,
            &effective.path,
            effective.body.as_ref(),
            check,
        )
        .await
    }

    /// 只使用已经核实的 TCP 连接。不得经普通 read_json 另开连接补证。
    #[cfg(any(windows, target_os = "macos"))]
    async fn read_on_prepared(
        &self,
        prepared: &mut WindowsWriteConnection,
        path: &str,
        query: &[(String, String)],
    ) -> Result<Value, NativeError> {
        let get = self
            .http
            .get(self.url_for(validate_path(path)?, query))
            .basic_auth(BASIC_USER, Some(&self.password))
            .header(reqwest::header::ACCEPT, "application/json")
            .build()
            .map_err(|_| invalid_endpoint())?;
        let (status, bytes) = tokio::time::timeout(READ_TIMEOUT, async {
            let response = prepared
                .connection
                .send_checked(get, || self.ensure_live())
                .await?;
            self.read_exchange_response(response, MAX_RESPONSE_BYTES)
                .await
        })
        .await
        .map_err(|_| transport_timeout())??;
        if !(200..300).contains(&status) {
            return Err(http_status());
        }
        self.ensure_live()?;
        serde_json::from_slice(&bytes).map_err(|_| response_invalid())
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) async fn seal_windows_action(
        &self,
        mut prepared: WindowsWriteConnection,
        contract: &Value,
        mut intent: WindowsWriteIntent,
        location: &str,
        project_id: &str,
        observe_scope: impl FnOnce(&Value, bool),
    ) -> Result<SealedWindowsWrite, NativeError> {
        use super::projection::segment;
        if !std::sync::Arc::ptr_eq(&prepared.revision, &self.verified_revision)
            || self.verified_peer != Some(prepared.connection.peer)
            || intent.target.runtime != self.runtime
            || project_id.is_empty()
        {
            return Err(wrong_tcp_acceptor());
        }
        intent.validate()?;
        if prepared.contract_sha256 != intent.contract_sha256
            || prepared.contract_sha256 != contract_sha256(contract)
        {
            return Err(NativeError::new(
                codes::OC_VERSION_MISMATCH,
                "the native contract changed before dispatch",
            ));
        }
        let operations =
            super::contract::operation::evaluate_operation_contract(contract).operations;
        if !Self::contract_declares(contract, intent.method.as_str(), &intent.path)
            || !operations
                .get(&intent.operation)
                .is_some_and(|capability| capability.allowed)
        {
            return Err(NativeError::new(
                codes::OC_COMMAND_UNSUPPORTED,
                "the write is not in the verified contract",
            ));
        }
        let path = format!("/api/session/{}", segment(&intent.target.session_id)?);
        let payload = self.read_on_prepared(&mut prepared, &path, &[]).await?;
        let native = payload
            .get("data")
            .filter(|inner| inner.is_object())
            .unwrap_or(&payload);
        if native.get("id").and_then(Value::as_str) != Some(intent.target.session_id.as_str()) {
            return Err(NativeError::new(
                codes::OC_SESSION_MISMATCH,
                "the original native session did not match",
            ));
        }
        let directory = std::path::Path::new(location).canonicalize().ok();
        observe_scope(
            native,
            directory
                .as_ref()
                .is_some_and(|path| path != &intent.target.directory),
        );
        if native.get("projectID").and_then(Value::as_str) != Some(project_id)
            || native
                .pointer("/location/directory")
                .and_then(Value::as_str)
                != Some(location)
            || directory.as_ref() != Some(&intent.target.directory)
        {
            return Err(NativeError::new(
                codes::OC_DIRECTORY_MISMATCH,
                "the original native project scope did not match",
            ));
        }
        if intent.operation == super::types::NativeOperationId::PermissionAlways
            && !super::projection::permission_rules_from(&payload).1
        {
            return Err(NativeError::new(
                codes::OC_CONTRACT_MISSING,
                "native session permission rules are unknown",
            ));
        }
        self.ensure_live()?;
        let builder = self
            .http
            .request(
                intent.method.clone(),
                self.url_for(validate_path(&intent.path)?, &[]),
            )
            .basic_auth(BASIC_USER, Some(&self.password))
            .header(reqwest::header::ACCEPT, "application/json");
        let request = match intent.body.take() {
            Some(bytes) => builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(bytes),
            None => builder,
        }
        .build()
        .map_err(|_| invalid_endpoint())?;
        let pending_inbox = if intent.operation == super::types::NativeOperationId::Retract {
            Some(super::projection::InboxCheck::new(
                &payload,
                &intent.target.session_id,
                &operations,
            )?)
        } else {
            None
        };
        Ok(SealedWindowsWrite {
            pending_inbox,
            prepared,
            request,
            intent,
            _location: location.to_owned(),
            _project_id: project_id.to_owned(),
        })
    }

    /// 只允许复核已封存的同一 DELETE 对象。核对不通过时保留未核验标记，发送入口拒绝消费。
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) async fn verify_sealed_retract(
        &self,
        sealed: &mut SealedWindowsWrite,
        item_id: &str,
        revision: &str,
    ) -> Result<(), NativeError> {
        let check = sealed.pending_inbox.as_ref().ok_or_else(unauthorized)?;
        let target = &sealed.intent.target;
        if !std::sync::Arc::ptr_eq(&sealed.prepared.revision, &self.verified_revision)
            || self.verified_peer != Some(sealed.prepared.connection.peer)
            || sealed.intent.operation != super::types::NativeOperationId::Retract
            || sealed.intent.object_id.as_deref() != Some(item_id)
        {
            return Err(wrong_tcp_acceptor());
        }
        let path = format!(
            "/api/session/{}",
            super::projection::segment(&target.session_id)?
        );
        let page = if check.read_messages {
            Some(
                self.read_on_prepared(
                    &mut sealed.prepared,
                    &format!("{path}/message"),
                    &super::projection::InboxCheck::message_query(),
                )
                .await?,
            )
        } else {
            None
        };
        let inbox = self
            .read_on_prepared(&mut sealed.prepared, &format!("{path}/inbox"), &[])
            .await?;
        if check
            .current_revision(target, item_id, page, inbox)?
            .as_deref()
            != Some(revision)
        {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the native inbox item changed before dispatch",
            ));
        }
        sealed.pending_inbox = None;
        Ok(())
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) async fn send_sealed_action_checked(
        &self,
        sealed: SealedWindowsWrite,
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<NativeWriteReply, NativeError> {
        if sealed.pending_inbox.is_some() {
            return Err(unauthorized());
        }
        let SealedWindowsWrite {
            mut prepared,
            request,
            ..
        } = sealed;
        if !std::sync::Arc::ptr_eq(&prepared.revision, &self.verified_revision)
            || self.verified_peer != Some(prepared.connection.peer)
        {
            return Err(wrong_tcp_acceptor());
        }
        let (status, raw) = tokio::time::timeout(WRITE_TIMEOUT, async {
            let response = prepared
                .connection
                .send_checked(request, || {
                    self.ensure_live()?;
                    check()
                })
                .await?;
            self.read_exchange_response(response, MAX_RESPONSE_BYTES)
                .await
        })
        .await
        .map_err(|_| transport_timeout())??;
        self.ensure_live()?;
        Self::decode_write_reply(status, &raw)
    }

    /// 发出一次写调用并读完整应答：不重试、不跟随重定向、超限即停。
    async fn send_write(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<NativeWriteReply, NativeError> {
        let exchange =
            tokio::time::timeout(WRITE_TIMEOUT, self.exchange(request, MAX_RESPONSE_BYTES))
                .await
                .map_err(|_| transport_timeout())?;
        let (status, raw) = exchange?;
        Self::decode_write_reply(status, &raw)
    }

    fn decode_write_reply(status: u16, raw: &[u8]) -> Result<NativeWriteReply, NativeError> {
        let accepted = (200..300).contains(&status);
        let body = if raw.is_empty() {
            None
        } else {
            match serde_json::from_slice(raw) {
                Ok(value) => Some(value),
                // 2xx 的体解析不了就无法核对关联 id，必须失败；非 2xx 的体只作诊断。
                Err(_) if accepted => return Err(response_invalid()),
                Err(_) => None,
            }
        };
        Ok(NativeWriteReply { status, body })
    }

    /// 事件流：每个事件都以**产生它的代际**交给调用方；静默 60s 重连，取消即结束。
    ///
    /// 只输出 [`RuntimeKey`] 而不透传事件内容：本层只负责「有变化」的信号与代际归属，
    /// 内容一律由会话级只读端点补读。
    ///
    /// 结束语义：取消 → `Ok(())`；代际已作废 → `Err(OC_UNAUTHORIZED)`。
    pub async fn read_events(
        &self,
        mut cancel: watch::Receiver<bool>,
        tx: mpsc::Sender<RuntimeKey>,
    ) -> Result<(), NativeError> {
        self.ensure_live()?;
        // 建连时冻结代际：这条流上的每个事件都只可能标成这个代际。
        let generation = self.runtime.clone();
        loop {
            // 每一轮（含静默/断开后的**重连**）都必须重查作废守卫：作废后重新建连等于
            // 拿着旧凭据再打一次服务——同端口换了进程时，会每个静默预算再打一次，直到
            // 新服务回 401 才停。这里与入口、读、写保持同一失败语义：一律
            // `OC_UNAUTHORIZED`，由调用方安排只读重新发现，而不是在这里等待或重试。
            self.ensure_live()?;
            if *cancel.borrow() {
                return Ok(());
            }
            let url = self.url_for(EVENT_PATH, &[]);
            let request = self
                .http
                .get(url)
                .header(reqwest::header::ACCEPT, "text/event-stream")
                .basic_auth(BASIC_USER, Some(&self.password));
            let (response, _connection) = tokio::select! {
                _ = cancel.changed() => return Ok(()),
                result = tokio::time::timeout(SSE_CONNECT_TIMEOUT, self.send_request(request)) => {
                    result.map_err(|_| transport_timeout())??
                }
            };
            let status = response.status();
            if status == reqwest::StatusCode::UNAUTHORIZED {
                self.invalidate();
                return Err(unauthorized());
            }
            if !status.is_success() {
                return Err(http_status());
            }

            #[cfg(any(windows, target_os = "macos"))]
            if self.verified_peer.is_some() {
                // 断流重连即补读，不要求服务在新流上先送一条业务事件。
                let _ = tx.try_send(generation.clone());
            }
            match self.drain(response, &generation, &mut cancel, &tx).await {
                StreamEnd::Cancelled | StreamEnd::Stale => return Ok(()),
                StreamEnd::Closed => {
                    // 对端主动断开：稍等再连，避免忙等。
                    tokio::select! {
                        _ = cancel.changed() => return Ok(()),
                        _ = tokio::time::sleep(RECONNECT_DELAY) => {}
                    }
                }
                // 静默预算已用完：立即重连补读。
                StreamEnd::Idle => {}
            }
        }
    }

    /// 读一条已建立的事件流，直到取消、断开、静默超限或代际被作废。
    async fn drain(
        &self,
        mut response: reqwest::Response,
        generation: &RuntimeKey,
        cancel: &mut watch::Receiver<bool>,
        tx: &mpsc::Sender<RuntimeKey>,
    ) -> StreamEnd {
        let mut frames = SseFrames::default();
        loop {
            let chunk = tokio::select! {
                _ = cancel.changed() => return StreamEnd::Cancelled,
                result = tokio::time::timeout(SSE_IDLE_TIMEOUT, response.chunk()) => {
                    match result {
                        Ok(Ok(Some(chunk))) => chunk,
                        Ok(Ok(None)) => return StreamEnd::Closed,
                        Ok(Err(_)) => return StreamEnd::Closed,
                        Err(_) => return StreamEnd::Idle,
                    }
                }
            };
            for _ in 0..frames.push(&chunk) {
                // 共享流只触发刷新。其重放、重连及其它动作的帧不能签收本次撤回。
                frames.take_data();
                let Some(key) = self.admit_event(generation) else {
                    return StreamEnd::Stale;
                };
                tokio::select! {
                    _ = cancel.changed() => return StreamEnd::Cancelled,
                    result = tx.send(key) => {
                        if result.is_err() {
                            // 接收方已关闭：本层没有任何可做的了。
                            return StreamEnd::Cancelled;
                        }
                    }
                }
            }
        }
    }

    /// 代际守卫：只允许**建立这条流时所属代际**的事件通过，且只在连接未被作废时通过。
    /// 标签只能来自产生事件的代际本身；本层没有改标的能力。
    fn admit_event(&self, generation: &RuntimeKey) -> Option<RuntimeKey> {
        (generation == &self.runtime && !self.is_invalidated()).then(|| generation.clone())
    }

    /// 作废后立即失败，不再触碰网络。
    fn ensure_live(&self) -> Result<(), NativeError> {
        if self.is_invalidated() {
            Err(unauthorized())
        } else {
            Ok(())
        }
    }

    /// 全局 pending 集合读必须带 `location[directory]`（绝对目录）：缺 scope 时服务端
    /// 默认落 HOME 并返回空列表，而空列表在该状态下不是「无待处理请求」的证据。
    /// 所以这里在**发请求之前**就拒绝，绝不让 `Ok(empty)` 冒充成功。
    fn ensure_scope(path: &str, query: &[(String, String)]) -> Result<(), NativeError> {
        if !SCOPED_COLLECTION_PATHS.contains(&path) {
            return Ok(());
        }
        #[cfg(not(windows))]
        let scoped = query
            .iter()
            .any(|(key, value)| key == SCOPE_QUERY_KEY && value.starts_with('/'));
        #[cfg(windows)]
        let scoped = {
            use std::path::{Component, Path, Prefix};
            let mut values = query.iter().filter(|(key, _)| key == SCOPE_QUERY_KEY);
            let valid = values.next().is_some_and(|(_, value)| {
                let path = Path::new(value);
                value
                    .strip_prefix('/')
                    .is_some_and(|rest| !rest.starts_with(['/', '\\']))
                    || (path.is_absolute()
                        && matches!(path.components().next(), Some(Component::Prefix(prefix))
                            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
                                || (matches!(prefix.kind(), Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _))
                                    && value.starts_with(r"\\"))))
            });
            valid && values.next().is_none()
        };
        if scoped {
            Ok(())
        } else {
            Err(scope_missing())
        }
    }

    /// 用受控路径拼 URL：`set_path` 整体替换，不解析相对引用，`..`/`//` 无法逃逸。
    fn url_for(&self, path: &str, query: &[(String, String)]) -> reqwest::Url {
        let mut url = self.endpoint.clone();
        url.set_path(path);
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        url
    }

    /// 发出一次请求并读完整响应。不重试、不跟随重定向、超限即停。
    async fn exchange(
        &self,
        request: reqwest::RequestBuilder,
        max_bytes: usize,
    ) -> Result<(u16, Vec<u8>), NativeError> {
        let (response, _connection) = self.send_request(request).await?;
        self.read_exchange_response(response, max_bytes).await
    }

    async fn read_exchange_response(
        &self,
        response: reqwest::Response,
        max_bytes: usize,
    ) -> Result<(u16, Vec<u8>), NativeError> {
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            self.invalidate();
            return Err(unauthorized());
        }
        let body = read_body_capped(response, max_bytes).await?;
        Ok((status.as_u16(), body))
    }

    async fn send_request(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<(reqwest::Response, Option<AbortConnection>), NativeError> {
        #[cfg(target_os = "macos")]
        if let Some(connection) = &self.create_readback {
            let request = request.build().map_err(|_| invalid_endpoint())?;
            if request.method() != http::Method::GET {
                return Err(unauthorized());
            }
            let response = connection
                .lock()
                .await
                .send_checked(request, || self.ensure_live())
                .await?;
            return Ok((response, None));
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(peer) = self.verified_peer {
            return windows_send_read(peer, request, || self.ensure_live())
                .await
                .map(|(response, task)| (response, Some(task)));
        }
        if let Some(state) = &self.create_connector {
            let response = state.send(request, || self.ensure_live()).await?;
            return Ok((response, None));
        }
        let response = request.send().await.map_err(|_| transport_failed())?;
        Ok((response, None))
    }
}

#[cfg(any(windows, target_os = "macos"))]
struct AbortConnection(tokio::task::JoinHandle<Result<(), hyper::Error>>);
#[cfg(not(any(windows, target_os = "macos")))]
struct AbortConnection;

#[cfg(any(windows, target_os = "macos"))]
impl Drop for AbortConnection {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) struct WindowsWriteIntent {
    pub(super) operation: super::types::NativeOperationId,
    pub(super) target: super::types::NativeTarget,
    pub(super) object_id: Option<String>,
    pub(super) message_id: Option<String>,
    pub(super) method: http::Method,
    pub(super) path: String,
    pub(super) body: Option<Vec<u8>>,
    pub(super) body_sha256: Option<[u8; 32]>,
    pub(super) contract_sha256: String,
}

#[cfg(any(windows, target_os = "macos"))]
impl WindowsWriteIntent {
    fn validate(&self) -> Result<(), NativeError> {
        use super::projection::segment;
        use super::types::NativeOperationId as Op;
        use sha2::{Digest, Sha256};
        let digest: Option<[u8; 32]> = self.body.as_ref().map(|body| Sha256::digest(body).into());
        if digest != self.body_sha256 {
            return Err(response_invalid());
        }
        let sid = segment(&self.target.session_id)?;
        let object = || segment(self.object_id.as_deref().ok_or_else(path_invalid)?);
        let (method, suffix) = match self.operation {
            Op::Send if self.object_id.is_none() => (http::Method::POST, "/prompt".into()),
            Op::AnswerGroup => (http::Method::POST, format!("/form/{}/reply", object()?)),
            Op::PermissionOnce | Op::PermissionReject | Op::PermissionAlways => (
                http::Method::POST,
                format!("/permission/{}/reply", object()?),
            ),
            Op::Retract => (http::Method::DELETE, format!("/inbox/{}", object()?)),
            Op::PromoteInbox => (http::Method::PATCH, format!("/inbox/{}", object()?)),
            Op::StopSession if self.object_id.is_none() => {
                (http::Method::POST, "/interrupt".into())
            }
            Op::SetAgent if self.object_id.is_some() => (http::Method::POST, "/agent".into()),
            _ => return Err(path_invalid()),
        };
        if self.method != method || self.path != format!("/api/session/{sid}{suffix}") {
            return Err(path_invalid());
        }
        if method == http::Method::DELETE {
            return if self.body.is_none() && self.message_id.is_none() {
                Ok(())
            } else {
                Err(response_invalid())
            };
        }
        let body: Value =
            serde_json::from_slice(self.body.as_deref().ok_or_else(response_invalid)?)
                .map_err(|_| response_invalid())?;
        let valid = body.is_object()
            && match self.operation {
                Op::Send => {
                    self.message_id.as_deref().is_some_and(|id| {
                        !id.is_empty() && body.get("id").and_then(Value::as_str) == Some(id)
                    }) && body.get("text").and_then(Value::as_str).is_some()
                        && matches!(
                            body.get("delivery").and_then(Value::as_str),
                            Some("queue" | "steer")
                        )
                }
                Op::AnswerGroup => body.get("answer").is_some(),
                Op::PermissionOnce => body.get("decision").and_then(Value::as_str) == Some("once"),
                Op::PermissionAlways => {
                    body.get("decision").and_then(Value::as_str) == Some("always")
                }
                Op::PermissionReject => {
                    body.get("decision").and_then(Value::as_str) == Some("reject")
                }
                Op::PromoteInbox => body.get("delivery").and_then(Value::as_str) == Some("steer"),
                Op::StopSession => body.as_object().is_some_and(|body| body.is_empty()),
                Op::SetAgent => {
                    body.get("agent").and_then(Value::as_str) == self.object_id.as_deref()
                }
                _ => false,
            };
        if valid && (self.operation == Op::Send || self.message_id.is_none()) {
            Ok(())
        } else {
            Err(response_invalid())
        }
    }
}

/// 生产只消费本对象持有的连接和最终请求，不接受调用方替换请求内容。
#[cfg(any(windows, target_os = "macos"))]
pub(super) struct SealedWindowsWrite {
    pending_inbox: Option<super::projection::InboxCheck>,
    prepared: WindowsWriteConnection,
    request: reqwest::Request,
    intent: WindowsWriteIntent,
    _location: String,
    _project_id: String,
}

#[cfg(any(windows, target_os = "macos"))]
impl SealedWindowsWrite {
    pub(super) fn target(&self) -> &super::types::NativeTarget {
        &self.intent.target
    }

    pub(super) fn connection_open(&self) -> bool {
        !self.prepared.connection.sender.is_closed()
    }
}

#[cfg(all(windows, test))]
#[derive(Clone)]
pub(super) struct WindowsWritePlan {
    /// 逐操作词（与动作账本 `operation` 同源），用于封存后核对本次写属于哪个操作。
    pub(super) operation: String,
    pub(super) method: http::Method,
    pub(super) path: String,
    /// 原生范围（会话 + 归一目录）；跨窗/跨会话不得复用同一计划。
    pub(super) native_scope: String,
    /// 已序列化的业务载荷；发送前按字节哈希复核，不接受调用时替换。
    pub(super) body: Option<Value>,
    /// 本计划准备时核验的契约规范化 SHA-256。
    pub(super) contract_sha256: String,
}

#[cfg(all(windows, test))]
impl WindowsWritePlan {
    /// 计划封条：对操作、method、path、范围、契约哈希与序列化载荷一起做 SHA-256。
    fn seal(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(b"windows-write-plan-v1");
        hasher.update(self.operation.as_bytes());
        hasher.update(self.method.as_str().as_bytes());
        hasher.update(self.path.as_bytes());
        hasher.update(self.native_scope.as_bytes());
        hasher.update(self.contract_sha256.as_bytes());
        match &self.body {
            Some(body) => hasher.update(serde_json::to_vec(body).unwrap_or_default()),
            None => hasher.update(b"no-body"),
        }
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

/// 契约规范化哈希：同一份 OpenAPI JSON 的稳定字节摘要；用于把「本连接读到的
/// 契约」和「计划准备时核验的契约」绑定在一起。
pub(super) fn contract_sha256(contract: &Value) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut canonical = contract.clone();
    canonical.sort_all_objects();
    hasher.update(serde_json::to_vec(&canonical).unwrap_or_default());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) struct WindowsWriteConnection {
    connection: VerifiedHttpConnection,
    revision: std::sync::Arc<()>,
    /// 本连接读到的契约哈希（`prepare_windows_write_with_contract` 写入）。
    contract_sha256: String,
    /// `prepare_windows_write_with_plan` 封存的计划与封条；发送时只消费它。
    #[cfg(all(windows, test))]
    sealed: Option<(WindowsWritePlan, String)>,
}

/// 跨平台已核验 HTTP/1.1 连接。归属从实际 socket 两端取证，不从监听地址推定。
///
/// - Windows：`established_acceptor` + 原始 100 ns `FILETIME`；
/// - macOS：`macos_tcp_table::established_acceptor` + 微秒级 `PROC_PIDTBSDINFO`。
#[cfg(any(windows, target_os = "macos"))]
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS NativeClient 写链
pub(super) struct VerifiedHttpConnection {
    sender: hyper::client::conn::http1::SendRequest<reqwest::Body>,
    task: AbortConnection,
    local: std::net::SocketAddr,
    peer: super::peer_target::VerifiedPeer,
}

#[cfg(any(windows, target_os = "macos"))]
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS NativeClient 写链
impl VerifiedHttpConnection {
    pub(super) async fn connect(
        peer: super::peer_target::VerifiedPeer,
    ) -> Result<Self, NativeError> {
        let socket = tokio::net::TcpStream::connect(peer.address)
            .await
            .map_err(|_| transport_failed())?;
        let local = socket.local_addr().map_err(|_| transport_failed())?;
        if socket.peer_addr().map_err(|_| transport_failed())? != peer.address {
            return Err(wrong_tcp_acceptor());
        }
        #[cfg(target_os = "macos")]
        Self::verify_acceptor_macos_with_accept_wait(local, peer).await?;
        #[cfg(windows)]
        Self::verify_acceptor(local, peer)?;
        let (sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(socket))
                .await
                .map_err(|_| transport_failed())?;
        Ok(Self {
            sender,
            task: AbortConnection(tokio::spawn(connection)),
            local,
            peer,
        })
    }

    #[cfg(target_os = "macos")]
    async fn verify_acceptor_macos_with_accept_wait(
        local: std::net::SocketAddr,
        peer: super::peer_target::VerifiedPeer,
    ) -> Result<(), NativeError> {
        use super::macos_process::process_creation;
        use super::macos_tcp_table::established_acceptor;

        // macOS libproc 仅枚举已 accept() 进进程 FD 表的 socket；TCP 三次握手完成到服务端
        // 调用 accept() 之间存在短暂队列窗口。仅当微秒代际仍匹配且暂未见任何 acceptor FD 时
        // 做有限短等重试；代际失配或命中其他 PID 立即 fail-closed，零重试。
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(200);
        let mut backoff_ms = 2u64;
        loop {
            if process_creation(peer.pid) != Some(peer.creation) {
                return Err(wrong_tcp_acceptor());
            }
            match established_acceptor(local, peer.address) {
                Some(pid) if pid == peer.pid => {
                    return if process_creation(peer.pid) == Some(peer.creation) {
                        Ok(())
                    } else {
                        Err(wrong_tcp_acceptor())
                    };
                }
                Some(_) => return Err(wrong_tcp_acceptor()),
                None => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(wrong_tcp_acceptor());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms * 2).min(15);
                }
            }
        }
    }

    fn verify_acceptor(
        local: std::net::SocketAddr,
        peer: super::peer_target::VerifiedPeer,
    ) -> Result<(), NativeError> {
        use super::platform_target::{established_acceptor, process_creation};

        if process_creation(peer.pid) != Some(peer.creation)
            || established_acceptor(local, peer.address) != Some(peer.pid)
            || process_creation(peer.pid) != Some(peer.creation)
        {
            return Err(wrong_tcp_acceptor());
        }
        Ok(())
    }

    pub(super) async fn send_checked(
        &mut self,
        request: reqwest::Request,
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<reqwest::Response, NativeError> {
        let uri = request
            .url()
            .as_str()
            .parse::<http::Uri>()
            .map_err(|_| invalid_endpoint())?;
        let authority = uri
            .authority()
            .ok_or_else(invalid_endpoint)?
            .as_str()
            .to_owned();
        let mut request: http::Request<reqwest::Body> =
            request.try_into().map_err(|_| invalid_endpoint())?;
        *request.uri_mut() = uri
            .path_and_query()
            .ok_or_else(invalid_endpoint)?
            .as_str()
            .parse()
            .map_err(|_| invalid_endpoint())?;
        request.headers_mut().insert(
            http::header::HOST,
            authority.parse().map_err(|_| invalid_endpoint())?,
        );
        self.sender.ready().await.map_err(|_| transport_failed())?;
        // 最后一次确认与提交使用同一 sender。断线是错误，不重新建连。
        Self::verify_acceptor(self.local, self.peer).map_err(|_| transport_failed())?;
        check()?;
        let response = self
            .sender
            .send_request(request)
            .await
            .map_err(|_| transport_failed())?;
        Ok(response.map(reqwest::Body::wrap).into())
    }

    /// 返回本连接绑定的已核验服务对端。
    #[cfg(target_os = "macos")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn peer(&self) -> super::peer_target::VerifiedPeer {
        self.peer
    }

    /// 检查底层 HTTP/1.1 sender 是否仍处于开启状态（关闭后绝不重新建连）。
    #[cfg(target_os = "macos")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn is_open(&self) -> bool {
        !self.sender.is_closed()
    }

    /// 在同一封存连接上执行一次有界 JSON 请求（复用 `send_checked`、`read_body_capped` 与 401 判据）。
    #[cfg(target_os = "macos")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) async fn exchange_checked(
        &mut self,
        request: reqwest::Request,
        timeout: Duration,
        max_bytes: usize,
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<(u16, Vec<u8>), NativeError> {
        let exchange = async {
            let response = self.send_checked(request, check).await?;
            let status = response.status();
            if status == reqwest::StatusCode::UNAUTHORIZED {
                return Err(unauthorized());
            }
            let body = read_body_capped(response, max_bytes).await?;
            Ok((status.as_u16(), body))
        };
        tokio::time::timeout(timeout, exchange)
            .await
            .map_err(|_| transport_timeout())?
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn wrong_tcp_acceptor() -> NativeError {
    NativeError::new(
        codes::OC_GENERATION_MISMATCH,
        "native TCP acceptor did not match the verified generation",
    )
}

/// 已核验连接的原生只读：仅允许转发 GET，并在同一条连接上复核 acceptor。
#[cfg(any(windows, target_os = "macos"))]
async fn windows_send_read(
    peer: super::peer_target::VerifiedPeer,
    request: reqwest::RequestBuilder,
    check: impl FnOnce() -> Result<(), NativeError>,
) -> Result<(reqwest::Response, AbortConnection), NativeError> {
    let request = request.build().map_err(|_| invalid_endpoint())?;
    if request.method() != http::Method::GET {
        return Err(unauthorized());
    }
    let mut connection = VerifiedHttpConnection::connect(peer).await?;
    let response = connection.send_checked(request, check).await?;
    Ok((response, connection.task))
}

/// 一条事件流的结束原因。
enum StreamEnd {
    /// 调用方取消。
    Cancelled,
    /// 对端断开或读流出错：稍后重连。
    Closed,
    /// 静默预算用完：立即重连。
    Idle,
    /// 代际已作废：整条流正常结束，不再转发。
    Stale,
}

/// 响应体读取：先看声明长度，再按累计字节停下（分块响应也能在上限处失败）。
async fn read_body_capped(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, NativeError> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(response_too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| transport_failed())? {
        if body.len() + chunk.len() > max_bytes {
            return Err(response_too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// 受控路径校验：必须是 `/` 开头的绝对路径，且不含任何可以改写请求语义的字符。
pub(super) fn validate_path(path: &str) -> Result<&str, NativeError> {
    if !path.starts_with('/') || path.starts_with("//") {
        return Err(path_invalid());
    }
    if path
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err(path_invalid());
    }
    if path.contains("://") || path.contains('?') || path.contains('#') {
        return Err(path_invalid());
    }
    if path
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(path_invalid());
    }
    Ok(path)
}

/// 端点必须是「本机回环 + 根路径 + 无内嵌凭据」：Basic 头只允许发到这样的端点。
fn validate_endpoint(url: &reqwest::Url) -> Result<(), NativeError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid_endpoint());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid_endpoint());
    }
    if url.query().is_some() || url.fragment().is_some() || !matches!(url.path(), "" | "/") {
        return Err(invalid_endpoint());
    }
    let Some(host) = url.host_str() else {
        return Err(invalid_endpoint());
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let loopback = match bare.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => bare.eq_ignore_ascii_case("localhost"),
    };
    if loopback {
        Ok(())
    } else {
        Err(not_loopback())
    }
}

/// SSE 帧的最小解析：知道「这一帧是不是一个事件」，并**保留 `data:` 负载**。
///
/// 纯注释帧（`: keepalive`）只算心跳，不产生事件；`data:` 行按 SSE 规范以 `\n`
/// 拼接（多行 data 合成一个 JSON）。空行结束一帧；帧末尾没有空行就不算完整事件
/// （少推比错推安全）。负载只在动作专用流内解析，
/// 其余事件仍只按原逻辑发代际信号，内容不外泄、不缓存进任何投影。
///
/// `push` 一次可能跨越多帧，因此每个完成帧的负载按序进入 `pending` 队列；调用方
/// 每处理一个事件取一次 [`Self::take_data`]，二者一一对应（同 chunk 多事件不串帧）。
#[derive(Debug, Default)]
struct SseFrames {
    /// 当前帧是否已出现非注释行（= 这一帧要作为事件转发）。
    frame_has_event: bool,
    /// 当前行是否已有非 `\r` 字节。
    line_has_bytes: bool,
    /// 当前行是否是注释行（行首 `:`）。
    line_is_comment: bool,
    /// 当前行缓冲（整行；超上限后丢弃，防止无界内存）。
    line: Vec<u8>,
    /// 当前行已超出行缓冲上限：整行按「不可解析」处理，字节继续消耗到行尾。
    line_discarded: bool,
    /// 当前帧的 `data:` 负载（多行以 `\n` 拼接）。
    frame_data: Vec<u8>,
    /// 当前帧 `data:` 负载超预算：该帧负载按无负载处理（事件本身仍转发）。
    frame_data_over_budget: bool,
    /// 已完成事件的负载队列（与 `push` 返回的事件数一一对应）。
    pending: std::collections::VecDeque<Option<String>>,
}

impl SseFrames {
    /// 单帧 `data:` 负载上限（超过即丢弃该帧负载，仍按原逻辑转发事件）。
    const DATA_MAX: usize = 512 * 1024;
    /// 单行缓冲上限：`data:` 前缀 + 负载 + 少量余量。
    const LINE_MAX: usize = Self::DATA_MAX + 64;
    const DATA_PREFIX: &'static [u8] = b"data:";

    /// 喂入一段字节，返回其中**完整**事件的个数。
    fn push(&mut self, bytes: &[u8]) -> usize {
        let mut events = 0;
        for &byte in bytes {
            if byte == b'\n' {
                if self.line_has_bytes {
                    if !self.line_is_comment {
                        // 任意非注释行都让本帧成为事件（与既有语义一致）。
                        self.frame_has_event = true;
                        if !self.line_discarded && self.line.starts_with(Self::DATA_PREFIX) {
                            let rest = &self.line[Self::DATA_PREFIX.len()..];
                            let rest = rest.strip_prefix(b" ").unwrap_or(rest);
                            if !self.frame_data_over_budget {
                                if self.frame_data.len() + rest.len() + 1 > Self::DATA_MAX {
                                    self.frame_data_over_budget = true;
                                    self.frame_data.clear();
                                } else {
                                    if !self.frame_data.is_empty() {
                                        self.frame_data.push(b'\n');
                                    }
                                    self.frame_data.extend_from_slice(rest);
                                }
                            }
                        }
                    }
                } else if self.frame_has_event {
                    events += 1;
                    self.complete_frame();
                }
                self.line_is_comment = false;
                self.line_has_bytes = false;
                self.line.clear();
                self.line_discarded = false;
                continue;
            }
            if byte == b'\r' {
                continue;
            }
            if !self.line_has_bytes {
                self.line_is_comment = byte == b':';
            }
            self.line_has_bytes = true;
            if !self.line_discarded {
                if self.line.len() >= Self::LINE_MAX {
                    // 整帧负载作废：截掉超限行后剩余 data 仍可能拼成伪事件。
                    self.line_discarded = true;
                    self.line.clear();
                    self.frame_data_over_budget = true;
                    self.frame_data.clear();
                } else {
                    self.line.push(byte);
                }
            }
        }
        events
    }

    /// 空行结束一帧：本帧负载按序入队并重置帧状态。
    fn complete_frame(&mut self) {
        self.frame_has_event = false;
        let over = std::mem::take(&mut self.frame_data_over_budget);
        let data = std::mem::take(&mut self.frame_data);
        self.pending.push_back(if over || data.is_empty() {
            None
        } else {
            String::from_utf8(data).ok()
        });
    }

    /// 取走一个已完成事件的 `data:` 负载（与 `push` 返回的事件数一一对应）。
    fn take_data(&mut self) -> Option<String> {
        self.pending.pop_front().flatten()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    mod windows_write_transport_tests {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/services/opencode_native/windows_write_transport_tests.rs"
        ));
    }

    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use base64::Engine;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{mpsc, watch, Notify};

    use super::*;

    #[cfg(windows)]
    use crate::services::opencode_native::windows_target::{process_creation, VerifiedPeer};

    /// 测试专用凭据：任何错误文案/日志里出现即失败。
    const PASSWORD: &str = "s3cret-credential-value";
    const SERVICE_ID: &str = "87bd7e45-27bf-490d-bced-58d79c108910";
    const STARTED_AT_MS: i64 = 1_793_289_345_000;
    /// 作废后允许的重连窗口（足够覆盖一次 RECONNECT_DELAY + 建连）。
    const RECONNECT_WINDOW: Duration = Duration::from_secs(3);
    const SSE_HEAD: &str =
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: keep-alive\r\n\r\n";

    fn runtime_key(pid: u32, started_at_ms: i64) -> RuntimeKey {
        RuntimeKey {
            service_id: SERVICE_ID.to_string(),
            pid,
            started_at_ms,
        }
    }

    #[test]
    fn sse_cancelled_frame_records_exact_scope_evidence() {
        let mut frames = SseFrames::default();
        let frame = b"event: session.inbox.cancelled
data: {\"type\":\"session.inbox.cancelled\",\"properties\":{\"sessionID\":\"ses_1\",\"messageID\":\"msg_1\"}}

";
        assert_eq!(frames.push(frame), 1);
        let data = frames.take_data().expect("cancelled frame data");
        let event: serde_json::Value = serde_json::from_str(&data).expect("event json");
        assert_eq!(event["properties"]["messageID"], "msg_1");
        assert!(event.get("durable").is_none());
        // 旧形态可用于通知，缺少正式序号不能成为撤回证据。
        #[cfg(any(windows, target_os = "macos"))]
        assert!(!retract_receipt::cancelled(
            &event, "ses_1", "msg_1", None, 1
        ));
    }

    #[test]
    fn sse_chunk_with_two_frames_keeps_each_payload_separate() {
        let mut frames = SseFrames::default();
        let chunk = b"data: {\"type\":\"session.inbox.cancelled\",\"properties\":{\"sessionID\":\"ses_1\",\"messageID\":\"msg_a\"}}

data: {\"type\":\"session.inbox.cancelled\",\"properties\":{\"sessionID\":\"ses_1\",\"messageID\":\"msg_b\"}}

";
        assert_eq!(frames.push(chunk), 2);
        for expected in ["msg_a", "msg_b"] {
            let data = frames
                .take_data()
                .expect("each event must carry its own frame data");
            assert!(
                data.contains(expected),
                "frame payload was concatenated: {data}"
            );
            let event: serde_json::Value = serde_json::from_str(&data).expect("event json");
            assert_eq!(event["properties"]["messageID"], expected);
        }
    }

    #[test]
    fn sse_comment_keepalive_is_not_an_event() {
        let mut frames = SseFrames::default();
        assert_eq!(
            frames.push(
                b": heartbeat

"
            ),
            0
        );
        assert!(frames.take_data().is_none());
    }

    fn descriptor(port: u16, runtime: RuntimeKey) -> ServiceDescriptor {
        ServiceDescriptor {
            runtime,
            endpoint: reqwest::Url::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
            password: PASSWORD.to_string(),
            version: "2.0.22".to_string(),
            explicit: false,
        }
    }

    /// 一次性请求记录：断言方法、目标、凭据头与请求体都以此为准（不看返回值自证）。
    #[derive(Clone, Debug, Default)]
    struct Recorded {
        method: String,
        target: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Recorded {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        }
    }

    type RequestLog = Arc<Mutex<Vec<Recorded>>>;
    type Handler = Arc<
        dyn Fn(
                usize,
                Recorded,
                TcpStream,
                RequestLog,
            ) -> Pin<Box<dyn std::future::Future<Output = ()> + Send>>
            + Send
            + Sync,
    >;

    /// 手写回环假 peer：只解析请求头与声明长度的请求体，响应由每个用例自己写。
    ///
    /// 请求计数在**服务端**累加，因此「401 后仍只有一次 POST」「没有第二个请求到达」
    /// 这类断言证明的是线上真实发生的事，不是客户端的返回值自述。
    struct Peer {
        port: u16,
        requests: RequestLog,
        connections: Arc<AtomicUsize>,
    }

    impl Peer {
        async fn start<H, F>(handler: H) -> Self
        where
            H: Fn(usize, Recorded, TcpStream, RequestLog) -> F + Send + Sync + 'static,
            F: std::future::Future<Output = ()> + Send + 'static,
        {
            let listener = TcpListener::bind(("127.0.0.1", 0))
                .await
                .expect("bind peer");
            let port = listener.local_addr().expect("local addr").port();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let connections = Arc::new(AtomicUsize::new(0));
            let handler: Handler = Arc::new(move |index, recorded, stream, log| {
                Box::pin(handler(index, recorded, stream, log))
            });
            let recorded_sink = Arc::clone(&requests);
            let connection_sink = Arc::clone(&connections);
            tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let index = connection_sink.fetch_add(1, Ordering::SeqCst);
                    let Some(recorded) = read_request(&mut stream).await else {
                        continue;
                    };
                    recorded_sink.lock().unwrap().push(recorded.clone());
                    let handler = Arc::clone(&handler);
                    let log = Arc::clone(&recorded_sink);
                    tokio::spawn(async move { handler(index, recorded, stream, log).await });
                }
            });
            Self {
                port,
                requests,
                connections,
            }
        }

        fn count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }

        fn take(&self) -> Vec<Recorded> {
            self.requests.lock().unwrap().clone()
        }

        fn connections(&self) -> usize {
            self.connections.load(Ordering::SeqCst)
        }
    }

    fn head_end(buffer: &[u8]) -> Option<usize> {
        buffer.windows(4).position(|window| window == b"\r\n\r\n")
    }

    async fn read_request(stream: &mut TcpStream) -> Option<Recorded> {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            if let Some(end) = head_end(&buffer) {
                let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
                let mut lines = head.split("\r\n");
                let mut request_line = lines.next()?.split_whitespace();
                let method = request_line.next()?.to_string();
                let target = request_line.next()?.to_string();
                let mut headers = Vec::new();
                let mut declared = 0usize;
                for line in lines {
                    let (name, value) = line.split_once(':')?;
                    let name = name.trim().to_ascii_lowercase();
                    let value = value.trim().to_string();
                    if name == "content-length" {
                        declared = value.parse().ok()?;
                    }
                    headers.push((name, value));
                }
                let mut body = buffer[end + 4..].to_vec();
                while body.len() < declared {
                    let read = stream.read(&mut chunk).await.ok()?;
                    if read == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..read]);
                }
                body.truncate(declared);
                return Some(Recorded {
                    method,
                    target,
                    headers,
                    body,
                });
            }
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
    }

    async fn write_raw(stream: &mut TcpStream, raw: &str) {
        let _ = stream.write_all(raw.as_bytes()).await;
        let _ = stream.flush().await;
    }

    async fn write_json(stream: &mut TcpStream, status: &str, body: &str) {
        write_raw(
            stream,
            &format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        )
        .await;
    }

    /// 在一条 keep-alive 连接上持续应答：假 peer 也要能处理复用连接上的后续请求。
    async fn serve_json(stream: &mut TcpStream, log: &RequestLog, status: &str, body: &str) {
        write_json(stream, status, body).await;
        while let Some(request) = read_request(stream).await {
            log.lock().unwrap().push(request);
            write_json(stream, status, body).await;
        }
    }

    /// 客户端在用例结束前不会被回收：连接保持打开，任何重放/重连都会再次到达并计数。
    async fn hold_forever() {
        std::future::pending::<()>().await
    }

    fn native_client(peer: &Peer, runtime: RuntimeKey) -> NativeClient {
        NativeClient::new(descriptor(peer.port, runtime)).expect("loopback descriptor is accepted")
    }

    /// 夹具监听器就在本测试进程内，因此实际 accept 方的 PID 必须是 `std::process::id()`；
    /// creation 只能取真实进程启动戳，否则 G1 的代际核验会先失败。
    #[cfg(windows)]
    fn verified_peer_for(peer: &Peer, pid: u32, creation: u64) -> VerifiedPeer {
        VerifiedPeer {
            address: std::net::SocketAddr::from(([127, 0, 0, 1], peer.port)),
            pid,
            creation,
        }
    }

    /// 30s 长命真子进程：只用来提供「另一个存活 PID + 真实 creation」，
    /// 让假 peer 的 acceptor PID 核验必然失配（本进程的监听器不由该子进程 accept）。
    #[cfg(windows)]
    struct LiveSleeper(std::process::Child);

    #[cfg(windows)]
    impl LiveSleeper {
        fn start() -> Self {
            let ping = std::env::var_os("SystemRoot")
                .map(|root| {
                    std::path::PathBuf::from(root)
                        .join("System32")
                        .join("ping.exe")
                })
                .unwrap_or_else(|| std::path::PathBuf::from("ping.exe"));
            let child = std::process::Command::new(ping)
                .args(["-n", "30", "127.0.0.1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("起一个 30s 存活子进程用于 acceptor PID 失配");
            Self(child)
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    #[cfg(windows)]
    impl Drop for LiveSleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[tokio::test]
    async fn r3_display_f1_forbidden_before_body_budget_or_disconnect() {
        let mut observed = Vec::new();
        for (length, expected) in [
            (262145, codes::OC_RESPONSE_TOO_LARGE),
            (128, codes::OC_TRANSPORT_FAILED),
        ] {
            let peer = Peer::start(move |_, _, mut stream, _| async move {
                write_raw(&mut stream, &format!("HTTP/1.1 403 Forbidden\r\nContent-Length: {length}\r\nConnection: close\r\n\r\nshort")).await;
            }).await;
            let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));
            let path = "/api/session/ses_x/message";
            let ordinary = client
                .read_json_within(path, &[], 256 * 1024)
                .await
                .unwrap_err();
            assert_eq!(ordinary.code, expected);
            let result = client
                .read_json_within_statused(path, &[], 256 * 1024)
                .await;
            observed.push(result.map_err(|e| e.code));
            assert!(!client.is_invalidated());
            assert_eq!(peer.count(), 2);
        }
        assert_eq!(observed, [Ok((403, None)), Ok((403, None))]);
    }

    // 与历史恢复的 HTTP 集成路径同样由 blocking worker 消费 reqwest，
    // 服务和连接池的 idle 回收在 Tokio runtime 上调度。
    #[tokio::test]
    async fn r3_create_single_connection_waits_for_reused_sender() {
        let peer = Peer::start(|_, _, mut stream, log| async move {
            serve_json(&mut stream, &log, "200 OK", "{}").await;
        })
        .await;
        let port = peer.port;
        const ROUNDS: usize = 512;
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(async {
                for round in 0..ROUNDS {
                    let client = NativeClient::for_create(descriptor(
                        port,
                        runtime_key(60541, STARTED_AT_MS),
                    ))
                    .unwrap();
                    client
                        .read_json("/api/info", &[])
                        .await
                        .unwrap_or_else(|e| panic!("info {round}: {e:?}"));
                    assert_eq!(
                        client
                            .write_once("/api/session", &json!({}))
                            .await
                            .unwrap_or_else(|e| panic!("create {round}: {e:?}"))
                            .status,
                        200
                    );
                    client
                        .read_json("/api/session/ses_x", &[])
                        .await
                        .unwrap_or_else(|e| panic!("readback {round}: {e:?}"));
                }
            })
        })
        .await
        .unwrap();
        assert_eq!(
            peer.connections(),
            ROUNDS,
            "每轮三个请求必须共用一个实际 TCP 连接"
        );
        let requests = peer.take();
        assert_eq!(requests.len(), ROUNDS * 3);
        for round in requests.as_chunks::<3>().0 {
            assert_eq!(round[0].method, "GET");
            assert_eq!(round[0].target, "/api/info");
            assert_eq!(round[1].method, "POST");
            assert_eq!(round[1].target, "/api/session");
            assert_eq!(round[2].method, "GET");
            assert_eq!(round[2].target, "/api/session/ses_x");
        }
    }

    #[tokio::test]
    async fn r3_create_speculative_connector_cannot_beat_original_body_draining() {
        let first_headers = Arc::new(Notify::new());
        let release_body = Arc::new(Notify::new());
        let peer = Peer::start({
            let first_headers = first_headers.clone();
            let release_body = release_body.clone();
            move |_, _, mut stream, log| {
                let first_headers = first_headers.clone();
                let release_body = release_body.clone();
                async move {
                    // 先给有效响应头和部分正文，确定原 H1 sender 尚不能回到 idle pool。
                    write_raw(&mut stream, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{").await;
                    first_headers.notify_one();
                    release_body.notified().await;
                    write_raw(&mut stream, "}").await;
                    while let Some(request) = read_request(&mut stream).await {
                        log.lock().unwrap().push(request);
                        write_json(&mut stream, "200 OK", "{}").await;
                    }
                }
            }
        })
        .await;
        let client = Arc::new(
            NativeClient::for_create(descriptor(peer.port, runtime_key(60541, STARTED_AT_MS)))
                .unwrap(),
        );
        let first = tokio::spawn({
            let client = client.clone();
            async move { client.read_json("/api/info", &[]).await }
        });
        tokio::time::timeout(Duration::from_secs(2), first_headers.notified())
            .await
            .unwrap();
        let second = tokio::spawn({
            let client = client.clone();
            async move { client.read_json("/api/session/ses_x", &[]).await }
        });
        let state = client.create_connector.as_ref().unwrap();
        tokio::time::timeout(Duration::from_secs(2), state.speculative_started.notified())
            .await
            .expect("第二请求确须抵达 speculative connector");
        assert!(!first.is_finished() && !second.is_finished());
        assert_eq!(peer.connections(), 1);
        assert_eq!(peer.count(), 1);
        release_body.notify_one();
        assert_eq!(first.await.unwrap().unwrap(), json!({}));
        assert_eq!(second.await.unwrap().unwrap(), json!({}));
        assert_eq!(peer.connections(), 1, "只能复用原连接");
        assert_eq!(peer.count(), 2);
    }

    #[tokio::test]
    async fn r3_create_connection_close_cannot_send_on_a_new_socket() {
        let peer = Peer::start(|_, _, mut stream, _| async move {
            write_raw(
                &mut stream,
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\nConnection: x-fixture, CLOSE\r\n\r\n{}",
            )
            .await;
            hold_forever().await;
        })
        .await;
        let client =
            NativeClient::for_create(descriptor(peer.port, runtime_key(60541, STARTED_AT_MS)))
                .unwrap();
        assert_eq!(client.read_json("/api/info", &[]).await.unwrap(), json!({}));
        let error = client
            .write_once("/api/session", &json!({}))
            .await
            .unwrap_err();
        assert_eq!(error.code, codes::OC_TRANSPORT_FAILED);
        assert_eq!(peer.connections(), 1);
        assert_eq!(peer.count(), 1);
        assert_eq!(peer.take()[0].target, "/api/info");
    }

    #[tokio::test]
    async fn r3_create_cancel_or_timeout_after_network_entry_never_reconnects() {
        for timeout in [false, true] {
            let arrived = Arc::new(tokio::sync::Notify::new());
            let peer = Peer::start({
                let arrived = arrived.clone();
                move |_, _, stream, _| {
                    let arrived = arrived.clone();
                    async move {
                        // 保持真实 socket 打开但不答复。
                        arrived.notify_one();
                        hold_forever().await;
                        drop(stream);
                    }
                }
            })
            .await;
            let client =
                NativeClient::for_create(descriptor(peer.port, runtime_key(60541, STARTED_AT_MS)))
                    .unwrap();
            {
                let mut pending = std::pin::pin!(client.read_json("/api/info", &[]));
                tokio::time::timeout(Duration::from_secs(3), async {
                    tokio::select! {
                        value = &mut pending => panic!("info finished before fault: {value:?}"),
                        _ = arrived.notified() => {},
                    }
                })
                .await
                .unwrap();
                if timeout {
                    let error = pending.await.unwrap_err();
                    assert_eq!(error.code, codes::OC_TRANSPORT_TIMEOUT);
                }
                // 非 timeout 分支离开本作用域即取消实际读 future。
            }
            let error = tokio::time::timeout(
                Duration::from_secs(1),
                client.write_once("/api/session", &json!({})),
            )
            .await
            .expect("取消后应立即拒绝后续请求")
            .unwrap_err();
            assert_eq!(error.code, codes::OC_TRANSPORT_FAILED);
            assert_eq!(peer.connections(), 1);
            assert_eq!(peer.count(), 1);
        }
    }

    #[tokio::test]
    async fn r3_create_cancel_after_headers_never_reconnects_or_sends_post() {
        let headers = Arc::new(Notify::new());
        let peer = Peer::start({
            let headers = headers.clone();
            move |_, _, mut stream, _| {
                let headers = headers.clone();
                async move {
                    write_raw(&mut stream, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{").await;
                    headers.notify_one();
                    hold_forever().await;
                    drop(stream);
                }
            }
        })
        .await;
        let client = Arc::new(
            NativeClient::for_create(descriptor(peer.port, runtime_key(60541, STARTED_AT_MS)))
                .unwrap(),
        );
        let first = tokio::spawn({
            let client = client.clone();
            async move { client.read_json("/api/info", &[]).await }
        });
        tokio::time::timeout(Duration::from_secs(2), headers.notified())
            .await
            .unwrap();
        {
            // 服务确已送出 headers，取到头部请求门证明客户端也已消费 headers。
            let _headers_consumed = tokio::time::timeout(
                Duration::from_secs(2),
                client.create_connector.as_ref().unwrap().requests.lock(),
            )
            .await
            .unwrap();
            assert!(!first.is_finished(), "首个请求必须仍在等待未发送的正文");
        }
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let next = tokio::time::timeout(
            Duration::from_secs(1),
            client.write_once("/api/session", &json!({})),
        )
        .await;
        assert!(
            !matches!(next, Ok(Ok(_))),
            "未完成正文不能授权新的连接或 POST"
        );
        assert_eq!(peer.connections(), 1);
        assert_eq!(peer.count(), 1);
        assert_eq!(
            client
                .write_once("/api/session", &json!({}))
                .await
                .unwrap_err()
                .code,
            codes::OC_TRANSPORT_FAILED
        );
        assert_eq!(peer.connections(), 1);
        assert_eq!(peer.count(), 1);
    }

    #[tokio::test]
    async fn r3_create_first_connect_failure_never_reopens() {
        // 已 bind 未 listen 的真实端口不会被其它并行用例抢占，第一轮必无接收者。
        // OS 可以立即拒绝，也可以尚未完成连接即耗尽原读预算；两者均须保守拒绝。
        let bound = tokio::net::TcpSocket::new_v4().unwrap();
        bound.bind(([127, 0, 0, 1], 0).into()).unwrap();
        let port = bound.local_addr().unwrap().port();
        let client =
            NativeClient::for_create(descriptor(port, runtime_key(60541, STARTED_AT_MS))).unwrap();
        let first = tokio::time::timeout(
            READ_TIMEOUT + Duration::from_secs(2),
            client.read_json("/api/info", &[]),
        )
        .await
        .expect("首次读取必须在原读预算内收口")
        .expect_err("未 listen 的端口不能提供已核验响应");
        assert!(
            matches!(
                first.code.as_str(),
                codes::OC_TRANSPORT_FAILED | codes::OC_TRANSPORT_TIMEOUT
            ),
            "{first:?}"
        );
        let state = client.create_connector.as_ref().unwrap();
        assert!(state.connected.load(Ordering::SeqCst), "须真实消耗首连许可");
        assert!(state.closed.load(Ordering::SeqCst), "首连失败后须永久闭锁");
        assert!(
            state
                .completion
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|wait| wait.has_changed().is_err()),
            "首次失败/超时后必须释放本轮等待者"
        );

        let replacement = bound.listen(16).unwrap();
        let second = tokio::time::timeout(
            Duration::from_secs(2),
            client.write_once("/api/session", &json!({})),
        )
        .await
        .expect("首连失败后应直接拒绝新的 POST")
        .unwrap_err();
        assert_eq!(second.code, codes::OC_TRANSPORT_FAILED);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), replacement.accept())
                .await
                .is_err(),
            "原请求的迟到连接或后续请求的重连都不能抵达新监听器"
        );
        // 正对照：同一个保留端口确实已经开放，只有独立新 socket 才应到达。
        let (dial, accepted) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                TcpStream::connect(replacement.local_addr().unwrap()),
                replacement.accept()
            )
        })
        .await
        .unwrap();
        assert_eq!(accepted.unwrap().1, dial.unwrap().local_addr().unwrap());
    }

    /// 401 = 凭据代际消失：POST 只能发生一次，错误码必须是未授权，且连接作废。
    #[tokio::test]
    async fn unauthorized_write_is_never_replayed() {
        let peer = Peer::start(|_index, _request, mut stream, _log| async move {
            // 401 后关闭连接：任何重放都必须重新建连，从而被服务端计数抓到。
            write_raw(
                &mut stream,
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await;
            hold_forever().await;
        })
        .await;
        let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));

        let err = client
            .write_once(
                "/api/session/ses_x/prompt",
                &json!({ "id": "msg_a", "text": "hi" }),
            )
            .await
            .expect_err("401 必须失败");
        assert_eq!(err.code, codes::OC_UNAUTHORIZED);
        assert!(!err.message.contains(PASSWORD), "{}", err.message);

        // 服务端计数：重放会在这里变成 2。
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert_eq!(peer.count(), 1, "401 之后不得重放写请求");
        assert!(client.is_invalidated(), "401 必须作废本连接");

        // 作废后的任何调用都不再触碰网络：等待只读重新发现。
        let again = client
            .write_once("/api/session/ses_x/prompt", &json!({ "text": "hi" }))
            .await
            .expect_err("作废后写调用必须失败");
        assert_eq!(again.code, codes::OC_UNAUTHORIZED);
        assert_eq!(peer.count(), 1, "作废后不得再发请求");
    }

    /// 302 不得被跟随：凭据只允许发给已校验的回环端点，不能借重定向搬到别的端口。
    #[tokio::test]
    async fn redirect_does_not_forward_basic_auth() {
        let sink = Peer::start(|_index, _request, mut stream, _log| async move {
            write_json(&mut stream, "200 OK", "{\"leaked\":true}").await;
            hold_forever().await;
        })
        .await;
        let target = format!("http://127.0.0.1:{}/api/leak", sink.port);
        let redirect = Peer::start(move |_index, _request, mut stream, _log| {
            let target = target.clone();
            async move {
                write_raw(
                    &mut stream,
                    &format!(
                        "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\n\r\n"
                    ),
                )
                .await;
                hold_forever().await;
            }
        })
        .await;
        let client = native_client(&redirect, runtime_key(60541, STARTED_AT_MS));

        let reply = client
            .write_once("/api/session/ses_x/prompt", &json!({ "text": "hi" }))
            .await
            .expect("302 作为一次应答返回，而不是被跟随");
        assert_eq!(
            reply.status, 302,
            "客户端必须原样交出 302，不得跟随后返回 200"
        );
        assert_eq!(reply.body, None);

        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert_eq!(redirect.count(), 1);
        assert_eq!(sink.count(), 0, "重定向目标不得收到任何请求");
        let sent = redirect.take();
        assert!(
            sent[0].header("authorization").is_some(),
            "凭据只发给可信端点"
        );
    }

    /// 全局 pending 读必须带 `location[directory]`（任务 0 回填第 6 条）：缺 scope 时
    /// 服务端会默认落 HOME 并返回空列表，空列表在该状态下不是「无待处理请求」的证据。
    #[tokio::test]
    async fn unscoped_pending_read_is_not_empty_success() {
        let peer = Peer::start(|_index, _request, mut stream, log| async move {
            // 复用连接上还会来第二个请求：假 peer 必须继续应答，否则客户端会干等。
            serve_json(&mut stream, &log, "200 OK", "[]").await;
        })
        .await;
        let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));

        let err = client
            .read_json("/api/form", &[])
            .await
            .expect_err("缺 scope 的全局 pending 读不得报成空成功");
        assert_eq!(err.code, codes::OC_SCOPE_MISSING);
        assert_eq!(peer.count(), 0, "缺 scope 时连请求都不该发出去");

        // 裸 `location=` 任务 0 已证为 400，同样不算 scope。
        let bare = vec![("location".to_string(), "/tmp/project".to_string())];
        let err = client
            .read_json("/api/form", &bare)
            .await
            .expect_err("裸 location 不算 scope");
        assert_eq!(err.code, codes::OC_SCOPE_MISSING);
        // 相对目录会默认落 HOME，同样拒绝。
        let relative = vec![("location[directory]".to_string(), "project".to_string())];
        let err = client
            .read_json("/api/form", &relative)
            .await
            .expect_err("相对目录不算 scope");
        assert_eq!(err.code, codes::OC_SCOPE_MISSING);
        assert_eq!(peer.count(), 0);

        // 会话级端点不受这条约束。
        assert_eq!(
            client
                .read_json("/api/session/ses_a/form", &[])
                .await
                .unwrap(),
            json!([])
        );
        // 带 scope 的全局读可以正常拿到空列表，且 deepObject 参数按原样编码。
        let scoped = vec![(
            "location[directory]".to_string(),
            "/tmp/project".to_string(),
        )];
        assert_eq!(
            client.read_json("/api/form", &scoped).await.unwrap(),
            json!([])
        );
        assert_eq!(peer.count(), 2);
        let recorded = peer.take();
        assert!(
            recorded[1]
                .target
                .contains("location%5Bdirectory%5D=%2Ftmp%2Fproject"),
            "deepObject 参数编码不对：{}",
            recorded[1].target
        );
    }

    /// Windows 上经目标核验的目录是盘符绝对路径（`canonicalize` 在 Windows 带 `\\?\` 前缀）。
    /// `ensure_scope` 必须接受这类路径并保留原拼写，同时仍拒绝盘符相对（`C:foo`）
    /// 与无盘符根路径（`\foo`）；既有 `/` 开头的 Unix 语义不得被 Windows 支持改掉。
    #[cfg(windows)]
    #[test]
    fn windows_scope_accepts_drive_rooted_location_and_keeps_legacy_root() {
        let scoped = |value: &str| vec![("location[directory]".to_string(), value.to_string())];
        let endpoints = ["/api/form", "/api/permission/request"];

        // 两种原生写法都是盘符绝对路径：`C:/...` 与 `C:\...`，大小写与空格不得被改写。
        for path in [
            "C:/Program Files/Tuvis MixedCase Project",
            r"C:\Program Files\Tuvis MixedCase Project",
        ] {
            for endpoint in endpoints {
                NativeClient::ensure_scope(endpoint, &scoped(path)).unwrap_or_else(|err| {
                    panic!("{path:?} 是盘符绝对路径，{endpoint} 必须接受：{err:?}")
                });
            }
        }

        // 目录核验返回的是 canonicalize 后的真实路径；Windows 上带 `\\?\` 前缀。
        let tmp = tempfile::tempdir().expect("tempdir");
        let project = tmp.path().join("Tuvis MixedCase Project");
        std::fs::create_dir(&project).expect("create project");
        let verified = project
            .canonicalize()
            .expect("canonicalize project")
            .to_string_lossy()
            .into_owned();
        assert!(
            verified.contains("Tuvis MixedCase Project"),
            "样本必须保留空格与大小写：{verified}"
        );
        for endpoint in endpoints {
            NativeClient::ensure_scope(endpoint, &scoped(&verified)).unwrap_or_else(|err| {
                panic!("经核验的盘符路径 {verified:?} 必须被 {endpoint} 接受：{err:?}")
            });
        }

        // 盘符相对、无盘符根路径与裸盘符都不是可信作用域。
        for path in [
            r"C:Program Files\Tuvis",
            r"\Program Files\Tuvis",
            r"/\server\share\Tuvis",
            "//server/share/Tuvis",
            "C:",
            r"\",
        ] {
            for endpoint in endpoints {
                let err = NativeClient::ensure_scope(endpoint, &scoped(path))
                    .expect_err("非绝对 Windows 路径不得作为作用域");
                assert_eq!(err.code, codes::OC_SCOPE_MISSING, "path={path:?}");
            }
        }

        // 现有跨平台用例守 `/` 前缀；这里再钉住两个 scoped 端点都不因 Windows 支持而收紧。
        for endpoint in endpoints {
            NativeClient::ensure_scope(endpoint, &scoped("/tmp/project"))
                .expect("既有 `/` 开头作用域语义不得被改动");
        }
    }

    /// Windows scoped 读必须把经核验的盘符目录按原拼写放进 `location[directory]`
    /// deepObject：大小写、空格、分隔符一个字节都不能丢（假 peer 记录线上请求目标）。
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_scoped_read_query_preserves_verified_location_spelling() {
        let peer = Peer::start(|_index, _request, mut stream, log| async move {
            serve_json(&mut stream, &log, "200 OK", "{}").await;
        })
        .await;
        let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));

        let tmp = tempfile::tempdir().expect("tempdir");
        let project = tmp.path().join("Tuvis MixedCase Project");
        std::fs::create_dir(&project).expect("create project");
        let verified = project
            .canonicalize()
            .expect("canonicalize project")
            .to_string_lossy()
            .into_owned();
        assert!(
            verified.contains("Tuvis MixedCase Project"),
            "样本必须保留空格与大小写：{verified}"
        );

        for endpoint in ["/api/form", "/api/permission/request"] {
            let value = client
                .read_json(
                    endpoint,
                    &[("location[directory]".to_string(), verified.clone())],
                )
                .await
                .unwrap_or_else(|err| panic!("{endpoint} 的经核验盘符作用域读取必须成功：{err:?}"));
            assert_eq!(value, json!({}), "endpoint={endpoint}");

            let recorded = peer.take();
            let request = recorded.last().expect("请求必须到达假 peer");
            assert_eq!(request.method, "GET");
            let url =
                reqwest::Url::parse(&format!("http://127.0.0.1:{}{}", peer.port, request.target))
                    .expect("请求目标必须可解析");
            assert_eq!(url.path(), endpoint, "受控路径不得被改写");
            let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
            assert_eq!(
                pairs,
                vec![("location[directory]".to_string(), verified.clone())],
                "作用域必须按核验后的原拼写编码：{}",
                request.target
            );
        }

        assert_eq!(peer.take().len(), 2, "两个 scoped 端点各一次，不得重试");
    }

    /// G1 正向：Windows 只读必须先核验实际 accept 方的 PID 与进程代际，再发 Basic。
    /// 夹具监听器位于本测试进程，故用 `std::process::id()` 与真实 creation 做对照：
    /// 读取成功、只建一条连接（核验与请求共用同一 socket）、GET 恰好一次且带 Basic 头。
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_verified_acceptor_read_succeeds_and_authenticates_once() {
        let peer = Peer::start(|_index, _request, mut stream, log| async move {
            serve_json(&mut stream, &log, "200 OK", "{\"ok\":true}").await;
        })
        .await;

        let pid = std::process::id();
        let creation = process_creation(pid).expect("测试进程必须可读 creation stamp");
        let client = NativeClient::new_windows_at(
            descriptor(peer.port, runtime_key(pid, STARTED_AT_MS)),
            verified_peer_for(&peer, pid, creation),
        )
        .expect("同端点、同 PID、真实代际必须构造成功");

        assert_eq!(
            client
                .read_json("/api/info", &[])
                .await
                .expect("核验后的读必须成功"),
            json!({ "ok": true })
        );

        assert_eq!(
            peer.connections(),
            1,
            "核验与请求必须共用同一条连接，不得二次建连"
        );
        let recorded = peer.take();
        assert_eq!(recorded.len(), 1, "核验后的读只允许一次 HTTP 请求");
        assert_eq!(recorded[0].method, "GET");
        assert_eq!(recorded[0].target, "/api/info");
        let authorization = recorded[0]
            .header("authorization")
            .expect("请求必须带 Basic 头");
        let encoded = authorization.strip_prefix("Basic ").expect("必须是 Basic");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("base64");
        assert_eq!(decoded, format!("opencode:{PASSWORD}").into_bytes());
    }

    /// 建连尚未完成时撤权，恢复轮询后不能把旧凭据发给服务端。
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_read_revoked_during_connect_sends_no_get() {
        use std::future::{poll_fn, Future};
        use std::task::Poll;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let pid = std::process::id();
        let client = NativeClient::new_windows_at(
            descriptor(address.port(), runtime_key(pid, STARTED_AT_MS)),
            VerifiedPeer {
                address,
                pid,
                creation: process_creation(pid).expect("测试进程必须可读 creation stamp"),
            },
        )
        .unwrap();
        let mut read = Box::pin(client.read_json("/api/info", &[]));
        poll_fn(|cx| {
            assert!(read.as_mut().poll(cx).is_pending(), "请求必须停在建连期间");
            Poll::Ready(())
        })
        .await;

        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .expect("客户端必须开始建连")
            .unwrap();
        client.invalidate();
        let server = tokio::spawn(async move {
            let mut bytes = [0u8; 1024];
            tokio::time::timeout(Duration::from_secs(5), stream.read(&mut bytes)).await
        });
        let result = tokio::time::timeout(Duration::from_secs(5), &mut read)
            .await
            .expect("撤权后读取必须结束");
        assert!(result.is_err(), "撤权后的读取必须失败");
        drop(read);
        let received = server
            .await
            .unwrap()
            .expect("服务端必须观察到连接关闭")
            .unwrap();
        assert_eq!(received, 0, "撤权后不得发送 GET 或凭据");
    }

    /// G1 负向：creation stamp 不符必须在任何 HTTP 字节之前拒绝。
    /// `Peer::count()` 只在解析出完整请求头后累加，故 `count == 0` 证明 Basic 头没有上线；
    /// `OC_GENERATION_MISMATCH` 同时证明 TCP connect 已成功（守卫在 connect 之后）。
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_stale_creation_is_rejected_before_http_and_basic_auth() {
        let peer = Peer::start(|_index, _request, mut stream, _log| async move {
            write_json(&mut stream, "200 OK", "{}").await;
            hold_forever().await;
        })
        .await;

        let pid = std::process::id();
        let creation = process_creation(pid).expect("测试进程必须可读 creation stamp");
        let client = NativeClient::new_windows_at(
            descriptor(peer.port, runtime_key(pid, STARTED_AT_MS)),
            verified_peer_for(&peer, pid, creation ^ 1),
        )
        .expect("构造阶段只校验端点/PID，代际必须留到连接后核验");

        let err = client
            .read_json("/api/info", &[])
            .await
            .expect_err("过期 creation 必须拒绝");
        assert_eq!(err.code, codes::OC_GENERATION_MISMATCH);
        assert!(!err.message.contains(PASSWORD), "{}", err.message);

        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert_eq!(peer.count(), 0, "代际不符不得发出 HTTP 请求");
        assert!(peer.take().is_empty());
    }

    /// G1 核心负向：PID 与 creation 都真实有效，但实际 accept 连接的是本测试进程，
    /// 不是登记的服务 PID——必须在 Basic 头之前以代际失配拒绝。
    /// 子进程只提供「另一个存活 PID」，假 peer 仍由本进程监听，因此 acceptor 核验必然
    /// 读到不匹配的 PID。`Peer::count()` 只在完整请求头解析后累加，0 即线上无 HTTP。
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_acceptor_pid_mismatch_is_rejected_before_http_and_basic_auth() {
        let peer = Peer::start(|_index, _request, mut stream, _log| async move {
            write_json(&mut stream, "200 OK", "{}").await;
            hold_forever().await;
        })
        .await;
        let sleeper = LiveSleeper::start();
        let sleeper_pid = sleeper.pid();
        let creation = process_creation(sleeper_pid).expect("子进程必须可读 creation stamp");

        let client = NativeClient::new_windows_at(
            descriptor(peer.port, runtime_key(sleeper_pid, STARTED_AT_MS)),
            verified_peer_for(&peer, sleeper_pid, creation),
        )
        .expect("端点、PID 与代际都能对上，构造必须放行");

        let err = client
            .read_json("/api/info", &[])
            .await
            .expect_err("实际 acceptor PID 不符必须拒绝");
        assert_eq!(err.code, codes::OC_GENERATION_MISMATCH);
        assert!(!err.message.contains(PASSWORD), "{}", err.message);

        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert_eq!(peer.count(), 0, "acceptor 失配不得发出 HTTP 请求");
        assert!(peer.take().is_empty());
        drop(sleeper);
    }

    /// 同一端点遇到不同服务 PID 时必须在构造阶段 fail-closed：descriptor 的 runtime PID
    /// 与核验 peer 的 PID 不一致，连 TCP 都不建立，更不会发 Basic 头。
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_verified_peer_rejects_different_server_pid_at_same_endpoint() {
        let peer = Peer::start(|_index, _request, mut stream, _log| async move {
            write_json(&mut stream, "200 OK", "{}").await;
            hold_forever().await;
        })
        .await;

        let pid = std::process::id();
        let creation = process_creation(pid).expect("测试进程必须可读 creation stamp");
        let err = NativeClient::new_windows_at(
            descriptor(peer.port, runtime_key(pid.wrapping_add(1), STARTED_AT_MS)),
            verified_peer_for(&peer, pid, creation),
        )
        .expect_err("同端点但服务 PID 不一致必须拒绝");

        assert_eq!(err.code, codes::OC_ENDPOINT_INVALID);
        assert!(!err.message.contains(PASSWORD), "{}", err.message);
        assert_eq!(peer.connections(), 0, "构造阶段不得建立连接");
        assert_eq!(peer.count(), 0);
    }

    /// G1 SSE：事件流现在也复用已核验的 socket，不能退回 reqwest 直连。
    /// 正向证明 `GET /api/event` 落在同一条核验连接上并能持续读到事件，Basic 只出现一次。
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_verified_acceptor_event_stream_reuses_checked_socket() {
        let peer = Peer::start(|_index, _request, mut stream, _log| async move {
            write_raw(&mut stream, SSE_HEAD).await;
            write_raw(&mut stream, "data: {\"n\":1}\n\n").await;
            hold_forever().await;
        })
        .await;

        let pid = std::process::id();
        let creation = process_creation(pid).expect("测试进程必须可读 creation stamp");
        let client = Arc::new(
            NativeClient::new_windows_at(
                descriptor(peer.port, runtime_key(pid, STARTED_AT_MS)),
                verified_peer_for(&peer, pid, creation),
            )
            .expect("同端点、同 PID、真实代际必须构造成功"),
        );
        let (cancel, cancel_rx) = watch::channel(false);
        let (tx, mut rx) = mpsc::channel(8);
        let handle = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.read_events(cancel_rx, tx).await })
        };

        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("核验后的 SSE 必须及时建连并送出代际")
            .expect("事件流必须产出事件");
        assert_eq!(event, runtime_key(pid, STARTED_AT_MS));

        let recorded = peer.take();
        assert_eq!(recorded.len(), 1, "事件流只允许一次 GET");
        assert_eq!(recorded[0].method, "GET");
        assert_eq!(recorded[0].target, "/api/event");
        assert_eq!(recorded[0].header("accept"), Some("text/event-stream"));
        let authorization = recorded[0]
            .header("authorization")
            .expect("事件流必须带 Basic 头");
        let encoded = authorization.strip_prefix("Basic ").expect("必须是 Basic");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("base64");
        assert_eq!(decoded, format!("opencode:{PASSWORD}").into_bytes());
        assert_eq!(
            peer.connections(),
            1,
            "核验与事件流必须共用同一条连接，不得二次建连"
        );

        cancel.send(true).expect("cancel");
        let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("取消必须及时结束")
            .expect("join");
        assert!(outcome.is_ok());
    }

    /// G1 SSE 负向：creation 不符时事件流同样不得发出 HTTP（更不得带 Basic）。
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_stale_creation_event_stream_fails_before_http_and_basic_auth() {
        let peer = Peer::start(|_index, _request, mut stream, _log| async move {
            write_raw(&mut stream, SSE_HEAD).await;
            hold_forever().await;
        })
        .await;

        let pid = std::process::id();
        let creation = process_creation(pid).expect("测试进程必须可读 creation stamp");
        let client = NativeClient::new_windows_at(
            descriptor(peer.port, runtime_key(pid, STARTED_AT_MS)),
            verified_peer_for(&peer, pid, creation ^ 1),
        )
        .expect("构造阶段只校验端点/PID，代际必须留到连接后核验");
        let (_cancel, cancel_rx) = watch::channel(false);
        let (tx, _rx) = mpsc::channel(8);

        let err = client
            .read_events(cancel_rx, tx)
            .await
            .expect_err("过期 creation 的事件流必须拒绝");
        assert_eq!(err.code, codes::OC_GENERATION_MISMATCH);
        assert!(!err.message.contains(PASSWORD), "{}", err.message);

        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert_eq!(peer.count(), 0, "代际不符不得发出 SSE HTTP 请求");
        assert!(peer.take().is_empty());
    }

    /// Ruling F2：任务 3 还没有 view/发布层，本用例只证计划要的那件事——
    /// 旧代际产生的事件带着**自己的** `RuntimeKey`，并在到达调用方之前被代际守卫丢弃；
    /// 传输层没有把陈旧事件标成当前代际的能力。
    #[tokio::test]
    async fn old_runtime_event_cannot_publish_new_view() {
        let release = Arc::new(Notify::new());
        let gate = Arc::clone(&release);
        let peer = Peer::start(move |_index, _request, mut stream, _log| {
            let gate = Arc::clone(&gate);
            async move {
                write_raw(&mut stream, SSE_HEAD).await;
                write_raw(&mut stream, "event: session.updated\ndata: {\"n\":1}\n\n").await;
                gate.notified().await;
                write_raw(&mut stream, "event: session.updated\ndata: {\"n\":2}\n\n").await;
                hold_forever().await;
            }
        })
        .await;

        let old_runtime = runtime_key(60541, STARTED_AT_MS);
        let new_runtime = runtime_key(69541, STARTED_AT_MS + 60_000);
        let old = Arc::new(native_client(&peer, old_runtime.clone()));
        let current = native_client(&peer, new_runtime.clone());

        let (_cancel, cancel_rx) = watch::channel(false);
        let (tx, mut rx) = mpsc::channel(8);
        let handle = {
            let old = Arc::clone(&old);
            tokio::spawn(async move { old.read_events(cancel_rx, tx).await })
        };

        let first = rx.recv().await.expect("首个事件");
        assert_eq!(first, old_runtime, "事件必须带产生它的代际");
        assert_ne!(first, *current.runtime(), "旧代际不得与当前代际混同");

        // 调用方重新发现到新代际：旧连接作废，它的事件不得再到达调用方。
        old.invalidate();
        release.notify_one();
        assert_eq!(
            rx.recv().await,
            None,
            "陈旧代际的事件必须被守卫丢弃，不能改标成当前代际"
        );
        assert!(handle.await.expect("join").is_ok(), "作废是正常结束");
        assert_eq!(*current.runtime(), new_runtime);
    }

    /// 慢响应必须按读预算失败，而不是无限等；读也不重试。
    #[tokio::test(start_paused = true)]
    async fn slow_read_is_bounded_by_read_budget() {
        let peer = Peer::start(|_index, _request, _stream, _log| async move {
            hold_forever().await;
        })
        .await;
        let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));

        let started = tokio::time::Instant::now();
        let err = client
            .read_json("/api/info", &[])
            .await
            .expect_err("慢响应必须超时");
        let elapsed = started.elapsed();
        assert_eq!(err.code, codes::OC_TRANSPORT_TIMEOUT);
        assert!(elapsed >= READ_TIMEOUT, "读预算不得短于 {READ_TIMEOUT:?}");
        assert!(
            elapsed < WRITE_TIMEOUT,
            "读调用用的是读预算而不是写预算：{elapsed:?}"
        );
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(
            peer.connections() <= 1,
            "读超时不得重试：{} 次连接",
            peer.connections()
        );
    }

    /// 写超时即失败且永不重试：此时服务端是否已收到不可知，重试会制造重复。
    #[tokio::test(start_paused = true)]
    async fn slow_write_is_bounded_and_never_retried() {
        let peer = Peer::start(|_index, _request, _stream, _log| async move {
            hold_forever().await;
        })
        .await;
        let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));

        let started = tokio::time::Instant::now();
        let err = client
            .write_once("/api/session/ses_x/prompt", &json!({ "text": "hi" }))
            .await
            .expect_err("慢写必须超时");
        let elapsed = started.elapsed();
        assert_eq!(err.code, codes::OC_TRANSPORT_TIMEOUT);
        assert!(elapsed >= WRITE_TIMEOUT, "写预算不得短于 {WRITE_TIMEOUT:?}");
        assert!(elapsed < WRITE_TIMEOUT * 2, "写预算不得被放大：{elapsed:?}");
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(
            peer.connections() <= 1,
            "写超时不得重试：{} 次连接",
            peer.connections()
        );
    }

    /// R3：整包预算必须是 32 MiB——声明长度与分块（无 Content-Length）两条路径一致；
    /// 超限在读完之前就拒绝，不能先把整个体收进内存再说。
    #[tokio::test]
    async fn response_budget_is_32_mib() {
        assert_eq!(
            MAX_RESPONSE_BYTES,
            32 * 1024 * 1024,
            "R3：原生响应整包上限 32 MiB（4 MiB 会截断合法附件消息）"
        );
        let declared = Peer::start(|_index, _request, mut stream, _log| async move {
            write_raw(
                &mut stream,
                &format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    MAX_RESPONSE_BYTES + 1
                ),
            )
            .await;
            hold_forever().await;
        })
        .await;
        let client = native_client(&declared, runtime_key(60541, STARTED_AT_MS));
        let err = client
            .read_json("/api/info", &[])
            .await
            .expect_err("声明超限必须拒绝");
        assert_eq!(err.code, codes::OC_RESPONSE_TOO_LARGE);

        let streamed = Peer::start(|_index, _request, mut stream, _log| async move {
            write_raw(
                &mut stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .await;
            let block = vec![b'x'; 64 * 1024];
            let mut remaining = MAX_RESPONSE_BYTES + 1;
            while remaining > 0 {
                let size = remaining.min(block.len());
                let head = format!("{size:x}\r\n");
                if stream.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                if stream.write_all(&block[..size]).await.is_err() {
                    return;
                }
                if stream.write_all(b"\r\n").await.is_err() {
                    return;
                }
                remaining -= size;
            }
            let _ = stream.write_all(b"0\r\n\r\n").await;
            hold_forever().await;
        })
        .await;
        let client = native_client(&streamed, runtime_key(60541, STARTED_AT_MS));
        let err = client
            .read_json("/api/info", &[])
            .await
            .expect_err("分块超限必须拒绝");
        assert_eq!(err.code, codes::OC_RESPONSE_TOO_LARGE);
    }

    /// 构造恰好 `len` 字节的合法 JSON 体（`{"pad":"..."}`）：预算边界要能按字节断言。
    fn json_body_of_len(len: usize) -> String {
        let (prefix, suffix) = ("{\"pad\":\"", "\"}");
        assert!(
            len >= prefix.len() + suffix.len(),
            "预算太小造不出合法 JSON"
        );
        format!(
            "{prefix}{}{suffix}",
            "x".repeat(len - prefix.len() - suffix.len())
        )
    }

    /// 声明 Content-Length 的假 peer：固定回一个 JSON 体后保持连接。
    async fn declared_peer(body: String) -> Peer {
        Peer::start(move |_index, _request, mut stream, _log| {
            let body = body.clone();
            async move {
                write_json(&mut stream, "200 OK", &body).await;
                hold_forever().await;
            }
        })
        .await
    }

    /// 分块（无 Content-Length）的假 peer：固定回一个 JSON 体后保持连接。
    async fn chunked_peer(body: String) -> Peer {
        Peer::start(move |_index, _request, mut stream, _log| {
            let body = body.clone();
            async move {
                write_raw(
                    &mut stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .await;
                let head = format!("{:x}\r\n", body.len());
                if stream.write_all(head.as_bytes()).await.is_err()
                    || stream.write_all(body.as_bytes()).await.is_err()
                    || stream.write_all(b"\r\n0\r\n\r\n").await.is_err()
                {
                    return;
                }
                hold_forever().await;
            }
        })
        .await
    }

    /// R3 预算边界必须是**包含**的：响应体恰好等于预算要接受，多 1 字节才拒绝；
    /// 声明长度与分块两路同一口径（防 32 MiB 边界 off-by-one）。
    #[tokio::test]
    async fn response_budget_boundary_is_inclusive() {
        const BUDGET: usize = 128;
        let exact = json_body_of_len(BUDGET);
        let over = json_body_of_len(BUDGET + 1);
        let fill_len = BUDGET - "{\"pad\":\"".len() - "\"}".len();

        for peer in [
            declared_peer(exact.clone()).await,
            chunked_peer(exact.clone()).await,
        ] {
            let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));
            let value = client
                .read_json_within("/api/info", &[], BUDGET)
                .await
                .expect("响应体恰好等于预算必须接受");
            assert_eq!(value["pad"].as_str().map(str::len), Some(fill_len));
        }

        for peer in [declared_peer(over.clone()).await, chunked_peer(over).await] {
            let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));
            let err = client
                .read_json_within("/api/info", &[], BUDGET)
                .await
                .expect_err("响应体比预算多 1 字节必须拒绝");
            assert_eq!(err.code, codes::OC_RESPONSE_TOO_LARGE);
        }
    }

    /// 原生路径只由后端拼装：绝对 URL、相对路径、控制字符、穿越段一律在发请求前拒绝。
    #[tokio::test]
    async fn native_paths_never_accept_urls_or_control_characters() {
        let peer = Peer::start(|_index, _request, mut stream, _log| async move {
            write_json(&mut stream, "200 OK", "{}").await;
            hold_forever().await;
        })
        .await;
        let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));

        let evil = [
            format!("http://127.0.0.1:{}/api/info", peer.port),
            "https://example.com/api/info".to_string(),
            "api/info".to_string(),
            "//example.com/api/info".to_string(),
            "/api/info\r\nX-Injected: 1".to_string(),
            "/api/info\nX-Injected: 1".to_string(),
            "/api/\u{7}info".to_string(),
            "/api/../info".to_string(),
            "/api/in fo".to_string(),
            "/api/info?x=1".to_string(),
            String::new(),
        ];
        for path in evil {
            let err = client
                .read_json(&path, &[])
                .await
                .expect_err("非法路径必须拒绝");
            assert_eq!(err.code, codes::OC_PATH_INVALID, "path={path:?}");
            assert!(!err.message.contains(PASSWORD), "{}", err.message);
            let err = client
                .write_once(&path, &json!({}))
                .await
                .expect_err("非法路径必须拒绝");
            assert_eq!(err.code, codes::OC_PATH_INVALID, "path={path:?}");
        }
        assert_eq!(peer.count(), 0, "非法路径不得产生任何请求");
    }

    /// Basic 凭据只发给已校验的回环端点：非回环描述符在构造时即拒绝。
    #[tokio::test]
    async fn client_refuses_non_loopback_endpoint() {
        for url in [
            "http://10.0.0.5:49617",
            "http://192.168.1.20:49617",
            "https://example.com:49617",
            "http://127.0.0.1:49617/nested",
            "http://127.0.0.1:49617/?x=1",
        ] {
            let descriptor = ServiceDescriptor {
                runtime: runtime_key(60541, STARTED_AT_MS),
                endpoint: reqwest::Url::parse(url).unwrap(),
                password: PASSWORD.to_string(),
                version: "2.0.22".to_string(),
                explicit: false,
            };
            let err = NativeClient::new(descriptor).expect_err("非法端点必须拒绝");
            let expected = if url.starts_with("http://127.0.0.1") {
                codes::OC_ENDPOINT_INVALID
            } else {
                codes::OC_ENDPOINT_NOT_LOOPBACK
            };
            assert_eq!(err.code, expected, "url={url}");
            assert!(!err.message.contains(PASSWORD), "{}", err.message);
        }
    }

    /// 事件流建连也受 5s 预算约束：连上但不回头不能无限等。
    #[tokio::test(start_paused = true)]
    async fn event_stream_connect_is_bounded() {
        let peer = Peer::start(|_index, _request, _stream, _log| async move {
            hold_forever().await;
        })
        .await;
        let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));
        let (_cancel, cancel_rx) = watch::channel(false);
        let (tx, _rx) = mpsc::channel(8);

        let started = tokio::time::Instant::now();
        let err = client
            .read_events(cancel_rx, tx)
            .await
            .expect_err("建连超时必须失败");
        let elapsed = started.elapsed();
        assert_eq!(err.code, codes::OC_TRANSPORT_TIMEOUT);
        assert!(elapsed >= SSE_CONNECT_TIMEOUT, "建连预算不得更短");
        assert!(
            elapsed < SSE_IDLE_TIMEOUT,
            "建连用的是建连预算而不是静默预算：{elapsed:?}"
        );
    }

    /// 60s 内没有任何字节即重连；重连后的事件带同一代际；注释帧只是心跳，不是事件。
    ///
    /// 时钟只在「静默」这一段被暂停并推进一个静默预算：真实建连的握手不能与暂停时钟
    /// 赛跑（否则用例测的是调度而不是预算）。
    #[tokio::test]
    async fn silent_event_stream_reconnects_after_idle_budget() {
        let peer = Peer::start(|_index, _request, mut stream, _log| async move {
            write_raw(&mut stream, SSE_HEAD).await;
            write_raw(&mut stream, ": keepalive\n\n").await;
            write_raw(&mut stream, "data: {\"n\":1}\n\n").await;
            hold_forever().await;
        })
        .await;
        let expected = runtime_key(60541, STARTED_AT_MS);
        let client = Arc::new(native_client(&peer, expected.clone()));
        let (cancel, cancel_rx) = watch::channel(false);
        let (tx, mut rx) = mpsc::channel(8);
        let handle = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.read_events(cancel_rx, tx).await })
        };

        assert_eq!(rx.recv().await, Some(expected.clone()), "注释帧不算事件");
        assert_eq!(peer.connections(), 1, "静默预算未用完前不得重连");

        // 恰好推进一个静默预算：这时才允许重连。
        tokio::time::pause();
        tokio::time::advance(SSE_IDLE_TIMEOUT).await;
        tokio::time::resume();

        assert_eq!(
            rx.recv().await,
            Some(expected.clone()),
            "静默 60s 后必须重连并补上新事件"
        );
        assert!(peer.connections() >= 2, "必须重新建立事件流连接");

        cancel.send(true).expect("cancel");
        assert!(handle.await.expect("join").is_ok());
    }

    /// 取消即时生效：不等静默预算，也不留后台任务。
    #[tokio::test]
    async fn read_events_stops_when_cancelled() {
        let peer = Peer::start(|_index, _request, mut stream, _log| async move {
            write_raw(&mut stream, SSE_HEAD).await;
            write_raw(&mut stream, "data: {}\n\n").await;
            hold_forever().await;
        })
        .await;
        let client = Arc::new(native_client(&peer, runtime_key(60541, STARTED_AT_MS)));
        let (cancel, cancel_rx) = watch::channel(false);
        let (tx, mut rx) = mpsc::channel(8);
        let handle = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.read_events(cancel_rx, tx).await })
        };

        assert!(rx.recv().await.is_some());
        cancel.send(true).expect("cancel");
        let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("取消必须及时结束")
            .expect("join");
        assert!(outcome.is_ok());
        assert_eq!(rx.recv().await, None);
    }

    /// 作废的连接**不得**再建立新连接：否则旧代际的凭据会在每个静默预算（或每次对端
    /// 断开）后再打一次服务；同端口换进程时一直打到新服务回 401 才停。
    #[tokio::test]
    async fn invalidated_stream_stops_reconnecting() {
        let release = Arc::new(Notify::new());
        let gate = Arc::clone(&release);
        let peer = Peer::start(move |_index, _request, mut stream, _log| {
            let gate = Arc::clone(&gate);
            async move {
                write_raw(&mut stream, SSE_HEAD).await;
                write_raw(&mut stream, "data: {\"n\":1}\n\n").await;
                // 由测试决定何时断开：先确保事件已送达，再让「对端关闭」触发重连路径。
                gate.notified().await;
            }
        })
        .await;
        let expected = runtime_key(60541, STARTED_AT_MS);
        let client = Arc::new(native_client(&peer, expected.clone()));
        let (_cancel, cancel_rx) = watch::channel(false);
        let (tx, mut rx) = mpsc::channel(8);
        let handle = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.read_events(cancel_rx, tx).await })
        };

        assert_eq!(rx.recv().await, Some(expected), "首个事件");
        assert_eq!(peer.connections(), 1, "只有一条事件流连接");

        // 调用方重新发现到新代际：作废本连接，然后让对端断开，把客户端逼上重连路径。
        client.invalidate();
        release.notify_one();

        let outcome = tokio::time::timeout(RECONNECT_WINDOW, handle)
            .await
            .expect("作废后事件流不得再重连（必须在窗口内结束）")
            .expect("join");
        // 连接数先断言：作废后哪怕只重连一次，旧凭据也已经又发出去了一遍。
        assert_eq!(peer.connections(), 1, "作废后不得再用旧凭据建立新连接");
        let err = outcome.expect_err("作废必须以未授权结束");
        assert_eq!(err.code, codes::OC_UNAUTHORIZED);
    }

    /// 写应答原样交出状态与请求体往返；凭据以 Basic 发往回环端点。
    #[tokio::test]
    async fn write_reply_carries_status_and_body() {
        let peer = Peer::start(|_index, _request, mut stream, _log| async move {
            write_json(&mut stream, "200 OK", "{\"id\":\"msg_a\"}").await;
            hold_forever().await;
        })
        .await;
        let client = native_client(&peer, runtime_key(60541, STARTED_AT_MS));

        let reply = client
            .write_once(
                "/api/session/ses_a/prompt",
                &json!({ "id": "msg_a", "text": "hi" }),
            )
            .await
            .expect("200 必须成功");
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body, Some(json!({ "id": "msg_a" })));

        let recorded = peer.take();
        assert_eq!(recorded[0].method, "POST");
        assert_eq!(recorded[0].target, "/api/session/ses_a/prompt");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&recorded[0].body).unwrap(),
            json!({ "id": "msg_a", "text": "hi" })
        );
        let authorization = recorded[0].header("authorization").expect("必须有凭据头");
        let encoded = authorization.strip_prefix("Basic ").expect("必须是 Basic");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("base64");
        assert_eq!(decoded, format!("opencode:{PASSWORD}").into_bytes());

        // 凭据永不进错误文案。
        let err = client.read_json("not-a-path", &[]).await.unwrap_err();
        assert!(!err.message.contains(PASSWORD), "{}", err.message);
        assert!(!format!("{client:?}").contains(PASSWORD), "Debug 泄露凭据");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn verified_http_connection_accepts_matching_child_and_rejects_tampered_peer() {
        use std::io::{BufRead, BufReader};
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};
        use std::process::{Child, Command, Stdio};

        use crate::services::opencode_native::macos_process::process_creation;
        use crate::services::opencode_native::peer_target::VerifiedPeer;

        struct ChildGuard(Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        // 启动独立回环 HTTP/1.1 子进程，并回传 (port, accepted_count, request_count)。
        let script = r#"
import http.server, json, socketserver

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.request_count += 1
        body = json.dumps({"ok": True, "requests": self.server.request_count}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, format, *args):
        pass

class Server(socketserver.TCPServer):
    allow_reuse_address = True
    def __init__(self, addr, handler):
        self.request_count = 0
        super().__init__(addr, handler)

srv = Server(("127.0.0.1", 0), Handler)
print(srv.server_address[1], flush=True)
srv.serve_forever()
"#;
        let mut child = ChildGuard(
            Command::new("/usr/bin/python3")
                .args(["-c", script])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn python3 HTTP loopback listener"),
        );
        let child_pid = child.0.id();
        let child_creation = process_creation(child_pid).expect("子进程应可读微秒级 creation");
        let stdout = child.0.stdout.take().expect("child stdout");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read child HTTP port");
        let port: u16 = line.trim().parse().expect("parse child HTTP port");
        let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

        let build_get = || {
            reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(format!("http://127.0.0.1:{port}/api/info"))
                .header(reqwest::header::ACCEPT, "application/json")
                .build()
                .unwrap()
        };

        // 1. 篡改 creation 必须被 verify_acceptor 拒绝且不发出请求。
        let bad_creation = VerifiedPeer {
            address,
            pid: child_pid,
            creation: child_creation.saturating_add(1),
        };
        let err = match VerifiedHttpConnection::connect(bad_creation).await {
            Ok(_) => panic!("篡改 creation 必须被拒绝"),
            Err(err) => err,
        };
        assert_eq!(err.code, codes::OC_GENERATION_MISMATCH);

        // 2. 篡改 pid（使用当前测试进程这一真实存活 PID）必须被 verify_acceptor 拒绝且不发出请求。
        let self_pid = std::process::id();
        let self_creation = process_creation(self_pid).expect("自身进程应可读微秒级 creation");
        let bad_pid = VerifiedPeer {
            address,
            pid: self_pid,
            creation: self_creation,
        };
        let err = match VerifiedHttpConnection::connect(bad_pid).await {
            Ok(_) => panic!("篡改 pid 必须被拒绝"),
            Err(err) => err,
        };
        assert_eq!(err.code, codes::OC_GENERATION_MISMATCH);

        // 3. 正确 VerifiedPeer 必须建连成功并在同一连接上返回 200 OK 且 requests == 1。
        let good_peer = VerifiedPeer {
            address,
            pid: child_pid,
            creation: child_creation,
        };
        let mut conn = VerifiedHttpConnection::connect(good_peer)
            .await
            .expect("匹配子进程与微秒代际应通过 verify_acceptor");
        let response = conn
            .send_checked(build_get(), || Ok(()))
            .await
            .expect("send_checked 应返回 200 OK");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body = read_body_capped(response, MAX_RESPONSE_BYTES)
            .await
            .expect("read body");
        let parsed: Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(parsed, json!({ "ok": true, "requests": 1 }));
    }
}
