//! 普通 Windows debug 的**可信语义证据装载**（计划 Task 3「登记与对外契约」）。
//!
//! 信任边界与纪律：
//! * 证据只从**固定本地路径**
//!   `%LOCALAPPDATA%\Tuvis\CodexOrdinaryNativeDev\evidence-v1.json` 读取；
//! * 运行端只做**只读**校验（格式、代际、操作、F、撤销标记）；损坏 / 缺失 /
//!   撤销一律按「未取得证据」处理（只限制写能力，不影响只读正文）；
//! * **没有** HTTP / WebView / 远程请求 / 环境路径能让普通动作自动写入准入记录；
//! * 测试构建**恒为空**（缺失即 pending），绝不读真实 `%LOCALAPPDATA%`。
//!
//! 写入与撤销只在离线脚本 `scripts/register-ordinary-queue-evidence.mjs` 里由
//! 本地操作者执行；本模块不写文件。

use crate::remote::ordinary_dev_native_send::capability::{
    SemanticEvidence, CONTRACT_RULE_VERSION,
};

/// 证据文件相对平台应用数据根目录的固定位置（与登记脚本逐字一致）。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) const EVIDENCE_RELATIVE_PATH: &str = r"Tuvis\CodexOrdinaryNativeDev\evidence-v1.json";
#[cfg(target_os = "macos")]
pub(crate) const EVIDENCE_RELATIVE_PATH: &str =
    "Library/Application Support/Tuvis/CodexOrdinaryNativeDev/evidence-v1.json";

/// 证据文件格式版本（与登记脚本 `schemaVersion` 一致）。
pub(crate) const EVIDENCE_SCHEMA_VERSION: u32 = 1;

/// 证据文件的最小持久形状（只用于运行端**只读**解析与校验）。
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct EvidenceFile {
    pub schema_version: u32,
    pub records: Vec<EvidenceRecord>,
}

/// 一条已登记记录（与脚本写出的形状对齐）。
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct EvidenceRecord {
    pub operation: String,
    pub scope: String,
    pub rule_version: u32,
    pub observed_at: String,
    pub fingerprint: String,
    pub argv_hash: String,
    pub storage_hash: String,
    pub formal_hash: String,
    #[serde(default)]
    pub revoked: bool,
    pub attempt_count: i64,
    pub receipt_matched: bool,
    pub same_generation: bool,
    pub exact_user_count: i64,
    pub same_turn_reply: bool,
    pub task_complete: bool,
    pub inflight_after: i64,
    pub verdict: String,
    #[serde(default)]
    pub diagnostics: Option<serde_json::Value>,
}

impl EvidenceRecord {
    /// 是否构成本操作的**有效写证据**：结构事实全成立、未撤销、同规则代际。
    ///
    /// 只做结构校验；与本次契约的 F 比对由 `capability::evaluate_one` 完成。
    fn is_usable(&self) -> bool {
        !self.revoked
            && self.rule_version == CONTRACT_RULE_VERSION
            && self.operation == "enqueue_loaded_idle_text"
            && self.verdict == "verified"
            && self.attempt_count == 1
            && self.receipt_matched
            && self.same_generation
            && self.exact_user_count == 1
            && self.same_turn_reply
            && self.task_complete
            && self.inflight_after == 0
            && !self.fingerprint.is_empty()
            // scope 必须与本形态**逐字**一致（与登记脚本 `REQUIRED_SCOPE` 同口径）；
            // 运行端不能比脚本宽，否则「脚本严、运行松」可被绕过。
            && self.scope == REQUIRED_SCOPE
            // observedAt 必须是 ISO-8601 UTC（`YYYY-MM-DDTHH:MM:SSZ`）。
            && is_iso_utc_seconds(&self.observed_at)
    }

