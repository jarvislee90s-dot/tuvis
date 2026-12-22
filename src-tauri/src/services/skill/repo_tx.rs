//! 共享 Skill 仓库事务性安装/安全替换服务（H01/H02）：
//! 统一普通安装、Manifest 安装与批量导入的预检、同卷排他暂存、备份恢复与提交后同步。

use crate::database::{self, dao::antigravity as dao, ExtensionRecord};
use crate::linker;
use crate::services::manifest::{store, Manifest};
use crate::services::resource::antigravity::{actions, deploy, package};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct RepoSkillInstallOutcome {
    pub extension_id: String,
    pub changed: bool,
    pub sync_report: actions::SyncReport,
    pub cleanup_warning: Option<String>,
}

pub struct RepoSkillInstallArgs<'a> {
    pub source_dir: &'a Path,
    pub rel_name: &'a str,
    pub overwrite: bool,
    pub manifest: Option<(&'a Path, &'a Manifest)>,
    pub ext: ExtensionRecord,
    pub sync_if_changed: bool,
}

#[derive(Debug, Clone)]
struct TargetSnapshot {
    exists: bool,
    digest: Option<String>,
    identity: Option<String>,
}

fn validate_source_for_repo(home: &Path, source: &Path, rel_name: &str) -> Result<PathBuf, String> {
    if rel_name.is_empty() || rel_name.contains("..") || rel_name.contains('\\') {
        return Err("LINKER_NAME_INVALID: Skill 名称包含非法字符".to_string());
    }
    let canonical = source
        .canonicalize()
        .map_err(|e| format!("LINKER_RESOLVE_FAIL: 路径解析失败: {e}"))?;
    let sensitive_paths = [
        ".ssh",
        ".gnupg",
        ".aws",
        ".kube",
        ".netrc",
        ".npmrc",
        ".docker",
        ".config/gcloud",
        ".config/gh",
    ];
    for sensitive in &sensitive_paths {
        let sensitive_path = home.join(sensitive);
        if canonical.starts_with(&sensitive_path) {
            return Err(format!(
                "LINKER_SENSITIVE_PATH: 安全检查失败：源路径在敏感目录内: {sensitive}"
            ));
        }
    }
    if !canonical.is_dir() {
        return Err(format!(
            "LINKER_SOURCE_MISSING: 源路径不是有效目录: {}",
            source.display()
        ));
    }
    Ok(canonical)
}

fn snapshot_target_with_rule(
    path: &Path,
    require_skill_md: bool,
) -> Result<TargetSnapshot, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TargetSnapshot {
            exists: false,
            digest: None,
            identity: None,
        }),
        Err(e) => Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: target stat failed: {e}"
        )),
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: target is link or non-directory; preserving"
                        .into(),
                );
            }
            let digest = if require_skill_md {
                package::digest_package(path)?
            } else {
                package::digest_directory_tree(path)?
            };
            let identity = deploy::path_fs_identity(path).ok_or_else(|| {
                format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: target {} identity unavailable; preserving",
                    path.display()
                )
            })?;
            Ok(TargetSnapshot {
                exists: true,
                digest: Some(digest),
                identity: Some(identity),
            })
        }
    }
}

fn snapshot_target(path: &Path) -> Result<TargetSnapshot, String> {
    snapshot_target_with_rule(path, true)
}

pub(crate) fn matches_verified_tree(
    path: &Path,
    expected_digest: Option<&str>,
    expected_identity: Option<&str>,
    require_skill_md: bool,
) -> bool {
    let (Some(exp_d), Some(exp_id)) = (expected_digest, expected_identity) else {
        return false;
    };
    if !path.is_dir() || path.is_symlink() {
        return false;
    }
    let digest = if require_skill_md {
        package::digest_package(path).ok()
    } else {
        package::digest_directory_tree(path).ok()
    };
    deploy::path_fs_identity(path).as_deref() == Some(exp_id) && digest.as_deref() == Some(exp_d)
}

pub(crate) fn matches_verified_dir(
    path: &Path,
    expected_digest: Option<&str>,
    expected_identity: Option<&str>,
) -> bool {
    matches_verified_tree(path, expected_digest, expected_identity, true)
}

pub(crate) fn path_exists_strict(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: failed to stat {}: {e}",
            path.display()
        )),
    }
}

pub(crate) fn remove_verified_tree(
    path: &Path,
    expected_digest: Option<&str>,
    expected_identity: Option<&str>,
    require_skill_md: bool,
) -> Result<(), String> {
    if !path_exists_strict(path)? {
        return Ok(());
    }
    if !matches_verified_tree(path, expected_digest, expected_identity, require_skill_md) {
        return Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: residue {} failed identity/digest verification; preserving",
            path.display()
        ));
    }
    std::fs::remove_dir_all(path).map_err(|e| {
        format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: failed to remove verified dir {}: {e}",
            path.display()
        )
    })
}

pub(crate) fn remove_verified_dir(
    path: &Path,
    expected_digest: Option<&str>,
    expected_identity: Option<&str>,
) -> Result<(), String> {
    remove_verified_tree(path, expected_digest, expected_identity, true)
}

pub(crate) fn snapshot_verified_tree(
    path: &Path,
    require_skill_md: bool,
) -> Result<(String, String), String> {
    let snap = snapshot_target_with_rule(path, require_skill_md)?;
    match (snap.digest, snap.identity) {
        (Some(d), Some(id)) => Ok((d, id)),
        _ => Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: target {} missing digest or identity; preserving",
            path.display()
        )),
    }
}

pub(crate) fn snapshot_verified_path(
    path: &Path,
    require_skill_md: bool,
) -> Result<(String, String, bool), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: stat target {} failed: {e}",
            path.display()
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: target {} is a symlink; preserving",
            path.display()
        ));
    }
    if meta.is_dir() {
        let (d, id) = snapshot_verified_tree(path, require_skill_md)?;
        return Ok((d, id, true));
    }
    if meta.is_file() {
        let d = crate::services::resource::antigravity::package::digest_single_file(path)?;
        let id = crate::services::resource::antigravity::deploy::path_fs_identity(path).ok_or_else(|| {
            format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: target file {} missing filesystem identity; preserving",
                path.display()
            )
        })?;
        return Ok((d, id, false));
    }
    Err(format!(
        "ANTIGRAVITY_DEPLOY_CONFLICT: target {} is neither file nor directory",
        path.display()
    ))
}

pub(crate) fn matches_verified_path_auto(
    path: &Path,
    expected_digest: Option<&str>,
    expected_identity: Option<&str>,
    require_skill_md: bool,
) -> bool {
    let (Some(exp_d), Some(exp_id)) = (expected_digest, expected_identity) else {
        return false;
    };
    if exp_d.trim().is_empty() || exp_id.trim().is_empty() {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    if meta.is_dir() {
        return matches_verified_tree(path, Some(exp_d), Some(exp_id), require_skill_md);
    }
    if meta.is_file() {
        let Ok(d) = crate::services::resource::antigravity::package::digest_single_file(path)
        else {
            return false;
        };
        let Some(id) = crate::services::resource::antigravity::deploy::path_fs_identity(path)
        else {
            return false;
        };
        return d == exp_d && id == exp_id;
    }
    false
}

pub(crate) fn remove_verified_path_auto(
    path: &Path,
    expected_digest: Option<&str>,
    expected_identity: Option<&str>,
    require_skill_md: bool,
) -> Result<(), String> {
    if !matches_verified_path_auto(path, expected_digest, expected_identity, require_skill_md) {
        return Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: residue {} failed identity/digest verification; preserving",
            path.display()
        ));
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: stat residue {} failed: {e}",
            path.display()
        )
    })?;
    if meta.is_dir() {
        std::fs::remove_dir_all(path).map_err(|e| {
            format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: failed to remove verified dir {}: {e}",
                path.display()
            )
        })
    } else {
        std::fs::remove_file(path).map_err(|e| {
            format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: failed to remove verified file {}: {e}",
                path.display()
            )
        })
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn snapshot_verified_dir(path: &Path) -> Result<(String, String), String> {
    snapshot_verified_tree(path, true)
}

