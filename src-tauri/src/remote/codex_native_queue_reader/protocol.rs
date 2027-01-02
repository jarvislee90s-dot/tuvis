//! Windows 官方 Codex App 原生队列 · 隔离读者私有 JSON 协议 v1。
//!
//! 一条请求一条响应：stdin/stdout 各一帧，4 字节小端长度 + UTF-8 JSON（无 BOM、
//! 无追加帧）。本文件只承载**窄 DTO、帧编解码、严格解析与校验**，不做任何文件
//! 系统访问、SQLite、日志或 Tauri 调用。业务绑定与读取在 R6-2/R6-3 接在
//! [`crate::remote::codex_native_queue_reader::reader_host`] 的分派口后面。
//!
//! 关键纪律（任务书 §3–§4）：
//! - 请求/响应信封与嵌套对象一律 `deny_unknown_fields`，重复字段由 serde 拒绝；
//!   JSON 对象外不允许任何额外字节（含首尾空白）。
//! - `id` 是 32 位小写十六进制关联号；`thread_id` 是 36 字节小写 UUID，逐字符
//!   匹配，不 trim、不折大小写。
//! - 路径只接受本地 NTFS 盘符绝对路径或同义 verbatim 盘符路径的**词法**形态；
//!   重解析点、FileId、跨根与最终句柄路径证明在 R6-2 用真实句柄补足。
//! - 退出码只与帧类别对应：成功 0、业务拒绝 10、协议拒绝 11、宿主/关闭失败 12。

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;

/// 协议版本（信封 `v`）。
pub const PROTOCOL_VERSION: u32 = 1;

/// 生产候选宿主唯一保留参数：`tuvis.exe --tuvis-nq-reader-v1`。
pub const RESERVED_ARG: &str = "--tuvis-nq-reader-v1";

/// 父端注入的私有启动范围标记（32 位小写十六进制，每次启动新建）。
/// 不是认证凭据；只用于把「参数直启」与「父端私有管道启动」区分开。
pub const SCOPE_ENV: &str = "TUVIS_NQ_READER_V1_SCOPE";

/// 测试构建专用：ready/resume 停点管道句柄（十进制 `isize`，由父端显式继承）。
pub const READY_HANDLE_ENV: &str = "TUVIS_NQ_READER_V1_READY_HANDLE";
pub const RESUME_HANDLE_ENV: &str = "TUVIS_NQ_READER_V1_RESUME_HANDLE";
/// 测试构建专用：若该句柄被继承进读者进程，宿主以 12 拒绝（证明句柄清单生效）。
pub const TEST_FORBID_HANDLE_ENV: &str = "TUVIS_NQ_READER_V1_TEST_FORBID_HANDLE";

/// 请求帧上限（含 4 字节长度前缀之外的有效 JSON）。
pub const MAX_REQUEST_FRAME_BYTES: usize = 32 * 1024;
/// stderr 并发排空保留上限（父端只记字节数，不保留原文）。
pub const MAX_STDERR_DRAIN_BYTES: usize = 8 * 1024;
/// 单条路径无损 UTF-8 上限。
pub const MAX_PATH_UTF8_BYTES: usize = 4096;
/// 来源字符串上限。
pub const MAX_SOURCE_UTF8_BYTES: usize = 128;
/// 回合 ID 上限。
pub const MAX_TURN_ID_UTF8_BYTES: usize = 256;
/// rollout 样本上限（1 GiB）。
pub const MAX_ROLLOUT_SAMPLE_BYTES: u64 = 1024 * 1024 * 1024;
/// `ReadMessagesA.limit` 上限（1–1000）。
pub const READ_MESSAGES_LIMIT_MAX: u16 = 1000;
/// 帧长度前缀宽度。
pub const FRAME_LENGTH_PREFIX_BYTES: usize = 4;
/// 关联号 / 范围标记的十六进制宽度。
pub const HEX_ID_LEN: usize = 32;
/// 线程 ID UUID 文本宽度。
pub const THREAD_UUID_LEN: usize = 36;
/// SHA-256 小写十六进制宽度。
pub const SHA256_HEX_LEN: usize = 64;
/// 追加事件上限。
pub const MAX_APPEND_EVENTS: usize = 4096;

/// 各操作成功响应帧上限（任务书 §3–§4）。
pub const MAX_RESPONSE_BYTES_RESOLVE: usize = 32 * 1024;
pub const MAX_RESPONSE_BYTES_VERIFY_BOUND: usize = 4 * 1024;
pub const MAX_RESPONSE_BYTES_READ_MESSAGES: usize = 8 * 1024 * 1024;
pub const MAX_RESPONSE_BYTES_READ_BUSY: usize = 4 * 1024;
pub const MAX_RESPONSE_BYTES_CAPTURE_WATERMARK: usize = 4 * 1024;
pub const MAX_RESPONSE_BYTES_VERIFY_WATERMARK: usize = 4 * 1024;
pub const MAX_RESPONSE_BYTES_READ_APPEND_EVIDENCE: usize = 2 * 1024 * 1024;

/// 进程退出码（任务书 §3「退出与可信条件」）。
pub mod exit_code {
    pub const SUCCESS: i32 = 0;
    pub const BUSINESS_REJECT: i32 = 10;
    pub const PROTOCOL_REJECT: i32 = 11;
    pub const HOST_OR_CLOSE_FAILURE: i32 = 12;
}

/// 错误归口阶段（固定枚举，不返回自由文本）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReaderStage {
    Request,
    Roots,
    State,
    Rollout,
    History,
    Business,
    Close,
}

/// 协议/业务错误码（任务书 §3 表格的精确枚举）。
///
/// R6-0 骨架的 `NotImplemented` 已随 Task 1 七操作业务接通移除；任何业务拒绝
/// 必须落到本枚举的明确类别，不得用统一占位码回退。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReaderErrorCode {
    InvalidRequest,
    UnsupportedVersion,
    InvalidThread,
    LimitExceeded,
    InvalidRoots,
    ReparseOrCrossRoot,
    BindingMismatch,
    SourceUnproven,
    SidecarUnproven,
    NotFound,
    ReadUnavailable,
    SqlBusy,
    StatusUnrecognized,
    SnapshotIncomplete,
    WatermarkGenerationChanged,
    WatermarkPrefixMismatch,
    AppendPrefixMismatch,
    HostUnavailable,
    TimedOut,
    Cancelled,
    ProtocolViolation,
    CloseFailed,
}

impl ReaderErrorCode {
    /// 该错误码是否属于「无法在入口取得 id/op 时也可无帧退出」的协议拒绝类。
    pub fn is_protocol_class(self) -> bool {
        matches!(
            self,
            Self::InvalidRequest
                | Self::UnsupportedVersion
                | Self::InvalidThread
                | Self::ProtocolViolation
        )
    }
}

/// 线错误体 `{code,stage}`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderError {
    pub code: ReaderErrorCode,
    pub stage: ReaderStage,
}

impl ReaderError {
    pub const fn new(code: ReaderErrorCode, stage: ReaderStage) -> Self {
        Self { code, stage }
    }
}

/// 错误 → 进程退出码。只按固定类别映射，调用方不得自由选择。
pub fn exit_code_for_error(error: &ReaderError) -> i32 {
    match error.code {
        ReaderErrorCode::InvalidRequest
        | ReaderErrorCode::UnsupportedVersion
        | ReaderErrorCode::InvalidThread
        | ReaderErrorCode::ProtocolViolation => exit_code::PROTOCOL_REJECT,
        ReaderErrorCode::LimitExceeded if error.stage == ReaderStage::Request => {
            exit_code::PROTOCOL_REJECT
        }
        ReaderErrorCode::CloseFailed => exit_code::HOST_OR_CLOSE_FAILURE,
        ReaderErrorCode::HostUnavailable
        | ReaderErrorCode::TimedOut
        | ReaderErrorCode::Cancelled => exit_code::HOST_OR_CLOSE_FAILURE,
        _ => match error.stage {
            ReaderStage::Request => exit_code::PROTOCOL_REJECT,
            ReaderStage::Close => exit_code::HOST_OR_CLOSE_FAILURE,
            _ => exit_code::BUSINESS_REJECT,
        },
    }
}

/// 七个固定操作（精确枚举，未知值由 serde 拒绝）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReaderOp {
    ResolveApprovedA,
    VerifyBoundA,
    ReadMessagesA,
    ReadBusyA,
    CaptureWatermarkA,
    VerifyWatermarkA,
    ReadAppendEvidenceA,
    CaptureStopProofA,
    ReadStopProofA,
}

impl ReaderOp {
    pub const ALL: [Self; 9] = [
        Self::ResolveApprovedA,
        Self::VerifyBoundA,
        Self::ReadMessagesA,
        Self::ReadBusyA,
        Self::CaptureWatermarkA,
        Self::VerifyWatermarkA,
        Self::ReadAppendEvidenceA,
        Self::CaptureStopProofA,
        Self::ReadStopProofA,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ResolveApprovedA => "ResolveApprovedA",
            Self::VerifyBoundA => "VerifyBoundA",
            Self::ReadMessagesA => "ReadMessagesA",
            Self::ReadBusyA => "ReadBusyA",
            Self::CaptureWatermarkA => "CaptureWatermarkA",
            Self::VerifyWatermarkA => "VerifyWatermarkA",
            Self::ReadAppendEvidenceA => "ReadAppendEvidenceA",
            Self::CaptureStopProofA => "CaptureStopProofA",
            Self::ReadStopProofA => "ReadStopProofA",
        }
    }

    /// 成功响应帧上限（错误帧远小于此，仍受同一上限约束）。
    pub const fn max_response_bytes(self) -> usize {
        match self {
            Self::ResolveApprovedA => MAX_RESPONSE_BYTES_RESOLVE,
            Self::VerifyBoundA => MAX_RESPONSE_BYTES_VERIFY_BOUND,
            Self::ReadMessagesA => MAX_RESPONSE_BYTES_READ_MESSAGES,
            Self::ReadBusyA => MAX_RESPONSE_BYTES_READ_BUSY,
            Self::CaptureWatermarkA => MAX_RESPONSE_BYTES_CAPTURE_WATERMARK,
            Self::VerifyWatermarkA => MAX_RESPONSE_BYTES_VERIFY_WATERMARK,
            Self::ReadAppendEvidenceA => MAX_RESPONSE_BYTES_READ_APPEND_EVIDENCE,
            Self::CaptureStopProofA | Self::ReadStopProofA => 4 * 1024,
        }
    }
}

/// 显式 nullable 字段包装：字段必须出现（缺失 → missing field），值可为 null。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Nullable<T>(pub Option<T>);