    /// 投影成策略层的证据（供 `evaluate_*` 消费）。
    fn to_semantic(&self) -> SemanticEvidence {
        SemanticEvidence {
            operation: self.operation.clone(),
            fingerprint: self.fingerprint.clone(),
            argv_hash: Some(self.argv_hash.clone()),
            storage_hash: Some(self.storage_hash.clone()),
            formal_hash: Some(self.formal_hash.clone()),
            revoked: self.revoked,
            rule_version: self.rule_version,
        }
    }
}

/// 本形态的**唯一** scope 串（与 `scripts/register-ordinary-queue-evidence.mjs`
/// 的 `REQUIRED_SCOPE` 逐字一致）。运行端与登记端必须同口径，否则「脚本严、
/// 运行松」可被绕过。
#[cfg(windows)]
pub(crate) const REQUIRED_SCOPE: &str =
    "windows/codex-desktop-app/same-package-cli-queue/loaded-idle-original-thread/text";
#[cfg(target_os = "macos")]
pub(crate) const REQUIRED_SCOPE: &str =
    "macos/codex-desktop-app/same-package-cli-queue/loaded-idle-original-thread/text";

/// 严格 ISO-8601 UTC 秒级时间戳（`YYYY-MM-DDTHH:MM:SSZ`）。
///
/// 不接受毫秒、时区偏移或其它写法：证据契约只定义这一种形态。
fn is_iso_utc_seconds(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 20 {
        return false;
    }
    let digits_at = |index: usize, count: usize| {
        bytes
            .get(index..index + count)
            .is_some_and(|slice| slice.iter().all(u8::is_ascii_digit))
    };
    // YYYY-MM-DDTHH:MM:SSZ
    digits_at(0, 4)
        && bytes[4] == b'-'
        && digits_at(5, 2)
        && bytes[7] == b'-'
        && digits_at(8, 2)
        && bytes[10] == b'T'
        && digits_at(11, 2)
        && bytes[13] == b':'
        && digits_at(14, 2)
        && bytes[16] == b':'
        && digits_at(17, 2)
        && bytes[19] == b'Z'
}

/// 运行端装载结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EvidenceLoad {
    /// 无证据文件（未登记）⇒ 写能力待取证。
    Absent,
    /// 有一份结构完整、可用于本操作的记录。
    Usable(SemanticEvidence),
    /// 记录在场但不可用（撤销/损坏/事实不全）⇒ 写能力仍拒绝，诊断区分原因。
    Unusable(&'static str),
}

impl EvidenceLoad {
    /// 供策略层消费（仅 `Usable` 给出证据）。
    pub(crate) fn semantic(&self) -> Option<&SemanticEvidence> {
        match self {
            Self::Usable(evidence) => Some(evidence),
            _ => None,
        }
    }
}

/// 解析并校验证据文件内容（**纯函数**，不碰文件系统）。
///
/// 兼容入口：无「当前 F」可用时只做结构校验（脚本 / 诊断），不参与授权。
#[allow(dead_code)]
pub(crate) fn parse_evidence(json: &str) -> EvidenceLoad {
    parse_evidence_for_optional(json, None)
}

/// 按 `(operation, current_fingerprint)` 检索（运行端唯一授权入口）。
pub(crate) fn parse_evidence_for(json: &str, current_fingerprint: &str) -> EvidenceLoad {
    parse_evidence_for_optional(json, Some(current_fingerprint))
}

