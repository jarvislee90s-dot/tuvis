//! OpenCode 双端（macOS / Windows）共享桥协议状态机与跨重启持久退役门禁（WP-3 / B4/B5/B6）。
//!
//! 职责边界：
//! * 统一协议版本解析（`V1Legacy` / `V2Nonce`）、随机 nonce 生成与 `ready` 帧精确核验；
//! * 封装持久退役表 `opencode_bridge_retired_incarnations`（支持生产 `DeviceStore` 与测试注入连接）；
//! * 实现权威交接原语 [`prepare_incarnation_handoff`]：**先落库提交旧代退役，确认提交成功后才允许发布新代写资格**；
//! * 仅允许同源同精度三态探针（macOS 微秒 `PROC_PIDTBSDINFO` / Windows 原始 100 ns `FILETIME`）触发清理，
//!   严禁使用 `sysinfo` 秒级启动时间做跨表示比较。

#[cfg(test)]
use std::sync::{Arc, Mutex};

#[cfg(test)]
use rusqlite::Connection;
use serde_json::Value;

pub(crate) use crate::database::dao::opencode_bridge_retired::NativeCreationState;
use crate::database::dao::opencode_bridge_retired::{
    ensure_retired_table, is_incarnation_retired, prune_dead_retired_services,
};
use crate::remote::pairing::DeviceStore;

/// v1 桥插件需升级重启的稳定诊断错误码。
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
pub(crate) const BRIDGE_V1_UPGRADE_REQUIRED: &str = "OPENCODE_BRIDGE_V1_UPGRADE_REQUIRED";
/// 目标插件代际已持久退役的稳定诊断错误码。
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
pub(crate) const BRIDGE_INCARNATION_RETIRED: &str = "OPENCODE_BRIDGE_INCARNATION_RETIRED";
/// 退役落库失败或锁忙时拒绝发布新代的稳定诊断错误码。
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
pub(crate) const BRIDGE_RETIRE_PERSIST_FAILED: &str = "OPENCODE_BRIDGE_RETIRE_PERSIST_FAILED";

/// 桥归属预检的结构化失败原因（Windows / macOS 共享）。
///
/// [`BridgeConfirmError::code`] 是对外稳定诊断词：只描述失败类别，不含路径、
/// PID、令牌或会话内容，因此可以安全写入日志与只读投影取证。确认失败一律保持
/// 拒绝语义，code 只用于诊断。
#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::opencode_native) enum BridgeConfirmError {
    /// 当前已登记 peer 中没有请求的服务代际。
    PeerAbsent,
    /// 规范化会话目录超时。
    DirectoryCheckTimeout,
    /// 会话目录无法规范化（不存在或不可读）。
    SessionDirectoryInvalid,
    /// 确认期间 peer 换代、撤销或连接关闭。
    PeerChanged,
    /// 确认请求写入失败。
    SendFailed,
    /// 确认回执读取失败（连接关闭或移交失败）。
    ReplyUnavailable,
    /// 回执不是合法 JSON。
    ReplyInvalid,
    /// 回执类型或 requestId 与请求不符。
    ReplyMismatch,
    /// 回执合法但未证明会话归属（ok=false、ID/目录不符或确认已失效）。
    SessionNotConfirmed,
    /// 整个确认流程未在超时内完成。
    ConfirmationTimeout,
}

impl BridgeConfirmError {
    /// 对外稳定失败码；只描述类别，可安全写入日志与只读取证。
    #[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
    pub(in crate::services::opencode_native) fn code(self) -> &'static str {
        match self {
            Self::PeerAbsent => "bridge_peer_absent",
            Self::DirectoryCheckTimeout => "directory_check_timeout",
            Self::SessionDirectoryInvalid => "session_directory_invalid",
            Self::PeerChanged => "peer_changed",
            Self::SendFailed => "send_failed",
            Self::ReplyUnavailable => "reply_unavailable",
            Self::ReplyInvalid => "reply_invalid",
            Self::ReplyMismatch => "reply_mismatch",
            Self::SessionNotConfirmed => "session_not_confirmed",
            Self::ConfirmationTimeout => "confirmation_timeout",
        }
    }
}

