// 移动端附件上传（2026-09-20 用户裁决，方案见计划 polished-gliding-simon）：
//
// 存储 = <会话工作目录>/.tuvis-attachments/<session_id>/（**用户项目目录下**）——
// 所有工具读自己工作区内的文件都天然零审批（各工具权限模型的公共下限）；
// 附件随项目生命周期存在、收尾整目录清理。
//
// git 零污染 = 首份附件写入时幂等追加 `<cwd>/.git/info/exclude` 一行
// `.tuvis-attachments/`——**本地管理区**（非 .gitignore 跟踪文件，兔维斯 不往用户
// 仓库写跟踪文件）；非 git 项目（无 .git）整步跳过（无版本库无误提交风险）。
//
// 纯函数核（消毒 / 目录计算 / exclude 行判定）与 IO（写盘 / 追加）分离：
// 纯函数零 IO 直接测；IO 测试一律 tempdir，零真实用户目录。

use std::path::{Path, PathBuf};

#[path = "attachments/anchored.rs"]
mod anchored;

/// 附件目录名（项目根下、点前缀隐藏目录）
pub const ATTACHMENT_DIR_NAME: &str = ".tuvis-attachments";
/// 暂存目录名（目标 1 暂存方案）：`<cwd>/.tuvis-attachments/.staging/`——
/// 同卷、git 排除与数据管理清理被父目录规则覆盖、不进任何远程列表或
/// 消息标记（文件面板只认消息里显式标记的路径）。暂存文件在发布临界区
/// hard_link 后即删；拒绝/失败/取消路径同样即刻清理。
pub const STAGING_DIR_NAME: &str = ".staging";
/// 单附件字节上限（20 MiB；端点同时显式 DefaultBodyLimit 硬兜底）
pub const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;
/// git/info/exclude 里追加的排除行（尾斜杠 = 目录整体排除）
pub const GIT_EXCLUDE_LINE: &str = ".tuvis-attachments/";
/// 消毒后文件名的字符数上限（防超长名撑爆目录项）
const MAX_FILE_NAME_CHARS: usize = 120;

/// 文件名消毒（2026-09-20 安全边界）：先取路径最后一段（客户端传名，**杜绝路径
/// 注入**），再逐字符过滤——保留字母数字（含 CJK）与 `-_. `，其余（分隔符/控制
/// 字符/符号）替换为 `_`；去首尾点与空白（防 `..` 与隐藏文件）；空 → `file`；
/// 超长按字符截断。纯函数。
pub fn sanitize_file_name(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| raw.to_string());
    let filtered: String = base
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | ' ' | '(' | ')') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = filtered.trim().trim_matches('.').to_string();
    let joined = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = joined;
    if out.is_empty() {
        out = "file".to_string();
    }
    if out.chars().count() > MAX_FILE_NAME_CHARS {
        out = out.chars().take(MAX_FILE_NAME_CHARS).collect();
    }
    out
}

/// 落盘目录 = <cwd>/.tuvis-attachments/<session_id>（纯函数）
pub fn attachment_dir(cwd: &Path, session_id: &str) -> PathBuf {
    cwd.join(ATTACHMENT_DIR_NAME).join(session_id)
}

/// 只接受当前会话附件目录内的现存普通文件。
pub(crate) fn valid_attachment_path(workspace: &Path, session_id: &str, raw_path: &str) -> bool {
    use std::path::Component;
    let mut components = Path::new(session_id).components();
    if !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
        || raw_path.chars().any(|c| c == '"' || c.is_control())
    {
        return false;
    }
    let Ok(root) = workspace.canonicalize() else {
        return false;
    };
    let attachment_root = root.join(ATTACHMENT_DIR_NAME);
    let session_dir = attachment_root.join(session_id);
    if [
        &attachment_root,
        &session_dir,
        &Path::new(raw_path).to_path_buf(),
    ]
    .iter()
    .any(|path| std::fs::symlink_metadata(path).map_or(true, |m| m.file_type().is_symlink()))
    {
        return false;
    }
    let Ok(dir) = session_dir.canonicalize() else {
        return false;
    };
    let Ok(path) = Path::new(raw_path).canonicalize() else {
        return false;
    };
    dir.starts_with(&root)
        && path.parent() == Some(dir.as_path())
        && path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= MAX_ATTACHMENT_BYTES as u64)
}

/// 待追加的本地排除文件路径：None = 非 git 仓库（无 .git，整步跳过）或
/// exclude 已含该行（幂等——重复上传不重复追加）。纯函数（只读）。
pub fn pending_git_exclude(cwd: &Path, line: &str) -> Option<PathBuf> {
    if !cwd.join(".git").is_dir() {
        return None;
    }
    let exclude = cwd.join(".git").join("info").join("exclude");
    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    let present = existing.lines().any(|l| l.trim() == line.trim());
    if present {
        None
    } else {
        Some(exclude)
    }
}

/// 幂等追加本地排除行（best-effort：失败仅日志，不影响附件落盘本身）。
/// 时机 = 首份附件写入的同一刻（调用方在写盘前调一次）。
pub fn ensure_git_exclude(cwd: &Path, line: &str) {
    if let Some(exclude) = pending_git_exclude(cwd, line) {
        if let Some(parent) = exclude.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                log::warn!("附件本地排除目录创建失败: {e}");
                return;
            }
        }
        use fs2::FileExt;
        use std::io::{Read, Seek, SeekFrom, Write};
        let result = (|| -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .append(true)
                .create(true)
                .open(&exclude)?;
            file.try_lock_exclusive()?;
            file.seek(SeekFrom::Start(0))?;
            let mut content = String::new();
            file.read_to_string(&mut content)?;
            if !content.lines().any(|existing| existing.trim() == line) {
                file.write_all(format!("\n{line}\n").as_bytes())?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            log::warn!("附件本地排除写入失败（不影响附件本身）: {e}");
        }
    }
}

/// 同名落盘去重（2026-09-20 用户裁决，对齐微信语义）：**保留原始文件名**——
/// 文件池按名搜索、agent 识名都依赖原始名，任何哈希/纳秒前缀都会破坏索引；
/// 同名已存在 → 追加 `(1)`、`(2)` 序号（a.txt → "a (1).txt"），不覆盖旧文件。
/// 括号在消毒白名单内，标记路径 `path="X"` 引用安全。原子独占创建并持有句柄。
#[cfg(any(test, not(unix)))]
fn unique_target(dir: &Path, base: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    for n in 0..=u32::MAX {
        let candidate = dir.join(target_name(base, n));
        #[cfg(test)]
        tests::before_create();
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::other("attachment name space exhausted"))
}

/// 括号在消毒白名单内，标记路径 `path="X"` 引用安全。纯函数。
fn target_name(base: &str, n: u32) -> String {
    if n == 0 {
        return base.to_string();
    }
    let stem = Path::new(base)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let ext = Path::new(base)
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    format!("{stem} ({n}){ext}")
}

/// 测试专用：按项目目录暂停在正式文件创建前，供关闭竞争用例使用。
#[cfg(test)]
type BeforePublishHook = Option<(PathBuf, std::sync::Arc<dyn Fn() + Send + Sync>)>;
#[cfg(test)]
pub(crate) static TEST_BEFORE_ATTACHMENT_PUBLISH: std::sync::Mutex<BeforePublishHook> =
    std::sync::Mutex::new(None);
/// 测试专用：按项目目录暂停在**发布临界区前**（预检通过、暂存写入完成后）
/// ——比 TEST_BEFORE_ATTACHMENT_PUBLISH 更晚的暂停窗（预检**已通过**），
/// 供「预检通过 → 发布完成之间关闭/重开/切走落地」竞争用例使用。
#[cfg(test)]
pub(crate) static TEST_BEFORE_ATTACHMENT_COMMIT: std::sync::Mutex<BeforePublishHook> =
    std::sync::Mutex::new(None);

/// 发布点拒绝（目标 1 暂存方案）：发布临界区与预检的拒绝来源。
#[derive(Debug)]
pub enum PublishRefusal {
    /// 实例「正在关闭」（关闭首步旗标；预检或临界区内命中 → 正式文件从未
    /// 出现，暂存已清理）。
    InstanceClosing,
    /// 受理后代次失配：上传入口受理时捕获的实例代次 ≠ 发布临界区内当前
    /// 代次——期间关闭落地过、关闭+重开完整周期推进过、或实例被切走
    /// （切走推进源实例代次）。旗标可能已退场（重开后），但旧上传不得按
    /// **新开关状态**写盘。响应与 InstanceClosing 同族（409 + 机器码）。
    StaleUploadGeneration,
    /// 进程内选择镜像指向别的实例（翻转落盘后到达的旧上传）。
    InstanceSwitched,
    /// 开关执行门拒绝（持久化开关记录不在开启窗口；携带门的原始错误）。
    SwitchGate(crate::services::dsh_control::error::DshError),
}

/// 附件写入结局（IO 失败与发布点拒绝分开——调用方各自映射）。
#[derive(Debug)]
pub enum AttachmentWriteError {
    /// 文件系统失败。
    Io(std::io::Error),
    /// 发布点复核拒绝（正式文件未创建）。
    Refused(PublishRefusal),
}

impl AttachmentWriteError {
    /// io 错误类别（既有调用面/测试按 kind 断言时用；拒绝面无 io kind）。
    pub fn io_kind(&self) -> Option<std::io::ErrorKind> {
        match self {
            AttachmentWriteError::Io(e) => Some(e.kind()),
            AttachmentWriteError::Refused(_) => None,
        }
    }
}

// 失败也不删除路径：其他请求只能创建新路径；避免清理与用户目录删除/重建竞争时
// unlink 到另一个上传。未完成的文件没有成功回执，不会进入手机发送意图。
#[cfg(any(test, not(unix)))]
fn write_owned(
    mut file: std::fs::File,
    path: PathBuf,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    write(&mut file)?;
    Ok(path)
}

impl std::fmt::Display for AttachmentWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AttachmentWriteError::Io(e) => write!(f, "attachment io error: {e}"),
            AttachmentWriteError::Refused(PublishRefusal::InstanceClosing) => {
                write!(f, "attachment publish refused: instance is closing")
            }
            AttachmentWriteError::Refused(PublishRefusal::StaleUploadGeneration) => {
                write!(
                    f,
                    "attachment publish refused: stale upload generation (instance lifecycle advanced since acceptance)"
                )
            }
            AttachmentWriteError::Refused(PublishRefusal::InstanceSwitched) => {
                write!(
                    f,
                    "attachment publish refused: instance switched since acceptance"
                )
            }
            AttachmentWriteError::Refused(PublishRefusal::SwitchGate(e)) => {
                write!(f, "attachment publish refused: switch gate ({})", e.code)
            }
        }
    }
}

impl std::error::Error for AttachmentWriteError {}

impl From<std::io::Error> for AttachmentWriteError {
    fn from(e: std::io::Error) -> Self {
        AttachmentWriteError::Io(e)
    }
}

/// DSH 落盘：发布预检 →
/// **暂存写入**（同卷隐藏目录，临界区外完成大文件 IO）→ **发布临界区**
/// （代次复核 + 选择镜像复核 + 原子不覆盖发布，与关闭注册表同一次加锁）
/// → 锁外尽力维护项目内 Git 排除 → 返回绝对路径。拒绝/失败不更新 Git 排除。
///
/// `publish_check`：预检闭包（生产 = 开关执行门盘读；None = 不复核）。
/// Send+Sync 界限使本函数可直接进 spawn_blocking 写任务。
///
/// `claim`：发布认领 `Some((实例 id, 受理代次))`——受理时核验并捕获的目标
/// （目标 1：受理保留已核验实例与代次，写任务沿用，无二次解析）。发布走
/// 暂存+临界区；`None` = 非 DSH 路径（本地数据管理面），直接按原始名创建
/// （行为与暂存方案之前一致），跳过全部实例复核。
///
/// 暂存位置：`<cwd>/.tuvis-attachments/.staging/`——同卷（rename/hard_link
/// 不跨设备）、git 排除被 `.tuvis-attachments/` 行覆盖、数据管理清理覆盖、
/// 且不进任何远程列表/消息标记（文件面板只认消息里显式标记的路径）。
pub fn write_dsh_attachment(
    cwd: &Path,
    session_id: &str,
    raw_name: &str,
    bytes: &[u8],
    publish_check: Option<&(dyn Fn() -> Option<PublishRefusal> + Send + Sync)>,
    claim: Option<(&str, u64)>,
) -> Result<PathBuf, AttachmentWriteError> {
    write_attachment_with_cancellation(
        cwd,
        session_id,
        raw_name,
        bytes,
        publish_check,
        claim,
        AttachmentWriteContext::default(),
    )
}

#[derive(Default)]
pub(super) struct AttachmentWriteContext<'a> {
    pub(super) cancelled: Option<&'a std::sync::atomic::AtomicBool>,
    pub(super) selection_revision: Option<u64>,
    #[cfg(unix)]
    pub(super) protected_roots: Option<&'a super::files::ProtectedFileRoots>,
}

