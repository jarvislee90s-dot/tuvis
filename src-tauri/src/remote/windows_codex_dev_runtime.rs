//! Windows Codex Native Dev 专用运行策略（M2 Task 5 · 纯逻辑批次）。
//!
//! 职责边界（本批只做可独立验证的纯逻辑，不做启动接线）：
//! 1. profile v1 的严格解析（字段白名单 / 长度上限 / 版本强校验 / `listenIp` 白名单 /
//!    小写 UUID 校验）与三态分流（`Absent` / `Disabled` / `Declared`；格式错是 `Err`，
//!    绝不折成 `Absent`）；
//! 2. 固定运行根（`%LOCALAPPDATA%\Tuvis\CodexNativeDev\runtime`）、固定端口 `19431`、
//!    专用 Cookie 名与批准文件路径；
//! 3. `ScopedDevPolicy`（必须由启动守卫的 permit 证明构造）与 `WindowsCodexDevRuntime`
//!    骨架；
//! 4. 专用 router 的结构性关闭判据（允许表 vs 必须关闭表）与 router/listener 签名骨架
//!    （本批返回 [`DevRuntimeError::NotWired`]；真实装配由接线批次完成）。
//!
//! **编译形态说明**：本文件刻意不引用 `crate::` / `super::` 项。`remote/mod.rs` 的
//! 模块声明由编排代理统一添加；在声明就位前，集成测试以路径级挂载（`#[path]`）编译
//! 同一文件取得 RED/GREEN，不阻塞模块注册进度（设计 §6 步骤 0 允许该做法）。
//!
//! **关键纪律**（设计 §5）：
//! - profile 只在本 Windows 用户的 `%LOCALAPPDATA%` 下派生，不跟随当前目录、不提交
//!   仓库、不从请求/header/任意环境开关获取；
//! - profile 本身不是许可：`enabled:true` 但任何核验失败都是「已声明的失败」；
//! - 端口固定 19431，不接受 9420（日用）/ 19430（M1 候选）/ 0（自动选端口）；
//! - Cookie 名 `mam_nq_dev_device` 仅同源专用 `/m`（端口不隔离 Cookie 名）；
//! - 专用策略/运行时不得翻转普通 `candidate_enabled()`，不写 `remote::STATE`。

use std::ffi::OsStr;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::de::{MapAccess, Visitor};
use serde::Deserialize;
use serde_json::Value;

// ============================================================
// 固定契约常量（全部来自设计 §5，集中在此避免多处字面量漂移）
// ============================================================

/// profile 只接受 v1；其它版本（含 `"1"`、`1.0`）一律拒绝。
pub const PROFILE_SCHEMA_VERSION: u32 = 1;
/// profile 文件最大字节数（严格限长；超限在解析前即拒绝）。
pub const PROFILE_MAX_BYTES: usize = 4096;
/// 专用 listener 固定端口（不接受 9420 / 19430 / 0 等任何替代）。
pub const FIXED_LISTEN_PORT: u16 = 19431;
/// 明确禁止出现在专用监听上的端口：日用 9420、M1 候选 19430、自动端口 0。
pub const FORBIDDEN_LISTEN_PORTS: [u16; 3] = [0, 9420, 19430];
/// profile 文件名（所在目录由 `%LOCALAPPDATA%` 固定派生）。
pub const PROFILE_FILE_NAME: &str = "profile.json";
/// `%LOCALAPPDATA%` 下的固定父目录。
pub const DEV_ROOT_PARENT_NAME: &str = "Tuvis";
/// `%LOCALAPPDATA%\Tuvis` 下的固定专用目录。
pub const DEV_ROOT_DIR_NAME: &str = "CodexNativeDev";
/// 专用运行根目录名（固定派生自专用目录）。
pub const RUNTIME_DIR_NAME: &str = "runtime";
/// 专用状态目录名（与普通实例同形，但根不同）。
pub const STATE_DIR_NAME: &str = ".tuvis";
/// 专用库文件名（root/DB identity 的根身份面；实际打开由启动守卫接线）。
pub const DB_FILE_NAME: &str = "tuvis.db";
/// 专用批准文件（放在 `runtime/.tuvis/` 下，由守卫核验重解析/所有权/换根）。
pub const APPROVED_DEVICE_FILE_NAME: &str = "codex-native-dev-approved-device";
/// 专用设备 Cookie 名：不接受日用 `mam_device` 或 M1 `mam_nq_candidate_device`。
pub const DEVICE_COOKIE_NAME: &str = "mam_nq_dev_device";
/// 专用 API nest 前缀（与普通 router 同形，但只挂最小面）。
pub const DEV_API_PREFIX: &str = "/m/api/v1/";
/// 专用 `/m` 允许的顶层静态文件（移动端 manifest 与安装图标）。
pub const DEV_ALLOWED_STATIC_FILES: [&str; 2] = ["/m/manifest.json", "/m/icon-mobile.png"];
/// 专用 `/m` 允许的构建资产前缀（路径按安全字符白名单与扩展名白名单校验）。
pub const DEV_ASSET_PREFIX: &str = "/m/assets/";

// ============================================================
// Profile 模型与严格解析
// ============================================================

/// v1 profile 的精确形状：恰好四个字段，不允许任何扩展。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub version: u32,
    pub enabled: bool,
    pub listen_ip: Ipv4Addr,
    pub thread_id: String,
}

const PROFILE_FIELDS: [&str; 4] = ["version", "enabled", "listenIp", "threadId"];