impl std::fmt::Display for BridgeConfirmError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 保留既有子串，避免打乱已有诊断断言与用户可见文案。
        formatter.write_str(match self {
            Self::PeerAbsent => "OpenCode bridge peer is absent",
            Self::DirectoryCheckTimeout => "OpenCode bridge directory check timed out",
            Self::SessionDirectoryInvalid => "invalid session directory",
            Self::PeerChanged => "OpenCode bridge peer changed",
            Self::SendFailed => "OpenCode bridge send failed",
            Self::ReplyUnavailable => "OpenCode bridge reply unavailable",
            Self::ReplyInvalid => "invalid OpenCode bridge reply",
            Self::ReplyMismatch => "OpenCode bridge reply did not match request",
            Self::SessionNotConfirmed => "OpenCode bridge session not confirmed",
            Self::ConfirmationTimeout => "OpenCode bridge confirmation did not complete",
        })
    }
}

impl std::error::Error for BridgeConfirmError {}

/// 桥握手协议版本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandshakeProtocol {
    /// 旧版 v1 插件（缺 `protocol` 字段或 `protocol == 1`）：严禁授予新物理归属写资格。
    V1Legacy,
    /// v2 nonce 挑战握手（`hello -> prepare -> ready(nonce) -> registered(nonce)`）。
    V2Nonce,
}

/// 从原始 `hello` JSON 判定协议版本。
///
/// 缺失 `protocol` 或 `protocol == 1` 映射为 [`HandshakeProtocol::V1Legacy`]；
/// `protocol == 2` 映射为 [`HandshakeProtocol::V2Nonce`]；
/// `0`、`>= 3` 或非整数一律拒绝。
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
pub(crate) fn parse_handshake_protocol(hello: &Value) -> Result<HandshakeProtocol, String> {
    match hello.get("protocol") {
        None => Ok(HandshakeProtocol::V1Legacy),
        Some(value) => {
            let version = value
                .as_u64()
                .ok_or_else(|| "bridge hello protocol must be a positive integer".to_string())?;
            parse_protocol_version(version)
        }
    }
}

/// 从已反序列化的协议号判定协议版本。
pub(crate) fn parse_protocol_version(version: u64) -> Result<HandshakeProtocol, String> {
    match version {
        1 => Ok(HandshakeProtocol::V1Legacy),
        2 => Ok(HandshakeProtocol::V2Nonce),
        other => Err(format!("bridge hello protocol unsupported: {other}")),
    }
}

