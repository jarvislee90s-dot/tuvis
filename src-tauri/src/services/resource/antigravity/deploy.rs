//! 受管整包部署、跨作用域迁移、撤销与断点恢复（R05/R07）。
//!
//! 所有破坏性动作前先持久化操作日志；日志保留旧/新作用域、目标、源/目标摘要、
//! 备份与阶段。提交（部署/分配/操作阶段）与撤销（删除部署/分配/操作阶段）都在
//! 同一 SQLite 事务中完成。恢复只对摘要已核实且归属明确的目录动手；任何读取失败、
//! 外部替换或摘要不符都保留现场与日志，允许后续重试。

use std::path::{Component, Path, PathBuf};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::ownership::{classify, Ownership};
use super::package;
use super::Scope;
use crate::database::dao::antigravity as dao;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RecoveryPlan {
    /// "deploy" 或 "migrate"；旧日志缺省视为 deploy。
    #[serde(default = "default_deploy_kind")]
    kind: String,
    extension_id: String,
    /// 新作用域（迁移后）。
    scope: String,
    /// 新目标。
    target: String,
    staging: String,
    backup: String,
    target_existed: bool,
    old_digest: Option<String>,
    new_digest: String,
    #[serde(default)]
    old_scope: Option<String>,
    #[serde(default)]
    old_target: Option<String>,
    #[serde(default)]
    old_source_digest: Option<String>,
    #[serde(default)]
    old_revision: Option<i64>,
    #[serde(default)]
    revision: i64,
    #[serde(default)]
    old_identity: Option<String>,
    #[serde(default)]
    new_identity: Option<String>,
}

fn default_deploy_kind() -> String {
    "deploy".to_string()
}

impl RecoveryPlan {
    fn is_migrate(&self) -> bool {
        self.kind == "migrate"
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UndeployPlan {
    extension_id: String,
    target: String,
    backup: String,
    expected_digest: String,
    #[serde(default)]
    deployment: Option<dao::DeploymentRecord>,
    #[serde(default)]
    target_identity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeployError {
    WriteDisabled,
    Conflict(String),
    Missing(String),
    Invalid(String),
    Stale(String),
}

impl std::fmt::Display for DeployError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WriteDisabled => {
                write!(f, "ANTIGRAVITY_SKILL_WRITE_DISABLED: skill write disabled")
            }
            Self::Conflict(m) => write!(f, "ANTIGRAVITY_DEPLOY_CONFLICT: conflict: {m}"),
            Self::Missing(m) => write!(f, "ANTIGRAVITY_DEPLOY_MISSING: missing: {m}"),
            Self::Invalid(m) => write!(f, "ANTIGRAVITY_DEPLOY_INVALID: invalid: {m}"),
            Self::Stale(m) => write!(f, "ANTIGRAVITY_REVISION_STALE: stale: {m}"),
        }
    }
}

/// 暂存/备份区位于同一卷且不进入扫描根（点目录）。
pub(crate) fn work_root(home: &Path) -> PathBuf {
    home.join(".gemini")
        .join("antigravity")
        .join(".tuvis-owned")
}

fn safe_component(name: &str) -> Result<(), DeployError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0'])
        || name.starts_with('.')
        || cfg!(windows) && name.contains(':')
    {
        return Err(DeployError::Invalid(format!(
            "invalid resource name: {name}"
        )));
    }
    let upper = name.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or("");
    if matches!(stem, "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
    {
        return Err(DeployError::Invalid(format!(
            "reserved device name: {name}"
        )));
    }
    Ok(())
}

fn target_for(home: &Path, scope: Scope, name: &str) -> Result<PathBuf, DeployError> {
    safe_component(name)?;
    Ok(scope.dir(home).join(name))
}

fn path_has_symlink_parent(home: &Path, target: &Path) -> bool {
    let mut cur = Some(target);
    while let Some(p) = cur {
        if p.is_symlink() {
            return true;
        }
        if p == home {
            break;
        }
        cur = p.parent();
    }
    false
}

fn path_is_clean_relative(base: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(base) else {
        return false;
    };
    !rel.as_os_str().is_empty()
        && rel
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

pub(crate) fn managed_work_path(home: &Path, path: &Path) -> bool {
    path_is_clean_relative(&work_root(home), path) && !path_has_symlink_parent(home, path)
}

fn target_is_in_home(home: &Path, target: &Path) -> bool {
    path_is_clean_relative(home, target) && !path_has_symlink_parent(home, target)
}

fn parent_chain_has_symlink(home: &Path, path: &Path) -> bool {
    let mut cur = path.parent();
    while let Some(p) = cur {
        if p.is_symlink() {
            return true;
        }
        if p == home {
            break;
        }
        cur = p.parent();
    }
    false
}

/// 仅校验目标路径自身词法范围与父链安全，不访问目标对象本身（外部占位可保持任意类型）。
fn target_lexically_in_home(home: &Path, target: &Path) -> bool {
    path_is_clean_relative(home, target) && !parent_chain_has_symlink(home, target)
}

fn path_present_strict(path: &Path) -> Result<bool, DeployError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(DeployError::Conflict(format!(
            "path metadata failed for {}: {e}; preserving",
            path.display()
        ))),
    }
}

fn fs_identity(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        let meta = std::fs::symlink_metadata(path).ok()?;
        use std::os::unix::fs::MetadataExt;
        return Some(format!("v2:unix:dev:{}:ino:{}", meta.dev(), meta.ino()));
    }
    #[cfg(windows)]
    {
        return windows_fs_identity(path);
    }
    #[cfg(not(any(unix, windows)))]
    {
        // 无可证明的稳定对象身份时保守返回 None，调用方拒绝依赖身份的破坏性操作。
        let _ = path;
        None
    }
}

/// Windows 稳定目录身份：卷序列号 + 句柄文件 ID（不依赖创建时间），带格式版本前缀。
#[cfg(windows)]
fn windows_fs_identity(path: &Path) -> Option<String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns a live handle; GetFileInformationByHandle only fills stack storage.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return None;
    }
    if info.dwVolumeSerialNumber == 0 || (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0) {
        return None;
    }
    let file_id = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    Some(format!(
        "v2:win:vol:{}:id:{file_id:016x}",
        info.dwVolumeSerialNumber
    ))
}

#[cfg(test)]
pub(crate) fn staging_identity_for_test(path: &Path) -> Option<String> {
    fs_identity(path)
}

pub(crate) fn target_fs_identity(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    fs_identity(path)
}

pub(crate) fn path_fs_identity(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || (!meta.is_dir() && !meta.is_file()) {
        return None;
    }
    fs_identity(path)
}

pub(crate) fn identity_format_valid(identity: &str) -> bool {
    identity.starts_with("v2:unix:") || identity.starts_with("v2:win:")
}

fn verify_valid_identity(
    path: &Path,
    expected: Option<&str>,
    ctx: &str,
) -> Result<String, DeployError> {
    let Some(exp) = expected.filter(|id| identity_format_valid(id)) else {
        return Err(DeployError::Conflict(format!(
            "{ctx}: persisted directory identity missing or unsupported; preserving"
        )));
    };
    if fs_identity(path).as_deref() != Some(exp) {
        return Err(DeployError::Conflict(format!(
            "{ctx}: directory identity mismatch or unreadable; preserving"
        )));
    }
    Ok(exp.to_string())
}

fn persisted_deployment_identity(
    conn: &Connection,
    extension_id: &str,
) -> Result<String, DeployError> {
    let identity = dao::get_deployment_identity_conn(conn, extension_id)
        .map_err(|e| DeployError::Invalid(format!("deployment identity read failed: {e}")))?;
    match identity {
        Some(v) if identity_format_valid(&v) => Ok(v),
        _ => Err(DeployError::Conflict(
            "persisted deployment identity missing or unsupported; destructive operation refused, content preserved"
                .into(),
        )),
    }
}

fn verify_persisted_target_identity(
    conn: &Connection,
    extension_id: &str,
    target: &Path,
) -> Result<String, DeployError> {
    let persisted = persisted_deployment_identity(conn, extension_id)?;
    if fs_identity(target).as_deref() != Some(persisted.as_str()) {
        return Err(DeployError::Conflict(
            "target identity does not match persisted deployment identity; external content preserved"
                .into(),
        ));
    }
    Ok(persisted)
}

fn verify_staging_identity_before_place(
    conn: &Connection,
    extension_id: &str,
    staging: &Path,
    plan: &RecoveryPlan,
) -> Result<String, DeployError> {
    let plan_id = plan
        .new_identity
        .as_deref()
        .filter(|id| identity_format_valid(id))
        .ok_or_else(|| {
            DeployError::Conflict(
                "staging plan identity missing or unsupported before placement; preserving".into(),
            )
        })?;
    let recorded = dao::get_operation_identity_conn(conn, extension_id)
        .map_err(|e| DeployError::Invalid(format!("operation identity read failed: {e}")))?;
    if recorded.as_deref() != Some(plan_id) {
        return Err(DeployError::Conflict(
            "operation identity differs from plan staging identity; preserving".into(),
        ));
    }
    let actual = fs_identity(staging).filter(|id| identity_format_valid(id));
    if actual.as_deref() != Some(plan_id) {
        return Err(DeployError::Conflict(
            "staging directory identity mismatch or unreadable before placement; preserving".into(),
        ));
    }
    Ok(plan_id.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CleanupWarning {
    pub extension_id: String,
    pub operation: String,
    pub residue_path: String,
    pub reason: String,
    pub business_committed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployOutcome {
    pub digest: String,
    pub cleanup_warning: Option<String>,
    pub cleanup_warning_detail: Option<CleanupWarning>,
}

fn format_cleanup_warning_with_path(
    extension_id: &str,
    operation: &str,
    residue_path: &Path,
    reason: &str,
) -> String {
    format!(
        "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {extension_id} 操作已生效，清理未完成（{operation}，残余位置：{}）: {reason}",
        residue_path.display()
    )
}

fn build_cleanup_warning(
    extension_id: &str,
    operation: &str,
    residue_path: &Path,
    reason: &str,
    business_committed: bool,
) -> (String, CleanupWarning) {
    let text = format_cleanup_warning_with_path(extension_id, operation, residue_path, reason);
    let detail = CleanupWarning {
        extension_id: extension_id.to_string(),
        operation: operation.to_string(),
        residue_path: residue_path.to_string_lossy().to_string(),
        reason: reason.to_string(),
        business_committed,
    };
    (text, detail)
}

pub(crate) fn cleanup_warning_from_legacy_text(
    extension_id: &str,
    operation: &str,
    residue_path: &Path,
    msg: &str,
    business_committed: bool,
) -> CleanupWarning {
    CleanupWarning {
        extension_id: extension_id.to_string(),
        operation: operation.to_string(),
        residue_path: residue_path.to_string_lossy().to_string(),
        reason: msg.to_string(),
        business_committed,
    }
}

fn verify_target_identity(
    conn: &Connection,
    extension_id: &str,
    target: &Path,
    expected_plan_id: Option<&str>,
) -> Result<(), DeployError> {
    let plan_id = expected_plan_id
        .filter(|id| identity_format_valid(id))
        .ok_or_else(|| {
            DeployError::Conflict(
                "target placement plan identity missing or unsupported; external content preserved"
                    .into(),
            )
        })?;
    let recorded = dao::get_operation_identity_conn(conn, extension_id)
        .map_err(|e| DeployError::Invalid(format!("identity read failed: {e}")))?;
    let actual = fs_identity(target);
    if recorded.as_deref() != Some(plan_id) || actual.as_deref() != Some(plan_id) {
        return Err(DeployError::Conflict(
            "target identity does not match plan or operation staging identity; external content preserved"
                .into(),
        ));
    }
    Ok(())
}

/// Windows 兼容的唯一目录片段（前缀仅 ASCII 字母数字/下划线/连字符）。
fn op_id_for(extension_id: &str, revision: i64) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    super::fs_token(
        "agop",
        &format!(
            "{extension_id}:{revision}:{seq}:{nanos}:{}",
            std::process::id()
        ),
    )
}

fn undeploy_op_id(extension_id: &str, revision: i64) -> String {
    super::fs_token("agund", &format!("{extension_id}:{revision}"))
}

/// 普通目录摘要；不存在返回 Ok(None)；链接/非目录/读取失败一律 Err，调用方不得删除。
fn read_plain_digest(path: &Path) -> Result<Option<String>, DeployError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(DeployError::Conflict(
            "target stat failed; preserving state".into(),
        )),
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(DeployError::Invalid(
                    "target is link or non-directory; preserving state".into(),
                ));
            }
            package::digest_package(path).map(Some).map_err(|_| {
                DeployError::Conflict("target digest unreadable; preserving state".into())
            })
        }
    }
}

fn read_target_status(path: &Path) -> Result<Option<String>, DeployError> {
    if path_has_symlink_parent(path.parent().unwrap_or_else(|| Path::new("/")), path) {
        return Err(DeployError::Conflict(
            "target path contains link; preserving state".into(),
        ));
    }
    read_plain_digest(path)
}

fn verify_and_remove_quarantine(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    source_key: &str,
    trash: &Path,
    expected_digest: &str,
    expected_identity: &str,
) -> Result<(), DeployError> {
    if !managed_work_path(home, trash) {
        return Err(DeployError::Conflict(format!(
            "quarantined residue path outside managed work root at {}; preserving",
            trash.display()
        )));
    }
    if !path_present_strict(trash)? {
        dao::delete_residue_quarantine_conn(conn, extension_id, source_key)
            .map_err(|e| DeployError::Invalid(format!("quarantine log delete failed: {e}")))?;
        return Ok(());
    }
    verify_valid_identity(
        trash,
        Some(expected_identity),
        "residue quarantine post-move",
    )?;
    match read_plain_digest(trash)? {
        Some(actual) if actual == expected_digest => {}
        Some(_) => {
            return Err(DeployError::Conflict(format!(
                "residue digest changed after quarantine at {}; preserving",
                trash.display()
            )));
        }
        None => {
            return Err(DeployError::Conflict(format!(
                "quarantined residue missing unexpectedly at {}; preserving",
                trash.display()
            )));
        }
    }
    std::fs::remove_dir_all(trash).map_err(|e| {
        DeployError::Conflict(format!(
            "quarantined residue removal failed at {}; preserving for retry: {e}",
            trash.display()
        ))
    })?;
    dao::delete_residue_quarantine_conn(conn, extension_id, source_key)
        .map_err(|e| DeployError::Invalid(format!("quarantine log delete failed: {e}")))?;
    Ok(())
}

/// 仅在日志路径位于受管 work_root 且目录身份与摘要同时精确匹配时清理；任何异常保留现场与隔离依据。
fn cleanup_verified_residue(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    path: &Path,
    expected_digest: Option<&str>,
    expected_identity: Option<&str>,
) -> Result<(), DeployError> {
    let source_key = path.to_string_lossy().to_string();
    if let Some(q) = dao::get_residue_quarantine_conn(conn, extension_id, &source_key)
        .map_err(|e| DeployError::Invalid(format!("quarantine log read failed: {e}")))?
    {
        let q_path = PathBuf::from(&q.quarantine_path);
        if !path_present_strict(&q_path)? && path_present_strict(path)? {
            dao::delete_residue_quarantine_conn(conn, extension_id, &source_key)
                .map_err(|e| DeployError::Invalid(format!("quarantine log clear failed: {e}")))?;
        } else {
            return verify_and_remove_quarantine(
                home,
                conn,
                extension_id,
                &source_key,
                &q_path,
                &q.expected_digest,
                &q.expected_identity,
            );
        }
    }
    if !path_present_strict(path)? {
        return Ok(());
    }
    let Some(expected) = expected_digest else {
        return Err(DeployError::Conflict(
            "residue has no expected digest; preserving".into(),
        ));
    };
    let expected_id = verify_valid_identity(path, expected_identity, "residue cleanup")?;
    if !managed_work_path(home, path) {
        return Err(DeployError::Conflict(
            "residue path outside managed work root; preserving".into(),
        ));
    }
    match read_plain_digest(path) {
        Ok(None) => Ok(()),
        Ok(Some(actual)) if actual == expected => {
            verify_valid_identity(path, Some(expected_id.as_str()), "residue cleanup pre-move")?;
            // 先原子隔离再二次核验并递归删除：隔离路径持久化到 DB，避免重入因原槽位为空误判清理成功。
            let Some(parent) = path.parent() else {
                return Err(DeployError::Conflict(
                    "residue cleanup parent missing; preserving".into(),
                ));
            };
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let token = super::fs_token(
                "clean",
                &format!("{}:{}:{}", path.display(), std::process::id(), nanos),
            );
            let trash = parent.join(format!(".{token}"));
            if std::fs::symlink_metadata(&trash).is_ok() {
                return Err(DeployError::Conflict(
                    "residue cleanup slot occupied; preserving".into(),
                ));
            }
            let q_rec = dao::ResidueQuarantineRecord {
                extension_id: extension_id.to_string(),
                source_path: source_key.clone(),
                quarantine_path: trash.to_string_lossy().to_string(),
                expected_digest: expected.to_string(),
                expected_identity: expected_id.clone(),
            };
            dao::upsert_residue_quarantine_conn(conn, &q_rec)
                .map_err(|e| DeployError::Invalid(format!("quarantine log write failed: {e}")))?;
            if let Err(e) = std::fs::rename(path, &trash) {
                let _ = dao::delete_residue_quarantine_conn(conn, extension_id, &source_key);
                return Err(DeployError::Conflict(format!(
                    "residue quarantine failed; preserving: {e}"
                )));
            }
            #[cfg(test)]
            run_after_quarantine_move_hook(path, &trash);
            verify_and_remove_quarantine(
                home,
                conn,
                extension_id,
                &source_key,
                &trash,
                expected,
                &expected_id,
            )
        }
        Ok(Some(_)) => Err(DeployError::Conflict(
            "residue digest mismatch; preserving".into(),
        )),
        Err(e) => Err(e),
    }
}

