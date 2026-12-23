//! 普通 Windows debug 的**逐能力准入纯策略**（计划 Task 3）。
//!
//! 与 M1 / 专用的边界（红线）：
//! * **不**读 M1 的 `(package_full_name, cli_version, cli_sha256)` 钉定白名单——
//!   版本号与制品摘要不作普通授权键（R1）。本文件**不得**出现任何
//!   M1 钉值常量的路径引用（有测试锁定该约束）。
//! * **不**改动 `codex_native_queue.rs` 的 `verified_cli` / `pin_matches`。
//! * 普通写能力由本模块单入口 [`evaluate_one`] 逐项判定。
//!
//! # 四档证据（按依赖合取）
//!
//! 1. **规则**：本文件的允许操作 / 形态 / 解析边界（[`CONTRACT_RULE_VERSION`]）；
//! 2. **观测**：[`ObservedFacts`]（本次只读探测的身份、argv、存储、正式记录契约）；
//! 3. **语义**：[`SemanticEvidence`]（本地已审核的真实受理与消费记录）；
//! 4. **运行态**：[`RuntimeFacts`]（当次卡、空闲、水位）。
//!
//! 前两档**不能**替代第三档；任何静态档都不能替代第四档。缺哪一档只拒对应操作。
//!
//! # 语义复用键 F（`tuvis-ordinary-queue-contract/v1:` + 规范 JSON）
//!
//! 输入只有 `{"argv":…,"formal":…,"storage":…}` 三项规范化契约。**不含**版本号、
//! 制品摘要、安装位置、文件身份、线程、正文、水位、时间与行数。
//! 分项摘要 = `SHA-256(规范 JSON 本体)`（**无**领域串）。

use serde::{Deserialize, Serialize};

/// 规则代际 / 契约格式号：改解析边界、允许操作或证据字段含义时 **+1**。
pub(crate) const CONTRACT_RULE_VERSION: u32 = 1;

/// 语义复用键 F 的领域串（固定；变更即 F 全变）。
const FINGERPRINT_DOMAIN: &str = "tuvis-ordinary-queue-contract/v1:";

/// 官方 Codex App 的**包族名**（稳定身份，不是版本号）。
///
/// 与 M1 的同名钉值同值，但这里独立声明：包族是**身份**，版本与制品摘要才是
/// M1 的钉定授权键（R1：后两者不作普通授权键）。本文件不得出现 M1 钉值常量的
/// 路径引用（有测试锁定该约束）。
pub(crate) const OFFICIAL_PACKAGE_FAMILY: &str = "OpenAI.Codex_2p2nqsd0c76g0";

/// macOS 官方 Codex App 的稳定宿主身份（CFBundleIdentifier + Apple TeamIdentifier）。
/// 禁止硬编码 `Codex.app` 或 `ChatGPT.app` 路径名。
#[allow(dead_code)]
pub(crate) const OFFICIAL_MACOS_BUNDLE_ID: &str = "com.openai.codex";
#[allow(dead_code)]
pub(crate) const OFFICIAL_MACOS_TEAM_ID: &str = "2DC432GLL2";

/// 当前平台的官方宿主稳定身份（Windows = 包族名；macOS = CFBundleIdentifier）。
pub(crate) fn is_official_host_family(family: &str) -> bool {
    #[cfg(windows)]
    {
        family == OFFICIAL_PACKAGE_FAMILY
    }
    #[cfg(target_os = "macos")]
    {
        family == OFFICIAL_MACOS_BUNDLE_ID
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = family;
        false
    }
}

/// 同包 CLI 对象的**文件身份戳**（卷序列号 + 文件索引 + 长度 + 最后写入时间）。
///
/// 由已打开句柄的元数据取得（与 `GetFileInformationByHandle` 同源），只用于
/// 「是不是同一个对象」的临发复核与探测缓存键，**不是**授权键。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CliObjectStamp {
    pub volume_serial: u32,
    pub file_index: u64,
    pub len: u64,
    pub modified: u64,
}

/// 能力门批准的同包 CLI 对象：最终路径 + 身份戳 + 从持有句柄读出的摘要。
///
/// 它由单趟采集在「官方包族 + 安装根 + 受控打开」全部成立时产出，随快照冻结，
/// 一路带到唯一执行边界；执行前按身份戳复核「仍是批准时的那个对象」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ApprovedCli {
    pub path: std::path::PathBuf,
    pub stamp: CliObjectStamp,
    pub sha256: String,
}