pub(super) fn write_attachment_with_cancellation(
    cwd: &Path,
    session_id: &str,
    raw_name: &str,
    bytes: &[u8],
    publish_check: Option<&(dyn Fn() -> Option<PublishRefusal> + Send + Sync)>,
    claim: Option<(&str, u64)>,
    context: AttachmentWriteContext<'_>,
) -> Result<PathBuf, AttachmentWriteError> {
    use std::io::{Error, ErrorKind, Write};
    use std::path::Component;

    if !matches!(
        Path::new(session_id)
            .components()
            .collect::<Vec<_>>()
            .as_slice(),
        [Component::Normal(_)]
    ) || session_id.contains('\\')
        || session_id.contains("..")
        || session_id.chars().any(char::is_whitespace)
    {
        return Err(AttachmentWriteError::Io(Error::new(
            ErrorKind::InvalidInput,
            "invalid session id",
        )));
    }
    let root = std::fs::canonicalize(cwd).map_err(AttachmentWriteError::Io)?;
    let legacy_dir = if claim.is_none() {
        let path = legacy_directory(&root, session_id)?;
        ensure_git_exclude(&root, GIT_EXCLUDE_LINE);
        Some(path)
    } else {
        None
    };
    #[cfg(test)]
    {
        let pause = TEST_BEFORE_ATTACHMENT_PUBLISH
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(project, _)| project == &root)
            .map(|(_, pause)| std::sync::Arc::clone(pause));
        if let Some(pause) = pause {
            pause();
        }
    }
    // 发布预检（临界区外的第一道复核）：入口检查与写任务之间的翻转在此收口。
    // 开关执行门的盘读只在这里（临界区锁外）——临界区只做内存复核 + 原子
    // 发布（本实例的 disable/enable 分别经由关闭旗标/代次推进被临界区捕获）。
    if let Some(check) = publish_check {
        if let Some(refusal) = check() {
            return Err(AttachmentWriteError::Refused(refusal));
        }
    }
    let Some((instance_id, accepted_generation)) = claim else {
        // 非 DSH 路径（本地数据管理面）：无发布语义，按原始名直接创建
        // （同名追加序号不覆盖），行为与暂存方案之前完全一致。
        let dir = legacy_dir.expect("legacy upload directory was verified");
        let base = sanitize_file_name(raw_name);
        for n in 0..=u32::MAX {
            let path = dir.join(target_name(&base, n));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    file.write_all(bytes).map_err(AttachmentWriteError::Io)?;
                    return Ok(attachment_dir(cwd, session_id).join(target_name(&base, n)));
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(AttachmentWriteError::Io(e)),
            }
        }
        return Err(AttachmentWriteError::Io(Error::new(
            ErrorKind::AlreadyExists,
            "attachment names exhausted",
        )));
    };
    // 目录校验、正文写入和清理用同一组句柄，正文不占用关闭锁。
    let check_cancellation = || {
        if context
            .cancelled
            .is_some_and(|cancelled| cancelled.load(std::sync::atomic::Ordering::SeqCst))
        {
            return Err(Error::new(
                ErrorKind::Interrupted,
                "attachment request cancelled",
            ));
        }
        Ok(())
    };
    check_cancellation()?;
    let directories = anchored::Directories::open(&root, session_id)?;
    let mut staged = directories.stage()?;
    staged.file.write_all(bytes)?;
    #[cfg(test)]
    {
        let pause = TEST_BEFORE_ATTACHMENT_COMMIT
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(project, _)| project == &root)
            .map(|(_, pause)| std::sync::Arc::clone(pause));
        if let Some(pause) = pause {
            pause();
        }
    }
    // 拒绝已替换的目录。发布仍通过原句柄，校验之后的路径变化无法改变目标。
    let permit = if context.selection_revision.is_some() {
        Some(
            crate::services::dsh_control::production::try_commit_permit().ok_or(
                AttachmentWriteError::Refused(PublishRefusal::InstanceSwitched),
            )?,
        )
    } else {
        None
    };
    let publish_out = crate::services::dsh_control::production::publish_under_upload_admission(
        instance_id,
        accepted_generation,
        context.selection_revision,
        || -> Result<String, Error> {
            directories.verify()?;
            let base = sanitize_file_name(raw_name);
            for n in 0..=u32::MAX {
                let name = target_name(&base, n);
                check_cancellation()?;
                match staged.publish(&name) {
                    Ok(()) => return Ok(name),
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
            Err(Error::new(
                ErrorKind::AlreadyExists,
                "attachment names exhausted",
            ))
        },
    );
    drop(permit);
    match publish_out {
        Ok(Ok(name)) => {
            // 正式文件已经可见，清理错误不能把成功发布报成失败。
            if let Err(error) = staged.cleanup() {
                log::warn!("published attachment; staging cleanup failed: {error}");
            }
            #[cfg(unix)]
            if let Some(Ok(roots)) = context.protected_roots.map(|get| get()) {
                let exclude = root.join(".git/info/exclude");
                if !super::files::protected_attachment_metadata_path(&exclude, &roots) {
                    if let Err(error) = directories.append_git_exclude(GIT_EXCLUDE_LINE) {
                        if error.kind() != ErrorKind::NotFound {
                            log::debug!("skipped attachment Git exclude: {:?}", error.kind());
                        }
                    }
                }
            }
            Ok(attachment_dir(cwd, session_id).join(name))
        }
        Ok(Err(error)) => Err(AttachmentWriteError::Io(error)),
        Err(decision) => {
            use crate::services::dsh_control::production::PublishDecisionError;
            Err(AttachmentWriteError::Refused(match decision {
                PublishDecisionError::InstanceClosing => PublishRefusal::InstanceClosing,
                PublishDecisionError::StaleUploadGeneration => {
                    PublishRefusal::StaleUploadGeneration
                }
                PublishDecisionError::InstanceSwitched => PublishRefusal::InstanceSwitched,
            }))
        }
    }
}

/// 仅测试：暂存落盘后、成功发布后各通知一次，按独立测试项目隔离。
#[cfg(all(target_os = "macos", any(test, feature = "opencode-coordinator-tests")))]
pub mod publish_probe {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, LazyLock, Mutex};
    type Checkpoint = Arc<dyn Fn(bool) + Send + Sync>;
    static HOOKS: LazyLock<Mutex<HashMap<PathBuf, Checkpoint>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    pub struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            HOOKS.lock().unwrap().remove(&self.0);
        }
    }
    pub fn watch(root: &Path, hook: Checkpoint) -> Guard {
        let key = root.to_owned();
        assert!(HOOKS.lock().unwrap().insert(key.clone(), hook).is_none());
        Guard(key)
    }
    pub(super) fn reached(root: &Path, published: bool) {
        let hook = HOOKS.lock().unwrap().get(root).cloned();
        if let Some(hook) = hook {
            hook(published)
        }
    }
}

/// 原生逐窗上传发布前复核的拒绝原因（设备 / 本地库）。
///
/// 与 IO 失败分开：调用方需要把「设备确定无效」映射成 403，把「读不出设备
/// 状态」映射成 500，不能互相冒充。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativePublishRefusal {
    /// 原窗、服务或路由在暂存期间变化。
    Scope(&'static str),
    /// 设备在写盘前或发布前被吊销 / 超出 TTL：不得留下任何可用副本。
    DeviceRevoked,
    /// 本地库读取失败：不冒充「设备无效」，按存储故障拒绝。
    StoreUnavailable,
}

/// Windows 原生逐窗锚定写盘错误。
#[derive(Debug)]
pub enum NativeWriteError {
    /// 文件系统失败（含锚定 / 重解析点 / 身份复核失败）。
    Io(std::io::Error),
    /// 发布前复核拒绝（设备吊销 / 本地库不可读）。
    Refused(NativePublishRefusal),
}

impl std::fmt::Display for NativeWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NativeWriteError::Io(error) => write!(f, "native attachment io error: {error}"),
            NativeWriteError::Refused(NativePublishRefusal::Scope(code)) => {
                write!(f, "native attachment publish refused: {code}")
            }
            NativeWriteError::Refused(NativePublishRefusal::DeviceRevoked) => {
                write!(f, "native attachment publish refused: device revoked")
            }
            NativeWriteError::Refused(NativePublishRefusal::StoreUnavailable) => {
                write!(
                    f,
                    "native attachment publish refused: device store unavailable"
                )
            }
        }
    }
}

impl std::error::Error for NativeWriteError {}

impl From<std::io::Error> for NativeWriteError {
    fn from(error: std::io::Error) -> Self {
        NativeWriteError::Io(error)
    }
}

/// 项目根目录的**物理身份**：卷序列号 + NTFS 文件 id（同一打开句柄读出）。
///
/// 上传签发把它随授权对象身份一起携带；消费副本前以同一提取入口重新打开
/// 项目根复核。目录被卷挂载/junction/目录替换成另一物理对象时，两个字段
/// 必然不再相等，按 fail-closed 拒绝（上传不签发、消费不认领）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRootIdentity {
    /// `dwVolumeSerialNumber`，8 位小写十六进制。
    pub volume_serial: String,
    /// `nFileIndexHigh << 32 | nFileIndexLow`，16 位小写十六进制。
    pub file_id: String,
}

/// 打开项目根目录并提取物理身份（**不跟随最终重解析点**；重解析点、
/// 0/0 不可用身份一律拒绝）。签发与消费共用这一入口，口径不会漂移。
///
/// 返回的句柄在调用方存活期间以 `FILE_SHARE_READ | FILE_SHARE_WRITE`
/// （不含 `FILE_SHARE_DELETE`）持有：根目录在句柄存活期间不能被改名/删除，
/// 因此签发侧可在写入前后分别提取身份并比对，消费侧也能在读取副本前后
/// 复核根未被替换。
#[cfg(windows)]
pub(crate) fn open_project_root(
    path: &Path,
) -> std::io::Result<(std::fs::File, ProjectRootIdentity)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE,
    };
    let directory = std::fs::OpenOptions::new()
        .access_mode((FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)?;
    let (volume_serial, file_id) = handle_identity(&directory)?;
    Ok((
        directory,
        ProjectRootIdentity {
            volume_serial: format!("{volume_serial:08x}"),
            file_id: format!("{file_id:016x}"),
        },
    ))
}

#[cfg(target_os = "macos")]
pub(crate) fn open_project_root(
    path: &Path,
) -> std::io::Result<(std::fs::File, ProjectRootIdentity)> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = directory.metadata()?;
    let volume_serial = meta.dev() as u32;
    let file_id = meta.ino();
    if file_id == 0 {
        return Err(std::io::Error::other(
            "attachment project root identity unavailable",
        ));
    }
    Ok((
        directory,
        ProjectRootIdentity {
            volume_serial: format!("{volume_serial:08x}"),
            file_id: format!("{file_id:016x}"),
        },
    ))
}

/// 已锚定写入并发布的副本。
///
/// 持续持有**发布后的原写入句柄**（`create_staged` 带 `FILE_READ_DATA`）：签发前
/// 的回读核验与回滚删除都在这条句柄上进行，绝不按路径重开——路径被移走或替换
/// 不会留下残留副本，也不会误删替换后的对象。对象行签发（commit）之前 Drop 会
/// 直接按句柄删除本次写入的副本。
pub struct NativeAttachmentCopy {
    path: PathBuf,
    file: std::fs::File,
    volume_serial: u32,
    file_serial: u64,
    /// 写入前后两次打开项目根复核得到的**同一份**根物理身份（卷序列号 +
    /// 目录文件 id）。签发时随对象身份持久化，消费时按它复核根未被替换。
    root_volume_serial: String,
    root_file_id: String,
    committed: bool,
}

impl NativeAttachmentCopy {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 发布后的原写入句柄（只读借用）：签发前在它上面先复核身份、再回读内容。
    pub fn file(&self) -> &std::fs::File {
        &self.file
    }

    /// 写入句柄读出的卷序列号（签发前在**同一句柄**上复核比对）。
    pub fn volume_serial(&self) -> u32 {
        self.volume_serial
    }

    /// 写入句柄读出的文件 id（NTFS file index；签发前在同一句柄上复核比对）。
    pub fn file_serial(&self) -> u64 {
        self.file_serial
    }

    /// 签发时锚定的项目根卷序列号（8 位小写十六进制）。
    pub fn root_volume_serial(&self) -> &str {
        &self.root_volume_serial
    }

    /// 签发时锚定的项目根文件 id（16 位小写十六进制）。
    pub fn root_file_id(&self) -> &str {
        &self.root_file_id
    }

    /// 对象行已提交：副本转为正式附件，不再回滚。
    pub fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for NativeAttachmentCopy {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::MetadataExt as _;
            // 仅当路径当前仍指向同一 `(dev, ino)` 文件时才 unlink，避免误删被替换的新文件。
            let matches_held = match (self.file.metadata(), std::fs::symlink_metadata(&self.path)) {
                (Ok(held), Ok(path_meta)) => {
                    !path_meta.file_type().is_symlink()
                        && held.dev() == path_meta.dev()
                        && held.ino() == path_meta.ino()
                }
                _ => false,
            };
            if matches_held {
                if let Err(error) = std::fs::remove_file(&self.path) {
                    log::warn!("native attachment copy rollback failed: {error}");
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        if let Err(error) = delete_held_file(&self.file) {
            log::warn!("native attachment copy rollback failed: {error}");
        }
    }
}

/// 从句柄读取卷序列号与文件 id（重解析点一律拒绝）。
#[cfg(windows)]
fn handle_identity(file: &std::fs::File) -> std::io::Result<(u32, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: 活句柄；该 API 只写其输出结构。
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|error| std::io::Error::other(format!("GetFileInformationByHandle: {error}")))?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "attachment reparse point",
        ));
    }
    let file_serial = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    // 0 / 0 不是可核验身份（部分文件系统不提供 file id）：拒绝，绝不空串放行。
    if info.dwVolumeSerialNumber == 0 || file_serial == 0 {
        return Err(std::io::Error::other(
            "attachment file identity unavailable",
        ));
    }
    Ok((info.dwVolumeSerialNumber, file_serial))
}

/// 会话附件目录的卷序列号 / 文件 id：以 `FILE_FLAG_OPEN_REPARSE_POINT` 打开，
/// 重解析点直接拒绝。
#[cfg(windows)]
fn session_directory_identity(project: &Path, session_id: &str) -> std::io::Result<(u32, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE,
    };
    let directory = std::fs::OpenOptions::new()
        .access_mode((FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(attachment_dir(project, session_id))?;
    handle_identity(&directory)
}

/// 用持有的发布后句柄删除副本（best-effort；不按路径重开——路径已移走或
/// 替换都不影响删除，也绝不触碰别的对象）。
#[cfg(windows)]
fn delete_held_file(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
    };
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: 写入句柄带 DELETE 访问；记录大小与 C 结构一致。
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(|_| std::io::Error::last_os_error())
}

