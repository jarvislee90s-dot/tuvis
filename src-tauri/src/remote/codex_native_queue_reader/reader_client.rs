//! 父端读者客户端：一次调用 = 一次新进程、一条请求、一条响应、正常退出。
//!
//! 本文件只做传输与监督，不做任何原理由数据库/文件读取：
//! - 全局最多 [`MAX_IN_FLIGHT_READERS`] 个在飞 reader；超限**本地拒绝不排队**；
//! - 预算由本模块按操作固定给出（父端单调 deadline），不接受请求指定超时；
//! - 到点先撤销结果资格，再终止 Job/进程并做有界回收观察；回收未完仍占槽并由
//!   监督者异步完成（D2：迟到结果不得晋升）；
//! - 只有「完整合法响应 + 响应 EOF + 相符退出码 + 子进程已退出」才返回结果；
//!   请求/响应 `id` 与 `op` 必须逐字对位。
//!
//! `ProcessReaderClient::run_once` 是生产端口；`#[cfg(feature =
//! "native-queue-reader-tests")]` 下的 `run_test_session` /
//! `run_raw_bytes_for_tests` 只服务集成夹具（停点控制、原始帧反例、计时），不会
//! 进入候选/发行构建。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::process::{self, ReaderProcess, SpawnFailure};
use super::protocol::{
    self, exit_code_for_error, Expected, ReaderError, ReaderErrorCode, ReaderOp, ReaderStage,
    ReaderSuccess, RootsArgs, Watermark, FRAME_LENGTH_PREFIX_BYTES, MAX_REQUEST_FRAME_BYTES,
};

/// 全局在飞 reader 上限（任务书 §6：最多 2 个；超限本地拒绝，不在锁内排队）。
pub const MAX_IN_FLIGHT_READERS: usize = 2;

/// 到点后用于有界取消/回收观察的额外窗口（任务书 §6：最多 250 ms）。
pub const CLEANUP_OBSERVATION_MS: u32 = 250;

/// 监督线程轮询取消标志/工作线程报告的切片（毫秒）。
const CANCEL_POLL_MS: u64 = 25;

/// 预算初值（毫秒，任务书 §6；集中可调）。
pub const BUDGET_RESOLVE_MS: u64 = 2500;
pub const BUDGET_VERIFY_BOUND_MS: u64 = 1500;
pub const BUDGET_READ_BUSY_MS: u64 = 1500;
pub const BUDGET_READ_MESSAGES_MS: u64 = 2500;
pub const BUDGET_CAPTURE_WATERMARK_MS: u64 = 3500;
pub const BUDGET_READ_APPEND_EVIDENCE_MS: u64 = 3500;
/// 门 1（冻结事务内）与门 2（CLI 阻塞闭包内）各自的预算。
pub const BUDGET_VERIFY_WATERMARK_GATE1_MS: u64 = 1500;
pub const BUDGET_VERIFY_WATERMARK_GATE2_MS: u64 = 2000;

/// `VerifyWatermarkA` 的调用位置（只影响父端预算，不进协议帧）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatermarkGate {
    /// 冻结事务内第一次复核。
    FreezeGate1,
    /// 实际提交后、CLI 阻塞闭包内第二次复核。
    CliGate2,
}

/// 父端操作（与 `protocol::ReaderOp` 一一对应，持有已定型的窄 DTO）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderOperation {
    ResolveApprovedA(RootsArgs),
    VerifyBoundA(Expected),
    ReadMessagesA {
        expected: Expected,
        limit: u16,
    },
    ReadBusyA(Expected),
    CaptureWatermarkA(Expected),
    VerifyWatermarkA {
        expected: Expected,
        watermark: Watermark,
        gate: WatermarkGate,
    },
    CaptureStopProofA {
        expected: Expected,
        target_turn_id: String,
    },
    ReadStopProofA {
        expected: Expected,
        pre: protocol::StopPreProof,
    },
    ReadAppendEvidenceA {
        expected: Expected,
        watermark: Watermark,
        stored_user_end: Option<u64>,
    },
}

impl ReaderOperation {
    pub fn op(&self) -> ReaderOp {
        match self {
            Self::ResolveApprovedA(_) => ReaderOp::ResolveApprovedA,
            Self::VerifyBoundA(_) => ReaderOp::VerifyBoundA,
            Self::ReadMessagesA { .. } => ReaderOp::ReadMessagesA,
            Self::ReadBusyA(_) => ReaderOp::ReadBusyA,
            Self::CaptureWatermarkA(_) => ReaderOp::CaptureWatermarkA,
            Self::VerifyWatermarkA { .. } => ReaderOp::VerifyWatermarkA,
            Self::ReadAppendEvidenceA { .. } => ReaderOp::ReadAppendEvidenceA,
            Self::CaptureStopProofA { .. } => ReaderOp::CaptureStopProofA,
            Self::ReadStopProofA { .. } => ReaderOp::ReadStopProofA,
        }
    }

    /// 固定预算（父端单调 deadline 的唯一来源）。
    pub fn budget(&self) -> Duration {
        let millis = match self {
            Self::ResolveApprovedA(_) => BUDGET_RESOLVE_MS,
            Self::VerifyBoundA(_) => BUDGET_VERIFY_BOUND_MS,
            Self::ReadMessagesA { .. } => BUDGET_READ_MESSAGES_MS,
            Self::ReadBusyA(_) => BUDGET_READ_BUSY_MS,
            Self::CaptureWatermarkA(_) => BUDGET_CAPTURE_WATERMARK_MS,
            Self::VerifyWatermarkA { gate, .. } => match gate {
                WatermarkGate::FreezeGate1 => BUDGET_VERIFY_WATERMARK_GATE1_MS,
                WatermarkGate::CliGate2 => BUDGET_VERIFY_WATERMARK_GATE2_MS,
            },
            Self::ReadAppendEvidenceA { .. } => BUDGET_READ_APPEND_EVIDENCE_MS,
            Self::CaptureStopProofA { .. } | Self::ReadStopProofA { .. } => {
                super::stop_deadline::STOP_PROOF_BUDGET_MS
            }
        };
        Duration::from_millis(millis)
    }

    fn args_json(&self) -> Result<serde_json::Value, ReaderClientError> {
        let value = match self {
            Self::ResolveApprovedA(roots) => serde_json::to_value(roots),
            Self::VerifyBoundA(expected) => serde_json::to_value(expected),
            Self::ReadMessagesA { expected, limit } => {
                Ok(serde_json::json!({ "expected": expected, "limit": limit }))
            }
            Self::ReadBusyA(expected) => serde_json::to_value(expected),
            Self::CaptureWatermarkA(expected) => serde_json::to_value(expected),
            Self::VerifyWatermarkA {
                expected,
                watermark,
                ..
            } => Ok(serde_json::json!({ "expected": expected, "watermark": watermark })),
            Self::CaptureStopProofA {
                expected,
                target_turn_id,
            } => Ok(serde_json::json!({"expected": expected, "target_turn_id": target_turn_id})),
            Self::ReadStopProofA { expected, pre } => {
                Ok(serde_json::json!({"expected": expected, "pre": pre}))
            }
            Self::ReadAppendEvidenceA {
                expected,
                watermark,
                stored_user_end,
            } => Ok(serde_json::json!({
                "expected": expected,
                "watermark": watermark,
                "stored_user_end": stored_user_end,
            })),
        };
        value.map_err(|_| {
            ReaderClientError::InvalidCall(ReaderError::new(
                ReaderErrorCode::InvalidRequest,
                ReaderStage::Request,
            ))
        })
    }

    /// 词法/跨字段校验（父端发前本地拒绝；业务证明在 reader 内）。
    pub fn validate(&self, thread_id: &str) -> Result<(), ReaderError> {
        let invalid = || ReaderError::new(ReaderErrorCode::InvalidRequest, ReaderStage::Request);
        match self {
            Self::ResolveApprovedA(roots) => {
                if roots.roots.validate() {
                    Ok(())
                } else {
                    Err(invalid())
                }
            }
            Self::VerifyBoundA(expected)
            | Self::ReadBusyA(expected)
            | Self::CaptureWatermarkA(expected) => expected
                .validate(thread_id)
                .map_err(|code| ReaderError::new(code, ReaderStage::Request)),
            Self::CaptureStopProofA {
                expected,
                target_turn_id,
            } => {
                expected
                    .validate(thread_id)
                    .map_err(|code| ReaderError::new(code, ReaderStage::Request))?;
                if target_turn_id.is_empty()
                    || target_turn_id.len() > protocol::MAX_TURN_ID_UTF8_BYTES
                {
                    return Err(invalid());
                }
                Ok(())
            }
            Self::ReadStopProofA { expected, pre } => {
                expected
                    .validate(thread_id)
                    .map_err(|code| ReaderError::new(code, ReaderStage::Request))?;
                if !pre.eligible(expected, &pre.anchor.turn_id) {
                    return Err(invalid());
                }
                Ok(())
            }
            Self::ReadMessagesA { expected, limit } => {
                if !(1..=protocol::READ_MESSAGES_LIMIT_MAX).contains(limit) {
                    return Err(ReaderError::new(
                        ReaderErrorCode::LimitExceeded,
                        ReaderStage::Request,
                    ));
                }
                expected
                    .validate(thread_id)
                    .map_err(|code| ReaderError::new(code, ReaderStage::Request))
            }
            Self::VerifyWatermarkA {
                expected,
                watermark,
                ..
            }
            | Self::ReadAppendEvidenceA {
                expected,
                watermark,
                ..
            } => {
                expected
                    .validate(thread_id)
                    .map_err(|code| ReaderError::new(code, ReaderStage::Request))?;
                if !watermark.validate(thread_id)
                    || watermark.file_id != expected.rollout.file_id
                    || watermark.session_meta_id != expected.session_meta.id
                {
                    return Err(invalid());
                }
                Ok(())
            }
        }
    }