pub(crate) fn new_op_token(rel_name: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    crate::services::resource::antigravity::fs_token(
        "repo",
        &format!("{rel_name}:{seq}:{nanos}:{}", std::process::id()),
    )
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepoTxHookPoint {
    AfterPrepared,
    AfterOldMoved,
    AfterNewPlaced,
    AfterStoreIndex,
    BeforeDbCommit,
    AfterDbCommitBeforeCleanup,
}

#[cfg(test)]
thread_local! {
    static REPO_TX_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(RepoTxHookPoint) -> Result<(), String>>>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
pub(crate) fn set_repo_tx_hook_for_test(
    hook: Option<Box<dyn FnMut(RepoTxHookPoint) -> Result<(), String>>>,
) {
    REPO_TX_HOOK.with(|slot| *slot.borrow_mut() = hook);
}

fn trigger_hook(point: RepoTxHookPointAlias) -> Result<(), String> {
    #[cfg(test)]
    {
        REPO_TX_HOOK.with(|slot| {
            if let Some(cb) = slot.borrow_mut().as_mut() {
                return cb(point);
            }
            Ok(())
        })
    }
    #[cfg(not(test))]
    {
        let _ = point;
        Ok(())
    }
}

#[cfg(test)]
type RepoTxHookPointAlias = RepoTxHookPoint;
#[cfg(not(test))]
#[derive(Clone, Copy)]
enum RepoTxHookPointAlias {
    AfterPrepared,
    AfterOldMoved,
    AfterNewPlaced,
    AfterStoreIndex,
    BeforeDbCommit,
    AfterDbCommitBeforeCleanup,
}

/// 恢复未提交的仓库替换操作；已提交操作仅做收尾清理；严格校验身份与摘要，不覆盖外部写入，幂等可重入。
pub fn recover_repo_ops(conn: &Connection) -> Result<(), String> {
    let ops = dao::list_skill_repo_ops_conn(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: repo ops read failed: {e}"))?;
    for op in ops {
        let dest = PathBuf::from(&op.dest_path);
        let staging = PathBuf::from(&op.staging_path);
        let backup = op.backup_path.as_deref().map(PathBuf::from);

        if op.committed {
            // 已提交操作：禁止回滚已提交的新包、StoreIndex 或 DB 记录，仅核验类型/身份/摘要后清理残余 staging/backup。
            if !op.staging_path.is_empty() && path_exists_strict(&staging)? {
                remove_verified_dir(&staging, Some(&op.new_digest), Some(&op.new_identity))?;
            }
            if let Some(bak) = backup.as_ref() {
                if path_exists_strict(bak)? {
                    let is_uninstall = op.phase == "uninstall_prepared"
                        || op.phase == "uninstall_moved"
                        || (op.phase == "committed" && op.staging_path.is_empty());
                    let req_skill = !is_uninstall
                        || op
                            .ext_id
                            .as_deref()
                            .is_some_and(|id| id.starts_with("skill-"))
                        || op.dest_path.replace('\\', "/").contains("/.tuvis/skills/");
                    if is_uninstall {
                        remove_verified_path_auto(
                            bak,
                            op.old_digest.as_deref(),
                            op.old_identity.as_deref(),
                            req_skill,
                        )?;
                    } else {
                        remove_verified_tree(
                            bak,
                            op.old_digest.as_deref(),
                            op.old_identity.as_deref(),
                            req_skill,
                        )?;
                    }
                }
            }
            if let Some(tool_json) = dao::get_skill_repo_op_tool_recovery_conn(conn, &op.op_id)
                .map_err(|e| {
                    format!("ANTIGRAVITY_DATABASE_READ_FAIL: tool recovery read failed: {e}")
                })?
            {
                let plan: UninstallToolRecoveryPlan =
                    serde_json::from_str(&tool_json).map_err(|e| {
                        format!("ANTIGRAVITY_DEPLOY_CONFLICT: invalid tool recovery json: {e}")
                    })?;
                cleanup_tool_recovery_backups(&plan)?;
            }
            dao::delete_skill_repo_op_conn(conn, &op.op_id).map_err(|e| {
                format!("ANTIGRAVITY_DATABASE_READ_FAIL: repo op delete failed: {e}")
            })?;
            continue;
        }

        // 未提交操作：先按 J06 精确校验 StoreIndex 现场（旧态不动 / 新态恢复 / 外部改冲突保留），禁止盲回写。
        if let Some(entry_id) = op.store_entry_id.as_deref() {
            let home_path = PathBuf::from(&op.home_path);
            store::rollback_entry_verified_at(
                &home_path,
                entry_id,
                op.store_prev_existed,
                op.store_prev_entry_json.as_deref(),
                op.store_new_entry_json.as_deref(),
            )?;
        }

        // 卸载未提交事务恢复（phase == "uninstall_prepared" / "uninstall_moved"）：按实际现场判断，双在/双缺失/身份不符一律保留并报错
        if op.phase == "uninstall_prepared" || op.phase == "uninstall_moved" {
            let req_skill = op
                .ext_id
                .as_deref()
                .is_some_and(|id| id.starts_with("skill-"))
                || op.dest_path.replace('\\', "/").contains("/.tuvis/skills/");
            if let Some(bak) = backup.as_ref() {
                let dest_exists = path_exists_strict(&dest)?;
                let bak_exists = path_exists_strict(bak)?;
                if dest_exists && bak_exists {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: both uninstall target {} and backup {} present; preserving",
                        dest.display(),
                        bak.display()
                    ));
                }
                if !dest_exists && !bak_exists {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: both uninstall target {} and backup {} missing; preserving log",
                        dest.display(),
                        bak.display()
                    ));
                }
                if dest_exists && !bak_exists {
                    if !matches_verified_path_auto(
                        &dest,
                        op.old_digest.as_deref(),
                        op.old_identity.as_deref(),
                        req_skill,
                    ) {
                        return Err(format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: uninstall target {} recreated or modified externally; preserving",
                            dest.display()
                        ));
                    }
                } else if bak_exists {
                    if !matches_verified_path_auto(
                        bak,
                        op.old_digest.as_deref(),
                        op.old_identity.as_deref(),
                        req_skill,
                    ) {
                        return Err(format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: uninstall backup {} failed verification; preserving",
                            bak.display()
                        ));
                    }
                    if let Some(p) = dest.parent() {
                        let _ = std::fs::create_dir_all(p);
                    }
                    if path_exists_strict(&dest)? {
                        return Err(format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: uninstall target {} reappeared before restore; preserving",
                            dest.display()
                        ));
                    }
                    std::fs::rename(bak, &dest).map_err(|e| {
                        format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: restore uninstall backup {} failed: {e}",
                            bak.display()
                        )
                    })?;
                }
            } else if op.old_digest.is_some() || op.old_identity.is_some() {
                return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: uninstall op {} missing backup_path; preserving log",
                    op.op_id
                ));
            }
            if let Some(tool_json) = dao::get_skill_repo_op_tool_recovery_conn(conn, &op.op_id)
                .map_err(|e| {
                    format!("ANTIGRAVITY_DATABASE_READ_FAIL: tool recovery read failed: {e}")
                })?
            {
                let plan: UninstallToolRecoveryPlan =
                    serde_json::from_str(&tool_json).map_err(|e| {
                        format!("ANTIGRAVITY_DEPLOY_CONFLICT: invalid tool recovery json: {e}")
                    })?;
                compensate_tool_recovery_plan(conn, &plan)?;
            }
            dao::delete_skill_repo_op_conn(conn, &op.op_id).map_err(|e| {
                format!("ANTIGRAVITY_DATABASE_READ_FAIL: repo op delete failed: {e}")
            })?;
            continue;
        }

        if let Some(bak) = backup.as_ref() {
            // 覆盖更新：backup_path 非空时必须同时持有合法的 old_digest 与 old_identity，不得降级为首次安装。
            let (Some(old_d), Some(old_id)) =
                (op.old_digest.as_deref(), op.old_identity.as_deref())
            else {
                return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: old target digest/identity missing for {}; preserving",
                    dest.display()
                ));
            };
            let dest_exists = path_exists_strict(&dest)?;
            let bak_exists = path_exists_strict(bak)?;
            if !dest_exists && !bak_exists {
                return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: both dest {} and backup {} missing during recovery; preserving staging and log",
                    dest.display(),
                    bak.display()
                ));
            }
            if dest_exists {
                if matches_verified_dir(&dest, Some(old_d), Some(old_id)) {
                    if bak_exists {
                        return Err(format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: both dest and backup present for {}; preserving",
                            dest.display()
                        ));
                    }
                } else if matches_verified_dir(&dest, Some(&op.new_digest), Some(&op.new_identity))
                {
                    if !bak_exists {
                        return Err(format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: backup missing while rolling back {}; preserving",
                            dest.display()
                        ));
                    }
                    if !matches_verified_dir(bak, Some(old_d), Some(old_id)) {
                        return Err(format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: backup verification failed at {}; preserving",
                            bak.display()
                        ));
                    }
                    remove_verified_dir(&dest, Some(&op.new_digest), Some(&op.new_identity))?;
                    std::fs::rename(bak, &dest).map_err(|e| {
                        format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: restore backup {} failed: {e}",
                            bak.display()
                        )
                    })?;
                } else {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: repo target {} modified externally during recovery; preserving",
                        dest.display()
                    ));
                }
            } else if bak_exists {
                if !matches_verified_dir(bak, Some(old_d), Some(old_id)) {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: backup verification failed at {}; preserving",
                        bak.display()
                    ));
                }
                if let Some(p) = dest.parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                std::fs::rename(bak, &dest).map_err(|e| {
                    format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: restore backup {} failed: {e}",
                        bak.display()
                    )
                })?;
            }
        } else {
            // 首次安装未提交：若 dest 存在但非本次 staging 落位（被外部替换或修改），必须报错保留现场与日志。
            if path_exists_strict(&dest)? {
                if !matches_verified_dir(&dest, Some(&op.new_digest), Some(&op.new_identity)) {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: uncommitted target {} modified externally; preserving",
                        dest.display()
                    ));
                }
                remove_verified_dir(&dest, Some(&op.new_digest), Some(&op.new_identity))?;
            }
        }

        if path_exists_strict(&staging)? {
            remove_verified_dir(&staging, Some(&op.new_digest), Some(&op.new_identity))?;
        }
        dao::delete_skill_repo_op_conn(conn, &op.op_id)
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: repo op delete failed: {e}"))?;
    }
    Ok(())
}