/// 普通能力清单（稳定词；持久化 / HTTP / 诊断共用单点）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OrdinaryCapability {
    OfficialHostCli,
    QueueArgv,
    QueueStorage,
    FormalRecords,
    IdleWatermark,
    EnqueueLoadedIdleText,
}

impl OrdinaryCapability {
    /// 全部能力（稳定顺序 = 声明顺序）。
    pub(crate) const ALL: [Self; 6] = [
        Self::OfficialHostCli,
        Self::QueueArgv,
        Self::QueueStorage,
        Self::FormalRecords,
        Self::IdleWatermark,
        Self::EnqueueLoadedIdleText,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::OfficialHostCli => "official_host_cli",
            Self::QueueArgv => "queue_argv",
            Self::QueueStorage => "queue_storage",
            Self::FormalRecords => "formal_records",
            Self::IdleWatermark => "idle_watermark",
            Self::EnqueueLoadedIdleText => "enqueue_loaded_idle_text",
        }
    }
}

/// 稳定主拒绝码：按计划保留普通资格主码 `nq_package_cli_unverified`，
/// 写侧只以 `diagnosticCode=write_evidence_pending` 区分（不新增主码）。
pub(crate) const ORDINARY_WRITE_EVIDENCE_PENDING: &str =
    crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED;

/// 某能力的判定结论（四字段：能力键 + 通过 + 主码 + 细码）。
///
/// 只 `Serialize`（不 `Deserialize`）：码是编译期常量 `&'static str`，
/// 反序列化无意义且会把静态生命周期带进 `Deserialize` 边界。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CapabilityConclusion {
    pub capability: OrdinaryCapability,
    /// 本项是否通过。
    pub allowed: bool,
    /// 首个实际失败项的主码（通过时 `None`）。
    pub reason_code: Option<&'static str>,
    /// 细码（仅诊断；通过时 `None`）。
    pub diagnostic_code: Option<&'static str>,
}

impl CapabilityConclusion {
    fn allow(capability: OrdinaryCapability) -> Self {
        Self {
            capability,
            allowed: true,
            reason_code: None,
            diagnostic_code: None,
        }
    }

    fn deny(
        capability: OrdinaryCapability,
        reason_code: &'static str,
        diagnostic_code: &'static str,
    ) -> Self {
        Self {
            capability,
            allowed: false,
            reason_code: Some(reason_code),
            diagnostic_code: Some(diagnostic_code),
        }
    }
}

/// 一次写能力准入的**真实观测快照**（Task 3 B1）。
///
/// 与 [`CapabilityReport`] 的差别：Report 只表达「本次评估的结论」，Snapshot 把
/// **本次真实观测到的事实**冻结下来，供 GET 签票保存、POST 在单飞锁内重观测后
/// 逐项比对。它**不得**由规则侧常量拼装——那样 F 永远不变，冻结比对形同虚设。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OrdinaryCapabilitySnapshot {
    /// 本次**真实观测**三项契约算出的 F。
    pub fingerprint: String,
    pub argv_hash: String,
    pub storage_hash: String,
    pub formal_hash: String,
    /// 规则代际（[`CONTRACT_RULE_VERSION`]）。
    pub rule_version: u32,
    /// 本次实测宿主代际。
    pub host_generation: String,
    /// 本次实测包版本段。
    pub package_version: String,
    /// 本次实测 CLI 版本。
    pub cli_version: String,
    /// 本次实测同包 CLI 摘要（对象身份）。
    pub cli_sha256: String,
    /// 能力门批准的同包 CLI 对象（路径 + 身份戳 + 摘要）。
    ///
    /// POST 临发逐项复核它；执行边界只接收这个对象的路径，并在执行前按身份戳
    /// 复核对象未漂移。
    pub approved_cli: ApprovedCli,
    /// 本次登记证据的 F（无证据 = `None`）。
    pub evidence_fingerprint: Option<String>,
    /// 探测代际（每次观测递增；过期/迟到结果据此丢弃）。
    pub probe_generation: u64,
}