    fn encode_request(
        &self,
        id: &str,
        thread_id: &str,
        test_json: Option<serde_json::Value>,
    ) -> Result<Vec<u8>, ReaderClientError> {
        let args = self.args_json()?;
        let mut object = serde_json::Map::new();
        object.insert("v".into(), serde_json::json!(protocol::PROTOCOL_VERSION));
        object.insert("id".into(), serde_json::json!(id));
        object.insert("op".into(), serde_json::json!(self.op()));
        object.insert("thread_id".into(), serde_json::json!(thread_id));
        object.insert("args".into(), args);
        if let Some(test) = test_json {
            object.insert("test".into(), test);
        }
        let frame = serde_json::to_vec(&object).map_err(|_| {
            ReaderClientError::InvalidCall(ReaderError::new(
                ReaderErrorCode::InvalidRequest,
                ReaderStage::Request,
            ))
        })?;
        if frame.len() > MAX_REQUEST_FRAME_BYTES {
            return Err(ReaderClientError::InvalidCall(ReaderError::new(
                ReaderErrorCode::LimitExceeded,
                ReaderStage::Request,
            )));
        }
        Ok(frame)
    }
}

/// 一次客户端调用：线程 ID + 固定操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderCall {
    pub thread_id: String,
    pub operation: ReaderOperation,
    /// 本次启动认可的范围（父端私有启动描述）。
    ///
    /// 只进**本次**子进程的环境白名单：reader 在**首个文件打开前**用它对位
    /// 请求的 A/roots（不符即拒）。`None` = 本次调用不带启动范围（此时 reader
    /// 侧不做 A 对位；只允许明确允许的临时根 E2E/进程测试夹具使用）。
    pub(crate) startup: Option<super::process::StartupScope>,
}

impl ReaderCall {
    pub fn new(thread_id: impl Into<String>, operation: ReaderOperation) -> Self {
        Self {
            thread_id: thread_id.into(),
            operation,
            startup: None,
        }
    }

    /// 附带本次启动认可的范围（A + 隔离资料根 + 原始 `.codex` 根）。
    pub(crate) fn with_startup(mut self, startup: super::process::StartupScope) -> Self {
        self.startup = Some(startup);
        self
    }
}

/// 成功结果（id 为本次关联号）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderOutcome {
    pub id: String,
    pub result: ReaderSuccess,
}

pub use super::stop_deadline::FreshStopPreProof;
use super::stop_deadline::StopProofDeadline;

#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) use super::stop_read_proof::FreshStopProof;

/// 到点/取消后的回收观察。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupObservation {
    ReapedWithin {
        elapsed_ms: u64,
    },
    /// 有界观察窗内未回收；监督者线程继续等待并持有进程槽。
    ReaperPending,
}

/// 父端宿主失败类别（固定枚举，不外泄 Win32 原串）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostFailure {
    Slot,
    Executable,
    ExecutableIdentityDrift,
    Pipe,
    AttributeList,
    Environment,
    CreateProcess,
    JobCreate,
    JobAssign,
    ImageIdentity,
    WriteRequest,
    Resume,
    Wait,
    ExitCode,
    PipeRead,
}

/// 协议违例类别（父端传输/校验错误，与 reader 业务拒绝分开）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolViolation {
    ResponseTooLarge,
    FrameTooShort,
    FrameLengthMismatch,
    ExtraBytes,
    JsonInvalid,
    EnvelopeInvalid,
    ResultShape,
    CorrelationMismatch,
    ExitCodeMismatch,
    MissingFrame,
}

/// 父端客户端错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderClientError {
    /// 全局 2 个在飞 reader 已满：本地拒绝，不排队。
    SlotUnavailable,
    /// 调用方构造的 DTO/预算参数非法（父端编程错误）。
    InvalidCall(ReaderError),
    TimedOut {
        cleanup: CleanupObservation,
        elapsed_ms: u64,
    },
    Cancelled {
        cleanup: CleanupObservation,
        elapsed_ms: u64,
    },
    HostUnavailable(HostFailure),
    ProtocolViolation(ProtocolViolation),
    CloseFailed,
    /// reader 返回了合法错误帧（保留精确 code/stage，未经父端改写）。
    ReaderRejected(ReaderError),
}

impl From<SpawnFailure> for HostFailure {
    fn from(value: SpawnFailure) -> Self {
        match value {
            SpawnFailure::Executable => Self::Executable,
            SpawnFailure::ExecutableIdentityDrift => Self::ExecutableIdentityDrift,
            SpawnFailure::Pipe => Self::Pipe,
            SpawnFailure::AttributeList => Self::AttributeList,
            SpawnFailure::Environment => Self::Environment,
            SpawnFailure::CreateProcess => Self::CreateProcess,
            SpawnFailure::JobCreate => Self::JobCreate,
            SpawnFailure::JobAssign => Self::JobAssign,
            SpawnFailure::ImageIdentity => Self::ImageIdentity,
            SpawnFailure::WriteRequest => Self::WriteRequest,
            SpawnFailure::Resume => Self::Resume,
        }
    }
}

/// 父端取消标志（应用关闭/调用方撤回）；不跨 reader 进程。
#[derive(Debug, Clone, Default)]
pub struct ReaderCancelFlag(Arc<AtomicBool>);

impl ReaderCancelFlag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// 窄读者端口：生产固定 [`ProcessReaderClient`]，测试夹具可装配脚本实现。
pub trait ReaderClient: Send + Sync {
    fn run_once(&self, call: &ReaderCall) -> Result<ReaderOutcome, ReaderClientError>;
}

// ============================================================
// 调用端统一入口（生产 / 测试注入）
// ============================================================

/// 生产进程单例：一次 pin 映像并复用，避免每次调用重复定位/校验。
/// 构造结果（含失败类别）一并缓存，`OnceLock` 的闭包只运行一次。
#[cfg(not(test))]
static DEFAULT_READER_CLIENT: std::sync::OnceLock<Result<Arc<dyn ReaderClient>, HostFailure>> =
    std::sync::OnceLock::new();

// 测试注入端口（线程本地；沿用 `codex_native_queue` 的 `TEST_*` 隔离惯例）。
// `None` = 本线程未注入；此时 `run_once` **必须拒绝**，绝不 `current_exe()`
// 启动 libtest harness，也绝不回落真实子进程。
#[cfg(test)]
thread_local! {
    static TEST_READER_CLIENT: std::cell::RefCell<Option<Arc<dyn ReaderClient>>> =
        const { std::cell::RefCell::new(None) };
}

/// 安装/清空当前线程的脚本客户端（`None` = 清空）。
///
/// 调用方必须用 RAII 守卫在用例结束时清空，避免线程复用串扰；与项目其它
/// `install_test_*` 惯例一致。
#[cfg(test)]
pub(crate) fn install_test_reader_client(client: Option<Arc<dyn ReaderClient>>) {
    TEST_READER_CLIENT.with(|slot| {
        *slot.borrow_mut() = client;
    });
}

/// 调用端统一入口（**本线程**）。
///
/// - 生产构建：复用缓存的 `ProcessReaderClient::for_current_process()`（pin 一次）；
/// - `cfg(test)`：只读当前线程注入的脚本客户端；未注入一律
///   `HostUnavailable(Executable)` 显式拒绝，**没有真实进程兜底**。
#[allow(dead_code)]
pub(crate) fn run_once(call: &ReaderCall) -> Result<ReaderOutcome, ReaderClientError> {
    #[cfg(test)]
    {
        let injected = TEST_READER_CLIENT.with(|slot| slot.borrow().clone());
        let client = injected.ok_or(ReaderClientError::HostUnavailable(HostFailure::Executable))?;
        client.run_once(call)
    }
    #[cfg(not(test))]
    {
        let client = DEFAULT_READER_CLIENT.get_or_init(|| {
            match ProcessReaderClient::for_current_process() {
                Ok(client) => Ok(Arc::new(client) as Arc<dyn ReaderClient>),
                Err(ReaderClientError::HostUnavailable(failure)) => Err(failure),
                Err(_) => Err(HostFailure::Executable),
            }
        });
        match client {
            Ok(client) => client.run_once(call),
            Err(failure) => Err(ReaderClientError::HostUnavailable(*failure)),
        }
    }
}

/// 取「本次调用」应使用的读者端口 `Arc`（跨 blocking 边界必须**先捕获**）。
///
/// 纪律（设计 §1）：`cfg(test)` 的注入端口是**线程局部**的——把读者调用移入
/// `spawn_blocking` 后会落到**另一个线程**，线程局部缝**不可见**。因此调用方
/// 必须在**移入 blocking 闭包之前**捕获本次端口 `Arc`，随闭包一起移动。
///
/// - `cfg(test)`：读当前线程注入的脚本客户端；未注入 → `None`（调用方必须
///   **拒绝**，绝不 `current_exe()` 启动 libtest harness）。
/// - 生产构建：返回缓存的生产端口 `Arc`。
#[cfg(test)]
pub(crate) fn capture_reader_client() -> Option<Arc<dyn ReaderClient>> {
    TEST_READER_CLIENT.with(|slot| slot.borrow().clone())
}

#[cfg(not(test))]
pub(crate) fn capture_reader_client() -> Option<Arc<dyn ReaderClient>> {
    let client =
        DEFAULT_READER_CLIENT.get_or_init(|| match ProcessReaderClient::for_current_process() {
            Ok(client) => Ok(Arc::new(client) as Arc<dyn ReaderClient>),
            Err(ReaderClientError::HostUnavailable(failure)) => Err(failure),
            Err(_) => Err(HostFailure::Executable),
        });
    client.clone().ok()
}

/// 用**显式给定**的端口跑一次读者调用（跨 blocking 边界的唯一正确姿势）。
pub(crate) fn run_once_with(
    client: &Arc<dyn ReaderClient>,
    call: &ReaderCall,
) -> Result<ReaderOutcome, ReaderClientError> {
    client.run_once(call)
}

// ============================================================
// 测试入口的显式启动范围（fail-closed，不从帧反推授权）
// ============================================================

// 测试夹具显式安装的 reader 启动范围（批准线程 + 隔离资料根 + 原始 `.codex`
// 根）。只来自夹具配置（本次测试的子进程私有环境白名单），**不解析请求帧**；
// 与生产父端 `identity::set_startup_scope` 是两条互不混淆的入口。未安装时
// raw 测试入口与停点会话都 fail-closed。
#[cfg(feature = "native-queue-reader-tests")]
thread_local! {
    static TEST_READER_STARTUP_SCOPE: std::cell::RefCell<
        Option<super::process::StartupScope>,
    > = const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "native-queue-reader-tests")]