/// profile 解析/核验的拒绝层（脚本只报步骤与 `code()`，不泄漏内容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileError {
    /// `%LOCALAPPDATA%` 缺失或为空（绝不回落当前目录）。
    LocalAppDataUnavailable,
    /// `%LOCALAPPDATA%` 不是绝对路径。
    BasePathNotAbsolute,
    /// profile 存在但不可读（存在性已知 ≠ 不存在）。
    FileUnreadable,
    /// 超过 [`PROFILE_MAX_BYTES`]。
    TooLarge,
    /// JSON 语法错误或尾随非法内容。
    MalformedJson,
    /// 顶层不是 JSON 对象。
    NotAnObject,
    /// 同一字段名出现多次（拒绝解析器差异）。
    DuplicateField,
    /// 白名单之外的字段。
    UnknownField(String),
    /// 缺必需字段。
    MissingField(&'static str),
    /// 字段类型不符（不做隐式转换）。
    WrongFieldType(&'static str),
    /// `version` 不是逐字整数 1。
    UnsupportedVersion,
    /// `listenIp` 不是本机回环或 RFC1918 私有 IPv4（含 0.0.0.0）。
    ListenIpNotAllowed,
    /// `listenIp` 是私有 LAN，但不是本机当前拥有的地址。
    ListenIpNotLocalOwned,
    /// `threadId` 不是单条小写 UUID（36 位、连字符位置固定、小写十六进制）。
    ThreadIdInvalid,
    /// profile 合法但 `enabled:false`：不能进入专用启动。
    ProfileNotEnabled,
    /// 显式入口已被请求，但 profile 真正不存在。
    ProfileRequestedButAbsent,
    /// 端口不是固定 19431。
    ForeignListenPort(u16),
    /// 本机批准缺失或与专用 scope 不对位。
    ApprovalMissing,
    /// 运行根不是隔离根（错所有权/换根/重解析/错库）。
    RuntimeRootNotIsolated,
    /// 固定端口无法成功预约（冲突不杀、不接管、不换端口）。
    ListenPortUnavailable,
    /// R6 Resolve/Verify 正式读者未通过。
    ReaderNotVerified,
    /// 编译装配不是完整的 `windows-codex-native-dev`。
    BuildNotAssembled,
    /// 启动许可（permit）携带的绑定事实与传入 profile/派生策略不一致。
    PermitBindingMismatch,
}

impl ProfileError {
    /// 稳定的非敏感拒绝码（脚本/日志只输出它，不输出配置内容或凭据）。
    pub fn code(&self) -> &'static str {
        match self {
            Self::LocalAppDataUnavailable => "codex_native_dev_profile_local_app_data_unavailable",
            Self::BasePathNotAbsolute => "codex_native_dev_profile_base_path_not_absolute",
            Self::FileUnreadable => "codex_native_dev_profile_unreadable",
            Self::TooLarge => "codex_native_dev_profile_too_large",
            Self::MalformedJson => "codex_native_dev_profile_malformed",
            Self::NotAnObject => "codex_native_dev_profile_not_object",
            Self::DuplicateField => "codex_native_dev_profile_duplicate_field",
            Self::UnknownField(_) => "codex_native_dev_profile_unknown_field",
            Self::MissingField(_) => "codex_native_dev_profile_missing_field",
            Self::WrongFieldType(_) => "codex_native_dev_profile_wrong_type",
            Self::UnsupportedVersion => "codex_native_dev_profile_unsupported_version",
            Self::ListenIpNotAllowed => "codex_native_dev_profile_listen_ip_invalid",
            Self::ListenIpNotLocalOwned => "codex_native_dev_profile_listen_ip_not_local",
            Self::ThreadIdInvalid => "codex_native_dev_profile_thread_invalid",
            Self::ProfileNotEnabled => "codex_native_dev_profile_not_enabled",
            Self::ProfileRequestedButAbsent => "codex_native_dev_profile_requested_but_absent",
            Self::ForeignListenPort(_) => "codex_native_dev_profile_foreign_port",
            Self::ApprovalMissing => "codex_native_dev_approval_missing",
            Self::RuntimeRootNotIsolated => "codex_native_dev_root_not_isolated",
            Self::ListenPortUnavailable => "codex_native_dev_port_unavailable",
            Self::ReaderNotVerified => "codex_native_dev_reader_not_verified",
            Self::BuildNotAssembled => "codex_native_dev_build_not_assembled",
            Self::PermitBindingMismatch => "codex_native_dev_permit_binding_mismatch",
        }
    }
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ProfileError {}

/// 严格解析 profile v1。
///
/// 顺序固定：长度上限 → JSON 语法/顶层形态 → 字段唯一性 → 字段白名单 → 逐字段类型与
/// 取值。任何一步失败都是 [`ProfileError`]，**不是**「没有 profile」。
pub fn parse_profile(bytes: &[u8]) -> Result<Profile, ProfileError> {
    if bytes.len() > PROFILE_MAX_BYTES {
        return Err(ProfileError::TooLarge);
    }
    // 顶层语法/形态先行：语法错误与「不是对象」要在字段检查之前分开。
    let shape: Value = serde_json::from_slice(bytes).map_err(|_| ProfileError::MalformedJson)?;
    if !shape.is_object() {
        return Err(ProfileError::NotAnObject);
    }
    // 字段名唯一性：serde_json 的 `Value` 对重复键静默保留最后一个，必须显式拒绝，
    // 避免解析器差异把两个同名配置读成同一份。
    let StrictObject(fields) = serde_json::from_slice(bytes).map_err(|error| {
        if error.to_string().starts_with(DUPLICATE_FIELD_MARKER) {
            ProfileError::DuplicateField
        } else {
            ProfileError::MalformedJson
        }
    })?;
    // 字段白名单：v1 恰好四个字段，任何扩展都拒绝（严格限字段）。
    for key in fields.keys() {
        if !PROFILE_FIELDS.contains(&key.as_str()) {
            return Err(ProfileError::UnknownField(key.clone()));
        }
    }
    let version = fields
        .get("version")
        .ok_or(ProfileError::MissingField("version"))?;
    if version.as_u64() != Some(u64::from(PROFILE_SCHEMA_VERSION)) {
        return Err(ProfileError::UnsupportedVersion);
    }
    let enabled = fields
        .get("enabled")
        .ok_or(ProfileError::MissingField("enabled"))?
        .as_bool()
        .ok_or(ProfileError::WrongFieldType("enabled"))?;
    let listen_ip = fields
        .get("listenIp")
        .ok_or(ProfileError::MissingField("listenIp"))?
        .as_str()
        .ok_or(ProfileError::WrongFieldType("listenIp"))?;
    let listen_ip = parse_listen_ip(listen_ip)?;
    let thread_id = fields
        .get("threadId")
        .ok_or(ProfileError::MissingField("threadId"))?
        .as_str()
        .ok_or(ProfileError::WrongFieldType("threadId"))?;
    if !is_lowercase_uuid(thread_id) {
        return Err(ProfileError::ThreadIdInvalid);
    }
    Ok(Profile {
        version: PROFILE_SCHEMA_VERSION,
        enabled,
        listen_ip,
        thread_id: thread_id.to_string(),
    })
}

/// 只接受本机回环或 RFC1918 私有 IPv4；`0.0.0.0`/公网/链路本地/CGNAT/组播一律拒绝。
fn parse_listen_ip(raw: &str) -> Result<Ipv4Addr, ProfileError> {
    let ip: Ipv4Addr = raw.parse().map_err(|_| ProfileError::ListenIpNotAllowed)?;
    ensure_listen_ip_allowed(ip)?;
    Ok(ip)
}

/// `listenIp` 的取值白名单（不依赖网卡枚举的部分）：拒绝 `0.0.0.0`、公网、链路本地、
/// CGNAT、组播/广播与任何非回环非 RFC1918 地址。
fn ensure_listen_ip_allowed(ip: Ipv4Addr) -> Result<(), ProfileError> {
    // 0.0.0.0 表示「所有接口」：手机侧无法分辨可信 LAN，也绕开主机所有权核验。
    if ip.is_unspecified() || !(ip.is_loopback() || ip.is_private()) {
        Err(ProfileError::ListenIpNotAllowed)
    } else {
        Ok(())
    }
}

/// 单条小写 UUID（36 位、连字符在 8/13/18/23、小写十六进制；不做 trim/大小写归一）。
fn is_lowercase_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(index, byte)| {
        let byte = *byte;
        if matches!(index, 8 | 13 | 18 | 23) {
            byte == b'-'
        } else {
            byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')
        }
    })
}

/// 拒绝重复字段名的严格 JSON 对象（`serde_json::Value` 对重复键会静默保留最后一个）。
struct StrictObject(std::collections::BTreeMap<String, Value>);

const DUPLICATE_FIELD_MARKER: &str = "tuvis-duplicate-field";

impl<'de> Deserialize<'de> for StrictObject {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StrictObjectVisitor;

        impl<'de> Visitor<'de> for StrictObjectVisitor {
            type Value = StrictObject;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("一个字段名唯一的 JSON 对象")
            }

            fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut fields = std::collections::BTreeMap::new();
                while let Some((key, value)) = access.next_entry::<String, Value>()? {
                    if fields.insert(key.clone(), value).is_some() {
                        return Err(<A::Error as serde::de::Error>::custom(format!(
                            "{DUPLICATE_FIELD_MARKER}:{key}"
                        )));
                    }
                }
                Ok(StrictObject(fields))
            }
        }

        deserializer.deserialize_map(StrictObjectVisitor)
    }
}