/// 非 Windows：若未发生锚定发布，不执行盲删；macOS 逐窗上传的未提交副本回滚由
/// [`write_native_window_attachment`] 内同路径 `(dev, ino)` 核验后再 unlink。
#[cfg(not(any(windows, target_os = "macos")))]
fn delete_held_file(_file: &std::fs::File) -> std::io::Result<()> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_open_dir_nofollow(path: &Path, create: bool) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    if create && !path.exists() {
        match std::fs::create_dir(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    let sym = std::fs::symlink_metadata(path)?;
    if sym.file_type().is_symlink() || !sym.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "attachment directory must not be a symlink",
        ));
    }
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

/// macOS 原生逐窗上传的**锚定落盘**（`O_NOFOLLOW` + `(st_dev, st_ino)` 核验 + `0o400` +
/// 原子硬链不覆盖发布）。
#[cfg(target_os = "macos")]
pub fn write_native_window_attachment(
    cwd: &Path,
    session_id: &str,
    raw_name: &str,
    bytes: &[u8],
    before_publish: &(dyn Fn() -> Result<(), NativePublishRefusal> + Send + Sync),
) -> Result<NativeAttachmentCopy, NativeWriteError> {
    use std::io::{Error, ErrorKind, Write};
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
    use std::path::Component;

    if !matches!(
        Path::new(session_id)
            .components()
            .collect::<Vec<_>>()
            .as_slice(),
        [Component::Normal(_)]
    ) || session_id.contains('\\')
        || session_id.contains("..")
        || session_id.chars().any(char::is_whitespace)
    {
        return Err(NativeWriteError::Io(Error::new(
            ErrorKind::InvalidInput,
            "invalid session id",
        )));
    }
    let project = std::fs::canonicalize(cwd).map_err(NativeWriteError::Io)?;
    if project != cwd || !project.is_dir() {
        return Err(NativeWriteError::Io(Error::new(
            ErrorKind::PermissionDenied,
            "attachment project directory is not canonical",
        )));
    }
    let (_root_handle, root_identity) =
        open_project_root(&project).map_err(NativeWriteError::Io)?;
    let attach_root = project.join(".tuvis-attachments");
    let _attach_dir = macos_open_dir_nofollow(&attach_root, true).map_err(NativeWriteError::Io)?;
    let staging_dir = attach_root.join(".staging");
    let _staging_handle =
        macos_open_dir_nofollow(&staging_dir, true).map_err(NativeWriteError::Io)?;
    let session_dir = attach_root.join(session_id);
    let session_handle =
        macos_open_dir_nofollow(&session_dir, true).map_err(NativeWriteError::Io)?;
    let session_meta = session_handle.metadata().map_err(NativeWriteError::Io)?;

    // 在 .staging 创建随机独占暂存文件（0600 → 写毕改 0400）。
    let mut nonce = [0u8; 12];
    rand::fill(&mut nonce);
    let stage_name = format!(
        ".upload-{}",
        nonce.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    let stage_path = staging_dir.join(&stage_name);
    let mut staged_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&stage_path)
        .map_err(NativeWriteError::Io)?;
    struct StageGuard(PathBuf);
    impl Drop for StageGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _stage_guard = StageGuard(stage_path.clone());
    staged_file.write_all(bytes).map_err(NativeWriteError::Io)?;
    staged_file
        .set_permissions(std::fs::Permissions::from_mode(0o400))
        .map_err(NativeWriteError::Io)?;
    staged_file.sync_all().map_err(NativeWriteError::Io)?;

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    publish_probe::reached(cwd, false);
    let base = sanitize_file_name(raw_name);
    let mut published_path = None;
    for n in 0..=u32::MAX {
        let name = target_name(&base, n);
        let candidate = session_dir.join(&name);
        // hard_link 在 POSIX 上为原子不覆盖操作（目标存在必返回 AlreadyExists）。
        before_publish().map_err(NativeWriteError::Refused)?;
        match std::fs::hard_link(&stage_path, &candidate) {
            Ok(()) => {
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                publish_probe::reached(cwd, true);
                published_path = Some(candidate);
                break;
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(NativeWriteError::Io(error)),
        }
    }
    let Some(final_path) = published_path else {
        return Err(NativeWriteError::Io(Error::new(
            ErrorKind::AlreadyExists,
            "attachment names exhausted",
        )));
    };
    let (_reopened_root, reopened_root) = open_project_root(&project).map_err(|_| {
        let _ = std::fs::remove_file(&final_path);
        NativeWriteError::Io(Error::new(
            ErrorKind::PermissionDenied,
            "project root changed during attachment publish",
        ))
    })?;
    let meta = staged_file.metadata().map_err(|error| {
        let _ = std::fs::remove_file(&final_path);
        NativeWriteError::Io(error)
    })?;
    if reopened_root != root_identity || meta.dev() != session_meta.dev() || meta.ino() == 0 {
        let _ = std::fs::remove_file(&final_path);
        return Err(NativeWriteError::Io(Error::new(
            ErrorKind::PermissionDenied,
            "attachment root or device changed during publish",
        )));
    }
    let volume_serial = meta.dev() as u32;
    let file_serial = meta.ino();
    Ok(NativeAttachmentCopy {
        path: final_path,
        file: staged_file,
        volume_serial,
        file_serial,
        root_volume_serial: root_identity.volume_serial,
        root_file_id: root_identity.file_id,
        committed: false,
    })
}

/// Windows 原生逐窗上传的**锚定落盘**（仅此路径使用；legacy `write_attachment`
/// 语义不变）。
///
/// 锚定链：
/// 1. 起点必须是**已验证身份**的 canonical 项目目录（`identity.directory` 由
///    逐窗队列身份给出）——先 `canonicalize` 并逐字比对，非 canonical 一律拒绝；
/// 2. 从项目根开始，`.tuvis-attachments` / `.staging` / `<session>` 逐级以
///    `FILE_FLAG_OPEN_REPARSE_POINT`（Win32 `CreateFileW` / `NtCreateFile`）打开
///    并**持有句柄**；任一级是重解析点即拒绝，创建也走父目录句柄相对路径；
/// 3. 正文写入 `.staging` 的独占文件句柄；发布前执行 `before_publish` 复核
///    （设备吊销 / 库不可读 → 拒绝，暂存副本随 `Staged` 清理，正式文件从未出现）；
/// 4. 发布 = 以 **pinned 会话目录句柄**为 `RootDirectory` 的原子不覆盖改名；
/// 5. 文件创建后再次重开并复核目录句柄（卷序列号 + 文件 id），并从**写入句柄**
///    读卷序列号 / 文件 id，与会话目录卷序列号互证——路径字符串不承担内容证明；
/// 6. 返回的守卫**持续持有发布后的原写入句柄**（不按路径重开）：签发前的回读
///    核验与回滚删除都在这条句柄上完成，路径被移走/替换不会留下残留副本。
///
/// 失败路径：发布前失败只清暂存；发布后失败用写入句柄立即删除正式副本。
#[cfg(windows)]
pub fn write_native_window_attachment(
    cwd: &Path,
    session_id: &str,
    raw_name: &str,
    bytes: &[u8],
    before_publish: &(dyn Fn() -> Result<(), NativePublishRefusal> + Send + Sync),
) -> Result<NativeAttachmentCopy, NativeWriteError> {
    use std::io::{Error, ErrorKind, Write};
    use std::path::Component;

    if !matches!(
        Path::new(session_id)
            .components()
            .collect::<Vec<_>>()
            .as_slice(),
        [Component::Normal(_)]
    ) || session_id.contains('\\')
        || session_id.contains("..")
        || session_id.chars().any(char::is_whitespace)
    {
        return Err(NativeWriteError::Io(Error::new(
            ErrorKind::InvalidInput,
            "invalid session id",
        )));
    }
    // 锚定起点 = 已验证身份的项目目录。路径字符串只是形态前置（canonical 且
    // 指向现存目录）；写入证明由下方持有的目录句柄与卷/文件 id 复核承担。
    let project = std::fs::canonicalize(cwd).map_err(NativeWriteError::Io)?;
    if project != cwd || !project.is_dir() {
        return Err(NativeWriteError::Io(Error::new(
            ErrorKind::PermissionDenied,
            "attachment project directory is not canonical",
        )));
    }
    // 项目根物理身份：打开即持有根句柄（不含 share-delete），在整段写入/发布
    // 期间钉住根目录；发布后再开一次比对，任何改名/替换/卷挂载换根都拒绝。
    let (_root_handle, root_identity) =
        open_project_root(&project).map_err(NativeWriteError::Io)?;
    // 逐级打开并持有：open() 内部已按「重开路径组件 + 卷序列号/文件 id 比对」
    // 复核（anchored::Directories::verify）。
    let directories =
        anchored::Directories::open(&project, session_id).map_err(NativeWriteError::Io)?;
    let mut staged = directories.stage().map_err(NativeWriteError::Io)?;
    staged.file.write_all(bytes).map_err(NativeWriteError::Io)?;
    // 发布前复核：拒绝时暂存副本由 Staged::drop 删除，正式文件从未出现。
    let base = sanitize_file_name(raw_name);
    let mut published = None;
    for n in 0..=u32::MAX {
        let name = target_name(&base, n);
        // 发布临界区前再复核目录句柄：校验之后路径变化无法改变改名目标
        // （改名以 pinned 会话目录句柄为 RootDirectory）。
        directories.verify().map_err(NativeWriteError::Io)?;
        before_publish().map_err(NativeWriteError::Refused)?;
        match staged.publish(&name) {
            Ok(()) => {
                published = Some(name);
                break;
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(NativeWriteError::Io(error)),
        }
    }
    let Some(name) = published else {
        return Err(NativeWriteError::Io(Error::new(
            ErrorKind::AlreadyExists,
            "attachment names exhausted",
        )));
    };
    // 文件创建后的父目录 / 文件身份复核。任何一步不符：用写入句柄立即尽力
    // 删除本次正式副本（守卫尚未生成）。
    let verified = (|| -> std::io::Result<(u32, u64)> {
        directories.verify()?;
        // 发布后再开一次项目根：物理身份（卷序列号 + 目录文件 id）必须与签发
        // 开始时逐字相同。根句柄在整个写入期间已钉住原根（不含 share-delete），
        // 这里再按路径复核，覆盖「目录被卷挂载/目录替换」的目录级 TOCTOU。
        let (_reopened_root, reopened) = open_project_root(&project).map_err(|_| {
            std::io::Error::new(
                ErrorKind::PermissionDenied,
                "project root changed during attachment publish",
            )
        })?;
        if reopened != root_identity {
            return Err(std::io::Error::new(
                ErrorKind::PermissionDenied,
                "project root changed during attachment publish",
            ));
        }
        let (volume_serial, file_serial) = handle_identity(&staged.file)?;
        let (directory_volume, _) = session_directory_identity(&project, session_id)?;
        if volume_serial != directory_volume {
            return Err(std::io::Error::new(
                ErrorKind::PermissionDenied,
                "attachment was not written on the project volume",
            ));
        }
        Ok((volume_serial, file_serial))
    })();
    let (volume_serial, file_serial) = match verified {
        Ok(identity) => identity,
        Err(error) => {
            if let Err(cleanup) = delete_held_file(&staged.file) {
                log::warn!("native attachment publish rollback failed: {cleanup}");
            }
            return Err(NativeWriteError::Io(error));
        }
    };
    // 把发布后的**原写入句柄**移交给回滚守卫：Staged::drop 仍会关闭一个句柄，
    // 因此原地放同一对象的副本占位（发布后暂存名已不存在，Drop 清理无工作）。
    // 守卫后续的读回与删除都走这条原句柄，不按路径重开。
    let placeholder = match staged.file.try_clone() {
        Ok(file) => file,
        Err(error) => {
            if let Err(cleanup) = delete_held_file(&staged.file) {
                log::warn!("native attachment publish rollback failed: {cleanup}");
            }
            return Err(NativeWriteError::Io(error));
        }
    };
    let file = std::mem::replace(&mut staged.file, placeholder);
    Ok(NativeAttachmentCopy {
        path: attachment_dir(&project, session_id).join(name),
        file,
        volume_serial,
        file_serial,
        root_volume_serial: root_identity.volume_serial,
        root_file_id: root_identity.file_id,
        committed: false,
    })
}

/// 非 Windows/macOS：逐窗原生上传没有签发面（逐窗身份在其他平台一律受控拒绝），
/// 保持受控失败，绝不回落到普通路径写盘。
#[cfg(not(any(windows, target_os = "macos")))]
pub fn write_native_window_attachment(
    _cwd: &Path,
    _session_id: &str,
    _raw_name: &str,
    _bytes: &[u8],
    before_publish: &(dyn Fn() -> Result<(), NativePublishRefusal> + Send + Sync),
) -> Result<NativeAttachmentCopy, NativeWriteError> {
    // 先走同一复核回调（与 Windows 路径同口径：拒绝永远先于任何写盘）；
    // 平台不支持本身按 IO 失败上报，绝不回落到普通路径。
    before_publish().map_err(NativeWriteError::Refused)?;
    Err(NativeWriteError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "windowed native attachments require Windows",
    )))
}