fn test_reader_startup_scope() -> Option<super::process::StartupScope> {
    TEST_READER_STARTUP_SCOPE.with(|slot| slot.borrow().clone())
}

/// 测试夹具：显式安装本次 reader 的启动范围。三个值必须来自夹具配置（批准
/// 线程 + 隔离资料根 + 原始 `.codex` 根），形状非法即拒；**不接受**从请求帧
/// 反推的 A/roots。
#[cfg(feature = "native-queue-reader-tests")]
pub fn set_test_reader_startup_scope(
    thread_id: &str,
    data_root: &str,
    codex_home: &str,
) -> Result<(), ReaderClientError> {
    let scope = process::StartupScope::new(thread_id, data_root, codex_home).ok_or_else(|| {
        ReaderClientError::InvalidCall(ReaderError::new(
            ReaderErrorCode::InvalidRequest,
            ReaderStage::Request,
        ))
    })?;
    TEST_READER_STARTUP_SCOPE.with(|slot| *slot.borrow_mut() = Some(scope));
    Ok(())
}

/// 生产实现：每次调用启动一个新的 `tuvis.exe --tuvis-nq-reader-v1`。
pub struct ProcessReaderClient {
    executable_path: PathBuf,
    executable_identity: (u32, u64),
}

impl std::fmt::Debug for ProcessReaderClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessReaderClient")
            .field("executable", &self.executable_path)
            .finish_non_exhaustive()
    }
}

impl ProcessReaderClient {
    /// 用当前进程映像作为读者宿主（生产候选）。
    pub fn for_current_process() -> Result<Self, ReaderClientError> {
        let path = std::env::current_exe()
            .map_err(|_| ReaderClientError::HostUnavailable(HostFailure::Executable))?;
        Self::from_path(path)
    }

    fn from_path(path: PathBuf) -> Result<Self, ReaderClientError> {
        let pinned = process::pin_executable(&path)
            .map_err(|failure| ReaderClientError::HostUnavailable(failure.into()))?;
        Ok(Self {
            executable_path: pinned.path,
            executable_identity: pinned.identity,
        })
    }

    /// 测试构建专用：显式指定已构建的真实 `tuvis.exe`（仅 feature 打开时存在）。
    #[cfg(any(feature = "native-queue-reader-tests", test))]
    pub fn with_executable_for_tests(path: impl Into<PathBuf>) -> Result<Self, ReaderClientError> {
        let path = std::path::absolute(path.into())
            .map_err(|_| ReaderClientError::HostUnavailable(HostFailure::Executable))?;
        Self::from_path(path)
    }

    /// 生产入口：固定预算、无外部取消。
    pub fn run_once_with_cancel(
        &self,
        call: &ReaderCall,
        cancel: &ReaderCancelFlag,
    ) -> Result<ReaderOutcome, ReaderClientError> {
        self.run_once_inner(call, None, Some(cancel), TestRunOptions::default(), None)
            .0
    }

