//! OpenCode Windows 本机桥。管道只证明服务插件身份，不承载业务写。

use super::super::types::DiscoveryInput;
use super::{BridgeConfirmError, BridgePaths, BridgeStatus, PeerBridgeStatus};
use crate::services::dsh_control::local_ipc::{IpcClientConnection, IpcListener, WinPipeListener};
use crate::services::dsh_control::windows_security::{
    create_private_dir, create_private_file, verify_private,
};
use crate::services::opencode_native::bridge_core::{
    generate_nonce_hex, native_creation_state_for_pid, now_ms, parse_protocol_version,
    prepare_incarnation_handoff, verify_v2_ready_frame, HandshakeProtocol, RetiredIncarnationStore,
};
use crate::services::opencode_native::windows_target::process_creation;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

/// 仅测试：**按管道端点**安排下一次释放按未确认返回。
///
/// 真实失败点是 `close_and_wait` 没能证明管道名消失
/// （`OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED`）；这里在同一条返回上注入，用于
/// 验证「未确认释放 → 不报告完成、不丢归属、不重绑」。
///
/// 键必须是端点而不是进程级布尔量：`cargo test` 默认并行，同一个测试二进制内的
/// 其它桥用例也会走 `shutdown_checked`，全局标志会被它们消费掉（表现为随机的
/// 释放失败与归属断言红灯）。按端点注入后，只有目标桥会命中。生产构建不含该表。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
static FAIL_RELEASE_ENDPOINTS: once_cell::sync::Lazy<Mutex<std::collections::HashSet<String>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(std::collections::HashSet::new()));

/// 仅测试：让指定端点的桥下一次释放按未确认失败（一次性）。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub fn fail_next_release_for_tests(endpoint: &str) {
    FAIL_RELEASE_ENDPOINTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(endpoint.to_owned());
}

/// 仅测试：消费本端点的释放失败注入。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
fn take_release_failure_for_tests(endpoint: &str) -> bool {
    FAIL_RELEASE_ENDPOINTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(endpoint)
}

/// 仅测试：真实 bind 成功后、配置读取/发布之前的一次性屏障。
///
/// 屏障持有期间启动任务可被取消；`BindOwnership` 已接管端点所有权，测试可独立
/// 观察并恢复同一 owner。生产恒无。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub(crate) struct PipeBindHold {
    pub reached: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
    pub endpoint: Mutex<Option<String>>,
    armed: AtomicBool,
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
impl PipeBindHold {
    // 当前无调用方：保留给未发布端点契约测试接入时构造；类型本身仅测试 cfg，局部 allow 不改生产行为。
    #[allow(dead_code)]
    pub(crate) fn new() -> Self {
        Self {
            reached: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            endpoint: Mutex::new(None),
            armed: AtomicBool::new(true),
        }
    }
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
static PIPE_BIND_HOLD: Mutex<Option<Arc<PipeBindHold>>> = Mutex::new(None);

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
// 当前无调用方：保留给未发布端点契约测试接入；局部 allow 避免 -D warnings 误报。
#[allow(dead_code)]
pub(crate) fn arm_pipe_bind_hold_for_tests(hold: Arc<PipeBindHold>) {
    *PIPE_BIND_HOLD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hold);
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
async fn pass_pipe_bind_hold_for_tests(endpoint: &str) {
    let hold = PIPE_BIND_HOLD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(hold) = hold {
        if hold.armed.swap(false, Ordering::SeqCst) {
            *hold
                .endpoint
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(endpoint.to_owned());
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }
}

/// 仅测试：真实 bind 尝试次数，用于区分「被未确认 owner 拦住」与「碰撞后报错」。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
static PIPE_BIND_ATTEMPTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 仅测试：一条未发布端点的所有权身份（不透明指针，不由 token 推导）。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub(crate) struct PendingEndpointOwner {
    pub(crate) owner: usize,
    pub(crate) retired: bool,
}

/// 仅测试：只读查询端点当前所有权；没有 owner 返回 None。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub(crate) fn pending_endpoint_for_tests(endpoint: &str) -> Option<PendingEndpointOwner> {
    lookup_owner(endpoint).map(|record| PendingEndpointOwner {
        owner: Arc::as_ptr(&record) as usize,
        retired: record.retired.load(Ordering::SeqCst),
    })
}

/// 仅测试：走生产 checked 回收路径，但要求调用方持有该端点的确切 owner 身份。
/// 非所有者（含旧 owner 与跨 Hub 同 token 冲突）明确拒绝，不摘除当前记录。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
// 当前无调用方：见 windows_unpublished_endpoint_contract_tests 未接线契约，接入后消费；局部 allow。
#[allow(dead_code)]
pub(crate) async fn release_pending_checked_for_tests(
    endpoint: &str,
    owner: usize,
) -> Result<(), String> {
    let record =
        lookup_owner(endpoint).ok_or_else(|| "OPENCODE_BRIDGE_ENDPOINT_NOT_OWNER".to_string())?;
    if Arc::as_ptr(&record) as usize != owner {
        return Err("OPENCODE_BRIDGE_ENDPOINT_NOT_OWNER".into());
    }
    let _claim = ENDPOINT_CLAIM.lock().await;
    // 等待期间端点可能已换代：只允许回收表中仍指向同一记录的 owner。
    let current =
        lookup_owner(endpoint).ok_or_else(|| "OPENCODE_BRIDGE_ENDPOINT_NOT_OWNER".to_string())?;
    if !Arc::ptr_eq(&current, &record) {
        return Err("OPENCODE_BRIDGE_ENDPOINT_NOT_OWNER".into());
    }
    if release_owner(&record).await {
        Ok(())
    } else {
        Err("OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED".into())
    }
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
// 当前无调用方：保留给未发布端点契约测试区分「未确认 owner 拦截」与「碰撞报错」；局部 allow。
#[allow(dead_code)]
pub(crate) fn pipe_bind_attempts_for_tests() -> usize {
    PIPE_BIND_ATTEMPTS.load(Ordering::SeqCst)
}

/// 进程级唯一端点所有权。同一条记录从 bind 前认领起，经启动守卫转交运行时，
/// 只有受检释放成功才移除；`retired` 表示所有者已放弃，允许下一位认领者代为
/// 完成受检释放，失败则继续阻断。
struct EndpointRecord {
    endpoint: String,
    listener: Arc<WinPipeListener>,
    retired: AtomicBool,
    /// 所属 Hub（进程内唯一）与监听 token：生产停服只回收**本 Hub 本代**的未发布
    /// owner；跨 Hub 同数值 token 不得互相认领/回收。
    owner_hub: u64,
    listener_token: u64,
}

static ENDPOINT_OWNERS: once_cell::sync::Lazy<Mutex<HashMap<String, Arc<EndpointRecord>>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(HashMap::new()));

/// 串行化认领/释放，避免两个 Hub 同时代理解放同一条退役记录。
static ENDPOINT_CLAIM: once_cell::sync::Lazy<tokio::sync::Mutex<()>> =
    once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(()));

