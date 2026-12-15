//! Windows UIA 受限候选的**服务端作用域**（架构裁决 C5）。
//!
//! # 为什么需要独立作用域
//!
//! `candidate_read_scope` 服务的是 macOS 候选启动脚本（`CANDIDATE_IDENTIFIER`
//! 与 `TUVIS_CANDIDATE_*`），Windows 上没有那条启动链路。Windows 的 UIA 候选是
//! **同一可执行文件的 debug 构建 + 环境变量**，因此需要自己的一份「桌面本地
//! 批准配置」，否则：
//!
//! * 手机可以自报任意线程做写入目标（计划明确禁止）；
//! * 旁路线（复合核对要求的第二条测试线程）无从取得，复合证据永远不可成立；
//! * 服务端无法把读取面收窄到「只 A/B 及其必要历史」，只能靠界面隐藏。
//!
//! # 输入
//!
//! 两条环境变量，**只在 debug 构建读取**，且必须在候选开关打开时才生效：
//!
//! * `TUVIS_CODEX_UIA_THREADS`：逗号分隔的**恰好两条**原线程 ID（A/B）。
//! * `TUVIS_HOME`：显式指定且可验证不同于日用主目录的数据根。
//!
//! # 失败语义
//!
//! 三态与 `candidate_read_scope` 同构，便于调用方复用同一套判断形状：
//!
//! * `Active(scope)`：候选开且配置合法 → 只允许这两条线程；
//! * `Absent`：候选没开 → 不启用候选专属限制（普通路径原行为）；
//! * `Invalid(reason)`：候选开着但配置缺失/非法 → **一律拒绝 UIA 写入**，
//!   绝不等同于 `Absent`（那等于把未配置当成"没限制"）。

#[cfg(windows)]
use std::sync::OnceLock;

/// 只覆盖预检到实际发送的一小段时间，不保留长期写权限。
pub const UIA_TICKET_TTL_MS: i64 = 120_000;

#[cfg(windows)]
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub(crate) const HOST_ID: &str = "local";

pub(crate) fn ticket_digest(token: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"tuvis/uia-ticket/v1\0");
    hash.update(token.as_bytes());
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn pairing_scope(device: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"tuvis/uia-pairing-scope/v1\0");
    hash.update(device.as_bytes());
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(windows)]
pub(crate) fn mint_persistent_ticket(
    conn: &rusqlite::Connection,
    device: &str,
    thread: &str,
) -> rusqlite::Result<(String, String)> {
    let id = crate::services::codex_desktop_ipc::types::new_uuid();
    let token = format!("{}{}", super::random_hex_16(), super::random_hex_16());
    let digest = ticket_digest(&token);
    crate::database::dao::codex_actions::mint_uia_ticket_conn(
        conn,
        &crate::database::dao::codex_actions::UiaTicketIdentity {
            action_id: &id,
            digest: &digest,
            device_id: device,
            thread_id: thread,
            host_id: HOST_ID,
        },
        now_ms().saturating_add(UIA_TICKET_TTL_MS),
    )?;
    Ok((id, token))
}

/// 一条 UIA 候选作用域：恰好两条已批准测试线程。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiaScope {
    /// 批准的两条原线程（顺序即 A、B；不接受第三条）。
    pub threads: [String; 2],
}

impl UiaScope {
    /// 该线程是否在批准范围内。
    pub fn allows(&self, thread_id: &str) -> bool {
        self.threads.iter().any(|t| t == thread_id)
    }

    /// 目标线程之外的**另一条**批准线程（复合核对要求的旁路线）。
    ///
    /// 恰好两条时必然唯一；不唯一就没有可核旁路。
    pub fn side_line(&self, target: &str) -> Option<&str> {
        let mut others = self.threads.iter().filter(|t| t.as_str() != target);
        let first = others.next()?;
        if others.next().is_some() {
            return None;
        }
        Some(first.as_str())
    }
}

/// 解析结果三态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiaScopePolicy {
    Active(UiaScope),
    Absent,
    Invalid(String),
}