// ============================================================
// 读取源与三态分流
// ============================================================

/// profile 读取结果（三态判定的原始输入；「不可读」必须与「不存在」分开）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileRead {
    Missing,
    Unreadable,
    Bytes(Vec<u8>),
}

/// profile 读取窄端口（测试注入，生产实现见 [`FsProfileSource`]）。
pub trait ProfileSource {
    fn read(&self) -> ProfileRead;
}

/// 固定路径的文件读取源：只把 `NotFound` 当 Missing，其它错误（含目录/链接）都
/// 是 Unreadable；符号链接显式拒绝（重解析点由启动守卫按 Windows 属性再核一遍）。
#[derive(Debug, Clone)]
pub struct FsProfileSource {
    path: PathBuf,
}

impl FsProfileSource {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl ProfileSource for FsProfileSource {
    fn read(&self) -> ProfileRead {
        let metadata = match std::fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return ProfileRead::Missing;
            }
            Err(_) => return ProfileRead::Unreadable,
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() || !file_type.is_file() {
            return ProfileRead::Unreadable;
        }
        match std::fs::read(&self.path) {
            Ok(bytes) => ProfileRead::Bytes(bytes),
            Err(_) => ProfileRead::Unreadable,
        }
    }
}

/// 「本机当前拥有该 IPv4」的窄端口（生产 = 网卡枚举；测试 = 固定集合）。
pub trait LocalIpv4Ownership {
    fn is_locally_owned_ipv4(&self, ip: Ipv4Addr) -> bool;
}

/// 测试/注入用固定集合（回环判定不经过它：回环地址恒属本机）。
#[derive(Debug, Clone, Default)]
pub struct FixedLocalIpv4Ownership {
    pub addresses: Vec<Ipv4Addr>,
}

impl LocalIpv4Ownership for FixedLocalIpv4Ownership {
    fn is_locally_owned_ipv4(&self, ip: Ipv4Addr) -> bool {
        self.addresses.contains(&ip)
    }
}

/// 生产实现：枚举本机接口地址（sysinfo 的 Windows `GetAdaptersAddresses` 快照）。
///
/// 这是「本机拥有该 IPv4」的唯一生产判据：`listenIp` 必须是当前网卡上真实配置的
/// 私有 LAN 地址，而不是「看起来像内网」的任意字符串。回环地址在调用方短路，恒属
/// 本机。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemLocalIpv4Ownership;

impl LocalIpv4Ownership for SystemLocalIpv4Ownership {
    fn is_locally_owned_ipv4(&self, ip: Ipv4Addr) -> bool {
        if ip.is_loopback() {
            return true;
        }
        let networks = sysinfo::Networks::new_with_refreshed_list();
        networks.list().iter().any(|(_, data)| {
            data.ip_networks()
                .iter()
                .any(|network| network.addr == IpAddr::V4(ip))
        })
    }
}

/// profile 三态：默认入口的分流依据。格式错用 `Err` 表达，**没有**第四态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileState {
    /// 真正不存在（未选择专用）。
    Absent,
    /// 合法 `enabled:false`（未选择专用）。
    Disabled(Profile),
    /// `enabled:true` 且配置层核验（`listenIp` 所有权）通过；运行层核验另行进行。
    Declared(Profile),
}

impl ProfileState {
    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    pub fn is_declared(&self) -> bool {
        matches!(self, Self::Declared(_))
    }

    pub fn profile(&self) -> Option<&Profile> {
        match self {
            Self::Absent => None,
            Self::Disabled(profile) | Self::Declared(profile) => Some(profile),
        }
    }
}

/// 读取并分流 profile：不存在 → `Absent`；合法关闭 → `Disabled`；`enabled:true` 且
/// `listenIp` 确属本机 → `Declared`；不可读/格式错/字段越界/非本机 LAN → `Err`。
pub fn profile_state(
    source: &dyn ProfileSource,
    ownership: &dyn LocalIpv4Ownership,
) -> Result<ProfileState, ProfileError> {
    let bytes = match source.read() {
        // 只有真正 NotFound 才是「未选择专用」。
        ProfileRead::Missing => return Ok(ProfileState::Absent),
        // 存在但不可读（权限/目录/链接/IO 错误）是已声明的失败，不能冒充不存在。
        ProfileRead::Unreadable => return Err(ProfileError::FileUnreadable),
        ProfileRead::Bytes(bytes) => bytes,
    };
    let profile = parse_profile(&bytes)?;
    if !profile.enabled {
        // 合法关闭不需要 listenIp 所有权（换网络后仍可回到普通入口）。
        return Ok(ProfileState::Disabled(profile));
    }
    ensure_listen_ip_owned(profile.listen_ip, ownership)?;
    Ok(ProfileState::Declared(profile))
}

fn ensure_listen_ip_owned(
    ip: Ipv4Addr,
    ownership: &dyn LocalIpv4Ownership,
) -> Result<(), ProfileError> {
    // 回环地址恒属本机（127.0.0.0/8 由系统回环接口持有），不需要网卡枚举。
    if ip.is_loopback() {
        return Ok(());
    }
    if ownership.is_locally_owned_ipv4(ip) {
        Ok(())
    } else {
        Err(ProfileError::ListenIpNotLocalOwned)
    }
}

// ============================================================
// 固定路径派生（只从 %LOCALAPPDATA% 派生）
// ============================================================

/// `%LOCALAPPDATA%` 的窄端口：缺失/空 = 不可用；相对路径 = 拒绝。绝不回落当前目录。
pub fn local_app_data_from(raw: Option<&OsStr>) -> Result<PathBuf, ProfileError> {
    let raw = raw
        .filter(|value| !value.is_empty())
        .ok_or(ProfileError::LocalAppDataUnavailable)?;
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(ProfileError::BasePathNotAbsolute);
    }
    Ok(path)
}

/// `%LOCALAPPDATA%\Tuvis\CodexNativeDev`。
pub fn dev_root_dir(local_app_data: &Path) -> Result<PathBuf, ProfileError> {
    if local_app_data.as_os_str().is_empty() || !local_app_data.is_absolute() {
        return Err(ProfileError::BasePathNotAbsolute);
    }
    Ok(local_app_data
        .join(DEV_ROOT_PARENT_NAME)
        .join(DEV_ROOT_DIR_NAME))
}

/// `%LOCALAPPDATA%\Tuvis\CodexNativeDev\profile.json`。
pub fn profile_path_for(local_app_data: &Path) -> Result<PathBuf, ProfileError> {
    Ok(dev_root_dir(local_app_data)?.join(PROFILE_FILE_NAME))
}

/// `%LOCALAPPDATA%\Tuvis\CodexNativeDev\runtime`。
pub fn runtime_root_for(local_app_data: &Path) -> Result<PathBuf, ProfileError> {
    Ok(dev_root_dir(local_app_data)?.join(RUNTIME_DIR_NAME))
}

/// 批准文件固定落点：`<runtime>\.tuvis\codex-native-dev-approved-device`。
pub fn approved_device_file_in(runtime_root: &Path) -> PathBuf {
    runtime_root
        .join(STATE_DIR_NAME)
        .join(APPROVED_DEVICE_FILE_NAME)
}