fn lookup_owner(endpoint: &str) -> Option<Arc<EndpointRecord>> {
    ENDPOINT_OWNERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(endpoint)
        .cloned()
}

/// 仅当表中仍是同一条记录时移除，迟到的旧所有者不得顶掉新记录。
fn forget_owner(record: &Arc<EndpointRecord>) {
    let mut owners = ENDPOINT_OWNERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if owners
        .get(&record.endpoint)
        .is_some_and(|current| Arc::ptr_eq(current, record))
    {
        owners.remove(&record.endpoint);
    }
}

/// 关闭监听并证明内核已删除管道名；注入失败时不关闭，保留真实未释放形态。
async fn release_endpoint(listener: &WinPipeListener, endpoint: &str) -> bool {
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    if take_release_failure_for_tests(endpoint) {
        return false;
    }
    listener.close_peers_and_wait().await;
    listener.close_and_wait(endpoint).await
}

/// 受检释放一条所有权记录；成功才移除。
async fn release_owner(record: &Arc<EndpointRecord>) -> bool {
    if !release_endpoint(&record.listener, &record.endpoint).await {
        return false;
    }
    forget_owner(record);
    true
}

/// 生产停服：受检回收本 Hub 本代遗留的**未发布/已退役**端点 owner。
///
/// 只认 (hub_id, listener_token) 双重身份；任一失败保留 owner 并返回未确认错误。
/// 调用方（stop_http_listener_bridge_checked）在桥生命周期锁内，启动不会并发。
pub(crate) async fn release_retired_for_owner(
    owner_hub: u64,
    listener_token: u64,
) -> Result<(), String> {
    if owner_hub == 0 || listener_token == 0 {
        return Ok(());
    }
    let owned: Vec<Arc<EndpointRecord>> = {
        let owners = ENDPOINT_OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        owners
            .values()
            .filter(|record| {
                record.owner_hub == owner_hub
                    && record.listener_token == listener_token
                    && record.retired.load(Ordering::SeqCst)
            })
            .cloned()
            .collect()
    };
    if owned.is_empty() {
        return Ok(());
    }
    let _claim = ENDPOINT_CLAIM.lock().await;
    for record in owned {
        // 等待锁期间可能已被其它路径回收/替换：只回收表中仍指向同一记录者。
        if !lookup_owner(&record.endpoint).is_some_and(|current| Arc::ptr_eq(&current, &record)) {
            continue;
        }
        if !release_owner(&record).await {
            return Err("OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED".into());
        }
    }
    Ok(())
}

/// bind 前取得唯一所有权：在线或未确认释放的所有者一律拒绝，不静默接管同名端点。
#[cfg(test)]
async fn claim_endpoint(
    endpoint: &str,
    listener: Arc<WinPipeListener>,
) -> Result<Arc<EndpointRecord>, String> {
    claim_endpoint_owned(endpoint, listener, 0, 0).await
}

async fn claim_endpoint_owned(
    endpoint: &str,
    listener: Arc<WinPipeListener>,
    owner_hub: u64,
    listener_token: u64,
) -> Result<Arc<EndpointRecord>, String> {
    let _claim = ENDPOINT_CLAIM.lock().await;
    if let Some(existing) = lookup_owner(endpoint) {
        if existing.retired.load(Ordering::SeqCst) {
            if !release_owner(&existing).await {
                return Err("OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED".into());
            }
        } else {
            return Err("OPENCODE_BRIDGE_ENDPOINT_OWNED".into());
        }
    }
    let record = Arc::new(EndpointRecord {
        endpoint: endpoint.to_owned(),
        listener,
        retired: AtomicBool::new(false),
        owner_hub,
        listener_token,
    });
    let mut owners = ENDPOINT_OWNERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if owners.contains_key(endpoint) {
        return Err("OPENCODE_BRIDGE_ENDPOINT_OWNED".into());
    }
    owners.insert(endpoint.to_owned(), Arc::clone(&record));
    Ok(record)
}

/// 撤销一条尚未绑定的认领（bind 失败时没有管道需要验证）。
fn abandon_owner(record: &Arc<EndpointRecord>) {
    forget_owner(record);
}

/// bind 之后才失败的启动必须受检回收；未确认释放时保留所有权并拒绝重绑。
async fn fail_after_bind(ownership: BindOwnership, original: String) -> String {
    let released = {
        let _claim = ENDPOINT_CLAIM.lock().await;
        release_owner(&ownership.record).await
    };
    if released {
        ownership.disarm();
        return original;
    }
    ownership.retain();
    "OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED".into()
}

/// bind 之后、发布之前的所有权守卫。启动 future 被取消时把记录标记为退役，
/// 保留监听器句柄，使后续启动必须先完成受检释放；正常发布则转交运行时。
struct BindOwnership {
    record: Arc<EndpointRecord>,
    armed: bool,
}

impl BindOwnership {
    fn new(record: Arc<EndpointRecord>) -> Self {
        Self {
            record,
            armed: true,
        }
    }