impl OrdinaryCapabilitySnapshot {
    /// 两份快照是否指向**同一份事实**（POST 临发复核的逐项比对）。
    ///
    /// 比较 F / 规则代际 / 宿主代际 / CLI 对象身份 / 证据 F；
    /// `probe_generation` **不参与**（它每次递增，只用于迟到丢弃）。
    pub(crate) fn same_facts_as(&self, other: &Self) -> bool {
        self.fingerprint == other.fingerprint
            && self.rule_version == other.rule_version
            && self.host_generation == other.host_generation
            && self.cli_sha256 == other.cli_sha256
            && self.approved_cli == other.approved_cli
            && self.evidence_fingerprint == other.evidence_fingerprint
    }
}

/// 一次评估的完整报告（六项能力 + 本次 F + 分项摘要）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CapabilityReport {
    /// 本次规范化契约算出的 F（三项契约任一缺失时为 `None`）。
    pub fingerprint: Option<String>,
    pub argv_hash: Option<String>,
    pub storage_hash: Option<String>,
    pub formal_hash: Option<String>,
    /// 六项结论（稳定顺序）。
    pub conclusions: Vec<CapabilityConclusion>,
}

impl CapabilityReport {
    /// 取某能力结论（六项恒覆盖）。
    pub(crate) fn get(&self, capability: OrdinaryCapability) -> Option<&CapabilityConclusion> {
        self.conclusions
            .iter()
            .find(|conclusion| conclusion.capability == capability)
    }

    /// 写能力是否可用（GET 签票 / POST 派发的唯一写侧判据）。
    pub(crate) fn write_allowed(&self) -> bool {
        self.get(OrdinaryCapability::EnqueueLoadedIdleText)
            .is_some_and(|conclusion| conclusion.allowed)
    }
}

// ============================================================
// 三项规范化契约（进入 F 的全部内容）
// ============================================================

/// argv 契约（只保留被消费的参数语义）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ArgvContract {
    pub subcommand: String,
    /// **已消费**的参数形状（可含必需与非必需；`required` 表达必填性）。
    pub required_params: Vec<ArgvParam>,
    /// 拒收名单（不得进入已消费形状）。
    pub forbidden_params: Vec<String>,
}

/// 一个已消费的参数形状。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ArgvParam {
    pub name: String,
    pub value_name: String,
    pub required: bool,
    pub semantic: String,
}

/// queue 存储契约。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct StorageContract {
    pub migrations: Vec<StorageMigration>,
    pub tables: Vec<StorageTable>,
}

/// 一条成功迁移。
///
/// `checksum` 为 `None` 时**省略键**（`skip_serializing_if`）——它进 F，所以
/// 省略与 `null` 是两种不同事实，必须固定一种。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct StorageMigration {
    pub version: i64,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub checksum: Option<String>,
}

/// 一张表的结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct StorageTable {
    pub name: String,
    pub columns: Vec<StorageColumn>,
}

/// 一列（列序即 DDL 列序，参与 F）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct StorageColumn {
    pub name: String,
    /// 声明类型的列名在 JSON 里是 `type`（与 SQLite 术语对齐）。
    #[serde(rename = "type")]
    pub column_type: String,
    pub not_null: bool,
    pub primary_key: bool,
    /// 默认值原文（无默认 ⇒ `None`，序列化时**省略键**）。
    ///
    /// 省略而非 `null`：黄金向量的规范形状不含该键，真实库的默认值变化必须进 F。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub default_value: Option<String>,
    /// 复合主键中的**序号**（`PRAGMA table_info.pk`，非主键 ⇒ `None` 省略键）。
    ///
    /// 单靠 `primary_key: bool` 会把 `(a,b)` 与 `(b,a)` 压成同一形状。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub primary_key_order: Option<i64>,
}

/// 正式记录读契约。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct FormalContract {
    pub state_columns: Vec<String>,
    pub history_columns: Vec<String>,
    pub rollout_event_shapes: Vec<String>,
    pub source_allowlist: Vec<String>,
    pub originators: Vec<String>,
    pub user_record_rule: String,
    pub completion_rule: String,
    pub parser_rule_version: u32,
}

// ============================================================
// 观测事实 / 运行事实 / 语义证据
// ============================================================

/// 官方宿主观测（**不带**版本白名单含义；`cli_version`/`cli_sha256` 仅诊断）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct HostFacts {
    pub unique_host: bool,
    pub package_full_name: Option<String>,
    pub package_family_name: Option<String>,
    pub cli_in_package: bool,
    pub cli_identity_proven: bool,
    /// 官方宿主存活，且 **Appx 包族 + 安装根文件身份**已核验。
    ///
    /// 名实一致：这里**没有**做 PE `WinVerifyTrust` 代码签名校验，字段名不得
    /// 虚称「已验签」。
    pub host_alive_and_appx_verified: bool,
    pub cli_version: Option<String>,
    pub cli_sha256: Option<String>,
}