fn cleanup_empty_managed_parents(home: &Path) {
    let root = work_root(home);
    for rel in ["staging", "backup"] {
        let _ = std::fs::remove_dir(root.join(rel));
    }
    let _ = std::fs::remove_dir(&root);
}

fn save_operation(
    conn: &Connection,
    op_id: &str,
    extension_id: &str,
    phase: &str,
    recovery_json: &str,
) -> Result<(), DeployError> {
    dao::upsert_operation_tx(
        conn,
        &dao::OperationRecord {
            op_id: op_id.to_string(),
            extension_id: extension_id.to_string(),
            phase: phase.to_string(),
            recovery_json: recovery_json.to_string(),
        },
    )
    .map_err(|e| DeployError::Invalid(format!("save operation log failed: {e}")))
}

fn set_phase_conn(conn: &Connection, extension_id: &str, phase: &str) -> Result<(), DeployError> {
    let Some(mut op) = dao::get_operation_conn(conn, extension_id)
        .map_err(|e| DeployError::Invalid(format!("read operation log failed: {e}")))?
    else {
        return Err(DeployError::Conflict(
            "operation log missing; refusing proceed".into(),
        ));
    };
    op.phase = phase.to_string();
    dao::upsert_operation_tx(conn, &op)
        .map_err(|e| DeployError::Invalid(format!("update operation phase failed: {e}")))
}

fn commit_deployment_tx(
    conn: &Connection,
    rec: &dao::DeploymentRecord,
    phase: &str,
    expected_plan_id: Option<&str>,
) -> Result<(), DeployError> {
    let plan_id = expected_plan_id
        .filter(|id| identity_format_valid(id))
        .ok_or_else(|| {
            DeployError::Conflict(
                "deployment plan identity missing or unsupported before commit; preserving".into(),
            )
        })?;
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| DeployError::Invalid(format!("deployment tx begin failed: {e}")))?;
    dao::upsert_deployment_tx(&tx, rec)
        .map_err(|e| DeployError::Invalid(format!("deployment record failed: {e}")))?;
    // 底层放置时已核实的 staging/目标身份与部署账本同一事务持久化，
    // 供上层启用批次回滚长期证明归属，避免事后从磁盘重新采集身份。
    let placed_identity = dao::get_operation_identity_conn(&tx, &rec.extension_id)
        .map_err(|e| DeployError::Invalid(format!("deployment identity read failed: {e}")))?
        .ok_or_else(|| {
            DeployError::Invalid("deployment identity missing before commit; preserving".into())
        })?;
    if placed_identity != plan_id {
        return Err(DeployError::Conflict(
            "operation identity differs from plan identity before commit; preserving".into(),
        ));
    }
    dao::set_deployment_identity_tx(&tx, &rec.extension_id, &placed_identity)
        .map_err(|e| DeployError::Invalid(format!("deployment identity persist failed: {e}")))?;
    let now = chrono::Utc::now().to_rfc3339();
    let asg_id = format!("{}-antigravity", rec.extension_id);
    tx.execute(
        "INSERT OR REPLACE INTO extension_assignments
         (id, extension_id, agent_tool_id, sub_agent_id, enabled, link_status, assigned_at)
         VALUES (?1, ?2, 'antigravity', NULL, 1, 'managed', ?3)",
        rusqlite::params![asg_id, rec.extension_id, now],
    )
    .map_err(|e| DeployError::Invalid(format!("assignment update failed: {e}")))?;
    if let Some(mut op) = dao::get_operation_conn(&tx, &rec.extension_id)
        .map_err(|e| DeployError::Invalid(format!("operation read failed: {e}")))?
    {
        op.phase = phase.to_string();
        dao::upsert_operation_tx(&tx, &op)
            .map_err(|e| DeployError::Invalid(format!("operation commit failed: {e}")))?;
    } else {
        return Err(DeployError::Conflict(
            "operation log disappeared before commit".into(),
        ));
    }
    tx.commit()
        .map_err(|e| DeployError::Invalid(format!("deployment tx commit failed: {e}")))
}

fn commit_undeploy_tx(
    conn: &Connection,
    extension_id: &str,
    phase: &str,
) -> Result<(), DeployError> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| DeployError::Invalid(format!("undeploy tx begin failed: {e}")))?;
    dao::delete_deployment_tx(&tx, extension_id)
        .map_err(|e| DeployError::Invalid(format!("deployment delete failed: {e}")))?;
    tx.execute(
        "UPDATE extension_assignments SET enabled = 0, link_status = 'missing'
         WHERE extension_id = ?1 AND agent_tool_id = 'antigravity'",
        [extension_id],
    )
    .map_err(|e| DeployError::Invalid(format!("assignment disable failed: {e}")))?;
    let Some(mut op) = dao::get_operation_conn(&tx, extension_id)
        .map_err(|e| DeployError::Invalid(format!("operation read failed: {e}")))?
    else {
        return Err(DeployError::Conflict(
            "undeploy operation log missing; refusing commit".into(),
        ));
    };
    if op.phase != "undeploy_moved" {
        return Err(DeployError::Conflict(
            "undeploy operation phase mismatch; refusing commit".into(),
        ));
    }
    op.phase = phase.to_string();
    dao::upsert_operation_tx(&tx, &op)
        .map_err(|e| DeployError::Invalid(format!("operation commit failed: {e}")))?;
    tx.commit()
        .map_err(|e| DeployError::Invalid(format!("undeploy tx commit failed: {e}")))
}

/// 部署/更新一个受管技能包。
pub fn deploy_skill(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
    source: &Path,
) -> Result<String, DeployError> {
    if !super::skill_write_enabled() {
        return Err(DeployError::WriteDisabled);
    }
    deploy_skill_engine(home, conn, extension_id, name, scope, source)
}

fn quarantine_partial_staging(home: &Path, op_id: &str, staging: &Path) -> bool {
    if !managed_work_path(home, staging) {
        return std::fs::symlink_metadata(staging).is_err();
    }
    if std::fs::symlink_metadata(staging).is_err() {
        return true;
    }
    let qdir = work_root(home).join("quarantine");
    if std::fs::create_dir_all(&qdir).is_err() {
        return false;
    }
    std::fs::rename(staging, qdir.join(op_id)).is_ok()
}

/// 底层受管复制引擎（仅在隔离测试根/Windows 正式路径调用，不接收前端任意路径）。
pub fn deploy_skill_engine(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
    source: &Path,
) -> Result<String, DeployError> {
    deploy_skill_engine_inner(home, conn, extension_id, name, scope, source, false, None)
        .map(|o| o.digest)
}

pub fn deploy_skill_engine_expected(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
    source: &Path,
    expected_digest: &str,
) -> Result<String, DeployError> {
    deploy_skill_engine_inner(
        home,
        conn,
        extension_id,
        name,
        scope,
        source,
        false,
        Some(expected_digest),
    )
    .map(|o| o.digest)
}

pub fn deploy_skill_engine_expected_with_warning(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
    source: &Path,
    expected_digest: &str,
) -> Result<DeployOutcome, DeployError> {
    deploy_skill_engine_inner(
        home,
        conn,
        extension_id,
        name,
        scope,
        source,
        false,
        Some(expected_digest),
    )
}

/// 显式重建缺失目标：保留原部署作用域/revision，以同一受管日志事务提交新目标；
/// 失败时旧账本仍保留（显示部署缺失），不清除原作用域记录。
pub fn redeploy_missing_engine(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
    source: &Path,
) -> Result<String, DeployError> {
    deploy_skill_engine_inner(home, conn, extension_id, name, scope, source, true, None)
        .map(|o| o.digest)
}

pub fn redeploy_missing_engine_expected(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
    source: &Path,
    expected_digest: &str,
) -> Result<String, DeployError> {
    redeploy_missing_engine_expected_with_warning(
        home,
        conn,
        extension_id,
        name,
        scope,
        source,
        expected_digest,
    )
    .map(|o| o.digest)
}

pub fn redeploy_missing_engine_expected_with_warning(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
    source: &Path,
    expected_digest: &str,
) -> Result<DeployOutcome, DeployError> {
    deploy_skill_engine_inner(
        home,
        conn,
        extension_id,
        name,
        scope,
        source,
        true,
        Some(expected_digest),
    )
}

fn deploy_skill_engine_inner(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
    source: &Path,
    allow_missing: bool,
    expected_digest: Option<&str>,
) -> Result<DeployOutcome, DeployError> {
    let target = target_for(home, scope, name)?;
    if path_has_symlink_parent(home, &target) {
        return Err(DeployError::Conflict("target path contains link".into()));
    }
    let source_digest = package::validate_source(source).map_err(DeployError::Invalid)?;
    if let Some(expected) = expected_digest {
        if source_digest != expected {
            return Err(DeployError::Stale(
                "source digest no longer matches confirmed revision".into(),
            ));
        }
    }
    // 先处理未完成操作，避免覆盖断点现场；无法恢复则拒绝继续。
    recover_ops(home, conn)?;

    let existing = dao::get_deployment_conn(conn, extension_id)
        .map_err(|e| DeployError::Invalid(e.to_string()))?;
    if let Some(rec) = &existing {
        if rec.scope != scope.as_str() || rec.target_key != target.to_string_lossy() {
            return Err(DeployError::Conflict(
                "resource registered at another scope; scope switch requires migration".into(),
            ));
        }
    }
    let actual = read_target_status(&target)?;
    let existing_identity = if existing.is_some() && actual.is_some() {
        Some(verify_persisted_target_identity(
            conn,
            extension_id,
            &target,
        )?)
    } else {
        None
    };
    let ownership = classify(
        existing.as_ref().map(|d| d.deployed_digest.as_str()),
        actual.as_deref(),
    );
    match ownership {
        Ownership::Conflict => {
            return Err(DeployError::Conflict(
                "target occupied or externally modified; preserving state".into(),
            ))
        }
        Ownership::Missing if !allow_missing => {
            return Err(DeployError::Conflict(
                "recorded target missing; report drift only, no auto rebuild".into(),
            ))
        }
        Ownership::Missing => {}
        Ownership::Owned
            if existing
                .as_ref()
                .is_some_and(|d| d.source_digest == source_digest) =>
        {
            return Ok(DeployOutcome {
                digest: source_digest,
                cleanup_warning: None,
                cleanup_warning_detail: None,
            });
        }
        Ownership::Owned | Ownership::Vacant => {}
    }

    let revision = existing.as_ref().map(|d| d.revision + 1).unwrap_or(1);
    let op_id = op_id_for(extension_id, revision);
    let root = work_root(home);
    let staging = root.join("staging").join(&op_id);
    let backup = root.join("backup").join(&op_id);
    if !managed_work_path(home, &staging) || !managed_work_path(home, &backup) {
        return Err(DeployError::Conflict(
            "managed work paths unsafe; preserving".into(),
        ));
    }
    if let Some(p) = staging.parent() {
        std::fs::create_dir_all(p)
            .map_err(|e| DeployError::Invalid(format!("staging mkdir failed: {e}")))?;
    }
    if let Some(p) = backup.parent() {
        std::fs::create_dir_all(p)
            .map_err(|e| DeployError::Invalid(format!("backup mkdir failed: {e}")))?;
    }
    if !managed_work_path(home, &staging) || !managed_work_path(home, &backup) {
        return Err(DeployError::Conflict(
            "managed work paths unsafe after mkdir; preserving".into(),
        ));
    }
    if std::fs::symlink_metadata(&staging).is_ok() || std::fs::symlink_metadata(&backup).is_ok() {
        return Err(DeployError::Conflict(
            "operation slots already occupied; preserving".into(),
        ));
    }

    let mut plan = RecoveryPlan {
        kind: "deploy".into(),
        extension_id: extension_id.to_string(),
        scope: scope.as_str().to_string(),
        target: target.to_string_lossy().to_string(),
        staging: staging.to_string_lossy().to_string(),
        backup: backup.to_string_lossy().to_string(),
        target_existed: actual.is_some(),
        old_digest: actual.clone(),
        new_digest: source_digest.clone(),
        old_scope: existing.as_ref().map(|d| d.scope.clone()),
        old_target: existing.as_ref().map(|d| d.target_key.clone()),
        old_source_digest: existing.as_ref().map(|d| d.source_digest.clone()),
        old_revision: existing.as_ref().map(|d| d.revision),
        revision,
        old_identity: existing_identity.clone(),
        new_identity: None,
    };
    let plan_json =
        serde_json::to_string(&plan).map_err(|e| DeployError::Invalid(e.to_string()))?;
    save_operation(conn, &op_id, extension_id, "preparing_stage", &plan_json)?;
    #[cfg(test)]
    run_before_stage_copy_hook();
    if let Err(e) = package::copy_package(source, &staging) {
        if quarantine_partial_staging(home, &op_id, &staging) {
            let _ = dao::delete_operation_tx(conn, extension_id);
        }
        return Err(DeployError::Invalid(e));
    }
    let staged_digest = match package::digest_package(&staging) {
        Ok(d) => d,
        Err(e) => {
            if quarantine_partial_staging(home, &op_id, &staging) {
                let _ = dao::delete_operation_tx(conn, extension_id);
            }
            return Err(DeployError::Invalid(e));
        }
    };
    if staged_digest != source_digest {
        if quarantine_partial_staging(home, &op_id, &staging) {
            let _ = dao::delete_operation_tx(conn, extension_id);
        }
        return Err(DeployError::Conflict(
            "source changed after digest precheck; staging quarantined and original preserved"
                .into(),
        ));
    }
    let staging_identity = fs_identity(&staging)
        .filter(|id| identity_format_valid(id))
        .ok_or_else(|| {
            DeployError::Conflict("staging identity unavailable; preserving log".into())
        })?;
    plan.new_identity = Some(staging_identity.clone());
    let prepared_plan_json =
        serde_json::to_string(&plan).map_err(|e| DeployError::Invalid(e.to_string()))?;
    dao::set_operation_identity_conn(conn, extension_id, &staging_identity)
        .map_err(|e| DeployError::Invalid(format!("staging identity persist failed: {e}")))?;
    save_operation(conn, &op_id, extension_id, "prepared", &prepared_plan_json)?;

    if actual.is_some() {
        if target.exists() {
            if std::fs::symlink_metadata(&backup).is_ok() {
                return Err(DeployError::Conflict("backup slot occupied".into()));
            }
            if let Some(expected) = &existing_identity {
                if fs_identity(&target).as_deref() != Some(expected.as_str()) {
                    return Err(DeployError::Conflict(
                        "target identity changed before swap; external content preserved".into(),
                    ));
                }
            }
            std::fs::rename(&target, &backup)
                .map_err(|e| DeployError::Conflict(format!("backup move failed: {e}")))?;
            if let Some(expected) = &existing_identity {
                if fs_identity(&backup).as_deref() != Some(expected.as_str()) {
                    let _ = std::fs::rename(&backup, &target);
                    return Err(DeployError::Conflict(
                        "backup identity mismatch; original restored".into(),
                    ));
                }
            }
            let bd = read_plain_digest(&backup)?;
            if bd.as_deref() != actual.as_deref() {
                // 尝试还原；还原失败保留日志与备份供恢复。
                let _ = std::fs::rename(&backup, &target);
                return Err(DeployError::Conflict("backup digest mismatch".into()));
            }
            set_phase_conn(conn, extension_id, "old_moved")?;
        } else {
            return Err(DeployError::Conflict(
                "recorded target vanished before swap; preserving log".into(),
            ));
        }
    }
    if std::fs::symlink_metadata(&target).is_ok() {
        let _ = recover_ops(home, conn);
        return Err(DeployError::Conflict(
            "target path re-occupied; preserving log".into(),
        ));
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| DeployError::Invalid(format!("target mkdir failed: {e}")))?;
    }
    #[cfg(test)]
    run_before_place_hook(&staging);
    if let Err(e) = verify_staging_identity_before_place(conn, extension_id, &staging, &plan) {
        let rec_res = recover_ops(home, conn);
        return Err(match rec_res {
            Ok(_) => DeployError::Conflict(format!("{e}; uncommitted state recovered")),
            Err(rec_err) => {
                DeployError::Conflict(format!("{e}; scene & backup preserved ({rec_err})"))
            }
        });
    }
    std::fs::rename(&staging, &target)
        .map_err(|e| DeployError::Conflict(format!("place new package failed: {e}")))?;
    if let Err(e) =
        verify_target_identity(conn, extension_id, &target, plan.new_identity.as_deref())
    {
        let _ = recover_ops(home, conn);
        return Err(e);
    }
    let nd = match read_plain_digest(&target)? {
        Some(d) if d == source_digest => d,
        _ => {
            let _ = recover_ops(home, conn);
            return Err(DeployError::Invalid(
                "new package digest mismatch, rolled back".into(),
            ));
        }
    };
    if let Err(e) = set_phase_conn(conn, extension_id, "new_placed") {
        let _ = recover_ops(home, conn);
        return Err(e);
    }
    let rec = dao::DeploymentRecord {
        extension_id: extension_id.to_string(),
        scope: scope.as_str().to_string(),
        target_key: target.to_string_lossy().to_string(),
        source_digest: source_digest.clone(),
        deployed_digest: nd.clone(),
        revision,
    };
    if let Err(e) = commit_deployment_tx(conn, &rec, "committed", plan.new_identity.as_deref()) {
        let _ = recover_ops(home, conn);
        return Err(e);
    }
    // 已提交：清理前再次核实归属与摘要；清理失败保留 committed 日志供下次恢复并向上传递告警。
    let (cleanup_warning, cleanup_warning_detail) =
        match cleanup_committed_plan_detailed(home, conn, &plan) {
            Ok(()) => (None, None),
            Err((residue_path, e)) => {
                let (msg, detail) = build_cleanup_warning(
                    extension_id,
                    "deploy",
                    &residue_path,
                    &e.to_string(),
                    true,
                );
                (Some(msg), Some(detail))
            }
        };
    cleanup_empty_managed_parents(home);
    Ok(DeployOutcome {
        digest: nd,
        cleanup_warning,
        cleanup_warning_detail,
    })
}