    /// Stop caller passes its single shared deadline. Never increases the operation budget.
    pub fn run_once_before(
        &self,
        call: &ReaderCall,
        cancel: &ReaderCancelFlag,
        deadline: Instant,
    ) -> Result<ReaderOutcome, ReaderClientError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ReaderClientError::TimedOut {
                cleanup: CleanupObservation::ReapedWithin { elapsed_ms: 0 },
                elapsed_ms: 0,
            });
        }
        let outcome = self
            .run_once_inner(
                call,
                Some(remaining.min(call.operation.budget())),
                Some(cancel),
                TestRunOptions::default(),
                None,
            )
            .0?;
        if Instant::now() >= deadline {
            return Err(ReaderClientError::TimedOut {
                cleanup: CleanupObservation::ReapedWithin { elapsed_ms: 0 },
                elapsed_ms: 0,
            });
        }
        Ok(outcome)
    }

    pub fn capture_fresh_stop_proof(
        &self,
        call: &ReaderCall,
        cancel: &ReaderCancelFlag,
        deadline: Instant,
    ) -> Result<FreshStopPreProof, ReaderClientError> {
        let proof_deadline = StopProofDeadline::new(Instant::now(), deadline);
        if !matches!(&call.operation, ReaderOperation::CaptureStopProofA { .. }) {
            return Err(ReaderClientError::InvalidCall(ReaderError::new(
                ReaderErrorCode::InvalidRequest,
                ReaderStage::Request,
            )));
        }
        let outcome = self.run_once_before(call, cancel, proof_deadline.expires_at())?;
        let ReaderSuccess::CaptureStopProofA(proof) = outcome.result else {
            return Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::ResultShape,
            ));
        };
        Ok(FreshStopPreProof::from_reader(proof, proof_deadline))
    }

    /// Uses the original persisted scope and pre-proof of a loaded attempt.
    /// Read purpose and revision are frozen before spawning; a pre-terminal
    /// observation can never serve as the explicit resume read.
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    #[allow(dead_code)] // T4 connects this endpoint.
    pub(crate) fn read_fresh_stop_proof(
        &self,
        request: crate::database::dao::codex_windows_stop_attempt::StopReadRequest,
        startup: super::process::StartupScope,
        cancel: &ReaderCancelFlag,
        deadline: Instant,
    ) -> Result<FreshStopProof, ReaderClientError> {
        let proof_deadline = StopProofDeadline::new(Instant::now(), deadline);
        let (thread_id, expected, pre) = request.reader_inputs();
        let call = ReaderCall::new(
            thread_id,
            ReaderOperation::ReadStopProofA {
                expected: expected.clone(),
                pre: pre.clone(),
            },
        )
        .with_startup(startup);
        let outcome = self.run_once_before(&call, cancel, proof_deadline.expires_at())?;
        let ReaderSuccess::ReadStopProofA(proof) = outcome.result else {
            return Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::ResultShape,
            ));
        };
        Ok(FreshStopProof::from_reader(proof, proof_deadline, request))
    }

    /// **测试专用**：以显式预算跑一次（不改变生产预算常量）。
    ///
    /// 用途：真子进程门禁在**高负载**机器上可能超出固定 2500ms 预算（2026-12-11
    /// 实测：与 17 个 HTTP 用例同进程跑时 Resolve 需 2778ms）。测试需要区分
    /// 「协议/范围拒绝」与「机器慢」，因此允许显式放宽；生产路径仍用固定预算。
    #[cfg(all(test, windows))]
    pub(crate) fn run_once_with_budget_for_test(
        &self,
        call: &ReaderCall,
        budget: Duration,
    ) -> Result<ReaderOutcome, ReaderClientError> {
        self.run_once_inner(
            call,
            Some(budget),
            Some(&ReaderCancelFlag::new()),
            TestRunOptions::default(),
            None,
        )
        .0
    }

    fn run_once_inner(
        &self,
        call: &ReaderCall,
        budget_override: Option<Duration>,
        cancel: Option<&ReaderCancelFlag>,
        test_options: TestRunOptions,
        hooks: Option<TestHooks>,
    ) -> (Result<ReaderOutcome, ReaderClientError>, ReaderRunStats) {
        let started = Instant::now();
        let mut stats = ReaderRunStats::default();
        if let Err(error) = call.operation.validate(&call.thread_id) {
            return (Err(ReaderClientError::InvalidCall(error)), stats);
        }
        let budget = budget_override.unwrap_or_else(|| call.operation.budget());
        let id = random_hex_32();
        #[cfg(feature = "native-queue-reader-tests")]
        let test_json = match test_options.wire {
            Some(test) => match serde_json::to_value(test) {
                Ok(value) => Some(value),
                Err(_) => {
                    return (
                        Err(ReaderClientError::InvalidCall(ReaderError::new(
                            ReaderErrorCode::InvalidRequest,
                            ReaderStage::Request,
                        ))),
                        stats,
                    );
                }
            },
            None => None,
        };
        #[cfg(not(feature = "native-queue-reader-tests"))]
        let test_json: Option<serde_json::Value> = None;
        let request_frame = match call
            .operation
            .encode_request(&id, &call.thread_id, test_json)
        {
            // 父端组好 JSON 后必须加 4 字节小端长度前缀；raw 测试通道才是原样字节。
            Ok(frame) => protocol::encode_frame(&frame),
            Err(error) => return (Err(error), stats),
        };
        let supervised = match self.supervise(
            request_frame,
            call.operation.op().max_response_bytes() + FRAME_LENGTH_PREFIX_BYTES,
            budget,
            cancel,
            call.startup.clone(),
            test_options.forbid_handle(),
            hooks,
            started,
        ) {
            Ok(supervised) => supervised,
            Err(error) => return (Err(error), stats),
        };
        stats = supervised.stats;
        let parsed = parse_typed_response(call, &id, &supervised);
        let parsed = admit_parsed_result(parsed, started, budget, cancel);
        stats.total_ms = started.elapsed().as_millis() as u64;
        (parsed, stats)
    }

    #[allow(clippy::too_many_arguments)]
    fn supervise(
        &self,
        request_frame: Vec<u8>,
        max_stdout: usize,
        budget: Duration,
        cancel: Option<&ReaderCancelFlag>,
        startup: Option<super::process::StartupScope>,
        forbid_handle: Option<u64>,
        hooks: Option<TestHooks>,
        started: Instant,
    ) -> Result<SupervisedOutput, ReaderClientError> {
        let Some(slot) = ReaderSlot::acquire() else {
            return Err(ReaderClientError::SlotUnavailable);
        };
        // D2：pin → CreateProcessW → 同步写请求 → 同步读 EOF → 等待退出**整体**
        // 在工作线程内执行，调用方只做同一个单调 deadline 下的有界同步等待。
        // Job 句柄先于创建工作线程建立：即使工作线程卡在 CreateProcessW/管道
        // I/O 里，本线程也能先撤销结果资格并终止整棵 Job；槽位随工作线程一起
        // 持有，直到子进程被回收/关闭，绝不提前释放。
        let job = match process::create_job() {
            Ok(job) => Arc::new(job),
            Err(failure) => {
                drop(slot);
                return Err(ReaderClientError::HostUnavailable(failure.into()));
            }
        };
        let deadline = started + budget;
        let cancelled = Arc::new(AtomicBool::new(false));
        let (report_tx, report_rx) = std::sync::mpsc::channel::<WorkerReport>();
        let worker = {
            let context = WorkerContext {
                executable_path: self.executable_path.clone(),
                expected_identity: self.executable_identity,
                job: Arc::clone(&job),
                cancelled: Arc::clone(&cancelled),
                slot,
                request_frame,
                max_stdout,
                startup,
                forbid_handle,
                hooks,
                deadline,
                started,
            };
            std::thread::Builder::new()
                .name("nq-reader-supervisor".into())
                .spawn(move || {
                    let report = run_worker(context);
                    let _ = report_tx.send(report);
                })
        };
        let worker = match worker {
            Ok(worker) => worker,
            // 线程创建失败：闭包（连同槽位）已被丢弃，Job 句柄随本函数返回关闭。
            Err(_) => {
                return Err(ReaderClientError::HostUnavailable(HostFailure::Wait));
            }
        };
        // 唯一的父端等待点：同一个单调 deadline 下有界同步等待；时钟可注入，
        // 便于对「到点返回 Timeout、迟到结果不晋升」做确定性单测。
        let (verdict, report) = wait_for_report(
            &report_rx,
            cancel,
            deadline,
            Duration::from_millis(CANCEL_POLL_MS),
            Instant::now,
        );
        match verdict {
            WaitVerdict::Ready => {
                let _ = worker.join();
                match report {
                    Some(report) => report.result,
                    // 通道已给出 Ready 却无值：只可能是实现错误，按宿主失败拒绝。
                    None => Err(ReaderClientError::HostUnavailable(HostFailure::Wait)),
                }
            }
            WaitVerdict::Cancelled => {
                cancelled.store(true, Ordering::SeqCst);
                process::terminate_job(&job);
                let cleanup = observe_worker_exit(&report_rx, worker, Arc::clone(&job));
                Err(ReaderClientError::Cancelled {
                    cleanup,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
            }
            WaitVerdict::TimedOut => {
                // 先撤销结果资格（标记 + 终止整棵 Job），再作有界回收观察；
                // 工作线程交付的迟到报告永远不会被本函数返回。
                cancelled.store(true, Ordering::SeqCst);
                process::terminate_job(&job);
                let cleanup = observe_worker_exit(&report_rx, worker, Arc::clone(&job));
                Err(ReaderClientError::TimedOut {
                    cleanup,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
            }
            WaitVerdict::Disconnected => {
                // 工作线程异常终止（panic）且未回传报告：按宿主失败拒绝。
                let _ = worker.join();
                Err(ReaderClientError::HostUnavailable(HostFailure::Wait))
            }
        }
    }

    /// 测试构建专用：发送任意原始 stdin 字节并回传原始 stdout/退出码。
    ///
    /// 启动范围必须由夹具经 [`set_test_reader_startup_scope`] **显式安装**，绝不
    /// 从原始帧反推授权；未安装时本地 fail-closed（无帧、无子进程副作用）。
    #[cfg(feature = "native-queue-reader-tests")]
    pub fn run_raw_bytes_for_tests(
        &self,
        stdin_bytes: &[u8],
        budget: Duration,
    ) -> Result<RawReaderRun, ReaderClientError> {
        let scope = test_reader_startup_scope().ok_or_else(|| {
            ReaderClientError::InvalidCall(ReaderError::new(
                ReaderErrorCode::InvalidRequest,
                ReaderStage::Request,
            ))
        })?;
        let started = Instant::now();
        let output = self.supervise(
            stdin_bytes.to_vec(),
            protocol::MAX_RESPONSE_BYTES_READ_MESSAGES + FRAME_LENGTH_PREFIX_BYTES,
            budget,
            None,
            Some(scope),
            None,
            None,
            started,
        )?;
        Ok(RawReaderRun {
            exit_code: output.exit_code,
            stdout_bytes: output.stdout,
            stats: output.stats,
        })
    }
}

impl ReaderClient for ProcessReaderClient {
    fn run_once(&self, call: &ReaderCall) -> Result<ReaderOutcome, ReaderClientError> {
        // 默认入口也必须走取消感知路径（否则 `run_once` 永远看不到取消标志，
        // 与 `run_once_with_cancel` 行为分叉）。
        self.run_once_with_cancel(call, &ReaderCancelFlag::new())
    }
}

/// 有界等待的结论（与通道结果分开，便于对时钟做确定性单测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitVerdict {
    /// 工作线程已交付报告（含成功/失败，均已在预算内）。
    Ready,
    Cancelled,
    TimedOut,
    /// 工作线程提前消失（panic 未回传）。
    Disconnected,
}

/// 父端唯一的等待点：在 `deadline` 前有界等待工作线程报告。
///
/// - 每个切片先看取消标志，再看单调 deadline（到点**立即**返回 `TimedOut`，
///   不因工作线程仍在运行而多等）；
/// - 时钟由 `now` 注入，测试可给出确定的「已到点」时钟，验证迟到报告绝不晋升。
fn wait_for_report(
    report_rx: &std::sync::mpsc::Receiver<WorkerReport>,
    cancel: Option<&ReaderCancelFlag>,
    deadline: Instant,
    slice: Duration,
    now: impl Fn() -> Instant,
) -> (WaitVerdict, Option<WorkerReport>) {
    loop {
        if cancel.is_some_and(ReaderCancelFlag::is_cancelled) {
            return (WaitVerdict::Cancelled, None);
        }
        let current = now();
        if current >= deadline {
            return (WaitVerdict::TimedOut, None);
        }
        let wait = deadline.saturating_duration_since(current).min(slice);
        match report_rx.recv_timeout(wait) {
            Ok(report) => return (WaitVerdict::Ready, Some(report)),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return (WaitVerdict::Disconnected, None),
        }
    }
}

struct SupervisedOutput {
    stdout: Vec<u8>,
    exit_code: i32,
    stats: ReaderRunStats,
}

/// 工作线程回传：成功输出或 typed 失败（两者都已关闭子进程并释放槽位）。
struct WorkerReport {
    result: Result<SupervisedOutput, ReaderClientError>,
}

/// 工作线程上下文：`pin → create → write → read → wait` 全部在其中完成。
struct WorkerContext {
    executable_path: PathBuf,
    expected_identity: (u32, u64),
    /// 先于工作线程创建的 Job：本线程可在到点时直接终止整棵 Job。
    job: Arc<process::OwnedHandle>,
    /// 到点/取消标记：工作线程在关键同步点自查，尽早停止并回收。
    cancelled: Arc<AtomicBool>,
    /// 进程槽随工作线程持有到子进程关闭之后（回收未完不提前释放）。
    slot: ReaderSlot,
    request_frame: Vec<u8>,
    max_stdout: usize,
    startup: Option<super::process::StartupScope>,
    forbid_handle: Option<u64>,
    hooks: Option<TestHooks>,
    deadline: Instant,
    started: Instant,
}

fn run_worker(context: WorkerContext) -> WorkerReport {
    let WorkerContext {
        executable_path,
        expected_identity,
        job,
        cancelled,
        slot,
        request_frame,
        max_stdout,
        startup,
        forbid_handle,
        mut hooks,
        deadline,
        started,
    } = context;
    // 被终止的 Job：无论 `CreateProcessW`/写/读卡在哪一步，子进程都会被 Job 杀掉；
    // 这里只需在关键同步点尽早返回，绝不晋升任何结果。
    let aborted = |cancelled: &Arc<AtomicBool>| -> bool {
        cancelled.load(Ordering::SeqCst) || Instant::now() >= deadline
    };
    // 每次调用重新钉住映像并核验与构造时的同一身份（更新/移动期间可拒绝一次）。
    // pin 句柄必须活到 `CreateProcessW` 返回之后（见 `PinnedExecutable`）。
    let pinned = match process::pin_executable(&executable_path) {
        Ok(pinned) => pinned,
        Err(failure) => {
            drop(slot);
            return WorkerReport {
                result: Err(ReaderClientError::HostUnavailable(failure.into())),
            };
        }
    };
    if pinned.identity != expected_identity {
        drop(slot);
        return WorkerReport {
            result: Err(ReaderClientError::HostUnavailable(
                HostFailure::ExecutableIdentityDrift,
            )),
        };
    }
    if aborted(&cancelled) {
        drop(pinned);
        drop(slot);
        return WorkerReport {
            result: Err(ReaderClientError::TimedOut {
                cleanup: CleanupObservation::ReapedWithin { elapsed_ms: 0 },
                elapsed_ms: started.elapsed().as_millis() as u64,
            }),
        };
    }
    let pipe_setup = if hooks.is_some() {
        Some(process::TestPipeSetup {
            ready_resume: true,
            forbid_handle,
        })
    } else if forbid_handle.is_some() {
        Some(process::TestPipeSetup {
            ready_resume: false,
            forbid_handle,
        })
    } else {
        None
    };
    let scope = random_hex_32();
    // Job 已在监督线程建立并传入；`spawn_reader` 在 `CreateProcessW` 后立刻把子进程
    // 挂入该 Job，pin 句柄在整个调用期间保持打开（`pinned` 活到函数末尾）。
    let child = match process::spawn_reader_in_job(
        &pinned,
        Arc::clone(&job),
        &scope,
        startup.as_ref(),
        &request_frame,
        pipe_setup,
    ) {
        Ok(child) => child,
        Err(failure) => {
            drop(pinned);
            drop(slot);
            return WorkerReport {
                result: Err(ReaderClientError::HostUnavailable(failure.into())),
            };
        }
    };
    let mut stats = ReaderRunStats {
        spawn_ms: started.elapsed().as_millis() as u64,
        ..ReaderRunStats::default()
    };
    let mut stdout: Vec<u8> = Vec::new();
    let mut stdout_overflow = false;
    let mut stderr_bytes = 0_u64;
    #[allow(unused_mut)] // 仅测试构建的停点分支会赋值。
    let mut hook_failure: Option<ReaderClientError> = None;
    loop {
        if aborted(&cancelled) {
            // 监督线程已撤销结果资格并终止过 Job；但子进程可能在其后（或终止后）才
            // 挂入 Job —— 再终止一次整棵 Job，保证本子进程一定被杀，然后做本地
            // 有界回收；槽位随本次回收释放。
            child.terminate();
            let cleanup = close_and_observe(&child, CLEANUP_OBSERVATION_MS);
            child.close();
            drop(slot);
            return WorkerReport {
                result: Err(ReaderClientError::TimedOut {
                    cleanup,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                }),
            };
        }
        if drain_stdout(
            child.response_handle(),
            &mut stdout,
            max_stdout,
            &mut stdout_overflow,
        )
        .is_err()
        {
            child.terminate();
            let _ = close_and_observe(&child, CLEANUP_OBSERVATION_MS);
            child.close();
            drop(slot);
            return WorkerReport {
                result: Err(ReaderClientError::HostUnavailable(HostFailure::PipeRead)),
            };
        }
        if let Ok(chunk) = process::read_available(child.stderr_handle(), 64 * 1024) {
            stderr_bytes += chunk.len() as u64;
        }
        #[cfg(feature = "native-queue-reader-tests")]
        if let Some(hooks) = hooks.as_mut() {
            if !hooks.ready_seen {
                if let Some(ready) = child.ready_handle() {
                    if process::available_bytes(ready).unwrap_or(0) > 0 {
                        let _ = process::read_available(ready, 1);
                        hooks.ready_seen = true;
                        let ready_ms = started.elapsed().as_millis() as u64;
                        hooks.ready_ms = Some(ready_ms);
                        stats.ready_ms = Some(ready_ms);
                        let _ = hooks.ready_tx.send(ready_ms);
                    }
                }
            }
            if !hooks.resumed && hooks.ready_seen {
                if hooks.resume_rx.try_recv().is_ok() {
                    let Some(resume) = child.resume_handle() else {
                        hook_failure = Some(ReaderClientError::HostUnavailable(HostFailure::Pipe));
                        break;
                    };
                    if process::write_all_handle(resume, &[1]).is_ok() {
                        hooks.resumed = true;
                    } else {
                        hook_failure = Some(ReaderClientError::HostUnavailable(HostFailure::Pipe));
                        break;
                    }
                }
            }
        }
        #[cfg(not(feature = "native-queue-reader-tests"))]
        let _ = &mut hooks;
        let remaining = deadline.saturating_duration_since(Instant::now());
        let wait_ms = remaining
            .as_millis()
            .min(u128::from(process::wait_slice_millis()))
            .max(1) as u32;
        match child.wait(wait_ms) {
            Ok(true) => break,
            Ok(false) => {}
            Err(_) => {
                child.terminate();
                let _ = close_and_observe(&child, CLEANUP_OBSERVATION_MS);
                child.close();
                drop(slot);
                return WorkerReport {
                    result: Err(ReaderClientError::HostUnavailable(HostFailure::Wait)),
                };
            }
        }
    }
    if let Some(error) = hook_failure {
        child.terminate();
        let _ = close_and_observe(&child, CLEANUP_OBSERVATION_MS);
        child.close();
        drop(slot);
        return WorkerReport { result: Err(error) };
    }
    // 子进程已退出：排空 stdout/stderr 到 EOF，再取退出码。子进程已退出后管道
    // 写端关闭，`ReadFile` 只可能返回 0 字节或 `ERROR_BROKEN_PIPE`（其余错误由
    // `read_to_eof` 映射为 IO 错误，绝不当作正常 EOF）。
    let response_drain = match process::read_to_eof(
        child.response_handle(),
        max_stdout.saturating_sub(stdout.len()),
    ) {
        Ok(drain) => drain,
        Err(_) => {
            child.close();
            drop(slot);
            return WorkerReport {
                result: Err(ReaderClientError::HostUnavailable(HostFailure::PipeRead)),
            };
        }
    };
    if response_drain.total_bytes > (max_stdout.saturating_sub(stdout.len())) as u64 {
        stdout_overflow = true;
    }
    // 父端只接受「正常退出 + 响应管道 EOF」：未确认 EOF 时不消费业务数据。
    if !response_drain.eof {
        child.close();
        drop(slot);
        return WorkerReport {
            result: Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::ExtraBytes,
            )),
        };
    }
    stdout.extend_from_slice(&response_drain.bytes);
    if let Ok(stderr_drain) = process::read_to_eof(child.stderr_handle(), 0) {
        stderr_bytes += stderr_drain.total_bytes;
    }
    let exit_code = match child.exit_code() {
        Ok(code) => code,
        Err(_) => {
            child.close();
            drop(slot);
            return WorkerReport {
                result: Err(ReaderClientError::HostUnavailable(HostFailure::ExitCode)),
            };
        }
    };
    stats.exit_ms = started.elapsed().as_millis() as u64;
    child.close();
    drop(slot);
    let _ = stderr_bytes;
    WorkerReport {
        result: if stdout_overflow {
            Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::ResponseTooLarge,
            ))
        } else {
            Ok(SupervisedOutput {
                stdout,
                exit_code: exit_code as i32,
                stats,
            })
        },
    }
}