impl<T: Serialize> Serialize for Nullable<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Some(value) => value.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Nullable<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // 三态语义：**字段必须出现**，值可为 `null` 或具体值。
        //
        // * 字段缺席 → serde 派生的 struct 反序列化会传入 `MissingFieldDeserializer`；
        //   它的 `deserialize_any` 直接返回「missing field」错误，所以这里必然失败，
        //   **不会**被静默当成 `None`（这正是不能直接用 `Option::<T>::deserialize`
        //   的原因——它对 missing-field 走 `deserialize_option → visit_none`）。
        // * 显式 `null` → `Value::Null` ⇒ `None`。
        // * 具体值 → 交 `T::deserialize`。
        //
        // **不能用 `deserialize_newtype_struct`**：serde_json 的
        // `MapAccessDeserializer` 会把 newtype 请求转发成 `deserialize_any`，而它作用
        // 在**外层 map** 上，真实取值会被误判成 `invalid type: map`。2026-12-09 实测
        // 回归：除 `ResolveApprovedA` 外的六个操作因 `SessionMetaExpectation.source`
        // 走这条路径，全部在请求解析阶段被误拒为 `InvalidRequest`。
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::Null => Ok(Nullable(None)),
            other => T::deserialize(other)
                .map(|value| Nullable(Some(value)))
                .map_err(serde::de::Error::custom),
        }
    }
}

/// 线格式三态：**字段缺席** / **显式 null** / **具体值**。
///
/// `Option<Nullable<T>>` 虽然也能编码三态，但语义靠约定且易被误读成普通
/// `Option`；本类型把「缺失」与「显式 null」在类型层分开，配合每个字段的
/// `#[serde(default)]`：字段缺席 → `Missing`，`null` → `Null`，其余 → `Value`。
///
/// 用途（协议严格性）：
/// - 本 kind 不使用的字段必须**缺席**（`Missing`）；显式 `null` 是另一回事，
///   也按形状错误拒绝，绝不与「未提供」混同；
/// - 本 kind 必填但可空的字段允许 `Value` 或 `Null`，但**不允许缺席**。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum WireField<T> {
    #[default]
    Missing,
    Null,
    Value(T),
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for WireField<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(deserializer)? {
            Some(value) => Self::Value(value),
            None => Self::Null,
        })
    }
}

/// 文件身份：卷序列号 + 文件索引；非零整数，Rust 端按整数解码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileId {
    pub volume: u32,
    pub index: u64,
}

impl FileId {
    pub const fn is_nonzero(self) -> bool {
        self.volume != 0 && self.index != 0
    }
}

/// 批准根描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roots {
    pub data_root: String,
    pub codex_home: String,
}

impl Roots {
    pub fn validate(&self) -> bool {
        validate_platform_directory_path(&self.data_root)
            && validate_platform_directory_path(&self.codex_home)
    }
}

/// `ResolveApprovedA.args`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootsArgs {
    pub roots: Roots,
}

/// 已定位对象（path + 必有 FileId）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocatedObject {
    pub path: String,
    pub file_id: FileId,
}

/// history 允许「已证启动缺席」：file_id 必需出现，可为 null；path 仍固定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaybeAbsentObject {
    pub path: String,
    pub file_id: Nullable<FileId>,
}

/// rollout 首行 `session_meta` 的精确期望。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionMetaExpectation {
    pub id: String,
    /// `Some` = 源字段原串；`None` = 源字段缺失（必须显式序列化 null）。
    pub source: Nullable<String>,
}

/// 除 `ResolveApprovedA` 外所有操作的 `expected` 定位描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub roots: Roots,
    pub root_id: FileId,
    pub state: LocatedObject,
    pub history: MaybeAbsentObject,
    pub rollout: LocatedObject,
    pub source: String,
    pub originator: String,
    pub session_meta: SessionMetaExpectation,
}

/// App 来源 originator 的两个合法原串。
pub const ORIGINATOR_CODEX_DESKTOP: &str = "Codex Desktop";
pub const ORIGINATOR_CODEX_WORK_DESKTOP: &str = "codex_work_desktop";

impl Expected {
    /// 词法/跨字段校验；文件系统级证明（FileId、重解析点、根归属）由 R6-2 负责。
    pub fn validate(&self, thread_id: &str) -> Result<(), ReaderErrorCode> {
        if !self.roots.validate() {
            return Err(ReaderErrorCode::InvalidRequest);
        }
        if !self.root_id.is_nonzero()
            || !self.state.file_id.is_nonzero()
            || !self.rollout.file_id.is_nonzero()
        {
            return Err(ReaderErrorCode::InvalidRequest);
        }
        if let Some(history_id) = self.history.file_id.0 {
            if !history_id.is_nonzero() {
                return Err(ReaderErrorCode::InvalidRequest);
            }
        }
        if !validate_platform_file_path(&self.state.path)
            || !validate_platform_file_path(&self.history.path)
            || !validate_platform_file_path(&self.rollout.path)
        {
            return Err(ReaderErrorCode::InvalidRequest);
        }
        if !is_bounded_text(&self.source, MAX_SOURCE_UTF8_BYTES) {
            return Err(ReaderErrorCode::InvalidRequest);
        }
        if self.originator != ORIGINATOR_CODEX_DESKTOP
            && self.originator != ORIGINATOR_CODEX_WORK_DESKTOP
        {
            return Err(ReaderErrorCode::InvalidRequest);
        }
        if self.session_meta.id != thread_id {
            return Err(ReaderErrorCode::InvalidThread);
        }
        if let Some(source) = &self.session_meta.source.0 {
            if !is_bounded_text(source, MAX_SOURCE_UTF8_BYTES) {
                return Err(ReaderErrorCode::InvalidRequest);
            }
        }
        Ok(())
    }
}

/// 水位（冻结基线）。父端显式转既有 `FormalWatermark`，落库 JSON 与 schema 不变。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watermark {
    pub file_id: FileId,
    pub file_created: u64,
    pub session_meta_id: String,
    pub file_len: u64,
    pub record_count: u64,
    pub prefix_sha256: String,
}

impl Watermark {
    pub fn validate(&self, thread_id: &str) -> bool {
        self.file_id.is_nonzero()
            && self.session_meta_id == thread_id
            && is_lower_uuid(thread_id)
            && self.file_len > 0
            && self.file_len <= MAX_ROLLOUT_SAMPLE_BYTES
            && self.record_count > 0
            && self.record_count <= self.file_len
            && is_lower_hex(&self.prefix_sha256, SHA256_HEX_LEN)
    }
}

/// `ReadMessagesA.args`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadMessagesArgs {
    pub expected: Expected,
    pub limit: u16,
}

/// `VerifyWatermarkA.args`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyWatermarkArgs {
    pub expected: Expected,
    pub watermark: Watermark,
}

/// `ReadAppendEvidenceA.args`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadAppendEvidenceArgs {
    pub expected: Expected,
    pub watermark: Watermark,
    pub stored_user_end: Nullable<u64>,
}