    /// 释放失败：记录留在表中并标记退役，真实端点不被关闭。
    fn retain(mut self) {
        self.armed = false;
        self.record.retired.store(true, Ordering::SeqCst);
    }

    /// 所有权已转交发布后的运行时（或已确认释放）。
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for BindOwnership {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // 取消可能发生在任何 await 点：记录仍在表中并持有监听器，同名端点无法被
        // 其它 Hub 认领；只有受检释放成功后才允许重绑。
        self.record.retired.store(true, Ordering::SeqCst);
    }
}

/// 读取或首次创建桥私有配置；错误在调用处统一进入受检回收，不能直接 `?` 丢弃端点。
fn load_bridge_token(paths: &BridgePaths, endpoint: &str) -> Result<String, String> {
    match std::fs::symlink_metadata(&paths.config) {
        Ok(_) => {
            verify_private(&paths.config)
                .map_err(|_| "OpenCode bridge config ACL is not private")?;
            let bytes =
                std::fs::read(&paths.config).map_err(|_| "OpenCode bridge config is unreadable")?;
            let config: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|_| "invalid OpenCode bridge config")?;
            if config.get("socket").and_then(serde_json::Value::as_str) != Some(endpoint) {
                return Err("OpenCode bridge config belongs to another endpoint".into());
            }
            config
                .get("token")
                .and_then(serde_json::Value::as_str)
                .filter(|token| token.len() >= 32)
                .map(str::to_owned)
                .ok_or_else(|| "invalid OpenCode bridge token".to_string())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut random = [0u8; 32];
            rand::fill(&mut random);
            let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            let bytes =
                serde_json::to_vec(&serde_json::json!({ "socket": endpoint, "token": token }))
                    .map_err(|_| "OpenCode bridge config encoding failed")?;
            // 首次登记必须原子出现：先写私有临时文件再改名。直接写目标路径若中途
            // 失败会留下半份 JSON，后续启动会把它当成「已存在但不可读」而永久失败。
            let temp = paths.config.with_extension("json.new");
            let _ = std::fs::remove_file(&temp);
            if create_private_file(&temp, &bytes).is_err() {
                let _ = std::fs::remove_file(&temp);
                return Err("OpenCode bridge cannot create its private config".into());
            }
            if let Err(error) = std::fs::rename(&temp, &paths.config) {
                let _ = std::fs::remove_file(&temp);
                return Err(format!(
                    "OpenCode bridge cannot publish its private config: {error}"
                ));
            }
            Ok(token)
        }
        Err(_) => Err("OpenCode bridge config is unavailable".into()),
    }
}

#[derive(Deserialize)]
struct Hello {
    #[serde(rename = "type")]
    kind: String,
    token: String,
    pid: u32,
    incarnation: String,
    location: std::path::PathBuf,
    #[serde(default = "legacy_protocol")]
    protocol: u8,
}

fn legacy_protocol() -> u8 {
    1
}

struct Peer {
    creation: u64,
    incarnation: String,
    retired_incarnations: HashSet<String>,
    location: std::path::PathBuf,
    connection: Arc<dyn IpcClientConnection>,
    protocol: HandshakeProtocol,
    /// `registered` 在发 `registered` 帧前发布以消除客户端收到回执时查 `status()` 的竞态；
    /// `ack_sent` 仅在 `registered` 写成功后置真，驱动确认资格与旧代退役判定。
    registered: AtomicBool,
    ack_sent: AtomicBool,
    confirm: Arc<tokio::sync::Mutex<()>>,
}

/// 注册握手在途被取消或超时则关闭候选连接，并按指针身份回滚未提交的 peer，不影响已提交旧代。
struct PendingRegistration<'a> {
    runtime: &'a BridgeRuntime,
    id: u64,
    connection: Arc<dyn IpcClientConnection>,
    peer_slot: Option<(u32, Arc<Peer>)>,
    committed: bool,
}
impl Drop for PendingRegistration<'_> {
    fn drop(&mut self) {
        if !self.committed {
            if let Some((pid, peer)) = self.peer_slot.take() {
                peer.registered.store(false, Ordering::SeqCst);
                let mut peers = self.runtime.peers.lock().unwrap_or_else(|e| e.into_inner());
                if peers
                    .get(&pid)
                    .is_some_and(|current| Arc::ptr_eq(current, &peer))
                {
                    peers.remove(&pid);
                }
            }
            Arc::clone(&self.connection).close();
        }
        let mut pending = self
            .runtime
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending.remove(&self.id);
    }
}

/// 绑定特定连接与插件代际的确认结果，本身不授予业务写权。
pub(in crate::services::opencode_native) struct WindowsBridgeConfirmation {
    pid: u32,
    peer: Arc<Peer>,
    session_id: String,
    directory: std::path::PathBuf,
}

/// 会话目录比较助手：只用于「是否同一目录」判定，不放宽任何身份或归属条件。
///
/// Windows 上先对两侧做 `std::fs::canonicalize`：两者都成功才按规范路径
/// **精确比较**（规范路径携带磁盘真实大小写）；任一解析失败即 fail closed，
/// 不存在/不可读的目录永远不算同一目录。归一化只处理 `\\?\UNC\` → `\\`、
/// `\\?\` 前缀、`/` → `\` 与尾部多余分隔符（保留根），**不折叠大小写**——
/// 区分大小写的目录上仅大小写不同的路径不得被判为同一目录。非 Windows 精确比较。
fn same_session_directory(left: &std::path::Path, right: &std::path::Path) -> bool {
    if !cfg!(windows) {
        return left == right;
    }
    let (Ok(left), Ok(right)) = (std::fs::canonicalize(left), std::fs::canonicalize(right)) else {
        return false;
    };
    comparison_directory(&left.to_string_lossy()) == comparison_directory(&right.to_string_lossy())
}