/// 有界观察子进程退出（不领养）；只用于分类清理观察，不阻塞调用方。
fn close_and_observe(child: &ReaderProcess, observation_ms: u32) -> CleanupObservation {
    let started = Instant::now();
    match child.wait(observation_ms) {
        Ok(true) => CleanupObservation::ReapedWithin {
            elapsed_ms: started.elapsed().as_millis() as u64,
        },
        _ => CleanupObservation::ReaperPending,
    }
}

/// 到点/取消后的回收观察：监督线程已终止 Job 并把资格撤销；这里只用
/// [`CLEANUP_OBSERVATION_MS`] 有界等待工作线程交付报告。工作线程自己持有槽位到
/// 子进程关闭之后，因此**绝不**在这里提前释放槽位。
fn observe_worker_exit(
    report_rx: &std::sync::mpsc::Receiver<WorkerReport>,
    worker: std::thread::JoinHandle<()>,
    job: Arc<process::OwnedHandle>,
) -> CleanupObservation {
    let started = Instant::now();
    match report_rx.recv_timeout(Duration::from_millis(u64::from(CLEANUP_OBSERVATION_MS))) {
        Ok(_) => {
            // 工作线程已回收子进程并自行释放槽位。
            process::terminate_job(&job);
            let _ = worker.join();
            CleanupObservation::ReapedWithin {
                elapsed_ms: started.elapsed().as_millis() as u64,
            }
        }
        Err(RecvTimeoutError::Disconnected) => {
            let _ = worker.join();
            CleanupObservation::ReapedWithin {
                elapsed_ms: started.elapsed().as_millis() as u64,
            }
        }
        Err(RecvTimeoutError::Timeout) => {
            // 观察窗内未回收：保留一个监督者线程继续等实际退出（仍持有槽位与
            // Job 句柄），迟到结果永不晋升。
            process::terminate_job(&job);
            std::thread::spawn(move || {
                let _ = worker.join();
                drop(job);
            });
            CleanupObservation::ReaperPending
        }
    }
}

fn drain_stdout(
    handle: process::NativeHandle,
    stdout: &mut Vec<u8>,
    max_stdout: usize,
    overflow: &mut bool,
) -> std::io::Result<()> {
    // 紧循环排空当前已缓冲字节，避免在大响应（≤8 MiB）时每 15ms 只取 64 KiB。
    loop {
        if *overflow && stdout.len() >= max_stdout {
            // 已确认超限：不再紧循环，交给外层 deadline 检查/终止，防止持续写入
            // 拖过单调 deadline。
            return Ok(());
        }
        let chunk = process::read_available(handle, 64 * 1024)?;
        if chunk.is_empty() {
            return Ok(());
        }
        let remaining = max_stdout.saturating_sub(stdout.len());
        if chunk.len() > remaining {
            *overflow = true;
        }
        if remaining > 0 {
            stdout.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        }
    }
}

/// D2 的结果资格门：父端单调预算到点或调用方取消后，任何已观察到的响应都不得
/// 晋升。该检查在 `parse_typed_response` **之后**执行——解析只用于丢弃时的分类
/// 无关信息，成功值不会越过本门返回给调用方。
fn admit_parsed_result(
    parsed: Result<ReaderOutcome, ReaderClientError>,
    started: Instant,
    budget: Duration,
    cancel: Option<&ReaderCancelFlag>,
) -> Result<ReaderOutcome, ReaderClientError> {
    let elapsed_ms = started.elapsed().as_millis() as u64;
    // 子进程此时已退出并被回收；清理观察为已完成（这不是「未回收」的证据）。
    let cleanup = CleanupObservation::ReapedWithin { elapsed_ms: 0 };
    if cancel.is_some_and(|flag| flag.is_cancelled()) {
        return Err(ReaderClientError::Cancelled {
            cleanup,
            elapsed_ms,
        });
    }
    if started.elapsed() >= budget {
        return Err(ReaderClientError::TimedOut {
            cleanup,
            elapsed_ms,
        });
    }
    parsed
}

/// 响应帧形状校验（前缀 + 恰好一帧）。
///
/// 供 `parse_typed_response` 与测试共用；任何形状错误都折叠成同一
/// `ProtocolViolation` 类别，避免两处口径漂移。
fn split_response_frame(stdout: &[u8]) -> Result<&[u8], ReaderClientError> {
    if stdout.len() < FRAME_LENGTH_PREFIX_BYTES {
        return Err(ReaderClientError::ProtocolViolation(
            ProtocolViolation::FrameTooShort,
        ));
    }
    let (prefix, body) = stdout.split_at(FRAME_LENGTH_PREFIX_BYTES);
    let declared =
        protocol::decode_length_prefix([prefix[0], prefix[1], prefix[2], prefix[3]]) as usize;
    if declared < body.len() {
        return Err(ReaderClientError::ProtocolViolation(
            ProtocolViolation::ExtraBytes,
        ));
    }
    if declared != body.len() {
        return Err(ReaderClientError::ProtocolViolation(
            ProtocolViolation::FrameLengthMismatch,
        ));
    }
    Ok(body)
}