/// #239 proof-only operation. No body or path is disclosed in a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopPending {
    Clear,
    Present,
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopTerminal {
    Interrupted,
    OtherTerminal,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopTurnAnchor {
    pub turn_id: String,
    pub start_ordinal: u64,
    pub start_end: u64,
    pub sql_basis: BusyBasis,
    pub sql_ordinal: i64,
    pub pending: StopPending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopPreProof {
    pub watermark: Watermark,
    pub anchor: StopTurnAnchor,
    pub scope_sha256: String,
}

fn stop_digest<T: Serialize>(value: &T) -> Option<String> {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(value).ok()?;
    Some(
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

impl StopPreProof {
    pub fn eligible(&self, expected: &Expected, turn: &str) -> bool {
        self.watermark.validate(&expected.session_meta.id)
            && self.watermark.file_created != 0
            && expected.validate(&expected.session_meta.id).is_ok()
            && self.watermark.file_id == expected.rollout.file_id
            && is_bounded_text(turn, MAX_TURN_ID_UTF8_BYTES)
            && self.anchor.turn_id == turn
            && self.anchor.start_ordinal > 1
            && self.anchor.start_ordinal <= self.watermark.record_count
            && self.anchor.start_end > 0
            && self.anchor.start_end <= self.watermark.file_len
            && matches!(self.anchor.sql_basis, BusyBasis::History | BusyBasis::State)
            && self.anchor.sql_ordinal >= 0
            && self.anchor.pending != StopPending::Unknown
            && stop_digest(expected).as_ref() == Some(&self.scope_sha256)
    }

    pub(crate) fn scope_digest(expected: &Expected) -> Option<String> {
        stop_digest(expected)
    }
    pub(crate) fn binding_digest(&self, expected: &Expected) -> Option<String> {
        stop_digest(&(expected, self))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopProof {
    pub target_turn_id: String,
    pub terminal: StopTerminal,
    pub terminal_end: Nullable<u64>,
    pub current_turn_id: String,
    pub current_sql_basis: BusyBasis,
    pub current_sql_ordinal: i64,
    pub busy_state: BusyState,
    pub pending: StopPending,
    pub complete: bool,
    pub same_scope: bool,
    pub prefix_verified: bool,
    pub sample_len: u64,
    pub pre_binding_sha256: String,
}

impl StopProof {
    pub fn matches_pre(&self, expected: &Expected, pre: &StopPreProof) -> bool {
        pre.eligible(expected, &self.target_turn_id)
            && self.current_sql_basis == pre.anchor.sql_basis
            && (if self.current_turn_id == self.target_turn_id {
                self.current_sql_ordinal == pre.anchor.sql_ordinal
            } else {
                self.current_sql_ordinal > pre.anchor.sql_ordinal
            })
            && self.same_scope
            && self.prefix_verified
            && pre.binding_digest(expected).as_ref() == Some(&self.pre_binding_sha256)
            && self.sample_len >= pre.watermark.file_len
            && self.sample_len <= MAX_ROLLOUT_SAMPLE_BYTES
            && match (self.terminal, self.terminal_end.0) {
                (StopTerminal::None, None) => true,
                (StopTerminal::Interrupted | StopTerminal::OtherTerminal, Some(end)) => {
                    end > pre.watermark.file_len && end <= self.sample_len
                }
                _ => false,
            }
    }
    /// Same still-live turn on the original prefix. This only validates formal
    /// evidence; no route/authorization/worker permission is granted here.
    pub fn validated_active(&self, expected: &Expected, pre: &StopPreProof) -> bool {
        self.matches_pre(expected, pre)
            && self.complete
            && self.target_turn_id == pre.anchor.turn_id
            && self.current_turn_id == pre.anchor.turn_id
            && self.busy_state == BusyState::Busy
            && self.terminal == StopTerminal::None
            && self.pending != StopPending::Unknown
    }
    pub fn validated_terminal(
        &self,
        expected: &Expected,
        pre: &StopPreProof,
    ) -> Option<StopTerminal> {
        (self.matches_pre(expected, pre)
            && self.complete
            && self.current_turn_id == self.target_turn_id
            && self.busy_state == BusyState::Idle
            && self.pending == StopPending::Clear
            && self.terminal != StopTerminal::None)
            .then_some(self.terminal)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureStopProofArgs {
    pub expected: Expected,
    pub target_turn_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadStopProofArgs {
    pub expected: Expected,
    pub pre: StopPreProof,
}

/// 单一操作的已解析参数（op 与 args 必须严格配对）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderArgs {
    ResolveApprovedA(RootsArgs),
    VerifyBoundA(Expected),
    ReadMessagesA(ReadMessagesArgs),
    ReadBusyA(Expected),
    CaptureWatermarkA(Expected),
    VerifyWatermarkA(VerifyWatermarkArgs),
    ReadAppendEvidenceA(ReadAppendEvidenceArgs),
    CaptureStopProofA(CaptureStopProofArgs),
    ReadStopProofA(ReadStopProofArgs),
}

impl ReaderArgs {
    pub fn op(&self) -> ReaderOp {
        match self {
            Self::ResolveApprovedA(_) => ReaderOp::ResolveApprovedA,
            Self::VerifyBoundA(_) => ReaderOp::VerifyBoundA,
            Self::ReadMessagesA(_) => ReaderOp::ReadMessagesA,
            Self::ReadBusyA(_) => ReaderOp::ReadBusyA,
            Self::CaptureWatermarkA(_) => ReaderOp::CaptureWatermarkA,
            Self::VerifyWatermarkA(_) => ReaderOp::VerifyWatermarkA,
            Self::ReadAppendEvidenceA(_) => ReaderOp::ReadAppendEvidenceA,
            Self::CaptureStopProofA(_) => ReaderOp::CaptureStopProofA,
            Self::ReadStopProofA(_) => ReaderOp::ReadStopProofA,
        }
    }
}

/// 已通过信封/参数/词法校验的请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedRequest {
    pub id: String,
    pub op: ReaderOp,
    pub thread_id: String,
    pub args: ReaderArgs,
    /// 测试构建专用；生产候选恒为 None（`test` 字段本身会被未知字段拒绝）。
    #[cfg(feature = "native-queue-reader-tests")]
    pub test: Option<TestOptions>,
}

/// 请求被拒时用于关联响应的信息（id/op 只在能安全解析时给出）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRejection {
    pub error: ReaderError,
    pub id: Option<String>,
    pub op: Option<ReaderOp>,
}

/// 非测试-feature 构建下的诊断占位类型：只为让统一签名在 `cfg(test)`（但无
/// `native-queue-reader-tests`）下也能编译，调用点固定传 `None`，不产生任何字段。
#[cfg(not(feature = "native-queue-reader-tests"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct DiagnosticCounters;

/// 测试构建专用固定停点（有限枚举；不可传脚本/路径/SQL）。
///
/// Task 1 起全部八个停点均已接线：两个基础停点在请求解码后/响应写入前，
/// 其余六个由绑定内核在真实阶段触发（见 `identity::bound` 的观察器）。
#[cfg(feature = "native-queue-reader-tests")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReaderCheckpoint {
    /// 请求已严格解析、分派之前。
    AfterRequestDecoded,
    /// 分派完成、写出响应帧之前（全部释放之后，只在真实写前触发一次）。
    BeforeResponseWrite,
    /// state 索引行核验完成、history/rollout 打开之前。
    AfterStateVerified,
    /// history 主库钉句柄生效、SQLite 打开之前。
    AfterHistoryPinned,
    /// rollout 句柄身份核验完成、读首行之前。
    AfterRolloutVerified,
    /// 伴随文件 pin / 明确缺席基线建立之后、首次 pager 读之前。
    AfterSidecarBaseline,
    /// SQLite 连接已建立、任何 schema/pager 读取之前。
    AfterSqliteOpen,
    /// 显式 close/unpin 之前、序列化响应帧之前。
    BeforeClose,
}

/// 该停点是否已在宿主接线（Task 1 起全部接线）。
#[cfg(feature = "native-queue-reader-tests")]
impl ReaderCheckpoint {
    pub const fn is_wired(self) -> bool {
        true
    }
}

/// 诊断计数信封：`Produced` 携带真实样本计数；`NotProduced` 明确表示本操作未产出
/// 计数（R6-0 骨架还没有业务读取）。绝不把全零 `Produced` 伪装成「已测且为零」。
#[cfg(feature = "native-queue-reader-tests")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DiagnosticCounters {
    NotProduced,
    Produced(ReaderDiagnostics),
}

/// 诊断计数：每请求独立记录；数值由 R6-3 填充，R6-0 只钉 DTO/解析形状。
/// 只在 `test.counts == true` 时随成功或类型化错误返回；生产候选不编入。
#[cfg(feature = "native-queue-reader-tests")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderDiagnostics {
    /// 本次 reader 进程 PID（真实子进程，不是父端 PID）。
    pub reader_pid: u32,
    pub state_path_access_attempts: u32,
    pub state_index_query_attempts: u32,
    pub history_body_query_attempts: u32,
    pub history_body_rows: u32,
    pub history_status_queries: u32,
    pub state_status_queries: u32,
    pub rollout_open_count: u32,
    pub rollout_identity_checks: u32,
    pub rollout_sample_reads: u32,
    /// 有界的 close/unpin 阶段序列（顺序即实际执行顺序）。
    pub close_unpin_phases: Vec<CloseUnpinPhase>,
}

/// close/unpin 阶段（固定枚举，不返回自由文本）。
#[cfg(feature = "native-queue-reader-tests")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloseUnpinPhase {
    StateReadTransactionEnded,
    HistoryConnectionClosed,
    StateConnectionClosed,
    MainPinReleased,
    CompanionPinsReleased,
    RolloutHandleReleased,
    SampleBytesDropped,
    ResponseFrameWritten,
}

/// 测试构建专用请求扩展 `test={counts,checkpoint}`。
#[cfg(feature = "native-queue-reader-tests")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestOptions {
    pub counts: bool,
    /// 字段必需出现；`null` 表示不使用停点。
    pub checkpoint: Nullable<ReaderCheckpoint>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireRequest {
    v: u32,
    id: String,
    op: ReaderOp,
    thread_id: String,
    args: Box<RawValue>,
    #[cfg(feature = "native-queue-reader-tests")]
    #[serde(default)]
    test: Option<TestOptions>,
}

/// 严格解析一帧请求体（不含 4 字节长度前缀）。
///
/// 任何 JSON 结构错误都不外泄 serde 的自由文本，只归入固定错误码/阶段。
pub fn parse_request_frame(payload: &[u8]) -> Result<ValidatedRequest, RequestRejection> {
    // JSON 对象外禁止任何额外字节（含首尾空白、BOM、追加帧）。
    if payload.first() != Some(&b'{') || payload.last() != Some(&b'}') {
        return Err(rejection(ReaderErrorCode::InvalidRequest, None, None));
    }
    let wire: WireRequest = serde_json::from_slice(payload)
        .map_err(|_| rejection(ReaderErrorCode::InvalidRequest, None, None))?;
    // 只有信封能解析时才可能安全给出 id/op 关联号。
    let id = Some(wire.id.clone());
    let op = Some(wire.op);
    if wire.v != PROTOCOL_VERSION {
        return Err(RequestRejection {
            error: ReaderError::new(ReaderErrorCode::UnsupportedVersion, ReaderStage::Request),
            id,
            op,
        });
    }
    if !is_lower_hex(&wire.id, HEX_ID_LEN) {
        // id 本身不可信时 op 也不回填，保持 id/op 成对为空。
        return Err(rejection(ReaderErrorCode::InvalidRequest, None, None));
    }
    if !is_lower_uuid(&wire.thread_id) {
        return Err(RequestRejection {
            error: ReaderError::new(ReaderErrorCode::InvalidThread, ReaderStage::Request),
            id,
            op,
        });
    }
    let args = parse_args(wire.op, wire.args.get(), &wire.id)?;
    let args = validate_args(wire.op, args, &wire.thread_id, &wire.id)?;
    Ok(ValidatedRequest {
        id: wire.id,
        op: wire.op,
        thread_id: wire.thread_id,
        args,
        #[cfg(feature = "native-queue-reader-tests")]
        test: wire.test,
    })
}

fn rejection(code: ReaderErrorCode, id: Option<String>, op: Option<ReaderOp>) -> RequestRejection {
    RequestRejection {
        error: ReaderError::new(code, ReaderStage::Request),
        id,
        op,
    }
}

fn invalid_request(id: Option<String>, op: ReaderOp) -> RequestRejection {
    RequestRejection {
        error: ReaderError::new(ReaderErrorCode::InvalidRequest, ReaderStage::Request),
        id,
        op: Some(op),
    }
}

fn parse_typed<T: serde::de::DeserializeOwned>(
    op: ReaderOp,
    args: &str,
    id: &str,
) -> Result<T, RequestRejection> {
    serde_json::from_str(args).map_err(|_| {
        rejection(
            ReaderErrorCode::InvalidRequest,
            Some(id.to_string()),
            Some(op),
        )
    })
}

fn parse_args(op: ReaderOp, args: &str, id: &str) -> Result<ReaderArgs, RequestRejection> {
    match op {
        ReaderOp::ResolveApprovedA => {
            parse_typed::<RootsArgs>(op, args, id).map(ReaderArgs::ResolveApprovedA)
        }
        ReaderOp::VerifyBoundA => {
            parse_typed::<Expected>(op, args, id).map(ReaderArgs::VerifyBoundA)
        }
        ReaderOp::ReadMessagesA => {
            parse_typed::<ReadMessagesArgs>(op, args, id).map(ReaderArgs::ReadMessagesA)
        }
        ReaderOp::ReadBusyA => parse_typed::<Expected>(op, args, id).map(ReaderArgs::ReadBusyA),
        ReaderOp::CaptureWatermarkA => {
            parse_typed::<Expected>(op, args, id).map(ReaderArgs::CaptureWatermarkA)
        }
        ReaderOp::VerifyWatermarkA => {
            parse_typed::<VerifyWatermarkArgs>(op, args, id).map(ReaderArgs::VerifyWatermarkA)
        }
        ReaderOp::CaptureStopProofA => {
            parse_typed::<CaptureStopProofArgs>(op, args, id).map(ReaderArgs::CaptureStopProofA)
        }
        ReaderOp::ReadStopProofA => {
            parse_typed::<ReadStopProofArgs>(op, args, id).map(ReaderArgs::ReadStopProofA)
        }
        ReaderOp::ReadAppendEvidenceA => {
            parse_typed::<ReadAppendEvidenceArgs>(op, args, id).map(ReaderArgs::ReadAppendEvidenceA)
        }
    }
}

fn validate_args(
    op: ReaderOp,
    args: ReaderArgs,
    thread_id: &str,
    id: &str,
) -> Result<ReaderArgs, RequestRejection> {
    let id = Some(id.to_string());
    if args.op() != op {
        return Err(invalid_request(id, op));
    }
    match &args {
        ReaderArgs::ResolveApprovedA(roots) => {
            if !roots.roots.validate() {
                return Err(invalid_request(id, op));
            }
        }
        ReaderArgs::VerifyBoundA(expected)
        | ReaderArgs::ReadBusyA(expected)
        | ReaderArgs::CaptureWatermarkA(expected) => {
            expected
                .validate(thread_id)
                .map_err(|code| rejection(code, id.clone(), Some(op)))?;
        }
        ReaderArgs::ReadMessagesA(messages) => {
            if !(1..=READ_MESSAGES_LIMIT_MAX).contains(&messages.limit) {
                return Err(rejection(
                    ReaderErrorCode::LimitExceeded,
                    id.clone(),
                    Some(op),
                ));
            }
            messages
                .expected
                .validate(thread_id)
                .map_err(|code| rejection(code, id.clone(), Some(op)))?;
        }
        ReaderArgs::VerifyWatermarkA(verify) => {
            verify
                .expected
                .validate(thread_id)
                .map_err(|code| rejection(code, id.clone(), Some(op)))?;
            validate_watermark_pair(&verify.expected, &verify.watermark, thread_id)
                .map_err(|code| rejection(code, id.clone(), Some(op)))?;
        }
        ReaderArgs::CaptureStopProofA(capture) => {
            if capture.expected.validate(thread_id).is_err()
                || !is_bounded_text(&capture.target_turn_id, MAX_TURN_ID_UTF8_BYTES)
            {
                return Err(invalid_request(id, op));
            }
        }
        ReaderArgs::ReadStopProofA(read) => {
            if read.expected.validate(thread_id).is_err()
                || !read.pre.eligible(&read.expected, &read.pre.anchor.turn_id)
            {
                return Err(invalid_request(id, op));
            }
        }
        ReaderArgs::ReadAppendEvidenceA(append) => {
            append
                .expected
                .validate(thread_id)
                .map_err(|code| rejection(code, id.clone(), Some(op)))?;
            validate_watermark_pair(&append.expected, &append.watermark, thread_id)
                .map_err(|code| rejection(code, id.clone(), Some(op)))?;
        }
    }
    Ok(args)
}

fn validate_watermark_pair(
    expected: &Expected,
    watermark: &Watermark,
    thread_id: &str,
) -> Result<(), ReaderErrorCode> {
    if !watermark.validate(thread_id) {
        return Err(ReaderErrorCode::InvalidRequest);
    }
    if watermark.file_id != expected.rollout.file_id
        || watermark.session_meta_id != expected.session_meta.id
    {
        return Err(ReaderErrorCode::InvalidRequest);
    }
    Ok(())
}

// ============================================================
// 成功结果 DTO（R6-0 只钉形状；R6-2/R6-3 填真实值）
// ============================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveResult {
    pub expected: Expected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyResult {
    pub verified: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyState {
    Busy,
    Idle,
    NoEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyBasis {
    History,
    State,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusyResult {
    pub state: BusyState,
    pub basis: BusyBasis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureResult {
    pub watermark: Watermark,
}

/// 媒体种类（对齐 `SessionMessage` 的 camelCase 契约）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionMediaKind {
    Image,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SessionMedia {
    pub ref_id: String,
    pub kind: SessionMediaKind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<bool>,
}

/// 消息块（`turn` 块是既有正式回合证据块）。
///
/// 手动 `Deserialize`：serde 的 `deny_unknown_fields` 对内部标签枚举不生效，
/// 而协议要求块内未知字段也必须拒绝。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SessionMessageBlock {
    Text { text: String },
    Media { ref_id: String },
    Turn { turn_id: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireMessageBlock {
    kind: MessageBlockKind,
    /// `Missing` = 字段缺席（本 kind 不使用；唯一合法形态）；
    /// `Null` = 显式 `null`（一律拒绝）；`Value` = 本 kind 的字段值。
    #[serde(default)]
    text: WireField<String>,
    #[serde(default)]
    ref_id: WireField<String>,
    #[serde(default)]
    turn_id: WireField<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum MessageBlockKind {
    Text,
    Media,
    Turn,
}

impl<'de> Deserialize<'de> for SessionMessageBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WireMessageBlock::deserialize(deserializer)?;
        match (wire.kind, wire.text, wire.ref_id, wire.turn_id) {
            (
                MessageBlockKind::Text,
                WireField::Value(text),
                WireField::Missing,
                WireField::Missing,
            ) => Ok(Self::Text { text }),
            (
                MessageBlockKind::Media,
                WireField::Missing,
                WireField::Value(ref_id),
                WireField::Missing,
            ) => Ok(Self::Media { ref_id }),
            (
                MessageBlockKind::Turn,
                WireField::Missing,
                WireField::Missing,
                WireField::Value(turn_id),
            ) => Ok(Self::Turn { turn_id }),
            _ => Err(D::Error::custom("invalid message block shape")),
        }
    }
}

/// 统一消息条目（字段名沿既有 `SessionMessage` 的 camelCase 序列化）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SessionMessage {
    pub seq: i64,
    pub role: String,
    pub kind: String,
    pub content: String,
    pub ts: Option<i64>,
    pub tool_name: Option<String>,
    pub tool_args: Option<String>,
    pub collapsed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<SessionMedia>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<SessionMessageBlock>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingCardKind {
    Question,
    Plan,
    ApprovalNotice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingCardOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingCardSnapshot {
    pub id: String,
    pub source: String,
    pub kind: PendingCardKind,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<PendingCardOption>,
    #[serde(default)]
    pub allows_free_input: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessagesPage {
    pub messages: Vec<SessionMessage>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_cards: Vec<PendingCardSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessagesResult {
    pub page: MessagesPage,
}

/// 追加证据事件（任务书 §7 的固定 kind 枚举）。
///
/// 手动 `Deserialize`：内部标签枚举的变体字段也必须拒绝未知字段与「本 kind
/// 不允许的字段」，不能靠 serde 默认忽略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind")]
pub enum AppendEvent {
    UserMessage {
        record_end: u64,
        digest: Nullable<String>,
    },
    AbortedMarker {
        record_end: u64,
    },
    FormalAssistantReply {
        record_end: u64,
    },
    TurnStarted {
        record_end: u64,
        turn_id: Nullable<String>,
    },
    TurnComplete {
        record_end: u64,
        turn_id: Nullable<String>,
    },
    MalformedRecord {
        record_end: u64,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireAppendEvent {
    kind: AppendEventKind,
    record_end: u64,
    /// `Missing` = 字段缺席；`Null` = 显式 null；`Value` = 具体值。
    /// 「本 kind 不使用」要求**缺席**；「本 kind 必填可空」允许 `Null`/`Value`。
    #[serde(default)]
    digest: WireField<String>,
    #[serde(default)]
    turn_id: WireField<String>,
}

#[derive(Deserialize)]
enum AppendEventKind {
    UserMessage,
    AbortedMarker,
    FormalAssistantReply,
    TurnStarted,
    TurnComplete,
    MalformedRecord,
}

impl<'de> Deserialize<'de> for AppendEvent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WireAppendEvent::deserialize(deserializer)?;
        match (wire.kind, wire.digest, wire.turn_id) {
            // UserMessage：`digest` 字段必须出现（可显式 null）；`turn_id` 必须缺席。
            (
                AppendEventKind::UserMessage,
                digest @ (WireField::Null | WireField::Value(_)),
                WireField::Missing,
            ) => Ok(Self::UserMessage {
                record_end: wire.record_end,
                digest: match digest {
                    WireField::Null => Nullable(None),
                    WireField::Value(value) => Nullable(Some(value)),
                    WireField::Missing => unreachable!(),
                },
            }),
            (AppendEventKind::AbortedMarker, WireField::Missing, WireField::Missing) => {
                Ok(Self::AbortedMarker {
                    record_end: wire.record_end,
                })
            }
            (AppendEventKind::FormalAssistantReply, WireField::Missing, WireField::Missing) => {
                Ok(Self::FormalAssistantReply {
                    record_end: wire.record_end,
                })
            }
            // TurnStarted / TurnComplete：`turn_id` 字段必须出现（可显式 null）；
            // `digest` 必须缺席。
            (
                AppendEventKind::TurnStarted,
                WireField::Missing,
                turn_id @ (WireField::Null | WireField::Value(_)),
            ) => Ok(Self::TurnStarted {
                record_end: wire.record_end,
                turn_id: match turn_id {
                    WireField::Null => Nullable(None),
                    WireField::Value(value) => Nullable(Some(value)),
                    WireField::Missing => unreachable!(),
                },
            }),
            (
                AppendEventKind::TurnComplete,
                WireField::Missing,
                turn_id @ (WireField::Null | WireField::Value(_)),
            ) => Ok(Self::TurnComplete {
                record_end: wire.record_end,
                turn_id: match turn_id {
                    WireField::Null => Nullable(None),
                    WireField::Value(value) => Nullable(Some(value)),
                    WireField::Missing => unreachable!(),
                },
            }),
            (AppendEventKind::MalformedRecord, WireField::Missing, WireField::Missing) => {
                Ok(Self::MalformedRecord {
                    record_end: wire.record_end,
                })
            }
            _ => Err(D::Error::custom("invalid append event shape")),
        }
    }
}

impl AppendEvent {
    pub const fn record_end(&self) -> u64 {
        match self {
            Self::UserMessage { record_end, .. }
            | Self::AbortedMarker { record_end }
            | Self::FormalAssistantReply { record_end }
            | Self::TurnStarted { record_end, .. }
            | Self::TurnComplete { record_end, .. }
            | Self::MalformedRecord { record_end } => *record_end,
        }
    }
}

/// 锚点（`digest:null` 表示该位置非有效完整边界/越界）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserAnchor {
    pub record_end: u64,
    pub digest: Nullable<String>,
}

/// `ReadAppendEvidenceA` 成功结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppendEvidence {
    pub events: Vec<AppendEvent>,
    pub tail_incomplete: bool,
    pub sample_len: u64,
    pub last_complete_end: u64,
    pub stored_user_anchor: Nullable<UserAnchor>,
    pub unique_user_candidate: Nullable<UserAnchor>,
}

/// 成功结果（按操作精确配对）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderSuccess {
    ResolveApprovedA(Expected),
    VerifyBoundA,
    ReadMessagesA(MessagesPage),
    ReadBusyA(BusyResult),
    CaptureWatermarkA(Watermark),
    VerifyWatermarkA,
    ReadAppendEvidenceA(AppendEvidence),
    CaptureStopProofA(StopPreProof),
    ReadStopProofA(StopProof),
}

impl ReaderSuccess {
    pub fn op(&self) -> ReaderOp {
        match self {
            Self::ResolveApprovedA(_) => ReaderOp::ResolveApprovedA,
            Self::VerifyBoundA => ReaderOp::VerifyBoundA,
            Self::ReadMessagesA(_) => ReaderOp::ReadMessagesA,
            Self::ReadBusyA(_) => ReaderOp::ReadBusyA,
            Self::CaptureWatermarkA(_) => ReaderOp::CaptureWatermarkA,
            Self::VerifyWatermarkA => ReaderOp::VerifyWatermarkA,
            Self::ReadAppendEvidenceA(_) => ReaderOp::ReadAppendEvidenceA,
            Self::CaptureStopProofA(_) => ReaderOp::CaptureStopProofA,
            Self::ReadStopProofA(_) => ReaderOp::ReadStopProofA,
        }
    }
}

// ============================================================
// 响应信封
// ============================================================

#[derive(Serialize)]
struct SuccessEnvelope<'a, T: Serialize> {
    v: u32,
    id: &'a str,
    op: ReaderOp,
    ok: bool,
    result: &'a T,
    #[serde(skip_serializing_if = "Option::is_none")]
    diag: Option<&'a DiagnosticCounters>,
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    v: u32,
    id: Option<&'a str>,
    op: Option<ReaderOp>,
    ok: bool,
    error: &'a ReaderError,
    #[serde(skip_serializing_if = "Option::is_none")]
    diag: Option<&'a DiagnosticCounters>,
}

/// 序列化成功响应体（不含长度前缀）。
///
/// `diag` 只在测试构建的 `test.counts == true` 时由宿主传入；生产候选构建签名
/// 变窄（不接受该参数），因此不存在落进发行响应面的可能。
pub fn encode_success_payload<T: Serialize>(
    id: &str,
    op: ReaderOp,
    result: &T,
    diag: Option<&DiagnosticCounters>,
) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&SuccessEnvelope {
        v: PROTOCOL_VERSION,
        id,
        op,
        ok: true,
        result,
        diag,
    })
}

/// 序列化错误响应体（不含长度前缀）。
pub fn encode_error_payload(
    id: Option<&str>,
    op: Option<ReaderOp>,
    error: &ReaderError,
    diag: Option<&DiagnosticCounters>,
) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&ErrorEnvelope {
        v: PROTOCOL_VERSION,
        id,
        op,
        ok: false,
        error,
        diag,
    })
}

/// 加 4 字节小端长度前缀。
pub fn encode_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_LENGTH_PREFIX_BYTES + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// 解析 4 字节小端长度。
pub fn decode_length_prefix(prefix: [u8; FRAME_LENGTH_PREFIX_BYTES]) -> u32 {
    u32::from_le_bytes(prefix)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireResponse {
    v: u32,
    /// 三态：`Missing`（字段缺席）/ `Null`（显式 null）/ `Value`。
    /// 成功帧必须是 `Value`；错误帧允许 `Null`（无法关联）但**不允许缺席**。
    #[serde(default)]
    id: WireField<String>,
    #[serde(default)]
    op: WireField<ReaderOp>,
    ok: bool,
    /// 成功帧必须**恰好**有一个具体 `result`；错误帧必须**完全缺席**。
    #[serde(default)]
    result: WireField<Box<RawValue>>,
    /// 错误帧必须**恰好**有一个具体 `error`；成功帧必须**完全缺席**。
    #[serde(default)]
    error: WireField<ReaderError>,
    /// 仅测试构建接受；生产候选构建下该字段仍是未知字段并被拒绝。
    #[cfg(feature = "native-queue-reader-tests")]
    #[serde(default)]
    diag: Option<Box<RawValue>>,
}

/// 已解析响应信封（尚未与请求关联）。
#[derive(Debug, Clone)]
pub enum ParsedResponse {
    Success {
        id: String,
        op: ReaderOp,
        result: Box<RawValue>,
    },
    Error {
        id: Option<String>,
        op: Option<ReaderOp>,
        error: ReaderError,
    },
}

/// 响应解析失败类别（父端统一归 `ProtocolViolation`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseParseError {
    FrameShape,
    Json,
    Envelope,
    ResultShape,
}

/// 严格解析一帧响应体（不含长度前缀）。
///
/// 信封互斥规则（严格）：
/// - `ok:true` → `id`/`op` 必须是具体值，`result` 必须**恰好**是具体值，
///   `error` 必须**完全缺席**（显式 `"error":null` 也算违规）；
/// - `ok:false` → `error` 必须**恰好**是具体值，`result` 必须**完全缺席**
///   （显式 `"result":null` 也算违规），`id`/`op` 要么都是具体值、要么都是
///   显式 `null`，不允许缺席或半 null 半值。
pub fn parse_response_frame(payload: &[u8]) -> Result<ParsedResponse, ResponseParseError> {
    if payload.first() != Some(&b'{') || payload.last() != Some(&b'}') {
        return Err(ResponseParseError::FrameShape);
    }
    let wire: WireResponse =
        serde_json::from_slice(payload).map_err(|_| ResponseParseError::Json)?;
    if wire.v != PROTOCOL_VERSION {
        return Err(ResponseParseError::Envelope);
    }
    if wire.ok {
        let (WireField::Value(id), WireField::Value(op), WireField::Value(result)) =
            (wire.id, wire.op, wire.result)
        else {
            return Err(ResponseParseError::Envelope);
        };
        // 「成功帧无 error」按字段缺席判定：显式 `error:null` 不是缺席。
        if !matches!(wire.error, WireField::Missing) || !is_lower_hex(&id, HEX_ID_LEN) {
            return Err(ResponseParseError::Envelope);
        }
        Ok(ParsedResponse::Success { id, op, result })
    } else {
        let WireField::Value(error) = wire.error else {
            return Err(ResponseParseError::Envelope);
        };
        // 「失败帧无 result」按字段缺席判定：显式 `result:null` 不是缺席。
        if !matches!(wire.result, WireField::Missing) {
            return Err(ResponseParseError::Envelope);
        }
        match (wire.id, wire.op) {
            (WireField::Value(id), WireField::Value(op)) => {
                if !is_lower_hex(&id, HEX_ID_LEN) {
                    return Err(ResponseParseError::Envelope);
                }
                Ok(ParsedResponse::Error {
                    id: Some(id),
                    op: Some(op),
                    error,
                })
            }
            (WireField::Null, WireField::Null) => Ok(ParsedResponse::Error {
                id: None,
                op: None,
                error,
            }),
            _ => Err(ResponseParseError::Envelope),
        }
    }
}

/// 按操作解析并校验成功结果；同时核对结果与请求 `thread_id` 的绑定。
pub fn parse_operation_result(
    op: ReaderOp,
    raw: &RawValue,
    thread_id: &str,
) -> Result<ReaderSuccess, ResponseParseError> {
    let parse = |value: &RawValue| -> Result<ReaderSuccess, ResponseParseError> {
        match op {
            ReaderOp::ResolveApprovedA => {
                let result: ResolveResult = serde_json::from_str(value.get())
                    .map_err(|_| ResponseParseError::ResultShape)?;
                result
                    .expected
                    .validate(thread_id)
                    .map_err(|_| ResponseParseError::ResultShape)?;
                Ok(ReaderSuccess::ResolveApprovedA(result.expected))
            }
            ReaderOp::VerifyBoundA => {
                let result: VerifyResult = serde_json::from_str(value.get())
                    .map_err(|_| ResponseParseError::ResultShape)?;
                if !result.verified {
                    return Err(ResponseParseError::ResultShape);
                }
                Ok(ReaderSuccess::VerifyBoundA)
            }
            ReaderOp::ReadMessagesA => {
                let result: MessagesResult = serde_json::from_str(value.get())
                    .map_err(|_| ResponseParseError::ResultShape)?;
                if result.page.truncated
                    || result.page.messages.len() > READ_MESSAGES_LIMIT_MAX as usize
                {
                    return Err(ResponseParseError::ResultShape);
                }
                Ok(ReaderSuccess::ReadMessagesA(result.page))
            }
            ReaderOp::ReadBusyA => {
                let result: BusyResult = serde_json::from_str(value.get())
                    .map_err(|_| ResponseParseError::ResultShape)?;
                if result.state == BusyState::NoEvidence && result.basis != BusyBasis::None {
                    return Err(ResponseParseError::ResultShape);
                }
                Ok(ReaderSuccess::ReadBusyA(result))
            }
            ReaderOp::CaptureWatermarkA => {
                let result: CaptureResult = serde_json::from_str(value.get())
                    .map_err(|_| ResponseParseError::ResultShape)?;
                if !result.watermark.validate(thread_id) {
                    return Err(ResponseParseError::ResultShape);
                }
                Ok(ReaderSuccess::CaptureWatermarkA(result.watermark))
            }
            ReaderOp::VerifyWatermarkA => {
                let result: VerifyResult = serde_json::from_str(value.get())
                    .map_err(|_| ResponseParseError::ResultShape)?;
                if !result.verified {
                    return Err(ResponseParseError::ResultShape);
                }
                Ok(ReaderSuccess::VerifyWatermarkA)
            }
            ReaderOp::CaptureStopProofA => {
                let result: StopPreProof = serde_json::from_str(value.get())
                    .map_err(|_| ResponseParseError::ResultShape)?;
                if !result.watermark.validate(thread_id) {
                    return Err(ResponseParseError::ResultShape);
                }
                Ok(ReaderSuccess::CaptureStopProofA(result))
            }
            ReaderOp::ReadStopProofA => {
                let result: StopProof = serde_json::from_str(value.get())
                    .map_err(|_| ResponseParseError::ResultShape)?;
                if !is_bounded_text(&result.target_turn_id, MAX_TURN_ID_UTF8_BYTES)
                    || !is_bounded_text(&result.current_turn_id, MAX_TURN_ID_UTF8_BYTES)
                    || !is_lower_hex(&result.pre_binding_sha256, SHA256_HEX_LEN)
                {
                    return Err(ResponseParseError::ResultShape);
                }
                Ok(ReaderSuccess::ReadStopProofA(result))
            }
            ReaderOp::ReadAppendEvidenceA => {
                let result: AppendEvidence = serde_json::from_str(value.get())
                    .map_err(|_| ResponseParseError::ResultShape)?;
                validate_append_evidence(&result, thread_id)?;
                Ok(ReaderSuccess::ReadAppendEvidenceA(result))
            }
        }
    };
    parse(raw)
}

fn validate_append_evidence(
    evidence: &AppendEvidence,
    thread_id: &str,
) -> Result<(), ResponseParseError> {
    if evidence.events.len() > MAX_APPEND_EVENTS
        || evidence.sample_len == 0
        || evidence.sample_len > MAX_ROLLOUT_SAMPLE_BYTES
        || evidence.last_complete_end > evidence.sample_len
        || (evidence.tail_incomplete && evidence.last_complete_end == evidence.sample_len)
        || (!evidence.tail_incomplete && evidence.last_complete_end != evidence.sample_len)
    {
        return Err(ResponseParseError::ResultShape);
    }
    let mut last_end = 0_u64;
    for event in &evidence.events {
        let end = event.record_end();
        if end == 0 || end <= last_end || end > evidence.last_complete_end {
            return Err(ResponseParseError::ResultShape);
        }
        last_end = end;
        match event {
            AppendEvent::UserMessage { digest, .. } => {
                if let Some(digest) = &digest.0 {
                    if !is_lower_hex(digest, SHA256_HEX_LEN) {
                        return Err(ResponseParseError::ResultShape);
                    }
                }
            }
            AppendEvent::TurnStarted { turn_id, .. }
            | AppendEvent::TurnComplete { turn_id, .. } => {
                if let Some(turn_id) = &turn_id.0 {
                    if !is_bounded_text(turn_id, MAX_TURN_ID_UTF8_BYTES) {
                        return Err(ResponseParseError::ResultShape);
                    }
                }
            }
            _ => {}
        }
    }
    // R6 §7：`stored_user_end` 是父端账本里的**历史**锚位，可能落在本次样本
    // 末尾完整边界之外（例如 rollout 被截短到该用户记录的一半，而冻结水位仍
    // 完整）。这种越界必须原样回传原位置 + `digest:null`，不能整个响应被协议层
    // 拒掉。只有携带摘要（= 本次样本可证的有效完整边界）时才要求锚在边界内。
    if let Some(anchor) = &evidence.stored_user_anchor.0 {
        if let Some(digest) = &anchor.digest.0 {
            if !is_lower_hex(digest, SHA256_HEX_LEN) {
                return Err(ResponseParseError::ResultShape);
            }
            if anchor.record_end > evidence.last_complete_end {
                return Err(ResponseParseError::ResultShape);
            }
        }
        if anchor.record_end == 0 {
            return Err(ResponseParseError::ResultShape);
        }
    }
    // 「唯一候选」只在整段恰有一条 `UserMessage` 时存在，摘要必须是本次样本可证
    // 的完整边界摘要；同一 `record_end` 还必须出现在本次事件的用户消息里。
    if let Some(candidate) = &evidence.unique_user_candidate.0 {
        if candidate.record_end > evidence.last_complete_end {
            return Err(ResponseParseError::ResultShape);
        }
        match &candidate.digest.0 {
            Some(digest) if is_lower_hex(digest, SHA256_HEX_LEN) => {}
            _ => return Err(ResponseParseError::ResultShape),
        }
        let mut user_events = evidence.events.iter().filter_map(|event| match event {
            AppendEvent::UserMessage { record_end, .. } => Some(*record_end),
            _ => None,
        });
        let candidate_event = user_events.next();
        if candidate_event != Some(candidate.record_end) || user_events.next().is_some() {
            return Err(ResponseParseError::ResultShape);
        }
    }
    // 首行 `session_meta.id` 与线程一致由 reader 内部首行证据保证；此处只确认
    // 事件均来自同一 A 的可归因样本（无额外可对位字段）。
    let _ = thread_id;
    Ok(())
}

// ============================================================
// 词法校验
// ============================================================

/// 32 位（或指定宽度）小写十六进制。
pub fn is_lower_hex(value: &str, width: usize) -> bool {
    value.len() == width
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// 36 字节小写 UUID（8-4-4-4-12，连字符位置固定）。
pub fn is_lower_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != THREAD_UUID_LEN {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        match index {
            8 | 13 | 18 | 23 => {
                if *byte != b'-' {
                    return false;
                }
            }
            _ => {
                if !(byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)) {
                    return false;
                }
            }
        }
    }
    true
}