/// 生成 16 字节随机小写 hex nonce（32 字符）。
pub(crate) fn generate_nonce_hex() -> String {
    let mut bytes = [0u8; 16];
    rand::fill(&mut bytes);
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// 严格校验 v2 `ready` 控制帧的类型与 nonce 精确相等。
pub(crate) fn verify_v2_ready_frame(frame: &Value, expected_nonce: &str) -> bool {
    !expected_nonce.is_empty()
        && frame.get("type").and_then(Value::as_str) == Some("ready")
        && frame.get("nonce").and_then(Value::as_str) == Some(expected_nonce)
}

/// 当前 UTC 毫秒时间戳（仅作 `retired_at_ms` 审计字段，不参与代际比较）。
pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// macOS 同源同精度（微秒 `PROC_PIDTBSDINFO`）三态探针。
#[cfg(target_os = "macos")]
pub(crate) fn native_creation_state_for_pid(pid: u32) -> NativeCreationState {
    use super::macos_process::{process_creation_us, ProcessFactPrecision};
    match process_creation_us(pid) {
        ProcessFactPrecision::Alive(us) => NativeCreationState::Alive(us),
        ProcessFactPrecision::NoSuchProcess => NativeCreationState::NoSuchProcess,
        ProcessFactPrecision::ReadFailure => NativeCreationState::ReadFailure,
    }
}

/// Windows 同源同精度（原始 100 ns `FILETIME`）探针。
///
/// 现有 `windows_target::process_creation` 返回 `Option<u64>`：
/// `None` 无法区分进程已退出与权限/瞬态失败，保守映射为 [`NativeCreationState::ReadFailure`]，
/// 确保永不因瞬态查询失败误删存活代际的退役记录。
#[cfg(windows)]
pub(crate) fn native_creation_state_for_pid(pid: u32) -> NativeCreationState {
    match super::windows_target::process_creation(pid) {
        Some(filetime) => NativeCreationState::Alive(filetime),
        None => NativeCreationState::ReadFailure,
    }
}

/// 仅测试：可注入的退役落库故障模式。
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetiredFault {
    /// 提交前失败（库中不落行，并返回 `Err`）。
    FailBeforeCommit,
    /// 提交后失败（库中已落行，但仍返回 `Err`，调用方必须拒绝发布新代）。
    FailAfterCommit,
    /// 模拟 `SQLITE_BUSY` 锁忙（库中不落行，并返回 `DatabaseBusy`）。
    SqliteBusy,
}

#[derive(Clone)]
enum RetiredBackend {
    DeviceStore(DeviceStore),
    #[cfg(test)]
    Connection(Arc<Mutex<Connection>>),
}

/// 持久退役表访问句柄（支持生产 `DeviceStore` 与独立 SQLite 测试连接）。
#[derive(Clone)]
pub(crate) struct RetiredIncarnationStore {
    backend: RetiredBackend,
    #[cfg(test)]
    fault: Arc<Mutex<Option<RetiredFault>>>,
}

// 逐窗读会跨越平台内多层布尔/枚举接口。只在这一轮状态读取或确认 Future
// 的调用栈内保留「退役表读不出」；最终丢弃表面的失联结论。不会传给新任务，
// 也不改变注册、替换、实际派发和退役写事务的等待语义。
#[cfg(any(windows, target_os = "macos"))]
tokio::task_local! {
    static RETIREMENT_READ_FAILED: std::cell::Cell<bool>;
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn checked_bridge_read<T>(read: impl FnOnce() -> T) -> Option<T> {
    RETIREMENT_READ_FAILED.sync_scope(std::cell::Cell::new(false), || {
        let value = read();
        (!RETIREMENT_READ_FAILED.with(std::cell::Cell::get)).then_some(value)
    })
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) async fn checked_bridge_confirmation<T>(
    read: impl std::future::Future<Output = T>,
) -> Option<T> {
    RETIREMENT_READ_FAILED
        .scope(std::cell::Cell::new(false), async move {
            let value = read.await;
            (!RETIREMENT_READ_FAILED.with(std::cell::Cell::get)).then_some(value)
        })
        .await
}

impl RetiredIncarnationStore {
    /// 生产默认：附着全局 `~/.tuvis/tuvis.db`。
    #[cfg(not(all(windows, test)))]
    pub(crate) fn global() -> Self {
        Self::from_device_store(DeviceStore::global())
    }

    /// 附着指定的 `DeviceStore`（`NativeHub` 隔离测试传入自身内存库）。
    pub(crate) fn from_device_store(store: DeviceStore) -> Self {
        Self {
            backend: RetiredBackend::DeviceStore(store),
            #[cfg(test)]
            fault: Arc::new(Mutex::new(None)),
        }
    }

    /// 仅测试：创建独立内存 SQLite 退役表（绝不触碰真实 `~/.tuvis/tuvis.db`）。
    #[cfg(test)]
    pub(crate) fn in_memory() -> Self {
        let conn = Connection::open_in_memory().expect("open in-memory retired store");
        ensure_retired_table(&conn).expect("init in-memory retired table");
        Self::from_connection(conn)
    }

    /// 仅测试：附着指定 `rusqlite::Connection`（可用于文件 DB 模拟跨重启）。
    #[cfg(test)]
    pub(crate) fn from_connection(conn: Connection) -> Self {
        Self::from_shared_connection(Arc::new(Mutex::new(conn)))
    }

    /// 仅测试：附着共享连接句柄，方便验证跨重启或检查落库状态。
    #[cfg(test)]
    pub(crate) fn from_shared_connection(conn: Arc<Mutex<Connection>>) -> Self {
        Self {
            backend: RetiredBackend::Connection(conn),
            fault: Arc::new(Mutex::new(None)),
        }
    }

    /// 仅测试：注入下一次 `retire_tx` 故障（一次性）。
    #[cfg(test)]
    pub(crate) fn inject_next_fault(&self, fault: RetiredFault) {
        *self
            .fault
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(fault);
    }

    #[cfg(test)]
    fn take_fault(&self) -> Option<RetiredFault> {
        self.fault
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    fn with_conn<R>(&self, f: impl FnOnce(&rusqlite::Connection) -> R) -> R {
        match &self.backend {
            RetiredBackend::DeviceStore(store) => store.with(f),
            #[cfg(test)]
            RetiredBackend::Connection(conn) => {
                let guard = conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                f(&guard)
            }
        }
    }

    /// 幂等确保退役表存在（用于测试/冷启动兜底）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn ensure_table(&self) -> Result<(), rusqlite::Error> {
        self.with_conn(ensure_retired_table)
    }

    /// 聚合和只读证明可能在调用者已持有数据库锁时读取。一次快照共用一次有界
    /// 尝试，任一查询不明时整份快照失效，不能把多对端误缩成唯一可用对端。
    pub(crate) fn retain_unretired<T>(
        &self,
        mut peers: Vec<T>,
        identity: impl Fn(&T) -> (u32, u64, &str),
    ) -> Vec<T> {
        if peers.is_empty() {
            return peers;
        }
        let read = |conn: &rusqlite::Connection| {
            let mut failed = false;
            peers.retain(|peer| {
                let (pid, creation, incarnation) = identity(peer);
                match is_incarnation_retired(conn, pid, creation, incarnation) {
                    Ok(retired) => !retired,
                    Err(_) => {
                        failed = true;
                        false
                    }
                }
            });
            if failed {
                Vec::new()
            } else {
                peers
            }
        };
        match &self.backend {
            RetiredBackend::DeviceStore(store) => store.try_with(read).unwrap_or_default(),
            #[cfg(test)]
            RetiredBackend::Connection(conn) => conn
                .try_lock()
                .map(|guard| read(&guard))
                .unwrap_or_default(),
        }
    }

    /// 查询某代际是否已持久退役；DB 错误原样传播。
    pub(crate) fn is_retired(
        &self,
        service_pid: u32,
        service_creation: u64,
        incarnation: &str,
    ) -> Result<bool, rusqlite::Error> {
        let query = |conn: &rusqlite::Connection| {
            is_incarnation_retired(conn, service_pid, service_creation, incarnation)
        };
        #[cfg(any(windows, target_os = "macos"))]
        if let Ok(result) = RETIREMENT_READ_FAILED.try_with(|failed| {
            let result = match &self.backend {
                RetiredBackend::DeviceStore(store) => store.try_with(query),
                #[cfg(test)]
                RetiredBackend::Connection(conn) => conn.try_lock().ok().map(|guard| query(&guard)),
            }
            .unwrap_or_else(|| {
                Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                    None,
                ))
            });
            if result.is_err() {
                failed.set(true);
            }
            result
        }) {
            return result;
        }
        self.with_conn(query)
    }

    /// 在事务内持久化退役记录；失败/锁忙一律返回 `Err`。
    #[cfg(all(test, unix))]
    pub(crate) fn retire_tx(
        &self,
        service_pid: u32,
        service_creation: u64,
        incarnation: &str,
        retired_at_ms: i64,
    ) -> Result<(), rusqlite::Error> {
        self.with_conn(|conn| {
            crate::database::dao::opencode_bridge_retired::retire_incarnation_tx(
                conn,
                service_pid,
                service_creation,
                incarnation,
                retired_at_ms,
            )
        })
    }

    /// 按同源同精度三态探针清理已死亡/已换代服务退役记录。
    pub(crate) fn prune_with_probe(
        &self,
        probe: impl Fn(u32) -> NativeCreationState,
    ) -> Result<usize, rusqlite::Error> {
        self.with_conn(|conn| prune_dead_retired_services(conn, probe))
    }
}