fn parse_typed_response(
    call: &ReaderCall,
    request_id: &str,
    supervised: &SupervisedOutput,
) -> Result<ReaderOutcome, ReaderClientError> {
    let exit_code = supervised.exit_code;
    if supervised.stdout.is_empty() {
        return match exit_code {
            protocol::exit_code::PROTOCOL_REJECT => Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::MissingFrame,
            )),
            protocol::exit_code::HOST_OR_CLOSE_FAILURE => Err(ReaderClientError::CloseFailed),
            protocol::exit_code::BUSINESS_REJECT => Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::MissingFrame,
            )),
            protocol::exit_code::SUCCESS => Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::MissingFrame,
            )),
            _ => Err(ReaderClientError::HostUnavailable(HostFailure::ExitCode)),
        };
    }
    let body = split_response_frame(&supervised.stdout)?;
    let parsed = protocol::parse_response_frame(body).map_err(|error| match error {
        protocol::ResponseParseError::FrameShape => {
            ReaderClientError::ProtocolViolation(ProtocolViolation::EnvelopeInvalid)
        }
        protocol::ResponseParseError::Json => {
            ReaderClientError::ProtocolViolation(ProtocolViolation::JsonInvalid)
        }
        protocol::ResponseParseError::Envelope => {
            ReaderClientError::ProtocolViolation(ProtocolViolation::EnvelopeInvalid)
        }
        protocol::ResponseParseError::ResultShape => {
            ReaderClientError::ProtocolViolation(ProtocolViolation::ResultShape)
        }
    })?;
    match parsed {
        protocol::ParsedResponse::Success { id, op, result } => {
            if id != request_id || op != call.operation.op() {
                return Err(ReaderClientError::ProtocolViolation(
                    ProtocolViolation::CorrelationMismatch,
                ));
            }
            if exit_code != protocol::exit_code::SUCCESS {
                return Err(ReaderClientError::ProtocolViolation(
                    ProtocolViolation::ExitCodeMismatch,
                ));
            }
            let success =
                protocol::parse_operation_result(op, &result, &call.thread_id).map_err(|_| {
                    ReaderClientError::ProtocolViolation(ProtocolViolation::ResultShape)
                })?;
            // 请求/响应边界交叉校验：在父端骨架里按操作类型核对响应与本请求
            // 的绑定关系（页限、FileId、冻结水位、追加锚点）。任何不一致都按
            // 传输失败拒绝，不当作成功值返回。
            cross_validate_response(call, &success)?;
            Ok(ReaderOutcome {
                id,
                result: success,
            })
        }
        protocol::ParsedResponse::Error { id, op, error } => {
            match (id.as_deref(), op) {
                (Some(id), Some(op)) => {
                    if id != request_id || op != call.operation.op() {
                        return Err(ReaderClientError::ProtocolViolation(
                            ProtocolViolation::CorrelationMismatch,
                        ));
                    }
                }
                (None, None) => {
                    // 入口无法取得 id/op 时只允许协议拒绝(11)/宿主关闭失败(12)类
                    // 错误帧；业务拒绝必须带可关联 id/op。
                    let expected = exit_code_for_error(&error);
                    if expected != protocol::exit_code::PROTOCOL_REJECT
                        && expected != protocol::exit_code::HOST_OR_CLOSE_FAILURE
                    {
                        return Err(ReaderClientError::ProtocolViolation(
                            ProtocolViolation::CorrelationMismatch,
                        ));
                    }
                }
                _ => {
                    return Err(ReaderClientError::ProtocolViolation(
                        ProtocolViolation::CorrelationMismatch,
                    ));
                }
            }
            let expected_exit = exit_code_for_error(&error);
            if exit_code != expected_exit {
                return Err(ReaderClientError::ProtocolViolation(
                    ProtocolViolation::ExitCodeMismatch,
                ));
            }
            Err(ReaderClientError::ReaderRejected(error))
        }
    }
}

/// 父端请求/响应边界交叉校验（按操作类型）。
///
/// `parse_operation_result` 只做形状与自洽校验（不依赖请求）；本函数补上
/// 「响应值必须与本请求的绑定参数一致」这一层：
///
/// - `ResolveApprovedA`：roots 必须与请求逐字相同；`session_meta.id` 必须是本线程；
/// - `ReadMessagesA`：返回条数必须 ≤ 请求页限，且 `truncated=false`；
/// - `CaptureWatermarkA`：`file_id` 必须是请求 `expected.rollout` 的 FileId，
///   `session_meta_id` 必须是本线程；
/// - `VerifyWatermarkA`：`verified` 已由解析层钉死为 true，这里不再比对；
/// - `ReadAppendEvidenceA`：`sample_len` 必须 ≥ 请求冻结水位的 `file_len`，
///   且每个事件 / 成功锚点都落在 `last_complete_end` 内（解析层已核形状，
///   这里再核与本请求冻结边界的一致性）。
///
/// 任何不一致都折叠为 `ProtocolViolation::ResultShape`（传输失败类别）。
fn cross_validate_response(
    call: &ReaderCall,
    success: &ReaderSuccess,
) -> Result<(), ReaderClientError> {
    use protocol::{AppendEvent, ReaderSuccess as Success};
    let mismatch = || ReaderClientError::ProtocolViolation(ProtocolViolation::ResultShape);
    match (call.operation.op(), success) {
        (ReaderOp::ResolveApprovedA, Success::ResolveApprovedA(expected)) => {
            let ReaderOperation::ResolveApprovedA(roots) = &call.operation else {
                return Err(mismatch());
            };
            if expected.roots != roots.roots || expected.session_meta.id != call.thread_id {
                return Err(mismatch());
            }
        }
        (ReaderOp::VerifyBoundA, Success::VerifyBoundA) => {}
        (ReaderOp::ReadMessagesA, Success::ReadMessagesA(page)) => {
            let ReaderOperation::ReadMessagesA { limit, .. } = &call.operation else {
                return Err(mismatch());
            };
            if page.truncated || page.messages.len() > usize::from(*limit) {
                return Err(mismatch());
            }
        }
        (ReaderOp::ReadBusyA, Success::ReadBusyA(_)) => {}
        (ReaderOp::CaptureWatermarkA, Success::CaptureWatermarkA(watermark)) => {
            let ReaderOperation::CaptureWatermarkA(expected) = &call.operation else {
                return Err(mismatch());
            };
            if watermark.file_id != expected.rollout.file_id
                || watermark.session_meta_id != call.thread_id
            {
                return Err(mismatch());
            }
        }
        (ReaderOp::VerifyWatermarkA, Success::VerifyWatermarkA) => {}
        (ReaderOp::CaptureStopProofA, Success::CaptureStopProofA(pre)) => {
            let ReaderOperation::CaptureStopProofA {
                expected,
                target_turn_id,
            } = &call.operation
            else {
                return Err(mismatch());
            };
            if !pre.eligible(expected, target_turn_id) {
                return Err(mismatch());
            }
        }
        (ReaderOp::ReadStopProofA, Success::ReadStopProofA(proof)) => {
            let ReaderOperation::ReadStopProofA { expected, pre } = &call.operation else {
                return Err(mismatch());
            };
            if !proof.matches_pre(expected, pre) {
                return Err(mismatch());
            }
        }
        (ReaderOp::ReadAppendEvidenceA, Success::ReadAppendEvidenceA(evidence)) => {
            let ReaderOperation::ReadAppendEvidenceA { watermark, .. } = &call.operation else {
                return Err(mismatch());
            };
            // 冻结水位必须落在本次样本的可证边界内，且样本长度不短于冻结前缀。
            if evidence.sample_len < watermark.file_len
                || evidence.last_complete_end < watermark.file_len
            {
                return Err(mismatch());
            }
            // 每个事件都必须落在本次样本的完整边界内且严格递增（解析层已核递增，
            // 这里核与请求冻结水位的相对位置：事件只能出现在冻结边界之后）。
            let mut previous_end = watermark.file_len;
            for event in &evidence.events {
                if event.record_end() <= previous_end
                    || event.record_end() > evidence.last_complete_end
                {
                    return Err(mismatch());
                }
                previous_end = event.record_end();
            }
            // 携带摘要的锚点必须落在边界内，且不得越过本次样本的完整边界。
            for anchor in [
                &evidence.stored_user_anchor,
                &evidence.unique_user_candidate,
            ]
            .into_iter()
            .filter_map(|anchor| anchor.0.as_ref())
            {
                if anchor.digest.0.is_some() && anchor.record_end > evidence.last_complete_end {
                    return Err(mismatch());
                }
            }
            // 唯一候选若存在，必须是本次事件里唯一的 UserMessage（解析层已核，
            // 这里再核其位置在冻结边界之后）。
            if let Some(candidate) = &evidence.unique_user_candidate.0 {
                if candidate.record_end <= watermark.file_len
                    || !evidence.events.iter().any(|event| {
                        matches!(event, AppendEvent::UserMessage { record_end, .. }
                            if *record_end == candidate.record_end)
                    })
                {
                    return Err(mismatch());
                }
            }
        }
        _ => return Err(mismatch()),
    }
    Ok(())
}

fn random_hex_32() -> String {
    format!("{:032x}", rand::random::<u128>())
}

// ============================================================
// 全局在飞槽（最多 2；拒绝不排队，回收未完仍占槽）
// ============================================================

static IN_FLIGHT_READERS: AtomicUsize = AtomicUsize::new(0);

struct ReaderSlot;

impl ReaderSlot {
    fn acquire() -> Option<Self> {
        let mut current = IN_FLIGHT_READERS.load(Ordering::SeqCst);
        loop {
            if current >= MAX_IN_FLIGHT_READERS {
                return None;
            }
            match IN_FLIGHT_READERS.compare_exchange(
                current,
                current + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return Some(Self),
                Err(actual) => current = actual,
            }
        }
    }
}