/// T6-W1「当前线程 A→A」写目标策略（`TUVIS_CODEX_UIA_A_ONLY`）。
///
/// # 语义
///
/// 候选关闭（非 Windows debug / 未开 `TUVIS_CODEX_UIA_SEND`）时恒为 [`Off`]，
/// 普通构建与既有 W1/W2 回归不受影响。候选开启后：
///
/// * **未设置**（`None`）→ `Off`（保持既有 A/B 双线程能力）；
/// * **逐字等于** `1` 且批准作用域恰好两条 → `Active`，**唯一写目标是
///   `threads[0]`（A）**；
/// * 精确 `1` 但作用域缺失/非法 → `Invalid("uia_a_only_scope_invalid")`；
/// * 其余任何**已设置**值（含空串、纯空白、` 1 `、`01`、`0`、大小写变体、
///   非 Unicode 值）→ `Invalid("uia_a_only_value_invalid")`。不做 trim、
///   不把空白当成"未设置"——已设置但不确定的值必须 fail-closed。
///
/// `Invalid` 与作用域的 `Invalid` 同构：一律拒绝 UIA 写入，绝不等同于
/// 「没限制」。A-only 只**收窄**写目标，不改变任何已有资格判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AOnlyPolicy {
    /// 未启用：既有 A/B 语义完全不变。
    Off,
    /// 唯一允许的写目标是桌面本机批准的 A。
    Active { target: String },
    /// 配置非法：必须零写拒绝，原因是固定的稳定码。
    Invalid(&'static str),
}

/// A-only 作用域非法（`TUVIS_CODEX_UIA_THREADS` 缺失/不是恰好两条合法 UUID）。
pub const A_ONLY_SCOPE_INVALID: &str = "uia_a_only_scope_invalid";
/// A-only 取值非法（已设置但不是逐字 `1`）。
pub const A_ONLY_VALUE_INVALID: &str = "uia_a_only_value_invalid";
/// 当前桌面线程不是本轮批准的 A。
pub const A_ONLY_TARGET_NOT_CURRENT: &str = "uia_a_only_target_not_current";

/// 从「候选是否开启」「原始 A-only 环境值」「已解析作用域」得到 A-only 策略。
///
/// 纯函数：测试与生产共用同一条判据，不读进程环境。
pub fn a_only_policy_from_values(
    candidate_enabled: bool,
    a_only_value: Option<&str>,
    scope: &UiaScopePolicy,
) -> AOnlyPolicy {
    a_only_policy_from_os_value(
        candidate_enabled,
        a_only_value.map(std::ffi::OsStr::new),
        scope,
    )
}

/// [`a_only_policy_from_values`] 的 OS 字符串版本：与生产环境读取共用同一条判据。
///
/// 只有**未设置**才是 `Off`。已设置的值必须逐字等于 `1`：空白、大小写变体、
/// `01` 等一律非法；已设置但不是合法 Unicode 的值同样**不能**被当作「未设置」，
/// 否则 fail-closed 会变成放行。
fn a_only_policy_from_os_value(
    candidate_enabled: bool,
    a_only_value: Option<&std::ffi::OsStr>,
    scope: &UiaScopePolicy,
) -> AOnlyPolicy {
    if !candidate_enabled {
        return AOnlyPolicy::Off;
    }
    let Some(raw) = a_only_value else {
        // 未设置 = 不启用 A-only；既有 A/B 语义继续有效。
        return AOnlyPolicy::Off;
    };
    if raw.to_str() != Some("1") {
        return AOnlyPolicy::Invalid(A_ONLY_VALUE_INVALID);
    }
    match scope {
        UiaScopePolicy::Active(scope) => AOnlyPolicy::Active {
            // 唯一写目标固定取批准顺序的第一条（A）；B 仍只作旁路核对。
            target: scope.threads[0].clone(),
        },
        UiaScopePolicy::Absent | UiaScopePolicy::Invalid(_) => {
            AOnlyPolicy::Invalid(A_ONLY_SCOPE_INVALID)
        }
    }
}

