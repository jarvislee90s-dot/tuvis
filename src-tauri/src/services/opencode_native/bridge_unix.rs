use std::collections::HashMap;
use std::io::Write as _;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{oneshot, Mutex};

#[cfg(any(target_os = "macos", test))]
use super::PeerBridgeStatus;
use super::{BridgePaths, BridgeStatus, ConfirmedTarget, OwnershipProof};
use crate::services::opencode_native::bridge_core::{
    generate_nonce_hex, now_ms, parse_handshake_protocol, prepare_incarnation_handoff,
    verify_v2_ready_frame, HandshakeProtocol, NativeCreationState, RetiredIncarnationStore,
    BRIDGE_INCARNATION_RETIRED, BRIDGE_RETIRE_PERSIST_FAILED, BRIDGE_V1_UPGRADE_REQUIRED,
};
use crate::services::opencode_native::discovery::discover;
#[cfg(any(target_os = "macos", test))]
use crate::services::opencode_native::peer_target::VerifiedPeer;
use crate::services::opencode_native::types::{
    codes, DiscoveryInput, NativeError, RuntimeKey, ServiceDescriptor,
};

const MAX_FRAME_BYTES: usize = 64 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);
const RETIRE_NOTIFY_TIMEOUT: Duration = Duration::from_millis(250);
/// XNU `sockaddr_un.sun_path` 上限为 104 字节，保留余量取保守阈值 100 字节。
const MAX_SUN_PATH_BYTES: usize = 100;

type CreationProbe = Arc<dyn Fn(u32) -> NativeCreationState + Send + Sync>;

fn default_creation_probe() -> CreationProbe {
    #[cfg(target_os = "macos")]
    {
        Arc::new(crate::services::opencode_native::bridge_core::native_creation_state_for_pid)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(|_| NativeCreationState::ReadFailure)
    }
}

struct BridgeInner {
    paths: BridgePaths,
    effective_socket: PathBuf,
    fallback_dir: Option<PathBuf>,
    socket_id: (u64, u64),
    token: String,
    input: DiscoveryInput,
    process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>,
    creation_probe: CreationProbe,
    retired_store: RetiredIncarnationStore,
    state: std::sync::Mutex<BridgeState>,
    handoff_lock: Mutex<()>,
    #[cfg(test)]
    hold_handoff: std::sync::Mutex<Option<Arc<(tokio::sync::Notify, tokio::sync::Notify)>>>,
    listener: Mutex<Option<tokio::task::JoinHandle<()>>>,
    stopped: AtomicBool,
    saw_v1_upgrade: AtomicBool,
    #[cfg(test)]
    test_peer_bypass: bool,
}

#[derive(Default)]
struct BridgeState {
    peers: HashMap<u32, Arc<Connection>>,
    last_error: Option<String>,
}

struct Connection {
    id: String,
    runtime: RuntimeKey,
    incarnation: String,
    location: PathBuf,
    peer_pid: u32,
    peer_creation_us: u64,
    protocol: HandshakeProtocol,
    registered: AtomicBool,
    is_closed: AtomicBool,
    writer: Arc<Mutex<OwnedWriteHalf>>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    /// 停止/坏连接关闭信号：reader 的 read_frame 可能永久阻塞，必须能被打断。
    closed: tokio::sync::Notify,
}

/// 生产服务插件桥。`start` 只监听本地 Unix socket；安装/卸载插件由
/// [`crate::services::opencode_native::bridge_install`] 的 GUI 流程负责，本类型不改 OpenCode 配置。
pub struct BridgeRuntime {
    inner: Arc<BridgeInner>,
}

impl BridgeRuntime {
    pub async fn start(
        paths: BridgePaths,
        input: DiscoveryInput,
        process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>,
    ) -> Result<Arc<Self>, String> {
        Self::start_with_retired_store(
            paths,
            input,
            process_fact,
            RetiredIncarnationStore::global(),
        )
        .await
    }