/// 检索规则（契约演进友好，且撤销是**强**事实）：
///
/// * 结构损坏 / schema 不符 ⇒ `Unusable("evidence_corrupted")`；
/// * 文件里没有本操作的任何记录 ⇒ `Absent`；
/// * 只有**其它 F** 的记录（无当前 F）⇒ `Absent`（旧契约证据及旧 F 的撤销
///   都不牵连当前未登记的新契约）；
/// * 当前 F 有记录且其中任一条 `revoked` ⇒ `Unusable("evidence_revoked")`
///   （撤销只作用于同一 `(operation, F)`，不牵连其它 F）；
/// * 当前 F 有可用记录 ⇒ `Usable`；有记录但全部结构不全 ⇒ `Unusable("evidence_corrupted")`。
fn parse_evidence_for_optional(json: &str, current_fingerprint: Option<&str>) -> EvidenceLoad {
    let file: EvidenceFile = match serde_json::from_str(json) {
        Ok(file) => file,
        Err(_) => return EvidenceLoad::Unusable("evidence_corrupted"),
    };
    if file.schema_version != EVIDENCE_SCHEMA_VERSION {
        return EvidenceLoad::Unusable("evidence_corrupted");
    }
    if file.records.is_empty() {
        return EvidenceLoad::Absent;
    }
    let operation = "enqueue_loaded_idle_text";
    // 只看本操作的记录：其它操作的记录与本写能力无关。
    let same_operation: Vec<&EvidenceRecord> = file
        .records
        .iter()
        .filter(|record| record.operation == operation)
        .collect();
    if same_operation.is_empty() {
        return EvidenceLoad::Absent;
    }
    let Some(current) = current_fingerprint else {
        // 无当前 F：退回「取第一条可用记录」的旧行为，仅供诊断 / 脚本使用。
        return same_operation
            .iter()
            .find(|record| record.is_usable())
            .map(|record| EvidenceLoad::Usable(record.to_semantic()))
            .unwrap_or(EvidenceLoad::Absent);
    };
    let for_current: Vec<&EvidenceRecord> = same_operation
        .iter()
        .copied()
        .filter(|record| record.fingerprint == current)
        .collect();
    if for_current.is_empty() {
        return EvidenceLoad::Absent;
    }
    // 撤销只作用于同一 (operation, F)。
    if for_current.iter().any(|record| record.revoked) {
        return EvidenceLoad::Unusable("evidence_revoked");
    }
    for_current
        .iter()
        .find(|record| record.is_usable())
        .map(|record| EvidenceLoad::Usable(record.to_semantic()))
        .unwrap_or(EvidenceLoad::Unusable("evidence_corrupted"))
}

/// 测试注入缝：显式安装的证据（`None` = 按 `load_for_runtime` 的测试语义恒空）。
#[cfg(test)]
static INJECTED_EVIDENCE: std::sync::Mutex<Option<EvidenceLoad>> = std::sync::Mutex::new(None);

/// 测试：安装/清除注入证据（`None` = 清除，回到「无证据」）。
#[cfg(test)]
pub(crate) fn install_test_evidence(load: Option<EvidenceLoad>) {
    *INJECTED_EVIDENCE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = load;
}

/// 随正式版内置的已实机验证契约证据（仅保存契约指纹，不锁版本号或制品哈希）。
///
/// 运行期仍会对官方签名宿主、包内 CLI、实时 `argv` / `queue_1.sqlite` schema /
/// `formal` 契约做完整只读核验；一旦上游改变契约指纹，本表不再命中，自动 fail-closed。
/// 本机 `evidence-v1.json` 若存在同指纹的 `revoked` 或损坏记录，一律优先覆盖内置项。
#[derive(Debug, Clone, Copy)]
struct BuiltinEvidenceRecord {
    operation: &'static str,
    rule_version: u32,
    fingerprint: &'static str,
    argv_hash: &'static str,
    storage_hash: &'static str,
    formal_hash: &'static str,
}

const BUILTIN_VERIFIED_EVIDENCE: &[BuiltinEvidenceRecord] = &[BuiltinEvidenceRecord {
    operation: "enqueue_loaded_idle_text",
    rule_version: 1,
    fingerprint: "60570621396997a2254fe856a15682b0fbd39d6f969fd651b63e0aa99c7988e9",
    argv_hash: "09555f71b677683c32dc64083bf449d979df47c216cc26f11eb68cb1f82d2951",
    storage_hash: "d81d1e3fcda00941e1263e8701e4042de79f48263e0a6e1bda910acaa19ceb9e",
    formal_hash: "c84f83500e9a7e308a6060aeac78c5099b0b8327860d981407b1fd341817c009",
}];