/// 解析当前进程的 A-only 策略。
///
/// 与 [`policy`] 相同的取舍：**每次读环境**，不缓存。原因：
/// 1. Rust 单测共享进程，`OnceLock` 会把第一个用例的环境固化给后续用例；
/// 2. 本机启动脚本可在验收批次里重读——变化面仍限于「本机已批准值」。
///
/// 只有 Windows debug 且候选开关打开时才可能非 `Off`；其它构建恒 `Off`。
pub fn a_only_policy() -> AOnlyPolicy {
    #[cfg(windows)]
    {
        a_only_policy_from_os_value(
            crate::remote::codex_uia_send::candidate_enabled(),
            std::env::var_os("TUVIS_CODEX_UIA_A_ONLY").as_deref(),
            &policy(),
        )
    }
    #[cfg(not(windows))]
    {
        AOnlyPolicy::Off
    }
}

/// 当前候选作用域（有序 A/B）的绑定摘要；作用域非 `Active` 时 `None`。
///
/// 只返回不可逆摘要（不含线程 ID），供生产档案把「登记时的采集范围」与运行
/// 进程当前解析出的范围逐字核对。`Absent`/`Invalid` 一律 `None`，不回落成
/// 「没限制」。
pub fn current_scope_binding_digest() -> Option<String> {
    match policy() {
        UiaScopePolicy::Active(scope) => {
            Some(crate::services::codex_desktop_uia_proof::scope_binding_digest(&scope.threads))
        }
        UiaScopePolicy::Absent | UiaScopePolicy::Invalid(_) => None,
    }
}

/// A-only 是否处于生效态（能力投影用；不返回目标线程 ID）。
pub fn a_only_active() -> bool {
    matches!(a_only_policy(), AOnlyPolicy::Active { .. })
}

/// A-only 拒绝判据的纯函数内核（便于单测，不读环境）。
fn a_only_refusal_for(policy: &AOnlyPolicy, thread_id: &str) -> Option<&'static str> {
    match policy {
        AOnlyPolicy::Off => None,
        AOnlyPolicy::Invalid(reason) => Some(reason),
        AOnlyPolicy::Active { target } => {
            (thread_id != target).then_some(A_ONLY_TARGET_NOT_CURRENT)
        }
    }
}

/// 目标线程的 A-only 写入拒绝（`None` = 通过）。
///
/// * `Off` → 通过（既有 A/B 语义）；
/// * `Invalid` → 固定原因码（fail-closed）；
/// * `Active` 且线程不是 A → `uia_a_only_target_not_current`；
/// * `Active` 且线程恰为 A → 通过。
pub(crate) fn a_only_target_refusal(thread_id: &str) -> Option<&'static str> {
    a_only_refusal_for(&a_only_policy(), thread_id)
}

/// 从「候选是否开启」与原始环境值解析作用域。
///
/// 纯函数，便于用假值测全部分支（不读进程环境）。
pub fn scope_from_values(
    candidate_enabled: bool,
    approved_threads: Option<&str>,
) -> UiaScopePolicy {
    if !candidate_enabled {
        return UiaScopePolicy::Absent;
    }
    let Some(raw) = approved_threads.map(str::trim).filter(|s| !s.is_empty()) else {
        return UiaScopePolicy::Invalid("uia_scope_missing_threads".to_string());
    };
    let mut ids: Vec<String> = raw.split(',').map(str::trim).map(str::to_string).collect();
    if ids.len() != 2 {
        // 必须恰好两条：一条无法核旁路，多条无法确定对照对象。
        return UiaScopePolicy::Invalid(format!(
            "uia_scope_needs_exactly_two_threads:{}",
            ids.len()
        ));
    }
    if ids.iter().any(|id| {
        id.len() != 36
            || !id.bytes().enumerate().all(|(index, b)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_digit() || matches!(b, b'a'..=b'f')
                }
            })
    }) {
        return UiaScopePolicy::Invalid("uia_scope_invalid_thread_id".to_string());
    }
    if ids[0] == ids[1] {
        // 同一条线程重复两次不构成 A/B 对照。
        return UiaScopePolicy::Invalid("uia_scope_duplicate_threads".to_string());
    }
    let (a, b) = (ids.remove(0), ids.remove(0));
    UiaScopePolicy::Active(UiaScope { threads: [a, b] })
}