/// 有界 UTF-8 文本：非空、字节上限、无控制字符。
fn is_bounded_text(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && !value.chars().any(|ch| ch.is_control())
}

/// 平台相关目录绝对路径词法校验（Windows 走盘符规则，macOS 走 POSIX 规则）。
pub fn validate_platform_directory_path(value: &str) -> bool {
    #[cfg(windows)]
    {
        validate_windows_directory_path(value)
    }
    #[cfg(not(windows))]
    {
        validate_posix_directory_path(value)
    }
}

/// 平台相关文件绝对路径词法校验（Windows 走盘符规则，macOS 走 POSIX 规则）。
pub fn validate_platform_file_path(value: &str) -> bool {
    #[cfg(windows)]
    {
        validate_windows_file_path(value)
    }
    #[cfg(not(windows))]
    {
        validate_posix_file_path(value)
    }
}

/// POSIX 目录绝对路径词法校验（允许 `/` 根与尾 `/`）。
pub fn validate_posix_directory_path(value: &str) -> bool {
    validate_posix_path_lexical(value, true)
}

/// POSIX 文件绝对路径词法校验（不允尾 `/`；文件名为非空组件）。
pub fn validate_posix_file_path(value: &str) -> bool {
    validate_posix_path_lexical(value, false)
}