fn comparison_directory(value: &str) -> String {
    let mut text = value.replace('/', "\\");
    if let Some(rest) = strip_ascii_prefix(&text, "\\\\?\\UNC\\") {
        text = format!("\\\\{rest}");
    } else if let Some(rest) = strip_ascii_prefix(&text, "\\\\?\\") {
        text = rest.to_owned();
    }
    let root = windows_root_len(&text);
    while text.len() > root && text.ends_with('\\') {
        text.pop();
    }
    text
}

/// ASCII 大小写不敏感前缀剥离；只切 ASCII 前缀，不触碰路径正文。
fn strip_ascii_prefix<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    value
        .get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &value[prefix.len()..])
}

/// 路径根长度：`C:\`、`\\server\share`、`\` 不允许被尾部裁剪；其余照常去尾。
fn windows_root_len(value: &str) -> usize {
    if let Some(rest) = value.strip_prefix("\\\\") {
        // UNC 根 = `\\server\share`；缺少 share 时整串保持不动。
        return match rest.find('\\') {
            Some(server) => match rest[server + 1..].find('\\') {
                Some(share) => 2 + server + 1 + share,
                None => value.len(),
            },
            None => value.len(),
        };
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        return 3;
    }
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return 2;
    }
    if value.starts_with('\\') {
        1
    } else {
        0
    }
}

pub struct BridgeRuntime {
    listener: Arc<WinPipeListener>,
    endpoint: String,
    /// 与启动守卫同一条进程级所有权记录；仅受检释放成功后移除。
    owner: Arc<EndpointRecord>,
    retired_store: RetiredIncarnationStore,
    handoff_lock: tokio::sync::Mutex<()>,
    peers: Mutex<HashMap<u32, Arc<Peer>>>,
    pending: Mutex<HashMap<u64, Arc<dyn IpcClientConnection>>>,
    next_pending: std::sync::atomic::AtomicU64,
    worker: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    stopped: AtomicBool,
    /// 写资格/确认已撤销，但端点与 peer 仍存活，等待同代 DrainWork 排空后物理关闭。
    proof_revoked: AtomicBool,
    pipe_released: AtomicBool,
}

impl Drop for BridgeRuntime {
    fn drop(&mut self) {
        self.listener.stop();
        // 未经受检确认已释放：保留同一所有权记录并标记退役，后续任何 Hub 都必须
        // 先完成受检释放才能认领同名端点。
        if !self.pipe_released.load(Ordering::Relaxed) {
            self.owner.retired.store(true, Ordering::SeqCst);
        }
        if let Some(task) = self.worker.get_mut().take() {
            task.abort();
        }
        let peers = self
            .peers
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for peer in peers.drain().map(|(_, peer)| peer) {
            Arc::clone(&peer.connection).close();
        }
    }
}

impl BridgeRuntime {
    pub async fn start(
        paths: BridgePaths,
        _input: DiscoveryInput,
        _process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>,
    ) -> Result<Arc<Self>, String> {
        #[cfg(test)]
        {
            Self::start_for_listener_with_retired_store(
                paths,
                _input,
                _process_fact,
                0,
                0,
                RetiredIncarnationStore::in_memory(),
            )
            .await
        }
        #[cfg(not(test))]
        {
            Self::start_for_listener(paths, _input, _process_fact, 0, 0).await
        }
    }

    /// 生产入口：把端点 owner 绑定到 (Hub 身份, 监听 token)，供停服受检回收。
    #[cfg(not(test))]
    pub(crate) async fn start_for_listener(
        paths: BridgePaths,
        input: DiscoveryInput,
        process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>,
        owner_hub: u64,
        listener_token: u64,
    ) -> Result<Arc<Self>, String> {
        Self::start_for_listener_with_retired_store(
            paths,
            input,
            process_fact,
            owner_hub,
            listener_token,
            RetiredIncarnationStore::global(),
        )
        .await
    }