#[cfg(windows)]
static STARTUP_SCOPE: OnceLock<(UiaScope, std::path::PathBuf)> = OnceLock::new();

/// 必须由 Windows 专用 identifier 的启动守卫在创建服务、打开数据库前调用。
#[cfg(windows)]
pub fn candidate_startup_preflight() -> Result<(), &'static str> {
    let raw = std::env::var("TUVIS_CODEX_UIA_THREADS").ok();
    let UiaScopePolicy::Active(scope) = scope_from_values(
        crate::remote::codex_uia_send::candidate_enabled(),
        raw.as_deref(),
    ) else {
        return Err("uia_scope_invalid");
    };
    candidate_data_root_isolated()?;
    let root =
        std::fs::canonicalize(std::env::var_os("TUVIS_HOME").ok_or("uia_data_root_not_isolated")?)
            .map_err(|_| "uia_data_root_not_isolated")?;
    STARTUP_SCOPE
        .set((scope, root))
        .map_err(|_| "uia_scope_already_frozen")
}

#[cfg(windows)]
fn candidate_root() -> Option<std::path::PathBuf> {
    if let Some((_, root)) = STARTUP_SCOPE.get() {
        return Some(root.clone());
    }
    #[cfg(test)]
    if matches!(policy(), UiaScopePolicy::Active(_)) && candidate_data_root_isolated().is_ok() {
        return std::env::var_os("TUVIS_HOME").and_then(|p| std::fs::canonicalize(p).ok());
    }
    None
}