/// 仅当当前契约指纹与内置已验证记录**逐字一致**且规则代际相符时返回可用证据。
#[allow(dead_code)]
pub(crate) fn lookup_builtin_evidence(current_fingerprint: Option<&str>) -> EvidenceLoad {
    let Some(current) = current_fingerprint else {
        return EvidenceLoad::Absent;
    };
    let Some(record) = BUILTIN_VERIFIED_EVIDENCE.iter().find(|entry| {
        entry.operation == "enqueue_loaded_idle_text"
            && entry.rule_version == CONTRACT_RULE_VERSION
            && entry.fingerprint == current
    }) else {
        return EvidenceLoad::Absent;
    };
    EvidenceLoad::Usable(SemanticEvidence {
        operation: record.operation.to_string(),
        fingerprint: record.fingerprint.to_string(),
        argv_hash: Some(record.argv_hash.to_string()),
        storage_hash: Some(record.storage_hash.to_string()),
        formal_hash: Some(record.formal_hash.to_string()),
        revoked: false,
        rule_version: record.rule_version,
    })
}

/// 合并本机证据与内置已验证证据：
/// * 本机 `Usable` 优先；
/// * 本机 `Unusable`（撤销 / 损坏）**必须**覆盖内置项（fail-closed）；
/// * 仅当本机 `Absent`（文件缺失或无当前指纹条目）时回退内置记录。
#[allow(dead_code)]
pub(crate) fn resolve_runtime_evidence(
    local: EvidenceLoad,
    current_fingerprint: Option<&str>,
) -> EvidenceLoad {
    match local {
        EvidenceLoad::Usable(evidence) => EvidenceLoad::Usable(evidence),
        EvidenceLoad::Unusable(code) => EvidenceLoad::Unusable(code),
        EvidenceLoad::Absent => lookup_builtin_evidence(current_fingerprint),
    }
}

/// 装载当前运行态的证据（生产读固定路径并合并内置已验证指纹；测试默认恒为空）。
pub(crate) fn load_for_runtime(current_fingerprint: Option<&str>) -> EvidenceLoad {
    #[cfg(test)]
    let _ = current_fingerprint;
    #[cfg(test)]
    {
        // 测试构建：优先注入；**绝不**读真实 `%LOCALAPPDATA%`。
        // 注入值已由用例自行选定，不再按 F 过滤。
        if let Some(load) = INJECTED_EVIDENCE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            return load;
        }
        EvidenceLoad::Absent
    }
    #[cfg(all(not(test), windows))]
    {
        let local = match std::env::var_os("LOCALAPPDATA") {
            Some(base) => {
                let path = std::path::PathBuf::from(base).join(EVIDENCE_RELATIVE_PATH);
                load_from_windows_path(&path, current_fingerprint)
            }
            None => EvidenceLoad::Absent,
        };
        resolve_runtime_evidence(local, current_fingerprint)
    }
    #[cfg(all(not(test), target_os = "macos"))]
    {
        let local = match std::env::var_os("HOME") {
            Some(home) => {
                let path = std::path::PathBuf::from(home).join(EVIDENCE_RELATIVE_PATH);
                load_from_macos_path(&path, current_fingerprint)
            }
            None => EvidenceLoad::Absent,
        };
        resolve_runtime_evidence(local, current_fingerprint)
    }
}