/// 跨作用域迁移：在移动旧目录前记录完整日志，新目标提交同一事务更新部署记录。
pub fn migrate_skill_engine(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    new_scope: Scope,
    source: &Path,
) -> Result<String, DeployError> {
    migrate_skill_engine_inner(home, conn, extension_id, name, new_scope, source, None)
        .map(|o| o.digest)
}

pub fn migrate_skill_engine_expected(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    new_scope: Scope,
    source: &Path,
    expected_digest: &str,
) -> Result<String, DeployError> {
    migrate_skill_engine_inner(
        home,
        conn,
        extension_id,
        name,
        new_scope,
        source,
        Some(expected_digest),
    )
    .map(|o| o.digest)
}

pub fn migrate_skill_engine_expected_with_warning(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    new_scope: Scope,
    source: &Path,
    expected_digest: &str,
) -> Result<DeployOutcome, DeployError> {
    migrate_skill_engine_inner(
        home,
        conn,
        extension_id,
        name,
        new_scope,
        source,
        Some(expected_digest),
    )
}

fn migrate_skill_engine_inner(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    new_scope: Scope,
    source: &Path,
    expected_digest: Option<&str>,
) -> Result<DeployOutcome, DeployError> {
    // 平台正式写入门由上层 execute_action / 预设入口校验；本引擎供隔离验证。
    let new_target = target_for(home, new_scope, name)?;
    if path_has_symlink_parent(home, &new_target) {
        return Err(DeployError::Conflict(
            "new target path contains link".into(),
        ));
    }
    let source_digest = package::validate_source(source).map_err(DeployError::Invalid)?;
    if let Some(expected) = expected_digest {
        if source_digest != expected {
            return Err(DeployError::Stale(
                "source digest no longer matches confirmed revision".into(),
            ));
        }
    }
    recover_ops(home, conn)?;

    let Some(rec) = dao::get_deployment_conn(conn, extension_id)
        .map_err(|e| DeployError::Invalid(e.to_string()))?
    else {
        return deploy_skill_engine_inner(
            home,
            conn,
            extension_id,
            name,
            new_scope,
            source,
            false,
            None,
        );
    };
    if rec.scope == new_scope.as_str() {
        let current_target = PathBuf::from(&rec.target_key);
        if current_target != new_target {
            return Err(DeployError::Conflict(
                "deployment target mismatch; preserving state".into(),
            ));
        }
        return deploy_skill_engine_inner(
            home,
            conn,
            extension_id,
            name,
            new_scope,
            source,
            false,
            None,
        );
    }
    let old_scope = match rec.scope.as_str() {
        "shared" => Scope::Shared,
        "cliOnly" => Scope::CliOnly,
        other => return Err(DeployError::Invalid(format!("bad deploy scope: {other}"))),
    };
    if old_scope == new_scope {
        return Err(DeployError::Conflict("scope unchanged".into()));
    }
    let old_target = PathBuf::from(&rec.target_key);
    if !target_is_in_home(home, &old_target) || !target_is_in_home(home, &new_target) {
        return Err(DeployError::Conflict(
            "targets outside home or containing link; preserving".into(),
        ));
    }
    if matches!(
        std::fs::symlink_metadata(&old_target),
        Err(ref e) if e.kind() == std::io::ErrorKind::NotFound
    ) {
        return Err(DeployError::Conflict(
            "old scope target missing or externally modified; preserving".into(),
        ));
    }
    let old_identity = verify_persisted_target_identity(conn, extension_id, &old_target)?;
    let old_actual = read_plain_digest(&old_target)?;
    if old_actual.as_deref() != Some(rec.deployed_digest.as_str()) {
        return Err(DeployError::Conflict(
            "old scope target missing or externally modified; preserving".into(),
        ));
    }
    match read_plain_digest(&new_target) {
        Ok(None) => {}
        Ok(Some(_)) => {
            return Err(DeployError::Conflict(
                "new scope target already occupied; preserving".into(),
            ))
        }
        Err(e) => return Err(e),
    }

    let revision = rec.revision + 1;
    let op_id = op_id_for(extension_id, revision);
    let root = work_root(home);
    let staging = root.join("staging").join(&op_id);
    let backup = root.join("backup").join(&op_id);
    if !managed_work_path(home, &staging) || !managed_work_path(home, &backup) {
        return Err(DeployError::Conflict(
            "managed work paths unsafe; preserving".into(),
        ));
    }
    if let Some(p) = staging.parent() {
        std::fs::create_dir_all(p)
            .map_err(|e| DeployError::Invalid(format!("staging mkdir failed: {e}")))?;
    }
    if let Some(p) = backup.parent() {
        std::fs::create_dir_all(p)
            .map_err(|e| DeployError::Invalid(format!("backup mkdir failed: {e}")))?;
    }
    if !managed_work_path(home, &staging) || !managed_work_path(home, &backup) {
        return Err(DeployError::Conflict(
            "managed work paths unsafe after mkdir; preserving".into(),
        ));
    }
    if std::fs::symlink_metadata(&staging).is_ok() || std::fs::symlink_metadata(&backup).is_ok() {
        return Err(DeployError::Conflict(
            "operation slots already occupied; preserving".into(),
        ));
    }

    let mut plan = RecoveryPlan {
        kind: "migrate".into(),
        extension_id: extension_id.to_string(),
        scope: new_scope.as_str().to_string(),
        target: new_target.to_string_lossy().to_string(),
        staging: staging.to_string_lossy().to_string(),
        backup: backup.to_string_lossy().to_string(),
        target_existed: false,
        old_digest: Some(rec.deployed_digest.clone()),
        new_digest: source_digest.clone(),
        old_scope: Some(rec.scope.clone()),
        old_target: Some(rec.target_key.clone()),
        old_source_digest: Some(rec.source_digest.clone()),
        old_revision: Some(rec.revision),
        revision,
        old_identity: Some(old_identity.clone()),
        new_identity: None,
    };
    let plan_json =
        serde_json::to_string(&plan).map_err(|e| DeployError::Invalid(e.to_string()))?;
    save_operation(conn, &op_id, extension_id, "preparing_stage", &plan_json)?;
    #[cfg(test)]
    run_before_stage_copy_hook();
    if let Err(e) = package::copy_package(source, &staging) {
        if quarantine_partial_staging(home, &op_id, &staging) {
            let _ = dao::delete_operation_tx(conn, extension_id);
        }
        return Err(DeployError::Invalid(e));
    }
    let staged_digest = match package::digest_package(&staging) {
        Ok(d) => d,
        Err(e) => {
            if quarantine_partial_staging(home, &op_id, &staging) {
                let _ = dao::delete_operation_tx(conn, extension_id);
            }
            return Err(DeployError::Invalid(e));
        }
    };
    if staged_digest != source_digest {
        if quarantine_partial_staging(home, &op_id, &staging) {
            let _ = dao::delete_operation_tx(conn, extension_id);
        }
        return Err(DeployError::Conflict(
            "source changed after digest precheck; staging quarantined and original preserved"
                .into(),
        ));
    }
    let staging_identity = fs_identity(&staging)
        .filter(|id| identity_format_valid(id))
        .ok_or_else(|| {
            DeployError::Conflict("staging identity unavailable; preserving log".into())
        })?;
    plan.new_identity = Some(staging_identity.clone());
    let prepared_plan_json =
        serde_json::to_string(&plan).map_err(|e| DeployError::Invalid(e.to_string()))?;
    dao::set_operation_identity_conn(conn, extension_id, &staging_identity)
        .map_err(|e| DeployError::Invalid(format!("staging identity persist failed: {e}")))?;
    save_operation(
        conn,
        &op_id,
        extension_id,
        "migrate_prepared",
        &prepared_plan_json,
    )?;

    if fs_identity(&old_target).as_deref() != Some(old_identity.as_str()) {
        return Err(DeployError::Conflict(
            "migration old target identity changed before move; preserving".into(),
        ));
    }
    if let Err(e) = std::fs::rename(&old_target, &backup) {
        // 旧目标仍在原位；先持久化收尾阶段再清理 staging，避免中断后误认外部新目标。
        set_phase_conn(conn, extension_id, "rollback_closing")?;
        let _ = recover_migration_closing(home, conn, &plan)?;
        return Err(DeployError::Conflict(format!("backup move failed: {e}")));
    }
    if fs_identity(&backup).as_deref() != Some(old_identity.as_str()) {
        set_phase_conn(conn, extension_id, "rollback_closing")?;
        let _ = recover_migration_closing(home, conn, &plan);
        return Err(DeployError::Conflict(
            "migration backup identity mismatch; external content preserved".into(),
        ));
    }
    let bd = read_plain_digest(&backup);
    let backup_ok = matches!(&bd, Ok(Some(d)) if d == &rec.deployed_digest);
    if !backup_ok {
        // 备份摘要异常不自动回移/认领；保留日志、备份、staging 现场供人工核对。
        return Err(DeployError::Conflict(
            "backup identity mismatch; log and scene preserved".into(),
        ));
    }
    if let Err(e) = set_phase_conn(conn, extension_id, "old_moved") {
        let _ = recover_ops(home, conn);
        return Err(e);
    }
    if std::fs::symlink_metadata(&new_target).is_ok() {
        let _ = recover_ops(home, conn);
        return Err(DeployError::Conflict(
            "new target became occupied before placement".into(),
        ));
    }
    if let Some(parent) = new_target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| DeployError::Invalid(format!("target mkdir failed: {e}")))?;
    }
    #[cfg(test)]
    run_before_place_hook(&staging);
    if let Err(e) = verify_staging_identity_before_place(conn, extension_id, &staging, &plan) {
        let rec_res = recover_ops(home, conn);
        return Err(match rec_res {
            Ok(_) => DeployError::Conflict(format!("{e}; uncommitted state recovered")),
            Err(rec_err) => {
                DeployError::Conflict(format!("{e}; scene & backup preserved ({rec_err})"))
            }
        });
    }
    if let Err(e) = std::fs::rename(&staging, &new_target) {
        let _ = recover_ops(home, conn);
        return Err(DeployError::Conflict(format!(
            "place new package failed: {e}"
        )));
    }
    if let Err(e) = verify_target_identity(
        conn,
        extension_id,
        &new_target,
        plan.new_identity.as_deref(),
    ) {
        let _ = recover_ops(home, conn);
        return Err(e);
    }
    match read_plain_digest(&new_target) {
        Ok(Some(d)) if d == source_digest => {}
        _ => {
            let _ = recover_ops(home, conn);
            return Err(DeployError::Invalid(
                "new package digest mismatch, rolled back".into(),
            ));
        }
    }
    if let Err(e) = set_phase_conn(conn, extension_id, "new_placed") {
        let _ = recover_ops(home, conn);
        return Err(e);
    }
    let new_rec = dao::DeploymentRecord {
        extension_id: extension_id.to_string(),
        scope: new_scope.as_str().to_string(),
        target_key: new_target.to_string_lossy().to_string(),
        source_digest: source_digest.clone(),
        deployed_digest: source_digest.clone(),
        revision,
    };
    if let Err(e) = commit_deployment_tx(conn, &new_rec, "committed", plan.new_identity.as_deref())
    {
        let _ = recover_ops(home, conn);
        return Err(e);
    }
    let (cleanup_warning, cleanup_warning_detail) =
        match cleanup_committed_plan_detailed(home, conn, &plan) {
            Ok(()) => (None, None),
            Err((residue_path, e)) => {
                let (msg, detail) = build_cleanup_warning(
                    extension_id,
                    "migrate",
                    &residue_path,
                    &e.to_string(),
                    true,
                );
                (Some(msg), Some(detail))
            }
        };
    cleanup_empty_managed_parents(home);
    Ok(DeployOutcome {
        digest: source_digest,
        cleanup_warning,
        cleanup_warning_detail,
    })
}

fn resolve_residue_path_for_error(conn: &Connection, extension_id: &str, path: &Path) -> PathBuf {
    let source_key = path.to_string_lossy().to_string();
    if let Ok(Some(q)) = dao::get_residue_quarantine_conn(conn, extension_id, &source_key) {
        return PathBuf::from(q.quarantine_path);
    }
    path.to_path_buf()
}

fn cleanup_committed_plan_detailed(
    home: &Path,
    conn: &Connection,
    plan: &RecoveryPlan,
) -> Result<(), (PathBuf, DeployError)> {
    let staging = PathBuf::from(&plan.staging);
    let backup = PathBuf::from(&plan.backup);
    cleanup_verified_residue(
        home,
        conn,
        &plan.extension_id,
        &staging,
        Some(plan.new_digest.as_str()),
        plan.new_identity.as_deref(),
    )
    .map_err(|e| {
        (
            resolve_residue_path_for_error(conn, &plan.extension_id, &staging),
            e,
        )
    })?;
    if plan.backup_may_exist() {
        cleanup_verified_residue(
            home,
            conn,
            &plan.extension_id,
            &backup,
            plan.old_digest.as_deref(),
            plan.old_identity.as_deref(),
        )
        .map_err(|e| {
            (
                resolve_residue_path_for_error(conn, &plan.extension_id, &backup),
                e,
            )
        })?;
    }
    dao::delete_operation_tx(conn, &plan.extension_id).map_err(|e| {
        (
            backup.clone(),
            DeployError::Invalid(format!("delete op log failed: {e}")),
        )
    })?;
    let _ = dao::delete_operation_identity_conn(conn, &plan.extension_id);
    Ok(())
}

#[allow(dead_code)]
fn cleanup_committed_plan(
    home: &Path,
    conn: &Connection,
    plan: &RecoveryPlan,
) -> Result<(), DeployError> {
    cleanup_committed_plan_detailed(home, conn, plan).map_err(|(_, e)| e)
}

impl RecoveryPlan {
    fn backup_may_exist(&self) -> bool {
        self.is_migrate() || self.target_existed
    }
}

/// 恢复迁移未提交状态；返回恢复消息或错误（保留日志与现场）。
fn recover_migration_uncommitted(
    home: &Path,
    conn: &Connection,
    plan: &RecoveryPlan,
    pre_old_moved: bool,
) -> Result<Vec<String>, DeployError> {
    let old_target = PathBuf::from(
        plan.old_target
            .as_deref()
            .ok_or_else(|| DeployError::Invalid("migration log missing old target".into()))?,
    );
    let new_target = PathBuf::from(&plan.target);
    let backup = PathBuf::from(&plan.backup);
    let staging = PathBuf::from(&plan.staging);
    if plan.old_digest.is_none() {
        return Err(DeployError::Invalid(
            "migration log missing old digest".into(),
        ));
    }
    if !target_is_in_home(home, &old_target)
        || !target_lexically_in_home(home, &new_target)
        || !managed_work_path(home, &backup)
        || !managed_work_path(home, &staging)
    {
        return Err(DeployError::Conflict(
            "migration log paths unsafe; preserving".into(),
        ));
    }
    if pre_old_moved {
        // migrate_prepared 阶段尚未移动旧目标、也不可能放置新包：直接收尾并保留外部新目标。
        return if path_present_strict(&staging)? {
            match read_plain_digest(&staging) {
                Ok(Some(d)) if d == plan.new_digest => {
                    set_phase_conn(conn, &plan.extension_id, "rollback_closing")?;
                    recover_migration_closing(home, conn, plan)
                }
                _ => Err(DeployError::Conflict(
                    "staging slot occupied by unknown content; preserving".into(),
                )),
            }
        } else {
            set_phase_conn(conn, &plan.extension_id, "rollback_closing")?;
            recover_migration_closing(home, conn, plan)
        };
    }
    let staging_present = path_present_strict(&staging)?;
    if staging_present {
        // staging 仍存在说明本次尚未放置新包：先核实 staging，再直接进入收尾并保留外部新目标。
        match read_plain_digest(&staging) {
            Ok(Some(d)) if d == plan.new_digest => {}
            _ => {
                return Err(DeployError::Conflict(
                    "staging slot occupied by unknown content; preserving".into(),
                ));
            }
        }
        set_phase_conn(conn, &plan.extension_id, "rollback_closing")?;
        return recover_migration_closing(home, conn, plan);
    }
    if !target_is_in_home(home, &new_target) {
        return Err(DeployError::Conflict(
            "new scope target path unsafe; preserving".into(),
        ));
    }
    let new_actual = read_plain_digest(&new_target)?;
    if let Some(actual) = &new_actual {
        if actual != &plan.new_digest {
            return Err(DeployError::Conflict(
                "new scope target externally modified; preserving".into(),
            ));
        }
        // 新目标是本次已放置的新包：必须核对计划、操作与磁盘三方身份一致，防外部占位或分裂状态。
        verify_target_identity(
            conn,
            &plan.extension_id,
            &new_target,
            plan.new_identity.as_deref(),
        )?;
        if let Some(parent) = staging.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| DeployError::Invalid(format!("staging mkdir failed: {e}")))?;
        }
        std::fs::rename(&new_target, &staging)
            .map_err(|e| DeployError::Conflict(format!("stash new package failed: {e}")))?;
    }
    // 在清理 staging/恢复旧目标前持久化收尾阶段：重入时不再读取或移动新目标。
    set_phase_conn(conn, &plan.extension_id, "rollback_closing")?;
    recover_migration_closing(home, conn, plan)
}