/// 本次只读观测到的全部事实（`None` = 该项未取证 / 不可证）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ObservedFacts {
    pub host: HostFacts,
    pub argv: Option<ArgvContract>,
    pub storage: Option<StorageContract>,
    pub formal: Option<FormalContract>,
    pub runtime: RuntimeFacts,
}

/// 当次运行事实（第四档）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct RuntimeFacts {
    pub idle: bool,
    pub watermark_complete: bool,
}

/// 一条本地已审核的真实语义证据（第三档；只存事实与摘要）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct SemanticEvidence {
    pub operation: String,
    pub fingerprint: String,
    pub argv_hash: Option<String>,
    pub storage_hash: Option<String>,
    pub formal_hash: Option<String>,
    pub revoked: bool,
    pub rule_version: u32,
}

impl SemanticEvidence {
    /// 是否可作为**本操作**的写资格证据：未撤销、同规则代际、操作匹配、非空指纹。
    fn applicable_to_write(&self) -> bool {
        self.operation == OrdinaryCapability::EnqueueLoadedIdleText.as_str()
            && !self.revoked
            && self.rule_version == CONTRACT_RULE_VERSION
            && !self.fingerprint.is_empty()
    }
}

// ============================================================
// 规范 JSON 与指纹
// ============================================================

/// 规范 JSON：键**字典序**、无多余空白、只允许整数/字符串/布尔/数组/对象。
///
/// **拒绝**浮点、`null` 值与重复键（含任意嵌套层级）。
#[allow(dead_code)]
pub(crate) fn canonical_json(raw: &str) -> Result<String, CanonicalJsonError> {
    reject_duplicate_keys(raw)?;
    let value: serde_json::Value = serde_json::from_str(raw)
        .map_err(|error| CanonicalJsonError::Invalid(error.to_string()))?;
    canonicalize_value(&value)
}

/// 规范 JSON 的拒绝类别（`Display` 只给稳定短码，不回显输入）。
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CanonicalJsonError {
    Invalid(String),
    DuplicateKey(String),
    FloatNotAllowed,
    NullNotAllowed,
    Encode(String),
}

impl std::fmt::Display for CanonicalJsonError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) => write!(formatter, "invalid_json: {reason}"),
            Self::DuplicateKey(key) => write!(formatter, "duplicate_key: {key}"),
            Self::FloatNotAllowed => write!(formatter, "float_not_allowed"),
            Self::NullNotAllowed => write!(formatter, "null_not_allowed"),
            Self::Encode(reason) => write!(formatter, "encode: {reason}"),
        }
    }
}

impl std::error::Error for CanonicalJsonError {}

fn canonicalize_value(value: &serde_json::Value) -> Result<String, CanonicalJsonError> {
    use serde_json::Value;
    match value {
        Value::Null => Err(CanonicalJsonError::NullNotAllowed),
        Value::Bool(flag) => Ok(flag.to_string()),
        Value::Number(number) => number
            .as_i64()
            .map(|int| int.to_string())
            .or_else(|| number.as_u64().map(|uint| uint.to_string()))
            .ok_or(CanonicalJsonError::FloatNotAllowed),
        Value::String(text) => serde_json::to_string(text)
            .map_err(|error| CanonicalJsonError::Encode(error.to_string())),
        Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(canonicalize_value(item)?);
            }
            Ok(format!("[{}]", parts.join(",")))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut parts = Vec::with_capacity(keys.len());
            for key in keys {
                let encoded = serde_json::to_string(key)
                    .map_err(|error| CanonicalJsonError::Encode(error.to_string()))?;
                parts.push(format!("{encoded}:{}", canonicalize_value(&map[key])?));
            }
            Ok(format!("{{{}}}", parts.join(",")))
        }
    }
}