impl Drop for ReaderSlot {
    fn drop(&mut self) {
        IN_FLIGHT_READERS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 每次调用的计时分解（测试/实测用；字段含义见 §6）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReaderRunStats {
    /// 进入 run_once → 子进程创建+挂 Job+放行完成。
    pub spawn_ms: u64,
    /// 进入 run_once → 测试停点 ready 信号（无停点则 None）。
    pub ready_ms: Option<u64>,
    /// 进入 run_once → 观察到子进程退出。
    pub exit_ms: u64,
    /// 进入 run_once → 返回（含解析）。
    pub total_ms: u64,
}

// ============================================================
// 测试构建专用装配（feature = native-queue-reader-tests）
// ============================================================

#[cfg(feature = "native-queue-reader-tests")]
#[derive(Clone, Copy, Default)]
struct TestRunOptions<'a> {
    wire: Option<&'a protocol::TestOptions>,
    forbid_handle: Option<u64>,
}

#[cfg(feature = "native-queue-reader-tests")]
impl TestRunOptions<'_> {
    fn forbid_handle(&self) -> Option<u64> {
        self.forbid_handle
    }
}

#[cfg(not(feature = "native-queue-reader-tests"))]
#[derive(Clone, Copy, Default)]
struct TestRunOptions<'a> {
    _marker: std::marker::PhantomData<&'a ()>,
}

#[cfg(not(feature = "native-queue-reader-tests"))]
impl TestRunOptions<'_> {
    fn forbid_handle(&self) -> Option<u64> {
        None
    }
}

#[cfg(feature = "native-queue-reader-tests")]
struct TestHooks {
    ready_tx: std::sync::mpsc::Sender<u64>,
    resume_rx: std::sync::mpsc::Receiver<()>,
    ready_seen: bool,
    resumed: bool,
    ready_ms: Option<u64>,
}

#[cfg(not(feature = "native-queue-reader-tests"))]
struct TestHooks;

/// 测试构建专用原始调用结果。
#[cfg(feature = "native-queue-reader-tests")]
#[derive(Debug)]
pub struct RawReaderRun {
    pub exit_code: i32,
    pub stdout_bytes: Vec<u8>,
    pub stats: ReaderRunStats,
}

/// 测试构建专用启动选项。
#[cfg(feature = "native-queue-reader-tests")]
#[derive(Debug, Clone)]
pub struct TestSpawnOptions {
    pub test: protocol::TestOptions,
    /// 父端保持一个「可继承」文件句柄但不放进句柄清单；若读者侧能看到它，
    /// reader_host 以 12 拒绝（证明显式句柄清单生效）。
    pub forbid_inherited_handle: Option<u64>,
}

/// 测试构建专用：受控停点会话（ready 到达后由测试决定何时 resume）。
#[cfg(feature = "native-queue-reader-tests")]
pub struct TestReaderRun {
    ready_rx: std::sync::mpsc::Receiver<u64>,
    resume_tx: std::sync::mpsc::Sender<()>,
    join: std::thread::JoinHandle<(Result<ReaderOutcome, ReaderClientError>, ReaderRunStats)>,
}

#[cfg(feature = "native-queue-reader-tests")]
impl TestReaderRun {
    /// 等到子进程到达测试停点；返回到达耗时（毫秒）。
    pub fn wait_ready(&self, timeout: Duration) -> Option<u64> {
        self.ready_rx.recv_timeout(timeout).ok()
    }

    /// 放行停点（写 resume 字节）。
    pub fn resume(&self) {
        let _ = self.resume_tx.send(());
    }

    pub fn join(self) -> (Result<ReaderOutcome, ReaderClientError>, ReaderRunStats) {
        self.join.join().unwrap_or_else(|_| {
            (
                Err(ReaderClientError::HostUnavailable(HostFailure::Wait)),
                ReaderRunStats::default(),
            )
        })
    }
}

/// 测试构建专用：在后台线程跑一次真实 reader，并暴露 ready/resume 停点。
#[cfg(feature = "native-queue-reader-tests")]
pub fn run_test_session(
    client: Arc<ProcessReaderClient>,
    call: ReaderCall,
    budget: Option<Duration>,
    options: TestSpawnOptions,
) -> TestReaderRun {
    // 显式范围在调用线程安装，注入缝是线程局部的：移入 blocking/worker 线程前
    // 先捕获并随 call 带走，不能期待子线程看见（与设计 §1 的端口捕获同纪律）。
    let call = match test_reader_startup_scope() {
        Some(scope) => call.with_startup(scope),
        None => call,
    };
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let join = std::thread::spawn(move || {
        let hooks = TestHooks {
            ready_tx,
            resume_rx,
            ready_seen: false,
            resumed: false,
            ready_ms: None,
        };
        let test_options = TestRunOptions {
            wire: Some(&options.test),
            forbid_handle: options.forbid_inherited_handle,
        };
        client.run_once_inner(&call, budget, None, test_options, Some(hooks))
    });
    TestReaderRun {
        ready_rx,
        resume_tx,
        join,
    }
}

#[cfg(test)]
mod tests {
    use super::protocol::{is_lower_hex, HEX_ID_LEN};
    use super::*;

    #[test]
    fn budgets_match_r6_initial_values() {
        let roots = RootsArgs {
            roots: protocol::Roots {
                data_root: r"C:\tuvis".into(),
                codex_home: r"C:\codex".into(),
            },
        };
        assert_eq!(
            ReaderOperation::ResolveApprovedA(roots).budget(),
            Duration::from_millis(2500)
        );
        assert_eq!(BUDGET_VERIFY_BOUND_MS, 1500);
        assert_eq!(BUDGET_READ_BUSY_MS, 1500);
        assert_eq!(BUDGET_READ_MESSAGES_MS, 2500);
        assert_eq!(BUDGET_CAPTURE_WATERMARK_MS, 3500);
        assert_eq!(BUDGET_READ_APPEND_EVIDENCE_MS, 3500);
        assert_eq!(BUDGET_VERIFY_WATERMARK_GATE1_MS, 1500);
        assert_eq!(BUDGET_VERIFY_WATERMARK_GATE2_MS, 2000);
    }

    #[test]
    fn reader_id_is_32_lower_hex() {
        let id = random_hex_32();
        assert!(is_lower_hex(&id, HEX_ID_LEN));
    }

    /// D2：脚本 reader 延迟返回 → 响应已解析成功也不得晋升；预算内正常返回；
    /// 取消后同样丢弃；预算内的业务拒绝保持原类型（不被超时门改写）。
    #[test]
    fn delayed_script_result_never_promotes_past_budget_or_cancel() {
        let outcome = ReaderOutcome {
            id: "0".repeat(HEX_ID_LEN),
            result: ReaderSuccess::VerifyBoundA,
        };
        // 1) 延迟超预算：解析得到的 Ok 必须变成 TimedOut，值不返回。
        let late = admit_parsed_result(
            Ok(outcome.clone()),
            Instant::now() - Duration::from_millis(50),
            Duration::from_millis(10),
            None,
        );
        assert!(matches!(late, Err(ReaderClientError::TimedOut { .. })));
        // 2) 预算内：正常晋升。
        let fresh = admit_parsed_result(
            Ok(outcome.clone()),
            Instant::now(),
            Duration::from_millis(10_000),
            None,
        );
        assert_eq!(fresh, Ok(outcome.clone()));
        // 3) 取消优先于成功值。
        let cancel = ReaderCancelFlag::new();
        cancel.cancel();
        let cancelled = admit_parsed_result(
            Ok(outcome),
            Instant::now(),
            Duration::from_millis(10_000),
            Some(&cancel),
        );
        assert!(matches!(
            cancelled,
            Err(ReaderClientError::Cancelled { .. })
        ));
        // 4) 预算内的 reader 业务拒绝原样保留。
        let rejected = admit_parsed_result(
            Err(ReaderClientError::ReaderRejected(ReaderError::new(
                ReaderErrorCode::SourceUnproven,
                ReaderStage::State,
            ))),
            Instant::now(),
            Duration::from_millis(10_000),
            None,
        );
        assert!(matches!(
            rejected,
            Err(ReaderClientError::ReaderRejected(ReaderError {
                code: ReaderErrorCode::SourceUnproven,
                stage: ReaderStage::State,
            }))
        ));
    }

    /// `wait_for_report` 是父端唯一等待点：到点必须返回 `TimedOut`，且**不把**
    /// 工作线程随后交付的迟到报告当作结果；预算内则原样交付；取消优先。
    ///
    /// 用注入时钟与真实通道做确定性验证（不真起卡死进程）。
    #[test]
    fn wait_for_report_honors_deadline_and_never_promotes_late_report() {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(50);
        // 1) 工作线程迟到：注入时钟已经越过 deadline → TimedOut，不消费报告。
        {
            let (tx, rx) = std::sync::mpsc::channel::<WorkerReport>();
            tx.send(WorkerReport {
                result: Ok(SupervisedOutput {
                    stdout: vec![0xAA],
                    exit_code: 0,
                    stats: ReaderRunStats::default(),
                }),
            })
            .unwrap();
            let (verdict, report) =
                wait_for_report(&rx, None, deadline, Duration::from_millis(5), || {
                    deadline + Duration::from_millis(1)
                });
            assert_eq!(verdict, WaitVerdict::TimedOut);
            assert!(report.is_none(), "迟到报告绝不能被晋升");
        }
        // 2) 预算内：同一份报告正常交付。
        {
            let (tx, rx) = std::sync::mpsc::channel::<WorkerReport>();
            tx.send(WorkerReport {
                result: Err(ReaderClientError::HostUnavailable(HostFailure::Wait)),
            })
            .unwrap();
            let (verdict, report) =
                wait_for_report(&rx, None, deadline, Duration::from_millis(5), || started);
            assert_eq!(verdict, WaitVerdict::Ready);
            assert!(matches!(
                report.map(|report| report.result),
                Some(Err(ReaderClientError::HostUnavailable(HostFailure::Wait)))
            ));
        }
        // 3) 取消优先于仍在等待的报告。
        {
            let (_tx, rx) = std::sync::mpsc::channel::<WorkerReport>();
            let cancel = ReaderCancelFlag::new();
            cancel.cancel();
            let (verdict, report) = wait_for_report(
                &rx,
                Some(&cancel),
                deadline,
                Duration::from_millis(5),
                || started,
            );
            assert_eq!(verdict, WaitVerdict::Cancelled);
            assert!(report.is_none());
        }
        // 4) 工作线程消失（未回传）→ Disconnected，不阻塞。
        {
            let (tx, rx) = std::sync::mpsc::channel::<WorkerReport>();
            drop(tx);
            let (verdict, report) =
                wait_for_report(&rx, None, deadline, Duration::from_millis(5), || started);
            assert_eq!(verdict, WaitVerdict::Disconnected);
            assert!(report.is_none());
        }
    }