fn legacy_directory(root: &Path, session_id: &str) -> Result<PathBuf, AttachmentWriteError> {
    use std::io::{Error, ErrorKind};
    let attachments = root.join(ATTACHMENT_DIR_NAME);
    match std::fs::symlink_metadata(&attachments) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(AttachmentWriteError::Io(Error::new(
                ErrorKind::PermissionDenied,
                "attachment root is a symlink",
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if let Err(e) = std::fs::create_dir(&attachments) {
                if e.kind() != ErrorKind::AlreadyExists {
                    return Err(AttachmentWriteError::Io(e));
                }
            }
            if std::fs::symlink_metadata(&attachments)?
                .file_type()
                .is_symlink()
            {
                return Err(AttachmentWriteError::Io(Error::new(
                    ErrorKind::PermissionDenied,
                    "attachment root is a symlink",
                )));
            }
        }
        Err(e) => return Err(AttachmentWriteError::Io(e)),
    }
    let dir = attachments.join(session_id);
    std::fs::create_dir_all(&dir).map_err(AttachmentWriteError::Io)?;
    // R06（复审 P2）：会话子目录若是符号链接，即使仍在项目 cwd 内（指到
    // other-session/.git 等）也拒绝——落盘范围必须逐字等于约定的
    // `<cwd>/.tuvis-attachments/<session_id>/`。
    if std::fs::symlink_metadata(&dir)?.file_type().is_symlink() {
        return Err(AttachmentWriteError::Io(Error::new(
            ErrorKind::PermissionDenied,
            "attachment session directory is a symlink",
        )));
    }
    let dir = std::fs::canonicalize(dir).map_err(AttachmentWriteError::Io)?;
    if !dir.starts_with(root) {
        return Err(AttachmentWriteError::Io(Error::new(
            ErrorKind::PermissionDenied,
            "attachment directory escapes project",
        )));
    }
    // 防御纵深：canonicalize 后父目录与末段组件都必须逐字等于约定位置
    // （root 内深层符号链接以外的绕行已被上面 symlink 检查拦住；此处锁死
    // 「canonicalize 结果 == canonicalize(attachments)/<session_id>」）。
    let expected = std::fs::canonicalize(&attachments)?.join(session_id);
    if dir != expected {
        return Err(AttachmentWriteError::Io(Error::new(
            ErrorKind::PermissionDenied,
            "attachment session directory deviates from the agreed location",
        )));
    }
    Ok(dir)
}

/// 落盘（IO）：建目录 → 幂等确保本地排除 → 写 **原始文件名**（同名追加序号，
/// 不覆盖）→ 返回绝对路径。会话 id 仅作子目录名（消毒后存储，各工具形态不同
/// 不做格式校验）。
pub fn write_attachment(
    cwd: &Path,
    session_id: &str,
    raw_name: &str,
    bytes: &[u8],
) -> std::io::Result<PathBuf> {
    write_attachment_with_exclude_warning(cwd, session_id, raw_name, bytes).map(|(path, _)| path)
}

/// 同 [`write_attachment`]，但把「本地排除规则未确认追加」的原因一并返回：
/// 附件已成功落盘时调用方仍应返回成功回执，并把该警告如实告知用户。
pub fn write_attachment_with_exclude_warning(
    cwd: &Path,
    session_id: &str,
    raw_name: &str,
    bytes: &[u8],
) -> std::io::Result<(PathBuf, Option<String>)> {
    #[cfg(unix)]
    return write_attachment_unix(cwd, session_id, raw_name, bytes, true, &|| Ok(()));
    #[cfg(not(unix))]
    {
        let dir = attachment_dir(cwd, session_id);
        std::fs::create_dir_all(&dir)?;
        ensure_git_exclude(cwd, GIT_EXCLUDE_LINE);
        use std::io::Write;
        let (path, file) = unique_target(&dir, &sanitize_file_name(raw_name))?;
        write_owned(file, path.clone(), |file| file.write_all(bytes))?;
        Ok((path, None))
    }
}

/// 在暂存文件落盘前验证 PNG，不让压缩数据放大占用无限的内存。
#[cfg(target_os = "macos")]
pub(super) fn valid_staged_png(bytes: &[u8]) -> bool {
    const DECODE_LIMIT: usize = 32 * 1024 * 1024;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_limits(png::Limits {
        bytes: DECODE_LIMIT,
    });
    let Ok(mut reader) = decoder.read_info() else {
        return false;
    };
    if reader.info().animation_control.is_some() {
        return false;
    }
    let Some(size) = reader
        .output_buffer_size()
        .filter(|size| *size <= DECODE_LIMIT)
    else {
        return false;
    };
    reader.next_frame(&mut vec![0; size]).is_ok() && reader.finish().is_ok()
}

#[cfg(unix)]
pub(super) fn write_attachment_unix(
    cwd: &Path,
    session_id: &str,
    raw_name: &str,
    bytes: &[u8],
    create_cwd: bool,
    before_publish: &dyn Fn() -> std::io::Result<()>,
) -> std::io::Result<(PathBuf, Option<String>)> {
    use std::ffi::{CStr, CString};
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    fn name(value: &str) -> std::io::Result<CString> {
        CString::new(value).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid path component")
        })
    }
    fn open_at(
        parent: &std::fs::File,
        name: &CStr,
        flags: i32,
        mode: libc::mode_t,
    ) -> std::io::Result<std::fs::File> {
        // SAFETY: parent 和 name 在调用期间有效；成功的 fd 由 File 唯一接管。
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                mode as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    }
    /// 返回 true = 本实现创建了 exclude；false = linkat 撞 AlreadyExists
    /// （**可观察到的竞争创建**：我们刚观察到缺席，别人抢先建了文件）。
    fn create_exclude_if_absent(info: &std::fs::File) -> std::io::Result<bool> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let temp = name(&format!(
            ".tuvis-exclude-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ))?;
        let final_name = name("exclude")?;
        let mut candidate = open_at(
            info,
            &temp,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        let result = (|| -> std::io::Result<bool> {
            writeln!(candidate, "{GIT_EXCLUDE_LINE}")?;
            // SAFETY: 两个名称都是固定目录 fd 下的单一路径组件。
            let rc = unsafe {
                libc::linkat(
                    info.as_raw_fd(),
                    temp.as_ptr(),
                    info.as_raw_fd(),
                    final_name.as_ptr(),
                    0,
                )
            };
            if rc != 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(error);
                }
                return Ok(false);
            }
            Ok(true)
        })();
        // SAFETY: 仅清理由本次 O_EXCL 创建的临时目录项。
        unsafe {
            libc::unlinkat(info.as_raw_fd(), temp.as_ptr(), 0);
        }
        result
    }
    fn directory(
        parent: &std::fs::File,
        part: &str,
        create: bool,
    ) -> std::io::Result<std::fs::File> {
        let component = name(part)?;
        if create {
            // SAFETY: parent 和 component 在调用期间有效。
            let result = unsafe { libc::mkdirat(parent.as_raw_fd(), component.as_ptr(), 0o700) };
            if result != 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(error);
                }
            }
        }
        open_at(parent, &component, libc::O_RDONLY | libc::O_DIRECTORY, 0)
    }
    /// 在已有 exclude 的**原 inode** 上追加本地排除规则。
    ///
    /// 协议：O_APPEND 新开同一 inode 的写句柄 → 身份复核（与只读基线句柄同 inode、
    /// 路径仍指向它、无硬链接）→ `flock(LOCK_EX|LOCK_NB)` 协作锁（只串行兔维斯自身）
    /// → 锁内重读比对基线 → **单次** write 追加（前导 LF 保证规则独立成行）→ 写后
    /// 复核（内容恰为基线+本次缓冲、身份/链接数不变）。任何一步不符都以错误显式
    /// 报告：不截断、不重写、不换文件、不回滚；副作用是否已发生如实交调用方提示。
    fn append_exclude_rule(
        info: &std::fs::File,
        baseline: &mut std::fs::File,
        exclude_path: &Path,
        baseline_bytes: &[u8],
    ) -> Result<(), String> {
        use std::os::unix::fs::MetadataExt;
        let exclude_name =
            name("exclude").map_err(|error| format!("invalid exclude name: {error}"))?;
        let mut append = match open_at(
            info,
            &exclude_name,
            libc::O_WRONLY | libc::O_APPEND | libc::O_NONBLOCK,
            0,
        ) {
            Ok(file) => file,
            Err(error) => return Err(format!("reopen git exclude for append: {error}")),
        };
        {
            let base_meta = match baseline.metadata() {
                Ok(meta) => meta,
                Err(error) => return Err(format!("stat git exclude baseline: {error}")),
            };
            let append_meta = match append.metadata() {
                Ok(meta) => meta,
                Err(error) => return Err(format!("stat git exclude append: {error}")),
            };
            if base_meta.dev() != append_meta.dev() || base_meta.ino() != append_meta.ino() {
                return Err("git exclude replaced before append".into());
            }
            let current = match std::fs::symlink_metadata(exclude_path) {
                Ok(meta) => meta,
                Err(error) => return Err(format!("stat git exclude path: {error}")),
            };
            if current.file_type().is_symlink()
                || current.dev() != append_meta.dev()
                || current.ino() != append_meta.ino()
                || append_meta.nlink() != 1
            {
                return Err("git exclude identity changed before append".into());
            }
        }
        let lock_rc = unsafe { libc::flock(append.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if lock_rc != 0 {
            return Err("git exclude busy: another upload is updating it".into());
        }
        let result = (|| -> Result<(), String> {
            use std::io::{Read, Seek, SeekFrom, Write};
            if let Err(error) = baseline.seek(SeekFrom::Start(0)) {
                return Err(format!("rewind git exclude baseline: {error}"));
            }
            let mut fresh = Vec::new();
            if let Err(error) = baseline.take(1_048_577).read_to_end(&mut fresh) {
                return Err(format!("reread git exclude: {error}"));
            }
            if fresh.as_slice() != baseline_bytes {
                return Err("git exclude changed during upload (reread mismatch)".into());
            }
            // 前导 LF 仅在基线非空且不以换行结尾时补：并发追加者留下无尾换行内容
            // 也能保证规则独立成行；基线已有尾换行则紧贴追加，不产生多余空行。
            let mut buffer = Vec::with_capacity(GIT_EXCLUDE_LINE.len() + 2);
            if !baseline_bytes.is_empty() && !baseline_bytes.ends_with(b"\n") {
                buffer.push(b'\n');
            }
            buffer.extend_from_slice(GIT_EXCLUDE_LINE.as_bytes());
            buffer.push(b'\n');
            let written = append
                .write(&buffer)
                .map_err(|error| format!("append git exclude: {error}"))?;
            if written != buffer.len() {
                return Err("git exclude partially appended".into());
            }
            // 写后复核：内容恰为基线 + 本次缓冲；身份/链接数仍成立。
            if let Err(error) = baseline.seek(SeekFrom::Start(0)) {
                return Err(format!("rewind git exclude baseline: {error}"));
            }
            let mut after = Vec::new();
            if let Err(error) = baseline.take(1_048_578).read_to_end(&mut after) {
                return Err(format!("verify git exclude: {error}"));
            }
            let mut expected = baseline_bytes.to_vec();
            expected.extend_from_slice(&buffer);
            if after != expected {
                return Err("git exclude changed after append (post-write mismatch)".into());
            }
            let metadata = append
                .metadata()
                .map_err(|error| format!("stat git exclude after append: {error}"))?;
            if metadata.nlink() != 1 {
                return Err("git exclude hardlinked after append".into());
            }
            let current = std::fs::symlink_metadata(exclude_path)
                .map_err(|error| format!("stat git exclude path after append: {error}"))?;
            if current.file_type().is_symlink()
                || current.dev() != metadata.dev()
                || current.ino() != metadata.ino()
            {
                return Err("git exclude path replaced after append".into());
            }
            Ok(())
        })();
        unsafe { libc::flock(append.as_raw_fd(), libc::LOCK_UN) };
        result
    }
    if session_id.contains('\0')
        || !matches!(Path::new(session_id).components().collect::<Vec<_>>().as_slice(), [std::path::Component::Normal(part)] if *part == std::ffi::OsStr::new(session_id))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid session id",
        ));
    }
    // 与 `write_attachment`（非 unix 路径）同口径：目标项目目录可能尚未创建
    // （新建会话/合成工作区），先幂等建目录再以 O_NOFOLLOW 打开真实目录。
    // 不做这一步会把「目录不存在」当成 500 写盘失败，而不是正常创建附件目录。
    if create_cwd {
        std::fs::create_dir_all(cwd)?;
    }
    let root = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(cwd)?;
    // 先打开已有 Git 路径；链接或其他异常在附件落盘前拒绝。
    // 前置阶段的排除维护失败也计入警告，与追加阶段统一随回执返回。
    let git_path = cwd.join(".git");
    let mut exclude_warning: Option<String> = None;
    let mut exclude = match std::fs::symlink_metadata(&git_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
        Ok(meta) if meta.file_type().is_file() => None,
        Ok(_) => {
            let git = match directory(&root, ".git", false) {
                Ok(git) => Some(git),
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    log::warn!("附件 Git 目录不可访问: {error}");
                    exclude_warning = Some(format!("git directory not accessible: {error}"));
                    None
                }
                Err(error) => return Err(error),
            };
            let info = match git
                .as_ref()
                .map(|git| directory(git, "info", true))
                .transpose()
            {
                Ok(info) => info,
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    log::warn!("附件本地排除目录不可写: {error}");
                    exclude_warning = Some(format!("git info directory not writable: {error}"));
                    None
                }
                Err(error) => return Err(error),
            };
            #[cfg(test)]
            tests::before_exclude_open();
            // 可观察到的竞争创建：缺席观察后他人抢先建文件（linkat EEXIST）。
            // 此时绝不追加规则，整体退避并以 excludeWarning 如实上报。
            let mut creation_competed = false;
            match info
                .as_ref()
                .map(|info| {
                    let exclude_name = name("exclude")?;
                    match open_at(info, &exclude_name, libc::O_RDONLY | libc::O_NONBLOCK, 0) {
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            #[cfg(test)]
                            tests::before_exclude_create();
                            let created = create_exclude_if_absent(info)?;
                            if !created {
                                creation_competed = true;
                            }
                            open_at(info, &exclude_name, libc::O_RDONLY | libc::O_NONBLOCK, 0)
                        }
                        result => result,
                    }
                })
                .transpose()
            {
                Ok(Some(file)) => {
                    let metadata = file.metadata()?;
                    if !metadata.is_file() || metadata.nlink() != 1 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "unsafe git exclude",
                        ));
                    }
                    #[cfg(test)]
                    tests::after_exclude_check();
                    let same_path =
                        |handle: &std::fs::File, path: &Path| -> std::io::Result<bool> {
                            let opened = handle.metadata()?;
                            let current = std::fs::symlink_metadata(path)?;
                            Ok(!current.file_type().is_symlink()
                                && opened.dev() == current.dev()
                                && opened.ino() == current.ino())
                        };
                    let info_handle = info.as_ref().expect("exclude requires info directory");
                    if file.metadata()?.nlink() != 1
                        || !same_path(
                            git.as_ref().expect("exclude requires git directory"),
                            &git_path,
                        )?
                        || !same_path(info_handle, &git_path.join("info"))?
                        || !same_path(&file, &git_path.join("info/exclude"))?
                    {
                        return Err(std::io::Error::other("git exclude changed during upload"));
                    }
                    Some((
                        file,
                        git.expect("exclude requires git directory"),
                        info.expect("exclude requires info directory"),
                        creation_competed,
                    ))
                }
                Ok(None) => None,
                Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Err(error),
                Err(error) => {
                    log::warn!("附件本地排除文件不可写: {error}");
                    exclude_warning = Some(format!("git exclude not writable: {error}"));
                    None
                }
            }
        }
    };
    let attachment_root = directory(&root, ATTACHMENT_DIR_NAME, true)?;
    let session_dir = directory(&attachment_root, session_id, true)?;
    // 写入未完成前只允许暂存文件存在。发布使用同一套按目录句柄核验、独占改名的管线。
    let directories = anchored::Directories::open(cwd, session_id)?;
    directories.verify_opened(&root, &attachment_root, &session_dir)?;
    let mut staged = directories.stage()?;
    staged.file.write_all(bytes)?;
    let base = sanitize_file_name(raw_name);
    for n in 0..=u32::MAX {
        let filename = target_name(&base, n);
        #[cfg(test)]
        tests::before_create();
        directories.verify()?;
        #[cfg(all(target_os = "macos", any(test, feature = "opencode-coordinator-tests")))]
        publish_probe::reached(cwd, false);
        before_publish()?;
        match staged.publish(&filename) {
            Ok(()) => {
                #[cfg(all(
                    target_os = "macos",
                    any(test, feature = "opencode-coordinator-tests")
                ))]
                publish_probe::reached(cwd, true);
                let file = &staged.file;
                #[cfg(test)]
                tests::after_attachment_write();
                let path = attachment_dir(cwd, session_id).join(&filename);
                let same = |handle: &std::fs::File, path: &Path| -> std::io::Result<bool> {
                    let opened = handle.metadata()?;
                    let current = std::fs::symlink_metadata(path)?;
                    Ok(!current.file_type().is_symlink()
                        && opened.dev() == current.dev()
                        && opened.ino() == current.ino())
                };
                if !same(&root, cwd)?
                    || !same(&attachment_root, &cwd.join(ATTACHMENT_DIR_NAME))?
                    || !same(&session_dir, &attachment_dir(cwd, session_id))?
                    || !same(file, &path)?
                {
                    return Err(std::io::Error::other(
                        "attachment path changed during write",
                    ));
                }
                #[cfg(test)]
                tests::after_inode_check();
                if let Some((exclude, git, info, creation_competed)) = exclude.as_mut() {
                    // 附件已落盘：排除侧身份复核失败只降级为警告并跳过更新，
                    // 绝不整单报错——那会跳过索引、留下未管理文件并诱发重复上传。
                    // 附件文件自身的路径身份检查（上方）仍是硬失败。
                    let exclude_intact =
                        exclude.metadata().map(|m| m.nlink() == 1).unwrap_or(false)
                            && same(git, &git_path).unwrap_or(false)
                            && same(info, &git_path.join("info")).unwrap_or(false)
                            && same(exclude, &git_path.join("info/exclude")).unwrap_or(false);
                    let update = if !exclude_intact {
                        Err("git exclude changed during upload; rule not auto-added".to_string())
                    } else {
                        (|| -> Result<(), String> {
                            // 观察到竞争创建（缺席→他人抢先创建）：整体退避，规则不自动追加，
                            // pending 状态保留，由用户自行补写。
                            if *creation_competed {
                                return Err("git exclude appeared during upload (competing creation); rule not auto-added".into());
                            }
                            let mut content = Vec::new();
                            if let Err(error) =
                                (&mut *exclude).take(1_048_577).read_to_end(&mut content)
                            {
                                return Err(format!("read git exclude: {error}"));
                            }
                            if content.len() > 1_048_576 {
                                return Err("git exclude too large".into());
                            }
                            let text = String::from_utf8_lossy(&content);
                            if text.lines().any(|line| line.trim() == GIT_EXCLUDE_LINE) {
                                return Ok(());
                            }
                            #[cfg(test)]
                            tests::before_exclude_write();
                            // 已有 exclude 缺规则：在**原 inode** 上追加（保全内容、权限与
                            // inode 身份）。协作锁只串行兔维斯自身；锁内重读比对，冲突/
                            // 竞态显式报告为警告，绝不截断重写或换文件。
                            append_exclude_rule(
                                info,
                                exclude,
                                &git_path.join("info/exclude"),
                                &content,
                            )
                        })()
                    };
                    if let Err(warning) = update {
                        log::warn!("附件本地排除未确认追加: {warning}");
                        exclude_warning = Some(warning);
                    }
                }
                if !same(&root, cwd)?
                    || !same(&attachment_root, &cwd.join(ATTACHMENT_DIR_NAME))?
                    || !same(&session_dir, &attachment_dir(cwd, session_id))?
                    || !same(file, &path)?
                {
                    return Err(std::io::Error::other(
                        "attachment path changed during write",
                    ));
                }
                return Ok((path, exclude_warning));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::other("attachment name space exhausted"))
}