/// 在途修订只用于回执后的条件提交，绝不作为插件已完成握手的证据。
pub(crate) struct PendingHandoff {
    pub(crate) retired_old: bool,
    revision: Option<String>,
}

impl PendingHandoff {
    pub(crate) fn confirm(
        &self,
        store: &RetiredIncarnationStore,
        pid: u32,
        creation: u64,
        candidate: &str,
    ) -> Result<(), String> {
        let Some(revision) = &self.revision else {
            return Ok(());
        };
        let confirmed = store
            .with_conn(|conn| {
                crate::database::dao::opencode_bridge_retired::confirm_registration(
                    conn, pid, creation, candidate, revision,
                )
            })
            .map_err(|error| format!("{BRIDGE_RETIRE_PERSIST_FAILED}: {error}"))?;
        if !confirmed {
            return Err("OpenCode bridge registration changed".into());
        }
        Ok(())
    }
}

pub(crate) fn prepare_incarnation_handoff(
    store: &RetiredIncarnationStore,
    pid: u32,
    creation: u64,
    previous: Option<&str>,
    candidate: &str,
    now: i64,
    protocol: HandshakeProtocol,
) -> Result<PendingHandoff, String> {
    use crate::database::dao::opencode_bridge_retired::{has_registered_v2, prepare_registration};
    let persist_error = |error| format!("{BRIDGE_RETIRE_PERSIST_FAILED}: {error}");
    if protocol == HandshakeProtocol::V1Legacy {
        if store
            .with_conn(|conn| has_registered_v2(conn, pid, creation))
            .map_err(persist_error)?
        {
            return Err(BRIDGE_V1_UPGRADE_REQUIRED.into());
        }
        return Ok(PendingHandoff {
            retired_old: false,
            revision: None,
        });
    }
    #[cfg(test)]
    let injected = store.take_fault();
    #[cfg(test)]
    match injected {
        Some(RetiredFault::FailBeforeCommit) => {
            return Err(format!(
                "{BRIDGE_RETIRE_PERSIST_FAILED}: injected failure before commit"
            ))
        }
        Some(RetiredFault::SqliteBusy) => {
            return Err(format!("{BRIDGE_RETIRE_PERSIST_FAILED}: SQLITE_BUSY"))
        }
        _ => {}
    }
    let revision = generate_nonce_hex();
    let retired_old = store
        .with_conn(|conn| {
            prepare_registration(conn, pid, creation, previous, candidate, &revision, now)
        })
        .map_err(persist_error)?
        .ok_or_else(|| format!("{BRIDGE_INCARNATION_RETIRED}: plugin generation is retired"))?;
    #[cfg(test)]
    if injected == Some(RetiredFault::FailAfterCommit) {
        return Err(format!(
            "{BRIDGE_RETIRE_PERSIST_FAILED}: injected failure after commit"
        ));
    }
    Ok(PendingHandoff {
        retired_old,
        revision: Some(revision),
    })
}