/// 读取专用批准文件中的设备 ID（本机文件；不接受请求/环境/数据库替身）。
///
/// 纪律：必须是常规文件、无符号链接、规范化后仍在专用运行根内；内容限 256 字节，
/// 只接受单个短设备 ID（字母数字与 `-`）。任何不符都是 [`ProfileError::ApprovalMissing`]，
/// 不泄露文件内容。
pub fn approved_device_id_in(runtime_root: &Path) -> Result<String, ProfileError> {
    use std::io::Read;

    let path = approved_device_file_in(runtime_root);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| ProfileError::ApprovalMissing)?;
    let file_type = meta.file_type();
    if file_type.is_symlink() || !file_type.is_file() {
        return Err(ProfileError::ApprovalMissing);
    }
    let canonical_root = std::fs::canonicalize(runtime_root)
        .map_err(|_| ProfileError::RuntimeRootNotIsolated)?;
    let canonical_path =
        std::fs::canonicalize(&path).map_err(|_| ProfileError::ApprovalMissing)?;
    if !canonical_path.starts_with(&canonical_root) {
        return Err(ProfileError::ApprovalMissing);
    }
    let mut raw = String::new();
    std::fs::File::open(&path)
        .map_err(|_| ProfileError::ApprovalMissing)?
        .take(APPROVED_DEVICE_MAX_BYTES as u64 + 1)
        .read_to_string(&mut raw)
        .map_err(|_| ProfileError::ApprovalMissing)?;
    let id = raw.trim();
    if raw.len() > APPROVED_DEVICE_MAX_BYTES
        || id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(ProfileError::ApprovalMissing);
    }
    Ok(id.to_owned())
}

/// 批准文件的字节上限（与 M1 批准文件同口径，拒绝尾随内容）。
pub const APPROVED_DEVICE_MAX_BYTES: usize = 256;

/// 生产入口：从本进程的 `%LOCALAPPDATA%` 取固定 profile 路径。
#[cfg(windows)]
pub fn profile_path_from_system() -> Result<PathBuf, ProfileError> {
    let base = local_app_data_from(std::env::var_os("LOCALAPPDATA").as_deref())?;
    profile_path_for(&base)
}

/// 生产入口：真实文件 + 真实网卡枚举的三态分流。
#[cfg(windows)]
pub fn profile_state_from_system() -> Result<ProfileState, ProfileError> {
    let path = profile_path_from_system()?;
    profile_state(&FsProfileSource::new(path), &SystemLocalIpv4Ownership)
}

// ============================================================
// 固定端口
// ============================================================

/// 只接受固定 19431；9420 / 19430 / 0（自动端口）与任何其它值一律拒绝。
pub fn ensure_fixed_listen_port(port: u16) -> Result<(), ProfileError> {
    if port == FIXED_LISTEN_PORT {
        Ok(())
    } else {
        Err(ProfileError::ForeignListenPort(port))
    }
}

/// 专用监听地址：IP 来自 profile，端口恒为 [`FIXED_LISTEN_PORT`]。
pub fn listen_addr_for(ip: Ipv4Addr) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(ip), FIXED_LISTEN_PORT)
}

/// 预留监听后的**实际地址断言**：`listener.local_addr()` 必须逐字等于
/// `profile.listenIp:19431`。
///
/// 这是缺口 1 的收口点：任何绑定 `0.0.0.0:19431`、其它本机地址或其它端口的
/// 结果都不等于期望值，必须拒绝就绪（`0.0.0.0` 的 `local_addr()` 就是 `0.0.0.0`，
/// 绝不会被操作系统“解析”成 profile 里的 LAN 地址）。返回实际地址供策略记录。
pub fn ensure_bound_listen_addr(
    actual: SocketAddr,
    expected_ip: Ipv4Addr,
) -> Result<SocketAddr, ProfileError> {
    ensure_listen_ip_allowed(expected_ip)?;
    let expected = listen_addr_for(expected_ip);
    if actual != expected {
        return Err(ProfileError::ListenIpNotLocalOwned);
    }
    Ok(actual)
}

/// 运行根的规范化比较键。
///
/// 优先 `fs::canonicalize`（真实目录：守卫与策略两侧拿到的是同一份磁盘对象）；
/// 目录不存在时（纯逻辑/集成测试基路径）退化为**词法规范化**——统一分隔符、
/// 折叠 Windows 大小写、去掉 `.`/重复分隔符。两条路径都只做「同一目录不同文本」
/// 的归一，不会把不同目录判成同一目录。
fn canonical_runtime_root(path: &Path) -> Result<PathBuf, ProfileError> {
    if path.as_os_str().is_empty() {
        return Err(ProfileError::PermitBindingMismatch);
    }
    // 先尽量 `canonicalize`（真实目录：两侧拿到同一份磁盘对象），再统一走一次
    // 词法归一——否则「一侧 canonical 成功、另一侧退化词法」时两种文本永远不等。
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut normalized = String::from(resolved.to_string_lossy());
    normalized = normalized.replace('\\', "/");
    while normalized.contains("//") {
        normalized = normalized.replace("//", "/");
    }
    // 去掉 `\\?\` / `//?/` 扩展前缀，让守卫链的规范文本与词法文本可比。
    if let Some(stripped) = normalized
        .strip_prefix("//?/")
        .or_else(|| normalized.strip_prefix("//./"))
    {
        normalized = stripped.to_string();
    }
    if !normalized.starts_with('/') {
        // 相对路径不接受（专用根必须绝对）。
        return Err(ProfileError::PermitBindingMismatch);
    }
    Ok(PathBuf::from(normalized.to_lowercase()))
}

// ============================================================
// 声明后的运行层核验（enabled:true 但任何核验失败 → 拒绝）
// ============================================================

/// 单项核验结论（显式区分「已证明」与「拒绝」，不允许用布尔缺省蒙混）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    Proven,
    Refused,
}

/// `enabled:true` profile 的运行层核验事实（由启动守卫填）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeclaredProfileChecks {
    pub build_assembled: CheckOutcome,
    pub runtime_root_isolated: CheckOutcome,
    pub device_approval_bound: CheckOutcome,
    /// 端口已预约**且实际监听地址 == `profile.listenIp:19431`**（缺口 1）。
    pub listener_addr_verified: CheckOutcome,
    pub reader_verified: CheckOutcome,
}

impl DeclaredProfileChecks {
    pub fn all_proven() -> Self {
        Self {
            build_assembled: CheckOutcome::Proven,
            runtime_root_isolated: CheckOutcome::Proven,
            device_approval_bound: CheckOutcome::Proven,
            listener_addr_verified: CheckOutcome::Proven,
            reader_verified: CheckOutcome::Proven,
        }
    }
}

/// 对 `enabled:true` profile 做运行层核验。拒绝顺序固定（先配置层后运行层），返回
/// 第一个拒绝层，绝不放行部分通过的组合。
pub fn verify_declared_profile(
    profile: &Profile,
    ownership: &dyn LocalIpv4Ownership,
    checks: &DeclaredProfileChecks,
) -> Result<(), ProfileError> {
    // 先配置层（enabled / listenIp 白名单与所有权），再运行层（装配 → 根 → 批准 →
    // 端口 → 读者）。
    if !profile.enabled {
        return Err(ProfileError::ProfileNotEnabled);
    }
    ensure_listen_ip_allowed(profile.listen_ip)?;
    ensure_listen_ip_owned(profile.listen_ip, ownership)?;
    if checks.build_assembled != CheckOutcome::Proven {
        return Err(ProfileError::BuildNotAssembled);
    }
    if checks.runtime_root_isolated != CheckOutcome::Proven {
        return Err(ProfileError::RuntimeRootNotIsolated);
    }
    if checks.device_approval_bound != CheckOutcome::Proven {
        return Err(ProfileError::ApprovalMissing);
    }
    if checks.listener_addr_verified != CheckOutcome::Proven {
        return Err(ProfileError::ListenPortUnavailable);
    }
    if checks.reader_verified != CheckOutcome::Proven {
        return Err(ProfileError::ReaderNotVerified);
    }
    Ok(())
}