    pub(crate) async fn start_with_retired_store(
        paths: BridgePaths,
        input: DiscoveryInput,
        process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>,
        retired_store: RetiredIncarnationStore,
    ) -> Result<Arc<Self>, String> {
        Self::start_inner(
            paths,
            input,
            process_fact,
            retired_store,
            default_creation_probe(),
            false,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn start_for_test(
        paths: BridgePaths,
        input: DiscoveryInput,
        process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>,
    ) -> Result<Arc<Self>, String> {
        Self::start_inner(
            paths,
            input,
            process_fact,
            RetiredIncarnationStore::in_memory(),
            default_creation_probe(),
            true,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn start_for_test_with_retired(
        paths: BridgePaths,
        input: DiscoveryInput,
        process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>,
        retired_store: RetiredIncarnationStore,
        creation_probe: CreationProbe,
    ) -> Result<Arc<Self>, String> {
        Self::start_inner(
            paths,
            input,
            process_fact,
            retired_store,
            creation_probe,
            true,
        )
        .await
    }

    async fn start_inner(
        paths: BridgePaths,
        input: DiscoveryInput,
        process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>,
        retired_store: RetiredIncarnationStore,
        creation_probe: CreationProbe,
        test_peer_bypass: bool,
    ) -> Result<Arc<Self>, String> {
        #[cfg(not(test))]
        let _ = test_peer_bypass;

        // 1. 准备私有配置目录（拒绝符号链接，强制 0700）。
        ensure_private_dir(&paths.dir)?;

        // 2. 校验 sun_path 字节长度（<= 100 B），超限回退随机化受控 0700 私有临时目录并二次校验 <= 100 B。
        let temp_root = std::env::temp_dir();
        let fallback_roots = [temp_root.as_path(), Path::new("/tmp")];
        let (effective_socket, fallback_dir) =
            prepare_effective_socket_path(&paths.socket, &fallback_roots, current_uid())?;

        // 3. 核验既有端点归属：严禁盲目删掉仍被存活桥占用的 socket 或非 socket 文件。
        if let Err(error) = prepare_socket_path_for_bind(&effective_socket) {
            remove_fallback_dir_if_empty(fallback_dir.as_deref());
            return Err(error);
        }

        // 4. 先 bind 并 chmod 0600，记录本代 socket 的 (dev, ino) 所有权标识。
        let listener = match UnixListener::bind(&effective_socket) {
            Ok(listener) => listener,
            Err(error) => {
                remove_fallback_dir_if_empty(fallback_dir.as_deref());
                return Err(format!("bind bridge socket: {error}"));
            }
        };
        if let Err(error) = set_private_socket(&effective_socket) {
            drop(listener);
            let _ = std::fs::remove_file(&effective_socket);
            remove_fallback_dir_if_empty(fallback_dir.as_deref());
            return Err(error);
        }
        let socket_id = match socket_identity(&effective_socket) {
            Ok(id) => id,
            Err(error) => {
                drop(listener);
                let _ = std::fs::remove_file(&effective_socket);
                remove_fallback_dir_if_empty(fallback_dir.as_deref());
                return Err(error);
            }
        };

        // 5. 复用上次安装的 token，并在 socket 已处于 LISTEN 态后原子写入 bridge.json。
        let token = std::fs::read(&paths.config)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|value| {
                value
                    .get("token")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|token| token.len() >= 32)
            .unwrap_or_else(random_token);
        let config_bytes = match serde_json::to_vec(&json!({
            "socket": effective_socket.to_string_lossy(),
            "token": token,
        })) {
            Ok(bytes) => bytes,
            Err(error) => {
                drop(listener);
                remove_socket_if_owned(&effective_socket, socket_id);
                remove_fallback_dir_if_empty(fallback_dir.as_deref());
                return Err(format!("bridge config: {error}"));
            }
        };
        if let Err(error) = write_private(&paths.config, config_bytes) {
            drop(listener);
            remove_socket_if_owned(&effective_socket, socket_id);
            remove_fallback_dir_if_empty(fallback_dir.as_deref());
            return Err(error);
        }

        // 6. 冷启动时尽力按同源同精度三态探针清理已死亡/换代服务的退役记录。
        let probe_for_prune = Arc::clone(&creation_probe);
        if let Err(error) = retired_store.prune_with_probe(|pid| probe_for_prune(pid)) {
            log::warn!("opencode bridge retired prune skipped: {error}");
        }

        let inner = Arc::new(BridgeInner {
            paths,
            effective_socket,
            fallback_dir,
            socket_id,
            token,
            input,
            process_fact,
            creation_probe,
            retired_store,
            state: std::sync::Mutex::new(BridgeState::default()),
            handoff_lock: Mutex::new(()),
            #[cfg(test)]
            hold_handoff: std::sync::Mutex::new(None),
            listener: Mutex::new(None),
            stopped: AtomicBool::new(false),
            saw_v1_upgrade: AtomicBool::new(false),
            #[cfg(test)]
            test_peer_bypass,
        });
        let runtime = Arc::new(Self {
            inner: Arc::clone(&inner),
        });
        let accept_inner = Arc::clone(&inner);
        let task = tokio::spawn(async move {
            loop {
                if accept_inner.stopped.load(Ordering::SeqCst) {
                    break;
                }
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let inner = Arc::clone(&accept_inner);
                        tokio::spawn(async move {
                            #[cfg(test)]
                            let test_peer_bypass = inner.test_peer_bypass;
                            #[cfg(not(test))]
                            let test_peer_bypass = false;
                            if let Err(error) =
                                handle_connection(inner, stream, test_peer_bypass).await
                            {
                                log::warn!("opencode bridge handshake rejected: {error}");
                            }
                        });
                    }
                    Err(error) => {
                        if accept_inner.stopped.load(Ordering::SeqCst) {
                            break;
                        }
                        log::warn!("opencode bridge accept failed: {error}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        });
        *runtime.inner.listener.lock().await = Some(task);
        Ok(runtime)
    }

    pub async fn shutdown(&self) {
        let _ = self.shutdown_checked().await;
    }

    /// 停服仅删除仍由本代拥有的 socket 文件（核对 `(dev, ino)`），避免旧代迟到误删新代 socket。
    pub async fn shutdown_checked(&self) -> Result<(), String> {
        self.inner.stopped.store(true, Ordering::SeqCst);
        if let Some(task) = self.inner.listener.lock().await.take() {
            task.abort();
            let _ = task.await;
        }
        // accept 的子连接独立运行。先等已过 stopped 检查的交接事务离开，
        // 后续握手在闸内见 stopped 即退出，旧运行时不再能退役重载后的新插件。
        drop(self.inner.handoff_lock.lock().await);
        let active_connections: Vec<Arc<Connection>> = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .peers
            .values()
            .cloned()
            .collect();
        for connection in active_connections {
            self.close_connection(&connection, "bridge stopped").await;
        }
        let result = match std::fs::symlink_metadata(&self.inner.effective_socket) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("OPENCODE_BRIDGE_SOCKET_RELEASE_UNCONFIRMED".into()),
            Ok(metadata) => {
                use std::os::unix::fs::{FileTypeExt, MetadataExt};
                let current_id = (metadata.dev(), metadata.ino());
                if current_id == self.inner.socket_id {
                    match std::fs::remove_file(&self.inner.effective_socket) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(_) => Err("OPENCODE_BRIDGE_SOCKET_RELEASE_UNCONFIRMED".into()),
                    }
                } else if metadata.file_type().is_socket() {
                    // 该路径已被新代 socket 接管：严禁误删新代端点。
                    Ok(())
                } else {
                    // 原 socket 被非 socket 对象（例如目录）替换：不得误删，如实上报未确认。
                    Err("OPENCODE_BRIDGE_SOCKET_RELEASE_UNCONFIRMED".into())
                }
            }
        };
        if result.is_ok() {
            remove_fallback_dir_if_empty(self.inner.fallback_dir.as_deref());
        }
        result
    }

    /// 同步撤销旧握手证明，连接及 socket 的受检释放在闸外执行。
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn revoke_proof(&self) {
        self.inner.stopped.store(true, Ordering::SeqCst);
    }

    pub fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::SeqCst)
    }

    pub fn config_path(&self) -> &Path {
        &self.inner.paths.config
    }

    pub fn socket_path(&self) -> &Path {
        &self.inner.effective_socket
    }

    pub fn plugin_path(&self) -> &Path {
        &self.inner.paths.plugin_file
    }

    pub fn plugin_dir(&self) -> &Path {
        &self.inner.paths.plugin_dir
    }

    pub fn dir(&self) -> &Path {
        &self.inner.paths.dir
    }

    fn live_peers(&self) -> Vec<Arc<Connection>> {
        if self.is_stopped() {
            return Vec::new();
        }
        let active = |c: &&Arc<Connection>| {
            c.registered.load(Ordering::SeqCst) && !c.is_closed.load(Ordering::SeqCst)
        };
        let peers = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peers
            .values()
            .filter(active)
            .cloned()
            .collect::<Vec<_>>();
        let count = peers.len();
        let candidates = self.inner.retired_store.retain_unretired(peers, |c| {
            (c.peer_pid, c.peer_creation_us, c.incarnation.as_str())
        });
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_stopped()
            || state.peers.values().filter(active).count() != count
            || !candidates.iter().all(|c| {
                active(&c)
                    && state
                        .peers
                        .get(&c.peer_pid)
                        .is_some_and(|current| Arc::ptr_eq(current, c))
            })
        {
            return Vec::new();
        }
        candidates
    }

    pub async fn status(&self) -> BridgeStatus {
        let live = self.live_peers();
        let live_peer_count = live.len();
        let has_live_v1 = live
            .iter()
            .any(|c| c.protocol == HandshakeProtocol::V1Legacy);
        let v1_upgrade_required = has_live_v1
            || (live_peer_count == 0 && self.inner.saw_v1_upgrade.load(Ordering::SeqCst));
        let only = (live_peer_count == 1).then(|| &live[0]);
        let attested = only.is_some_and(|c| c.protocol == HandshakeProtocol::V2Nonce);
        BridgeStatus {
            attested,
            runtime: only.map(|c| c.runtime.clone()),
            incarnation: only.map(|c| c.incarnation.clone()),
            location: only.map(|c| c.location.to_string_lossy().into_owned()),
            peer_pid: only.map(|c| c.peer_pid),
            live_peer_count,
            v1_upgrade_required,
            last_error: self
                .inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_error
                .clone(),
        }
    }

    /// 按目标服务 `(pid, creation)` 精确核验单对端桥连接状态。
    ///
    /// 即使多服务同时在线（`live_peer_count > 1`），仍返回目标 `(pid, creation)` 的真实状态，
    /// 不依赖仅在单连接时为真的聚合 `BridgeStatus::attested`。
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn peer_status(&self, peer: VerifiedPeer) -> PeerBridgeStatus {
        if self.inner.stopped.load(Ordering::SeqCst) {
            return PeerBridgeStatus::Disconnected;
        }
        let candidate = {
            let state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state
                .peers
                .get(&peer.pid)
                .filter(|conn| {
                    conn.registered.load(Ordering::SeqCst)
                        && !conn.is_closed.load(Ordering::SeqCst)
                        && conn.peer_creation_us == peer.creation
                })
                .map(|conn| (conn.protocol, conn.incarnation.clone()))
        };
        let Some((protocol, incarnation)) = candidate else {
            return PeerBridgeStatus::Disconnected;
        };
        match protocol {
            HandshakeProtocol::V2Nonce => {
                match self
                    .inner
                    .retired_store
                    .is_retired(peer.pid, peer.creation, &incarnation)
                {
                    Ok(false) => PeerBridgeStatus::ConfirmedV2,
                    // 已退役或退役表查询失败一律保守降级为 Disconnected。
                    Ok(true) | Err(_) => PeerBridgeStatus::Disconnected,
                }
            }
            HandshakeProtocol::V1Legacy => PeerBridgeStatus::V1UpgradeRequired,
        }
    }
}

impl OwnershipProof for BridgeRuntime {
    fn attested(&self) -> bool {
        self.runtime().is_some()
    }

    fn runtime(&self) -> Option<RuntimeKey> {
        let live = self.live_peers();
        match live.as_slice() {
            [only] if only.protocol == HandshakeProtocol::V2Nonce => Some(only.runtime.clone()),
            _ => None,
        }
    }

    fn confirm<'a>(
        &'a self,
        session_id: &'a str,
        directory: &'a Path,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ConfirmedTarget, NativeError>> + Send + 'a>,
    > {
        Box::pin(async move { self.confirm_session(session_id, directory).await })
    }
}

impl BridgeRuntime {
    async fn clear_connection(&self, peer_pid: u32, connection_id: &str, reason: &str) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state
            .peers
            .get(&peer_pid)
            .is_some_and(|c| c.id == connection_id)
        {
            state.peers.remove(&peer_pid);
            state.last_error = Some(reason.to_string());
        }
        recompute_v1_flag(&self.inner, &state);
    }

    /// 断掉坏连接：只清状态而不关 stream 会让插件永远等在这个 socket 上。
    async fn close_connection(&self, connection: &Arc<Connection>, reason: &str) {
        connection.is_closed.store(true, Ordering::SeqCst);
        connection.closed.notify_waiters();
        let mut writer = connection.writer.lock().await;
        let _ = writer.shutdown().await;
        drop(writer);
        self.clear_connection(connection.peer_pid, &connection.id, reason)
            .await;
    }

    /// 面向指定已核验服务对端发起会话确认（WP-4 / R2-WP3 统一接线入口）。
    #[cfg(any(target_os = "macos", test))]
    pub(in crate::services::opencode_native) async fn confirm_session_for(
        &self,
        peer: VerifiedPeer,
        session_id: &str,
        directory: &Path,
    ) -> Result<ConfirmedTarget, NativeError> {
        let connection = {
            let state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state
                .peers
                .get(&peer.pid)
                .filter(|c| {
                    c.peer_creation_us == peer.creation
                        && c.registered.load(Ordering::SeqCst)
                        && !c.is_closed.load(Ordering::SeqCst)
                })
                .cloned()
        }
        .ok_or_else(bridge_unavailable)?;
        self.confirm_with_connection(connection, session_id, directory)
            .await
    }

    async fn confirm_session(
        &self,
        session_id: &str,
        directory: &Path,
    ) -> Result<ConfirmedTarget, NativeError> {
        let connection = {
            let state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut live = state.peers.values().filter(|c| {
                c.registered.load(Ordering::SeqCst) && !c.is_closed.load(Ordering::SeqCst)
            });
            let first = live.next().cloned();
            if live.next().is_some() {
                // 多服务在线时无 `VerifiedPeer` 不得猜测目标服务。
                None
            } else {
                first
            }
        }
        .ok_or_else(bridge_unavailable)?;
        self.confirm_with_connection(connection, session_id, directory)
            .await
    }

    async fn confirm_with_connection(
        &self,
        connection: Arc<Connection>,
        session_id: &str,
        directory: &Path,
    ) -> Result<ConfirmedTarget, NativeError> {
        // v1 插件一律拒绝授予写确认。
        if connection.protocol != HandshakeProtocol::V2Nonce {
            return Err(NativeError::new(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                &format!(
                    "{BRIDGE_V1_UPGRADE_REQUIRED}: legacy v1 bridge plugin cannot confirm writes; restart OpenCode"
                ),
            ));
        }
        // 二次核查持久退役表；DB 错误一律 fail-closed。
        match self.inner.retired_store.is_retired(
            connection.peer_pid,
            connection.peer_creation_us,
            &connection.incarnation,
        ) {
            Ok(false) => {}
            Ok(true) => {
                self.close_connection(&connection, BRIDGE_INCARNATION_RETIRED)
                    .await;
                return Err(NativeError::new(
                    codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                    BRIDGE_INCARNATION_RETIRED,
                ));
            }
            Err(_) => {
                return Err(NativeError::new(
                    codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                    BRIDGE_RETIRE_PERSIST_FAILED,
                ));
            }
        }
        let request_id = random_token();
        let (tx, rx) = oneshot::channel();
        connection
            .pending
            .lock()
            .await
            .insert(request_id.clone(), tx);
        let frame = json!({
            "type": "confirm_session",
            "requestId": request_id,
            "sessionID": session_id,
            "directory": directory.to_string_lossy(),
        });
        let mut line = serde_json::to_vec(&frame)
            .map_err(|error| NativeError::new(codes::OC_RESPONSE_INVALID, &error.to_string()))?;
        line.push(b'\n');
        {
            let mut writer = connection.writer.lock().await;
            if tokio::time::timeout(CONFIRM_TIMEOUT, writer.write_all(&line))
                .await
                .is_err()
            {
                drop(writer);
                connection.pending.lock().await.remove(&request_id);
                self.close_connection(&connection, "bridge write timeout")
                    .await;
                return Err(bridge_unavailable());
            }
        }
        let response = match tokio::time::timeout(CONFIRM_TIMEOUT, rx).await {
            Ok(Ok(value)) => value,
            _ => {
                connection.pending.lock().await.remove(&request_id);
                self.close_connection(&connection, "bridge confirm timeout")
                    .await;
                return Err(bridge_unavailable());
            }
        };
        if response.get("ok").and_then(Value::as_bool) != Some(true) {
            let reason = response
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("target rejected");
            return Err(NativeError::new(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                &format!("bridge rejected target: {reason}"),
            ));
        }
        let target = response.get("session").ok_or_else(bridge_unavailable)?;
        let id = target
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(bridge_unavailable)?;
        if id != session_id {
            return Err(NativeError::new(
                codes::OC_SESSION_MISMATCH,
                "bridge confirmed a different session",
            ));
        }
        let reported = target
            .get("directory")
            .and_then(Value::as_str)
            .ok_or_else(bridge_unavailable)?;
        let expected = canonical(directory).map_err(|_| bridge_unavailable())?;
        let actual = canonical(Path::new(reported)).map_err(|_| bridge_unavailable())?;
        if expected != actual {
            return Err(NativeError::new(
                codes::OC_DIRECTORY_UNRESOLVED,
                "bridge confirmed a different directory",
            ));
        }
        // 回执返回后复核该连接仍未被新代替换或断开。
        let still_current = {
            let state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            !self.inner.stopped.load(Ordering::SeqCst)
                && !connection.is_closed.load(Ordering::SeqCst)
                && state
                    .peers
                    .get(&connection.peer_pid)
                    .is_some_and(|current| Arc::ptr_eq(current, &connection))
        };
        if !still_current {
            return Err(bridge_unavailable());
        }
        Ok(ConfirmedTarget {
            runtime: connection.runtime.clone(),
            incarnation: connection.incarnation.clone(),
            location: actual,
        })
    }

    /// 供统一逐窗管道使用的绑定连接 pin 确认入口（不改变既有 `confirm_session_for` 返回类型）。
    #[cfg(target_os = "macos")]
    pub(in crate::services::opencode_native) async fn confirm_session_for_pin(
        &self,
        peer: VerifiedPeer,
        session_id: &str,
        directory: &Path,
    ) -> Result<
        MacosBridgeConfirmation,
        crate::services::opencode_native::bridge_core::BridgeConfirmError,
    > {
        use crate::services::opencode_native::bridge_core::BridgeConfirmError;
        let expected =
            canonical(directory).map_err(|_| BridgeConfirmError::SessionDirectoryInvalid)?;
        let connection = {
            let state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state
                .peers
                .get(&peer.pid)
                .filter(|c| {
                    c.peer_creation_us == peer.creation
                        && c.registered.load(Ordering::SeqCst)
                        && !c.is_closed.load(Ordering::SeqCst)
                })
                .cloned()
        }
        .ok_or(BridgeConfirmError::PeerAbsent)?;
        if connection.protocol != HandshakeProtocol::V2Nonce {
            return Err(BridgeConfirmError::SessionNotConfirmed);
        }
        if !matches!(
            self.inner
                .retired_store
                .is_retired(peer.pid, peer.creation, &connection.incarnation),
            Ok(false)
        ) {
            return Err(BridgeConfirmError::PeerChanged);
        }
        let target = self
            .confirm_with_connection(Arc::clone(&connection), session_id, &expected)
            .await
            .map_err(|error| {
                let msg = error.message.as_str();
                if msg.contains(BRIDGE_INCARNATION_RETIRED)
                    || msg.contains(BRIDGE_RETIRE_PERSIST_FAILED)
                {
                    BridgeConfirmError::PeerChanged
                } else if error.code == codes::OC_SESSION_MISMATCH
                    || error.code == codes::OC_DIRECTORY_UNRESOLVED
                    || msg.contains("bridge rejected target")
                    || msg.contains(BRIDGE_V1_UPGRADE_REQUIRED)
                {
                    BridgeConfirmError::SessionNotConfirmed
                } else {
                    BridgeConfirmError::ReplyUnavailable
                }
            })?;
        let pin = MacosBridgeConfirmation {
            peer_pid: peer.pid,
            peer_creation_us: peer.creation,
            connection,
            session_id: session_id.to_owned(),
            directory: target.location,
        };
        if !self.confirmation_current(&pin) {
            return Err(BridgeConfirmError::PeerChanged);
        }
        Ok(pin)
    }

    #[cfg(target_os = "macos")]
    pub(in crate::services::opencode_native) fn confirmation_current(
        &self,
        pin: &MacosBridgeConfirmation,
    ) -> bool {
        if !matches!(
            self.inner.retired_store.is_retired(
                pin.peer_pid,
                pin.peer_creation_us,
                &pin.connection.incarnation,
            ),
            Ok(false)
        ) {
            return false;
        }
        self.confirmation_attached(pin)
    }

    /// 事务中只检查原连接存续，不能重新进入已持有的 DeviceStore。
    /// 完整撤销表检查仍由事务外的桥确认和发包终验执行。
    #[cfg(target_os = "macos")]
    pub(in crate::services::opencode_native) fn confirmation_attached(
        &self,
        pin: &MacosBridgeConfirmation,
    ) -> bool {
        if self.inner.stopped.load(Ordering::SeqCst)
            || pin.connection.protocol != HandshakeProtocol::V2Nonce
            || !pin.connection.registered.load(Ordering::SeqCst)
            || pin.connection.is_closed.load(Ordering::SeqCst)
            || (self.inner.creation_probe)(pin.peer_pid)
                != NativeCreationState::Alive(pin.peer_creation_us)
        {
            return false;
        }
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        !self.inner.stopped.load(Ordering::SeqCst)
            && !pin.connection.is_closed.load(Ordering::SeqCst)
            && state
                .peers
                .get(&pin.peer_pid)
                .is_some_and(|current| Arc::ptr_eq(current, &pin.connection))
    }

    #[cfg(target_os = "macos")]
    pub(in crate::services::opencode_native) fn confirmation_matches(
        &self,
        pin: &MacosBridgeConfirmation,
        session_id: &str,
        canonical_directory: &Path,
    ) -> bool {
        if pin.session_id != session_id {
            return false;
        }
        let Ok(expected) = canonical(canonical_directory) else {
            return false;
        };
        pin.directory == expected && self.confirmation_current(pin)
    }
}

/// 绑定特定 Unix 桥连接与插件代际的确认结果（与 Windows 逐窗管道同契约）。
#[cfg(target_os = "macos")]
pub(in crate::services::opencode_native) struct MacosBridgeConfirmation {
    peer_pid: u32,
    peer_creation_us: u64,
    connection: Arc<Connection>,
    session_id: String,
    directory: PathBuf,
}

fn recompute_v1_flag(inner: &BridgeInner, state: &BridgeState) {
    let any_v1 = state.peers.values().any(|c| {
        c.registered.load(Ordering::SeqCst)
            && !c.is_closed.load(Ordering::SeqCst)
            && c.protocol == HandshakeProtocol::V1Legacy
    });
    if any_v1 {
        inner.saw_v1_upgrade.store(true, Ordering::SeqCst);
    } else if state.peers.values().any(|c| {
        c.registered.load(Ordering::SeqCst)
            && !c.is_closed.load(Ordering::SeqCst)
            && c.protocol == HandshakeProtocol::V2Nonce
    }) {
        inner.saw_v1_upgrade.store(false, Ordering::SeqCst);
    }
}

/// 注册已认证连接。停止检查与发布必须在同一状态锁临界区内完成。
fn register_connection(inner: &BridgeInner, connection: &Arc<Connection>) -> Result<(), String> {
    let mut state = inner
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if inner.stopped.load(Ordering::SeqCst) {
        return Err("bridge stopped before registration".into());
    }
    if let Some(existing) = state.peers.get(&connection.peer_pid) {
        // 无论旧 v2 是否已瞬断，v1 一律不得取代或退役 v2 代际。
        if existing.peer_creation_us == connection.peer_creation_us
            && existing.protocol == HandshakeProtocol::V2Nonce
            && connection.protocol == HandshakeProtocol::V1Legacy
        {
            return Err(format!(
                "{BRIDGE_V1_UPGRADE_REQUIRED}: v1 plugin cannot displace v2 connection"
            ));
        }
    }
    state
        .peers
        .insert(connection.peer_pid, Arc::clone(connection));
    if connection.protocol == HandshakeProtocol::V1Legacy {
        inner.saw_v1_upgrade.store(true, Ordering::SeqCst);
        state.last_error = Some(BRIDGE_V1_UPGRADE_REQUIRED.to_string());
    } else {
        recompute_v1_flag(inner, &state);
        if !inner.saw_v1_upgrade.load(Ordering::SeqCst) {
            state.last_error = None;
        }
    }
    Ok(())
}

async fn write_json_line(
    writer: &Arc<Mutex<OwnedWriteHalf>>,
    value: &Value,
    timeout: Duration,
) -> Result<(), String> {
    let mut line = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    line.push(b'\n');
    let mut guard = writer.lock().await;
    tokio::time::timeout(timeout, guard.write_all(&line))
        .await
        .map_err(|_| "bridge write timeout".to_string())?
        .map_err(|e| format!("bridge write: {e}"))
}

async fn handle_connection(
    inner: Arc<BridgeInner>,
    stream: UnixStream,
    test_peer_bypass: bool,
) -> Result<(), String> {
    let fd = stream.as_raw_fd();
    let (read_half, write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let writer = Arc::new(Mutex::new(write_half));
    let hello_line = read_frame(&mut reader, Some(HANDSHAKE_TIMEOUT)).await?;
    let hello: Value =
        serde_json::from_slice(&hello_line).map_err(|e| format!("bridge hello invalid: {e}"))?;
    if hello.get("type").and_then(Value::as_str) != Some("hello") {
        return Err("bridge first frame is not hello".into());
    }
    let protocol = parse_handshake_protocol(&hello)?;
    let token = hello
        .get("token")
        .and_then(Value::as_str)
        .ok_or("bridge token missing")?;
    if token != inner.token {
        return Err("bridge token mismatch".into());
    }
    let incarnation = hello
        .get("incarnation")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .ok_or("bridge incarnation missing")?
        .to_string();
    let location = hello
        .get("location")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or("bridge location missing")?
        .to_string();

    let descriptor = discover(
        &inner.input,
        &|path| {
            std::fs::read(path).map_err(|_| {
                NativeError::new(
                    codes::OC_SERVICE_NOT_REGISTERED,
                    "opencode background service is not registered",
                )
            })
        },
        &*inner.process_fact,
    )
    .map_err(|error| format!("service discovery: {}", error.message))?;

    let peer = if test_peer_bypass {
        let pid = peer::peer_pid(fd).unwrap_or_else(std::process::id);
        let creation_us = match (inner.creation_probe)(pid) {
            NativeCreationState::Alive(us) => us,
            NativeCreationState::NoSuchProcess | NativeCreationState::ReadFailure => {
                return Err("bridge test peer creation unavailable".into());
            }
        };
        PeerIdentity {
            pid,
            uid: current_uid(),
            started_at_ms: descriptor.runtime.started_at_ms,
            creation_us,
            executable: PathBuf::from("opencode"),
        }
    } else {
        let inspected = peer::inspect(fd, &*inner.process_fact)?;
        verify_peer(&inspected, &descriptor)?;
        inspected
    };

    // 预查持久退役表：已退役的旧代际（无论 v1/v2）在进入挑战前即拒绝。
    let already_retired = inner
        .retired_store
        .is_retired(peer.pid, peer.creation_us, &incarnation)
        .map_err(|error| format!("{BRIDGE_RETIRE_PERSIST_FAILED}: query failed: {error}"))?;
    if already_retired {
        let error = format!("{BRIDGE_INCARNATION_RETIRED}: plugin generation is retired");
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let has_live_v2 = state.peers.values().any(|conn| {
            conn.registered.load(Ordering::SeqCst)
                && !conn.is_closed.load(Ordering::SeqCst)
                && conn.protocol == HandshakeProtocol::V2Nonce
        });
        if !has_live_v2 {
            state.last_error = Some(error.clone());
        }
        return Err(error);
    }

    // v2 强制挑战握手：prepare -> ready(nonce)。
    let nonce = if protocol == HandshakeProtocol::V2Nonce {
        let nonce = generate_nonce_hex();
        write_json_line(
            &writer,
            &json!({ "type": "prepare", "nonce": nonce }),
            HANDSHAKE_TIMEOUT,
        )
        .await?;
        let ready_line = read_frame(&mut reader, Some(HANDSHAKE_TIMEOUT)).await?;
        let ready: Value = serde_json::from_slice(&ready_line)
            .map_err(|e| format!("bridge ready invalid: {e}"))?;
        if !verify_v2_ready_frame(&ready, &nonce) {
            return Err("bridge ready nonce mismatch".into());
        }
        Some(nonce)
    } else {
        None
    };

    // 串行化代际交接：仅在 check + 落库退役 + 状态槽发布期间持有 handoff_lock，
    // 绝不跨网络发送 `registered` 持锁；未提交候选（registered=false）不得被退役。
    let (previous, handoff, connection) = {
        let _handoff = tokio::time::timeout(HANDSHAKE_TIMEOUT, inner.handoff_lock.lock())
            .await
            .map_err(|_| "bridge handoff timeout".to_string())?;
        if inner.stopped.load(Ordering::SeqCst) {
            return Err("bridge stopped before registration".into());
        }
        let previous = {
            let state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.peers.get(&peer.pid).cloned()
        };
        if let Some(prev) = previous.as_ref() {
            // 无论旧 v2 是否已瞬断，v1 一律不得取代或退役 v2 代际。
            if prev.peer_creation_us == peer.creation_us
                && prev.protocol == HandshakeProtocol::V2Nonce
                && protocol == HandshakeProtocol::V1Legacy
            {
                return Err(format!(
                    "{BRIDGE_V1_UPGRADE_REQUIRED}: v1 plugin cannot displace v2 connection"
                ));
            }
        }
        let old_incarnation = previous
            .as_ref()
            .filter(|prev| {
                prev.peer_creation_us == peer.creation_us
                    && prev.registered.load(Ordering::SeqCst)
                    && prev.incarnation != incarnation
            })
            .map(|prev| prev.incarnation.as_str());

        #[cfg(test)]
        {
            let hold = inner.hold_handoff.lock().unwrap().take();
            if let Some(hold) = hold {
                hold.0.notify_one();
                hold.1.notified().await;
            }
        }
        if inner.stopped.load(Ordering::SeqCst) {
            return Err("bridge stopped before handoff".into());
        }
        let handoff = prepare_incarnation_handoff(
            &inner.retired_store,
            peer.pid,
            peer.creation_us,
            old_incarnation,
            &incarnation,
            now_ms(),
            protocol,
        )?;

        let pending = Arc::new(Mutex::new(HashMap::new()));
        let connection = Arc::new(Connection {
            id: random_token(),
            runtime: descriptor.runtime.clone(),
            incarnation: incarnation.clone(),
            location: PathBuf::from(&location),
            peer_pid: peer.pid,
            peer_creation_us: peer.creation_us,
            protocol,
            registered: AtomicBool::new(false),
            is_closed: AtomicBool::new(false),
            writer: Arc::clone(&writer),
            pending: Arc::clone(&pending),
            closed: tokio::sync::Notify::new(),
        });

        // 先写入状态槽（此时 registered=false，尚不可确认），发送 registered 回执成功后才翻转为 true。
        register_connection(&inner, &connection)?;
        (previous, handoff, connection)
    };
    let retired_old = handoff.retired_old
        && previous.as_ref().is_some_and(|old| {
            old.peer_creation_us == peer.creation_us
                && old.registered.load(Ordering::SeqCst)
                && old.incarnation != incarnation
        });
    let ack = match nonce {
        Some(ref nonce) => json!({
            "type": "registered",
            "nonce": nonce,
            "runtime": descriptor.runtime,
            "location": location,
        }),
        None => json!({
            "type": "registered",
            "runtime": descriptor.runtime,
            "location": location,
            "readOnly": true,
            "upgradeRequired": true,
        }),
    };
    // 网络发送不持交接锁。回执回来后只允许当前连接提交自己的在途修订。
    let registration: Result<(), String> = async {
        write_json_line(&writer, &ack, HANDSHAKE_TIMEOUT).await?;
        let _handoff = inner.handoff_lock.lock().await;
        let current = || {
            !inner.stopped.load(Ordering::SeqCst)
                && !connection.is_closed.load(Ordering::SeqCst)
                && inner
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .peers
                    .get(&peer.pid)
                    .is_some_and(|cur| Arc::ptr_eq(cur, &connection))
        };
        if current() {
            handoff.confirm(
                &inner.retired_store,
                peer.pid,
                peer.creation_us,
                &incarnation,
            )?;
            if current() {
                connection.registered.store(true, Ordering::SeqCst);
                return Ok(());
            }
        }
        Err("bridge stopped before registration commit".into())
    }
    .await;
    if let Err(error) = registration {
        connection.is_closed.store(true, Ordering::SeqCst);
        {
            let mut state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state
                .peers
                .get(&peer.pid)
                .is_some_and(|cur| Arc::ptr_eq(cur, &connection))
            {
                state.peers.remove(&peer.pid);
            }
            recompute_v1_flag(&inner, &state);
        }
        if let Some(prev) = previous {
            if prev.id != connection.id {
                prev.is_closed.store(true, Ordering::SeqCst);
                if retired_old {
                    let _ = write_json_line(
                        &prev.writer,
                        &json!({ "type": "retire" }),
                        RETIRE_NOTIFY_TIMEOUT,
                    )
                    .await;
                }
                prev.closed.notify_waiters();
                let mut prev_writer = prev.writer.lock().await;
                let _ = prev_writer.shutdown().await;
            }
        }
        return Err(error);
    }
    {
        let mut state = inner.state.lock().unwrap();
        recompute_v1_flag(&inner, &state);
        if !inner.saw_v1_upgrade.load(Ordering::SeqCst)
            && state.last_error.as_deref() == Some(BRIDGE_V1_UPGRADE_REQUIRED)
        {
            state.last_error = None;
        }
    }

    // 若成功交接并替换了旧连接，尽力通知旧连接退役后主动关闭写半端。
    if let Some(prev) = previous {
        if prev.id != connection.id {
            prev.is_closed.store(true, Ordering::SeqCst);
            if retired_old {
                let _ = write_json_line(
                    &prev.writer,
                    &json!({ "type": "retire" }),
                    RETIRE_NOTIFY_TIMEOUT,
                )
                .await;
            }
            prev.closed.notify_waiters();
            let mut prev_writer = prev.writer.lock().await;
            let _ = prev_writer.shutdown().await;
        }
    }

    let inner_for_reader = Arc::clone(&inner);
    let connection_for_reader = Arc::clone(&connection);
    tokio::spawn(async move {
        let closed = connection_for_reader.closed.notified();
        tokio::pin!(closed);
        closed.as_mut().enable();
        if !connection_for_reader.is_closed.load(Ordering::SeqCst) {
            loop {
                let frame = tokio::select! {
                    frame = read_frame(&mut reader, None) => match frame {
                        Ok(frame) => frame,
                        Err(_) => break,
                    },
                    _ = &mut closed => break,
                };
                let Ok(value) = serde_json::from_slice::<Value>(&frame) else {
                    continue;
                };
                if value.get("type").and_then(Value::as_str) != Some("confirm_session_result") {
                    continue;
                }
                let Some(request_id) = value.get("requestId").and_then(Value::as_str) else {
                    continue;
                };
                let sender = connection_for_reader
                    .pending
                    .lock()
                    .await
                    .remove(request_id);
                if let Some(sender) = sender {
                    let _ = sender.send(value);
                }
            }
        }
        connection_for_reader
            .is_closed
            .store(true, Ordering::SeqCst);
        // 只有仍是本连接 id 时才清；同 incarnation 的新连接不能被旧 reader 迟到 EOF 清掉。
        let mut state = inner_for_reader
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state
            .peers
            .get(&connection_for_reader.peer_pid)
            .is_some_and(|c| c.id == connection_for_reader.id)
        {
            state.peers.remove(&connection_for_reader.peer_pid);
            state.last_error = Some("bridge disconnected".into());
        }
        recompute_v1_flag(&inner_for_reader, &state);
    });
    Ok(())
}

async fn read_frame(
    reader: &mut BufReader<OwnedReadHalf>,
    timeout: Option<Duration>,
) -> Result<Vec<u8>, String> {
    let mut line = Vec::new();
    let read = match timeout {
        Some(timeout) => tokio::time::timeout(timeout, reader.read_until(b'\n', &mut line))
            .await
            .map_err(|_| "bridge frame timeout".to_string())?
            .map_err(|error| format!("bridge read: {error}"))?,
        None => reader
            .read_until(b'\n', &mut line)
            .await
            .map_err(|error| format!("bridge read: {error}"))?,
    };
    if read == 0 {
        return Err("bridge closed".into());
    }
    if line.len() > MAX_FRAME_BYTES {
        return Err("bridge frame too large".into());
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    Ok(line)
}

#[derive(Debug)]
struct PeerIdentity {
    pid: u32,
    uid: u32,
    started_at_ms: i64,
    creation_us: u64,
    executable: PathBuf,
}

fn verify_peer(peer: &PeerIdentity, descriptor: &ServiceDescriptor) -> Result<(), String> {
    if peer.pid != descriptor.runtime.pid {
        return Err(format!(
            "bridge peer pid {} does not match registered service pid {}",
            peer.pid, descriptor.runtime.pid
        ));
    }
    if peer.started_at_ms != descriptor.runtime.started_at_ms {
        return Err("bridge peer start time does not match registration".into());
    }
    if peer.uid != current_uid() {
        return Err("bridge peer uid is not the current user".into());
    }
    let name = peer
        .executable
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if name != "opencode" {
        return Err(format!(
            "bridge peer executable is not the opencode binary: {}",
            peer.executable.display()
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod peer {
    use std::ffi::CStr;
    use std::os::fd::RawFd;
    use std::path::PathBuf;

    use super::PeerIdentity;
    use crate::services::opencode_native::macos_process::{
        process_creation_us, ProcessFactPrecision,
    };

    const LOCAL_PEERPID: libc::c_int = 0x002;

    pub(super) fn peer_pid(fd: RawFd) -> Option<u32> {
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                LOCAL_PEERPID,
                &mut pid as *mut _ as *mut libc::c_void,
                &mut len,
            )
        };
        (rc == 0 && pid > 0).then_some(pid as u32)
    }

    pub(super) fn inspect(
        fd: RawFd,
        process_fact: &dyn Fn(u32) -> Option<i64>,
    ) -> Result<PeerIdentity, String> {
        let pid = peer_pid(fd).ok_or_else(|| "bridge peer pid unavailable".to_string())?;
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
            return Err("bridge peer credentials unavailable".into());
        }
        let creation_us = match process_creation_us(pid) {
            ProcessFactPrecision::Alive(us) => us,
            ProcessFactPrecision::NoSuchProcess | ProcessFactPrecision::ReadFailure => {
                return Err("bridge peer microsecond creation time unavailable".into());
            }
        };
        let started_at_ms = process_fact(pid)
            .ok_or_else(|| "bridge peer process start time unavailable".to_string())?;
        let mut buf = vec![0u8; 4096];
        let path_len = unsafe {
            libc::proc_pidpath(
                pid as libc::pid_t,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len() as u32,
            )
        };
        if path_len <= 0 || (path_len as usize) >= buf.len() {
            return Err("bridge peer executable unavailable".into());
        }
        let executable = CStr::from_bytes_until_nul(&buf[..=path_len as usize])
            .map_err(|_| "bridge peer executable unavailable".to_string())?
            .to_string_lossy()
            .into_owned();
        Ok(PeerIdentity {
            pid,
            uid,
            started_at_ms,
            creation_us,
            executable: PathBuf::from(executable),
        })
    }
}

#[cfg(not(target_os = "macos"))]
mod peer {
    use std::os::fd::RawFd;
    use std::path::PathBuf;

    use super::PeerIdentity;

    pub(super) fn peer_pid(_fd: RawFd) -> Option<u32> {
        None
    }

    pub(super) fn inspect(
        _fd: RawFd,
        _process_fact: &dyn Fn(u32) -> Option<i64>,
    ) -> Result<PeerIdentity, String> {
        Err("openCode bridge peer identity is only implemented on macOS".into())
    }

    #[allow(dead_code)]
    fn _keep_path_type() -> Option<PathBuf> {
        None
    }
}

/// 校验 Unix socket 路径 UTF-8/系统字节长度（保守阈值 <= 100 字节）。
///
/// 若默认路径超限，则在 `fallback_roots` 中选取私有目录 `tuvis-ocb-<12hex>/b.sock`
/// 并**二次校验回退后的完整路径字节长度 <= 100**；全部超限时报错拒绝。
#[cfg(test)]
fn resolve_socket_path_with_roots(
    requested: &Path,
    fallback_roots: &[&Path],
    uid: u32,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    use std::os::unix::ffi::OsStrExt;
    if requested.as_os_str().as_bytes().len() <= MAX_SUN_PATH_BYTES {
        return Ok((requested.to_path_buf(), None));
    }
    let mut hasher = Sha256::new();
    hasher.update(requested.as_os_str().as_bytes());
    hasher.update([0u8]);
    hasher.update(uid.to_le_bytes());
    let digest = hasher.finalize();
    let tag: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    let dir_name = format!("tuvis-ocb-{tag}");
    for root in fallback_roots {
        let dir = root.join(&dir_name);
        let candidate = dir.join("b.sock");
        if candidate.as_os_str().as_bytes().len() <= MAX_SUN_PATH_BYTES {
            return Ok((candidate, Some(dir)));
        }
    }
    Err(format!(
        "OPENCODE_BRIDGE_SOCKET_PATH_TOO_LONG: socket path exceeds {MAX_SUN_PATH_BYTES} bytes and no fallback root fits"
    ))
}

/// 解析并创建实际监听 socket 路径：超限时使用带随机后缀的 `0700` 专属目录并重试，
/// 防止 `/tmp` 确定性目录名被同机其他用户抢占 DoS，创建后复核 `!is_symlink && is_dir && uid == euid`。
fn prepare_effective_socket_path(
    requested: &Path,
    fallback_roots: &[&Path],
    uid: u32,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if requested.as_os_str().as_bytes().len() <= MAX_SUN_PATH_BYTES {
        return Ok((requested.to_path_buf(), None));
    }
    let mut hasher = Sha256::new();
    hasher.update(requested.as_os_str().as_bytes());
    hasher.update([0u8]);
    hasher.update(uid.to_le_bytes());
    let digest = hasher.finalize();
    let prefix: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    for _ in 0..8 {
        let mut rand_bytes = [0u8; 4];
        rand::fill(&mut rand_bytes);
        let rand_hex: String = rand_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let dir_name = format!("tuvis-ocb-{prefix}-{rand_hex}");
        for root in fallback_roots {
            let dir = root.join(&dir_name);
            let candidate = dir.join("b.sock");
            if candidate.as_os_str().as_bytes().len() > MAX_SUN_PATH_BYTES {
                continue;
            }
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {
                    let meta = std::fs::symlink_metadata(&dir)
                        .map_err(|e| format!("bridge fallback dir stat: {e}"))?;
                    if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != uid {
                        let _ = std::fs::remove_dir(&dir);
                        return Err(
                            "OPENCODE_BRIDGE_DIR_INVALID: fallback directory verification failed"
                                .into(),
                        );
                    }
                    return Ok((candidate, Some(dir)));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("bridge fallback dir create: {error}")),
            }
        }
    }
    Err(format!(
        "OPENCODE_BRIDGE_SOCKET_PATH_TOO_LONG: socket path exceeds {MAX_SUN_PATH_BYTES} bytes and no secure fallback dir succeeded"
    ))
}

/// 在 bind 前检查既有端点：存活 socket 严禁覆盖/删除，非 socket 对象严禁盲删。
fn prepare_socket_path_for_bind(socket: &Path) -> Result<(), String> {
    use std::os::unix::fs::FileTypeExt;
    let metadata = match std::fs::symlink_metadata(socket) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("inspect bridge socket: {error}")),
    };
    if !metadata.file_type().is_socket() {
        return Err(
            "OPENCODE_BRIDGE_ENDPOINT_NOT_SOCKET: existing path is not a Unix socket".into(),
        );
    }
    match std::os::unix::net::UnixStream::connect(socket) {
        Ok(_) => Err("OPENCODE_BRIDGE_ENDPOINT_OWNED: another live bridge owns this socket".into()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            ) =>
        {
            match std::fs::remove_file(socket) {
                Ok(()) => Ok(()),
                Err(remove_err) if remove_err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(remove_err) => Err(format!("remove stale socket: {remove_err}")),
            }
        }
        Err(error) => Err(format!("probe existing bridge socket: {error}")),
    }
}

fn socket_identity(socket: &Path) -> Result<(u64, u64), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(socket).map_err(|e| format!("stat bridge socket: {e}"))?;
    Ok((meta.dev(), meta.ino()))
}

fn remove_socket_if_owned(socket: &Path, expected_id: (u64, u64)) {
    if let Ok(current_id) = socket_identity(socket) {
        if current_id == expected_id {
            let _ = std::fs::remove_file(socket);
        }
    }
}

/// 仅以非递归 `remove_dir` 清理空回退目录，绝不误删非空目录或他代文件。
fn remove_fallback_dir_if_empty(fallback_dir: Option<&Path>) {
    if let Some(dir) = fallback_dir {
        let _ = std::fs::remove_dir(dir);
    }
}

#[cfg(unix)]
fn current_uid() -> u32 {
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

fn bridge_unavailable() -> NativeError {
    NativeError::new(
        codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
        "OpenCode bridge is not attested for this session",
    )
}

fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize()
}

fn random_token() -> String {
    let mut bytes = [0u8; 24];
    rand::fill(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err("OPENCODE_BRIDGE_DIR_INVALID: bridge directory is redirected".into());
            }
            if meta.uid() != current_uid() {
                return Err(
                    "OPENCODE_BRIDGE_DIR_OWNER_MISMATCH: bridge directory owned by another user"
                        .into(),
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .map_err(|e| format!("bridge dir: {e}"))?;
            let meta =
                std::fs::symlink_metadata(path).map_err(|e| format!("bridge dir stat: {e}"))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err("OPENCODE_BRIDGE_DIR_INVALID: bridge directory is redirected".into());
            }
            if meta.uid() != current_uid() {
                return Err(
                    "OPENCODE_BRIDGE_DIR_OWNER_MISMATCH: bridge directory owned by another user"
                        .into(),
                );
            }
        }
        Err(error) => return Err(format!("bridge dir stat: {error}")),
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("bridge dir permissions: {e}"))?;
    Ok(())
}

fn set_private_socket(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("bridge socket permissions: {e}"))?;
    Ok(())
}