fn recover_migration_closing(
    home: &Path,
    conn: &Connection,
    plan: &RecoveryPlan,
) -> Result<Vec<String>, DeployError> {
    let old_target = PathBuf::from(
        plan.old_target
            .as_deref()
            .ok_or_else(|| DeployError::Invalid("migration log missing old target".into()))?,
    );
    let new_target = PathBuf::from(&plan.target);
    let backup = PathBuf::from(&plan.backup);
    let staging = PathBuf::from(&plan.staging);
    let old_digest = plan
        .old_digest
        .as_deref()
        .ok_or_else(|| DeployError::Invalid("migration log missing old digest".into()))?;
    if !target_is_in_home(home, &old_target)
        || !target_lexically_in_home(home, &new_target)
        || !managed_work_path(home, &backup)
        || !managed_work_path(home, &staging)
    {
        return Err(DeployError::Conflict(
            "migration closing paths unsafe; preserving".into(),
        ));
    }
    // 收尾阶段不再读取或改动新目标（其归属已确定或留给外部/人工处理）。
    let old_actual = read_plain_digest(&old_target)?;
    let verified_old_id = match old_actual.as_deref() {
        Some(d) if d == old_digest => {
            let id = verify_valid_identity(
                &old_target,
                plan.old_identity.as_deref(),
                "migration closing old target",
            )?;
            if path_present_strict(&backup)? {
                return Err(DeployError::Conflict(
                    "old target and backup both present during migration closing; ownership conflict preserved"
                        .into(),
                ));
            }
            id
        }
        Some(_) => {
            return Err(DeployError::Conflict(
                "old scope target externally modified during closing; preserving".into(),
            ));
        }
        None => {
            let backup_digest = read_plain_digest(&backup)?;
            if backup_digest.as_deref() != Some(old_digest) {
                return Err(DeployError::Conflict(
                    "migration backup missing or modified; preserving".into(),
                ));
            }
            let id = verify_valid_identity(
                &backup,
                plan.old_identity.as_deref(),
                "migration closing backup",
            )?;
            if path_present_strict(&old_target)? {
                return Err(DeployError::Conflict(
                    "old target slot re-occupied; preserving".into(),
                ));
            }
            if let Some(parent) = old_target.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::rename(&backup, &old_target)
                .map_err(|e| DeployError::Conflict(format!("restore old target failed: {e}")))?;
            verify_valid_identity(
                &old_target,
                Some(id.as_str()),
                "migration closing restored old target",
            )?;
            if read_plain_digest(&old_target)?.as_deref() != Some(old_digest) {
                return Err(DeployError::Conflict(
                    "restored old target digest mismatch; preserving".into(),
                ));
            }
            id
        }
    };
    cleanup_verified_residue(
        home,
        conn,
        &plan.extension_id,
        &staging,
        Some(&plan.new_digest),
        plan.new_identity.as_deref(),
    )?;
    cleanup_verified_residue(
        home,
        conn,
        &plan.extension_id,
        &backup,
        Some(old_digest),
        plan.old_identity.as_deref(),
    )?;
    let old_rec = dao::DeploymentRecord {
        extension_id: plan.extension_id.clone(),
        scope: plan
            .old_scope
            .clone()
            .unwrap_or_else(|| "shared".to_string()),
        target_key: old_target.to_string_lossy().to_string(),
        source_digest: plan
            .old_source_digest
            .clone()
            .unwrap_or_else(|| old_digest.to_string()),
        deployed_digest: old_digest.to_string(),
        revision: plan.old_revision.unwrap_or(1),
    };
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| DeployError::Invalid(format!("migration recovery tx failed: {e}")))?;
    dao::upsert_deployment_tx(&tx, &old_rec)
        .map_err(|e| DeployError::Invalid(format!("migration ledger restore failed: {e}")))?;
    dao::set_deployment_identity_tx(&tx, &old_rec.extension_id, &verified_old_id)
        .map_err(|e| DeployError::Invalid(format!("migration identity restore failed: {e}")))?;
    dao::delete_operation_tx(&tx, &plan.extension_id)
        .map_err(|e| DeployError::Invalid(format!("migration log delete failed: {e}")))?;
    tx.commit()
        .map_err(|e| DeployError::Invalid(format!("migration recovery commit failed: {e}")))?;
    let _ = dao::delete_operation_identity_conn(conn, &plan.extension_id);
    Ok(vec![format!(
        "{}: migration rolled back to original scope",
        plan.extension_id
    )])
}

fn recover_deploy_uncommitted(
    home: &Path,
    conn: &Connection,
    plan: &RecoveryPlan,
    pre_old_moved: bool,
) -> Result<Vec<String>, DeployError> {
    let target = PathBuf::from(&plan.target);
    let staging = PathBuf::from(&plan.staging);
    let backup = PathBuf::from(&plan.backup);
    let target_in_home_ok = if plan.target_existed {
        target_is_in_home(home, &target)
    } else {
        target_lexically_in_home(home, &target)
    };
    if !target_in_home_ok || !managed_work_path(home, &staging) || !managed_work_path(home, &backup)
    {
        return Err(DeployError::Conflict(
            "deployment log paths unsafe; preserving".into(),
        ));
    }
    if pre_old_moved {
        // 普通更新在 prepared 阶段尚未移完旧目标/尚未进入放置阶段：禁止认领外部新摘要目标。
        set_phase_conn(conn, &plan.extension_id, "rollback_closing")?;
        return recover_deploy_closing(home, conn, plan);
    }
    let staging_present = path_present_strict(&staging)?;
    if !plan.target_existed && staging_present {
        // 首次部署且 staging 仍在：本次尚未放置，先核实 staging 后直接收尾，保留外部任意占位。
        match read_plain_digest(&staging) {
            Ok(Some(d)) if d == plan.new_digest => {}
            _ => {
                return Err(DeployError::Conflict(
                    "staging slot occupied by unknown content; preserving".into(),
                ));
            }
        }
        set_phase_conn(conn, &plan.extension_id, "rollback_closing")?;
        return recover_deploy_closing(home, conn, plan);
    }
    if !target_is_in_home(home, &target) {
        return Err(DeployError::Conflict(
            "deployment target path unsafe; preserving".into(),
        ));
    }
    let actual = read_plain_digest(&target)?;
    if let Some(a) = &actual {
        if a == &plan.new_digest {
            if plan.target_existed {
                let backup_digest = read_plain_digest(&backup)?;
                if backup_digest.as_deref() != plan.old_digest.as_deref() {
                    return Err(DeployError::Conflict(
                        "backup missing or modified; preserving new target".into(),
                    ));
                }
                verify_valid_identity(
                    &backup,
                    plan.old_identity.as_deref(),
                    "deploy recovery backup",
                )?;
                if staging_present {
                    return Err(DeployError::Conflict(
                        "staging slot occupied; preserving".into(),
                    ));
                }
                verify_target_identity(
                    conn,
                    &plan.extension_id,
                    &target,
                    plan.new_identity.as_deref(),
                )?;
                if let Some(parent) = staging.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::rename(&target, &staging)
                    .map_err(|e| DeployError::Conflict(format!("stash new target failed: {e}")))?;
            } else {
                // 本次已放置的新目标，先移回 staging，再交给收尾阶段。
                verify_target_identity(
                    conn,
                    &plan.extension_id,
                    &target,
                    plan.new_identity.as_deref(),
                )?;
                if let Some(parent) = staging.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::rename(&target, &staging)
                    .map_err(|e| DeployError::Conflict(format!("stash new target failed: {e}")))?;
            }
        } else if plan.old_digest.as_deref() != Some(a.as_str()) {
            return Err(DeployError::Conflict(
                "target contains external content; preserving both".into(),
            ));
        }
    }
    set_phase_conn(conn, &plan.extension_id, "rollback_closing")?;
    recover_deploy_closing(home, conn, plan)
}

fn recover_deploy_closing(
    home: &Path,
    conn: &Connection,
    plan: &RecoveryPlan,
) -> Result<Vec<String>, DeployError> {
    let target = PathBuf::from(&plan.target);
    let staging = PathBuf::from(&plan.staging);
    let backup = PathBuf::from(&plan.backup);
    let target_ok = if plan.target_existed {
        target_is_in_home(home, &target)
    } else {
        target_lexically_in_home(home, &target)
    };
    if !target_ok || !managed_work_path(home, &staging) || !managed_work_path(home, &backup) {
        return Err(DeployError::Conflict(
            "deployment closing paths unsafe; preserving".into(),
        ));
    }
    if plan.target_existed {
        let old_digest = plan
            .old_digest
            .as_deref()
            .ok_or_else(|| DeployError::Invalid("deployment log missing old digest".into()))?;
        match read_plain_digest(&target)? {
            Some(d) if d == old_digest => {
                verify_valid_identity(
                    &target,
                    plan.old_identity.as_deref(),
                    "deploy closing target",
                )?;
                if path_present_strict(&backup)? {
                    return Err(DeployError::Conflict(
                        "target and backup both present during deploy closing; ownership conflict preserved"
                            .into(),
                    ));
                }
            }
            None => {
                let backup_digest = read_plain_digest(&backup)?;
                if backup_digest.as_deref() != Some(old_digest) {
                    return Err(DeployError::Conflict(
                        "target missing and backup unavailable; preserving log".into(),
                    ));
                }
                let id = verify_valid_identity(
                    &backup,
                    plan.old_identity.as_deref(),
                    "deploy closing backup",
                )?;
                if path_present_strict(&target)? {
                    return Err(DeployError::Conflict(
                        "target slot re-occupied; preserving".into(),
                    ));
                }
                if let Some(parent) = target.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::rename(&backup, &target).map_err(|e| {
                    DeployError::Conflict(format!("restore old target failed: {e}"))
                })?;
                verify_valid_identity(
                    &target,
                    Some(id.as_str()),
                    "deploy closing restored target",
                )?;
                if read_plain_digest(&target)?.as_deref() != Some(old_digest) {
                    return Err(DeployError::Conflict(
                        "restored old target digest mismatch; preserving".into(),
                    ));
                }
            }
            Some(_) => {
                return Err(DeployError::Conflict(
                    "target contains external content during closing; preserving".into(),
                ));
            }
        }
        cleanup_verified_residue(
            home,
            conn,
            &plan.extension_id,
            &backup,
            plan.old_digest.as_deref(),
            plan.old_identity.as_deref(),
        )?;
    } else if path_present_strict(&backup)? {
        return Err(DeployError::Conflict(
            "unexpected backup during closing; preserving".into(),
        ));
    }
    cleanup_verified_residue(
        home,
        conn,
        &plan.extension_id,
        &staging,
        Some(&plan.new_digest),
        plan.new_identity.as_deref(),
    )?;
    dao::delete_operation_tx(conn, &plan.extension_id)
        .map_err(|e| DeployError::Invalid(format!("delete log failed: {e}")))?;
    let _ = dao::delete_operation_identity_conn(conn, &plan.extension_id);
    Ok(vec![format!(
        "{}: uncommitted deployment rolled back",
        plan.extension_id
    )])
}

fn recover_deploy_plan(
    home: &Path,
    conn: &Connection,
    op: &dao::OperationRecord,
    plan: &RecoveryPlan,
) -> Result<Vec<String>, DeployError> {
    let committed = op.phase == "committed"
        && dao::get_deployment_conn(conn, &plan.extension_id)
            .map_err(|e| DeployError::Invalid(e.to_string()))?
            .is_some_and(|d| {
                d.target_key == plan.target
                    && d.deployed_digest == plan.new_digest
                    && d.revision == plan.revision
                    && (!plan.is_migrate() || d.scope == plan.scope)
            });
    if !committed && (op.phase == "external_preserved" || op.phase == "rollback_closing") {
        return if plan.is_migrate() {
            recover_migration_closing(home, conn, plan)
        } else {
            recover_deploy_closing(home, conn, plan)
        };
    }
    if !committed && op.phase == "preparing_stage" {
        // 仅完成日志与可能的暂存复制，尚未移动任何旧目标：可安全清理/隔离暂存后结束。
        if plan.is_migrate() {
            let old_target =
                PathBuf::from(plan.old_target.as_deref().ok_or_else(|| {
                    DeployError::Invalid("migration log missing old target".into())
                })?);
            if !target_is_in_home(home, &old_target)
                || !target_lexically_in_home(home, Path::new(&plan.target))
            {
                return Err(DeployError::Conflict(
                    "preparing stage paths unsafe; log preserved".into(),
                ));
            }
            let actual_old = read_plain_digest(&old_target)?;
            if actual_old.as_deref() != plan.old_digest.as_deref() {
                return Err(DeployError::Conflict(
                    "preparing stage old target changed; log preserved".into(),
                ));
            }
            verify_valid_identity(
                &old_target,
                plan.old_identity.as_deref(),
                "preparing stage old target",
            )?;
        } else if plan.old_digest.is_some() {
            // 仅更新既有部署时目标应为旧版本；首次部署/原目标缺失不读取外部可能占用的新目标。
            let target = PathBuf::from(&plan.target);
            if !target_is_in_home(home, &target) {
                return Err(DeployError::Conflict(
                    "preparing stage target path unsafe; log preserved".into(),
                ));
            }
            let actual = read_plain_digest(&target)?;
            if actual.as_deref() != plan.old_digest.as_deref() {
                return Err(DeployError::Conflict(
                    "preparing stage target changed externally; log preserved".into(),
                ));
            }
            verify_valid_identity(
                &target,
                plan.old_identity.as_deref(),
                "preparing stage target",
            )?;
        }
        let staging = PathBuf::from(&plan.staging);
        if cleanup_verified_residue(
            home,
            conn,
            &plan.extension_id,
            &staging,
            Some(&plan.new_digest),
            plan.new_identity.as_deref(),
        )
        .is_err()
            && (!path_present_strict(&staging)?
                || !quarantine_partial_staging(home, &op.op_id, &staging))
        {
            return Err(DeployError::Conflict(
                "preparing stage residue could not be preserved safely".into(),
            ));
        }
        let backup = PathBuf::from(&plan.backup);
        if path_present_strict(&backup)? {
            return Err(DeployError::Conflict(
                "preparing stage unexpectedly has backup; preserving".into(),
            ));
        }
        dao::delete_operation_tx(conn, &plan.extension_id)
            .map_err(|e| DeployError::Invalid(format!("delete log failed: {e}")))?;
        return Ok(vec![format!(
            "{}: preparing stage residue cleaned",
            plan.extension_id
        )]);
    }
    if committed {
        cleanup_committed_plan(home, conn, plan)?;
        cleanup_empty_managed_parents(home);
        return Ok(vec![format!(
            "{}: committed; cleaned own residue",
            plan.extension_id
        )]);
    }
    if plan.is_migrate() {
        recover_migration_uncommitted(home, conn, plan, op.phase == "migrate_prepared")
    } else {
        let _ = op;
        recover_deploy_uncommitted(
            home,
            conn,
            plan,
            op.phase == "prepared" && plan.target_existed,
        )
    }
}

fn recover_undeploy_plan(
    home: &Path,
    conn: &Connection,
    op: &dao::OperationRecord,
    up: &UndeployPlan,
) -> Result<Vec<String>, DeployError> {
    let target = PathBuf::from(&up.target);
    let backup = PathBuf::from(&up.backup);
    let committed = op.phase == "undeploy_committed";
    let target_path_ok = if committed {
        target_lexically_in_home(home, &target)
    } else {
        target_is_in_home(home, &target)
    };
    if !target_path_ok || !managed_work_path(home, &backup) {
        return Err(DeployError::Conflict(
            "undeploy log paths unsafe; preserving".into(),
        ));
    }
    if committed {
        // 已提交的撤销绝不复活技能；只清理身份与摘要同时匹配的备份残余。
        cleanup_verified_residue(
            home,
            conn,
            &up.extension_id,
            &backup,
            Some(&up.expected_digest),
            up.target_identity.as_deref(),
        )?;
        dao::delete_operation_tx(conn, &up.extension_id)
            .map_err(|e| DeployError::Invalid(format!("undeploy log delete failed: {e}")))?;
        cleanup_empty_managed_parents(home);
        return Ok(vec![format!(
            "{}: undeploy committed; cleaned backup only",
            up.extension_id
        )]);
    }
    // 未提交：旧目标在备份里，恢复旧目标与部署记录。
    let target_actual = read_plain_digest(&target)?;
    let verified_id = if let Some(a) = &target_actual {
        if a != &up.expected_digest {
            return Err(DeployError::Conflict(
                "undeploy target re-occupied externally; preserving backup".into(),
            ));
        }
        let id = verify_valid_identity(
            &target,
            up.target_identity.as_deref(),
            "undeploy recovery target",
        )?;
        if path_present_strict(&backup)? {
            return Err(DeployError::Conflict(
                "undeploy target and backup both present; ownership conflict preserved".into(),
            ));
        }
        id
    } else {
        let backup_digest = read_plain_digest(&backup)?;
        if backup_digest.as_deref() != Some(up.expected_digest.as_str()) {
            return Err(DeployError::Conflict(
                "undeploy backup missing or modified; preserving log".into(),
            ));
        }
        let id = verify_valid_identity(
            &backup,
            up.target_identity.as_deref(),
            "undeploy recovery backup",
        )?;
        if path_present_strict(&target)? {
            return Err(DeployError::Conflict(
                "undeploy target slot re-occupied; preserving".into(),
            ));
        }
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::rename(&backup, &target)
            .map_err(|e| DeployError::Conflict(format!("undeploy restore failed: {e}")))?;
        verify_valid_identity(
            &target,
            Some(id.as_str()),
            "undeploy recovery restored target",
        )?;
        if read_plain_digest(&target)?.as_deref() != Some(up.expected_digest.as_str()) {
            return Err(DeployError::Conflict(
                "undeploy restored digest mismatch; preserving log".into(),
            ));
        }
        id
    };
    if let Some(rec) = &up.deployment {
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| DeployError::Invalid(format!("undeploy recovery tx failed: {e}")))?;
        dao::upsert_deployment_tx(&tx, rec)
            .map_err(|e| DeployError::Invalid(format!("undeploy ledger restore failed: {e}")))?;
        dao::set_deployment_identity_tx(&tx, &rec.extension_id, &verified_id)
            .map_err(|e| DeployError::Invalid(format!("undeploy identity restore failed: {e}")))?;
        let now = chrono::Utc::now().to_rfc3339();
        let asg_id = format!("{}-antigravity", rec.extension_id);
        tx.execute(
            "INSERT OR REPLACE INTO extension_assignments
             (id, extension_id, agent_tool_id, sub_agent_id, enabled, link_status, assigned_at)
             VALUES (?1, ?2, 'antigravity', NULL, 1, 'managed', ?3)",
            rusqlite::params![asg_id, rec.extension_id, now],
        )
        .map_err(|e| DeployError::Invalid(format!("undeploy assignment restore failed: {e}")))?;
        dao::delete_operation_tx(&tx, &up.extension_id)
            .map_err(|e| DeployError::Invalid(format!("undeploy log delete failed: {e}")))?;
        tx.commit()
            .map_err(|e| DeployError::Invalid(format!("undeploy recovery commit failed: {e}")))?;
    } else {
        dao::delete_operation_tx(conn, &up.extension_id)
            .map_err(|e| DeployError::Invalid(format!("undeploy log delete failed: {e}")))?;
    }
    Ok(vec![format!(
        "{}: uncommitted undeploy rolled back",
        up.extension_id
    )])
}