// ============================================================
// 启动分流计划（默认入口 / 显式入口）
// ============================================================

/// 启动计划：普通 dev 或专用 dev。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevLaunchPlan {
    NormalDev,
    DedicatedDev,
}

/// 默认入口（`pnpm tauri:dev`）分流：**一律普通启动**。
///
/// 2026-12-10 用户裁决：普通命令不再读取专用 profile 选路。专用 profile 只由
/// 显式入口（`--codex-native`）消费与校验，失败即非零退出、不回落普通。
/// 因此本函数对任何 profile 状态都返回 `NormalDev`；`resolved` 的 `Err` 仍原样
/// 传播（调用方据 profile 层错误做诊断），但**不**据此跳进专用形态。
pub fn plan_default_entry(
    resolved: Result<ProfileState, ProfileError>,
) -> Result<DevLaunchPlan, ProfileError> {
    // 读取失败仍原样传播（诚实诊断），但合法/损坏的既有 profile 都不改变普通启动。
    let _ = resolved?;
    Ok(DevLaunchPlan::NormalDev)
}

/// 显式入口（`pnpm tauri:dev:codex-native`）分流：只接受 Declared；profile 不存在
/// 或合法关闭都属于「已请求启动」→ 拒绝。
pub fn plan_explicit_entry(
    resolved: Result<ProfileState, ProfileError>,
) -> Result<DevLaunchPlan, ProfileError> {
    match resolved? {
        ProfileState::Declared(_) => Ok(DevLaunchPlan::DedicatedDev),
        // 显式命令本身就是「已请求启动」：profile 不存在或合法关闭都必须拒绝。
        ProfileState::Absent => Err(ProfileError::ProfileRequestedButAbsent),
        ProfileState::Disabled(_) => Err(ProfileError::ProfileNotEnabled),
    }
}

// ============================================================
// ScopedDevPolicy / WindowsCodexDevRuntime
// ============================================================

/// 构建装配事实：专用 listener 只允许完整 `windows-codex-native-dev`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildAssembly {
    /// 完整装配：policy + scope + 原生发送执行器。
    NativeDev,
    /// 仅 `windows-codex-dev-scope`（无原生发送器）：可证未装配，不能起专用监听。
    ScopedWithoutNativeSender,
}

/// 启动守卫签发的证明标记（permit）。
///
/// **归属裁决**：类型**定义在本模块**，`candidate_guard.rs` 以
/// `pub(crate) use` **重导出**它——`crate::candidate_guard::ScopedDevStartupPermit`
/// 是它的规范路径，守卫（`verify_windows_codex_native_dev_startup`）是**唯一的生产
/// 构造者**。
///
/// **为什么定义在这里而不是守卫侧**：本文件必须保持「零 `crate::` / `super::` 引用」
/// ——集成测试 `tests/windows_codex_dev_profile.rs` 以 `#[path]` **挂载同一源文件**，
/// 任何 crate 内引用都会让该测试编译失败（挂载模块里的 `crate::` 指向测试 crate，
/// 不是被测 lib）。因此 permit 类型只能定义在本文件，由守卫侧重导出。
///
/// **不可从请求/环境构造**（硬约束）：
/// * 字段全私有，唯一的构造入口 `from_verified_binding` 是 `pub(crate)`——请求处理
///   路径、HTTP header、query、环境变量都拿不到它；
/// * 它只接受**守卫链已证明的绑定事实**（运行根规范路径、DB 文件身份、批准设备、
///   批准 A、listener 地址、读者事实），不接受任何请求/环境输入；
/// * 策略侧还有第二道闸：`ScopedDevPolicy::new` 复核 permit 携带的全部绑定事实与
///   传入 profile/派生路径**逐项一致**，任何一项不一致即拒绝。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedDevStartupPermit {
    assembly: BuildAssembly,
    /// 专用运行根（规范路径文本；守卫链解析后的同一份值）。
    runtime_root: PathBuf,
    /// 专用 DB 文件身份（`(volume, file index)`；打开前取得，用于拒绝换库）。
    db_file_identity: Option<(u64, u64)>,
    /// 本机批准设备 ID（批准文件内容，守卫链已核）。
    approved_device_id: String,
    /// 批准 A（profile 的固定线程）。
    approved_thread_id: String,
    /// 预留 listener 的实际监听地址（必须等于 `profile.listenIp:19431`）。
    listen_addr: SocketAddr,
    /// 正式读者事实：`Resolve` + `VerifyBoundA` 是否都成功。
    reader_resolve_verified: bool,
    reader_verify_bound_verified: bool,
}

impl ScopedDevStartupPermit {
    /// 守卫链成功后的完整构造：绑定事实逐项显式传入（**唯一生产构造入口**）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_verified_binding(
        assembly: BuildAssembly,
        runtime_root: PathBuf,
        db_file_identity: Option<(u64, u64)>,
        approved_device_id: String,
        approved_thread_id: String,
        listen_addr: SocketAddr,
        reader_resolve_verified: bool,
        reader_verify_bound_verified: bool,
    ) -> Self {
        Self {
            assembly,
            runtime_root,
            db_file_identity,
            approved_device_id,
            approved_thread_id,
            listen_addr,
            reader_resolve_verified,
            reader_verify_bound_verified,
        }
    }

    /// **测试专用**完整绑定构造（集成测试以 `#[path]` 挂载本文件时 `cfg(test)`
    /// 为假，因此不加 `cfg(test)`；命名带 `test_` 前缀，生产代码不使用）。
    /// 字段与生产构造同形，便于断言「不一致即拒绝」。
    pub fn from_test_binding(
        assembly: BuildAssembly,
        runtime_root: PathBuf,
        db_file_identity: Option<(u64, u64)>,
        approved_device_id: String,
        approved_thread_id: String,
        listen_addr: SocketAddr,
        reader_resolve_verified: bool,
        reader_verify_bound_verified: bool,
    ) -> Self {
        Self::from_verified_binding(
            assembly,
            runtime_root,
            db_file_identity,
            approved_device_id,
            approved_thread_id,
            listen_addr,
            reader_resolve_verified,
            reader_verify_bound_verified,
        )
    }

    /// **测试专用**：按策略会派生的路径与给定 profile 造一份**自洽**的 permit，
    /// 供「一致即通过 / 改一项即拒绝」的对照测试使用。
    pub fn test_binding_permit(
        assembly: BuildAssembly,
        local_app_data: &Path,
        profile: &Profile,
    ) -> Self {
        let dev_root = dev_root_dir(local_app_data).expect("测试基路径必须可派生专用目录");
        let runtime_root = dev_root.join(RUNTIME_DIR_NAME);
        Self::from_verified_binding(
            assembly,
            runtime_root,
            Some((1, 1)),
            "test-approved-device".to_string(),
            profile.thread_id.clone(),
            listen_addr_for(profile.listen_ip),
            true,
            true,
        )
    }

    pub fn assembly(&self) -> BuildAssembly {
        self.assembly
    }

    pub fn runtime_root(&self) -> &Path {
        &self.runtime_root
    }

    pub fn db_file_identity(&self) -> Option<(u64, u64)> {
        self.db_file_identity
    }

    pub fn approved_device_id(&self) -> &str {
        &self.approved_device_id
    }

    pub fn approved_thread_id(&self) -> &str {
        &self.approved_thread_id
    }

    pub fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    /// 正式读者事实是否都成立（`Resolve` + `VerifyBoundA`）。
    pub fn reader_verified(&self) -> bool {
        self.reader_resolve_verified && self.reader_verify_bound_verified
    }
}