// ---- 数据管理（C5，桌面端「数据管理」卡片的数据源）----
//
// 附件分散在各项目目录（.tuvis-attachments/<会话>/），桌面端要列出/清理就必须
// 知道「哪些项目有附件」——索引文件 ~/.tuvis/attachments-index.json 在上传时
// 追加一条（服务端写入，客户端零路径输入），是项目发现的唯一可信来源。

// 所有索引写入共用锁，避免并发读改写互相覆盖。
static INDEX_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 索引条目（~/.tuvis/attachments-index.json 数组元素）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AttachmentIndexEntry {
    /// 会话工作目录（.tuvis-attachments 所在项目）
    pub project: String,
    pub session: String,
    pub tool: String,
    /// 消毒后的落盘文件名
    pub name: String,
    /// 落盘绝对路径
    pub path: String,
    pub size: u64,
    /// 毫秒时间戳
    pub ts: i64,
}

/// 索引文件路径（home 注入，测试可 tempdir）
pub fn index_path(home: &Path) -> PathBuf {
    home.join(ATTACHMENT_DIR_NAME.trim_start_matches('.'))
        .join("attachments-index.json")
}

/// 读索引（文件缺失/损坏 → 空数组防御）
pub fn read_index(home: &Path) -> Vec<AttachmentIndexEntry> {
    let _guard = INDEX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    read_index_unlocked(home)
}

fn read_index_unlocked(home: &Path) -> Vec<AttachmentIndexEntry> {
    let raw = std::fs::read_to_string(index_path(home)).unwrap_or_default();
    serde_json::from_str(&raw).unwrap_or_default()
}

/// 追加索引条目（IO）：目录不存在即建；写失败仅日志（索引是管理面数据源，
/// 丢失只影响桌面列出，不影响附件本身）
pub fn append_index_entry(home: &Path, entry: &AttachmentIndexEntry) {
    let _guard = INDEX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = read_index_unlocked(home);
    all.push(entry.clone());
    let file = index_path(home);
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_string_pretty(&all) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&file, json) {
                log::warn!("附件索引写入失败（不影响附件本身）: {e}");
            }
        }
        Err(e) => log::warn!("附件索引序列化失败: {e}"),
    }
}

/// 剔除某项目的全部索引条目（清理动作后调用，与磁盘删除配套）
pub fn prune_index_for_project(home: &Path, project: &str) {
    let _guard = INDEX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let all = read_index_unlocked(home);
    let kept: Vec<_> = all
        .into_iter()
        .filter(|e| !e.project.eq_ignore_ascii_case(project))
        .collect();
    let file = index_path(home);
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_string_pretty(&kept) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&file, json) {
                log::warn!("附件索引回写失败: {e}");
            }
        }
        Err(e) => log::warn!("附件索引序列化失败: {e}"),
    }
}

/// P1-UPLOAD：Tuvis 自管隔离暂存根（`<home>/.tuvis/codex-staging/`）。
/// 不写入会话项目目录，也不触碰 `.git/info/exclude`；手机只拿不透明 `attachment_id`，
/// 预览时按 `(device_id, session_id, attachment_id)` 核权后读取。
#[cfg(target_os = "macos")]
const CODEX_STAGING_DIR: &str = "codex-staging";
#[cfg(target_os = "macos")]
const CODEX_STAGING_META_MAX_BYTES: u64 = 16 * 1024;
#[cfg(target_os = "macos")]
pub const CODEX_STAGING_MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StagedAttachmentMeta {
    pub attachment_id: String,
    pub device_id: String,
    pub session_id: String,
    pub file_name: String,
    pub size: u64,
    pub ts: i64,
    #[serde(default)]
    pub mime: Option<String>,
    /// 落盘内容的 SHA-256（十六进制）。预览时必须与实际打开的文件重新计算值一致，
    /// 同长度替换/错位记录都不能冒充原附件。旧记录缺该字段 → 拒绝读取（fail-closed）。
    #[serde(default)]
    pub sha256: Option<String>,
}

/// 暂存内容摘要（小写十六进制，64 字符）。
#[cfg(target_os = "macos")]
pub fn staged_digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 暂存 files 目录内现存文件的 (dev, ino) 清单（有界扫描；目录不存在 → 空）。
/// 通用 `/file` 用它做**按 inode 的别名拒绝**——同一对象换个路径/硬链接也不能
/// 被当普通文件放行。扫描上限 [`STAGING_IDENTITY_SCAN_MAX`] 项。
#[cfg(target_os = "macos")]
// `Err(())` 不是错误信息缺失，而是刻意的"结论不可得"信号：调用方只能 fail-closed。
// 换成具名错误类型不会增加信息，反而暗示可分类处理。
#[allow(clippy::result_unit_err)]
pub fn staging_file_identities(home: &Path) -> Result<Vec<(u64, u64)>, ()> {
    use std::os::unix::fs::MetadataExt as _;
    const STAGING_IDENTITY_SCAN_MAX: usize = 4096;
    let files_dir = home.join(".tuvis").join(CODEX_STAGING_DIR).join("files");
    let entries = match std::fs::read_dir(&files_dir) {
        Ok(entries) => entries,
        // 目录不存在 = 本进程从未暂存过（可证空集）
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        // 不可读/非目录 = 结论不可得 → 调用方必须拒绝（fail-closed）
        Err(_) => return Err(()),
    };
    let mut out = Vec::new();
    for entry in entries {
        if out.len() >= STAGING_IDENTITY_SCAN_MAX {
            // 超出扫描上限 = 清单不完整 → 不可下结论
            return Err(());
        }
        let Ok(entry) = entry else { return Err(()) };
        let Ok(meta) = entry.metadata() else {
            return Err(());
        };
        if meta.is_file() {
            out.push((meta.dev(), meta.ino()));
        }
    }
    Ok(out)
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagedPreviewError {
    InvalidId,
    NotFound,
    Forbidden,
    TooLarge,
    Io,
}

#[cfg(target_os = "macos")]
pub fn is_valid_staged_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(target_os = "macos")]
mod unix_staging {
    use std::ffi::CString;
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::path::Path;

    fn cstr(s: &str) -> Result<CString, String> {
        CString::new(s).map_err(|_| "invalid staging path component".to_owned())
    }