    /// 交叉校验（请求/响应边界）：页限、FileId、冻结水位与追加锚点不一致
    /// 必须按传输失败拒绝。
    #[test]
    fn cross_validation_rejects_out_of_bound_responses() {
        let thread = "01234567-89ab-cdef-0123-456789abcdef";
        let roots = protocol::Roots {
            data_root: r"C:\tuvis\data".into(),
            codex_home: r"C:\tuvis\codex".into(),
        };
        let file_id = protocol::FileId {
            volume: 7,
            index: 99,
        };
        let expected = protocol::Expected {
            roots: roots.clone(),
            root_id: file_id,
            state: protocol::LocatedObject {
                path: r"C:\tuvis\codex\state_5.sqlite".into(),
                file_id,
            },
            history: protocol::MaybeAbsentObject {
                path: r"C:\tuvis\codex\thread_history_1.sqlite".into(),
                file_id: protocol::Nullable(Some(file_id)),
            },
            rollout: protocol::LocatedObject {
                path: r"C:\tuvis\codex\sessions\rollout.jsonl".into(),
                file_id,
            },
            source: "app".into(),
            originator: protocol::ORIGINATOR_CODEX_DESKTOP.into(),
            session_meta: protocol::SessionMetaExpectation {
                id: thread.into(),
                source: protocol::Nullable(Some("app".into())),
            },
        };
        let watermark = protocol::Watermark {
            file_id,
            file_created: 1,
            session_meta_id: thread.into(),
            file_len: 100,
            record_count: 2,
            prefix_sha256: "a".repeat(protocol::SHA256_HEX_LEN),
        };
        // #239: an old reader response, a correlated but different operation, or wrong
        // correlation ID never qualifies as new pre-proof (or later terminal proof).
        let call = ReaderCall::new(
            thread,
            ReaderOperation::CaptureStopProofA {
                expected: expected.clone(),
                target_turn_id: "turn".into(),
            },
        );
        let cid = "0123456789abcdef0123456789abcdef";
        let other = "ffffffffffffffffffffffffffffffff";
        let old_busy = protocol::BusyResult {
            state: protocol::BusyState::Idle,
            basis: protocol::BusyBasis::History,
        };
        for (id, op) in [
            (other, ReaderOp::CaptureStopProofA),
            (cid, ReaderOp::ReadBusyA),
        ] {
            let payload = protocol::encode_success_payload(id, op, &old_busy, None).unwrap();
            let supervised = SupervisedOutput {
                stdout: protocol::encode_frame(&payload),
                exit_code: 0,
                stats: ReaderRunStats::default(),
            };
            assert!(matches!(
                parse_typed_response(&call, cid, &supervised),
                Err(ReaderClientError::ProtocolViolation(
                    ProtocolViolation::CorrelationMismatch
                ))
            ));
        }
        let payload =
            protocol::encode_success_payload(cid, ReaderOp::CaptureStopProofA, &old_busy, None)
                .unwrap();
        let supervised = SupervisedOutput {
            stdout: protocol::encode_frame(&payload),
            exit_code: 0,
            stats: ReaderRunStats::default(),
        };
        assert!(matches!(
            parse_typed_response(&call, cid, &supervised),
            Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::ResultShape
            ))
        ));
        assert_eq!(call.operation.budget(), Duration::from_millis(3500));

        // ReadMessagesA：响应条数超过请求页限 → 拒绝。
        let call = ReaderCall::new(
            thread,
            ReaderOperation::ReadMessagesA {
                expected: expected.clone(),
                limit: 1,
            },
        );
        let page = protocol::MessagesPage {
            messages: vec![
                protocol::SessionMessage {
                    seq: 1,
                    role: "user".into(),
                    kind: "user".into(),
                    content: "a".into(),
                    ts: None,
                    tool_name: None,
                    tool_args: None,
                    collapsed: false,
                    media: Vec::new(),
                    blocks: Vec::new(),
                },
                protocol::SessionMessage {
                    seq: 2,
                    role: "assistant".into(),
                    kind: "assistant".into(),
                    content: "b".into(),
                    ts: None,
                    tool_name: None,
                    tool_args: None,
                    collapsed: false,
                    media: Vec::new(),
                    blocks: Vec::new(),
                },
            ],
            truncated: false,
            pending_cards: Vec::new(),
        };
        assert!(matches!(
            cross_validate_response(&call, &ReaderSuccess::ReadMessagesA(page.clone())),
            Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::ResultShape
            ))
        ));
        // 同一页面对 limit=2 合法。
        let call = ReaderCall::new(
            thread,
            ReaderOperation::ReadMessagesA {
                expected: expected.clone(),
                limit: 2,
            },
        );
        assert!(cross_validate_response(&call, &ReaderSuccess::ReadMessagesA(page)).is_ok());
        // CaptureWatermarkA：FileId 与请求 expected.rollout 不一致 → 拒绝。
        let call = ReaderCall::new(thread, ReaderOperation::CaptureWatermarkA(expected.clone()));
        let mut foreign = watermark.clone();
        foreign.file_id = protocol::FileId {
            volume: 7,
            index: 100,
        };
        assert!(matches!(
            cross_validate_response(&call, &ReaderSuccess::CaptureWatermarkA(foreign)),
            Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::ResultShape
            ))
        ));
        assert!(cross_validate_response(
            &call,
            &ReaderSuccess::CaptureWatermarkA(watermark.clone())
        )
        .is_ok());
        // ReadAppendEvidenceA：样本短于冻结水位 → 拒绝；事件落在冻结边界前 → 拒绝。
        let call = ReaderCall::new(
            thread,
            ReaderOperation::ReadAppendEvidenceA {
                expected: expected.clone(),
                watermark: watermark.clone(),
                stored_user_end: None,
            },
        );
        let base = |sample_len: u64, last_complete_end: u64, events: Vec<protocol::AppendEvent>| {
            protocol::AppendEvidence {
                events,
                tail_incomplete: false,
                sample_len,
                last_complete_end,
                stored_user_anchor: protocol::Nullable(None),
                unique_user_candidate: protocol::Nullable(None),
            }
        };
        // 样本比冻结水位短。
        assert!(matches!(
            cross_validate_response(
                &call,
                &ReaderSuccess::ReadAppendEvidenceA(base(90, 90, Vec::new()))
            ),
            Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::ResultShape
            ))
        ));
        // 事件出现在冻结边界之前（record_end == file_len 不算「之后」）。
        assert!(matches!(
            cross_validate_response(
                &call,
                &ReaderSuccess::ReadAppendEvidenceA(base(
                    120,
                    120,
                    vec![protocol::AppendEvent::FormalAssistantReply { record_end: 100 }]
                ))
            ),
            Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::ResultShape
            ))
        ));
        // 合法：事件严格在冻结边界之后且不超过 last_complete_end。
        assert!(cross_validate_response(
            &call,
            &ReaderSuccess::ReadAppendEvidenceA(base(
                120,
                120,
                vec![protocol::AppendEvent::FormalAssistantReply { record_end: 110 }]
            ))
        )
        .is_ok());
        // ResolveApprovedA：roots 与请求不一致 → 拒绝。
        let call = ReaderCall::new(
            thread,
            ReaderOperation::ResolveApprovedA(protocol::RootsArgs { roots }),
        );
        let mut drifted = expected.clone();
        drifted.roots.codex_home = r"C:\tuvis\other-codex".into();
        assert!(matches!(
            cross_validate_response(&call, &ReaderSuccess::ResolveApprovedA(drifted)),
            Err(ReaderClientError::ProtocolViolation(
                ProtocolViolation::ResultShape
            ))
        ));
    }

    /// 线程本地脚本客户端注入：统一入口按序路由到脚本，且未注入时显式拒绝
    /// （绝不 `current_exe()` 启动 libtest harness，也绝无真实进程兜底）。
    #[test]
    fn run_once_routes_to_thread_local_script_client_and_rejects_when_uninjected() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ScriptClient {
            order: Arc<AtomicUsize>,
            seen: Arc<std::sync::Mutex<Vec<String>>>,
        }

        impl ReaderClient for ScriptClient {
            fn run_once(&self, call: &ReaderCall) -> Result<ReaderOutcome, ReaderClientError> {
                let sequence = self.order.fetch_add(1, Ordering::SeqCst);
                self.seen
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(format!("{sequence}:{}", call.operation.op().as_str()));
                Ok(ReaderOutcome {
                    id: format!("{sequence:032x}"),
                    result: ReaderSuccess::VerifyBoundA,
                })
            }
        }

        // 本线程先清空，证明「未注入 → 拒绝」而不是复用上次残留。
        install_test_reader_client(None);
        let roots = RootsArgs {
            roots: protocol::Roots {
                data_root: r"C:	uvis-test\data".into(),
                codex_home: r"C:	uvis-test\codex".into(),
            },
        };
        let call = ReaderCall::new(
            "01234567-89ab-cdef-0123-456789abcdef",
            ReaderOperation::ResolveApprovedA(roots),
        );
        match run_once(&call) {
            Err(ReaderClientError::HostUnavailable(HostFailure::Executable)) => {}
            other => panic!("uninjected run_once must reject explicitly, got {other:?}"),
        }

        let order = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        install_test_reader_client(Some(Arc::new(ScriptClient {
            order: Arc::clone(&order),
            seen: Arc::clone(&seen),
        })));
        for _ in 0..3 {
            let outcome = run_once(&call).expect("script client must be used");
            assert_eq!(outcome.result, ReaderSuccess::VerifyBoundA);
        }
        let recorded = seen
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        assert_eq!(
            recorded,
            vec![
                "0:ResolveApprovedA".to_string(),
                "1:ResolveApprovedA".to_string(),
                "2:ResolveApprovedA".to_string(),
            ]
        );
        assert_eq!(order.load(Ordering::SeqCst), 3);

        // RAII 等价于用例末尾清空，避免线程复用串扰。
        install_test_reader_client(None);
        assert!(matches!(
            run_once(&call),
            Err(ReaderClientError::HostUnavailable(HostFailure::Executable))
        ));
    }
}