/// 不可变专用运行策略：root/DB identity、listener scope、Cookie、批准 A、构建装配。
///
/// 只由 [`ScopedDevPolicy::new`]（需要 permit）构造；字段全部私有，防止请求层拼装。
#[derive(Debug)]
pub struct ScopedDevPolicy {
    profile: Profile,
    profile_path: PathBuf,
    runtime_root: PathBuf,
    state_dir: PathBuf,
    db_path: PathBuf,
    approved_device_file: PathBuf,
    listen_addr: SocketAddr,
    approved_device_id: String,
    db_file_identity: Option<(u64, u64)>,
    permit: ScopedDevStartupPermit,
}

impl ScopedDevPolicy {
    /// 构造专用策略：固定端口自检 → 必须 enabled → 必须完整原生装配 → 从
    /// `%LOCALAPPDATA%` 派生固定路径 → **复核 permit 携带的全部绑定事实**。
    ///
    /// 复核项（任一项不一致即 [`ProfileError::PermitBindingMismatch`]）：
    /// * permit.运行根 == 本策略派生的规范运行根；
    /// * permit.批准 A == profile.threadId；
    /// * permit.listener 地址 == `profile.listenIp:19431`；
    /// * permit.DB 文件身份存在且非零（正式读者/批准已在守卫链证明的形态）；
    /// * permit.批准设备 ID 非空；
    /// * permit.读者事实（Resolve + VerifyBoundA）都成立。
    ///
    /// 没有任何端口/路径/设备参数可由调用方注入。
    pub fn new(
        permit: ScopedDevStartupPermit,
        local_app_data: &Path,
        profile: Profile,
    ) -> Result<Self, ProfileError> {
        // 固定端口自检：策略里不存在可覆盖端口的参数，这里是唯一端口落点。
        ensure_fixed_listen_port(FIXED_LISTEN_PORT)?;
        if !profile.enabled {
            return Err(ProfileError::ProfileNotEnabled);
        }
        // 纵深防御：即使调用方手拼 Profile，也不允许 0.0.0.0/公网地址进入监听策略。
        ensure_listen_ip_allowed(profile.listen_ip)?;
        if permit.assembly() != BuildAssembly::NativeDev {
            return Err(ProfileError::BuildNotAssembled);
        }
        let dev_root = dev_root_dir(local_app_data)?;
        let runtime_root = dev_root.join(RUNTIME_DIR_NAME);
        let state_dir = runtime_root.join(STATE_DIR_NAME);
        let db_path = state_dir.join(DB_FILE_NAME);
        let listen_addr = listen_addr_for(profile.listen_ip);
        // ---- permit 绑定事实复核（不一致一律拒绝，不修补、不沿用 permit 的值）----
        //
        // 运行根比较用**规范化文本**：守卫链与策略侧各自 `canonicalize`，同一目录的
        // `\\?\` 前缀差异不能造成误拒，但不同目录必须拒绝。
        let permit_root = canonical_runtime_root(&permit.runtime_root)?;
        let expected_root = canonical_runtime_root(&runtime_root)?;
        if permit_root != expected_root {
            return Err(ProfileError::PermitBindingMismatch);
        }
        if permit.approved_thread_id() != profile.thread_id {
            return Err(ProfileError::PermitBindingMismatch);
        }
        if permit.listen_addr() != listen_addr {
            return Err(ProfileError::PermitBindingMismatch);
        }
        // DB 身份与批准设备必须由守卫链实际取得（不是占位值）。
        if permit.db_file_identity().is_none_or(|(volume, index)| volume == 0 || index == 0) {
            return Err(ProfileError::PermitBindingMismatch);
        }
        if permit.approved_device_id().is_empty() {
            return Err(ProfileError::PermitBindingMismatch);
        }
        if !permit.reader_verified() {
            return Err(ProfileError::PermitBindingMismatch);
        }
        Ok(Self {
            profile_path: dev_root.join(PROFILE_FILE_NAME),
            db_path,
            approved_device_file: state_dir.join(APPROVED_DEVICE_FILE_NAME),
            listen_addr,
            approved_device_id: permit.approved_device_id().to_owned(),
            db_file_identity: permit.db_file_identity(),
            profile,
            runtime_root,
            state_dir,
            permit,
        })
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    pub fn profile_path(&self) -> &Path {
        &self.profile_path
    }

    pub fn runtime_root(&self) -> &Path {
        &self.runtime_root
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn approved_device_file(&self) -> &Path {
        &self.approved_device_file
    }

    /// 守卫链已核的批准设备 ID（策略装配再核它在专用库中仍有效）。
    pub fn approved_device_id(&self) -> &str {
        &self.approved_device_id
    }

    /// 守卫链取得的专用 DB 文件身份 `(volume serial, file index)`。
    ///
    /// 装配阶段拿它和实际打开的库逐项比对：文件被同名替换/换卷 → 拒绝。
    pub fn db_file_identity(&self) -> Option<(u64, u64)> {
        self.db_file_identity
    }

    /// listener scope：固定端口 + profile 指定的本机地址。
    pub fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    pub fn device_cookie_name(&self) -> &'static str {
        DEVICE_COOKIE_NAME
    }

    pub fn assembly(&self) -> BuildAssembly {
        self.permit.assembly()
    }

    /// 批准 A：profile 的固定线程（不从最近/当前线程猜，不让请求改）。
    pub fn approved_thread_id(&self) -> &str {
        &self.profile.thread_id
    }

    pub fn ensure_dedicated_assembly(&self) -> Result<(), ProfileError> {
        if self.assembly() == BuildAssembly::NativeDev {
            Ok(())
        } else {
            Err(ProfileError::BuildNotAssembled)
        }
    }
}

// ============================================================
// 专用 offer 簿（服务端限量短租约）
// ============================================================

/// offer 租约 TTL（毫秒）——沿用既有 NQ 票据的 120 秒窗口。
pub const DEV_OFFER_TTL_MS: i64 = 120_000;
/// 单设备同时在用的 offer 上限。
pub const DEV_OFFER_PER_DEVICE_LIMIT: usize = 4;
/// 全部设备同时在用的 offer 全局上限。
pub const DEV_OFFER_GLOBAL_LIMIT: usize = 32;

/// 一条已签发 offer 的**摘要**记录（**不存 token 明文**）。
///
/// 摘要口径与既有 NQ 票据一致：域分离 SHA-256。明文 token 只在响应里给一次，
/// 之后**只能**凭摘要命中；重启后未登记的 offer 全部失效（可重新领票，不会重发）。
#[derive(Debug, Clone)]
pub struct DevOfferRecord {
    /// token 的 SHA-256 摘要（hex，小写）。
    pub digest: String,
    /// 领票设备 ID。
    pub device_id: String,
    /// 绑定路由（`desktop_native_queue` / `desktop_ipc`）。
    pub route: &'static str,
    /// 绑定 A。
    pub thread_id: String,
    /// 绑定 scope / 启动代际。
    pub scope_id: String,
    /// 绑定设置 epoch。
    pub settings_epoch: u64,
    /// 到期时刻（毫秒时间戳）。
    pub expires_at_ms: i64,
}

/// 专用 offer 簿：限量、短租约、先清过期、满则拒绝。
///
/// **绝不静默作废在用票**：簿满时返回拒绝（`None`），调用方据此拒绝领票，
/// 不挤掉任何在用条目。
#[derive(Debug, Default)]
pub struct DevOfferBook {
    entries: std::sync::Mutex<Vec<DevOfferRecord>>,
}

impl DevOfferBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一条 offer：先清过期，再按设备/全局限额判定。
    ///
    /// 返回 `false` = **拒绝领票**（簿满或参数非法）；**不**作废任何在用条目。
    pub fn issue(&self, record: DevOfferRecord, now_ms: i64) -> bool {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|entry| entry.expires_at_ms > now_ms);
        if entries
            .iter()
            .filter(|entry| entry.device_id == record.device_id)
            .count()
            >= DEV_OFFER_PER_DEVICE_LIMIT
        {
            return false;
        }
        if entries.len() >= DEV_OFFER_GLOBAL_LIMIT {
            return false;
        }
        entries.push(record);
        true
    }

    /// 按摘要 + 设备查一条**未过期** offer（查不到即无资格）。
    ///
    /// 返回摘要记录的克隆而不是借锁内的引用：锁是短临界区，调用方不应把
    /// `MutexGuard` 生命周期泄漏到外层；记录本身只含摘要/绑定字段，克隆不复制
    /// token 明文。
    pub fn find(
        &self,
        digest: &str,
        device_id: &str,
        now_ms: i64,
    ) -> Option<DevOfferRecord> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .iter()
            .find(|entry| {
                entry.expires_at_ms > now_ms
                    && entry.digest == digest
                    && entry.device_id == device_id
            })
            .cloned()
    }

    /// 当前在用（未过期）offer 数。
    pub fn live_count(&self, now_ms: i64) -> usize {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.iter().filter(|entry| entry.expires_at_ms > now_ms).count()
    }
}