fn write_private(path: &Path, bytes: Vec<u8>) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = path.with_file_name(format!(
        ".bridge-config-{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|e| format!("bridge config open temp: {e}"))?;
    let write_res = file.write_all(&bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(error) = write_res {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("bridge config write: {error}"));
    }
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("bridge config rename: {error}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn isolated_shutdown_runtime() -> (tempfile::TempDir, Arc<BridgeRuntime>) {
        let temp = tempfile::Builder::new()
            .prefix("tuvis-bridge-shutdown-")
            .tempdir_in("/tmp")
            .unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let runtime = BridgeRuntime::start_for_test(
            paths,
            DiscoveryInput {
                state_file: temp.path().join("service.json"),
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_| None),
        )
        .await
        .unwrap();
        (temp, runtime)
    }

    async fn send_json_line(write: &mut tokio::net::unix::OwnedWriteHalf, value: Value) {
        write
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn read_json_line(reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>) -> Value {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.unwrap();
        assert!(n > 0, "unexpected EOF waiting for bridge frame");
        serde_json::from_str(line.trim()).unwrap()
    }

    async fn connect_v2(
        socket: &Path,
        token: &str,
        incarnation: &str,
        project: &Path,
    ) -> (
        BufReader<tokio::net::unix::OwnedReadHalf>,
        tokio::net::unix::OwnedWriteHalf,
        Value,
    ) {
        let stream = UnixStream::connect(socket).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        send_json_line(
            &mut write,
            json!({
                "type": "hello",
                "protocol": 2,
                "token": token,
                "incarnation": incarnation,
                "location": project,
            }),
        )
        .await;
        let prepare = read_json_line(&mut reader).await;
        assert_eq!(prepare["type"], "prepare", "{prepare}");
        let nonce = prepare["nonce"].as_str().unwrap().to_string();
        send_json_line(&mut write, json!({ "type": "ready", "nonce": nonce })).await;
        let ack = read_json_line(&mut reader).await;
        assert_eq!(ack["type"], "registered", "{ack}");
        assert_eq!(ack["nonce"].as_str(), Some(nonce.as_str()));
        (reader, write, ack)
    }

    #[tokio::test]
    async fn shutdown_checked_removes_socket_and_returns_success() {
        let (_temp, runtime) = isolated_shutdown_runtime().await;
        let socket = runtime.socket_path().to_path_buf();
        assert!(socket.exists());

        assert_eq!(runtime.shutdown_checked().await, Ok(()));
        assert!(!socket.exists());
    }

    #[tokio::test]
    async fn shutdown_checked_returns_success_when_socket_is_missing() {
        let (_temp, runtime) = isolated_shutdown_runtime().await;
        std::fs::remove_file(runtime.socket_path()).unwrap();

        assert_eq!(runtime.shutdown_checked().await, Ok(()));
    }

    #[tokio::test]
    async fn shutdown_checked_reports_unconfirmed_release_when_removal_fails() {
        let (_temp, runtime) = isolated_shutdown_runtime().await;
        let socket = runtime.socket_path().to_path_buf();
        std::fs::remove_file(&socket).unwrap();
        std::fs::create_dir(&socket).unwrap();

        assert_eq!(
            runtime.shutdown_checked().await,
            Err("OPENCODE_BRIDGE_SOCKET_RELEASE_UNCONFIRMED".to_string())
        );
        assert!(socket.is_dir());
    }

    #[test]
    fn socket_path_fallback_enforces_100_byte_limit() {
        let short = Path::new("/tmp/tuvis-short/bridge.sock");
        let (eff, fallback) = resolve_socket_path_with_roots(short, &[Path::new("/tmp")], 501)
            .expect("short path stays as-is");
        assert_eq!(eff, short);
        assert!(fallback.is_none());

        let long_path = format!("/Users/{}/bridge/bridge.sock", "a".repeat(120));
        let (eff, fallback) =
            resolve_socket_path_with_roots(Path::new(&long_path), &[Path::new("/tmp")], 501)
                .expect("fallback to /tmp");
        assert!(fallback.is_some());
        assert!(eff.to_string_lossy().len() <= MAX_SUN_PATH_BYTES);
        assert!(eff.to_string_lossy().starts_with("/tmp/tuvis-ocb-"));

        let too_long_root = format!("/{}", "r".repeat(110));
        let err = resolve_socket_path_with_roots(
            Path::new(&long_path),
            &[Path::new(&too_long_root)],
            501,
        )
        .unwrap_err();
        assert!(
            err.starts_with("OPENCODE_BRIDGE_SOCKET_PATH_TOO_LONG"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn long_socket_path_starts_and_writes_effective_socket_to_config() {
        let temp = tempfile::Builder::new()
            .prefix("tuvis-long-")
            .tempdir_in("/tmp")
            .unwrap();
        let nested = temp.path().join("x".repeat(95)).join("bridge");
        let paths = BridgePaths::in_dir(nested);
        assert!(paths.socket.to_string_lossy().len() > MAX_SUN_PATH_BYTES);

        let runtime = BridgeRuntime::start_for_test(
            paths.clone(),
            DiscoveryInput {
                state_file: temp.path().join("service.json"),
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_| None),
        )
        .await
        .expect("long socket path must fall back cleanly");
        let eff = runtime.socket_path().to_path_buf();
        assert!(eff.to_string_lossy().len() <= MAX_SUN_PATH_BYTES);
        assert!(eff.exists());
        let cfg: Value = serde_json::from_slice(&std::fs::read(&paths.config).unwrap()).unwrap();
        assert_eq!(cfg["socket"].as_str(), Some(eff.to_string_lossy().as_ref()));

        runtime.shutdown_checked().await.unwrap();
        assert!(!eff.exists());
        if let Some(parent) = eff.parent() {
            assert!(!parent.exists(), "fallback dir must be removed on shutdown");
        }
    }

    #[tokio::test]
    async fn long_socket_path_cleans_up_fallback_dir_on_shutdown() {
        let temp = tempfile::Builder::new()
            .prefix("tuvis-fb-clean-")
            .tempdir_in("/tmp")
            .unwrap();
        let nested = temp.path().join("z".repeat(95)).join("bridge");
        let paths = BridgePaths::in_dir(nested);
        assert!(paths.socket.to_string_lossy().len() > MAX_SUN_PATH_BYTES);

        let runtime = BridgeRuntime::start_for_test(
            paths.clone(),
            DiscoveryInput {
                state_file: temp.path().join("service.json"),
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_| None),
        )
        .await
        .expect("long socket path must start with fallback dir");
        let fallback_dir = runtime
            .inner
            .fallback_dir
            .clone()
            .expect("fallback_dir must be recorded for long socket path");
        assert!(
            fallback_dir.is_dir(),
            "fallback dir must exist while running"
        );
        assert_ne!(runtime.socket_path(), paths.socket.as_path());

        assert_eq!(runtime.shutdown_checked().await, Ok(()));
        assert!(!runtime.socket_path().exists());
        assert!(
            !fallback_dir.exists(),
            "shutdown_checked must remove empty fallback dir"
        );
    }

    #[tokio::test]
    async fn peer_status_reports_per_peer_state_with_multiple_live_v2_peers() {
        let (_temp, runtime) = isolated_shutdown_runtime().await;
        let retired_store = runtime.inner.retired_store.clone();
        let make_conn = |id: &str, pid: u32, creation_us: u64, inc: &str, proto| {
            let (left, right) = UnixStream::pair().unwrap();
            let (_read, write) = left.into_split();
            drop(right);
            let conn = Arc::new(Connection {
                id: id.into(),
                runtime: RuntimeKey {
                    service_id: format!("svc-{pid}"),
                    pid,
                    started_at_ms: 12_000,
                },
                incarnation: inc.into(),
                location: PathBuf::from("/tmp/proj"),
                peer_pid: pid,
                peer_creation_us: creation_us,
                protocol: proto,
                registered: AtomicBool::new(true),
                is_closed: AtomicBool::new(false),
                writer: Arc::new(Mutex::new(write)),
                pending: Arc::new(Mutex::new(HashMap::new())),
                closed: tokio::sync::Notify::new(),
            });
            register_connection(&runtime.inner, &conn).unwrap();
            conn
        };
        let _conn_a = make_conn(
            "conn-a",
            10_001,
            1_111_000,
            "inc-a",
            HandshakeProtocol::V2Nonce,
        );
        let _conn_b = make_conn(
            "conn-b",
            10_002,
            2_222_000,
            "inc-b",
            HandshakeProtocol::V2Nonce,
        );
        let _conn_v1 = make_conn(
            "conn-v1",
            10_003,
            3_333_000,
            "inc-v1",
            HandshakeProtocol::V1Legacy,
        );

        let peer_a = VerifiedPeer {
            address: std::net::SocketAddr::from(([127, 0, 0, 1], 1)),
            pid: 10_001,
            creation: 1_111_000,
        };
        let peer_b = VerifiedPeer {
            address: std::net::SocketAddr::from(([127, 0, 0, 1], 2)),
            pid: 10_002,
            creation: 2_222_000,
        };
        let peer_v1 = VerifiedPeer {
            address: std::net::SocketAddr::from(([127, 0, 0, 1], 3)),
            pid: 10_003,
            creation: 3_333_000,
        };
        let unknown_peer = VerifiedPeer {
            address: std::net::SocketAddr::from(([127, 0, 0, 1], 4)),
            pid: 19_999,
            creation: 9_999_000,
        };
        let wrong_creation_a = VerifiedPeer {
            creation: 1_111_001,
            ..peer_a
        };

        let agg = runtime.status().await;
        assert_eq!(agg.live_peer_count, 3);
        assert!(!agg.attested);
        assert_eq!(runtime.peer_status(peer_a), PeerBridgeStatus::ConfirmedV2);
        assert_eq!(runtime.peer_status(peer_b), PeerBridgeStatus::ConfirmedV2);
        assert_eq!(
            runtime.peer_status(peer_v1),
            PeerBridgeStatus::V1UpgradeRequired
        );
        assert_eq!(
            runtime.peer_status(unknown_peer),
            PeerBridgeStatus::Disconnected
        );
        assert_eq!(
            runtime.peer_status(wrong_creation_a),
            PeerBridgeStatus::Disconnected
        );

        // 已退役的代际必须保守降级为 Disconnected。
        retired_store
            .retire_tx(10_002, 2_222_000, "inc-b", now_ms())
            .unwrap();
        assert_eq!(runtime.peer_status(peer_b), PeerBridgeStatus::Disconnected);
        assert_eq!(runtime.peer_status(peer_a), PeerBridgeStatus::ConfirmedV2);

        runtime.shutdown_checked().await.unwrap();
        assert_eq!(runtime.peer_status(peer_a), PeerBridgeStatus::Disconnected);
    }

    #[tokio::test]
    async fn stale_generation_shutdown_does_not_delete_new_generation_socket() {
        let temp = tempfile::Builder::new()
            .prefix("tuvis-inode-")
            .tempdir_in("/tmp")
            .unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let input = DiscoveryInput {
            state_file: temp.path().join("service.json"),
            home: temp.path().to_path_buf(),
        };
        let old = BridgeRuntime::start_for_test(paths.clone(), input.clone(), Arc::new(|_| None))
            .await
            .unwrap();
        let socket = old.socket_path().to_path_buf();

        // 模拟路径已被新代 socket 替换：移除旧路径并启动新代监听同路径。
        let stale_backup = temp.path().join("stale.sock");
        std::fs::rename(&socket, &stale_backup).unwrap();
        let newer = BridgeRuntime::start_for_test(paths.clone(), input, Arc::new(|_| None))
            .await
            .unwrap();
        assert!(socket.exists());

        // 拒绝覆盖存活的 socket。
        let collide = BridgeRuntime::start_for_test(
            paths,
            DiscoveryInput {
                state_file: temp.path().join("service.json"),
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_| None),
        )
        .await;
        assert!(
            collide
                .err()
                .is_some_and(|e| e.starts_with("OPENCODE_BRIDGE_ENDPOINT_OWNED")),
            "must not unlink live bridge socket"
        );

        // 旧代迟到停服绝不能删除新代 socket。
        assert_eq!(old.shutdown_checked().await, Ok(()));
        assert!(socket.exists(), "old shutdown must preserve new socket");

        assert_eq!(newer.shutdown_checked().await, Ok(()));
        assert!(!socket.exists());
    }

    fn registration(pid: u32) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "id": "svc-test",
            "version": "2.2.5",
            "url": "http://127.0.0.1:1",
            "pid": pid,
            "password": "pw",
        }))
        .unwrap()
    }

    #[tokio::test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    async fn bridge_confirms_session_only_after_v2_handshake_and_rejects_after_disconnect() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let runtime = BridgeRuntime::start_for_test(
            paths.clone(),
            DiscoveryInput {
                state_file,
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_pid| Some(12_000)),
        )
        .await
        .unwrap();
        assert!(!runtime.attested());
        let config: Value = serde_json::from_slice(&std::fs::read(&paths.config).unwrap()).unwrap();
        let token = config["token"].as_str().unwrap().to_string();
        let socket = runtime.socket_path().to_path_buf();
        let expected_project = project.clone();
        let client = tokio::spawn(async move {
            let (mut reader, mut write, _) =
                connect_v2(&socket, &token, "inc-1", &expected_project).await;
            let request = read_json_line(&mut reader).await;
            assert_eq!(request["type"], "confirm_session");
            let request_id = request["requestId"].as_str().unwrap();
            send_json_line(
                &mut write,
                json!({
                    "type": "confirm_session_result",
                    "requestId": request_id,
                    "ok": true,
                    "session": { "id": "ses-1", "directory": expected_project },
                }),
            )
            .await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(runtime.attested());
        let confirmed = runtime
            .confirm_session("ses-1", &project)
            .await
            .expect("confirm");
        assert_eq!(confirmed.incarnation, "inc-1");
        assert_eq!(confirmed.runtime.service_id, "svc-test");
        client.await.unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!runtime.attested());
        assert!(runtime.confirm_session("ses-1", &project).await.is_err());
    }

    #[tokio::test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    async fn v1_cannot_displace_or_retire_closed_v2_generation() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let store = RetiredIncarnationStore::in_memory();
        let creation_us = 1_766_600_000_111_222u64;
        let probe: CreationProbe = Arc::new(move |_| NativeCreationState::Alive(creation_us));
        let runtime = BridgeRuntime::start_for_test_with_retired(
            paths.clone(),
            DiscoveryInput {
                state_file,
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_pid| Some(12_000)),
            store.clone(),
            probe,
        )
        .await
        .unwrap();
        let token = serde_json::from_slice::<Value>(&std::fs::read(&paths.config).unwrap())
            .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();

        let (_v2_reader, _v2_write, _) =
            connect_v2(runtime.socket_path(), &token, "inc-v2-keep", &project).await;
        assert!(runtime.attested());

        // 模拟瞬断窗口：旧 v2 连接已标记 closed，但仍在 peers 表中尚未被 reader 移除。
        let old_v2 = runtime
            .inner
            .state
            .lock()
            .unwrap()
            .peers
            .get(&std::process::id())
            .cloned()
            .expect("v2 peer registered");
        old_v2.is_closed.store(true, Ordering::SeqCst);

        // 旧 v1 尝试连入：必须被拒绝，且不得把合法 v2 代际写入持久退役表。
        let stream = UnixStream::connect(runtime.socket_path()).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        send_json_line(
            &mut write,
            json!({
                "type": "hello",
                "token": token,
                "incarnation": "inc-v1-stale",
                "location": project,
            }),
        )
        .await;
        let mut buf = String::new();
        let n = reader.read_line(&mut buf).await.unwrap();
        assert_eq!(n, 0, "v1 must be rejected even when v2 is closed: {buf}");
        assert!(
            !store
                .is_retired(std::process::id(), creation_us, "inc-v2-keep")
                .unwrap(),
            "v1 must never retire a v2 generation"
        );

        // 同 v2 代际可正常重连并重新获得 attested。
        let (_reconn_reader, _reconn_write, _) =
            connect_v2(runtime.socket_path(), &token, "inc-v2-keep", &project).await;
        assert!(runtime.attested());
        assert_eq!(
            runtime.status().await.incarnation.as_deref(),
            Some("inc-v2-keep")
        );
        runtime.shutdown().await;
    }

    #[tokio::test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    async fn v1_plugin_is_denied_write_confirmation_and_reports_upgrade_required() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let runtime = BridgeRuntime::start_for_test(
            paths.clone(),
            DiscoveryInput {
                state_file,
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_pid| Some(12_000)),
        )
        .await
        .unwrap();
        let token = serde_json::from_slice::<Value>(&std::fs::read(&paths.config).unwrap())
            .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let socket = runtime.socket_path().to_path_buf();
        let stream = UnixStream::connect(&socket).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        send_json_line(
            &mut write,
            json!({
                "type": "hello",
                "token": token,
                "incarnation": "inc-v1",
                "location": project,
            }),
        )
        .await;
        let ack = read_json_line(&mut reader).await;
        assert_eq!(ack["type"], "registered");
        assert_eq!(ack["upgradeRequired"], true);

        let status = runtime.status().await;
        assert!(!status.attested);
        assert!(status.v1_upgrade_required);
        assert_eq!(status.live_peer_count, 1);

        let err = runtime
            .confirm_session("ses-1", &project)
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED);
        assert!(
            err.message.contains(BRIDGE_V1_UPGRADE_REQUIRED),
            "{}",
            err.message
        );

        let peer_creation = match (runtime.inner.creation_probe)(std::process::id()) {
            NativeCreationState::Alive(us) => us,
            other => panic!("expected alive test creation, got {other:?}"),
        };
        let verified = VerifiedPeer {
            address: std::net::SocketAddr::from(([127, 0, 0, 1], 1)),
            pid: std::process::id(),
            creation: peer_creation,
        };
        let err_for = runtime
            .confirm_session_for(verified, "ses-1", &project)
            .await
            .unwrap_err();
        assert_eq!(err_for.code, codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED);
        assert!(
            err_for.message.contains(BRIDGE_V1_UPGRADE_REQUIRED),
            "{}",
            err_for.message
        );

        // v2 插件接入后自动替换旧 v1，解除 upgradeRequired。
        let (mut v2_reader, mut v2_write, _) =
            connect_v2(&socket, &token, "inc-v2", &project).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let status_v2 = runtime.status().await;
        assert!(status_v2.attested);
        assert!(!status_v2.v1_upgrade_required);
        assert_eq!(status_v2.incarnation.as_deref(), Some("inc-v2"));

        // 错微秒代际的 VerifiedPeer 必须被 confirm_session_for 拒绝。
        let wrong_peer = VerifiedPeer {
            creation: peer_creation.wrapping_add(1),
            ..verified
        };
        assert!(runtime
            .confirm_session_for(wrong_peer, "ses-v2", &project)
            .await
            .is_err());

        // 同微秒代际的 VerifiedPeer 可经 confirm_session_for 确认。
        let responder_project = project.clone();
        let responder = tokio::spawn(async move {
            let req = read_json_line(&mut v2_reader).await;
            assert_eq!(req["type"], "confirm_session");
            send_json_line(
                &mut v2_write,
                json!({
                    "type": "confirm_session_result",
                    "requestId": req["requestId"],
                    "ok": true,
                    "session": { "id": "ses-v2", "directory": responder_project },
                }),
            )
            .await;
            // 保持连接存活，直到服务端完成回执后的 `still_current` 复核。
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        let confirmed = runtime
            .confirm_session_for(verified, "ses-v2", &project)
            .await
            .expect("v2 VerifiedPeer confirm must succeed");
        assert_eq!(confirmed.incarnation, "inc-v2");
        responder.await.unwrap();
        runtime.shutdown().await;
    }

    #[tokio::test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    async fn retired_incarnation_cannot_resurrect_across_bridge_restart() {
        retired_after_reopen(false).await;
    }

    #[tokio::test]
    #[cfg(target_os = "macos")]
    async fn r3_product_evidence_retirement_owned_file() {
        retired_after_reopen(true).await;
    }

    async fn retired_after_reopen(owned: bool) {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let db_path = temp.path().join("retired.sqlite");
        let open = || {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            if owned {
                RetiredIncarnationStore::from_device_store(
                    crate::remote::pairing::DeviceStore::Owned(Arc::new(std::sync::Mutex::new(
                        conn,
                    ))),
                )
            } else {
                RetiredIncarnationStore::from_connection(conn)
            }
        };
        let store1 = open();
        store1.ensure_table().unwrap();
        let pid = std::process::id();
        let probe: CreationProbe = if owned {
            default_creation_probe()
        } else {
            Arc::new(|_| NativeCreationState::Alive(1_766_500_000_123_456))
        };
        let NativeCreationState::Alive(creation) = probe(pid) else {
            panic!("missing self creation")
        };
        assert!(!store1.is_retired(pid, creation, "inc-old").unwrap());
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let input = DiscoveryInput {
            state_file,
            home: temp.path().to_path_buf(),
        };
        let fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> =
            Arc::new(move |peer| (peer == pid).then_some((creation / 1000) as i64));

        // 1. 首代运行中发生热重载：inc-old 被 inc-new 替换并持久退役。
        let first = BridgeRuntime::start_for_test_with_retired(
            paths.clone(),
            input.clone(),
            Arc::clone(&fact),
            store1,
            Arc::clone(&probe),
        )
        .await
        .unwrap();
        let token = serde_json::from_slice::<Value>(&std::fs::read(&paths.config).unwrap())
            .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let (mut old_reader, _old_write, _) =
            connect_v2(first.socket_path(), &token, "inc-old", &project).await;
        let (_new_reader, _new_write, _) =
            connect_v2(first.socket_path(), &token, "inc-new", &project).await;
        let maybe_retire = tokio::time::timeout(Duration::from_millis(500), async {
            let mut line = String::new();
            let n = old_reader.read_line(&mut line).await.unwrap();
            (n, line)
        })
        .await
        .unwrap();
        if maybe_retire.0 > 0 {
            assert!(maybe_retire.1.contains("retire"), "{}", maybe_retire.1);
        }
        assert_eq!(first.status().await.incarnation.as_deref(), Some("inc-new"));
        first.shutdown_checked().await.unwrap();
        drop(first);

        // 2. 模拟 Tuvis 重启：重新打开 SQLite 文件创建全新 BridgeRuntime。
        let store2 = open();
        assert!(store2.is_retired(pid, creation, "inc-old").unwrap());
        assert!(!store2.is_retired(pid, creation, "inc-new").unwrap());
        assert!(!store2.is_retired(pid, creation + 1, "inc-old").unwrap());
        let second = BridgeRuntime::start_for_test_with_retired(paths, input, fact, store2, probe)
            .await
            .unwrap();

        // 3. 已退役的 inc-old 抢先发起完整 v2 握手 -> 必须被持久退役表拒绝！
        let stream = UnixStream::connect(second.socket_path()).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        send_json_line(
            &mut write,
            json!({
                "type": "hello",
                "protocol": 2,
                "token": token,
                "incarnation": "inc-old",
                "location": project,
            }),
        )
        .await;
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            n, 0,
            "retired incarnation must be rejected without ack: {line}"
        );
        assert!(!second.attested());
        assert_eq!(
            second.status().await.last_error.as_deref(),
            Some(format!("{BRIDGE_INCARNATION_RETIRED}: plugin generation is retired").as_str())
        );

        // 4. 新代 inc-new 随后重连 -> 正常注册并可确认。
        let (_fresh_reader, _fresh_write, _) =
            connect_v2(second.socket_path(), &token, "inc-new", &project).await;
        assert!(second.attested());
        assert_eq!(
            second.status().await.incarnation.as_deref(),
            Some("inc-new")
        );
        second.shutdown_checked().await.unwrap();
    }

    #[tokio::test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    async fn handoff_db_failure_keeps_old_peer_and_rejects_new_generation() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let store = RetiredIncarnationStore::in_memory();
        let probe: CreationProbe = Arc::new(|_| NativeCreationState::Alive(5_555_666));
        let runtime = BridgeRuntime::start_for_test_with_retired(
            paths.clone(),
            DiscoveryInput {
                state_file,
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_pid| Some(12_000)),
            store.clone(),
            probe,
        )
        .await
        .unwrap();
        let token = serde_json::from_slice::<Value>(&std::fs::read(&paths.config).unwrap())
            .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let (_r1, _w1, _) = connect_v2(runtime.socket_path(), &token, "inc-1", &project).await;
        assert_eq!(runtime.status().await.incarnation.as_deref(), Some("inc-1"));

        // 注入落库前故障：inc-2 必须被拒，inc-1 保持在线。
        store.inject_next_fault(
            crate::services::opencode_native::bridge_core::RetiredFault::FailBeforeCommit,
        );
        let stream = UnixStream::connect(runtime.socket_path()).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        send_json_line(
            &mut write,
            json!({
                "type": "hello",
                "protocol": 2,
                "token": token,
                "incarnation": "inc-2",
                "location": project,
            }),
        )
        .await;
        let prep = read_json_line(&mut reader).await;
        let nonce = prep["nonce"].as_str().unwrap().to_string();
        send_json_line(&mut write, json!({ "type": "ready", "nonce": nonce })).await;
        let mut ack_buf = String::new();
        let n = reader.read_line(&mut ack_buf).await.unwrap();
        assert_eq!(
            n, 0,
            "new generation must not register when retire commit fails"
        );
        assert_eq!(runtime.status().await.incarnation.as_deref(), Some("inc-1"));
        assert!(!store
            .is_retired(std::process::id(), 5_555_666, "inc-1")
            .unwrap());
        runtime.shutdown().await;
    }

    async fn connect_attested(
        runtime: &BridgeRuntime,
        token: &str,
        project: &Path,
        incarnation: &str,
    ) -> (tokio::task::JoinHandle<()>, Arc<Connection>) {
        let socket = runtime.socket_path().to_path_buf();
        let project = project.to_path_buf();
        let token = token.to_string();
        let incarnation = incarnation.to_string();
        let client = tokio::spawn(async move {
            let (mut reader, _write, _) = connect_v2(&socket, &token, &incarnation, &project).await;
            let mut line = String::new();
            let _ = reader.read_line(&mut line).await;
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(runtime.attested());
        let connection = runtime
            .inner
            .state
            .lock()
            .unwrap()
            .peers
            .get(&std::process::id())
            .cloned()
            .expect("attested connection");
        (client, connection)
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn r3_listener_lifecycle_reload_drains_old_handoff_before_new_registration() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().canonicalize().unwrap();
        let state_file = project.join("service.json");
        let pid = std::process::id();
        std::fs::write(&state_file, registration(pid)).unwrap();
        let paths = BridgePaths::in_dir(project.join("bridge"));
        let store = RetiredIncarnationStore::in_memory();
        let start = || {
            BridgeRuntime::start_for_test_with_retired(
                paths.clone(),
                DiscoveryInput {
                    state_file: state_file.clone(),
                    home: project.clone(),
                },
                Arc::new(|_| Some(12_000)),
                store.clone(),
                Arc::new(|_| NativeCreationState::Alive(123)),
            )
        };
        let old = start().await.unwrap();
        let config: Value = serde_json::from_slice(&std::fs::read(&paths.config).unwrap()).unwrap();
        let token = config["token"].as_str().unwrap();
        let hold = Arc::new((tokio::sync::Notify::new(), tokio::sync::Notify::new()));
        *old.inner.hold_handoff.lock().unwrap() = Some(hold.clone());
        let (read, mut write) = UnixStream::connect(old.socket_path())
            .await
            .unwrap()
            .into_split();
        let mut reader = BufReader::new(read);
        send_json_line(&mut write, json!({
            "type": "hello", "protocol": 2, "token": token, "incarnation": "late", "location": project
        })).await;
        let prep = read_json_line(&mut reader).await;
        send_json_line(&mut write, json!({"type":"ready","nonce":prep["nonce"]})).await;
        tokio::time::timeout(Duration::from_secs(2), hold.0.notified())
            .await
            .unwrap();
        let mut stop = tokio::spawn(async move { old.shutdown_checked().await });
        // 旧握手仍占交接区，受检释放不能提前放行重载。
        assert!(tokio::time::timeout(Duration::from_millis(100), &mut stop)
            .await
            .is_err());
        hold.1.notify_one();
        tokio::time::timeout(Duration::from_secs(2), stop)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let successor = start().await.unwrap();
        let _peer = connect_v2(successor.socket_path(), token, "successor", &project).await;
        let mut line = String::new();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        assert!(!store.is_retired(pid, 123, "successor").unwrap());
        assert_eq!(
            successor.status().await.incarnation.as_deref(),
            Some("successor")
        );
        successor.shutdown_checked().await.unwrap();
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn r3_listener_lifecycle_unix_disconnect_then_replace() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().canonicalize().unwrap();
        let state_file = project.join("service.json");
        let pid = std::process::id();
        std::fs::write(&state_file, registration(pid)).unwrap();
        let paths = BridgePaths::in_dir(project.join("bridge"));
        let db = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        ));
        let store = RetiredIncarnationStore::from_shared_connection(db.clone());
        store.ensure_table().unwrap();
        let runtime = BridgeRuntime::start_for_test_with_retired(
            paths.clone(),
            DiscoveryInput {
                state_file,
                home: project.clone(),
            },
            Arc::new(|_| Some(12_000)),
            store.clone(),
            Arc::new(|_| NativeCreationState::Alive(123)),
        )
        .await
        .unwrap();
        let config: Value = serde_json::from_slice(&std::fs::read(&paths.config).unwrap()).unwrap();
        let token = config["token"].as_str().unwrap();
        for _ in 0..2 {
            let connection = connect_v2(runtime.socket_path(), token, "old", &project).await;
            assert!(runtime.attested());
            drop(connection);
            tokio::time::timeout(Duration::from_secs(2), async {
                while !runtime.inner.state.lock().unwrap().peers.is_empty() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert!(!store.is_retired(pid, 123, "old").unwrap());
        }
        let _current = connect_v2(runtime.socket_path(), token, "new", &project).await;
        assert!(store.is_retired(pid, 123, "old").unwrap());
        assert_eq!(runtime.status().await.incarnation.as_deref(), Some("new"));
        {
            // 已持连接时同步证明必须保守返回，绝不能在不可重入的数据库锁上自锁。
            let _busy = db.lock().unwrap();
            assert!(!runtime.attested());
            assert!(runtime.runtime().is_none());
        }
        assert!(runtime.attested());
        // 旧代退役已提交但提交结果丢失。新候选没有回执，旧代不能再给逐窗写证明。
        store.inject_next_fault(
            crate::services::opencode_native::bridge_core::RetiredFault::FailAfterCommit,
        );
        let stream = UnixStream::connect(runtime.socket_path()).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        send_json_line(&mut write, json!({
            "type": "hello", "protocol": 2, "token": token, "incarnation": "next", "location": project
        })).await;
        let prep = read_json_line(&mut reader).await;
        send_json_line(
            &mut write,
            json!({ "type": "ready", "nonce": prep["nonce"] }),
        )
        .await;
        let mut line = String::new();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        let target = VerifiedPeer {
            address: std::net::SocketAddr::from(([127, 0, 0, 1], 1)),
            pid,
            creation: 123,
        };
        assert_eq!(runtime.peer_status(target), PeerBridgeStatus::Disconnected);
        assert_eq!(runtime.status().await.live_peer_count, 0);
        assert!(!runtime.attested());
        assert!(runtime.runtime().is_none());
        let _retry = connect_v2(runtime.socket_path(), token, "next", &project).await;
        assert!(runtime.attested());
        runtime.revoke_proof();
        assert!(!runtime.attested());
        assert!(!runtime.status().await.attested);
        runtime.shutdown_checked().await.unwrap();
    }

    #[tokio::test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    async fn shutdown_closes_authenticated_connection() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let runtime = BridgeRuntime::start_for_test(
            paths.clone(),
            DiscoveryInput {
                state_file,
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_pid| Some(12_000)),
        )
        .await
        .unwrap();
        let token = serde_json::from_slice::<Value>(&std::fs::read(&paths.config).unwrap())
            .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let (mut reader, _write, _) =
            connect_v2(runtime.socket_path(), &token, "inc-shutdown", &project).await;
        runtime.shutdown().await;
        let mut line = String::new();
        let closed =
            tokio::time::timeout(Duration::from_millis(800), reader.read_line(&mut line)).await;
        assert!(
            closed.is_ok(),
            "client must observe bridge shutdown (EOF/close), not hang"
        );
        assert_eq!(closed.unwrap().unwrap(), 0, "expected EOF after shutdown");
    }

    #[tokio::test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    async fn stale_reader_eof_does_not_clear_new_connection() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let runtime = BridgeRuntime::start_for_test(
            paths.clone(),
            DiscoveryInput {
                state_file,
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_pid| Some(12_000)),
        )
        .await
        .unwrap();
        let token = serde_json::from_slice::<Value>(&std::fs::read(&paths.config).unwrap())
            .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let (old_client, old_connection) =
            connect_attested(&runtime, &token, &project, "same-incarnation").await;
        runtime
            .clear_connection(
                old_connection.peer_pid,
                &old_connection.id,
                "simulate stale state",
            )
            .await;
        assert!(!runtime.attested());
        let (_new_client, _new_connection) =
            connect_attested(&runtime, &token, &project, "same-incarnation").await;
        assert!(runtime.attested());
        old_connection.writer.lock().await.shutdown().await.unwrap();
        old_client.await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            runtime.attested(),
            "stale reader must not clear the newer connection with the same incarnation"
        );
        runtime.shutdown().await;
    }

    #[tokio::test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    async fn shutdown_closes_connection_and_same_process_restart_reaccepts_plugin() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let input = DiscoveryInput {
            state_file,
            home: temp.path().to_path_buf(),
        };
        let fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> = Arc::new(|_pid| Some(12_000));
        let first = BridgeRuntime::start_for_test(paths.clone(), input.clone(), Arc::clone(&fact))
            .await
            .unwrap();
        let token = serde_json::from_slice::<Value>(&std::fs::read(&paths.config).unwrap())
            .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let (client, _) = connect_attested(&first, &token, &project, "inc-restart").await;
        first.shutdown().await;
        client.await.unwrap();
        let second = BridgeRuntime::start_for_test(paths, input, fact)
            .await
            .unwrap();
        let (client2, _) = connect_attested(&second, &token, &project, "inc-restart").await;
        second.shutdown().await;
        client2.await.unwrap();
    }

    #[tokio::test]
    async fn stopped_bridge_rejects_registration_inside_state_lock() {
        let temp = tempfile::tempdir().unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let runtime = BridgeRuntime::start_for_test(
            paths,
            DiscoveryInput {
                state_file,
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_pid| Some(12_000)),
        )
        .await
        .unwrap();
        let (left, right) = UnixStream::pair().unwrap();
        let (_read, write) = left.into_split();
        drop(right);
        let connection = Arc::new(Connection {
            id: "conn-stopped".into(),
            runtime: RuntimeKey {
                service_id: "svc-test".into(),
                pid: std::process::id(),
                started_at_ms: 12_000,
            },
            incarnation: "inc-stopped".into(),
            location: temp.path().to_path_buf(),
            peer_pid: std::process::id(),
            peer_creation_us: 1_000,
            protocol: HandshakeProtocol::V2Nonce,
            registered: AtomicBool::new(false),
            is_closed: AtomicBool::new(false),
            writer: Arc::new(Mutex::new(write)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            closed: tokio::sync::Notify::new(),
        });
        runtime.inner.stopped.store(true, Ordering::SeqCst);
        let error = register_connection(&runtime.inner, &connection).unwrap_err();
        assert!(error.contains("stopped"));
        assert!(!runtime.attested());
        assert!(runtime.inner.state.lock().unwrap().peers.is_empty());
    }

    #[tokio::test]
    async fn bridge_restart_reuses_the_installed_token() {
        let temp = tempfile::tempdir().unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let input = DiscoveryInput {
            state_file,
            home: temp.path().to_path_buf(),
        };
        let fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> = Arc::new(|_pid| Some(12_000));
        let first = BridgeRuntime::start_for_test(paths.clone(), input.clone(), Arc::clone(&fact))
            .await
            .unwrap();
        let token1: Value = serde_json::from_slice(&std::fs::read(&paths.config).unwrap()).unwrap();
        let token1 = token1["token"].as_str().unwrap().to_string();
        first.shutdown().await;
        let second = BridgeRuntime::start_for_test(paths.clone(), input, Arc::clone(&fact))
            .await
            .unwrap();
        let token2: Value = serde_json::from_slice(&std::fs::read(&paths.config).unwrap()).unwrap();
        assert_eq!(token1, token2["token"].as_str().unwrap());
        second.shutdown().await;
    }

    #[tokio::test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    async fn bridge_rejects_wrong_directory_and_unknown_session() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let other = temp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let runtime = BridgeRuntime::start_for_test(
            paths.clone(),
            DiscoveryInput {
                state_file,
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_pid| Some(12_000)),
        )
        .await
        .unwrap();
        let config: Value = serde_json::from_slice(&std::fs::read(&paths.config).unwrap()).unwrap();
        let token = config["token"].as_str().unwrap().to_string();
        let socket = runtime.socket_path().to_path_buf();
        let client = tokio::spawn(async move {
            let (mut reader, mut write, _) = connect_v2(&socket, &token, "inc-2", &project).await;
            let request = read_json_line(&mut reader).await;
            let request_id = request["requestId"].as_str().unwrap();
            send_json_line(
                &mut write,
                json!({
                    "type": "confirm_session_result",
                    "requestId": request_id,
                    "ok": false,
                    "reason": "directory-mismatch",
                }),
            )
            .await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        let error = runtime.confirm_session("ses-1", &other).await.unwrap_err();
        assert_eq!(error.code, codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED);
        client.await.unwrap();
    }

    /// WP-3 核心端到端：用真实 Node.js 加载 `plugin.mjs`，模拟 66 个同服务多目录实例，
    /// 验证 protocol v2 nonce 握手、共享单一连接与单一 incarnation、首目录卸载平滑移交
    /// 活动 `ctx`、全部卸载才断连、重新挂载换新 incarnation、以及同 PID 热重载换新 incarnation。
    #[tokio::test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    async fn node_plugin_singleton_66_dirs_handoff_and_hot_reload() {
        let temp = tempfile::tempdir().unwrap();
        let mut dirs = Vec::new();
        for i in 0..66 {
            let dir = temp.path().join(format!("proj-{i:02}"));
            std::fs::create_dir_all(&dir).unwrap();
            dirs.push(dir.canonicalize().unwrap());
        }
        let state_file = temp.path().join("service.json");
        std::fs::write(&state_file, registration(std::process::id())).unwrap();
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let runtime = BridgeRuntime::start_for_test(
            paths.clone(),
            DiscoveryInput {
                state_file,
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_pid| Some(12_000)),
        )
        .await
        .unwrap();

        let plugin_url = url::Url::from_file_path(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/services/opencode_native/plugin.mjs"),
        )
        .unwrap()
        .to_string();
        let dirs_json = serde_json::to_string(&dirs).unwrap();
        let script = format!(
            r#"
import {{ pathToFileURL }} from "node:url";
const dirs = {dirs_json};
const pluginUrl = {plugin_url_json};
const mod = await import(pluginUrl);
const plugin = mod.default;

function makeCtx(dir, sessions) {{
  return {{
    directory: dir,
    client: {{
      session: {{
        get: async ({{ path: {{ id }} }}) => ({{ data: sessions[id] ?? null }}),
      }},
    }},
  }};
}}

// 挂载 66 个不同项目目录（含一次重复不同 module 求值模拟）
const cleanups = [];
for (let i = 0; i < dirs.length; i++) {{
  const sesMap = {{}};
  sesMap[`ses-${{i}}`] = {{ id: `ses-${{i}}`, directory: dirs[i] }};
  cleanups.push(await plugin.setup(makeCtx(dirs[i], sesMap)));
}}

const emit = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");
emit({{ phase: "mounted", count: cleanups.length }});

// 读取主控指令逐阶段执行
import readline from "node:readline";
const rl = readline.createInterface({{ input: process.stdin }});
for await (const line of rl) {{
  const cmd = JSON.parse(line);
  if (cmd.cmd === "unmount_first") {{
    cleanups[0]();
    emit({{ phase: "unmounted_first" }});
  }} else if (cmd.cmd === "hot_reload") {{
    const freshMod = await import(`${{pluginUrl}}?reload=${{Date.now()}}`);
    const reloadedDir = dirs[1];
    const sesMap = {{ "ses-hot": {{ id: "ses-hot", directory: reloadedDir }} }};
    cleanups[1] = await freshMod.default.setup(makeCtx(reloadedDir, sesMap));
    emit({{ phase: "hot_reloaded" }});
  }} else if (cmd.cmd === "unmount_all") {{
    for (const c of cleanups) c();
    emit({{ phase: "unmounted_all" }});
  }} else if (cmd.cmd === "remount_one") {{
    const dir = dirs[0];
    const c = await plugin.setup(makeCtx(dir, {{ "ses-remount": {{ id: "ses-remount", directory: dir }} }}));
    cleanups.length = 0;
    cleanups.push(c);
    emit({{ phase: "remounted" }});
  }} else if (cmd.cmd === "exit") {{
    for (const c of cleanups) c();
    process.exit(0);
  }}
}}
"#,
            plugin_url_json = serde_json::to_string(&plugin_url).unwrap()
        );

        let mut child = tokio::process::Command::new("node")
            .args(["--input-type=module", "-e", &script])
            .env("TUVIS_OPENCODE_BRIDGE_CONFIG", &paths.config)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("node must be available to test real plugin.mjs");

        let mut child_in = child.stdin.take().unwrap();
        let mut child_out = BufReader::new(child.stdout.take().unwrap());

        async fn wait_phase(out: &mut BufReader<tokio::process::ChildStdout>, expected: &str) {
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(5), out.read_line(&mut line))
                .await
                .expect("node phase timeout")
                .expect("node read error");
            let v: Value = serde_json::from_str(line.trim()).expect("node JSON line");
            assert_eq!(v["phase"].as_str(), Some(expected), "{v}");
        }

        wait_phase(&mut child_out, "mounted").await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !runtime.attested() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let s1 = runtime.status().await;
        assert!(s1.attested, "{s1:?}");
        assert!(!s1.v1_upgrade_required, "{s1:?}");
        assert_eq!(s1.live_peer_count, 1);
        let inc1 = s1.incarnation.clone().unwrap();

        // 验证可按目录命中首目录与末目录 ctx。
        let c0 = runtime.confirm_session("ses-0", &dirs[0]).await.unwrap();
        assert_eq!(c0.incarnation, inc1);
        let c65 = runtime.confirm_session("ses-65", &dirs[65]).await.unwrap();
        assert_eq!(c65.incarnation, inc1);

        // 卸载首目录：连接不断、incarnation 不变、活动 ctx 平滑移交给其它目录。
        child_in
            .write_all(b"{\"cmd\":\"unmount_first\"}\n")
            .await
            .unwrap();
        wait_phase(&mut child_out, "unmounted_first").await;
        let s2 = runtime.status().await;
        assert!(s2.attested);
        assert_eq!(s2.incarnation.as_deref(), Some(inc1.as_str()));
        assert!(runtime.confirm_session("ses-0", &dirs[0]).await.is_err());
        let c1 = runtime.confirm_session("ses-1", &dirs[1]).await.unwrap();
        assert_eq!(c1.incarnation, inc1);

        // 同 PID 插件热重载：生成新 incarnation 并替换旧代。
        child_in
            .write_all(b"{\"cmd\":\"hot_reload\"}\n")
            .await
            .unwrap();
        wait_phase(&mut child_out, "hot_reloaded").await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut inc2 = inc1.clone();
        while tokio::time::Instant::now() < deadline {
            let st = runtime.status().await;
            if st.attested && st.incarnation.as_deref() != Some(inc1.as_str()) {
                inc2 = st.incarnation.unwrap();
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_ne!(inc2, inc1, "hot reload must rotate incarnation");
        let chot = runtime.confirm_session("ses-hot", &dirs[1]).await.unwrap();
        assert_eq!(chot.incarnation, inc2);

        // 全部目录卸载：连接断开。
        child_in
            .write_all(b"{\"cmd\":\"unmount_all\"}\n")
            .await
            .unwrap();
        wait_phase(&mut child_out, "unmounted_all").await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while runtime.attested() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!runtime.attested());

        // 再次挂载：全新 incarnation。
        child_in
            .write_all(b"{\"cmd\":\"remount_one\"}\n")
            .await
            .unwrap();
        wait_phase(&mut child_out, "remounted").await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut inc3 = inc2.clone();
        while tokio::time::Instant::now() < deadline {
            let st = runtime.status().await;
            if st.attested && st.incarnation.as_deref() != Some(inc2.as_str()) {
                inc3 = st.incarnation.unwrap();
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_ne!(
            inc3, inc2,
            "remount after full unload must create new incarnation"
        );
        let crem = runtime
            .confirm_session("ses-remount", &dirs[0])
            .await
            .unwrap();
        assert_eq!(crem.incarnation, inc3);

        child_in.write_all(b"{\"cmd\":\"exit\"}\n").await.unwrap();
        let status = child.wait().await.unwrap();
        assert!(status.success(), "node exited with {status}");
        runtime.shutdown().await;
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use crate::remote::pairing::DeviceStore;
    use crate::services::opencode_native::{BridgeInstall, BridgePaths, NativeHub};
    use serde_json::Value;
    use std::process::Command;
    use std::time::Instant;
    use sysinfo::{Pid, System};

    fn process_start_ms(pid: u32) -> Option<i64> {
        let system = System::new_all();
        system
            .process(Pid::from_u32(pid))
            .map(|process| (process.start_time() as i64) * 1000)
    }

    fn opencode_bin() -> std::path::PathBuf {
        std::env::var_os("TUVIS_OPENCODE_BIN")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
                    .join(".opencode/bin/opencode")
            })
    }

    /// 真实隔离服务插件桥的工程证据；默认 ignored，手动运行：
    /// `cargo test --lib opencode_native::bridge::live_tests -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "requires a local opencode binary; run explicitly for live bridge evidence"]
    async fn live_bridge_attests_registered_service_and_confirms_session() {
        let bin = opencode_bin();
        assert!(bin.exists(), "opencode binary missing: {}", bin.display());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        for dir in [
            "data", "config", "state", "cache", "tmp", "project", "bridge",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let project = root.join("project").canonicalize().unwrap();
        let config_path = root.join("config/opencode/opencode.json");
        let paths = BridgePaths::in_dir(root.join("bridge"));
        let installer = BridgeInstall::new(paths.clone(), config_path.clone());
        installer.install().unwrap();
        let input = DiscoveryInput {
            state_file: root.join("state/opencode/service.json"),
            home: root.clone(),
        };
        let fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> = Arc::new(process_start_ms);
        let hub = NativeHub::with_sources(
            DeviceStore::memory(),
            input.clone(),
            Arc::clone(&fact),
            None,
            None,
        );
        hub.store()
            .with(|conn| {
                crate::remote::pairing::persist_device(
                    conn,
                    &crate::remote::pairing::NewDevice {
                        id: "dev-live".into(),
                        name: "live-test".into(),
                        ua: "ua-live".into(),
                        origin_ip: "127.0.0.1#live".into(),
                        via: "lan".into(),
                        paired_at: chrono::Utc::now().timestamp_millis(),
                    },
                )
            })
            .map_err(|error| panic!("seed device: {error}"))
            .unwrap();
        hub.start_bridge_with(paths.clone(), input.clone(), Arc::clone(&fact))
            .await
            .unwrap();
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let set_port = Command::new(&bin)
            .args(["service", "set", "port", &port.to_string()])
            .env("HOME", std::env::var("HOME").unwrap_or_default())
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("TERM", "xterm-256color")
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .env(
                "TUVIS_OPENCODE_BRIDGE_CONFIG",
                paths.config.to_string_lossy().to_string(),
            )
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("TMPDIR", root.join("tmp"))
            .current_dir(&project)
            .status()
            .unwrap();
        assert!(
            set_port.success(),
            "opencode service set port failed: {set_port:?}"
        );
        let out = std::fs::File::create(root.join("service.out")).unwrap();
        let err = std::fs::File::create(root.join("service.err")).unwrap();
        let mut service = Command::new(&bin)
            .args(["serve", "--service"])
            .env("HOME", std::env::var("HOME").unwrap_or_default())
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("TERM", "xterm-256color")
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .env(
                "TUVIS_OPENCODE_BRIDGE_CONFIG",
                paths.config.to_string_lossy().to_string(),
            )
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("TMPDIR", root.join("tmp"))
            .current_dir(&project)
            .stdout(out)
            .stderr(err)
            .spawn()
            .unwrap();
        let started = Instant::now();
        let mut registration: Option<Value> = None;
        while started.elapsed() < Duration::from_secs(20) {
            if let Ok(bytes) = std::fs::read(&input.state_file) {
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    registration = Some(value);
                    break;
                }
            }
            if let Ok(Some(status)) = service.try_wait() {
                panic!("opencode service exited before registration: {status:?}");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let registration = registration.expect("service registration not written");
        let pid = registration["pid"].as_u64().unwrap() as u32;
        let password = registration["password"].as_str().unwrap().to_string();
        let url = registration["url"].as_str().unwrap().to_string();
        let service_id = registration["id"].as_str().unwrap().to_string();
        let started_at_ms = process_start_ms(pid).expect("service start time");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let created = client
            .post(format!("{url}/api/session"))
            .basic_auth("opencode", Some(&password))
            .json(&json!({
                "title": "tuvis-bridge-live",
                "location": {"directory": project},
            }))
            .send()
            .await
            .unwrap();
        assert!(
            created.status().is_success(),
            "create session: {}",
            created.status()
        );
        let body: Value = created.json().await.unwrap();
        let session_id = body["data"]["id"].as_str().unwrap().to_string();
        let reload = Command::new(&bin)
            .args(["plugin", "list"])
            .env("HOME", std::env::var("HOME").unwrap_or_default())
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("TERM", "xterm-256color")
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .env(
                "TUVIS_OPENCODE_BRIDGE_CONFIG",
                paths.config.to_string_lossy().to_string(),
            )
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("TMPDIR", root.join("tmp"))
            .current_dir(&project)
            .status()
            .unwrap();
        assert!(reload.success(), "opencode reload failed: {reload:?}");
        let mut status = hub.bridge_status().await.unwrap();
        let wait = Instant::now();
        while !status.attested && wait.elapsed() < Duration::from_secs(15) {
            tokio::time::sleep(Duration::from_millis(200)).await;
            status = hub.bridge_status().await.unwrap();
        }
        if !status.attested {
            let out = std::fs::read_to_string(root.join("service.out")).unwrap_or_default();
            let err = std::fs::read_to_string(root.join("service.err")).unwrap_or_default();
            let config = std::fs::read_to_string(&config_path).unwrap_or_default();
            let log = std::fs::read_to_string(root.join("data/opencode/log/opencode.log"))
                .unwrap_or_default();
            let tail: String = log
                .lines()
                .rev()
                .take(80)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n");
            panic!("bridge not attested: {status:?}\n--- service.out ---\n{out}\n--- service.err ---\n{err}\n--- config ---\n{config}\n--- log tail ---\n{tail}");
        }
        let target = crate::services::opencode_native::types::NativeTarget {
            runtime: RuntimeKey {
                service_id,
                pid,
                started_at_ms,
            },
            session_id: session_id.clone(),
            directory: project.clone(),
        };
        hub.verify_target_identity(&target)
            .await
            .expect("verified target identity");
        let _ = pid;
        let _ = project;
        let session = crate::session::Session {
            turn_termination: crate::session::TurnTermination::Unknown,

            dsh_instance_id: None,
            dsh_subagent: None,
            id: session_id.clone(),
            agent_type: crate::session::AgentType::OpenCode,
            project_name: "bridge-live".into(),
            project_path: project.to_string_lossy().into_owned(),
            title: Some("bridge-live".into()),
            git_branch: None,
            github_url: None,
            status: crate::session::SessionStatus::Waiting,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-11-02T00:00:00Z".into(),
            pid,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: crate::session::ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
        };
        let (view, claim) = hub
            .view_and_claim(&session, true)
            .await
            .expect("view and claim");
        assert!(claim.owned, "route must be claimed");
        let action_id = format!("act_live_{}", std::process::id());
        let command = crate::services::opencode_native::NativeCommand {
            action_id: action_id.clone(),
            session_id: session_id.clone(),
            binding_token: view.binding_token.clone(),
            operation: crate::services::opencode_native::NativeOperation::Send(
                crate::services::opencode_native::SendPayload {
                    text: "Reply with exactly OK".into(),
                    attachment_paths: Vec::new(),
                    delivery: crate::services::opencode_native::DeliveryKind::Queue,
                    client_message_id: format!("msg_{action_id}"),
                },
            ),
        };
        let actor = crate::services::opencode_native::NativeActor {
            device_id: "dev-live".into(),
            device_name: "live-test".into(),
            signature_enabled: false,
        };
        let result = hub
            .execute(&actor, &session, command)
            .await
            .expect("live send");
        println!("LIVE_WRITE_ACTION {:?}", result.state);
        if result.state == crate::services::opencode_native::ActionState::Queued {
            hub.flush_outbox(&session).await.expect("flush outbox");
            let after = hub.action("dev-live", &action_id).await.unwrap();
            println!("LIVE_WRITE_AFTER_FLUSH {:?}", after);
        }
        let mut assistant = None;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let messages = client
                .get(format!("{url}/api/session/{session_id}/message"))
                .basic_auth("opencode", Some(&password))
                .send()
                .await
                .unwrap();
            if let Ok(body) = messages.json::<Value>().await {
                if let Some(items) = body["data"].as_array() {
                    assistant = items.iter().find_map(|item| {
                        if item["type"] == "assistant" {
                            item["content"].as_array().and_then(|parts| {
                                parts.iter().find_map(|part| {
                                    (part["type"] == "text")
                                        .then(|| {
                                            part["text"].as_str().unwrap_or_default().to_string()
                                        })
                                        .filter(|text| !text.trim().is_empty())
                                })
                            })
                        } else {
                            None
                        }
                    });
                    if assistant.is_some() {
                        break;
                    }
                }
            }
        }
        let assistant = assistant.expect("real model assistant reply");
        assert!(assistant.contains("OK"), "unexpected reply: {assistant}");
        println!("LIVE_WRITE_OK session={session_id} pid={pid} reply={assistant:?}");

        let agents = hub.agent_view(&session).await.expect("agent view");
        println!(
            "LIVE_AGENTS current={:?} options={:?}",
            agents.current, agents.options
        );
        assert!(agents.options.iter().any(|option| option.id == "plan"));
        let action_id = format!("act_live_agent_{}", std::process::id());
        let command = crate::services::opencode_native::NativeCommand {
            action_id: action_id.clone(),
            session_id: session_id.clone(),
            binding_token: view.binding_token.clone(),
            operation: crate::services::opencode_native::NativeOperation::SetAgent(
                crate::services::opencode_native::SetAgentPayload {
                    agent: "plan".into(),
                },
            ),
        };
        let switched = hub
            .execute(&actor, &session, command)
            .await
            .expect("switch agent");
        println!("LIVE_AGENT_ACTION {:?}", switched);
        assert_eq!(
            switched.state,
            crate::services::opencode_native::ActionState::Settled
        );
        assert_eq!(switched.reason_code.as_deref(), Some("agent_switched"));
        let after_switch = hub
            .agent_view(&session)
            .await
            .expect("agent view after switch");
        assert_eq!(after_switch.current.as_deref(), Some("plan"));
        println!("LIVE_AGENT_OK current={:?}", after_switch.current);

        let attachment_dir = crate::remote::attachments::attachment_dir(&project, &session_id);
        std::fs::create_dir_all(&attachment_dir).unwrap();
        let secret = attachment_dir.join("tuvis-live-secret.txt");
        std::fs::write(&secret, "BLUEBIRD").unwrap();
        let action_id = format!("act_live_attach_{}", std::process::id());
        let command = crate::services::opencode_native::NativeCommand {
            action_id: action_id.clone(),
            session_id: session_id.clone(),
            binding_token: view.binding_token.clone(),
            operation: crate::services::opencode_native::NativeOperation::Send(
                crate::services::opencode_native::SendPayload {
                    text: "The attached file contains a secret word. Reply with exactly that word."
                        .into(),
                    attachment_paths: vec![secret.to_string_lossy().into_owned()],
                    delivery: crate::services::opencode_native::DeliveryKind::Queue,
                    client_message_id: format!("msg_{action_id}"),
                },
            ),
        };
        let attached = hub
            .execute(&actor, &session, command)
            .await
            .expect("send attachment");
        println!("LIVE_ATTACH_ACTION {:?}", attached.state);
        if attached.state == crate::services::opencode_native::ActionState::Queued {
            hub.flush_outbox(&session).await.expect("flush attachment");
        }
        let mut attachment_reply = None;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let messages = client
                .get(format!("{url}/api/session/{session_id}/message"))
                .basic_auth("opencode", Some(&password))
                .send()
                .await
                .unwrap();
            if let Ok(body) = messages.json::<Value>().await {
                if let Some(items) = body["data"].as_array() {
                    attachment_reply = items.iter().find_map(|item| {
                        if item["type"] != "assistant" {
                            return None;
                        }
                        let text: String = item["content"]
                            .as_array()?
                            .iter()
                            .filter(|part| part["type"] == "text")
                            .filter_map(|part| part["text"].as_str())
                            .collect();
                        text.contains("BLUEBIRD").then_some(text)
                    });
                    if attachment_reply.is_some() {
                        break;
                    }
                }
            }
        }
        let attachment_reply = attachment_reply.expect("real model attachment reply");
        assert!(attachment_reply.contains("BLUEBIRD"));
        println!("LIVE_ATTACH_OK reply={attachment_reply:?}");

        let fresh_view = hub.view(&session).await.expect("view before stop");
        let long = client
            .post(format!("{url}/api/session/{session_id}/prompt"))
            .basic_auth("opencode", Some(&password))
            .json(&json!({
                "id": format!("msg_live_long_{}", std::process::id()),
                "text": "Count slowly from 1 to 500, one number per line. Do not stop early.",
                "delivery": "queue",
            }))
            .send()
            .await
            .unwrap();
        assert!(
            long.status().is_success(),
            "long prompt status: {}",
            long.status()
        );
        tokio::time::sleep(Duration::from_millis(150)).await;

        let action_id = format!("act_live_stop_{}", std::process::id());
        let command = crate::services::opencode_native::NativeCommand {
            action_id: action_id.clone(),
            session_id: session_id.clone(),
            binding_token: fresh_view.binding_token.clone(),
            operation: crate::services::opencode_native::NativeOperation::StopSession(
                crate::services::opencode_native::StopSessionPayload {},
            ),
        };
        let stopped = hub
            .execute(&actor, &session, command)
            .await
            .expect("stop session");
        assert_eq!(
            stopped.state,
            crate::services::opencode_native::ActionState::Settled
        );
        assert!(matches!(
            stopped.reason_code.as_deref(),
            Some("interrupted") | Some("already_idle")
        ));
        println!("LIVE_STOP_OK reason={:?}", stopped.reason_code);
        let _ = Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status();
        let _ = service.wait();
        hub.stop_bridge().await;
    }
}