/// 拒绝重复键（任意嵌套对象层级）：原文层扫描，不依赖 serde 的后者覆盖行为。
#[allow(dead_code)]
fn reject_duplicate_keys(raw: &str) -> Result<(), CanonicalJsonError> {
    struct Frame {
        keys: std::collections::BTreeSet<String>,
        is_object: bool,
    }
    let mut frames: Vec<Frame> = Vec::new();
    let mut chars = raw.chars().peekable();
    let mut pending_string: Option<String> = None;

    while let Some(ch) = chars.next() {
        match ch {
            '{' => frames.push(Frame {
                keys: Default::default(),
                is_object: true,
            }),
            '[' => frames.push(Frame {
                keys: Default::default(),
                is_object: false,
            }),
            '}' | ']' => {
                frames.pop();
                pending_string = None;
            }
            '"' => {
                let mut text = String::new();
                while let Some(next) = chars.next() {
                    match next {
                        '\\' => {
                            if let Some(escaped) = chars.next() {
                                text.push(escaped);
                            }
                        }
                        '"' => break,
                        other => text.push(other),
                    }
                }
                pending_string = Some(text);
            }
            ':' => {
                if let Some(frame) = frames.last_mut() {
                    if frame.is_object {
                        if let Some(key) = pending_string.take() {
                            if !frame.keys.insert(key.clone()) {
                                return Err(CanonicalJsonError::DuplicateKey(key));
                            }
                        }
                    }
                }
            }
            ',' => pending_string = None,
            _ => {}
        }
    }
    Ok(())
}

fn hash_hex(input: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(input);
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 分项摘要：`SHA-256(规范 JSON 本体)`（**无**领域串）。
fn section_hash<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value)
        .ok()
        .and_then(|value| canonicalize_value(&value).ok())
    {
        Some(canonical) => hash_hex(canonical.as_bytes()),
        None => String::new(),
    }
}

/// argv 分项摘要。
pub(crate) fn argv_contract_hash(contract: &ArgvContract) -> String {
    section_hash(contract)
}

/// storage 分项摘要。
pub(crate) fn storage_contract_hash(contract: &StorageContract) -> String {
    section_hash(contract)
}

/// formal 分项摘要。
pub(crate) fn formal_contract_hash(contract: &FormalContract) -> String {
    section_hash(contract)
}

/// 三项契约的整体 F：`SHA-256(领域串 || 规范 JSON{"argv","formal","storage"})`。
///
/// **不含** `ruleVersion`（规则代际由证据行的 `rule_version` 单独约束）。
pub(crate) fn contract_fingerprint(
    argv: &ArgvContract,
    storage: &StorageContract,
    formal: &FormalContract,
) -> String {
    let combined = serde_json::json!({
        "argv": argv,
        "storage": storage,
        "formal": formal,
    });
    let canonical = canonicalize_value(&combined).unwrap_or_default();
    let mut input = String::from(FINGERPRINT_DOMAIN);
    input.push_str(&canonical);
    hash_hex(input.as_bytes())
}

// ============================================================
// 单入口判定
// ============================================================

/// 分项摘要是否与**本次证据**一致（无证据 ⇒ 不参与判定）。
///
/// argv 形状问题（`None` = 只允许已消费形状）：
/// * 固定子命令 `queue`；
/// * `--thread` 与 `--message` 各出现**恰好一次**且**必需**；
/// * 无其它被消费参数；
/// * 禁止参数不得进入已消费形状。
fn argv_contract_problem(contract: &ArgvContract) -> Option<&'static str> {
    if contract.subcommand != "queue" {
        return Some("subcommand_not_queue");
    }
    let consumed: Vec<&ArgvParam> = contract.required_params.iter().collect();
    for param in &consumed {
        if contract
            .forbidden_params
            .iter()
            .any(|flag| flag == &param.name)
        {
            return Some("forbidden_param_consumed");
        }
    }
    let count_named = |name: &str| {
        consumed
            .iter()
            .filter(|param| param.name == name && param.required)
            .count()
    };
    if count_named("--thread") != 1 {
        return Some("thread_param_shape");
    }
    if count_named("--message") != 1 {
        return Some("message_param_shape");
    }
    if consumed.len() != 2 {
        return Some("extra_consumed_params");
    }
    None
}