/// 只有候选机本地文件可绑定手机。内容是已配对设备 ID，不接受远程写入。
#[cfg(windows)]
pub(crate) fn approved_device() -> Option<String> {
    use std::io::Read;
    let root = candidate_root()?;
    let path = root.join(".tuvis").join("codex-uia-approved-device");
    if !std::fs::symlink_metadata(&path).ok()?.file_type().is_file()
        || !std::fs::canonicalize(&path).ok()?.starts_with(&root)
    {
        return None;
    }
    let mut raw = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(257)
        .read_to_string(&mut raw)
        .ok()?;
    let id = raw.trim();
    (raw.len() <= 256
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    .then(|| id.to_owned())
}

/// 解析当前进程的候选作用域。
///
/// # 为什么每次都读环境，而不是 `OnceLock` 缓存
///
/// 缓存在生产更"稳"，但有两个致命问题：
/// 1. **同进程内的测试互相污染**：Rust 单测共享一个进程，`OnceLock` 会把第一个
///    用例的环境固化给后续所有用例，导致资格测试只能靠执行顺序碰运气。
/// 2. **验收批次需要能重读**：候选开关与批准线程本就由启动脚本给出，运行期只有
///    本机桌面能改；手机侧无任何写入环境的通道，因此重读不构成"远程扩大权限"。
///
/// 变化面被严格限制在「本机已批准的旧值 → 本机新值」，不会把拒绝变成放行以外的
/// 任何语义。真正防止越界的仍是 `allows_target` 的精确匹配。
pub fn policy() -> UiaScopePolicy {
    #[cfg(windows)]
    {
        let enabled = crate::remote::codex_uia_send::candidate_enabled();
        if let Some((scope, _)) = STARTUP_SCOPE.get() {
            return UiaScopePolicy::Active(scope.clone());
        }
        #[cfg(test)]
        return scope_from_values(
            enabled,
            std::env::var("TUVIS_CODEX_UIA_THREADS").ok().as_deref(),
        );
        #[cfg(not(test))]
        if enabled {
            UiaScopePolicy::Invalid("uia_scope_unverified_startup".into())
        } else {
            UiaScopePolicy::Absent
        }
    }
    #[cfg(not(windows))]
    {
        UiaScopePolicy::Absent
    }
}

/// 只读结构取证工具的本机批准范围（2026-12-03，任务 1.2）。
///
/// # 为什么要独立于候选 `STARTUP_SCOPE`
///
/// 只读取证工具（`uia_smoke --capture-raw` / `--content-structure`）由用户手工
/// 在终端启动，不是候选服务进程；它不该要求候选开关、隔离数据根或手机票据。
/// 但它同样不能"默认允许"：必须显式给出本机批准标记，且批准名单仍是**恰好
/// 两条既有测试线程**（与候选同一套 UUID 形状校验）。
///
/// # 授予的能力
///
/// * 只读采样当前前台官方 Codex 窗口的结构事实；
/// * 把脱敏帧写到调用方显式给出的路径。
///
/// **不**授予写入、导航、置前、滚动、填稿或清稿；也不参与任何写资格判定。
pub fn local_read_scope() -> UiaScopePolicy {
    let enabled = std::env::var("TUVIS_CODEX_UIA_READ_PROBE").as_deref() == Ok("1");
    if !enabled {
        return UiaScopePolicy::Absent;
    }
    scope_from_values(
        true,
        std::env::var("TUVIS_CODEX_UIA_THREADS").ok().as_deref(),
    )
}

/// 只读工具是否获准在本机采集结构事实。
pub fn read_probe_allowed() -> bool {
    matches!(local_read_scope(), UiaScopePolicy::Active(_))
}

/// 只读工具目标线程是否在本机批准范围内（结构与候选同一套名单）。
pub fn read_probe_allows_target(thread_id: &str) -> bool {
    match local_read_scope() {
        UiaScopePolicy::Active(scope) => scope.allows(thread_id),
        UiaScopePolicy::Absent | UiaScopePolicy::Invalid(_) => false,
    }
}

/// 目标线程是否获准作为 UIA 写入目标。
///
/// `Absent`（候选未开）返回 `false`：没有显式批准就不接受 UIA 写入——这是
/// fail-closed，不是"没限制"。
pub fn allows_target(thread_id: &str) -> bool {
    match policy() {
        UiaScopePolicy::Active(scope) => scope.allows(thread_id),
        UiaScopePolicy::Absent | UiaScopePolicy::Invalid(_) => false,
    }
}

/// 目标线程的旁路线（复合核对用）。
pub fn side_line_for(thread_id: &str) -> Option<String> {
    match policy() {
        UiaScopePolicy::Active(scope) => scope.side_line(thread_id).map(str::to_string),
        UiaScopePolicy::Absent | UiaScopePolicy::Invalid(_) => None,
    }
}

/// 是否必须封闭附件上传入口。
///
/// 只在 UIA 候选**确实启用**时返回 true：候选关闭（`Absent`）时普通 Windows
/// 构建的上传行为必须完全不变。配置非法的候选一样封闭（fail-closed）。
pub fn blocks_attachment_upload() -> bool {
    !matches!(policy(), UiaScopePolicy::Absent)
}

/// 候选必须使用显式、可核验的独立数据根；共享日用根可能读写用户真实账本。
/// 仅 debug 构建消费 TUVIS_HOME，路径和日用主目录都须可规范化以排除别名；
/// 无法取得证据时拒绝，不能将隔离当作默认成立。
pub fn candidate_data_root_isolated() -> Result<(), &'static str> {
    let not_isolated = "uia_data_root_not_isolated";
    if !cfg!(debug_assertions) {
        return Err(not_isolated);
    }
    let root = std::env::var_os("TUVIS_HOME")
        .filter(|value| !value.is_empty())
        .ok_or(not_isolated)?;
    let root = std::fs::canonicalize(root).map_err(|_| not_isolated)?;
    let home = dirs::home_dir().ok_or(not_isolated)?;
    let home = std::fs::canonicalize(home).map_err(|_| not_isolated)?;
    if !root.is_dir() || root == home || root.starts_with(home.join(".tuvis")) {
        return Err(not_isolated);
    }
    #[cfg(windows)]
    if STARTUP_SCOPE
        .get()
        .is_some_and(|(_, frozen)| *frozen != root)
    {
        return Err(not_isolated);
    }
    // 若候选的 .tuvis 已存在，也要排除它指向日用账本目录的链接。
    let candidate_data = root.join(".tuvis");
    match std::fs::symlink_metadata(&candidate_data) {
        Ok(_) => {
            let candidate_data = std::fs::canonicalize(candidate_data).map_err(|_| not_isolated)?;
            let daily_data = home.join(".tuvis");
            match std::fs::symlink_metadata(&daily_data) {
                Ok(_)
                    if candidate_data
                        == std::fs::canonicalize(&daily_data).map_err(|_| not_isolated)? =>
                {
                    return Err(not_isolated);
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(not_isolated),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(not_isolated),
    }
    Ok(())
}

/// 当前实际装配的读取能力。生产静态资格只由它决定，不由客户端或测试开关决定。
///
/// * `TargetBuildUnverified`：没有目标构建的授权结构样本回放，生产读取器不能
///   证明消息容器角色/底边/缺口 → 新写动作必须返回 `uia_thread_proof_unavailable`；
/// * `SyntheticReplay`：仅由测试进程显式注入的离线回放装配，用于验证票据与
///   编排顺序，**没有**任何客户端入口，也不会在非测试构建里存在。
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum AssembledReadCapability {
    TargetBuildUnverified = 0,
    SyntheticReplay = 1,
}

static ASSEMBLED_READ_CAPABILITY: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(AssembledReadCapability::TargetBuildUnverified as u8);

fn assembled_read_capability() -> AssembledReadCapability {
    if ASSEMBLED_READ_CAPABILITY.load(std::sync::atomic::Ordering::Relaxed)
        == AssembledReadCapability::SyntheticReplay as u8
    {
        AssembledReadCapability::SyntheticReplay
    } else {
        AssembledReadCapability::TargetBuildUnverified
    }
}

/// 现有真实提供方尚不能证明消息结构和底边。配置和手机请求都不能放宽。
/// 只有显式注入的离线回放装配可以在测试进程里放行；生产默认值永远是
/// `TargetBuildUnverified`，非测试构建里连设置入口都不存在。
///
/// T5 5.4：`uia-e2e` 测试宿主（真实候选 router + 脚本化桌面 provider）与
/// 进程内测试同级，仅该测试特性可设置；候选/发行构建不含本入口。
#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
pub(crate) fn set_synthetic_http_proof(enabled: bool) {
    ASSEMBLED_READ_CAPABILITY.store(
        if enabled {
            AssembledReadCapability::SyntheticReplay as u8
        } else {
            AssembledReadCapability::TargetBuildUnverified as u8
        },
        std::sync::atomic::Ordering::SeqCst,
    );
}

/// 新动作的静态写入资格。
///
/// 判定顺序：
/// 1. 测试进程显式装配的离线回放能力（仅 `cfg(all(windows, test))` 可设置）；
/// 2. 实际装配、且适用于**目标构建**的生产结构读取能力（见
///    `codex_desktop_uia_windows::real::production_structure_reader_available`）。
///
/// 2026-12-02 现状：目标构建没有授权结构样本（容器父子关系、控件层角色、
/// 独立底边、虚拟化缺口均只有合成反例），第 2 项为 false，因此生产分支
/// 继续返回 `uia_thread_proof_unavailable`。不能用正文角色字样、删除第三线程
/// 排除或放宽分类器来改变该结论。
#[cfg(windows)]
pub(crate) fn new_write_proof_refusal() -> Option<&'static str> {
    if assembled_read_capability() == AssembledReadCapability::SyntheticReplay {
        return None;
    }
    if crate::services::codex_desktop_uia_windows::real::registered_profile_matches_unique_host() {
        return None;
    }
    Some("uia_thread_proof_unavailable")
}

/// 资格拒绝码（`None` = 通过）。
pub fn qualification_refusal(thread_id: &str) -> Option<&'static str> {
    match policy() {
        UiaScopePolicy::Active(scope) if scope.allows(thread_id) => {
            candidate_data_root_isolated().err()
        }
        UiaScopePolicy::Active(_) => Some("uia_target_not_approved"),
        UiaScopePolicy::Absent => Some("uia_candidate_disabled"),
        UiaScopePolicy::Invalid(_) => Some("uia_scope_invalid"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_candidate_is_absent_and_rejects_targets() {
        assert_eq!(
            scope_from_values(false, Some("a,b")),
            UiaScopePolicy::Absent
        );
    }

    #[test]
    fn exactly_two_distinct_threads_activate_scope() {
        const A: &str = "01a17628-1111-7def-8123-000000000001";
        const B: &str = "01a17628-1111-7def-8123-000000000002";
        let UiaScopePolicy::Active(scope) = scope_from_values(true, Some(&format!(" {A} , {B} ")))
        else {
            panic!("应启用");
        };
        assert!(scope.allows(A));
        assert!(scope.allows(B));
        assert!(!scope.allows("t-c"));
        assert_eq!(scope.side_line(A), Some(B));
        assert_eq!(scope.side_line(B), Some(A));
        assert_eq!(scope.side_line("t-c"), None);
    }

    #[test]
    fn missing_empty_single_or_three_threads_are_invalid() {
        for raw in [None, Some(""), Some("   "), Some("only-one")] {
            assert!(
                matches!(scope_from_values(true, raw), UiaScopePolicy::Invalid(_)),
                "raw={raw:?} 应判非法"
            );
        }
        assert!(matches!(
            scope_from_values(true, Some("a,b,c")),
            UiaScopePolicy::Invalid(_)
        ));
    }

    #[test]
    fn empty_component_and_noncanonical_thread_ids_are_rejected() {
        const A: &str = "01a17628-1111-7def-8123-000000000001";
        const B: &str = "01a17628-1111-7def-8123-000000000002";
        for raw in [
            format!("{A},,{B}"),
            format!("{A},"),
            format!("{A},{}", B.to_uppercase()),
            format!("{A},../b"),
        ] {
            assert!(
                matches!(
                    scope_from_values(true, Some(&raw)),
                    UiaScopePolicy::Invalid(_)
                ),
                "{raw}"
            );
        }
    }

    #[test]
    fn duplicate_thread_is_invalid() {
        assert!(matches!(
            scope_from_values(
                true,
                Some("01a17628-1111-7def-8123-000000000001,01a17628-1111-7def-8123-000000000001")
            ),
            UiaScopePolicy::Invalid(_)
        ));
    }

    #[test]
    fn attachment_upload_blocked_only_when_candidate_active_or_invalid() {
        // 候选关闭时绝不改变普通构建的上传行为。
        assert!(!matches!(
            scope_from_values(false, None),
            UiaScopePolicy::Active(_)
        ));
        // 候选开启但配置缺失 = Invalid：必须封闭（fail-closed）。
        assert!(matches!(
            scope_from_values(true, None),
            UiaScopePolicy::Invalid(_)
        ));
        // 合法配置 = Active：同样封闭。
        assert!(matches!(
            scope_from_values(
                true,
                Some("01a17628-1111-7def-8123-000000000001,01a17628-1111-7def-8123-000000000002")
            ),
            UiaScopePolicy::Active(_)
        ));
    }

    #[test]
    fn qualification_refusal_distinguishes_missing_config_from_not_approved() {
        // Invalid（候选开但没配）与 Active 但线程不在名单，必须是不同的码：
        // 前者说明验收环境没配好，后者说明目标越界。
        assert_eq!(
            qualification_refusal("x"),
            Some(match policy() {
                UiaScopePolicy::Active(_) => "uia_target_not_approved",
                UiaScopePolicy::Absent => "uia_candidate_disabled",
                UiaScopePolicy::Invalid(_) => "uia_scope_invalid",
            })
        );
    }

    const A_ONLY_A: &str = "01a17628-1111-7def-8123-000000000001";
    const A_ONLY_B: &str = "01a17628-1111-7def-8123-000000000002";

    fn active_scope() -> UiaScopePolicy {
        UiaScopePolicy::Active(UiaScope {
            threads: [A_ONLY_A.to_string(), A_ONLY_B.to_string()],
        })
    }

    #[test]
    fn a_only_is_off_when_candidate_disabled_regardless_of_value() {
        // 候选没开时 `TUVIS_CODEX_UIA_A_ONLY=1` 也不能生效——普通构建行为不变。
        for value in [None, Some("1"), Some(""), Some("garbage")] {
            assert_eq!(
                a_only_policy_from_values(false, value, &active_scope()),
                AOnlyPolicy::Off,
                "value={value:?}"
            );
        }
    }

    #[test]
    fn a_only_unset_is_off_and_blank_is_invalid() {
        // 只有未设置才是 Off：空串/纯空白是"已设置但非法"，必须 fail-closed。
        assert_eq!(
            a_only_policy_from_values(true, None, &active_scope()),
            AOnlyPolicy::Off
        );
        for value in ["", " ", "   ", "\t"] {
            assert_eq!(
                a_only_policy_from_values(true, Some(value), &active_scope()),
                AOnlyPolicy::Invalid(A_ONLY_VALUE_INVALID),
                "value={value:?}"
            );
        }
    }

    #[test]
    fn a_only_value_one_activates_first_approved_thread() {
        // 唯一写目标固定为批准顺序的第一条（A）；B 仍只作旁路核对。
        assert_eq!(
            a_only_policy_from_values(true, Some("1"), &active_scope()),
            AOnlyPolicy::Active {
                target: A_ONLY_A.to_string()
            }
        );
    }

    #[test]
    fn a_only_value_one_requires_exactly_two_valid_threads() {
        for scope in [
            UiaScopePolicy::Absent,
            UiaScopePolicy::Invalid("uia_scope_missing_threads".to_string()),
        ] {
            assert_eq!(
                a_only_policy_from_values(true, Some("1"), &scope),
                AOnlyPolicy::Invalid(A_ONLY_SCOPE_INVALID)
            );
        }
    }

    #[test]
    fn a_only_other_values_are_invalid() {
        // 精确匹配：不 trim、不忽略大小写、不接受任何近似写法。
        for value in [
            "0", "01", "1 ", " 1", " 1 ", "true", "TRUE", "True", "yes", "on", "2", "１",
        ] {
            assert_eq!(
                a_only_policy_from_values(true, Some(value), &active_scope()),
                AOnlyPolicy::Invalid(A_ONLY_VALUE_INVALID),
                "value={value:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_only_non_unicode_value_is_invalid_not_unset() {
        use std::os::windows::ffi::OsStringExt;
        // 未配对代理项：已设置但不是合法 Unicode，不能当成"未设置"放行。
        let raw = std::ffi::OsString::from_wide(&[0xD800]);
        assert_eq!(
            a_only_policy_from_os_value(true, Some(raw.as_os_str()), &active_scope()),
            AOnlyPolicy::Invalid(A_ONLY_VALUE_INVALID)
        );
    }

    #[test]
    fn a_only_refusal_only_allows_the_approved_first_thread() {
        let active = AOnlyPolicy::Active {
            target: A_ONLY_A.to_string(),
        };
        assert_eq!(a_only_refusal_for(&active, A_ONLY_A), None);
        assert_eq!(
            a_only_refusal_for(&active, A_ONLY_B),
            Some(A_ONLY_TARGET_NOT_CURRENT)
        );
        assert_eq!(
            a_only_refusal_for(&active, "unknown-thread"),
            Some(A_ONLY_TARGET_NOT_CURRENT)
        );
        // Off：既有 A/B 语义完全不变。
        assert_eq!(a_only_refusal_for(&AOnlyPolicy::Off, A_ONLY_B), None);
        // Invalid：一律 fail-closed，且保留固定原因码。
        assert_eq!(
            a_only_refusal_for(&AOnlyPolicy::Invalid(A_ONLY_SCOPE_INVALID), A_ONLY_A),
            Some(A_ONLY_SCOPE_INVALID)
        );
        assert_eq!(
            a_only_refusal_for(&AOnlyPolicy::Invalid(A_ONLY_VALUE_INVALID), A_ONLY_A),
            Some(A_ONLY_VALUE_INVALID)
        );
    }
}