/// macOS 固定路径安全读取：逐段禁符号链接、`O_RDONLY | O_NOFOLLOW`、
/// `fstat` 校验 `st_uid == geteuid()` 且 `(st_mode & 0o022) == 0`。
#[cfg(all(not(test), target_os = "macos"))]
fn load_from_macos_path(path: &std::path::Path, current_fingerprint: Option<&str>) -> EvidenceLoad {
    use std::ffi::CString;
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};

    if !path.is_absolute() {
        return EvidenceLoad::Unusable("evidence_corrupted");
    }
    let mut cur = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::RootDir => {
                cur.push("/");
                continue;
            }
            std::path::Component::Normal(part) => cur.push(part),
            _ => return EvidenceLoad::Unusable("evidence_corrupted"),
        }
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return EvidenceLoad::Unusable("evidence_corrupted");
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return EvidenceLoad::Absent;
            }
            Err(_) => return EvidenceLoad::Unusable("evidence_corrupted"),
        }
    }

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return EvidenceLoad::Unusable("evidence_corrupted");
    };
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return if err.kind() == std::io::ErrorKind::NotFound {
            EvidenceLoad::Absent
        } else {
            EvidenceLoad::Unusable("evidence_corrupted")
        };
    }
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(file.as_raw_fd(), &mut st) } != 0 {
        return EvidenceLoad::Unusable("evidence_corrupted");
    }
    let euid = unsafe { libc::geteuid() };
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG
        || st.st_uid != euid
        || (st.st_mode & 0o022) != 0
        || (st.st_size.max(0) as u64) > EVIDENCE_MAX_BYTES
    {
        return EvidenceLoad::Unusable("evidence_corrupted");
    }
    let mut bytes = Vec::new();
    if file
        .take(EVIDENCE_MAX_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > EVIDENCE_MAX_BYTES
    {
        return EvidenceLoad::Unusable("evidence_corrupted");
    }
    let Ok(content) = String::from_utf8(bytes) else {
        return EvidenceLoad::Unusable("evidence_corrupted");
    };
    match current_fingerprint {
        Some(fp) => parse_evidence_for(&content, fp),
        None => parse_evidence(&content),
    }
}

/// 从显式路径读取并校验证据（Windows 安全边界集中在此，便于隔离测试）。
///
/// 四道边界（任一不满足 ⇒ 按损坏拒绝，不读、不信任）：
///  ① `codex_home` 式父链与文件本身**逐段**无重解析点（用 `file_attributes()`
///     的 `FILE_ATTRIBUTE_REPARSE_POINT` 判定，`is_symlink()` 覆盖不全）；
///  ② 以 `FILE_FLAG_OPEN_REPARSE_POINT` 打开**句柄**，再从同一句柄复核属性
///     （元数据检查与实际读取来自同一对象，堵住「检查后替换」窗口）；
///  ③ 必须是普通文件且大小有上限；
///  ④ 文件所有者 SID 必须等于当前进程用户 token SID。
///
/// **不存在 ⇒ `Absent`**（未登记），不得误报成损坏——首次使用是正常状态。
#[cfg(all(not(test), windows))]
fn load_from_windows_path(
    path: &std::path::Path,
    current_fingerprint: Option<&str>,
) -> EvidenceLoad {
    match path_chain_reparse_state(path) {
        PathReparseState::Plain => {}
        PathReparseState::Missing => return EvidenceLoad::Absent,
        PathReparseState::ReparseOrInaccessible => {
            return EvidenceLoad::Unusable("evidence_corrupted")
        }
    }
    let handle = match open_readonly_no_follow(path) {
        Ok(handle) => handle,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return EvidenceLoad::Absent,
        Err(_) => return EvidenceLoad::Unusable("evidence_corrupted"),
    };
    // 同一句柄复核：普通文件、无重解析点、大小上限。
    let metadata = match handle.metadata() {
        Ok(metadata) => metadata,
        Err(_) => return EvidenceLoad::Unusable("evidence_corrupted"),
    };
    if has_reparse_attribute(&metadata)
        || !metadata.is_file()
        || metadata.len() > EVIDENCE_MAX_BYTES
    {
        return EvidenceLoad::Unusable("evidence_corrupted");
    }
    if !owner_matches_process_user(&handle) {
        return EvidenceLoad::Unusable("evidence_corrupted");
    }
    match read_file_bounded(&handle, metadata.len()) {
        // B2（最终审查）：必须按**当前契约 F** 选记录。用 `parse_evidence`
        // （传 None）会取「同操作第一条可用记录」——登记脚本把新记录追加在
        // 尾部，因此契约演进后（[F1, F2]）仍会返回旧的 F1，导致 F1 != F2
        // 永久拒绝发送。同 F 多条时也失去撤销优先语义。
        Ok(text) => match current_fingerprint {
            Some(fingerprint) => parse_evidence_for(&text, fingerprint),
            None => parse_evidence(&text),
        },
        Err(()) => EvidenceLoad::Unusable("evidence_corrupted"),
    }
}