/// **普通形态的唯一判定入口**（GET / offer / POST / 临发复核共用同一结论）。
///
/// 纯函数：不 spawn、不读写文件/DB/网络。
pub(crate) fn evaluate_one(
    capability: OrdinaryCapability,
    facts: &ObservedFacts,
    evidence: Option<&SemanticEvidence>,
) -> CapabilityConclusion {
    use OrdinaryCapability as Cap;

    match capability {
        Cap::OfficialHostCli => {
            let host = &facts.host;
            if !host.unique_host || !host.host_alive_and_appx_verified {
                return CapabilityConclusion::deny(
                    capability,
                    crate::remote::codex_native_queue::NQ_OFFICIAL_HOST_MISSING,
                    "probe_unavailable",
                );
            }
            // 包族/Bundle ID 必须**逐字等于**当前平台官方身份；包全名只需可读
            // （版本不作授权键），实际安装根与 CLI 归属由下一项判。
            if !host
                .package_family_name
                .as_deref()
                .is_some_and(is_official_host_family)
                || host.package_full_name.is_none()
            {
                return CapabilityConclusion::deny(
                    capability,
                    crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED,
                    "package_family_mismatch",
                );
            }
            if !host.cli_in_package || !host.cli_identity_proven {
                return CapabilityConclusion::deny(
                    capability,
                    crate::remote::codex_native_queue::NQ_CLI_NOT_IN_PACKAGE,
                    "cli_outside_package",
                );
            }
            CapabilityConclusion::allow(capability)
        }
        Cap::QueueArgv => {
            let Some(argv) = facts.argv.as_ref() else {
                return CapabilityConclusion::deny(
                    capability,
                    crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED,
                    "argv_contract_missing",
                );
            };
            // 只读/契约能力只按**当前观测**判定：证据里存的是旧 F（契约演进前
            // 登记）不应把「当前观测本身合法」的契约判坏。写能力另有「当前 F 命中
            // 有效证据」的独立校验（见 `EnqueueLoadedIdleText`）。
            if argv_contract_problem(argv).is_some() {
                return CapabilityConclusion::deny(
                    capability,
                    crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED,
                    "argv_contract_missing",
                );
            }
            CapabilityConclusion::allow(capability)
        }
        // 只读/契约能力只按**当前观测**判定（不受历史 F 影响；见 `QueueArgv` 说明）。
        Cap::QueueStorage => match facts.storage.as_ref() {
            Some(_) => CapabilityConclusion::allow(capability),
            None => CapabilityConclusion::deny(
                capability,
                crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED,
                "queue_storage_changed",
            ),
        },
        // 只读/契约能力只按**当前观测**判定（不受历史 F 影响；见 `QueueArgv` 说明）。
        Cap::FormalRecords => match facts.formal.as_ref() {
            Some(_) => CapabilityConclusion::allow(capability),
            None => CapabilityConclusion::deny(
                capability,
                crate::remote::codex_native_queue::NQ_FORMAL_HISTORY_UNAVAILABLE,
                "formal_records_changed",
            ),
        },
        Cap::IdleWatermark => {
            if !facts.runtime.idle {
                return CapabilityConclusion::deny(
                    capability,
                    crate::remote::codex_native_queue::NQ_THREAD_BUSY,
                    "probe_unavailable",
                );
            }
            if !facts.runtime.watermark_complete {
                return CapabilityConclusion::deny(
                    capability,
                    crate::remote::codex_native_queue::NQ_FORMAL_HISTORY_UNAVAILABLE,
                    "formal_records_changed",
                );
            }
            CapabilityConclusion::allow(capability)
        }
        Cap::EnqueueLoadedIdleText => {
            // 写侧 = 五个前置能力全过 + 第三档语义证据与本次 F 匹配。
            for prerequisite in [
                Cap::OfficialHostCli,
                Cap::QueueArgv,
                Cap::QueueStorage,
                Cap::FormalRecords,
                Cap::IdleWatermark,
            ] {
                let conclusion = evaluate_one(prerequisite, facts, evidence);
                if !conclusion.allowed {
                    // 保留本能力的键（结论归属写能力，不冒用前置项）。
                    return CapabilityConclusion {
                        capability,
                        allowed: false,
                        reason_code: conclusion.reason_code,
                        diagnostic_code: conclusion.diagnostic_code,
                    };
                }
            }
            let (Some(argv), Some(storage), Some(formal)) = (
                facts.argv.as_ref(),
                facts.storage.as_ref(),
                facts.formal.as_ref(),
            ) else {
                return CapabilityConclusion::deny(
                    capability,
                    ORDINARY_WRITE_EVIDENCE_PENDING,
                    "probe_in_flight",
                );
            };
            let current = contract_fingerprint(argv, storage, formal);
            let Some(evidence) = evidence else {
                return CapabilityConclusion::deny(
                    capability,
                    ORDINARY_WRITE_EVIDENCE_PENDING,
                    "write_evidence_pending",
                );
            };
            if evidence.revoked {
                return CapabilityConclusion::deny(
                    capability,
                    ORDINARY_WRITE_EVIDENCE_PENDING,
                    "evidence_revoked",
                );
            }
            // 跨操作借用 / 规则代际不符 / 空指纹：一律按待取证处理。
            if !evidence.applicable_to_write() {
                return CapabilityConclusion::deny(
                    capability,
                    ORDINARY_WRITE_EVIDENCE_PENDING,
                    "write_evidence_pending",
                );
            }
            if evidence.fingerprint != current {
                // 契约已变（F 不同）⇒ 旧证据不适用。
                return CapabilityConclusion::deny(
                    capability,
                    ORDINARY_WRITE_EVIDENCE_PENDING,
                    "write_evidence_pending",
                );
            }
            CapabilityConclusion::allow(capability)
        }
    }
}