    /// 附着显式持久退役存储的启动入口（供 `NativeHub` 注入独立 SQLite 存储）。
    pub(crate) async fn start_for_listener_with_retired_store(
        paths: BridgePaths,
        _input: DiscoveryInput,
        _process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>,
        owner_hub: u64,
        listener_token: u64,
        retired_store: RetiredIncarnationStore,
    ) -> Result<Arc<Self>, String> {
        create_private_dir(&paths.dir)
            .map_err(|_| "OpenCode bridge cannot protect its directory")?;
        verify_private(&paths.dir).map_err(|_| "OpenCode bridge directory ACL is not private")?;
        let listener = Arc::new(WinPipeListener::new(
            paths.dir.clone(),
            Some("opencode-bridge".into()),
        ));
        // 端点名与配置无关，先推导再回收残留：释放未确认时不得绑定同名管道。
        let plan = listener
            .prepare_bind()
            .map_err(|_| "OpenCode bridge cannot derive a private pipe")?;
        let endpoint = plan.endpoint().to_owned();
        // bind 前取得进程级唯一所有权：另一 Hub 未确认释放时不可能重绑同名端点。
        let record =
            claim_endpoint_owned(&endpoint, Arc::clone(&listener), owner_hub, listener_token)
                .await?;
        let ownership = BindOwnership::new(Arc::clone(&record));
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        PIPE_BIND_ATTEMPTS.fetch_add(1, Ordering::SeqCst);
        if listener.bind_prepared(&plan).await.is_err() {
            // 没有创建管道，撤销未绑定的认领即可。
            ownership.disarm();
            abandon_owner(&record);
            return Err("OpenCode bridge cannot bind a private pipe".into());
        }
        // bind 已完成、配置尚未读取：未发布端点从这里起就是本记录的所有权。
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        pass_pipe_bind_hold_for_tests(&endpoint).await;
        let token = match load_bridge_token(&paths, &endpoint) {
            Ok(token) => token,
            Err(message) => {
                return Err(fail_after_bind(ownership, message).await);
            }
        };
        if let Err(error) = retired_store.prune_with_probe(native_creation_state_for_pid) {
            log::warn!("opencode windows bridge retired prune skipped: {error}");
        }
        let runtime = Arc::new(Self {
            listener,
            endpoint,
            owner: Arc::clone(&record),
            retired_store,
            handoff_lock: tokio::sync::Mutex::new(()),
            peers: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            next_pending: std::sync::atomic::AtomicU64::new(1),
            worker: tokio::sync::Mutex::new(None),
            stopped: AtomicBool::new(false),
            proof_revoked: AtomicBool::new(false),
            pipe_released: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&runtime);
        let listener = Arc::clone(&runtime.listener);
        let task = tokio::spawn(async move {
            loop {
                let accepted = listener.accept_tracked().await;
                let Some(runtime) = weak.upgrade() else {
                    break;
                };
                if runtime.is_stopped() {
                    break;
                }
                match accepted {
                    Ok(client) => {
                        let connection: Arc<dyn IpcClientConnection> = Arc::from(client);
                        let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
                        let result = tokio::time::timeout_at(
                            deadline,
                            runtime.accept_hello_until(&connection, &token, deadline),
                        )
                        .await;
                        if !matches!(result, Ok(Ok(()))) {
                            connection.close();
                        }
                    }
                    Err(_) if runtime.is_stopped() => break,
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        });
        *runtime.worker.lock().await = Some(task);
        // 发布完成：启动守卫解除，同一记录由运行时持有，Drop 负责未验证释放。
        ownership.disarm();
        Ok(runtime)
    }

    #[cfg(test)]
    async fn accept_hello(
        &self,
        connection: &Arc<dyn IpcClientConnection>,
        token: &str,
    ) -> Result<(), String> {
        self.accept_hello_until(
            connection,
            token,
            tokio::time::Instant::now() + HANDSHAKE_TIMEOUT,
        )
        .await
    }

    async fn accept_hello_until(
        &self,
        connection: &Arc<dyn IpcClientConnection>,
        token: &str,
        deadline: tokio::time::Instant,
    ) -> Result<(), String> {
        let id = self.next_pending.fetch_add(1, Ordering::SeqCst);
        {
            // 与 revoke 使用一致锁序，登记与停机互斥。
            let _peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
            if self.is_stopped() {
                return Err("OpenCode bridge stopped".into());
            }
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, Arc::clone(connection));
        }
        let mut pending = PendingRegistration {
            runtime: self,
            id,
            connection: Arc::clone(connection),
            peer_slot: None,
            committed: false,
        };
        let pid = connection.peer_os().pid;
        let creation = process_creation(pid).ok_or("OpenCode bridge peer exited")?;
        verify_pipe_peer(pid, creation)?;
        let raw = connection
            .recv()
            .await
            .map_err(|_| "OpenCode bridge hello unavailable")?;
        let hello: Hello =
            serde_json::from_str(&raw).map_err(|_| "invalid OpenCode bridge hello")?;
        let protocol = parse_protocol_version(u64::from(hello.protocol))?;
        if hello.kind != "hello"
            || hello.pid != pid
            || hello.token != token
            || hello.incarnation.is_empty()
            || hello.incarnation.len() > 128
            || !hello.location.is_absolute()
        {
            return Err("OpenCode bridge hello does not match the accepted pipe".into());
        }
        verify_pipe_peer(pid, creation)?;
        // 预查持久退役表：已退役旧代际（无论 v1/v2）跨重启零复活。
        if self
            .retired_store
            .is_retired(pid, creation, &hello.incarnation)
            .map_err(|error| format!("OpenCode bridge retired query failed: {error}"))?
        {
            return Err("OpenCode bridge plugin generation is retired".into());
        }
        let nonce = if protocol == HandshakeProtocol::V2Nonce {
            let nonce = generate_nonce_hex();
            let prepare = serde_json::json!({"type": "prepare", "nonce": nonce}).to_string();
            connection
                .send(&prepare)
                .await
                .map_err(|_| "OpenCode bridge prepare failed")?;
            let ready = connection
                .recv()
                .await
                .map_err(|_| "OpenCode bridge ready unavailable")?;
            let ready: serde_json::Value =
                serde_json::from_str(&ready).map_err(|_| "invalid OpenCode bridge ready")?;
            if !verify_v2_ready_frame(&ready, &nonce) {
                return Err("OpenCode bridge ready did not match".into());
            }
            Some(nonce)
        } else {
            None
        };
        // v1 旧插件不授予写资格；延后至 handoff_lock 完成停机/超时/退役/同代 v2 保护与交接提交后再发送 registered。
        // 新 peer 的确认锁在发布前取得，保证 registered 先于 confirm_session。
        let confirm = Arc::new(tokio::sync::Mutex::new(()));
        let _registration_permit = Arc::clone(&confirm).lock_owned().await;
        // 串行化代际交接（仅在 check + DB 退役提交 + 发布期间持锁，不跨网络发送 registered）。
        let (peer, replaced_old, handoff) = {
            let _handoff = tokio::time::timeout_at(deadline, self.handoff_lock.lock())
                .await
                .map_err(|_| "OpenCode bridge stopped or registration timed out")?;
            let (previous, old_incarnation, mut retired) = {
                let mut peers = self
                    .peers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if self.is_stopped() || tokio::time::Instant::now() >= deadline {
                    return Err("OpenCode bridge stopped or registration timed out".into());
                }
                peers.retain(|&pid, peer| match process_creation(pid) {
                    Some(current) if current != peer.creation => {
                        Arc::clone(&peer.connection).close();
                        false
                    }
                    // 查询失败不证明进程退出：保留退休代际，避免旧插件重新获得归属。
                    _ => true,
                });
                if self.is_stopped() || tokio::time::Instant::now() >= deadline {
                    return Err("OpenCode bridge stopped or registration timed out".into());
                }
                let mut retired = HashSet::new();
                let mut old_incarnation: Option<String> = None;
                if let Some(previous) = peers.get(&pid) {
                    if previous.retired_incarnations.contains(&hello.incarnation) {
                        return Err("OpenCode bridge plugin generation is retired".into());
                    }
                    // 无论 v2 是否已瞬断，v1 一律不得取代或退役 v2 代际。
                    if previous.creation == creation
                        && previous.protocol == HandshakeProtocol::V2Nonce
                        && protocol == HandshakeProtocol::V1Legacy
                    {
                        return Err("OpenCode bridge v1 plugin cannot replace v2 peer".into());
                    }
                    retired.clone_from(&previous.retired_incarnations);
                    // 仅退役已完成回执确认（ack_sent=true）的旧代，未提交候选不得被退休。
                    if previous.creation == creation
                        && previous.ack_sent.load(Ordering::SeqCst)
                        && previous.incarnation != hello.incarnation
                    {
                        old_incarnation = Some(previous.incarnation.clone());
                    }
                }
                (peers.get(&pid).cloned(), old_incarnation, retired)
            };
            if self.is_stopped()
                || connection.is_closed()
                || tokio::time::Instant::now() >= deadline
            {
                return Err("OpenCode bridge registration changed".into());
            }
            // 先持久化提交旧代退役（确认 DB 提交成功），再发布新代。
            let handoff = prepare_incarnation_handoff(
                &self.retired_store,
                pid,
                creation,
                old_incarnation.as_deref(),
                &hello.incarnation,
                now_ms(),
                protocol,
            )?;
            if handoff.retired_old {
                if let Some(old) = old_incarnation {
                    retired.insert(old);
                }
            }
            let peer = Arc::new(Peer {
                creation,
                incarnation: hello.incarnation,
                retired_incarnations: retired,
                location: hello.location,
                connection: Arc::clone(connection),
                protocol,
                registered: AtomicBool::new(false),
                ack_sent: AtomicBool::new(false),
                confirm,
            });
            let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
            let unchanged = match (peers.get(&pid), previous.as_ref()) {
                (None, None) => true,
                (Some(current), Some(previous)) => Arc::ptr_eq(current, previous),
                _ => false,
            };
            if self.is_stopped()
                || connection.is_closed()
                || tokio::time::Instant::now() >= deadline
                || !unchanged
            {
                return Err("OpenCode bridge registration changed".into());
            }
            if nonce.is_none() {
                peer.registered.store(true, Ordering::Release);
                peer.ack_sent.store(true, Ordering::Release);
            }
            let replaced_old = peers.insert(pid, Arc::clone(&peer));
            if nonce.is_none() {
                // v1 已在锁内提交并置位，立即解除 PendingRegistration 回滚，防止 250ms retire 等待期间被取消摘除。
                pending.committed = true;
            } else {
                pending.peer_slot = Some((pid, Arc::clone(&peer)));
            }
            (peer, replaced_old, handoff)
        };
        if let Some(old) = replaced_old {
            if !Arc::ptr_eq(&old, &peer) {
                if handoff.retired_old
                    && old.ack_sent.load(Ordering::SeqCst)
                    && old.creation == creation
                    && old.incarnation != peer.incarnation
                {
                    let _ = tokio::time::timeout(
                        Duration::from_millis(250),
                        old.connection.send("{\"type\":\"retire\"}"),
                    )
                    .await;
                }
                Arc::clone(&old.connection).close();
            }
        }
        if let Some(nonce) = nonce {
            // 发 registered 前仅核验槽位。回执成功且修订落库后再发布可用状态。
            {
                let peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
                if self.is_stopped()
                    || connection.is_closed()
                    || tokio::time::Instant::now() >= deadline
                    || !peers
                        .get(&pid)
                        .is_some_and(|current| Arc::ptr_eq(current, &peer))
                {
                    return Err("OpenCode bridge registration changed".into());
                }
            }
            let frame = serde_json::json!({"type": "registered", "nonce": nonce}).to_string();
            if connection.send(&frame).await.is_err() {
                peer.registered.store(false, Ordering::SeqCst);
                let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
                if peers
                    .get(&pid)
                    .is_some_and(|current| Arc::ptr_eq(current, &peer))
                {
                    peers.remove(&pid);
                }
                drop(peers);
                Arc::clone(connection).close();
                return Err("OpenCode bridge registration reply failed".into());
            }
            let _handoff = tokio::time::timeout_at(deadline, self.handoff_lock.lock())
                .await
                .map_err(|_| "OpenCode bridge registration timed out")?;
            if self.is_stopped()
                || connection.is_closed()
                || tokio::time::Instant::now() >= deadline
                || !self
                    .peers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&pid)
                    .is_some_and(|current| Arc::ptr_eq(current, &peer))
            {
                return Err("OpenCode bridge registration changed".into());
            }
            handoff.confirm(&self.retired_store, pid, creation, &peer.incarnation)?;
            // DB 提交不持 peers 锁。回到槽内再核验并发布写资格。
            let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
            if self.is_stopped()
                || connection.is_closed()
                || tokio::time::Instant::now() >= deadline
                || !peers
                    .get(&pid)
                    .is_some_and(|current| Arc::ptr_eq(current, &peer))
            {
                peer.registered.store(false, Ordering::SeqCst);
                if peers
                    .get(&pid)
                    .is_some_and(|current| Arc::ptr_eq(current, &peer))
                {
                    peers.remove(&pid);
                }
                return Err("OpenCode bridge registration changed".into());
            }
            peer.ack_sent.store(true, Ordering::Release);
            peer.registered.store(true, Ordering::Release);
            pending.committed = true;
        } else {
            // 仅在全部 handoff_lock 核验与退役提交通过后才向 v1 发出只读降级回执，与 v2 拒收保证对齐。
            if connection
                .send("{\"type\":\"registered\",\"readOnly\":true,\"upgradeRequired\":true}")
                .await
                .is_err()
            {
                peer.registered.store(false, Ordering::SeqCst);
                let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
                if peers
                    .get(&pid)
                    .is_some_and(|current| Arc::ptr_eq(current, &peer))
                {
                    peers.remove(&pid);
                }
                drop(peers);
                Arc::clone(connection).close();
                return Err("OpenCode bridge registration reply failed".into());
            }
        }
        Ok(())
    }

    /// 只询问指定服务 peer，不采用其他在线进程或 hello 自报位置。
    pub(in crate::services::opencode_native) async fn confirm_session_for(
        &self,
        peer: crate::services::opencode_native::windows_target::VerifiedPeer,
        session_id: &str,
        directory: &std::path::Path,
    ) -> Result<WindowsBridgeConfirmation, BridgeConfirmError> {
        let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
        let expected = tokio::time::timeout_at(deadline, tokio::fs::canonicalize(directory))
            .await
            .map_err(|_| BridgeConfirmError::DirectoryCheckTimeout)?
            .map_err(|_| BridgeConfirmError::SessionDirectoryInvalid)?;
        let connection = self
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&peer.pid)
            .filter(|p| p.creation == peer.creation)
            .cloned()
            .ok_or(BridgeConfirmError::PeerAbsent)?;
        // v1 旧插件不得授予任何新写确认。
        if connection.protocol != HandshakeProtocol::V2Nonce {
            return Err(BridgeConfirmError::SessionNotConfirmed);
        }
        // 二次核查持久退役表；已退役或 DB 读错一律 fail-closed。
        if !matches!(
            self.retired_store
                .is_retired(peer.pid, peer.creation, &connection.incarnation),
            Ok(false)
        ) {
            return Err(BridgeConfirmError::PeerChanged);
        }
        let pin = WindowsBridgeConfirmation {
            pid: peer.pid,
            peer: connection,
            session_id: session_id.to_owned(),
            directory: expected.clone(),
        };
        let exchange = async {
            let _serial = pin.peer.confirm.lock().await;
            if tokio::time::Instant::now() >= deadline || !self.confirmation_current(&pin) {
                return Err(BridgeConfirmError::PeerChanged);
            }
            let mut nonce = [0u8; 16];
            rand::fill(&mut nonce);
            let request_id: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
            let frame = serde_json::json!({
                "type": "confirm_session", "requestId": request_id,
                "sessionID": session_id, "directory": expected,
            })
            .to_string();
            // 只有真的开始收发才装撤销守卫。排队超时不得关闭前一轮正在使用的连接。
            struct Incomplete<'a>(Option<&'a Arc<dyn IpcClientConnection>>);
            impl Drop for Incomplete<'_> {
                fn drop(&mut self) {
                    if let Some(connection) = self.0.take() {
                        Arc::clone(connection).close();
                    }
                }
            }
            let mut incomplete = Incomplete(Some(&pin.peer.connection));
            pin.peer
                .connection
                .send(&frame)
                .await
                .map_err(|_| BridgeConfirmError::SendFailed)?;
            let raw = pin
                .peer
                .connection
                .recv()
                .await
                .map_err(|_| BridgeConfirmError::ReplyUnavailable)?;
            let result: serde_json::Value =
                serde_json::from_str(&raw).map_err(|_| BridgeConfirmError::ReplyInvalid)?;
            if result.get("type").and_then(serde_json::Value::as_str)
                != Some("confirm_session_result")
                || result.get("requestId").and_then(serde_json::Value::as_str)
                    != Some(request_id.as_str())
            {
                return Err(BridgeConfirmError::ReplyMismatch);
            }
            incomplete.0 = None;
            let returned = result
                .pointer("/session/directory")
                .and_then(serde_json::Value::as_str)
                .filter(|dir| std::path::Path::new(dir).is_absolute());
            // 回执目录与 expected 交由比较助手 canonicalize 后**精确比较**：规范
            // 路径携带磁盘真实大小写，任一侧不可解析即 fail closed。Rust 侧
            // `\\?\C:\...` 与插件 realpath 的 `C:\...` 只差前缀/分隔符，不差身份。
            let same_directory = match returned {
                Some(dir) => {
                    let candidate = tokio::fs::canonicalize(dir)
                        .await
                        .unwrap_or_else(|_| std::path::PathBuf::from(dir));
                    same_session_directory(&candidate, &expected)
                }
                None => false,
            };
            Ok(
                result.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
                    && result
                        .pointer("/session/id")
                        .and_then(serde_json::Value::as_str)
                        == Some(session_id)
                    && same_directory,
            )
        };
        match tokio::time::timeout_at(deadline, exchange).await {
            Ok(Ok(true))
                if tokio::time::Instant::now() < deadline && self.confirmation_current(&pin) =>
            {
                Ok(pin)
            }
            Ok(Ok(_)) => Err(BridgeConfirmError::SessionNotConfirmed),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(BridgeConfirmError::ConfirmationTimeout),
        }
    }

    pub(in crate::services::opencode_native) fn confirmation_current(
        &self,
        pin: &WindowsBridgeConfirmation,
    ) -> bool {
        pin.peer.protocol == HandshakeProtocol::V2Nonce && self.peer_current(pin.pid, &pin.peer)
    }

    /// 逐窗诊断只认目标进程本代已完成握手的连接，业务写仍需会话确认。
    pub(crate) fn peer_status(
        &self,
        target: super::super::peer_target::VerifiedPeer,
    ) -> PeerBridgeStatus {
        let candidate = self
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&target.pid)
            .filter(|peer| peer.creation == target.creation)
            .cloned();
        let Some(peer) = candidate.filter(|peer| self.peer_current(target.pid, peer)) else {
            return PeerBridgeStatus::Disconnected;
        };
        match peer.protocol {
            HandshakeProtocol::V2Nonce => PeerBridgeStatus::ConfirmedV2,
            HandshakeProtocol::V1Legacy => PeerBridgeStatus::V1UpgradeRequired,
        }
    }

    fn peer_current(&self, pid: u32, peer: &Arc<Peer>) -> bool {
        if self.proof_revoked.load(Ordering::SeqCst)
            || !peer.ack_sent.load(Ordering::SeqCst)
            || !peer.registered.load(Ordering::SeqCst)
            || peer.connection.is_closed()
            || verify_pipe_peer(pid, peer.creation).is_err()
        {
            return false;
        }
        if !matches!(
            self.retired_store
                .is_retired(pid, peer.creation, &peer.incarnation),
            Ok(false)
        ) {
            return false;
        }
        let peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        !self.is_stopped()
            && !peer.connection.is_closed()
            && peers
                .get(&pid)
                .is_some_and(|current| Arc::ptr_eq(current, peer))
    }

    pub(in crate::services::opencode_native) fn confirmation_matches(
        &self,
        pin: &WindowsBridgeConfirmation,
        session_id: &str,
        canonical_directory: &std::path::Path,
    ) -> bool {
        pin.session_id == session_id
            && same_session_directory(&pin.directory, canonical_directory)
            && self.confirmation_current(pin)
    }

    pub(crate) fn revoke(&self) {
        self.proof_revoked.store(true, Ordering::SeqCst);
        self.revoke_peers();
        self.listener.stop();
    }

    /// 只撤销写资格/确认证明，不关闭私有管道、不关闭 peer；物理关闭留给同代
    /// DrainWork 在真实连接/worker/派发退出后执行。
    pub(crate) fn revoke_proof(&self) {
        self.proof_revoked.store(true, Ordering::SeqCst);
    }

    fn revoke_peers(&self) {
        let mut peers = self
            .peers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.stopped.store(true, Ordering::SeqCst);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for connection in pending.drain().map(|(_, connection)| connection) {
            connection.close();
        }
        for peer in peers.drain().map(|(_, peer)| peer) {
            Arc::clone(&peer.connection).close();
        }
    }

    pub async fn shutdown(&self) {
        let _ = self.shutdown_checked().await;
    }

    /// 只有 peer 任务结束且内核确认同名管道不存在，才报告释放完成。
    pub async fn shutdown_checked(&self) -> Result<(), String> {
        // 受控注入：模拟「没能证明管道已消失」。此时不撤 peer、不关监听——保留真实的
        // 未释放形态，调用方据此不得报告停服完成，也不得开始同端口重绑。
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        if take_release_failure_for_tests(&self.endpoint) {
            return Err("OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED".into());
        }
        self.revoke_peers();
        // 串行化整个关闭过程。取消调用时，尚未等待完的任务仍留在各自记录中。
        let mut worker = self.worker.lock().await;
        self.listener.close_peers_and_wait().await;
        if let Some(task) = worker.as_mut() {
            task.abort();
            let _ = task.await;
            *worker = None;
        }
        if !self.pipe_released.load(Ordering::Relaxed) {
            if self.listener.close_and_wait(&self.endpoint).await {
                self.pipe_released.store(true, Ordering::Relaxed);
            } else {
                return Err("OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED".into());
            }
        }
        // 只有内核确认管道名消失后才释放进程级所有权。
        forget_owner(&self.owner);
        Ok(())
    }

    /// 仅测试：本运行时绑定的私有管道端点（按端点注入释放失败用）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn endpoint_for_tests(&self) -> String {
        self.endpoint.clone()
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub async fn status(&self) -> BridgeStatus {
        let snapshot = self
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(&pid, peer)| (pid, Arc::clone(peer)))
            .collect();
        let mut live = self
            .retired_store
            .retain_unretired(snapshot, |(pid, peer)| {
                (*pid, peer.creation, peer.incarnation.as_str())
            });
        live.retain(|(pid, peer)| process_creation(*pid) == Some(peer.creation));
        let peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|(pid, peer)| {
            !self.is_stopped()
                && !self.proof_revoked.load(Ordering::SeqCst)
                && peer.registered.load(Ordering::SeqCst)
                && peer.ack_sent.load(Ordering::SeqCst)
                && !peer.connection.is_closed()
                && peers
                    .get(pid)
                    .is_some_and(|current| Arc::ptr_eq(current, peer))
        });
        let live_peer_count = live.len();
        let v1_upgrade_required = live
            .iter()
            .any(|(_, peer)| peer.protocol == HandshakeProtocol::V1Legacy);
        let only = (live_peer_count == 1).then(|| &live[0]);
        // 签收只说明管道可用，不是已关联业务 RuntimeKey 的写凭证。
        BridgeStatus {
            attested: false,
            runtime: None,
            incarnation: only.map(|(_, peer)| peer.incarnation.clone()),
            location: only.map(|(_, peer)| peer.location.to_string_lossy().into_owned()),
            peer_pid: only.map(|(pid, _)| *pid),
            live_peer_count,
            v1_upgrade_required,
            last_error: None,
        }
    }
}