/// 路径链的重解析点判定结果（三态：干净 / 不存在 / 可疑）。
#[cfg(not(test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathReparseState {
    /// 全部存在且无重解析点。
    Plain,
    /// 链上某个分量不存在（含文件本身不存在）。
    Missing,
    /// 存在重解析点，或元数据不可读（不可证）。
    ReparseOrInaccessible,
}

/// 句柄对象的**所有者 SID** 是否等于当前进程用户 token 的 SID。
///
/// 只回答「这份证据是不是本用户写的」；取不到任一侧 SID ⇒ `false`（不可证即拒绝）。
/// 实现自包含（不依赖其它服务的模块门），与 `dsh_control::windows_security`
/// 的同名做法保持同一原语（`GetTokenInformation` + `GetSecurityInfo` + RAII 释放）。
#[cfg(all(not(test), windows))]
fn owner_matches_process_user(file: &std::fs::File) -> bool {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct OwnedToken(HANDLE);
    impl Drop for OwnedToken {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
    struct OwnedLocal(windows::core::PWSTR);
    impl Drop for OwnedLocal {
        fn drop(&mut self) {
            let _ = unsafe { LocalFree(Some(HLOCAL(self.0 .0.cast()))) };
        }
    }
    struct OwnedDescriptor(PSECURITY_DESCRIPTOR);
    impl Drop for OwnedDescriptor {
        fn drop(&mut self) {
            let _ = unsafe { LocalFree(Some(HLOCAL(self.0 .0))) };
        }
    }

    // ① 当前进程用户 SID（转成规范字符串，便于比较且不跨 unsafe 持句柄）。
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let token = OwnedToken(token);
    let mut size = 0u32;
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut size) };
    if size < size_of::<TOKEN_USER>() as u32 || size > 1024 * 1024 {
        return false;
    }
    let words = (size as usize).div_ceil(size_of::<usize>());
    let mut buffer = vec![0usize; words];
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        )
    }
    .is_err()
    {
        return false;
    }
    let user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
    let mut current = windows::core::PWSTR::null();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut current) }.is_err() {
        return false;
    }
    let current = OwnedLocal(current);
    let Ok(current_sid) = (unsafe { current.0.to_string() }) else {
        return false;
    };

    // ② 文件所有者 SID。
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let status = unsafe {
        GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut descriptor),
        )
    };
    if status.is_err() {
        return false;
    }
    // 成功即接管描述符（即使 owner 无效也必须释放，防止早退泄漏）。
    let _descriptor = OwnedDescriptor(descriptor);
    if owner.is_invalid() {
        return false;
    }
    let mut owner_text = windows::core::PWSTR::null();
    if unsafe { ConvertSidToStringSidW(owner, &mut owner_text) }.is_err() {
        return false;
    }
    let owner_text = OwnedLocal(owner_text);
    match unsafe { owner_text.0.to_string() } {
        Ok(owner_sid) => owner_sid.eq_ignore_ascii_case(&current_sid),
        Err(_) => false,
    }
}

#[cfg(all(not(test), unix))]
fn owner_matches_process_user(file: &std::fs::File) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = file.metadata() else {
        return false;
    };
    meta.uid() == unsafe { libc::geteuid() }
}