/// 事务性安装/替换仓库 Skill 包：先核验再排他暂存，保留旧包直到 StoreIndex 与 DB 提交完成。
pub fn install_skill_package(
    home: &Path,
    conn: &Connection,
    args: RepoSkillInstallArgs<'_>,
) -> Result<RepoSkillInstallOutcome, String> {
    recover_repo_ops(conn)?;
    let canonical = validate_source_for_repo(home, args.source_dir, args.rel_name)?;
    let skills_root = home.join(".tuvis").join("skills");
    std::fs::create_dir_all(&skills_root).map_err(|e| e.to_string())?;
    let dest_dir = skills_root.join(args.rel_name);

    let ext_id = actions::ensure_skill_repo_mutation_ready(home, conn, &dest_dir, args.overwrite)?;
    let before = snapshot_target(&dest_dir)?;
    if before.exists && !args.overwrite {
        return Err(format!(
            "LINKER_NAME_TAKEN: 已存在同名资源: {}",
            args.rel_name
        ));
    }

    let parent = dest_dir
        .parent()
        .ok_or_else(|| "ANTIGRAVITY_DEPLOY_INVALID: 无法获取技能仓库父目录".to_string())?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;

    let token = new_op_token(args.rel_name);
    let staging = parent.join(format!(".agm-stage-{token}"));
    let backup = parent.join(format!(".agm-bak-{token}"));

    // 排他创建暂存目录：槽位被占用时绝不先清空。
    std::fs::create_dir(&staging).map_err(|e| {
        format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: staging slot {} unavailable: {e}",
            staging.display()
        )
    })?;
    if std::fs::symlink_metadata(&backup).is_ok() {
        let _ = std::fs::remove_dir(&staging);
        return Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: backup slot {} already occupied",
            backup.display()
        ));
    }

    let prep_res = (|| -> Result<(String, String), String> {
        linker::copy_dir_recursive(&canonical, &staging)?;
        if let Some((mf_path, _)) = args.manifest {
            std::fs::copy(mf_path, staging.join("mam.json")).map_err(|e| e.to_string())?;
        }
        let skill_md = staging.join("SKILL.md");
        if !skill_md.is_file() {
            return Err(
                "ANTIGRAVITY_DEPLOY_INVALID: prepared skill package missing SKILL.md".into(),
            );
        }
        let new_digest = package::digest_package(&staging)?;
        let new_identity = deploy::path_fs_identity(&staging).ok_or_else(|| {
            "ANTIGRAVITY_DEPLOY_CONFLICT: staging identity unavailable".to_string()
        })?;
        Ok((new_digest, new_identity))
    })();

    let (new_digest, new_identity) = match prep_res {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };

    // 切换前再次核验目标未被外部改动
    let recheck = snapshot_target(&dest_dir)?;
    if recheck.exists != before.exists
        || recheck.digest != before.digest
        || recheck.identity != before.identity
    {
        let _ = remove_verified_dir(&staging, Some(&new_digest), Some(&new_identity));
        return Err(
            "ANTIGRAVITY_DEPLOY_CONFLICT: repo target changed during preparation; preserving"
                .into(),
        );
    }

    let (store_entry_id, store_prev_existed, store_prev_entry_json, store_new_entry_json) =
        if let Some((_, mf)) = args.manifest {
            match store::snapshot_entry_at(home, &mf.common.id) {
                Ok((existed, prev_json)) => {
                    let new_json = match store::entry_json_from_manifest(mf) {
                        Ok(j) => Some(j),
                        Err(e) => {
                            let _ = remove_verified_dir(
                                &staging,
                                Some(&new_digest),
                                Some(&new_identity),
                            );
                            return Err(e);
                        }
                    };
                    (Some(mf.common.id.clone()), existed, prev_json, new_json)
                }
                Err(e) => {
                    let _ = remove_verified_dir(&staging, Some(&new_digest), Some(&new_identity));
                    return Err(e);
                }
            }
        } else {
            (None, false, None, None)
        };

    let mut op_rec = dao::SkillRepoOpRecord {
        op_id: token.clone(),
        dest_path: dest_dir.to_string_lossy().to_string(),
        staging_path: staging.to_string_lossy().to_string(),
        backup_path: before.exists.then(|| backup.to_string_lossy().to_string()),
        old_digest: before.digest.clone(),
        old_identity: before.identity.clone(),
        new_digest: new_digest.clone(),
        new_identity: new_identity.clone(),
        phase: "prepared".into(),
        home_path: home.to_string_lossy().to_string(),
        ext_id: Some(ext_id.clone()),
        store_entry_id,
        store_prev_existed,
        store_prev_entry_json,
        store_new_entry_json,
        committed: false,
    };
    if let Err(e) = dao::upsert_skill_repo_op_conn(conn, &op_rec) {
        let _ = remove_verified_dir(&staging, Some(&new_digest), Some(&new_identity));
        return Err(format!(
            "ANTIGRAVITY_DATABASE_READ_FAIL: repo op log failed: {e}"
        ));
    }
    if let Err(e) = trigger_hook(RepoTxHookPointAlias::AfterPrepared) {
        let rollback_res = recover_repo_ops(conn);
        return Err(match rollback_res {
            Ok(()) => e,
            Err(rb_err) => format!("{e}; {rb_err}"),
        });
    }

    if before.exists {
        if let Err(e) = std::fs::rename(&dest_dir, &backup) {
            let _ = remove_verified_dir(&staging, Some(&new_digest), Some(&new_identity));
            let _ = dao::delete_skill_repo_op_conn(conn, &op_rec.op_id);
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_INVALID: 备份既有仓库技能失败: {e}"
            ));
        }
        if let Err(e) =
            dao::advance_skill_repo_op_phase_conn(conn, &op_rec.op_id, "prepared", "old_moved")
        {
            let rollback_res = recover_repo_ops(conn);
            return Err(match rollback_res {
                Ok(()) => e,
                Err(rb_err) => format!("{e}; {rb_err}"),
            });
        }
        op_rec.phase = "old_moved".into();
        if let Err(e) = trigger_hook(RepoTxHookPointAlias::AfterOldMoved) {
            let rollback_res = recover_repo_ops(conn);
            return Err(match rollback_res {
                Ok(()) => e,
                Err(rb_err) => format!("{e}; {rb_err}"),
            });
        }
    }

    // 正式落位前核验 staging 身份与摘要
    if !matches_verified_dir(&staging, Some(&new_digest), Some(&new_identity)) {
        let rollback_res = recover_repo_ops(conn);
        let msg = format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: staging {} identity/digest mismatch before placement; preserving",
            staging.display()
        );
        return Err(match rollback_res {
            Ok(()) => msg,
            Err(rb_err) => format!("{msg}; {rb_err}"),
        });
    }

    if let Err(e) = std::fs::rename(&staging, &dest_dir) {
        let rollback_res = recover_repo_ops(conn);
        return Err(match rollback_res {
            Ok(()) => format!("ANTIGRAVITY_DEPLOY_INVALID: 替换仓库技能失败: {e}"),
            Err(rb_err) => format!("ANTIGRAVITY_DEPLOY_INVALID: 替换仓库技能失败: {e}; {rb_err}"),
        });
    }

    // 正式落位后重新核验 dest_dir 身份与摘要
    if !matches_verified_dir(&dest_dir, Some(&new_digest), Some(&new_identity)) {
        let rollback_res = recover_repo_ops(conn);
        let msg = format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: placed target {} failed identity/digest verification; preserving",
            dest_dir.display()
        );
        return Err(match rollback_res {
            Ok(()) => msg,
            Err(rb_err) => format!("{msg}; {rb_err}"),
        });
    }

    let expected_prev_phase = op_rec.phase.clone();
    if let Err(e) = dao::advance_skill_repo_op_phase_conn(
        conn,
        &op_rec.op_id,
        &expected_prev_phase,
        "new_placed",
    ) {
        let rollback_res = recover_repo_ops(conn);
        return Err(match rollback_res {
            Ok(()) => e,
            Err(rb_err) => format!("{e}; {rb_err}"),
        });
    }
    op_rec.phase = "new_placed".into();
    if let Err(e) = trigger_hook(RepoTxHookPointAlias::AfterNewPlaced) {
        let rollback_res = recover_repo_ops(conn);
        return Err(match rollback_res {
            Ok(()) => e,
            Err(rb_err) => format!("{e}; {rb_err}"),
        });
    }

    let commit_res = (|| -> Result<(), String> {
        if let Some((_, mf)) = args.manifest {
            store::add_entry_verified_at(
                home,
                mf,
                op_rec.store_prev_existed,
                op_rec.store_prev_entry_json.as_deref(),
            )?;
            trigger_hook(RepoTxHookPointAlias::AfterStoreIndex)?;
        }
        trigger_hook(RepoTxHookPointAlias::BeforeDbCommit)?;
        let mut ext = args.ext;
        ext.source_path = dest_dir.to_string_lossy().to_string();
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: tx begin failed: {e}"))?;
        database::insert_extension_on(&tx, &ext)?;
        dao::mark_skill_repo_op_committed_conn(&tx, &op_rec.op_id, "new_placed")?;
        tx.commit()
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: tx commit failed: {e}"))?;
        Ok(())
    })();

    if let Err(e) = commit_res {
        let rollback_res = recover_repo_ops(conn);
        return Err(match rollback_res {
            Ok(()) => e,
            Err(rb_err) => format!("{e}; {rb_err}"),
        });
    }

    if let Err(e) = trigger_hook(RepoTxHookPointAlias::AfterDbCommitBeforeCleanup) {
        return Err(e);
    }

    // 提交成功：核验清理旧包备份；仅在备份清理无残余时删除操作日志，不吞掉清理或日志删除失败。
    let mut cleanup_warning: Option<String> = None;
    if before.exists {
        if let Err(clean_err) = remove_verified_dir(
            &backup,
            before.digest.as_deref(),
            before.identity.as_deref(),
        ) {
            let warn_msg = format!(
                "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {ext_id} 操作已生效，清理未完成（残留备份 {} 已保留）: {clean_err}",
                backup.display()
            );
            log::warn!("{warn_msg}");
            cleanup_warning = Some(warn_msg);
        }
    }
    if cleanup_warning.is_none() {
        dao::delete_skill_repo_op_conn(conn, &op_rec.op_id)
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: repo op delete failed: {e}"))?;
    }

    let changed = before.digest.as_deref() != Some(new_digest.as_str());
    let sync_report = if changed && args.sync_if_changed {
        let mut ids = std::collections::BTreeSet::new();
        ids.insert(ext_id.clone());
        let rep = actions::sync_assigned_for_skill_ids(home, conn, &ids);
        for issue in &rep.issues {
            log::warn!("{}: {}", issue.extension_id, issue.message);
        }
        rep
    } else {
        actions::SyncReport::default()
    };

    Ok(RepoSkillInstallOutcome {
        extension_id: ext_id,
        changed,
        sync_report,
        cleanup_warning,
    })
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedLinkSnapshot {
    pub link_path: String,
    pub target_path: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedConfigBackup {
    pub config_path: String,
    pub backup_path: String,
    pub orig_existed: bool,
    pub orig_digest: Option<String>,
    pub orig_identity: Option<String>,
    pub post_digest: Option<String>,
    pub post_identity: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct ToolUndoEntry {
    pub tool_id: String,
    pub kind: String,
    pub ext_id: String,
    pub orig_enabled: bool,
    pub orig_link_status: String,
    pub was_resident: bool,
    pub started: bool,
    pub completed: bool,
    pub links: Vec<SavedLinkSnapshot>,
    pub config_backup: Option<SavedConfigBackup>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct UninstallToolRecoveryPlan {
    pub entries: Vec<ToolUndoEntry>,
}

fn verify_tuvis_managed_symlink(
    home: &Path,
    link_path: &Path,
) -> Result<Option<SavedLinkSnapshot>, String> {
    match std::fs::symlink_metadata(link_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: 读取工具链接状态失败 {}: {e}",
            link_path.display()
        )),
        Ok(_) => {
            if !crate::linker::link_marker_is_present(link_path) {
                return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: 工具路径 {} 不是受管符号链接（可能已被用户替换为实体目录或文件），已拒绝删除并保留现场",
                    link_path.display()
                ));
            }
            let raw_target = std::fs::read_link(link_path).map_err(|e| {
                format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: 读取符号链接指向失败 {}: {e}",
                    link_path.display()
                )
            })?;
            let link_parent = link_path.parent().unwrap_or(home);
            let resolved = crate::linker::normalize_link_target(&raw_target, link_parent);
            let tuvis_root = crate::linker::normalize_link_target(&home.join(".tuvis"), home);
            let owned_by_tuvis = resolved == tuvis_root || resolved.starts_with(&tuvis_root);
            if !owned_by_tuvis {
                return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: 工具符号链接 {} 指向兔维斯仓库之外 {}，已拒绝删除并保留用户自定义链接",
                    link_path.display(),
                    resolved.display()
                ));
            }
            Ok(Some(SavedLinkSnapshot {
                link_path: link_path.to_string_lossy().to_string(),
                target_path: resolved.to_string_lossy().to_string(),
            }))
        }
    }
}