fn validate_posix_path_lexical(value: &str, allow_trailing_separator: bool) -> bool {
    if value.is_empty() || value.len() > MAX_PATH_UTF8_BYTES || value.contains('\0') {
        return false;
    }
    if value.chars().any(|ch| ch.is_control()) {
        return false;
    }
    let Some(mut body) = value.strip_prefix('/') else {
        return false;
    };
    if body.is_empty() {
        return allow_trailing_separator;
    }
    if body.ends_with('/') {
        if !allow_trailing_separator {
            return false;
        }
        body = &body[..body.len() - 1];
    }
    if body.is_empty() {
        return false;
    }
    for component in body.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return false;
        }
    }
    true
}

/// 本地 NTFS 目录绝对路径词法校验（允许盘符根与尾分隔符）。
pub fn validate_windows_directory_path(value: &str) -> bool {
    validate_windows_path_lexical(value, true)
}

/// 本地 NTFS 文件绝对路径词法校验（不允尾分隔符；文件名为非空组件）。
pub fn validate_windows_file_path(value: &str) -> bool {
    validate_windows_path_lexical(value, false)
}

fn validate_windows_path_lexical(value: &str, allow_trailing_separator: bool) -> bool {
    if value.is_empty() || value.len() > MAX_PATH_UTF8_BYTES || value.contains('\0') {
        return false;
    }
    if value.chars().any(|ch| ch.is_control()) {
        return false;
    }
    // 只接受盘符绝对路径或 `\\?\` + 盘符绝对路径；拒绝 UNC/设备/卷 GUID 与 `/` 分隔。
    let tail = if let Some(rest) = value.strip_prefix(r"\\?\") {
        rest
    } else if value.starts_with(r"\\") || value.starts_with(r"\\.\") {
        return false;
    } else {
        value
    };
    let bytes = tail.as_bytes();
    if bytes.len() < 3 {
        return false;
    }
    if !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return false;
    }
    let mut body = &tail[3..];
    if body.is_empty() {
        return allow_trailing_separator;
    }
    if body.ends_with('\\') {
        if !allow_trailing_separator {
            return false;
        }
        body = &body[..body.len() - 1];
    }
    if body.is_empty() {
        return allow_trailing_separator;
    }
    for component in body.split('\\') {
        if component.is_empty() {
            return false;
        }
        if component == "." || component == ".." {
            return false;
        }
        if component.ends_with('.') || component.ends_with(' ') {
            return false;
        }
        if component
            .chars()
            .any(|ch| matches!(ch, '<' | '>' | '"' | '|' | '?' | '*' | '/' | ':'))
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_and_hex_validation_is_exact() {
        assert!(is_lower_uuid("01234567-89ab-cdef-0123-456789abcdef"));
        assert!(!is_lower_uuid("01234567-89AB-cdef-0123-456789abcdef"));
        assert!(!is_lower_uuid("0123456789abcdef0123456789abcdef"));
        assert!(!is_lower_uuid("01234567-89ab-cdef-0123-456789abcde"));
        assert!(is_lower_hex("0123456789abcdef0123456789abcdef", HEX_ID_LEN));
        assert!(!is_lower_hex(
            "0123456789ABCDEF0123456789abcdef",
            HEX_ID_LEN
        ));
    }

    #[test]
    fn path_lexical_rules_match_task_contract() {
        assert!(validate_windows_file_path(
            r"C:\Users\x\.codex\state_5.sqlite"
        ));
        assert!(validate_windows_file_path(r"\\?\C:\Users\x\rollout.jsonl"));
        assert!(validate_windows_directory_path(r"C:\Users\x\.codex"));
        assert!(validate_windows_directory_path(r"C:\"));
        assert!(!validate_windows_file_path(r"C:\"));
        assert!(!validate_windows_file_path(r"C:\a\\b"));
        assert!(!validate_windows_file_path(r"C:\a\..\b"));
        assert!(!validate_windows_file_path(r"C:/a/b"));
        assert!(!validate_windows_file_path(r"\\server\share\a"));
        assert!(!validate_windows_file_path(r"\\?\UNC\server\share\a"));
        assert!(!validate_windows_file_path(r"\\.\PhysicalDrive0"));
        assert!(!validate_windows_file_path(r"C:\a\b:ads"));
        assert!(!validate_windows_file_path(r"C:\a\b."));
    }

    #[test]
    fn posix_path_lexical_rules_match_contract() {
        assert!(validate_posix_directory_path("/"));
        assert!(validate_posix_directory_path("/Users/alice/.codex"));
        assert!(validate_posix_directory_path("/Users/alice/.codex/"));
        assert!(validate_posix_file_path(
            "/Users/alice/.codex/state_5.sqlite"
        ));
        assert!(!validate_posix_file_path("/"));
        assert!(!validate_posix_file_path("/Users/alice/.codex/"));
        assert!(!validate_posix_directory_path("relative/path"));
        assert!(!validate_posix_file_path("/a//b"));
        assert!(!validate_posix_file_path("/a/./b"));
        assert!(!validate_posix_file_path("/a/../b"));
        assert!(!validate_posix_file_path("/a/\0b"));
        assert!(!validate_posix_file_path("/a/\nb"));
        assert!(!validate_posix_directory_path("/a//"));
    }

    #[test]
    fn frame_prefix_is_little_endian() {
        let frame = encode_frame(br#"{"v":1}"#);
        assert_eq!(
            decode_length_prefix([frame[0], frame[1], frame[2], frame[3]]),
            7
        );
        assert_eq!(&frame[4..], br#"{"v":1}"#);
    }

    /// 停点枚举：全部有限变体可被 serde 解析，且 Task 1 起全部已接线。
    #[cfg(feature = "native-queue-reader-tests")]
    #[test]
    fn all_checkpoints_parse_and_are_wired() {
        let wired = [
            "AfterRequestDecoded",
            "BeforeResponseWrite",
            "AfterStateVerified",
            "AfterHistoryPinned",
            "AfterRolloutVerified",
            "AfterSidecarBaseline",
            "AfterSqliteOpen",
            "BeforeClose",
        ];
        for name in wired {
            let parsed: ReaderCheckpoint =
                serde_json::from_value(serde_json::json!(name)).expect(name);
            assert!(parsed.is_wired(), "{name} 必须已接线");
        }
        assert!(
            serde_json::from_value::<ReaderCheckpoint>(serde_json::json!("Arbitrary")).is_err()
        );
    }

    /// R6 §7 交接前置条件：越界但 `digest:null` 的原锚必须放行；带摘要的越界锚
    /// 仍拒绝。唯一候选必须带摘要、落在完整边界内且恰有一条同位置用户事件。
    #[test]
    fn append_anchor_out_of_range_is_allowed_only_without_digest() {
        let hex = "a".repeat(SHA256_HEX_LEN);
        let base = |stored: Option<UserAnchor>, candidate: Option<UserAnchor>| AppendEvidence {
            events: Vec::new(),
            tail_incomplete: false,
            sample_len: 100,
            last_complete_end: 100,
            stored_user_anchor: Nullable(stored),
            unique_user_candidate: Nullable(candidate),
        };
        // 越界 + digest:null → 放行（R6 §7 原位置回传）。
        assert_eq!(
            validate_append_evidence(
                &base(
                    Some(UserAnchor {
                        record_end: 150,
                        digest: Nullable(None),
                    }),
                    None
                ),
                "01234567-89ab-cdef-0123-456789abcdef",
            ),
            Ok(())
        );
        // 越界 + 有摘要 → 拒绝（摘要证明不了越界位置）。
        assert_eq!(
            validate_append_evidence(
                &base(
                    Some(UserAnchor {
                        record_end: 150,
                        digest: Nullable(Some(hex.clone())),
                    }),
                    None
                ),
                "01234567-89ab-cdef-0123-456789abcdef",
            ),
            Err(ResponseParseError::ResultShape)
        );
        // 边界内 + 有摘要 → 放行。
        assert_eq!(
            validate_append_evidence(
                &base(
                    Some(UserAnchor {
                        record_end: 40,
                        digest: Nullable(Some(hex.clone())),
                    }),
                    None
                ),
                "01234567-89ab-cdef-0123-456789abcdef",
            ),
            Ok(())
        );
        // 候选摘要为空 → 拒绝。
        assert_eq!(
            validate_append_evidence(
                &base(
                    None,
                    Some(UserAnchor {
                        record_end: 40,
                        digest: Nullable(None),
                    })
                ),
                "01234567-89ab-cdef-0123-456789abcdef",
            ),
            Err(ResponseParseError::ResultShape)
        );
        // 候选越界 → 拒绝。
        assert_eq!(
            validate_append_evidence(
                &base(
                    None,
                    Some(UserAnchor {
                        record_end: 150,
                        digest: Nullable(Some(hex.clone())),
                    })
                ),
                "01234567-89ab-cdef-0123-456789abcdef",
            ),
            Err(ResponseParseError::ResultShape)
        );
        // 候选没有对应事件 → 拒绝（「唯一候选」只在恰有一条 UserMessage 时存在）。
        assert_eq!(
            validate_append_evidence(
                &base(
                    None,
                    Some(UserAnchor {
                        record_end: 60,
                        digest: Nullable(Some(hex.clone())),
                    })
                ),
                "01234567-89ab-cdef-0123-456789abcdef",
            ),
            Err(ResponseParseError::ResultShape)
        );
        // 恰有一条同位用户消息 → 放行。
        let mut evidence = base(
            None,
            Some(UserAnchor {
                record_end: 60,
                digest: Nullable(Some(hex.clone())),
            }),
        );
        evidence.events.push(AppendEvent::UserMessage {
            record_end: 60,
            digest: Nullable(Some(hex)),
        });
        assert_eq!(
            validate_append_evidence(&evidence, "01234567-89ab-cdef-0123-456789abcdef"),
            Ok(())
        );
    }

    /// 响应信封互斥：成功必须恰好有 result 且**完全缺席** error；失败必须恰好
    /// 有 error 且**完全缺席** result；显式 null 不算缺席。
    #[test]
    fn response_envelope_requires_exactly_one_of_result_and_error() {
        let id = "0123456789abcdef0123456789abcdef";
        // 合法成功帧。
        let ok = br#"{"v":1,"id":"0123456789abcdef0123456789abcdef","op":"VerifyBoundA","ok":true,"result":{"verified":true}}"#;
        assert!(matches!(
            parse_response_frame(ok),
            Ok(ParsedResponse::Success { .. })
        ));
        // 成功帧带 error（任一形态）→ 拒绝。
        for extra in [
            r#","error":null"#,
            r#","error":{"code":"NotFound","stage":"state"}"#,
        ] {
            let mut payload = String::from_utf8(ok.to_vec()).unwrap();
            payload.pop();
            payload.push_str(extra);
            payload.push('}');
            assert_eq!(
                parse_response_frame(payload.as_bytes()).err(),
                Some(ResponseParseError::Envelope),
                "success frame must not carry error: {payload}"
            );
        }
        // 成功帧缺 result → 拒绝；result 显式 null → 拒绝。
        for broken in [
            format!(r#"{{"v":1,"id":"{id}","op":"VerifyBoundA","ok":true}}"#),
            format!(r#"{{"v":1,"id":"{id}","op":"VerifyBoundA","ok":true,"result":null}}"#),
        ] {
            assert_eq!(
                parse_response_frame(broken.as_bytes()).err(),
                Some(ResponseParseError::Envelope),
                "{broken}"
            );
        }
        // 合法失败帧（带可关联 id/op）。
        let fail = format!(
            r#"{{"v":1,"id":"{id}","op":"ReadBusyA","ok":false,"error":{{"code":"SqlBusy","stage":"business"}}}}"#
        );
        assert!(matches!(
            parse_response_frame(fail.as_bytes()),
            Ok(ParsedResponse::Error { .. })
        ));
        // 失败帧带 result（含显式 null）→ 拒绝。
        for extra in [r#","result":null"#, r#","result":{}"#] {
            let payload = format!(
                r#"{{"v":1,"id":"{id}","op":"ReadBusyA","ok":false,"error":{{"code":"SqlBusy","stage":"business"}}{extra}}}"#
            );
            assert_eq!(
                parse_response_frame(payload.as_bytes()).err(),
                Some(ResponseParseError::Envelope),
                "error frame must not carry result: {payload}"
            );
        }
        // 失败帧 error 显式 null / 缺失 → 拒绝。
        for broken in [
            format!(r#"{{"v":1,"id":"{id}","op":"ReadBusyA","ok":false,"error":null}}"#),
            format!(r#"{{"v":1,"id":"{id}","op":"ReadBusyA","ok":false}}"#),
        ] {
            assert_eq!(
                parse_response_frame(broken.as_bytes()).err(),
                Some(ResponseParseError::Envelope),
                "{broken}"
            );
        }
        // 无关联错误帧：id/op 必须**显式 null**（缺席不是等价形态）。
        let unbound_null = br#"{"v":1,"id":null,"op":null,"ok":false,"error":{"code":"ProtocolViolation","stage":"request"}}"#;
        assert!(matches!(
            parse_response_frame(unbound_null),
            Ok(ParsedResponse::Error {
                id: None,
                op: None,
                ..
            })
        ));
        let unbound_missing =
            br#"{"v":1,"ok":false,"error":{"code":"ProtocolViolation","stage":"request"}}"#;
        assert_eq!(
            parse_response_frame(unbound_missing).err(),
            Some(ResponseParseError::Envelope)
        );
        // 半 null 半值 → 拒绝。
        let half = format!(
            r#"{{"v":1,"id":"{id}","op":null,"ok":false,"error":{{"code":"SqlBusy","stage":"business"}}}}"#
        );
        assert_eq!(
            parse_response_frame(half.as_bytes()).err(),
            Some(ResponseParseError::Envelope)
        );
    }

    /// 缺字段与显式 null 必须分开处理：块内未使用字段显式 null 是形状错误，
    /// 而必填可空字段（UserMessage.digest / TurnStarted.turn_id）允许显式 null
    /// 但**不允许缺席**。
    #[test]
    fn missing_field_and_explicit_null_are_distinct() {
        // Text 块：text 必填；refId 显式 null 非法（只能是缺席）。
        assert!(
            serde_json::from_str::<SessionMessageBlock>(r#"{"kind":"text","text":"hi"}"#).is_ok()
        );
        assert!(serde_json::from_str::<SessionMessageBlock>(
            r#"{"kind":"text","text":"hi","refId":null}"#
        )
        .is_err());
        assert!(serde_json::from_str::<SessionMessageBlock>(r#"{"kind":"text"}"#).is_err());
        // UserMessage：digest 缺席非法；显式 null 合法。
        assert!(
            serde_json::from_str::<AppendEvent>(r#"{"kind":"UserMessage","record_end":10}"#)
                .is_err()
        );
        assert_eq!(
            serde_json::from_str::<AppendEvent>(
                r#"{"kind":"UserMessage","record_end":10,"digest":null}"#
            )
            .unwrap(),
            AppendEvent::UserMessage {
                record_end: 10,
                digest: Nullable(None),
            }
        );
        // AbortedMarker：digest 显式 null 非法（只能是缺席）。
        assert!(serde_json::from_str::<AppendEvent>(
            r#"{"kind":"AbortedMarker","record_end":10,"digest":null}"#
        )
        .is_err());
        assert!(
            serde_json::from_str::<AppendEvent>(r#"{"kind":"AbortedMarker","record_end":10}"#)
                .is_ok()
        );
        // TurnStarted：turn_id 缺席非法；显式 null 合法。
        assert!(
            serde_json::from_str::<AppendEvent>(r#"{"kind":"TurnStarted","record_end":10}"#)
                .is_err()
        );
        assert_eq!(
            serde_json::from_str::<AppendEvent>(
                r#"{"kind":"TurnStarted","record_end":10,"turn_id":null}"#
            )
            .unwrap(),
            AppendEvent::TurnStarted {
                record_end: 10,
                turn_id: Nullable(None),
            }
        );
        // 不使用的字段显式 null（TurnStarted + digest:null）非法。
        assert!(serde_json::from_str::<AppendEvent>(
            r#"{"kind":"TurnStarted","record_end":10,"turn_id":"t","digest":null}"#
        )
        .is_err());
        // 请求 DTO：`Nullable` 字段**缺席**是错误（不是隐式 null）；
        // 显式 null 才映射为「无值」。
        let expected_json = serde_json::json!({
            "roots": {
                "data_root": r"C:\tuvis\data",
                "codex_home": r"C:\tuvis\codex"
            },
            "root_id": {"volume": 1, "index": 2},
            "state": {
                "path": r"C:\tuvis\codex\state_5.sqlite",
                "file_id": {"volume": 1, "index": 3}
            },
            "history": {
                "path": r"C:\tuvis\codex\thread_history_1.sqlite",
                "file_id": null
            },
            "rollout": {
                "path": r"C:\tuvis\codex\sessions\rollout.jsonl",
                "file_id": {"volume": 1, "index": 4}
            },
            "source": "app",
            "originator": "Codex Desktop",
            "session_meta": {
                "id": "01234567-89ab-cdef-0123-456789abcdef",
                "source": null
            }
        });
        let expected: Expected = serde_json::from_value(expected_json.clone()).unwrap();
        assert_eq!(expected.history.file_id, Nullable(None));
        assert_eq!(expected.session_meta.source, Nullable(None));
        // 删掉 nullable 字段 → 缺字段必须被拒绝（而不是悄悄变成 null）。
        for pointer in ["/history/file_id", "/session_meta/source"] {
            let mut broken = expected_json.clone();
            let (head, leaf) = pointer.rsplit_once('/').expect("pointer has leaf");
            let object = broken
                .pointer_mut(head)
                .and_then(|value| value.as_object_mut())
                .expect("pointer head resolves to object");
            object.remove(leaf);
            assert!(
                serde_json::from_value::<Expected>(broken).is_err(),
                "{pointer} 缺席必须按 InvalidRequest 拒绝"
            );
        }
        // `stored_user_end` 同理：缺席拒绝、显式 null 接受。
        let watermark_json = serde_json::json!({
            "file_id": {"volume": 1, "index": 4},
            "file_created": 1,
            "session_meta_id": "01234567-89ab-cdef-0123-456789abcdef",
            "file_len": 10,
            "record_count": 1,
            "prefix_sha256": "a".repeat(SHA256_HEX_LEN),
        });
        let mut args = serde_json::json!({
            "expected": expected_json,
            "watermark": watermark_json,
        });
        assert!(serde_json::from_value::<ReadAppendEvidenceArgs>(args.clone()).is_err());
        args["stored_user_end"] = serde_json::Value::Null;
        assert_eq!(
            serde_json::from_value::<ReadAppendEvidenceArgs>(args)
                .unwrap()
                .stored_user_end,
            Nullable(None)
        );
    }

    /// 诊断 DTO：`NotProduced` 与 `Produced(全计数+阶段序列)` 都能在测试构建解析。
    #[cfg(feature = "native-queue-reader-tests")]
    #[test]
    fn diagnostic_counters_shape_roundtrips() {
        let not_produced = DiagnosticCounters::NotProduced;
        let payload = serde_json::to_string(&not_produced).unwrap();
        assert_eq!(
            serde_json::from_str::<DiagnosticCounters>(&payload).unwrap(),
            not_produced
        );

        let produced = DiagnosticCounters::Produced(ReaderDiagnostics {
            reader_pid: 4242,
            state_path_access_attempts: 1,
            state_index_query_attempts: 1,
            history_body_query_attempts: 1,
            history_body_rows: 3,
            history_status_queries: 1,
            state_status_queries: 0,
            rollout_open_count: 1,
            rollout_identity_checks: 1,
            rollout_sample_reads: 2,
            close_unpin_phases: vec![
                CloseUnpinPhase::StateReadTransactionEnded,
                CloseUnpinPhase::HistoryConnectionClosed,
                CloseUnpinPhase::StateConnectionClosed,
                CloseUnpinPhase::MainPinReleased,
                CloseUnpinPhase::CompanionPinsReleased,
                CloseUnpinPhase::RolloutHandleReleased,
                CloseUnpinPhase::SampleBytesDropped,
                CloseUnpinPhase::ResponseFrameWritten,
            ],
        });
        let payload = serde_json::to_string(&produced).unwrap();
        assert_eq!(
            serde_json::from_str::<DiagnosticCounters>(&payload).unwrap(),
            produced
        );
        // 未知字段必须拒绝。
        let bad = payload.replace("reader_pid", "unknown_field");
        assert!(serde_json::from_str::<DiagnosticCounters>(&bad).is_err());
    }
    #[test]
    fn stop239_strict_durable_proof_scope_and_sql_basis() {
        let thread = "01234567-89ab-cdef-0123-456789abcdef";
        let (data, home, state, history, rollout) = if cfg!(windows) {
            (
                r"C:\tuvis\data",
                r"C:\tuvis\codex",
                r"C:\tuvis\codex\state_5.sqlite",
                r"C:\tuvis\codex\thread_history_1.sqlite",
                r"C:\tuvis\codex\sessions\rollout.jsonl",
            )
        } else {
            (
                "/tuvis/data",
                "/tuvis/codex",
                "/tuvis/codex/state_5.sqlite",
                "/tuvis/codex/thread_history_1.sqlite",
                "/tuvis/codex/sessions/rollout.jsonl",
            )
        };
        let expected = Expected {
            roots: Roots {
                data_root: data.into(),
                codex_home: home.into(),
            },
            root_id: FileId {
                volume: 1,
                index: 2,
            },
            state: LocatedObject {
                path: state.into(),
                file_id: FileId {
                    volume: 1,
                    index: 3,
                },
            },
            history: MaybeAbsentObject {
                path: history.into(),
                file_id: Nullable(Some(FileId {
                    volume: 1,
                    index: 4,
                })),
            },
            rollout: LocatedObject {
                path: rollout.into(),
                file_id: FileId {
                    volume: 1,
                    index: 5,
                },
            },
            source: "app".into(),
            originator: ORIGINATOR_CODEX_DESKTOP.into(),
            session_meta: SessionMetaExpectation {
                id: thread.into(),
                source: Nullable(Some("app".into())),
            },
        };
        let pre = StopPreProof {
            watermark: Watermark {
                file_id: expected.rollout.file_id,
                file_created: 3,
                session_meta_id: thread.into(),
                file_len: 100,
                record_count: 2,
                prefix_sha256: "a".repeat(64),
            },
            anchor: StopTurnAnchor {
                turn_id: "target".into(),
                start_ordinal: 2,
                start_end: 100,
                sql_basis: BusyBasis::History,
                sql_ordinal: 1,
                pending: StopPending::Clear,
            },
            scope_sha256: StopPreProof::scope_digest(&expected).unwrap(),
        };
        assert!(pre.eligible(&expected, "target"));
        let proof = StopProof {
            target_turn_id: "target".into(),
            terminal: StopTerminal::Interrupted,
            terminal_end: Nullable(Some(130)),
            current_turn_id: "target".into(),
            current_sql_basis: BusyBasis::History,
            current_sql_ordinal: 1,
            busy_state: BusyState::Idle,
            pending: StopPending::Clear,
            complete: true,
            same_scope: true,
            prefix_verified: true,
            sample_len: 130,
            pre_binding_sha256: pre.binding_digest(&expected).unwrap(),
        };
        assert_eq!(
            proof.validated_terminal(&expected, &pre),
            Some(StopTerminal::Interrupted)
        );
        // T4: active output can append after the pre-read, but only the
        // original SQL/rollout prefix and exact still-live turn qualify.
        let mut active = proof.clone();
        active.busy_state = BusyState::Busy;
        active.terminal = StopTerminal::None;
        active.terminal_end = Nullable(None);
        active.sample_len = 1000;
        assert!(active.validated_active(&expected, &pre));
        active.pending = StopPending::Present;
        assert!(active.validated_active(&expected, &pre));
        active.pending = StopPending::Unknown;
        assert!(!active.validated_active(&expected, &pre));
        active.pending = StopPending::Clear;
        active.prefix_verified = false;
        assert!(!active.validated_active(&expected, &pre));
        active.prefix_verified = true;
        active.current_turn_id = "new".into();
        active.current_sql_ordinal += 1;
        assert!(active.matches_pre(&expected, &pre));
        assert!(!active.validated_active(&expected, &pre));
        assert!(!proof.validated_active(&expected, &pre));
        let mut wrong = proof.clone();
        wrong.current_sql_ordinal = 2;
        assert!(!wrong.matches_pre(&expected, &pre));
        wrong = proof.clone();
        wrong.current_sql_basis = BusyBasis::State;
        assert!(!wrong.matches_pre(&expected, &pre));
        wrong = proof.clone();
        wrong.current_turn_id = "new".into();
        wrong.current_sql_ordinal = 2;
        assert!(wrong.validated_terminal(&expected, &pre).is_none());
        let mut wrong_expected = expected.clone();
        wrong_expected.state.file_id.index = 99;
        assert!(!pre.eligible(&wrong_expected, "target"));
        let mut wrong_pre = pre.clone();
        wrong_pre.watermark.prefix_sha256 = "b".repeat(64);
        assert!(!proof.matches_pre(&expected, &wrong_pre));
        let mut malformed = serde_json::to_value(&proof).unwrap();
        malformed.as_object_mut().unwrap().remove("terminal_end");
        assert!(serde_json::from_value::<StopProof>(malformed).is_err());
        let old = serde_json::value::to_raw_value(&BusyResult {
            state: BusyState::Idle,
            basis: BusyBasis::History,
        })
        .unwrap();
        assert!(parse_operation_result(ReaderOp::ReadStopProofA, &old, thread).is_err());
        let id = "0123456789abcdef0123456789abcdef";
        let mut frame = serde_json::json!({"v":1,"id":id,"op":"ReadStopProofA","thread_id":thread,"args":{"expected":expected,"pre":pre}});
        assert!(parse_request_frame(&serde_json::to_vec(&frame).unwrap()).is_ok());
        frame["v"] = serde_json::json!(0);
        assert!(parse_request_frame(&serde_json::to_vec(&frame).unwrap()).is_err());
        frame["v"] = serde_json::json!(1);
        frame["id"] = serde_json::json!("bad");
        assert!(parse_request_frame(&serde_json::to_vec(&frame).unwrap()).is_err());
    }
}