    pub(super) fn open_root_dir(path: &Path) -> Result<File, std::io::Error> {
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid path"))?;
        let fd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn ensure_dir_at(parent: &File, name: &str) -> Result<File, String> {
        let cname = cstr(name)?;
        let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), cname.as_ptr(), 0o700) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(format!("mkdirat {name} failed: {err}"));
            }
        }
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                cname.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(format!(
                "openat dir {name} failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn open_dir_at(parent: &File, name: &str) -> Result<File, std::io::Error> {
        let cname = CString::new(name)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid name"))?;
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                cname.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn create_file_at(parent: &File, name: &str) -> Result<File, String> {
        let cname = cstr(name)?;
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                cname.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(format!(
                "create file {name} failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn open_file_at(parent: &File, name: &str) -> Result<File, std::io::Error> {
        let cname = CString::new(name)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid name"))?;
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                cname.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn unlink_at(parent: &File, name: &str) {
        if let Ok(cname) = CString::new(name) {
            unsafe {
                libc::unlinkat(parent.as_raw_fd(), cname.as_ptr(), 0);
            }
        }
    }
}

/// 将 Codex Desktop 暂存附件写入 Tuvis 自管隔离目录（零项目树、零 `.git/info/exclude` 变更）。
#[cfg(target_os = "macos")]
pub fn write_tuvis_staged_attachment(
    home: &Path,
    device_id: &str,
    session_id: &str,
    raw_name: &str,
    bytes: &[u8],
    now_ms: i64,
) -> Result<StagedAttachmentMeta, String> {
    if bytes.len() as u64 > CODEX_STAGING_MAX_IMAGE_BYTES {
        return Err("staged attachment exceeds maximum PNG size".to_owned());
    }
    if !valid_staged_png(bytes) {
        return Err("staged attachment is not a valid PNG".to_owned());
    }
    let attachment_id = format!("{:032x}", rand::random::<u128>());
    let file_name = sanitize_file_name(raw_name);
    let meta = StagedAttachmentMeta {
        attachment_id: attachment_id.clone(),
        device_id: device_id.to_owned(),
        session_id: session_id.to_owned(),
        file_name,
        size: bytes.len() as u64,
        ts: now_ms,
        mime: Some("image/png".to_owned()),
        sha256: Some(staged_digest(bytes)),
    };
    let meta_json =
        serde_json::to_vec(&meta).map_err(|e| format!("serialize staged meta failed: {e}"))?;
    let meta_name = format!("{attachment_id}.json");

    #[cfg(unix)]
    {
        let home_dir = unix_staging::open_root_dir(home)
            .map_err(|e| format!("open staging home failed: {e}"))?;
        let tuvis_dir = unix_staging::ensure_dir_at(&home_dir, ".tuvis")?;
        let root_dir = unix_staging::ensure_dir_at(&tuvis_dir, CODEX_STAGING_DIR)?;
        let files_dir = unix_staging::ensure_dir_at(&root_dir, "files")?;
        let meta_dir = unix_staging::ensure_dir_at(&root_dir, "meta")?;

        let mut data_file = unix_staging::create_file_at(&files_dir, &attachment_id)?;
        if let Err(e) = std::io::Write::write_all(&mut data_file, bytes) {
            unix_staging::unlink_at(&files_dir, &attachment_id);
            return Err(format!("write staged file failed: {e}"));
        }
        let mut meta_file = match unix_staging::create_file_at(&meta_dir, &meta_name) {
            Ok(f) => f,
            Err(e) => {
                unix_staging::unlink_at(&files_dir, &attachment_id);
                return Err(e);
            }
        };
        if let Err(e) = std::io::Write::write_all(&mut meta_file, &meta_json) {
            unix_staging::unlink_at(&meta_dir, &meta_name);
            unix_staging::unlink_at(&files_dir, &attachment_id);
            return Err(format!("write staged meta failed: {e}"));
        }
        Ok(meta)
    }

    #[cfg(not(unix))]
    {
        let tuvis_dir = home.join(".tuvis");
        let root = tuvis_dir.join(CODEX_STAGING_DIR);
        let files_dir = root.join("files");
        let meta_dir = root.join("meta");
        ensure_private_dir(&tuvis_dir)?;
        ensure_private_dir(&root)?;
        ensure_private_dir(&files_dir)?;
        ensure_private_dir(&meta_dir)?;
        let data_path = files_dir.join(&attachment_id);
        let meta_path = meta_dir.join(&meta_name);
        std::fs::write(&data_path, bytes).map_err(|e| format!("write staged file failed: {e}"))?;
        if let Err(e) = std::fs::write(&meta_path, &meta_json) {
            let _ = std::fs::remove_file(&data_path);
            return Err(format!("write staged meta failed: {e}"));
        }
        Ok(meta)
    }
}

/// 按 `(device_id, session_id, attachment_id)` 核权读取 Tuvis 自管暂存附件。
#[cfg(target_os = "macos")]
pub fn read_tuvis_staged_attachment(
    home: &Path,
    device_id: &str,
    session_id: &str,
    attachment_id: &str,
) -> Result<(Vec<u8>, String, String), StagedPreviewError> {
    if !is_valid_staged_id(attachment_id) {
        return Err(StagedPreviewError::InvalidId);
    }
    let meta_name = format!("{attachment_id}.json");

    let (meta_file, files_dir) = {
        let map_open_err = |e: std::io::Error| {
            if e.kind() == std::io::ErrorKind::NotFound {
                StagedPreviewError::NotFound
            } else {
                StagedPreviewError::Forbidden
            }
        };
        let home_dir = unix_staging::open_root_dir(home).map_err(map_open_err)?;
        let tuvis_dir = unix_staging::open_dir_at(&home_dir, ".tuvis").map_err(map_open_err)?;
        let root_dir =
            unix_staging::open_dir_at(&tuvis_dir, CODEX_STAGING_DIR).map_err(map_open_err)?;
        let files_dir = unix_staging::open_dir_at(&root_dir, "files").map_err(map_open_err)?;
        let meta_dir = unix_staging::open_dir_at(&root_dir, "meta").map_err(map_open_err)?;
        let meta_file = unix_staging::open_file_at(&meta_dir, &meta_name).map_err(map_open_err)?;
        (meta_file, files_dir)
    };

    let meta_fs = meta_file.metadata().map_err(|_| StagedPreviewError::Io)?;
    if !meta_fs.is_file() || meta_fs.len() > CODEX_STAGING_META_MAX_BYTES {
        return Err(StagedPreviewError::Forbidden);
    }
    let mut meta_bytes = Vec::with_capacity(meta_fs.len() as usize);
    std::io::Read::read_to_end(
        &mut std::io::Read::take(meta_file, CODEX_STAGING_META_MAX_BYTES + 1),
        &mut meta_bytes,
    )
    .map_err(|_| StagedPreviewError::Io)?;
    if meta_bytes.len() as u64 > CODEX_STAGING_META_MAX_BYTES {
        return Err(StagedPreviewError::Forbidden);
    }
    let meta: StagedAttachmentMeta =
        serde_json::from_slice(&meta_bytes).map_err(|_| StagedPreviewError::Forbidden)?;
    if meta.attachment_id != attachment_id
        || meta.device_id != device_id
        || meta.session_id != session_id
        || meta.mime.as_deref().is_some_and(|m| m != "image/png")
    {
        return Err(StagedPreviewError::Forbidden);
    }
    if meta.size > CODEX_STAGING_MAX_IMAGE_BYTES {
        return Err(StagedPreviewError::TooLarge);
    }

    let data_file = unix_staging::open_file_at(&files_dir, attachment_id).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            StagedPreviewError::NotFound
        } else {
            StagedPreviewError::Forbidden
        }
    })?;

    let data_fs = data_file.metadata().map_err(|_| StagedPreviewError::Io)?;
    if !data_fs.is_file() {
        return Err(StagedPreviewError::Forbidden);
    }
    if data_fs.len() > CODEX_STAGING_MAX_IMAGE_BYTES {
        return Err(StagedPreviewError::TooLarge);
    }
    if data_fs.len() != meta.size {
        return Err(StagedPreviewError::Forbidden);
    }
    let mut bytes = Vec::with_capacity(data_fs.len() as usize);
    std::io::Read::read_to_end(
        &mut std::io::Read::take(data_file, CODEX_STAGING_MAX_IMAGE_BYTES + 1),
        &mut bytes,
    )
    .map_err(|_| StagedPreviewError::Io)?;
    if bytes.len() as u64 > CODEX_STAGING_MAX_IMAGE_BYTES {
        return Err(StagedPreviewError::TooLarge);
    }
    if bytes.len() as u64 != meta.size || !valid_staged_png(&bytes) {
        return Err(StagedPreviewError::Forbidden);
    }
    // 记录↔实际打开文件的绑定：摘要必须与落盘时一致（同长度替换/错位记录拒绝）。
    // 旧记录缺摘要 → 同样拒绝（fail-closed，不放行无法绑定的对象）。
    let Some(recorded) = meta.sha256.as_deref().filter(|v| v.len() == 64) else {
        return Err(StagedPreviewError::Forbidden);
    };
    if staged_digest(&bytes) != recorded {
        return Err(StagedPreviewError::Forbidden);
    }
    Ok((bytes, "image/png".to_owned(), meta.file_name))
}

/// 项目附件占用统计（IO：递归走 <project>/.tuvis-attachments）；目录不存在 → (0, 0)
pub fn project_attachment_stats(project: &Path) -> (u64, u64) {
    let root = project.join(ATTACHMENT_DIR_NAME);
    let mut files: u64 = 0;
    let mut bytes: u64 = 0;
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                files += 1;
                bytes += meta.len();
            }
        }
    }
    (files, bytes)
}

/// 清理某项目的附件目录（IO：整目录删除——用户裁决：随项目生命周期、收尾清理）
pub fn clean_project_attachments(project: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(project.join(ATTACHMENT_DIR_NAME)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()), // 已清理 = 幂等成功
        Err(e) => Err(e),
    }
}