/// 断点恢复：覆盖 rename 后 phase 未更新、DB 未提交/已提交等情况；以实际目录与摘要为准。
pub fn recover_ops(home: &Path, conn: &Connection) -> Result<Vec<String>, DeployError> {
    let ops = dao::list_operations_conn(conn).map_err(|e| DeployError::Invalid(e.to_string()))?;
    let mut messages = Vec::new();
    for op in ops {
        if op.phase == "undeploy_prepared"
            || op.phase == "undeploy_moved"
            || op.phase == "undeploy_committed"
        {
            let up: UndeployPlan = serde_json::from_str(&op.recovery_json)
                .map_err(|_| DeployError::Invalid("undeploy recovery log corrupt".into()))?;
            messages.extend(recover_undeploy_plan(home, conn, &op, &up)?);
            continue;
        }
        let plan: RecoveryPlan = serde_json::from_str(&op.recovery_json)
            .map_err(|_| DeployError::Invalid("deployment recovery log corrupt".into()))?;
        messages.extend(recover_deploy_plan(home, conn, &op, &plan)?);
    }
    Ok(messages)
}

#[cfg(test)]
thread_local! {
    static BEFORE_MISSING_PRESTATE_COMMIT_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_before_missing_prestate_commit_hook() {
    BEFORE_MISSING_PRESTATE_COMMIT_HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().take() {
            f();
        }
    });
}

fn confirm_target_missing_prestate(target: &Path) -> Result<(), DeployError> {
    match std::fs::symlink_metadata(target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(DeployError::Conflict(
            "target reappeared after missing prestate; external content preserved".into(),
        )),
        Err(e) => Err(DeployError::Conflict(format!(
            "target prestate check failed: {e}; preserving"
        ))),
    }
}

/// 撤销受管部署：移走目标前写日志；删除部署、更新分配与提交操作在同一事务。
pub fn undeploy_skill(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
) -> Result<(), DeployError> {
    undeploy_skill_impl(home, conn, extension_id, false, false, None)
        .map(|(w, _)| w)
        .map(|_| ())
}

pub fn undeploy_skill_with_warning(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
) -> Result<Option<String>, DeployError> {
    undeploy_skill_impl(home, conn, extension_id, false, false, None).map(|(w, _)| w)
}

/// 预设停用/恢复前态为“目标原本缺失”时使用：只有目标仍缺失才允许解除账本与分配。
pub fn undeploy_skill_with_missing_prestate(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
) -> Result<(), DeployError> {
    undeploy_skill_impl(home, conn, extension_id, true, false, None).map(|_| ())
}

pub fn undeploy_skill_with_missing_prestate_and_warning(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
) -> Result<Option<String>, DeployError> {
    undeploy_skill_impl(home, conn, extension_id, true, false, None).map(|(w, _)| w)
}

pub fn undeploy_skill_with_missing_prestate_detail(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
) -> Result<(Option<String>, Option<CleanupWarning>), DeployError> {
    undeploy_skill_impl(home, conn, extension_id, true, false, None)
}

/// 计划前态为“目标存在”时使用：备份后目标消失必须冲突，不得走宽松缺失撤销分支。
pub fn undeploy_skill_require_present(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
) -> Result<(), DeployError> {
    undeploy_skill_impl(home, conn, extension_id, false, true, None).map(|_| ())
}

pub fn undeploy_skill_require_present_and_warning(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
) -> Result<Option<String>, DeployError> {
    undeploy_skill_impl(home, conn, extension_id, false, true, None).map(|(w, _)| w)
}

pub fn undeploy_skill_require_present_detail(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
) -> Result<(Option<String>, Option<CleanupWarning>), DeployError> {
    undeploy_skill_impl(home, conn, extension_id, false, true, None)
}

/// 仅撤销可证明归属的目标（启用批次创建身份匹配），防止外部同摘要替换被误删。
pub fn undeploy_skill_with_identity(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    expected_identity: &str,
) -> Result<(), DeployError> {
    undeploy_skill_impl(
        home,
        conn,
        extension_id,
        false,
        false,
        Some(expected_identity),
    )
    .map(|_| ())
}

pub fn undeploy_skill_with_identity_and_warning(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    expected_identity: &str,
) -> Result<Option<String>, DeployError> {
    undeploy_skill_impl(
        home,
        conn,
        extension_id,
        false,
        false,
        Some(expected_identity),
    )
    .map(|(w, _)| w)
}

fn undeploy_skill_impl(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    require_target_missing: bool,
    require_target_present: bool,
    expected_identity: Option<&str>,
) -> Result<(Option<String>, Option<CleanupWarning>), DeployError> {
    recover_ops(home, conn)?;
    let Some(rec) = dao::get_deployment_conn(conn, extension_id)
        .map_err(|e| DeployError::Invalid(e.to_string()))?
    else {
        return Ok((None, None));
    };
    let target = PathBuf::from(&rec.target_key);
    if !target_is_in_home(home, &target) {
        return Err(DeployError::Conflict(
            "deployment target outside home or contains link; preserving".into(),
        ));
    }
    if require_target_missing {
        // 前态缺失专用入口：任何重新出现的对象（哪怕摘要与原部署一致）都视为外部内容，
        // 不得进入普通撤销/移动/摘要匹配路径。
        confirm_target_missing_prestate(&target)?;
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| DeployError::Invalid(format!("undeploy tx failed: {e}")))?;
        dao::delete_deployment_tx(&tx, extension_id)
            .map_err(|e| DeployError::Invalid(format!("deployment delete failed: {e}")))?;
        tx.execute(
            "UPDATE extension_assignments SET enabled = 0, link_status = 'missing'
             WHERE extension_id = ?1 AND agent_tool_id = 'antigravity'",
            [extension_id],
        )
        .map_err(|e| DeployError::Invalid(format!("assignment disable failed: {e}")))?;
        #[cfg(test)]
        run_before_missing_prestate_commit_hook();
        if let Err(e) = confirm_target_missing_prestate(&target) {
            drop(tx);
            return Err(e);
        }
        tx.commit()
            .map_err(|e| DeployError::Invalid(format!("undeploy tx commit failed: {e}")))?;
        return Ok((None, None));
    }
    // 单次前态判定同时驱动“必须存在”约束与身份要求，避免两次探测之间目标消失被降级为缺失撤销。
    let target_present = match std::fs::symlink_metadata(&target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Ok(_) => true,
        Err(e) => {
            return Err(DeployError::Conflict(format!(
                "target metadata failed before undeploy: {e}; preserving"
            )));
        }
    };
    if require_target_present && !target_present {
        return Err(DeployError::Conflict(
            "planned target disappeared before undeploy; preserving".into(),
        ));
    }
    let identity_required: Option<String> = if let Some(expected) = expected_identity {
        Some(expected.to_string())
    } else if target_present {
        Some(persisted_deployment_identity(conn, extension_id)?)
    } else {
        None
    };
    if let Some(expected) = &identity_required {
        if fs_identity(&target).as_deref() != Some(expected.as_str()) {
            return Err(DeployError::Conflict(
                "target identity does not match persisted deployment identity; external content preserved"
                    .into(),
            ));
        }
    }
    if identity_required.is_none() {
        // 首次判定目标缺失：走缺失前态保护流程，提交前再次确认仍缺失；期间重现一律冲突保留。
        confirm_target_missing_prestate(&target)?;
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| DeployError::Invalid(format!("undeploy tx failed: {e}")))?;
        dao::delete_deployment_tx(&tx, extension_id)
            .map_err(|e| DeployError::Invalid(format!("deployment delete failed: {e}")))?;
        tx.execute(
            "UPDATE extension_assignments SET enabled = 0, link_status = 'missing'
             WHERE extension_id = ?1 AND agent_tool_id = 'antigravity'",
            [extension_id],
        )
        .map_err(|e| DeployError::Invalid(format!("assignment disable failed: {e}")))?;
        #[cfg(test)]
        run_before_missing_prestate_commit_hook();
        if let Err(e) = confirm_target_missing_prestate(&target) {
            drop(tx);
            return Err(e);
        }
        tx.commit()
            .map_err(|e| DeployError::Invalid(format!("undeploy tx commit failed: {e}")))?;
        return Ok((None, None));
    }
    let actual = match read_plain_digest(&target) {
        Ok(v) => v,
        Err(e) => return Err(e),
    };
    if actual.is_none() {
        return Err(DeployError::Conflict(
            "planned target disappeared before undeploy; preserving".into(),
        ));
    }
    if actual.as_deref() != Some(rec.deployed_digest.as_str()) {
        return Err(DeployError::Conflict(
            "target modified externally; preserving target and ledger".into(),
        ));
    }
    let op_id = undeploy_op_id(extension_id, rec.revision);
    let backup = work_root(home)
        .join("backup")
        .join(format!("{op_id}-undeploy"));
    if !managed_work_path(home, &backup) {
        return Err(DeployError::Conflict(
            "undeploy managed work path unsafe; preserving".into(),
        ));
    }
    if let Some(parent) = backup.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| DeployError::Invalid(format!("backup mkdir failed: {e}")))?;
    }
    if !managed_work_path(home, &backup) {
        return Err(DeployError::Conflict(
            "undeploy managed work path unsafe after mkdir; preserving".into(),
        ));
    }
    if std::fs::symlink_metadata(&backup).is_ok() {
        return Err(DeployError::Conflict(
            "undeploy backup slot occupied; preserving".into(),
        ));
    }
    let plan = UndeployPlan {
        extension_id: extension_id.to_string(),
        target: target.to_string_lossy().to_string(),
        backup: backup.to_string_lossy().to_string(),
        expected_digest: rec.deployed_digest.clone(),
        deployment: Some(rec.clone()),
        target_identity: identity_required.clone(),
    };
    let plan_json =
        serde_json::to_string(&plan).map_err(|e| DeployError::Invalid(e.to_string()))?;
    if let Some(expected) = &identity_required {
        if fs_identity(&target).as_deref() != Some(expected.as_str()) {
            return Err(DeployError::Conflict(
                "target identity changed before undeploy move; preserved".into(),
            ));
        }
    }
    save_operation(conn, &op_id, extension_id, "undeploy_prepared", &plan_json)?;
    if let Err(e) = std::fs::rename(&target, &backup) {
        let _ = dao::delete_operation_tx(conn, extension_id);
        return Err(DeployError::Conflict(format!("undeploy move failed: {e}")));
    }
    if let Some(expected) = &identity_required {
        if fs_identity(&backup).as_deref() != Some(expected.as_str()) {
            if std::fs::symlink_metadata(&target).is_err() {
                if std::fs::rename(&backup, &target).is_ok() {
                    let _ = dao::delete_operation_tx(conn, extension_id);
                    return Err(DeployError::Conflict(
                        "undeploy moved unexpected target identity; external content restored"
                            .into(),
                    ));
                }
            }
            // 恢复失败时保留操作日志与备份，由恢复流程按同摘要回到未提交前态
            return Err(DeployError::Conflict(
                "undeploy moved unexpected target identity; log and paths preserved".into(),
            ));
        }
    }
    if read_plain_digest(&backup)?.as_deref() != Some(rec.deployed_digest.as_str()) {
        if std::fs::rename(&backup, &target).is_ok()
            && read_plain_digest(&target)?.as_deref() == Some(rec.deployed_digest.as_str())
        {
            let _ = dao::delete_operation_tx(conn, extension_id);
            return Err(DeployError::Conflict(
                "undeploy backup mismatch; original restored".into(),
            ));
        }
        return Err(DeployError::Conflict(
            "undeploy backup mismatch; target and backup preserved".into(),
        ));
    }
    if let Err(e) = set_phase_conn(conn, extension_id, "undeploy_moved") {
        let _ = recover_ops(home, conn);
        return Err(e);
    }
    if let Err(e) = commit_undeploy_tx(conn, extension_id, "undeploy_committed") {
        let _ = recover_ops(home, conn);
        return Err(e);
    }
    // 已提交：只清理身份与摘要同时匹配的备份；失败则保留日志供下次恢复并向上传递告警。
    let (cleanup_warning, detail) = match cleanup_verified_residue(
        home,
        conn,
        extension_id,
        &backup,
        Some(rec.deployed_digest.as_str()),
        identity_required.as_deref(),
    ) {
        Ok(()) => {
            let _ = dao::delete_operation_tx(conn, extension_id);
            cleanup_empty_managed_parents(home);
            (None, None)
        }
        Err(e) => {
            let rp = resolve_residue_path_for_error(conn, extension_id, &backup);
            let (msg, detail) =
                build_cleanup_warning(extension_id, "disable", &rp, &e.to_string(), true);
            (Some(msg), Some(detail))
        }
    };
    Ok((cleanup_warning, detail))
}

pub(crate) fn undeploy_skill_with_warning_detail(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
) -> Result<(Option<String>, Option<CleanupWarning>), DeployError> {
    let warn = undeploy_skill_with_warning(home, conn, extension_id)?;
    let detail = warn.as_deref().map(|w| {
        let mut d =
            cleanup_warning_from_legacy_text(extension_id, "disable", Path::new(""), w, true);
        if let Some(start) = w.find("残余位置：") {
            let after = &w[start + "残余位置：".len()..];
            if let Some(end) = after.find('）') {
                d.residue_path = after[..end].to_string();
            }
        }
        d
    });
    Ok((warn, detail))
}

#[cfg(test)]
thread_local! {
    static BEFORE_STAGE_COPY_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static BEFORE_PLACE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce(&Path)>>> =
        const { std::cell::RefCell::new(None) };
    static AFTER_QUARANTINE_MOVE_HOOK: std::cell::RefCell<
        Option<Box<dyn FnOnce(&Path, &Path)>>,
    > = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_before_stage_copy_hook_for_test(f: impl FnOnce() + 'static) {
    BEFORE_STAGE_COPY_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(f));
    });
}

#[cfg(test)]
pub(crate) fn set_before_place_hook_for_test(f: impl FnOnce(&Path) + 'static) {
    BEFORE_PLACE_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(f));
    });
}

#[cfg(test)]
fn run_before_stage_copy_hook() {
    BEFORE_STAGE_COPY_HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().take() {
            f();
        }
    });
}

#[cfg(test)]
fn run_before_place_hook(staging: &Path) {
    BEFORE_PLACE_HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().take() {
            f(staging);
        }
    });
}

#[cfg(test)]
pub(crate) fn set_after_quarantine_move_hook_for_test(f: impl FnOnce(&Path, &Path) + 'static) {
    AFTER_QUARANTINE_MOVE_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(f));
    });
}