#[cfg(test)]
fn commit_incarnation_handoff(
    store: &RetiredIncarnationStore,
    pid: u32,
    creation: u64,
    previous: Option<&str>,
    candidate: &str,
    now: i64,
) -> Result<bool, String> {
    let handoff = prepare_incarnation_handoff(
        store,
        pid,
        creation,
        previous,
        candidate,
        now,
        HandshakeProtocol::V2Nonce,
    )?;
    handoff.confirm(store, pid, creation, candidate)?;
    Ok(handoff.retired_old)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn r3_inbox_e2a_retirement_read_failure_is_local_and_never_attests() {
        let outside = || RETIREMENT_READ_FAILED.try_with(|_| ()).is_err();
        let store = RetiredIncarnationStore::from_connection(Connection::open_in_memory().unwrap());
        // 缺表的错误不能被平台桥原有的布尔返回吞掉，也不能带到握手或下一个任务。
        assert!(outside());
        assert_eq!(
            checked_bridge_read(|| store.is_retired(1, 2, "v2").unwrap_or(false)),
            None
        );
        assert!(outside());
        let observed = checked_bridge_confirmation(async {
            tokio::task::yield_now().await;
            assert!(!outside());
            assert!(tokio::spawn(async move { outside() }).await.unwrap());
            let _ = store.is_retired(1, 2, "v2");
            true
        })
        .await;
        assert_eq!(observed, None);
        assert!(outside());
        assert!(store.is_retired(1, 2, "v2").is_err());
        store.ensure_table().unwrap();
        assert_eq!(
            checked_bridge_read(|| store.is_retired(1, 2, "v2").unwrap()),
            Some(false)
        );
        assert!(outside());
        let pending = checked_bridge_confirmation(async {
            assert!(!outside());
            std::future::pending::<()>().await
        });
        assert!(futures::FutureExt::now_or_never(pending).is_none());
        assert!(outside());
    }

    #[test]
    fn handshake_protocol_parsing_and_nonce_validation() {
        assert_eq!(
            parse_handshake_protocol(&json!({"type": "hello"})),
            Ok(HandshakeProtocol::V1Legacy)
        );
        assert_eq!(
            parse_handshake_protocol(&json!({"protocol": 1})),
            Ok(HandshakeProtocol::V1Legacy)
        );
        assert_eq!(
            parse_handshake_protocol(&json!({"protocol": 2})),
            Ok(HandshakeProtocol::V2Nonce)
        );
        assert!(parse_handshake_protocol(&json!({"protocol": 0})).is_err());
        assert!(parse_handshake_protocol(&json!({"protocol": 3})).is_err());
        assert!(parse_handshake_protocol(&json!({"protocol": "2"})).is_err());
        assert!(parse_handshake_protocol(&json!({"protocol": null})).is_err());

        let n1 = generate_nonce_hex();
        let n2 = generate_nonce_hex();
        assert_eq!(n1.len(), 32);
        assert!(n1.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(n1, n2);

        assert!(verify_v2_ready_frame(
            &json!({"type": "ready", "nonce": n1}),
            &n1
        ));
        assert!(!verify_v2_ready_frame(
            &json!({"type": "ready", "nonce": n2}),
            &n1
        ));
        assert!(!verify_v2_ready_frame(
            &json!({"type": "hello", "nonce": n1}),
            &n1
        ));
        assert!(!verify_v2_ready_frame(
            &json!({"type": "ready", "nonce": ""}),
            ""
        ));
    }

    #[test]
    fn handoff_persists_before_publish_and_rejects_on_all_three_faults() {
        let store = RetiredIncarnationStore::in_memory();
        let pid = 9001;
        let creation = 1_766_000_000_123_456u64;

        // 1) FailBeforeCommit：拒绝发布，且 old 未落库。
        store.inject_next_fault(RetiredFault::FailBeforeCommit);
        let err = commit_incarnation_handoff(&store, pid, creation, Some("old-1"), "new-1", 10)
            .unwrap_err();
        assert!(err.starts_with(BRIDGE_RETIRE_PERSIST_FAILED), "{err}");
        assert!(!store.is_retired(pid, creation, "old-1").unwrap());

        // 2) SqliteBusy：拒绝发布，且 old 未落库。
        store.inject_next_fault(RetiredFault::SqliteBusy);
        let err = commit_incarnation_handoff(&store, pid, creation, Some("old-1"), "new-1", 11)
            .unwrap_err();
        assert!(err.starts_with(BRIDGE_RETIRE_PERSIST_FAILED), "{err}");
        assert!(
            err.contains("locked") || err.contains("SQLITE_BUSY"),
            "{err}"
        );
        assert!(!store.is_retired(pid, creation, "old-1").unwrap());

        // 3) FailAfterCommit：仍拒绝发布新代，但已提交的 old-1 保持退役（宁拒勿漏退）。
        store.inject_next_fault(RetiredFault::FailAfterCommit);
        let err = commit_incarnation_handoff(&store, pid, creation, Some("old-1"), "new-1", 12)
            .unwrap_err();
        assert!(err.starts_with(BRIDGE_RETIRE_PERSIST_FAILED), "{err}");
        assert!(store.is_retired(pid, creation, "old-1").unwrap());

        // 已退役 old-1 即使作为新候选抢先重连也被拒。
        let retired_err =
            commit_incarnation_handoff(&store, pid, creation, None, "old-1", 13).unwrap_err();
        assert!(
            retired_err.starts_with(BRIDGE_INCARNATION_RETIRED),
            "{retired_err}"
        );

        // ReadFailure 探针必须保留退役记录。
        assert_eq!(
            store
                .prune_with_probe(|_| NativeCreationState::ReadFailure)
                .unwrap(),
            0
        );
        assert!(store.is_retired(pid, creation, "old-1").unwrap());

        // 新代 new-1 正常交接成功。
        assert!(!commit_incarnation_handoff(&store, pid, creation, None, "new-1", 14).unwrap());
    }

    #[test]
    fn r3_listener_lifecycle_pending_is_replaceable_and_cannot_confirm_late() {
        let store = RetiredIncarnationStore::in_memory();
        let prepare =
            |id| prepare_incarnation_handoff(&store, 1, 2, None, id, 3, HandshakeProtocol::V2Nonce);
        let pending = prepare("pending").unwrap();
        let winner = prepare("winner").unwrap();
        assert!(pending.confirm(&store, 1, 2, "pending").is_err());
        winner.confirm(&store, 1, 2, "winner").unwrap();
        assert!(!store.is_retired(1, 2, "pending").unwrap());
        assert!(prepare_incarnation_handoff(
            &store,
            1,
            2,
            None,
            "legacy",
            5,
            HandshakeProtocol::V1Legacy
        )
        .is_err());
        let retry = prepare("pending").unwrap();
        retry.confirm(&store, 1, 2, "pending").unwrap();
        assert!(store.is_retired(1, 2, "winner").unwrap());
    }

    #[test]
    fn r3_listener_lifecycle_disconnect_replace_after_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("handoff.sqlite");
        let open = || {
            let store = RetiredIncarnationStore::from_connection(Connection::open(&path).unwrap());
            store.ensure_table().unwrap();
            store
        };
        let store = open();
        assert!(!commit_incarnation_handoff(&store, 42, 100, None, "first", 1).unwrap());
        drop(store);
        let store = open();
        assert!(!commit_incarnation_handoff(&store, 42, 100, None, "first", 2).unwrap());
        assert!(commit_incarnation_handoff(&store, 42, 100, None, "replacement", 3).unwrap());
        drop(store);
        let store = open();
        assert!(commit_incarnation_handoff(&store, 42, 100, None, "first", 4).is_err());
        assert!(!commit_incarnation_handoff(&store, 42, 101, None, "first", 5).unwrap());
    }

    #[test]
    fn handoff_persists_across_store_reopen_file_db() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("retired.sqlite");

        {
            let conn = Connection::open(&db).unwrap();
            let store = RetiredIncarnationStore::from_connection(conn);
            store.ensure_table().unwrap();
            assert!(commit_incarnation_handoff(
                &store,
                1234,
                9_999_888_777,
                Some("inc-old"),
                "inc-new",
                100
            )
            .unwrap());
        }

        // 模拟 Tuvis 重启：重新打开 SQLite 文件。
        let conn = Connection::open(&db).unwrap();
        let reopened = RetiredIncarnationStore::from_connection(conn);
        let err = commit_incarnation_handoff(&reopened, 1234, 9_999_888_777, None, "inc-old", 200)
            .unwrap_err();
        assert!(err.starts_with(BRIDGE_INCARNATION_RETIRED), "{err}");
        assert!(
            !commit_incarnation_handoff(&reopened, 1234, 9_999_888_777, None, "inc-new", 201)
                .unwrap()
        );
    }
}