// ============================================================
// 专用运行期服务束（trait 在此，实现留在 crate 侧）
// ============================================================

/// 专用运行期的**服务束**（crate 侧实现）。
///
/// **为什么用 trait 而不是直接持 crate 类型**：本文件必须保持**零 `crate::` /
/// `super::` 引用**——集成测试 `tests/windows_codex_dev_profile.rs` 以 `#[path]`
/// **挂载同一源文件**，任何 crate 内引用都会让该测试编译失败（挂载模块里的
/// `crate::` 指向测试 crate，不是被测 lib）。因此本文件只声明**形状**，把需要
/// crate 内类型的实现（独立 Store、A 专用会话/消息源、专用 router 装配、启动恢复）
/// 留在 `remote::server` 等 crate 侧模块。
///
/// **实现方只有一处**：`remote::server::ScopedDevServicesImpl`。
pub trait ScopedDevRuntimeServices: Send + Sync {
    /// 构造专用 router（最小 `/m` 面 + 结构性关闭）。
    ///
    /// **未挂/不允许的路由一律结构性关闭**；未命中请求**绝不**落到普通 router。
    fn build_router(
        self: std::sync::Arc<Self>,
    ) -> Result<axum::Router, DevRuntimeError>;

    /// 启动恢复：在 `axum::serve` 与 ready 状态**之前**同步完成持久动作恢复。
    ///
    /// 失败即**关闭预留 listener、拒发布 ready、不接受任何业务请求**。
    fn recover_pending_actions(&self) -> Result<(), DevRuntimeError>;

    /// 专用 listener 启动（已持有预留句柄）。
    fn serve_listener(self: std::sync::Arc<Self>) -> Result<(), DevRuntimeError>;
}

/// 专用 runtime：不可变策略 + 服务束 + epoch/offer book。
///
/// **不共享普通实例的任何全局态**：
/// * 不 `STATE.clone()`（普通 `remote::STATE` 是全局单例，专用实例不碰它）；
/// * 不翻转 `candidate_enabled()`（专用形态的存在对普通路径零影响）；
/// * 不写 `codex_native_queue_identity` 的全局单例（M2 不在 `establish` 里写
///   全局——A 由**本上下文**持有）。
pub struct WindowsCodexDevRuntime {
    policy: ScopedDevPolicy,
    /// 服务束（**纯逻辑装配时缺席** ⇒ 未接线）。
    services: Option<std::sync::Arc<dyn ScopedDevRuntimeServices>>,
    /// 设置 epoch（显式变更时递增，撤销未登记资格）。
    epoch: std::sync::atomic::AtomicU64,
    /// 专用 offer 簿（每个专用 listener 一份）。
    offers: DevOfferBook,
    /// 启动代际（每次专用启动唯一；供票据/代际比对）。
    startup_generation: String,
}

impl std::fmt::Debug for WindowsCodexDevRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 服务束是 trait object，不要求它实现 Debug；这里只暴露**是否接线**，
        // 不打印任何设备、批准或票据字段。
        formatter
            .debug_struct("WindowsCodexDevRuntime")
            .field("policy", &self.policy)
            .field("services_wired", &self.services.is_some())
            .field("epoch", &self.epoch())
            .field("offers", &self.offers)
            .field("startup_generation", &self.startup_generation)
            .finish()
    }
}

impl WindowsCodexDevRuntime {
    /// **纯逻辑装配**（不碰磁盘、不建 Store）。
    ///
    /// 服务束缺席 ⇒ 本 runtime 是「未接线」形态：专用 router/listener 返回
    /// [`DevRuntimeError::NotWired`]。生产装配必须走 [`Self::assemble`]。
    pub fn new(policy: ScopedDevPolicy) -> Self {
        Self {
            policy,
            services: None,
            epoch: std::sync::atomic::AtomicU64::new(1),
            offers: DevOfferBook::new(),
            startup_generation: String::new(),
        }
    }

    /// **生产装配**：绑上 crate 侧的服务束（独立 Store + A 专用源 + router/恢复）。
    ///
    /// 服务束由 `remote::server` 构造——它持有**专用独立 Store**（`DeviceStore::Owned`，
    /// 落在 `<runtime>/.tuvis/tuvis.db`，**不借全局 DB**）与 A 专用会话/消息源。
    pub fn assemble(
        policy: ScopedDevPolicy,
        services: std::sync::Arc<dyn ScopedDevRuntimeServices>,
        startup_generation: String,
    ) -> Self {
        Self {
            policy,
            services: Some(services),
            epoch: std::sync::atomic::AtomicU64::new(1),
            offers: DevOfferBook::new(),
            startup_generation,
        }
    }

    pub fn policy(&self) -> &ScopedDevPolicy {
        &self.policy
    }

    /// 本 runtime 是否已接线（生产装配）。
    pub fn is_wired(&self) -> bool {
        self.services.is_some()
    }

    /// 服务束（未接线时 `None`）。
    pub fn services(&self) -> Option<&std::sync::Arc<dyn ScopedDevRuntimeServices>> {
        self.services.as_ref()
    }

    /// 当前设置 epoch（显式变更时递增）。
    pub fn epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 递增设置 epoch（撤销未登记资格；不改动作行、不触发探测/投递）。
    pub fn bump_epoch(&self) -> u64 {
        self.epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1
    }

    /// 专用 offer 簿。
    pub fn offers(&self) -> &DevOfferBook {
        &self.offers
    }