fn write_restricted_backup_copy(src: &Path, bak: &Path) -> Result<(), String> {
    let data = std::fs::read(src).map_err(|e| {
        format!(
            "ANTIGRAVITY_DEPLOY_INVALID: 读取工具配置以备份失败 {}: {e}",
            src.display()
        )
    })?;
    if let Some(parent) = bak.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(bak).map_err(|e| {
        format!(
            "ANTIGRAVITY_DEPLOY_INVALID: 创建受限配置备份失败 {}: {e}",
            bak.display()
        )
    })?;
    use std::io::Write;
    f.write_all(&data).map_err(|e| {
        format!(
            "ANTIGRAVITY_DEPLOY_INVALID: 写入受限配置备份失败 {}: {e}",
            bak.display()
        )
    })?;
    f.sync_all().map_err(|e| {
        format!(
            "ANTIGRAVITY_DEPLOY_INVALID: 刷盘受限配置备份失败 {}: {e}",
            bak.display()
        )
    })?;
    Ok(())
}

fn restore_saved_link(snap: &SavedLinkSnapshot) -> Result<(), String> {
    let link = Path::new(&snap.link_path);
    let target = Path::new(&snap.target_path);
    match std::fs::symlink_metadata(link) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: 创建链接父目录失败 {}: {e}",
                        parent.display()
                    )
                })?;
            }
            if target.exists() {
                crate::linker::create_link(target, link)?;
            } else {
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, link).map_err(|e| {
                    format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: 恢复符号链接失败 {}: {e}",
                        link.display()
                    )
                })?;
                #[cfg(not(unix))]
                return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: 恢复链接目标缺失 {}: {}",
                    link.display(),
                    target.display()
                ));
            }
            Ok(())
        }
        Err(e) => Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: 检查待恢复链接失败 {}: {e}",
            link.display()
        )),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                if let Ok(cur_raw) = std::fs::read_link(link) {
                    let cur = if cur_raw.is_relative() {
                        link.parent()
                            .unwrap_or_else(|| Path::new("."))
                            .join(&cur_raw)
                    } else {
                        cur_raw
                    };
                    if cur == target {
                        return Ok(());
                    }
                }
            }
            Err(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: 工具链接 {} 已被外部占用或修改，无法恢复原指向 {}",
                link.display(),
                target.display()
            ))
        }
    }
}