#[cfg(test)]
fn run_after_quarantine_move_hook(orig: &Path, trash: &Path) {
    AFTER_QUARANTINE_MOVE_HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().take() {
            f(orig, trash);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        dao::ensure_tables_conn(&conn).unwrap();
        conn
    }

    fn make_src(root: &Path, marker: &str) -> PathBuf {
        let src = root.join(format!("src-{marker}"));
        std::fs::create_dir_all(src.join("references")).unwrap();
        std::fs::write(src.join("SKILL.md"), "# Demo").unwrap();
        std::fs::write(src.join("references/probe.txt"), marker).unwrap();
        src
    }

    fn make_repo(home: &Path, name: &str, marker: &str) -> PathBuf {
        let repo = home.join(".tuvis/skills").join(name);
        std::fs::create_dir_all(repo.join("references")).unwrap();
        std::fs::write(repo.join("SKILL.md"), format!("# {name}")).unwrap();
        std::fs::write(repo.join("references/probe.txt"), marker).unwrap();
        repo
    }

    fn insert_op(conn: &Connection, op: &dao::OperationRecord) {
        dao::upsert_operation_tx(conn, op).unwrap();
    }

    #[test]
    fn agy_deploy_roundtrip_copy_update_and_undeploy() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src1 = make_src(t.path(), "A1");
        let src2 = make_src(t.path(), "A2");
        if !super::super::skill_write_enabled() {
            let err =
                deploy_skill(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src1).unwrap_err();
            assert!(matches!(err, DeployError::WriteDisabled));
        }
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src1).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        assert_eq!(
            package::digest_package(&target).unwrap(),
            package::digest_package(&src1).unwrap()
        );
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src2).unwrap();
        assert_eq!(
            std::fs::read_to_string(target.join("references/probe.txt")).unwrap(),
            "A2"
        );
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
        undeploy_skill(&home, &conn, "skill-a").unwrap();
        assert!(!target.exists());
        assert!(!work_root(&home).exists());
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
    }

    #[test]
    fn agy_deploy_external_preoccupies_and_modified_target_conflicts_preserved() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "A1");
        let target = Scope::Shared.dir(&home).join("dup");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("SKILL.md"), "external").unwrap();
        let err =
            deploy_skill_engine(&home, &conn, "skill-dup", "dup", Scope::Shared, &src).unwrap_err();
        assert!(matches!(err, DeployError::Conflict(_)));
        assert_eq!(
            std::fs::read_to_string(target.join("SKILL.md")).unwrap(),
            "external"
        );
        // 撤销遇到外部修改：保留目标与账本
        deploy_skill_engine(&home, &conn, "skill-dup2", "dup2", Scope::Shared, &src).unwrap();
        let t2 = Scope::Shared.dir(&home).join("dup2");
        std::fs::write(t2.join("SKILL.md"), "user-edit").unwrap();
        let err = undeploy_skill(&home, &conn, "skill-dup2").unwrap_err();
        assert!(matches!(err, DeployError::Conflict(_)));
        assert_eq!(
            std::fs::read_to_string(t2.join("SKILL.md")).unwrap(),
            "user-edit"
        );
        assert!(dao::get_deployment_conn(&conn, "skill-dup2")
            .unwrap()
            .is_some());
    }

    /// R1：旧目录移走后进程退出 → 恢复旧目录与原作用域/账本。
    #[test]
    fn agy_deploy_r1_after_old_dir_moved_restores_old_scope_and_ledger() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_repo(&home, "pkg-a", "A1");
        let digest = package::digest_package(&src).unwrap();
        deploy_skill_engine(&home, &conn, "skill-pkg-a", "pkg-a", Scope::Shared, &src).unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        // 重新覆盖为新内容待迁移，并手工模拟移到备份后崩溃
        let src2 = make_repo(&home, "pkg-a", "A2");
        let new_digest = package::digest_package(&src2).unwrap();
        let backup = work_root(&home).join("backup/agop_test");
        let staging = work_root(&home).join("staging/agop_test");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::create_dir_all(staging.parent().unwrap()).unwrap();
        package::copy_package(&src2, &staging).unwrap();
        std::fs::rename(&old_target, &backup).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-pkg-a".into(),
            scope: "cliOnly".into(),
            target: Scope::CliOnly
                .dir(&home)
                .join("pkg-a")
                .to_string_lossy()
                .to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(digest.clone()),
            new_digest: new_digest.clone(),
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            old_identity: fs_identity(&backup),
            new_identity: fs_identity(&staging),
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "op-test".into(),
                extension_id: "skill-pkg-a".into(),
                phase: "old_moved".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(old_target.is_dir());
        assert_eq!(
            package::digest_package(&old_target).unwrap(),
            digest,
            "旧目录须恢复"
        );
        let got = dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        assert_eq!(got.scope, "shared");
        assert_eq!(got.target_key, old_target.to_string_lossy());
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
        // 幂等：第二次恢复无额外变化。
        let before = package::digest_package(&old_target).unwrap();
        recover_ops(&home, &conn).unwrap();
        assert_eq!(package::digest_package(&old_target).unwrap(), before);
    }

    /// R1：删除旧部署记录后退出 → 恢复一致的文件与账本。
    #[test]
    fn agy_deploy_r1_after_old_record_deleted_restores_file_and_ledger() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_repo(&home, "pkg-a", "A1");
        let digest = package::digest_package(&src).unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let backup = work_root(&home).join("backup/agop_mig");
        let staging = work_root(&home).join("staging/agop_mig");
        package::copy_package(&src, &staging).unwrap();
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::create_dir_all(old_target.parent().unwrap()).unwrap();
        package::copy_package(&src, &backup).unwrap();
        // 目标在备份中，部署记录已被删除
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-pkg-a".into(),
            scope: "cliOnly".into(),
            target: new_target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(digest.clone()),
            new_digest: digest.clone(),
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(digest.clone()),
            old_revision: Some(1),
            revision: 2,
            old_identity: fs_identity(&backup),
            new_identity: fs_identity(&staging),
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "op-mig".into(),
                extension_id: "skill-pkg-a".into(),
                phase: "migrate_prepared".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert_eq!(package::digest_package(&old_target).unwrap(), digest);
        let rec = dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        assert_eq!(rec.scope, "shared");
        assert_eq!(rec.deployed_digest, digest);
    }

    /// R1：新目录落位但未提交 → 恢复旧版并清理已确认归属的新包。
    #[test]
    fn agy_deploy_r1_new_placed_uncommitted_restores_old_and_cleans_new() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src1 = make_src(t.path(), "A1");
        let src2 = make_src(t.path(), "A2");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src1).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let old_digest = package::digest_package(&target).unwrap();
        let new_digest = package::digest_package(&src2).unwrap();
        // 手工构造 swap 后未提交：字面只替换磁盘内容，DB 仍是旧部署记录/A2 新日志
        let old_rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let backup = work_root(&home).join("backup/op");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&target, &backup).unwrap();
        package::copy_package(&src2, &target).unwrap();
        dao::set_operation_identity_conn(&conn, "skill-a", &fs_identity(&target).unwrap()).unwrap();
        let plan = RecoveryPlan {
            kind: "deploy".into(),
            extension_id: "skill-a".into(),
            scope: "shared".into(),
            target: target.to_string_lossy().to_string(),
            staging: work_root(&home)
                .join("staging/op")
                .to_string_lossy()
                .to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: true,
            old_digest: Some(old_digest.clone()),
            new_digest: new_digest.clone(),
            old_scope: Some(old_rec.scope.clone()),
            old_target: Some(old_rec.target_key.clone()),
            old_source_digest: Some(old_rec.source_digest.clone()),
            old_revision: Some(old_rec.revision),
            revision: old_rec.revision + 1,
            old_identity: fs_identity(&backup),
            new_identity: fs_identity(&target),
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "op".into(),
                extension_id: "skill-a".into(),
                phase: "new_placed".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert_eq!(package::digest_package(&target).unwrap(), old_digest);
        assert!(!backup.exists());
        assert!(!work_root(&home).join("staging/op").exists());
    }

    /// R1：目标被外部程序替换 → 外部内容完整保留，日志保留等待处理。
    #[test]
    fn agy_deploy_r1_external_replacement_preserved_and_log_kept() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src1 = make_src(t.path(), "A1");
        let src2 = make_src(t.path(), "A2");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src1).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let backup = work_root(&home).join("backup/opx");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        package::copy_package(&target, &backup).unwrap();
        let old_digest = package::digest_package(&backup).unwrap();
        let new_digest = package::digest_package(&src2).unwrap();
        // 外部替换目标
        std::fs::remove_dir_all(&target).unwrap();
        package::copy_package(&src1, &target).unwrap();
        std::fs::write(target.join("references/probe.txt"), "EXTERNAL").unwrap();
        let external_digest = package::digest_package(&target).unwrap();
        let plan = RecoveryPlan {
            kind: "deploy".into(),
            extension_id: "skill-a".into(),
            scope: "shared".into(),
            target: target.to_string_lossy().to_string(),
            staging: work_root(&home)
                .join("staging/opx")
                .to_string_lossy()
                .to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: true,
            old_digest: Some(old_digest.clone()),
            new_digest: new_digest.clone(),
            old_scope: None,
            old_target: None,
            old_source_digest: None,
            old_revision: None,
            revision: 2,
            ..Default::default()
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "opx".into(),
                extension_id: "skill-a".into(),
                phase: "new_placed".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        let err = recover_ops(&home, &conn).unwrap_err();
        assert!(matches!(err, DeployError::Conflict(_)));
        assert_eq!(package::digest_package(&target).unwrap(), external_digest);
        assert!(backup.exists());
        assert!(dao::get_operation_conn(&conn, "skill-a").unwrap().is_some());
    }

    /// R1：目标摘要读取失败 → 零破坏性清理。
    #[test]
    fn agy_deploy_r1_unreadable_target_no_destructive_cleanup() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "A1");
        let target = Scope::Shared.dir(&home).join("pkg-a");
        std::fs::create_dir_all(&target).unwrap();
        // 缺失 SKILL.md 使摘要失败，但目录中有用户文件
        std::fs::write(target.join("keep.txt"), "external").unwrap();
        let backup = work_root(&home).join("backup/opy");
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::write(backup.join("keep.txt"), "old").unwrap();
        let plan = RecoveryPlan {
            kind: "deploy".into(),
            extension_id: "skill-a".into(),
            scope: "shared".into(),
            target: target.to_string_lossy().to_string(),
            staging: work_root(&home)
                .join("staging/opy")
                .to_string_lossy()
                .to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: true,
            old_digest: Some("old".into()),
            new_digest: package::digest_package(&src).unwrap(),
            old_scope: None,
            old_target: None,
            old_source_digest: None,
            old_revision: None,
            revision: 2,
            ..Default::default()
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "opy".into(),
                extension_id: "skill-a".into(),
                phase: "prepared".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        let err = recover_ops(&home, &conn).unwrap_err();
        assert!(matches!(err, DeployError::Conflict(_)));
        assert_eq!(
            std::fs::read_to_string(target.join("keep.txt")).unwrap(),
            "external"
        );
        assert!(backup.exists());
        assert!(dao::get_operation_conn(&conn, "skill-a").unwrap().is_some());
    }

    /// R1：撤销提交后、清理前退出 → 不复活已撤销技能，只清理备份。
    #[test]
    fn agy_deploy_r1_undeploy_committed_before_cleanup_no_resurrection() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "A1");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let backup = work_root(&home).join("backup/und-x");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&target, &backup).unwrap();
        // 模拟事务已提交：部署记录删除、分配 disabled、日志 undeploy_committed
        dao::delete_deployment_tx(&conn, "skill-a").unwrap();
        conn.execute(
            "UPDATE extension_assignments SET enabled = 0, link_status = 'missing'
             WHERE extension_id = 'skill-a' AND agent_tool_id = 'antigravity'",
            [],
        )
        .unwrap();
        let plan = UndeployPlan {
            extension_id: "skill-a".into(),
            target: target.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            expected_digest: rec.deployed_digest.clone(),
            deployment: Some(rec),
            target_identity: fs_identity(&backup),
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "und-x".into(),
                extension_id: "skill-a".into(),
                phase: "undeploy_committed".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(!target.exists(), "已撤销技能不得复活");
        assert!(!backup.exists(), "已核实的备份应清理");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    /// B19：已提交撤销的备份清理中断后（原路径已隔离腾空），恢复应可继续且幂等。
    #[test]
    fn agy_deploy_b19_committed_cleanup_interrupted_does_not_block_recovery() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "A1");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let parent = work_root(&home).join("backup");
        let backup = parent.join("und-partial");
        std::fs::create_dir_all(&parent).unwrap();
        // 模拟已完成隔离重命名但删除隔离目录中断：原备份路径缺失，隔离目录残缺
        let trash = parent.join(".partial-quarantine");
        std::fs::create_dir_all(trash.join("references")).unwrap();
        std::fs::write(trash.join("SKILL.md"), "partial").unwrap();
        std::fs::remove_dir_all(&target).unwrap();
        dao::delete_deployment_tx(&conn, "skill-a").unwrap();
        conn.execute(
            "UPDATE extension_assignments SET enabled = 0, link_status = 'missing'
             WHERE extension_id = 'skill-a' AND agent_tool_id = 'antigravity'",
            [],
        )
        .unwrap();
        let plan = UndeployPlan {
            extension_id: "skill-a".into(),
            target: target.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            expected_digest: rec.deployed_digest.clone(),
            deployment: Some(rec),
            ..Default::default()
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "und-partial".into(),
                extension_id: "skill-a".into(),
                phase: "undeploy_committed".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
        assert!(trash.exists(), "无法确认归属的隔离残留应保留");
        // 重复恢复幂等
        recover_ops(&home, &conn).unwrap();
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    /// R1：连续执行两次恢复，第二次不产生额外变化。
    #[test]
    fn agy_deploy_r1_recovery_is_idempotent() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "A1");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let backup = work_root(&home).join("backup/op-idem");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&target, &backup).unwrap();
        let plan = UndeployPlan {
            extension_id: "skill-a".into(),
            target: target.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            expected_digest: rec.deployed_digest.clone(),
            deployment: Some(rec),
            target_identity: fs_identity(&backup),
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "und-idem".into(),
                extension_id: "skill-a".into(),
                phase: "undeploy_moved".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        let digest = package::digest_package(&target).unwrap();
        let entries_before: Vec<_> = std::fs::read_dir(&work_root(&home))
            .map(|r| r.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        recover_ops(&home, &conn).unwrap();
        assert_eq!(package::digest_package(&target).unwrap(), digest);
        let entries_after: Vec<_> = std::fs::read_dir(&work_root(&home))
            .map(|r| r.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        assert_eq!(entries_before, entries_after);
    }

    #[test]
    fn agy_deploy_rejects_bad_names_and_links() {
        let t = tempfile::tempdir().unwrap();
        assert!(safe_component("../x").is_err());
        assert!(safe_component("a/b").is_err());
        assert!(safe_component("CON").is_err());
        let conn = mem();
        let home = t.path().join("home");
        let src = make_src(t.path(), "A1");
        let r = deploy_skill_engine(&home, &conn, "skill-x", "../bad", Scope::Shared, &src);
        assert!(matches!(r, Err(DeployError::Invalid(_))));
    }

    #[test]
    fn agy_deploy_migration_persists_log_before_move_and_commits_scope() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_repo(&home, "pkg-a", "A1");
        deploy_skill_engine(&home, &conn, "skill-pkg-a", "pkg-a", Scope::Shared, &src).unwrap();
        migrate_skill_engine(&home, &conn, "skill-pkg-a", "pkg-a", Scope::CliOnly, &src).unwrap();
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        assert!(new_target.is_dir());
        assert!(!Scope::Shared.dir(&home).join("pkg-a").exists());
        let rec = dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        assert_eq!(rec.scope, "cliOnly");
        assert_eq!(rec.target_key, new_target.to_string_lossy());
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }
    #[test]
    fn agy_deploy_b20_1_migration_external_new_target_preserved_when_staging_exists() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src_old = make_src(t.path(), "A1");
        let src_new = make_src(t.path(), "A2");
        let old_digest = package::digest_package(&src_old).unwrap();
        let new_digest = package::digest_package(&src_new).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_old).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        let root = work_root(&home);
        let op_id = "mig-op";
        let staging = root.join("staging").join(op_id);
        let backup = root.join("backup").join(op_id);
        std::fs::create_dir_all(staging.parent().unwrap()).unwrap();
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        // 模拟：旧目标已移入备份；新包已复制到 staging；外部在同摘要位置创建了同名目录
        std::fs::rename(&old_target, &backup).unwrap();
        package::copy_package(&src_new, &staging).unwrap();
        std::fs::create_dir_all(new_target.parent().unwrap()).unwrap();
        package::copy_package(&src_new, &new_target).unwrap();
        // 给外部目录加一个可区分标记（摘要仍符合 new_digest）
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-a".into(),
            scope: "cliOnly".into(),
            target: new_target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(old_digest.clone()),
            new_digest: new_digest.clone(),
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            old_identity: fs_identity(&backup),
            new_identity: fs_identity(&staging),
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "old_moved".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(old_target.is_dir(), "旧作用域应恢复");
        assert_eq!(package::digest_package(&old_target).unwrap(), old_digest);
        assert!(new_target.is_dir(), "外部新作用域目录必须保留");
        assert_eq!(package::digest_package(&new_target).unwrap(), new_digest);
        assert!(!staging.exists());
        assert!(!backup.exists());
        let restored = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(restored.scope, "shared");
        assert_eq!(restored.revision, rec.revision);
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_m20_1_source_change_after_precheck_quarantines_staging() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src_old = make_src(t.path(), "A1");
        let src_new = make_src(t.path(), "A2");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_old).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let old_digest = package::digest_package(&target).unwrap();
        let hook_src = src_new.join("references/probe.txt");
        BEFORE_STAGE_COPY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::write(&hook_src, "A3").unwrap();
            }));
        });
        let err = deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_new)
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("source changed after digest precheck"),
            "{err}"
        );
        assert_eq!(
            package::digest_package(&target).unwrap(),
            old_digest,
            "原目标必须保持原版本"
        );
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(rec.deployed_digest, old_digest);
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_b21_1_external_preserved_recovery_reentry_safe() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src_old = make_src(t.path(), "A1");
        let src_new = make_src(t.path(), "A2");
        let old_digest = package::digest_package(&src_old).unwrap();
        let new_digest = package::digest_package(&src_new).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_old).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        let root = work_root(&home);
        let op_id = "mig-ext";
        let staging = root.join("staging").join(op_id);
        let backup = root.join("backup").join(op_id);
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&old_target, &backup).unwrap();
        std::fs::create_dir_all(new_target.parent().unwrap()).unwrap();
        package::copy_package(&src_new, &new_target).unwrap();
        // staging 已在第一次恢复中清理，日志仍为 external_preserved，旧目标尚未恢复
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-a".into(),
            scope: "cliOnly".into(),
            target: new_target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(old_digest.clone()),
            new_digest: new_digest.clone(),
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            old_identity: fs_identity(&backup),
            new_identity: None,
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "external_preserved".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(old_target.is_dir());
        assert_eq!(package::digest_package(&old_target).unwrap(), old_digest);
        assert!(new_target.is_dir(), "外部新目标必须保留");
        assert_eq!(package::digest_package(&new_target).unwrap(), new_digest);
        let restored = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(restored.scope, "shared");
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
        // 重复恢复幂等
        recover_ops(&home, &conn).unwrap();
        assert!(new_target.is_dir());
    }

    #[test]
    fn agy_deploy_m21_1_first_deploy_external_same_digest_log_closes() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "A1");
        let digest = package::digest_package(&src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let root = work_root(&home);
        let op_id = "dep-ext";
        let staging = root.join("staging").join(op_id);
        let backup = root.join("backup").join(op_id);
        std::fs::create_dir_all(staging.parent().unwrap()).unwrap();
        package::copy_package(&src, &staging).unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        package::copy_package(&src, &target).unwrap();
        let plan = RecoveryPlan {
            kind: "deploy".into(),
            extension_id: "skill-a".into(),
            scope: "shared".into(),
            target: target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: None,
            new_digest: digest.clone(),
            old_scope: None,
            old_target: None,
            old_source_digest: None,
            old_revision: None,
            revision: 1,
            old_identity: None,
            new_identity: fs_identity(&staging),
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "prepared".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(target.is_dir(), "外部同摘要目标保留");
        assert!(!staging.exists());
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
        recover_ops(&home, &conn).unwrap();
        assert!(target.is_dir());
    }

    #[test]
    fn agy_deploy_b22_1_closing_reentry_does_not_delete_external_same_digest_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src_old = make_src(t.path(), "A1");
        let src_new = make_src(t.path(), "A2");
        let old_digest = package::digest_package(&src_old).unwrap();
        let new_digest = package::digest_package(&src_new).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_old).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        let root = work_root(&home);
        let op_id = "mig-close";
        let staging = root.join("staging").join(op_id);
        let backup = root.join("backup").join(op_id);
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&old_target, &backup).unwrap();
        std::fs::create_dir_all(new_target.parent().unwrap()).unwrap();
        package::copy_package(&src_new, &new_target).unwrap();
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-a".into(),
            scope: "cliOnly".into(),
            target: new_target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(old_digest.clone()),
            new_digest: new_digest.clone(),
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            old_identity: fs_identity(&backup),
            new_identity: None,
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "rollback_closing".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(old_target.is_dir());
        assert_eq!(package::digest_package(&old_target).unwrap(), old_digest);
        assert!(new_target.is_dir(), "收尾重入不得移动或删除外部同摘要目标");
        assert_eq!(package::digest_package(&new_target).unwrap(), new_digest);
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_m22_1_closing_ignores_unreadable_external_new_target_type() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src_old = make_src(t.path(), "A1");
        let src_new = make_src(t.path(), "A2");
        let old_digest = package::digest_package(&src_old).unwrap();
        let new_digest = package::digest_package(&src_new).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_old).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        let root = work_root(&home);
        let op_id = "mig-ext-file";
        let staging = root.join("staging").join(op_id);
        let backup = root.join("backup").join(op_id);
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&old_target, &backup).unwrap();
        std::fs::create_dir_all(new_target.parent().unwrap()).unwrap();
        // 外部把新目标位置换成普通文件，收尾阶段不得读取其内容并应保留该文件
        std::fs::write(&new_target, b"external-file").unwrap();
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-a".into(),
            scope: "cliOnly".into(),
            target: new_target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(old_digest.clone()),
            new_digest,
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            old_identity: fs_identity(&backup),
            new_identity: None,
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "external_preserved".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(old_target.is_dir());
        assert_eq!(package::digest_package(&old_target).unwrap(), old_digest);
        assert_eq!(std::fs::read(&new_target).unwrap(), b"external-file");
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_b23_2_target_and_backup_both_present_rejected() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src_old = make_src(t.path(), "A1");
        let src_new = make_src(t.path(), "A2");
        let old_digest = package::digest_package(&src_old).unwrap();
        let new_digest = package::digest_package(&src_new).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_old).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        let root = work_root(&home);
        let op_id = "mig-ambig";
        let staging = root.join("staging").join(op_id);
        let backup = root.join("backup").join(op_id);
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        package::copy_package(&old_target, &backup).unwrap();
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-a".into(),
            scope: "cliOnly".into(),
            target: new_target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(old_digest.clone()),
            new_digest,
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            old_identity: fs_identity(&old_target),
            new_identity: None,
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "rollback_closing".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        let err = recover_ops(&home, &conn).unwrap_err();
        assert!(err.to_string().contains("both present"), "{err}");
        assert!(old_target.is_dir() && backup.is_dir());
        assert_eq!(package::digest_package(&old_target).unwrap(), old_digest);
        assert_eq!(package::digest_package(&backup).unwrap(), old_digest);
        assert_eq!(dao::list_operations_conn(&conn).unwrap().len(), 1);
    }

    #[test]
    fn agy_deploy_m23_1_staging_present_preserves_arbitrary_external_new_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src_old = make_src(t.path(), "A1");
        let src_new = make_src(t.path(), "A2");
        let old_digest = package::digest_package(&src_old).unwrap();
        let new_digest = package::digest_package(&src_new).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_old).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        let root = work_root(&home);
        let op_id = "mig-staging-first";
        let staging = root.join("staging").join(op_id);
        let backup = root.join("backup").join(op_id);
        std::fs::create_dir_all(staging.parent().unwrap()).unwrap();
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        package::copy_package(&src_new, &staging).unwrap();
        std::fs::rename(&old_target, &backup).unwrap();
        std::fs::create_dir_all(new_target.parent().unwrap()).unwrap();
        std::fs::write(&new_target, b"external-file").unwrap();
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-a".into(),
            scope: "cliOnly".into(),
            target: new_target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(old_digest.clone()),
            new_digest,
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            old_identity: fs_identity(&backup),
            new_identity: fs_identity(&staging),
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "old_moved".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(old_target.is_dir());
        assert_eq!(package::digest_package(&old_target).unwrap(), old_digest);
        assert_eq!(std::fs::read(&new_target).unwrap(), b"external-file");
        assert!(!staging.exists());
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_m24_1_preparing_stage_preserves_external_new_target_file() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src_old = make_src(t.path(), "A1");
        let src_new = make_src(t.path(), "A2");
        let old_digest = package::digest_package(&src_old).unwrap();
        let new_digest = package::digest_package(&src_new).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_old).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        let root = work_root(&home);
        let op_id = "mig-prep-ext";
        let staging = root.join("staging").join(op_id);
        let backup = root.join("backup").join(op_id);
        std::fs::create_dir_all(staging.parent().unwrap()).unwrap();
        package::copy_package(&src_new, &staging).unwrap();
        std::fs::create_dir_all(new_target.parent().unwrap()).unwrap();
        std::fs::write(&new_target, b"external-in-preparing").unwrap();
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-a".into(),
            scope: "cliOnly".into(),
            target: new_target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(old_digest.clone()),
            new_digest,
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            old_identity: fs_identity(&old_target),
            new_identity: fs_identity(&staging),
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "preparing_stage".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert_eq!(
            std::fs::read(&new_target).unwrap(),
            b"external-in-preparing"
        );
        assert_eq!(package::digest_package(&old_target).unwrap(), old_digest);
        assert!(!staging.exists());
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn agy_deploy_m24_2_closing_preserves_external_new_target_symlink() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src_old = make_src(t.path(), "A1");
        let src_new = make_src(t.path(), "A2");
        let old_digest = package::digest_package(&src_old).unwrap();
        let new_digest = package::digest_package(&src_new).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_old).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        let root = work_root(&home);
        let op_id = "mig-link";
        let staging = root.join("staging").join(op_id);
        let backup = root.join("backup").join(op_id);
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&old_target, &backup).unwrap();
        std::fs::create_dir_all(new_target.parent().unwrap()).unwrap();
        let outside = t.path().join("outside-target");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, &new_target).unwrap();
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-a".into(),
            scope: "cliOnly".into(),
            target: new_target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(old_digest.clone()),
            new_digest,
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            old_identity: fs_identity(&backup),
            new_identity: None,
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "rollback_closing".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(old_target.is_dir());
        assert_eq!(package::digest_package(&old_target).unwrap(), old_digest);
        assert!(std::fs::symlink_metadata(&new_target)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(outside.is_dir());
    }

    #[test]
    fn agy_deploy_b25_1_migrate_prepared_without_staging_preserves_external_new_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src_old = make_src(t.path(), "A1");
        let src_new = make_src(t.path(), "A2");
        let old_digest = package::digest_package(&src_old).unwrap();
        let new_digest = package::digest_package(&src_new).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src_old).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let new_target = Scope::CliOnly.dir(&home).join("pkg-a");
        let root = work_root(&home);
        let op_id = "mig-prep-no-stage";
        let staging = root.join("staging").join(op_id);
        let backup = root.join("backup").join(op_id);
        // staging 已丢失，新目标由外部放置同摘要目录；阶段 migrate_prepared 证明尚未放置
        std::fs::create_dir_all(new_target.parent().unwrap()).unwrap();
        package::copy_package(&src_new, &new_target).unwrap();
        let plan = RecoveryPlan {
            kind: "migrate".into(),
            extension_id: "skill-a".into(),
            scope: "cliOnly".into(),
            target: new_target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: Some(old_digest.clone()),
            new_digest: new_digest.clone(),
            old_scope: Some("shared".into()),
            old_target: Some(old_target.to_string_lossy().to_string()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            old_identity: fs_identity(&old_target),
            new_identity: None,
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "migrate_prepared".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(old_target.is_dir());
        assert_eq!(package::digest_package(&old_target).unwrap(), old_digest);
        assert!(new_target.is_dir(), "外部同摘要新目标必须保留");
        assert_eq!(package::digest_package(&new_target).unwrap(), new_digest);
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn agy_deploy_m25_1_undeploy_committed_ignores_target_symlink() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "A1");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let backup = work_root(&home).join("backup/und-link");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&target, &backup).unwrap();
        let outside = t.path().join("outside-und");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, &target).unwrap();
        dao::delete_deployment_tx(&conn, "skill-a").unwrap();
        conn.execute(
            "UPDATE extension_assignments SET enabled = 0, link_status = 'missing'
             WHERE extension_id = 'skill-a' AND agent_tool_id = 'antigravity'",
            [],
        )
        .unwrap();
        let plan = UndeployPlan {
            extension_id: "skill-a".into(),
            target: target.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            expected_digest: rec.deployed_digest.clone(),
            deployment: Some(rec),
            target_identity: fs_identity(&backup),
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "und-link".into(),
                extension_id: "skill-a".into(),
                phase: "undeploy_committed".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        recover_ops(&home, &conn).unwrap();
        assert!(!backup.exists());
        assert!(std::fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(outside.is_dir());
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn agy_deploy_m25_2_unsafe_work_dir_symlink_aborts_before_mutation() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "A1");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let outside = t.path().join("outside-backup");
        std::fs::create_dir_all(&outside).unwrap();
        let root = work_root(&home);
        std::fs::create_dir_all(&root).unwrap();
        symlink(&outside, root.join("backup")).unwrap();
        let err = undeploy_skill(&home, &conn, "skill-a").unwrap_err();
        assert!(
            err.to_string().contains("managed work path unsafe"),
            "{err}"
        );
        assert!(target.is_dir(), "原目标不得移动");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[test]
    fn agy_deploy_b26_1_prepared_update_does_not_claim_external_new_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src1 = make_src(t.path(), "A1");
        let src2 = make_src(t.path(), "A2");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src1).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let root = work_root(&home);
        let op_id = "dep-prepared-update";
        let staging = root.join("staging").join(&op_id);
        let backup = root.join("backup").join(&op_id);
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::create_dir_all(staging.parent().unwrap()).unwrap();
        // 旧目标已移入备份；staging 缺失；外部在同路径放入同新摘要目录；日志仍为 prepared
        std::fs::rename(&target, &backup).unwrap();
        package::copy_package(&src2, &target).unwrap();
        let new_digest = package::digest_package(&src2).unwrap();
        let plan = RecoveryPlan {
            kind: "deploy".into(),
            extension_id: "skill-a".into(),
            scope: "shared".into(),
            target: target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: true,
            old_digest: Some(rec.deployed_digest.clone()),
            new_digest: new_digest.clone(),
            old_scope: Some(rec.scope.clone()),
            old_target: Some(rec.target_key.clone()),
            old_source_digest: Some(rec.source_digest.clone()),
            old_revision: Some(rec.revision),
            revision: rec.revision + 1,
            ..Default::default()
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: op_id.into(),
                extension_id: "skill-a".into(),
                phase: "prepared".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        let err = recover_ops(&home, &conn).unwrap_err();
        assert!(err.to_string().contains("external content"), "{err}");
        assert!(target.is_dir(), "外部同摘要目标不得被移走或删除");
        assert_eq!(package::digest_package(&target).unwrap(), new_digest);
        assert!(backup.is_dir());
        assert_eq!(
            package::digest_package(&backup).unwrap(),
            rec.deployed_digest
        );
        assert_eq!(dao::list_operations_conn(&conn).unwrap().len(), 1);
    }

    #[test]
    fn agy_deploy_b32_1_missing_prestate_undeploy_rejects_reappeared_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "A1");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        std::fs::remove_dir_all(&target).unwrap();
        package::copy_package(&src, &target).unwrap();
        let err = undeploy_skill_with_missing_prestate(&home, &conn, "skill-a").unwrap_err();
        assert!(err.to_string().contains("reappeared"), "{err}");
        assert!(target.is_dir(), "重新出现的外部目标必须保留");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_b32_1_reappear_before_missing_prestate_commit_rolls_back() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "C1");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        std::fs::remove_dir_all(&target).unwrap();
        let t_for_hook = target.clone();
        let src_for_hook = src.clone();
        BEFORE_MISSING_PRESTATE_COMMIT_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                package::copy_package(&src_for_hook, &t_for_hook).unwrap();
            }));
        });
        let err = undeploy_skill_with_missing_prestate(&home, &conn, "skill-a").unwrap_err();
        assert!(err.to_string().contains("reappeared"), "{err}");
        assert!(target.is_dir(), "外部重新出现的目标必须保留");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert_eq!(
            dao::list_deployments_conn(&conn).unwrap().len(),
            1,
            "事务必须回滚"
        );
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
        // 外部占位移除后重试幂等收尾
        std::fs::remove_dir_all(&target).unwrap();
        undeploy_skill_with_missing_prestate(&home, &conn, "skill-a").unwrap();
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
    }

    #[cfg(windows)]
    #[test]
    fn agy_deploy_windows_identity_uses_file_id_and_survives_rename() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        std::fs::create_dir_all(&a).unwrap();
        let id_a = fs_identity(&a).expect("windows dir identity");
        assert!(id_a.starts_with("v2:win:vol:"), "{id_a}");
        let moved = t.path().join("moved");
        std::fs::rename(&a, &moved).unwrap();
        assert_eq!(fs_identity(&moved).as_deref(), Some(id_a.as_str()));
        let b = t.path().join("b");
        std::fs::create_dir_all(&b).unwrap();
        let id_b = fs_identity(&b).expect("windows dir identity");
        assert_ne!(id_a, id_b, "不同目录文件 ID 必须不同");
    }

    fn replace_with_same_digest_external(src: &Path, target: &Path, keep: &Path) {
        std::fs::rename(target, keep).unwrap();
        package::copy_package(src, target).unwrap();
        if let (Some(a), Some(b)) = (fs_identity(keep), fs_identity(target)) {
            assert_ne!(a, b, "测试夹具必须构造不同身份目录");
        }
    }

    #[test]
    fn agy_deploy_b3_undeploy_rejects_same_digest_external_replacement() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "D1");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let keep = Scope::Shared.dir(&home).join("pkg-a-keep");
        replace_with_same_digest_external(&src, &target, &keep);
        let err = undeploy_skill(&home, &conn, "skill-a").unwrap_err();
        assert!(err.to_string().contains("identity"), "{err}");
        assert!(target.is_dir() && keep.is_dir());
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_b3_update_rejects_same_digest_external_replacement() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "D1");
        let repo = home.join(".tuvis/skills/pkg-a");
        std::fs::create_dir_all(repo.parent().unwrap()).unwrap();
        package::copy_package(&src, &repo).unwrap();
        let digest1 = package::digest_package(&repo).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &repo).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let keep = Scope::Shared.dir(&home).join("pkg-a-keep");
        replace_with_same_digest_external(&repo, &target, &keep);
        std::fs::write(repo.join("references/probe.txt"), "D2").unwrap();
        let new_digest = package::digest_package(&repo).unwrap();
        assert_ne!(digest1, new_digest);
        let err = deploy_skill_engine_expected(
            &home,
            &conn,
            "skill-a",
            "pkg-a",
            Scope::Shared,
            &repo,
            &new_digest,
        )
        .unwrap_err();
        assert!(err.to_string().contains("identity"), "{err}");
        assert!(target.is_dir() && keep.is_dir());
        assert_eq!(package::digest_package(&target).unwrap(), digest1);
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(rec.deployed_digest, digest1);
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_b3_migrate_rejects_same_digest_external_old_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "D1");
        let repo = home.join(".tuvis/skills/pkg-a");
        std::fs::create_dir_all(repo.parent().unwrap()).unwrap();
        package::copy_package(&src, &repo).unwrap();
        let digest = package::digest_package(&repo).unwrap();
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &repo).unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-a");
        let keep = Scope::Shared.dir(&home).join("pkg-a-keep");
        replace_with_same_digest_external(&repo, &old_target, &keep);
        let err = migrate_skill_engine_expected(
            &home,
            &conn,
            "skill-a",
            "pkg-a",
            Scope::CliOnly,
            &repo,
            &digest,
        )
        .unwrap_err();
        assert!(err.to_string().contains("identity"), "{err}");
        assert!(old_target.is_dir());
        assert!(!Scope::CliOnly.dir(&home).join("pkg-a").exists());
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(rec.scope, "shared");
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_b3_missing_persisted_identity_refuses_destructive_undeploy() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "D1");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        conn.execute(
            "DELETE FROM antigravity_deployment_identities WHERE extension_id = 'skill-a'",
            [],
        )
        .unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let err = undeploy_skill(&home, &conn, "skill-a").unwrap_err();
        assert!(err.to_string().contains("identity"), "{err}");
        assert!(target.is_dir());
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
    }

    #[test]
    fn agy_deploy_b1_normal_undeploy_reappear_after_missing_detection_preserves() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "R1");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        std::fs::remove_dir_all(&target).unwrap();
        let hook_target = target.clone();
        let hook_src = src.clone();
        BEFORE_MISSING_PRESTATE_COMMIT_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                package::copy_package(&hook_src, &hook_target).unwrap();
            }));
        });
        let err = undeploy_skill(&home, &conn, "skill-a").unwrap_err();
        assert!(err.to_string().contains("reappeared"), "{err}");
        assert!(target.is_dir(), "缺失判定后重现的外部目录必须保留");
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap();
        assert!(rec.is_some(), "账本事务必须回滚");
        let (enabled, _): (i64, String) = conn
            .query_row(
                "SELECT enabled, link_status FROM extension_assignments
                 WHERE extension_id = 'skill-a' AND agent_tool_id = 'antigravity'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(enabled, 1);
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_f1_undeploy_committed_preserves_same_digest_replaced_backup() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "F1A");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let orig_id = dao::get_deployment_identity_conn(&conn, "skill-a").unwrap();
        assert!(orig_id.is_some());
        let backup = work_root(&home).join("backup/f1-und-committed");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        // 用同摘要但不同目录身份的外部副本替换 backup
        package::copy_package(&target, &backup).unwrap();
        assert_ne!(fs_identity(&backup), orig_id);
        std::fs::remove_dir_all(&target).unwrap();
        dao::delete_deployment_tx(&conn, "skill-a").unwrap();
        let plan = UndeployPlan {
            extension_id: "skill-a".into(),
            target: target.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            expected_digest: rec.deployed_digest.clone(),
            deployment: Some(rec),
            ..Default::default()
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "f1-und-committed".into(),
                extension_id: "skill-a".into(),
                phase: "undeploy_committed".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        let err = recover_ops(&home, &conn).unwrap_err();
        assert!(matches!(err, DeployError::Conflict(_)), "{err}");
        assert!(backup.is_dir(), "同摘要异身份的 backup 必须保留");
        assert!(!dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_f1_undeploy_uncommitted_rejects_same_digest_external_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "F1B");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let backup = work_root(&home).join("backup/f1-und-moved");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&target, &backup).unwrap();
        // 在原 target 槽位放入同摘要外部副本
        package::copy_package(&src, &target).unwrap();
        let plan = UndeployPlan {
            extension_id: "skill-a".into(),
            target: target.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            expected_digest: rec.deployed_digest.clone(),
            deployment: Some(rec),
            ..Default::default()
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "f1-und-moved".into(),
                extension_id: "skill-a".into(),
                phase: "undeploy_moved".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        let err = recover_ops(&home, &conn).unwrap_err();
        assert!(matches!(err, DeployError::Conflict(_)), "{err}");
        assert!(target.is_dir(), "同摘要外部占位的 target 必须保留");
        assert!(backup.is_dir(), "真实备份必须保留");
        assert!(!dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_deploy_f1_closing_rejects_same_digest_external_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src1 = make_src(t.path(), "F1C1");
        let src2 = make_src(t.path(), "F1C2");
        deploy_skill_engine(&home, &conn, "skill-a", "pkg-a", Scope::Shared, &src1).unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-a");
        let old_digest = package::digest_package(&src1).unwrap();
        let new_digest = package::digest_package(&src2).unwrap();
        let staging = work_root(&home).join("staging/f1-close");
        let backup = work_root(&home).join("backup/f1-close");
        package::copy_package(&src2, &staging).unwrap();
        // 外部用同摘要副本替换 target
        std::fs::remove_dir_all(&target).unwrap();
        package::copy_package(&src1, &target).unwrap();
        let plan = RecoveryPlan {
            kind: "deploy".into(),
            extension_id: "skill-a".into(),
            scope: "shared".into(),
            target: target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: true,
            old_digest: Some(old_digest),
            new_digest,
            old_scope: Some("shared".into()),
            old_target: Some(target.to_string_lossy().to_string()),
            old_source_digest: None,
            old_revision: Some(1),
            revision: 2,
            ..Default::default()
        };
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "f1-close".into(),
                extension_id: "skill-a".into(),
                phase: "rollback_closing".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        let err = recover_ops(&home, &conn).unwrap_err();
        assert!(matches!(err, DeployError::Conflict(_)), "{err}");
        assert!(target.is_dir(), "同摘要外部 target 必须保留");
        assert!(staging.is_dir(), "缺失身份的 staging 不得被删除");
        assert!(!dao::list_operations_conn(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_r3_g01_first_deploy_rejects_swapped_same_digest_staging() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "G01A");
        let keep_a = t.path().join("keep-a");
        let src_clone = src.clone();
        let keep_a_clone = keep_a.clone();
        set_before_place_hook_for_test(move |staging| {
            let id_a = fs_identity(staging).unwrap();
            let dig_a = package::digest_package(staging).unwrap();
            std::fs::rename(staging, &keep_a_clone).unwrap();
            package::copy_package(&src_clone, staging).unwrap();
            let id_b = fs_identity(staging).unwrap();
            let dig_b = package::digest_package(staging).unwrap();
            assert_eq!(dig_a, dig_b);
            assert_ne!(id_a, id_b);
        });
        let err = deploy_skill_engine(
            &home,
            &conn,
            "skill-g01-first",
            "pkg-g01",
            Scope::Shared,
            &src,
        )
        .unwrap_err();
        assert!(matches!(err, DeployError::Conflict(_)), "{err}");
        assert!(dao::get_deployment_conn(&conn, "skill-g01-first")
            .unwrap()
            .is_none());
        let target = Scope::Shared.dir(&home).join("pkg-g01");
        assert!(!target.exists(), "swapped B must not be placed into target");
        // 连续两次恢复不得误删 B 或生成部署
        let _ = recover_ops(&home, &conn);
        let _ = recover_ops(&home, &conn);
        assert!(dao::get_deployment_conn(&conn, "skill-g01-first")
            .unwrap()
            .is_none());
        assert!(!target.exists());
    }

    #[test]
    fn agy_r3_g01_update_rejects_swapped_same_digest_staging_and_restores_old() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src1 = make_src(t.path(), "G01U1");
        let src2 = make_src(t.path(), "G01U2");
        deploy_skill_engine(
            &home,
            &conn,
            "skill-g01-upd",
            "pkg-g01-u",
            Scope::Shared,
            &src1,
        )
        .unwrap();
        let old_rec = dao::get_deployment_conn(&conn, "skill-g01-upd")
            .unwrap()
            .unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-g01-u");
        let old_id = fs_identity(&target).unwrap();

        let keep_a = t.path().join("keep-u-a");
        let src2_clone = src2.clone();
        let keep_a_clone = keep_a.clone();
        let b_id_cell = std::rc::Rc::new(std::cell::RefCell::new(None));
        let b_id_cell_hook = b_id_cell.clone();
        let staging_path_cell = std::rc::Rc::new(std::cell::RefCell::new(None));
        let staging_path_hook = staging_path_cell.clone();
        set_before_place_hook_for_test(move |staging| {
            let id_a = fs_identity(staging).unwrap();
            let dig_a = package::digest_package(staging).unwrap();
            std::fs::rename(staging, &keep_a_clone).unwrap();
            package::copy_package(&src2_clone, staging).unwrap();
            let id_b = fs_identity(staging).unwrap();
            let dig_b = package::digest_package(staging).unwrap();
            assert_eq!(dig_a, dig_b);
            assert_ne!(id_a, id_b);
            *b_id_cell_hook.borrow_mut() = Some(id_b);
            *staging_path_hook.borrow_mut() = Some(staging.to_path_buf());
        });

        let err = deploy_skill_engine(
            &home,
            &conn,
            "skill-g01-upd",
            "pkg-g01-u",
            Scope::Shared,
            &src2,
        )
        .unwrap_err();
        assert!(matches!(err, DeployError::Conflict(_)), "{err}");
        let rec_after = dao::get_deployment_conn(&conn, "skill-g01-upd")
            .unwrap()
            .unwrap();
        assert_eq!(rec_after.deployed_digest, old_rec.deployed_digest);
        assert_eq!(fs_identity(&target).as_deref(), Some(old_id.as_str()));
        let staging_path = staging_path_cell.borrow().clone().unwrap();
        assert!(staging_path.is_dir(), "swapped B must be preserved");
        assert_eq!(fs_identity(&staging_path), *b_id_cell.borrow());
        // 连续两次恢复后旧目标仍在且 B 仍不被误删
        let _ = recover_ops(&home, &conn);
        let _ = recover_ops(&home, &conn);
        assert_eq!(fs_identity(&target).as_deref(), Some(old_id.as_str()));
        assert!(
            staging_path.is_dir(),
            "swapped B must remain preserved after recovery"
        );
    }

    #[test]
    fn agy_r3_g01_migrate_rejects_swapped_same_digest_staging_and_restores_old() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "G01M");
        deploy_skill_engine(
            &home,
            &conn,
            "skill-g01-mig",
            "pkg-g01-m",
            Scope::Shared,
            &src,
        )
        .unwrap();
        let old_target = Scope::Shared.dir(&home).join("pkg-g01-m");
        let new_target = Scope::CliOnly.dir(&home).join("pkg-g01-m");
        let old_id = fs_identity(&old_target).unwrap();

        let keep_a = t.path().join("keep-m-a");
        let src_clone = src.clone();
        let keep_a_clone = keep_a.clone();
        let staging_path_cell = std::rc::Rc::new(std::cell::RefCell::new(None));
        let staging_path_hook = staging_path_cell.clone();
        set_before_place_hook_for_test(move |staging| {
            let id_a = fs_identity(staging).unwrap();
            let dig_a = package::digest_package(staging).unwrap();
            std::fs::rename(staging, &keep_a_clone).unwrap();
            package::copy_package(&src_clone, staging).unwrap();
            let id_b = fs_identity(staging).unwrap();
            let dig_b = package::digest_package(staging).unwrap();
            assert_eq!(dig_a, dig_b);
            assert_ne!(id_a, id_b);
            *staging_path_hook.borrow_mut() = Some(staging.to_path_buf());
        });

        let err = migrate_skill_engine(
            &home,
            &conn,
            "skill-g01-mig",
            "pkg-g01-m",
            Scope::CliOnly,
            &src,
        )
        .unwrap_err();
        assert!(matches!(err, DeployError::Conflict(_)), "{err}");
        let rec_after = dao::get_deployment_conn(&conn, "skill-g01-mig")
            .unwrap()
            .unwrap();
        assert_eq!(rec_after.scope, "shared");
        assert!(
            !new_target.exists(),
            "swapped B must not be placed into new_target"
        );
        assert_eq!(fs_identity(&old_target).as_deref(), Some(old_id.as_str()));
        let staging_path = staging_path_cell.borrow().clone().unwrap();
        assert!(staging_path.is_dir(), "swapped B must be preserved");
        let _ = recover_ops(&home, &conn);
        let _ = recover_ops(&home, &conn);
        assert_eq!(fs_identity(&old_target).as_deref(), Some(old_id.as_str()));
        assert!(!new_target.exists());
        assert!(staging_path.is_dir());
    }

    #[test]
    fn agy_r3_g02_inplace_modify_after_quarantine_preserves_same_id_dir_across_two_recoveries() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "G02A");
        deploy_skill_engine(&home, &conn, "skill-g02", "pkg-g02", Scope::Shared, &src).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-g02")
            .unwrap()
            .unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-g02");
        let target_id = fs_identity(&target).unwrap();
        let backup = work_root(&home).join("backup/g02-und");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&target, &backup).unwrap();

        let plan = UndeployPlan {
            extension_id: "skill-g02".into(),
            target: target.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            expected_digest: rec.deployed_digest.clone(),
            target_identity: Some(target_id.clone()),
            deployment: Some(rec),
        };
        dao::delete_deployment_tx(&conn, "skill-g02").unwrap();
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "g02-und".into(),
                extension_id: "skill-g02".into(),
                phase: "undeploy_committed".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );

        let trash_cell = std::rc::Rc::new(std::cell::RefCell::new(None::<PathBuf>));
        let trash_hook = trash_cell.clone();
        set_after_quarantine_move_hook_for_test(move |orig, trash| {
            let id_before = fs_identity(trash).unwrap();
            let dig_before = package::digest_package(trash).unwrap();
            // 原地修改附属文件，保持目录 ID 不变而摘要变化
            std::fs::write(trash.join("references/probe.txt"), "EXTERNAL_UNIQUE_EDIT").unwrap();
            let id_after = fs_identity(trash).unwrap();
            let dig_after = package::digest_package(trash).unwrap();
            assert_eq!(
                id_before, id_after,
                "directory identity must remain unchanged"
            );
            assert_ne!(dig_before, dig_after, "content digest must change");
            // 原槽位被新内容占用
            std::fs::create_dir_all(orig).unwrap();
            std::fs::write(orig.join("keep.txt"), "reoccupied").unwrap();
            *trash_hook.borrow_mut() = Some(trash.to_path_buf());
        });

        let err1 = recover_ops(&home, &conn).unwrap_err();
        assert!(matches!(err1, DeployError::Conflict(_)), "{err1}");
        let trash_path = trash_cell.borrow().clone().unwrap();
        assert!(
            trash_path.is_dir(),
            "modified quarantine residue must be preserved"
        );
        assert_eq!(
            std::fs::read_to_string(trash_path.join("references/probe.txt")).unwrap(),
            "EXTERNAL_UNIQUE_EDIT"
        );
        assert_eq!(
            std::fs::read_to_string(backup.join("keep.txt")).unwrap(),
            "reoccupied"
        );
        assert!(dao::get_deployment_conn(&conn, "skill-g02")
            .unwrap()
            .is_none());

        // 连续两次恢复不得因原槽位为空/被占就把冲突当作成功
        let err2 = recover_ops(&home, &conn).unwrap_err();
        assert!(
            matches!(err2, DeployError::Conflict(_)),
            "2nd recovery: {err2}"
        );
        let err3 = recover_ops(&home, &conn).unwrap_err();
        assert!(
            matches!(err3, DeployError::Conflict(_)),
            "3rd recovery: {err3}"
        );
        assert!(trash_path.is_dir());
        assert_eq!(
            std::fs::read_to_string(trash_path.join("references/probe.txt")).unwrap(),
            "EXTERNAL_UNIQUE_EDIT"
        );
        assert!(dao::get_deployment_conn(&conn, "skill-g02")
            .unwrap()
            .is_none());
        assert!(
            !target.exists(),
            "committed undeploy must never resurrect old skill"
        );
    }

    #[test]
    fn agy_r3_g02_replaced_quarantine_dir_preserved_across_recoveries() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "G02B");
        deploy_skill_engine(&home, &conn, "skill-g02b", "pkg-g02b", Scope::Shared, &src).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-g02b")
            .unwrap()
            .unwrap();
        let target = Scope::Shared.dir(&home).join("pkg-g02b");
        let target_id = fs_identity(&target).unwrap();
        let backup = work_root(&home).join("backup/g02b-und");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::rename(&target, &backup).unwrap();

        let plan = UndeployPlan {
            extension_id: "skill-g02b".into(),
            target: target.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            expected_digest: rec.deployed_digest.clone(),
            target_identity: Some(target_id),
            deployment: Some(rec),
        };
        dao::delete_deployment_tx(&conn, "skill-g02b").unwrap();
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "g02b-und".into(),
                extension_id: "skill-g02b".into(),
                phase: "undeploy_committed".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );

        let trash_cell = std::rc::Rc::new(std::cell::RefCell::new(None::<PathBuf>));
        let trash_hook = trash_cell.clone();
        let src_clone = src.clone();
        let keep_old = t.path().join("keep-old-trash");
        set_after_quarantine_move_hook_for_test(move |_orig, trash| {
            std::fs::rename(trash, &keep_old).unwrap();
            package::copy_package(&src_clone, trash).unwrap();
            *trash_hook.borrow_mut() = Some(trash.to_path_buf());
        });

        let err1 = recover_ops(&home, &conn).unwrap_err();
        assert!(matches!(err1, DeployError::Conflict(_)), "{err1}");
        let trash_path = trash_cell.borrow().clone().unwrap();
        assert!(trash_path.is_dir());
        let err2 = recover_ops(&home, &conn).unwrap_err();
        assert!(matches!(err2, DeployError::Conflict(_)), "{err2}");
        assert!(trash_path.is_dir());
    }

    #[test]
    fn agy_r4_h04_rejects_plan_op_disk_identity_mismatch_and_missing_or_legacy_id() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem();
        let src = make_src(t.path(), "H04");
        let digest = package::digest_package(&src).unwrap();

        // 1) 计划身份 A、操作表 B、磁盘 B（摘要相同）连续两次恢复均拒绝且保留 B
        let dir_a = t.path().join("dir-a");
        package::copy_package(&src, &dir_a).unwrap();
        let id_a = fs_identity(&dir_a).unwrap();

        let target = Scope::Shared.dir(&home).join("pkg-h04");
        package::copy_package(&src, &target).unwrap();
        let id_b = fs_identity(&target).unwrap();
        assert_ne!(id_a, id_b);

        let staging = work_root(&home).join("staging/h04-conflict");
        let backup = work_root(&home).join("backup/h04-conflict");
        let plan = RecoveryPlan {
            kind: "deploy".into(),
            extension_id: "skill-h04".into(),
            scope: "shared".into(),
            target: target.to_string_lossy().to_string(),
            staging: staging.to_string_lossy().to_string(),
            backup: backup.to_string_lossy().to_string(),
            target_existed: false,
            old_digest: None,
            new_digest: digest.clone(),
            old_scope: None,
            old_target: None,
            old_source_digest: None,
            old_revision: None,
            revision: 1,
            old_identity: None,
            new_identity: Some(id_a),
        };
        dao::set_operation_identity_conn(&conn, "skill-h04", &id_b).unwrap();
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "h04-conflict".into(),
                extension_id: "skill-h04".into(),
                phase: "new_placed".into(),
                recovery_json: serde_json::to_string(&plan).unwrap(),
            },
        );
        let err1 = recover_ops(&home, &conn).unwrap_err();
        assert!(matches!(err1, DeployError::Conflict(_)), "{err1}");
        let err2 = recover_ops(&home, &conn).unwrap_err();
        assert!(matches!(err2, DeployError::Conflict(_)), "{err2}");
        assert_eq!(fs_identity(&target).as_deref(), Some(id_b.as_str()));
        assert!(dao::get_deployment_conn(&conn, "skill-h04")
            .unwrap()
            .is_none());

        // 2) 缺身份与旧格式身份均拒绝
        let mut plan_none = plan.clone();
        plan_none.new_identity = None;
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "h04-none".into(),
                extension_id: "skill-h04".into(),
                phase: "new_placed".into(),
                recovery_json: serde_json::to_string(&plan_none).unwrap(),
            },
        );
        assert!(matches!(
            recover_ops(&home, &conn),
            Err(DeployError::Conflict(_))
        ));

        let mut plan_legacy = plan;
        plan_legacy.new_identity = Some("legacy:123".into());
        insert_op(
            &conn,
            &dao::OperationRecord {
                op_id: "h04-legacy".into(),
                extension_id: "skill-h04".into(),
                phase: "new_placed".into(),
                recovery_json: serde_json::to_string(&plan_legacy).unwrap(),
            },
        );
        assert!(matches!(
            recover_ops(&home, &conn),
            Err(DeployError::Conflict(_))
        ));
    }
}