    /// 启动代际（本次专用启动的唯一标识）。
    pub fn startup_generation(&self) -> &str {
        &self.startup_generation
    }
}

// ============================================================
// 专用 router / listener 签名骨架（接线批次实现）
// ============================================================
/// 专用运行期的未接线错误（骨架阶段只暴露这一种拒绝）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevRuntimeError {
    NotWired,
    /// 专用独立 Store 打开/建表失败。
    StoreInitFailed,
    /// 启动恢复失败（**释放预留 listener、拒发布 ready**）。
    RecoveryFailed,
    /// 监听 bind/serve 失败。
    ListenFailed,
    /// profile 核验失败（第一拒绝层）。
    ProfileRejected,
}

impl DevRuntimeError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotWired => "codex_native_dev_runtime_not_wired",
            Self::StoreInitFailed => "codex_native_dev_store_init_failed",
            Self::RecoveryFailed => "codex_native_dev_recovery_failed",
            Self::ListenFailed => "codex_native_dev_listen_failed",
            Self::ProfileRejected => "codex_native_dev_profile_rejected",
        }
    }
}

impl std::fmt::Display for DevRuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for DevRuntimeError {}

/// 专用 router factory。
///
/// 按 [`DEV_ALLOWED_API_ROUTES`] / [`dev_request_verdict`] 组最小 `/m` 面：
/// 专用 Cookie 名、批准 A 与独立 Store 全部**经参数注入**（服务束持有）；未挂路由
/// 一律**结构性关闭**，未命中请求**绝不**回落普通 `server::router()`。
///
/// 未接线 runtime（本文件纯逻辑装配）返回 [`DevRuntimeError::NotWired`]。
pub fn windows_codex_native_dev_router(
    runtime: std::sync::Arc<WindowsCodexDevRuntime>,
) -> Result<axum::Router, DevRuntimeError> {
    let services = runtime
        .services
        .clone()
        .ok_or(DevRuntimeError::NotWired)?;
    services.build_router()
}

/// 专用 listener 启动。
///
/// 在 `axum::serve` 与 ready 状态**之前**，用**专用 Store** 同步完成
/// `recover_native_queue_actions`（原 `server.rs` 语义）；失败则**关闭预留
/// listener、不发布 ready**。已绑定 socket 如有待连接队列**也不得先处理请求**。
pub async fn serve_windows_codex_native_dev_listener(
    runtime: std::sync::Arc<WindowsCodexDevRuntime>,
) -> Result<(), DevRuntimeError> {
    let services = runtime
        .services
        .clone()
        .ok_or(DevRuntimeError::NotWired)?;
    services.recover_pending_actions()?;
    services.serve_listener()
}

// ============================================================
// 专用路由表（结构性关闭判据）
// ============================================================

/// 专用 listener 允许的服务端路由（nest 内相对路径 + 精确方法）。
///
/// 只覆盖最小 `/m` 面：配对域、会话/发送资格、发送、原动作状态、正式回读与只读启动
/// 投影。任何不在此表内的路径/方法都必须结构性关闭。
pub const DEV_ALLOWED_API_ROUTES: &[(&str, &[&str])] = &[
    ("/pair/pin", &["POST"]),
    ("/pair/status", &["GET"]),
    ("/host", &["GET"]),
    ("/channel", &["GET"]),
    ("/ui-config", &["GET"]),
    ("/sessions", &["GET"]),
    ("/session-messages", &["GET"]),
    ("/session-send-info", &["GET"]),
    ("/session-send", &["POST"]),
    ("/codex/thread", &["GET"]),
    ("/codex/thread/events", &["GET"]),
    ("/codex/action", &["GET"]),
];

/// 单个请求在专用 listener 上的最终裁决。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevRouteVerdict {
    Allowed,
    /// 结构性关闭：调用方必须直接回 403/404，**不得**落到普通 router。
    StructurallyClosed,
}

/// nest 内 API 路径裁决：只认精确路径 + 精确方法（尾斜杠、未知段、查询串都关闭）。
pub fn dev_api_route_verdict(method: &str, relative_path: &str) -> DevRouteVerdict {
    for (path, methods) in DEV_ALLOWED_API_ROUTES {
        if *path == relative_path && methods.contains(&method) {
            return DevRouteVerdict::Allowed;
        }
    }
    DevRouteVerdict::StructurallyClosed
}

/// 顶层（nest 外）路径裁决。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevTopRouteVerdict {
    /// `/m` 或 `/m/`（移动端入口 HTML）。
    Entry,
    /// 允许的安全静态资源（构建资产 / manifest / 图标）。
    StaticAsset,
    /// 结构性关闭：文件/附件/控制台/任意静态/API 裸前缀与未知版本全部在此收口。
    StructurallyClosed,
}

/// 顶层路径裁决：只允许入口与白名单静态资源；其余一律结构性关闭。
pub fn dev_top_route_verdict(path: &str) -> DevTopRouteVerdict {
    if path == "/m" || path == "/m/" {
        return DevTopRouteVerdict::Entry;
    }
    // 少量根级静态文件（manifest / 安装图标）逐字白名单。
    if DEV_ALLOWED_STATIC_FILES.contains(&path) {
        return DevTopRouteVerdict::StaticAsset;
    }
    // 构建资产：路径段字符与扩展名双白名单（拒绝 `..`、反斜杠、NUL、百分号编码与
    // 任意未知扩展名）。
    if let Some(rest) = path.strip_prefix(DEV_ASSET_PREFIX) {
        if is_safe_asset_relative_path(rest) {
            return DevTopRouteVerdict::StaticAsset;
        }
    }
    DevTopRouteVerdict::StructurallyClosed
}

/// 构建资产的路径安全白名单：逐段检查 + 扩展名白名单。
fn is_safe_asset_relative_path(rest: &str) -> bool {
    if rest.is_empty() || rest.starts_with('/') || rest.contains('\\') || rest.contains('\0') {
        return false;
    }
    let mut file_name = "";
    for segment in rest.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return false;
        }
        if !segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return false;
        }
        file_name = segment;
    }
    let Some((_, extension)) = file_name.rsplit_once('.') else {
        return false;
    };
    matches!(
        extension,
        "js" | "css" | "png" | "svg" | "ico" | "webp" | "woff2" | "json" | "txt"
    )
}

/// 专用 listener 的唯一分流判据：把顶层路径与 nest 内 API 路径合并成一个裁决。
///
/// 调用方（专用 wrapper/fallback）只允许按 [`DevRouteVerdict::StructurallyClosed`]
/// 直接写 403/404，绝不 `fallback` 到普通 `server::router()`。
pub fn dev_request_verdict(method: &str, path: &str) -> DevRouteVerdict {
    match dev_top_route_verdict(path) {
        DevTopRouteVerdict::Entry | DevTopRouteVerdict::StaticAsset => DevRouteVerdict::Allowed,
        DevTopRouteVerdict::StructurallyClosed => {
            // API 必须恰好是 `/m/api/v1/<非空相对路径>`：裸前缀、尾斜杠、未知版本
            // （如 `/m/api/v2/...`）全部在此收口。
            let Some(relative) = path.strip_prefix(DEV_API_PREFIX) else {
                return DevRouteVerdict::StructurallyClosed;
            };
            if relative.is_empty() {
                return DevRouteVerdict::StructurallyClosed;
            }
            dev_api_route_verdict(method, &format!("/{relative}"))
        }
    }
}