pub(crate) fn prepare_tool_undo_entry(
    home: &Path,
    conn: &Connection,
    op_token: &str,
    kind: &str,
    name: &str,
    plugin_kind: &str,
    ext_id: &str,
    tool_id: &str,
    orig_enabled: bool,
    orig_link_status: &str,
) -> Result<ToolUndoEntry, String> {
    if tool_id == "antigravity" {
        return Err(
            "ANTIGRAVITY_DEDICATED_IPC: Antigravity resource uses dedicated API".to_string(),
        );
    }
    let adapter = crate::adapter::adapter_by_id(tool_id)
        .ok_or_else(|| format!("CONTENT_UNKNOWN_TOOL: 未知工具: {tool_id}"))?;
    let was_resident = crate::database::is_tool_resident_on(conn, tool_id, ext_id);
    let mut links = Vec::new();
    let mut config_backup = None;

    match kind {
        "skill" => {
            // 预检工具内建原生技能与只读目录
            if let Some(raw_dir) = adapter.skill_dirs().into_iter().next() {
                let tool_skill_dir = crate::services::mcp::rebase_home_path(&raw_dir, home);
                let tool_target = crate::linker::dispatch_target(&tool_skill_dir, name);
                if tool_target.is_dir()
                    && !tool_target.is_symlink()
                    && crate::adapter::is_builtin_native_skill(tool_id, name, &tool_target)
                {
                    return Err(format!(
                        "SKILL_BUILTIN_READONLY: 工具内建技能，不可操作: {}",
                        tool_target.display()
                    ));
                }
            }
            // 按 Layer 2 -> Layer 3 -> 工具目录 顺序记录，以便恢复时逐层建链
            let layer2_link = crate::linker::dispatch_target(
                &home.join(".tuvis").join("active").join(tool_id),
                name,
            );
            if let Some(s) = verify_tuvis_managed_symlink(home, &layer2_link)? {
                links.push(s);
            }
            let tool_active_dir = home.join(".tuvis").join("active").join(tool_id);
            if tool_active_dir.is_dir() {
                let rd = std::fs::read_dir(&tool_active_dir).map_err(|e| {
                    format!(
                        "LINKER_LAYER3_READ_FAIL: 读取 Layer 3 目录失败 {}: {e}",
                        tool_active_dir.display()
                    )
                })?;
                for entry in rd {
                    let entry = entry.map_err(|e| {
                        format!("LINKER_LAYER3_READ_FAIL: 读取 Layer 3 子目录项失败: {e}")
                    })?;
                    let p = entry.path();
                    if p.is_dir() && !p.is_symlink() {
                        if let Some(sub) = entry.file_name().to_str() {
                            if sub != "skills" {
                                let l3 = crate::linker::dispatch_target(&p, name);
                                if let Some(s) = verify_tuvis_managed_symlink(home, &l3)? {
                                    links.push(s);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(raw_dir) = adapter.skill_dirs().into_iter().next() {
                let tool_skill_dir = crate::services::mcp::rebase_home_path(&raw_dir, home);
                let tool_target = crate::linker::dispatch_target(&tool_skill_dir, name);
                if let Some(s) = verify_tuvis_managed_symlink(home, &tool_target)? {
                    links.push(s);
                }
            }
        }
        "mcp" => {
            let cfg_path = crate::services::mcp::tool_mcp_config_path_at(home, tool_id)?;
            if path_exists_strict(&cfg_path)? {
                let (d, id, is_dir) = snapshot_verified_path(&cfg_path, false)?;
                if is_dir {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: 工具 {tool_id} MCP 配置路径不是文件: {}",
                        cfg_path.display()
                    ));
                }
                let bak_path = home
                    .join(".tuvis")
                    .join(format!(".uninst-cfg-bak-{op_token}-{tool_id}"));
                write_restricted_backup_copy(&cfg_path, &bak_path)?;
                config_backup = Some(SavedConfigBackup {
                    config_path: cfg_path.to_string_lossy().to_string(),
                    backup_path: bak_path.to_string_lossy().to_string(),
                    orig_existed: true,
                    orig_digest: Some(d),
                    orig_identity: Some(id),
                    post_digest: None,
                    post_identity: None,
                });
            }
        }
        "plugin" => match plugin_kind {
            "file" => {
                let dirs = adapter.plugin_dirs();
                if dirs.is_empty() {
                    return Err(format!(
                        "PLUGIN_FILE_UNSUPPORTED: 工具 {tool_id} 不支持文件型插件"
                    ));
                }
                let dir = crate::services::mcp::rebase_home_path(&dirs[0], home);
                let target = dir.join(name);
                if let Some(s) = verify_tuvis_managed_symlink(home, &target)? {
                    links.push(s);
                }
            }
            "config" => {
                let cfgs = adapter.plugin_config_paths();
                if cfgs.is_empty() {
                    return Err(format!(
                        "PLUGIN_CONFIG_UNSUPPORTED: 工具 {tool_id} 不支持配置型插件"
                    ));
                }
                let cfg_path = crate::services::mcp::rebase_home_path(&cfgs[0], home);
                if path_exists_strict(&cfg_path)? {
                    let (d, id, is_dir) = snapshot_verified_path(&cfg_path, false)?;
                    if is_dir {
                        return Err(format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: 工具 {tool_id} 插件配置路径不是文件: {}",
                            cfg_path.display()
                        ));
                    }
                    let bak_path = home
                        .join(".tuvis")
                        .join(format!(".uninst-cfg-bak-{op_token}-{tool_id}"));
                    write_restricted_backup_copy(&cfg_path, &bak_path)?;
                    config_backup = Some(SavedConfigBackup {
                        config_path: cfg_path.to_string_lossy().to_string(),
                        backup_path: bak_path.to_string_lossy().to_string(),
                        orig_existed: true,
                        orig_digest: Some(d),
                        orig_identity: Some(id),
                        post_digest: None,
                        post_identity: None,
                    });
                }
            }
            _ => {
                return Err(format!(
                    "PLUGIN_KIND_UNKNOWN: 未知 Plugin 类型: {plugin_kind}"
                ));
            }
        },
        _ => {}
    }

    Ok(ToolUndoEntry {
        tool_id: tool_id.to_string(),
        kind: kind.to_string(),
        ext_id: ext_id.to_string(),
        orig_enabled,
        orig_link_status: orig_link_status.to_string(),
        was_resident,
        started: false,
        completed: false,
        links,
        config_backup,
    })
}

fn remove_managed_link_only(home: &Path, target: &Path) -> Result<(), String> {
    if verify_tuvis_managed_symlink(home, target)?.is_some() {
        crate::linker::remove_link(target)?;
    }
    Ok(())
}

pub(crate) fn execute_tool_cleanup_step(
    home: &Path,
    conn: &Connection,
    kind: &str,
    name: &str,
    plugin_kind: &str,
    entry: &mut ToolUndoEntry,
) -> Result<(), String> {
    let tool_id = entry.tool_id.as_str();
    match kind {
        "skill" => {
            if let Some(adapter) = crate::adapter::adapter_by_id(tool_id) {
                if let Some(raw_dir) = adapter.skill_dirs().into_iter().next() {
                    let tool_skill_dir = crate::services::mcp::rebase_home_path(&raw_dir, home);
                    let tool_target = crate::linker::dispatch_target(&tool_skill_dir, name);
                    remove_managed_link_only(home, &tool_target)?;
                }
            }
            crate::linker::layer3::cleanup_layer3_on_tool_disable_at(home, name, tool_id)?;
            crate::linker::layer2::unlink_skill_from_layer2_at(home, name, tool_id)?;
        }
        "mcp" => {
            crate::services::mcp::remove_mcp_at(home, tool_id, name)?;
            if let Some(ref mut cb) = entry.config_backup {
                let cfg_path = Path::new(&cb.config_path);
                if path_exists_strict(cfg_path)? {
                    let (d, id, _) = snapshot_verified_path(cfg_path, false)?;
                    cb.post_digest = Some(d);
                    cb.post_identity = Some(id);
                }
            }
        }
        "plugin" => match plugin_kind {
            "file" => crate::services::plugin::disable_file_plugin_fs_at(home, name, tool_id)?,
            "config" => {
                crate::services::plugin::disable_config_plugin_fs_at(home, name, tool_id)?;
                if let Some(ref mut cb) = entry.config_backup {
                    let cfg_path = Path::new(&cb.config_path);
                    if path_exists_strict(cfg_path)? {
                        let (d, id, _) = snapshot_verified_path(cfg_path, false)?;
                        cb.post_digest = Some(d);
                        cb.post_identity = Some(id);
                    }
                }
            }
            _ => {
                return Err(format!(
                    "PLUGIN_KIND_UNKNOWN: 未知 Plugin 类型: {plugin_kind}"
                ))
            }
        },
        _ => {}
    }
    crate::database::upsert_assignment_on(conn, &entry.ext_id, tool_id, false, "missing")?;
    if entry.was_resident {
        crate::database::set_tool_resident_on(conn, tool_id, &entry.ext_id, false)?;
    }
    entry.completed = true;
    Ok(())
}

pub(crate) fn compensate_tool_recovery_plan(
    conn: &Connection,
    plan: &UninstallToolRecoveryPlan,
) -> Result<(), String> {
    let mut errors = Vec::new();
    for entry in plan.entries.iter().rev() {
        if !entry.started && !entry.completed {
            continue;
        }
        for snap in &entry.links {
            if let Err(e) = restore_saved_link(snap) {
                errors.push(e);
            }
        }
        let mut config_ok = true;
        if let Some(ref cb) = entry.config_backup {
            let cfg_path = Path::new(&cb.config_path);
            let bak_path = Path::new(&cb.backup_path);
            if cb.orig_existed {
                if !path_exists_strict(bak_path)? {
                    errors.push(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: 工具 {} 配置备份 {} 缺失，无法安全恢复，已保留现场与日志",
                        entry.tool_id, cb.backup_path
                    ));
                    config_ok = false;
                } else {
                    let bak_meta = std::fs::symlink_metadata(bak_path).map_err(|e| {
                        format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: 检查配置备份失败 {}: {e}",
                            cb.backup_path
                        )
                    })?;
                    let bak_digest_ok = !bak_meta.file_type().is_symlink()
                        && bak_meta.is_file()
                        && cb.orig_digest.as_deref().is_some_and(|exp| {
                            crate::services::resource::antigravity::package::digest_single_file(
                                bak_path,
                            )
                            .ok()
                            .as_deref()
                                == Some(exp)
                        });
                    if !bak_digest_ok {
                        errors.push(format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: 工具 {} 配置备份 {} 已被外部修改或损坏，拒绝覆盖正式配置",
                            entry.tool_id, cb.backup_path
                        ));
                        config_ok = false;
                    } else {
                        let is_orig_untouched = !entry.completed
                            && matches_verified_path_auto(
                                cfg_path,
                                cb.orig_digest.as_deref(),
                                cb.orig_identity.as_deref(),
                                false,
                            );
                        if is_orig_untouched {
                            let _ = std::fs::remove_file(bak_path);
                        } else {
                            let matches_expected_post = cb.post_digest.is_some()
                                && matches_verified_path_auto(
                                    cfg_path,
                                    cb.post_digest.as_deref(),
                                    cb.post_identity.as_deref(),
                                    false,
                                );
                            if !matches_expected_post {
                                errors.push(format!(
                                    "ANTIGRAVITY_DEPLOY_CONFLICT: 工具 {} 配置 {} 在卸载清理后无法核验归属或已被外部修改，已保留外部现场与备份 {}，请核对后重试",
                                    entry.tool_id,
                                    cb.config_path,
                                    cb.backup_path
                                ));
                                config_ok = false;
                            } else {
                                let data = std::fs::read(bak_path).map_err(|e| {
                                    format!(
                                        "ANTIGRAVITY_DEPLOY_CONFLICT: 读取配置备份失败 {}: {e}",
                                        cb.backup_path
                                    )
                                })?;
                                crate::linker::write_config_locked(
                                    cfg_path,
                                    &String::from_utf8_lossy(&data),
                                )?;
                                let _ = std::fs::remove_file(bak_path);
                            }
                        }
                    }
                }
            }
        }
        if !config_ok {
            continue;
        }
        if let Err(e) = crate::database::upsert_assignment_on(
            conn,
            &entry.ext_id,
            &entry.tool_id,
            entry.orig_enabled,
            &entry.orig_link_status,
        ) {
            errors.push(e);
        }
        if entry.was_resident {
            if let Err(e) =
                crate::database::set_tool_resident_on(conn, &entry.tool_id, &entry.ext_id, true)
            {
                errors.push(e);
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

pub(crate) fn cleanup_tool_recovery_backups(
    plan: &UninstallToolRecoveryPlan,
) -> Result<(), String> {
    for entry in &plan.entries {
        if let Some(ref cb) = entry.config_backup {
            let bak = Path::new(&cb.backup_path);
            if path_exists_strict(bak)? {
                std::fs::remove_file(bak).map_err(|e| {
                    format!(
                        "ANTIGRAVITY_DEPLOY_INVALID: 清理受限工具配置备份失败 {}: {e}",
                        bak.display()
                    )
                })?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        dao::ensure_tables_conn(&conn).unwrap();
        conn
    }

    #[test]
    fn agy_r4_h02_overwrite_false_missing_skill_md_and_recover_repo_ops_idempotent() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem_conn();

        // 1) 正常首次安装 A1
        let src1 = t.path().join("src1");
        std::fs::create_dir_all(src1.join("references")).unwrap();
        std::fs::write(src1.join("SKILL.md"), "# A1\n").unwrap();
        std::fs::write(src1.join("references/p.txt"), "A1").unwrap();
        let ext1 = ExtensionRecord {
            id: "skill-h02test".into(),
            kind: "skill".into(),
            name: "h02test".into(),
            description: None,
            source_path: src1.to_string_lossy().into(),
            source_url: None,
            version: None,
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src1,
                rel_name: "h02test",
                overwrite: false,
                manifest: None,
                ext: ext1.clone(),
                sync_if_changed: false,
            },
        )
        .unwrap();

        // 2) overwrite=false 拒绝同名
        let err = install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src1,
                rel_name: "h02test",
                overwrite: false,
                manifest: None,
                ext: ext1.clone(),
                sync_if_changed: false,
            },
        )
        .unwrap_err();
        assert!(err.contains("LINKER_NAME_TAKEN"), "{err}");

        // 3) overwrite=true 但新包缺少 SKILL.md 时保留旧包 A1
        let bad_src = t.path().join("bad-src");
        std::fs::create_dir_all(&bad_src).unwrap();
        std::fs::write(bad_src.join("notes.txt"), "broken").unwrap();
        let err = install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &bad_src,
                rel_name: "h02test",
                overwrite: true,
                manifest: None,
                ext: ext1,
                sync_if_changed: false,
            },
        )
        .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_INVALID"), "{err}");
        let dest = home.join(".tuvis/skills/h02test");
        assert_eq!(
            std::fs::read_to_string(dest.join("references/p.txt")).unwrap(),
            "A1"
        );

        // 4) 模拟 old_moved 中断：dest 已被移到 backup，恢复两次均幂等还原 A1
        let bak = home.join(".tuvis/skills/.bak-sim");
        let old_d = package::digest_package(&dest).unwrap();
        let old_id = deploy::path_fs_identity(&dest).unwrap();
        std::fs::rename(&dest, &bak).unwrap();
        let stg = home.join(".tuvis/skills/.stg-sim");
        std::fs::create_dir_all(&stg).unwrap();
        std::fs::write(stg.join("SKILL.md"), "# A2\n").unwrap();
        let new_d = package::digest_package(&stg).unwrap();
        let new_id = deploy::path_fs_identity(&stg).unwrap();
        dao::upsert_skill_repo_op_conn(
            &conn,
            &dao::SkillRepoOpRecord {
                op_id: "sim-1".into(),
                dest_path: dest.to_string_lossy().into(),
                staging_path: stg.to_string_lossy().into(),
                backup_path: Some(bak.to_string_lossy().into()),
                old_digest: Some(old_d),
                old_identity: Some(old_id),
                new_digest: new_d,
                new_identity: new_id,
                phase: "old_moved".into(),
                home_path: home.to_string_lossy().into(),
                ext_id: Some("skill-h02test".into()),
                store_entry_id: None,
                store_prev_existed: false,
                store_prev_entry_json: None,
                store_new_entry_json: None,
                committed: false,
            },
        )
        .unwrap();
        recover_repo_ops(&conn).unwrap();
        recover_repo_ops(&conn).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("references/p.txt")).unwrap(),
            "A1"
        );
        assert!(!bak.exists());
        assert!(!stg.exists());
    }

    fn open_file_db(path: &Path) -> Connection {
        let conn = Connection::open(path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        dao::ensure_tables_conn(&conn).unwrap();
        conn
    }

    fn make_manifest(id: &str, name: &str, version: &str) -> Manifest {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": name,
            "version": version,
            "kind": "skill",
            "skill": { "entry": "SKILL.md" }
        }))
        .unwrap()
    }

    struct HookReset;
    impl Drop for HookReset {
        fn drop(&mut self) {
            set_repo_tx_hook_for_test(None);
        }
    }

    fn setup_v1_and_v2(
        base: &Path,
    ) -> (
        PathBuf,
        PathBuf,
        PathBuf,
        PathBuf,
        PathBuf,
        Manifest,
        Manifest,
    ) {
        let home = base.join("home");
        let db_path = base.join("tuvis.db");
        let src1 = base.join("src_v1");
        let src2 = base.join("src_v2");
        std::fs::create_dir_all(&src1).unwrap();
        std::fs::write(src1.join("SKILL.md"), "# V1\n").unwrap();
        std::fs::create_dir_all(&src2).unwrap();
        std::fs::write(src2.join("SKILL.md"), "# V2\n").unwrap();

        let mf1 = make_manifest("mf-demo", "demo", "1.0.0");
        let mf2 = make_manifest("mf-demo", "demo", "2.0.0");
        let mf1_path = base.join("mf1.json");
        let mf2_path = base.join("mf2.json");
        std::fs::write(&mf1_path, serde_json::to_string(&mf1).unwrap()).unwrap();
        std::fs::write(&mf2_path, serde_json::to_string(&mf2).unwrap()).unwrap();

        let conn = open_file_db(&db_path);
        let ext1 = ExtensionRecord {
            id: "mf-demo".into(),
            kind: "skill".into(),
            name: "demo".into(),
            description: None,
            source_path: String::new(),
            source_url: None,
            version: Some("1.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src1,
                rel_name: "demo",
                overwrite: false,
                manifest: Some((&mf1_path, &mf1)),
                ext: ext1,
                sync_if_changed: false,
            },
        )
        .unwrap();
        drop(conn);
        (home, db_path, src2, mf1_path, mf2_path, mf1, mf2)
    }

    fn assert_v1_clean(home: &Path, db_path: &Path) {
        let dest = home.join(".tuvis/skills/demo");
        assert_eq!(
            std::fs::read_to_string(dest.join("SKILL.md")).unwrap(),
            "# V1\n"
        );
        let idx: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".tuvis/store/index.json")).unwrap(),
        )
        .unwrap();
        let entry = idx["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "mf-demo")
            .unwrap();
        assert_eq!(entry["version"], "1.0.0");

        let conn = open_file_db(db_path);
        assert!(dao::list_skill_repo_ops_conn(&conn).unwrap().is_empty());
        let exts = database::list_extensions_on(&conn).unwrap();
        let ext = exts.iter().find(|e| e.id == "mf-demo").unwrap();
        assert_eq!(ext.version.as_deref(), Some("1.0.0"));
        let leftovers: Vec<_> = std::fs::read_dir(home.join(".tuvis/skills"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".agm-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover staging/backup found");
    }

    fn run_break_case(point: RepoTxHookPoint) {
        let t = tempfile::tempdir().unwrap();
        let (home, db_path, src2, _mf1_p, mf2_p, _mf1, mf2) = setup_v1_and_v2(t.path());
        let _reset = HookReset;
        set_repo_tx_hook_for_test(Some(Box::new(move |pt| {
            if pt == point {
                return Err(format!("BREAK_{point:?}"));
            }
            Ok(())
        })));
        let ext2 = ExtensionRecord {
            id: "mf-demo".into(),
            kind: "skill".into(),
            name: "demo".into(),
            description: None,
            source_path: String::new(),
            source_url: None,
            version: Some("2.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        let conn = open_file_db(&db_path);
        let err = install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src2,
                rel_name: "demo",
                overwrite: true,
                manifest: Some((&mf2_p, &mf2)),
                ext: ext2,
                sync_if_changed: false,
            },
        )
        .unwrap_err();
        assert!(err.contains("BREAK_"), "{err}");
        drop(conn);
        // 重新打开数据库并二次调用恢复确认幂等
        let conn2 = open_file_db(&db_path);
        recover_repo_ops(&conn2).unwrap();
        recover_repo_ops(&conn2).unwrap();
        drop(conn2);
        assert_v1_clean(&home, &db_path);
    }

    #[test]
    fn agy_r5_i03_break_after_prepared() {
        run_break_case(RepoTxHookPoint::AfterPrepared);
    }

    #[test]
    fn agy_r5_i03_break_after_old_moved() {
        run_break_case(RepoTxHookPoint::AfterOldMoved);
    }

    #[test]
    fn agy_r5_i03_break_after_new_placed() {
        run_break_case(RepoTxHookPoint::AfterNewPlaced);
    }

    #[test]
    fn agy_r5_i03_break_after_store_index() {
        run_break_case(RepoTxHookPoint::AfterStoreIndex);
    }

    #[test]
    fn agy_r5_i03_break_before_db_commit() {
        run_break_case(RepoTxHookPoint::BeforeDbCommit);
    }

    #[test]
    fn agy_r5_i03_break_after_db_commit_before_cleanup() {
        let t = tempfile::tempdir().unwrap();
        let (home, db_path, src2, _mf1_p, mf2_p, _mf1, mf2) = setup_v1_and_v2(t.path());
        let _reset = HookReset;
        set_repo_tx_hook_for_test(Some(Box::new(|pt| {
            if pt == RepoTxHookPoint::AfterDbCommitBeforeCleanup {
                return Err("BREAK_AFTER_COMMIT".into());
            }
            Ok(())
        })));
        let ext2 = ExtensionRecord {
            id: "mf-demo".into(),
            kind: "skill".into(),
            name: "demo".into(),
            description: None,
            source_path: String::new(),
            source_url: None,
            version: Some("2.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        {
            let conn = open_file_db(&db_path);
            let err = install_skill_package(
                &home,
                &conn,
                RepoSkillInstallArgs {
                    source_dir: &src2,
                    rel_name: "demo",
                    overwrite: true,
                    manifest: Some((&mf2_p, &mf2)),
                    ext: ext2,
                    sync_if_changed: false,
                },
            )
            .unwrap_err();
            assert!(err.contains("BREAK_AFTER_COMMIT"));
        }
        // 重启恢复：已提交操作不得回滚 V2，只能清理残余 backup 与 op
        let conn2 = open_file_db(&db_path);
        recover_repo_ops(&conn2).unwrap();
        recover_repo_ops(&conn2).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join(".tuvis/skills/demo/SKILL.md")).unwrap(),
            "# V2\n"
        );
        let idx: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".tuvis/store/index.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(idx["entries"][0]["version"], "2.0.0");
        assert_eq!(
            database::list_extensions_on(&conn2).unwrap()[0]
                .version
                .as_deref(),
            Some("2.0.0")
        );
        assert!(dao::list_skill_repo_ops_conn(&conn2).unwrap().is_empty());
        let leftovers: Vec<_> = std::fs::read_dir(home.join(".tuvis/skills"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".agm-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn agy_r5_i03_fail_when_original_store_index_missing() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let db_path = t.path().join("tuvis.db");
        let src = t.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("SKILL.md"), "# Fresh\n").unwrap();
        let mf = make_manifest("mf-fresh", "fresh", "1.0.0");
        let mf_path = t.path().join("mf.json");
        std::fs::write(&mf_path, serde_json::to_string(&mf).unwrap()).unwrap();

        let _reset = HookReset;
        set_repo_tx_hook_for_test(Some(Box::new(|pt| {
            if pt == RepoTxHookPoint::BeforeDbCommit {
                return Err("BREAK_NO_ORIG_INDEX".into());
            }
            Ok(())
        })));
        let ext = ExtensionRecord {
            id: "mf-fresh".into(),
            kind: "skill".into(),
            name: "fresh".into(),
            description: None,
            source_path: String::new(),
            source_url: None,
            version: Some("1.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        let conn = open_file_db(&db_path);
        let err = install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src,
                rel_name: "fresh",
                overwrite: false,
                manifest: Some((&mf_path, &mf)),
                ext,
                sync_if_changed: false,
            },
        )
        .unwrap_err();
        assert!(err.contains("BREAK_NO_ORIG_INDEX"));
        assert!(!home.join(".tuvis/store/index.json").exists());
        assert!(!home.join(".tuvis/skills/fresh").exists());
        assert!(database::list_extensions_on(&conn).unwrap().is_empty());
    }

    #[test]
    fn agy_r5_i03_store_index_external_modification_preserved_on_rollback() {
        let t = tempfile::tempdir().unwrap();
        let (home, db_path, src2, _mf1_p, mf2_p, _mf1, mf2) = setup_v1_and_v2(t.path());
        let idx_path = home.join(".tuvis/store/index.json");
        let home_clone = home.clone();

        let _reset = HookReset;
        set_repo_tx_hook_for_test(Some(Box::new(move |pt| {
            if pt == RepoTxHookPoint::AfterStoreIndex {
                // 模拟外部进程此时往 store/index.json 追加了另一个条目 other-ext
                let other = make_manifest("mf-other", "other", "9.9.9");
                store::add_entry_at(&home_clone, &other).unwrap();
                return Err("BREAK_WITH_EXT_INDEX_EDIT".into());
            }
            Ok(())
        })));
        let ext2 = ExtensionRecord {
            id: "mf-demo".into(),
            kind: "skill".into(),
            name: "demo".into(),
            description: None,
            source_path: String::new(),
            source_url: None,
            version: Some("2.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        let conn = open_file_db(&db_path);
        let _ = install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src2,
                rel_name: "demo",
                overwrite: true,
                manifest: Some((&mf2_p, &mf2)),
                ext: ext2,
                sync_if_changed: false,
            },
        )
        .unwrap_err();
        let idx: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&idx_path).unwrap()).unwrap();
        let entries = idx["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries.iter().find(|e| e["id"] == "mf-demo").unwrap()["version"],
            "1.0.0"
        );
        assert_eq!(
            entries.iter().find(|e| e["id"] == "mf-other").unwrap()["version"],
            "9.9.9"
        );
    }

    #[test]
    fn agy_r5_i03_same_digest_different_identity_replacement_preserved() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let db_path = t.path().join("tuvis.db");
        let dest = home.join(".tuvis/skills/demo");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("SKILL.md"), "# SAME\n").unwrap();
        let digest = package::digest_package(&dest).unwrap();
        let actual_id = deploy::path_fs_identity(&dest).unwrap();

        // 构造一个首次安装未提交的 op，digest 相同但 identity 不同（模拟外部同内容替换）
        let conn = open_file_db(&db_path);
        dao::upsert_skill_repo_op_conn(
            &conn,
            &dao::SkillRepoOpRecord {
                op_id: "same-digest-diff-id".into(),
                dest_path: dest.to_string_lossy().into(),
                staging_path: home.join(".tuvis/skills/.agm-stg").to_string_lossy().into(),
                backup_path: None,
                old_digest: None,
                old_identity: None,
                new_digest: digest,
                new_identity: format!("{actual_id}-stale"),
                phase: "new_placed".into(),
                home_path: home.to_string_lossy().into(),
                ext_id: Some("skill-demo".into()),
                store_entry_id: None,
                store_prev_existed: false,
                store_prev_entry_json: None,
                store_new_entry_json: None,
                committed: false,
            },
        )
        .unwrap();

        let err = recover_repo_ops(&conn).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        // 不得跳过删除后直接销账，现场和操作日志都必须保留
        assert!(dest.is_dir());
        assert_eq!(dao::list_skill_repo_ops_conn(&conn).unwrap().len(), 1);
    }

    #[test]
    fn agy_r5_i03_recovery_idempotent_twice_and_sync_failure_preserves_repo() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let db_path = t.path().join("tuvis.db");
        let src = t.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("SKILL.md"), "# SyncFail\n").unwrap();
        let conn = open_file_db(&db_path);
        let ext = ExtensionRecord {
            id: "skill-syncfail".into(),
            kind: "skill".into(),
            name: "syncfail".into(),
            description: None,
            source_path: String::new(),
            source_url: None,
            version: None,
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        let out = install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src,
                rel_name: "syncfail",
                overwrite: false,
                manifest: None,
                ext,
                sync_if_changed: true,
            },
        )
        .unwrap();
        assert!(out.changed);
        assert!(out.cleanup_warning.is_none());
        recover_repo_ops(&conn).unwrap();
        recover_repo_ops(&conn).unwrap();
        assert_eq!(database::list_extensions_on(&conn).unwrap().len(), 1);
    }

    #[test]
    fn agy_r6_j01_commit_fails_when_op_log_deleted_or_phase_changed() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let db_path = t.path().join("tuvis.db");
        let src1 = t.path().join("src1");
        let src2 = t.path().join("src2");
        std::fs::create_dir_all(&src1).unwrap();
        std::fs::write(src1.join("SKILL.md"), "# V1\n").unwrap();
        std::fs::create_dir_all(&src2).unwrap();
        std::fs::write(src2.join("SKILL.md"), "# V2\n").unwrap();

        let conn = open_file_db(&db_path);
        let ext1 = ExtensionRecord {
            id: "skill-j01-cond".into(),
            kind: "skill".into(),
            name: "j01cond".into(),
            description: None,
            source_path: String::new(),
            source_url: None,
            version: Some("1.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src1,
                rel_name: "j01cond",
                overwrite: false,
                manifest: None,
                ext: ext1,
                sync_if_changed: false,
            },
        )
        .unwrap();

        // (a) BeforeDbCommit 时外部删除 skill_repo_operations，条件提交必须失败且 extensions 回滚
        {
            let _reset = HookReset;
            let db_path_ext = db_path.clone();
            set_repo_tx_hook_for_test(Some(Box::new(move |pt| {
                if pt == RepoTxHookPoint::BeforeDbCommit {
                    let ext_conn = Connection::open(&db_path_ext).unwrap();
                    ext_conn
                        .execute("DELETE FROM skill_repo_operations", [])
                        .unwrap();
                }
                Ok(())
            })));
            let ext2 = ExtensionRecord {
                id: "skill-j01-cond".into(),
                kind: "skill".into(),
                name: "j01cond".into(),
                description: None,
                source_path: String::new(),
                source_url: None,
                version: Some("2.0.0".into()),
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            };
            let res = install_skill_package(
                &home,
                &conn,
                RepoSkillInstallArgs {
                    source_dir: &src2,
                    rel_name: "j01cond",
                    overwrite: true,
                    manifest: None,
                    ext: ext2,
                    sync_if_changed: false,
                },
            );
            assert!(
                res.is_err(),
                "commit must fail when skill_repo_operations row was deleted before DB commit"
            );
            let exts = database::list_extensions_on(&conn).unwrap();
            assert_eq!(exts.len(), 1);
            assert_eq!(
                exts[0].version.as_deref(),
                Some("1.0.0"),
                "extensions update must roll back when conditional commit fails"
            );
        }

        // (b) BeforeDbCommit 时外部将 phase 篡改为 'old_moved'，条件提交必须失败且 extensions 回滚
        {
            let _reset = HookReset;
            let db_path_ext = db_path.clone();
            set_repo_tx_hook_for_test(Some(Box::new(move |pt| {
                if pt == RepoTxHookPoint::BeforeDbCommit {
                    let ext_conn = Connection::open(&db_path_ext).unwrap();
                    ext_conn
                        .execute("UPDATE skill_repo_operations SET phase = 'old_moved'", [])
                        .unwrap();
                }
                Ok(())
            })));
            let ext3 = ExtensionRecord {
                id: "skill-j01-cond".into(),
                kind: "skill".into(),
                name: "j01cond".into(),
                description: None,
                source_path: String::new(),
                source_url: None,
                version: Some("3.0.0".into()),
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            };
            let res = install_skill_package(
                &home,
                &conn,
                RepoSkillInstallArgs {
                    source_dir: &src2,
                    rel_name: "j01cond",
                    overwrite: true,
                    manifest: None,
                    ext: ext3,
                    sync_if_changed: false,
                },
            );
            assert!(
                res.is_err(),
                "commit must fail when skill_repo_operations phase was altered before DB commit"
            );
            let exts = database::list_extensions_on(&conn).unwrap();
            assert_eq!(exts.len(), 1);
            assert_eq!(
                exts[0].version.as_deref(),
                Some("1.0.0"),
                "extensions update must roll back when phase mismatches"
            );
        }
    }

    #[test]
    fn agy_r6_j06_prepared_external_same_id_index_edit_not_overwritten_by_rollback() {
        let t = tempfile::tempdir().unwrap();
        let (home, db_path, src2, _mf1_p, mf2_p, _mf1, mf2) = setup_v1_and_v2(t.path());
        let idx_path = home.join(".tuvis/store/index.json");
        let home_clone = home.clone();

        let _reset = HookReset;
        set_repo_tx_hook_for_test(Some(Box::new(move |pt| {
            if pt == RepoTxHookPoint::AfterPrepared {
                // 尚未写 store/index.json 前，外部进程把同 ID 条目改成了 9.9.9
                let ext_mf = make_manifest("mf-demo", "demo", "9.9.9");
                store::add_entry_at(&home_clone, &ext_mf).unwrap();
                return Err("BREAK_AFTER_PREPARED_EXT_EDIT".into());
            }
            Ok(())
        })));

        let ext2 = ExtensionRecord {
            id: "mf-demo".into(),
            kind: "skill".into(),
            name: "demo".into(),
            description: None,
            source_path: String::new(),
            source_url: None,
            version: Some("2.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        let conn = open_file_db(&db_path);
        let err = install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src2,
                rel_name: "demo",
                overwrite: true,
                manifest: Some((&mf2_p, &mf2)),
                ext: ext2,
                sync_if_changed: false,
            },
        )
        .unwrap_err();
        drop(conn);

        assert!(
            err.contains("CONFLICT"),
            "expected conflict error when external index edit detected on rollback, got: {err}"
        );

        // 必须保留外部修改 9.9.9，不得被回写为 1.0.0
        let idx: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&idx_path).unwrap()).unwrap();
        let entry = idx["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "mf-demo")
            .unwrap();
        assert_eq!(entry["version"], "9.9.9");

        // 必须保留现场（staging）与操作日志（不得销账），重启恢复仍报告冲突
        let has_staging = std::fs::read_dir(home.join(".tuvis/skills"))
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().starts_with(".agm-stage-"));
        assert!(
            has_staging,
            "staging directory must be preserved on conflict"
        );

        let conn2 = open_file_db(&db_path);
        assert_eq!(
            dao::list_skill_repo_ops_conn(&conn2).unwrap().len(),
            1,
            "op log must be preserved on rollback conflict"
        );
        let rb_err = recover_repo_ops(&conn2).unwrap_err();
        assert!(rb_err.contains("CONFLICT"), "{rb_err}");
    }

    #[test]
    fn agy_r6_j06_after_store_index_external_same_id_edit_preserved_and_conflict_reported() {
        let t = tempfile::tempdir().unwrap();
        let (home, db_path, src2, _mf1_p, mf2_p, _mf1, mf2) = setup_v1_and_v2(t.path());
        let idx_path = home.join(".tuvis/store/index.json");
        let home_clone = home.clone();

        let _reset = HookReset;
        set_repo_tx_hook_for_test(Some(Box::new(move |pt| {
            if pt == RepoTxHookPoint::AfterStoreIndex {
                // 写入 2.0.0 后、DB 提交前，外部把同 ID 条目改成了 3.0.0，同时写入外部条目 B
                store::add_entry_at(&home_clone, &make_manifest("mf-demo", "demo", "3.0.0"))
                    .unwrap();
                store::add_entry_at(&home_clone, &make_manifest("mf-b", "b", "1.2.3")).unwrap();
                return Err("BREAK_AFTER_STORE_INDEX_EXT_EDIT".into());
            }
            Ok(())
        })));

        let ext2 = ExtensionRecord {
            id: "mf-demo".into(),
            kind: "skill".into(),
            name: "demo".into(),
            description: None,
            source_path: String::new(),
            source_url: None,
            version: Some("2.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        let conn = open_file_db(&db_path);
        let err = install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src2,
                rel_name: "demo",
                overwrite: true,
                manifest: Some((&mf2_p, &mf2)),
                ext: ext2,
                sync_if_changed: false,
            },
        )
        .unwrap_err();
        drop(conn);

        assert!(
            err.contains("CONFLICT"),
            "expected conflict error when external same-id edit happened after store index, got: {err}"
        );

        let idx: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&idx_path).unwrap()).unwrap();
        let entries = idx["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries.iter().find(|e| e["id"] == "mf-demo").unwrap()["version"],
            "3.0.0"
        );
        assert_eq!(
            entries.iter().find(|e| e["id"] == "mf-b").unwrap()["version"],
            "1.2.3"
        );

        let conn2 = open_file_db(&db_path);
        assert_eq!(
            dao::list_skill_repo_ops_conn(&conn2).unwrap().len(),
            1,
            "op log must be preserved on conflict"
        );
        let rb_err = recover_repo_ops(&conn2).unwrap_err();
        assert!(rb_err.contains("CONFLICT"), "{rb_err}");
    }

    #[test]
    fn agy_r6_j06_old_moved_dest_and_backup_both_missing_preserves_staging_and_log() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let db_path = t.path().join("tuvis.db");
        let skills_root = home.join(".tuvis/skills");
        std::fs::create_dir_all(&skills_root).unwrap();

        let dest = skills_root.join("demo");
        let bak = skills_root.join(".agm-bak-missing");
        let stg = skills_root.join(".agm-stage-still-here");
        std::fs::create_dir_all(&stg).unwrap();
        std::fs::write(stg.join("SKILL.md"), "# STAGING\n").unwrap();
        let new_d = package::digest_package(&stg).unwrap();
        let new_id = deploy::path_fs_identity(&stg).unwrap();

        let conn = open_file_db(&db_path);
        dao::upsert_skill_repo_op_conn(
            &conn,
            &dao::SkillRepoOpRecord {
                op_id: "j06-both-missing".into(),
                dest_path: dest.to_string_lossy().into(),
                staging_path: stg.to_string_lossy().into(),
                backup_path: Some(bak.to_string_lossy().into()),
                old_digest: Some("sha256:old-digest".into()),
                old_identity: Some("old-identity".into()),
                new_digest: new_d,
                new_identity: new_id,
                phase: "old_moved".into(),
                home_path: home.to_string_lossy().into(),
                ext_id: Some("skill-demo".into()),
                store_entry_id: None,
                store_prev_existed: false,
                store_prev_entry_json: None,
                store_new_entry_json: None,
                committed: false,
            },
        )
        .unwrap();
        drop(conn);

        let conn2 = open_file_db(&db_path);
        let err = recover_repo_ops(&conn2).unwrap_err();
        assert!(
            err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"),
            "expected ANTIGRAVITY_DEPLOY_CONFLICT, got: {err}"
        );
        assert!(
            stg.is_dir(),
            "staging must be preserved when dest and backup are both missing"
        );
        assert_eq!(
            dao::list_skill_repo_ops_conn(&conn2).unwrap().len(),
            1,
            "op log must be preserved when dest and backup are both missing"
        );
    }

    #[test]
    fn agy_r6_j06_committed_backup_replaced_by_file_must_not_remove_file() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let db_path = t.path().join("tuvis.db");
        let skills_root = home.join(".tuvis/skills");
        std::fs::create_dir_all(&skills_root).unwrap();

        let dest = skills_root.join("demo");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("SKILL.md"), "# NEW\n").unwrap();
        let new_d = package::digest_package(&dest).unwrap();
        let new_id = deploy::path_fs_identity(&dest).unwrap();

        let bak = skills_root.join(".agm-bak-replaced");
        std::fs::write(&bak, "external-file-content").unwrap();

        let conn = open_file_db(&db_path);
        dao::upsert_skill_repo_op_conn(
            &conn,
            &dao::SkillRepoOpRecord {
                op_id: "j06-bak-file".into(),
                dest_path: dest.to_string_lossy().into(),
                staging_path: String::new(),
                backup_path: Some(bak.to_string_lossy().into()),
                old_digest: Some("sha256:old-dir-digest".into()),
                old_identity: Some("old-dir-identity".into()),
                new_digest: new_d,
                new_identity: new_id,
                phase: "new_placed".into(),
                home_path: home.to_string_lossy().into(),
                ext_id: Some("skill-demo".into()),
                store_entry_id: None,
                store_prev_existed: false,
                store_prev_entry_json: None,
                store_new_entry_json: None,
                committed: true,
            },
        )
        .unwrap();
        drop(conn);

        let conn2 = open_file_db(&db_path);
        let err = recover_repo_ops(&conn2).unwrap_err();
        assert!(
            err.contains("CONFLICT"),
            "expected conflict error when committed backup dir was replaced by file, got: {err}"
        );
        assert!(
            bak.is_file(),
            "external file at backup_path must not be removed"
        );
        assert_eq!(
            std::fs::read_to_string(&bak).unwrap(),
            "external-file-content"
        );
        assert_eq!(
            dao::list_skill_repo_ops_conn(&conn2).unwrap().len(),
            1,
            "op log must be preserved on committed backup type mismatch"
        );
    }

    #[test]
    fn agy_r6_j06_idempotent_two_restarts_clean_and_committed_states() {
        let t = tempfile::tempdir().unwrap();
        let (home, db_path, src2, _mf1_p, mf2_p, _mf1, mf2) = setup_v1_and_v2(t.path());
        let dest = home.join(".tuvis/skills/demo");
        let idx_path = home.join(".tuvis/store/index.json");

        let make_ext2 = || ExtensionRecord {
            id: "mf-demo".into(),
            kind: "skill".into(),
            name: "demo".into(),
            description: None,
            source_path: String::new(),
            source_url: None,
            version: Some("2.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };

        // (a) 提交前中断（AfterStoreIndex），重启两次均幂等恢复 A1（文件/索引/扩展行/日志/备份五者一致）
        {
            let _reset = HookReset;
            set_repo_tx_hook_for_test(Some(Box::new(|pt| {
                if pt == RepoTxHookPoint::AfterStoreIndex {
                    return Err("BREAK_BEFORE_COMMIT".into());
                }
                Ok(())
            })));
            let conn = open_file_db(&db_path);
            let err = install_skill_package(
                &home,
                &conn,
                RepoSkillInstallArgs {
                    source_dir: &src2,
                    rel_name: "demo",
                    overwrite: true,
                    manifest: Some((&mf2_p, &mf2)),
                    ext: make_ext2(),
                    sync_if_changed: false,
                },
            )
            .unwrap_err();
            assert!(err.contains("BREAK_BEFORE_COMMIT"), "{err}");
        }

        let conn_r1 = open_file_db(&db_path);
        recover_repo_ops(&conn_r1).unwrap();
        drop(conn_r1);
        let conn_r2 = open_file_db(&db_path);
        recover_repo_ops(&conn_r2).unwrap();
        drop(conn_r2);
        assert_v1_clean(&home, &db_path);

        // (b) 提交后中断（AfterDbCommitBeforeCleanup），重启两次均保持 A2（五者一致）
        {
            let _reset = HookReset;
            set_repo_tx_hook_for_test(Some(Box::new(|pt| {
                if pt == RepoTxHookPoint::AfterDbCommitBeforeCleanup {
                    return Err("BREAK_AFTER_COMMIT".into());
                }
                Ok(())
            })));
            let conn = open_file_db(&db_path);
            let err = install_skill_package(
                &home,
                &conn,
                RepoSkillInstallArgs {
                    source_dir: &src2,
                    rel_name: "demo",
                    overwrite: true,
                    manifest: Some((&mf2_p, &mf2)),
                    ext: make_ext2(),
                    sync_if_changed: false,
                },
            )
            .unwrap_err();
            assert!(err.contains("BREAK_AFTER_COMMIT"), "{err}");
        }

        let conn_c1 = open_file_db(&db_path);
        recover_repo_ops(&conn_c1).unwrap();
        drop(conn_c1);
        let conn_c2 = open_file_db(&db_path);
        recover_repo_ops(&conn_c2).unwrap();

        assert_eq!(
            std::fs::read_to_string(dest.join("SKILL.md")).unwrap(),
            "# V2\n"
        );
        let idx: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&idx_path).unwrap()).unwrap();
        let entry = idx["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "mf-demo")
            .unwrap();
        assert_eq!(entry["version"], "2.0.0");
        let exts = database::list_extensions_on(&conn_c2).unwrap();
        let ext = exts.iter().find(|e| e.id == "mf-demo").unwrap();
        assert_eq!(ext.version.as_deref(), Some("2.0.0"));
        assert!(dao::list_skill_repo_ops_conn(&conn_c2).unwrap().is_empty());
        let leftovers: Vec<_> = std::fs::read_dir(home.join(".tuvis/skills"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".agm-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover staging/backup found after committed recovery"
        );
    }

    #[test]
    fn agy_r7_k04_store_index_same_id_external_change_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = open_file_db(&db_path);

        let src_v1 = tmp.path().join("src_v1");
        std::fs::create_dir_all(&src_v1).unwrap();
        std::fs::write(src_v1.join("SKILL.md"), "# V1\n").unwrap();
        let mf1_p = src_v1.join("mam.json");
        let mf1_s = r#"{"id":"mf-k04","name":"K04","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#;
        std::fs::write(&mf1_p, mf1_s).unwrap();
        let mf1: crate::services::manifest::Manifest = serde_json::from_str(mf1_s).unwrap();

        install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src_v1,
                rel_name: "mf-k04",
                overwrite: true,
                manifest: Some((&mf1_p, &mf1)),
                ext: database::ExtensionRecord {
                    id: "mf-k04".into(),
                    kind: "skill".into(),
                    name: "K04".into(),
                    description: None,
                    source_path: home
                        .join(".tuvis/skills/mf-k04")
                        .to_string_lossy()
                        .to_string(),
                    source_url: None,
                    version: Some("1.0.0".into()),
                    tags: None,
                    suite: None,
                    source_tool: None,
                    is_native: false,
                },
                sync_if_changed: false,
            },
        )
        .unwrap();

        let src_v2 = tmp.path().join("src_v2");
        std::fs::create_dir_all(&src_v2).unwrap();
        std::fs::write(src_v2.join("SKILL.md"), "# V2\n").unwrap();
        let mf2_p = src_v2.join("mam.json");
        let mf2_s = r#"{"id":"mf-k04","name":"K04","version":"2.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#;
        std::fs::write(&mf2_p, mf2_s).unwrap();
        let mf2: crate::services::manifest::Manifest = serde_json::from_str(mf2_s).unwrap();

        // 在拍摄 StoreIndex 快照后、正式写入 StoreIndex 前，外部把同 ID 条目改成了 9.9.9
        let home_clone = home.clone();
        let _reset = HookReset;
        set_repo_tx_hook_for_test(Some(Box::new(move |pt| {
            if pt == RepoTxHookPoint::AfterNewPlaced {
                let mut mf_ext = serde_json::from_str::<crate::services::manifest::Manifest>(
                    r#"{"id":"mf-k04","name":"K04","version":"9.9.9","kind":"skill","skill":{"entry":"SKILL.md"}}"#,
                )
                .unwrap();
                mf_ext.common.version = "9.9.9".into();
                store::add_entry_at(&home_clone, &mf_ext).unwrap();
            }
            Ok(())
        })));

        let err = install_skill_package(
            &home,
            &conn,
            RepoSkillInstallArgs {
                source_dir: &src_v2,
                rel_name: "mf-k04",
                overwrite: true,
                manifest: Some((&mf2_p, &mf2)),
                ext: database::ExtensionRecord {
                    id: "mf-k04".into(),
                    kind: "skill".into(),
                    name: "K04".into(),
                    description: None,
                    source_path: home
                        .join(".tuvis/skills/mf-k04")
                        .to_string_lossy()
                        .to_string(),
                    source_url: None,
                    version: Some("2.0.0".into()),
                    tags: None,
                    suite: None,
                    source_tool: None,
                    is_native: false,
                },
                sync_if_changed: false,
            },
        )
        .unwrap_err();
        assert!(
            err.contains("STORE_INDEX_CONFLICT"),
            "same-ID external change between snapshot and StoreIndex write must be rejected: {err}"
        );
        let idx = store::read_index_at(&home).unwrap();
        let entry = idx.entries.iter().find(|e| e.id == "mf-k04").unwrap();
        assert_eq!(
            entry.version, "9.9.9",
            "external same-ID StoreIndex change must be preserved"
        );
    }
}