/// 逐段检查路径链（含自身）是否无重解析点。
///
/// **区分 NotFound**：首次使用（文件或父目录尚未创建）是正常的 `Missing`，
/// 不能与「被重定向」的 `ReparseOrInaccessible` 混为一谈。
#[cfg(not(test))]
fn path_chain_reparse_state(path: &std::path::Path) -> PathReparseState {
    let mut missing = false;
    let mut current = Some(path);
    while let Some(candidate) = current {
        match std::fs::symlink_metadata(candidate) {
            Ok(metadata) => {
                // 必须先检查重解析属性：`is_symlink()` 只覆盖符号链接，
                // 目录联接（junction）等其它重解析点同样不可信。
                if has_reparse_attribute(&metadata) {
                    return PathReparseState::ReparseOrInaccessible;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // 继续向上检查父链（父链若干净，缺失本身不可疑）。
                missing = true;
            }
            Err(_) => return PathReparseState::ReparseOrInaccessible,
        }
        current = candidate.parent();
    }
    if missing {
        PathReparseState::Missing
    } else {
        PathReparseState::Plain
    }
}

/// 元数据是否带 `FILE_ATTRIBUTE_REPARSE_POINT`（Windows 全类型重解析点判据）。
#[cfg(not(test))]
fn has_reparse_attribute(metadata: &std::fs::Metadata) -> bool {
    metadata_is_reparse(metadata)
}

/// 以 `FILE_FLAG_OPEN_REPARSE_POINT` + 只读共享打开文件（不跟随重解析点）。
///
/// 返回真实 `io::Result`：调用方据 `NotFound` 与其它错误分别归类
/// （未登记 vs 不可证），不靠二次查询猜。
#[cfg(all(not(test), windows))]
fn open_readonly_no_follow(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

#[cfg(all(not(test), unix))]
fn open_readonly_no_follow(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

/// 证据文件大小上限（256 KiB）：正常文件只有数条记录，超限一律按损坏拒绝。
#[allow(dead_code)]
pub(crate) const EVIDENCE_MAX_BYTES: u64 = 256 * 1024;

/// 路径自身及全部父链**无重解析点**（逐段 `symlink_metadata`）。
///
/// 只做只读元数据检查；任何一段取不到元数据即视为不可证（返回 `false`）。
pub(crate) fn path_chain_has_no_reparse(path: &std::path::Path) -> bool {
    let mut current = Some(path);
    while let Some(candidate) = current {
        match std::fs::symlink_metadata(candidate) {
            Ok(metadata) => {
                // 用重解析属性判定（`is_symlink()` 覆盖不全：缺目录联接 junction）。
                if metadata_is_reparse(&metadata) || metadata.file_type().is_symlink() {
                    return false;
                }
            }
            Err(_) => return false,
        }
        current = candidate.parent();
    }
    true
}

/// 元数据是否带 Windows 重解析点属性（`FILE_ATTRIBUTE_REPARSE_POINT = 0x400`）。
///
/// 非 Windows 平台退化为 `is_symlink()` 判定。
fn metadata_is_reparse(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

/// 有界读取：最多读 `EVIDENCE_MAX_BYTES`，且读到的长度必须与校验过的元数据一致。
///
/// 用 `take` 而不是整文件 `read`：即使元数据被并发改写，读取也不会超过上限。
/// 传**已打开的句柄**（而非路径）：元数据校验与内容读取必须是同一对象。
#[allow(dead_code)]
fn read_file_bounded(file: &std::fs::File, expected_len: u64) -> Result<String, ()> {
    use std::io::Read;
    let mut bytes = Vec::new();
    if file
        .take(EVIDENCE_MAX_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Err(());
    }
    if bytes.len() as u64 > EVIDENCE_MAX_BYTES || bytes.len() as u64 != expected_len {
        return Err(());
    }
    String::from_utf8(bytes).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::ordinary_dev_native_send::capability::{
        argv_contract_hash, contract_fingerprint, formal_contract_hash, storage_contract_hash,
        StorageColumn, StorageContract, StorageMigration, StorageTable,
    };
    use crate::remote::ordinary_dev_native_send::probe::{
        canonical_argv_contract, canonical_formal_contract,
    };

    #[test]
    fn builtin_evidence_matches_real_live_contract_hashes() {
        let col =
            |name: &str, column_type: &str, not_null: bool, primary_key: bool| StorageColumn {
                name: name.into(),
                column_type: column_type.into(),
                not_null,
                primary_key,
                default_value: None,
                primary_key_order: primary_key.then_some(1),
            };
        let storage = StorageContract {
            migrations: vec![
                StorageMigration {
                    version: 1,
                    description: "queued items".into(),
                    checksum: Some(
                        "cea113c9a74fe4ed12cf41951b57c66ca375a14a722ac28d41bc06a096ed3e1d777ac0710c5377e8cd75f645c99ca03c"
                            .into(),
                    ),
                },
                StorageMigration {
                    version: 2,
                    description: "queued thread revisions".into(),
                    checksum: Some(
                        "983a2b17b454feb00d7c221d7f556e900e7f9ade4aef395e854ed9093fa21237fd3fd93f99c66758b489c0f376f56570"
                            .into(),
                    ),
                },
            ],
            tables: vec![
                StorageTable {
                    name: "queued_items".into(),
                    columns: vec![
                        col("id", "TEXT", true, true),
                        col("thread_id", "TEXT", true, false),
                        col("payload_json", "TEXT", true, false),
                        col("queue_order", "INTEGER", true, false),
                        col("created_at_ms", "INTEGER", true, false),
                        col("updated_at_ms", "INTEGER", true, false),
                    ],
                },
                StorageTable {
                    name: "queued_thread_revisions".into(),
                    columns: vec![
                        col("revision", "INTEGER", false, true),
                        col("thread_id", "TEXT", true, false),
                    ],
                },
            ],
        };
        let argv = canonical_argv_contract();
        let formal = canonical_formal_contract();
        let builtin = &BUILTIN_VERIFIED_EVIDENCE[0];
        assert_eq!(argv_contract_hash(&argv), builtin.argv_hash);
        assert_eq!(storage_contract_hash(&storage), builtin.storage_hash);
        assert_eq!(formal_contract_hash(&formal), builtin.formal_hash);
        assert_eq!(
            contract_fingerprint(&argv, &storage, &formal),
            builtin.fingerprint
        );
    }

    #[test]
    fn resolve_runtime_evidence_precedence() {
        let builtin_fp = BUILTIN_VERIFIED_EVIDENCE[0].fingerprint;
        match resolve_runtime_evidence(EvidenceLoad::Absent, Some(builtin_fp)) {
            EvidenceLoad::Usable(ev) => {
                assert_eq!(ev.fingerprint, builtin_fp);
                assert!(!ev.revoked);
                assert_eq!(ev.rule_version, CONTRACT_RULE_VERSION);
            }
            other => panic!("expected Usable built-in evidence, got {other:?}"),
        }
        assert_eq!(
            resolve_runtime_evidence(EvidenceLoad::Absent, Some("unknown-fingerprint")),
            EvidenceLoad::Absent
        );
        assert_eq!(
            resolve_runtime_evidence(EvidenceLoad::Absent, None),
            EvidenceLoad::Absent
        );
        assert_eq!(
            resolve_runtime_evidence(EvidenceLoad::Unusable("evidence_revoked"), Some(builtin_fp)),
            EvidenceLoad::Unusable("evidence_revoked")
        );
        assert_eq!(
            resolve_runtime_evidence(
                EvidenceLoad::Unusable("evidence_corrupted"),
                Some(builtin_fp)
            ),
            EvidenceLoad::Unusable("evidence_corrupted")
        );
        let local = SemanticEvidence {
            operation: "enqueue_loaded_idle_text".into(),
            fingerprint: builtin_fp.into(),
            argv_hash: Some("local-argv".into()),
            storage_hash: Some("local-storage".into()),
            formal_hash: Some("local-formal".into()),
            revoked: false,
            rule_version: CONTRACT_RULE_VERSION,
        };
        assert_eq!(
            resolve_runtime_evidence(EvidenceLoad::Usable(local.clone()), Some(builtin_fp)),
            EvidenceLoad::Usable(local)
        );
    }
}