/// 探测代际计数器（每次**真实观测**递增；迟到/过期结果据此丢弃）。
static PROBE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 取下一个探测代际（严格递增，永不为 0）。
pub(crate) fn next_probe_generation() -> u64 {
    PROBE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

/// 由**本次真实观测**算契约 F（不构造完整快照；供证据按 F 检索用）。
///
/// 三项契约任一缺失 ⇒ `None`（与 [`snapshot_from_observed`] 同口径）。
pub(crate) fn snapshot_fingerprint_of(facts: &ObservedFacts) -> Option<String> {
    let argv = facts.argv.as_ref()?;
    let storage = facts.storage.as_ref()?;
    let formal = facts.formal.as_ref()?;
    Some(contract_fingerprint(argv, storage, formal))
}

/// 由**本次真实观测**构造写能力快照（Task 3 B1）。
///
/// 纪律：三项契约必须来自 `facts`（观测结果），**不得**回落到
/// `canonical_*_contract()` 规则常量——否则 F 恒定，冻结比对失效。
/// 任一契约/宿主字段不可证 ⇒ `None`（调用方据此拒绝签票）。
pub(crate) fn snapshot_from_observed(
    facts: &ObservedFacts,
    host_generation: &str,
    package_version: &str,
    cli_version: &str,
    approved_cli: &ApprovedCli,
    evidence: Option<&SemanticEvidence>,
) -> Option<OrdinaryCapabilitySnapshot> {
    let argv = facts.argv.as_ref()?;
    let storage = facts.storage.as_ref()?;
    let formal = facts.formal.as_ref()?;
    let cli_sha256 = facts.host.cli_sha256.clone()?;
    // 快照里的已批准对象必须就是本次观测到的那份（同摘要），不得由调用方另造。
    if approved_cli.sha256 != cli_sha256 || approved_cli.path.as_os_str().is_empty() {
        return None;
    }
    Some(OrdinaryCapabilitySnapshot {
        fingerprint: contract_fingerprint(argv, storage, formal),
        argv_hash: argv_contract_hash(argv),
        storage_hash: storage_contract_hash(storage),
        formal_hash: formal_contract_hash(formal),
        rule_version: CONTRACT_RULE_VERSION,
        host_generation: host_generation.to_string(),
        package_version: package_version.to_string(),
        cli_version: cli_version.to_string(),
        cli_sha256,
        approved_cli: approved_cli.clone(),
        evidence_fingerprint: evidence.map(|item| item.fingerprint.clone()),
        probe_generation: next_probe_generation(),
    })
}

/// 全能力判定（稳定顺序；与 [`evaluate_one`] 逐项一致）。
pub(crate) fn evaluate_all(
    facts: &ObservedFacts,
    evidence: Option<&SemanticEvidence>,
) -> CapabilityReport {
    let fingerprint = match (
        facts.argv.as_ref(),
        facts.storage.as_ref(),
        facts.formal.as_ref(),
    ) {
        (Some(argv), Some(storage), Some(formal)) => {
            Some(contract_fingerprint(argv, storage, formal))
        }
        _ => None,
    };
    CapabilityReport {
        fingerprint,
        argv_hash: facts.argv.as_ref().map(argv_contract_hash),
        storage_hash: facts.storage.as_ref().map(storage_contract_hash),
        formal_hash: facts.formal.as_ref().map(formal_contract_hash),
        conclusions: OrdinaryCapability::ALL
            .iter()
            .map(|capability| evaluate_one(*capability, facts, evidence))
            .collect(),
    }
}