#[cfg(all(test, unix))]
#[path = "attachment_publish_tests.rs"]
mod attachment_publish_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[cfg(unix)]
    static UPLOAD_HARDLINKS: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<String, PathBuf>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

    #[cfg(unix)]
    pub(crate) fn register_upload_exclude_hardlink(project: &Path, external: PathBuf) {
        UPLOAD_HARDLINKS
            .lock()
            .unwrap()
            .insert(project.to_string_lossy().into_owned(), external);
    }

    #[cfg(unix)]
    pub(crate) fn arm_upload_exclude_hardlink(project: &str) {
        if let Some(external) = UPLOAD_HARDLINKS.lock().unwrap().remove(project) {
            let exclude = Path::new(project).join(".git/info/exclude");
            let saved = Path::new(project).join(".tuvis-attachments/sess_att/a.txt");
            AFTER_INODE_CHECK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    assert_eq!(std::fs::read(&saved).unwrap(), b"payload");
                    std::fs::hard_link(exclude, external).unwrap();
                }));
            });
        }
    }
    use crate::test_support::{temp_dir, TestDir};

    /// 本族每个用例的临时目录：唯一性来自 `test_support`（pid + 进程内原子序号），
    /// **不再**用 `as_nanos()`——旧写法同一微秒内撞名，并行用例互相
    /// `remove_dir_all`（存量 flake 根因，见 `test_support` 模块文档）。
    fn tempdir() -> TestDir {
        temp_dir("mam-attach-test")
    }

    // ---- sanitize_file_name ----

    #[test]
    #[cfg_attr(
        not(windows),
        ignore = "断言 Windows 形态（bash 包装/反斜杠分隔符语义）；非 Windows 平台行为另测"
    )]
    fn sanitize_strips_path_traversal_and_separators() {
        // 路径注入三形态：正斜杠 / 反斜杠 / 盘符——全部只剩最后一段
        assert_eq!(sanitize_file_name("a/b/c.png"), "c.png");
        assert_eq!(sanitize_file_name("..\\..\\evil.txt"), "evil.txt");
        assert_eq!(sanitize_file_name("C:\\Users\\x\\图.png"), "图.png");
        // 纯 ".." → 无有效名 → 兜底 file
        assert_eq!(sanitize_file_name(".."), "file");
        assert_eq!(sanitize_file_name("."), "file");
        assert_eq!(sanitize_file_name(""), "file");
    }

    #[test]
    fn sanitize_keeps_cjk_and_replaces_controls() {
        // CJK 保留（附件名中文是常态）；控制字符/符号替换为 _
        assert_eq!(sanitize_file_name("设计稿 v2(终).png"), "设计稿 v2(终).png");
        assert_eq!(sanitize_file_name("a\u{0001}b<c>d*e"), "a_b_c_d_e");
    }

    #[test]
    fn sanitize_trims_dots_and_caps_length() {
        assert_eq!(sanitize_file_name("  .hidden.log.  "), "hidden.log");
        let long = "名".repeat(200);
        let out = sanitize_file_name(&long);
        assert_eq!(out.chars().count(), MAX_FILE_NAME_CHARS);
    }

    // ---- attachment_dir ----

    #[test]
    fn attachment_dir_is_cwd_dot_mam_session() {
        let dir = attachment_dir(Path::new("E:/proj"), "sess_abc");
        let s = dir.to_string_lossy().replace('\\', "/");
        assert!(s.ends_with("/.tuvis-attachments/sess_abc"), "{s}");
        assert!(s.contains("E:/proj"), "{s}");
    }

    // ---- pending_git_exclude / ensure_git_exclude ----

    #[test]
    fn exclude_skipped_for_non_git_project() {
        let root = tempdir();
        // 无 .git → None（不写任何排除文件——用户定案：非 git 项目跳过）
        assert_eq!(pending_git_exclude(&root, GIT_EXCLUDE_LINE), None);
        assert!(!root.join(".git").exists());
    }

    #[test]
    fn exclude_appended_once_then_idempotent() {
        let root = tempdir();
        std::fs::create_dir_all(root.join(".git").join("info")).unwrap();
        // 首次：待追加
        let file = pending_git_exclude(&root, GIT_EXCLUDE_LINE).expect("首份附件应待追加");
        assert!(file.ends_with("info/exclude"));
        ensure_git_exclude(&root, GIT_EXCLUDE_LINE);
        let content = std::fs::read_to_string(&file).unwrap();
        assert!(content.contains(".tuvis-attachments/"), "{content}");
        // 幂等：第二次不再追加（行数不涨）
        assert_eq!(pending_git_exclude(&root, GIT_EXCLUDE_LINE), None);
        ensure_git_exclude(&root, GIT_EXCLUDE_LINE);
        let content2 = std::fs::read_to_string(&file).unwrap();
        assert_eq!(content.matches(".tuvis-attachments/").count(), 1);
        assert_eq!(content2, content);
    }

    #[test]
    fn exclude_append_normalizes_missing_trailing_newline() {
        let root = tempdir();
        std::fs::create_dir_all(root.join(".git").join("info")).unwrap();
        // 既有 exclude 无尾换行 → 追加前补换行（不与已有行粘连）
        std::fs::write(
            root.join(".git").join("info").join("exclude"),
            "node_modules",
        )
        .unwrap();
        ensure_git_exclude(&root, GIT_EXCLUDE_LINE);
        let content =
            std::fs::read_to_string(root.join(".git").join("info").join("exclude")).unwrap();
        assert!(
            content.contains("node_modules\n.tuvis-attachments/"),
            "{content}"
        );
    }

    // 仅测试线程局部闸：把两个上传停在首次创建前，不影响其他并行测试。
    thread_local! {
        static CREATE_BARRIER: std::cell::RefCell<Option<std::sync::Arc<std::sync::Barrier>>> = const { std::cell::RefCell::new(None) };
    }
    pub(super) fn before_create() {
        CREATE_BARRIER.with(|slot| {
            if let Some(barrier) = slot.borrow_mut().take() {
                barrier.wait();
            }
        });
    }

    #[test]
    fn concurrent_same_name_uploads_keep_distinct_bytes() {
        let root = tempdir();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let paths = std::thread::scope(|scope| {
            let workers: Vec<_> = [b"first".as_slice(), b"second".as_slice()]
                .into_iter()
                .map(|bytes| {
                    let barrier = barrier.clone();
                    let root = &root;
                    scope.spawn(move || {
                        CREATE_BARRIER.with(|slot| *slot.borrow_mut() = Some(barrier));
                        let path = write_attachment(root, "s", "same.txt", bytes).unwrap();
                        (path, bytes)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_ne!(paths[0].0, paths[1].0, "独占创建必须给每个上传不同路径");
        for (path, expected) in paths {
            assert_eq!(std::fs::read(path).unwrap(), expected);
        }
    }

    #[test]
    fn failed_write_never_deletes_or_overwrites_another_upload() {
        use std::io::Write;
        let root = tempdir();
        let dir = attachment_dir(&root, "s");
        std::fs::create_dir_all(&dir).unwrap();
        let (path, file) = unique_target(&dir, "same.txt").unwrap();
        let other = write_attachment(&root, "s", "same.txt", b"other").unwrap();
        let result = write_owned(file, path.clone(), |file| {
            file.write_all(b"partial")?;
            Err(std::io::Error::other("injected disk write failure"))
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(other).unwrap(), b"other");
        assert_eq!(std::fs::read(path).unwrap(), b"partial");
    }

    #[cfg(unix)]
    #[test]
    fn attachment_root_symlink_to_external_directory_is_rejected() {
        use std::os::unix::fs::symlink;
        let project = tempdir();
        let external = tempdir();
        std::fs::write(external.join("sentinel"), b"untouched").unwrap();
        symlink(&*external, project.join(ATTACHMENT_DIR_NAME)).unwrap();

        let result = write_attachment(&project, "session", "upload.txt", b"payload");
        assert_eq!(
            std::fs::read(external.join("sentinel")).unwrap(),
            b"untouched"
        );
        assert!(!external.join("session").exists(), "外部目录不得出现附件");
        assert!(result.is_err(), "链接的附件根目录必须拒绝写入");
    }

    #[cfg(unix)]
    #[test]
    fn attachment_session_symlink_to_external_directory_is_rejected() {
        use std::os::unix::fs::symlink;
        let project = tempdir();
        let external = tempdir();
        std::fs::write(external.join("sentinel"), b"untouched").unwrap();
        std::fs::create_dir(project.join(ATTACHMENT_DIR_NAME)).unwrap();
        symlink(
            &*external,
            project.join(ATTACHMENT_DIR_NAME).join("session"),
        )
        .unwrap();

        let result = write_attachment(&project, "session", "upload.txt", b"payload");
        assert_eq!(
            std::fs::read(external.join("sentinel")).unwrap(),
            b"untouched"
        );
        assert!(
            !external.join("upload.txt").exists(),
            "外部目录不得出现附件"
        );
        assert!(result.is_err(), "链接的会话目录必须拒绝写入");
    }

    #[cfg(unix)]
    #[test]
    fn attachment_git_exclude_symlink_to_external_file_is_rejected() {
        use std::os::unix::fs::symlink;
        let project = tempdir();
        let external = tempdir();
        let sentinel = external.join("sentinel");
        std::fs::write(&sentinel, b"untouched\n").unwrap();
        std::fs::create_dir_all(project.join(".git/info")).unwrap();
        symlink(&sentinel, project.join(".git/info/exclude")).unwrap();

        let result = write_attachment(&project, "session", "upload.txt", b"payload");
        assert_eq!(
            std::fs::read(&sentinel).unwrap(),
            b"untouched\n",
            "外部 exclude 哨兵不得改变"
        );
        assert!(result.is_err(), "链接的 exclude 必须拒绝上传");
        assert!(
            !project.join(ATTACHMENT_DIR_NAME).exists(),
            "拒绝时不得创建附件"
        );
    }

    #[cfg(unix)]
    thread_local! {
        static AFTER_WRITE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    #[cfg(unix)]
    pub(super) fn after_attachment_write() {
        AFTER_WRITE.with(|slot| {
            if let Some(callback) = slot.borrow_mut().take() {
                callback();
            }
        });
    }

    #[cfg(unix)]
    thread_local! {
        static AFTER_EXCLUDE_CHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        static AFTER_INODE_CHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        static BEFORE_EXCLUDE_WRITE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        static BEFORE_EXCLUDE_OPEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        static BEFORE_EXCLUDE_CREATE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    #[cfg(unix)]
    pub(super) fn before_exclude_create() {
        BEFORE_EXCLUDE_CREATE.with(|slot| {
            if let Some(callback) = slot.borrow_mut().take() {
                callback();
            }
        });
    }

    #[cfg(unix)]
    pub(super) fn before_exclude_open() {
        BEFORE_EXCLUDE_OPEN.with(|slot| {
            if let Some(callback) = slot.borrow_mut().take() {
                callback();
            }
        });
    }

    #[cfg(unix)]
    pub(super) fn after_exclude_check() {
        AFTER_EXCLUDE_CHECK.with(|slot| {
            if let Some(callback) = slot.borrow_mut().take() {
                callback();
            }
        });
    }

    #[cfg(unix)]
    pub(super) fn after_inode_check() {
        AFTER_INODE_CHECK.with(|slot| {
            if let Some(callback) = slot.borrow_mut().take() {
                callback();
            }
        });
    }

    #[cfg(unix)]
    pub(super) fn before_exclude_write() {
        BEFORE_EXCLUDE_WRITE.with(|slot| {
            if let Some(callback) = slot.borrow_mut().take() {
                callback();
            }
        });
    }

    #[cfg(unix)]
    fn mutate_before_exclude_write(mutate: impl FnOnce(), root: &Path) -> std::io::Result<PathBuf> {
        let (arrived_tx, arrived_rx) = std::sync::mpsc::sync_channel(0);
        let (resume_tx, resume_rx) = std::sync::mpsc::sync_channel(0);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                BEFORE_EXCLUDE_WRITE.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || {
                        arrived_tx.send(()).unwrap();
                        resume_rx
                            .recv_timeout(std::time::Duration::from_secs(10))
                            .unwrap();
                    }))
                });
                write_attachment(root, "session", "upload.txt", b"payload")
            });
            arrived_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("未到达 exclude 写入屏障");
            mutate();
            resume_tx.send(()).unwrap();
            worker.join().unwrap()
        })
    }

    #[cfg(unix)]
    fn replace_after_write(
        replace: impl FnOnce() + Send + 'static,
        root: &Path,
    ) -> std::io::Result<PathBuf> {
        let arrived = std::sync::Arc::new(std::sync::Barrier::new(2));
        let resume = std::sync::Arc::new(std::sync::Barrier::new(2));
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let arrived = arrived.clone();
                let resume = resume.clone();
                AFTER_WRITE.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || {
                        arrived.wait();
                        resume.wait();
                    }))
                });
                write_attachment(root, "session", "upload.txt", b"payload")
            });
            arrived.wait();
            replace();
            resume.wait();
            worker.join().unwrap()
        })
    }

    #[cfg(unix)]
    #[test]
    fn replaced_attachment_directory_never_returns_wrong_file() {
        let project = tempdir();
        let dir = project.join(".tuvis-attachments/session");
        let moved = project.join("old-session");
        let target = dir.join("upload.txt");
        let result = replace_after_write(
            move || {
                std::fs::rename(&dir, &moved).unwrap();
                std::fs::create_dir(&dir).unwrap();
                std::fs::write(&target, b"different").unwrap();
            },
            &project,
        );
        if let Ok(path) = result {
            assert_eq!(
                std::fs::read(path).unwrap(),
                b"payload",
                "成功回执不得指向替换后的文件"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn replaced_attachment_file_never_returns_wrong_file() {
        let project = tempdir();
        let target = project.join(".tuvis-attachments/session/upload.txt");
        let result = replace_after_write(
            move || {
                std::fs::rename(&target, target.with_extension("old")).unwrap();
                std::fs::write(&target, b"different").unwrap();
            },
            &project,
        );
        if let Ok(path) = result {
            assert_eq!(
                std::fs::read(path).unwrap(),
                b"payload",
                "成功回执不得指向替换后的文件"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn exclude_hard_link_does_not_modify_external_sentinel() {
        let project = tempdir();
        let external = tempdir();
        let sentinel = external.join("sentinel");
        std::fs::write(&sentinel, b"untouched\n").unwrap();
        std::fs::create_dir_all(project.join(".git/info")).unwrap();
        std::fs::hard_link(&sentinel, project.join(".git/info/exclude")).unwrap();
        let _ = write_attachment(&project, "session", "upload.txt", b"payload");
        assert_eq!(std::fs::read(sentinel).unwrap(), b"untouched\n");
    }

    #[cfg(unix)]
    #[test]
    fn session_dot_suffix_does_not_follow_symlink() {
        assert_session_suffix_does_not_follow_symlink("session/.");
    }

    #[cfg(unix)]
    #[test]
    fn session_trailing_slash_does_not_follow_symlink() {
        assert_session_suffix_does_not_follow_symlink("session/");
    }

    #[cfg(unix)]
    fn assert_session_suffix_does_not_follow_symlink(session: &str) {
        use std::os::unix::fs::symlink;
        let project = tempdir();
        let external = tempdir();
        std::fs::create_dir(project.join(".tuvis-attachments")).unwrap();
        symlink(&*external, project.join(".tuvis-attachments/session")).unwrap();
        let result = write_attachment(&project, session, "upload.txt", b"payload");
        assert!(!external.join("upload.txt").exists(), "不得向链接目标写入");
        assert!(result.is_err(), "带分隔符的会话名必须拒绝");
    }

    #[cfg(unix)]
    #[test]
    fn exclude_read_failure_does_not_report_failure_after_attachment_written() {
        let project = tempdir();
        std::fs::create_dir_all(project.join(".git/info")).unwrap();
        std::fs::write(project.join(".git/info/exclude"), [0xff]).unwrap();
        let result = write_attachment(&project, "session", "upload.txt", b"payload");
        let path = result.expect("普通 exclude 维护失败不得丢失已写附件的成功回执");
        assert_eq!(std::fs::read(path).unwrap(), b"payload");
    }

    #[cfg(unix)]
    #[test]
    fn exclude_fifo_does_not_block_upload() {
        const CHILD: &str = "TUVIS_TEST_ATTACHMENT_FIFO_CHILD";
        if let Some(project) = std::env::var_os(CHILD) {
            use std::os::unix::ffi::OsStrExt;
            let project = PathBuf::from(project);
            std::fs::create_dir_all(project.join(".git/info")).unwrap();
            let path = project.join(".git/info/exclude");
            let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            let _ = write_attachment(&project, "session", "upload.txt", b"payload");
            return;
        }
        let project = tempdir();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "remote::attachments::tests::exclude_fifo_does_not_block_upload",
                "--nocapture",
            ])
            .env(CHILD, project.as_os_str())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "FIFO 子进程失败: {status}");
                break;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("exclude FIFO 导致上传阻塞");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn inode_checked_then_replaced_directory_must_not_return_wrong_file() {
        let project = tempdir();
        let dir = project.join(".tuvis-attachments/session");
        let moved = project.join("moved-session");
        AFTER_INODE_CHECK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::rename(&dir, &moved).unwrap();
                std::fs::create_dir(&dir).unwrap();
                std::fs::write(dir.join("upload.txt"), b"different").unwrap();
            }))
        });
        let result = write_attachment(&project, "session", "upload.txt", b"payload");
        if let Ok(path) = result {
            assert_eq!(
                std::fs::read(path).unwrap(),
                b"payload",
                "成功回执指向了替换后的文件"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn inode_checked_then_replaced_file_must_not_return_wrong_file() {
        let project = tempdir();
        let target = project.join(".tuvis-attachments/session/upload.txt");
        AFTER_INODE_CHECK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::rename(&target, target.with_extension("old")).unwrap();
                std::fs::write(&target, b"different").unwrap();
            }))
        });
        let result = write_attachment(&project, "session", "upload.txt", b"payload");
        if let Ok(path) = result {
            assert_eq!(
                std::fs::read(path).unwrap(),
                b"payload",
                "成功回执指向了替换后的文件"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn exclude_new_hard_link_after_check_leaves_external_file_unchanged() {
        let project = tempdir();
        let external = tempdir();
        std::fs::create_dir_all(project.join(".git/info")).unwrap();
        let exclude = project.join(".git/info/exclude");
        let sentinel = external.join("sentinel");
        std::fs::write(&exclude, b"original\n").unwrap();
        let linked = sentinel.clone();
        AFTER_EXCLUDE_CHECK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::hard_link(exclude, linked).unwrap();
            }))
        });
        let _ = write_attachment(&project, "session", "upload.txt", b"payload");
        assert_eq!(std::fs::read(sentinel).unwrap(), b"original\n");
    }

    #[cfg(unix)]
    #[test]
    fn exclude_moved_directory_after_check_does_not_modify_external_file() {
        let project = tempdir();
        let external = tempdir();
        std::fs::create_dir_all(project.join(".git/info")).unwrap();
        let info = project.join(".git/info");
        let moved = external.join("info");
        std::fs::write(info.join("exclude"), b"original\n").unwrap();
        let moved_hook = moved.clone();
        AFTER_EXCLUDE_CHECK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::rename(info, moved_hook).unwrap();
            }))
        });
        let _ = write_attachment(&project, "session", "upload.txt", b"payload");
        assert_eq!(std::fs::read(moved.join("exclude")).unwrap(), b"original\n");
    }

    #[cfg(unix)]
    #[test]
    fn late_exclude_identity_change_returns_saved_attachment_with_warning() {
        let project = tempdir();
        let external = tempdir();
        let exclude = project.join(".git/info/exclude");
        let sentinel = external.join("sentinel");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(&exclude, b"original\n").unwrap();
        let link = sentinel.clone();
        let saved = project.join(".tuvis-attachments/session/upload.txt");
        AFTER_INODE_CHECK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                assert_eq!(std::fs::read(&saved).unwrap(), b"payload");
                std::fs::hard_link(exclude, link).unwrap();
            }));
        });
        let (path, warning) =
            write_attachment_with_exclude_warning(&project, "session", "upload.txt", b"payload")
                .expect("附件已落盘，排除文件复核失败应返回成功和警告");
        assert_eq!(std::fs::read(path).unwrap(), b"payload");
        assert!(warning.is_some());
        assert_eq!(std::fs::read(sentinel).unwrap(), b"original\n");
    }

    #[cfg(unix)]
    #[test]
    fn exclude_hard_link_created_during_attachment_write_leaves_external_file_unchanged() {
        let project = tempdir();
        let external = tempdir();
        let exclude = project.join(".git/info/exclude");
        let sentinel = external.join("sentinel");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(&exclude, b"original\n").unwrap();
        let linked = sentinel.clone();
        let _ = replace_after_write(
            move || {
                std::fs::hard_link(exclude, linked).unwrap();
            },
            &project,
        );
        assert_eq!(
            std::fs::read(sentinel).unwrap(),
            b"original\n",
            "新增外部硬链接后不得写入 exclude"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exclude_info_moved_during_attachment_write_leaves_external_file_unchanged() {
        let project = tempdir();
        let external = tempdir();
        let info = project.join(".git/info");
        let moved = external.join("info");
        std::fs::create_dir_all(&info).unwrap();
        std::fs::write(info.join("exclude"), b"original\n").unwrap();
        let destination = moved.clone();
        let _ = replace_after_write(
            move || {
                std::fs::rename(info, destination).unwrap();
            },
            &project,
        );
        assert_eq!(
            std::fs::read(moved.join("exclude")).unwrap(),
            b"original\n",
            "移出项目后的 exclude 不得被修改"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exclude_final_check_then_hard_link_preserves_external_content() {
        let project = tempdir();
        let external = tempdir();
        let exclude = project.join(".git/info/exclude");
        let sentinel = external.join("sentinel");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(&exclude, b"original\n").unwrap();
        let _ = mutate_before_exclude_write(
            || {
                std::fs::hard_link(&exclude, &sentinel).unwrap();
            },
            &project,
        );
        assert_eq!(
            std::fs::read(&sentinel).unwrap(),
            b"original\n",
            "最终检查后新增的外部硬链接不得被修改"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exclude_final_check_then_info_move_preserves_external_content() {
        let project = tempdir();
        let external = tempdir();
        let info = project.join(".git/info");
        let moved = external.join("info");
        std::fs::create_dir_all(&info).unwrap();
        std::fs::write(info.join("exclude"), b"original\n").unwrap();
        let _ = mutate_before_exclude_write(
            || {
                std::fs::rename(&info, &moved).unwrap();
            },
            &project,
        );
        assert_eq!(
            std::fs::read(moved.join("exclude")).unwrap(),
            b"original\n",
            "最终检查后移出项目的 exclude 不得被修改"
        );
    }

    #[cfg(unix)]
    #[test]
    fn inaccessible_git_directory_does_not_block_attachment_upload() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let project = tempdir();
        let git = project.join(".git");
        std::fs::create_dir(&git).unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = write_attachment(&project, "session", "upload.txt", b"payload");
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = result.expect(".git 权限不足不得阻止附件上传");
        assert_eq!(std::fs::read(path).unwrap(), b"payload");
    }

    #[cfg(unix)]
    #[test]
    fn nul_session_id_has_no_filesystem_side_effects() {
        let project = tempdir();
        std::fs::create_dir(project.join(".git")).unwrap();
        let error =
            write_attachment(&project, "bad\0session", "upload.txt", b"payload").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!project.join(".git/info").exists());
        assert!(!project.join(".tuvis-attachments").exists());
    }

    #[cfg(unix)]
    #[test]
    fn inaccessible_git_info_is_best_effort_for_attachment_upload() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let project = tempdir();
        let info = project.join(".git/info");
        std::fs::create_dir_all(&info).unwrap();
        std::fs::set_permissions(&info, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = write_attachment(&project, "session", "upload.txt", b"payload");
        std::fs::set_permissions(&info, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = result.expect("普通 Git 目录权限不足不得阻止附件上传");
        assert_eq!(std::fs::read(path).unwrap(), b"payload");
        assert!(
            !info.join("exclude").exists(),
            "权限不足时规则未自动添加，不能宣称 Git 零污染"
        );
        assert!(
            pending_git_exclude(&project, GIT_EXCLUDE_LINE).is_some(),
            "必须明确显示排除规则未自动添加"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exclude_existing_regular_file_gets_missing_rule_without_competition() {
        let project = tempdir();
        let exclude = project.join(".git/info/exclude");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(&exclude, b"user-pattern\n").unwrap();

        let path = write_attachment(&project, "session", "upload.txt", b"payload").unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"payload");
        assert_eq!(
            std::fs::read(&exclude).unwrap(),
            b"user-pattern\n.tuvis-attachments/\n",
            "普通文件无竞争时应保留用户规则并添加附件排除规则"
        );
        assert!(
            pending_git_exclude(&project, GIT_EXCLUDE_LINE).is_none(),
            "规则已添加后不应继续提示待处理"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exclude_existing_rule_remains_byte_identical() {
        use std::os::unix::fs::MetadataExt;
        let project = tempdir();
        let exclude = project.join(".git/info/exclude");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        let original = b"# user\n.tuvis-attachments/\ncustom\n";
        std::fs::write(&exclude, original).unwrap();
        let before = std::fs::metadata(&exclude).unwrap();
        write_attachment(&project, "session", "upload.txt", b"payload").unwrap();
        let after = std::fs::metadata(&exclude).unwrap();
        assert_eq!(std::fs::read(&exclude).unwrap(), original);
        assert_eq!(
            (after.dev(), after.ino(), after.mtime(), after.mtime_nsec()),
            (
                before.dev(),
                before.ino(),
                before.mtime(),
                before.mtime_nsec()
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn exclude_concurrent_user_edit_is_preserved_without_adding_rule() {
        let project = tempdir();
        let exclude = project.join(".git/info/exclude");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(&exclude, b"original\n").unwrap();
        let result = mutate_before_exclude_write(
            || {
                std::fs::write(&exclude, b"user concurrent edit\n").unwrap();
            },
            &project,
        );
        assert!(result.is_ok(), "排除规则维护失败不应丢失附件回执");
        assert_eq!(
            std::fs::read(&exclude).unwrap(),
            b"user concurrent edit\n",
            "不得覆盖或追加到并发编辑"
        );
        assert!(
            pending_git_exclude(&project, GIT_EXCLUDE_LINE).is_some(),
            "必须明确显示排除规则未自动添加"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exclude_competing_creation_preserves_user_file() {
        let project = tempdir();
        let exclude = project.join(".git/info/exclude");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        let competing = exclude.clone();
        BEFORE_EXCLUDE_CREATE.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::write(competing, b"user created file\n").unwrap();
            }))
        });
        let result = write_attachment(&project, "session", "upload.txt", b"payload");
        let path = result.expect("创建竞争不得阻止附件上传");
        assert_eq!(std::fs::read(path).unwrap(), b"payload");
        assert_eq!(
            std::fs::read(&exclude).unwrap(),
            b"user created file\n",
            "竞争创建的用户文件不得覆盖或追加"
        );
        assert!(
            pending_git_exclude(&project, GIT_EXCLUDE_LINE).is_some(),
            "必须明确显示排除规则未自动添加"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exclude_missing_is_created_with_rule() {
        let project = tempdir();
        std::fs::create_dir_all(project.join(".git/info")).unwrap();
        write_attachment(&project, "session", "upload.txt", b"payload").unwrap();
        assert_eq!(
            std::fs::read(project.join(".git/info/exclude")).unwrap(),
            b".tuvis-attachments/\n"
        );
        assert!(pending_git_exclude(&project, GIT_EXCLUDE_LINE).is_none());
    }

    // ---- write_attachment ----

    #[test]
    fn write_roundtrip_preserves_original_file_name() {
        let root = tempdir();
        std::fs::create_dir_all(root.join(".git").join("info")).unwrap();
        let bytes = b"\x89PNG fake image bytes";
        let path = write_dsh_attachment(&root, "sess_abc", "截图.png", bytes, None, None).unwrap();
        let parent = path.parent().unwrap();
        assert_eq!(
            parent,
            root.join(".tuvis-attachments").join("sess_abc"),
            "落盘 = <cwd>/.tuvis-attachments/<session>/"
        );
        // 2026-09-20 用户反馈：文件名保留原名（不加哈希前缀——文件池按名搜索、
        // agent 识名都依赖原始名）
        let name = path.file_name().unwrap().to_string_lossy();
        assert_eq!(name, "截图.png");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // 首份写入即完成本地排除（同一刻）
        let content =
            std::fs::read_to_string(root.join(".git").join("info").join("exclude")).unwrap();
        assert!(content.contains(".tuvis-attachments/"));
    }

    /// R06（复审 P2）回归锁：会话子目录为**同 cwd 内**符号链接（指到
    /// other-session / .git）→ 拒绝且目标无新文件——落盘范围逐字等于约定的
    /// `<cwd>/.tuvis-attachments/<session>/`，不因未逃出项目根而放行。
    #[cfg(unix)]
    #[test]
    fn session_dir_symlink_within_project_is_refused() {
        use std::os::unix::fs::symlink;
        let root = tempdir();
        // 项目内的合法目录（未逃出 cwd——旧规则只查 contains(root) 会放行）
        std::fs::create_dir_all(root.join("other-session")).unwrap();
        std::fs::create_dir_all(root.join(".git").join("info")).unwrap();
        let att = root.join(".tuvis-attachments");
        std::fs::create_dir_all(&att).unwrap();
        // 会话目录 → 同 cwd 内 other-session 的链接
        symlink(root.join("other-session"), att.join("sess-link")).unwrap();
        let err =
            write_dsh_attachment(&root, "sess-link", "evil.txt", b"x", None, None).unwrap_err();
        assert_eq!(
            err.io_kind(),
            Some(std::io::ErrorKind::PermissionDenied),
            "{err}"
        );
        // 目标目录无新文件（拒绝发生在写入前）
        assert!(
            std::fs::read_dir(root.join("other-session"))
                .unwrap()
                .count()
                == 0,
            "拒绝后不得在目标目录留下文件"
        );
        // 同 cwd 内指向 .git 的第二形态
        symlink(root.join(".git"), att.join("sess-git")).unwrap();
        let err2 =
            write_dsh_attachment(&root, "sess-git", "evil.txt", b"x", None, None).unwrap_err();
        assert_eq!(err2.io_kind(), Some(std::io::ErrorKind::PermissionDenied));
        assert!(std::fs::read_dir(root.join(".git").join("info"))
            .unwrap()
            .all(|e| e.unwrap().file_name().to_string_lossy() == "exclude"));
        // 正常目录对照：非链接会话目录照常落盘
        let ok = write_dsh_attachment(&root, "sess-normal", "ok.txt", b"ok", None, None).unwrap();
        assert_eq!(std::fs::read(&ok).unwrap(), b"ok");
    }

    #[test]
    fn write_same_name_twice_no_overwrite() {
        let root = tempdir();
        let p1 = write_dsh_attachment(&root, "s", "a.txt", b"one", None, None).unwrap();
        let p2 = write_dsh_attachment(&root, "s", "a.txt", b"two", None, None).unwrap();
        assert_ne!(p1, p2, "同名二次落盘追加序号，不覆盖首份");
        // 微信语义：同名追加 (1) 尾缀，原名保留可读
        assert_eq!(
            p2.file_name().unwrap().to_string_lossy(),
            "a (1).txt",
            "同名第二次落盘 = a (1).txt"
        );
        assert_eq!(std::fs::read(&p1).unwrap(), b"one");
    }

    // ---- 索引（C5 数据管理数据源）----

    #[test]
    fn index_roundtrip_append_and_prune() {
        let home = tempdir();
        assert!(read_index(&home).is_empty(), "缺文件 → 空索引");
        let e1 = AttachmentIndexEntry {
            project: "E:/proj/a".into(),
            session: "sess_1".into(),
            tool: "claude".into(),
            name: "a-shot.png".into(),
            path: "E:/proj/a/.tuvis-attachments/sess_1/a-shot.png".into(),
            size: 9,
            ts: 1000,
        };
        append_index_entry(&home, &e1);
        append_index_entry(&home, &e1); // 重复追加（同条）也入索引——磁盘上确是两个文件
        assert_eq!(read_index(&home).len(), 2);
        prune_index_for_project(&home, "e:/proj/a"); // 大小写不敏感剔除
        assert!(read_index(&home).is_empty());
    }

    #[test]
    fn index_corrupt_file_falls_back_to_empty() {
        let home = tempdir();
        std::fs::create_dir_all(index_path(&home).parent().unwrap()).unwrap();
        std::fs::write(index_path(&home), "not-json{{").unwrap();
        assert!(read_index(&home).is_empty(), "损坏索引防御性降级为空");
    }

    #[test]
    fn project_stats_walks_dir_tree() {
        let root = tempdir();
        let att = root.join(".tuvis-attachments").join("sess_1");
        std::fs::create_dir_all(&att).unwrap();
        std::fs::write(att.join("a.png"), b"12345").unwrap();
        std::fs::create_dir_all(att.join("nested")).unwrap();
        std::fs::write(att.join("nested").join("b.txt"), b"123").unwrap();
        let (files, bytes) = project_attachment_stats(&root);
        assert_eq!((files, bytes), (2, 8));
        // 无附件目录 → (0, 0)
        let (f2, b2) = project_attachment_stats(&root.join("nope"));
        assert_eq!((f2, b2), (0, 0));
    }
}