fn verify_pipe_peer(pid: u32, expected_creation: u64) -> Result<(), String> {
    if process_creation(pid) != Some(expected_creation) {
        return Err("OpenCode bridge peer generation changed".into());
    }
    let own =
        logon_identity(std::process::id()).ok_or("OpenCode bridge local logon unavailable")?;
    let peer = logon_identity(pid).ok_or("OpenCode bridge peer logon unavailable")?;
    if own != peer || process_creation(pid) != Some(expected_creation) {
        return Err("OpenCode bridge peer is not in the current login session".into());
    }
    Ok(())
}

fn logon_identity(pid: u32) -> Option<(u32, i32, u32)> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenSessionId, TokenStatistics, TOKEN_QUERY, TOKEN_STATISTICS,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    struct Owned(HANDLE);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    // SAFETY: handles are closed on every return; stack outputs match their token information class.
    unsafe {
        let process = Owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut token = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_QUERY, &mut token).ok()?;
        let token = Owned(token);
        let mut stats = TOKEN_STATISTICS::default();
        let mut session = 0u32;
        let mut bytes = 0;
        GetTokenInformation(
            token.0,
            TokenStatistics,
            Some((&mut stats as *mut TOKEN_STATISTICS).cast()),
            std::mem::size_of::<TOKEN_STATISTICS>() as u32,
            &mut bytes,
        )
        .ok()?;
        GetTokenInformation(
            token.0,
            TokenSessionId,
            Some((&mut session as *mut u32).cast()),
            4,
            &mut bytes,
        )
        .ok()?;
        Some((
            session,
            stats.AuthenticationId.HighPart,
            stats.AuthenticationId.LowPart,
        ))
    }
}

#[cfg(test)]
#[path = "windows_bridge_tests.rs"]
mod tests;
